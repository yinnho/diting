//! O(1)-maintained connected stylesheet epoch and inline-style tracking.
//!
//! `stylesheet_epoch_gen` bumps conservatively whenever connected stylesheet
//! structure or content may have changed (`<style>`/`<link>` attach, detach,
//! attribute write, or text/child edits inside `<style>`), while normal
//! `div`/`span`/text mutations leave it unchanged.
//!
//! `inline_style_count` tracks the exact number of live connected elements
//! (document light tree + connected shadow trees) carrying an unprefixed,
//! null-namespace `style` attribute, replacing full-tree `[style]` scans with
//! an O(1) read.

use super::{DomTreeInner, Node, NodeData, NodeId};

#[inline(always)]
fn local_is_style(local: &diting_html5ever::LocalName) -> bool {
    if *local == diting_html5ever::local_name!("style") {
        return true;
    }
    // Fast static-atom rejection for common HTML/SVG ancestors before
    // dereferencing the atom's string slice for rare mixed-case XML `<STYLE>`.
    if matches!(
        *local,
        diting_html5ever::local_name!("div")
            | diting_html5ever::local_name!("span")
            | diting_html5ever::local_name!("li")
            | diting_html5ever::local_name!("ul")
            | diting_html5ever::local_name!("body")
            | diting_html5ever::local_name!("html")
            | diting_html5ever::local_name!("section")
            | diting_html5ever::local_name!("article")
            | diting_html5ever::local_name!("main")
            | diting_html5ever::local_name!("header")
            | diting_html5ever::local_name!("footer")
            | diting_html5ever::local_name!("nav")
            | diting_html5ever::local_name!("aside")
            | diting_html5ever::local_name!("p")
            | diting_html5ever::local_name!("a")
            | diting_html5ever::local_name!("form")
            | diting_html5ever::local_name!("table")
            | diting_html5ever::local_name!("tbody")
            | diting_html5ever::local_name!("thead")
            | diting_html5ever::local_name!("tr")
            | diting_html5ever::local_name!("td")
            | diting_html5ever::local_name!("th")
            | diting_html5ever::local_name!("label")
            | diting_html5ever::local_name!("button")
            | diting_html5ever::local_name!("input")
            | diting_html5ever::local_name!("h1")
            | diting_html5ever::local_name!("h2")
            | diting_html5ever::local_name!("h3")
            | diting_html5ever::local_name!("h4")
            | diting_html5ever::local_name!("ol")
            | diting_html5ever::local_name!("dl")
            | diting_html5ever::local_name!("dd")
            | diting_html5ever::local_name!("dt")
            | diting_html5ever::local_name!("figure")
            | diting_html5ever::local_name!("img")
            | diting_html5ever::local_name!("svg")
            | diting_html5ever::local_name!("g")
            | diting_html5ever::local_name!("path")
            | diting_html5ever::local_name!("rect")
            | diting_html5ever::local_name!("defs")
            | diting_html5ever::local_name!("slot")
    ) {
        return false;
    }
    let b = local.as_bytes();
    b.len() == 5 && (b[0] | 0x20) == b's' && local.as_str().eq_ignore_ascii_case("style")
}

#[inline(always)]
fn local_is_stylesheet(local: &diting_html5ever::LocalName) -> bool {
    if *local == diting_html5ever::local_name!("style")
        || *local == diting_html5ever::local_name!("link")
    {
        return true;
    }
    // Fast static-atom rejection for the hottest HTML/SVG tags before
    // dereferencing the atom's string slice for rare mixed-case XML tags.
    if matches!(
        *local,
        diting_html5ever::local_name!("div")
            | diting_html5ever::local_name!("span")
            | diting_html5ever::local_name!("a")
            | diting_html5ever::local_name!("p")
            | diting_html5ever::local_name!("li")
            | diting_html5ever::local_name!("ul")
            | diting_html5ever::local_name!("img")
            | diting_html5ever::local_name!("svg")
            | diting_html5ever::local_name!("path")
            | diting_html5ever::local_name!("button")
            | diting_html5ever::local_name!("input")
            | diting_html5ever::local_name!("label")
            | diting_html5ever::local_name!("h2")
            | diting_html5ever::local_name!("h3")
            | diting_html5ever::local_name!("article")
            | diting_html5ever::local_name!("section")
            | diting_html5ever::local_name!("header")
            | diting_html5ever::local_name!("nav")
            | diting_html5ever::local_name!("time")
            | diting_html5ever::local_name!("picture")
            | diting_html5ever::local_name!("source")
            | diting_html5ever::local_name!("g")
    ) {
        return false;
    }
    let b = local.as_bytes();
    (b.len() == 5 && (b[0] | 0x20) == b's' && local.as_str().eq_ignore_ascii_case("style"))
        || (b.len() == 4 && (b[0] | 0x20) == b'l' && local.as_str().eq_ignore_ascii_case("link"))
}

#[inline(always)]
pub(crate) fn is_style_element(node: &Node) -> bool {
    match &node.data {
        NodeData::Element { name, .. } => local_is_style(&name.local),
        _ => false,
    }
}

#[inline(always)]
pub(crate) fn is_stylesheet_element(node: &Node) -> bool {
    match &node.data {
        NodeData::Element { name, .. } => local_is_stylesheet(&name.local),
        _ => false,
    }
}

/// True iff `node` is an element with a null-namespace `style` attribute
/// (matching CSS `[style]` and standard HTML/SVG inline styles).
#[inline(always)]
pub(crate) fn node_has_inline_style(node: &Node) -> bool {
    match &node.data {
        NodeData::Element { attrs, .. } => {
            !attrs.is_empty()
                && attrs.iter().any(|a| {
                    a.name.local == diting_html5ever::local_name!("style") && a.name.ns.is_empty()
                })
        }
        _ => false,
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct AncestorInfo {
    pub(crate) root: NodeId,
    pub(crate) connected: bool,
    pub(crate) inside_style: bool,
    pub(crate) crossed_shadow: bool,
}

/// Single ancestor walk from `node` up to the root (crossing `ShadowRoot -> host`
/// edges), backed by `DomFastAux`'s zero-TLS 8-slot `ParentRootCache`.
/// Reports the shadow-including root, whether `node` is connected to
/// `inner.document`, whether `node` itself or any ancestor is a `<style>`
/// element, and whether any `ShadowRoot -> host` boundary was crossed.
#[inline]
pub(crate) fn ancestor_info_inner(inner: &DomTreeInner, node: NodeId) -> AncestorInfo {
    let doc = inner.document;
    if node == doc {
        return AncestorInfo {
            root: doc,
            connected: true,
            inside_style: false,
            crossed_shadow: false,
        };
    }
    let nodes = inner.nodes.as_slice();
    let Some(first_node) = nodes.get(node.index()).and_then(Option::as_ref) else {
        return AncestorInfo {
            root: node,
            connected: false,
            inside_style: false,
            crossed_shadow: false,
        };
    };
    let self_style = is_style_element(first_node);
    let Some(parent) = first_node.parent else {
        if !inner.shadow_roots.is_empty()
            && let Some(sr) = inner.shadow_roots.get(&node)
        {
            let (root, anc_style, _) =
                super::alloc_pool::parent_ancestor_info_cached(inner, sr.host);
            return AncestorInfo {
                root,
                connected: root == doc,
                inside_style: self_style || anc_style,
                crossed_shadow: true,
            };
        }
        return AncestorInfo {
            root: node,
            connected: false,
            inside_style: self_style,
            crossed_shadow: false,
        };
    };
    if parent == doc {
        return AncestorInfo {
            root: doc,
            connected: true,
            inside_style: self_style,
            crossed_shadow: false,
        };
    }
    let (root, anc_style, crossed_shadow) =
        super::alloc_pool::parent_ancestor_info_cached(inner, parent);
    AncestorInfo {
        root,
        connected: root == doc,
        inside_style: self_style || anc_style,
        crossed_shadow,
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct SubtreeStyleStats {
    pub(crate) inline_style_count: usize,
    pub(crate) stylesheet_elem_count: usize,
}

#[inline]
fn subtree_style_stats_walk<
    const HAS_SHADOW: bool,
    const COUNT_INLINE: bool,
    const COUNT_SS: bool,
    const STOP_ON_SS: bool,
>(
    inner: &DomTreeInner,
    root: NodeId,
) -> SubtreeStyleStats {
    let nodes = inner.nodes.as_slice();
    let Some(root_node) = nodes.get(root.index()).and_then(Option::as_ref) else {
        return SubtreeStyleStats::default();
    };
    let root_sr = if HAS_SHADOW {
        inner.shadow_roots_by_host.get(&root).copied()
    } else {
        None
    };
    let mut inline_style_count = 0usize;
    let mut stylesheet_elem_count = 0usize;
    if let NodeData::Element { name, attrs, .. } = &root_node.data {
        if COUNT_INLINE
            && !attrs.is_empty()
            && attrs.iter().any(|a| {
                a.name.local == diting_html5ever::local_name!("style") && a.name.ns.is_empty()
            })
        {
            inline_style_count += 1;
        }
        if COUNT_SS && local_is_stylesheet(&name.local) {
            stylesheet_elem_count += 1;
            if STOP_ON_SS {
                return SubtreeStyleStats {
                    inline_style_count,
                    stylesheet_elem_count,
                };
            }
        }
    }
    let mut stack_buf = [NodeId::new(0); 64];
    let mut sp = 0usize;
    let mut spill: Vec<NodeId> = Vec::new();
    let mut cur = match (root_node.first_child, root_sr) {
        (Some(fc), Some(sr)) => {
            stack_buf[0] = sr;
            sp = 1;
            fc
        }
        (Some(fc), None) => fc,
        (None, Some(sr)) => sr,
        (None, None) => {
            return SubtreeStyleStats {
                inline_style_count,
                stylesheet_elem_count,
            };
        }
    };
    let max_steps = nodes.len().saturating_add(16);
    let mut steps = 0usize;
    loop {
        steps += 1;
        if steps > max_steps {
            break;
        }
        if let Some(node) = nodes.get(cur.index()).and_then(Option::as_ref) {
            if let NodeData::Element { name, attrs, .. } = &node.data {
                if COUNT_INLINE
                    && !attrs.is_empty()
                    && attrs.iter().any(|a| {
                        a.name.local == diting_html5ever::local_name!("style")
                            && a.name.ns.is_empty()
                    })
                {
                    inline_style_count += 1;
                }
                if COUNT_SS && local_is_stylesheet(&name.local) {
                    stylesheet_elem_count += 1;
                    if STOP_ON_SS {
                        return SubtreeStyleStats {
                            inline_style_count,
                            stylesheet_elem_count,
                        };
                    }
                }
            }
            if HAS_SHADOW && let Some(&sr) = inner.shadow_roots_by_host.get(&cur) {
                if sp < stack_buf.len() {
                    stack_buf[sp] = sr;
                    sp += 1;
                } else {
                    spill.push(sr);
                }
            }
            let fc = node.first_child;
            let ns = node.next_sibling;
            if let Some(child) = fc {
                if let Some(sib) = ns {
                    if sp < stack_buf.len() {
                        stack_buf[sp] = sib;
                        sp += 1;
                    } else {
                        spill.push(sib);
                    }
                }
                cur = child;
                continue;
            }
            if let Some(sib) = ns {
                cur = sib;
                continue;
            }
        }
        if let Some(next) = spill.pop() {
            cur = next;
        } else if sp > 0 {
            sp -= 1;
            cur = stack_buf[sp];
        } else {
            break;
        }
    }
    SubtreeStyleStats {
        inline_style_count,
        stylesheet_elem_count,
    }
}

/// Count inline-`style` elements and `<style>`/`<link>` elements in `root`'s
/// subtree (including owned shadow trees, excluding inert `<template>` contents).
/// Uses a single-visit first-child/next-sibling walk with zero-alloc leaf fast path.
pub(crate) fn subtree_style_stats(inner: &DomTreeInner, root: NodeId) -> SubtreeStyleStats {
    if inner.shadow_roots_by_host.is_empty() {
        subtree_style_stats_walk::<false, true, true, false>(inner, root)
    } else {
        subtree_style_stats_walk::<true, true, true, false>(inner, root)
    }
}

/// Fast existence check for `<style>`/`<link>` elements in `root`'s subtree
/// (including owned shadow trees). Skips all `attrs` scans and returns `true`
/// immediately upon the first match.
#[inline]
pub(crate) fn subtree_has_stylesheet_elem(inner: &DomTreeInner, root: NodeId) -> bool {
    let stats = if inner.shadow_roots_by_host.is_empty() {
        subtree_style_stats_walk::<false, false, true, true>(inner, root)
    } else {
        subtree_style_stats_walk::<true, false, true, true>(inner, root)
    };
    stats.stylesheet_elem_count > 0
}

#[inline]
pub(crate) fn on_connected_subtree_attached(
    inner: &mut DomTreeInner,
    root: NodeId,
    parent_inside_style: bool,
) {
    let stats = subtree_style_stats(inner, root);
    inner.inline_style_count += stats.inline_style_count;
    inner.stylesheet_elem_count += stats.stylesheet_elem_count;
    if parent_inside_style || stats.stylesheet_elem_count > 0 {
        inner.stylesheet_epoch_gen = inner.stylesheet_epoch_gen.wrapping_add(1);
    }
}

#[inline]
pub(crate) fn on_connected_subtree_detached(
    inner: &mut DomTreeInner,
    root: NodeId,
    parent_inside_style: bool,
) {
    let need_inline = inner.inline_style_count > 0;
    let need_ss = inner.stylesheet_elem_count > 0;
    if !need_inline && !need_ss {
        if parent_inside_style {
            inner.stylesheet_epoch_gen = inner.stylesheet_epoch_gen.wrapping_add(1);
        }
        return;
    }
    let has_shadow = !inner.shadow_roots_by_host.is_empty();
    let stats = match (has_shadow, need_inline, need_ss) {
        (false, true, true) => subtree_style_stats_walk::<false, true, true, false>(inner, root),
        (false, true, false) => subtree_style_stats_walk::<false, true, false, false>(inner, root),
        (false, false, true) => subtree_style_stats_walk::<false, false, true, false>(inner, root),
        (true, true, true) => subtree_style_stats_walk::<true, true, true, false>(inner, root),
        (true, true, false) => subtree_style_stats_walk::<true, true, false, false>(inner, root),
        (true, false, true) => subtree_style_stats_walk::<true, false, true, false>(inner, root),
        _ => SubtreeStyleStats::default(),
    };
    inner.inline_style_count = inner
        .inline_style_count
        .saturating_sub(stats.inline_style_count);
    inner.stylesheet_elem_count = inner
        .stylesheet_elem_count
        .saturating_sub(stats.stylesheet_elem_count);
    if parent_inside_style || stats.stylesheet_elem_count > 0 {
        inner.stylesheet_epoch_gen = inner.stylesheet_epoch_gen.wrapping_add(1);
    }
}

#[cfg(test)]
mod tests {
    use diting_html5ever::{LocalName, QualName, local_name, ns};

    use crate::tree::Attribute;
    use crate::{DomTree, NodeData, NodeId, ShadowRootMode, parse_html};

    fn make_elem(tree: &DomTree, tag: &str, attrs: Vec<(&str, &str)>) -> NodeId {
        let converted = attrs
            .into_iter()
            .map(|(k, v)| Attribute {
                name: QualName::new(None, ns!(), LocalName::from(k)),
                value: v.to_string(),
            })
            .collect();
        tree.new_node(NodeData::Element {
            name: QualName::new(None, ns!(html), LocalName::from(tag)),
            attrs: converted,
            template_contents: None,
            mathml_annotation_xml_integration_point: false,
            live_value: None,
            live_checked: None,
            live_indeterminate: false,
        })
    }

    fn make_text(tree: &DomTree, text: &str) -> NodeId {
        tree.new_node(NodeData::Text {
            contents: text.to_string(),
        })
    }

    #[test]
    fn normal_div_span_text_mutations_do_not_bump_stylesheet_epoch() {
        let tree = parse_html(
            "<html><head><style>.a{color:red}</style></head><body><div id='root'>hi</div></body></html>",
        );
        let root = tree.get_element_by_id("root").unwrap();
        let e0 = tree.stylesheet_epoch();

        // Append/insert/detach ordinary elements and text nodes.
        let span = make_elem(&tree, "span", vec![("class", "badge")]);
        let txt = make_text(&tree, "hello");
        tree.append_child(span, txt);
        tree.append_child(root, span);
        assert_eq!(tree.stylesheet_epoch(), e0);

        let p = make_elem(&tree, "p", vec![("style", "color:blue")]);
        tree.insert_before(span, p);
        assert_eq!(tree.stylesheet_epoch(), e0);

        // Attribute writes on non-stylesheet elements.
        tree.set_attribute_noted(span, "class", "badge active");
        tree.set_attribute_noted(span, "style", "opacity: 0.5");
        assert_eq!(tree.stylesheet_epoch(), e0);

        // Text edits inside ordinary elements (even when a <style> exists elsewhere).
        tree.append_text(span, " world");
        tree.with_node_mut(txt, |n| {
            if let NodeData::Text { contents } = &mut n.data {
                *contents = "updated".to_string();
            }
        });
        tree.note_text_change(txt);
        assert_eq!(tree.stylesheet_epoch(), e0);

        // Removing ordinary elements leaves stylesheet_epoch unchanged.
        tree.remove_child(span);
        tree.remove(p);
        assert_eq!(tree.stylesheet_epoch(), e0);
    }

    #[test]
    fn stylesheet_mutations_bump_stylesheet_epoch() {
        let tree = parse_html("<html><head></head><body><div id='host'></div></body></html>");
        let head = tree.query_selector("head").unwrap().unwrap();
        let body = tree.query_selector("body").unwrap().unwrap();
        let e0 = tree.stylesheet_epoch();

        // Detached <style> creation & text edit do NOT bump connected epoch.
        let style = make_elem(&tree, "style", vec![]);
        let stxt = make_text(&tree, ".a { color: red; }");
        tree.append_child(style, stxt);
        assert_eq!(tree.stylesheet_epoch(), e0);

        // Appending <style> to connected tree bumps epoch.
        tree.append_child(head, style);
        let e1 = tree.stylesheet_epoch();
        assert!(e1 > e0);

        // Editing text inside connected <style> via with_node_mut (same byte length too!).
        tree.with_node_mut(stxt, |n| {
            if let NodeData::Text { contents } = &mut n.data {
                *contents = ".a { color: tan; }".to_string();
            }
        });
        let e2 = tree.stylesheet_epoch();
        assert!(e2 > e1);

        // Appending text via append_text into connected <style> bumps epoch.
        tree.append_text(style, " .b { opacity: 0; }");
        let e3 = tree.stylesheet_epoch();
        assert!(e3 > e2);

        // Appending a new text child into connected <style> bumps epoch.
        let stxt2 = make_text(&tree, " .c { opacity: 1; }");
        tree.append_child(style, stxt2);
        let e4 = tree.stylesheet_epoch();
        assert!(e4 > e3);

        // Removing text child from connected <style> bumps epoch.
        tree.remove_child(stxt2);
        let e5 = tree.stylesheet_epoch();
        assert!(e5 > e4);

        // Attribute write on connected <style> bumps epoch.
        tree.set_attribute_noted(style, "media", "screen");
        let e6 = tree.stylesheet_epoch();
        assert!(e6 > e5);

        // Removing connected <style> bumps epoch.
        tree.remove_child(style);
        let e7 = tree.stylesheet_epoch();
        assert!(e7 > e6);

        // Adding <link> and editing href/rel bumps epoch.
        let link = make_elem(
            &tree,
            "link",
            vec![("rel", "stylesheet"), ("href", "/a.css")],
        );
        tree.append_child(head, link);
        let e8 = tree.stylesheet_epoch();
        assert!(e8 > e7);

        tree.set_attribute_noted(link, "href", "/b.css");
        let e9 = tree.stylesheet_epoch();
        assert!(e9 > e8);

        tree.set_attribute_noted(link, "rel", "preload");
        let e10 = tree.stylesheet_epoch();
        assert!(e10 > e9);

        // Removing <link> bumps epoch.
        tree.detach(link);
        let e11 = tree.stylesheet_epoch();
        assert!(e11 > e10);

        // Inserting a subtree containing a nested <style> bumps epoch.
        let wrapper = make_elem(&tree, "div", vec![]);
        let inner = make_elem(&tree, "section", vec![]);
        let nested_style = make_elem(&tree, "style", vec![]);
        tree.append_child(inner, nested_style);
        tree.append_child(wrapper, inner);
        assert_eq!(tree.stylesheet_epoch(), e11); // still detached

        tree.append_child(body, wrapper);
        let e12 = tree.stylesheet_epoch();
        assert!(e12 > e11);

        // Removing the wrapper subtree containing <style> bumps epoch.
        tree.remove_child(wrapper);
        let e13 = tree.stylesheet_epoch();
        assert!(e13 > e12);

        // Shadow root containing <style> bumps epoch when inserted into connected host.
        let host = tree.get_element_by_id("host").unwrap();
        let sr = tree.attach_shadow_root(host, ShadowRootMode::Open).unwrap();
        let sr_style = make_elem(&tree, "style", vec![]);
        tree.append_child(sr, sr_style);
        let e14 = tree.stylesheet_epoch();
        assert!(e14 > e13);
    }

    #[test]
    fn has_inline_style_is_exact_across_all_mutation_paths() {
        // 1. parse_html without and with inline styles.
        let clean = parse_html("<html><body><div id='a'><span>hi</span></div></body></html>");
        assert!(!clean.has_inline_style());
        assert_eq!(clean.inline_style_count(), 0);

        let parsed = parse_html(
            "<html><body><div id='a' style='color:red'><span id='b' style='opacity:1'>x</span></div></body></html>",
        );
        assert!(parsed.has_inline_style());
        assert_eq!(parsed.inline_style_count(), 2);

        let a = parsed.get_element_by_id("a").unwrap();
        let b = parsed.get_element_by_id("b").unwrap();

        // 2. Updating an existing style attribute does NOT double-count.
        parsed.set_attribute_noted(a, "style", "color:blue");
        assert_eq!(parsed.inline_style_count(), 2);

        // 3. Removing style attribute via with_node_mut decrements exact count.
        parsed.with_node_mut(b, |n| {
            if let NodeData::Element { attrs, .. } = &mut n.data {
                attrs.retain(|at| !at.qualified_name_eq("style"));
            }
        });
        assert!(parsed.has_inline_style());
        assert_eq!(parsed.inline_style_count(), 1);

        // Removing an already-absent style attribute does NOT underflow.
        parsed.with_node_mut(b, |n| {
            if let NodeData::Element { attrs, .. } = &mut n.data {
                attrs.retain(|at| !at.qualified_name_eq("style"));
            }
        });
        assert!(parsed.has_inline_style());
        assert_eq!(parsed.inline_style_count(), 1);

        // 4. Detaching the last styled element drops count to 0; re-attaching restores 1.
        let body = parsed.query_selector("body").unwrap().unwrap();
        parsed.detach(a);
        assert!(!parsed.has_inline_style());
        assert_eq!(parsed.inline_style_count(), 0);

        // Modifying style on a detached element does NOT affect connected count.
        parsed.set_attribute_noted(b, "style", "margin:0");
        assert!(!parsed.has_inline_style());
        assert_eq!(parsed.inline_style_count(), 0);

        // Re-attaching subtree with 2 styled elements restores count = 2.
        parsed.append_child(body, a);
        assert!(parsed.has_inline_style());
        assert_eq!(parsed.inline_style_count(), 2);

        // 5. clone_node (detached) does not inflate connected count until attached.
        let cloned = parsed.clone_node(a, true).unwrap();
        assert_eq!(parsed.inline_style_count(), 2);
        parsed.insert_before(a, cloned);
        assert_eq!(parsed.inline_style_count(), 4);
        parsed.remove(cloned);
        assert_eq!(parsed.inline_style_count(), 2);
        parsed.remove_child(a);
        assert!(!parsed.has_inline_style());
        assert_eq!(parsed.inline_style_count(), 0);

        // 6. set_attribute_ns: null namespace counts, non-empty namespace does NOT.
        let plain = make_elem(&parsed, "div", vec![]);
        parsed.append_child(body, plain);
        assert!(!parsed.has_inline_style());

        parsed.set_attribute_ns_noted(plain, "http://example.com/ns", "x:style", "color:red");
        assert!(!parsed.has_inline_style());
        assert_eq!(parsed.inline_style_count(), 0);

        parsed.set_attribute_ns_noted(plain, "http://example.com/ns", "style", "color:red");
        assert!(!parsed.has_inline_style());
        assert_eq!(parsed.inline_style_count(), 0);

        parsed.set_attribute_ns_noted(plain, "", "style", "animation: spin 1s");
        assert!(parsed.has_inline_style());
        assert_eq!(parsed.inline_style_count(), 1);

        // Removing the namespaced attr leaves the null-ns style attr intact.
        parsed.with_node_mut(plain, |n| {
            n.remove_attribute_ns("http://example.com/ns", "style");
        });
        assert!(parsed.has_inline_style());
        assert_eq!(parsed.inline_style_count(), 1);

        // Removing the null-ns style attr drops count back to 0.
        parsed.with_node_mut(plain, |n| {
            n.remove_attribute_ns("", "style");
        });
        assert!(!parsed.has_inline_style());
        assert_eq!(parsed.inline_style_count(), 0);

        // 7. Inert <template> contents do NOT count; declarative shadow root DOES count.
        let tpl = parse_html(
            "<html><body><template><div style='color:red'>inert</div></template></body></html>",
        );
        assert!(!tpl.has_inline_style());
        assert_eq!(tpl.inline_style_count(), 0);

        let dsd = parse_html(
            "<html><body><div id='h'><template shadowrootmode='open'><span style='color:red'>hi</span></template></div></body></html>",
        );
        assert!(dsd.has_inline_style());
        assert_eq!(dsd.inline_style_count(), 1);
        let h = dsd.get_element_by_id("h").unwrap();
        dsd.detach(h);
        assert!(!dsd.has_inline_style());
        assert_eq!(dsd.inline_style_count(), 0);
        // Re-attaching the shadow host restores the shadow child's inline style count.
        let dsd_body = dsd.query_selector("body").unwrap().unwrap();
        dsd.append_child(dsd_body, h);
        assert!(dsd.has_inline_style());
        assert_eq!(dsd.inline_style_count(), 1);

        // Ensure local_name! import stays used for template sanity check.
        let _ = local_name!("style");
    }

    #[test]
    fn import_xml_and_direct_shadow_root_removal_stay_exact() {
        // 1. import_children_from (innerHTML path) updates both inline_style_count and stylesheet_epoch.
        let tree = parse_html("<html><body><div id='slot'></div></body></html>");
        let slot = tree.get_element_by_id("slot").unwrap();
        let e0 = tree.stylesheet_epoch();
        assert!(!tree.has_inline_style());

        let frag = crate::parse_fragment(
            "<style>.x{opacity:0}</style><span style='color:green'>ok</span>",
        );
        tree.import_children_from(slot, &frag, frag.fragment_root());
        let e1 = tree.stylesheet_epoch();
        assert!(e1 > e0, "importing a fragment with <style> bumps epoch");
        assert!(tree.has_inline_style());
        assert_eq!(tree.inline_style_count(), 1);

        // Clearing children (replaceChildren / innerHTML = '') resets exact count and bumps epoch.
        for child in tree.children(slot) {
            tree.detach(child);
        }
        assert!(tree.stylesheet_epoch() > e1);
        assert!(!tree.has_inline_style());
        assert_eq!(tree.inline_style_count(), 0);

        // 2. XML documents also track inline styles and <style> elements.
        let xml = crate::parse_xml(
            r#"<svg xmlns="http://www.w3.org/2000/svg"><style>rect{fill:red}</style><rect style="opacity:0.5"/></svg>"#,
        );
        assert!(xml.has_inline_style());
        assert_eq!(xml.inline_style_count(), 1);
        assert!(xml.stylesheet_epoch() > 0);

        // 3. Direct removal of a connected shadow root decrements counts and bumps epoch.
        let host_tree = parse_html("<html><body><div id='h'></div></body></html>");
        let host = host_tree.get_element_by_id("h").unwrap();
        let sr = host_tree
            .attach_shadow_root(host, ShadowRootMode::Open)
            .unwrap();
        let s_el = make_elem(&host_tree, "style", vec![]);
        let styled = make_elem(&host_tree, "span", vec![("style", "color:red")]);
        host_tree.append_child(sr, s_el);
        host_tree.append_child(sr, styled);
        let before_rm = host_tree.stylesheet_epoch();
        assert_eq!(host_tree.inline_style_count(), 1);
        host_tree.remove(sr);
        assert_eq!(host_tree.inline_style_count(), 0);
        assert!(!host_tree.has_inline_style());
        assert!(host_tree.stylesheet_epoch() > before_rm);

        // 4. Separate DomTree instances get distinct tree_ids.
        assert_ne!(tree.tree_id(), host_tree.tree_id());

        // 5. Detached subtree stylesheet existence fast path & connected detach skip when counts == 0.
        let det_root = make_elem(&tree, "section", vec![]);
        for _ in 0..80 {
            let li = make_elem(&tree, "li", vec![("class", "item")]);
            tree.append_child(det_root, li);
        }
        assert!(!super::subtree_has_stylesheet_elem(
            &tree.inner.borrow(),
            det_root
        ));
        let deep_style = make_elem(&tree, "style", vec![]);
        let last_li = tree.children(det_root).pop().unwrap();
        tree.append_child(last_li, deep_style);
        assert!(super::subtree_has_stylesheet_elem(
            &tree.inner.borrow(),
            det_root
        ));
    }

    #[test]
    fn wave22d_ancestor_info_cache_parity_across_siblings_style_and_shadow_churn() {
        // Deep Complex-DOM-like chain where consecutive siblings share a parent.
        let tree = parse_html(
            "<html><body><div class='a'><div class='b'><div class='c'><ul id='u'></ul></div></div></div></body></html>",
        );
        let ul = tree.get_element_by_id("u").unwrap();
        let mut items = Vec::new();
        for _ in 0..32 {
            let li = make_elem(&tree, "li", vec![("class", "item")]);
            let txt = make_text(&tree, "row");
            tree.append_child(li, txt);
            tree.append_child(ul, li);
            items.push((li, txt));
        }
        // Consecutive sibling queries must hit the thread-local ancestor cache and stay exact.
        let anc_of = |n: NodeId| {
            let a = super::ancestor_info_inner(&tree.inner.borrow(), n);
            (a.connected, a.inside_style, a.crossed_shadow)
        };
        for &(li, txt) in &items {
            assert_eq!(anc_of(li), (true, false, false));
            assert_eq!(anc_of(txt), (true, false, false));
        }
        // Detaching `ul` bumps `link_topo_gen` and invalidates cached `(true, false, false)`.
        let body = tree.query_selector("body").unwrap().unwrap();
        tree.detach(ul);
        for &(li, txt) in &items[..4] {
            assert_eq!(anc_of(li), (false, false, false));
            assert_eq!(anc_of(txt), (false, false, false));
        }
        // Re-attaching under a mixed-case `<STYLE>` element flips `inside_style` to true.
        let upper_style = make_elem(&tree, "STYLE", vec![]);
        tree.append_child(body, upper_style);
        tree.append_child(upper_style, ul);
        assert_eq!(anc_of(items[0].0), (true, true, false));
        assert_eq!(anc_of(items[0].1), (true, true, false));
        // Moving `ul` into a ShadowRoot on a detached host -> disconnected & crossed_shadow,
        // then connecting host -> connected & crossed_shadow.
        let host = make_elem(&tree, "div", vec![]);
        let sr = tree.attach_shadow_root(host, ShadowRootMode::Open).unwrap();
        tree.append_child(sr, ul);
        assert_eq!(anc_of(items[0].0), (false, false, true));
        tree.append_child(body, host);
        assert_eq!(anc_of(items[0].0), (true, false, true));
        assert_eq!(anc_of(items[1].1), (true, false, true));
    }
}
