//! Single-stack CSS Properties & Values 1 syntax parser and initial-value
//! validator shared by `@property` cascade registration (`props.rs`),
//! `CSSPropertyRule` CSSOM construction (`diting_webidl/css_rules.rs`), and
//! `CSS.registerProperty` (`diting_webidl/css_rects.rs`).

/// One `|`-separated component of a registered custom property `<syntax>`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Alt {
    /// Custom-ident literal (e.g. `foo`, `--foo+`, `bar#`), stored in decoded form.
    Literal { ident: String, mult: char },
    /// Built-in CSS data type (e.g. `<length>`, `<color>+`, `<string>#`).
    Typed { ty: String, mult: char },
}

/// Validated `@property` rule metadata shared between cascade and CSSOM.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedAtProperty {
    pub name: String,
    pub syntax: String,
    pub inherits: bool,
    pub initial_value: Option<String>,
}

const SUPPORTED_TYPES: &[&str] = &[
    "length",
    "number",
    "percentage",
    "length-percentage",
    "color",
    "image",
    "url",
    "integer",
    "angle",
    "time",
    "resolution",
    "transform-function",
    "transform-list",
    "custom-ident",
    "string",
];

pub(crate) const FONT_CONTAINER_LEN: &[&str] = &[
    "em", "rem", "ex", "rex", "cap", "rcap", "ch", "rch", "ic", "ric", "lh", "rlh", "cqw", "cqh",
    "cqi", "cqb", "cqmin", "cqmax",
];

pub(crate) const VIEWPORT_LEN: &[&str] = &[
    "vw", "vh", "vi", "vb", "vmin", "vmax", "svw", "svh", "svi", "svb", "svmin", "svmax", "lvw",
    "lvh", "lvi", "lvb", "lvmin", "lvmax", "dvw", "dvh", "dvi", "dvb", "dvmin", "dvmax",
];

#[inline]
pub(crate) fn is_css_ws(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0C)
}

#[inline]
pub(crate) fn trim_css_ws(s: &str) -> &str {
    s.trim_matches(|c: char| matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0C'))
}

pub fn is_css_wide(v: &str) -> bool {
    matches!(
        trim_css_ws(v).to_ascii_lowercase().as_str(),
        "initial" | "inherit" | "unset" | "revert" | "revert-layer"
    )
}

pub fn is_css_wide_or_default(v: &str) -> bool {
    let low = trim_css_ws(v).to_ascii_lowercase();
    matches!(
        low.as_str(),
        "initial" | "inherit" | "unset" | "revert" | "revert-layer" | "default"
    )
}

/// Strip `/* ... */` comments outside quoted strings and escapes, emitting
/// a single space where a comment stood so adjacent tokens never merge, while
/// preserving multi-byte UTF-8 text verbatim.
pub fn strip_css_comments(s: &str) -> String {
    if !s.contains("/*") {
        return s.to_string();
    }
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0usize;
    let mut chunk_start = 0usize;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 1;
                i += s[i..].chars().next().map_or(1, char::len_utf8);
            } else {
                if b == q || matches!(b, b'\n' | b'\r' | 0x0C) {
                    quote = None;
                }
                i += if b < 0x80 {
                    1
                } else {
                    s[i..].chars().next().map_or(1, char::len_utf8)
                };
            }
            continue;
        }
        if b == b'"' || b == b'\'' {
            quote = Some(b);
            i += 1;
            continue;
        }
        if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            out.push_str(&s[chunk_start..i]);
            i += 2;
            while i < bytes.len() {
                if bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/') {
                    i += 2;
                    break;
                }
                i += 1;
            }
            if !out.ends_with(|c: char| c.is_ascii_whitespace()) {
                out.push(' ');
            }
            chunk_start = i;
            continue;
        }
        i += if b < 0x80 {
            1
        } else {
            s[i..].chars().next().map_or(1, char::len_utf8)
        };
    }
    out.push_str(&s[chunk_start..]);
    out
}

/// Decode one CSS escape starting at the byte right AFTER `'\\'`.
/// Returns `None` on invalid escape (unescaped newline).
fn decode_escape(s: &str) -> Option<(char, &str)> {
    let bytes = s.as_bytes();
    if bytes.is_empty() {
        // EOF after backslash -> U+FFFD per CSS Syntax 3 §4.3.7.
        return Some(('\u{FFFD}', ""));
    }
    if matches!(bytes[0], b'\n' | b'\r' | 0x0C) {
        return None;
    }
    if bytes[0].is_ascii_hexdigit() {
        let mut n = 0usize;
        let mut val = 0u32;
        while n < 6 && n < bytes.len() && bytes[n].is_ascii_hexdigit() {
            let d = match bytes[n] {
                b'0'..=b'9' => (bytes[n] - b'0') as u32,
                b'a'..=b'f' => (bytes[n] - b'a' + 10) as u32,
                b'A'..=b'F' => (bytes[n] - b'A' + 10) as u32,
                _ => unreachable!(),
            };
            val = (val << 4) | d;
            n += 1;
        }
        // Consume one optional trailing CSS whitespace (\r\n counts as one).
        if n < bytes.len() && is_css_ws(bytes[n]) {
            if bytes[n] == b'\r' && bytes.get(n + 1) == Some(&b'\n') {
                n += 2;
            } else {
                n += 1;
            }
        }
        let ch = if val == 0 || (0xD800..=0xDFFF).contains(&val) || val > 0x10_FFFF {
            '\u{FFFD}'
        } else {
            char::from_u32(val).unwrap_or('\u{FFFD}')
        };
        return Some((ch, &s[n..]));
    }
    let ch = s.chars().next()?;
    Some((ch, &s[ch.len_utf8()..]))
}

#[inline]
fn is_ident_start_char(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_' || (c as u32) >= 0x80
}

#[inline]
fn is_ident_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-' || (c as u32) >= 0x80
}

/// Parse one CSS `<ident-token>` at the start of `s`, decoding CSS escapes.
/// Returns `(decoded_ident, remainder)`.
pub fn parse_css_ident_prefix(s: &str) -> Option<(String, &str)> {
    let mut out = String::new();
    let mut rest = s;
    let first = rest.chars().next()?;
    if first == '-' {
        let after_dash = &rest[1..];
        let next = after_dash.chars().next()?;
        if next == '-' {
            out.push_str("--");
            rest = &after_dash[1..];
        } else if next == '\\' {
            let (ch, r) = decode_escape(&after_dash[1..])?;
            out.push('-');
            out.push(ch);
            rest = r;
        } else if is_ident_start_char(next) {
            out.push('-');
            out.push(next);
            rest = &after_dash[next.len_utf8()..];
        } else {
            return None;
        }
    } else if first == '\\' {
        let (ch, r) = decode_escape(&rest[1..])?;
        out.push(ch);
        rest = r;
    } else if is_ident_start_char(first) {
        out.push(first);
        rest = &rest[first.len_utf8()..];
    } else {
        return None;
    }
    while let Some(c) = rest.chars().next() {
        if c == '\\' {
            if let Some((ch, r)) = decode_escape(&rest[1..]) {
                out.push(ch);
                rest = r;
            } else {
                break;
            }
        } else if is_ident_char(c) {
            out.push(c);
            rest = &rest[c.len_utf8()..];
        } else {
            break;
        }
    }
    Some((out, rest))
}

/// Parse a whole trimmed string as a single CSS `<ident-token>`, decoding escapes.
pub fn parse_single_ident(s: &str) -> Option<String> {
    let clean = strip_css_comments(s);
    let t = trim_css_ws(&clean);
    let (ident, rest) = parse_css_ident_prefix(t)?;
    trim_css_ws(rest).is_empty().then_some(ident)
}

/// Parse a CSS `<string-token>` starting with `"` or `'` at the start of `s`.
/// When `allow_eof` is true, an unclosed string reaching EOF is valid per CSS
/// Syntax 3 §4.3.5 (required for `<string>` custom-property values).
pub fn parse_css_string_token(s: &str, allow_eof: bool) -> Option<(String, &str)> {
    let q = match s.as_bytes().first().copied()? {
        b'"' => b'"',
        b'\'' => b'\'',
        _ => return None,
    };
    let mut out = String::new();
    let mut rest = &s[1..];
    while !rest.is_empty() {
        let b = rest.as_bytes()[0];
        if b == q {
            return Some((out, &rest[1..]));
        }
        if matches!(b, b'\n' | b'\r' | 0x0C) {
            return None; // bad-string token
        }
        if b == b'\\' {
            rest = &rest[1..];
            if rest.is_empty() {
                return if allow_eof { Some((out, "")) } else { None };
            }
            let nb = rest.as_bytes()[0];
            if nb == b'\r' && rest.as_bytes().get(1) == Some(&b'\n') {
                rest = &rest[2..];
            } else if matches!(nb, b'\n' | b'\r' | 0x0C) {
                rest = &rest[1..];
            } else {
                let (ch, r) = decode_escape(rest)?;
                out.push(ch);
                rest = r;
            }
            continue;
        }
        let ch = rest.chars().next()?;
        out.push(ch);
        rest = &rest[ch.len_utf8()..];
    }
    allow_eof.then_some((out, ""))
}

/// Canonical CSSOM `<string>` serialization (`"..."`).
pub fn serialize_css_string(s: &str) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\0' => out.push('\u{FFFD}'),
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\x01'..='\x1f' | '\x7f' => {
                let _ = write!(out, "\\{:x} ", ch as u32);
            }
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

/// Parse a CSS Properties & Values 1 `<syntax>` string.
/// - `Some(None)` = universal syntax (`*`)
/// - `Some(Some(alts))` = parsed `|`-separated data-type / literal components
/// - `None` = invalid syntax string
pub fn parse_syntax(s: &str) -> Option<Option<Vec<Alt>>> {
    let t = trim_css_ws(s);
    if t == "*" {
        return Some(None);
    }
    if t.is_empty() {
        return None;
    }
    let mut alts = Vec::new();
    let mut rest = t;
    loop {
        rest = rest.trim_start_matches([' ', '\t', '\n', '\r', '\x0C']);
        if rest.is_empty() {
            return None;
        }
        if let Some(after_lt) = rest.strip_prefix('<') {
            let gt = after_lt.find('>')?;
            let ty = &after_lt[..gt];
            // Data type names must be exact lowercase ASCII tokens (no escapes/spaces).
            if !ty.bytes().all(|b| b.is_ascii_lowercase() || b == b'-')
                || !SUPPORTED_TYPES.contains(&ty)
            {
                return None;
            }
            rest = &after_lt[gt + 1..];
            let mult = match rest.as_bytes().first().copied() {
                Some(b'+') => {
                    rest = &rest[1..];
                    '+'
                }
                Some(b'#') => {
                    rest = &rest[1..];
                    '#'
                }
                _ => ' ',
            };
            if mult != ' ' && ty == "transform-list" {
                return None;
            }
            alts.push(Alt::Typed {
                ty: ty.to_string(),
                mult,
            });
        } else {
            let (ident, after_id) = parse_css_ident_prefix(rest)?;
            if is_css_wide_or_default(&ident) {
                return None;
            }
            rest = after_id;
            let mult = match rest.as_bytes().first().copied() {
                Some(b'+') => {
                    rest = &rest[1..];
                    '+'
                }
                Some(b'#') => {
                    rest = &rest[1..];
                    '#'
                }
                _ => ' ',
            };
            alts.push(Alt::Literal { ident, mult });
        }
        rest = rest.trim_start_matches([' ', '\t', '\n', '\r', '\x0C']);
        if rest.is_empty() {
            break;
        }
        rest = rest.strip_prefix('|')?;
    }
    (!alts.is_empty()).then_some(Some(alts))
}

/// Validate and unquote the `syntax` descriptor value of `@property` (must be a
/// single CSS `<string>` whose content is a valid `<syntax>`).
pub fn parse_quoted_syntax_descriptor(raw: &str) -> Option<String> {
    let clean = strip_css_comments(raw);
    let t = trim_css_ws(&clean);
    let (unq, rest) = parse_css_string_token(t, false)?;
    if !trim_css_ws(rest).is_empty() {
        return None;
    }
    parse_syntax(&unq)?;
    Some(unq)
}

/// Validate and extract the inner URL string of a CSS `url(...)` token/function
/// per CSS Syntax 3 §4.3.6 (rejecting bad-url tokens like `url(moo '')`).
pub fn extract_valid_url_inner(v: &str) -> Option<String> {
    let t = trim_css_ws(v);
    if t.len() < 5 || !t.as_bytes()[..4].eq_ignore_ascii_case(b"url(") || !t.ends_with(')') {
        return None;
    }
    let inner = trim_css_ws(&t[4..t.len() - 1]);
    if inner.is_empty() {
        return Some(String::new());
    }
    if inner.starts_with('"') || inner.starts_with('\'') {
        let (decoded, rest) = parse_css_string_token(inner, false)?;
        return trim_css_ws(rest).is_empty().then_some(decoded);
    }
    // Unquoted <url-token>: no unescaped whitespace, quotes, `(`, or non-printable chars.
    let mut out = String::with_capacity(inner.len());
    let mut rest = inner;
    while !rest.is_empty() {
        let b = rest.as_bytes()[0];
        if is_css_ws(b)
            || matches!(b, b'"' | b'\'' | b'(' | b')' | 0x00..=0x08 | 0x0B | 0x0E..=0x1F | 0x7F)
        {
            return None;
        }
        if b == b'\\' {
            let (ch, r) = decode_escape(&rest[1..])?;
            out.push(ch);
            rest = r;
            continue;
        }
        let ch = rest.chars().next()?;
        out.push(ch);
        rest = &rest[ch.len_utf8()..];
    }
    Some(out)
}

/// Check whether a raw value contains `var(` outside strings/comments.
pub(crate) fn contains_var_fn(s: &str) -> bool {
    let bytes = s.as_bytes();
    let mut i = 0usize;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == q || matches!(b, b'\n' | b'\r' | 0x0C) {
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
        if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i += 2;
            while i < bytes.len() {
                if bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/') {
                    i += 2;
                    break;
                }
                i += 1;
            }
            continue;
        }
        if i + 4 <= bytes.len()
            && bytes[i..i + 4].eq_ignore_ascii_case(b"var(")
            && (i == 0
                || !(bytes[i - 1].is_ascii_alphanumeric()
                    || bytes[i - 1] == b'-'
                    || bytes[i - 1] == b'_'))
        {
            return true;
        }
        i += 1;
    }
    false
}

/// Check whether a token stream contains any dimension unit in `units` outside strings.
pub(crate) fn contains_unit_in(v: &str, units: &[&str]) -> bool {
    let clean = strip_css_comments(v);
    let bytes = clean.as_bytes();
    let mut i = 0usize;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == q || matches!(b, b'\n' | b'\r' | 0x0C) {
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
        // Start of a potential number/dimension token (not preceded by ident char).
        let prev_ident = i > 0
            && (bytes[i - 1].is_ascii_alphanumeric()
                || bytes[i - 1] == b'_'
                || bytes[i - 1] == b'-');
        if !prev_ident
            && (b.is_ascii_digit()
                || (b == b'.' && bytes.get(i + 1).is_some_and(|n| n.is_ascii_digit()))
                || ((b == b'+' || b == b'-')
                    && bytes
                        .get(i + 1)
                        .is_some_and(|n| n.is_ascii_digit() || *n == b'.')))
        {
            let mut end = i;
            while end < bytes.len()
                && !is_css_ws(bytes[end])
                && !matches!(
                    bytes[end],
                    b',' | b'(' | b')' | b'[' | b']' | b'{' | b'}' | b'*' | b'/' | b';'
                )
            {
                if end > i
                    && (bytes[end] == b'+' || bytes[end] == b'-')
                    && !matches!(bytes[end - 1], b'e' | b'E')
                {
                    break;
                }
                end += 1;
            }
            let tok = &clean[i..end];
            if let Some((_, u)) = super::props::split_num(tok) {
                if units.contains(&u.to_ascii_lowercase().as_str()) {
                    return true;
                }
            }
            i = end;
            continue;
        }
        i += 1;
    }
    false
}

/// Validate a universal (`*`) `initial-value` / `initialValue` against CSS
/// `<declaration-value>` + no CSS-wide keyword + no `var()`.
pub fn is_valid_universal_initial(raw: &str) -> bool {
    let clean = strip_css_comments(raw);
    let trimmed = trim_css_ws(&clean);
    if is_css_wide(trimmed) || contains_var_fn(&clean) {
        return false;
    }
    let bytes = clean.as_bytes();
    let mut stack: Vec<u8> = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        match b {
            b'"' | b'\'' => {
                // Bad string (unescaped newline) is invalid; EOF-closed string is valid.
                let Some((_, rest)) = parse_css_string_token(&clean[i..], true) else {
                    return false;
                };
                i = bytes.len() - rest.len();
            }
            b'(' | b'[' | b'{' => {
                stack.push(b);
                i += 1;
            }
            b')' => {
                if stack.pop() != Some(b'(') {
                    return false;
                }
                i += 1;
            }
            b']' => {
                if stack.pop() != Some(b'[') {
                    return false;
                }
                i += 1;
            }
            b'}' => {
                if stack.pop() != Some(b'{') {
                    return false;
                }
                i += 1;
            }
            b';' | b'!' if stack.is_empty() => return false,
            _ => {
                if i + 4 <= bytes.len()
                    && bytes[i..i + 4].eq_ignore_ascii_case(b"url(")
                    && (i == 0
                        || !(bytes[i - 1].is_ascii_alphanumeric()
                            || bytes[i - 1] == b'-'
                            || bytes[i - 1] == b'_'))
                {
                    // Find matching ')' for url(...) token check.
                    let mut j = i + 4;
                    let mut q: Option<u8> = None;
                    let mut closed = false;
                    while j < bytes.len() {
                        let c = bytes[j];
                        if let Some(qc) = q {
                            if c == b'\\' && j + 1 < bytes.len() {
                                j += 2;
                                continue;
                            }
                            if matches!(c, b'\n' | b'\r' | 0x0C) {
                                return false;
                            }
                            if c == qc {
                                q = None;
                            }
                            j += 1;
                            continue;
                        }
                        if c == b'"' || c == b'\'' {
                            q = Some(c);
                            j += 1;
                            continue;
                        }
                        if c == b')' {
                            closed = true;
                            j += 1;
                            break;
                        }
                        j += 1;
                    }
                    if closed && extract_valid_url_inner(&clean[i..j]).is_none() {
                        return false;
                    }
                    i = j;
                    continue;
                }
                i += 1;
            }
        }
    }
    true
}

/// Validate a CSS transform function name and its non-empty argument count.
pub(crate) fn is_valid_transform_fn_name_and_arity(name: &str, arg_count: usize) -> bool {
    let low = name.to_ascii_lowercase();
    match low.as_str() {
        "matrix" => arg_count == 6,
        "matrix3d" => arg_count == 16,
        "translate" | "scale" | "skew" => arg_count == 1 || arg_count == 2,
        "translatex" | "translatey" | "translatez" | "scalex" | "scaley" | "scalez" | "rotate"
        | "rotatex" | "rotatey" | "rotatez" | "skewx" | "skewy" | "perspective" => arg_count == 1,
        "translate3d" | "scale3d" => arg_count == 3,
        "rotate3d" => arg_count == 4,
        _ => false,
    }
}

/// Validate `raw_initial` against `syntax` per CSS Properties & Values 1.
/// Returns `Ok(computed_or_raw)` on success, or `Err(reason)` on failure.
pub fn validate_initial_value(syntax: &str, raw_initial: &str) -> Result<String, &'static str> {
    let Some(parsed) = parse_syntax(syntax) else {
        return Err("The syntax provided is not a valid custom property syntax.");
    };
    let Some(alts) = parsed else {
        return if is_valid_universal_initial(raw_initial) {
            Ok(raw_initial.to_string())
        } else {
            Err("The initial value provided does not parse for the given syntax.")
        };
    };
    let clean = strip_css_comments(raw_initial);
    let trimmed = trim_css_ws(&clean);
    if trimmed.is_empty() || is_css_wide(trimmed) || contains_var_fn(&clean) {
        return Err("The initial value provided does not parse for the given syntax.");
    }
    if !has_no_top_semi_or_bang(&clean) {
        return Err("The initial value provided does not parse for the given syntax.");
    }
    if contains_unit_in(&clean, FONT_CONTAINER_LEN) {
        return Err("The initial value provided is not computationally independent.");
    }
    let ctx = super::props_compute::PropComputeCtx::default();
    match super::props_compute::compute_registered_value(&alts, trimmed, &ctx) {
        Some(norm) => Ok(norm),
        None => Err("The initial value provided does not parse for the given syntax."),
    }
}

fn has_no_top_semi_or_bang(s: &str) -> bool {
    let bytes = s.as_bytes();
    let mut depth = 0i32;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'"' || b == b'\'' {
            let Some((_, rest)) = parse_css_string_token(&s[i..], true) else {
                return false;
            };
            i = bytes.len() - rest.len();
            continue;
        }
        match b {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => {
                depth -= 1;
                if depth < 0 {
                    return false;
                }
            }
            b';' | b'!' if depth == 0 => return false,
            _ => {}
        }
        i += 1;
    }
    depth == 0
}

/// Validate a JS `CSS.registerProperty({ name })` string (`<custom-property-name>`).
/// Unlike CSS `@property` preludes, JS strings are NOT CSS-unescaped (e.g.
/// `'--name2, no need for escapes'` is valid, while `'\\--name'` is invalid).
pub fn is_valid_js_custom_property_name(name: &str) -> bool {
    name.starts_with("--") && name.len() > 2
}

/// Split a descriptor block (such as `@property { ... }`) on top-level `;`
/// while preserving balanced `()`, `[]`, and `{}` blocks inside descriptor
/// values (e.g. `initial-value: foo(){};`).
fn split_descriptor_decls(body: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let bytes = body.as_bytes();
    let mut i = 0usize;
    let mut start = 0usize;
    let mut depth = 0i32;
    let mut quote: Option<u8> = None;
    let push_chunk = |chunk: &str, out: &mut Vec<(String, String)>| {
        let cb = chunk.as_bytes();
        let mut j = 0usize;
        let mut d = 0i32;
        let mut q: Option<u8> = None;
        while j < cb.len() {
            let b = cb[j];
            if let Some(qc) = q {
                if b == b'\\' && j + 1 < cb.len() {
                    j += 2;
                    continue;
                }
                if b == qc {
                    q = None;
                }
                j += 1;
                continue;
            }
            if b == b'/' && cb.get(j + 1) == Some(&b'*') {
                j += 2;
                while j < cb.len() {
                    if cb[j] == b'*' && cb.get(j + 1) == Some(&b'/') {
                        j += 2;
                        break;
                    }
                    j += 1;
                }
                continue;
            }
            match b {
                b'"' | b'\'' => q = Some(b),
                b'(' | b'[' | b'{' => d += 1,
                b')' | b']' | b'}' => d = (d - 1).max(0),
                b':' if d == 0 => {
                    let k = chunk[..j].trim();
                    let v = chunk[j + 1..].trim();
                    if !k.is_empty() {
                        out.push((k.to_string(), v.to_string()));
                    }
                    return;
                }
                _ => {}
            }
            j += 1;
        }
    };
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
        if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i += 2;
            while i < bytes.len() {
                if bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/') {
                    i += 2;
                    break;
                }
                i += 1;
            }
            continue;
        }
        match b {
            b'"' | b'\'' => quote = Some(b),
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth = (depth - 1).max(0),
            b';' if depth == 0 => {
                push_chunk(&body[start..i], &mut out);
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    if start < body.len() {
        push_chunk(&body[start..], &mut out);
    }
    out
}

/// Parse and validate an `@property <prelude> { <body> }` rule according to
/// CSS Properties & Values 1 (2025).
/// - Invalid prelude (not a single `<dashed-ident>`): returns `None`.
/// - Invalid `syntax` or `inherits` descriptor: ignored (keeps default/previous).
/// - Invalid final `initial-value` descriptor: invalidates the whole rule (`None`).
pub fn parse_at_property_rule(prelude: &str, body: &str) -> Option<ParsedAtProperty> {
    let name = parse_single_ident(prelude)?;
    if !name.starts_with("--") || name.len() <= 2 {
        return None;
    }
    let mut syntax = "*".to_string();
    let mut inherits = true;
    let mut initial_raw: Option<String> = None;
    for (k, v) in split_descriptor_decls(body) {
        let key = k.trim().to_ascii_lowercase();
        match key.as_str() {
            "syntax" => {
                if let Some(syn) = parse_quoted_syntax_descriptor(&v) {
                    syntax = syn;
                }
            }
            "inherits" => {
                let clean = strip_css_comments(&v);
                match trim_css_ws(&clean).to_ascii_lowercase().as_str() {
                    "true" => inherits = true,
                    "false" => inherits = false,
                    _ => {}
                }
            }
            "initial-value" => {
                initial_raw = Some(v.trim().to_string());
            }
            _ => {}
        }
    }
    if let Some(ref iv) = initial_raw {
        validate_initial_value(&syntax, iv).ok()?;
    }
    Some(ParsedAtProperty {
        name,
        syntax,
        inherits,
        initial_value: initial_raw,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wave_s_p1_24_strip_css_comments_preserves_multibyte_utf8_in_quotes() {
        let raw = r#""你好/*保留*/世界"/*删除*/"中文测试""#;
        let out = strip_css_comments(raw);
        assert_eq!(out, r#""你好/*保留*/世界" "中文测试""#);
    }
}
