//! Native innerText collection: one style/layout refresh plus one Rust tree
//! walk, replacing the per-node JS↔native bridge traffic of the bootstrap
//! walker. Semantics mirror js/inner_text.js; that file stays as the fallback
//! for any case this walker deliberately declines.

#![cfg(feature = "screenshot")]

use std::collections::HashMap;

use diting_dom::{DomTree, NodeData, NodeId};

use super::cssom_value::computed_style_value;
use super::dom_style::style_property_map;
use super::layout_run::ensure_layout_run_needed;
use super::JsState;

#[derive(Clone, Default)]
struct ItState {
    hidden: bool,
    pre: bool,
    tt: Option<String>,
}

struct Piece {
    s: String,
    pre: bool,
    sep: bool,
}

fn push_sep(out: &mut Vec<Piece>, sep: char) {
    while let Some(last) = out.last_mut() {
        if last.s.ends_with('\n') {
            return;
        }
        if last.sep && sep == '\n' {
            out.pop();
            continue;
        }
        if !last.sep && !last.pre {
            while matches!(last.s.chars().last(), Some(' ' | '\t')) {
                last.s.pop();
            }
            if last.s.is_empty() {
                out.pop();
                continue;
            }
        }
        break;
    }
    if !out.is_empty() {
        out.push(Piece {
            s: sep.to_string(),
            pre: false,
            sep: true,
        });
    }
}

fn collapse_space(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut pending = false;
    for c in s.chars() {
        if matches!(c, ' ' | '\t' | '\r' | '\n' | '\x0c') {
            pending = true;
        } else {
            if pending {
                out.push(' ');
                pending = false;
            }
            out.push(c);
        }
    }
    if pending {
        out.push(' ');
    }
    out
}

fn word_joiner(c: char) -> bool {
    if c.is_ascii_digit() || matches!(c, '_' | '\'' | '\u{2019}' | ':' | '\u{00b7}') {
        return true;
    }
    let cp = c as u32;
    if (0x3040..=0x30ff).contains(&cp)
        || (0x31f0..=0x31ff).contains(&cp)
        || (0x3400..=0x4dbf).contains(&cp)
        || (0x4e00..=0x9fff).contains(&cp)
        || (0xf900..=0xfaff).contains(&cp)
        || (0x20000..=0x2a6df).contains(&cp)
    {
        return false;
    }
    c.is_alphanumeric()
}

fn capitalize(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut joins = false;
    for c in s.chars() {
        if !joins && c.is_lowercase() {
            out.extend(c.to_uppercase());
        } else {
            out.push(c);
        }
        joins = word_joiner(c);
    }
    out
}

fn apply_transform(s: &str, tt: Option<&str>) -> String {
    match tt {
        Some("uppercase") => s.chars().flat_map(char::to_uppercase).collect(),
        Some("lowercase") => s.chars().flat_map(char::to_lowercase).collect(),
        Some("capitalize") => capitalize(s),
        _ => s.to_string(),
    }
}

fn block_display(display: &str) -> bool {
    matches!(
        display,
        "block"
            | "flow-root"
            | "list-item"
            | "flex"
            | "inline-flex"
            | "grid"
            | "inline-grid"
            | "table"
            | "table-row"
            | "table-row-group"
            | "table-header-group"
            | "table-footer-group"
            | "table-caption"
    )
}

fn block_tag(tag: &str) -> bool {
    matches!(
        tag,
        "address"
            | "article"
            | "aside"
            | "blockquote"
            | "center"
            | "dd"
            | "details"
            | "dialog"
            | "dir"
            | "div"
            | "dl"
            | "dt"
            | "fieldset"
            | "figcaption"
            | "figure"
            | "footer"
            | "form"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "header"
            | "hgroup"
            | "hr"
            | "li"
            | "listing"
            | "main"
            | "menu"
            | "nav"
            | "ol"
            | "p"
            | "pre"
            | "section"
            | "summary"
            | "table"
            | "tfoot"
            | "tr"
            | "ul"
    )
}

fn norm_decl(v: &str) -> String {
    v.trim()
        .trim_end_matches("!important")
        .trim()
        .to_ascii_lowercase()
}

fn css_prop(
    styles: Option<&HashMap<NodeId, diting_css::ComputedStyle>>,
    nid: NodeId,
    tag: &str,
    prop: &str,
) -> Option<String> {
    styles
        .and_then(|map| map.get(&nid))
        .and_then(|style| computed_style_value(style, prop, Some(tag), None))
}

fn collect(
    dom: &DomTree,
    styles: Option<&HashMap<NodeId, diting_css::ComputedStyle>>,
    nid: NodeId,
    out: &mut Vec<Piece>,
    st: &mut ItState,
) {
    let Some((is_text, text, tag, style_attr, hidden_attr)) =
        dom.with_node(nid, |node| match &node.data {
            NodeData::Text { contents } => {
                (true, Some(contents.clone()), String::new(), None, false)
            }
            NodeData::Element { name, attrs, .. } => (
                false,
                None,
                name.local.as_str().to_ascii_lowercase(),
                attrs
                    .iter()
                    .find(|a| a.qualified_name_eq("style"))
                    .map(|a| a.value.clone()),
                attrs.iter().any(|a| a.qualified_name_eq("hidden")),
            ),
            _ => (false, None, String::new(), None, false),
        })
    else {
        return;
    };
    if is_text {
        if st.hidden {
            return;
        }
        let Some(raw) = text else { return };
        if raw.is_empty() {
            return;
        }
        let transformed = apply_transform(&raw, st.tt.as_deref());
        if st.pre {
            out.push(Piece {
                s: transformed,
                pre: true,
                sep: false,
            });
            return;
        }
        let mut s = collapse_space(&transformed);
        if s.is_empty() {
            return;
        }
        if out.last().is_some_and(|last| last.s.ends_with('\n')) {
            s = s.trim_start_matches(' ').to_string();
        }
        if !s.is_empty() {
            out.push(Piece {
                s,
                pre: false,
                sep: false,
            });
        }
        return;
    }
    if tag.is_empty() || matches!(tag.as_str(), "script" | "style" | "template" | "noscript") {
        return;
    }
    if tag == "br" {
        push_sep(out, '\n');
        return;
    }

    let inline = style_attr.as_deref().map(style_property_map);
    let inline_prop = |name: &str| {
        inline
            .as_ref()
            .and_then(|m| m.get(name))
            .map(|v| norm_decl(v))
    };
    let mut display = css_prop(styles, nid, &tag, "display");
    if display.is_none() {
        display = inline_prop("display");
    }
    if display.is_none() && hidden_attr {
        display = Some("none".into());
    }
    if display.as_deref() == Some("none") {
        return;
    }

    let cell = display.as_deref() == Some("table-cell")
        || (display.is_none() && matches!(tag.as_str(), "td" | "th"));
    // The native cascade answers UA defaults, so a missing inline declaration
    // usually yields Some(display). Keep the JS walk's tag fallback for the
    // cold-cache null case.
    let blockish = cell
        || display
            .as_deref()
            .map(block_display)
            .unwrap_or_else(|| block_tag(&tag));
    let sep = if cell { '\t' } else { '\n' };

    let (visibility, vis_declared) = if let Some(style) = styles.and_then(|map| map.get(&nid)) {
        let vis = match style.visibility {
            Some(diting_css::Visibility::Hidden) => "hidden",
            Some(diting_css::Visibility::Collapse) => "collapse",
            _ => "visible",
        };
        (vis.to_string(), style.visibility_declared)
    } else if let Some(vis) = inline_prop("visibility") {
        (vis, true)
    } else {
        ("visible".into(), false)
    };
    let mut ws = css_prop(styles, nid, &tag, "white-space").unwrap_or_default();
    if ws.is_empty() {
        ws = inline_prop("white-space").unwrap_or_default();
    }
    let mut tt = css_prop(styles, nid, &tag, "text-transform");
    if tt.is_none() {
        tt = inline_prop("text-transform");
    }

    let prev = st.clone();
    if matches!(visibility.as_str(), "hidden" | "collapse") {
        st.hidden = true;
    } else if vis_declared && visibility == "visible" {
        st.hidden = false;
    }
    if matches!(tag.as_str(), "pre" | "textarea" | "listing")
        || ws.starts_with("pre")
        || ws == "break-spaces"
    {
        st.pre = true;
    }
    if let Some(tt) = tt.filter(|v| v != "none" || prev.tt.is_some()) {
        st.tt = Some(tt);
    }

    if blockish && !cell {
        push_sep(out, sep);
    }
    let kids = if tag == "slot" {
        let assigned = dom.assigned_nodes(nid).unwrap_or_default();
        if assigned.is_empty() {
            dom.children(nid)
        } else {
            assigned
        }
    } else if let Some(root) = dom.shadow_root(nid) {
        dom.children(root)
    } else {
        dom.children(nid)
    };
    for child in kids {
        collect(dom, styles, child, out, st);
    }
    if blockish {
        push_sep(out, sep);
    }
    *st = prev;
}

/// Rendered text for one element, or None when the node is not an element.
/// The style cache policy is exactly the geometry mode's: Mock pages use the
/// frozen cascade, OnDemand pages the layout run's cascade.
pub(crate) fn inner_text_native(gs: &JsState, dom: &DomTree, nid: NodeId) -> Option<String> {
    let is_element = dom
        .with_node(nid, |n| matches!(n.data, NodeData::Element { .. }))
        .unwrap_or(false);
    if !is_element {
        return None;
    }
    if !dom.is_connected(nid) {
        return Some(dom.text_content(nid));
    }

    let epoch = dom.layout_epoch();
    ensure_layout_run_needed(gs, dom, epoch, Some(nid));
    let layout_guard = gs.layout_cache.borrow();
    let mock_guard = gs.style_cache.borrow();
    let styles: Option<&HashMap<NodeId, diting_css::ComputedStyle>> =
        if gs.layout_policy.uses_real_layout() {
            layout_guard
                .as_ref()
                .filter(|(e, _)| *e == epoch)
                .map(|(_, run)| &run.2)
        } else {
            mock_guard
                .as_ref()
                .filter(|(e, _)| *e == epoch)
                .map(|(_, styles)| styles)
        };

    let (tag, style_attr, hidden_attr) = dom
        .with_node(nid, |node| {
            node.attrs().map(|attrs| {
                (
                    node.as_element()
                        .map(|name| name.local.as_str().to_ascii_lowercase())
                        .unwrap_or_default(),
                    attrs
                        .iter()
                        .find(|a| a.qualified_name_eq("style"))
                        .map(|a| a.value.clone()),
                    attrs.iter().any(|a| a.qualified_name_eq("hidden")),
                )
            })
        })
        .flatten()?;
    let inline = style_attr.as_deref().map(style_property_map);
    let mut root_display = css_prop(styles, nid, &tag, "display");
    if root_display.is_none() {
        root_display = inline
            .as_ref()
            .and_then(|m| m.get("display"))
            .map(|v| norm_decl(v));
    }
    if root_display.is_none() && hidden_attr {
        root_display = Some("none".into());
    }
    if root_display.as_deref() == Some("none") {
        return Some(dom.text_content(nid));
    }

    let mut st = ItState::default();
    if let Some(style) = styles.and_then(|map| map.get(&nid)) {
        st.hidden = matches!(
            style.visibility,
            Some(diting_css::Visibility::Hidden | diting_css::Visibility::Collapse)
        );
    } else if inline
        .as_ref()
        .and_then(|m| m.get("visibility"))
        .map(|v| norm_decl(v))
        .is_some_and(|v| matches!(v.as_str(), "hidden" | "collapse"))
    {
        st.hidden = true;
    }
    let mut tt = css_prop(styles, nid, &tag, "text-transform");
    if tt.is_none() {
        tt = inline
            .as_ref()
            .and_then(|m| m.get("text-transform"))
            .map(|v| norm_decl(v));
    }
    let mut ws = css_prop(styles, nid, &tag, "white-space").unwrap_or_default();
    if ws.is_empty() {
        ws = inline
            .as_ref()
            .and_then(|m| m.get("white-space"))
            .map(|v| norm_decl(v))
            .unwrap_or_default();
    }
    st.tt = tt;
    if matches!(tag.as_str(), "pre" | "textarea" | "listing")
        || ws.starts_with("pre")
        || ws == "break-spaces"
    {
        st.pre = true;
    }

    let mut out = Vec::new();
    let root_kids = if tag == "slot" {
        let assigned = dom.assigned_nodes(nid).unwrap_or_default();
        if assigned.is_empty() {
            dom.children(nid)
        } else {
            assigned
        }
    } else if let Some(root) = dom.shadow_root(nid) {
        dom.children(root)
    } else {
        dom.children(nid)
    };
    for child in root_kids {
        collect(dom, styles, child, &mut out, &mut st);
    }
    if out.is_empty() {
        return Some(String::new());
    }
    let mut s = String::new();
    for piece in &out {
        s.push_str(&piece.s);
    }
    if !out[0].pre {
        s = s.trim_start_matches([' ', '\t', '\r', '\n']).to_string();
    }
    if !out[out.len() - 1].pre {
        s = s.trim_end_matches([' ', '\t', '\r', '\n']).to_string();
    }
    Some(s)
}
