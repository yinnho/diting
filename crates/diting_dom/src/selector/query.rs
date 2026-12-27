//! querySelector / matches against one tree.
//!
//! A bare `#id` uses the id index. Everything else parses a selector and
//! walks descendants. The parser adapter stays in the parent module.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::Arc;

use diting_selectors::context::QuirksMode;
use diting_selectors::matching::{
    MatchingContext, MatchingForInvalidation, MatchingMode, NeedsSelectorFlags,
};
use diting_selectors::parser::{AncestorHashes, ParseRelative};
use diting_selectors::{Element, SelectorList};

use super::bloom::AncestorBloom;
use super::match_index::RuleBuckets;
use super::rule_compile::{RuleKey, rightmost_key, selector_crosses_shadow};
use super::{DitingSelector, DitingSelectorParser, DomElement};
use crate::tree::{DomTree, NodeId};
use diting_html5ever::ns;

/// Rightmost-compound prefilter key for fast O(1) element rejection in
/// `querySelector*` / `matches` / `closest` before invoking the full selector
/// engine. Conservative by construction (zero false negatives).
enum PrefilterKey {
    Id(String),
    Class(String),
    Tag(String),
    Attr(String),
    Root,
}

impl PrefilterKey {
    #[inline]
    fn matches(
        &self,
        view: Option<&crate::tree::DomReadView<'_>>,
        node: &crate::tree::Node,
        quirks: bool,
    ) -> bool {
        let Some(el) = node.as_element() else {
            return false;
        };
        match self {
            PrefilterKey::Tag(tag_lower) => el.local.as_str().eq_ignore_ascii_case(tag_lower),
            PrefilterKey::Id(id) => node.get_attribute("id").is_some_and(|v| {
                if quirks {
                    v.eq_ignore_ascii_case(id)
                } else {
                    v == id.as_str()
                }
            }),
            PrefilterKey::Class(cls) => node.get_attribute("class").is_some_and(|v| {
                v.split_ascii_whitespace().any(|tok| {
                    if quirks {
                        tok.eq_ignore_ascii_case(cls)
                    } else {
                        tok == cls.as_str()
                    }
                })
            }),
            PrefilterKey::Attr(attr_lower) => node.attrs().is_some_and(|attrs| {
                attrs
                    .iter()
                    .any(|a| a.name.local.as_str().eq_ignore_ascii_case(attr_lower))
            }),
            PrefilterKey::Root => match (node.parent, view) {
                (None, _) => true,
                (Some(p), Some(v)) => v.get(p).is_some_and(|pn| pn.is_document()),
                (Some(_), None) => true,
            },
        }
    }
}

enum QueryPrefilter {
    None,
    /// Single sub-selector: every key in the rightmost compound must match.
    All(Vec<PrefilterKey>),
    /// Disjunction across comma-separated sub-selectors or `:is()`/`:where()`.
    Any(Vec<PrefilterKey>),
}

impl QueryPrefilter {
    fn from_list(list: &SelectorList<DitingSelector>) -> Self {
        let slice = list.slice();
        if slice.is_empty() {
            return Self::None;
        }
        if slice.len() == 1 {
            let sel = &slice[0];
            if selector_crosses_shadow(sel) {
                return Self::None;
            }
            let mut all = Vec::new();
            for comp in sel.iter() {
                match comp {
                    diting_selectors::parser::Component::LocalName(name) => {
                        all.push(PrefilterKey::Tag(name.lower_name.0.as_str().to_string()));
                    }
                    diting_selectors::parser::Component::ID(id) => {
                        all.push(PrefilterKey::Id(id.0.clone()));
                    }
                    diting_selectors::parser::Component::Class(cls) => {
                        all.push(PrefilterKey::Class(cls.0.clone()));
                    }
                    diting_selectors::parser::Component::AttributeInNoNamespaceExists {
                        local_name_lower,
                        ..
                    } => {
                        all.push(PrefilterKey::Attr(local_name_lower.0.as_str().to_string()));
                    }
                    diting_selectors::parser::Component::AttributeInNoNamespace {
                        local_name,
                        ..
                    } => {
                        all.push(PrefilterKey::Attr(
                            local_name.0.as_str().to_ascii_lowercase(),
                        ));
                    }
                    diting_selectors::parser::Component::AttributeOther(attr) => {
                        all.push(PrefilterKey::Attr(
                            attr.local_name_lower.0.as_str().to_string(),
                        ));
                    }
                    diting_selectors::parser::Component::NonTSPseudoClass(
                        super::PseudoClass::Root,
                    ) => {
                        all.push(PrefilterKey::Root);
                    }
                    _ => {}
                }
            }
            if !all.is_empty() {
                // Check cheapest discriminators first: Tag, then Id, then Class, then Attr, then Root.
                all.sort_by_key(|k| match k {
                    PrefilterKey::Tag(_) => 0u8,
                    PrefilterKey::Id(_) => 1,
                    PrefilterKey::Class(_) => 2,
                    PrefilterKey::Attr(_) => 3,
                    PrefilterKey::Root => 4,
                });
                return Self::All(all);
            }
        }
        let mut keys_buf: Vec<BucketKey<'_>> = Vec::new();
        for sel in slice {
            if selector_crosses_shadow(sel) || !collect_selector_bucket_keys(sel, &mut keys_buf, 0)
            {
                return Self::None;
            }
        }
        if keys_buf.is_empty() {
            return Self::None;
        }
        let owned = keys_buf
            .into_iter()
            .map(|k| match k {
                BucketKey::Id(s) => PrefilterKey::Id(s.to_string()),
                BucketKey::Class(s) => PrefilterKey::Class(s.to_string()),
                BucketKey::Tag(s) => PrefilterKey::Tag(s.to_string()),
                BucketKey::Attr(s) => PrefilterKey::Attr(s.into_owned()),
                BucketKey::Root => PrefilterKey::Root,
            })
            .collect();
        Self::Any(owned)
    }

    #[inline]
    fn matches(
        &self,
        view: Option<&crate::tree::DomReadView<'_>>,
        node: &crate::tree::Node,
        quirks: bool,
    ) -> bool {
        match self {
            Self::None => true,
            Self::All(keys) => keys.iter().all(|k| k.matches(view, node, quirks)),
            Self::Any(keys) => keys.iter().any(|k| k.matches(view, node, quirks)),
        }
    }
}

/// Cached compiled selector entry shared across `querySelector*`, `matches`, and
/// `closest` via the thread-local two-generation `SELECTOR_CACHE`.
struct CompiledDomQuery {
    list: Arc<SelectorList<DitingSelector>>,
    prefilter: QueryPrefilter,
    /// Precomputed `AncestorHashes` (NoQuirks) aligned 1:1 with `list.slice()`.
    /// `None` for shadow-crossing sub-selectors (`:host`, `::slotted`, `::part`).
    hashes_no_quirks: Vec<Option<AncestorHashes>>,
    /// True iff at least one sub-selector carries a non-zero ancestor Bloom hash.
    needs_bloom_no_quirks: bool,
}

impl CompiledDomQuery {
    fn from_list(list: SelectorList<DitingSelector>) -> Self {
        let prefilter = QueryPrefilter::from_list(&list);
        let hashes_no_quirks: Vec<Option<AncestorHashes>> = list
            .slice()
            .iter()
            .map(|s| {
                (!selector_crosses_shadow(s)).then(|| AncestorHashes::new(s, QuirksMode::NoQuirks))
            })
            .collect();
        let needs_bloom_no_quirks = hashes_no_quirks
            .iter()
            .any(|h| h.as_ref().is_some_and(|ah| ah.packed_hashes != [0, 0, 0]));
        Self {
            list: Arc::new(list),
            prefilter,
            hashes_no_quirks,
            needs_bloom_no_quirks,
        }
    }

    #[inline]
    fn matches_element(
        &self,
        element: DomElement<'_>,
        context: &mut MatchingContext<'_, DitingSelector>,
        use_bloom: bool,
    ) -> bool {
        if use_bloom {
            self.list
                .slice()
                .iter()
                .zip(self.hashes_no_quirks.iter())
                .any(|(sel, anc)| {
                    diting_selectors::matching::matches_selector(
                        sel,
                        0,
                        anc.as_ref(),
                        element,
                        context,
                    )
                })
        } else {
            diting_selectors::matching::matches_selector_list(&self.list, element, context)
        }
    }
}

/// Two-generation bounded cache for parsed selectors (`querySelector` /
/// `matches` / `closest`). Rotating `active` into `warm` instead of calling
/// `HashMap::clear()` prevents catastrophic 0%-hit-rate thrashing on pages
/// whose distinct selector working set exceeds a single generation cap.
struct SelectorCache {
    active: HashMap<String, Arc<CompiledDomQuery>>,
    warm: HashMap<String, Arc<CompiledDomQuery>>,
}

impl SelectorCache {
    fn new() -> Self {
        Self {
            active: HashMap::with_capacity(64),
            warm: HashMap::new(),
        }
    }

    fn clear_and_shrink(&mut self) {
        self.active.clear();
        self.active.shrink_to_fit();
        self.warm.clear();
        self.warm.shrink_to_fit();
    }

    fn promote_from_warm(&mut self, selector: &str) -> Option<Arc<CompiledDomQuery>> {
        let (k, v) = self.warm.remove_entry(selector)?;
        if self.active.len() >= SELECTOR_CACHE_GEN_CAP {
            std::mem::swap(&mut self.active, &mut self.warm);
            self.active.clear();
        }
        let hit = Arc::clone(&v);
        self.active.insert(k, v);
        Some(hit)
    }

    fn insert(&mut self, selector: String, query: Arc<CompiledDomQuery>) {
        if self.active.len() >= SELECTOR_CACHE_GEN_CAP {
            std::mem::swap(&mut self.active, &mut self.warm);
            self.active.clear();
        }
        self.active.insert(selector, query);
    }

    #[cfg(test)]
    fn contains_key(&self, selector: &str) -> bool {
        self.active.contains_key(selector) || self.warm.contains_key(selector)
    }

    #[cfg(test)]
    fn is_empty(&self) -> bool {
        self.active.is_empty() && self.warm.is_empty()
    }
}

/// Rightmost-compound bucketed selector index for batch single-element rule
/// matching (`DomTree::match_indexed_selectors`), built once per stylesheet
/// key so repeated `getComputedStyle` calls never linearly scan or re-parse
/// thousands of stylesheet selectors.
struct IndexedRule {
    list: SelectorList<DitingSelector>,
    /// Precomputed ancestor bloom hashes per sub-selector (`None` for
    /// shadow-crossing selectors like `:host`, `::slotted`, `::part`).
    hashes: Vec<Option<AncestorHashes>>,
}

struct IndexedSelectorSet {
    rules: Vec<Option<IndexedRule>>,
    buckets: RuleBuckets,
    root_only: Vec<u32>,
    quirks: bool,
}

enum BucketKey<'a> {
    Id(&'a str),
    Class(&'a str),
    Attr(Cow<'a, str>),
    Tag(&'a str),
    Root,
}

fn collect_selector_bucket_keys<'a>(
    selector: &'a diting_selectors::parser::Selector<DitingSelector>,
    out: &mut Vec<BucketKey<'a>>,
    depth: u8,
) -> bool {
    if let Some(rk) = rightmost_key(selector) {
        out.push(match rk {
            RuleKey::Id(s) => BucketKey::Id(s),
            RuleKey::Class(s) => BucketKey::Class(s),
            RuleKey::Attr(s) => BucketKey::Attr(s),
            RuleKey::Tag(s) => BucketKey::Tag(s),
            RuleKey::Root => BucketKey::Root,
        });
        return true;
    }
    let mut is_where_lists: Vec<&'a SelectorList<DitingSelector>> = Vec::new();
    for comp in selector.iter() {
        match comp {
            diting_selectors::parser::Component::NonTSPseudoClass(super::PseudoClass::Root) => {
                out.push(BucketKey::Root);
                return true;
            }
            diting_selectors::parser::Component::Is(list)
            | diting_selectors::parser::Component::Where(list)
                if depth < 2 && !list.slice().is_empty() =>
            {
                is_where_lists.push(list);
            }
            _ => {}
        }
    }
    for list in is_where_lists {
        let mark = out.len();
        let mut all_ok = true;
        for sub in list.slice() {
            if !collect_selector_bucket_keys(sub, out, depth + 1) {
                all_ok = false;
                break;
            }
        }
        if all_ok && out.len() > mark {
            return true;
        }
        out.truncate(mark);
    }
    false
}

impl IndexedSelectorSet {
    fn build(rule_selectors: &[&str], quirks_mode: QuirksMode) -> Self {
        let quirks = quirks_mode == QuirksMode::Quirks;
        let mut rules = Vec::with_capacity(rule_selectors.len());
        let mut buckets = RuleBuckets::default();
        let mut root_only: Vec<u32> = Vec::new();

        for (ri, &sel) in rule_selectors.iter().enumerate() {
            let parsed_list = match parse_selector_uncached(sel) {
                Ok(list) => Some(list),
                Err(_) => match super::selector_pseudo::filter_dom_query_pseudo_elements(sel) {
                    Some(Some(filtered)) => parse_selector_uncached(&filtered).ok(),
                    _ => None,
                },
            };
            let Some(list) = parsed_list else {
                rules.push(None);
                continue;
            };
            let ri_u32 = u32::try_from(ri).expect("indexed selector count exceeds u32::MAX");
            {
                let mut keys_buf: Vec<BucketKey<'_>> = Vec::new();
                let mut all_keyed = !list.slice().is_empty();
                for sub in list.slice() {
                    if !collect_selector_bucket_keys(sub, &mut keys_buf, 0) {
                        all_keyed = false;
                        break;
                    }
                }
                if !all_keyed || keys_buf.is_empty() {
                    buckets.unkeyed.push(ri_u32);
                } else {
                    for key in &keys_buf {
                        match key {
                            BucketKey::Id(id) => buckets.insert_id(id, ri_u32, quirks),
                            BucketKey::Class(class) => buckets.insert_class(class, ri_u32, quirks),
                            BucketKey::Attr(attr) => buckets.insert_attr(attr.as_ref(), ri_u32),
                            BucketKey::Tag(tag) => buckets.insert_tag(tag, ri_u32),
                            BucketKey::Root => {
                                if root_only.last() != Some(&ri_u32) {
                                    root_only.push(ri_u32);
                                }
                            }
                        }
                    }
                }
            }
            let hashes = list
                .slice()
                .iter()
                .map(|s| (!selector_crosses_shadow(s)).then(|| AncestorHashes::new(s, quirks_mode)))
                .collect();
            rules.push(Some(IndexedRule { list, hashes }));
        }

        buckets.compact();
        root_only.shrink_to_fit();
        rules.shrink_to_fit();
        Self {
            rules,
            buckets,
            root_only,
            quirks,
        }
    }
}

type IndexedSelectorCacheEntry = ((u64, usize, bool), Arc<IndexedSelectorSet>);

thread_local! {
    static SELECTOR_CACHE: std::cell::RefCell<SelectorCache> =
        std::cell::RefCell::new(SelectorCache::new());
    static INDEXED_SELECTOR_CACHE: std::cell::RefCell<Vec<IndexedSelectorCacheEntry>> =
        const { std::cell::RefCell::new(Vec::new()) };
}
/// Per-generation cap for `SELECTOR_CACHE` (total up to 2× across active + warm).
const SELECTOR_CACHE_GEN_CAP: usize = 4096;
const SELECTOR_CACHE_MAX_LEN: usize = 4096;
const INDEXED_SELECTOR_CACHE_CAP: usize = 4;
const MAX_SELECTOR_NESTING_DEPTH: usize = 64;

/// Clear the current thread's parsed-selector caches and free their buffers.
pub fn clear_thread_selector_cache() {
    SELECTOR_CACHE.with(|c| {
        c.borrow_mut().clear_and_shrink();
    });
    INDEXED_SELECTOR_CACHE.with(|c| {
        let mut cache = c.borrow_mut();
        cache.clear();
        cache.shrink_to_fit();
    });
}

/// Reject pathologically nested selectors (e.g. `:is(:is(...))` × 4000) before
/// entering `diting_selectors`'s recursive `parse_nested_block` parser so
/// untrusted JS/CSS cannot overflow the native call stack.
pub(super) fn selector_exceeds_depth_limit(selector: &str) -> bool {
    let bytes = selector.as_bytes();
    let mut i = 0usize;
    let mut depth = 0usize;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' {
                i = i.saturating_add(2);
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if b == b'\\' {
            i = i.saturating_add(2);
            continue;
        }
        if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            continue;
        }
        match b {
            b'"' | b'\'' => quote = Some(b),
            b'(' | b'[' => {
                depth += 1;
                if depth > MAX_SELECTOR_NESTING_DEPTH {
                    return true;
                }
            }
            b')' | b']' => {
                depth = depth.saturating_sub(1);
            }
            _ => {}
        }
        i += 1;
    }
    false
}

fn parse_selector_uncached(selector: &str) -> Result<SelectorList<DitingSelector>, String> {
    if selector_exceeds_depth_limit(selector) {
        return Err(format!(
            "Failed to parse selector: nesting depth exceeds {MAX_SELECTOR_NESTING_DEPTH}"
        ));
    }
    // 0.38: ParserInput is gone — Parser::new borrows the &str directly.
    let mut parser = diting_cssparser::Parser::new(selector);
    SelectorList::parse(&DitingSelectorParser, &mut parser, ParseRelative::No)
        .map_err(|e| format!("Failed to parse selector '{}': {:?}", selector, e))
}

fn parse_compiled_query(selector: &str) -> Result<Arc<CompiledDomQuery>, String> {
    enum Lookup {
        Hit(Arc<CompiledDomQuery>),
        WarmHit,
        Miss,
    }
    // Hot path: Arc bump only, no deep clone of the parsed SelectorList.
    if selector.len() <= SELECTOR_CACHE_MAX_LEN {
        let found = SELECTOR_CACHE.with(|c| {
            let cache = c.borrow();
            if let Some(hit) = cache.active.get(selector) {
                Lookup::Hit(Arc::clone(hit))
            } else if cache.warm.contains_key(selector) {
                Lookup::WarmHit
            } else {
                Lookup::Miss
            }
        });
        match found {
            Lookup::Hit(cached) => return Ok(cached),
            Lookup::WarmHit => {
                if let Some(cached) =
                    SELECTOR_CACHE.with(|c| c.borrow_mut().promote_from_warm(selector))
                {
                    return Ok(cached);
                }
            }
            Lookup::Miss => {}
        }
    }
    let cached = Arc::new(CompiledDomQuery::from_list(parse_selector_uncached(
        selector,
    )?));
    if selector.len() <= SELECTOR_CACHE_MAX_LEN {
        SELECTOR_CACHE.with(|c| {
            c.borrow_mut().insert(selector.to_string(), cached.clone());
        });
    }
    Ok(cached)
}

pub(crate) fn parse_selector_arc(
    selector: &str,
) -> Result<Arc<SelectorList<DitingSelector>>, String> {
    Ok(Arc::clone(&parse_compiled_query(selector)?.list))
}

fn parse_dom_query_compiled(selector: &str) -> Result<Option<Arc<CompiledDomQuery>>, String> {
    match parse_compiled_query(selector) {
        Ok(compiled) => Ok(Some(compiled)),
        Err(err) => match super::selector_pseudo::filter_dom_query_pseudo_elements(selector) {
            Some(Some(filtered)) => Ok(Some(parse_compiled_query(&filtered)?)),
            Some(None) => Ok(None),
            None => Err(err),
        },
    }
}

pub fn parse_selector(selector: &str) -> Result<SelectorList<DitingSelector>, String> {
    Ok((*parse_selector_arc(selector)?).clone())
}

/// A parsed rule selector reduced to its specificity — the only fact the
/// cascade asks of a compiled rule today.
pub struct CompiledSelector {
    specificity: u32,
}

impl CompiledSelector {
    pub fn specificity(&self) -> u32 {
        self.specificity
    }
}

impl DomTree {
    /// Parse a single selector once and precompute its specificity — the
    /// only fact the cascade asks of a compiled rule today. Returns `None`
    /// if the selector fails to parse.
    pub fn compile_rule_selector(&self, selector: &str) -> Option<CompiledSelector> {
        let compiled = parse_compiled_query(selector).ok()?;
        Some(CompiledSelector {
            specificity: compiled.list.slice().first()?.specificity(),
        })
    }
}

#[inline]
fn trim_css_ascii_whitespace(s: &str) -> &str {
    s.trim_matches(|c| matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0C'))
}

/// True when `tag` is a bare ASCII type selector token with NO surrounding whitespace.
#[inline]
fn is_simple_ascii_tag(tag: &str) -> bool {
    let Some(first) = tag.as_bytes().first().copied() else {
        return false;
    };
    first.is_ascii_alphabetic()
        && tag
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// True when `selector` is a single bare ASCII type selector (e.g. `div`,
/// `store-button`, `h1`) with no combinators, namespaces, escapes, or pseudos.
fn simple_tag_selector(selector: &str) -> Option<&str> {
    let tag = trim_css_ascii_whitespace(selector);
    is_simple_ascii_tag(tag).then_some(tag)
}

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
fn simple_id_selector(selector: &str) -> Option<&str> {
    let id = trim_css_ascii_whitespace(selector).strip_prefix('#')?;
    is_simple_ascii_ident(id).then_some(id)
}

enum SimpleQuery<'a> {
    Class(&'a str),
    Class2(&'a str, &'a str),
    Tag(&'a str),
    TagClass(&'a str, &'a str),
    TagId(&'a str, &'a str),
    AttrPresent(&'a str),
    TagAttrPresent(&'a str, &'a str),
    Id(&'a str),
}

fn classify_simple_query(selector: &str) -> Option<SimpleQuery<'_>> {
    let s = trim_css_ascii_whitespace(selector);
    if s.is_empty() {
        return None;
    }
    if let Some(cls) = s.strip_prefix('.') {
        if is_simple_ascii_ident(cls) {
            return Some(SimpleQuery::Class(cls));
        }
        if let Some((c1, c2)) = cls.split_once('.') {
            return (is_simple_ascii_ident(c1) && is_simple_ascii_ident(c2))
                .then_some(SimpleQuery::Class2(c1, c2));
        }
        return None;
    }
    if let Some(id) = s.strip_prefix('#') {
        return is_simple_ascii_ident(id).then_some(SimpleQuery::Id(id));
    }
    if let Some(inner) = s.strip_prefix('[').and_then(|t| t.strip_suffix(']')) {
        let attr = trim_css_ascii_whitespace(inner);
        return is_simple_ascii_ident(attr).then_some(SimpleQuery::AttrPresent(attr));
    }
    if let Some((tag, cls)) = s.split_once('.') {
        return (is_simple_ascii_tag(tag) && is_simple_ascii_ident(cls))
            .then_some(SimpleQuery::TagClass(tag, cls));
    }
    if let Some((tag, id)) = s.split_once('#') {
        return (is_simple_ascii_tag(tag) && is_simple_ascii_ident(id))
            .then_some(SimpleQuery::TagId(tag, id));
    }
    if let Some((tag, rest)) = s.split_once('[')
        && let Some(inner) = rest.strip_suffix(']')
    {
        let attr = trim_css_ascii_whitespace(inner);
        return (is_simple_ascii_tag(tag) && is_simple_ascii_ident(attr))
            .then_some(SimpleQuery::TagAttrPresent(tag, attr));
    }
    simple_tag_selector(s).map(SimpleQuery::Tag)
}

#[inline]
fn node_has_class_token(node: &crate::tree::Node, class_name: &str) -> bool {
    node.get_attribute("class")
        .is_some_and(|val| val.split_ascii_whitespace().any(|tok| tok == class_name))
}

#[inline]
fn node_matches_tag(el: &diting_html5ever::QualName, tag: &str) -> bool {
    if el.ns == ns!(html) {
        el.local.as_str().eq_ignore_ascii_case(tag)
    } else {
        el.local.as_str() == tag
    }
}

#[inline]
fn node_has_attr_present(
    node: &crate::tree::Node,
    el: &diting_html5ever::QualName,
    attr: &str,
) -> bool {
    node.attrs().is_some_and(|attrs| {
        if el.ns == ns!(html) {
            attrs
                .iter()
                .any(|a| a.name.ns.is_empty() && a.name.local.as_str().eq_ignore_ascii_case(attr))
        } else {
            attrs
                .iter()
                .any(|a| a.name.ns.is_empty() && a.name.local.as_str() == attr)
        }
    })
}

#[inline]
fn matches_simple_query(node: &crate::tree::Node, q: &SimpleQuery<'_>) -> bool {
    let Some(el) = node.as_element() else {
        return false;
    };
    match q {
        SimpleQuery::Class(cls) => node_has_class_token(node, cls),
        SimpleQuery::Class2(c1, c2) => node.get_attribute("class").is_some_and(|val| {
            let mut has1 = false;
            let mut has2 = false;
            for tok in val.split_ascii_whitespace() {
                if tok == *c1 {
                    has1 = true;
                }
                if tok == *c2 {
                    has2 = true;
                }
                if has1 && has2 {
                    return true;
                }
            }
            false
        }),
        SimpleQuery::Id(id) => node.get_attribute("id") == Some(*id),
        SimpleQuery::Tag(tag) => node_matches_tag(el, tag),
        SimpleQuery::TagClass(tag, cls) => {
            node_matches_tag(el, tag) && node_has_class_token(node, cls)
        }
        SimpleQuery::TagId(tag, id) => {
            node_matches_tag(el, tag) && node.get_attribute("id") == Some(*id)
        }
        SimpleQuery::AttrPresent(attr) => node_has_attr_present(node, el, attr),
        SimpleQuery::TagAttrPresent(tag, attr) => {
            node_matches_tag(el, tag) && node_has_attr_present(node, el, attr)
        }
    }
}

fn scan_simple_first(tree: &DomTree, root: NodeId, q: &SimpleQuery<'_>) -> Option<NodeId> {
    let view = tree.read_view();
    let max_nodes = view.node_slot_count();
    let mut stack = Vec::new();
    let root_node = view.get(root)?;
    let mut child = root_node.last_child;
    let mut ksteps = 0usize;
    while let Some(cid) = child {
        ksteps += 1;
        if ksteps > max_nodes {
            break;
        }
        stack.push(cid);
        child = view.get(cid).and_then(|c| c.prev_sibling);
    }
    let mut steps = 0usize;
    while let Some(cur) = stack.pop() {
        steps += 1;
        if steps > max_nodes {
            break;
        }
        let Some(node) = view.get(cur) else {
            continue;
        };
        if matches_simple_query(node, q) {
            return Some(cur);
        }
        let mut c = node.last_child;
        let mut csteps = 0usize;
        while let Some(cid) = c {
            csteps += 1;
            if csteps > max_nodes {
                break;
            }
            stack.push(cid);
            c = view.get(cid).and_then(|cn| cn.prev_sibling);
        }
    }
    None
}

fn scan_simple_all(tree: &DomTree, root: NodeId, q: &SimpleQuery<'_>) -> Vec<NodeId> {
    let view = tree.read_view();
    let max_nodes = view.node_slot_count();
    let mut results = Vec::new();
    let mut stack = Vec::new();
    let Some(root_node) = view.get(root) else {
        return results;
    };
    let mut child = root_node.last_child;
    let mut ksteps = 0usize;
    while let Some(cid) = child {
        ksteps += 1;
        if ksteps > max_nodes {
            break;
        }
        stack.push(cid);
        child = view.get(cid).and_then(|c| c.prev_sibling);
    }
    let mut steps = 0usize;
    while let Some(cur) = stack.pop() {
        steps += 1;
        if steps > max_nodes {
            break;
        }
        let Some(node) = view.get(cur) else {
            continue;
        };
        if matches_simple_query(node, q) {
            results.push(cur);
        }
        let mut c = node.last_child;
        let mut csteps = 0usize;
        while let Some(cid) = c {
            csteps += 1;
            if csteps > max_nodes {
                break;
            }
            stack.push(cid);
            c = view.get(cid).and_then(|cn| cn.prev_sibling);
        }
    }
    results
}

impl DomTree {
    pub fn query_selector(&self, selector: &str) -> Result<Option<NodeId>, String> {
        self.query_selector_from(self.document(), selector)
    }

    pub fn query_selector_all(&self, selector: &str) -> Result<Vec<NodeId>, String> {
        self.query_selector_all_from(self.document(), selector)
    }

    pub fn query_selector_from(
        &self,
        root: NodeId,
        selector: &str,
    ) -> Result<Option<NodeId>, String> {
        // Fast path: a bare "#id" selector resolves through the id index in O(1)
        // for both connected main-document queries and detached/iframe subtrees.
        // In quirks mode `#id` matches ASCII-case-insensitively, so skip too.
        if !self.is_quirks() {
            if let Some(id) = simple_id_selector(selector) {
                if root == self.document() || self.ancestors(root).contains(&self.document()) {
                    match self.get_element_by_id(id) {
                        // querySelector matches strict descendants of root only, so the
                        // indexed element must have root among its ancestors.
                        Some(nid) if self.ancestors(nid).contains(&root) => return Ok(Some(nid)),
                        // No element in the main document has this id: cannot match.
                        None => return Ok(None),
                        // Indexed (first) element is not under a scoped root; a later
                        // duplicate could still be a descendant, so fall through to scan.
                        Some(_) => {}
                    }
                } else {
                    return Ok(self.get_descendant_by_id_within(root, id));
                }
            }
            if !self.is_xml_document()
                && let Some(q) = classify_simple_query(selector)
            {
                return Ok(scan_simple_first(self, root, &q));
            }
        }
        let Some(compiled) = parse_dom_query_compiled(selector)? else {
            return Ok(None);
        };
        Ok(self.scan_compiled_first(root, &compiled))
    }

    fn scan_compiled_first(&self, root: NodeId, compiled: &CompiledDomQuery) -> Option<NodeId> {
        let quirks_mode = self.selector_quirks_mode();
        let quirks = quirks_mode == QuirksMode::Quirks;
        let use_bloom = !quirks && compiled.needs_bloom_no_quirks;
        let view = self.read_view();
        let max_nodes = view.node_slot_count();
        let root_node = view.get(root)?;
        let scope_opaque = root_node
            .is_element()
            .then(|| DomElement::new(self, root).opaque());
        let host_el = view.shadow_host(root).map(|hid| DomElement::new(self, hid));

        let mut anc_bloom = if use_bloom {
            let mut b = AncestorBloom::new();
            let seed = if root_node.is_element() {
                Some(root)
            } else {
                None
            };
            b.seed_from_view(&view, seed);
            Some(b)
        } else {
            None
        };
        let mut caches = diting_selectors::context::SelectorCaches::default();
        let mut stack: Vec<Option<NodeId>> = Vec::with_capacity(64);
        let mut child = root_node.last_child;
        let mut ksteps = 0usize;
        while let Some(cid) = child {
            ksteps += 1;
            if ksteps > max_nodes {
                break;
            }
            stack.push(Some(cid));
            child = view.get(cid).and_then(|c| c.prev_sibling);
        }
        let mut steps = 0usize;
        while let Some(entry) = stack.pop() {
            let Some(cur) = entry else {
                if let Some(bloom) = anc_bloom.as_mut() {
                    bloom.pop_with_view(&view);
                }
                continue;
            };
            steps += 1;
            if steps > max_nodes {
                break;
            }
            let Some(node) = view.get(cur) else {
                continue;
            };
            if node.is_element() && compiled.prefilter.matches(Some(&view), node, quirks) {
                let mut context = MatchingContext::new(
                    MatchingMode::Normal,
                    anc_bloom.as_ref().map(AncestorBloom::filter),
                    &mut caches,
                    quirks_mode,
                    NeedsSelectorFlags::No,
                    MatchingForInvalidation::No,
                );
                context.scope_element = scope_opaque;
                let element = DomElement::new(self, cur);
                let matched = if host_el.is_some() {
                    context.with_shadow_host(host_el, |ctx| {
                        compiled.matches_element(element, ctx, use_bloom)
                    })
                } else {
                    compiled.matches_element(element, &mut context, use_bloom)
                };
                if matched {
                    return Some(cur);
                }
            }
            if node.last_child.is_some() {
                if let Some(bloom) = anc_bloom.as_mut()
                    && node.is_element()
                {
                    stack.push(None);
                    bloom.push_node(cur, node);
                }
                let mut c = node.last_child;
                let mut csteps = 0usize;
                while let Some(cid) = c {
                    csteps += 1;
                    if csteps > max_nodes {
                        break;
                    }
                    stack.push(Some(cid));
                    c = view.get(cid).and_then(|cn| cn.prev_sibling);
                }
            }
        }
        None
    }

    fn scan_compiled_all(&self, root: NodeId, compiled: &CompiledDomQuery) -> Vec<NodeId> {
        let quirks_mode = self.selector_quirks_mode();
        let quirks = quirks_mode == QuirksMode::Quirks;
        let use_bloom = !quirks && compiled.needs_bloom_no_quirks;
        let view = self.read_view();
        let max_nodes = view.node_slot_count();
        let mut results = Vec::new();
        let Some(root_node) = view.get(root) else {
            return results;
        };
        let scope_opaque = root_node
            .is_element()
            .then(|| DomElement::new(self, root).opaque());
        let host_el = view.shadow_host(root).map(|hid| DomElement::new(self, hid));

        let mut anc_bloom = if use_bloom {
            let mut b = AncestorBloom::new();
            let seed = if root_node.is_element() {
                Some(root)
            } else {
                None
            };
            b.seed_from_view(&view, seed);
            Some(b)
        } else {
            None
        };
        let mut caches = diting_selectors::context::SelectorCaches::default();
        let mut stack: Vec<Option<NodeId>> = Vec::with_capacity(64);
        let mut child = root_node.last_child;
        let mut ksteps = 0usize;
        while let Some(cid) = child {
            ksteps += 1;
            if ksteps > max_nodes {
                break;
            }
            stack.push(Some(cid));
            child = view.get(cid).and_then(|c| c.prev_sibling);
        }
        let mut steps = 0usize;
        while let Some(entry) = stack.pop() {
            let Some(cur) = entry else {
                if let Some(bloom) = anc_bloom.as_mut() {
                    bloom.pop_with_view(&view);
                }
                continue;
            };
            steps += 1;
            if steps > max_nodes {
                break;
            }
            let Some(node) = view.get(cur) else {
                continue;
            };
            if node.is_element() && compiled.prefilter.matches(Some(&view), node, quirks) {
                let mut context = MatchingContext::new(
                    MatchingMode::Normal,
                    anc_bloom.as_ref().map(AncestorBloom::filter),
                    &mut caches,
                    quirks_mode,
                    NeedsSelectorFlags::No,
                    MatchingForInvalidation::No,
                );
                context.scope_element = scope_opaque;
                let element = DomElement::new(self, cur);
                let matched = if host_el.is_some() {
                    context.with_shadow_host(host_el, |ctx| {
                        compiled.matches_element(element, ctx, use_bloom)
                    })
                } else {
                    compiled.matches_element(element, &mut context, use_bloom)
                };
                if matched {
                    results.push(cur);
                }
            }
            if node.last_child.is_some() {
                if let Some(bloom) = anc_bloom.as_mut()
                    && node.is_element()
                {
                    stack.push(None);
                    bloom.push_node(cur, node);
                }
                let mut c = node.last_child;
                let mut csteps = 0usize;
                while let Some(cid) = c {
                    csteps += 1;
                    if csteps > max_nodes {
                        break;
                    }
                    stack.push(Some(cid));
                    c = view.get(cid).and_then(|cn| cn.prev_sibling);
                }
            }
        }
        results
    }

    // Map the document's quirks flag onto the selector crate's QuirksMode. In
    // quirks mode the crate matches class/id selectors ASCII-case-insensitively.
    pub(super) fn selector_quirks_mode(&self) -> QuirksMode {
        if self.is_quirks() {
            QuirksMode::Quirks
        } else {
            QuirksMode::NoQuirks
        }
    }

    pub fn query_selector_all_from(
        &self,
        root: NodeId,
        selector: &str,
    ) -> Result<Vec<NodeId>, String> {
        if !self.is_quirks() {
            if let Some(id) = simple_id_selector(selector) {
                if root == self.document() || self.ancestors(root).contains(&self.document()) {
                    match self.get_element_by_id(id) {
                        None => return Ok(Vec::new()),
                        Some(nid) => {
                            let is_dup = self.borrow_inner().dup_ids.contains(id);
                            if !is_dup {
                                if root == self.document() || self.ancestors(nid).contains(&root) {
                                    return Ok(vec![nid]);
                                }
                                return Ok(Vec::new());
                            }
                        }
                    }
                } else if self.get_element_by_id_within(root, id).is_none() {
                    return Ok(Vec::new());
                }
            }
            if !self.is_xml_document()
                && let Some(q) = classify_simple_query(selector)
            {
                return Ok(scan_simple_all(self, root, &q));
            }
        }
        let Some(compiled) = parse_dom_query_compiled(selector)? else {
            return Ok(Vec::new());
        };
        Ok(self.scan_compiled_all(root, &compiled))
    }

    /// Test one element as the selector subject, including when it is
    /// detached from the document (query_selector only walks the tree, so a
    /// detached subject was untestable before this entry point).
    pub fn matches_selector(&self, nid: NodeId, selector: &str) -> Result<bool, String> {
        if !self.is_xml_document() {
            if !self.is_quirks()
                && let Some(q) = classify_simple_query(selector)
            {
                return Ok(self
                    .with_node(nid, |node| matches_simple_query(node, &q))
                    .unwrap_or(false));
            }
            if let Some(tag) = simple_tag_selector(selector) {
                return Ok(self
                    .with_node(nid, |node| {
                        node.as_element()
                            .is_some_and(|name| node_matches_tag(name, tag))
                    })
                    .unwrap_or(false));
            }
        }
        if !self
            .with_node(nid, |node| node.is_element())
            .unwrap_or(false)
        {
            return Ok(false);
        }
        let Some(compiled) = parse_dom_query_compiled(selector)? else {
            return Ok(false);
        };
        let quirks_mode = self.selector_quirks_mode();
        let quirks = quirks_mode == QuirksMode::Quirks;
        let prefilter_ok = self
            .with_node(nid, |n| compiled.prefilter.matches(None, n, quirks))
            .unwrap_or(false);
        if !prefilter_ok {
            return Ok(false);
        }
        let mut caches = diting_selectors::context::SelectorCaches::default();
        let mut context = MatchingContext::new(
            MatchingMode::Normal,
            None,
            &mut caches,
            quirks_mode,
            NeedsSelectorFlags::No,
            MatchingForInvalidation::No,
        );
        // Element.matches() scopes `:scope` to the element being tested —
        // `el.matches(':scope')` is true and is the idiom libraries use to
        // feature-detect :scope support.
        context.scope_element = Some(DomElement::new(self, nid).opaque());
        Ok(diting_selectors::matching::matches_selector_list(
            &compiled.list,
            DomElement::new(self, nid),
            &mut context,
        ))
    }

    /// Match one element against an indexed stylesheet rule list keyed by
    /// `(cache_key, rule_count, quirks_mode)`, returning matching rule indices
    /// in strictly ascending order.
    ///
    /// Semantically equivalent to filtering `(0..rule_count)` by
    /// `should_test(i) && self.matches_selector(nid, selectors[i]).unwrap_or(false)`,
    /// while compiling and bucketing selectors by rightmost compound key ONCE
    /// per `(cache_key, rule_count, quirks_mode)` and probing only the
    /// element's plausible buckets.
    pub fn match_indexed_selectors<'a, F, P>(
        &self,
        nid: NodeId,
        cache_key: u64,
        rule_count: usize,
        build_selectors: F,
        mut should_test: P,
    ) -> Vec<usize>
    where
        F: FnOnce() -> Vec<&'a str>,
        P: FnMut(usize) -> bool,
    {
        if rule_count == 0 {
            return Vec::new();
        }
        let quirks_mode = self.selector_quirks_mode();
        let quirks = quirks_mode == QuirksMode::Quirks;
        let idx_key = (cache_key, rule_count, quirks);
        let cached_idx = INDEXED_SELECTOR_CACHE.with(|c| {
            let cache = c.borrow();
            cache
                .iter()
                .find(|(k, _)| *k == idx_key)
                .map(|(_, v)| Arc::clone(v))
        });
        let index = match cached_idx {
            Some(idx) => idx,
            None => {
                let selectors = build_selectors();
                let built = Arc::new(IndexedSelectorSet::build(&selectors, quirks_mode));
                INDEXED_SELECTOR_CACHE.with(|c| {
                    let mut cache = c.borrow_mut();
                    if let Some(pos) = cache.iter().position(|(k, _)| *k == idx_key) {
                        cache.remove(pos);
                    } else if cache.len() >= INDEXED_SELECTOR_CACHE_CAP {
                        cache.remove(0);
                    }
                    cache.push((idx_key, Arc::clone(&built)));
                });
                built
            }
        };

        let mut candidates: Vec<usize> = Vec::new();
        let mut need_sort = false;
        let raw_parent = self.with_node(nid, |n| {
            let name = n.as_element()?;
            need_sort = index.buckets.probe_element(
                n,
                name.local.as_str(),
                index.quirks,
                false,
                &mut candidates,
            );
            Some(n.parent)
        });
        let Some(Some(raw_parent)) = raw_parent else {
            return Vec::new();
        };
        if !index.root_only.is_empty()
            && raw_parent.is_some_and(|p| self.with_node(p, |pn| pn.is_document()).unwrap_or(false))
        {
            if !need_sort
                && let Some(&last) = candidates.last()
                && (index.root_only[0] as usize) <= last
            {
                need_sort = true;
            }
            candidates.extend(index.root_only.iter().map(|&r| r as usize));
        }
        if candidates.is_empty() {
            return Vec::new();
        }
        if need_sort {
            candidates.sort_unstable();
            candidates.dedup();
        }
        candidates.retain(|&ri| should_test(ri));
        if candidates.is_empty() {
            return Vec::new();
        }

        let mut caches = diting_selectors::context::SelectorCaches::default();
        let anc_bloom = if candidates.len() >= 6 {
            let parent_elem =
                raw_parent.filter(|&p| self.with_node(p, |pn| pn.is_element()).unwrap_or(false));
            let mut bloom = AncestorBloom::new();
            bloom.sync_to_parent(self, parent_elem);
            Some(bloom)
        } else {
            None
        };
        let use_bloom = anc_bloom.is_some();
        let element = DomElement::new(self, nid);
        let mut context = MatchingContext::new(
            MatchingMode::Normal,
            anc_bloom.as_ref().map(|b| b.filter()),
            &mut caches,
            quirks_mode,
            NeedsSelectorFlags::No,
            MatchingForInvalidation::No,
        );
        context.scope_element = Some(element.opaque());

        let mut matched = Vec::new();
        for ri in candidates {
            let Some(rule) = index.rules.get(ri).and_then(|r| r.as_ref()) else {
                continue;
            };
            let hit = if use_bloom {
                rule.list
                    .slice()
                    .iter()
                    .zip(rule.hashes.iter())
                    .any(|(sel, anc)| {
                        diting_selectors::matching::matches_selector(
                            sel,
                            0,
                            anc.as_ref(),
                            element,
                            &mut context,
                        )
                    })
            } else {
                diting_selectors::matching::matches_selector_list(&rule.list, element, &mut context)
            };
            if hit {
                matched.push(ri);
            }
        }
        matched
    }

    /// Element.closest(): the subject-or-ancestor selector walk with the
    /// selector parsed once. `:scope` stays bound to the closest() receiver
    /// while the candidate walk climbs — the per-candidate binding a
    /// matches()-per-hop emulation produces is observably wrong inside
    /// `:has()` (`el.closest(':has(> :scope)')` must find the receiver's
    /// parent chain).
    pub fn closest_selector(&self, nid: NodeId, selector: &str) -> Result<Option<NodeId>, String> {
        if !self.is_quirks()
            && !self.is_xml_document()
            && let Some(q) = classify_simple_query(selector)
        {
            let view = self.read_view();
            let max_steps = view.node_slot_count();
            let mut cur = Some(nid);
            let mut steps = 0usize;
            while let Some(id) = cur {
                steps += 1;
                if steps > max_steps {
                    break;
                }
                let Some(node) = view.get(id) else {
                    return Ok(None);
                };
                if matches_simple_query(node, &q) {
                    return Ok(Some(id));
                }
                cur = node.parent;
            }
            return Ok(None);
        }
        let Some(compiled) = parse_dom_query_compiled(selector)? else {
            return Ok(None);
        };
        let quirks_mode = self.selector_quirks_mode();
        let quirks = quirks_mode == QuirksMode::Quirks;
        let view = self.read_view();
        let max_steps = view.node_slot_count();
        let mut caches = diting_selectors::context::SelectorCaches::default();
        let mut context = MatchingContext::new(
            MatchingMode::Normal,
            None,
            &mut caches,
            quirks_mode,
            NeedsSelectorFlags::No,
            MatchingForInvalidation::No,
        );
        if view.get(nid).is_some_and(crate::tree::Node::is_element) {
            context.scope_element = Some(DomElement::new(self, nid).opaque());
        }
        let mut cur = Some(nid);
        let mut steps = 0usize;
        while let Some(id) = cur {
            steps += 1;
            if steps > max_steps {
                break;
            }
            let Some(node) = view.get(id) else {
                return Ok(None);
            };
            if node.is_element() && compiled.prefilter.matches(Some(&view), node, quirks) {
                let element = DomElement::new(self, id);
                if diting_selectors::matching::matches_selector_list(
                    &compiled.list,
                    element,
                    &mut context,
                ) {
                    return Ok(Some(id));
                }
            }
            cur = node.parent;
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clear_thread_selector_cache_empties_current_thread_cache() {
        let _ = parse_selector_arc("div > p.cached-selector").expect("selector parses");
        let populated = SELECTOR_CACHE.with(|c| c.borrow().contains_key("div > p.cached-selector"));
        assert!(populated);

        clear_thread_selector_cache();
        let empty = SELECTOR_CACHE.with(|c| c.borrow().is_empty());
        assert!(empty);

        // Subsequent parses still succeed and repopulate the cache.
        let _ = parse_selector_arc("div > p.cached-selector").expect("selector re-parses");
        let repopulated =
            SELECTOR_CACHE.with(|c| c.borrow().contains_key("div > p.cached-selector"));
        assert!(repopulated);
    }

    #[test]
    fn selector_cache_two_generation_retains_warm_entries_past_gen_cap() {
        clear_thread_selector_cache();
        let sentinel = "div.gen-sentinel > span";
        let first_arc = parse_selector_arc(sentinel).expect("sentinel parses");
        // Fill past one full generation cap so `active` rotates into `warm`.
        for i in 0..=SELECTOR_CACHE_GEN_CAP {
            let sel = format!(".gen-fill-{i}");
            let _ = parse_selector_arc(&sel).expect("filler parses");
        }
        // Sentinel must still be cached in `warm` and return the exact same Arc
        // upon promotion back to `active`.
        let second_arc = parse_selector_arc(sentinel).expect("sentinel warm hit");
        assert!(
            Arc::ptr_eq(&first_arc, &second_arc),
            "two-generation selector cache must retain entries across generation boundary"
        );
        clear_thread_selector_cache();
    }

    #[test]
    fn match_indexed_selectors_agrees_with_matches_selector_across_features() {
        clear_thread_selector_cache();
        let html = r#"<!doctype html><html class="root-cls"><head></head><body>
            <div id="wrap" data-mode="dark" class="box Primary">
                <span class="item a" data-k="1">x</span>
                <p id="p1" class="item b">y</p>
                <svg viewBox="0 0 10 10"><linearGradient id="lg1"></linearGradient></svg>
            </div>
            <span id="det" class="item a">d</span>
        </body></html>"#;
        let dom = crate::parse_html(html);
        let det = dom.get_element_by_id("det").unwrap();
        dom.detach(det);
        let selectors = [
            "div",
            "#wrap",
            ".box",
            ".missing",
            "[data-mode=\"dark\"]",
            ":root",
            ":root.root-cls",
            ":where(.a, .b)",
            ":is(span, p)",
            ":is(.a, *)",
            "div > span.a",
            "#wrap p#p1",
            ":not(.missing)",
            ".item::before",
            ".item::after, span.a",
            ":scope",
            ":scope.box",
            "linearGradient",
            "lineargradient",
            "div[invalid",
        ];
        let mut nodes = dom.descendants(dom.document());
        nodes.push(det);

        let key = 0x1234_5678_9abc_def0;
        for &nid in &nodes {
            if !dom.with_node(nid, |n| n.is_element()).unwrap_or(false) {
                continue;
            }
            let expected: Vec<usize> = selectors
                .iter()
                .enumerate()
                .filter_map(|(i, sel)| dom.matches_selector(nid, sel).unwrap_or(false).then_some(i))
                .collect();
            let got = dom.match_indexed_selectors(
                nid,
                key,
                selectors.len(),
                || selectors.to_vec(),
                |_| true,
            );
            assert_eq!(got, expected, "mismatch for node {:?}", nid);

            // Verify `should_test` filter skips even-indexed rules identically.
            let expected_odd: Vec<usize> = expected.into_iter().filter(|i| i % 2 == 1).collect();
            let got_odd = dom.match_indexed_selectors(
                nid,
                key,
                selectors.len(),
                || panic!("cache must hit on second probe"),
                |i| i % 2 == 1,
            );
            assert_eq!(
                got_odd, expected_odd,
                "filtered mismatch for node {:?}",
                nid
            );
        }

        // Quirks mode ASCII-case-insensitive class/id matching.
        let quirks_dom = crate::parse_html(
            "<html><body><div id='MainBox' class='PrimaryBtn'></div></body></html>",
        );
        let div = quirks_dom.query_selector("div").unwrap().unwrap();
        let q_sels = ["#mainbox", ".primarybtn", "#MAINBOX", ".PRIMARYBTN"];
        let q_expected: Vec<usize> = q_sels
            .iter()
            .enumerate()
            .filter_map(|(i, s)| {
                quirks_dom
                    .matches_selector(div, s)
                    .unwrap_or(false)
                    .then_some(i)
            })
            .collect();
        let q_got = quirks_dom.match_indexed_selectors(
            div,
            key + 1,
            q_sels.len(),
            || q_sels.to_vec(),
            |_| true,
        );
        assert_eq!(q_got, q_expected);
        assert_eq!(q_got, vec![0, 1, 2, 3]);
        clear_thread_selector_cache();
    }

    #[test]
    fn descendant_combinator_not_misclassified_as_simple_compound() {
        assert!(classify_simple_query("body #descendant-div1").is_none());
        assert!(classify_simple_query("div .child").is_none());
        assert!(classify_simple_query("body [nonce]").is_none());
        assert!(classify_simple_query("div#descendant-div1").is_some());
        assert!(classify_simple_query("div.child").is_some());
        assert!(classify_simple_query("script[nonce]").is_some());

        let dom = crate::parse_html(
            "<!doctype html><body><div id='wrap'><div id='descendant-div1' class='child'></div><script nonce='abc' id='s1'></script></div></body>",
        );
        let d1 = dom.query_selector("body #descendant-div1").unwrap();
        assert!(d1.is_some());
        assert_eq!(dom.query_selector("div #descendant-div1").unwrap(), d1);
        assert!(
            dom.matches_selector(d1.unwrap(), "body #descendant-div1")
                .unwrap()
        );
        assert!(
            dom.matches_selector(d1.unwrap(), "div #descendant-div1")
                .unwrap()
        );
        assert_eq!(dom.query_selector("div .child").unwrap(), d1);
        let s1 = dom.query_selector("body [nonce]").unwrap();
        assert_eq!(s1, dom.query_selector("#s1").unwrap());
    }
}
