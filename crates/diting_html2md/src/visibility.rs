use crate::{Dom, NodeKind};

/// True when `node` is a WAI-ARIA modal dialog explicitly marked hidden from
/// the accessibility tree (`role="dialog"|"alertdialog"` or `aria-modal="true"`
/// with `aria-hidden="true"`), a closed HTML5 `<dialog>`, or an `inert` subtree.
pub(crate) fn is_hidden_aria_dialog<D: Dom + ?Sized>(dom: &D, node: D::NodeId) -> bool {
    let NodeKind::Element(tag) = dom.node_kind(node) else {
        return false;
    };
    if dom.attribute(node, "inert").is_some() {
        return true;
    }
    if tag.eq_ignore_ascii_case("dialog") && dom.attribute(node, "open").is_none() {
        return true;
    }
    let aria_hidden = dom
        .attribute(node, "aria-hidden")
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("true"));
    if !aria_hidden {
        return false;
    }
    if dom
        .attribute(node, "aria-modal")
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("true"))
    {
        return true;
    }
    dom.attribute(node, "role").is_some_and(|role| {
        role.split_ascii_whitespace().any(|tok| {
            tok.eq_ignore_ascii_case("dialog") || tok.eq_ignore_ascii_case("alertdialog")
        })
    })
}

/// A hidden leaf (or a non-code leaf carrying a raw minified JSON object/array)
/// containing a serialized page-state object is not reader text.
/// Keep other hidden subtrees: inactive tabs and collapsed details can contain
/// the page's primary data and belong in a structural content dump.
pub(crate) fn nonrendered_serialized_state<D: Dom + ?Sized>(dom: &D, node: D::NodeId) -> bool {
    if is_hidden_aria_dialog(dom, node) {
        return true;
    }
    let NodeKind::Element(tag) = dom.node_kind(node) else {
        return false;
    };
    if matches!(tag, "pre" | "code") {
        return false;
    }
    let hidden = dom.attribute(node, "hidden").is_some()
        || dom
            .attribute(node, "aria-hidden")
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("true"))
        || dom
            .attribute(node, "style")
            .is_some_and(inline_display_none);
    let mut raw_text = String::new();
    let mut text_nodes = 0usize;
    let mut single_slice: Option<&str> = None;
    for child in dom.children(node) {
        match dom.node_kind(child) {
            NodeKind::Text(t) => {
                text_nodes += 1;
                if text_nodes == 1 {
                    single_slice = Some(t);
                } else {
                    if text_nodes == 2
                        && let Some(first) = single_slice.take()
                    {
                        raw_text.push_str(first);
                    }
                    raw_text.push_str(t);
                }
            }
            NodeKind::Other => {}
            NodeKind::Element(_) | NodeKind::Document => return false,
        }
    }
    if text_nodes == 0 {
        return false;
    }
    let trimmed = single_slice.unwrap_or(raw_text.as_str()).trim();
    if trimmed.len() < 512 {
        return false;
    }
    let json_brackets = (trimmed.starts_with('{') && trimmed.ends_with('}'))
        || (trimmed.starts_with('[') && trimmed.ends_with(']'));
    if hidden && json_brackets {
        return true;
    }
    // Even without an inline `style="display:none"` (when hidden via external CSS)
    // or when truncated mid-payload by a template, a non-code leaf whose sole text
    // is a large JSON object/array of key-value records (e.g. Shopify/SPA hydrated
    // state) or a double-escaped raw HTML document dump is serialized data, not prose.
    looks_like_serialized_json_payload(trimmed, json_brackets)
        || looks_like_escaped_html_document_dump(trimmed)
}

fn looks_like_escaped_html_document_dump(trimmed: &str) -> bool {
    if trimmed.len() < 2048 {
        return false;
    }
    let tail_start = trimmed.floor_char_boundary(trimmed.len().saturating_sub(512));
    let tail = &trimmed[tail_start..];
    let has_doc_tail = tail.contains("</html>") || tail.contains("</HTML>");
    if !has_doc_tail {
        return false;
    }
    trimmed.matches("</div>").count() >= 12
}

fn looks_like_serialized_json_payload(trimmed: &str, closed_brackets: bool) -> bool {
    let head = trimmed
        .get(..trimmed.floor_char_boundary(256))
        .unwrap_or(trimmed);
    let starts_kv = head.starts_with("{\"")
        || head.starts_with("[{\"")
        || head
            .strip_prefix('{')
            .is_some_and(|s| s.trim_start().starts_with('"'))
        || head.strip_prefix('[').is_some_and(|s| {
            let s = s.trim_start();
            s.starts_with('{') && s[1..].trim_start().starts_with('"')
        });
    if !starts_kv {
        return false;
    }
    // Require multiple JSON `"key":` delimiters in the leading window so prose
    // accidentally wrapped in braces/brackets is never misclassified.
    let sample = trimmed
        .get(..trimmed.floor_char_boundary(2048))
        .unwrap_or(trimmed);
    let min_pairs = if closed_brackets { 4 } else { 6 };
    sample.matches("\":").count() >= min_pairs
}

fn inline_display_none(style: &str) -> bool {
    let mut display = None;
    for declaration in style.split(';') {
        let Some((property, value)) = declaration.split_once(':') else {
            continue;
        };
        if !property.trim().eq_ignore_ascii_case("display") {
            continue;
        }
        let value = value.trim().to_ascii_lowercase();
        let important = value.trim_end().ends_with("!important");
        let value = value.trim_end_matches("!important").trim();
        if !display.is_some_and(|(_, previous_important)| previous_important && !important) {
            display = Some((value == "none", important));
        }
    }
    display.is_some_and(|(hidden, _)| hidden)
}
