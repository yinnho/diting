//! Composed-tree walks: shadow hosts, slots, and shadow `<style>` text.
//!
//! `shadow_style_texts` stays re-exported from the crate root. This module
//! names the DOM types it walks.

use diting_dom::tree::{DomTree, NodeId};

/// The composed-tree children that render under `id` (shadow DOM phase 2):
/// a shadow host renders its shadow tree's children instead of its light
/// children, and a `<slot>` renders its assigned light children — or, with
/// nothing assigned, its own fallback children. The slot element itself
/// never builds a box (display:contents equivalent). Everything else passes
/// through unchanged; light-tree walks elsewhere must stay tree-scoped.
pub(crate) fn render_children(tree: &DomTree, id: NodeId) -> Vec<NodeId> {
    let raw: Vec<NodeId> = match tree.shadow_root(id) {
        Some(root) => tree.children(root),
        None => tree.children(id),
    };
    let mut out = Vec::with_capacity(raw.len());
    for child in raw {
        if tree.is_html_slot_element(child) {
            match tree.assigned_nodes(child) {
                Some(assigned) if !assigned.is_empty() => out.extend(assigned),
                _ => out.extend(render_children(tree, child)),
            }
        } else {
            out.push(child);
        }
    }
    out
}

/// Text of every `<style>` element inside a shadow tree. Serialized HTML
/// never contains shadow trees, so only the live-tree CSS collection
/// (ops.rs) calls this. Hosts are visited in document order so
/// equal-specificity shadow rules stay deterministic; a HashMap iteration
/// over the registry would reshuffle them per run.
pub fn shadow_style_texts(tree: &diting_dom::DomTree) -> Vec<String> {
    fn collect_into(tree: &diting_dom::DomTree, id: diting_dom::NodeId, out: &mut Vec<String>) {
        if let Some(root) = tree.shadow_root(id) {
            for desc in tree.descendants(root) {
                let is_style = tree
                    .with_node(desc, |n| {
                        n.as_element().is_some_and(|e| e.local.as_str() == "style")
                    })
                    .unwrap_or(false);
                if is_style {
                    out.push(tree.text_content(desc));
                }
                // Nested hosts inside this shadow tree.
                if tree.shadow_root(desc).is_some() {
                    collect_into(tree, desc, out);
                }
            }
        }
        for child in tree.children(id) {
            collect_into(tree, child, out);
        }
    }
    let mut out = Vec::new();
    collect_into(tree, tree.document(), &mut out);
    // Deduplicate byte-identical shadow `<style>` blocks (e.g. dozens of
    // instances of the same web component each attaching an identical sheet).
    // Keep the LAST occurrence of each distinct sheet so later-in-document
    // cascade precedence is preserved under the global-rule-pool model.
    if out.len() > 1 {
        let mut seen = std::collections::HashSet::with_capacity(out.len());
        let mut keep = vec![false; out.len()];
        for i in (0..out.len()).rev() {
            if seen.insert(out[i].as_str()) {
                keep[i] = true;
            }
        }
        let mut idx = 0;
        out.retain(|_| {
            let k = keep[idx];
            idx += 1;
            k
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use diting_dom::tree::{NodeData, ShadowRootMode};
    use diting_dom::tree_sink::parse_html;
    use diting_html5ever::{ns, LocalName, QualName};

    fn add_shadow_style(tree: &DomTree, host_id: &str, css: &str) {
        let host = tree.get_element_by_id(host_id).unwrap();
        let sr = tree.attach_shadow_root(host, ShadowRootMode::Open).unwrap();
        let style = tree.new_node(NodeData::Element {
            name: QualName::new(None, ns!(html), LocalName::from("style")),
            attrs: vec![],
            template_contents: None,
            mathml_annotation_xml_integration_point: false,
            live_value: None,
            live_checked: None,
            live_indeterminate: false,
        });
        let text = tree.new_node(NodeData::Text {
            contents: css.into(),
        });
        tree.append_child(style, text);
        tree.append_child(sr, style);
    }

    #[test]
    fn shadow_style_texts_deduplicates_identical_sheets_keeping_last() {
        let tree = parse_html("<div id='a'></div><div id='b'></div><div id='c'></div>");
        add_shadow_style(&tree, "a", ".x { color: red; }");
        add_shadow_style(&tree, "b", ".y { color: blue; }");
        add_shadow_style(&tree, "c", ".x { color: red; }");
        assert_eq!(
            shadow_style_texts(&tree),
            vec![
                ".y { color: blue; }".to_string(),
                ".x { color: red; }".to_string()
            ]
        );
    }
}
