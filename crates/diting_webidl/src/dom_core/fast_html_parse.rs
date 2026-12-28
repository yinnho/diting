//! Single-pass direct-into-[`DomTree`] fast HTML fragment & detached document parser.
//!
//! Handles clean, balanced, standard HTML fragments (e.g. TodoMVC templates,
//! SPA component renders, `DOMParser.parseFromString(..., "text/html")`) in a
//! single byte scan without constructing an intermediate `html5ever` `DomTree`
//! or running `import_children_from`.
//!
//! On **any** HTML5 edge case (comments, doctypes in fragments, CDATA/PI,
//! special/table/form/select/script/style/template/SVG/MathML tags, unclosed or
//! misnested tags, implicit-close pairs like `<p><div>` or `<a><a>`, non-void
//! `/>`, NUL bytes, duplicate attributes, or unknown/ambiguous named entities),
//! cleanly removes its temporary detached `DocumentFragment` and returns `None`
//! so the caller falls back to full `html5ever` parsing with 100% spec parity.

use std::cell::RefCell;
use std::sync::OnceLock;

use diting_dom::diting_html5ever::{LocalName, Namespace, QualName, local_name};
use diting_dom::tree::Attribute;
use diting_dom::{DomTree, NodeData, NodeId};

use crate::layout_host::DomDetachedHtmlResult;

const HTML_NS_STR: &str = "http://www.w3.org/1999/xhtml";
const MAX_NESTING_DEPTH: usize = 128;

#[derive(Clone, Copy)]
struct InlineTag {
    buf: [u8; 32],
    len: u8,
}

impl InlineTag {
    #[inline]
    fn from_bytes(b: &[u8]) -> Self {
        let mut buf = [0u8; 32];
        buf[..b.len()].copy_from_slice(b);
        Self {
            buf,
            len: b.len() as u8,
        }
    }

    #[inline]
    fn as_str(&self) -> &str {
        // SAFETY: callers only populate ASCII-lowercased UTF-8 bytes from `name_buf`.
        unsafe { std::str::from_utf8_unchecked(&self.buf[..self.len as usize]) }
    }
}

/// Compile-time static `LocalName` atom lookup for the hottest HTML tag and
/// attribute names, avoiding dynamic string-interner hash lookups on 99% of
/// TodoMVC / SPA markup.
#[inline]
fn fast_local_name(s: &str) -> LocalName {
    match s {
        "div" => local_name!("div"),
        "span" => local_name!("span"),
        "li" => local_name!("li"),
        "ul" => local_name!("ul"),
        "ol" => local_name!("ol"),
        "p" => local_name!("p"),
        "a" => local_name!("a"),
        "input" => local_name!("input"),
        "label" => local_name!("label"),
        "button" => local_name!("button"),
        "section" => local_name!("section"),
        "header" => local_name!("header"),
        "footer" => local_name!("footer"),
        "main" => local_name!("main"),
        "nav" => local_name!("nav"),
        "article" => local_name!("article"),
        "aside" => local_name!("aside"),
        "h1" => local_name!("h1"),
        "h2" => local_name!("h2"),
        "h3" => local_name!("h3"),
        "h4" => local_name!("h4"),
        "h5" => local_name!("h5"),
        "h6" => local_name!("h6"),
        "strong" => local_name!("strong"),
        "em" => local_name!("em"),
        "b" => local_name!("b"),
        "i" => local_name!("i"),
        "small" => local_name!("small"),
        "code" => local_name!("code"),
        "br" => local_name!("br"),
        "hr" => local_name!("hr"),
        "img" => local_name!("img"),
        "class" => local_name!("class"),
        "id" => local_name!("id"),
        "type" => local_name!("type"),
        "value" => local_name!("value"),
        "name" => local_name!("name"),
        "href" => local_name!("href"),
        "src" => local_name!("src"),
        "style" => local_name!("style"),
        "checked" => local_name!("checked"),
        "disabled" => local_name!("disabled"),
        "placeholder" => local_name!("placeholder"),
        "for" => local_name!("for"),
        "title" => local_name!("title"),
        "role" => local_name!("role"),
        "tabindex" => local_name!("tabindex"),
        "rel" => local_name!("rel"),
        "alt" => local_name!("alt"),
        "width" => local_name!("width"),
        "height" => local_name!("height"),
        "target" => local_name!("target"),
        "hidden" => local_name!("hidden"),
        "selected" => local_name!("selected"),
        "readonly" => local_name!("readonly"),
        "required" => local_name!("required"),
        "data-id" => {
            static A: OnceLock<LocalName> = OnceLock::new();
            A.get_or_init(|| LocalName::from("data-id")).clone()
        }
        "data-priority" => {
            static A: OnceLock<LocalName> = OnceLock::new();
            A.get_or_init(|| LocalName::from("data-priority")).clone()
        }
        "data-index" => {
            static A: OnceLock<LocalName> = OnceLock::new();
            A.get_or_init(|| LocalName::from("data-index")).clone()
        }
        "data-action" => {
            static A: OnceLock<LocalName> = OnceLock::new();
            A.get_or_init(|| LocalName::from("data-action")).clone()
        }
        "data-state" => {
            static A: OnceLock<LocalName> = OnceLock::new();
            A.get_or_init(|| LocalName::from("data-state")).clone()
        }
        "data-value" => {
            static A: OnceLock<LocalName> = OnceLock::new();
            A.get_or_init(|| LocalName::from("data-value")).clone()
        }
        "data-key" => {
            static A: OnceLock<LocalName> = OnceLock::new();
            A.get_or_init(|| LocalName::from("data-key")).clone()
        }
        "data-item" => {
            static A: OnceLock<LocalName> = OnceLock::new();
            A.get_or_init(|| LocalName::from("data-item")).clone()
        }
        "data-testid" => {
            static A: OnceLock<LocalName> = OnceLock::new();
            A.get_or_init(|| LocalName::from("data-testid")).clone()
        }
        "aria-label" => {
            static A: OnceLock<LocalName> = OnceLock::new();
            A.get_or_init(|| LocalName::from("aria-label")).clone()
        }
        "aria-hidden" => {
            static A: OnceLock<LocalName> = OnceLock::new();
            A.get_or_init(|| LocalName::from("aria-hidden")).clone()
        }
        "aria-checked" => {
            static A: OnceLock<LocalName> = OnceLock::new();
            A.get_or_init(|| LocalName::from("aria-checked")).clone()
        }
        "aria-expanded" => {
            static A: OnceLock<LocalName> = OnceLock::new();
            A.get_or_init(|| LocalName::from("aria-expanded")).clone()
        }
        "aria-selected" => {
            static A: OnceLock<LocalName> = OnceLock::new();
            A.get_or_init(|| LocalName::from("aria-selected")).clone()
        }
        "aria-disabled" => {
            static A: OnceLock<LocalName> = OnceLock::new();
            A.get_or_init(|| LocalName::from("aria-disabled")).clone()
        }
        "aria-controls" => {
            static A: OnceLock<LocalName> = OnceLock::new();
            A.get_or_init(|| LocalName::from("aria-controls")).clone()
        }
        "aria-describedby" => {
            static A: OnceLock<LocalName> = OnceLock::new();
            A.get_or_init(|| LocalName::from("aria-describedby"))
                .clone()
        }
        "aria-labelledby" => {
            static A: OnceLock<LocalName> = OnceLock::new();
            A.get_or_init(|| LocalName::from("aria-labelledby")).clone()
        }
        "aria-current" => {
            static A: OnceLock<LocalName> = OnceLock::new();
            A.get_or_init(|| LocalName::from("aria-current")).clone()
        }
        "autocomplete" => {
            static A: OnceLock<LocalName> = OnceLock::new();
            A.get_or_init(|| LocalName::from("autocomplete")).clone()
        }
        "autofocus" => {
            static A: OnceLock<LocalName> = OnceLock::new();
            A.get_or_init(|| LocalName::from("autofocus")).clone()
        }
        _ => LocalName::from(s),
    }
}

#[inline]
fn html_ns() -> Namespace {
    static NS: OnceLock<Namespace> = OnceLock::new();
    NS.get_or_init(|| Namespace::from(HTML_NS_STR)).clone()
}

#[inline]
fn empty_ns() -> Namespace {
    static NS: OnceLock<Namespace> = OnceLock::new();
    NS.get_or_init(|| Namespace::from("")).clone()
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct FastParseStats {
    pub(crate) has_named_attr: bool,
}

#[inline]
fn is_ascii_ws(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0C)
}

/// Returns `true` when `local` is a safe HTML container element for fast
/// fragment parsing (no special HTML5 tokenizer/insertion-mode state).
#[inline]
fn is_safe_context_tag(local: &str) -> bool {
    !matches!(
        local,
        "html"
            | "head"
            | "frameset"
            | "frame"
            | "noframes"
            | "iframe"
            | "script"
            | "style"
            | "template"
            | "svg"
            | "math"
            | "table"
            | "caption"
            | "colgroup"
            | "col"
            | "thead"
            | "tbody"
            | "tfoot"
            | "tr"
            | "td"
            | "th"
            | "form"
            | "select"
            | "optgroup"
            | "option"
            | "textarea"
            | "title"
            | "noscript"
            | "noembed"
            | "plaintext"
            | "xmp"
            | "listing"
            | "pre"
            | "object"
            | "embed"
            | "ruby"
            | "rt"
            | "rp"
            | "p"
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TagClass {
    Normal,
    Void,
    Reject,
}

#[inline]
fn classify_tag(tag: &str) -> TagClass {
    match tag {
        // Safe HTML void elements (no special parser reactions).
        "area" | "br" | "hr" | "img" | "input" | "param" | "source" | "track" | "wbr" => {
            TagClass::Void
        }
        // Special HTML5 tree-builder / rawtext / foreign / active tags:
        // always defer to html5ever.
        "html" | "head" | "body" | "frameset" | "frame" | "noframes" | "iframe" | "script"
        | "style" | "template" | "svg" | "math" | "table" | "caption" | "colgroup" | "col"
        | "thead" | "tbody" | "tfoot" | "tr" | "td" | "th" | "form" | "select" | "optgroup"
        | "option" | "textarea" | "title" | "noscript" | "noembed" | "plaintext" | "xmp"
        | "listing" | "pre" | "base" | "basefont" | "bgsound" | "link" | "meta" | "object"
        | "embed" | "applet" | "marquee" | "isindex" | "keygen" | "image" | "nobr" | "ruby"
        | "rt" | "rp" | "rb" | "rtc" | "menuitem" => TagClass::Reject,
        _ => TagClass::Normal,
    }
}

/// Elements that implicitly close an open `<p>` element in HTML5 tree building.
#[inline]
fn closes_open_p(tag: &str) -> bool {
    matches!(
        tag,
        "address"
            | "article"
            | "aside"
            | "blockquote"
            | "details"
            | "dialog"
            | "dir"
            | "div"
            | "dl"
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
            | "main"
            | "menu"
            | "nav"
            | "ol"
            | "p"
            | "pre"
            | "search"
            | "section"
            | "summary"
            | "table"
            | "ul"
    )
}

#[inline]
fn is_heading(tag: &str) -> bool {
    matches!(tag, "h1" | "h2" | "h3" | "h4" | "h5" | "h6")
}

/// Check HTML5 implicit-close conflicts against currently open ancestor tags.
#[inline]
fn has_implicit_close_conflict(
    open_tags: &[InlineTag],
    tag: &str,
    open_p: u32,
    open_a: u32,
    open_btn: u32,
    open_heading: u32,
) -> bool {
    if open_tags.is_empty() {
        return false;
    }
    if open_p > 0 && closes_open_p(tag) {
        return true;
    }
    match tag {
        "a" => open_a > 0,
        "button" => open_btn > 0,
        "li" => {
            for t in open_tags.iter().rev() {
                let s = t.as_str();
                if s == "li" {
                    return true;
                }
                if s == "ul" || s == "ol" || s == "menu" {
                    break;
                }
            }
            false
        }
        "dd" | "dt" => {
            for t in open_tags.iter().rev() {
                let s = t.as_str();
                if s == "dd" || s == "dt" {
                    return true;
                }
                if s == "dl" {
                    break;
                }
            }
            false
        }
        t if open_heading > 0 && is_heading(t) => true,
        _ => false,
    }
}

/// Decode common HTML5 character references and normalize `\r\n`/`\r` -> `\n`.
/// Caller guarantees `raw` contains no NUL bytes. Returns `None` on any entity
/// outside the exact fast table so callers fall back cleanly to `html5ever`.
fn decode_html_text(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    if !bytes.iter().any(|&b| b == b'&' || b == b'\r') {
        return Some(raw.to_string());
    }
    let mut out = String::with_capacity(raw.len());
    let mut i = 0usize;
    let mut seg_start = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\r' {
            out.push_str(&raw[seg_start..i]);
            out.push('\n');
            i += 1;
            if i < bytes.len() && bytes[i] == b'\n' {
                i += 1;
            }
            seg_start = i;
            continue;
        }
        if b != b'&' {
            i += 1;
            continue;
        }
        // Literal '&' when at EOF or not followed by '#' or ASCII letter.
        let next = bytes.get(i + 1).copied();
        let Some(nb) = next else {
            i += 1;
            continue;
        };
        if nb != b'#' && !nb.is_ascii_alphabetic() {
            i += 1;
            continue;
        }
        // Must have a ';' within 16 bytes for fast entities; else bail to html5ever.
        let scan_end = (i + 16).min(bytes.len());
        let semi_rel = bytes[i + 1..scan_end].iter().position(|&c| c == b';')?;
        let semi = i + 1 + semi_rel;
        let ent = &raw[i + 1..semi];
        let ch: char = if let Some(num) = ent.strip_prefix('#') {
            let cp = if let Some(hex) = num.strip_prefix('x').or_else(|| num.strip_prefix('X')) {
                if hex.is_empty() || hex.len() > 6 || !hex.bytes().all(|c| c.is_ascii_hexdigit()) {
                    return None;
                }
                u32::from_str_radix(hex, 16).ok()?
            } else {
                if num.is_empty() || num.len() > 7 || !num.bytes().all(|c| c.is_ascii_digit()) {
                    return None;
                }
                num.parse::<u32>().ok()?
            };
            // Defer NUL, Windows-1252 C1 remaps (0x80..=0x9F), surrogates, and out-of-range.
            if cp == 0
                || (0x80..=0x9F).contains(&cp)
                || (0xD800..=0xDFFF).contains(&cp)
                || cp > 0x10_FFFF
            {
                return None;
            }
            char::from_u32(cp)?
        } else {
            match ent {
                "amp" => '&',
                "lt" => '<',
                "gt" => '>',
                "quot" => '"',
                "apos" => '\'',
                "nbsp" => '\u{00A0}',
                _ => return None,
            }
        };
        out.push_str(&raw[seg_start..i]);
        out.push(ch);
        i = semi + 1;
        seg_start = i;
    }
    out.push_str(&raw[seg_start..]);
    Some(out)
}

const NONE_IDX: usize = usize::MAX;

struct ParsedNode {
    data: Option<NodeData>,
    parent: usize,
    first_child: usize,
    last_child: usize,
    prev_sibling: usize,
    next_sibling: usize,
    child_count: u32,
}

struct FastParseScratch {
    nodes: Vec<ParsedNode>,
    idx_stack: Vec<usize>,
    tag_stack: Vec<InlineTag>,
    ids: Vec<NodeId>,
    top_roots: Vec<NodeId>,
}

impl FastParseScratch {
    fn new() -> Self {
        Self {
            nodes: Vec::new(),
            idx_stack: Vec::with_capacity(16),
            tag_stack: Vec::with_capacity(16),
            ids: Vec::new(),
            top_roots: Vec::new(),
        }
    }

    fn reset(&mut self) {
        self.nodes.clear();
        self.idx_stack.clear();
        self.tag_stack.clear();
        self.ids.clear();
        self.top_roots.clear();
        if self.nodes.capacity() > 8192 {
            self.nodes.shrink_to(2048);
        }
        if self.ids.capacity() > 8192 {
            self.ids.shrink_to(2048);
        }
        if self.top_roots.capacity() > 4096 {
            self.top_roots.shrink_to(512);
        }
    }

    #[inline]
    fn push_node(&mut self, parent: usize, data: NodeData) -> usize {
        let idx = self.nodes.len();
        let prev_sibling = if parent != NONE_IDX {
            self.nodes[parent].last_child
        } else {
            NONE_IDX
        };
        self.nodes.push(ParsedNode {
            data: Some(data),
            parent,
            first_child: NONE_IDX,
            last_child: NONE_IDX,
            prev_sibling,
            next_sibling: NONE_IDX,
            child_count: 0,
        });
        if parent != NONE_IDX {
            if prev_sibling != NONE_IDX {
                self.nodes[prev_sibling].next_sibling = idx;
            } else {
                self.nodes[parent].first_child = idx;
            }
            self.nodes[parent].last_child = idx;
            self.nodes[parent].child_count = self.nodes[parent].child_count.saturating_add(1);
        }
        idx
    }
}

thread_local! {
    static FAST_PARSE_SCRATCH: RefCell<FastParseScratch> = RefCell::new(FastParseScratch::new());
}

fn with_fast_scratch<R>(f: impl FnOnce(&mut FastParseScratch) -> R) -> R {
    FAST_PARSE_SCRATCH.with(|cell| {
        if let Ok(mut guard) = cell.try_borrow_mut() {
            let res = f(&mut guard);
            guard.reset();
            res
        } else {
            let mut local = FastParseScratch::new();
            f(&mut local)
        }
    })
}

/// Core single-pass parser writing into flat reusable `FastParseScratch` nodes
/// (zero intermediate `DomTree`, zero `NodeData` cloning, zero rollback tombstones).
fn parse_into_scratch(scratch: &mut FastParseScratch, html: &str) -> Option<FastParseStats> {
    let bytes = html.as_bytes();
    let len = bytes.len();
    scratch.nodes.clear();
    scratch.idx_stack.clear();
    scratch.tag_stack.clear();
    let est = (len / 24).clamp(8, 2048);
    if scratch.nodes.capacity() < est {
        scratch.nodes.reserve(est - scratch.nodes.len());
    }
    let mut pos = 0usize;
    let mut stats = FastParseStats::default();
    let ns_html = html_ns();
    let ns_empty = empty_ns();
    let mut name_buf = [0u8; 64];
    let mut open_p: u32 = 0;
    let mut open_a: u32 = 0;
    let mut open_btn: u32 = 0;
    let mut open_heading: u32 = 0;

    while pos < len {
        let cur_parent = scratch.idx_stack.last().copied().unwrap_or(NONE_IDX);
        if bytes[pos] != b'<' {
            let start = pos;
            let mut has_special = false;
            while pos < len {
                let b = bytes[pos];
                if b == b'<' {
                    break;
                }
                if b == 0 {
                    return None;
                }
                if b == b'&' || b == b'\r' {
                    has_special = true;
                }
                pos += 1;
            }
            let text_raw = &html[start..pos];
            let contents = if has_special {
                decode_html_text(text_raw)?
            } else {
                text_raw.to_string()
            };
            scratch.push_node(cur_parent, NodeData::Text { contents });
            continue;
        }

        // bytes[pos] == b'<'
        let after_lt = pos + 1;
        if after_lt >= len {
            return None;
        }
        let b1 = bytes[after_lt];
        if b1 == b'!' || b1 == b'?' {
            return None;
        }

        // End tag: `</tagName>`
        if b1 == b'/' {
            let mut i = after_lt + 1;
            let start = i;
            if i >= len || !bytes[i].is_ascii_alphabetic() {
                return None;
            }
            let mut has_upper = bytes[i].is_ascii_uppercase();
            i += 1;
            while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'-') {
                if bytes[i].is_ascii_uppercase() {
                    has_upper = true;
                }
                i += 1;
            }
            let tlen = i - start;
            if tlen == 0 || tlen > name_buf.len() {
                return None;
            }
            let close_tag = if !has_upper {
                &html[start..i]
            } else {
                for (dst, &src) in name_buf[..tlen].iter_mut().zip(&bytes[start..i]) {
                    *dst = src.to_ascii_lowercase();
                }
                std::str::from_utf8(&name_buf[..tlen]).ok()?
            };
            while i < len && is_ascii_ws(bytes[i]) {
                i += 1;
            }
            if i >= len || bytes[i] != b'>' {
                return None;
            }
            let open_tag = scratch.tag_stack.pop()?;
            if open_tag.as_str() != close_tag {
                return None;
            }
            match close_tag {
                "p" => open_p = open_p.saturating_sub(1),
                "a" => open_a = open_a.saturating_sub(1),
                "button" => open_btn = open_btn.saturating_sub(1),
                t if is_heading(t) => open_heading = open_heading.saturating_sub(1),
                _ => {}
            }
            scratch.idx_stack.pop()?;
            pos = i + 1;
            continue;
        }

        // Start tag: `<tagName ...>`
        if !b1.is_ascii_alphabetic() {
            return None;
        }
        let start = after_lt;
        let mut has_upper = b1.is_ascii_uppercase();
        let mut i = start + 1;
        while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'-') {
            if bytes[i].is_ascii_uppercase() {
                has_upper = true;
            }
            i += 1;
        }
        let tlen = i - start;
        if tlen > 32 {
            return None;
        }
        // Reject malformed delimiter right after tag name (e.g. `<div:foo>`, `<div=1>`).
        if i >= len || (!is_ascii_ws(bytes[i]) && bytes[i] != b'>' && bytes[i] != b'/') {
            return None;
        }
        let tag_str = if !has_upper {
            &html[start..i]
        } else {
            for (dst, &src) in name_buf[..tlen].iter_mut().zip(&bytes[start..i]) {
                *dst = src.to_ascii_lowercase();
            }
            std::str::from_utf8(&name_buf[..tlen]).ok()?
        };
        let cls = classify_tag(tag_str);
        if cls == TagClass::Reject {
            return None;
        }
        if has_implicit_close_conflict(
            &scratch.tag_stack,
            tag_str,
            open_p,
            open_a,
            open_btn,
            open_heading,
        ) {
            return None;
        }
        let tag_owned = if cls == TagClass::Normal {
            if scratch.idx_stack.len() >= MAX_NESTING_DEPTH {
                return None;
            }
            Some(InlineTag::from_bytes(tag_str.as_bytes()))
        } else {
            None
        };
        let local_name = fast_local_name(tag_str);

        // Parse attributes.
        let mut attrs: Vec<Attribute> = Vec::new();
        let mut self_closing = false;
        loop {
            while i < len && is_ascii_ws(bytes[i]) {
                i += 1;
            }
            if i >= len {
                return None;
            }
            if bytes[i] == b'>' {
                i += 1;
                break;
            }
            if bytes[i] == b'/' {
                if i + 1 < len && bytes[i + 1] == b'>' {
                    self_closing = true;
                    i += 2;
                    break;
                }
                return None;
            }
            // Read attribute name.
            let a_start = i;
            let mut a_upper = false;
            while i < len
                && !is_ascii_ws(bytes[i])
                && !matches!(bytes[i], b'=' | b'>' | b'/' | b'<' | b'"' | b'\'' | b':')
            {
                let b = bytes[i];
                if !b.is_ascii() || b == 0 {
                    return None;
                }
                if b.is_ascii_uppercase() {
                    a_upper = true;
                }
                i += 1;
            }
            let alen = i - a_start;
            if alen == 0 || alen > name_buf.len() {
                return None;
            }
            let aname = if !a_upper {
                &html[a_start..i]
            } else {
                for (dst, &src) in name_buf[..alen].iter_mut().zip(&bytes[a_start..i]) {
                    *dst = src.to_ascii_lowercase();
                }
                std::str::from_utf8(&name_buf[..alen]).ok()?
            };
            // Duplicate attribute check (HTML5 discards duplicates; defer to html5ever).
            if attrs.iter().any(|a| a.name.local.as_str() == aname) {
                return None;
            }
            if aname == "id" || aname == "name" {
                stats.has_named_attr = true;
            }
            let attr_local = fast_local_name(aname);

            while i < len && is_ascii_ws(bytes[i]) {
                i += 1;
            }
            let val = if i < len && bytes[i] == b'=' {
                i += 1;
                while i < len && is_ascii_ws(bytes[i]) {
                    i += 1;
                }
                if i >= len {
                    return None;
                }
                let q = bytes[i];
                if q == b'"' || q == b'\'' {
                    i += 1;
                    let v_start = i;
                    let mut v_special = false;
                    while i < len {
                        let b = bytes[i];
                        if b == q {
                            break;
                        }
                        if b == 0 {
                            return None;
                        }
                        if b == b'&' || b == b'\r' {
                            v_special = true;
                        }
                        i += 1;
                    }
                    if i >= len {
                        return None;
                    }
                    let v_end = i;
                    i += 1;
                    if v_start == v_end {
                        String::new()
                    } else if v_special {
                        decode_html_text(&html[v_start..v_end])?
                    } else {
                        html[v_start..v_end].to_string()
                    }
                } else {
                    let v_start = i;
                    let mut v_special = false;
                    while i < len && !is_ascii_ws(bytes[i]) && bytes[i] != b'>' {
                        let b = bytes[i];
                        if matches!(b, b'"' | b'\'' | b'<' | b'=' | b'`' | b'/' | 0) {
                            return None;
                        }
                        if b == b'&' || b == b'\r' {
                            v_special = true;
                        }
                        i += 1;
                    }
                    if i == v_start {
                        return None;
                    }
                    if v_special {
                        decode_html_text(&html[v_start..i])?
                    } else {
                        html[v_start..i].to_string()
                    }
                }
            } else {
                String::new()
            };
            if attrs.is_empty() {
                attrs.reserve(3);
            }
            attrs.push(Attribute {
                name: QualName::new(None, ns_empty.clone(), attr_local),
                value: val,
            });
        }

        // Non-void HTML elements are NOT self-closing in HTML5 (`<div/>` stays open).
        if self_closing && cls != TagClass::Void {
            return None;
        }

        let elem_idx = scratch.push_node(
            cur_parent,
            NodeData::Element {
                name: QualName::new(None, ns_html.clone(), local_name),
                attrs,
                template_contents: None,
                mathml_annotation_xml_integration_point: false,
                live_value: None,
                live_checked: None,
                live_indeterminate: false,
            },
        );
        if let Some(t_own) = tag_owned {
            match t_own.as_str() {
                "p" => open_p += 1,
                "a" => open_a += 1,
                "button" => open_btn += 1,
                t if is_heading(t) => open_heading += 1,
                _ => {}
            }
            scratch.idx_stack.push(elem_idx);
            scratch.tag_stack.push(t_own);
        }
        pos = i;
    }

    if !scratch.idx_stack.is_empty() {
        return None;
    }
    Some(stats)
}

/// Move all parsed `NodeData` values directly into `dom` (zero `NodeData` cloning)
/// and wire interior parent/child/sibling pointers via `with_node_mut`.
fn materialize_parsed_into_dom(dom: &DomTree, scratch: &mut FastParseScratch) {
    let n = scratch.nodes.len();
    scratch.ids.clear();
    scratch.ids.reserve(n);
    scratch.top_roots.clear();
    for node in &mut scratch.nodes {
        let Some(data) = node.data.take() else {
            continue;
        };
        let id = dom.new_node(data);
        scratch.ids.push(id);
        if node.parent == NONE_IDX {
            scratch.top_roots.push(id);
        }
    }
    for (i, node) in scratch.nodes.iter().enumerate() {
        if node.parent == NONE_IDX && node.first_child == NONE_IDX {
            continue;
        }
        let id = scratch.ids[i];
        let parent = (node.parent != NONE_IDX).then(|| scratch.ids[node.parent]);
        let first_child = (node.first_child != NONE_IDX).then(|| scratch.ids[node.first_child]);
        let last_child = (node.last_child != NONE_IDX).then(|| scratch.ids[node.last_child]);
        let prev_sibling = if node.parent != NONE_IDX && node.prev_sibling != NONE_IDX {
            Some(scratch.ids[node.prev_sibling])
        } else {
            None
        };
        let next_sibling = if node.parent != NONE_IDX && node.next_sibling != NONE_IDX {
            Some(scratch.ids[node.next_sibling])
        } else {
            None
        };
        let child_count = node.child_count;
        dom.with_node_mut(id, |nd| {
            nd.parent = parent;
            nd.first_child = first_child;
            nd.last_child = last_child;
            nd.prev_sibling = prev_sibling;
            nd.next_sibling = next_sibling;
            nd.child_count = child_count;
        });
    }
}

#[inline]
fn attach_top_roots(dom: &DomTree, target: NodeId, roots: &[NodeId], detach_existing: bool) {
    let can_replace = detach_existing
        || dom
            .with_node(target, |n| n.first_child.is_none())
            .unwrap_or(false);
    if can_replace && dom.replace_children_fast(target, roots).is_some() {
        dom.mark_style_dirty(target, true);
        dom.mark_layout_dirty(target);
        return;
    }
    if detach_existing && dom.replace_children_fast(target, &[]).is_none() {
        for c in dom.children(target) {
            dom.detach(c);
        }
    }
    for &r in roots {
        dom.append_child(target, r);
    }
}

/// Fast single-pass HTML fragment parser & optional combined child replacement
/// into `target` in `dom`. Parses into flat reusable `Vec<ParsedNode>`, moves
/// `NodeData` straight into `dom` with ZERO cloning, and attaches via a single
/// `replace_children_fast` (no `within_match_dirty` overflow, no stylesheet
/// epoch bust, and `dom` untouched on bailout).
pub(crate) fn try_fast_replace_fragment_into(
    dom: &DomTree,
    target: NodeId,
    html: &str,
    detach_existing: bool,
) -> Option<FastParseStats> {
    if dom.is_xml_document() {
        return None;
    }
    let ok_ctx = dom
        .with_node(target, |node| match &node.data {
            NodeData::Element { name, .. } => {
                &*name.ns == HTML_NS_STR && is_safe_context_tag(name.local.as_str())
            }
            NodeData::DocumentFragment => true,
            _ => false,
        })
        .unwrap_or(false);
    if !ok_ctx {
        return None;
    }
    if html.is_empty() {
        if detach_existing {
            attach_top_roots(dom, target, &[], true);
        }
        return Some(FastParseStats::default());
    }
    let bytes = html.as_bytes();
    // Ultra-fast plain text fast path (no tags, entities, CR, or NUL).
    if !bytes.iter().any(|&b| matches!(b, b'<' | b'&' | b'\r' | 0)) {
        let tid = dom.new_node(NodeData::Text {
            contents: html.to_string(),
        });
        attach_top_roots(dom, target, &[tid], detach_existing);
        return Some(FastParseStats::default());
    }

    with_fast_scratch(|scratch| {
        let stats = parse_into_scratch(scratch, html)?;
        materialize_parsed_into_dom(dom, scratch);
        attach_top_roots(dom, target, &scratch.top_roots, detach_existing);
        Some(stats)
    })
}

/// Fast single-pass HTML fragment parser appending into `target` in `dom`.
#[allow(dead_code)]
pub(crate) fn try_fast_parse_fragment_into(
    dom: &DomTree,
    target: NodeId,
    html: &str,
) -> Option<FastParseStats> {
    try_fast_replace_fragment_into(dom, target, html, false)
}

/// Fast single-pass `DOMParser.parseFromString(html, "text/html")` path into an
/// existing detached `<html>` root (`target`). Handles clean body fragments with
/// optional leading `<!DOCTYPE html>` and falls back to `html5ever` on any
/// document-structure tags (`<html>`, `<head>`, `<body>`, `<script>`, etc.).
pub(crate) fn try_fast_parse_detached_html(
    dom: &DomTree,
    target: NodeId,
    html: &str,
    detached: Vec<i32>,
) -> Option<DomDetachedHtmlResult> {
    const ASCII_WS: [char; 5] = [' ', '\t', '\n', '\r', '\x0C'];
    let mut rest = html.trim_start_matches(ASCII_WS);
    let (dt, quirks) = if rest.starts_with("<!") {
        let gt = rest.find('>')?;
        let inner = &rest[2..gt];
        if inner.as_bytes().contains(&0) {
            return None;
        }
        let mut parts = inner.split(ASCII_WS).filter(|s| !s.is_empty());
        let kw = parts.next()?;
        let name = parts.next()?;
        if !kw.eq_ignore_ascii_case("doctype")
            || !name.eq_ignore_ascii_case("html")
            || parts.next().is_some()
        {
            return None;
        }
        rest = rest[gt + 1..].trim_start_matches(ASCII_WS);
        (
            Some(["html".to_string(), String::new(), String::new()]),
            false,
        )
    } else {
        (None, true)
    };

    with_fast_scratch(|scratch| {
        if !rest.is_empty() && parse_into_scratch(scratch, rest).is_none() {
            return None;
        }
        dom.with_node_mut(target, |n| {
            if let NodeData::Element { attrs, .. } = &mut n.data {
                attrs.clear();
            }
        });
        let head = dom.new_plain_html_element(local_name!("head"), false);
        let body = dom.new_plain_html_element(local_name!("body"), false);
        if !scratch.nodes.is_empty() {
            materialize_parsed_into_dom(dom, scratch);
            attach_top_roots(dom, body, &scratch.top_roots, false);
        }
        dom.append_child(target, head);
        dom.append_child(target, body);
        Some(DomDetachedHtmlResult {
            dt,
            quirks,
            detached,
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn serialize_children(dom: &DomTree, parent: NodeId) -> String {
        let mut out = String::new();
        for c in dom.children(parent) {
            serialize_node(dom, c, &mut out);
        }
        out
    }

    fn serialize_node(dom: &DomTree, id: NodeId, out: &mut String) {
        dom.with_node(id, |n| match &n.data {
            NodeData::Element { name, attrs, .. } => {
                out.push('<');
                out.push_str(name.local.as_str());
                for a in attrs {
                    out.push(' ');
                    out.push_str(a.name.local.as_str());
                    out.push_str("=\"");
                    out.push_str(&a.value);
                    out.push('"');
                }
                out.push('>');
                for c in dom.children(id) {
                    serialize_node(dom, c, out);
                }
                out.push_str("</");
                out.push_str(name.local.as_str());
                out.push('>');
            }
            NodeData::Text { contents } => {
                out.push_str("T(");
                out.push_str(contents);
                out.push(')');
            }
            _ => out.push('?'),
        });
    }

    fn assert_fragment_parity(html: &str, expect_fast: bool) {
        let fast_dom = DomTree::new();
        let fast_div = fast_dom.new_plain_html_element(LocalName::from("div"), false);
        fast_dom.append_child(fast_dom.document(), fast_div);
        let res = try_fast_parse_fragment_into(&fast_dom, fast_div, html);
        assert_eq!(res.is_some(), expect_fast, "html={html:?}");
        if expect_fast {
            let ref_dom = DomTree::new();
            let ref_div = ref_dom.new_plain_html_element(LocalName::from("div"), false);
            ref_dom.append_child(ref_dom.document(), ref_div);
            let ctx_name = QualName::new(None, html_ns(), LocalName::from("div"));
            let parsed = diting_dom::parse_fragment_without_dsd_with_context(html, ctx_name);
            ref_dom.import_children_from(ref_div, &parsed, parsed.fragment_root());
            assert_eq!(
                serialize_children(&fast_dom, fast_div),
                serialize_children(&ref_dom, ref_div),
                "parity mismatch for {html:?}"
            );
        } else {
            assert!(
                fast_dom.children(fast_div).is_empty(),
                "rollback must leave target untouched for {html:?}"
            );
        }
    }

    #[test]
    fn fast_fragment_todomvc_and_entities_match_html5ever() {
        assert_fragment_parity("", true);
        assert_fragment_parity("plain text", true);
        assert_fragment_parity(
            "A &amp; B &lt;3&gt; &quot;ok&quot; &#39;x&#x21; &nbsp;",
            true,
        );
        assert_fragment_parity("a & b", true);
        assert_fragment_parity(
            r#"<li data-id="1" class="completed"><div class="view"><input class="toggle" type="checkbox" checked><label>Buy milk &amp; eggs</label><button class="destroy"></button></div></li>"#,
            true,
        );
        assert_fragment_parity("<strong>3</strong> items left", true);
        assert_fragment_parity(
            "<div data-k=val id='x'><br/><hr><img src=\"a.png\"></div>",
            true,
        );
        assert_fragment_parity("<UL CLASS=\"L\"><LI>One</LI><LI>Two</LI></UL>", true);
        assert_fragment_parity("line1\r\nline2\rline3", true);
    }

    #[test]
    fn fast_fragment_rejects_edge_cases_and_rolls_back_cleanly() {
        for tricky in [
            "<!-- comment --><div>hi</div>",
            "<!DOCTYPE html><div>hi</div>",
            "<?pi x?>",
            "<div>unclosed",
            "<div><span></div></span>",
            "<div/>",
            "<p><div>block in p</div></p>",
            "<a><a>nested a</a></a>",
            "<button><button>nested</button></button>",
            "<li><li>nested li</li></li>",
            "<script>alert(1)</script>",
            "<style>.a{}</style>",
            "<table><tr><td>x</td></tr></table>",
            "<svg><rect/></svg>",
            "<template><div>x</div></template>",
            "<form><input></form>",
            "<select><option>a</option></select>",
            "<div a=\"1\" a=\"2\">dup</div>",
            "<span>&mdash;</span>",
            "<span>&#128;</span>",
            "<span>\0nul</span>",
            "<pre>\nkeep</pre>",
        ] {
            assert_fragment_parity(tricky, false);
        }
    }

    #[test]
    fn fast_detached_html_domparser_parity() {
        for (html, expect_fast, expect_quirks, expect_dt) in [
            (r#"<li class="a"><span>hi</span></li>"#, true, true, false),
            (
                "<!DOCTYPE html>\n  <div id=\"app\">ok</div>",
                true,
                false,
                true,
            ),
            ("   \n\t  ", true, true, false),
            (
                "<html><head></head><body>hi</body></html>",
                false,
                true,
                false,
            ),
            ("<!-- c --><div>hi</div>", false, true, false),
        ] {
            let dom = DomTree::new();
            let root = dom.new_plain_html_element(LocalName::from("html"), false);
            let res = try_fast_parse_detached_html(&dom, root, html, Vec::new());
            assert_eq!(res.is_some(), expect_fast, "html={html:?}");
            if let Some(r) = res {
                assert_eq!(r.quirks, expect_quirks, "quirks for {html:?}");
                assert_eq!(r.dt.is_some(), expect_dt, "dt for {html:?}");
                let ref_parsed = diting_dom::parse_html_with_options(html, false, false);
                let ref_html = ref_parsed
                    .children(ref_parsed.document())
                    .into_iter()
                    .find(|&c| {
                        ref_parsed
                            .with_node(c, |n| {
                                matches!(&n.data, NodeData::Element { name, .. } if name.local.as_str() == "html")
                            })
                            .unwrap_or(false)
                    })
                    .unwrap();
                assert_eq!(
                    serialize_children(&dom, root),
                    serialize_children(&ref_parsed, ref_html),
                    "detached parity mismatch for {html:?}"
                );
            }
        }
    }

    #[test]
    fn fast_replace_todomvc_jquery_100_items_parity_and_no_ss_epoch_bump() {
        let mut html = String::with_capacity(24_000);
        let titles = [
            "Something &amp; &quot;quoted&quot; &#x27;single&#x27; &#x60;tick&#x60;",
            "Купить молоко и хлеб",
            "牛乳と卵を買う",
            "Todo item plain ASCII",
        ];
        for i in 0..100 {
            let cls = if i % 3 == 0 { "completed" } else { "" };
            let chk = if i % 3 == 0 { " checked" } else { "" };
            let title = titles[i % titles.len()];
            html.push_str(&format!(
                "\n            <li class=\"{cls}\" data-id=\"da727230-2bc8-4f73-b0df-bfe6697a07{i:02}\" data-priority=\"{}\">\n                <div class=\"view\">\n                    <input class=\"toggle\" type=\"checkbox\"{chk}>\n                    <label>{title}</label>\n                    <button class=\"destroy\"></button>\n                </div>\n                <input class=\"edit\" value=\"{title}\">\n            </li>\n",
                i % 5
            ));
        }

        // Detached iframe subtree (`ul.todo-list` under detached `<html><body><ul>`).
        let dom = DomTree::new();
        let iframe_html = dom.new_plain_html_element(local_name!("html"), false);
        let body = dom.new_plain_html_element(local_name!("body"), false);
        let ul = dom.new_plain_html_element(local_name!("ul"), false);
        dom.append_child(iframe_html, body);
        dom.append_child(body, ul);

        let first = try_fast_replace_fragment_into(&dom, ul, &html, false);
        assert!(
            first.is_some(),
            "jQuery 100-item Handlebars HTML must hit fast path"
        );
        assert!(!first.unwrap().has_named_attr);

        // Replace existing 100 items in place: stylesheet epoch must NOT bump.
        let ss_before = dom.within_stylesheet_epoch();
        let second = try_fast_replace_fragment_into(&dom, ul, &html, true);
        assert!(second.is_some());
        assert_eq!(dom.within_stylesheet_epoch(), ss_before);

        // Byte-for-byte parity with html5ever.
        let ref_dom = DomTree::new();
        let ref_ul = ref_dom.new_plain_html_element(local_name!("ul"), false);
        let ctx_name = QualName::new(None, html_ns(), local_name!("ul"));
        let parsed = diting_dom::parse_fragment_without_dsd_with_context(&html, ctx_name);
        ref_dom.import_children_from(ref_ul, &parsed, parsed.fragment_root());
        assert_eq!(
            serialize_children(&dom, ul),
            serialize_children(&ref_dom, ref_ul),
            "jQuery 100-item Handlebars HTML must match html5ever byte-for-byte"
        );
    }
}
