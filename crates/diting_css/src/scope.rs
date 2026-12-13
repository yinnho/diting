//! `@scope (root) [to (limit)] { … }` (CSS Cascade 6).
//!
//! The inner rules are parsed as ordinary rules, then each selector is
//! re-rooted: `S` becomes `:where(root) S` (the root adds no specificity),
//! `:scope` becomes `:is(root)`, and a `to (limit)` lower bound excludes the
//! limit elements and everything under them inside the root.

use super::nesting::split_top_commas;

/// The first balanced `( … )` group of `s` and what follows it.
fn paren_group(s: &str) -> Option<(&str, &str)> {
    let s = s.trim_start();
    let body = s.strip_prefix('(')?;
    let mut depth = 1;
    for (i, c) in body.char_indices() {
        match c {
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
    let limit = rest
        .trim()
        .strip_prefix("to")
        .and_then(paren_group)
        .map(|(l, _)| l.trim().to_string());
    Some((root.trim().to_string(), limit))
}

/// Cap rewritten `@scope` selector size so nested `@scope (:scope :scope)`
/// cannot expand `:scope` exponentially.
const MAX_SCOPED_SELECTOR_BYTES: usize = 16_384;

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
        let scope_count = s.matches(":scope").count();
        let piece_len = if scope_count > 0 {
            s.len()
                .saturating_sub(scope_count.saturating_mul(":scope".len()))
                .saturating_add(scope_count.saturating_mul(root_is.len()))
                .saturating_add(bound.len())
        } else {
            ":where(".len() + root.len() + ") ".len() + s.len() + bound.len()
        };
        let sep = if out.is_empty() { 0 } else { 2 };
        total_bytes = total_bytes.saturating_add(sep).saturating_add(piece_len);
        if total_bytes > MAX_SCOPED_SELECTOR_BYTES {
            return String::new();
        }
        if scope_count > 0 {
            out.push(format!("{}{bound}", s.replace(":scope", &root_is)));
        } else {
            out.push(format!(":where({root}) {s}{bound}"));
        }
    }
    out.join(", ")
}
