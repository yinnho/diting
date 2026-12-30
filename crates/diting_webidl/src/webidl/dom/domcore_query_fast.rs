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
pub(crate) use direct::QuerySelEpochCache;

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
        "audio" => local_name!("audio"), "b" => local_name!("b"), "base" => local_name!("base"),
        "blockquote" => local_name!("blockquote"), "body" => local_name!("body"), "br" => local_name!("br"),
        "button" => local_name!("button"), "canvas" => local_name!("canvas"), "caption" => local_name!("caption"),
        "circle" => local_name!("circle"), "code" => local_name!("code"), "col" => local_name!("col"),
        "colgroup" => local_name!("colgroup"), "datalist" => local_name!("datalist"), "dd" => local_name!("dd"),
        "defs" => local_name!("defs"), "del" => local_name!("del"), "details" => local_name!("details"),
        "dialog" => local_name!("dialog"), "div" => local_name!("div"), "dl" => local_name!("dl"),
        "dt" => local_name!("dt"), "em" => local_name!("em"), "embed" => local_name!("embed"),
        "fieldset" => local_name!("fieldset"), "figcaption" => local_name!("figcaption"), "figure" => local_name!("figure"),
        "footer" => local_name!("footer"), "form" => local_name!("form"), "g" => local_name!("g"),
        "h1" => local_name!("h1"), "h2" => local_name!("h2"), "h3" => local_name!("h3"),
        "h4" => local_name!("h4"), "h5" => local_name!("h5"), "h6" => local_name!("h6"),
        "head" => local_name!("head"), "header" => local_name!("header"), "hgroup" => local_name!("hgroup"),
        "hr" => local_name!("hr"), "html" => local_name!("html"), "i" => local_name!("i"),
        "iframe" => local_name!("iframe"), "img" => local_name!("img"), "input" => local_name!("input"),
        "ins" => local_name!("ins"), "kbd" => local_name!("kbd"), "label" => local_name!("label"),
        "legend" => local_name!("legend"), "li" => local_name!("li"), "line" => local_name!("line"),
        "link" => local_name!("link"), "main" => local_name!("main"), "map" => local_name!("map"),
        "mark" => local_name!("mark"), "menu" => local_name!("menu"), "meta" => local_name!("meta"),
        "meter" => local_name!("meter"), "nav" => local_name!("nav"), "noscript" => local_name!("noscript"),
        "object" => local_name!("object"), "ol" => local_name!("ol"), "optgroup" => local_name!("optgroup"),
        "option" => local_name!("option"), "output" => local_name!("output"), "p" => local_name!("p"),
        "path" => local_name!("path"), "picture" => local_name!("picture"), "polygon" => local_name!("polygon"),
        "polyline" => local_name!("polyline"), "pre" => local_name!("pre"), "progress" => local_name!("progress"),
        "q" => local_name!("q"), "rect" => local_name!("rect"), "s" => local_name!("s"),
        "samp" => local_name!("samp"), "script" => local_name!("script"), "search" => local_name!("search"),
        "section" => local_name!("section"), "select" => local_name!("select"), "slot" => local_name!("slot"),
        "small" => local_name!("small"), "source" => local_name!("source"), "span" => local_name!("span"),
        "strong" => local_name!("strong"), "style" => local_name!("style"), "sub" => local_name!("sub"),
        "summary" => local_name!("summary"), "sup" => local_name!("sup"), "svg" => local_name!("svg"),
        "table" => local_name!("table"), "tbody" => local_name!("tbody"), "td" => local_name!("td"),
        "template" => local_name!("template"), "text" => local_name!("text"), "textarea" => local_name!("textarea"),
        "tfoot" => local_name!("tfoot"), "th" => local_name!("th"), "thead" => local_name!("thead"),
        "time" => local_name!("time"), "title" => local_name!("title"), "tr" => local_name!("tr"),
        "track" => local_name!("track"), "u" => local_name!("u"), "ul" => local_name!("ul"),
        "use" => local_name!("use"), "var" => local_name!("var"), "video" => local_name!("video"),
        "wbr" => local_name!("wbr"),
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

#[derive(Clone, Copy)]
enum DirectAtom<'a> {
    Tag(&'a str),
    Class(&'a str),
    TagClass(&'a str, &'a str),
}

struct PreparedAtom<'a> {
    tag: Option<LocalName>,
    cls: Option<direct::ClassMatcher<'a>>,
}

impl<'a> DirectAtom<'a> {
    #[inline]
    fn uses_class(self) -> bool {
        !matches!(self, DirectAtom::Tag(_))
    }

    #[inline]
    fn is_base_tag(self) -> bool {
        matches!(
            self,
            DirectAtom::Tag("base") | DirectAtom::TagClass("base", _)
        )
    }

    #[inline]
    fn prepare(self) -> PreparedAtom<'a> {
        match self {
            DirectAtom::Tag(t) => PreparedAtom {
                tag: Some(direct::intern_local_name_fast(t)),
                cls: None,
            },
            DirectAtom::Class(c) => PreparedAtom {
                tag: None,
                cls: Some(direct::ClassMatcher::new(c)),
            },
            DirectAtom::TagClass(t, c) => PreparedAtom {
                tag: Some(direct::intern_local_name_fast(t)),
                cls: Some(direct::ClassMatcher::new(c)),
            },
        }
    }
}

#[derive(Clone, Copy)]
enum DirectSel<'a> {
    BareId(&'a str),
    Atom(DirectAtom<'a>),
    PresentAttr {
        tag: Option<&'a str>,
        attr: &'a str,
    },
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
            DirectSel::PresentAttr { .. } | DirectSel::ExactAttr { .. } => false,
            DirectSel::Pair { anc, child, .. } => anc.uses_class() || child.uses_class(),
        }
    }

    #[inline]
    fn requires_base(&self) -> bool {
        match *self {
            DirectSel::BareId(_) => false,
            DirectSel::Atom(a) => a.is_base_tag(),
            DirectSel::PresentAttr { tag, .. } | DirectSel::ExactAttr { tag, .. } => {
                tag == Some("base")
            }
            DirectSel::Pair { anc, child, .. } => anc.is_base_tag() || child.is_base_tag(),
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
        None => Some(DirectSel::PresentAttr { tag, attr }),
        Some(val) => Some(DirectSel::ExactAttr { tag, attr, val }),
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
    if !sel.is_ascii() {
        return QueryPlan::Unsupported;
    }
    let trimmed = sel.trim_matches(|c: char| is_css_ws(c as u8));
    if trimmed.is_empty() || trimmed.len() > 256 {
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

pub(super) use direct::has_class_token;

#[inline(always)]
fn attrs_has_exact_cs(attrs: &[diting_dom::tree::Attribute], k: &LocalName, val: &str) -> bool {
    if attrs.is_empty() {
        return false;
    }
    let vbytes = val.as_bytes();
    for a in attrs {
        if a.name.local == *k && a.name.ns == ns!() && a.value.as_bytes() == vbytes {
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
            if a.name.local == *k && a.name.ns == ns!() && a.value.eq_ignore_ascii_case(val) {
                return true;
            }
        }
    } else {
        let vbytes = val.as_bytes();
        for a in attrs {
            if a.name.local == *k && a.name.ns == ns!() && a.value.as_bytes() == vbytes {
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
            a.name.local == local_name!("id") && a.name.ns == ns!() && a.value == *want_id
        });
        if !hit {
            return false;
        }
    }
    if !c.classes.is_empty() {
        let Some(cls_attr) = attrs
            .iter()
            .find(|a| a.name.local == local_name!("class") && a.name.ns == ns!())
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
                .any(|a| a.name.local == *k && a.name.ns == ns!()),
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

#[inline(always)]
fn matches_prepared_atom(node: &diting_dom::tree::Node, atom: &PreparedAtom<'_>) -> bool {
    let NodeData::Element { name, attrs, .. } = &node.data else {
        return false;
    };
    if let Some(ref tag_a) = atom.tag
        && name.local != *tag_a
    {
        return false;
    }
    if let Some(ref cls) = atom.cls {
        if attrs.is_empty() {
            return false;
        }
        for a in attrs {
            if a.name.local == local_name!("class") && a.name.ns == ns!() {
                return cls.matches(&a.value);
            }
        }
        return false;
    }
    true
}

#[inline(always)]
fn matches_direct_present_attr(
    node: &diting_dom::tree::Node,
    tag: &Option<LocalName>,
    attr_atom: &LocalName,
) -> bool {
    let NodeData::Element { name, attrs, .. } = &node.data else {
        return false;
    };
    if let Some(tag_a) = tag
        && name.local != *tag_a
    {
        return false;
    }
    !attrs.is_empty()
        && attrs
            .iter()
            .any(|a| a.name.local == *attr_atom && a.name.ns == ns!())
}

#[inline(always)]
fn matches_direct_exact_attr(
    node: &diting_dom::tree::Node,
    tag: &Option<LocalName>,
    attr_atom: &LocalName,
    val: &str,
    html_ci: bool,
) -> bool {
    let NodeData::Element { name, attrs, .. } = &node.data else {
        return false;
    };
    if let Some(tag_a) = tag
        && name.local != *tag_a
    {
        return false;
    }
    if attrs.is_empty() {
        return false;
    }
    if html_ci && name.ns == ns!(html) {
        attrs.iter().any(|a| {
            a.name.local == *attr_atom && a.name.ns == ns!() && a.value.eq_ignore_ascii_case(val)
        })
    } else {
        let vb = val.as_bytes();
        attrs
            .iter()
            .any(|a| a.name.local == *attr_atom && a.name.ns == ns!() && a.value.as_bytes() == vb)
    }
}

#[inline]
fn exec_direct_first(rv: &DomReadView<'_>, root: NodeId, direct: DirectSel<'_>) -> Option<NodeId> {
    match direct {
        DirectSel::Atom(a) => direct::walk_direct_atom_first(rv, root, a),
        DirectSel::PresentAttr { tag, attr } => {
            let tag_a = tag.map(direct::intern_local_name_fast);
            let attr_a = direct::intern_local_name_fast(attr);
            direct::walk_elements_stack_first(rv, root, |node| {
                matches_direct_present_attr(node, &tag_a, &attr_a)
            })
        }
        DirectSel::ExactAttr { tag, attr, val } => {
            let tag_a = tag.map(direct::intern_local_name_fast);
            let attr_a = direct::intern_local_name_fast(attr);
            let html_ci = is_ascii_case_insensitive_html_attr(attr);
            direct::walk_elements_stack_first(rv, root, |node| {
                matches_direct_exact_attr(node, &tag_a, &attr_a, val, html_ci)
            })
        }
        DirectSel::Pair {
            anc,
            child,
            is_child,
        } => {
            let (ap, cp) = (anc.prepare(), child.prepare());
            let mut hit = None;
            if is_child {
                direct::walk_child_pair_stack(
                    rv,
                    root,
                    |n| matches_prepared_atom(n, &ap),
                    |n| matches_prepared_atom(n, &cp),
                    |id| {
                        hit = Some(id);
                        true
                    },
                );
            } else {
                direct::walk_descendant_pair_stack(
                    rv,
                    root,
                    |n| matches_prepared_atom(n, &ap),
                    |n| matches_prepared_atom(n, &cp),
                    |id| {
                        hit = Some(id);
                        true
                    },
                );
            }
            hit
        }
        DirectSel::BareId(_) => None,
    }
}

#[inline]
fn exec_direct_all(
    rv: &DomReadView<'_>,
    root: NodeId,
    direct: DirectSel<'_>,
    out: &mut Vec<NodeId>,
) {
    match direct {
        DirectSel::Atom(a) => direct::walk_direct_atom_all(rv, root, a, out),
        DirectSel::PresentAttr { tag, attr } => {
            let tag_a = tag.map(direct::intern_local_name_fast);
            let attr_a = direct::intern_local_name_fast(attr);
            direct::walk_elements_stack_all(
                rv,
                root,
                |node| matches_direct_present_attr(node, &tag_a, &attr_a),
                out,
            );
        }
        DirectSel::ExactAttr { tag, attr, val } => {
            let tag_a = tag.map(direct::intern_local_name_fast);
            let attr_a = direct::intern_local_name_fast(attr);
            let html_ci = is_ascii_case_insensitive_html_attr(attr);
            direct::walk_elements_stack_all(
                rv,
                root,
                |node| matches_direct_exact_attr(node, &tag_a, &attr_a, val, html_ci),
                out,
            );
        }
        DirectSel::Pair {
            anc,
            child,
            is_child,
        } => {
            let (ap, cp) = (anc.prepare(), child.prepare());
            if is_child {
                direct::walk_child_pair_stack(
                    rv,
                    root,
                    |n| matches_prepared_atom(n, &ap),
                    |n| matches_prepared_atom(n, &cp),
                    |id| {
                        out.push(id);
                        false
                    },
                );
            } else {
                direct::walk_descendant_pair_stack(
                    rv,
                    root,
                    |n| matches_prepared_atom(n, &ap),
                    |n| matches_prepared_atom(n, &cp),
                    |id| {
                        out.push(id);
                        false
                    },
                );
            }
        }
        DirectSel::BareId(_) => {}
    }
}

#[inline]
fn exec_kind_first(
    rv: &DomReadView<'_>,
    root: NodeId,
    chains: &[ChainSel],
    kind: &FastKind,
) -> Option<NodeId> {
    let mut hit = None;
    match kind {
        FastKind::ChildPair => {
            let anc_sel = &chains[0].parts[0];
            let child_sel = &chains[0].parts[1];
            direct::walk_child_pair_stack(
                rv,
                root,
                |n| matches_compound_node(n, anc_sel),
                |n| matches_compound_node(n, child_sel),
                |id| {
                    hit = Some(id);
                    true
                },
            );
        }
        FastKind::General
            if chains.len() == 1
                && chains[0].parts.len() == 2
                && chains[0].combinators[0] == Combinator::Descendant =>
        {
            let anc_sel = &chains[0].parts[0];
            let desc_sel = &chains[0].parts[1];
            direct::walk_descendant_pair_stack(
                rv,
                root,
                |n| matches_compound_node(n, anc_sel),
                |n| matches_compound_node(n, desc_sel),
                |id| {
                    hit = Some(id);
                    true
                },
            );
        }
        _ => {
            return direct::walk_elements_stack_first(rv, root, |node| {
                matches_any_chain_node(rv, node, chains)
            });
        }
    }
    hit
}

#[inline]
fn exec_kind_all(
    rv: &DomReadView<'_>,
    root: NodeId,
    chains: &[ChainSel],
    kind: &FastKind,
    out: &mut Vec<NodeId>,
) {
    match kind {
        FastKind::ChildPair => {
            let anc_sel = &chains[0].parts[0];
            let child_sel = &chains[0].parts[1];
            direct::walk_child_pair_stack(
                rv,
                root,
                |n| matches_compound_node(n, anc_sel),
                |n| matches_compound_node(n, child_sel),
                |id| {
                    out.push(id);
                    false
                },
            );
        }
        FastKind::General
            if chains.len() == 1
                && chains[0].parts.len() == 2
                && chains[0].combinators[0] == Combinator::Descendant =>
        {
            let anc_sel = &chains[0].parts[0];
            let desc_sel = &chains[0].parts[1];
            direct::walk_descendant_pair_stack(
                rv,
                root,
                |n| matches_compound_node(n, anc_sel),
                |n| matches_compound_node(n, desc_sel),
                |id| {
                    out.push(id);
                    false
                },
            );
        }
        _ => {
            direct::walk_elements_stack_all(
                rv,
                root,
                |node| matches_any_chain_node(rv, node, chains),
                out,
            );
        }
    }
}

/// Try O(1) `#id`-anchored first-match resolution for single chains (`tag#id`,
/// `#id .desc`, etc.). Returns `Some(opt_hit)` when resolved soundly, or `None`
/// to delegate to `DomTree::query_selector_from` (e.g. duplicate `#id` edge cases).
#[inline]
fn try_has_id_first(dom: &DomTree, root: NodeId, chains: &[ChainSel]) -> Option<Option<NodeId>> {
    if chains.len() != 1 {
        return None;
    }
    let ch = &chains[0];
    let want_id = ch.parts[0].id.as_deref()?;
    if ch.parts.len() == 1 {
        let Some(cand) = dom.get_descendant_by_id_within(root, want_id) else {
            return Some(None);
        };
        let rv = dom.read_view();
        if rv
            .get(cand)
            .is_some_and(|n| matches_compound_node(n, &ch.parts[0]))
        {
            return Some(Some(cand));
        }
        return None;
    }
    if ch.parts.len() == 2 && ch.combinators[0] == Combinator::Descendant {
        // First check if `root` or an ancestor above `root` satisfies `parts[0]`.
        let above = {
            let rv = dom.read_view();
            let mut cur = Some(root);
            let mut found = false;
            for _ in 0..65_536 {
                let Some(n) = cur.and_then(|aid| rv.get(aid)) else {
                    break;
                };
                if matches_compound_node(n, &ch.parts[0]) {
                    found = true;
                    break;
                }
                cur = n.parent;
            }
            found
        };
        if above {
            let rv = dom.read_view();
            return Some(direct::walk_elements_stack_first(&rv, root, |n| {
                matches_compound_node(n, &ch.parts[1])
            }));
        }
        let Some(anc) = dom.get_descendant_by_id_within(root, want_id) else {
            return Some(None);
        };
        let rv = dom.read_view();
        if rv
            .get(anc)
            .is_some_and(|n| matches_compound_node(n, &ch.parts[0]))
            && let Some(hit) = direct::walk_elements_stack_first(&rv, anc, |n| {
                matches_compound_node(n, &ch.parts[1])
            })
        {
            return Some(Some(hit));
        }
    }
    None
}

/// Fast preorder `querySelector` using zero-TLS direct matcher, 64-entry
/// compiled selector LRU, O(1) `#id` / `<base>` lookups, and stack-DFS traversal.
pub(crate) fn try_query_selector_fast(
    dom: &DomTree,
    root: NodeId,
    sel: &str,
) -> Option<Option<NodeId>> {
    if dom.is_xml_document() {
        return None;
    }
    let is_quirks = dom.is_quirks();
    if let Some(direct) = try_parse_direct(sel) {
        if is_quirks && direct.uses_class_or_id() {
            return None;
        }
        if direct.requires_base() && !dom.may_have_base() {
            return Some(None);
        }
        if let DirectSel::BareId(id) = direct {
            return Some(dom.get_descendant_by_id_within(root, id));
        }
        if let DirectSel::ExactAttr { tag, attr, val } = direct
            && !is_ascii_case_insensitive_html_attr(attr)
            && dom.len() >= 128
        {
            let attr_a = direct::intern_local_name_fast(attr);
            return Some(dom.query_exact_attr_first(root, &attr_a, val, tag));
        }
        let rv = dom.read_view();
        if rv.get(root)?.first_child.is_none() {
            return Some(None);
        }
        return Some(exec_direct_first(&rv, root, direct));
    }
    let id_fallback = QUERY_LRU.with(|cell| {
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
            if let Some(resolved) = try_has_id_first(dom, root, chains) {
                return Some(Ok(resolved));
            }
            return Some(Err(()));
        }
        let rv = dom.read_view();
        if rv.get(root)?.first_child.is_none() {
            return Some(Ok(None));
        }
        Some(Ok(exec_kind_first(&rv, root, chains, kind)))
    })?;
    match id_fallback {
        Ok(res) => Some(res),
        Err(()) => dom.query_selector_from(root, sel).ok(),
    }
}

/// Fast preorder `querySelectorAll` using zero-TLS direct matcher, 64-entry
/// compiled selector LRU, O(1) `<base>`/`[attr="val"]` lookups, and
/// stack-buffered `[NodeId; 64]` stack-DFS traversal.
pub(crate) fn try_query_selector_all_fast(
    dom: &DomTree,
    root: NodeId,
    sel: &str,
) -> Option<Vec<NodeId>> {
    if dom.is_xml_document() {
        return None;
    }
    let is_quirks = dom.is_quirks();
    if let Some(direct) = try_parse_direct(sel) {
        if is_quirks && direct.uses_class_or_id() {
            return None;
        }
        if direct.requires_base() && !dom.may_have_base() {
            return Some(Vec::new());
        }
        if let DirectSel::BareId(_) = direct {
            return dom.query_selector_all_from(root, sel).ok();
        }
        if let DirectSel::ExactAttr { tag, attr, val } = direct
            && !is_ascii_case_insensitive_html_attr(attr)
            && dom.len() >= 128
        {
            let attr_a = direct::intern_local_name_fast(attr);
            return Some(dom.query_exact_attr_all(root, &attr_a, val, tag));
        }
        let rv = dom.read_view();
        if rv.get(root)?.first_child.is_none() {
            return Some(Vec::new());
        }
        let mut out = Vec::new();
        exec_direct_all(&rv, root, direct, &mut out);
        return Some(out);
    }
    let mut out = Vec::new();
    let needs_id = QUERY_LRU.with(|cell| {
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
            exec_kind_all(&rv, root, chains, kind, &mut out);
        }
        Some(false)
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
        if direct.requires_base() && !dom.may_have_base() {
            return Some(false);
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
                if attrs.iter().any(|a| a.name.local == local_name!("id") && a.name.ns == ns!() && a.value == id)
        ),
        DirectSel::Atom(a) => matches_prepared_atom(node, &a.prepare()),
        DirectSel::PresentAttr { tag, attr } => {
            let tag_a = tag.map(direct::intern_local_name_fast);
            let attr_a = direct::intern_local_name_fast(attr);
            matches_direct_present_attr(node, &tag_a, &attr_a)
        }
        DirectSel::ExactAttr { tag, attr, val } => matches_direct_exact_attr(
            node,
            &tag.map(direct::intern_local_name_fast),
            &direct::intern_local_name_fast(attr),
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
        // Exact `limit = clen - wlen` boundaries and inline word-compare lengths 1..=36.
        assert!(has_class_token("a b", "b"));
        assert!(!has_class_token("ab ", "b"));
        assert!(has_class_token("ab c", "c"));
        assert!(!has_class_token("aa", "a"));
        assert!(has_class_token("x a", "a"));
        assert!(!has_class_token("foobar", "bar"));
        assert!(has_class_token("foo  bar", "bar"));
        for len in 1..=36usize {
            let tok: String = (0..len).map(|i| (b'a' + (i % 26) as u8) as char).collect();
            let mut near = tok.clone();
            near.pop();
            near.push('Z');
            assert!(has_class_token(&tok, &tok), "exact len={len}");
            assert!(!has_class_token(&near, &tok), "near len={len}");
            let multi = format!("prefix {near} {tok} suffix");
            assert!(has_class_token(&multi, &tok), "multi len={len}");
            let miss = format!("prefix {near} suffix");
            assert!(!has_class_token(&miss, &tok), "miss len={len}");
        }
    }

    #[test]
    fn base_fast_negative_tag_attr_custom_elements_dup_id_and_deep_spill() {
        // 1. `<base>` fast negative when `!may_have_base()`, then positive once added.
        let dom = diting_dom::parse_html(
            r#"<!DOCTYPE html><html><head><noscript data-n-css></noscript><style data-n-href="/a.css"></style></head>
            <body>
              <div id="dup"><span class="only-first"></span></div>
              <span id="dup"><em class="only-second"></em></span>
              <pane-selector class="ps-main"></pane-selector>
              <todo-item class="ti"></todo-item>
            </body></html>"#,
        );
        let doc = dom.document();
        assert!(!dom.may_have_base());
        for sel in ["base", "base.x", "base[href]", "head base", "head > base"] {
            assert_eq!(try_query_selector_fast(&dom, doc, sel), Some(None));
            assert_eq!(try_query_selector_all_fast(&dom, doc, sel), Some(vec![]));
        }
        // `tag[attr]` bypasses QUERY_LRU.
        QUERY_LRU.with(|c| c.borrow_mut().entries.clear());
        for sel in [
            "noscript[data-n-css]",
            "style[data-n-href]",
            "pane-selector",
            "todo-item.ti",
        ] {
            assert!(try_parse_direct(sel).is_some(), "expected direct for {sel}");
            assert_eq!(
                try_query_selector_fast(&dom, doc, sel).unwrap(),
                dom.query_selector_from(doc, sel).unwrap(),
                "qs mismatch for {sel}"
            );
            assert_eq!(
                try_query_selector_all_fast(&dom, doc, sel).unwrap(),
                dom.query_selector_all_from(doc, sel).unwrap(),
                "qsa mismatch for {sel}"
            );
        }
        assert_eq!(QUERY_LRU.with(|c| c.borrow().entries.len()), 0);

        // Duplicate `#id` with compound tag / descendant must still find 2nd `#dup`.
        for sel in [
            "span#dup",
            "#dup .only-second",
            "#dup .only-first",
            "#missing .x",
        ] {
            assert_eq!(
                try_query_selector_fast(&dom, doc, sel).unwrap(),
                dom.query_selector_from(doc, sel).unwrap(),
                "dup-id mismatch for {sel}"
            );
        }

        // Now insert a `<base href="/x">` element -> `may_have_base()` trips and finds it!
        let head = dom.query_selector_from(doc, "head").unwrap().unwrap();
        let base = dom.new_plain_html_element(local_name!("base"), true);
        dom.set_attribute_noted(base, "href", "/x");
        dom.append_child(head, base);
        assert!(dom.may_have_base());
        assert_eq!(try_query_selector_fast(&dom, doc, "base"), Some(Some(base)));
        assert_eq!(
            try_query_selector_all_fast(&dom, doc, "base"),
            Some(vec![base])
        );
        assert_eq!(try_matches_selector_fast(&dom, base, "base"), Some(true));

        // 2. Deep nesting (> 70 levels) + > 70 matching siblings exercises stack spill & 64-hit flush.
        let deep = DomTree::new();
        let ddoc = deep.document();
        let mut parent = deep.new_plain_html_element(local_name!("div"), false);
        deep.append_child(ddoc, parent);
        for d in 0..75usize {
            let child = deep.new_plain_html_element(local_name!("div"), false);
            if d == 74 {
                deep.set_attribute_noted(child, "class", "deep-leaf");
            }
            let sib = deep.new_plain_html_element(local_name!("span"), false);
            deep.set_attribute_noted(sib, "class", "hit-many");
            deep.append_child(parent, child);
            deep.append_child(parent, sib);
            parent = child;
        }
        for sel in [
            ".deep-leaf",
            ".hit-many",
            "span.hit-many",
            "div > span.hit-many",
            "div .deep-leaf",
        ] {
            assert_eq!(
                try_query_selector_fast(&deep, ddoc, sel).unwrap(),
                deep.query_selector_from(ddoc, sel).unwrap(),
                "deep qs mismatch for {sel}"
            );
            assert_eq!(
                try_query_selector_all_fast(&deep, ddoc, sel).unwrap(),
                deep.query_selector_all_from(ddoc, sel).unwrap(),
                "deep qsa mismatch for {sel}"
            );
        }
    }

    #[test]
    fn query_sel_epoch_cache_hits_and_invalidates_on_dom_and_attr_mutations() {
        let mut vm = diting_runtime::vm::Vm::new();
        let dom = sample_tree();
        let doc_nid = dom.document().raw() as i32;
        crate::realm_state::set_dom_tree(&mut vm, Some(dom.clone()));
        vm.with_scope(|scope| {
            crate::dom_wrapper::sync_isolate_fast_ptrs(scope);
            let h1 = direct::query_selector_hit_in_scope(scope, doc_nid, ".todo-list")
                .unwrap()
                .unwrap()
                .unwrap();
            let h2 = direct::query_selector_hit_in_scope(scope, doc_nid, ".todo-list")
                .unwrap()
                .unwrap()
                .unwrap();
            assert_eq!(h1.nid, h2.nid);

            // Mutate class attribute on the matched element -> cache MUST invalidate.
            let ul_id = NodeId::new(h1.nid as u32);
            dom.set_attribute_noted(ul_id, "class", "renamed-list");
            let h3 = direct::query_selector_hit_in_scope(scope, doc_nid, ".todo-list")
                .unwrap()
                .unwrap();
            assert!(h3.is_none(), "epoch cache must invalidate on attr mutation");

            // Restore class -> cache MUST see the new match again.
            dom.set_attribute_noted(ul_id, "class", "todo-list");
            let h4 = direct::query_selector_hit_in_scope(scope, doc_nid, ".todo-list")
                .unwrap()
                .unwrap()
                .unwrap();
            assert_eq!(h4.nid, h1.nid);

            // Pseudo-class selector must NEVER be cached (focus flips do NOT bump `mutate_gen`).
            let inp = dom
                .query_selector_from(dom.document(), r#"input[type="checkbox"]"#)
                .unwrap()
                .unwrap();
            dom.set_focused_node(None);
            let c1 = direct::query_selector_hit_in_scope(scope, doc_nid, "input:focus")
                .unwrap()
                .unwrap();
            assert!(c1.is_none());
            dom.set_focused_node(Some(inp));
            let c2 = direct::query_selector_hit_in_scope(scope, doc_nid, "input:focus")
                .unwrap()
                .unwrap();
            assert_eq!(c2.map(|h| h.nid), Some(inp.raw() as i32));
        });
    }

    #[test]
    #[ignore]
    fn bench_query_fast_1500_node_iframe() {
        let dom = DomTree::new();
        let iframe_html = dom.new_plain_html_element(local_name!("html"), false);
        let head = dom.new_plain_html_element(local_name!("head"), false);
        let body = dom.new_plain_html_element(local_name!("body"), false);
        dom.append_child(iframe_html, head);
        dom.append_child(iframe_html, body);
        let ns_css = dom.new_plain_html_element(LocalName::from("noscript"), false);
        dom.set_attribute_noted(ns_css, "data-n-css", "");
        dom.append_child(head, ns_css);

        // Header + navbar dropdown (NewsSite-Next shape).
        let header = dom.new_plain_html_element(local_name!("header"), false);
        dom.set_attribute_noted(header, "id", "navbar");
        let nav = dom.new_plain_html_element(local_name!("nav"), false);
        let dd = dom.new_plain_html_element(local_name!("div"), false);
        dom.set_attribute_noted(dd, "class", "dropdown navbar-dropdown");
        let toggle = dom.new_plain_html_element(local_name!("input"), false);
        dom.set_attribute_noted(toggle, "id", "navbar-dropdown-toggle");
        dom.set_attribute_noted(toggle, "type", "checkbox");
        dom.set_attribute_noted(toggle, "class", "dropdown-toggle");
        dom.append_child(dd, toggle);
        dom.append_child(nav, dd);
        dom.append_child(header, nav);
        dom.append_child(body, header);

        // ~1500 nodes: 100 TodoMVC-style items + 120 multi-class NewsSite/Angular cards + Perf pane.
        let ul = dom.new_plain_html_element(local_name!("ul"), false);
        dom.set_attribute_noted(ul, "class", "todo-list");
        dom.append_child(body, ul);
        for i in 0..100usize {
            let li = dom.new_plain_html_element(local_name!("li"), false);
            dom.set_attribute_noted(li, "data-id", &i.to_string());
            if i % 2 == 0 {
                dom.set_attribute_noted(li, "class", "todo-item completed active");
            } else {
                dom.set_attribute_noted(li, "class", "todo-item active");
            }
            let view = dom.new_plain_html_element(local_name!("div"), false);
            dom.set_attribute_noted(view, "class", "view item-row");
            let inp = dom.new_plain_html_element(local_name!("input"), false);
            dom.set_attribute_noted(inp, "class", "toggle");
            dom.set_attribute_noted(inp, "type", "checkbox");
            let lbl = dom.new_plain_html_element(local_name!("label"), false);
            let txt = dom.new_node(NodeData::Text {
                contents: format!("Item {i}"),
            });
            dom.append_child(lbl, txt);
            let btn = dom.new_plain_html_element(local_name!("button"), false);
            dom.set_attribute_noted(btn, "class", "destroy");
            dom.append_child(view, inp);
            dom.append_child(view, lbl);
            dom.append_child(view, btn);
            dom.append_child(li, view);
            dom.append_child(ul, li);
        }
        let main = dom.new_plain_html_element(local_name!("main"), false);
        dom.set_attribute_noted(main, "class", "news-grid layout-main");
        dom.append_child(body, main);
        for i in 0..140usize {
            let art = dom.new_plain_html_element(local_name!("article"), false);
            dom.set_attribute_noted(art, "class", "news-card article-item featured-story");
            let h3 = dom.new_plain_html_element(local_name!("h3"), false);
            let a = dom.new_plain_html_element(local_name!("a"), false);
            dom.set_attribute_noted(a, "class", "card-link headline-link");
            dom.set_attribute_noted(a, "href", &format!("#/story/{i}"));
            let t = dom.new_node(NodeData::Text {
                contents: format!("Headline {i}"),
            });
            dom.append_child(a, t);
            dom.append_child(h3, a);
            let p = dom.new_plain_html_element(local_name!("p"), false);
            dom.set_attribute_noted(p, "class", "card-summary muted-text");
            let pt = dom.new_node(NodeData::Text {
                contents: "Summary body text".into(),
            });
            dom.append_child(p, pt);
            dom.append_child(art, h3);
            dom.append_child(art, p);
            dom.append_child(main, art);
        }
        let pane = dom.new_plain_html_element(local_name!("div"), false);
        dom.set_attribute_noted(pane, "class", "chart-pane-body chart-pane-main");
        let ps = dom.new_plain_html_element(LocalName::from("pane-selector"), false);
        dom.append_child(pane, ps);
        dom.append_child(body, pane);
        dom.set_subdoc_root(iframe_html, true);

        let iters = 2_000usize;
        eprintln!("node_count={}", dom.len());
        for (label, sel, is_all) in [
            ("qs(base)", "base", false),
            (
                "qs(#navbar-dropdown-toggle)",
                "#navbar-dropdown-toggle",
                false,
            ),
            ("qs(.chart-pane-main)", ".chart-pane-main", false),
            ("qs(noscript[data-n-css])", "noscript[data-n-css]", false),
            ("qs(pane-selector)", "pane-selector", false),
            (
                "qs(#navbar .dropdown-toggle)",
                "#navbar .dropdown-toggle",
                false,
            ),
            ("qsa(.toggle)", ".toggle", true),
            ("qsa(.destroy)", ".destroy", true),
            ("qsa(li.completed)", "li.completed", true),
            ("qsa(.todo-list li)", ".todo-list li", true),
        ] {
            let t0 = std::time::Instant::now();
            let mut acc = 0usize;
            for _ in 0..iters {
                if is_all {
                    let v =
                        try_query_selector_all_fast(&dom, iframe_html, std::hint::black_box(sel))
                            .unwrap();
                    acc += std::hint::black_box(v.len());
                } else {
                    let h = try_query_selector_fast(&dom, iframe_html, std::hint::black_box(sel))
                        .unwrap();
                    acc += usize::from(std::hint::black_box(h).is_some());
                }
            }
            let ns = t0.elapsed().as_nanos() as f64 / iters as f64;
            eprintln!("  {label:32} {ns:8.1} ns/call  (acc={acc})");
        }
        // Also benchmark warm `QuerySelEpochCache` hit via `query_selector_hit_in_scope`.
        let mut vm = diting_runtime::vm::Vm::new();
        crate::realm_state::set_dom_tree(&mut vm, Some(dom.clone()));
        let root_i32 = iframe_html.raw() as i32;
        vm.with_scope(|scope| {
            crate::dom_wrapper::sync_isolate_fast_ptrs(scope);
            for sel in [".chart-pane-main", "base", "#navbar-dropdown-toggle"] {
                let _ = direct::query_selector_hit_in_scope(scope, root_i32, sel);
                let t0 = std::time::Instant::now();
                let mut acc = 0usize;
                for _ in 0..iters {
                    let h = direct::query_selector_hit_in_scope(
                        scope,
                        root_i32,
                        std::hint::black_box(sel),
                    )
                    .unwrap()
                    .unwrap();
                    acc += usize::from(std::hint::black_box(h).is_some());
                }
                let ns = t0.elapsed().as_nanos() as f64 / iters as f64;
                eprintln!("  cached_scope({sel:24}) {ns:8.1} ns/call  (acc={acc})");
            }
        });
    }
}
