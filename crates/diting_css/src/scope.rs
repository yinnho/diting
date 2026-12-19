//! `@scope (root) [to (limit)] { … }` (CSS Cascade 6).
//!
//! The inner rules are parsed as ordinary rules, then each selector is
//! re-rooted: `S` becomes `:where(root) S` (the root adds no specificity),
//! `:scope` becomes `:is(root)`, and a `to (limit)` lower bound excludes the
//! limit elements and everything under them inside the root.

use diting_dom::split_top_level_commas_raw as split_top_commas;

/// The first balanced `( … )` group of `s` and what follows it, respecting
/// quoted strings and backslash escapes.
fn paren_group(s: &str) -> Option<(&str, &str)> {
    let s = s.trim_start();
    let body = s.strip_prefix('(')?;
    let mut depth = 1;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for (i, c) in body.char_indices() {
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
                if depth == 0 {
                    return Some((&body[..i], &body[i + 1..]));
                }
            }
            _ => {}
        }
    }
    None
}

/// `(root) [to (limit)]` → (root selector list, optional limit list). A
/// prelude-less `@scope` has no ancestor to root at: `None`.
pub(super) fn parse_prelude(prelude: &str) -> Option<(String, Option<String>)> {
    let (root, rest) = paren_group(prelude)?;
    let rest_trim = rest.trim();
    let after_to = if rest_trim.len() >= 2
        && rest_trim.as_bytes()[..2].eq_ignore_ascii_case(b"to")
        && rest_trim
            .as_bytes()
            .get(2)
            .is_some_and(|b| b.is_ascii_whitespace() || *b == b'(')
    {
        Some(&rest_trim[2..])
    } else {
        None
    };
    let limit = after_to
        .and_then(paren_group)
        .map(|(l, _)| l.trim().to_string());
    Some((root.trim().to_string(), limit))
}

/// Cap rewritten `@scope` selector size so nested `@scope (:scope :scope)`
/// cannot expand `:scope` exponentially.
const MAX_SCOPED_SELECTOR_BYTES: usize = 16_384;

/// Replace unquoted `:scope` pseudo-class tokens (ASCII case-insensitive,
/// respecting identifier boundaries so `:scope-foo` and `":scope"` stay intact).
fn replace_scope_tokens(s: &str, replacement: &str, limit: usize) -> Option<(String, usize)> {
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut quote: Option<u8> = None;
    let mut i = 0usize;
    let mut count = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' && i + 1 < bytes.len() {
                let next_ch = s[i + 1..].chars().next().unwrap();
                out.push('\\');
                out.push(next_ch);
                i += 1 + next_ch.len_utf8();
            } else {
                if b == q {
                    quote = None;
                }
                let ch = s[i..].chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
            }
        } else if b == b'\\' && i + 1 < bytes.len() {
            let next_ch = s[i + 1..].chars().next().unwrap();
            out.push('\\');
            out.push(next_ch);
            i += 1 + next_ch.len_utf8();
        } else if b == b'"' || b == b'\'' {
            quote = Some(b);
            out.push(b as char);
            i += 1;
        } else if b == b':'
            && i + 6 <= bytes.len()
            && bytes[i..i + 6].eq_ignore_ascii_case(b":scope")
            && !bytes
                .get(i + 6)
                .is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'-' || *c == b'_')
        {
            count += 1;
            if out.len().saturating_add(replacement.len()) > limit {
                return None;
            }
            out.push_str(replacement);
            i += 6;
        } else {
            let ch = s[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
        if out.len() > limit {
            return None;
        }
    }
    Some((out, count))
}

/// Re-root one selector list under the scope. Returns an empty string if the
/// rewritten selector would exceed `MAX_SCOPED_SELECTOR_BYTES`.
pub(super) fn rewrite(selector: &str, root: &str, limit: Option<&str>) -> String {
    if selector.len() > MAX_SCOPED_SELECTOR_BYTES || root.len() > MAX_SCOPED_SELECTOR_BYTES {
        return String::new();
    }
    let bound = limit
        .map(|l| format!(":not(:is({root}) :is({l}), :is({root}) :is({l}) *)"))
        .unwrap_or_default();
    if bound.len() > MAX_SCOPED_SELECTOR_BYTES {
        return String::new();
    }
    let root_is = format!(":is({root})");
    let parts = split_top_commas(selector);
    let mut out = Vec::new();
    let mut total_bytes = 0usize;
    for raw in &parts {
        let s = raw.trim();
        if s.is_empty() {
            continue;
        }
        let sep = if out.is_empty() { 0 } else { 2 };
        let remaining = MAX_SCOPED_SELECTOR_BYTES.saturating_sub(total_bytes.saturating_add(sep));
        let Some((replaced, scope_count)) =
            replace_scope_tokens(s, &root_is, remaining.saturating_sub(bound.len()))
        else {
            return String::new();
        };
        let item = if scope_count > 0 {
            format!("{replaced}{bound}")
        } else {
            let need = ":where(".len() + root.len() + ") ".len() + s.len() + bound.len();
            if need > remaining {
                return String::new();
            }
            format!(":where({root}) {s}{bound}")
        };
        total_bytes = total_bytes.saturating_add(sep).saturating_add(item.len());
        if total_bytes > MAX_SCOPED_SELECTOR_BYTES {
            return String::new();
        }
        out.push(item);
    }
    out.join(", ")
}

#[cfg(test)]
mod round49_tests {
    use super::*;

    #[test]
    fn scope_handles_quoted_parens_ci_to_and_quoted_or_prefixed_scope() {
        let (root, limit) = parse_prelude(r#"([data-x=")"]) TO (.inner)"#)
            .expect("case-insensitive TO and quoted )");
        assert_eq!(root, r#"[data-x=")"]"#);
        assert_eq!(limit.as_deref(), Some(".inner"));

        assert_eq!(
            rewrite(r#"[data-k=":scope"]"#, ".card", None),
            r#":where(.card) [data-k=":scope"]"#
        );
        assert_eq!(
            rewrite(":scope-custom", ".card", None),
            ":where(.card) :scope-custom"
        );
        assert_eq!(rewrite(":SCOPE > p", ".card", None), ":is(.card) > p");
    }
}
