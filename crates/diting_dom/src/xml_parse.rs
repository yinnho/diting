//! Pure-Rust bounded XML 1.0 + Namespaces 1.0 parser producing a [`DomTree`].
//!
//! Used for `application/xhtml+xml` and `image/svg+xml` documents so XML
//! namespaces/prefixes (`xmlns`, `xmlns:p`, `<h:script>`), `<![CDATA[...]]>`,
//! `<!ENTITY>` / standard entities, self-closing tags, processing instructions,
//! comments, DOCTYPE, and case-sensitive tag/attribute names are preserved.

use std::collections::HashMap;

use diting_html5ever::{ns, LocalName, Namespace, Prefix, QualName};

use crate::tree::{Attribute, DomTree, NodeData, NodeId};

const XML_NS: &str = "http://www.w3.org/XML/1998/namespace";
const XMLNS_NS: &str = "http://www.w3.org/2000/xmlns/";
const HTML_NS: &str = "http://www.w3.org/1999/xhtml";

const MAX_XML_DEPTH: usize = 512;
const MAX_XML_NODES: usize = 250_000;
const MAX_CUSTOM_ENTITIES: usize = 64;
const MAX_ENTITY_VALUE_BYTES: usize = 4_096;
const MAX_ENTITY_EXPAND_BYTES: usize = 65_536;
const MAX_ENTITY_EXPAND_DEPTH: usize = 4;

type XmlNsMap = HashMap<Option<String>, String>;
type XmlStackFrame = (NodeId, NodeId, String, XmlNsMap);

struct XmlParser<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
    tree: DomTree,
    /// Stack of `(element_id, insert_parent_id, raw_tag_name, ns_frame)`.
    /// For HTML `<template>`, `insert_parent_id` is its `template_contents`
    /// fragment while `element_id` is the `<template>` element itself.
    stack: Vec<XmlStackFrame>,
    entities: HashMap<String, String>,
    entity_bytes_used: usize,
    node_count: usize,
    has_root_elem: bool,
    is_xhtml_dtd: bool,
}

/// Parse an XML 1.0 document (XHTML, SVG, generic XML) into a [`DomTree`].
pub fn parse_xml(input: &str) -> DomTree {
    let trimmed_bom = input.strip_prefix('\u{FEFF}').unwrap_or(input);
    let normalized;
    let src = if trimmed_bom.contains('\r') {
        normalized = normalize_xml_newlines(trimmed_bom);
        normalized.as_str()
    } else {
        trimmed_bom
    };
    let tree = DomTree::new();
    tree.set_xml_document(true);
    let mut parser = XmlParser {
        src,
        bytes: src.as_bytes(),
        pos: 0,
        tree,
        stack: Vec::new(),
        entities: HashMap::new(),
        entity_bytes_used: 0,
        node_count: 1,
        has_root_elem: false,
        is_xhtml_dtd: false,
    };
    parser.parse_document();
    parser.tree
}

fn normalize_xml_newlines(s: &str) -> String {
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

fn is_xml_ws(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r')
}

fn is_name_start(c: char) -> bool {
    c.is_ascii_alphabetic()
        || c == '_'
        || c == ':'
        || (!c.is_ascii()
            && !matches!(
                c as u32,
                0x0000..=0x00BF | 0x00D7 | 0x00F7 | 0x0300..=0x036F | 0x2000..=0x200B | 0x200E..=0x206F
            ))
}

fn is_name_char(c: char) -> bool {
    is_name_start(c)
        || c.is_ascii_digit()
        || matches!(c, '-' | '.' | '\u{00B7}')
        || (!c.is_ascii() && matches!(c as u32, 0x0300..=0x036F | 0x203F..=0x2040))
}

impl<'a> XmlParser<'a> {
    fn rest(&self) -> &'a str {
        &self.src[self.pos..]
    }

    fn current_parent(&self) -> NodeId {
        self.stack
            .last()
            .map(|(_, insert_parent, _, _)| *insert_parent)
            .unwrap_or_else(|| self.tree.document())
    }

    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() && is_xml_ws(self.bytes[self.pos]) {
            self.pos += 1;
        }
    }

    fn starts_with(&self, pat: &str) -> bool {
        self.rest().starts_with(pat)
    }

    fn read_name(&mut self) -> Option<&'a str> {
        let start = self.pos;
        let first = self.rest().chars().next()?;
        if !is_name_start(first) {
            return None;
        }
        self.pos += first.len_utf8();
        while let Some(c) = self.rest().chars().next() {
            if is_name_char(c) {
                self.pos += c.len_utf8();
            } else {
                break;
            }
        }
        Some(&self.src[start..self.pos])
    }

    fn read_quoted(&mut self) -> Option<&'a str> {
        let q = *self.bytes.get(self.pos)?;
        if q != b'"' && q != b'\'' {
            return None;
        }
        self.pos += 1;
        let start = self.pos;
        while self.pos < self.bytes.len() && self.bytes[self.pos] != q {
            self.pos += 1;
        }
        let val = &self.src[start..self.pos];
        if self.pos < self.bytes.len() {
            self.pos += 1;
        }
        Some(val)
    }

    fn lookup_ns(&self, prefix: Option<&str>) -> Option<String> {
        if let Some(p) = prefix {
            if p == "xml" {
                return Some(XML_NS.to_string());
            }
            if p == "xmlns" {
                return Some(XMLNS_NS.to_string());
            }
        }
        let key = prefix.map(str::to_string);
        for (_, _, _, frame) in self.stack.iter().rev() {
            if let Some(uri) = frame.get(&key) {
                return (!uri.is_empty()).then(|| uri.clone());
            }
        }
        None
    }

    fn lookup_ns_with_frame(
        &self,
        frame: &HashMap<Option<String>, String>,
        prefix: Option<&str>,
    ) -> Option<String> {
        if let Some(p) = prefix {
            if p == "xml" {
                return Some(XML_NS.to_string());
            }
            if p == "xmlns" {
                return Some(XMLNS_NS.to_string());
            }
        }
        let key = prefix.map(str::to_string);
        if let Some(uri) = frame.get(&key) {
            return (!uri.is_empty()).then(|| uri.clone());
        }
        self.lookup_ns(prefix)
    }

    fn parse_document(&mut self) {
        while self.pos < self.bytes.len() && self.node_count < MAX_XML_NODES {
            if self.bytes[self.pos] == b'<' {
                if self.starts_with("<!--") {
                    self.parse_comment();
                } else if self.starts_with("<![CDATA[") {
                    self.parse_cdata();
                } else if self.starts_with("<?") {
                    self.parse_pi();
                } else if self.starts_with("<!DOCTYPE") {
                    self.parse_doctype();
                } else if self.starts_with("<!") {
                    self.skip_bang_decl();
                } else if self.starts_with("</") {
                    self.parse_end_tag();
                } else {
                    self.parse_start_tag();
                }
            } else {
                self.parse_text();
            }
        }
    }

    fn parse_comment(&mut self) {
        self.pos += 4; // skip "<!--"
        let start = self.pos;
        let end = if let Some(idx) = self.rest().find("-->") {
            let e = start + idx;
            self.pos = e + 3;
            e
        } else {
            self.pos = self.bytes.len();
            self.bytes.len()
        };
        let contents = self.src[start..end].to_string();
        let node = self.tree.new_node(NodeData::Comment { contents });
        self.node_count += 1;
        let parent = self.current_parent();
        self.tree.append_child(parent, node);
    }

    fn parse_cdata(&mut self) {
        self.pos += 9; // skip "<![CDATA["
        let start = self.pos;
        let end = if let Some(idx) = self.rest().find("]]>") {
            let e = start + idx;
            self.pos = e + 3;
            e
        } else {
            self.pos = self.bytes.len();
            self.bytes.len()
        };
        if !self.stack.is_empty() && end > start {
            let parent = self.current_parent();
            self.tree.append_text(parent, &self.src[start..end]);
            self.node_count += 1;
        }
    }

    fn parse_pi(&mut self) {
        self.pos += 2; // skip "<?"
        let Some(target) = self.read_name() else {
            if let Some(idx) = self.rest().find("?>") {
                self.pos += idx + 2;
            } else {
                self.pos = self.bytes.len();
            }
            return;
        };
        let target = target.to_string();
        self.skip_ws();
        let start = self.pos;
        let end = if let Some(idx) = self.rest().find("?>") {
            let e = start + idx;
            self.pos = e + 2;
            e
        } else {
            self.pos = self.bytes.len();
            self.bytes.len()
        };
        // XML declaration (`<?xml ...?>`) is not a DOM ProcessingInstruction.
        if target.eq_ignore_ascii_case("xml") {
            return;
        }
        let data = self.src[start..end].to_string();
        let node = self
            .tree
            .new_node(NodeData::ProcessingInstruction { target, data });
        self.node_count += 1;
        let parent = self.current_parent();
        self.tree.append_child(parent, node);
    }

    fn parse_doctype(&mut self) {
        self.pos += 9; // skip "<!DOCTYPE"
        self.skip_ws();
        let name = self.read_name().unwrap_or("").to_string();
        self.skip_ws();
        let mut public_id = String::new();
        let mut system_id = String::new();
        if self.starts_with("PUBLIC") && self.bytes.get(self.pos + 6).is_some_and(|b| is_xml_ws(*b))
        {
            self.pos += 6;
            self.skip_ws();
            if let Some(p) = self.read_quoted() {
                public_id = p.to_string();
            }
            self.skip_ws();
            if let Some(s) = self.read_quoted() {
                system_id = s.to_string();
            }
        } else if self.starts_with("SYSTEM")
            && self.bytes.get(self.pos + 6).is_some_and(|b| is_xml_ws(*b))
        {
            self.pos += 6;
            self.skip_ws();
            if let Some(s) = self.read_quoted() {
                system_id = s.to_string();
            }
        }
        if public_id.contains("XHTML") || system_id.contains("xhtml") {
            self.is_xhtml_dtd = true;
        }
        self.skip_ws();
        if self.bytes.get(self.pos) == Some(&b'[') {
            self.pos += 1;
            self.parse_internal_subset();
        }
        while self.pos < self.bytes.len() && self.bytes[self.pos] != b'>' {
            self.pos += 1;
        }
        if self.pos < self.bytes.len() {
            self.pos += 1;
        }
        if !name.is_empty() && self.stack.is_empty() {
            let dt = self.tree.new_node(NodeData::Doctype {
                name,
                public_id,
                system_id,
            });
            self.node_count += 1;
            let doc = self.tree.document();
            self.tree.append_child(doc, dt);
        }
    }

    fn parse_internal_subset(&mut self) {
        while self.pos < self.bytes.len() {
            self.skip_ws();
            if self.pos >= self.bytes.len() {
                break;
            }
            if self.bytes[self.pos] == b']' {
                self.pos += 1;
                break;
            }
            if self.starts_with("<!--") {
                self.pos += 4;
                if let Some(idx) = self.rest().find("-->") {
                    self.pos += idx + 3;
                } else {
                    self.pos = self.bytes.len();
                }
            } else if self.starts_with("<!ENTITY") {
                self.pos += 8;
                self.skip_ws();
                // Skip parameter entity `%` declarations.
                let is_param = self.bytes.get(self.pos) == Some(&b'%');
                if is_param {
                    self.skip_to_gt();
                    continue;
                }
                let ent_name = self.read_name().map(str::to_string);
                self.skip_ws();
                let ent_val = self.read_quoted().map(str::to_string);
                self.skip_to_gt();
                if let (Some(k), Some(v)) = (ent_name, ent_val) {
                    if self.entities.len() < MAX_CUSTOM_ENTITIES
                        && v.len() <= MAX_ENTITY_VALUE_BYTES
                    {
                        self.entities.entry(k).or_insert(v);
                    }
                }
            } else if self.bytes[self.pos] == b'<' {
                self.skip_to_gt();
            } else {
                self.pos += 1;
            }
        }
    }

    fn skip_to_gt(&mut self) {
        let mut quote: Option<u8> = None;
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            self.pos += 1;
            if let Some(q) = quote {
                if b == q {
                    quote = None;
                }
            } else if b == b'"' || b == b'\'' {
                quote = Some(b);
            } else if b == b'>' {
                break;
            }
        }
    }

    fn skip_bang_decl(&mut self) {
        self.skip_to_gt();
    }

    fn parse_start_tag(&mut self) {
        let tag_start = self.pos;
        self.pos += 1; // skip '<'
        let Some(raw_name) = self.read_name() else {
            // Stray '<' — consume as text when inside an element.
            if !self.stack.is_empty() {
                let parent = self.current_parent();
                self.tree.append_text(parent, "<");
            }
            return;
        };
        let raw_name = raw_name.to_string();
        let mut raw_attrs: Vec<(String, String)> = Vec::new();
        let mut self_closing = false;
        loop {
            self.skip_ws();
            if self.pos >= self.bytes.len() {
                break;
            }
            if self.starts_with("/>") {
                self_closing = true;
                self.pos += 2;
                break;
            }
            if self.bytes[self.pos] == b'>' {
                self.pos += 1;
                break;
            }
            let Some(aname) = self.read_name() else {
                // Recover from malformed byte inside tag.
                self.pos += 1;
                if self.pos - tag_start > 1_000_000 {
                    break;
                }
                continue;
            };
            let aname = aname.to_string();
            self.skip_ws();
            let aval = if self.bytes.get(self.pos) == Some(&b'=') {
                self.pos += 1;
                self.skip_ws();
                if let Some(qval) = self.read_quoted() {
                    self.decode_entities(qval, true, 0)
                } else {
                    String::new()
                }
            } else {
                String::new()
            };
            if !raw_attrs.iter().any(|(k, _)| k == &aname) {
                raw_attrs.push((aname, aval));
            }
        }

        // 1. Collect xmlns declarations into this element's namespace scope.
        let mut ns_frame: HashMap<Option<String>, String> = HashMap::new();
        for (aname, aval) in &raw_attrs {
            if aname == "xmlns" {
                ns_frame.insert(None, aval.clone());
            } else if let Some(pfx) = aname.strip_prefix("xmlns:") {
                if !pfx.is_empty() {
                    ns_frame.insert(Some(pfx.to_string()), aval.clone());
                }
            }
        }

        // 2. Build element QualName (case-sensitive!).
        let (el_prefix, el_local, el_ns) = match raw_name.split_once(':') {
            Some((pfx, loc)) if !pfx.is_empty() && !loc.is_empty() => {
                let uri = self.lookup_ns_with_frame(&ns_frame, Some(pfx));
                (
                    Some(Prefix::from(pfx)),
                    LocalName::from(loc),
                    uri.map(Namespace::from).unwrap_or_default(),
                )
            }
            _ => {
                let uri = self.lookup_ns_with_frame(&ns_frame, None);
                (
                    None,
                    LocalName::from(raw_name.as_str()),
                    uri.map(Namespace::from).unwrap_or_default(),
                )
            }
        };
        let qname = QualName::new(el_prefix, el_ns.clone(), el_local.clone());

        // 3. Build resolved Attribute list (default xmlns NEVER applies to unprefixed attrs).
        let mut attrs = Vec::with_capacity(raw_attrs.len());
        for (aname, aval) in raw_attrs {
            let aq = if aname == "xmlns" {
                QualName::new(None, ns!(xmlns), LocalName::from("xmlns"))
            } else if let Some(pfx) = aname.strip_prefix("xmlns:") {
                QualName::new(
                    Some(Prefix::from("xmlns")),
                    ns!(xmlns),
                    LocalName::from(pfx),
                )
            } else if let Some((pfx, loc)) = aname.split_once(':') {
                let uri = self.lookup_ns_with_frame(&ns_frame, Some(pfx));
                QualName::new(
                    Some(Prefix::from(pfx)),
                    uri.map(Namespace::from).unwrap_or_default(),
                    LocalName::from(loc),
                )
            } else {
                QualName::new(None, Namespace::default(), LocalName::from(aname.as_str()))
            };
            attrs.push(Attribute {
                name: aq,
                value: aval,
            });
        }

        let is_html_template = &*el_ns == HTML_NS && &*el_local == "template";
        let elem_id = self.tree.new_node(NodeData::Element {
            name: qname,
            attrs,
            template_contents: None,
            mathml_annotation_xml_integration_point: false,
            live_value: None,
            live_checked: None,
            live_indeterminate: false,
        });
        self.node_count += 1;

        let insert_parent = if is_html_template {
            let frag = self.tree.new_node(NodeData::DocumentFragment);
            self.node_count += 1;
            self.tree.set_template_contents(elem_id, frag);
            frag
        } else {
            elem_id
        };

        let parent = self.current_parent();
        if self.stack.is_empty() {
            if !self.has_root_elem {
                self.has_root_elem = true;
                self.tree.append_child(parent, elem_id);
            }
        } else {
            self.tree.append_child(parent, elem_id);
        }

        if !self_closing && self.stack.len() < MAX_XML_DEPTH {
            self.stack
                .push((elem_id, insert_parent, raw_name, ns_frame));
        }
    }

    fn parse_end_tag(&mut self) {
        self.pos += 2; // skip "</"
        let raw_name = self.read_name().unwrap_or("").to_string();
        while self.pos < self.bytes.len() && self.bytes[self.pos] != b'>' {
            self.pos += 1;
        }
        if self.pos < self.bytes.len() {
            self.pos += 1;
        }
        if raw_name.is_empty() {
            return;
        }
        if let Some(idx) = self.stack.iter().rposition(|(_, _, n, _)| n == &raw_name) {
            self.stack.truncate(idx);
        }
    }

    fn parse_text(&mut self) {
        let start = self.pos;
        while self.pos < self.bytes.len() && self.bytes[self.pos] != b'<' {
            self.pos += 1;
        }
        let raw = &self.src[start..self.pos];
        if raw.is_empty() || self.stack.is_empty() {
            return;
        }
        let decoded = if raw.contains('&') {
            self.decode_entities(raw, false, 0)
        } else {
            raw.to_string()
        };
        if !decoded.is_empty() {
            let parent = self.current_parent();
            self.tree.append_text(parent, &decoded);
            self.node_count += 1;
        }
    }

    fn decode_entities(&mut self, input: &str, is_attr: bool, depth: usize) -> String {
        let mut out = String::with_capacity(input.len());
        let bytes = input.as_bytes();
        let mut i = 0usize;
        while i < bytes.len() {
            if is_attr && matches!(bytes[i], b'\t' | b'\n' | b'\r') {
                // XML 1.0 §3.3.3 attribute-value normalization: literal
                // whitespace chars become single U+0020 spaces (whereas
                // numeric character refs like &#10; stay verbatim).
                out.push(' ');
                i += 1;
                continue;
            }
            if bytes[i] == b'&' {
                if let Some(semi_rel) = input[i + 1..].find(';') {
                    let semi = i + 1 + semi_rel;
                    let ent = &input[i + 1..semi];
                    if !ent.is_empty() && ent.len() <= 64 && !ent.contains('&') {
                        if let Some(ch) = decode_char_ref(ent) {
                            out.push(ch);
                            i = semi + 1;
                            continue;
                        }
                        if let Some(rep) = decode_predefined_entity(ent, self.is_xhtml_dtd) {
                            out.push_str(rep);
                            i = semi + 1;
                            continue;
                        }
                        if depth < MAX_ENTITY_EXPAND_DEPTH {
                            if let Some(val) = self.entities.get(ent).cloned() {
                                if self.entity_bytes_used + val.len() <= MAX_ENTITY_EXPAND_BYTES {
                                    self.entity_bytes_used += val.len();
                                    let expanded = self.decode_entities(&val, is_attr, depth + 1);
                                    out.push_str(&expanded);
                                    i = semi + 1;
                                    continue;
                                }
                            }
                        }
                    }
                }
            }
            let ch = input[i..].chars().next().unwrap_or('\0');
            out.push(ch);
            i += ch.len_utf8();
        }
        out
    }
}

fn decode_char_ref(ent: &str) -> Option<char> {
    let rest = ent.strip_prefix('#')?;
    let cp = if let Some(hex) = rest.strip_prefix('x').or_else(|| rest.strip_prefix('X')) {
        u32::from_str_radix(hex, 16).ok()?
    } else {
        rest.parse::<u32>().ok()?
    };
    if cp == 0 {
        return None;
    }
    char::from_u32(cp)
}

fn decode_predefined_entity(ent: &str, xhtml_dtd: bool) -> Option<&'static str> {
    match ent {
        "amp" => Some("&"),
        "lt" => Some("<"),
        "gt" => Some(">"),
        "quot" => Some("\""),
        "apos" => Some("'"),
        "nbsp" if xhtml_dtd => Some("\u{00A0}"),
        "copy" if xhtml_dtd => Some("\u{00A9}"),
        "mdash" if xhtml_dtd => Some("\u{2014}"),
        "ndash" if xhtml_dtd => Some("\u{2013}"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xml_preserves_case_namespaces_cdata_entities_and_pi() {
        let src = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE html [ <!ENTITY greeting "Hello &amp; Welcome"> ]>
<?my-pi foo="bar"?>
<!-- top comment -->
<h:html xmlns:h="http://www.w3.org/1999/xhtml" xmlns:s="http://www.w3.org/2000/svg">
  <h:body data-CamelCase="1">
    <h:script src="a.js"/>
    <s:svg viewBox="0 0 10 10"><s:rect width="5" height="5"/></s:svg>
    <h:p>&greeting; <![CDATA[<raw>&not-ent;]]></h:p>
  </h:body>
</h:html>"#;
        let dom = parse_xml(src);
        let root_children = dom.children(dom.document());
        assert!(root_children.len() >= 4, "doctype + pi + comment + root");
        let html_id = *root_children.last().unwrap();
        let html_node = dom.get_node(html_id).unwrap();
        let html_qn = html_node.as_element().unwrap();
        assert_eq!(&*html_qn.local, "html");
        assert_eq!(html_qn.prefix.as_deref(), Some("h"));
        assert_eq!(&*html_qn.ns, HTML_NS);

        let body_id = dom
            .descendants(html_id)
            .into_iter()
            .find(|&id| {
                dom.get_node(id)
                    .and_then(|n| n.as_element().map(|e| &*e.local == "body"))
                    .unwrap_or(false)
            })
            .unwrap();
        assert_eq!(
            dom.get_node(body_id)
                .unwrap()
                .get_attribute("data-CamelCase"),
            Some("1")
        );
        let svg_id = dom
            .descendants(body_id)
            .into_iter()
            .find(|&id| {
                dom.get_node(id)
                    .and_then(|n| n.as_element().map(|e| &*e.local == "svg"))
                    .unwrap_or(false)
            })
            .unwrap();
        let svg_node = dom.get_node(svg_id).unwrap();
        assert_eq!(
            &*svg_node.as_element().unwrap().ns,
            "http://www.w3.org/2000/svg"
        );
        assert_eq!(svg_node.get_attribute("viewBox"), Some("0 0 10 10"));

        let p_id = dom
            .descendants(body_id)
            .into_iter()
            .find(|&id| {
                dom.get_node(id)
                    .and_then(|n| n.as_element().map(|e| &*e.local == "p"))
                    .unwrap_or(false)
            })
            .unwrap();
        assert_eq!(dom.text_content(p_id), "Hello & Welcome <raw>&not-ent;");
    }
}
