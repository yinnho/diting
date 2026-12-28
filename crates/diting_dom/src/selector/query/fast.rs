//! Zero-parse fast-path DOM selector classifier and stackless `DomTreeInner`
//! matcher for `querySelector`, `querySelectorAll`, `matches`, and `closest`.
//!
//! Handles single compounds (`*`, `tag`, `#id`, `.cls`, `.c1.c2`, `tag.cls`,
//! `tag#id`, `[attr]`, `[attr="val"]`, `tag[attr="val"]`, `.cls[attr="val"]`),
//! 2-compound descendant (`A B`) and child (`A > B`) selectors, multi-compound
//! chains (up to 4 compounds), and comma-separated lists (up to 4 branches)
//! directly against `DomTreeInner` with pre-interned `LocalName` atoms,
//! stackless pre-order traversal, top-down leaf skipping, and O(1) `#id`
//! subtree jumps.
//!
//! Falls back conservatively (`None`) to `diting_selectors` for XML documents,
//! quirks-mode class/id queries, pseudo-classes/elements, sibling combinators,
//! non-exact attribute operators, attribute flags, escapes, namespaces, or any
//! invalid CSS syntax (preserving 100% spec fidelity and `SyntaxError`).

use diting_html5ever::{LocalName, local_name, ns};

use crate::tree::{DomTree, DomTreeInner, Node, NodeData, NodeId};

#[inline]
pub(super) fn trim_css_ascii_whitespace(s: &str) -> &str {
    s.trim_matches(|c| matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0C'))
}

#[inline]
fn is_css_ws(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0C)
}

#[inline]
fn is_simple_ascii_ident(s: &str) -> bool {
    let Some(first) = s.as_bytes().first().copied() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == b'_')
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// If `selector` is a bare ASCII id selector like `#main`, return the id (without
/// the `#`). Conservative: escapes, combinators, commas, whitespace, non-ASCII, or
/// a non-letter/underscore first character fall through to the full selector engine.
pub(super) fn simple_id_selector(selector: &str) -> Option<&str> {
    let id = trim_css_ascii_whitespace(selector).strip_prefix('#')?;
    is_simple_ascii_ident(id).then_some(id)
}

/// HTML Living Standard §4.16.3: attribute names whose values match
/// ASCII-case-insensitively on HTML elements in HTML documents.
/// Matches `diting_selectors::parser::is_ascii_case_insensitive_html_attribute`.
#[inline]
pub(super) fn is_ascii_case_insensitive_html_attr(lower_name: &str) -> bool {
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

#[inline]
fn is_ident_cont(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

/// Parse a conservative ASCII CSS `<ident-token>` (no escapes, no non-ASCII).
/// Rejects bare `-` and `-{digit}` so invalid CSS syntax falls back to
/// `diting_cssparser` to produce the spec `SyntaxError`.
fn parse_css_ident<'a>(b: &'a [u8], pos: &mut usize) -> Option<&'a str> {
    let start = *pos;
    let first = *b.get(start)?;
    if first == b'-' {
        match b.get(start + 1).copied() {
            Some(c) if c.is_ascii_alphabetic() || c == b'_' || c == b'-' => {}
            _ => return None,
        }
    } else if !(first.is_ascii_alphabetic() || first == b'_') {
        return None;
    }
    let mut i = start + 1;
    while i < b.len() && is_ident_cont(b[i]) {
        i += 1;
    }
    *pos = i;
    std::str::from_utf8(&b[start..i]).ok()
}

/// Parse an HTML/SVG type selector (`div`, `todo-item`, `linearGradient`).
fn parse_type_name<'a>(b: &'a [u8], pos: &mut usize) -> Option<&'a str> {
    let start = *pos;
    let first = *b.get(start)?;
    if !first.is_ascii_alphabetic() {
        return None;
    }
    let mut i = start + 1;
    while i < b.len() && is_ident_cont(b[i]) {
        i += 1;
    }
    *pos = i;
    std::str::from_utf8(&b[start..i]).ok()
}

#[derive(Clone, Debug)]
enum FastAttrOp<'a> {
    Present,
    Exact { val: &'a str, html_ci: bool },
}

#[derive(Clone, Debug)]
struct FastAttr<'a> {
    lower: LocalName,
    /// Only `Some` when the selector wrote uppercase ASCII letters (needed for
    /// SVG/MathML non-HTML elements where attribute names are case-sensitive).
    exact: Option<LocalName>,
    op: FastAttrOp<'a>,
}

#[derive(Clone, Debug, Default)]
pub(super) struct FastCompound<'a> {
    tag_lower: Option<LocalName>,
    tag_exact: Option<LocalName>,
    pub(super) id: Option<&'a str>,
    classes: [&'a str; 4],
    class_len: u8,
    attrs: [Option<FastAttr<'a>>; 2],
    attr_len: u8,
}

impl<'a> FastCompound<'a> {
    #[inline]
    pub(super) fn uses_class_or_id(&self) -> bool {
        self.id.is_some() || self.class_len > 0
    }

    #[inline]
    pub(super) fn is_universal(&self) -> bool {
        self.tag_lower.is_none() && self.id.is_none() && self.class_len == 0 && self.attr_len == 0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FastComb {
    Descendant,
    Child,
}

#[derive(Clone, Debug)]
pub(super) struct FastChain<'a> {
    pub(super) parts: Vec<FastCompound<'a>>,
    pub(super) combinators: Vec<FastComb>,
}

impl<'a> FastChain<'a> {
    fn uses_class_or_id(&self) -> bool {
        self.parts.iter().any(FastCompound::uses_class_or_id)
    }

    /// Deepest required ancestor `#id` (strictly left of the subject compound).
    fn deepest_ancestor_id(&self) -> Option<&'a str> {
        for part in self.parts[..self.parts.len().saturating_sub(1)]
            .iter()
            .rev()
        {
            if let Some(id) = part.id {
                return Some(id);
            }
        }
        None
    }
}

pub(super) enum FastQuery<'a> {
    Single(FastCompound<'a>),
    Descendant(FastCompound<'a>, FastCompound<'a>),
    Child(FastCompound<'a>, FastCompound<'a>),
    Chains(Vec<FastChain<'a>>),
}

impl<'a> FastQuery<'a> {
    #[inline]
    pub(super) fn uses_class_or_id(&self) -> bool {
        match self {
            Self::Single(c) => c.uses_class_or_id(),
            Self::Descendant(a, b) | Self::Child(a, b) => {
                a.uses_class_or_id() || b.uses_class_or_id()
            }
            Self::Chains(chains) => chains.iter().any(FastChain::uses_class_or_id),
        }
    }
}

fn intern_atom_pair(raw: &str) -> (LocalName, Option<LocalName>) {
    if raw.bytes().any(|b| b.is_ascii_uppercase()) {
        let lower = raw.to_ascii_lowercase();
        (LocalName::from(lower.as_str()), Some(LocalName::from(raw)))
    } else {
        (LocalName::from(raw), None)
    }
}

fn parse_compound<'a>(b: &'a [u8], pos: &mut usize) -> Option<FastCompound<'a>> {
    let mut c = FastCompound::default();
    let mut any = false;

    if *pos < b.len() {
        if b[*pos] == b'*' {
            *pos += 1;
            any = true;
            // Reject invalid follow-ups like `*div` or `**` or `*|` (namespace).
            if let Some(&next) = b.get(*pos)
                && !matches!(
                    next,
                    b'#' | b'.' | b'[' | b'>' | b',' | b' ' | b'\t' | b'\n' | b'\r' | 0x0C
                )
            {
                return None;
            }
        } else if b[*pos].is_ascii_alphabetic() {
            let tag = parse_type_name(b, pos)?;
            let (lower, exact) = intern_atom_pair(tag);
            c.tag_lower = Some(lower);
            c.tag_exact = exact;
            any = true;
        }
    }

    while *pos < b.len() {
        match b[*pos] {
            b'#' => {
                *pos += 1;
                let id = parse_css_ident(b, pos)?;
                if c.id.is_some() {
                    return None;
                }
                c.id = Some(id);
                any = true;
            }
            b'.' => {
                *pos += 1;
                let cls = parse_css_ident(b, pos)?;
                if (c.class_len as usize) >= c.classes.len() {
                    return None;
                }
                c.classes[c.class_len as usize] = cls;
                c.class_len += 1;
                any = true;
            }
            b'[' => {
                *pos += 1;
                while *pos < b.len() && is_css_ws(b[*pos]) {
                    *pos += 1;
                }
                let attr_raw = parse_css_ident(b, pos)?;
                while *pos < b.len() && is_css_ws(b[*pos]) {
                    *pos += 1;
                }
                let next = *b.get(*pos)?;
                let (lower, exact) = intern_atom_pair(attr_raw);
                let op = if next == b']' {
                    *pos += 1;
                    FastAttrOp::Present
                } else if next == b'=' {
                    *pos += 1;
                    while *pos < b.len() && is_css_ws(b[*pos]) {
                        *pos += 1;
                    }
                    let q = *b.get(*pos)?;
                    let val = if q == b'"' || q == b'\'' {
                        *pos += 1;
                        let vs = *pos;
                        while *pos < b.len() && b[*pos] != q {
                            if matches!(b[*pos], b'\\' | b'\n' | b'\r' | 0x0C) {
                                return None;
                            }
                            *pos += 1;
                        }
                        if *pos >= b.len() {
                            return None;
                        }
                        let s = std::str::from_utf8(&b[vs..*pos]).ok()?;
                        *pos += 1;
                        s
                    } else {
                        parse_css_ident(b, pos)?
                    };
                    while *pos < b.len() && is_css_ws(b[*pos]) {
                        *pos += 1;
                    }
                    if b.get(*pos) != Some(&b']') {
                        return None;
                    }
                    *pos += 1;
                    let html_ci = is_ascii_case_insensitive_html_attr(lower.as_str());
                    FastAttrOp::Exact { val, html_ci }
                } else {
                    return None;
                };
                if (c.attr_len as usize) >= c.attrs.len() {
                    return None;
                }
                c.attrs[c.attr_len as usize] = Some(FastAttr { lower, exact, op });
                c.attr_len += 1;
                any = true;
            }
            b'>' | b',' | b' ' | b'\t' | b'\n' | b'\r' | 0x0C => break,
            _ => return None,
        }
    }

    any.then_some(c)
}

/// Classify a single-compound selector with NO combinators or commas.
#[cfg(test)]
pub(super) fn classify_simple_compound(selector: &str) -> Option<FastCompound<'_>> {
    let s = trim_css_ascii_whitespace(selector);
    if s.is_empty() || s.len() > 512 || !s.is_ascii() {
        return None;
    }
    let b = s.as_bytes();
    let mut pos = 0usize;
    let c = parse_compound(b, &mut pos)?;
    (pos == b.len()).then_some(c)
}

/// Classify a fast-path selector: single compound, 2-compound `A B` / `A > B`,
/// multi-compound chain (up to 4 parts), or comma-separated list (up to 4 branches).
pub(super) fn classify_fast_query(selector: &str) -> Option<FastQuery<'_>> {
    let s = trim_css_ascii_whitespace(selector);
    if s.is_empty() || s.len() > 512 || !s.is_ascii() {
        return None;
    }
    let b = s.as_bytes();
    let mut pos = 0usize;

    let first = parse_compound(b, &mut pos)?;
    if pos == b.len() {
        return Some(FastQuery::Single(first));
    }

    // Check if the first chain has just 2 compounds and no comma (zero heap alloc).
    let ws0 = pos;
    while pos < b.len() && is_css_ws(b[pos]) {
        pos += 1;
    }
    if pos == b.len() {
        return Some(FastQuery::Single(first));
    }
    if b[pos] != b',' {
        let comb1 = if b[pos] == b'>' {
            pos += 1;
            while pos < b.len() && is_css_ws(b[pos]) {
                pos += 1;
            }
            FastComb::Child
        } else if pos > ws0 {
            FastComb::Descendant
        } else {
            return None;
        };
        let second = parse_compound(b, &mut pos)?;
        let ws1 = pos;
        while pos < b.len() && is_css_ws(b[pos]) {
            pos += 1;
        }
        if pos == b.len() {
            return Some(match comb1 {
                FastComb::Descendant => FastQuery::Descendant(first, second),
                FastComb::Child => FastQuery::Child(first, second),
            });
        }
        // Longer chain (3..=4 parts) or comma-separated list starting with a 2-part chain.
        let mut parts = Vec::with_capacity(4);
        let mut combinators = Vec::with_capacity(3);
        parts.push(first);
        parts.push(second);
        combinators.push(comb1);
        return parse_chains_tail(b, pos, pos > ws1, parts, combinators);
    }

    // Comma-separated list starting with a 1-part chain.
    let mut parts = Vec::with_capacity(2);
    parts.push(first);
    parse_chains_tail(b, pos, false, parts, Vec::new())
}

fn parse_chains_tail<'a>(
    b: &'a [u8],
    mut pos: usize,
    mut saw_ws: bool,
    mut cur_parts: Vec<FastCompound<'a>>,
    mut cur_combs: Vec<FastComb>,
) -> Option<FastQuery<'a>> {
    let mut chains = Vec::with_capacity(4);
    loop {
        while pos < b.len() && b[pos] != b',' {
            let comb = if b[pos] == b'>' {
                pos += 1;
                while pos < b.len() && is_css_ws(b[pos]) {
                    pos += 1;
                }
                FastComb::Child
            } else if saw_ws {
                FastComb::Descendant
            } else {
                return None;
            };
            if cur_parts.len() >= 4 {
                return None;
            }
            let next = parse_compound(b, &mut pos)?;
            cur_combs.push(comb);
            cur_parts.push(next);
            let ws_start = pos;
            while pos < b.len() && is_css_ws(b[pos]) {
                pos += 1;
            }
            saw_ws = pos > ws_start;
        }
        if chains.len() >= 4 {
            return None;
        }
        chains.push(FastChain {
            parts: cur_parts,
            combinators: cur_combs,
        });
        if pos >= b.len() {
            break;
        }
        // Consume `,` and require a valid next chain.
        pos += 1;
        while pos < b.len() && is_css_ws(b[pos]) {
            pos += 1;
        }
        cur_parts = Vec::with_capacity(2);
        cur_combs = Vec::with_capacity(2);
        let next_first = parse_compound(b, &mut pos)?;
        cur_parts.push(next_first);
        let ws_start = pos;
        while pos < b.len() && is_css_ws(b[pos]) {
            pos += 1;
        }
        saw_ws = pos > ws_start;
    }
    Some(FastQuery::Chains(chains))
}

#[inline]
pub(super) fn attr_has_class_cs(val: &str, want: &str) -> bool {
    let vb = val.as_bytes();
    let wb = want.as_bytes();
    if vb.len() < wb.len() {
        return false;
    }
    if vb.len() == wb.len() {
        return vb == wb;
    }
    val.split_ascii_whitespace().any(|tok| tok == want)
}

#[inline]
fn node_id_attr(attrs: &[crate::tree::Attribute]) -> Option<&str> {
    attrs.iter().find_map(|a| {
        if a.name.local == local_name!("id") && a.name.prefix.as_deref().is_none_or(str::is_empty) {
            Some(a.value.as_str())
        } else {
            None
        }
    })
}

#[inline]
fn node_class_attr(attrs: &[crate::tree::Attribute]) -> Option<&str> {
    attrs.iter().find_map(|a| {
        if a.name.local == local_name!("class")
            && a.name.prefix.as_deref().is_none_or(str::is_empty)
        {
            Some(a.value.as_str())
        } else {
            None
        }
    })
}

#[inline]
pub(super) fn matches_compound(node: &Node, c: &FastCompound<'_>) -> bool {
    let NodeData::Element { name, attrs, .. } = &node.data else {
        return false;
    };
    let is_html = name.ns == ns!(html);
    if let Some(ref lower) = c.tag_lower {
        let target = if is_html {
            lower
        } else {
            c.tag_exact.as_ref().unwrap_or(lower)
        };
        if name.local != *target {
            return false;
        }
    }
    if let Some(want_id) = c.id
        && node_id_attr(attrs) != Some(want_id)
    {
        return false;
    }
    if c.class_len > 0 {
        let Some(cls_val) = node_class_attr(attrs) else {
            return false;
        };
        for &want in &c.classes[..c.class_len as usize] {
            if !attr_has_class_cs(cls_val, want) {
                return false;
            }
        }
    }
    for pred in c.attrs[..c.attr_len as usize].iter().flatten() {
        let target = if is_html {
            &pred.lower
        } else {
            pred.exact.as_ref().unwrap_or(&pred.lower)
        };
        let matched = match pred.op {
            FastAttrOp::Present => attrs
                .iter()
                .any(|a| a.name.ns.is_empty() && a.name.local == *target),
            FastAttrOp::Exact { val, html_ci } => {
                if html_ci && is_html {
                    attrs.iter().any(|a| {
                        a.name.ns.is_empty()
                            && a.name.local == *target
                            && a.value.eq_ignore_ascii_case(val)
                    })
                } else {
                    attrs
                        .iter()
                        .any(|a| a.name.ns.is_empty() && a.name.local == *target && a.value == val)
                }
            }
        };
        if !matched {
            return false;
        }
    }
    true
}

#[inline]
fn get_node_inner(inner: &DomTreeInner, id: NodeId) -> Option<&Node> {
    let idx = id.index();
    if inner.generations.get(idx).copied() != Some(id.generation()) {
        return None;
    }
    inner.nodes.get(idx)?.as_ref()
}

/// Match a multi-compound chain right-to-left starting at `cur` (which is
/// already known to match `chain.parts[part_idx]` when called from `matches_chain_at`
/// after checking the rightmost compound).
fn matches_chain_at(inner: &DomTreeInner, id: NodeId, chain: &FastChain<'_>, idx: usize) -> bool {
    let Some(node) = get_node_inner(inner, id) else {
        return false;
    };
    if !matches_compound(node, &chain.parts[idx]) {
        return false;
    }
    if idx == 0 {
        return true;
    }
    match chain.combinators[idx - 1] {
        FastComb::Child => node
            .parent
            .is_some_and(|p| matches_chain_at(inner, p, chain, idx - 1)),
        FastComb::Descendant => {
            let max_steps = inner.nodes.len();
            let mut cur = node.parent;
            let mut steps = 0usize;
            while let Some(p) = cur {
                steps += 1;
                if steps > max_steps {
                    break;
                }
                if matches_chain_at(inner, p, chain, idx - 1) {
                    return true;
                }
                cur = get_node_inner(inner, p).and_then(|pn| pn.parent);
            }
            false
        }
    }
}

#[inline]
pub(super) fn matches_fast_query_node(inner: &DomTreeInner, id: NodeId, q: &FastQuery<'_>) -> bool {
    let Some(node) = get_node_inner(inner, id) else {
        return false;
    };
    match q {
        FastQuery::Single(c) => matches_compound(node, c),
        FastQuery::Child(a, b) => {
            matches_compound(node, b)
                && node
                    .parent
                    .and_then(|p| get_node_inner(inner, p))
                    .is_some_and(|pn| matches_compound(pn, a))
        }
        FastQuery::Descendant(a, b) => {
            if !matches_compound(node, b) {
                return false;
            }
            let max_steps = inner.nodes.len();
            let mut cur = node.parent;
            let mut steps = 0usize;
            while let Some(p) = cur {
                steps += 1;
                if steps > max_steps {
                    break;
                }
                let Some(pn) = get_node_inner(inner, p) else {
                    break;
                };
                if matches_compound(pn, a) {
                    return true;
                }
                cur = pn.parent;
            }
            false
        }
        FastQuery::Chains(chains) => chains
            .iter()
            .any(|ch| matches_chain_at(inner, id, ch, ch.parts.len() - 1)),
    }
}

/// Lineage relation between `root` and a unique `#id` element for ancestor `#id` jumps.
pub(super) enum AncestorIdJump {
    /// No strict descendant of `root` can have an ancestor with `id`.
    Impossible,
    /// `id_node` is a strict descendant of `root`: restrict scan to `id_node`'s subtree.
    StrictDescendant(NodeId),
    /// `id_node == root`.
    SameAsRoot,
    /// `id_node` is a strict ancestor of `root`.
    StrictAncestor,
    /// Cannot narrow (duplicate IDs, shadow tree, or detached subtree with match).
    KeepRoot,
}

fn is_strict_ancestor_inner(inner: &DomTreeInner, anc: NodeId, node: NodeId) -> bool {
    let max_steps = inner.nodes.len();
    let mut cur = get_node_inner(inner, node).and_then(|n| n.parent);
    let mut steps = 0usize;
    while let Some(p) = cur {
        steps += 1;
        if steps > max_steps {
            break;
        }
        if p == anc {
            return true;
        }
        cur = get_node_inner(inner, p).and_then(|n| n.parent);
    }
    false
}

/// Resolve whether an ancestor `#id` requirement can narrow a scan rooted at
/// `root` in O(1) using `DomTree`'s id indices. Must be called with NO active
/// `DomTreeInner` borrow (`get_element_by_id*` may lazily build the id index).
pub(super) fn resolve_ancestor_id_jump(tree: &DomTree, root: NodeId, id: &str) -> AncestorIdJump {
    if tree.is_quirks() {
        return AncestorIdJump::KeepRoot;
    }
    let (in_main_doc, detached_root) = {
        let inner = tree.borrow_inner();
        let doc = inner.document;
        let is_shadow = inner.shadow_roots.contains_key(&root);
        let in_main = !is_shadow && (root == doc || is_strict_ancestor_inner(&inner, doc, root));
        let is_detached_top = !in_main
            && !is_shadow
            && get_node_inner(&inner, root).is_some_and(|n| n.parent.is_none());
        (in_main, is_detached_top)
    };

    if in_main_doc {
        let found = tree.get_element_by_id(id);
        let inner = tree.borrow_inner();
        let is_dup = inner.dup_ids.contains(id);
        match found {
            None => return AncestorIdJump::Impossible,
            Some(_) if is_dup => return AncestorIdJump::KeepRoot,
            Some(id_node) => {
                if id_node == root {
                    return AncestorIdJump::SameAsRoot;
                }
                if is_strict_ancestor_inner(&inner, root, id_node) {
                    return AncestorIdJump::StrictDescendant(id_node);
                }
                if is_strict_ancestor_inner(&inner, id_node, root) {
                    return AncestorIdJump::StrictAncestor;
                }
                return AncestorIdJump::Impossible;
            }
        }
    }

    if detached_root && tree.get_element_by_id_within(root, id).is_none() {
        return AncestorIdJump::Impossible;
    }

    AncestorIdJump::KeepRoot
}

/// Advance to the next node after `node` in pre-order under `root`, optionally
/// descending into `node.first_child` when `descend` is `true`.
#[inline]
fn next_preorder_node(
    inner: &DomTreeInner,
    root: NodeId,
    node: &Node,
    descend: bool,
    steps: &mut usize,
    max_steps: usize,
) -> Option<NodeId> {
    if descend && let Some(fc) = node.first_child {
        return Some(fc);
    }
    if let Some(ns) = node.next_sibling {
        return Some(ns);
    }
    let mut p_opt = node.parent;
    loop {
        *steps += 1;
        if *steps > max_steps {
            return None;
        }
        let p = p_opt?;
        if p == root {
            return None;
        }
        let pn = get_node_inner(inner, p)?;
        if let Some(ns) = pn.next_sibling {
            return Some(ns);
        }
        p_opt = pn.parent;
    }
}

/// Stackless pre-order traversal of strict descendants of `root`, returning the
/// first node for which `pred(inner, nid, node)` returns `true`.
#[inline]
fn walk_strict_descendants_first<F>(
    inner: &DomTreeInner,
    root: NodeId,
    mut pred: F,
) -> Option<NodeId>
where
    F: FnMut(&DomTreeInner, NodeId, &Node) -> bool,
{
    let max_steps = inner.nodes.len().saturating_mul(2).saturating_add(16);
    let mut cur = get_node_inner(inner, root)?.first_child?;
    let mut steps = 0usize;
    loop {
        steps += 1;
        if steps > max_steps {
            return None;
        }
        let node = get_node_inner(inner, cur)?;
        if pred(inner, cur, node) {
            return Some(cur);
        }
        cur = next_preorder_node(inner, root, node, true, &mut steps, max_steps)?;
    }
}

/// Stackless pre-order traversal of strict descendants of `root`, collecting
/// every node for which `pred(inner, nid, node)` returns `true`.
#[inline]
fn walk_strict_descendants_all<F>(
    inner: &DomTreeInner,
    root: NodeId,
    results: &mut Vec<NodeId>,
    mut pred: F,
) where
    F: FnMut(&DomTreeInner, NodeId, &Node) -> bool,
{
    let max_steps = inner.nodes.len().saturating_mul(2).saturating_add(16);
    let Some(mut cur) = get_node_inner(inner, root).and_then(|n| n.first_child) else {
        return;
    };
    let mut steps = 0usize;
    loop {
        steps += 1;
        if steps > max_steps {
            return;
        }
        let Some(node) = get_node_inner(inner, cur) else {
            return;
        };
        if pred(inner, cur, node) {
            results.push(cur);
        }
        let Some(next) = next_preorder_node(inner, root, node, true, &mut steps, max_steps) else {
            return;
        };
        cur = next;
    }
}

/// Specialized hot single-compound scan dispatch (avoids generic compound checks
/// inside tight 7,000-node loops for `.class`, `[attr="val"]`, `tag`, and `*`).
fn scan_single_compound_first(
    inner: &DomTreeInner,
    root: NodeId,
    c: &FastCompound<'_>,
) -> Option<NodeId> {
    if c.is_universal() {
        return walk_strict_descendants_first(inner, root, |_, _, n| n.is_element());
    }
    if c.tag_lower.is_none() && c.id.is_none() && c.attr_len == 0 && c.class_len == 1 {
        let want = c.classes[0];
        return walk_strict_descendants_first(inner, root, |_, _, n| {
            let NodeData::Element { attrs, .. } = &n.data else {
                return false;
            };
            node_class_attr(attrs).is_some_and(|v| attr_has_class_cs(v, want))
        });
    }
    if c.tag_lower.is_none()
        && c.id.is_none()
        && c.class_len == 0
        && c.attr_len == 1
        && let Some(ref pred) = c.attrs[0]
        && pred.exact.is_none()
        && let FastAttrOp::Exact {
            val,
            html_ci: false,
        } = pred.op
    {
        let target = &pred.lower;
        return walk_strict_descendants_first(inner, root, |_, _, n| {
            let NodeData::Element { attrs, .. } = &n.data else {
                return false;
            };
            attrs
                .iter()
                .any(|a| a.name.ns.is_empty() && a.name.local == *target && a.value == val)
        });
    }
    walk_strict_descendants_first(inner, root, |_, _, n| matches_compound(n, c))
}

fn scan_single_compound_all(
    inner: &DomTreeInner,
    root: NodeId,
    c: &FastCompound<'_>,
    results: &mut Vec<NodeId>,
) {
    if c.is_universal() {
        walk_strict_descendants_all(inner, root, results, |_, _, n| n.is_element());
        return;
    }
    if c.tag_lower.is_none() && c.id.is_none() && c.attr_len == 0 && c.class_len == 1 {
        let want = c.classes[0];
        walk_strict_descendants_all(inner, root, results, |_, _, n| {
            let NodeData::Element { attrs, .. } = &n.data else {
                return false;
            };
            node_class_attr(attrs).is_some_and(|v| attr_has_class_cs(v, want))
        });
        return;
    }
    if c.tag_lower.is_none()
        && c.id.is_none()
        && c.class_len == 0
        && c.attr_len == 1
        && let Some(ref pred) = c.attrs[0]
        && pred.exact.is_none()
        && let FastAttrOp::Exact {
            val,
            html_ci: false,
        } = pred.op
    {
        let target = &pred.lower;
        walk_strict_descendants_all(inner, root, results, |_, _, n| {
            let NodeData::Element { attrs, .. } = &n.data else {
                return false;
            };
            attrs
                .iter()
                .any(|a| a.name.ns.is_empty() && a.name.local == *target && a.value == val)
        });
        return;
    }
    walk_strict_descendants_all(inner, root, results, |_, _, n| matches_compound(n, c));
}

/// Check if `root` or any element ancestor of `root` (stopping at
/// Document / DocumentFragment / ShadowRoot) matches `a`.
fn root_or_ancestor_matches(inner: &DomTreeInner, root: NodeId, a: &FastCompound<'_>) -> bool {
    let max_steps = inner.nodes.len();
    let mut cur = Some(root);
    let mut steps = 0usize;
    while let Some(id) = cur {
        steps += 1;
        if steps > max_steps {
            break;
        }
        let Some(node) = get_node_inner(inner, id) else {
            break;
        };
        if !node.is_element() {
            break;
        }
        if matches_compound(node, a) {
            return true;
        }
        cur = node.parent;
    }
    false
}

/// Top-down stackless scan for `A B` (first match): skips leaf nodes outside `A`
/// with zero attribute checks; on entering an `A` node, scans its strict
/// descendants for `B` directly without revisiting that subtree.
fn scan_descendant_first(
    inner: &DomTreeInner,
    root: NodeId,
    a: &FastCompound<'_>,
    b: &FastCompound<'_>,
) -> Option<NodeId> {
    if root_or_ancestor_matches(inner, root, a) {
        return scan_single_compound_first(inner, root, b);
    }
    let max_steps = inner.nodes.len().saturating_mul(2).saturating_add(16);
    let mut cur = get_node_inner(inner, root)?.first_child?;
    let mut steps = 0usize;
    loop {
        steps += 1;
        if steps > max_steps {
            return None;
        }
        let node = get_node_inner(inner, cur)?;
        let descend = if node.first_child.is_some() {
            if matches_compound(node, a) {
                if let Some(hit) = scan_single_compound_first(inner, cur, b) {
                    return Some(hit);
                }
                false
            } else {
                true
            }
        } else {
            false
        };
        cur = next_preorder_node(inner, root, node, descend, &mut steps, max_steps)?;
    }
}

/// Top-down stackless scan for `A B` (all matches in exact document order).
fn scan_descendant_all(
    inner: &DomTreeInner,
    root: NodeId,
    a: &FastCompound<'_>,
    b: &FastCompound<'_>,
    results: &mut Vec<NodeId>,
) {
    if root_or_ancestor_matches(inner, root, a) {
        scan_single_compound_all(inner, root, b, results);
        return;
    }
    let max_steps = inner.nodes.len().saturating_mul(2).saturating_add(16);
    let Some(mut cur) = get_node_inner(inner, root).and_then(|n| n.first_child) else {
        return;
    };
    let mut steps = 0usize;
    loop {
        steps += 1;
        if steps > max_steps {
            return;
        }
        let Some(node) = get_node_inner(inner, cur) else {
            return;
        };
        let descend = if node.first_child.is_some() {
            if matches_compound(node, a) {
                scan_single_compound_all(inner, cur, b, results);
                false
            } else {
                true
            }
        } else {
            false
        };
        let Some(next) = next_preorder_node(inner, root, node, descend, &mut steps, max_steps)
        else {
            return;
        };
        cur = next;
    }
}

/// Direct-children-only scan under `parent` for `B` (used by `#id > B` jumps).
fn scan_direct_children_first(
    inner: &DomTreeInner,
    parent: NodeId,
    b: &FastCompound<'_>,
) -> Option<NodeId> {
    let max_nodes = inner.nodes.len();
    let mut cur = get_node_inner(inner, parent)?.first_child;
    let mut steps = 0usize;
    while let Some(cid) = cur {
        steps += 1;
        if steps > max_nodes {
            break;
        }
        let Some(node) = get_node_inner(inner, cid) else {
            break;
        };
        if matches_compound(node, b) {
            return Some(cid);
        }
        cur = node.next_sibling;
    }
    None
}

fn scan_direct_children_all(
    inner: &DomTreeInner,
    parent: NodeId,
    b: &FastCompound<'_>,
    results: &mut Vec<NodeId>,
) {
    let max_nodes = inner.nodes.len();
    let mut cur = get_node_inner(inner, parent).and_then(|n| n.first_child);
    let mut steps = 0usize;
    while let Some(cid) = cur {
        steps += 1;
        if steps > max_nodes {
            break;
        }
        let Some(node) = get_node_inner(inner, cid) else {
            break;
        };
        if matches_compound(node, b) {
            results.push(cid);
        }
        cur = node.next_sibling;
    }
}

/// Fast-path O(1) subject `#id` lookup for single compounds like `div#main` or `#main.active`.
fn try_single_id_first(
    tree: &DomTree,
    root: NodeId,
    c: &FastCompound<'_>,
) -> Option<Option<NodeId>> {
    let id = c.id?;
    if tree.is_quirks() {
        return None;
    }
    let (in_main_doc, detached_root) = {
        let inner = tree.borrow_inner();
        let doc = inner.document;
        let is_shadow = inner.shadow_roots.contains_key(&root);
        let in_main = !is_shadow && (root == doc || is_strict_ancestor_inner(&inner, doc, root));
        let is_detached_top = !in_main
            && !is_shadow
            && get_node_inner(&inner, root).is_some_and(|n| n.parent.is_none());
        (in_main, is_detached_top)
    };
    if in_main_doc {
        let found = tree.get_element_by_id(id);
        let inner = tree.borrow_inner();
        let is_dup = inner.dup_ids.contains(id);
        match found {
            None => return Some(None),
            Some(_) if is_dup => return None,
            Some(nid) => {
                if is_strict_ancestor_inner(&inner, root, nid)
                    && get_node_inner(&inner, nid).is_some_and(|n| matches_compound(n, c))
                {
                    return Some(Some(nid));
                }
                return Some(None);
            }
        }
    }
    if detached_root {
        match tree.get_element_by_id_within(root, id) {
            None => return Some(None),
            Some(nid) if nid != root => {
                let inner = tree.borrow_inner();
                if get_node_inner(&inner, nid).is_some_and(|n| matches_compound(n, c)) {
                    return Some(Some(nid));
                }
            }
            Some(_) => {}
        }
    }
    None
}

fn try_single_id_all(tree: &DomTree, root: NodeId, c: &FastCompound<'_>) -> Option<Vec<NodeId>> {
    let id = c.id?;
    if tree.is_quirks() {
        return None;
    }
    let (in_main_doc, detached_root) = {
        let inner = tree.borrow_inner();
        let doc = inner.document;
        let is_shadow = inner.shadow_roots.contains_key(&root);
        let in_main = !is_shadow && (root == doc || is_strict_ancestor_inner(&inner, doc, root));
        let is_detached_top = !in_main
            && !is_shadow
            && get_node_inner(&inner, root).is_some_and(|n| n.parent.is_none());
        (in_main, is_detached_top)
    };
    if in_main_doc {
        let found = tree.get_element_by_id(id);
        let inner = tree.borrow_inner();
        let is_dup = inner.dup_ids.contains(id);
        match found {
            None => return Some(Vec::new()),
            Some(_) if is_dup => return None,
            Some(nid) => {
                if is_strict_ancestor_inner(&inner, root, nid)
                    && get_node_inner(&inner, nid).is_some_and(|n| matches_compound(n, c))
                {
                    return Some(vec![nid]);
                }
                return Some(Vec::new());
            }
        }
    }
    if detached_root && tree.get_element_by_id_within(root, id).is_none() {
        return Some(Vec::new());
    }
    None
}

pub(super) fn scan_fast_first(tree: &DomTree, root: NodeId, q: &FastQuery<'_>) -> Option<NodeId> {
    match q {
        FastQuery::Single(c) => {
            if let Some(hit) = try_single_id_first(tree, root, c) {
                return hit;
            }
            let inner = tree.borrow_inner();
            scan_single_compound_first(&inner, root, c)
        }
        FastQuery::Descendant(a, b) => {
            let scan_root = if let Some(id) = a.id {
                match resolve_ancestor_id_jump(tree, root, id) {
                    AncestorIdJump::Impossible => return None,
                    AncestorIdJump::StrictDescendant(id_node) => {
                        let inner = tree.borrow_inner();
                        if !get_node_inner(&inner, id_node).is_some_and(|n| matches_compound(n, a))
                        {
                            return None;
                        }
                        return walk_strict_descendants_first(&inner, id_node, |_, _, n| {
                            matches_compound(n, b)
                        });
                    }
                    AncestorIdJump::SameAsRoot | AncestorIdJump::StrictAncestor => {
                        let inner = tree.borrow_inner();
                        if root_or_ancestor_matches(&inner, root, a) {
                            return walk_strict_descendants_first(&inner, root, |_, _, n| {
                                matches_compound(n, b)
                            });
                        }
                        return None;
                    }
                    AncestorIdJump::KeepRoot => root,
                }
            } else {
                root
            };
            let inner = tree.borrow_inner();
            scan_descendant_first(&inner, scan_root, a, b)
        }
        FastQuery::Child(a, b) => {
            if let Some(id) = a.id {
                match resolve_ancestor_id_jump(tree, root, id) {
                    AncestorIdJump::Impossible | AncestorIdJump::StrictAncestor => return None,
                    AncestorIdJump::StrictDescendant(id_node) => {
                        let inner = tree.borrow_inner();
                        if !get_node_inner(&inner, id_node).is_some_and(|n| matches_compound(n, a))
                        {
                            return None;
                        }
                        return scan_direct_children_first(&inner, id_node, b);
                    }
                    AncestorIdJump::SameAsRoot => {
                        let inner = tree.borrow_inner();
                        if !get_node_inner(&inner, root).is_some_and(|n| matches_compound(n, a)) {
                            return None;
                        }
                        return scan_direct_children_first(&inner, root, b);
                    }
                    AncestorIdJump::KeepRoot => {}
                }
            }
            let inner = tree.borrow_inner();
            walk_strict_descendants_first(&inner, root, |inn, _, n| {
                matches_compound(n, b)
                    && n.parent
                        .and_then(|p| get_node_inner(inn, p))
                        .is_some_and(|pn| matches_compound(pn, a))
            })
        }
        FastQuery::Chains(chains) => {
            let scan_root = if chains.len() == 1
                && let Some(id) = chains[0].deepest_ancestor_id()
            {
                match resolve_ancestor_id_jump(tree, root, id) {
                    AncestorIdJump::Impossible => return None,
                    AncestorIdJump::StrictDescendant(id_node) => id_node,
                    AncestorIdJump::SameAsRoot
                    | AncestorIdJump::StrictAncestor
                    | AncestorIdJump::KeepRoot => root,
                }
            } else {
                root
            };
            let inner = tree.borrow_inner();
            walk_strict_descendants_first(&inner, scan_root, |inn, nid, _| {
                chains
                    .iter()
                    .any(|ch| matches_chain_at(inn, nid, ch, ch.parts.len() - 1))
            })
        }
    }
}

pub(super) fn scan_fast_all(tree: &DomTree, root: NodeId, q: &FastQuery<'_>) -> Vec<NodeId> {
    let mut results = Vec::new();
    match q {
        FastQuery::Single(c) => {
            if let Some(hit) = try_single_id_all(tree, root, c) {
                return hit;
            }
            let inner = tree.borrow_inner();
            scan_single_compound_all(&inner, root, c, &mut results);
        }
        FastQuery::Descendant(a, b) => {
            let scan_root = if let Some(id) = a.id {
                match resolve_ancestor_id_jump(tree, root, id) {
                    AncestorIdJump::Impossible => return results,
                    AncestorIdJump::StrictDescendant(id_node) => {
                        let inner = tree.borrow_inner();
                        if !get_node_inner(&inner, id_node).is_some_and(|n| matches_compound(n, a))
                        {
                            return results;
                        }
                        walk_strict_descendants_all(&inner, id_node, &mut results, |_, _, n| {
                            matches_compound(n, b)
                        });
                        return results;
                    }
                    AncestorIdJump::SameAsRoot | AncestorIdJump::StrictAncestor => {
                        let inner = tree.borrow_inner();
                        if root_or_ancestor_matches(&inner, root, a) {
                            walk_strict_descendants_all(&inner, root, &mut results, |_, _, n| {
                                matches_compound(n, b)
                            });
                        }
                        return results;
                    }
                    AncestorIdJump::KeepRoot => root,
                }
            } else {
                root
            };
            let inner = tree.borrow_inner();
            scan_descendant_all(&inner, scan_root, a, b, &mut results);
        }
        FastQuery::Child(a, b) => {
            if let Some(id) = a.id {
                match resolve_ancestor_id_jump(tree, root, id) {
                    AncestorIdJump::Impossible | AncestorIdJump::StrictAncestor => return results,
                    AncestorIdJump::StrictDescendant(id_node) => {
                        let inner = tree.borrow_inner();
                        if get_node_inner(&inner, id_node).is_some_and(|n| matches_compound(n, a)) {
                            scan_direct_children_all(&inner, id_node, b, &mut results);
                        }
                        return results;
                    }
                    AncestorIdJump::SameAsRoot => {
                        let inner = tree.borrow_inner();
                        if get_node_inner(&inner, root).is_some_and(|n| matches_compound(n, a)) {
                            scan_direct_children_all(&inner, root, b, &mut results);
                        }
                        return results;
                    }
                    AncestorIdJump::KeepRoot => {}
                }
            }
            let inner = tree.borrow_inner();
            walk_strict_descendants_all(&inner, root, &mut results, |inn, _, n| {
                matches_compound(n, b)
                    && n.parent
                        .and_then(|p| get_node_inner(inn, p))
                        .is_some_and(|pn| matches_compound(pn, a))
            });
        }
        FastQuery::Chains(chains) => {
            let scan_root = if chains.len() == 1
                && let Some(id) = chains[0].deepest_ancestor_id()
            {
                match resolve_ancestor_id_jump(tree, root, id) {
                    AncestorIdJump::Impossible => return results,
                    AncestorIdJump::StrictDescendant(id_node) => id_node,
                    AncestorIdJump::SameAsRoot
                    | AncestorIdJump::StrictAncestor
                    | AncestorIdJump::KeepRoot => root,
                }
            } else {
                root
            };
            let inner = tree.borrow_inner();
            walk_strict_descendants_all(&inner, scan_root, &mut results, |inn, nid, _| {
                chains
                    .iter()
                    .any(|ch| matches_chain_at(inn, nid, ch, ch.parts.len() - 1))
            });
        }
    }
    results
}

pub(super) fn closest_fast(tree: &DomTree, nid: NodeId, q: &FastQuery<'_>) -> Option<NodeId> {
    let inner = tree.borrow_inner();
    let max_steps = inner.nodes.len();
    let mut cur = Some(nid);
    let mut steps = 0usize;
    while let Some(id) = cur {
        steps += 1;
        if steps > max_steps {
            break;
        }
        let node = get_node_inner(&inner, id)?;
        if matches_fast_query_node(&inner, id, q) {
            return Some(id);
        }
        cur = node.parent;
    }
    None
}
