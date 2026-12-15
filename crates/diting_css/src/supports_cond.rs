//! `@supports` condition evaluation.
//!
//! `supports_condition_applies` stays re-exported from the crate root.
//! This module names the declaration probe it calls.

use crate::supports::{self, supports_declaration};

// ---------------------------------------------------------------------------
// @supports evaluation
// ---------------------------------------------------------------------------

fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    s.as_bytes()
        .get(..prefix.len())
        .is_some_and(|b| b.eq_ignore_ascii_case(prefix.as_bytes()))
        .then(|| &s[prefix.len()..])
}

/// Evaluate an `@supports` condition: `prop: value` probes checked against
/// our supported-declaration set, combined with not/and/or per CSS Conditional.
pub fn supports_condition_applies(condition: &str) -> bool {
    let condition = condition.trim();
    let condition = strip_prefix_ci(condition, "@supports")
        .or_else(|| strip_prefix_ci(condition, "supports"))
        .unwrap_or(condition)
        .trim();
    eval_supports(condition, 0).unwrap_or(false)
}

/// Nesting cap for `not` / parenthesised groups; deeper conditions are
/// treated as unsupported instead of recursing until the stack overflows.
const MAX_SUPPORTS_DEPTH: u32 = 32;

fn eval_supports(condition: &str, depth: u32) -> Option<bool> {
    if depth > MAX_SUPPORTS_DEPTH {
        return None;
    }
    let depth = depth + 1;
    let condition = condition.trim();
    if condition.is_empty() {
        return None;
    }
    // Unwrap one enclosing parenthesized group: `(...)` or `((a) and (b))`.
    if condition.starts_with('(') && condition.ends_with(')') && balanced_inner_is_whole(condition)
    {
        return eval_supports(&condition[1..condition.len() - 1], depth);
    }
    if let Some(rest) = strip_keyword(condition, "not") {
        return eval_supports(rest, depth).map(|r| !r);
    }
    if let Some(parts) = split_top_level_keyword(condition, "or") {
        let results: Option<Vec<bool>> = parts.iter().map(|p| eval_supports(p, depth)).collect();
        return results.map(|rs| rs.iter().any(|&b| b));
    }
    if let Some(parts) = split_top_level_keyword(condition, "and") {
        let results: Option<Vec<bool>> = parts.iter().map(|p| eval_supports(p, depth)).collect();
        return results.map(|rs| rs.iter().all(|&b| b));
    }
    // Leaf: selector probes.
    // - `selector(<complex-selector>)` (CSS Conditional Rules 4): validate via
    //   `diting_dom::selector::supports_selector` (strict, non-forgiving parsing),
    //   with a narrow bare-pseudo fallback for Chrome-known simple pseudos not yet
    //   modeled as `PseudoClass` variants (e.g. `:in-range`, `:fullscreen`).
    // - Bare `:pseudo` (legacy single-pseudo shorthand used in internal probes):
    //   checked against `supports::pseudo_known`.
    let probe = condition.trim();
    if let Some(rest) = strip_prefix_ci(probe, "selector(") {
        if let Some(inner) = rest.strip_suffix(')') {
            if balanced_inner_is_whole(&probe[8..]) {
                let inner = inner.trim();
                if diting_dom::selector::supports_selector(inner) {
                    return Some(true);
                }
                if let Some(pseudo) = inner.strip_prefix(':') {
                    let is_bare_pseudo = !pseudo.contains('(')
                        && !pseudo.contains(')')
                        && !pseudo.bytes().any(|b| {
                            b.is_ascii_whitespace()
                                || matches!(b, b',' | b'>' | b'+' | b'~' | b'[' | b'.' | b'#')
                        });
                    if is_bare_pseudo {
                        let name = pseudo.trim_start_matches(':').to_ascii_lowercase();
                        return Some(supports::pseudo_known(&name));
                    }
                }
                return Some(false);
            }
        }
        return Some(false);
    }
    if let Some(pseudo) = probe.strip_prefix(':') {
        let head = pseudo.split('(').next().unwrap_or(pseudo);
        let known = supports::pseudo_known(&head.trim_start_matches(':').to_ascii_lowercase());
        return Some(known);
    }
    // Leaf: `(prop: value)` declaration probe.
    let probe = probe.trim_start_matches('(').trim_end_matches(')').trim();
    let (name, value) = probe.split_once(':')?;
    Some(supports_declaration(name.trim(), value.trim()))
}

/// Is the content between the outer parens one balanced group (not `(a)+(b)`)?
fn balanced_inner_is_whole(condition: &str) -> bool {
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for (i, c) in condition.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if let Some(q) = quote {
            if c == '\\' {
                escaped = true;
            } else if c == q {
                quote = None;
            }
            continue;
        }
        match c {
            '\\' => escaped = true,
            '"' | '\'' => quote = Some(c),
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 && i != condition.len() - 1 {
                    return false;
                }
            }
            _ => {}
        }
    }
    depth == 0
}

fn strip_keyword<'a>(condition: &'a str, keyword: &str) -> Option<&'a str> {
    if condition
        .get(..keyword.len())
        .is_some_and(|p| p.eq_ignore_ascii_case(keyword))
        && condition
            .as_bytes()
            .get(keyword.len())
            .is_some_and(|b| b.is_ascii_whitespace() || *b == b'(')
    {
        Some(condition[keyword.len()..].trim())
    } else {
        None
    }
}

/// Split on a top-level (depth-0, outside parens and strings) boolean keyword —
/// `@media`'s `and`-chains are cut here too.
pub(crate) fn split_top_level_keyword(condition: &str, keyword: &str) -> Option<Vec<String>> {
    let bytes = condition.as_bytes();
    let kw = keyword.as_bytes();
    let mut parts = Vec::new();
    let mut depth = 0i32;
    let mut quote: Option<u8> = None;
    let mut start = 0usize;
    let mut i = 0usize;
    let mut found = false;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' && i + 1 < bytes.len() {
                let next_len = condition[i + 1..].chars().next().map_or(1, char::len_utf8);
                i += 1 + next_len;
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
            b'(' => depth += 1,
            b')' => depth = (depth - 1).max(0),
            _ if depth == 0
                && i + kw.len() <= bytes.len()
                && bytes[i..i + kw.len()].eq_ignore_ascii_case(kw) =>
            {
                let before_ok =
                    i == 0 || bytes[i - 1].is_ascii_whitespace() || bytes[i - 1] == b')';
                let after_idx = i + kw.len();
                let after_ok = after_idx == bytes.len()
                    || bytes[after_idx].is_ascii_whitespace()
                    || bytes[after_idx] == b'(';
                let word_boundary_before = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
                if before_ok && after_ok && word_boundary_before {
                    // Avoid matching "and" inside "not": check no preceding space-less letter.
                    parts.push(condition[start..i].trim().to_string());
                    found = true;
                    i = after_idx;
                    start = i;
                    continue;
                }
            }
            _ => {}
        }
        i += 1;
    }
    if !found {
        return None;
    }
    parts.push(condition[start..].trim().to_string());
    Some(parts)
}

#[cfg(test)]
mod round48_tests {
    use super::*;

    #[test]
    fn supports_not_without_space_and_quoted_parens() {
        assert!(!supports_condition_applies("not(display: grid)"));
        assert!(supports_condition_applies("not(unknown-prop: 1)"));
        assert!(balanced_inner_is_whole(r#"(content: ") and (a: b)")"#));
        assert!(split_top_level_keyword(r#"(content: ") and (a: b)")"#, "and").is_none());
    }
}
