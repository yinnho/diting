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
            let Some(ph) = n.get_attribute("placeholder") else {
                return Kind::None;
            };
            if ph.is_empty() {
                return Kind::None;
            }
            let local = e.local.to_ascii_lowercase();
            if local.as_str() == "textarea" {
                return Kind::Textarea {
                    live_empty: n.live_value().map(str::is_empty),
                };
            }
            if local.as_str() == "input" {
                if ph.chars().all(|c| c == '\r' || c == '\n') {
                    return Kind::None;
                }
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

/// Split a selector list on top-level commas, respecting quotes and parens/brackets.
fn split_top_level_commas(s: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    let mut start = 0usize;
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
            '(' | '[' => depth += 1,
            ')' | ']' => depth = (depth - 1).max(0),
            ',' if depth == 0 => {
                parts.push(&s[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(&s[start..]);
    parts
}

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

/// Rewrite `:host:has(S)` / `:host(A):has(S)` into a featureless-safe form
/// preserving exact Selectors 4 specificity (`spec(:host) + spec(A) + spec(S)`).
pub(super) fn rewrite_host_has_selector(sel: &str) -> Option<String> {
    let lower = sel.to_ascii_lowercase();
    if !lower.contains(":host") || !lower.contains(":has(") {
        return None;
    }
    let mut changed = false;
    let mut rewritten_parts = Vec::new();
    for raw_part in split_top_level_commas(sel) {
        let part = raw_part.trim();
        let plower = part.to_ascii_lowercase();
        if let Some(host_pos) = plower.find(":host") {
            let after_host = host_pos + 5;
            let (host_arg, after_host_compound) = if part[after_host..].starts_with('(') {
                if let Some(close) = find_matching_paren(&part[after_host + 1..]) {
                    (
                        Some(&part[after_host + 1..after_host + 1 + close]),
                        after_host + 1 + close + 1,
                    )
                } else {
                    rewritten_parts.push(part.to_string());
                    continue;
                }
            } else {
                (None, after_host)
            };
            let rest = &part[after_host_compound..];
            let rest_lower = rest.to_ascii_lowercase();
            if rest_lower.starts_with(":has(") {
                if let Some(close) = find_matching_paren(&rest[5..]) {
                    let has_arg = rest[5..5 + close].trim();
                    let trailing = &rest[5 + close + 1..];
                    let mut escaped = String::with_capacity(has_arg.len() + 2);
                    let _ = diting_cssparser::serialize_string(has_arg, &mut escaped);
                    let spec_items: Vec<&str> = split_top_level_commas(has_arg)
                        .into_iter()
                        .map(|s| s.trim().trim_start_matches(['>', '+', '~']).trim())
                        .filter(|s| !s.is_empty())
                        .collect();
                    let spec_carrier = if spec_items.is_empty() {
                        String::new()
                    } else {
                        format!(":is(*, {})", spec_items.join(", "))
                    };
                    let inner = format!(
                        "{}:where(:__diting-host-has({escaped})){spec_carrier}",
                        host_arg.unwrap_or("")
                    );
                    let mut rebuilt = String::new();
                    rebuilt.push_str(&part[..host_pos]);
                    rebuilt.push_str(":host(");
                    rebuilt.push_str(&inner);
                    rebuilt.push(')');
                    rebuilt.push_str(trailing);
                    rewritten_parts.push(rebuilt);
                    changed = true;
                    continue;
                }
            }
        }
        rewritten_parts.push(part.to_string());
    }
    changed.then(|| rewritten_parts.join(", "))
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
    "::target-text",
    "::spelling-error",
    "::grammar-error",
    "::view-transition",
];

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

/// Validate a CSSOM selector list (for `CSSStyleRule.selectorText` and
/// `op_selector_valid`) and return its canonical CSSOM serialization (e.g.
/// normalizing `:is( .a , .b )` -> `:is(.a, .b)` and `:where( .x )` -> `:where(.x)`).
pub fn parse_and_serialize_cssom_selector(sel: &str) -> Option<String> {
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
        // Reject explicit `:__diting-host-has` from author CSS.
        if base_trimmed
            .to_ascii_lowercase()
            .contains(":__diting-host-has")
        {
            return None;
        }
        let parsed = parse_selector(base_trimmed).ok()?;
        let mut s = String::new();
        parsed.to_css(&mut s).ok()?;
        if let Some(pe) = pe_opt {
            s.push_str(&pe);
        }
        out_parts.push(s);
    }
    Some(out_parts.join(", "))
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
