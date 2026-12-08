//! Semantic HTML/WAI-ARIA disclosure and navigation-submenu classification
//! helpers shared by `MarkdownDom` (`markdown_visibility.rs`).

use std::collections::HashMap;

use diting_dom::NodeId;
use diting_html2md::{Dom, NodeKind};
use diting_js::MarkdownStyle;

pub(super) fn content_context<D: Dom<NodeId = NodeId>>(
    dom: &D,
    parent_map: &HashMap<NodeId, NodeId>,
    mut node: NodeId,
) -> bool {
    loop {
        if matches!(
            dom.node_kind(node),
            NodeKind::Element("nav" | "header" | "footer" | "dialog")
        ) || dom.attribute(node, "popover").is_some()
            || dom.attribute(node, "role").is_some_and(|role| {
                [
                    "navigation",
                    "banner",
                    "contentinfo",
                    "menu",
                    "dialog",
                    "alertdialog",
                ]
                .iter()
                .any(|excluded| has_role(role, excluded))
            })
        {
            return false;
        }
        let Some(&parent) = parent_map.get(&node) else {
            return true;
        };
        node = parent;
    }
}

pub(super) fn target_is_disclosure<D: Dom<NodeId = NodeId>>(
    dom: &D,
    parent_map: &HashMap<NodeId, NodeId>,
    targets: &HashMap<&str, NodeId>,
    id: &str,
) -> bool {
    targets.get(id).is_some_and(|&target| {
        content_context(dom, parent_map, target)
            && eligible_css_disclosure(dom, parent_map, target)
            && (matches!(
                dom.node_kind(target),
                NodeKind::Element("section" | "article" | "details")
            ) || dom.attribute(target, "role").is_some_and(|role| {
                ["tabpanel", "region"]
                    .iter()
                    .any(|value| has_role(role, value))
            }))
    })
}

pub(super) fn details_is_popup_menu<D: Dom<NodeId = NodeId>>(dom: &D, details: NodeId) -> bool {
    if dom
        .attribute(details, "aria-haspopup")
        .is_some_and(has_popup)
    {
        return true;
    }
    dom.children(details).any(|child| {
        dom.node_kind(child) == NodeKind::Element("summary")
            && (dom.attribute(child, "aria-haspopup").is_some_and(has_popup)
                || dom.attribute(child, "role").is_some_and(|r| {
                    has_role(r, "button") && dom.attribute(child, "aria-expanded").is_none()
                }))
    })
}

fn has_inline_display_none(style: &str) -> bool {
    let mut display = None;
    for decl in style.split(';') {
        let Some((prop, val)) = decl.split_once(':') else {
            continue;
        };
        if !prop.trim().eq_ignore_ascii_case("display") {
            continue;
        }
        let lower = val.trim().to_ascii_lowercase();
        let important = lower.trim_end().ends_with("!important");
        let clean = lower.trim_end_matches("!important").trim();
        if !display.is_some_and(|(_, prev_imp)| prev_imp && !important) {
            display = Some((clean == "none", important));
        }
    }
    display.is_some_and(|(is_none, _)| is_none)
}

/// True when `node` has no explicit author suppression (`[hidden]`,
/// `[aria-hidden="true"]`, `[popover]`, `dialog`, table cell, or inline
/// `style="display:none"`).
pub(super) fn eligible_css_disclosure<D: Dom<NodeId = NodeId>>(
    dom: &D,
    parent_map: &HashMap<NodeId, NodeId>,
    node: NodeId,
) -> bool {
    if matches!(
        dom.node_kind(node),
        NodeKind::Element("script" | "style" | "template" | "noscript" | "svg")
    ) {
        return false;
    }
    let mut cur = node;
    loop {
        if dom
            .attribute(cur, "style")
            .is_some_and(has_inline_display_none)
            || dom
                .attribute(cur, "hidden")
                .is_some_and(|v| !v.eq_ignore_ascii_case("until-found"))
            || dom
                .attribute(cur, "aria-hidden")
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("true"))
            || dom.attribute(cur, "popover").is_some()
            || dom
                .attribute(cur, "aria-modal")
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("true"))
            || matches!(
                dom.node_kind(cur),
                NodeKind::Element("dialog" | "table" | "td" | "th" | "template" | "noscript")
            )
            || dom.attribute(cur, "role").is_some_and(|r| {
                has_role(r, "dialog") || has_role(r, "alertdialog") || has_role(r, "menu")
            })
        {
            return false;
        }
        let Some(&p) = parent_map.get(&cur) else {
            return true;
        };
        cur = p;
    }
}

/// Like [`eligible_css_disclosure`], but permits WAI-ARIA `role="menu"` on
/// navigation submenus while still rejecting explicit author suppression
/// (`[hidden]`, `[aria-hidden="true"]`, `[popover]`, `<dialog>`,
/// `aria-modal="true"`, inline `style="display:none"`, tables, templates).
pub(super) fn eligible_nav_css_disclosure<D: Dom<NodeId = NodeId>>(
    dom: &D,
    parent_map: &HashMap<NodeId, NodeId>,
    node: NodeId,
) -> bool {
    if matches!(
        dom.node_kind(node),
        NodeKind::Element("script" | "style" | "template" | "noscript" | "svg")
    ) {
        return false;
    }
    let mut cur = node;
    loop {
        if dom
            .attribute(cur, "style")
            .is_some_and(has_inline_display_none)
            || dom
                .attribute(cur, "hidden")
                .is_some_and(|v| !v.eq_ignore_ascii_case("until-found"))
            || dom
                .attribute(cur, "aria-hidden")
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("true"))
            || dom.attribute(cur, "popover").is_some()
            || dom
                .attribute(cur, "aria-modal")
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("true"))
            || matches!(
                dom.node_kind(cur),
                NodeKind::Element("dialog" | "table" | "td" | "th" | "template" | "noscript")
            )
            || dom
                .attribute(cur, "role")
                .is_some_and(|r| has_role(r, "dialog") || has_role(r, "alertdialog"))
        {
            return false;
        }
        let Some(&p) = parent_map.get(&cur) else {
            return true;
        };
        cur = p;
    }
}

fn in_nav_or_header_landmark<D: Dom<NodeId = NodeId>>(
    dom: &D,
    parent_map: &HashMap<NodeId, NodeId>,
    mut node: NodeId,
) -> bool {
    loop {
        if matches!(dom.node_kind(node), NodeKind::Element("nav" | "header"))
            || dom.attribute(node, "role").is_some_and(|r| {
                has_role(r, "navigation") || has_role(r, "banner") || has_role(r, "menubar")
            })
        {
            return true;
        }
        let Some(&p) = parent_map.get(&node) else {
            return false;
        };
        node = p;
    }
}

/// Bounded scan confirming a collapsed container holds at least `min_links`
/// real navigation `<a href>` elements with non-empty text (excluding bare `#`
/// stubs) and does not embed a password/login form. When `reject_form` is true,
/// any embedded `<form>` also disqualifies the container and the scan runs to
/// completion so a trailing `<form>` cannot slip past early link matches.
fn has_semantic_nav_links<D: Dom<NodeId = NodeId>>(
    dom: &D,
    root: NodeId,
    min_links: usize,
) -> bool {
    has_semantic_nav_links_ex(dom, root, min_links, false)
}

fn has_semantic_nav_links_ex<D: Dom<NodeId = NodeId>>(
    dom: &D,
    root: NodeId,
    min_links: usize,
    reject_form: bool,
) -> bool {
    const MAX_STEPS: usize = 384;
    if reject_form && dom.node_kind(root) == NodeKind::Element("form") {
        return false;
    }
    let mut stack: Vec<NodeId> = dom.children(root).collect();
    stack.reverse();
    let mut steps = 0usize;
    let mut links = 0usize;
    while let Some(cur) = stack.pop() {
        steps += 1;
        if steps > MAX_STEPS {
            break;
        }
        if let NodeKind::Element(tag) = dom.node_kind(cur) {
            if matches!(tag, "script" | "style" | "template" | "noscript" | "svg") {
                continue;
            }
            if dom
                .attribute(cur, "hidden")
                .is_some_and(|v| !v.trim().eq_ignore_ascii_case("until-found"))
                || dom
                    .attribute(cur, "aria-hidden")
                    .is_some_and(|v| v.trim().eq_ignore_ascii_case("true"))
            {
                continue;
            }
            if reject_form && tag == "form" {
                return false;
            }
            if tag == "input"
                && dom
                    .attribute(cur, "type")
                    .is_some_and(|t| t.trim().eq_ignore_ascii_case("password"))
            {
                return false;
            }
            if tag == "a"
                && dom.attribute(cur, "href").is_some_and(|h| {
                    let h = h.trim();
                    !h.is_empty() && h != "#" && !h.to_ascii_lowercase().starts_with("javascript:")
                })
                && element_has_non_empty_text(dom, cur)
            {
                links += 1;
                if !reject_form && links >= min_links {
                    return true;
                }
                continue;
            }
            let kids: Vec<NodeId> = dom.children(cur).collect();
            for kid in kids.into_iter().rev() {
                stack.push(kid);
            }
        }
    }
    links >= min_links
}

fn element_has_non_empty_text<D: Dom<NodeId = NodeId>>(dom: &D, root: NodeId) -> bool {
    let mut stack: Vec<NodeId> = dom.children(root).collect();
    let mut steps = 0usize;
    while let Some(cur) = stack.pop() {
        steps += 1;
        if steps > 32 {
            break;
        }
        match dom.node_kind(cur) {
            NodeKind::Text(t) if !t.trim().is_empty() => return true,
            NodeKind::Element(tag)
                if !matches!(tag, "script" | "style" | "template" | "noscript" | "svg") =>
            {
                for kid in dom.children(cur) {
                    stack.push(kid);
                }
            }
            _ => {}
        }
    }
    false
}

/// Pure HTML CSS-checkbox-hack disclosure: container `node` has a sibling
/// `<input type="checkbox">` (paired with a `<label for="{id}">` or
/// `role="button"`) and contains semantic navigation links.
pub(super) fn is_checkbox_toggled_nav_disclosure<D: Dom<NodeId = NodeId>>(
    dom: &D,
    parent_map: &HashMap<NodeId, NodeId>,
    node: NodeId,
) -> bool {
    if !matches!(
        dom.node_kind(node),
        NodeKind::Element("div" | "nav" | "ul" | "ol" | "menu" | "aside")
    ) {
        return false;
    }
    let Some(&parent) = parent_map.get(&node) else {
        return false;
    };
    let siblings: Vec<NodeId> = dom.children(parent).collect();
    let mut checkbox_ids: Vec<&str> = Vec::new();
    let mut has_button_checkbox = false;
    for &sib in &siblings {
        if sib == node || dom.node_kind(sib) != NodeKind::Element("input") {
            continue;
        }
        if !dom
            .attribute(sib, "type")
            .is_some_and(|t| t.trim().eq_ignore_ascii_case("checkbox"))
        {
            continue;
        }
        if dom.attribute(sib, "hidden").is_some()
            || dom
                .attribute(sib, "aria-hidden")
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("true"))
        {
            continue;
        }
        if dom
            .attribute(sib, "role")
            .is_some_and(|r| has_role(r, "button"))
        {
            has_button_checkbox = true;
        }
        if let Some(id) = dom.attribute(sib, "id").filter(|id| !id.is_empty()) {
            checkbox_ids.push(id);
        }
    }
    let has_paired_label = !checkbox_ids.is_empty()
        && siblings.iter().any(|&sib| {
            dom.node_kind(sib) == NodeKind::Element("label")
                && dom
                    .attribute(sib, "for")
                    .is_some_and(|f| checkbox_ids.contains(&f))
        });
    (has_paired_label || has_button_checkbox) && has_semantic_nav_links(dom, node, 2)
}

/// Navigation-landmark nested submenu list: `<ul>`/`<ol>`/`<menu>` nested
/// inside an `<li>` (directly or via a single `<div>` wrapper) within a
/// `<nav>`, `<header>`, or `role="navigation"|"banner"|"menubar"` landmark.
pub(super) fn is_nav_landmark_submenu_list<D: Dom<NodeId = NodeId>>(
    dom: &D,
    parent_map: &HashMap<NodeId, NodeId>,
    node: NodeId,
) -> bool {
    if !matches!(dom.node_kind(node), NodeKind::Element("ul" | "ol" | "menu")) {
        return false;
    }
    let Some(&parent) = parent_map.get(&node) else {
        return false;
    };
    let inside_li = match dom.node_kind(parent) {
        NodeKind::Element("li") => true,
        NodeKind::Element("div") => parent_map
            .get(&parent)
            .is_some_and(|&gp| dom.node_kind(gp) == NodeKind::Element("li")),
        _ => false,
    };
    inside_li
        && in_nav_or_header_landmark(dom, parent_map, parent)
        && has_semantic_nav_links(dom, node, 1)
}

fn has_hidden_ancestor(
    parent_map: &HashMap<NodeId, NodeId>,
    styles: &HashMap<NodeId, MarkdownStyle>,
    mut node: NodeId,
) -> bool {
    while let Some(&parent) = parent_map.get(&node) {
        if styles.get(&parent).is_some_and(|s| {
            s.display_none || s.hides_contents || s.visibility_hidden || s.visibility_collapse
        }) {
            return true;
        }
        node = parent;
    }
    false
}

/// Pure-CSS `:hover` / `:focus-within` navigation disclosure: `node` itself is
/// CSS-hidden, has an active stylesheet rule revealing it on an ancestor or
/// preceding-sibling `:hover` / `:focus-within`, sits under visible ancestors
/// (so a pointer/focus trigger can actually reach it on the rendered desktop
/// page without piercing hidden mobile drawers or modals), and contains at
/// least two real navigation links with no embedded `<form>` or password input.
pub(super) fn is_hover_revealed_nav_disclosure<D: Dom<NodeId = NodeId>>(
    dom: &D,
    parent_map: &HashMap<NodeId, NodeId>,
    styles: &HashMap<NodeId, MarkdownStyle>,
    node: NodeId,
) -> bool {
    if !matches!(
        dom.node_kind(node),
        NodeKind::Element("div" | "nav" | "ul" | "ol" | "menu" | "aside" | "section" | "dl")
    ) {
        return false;
    }
    let Some(st) = styles.get(&node) else {
        return false;
    };
    if !st.hover_revealed || !(st.display_none || st.visibility_hidden || st.visibility_collapse) {
        return false;
    }
    if has_hidden_ancestor(parent_map, styles, node) {
        return false;
    }
    has_semantic_nav_links_ex(dom, node, 2, true)
}

/// WAI-ARIA 1.2 `aria-expanded` + `aria-labelledby` sibling navigation
/// dropdown: a CSS-hidden container inside a `<nav>` / `<header>` /
/// `navigation` / `banner` / `menubar` landmark whose ancestors are visible,
/// labeled by a visible sibling toggle carrying `aria-expanded` (excluding
/// dialogs), containing no nested `<form>` or password input and at least two
/// concise menu option items.
pub(super) fn is_aria_labelledby_nav_dropdown<D: Dom<NodeId = NodeId>>(
    dom: &D,
    parent_map: &HashMap<NodeId, NodeId>,
    styles: &HashMap<NodeId, MarkdownStyle>,
    node: NodeId,
) -> bool {
    if !matches!(
        dom.node_kind(node),
        NodeKind::Element("div" | "ul" | "ol" | "menu")
    ) {
        return false;
    }
    let Some(st) = styles.get(&node) else {
        return false;
    };
    if !(st.display_none || st.visibility_hidden || st.visibility_collapse) {
        return false;
    }
    if !in_nav_or_header_landmark(dom, parent_map, node)
        || has_hidden_ancestor(parent_map, styles, node)
    {
        return false;
    }
    let Some(labelled_by) = dom
        .attribute(node, "aria-labelledby")
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return false;
    };
    let Some(&parent) = parent_map.get(&node) else {
        return false;
    };
    let label_ids: Vec<&str> = labelled_by.split_ascii_whitespace().collect();
    let has_visible_expanded_sibling = dom.children(parent).any(|sib| {
        if sib == node || !matches!(dom.node_kind(sib), NodeKind::Element(_)) {
            return false;
        }
        let matches_id = dom
            .attribute(sib, "id")
            .is_some_and(|id| label_ids.contains(&id));
        if !matches_id || dom.attribute(sib, "aria-expanded").is_none() {
            return false;
        }
        if dom
            .attribute(sib, "aria-haspopup")
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("dialog"))
            || dom.attribute(sib, "hidden").is_some()
            || dom
                .attribute(sib, "aria-hidden")
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("true"))
        {
            return false;
        }
        !styles.get(&sib).is_some_and(|s| {
            s.display_none || s.hides_contents || s.visibility_hidden || s.visibility_collapse
        })
    });
    if !has_visible_expanded_sibling {
        return false;
    }
    // Reject embedded forms/passwords and confirm at least 2 concise option items.
    const MAX_STEPS: usize = 128;
    let mut stack: Vec<NodeId> = dom.children(node).collect();
    let mut steps = 0usize;
    while let Some(cur) = stack.pop() {
        steps += 1;
        if steps > MAX_STEPS {
            return false;
        }
        if let NodeKind::Element(tag) = dom.node_kind(cur) {
            if matches!(tag, "script" | "style" | "template" | "noscript" | "svg") {
                continue;
            }
            if tag == "form" {
                return false;
            }
            if tag == "input"
                && dom
                    .attribute(cur, "type")
                    .is_some_and(|t| t.trim().eq_ignore_ascii_case("password"))
            {
                return false;
            }
            for kid in dom.children(cur) {
                stack.push(kid);
            }
        }
    }
    let mut concise_items = 0usize;
    for child in dom.children(node) {
        if !matches!(dom.node_kind(child), NodeKind::Element(_)) {
            continue;
        }
        if dom.attribute(child, "hidden").is_some()
            || dom
                .attribute(child, "aria-hidden")
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("true"))
        {
            continue;
        }
        let mut text_len = 0usize;
        let mut inner: Vec<NodeId> = dom.children(child).collect();
        let mut inner_steps = 0usize;
        while let Some(n) = inner.pop() {
            inner_steps += 1;
            if inner_steps > 24 {
                break;
            }
            match dom.node_kind(n) {
                NodeKind::Text(t) => {
                    for w in t.split_whitespace() {
                        text_len += w.len() + 1;
                    }
                }
                NodeKind::Element(tag)
                    if !matches!(tag, "script" | "style" | "template" | "noscript" | "svg") =>
                {
                    for k in dom.children(n) {
                        inner.push(k);
                    }
                }
                _ => {}
            }
        }
        if (1..=64).contains(&text_len) {
            concise_items += 1;
        }
    }
    concise_items >= 2
}

pub(super) fn has_popup(value: &str) -> bool {
    ["true", "menu", "listbox", "tree", "grid", "dialog"]
        .iter()
        .any(|popup| value.eq_ignore_ascii_case(popup))
}

pub(super) fn has_role(value: &str, expected: &str) -> bool {
    value
        .split_ascii_whitespace()
        .any(|token| token.eq_ignore_ascii_case(expected))
}
