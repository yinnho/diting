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

use std::cell::RefCell;

use diting_dom::diting_html5ever::{LocalName, local_name, ns};
use diting_dom::{DomReadView, DomTree, NodeData, NodeId};
use v8::Local;

const LRU_CAPACITY: usize = 64;

/// HTML Living Standard §4.16.3: attribute names whose values match
/// ASCII-case-insensitively on HTML elements in HTML documents.
#[inline]
fn is_ascii_case_insensitive_html_attr(lower_name: &str) -> bool {
    matches!(
        lower_name,
        "accept"
            | "accept-charset"
            | "align"
            | "alink"
            | "axis"
            | "bgcolor"
            | "charset"
            | "checked"
            | "clear"
            | "codetype"
            | "color"
            | "compact"
            | "declare"
            | "defer"
            | "dir"
            | "direction"
            | "disabled"
            | "enctype"
            | "face"
            | "frame"
            | "hreflang"
            | "http-equiv"
            | "lang"
            | "language"
            | "link"
            | "media"
            | "method"
            | "multiple"
            | "nohref"
            | "noresize"
            | "noshade"
            | "nowrap"
            | "readonly"
            | "rel"
            | "rev"
            | "rules"
            | "scope"
            | "scrolling"
            | "selected"
            | "shape"
            | "target"
            | "text"
            | "type"
            | "valign"
            | "valuetype"
            | "vlink"
    )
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
    /// Single bare `#id`: O(1) index lookup via `dom.get_descendant_by_id_within`.
    BareId(String),
    /// Any selector containing `#id`: delegates to `DomTree::query_selector*_from`
    /// for O(1) `id_index` + `dup_ids` + `within_id_cache` + ancestor `#id` jumps.
    HasId,
    /// Single `.class` selector (stackless walk, direct class check).
    SingleClass(String),
    /// Single lowercase `tag` selector (stackless walk, pointer-size `LocalName` compare).
    SingleTag(LocalName),
    /// Single `tag.class` selector (checks tag atom BEFORE touching attrs).
    TagAndClass { tag: LocalName, cls: String },
    /// Single `[attr]` presence selector.
    SinglePresentAttr(LocalName),
    /// Single `[attr="val"]` selector.
    SingleExactAttr {
        name: LocalName,
        val: String,
        html_ci: bool,
    },
    /// Single `tag[attr="val"]` selector (checks tag atom BEFORE scanning attrs).
    TagAndExactAttr {
        tag: LocalName,
        name: LocalName,
        val: String,
        html_ci: bool,
    },
    /// Single 2-part child combinator `anc > child` (`.todo-list > li`, `.view > label`).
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
                let entry = self.entries.remove(pos);
                self.entries.insert(0, entry);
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
    static ATOM_CACHE: RefCell<Vec<(String, LocalName)>> = RefCell::new(Vec::with_capacity(8));
}

#[inline]
fn fast_local_name(s: &str) -> LocalName {
    match s {
        "div" => local_name!("div"),
        "span" => local_name!("span"),
        "li" => local_name!("li"),
        "ul" => local_name!("ul"),
        "input" => local_name!("input"),
        "button" => local_name!("button"),
        "label" => local_name!("label"),
        "a" => local_name!("a"),
        "p" => local_name!("p"),
        "section" => local_name!("section"),
        "type" => local_name!("type"),
        "name" => local_name!("name"),
        "href" => local_name!("href"),
        "value" => local_name!("value"),
        "class" => local_name!("class"),
        "id" => local_name!("id"),
        "style" => local_name!("style"),
        "for" => local_name!("for"),
        "role" => local_name!("role"),
        "checked" => local_name!("checked"),
        _ => ATOM_CACHE.with(|cell| {
            let mut cache = cell.borrow_mut();
            if let Some(pos) = cache.iter().position(|(k, _)| k == s) {
                if pos > 0 {
                    cache.swap(0, pos);
                }
                return cache[0].1.clone();
            }
            let atom = LocalName::from(s);
            if cache.len() >= 8 {
                cache.pop();
            }
            cache.insert(0, (s.to_string(), atom.clone()));
            atom
        }),
    }
}

/// Zero-allocation fast parser for `[attr="val"]`, `[attr='val']`, `[attr=val]`,
/// `tag[attr="val"]`, `tag[attr='val']`, and `tag[attr=val]` (ASCII lowercase
/// tag/attr, no escapes/newlines). Bypassing `QUERY_LRU` prevents dynamic
/// queries like `[data-id="1"]`..`[data-id="100"]` from thrashing the 64-entry
/// LRU cache and eliminates per-call `String`/`Vec` allocations.
#[inline]
fn try_parse_direct_exact_attr(sel: &str) -> Option<(Option<&str>, &str, &str)> {
    let b = sel.as_bytes();
    let mut i = 0usize;
    while i < b.len() && is_css_ws(b[i]) {
        i += 1;
    }
    let mut end = b.len();
    while end > i && is_css_ws(b[end - 1]) {
        end -= 1;
    }
    if i >= end || b[end - 1] != b']' {
        return None;
    }
    let slice = &b[i..end];
    let mut pos = 0usize;
    let tag = if slice[0] == b'[' {
        None
    } else if slice[0].is_ascii_lowercase() {
        let t = parse_ident(slice, &mut pos)?;
        if t.bytes().any(|c| c.is_ascii_uppercase()) {
            return None;
        }
        if pos >= slice.len() || slice[pos] != b'[' {
            return None;
        }
        Some(t)
    } else {
        return None;
    };
    pos += 1; // skip '['
    while pos < slice.len() && is_css_ws(slice[pos]) {
        pos += 1;
    }
    let attr = parse_ident(slice, &mut pos)?;
    if attr.bytes().any(|c| c.is_ascii_uppercase()) {
        return None;
    }
    while pos < slice.len() && is_css_ws(slice[pos]) {
        pos += 1;
    }
    if pos >= slice.len() || slice[pos] != b'=' {
        return None;
    }
    pos += 1;
    while pos < slice.len() && is_css_ws(slice[pos]) {
        pos += 1;
    }
    if pos >= slice.len() {
        return None;
    }
    let val = if slice[pos] == b'"' || slice[pos] == b'\'' {
        let q = slice[pos];
        pos += 1;
        let vs = pos;
        while pos < slice.len() && slice[pos] != q {
            if slice[pos] == b'\\' || slice[pos] == b'\n' || slice[pos] == b'\r' {
                return None;
            }
            pos += 1;
        }
        if pos >= slice.len() {
            return None;
        }
        let s = std::str::from_utf8(&slice[vs..pos]).ok()?;
        pos += 1;
        s
    } else {
        parse_ident(slice, &mut pos)?
    };
    while pos < slice.len() && is_css_ws(slice[pos]) {
        pos += 1;
    }
    if pos + 1 != slice.len() || slice[pos] != b']' {
        return None;
    }
    Some((tag, attr, val))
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

#[inline]
fn is_css_ws(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0C)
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
                *pos += 1;
                while *pos < b.len() && is_css_ws(b[*pos]) {
                    *pos += 1;
                }
                let attr = parse_ident(b, pos)?;
                if attr.bytes().any(|ch| ch.is_ascii_uppercase()) {
                    return None;
                }
                while *pos < b.len() && is_css_ws(b[*pos]) {
                    *pos += 1;
                }
                if *pos >= b.len() {
                    return None;
                }
                let pred = if b[*pos] == b']' {
                    *pos += 1;
                    AttrPred::Present(LocalName::from(attr))
                } else if b[*pos] == b'=' {
                    *pos += 1;
                    while *pos < b.len() && is_css_ws(b[*pos]) {
                        *pos += 1;
                    }
                    if *pos >= b.len() {
                        return None;
                    }
                    let val = if b[*pos] == b'"' || b[*pos] == b'\'' {
                        let q = b[*pos];
                        *pos += 1;
                        let vs = *pos;
                        while *pos < b.len() && b[*pos] != q {
                            if b[*pos] == b'\\' || b[*pos] == b'\n' || b[*pos] == b'\r' {
                                return None;
                            }
                            *pos += 1;
                        }
                        if *pos >= b.len() {
                            return None;
                        }
                        let s = std::str::from_utf8(&b[vs..*pos]).ok()?;
                        *pos += 1;
                        s.to_string()
                    } else {
                        parse_ident(b, pos)?.to_string()
                    };
                    while *pos < b.len() && is_css_ws(b[*pos]) {
                        *pos += 1;
                    }
                    if *pos >= b.len() || b[*pos] != b']' {
                        return None;
                    }
                    *pos += 1;
                    AttrPred::Exact {
                        name: LocalName::from(attr),
                        val,
                        html_ci: is_ascii_case_insensitive_html_attr(attr),
                    }
                } else {
                    return None;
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
    let kind = if chains.len() == 1 && chains[0].parts.len() == 1 {
        let p = &chains[0].parts[0];
        if let Some(ref id) = p.id
            && p.tag.is_none()
            && p.classes.is_empty()
            && p.attrs.is_empty()
        {
            FastKind::BareId(id.clone())
        } else if has_any_id {
            FastKind::HasId
        } else if p.tag.is_none() && p.classes.len() == 1 && p.attrs.is_empty() {
            FastKind::SingleClass(p.classes[0].clone())
        } else if let Some(ref tag) = p.tag
            && p.classes.is_empty()
            && p.attrs.is_empty()
        {
            FastKind::SingleTag(tag.clone())
        } else if let Some(ref tag) = p.tag
            && p.classes.len() == 1
            && p.attrs.is_empty()
        {
            FastKind::TagAndClass {
                tag: tag.clone(),
                cls: p.classes[0].clone(),
            }
        } else if p.tag.is_none() && p.classes.is_empty() && p.attrs.len() == 1 {
            match &p.attrs[0] {
                AttrPred::Present(name) => FastKind::SinglePresentAttr(name.clone()),
                AttrPred::Exact { name, val, html_ci } => FastKind::SingleExactAttr {
                    name: name.clone(),
                    val: val.clone(),
                    html_ci: *html_ci,
                },
            }
        } else if let Some(ref tag) = p.tag
            && p.classes.is_empty()
            && p.attrs.len() == 1
            && let AttrPred::Exact {
                ref name,
                ref val,
                html_ci,
            } = p.attrs[0]
        {
            FastKind::TagAndExactAttr {
                tag: tag.clone(),
                name: name.clone(),
                val: val.clone(),
                html_ci,
            }
        } else {
            FastKind::General
        }
    } else if has_any_id {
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

#[inline]
fn has_class_token(class_val: &str, want: &str) -> bool {
    let wb = want.as_bytes();
    let cb = class_val.as_bytes();
    if cb.len() < wb.len() {
        return false;
    }
    if cb.len() == wb.len() {
        return cb == wb;
    }
    let mut i = 0;
    while i < cb.len() {
        while i < cb.len() && is_css_ws(cb[i]) {
            i += 1;
        }
        let start = i;
        while i < cb.len() && !is_css_ws(cb[i]) {
            i += 1;
        }
        if i - start == wb.len() && &cb[start..i] == wb {
            return true;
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

#[inline]
fn matches_compound(rv: &DomReadView<'_>, id: NodeId, c: &CompoundSel) -> bool {
    rv.get(id)
        .is_some_and(|node| matches_compound_node(node, c))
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
    loop {
        let Some(node) = rv.get(cur) else {
            return;
        };
        if matches!(node.data, NodeData::Element { .. }) && visit(cur, node) {
            return;
        }
        if let Some(child) = node.first_child
            && child != cur
        {
            cur = child;
            continue;
        }
        if let Some(next) = node.next_sibling
            && next != cur
        {
            cur = next;
            continue;
        }
        let mut parent = node.parent;
        loop {
            let Some(p) = parent else {
                return;
            };
            if p == root {
                return;
            }
            let Some(pn) = rv.get(p) else {
                return;
            };
            if let Some(next) = pn.next_sibling
                && next != p
            {
                cur = next;
                break;
            }
            parent = pn.parent.filter(|&gp| gp != p);
        }
    }
}

/// Top-down leaf-skipping stackless preorder scan for a 2-part descendant chain
/// `anc_sel desc_sel`. Skips all leaf elements outside `anc_sel` and eliminates
/// upward parent walks inside matched subtrees.
fn walk_descendant_pair_stackless(
    rv: &DomReadView<'_>,
    root: NodeId,
    anc_sel: &CompoundSel,
    desc_sel: &CompoundSel,
    mut on_match: impl FnMut(NodeId) -> bool,
) {
    let mut anc_above_root = false;
    let mut up = Some(root);
    let mut hops = 0usize;
    while let Some(aid) = up {
        hops += 1;
        if hops > 65_536 {
            break;
        }
        let Some(anode) = rv.get(aid) else {
            break;
        };
        if matches_compound_node(anode, anc_sel) {
            anc_above_root = true;
            break;
        }
        up = anode.parent;
    }
    if anc_above_root {
        walk_elements_stackless(rv, root, |id, node| {
            matches_compound_node(node, desc_sel) && on_match(id)
        });
        return;
    }
    let Some(mut cur) = rv.get(root).and_then(|n| n.first_child) else {
        return;
    };
    let mut depth = 1usize;
    let mut matched_depth = 0usize;
    loop {
        let Some(node) = rv.get(cur) else {
            return;
        };
        if matches!(node.data, NodeData::Element { .. }) {
            if matched_depth > 0 {
                if matches_compound_node(node, desc_sel) && on_match(cur) {
                    return;
                }
            } else if node.first_child.is_some() && matches_compound_node(node, anc_sel) {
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
        if let Some(next) = node.next_sibling
            && next != cur
        {
            cur = next;
            continue;
        }
        let mut parent = node.parent;
        loop {
            let Some(p) = parent else {
                return;
            };
            depth = depth.saturating_sub(1);
            if p == root {
                return;
            }
            if matched_depth == depth {
                matched_depth = 0;
            }
            let Some(pn) = rv.get(p) else {
                return;
            };
            if let Some(next) = pn.next_sibling
                && next != p
            {
                cur = next;
                break;
            }
            parent = pn.parent.filter(|&gp| gp != p);
        }
    }
}

#[inline(always)]
fn elem_has_class(node: &diting_dom::tree::Node, cls: &str) -> bool {
    let NodeData::Element { attrs, .. } = &node.data else {
        return false;
    };
    if attrs.is_empty() {
        return false;
    }
    attrs
        .iter()
        .find(|a| a.name.local == local_name!("class") && a.name.ns.is_empty())
        .is_some_and(|a| has_class_token(&a.value, cls))
}

#[inline]
fn walk_exact_attr_direct(
    rv: &DomReadView<'_>,
    root: NodeId,
    tag_opt: Option<&LocalName>,
    attr_local: &LocalName,
    val: &str,
    html_ci: bool,
    mut on_match: impl FnMut(NodeId) -> bool,
) {
    match (tag_opt, html_ci) {
        (None, false) => {
            walk_elements_stackless(rv, root, |id, node| {
                if let NodeData::Element { attrs, .. } = &node.data
                    && attrs_has_exact_cs(attrs, attr_local, val)
                {
                    return on_match(id);
                }
                false
            });
        }
        (None, true) => {
            walk_elements_stackless(rv, root, |id, node| {
                if let NodeData::Element { name, attrs, .. } = &node.data
                    && attrs_has_exact_ci(&name.ns, attrs, attr_local, val)
                {
                    return on_match(id);
                }
                false
            });
        }
        (Some(tag), false) => {
            walk_elements_stackless(rv, root, |id, node| {
                if let NodeData::Element { name, attrs, .. } = &node.data
                    && name.local == *tag
                    && attrs_has_exact_cs(attrs, attr_local, val)
                {
                    return on_match(id);
                }
                false
            });
        }
        (Some(tag), true) => {
            walk_elements_stackless(rv, root, |id, node| {
                if let NodeData::Element { name, attrs, .. } = &node.data
                    && name.local == *tag
                    && attrs_has_exact_ci(&name.ns, attrs, attr_local, val)
                {
                    return on_match(id);
                }
                false
            });
        }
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
        FastKind::SingleClass(cls) => {
            walk_elements_stackless(rv, root, |id, node| {
                elem_has_class(node, cls) && on_match(id)
            });
        }
        FastKind::SingleTag(tag) => {
            walk_elements_stackless(rv, root, |id, node| {
                matches!(&node.data, NodeData::Element { name, .. } if name.local == *tag)
                    && on_match(id)
            });
        }
        FastKind::TagAndClass { tag, cls } => {
            walk_elements_stackless(rv, root, |id, node| {
                if let NodeData::Element { name, attrs, .. } = &node.data
                    && name.local == *tag
                    && !attrs.is_empty()
                    && attrs
                        .iter()
                        .find(|a| a.name.local == local_name!("class") && a.name.ns.is_empty())
                        .is_some_and(|a| has_class_token(&a.value, cls))
                {
                    return on_match(id);
                }
                false
            });
        }
        FastKind::SinglePresentAttr(attr_local) => {
            walk_elements_stackless(rv, root, |id, node| {
                if let NodeData::Element { attrs, .. } = &node.data
                    && !attrs.is_empty()
                    && attrs
                        .iter()
                        .any(|a| a.name.local == *attr_local && a.name.ns.is_empty())
                {
                    return on_match(id);
                }
                false
            });
        }
        FastKind::SingleExactAttr { name, val, html_ci } => {
            walk_exact_attr_direct(rv, root, None, name, val, *html_ci, on_match);
        }
        FastKind::TagAndExactAttr {
            tag,
            name,
            val,
            html_ci,
        } => {
            walk_exact_attr_direct(rv, root, Some(tag), name, val, *html_ci, on_match);
        }
        FastKind::ChildPair => {
            let anc_sel = &chains[0].parts[0];
            let child_sel = &chains[0].parts[1];
            walk_elements_stackless(rv, root, |id, node| {
                matches_compound_node(node, child_sel)
                    && node
                        .parent
                        .is_some_and(|p| matches_compound(rv, p, anc_sel))
                    && on_match(id)
            });
        }
        FastKind::General
            if chains.len() == 1
                && chains[0].parts.len() == 2
                && chains[0].combinators[0] == Combinator::Descendant =>
        {
            walk_descendant_pair_stackless(
                rv,
                root,
                &chains[0].parts[0],
                &chains[0].parts[1],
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

/// Fast preorder `querySelector` using zero-LRU direct exact-attr fast path,
/// 64-entry compiled selector LRU, O(1) `#id` lookups, pre-interned `LocalName`
/// atoms, and stackless traversal.
/// Returns `Some(Some(id))` on hit, `Some(None)` on guaranteed miss, or `None`
/// when full `DomTree::query_selector` fallback is required.
pub(crate) fn try_query_selector_fast(
    dom: &DomTree,
    root: NodeId,
    sel: &str,
) -> Option<Option<NodeId>> {
    if dom.is_xml_document() {
        return None;
    }
    if let Some((tag_s, attr_s, val)) = try_parse_direct_exact_attr(sel) {
        let rv = dom.read_view();
        if rv.get(root)?.first_child.is_none() {
            return Some(None);
        }
        let tag_atom = tag_s.map(fast_local_name);
        let attr_atom = fast_local_name(attr_s);
        let html_ci = is_ascii_case_insensitive_html_attr(attr_s);
        let mut hit: Option<NodeId> = None;
        walk_exact_attr_direct(
            &rv,
            root,
            tag_atom.as_ref(),
            &attr_atom,
            val,
            html_ci,
            |id| {
                hit = Some(id);
                true
            },
        );
        return Some(hit);
    }
    let is_quirks = dom.is_quirks();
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
        if matches!(kind, FastKind::BareId(_) | FastKind::HasId) {
            return dom.query_selector_from(root, sel).ok();
        }
        let rv = dom.read_view();
        if rv.get(root)?.first_child.is_none() {
            return Some(None);
        }
        let mut hit: Option<NodeId> = None;
        exec_kind_walk(&rv, root, chains, kind, |id| {
            hit = Some(id);
            true
        });
        Some(hit)
    })
}

/// Fast preorder `querySelectorAll` using zero-LRU direct exact-attr fast path,
/// 64-entry compiled selector LRU, O(1) `#id` lookups, pre-interned `LocalName`
/// atoms, and stackless traversal.
pub(crate) fn try_query_selector_all_fast(
    dom: &DomTree,
    root: NodeId,
    sel: &str,
) -> Option<Vec<NodeId>> {
    if dom.is_xml_document() {
        return None;
    }
    if let Some((tag_s, attr_s, val)) = try_parse_direct_exact_attr(sel) {
        let rv = dom.read_view();
        if rv.get(root)?.first_child.is_none() {
            return Some(Vec::new());
        }
        let tag_atom = tag_s.map(fast_local_name);
        let attr_atom = fast_local_name(attr_s);
        let html_ci = is_ascii_case_insensitive_html_attr(attr_s);
        let mut out = Vec::new();
        walk_exact_attr_direct(
            &rv,
            root,
            tag_atom.as_ref(),
            &attr_atom,
            val,
            html_ci,
            |id| {
                out.push(id);
                false
            },
        );
        return Some(out);
    }
    let is_quirks = dom.is_quirks();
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
        if matches!(kind, FastKind::BareId(_) | FastKind::HasId) {
            return dom.query_selector_all_from(root, sel).ok();
        }
        let rv = dom.read_view();
        if rv.get(root)?.first_child.is_none() {
            return Some(Vec::new());
        }
        let mut out = Vec::new();
        exec_kind_walk(&rv, root, chains, kind, |id| {
            out.push(id);
            false
        });
        Some(out)
    })
}

/// Fast `Element.prototype.matches` using direct exact-attr fast path and 64-entry LRU.
pub(crate) fn try_matches_selector_fast(dom: &DomTree, target: NodeId, sel: &str) -> Option<bool> {
    if dom.is_xml_document() {
        return None;
    }
    if let Some((tag_s, attr_s, val)) = try_parse_direct_exact_attr(sel) {
        let rv = dom.read_view();
        let Some(node) = rv.get(target) else {
            return Some(false);
        };
        let NodeData::Element { name, attrs, .. } = &node.data else {
            return Some(false);
        };
        if let Some(ts) = tag_s
            && name.local != fast_local_name(ts)
        {
            return Some(false);
        }
        let attr_atom = fast_local_name(attr_s);
        let hit = if is_ascii_case_insensitive_html_attr(attr_s) {
            attrs_has_exact_ci(&name.ns, attrs, &attr_atom, val)
        } else {
            attrs_has_exact_cs(attrs, &attr_atom, val)
        };
        return Some(hit);
    }
    let is_quirks = dom.is_quirks();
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
/// V8 elements, bypassing the JS `global._nodeList(arr)` call, duplicate
/// `v8::Array` copy, and per-index `i.to_string()` heap allocations.
pub(crate) fn build_static_nodelist_direct<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    receiver: Local<'_, v8::Object>,
    elems: &[Local<'s, v8::Value>],
) -> Option<Local<'s, v8::Value>> {
    // Only use direct hardened private-slot layout once `collections_api` has
    // installed `install_static_nodelist_hardening`; minimal pre-hardening VMs
    // fall back to `global._nodeList`.
    let hardened =
        crate::webidl::core::v8_util::priv_get(scope, global, b"diting#g:mkCollection").is_some();
    let nl: Local<'s, v8::Value> = if hardened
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

/// Scope-level `querySelector`: tries the 64-entry LRU fast path first, falling
/// back to `DirectDom::query_selector` on complex/quirks/invalid selectors.
#[inline]
pub(crate) fn query_selector_in_scope(
    scope: &v8::PinScope<'_, '_>,
    root_i32: i32,
    sel: &str,
) -> Option<Result<i32, String>> {
    if root_i32 >= 0
        && let Some(hit) = crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
            try_query_selector_fast(h.0, NodeId::new(root_i32 as u32), sel)
        })
        .flatten()
    {
        return Some(Ok(hit.map_or(-1, |id| id.raw() as i32)));
    }
    crate::dom_direct::with_dom_tree_ref(scope, |h| h.query_selector(root_i32, sel))
}

/// Scope-level `querySelectorAll`: tries the 64-entry LRU fast path first,
/// falling back to `DirectDom::query_selector_all`.
#[inline]
pub(crate) fn query_selector_all_in_scope(
    scope: &v8::PinScope<'_, '_>,
    root_i32: i32,
    sel: &str,
) -> Option<Result<Vec<i32>, String>> {
    if root_i32 >= 0
        && let Some(hits) = crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
            try_query_selector_all_fast(h.0, NodeId::new(root_i32 as u32), sel)
        })
        .flatten()
    {
        return Some(Ok(hits.into_iter().map(|id| id.raw() as i32).collect()));
    }
    crate::dom_direct::with_dom_tree_ref(scope, |h| h.query_selector_all(root_i32, sel))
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
}
