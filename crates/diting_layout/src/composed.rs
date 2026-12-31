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
const MAX_COMPOSED_DEPTH: usize = 256;
const HTML_NS: &str = "http://www.w3.org/1999/xhtml";

/// HTML Living Standard §15.3.1: in a scripting-enabled document, an HTML
/// `<noscript>` element never generates a layout box even when author CSS
/// sets `display: block !important`, while its computed `display` still
/// reflects the CSS cascade (Chrome `HTMLNoScriptElement::LayoutObjectIsNeeded`).
/// Non-HTML-namespace `<noscript>` elements render normally.
pub(crate) fn is_suppressed_html_noscript(tree: &DomTree, id: NodeId) -> bool {
    tree.with_node(id, |n| {
        n.as_element()
            .is_some_and(|e| e.local.as_str() == "noscript" && &*e.ns == HTML_NS)
    })
    .unwrap_or(false)
}

pub(crate) fn render_children(tree: &DomTree, id: NodeId) -> Vec<NodeId> {
    render_children_depth(tree, id, 0)
}

fn render_children_depth(tree: &DomTree, id: NodeId, depth: usize) -> Vec<NodeId> {
    if depth >= MAX_COMPOSED_DEPTH {
        return Vec::new();
    }
    let (raw, has_special) = {
        let view = tree.read_view();
        let container = view.shadow_root(id).unwrap_or(id);
        let mut raw = Vec::new();
        let mut has_special = false;
        let max_nodes = view.node_slot_count();
        let mut child = view.get(container).and_then(|n| n.first_child);
        while let Some(cid) = child {
            if raw.len() >= max_nodes {
                break;
            }
            if let Some(cn) = view.get(cid) {
                if let Some(el) = cn.as_element()
                    && &*el.ns == HTML_NS
                    && matches!(el.local.as_str(), "slot" | "noscript")
                {
                    has_special = true;
                }
                raw.push(cid);
                child = cn.next_sibling;
            } else {
                break;
            }
        }
        (raw, has_special)
    };
    if !has_special {
        return raw;
    }
    let mut out = Vec::with_capacity(raw.len());
    for child in raw {
        if is_suppressed_html_noscript(tree, child) {
            continue;
        }
        if tree.is_html_slot_element(child) {
            match tree.assigned_nodes(child) {
                Some(assigned) if !assigned.is_empty() => out.extend(
                    assigned
                        .into_iter()
                        .filter(|&c| !is_suppressed_html_noscript(tree, c)),
                ),
                _ => out.extend(render_children_depth(tree, child, depth + 1)),
            }
        } else {
            out.push(child);
        }
    }
    out
}

/// Tree-scoped shadow stylesheets paired with their owning `ShadowRoot` IDs
/// in document order (W3C CSS Scoping Module Level 1 §3.1).
pub fn shadow_scoped_style_roots(
    tree: &diting_dom::DomTree,
    adopted_by_host: &std::collections::HashMap<u32, String>,
) -> Vec<(String, Vec<diting_dom::NodeId>)> {
    let empty = std::collections::HashMap::new();
    shadow_scoped_style_roots_with_edits(tree, adopted_by_host, &empty)
}

/// Like [`shadow_scoped_style_roots`], honoring CSSOM-edited `<style>` text
/// (`edited_styles` keyed by style element `NodeId::raw()`).
pub fn shadow_scoped_style_roots_with_edits(
    tree: &diting_dom::DomTree,
    adopted_by_host: &std::collections::HashMap<u32, String>,
    edited_styles: &std::collections::HashMap<u32, String>,
) -> Vec<(String, Vec<diting_dom::NodeId>)> {
    if !tree.has_connected_shadow_roots() {
        return Vec::new();
    }
    let mut raw_pairs: Vec<(String, diting_dom::NodeId)> = Vec::new();
    for (root, style_nids, _) in tree.collect_shadow_root_sheets(tree.document()) {
        for desc in style_nids {
            let css = edited_styles
                .get(&desc.raw())
                .cloned()
                .unwrap_or_else(|| tree.text_content(desc));
            if !css.trim().is_empty() {
                raw_pairs.push((css, root));
            }
        }
        if let Some(host) = tree.shadow_host(root)
            && let Some(adopted) = adopted_by_host.get(&host.raw())
            && !adopted.trim().is_empty()
        {
            raw_pairs.push((adopted.clone(), root));
        }
    }
    // Also capture any shadow root with only `adopted_by_host` (legacy callers
    // that did not populate `DomTree::shadow_adopted_sheets`).
    if !adopted_by_host.is_empty() {
        fn collect_legacy_adopted(
            tree: &diting_dom::DomTree,
            id: diting_dom::NodeId,
            adopted_by_host: &std::collections::HashMap<u32, String>,
            seen_roots: &mut rustc_hash::FxHashSet<diting_dom::NodeId>,
            raw_pairs: &mut Vec<(String, diting_dom::NodeId)>,
            depth: usize,
        ) {
            if depth >= MAX_COMPOSED_DEPTH {
                return;
            }
            if let Some(root) = tree.shadow_root(id) {
                if seen_roots.insert(root)
                    && let Some(adopted) = adopted_by_host.get(&id.raw())
                    && !adopted.trim().is_empty()
                {
                    raw_pairs.push((adopted.clone(), root));
                }
                for desc in tree.descendants(root) {
                    if tree.shadow_root(desc).is_some() {
                        collect_legacy_adopted(
                            tree,
                            desc,
                            adopted_by_host,
                            seen_roots,
                            raw_pairs,
                            depth + 1,
                        );
                    }
                }
            }
            for child in tree.children(id) {
                collect_legacy_adopted(
                    tree,
                    child,
                    adopted_by_host,
                    seen_roots,
                    raw_pairs,
                    depth + 1,
                );
            }
        }
        let mut seen_roots: rustc_hash::FxHashSet<diting_dom::NodeId> =
            raw_pairs.iter().map(|(_, r)| *r).collect();
        collect_legacy_adopted(
            tree,
            tree.document(),
            adopted_by_host,
            &mut seen_roots,
            &mut raw_pairs,
            0,
        );
    }
    if raw_pairs.is_empty() {
        return Vec::new();
    }

    // Deduplicate identical sheets while preserving each shadow root's exact
    // cascade order (`<style>` before `adoptedStyleSheets`).
    let mut groups: Vec<(String, Vec<diting_dom::NodeId>)> = Vec::new();
    let mut root_last: rustc_hash::FxHashMap<diting_dom::NodeId, usize> =
        rustc_hash::FxHashMap::default();
    for (sheet, root) in raw_pairs {
        let min_pos = root_last.get(&root).map_or(0, |&p| p + 1);
        if let Some(pos) = groups[min_pos..].iter().position(|(s, _)| s == &sheet) {
            let idx = min_pos + pos;
            if !groups[idx].1.contains(&root) {
                groups[idx].1.push(root);
            }
            root_last.insert(root, idx);
        } else {
            let idx = groups.len();
            groups.push((sheet, vec![root]));
            root_last.insert(root, idx);
        }
    }
    groups
}

/// Tree-scoped shadow stylesheets (W3C CSS Scoping Module Level 1 §3.1):
/// collects `<style>` elements inside each shadow root plus per-host
/// `shadowRoot.adoptedStyleSheets` (`adopted_by_host` keyed by `host_id.raw()`),
/// deduplicates identical sheet texts across component instances (keeping last-
/// occurrence cascade order), and pairs each distinct sheet with the sorted
/// `NodeId::index()` slice of elements in its owning shadow tree(s).
pub fn shadow_scoped_style_groups(
    tree: &diting_dom::DomTree,
    adopted_by_host: &std::collections::HashMap<u32, String>,
) -> Vec<(String, Vec<usize>)> {
    let by_roots = shadow_scoped_style_roots(tree, adopted_by_host);
    let mut desc_cache: std::collections::HashMap<diting_dom::NodeId, Vec<usize>> =
        std::collections::HashMap::new();
    let mut groups = Vec::with_capacity(by_roots.len());
    for (sheet, roots) in by_roots {
        let mut slots = Vec::new();
        for root in roots {
            let root_slots = desc_cache.entry(root).or_insert_with(|| {
                tree.descendants(root)
                    .into_iter()
                    .map(|nid| nid.index())
                    .collect()
            });
            slots.extend_from_slice(root_slots);
        }
        slots.sort_unstable();
        slots.dedup();
        if !slots.is_empty() {
            groups.push((sheet, slots));
        }
    }
    groups
}

/// Text of every `<style>` element inside a shadow tree. Serialized HTML
/// never contains shadow trees, so only the live-tree CSS collection
/// (ops.rs) calls this. Hosts are visited in document order so
/// equal-specificity shadow rules stay deterministic; a HashMap iteration
/// over the registry would reshuffle them per run.
pub fn shadow_style_texts(tree: &diting_dom::DomTree) -> Vec<String> {
    fn collect_into(
        tree: &diting_dom::DomTree,
        id: diting_dom::NodeId,
        out: &mut Vec<String>,
        depth: usize,
    ) {
        if depth >= MAX_COMPOSED_DEPTH {
            return;
        }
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
                    collect_into(tree, desc, out, depth + 1);
                }
            }
        }
        for child in tree.children(id) {
            collect_into(tree, child, out, depth + 1);
        }
    }
    let mut out = Vec::new();
    collect_into(tree, tree.document(), &mut out, 0);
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
    use diting_html5ever::{LocalName, QualName, ns};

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

    #[test]
    fn html_noscript_generates_no_box_under_author_display_block_important() {
        let tree = parse_html(
            "<!doctype html><style>body{margin:0}noscript{display:block!important;height:40px}</style>\
             <body><noscript><b>Enable scripting</b></noscript><div id='marker'></div></body>",
        );
        // Add a non-HTML-namespace <noscript> element to verify namespace scoping.
        let body = tree.query_selector("body").unwrap().unwrap();
        let xml_ns = tree.new_node(NodeData::Element {
            name: QualName::new(
                None,
                diting_html5ever::Namespace::from("http://example.com/ns"),
                LocalName::from("noscript"),
            ),
            attrs: vec![],
            template_contents: None,
            mathml_annotation_xml_integration_point: false,
            live_value: None,
            live_checked: None,
            live_indeterminate: false,
        });
        let xml_txt = tree.new_node(NodeData::Text {
            contents: "xml".into(),
        });
        tree.append_child(xml_ns, xml_txt);
        tree.append_child(body, xml_ns);

        let html_ns = tree.query_selector("noscript").unwrap().unwrap();
        let marker = tree.query_selector("#marker").unwrap().unwrap();

        let css = "body{margin:0}noscript{display:block!important;height:40px}";
        let rules = diting_css::parse_stylesheet_for(
            css,
            (1280.0, 720.0),
            diting_css::CssMediaType::Screen,
        );
        let styles = crate::compute_styles(&tree, &rules, (1280.0, 720.0));
        // Computed CSS display still follows author !important (Chrome parity).
        assert_eq!(
            styles.get(&html_ns).and_then(|s| s.display),
            Some(diting_css::Display::Block)
        );
        let (boxes, items, _, _, _, _) = crate::layout_dom_with_paint_order_and_images(
            &tree,
            &styles,
            &crate::diting_fonts::font_book(),
            1280.0,
            720.0,
            None,
            None,
        );
        // HTML <noscript> must not generate a layout box or paint text even under author !important.
        assert!(
            !boxes.contains_key(&html_ns),
            "HTML <noscript> must not generate a box, got {:?}",
            boxes.get(&html_ns)
        );
        assert!(
            !items.iter().any(|it| matches!(
                it,
                crate::PaintItem::Text { text, .. } if text.contains("Enable scripting")
            )),
            "HTML <noscript> fallback text must not paint: {items:?}"
        );
        let marker_box = boxes.get(&marker).expect("marker box");
        assert!(
            marker_box.y.abs() < 0.5,
            "marker must sit at y=0 without being pushed down by <noscript>, got y={}",
            marker_box.y
        );
        // Non-HTML-namespace <noscript> keeps rendering normally.
        let xml_box = boxes.get(&xml_ns).expect("non-HTML noscript box");
        assert!(
            xml_box.height >= 39.5,
            "non-HTML <noscript> should still lay out with height:40px, got {}",
            xml_box.height
        );
    }
}
