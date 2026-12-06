use crate::{Dom, NodeKind};

pub(crate) fn input_text<D: Dom + ?Sized>(dom: &D, node: D::NodeId) -> Option<&str> {
    let kind = dom.attribute(node, "type").unwrap_or("text");
    if kind.eq_ignore_ascii_case("checkbox") || kind.eq_ignore_ascii_case("radio") {
        return Some(if dom.attribute(node, "checked").is_some() {
            "☑"
        } else {
            "☐"
        });
    }
    if ["hidden", "file", "password"]
        .iter()
        .any(|excluded| kind.eq_ignore_ascii_case(excluded))
    {
        return None;
    }
    if kind.eq_ignore_ascii_case("image") {
        return ["alt", "aria-label", "title"].into_iter().find_map(|name| {
            dom.attribute(node, name)
                .filter(|value| !value.trim().is_empty())
        });
    }
    if let Some(value) = dom
        .control_value(node)
        .or_else(|| dom.attribute(node, "value"))
        .filter(|value| !value.is_empty())
    {
        return Some(value);
    }
    if !["submit", "button", "reset"]
        .iter()
        .any(|button| kind.eq_ignore_ascii_case(button))
    {
        return None;
    }
    ["aria-label", "title"]
        .into_iter()
        .find_map(|name| dom.attribute(node, name).filter(|value| !value.is_empty()))
}

/// HTML5 §4.10.7: a `<select>` without `multiple` whose display `size` is 1
/// (default when `size` is absent, invalid, or `<= 1`) renders as a closed
/// drop-down box displaying one selected `<option>` label rather than a list box.
pub(crate) fn is_dropdown_select<D: Dom + ?Sized>(dom: &D, node: D::NodeId) -> bool {
    if dom.attribute(node, "multiple").is_some() {
        return false;
    }
    let display_size = dom
        .attribute(node, "size")
        .and_then(parse_positive_size)
        .unwrap_or(1);
    display_size <= 1
}

/// HTML5 §4.10.7 / §4.10.10 selected option label for a closed `<select>`.
pub(crate) fn select_text<D: Dom + ?Sized>(
    dom: &D,
    node: D::NodeId,
    remaining_depth: usize,
) -> Option<String> {
    if let Some(live) = dom.control_value(node) {
        let collapsed = collapse_ascii_ws(live);
        return (!collapsed.is_empty()).then_some(collapsed);
    }
    let mut last_selected = None;
    let mut first_enabled = None;
    let mut stack = vec![(dom.children(node), 1usize, false)];
    while let Some((mut children, depth, group_disabled)) = stack.pop() {
        if depth >= remaining_depth {
            continue;
        }
        let Some(child) = children.next() else {
            continue;
        };
        stack.push((children, depth, group_disabled));
        if crate::visibility::nonrendered_serialized_state(dom, child) {
            continue;
        }
        match dom.node_kind(child) {
            NodeKind::Element("option") => {
                if dom.attribute(child, "selected").is_some() {
                    last_selected = Some(child);
                }
                if first_enabled.is_none()
                    && !group_disabled
                    && dom.attribute(child, "disabled").is_none()
                {
                    first_enabled = Some(child);
                }
            }
            NodeKind::Element("optgroup") => {
                let disabled = group_disabled || dom.attribute(child, "disabled").is_some();
                stack.push((dom.children(child), depth + 1, disabled));
            }
            NodeKind::Element("script" | "style" | "template" | "noscript" | "select")
            | NodeKind::Other
            | NodeKind::Text(_) => {}
            NodeKind::Document | NodeKind::Element(_) => {
                stack.push((dom.children(child), depth + 1, group_disabled));
            }
        }
    }
    let chosen = last_selected.or(first_enabled)?;
    option_label(dom, chosen, remaining_depth.saturating_sub(1))
}

fn option_label<D: Dom + ?Sized>(
    dom: &D,
    option: D::NodeId,
    remaining_depth: usize,
) -> Option<String> {
    if let Some(label) = dom
        .attribute(option, "label")
        .filter(|value| !value.is_empty())
    {
        let collapsed = collapse_ascii_ws(label);
        if !collapsed.is_empty() {
            return Some(collapsed);
        }
    }
    let mut raw = String::new();
    let mut stack = vec![(dom.children(option), 1usize)];
    while let Some((mut children, depth)) = stack.pop() {
        if depth >= remaining_depth {
            continue;
        }
        let Some(child) = children.next() else {
            continue;
        };
        stack.push((children, depth));
        if crate::visibility::nonrendered_serialized_state(dom, child) {
            continue;
        }
        match dom.node_kind(child) {
            NodeKind::Text(text) => raw.push_str(text),
            NodeKind::Element("script" | "style" | "template" | "noscript") | NodeKind::Other => {}
            NodeKind::Document | NodeKind::Element(_) => {
                stack.push((dom.children(child), depth + 1));
            }
        }
    }
    let collapsed = collapse_ascii_ws(&raw);
    (!collapsed.is_empty()).then_some(collapsed)
}

pub(crate) fn collapse_ascii_ws(input: &str) -> String {
    let mut out = String::new();
    for word in input
        .split(crate::writer::is_space)
        .filter(|w| !w.is_empty())
    {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    out
}

fn parse_positive_size(raw: &str) -> Option<u32> {
    let trimmed = raw.trim_start_matches(|c: char| c.is_ascii_whitespace());
    let trimmed = trimmed.strip_prefix('+').unwrap_or(trimmed);
    let mut digits = trimmed.bytes().take_while(u8::is_ascii_digit).peekable();
    digits.peek()?;
    let n = digits.fold(0u32, |acc, d| {
        acc.saturating_mul(10).saturating_add(u32::from(d - b'0'))
    });
    (n > 0).then_some(n)
}
