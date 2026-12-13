use crate::tree::{DomTree, NodeData, NodeId, ShadowRootMode};

struct ShadowSerializeOpts<'a> {
    serializable: bool,
    explicit: &'a [NodeId],
}

// A unit of pending serialization work. Held on an explicit heap stack instead
// of the call stack so a deeply nested tree cannot overflow the thread stack and
// abort the process. `descendants()` is iterative + capped for the same reason;
// the serializer must be too.
enum SerializeWork {
    // Serialize this node; `include_self` mirrors the old recursive param.
    Node(NodeId, bool),
    // Emit a declarative `<template shadowrootmode=...>` opening tag for `root`.
    OpenShadowTemplate(NodeId),
    // Emit a previously-opened element's closing tag, after its children.
    CloseTag(String),
}

impl DomTree {
    pub fn outer_html(&self, node_id: NodeId) -> String {
        let mut buf = String::new();
        self.serialize_worklist(vec![SerializeWork::Node(node_id, true)], None, &mut buf);
        buf
    }

    pub fn inner_html(&self, node_id: NodeId) -> String {
        let mut buf = String::new();
        self.serialize_worklist(
            self.child_work(self.content_source(node_id)),
            None,
            &mut buf,
        );
        buf
    }

    /// WHATWG HTML `Element.prototype.getHTML` / `ShadowRoot.prototype.getHTML`
    /// serialization, mirroring Moli's `HtmlEscapingWriter::shadow_template_start`.
    pub fn get_html(
        &self,
        node_id: NodeId,
        serializable_shadow_roots: bool,
        explicit_shadow_roots: &[NodeId],
    ) -> String {
        let mut buf = String::new();
        let opts = ShadowSerializeOpts {
            serializable: serializable_shadow_roots,
            explicit: explicit_shadow_roots,
        };
        let mut initial = self.child_work(self.content_source(node_id));
        if !self.is_shadow_root(node_id) {
            if let Some(sr) = self.shadow_root_to_serialize(node_id, Some(&opts)) {
                initial.push(SerializeWork::CloseTag("template".to_string()));
                initial.extend(self.child_work(sr));
                initial.push(SerializeWork::OpenShadowTemplate(sr));
            }
        }
        self.serialize_worklist(initial, Some(&opts), &mut buf);
        buf
    }

    fn shadow_root_to_serialize(
        &self,
        host: NodeId,
        opts: Option<&ShadowSerializeOpts<'_>>,
    ) -> Option<NodeId> {
        let opts = opts?;
        let sr = self.shadow_root(host)?;
        let flags = self.shadow_root_flags(sr);
        ((opts.serializable && flags.serializable) || opts.explicit.contains(&sr)).then_some(sr)
    }

    // The node whose children represent `node_id`'s markup. For a <template>
    // that is its contents document, since the parser puts template children
    // there rather than under the element; for everything else it is the node
    // itself.
    fn content_source(&self, node_id: NodeId) -> NodeId {
        self.with_node(node_id, |n| match &n.data {
            NodeData::Element {
                template_contents: Some(contents),
                ..
            } => Some(*contents),
            _ => None,
        })
        .flatten()
        .unwrap_or(node_id)
    }

    // Children as work items in document order (top of the LIFO stack first).
    fn child_work(&self, node_id: NodeId) -> Vec<SerializeWork> {
        self.children(node_id)
            .into_iter()
            .rev()
            .map(|c| SerializeWork::Node(c, true))
            .collect()
    }

    fn serialize_worklist(
        &self,
        mut stack: Vec<SerializeWork>,
        shadow_opts: Option<&ShadowSerializeOpts<'_>>,
        buf: &mut String,
    ) {
        let scripting_enabled = self.is_scripting_enabled();
        let max_steps = self.node_slot_count().saturating_mul(3).saturating_add(16);
        let mut steps = 0usize;

        while let Some(work) = stack.pop() {
            steps += 1;
            if steps > max_steps {
                eprintln!("diting: serialize worklist cap hit - tree has a cycle");
                break;
            }

            let (node_id, include_self) = match work {
                SerializeWork::CloseTag(tag) => {
                    buf.push_str("</");
                    buf.push_str(&tag);
                    buf.push('>');
                    continue;
                }
                SerializeWork::OpenShadowTemplate(sr) => {
                    if let Some(info) = self.shadow_root_info(sr) {
                        let flags = self.shadow_root_flags(sr);
                        let mode_s = match info.mode {
                            ShadowRootMode::Open => "open",
                            ShadowRootMode::Closed => "closed",
                        };
                        buf.push_str("<template shadowrootmode=\"");
                        buf.push_str(mode_s);
                        buf.push('"');
                        if flags.delegates_focus {
                            buf.push_str(" shadowrootdelegatesfocus=\"\"");
                        }
                        if flags.serializable {
                            buf.push_str(" shadowrootserializable=\"\"");
                        }
                        if flags.manual_slots {
                            buf.push_str(" shadowrootslotassignment=\"manual\"");
                        }
                        if flags.clonable {
                            buf.push_str(" shadowrootclonable=\"\"");
                        }
                        buf.push('>');
                    }
                    continue;
                }
                SerializeWork::Node(node_id, include_self) => (node_id, include_self),
            };

            let node = match self.get_node(node_id) {
                Some(n) => n,
                None => continue,
            };

            match &node.data {
                // Fragments serialize like documents: children only, no
                // wrapper — innerHTML of a fragment is its content.
                NodeData::Document | NodeData::DocumentFragment => {
                    for w in self.child_work(node_id) {
                        stack.push(w);
                    }
                }
                NodeData::Doctype { name, .. } => {
                    buf.push_str("<!DOCTYPE ");
                    buf.push_str(name);
                    buf.push('>');
                }
                NodeData::Element {
                    name,
                    attrs,
                    template_contents,
                    ..
                } => {
                    let tag = name.local.as_str();
                    // The void-element rule only exists in HTML. An XML
                    // <img size="123">text</img> parses with a text child, and
                    // serializing it as self-closing dropped both the text and
                    // the closing tag (report 2026-09-15).
                    let html_ns = name.ns.as_str() == "http://www.w3.org/1999/xhtml";
                    if include_self {
                        buf.push('<');
                        buf.push_str(tag);
                        for attr in attrs {
                            buf.push(' ');
                            if let Some(prefix) = &attr.name.prefix {
                                if !prefix.is_empty() {
                                    buf.push_str(prefix);
                                    buf.push(':');
                                }
                            }
                            buf.push_str(attr.name.local.as_str());
                            buf.push_str("=\"");
                            escape_attr(&attr.value, buf);
                            buf.push('"');
                        }
                        buf.push('>');
                    }

                    if !html_ns || !is_void_element(tag) {
                        // Push the closing tag first so it pops after all the
                        // children we push next.
                        if include_self {
                            stack.push(SerializeWork::CloseTag(tag.to_string()));
                        }
                        // A <template> serializes its contents document, not its
                        // own (always empty) children.
                        let source = template_contents.unwrap_or(node_id);
                        for w in self.child_work(source) {
                            stack.push(w);
                        }
                        if let Some(sr) = self.shadow_root_to_serialize(node_id, shadow_opts) {
                            stack.push(SerializeWork::CloseTag("template".to_string()));
                            for w in self.child_work(sr) {
                                stack.push(w);
                            }
                            stack.push(SerializeWork::OpenShadowTemplate(sr));
                        }
                    }
                }
                NodeData::Text { contents } => {
                    let parent_is_raw = node
                        .parent
                        .and_then(|pid| {
                            self.with_node(pid, |p| {
                                p.as_element()
                                    .map(|name| {
                                        name.ns.as_str() == "http://www.w3.org/1999/xhtml"
                                            && is_raw_text_element(
                                                name.local.as_str(),
                                                scripting_enabled,
                                            )
                                    })
                                    .unwrap_or(false)
                            })
                        })
                        .unwrap_or(false);

                    if parent_is_raw {
                        buf.push_str(contents);
                    } else {
                        escape_text(contents, buf);
                    }
                }
                NodeData::Comment { contents } => {
                    buf.push_str("<!--");
                    // The HTML parser can never produce a comment that closes
                    // early, but script can via document.createComment(...). The
                    // tokenizer ends a comment on ANY of four sequences: "-->",
                    // "--!>", a leading ">", or a leading "->". Every one
                    // requires a ">". Emitting it verbatim would close the
                    // comment early and let the trailing text parse as live
                    // markup (mXSS). Entities are not decoded inside comments,
                    // so escaping every ">" to "&gt;" neutralizes all four forms
                    // at once and keeps the data as a single comment.
                    if contents.contains('>') {
                        buf.push_str(&contents.replace('>', "&gt;"));
                    } else {
                        buf.push_str(contents);
                    }
                    buf.push_str("-->");
                }
                NodeData::ProcessingInstruction { target, data } => {
                    buf.push_str("<?");
                    buf.push_str(target);
                    buf.push(' ');
                    buf.push_str(data);
                    buf.push('>');
                }
            }
        }
    }
}

pub(crate) fn escape_text(s: &str, buf: &mut String) {
    for c in s.chars() {
        match c {
            '&' => buf.push_str("&amp;"),
            '<' => buf.push_str("&lt;"),
            '>' => buf.push_str("&gt;"),
            '\u{00A0}' => buf.push_str("&nbsp;"),
            _ => buf.push(c),
        }
    }
}

pub(crate) fn escape_attr(s: &str, buf: &mut String) {
    for c in s.chars() {
        match c {
            '&' => buf.push_str("&amp;"),
            '"' => buf.push_str("&quot;"),
            '\u{00A0}' => buf.push_str("&nbsp;"),
            _ => buf.push(c),
        }
    }
}

pub(crate) fn is_void_element(tag: &str) -> bool {
    matches!(
        tag,
        "area"
            | "base"
            | "basefont"
            | "bgsound"
            | "br"
            | "col"
            | "embed"
            | "frame"
            | "hr"
            | "img"
            | "input"
            | "keygen"
            | "link"
            | "meta"
            | "param"
            | "source"
            | "track"
            | "wbr"
    )
}

pub(crate) fn is_raw_text_element(tag: &str, scripting_enabled: bool) -> bool {
    matches!(
        tag,
        "style" | "script" | "xmp" | "iframe" | "noembed" | "noframes" | "plaintext"
    ) || (tag == "noscript" && scripting_enabled)
}

#[cfg(test)]
mod tests {
    use crate::tree_sink::parse_html;

    #[test]
    fn test_outer_html() {
        let tree = parse_html(r#"<div id="test"><p>Hello</p></div>"#);
        let div = tree.get_element_by_id("test").unwrap();
        let html = tree.outer_html(div);
        assert!(html.contains(r#"<div id="test">"#));
        assert!(html.contains("<p>Hello</p>"));
        assert!(html.contains("</div>"));
    }

    #[test]
    fn test_inner_html() {
        let tree = parse_html(r#"<div id="test"><p>Hello</p><p>World</p></div>"#);
        let div = tree.get_element_by_id("test").unwrap();
        let html = tree.inner_html(div);
        assert!(html.contains("<p>Hello</p>"));
        assert!(html.contains("<p>World</p>"));
        assert!(!html.contains("<div"));
    }

    #[test]
    fn test_serialize_attributes() {
        let tree = parse_html(r#"<a href="https://example.com" class="link">Click</a>"#);
        let a = tree.query_selector("a").unwrap().unwrap();
        let html = tree.outer_html(a);
        assert!(html.contains("href=\"https://example.com\""));
        assert!(html.contains("class=\"link\""));
    }

    #[test]
    fn test_serialize_special_chars() {
        let tree = parse_html("<p>Hello &amp; World &lt;3</p>");
        let p = tree.query_selector("p").unwrap().unwrap();
        let html = tree.outer_html(p);
        assert!(html.contains("&amp;"));
        assert!(html.contains("&lt;"));
    }

    #[test]
    fn test_void_elements() {
        let tree = parse_html(r#"<img src="test.png"><br>"#);
        let img = tree.query_selector("img").unwrap().unwrap();
        let html = tree.outer_html(img);
        assert!(html.contains("<img"));
        assert!(!html.contains("</img>"));
    }

    #[test]
    fn test_xml_elements_keep_closing_tag_and_children() {
        use crate::tree::{Attribute, NodeData};
        use diting_html5ever::{LocalName, Namespace, QualName};

        // Report 2026-09-15: DOMParser XML `<img size="123">text</img>`
        // serialized as a self-closing HTML void element, dropping both the
        // text child and the closing tag. Void-element self-closing is an
        // HTML-only rule; a null-namespace (no xmlns) element must serialize
        // with its full content.
        let tree = parse_html(r#"<div id="host"></div>"#);
        let host = tree.get_element_by_id("host").unwrap();
        let img = tree.new_node(NodeData::Element {
            name: QualName::new(None, Namespace::from(""), LocalName::from("img")),
            attrs: vec![Attribute {
                name: QualName::new(None, Namespace::from(""), LocalName::from("size")),
                value: "123".into(),
            }],
            template_contents: None,
            mathml_annotation_xml_integration_point: false,
            live_value: None,
            live_checked: None,
            live_indeterminate: false,
        });
        let text = tree.new_node(NodeData::Text {
            contents: "text".into(),
        });
        tree.append_child(host, img);
        tree.append_child(img, text);

        let html = tree.outer_html(img);
        assert!(html.contains(r#"size="123""#), "attrs lost: {html}");
        assert!(
            html.contains(">text</img>"),
            "children/closing tag lost: {html}"
        );
    }

    #[test]
    fn comment_serialization_neutralizes_all_terminator_forms() {
        use crate::tree::NodeData;

        // A comment ends on any of "-->", "--!>", a leading ">", or a leading
        // "->". `document.createComment(...)` accepts arbitrary strings, so a
        // scripted comment can carry each closing form followed by a real tag.
        // Serializing must keep the payload inside a single comment; if it
        // closes early, the trailing "<img>" becomes live markup (mXSS).
        let payloads = [
            "><img src=x onerror=alert(1)>", // leading ">" abrupt-closes empty comment
            "-><img src=x>",                 // leading "->" abrupt-closes
            "a--!><img src=x>",              // internal "--!>" closes
            "a--><img src=x>",               // internal "-->" closes
        ];

        for payload in payloads {
            let tree = parse_html(r#"<div id="host"></div>"#);
            let host = tree.get_element_by_id("host").unwrap();
            let comment = tree.new_node(NodeData::Comment {
                contents: payload.to_string(),
            });
            tree.append_child(host, comment);

            let serialized = tree.outer_html(host);

            // Re-parsing the serialized markup must not surface an <img>: the
            // payload has to stay inside the comment.
            let reparsed = parse_html(&serialized);
            assert!(
                reparsed.query_selector("img").unwrap().is_none(),
                "payload {payload:?} escaped the comment; serialized = {serialized}"
            );
            // And the serialized comment data must carry no raw ">".
            let inner = &serialized[serialized.find("<!--").unwrap() + 4..];
            let inner = &inner[..inner.find("-->").unwrap()];
            assert!(
                !inner.contains('>'),
                "comment data still contains a raw '>': {serialized}"
            );
        }
    }

    #[test]
    fn template_serializes_contents_document() {
        // html5ever puts <template> children in a separate contents document,
        // not under the element. inner_html/outer_html must serialize those
        // contents, or every template silently loses its markup.
        let tree = parse_html(r#"<template id="t"><span>inside</span></template>"#);
        let t = tree.get_element_by_id("t").unwrap();
        assert_eq!(tree.inner_html(t), "<span>inside</span>");
        let outer = tree.outer_html(t);
        assert!(outer.contains("<span>inside</span>"), "outer = {outer}");
    }

    #[test]
    fn round18_textarea_title_escaped_noscript_literal_and_get_html_shadow_roots() {
        let tree = parse_html(
            "<!doctype html><html><head><title>a &amp; &lt;b&gt;</title></head>\
             <body>\
               <textarea id=\"ta\">&lt;/textarea&gt;&lt;img src=x&gt;\u{00A0}z</textarea>\
               <noscript id=\"ns\"><div>raw</div></noscript>\
               <button id=\"bad\"><template shadowrootmode=\"open\"><b>nope</b></template></button>\
               <div id=\"good\">\
                 <template shadowrootmode=\"open\" shadowrootserializable shadowrootclonable>\
                   <span>shadow &amp; text</span>\
                 </template>\
                 <em>light</em>\
               </div>\
             </body></html>",
        );
        let title = tree.query_selector("title").unwrap().unwrap();
        assert_eq!(tree.inner_html(title), "a &amp; &lt;b&gt;");

        let ta = tree.get_element_by_id("ta").unwrap();
        let ta_outer = tree.outer_html(ta);
        assert_eq!(
            ta_outer,
            "<textarea id=\"ta\">&lt;/textarea&gt;&lt;img src=x&gt;&nbsp;z</textarea>"
        );
        let reparsed = parse_html(&ta_outer);
        assert!(reparsed.query_selector("img").unwrap().is_none());

        let ns = tree.get_element_by_id("ns").unwrap();
        assert_eq!(tree.inner_html(ns), "<div>raw</div>");

        let ns_disabled = crate::tree_sink::parse_html_with_options(
            "<body><noscript id=\"ns\"><p id=\"p\">parsed</p></noscript></body>",
            false,
            false,
        );
        assert!(ns_disabled.get_element_by_id("p").is_some());

        // <button> is not a valid shadow host: declarative template stays inert.
        let bad = tree.get_element_by_id("bad").unwrap();
        assert!(tree.shadow_root(bad).is_none());
        assert_eq!(tree.children(bad).len(), 1);

        // Serializable + clonable declarative shadow root round-trips through get_html and clone_node.
        let good = tree.get_element_by_id("good").unwrap();
        assert_eq!(tree.inner_html(good), "<em>light</em>");
        let serialized_dsd = tree.get_html(good, true, &[]);
        assert_eq!(
            serialized_dsd,
            "<template shadowrootmode=\"open\" shadowrootserializable=\"\" shadowrootclonable=\"\"><span>shadow &amp; text</span></template><em>light</em>"
        );
        let cloned = tree.clone_node(good, true).unwrap();
        let cloned_sr = tree
            .shadow_root(cloned)
            .expect("clonable shadow root cloned");
        assert_eq!(tree.text_content(cloned_sr), "shadow & text");
    }
}
