//! `var()` substitution and custom-property cycle/fallback resolution
//! (CSS Custom Properties for Cascading Variables Level 1).

use std::borrow::Cow;
use std::collections::HashMap;

use rustc_hash::{FxHashMap, FxHashSet};

use crate::CustomProps;

/// Cap on a fully substituted value. Exceeding it (e.g. the exponential
/// `--b: var(--a) var(--a); --c: var(--b) var(--b); …` blow-up) makes the
/// value invalid at computed-value time instead of exhausting memory.
const MAX_SUBSTITUTED_LEN: usize = 64 * 1024;

/// Maximum acyclic custom-property dependency chain depth resolved on the
/// native stack (prevents stack overflow on thousands of chained `--v{i}: var(--v{i-1})`).
const MAX_CUSTOM_CHAIN_DEPTH: usize = 128;
const MAX_CUSTOM_RESOLVE_STEPS: usize = 65_536;

/// Strip CSS `/* ... */` comments outside quoted strings and escapes,
/// preserving all UTF-8 byte sequences verbatim (both inside and outside quotes).
pub(crate) fn strip_css_comments(s: &str) -> Cow<'_, str> {
    if !s.contains("/*") {
        return Cow::Borrowed(s);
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
                // Skip the backslash plus the entire next UTF-8 scalar value.
                i += 1;
                i += s[i..].chars().next().map_or(1, char::len_utf8);
            } else {
                if b == q {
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
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            out.push_str(&s[chunk_start..i]);
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            if i + 1 < bytes.len() {
                i += 2;
            } else {
                i = bytes.len();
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
    Cow::Owned(out)
}

/// Validate a CSS `<custom-property-name>` (`<dashed-ident>` other than bare `--`).
pub(crate) fn is_valid_custom_prop_name(name: &str) -> bool {
    if name.len() <= 2 || !name.starts_with("--") {
        return false;
    }
    let bytes = name.as_bytes();
    let mut i = 2;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' {
            if i + 1 >= bytes.len() {
                return false;
            }
            i += 2;
            continue;
        }
        if b.is_ascii_whitespace()
            || matches!(
                b,
                b'{' | b'}' | b'[' | b']' | b'(' | b')' | b';' | b',' | b':' | b'!' | b'"' | b'\''
            )
        {
            return false;
        }
        i += 1;
    }
    true
}

/// Quote-aware fallback for [`find_fn_ci`] when quotes precede a candidate match.
fn find_fn_ci_quoted(bytes: &[u8], needle: &[u8]) -> Option<usize> {
    let nlen = needle.len();
    let mut quote: Option<u8> = None;
    let mut i = 0usize;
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
        if i + nlen <= bytes.len() && bytes[i..i + nlen].eq_ignore_ascii_case(needle) {
            let preceded_by_ident = i > 0 && {
                let p = bytes[i - 1];
                p.is_ascii_alphanumeric() || p == b'-' || p == b'_' || p >= 0x80
            };
            if !preceded_by_ident {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

/// ASCII case-insensitive search for `"var("` or `"ident("` outside quoted
/// strings and identifier prefixes.
fn find_fn_ci(s: &str, needle: &[u8]) -> Option<usize> {
    let bytes = s.as_bytes();
    let nlen = needle.len();
    if bytes.len() < nlen {
        return None;
    }
    let last = needle[nlen - 1];
    let mut pos = bytes.iter().position(|&b| b == last)?;
    loop {
        if pos + 1 >= nlen {
            let cand = pos + 1 - nlen;
            if bytes[cand..=pos].eq_ignore_ascii_case(needle) {
                let preceded_by_ident = cand > 0 && {
                    let p = bytes[cand - 1];
                    p.is_ascii_alphanumeric() || p == b'-' || p == b'_' || p >= 0x80
                };
                if !preceded_by_ident {
                    if !bytes[..cand].iter().any(|&b| b == b'"' || b == b'\'') {
                        return Some(cand);
                    }
                    return find_fn_ci_quoted(bytes, needle);
                }
            }
        }
        pos += 1 + bytes[pos + 1..].iter().position(|&b| b == last)?;
    }
}

fn find_var_ci(s: &str) -> Option<usize> {
    find_fn_ci(s, b"var(")
}

fn find_ident_ci(s: &str) -> Option<usize> {
    find_fn_ci(s, b"ident(")
}

/// Unwrap a CSS Values 5 `{...}`-wrapped component function argument.
/// Returns `Ok((inner, was_braced))` or `Err(())` if a top-level `{...}` block
/// is mixed with other tokens.
fn unwrap_braced_arg(raw: &str) -> Result<(&str, bool), ()> {
    let trimmed = raw.trim();
    let bytes = trimmed.as_bytes();
    let mut depth_paren = 0usize;
    let mut depth_bracket = 0usize;
    let mut depth_brace = 0usize;
    let mut quote: Option<u8> = None;
    let mut top_brace_span: Option<(usize, usize)> = None;
    let mut i = 0usize;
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
        if b == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        match b {
            b'"' | b'\'' => quote = Some(b),
            b'(' => depth_paren += 1,
            b')' => depth_paren = depth_paren.saturating_sub(1),
            b'[' => depth_bracket += 1,
            b']' => depth_bracket = depth_bracket.saturating_sub(1),
            b'{' => {
                if depth_paren == 0 && depth_bracket == 0 && depth_brace == 0 {
                    if top_brace_span.is_some() {
                        return Err(());
                    }
                    top_brace_span = Some((i, usize::MAX));
                }
                depth_brace += 1;
            }
            b'}' => {
                if depth_brace == 0 {
                    return Err(());
                }
                depth_brace -= 1;
                if depth_paren == 0
                    && depth_bracket == 0
                    && depth_brace == 0
                    && let Some((_, ref mut end)) = top_brace_span
                {
                    *end = i;
                }
            }
            _ => {}
        }
        i += 1;
    }
    if let Some((start, end)) = top_brace_span {
        if start == 0 && end + 1 == bytes.len() {
            Ok((&trimmed[1..end], true))
        } else {
            Err(())
        }
    } else {
        Ok((raw, false))
    }
}

/// Unwrap a CSS Values 5 `{...}`-wrapped fallback argument ONLY when the
/// argument starts with a `{}` block. Non-leading `{}` blocks (e.g.,
/// `var(--missing, [a] {b})`) remain valid `<declaration-value>` tokens per
/// CSS Variables 1.
fn unwrap_braced_fallback(raw: &str) -> Result<(&str, bool), ()> {
    if raw.trim_start().starts_with('{') {
        unwrap_braced_arg(raw)
    } else {
        Ok((raw, false))
    }
}

/// Parse one `var(...)` call starting at `start` (pointing at `v` of `var(`).
/// Returns `(raw_name_arg, optional_raw_fallback, next_byte_offset_after_call)`.
///
/// Enforces CSS Variables 1/2 + CSS Values 5 + CSS Syntax 3 rules:
/// - Tracks balanced `()`, `[]`, `{}` and strings across both arguments.
/// - Supports `{...}`-wrapped name arguments and substitution functions (`var()`,
///   `ident()`) inside the name argument (CSS Variables 2).
/// - Rejects mismatched closing delimiters, top-level `;` or `!`, empty name
///   arguments, and `{...}` mixed with other tokens at top level.
/// - Auto-closes missing `)` at EOF per CSS Syntax 3 §5.4.8.
#[inline]
fn parse_var_call(rest: &str, start: usize) -> Option<(&str, Option<&str>, usize)> {
    let bytes = rest.as_bytes();
    let len = bytes.len();
    let mut i = start + 4;

    // Fast ASCII path for the 98% case: `var(--ident)` or `var(--ident, simple-fallback)`
    // with no quotes, escapes, or nested delimiters. Avoids initializing the
    // 32-byte delimiter stack, `Vec<u8>`, and full token state machine.
    while i < len && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    if i + 2 < len && bytes[i] == b'-' && bytes[i + 1] == b'-' {
        let name_start = i;
        i += 2;
        while i < len {
            let b = bytes[i];
            if b.is_ascii_alphanumeric() || b == b'-' || b == b'_' {
                i += 1;
            } else {
                break;
            }
        }
        let name_end = i;
        if name_end > name_start + 2 {
            while i < len && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < len {
                let delim = bytes[i];
                if delim == b')' {
                    return Some((&rest[name_start..name_end], None, i + 1));
                }
                if delim == b',' {
                    let fb_start = i + 1;
                    let mut j = fb_start;
                    let mut simple_fb = true;
                    while j < len {
                        let b = bytes[j];
                        if b == b')' {
                            return Some((
                                &rest[name_start..name_end],
                                Some(&rest[fb_start..j]),
                                j + 1,
                            ));
                        }
                        if matches!(
                            b,
                            b'(' | b'[' | b']' | b'{' | b'}' | b'"' | b'\'' | b'\\' | b';' | b'!'
                        ) {
                            simple_fb = false;
                            break;
                        }
                        j += 1;
                    }
                    if simple_fb {
                        // Auto-close missing `)` at EOF per CSS Syntax 3 §5.4.8.
                        return Some((
                            &rest[name_start..name_end],
                            Some(&rest[fb_start..len]),
                            len,
                        ));
                    }
                }
            } else {
                return Some((&rest[name_start..name_end], None, len));
            }
        }
    }

    parse_var_call_slow(rest, start)
}

#[cold]
fn parse_var_call_slow(rest: &str, start: usize) -> Option<(&str, Option<&str>, usize)> {
    let bytes = rest.as_bytes();
    let mut inline_stack = [0u8; 32];
    inline_stack[0] = b'(';
    let mut inline_len = 1usize;
    let mut overflow: Vec<u8> = Vec::new();
    let mut quote: Option<u8> = None;
    let mut comma_idx: Option<usize> = None;
    let mut saw_brace_in_name = false;
    let mut i = start + 4;
    let mut end: Option<usize> = None;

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
        if b == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        match b {
            b'"' | b'\'' => quote = Some(b),
            b'(' | b'[' | b'{' => {
                if b == b'{' && comma_idx.is_none() {
                    saw_brace_in_name = true;
                }
                if inline_len < inline_stack.len() && overflow.is_empty() {
                    inline_stack[inline_len] = b;
                    inline_len += 1;
                } else {
                    overflow.push(b);
                }
            }
            b')' => {
                let top = if !overflow.is_empty() {
                    overflow.last().copied()
                } else if inline_len > 0 {
                    Some(inline_stack[inline_len - 1])
                } else {
                    None
                };
                if top != Some(b'(') {
                    return None;
                }
                if !overflow.is_empty() {
                    overflow.pop();
                } else {
                    inline_len -= 1;
                }
                if inline_len == 0 && overflow.is_empty() {
                    end = Some(i);
                    break;
                }
            }
            b']' => {
                let top = if !overflow.is_empty() {
                    overflow.last().copied()
                } else if inline_len > 0 {
                    Some(inline_stack[inline_len - 1])
                } else {
                    None
                };
                if top != Some(b'[') {
                    return None;
                }
                if !overflow.is_empty() {
                    overflow.pop();
                } else {
                    inline_len -= 1;
                }
            }
            b'}' => {
                if comma_idx.is_none() {
                    saw_brace_in_name = true;
                }
                let top = if !overflow.is_empty() {
                    overflow.last().copied()
                } else if inline_len > 0 {
                    Some(inline_stack[inline_len - 1])
                } else {
                    None
                };
                if top != Some(b'{') {
                    return None;
                }
                if !overflow.is_empty() {
                    overflow.pop();
                } else {
                    inline_len -= 1;
                }
            }
            b',' if inline_len == 1 && overflow.is_empty() && comma_idx.is_none() => {
                comma_idx = Some(i);
            }
            b';' if inline_len == 1 && overflow.is_empty() => {
                // Top-level semicolon inside var() is invalid.
                return None;
            }
            b'!' if inline_len == 1 && overflow.is_empty() => {
                // Top-level `!` (e.g. `!important` inside var()) is invalid.
                return None;
            }
            _ => {}
        }
        i += 1;
    }

    let (inner_end, next_offset) = match end {
        Some(pos) => (pos, pos + 1),
        None => {
            if inline_stack[..inline_len]
                .iter()
                .chain(overflow.iter())
                .any(|&d| d == b'[' || d == b'{')
            {
                return None;
            }
            (bytes.len(), bytes.len())
        }
    };

    let (name_raw, fallback_raw) = match comma_idx {
        Some(ci) => (&rest[start + 4..ci], Some(&rest[ci + 1..inner_end])),
        None => (&rest[start + 4..inner_end], None),
    };
    let unwrapped_name = if saw_brace_in_name {
        unwrap_braced_arg(name_raw).ok()?.0
    } else {
        name_raw
    };
    let trimmed_name = unwrapped_name.trim();
    if trimmed_name.is_empty() {
        return None;
    }
    Some((trimmed_name, fallback_raw, next_offset))
}

/// Parse-time syntax validation for every `var(...)` call in a CSS declaration
/// value (CSS Variables 1/2 + CSS Values 5): rejects empty name arguments
/// (`var()`, `var({})`, `var(, 10px)`), `{...}` mixed with other tokens in the
/// name argument (`var(--x {--y})`, `var({--x} --y)`), top-level `;`/`!`, and
/// mismatched delimiters.
pub fn is_valid_var_syntax(value: &str) -> bool {
    fn check(s: &str, depth: usize) -> bool {
        if depth > 16 {
            return false;
        }
        let clean = strip_css_comments(s);
        let mut rest = clean.as_ref();
        while let Some(start) = find_var_ci(rest) {
            let Some((name_arg, fallback, next_offset)) = parse_var_call(rest, start) else {
                return false;
            };
            if find_var_ci(name_arg).is_some() && !check(name_arg, depth + 1) {
                return false;
            }
            if let Some(fb) = fallback {
                let Ok((unwrapped_fb, _)) = unwrap_braced_fallback(fb) else {
                    return false;
                };
                if find_var_ci(unwrapped_fb).is_some() && !check(unwrapped_fb, depth + 1) {
                    return false;
                }
            }
            rest = &rest[next_offset..];
        }
        true
    }
    check(value, 0)
}

/// Extract the 64-bit Bloom bitmask of all custom property names (`--*`)
/// referenced by `var(...)` calls inside `value` (including nested fallbacks).
/// Returns `u64::MAX` conservatively for dynamic `var(var(...))` / `var(ident(...))`
/// or syntax edge cases so callers never miss a dependency.
pub(crate) fn extract_var_ref_mask(value: &str) -> u64 {
    fn scan(s: &str, depth: usize, mask: &mut u64) {
        if depth > 16 || *mask == u64::MAX {
            *mask = u64::MAX;
            return;
        }
        let clean = strip_css_comments(s);
        let mut rest = clean.as_ref();
        while let Some(start) = find_var_ci(rest) {
            let Some((name_arg, fallback, next_offset)) = parse_var_call(rest, start) else {
                *mask = u64::MAX;
                return;
            };
            if name_arg.as_bytes().contains(&b'(') {
                *mask = u64::MAX;
                return;
            }
            if is_valid_custom_prop_name(name_arg) {
                *mask |= crate::custom_props::custom_prop_bloom_bit(name_arg);
            } else {
                *mask = u64::MAX;
                return;
            }
            if let Some(fb) = fallback
                && fb.as_bytes().contains(&b'(')
            {
                scan(fb, depth + 1, mask);
                if *mask == u64::MAX {
                    return;
                }
            }
            rest = &rest[next_offset..];
        }
    }
    let mut mask = 0u64;
    scan(value, 0, &mut mask);
    mask
}

/// Normalize a `var()` fallback slice: preserve `" "` for whitespace-only
/// fallbacks (`var(--missing, )`), and trim surrounding padding around
/// non-empty tokens (`var(--missing, red)` -> `"red"`), preserving balanced
/// blocks (`[a] {b}`, `{a: 1}`) verbatim per CSS Variables 1 `<declaration-value>`.
fn normalize_fallback(fb: &str) -> Option<&str> {
    let (unwrapped, _) = unwrap_braced_fallback(fb).ok()?;
    let trimmed = unwrapped.trim();
    if trimmed.is_empty() && !unwrapped.is_empty() {
        Some(" ")
    } else {
        Some(trimmed)
    }
}

#[inline]
fn substitute_ident_fns_owned(s: String, fonts: Option<&super::FontCtx>) -> Option<String> {
    if !s.as_bytes().contains(&b'(') || find_ident_ci(&s).is_none() {
        return Some(s);
    }
    substitute_ident_fns(&s, fonts)
}

/// Evaluate CSS Values 5 `ident(...)` functions in `s` (joining string,
/// integer/`calc(<integer>)`, and ident components into a single `<ident>`).
fn substitute_ident_fns(s: &str, fonts: Option<&super::FontCtx>) -> Option<String> {
    if find_ident_ci(s).is_none() {
        return Some(s.to_string());
    }
    let default_fonts = super::FontCtx::default();
    let fctx = fonts.unwrap_or(&default_fonts);
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(start) = find_ident_ci(rest) {
        out.push_str(&rest[..start]);
        let bytes = rest.as_bytes();
        let mut depth = 1usize;
        let mut quote: Option<u8> = None;
        let mut i = start + 6;
        let mut close = None;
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
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            match b {
                b'"' | b'\'' => quote = Some(b),
                b'(' => depth += 1,
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        close = Some(i);
                        break;
                    }
                }
                _ => {}
            }
            i += 1;
        }
        let close_pos = close?;
        let args_str = &rest[start + 6..close_pos];
        let joined = eval_ident_args(args_str, fctx)?;
        if out.chars().last().is_some_and(|p| {
            joined
                .chars()
                .next()
                .is_some_and(|n| tokens_would_merge(p, n))
        }) {
            out.push(' ');
        }
        out.push_str(&joined);
        rest = &rest[close_pos + 1..];
        if !rest.is_empty()
            && out.chars().last().is_some_and(|p| {
                rest.chars()
                    .next()
                    .is_some_and(|n| tokens_would_merge(p, n))
            })
        {
            out.push(' ');
        }
    }
    out.push_str(rest);
    Some(out)
}

fn eval_ident_args(raw: &str, fonts: &super::FontCtx) -> Option<String> {
    let mut parts: Vec<&str> = Vec::new();
    let bytes = raw.as_bytes();
    let n = bytes.len();
    let mut i = 0usize;
    while i < n {
        while i < n && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= n {
            break;
        }
        let start = i;
        if bytes[i] == b'"' || bytes[i] == b'\'' {
            let q = bytes[i];
            i += 1;
            while i < n {
                if bytes[i] == b'\\' && i + 1 < n {
                    i += 2;
                    continue;
                }
                if bytes[i] == q {
                    i += 1;
                    break;
                }
                i += 1;
            }
            parts.push(&raw[start..i]);
        } else {
            let mut paren = 0usize;
            let mut quote: Option<u8> = None;
            while i < n {
                let b = bytes[i];
                if let Some(q) = quote {
                    if b == b'\\' && i + 1 < n {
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
                    b'"' | b'\'' => quote = Some(b),
                    b'(' => paren += 1,
                    b')' => {
                        if paren == 0 {
                            return None;
                        }
                        paren -= 1;
                    }
                    _ if paren == 0 && b.is_ascii_whitespace() => break,
                    _ => {}
                }
                i += 1;
            }
            parts.push(&raw[start..i]);
        }
    }
    if parts.is_empty() {
        return None;
    }
    let mut out = String::new();
    for tok in parts {
        if (tok.starts_with('"') && tok.ends_with('"') && tok.len() >= 2)
            || (tok.starts_with('\'') && tok.ends_with('\'') && tok.len() >= 2)
        {
            out.push_str(&tok[1..tok.len() - 1]);
        } else if let Ok(iv) = tok.parse::<i64>() {
            out.push_str(&iv.to_string());
        } else if tok.contains('(') && tok.ends_with(')') {
            let expr = if tok.len() >= 6 && tok.as_bytes()[..5].eq_ignore_ascii_case(b"calc(") {
                &tok[5..tok.len() - 1]
            } else {
                tok
            };
            let probe = format!("1px * ({expr})");
            let super::Length::Px(px) = super::calc::eval_calc_with(&probe, fonts, None)? else {
                return None;
            };
            if !px.is_finite() {
                return None;
            }
            out.push_str(&(px.round() as i64).to_string());
        } else if tok
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || !c.is_ascii())
        {
            out.push_str(tok);
        } else {
            return None;
        }
    }
    (!out.is_empty()).then_some(out)
}

/// True when concatenating `prev` directly before `next` would glue two CSS
/// tokens into one (e.g. `20` + `px` -> `20px`, `20` + `%` -> `20%`,
/// `23px` + `59px` -> `23px59px`).
fn tokens_would_merge(prev: char, next: char) -> bool {
    let prev_tok = prev.is_ascii_alphanumeric() || prev == '_' || prev == '-' || !prev.is_ascii();
    let next_tok = next.is_ascii_alphanumeric()
        || next == '_'
        || next == '-'
        || next == '%'
        || next == '('
        || !next.is_ascii();
    prev_tok && next_tok
}

fn push_separated(out: &mut String, piece: &str) {
    if piece.is_empty() {
        return;
    }
    if let (Some(prev), Some(first)) = (out.chars().last(), piece.chars().next())
        && tokens_would_merge(prev, first)
    {
        out.push(' ');
    }
    out.push_str(piece);
}

/// Replace every `var(--name[, fallback])` in `value` using `custom`.
/// `None` when any reference is unresolvable (no such property AND no
/// usable fallback) or has invalid `var()` syntax — the caller then drops
/// the declaration (IACVT).
pub fn substitute_vars(value: &str, custom: &CustomProps, depth: usize) -> Option<String> {
    const MAX_DEPTH: usize = 16;
    if depth > MAX_DEPTH {
        return None;
    }
    let clean = strip_css_comments(value);
    let value = clean.as_ref();
    if !value.as_bytes().contains(&b'(') {
        return Some(value.to_string());
    }
    let Some(first_start) = find_var_ci(value) else {
        return substitute_ident_fns(value, None);
    };
    // Exact single-`var(...)` fast path (e.g. `color: var(--fg)`): avoid
    // allocating an intermediate `out` buffer and redundant `ident()` copy.
    if first_start == 0 {
        let (name_arg, fallback, next_offset) = parse_var_call(value, 0)?;
        if next_offset == value.len() {
            let name_has_sub = name_arg.as_bytes().contains(&b'(')
                && (find_var_ci(name_arg).is_some() || find_ident_ci(name_arg).is_some());
            let resolved_name: Option<Cow<'_, str>> = if name_has_sub {
                substitute_vars(name_arg, custom, depth + 1)
                    .map(|s| Cow::Owned(s.trim().to_string()))
                    .filter(|s| is_valid_custom_prop_name(s))
            } else {
                if !is_valid_custom_prop_name(name_arg) {
                    return None;
                }
                Some(Cow::Borrowed(name_arg))
            };
            let resolved = match resolved_name
                .as_deref()
                .and_then(|n| super::props::lookup_cow(custom, n))
            {
                Some(raw_val) => {
                    if !raw_val.as_bytes().contains(&b'(') && !raw_val.contains("/*") {
                        Some(raw_val.into_owned())
                    } else {
                        substitute_vars(&raw_val, custom, depth + 1)
                    }
                }
                None => {
                    let f = fallback?;
                    let norm = normalize_fallback(f)?;
                    substitute_vars(norm, custom, depth + 1)
                }
            }?;
            if resolved.len() > MAX_SUBSTITUTED_LEN {
                return None;
            }
            return substitute_ident_fns_owned(resolved, None);
        }
    }
    let mut out = String::with_capacity(value.len());
    let mut rest = value;
    let mut next_start = Some(first_start);
    loop {
        let Some(start) = next_start else {
            push_separated(&mut out, rest);
            break;
        };
        let (name_arg, fallback, next_offset) = parse_var_call(rest, start)?;
        let name_has_sub = name_arg.as_bytes().contains(&b'(')
            && (find_var_ci(name_arg).is_some() || find_ident_ci(name_arg).is_some());
        let resolved_name: Option<Cow<'_, str>> = if name_has_sub {
            substitute_vars(name_arg, custom, depth + 1)
                .map(|s| Cow::Owned(s.trim().to_string()))
                .filter(|s| is_valid_custom_prop_name(s))
        } else {
            if !is_valid_custom_prop_name(name_arg) {
                return None;
            }
            Some(Cow::Borrowed(name_arg))
        };
        let replacement: Cow<'_, str> = match resolved_name
            .as_deref()
            .and_then(|n| super::props::lookup_cow(custom, n))
        {
            Some(v) => {
                if !v.as_bytes().contains(&b'(') && !v.contains("/*") {
                    v
                } else {
                    Cow::Owned(substitute_vars(&v, custom, depth + 1)?)
                }
            }
            None => {
                let f = fallback?;
                let norm = normalize_fallback(f)?;
                Cow::Owned(substitute_vars(norm, custom, depth + 1)?)
            }
        };
        push_separated(&mut out, &rest[..start]);
        push_separated(&mut out, &replacement);
        if out.len() > MAX_SUBSTITUTED_LEN {
            return None;
        }
        rest = &rest[next_offset..];
        next_start = find_var_ci(rest);
    }
    if out.len() > MAX_SUBSTITUTED_LEN {
        return None;
    }
    substitute_ident_fns_owned(out, None)
}

enum RState {
    Visiting,
    TooDeepAt(usize),
    Done {
        value: Option<String>,
        chain_depth: usize,
        in_cycle: bool,
    },
}

struct ResolveCtx<'a> {
    raw_custom: &'a crate::unit_cycles::RawCustomMap,
    base_custom: &'a CustomProps,
    prop_ctx: &'a super::props_compute::PropComputeCtx<'a>,
    forced_cyclic: &'a FxHashSet<String>,
    parent: Option<&'a super::ComputedStyle>,
    memo: FxHashMap<&'a str, RState>,
    visiting: Vec<&'a str>,
    cycle_members: FxHashSet<&'a str>,
    active_edges: FxHashMap<&'a str, Vec<&'a str>>,
    steps_left: usize,
}

fn can_reach(edges: &FxHashMap<&str, Vec<&str>>, from: &str, target: &str) -> bool {
    if from == target {
        return true;
    }
    let mut visited: FxHashSet<&str> = FxHashSet::default();
    let mut stack: Vec<&str> = vec![from];
    visited.insert(from);
    while let Some(cur) = stack.pop() {
        if let Some(nbrs) = edges.get(cur) {
            for &n in nbrs {
                if n == target {
                    return true;
                }
                if visited.insert(n) {
                    stack.push(n);
                }
            }
        }
    }
    false
}

#[allow(clippy::too_many_arguments)]
fn substitute_vars_resolving<'a>(
    owner: &'a str,
    value: &str,
    ctx: &mut ResolveCtx<'a>,
    depth: usize,
    custom_depth: usize,
    depth_truncated: &mut bool,
    max_sub_chain: &mut usize,
    hit_cycle: &mut bool,
) -> Option<String> {
    const MAX_DEPTH: usize = 16;
    if depth > MAX_DEPTH || custom_depth > MAX_CUSTOM_CHAIN_DEPTH {
        if custom_depth > MAX_CUSTOM_CHAIN_DEPTH {
            *depth_truncated = true;
        }
        return None;
    }
    let clean = strip_css_comments(value);
    let value = clean.as_ref();
    if !value.as_bytes().contains(&b'(') {
        return Some(value.to_string());
    }
    if find_var_ci(value).is_none() {
        return substitute_ident_fns(value, Some(ctx.prop_ctx.fonts));
    }
    let mut out = String::with_capacity(value.len());
    let mut rest = value;
    let mut failed = false;
    loop {
        let Some(start) = find_var_ci(rest) else {
            if !failed {
                push_separated(&mut out, rest);
            }
            break;
        };
        let (name_arg, fallback, next_offset) = parse_var_call(rest, start)?;
        let name_has_sub = name_arg.as_bytes().contains(&b'(')
            && (find_var_ci(name_arg).is_some() || find_ident_ci(name_arg).is_some());
        let resolved_name: Option<Cow<'_, str>> = if name_has_sub {
            substitute_vars_resolving(
                owner,
                name_arg,
                ctx,
                depth + 1,
                custom_depth,
                depth_truncated,
                max_sub_chain,
                hit_cycle,
            )
            .map(|s| Cow::Owned(s.trim().to_string()))
            .filter(|s| is_valid_custom_prop_name(s))
        } else if is_valid_custom_prop_name(name_arg) {
            Some(Cow::Borrowed(name_arg))
        } else {
            return None;
        };
        let usable_dep = if let Some(name) = resolved_name.as_deref() {
            if let Some((target_key, _)) = ctx.raw_custom.get_key_value(name) {
                let target_str = target_key.as_str();
                let nbrs = ctx.active_edges.entry(owner).or_default();
                if !nbrs.contains(&target_str) {
                    nbrs.push(target_str);
                }
            }
            let (dep_val, dep_chain, dep_trunc, dep_cycle) =
                resolve_one_custom(name, ctx, custom_depth + 1, true);
            if dep_cycle {
                *hit_cycle = true;
                // Overlapping secondary cycles (e.g. `c->d->b->c` finished
                // before `c->a->b`): `name` may already be `Done { in_cycle }`
                // while still having a live path back to `owner` (and any
                // active ancestor on `ctx.visiting`).
                if !ctx.cycle_members.contains(owner) && can_reach(&ctx.active_edges, name, owner) {
                    ctx.cycle_members.insert(owner);
                }
            }
            let eff_dep_chain = dep_chain.saturating_add(1);
            if dep_trunc || eff_dep_chain > MAX_CUSTOM_CHAIN_DEPTH {
                if dep_trunc {
                    *depth_truncated = true;
                }
                *max_sub_chain = (*max_sub_chain).max(MAX_CUSTOM_CHAIN_DEPTH + 1);
                None
            } else {
                *max_sub_chain = (*max_sub_chain).max(eff_dep_chain);
                dep_val
            }
        } else {
            None
        };
        // Per CSS Variables 1 §3, if `owner` itself participates in a cycle,
        // even a fallback cannot save it — keep scanning any remaining top-level
        // `var(...)` calls while `owner` is still on the active stack so
        // secondary / overlapping cycles through `owner` are also discovered,
        // without recursing into fallbacks once `owner` has already failed.
        if ctx.cycle_members.contains(owner) {
            failed = true;
        }
        if !failed {
            let replacement = match usable_dep {
                Some(resolved) => resolved,
                None => match fallback.and_then(normalize_fallback) {
                    Some(norm) => match substitute_vars_resolving(
                        owner,
                        norm,
                        ctx,
                        depth + 1,
                        custom_depth,
                        depth_truncated,
                        max_sub_chain,
                        hit_cycle,
                    ) {
                        Some(fb_val) => fb_val,
                        None => {
                            failed = true;
                            String::new()
                        }
                    },
                    None => {
                        failed = true;
                        String::new()
                    }
                },
            };
            if !failed {
                push_separated(&mut out, &rest[..start]);
                push_separated(&mut out, &replacement);
                if out.len() > MAX_SUBSTITUTED_LEN {
                    failed = true;
                }
            }
        }
        rest = &rest[next_offset..];
    }
    if failed || ctx.cycle_members.contains(owner) || out.len() > MAX_SUBSTITUTED_LEN {
        return None;
    }
    substitute_ident_fns_owned(out, Some(ctx.prop_ctx.fonts))
}

fn resolve_one_custom<'a>(
    name: &str,
    ctx: &mut ResolveCtx<'a>,
    custom_depth: usize,
    need_out: bool,
) -> (Option<String>, usize, bool, bool) {
    if !is_valid_custom_prop_name(name) {
        return (None, 0, false, false);
    }
    if custom_depth > MAX_CUSTOM_CHAIN_DEPTH {
        return (None, MAX_CUSTOM_CHAIN_DEPTH + 1, true, false);
    }
    if let Some((&key, st)) = ctx.memo.get_key_value(name) {
        match st {
            RState::Visiting => {
                // Mark every node on the active cycle from `name` to top of stack.
                if let Some(pos) = ctx.visiting.iter().position(|&n| n == name) {
                    for &member in &ctx.visiting[pos..] {
                        ctx.cycle_members.insert(member);
                    }
                } else {
                    ctx.cycle_members.insert(key);
                }
                return (None, 0, false, true);
            }
            RState::TooDeepAt(prev_depth) if custom_depth >= *prev_depth => {
                return (None, MAX_CUSTOM_CHAIN_DEPTH + 1, true, false);
            }
            RState::TooDeepAt(_) => {}
            RState::Done {
                value,
                chain_depth,
                in_cycle,
            } => {
                let out = if need_out {
                    match value {
                        Some(v) if v.is_empty() => None,
                        Some(v) => Some(v.clone()),
                        None => super::props::lookup_with_fonts(
                            &CustomProps::new(),
                            name,
                            ctx.prop_ctx.fonts,
                        ),
                    }
                } else {
                    None
                };
                return (out, *chain_depth, false, *in_cycle);
            }
        }
    }
    if !ctx.forced_cyclic.is_empty()
        && let Some(fc_key) = ctx.forced_cyclic.get(name)
    {
        let fc_str = fc_key.as_str();
        let val = if super::props::is_universal_registered(fc_str) {
            Some(String::new())
        } else {
            None
        };
        let var_out = if need_out {
            match &val {
                Some(v) if v.is_empty() => None,
                Some(v) => Some(v.clone()),
                None => {
                    super::props::lookup_with_fonts(&CustomProps::new(), fc_str, ctx.prop_ctx.fonts)
                }
            }
        } else {
            None
        };
        ctx.memo.insert(
            fc_str,
            RState::Done {
                value: val,
                chain_depth: 0,
                in_cycle: true,
            },
        );
        return (var_out, 0, false, true);
    }
    let Some((raw_key, entries)) = ctx
        .raw_custom
        .get_key_value(name)
        .filter(|(_, e)| !e.is_empty())
    else {
        return (
            if need_out {
                super::props::lookup_with_fonts(ctx.base_custom, name, ctx.prop_ctx.fonts)
            } else {
                None
            },
            0,
            false,
            false,
        );
    };
    let name: &'a str = raw_key.as_str();
    if ctx.steps_left == 0 {
        return (None, MAX_CUSTOM_CHAIN_DEPTH + 1, false, false);
    }
    ctx.steps_left -= 1;
    ctx.memo.insert(name, RState::Visiting);
    ctx.visiting.push(name);

    let is_registered_typed = super::props::is_registered_typed(name);
    let is_universal = super::props::is_universal_registered(name);
    let parent = ctx.parent;
    let unset_val = || -> Option<String> {
        if super::props::is_non_inherited(name) {
            None
        } else {
            parent.and_then(|p| p.custom.get(name)).cloned()
        }
    };
    let guaranteed_invalid = || -> Option<String> {
        if is_universal {
            Some(String::new())
        } else {
            None
        }
    };

    let mut depth_truncated = false;
    let mut chain_depth = 0usize;
    let mut hit_cycle = false;
    let mut cur_idx = entries.len() - 1;

    let stored = loop {
        let (cur_layer, ref raw, ref entry_base) = entries[cur_idx];
        let entry_ctx = super::props_compute::PropComputeCtx {
            base_url: entry_base.as_deref().or(ctx.prop_ctx.base_url),
            ..*ctx.prop_ctx
        };
        let stripped = strip_css_comments(raw);
        let raw_clean = stripped.as_ref();
        let trimmed = raw_clean.trim();

        if trimmed.eq_ignore_ascii_case("initial") {
            break None;
        }
        if trimmed.eq_ignore_ascii_case("inherit") {
            break ctx.parent.and_then(|p| p.custom.get(name)).cloned();
        }
        if trimmed.eq_ignore_ascii_case("unset") || trimmed.eq_ignore_ascii_case("revert") {
            break unset_val();
        }
        if trimmed.eq_ignore_ascii_case("revert-layer") {
            if let Some(prev) = entries[..cur_idx]
                .iter()
                .rposition(|(l, _, _)| *l != cur_layer)
            {
                cur_idx = prev;
                continue;
            }
            break unset_val();
        }
        if trimmed.is_empty() {
            // CSS Variables 1: `--x: ;` (or `--x:;`) is a valid empty custom
            // property computing to `" "`, NOT guaranteed-invalid.
            if !raw_clean.is_empty() {
                break match super::props::compute_registered_with_ctx(name, " ", &entry_ctx) {
                    None => Some(" ".to_string()),
                    Some(Some(computed)) => Some(computed),
                    Some(None) => unset_val(),
                };
            }
            break None;
        }
        if !trimmed.as_bytes().contains(&b'(') {
            // Fast literal path: no `var(` or `ident(` possible, comments
            // already stripped and CSS-wide keywords already checked above.
            break match super::props::compute_registered_with_ctx(name, trimmed, &entry_ctx) {
                None => Some(trimmed.to_string()),
                Some(Some(computed)) => Some(computed),
                Some(None) => unset_val(),
            };
        }
        match substitute_vars_resolving(
            name,
            trimmed,
            ctx,
            0,
            custom_depth,
            &mut depth_truncated,
            &mut chain_depth,
            &mut hit_cycle,
        ) {
            None => {
                // Guaranteed-invalid: cyclic properties AND unregistered /
                // universal-`*` custom properties whose var() substitution
                // failed MUST NOT inherit parent values (nor fall back to
                // initialValue for universal `*`). Typed registered properties
                // fall back to `unset` when non-cyclic.
                if ctx.cycle_members.contains(name) || hit_cycle || !is_registered_typed {
                    break guaranteed_invalid();
                }
                break unset_val();
            }
            Some(sub) => {
                if ctx.cycle_members.contains(name) {
                    break guaranteed_invalid();
                }
                // CSS Variables 2 / CSS Values 5: a CSS-wide keyword as the
                // sole non-whitespace token after arbitrary substitution is
                // treated identically to specifying that keyword directly.
                let sub_trim = sub.trim();
                if sub_trim.eq_ignore_ascii_case("initial") {
                    break None;
                }
                if sub_trim.eq_ignore_ascii_case("inherit") {
                    break ctx.parent.and_then(|p| p.custom.get(name)).cloned();
                }
                if sub_trim.eq_ignore_ascii_case("unset") || sub_trim.eq_ignore_ascii_case("revert")
                {
                    break unset_val();
                }
                if sub_trim.eq_ignore_ascii_case("revert-layer") {
                    if let Some(prev) = entries[..cur_idx]
                        .iter()
                        .rposition(|(l, _, _)| *l != cur_layer)
                    {
                        cur_idx = prev;
                        continue;
                    }
                    break unset_val();
                }
                break match super::props::compute_registered_with_ctx(name, &sub, &entry_ctx) {
                    None => Some(sub),
                    Some(Some(computed)) => Some(computed),
                    Some(None) => unset_val(),
                };
            }
        }
    };

    ctx.visiting.pop();
    let in_cycle = ctx.cycle_members.contains(name);

    if depth_truncated && custom_depth > 0 && !in_cycle {
        ctx.memo.insert(name, RState::TooDeepAt(custom_depth));
        return (None, MAX_CUSTOM_CHAIN_DEPTH + 1, true, false);
    }
    let var_out = if need_out {
        match &stored {
            Some(v) if v.is_empty() => None,
            Some(v) => Some(v.clone()),
            None => super::props::lookup_with_fonts(&CustomProps::new(), name, ctx.prop_ctx.fonts),
        }
    } else {
        None
    };
    ctx.memo.insert(
        name,
        RState::Done {
            value: stored,
            chain_depth,
            in_cycle,
        },
    );
    (var_out, chain_depth, false, in_cycle)
}

/// Resolve all winning custom-property declarations on an element (handling
/// `var()` dependencies, cycle detection, registered syntax validation,
/// computed-value normalization, layer-aware `revert-layer` after `var()`,
/// unit-cycle invalidation, per-sheet URL base resolution, and
/// guaranteed-invalid semantics).
pub(crate) fn resolve_custom_properties_layered(
    custom: &mut CustomProps,
    raw_custom: &crate::unit_cycles::RawCustomMap,
    prop_ctx: &super::props_compute::PropComputeCtx<'_>,
    forced_cyclic: &FxHashSet<String>,
    parent: Option<&super::ComputedStyle>,
) {
    if raw_custom.is_empty() {
        return;
    }
    let base_custom = custom.clone();
    let mut ctx = ResolveCtx {
        raw_custom,
        base_custom: &base_custom,
        prop_ctx,
        forced_cyclic,
        parent,
        memo: FxHashMap::with_capacity_and_hasher(raw_custom.len(), Default::default()),
        visiting: Vec::new(),
        cycle_members: FxHashSet::default(),
        active_edges: FxHashMap::default(),
        steps_left: MAX_CUSTOM_RESOLVE_STEPS,
    };
    for name in raw_custom.keys() {
        if !matches!(ctx.memo.get(name.as_str()), Some(RState::Done { .. })) {
            let _ = resolve_one_custom(name, &mut ctx, 0, false);
        }
    }
    let raw_len = raw_custom.len();
    let mut memo = ctx.memo;
    *custom = base_custom.with_resolved_entries(
        raw_len,
        raw_custom.keys().filter_map(|name| {
            let Some(RState::Done { value: val, .. }) = memo.remove(name.as_str()) else {
                return None;
            };
            Some((name.clone(), val))
        }),
    );
}

pub(crate) fn resolve_custom_properties(
    style: &mut super::ComputedStyle,
    raw_custom: &HashMap<String, String>,
    fonts: &super::FontCtx,
    parent: Option<&super::ComputedStyle>,
) {
    let layered: crate::unit_cycles::RawCustomMap = raw_custom
        .iter()
        .map(|(k, v)| (k.clone(), vec![(0, v.clone(), None)]))
        .collect();
    let prop_ctx = super::props_compute::PropComputeCtx {
        color: style.color.unwrap_or(super::Color(0, 0, 0, 255)),
        ..super::props_compute::PropComputeCtx::from_fonts(fonts)
    };
    let empty_cycles = FxHashSet::default();
    resolve_custom_properties_layered(
        &mut style.custom,
        &layered,
        &prop_ctx,
        &empty_cycles,
        parent,
    );
}

#[cfg(test)]
mod tests {
    use super::substitute_vars;
    use crate::CustomProps;
    use std::collections::HashMap;

    #[test]
    fn many_refs_substitute_iteratively() {
        let mut custom = CustomProps::new();
        custom.insert("--a".to_string(), "1px".to_string());
        let value = "var(--a) ".repeat(5000);
        let out = substitute_vars(&value, &custom, 0).expect("resolves");
        assert_eq!(out, "1px ".repeat(5000));
    }

    #[test]
    fn exponential_expansion_is_invalid() {
        let mut custom = CustomProps::new();
        custom.insert("--v0".to_string(), "x".repeat(64));
        for i in 1..=8 {
            custom.insert(
                format!("--v{i}"),
                format!("var(--v{p}) var(--v{p}) var(--v{p}) var(--v{p})", p = i - 1),
            );
        }
        assert!(substitute_vars("var(--v8)", &custom, 0).is_none());
        assert_eq!(
            substitute_vars("a var(--v0) b", &custom, 0).as_deref(),
            Some(format!("a {} b", "x".repeat(64)).as_str())
        );
    }

    #[test]
    fn rejects_bare_double_dash_and_blocks_before_comma() {
        let mut custom = CustomProps::new();
        custom.insert("--a".to_string(), "red".to_string());
        assert!(substitute_vars("var(--)", &custom, 0).is_none());
        assert!(substitute_vars("var(--, blue)", &custom, 0).is_none());
        assert!(substitute_vars("var(--a {}, blue)", &custom, 0).is_none());
        assert!(substitute_vars("var(--a [], blue)", &custom, 0).is_none());
        // CSS Values 5: `{...}`-wrapped fallback unwraps its outer braces
        // (`var-fallback-braces.html`), while non-leading braces pass through.
        assert_eq!(
            substitute_vars("var(--missing, {a: 1})", &custom, 0).as_deref(),
            Some("a: 1")
        );
        assert!(substitute_vars("var(--missing, {a} b)", &custom, 0).is_none());
        assert_eq!(
            substitute_vars("var(--missing, [a] {b})", &custom, 0).as_deref(),
            Some("[a] {b}")
        );
        assert_eq!(
            substitute_vars("var(--a", &custom, 0).as_deref(),
            Some("red")
        );
        assert_eq!(
            substitute_vars("var(/* comment */ --a /* c */)", &custom, 0).as_deref(),
            Some("red")
        );
    }

    #[test]
    fn token_separation_and_dynamic_var_names_and_ident() {
        let mut custom = CustomProps::new();
        custom.insert("--gap".to_string(), "20".to_string());
        custom.insert("--a".to_string(), "23px".to_string());
        custom.insert("--b".to_string(), "59px".to_string());
        custom.insert("--myvar".to_string(), "--a".to_string());
        custom.insert("--myprop3".to_string(), "PASS".to_string());
        custom.insert("--bad".to_string(), "not-a-prop".to_string());

        assert_eq!(
            substitute_vars("var(--gap)px", &custom, 0).as_deref(),
            Some("20 px")
        );
        assert_eq!(
            substitute_vars("var(--gap)%", &custom, 0).as_deref(),
            Some("20 %")
        );
        assert_eq!(
            substitute_vars("var(--a)var(--b)", &custom, 0).as_deref(),
            Some("23px 59px")
        );
        assert_eq!(
            substitute_vars("var(var(--myvar))", &custom, 0).as_deref(),
            Some("23px")
        );
        assert_eq!(
            substitute_vars("var({--a})", &custom, 0).as_deref(),
            Some("23px")
        );
        assert_eq!(
            substitute_vars("var(var(--bad), 10px)", &custom, 0).as_deref(),
            Some("10px")
        );
        assert_eq!(
            substitute_vars(
                r#"var(ident("--myprop" calc(3 * sign(1em - 1px))), FAIL)"#,
                &custom,
                0
            )
            .as_deref(),
            Some("PASS")
        );
        assert_eq!(
            substitute_vars(r#"ident("x")"#, &custom, 0).as_deref(),
            Some("x")
        );
    }

    #[test]
    fn secondary_cycles_and_css_wide_keywords_after_substitution() {
        use super::resolve_custom_properties;
        let fonts = crate::FontCtx::default();

        // Cycle with secondary cycle: --a, --b, --c, --d all cyclic; --x uses fallback.
        let mut style = crate::ComputedStyle::default();
        let mut raw = HashMap::new();
        raw.insert("--x".into(), "var(--a, valid)".into());
        raw.insert("--a".into(), "var(--b, cycle)".into());
        raw.insert("--b".into(), "var(--c, cycle) var(--a, cycle)".into());
        raw.insert("--c".into(), "var(--d, cycle)".into());
        raw.insert("--d".into(), "var(--b, cycle)".into());
        resolve_custom_properties(&mut style, &raw, &fonts, None);
        assert_eq!(style.custom.get("--x").map(String::as_str), Some("valid"));
        for k in ["--a", "--b", "--c", "--d"] {
            assert_eq!(style.custom.get(k), None, "{k} must be cyclic");
        }

        // target5 vs target6 from variable-substitution-variable-declaration.html
        let mut s5 = crate::ComputedStyle::default();
        let mut raw5 = HashMap::new();
        raw5.insert("--varA".into(), "var(--varB)".into());
        raw5.insert("--varB".into(), "var(--varA) var(--varC)".into());
        raw5.insert("--varC".into(), "var(--varB, 13px)".into());
        resolve_custom_properties(&mut s5, &raw5, &fonts, None);
        assert_eq!(s5.custom.get("--varC"), None);

        let mut s6 = crate::ComputedStyle::default();
        let mut raw6 = HashMap::new();
        raw6.insert("--varA".into(), "var(--varB)".into());
        raw6.insert(
            "--varB".into(),
            "var(--varA) var(--varDoesNotExist, var(--varC))".into(),
        );
        raw6.insert("--varC".into(), "var(--varB, 13px)".into());
        resolve_custom_properties(&mut s6, &raw6, &fonts, None);
        assert_eq!(s6.custom.get("--varC").map(String::as_str), Some("13px"));

        // CSS-wide keywords after substitution
        let mut parent = crate::ComputedStyle::default();
        parent.custom.insert("--k".into(), "from-parent".into());
        let mut child = crate::ComputedStyle::default();
        let mut raw_kw = HashMap::new();
        raw_kw.insert("--empty".into(), " ".into());
        raw_kw.insert("--k".into(), "var(--empty) inherit".into());
        raw_kw.insert("--r".into(), "var(--unknown, revert)".into());
        resolve_custom_properties(&mut child, &raw_kw, &fonts, Some(&parent));
        assert_eq!(
            child.custom.get("--k").map(String::as_str),
            Some("from-parent")
        );
        assert_eq!(child.custom.get("--r"), None);
    }

    #[test]
    fn strip_css_comments_preserves_utf8_inside_quotes_and_escapes() {
        assert_eq!(
            super::strip_css_comments(r#""中文/*保留*/" /*删掉*/ '日本語\字' /*再删*/ 汉字"#),
            r#""中文/*保留*/"  '日本語\字'  汉字"#
        );
        assert_eq!(
            super::strip_css_comments(r#"content: "🎉🚀" /* c */"#),
            r#"content: "🎉🚀" "#
        );
    }
}
