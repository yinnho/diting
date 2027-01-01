//! 64-entry compiled selector LRU cache & direct `DomReadView` fast matcher
//! for `querySelector`, `querySelectorAll`, and `matches`.
//! Falls back cleanly (`None`) for quirks class/id, XML, pseudos, siblings,
//! non-exact attributes, escapes, or invalid syntax (preserving spec fidelity).

#[path = "domcore_query_cache.rs"]
mod cache;
#[path = "domcore_query_direct.rs"]
pub(super) mod direct;
pub(crate) use cache::build_static_nodelist_direct;
pub(crate) use direct::QuerySelEpochCache;

use std::cell::RefCell;

use cache::{
    QSA_CACHE_MAX_KEY, QsaHits, QueryAccelCaches, fnv1a_64, walk_elem_raw_all_i32,
    walk_elem_raw_first, walk_pair_all_i32, walk_pair_first, with_tls_accel,
};
use direct::{exec_direct_all_i32, exec_direct_first};
use diting_dom::diting_html5ever::{LocalName, QualName, local_name, ns};
use diting_dom::{DomReadView, DomTree, NodeData, NodeId};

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
pub(super) fn is_ascii_case_insensitive_html_attr(lower_name: &str) -> bool {
    !lower_name.starts_with("data-")
        && !lower_name.starts_with("aria-")
        && HTML_CI_ATTRS.binary_search(&lower_name).is_ok()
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

#[inline(always)]
fn quick_reject_unsupported(sel: &str) -> bool {
    let b = sel.as_bytes();
    b.is_empty()
        || b.len() > 256
        || !sel.is_ascii()
        || b.iter()
            .any(|&ch| matches!(ch, b':' | b'+' | b'~' | b'\\' | b'|' | b'(' | b')'))
}

#[inline]
#[rustfmt::skip]
pub(super) fn static_local_name(s: &str) -> Option<LocalName> {
    Some(match s {
        "a" => local_name!("a"), "article" => local_name!("article"), "aside" => local_name!("aside"), "audio" => local_name!("audio"), "b" => local_name!("b"), "base" => local_name!("base"), "blockquote" => local_name!("blockquote"), "body" => local_name!("body"), "br" => local_name!("br"), "button" => local_name!("button"),
        "canvas" => local_name!("canvas"), "caption" => local_name!("caption"), "circle" => local_name!("circle"), "code" => local_name!("code"), "col" => local_name!("col"), "colgroup" => local_name!("colgroup"), "datalist" => local_name!("datalist"), "dd" => local_name!("dd"), "defs" => local_name!("defs"), "del" => local_name!("del"),
        "details" => local_name!("details"), "dialog" => local_name!("dialog"), "div" => local_name!("div"), "dl" => local_name!("dl"), "dt" => local_name!("dt"), "em" => local_name!("em"), "embed" => local_name!("embed"), "fieldset" => local_name!("fieldset"), "figcaption" => local_name!("figcaption"), "figure" => local_name!("figure"),
        "footer" => local_name!("footer"), "form" => local_name!("form"), "g" => local_name!("g"), "h1" => local_name!("h1"), "h2" => local_name!("h2"), "h3" => local_name!("h3"), "h4" => local_name!("h4"), "h5" => local_name!("h5"), "h6" => local_name!("h6"), "head" => local_name!("head"),
        "header" => local_name!("header"), "hgroup" => local_name!("hgroup"), "hr" => local_name!("hr"), "html" => local_name!("html"), "i" => local_name!("i"), "iframe" => local_name!("iframe"), "img" => local_name!("img"), "input" => local_name!("input"), "ins" => local_name!("ins"), "kbd" => local_name!("kbd"),
        "label" => local_name!("label"), "legend" => local_name!("legend"), "li" => local_name!("li"), "line" => local_name!("line"), "link" => local_name!("link"), "main" => local_name!("main"), "map" => local_name!("map"), "mark" => local_name!("mark"), "menu" => local_name!("menu"), "meta" => local_name!("meta"),
        "meter" => local_name!("meter"), "nav" => local_name!("nav"), "noscript" => local_name!("noscript"), "object" => local_name!("object"), "ol" => local_name!("ol"), "optgroup" => local_name!("optgroup"), "option" => local_name!("option"), "output" => local_name!("output"), "p" => local_name!("p"), "path" => local_name!("path"),
        "picture" => local_name!("picture"), "polygon" => local_name!("polygon"), "polyline" => local_name!("polyline"), "pre" => local_name!("pre"), "progress" => local_name!("progress"), "q" => local_name!("q"), "rect" => local_name!("rect"), "s" => local_name!("s"), "samp" => local_name!("samp"), "script" => local_name!("script"),
        "search" => local_name!("search"), "section" => local_name!("section"), "select" => local_name!("select"), "slot" => local_name!("slot"), "small" => local_name!("small"), "source" => local_name!("source"), "span" => local_name!("span"), "strong" => local_name!("strong"), "style" => local_name!("style"), "sub" => local_name!("sub"),
        "summary" => local_name!("summary"), "sup" => local_name!("sup"), "svg" => local_name!("svg"), "table" => local_name!("table"), "tbody" => local_name!("tbody"), "td" => local_name!("td"), "template" => local_name!("template"), "text" => local_name!("text"), "textarea" => local_name!("textarea"), "tfoot" => local_name!("tfoot"),
        "th" => local_name!("th"), "thead" => local_name!("thead"), "time" => local_name!("time"), "title" => local_name!("title"), "tr" => local_name!("tr"), "track" => local_name!("track"), "u" => local_name!("u"), "ul" => local_name!("ul"), "use" => local_name!("use"), "var" => local_name!("var"),
        "video" => local_name!("video"), "wbr" => local_name!("wbr"), "action" => local_name!("action"), "alt" => local_name!("alt"), "checked" => local_name!("checked"), "class" => local_name!("class"), "data" => local_name!("data"), "disabled" => local_name!("disabled"), "for" => local_name!("for"), "height" => local_name!("height"),
        "hidden" => local_name!("hidden"), "href" => local_name!("href"), "id" => local_name!("id"), "method" => local_name!("method"), "name" => local_name!("name"), "placeholder" => local_name!("placeholder"), "rel" => local_name!("rel"), "role" => local_name!("role"), "selected" => local_name!("selected"), "src" => local_name!("src"),
        "tabindex" => local_name!("tabindex"), "target" => local_name!("target"), "type" => local_name!("type"), "value" => local_name!("value"), "width" => local_name!("width"),
        _ => return None,
    })
}

#[derive(Clone, Copy)]
pub(super) enum DirectAtom<'a> {
    Tag(&'a str),
    Class(&'a str),
    TagClass(&'a str, &'a str),
}

pub(super) struct PreparedAtom<'a> {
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
    pub(super) fn prepare(self) -> PreparedAtom<'a> {
        let (t, c) = match self {
            DirectAtom::Tag(t) => (Some(t), None),
            DirectAtom::Class(c) => (None, Some(c)),
            DirectAtom::TagClass(t, c) => (Some(t), Some(c)),
        };
        PreparedAtom {
            tag: t.map(direct::intern_local_name_fast),
            cls: c.map(direct::ClassMatcher::new),
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum DirectSel<'a> {
    AnyElem,
    BareId(&'a str),
    Atom(DirectAtom<'a>),
    TwoClass(Option<&'a str>, &'a str, &'a str),
    Attr(Option<&'a str>, Option<&'a str>, &'a str, Option<&'a str>),
    Pair(DirectAtom<'a>, DirectAtom<'a>, bool),
}

impl DirectSel<'_> {
    #[inline]
    fn uses_class_or_id(&self) -> bool {
        match *self {
            Self::AnyElem => false,
            Self::BareId(_) | Self::TwoClass(..) => true,
            Self::Atom(a) => a.uses_class(),
            Self::Attr(_, cls, _, _) => cls.is_some(),
            Self::Pair(anc, child, _) => anc.uses_class() || child.uses_class(),
        }
    }
    #[inline]
    fn requires_base(&self) -> bool {
        match *self {
            Self::AnyElem | Self::BareId(_) => false,
            Self::Atom(a) => a.is_base_tag(),
            Self::TwoClass(tag, ..) | Self::Attr(tag, ..) => tag == Some("base"),
            Self::Pair(anc, child, _) => anc.is_base_tag() || child.is_base_tag(),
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

#[inline(always)]
fn skip_css_ws(b: &[u8], pos: &mut usize) {
    while *pos < b.len() && is_css_ws(b[*pos]) {
        *pos += 1;
    }
}

#[inline]
fn parse_attr_bracket<'a>(b: &'a [u8], pos: &mut usize) -> Option<(&'a str, Option<&'a str>)> {
    *pos += 1; // skip '['
    skip_css_ws(b, pos);
    let attr = parse_ident(b, pos)?;
    if attr.bytes().any(|c| c.is_ascii_uppercase()) {
        return None;
    }
    skip_css_ws(b, pos);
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
    skip_css_ws(b, pos);
    if *pos >= b.len() {
        return None;
    }
    let val = if matches!(b[*pos], b'"' | b'\'') {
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
    skip_css_ws(b, pos);
    if *pos >= b.len() || b[*pos] != b']' {
        return None;
    }
    *pos += 1;
    Some((attr, Some(val)))
}

/// Zero-allocation, zero-TLS fast selector parser covering `*`, `#id`,
/// `.class`, `tag`, `tag.class`, `.c1.c2`, `tag.c1.c2`, `[attr]`, `[attr="val"]`,
/// `tag.cls[attr="val"]`, and 2-part descendant/child pairs (`.a b`, `.a > b`,
/// `tag.a > tag.b`).
#[inline]
fn try_parse_direct(sel: &str) -> Option<DirectSel<'_>> {
    let b = sel.as_bytes();
    let (mut i, mut end) = (0usize, b.len());
    skip_css_ws(b, &mut i);
    while end > i && is_css_ws(b[end - 1]) {
        end -= 1;
    }
    if i >= end || end - i > 256 {
        return None;
    }
    let (slice, mut pos) = (&b[i..end], 0usize);
    match slice[0] {
        b'*' => (slice.len() == 1).then_some(DirectSel::AnyElem),
        b'#' => {
            pos = 1;
            let id = parse_ident(slice, &mut pos)?;
            (pos == slice.len()).then_some(DirectSel::BareId(id))
        }
        b'[' => {
            let (attr, val) = parse_attr_bracket(slice, &mut pos)?;
            (pos == slice.len()).then_some(DirectSel::Attr(None, None, attr, val))
        }
        b'.' | b'a'..=b'z' => {
            let first = parse_direct_atom(slice, &mut pos)?;
            if pos == slice.len() {
                return Some(DirectSel::Atom(first));
            }
            if slice[pos] == b'.' {
                let (tag, c1) = match first {
                    DirectAtom::Class(c) => (None, c),
                    DirectAtom::TagClass(t, c) => (Some(t), c),
                    DirectAtom::Tag(_) => return None,
                };
                pos += 1;
                let c2 = parse_ident(slice, &mut pos)?;
                return (pos == slice.len()).then_some(DirectSel::TwoClass(tag, c1, c2));
            }
            if slice[pos] == b'[' {
                let (tag, cls) = match first {
                    DirectAtom::Tag(t) => (Some(t), None),
                    DirectAtom::Class(c) => (None, Some(c)),
                    DirectAtom::TagClass(t, c) => (Some(t), Some(c)),
                };
                let (attr, val) = parse_attr_bracket(slice, &mut pos)?;
                return (pos == slice.len()).then_some(DirectSel::Attr(tag, cls, attr, val));
            }
            let ws_start = pos;
            skip_css_ws(slice, &mut pos);
            let is_child = if pos < slice.len() && slice[pos] == b'>' {
                pos += 1;
                skip_css_ws(slice, &mut pos);
                true
            } else if pos > ws_start {
                false
            } else {
                return None;
            };
            let second = parse_direct_atom(slice, &mut pos)?;
            (pos == slice.len()).then_some(DirectSel::Pair(first, second, is_child))
        }
        _ => None,
    }
}

const CSS_WS_MASK: u64 =
    (1u64 << b' ') | (1u64 << b'\t') | (1u64 << b'\n') | (1u64 << b'\r') | (1u64 << 0x0C);

#[inline(always)]
fn is_css_ws(b: u8) -> bool {
    b <= b' ' && ((CSS_WS_MASK >> b) & 1) != 0
}

/// Parse a clean CSS identifier (rejecting bare `-` or `-{digit}` for strict
/// CSS validity so invalid selectors fall back to `diting_selectors` for SyntaxError).
fn parse_ident<'a>(b: &'a [u8], pos: &mut usize) -> Option<&'a str> {
    let s = *pos;
    let first = *b.get(s)?;
    if !(first.is_ascii_alphabetic() || matches!(first, b'_' | b'-')) {
        return None;
    }
    if first == b'-'
        && !b
            .get(s + 1)
            .is_some_and(|&c| c.is_ascii_alphabetic() || matches!(c, b'_' | b'-'))
    {
        return None;
    }
    let mut i = s + 1;
    while i < b.len() && (b[i].is_ascii_alphanumeric() || matches!(b[i], b'_' | b'-')) {
        i += 1;
    }
    *pos = i;
    std::str::from_utf8(&b[s..i]).ok()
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
    compile_selector_opt(sel).unwrap_or(QueryPlan::Unsupported)
}

fn compile_selector_opt(sel: &str) -> Option<QueryPlan> {
    let trimmed = sel.trim_matches(|c: char| is_css_ws(c as u8));
    if quick_reject_unsupported(trimmed) {
        return None;
    }
    let b = trimmed.as_bytes();
    let mut pos = 0usize;
    let mut chains = Vec::with_capacity(2);
    let mut uses_class_or_id = false;

    loop {
        skip_css_ws(b, &mut pos);
        let (mut parts, mut combinators) = (Vec::with_capacity(2), Vec::with_capacity(2));
        let first = parse_compound(b, &mut pos)?;
        uses_class_or_id |= first.id.is_some() || !first.classes.is_empty();
        parts.push(first);
        loop {
            let ws_start = pos;
            skip_css_ws(b, &mut pos);
            if pos >= b.len() || b[pos] == b',' {
                break;
            }
            let comb = if b[pos] == b'>' {
                pos += 1;
                skip_css_ws(b, &mut pos);
                Combinator::Child
            } else if pos > ws_start {
                Combinator::Descendant
            } else {
                return None;
            };
            if parts.len() >= 4 {
                return None;
            }
            let next = parse_compound(b, &mut pos)?;
            uses_class_or_id |= next.id.is_some() || !next.classes.is_empty();
            combinators.push(comb);
            parts.push(next);
        }
        if chains.len() >= 4 {
            return None;
        }
        chains.push(ChainSel { parts, combinators });
        if pos >= b.len() {
            break;
        }
        if b[pos] != b',' {
            return None;
        }
        pos += 1;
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

    Some(QueryPlan::Chains {
        chains,
        uses_class_or_id,
        kind,
    })
}

pub(super) use direct::has_class_token;

#[inline(always)]
fn attrs_has_exact(
    ns_val: &diting_dom::diting_html5ever::Namespace,
    attrs: &[diting_dom::tree::Attribute],
    k: &LocalName,
    val: &str,
    html_ci: bool,
) -> bool {
    if html_ci && *ns_val == ns!(html) {
        attrs
            .iter()
            .any(|a| a.name.local == *k && a.name.ns == ns!() && a.value.eq_ignore_ascii_case(val))
    } else {
        let vb = val.as_bytes();
        attrs
            .iter()
            .any(|a| a.name.local == *k && a.name.ns == ns!() && a.value.as_bytes() == vb)
    }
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
    if let Some(ref want_id) = c.id
        && !attrs
            .iter()
            .any(|a| a.name.local == local_name!("id") && a.name.ns == ns!() && a.value == *want_id)
    {
        return false;
    }
    if !c.classes.is_empty() {
        let Some(cls_attr) = attrs
            .iter()
            .find(|a| a.name.local == local_name!("class") && a.name.ns == ns!())
        else {
            return false;
        };
        if c.classes
            .iter()
            .any(|w| !has_class_token(&cls_attr.value, w))
        {
            return false;
        }
    }
    c.attrs.iter().all(|pred| match pred {
        AttrPred::Present(k) => attrs
            .iter()
            .any(|a| a.name.local == *k && a.name.ns == ns!()),
        AttrPred::Exact {
            name: k,
            val,
            html_ci,
        } => attrs_has_exact(&name.ns, attrs, k, val, *html_ci),
    })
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
    chains
        .iter()
        .any(|ch| matches_chain_from_node(rv, node, ch, ch.parts.len() - 1))
}

#[inline(always)]
pub(super) fn matches_prepared_atom(
    node: &diting_dom::tree::Node,
    atom: &PreparedAtom<'_>,
) -> bool {
    let NodeData::Element { name, attrs, .. } = &node.data else {
        return false;
    };
    if let Some(ref t) = atom.tag
        && name.local != *t
    {
        return false;
    }
    atom.cls
        .as_ref()
        .is_none_or(|c| elem_has_class_fast(attrs, c))
}

#[inline(always)]
fn find_class_attr(attrs: &[diting_dom::tree::Attribute]) -> Option<&diting_dom::tree::Attribute> {
    let first = attrs.first()?;
    if first.name.local == local_name!("class") && first.name.ns == ns!() {
        return Some(first);
    }
    attrs[1..]
        .iter()
        .find(|a| a.name.local == local_name!("class") && a.name.ns == ns!())
}

#[inline(always)]
fn elem_has_class_fast(
    attrs: &[diting_dom::tree::Attribute],
    m: &direct::ClassMatcher<'_>,
) -> bool {
    find_class_attr(attrs).is_some_and(|a| m.matches(&a.value))
}

#[inline(always)]
fn matches_two_class_parts(
    name: &QualName,
    attrs: &[diting_dom::tree::Attribute],
    tag: &Option<LocalName>,
    m1: &direct::ClassMatcher<'_>,
    m2: &direct::ClassMatcher<'_>,
) -> bool {
    !attrs.is_empty()
        && !tag.as_ref().is_some_and(|t| name.local != *t)
        && find_class_attr(attrs).is_some_and(|a| m1.matches(&a.value) && m2.matches(&a.value))
}

#[inline(always)]
fn matches_direct_attr_parts(
    name: &QualName,
    attrs: &[diting_dom::tree::Attribute],
    tag: &Option<LocalName>,
    cls: Option<&direct::ClassMatcher<'_>>,
    attr_atom: &LocalName,
    exact: Option<(&str, bool)>,
) -> bool {
    if attrs.is_empty() || tag.as_ref().is_some_and(|t| name.local != *t) {
        return false;
    }
    if cls.is_some_and(|cm| !elem_has_class_fast(attrs, cm)) {
        return false;
    }
    match exact {
        None => attrs
            .iter()
            .any(|a| a.name.local == *attr_atom && a.name.ns == ns!()),
        Some((val, html_ci)) => attrs_has_exact(&name.ns, attrs, attr_atom, val, html_ci),
    }
}

#[inline]
fn exec_kind_first(
    rv: &DomReadView<'_>,
    root: NodeId,
    chains: &[ChainSel],
    kind: &FastKind,
) -> Option<NodeId> {
    let is_pair = match kind {
        FastKind::ChildPair => Some(true),
        FastKind::General
            if chains.len() == 1
                && chains[0].parts.len() == 2
                && chains[0].combinators[0] == Combinator::Descendant =>
        {
            Some(false)
        }
        _ => None,
    };
    if let Some(is_child) = is_pair {
        walk_pair_first(
            rv,
            root,
            is_child,
            |n| matches_compound_node(n, &chains[0].parts[0]),
            |n| matches_compound_node(n, &chains[0].parts[1]),
        )
    } else {
        walk_elem_raw_first(rv, root, |_, n, _, _| matches_any_chain_node(rv, n, chains))
    }
}

#[inline]
fn exec_kind_all_i32(
    rv: &DomReadView<'_>,
    root: NodeId,
    chains: &[ChainSel],
    kind: &FastKind,
    out: &mut QsaHits,
) -> bool {
    let is_pair = match kind {
        FastKind::ChildPair => Some(true),
        FastKind::General
            if chains.len() == 1
                && chains[0].parts.len() == 2
                && chains[0].combinators[0] == Combinator::Descendant =>
        {
            Some(false)
        }
        _ => None,
    };
    if let Some(is_child) = is_pair {
        walk_pair_all_i32(
            rv,
            root,
            is_child,
            |n| matches_compound_node(n, &chains[0].parts[0]),
            |n| matches_compound_node(n, &chains[0].parts[1]),
            true,
            out,
        )
    } else {
        walk_elem_raw_all_i32::<true>(
            rv,
            root,
            |_, n, _, _| matches_any_chain_node(rv, n, chains),
            out,
        )
        .0
    }
}

/// Bounded 48-node stack DFS for `#id` in small ShadowRoots (avoids thrashing
/// `DomTree`'s 1-slot `within_id_cache` across ShadowRoots).
#[inline]
fn find_id_within_fast(dom: &DomTree, root: NodeId, id: &str) -> Option<NodeId> {
    if root != dom.document() {
        let rv = dom.read_view();
        if rv.shadow_host(root).is_some() {
            let (id_b, mut visited, mut overflow) = (id.as_bytes(), 0u32, false);
            let hit = direct::walk_elements_stack_first(&rv, root, |n| {
                visited += 1;
                if visited > 48 {
                    overflow = true;
                    return true;
                }
                matches!(&n.data, NodeData::Element { attrs, .. } if attrs.iter().any(|a| a.name.local == local_name!("id") && a.name.ns == ns!() && a.value.as_bytes() == id_b))
            });
            if !overflow {
                return hit;
            }
        }
    }
    dom.get_descendant_by_id_within(root, id)
}

#[inline]
fn match_id_tail(rv: &DomReadView<'_>, ch: &ChainSel, last: usize, anc: NodeId) -> Option<NodeId> {
    direct::walk_elements_stack_first(rv, anc, |n| {
        if last == 1 {
            matches_compound_node(n, &ch.parts[1])
        } else {
            matches_chain_from_node(rv, n, ch, last)
        }
    })
}

/// Try O(1) `#id`-anchored first-match resolution for single chains (`tag#id`,
/// `.a #id`, `#id .desc`, `#id > .child`, `#id .a .b`).
#[inline]
fn try_has_id_first(dom: &DomTree, root: NodeId, chains: &[ChainSel]) -> Option<Option<NodeId>> {
    if chains.len() != 1 {
        return None;
    }
    let ch = &chains[0];
    let last = ch.parts.len() - 1;
    if let Some(last_id) = ch.parts[last].id.as_deref() {
        let Some(cand) = find_id_within_fast(dom, root, last_id) else {
            return Some(None);
        };
        let rv = dom.read_view();
        return rv
            .get(cand)
            .is_some_and(|n| matches_chain_from_node(&rv, n, ch, last))
            .then_some(Some(cand));
    }
    let (want_id, is_child0, rv) = (
        ch.parts[0].id.as_deref()?,
        ch.combinators[0] == Combinator::Child,
        dom.read_view(),
    );
    let above = if is_child0 {
        rv.get(root)
            .is_some_and(|n| matches_compound_node(n, &ch.parts[0]))
    } else {
        let (mut cur, mut found) = (Some(root), false);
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
        if last == 1 && is_child0 {
            let mut c = rv.get(root).and_then(|n| n.first_child);
            while let Some(cn) = c.and_then(|cid| rv.get(cid).map(|n| (cid, n))) {
                if matches_compound_node(cn.1, &ch.parts[1]) {
                    return Some(Some(cn.0));
                }
                c = cn.1.next_sibling;
            }
            return Some(None);
        }
        return Some(match_id_tail(&rv, ch, last, root));
    }
    drop(rv);
    let Some(anc) = find_id_within_fast(dom, root, want_id) else {
        return Some(None);
    };
    let rv = dom.read_view();
    if !rv
        .get(anc)
        .is_some_and(|n| matches_compound_node(n, &ch.parts[0]))
    {
        return None;
    }
    if is_child0 {
        if last == 1 {
            let (mut c, mut saw_sub) = (rv.get(anc).and_then(|n| n.first_child), false);
            while let Some((cid, cn)) = c.and_then(|cid| rv.get(cid).map(|n| (cid, n))) {
                if matches_compound_node(cn, &ch.parts[1]) {
                    return (!saw_sub).then_some(Some(cid));
                }
                saw_sub |= cn.first_child.is_some();
                c = cn.next_sibling;
            }
        }
        return None;
    }
    match_id_tail(&rv, ch, last, anc).map(Some)
}

#[inline]
fn with_chains<R>(
    sel: &str,
    is_quirks: bool,
    f: impl FnOnce(&[ChainSel], &FastKind) -> R,
) -> Option<R> {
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
        Some(f(chains, kind))
    })
}

/// Zero-TLS-capable fast preorder `querySelector` using direct matcher,
/// lazy per-epoch `ClassEpochIndex`, 64-entry compiled selector LRU, O(1)
/// `#id` / `<base>` / `[attr="val"]` lookups, and stack-DFS traversal.
fn try_query_selector_with_accel(
    dom: &DomTree,
    root: NodeId,
    sel: &str,
    accel: Option<&mut QueryAccelCaches>,
) -> Option<Option<NodeId>> {
    if dom.is_xml_document() {
        return None;
    }
    let is_quirks = dom.is_quirks();
    if let Some(direct) = try_parse_direct(sel) {
        if direct.uses_class_or_id() && is_quirks {
            return None;
        }
        if direct.requires_base() && !dom.may_have_base() {
            return Some(None);
        }
        if let DirectSel::BareId(id) = direct {
            return Some(find_id_within_fast(dom, root, id));
        }
        let dom_len = dom.len();
        if let DirectSel::Attr(tag, None, attr, Some(val)) = direct
            && !is_ascii_case_insensitive_html_attr(attr)
            && dom_len >= 128
        {
            return Some(dom.query_exact_attr_first(
                root,
                &direct::intern_local_name_fast(attr),
                val,
                tag,
            ));
        }
        let mut_epoch = if dom_len >= 1024 && accel.is_some() {
            dom.mutation_epoch()
        } else {
            0
        };
        let is_doc_root = dom_len >= 1024 && (root == dom.document() || dom.is_subdoc_root(root));
        let rv = dom.read_view();
        if rv.get(root)?.first_child.is_none() {
            return Some(None);
        }
        if let Some(a) = accel
            && dom_len >= 1024
            && let Some(hit) = a.try_direct_first_via_class_idx(
                dom_len,
                is_doc_root,
                (dom.tree_id(), mut_epoch, root.raw(), is_quirks),
                &rv,
                root,
                direct,
            )
        {
            return Some(hit);
        }
        return Some(exec_direct_first(&rv, root, direct));
    }
    if quick_reject_unsupported(sel) {
        return None;
    }
    match with_chains(sel, is_quirks, |chains, kind| {
        if matches!(kind, FastKind::HasId) {
            return try_has_id_first(dom, root, chains).ok_or(());
        }
        let rv = dom.read_view();
        Ok(rv
            .get(root)
            .filter(|n| n.first_child.is_some())
            .and_then(|_| exec_kind_first(&rv, root, chains, kind)))
    })? {
        Ok(res) => Some(res),
        Err(()) => dom.query_selector_from(root, sel).ok(),
    }
}

/// Fast preorder `querySelector` using direct matcher, lazy `ClassEpochIndex`,
/// 64-entry compiled selector LRU, O(1) `#id` / `<base>` lookups, and stack-DFS.
pub(crate) fn try_query_selector_fast(
    dom: &DomTree,
    root: NodeId,
    sel: &str,
) -> Option<Option<NodeId>> {
    with_tls_accel(|a| try_query_selector_with_accel(dom, root, sel, Some(a)))
        .unwrap_or_else(|| try_query_selector_with_accel(dom, root, sel, None))
}

#[inline]
fn node_ids_to_qsa_hits(dom: &DomTree, ids: Vec<NodeId>, check_script: bool) -> (QsaHits, bool) {
    if ids.is_empty() {
        return (QsaHits::new(), false);
    }
    let mut out = QsaHits::new();
    let mut any_script = false;
    if check_script {
        let rv = dom.read_view();
        let script_atom = local_name!("script");
        let nodes = rv.raw_nodes_slice();
        for id in ids {
            if !any_script
                && let Some(Some(n)) = nodes.get(id.index())
                && let NodeData::Element { name, .. } = &n.data
                && name.local == script_atom
            {
                any_script = true;
            }
            out.push(id.raw() as i32);
        }
    } else {
        for id in ids {
            out.push(id.raw() as i32);
        }
    }
    (out, any_script)
}

/// Zero-TLS-capable fast preorder `querySelectorAll` returning `(QsaHits, any_script)`
/// directly (eliminating post-walk `rv.get` script scans, intermediate `Vec<NodeId>`
/// allocations, and TLS lookups inside V8 realms).
fn try_query_selector_all_i32_with_accel(
    dom: &DomTree,
    root: NodeId,
    sel: &str,
    mut accel: Option<&mut QueryAccelCaches>,
) -> Option<(QsaHits, bool)> {
    if dom.is_xml_document() {
        return None;
    }
    let (is_quirks, sel_bytes, direct_opt) =
        (dom.is_quirks(), sel.as_bytes(), try_parse_direct(sel));
    if let Some(direct) = direct_opt {
        if is_quirks && direct.uses_class_or_id() {
            return None;
        }
        if direct.requires_base() && !dom.may_have_base() {
            return Some((QsaHits::new(), false));
        }
        if let DirectSel::BareId(id) = direct {
            if find_id_within_fast(dom, root, id).is_none() {
                return Some((QsaHits::new(), false));
            }
            let ids = dom.query_selector_all_from(root, sel).ok()?;
            return Some(node_ids_to_qsa_hits(dom, ids, true));
        }
    } else if quick_reject_unsupported(sel) {
        return None;
    }
    let struct_only = matches!(
        direct_opt,
        Some(DirectSel::AnyElem | DirectSel::Atom(DirectAtom::Tag(_)))
    );
    let is_bare_class = matches!(direct_opt, Some(DirectSel::Atom(DirectAtom::Class(_))));
    let dom_len = dom.len();
    let cache_key = if sel_bytes.len() <= QSA_CACHE_MAX_KEY && dom_len >= 16 {
        let (tid, mep, sep, h) = (
            dom.tree_id(),
            dom.mutation_epoch(),
            (dom.structure_epoch(), dom.within_structure_epoch()),
            fnv1a_64(sel_bytes),
        );
        if let Some(ref mut a) = accel
            && let Some(hit) = a.qsa.lookup(
                tid,
                mep,
                sep,
                is_quirks,
                root.raw(),
                h,
                sel_bytes,
                struct_only,
                is_bare_class,
            )
        {
            return Some(hit);
        }
        Some((tid, mep, sep, h))
    } else {
        None
    };
    let (out, any_script) = if let Some(direct) = direct_opt {
        if let DirectSel::Attr(tag, None, attr, Some(val)) = direct
            && !is_ascii_case_insensitive_html_attr(attr)
            && dom_len >= 128
        {
            let ids =
                dom.query_exact_attr_all(root, &direct::intern_local_name_fast(attr), val, tag);
            let check_scr = tag.is_none_or(|t| t == "script");
            node_ids_to_qsa_hits(dom, ids, check_scr)
        } else {
            let is_doc_root =
                dom_len >= 1024 && (root == dom.document() || dom.is_subdoc_root(root));
            let rv = dom.read_view();
            if rv.get(root)?.first_child.is_none() {
                return Some((QsaHits::new(), false));
            }
            let cidx_hit = if let Some(ref mut a) = accel
                && dom_len >= 1024
            {
                let (tid, mep) = cache_key
                    .map(|(t, m, _, _)| (t, m))
                    .unwrap_or_else(|| (dom.tree_id(), dom.mutation_epoch()));
                a.try_direct_all_via_class_idx(
                    dom_len,
                    is_doc_root,
                    (tid, mep, root.raw(), is_quirks),
                    &rv,
                    root,
                    direct,
                )
            } else {
                None
            };
            if let Some(hit) = cidx_hit {
                if is_bare_class
                    && let (Some(a), Some((tid, mep, _, h))) = (accel.as_deref_mut(), cache_key)
                {
                    a.qsa
                        .record_sticky_class(tid, mep, root.raw(), h, sel_bytes);
                }
                hit
            } else if let DirectSel::Atom(DirectAtom::Class(cls)) = direct
                && let (Some(a), Some((tid, mep, sep, h))) = (accel.as_deref_mut(), cache_key)
                && let Some(hit) = a
                    .try_coalesced_class_qsa(&rv, root, tid, mep, sep, is_quirks, sel_bytes, h, cls)
            {
                hit
            } else {
                let mut v = QsaHits::new();
                let (scr, visited) = exec_direct_all_i32(&rv, root, direct, &mut v);
                if is_bare_class
                    && let (Some(a), Some((tid, _, _, _))) = (accel.as_deref_mut(), cache_key)
                {
                    a.qsa.note_walk_size(tid, root.raw(), visited);
                }
                (v, scr)
            }
        }
    } else {
        let mut v = QsaHits::new();
        let mut any_scr = false;
        let needs_id = with_chains(sel, is_quirks, |chains, kind| {
            if matches!(kind, FastKind::HasId) {
                return true;
            }
            let rv = dom.read_view();
            if rv.get(root).is_some_and(|n| n.first_child.is_some()) {
                any_scr = exec_kind_all_i32(&rv, root, chains, kind, &mut v);
            }
            false
        })?;
        if needs_id {
            let ids = dom.query_selector_all_from(root, sel).ok()?;
            return Some(node_ids_to_qsa_hits(dom, ids, true));
        }
        (v, any_scr)
    };
    if let (Some(a), Some((tid, mep, sep, h))) = (accel, cache_key) {
        a.qsa.store(
            tid,
            mep,
            sep,
            is_quirks,
            root.raw(),
            h,
            sel_bytes,
            struct_only,
            any_script,
            out.as_slice(),
        );
    }
    Some((out, any_script))
}

/// Fast preorder `querySelectorAll` using zero-TLS direct matcher, single-epoch
/// 8-slot result cache (with structure-epoch survival for pure tag / `*` and
/// sticky multi-class coalesced scans), lazy per-epoch `.class` index, 64-entry
/// compiled selector LRU, O(1) `#id`/`<base>`/`[attr="val"]` lookups, and
/// stack-buffered stack-DFS traversal.
#[cfg(test)]
pub(crate) fn try_query_selector_all_fast(
    dom: &DomTree,
    root: NodeId,
    sel: &str,
) -> Option<Vec<NodeId>> {
    with_tls_accel(|a| try_query_selector_all_i32_with_accel(dom, root, sel, Some(a)))
        .unwrap_or_else(|| try_query_selector_all_i32_with_accel(dom, root, sel, None))
        .map(|(hits, _)| hits.into_node_ids())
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
        return Some(
            rv.get(target)
                .is_some_and(|node| matches_direct_node(&rv, node, direct)),
        );
    }
    if quick_reject_unsupported(sel) {
        return None;
    }
    with_chains(sel, is_quirks, |chains, _| {
        let rv = dom.read_view();
        rv.get(target)
            .is_some_and(|node| matches_any_chain_node(&rv, node, chains))
    })
}

#[inline]
fn matches_direct_node(
    rv: &DomReadView<'_>,
    node: &diting_dom::tree::Node,
    direct: DirectSel<'_>,
) -> bool {
    let NodeData::Element { name, attrs, .. } = &node.data else {
        return false;
    };
    match direct {
        DirectSel::AnyElem => true,
        DirectSel::BareId(id) => attrs
            .iter()
            .any(|a| a.name.local == local_name!("id") && a.name.ns == ns!() && a.value == id),
        DirectSel::Atom(a) => matches_prepared_atom(node, &a.prepare()),
        DirectSel::TwoClass(tag, c1, c2) => matches_two_class_parts(
            name,
            attrs,
            &tag.map(direct::intern_local_name_fast),
            &direct::ClassMatcher::new(c1),
            &direct::ClassMatcher::new(c2),
        ),
        DirectSel::Attr(tag, cls, attr, val_opt) => matches_direct_attr_parts(
            name,
            attrs,
            &tag.map(direct::intern_local_name_fast),
            cls.map(direct::ClassMatcher::new).as_ref(),
            &direct::intern_local_name_fast(attr),
            val_opt.map(|v| (v, is_ascii_case_insensitive_html_attr(attr))),
        ),
        DirectSel::Pair(anc, child, is_child) => {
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
    fn qsa_direct_extensions_and_epoch_cache_invalidation() {
        let dom = sample_tree();
        let doc = dom.document();
        QUERY_LRU.with(|c| c.borrow_mut().entries.clear());
        for sel in [
            "*",
            "li.active.item",
            ".active.item",
            r#"input.toggle[type="checkbox"]"#,
            "input.toggle[checked]",
            ".toggle[checked]",
            "#nonexistent-id",
        ] {
            assert!(
                try_parse_direct(sel).is_some(),
                "expected DirectSel for {sel}"
            );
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
        // Unsupported pseudo/sibling selectors must reject without polluting QUERY_LRU.
        for bad in ["input:checked", "li + li", "li ~ li", "li:not(.completed)"] {
            assert!(try_query_selector_all_fast(&dom, doc, bad).is_none());
        }
        assert_eq!(QUERY_LRU.with(|c| c.borrow().entries.len()), 0);

        // Repeat QSA hits epoch cache and invalidates on attribute mutation.
        let r1 = try_query_selector_all_fast(&dom, doc, ".toggle").unwrap();
        let r2 = try_query_selector_all_fast(&dom, doc, ".toggle").unwrap();
        assert_eq!(r1, r2);
        assert_eq!(r1.len(), 2);
        dom.set_attribute_noted(r1[0], "class", "renamed");
        let r3 = try_query_selector_all_fast(&dom, doc, ".toggle").unwrap();
        assert_eq!(r3.len(), 1);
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

    #[test]
    fn wave20d_shadow_root_id_and_extended_id_chains_match_reference() {
        let dom = diting_dom::parse_html(
            r##"<!DOCTYPE html><html><body>
              <div id="host1"></div>
              <div id="host2"></div>
              <div id="dup"><div id="dup"><span class="c" data-k="inner"></span></div><span class="c" data-k="outer"></span></div>
              <section class="panel"><div class="inner"><canvas id="chart" class="v"></canvas></div></section>
              <div id="wrap"><div class="a"><span class="b">ok</span></div></div>
            </body></html>"##,
        );
        let host1 = dom.get_element_by_id("host1").unwrap();
        let sr1 = dom
            .attach_shadow_root(host1, diting_dom::ShadowRootMode::Open)
            .unwrap();
        let p1 = dom.new_plain_html_element(local_name!("div"), false);
        dom.set_attribute_noted(p1, "id", "sr-box");
        let c1 = dom.new_plain_html_element(local_name!("span"), false);
        dom.set_attribute_noted(c1, "class", "hit");
        dom.append_child(p1, c1);
        dom.append_child(sr1, p1);

        let host2 = dom.get_element_by_id("host2").unwrap();
        let sr2 = dom
            .attach_shadow_root(host2, diting_dom::ShadowRootMode::Open)
            .unwrap();
        for i in 0..60 {
            let d = dom.new_plain_html_element(local_name!("div"), false);
            if i == 55 {
                dom.set_attribute_noted(d, "id", "deep-sr-id");
            }
            dom.append_child(sr2, d);
        }

        for (root, sel) in [
            (sr1, "#sr-box"),
            (sr1, "#missing"),
            (sr1, "#sr-box > .hit"),
            (sr1, "div#sr-box"),
            (sr2, "#deep-sr-id"),
            (sr2, "#missing"),
            (dom.document(), "#dup > .c"),
            (dom.document(), ".panel #chart"),
            (dom.document(), ".panel > .inner > #chart"),
            (dom.document(), ".missing #chart"),
            (dom.document(), "#wrap .a .b"),
            (dom.document(), "#wrap > .a"),
            (dom.document(), "#wrap .a > .b"),
            (dom.document(), "#missing .a .b"),
        ] {
            let fast = try_query_selector_fast(&dom, root, sel).expect("fast handled");
            let ref_hit = dom.query_selector_from(root, sel).unwrap();
            assert_eq!(fast, ref_hit, "mismatch for sel={sel:?} root={root:?}");
        }
    }

    #[test]
    fn wave22d_struct_epoch_tag_qsa_and_lazy_class_index_parity() {
        let dom = DomTree::new();
        let html = dom.new_plain_html_element(local_name!("html"), false);
        let body = dom.new_plain_html_element(local_name!("body"), false);
        dom.append_child(dom.document(), html);
        dom.append_child(html, body);
        let ul = dom.new_plain_html_element(local_name!("ul"), false);
        dom.set_attribute_noted(ul, "class", "todo-list");
        dom.append_child(body, ul);

        // Build >1,024 nodes to trigger `ClassEpochIndex` (threshold = 1024) with
        // duplicate class tokens (`foo foo`), whitespace tabs/newlines, and text leaves.
        let mut lis = Vec::new();
        for i in 0..360usize {
            let li = dom.new_plain_html_element(local_name!("li"), false);
            let cls = if i % 3 == 0 {
                "dup dup\titem-a"
            } else if i % 3 == 1 {
                "item-b"
            } else {
                "item-c"
            };
            dom.set_attribute_noted(li, "class", cls);
            let btn = dom.new_plain_html_element(local_name!("button"), false);
            dom.set_attribute_noted(btn, "class", "destroy");
            let txt = dom.new_node(NodeData::Text {
                contents: format!("Item {i}"),
            });
            dom.append_child(li, btn);
            dom.append_child(li, txt);
            dom.append_child(ul, li);
            lis.push(li);
        }
        let tail = dom.new_plain_html_element(local_name!("footer"), false);
        dom.set_attribute_noted(tail, "class", "footer");
        dom.append_child(body, tail);
        assert!(dom.len() >= 1024);

        let doc = dom.document();
        // Pure tag QSA survives attribute/class mutations via structure-epoch retention.
        let li_before = try_query_selector_all_fast(&dom, doc, "li").unwrap();
        assert_eq!(li_before.len(), 360);
        dom.set_attribute_noted(lis[0], "data-flag", "1");
        let li_after_attr = try_query_selector_all_fast(&dom, doc, "li").unwrap();
        assert_eq!(li_after_attr, li_before);

        // Trigger lazy `ClassEpochIndex` on the 4th+ `.class` QSA query at the same epoch.
        for sel in [
            ".item-a", ".item-b", ".item-c", ".dup", ".destroy", ".footer", ".missing",
        ] {
            let fast_first = try_query_selector_fast(&dom, doc, sel).unwrap();
            let ref_first = dom.query_selector_from(doc, sel).unwrap();
            assert_eq!(fast_first, ref_first, "qs mismatch for {sel}");

            let fast_all = try_query_selector_all_fast(&dom, doc, sel).unwrap();
            let ref_all = dom.query_selector_all_from(doc, sel).unwrap();
            assert_eq!(fast_all, ref_all, "qsa mismatch for {sel}");
        }
        // Verify duplicate class token `"dup dup"` did not emit duplicate NodeIds.
        assert_eq!(
            try_query_selector_all_fast(&dom, doc, ".dup")
                .unwrap()
                .len(),
            120
        );

        // Mutating class invalidates `ClassEpochIndex` immediately while tag QSA stays valid.
        dom.set_attribute_noted(lis[0], "class", "mutated-only");
        assert_eq!(
            try_query_selector_all_fast(&dom, doc, ".dup")
                .unwrap()
                .len(),
            119
        );
        assert_eq!(
            try_query_selector_fast(&dom, doc, ".mutated-only").unwrap(),
            Some(lis[0])
        );
        assert_eq!(
            try_query_selector_all_fast(&dom, doc, "li").unwrap().len(),
            360
        );

        // Structural removal invalidates structure-epoch tag QSA immediately.
        dom.remove(lis[359]);
        assert_eq!(
            try_query_selector_all_fast(&dom, doc, "li").unwrap().len(),
            359
        );
    }

    #[test]
    fn wave23c_coalesced_multiclass_qsa_and_class_epoch_index_extended() {
        // 1. Coalesced 2-class & 3-class QSA on a `$todoList`-like subtree (>128 items
        //    to exercise both `QsaHits::Heap` and `QsaHits::Inline` buffers across mutations).
        let dom = DomTree::new();
        let html = dom.new_plain_html_element(local_name!("html"), false);
        let body = dom.new_plain_html_element(local_name!("body"), false);
        dom.append_child(dom.document(), html);
        dom.append_child(html, body);
        let ul = dom.new_plain_html_element(local_name!("ul"), false);
        dom.set_attribute_noted(ul, "class", "todo-list");
        dom.append_child(body, ul);

        let mut lis = Vec::new();
        for i in 0..150usize {
            let li = dom.new_plain_html_element(local_name!("li"), false);
            dom.set_attribute_noted(li, "data-id", &i.to_string());
            let toggle = dom.new_plain_html_element(local_name!("input"), false);
            dom.set_attribute_noted(toggle, "class", "toggle");
            let destroy = dom.new_plain_html_element(local_name!("button"), false);
            dom.set_attribute_noted(destroy, "class", "destroy");
            let edit = dom.new_plain_html_element(local_name!("input"), false);
            dom.set_attribute_noted(edit, "class", "edit");
            dom.append_child(li, toggle);
            dom.append_child(li, destroy);
            dom.append_child(li, edit);
            dom.append_child(ul, li);
            lis.push(li);
        }

        // Prime 2-class sticky set (`.destroy`, `.toggle`) in epoch 1.
        assert_eq!(
            try_query_selector_all_fast(&dom, ul, ".destroy").unwrap(),
            dom.query_selector_all_from(ul, ".destroy").unwrap()
        );
        assert_eq!(
            try_query_selector_all_fast(&dom, ul, ".toggle").unwrap(),
            dom.query_selector_all_from(ul, ".toggle").unwrap()
        );

        // Mutate class on an <li> (completing an item) -> triggers 2-class coalesced walk.
        for &li in &lis[..20] {
            dom.set_attribute_noted(li, "class", "completed");
            let d_fast = try_query_selector_all_fast(&dom, ul, ".destroy").unwrap();
            let t_fast = try_query_selector_all_fast(&dom, ul, ".toggle").unwrap();
            assert_eq!(d_fast.len(), 150);
            assert_eq!(t_fast.len(), 150);
            assert_eq!(d_fast, dom.query_selector_all_from(ul, ".destroy").unwrap());
            assert_eq!(t_fast, dom.query_selector_all_from(ul, ".toggle").unwrap());
        }

        // Add `.edit` to prime 3-class coalescing, then delete items one by one
        // crossing from Heap (>128) down into Inline (<=128).
        assert_eq!(
            try_query_selector_all_fast(&dom, ul, ".edit")
                .unwrap()
                .len(),
            150
        );
        for (step, &li) in lis.iter().enumerate().take(30) {
            dom.remove(li);
            let expected_len = 150 - (step + 1);
            for sel in [".destroy", ".toggle", ".edit"] {
                let fast = try_query_selector_all_fast(&dom, ul, sel).unwrap();
                let ref_ids = dom.query_selector_all_from(ul, sel).unwrap();
                assert_eq!(fast.len(), expected_len, "step={step} sel={sel}");
                assert_eq!(fast, ref_ids, "parity mismatch step={step} sel={sel}");
            }
        }

        // 2. Large doc (>=1024 nodes) with <section class="todoapp"> at the tail:
        //    verify `ClassEpochIndex` works for `qs` AND `TagClass`/`TwoClass`/`Pair`.
        let big = DomTree::new();
        let bhtml = big.new_plain_html_element(local_name!("html"), false);
        let bbody = big.new_plain_html_element(local_name!("body"), false);
        big.append_child(big.document(), bhtml);
        big.append_child(bhtml, bbody);
        for _ in 0..1100 {
            let filler = big.new_plain_html_element(local_name!("div"), false);
            big.set_attribute_noted(filler, "class", "spectrum-item");
            big.append_child(bbody, filler);
        }
        let app = big.new_plain_html_element(local_name!("section"), false);
        big.set_attribute_noted(app, "class", "todoapp");
        let list = big.new_plain_html_element(local_name!("ul"), false);
        big.set_attribute_noted(list, "class", "todo-list");
        let item1 = big.new_plain_html_element(local_name!("li"), false);
        big.set_attribute_noted(item1, "class", "item completed");
        let item2 = big.new_plain_html_element(local_name!("li"), false);
        big.set_attribute_noted(item2, "class", "item");
        let del = big.new_plain_html_element(local_name!("button"), false);
        big.set_attribute_noted(del, "class", "destroy");
        let filters = big.new_plain_html_element(local_name!("ul"), false);
        big.set_attribute_noted(filters, "class", "filters");
        let sel_a = big.new_plain_html_element(local_name!("a"), false);
        big.set_attribute_noted(sel_a, "class", "selected");
        let scr = big.new_plain_html_element(local_name!("script"), false);
        big.set_attribute_noted(scr, "class", "tagged-script");
        big.append_child(item1, del);
        big.append_child(list, item1);
        big.append_child(list, item2);
        big.append_child(filters, sel_a);
        big.append_child(app, list);
        big.append_child(app, filters);
        big.append_child(app, scr);
        big.append_child(bbody, app);
        assert!(big.len() >= 1024);

        let bdoc = big.document();
        for sel in [
            ".todoapp",
            ".filters",
            ".missing",
            "section.todoapp",
            "li.completed",
            "script.tagged-script",
            ".item.completed",
            "li.item.completed",
            ".filters .selected",
            ".todo-list > li.completed",
            "ul.todo-list .destroy",
        ] {
            let fast_qs = try_query_selector_fast(&big, bdoc, sel).unwrap();
            let ref_qs = big.query_selector_from(bdoc, sel).unwrap();
            assert_eq!(fast_qs, ref_qs, "qs mismatch for {sel}");
            let fast_qsa = try_query_selector_all_fast(&big, bdoc, sel).unwrap();
            let ref_qsa = big.query_selector_all_from(bdoc, sel).unwrap();
            assert_eq!(fast_qsa, ref_qsa, "qsa mismatch for {sel}");
        }
        // Mutating class invalidates ClassEpochIndex for both qs and qsa.
        big.set_attribute_noted(item2, "class", "item completed");
        assert_eq!(
            try_query_selector_all_fast(&big, bdoc, "li.completed")
                .unwrap()
                .len(),
            2
        );
        assert_eq!(
            try_query_selector_all_fast(&big, bdoc, ".todo-list > li.completed")
                .unwrap()
                .len(),
            2
        );
    }
}
