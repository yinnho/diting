//! Single-source-of-truth bounded XML 1.0 + Namespaces 1.0 parser producing a
//! [`DomTree`].
//!
//! Serves both strict XML parsing (`DOMParser`, `application/xhtml+xml` and
//! `image/svg+xml` document navigation via [`parse_xml_strict`] /
//! [`parse_xml_with_error_doc`]) and lenient best-effort parsing ([`parse_xml`])
//! in a single pass with zero duplicated well-formedness validators or tree
//! builders.

use std::collections::{HashMap, HashSet};
use std::fmt;

use diting_html5ever::{ns, LocalName, Namespace, Prefix, QualName};

use crate::tree::{Attribute, DomTree, NodeData, NodeId};

const XML_NS: &str = "http://www.w3.org/XML/1998/namespace";
const XMLNS_NS: &str = "http://www.w3.org/2000/xmlns/";
const HTML_NS: &str = "http://www.w3.org/1999/xhtml";
pub const XML_PARSERERROR_NS: &str = "http://www.mozilla.org/newlayout/xml/parsererror.xml";

const MAX_XML_DEPTH: usize = 512;
const MAX_XML_NODES: usize = 250_000;
const MAX_CUSTOM_ENTITIES: usize = 256;
const MAX_ENTITY_VALUE_BYTES: usize = 4_096;
const MAX_ENTITY_EXPAND_BYTES: usize = 4 * 1024 * 1024;
const MAX_ENTITY_EXPAND_DEPTH: usize = 4;

/// Well-formedness or resource-budget error returned by [`parse_xml_strict`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XmlParseError {
    pub message: String,
}

impl fmt::Display for XmlParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for XmlParseError {}

type XmlNsMap = HashMap<Option<String>, String>;
type XmlStackFrame = (NodeId, NodeId, String, XmlNsMap);

struct XmlParser<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
    strict: bool,
    error: Option<String>,
    tree: DomTree,
    /// Stack of `(element_id, insert_parent_id, raw_tag_name, ns_frame)`.
    /// For HTML `<template>`, `insert_parent_id` is its `template_contents`
    /// fragment while `element_id` is the `<template>` element itself.
    stack: Vec<XmlStackFrame>,
    entities: HashMap<String, String>,
    entity_bytes_used: usize,
    node_count: usize,
    roots_closed: usize,
    has_root_elem: bool,
    has_doctype: bool,
    is_xhtml_dtd: bool,
}

/// Strictly parse an XML 1.0 + Namespaces 1.0 document in a single pass,
/// returning a [`DomTree`] or an [`XmlParseError`] on any well-formedness,
/// namespace, entity-expansion, or nesting-depth violation.
pub fn parse_xml_strict(input: &str) -> Result<DomTree, XmlParseError> {
    run_xml_parser(input, true)
}

/// Collect in-scope XML namespace bindings along the ancestor chain from the
/// document root down to `start` (inclusive), combining each element's own
/// namespace/prefix with its explicit `xmlns` / `xmlns:*` attributes.
pub fn collect_in_scope_xml_ns(dom: &DomTree, start: NodeId) -> HashMap<Option<String>, String> {
    let mut chain = Vec::new();
    let mut cur = Some(start);
    let mut steps = 0usize;
    while let Some(id) = cur {
        steps += 1;
        if steps > MAX_XML_NODES {
            break;
        }
        chain.push(id);
        cur = dom.with_node(id, |n| n.parent).flatten();
    }
    chain.reverse();
    let mut ns_map: HashMap<Option<String>, String> = HashMap::new();
    for id in chain {
        let _ = dom.with_node(id, |node| {
            if let NodeData::Element { name, attrs, .. } = &node.data {
                if let Some(pfx) = name.prefix.as_deref() {
                    if !pfx.is_empty() && !name.ns.is_empty() {
                        ns_map.insert(Some(pfx.to_string()), name.ns.to_string());
                    }
                } else {
                    ns_map.insert(None, name.ns.to_string());
                }
                for a in attrs {
                    if &*a.name.ns == XMLNS_NS {
                        if a.name.prefix.is_none() && &*a.name.local == "xmlns" {
                            ns_map.insert(None, a.value.clone());
                        } else if a.name.prefix.as_deref() == Some("xmlns") {
                            ns_map.insert(Some(a.name.local.to_string()), a.value.clone());
                        }
                    } else if a.name.ns.is_empty() {
                        if a.name.prefix.is_none() && &*a.name.local == "xmlns" {
                            ns_map.insert(None, a.value.clone());
                        } else if let Some(pfx) = a.name.local.as_str().strip_prefix("xmlns:") {
                            if !pfx.is_empty() {
                                ns_map.insert(Some(pfx.to_string()), a.value.clone());
                            }
                        }
                    }
                }
            }
        });
    }
    ns_map
}

/// Strictly parse an XML fragment with the supplied in-scope namespace map
/// (HTML §14.4 XML fragment parsing algorithm). Parsed top-level nodes are
/// attached directly under `tree.document()`.
pub fn parse_xml_fragment_strict(
    input: &str,
    in_scope_ns: HashMap<Option<String>, String>,
) -> Result<DomTree, XmlParseError> {
    let normalized;
    let src = if input.contains('\r') {
        normalized = normalize_xml_newlines(input);
        normalized.as_str()
    } else {
        input
    };
    let tree = DomTree::new();
    tree.set_xml_document(true);
    let doc = tree.document();
    let mut parser = XmlParser {
        src,
        bytes: src.as_bytes(),
        pos: 0,
        strict: true,
        error: None,
        tree,
        stack: vec![(doc, doc, "\0fragment".to_string(), in_scope_ns)],
        entities: HashMap::new(),
        entity_bytes_used: 0,
        node_count: 1,
        roots_closed: 0,
        has_root_elem: true,
        has_doctype: false,
        is_xhtml_dtd: false,
    };
    parser.parse_document();
    if let Some(message) = parser.error {
        return Err(XmlParseError { message });
    }
    if parser.stack.len() != 1 {
        let top = parser
            .stack
            .last()
            .map(|(_, _, n, _)| n.as_str())
            .unwrap_or("");
        return Err(XmlParseError {
            message: format!("error on line 1: unclosed tag <{top}>"),
        });
    }
    Ok(parser.tree)
}

/// Strictly parse an XML document; on well-formedness failure return an XML
/// [`DomTree`] whose document element is `<parsererror xmlns="..."/>` carrying
/// the diagnostic message (used by `application/xhtml+xml` and `image/svg+xml`
/// document navigation).
pub fn parse_xml_with_error_doc(input: &str) -> DomTree {
    match parse_xml_strict(input) {
        Ok(tree) => tree,
        Err(err) => build_parsererror_tree(&err.message),
    }
}

/// Best-effort lenient XML 1.0 + Namespaces 1.0 parse into a [`DomTree`].
pub fn parse_xml(input: &str) -> DomTree {
    match run_xml_parser(input, false) {
        Ok(tree) => tree,
        Err(err) => build_parsererror_tree(&err.message),
    }
}

fn build_parsererror_tree(message: &str) -> DomTree {
    let tree = DomTree::new();
    tree.set_xml_document(true);
    let qname = QualName::new(
        None,
        Namespace::from(XML_PARSERERROR_NS),
        LocalName::from("parsererror"),
    );
    let attrs = vec![Attribute {
        name: QualName::new(None, ns!(xmlns), LocalName::from("xmlns")),
        value: XML_PARSERERROR_NS.to_string(),
    }];
    let pe = tree.new_node(NodeData::Element {
        name: qname,
        attrs,
        template_contents: None,
        mathml_annotation_xml_integration_point: false,
        live_value: None,
        live_checked: None,
        live_indeterminate: false,
    });
    let doc = tree.document();
    tree.append_child(doc, pe);
    tree.append_text(pe, message);
    tree
}

fn run_xml_parser(input: &str, strict: bool) -> Result<DomTree, XmlParseError> {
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
        strict,
        error: None,
        tree,
        stack: Vec::new(),
        entities: HashMap::new(),
        entity_bytes_used: 0,
        node_count: 1,
        roots_closed: 0,
        has_root_elem: false,
        has_doctype: false,
        is_xhtml_dtd: false,
    };
    parser.parse_document();
    if strict {
        if let Some(message) = parser.error {
            return Err(XmlParseError { message });
        }
        if let Some((_, _, top, _)) = parser.stack.last() {
            return Err(XmlParseError {
                message: format!("error on line 1: unclosed tag <{top}>"),
            });
        }
        if parser.roots_closed != 1 {
            return Err(XmlParseError {
                message: "error on line 1: document must have exactly one root element".to_string(),
            });
        }
    }
    Ok(parser.tree)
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

fn is_ncname_start(c: char) -> bool {
    c.is_ascii_alphabetic()
        || c == '_'
        || (!c.is_ascii()
            && c != '\u{FFFD}'
            && !matches!(
                c as u32,
                0x0000..=0x00BF | 0x00D7 | 0x00F7 | 0x0300..=0x036F | 0x2000..=0x200B | 0x200E..=0x206F
            ))
}

fn is_ncname_char(c: char) -> bool {
    is_ncname_start(c)
        || c.is_ascii_digit()
        || matches!(c, '-' | '.' | '\u{00B7}')
        || (!c.is_ascii() && matches!(c as u32, 0x0300..=0x036F | 0x203F..=0x2040))
}

fn is_name_start(c: char) -> bool {
    c == ':' || is_ncname_start(c)
}

fn is_name_char(c: char) -> bool {
    c == ':' || is_ncname_char(c)
}

fn is_valid_ncname(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    is_ncname_start(first) && chars.all(is_ncname_char)
}

fn is_valid_qname(s: &str) -> bool {
    match s.split_once(':') {
        Some((p, l)) => is_valid_ncname(p) && is_valid_ncname(l),
        None => is_valid_ncname(s),
    }
}

fn is_valid_bang_decl(s: &str) -> bool {
    for kw in [
        "<!DOCTYPE",
        "<!ELEMENT",
        "<!ATTLIST",
        "<!ENTITY",
        "<!NOTATION",
    ] {
        if let Some(rest) = s.strip_prefix(kw) {
            if rest.as_bytes().first().is_some_and(|&b| is_xml_ws(b)) {
                return true;
            }
        }
    }
    false
}

impl<'a> XmlParser<'a> {
    fn rest(&self) -> &'a str {
        &self.src[self.pos..]
    }

    fn failed(&self) -> bool {
        self.strict && self.error.is_some()
    }

    fn fail(&mut self, msg: impl Into<String>) {
        if self.strict && self.error.is_none() {
            self.error = Some(msg.into());
        }
    }

    fn current_parent(&self) -> NodeId {
        self.stack
            .last()
            .map(|(_, insert_parent, _, _)| *insert_parent)
            .unwrap_or_else(|| self.tree.document())
    }

    fn skip_ws(&mut self) -> usize {
        let start = self.pos;
        while self.pos < self.bytes.len() && is_xml_ws(self.bytes[self.pos]) {
            self.pos += 1;
        }
        self.pos - start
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
        if self.pos >= self.bytes.len() {
            if self.strict {
                self.fail("error on line 1: unterminated quoted literal");
                return None;
            }
            return Some(&self.src[start..self.pos]);
        }
        let val = &self.src[start..self.pos];
        self.pos += 1;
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
        while self.pos < self.bytes.len() && self.node_count < MAX_XML_NODES && !self.failed() {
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
                    self.parse_bang_decl();
                } else if self.starts_with("</") {
                    self.parse_end_tag();
                } else {
                    self.parse_start_tag();
                }
            } else {
                self.parse_text();
            }
        }
        if self.strict
            && self.error.is_none()
            && self.pos < self.bytes.len()
            && self.node_count >= MAX_XML_NODES
        {
            self.fail("error on line 1: XML node limit exceeded");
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
            self.fail("error on line 1: unclosed XML comment");
            self.pos = self.bytes.len();
            self.bytes.len()
        };
        let body = &self.src[start..end];
        if self.strict && (body.contains("--") || body.ends_with('-')) {
            self.fail("error on line 1: '--' is not permitted inside XML comment");
            return;
        }
        let contents = body.to_string();
        let node = self.tree.new_node(NodeData::Comment { contents });
        self.node_count += 1;
        let parent = self.current_parent();
        self.tree.append_child(parent, node);
    }

    fn parse_cdata(&mut self) {
        self.pos += 9; // skip "<![CDATA["
        if self.strict && self.stack.is_empty() {
            self.fail("error on line 1: CDATA section outside root element");
            return;
        }
        let start = self.pos;
        let end = if let Some(idx) = self.rest().find("]]>") {
            let e = start + idx;
            self.pos = e + 3;
            e
        } else {
            self.fail("error on line 1: unclosed CDATA section");
            self.pos = self.bytes.len();
            self.bytes.len()
        };
        if !self.stack.is_empty() {
            let node = self.tree.new_node(NodeData::Text {
                contents: self.src[start..end].to_string(),
            });
            self.tree.mark_cdata(node);
            self.node_count += 1;
            let parent = self.current_parent();
            self.tree.append_child(parent, node);
        }
    }

    fn parse_pi(&mut self) {
        self.pos += 2; // skip "<?"
        let Some(target) = self.read_name() else {
            if self.strict {
                self.fail("error on line 1: invalid processing instruction target");
                return;
            }
            if let Some(idx) = self.rest().find("?>") {
                self.pos += idx + 2;
            } else {
                self.pos = self.bytes.len();
            }
            return;
        };
        let target = target.to_string();
        let ws = self.skip_ws();
        let Some(idx) = self.rest().find("?>") else {
            self.fail("error on line 1: unclosed processing instruction");
            self.pos = self.bytes.len();
            return;
        };
        if self.strict && idx > 0 && ws == 0 {
            self.fail("error on line 1: missing whitespace in processing instruction");
            return;
        }
        let start = self.pos;
        let end = start + idx;
        self.pos = end + 2;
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
        if self.strict && (!self.stack.is_empty() || self.roots_closed > 0 || self.has_doctype) {
            self.fail("error on line 1: misplaced DOCTYPE declaration");
            return;
        }
        self.pos += 9; // skip "<!DOCTYPE"
        let ws0 = self.skip_ws();
        if self.strict && ws0 == 0 {
            self.fail("error on line 1: missing whitespace after DOCTYPE");
            return;
        }
        let name = self.read_name().unwrap_or("").to_string();
        if self.strict && !is_valid_qname(&name) {
            self.fail("error on line 1: invalid DOCTYPE name");
            return;
        }
        let ws1 = self.skip_ws();
        let mut public_id = String::new();
        let mut system_id = String::new();
        if ws1 > 0
            && self.starts_with("PUBLIC")
            && self.bytes.get(self.pos + 6).is_some_and(|&b| is_xml_ws(b))
        {
            self.pos += 6;
            self.skip_ws();
            match self.read_quoted() {
                Some(p) => public_id = p.to_string(),
                None if self.strict => {
                    self.fail("error on line 1: expected quoted PUBLIC identifier");
                    return;
                }
                None => {}
            }
            let ws2 = self.skip_ws();
            if self.strict && ws2 == 0 {
                self.fail("error on line 1: missing SYSTEM literal after PUBLIC identifier");
                return;
            }
            match self.read_quoted() {
                Some(s) => system_id = s.to_string(),
                None if self.strict => {
                    self.fail("error on line 1: expected quoted SYSTEM identifier after PUBLIC");
                    return;
                }
                None => {}
            }
        } else if ws1 > 0
            && self.starts_with("SYSTEM")
            && self.bytes.get(self.pos + 6).is_some_and(|&b| is_xml_ws(b))
        {
            self.pos += 6;
            self.skip_ws();
            match self.read_quoted() {
                Some(s) => system_id = s.to_string(),
                None if self.strict => {
                    self.fail("error on line 1: expected quoted SYSTEM identifier");
                    return;
                }
                None => {}
            }
        }
        if public_id.contains("XHTML") || system_id.contains("xhtml") {
            self.is_xhtml_dtd = true;
        }
        self.skip_ws();
        if self.bytes.get(self.pos) == Some(&b'[') {
            self.pos += 1;
            self.parse_internal_subset();
            if self.failed() {
                return;
            }
            self.skip_ws();
        }
        if self.strict {
            if self.bytes.get(self.pos) != Some(&b'>') {
                self.fail("error on line 1: malformed DOCTYPE declaration");
                return;
            }
            self.pos += 1;
        } else {
            while self.pos < self.bytes.len() && self.bytes[self.pos] != b'>' {
                self.pos += 1;
            }
            if self.pos < self.bytes.len() {
                self.pos += 1;
            }
        }
        self.has_doctype = true;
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
        while self.pos < self.bytes.len() && !self.failed() {
            self.skip_ws();
            if self.pos >= self.bytes.len() {
                self.fail("error on line 1: unclosed DOCTYPE internal subset");
                return;
            }
            if self.bytes[self.pos] == b']' {
                self.pos += 1;
                return;
            }
            if self.starts_with("<!--") {
                self.pos += 4;
                if let Some(idx) = self.rest().find("-->") {
                    self.pos += idx + 3;
                } else {
                    self.fail("error on line 1: unclosed comment in DOCTYPE");
                    self.pos = self.bytes.len();
                    return;
                }
            } else if self.starts_with("<?") {
                self.pos += 2;
                if let Some(idx) = self.rest().find("?>") {
                    self.pos += idx + 2;
                } else {
                    self.fail("error on line 1: unclosed PI in DOCTYPE");
                    self.pos = self.bytes.len();
                    return;
                }
            } else if self.starts_with("<!ENTITY")
                && self.bytes.get(self.pos + 8).is_some_and(|&b| is_xml_ws(b))
            {
                self.pos += 8;
                self.skip_ws();
                let is_param = self.bytes.get(self.pos) == Some(&b'%');
                if is_param {
                    self.pos += 1;
                    self.skip_ws();
                }
                let ent_name = self.read_name().map(str::to_string);
                self.skip_ws();
                if !is_param {
                    if let Some(k) = ent_name {
                        if let Some(v) = self.read_quoted().map(str::to_string) {
                            if v.len() > MAX_ENTITY_VALUE_BYTES {
                                self.fail("error on line 1: entity value exceeds limit");
                                return;
                            }
                            if !self.entities.contains_key(&k) {
                                if self.entities.len() >= MAX_CUSTOM_ENTITIES {
                                    self.fail("error on line 1: too many DOCTYPE entities");
                                    return;
                                }
                                self.entities.insert(k, v);
                            }
                        } else if self.failed() {
                            return;
                        }
                    }
                }
                if !self.skip_to_gt() && self.strict {
                    self.fail("error on line 1: unclosed <!ENTITY> declaration");
                    return;
                }
            } else if self.bytes[self.pos] == b'<' {
                if !self.skip_to_gt() && self.strict {
                    self.fail("error on line 1: unclosed declaration in DOCTYPE");
                    return;
                }
            } else if self.bytes[self.pos] == b'"' || self.bytes[self.pos] == b'\'' {
                if self.read_quoted().is_none() && self.strict {
                    return;
                }
            } else if self.bytes[self.pos] == b'%' {
                // Parameter entity reference (`%name;`) inside DOCTYPE internal subset.
                self.pos += 1;
                let _ = self.read_name();
                if self.bytes.get(self.pos) == Some(&b';') {
                    self.pos += 1;
                } else if self.strict {
                    self.fail("error on line 1: malformed parameter entity in DOCTYPE");
                    return;
                }
            } else if self.strict {
                self.fail("error on line 1: unexpected token in DOCTYPE internal subset");
                return;
            } else {
                let step = self.rest().chars().next().map_or(1, char::len_utf8);
                self.pos += step;
            }
        }
        if self.strict && !self.failed() {
            self.fail("error on line 1: unclosed DOCTYPE internal subset");
        }
    }

    fn skip_to_gt(&mut self) -> bool {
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
                return true;
            }
        }
        false
    }

    fn parse_bang_decl(&mut self) {
        if self.strict && !is_valid_bang_decl(self.rest()) {
            self.fail("error on line 1: invalid XML markup declaration");
            return;
        }
        if !self.skip_to_gt() && self.strict {
            self.fail("error on line 1: unclosed XML markup declaration");
        }
    }

    fn parse_start_tag(&mut self) {
        let tag_start = self.pos;
        self.pos += 1; // skip '<'
        if self.strict && self.stack.is_empty() && self.roots_closed > 0 {
            self.fail("error on line 1: extra content after root element");
            return;
        }
        let Some(raw_name) = self.read_name() else {
            if self.strict {
                self.fail("error on line 1: invalid start tag name");
                return;
            }
            if !self.stack.is_empty() {
                let parent = self.current_parent();
                self.tree.append_text(parent, "<");
            }
            return;
        };
        let raw_name = raw_name.to_string();
        if self.strict
            && (!is_valid_qname(&raw_name) || raw_name == "xmlns" || raw_name.starts_with("xmlns:"))
        {
            self.fail(format!(
                "error on line 1: invalid element name '{raw_name}'"
            ));
            return;
        }

        let mut raw_attrs: Vec<(String, String)> = Vec::new();
        let mut seen_attrs: HashSet<String> = HashSet::new();
        let mut self_closing = false;
        loop {
            let ws = self.skip_ws();
            if self.pos >= self.bytes.len() {
                self.fail("error on line 1: unclosed start tag");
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
            if self.strict && ws == 0 {
                self.fail("error on line 1: missing whitespace between attributes");
                return;
            }
            let Some(aname) = self.read_name() else {
                if self.strict {
                    self.fail("error on line 1: invalid attribute name");
                    return;
                }
                let step = self.rest().chars().next().map_or(1, char::len_utf8);
                self.pos += step;
                if self.pos - tag_start > 1_000_000 {
                    break;
                }
                continue;
            };
            let aname = aname.to_string();
            if self.strict && !is_valid_qname(&aname) {
                self.fail(format!("error on line 1: invalid attribute name '{aname}'"));
                return;
            }
            if !seen_attrs.insert(aname.clone()) && self.strict {
                self.fail(format!("error on line 1: duplicate attribute '{aname}'"));
                return;
            }
            self.skip_ws();
            let aval = if self.bytes.get(self.pos) == Some(&b'=') {
                self.pos += 1;
                self.skip_ws();
                if let Some(qval) = self.read_quoted() {
                    if self.strict && qval.contains('<') {
                        self.fail("error on line 1: '<' not allowed in attribute value");
                        return;
                    }
                    let decoded = self.decode_entities(qval, true, 0);
                    if self.failed() {
                        return;
                    }
                    decoded
                } else {
                    if self.strict {
                        self.fail("error on line 1: attribute value must be quoted");
                        return;
                    }
                    String::new()
                }
            } else {
                if self.strict {
                    self.fail(format!(
                        "error on line 1: missing '=' after attribute '{aname}'"
                    ));
                    return;
                }
                String::new()
            };
            if !raw_attrs.iter().any(|(k, _)| k == &aname) {
                raw_attrs.push((aname, aval));
            }
        }
        if self.failed() {
            return;
        }

        // 1. Collect xmlns declarations into this element's namespace scope.
        let mut ns_frame: HashMap<Option<String>, String> = HashMap::new();
        for (aname, aval) in &raw_attrs {
            if aname == "xmlns" {
                if self.strict && (aval == XML_NS || aval == XMLNS_NS) {
                    self.fail("error on line 1: reserved namespace bound as default");
                    return;
                }
                ns_frame.insert(None, aval.clone());
            } else if let Some(pfx) = aname.strip_prefix("xmlns:") {
                if self.strict
                    && (pfx == "xmlns"
                        || (pfx == "xml" && aval != XML_NS)
                        || (pfx != "xml" && aval == XML_NS)
                        || aval == XMLNS_NS
                        || aval.is_empty())
                {
                    self.fail(format!(
                        "error on line 1: invalid namespace binding '{aname}'"
                    ));
                    return;
                }
                if !pfx.is_empty() {
                    ns_frame.insert(Some(pfx.to_string()), aval.clone());
                }
            }
        }

        // 2. Build element QualName (case-sensitive!) and validate prefix binding.
        let (el_prefix, el_local, el_ns) = match raw_name.split_once(':') {
            Some((pfx, loc)) if !pfx.is_empty() && !loc.is_empty() => {
                let uri = self.lookup_ns_with_frame(&ns_frame, Some(pfx));
                if self.strict && uri.is_none() {
                    self.fail(format!("error on line 1: unbound namespace prefix '{pfx}'"));
                    return;
                }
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
        let mut seen_expanded: HashSet<(String, String)> = HashSet::new();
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
                if self.strict && uri.is_none() {
                    self.fail(format!(
                        "error on line 1: unbound attribute namespace prefix '{pfx}'"
                    ));
                    return;
                }
                let ns_s = uri.unwrap_or_default();
                if self.strict && !seen_expanded.insert((ns_s.clone(), loc.to_string())) {
                    self.fail(format!(
                        "error on line 1: duplicate expanded attribute '{{{ns_s}}}{loc}'"
                    ));
                    return;
                }
                QualName::new(
                    Some(Prefix::from(pfx)),
                    Namespace::from(ns_s),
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

        if self_closing {
            if self.stack.is_empty() {
                self.roots_closed += 1;
            }
        } else if self.stack.len() >= MAX_XML_DEPTH {
            self.fail("error on line 1: maximum XML nesting depth exceeded");
        } else {
            self.stack
                .push((elem_id, insert_parent, raw_name, ns_frame));
        }
    }

    fn parse_end_tag(&mut self) {
        self.pos += 2; // skip "</"
        if self.strict && self.bytes.get(self.pos).is_some_and(|&b| is_xml_ws(b)) {
            self.fail("error on line 1: unexpected whitespace after '</'");
            return;
        }
        let raw_name = self.read_name().unwrap_or("").to_string();
        if self.strict {
            if !is_valid_qname(&raw_name) {
                self.fail("error on line 1: invalid closing tag name");
                return;
            }
            self.skip_ws();
            if self.bytes.get(self.pos) != Some(&b'>') {
                self.fail("error on line 1: expected '>' to close end tag");
                return;
            }
            self.pos += 1;
            match self.stack.pop() {
                Some((_, _, open, _)) if open == raw_name => {
                    if self.stack.is_empty() {
                        self.roots_closed += 1;
                    }
                }
                Some((_, _, open, _)) => {
                    self.fail(format!(
                        "error on line 1: opening and ending tag mismatch: {open} and {raw_name}"
                    ));
                }
                None => {
                    self.fail(format!("error on line 1: extra closing tag </{raw_name}>"));
                }
            }
            return;
        }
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
            if self.stack.is_empty() {
                self.roots_closed += 1;
            }
        }
    }

    fn parse_text(&mut self) {
        let start = self.pos;
        while self.pos < self.bytes.len() && self.bytes[self.pos] != b'<' {
            self.pos += 1;
        }
        let raw = &self.src[start..self.pos];
        if raw.is_empty() {
            return;
        }
        if self.stack.is_empty() {
            if self.strict && raw.bytes().any(|b| !is_xml_ws(b)) {
                self.fail("error on line 1: text content outside root element");
            }
            return;
        }
        let decoded = if raw.contains('&') {
            self.decode_entities(raw, false, 0)
        } else {
            if self.strict {
                self.entity_bytes_used = self.entity_bytes_used.saturating_add(raw.len());
                if self.entity_bytes_used > MAX_ENTITY_EXPAND_BYTES {
                    self.fail("error on line 1: expanded XML text exceeds limit");
                    return;
                }
            }
            raw.to_string()
        };
        if self.failed() {
            return;
        }
        if !decoded.is_empty() {
            let parent = self.current_parent();
            self.tree.append_text(parent, &decoded);
            self.node_count += 1;
        }
    }

    fn decode_entities(&mut self, input: &str, is_attr: bool, depth: usize) -> String {
        let mut out = String::with_capacity(input.len().min(64 * 1024));
        let bytes = input.as_bytes();
        let mut i = 0usize;
        while i < bytes.len() && !self.failed() {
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
                        if let Some(ch) = decode_char_ref(ent, self.strict) {
                            self.entity_bytes_used =
                                self.entity_bytes_used.saturating_add(ch.len_utf8());
                            if self.strict && self.entity_bytes_used > MAX_ENTITY_EXPAND_BYTES {
                                self.fail("error on line 1: expanded XML content exceeds limit");
                                return out;
                            }
                            out.push(ch);
                            i = semi + 1;
                            continue;
                        }
                        if let Some(rep) = decode_predefined_entity(ent, self.is_xhtml_dtd) {
                            self.entity_bytes_used =
                                self.entity_bytes_used.saturating_add(rep.len());
                            if self.strict && self.entity_bytes_used > MAX_ENTITY_EXPAND_BYTES {
                                self.fail("error on line 1: expanded XML content exceeds limit");
                                return out;
                            }
                            out.push_str(rep);
                            i = semi + 1;
                            continue;
                        }
                        if let Some(val) = self.entities.get(ent).cloned() {
                            if depth >= MAX_ENTITY_EXPAND_DEPTH {
                                self.fail("error on line 1: entity expansion nesting limit");
                                return out;
                            }
                            self.entity_bytes_used =
                                self.entity_bytes_used.saturating_add(val.len());
                            if self.entity_bytes_used > MAX_ENTITY_EXPAND_BYTES {
                                self.fail("error on line 1: entity expansion bomb blocked");
                                return out;
                            }
                            let expanded = self.decode_entities(&val, is_attr, depth + 1);
                            out.push_str(&expanded);
                            i = semi + 1;
                            continue;
                        }
                    }
                }
                if self.strict {
                    self.fail("error on line 1: undefined or malformed XML entity reference");
                    return out;
                }
            }
            let ch = input[i..].chars().next().unwrap_or('\0');
            if self.strict {
                self.entity_bytes_used = self.entity_bytes_used.saturating_add(ch.len_utf8());
                if self.entity_bytes_used > MAX_ENTITY_EXPAND_BYTES {
                    self.fail("error on line 1: expanded XML content exceeds limit");
                    return out;
                }
            }
            out.push(ch);
            i += ch.len_utf8();
        }
        out
    }
}

fn decode_char_ref(ent: &str, strict: bool) -> Option<char> {
    let rest = ent.strip_prefix('#')?;
    let cp = if let Some(hex) = rest.strip_prefix('x') {
        if hex.is_empty() || !hex.bytes().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        u32::from_str_radix(hex, 16).ok()?
    } else if !strict && rest.starts_with('X') {
        let hex = &rest[1..];
        if hex.is_empty() || !hex.bytes().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        u32::from_str_radix(hex, 16).ok()?
    } else {
        if rest.is_empty() || !rest.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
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
        let dom = parse_xml_strict(src).expect("valid XML must parse strictly");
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
        // CDATA node identity is preserved for XMLSerializer round-trip.
        let p_kids = dom.children(p_id);
        assert!(p_kids.iter().any(|&c| dom.is_cdata(c)));
        assert!(dom
            .serialize_xml(p_id)
            .contains("<![CDATA[<raw>&not-ent;]]>"));
    }

    #[test]
    fn strict_xml_rejects_malformed_namespaces_entities_and_bombs() {
        assert!(parse_xml_strict("<foo>&times;</foo>").is_err());
        assert!(parse_xml_strict("<span x:test=\"1\">a</span>").is_err());
        assert!(parse_xml_strict(
            "<!DOCTYPE html PUBLIC \"-//W3C//DTD XHTML 1.0 Strict//EN\"><html/>"
        )
        .is_err());
        assert!(parse_xml_strict("<unclosed>").is_err());
        assert!(parse_xml_strict("<a/><b/>").is_err());
        assert!(parse_xml_strict("<!-- bad -- comment --><a/>").is_err());
        assert!(parse_xml_strict("<a x=\"1\" x=\"2\"/>").is_err());

        // Entity bomb (>4 MiB) & oversized entity value (>4096B) & deep nesting (>512).
        let big = "A".repeat(4000);
        let refs = "&big;".repeat(1200);
        assert!(parse_xml_strict(&format!(
            "<!DOCTYPE r [<!ENTITY big \"{big}\">]><r>{refs}</r>"
        ))
        .is_err());
        let huge = "B".repeat(5000);
        assert!(parse_xml_strict(&format!(
            "<!DOCTYPE r [<!ENTITY huge \"{huge}\">]><r>&huge;</r>"
        ))
        .is_err());
        let deep = format!("{}{}", "<a>".repeat(600), "</a>".repeat(600));
        assert!(parse_xml_strict(&deep).is_err());

        // parse_xml_with_error_doc wraps failure into <parsererror xmlns="..."/>.
        let err_dom = parse_xml_with_error_doc("<broken>");
        let pe = err_dom.query_selector("parsererror").unwrap().unwrap();
        assert_eq!(
            err_dom
                .get_node(pe)
                .unwrap()
                .as_element()
                .unwrap()
                .ns
                .as_str(),
            XML_PARSERERROR_NS
        );
    }

    #[test]
    fn utf8_doctype_and_lenient_start_tag_do_not_panic() {
        // M3 regression: multi-byte UTF-8 chars in DOCTYPE internal subset or
        // lenient start-tag attribute recovery must advance by `char::len_utf8()`,
        // never slicing mid-codepoint.
        assert!(parse_xml_strict("<!DOCTYPE r [中]><r/>").is_err());
        let len_dt = parse_xml("<!DOCTYPE r [中]><r/>");
        assert!(len_dt.query_selector("r").unwrap().is_some());

        assert!(parse_xml_strict("<a \u{00A0}/>").is_err());
        let len_attr = parse_xml("<a \u{00A0}/>");
        assert!(len_attr.query_selector("a").unwrap().is_some());

        assert!(parse_xml_strict("<!DOCTYPE r [%pe;]><r/>").is_ok());
    }

    #[test]
    fn strict_xml_rejects_node_limit_overflow_instead_of_truncating() {
        let mut xml = String::with_capacity(MAX_XML_NODES * 4 + 16);
        xml.push_str("<r>");
        for _ in 0..=MAX_XML_NODES {
            xml.push_str("<a/>");
        }
        xml.push_str("</r>");
        let Err(err) = parse_xml_strict(&xml) else {
            panic!("strict XML exceeding MAX_XML_NODES must fail");
        };
        assert!(
            err.message.contains("node limit"),
            "expected node limit diagnostic, got: {}",
            err.message
        );
    }
}
