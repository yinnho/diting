use std::borrow::Cow;
use std::cell::Ref;
use std::fmt;

use diting_html5ever::tendril::StrTendril;
use diting_html5ever::tree_builder::{ElemName, ElementFlags, NodeOrText, QuirksMode, TreeSink};
use diting_html5ever::{
    Attribute as HtmlAttribute, LocalName, Namespace, QualName, local_name, ns,
};

use crate::tree::{Attribute, DomTree, NodeData, NodeId, ShadowRootFlags, ShadowRootMode};

pub struct DitingElemName<'a>(Ref<'a, QualName>);

impl<'a> fmt::Debug for DitingElemName<'a> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}", *self.0)
    }
}

impl<'a> ElemName for DitingElemName<'a> {
    fn ns(&self) -> &Namespace {
        &self.0.ns
    }

    fn local_name(&self) -> &LocalName {
        &self.0.local
    }
}

impl TreeSink for DomTree {
    type Handle = NodeId;
    type Output = Self;
    type ElemName<'a> = DitingElemName<'a>;

    fn finish(self) -> Self::Output {
        self
    }

    fn parse_error(&self, _msg: Cow<'static, str>) {}

    fn get_document(&self) -> NodeId {
        self.document()
    }

    fn elem_name<'a>(&'a self, target: &'a NodeId) -> DitingElemName<'a> {
        let borrow = self.borrow_inner();
        let idx = target.index();
        DitingElemName(Ref::map(borrow, |inner| {
            let node = inner
                .nodes
                .get(idx)
                .and_then(|n| n.as_ref())
                .expect("elem_name called on invalid node");
            match &node.data {
                NodeData::Element { name, .. } => name,
                _ => panic!("elem_name called on non-element"),
            }
        }))
    }

    fn create_element(
        &self,
        name: QualName,
        attrs: Vec<HtmlAttribute>,
        flags: ElementFlags,
    ) -> NodeId {
        let converted_attrs: Vec<Attribute> = attrs
            .into_iter()
            .map(|mut a| {
                // html5ever's `adjust_foreign_attributes` assigns
                // `prefix: Some("")` to unprefixed `xmlns` on foreign
                // elements (<svg xmlns="…">). Per WHATWG DOM, an empty
                // prefix means "no prefix" (`None`); keeping `Some("")`
                // caused serializers and attribute_names to emit `:xmlns`.
                if a.name.prefix.as_deref() == Some("") {
                    a.name.prefix = None;
                }
                Attribute {
                    name: a.name,
                    value: a.value.to_string(),
                }
            })
            .collect();

        let id = self.new_node(NodeData::Element {
            name: name.clone(),
            attrs: converted_attrs,
            template_contents: None,
            mathml_annotation_xml_integration_point: flags.mathml_annotation_xml_integration_point,
            live_value: None,
            live_checked: None,
            live_indeterminate: false,
        });

        if flags.template {
            let template_doc = self.new_node(NodeData::DocumentFragment);
            self.set_template_contents(id, template_doc);
        }

        id
    }

    fn create_comment(&self, text: StrTendril) -> NodeId {
        self.new_node(NodeData::Comment {
            contents: text.to_string(),
        })
    }

    fn create_pi(&self, target: StrTendril, data: StrTendril) -> NodeId {
        self.new_node(NodeData::ProcessingInstruction {
            target: target.to_string(),
            data: data.to_string(),
        })
    }

    fn append(&self, parent: &NodeId, child: NodeOrText<NodeId>) {
        match child {
            NodeOrText::AppendNode(node_id) => {
                self.inc_parser_reparent();
                self.append_child(*parent, node_id);
                self.dec_parser_reparent();
            }
            NodeOrText::AppendText(text) => {
                self.append_text(*parent, &text);
            }
        }
    }

    fn append_based_on_parent_node(
        &self,
        element: &NodeId,
        prev_element: &NodeId,
        child: NodeOrText<NodeId>,
    ) {
        let has_parent = self
            .with_node(*element, |n| n.parent.is_some())
            .unwrap_or(false);
        if has_parent {
            self.append_before_sibling(element, child);
        } else {
            self.append(prev_element, child);
        }
    }

    fn append_doctype_to_document(
        &self,
        name: StrTendril,
        public_id: StrTendril,
        system_id: StrTendril,
    ) {
        let doctype = self.new_node(NodeData::Doctype {
            name: name.to_string(),
            public_id: public_id.to_string(),
            system_id: system_id.to_string(),
        });
        let doc = self.document();
        self.append_child(doc, doctype);
    }

    fn add_attrs_if_missing(&self, target: &NodeId, attrs: Vec<HtmlAttribute>) {
        self.with_node_mut(*target, |node| {
            if let NodeData::Element {
                attrs: existing, ..
            } = &mut node.data
            {
                for attr in attrs {
                    let dominated = existing.iter().any(|a| a.name == attr.name);
                    if !dominated {
                        existing.push(Attribute {
                            name: attr.name,
                            value: attr.value.to_string(),
                        });
                    }
                }
            }
        });
    }

    fn associate_with_form(
        &self,
        target: &NodeId,
        form: &NodeId,
        nodes: (&NodeId, Option<&NodeId>),
    ) {
        let intended = match nodes.1 {
            Some(alt)
                if self
                    .with_node(*nodes.0, |n| n.parent.is_none())
                    .unwrap_or(false) =>
            {
                *alt
            }
            _ => *nodes.0,
        };
        if self.same_home_subtree(intended, *form) {
            self.set_parser_form_owner(*target, *form);
        }
    }

    fn remove_from_parent(&self, target: &NodeId) {
        self.inc_parser_reparent();
        self.detach(*target);
        self.dec_parser_reparent();
    }

    fn reparent_children(&self, node: &NodeId, new_parent: &NodeId) {
        let children = self.children(*node);
        self.inc_parser_reparent();
        for child_id in children {
            self.append_child(*new_parent, child_id);
        }
        self.dec_parser_reparent();
    }

    fn append_before_sibling(&self, sibling: &NodeId, child: NodeOrText<NodeId>) {
        match child {
            NodeOrText::AppendNode(node_id) => {
                self.inc_parser_reparent();
                self.insert_before(*sibling, node_id);
                self.dec_parser_reparent();
            }
            NodeOrText::AppendText(text) => {
                let prev_text_id = {
                    let node = self.get_node(*sibling);
                    node.and_then(|n| n.prev_sibling).and_then(|prev_id| {
                        let prev = self.get_node(prev_id);
                        prev.and_then(|p| if p.is_text() { Some(prev_id) } else { None })
                    })
                };

                if let Some(prev_text_id) = prev_text_id {
                    self.with_node_mut(prev_text_id, |node| {
                        if let NodeData::Text { contents } = &mut node.data {
                            contents.push_str(&text);
                        }
                    });
                    return;
                }

                let text_id = self.new_node(NodeData::Text {
                    contents: text.to_string(),
                });
                self.insert_before(*sibling, text_id);
            }
        }
    }

    fn get_template_contents(&self, target: &NodeId) -> NodeId {
        self.with_node(*target, |n| match &n.data {
            NodeData::Element {
                template_contents, ..
            } => *template_contents,
            _ => None,
        })
        .flatten()
        .expect("get_template_contents called on non-template element")
    }

    fn allow_declarative_shadow_roots(&self, _intended_parent: &NodeId) -> bool {
        // html5ever 0.29.1's declarative-shadow path is a skeleton that
        // cannot be completed sink-side: on success nothing routes the
        // template's children into the shadow root, and closed mode is
        // never even detected (a "close" typo in its tree builder). Refuse
        // here so the template parses normally — content properly
        // contained in `template_contents` — and the post-parse walk
        // (`upgrade_declarative_shadow_roots`) performs the upgrade.
        false
    }

    fn same_node(&self, x: &NodeId, y: &NodeId) -> bool {
        x == y
    }

    fn set_quirks_mode(&self, mode: QuirksMode) {
        // Only full quirks mode makes CSS class/id selectors case-insensitive;
        // limited-quirks behaves like no-quirks for selector matching.
        self.set_quirks(mode == QuirksMode::Quirks);
    }

    fn mark_script_already_started(&self, node: &NodeId) {
        DomTree::mark_script_already_started(self, *node);
    }

    fn is_mathml_annotation_xml_integration_point(&self, target: &NodeId) -> bool {
        self.with_node(*target, |n| match &n.data {
            NodeData::Element {
                mathml_annotation_xml_integration_point,
                ..
            } => *mathml_annotation_xml_integration_point,
            _ => false,
        })
        .unwrap_or(false)
    }
}

pub fn parse_html(html: &str) -> DomTree {
    parse_html_with_options(html, true, true)
}

pub fn parse_html_with_options(
    html: &str,
    scripting_enabled: bool,
    allow_declarative_shadow_roots: bool,
) -> DomTree {
    use diting_html5ever::tendril::TendrilSink;
    use diting_html5ever::tokenizer::TokenizerOpts;
    use diting_html5ever::tree_builder::TreeBuilderOpts;
    use diting_html5ever::{ParseOpts, parse_document};

    let tree = DomTree::new();
    tree.set_scripting_enabled(scripting_enabled);
    let opts = ParseOpts {
        tokenizer: TokenizerOpts {
            discard_bom: false,
            ..Default::default()
        },
        tree_builder: TreeBuilderOpts {
            scripting_enabled,
            ..Default::default()
        },
    };
    let tree = parse_document(tree, opts).from_utf8().one(html.as_bytes());
    if allow_declarative_shadow_roots {
        upgrade_declarative_shadow_roots(&tree, tree.document());
    }
    tree
}

pub fn parse_fragment(html: &str) -> DomTree {
    let context_name = QualName::new(None, ns!(html), local_name!("body"));
    parse_fragment_with_context(html, context_name)
}

pub fn parse_fragment_without_dsd(html: &str) -> DomTree {
    let context_name = QualName::new(None, ns!(html), local_name!("body"));
    parse_fragment_with_options(html, context_name, true, false)
}

/// Parse an HTML fragment in the `<template>` insertion mode (HTML §13.2.6.4.18)
/// so bare table/select elements (`<thead>`, `<tr>`, `<th>`, `<td>`, `<option>`)
/// are preserved as children of `template.content` rather than stripped by `<body>`.
pub fn parse_template_fragment(html: &str) -> DomTree {
    let context_name = QualName::new(None, ns!(html), local_name!("template"));
    parse_fragment_with_context(html, context_name)
}

pub fn parse_template_fragment_without_dsd(html: &str) -> DomTree {
    let context_name = QualName::new(None, ns!(html), local_name!("template"));
    parse_fragment_with_options(html, context_name, true, false)
}

/// Parse a fragment using the actual insertion element as html5ever's
/// context. Table/select content (`<tr>`, `<td>`, `<option>`…) only survives
/// parsing inside its proper ancestor context; a fixed `<body>` context drops
/// it. Parsing in an `<html>` context runs the "before head" insertion mode
/// and synthesizes both `<head>` and `<body>` (see `DomTree::fragment_root`).
pub fn parse_fragment_with_context(html: &str, context_name: QualName) -> DomTree {
    parse_fragment_with_options(html, context_name, true, true)
}

pub fn parse_fragment_without_dsd_with_context(html: &str, context_name: QualName) -> DomTree {
    parse_fragment_with_options(html, context_name, true, false)
}

pub fn parse_fragment_with_options(
    html: &str,
    context_name: QualName,
    scripting_enabled: bool,
    allow_declarative_shadow_roots: bool,
) -> DomTree {
    use diting_html5ever::tendril::TendrilSink;
    use diting_html5ever::tokenizer::TokenizerOpts;
    use diting_html5ever::tree_builder::TreeBuilderOpts;
    use diting_html5ever::{ParseOpts, parse_fragment};

    let tree = DomTree::new();
    tree.set_fragment_parse(true);
    tree.set_scripting_enabled(scripting_enabled);
    let opts = ParseOpts {
        tokenizer: TokenizerOpts {
            discard_bom: false,
            ..Default::default()
        },
        tree_builder: TreeBuilderOpts {
            scripting_enabled,
            ..Default::default()
        },
    };
    let tree = parse_fragment(tree, opts, context_name, vec![], true)
        .from_utf8()
        .one(html.as_bytes());
    if allow_declarative_shadow_roots {
        upgrade_declarative_shadow_roots(&tree, tree.document());
    }
    tree
}

/// Upgrade `<template shadowrootmode>` declarations into native shadow
/// roots (#87, the blitz#923 class). Runs after every parse that permits
/// declarative shadow roots: for each template whose `shadowrootmode` names
/// a real mode on a valid shadow host element, attach its `template_contents`
/// fragment to the parent element as a shadow root and drop the now-empty
/// template shell.
fn upgrade_declarative_shadow_roots(tree: &DomTree, scope: NodeId) {
    let mut stack = vec![scope];
    while let Some(node) = stack.pop() {
        for child in tree.children(node) {
            let declarative = tree.with_node(child, |n| {
                let NodeData::Element {
                    name,
                    attrs,
                    template_contents,
                    ..
                } = &n.data
                else {
                    return None;
                };
                if name.ns != ns!(html) || name.local != local_name!("template") {
                    return None;
                }
                let mode_val = attrs
                    .iter()
                    .find(|a| a.name.local == local_name!("shadowrootmode"))?
                    .value
                    .as_str();
                let mode = if mode_val.eq_ignore_ascii_case("open") {
                    ShadowRootMode::Open
                } else if mode_val.eq_ignore_ascii_case("closed") {
                    ShadowRootMode::Closed
                } else {
                    return None;
                };
                let flags = ShadowRootFlags {
                    delegates_focus: attrs.iter().any(|a| {
                        a.name
                            .local
                            .as_str()
                            .eq_ignore_ascii_case("shadowrootdelegatesfocus")
                    }),
                    clonable: attrs.iter().any(|a| {
                        a.name
                            .local
                            .as_str()
                            .eq_ignore_ascii_case("shadowrootclonable")
                    }),
                    serializable: attrs.iter().any(|a| {
                        a.name
                            .local
                            .as_str()
                            .eq_ignore_ascii_case("shadowrootserializable")
                    }),
                    manual_slots: attrs.iter().any(|a| {
                        a.name
                            .local
                            .as_str()
                            .eq_ignore_ascii_case("shadowrootslotassignment")
                            && a.value.eq_ignore_ascii_case("manual")
                    }),
                };
                Some((mode, flags, n.parent, *template_contents))
            });
            if let Some((mode, flags, Some(host), Some(contents))) = declarative.flatten()
                && tree.is_valid_shadow_host_element(host)
                && tree.attach_shadow_root_node(host, contents, mode).is_ok()
            {
                tree.take_template_contents_ownership(child);
                tree.set_shadow_root_flags(contents, flags);
                tree.remove(child);
                stack.push(contents);
                continue;
            }
            stack.push(child);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_simple_html() {
        let tree = parse_html("<html><head></head><body><h1>Hello</h1></body></html>");
        assert!(tree.len() > 3);
        let text = tree.text_content(tree.document());
        assert!(text.contains("Hello"));
    }

    #[test]
    fn test_parse_with_attributes() {
        let tree = parse_html(r#"<div id="main" class="container">Text</div>"#);
        let main = tree.get_element_by_id("main");
        assert!(main.is_some());
        let node = tree.get_node(main.unwrap()).unwrap();
        assert_eq!(node.get_attribute("class"), Some("container"));
    }

    #[test]
    fn test_parse_nested_structure() {
        let tree = parse_html(
            r#"<html><body>
                <div id="outer">
                    <p id="para">Hello <strong>World</strong></p>
                    <ul>
                        <li>Item 1</li>
                        <li>Item 2</li>
                    </ul>
                </div>
            </body></html>"#,
        );

        let outer = tree.get_element_by_id("outer").unwrap();
        let text = tree.text_content(outer);
        assert!(text.contains("Hello"));
        assert!(text.contains("World"));
        assert!(text.contains("Item 1"));
        assert!(text.contains("Item 2"));
    }

    #[test]
    fn test_parse_malformed_html() {
        let tree = parse_html("<div><p>Unclosed paragraph<p>Another<div>Nested wrong</div>");
        assert!(tree.len() > 3);
        let text = tree.text_content(tree.document());
        assert!(text.contains("Unclosed paragraph"));
        assert!(text.contains("Another"));
    }

    #[test]
    fn test_parse_doctype() {
        let tree = parse_html("<!DOCTYPE html><html><body>Hello</body></html>");
        let first_child = tree.children(tree.document())[0];
        let node = tree.get_node(first_child).unwrap();
        assert!(matches!(node.data, NodeData::Doctype { .. }));
    }

    #[test]
    fn test_parse_fragment() {
        let tree = parse_fragment("<p>Hello</p><p>World</p>");
        let text = tree.text_content(tree.document());
        assert!(text.contains("Hello"));
        assert!(text.contains("World"));
    }

    fn tag_of(tree: &DomTree, id: NodeId) -> String {
        tree.with_node(id, |n| match &n.data {
            NodeData::Element { name, .. } => name.local.to_string(),
            _ => String::new(),
        })
        .unwrap_or_default()
    }

    #[test]
    fn declarative_shadow_open_moves_content_into_shadow_root() {
        let tree = parse_html(
            r#"<body><div id="host"><template shadowrootmode="open"><span>inner</span></template></div></body>"#,
        );
        let host = tree.get_element_by_id("host").unwrap();
        // The shell is gone: the host's light tree is empty.
        assert!(tree.children(host).is_empty());
        let root = tree.shadow_root(host).expect("shadow root attached");
        assert_eq!(
            tree.shadow_root_info(root).unwrap().mode,
            ShadowRootMode::Open
        );
        let kids = tree.children(root);
        assert_eq!(kids.len(), 1);
        assert_eq!(tag_of(&tree, kids[0]), "span");
        assert_eq!(tree.text_content(kids[0]), "inner");
    }

    #[test]
    fn declarative_shadow_closed_mode() {
        // Closed mode is the one html5ever's own detector cannot see (its
        // "close" typo) — the fixup must catch it regardless.
        let tree = parse_html(
            r#"<body><div id="h"><template shadowrootmode="closed"><p>x</p></template></div></body>"#,
        );
        let host = tree.get_element_by_id("h").unwrap();
        assert!(tree.children(host).is_empty());
        let root = tree.shadow_root(host).expect("closed root attached");
        assert_eq!(
            tree.shadow_root_info(root).unwrap().mode,
            ShadowRootMode::Closed
        );
        assert_eq!(tree.text_content(root), "x");
    }

    #[test]
    fn declarative_shadow_invalid_mode_stays_inert() {
        let tree = parse_html(
            r#"<body><div id="h"><template shadowrootmode="oopen"><span>no</span></template></div></body>"#,
        );
        let host = tree.get_element_by_id("h").unwrap();
        assert!(tree.shadow_root(host).is_none());
        let kids = tree.children(host);
        assert_eq!(kids.len(), 1);
        assert_eq!(tag_of(&tree, kids[0]), "template");
        // Inert means invisible: the text stays in the contents fragment,
        // out of the light DOM a render walk (or textContent) would see.
        assert_eq!(tree.text_content(host), "");
    }

    #[test]
    fn declarative_shadow_nested_inside_shadow_content() {
        let tree = parse_html(
            r#"<body><div id="outer"><template shadowrootmode="open"><section><template shadowrootmode="closed"><b>deep</b></template></section></template></div></body>"#,
        );
        let outer = tree.get_element_by_id("outer").unwrap();
        let outer_root = tree.shadow_root(outer).expect("outer root");
        let kids = tree.children(outer_root);
        assert_eq!(tag_of(&tree, kids[0]), "section");
        let inner_root = tree.shadow_root(kids[0]).expect("nested root");
        assert_eq!(
            tree.shadow_root_info(inner_root).unwrap().mode,
            ShadowRootMode::Closed
        );
        assert_eq!(tree.text_content(inner_root), "deep");
    }

    #[test]
    fn declarative_shadow_fragment_parse() {
        let tree = parse_fragment(
            r#"<div id="f"><template shadowrootmode="open"><span>frag</span></template></div>"#,
        );
        let host = tree.get_element_by_id("f").unwrap();
        assert!(tree.children(host).is_empty());
        let root = tree.shadow_root(host).expect("fragment shadow root");
        assert_eq!(tree.text_content(root), "frag");
    }

    #[test]
    fn lit_bogus_comment_stays_comment_while_closed_pi_becomes_pi() {
        let tree = parse_fragment(
            r#"<div id="w"><code><?lit $123$></code><?xml-stylesheet href="a.css"?></div>"#,
        );
        let code = tree
            .query_selector("code")
            .expect("selector")
            .expect("code element");
        let child = tree.children(code)[0];
        let child_data = &tree.get_node(child).expect("child node").data;
        assert!(
            matches!(child_data, NodeData::Comment { contents } if contents == "?lit $123$"),
            "Lit marker without trailing `?` must remain Comment, got {:?}",
            child_data
        );
        let wrap = tree.get_element_by_id("w").expect("wrap");
        let has_pi = tree.children(wrap).iter().any(|&id| {
            matches!(
                &tree.get_node(id).expect("wrap child").data,
                NodeData::ProcessingInstruction { target, data }
                    if target == "xml-stylesheet" && data == "href=\"a.css\""
            )
        });
        assert!(
            has_pi,
            "closed <?target data?> must remain ProcessingInstruction"
        );
    }
}
