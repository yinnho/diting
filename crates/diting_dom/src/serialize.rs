use std::collections::HashMap;

use crate::tree::{DomTree, NodeData, NodeId, ShadowRootMode};

const HTML_NS: &str = "http://www.w3.org/1999/xhtml";
const XML_NS: &str = "http://www.w3.org/XML/1998/namespace";
const XMLNS_NS: &str = "http://www.w3.org/2000/xmlns/";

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
    /// Single-source-of-truth XML serialization of `node_id` (shared by
    /// `XMLSerializer.prototype.serializeToString` and XML `outerHTML`).
    pub fn serialize_xml(&self, node_id: NodeId) -> String {
        let mut buf = String::new();
        let mut prefix_map: HashMap<Option<String>, Vec<String>> = HashMap::new();
        prefix_map.insert(Some(XML_NS.to_string()), vec!["xml".to_string()]);
        let mut prefix_index = 1u32;
        self.serialize_xml_node(node_id, None, &prefix_map, &mut prefix_index, &mut buf, 0);
        buf
    }

    pub fn outer_html(&self, node_id: NodeId) -> String {
        if self.is_xml_document() {
            return self.serialize_xml(node_id);
        }
        let mut buf = String::new();
        self.serialize_worklist(vec![SerializeWork::Node(node_id, true)], None, &mut buf);
        buf
    }

    pub fn inner_html(&self, node_id: NodeId) -> String {
        let mut buf = String::new();
        if self.is_xml_document() {
            let mut prefix_map: HashMap<Option<String>, Vec<String>> = HashMap::new();
            prefix_map.insert(Some(XML_NS.to_string()), vec!["xml".to_string()]);
            let mut prefix_index = 1u32;
            for child in self.children(self.content_source(node_id)) {
                self.serialize_xml_node(child, None, &prefix_map, &mut prefix_index, &mut buf, 0);
            }
            return buf;
        }
        self.serialize_worklist(
            self.child_work(self.content_source(node_id)),
            None,
            &mut buf,
        );
        buf
    }

    /// W3C DOM Parsing "require well-formed" XML serialization check.
    pub fn validate_xml_well_formed(
        &self,
        node_id: NodeId,
        children_only: bool,
    ) -> Result<(), &'static str> {
        fn is_xml_char(c: char) -> bool {
            let u = c as u32;
            u == 0x9
                || u == 0xA
                || u == 0xD
                || (0x20..=0xD7FF).contains(&u)
                || (0xE000..=0xFFFD).contains(&u)
                || (0x10000..=0x10FFFF).contains(&u)
        }
        fn is_valid_local(s: &str) -> bool {
            !s.is_empty()
                && !s.contains(':')
                && s.chars().all(is_xml_char)
                && !s.starts_with(|c: char| c.is_ascii_digit() || c == '-' || c == '.')
        }
        let mut stack: Vec<NodeId> = if children_only {
            self.children(self.content_source(node_id))
                .into_iter()
                .rev()
                .collect()
        } else {
            vec![node_id]
        };
        while let Some(id) = stack.pop() {
            let check = self.with_node(id, |node| -> Result<(), &'static str> {
                match &node.data {
                    NodeData::Element { name, attrs, .. } => {
                        if !is_valid_local(name.local.as_str()) {
                            return Err("Element localName is not a valid XML Name");
                        }
                        if name
                            .prefix
                            .as_ref()
                            .is_some_and(|p| p.as_str() == "xmlns" && &*name.ns != XMLNS_NS)
                        {
                            return Err("Element prefix 'xmlns' is reserved");
                        }
                        for a in attrs {
                            if !is_valid_local(a.name.local.as_str())
                                || !a.value.chars().all(is_xml_char)
                            {
                                return Err("Attribute is not XML well-formed");
                            }
                        }
                        Ok(())
                    }
                    NodeData::Text { contents: t } => {
                        if t.chars().all(is_xml_char) {
                            Ok(())
                        } else {
                            Err("Text contains invalid XML Char")
                        }
                    }
                    NodeData::Comment { contents: c } => {
                        if !c.chars().all(is_xml_char) || c.contains("--") || c.ends_with('-') {
                            Err("Comment is not XML well-formed")
                        } else {
                            Ok(())
                        }
                    }
                    NodeData::ProcessingInstruction { target, data } => {
                        if !is_valid_local(target)
                            || target.eq_ignore_ascii_case("xml")
                            || !data.chars().all(is_xml_char)
                            || data.contains("?>")
                        {
                            Err("ProcessingInstruction is not XML well-formed")
                        } else {
                            Ok(())
                        }
                    }
                    _ => Ok(()),
                }
            });
            if let Some(Err(e)) = check {
                return Err(e);
            }
            for ch in self.children(id).into_iter().rev() {
                stack.push(ch);
            }
        }
        Ok(())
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
                let _ = std::io::Write::write_all(
                    &mut std::io::stderr(),
                    b"diting: serialize worklist cap hit - tree has a cycle\n",
                );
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
                    if self.parent_is_raw_text(node.parent, scripting_enabled) {
                        buf.push_str(contents);
                    } else {
                        escape_text(contents, buf);
                    }
                }
                NodeData::Comment { contents } => {
                    // WHATWG HTML §13.3: HTML fragment serialization emits
                    // comment data verbatim between `<!--` and `-->`.
                    buf.push_str("<!--");
                    buf.push_str(contents);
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

    pub(crate) fn parent_is_raw_text(
        &self,
        parent: Option<NodeId>,
        scripting_enabled: bool,
    ) -> bool {
        parent
            .and_then(|pid| {
                self.with_node(pid, |p| {
                    p.as_element().is_some_and(|name| {
                        name.ns.as_str() == "http://www.w3.org/1999/xhtml"
                            && is_raw_text_element(name.local.as_str(), scripting_enabled)
                    })
                })
            })
            .unwrap_or(false)
    }

    fn serialize_xml_node(
        &self,
        node_id: NodeId,
        inherited_ns: Option<&str>,
        prefix_map: &HashMap<Option<String>, Vec<String>>,
        prefix_index: &mut u32,
        buf: &mut String,
        depth: usize,
    ) {
        if depth >= 256 {
            return;
        }
        let Some(node) = self.get_node(node_id) else {
            return;
        };
        match &node.data {
            NodeData::Document | NodeData::DocumentFragment => {
                for child in self.children(node_id) {
                    self.serialize_xml_node(
                        child,
                        inherited_ns,
                        prefix_map,
                        prefix_index,
                        buf,
                        depth + 1,
                    );
                }
            }
            NodeData::Doctype {
                name,
                public_id,
                system_id,
            } => format_xml_doctype(name, public_id, system_id, buf),
            NodeData::Text { contents } => {
                if self.is_cdata(node_id) {
                    buf.push_str("<![CDATA[");
                    buf.push_str(contents);
                    buf.push_str("]]>");
                } else {
                    escape_xml_text(contents, buf);
                }
            }
            NodeData::Comment { contents } => {
                buf.push_str("<!--");
                buf.push_str(contents);
                buf.push_str("-->");
            }
            NodeData::ProcessingInstruction { target, data } => {
                buf.push_str("<?");
                buf.push_str(target);
                buf.push(' ');
                buf.push_str(data);
                buf.push_str("?>");
            }
            NodeData::Element {
                name,
                attrs,
                template_contents,
                ..
            } => {
                let mut map = prefix_map.clone();
                let mut local_prefixes: HashMap<String, Option<String>> = HashMap::new();
                let mut local_default_ns: Option<String> = None;
                for attr in attrs {
                    let ans = attr.name.ns.as_str();
                    let apfx = attr.name.prefix.as_deref().filter(|p| !p.is_empty());
                    let alocal = attr.name.local.as_str();
                    if ans == XMLNS_NS {
                        if apfx.is_none() && alocal == "xmlns" {
                            local_default_ns = Some(attr.value.clone());
                        } else if apfx == Some("xmlns") {
                            if attr.value == XML_NS {
                                continue;
                            }
                            let key = (!attr.value.is_empty()).then(|| attr.value.clone());
                            let entry = map.entry(key.clone()).or_default();
                            if !entry.iter().any(|p| p == alocal) {
                                entry.push(alocal.to_string());
                            }
                            local_prefixes.insert(alocal.to_string(), key);
                        }
                    }
                }

                let el_ns: Option<String> = {
                    let s = name.ns.as_str();
                    (!s.is_empty()).then(|| s.to_string())
                };
                let (el_prefix, el_local) = match name.prefix.as_deref().filter(|p| !p.is_empty()) {
                    Some(p) => (Some(p), name.local.as_str()),
                    None if el_ns.is_some() => match name.local.as_str().split_once(':') {
                        Some((p, l)) if !p.is_empty() && !l.is_empty() => (Some(p), l),
                        _ => (None, name.local.as_str()),
                    },
                    None => (None, name.local.as_str()),
                };
                let mut next_default_ns: Option<String> = inherited_ns.map(str::to_string);
                let mut ignore_ns_def_attr = false;
                let qualified_name: String;

                if next_default_ns.as_deref() == el_ns.as_deref() {
                    let has_empty_prefix_decl =
                        el_ns.is_none() && map.get(&None).is_some_and(|v| !v.is_empty());
                    if !has_empty_prefix_decl
                        && (local_default_ns.is_some()
                            || attrs.iter().any(|a| {
                                a.name.prefix.as_deref().unwrap_or("").is_empty()
                                    && a.name.local.as_str() == "xmlns"
                            }))
                    {
                        ignore_ns_def_attr = true;
                    }
                    qualified_name = if el_ns.as_deref() == Some(XML_NS) {
                        format!("xml:{el_local}")
                    } else {
                        el_local.to_string()
                    };
                    buf.push('<');
                    buf.push_str(&qualified_name);
                } else {
                    let candidate = map.get(&el_ns).and_then(|v| v.last()).cloned();
                    if let Some(cp) = candidate {
                        qualified_name = format!("{cp}:{el_local}");
                        if let Some(ref ldn) = local_default_ns {
                            if ldn != XML_NS {
                                next_default_ns = (!ldn.is_empty()).then(|| ldn.clone());
                            }
                        }
                        buf.push('<');
                        buf.push_str(&qualified_name);
                    } else if let Some(pfx) = el_prefix {
                        let actual_pfx = if local_prefixes.contains_key(pfx) {
                            let g = format!("ns{}", *prefix_index);
                            *prefix_index += 1;
                            map.entry(el_ns.clone()).or_default().push(g.clone());
                            g
                        } else {
                            map.entry(el_ns.clone()).or_default().push(pfx.to_string());
                            pfx.to_string()
                        };
                        qualified_name = format!("{actual_pfx}:{el_local}");
                        buf.push('<');
                        buf.push_str(&qualified_name);
                        buf.push_str(" xmlns:");
                        buf.push_str(&actual_pfx);
                        buf.push_str("=\"");
                        escape_xml_attr(el_ns.as_deref().unwrap_or(""), buf);
                        buf.push('"');
                        if let Some(ref ldn) = local_default_ns {
                            next_default_ns = (!ldn.is_empty()).then(|| ldn.clone());
                        }
                    } else {
                        let el_ns_str = el_ns.as_deref().unwrap_or("");
                        qualified_name = el_local.to_string();
                        next_default_ns = el_ns.clone();
                        buf.push('<');
                        buf.push_str(&qualified_name);
                        if local_default_ns.as_deref() != Some(el_ns_str) {
                            ignore_ns_def_attr = true;
                            buf.push_str(" xmlns=\"");
                            escape_xml_attr(el_ns_str, buf);
                            buf.push('"');
                        }
                    }
                }

                for attr in attrs {
                    let ans_str = attr.name.ns.as_str();
                    let ans = (!ans_str.is_empty()).then(|| ans_str.to_string());
                    let apfx = attr.name.prefix.as_deref().filter(|p| !p.is_empty());
                    let alocal = attr.name.local.as_str();
                    if ignore_ns_def_attr && apfx.is_none() && alocal == "xmlns" {
                        continue;
                    }
                    let attr_qname = if ans.as_deref() == Some(XMLNS_NS) {
                        if let Some(p) = apfx {
                            format!("{p}:{alocal}")
                        } else {
                            alocal.to_string()
                        }
                    } else if let Some(ref ns_uri) = ans {
                        let pfx = if ns_uri == XML_NS {
                            "xml".to_string()
                        } else if let Some(existing) = map.get(&ans).and_then(|v| v.last()).cloned()
                        {
                            existing
                        } else {
                            let g = format!("ns{}", *prefix_index);
                            *prefix_index += 1;
                            map.entry(ans.clone()).or_default().push(g.clone());
                            local_prefixes.insert(g.clone(), ans.clone());
                            buf.push_str(" xmlns:");
                            buf.push_str(&g);
                            buf.push_str("=\"");
                            escape_xml_attr(ns_uri, buf);
                            buf.push('"');
                            g
                        };
                        format!("{pfx}:{alocal}")
                    } else if let Some(p) = apfx {
                        format!("{p}:{alocal}")
                    } else {
                        alocal.to_string()
                    };
                    buf.push(' ');
                    buf.push_str(&attr_qname);
                    buf.push_str("=\"");
                    escape_xml_attr(&attr.value, buf);
                    buf.push('"');
                }

                let source = template_contents.unwrap_or(node_id);
                let kids = self.children(source);
                let is_html = el_ns.as_deref() == Some(HTML_NS);
                if kids.is_empty() {
                    if is_html && is_void_element(el_local) {
                        buf.push_str(" />");
                    } else if is_html {
                        buf.push_str("></");
                        buf.push_str(&qualified_name);
                        buf.push('>');
                    } else {
                        buf.push_str("/>");
                    }
                } else {
                    buf.push('>');
                    for c in kids {
                        self.serialize_xml_node(
                            c,
                            next_default_ns.as_deref(),
                            &map,
                            prefix_index,
                            buf,
                            depth + 1,
                        );
                    }
                    buf.push_str("</");
                    buf.push_str(&qualified_name);
                    buf.push('>');
                }
            }
        }
    }
}

/// Format an XML `DocumentType` declaration into `buf` per DOM Parsing §3.
pub fn format_xml_doctype(name: &str, public_id: &str, system_id: &str, buf: &mut String) {
    buf.push_str("<!DOCTYPE ");
    buf.push_str(name);
    if !public_id.is_empty() {
        buf.push_str(" PUBLIC \"");
        buf.push_str(public_id);
        buf.push('"');
    }
    if !system_id.is_empty() {
        if public_id.is_empty() {
            buf.push_str(" SYSTEM");
        }
        buf.push_str(" \"");
        buf.push_str(system_id);
        buf.push('"');
    }
    buf.push('>');
}

/// Escape text content for XML serialization (`&`, `<`, `>`).
pub fn escape_xml_text(s: &str, buf: &mut String) {
    for c in s.chars() {
        match c {
            '&' => buf.push_str("&amp;"),
            '<' => buf.push_str("&lt;"),
            '>' => buf.push_str("&gt;"),
            _ => buf.push(c),
        }
    }
}

fn escape_xml_attr(s: &str, buf: &mut String) {
    for c in s.chars() {
        match c {
            '&' => buf.push_str("&amp;"),
            '<' => buf.push_str("&lt;"),
            '>' => buf.push_str("&gt;"),
            '"' => buf.push_str("&quot;"),
            '\t' => buf.push_str("&#9;"),
            '\n' => buf.push_str("&#10;"),
            '\r' => buf.push_str("&#13;"),
            _ => buf.push(c),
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
    fn comment_serialization_preserves_data_verbatim_per_html_spec() {
        use crate::tree::NodeData;

        // WHATWG HTML §13.3: Comment serialization emits `<!--` + data + `-->`
        // verbatim without entity-escaping `>`.
        for (payload, expected) in [
            ("abc--def", "<!--abc--def-->"),
            ("abc-->def<!--ghj", "<!--abc-->def<!--ghj-->"),
            ("--", "<!------>"),
        ] {
            let tree = parse_html(r#"<div id="host"></div>"#);
            let host = tree.get_element_by_id("host").unwrap();
            let comment = tree.new_node(NodeData::Comment {
                contents: payload.to_string(),
            });
            tree.append_child(host, comment);
            assert_eq!(tree.inner_html(host), expected);
        }
    }

    #[test]
    fn xml_document_inner_html_uses_xml_serialization() {
        let tree = crate::xml_parse::parse_xml(
            r#"<html xmlns="http://www.w3.org/1999/xhtml"><body><div id="d"><xmp><span>&lt;</span></xmp><br/></div></body></html>"#,
        );
        let d = tree.get_element_by_id("d").unwrap();
        assert_eq!(
            tree.inner_html(d),
            r#"<xmp xmlns="http://www.w3.org/1999/xhtml"><span>&lt;</span></xmp><br xmlns="http://www.w3.org/1999/xhtml" />"#
        );

        // Prefixed XHTML void element (e.g. createElementNS(HTML_NS, "html:br")).
        let pfx_br = tree.new_node(crate::tree::NodeData::Element {
            name: diting_html5ever::QualName::new(
                None,
                diting_html5ever::Namespace::from(super::HTML_NS),
                diting_html5ever::LocalName::from("html:br"),
            ),
            attrs: Vec::new(),
            template_contents: None,
            mathml_annotation_xml_integration_point: false,
            live_value: None,
            live_checked: None,
            live_indeterminate: false,
        });
        assert_eq!(
            tree.outer_html(pfx_br),
            r#"<html:br xmlns:html="http://www.w3.org/1999/xhtml" />"#
        );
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
