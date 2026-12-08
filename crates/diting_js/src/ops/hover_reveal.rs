//! Pure-CSS `:hover` / `:focus-within` disclosure detection for `MarkdownDom`.
//!
//! Scans the active parsed stylesheet rules (already `@media`-filtered for the
//! current viewport) for ancestor/sibling-triggered reveal rules such as
//! `.menu-btn:hover .dropdown { display: block }` or
//! `li:focus-within > ul { visibility: visible }`, strips the trigger
//! pseudo-classes, and resolves the matched target elements via `DomTree`.
//! Purely spec-driven (CSS Selectors 4 / CSS Display / CSS Visibility): no
//! class-name heuristics or site-specific rules.

use std::collections::HashSet;

use diting_css::ParsedRule;
use diting_dom::{DomTree, NodeId};

const MAX_HOVER_SELECTORS: usize = 256;

#[derive(Clone, Copy, Eq, PartialEq)]
enum DisplayEffect {
    Reveal,
    Hide,
    Neutral,
}

fn strip_important(raw: &str) -> (&str, bool) {
    let trimmed = raw.trim();
    if trimmed.len() >= 10 && trimmed[trimmed.len() - 10..].eq_ignore_ascii_case("!important") {
        (trimmed[..trimmed.len() - 10].trim_end(), true)
    } else {
        (trimmed, false)
    }
}

/// True when `declarations` explicitly reveals an element (`display` set to a
/// non-`none` box type, or `visibility: visible`) without simultaneously
/// hiding it via `display: none`.
fn declarations_reveal_element(declarations: &str) -> bool {
    // Fast prefilter before invoking the quote/comment-aware declaration splitter.
    if !contains_ascii_ci(declarations.as_bytes(), b"display")
        && !contains_ascii_ci(declarations.as_bytes(), b"visibility")
    {
        return false;
    }
    let mut display: Option<(DisplayEffect, bool)> = None;
    let mut visibility: Option<(bool, bool)> = None;
    for (name, value) in diting_css::split_declarations(declarations) {
        if name == "display" {
            let (clean, important) = strip_important(&value);
            let lower = clean.to_ascii_lowercase();
            let effect = if lower == "none" {
                DisplayEffect::Hide
            } else if lower.is_empty()
                || matches!(
                    lower.as_str(),
                    "initial" | "unset" | "revert" | "revert-layer"
                )
            {
                DisplayEffect::Neutral
            } else {
                DisplayEffect::Reveal
            };
            if !display.is_some_and(|(_, prev_imp)| prev_imp && !important) {
                display = Some((effect, important));
            }
        } else if name == "visibility" {
            let (clean, important) = strip_important(&value);
            let reveals = clean.eq_ignore_ascii_case("visible");
            let hides =
                clean.eq_ignore_ascii_case("hidden") || clean.eq_ignore_ascii_case("collapse");
            if (reveals || hides) && !visibility.is_some_and(|(_, prev_imp)| prev_imp && !important)
            {
                visibility = Some((reveals, important));
            }
        }
    }
    if matches!(display, Some((DisplayEffect::Hide, _))) {
        return false;
    }
    matches!(display, Some((DisplayEffect::Reveal, _))) || matches!(visibility, Some((true, _)))
}

fn contains_ascii_ci(haystack: &[u8], needle_lower: &[u8]) -> bool {
    if needle_lower.is_empty() || haystack.len() < needle_lower.len() {
        return false;
    }
    haystack
        .windows(needle_lower.len())
        .any(|w| w.eq_ignore_ascii_case(needle_lower))
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b >= 0x80
}

fn starts_with_ident_ci(bytes: &[u8], pos: usize, kw_lower: &[u8]) -> bool {
    let end = pos + kw_lower.len();
    if end > bytes.len() || !bytes[pos..end].eq_ignore_ascii_case(kw_lower) {
        return false;
    }
    bytes.get(end).is_none_or(|&b| !is_ident_byte(b))
}

fn is_boundary_before(b: Option<u8>) -> bool {
    matches!(
        b,
        None | Some(b' ' | b'\t' | b'\n' | b'\r' | b'\x0c' | b'>' | b'+' | b'~' | b'(' | b',')
    )
}

fn is_boundary_after(b: Option<u8>) -> bool {
    matches!(
        b,
        None | Some(b' ' | b'\t' | b'\n' | b'\r' | b'\x0c' | b'>' | b'+' | b'~' | b')' | b',')
    )
}

/// If `arm` is an ancestor- or preceding-sibling-triggered `:hover` /
/// `:focus-within` selector (i.e. at least one non-negated `:hover` or
/// `:focus-within` appears before a top-level combinator), returns the
/// selector with those pseudo-classes stripped so the disclosed element can be
/// queried directly. Pure self-hover rules (`a:hover`) and pseudo-element
/// rules (`.box:hover::after`) return `None`.
pub(crate) fn strip_trigger_hover_pseudos(arm: &str) -> Option<String> {
    let trimmed = arm.trim();
    if trimmed.is_empty() {
        return None;
    }
    let bytes = trimmed.as_bytes();
    let mut in_quote: Option<u8> = None;
    let mut bracket_depth = 0usize;
    // Stack of `(` nesting; entry is true when inside `:not(...)`.
    let mut paren_in_not: Vec<bool> = Vec::new();
    let mut strips: Vec<(usize, usize)> = Vec::new();
    let mut last_top_combinator: Option<usize> = None;

    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' {
            i = (i + 2).min(bytes.len());
            continue;
        }
        if let Some(q) = in_quote {
            if b == q {
                in_quote = None;
            }
            i += 1;
            continue;
        }
        match b {
            b'\'' | b'"' => {
                in_quote = Some(b);
                i += 1;
            }
            b'[' => {
                bracket_depth += 1;
                i += 1;
            }
            b']' => {
                bracket_depth = bracket_depth.saturating_sub(1);
                i += 1;
            }
            b'(' if bracket_depth == 0 => {
                let inherited_not = paren_in_not.last().copied().unwrap_or(false);
                let is_not = i >= 4
                    && bytes[i - 4..i].eq_ignore_ascii_case(b":not")
                    && (i == 4 || bytes[i - 5] != b':');
                paren_in_not.push(inherited_not || is_not);
                i += 1;
            }
            b')' if bracket_depth == 0 => {
                paren_in_not.pop();
                i += 1;
            }
            b':' if bracket_depth == 0 => {
                if bytes.get(i + 1) == Some(&b':') {
                    // Pseudo-element at top level cannot select a DOM element.
                    if paren_in_not.is_empty() {
                        return None;
                    }
                    i += 2;
                    continue;
                }
                if paren_in_not.is_empty()
                    && (starts_with_ident_ci(bytes, i + 1, b"before")
                        || starts_with_ident_ci(bytes, i + 1, b"after")
                        || starts_with_ident_ci(bytes, i + 1, b"first-line")
                        || starts_with_ident_ci(bytes, i + 1, b"first-letter"))
                {
                    return None;
                }
                let in_not = paren_in_not.last().copied().unwrap_or(false);
                if starts_with_ident_ci(bytes, i + 1, b"hover") {
                    let end = i + 1 + b"hover".len();
                    if !in_not {
                        strips.push((i, end));
                    }
                    i = end;
                    continue;
                }
                if starts_with_ident_ci(bytes, i + 1, b"focus-within") {
                    let end = i + 1 + b"focus-within".len();
                    if !in_not {
                        strips.push((i, end));
                    }
                    i = end;
                    continue;
                }
                i += 1;
            }
            b'>' | b'+' | b'~' | b' ' | b'\t' | b'\n' | b'\r' | b'\x0c'
                if bracket_depth == 0 && paren_in_not.is_empty() =>
            {
                last_top_combinator = Some(i);
                i += 1;
            }
            _ => {
                i += 1;
            }
        }
    }

    let last_comb = last_top_combinator?;
    if !strips.iter().any(|&(_, end)| end <= last_comb) {
        return None;
    }

    let mut out = String::with_capacity(trimmed.len());
    let mut cursor = 0usize;
    for &(start, end) in &strips {
        out.push_str(&trimmed[cursor..start]);
        let prev = if start > 0 {
            Some(bytes[start - 1])
        } else {
            None
        };
        let next = bytes.get(end).copied();
        if is_boundary_before(prev) && is_boundary_after(next) {
            out.push('*');
        }
        cursor = end;
    }
    out.push_str(&trimmed[cursor..]);
    let cleaned = out.trim();
    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned.to_string())
    }
}

/// Collect all element `NodeId`s that an active stylesheet rule explicitly
/// reveals (`display` non-`none` or `visibility: visible`) when an ancestor or
/// preceding sibling matches `:hover` or `:focus-within`.
pub(crate) fn collect_hover_revealed_nodes(
    dom: &DomTree,
    rules: &[ParsedRule],
    scope_root: Option<NodeId>,
) -> HashSet<NodeId> {
    let mut stripped_selectors: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    for rule in rules {
        let sel_bytes = rule.selector.as_bytes();
        if !sel_bytes.contains(&b':') {
            continue;
        }
        if !contains_ascii_ci(sel_bytes, b":hover")
            && !contains_ascii_ci(sel_bytes, b":focus-within")
        {
            continue;
        }
        if !declarations_reveal_element(&rule.declarations) {
            continue;
        }
        for arm in diting_css::split_top_level_commas(&rule.selector) {
            if let Some(stripped) = strip_trigger_hover_pseudos(&arm) {
                if seen.insert(stripped.clone()) {
                    stripped_selectors.push(stripped);
                    if stripped_selectors.len() >= MAX_HOVER_SELECTORS {
                        break;
                    }
                }
            }
        }
        if stripped_selectors.len() >= MAX_HOVER_SELECTORS {
            break;
        }
    }

    let mut revealed = HashSet::new();
    for sel in &stripped_selectors {
        let matched = match scope_root {
            Some(root) => dom.query_selector_all_from(root, sel),
            None => dom.query_selector_all(sel),
        };
        if let Ok(nodes) = matched {
            revealed.extend(nodes);
        }
    }
    revealed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_trigger_hover_keeps_ancestor_and_rejects_self_or_negated() {
        assert_eq!(
            strip_trigger_hover_pseudos(".s-top-left-new .s-top-more-btn:hover .s-top-more"),
            Some(".s-top-left-new .s-top-more-btn .s-top-more".to_string())
        );
        assert_eq!(
            strip_trigger_hover_pseudos("li:focus-within > ul.sub"),
            Some("li > ul.sub".to_string())
        );
        assert_eq!(
            strip_trigger_hover_pseudos(":hover > .menu"),
            Some("* > .menu".to_string())
        );
        assert_eq!(
            strip_trigger_hover_pseudos(".parent:hover .child:hover"),
            Some(".parent .child".to_string())
        );
        assert_eq!(strip_trigger_hover_pseudos("a:hover"), None);
        assert_eq!(strip_trigger_hover_pseudos("nav > a:hover"), None);
        assert_eq!(
            strip_trigger_hover_pseudos(".nav li:not(:hover) > ul"),
            None
        );
        assert_eq!(strip_trigger_hover_pseudos(".btn:hover .tip::after"), None);
    }

    #[test]
    fn declarations_reveal_checks_display_and_visibility() {
        assert!(declarations_reveal_element("display: block; color: red"));
        assert!(declarations_reveal_element("display: flex !important;"));
        assert!(declarations_reveal_element(
            "visibility: visible; opacity: 1"
        ));
        assert!(!declarations_reveal_element("display: none"));
        assert!(!declarations_reveal_element(
            "display: none !important; visibility: visible"
        ));
        assert!(!declarations_reveal_element("color: blue; opacity: 1"));
    }
}
