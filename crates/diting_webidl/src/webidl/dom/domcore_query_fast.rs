//! 64-entry compiled selector LRU cache & direct `DomReadView` fast matcher
//! for `querySelector`, `querySelectorAll`, and `matches`.
//!
//! Compiles common CSS selectors — single compounds (`#id`, `.cls`, `tag`,
//! `tag.cls`, `input[type="checkbox"]`, `[data-id="42"]`), descendant/child
//! combinator chains (`.todo-list li`, `.todo-list > li`, `ul.todo-list li.completed`,
//! `.filters li a`), and comma-separated simple selector lists — directly into a
//! flat plan evaluated over `DomTree::read_view()` without invoking the full
//! `diting_selectors` parser/matcher.
//!
//! Falls back cleanly (`None`) to `DomTree::query_selector` / `query_selector_all` /
//! `matches_selector` for quirks-mode class/id queries, XML documents, pseudo-classes,
//! sibling combinators, non-exact attribute operators, escapes, or invalid syntax
//! (preserving 100% CSS Selectors Level 4 & `SyntaxError` spec fidelity).

#[path = "domcore_query_direct.rs"]
pub(super) mod direct;

use std::cell::RefCell;

use diting_dom::diting_html5ever::{LocalName, local_name, ns};
use diting_dom::{DomReadView, DomTree, NodeData, NodeId};
use v8::Local;

const LRU_CAPACITY: usize = 64;

/// HTML Living Standard §4.16.3: sorted ASCII-case-insensitive HTML attribute names.
#[rustfmt::skip]
const HTML_CI_ATTRS: &[&str] = &[
    "accept", "accept-charset", "align", "alink", "axis", "bgcolor", "charset", "checked",
    "clear", "codetype", "color", "compact", "declare", "defer", "dir", "direction",
    "disabled", "enctype", "face", "frame", "hreflang", "http-equiv", "lang", "language",
    "link", "media", "method", "multiple", "nohref", "noresize", "noshade", "nowrap",
    "readonly", "rel", "rev", "rules", "scope", "scrolling", "selected", "shape",
    "target", "text", "type", "valign", "valuetype", "vlink",
];

#[inline]
fn is_ascii_case_insensitive_html_attr(lower_name: &str) -> bool {
    if lower_name.starts_with("data-") || lower_name.starts_with("aria-") {
        return false;
    }
    HTML_CI_ATTRS.binary_search(&lower_name).is_ok()
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum AttrPred {
    Present(LocalName),
    Exact {
        name: LocalName,
        val: String,
        html_ci: bool,
    },
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct CompoundSel {
    tag: Option<LocalName>,
    id: Option<String>,
    classes: Vec<String>,
    attrs: Vec<AttrPred>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Combinator {
    Descendant,
    Child,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ChainSel {
    /// Segments ordered left-to-right; `combinators[i]` connects `parts[i]` to `parts[i + 1]`.
    parts: Vec<CompoundSel>,
    combinators: Vec<Combinator>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum FastKind {
    /// Any compound/chain selector containing `#id`: delegates to `DomTree::query_selector*_from`.
    HasId,
    /// Single 2-part child combinator `anc > child` not handled by `DirectSel`.
    ChildPair,
    /// General compiled chain(s) without `#id`, evaluated via stackless preorder walk.
    General,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum QueryPlan {
    Chains {
        chains: Vec<ChainSel>,
        uses_class_or_id: bool,
        kind: FastKind,
    },
    Unsupported,
}

struct LruEntry {
    hash: u64,
    key: String,
    plan: QueryPlan,
}

struct QueryLru {
    entries: Vec<LruEntry>,
}

impl QueryLru {
    fn new() -> Self {
        Self {
            entries: Vec::with_capacity(LRU_CAPACITY),
        }
    }

    #[inline]
    fn get_or_compile(&mut self, sel: &str) -> &QueryPlan {
        let hash = fnv1a_64(sel.as_bytes());
        if let Some(pos) = self
            .entries
            .iter()
            .position(|e| e.hash == hash && e.key == sel)
        {
            if pos > 0 {
                self.entries[..=pos].rotate_right(1);
            }
            return &self.entries[0].plan;
        }
        let plan = compile_selector(sel);
        if self.entries.len() >= LRU_CAPACITY {
            self.entries.pop();
        }
        self.entries.insert(
            0,
            LruEntry {
                hash,
                key: sel.to_string(),
                plan,
            },
        );
        &self.entries[0].plan
    }
}

thread_local! {
    static QUERY_LRU: RefCell<QueryLru> = RefCell::new(QueryLru::new());
}

/// Static atom table for hot HTML/SVG tag and attribute names (zero TLS, zero
/// global `string_cache` lock). Unknown names compare via `&str` directly.
#[inline]
#[rustfmt::skip]
fn static_local_name(s: &str) -> Option<LocalName> {
    Some(match s {
        "a" => local_name!("a"), "article" => local_name!("article"), "aside" => local_name!("aside"),
        "audio" => local_name!("audio"), "b" => local_name!("b"), "blockquote" => local_name!("blockquote"),
        "body" => local_name!("body"), "br" => local_name!("br"), "button" => local_name!("button"),
        "canvas" => local_name!("canvas"), "circle" => local_name!("circle"), "code" => local_name!("code"),
        "dd" => local_name!("dd"), "defs" => local_name!("defs"), "details" => local_name!("details"),
        "dialog" => local_name!("dialog"), "div" => local_name!("div"), "dl" => local_name!("dl"),
        "dt" => local_name!("dt"), "em" => local_name!("em"), "fieldset" => local_name!("fieldset"),
        "figcaption" => local_name!("figcaption"), "figure" => local_name!("figure"), "footer" => local_name!("footer"),
        "form" => local_name!("form"), "g" => local_name!("g"), "h1" => local_name!("h1"),
        "h2" => local_name!("h2"), "h3" => local_name!("h3"), "h4" => local_name!("h4"),
        "h5" => local_name!("h5"), "h6" => local_name!("h6"), "head" => local_name!("head"),
        "header" => local_name!("header"), "hr" => local_name!("hr"), "html" => local_name!("html"),
        "i" => local_name!("i"), "iframe" => local_name!("iframe"), "img" => local_name!("img"),
        "input" => local_name!("input"), "label" => local_name!("label"), "legend" => local_name!("legend"),
        "li" => local_name!("li"), "line" => local_name!("line"), "link" => local_name!("link"),
        "main" => local_name!("main"), "meta" => local_name!("meta"), "nav" => local_name!("nav"),
        "ol" => local_name!("ol"), "optgroup" => local_name!("optgroup"), "option" => local_name!("option"),
        "p" => local_name!("p"), "path" => local_name!("path"), "picture" => local_name!("picture"),
        "polygon" => local_name!("polygon"), "polyline" => local_name!("polyline"), "pre" => local_name!("pre"),
        "rect" => local_name!("rect"), "script" => local_name!("script"), "section" => local_name!("section"),
        "select" => local_name!("select"), "slot" => local_name!("slot"), "small" => local_name!("small"),
        "source" => local_name!("source"), "span" => local_name!("span"), "strong" => local_name!("strong"),
        "style" => local_name!("style"), "summary" => local_name!("summary"), "svg" => local_name!("svg"),
        "table" => local_name!("table"), "tbody" => local_name!("tbody"), "td" => local_name!("td"),
        "template" => local_name!("template"), "text" => local_name!("text"), "textarea" => local_name!("textarea"),
        "tfoot" => local_name!("tfoot"), "th" => local_name!("th"), "thead" => local_name!("thead"),
        "time" => local_name!("time"), "title" => local_name!("title"), "tr" => local_name!("tr"),
        "ul" => local_name!("ul"), "use" => local_name!("use"), "video" => local_name!("video"),
        "action" => local_name!("action"), "alt" => local_name!("alt"), "checked" => local_name!("checked"),
        "class" => local_name!("class"), "data" => local_name!("data"), "disabled" => local_name!("disabled"),
        "for" => local_name!("for"), "height" => local_name!("height"), "hidden" => local_name!("hidden"),
        "href" => local_name!("href"), "id" => local_name!("id"), "method" => local_name!("method"),
        "name" => local_name!("name"), "placeholder" => local_name!("placeholder"), "rel" => local_name!("rel"),
        "role" => local_name!("role"), "selected" => local_name!("selected"), "src" => local_name!("src"),
        "tabindex" => local_name!("tabindex"), "target" => local_name!("target"), "type" => local_name!("type"),
        "value" => local_name!("value"), "width" => local_name!("width"),
        _ => return None,
    })
}

#[inline(always)]
fn local_eq(local: &LocalName, atom: &Option<LocalName>, s: &str) -> bool {
    match atom {
        Some(a) => *local == *a,
        None => local.as_str() == s,
    }
}

#[derive(Clone, Copy)]
enum DirectAtom<'a> {
    Tag(&'a str),
    Class(&'a str),
    TagClass(&'a str, &'a str),
}

struct PreparedAtom<'a> {
    tag: Option<(Option<LocalName>, &'a str)>,
    cls: Option<&'a str>,
}

impl<'a> DirectAtom<'a> {
    #[inline]
    fn uses_class(self) -> bool {
        !matches!(self, DirectAtom::Tag(_))
    }

    #[inline]
    fn prepare(self) -> PreparedAtom<'a> {
        match self {
            DirectAtom::Tag(t) => PreparedAtom {
                tag: Some((static_local_name(t), t)),
                cls: None,
            },
            DirectAtom::Class(c) => PreparedAtom {
                tag: None,
                cls: Some(c),
            },
            DirectAtom::TagClass(t, c) => PreparedAtom {
                tag: Some((static_local_name(t), t)),
                cls: Some(c),
            },
        }
    }
}

#[derive(Clone, Copy)]
enum DirectSel<'a> {
    BareId(&'a str),
    Atom(DirectAtom<'a>),
    PresentAttr(&'a str),
    ExactAttr {
        tag: Option<&'a str>,
        attr: &'a str,
        val: &'a str,
    },
    Pair {
        anc: DirectAtom<'a>,
        child: DirectAtom<'a>,
        is_child: bool,
    },
}

impl DirectSel<'_> {
    #[inline]
    fn uses_class_or_id(&self) -> bool {
        match *self {
            DirectSel::BareId(_) => true,
            DirectSel::Atom(a) => a.uses_class(),
            DirectSel::PresentAttr(_) | DirectSel::ExactAttr { .. } => false,
            DirectSel::Pair { anc, child, .. } => anc.uses_class() || child.uses_class(),
        }
    }
}

#[inline]
fn parse_direct_atom<'a>(slice: &'a [u8], pos: &mut usize) -> Option<DirectAtom<'a>> {
    if *pos >= slice.len() {
        return None;
    }
    if slice[*pos] == b'.' {
        *pos += 1;
        let cls = parse_ident(slice, pos)?;
        return Some(DirectAtom::Class(cls));
    }
    if slice[*pos].is_ascii_lowercase() {
        let tag = parse_ident(slice, pos)?;
        if tag.bytes().any(|c| c.is_ascii_uppercase()) {
            return None;
        }
        if *pos < slice.len() && slice[*pos] == b'.' {
            *pos += 1;
            let cls = parse_ident(slice, pos)?;
            return Some(DirectAtom::TagClass(tag, cls));
        }
        return Some(DirectAtom::Tag(tag));
    }
    None
}

#[inline]
fn parse_attr_bracket<'a>(b: &'a [u8], pos: &mut usize) -> Option<(&'a str, Option<&'a str>)> {
    let skip_ws = |p: &mut usize| {
        while *p < b.len() && is_css_ws(b[*p]) {
            *p += 1;
        }
    };
    *pos += 1; // skip '['
    skip_ws(pos);
    let attr = parse_ident(b, pos)?;
    if attr.bytes().any(|c| c.is_ascii_uppercase()) {
        return None;
    }
    skip_ws(pos);
    if *pos >= b.len() {
        return None;
    }
    if b[*pos] == b']' {
        *pos += 1;
        return Some((attr, None));
    }
    if b[*pos] != b'=' {
        return None;
    }
    *pos += 1;
    skip_ws(pos);
    if *pos >= b.len() {
        return None;
    }
    let val = if b[*pos] == b'"' || b[*pos] == b'\'' {
        let q = b[*pos];
        *pos += 1;
        let vs = *pos;
        while *pos < b.len() && b[*pos] != q {
            if matches!(b[*pos], b'\\' | b'\n' | b'\r') {
                return None;
            }
            *pos += 1;
        }
        let s = (*pos < b.len())
            .then(|| std::str::from_utf8(&b[vs..*pos]).ok())
            .flatten()?;
        *pos += 1;
        s
    } else {
        parse_ident(b, pos)?
    };
    skip_ws(pos);
    if *pos >= b.len() || b[*pos] != b']' {
        return None;
    }
    *pos += 1;
    Some((attr, Some(val)))
}

#[inline]
fn parse_direct_bracket<'a>(
    slice: &'a [u8],
    pos: &mut usize,
    tag: Option<&'a str>,
) -> Option<DirectSel<'a>> {
    let (attr, val_opt) = parse_attr_bracket(slice, pos)?;
    if *pos != slice.len() {
        return None;
    }
    match val_opt {
        None if tag.is_none() => Some(DirectSel::PresentAttr(attr)),
        Some(val) => Some(DirectSel::ExactAttr { tag, attr, val }),
        None => None,
    }
}

/// Zero-allocation, zero-TLS fast selector parser covering `#id`, `.class`,
/// `tag`, `tag.class`, `[attr]`, `[attr="val"]`, `tag[attr="val"]`, and 2-part
/// descendant/child pairs (`.a b`, `.a > b`, `tag.a > tag.b`). Bypassing
/// `QUERY_LRU` eliminates `_tlv_get_addr` + `RefCell::borrow_mut` + FNV hashing
/// on ~95% of real-world DOM queries.
#[inline]
fn try_parse_direct(sel: &str) -> Option<DirectSel<'_>> {
    let b = sel.as_bytes();
    let mut i = 0usize;
    while i < b.len() && is_css_ws(b[i]) {
        i += 1;
    }
    let mut end = b.len();
    while end > i && is_css_ws(b[end - 1]) {
        end -= 1;
    }
    if i >= end || end - i > 256 {
        return None;
    }
    let slice = &b[i..end];
    let mut pos = 0usize;
    match slice[0] {
        b'#' => {
            pos = 1;
            let id = parse_ident(slice, &mut pos)?;
            (pos == slice.len()).then_some(DirectSel::BareId(id))
        }
        b'[' => parse_direct_bracket(slice, &mut pos, None),
        b'.' | b'a'..=b'z' => {
            let first = parse_direct_atom(slice, &mut pos)?;
            if pos == slice.len() {
                return Some(DirectSel::Atom(first));
            }
            if let DirectAtom::Tag(t) = first
                && slice[pos] == b'['
            {
                return parse_direct_bracket(slice, &mut pos, Some(t));
            }
            let ws_start = pos;
            while pos < slice.len() && is_css_ws(slice[pos]) {
                pos += 1;
            }
            let is_child = if pos < slice.len() && slice[pos] == b'>' {
                pos += 1;
                while pos < slice.len() && is_css_ws(slice[pos]) {
                    pos += 1;
                }
                true
            } else if pos > ws_start {
                false
            } else {
                return None;
            };
            let second = parse_direct_atom(slice, &mut pos)?;
            (pos == slice.len()).then_some(DirectSel::Pair {
                anc: first,
                child: second,
                is_child,
            })
        }
        _ => None,
    }
}

#[inline]
fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

const CSS_WS_MASK: u64 =
    (1u64 << b' ') | (1u64 << b'\t') | (1u64 << b'\n') | (1u64 << b'\r') | (1u64 << 0x0C);

#[inline(always)]
fn is_css_ws(b: u8) -> bool {
    b <= b' ' && ((CSS_WS_MASK >> b) & 1) != 0
}

#[inline]
fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_' || b == b'-'
}

#[inline]
fn is_ident_cont(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

/// Parse a clean lowercase-safe CSS identifier (rejecting leading `--`? Actually
/// `-foo` / `--foo` are valid CSS idents; reject bare `-` or `-{digit}` for strict
/// CSS validity so invalid selectors fall back to `diting_selectors` for SyntaxError).
fn parse_ident<'a>(b: &'a [u8], pos: &mut usize) -> Option<&'a str> {
    let start = *pos;
    if start >= b.len() || !is_ident_start(b[start]) {
        return None;
    }
    if b[start] == b'-' {
        match b.get(start + 1).copied() {
            Some(c) if c.is_ascii_alphabetic() || c == b'_' || c == b'-' => {}
            _ => return None,
        }
    }
    let mut i = start + 1;
    while i < b.len() && is_ident_cont(b[i]) {
        i += 1;
    }
    *pos = i;
    std::str::from_utf8(&b[start..i]).ok()
}

fn parse_compound(b: &[u8], pos: &mut usize) -> Option<CompoundSel> {
    let mut c = CompoundSel::default();
    let mut any = false;

    // Optional type selector (`tag` or `*`).
    if *pos < b.len() {
        if b[*pos] == b'*' {
            *pos += 1;
            any = true;
        } else if b[*pos].is_ascii_alphabetic() {
            let tag = parse_ident(b, pos)?;
            // Reject uppercase tags so non-HTML/SVG case-sensitivity falls back safely.
            if tag.bytes().any(|ch| ch.is_ascii_uppercase()) {
                return None;
            }
            c.tag = Some(LocalName::from(tag));
            any = true;
        }
    }

    // Simple selectors: `#id`, `.class`, `[attr]`, `[attr="val"]`.
    while *pos < b.len() {
        match b[*pos] {
            b'#' => {
                *pos += 1;
                let id = parse_ident(b, pos)?;
                if c.id.is_some() {
                    return None;
                }
                c.id = Some(id.to_string());
                any = true;
            }
            b'.' => {
                *pos += 1;
                let cls = parse_ident(b, pos)?;
                if c.classes.len() >= 4 {
                    return None;
                }
                c.classes.push(cls.to_string());
                any = true;
            }
            b'[' => {
                let (attr, val_opt) = parse_attr_bracket(b, pos)?;
                let pred = match val_opt {
                    None => AttrPred::Present(LocalName::from(attr)),
                    Some(val) => AttrPred::Exact {
                        name: LocalName::from(attr),
                        val: val.to_string(),
                        html_ci: is_ascii_case_insensitive_html_attr(attr),
                    },
                };
                if c.attrs.len() >= 2 {
                    return None;
                }
                c.attrs.push(pred);
                any = true;
            }
            _ => break,
        }
    }

    any.then_some(c)
}

fn compile_selector(sel: &str) -> QueryPlan {
    let trimmed = sel.trim();
    if trimmed.is_empty() || trimmed.len() > 256 || !trimmed.is_ascii() {
        return QueryPlan::Unsupported;
    }
    let b = trimmed.as_bytes();
    // Quick reject for pseudo-classes, sibling combinators, escapes, namespaces.
    if b.iter()
        .any(|&ch| matches!(ch, b':' | b'+' | b'~' | b'\\' | b'|' | b'(' | b')'))
    {
        return QueryPlan::Unsupported;
    }
    let mut pos = 0usize;
    let mut chains = Vec::with_capacity(2);
    let mut uses_class_or_id = false;

    loop {
        while pos < b.len() && is_css_ws(b[pos]) {
            pos += 1;
        }
        let mut parts = Vec::with_capacity(2);
        let mut combinators = Vec::with_capacity(2);
        let Some(first) = parse_compound(b, &mut pos) else {
            return QueryPlan::Unsupported;
        };
        if first.id.is_some() || !first.classes.is_empty() {
            uses_class_or_id = true;
        }
        parts.push(first);

        loop {
            let ws_start = pos;
            while pos < b.len() && is_css_ws(b[pos]) {
                pos += 1;
            }
            let saw_ws = pos > ws_start;
            if pos >= b.len() || b[pos] == b',' {
                break;
            }
            let comb = if b[pos] == b'>' {
                pos += 1;
                while pos < b.len() && is_css_ws(b[pos]) {
                    pos += 1;
                }
                Combinator::Child
            } else if saw_ws {
                Combinator::Descendant
            } else {
                return QueryPlan::Unsupported;
            };
            if parts.len() >= 4 {
                return QueryPlan::Unsupported;
            }
            let Some(next) = parse_compound(b, &mut pos) else {
                return QueryPlan::Unsupported;
            };
            if next.id.is_some() || !next.classes.is_empty() {
                uses_class_or_id = true;
            }
            combinators.push(comb);
            parts.push(next);
        }

        if chains.len() >= 4 {
            return QueryPlan::Unsupported;
        }
        chains.push(ChainSel { parts, combinators });

        if pos >= b.len() {
            break;
        }
        if b[pos] == b',' {
            pos += 1;
            continue;
        }
        return QueryPlan::Unsupported;
    }

    let has_any_id = chains
        .iter()
        .any(|ch| ch.parts.iter().any(|p| p.id.is_some()));
    let kind = if has_any_id {
        FastKind::HasId
    } else if chains.len() == 1
        && chains[0].parts.len() == 2
        && chains[0].combinators[0] == Combinator::Child
    {
        FastKind::ChildPair
    } else {
        FastKind::General
    };

    QueryPlan::Chains {
        chains,
        uses_class_or_id,
        kind,
    }
}

#[inline(always)]
pub(super) fn has_class_token(class_val: &str, want: &str) -> bool {
    let wb = want.as_bytes();
    let cb = class_val.as_bytes();
    let (wlen, clen) = (wb.len(), cb.len());
    if clen < wlen || wlen == 0 {
        return false;
    }
    let first = wb[0];
    let last = wb[wlen - 1];
    if clen == wlen {
        return cb[0] == first && cb[wlen - 1] == last && cb == wb;
    }
    let mut i = 0usize;
    let ptr = cb.as_ptr();
    // SAFETY: Every pointer load below is bounded by `i < clen` or `end <= clen`.
    unsafe {
        while i < clen {
            let mut b = *ptr.add(i);
            while b <= b' ' && ((CSS_WS_MASK >> b) & 1) != 0 {
                i += 1;
                if i >= clen {
                    return false;
                }
                b = *ptr.add(i);
            }
            let end = i + wlen;
            if end > clen {
                return false;
            }
            if *ptr.add(end - 1) == last
                && b == first
                && (end == clen || {
                    let next = *ptr.add(end);
                    next <= b' ' && ((CSS_WS_MASK >> next) & 1) != 0
                })
                && std::slice::from_raw_parts(ptr.add(i), wlen) == wb
            {
                return true;
            }
            i += 1;
            while i < clen {
                let nb = *ptr.add(i);
                if nb <= b' ' && ((CSS_WS_MASK >> nb) & 1) != 0 {
                    i += 1;
                    break;
                }
                i += 1;
            }
        }
    }
    false
}

#[inline(always)]
fn attrs_has_exact_cs(attrs: &[diting_dom::tree::Attribute], k: &LocalName, val: &str) -> bool {
    if attrs.is_empty() {
        return false;
    }
    let vbytes = val.as_bytes();
    for a in attrs {
        if a.name.local == *k && a.name.ns.is_empty() && a.value.as_bytes() == vbytes {
            return true;
        }
    }
    false
}

#[inline(always)]
fn attrs_has_exact_ci(
    ns: &diting_dom::diting_html5ever::Namespace,
    attrs: &[diting_dom::tree::Attribute],
    k: &LocalName,
    val: &str,
) -> bool {
    if attrs.is_empty() {
        return false;
    }
    if *ns == ns!(html) {
        for a in attrs {
            if a.name.local == *k && a.name.ns.is_empty() && a.value.eq_ignore_ascii_case(val) {
                return true;
            }
        }
    } else {
        let vbytes = val.as_bytes();
        for a in attrs {
            if a.name.local == *k && a.name.ns.is_empty() && a.value.as_bytes() == vbytes {
                return true;
            }
        }
    }
    false
}

#[inline]
fn matches_compound_node(node: &diting_dom::tree::Node, c: &CompoundSel) -> bool {
    let NodeData::Element { name, attrs, .. } = &node.data else {
        return false;
    };
    if let Some(ref want_tag) = c.tag
        && name.local != *want_tag
    {
        return false;
    }
    if attrs.is_empty() {
        return c.id.is_none() && c.classes.is_empty() && c.attrs.is_empty();
    }
    if let Some(ref want_id) = c.id {
        let hit = attrs.iter().any(|a| {
            a.name.local == local_name!("id") && a.name.ns.is_empty() && a.value == *want_id
        });
        if !hit {
            return false;
        }
    }
    if !c.classes.is_empty() {
        let Some(cls_attr) = attrs
            .iter()
            .find(|a| a.name.local == local_name!("class") && a.name.ns.is_empty())
        else {
            return false;
        };
        for want_cls in &c.classes {
            if !has_class_token(&cls_attr.value, want_cls) {
                return false;
            }
        }
    }
    for pred in &c.attrs {
        let ok = match pred {
            AttrPred::Present(k) => attrs
                .iter()
                .any(|a| a.name.local == *k && a.name.ns.is_empty()),
            AttrPred::Exact {
                name: k,
                val,
                html_ci: false,
            } => attrs_has_exact_cs(attrs, k, val),
            AttrPred::Exact {
                name: k,
                val,
                html_ci: true,
            } => attrs_has_exact_ci(&name.ns, attrs, k, val),
        };
        if !ok {
            return false;
        }
    }
    true
}

fn matches_chain_from_node(
    rv: &DomReadView<'_>,
    node: &diting_dom::tree::Node,
    chain: &ChainSel,
    idx: usize,
) -> bool {
    if !matches_compound_node(node, &chain.parts[idx]) {
        return false;
    }
    if idx == 0 {
        return true;
    }
    let comb = chain.combinators[idx - 1];
    let mut parent_opt = node.parent;
    match comb {
        Combinator::Child => parent_opt
            .and_then(|p| rv.get(p))
            .is_some_and(|pn| matches_chain_from_node(rv, pn, chain, idx - 1)),
        Combinator::Descendant => {
            while let Some(p) = parent_opt {
                let Some(pn) = rv.get(p) else {
                    return false;
                };
                if matches_chain_from_node(rv, pn, chain, idx - 1) {
                    return true;
                }
                parent_opt = pn.parent;
            }
            false
        }
    }
}

#[inline]
fn matches_any_chain_node(
    rv: &DomReadView<'_>,
    node: &diting_dom::tree::Node,
    chains: &[ChainSel],
) -> bool {
    for chain in chains {
        if matches_chain_from_node(rv, node, chain, chain.parts.len() - 1) {
            return true;
        }
    }
    false
}

/// Shared stackless sibling/parent unwind step used by preorder DOM walkers.
#[inline(always)]
fn step_sibling_or_up(
    rv: &DomReadView<'_>,
    root: NodeId,
    node: &diting_dom::tree::Node,
    cur: NodeId,
    depth: &mut usize,
    mut on_pop: impl FnMut(usize),
) -> Option<NodeId> {
    if let Some(next) = node.next_sibling
        && next != cur
    {
        return Some(next);
    }
    let mut parent = node.parent;
    loop {
        let p = parent?;
        *depth = depth.saturating_sub(1);
        if p == root {
            return None;
        }
        on_pop(*depth);
        let pn = rv.get(p)?;
        if let Some(next) = pn.next_sibling
            && next != p
        {
            return Some(next);
        }
        parent = pn.parent.filter(|&gp| gp != p);
    }
}

/// Zero-allocation stackless preorder traversal over strict element descendants
/// of `root`. Invokes `visit(id, node)` for each element; stops immediately when
/// `visit` returns `true`.
#[inline]
fn walk_elements_stackless(
    rv: &DomReadView<'_>,
    root: NodeId,
    mut visit: impl FnMut(NodeId, &diting_dom::tree::Node) -> bool,
) {
    let Some(mut cur) = rv.get(root).and_then(|n| n.first_child) else {
        return;
    };
    let mut dummy_depth = 0usize;
    loop {
        let Some(node) = rv.get(cur) else { return };
        if matches!(node.data, NodeData::Element { .. }) && visit(cur, node) {
            return;
        }
        if let Some(child) = node.first_child
            && child != cur
        {
            cur = child;
            continue;
        }
        let Some(next) = step_sibling_or_up(rv, root, node, cur, &mut dummy_depth, |_| {}) else {
            return;
        };
        cur = next;
    }
}

/// Top-down stackless preorder scan for a direct-child pair `anc > child`:
/// tracks parent match state in a 64-bit depth bitmask so `match_child` is
/// skipped on non-matching parents and leaf elements skip `match_anc`.
fn walk_child_pair_generic(
    rv: &DomReadView<'_>,
    root: NodeId,
    mut match_anc: impl FnMut(&diting_dom::tree::Node) -> bool,
    mut match_child: impl FnMut(&diting_dom::tree::Node) -> bool,
    mut on_match: impl FnMut(NodeId) -> bool,
) {
    let Some(root_node) = rv.get(root) else {
        return;
    };
    let Some(mut cur) = root_node.first_child else {
        return;
    };
    let mut anc_mask: u64 = u64::from(match_anc(root_node));
    let mut depth = 1usize;
    loop {
        let Some(node) = rv.get(cur) else { return };
        if matches!(node.data, NodeData::Element { .. }) {
            let par_ok = if depth <= 64 {
                (anc_mask & (1u64 << (depth - 1))) != 0
            } else {
                node.parent
                    .and_then(|p| rv.get(p))
                    .is_some_and(&mut match_anc)
            };
            if par_ok && match_child(node) && on_match(cur) {
                return;
            }
            if let Some(child) = node.first_child
                && child != cur
            {
                if depth < 64 {
                    if match_anc(node) {
                        anc_mask |= 1u64 << depth;
                    } else {
                        anc_mask &= !(1u64 << depth);
                    }
                }
                cur = child;
                depth += 1;
                continue;
            }
        }
        let Some(next) = step_sibling_or_up(rv, root, node, cur, &mut depth, |_| {}) else {
            return;
        };
        cur = next;
    }
}

/// Top-down leaf-skipping stackless preorder scan for a 2-part descendant chain
/// `anc_pred desc_pred`. Skips all leaf elements outside `anc_pred` and
/// eliminates upward parent walks inside matched subtrees.
fn walk_descendant_pair_generic(
    rv: &DomReadView<'_>,
    root: NodeId,
    mut match_anc: impl FnMut(&diting_dom::tree::Node) -> bool,
    mut match_desc: impl FnMut(&diting_dom::tree::Node) -> bool,
    mut on_match: impl FnMut(NodeId) -> bool,
) {
    let mut anc_above_root = false;
    let mut up = Some(root);
    for _ in 0..65_536 {
        let Some(anode) = up.and_then(|aid| rv.get(aid)) else {
            break;
        };
        if match_anc(anode) {
            anc_above_root = true;
            break;
        }
        up = anode.parent;
    }
    if anc_above_root {
        walk_elements_stackless(rv, root, |id, node| match_desc(node) && on_match(id));
        return;
    }
    let Some(mut cur) = rv.get(root).and_then(|n| n.first_child) else {
        return;
    };
    let mut depth = 1usize;
    let mut matched_depth = 0usize;
    loop {
        let Some(node) = rv.get(cur) else { return };
        if matches!(node.data, NodeData::Element { .. }) {
            if matched_depth > 0 {
                if match_desc(node) && on_match(cur) {
                    return;
                }
            } else if node.first_child.is_some() && match_anc(node) {
                matched_depth = depth;
            }
        }
        if let Some(child) = node.first_child
            && child != cur
        {
            cur = child;
            depth += 1;
            continue;
        }
        if matched_depth == depth {
            matched_depth = 0;
        }
        let Some(next) = step_sibling_or_up(rv, root, node, cur, &mut depth, |d| {
            if matched_depth == d {
                matched_depth = 0;
            }
        }) else {
            return;
        };
        cur = next;
    }
}

#[inline(always)]
fn matches_prepared_atom(node: &diting_dom::tree::Node, atom: &PreparedAtom<'_>) -> bool {
    let NodeData::Element { name, attrs, .. } = &node.data else {
        return false;
    };
    if let Some((ref tag_a, tag_s)) = atom.tag
        && !local_eq(&name.local, tag_a, tag_s)
    {
        return false;
    }
    if let Some(cls) = atom.cls {
        if attrs.is_empty() {
            return false;
        }
        return attrs
            .iter()
            .find(|a| a.name.local == local_name!("class") && a.name.ns.is_empty())
            .is_some_and(|a| has_class_token(&a.value, cls));
    }
    true
}

#[inline(always)]
fn matches_direct_exact_attr(
    node: &diting_dom::tree::Node,
    tag: &Option<(Option<LocalName>, &str)>,
    attr_atom: &Option<LocalName>,
    attr_s: &str,
    val: &str,
    html_ci: bool,
) -> bool {
    let NodeData::Element { name, attrs, .. } = &node.data else {
        return false;
    };
    if let Some((tag_a, tag_s)) = tag
        && !local_eq(&name.local, tag_a, tag_s)
    {
        return false;
    }
    if attrs.is_empty() {
        return false;
    }
    if html_ci && name.ns == ns!(html) {
        attrs.iter().any(|a| {
            local_eq(&a.name.local, attr_atom, attr_s)
                && a.name.ns.is_empty()
                && a.value.eq_ignore_ascii_case(val)
        })
    } else {
        let vb = val.as_bytes();
        attrs.iter().any(|a| {
            local_eq(&a.name.local, attr_atom, attr_s)
                && a.name.ns.is_empty()
                && a.value.as_bytes() == vb
        })
    }
}

#[inline]
fn exec_direct_walk(
    rv: &DomReadView<'_>,
    root: NodeId,
    direct: DirectSel<'_>,
    mut on_match: impl FnMut(NodeId) -> bool,
) {
    match direct {
        DirectSel::Atom(a) => direct::walk_direct_atom(rv, root, a, on_match),
        DirectSel::PresentAttr(attr_s) => {
            let attr_a = Some(static_local_name(attr_s).unwrap_or_else(|| LocalName::from(attr_s)));
            walk_elements_stackless(rv, root, |id, node| {
                matches!(&node.data, NodeData::Element { attrs, .. } if !attrs.is_empty() && attrs.iter().any(|a| local_eq(&a.name.local, &attr_a, attr_s) && a.name.ns.is_empty()))
                    && on_match(id)
            });
        }
        DirectSel::ExactAttr { tag, attr, val } => {
            let tag_p = tag.map(|t| (static_local_name(t), t));
            let attr_a = Some(static_local_name(attr).unwrap_or_else(|| LocalName::from(attr)));
            let html_ci = is_ascii_case_insensitive_html_attr(attr);
            walk_elements_stackless(rv, root, |id, node| {
                matches_direct_exact_attr(node, &tag_p, &attr_a, attr, val, html_ci) && on_match(id)
            });
        }
        DirectSel::Pair {
            anc,
            child,
            is_child,
        } => {
            let (ap, cp) = (anc.prepare(), child.prepare());
            if is_child {
                walk_child_pair_generic(
                    rv,
                    root,
                    |n| matches_prepared_atom(n, &ap),
                    |n| matches_prepared_atom(n, &cp),
                    on_match,
                );
            } else {
                walk_descendant_pair_generic(
                    rv,
                    root,
                    |n| matches_prepared_atom(n, &ap),
                    |n| matches_prepared_atom(n, &cp),
                    on_match,
                );
            }
        }
        DirectSel::BareId(_) => {}
    }
}

#[inline]
fn exec_kind_walk(
    rv: &DomReadView<'_>,
    root: NodeId,
    chains: &[ChainSel],
    kind: &FastKind,
    mut on_match: impl FnMut(NodeId) -> bool,
) {
    match kind {
        FastKind::ChildPair => {
            let anc_sel = &chains[0].parts[0];
            let child_sel = &chains[0].parts[1];
            walk_child_pair_generic(
                rv,
                root,
                |n| matches_compound_node(n, anc_sel),
                |n| matches_compound_node(n, child_sel),
                on_match,
            );
        }
        FastKind::General
            if chains.len() == 1
                && chains[0].parts.len() == 2
                && chains[0].combinators[0] == Combinator::Descendant =>
        {
            let anc_sel = &chains[0].parts[0];
            let desc_sel = &chains[0].parts[1];
            walk_descendant_pair_generic(
                rv,
                root,
                |n| matches_compound_node(n, anc_sel),
                |n| matches_compound_node(n, desc_sel),
                on_match,
            );
        }
        _ => {
            walk_elements_stackless(rv, root, |id, node| {
                matches_any_chain_node(rv, node, chains) && on_match(id)
            });
        }
    }
}

/// Shared execution core for `querySelector` and `querySelectorAll`:
/// zero-TLS `DirectSel` bypass first, 64-entry `QUERY_LRU` only for complex
/// selectors. Returns `Some(true)` if the caller should delegate an `#id` query
/// to `DomTree::query_selector*_from`, `Some(false)` when the walk completed,
/// or `None` when full fallback is required.
#[inline]
fn exec_query_fast(
    dom: &DomTree,
    root: NodeId,
    sel: &str,
    first_only: bool,
    mut on_match: impl FnMut(NodeId) -> bool,
) -> Option<bool> {
    if dom.is_xml_document() {
        return None;
    }
    let is_quirks = dom.is_quirks();
    if let Some(direct) = try_parse_direct(sel) {
        if is_quirks && direct.uses_class_or_id() {
            return None;
        }
        if let DirectSel::BareId(id) = direct {
            if first_only {
                if let Some(hit) = dom.get_descendant_by_id_within(root, id) {
                    on_match(hit);
                }
                return Some(false);
            }
            return Some(true);
        }
        if let DirectSel::ExactAttr { tag, attr, val } = direct
            && !is_ascii_case_insensitive_html_attr(attr)
            && dom.len() >= 128
        {
            let attr_a = static_local_name(attr).unwrap_or_else(|| LocalName::from(attr));
            if first_only {
                if let Some(hit) = dom.query_exact_attr_first(root, &attr_a, val, tag) {
                    on_match(hit);
                }
            } else {
                for hit in dom.query_exact_attr_all(root, &attr_a, val, tag) {
                    if on_match(hit) {
                        break;
                    }
                }
            }
            return Some(false);
        }
        let rv = dom.read_view();
        if rv.get(root)?.first_child.is_some() {
            exec_direct_walk(&rv, root, direct, on_match);
        }
        return Some(false);
    }
    QUERY_LRU.with(|cell| {
        let mut lru = cell.borrow_mut();
        let QueryPlan::Chains {
            chains,
            uses_class_or_id,
            kind,
        } = lru.get_or_compile(sel)
        else {
            return None;
        };
        if is_quirks && *uses_class_or_id {
            return None;
        }
        if matches!(kind, FastKind::HasId) {
            return Some(true);
        }
        let rv = dom.read_view();
        if rv.get(root)?.first_child.is_some() {
            exec_kind_walk(&rv, root, chains, kind, on_match);
        }
        Some(false)
    })
}

/// Fast preorder `querySelector` using zero-TLS direct matcher, 64-entry
/// compiled selector LRU, O(1) `#id` lookups, and stackless traversal.
pub(crate) fn try_query_selector_fast(
    dom: &DomTree,
    root: NodeId,
    sel: &str,
) -> Option<Option<NodeId>> {
    let mut hit: Option<NodeId> = None;
    let needs_id = exec_query_fast(dom, root, sel, true, |id| {
        hit = Some(id);
        true
    })?;
    if needs_id {
        return dom.query_selector_from(root, sel).ok();
    }
    Some(hit)
}

/// Fast preorder `querySelectorAll` using zero-TLS direct matcher, 64-entry
/// compiled selector LRU, O(1) `#id` lookups, and stackless traversal.
pub(crate) fn try_query_selector_all_fast(
    dom: &DomTree,
    root: NodeId,
    sel: &str,
) -> Option<Vec<NodeId>> {
    let mut out = Vec::new();
    let needs_id = exec_query_fast(dom, root, sel, false, |id| {
        out.push(id);
        false
    })?;
    if needs_id {
        return dom.query_selector_all_from(root, sel).ok();
    }
    Some(out)
}

/// Fast `Element.prototype.matches` using zero-TLS direct matcher and 64-entry LRU.
pub(crate) fn try_matches_selector_fast(dom: &DomTree, target: NodeId, sel: &str) -> Option<bool> {
    if dom.is_xml_document() {
        return None;
    }
    let is_quirks = dom.is_quirks();
    if let Some(direct) = try_parse_direct(sel) {
        if is_quirks && direct.uses_class_or_id() {
            return None;
        }
        let rv = dom.read_view();
        let Some(node) = rv.get(target) else {
            return Some(false);
        };
        return Some(matches_direct_node(&rv, node, direct));
    }
    QUERY_LRU.with(|cell| {
        let mut lru = cell.borrow_mut();
        let QueryPlan::Chains {
            chains,
            uses_class_or_id,
            ..
        } = lru.get_or_compile(sel)
        else {
            return None;
        };
        if is_quirks && *uses_class_or_id {
            return None;
        }
        let rv = dom.read_view();
        Some(
            rv.get(target)
                .is_some_and(|node| matches_any_chain_node(&rv, node, chains)),
        )
    })
}

#[inline]
fn matches_direct_node(
    rv: &DomReadView<'_>,
    node: &diting_dom::tree::Node,
    direct: DirectSel<'_>,
) -> bool {
    match direct {
        DirectSel::BareId(id) => matches!(
            &node.data,
            NodeData::Element { attrs, .. }
                if attrs.iter().any(|a| a.name.local == local_name!("id") && a.name.ns.is_empty() && a.value == id)
        ),
        DirectSel::Atom(a) => matches_prepared_atom(node, &a.prepare()),
        DirectSel::PresentAttr(attr_s) => {
            let attr_a = static_local_name(attr_s);
            matches!(
                &node.data,
                NodeData::Element { attrs, .. }
                    if attrs.iter().any(|a| local_eq(&a.name.local, &attr_a, attr_s) && a.name.ns.is_empty())
            )
        }
        DirectSel::ExactAttr { tag, attr, val } => matches_direct_exact_attr(
            node,
            &tag.map(|t| (static_local_name(t), t)),
            &static_local_name(attr),
            attr,
            val,
            is_ascii_case_insensitive_html_attr(attr),
        ),
        DirectSel::Pair {
            anc,
            child,
            is_child,
        } => {
            if !matches_prepared_atom(node, &child.prepare()) {
                return false;
            }
            let ap = anc.prepare();
            if is_child {
                return node
                    .parent
                    .and_then(|p| rv.get(p))
                    .is_some_and(|pn| matches_prepared_atom(pn, &ap));
            }
            let mut cur = node.parent;
            while let Some(p) = cur {
                let Some(pn) = rv.get(p) else { break };
                if matches_prepared_atom(pn, &ap) {
                    return true;
                }
                cur = pn.parent;
            }
            false
        }
    }
}

#[inline]
fn fmt_u32_ascii(mut n: u32, buf: &mut [u8; 16]) -> &[u8] {
    if n == 0 {
        buf[15] = b'0';
        return &buf[15..];
    }
    let mut i = 16usize;
    while n > 0 {
        i -= 1;
        buf[i] = b'0' + (n % 10) as u8;
        n /= 10;
    }
    &buf[i..]
}

/// Construct a tamper-proof static `NodeList` directly in Rust from a slice of
/// V8 elements via a native 2-internal-field `IndexedPropertyHandler` instance
/// (zero per-index `v8::String` / `define_own_property` / `LookupIterator`
/// overhead), with snapshot-bake and pre-hardening fallbacks.
pub(crate) fn build_static_nodelist_direct<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    receiver: Local<'_, v8::Object>,
    elems: &[Local<'s, v8::Value>],
) -> Option<Local<'s, v8::Value>> {
    let nl: Local<'s, v8::Value> = if (elems.is_empty() || elems.len() > 8)
        && let Some(nl_obj) =
            super::collections_api::try_build_static_nodelist_native(scope, global, elems)
    {
        nl_obj.into()
    } else if crate::webidl::core::v8_util::priv_get(scope, global, b"diting#g:mkCollection")
        .is_some()
        && let Some(nl_obj) = super::dom_shims_events::alloc_nodelist_obj(scope, global)
    {
        let len = elems.len().min(1_000_000) as u32;
        let items_copy = v8::Array::new_with_elements(scope, &elems[..len as usize]);
        let mut num_buf = [0u8; 16];
        for (i, &v) in elems[..len as usize].iter().enumerate() {
            let digits = fmt_u32_ascii(i as u32, &mut num_buf);
            if let Some(ik) =
                v8::String::new_from_one_byte(scope, digits, v8::NewStringType::Normal)
            {
                let _ = nl_obj.define_own_property(
                    scope,
                    ik.into(),
                    v,
                    v8::PropertyAttribute::READ_ONLY,
                );
            }
        }
        let len_pk = crate::webidl::core::v8_util::priv_key_bytes(scope, b"diting#static-nl-len");
        let items_pk =
            crate::webidl::core::v8_util::priv_key_bytes(scope, b"diting#static-nl-items");
        let lenv = v8::Integer::new_from_unsigned(scope, len);
        let _ = nl_obj.set_private(scope, len_pk, lenv.into());
        let _ = nl_obj.set_private(scope, items_pk, items_copy.into());
        nl_obj.into()
    } else {
        let out = v8::Array::new_with_elements(scope, elems);
        let k = crate::webidl::core::v8_util::istr(scope, b"_nodeList");
        let f = Local::<v8::Function>::try_from(global.get(scope, k.into())?).ok()?;
        f.call(scope, global.into(), &[out.into()])?
    };
    if crate::dom_wrapper::has_creation_realms(scope) {
        let rid = crate::webidl::iframe::iframe_proto::receiver_realm_id(scope, receiver);
        if rid != 0
            && let Ok(nl_obj) = Local::<v8::Object>::try_from(nl)
        {
            let top_g =
                crate::webidl::iframe::iframe_context::top_global_for_child_global(scope, global)
                    .unwrap_or_else(|| Local::new(scope, global));
            crate::webidl::iframe::iframe_proto::reproto_host_obj_to_realm(
                scope, top_g, rid, nl_obj,
            );
        }
    }
    Some(nl)
}

/// Scope-level wrapper for `Element.prototype.matches` delegating to the 64-entry LRU.
#[inline]
pub(crate) fn matches_fast_in_scope(
    scope: &v8::PinScope<'_, '_>,
    id: i32,
    sel: &str,
) -> Option<bool> {
    crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
        try_matches_selector_fast(h.0, NodeId::new(id as u32), sel)
    })
    .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_tree() -> DomTree {
        diting_dom::parse_html(
            r##"<!DOCTYPE html>
            <html><body>
              <section id="todoapp">
                <ul class="todo-list">
                  <li data-id="1" class="completed">
                    <div class="view">
                      <input class="toggle" type="checkbox" checked>
                      <label>One</label>
                      <button class="destroy"></button>
                    </div>
                  </li>
                  <li data-id="2" class="active item">
                    <div class="view">
                      <input class="toggle" type="checkbox">
                      <label>Two</label>
                      <button class="destroy"></button>
                    </div>
                  </li>
                </ul>
                <ul class="filters"><li><a href="#/">All</a></li></ul>
              </section>
            </body></html>"##,
        )
    }

    #[test]
    fn fast_query_matches_domtree_reference_on_hot_selectors() {
        let dom = sample_tree();
        let doc = dom.document();
        for sel in [
            "#todoapp",
            ".todo-list",
            ".todo-list li",
            ".todo-list > li",
            "ul.todo-list li.completed",
            "li.active.item",
            "input.toggle",
            r#"input[type="checkbox"]"#,
            r#"[data-id="2"]"#,
            "[checked]",
            ".view > label",
            ".filters li a",
            ".toggle, .destroy",
            "#todoapp .view > button.destroy",
        ] {
            let fast_first = try_query_selector_fast(&dom, doc, sel).expect(sel);
            let ref_first = dom.query_selector_from(doc, sel).unwrap();
            assert_eq!(fast_first, ref_first, "querySelector mismatch for {sel}");

            let fast_all = try_query_selector_all_fast(&dom, doc, sel).expect(sel);
            let ref_all = dom.query_selector_all_from(doc, sel).unwrap();
            assert_eq!(fast_all, ref_all, "querySelectorAll mismatch for {sel}");

            if let Some(hit) = fast_first {
                assert_eq!(try_matches_selector_fast(&dom, hit, sel), Some(true));
            }
        }
        // Ancestor above query root must match per DOM spec.
        let ul = dom
            .query_selector_from(doc, "ul.todo-list")
            .unwrap()
            .unwrap();
        assert_eq!(
            try_query_selector_all_fast(&dom, ul, "#todoapp label"),
            Some(dom.query_selector_all_from(ul, "#todoapp label").unwrap())
        );
    }

    #[test]
    fn unsupported_and_invalid_selectors_fall_back() {
        let dom = sample_tree();
        let doc = dom.document();
        for sel in [
            "li:first-child",
            "input:checked",
            "li + li",
            "li ~ li",
            r##"a[href^="#"]"##,
            "div..bad",
            "",
            "> li",
        ] {
            assert!(
                try_query_selector_fast(&dom, doc, sel).is_none(),
                "expected fallback for {sel:?}"
            );
        }
    }

    #[test]
    fn lru_evicts_at_capacity_64() {
        let mut lru = QueryLru::new();
        for i in 0..80 {
            let sel = format!(".cls-{i}");
            assert!(matches!(lru.get_or_compile(&sel), QueryPlan::Chains { .. }));
        }
        assert_eq!(lru.entries.len(), LRU_CAPACITY);
        assert_eq!(lru.entries[0].key, ".cls-79");
        // Promote an older entry to MRU.
        let _ = lru.get_or_compile(".cls-20");
        assert_eq!(lru.entries[0].key, ".cls-20");
    }

    #[test]
    fn direct_sel_bypasses_query_lru_for_hot_selectors() {
        let dom = sample_tree();
        let doc = dom.document();
        QUERY_LRU.with(|c| c.borrow_mut().entries.clear());
        for sel in [
            "#todoapp",
            ".todo-list",
            "label",
            "input.toggle",
            "[checked]",
            r#"[data-id="1"]"#,
            r#"input[type="checkbox"]"#,
            ".todo-list li",
            ".todo-list > li",
            "ul.todo-list li.completed",
            ".view > label",
        ] {
            assert!(
                try_parse_direct(sel).is_some(),
                "expected DirectSel for {sel}"
            );
            assert_eq!(
                try_query_selector_fast(&dom, doc, sel).unwrap(),
                dom.query_selector_from(doc, sel).unwrap(),
                "querySelector mismatch for {sel}"
            );
            assert_eq!(
                try_query_selector_all_fast(&dom, doc, sel).unwrap(),
                dom.query_selector_all_from(doc, sel).unwrap(),
                "querySelectorAll mismatch for {sel}"
            );
        }
        // None of the direct selectors should have touched QUERY_LRU!
        let lru_len = QUERY_LRU.with(|c| c.borrow().entries.len());
        assert_eq!(lru_len, 0, "direct selectors must bypass QUERY_LRU");
    }

    #[test]
    fn fast_query_handles_dup_ids_html_ci_attrs_and_nested_descendants() {
        let dom = diting_dom::parse_html(
            r##"<!DOCTYPE html>
            <html><body>
              <div id="dup" class="box">
                <div id="dup" class="box">
                  <input type="checkbox" data-tag="AbC">
                  <span class="leaf">inner</span>
                </div>
                <span class="leaf">mid</span>
              </div>
              <div class="box"><span class="after">sibling</span></div>
            </body></html>"##,
        );
        let doc = dom.document();
        for sel in [
            "#dup",
            "div#dup",
            "#dup span.leaf",
            r#"input[type="CHECKBOX"]"#,
            r#"input[type="CheckBox"]"#,
            r#"[type="CHECKBOX"]"#,
            r#"[data-tag="AbC"]"#,
            r#"[data-tag="abc"]"#,
            ".box .box",
            ".box span",
            "div div",
            "span",
            ".leaf",
        ] {
            let fast_first = try_query_selector_fast(&dom, doc, sel).expect(sel);
            let ref_first = dom.query_selector_from(doc, sel).unwrap();
            assert_eq!(fast_first, ref_first, "first mismatch for {sel}");

            let fast_all = try_query_selector_all_fast(&dom, doc, sel).expect(sel);
            let ref_all = dom.query_selector_all_from(doc, sel).unwrap();
            assert_eq!(fast_all, ref_all, "all mismatch for {sel}");
        }
        // Strict descendant when `root` itself carries `#dup` must find the nested `#dup`.
        let outer_dup = dom.query_selector_from(doc, "#dup").unwrap().unwrap();
        assert_eq!(
            try_query_selector_fast(&dom, outer_dup, "#dup"),
            Some(dom.query_selector_from(outer_dup, "#dup").unwrap())
        );
        assert_ne!(
            try_query_selector_fast(&dom, outer_dup, "#dup").unwrap(),
            Some(outer_dup)
        );
    }

    #[test]
    fn direct_exact_attr_bypasses_lru_and_matches_reference() {
        let mut html = String::from("<!DOCTYPE html><html><body><ul class=\"todo-list\">");
        for i in 0..120 {
            html.push_str(&format!(
                "<li data-id=\"{i}\"><div class=\"view\"><input class=\"toggle\" type=\"checkbox\"><label>Item {i}</label><button class=\"destroy\"></button></div></li>"
            ));
        }
        html.push_str("</ul></body></html>");
        let dom = diting_dom::parse_html(&html);
        let doc = dom.document();

        // Prime a static selector in QUERY_LRU, then issue 120 dynamic `[data-id="i"]`
        // and `li[data-id="i"]` queries: static selector must NOT be evicted.
        let _ = try_query_selector_fast(&dom, doc, ".todo-list");
        let lru_len_before = QUERY_LRU.with(|c| c.borrow().entries.len());

        for i in 0..120 {
            for sel in [
                format!(r#"[data-id="{i}"]"#),
                format!(r#"li[data-id="{i}"]"#),
                format!(r#"li[data-id='{i}']"#),
            ] {
                let got = try_query_selector_fast(&dom, doc, &sel).expect(&sel);
                let expected = dom.query_selector_from(doc, &sel).unwrap();
                assert_eq!(got, expected, "mismatch for {sel}");
                if let Some(hit) = got {
                    assert_eq!(try_matches_selector_fast(&dom, hit, &sel), Some(true));
                }
            }
        }
        let lru_len_after = QUERY_LRU.with(|c| c.borrow().entries.len());
        assert_eq!(
            lru_len_before, lru_len_after,
            "dynamic exact-attr selectors must not pollute QUERY_LRU"
        );
        // Case-insensitive flag `[data-id="1" i]` must still fall back safely.
        assert!(try_query_selector_fast(&dom, doc, r#"[data-id="1" i]"#).is_none());
        // Compound with tag+class and child pair parity.
        for sel in [
            "ul.todo-list > li",
            "input.toggle",
            "button.destroy",
            ".view > label",
            "div[data-id=\"1\"]",
        ] {
            assert_eq!(
                try_query_selector_all_fast(&dom, doc, sel),
                Some(dom.query_selector_all_from(doc, sel).unwrap()),
                "all mismatch for {sel}"
            );
        }
    }

    #[test]
    fn has_class_token_edge_cases() {
        assert!(!has_class_token("", ""));
        assert!(!has_class_token("a", ""));
        assert!(!has_class_token("", "a"));
        assert!(has_class_token("a", "a"));
        assert!(!has_class_token("a", "b"));
        assert!(has_class_token("  \t\n\x0c\r a \t\n ", "a"));
        assert!(has_class_token("foo bar baz", "foo"));
        assert!(has_class_token("foo bar baz", "bar"));
        assert!(has_class_token("foo bar baz", "baz"));
        assert!(!has_class_token("foo bar baz", "ba"));
        assert!(!has_class_token("foo bar baz", "ar"));
        assert!(!has_class_token("spectrum-Button--cta", "spectrum-Button"));
        assert!(has_class_token(
            "spectrum-Button spectrum-Button--cta spectrum-Button--sizeM",
            "spectrum-Button--cta"
        ));
        assert!(!has_class_token(
            "spectrum-Button spectrum-Button--cta",
            "spectrum-Button--quiet"
        ));
        // Vertical tab (\x0b) is NOT HTML/CSS ASCII whitespace.
        assert!(!has_class_token("foo\x0bbar", "foo"));
        assert!(!has_class_token("foo\x0bbar", "bar"));
        assert!(has_class_token("foo\x0bbar", "foo\x0bbar"));
    }
}
