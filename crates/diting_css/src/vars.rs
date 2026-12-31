//! `var()` substitution and custom-property cycle/fallback resolution
//! (CSS Custom Properties for Cascading Variables Level 1).

use std::borrow::Cow;
use std::collections::HashMap;

use rustc_hash::{FxHashMap, FxHashSet};

use crate::CustomProps;

#[path = "vars_ident.rs"]
mod ident;
use ident::{find_ident_ci, substitute_ident_fns, substitute_ident_fns_owned};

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

/// Bitflags in the compact 256-byte ASCII/UTF-8 classifier table [`CHAR_FLAGS`].
const CF_WS: u8 = 1 << 0;
const CF_SIMPLE_IDENT: u8 = 1 << 1;
const CF_IDENT_OR_NON_ASCII: u8 = 1 << 2;
const CF_BAD_CUSTOM_NAME: u8 = 1 << 3;
const CF_FB_STOP: u8 = 1 << 4;

const CHAR_FLAGS: [u8; 256] = {
    let mut t = [0u8; 256];
    let mut b = 0usize;
    while b < 256 {
        let mut f = 0u8;
        let u = b as u8;
        if u == b' ' || u == b'\t' || u == b'\n' || u == b'\x0c' || u == b'\r' {
            f |= CF_WS | CF_BAD_CUSTOM_NAME;
        }
        if (u >= b'a' && u <= b'z')
            || (u >= b'A' && u <= b'Z')
            || (u >= b'0' && u <= b'9')
            || u == b'-'
            || u == b'_'
        {
            f |= CF_SIMPLE_IDENT | CF_IDENT_OR_NON_ASCII;
        }
        if u >= 0x80 {
            f |= CF_IDENT_OR_NON_ASCII;
        }
        if matches!(
            u,
            b'{' | b'}'
                | b'['
                | b']'
                | b'('
                | b')'
                | b';'
                | b','
                | b':'
                | b'!'
                | b'"'
                | b'\''
                | b'\\'
        ) {
            f |= CF_BAD_CUSTOM_NAME;
        }
        if matches!(
            u,
            b')' | b'(' | b'[' | b']' | b'{' | b'}' | b'"' | b'\'' | b'\\' | b';' | b'!'
        ) {
            f |= CF_FB_STOP;
        }
        t[b] = f;
        b += 1;
    }
    t
};

/// Validate a CSS `<custom-property-name>` (`<dashed-ident>` other than bare `--`).
#[inline]
pub(crate) fn is_valid_custom_prop_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.len() <= 2 || bytes[0] != b'-' || bytes[1] != b'-' {
        return false;
    }
    let mut i = 2;
    while i < bytes.len() {
        let b = bytes[i];
        if (CHAR_FLAGS[b as usize] & CF_BAD_CUSTOM_NAME) != 0 {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            return false;
        }
        i += 1;
    }
    true
}

/// Quote-aware fallback for [`find_var_ci`] / [`find_ident_ci`] when quotes
/// precede a candidate match.
#[cold]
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
            let preceded_by_ident =
                i > 0 && (CHAR_FLAGS[bytes[i - 1] as usize] & CF_IDENT_OR_NON_ASCII) != 0;
            if !preceded_by_ident {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

/// ASCII case-insensitive search for `"var("` outside quoted strings and
/// identifier prefixes using a single 32-bit masked word check.
#[inline]
fn find_var_ci(s: &str) -> Option<usize> {
    const VAR_LOWER: u32 = u32::from_le_bytes(*b"var(");
    let bytes = s.as_bytes();
    if bytes.len() < 4 {
        return None;
    }
    let mut pos = 3 + bytes[3..].iter().position(|&b| b == b'(')?;
    loop {
        let cand = pos - 3;
        let w = u32::from_le_bytes([bytes[cand], bytes[cand + 1], bytes[cand + 2], b'(']);
        if (w | 0x0020_2020) == VAR_LOWER {
            let preceded_by_ident =
                cand > 0 && (CHAR_FLAGS[bytes[cand - 1] as usize] & CF_IDENT_OR_NON_ASCII) != 0;
            if !preceded_by_ident {
                if cand == 0 || !bytes[..cand].iter().any(|&b| b == b'"' || b == b'\'') {
                    return Some(cand);
                }
                return find_fn_ci_quoted(bytes, b"var(");
            }
        }
        pos += 1 + bytes[pos + 1..].iter().position(|&b| b == b'(')?;
    }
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
/// Returns `(raw_name_arg, optional_raw_fallback, next_byte_offset_after_call, is_simple_valid_name)`.
///
/// When `is_simple_valid_name` is `true`, `raw_name_arg` is already guaranteed
/// to be a plain ASCII `<dashed-ident>` (`--[a-zA-Z0-9_-]+`), letting callers
/// skip redundant `contains('(')` and `is_valid_custom_prop_name` scans.
#[inline]
fn parse_var_call(rest: &str, start: usize) -> Option<(&str, Option<&str>, usize, bool)> {
    let bytes = rest.as_bytes();
    let len = bytes.len();
    let mut i = start + 4;

    // Fast ASCII path for the 98% case: `var(--ident)` or `var(--ident, simple-fallback)`
    // with no quotes, escapes, or nested delimiters.
    while i < len && (CHAR_FLAGS[bytes[i] as usize] & CF_WS) != 0 {
        i += 1;
    }
    if i + 2 < len && bytes[i] == b'-' && bytes[i + 1] == b'-' {
        let name_start = i;
        i += 2;
        while i < len && (CHAR_FLAGS[bytes[i] as usize] & CF_SIMPLE_IDENT) != 0 {
            i += 1;
        }
        let name_end = i;
        if name_end > name_start + 2 {
            while i < len && (CHAR_FLAGS[bytes[i] as usize] & CF_WS) != 0 {
                i += 1;
            }
            if i < len {
                let delim = bytes[i];
                if delim == b')' {
                    return Some((&rest[name_start..name_end], None, i + 1, true));
                }
                if delim == b',' {
                    let fb_start = i + 1;
                    let mut j = fb_start;
                    while j < len {
                        let b = bytes[j];
                        if (CHAR_FLAGS[b as usize] & CF_FB_STOP) != 0 {
                            if b == b')' {
                                return Some((
                                    &rest[name_start..name_end],
                                    Some(&rest[fb_start..j]),
                                    j + 1,
                                    true,
                                ));
                            }
                            return parse_var_call_slow(rest, start);
                        }
                        j += 1;
                    }
                    // Auto-close missing `)` at EOF per CSS Syntax 3 §5.4.8.
                    return Some((
                        &rest[name_start..name_end],
                        Some(&rest[fb_start..len]),
                        len,
                        true,
                    ));
                }
            } else {
                return Some((&rest[name_start..name_end], None, len, true));
            }
        }
    }

    parse_var_call_slow(rest, start)
}

#[cold]
fn parse_var_call_slow(rest: &str, start: usize) -> Option<(&str, Option<&str>, usize, bool)> {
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
    Some((trimmed_name, fallback_raw, next_offset, false))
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
            let Some((name_arg, fallback, next_offset, simple_name)) = parse_var_call(rest, start)
            else {
                return false;
            };
            if !simple_name && find_var_ci(name_arg).is_some() && !check(name_arg, depth + 1) {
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
            let Some((name_arg, fallback, next_offset, simple_name)) = parse_var_call(rest, start)
            else {
                *mask = u64::MAX;
                return;
            };
            if simple_name {
                *mask |= crate::custom_props::custom_prop_bloom_bit(name_arg);
            } else {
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

/// Replace every `var(--name[, fallback])` in `value` using `custom`, borrowing
/// directly from `custom` or `value` with zero heap allocation on single
/// `var(--name)` and literal values.
pub(crate) fn substitute_vars_cow<'a>(
    value: &'a str,
    custom: &'a CustomProps,
    depth: usize,
) -> Option<Cow<'a, str>> {
    const MAX_DEPTH: usize = 16;
    if depth > MAX_DEPTH {
        return None;
    }
    let clean = strip_css_comments(value);
    let v_ref = clean.as_ref();
    if !v_ref.as_bytes().contains(&b'(') {
        return Some(clean);
    }
    let Some(first_start) = find_var_ci(v_ref) else {
        if find_ident_ci(v_ref).is_none() {
            return Some(clean);
        }
        return substitute_ident_fns(v_ref, None).map(Cow::Owned);
    };
    // Exact single-`var(...)` fast path (e.g. `color: var(--fg)`): return
    // `Cow::Borrowed` directly from `custom` with zero heap allocation.
    if first_start == 0 {
        let (name_arg, fallback, next_offset, simple_name) = parse_var_call(v_ref, 0)?;
        if next_offset == v_ref.len() {
            let resolved_name: Option<Cow<'_, str>> = if simple_name {
                Some(Cow::Borrowed(name_arg))
            } else if name_arg.as_bytes().contains(&b'(')
                && (find_var_ci(name_arg).is_some() || find_ident_ci(name_arg).is_some())
            {
                substitute_vars_cow(name_arg, custom, depth + 1)
                    .map(|s| Cow::Owned(s.trim().to_string()))
                    .filter(|s| is_valid_custom_prop_name(s))
            } else {
                if !is_valid_custom_prop_name(name_arg) {
                    return None;
                }
                Some(Cow::Borrowed(name_arg))
            };
            let resolved: Cow<'a, str> = match resolved_name
                .as_deref()
                .and_then(|n| super::props::lookup_cow(custom, n))
            {
                Some(raw_val) => {
                    if !raw_val.as_bytes().contains(&b'(') && !raw_val.contains("/*") {
                        raw_val
                    } else {
                        match raw_val {
                            Cow::Borrowed(s) => substitute_vars_cow(s, custom, depth + 1)?,
                            Cow::Owned(s) => {
                                Cow::Owned(substitute_vars_cow(&s, custom, depth + 1)?.into_owned())
                            }
                        }
                    }
                }
                None => {
                    let f = fallback?;
                    let norm = normalize_fallback(f)?;
                    match clean {
                        Cow::Borrowed(_) => {
                            let off = norm.as_ptr() as usize - value.as_ptr() as usize;
                            substitute_vars_cow(&value[off..off + norm.len()], custom, depth + 1)?
                        }
                        Cow::Owned(_) => {
                            Cow::Owned(substitute_vars_cow(norm, custom, depth + 1)?.into_owned())
                        }
                    }
                }
            };
            if resolved.len() > MAX_SUBSTITUTED_LEN {
                return None;
            }
            return match resolved {
                Cow::Borrowed(s) if find_ident_ci(s).is_none() => Some(Cow::Borrowed(s)),
                Cow::Borrowed(s) => substitute_ident_fns(s, None).map(Cow::Owned),
                Cow::Owned(s) => substitute_ident_fns_owned(s, None).map(Cow::Owned),
            };
        }
    }
    let mut out = String::with_capacity(v_ref.len());
    let mut rest = v_ref;
    let mut next_start = Some(first_start);
    loop {
        let Some(start) = next_start else {
            push_separated(&mut out, rest);
            break;
        };
        let (name_arg, fallback, next_offset, simple_name) = parse_var_call(rest, start)?;
        let resolved_name: Option<Cow<'_, str>> = if simple_name {
            Some(Cow::Borrowed(name_arg))
        } else if name_arg.as_bytes().contains(&b'(')
            && (find_var_ci(name_arg).is_some() || find_ident_ci(name_arg).is_some())
        {
            substitute_vars_cow(name_arg, custom, depth + 1)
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
                    Cow::Owned(substitute_vars_cow(&v, custom, depth + 1)?.into_owned())
                }
            }
            None => {
                let f = fallback?;
                let norm = normalize_fallback(f)?;
                Cow::Owned(substitute_vars_cow(norm, custom, depth + 1)?.into_owned())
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
    substitute_ident_fns_owned(out, None).map(Cow::Owned)
}

/// Replace every `var(--name[, fallback])` in `value` using `custom`.
/// `None` when any reference is unresolvable (no such property AND no
/// usable fallback) or has invalid `var()` syntax — the caller then drops
/// the declaration (IACVT).
#[inline]
pub fn substitute_vars(value: &str, custom: &CustomProps, depth: usize) -> Option<String> {
    substitute_vars_cow(value, custom, depth).map(Cow::into_owned)
}

enum RState<'a> {
    Visiting,
    TooDeepAt(usize),
    Done {
        value: Option<Cow<'a, str>>,
        chain_depth: usize,
        in_cycle: bool,
    },
}

struct ResolveCtx<'a> {
    raw_custom: &'a crate::unit_cycles::RawCustomMap<'a>,
    base_custom: &'a CustomProps,
    prop_ctx: &'a super::props_compute::PropComputeCtx<'a>,
    forced_cyclic: &'a FxHashSet<String>,
    parent: Option<&'a super::ComputedStyle>,
    memo: FxHashMap<&'a str, RState<'a>>,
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

/// Zero-clone reference to a resolved custom-property dependency returned by
/// `resolve_one_custom` so `substitute_vars_resolving` reads owned strings
/// directly out of `ctx.memo` without cloning (`mi_malloc`/`mi_free`).
enum DepVal<'a> {
    None,
    Borrowed(&'a str),
    MemoKey(&'a str),
    Owned(String),
}

impl<'a> DepVal<'a> {
    #[inline]
    fn as_str<'b>(&'b self, memo: &'b FxHashMap<&'a str, RState<'a>>) -> Option<&'b str> {
        match self {
            Self::None => None,
            Self::Borrowed(s) => Some(*s),
            Self::MemoKey(k) => match memo.get(k) {
                Some(RState::Done { value: Some(v), .. }) if !v.is_empty() => Some(v.as_ref()),
                _ => None,
            },
            Self::Owned(s) => Some(s.as_str()),
        }
    }

    #[inline]
    fn is_some(&self) -> bool {
        !matches!(self, Self::None)
    }
}

#[allow(clippy::too_many_arguments)]
fn substitute_vars_resolving<'a>(
    owner: &'a str,
    value: &str,
    borrowed_value: Option<&'a str>,
    ctx: &mut ResolveCtx<'a>,
    depth: usize,
    custom_depth: usize,
    depth_truncated: &mut bool,
    max_sub_chain: &mut usize,
    hit_cycle: &mut bool,
) -> Option<Cow<'a, str>> {
    const MAX_DEPTH: usize = 16;
    if depth > MAX_DEPTH || custom_depth > MAX_CUSTOM_CHAIN_DEPTH {
        if custom_depth > MAX_CUSTOM_CHAIN_DEPTH {
            *depth_truncated = true;
        }
        return None;
    }
    let clean = strip_css_comments(value);
    let clean_is_borrowed = matches!(clean, Cow::Borrowed(_));
    let v_ref = clean.as_ref();
    if !v_ref.as_bytes().contains(&b'(') {
        return Some(match borrowed_value {
            Some(bv) if clean_is_borrowed => Cow::Borrowed(bv),
            _ => Cow::Owned(v_ref.to_string()),
        });
    }
    let Some(first_start) = find_var_ci(v_ref) else {
        if find_ident_ci(v_ref).is_none() {
            return Some(match borrowed_value {
                Some(bv) if clean_is_borrowed => Cow::Borrowed(bv),
                _ => Cow::Owned(v_ref.to_string()),
            });
        }
        return substitute_ident_fns(v_ref, Some(ctx.prop_ctx.fonts)).map(Cow::Owned);
    };
    let mut out = String::with_capacity(v_ref.len());
    let mut rest = v_ref;
    let mut next_start = Some(first_start);
    let mut failed = false;
    let mut single_borrowed: Option<&'a str> = None;
    let mut is_first_only = false;
    loop {
        let Some(start) = next_start else {
            if !failed && !is_first_only {
                push_separated(&mut out, rest);
            }
            break;
        };
        let (name_arg, fallback, next_offset, simple_name) = parse_var_call(rest, start)?;
        let exact_single =
            start == 0 && out.is_empty() && next_offset == rest.len() && rest.len() == v_ref.len();
        let resolved_name: Option<Cow<'_, str>> = if simple_name {
            Some(Cow::Borrowed(name_arg))
        } else if name_arg.as_bytes().contains(&b'(')
            && (find_var_ci(name_arg).is_some() || find_ident_ci(name_arg).is_some())
        {
            substitute_vars_resolving(
                owner,
                name_arg,
                None,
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
        let usable_dep: DepVal<'a> = if let Some(name) = resolved_name.as_deref() {
            if let Some((&target_str, _)) = ctx.raw_custom.get_key_value(name) {
                let nbrs = ctx.active_edges.entry(owner).or_default();
                if !nbrs.contains(&target_str) {
                    nbrs.push(target_str);
                }
            }
            let (dep_val, dep_chain, dep_trunc, dep_cycle) =
                resolve_one_custom(name, None, true, ctx, custom_depth + 1, true);
            if dep_cycle {
                *hit_cycle = true;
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
                DepVal::None
            } else {
                *max_sub_chain = (*max_sub_chain).max(eff_dep_chain);
                dep_val
            }
        } else {
            DepVal::None
        };
        if ctx.cycle_members.contains(owner) {
            failed = true;
        }
        if !failed {
            if usable_dep.is_some() {
                if exact_single && let DepVal::Borrowed(s) = usable_dep {
                    if s.len() > MAX_SUBSTITUTED_LEN {
                        failed = true;
                    } else {
                        single_borrowed = Some(s);
                        is_first_only = true;
                    }
                } else if let Some(rep) = usable_dep.as_str(&ctx.memo) {
                    push_separated(&mut out, &rest[..start]);
                    push_separated(&mut out, rep);
                    if out.len() > MAX_SUBSTITUTED_LEN {
                        failed = true;
                    }
                } else {
                    failed = true;
                }
            } else {
                match fallback.and_then(normalize_fallback) {
                    Some(norm) => {
                        let norm_borrowed =
                            borrowed_value.filter(|_| clean_is_borrowed).map(|bv| {
                                let off = norm.as_ptr() as usize - value.as_ptr() as usize;
                                &bv[off..off + norm.len()]
                            });
                        match substitute_vars_resolving(
                            owner,
                            norm,
                            norm_borrowed,
                            ctx,
                            depth + 1,
                            custom_depth,
                            depth_truncated,
                            max_sub_chain,
                            hit_cycle,
                        ) {
                            Some(Cow::Borrowed(s)) if exact_single => {
                                if s.len() > MAX_SUBSTITUTED_LEN {
                                    failed = true;
                                } else {
                                    single_borrowed = Some(s);
                                    is_first_only = true;
                                }
                            }
                            Some(fb_val) => {
                                push_separated(&mut out, &rest[..start]);
                                push_separated(&mut out, &fb_val);
                                if out.len() > MAX_SUBSTITUTED_LEN {
                                    failed = true;
                                }
                            }
                            None => failed = true,
                        }
                    }
                    None => failed = true,
                }
            }
        }
        rest = &rest[next_offset..];
        next_start = find_var_ci(rest);
    }
    if failed || ctx.cycle_members.contains(owner) {
        return None;
    }
    if let Some(sb) = single_borrowed {
        if find_ident_ci(sb).is_none() {
            return Some(Cow::Borrowed(sb));
        }
        return substitute_ident_fns(sb, Some(ctx.prop_ctx.fonts)).map(Cow::Owned);
    }
    if out.len() > MAX_SUBSTITUTED_LEN {
        return None;
    }
    substitute_ident_fns_owned(out, Some(ctx.prop_ctx.fonts)).map(Cow::Owned)
}

#[inline]
fn done_val_to_var_out<'a>(
    value: &Option<Cow<'a, str>>,
    memo_key: &'a str,
    fonts: &super::FontCtx,
) -> DepVal<'a> {
    match value {
        Some(v) if v.is_empty() => DepVal::None,
        Some(Cow::Borrowed(s)) => DepVal::Borrowed(s),
        Some(Cow::Owned(_)) => DepVal::MemoKey(memo_key),
        None => {
            if super::props::is_registry_empty_fast() {
                DepVal::None
            } else {
                super::props::lookup_with_fonts(&CustomProps::new(), memo_key, fonts)
                    .map_or(DepVal::None, DepVal::Owned)
            }
        }
    }
}

fn resolve_one_custom<'a>(
    name: &str,
    pre_entry: Option<(&'a str, &'a crate::unit_cycles::RawCustomStack<'a>)>,
    name_validated: bool,
    ctx: &mut ResolveCtx<'a>,
    custom_depth: usize,
    need_out: bool,
) -> (DepVal<'a>, usize, bool, bool) {
    if !name_validated && !is_valid_custom_prop_name(name) {
        return (DepVal::None, 0, false, false);
    }
    if custom_depth > MAX_CUSTOM_CHAIN_DEPTH {
        return (DepVal::None, MAX_CUSTOM_CHAIN_DEPTH + 1, true, false);
    }
    if let Some((&key, st)) = ctx.memo.get_key_value(name) {
        match st {
            RState::Visiting => {
                if let Some(pos) = ctx.visiting.iter().position(|&n| n == name) {
                    for &member in &ctx.visiting[pos..] {
                        ctx.cycle_members.insert(member);
                    }
                } else {
                    ctx.cycle_members.insert(key);
                }
                return (DepVal::None, 0, false, true);
            }
            RState::TooDeepAt(prev_depth) if custom_depth >= *prev_depth => {
                return (DepVal::None, MAX_CUSTOM_CHAIN_DEPTH + 1, true, false);
            }
            RState::TooDeepAt(_) => {}
            RState::Done {
                value,
                chain_depth,
                in_cycle,
            } => {
                let out = if need_out {
                    done_val_to_var_out(value, key, ctx.prop_ctx.fonts)
                } else {
                    DepVal::None
                };
                return (out, *chain_depth, false, *in_cycle);
            }
        }
    }
    if !ctx.forced_cyclic.is_empty()
        && let Some(fc_key) = ctx.forced_cyclic.get(name)
    {
        let fc_str = fc_key.as_str();
        let val = super::props::is_universal_registered(fc_str).then_some(Cow::Borrowed(""));
        let var_out = if need_out {
            done_val_to_var_out(&val, fc_str, ctx.prop_ctx.fonts)
        } else {
            DepVal::None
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
    let Some((name, entries)) = pre_entry.filter(|(_, e)| !e.is_empty()).or_else(|| {
        ctx.raw_custom
            .get_key_value(name)
            .filter(|(_, e)| !e.is_empty())
            .map(|(&k, v)| (k, v))
    }) else {
        return (
            if need_out {
                match super::props::lookup_cow_with_fonts(ctx.base_custom, name, ctx.prop_ctx.fonts)
                {
                    Some(Cow::Borrowed(s)) => DepVal::Borrowed(s),
                    Some(Cow::Owned(s)) => DepVal::Owned(s),
                    None => DepVal::None,
                }
            } else {
                DepVal::None
            },
            0,
            false,
            false,
        );
    };
    if ctx.steps_left == 0 {
        return (DepVal::None, MAX_CUSTOM_CHAIN_DEPTH + 1, false, false);
    }
    ctx.steps_left -= 1;
    ctx.memo.insert(name, RState::Visiting);
    ctx.visiting.push(name);

    let reg_empty = super::props::is_registry_empty_fast();
    let is_registered_typed = !reg_empty && super::props::is_registered_typed(name);
    let is_universal = !reg_empty && super::props::is_universal_registered(name);
    let parent = ctx.parent;
    let unset_val = || -> Option<Cow<'a, str>> {
        if !reg_empty && super::props::is_non_inherited(name) {
            None
        } else {
            parent
                .and_then(|p| p.custom.get(name))
                .map(|s| Cow::Borrowed(s.as_str()))
        }
    };
    let guaranteed_invalid =
        || -> Option<Cow<'a, str>> { is_universal.then_some(Cow::Borrowed("")) };

    let mut depth_truncated = false;
    let mut chain_depth = 0usize;
    let mut hit_cycle = false;
    let mut cur_idx = entries.len() - 1;

    let stored: Option<Cow<'a, str>> = loop {
        let (cur_layer, raw, entry_base) = entries.get(cur_idx);
        let entry_ctx = super::props_compute::PropComputeCtx {
            base_url: entry_base.or(ctx.prop_ctx.base_url),
            ..*ctx.prop_ctx
        };
        let stripped = strip_css_comments(raw);
        let (raw_clean, is_borrowed_raw) = match stripped {
            Cow::Borrowed(s) => (s, true),
            Cow::Owned(_) => (stripped.as_ref(), false),
        };
        let trimmed = raw_clean.trim();

        if matches!(trimmed.len(), 5..=7 | 12) {
            if trimmed.eq_ignore_ascii_case("initial") {
                break None;
            }
            if trimmed.eq_ignore_ascii_case("inherit") {
                break ctx
                    .parent
                    .and_then(|p| p.custom.get(name))
                    .map(|s| Cow::Borrowed(s.as_str()));
            }
            if trimmed.eq_ignore_ascii_case("unset") || trimmed.eq_ignore_ascii_case("revert") {
                break unset_val();
            }
            if trimmed.eq_ignore_ascii_case("revert-layer") {
                if let Some(prev) = entries.rposition_other_layer(cur_idx, cur_layer) {
                    cur_idx = prev;
                    continue;
                }
                break unset_val();
            }
        }
        if trimmed.is_empty() {
            if !raw_clean.is_empty() {
                break if reg_empty {
                    Some(Cow::Borrowed(" "))
                } else {
                    match super::props::compute_registered_with_ctx(name, " ", &entry_ctx) {
                        None => Some(Cow::Borrowed(" ")),
                        Some(Some(computed)) => Some(Cow::Owned(computed)),
                        Some(None) => unset_val(),
                    }
                };
            }
            break None;
        }
        if !trimmed.as_bytes().contains(&b'(') {
            let borrowed_or_owned = || -> Cow<'a, str> {
                if is_borrowed_raw {
                    Cow::Borrowed(raw.trim())
                } else {
                    Cow::Owned(trimmed.to_string())
                }
            };
            break if reg_empty {
                Some(borrowed_or_owned())
            } else {
                match super::props::compute_registered_with_ctx(name, trimmed, &entry_ctx) {
                    None => Some(borrowed_or_owned()),
                    Some(Some(computed)) => Some(Cow::Owned(computed)),
                    Some(None) => unset_val(),
                }
            };
        }
        match substitute_vars_resolving(
            name,
            trimmed,
            is_borrowed_raw.then(|| raw.trim()),
            ctx,
            0,
            custom_depth,
            &mut depth_truncated,
            &mut chain_depth,
            &mut hit_cycle,
        ) {
            None => {
                if ctx.cycle_members.contains(name) || hit_cycle || !is_registered_typed {
                    break guaranteed_invalid();
                }
                break unset_val();
            }
            Some(sub) => {
                if ctx.cycle_members.contains(name) {
                    break guaranteed_invalid();
                }
                let sub_trim = sub.trim();
                if matches!(sub_trim.len(), 5..=7 | 12) {
                    if sub_trim.eq_ignore_ascii_case("initial") {
                        break None;
                    }
                    if sub_trim.eq_ignore_ascii_case("inherit") {
                        break ctx
                            .parent
                            .and_then(|p| p.custom.get(name))
                            .map(|s| Cow::Borrowed(s.as_str()));
                    }
                    if sub_trim.eq_ignore_ascii_case("unset")
                        || sub_trim.eq_ignore_ascii_case("revert")
                    {
                        break unset_val();
                    }
                    if sub_trim.eq_ignore_ascii_case("revert-layer") {
                        if let Some(prev) = entries.rposition_other_layer(cur_idx, cur_layer) {
                            cur_idx = prev;
                            continue;
                        }
                        break unset_val();
                    }
                }
                break if reg_empty {
                    Some(sub)
                } else {
                    match super::props::compute_registered_with_ctx(name, &sub, &entry_ctx) {
                        None => Some(sub),
                        Some(Some(computed)) => Some(Cow::Owned(computed)),
                        Some(None) => unset_val(),
                    }
                };
            }
        }
    };

    ctx.visiting.pop();
    let in_cycle = ctx.cycle_members.contains(name);

    if depth_truncated && custom_depth > 0 && !in_cycle {
        ctx.memo.insert(name, RState::TooDeepAt(custom_depth));
        return (DepVal::None, MAX_CUSTOM_CHAIN_DEPTH + 1, true, false);
    }
    let var_out = if need_out {
        done_val_to_var_out(&stored, name, ctx.prop_ctx.fonts)
    } else {
        DepVal::None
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
pub(crate) fn resolve_custom_properties_layered<'a>(
    custom: &mut CustomProps,
    raw_custom: &crate::unit_cycles::RawCustomMap<'a>,
    prop_ctx: &super::props_compute::PropComputeCtx<'_>,
    forced_cyclic: &FxHashSet<String>,
    parent: Option<&super::ComputedStyle>,
) {
    if raw_custom.is_empty() {
        return;
    }
    // Zero-alloc literal fast path: when no `@property` or unit cycle is active
    // and no winning raw value contains `(` or `/*` or `revert-layer`, resolve
    // directly into `with_resolved_entries_cow` without allocating `ResolveCtx`
    // or `memo` — and without cloning any key or value matching the parent.
    if forced_cyclic.is_empty()
        && super::props::is_registry_empty_fast()
        && raw_custom.values().all(|entries| {
            if entries.is_empty() {
                return true;
            }
            let raw = entries.last().1;
            !raw.as_bytes().contains(&b'(')
                && !raw.contains("/*")
                && !(raw.len() >= 12 && raw.trim().eq_ignore_ascii_case("revert-layer"))
        })
    {
        let next = custom.with_resolved_entries_cow(
            raw_custom.len(),
            raw_custom.iter().filter_map(|(&name, entries)| {
                if entries.is_empty() || !is_valid_custom_prop_name(name) {
                    return None;
                }
                let raw = entries.last().1;
                let trimmed = raw.trim();
                let val: Option<Cow<'_, str>> = if trimmed.is_empty() {
                    (!raw.is_empty()).then_some(Cow::Borrowed(" "))
                } else if matches!(trimmed.len(), 5..=7) {
                    if trimmed.eq_ignore_ascii_case("initial") {
                        None
                    } else if trimmed.eq_ignore_ascii_case("inherit")
                        || trimmed.eq_ignore_ascii_case("unset")
                        || trimmed.eq_ignore_ascii_case("revert")
                    {
                        parent
                            .and_then(|p| p.custom.get(name))
                            .map(|s| Cow::Borrowed(s.as_str()))
                    } else {
                        Some(Cow::Borrowed(trimmed))
                    }
                } else {
                    Some(Cow::Borrowed(trimmed))
                };
                Some((name, val))
            }),
        );
        *custom = next;
        return;
    }

    let base_custom = custom.clone();
    let has_forced = !forced_cyclic.is_empty();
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
    for (&name, entries) in raw_custom {
        if !matches!(ctx.memo.get(name), Some(RState::Done { .. })) {
            let _ = resolve_one_custom(name, Some((name, entries)), false, &mut ctx, 0, false);
        }
    }
    let raw_len = raw_custom.len();
    let next = base_custom.with_resolved_entries_cow(
        raw_len,
        ctx.memo.into_iter().filter_map(|(name, st)| {
            if has_forced && !raw_custom.contains_key(name) {
                return None;
            }
            let RState::Done { value: val, .. } = st else {
                return None;
            };
            Some((name, val))
        }),
    );
    *custom = next;
}

pub(crate) fn resolve_custom_properties(
    style: &mut super::ComputedStyle,
    raw_custom: &HashMap<String, String>,
    fonts: &super::FontCtx,
    parent: Option<&super::ComputedStyle>,
) {
    let layered: crate::unit_cycles::RawCustomMap<'_> = raw_custom
        .iter()
        .map(|(k, v)| {
            (
                k.as_str(),
                crate::unit_cycles::RawCustomStack::One((0, v.as_str(), None)),
            )
        })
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

    #[test]
    fn lut_custom_prop_validation_find_var_ci_and_literal_fast_path_arc_reuse() {
        use super::{find_var_ci, is_valid_custom_prop_name, resolve_custom_properties};
        // LUT custom-property name validation edge cases
        for valid in ["--a", "--a-b_1", "--A9", "--中文", r"--a\ b", r"--x\:y"] {
            assert!(is_valid_custom_prop_name(valid), "{valid} should be valid");
        }
        for invalid in [
            "", "--", "-a", "foo", "--a b", "--a\tb", "--a(b)", "--a{b}", "--a;b", "--a,b",
            "--a:b", "--a!b", "--a\"b", "--a'b", r"--a\",
        ] {
            assert!(
                !is_valid_custom_prop_name(invalid),
                "{invalid} should be invalid"
            );
        }

        // Case-insensitive `var(` scanning respecting ident prefixes and quotes
        assert_eq!(find_var_ci("VAR(--a)"), Some(0));
        assert_eq!(find_var_ci("1px VaR(--a)"), Some(4));
        assert_eq!(find_var_ci("myvar(--a)"), None);
        assert_eq!(find_var_ci("_var(--a)"), None);
        assert_eq!(find_var_ci("-var(--a)"), None);
        assert_eq!(find_var_ci(r#""var(--a)""#), None);
        assert_eq!(find_var_ci(r#""var(--a)" var(--b)"#), Some(11));

        // Literal fast path reuses parent `Arc` when all declared values match parent
        let fonts = crate::FontCtx::default();
        let mut parent = crate::ComputedStyle::default();
        parent.custom.insert("--fg".into(), "#111".into());
        parent.custom.insert("--bg".into(), "#fff".into());
        parent.custom.insert("--gap".into(), "8px".into());

        let mut child = crate::ComputedStyle {
            custom: parent.custom.clone(),
            ..Default::default()
        };
        let mut same_raw = HashMap::new();
        same_raw.insert("--fg".into(), " #111 ".into());
        same_raw.insert("--bg".into(), "inherit".into());
        same_raw.insert("--gap".into(), "unset".into());
        resolve_custom_properties(&mut child, &same_raw, &fonts, Some(&parent));
        assert!(
            child.custom.ptr_eq(&parent.custom),
            "literal fast path must reuse parent Arc when effective values match"
        );

        // Overrides, `initial` removal, and empty `--e: ;` space normalization
        let mut child2 = crate::ComputedStyle {
            custom: parent.custom.clone(),
            ..Default::default()
        };
        let mut diff_raw = HashMap::new();
        diff_raw.insert("--fg".into(), "initial".into());
        diff_raw.insert("--bg".into(), "#000".into());
        diff_raw.insert("--empty".into(), " ".into());
        resolve_custom_properties(&mut child2, &diff_raw, &fonts, Some(&parent));
        assert_eq!(child2.custom.get("--fg"), None);
        assert_eq!(child2.custom.get("--bg").map(String::as_str), Some("#000"));
        assert_eq!(child2.custom.get("--gap").map(String::as_str), Some("8px"));
        assert_eq!(child2.custom.get("--empty").map(String::as_str), Some(" "));
    }

    #[test]
    fn wave21d_substitute_vars_cow_zero_alloc_and_parity() {
        use super::{resolve_custom_properties, substitute_vars, substitute_vars_cow};
        use std::borrow::Cow;

        let mut custom = CustomProps::new();
        custom.insert("--fg".into(), "rgb(1, 2, 3)".into());
        custom.insert("--bg".into(), "var(--fg)".into());
        custom.insert("--pad".into(), "8px".into());

        // Literal and single var(--name) borrow directly without heap allocation.
        let lit = substitute_vars_cow("12px solid red", &custom, 0).unwrap();
        assert!(matches!(lit, Cow::Borrowed("12px solid red")));
        let single = substitute_vars_cow("var(--fg)", &custom, 0).unwrap();
        assert!(matches!(single, Cow::Borrowed("rgb(1, 2, 3)")));
        let chained = substitute_vars_cow("var(--bg)", &custom, 0).unwrap();
        assert!(matches!(chained, Cow::Borrowed("rgb(1, 2, 3)")));
        let fallback = substitute_vars_cow("var(--missing, 4px)", &custom, 0).unwrap();
        assert_eq!(fallback.as_ref(), "4px");
        let compound = substitute_vars_cow("var(--pad) solid var(--fg)", &custom, 0).unwrap();
        assert_eq!(
            Some(compound.into_owned()),
            substitute_vars("var(--pad) solid var(--fg)", &custom, 0)
        );

        // Chained custom-property resolution through DepVal::MemoKey.
        let fonts = crate::FontCtx::default();
        let mut st = crate::ComputedStyle::default();
        let mut raw = HashMap::new();
        raw.insert("--a".into(), "10px".into());
        raw.insert("--b".into(), "var(--a)".into());
        raw.insert("--c".into(), "calc(var(--b) + 2px)".into());
        raw.insert("--d".into(), "var(--nope, var(--b))".into());
        resolve_custom_properties(&mut st, &raw, &fonts, None);
        assert_eq!(st.custom.get("--b").map(String::as_str), Some("10px"));
        assert_eq!(
            st.custom.get("--c").map(String::as_str),
            Some("calc(10px + 2px)")
        );
        assert_eq!(st.custom.get("--d").map(String::as_str), Some("10px"));
    }
}
