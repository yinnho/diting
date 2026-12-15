//! Native innerText collection: one style/layout refresh plus one Rust tree
//! walk, replacing the per-node JS↔native bridge traffic of the bootstrap
//! walker. Semantics mirror js/inner_text.js; that file stays as the fallback
//! for any case this walker deliberately declines.

#![cfg(feature = "screenshot")]

use std::collections::HashMap;

use diting_dom::{DomTree, NodeData, NodeId};

use super::cssom_value::computed_style_value;
use super::dom_style::style_property_map;
use super::layout_run::ensure_styles_needed;
use super::JsState;

#[derive(Clone, Default)]
struct ItState {
    hidden: bool,
    preserve_newlines: bool,
    preserve_spaces: bool,
    tt: Option<String>,
}

struct Piece {
    s: String,
    pre_spaces: bool,
    pre_nl: bool,
    sep: bool,
}

fn strip_trailing_collapsible_spaces(out: &mut Vec<Piece>) {
    while let Some(last) = out.last_mut() {
        if last.sep || last.pre_spaces || last.pre_nl {
            break;
        }
        while matches!(last.s.chars().last(), Some(' ' | '\t')) {
            last.s.pop();
        }
        if last.s.is_empty() {
            out.pop();
            continue;
        }
        break;
    }
}

/// Unconditional required line break for `<br>`: strips only preceding
/// collapsible spaces/tabs and NEVER collapses with adjacent `<br>` or `\n`.
fn push_br(out: &mut Vec<Piece>) {
    strip_trailing_collapsible_spaces(out);
    out.push(Piece {
        s: "\n".to_string(),
        pre_spaces: false,
        pre_nl: true,
        sep: false,
    });
}

fn push_sep(out: &mut Vec<Piece>, sep: char) {
    while let Some(last) = out.last_mut() {
        if last.sep {
            if last.s.ends_with('\n') {
                return;
            }
            if sep == '\n' {
                out.pop();
                continue;
            }
            break;
        }
        if !last.pre_spaces && !last.pre_nl {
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
            pre_spaces: false,
            pre_nl: false,
            sep: true,
        });
    }
}

fn normalize_newlines(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            out.push('\n');
        } else {
            out.push(c);
        }
    }
    out
}

fn collapse_inline_spaces_only(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut pending = false;
    for c in s.chars() {
        if matches!(c, ' ' | '\t' | '\x0c') {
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

fn apply_ws_flags(st: &mut ItState, tag: &str, ws: &str) {
    if !ws.is_empty() {
        st.preserve_newlines = matches!(ws, "pre" | "pre-wrap" | "pre-line" | "break-spaces");
        st.preserve_spaces = matches!(ws, "pre" | "pre-wrap" | "break-spaces");
    } else if matches!(tag, "pre" | "textarea" | "listing") {
        st.preserve_newlines = true;
        st.preserve_spaces = true;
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
            | "grid"
            | "table"
            | "table-row"
            | "table-row-group"
            | "table-header-group"
            | "table-footer-group"
            | "table-caption"
    )
}

use diting_runtime::webidl::inner_text_d1i::is_block_tag as block_tag;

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

const MAX_INNER_TEXT_DEPTH: usize = 256;
const MAX_INNER_TEXT_NODES: usize = 200_000;

fn collect(
    dom: &DomTree,
    styles: Option<&HashMap<NodeId, diting_css::ComputedStyle>>,
    nid: NodeId,
    out: &mut Vec<Piece>,
    st: &mut ItState,
    depth: usize,
    visited: &mut usize,
) {
    if depth >= MAX_INNER_TEXT_DEPTH || *visited >= MAX_INNER_TEXT_NODES {
        return;
    }
    *visited += 1;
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
        if st.preserve_newlines && st.preserve_spaces {
            let norm = normalize_newlines(&transformed);
            let has_nl = norm.contains('\n');
            out.push(Piece {
                s: norm,
                pre_spaces: true,
                pre_nl: has_nl,
                sep: false,
            });
            return;
        }
        if st.preserve_newlines {
            // `white-space: pre-line`: preserve `\n` (after CRLF/CR normalization),
            // collapse runs of spaces/tabs to `' '`, and strip collapsible spaces
            // adjacent to preserved `\n`.
            let norm = normalize_newlines(&transformed);
            let mut parts = norm.split('\n').peekable();
            while let Some(seg) = parts.next() {
                let mut s = collapse_inline_spaces_only(seg);
                let ends_nl = out.last().is_some_and(|last| last.s.ends_with('\n'));
                let ends_sp = out
                    .last()
                    .is_some_and(|last| !last.pre_spaces && !last.sep && last.s.ends_with(' '));
                if ends_nl || ends_sp {
                    s = s.trim_start_matches(' ').to_string();
                }
                if parts.peek().is_some() {
                    s = s.trim_end_matches(' ').to_string();
                }
                if !s.is_empty() {
                    out.push(Piece {
                        s,
                        pre_spaces: false,
                        pre_nl: false,
                        sep: false,
                    });
                }
                if parts.peek().is_some() {
                    strip_trailing_collapsible_spaces(out);
                    out.push(Piece {
                        s: "\n".to_string(),
                        pre_spaces: false,
                        pre_nl: true,
                        sep: false,
                    });
                }
            }
            return;
        }
        let mut s = collapse_space(&transformed);
        if s.is_empty() {
            return;
        }
        let strip_lead = out.last().is_some_and(|last| {
            last.s.ends_with('\n') || (!last.pre_spaces && !last.sep && last.s.ends_with(' '))
        });
        if strip_lead {
            s = s.trim_start_matches(' ').to_string();
        }
        if !s.is_empty() {
            out.push(Piece {
                s,
                pre_spaces: false,
                pre_nl: false,
                sep: false,
            });
        }
        return;
    }
    if tag.is_empty() || matches!(tag.as_str(), "script" | "style" | "template" | "noscript") {
        return;
    }
    if tag == "br" {
        if !st.hidden {
            push_br(out);
        }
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
    apply_ws_flags(st, &tag, &ws);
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
        if *visited >= MAX_INNER_TEXT_NODES {
            break;
        }
        collect(dom, styles, child, out, st, depth + 1, visited);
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
    ensure_styles_needed(gs, dom, epoch, Some(nid));
    let layout_guard = gs.layout_cache.borrow();
    let mock_guard = gs.style_cache.borrow();
    let styles: Option<&HashMap<NodeId, diting_css::ComputedStyle>> = layout_guard
        .as_ref()
        .filter(|(e, _)| *e == epoch)
        .map(|(_, run)| &run.2)
        .or_else(|| {
            mock_guard
                .as_ref()
                .filter(|(e, _)| *e == epoch)
                .map(|(_, styles)| styles)
        });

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
    apply_ws_flags(&mut st, &tag, &ws);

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
    let mut visited = 0usize;
    for child in root_kids {
        if visited >= MAX_INNER_TEXT_NODES {
            break;
        }
        collect(dom, styles, child, &mut out, &mut st, 0, &mut visited);
    }
    // Strip leading/trailing collapsible separators and collapsible spaces/tabs,
    // without removing required `<br>` breaks or preserved newlines (`pre_nl`).
    while let Some(first) = out.first_mut() {
        if first.sep {
            out.remove(0);
            continue;
        }
        if !first.pre_spaces && !first.pre_nl {
            let trimmed = first.s.trim_start_matches([' ', '\t']).to_string();
            if trimmed.is_empty() {
                out.remove(0);
                continue;
            }
            first.s = trimmed;
        }
        break;
    }
    while let Some(last) = out.last_mut() {
        if last.sep {
            out.pop();
            continue;
        }
        if !last.pre_spaces && !last.pre_nl {
            let trimmed = last.s.trim_end_matches([' ', '\t']).to_string();
            if trimmed.is_empty() {
                out.pop();
                continue;
            }
            last.s = trimmed;
        }
        break;
    }
    if out.is_empty() {
        return Some(String::new());
    }
    let mut s = String::new();
    for piece in &out {
        s.push_str(&piece.s);
    }
    Some(s)
}
