//! Pseudo-class matching helpers, `:host:has(...)` shadow-tree relative
//! selector matching, and CSSOM selector validation/serialization.
//! Split out of `selector.rs` (god-file ratchet).

use diting_cssparser::ToCss;
use diting_html5ever::ns;
use diting_selectors::matching::{
    matches_selector_list, MatchingContext, MatchingForInvalidation, MatchingMode,
    NeedsSelectorFlags,
};
use diting_selectors::parser::ParseRelative;
use diting_selectors::{Element as _, SelectorList};

use super::{parse_selector, DitingSelector, DomElement, StrictSelectorParser};
use crate::tree::{DomTree, Node, NodeData, NodeId};

/// Chrome's `:focus-visible` text-entry family: `<textarea>`, text-like `<input>`,
/// or `[contenteditable]` host. Non-text inputs (`button`, `submit`, `reset`,
/// `image`, `checkbox`, `radio`, `range`, `color`, `file`, `hidden`) are excluded.
pub(crate) fn is_text_entry_node(n: &Node) -> bool {
    let Some(e) = n.as_element() else {
        return false;
    };
    let local = e.local.to_ascii_lowercase();
    if local.as_str() == "textarea" {
        return true;
    }
    if local.as_str() == "input" {
        let t = n
            .get_attribute("type")
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_else(|| "text".into());
        return !matches!(
            t.as_str(),
            "button"
                | "submit"
                | "reset"
                | "image"
                | "checkbox"
                | "radio"
                | "range"
                | "color"
                | "file"
                | "hidden"
        );
    }
    n.get_attribute("contenteditable").is_some_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "" | "true" | "plaintext-only"
        )
    })
}

/// HTML §3.2.6.4 directionality resolution for `:dir()`:
/// - `dir="rtl"` / `dir="ltr"` (ASCII CI) resolve directly.
/// - `dir="auto"` resolves from value (for `<input>`/`<textarea>`) or first
///   strong-direction character in tree order (skipping `<bdi>`, `<script>`,
///   `<style>`, `<textarea>`, and descendants with a valid `dir` attr).
/// - `<bdi>` without a valid `dir` attr implicitly behaves as `dir="auto"`.
/// - `<input type="tel">` without a valid `dir` attr implicitly resolves to `ltr`.
/// - Invalid `dir` values on other elements are ignored and inherit from parent.
pub(super) fn resolved_dir_rtl(tree: &DomTree, node_id: NodeId) -> bool {
    let mut cur = Some(node_id);
    let mut hops = 0usize;
    while let Some(id) = cur {
        hops += 1;
        if hops > 4096 {
            break;
        }
        enum Step {
            Rtl,
            Ltr,
            AutoSubtree,
            AutoTextarea,
            Next(Option<NodeId>),
        }
        let step = tree
            .with_node(id, |n| {
                let parent = n.parent;
                let (is_html, local) = match n.as_element() {
                    Some(e) => (e.ns == ns!(html), e.local.as_str()),
                    None => return Step::Next(parent),
                };
                if let Some(d) = n.get_attribute("dir") {
                    if d.eq_ignore_ascii_case("rtl") {
                        return Step::Rtl;
                    }
                    if d.eq_ignore_ascii_case("ltr") {
                        return Step::Ltr;
                    }
                    if d.eq_ignore_ascii_case("auto") {
                        if is_html && local == "input" {
                            let ty = n.get_attribute("type").unwrap_or("text");
                            let non_text = matches!(
                                ty.to_ascii_lowercase().as_str(),
                                "date"
                                    | "month"
                                    | "week"
                                    | "time"
                                    | "datetime-local"
                                    | "number"
                                    | "range"
                                    | "color"
                                    | "checkbox"
                                    | "radio"
                                    | "file"
                                    | "image"
                            );
                            if non_text {
                                return Step::Ltr;
                            }
                            let val = n
                                .live_value()
                                .or_else(|| n.get_attribute("value"))
                                .unwrap_or("");
                            return if first_strong_str(val).unwrap_or(false) {
                                Step::Rtl
                            } else {
                                Step::Ltr
                            };
                        }
                        if is_html && local == "textarea" {
                            if let Some(lv) = n.live_value() {
                                return if first_strong_str(lv).unwrap_or(false) {
                                    Step::Rtl
                                } else {
                                    Step::Ltr
                                };
                            }
                            return Step::AutoTextarea;
                        }
                        return Step::AutoSubtree;
                    }
                }
                if is_html && local == "bdi" {
                    return Step::AutoSubtree;
                }
                if is_html
                    && local == "input"
                    && n.get_attribute("type")
                        .is_some_and(|t| t.eq_ignore_ascii_case("tel"))
                {
                    return Step::Ltr;
                }
                Step::Next(parent)
            })
            .unwrap_or(Step::Ltr);
        match step {
            Step::Rtl => return true,
            Step::Ltr => return false,
            Step::AutoSubtree => return first_strong_rtl_subtree(tree, id).unwrap_or(false),
            Step::AutoTextarea => {
                let tc = tree.text_content(id);
                return first_strong_str(&tc).unwrap_or(false);
            }
            Step::Next(parent) => {
                cur = parent.or_else(|| tree.shadow_host(id));
            }
        }
    }
    false
}

fn first_strong_str(s: &str) -> Option<bool> {
    s.chars().find_map(strong_dir)
}

fn first_strong_rtl_subtree(tree: &DomTree, root: NodeId) -> Option<bool> {
    let mut stack = Vec::new();
    let mut child = tree.with_node(root, |n| n.first_child).flatten();
    let mut rev = Vec::new();
    while let Some(cid) = child {
        rev.push(cid);
        child = tree.with_node(cid, |n| n.next_sibling).flatten();
    }
    stack.extend(rev.into_iter().rev());
    let mut visited = 0usize;
    while let Some(id) = stack.pop() {
        visited += 1;
        if visited > 16_384 {
            break;
        }
        enum Visit {
            Found(bool),
            Skip,
            Descend(Option<NodeId>),
        }
        let v = tree
            .with_node(id, |n| match &n.data {
                NodeData::Text { contents } => match first_strong_str(contents) {
                    Some(b) => Visit::Found(b),
                    None => Visit::Skip,
                },
                NodeData::Element { name, .. } => {
                    if name.ns == ns!(html)
                        && matches!(name.local.as_str(), "bdi" | "script" | "style" | "textarea")
                    {
                        return Visit::Skip;
                    }
                    if let Some(d) = n.get_attribute("dir") {
                        if d.eq_ignore_ascii_case("ltr")
                            || d.eq_ignore_ascii_case("rtl")
                            || d.eq_ignore_ascii_case("auto")
                        {
                            return Visit::Skip;
                        }
                    }
                    Visit::Descend(n.first_child)
                }
                _ => Visit::Skip,
            })
            .unwrap_or(Visit::Skip);
        match v {
            Visit::Found(b) => return Some(b),
            Visit::Skip => {}
            Visit::Descend(first_child) => {
                let mut children = Vec::new();
                let mut cur = first_child;
                while let Some(cid) = cur {
                    children.push(cid);
                    cur = tree.with_node(cid, |n| n.next_sibling).flatten();
                }
                stack.extend(children.into_iter().rev());
            }
        }
    }
    None
}

/// One character's strong bidi direction (`Some(true)` = RTL, `Some(false)` = LTR).
fn strong_dir(c: char) -> Option<bool> {
    let cp = c as u32;
    if matches!(
        cp,
        0x0590..=0x05FF
            | 0x0600..=0x06FF
            | 0x0700..=0x074F
            | 0x0750..=0x077F
            | 0x0780..=0x07BF
            | 0x07C0..=0x07FF
            | 0x0800..=0x08FF
            | 0x200F
            | 0xFB1D..=0xFDFF
            | 0xFE70..=0xFEFC
    ) {
        return Some(true);
    }
    if c.is_ascii_alphabetic()
        || cp == 0x200E
        || matches!(cp, 0x00C0..=0x024F | 0x0370..=0x03FF | 0x0400..=0x04FF)
    {
        return Some(false);
    }
    None
}

/// `:read-write` matching helper (editable controls + contenteditable chain).
pub(super) fn is_read_write(el: &DomElement<'_>) -> bool {
    let control = el
        .tree
        .with_node(el.node_id, |n| {
            let e = n.as_element()?;
            let local = e.local.to_ascii_lowercase();
            let editable_control = if local.as_str() == "textarea" {
                true
            } else if local.as_str() == "input" {
                let t = n
                    .get_attribute("type")
                    .map(|s| s.to_ascii_lowercase())
                    .unwrap_or_else(|| "text".into());
                !matches!(
                    t.as_str(),
                    "button"
                        | "submit"
                        | "reset"
                        | "image"
                        | "checkbox"
                        | "radio"
                        | "file"
                        | "hidden"
                        | "range"
                        | "color"
                )
            } else {
                false
            };
            Some(
                editable_control
                    && n.get_attribute("readonly").is_none()
                    && !el.tree.is_control_disabled(el.node_id),
            )
        })
        .flatten()
        .unwrap_or(false);
    if control {
        return true;
    }
    let mut cur = Some(el.node_id);
    while let Some(id) = cur {
        let state = el
            .tree
            .with_node(id, |n| {
                n.get_attribute("contenteditable").and_then(|v| {
                    match v.trim().to_ascii_lowercase().as_str() {
                        "" | "true" | "plaintext-only" => Some(true),
                        "false" => Some(false),
                        _ => None,
                    }
                })
            })
            .flatten();
        if let Some(editable) = state {
            return editable;
        }
        cur = el.tree.with_node(id, |n| n.parent).flatten();
    }
    false
}

/// CSS Selectors Level 4 §14.3.7 / HTML §4.15.3 `:placeholder-shown`.
pub(super) fn is_placeholder_shown(el: &DomElement<'_>) -> bool {
    enum Kind {
        None,
        Input { empty: bool },
        Textarea { live_empty: Option<bool> },
    }
    let kind = el
        .tree
        .with_node(el.node_id, |n| {
            let Some(e) = n.as_element() else {
                return Kind::None;
            };
            let Some(_ph) = n.get_attribute("placeholder") else {
                return Kind::None;
            };
            let local = e.local.to_ascii_lowercase();
            if local.as_str() == "textarea" {
                return Kind::Textarea {
                    live_empty: n.live_value().map(str::is_empty),
                };
            }
            if local.as_str() == "input" {
                let t = n
                    .get_attribute("type")
                    .map(|s| s.to_ascii_lowercase())
                    .unwrap_or_else(|| "text".into());
                let supports_placeholder = !matches!(
                    t.as_str(),
                    "hidden"
                        | "checkbox"
                        | "radio"
                        | "file"
                        | "submit"
                        | "image"
                        | "reset"
                        | "button"
                        | "range"
                        | "color"
                        | "date"
                        | "month"
                        | "week"
                        | "time"
                        | "datetime-local"
                );
                if !supports_placeholder {
                    return Kind::None;
                }
                let val = n
                    .live_value()
                    .or_else(|| n.get_attribute("value"))
                    .unwrap_or("");
                return Kind::Input {
                    empty: val.is_empty(),
                };
            }
            Kind::None
        })
        .unwrap_or(Kind::None);
    match kind {
        Kind::None => false,
        Kind::Input { empty } => empty,
        Kind::Textarea {
            live_empty: Some(empty),
        } => empty,
        Kind::Textarea { live_empty: None } => el.tree.text_content(el.node_id).is_empty(),
    }
}

/// HTML §4.15.3 `:required` / `:optional` applicability.
pub(super) fn supports_required_attr(el: &DomElement<'_>) -> bool {
    el.tree
        .with_node(el.node_id, |n| {
            let Some(e) = n.as_element() else {
                return false;
            };
            let local = e.local.to_ascii_lowercase();
            if matches!(local.as_str(), "select" | "textarea") {
                return true;
            }
            if local.as_str() == "input" {
                let t = n
                    .get_attribute("type")
                    .map(|s| s.to_ascii_lowercase())
                    .unwrap_or_else(|| "text".into());
                return !matches!(
                    t.as_str(),
                    "hidden" | "range" | "color" | "button" | "submit" | "reset" | "image"
                );
            }
            false
        })
        .unwrap_or(false)
}

/// HTML §4.15.3 `:default`.
pub(super) fn is_default_control(el: &DomElement<'_>) -> bool {
    enum Kind {
        No,
        Yes,
        SubmitButton,
    }
    let kind = el
        .tree
        .with_node(el.node_id, |n| {
            let Some(e) = n.as_element() else {
                return Kind::No;
            };
            let local = e.local.to_ascii_lowercase();
            match local.as_str() {
                "option" => {
                    if n.get_attribute("selected").is_some() {
                        Kind::Yes
                    } else {
                        Kind::No
                    }
                }
                "input" => {
                    let t = n
                        .get_attribute("type")
                        .map(|s| s.to_ascii_lowercase())
                        .unwrap_or_default();
                    if matches!(t.as_str(), "checkbox" | "radio") {
                        if n.get_attribute("checked").is_some() {
                            Kind::Yes
                        } else {
                            Kind::No
                        }
                    } else if matches!(t.as_str(), "submit" | "image") {
                        Kind::SubmitButton
                    } else {
                        Kind::No
                    }
                }
                "button" => {
                    let t = n
                        .get_attribute("type")
                        .map(|s| s.to_ascii_lowercase())
                        .unwrap_or_default();
                    if t.is_empty() || t == "submit" {
                        Kind::SubmitButton
                    } else {
                        Kind::No
                    }
                }
                _ => Kind::No,
            }
        })
        .unwrap_or(Kind::No);
    match kind {
        Kind::No => false,
        Kind::Yes => true,
        Kind::SubmitButton => {
            let in_select = |id: NodeId| {
                el.tree.ancestors(id).into_iter().any(|a| {
                    el.tree
                        .with_node(a, |n| {
                            n.as_element()
                                .is_some_and(|e| e.local.as_str().eq_ignore_ascii_case("select"))
                        })
                        .unwrap_or(false)
                })
            };
            if in_select(el.node_id) {
                return false;
            }
            let form_of = |id: NodeId| {
                el.tree.ancestors(id).into_iter().find(|a| {
                    el.tree
                        .with_node(*a, |n| {
                            n.as_element()
                                .is_some_and(|e| e.local.as_str().eq_ignore_ascii_case("form"))
                        })
                        .unwrap_or(false)
                })
            };
            let Some(owner) = form_of(el.node_id) else {
                return false;
            };
            let first_submit = el.tree.descendants(owner).into_iter().find(|&id| {
                let is_sub = el
                    .tree
                    .with_node(id, |n| {
                        let Some(e) = n.as_element() else {
                            return false;
                        };
                        let local = e.local.to_ascii_lowercase();
                        if local.as_str() == "button" {
                            let t = n
                                .get_attribute("type")
                                .map(|s| s.to_ascii_lowercase())
                                .unwrap_or_default();
                            return t.is_empty() || t == "submit";
                        }
                        if local.as_str() == "input" {
                            return n.get_attribute("type").is_some_and(|t| {
                                t.eq_ignore_ascii_case("submit") || t.eq_ignore_ascii_case("image")
                            });
                        }
                        false
                    })
                    .unwrap_or(false);
                is_sub && !in_select(id) && form_of(id) == Some(owner)
            });
            first_submit == Some(el.node_id)
        }
    }
}

use crate::split_top_level_commas_raw as split_top_level_commas;

/// Find the index of the matching `)` for an opening `(` right before `s`.
fn find_matching_paren(s: &str) -> Option<usize> {
    let mut depth = 1i32;
    let mut quote: Option<char> = None;
    let mut chars = s.char_indices();
    while let Some((i, c)) = chars.next() {
        if c == '\\' {
            let _ = chars.next();
            continue;
        }
        if let Some(q) = quote {
            if c == q {
                quote = None;
            }
            continue;
        }
        match c {
            '"' | '\'' => quote = Some(c),
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

/// Split the first top-level combinator in `sel` (after any compound selector) into
/// `(first_compound, combinator_and_rest)` for direct-child `:host:has(> A ...)` matching.
fn split_first_combinator(sel: &str) -> Option<(&str, &str)> {
    let s = sel.trim();
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    let mut chars = s.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        if c == '\\' {
            let _ = chars.next();
            continue;
        }
        if let Some(q) = quote {
            if c == q {
                quote = None;
            }
            continue;
        }
        match c {
            '"' | '\'' => quote = Some(c),
            '(' | '[' => depth += 1,
            ')' | ']' => depth = (depth - 1).max(0),
            '>' | '+' | '~' if depth == 0 && i > 0 => {
                return Some((s[..i].trim(), s[i..].trim()));
            }
            c if depth == 0 && c.is_ascii_whitespace() && i > 0 => {
                let rest = s[i..].trim();
                if !rest.is_empty() {
                    return Some((s[..i].trim(), rest));
                }
            }
            _ => {}
        }
    }
    None
}

/// Evaluate `:host:has(<rel_selector>)` against the shadow tree owned by `host_id`.
pub(super) fn matches_host_has(tree: &DomTree, host_id: NodeId, rel_selector: &str) -> bool {
    let Some(sr) = tree.shadow_root(host_id) else {
        return false;
    };
    let quirks = tree.selector_quirks_mode();
    let mut caches = diting_selectors::context::SelectorCaches::default();
    for item in split_top_level_commas(rel_selector) {
        let trimmed = item.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.starts_with('+') || trimmed.starts_with('~') {
            // Inside a shadow tree, `:host` has no siblings.
            continue;
        }
        if let Some(after_gt) = trimmed.strip_prefix('>') {
            let inner = after_gt.trim();
            if inner.is_empty() {
                continue;
            }
            let direct_children: Vec<NodeId> = {
                let mut out = Vec::new();
                let mut cur = tree.with_node(sr, |n| n.first_child).flatten();
                while let Some(cid) = cur {
                    let (is_el, next) = tree
                        .with_node(cid, |n| (n.is_element(), n.next_sibling))
                        .unwrap_or((false, None));
                    if is_el {
                        out.push(cid);
                    }
                    cur = next;
                }
                out
            };
            if let Some((head, tail)) = split_first_combinator(inner) {
                let Ok(head_list) = parse_selector(head) else {
                    continue;
                };
                let scoped = format!(":scope {tail}");
                let Ok(tail_list) = parse_selector(&scoped) else {
                    continue;
                };
                let all_desc = tree.descendants(sr);
                for &cid in &direct_children {
                    let mut ctx = MatchingContext::new(
                        MatchingMode::Normal,
                        None,
                        &mut caches,
                        quirks,
                        NeedsSelectorFlags::No,
                        MatchingForInvalidation::No,
                    );
                    let cel = DomElement::new(tree, cid);
                    if !matches_selector_list(&head_list, cel, &mut ctx) {
                        continue;
                    }
                    let mut sctx = MatchingContext::new(
                        MatchingMode::Normal,
                        None,
                        &mut caches,
                        quirks,
                        NeedsSelectorFlags::No,
                        MatchingForInvalidation::No,
                    );
                    sctx.scope_element = Some(cel.opaque());
                    for &did in &all_desc {
                        if !tree.with_node(did, |n| n.is_element()).unwrap_or(false) {
                            continue;
                        }
                        if matches_selector_list(&tail_list, DomElement::new(tree, did), &mut sctx)
                        {
                            return true;
                        }
                    }
                }
            } else {
                let Ok(list) = parse_selector(inner) else {
                    continue;
                };
                for &cid in &direct_children {
                    let mut ctx = MatchingContext::new(
                        MatchingMode::Normal,
                        None,
                        &mut caches,
                        quirks,
                        NeedsSelectorFlags::No,
                        MatchingForInvalidation::No,
                    );
                    if matches_selector_list(&list, DomElement::new(tree, cid), &mut ctx) {
                        return true;
                    }
                }
            }
        } else {
            let Ok(list) = parse_selector(trimmed) else {
                continue;
            };
            for did in tree.descendants(sr) {
                if !tree.with_node(did, |n| n.is_element()).unwrap_or(false) {
                    continue;
                }
                let mut ctx = MatchingContext::new(
                    MatchingMode::Normal,
                    None,
                    &mut caches,
                    quirks,
                    NeedsSelectorFlags::No,
                    MatchingForInvalidation::No,
                );
                if matches_selector_list(&list, DomElement::new(tree, did), &mut ctx) {
                    return true;
                }
            }
        }
    }
    false
}

/// Build a combinator-free compound specificity carrier matching any element
/// (`*`) with exact `(ids, classes, types)` specificity equal to `spec`.
fn host_has_spec_carrier(has_arg: &str) -> String {
    let Ok(list) = parse_selector(has_arg) else {
        return String::new();
    };
    let max_spec = list
        .slice()
        .iter()
        .map(|s| s.specificity())
        .max()
        .unwrap_or(0);
    let ids = ((max_spec >> 20) & 0x3ff).min(16) as usize;
    let classes = ((max_spec >> 10) & 0x3ff).min(32) as usize;
    let types = (max_spec & 0x3ff).min(32) as usize;
    let mut out = String::new();
    for _ in 0..ids {
        out.push_str(":is(*, #_)");
    }
    for _ in 0..classes {
        out.push_str(":is(*, ._)");
    }
    for _ in 0..types {
        out.push_str(":is(*, a)");
    }
    out
}

const MAX_HOST_HAS_REWRITE_DEPTH: usize = 64;

/// Rewrite `:host`/`:host(...)`/`:host-context(...)` combined with one or more
/// `:has(...)` (in any order, including inside `:not()`/`:is()`/`:where()`) into
/// a featureless-safe form preserving exact Selectors 4 specificity without
/// placing combinators inside `:host(...)`.
pub(super) fn rewrite_host_has_selector(sel: &str) -> Option<String> {
    // Peel any encoded `@namespace` header (`\x01...\x01`) so comma/combinator
    // splitting never corrupts the header and only rewrites the selector body.
    let (ns_prefix, body) = if let Some(rest) = sel.strip_prefix('\x01') {
        if let Some(end) = rest.find('\x01') {
            (&sel[..end + 2], &sel[end + 2..])
        } else {
            ("", sel)
        }
    } else {
        ("", sel)
    };
    let lower = body.to_ascii_lowercase();
    if !lower.contains(":host") || !lower.contains(":has(") {
        return None;
    }
    let mut changed = false;
    let out = rewrite_host_has_list(body, &mut changed, 0);
    changed.then(|| {
        if ns_prefix.is_empty() {
            out
        } else {
            format!("{ns_prefix}{out}")
        }
    })
}

fn rewrite_host_has_list(sel: &str, changed: &mut bool, depth: usize) -> String {
    if depth >= MAX_HOST_HAS_REWRITE_DEPTH {
        return sel.to_string();
    }
    let mut parts = Vec::new();
    for raw_part in split_top_level_commas(sel) {
        let trimmed = raw_part.trim();
        parts.push(rewrite_host_has_complex(trimmed, changed, depth));
    }
    parts.join(", ")
}

fn rewrite_host_has_complex(sel: &str, changed: &mut bool, rec_depth: usize) -> String {
    // Split into alternating compound segments and combinator/whitespace spans
    // at top-level (depth 0, outside quotes).
    let bytes = sel.as_bytes();
    let mut out = String::with_capacity(sel.len() + 32);
    let mut i = 0usize;
    let mut comp_start = 0usize;
    let mut depth = 0i32;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 1 + sel[i + 1..].chars().next().map_or(1, char::len_utf8);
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
            b'(' | b'[' => depth += 1,
            b')' | b']' => depth = (depth - 1).max(0),
            b'>' | b'+' | b'~' | b' ' | b'\t' | b'\n' | b'\r' if depth == 0 => {
                if comp_start < i {
                    out.push_str(&rewrite_host_has_compound(
                        &sel[comp_start..i],
                        changed,
                        rec_depth,
                    ));
                }
                let sep_start = i;
                while i < bytes.len()
                    && matches!(bytes[i], b'>' | b'+' | b'~' | b' ' | b'\t' | b'\n' | b'\r')
                {
                    i += 1;
                }
                out.push_str(&sel[sep_start..i]);
                comp_start = i;
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    if comp_start < bytes.len() {
        out.push_str(&rewrite_host_has_compound(
            &sel[comp_start..],
            changed,
            rec_depth,
        ));
    }
    out
}

fn rewrite_host_has_compound(comp: &str, changed: &mut bool, rec_depth: usize) -> String {
    // Tokenize simple selectors in a single compound, recursively rewriting
    // `:not(...)`, `:is(...)`, `:where(...)` arguments along the way.
    let mut simples: Vec<String> = Vec::new();
    let bytes = comp.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let start = i;
        if bytes[i] == b':' {
            i += 1;
            if i < bytes.len() && bytes[i] == b':' {
                i += 1;
            }
            while i < bytes.len()
                && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'-' || bytes[i] == b'_')
            {
                i += 1;
            }
            if i < bytes.len() && bytes[i] == b'(' {
                if let Some(close) = find_matching_paren(&comp[i + 1..]) {
                    let head = &comp[start..i];
                    let inner = &comp[i + 1..i + 1 + close];
                    let hlow = head.to_ascii_lowercase();
                    if rec_depth + 1 < MAX_HOST_HAS_REWRITE_DEPTH
                        && matches!(hlow.as_str(), ":not" | ":is" | ":where")
                        && inner.to_ascii_lowercase().contains(":host")
                        && inner.to_ascii_lowercase().contains(":has(")
                    {
                        let rw = rewrite_host_has_list(inner, changed, rec_depth + 1);
                        simples.push(format!("{head}({rw})"));
                    } else {
                        simples.push(comp[start..i + 1 + close + 1].to_string());
                    }
                    i = i + 1 + close + 1;
                    continue;
                }
            }
            simples.push(comp[start..i].to_string());
            continue;
        }
        if bytes[i] == b'[' {
            let mut d = 1i32;
            let mut q: Option<u8> = None;
            i += 1;
            while i < bytes.len() && d > 0 {
                let b = bytes[i];
                if let Some(qq) = q {
                    if b == b'\\' && i + 1 < bytes.len() {
                        i += 1 + comp[i + 1..].chars().next().map_or(1, char::len_utf8);
                        continue;
                    }
                    if b == qq {
                        q = None;
                    }
                } else if b == b'"' || b == b'\'' {
                    q = Some(b);
                } else if b == b'[' {
                    d += 1;
                } else if b == b']' {
                    d -= 1;
                }
                i += 1;
            }
            simples.push(comp[start..i].to_string());
            continue;
        }
        i += 1;
        while i < bytes.len() && bytes[i] != b':' && bytes[i] != b'[' {
            i += 1;
        }
        simples.push(comp[start..i].to_string());
    }

    let has_host = simples.iter().any(|s| {
        let l = s.to_ascii_lowercase();
        l == ":host" || l.starts_with(":host(") || l.starts_with(":host-context(")
    });
    let has_has = simples
        .iter()
        .any(|s| s.to_ascii_lowercase().starts_with(":has(") && s.ends_with(')'));
    if !has_host || !has_has {
        return simples.concat();
    }

    let mut host_has_clauses = String::new();
    let mut kept: Vec<String> = Vec::with_capacity(simples.len());
    for s in simples {
        let l = s.to_ascii_lowercase();
        if l.starts_with(":has(") && s.ends_with(')') {
            let has_arg = s[5..s.len() - 1].trim();
            let mut escaped = String::with_capacity(has_arg.len() + 2);
            let _ = diting_cssparser::serialize_string(has_arg, &mut escaped);
            let spec_carrier = host_has_spec_carrier(has_arg);
            host_has_clauses.push_str(&format!(
                ":where(:__diting-host-has({escaped})){spec_carrier}"
            ));
            *changed = true;
        } else {
            kept.push(s);
        }
    }

    // Attach the extracted host-has clauses onto the first `:host` or `:host(...)`,
    // or pair with `:host-context(...)` via `:where(:host(...))` if no `:host` exists.
    if let Some(pos) = kept.iter().position(|s| {
        let l = s.to_ascii_lowercase();
        l == ":host" || (l.starts_with(":host(") && s.ends_with(')'))
    }) {
        let cur = &kept[pos];
        let inner = if cur.eq_ignore_ascii_case(":host") {
            host_has_clauses
        } else {
            format!("{}{}", &cur[6..cur.len() - 1], host_has_clauses)
        };
        kept[pos] = format!(":host({inner})");
    } else {
        kept.push(format!(":where(:host({host_has_clauses}))"));
    }
    kept.concat()
}

/// Known CSS pseudo-element tails stripped when validating/serializing a
/// CSSOM `selectorText` through `diting_selectors` (which has an uninhabited
/// `PseudoElement` type).
const CSSOM_PSEUDO_ELEMENTS: &[&str] = &[
    "::before",
    "::after",
    "::first-line",
    "::first-letter",
    "::placeholder",
    "::selection",
    "::marker",
    "::backdrop",
    "::file-selector-button",
    "::cue",
    "::cue-region",
    "::details-content",
    "::checkmark",
    "::picker-icon",
    "::target-text",
    "::spelling-error",
    "::grammar-error",
    "::view-transition",
];

/// Locate the last top-level `::` in `part` outside quotes, `(...)`, `[...]`,
/// and `\`-escapes.
pub(crate) fn find_last_top_level_double_colon(part: &str) -> Option<usize> {
    let bytes = part.as_bytes();
    let mut quote: Option<u8> = None;
    let mut paren = 0i32;
    let mut bracket = 0i32;
    let mut last_dc: Option<usize> = None;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' {
            i += 2;
            continue;
        }
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match b {
            b'"' | b'\'' => quote = Some(b),
            b'(' => paren += 1,
            b')' => paren = (paren - 1).max(0),
            b'[' => bracket += 1,
            b']' => bracket = (bracket - 1).max(0),
            b':' if paren == 0 && bracket == 0 && i + 1 < bytes.len() && bytes[i + 1] == b':' => {
                last_dc = Some(i);
                i += 2;
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    last_dc
}

/// Parse a trailing `::-webkit-<ident>` or `::-moz-<ident>` pseudo-element
/// (optionally followed by user-action pseudo-classes like `:hover` / `:active`),
/// returning `(base_slice, canonical_serialized_suffix)`.
pub(crate) fn split_prefixed_pseudo_element(part: &str) -> Option<(&str, String)> {
    let dc = find_last_top_level_double_colon(part)?;
    let after = &part[dc + 2..];
    let mut input = diting_cssparser::Parser::new(after);
    let ident = input.expect_ident().ok()?.as_ref().to_ascii_lowercase();
    if !(ident.starts_with("-webkit-") || ident.starts_with("-moz-")) {
        return None;
    }
    let mut tail = String::from("::");
    diting_cssparser::serialize_identifier(&ident, &mut tail).ok()?;
    // Allow trailing user-action pseudo-classes (e.g. `::-webkit-foo:hover:active`).
    while !input.is_exhausted() {
        input.expect_colon().ok()?;
        let pc = input.expect_ident().ok()?.as_ref().to_ascii_lowercase();
        if !matches!(
            pc.as_str(),
            "hover" | "active" | "focus" | "focus-visible" | "focus-within"
        ) {
            return None;
        }
        tail.push(':');
        tail.push_str(&pc);
    }
    Some((&part[..dc], tail))
}

fn strip_cssom_pseudo_element(part: &str) -> (&str, Option<String>) {
    let lower = part.to_ascii_lowercase();
    for &pe in CSSOM_PSEUDO_ELEMENTS {
        if lower.ends_with(pe) {
            return (&part[..part.len() - pe.len()], Some(pe.to_string()));
        }
    }
    for (single, canon) in [
        (":before", "::before"),
        (":after", "::after"),
        (":first-line", "::first-line"),
        (":first-letter", "::first-letter"),
    ] {
        if lower.ends_with(single) && !lower[..part.len() - single.len()].ends_with(':') {
            return (&part[..part.len() - single.len()], Some(canon.to_string()));
        }
    }
    if let Some((base, canon)) = split_prefixed_pseudo_element(part) {
        return (base, Some(canon));
    }
    // Functional pseudo-elements: `::highlight(ident)`, `::view-transition-*(ident)`.
    if let Some(dc) = lower.rfind("::") {
        let tail = &part[dc..];
        let tail_lower = &lower[dc..];
        if (tail_lower.starts_with("::highlight(")
            || tail_lower.starts_with("::view-transition-group(")
            || tail_lower.starts_with("::view-transition-image-pair(")
            || tail_lower.starts_with("::view-transition-old(")
            || tail_lower.starts_with("::view-transition-new("))
            && tail.ends_with(')')
        {
            return (&part[..dc], Some(tail.to_string()));
        }
    }
    (part, None)
}

/// Validate a selector list for DOM query APIs (`querySelector*`, `matches`,
/// `closest`) when `parse_selector` rejected a valid pseudo-element selector.
/// Returns `None` if any selector in the list is syntactically invalid.
/// Returns `Some(None)` if every selector is valid and targets a pseudo-element
/// (which never matches any Element). Returns `Some(Some(filtered))` with the
/// non-pseudo-element selectors joined by `, ` when both kinds are present.
pub(crate) fn filter_dom_query_pseudo_elements(sel: &str) -> Option<Option<String>> {
    let trimmed = sel.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut kept = Vec::new();
    let mut saw_pseudo = false;
    for raw_part in split_top_level_commas(trimmed) {
        let part = raw_part.trim();
        if part.is_empty() {
            return None;
        }
        let (base, pe_opt) = strip_cssom_pseudo_element(part);
        let base_trimmed = base.trim();
        if let Some(_pe) = pe_opt {
            if !base_trimmed.is_empty() {
                if base_trimmed
                    .to_ascii_lowercase()
                    .contains(":__diting-host-has")
                {
                    return None;
                }
                parse_selector(base_trimmed).ok()?;
            }
            saw_pseudo = true;
        } else {
            parse_selector(part).ok()?;
            kept.push(part);
        }
    }
    if !saw_pseudo {
        return None;
    }
    if kept.is_empty() {
        Some(None)
    } else {
        Some(Some(kept.join(", ")))
    }
}

/// Validate a CSSOM selector list with an optional stylesheet `@namespace`
/// table (CSSOM §6.4 / Selectors 4) and return its canonical serialization.
pub fn parse_and_serialize_cssom_selector_with_ns(
    sel: &str,
    ns: Option<&super::NsTable>,
) -> Option<String> {
    let trimmed = sel.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut out_parts = Vec::new();
    for raw_part in split_top_level_commas(trimmed) {
        let part = raw_part.trim();
        if part.is_empty() {
            return None;
        }
        let (base, pe_opt) = strip_cssom_pseudo_element(part);
        let base_trimmed = base.trim();
        if base_trimmed.is_empty() {
            let pe = pe_opt?;
            out_parts.push(pe);
            continue;
        }
        if base_trimmed
            .to_ascii_lowercase()
            .contains(":__diting-host-has")
        {
            return None;
        }
        let parsed = match ns {
            Some(tbl) if !tbl.is_empty() => {
                super::parse_selector_with_ns(base_trimmed, tbl).ok()?
            }
            _ => parse_selector(base_trimmed).ok()?,
        };
        let mut s = String::new();
        parsed.to_css(&mut s).ok()?;
        if let Some(pe) = pe_opt {
            if s == "*" {
                s.clear();
            } else if s.ends_with(" *") {
                s.pop();
            }
            s.push_str(&pe);
        }
        out_parts.push(s);
    }
    Some(out_parts.join(", "))
}

/// Validate a CSSOM selector list (for `CSSStyleRule.selectorText` and
/// `op_selector_valid`) and return its canonical CSSOM serialization (e.g.
/// normalizing `:is( .a , .b )` -> `:is(.a, .b)` and `:where( .x )` -> `:where(.x)`).
pub fn parse_and_serialize_cssom_selector(sel: &str) -> Option<String> {
    parse_and_serialize_cssom_selector_with_ns(sel, None)
}

/// Strict (non-forgiving) single complex-selector validation for
/// `CSS.supports("selector(...)")` and `@supports selector(...)` (CSS
/// Conditional Rules 4). Rejects forgiving recovery inside `:is()`/`:where()`,
/// invalid nested `:has(:is(:has(*)))`, invalid `:host(:is(div .foo))`,
/// comma-separated selector lists, and unknown pseudos.
pub fn supports_selector(sel: &str) -> bool {
    let trimmed = sel.trim();
    if trimmed.is_empty() || super::query::selector_exceeds_depth_limit(trimmed) {
        return false;
    }
    if trimmed.to_ascii_lowercase().contains(":__diting-host-has") {
        return false;
    }
    // `selector(<complex-selector>)` takes a single complex selector, not a list.
    if split_top_level_commas(trimmed).len() != 1 {
        return false;
    }
    let (base, pe_opt) = strip_cssom_pseudo_element(trimmed);
    let base_trimmed = base.trim();
    if base_trimmed.is_empty() {
        return pe_opt.is_some();
    }
    let mut parser = diting_cssparser::Parser::new(base_trimmed);
    match SelectorList::<DitingSelector>::parse(
        &StrictSelectorParser,
        &mut parser,
        ParseRelative::No,
    ) {
        Ok(list) => list.slice().len() == 1 && parser.expect_exhausted().is_ok(),
        Err(_) => false,
    }
}

/// HTML §4.15.3 `:disabled` / `:enabled` check extending `DomTree::is_control_disabled`
/// with WHATWG HTML PR #12205 `<option>` / `<optgroup>` ancestor `<select>` & `<optgroup>`
/// disabled propagation (including wrapped `<optgroup>` inside `<select>`).
pub(super) fn is_element_disabled(el: &DomElement<'_>) -> bool {
    if el.tree.is_control_disabled(el.node_id) {
        return true;
    }
    let tag = el
        .tree
        .with_node(el.node_id, |n| {
            n.as_element().and_then(|e| {
                (e.ns == diting_html5ever::ns!(html)).then(|| e.local.as_str().to_ascii_lowercase())
            })
        })
        .flatten();
    let Some(tag) = tag else {
        return false;
    };
    if tag != "option" && tag != "optgroup" {
        return false;
    }
    let mut cur = el.tree.with_node(el.node_id, |n| n.parent).flatten();
    let mut seen_optgroup = false;
    while let Some(aid) = cur {
        let (a_tag, has_disabled, next) = el
            .tree
            .with_node(aid, |n| {
                let t = n.as_element().and_then(|e| {
                    (e.ns == diting_html5ever::ns!(html))
                        .then(|| e.local.as_str().to_ascii_lowercase())
                });
                (t, n.get_attribute("disabled").is_some(), n.parent)
            })
            .unwrap_or((None, false, None));
        match a_tag.as_deref() {
            Some("option" | "hr" | "datalist") if tag == "option" => {
                return false;
            }
            Some("optgroup") if tag == "option" => {
                if seen_optgroup {
                    return false;
                }
                seen_optgroup = true;
                if has_disabled {
                    return true;
                }
            }
            Some("select") => {
                return el.tree.is_control_disabled(aid);
            }
            _ => {}
        }
        cur = next;
    }
    false
}

/// HTML rules for parsing non-negative integers for `headingoffset` (clamped 0..=8).
fn parse_heading_offset_attr(raw: &str) -> i32 {
    let s = raw.trim_start_matches(['\t', '\n', '\x0c', '\r', ' ']);
    let s = s.strip_prefix('+').unwrap_or(s);
    let digits_len = s.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits_len == 0 {
        return 0;
    }
    s[..digits_len].parse::<i32>().unwrap_or(8).clamp(0, 8)
}

/// CSS Selectors 5 `:heading` and `:heading(<integer>#)` with HTML `headingoffset`
/// and `headingreset` shadow-including ancestor resolution.
pub(super) fn matches_heading(el: &DomElement<'_>, levels: Option<&[i32]>) -> bool {
    let base_level = el
        .tree
        .with_node(el.node_id, |n| {
            let e = n.as_element()?;
            if e.ns != diting_html5ever::ns!(html) {
                return None;
            }
            let local = e
                .local
                .as_str()
                .rsplit_once(':')
                .map_or(e.local.as_str(), |(_, l)| l);
            match local {
                "h1" => Some(1i32),
                "h2" => Some(2i32),
                "h3" => Some(3i32),
                "h4" => Some(4i32),
                "h5" => Some(5i32),
                "h6" => Some(6i32),
                _ => None,
            }
        })
        .flatten();
    let Some(base_level) = base_level else {
        return false;
    };
    let Some(target_levels) = levels else {
        return true;
    };
    let mut offset = 0i32;
    let mut cur = Some(el.node_id);
    while let Some(id) = cur {
        let (ho, hr, parent) = el
            .tree
            .with_node(id, |n| {
                let ho = n
                    .get_attribute("headingoffset")
                    .map(parse_heading_offset_attr)
                    .unwrap_or(0);
                let hr = n.get_attribute("headingreset").is_some();
                (ho, hr, n.parent)
            })
            .unwrap_or((0, false, None));
        offset = offset.saturating_add(ho);
        if hr {
            break;
        }
        cur = match parent {
            Some(p) if el.tree.is_shadow_root(p) => el.tree.shadow_host(p),
            other => other,
        };
    }
    let effective = (base_level.saturating_add(offset)).min(9);
    target_levels.contains(&effective)
}

fn eval_input_range_state(el: &DomElement<'_>) -> Option<bool> {
    if is_element_disabled(el) {
        return None;
    }
    let info = el.tree.with_node(el.node_id, |n| {
        let e = n.as_element()?;
        if e.ns != diting_html5ever::ns!(html) || !e.local.as_str().eq_ignore_ascii_case("input") {
            return None;
        }
        if n.get_attribute("readonly").is_some() {
            return None;
        }
        let ty = n
            .get_attribute("type")
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_else(|| "text".into());
        let min_s = n.get_attribute("min").map(str::to_string);
        let max_s = n.get_attribute("max").map(str::to_string);
        let val_s = n
            .live_value()
            .or_else(|| n.get_attribute("value"))
            .unwrap_or("")
            .to_string();
        Some((ty, min_s, max_s, val_s))
    })?;
    let (ty, min_s, max_s, val_s) = info?;
    // Barred from constraint validation if inside a <datalist>.
    let mut cur = el.tree.with_node(el.node_id, |n| n.parent).flatten();
    while let Some(aid) = cur {
        let (is_dl, next) = el
            .tree
            .with_node(aid, |n| {
                (
                    n.as_element()
                        .is_some_and(|e| e.local.as_str().eq_ignore_ascii_case("datalist")),
                    n.parent,
                )
            })
            .unwrap_or((false, None));
        if is_dl {
            return None;
        }
        cur = next;
    }
    match ty.as_str() {
        "number" | "range" => {
            let min = min_s
                .as_deref()
                .and_then(|s| s.trim().parse::<f64>().ok())
                .filter(|v| v.is_finite())
                .or_else(|| (ty == "range").then_some(0.0));
            let max = max_s
                .as_deref()
                .and_then(|s| s.trim().parse::<f64>().ok())
                .filter(|v| v.is_finite())
                .or_else(|| (ty == "range").then_some(100.0));
            if min.is_none() && max.is_none() {
                return None;
            }
            let val = if val_s.trim().is_empty() {
                if ty == "range" {
                    let lo = min.unwrap_or(0.0);
                    let hi = max.unwrap_or(100.0);
                    if hi < lo {
                        lo
                    } else {
                        lo + (hi - lo) / 2.0
                    }
                } else {
                    return None;
                }
            } else {
                val_s.trim().parse::<f64>().ok().filter(|v| v.is_finite())?
            };
            let under = min.is_some_and(|m| val < m);
            let over = max.is_some_and(|m| val > m);
            Some(!(under || over))
        }
        "date" | "month" | "week" | "time" | "datetime-local" => {
            let min = min_s.as_deref().map(str::trim).filter(|s| !s.is_empty());
            let max = max_s.as_deref().map(str::trim).filter(|s| !s.is_empty());
            if min.is_none() && max.is_none() {
                return None;
            }
            let val = val_s.trim();
            if val.is_empty() {
                return None;
            }
            let under = min.is_some_and(|m| val < m);
            let over = max.is_some_and(|m| val > m);
            Some(!(under || over))
        }
        _ => None,
    }
}

pub(super) fn is_in_range(el: &DomElement<'_>) -> bool {
    eval_input_range_state(el) == Some(true)
}

pub(super) fn is_out_of_range(el: &DomElement<'_>) -> bool {
    eval_input_range_state(el) == Some(false)
}

#[cfg(test)]
mod host_has_security_tests {
    use super::rewrite_host_has_selector;

    #[test]
    fn rewrite_host_has_preserves_namespace_header_and_caps_nesting_depth() {
        let encoded = crate::selector::encode_ns_selector(
            ":host:has(.a)",
            Some("http://www.w3.org/1999/xhtml"),
            &[],
        );
        let rewritten = rewrite_host_has_selector(&encoded).expect("should rewrite");
        let (ns, body) = crate::selector::decode_ns_selector(&rewritten);
        assert!(
            ns.is_some(),
            "namespace header must stay intact: {rewritten}"
        );
        assert!(body.contains(":__diting-host-has("), "body={body}");

        // 500-deep nested `:is(...)` must not overflow the stack.
        let mut deep = String::new();
        for _ in 0..500 {
            deep.push_str(":is(");
        }
        deep.push_str(":host:has(.x)");
        for _ in 0..500 {
            deep.push(')');
        }
        let _ = rewrite_host_has_selector(&deep);
    }
}
