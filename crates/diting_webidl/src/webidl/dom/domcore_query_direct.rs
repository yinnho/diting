//! Specialized zero-branch direct `DomReadView` stack-DFS walkers,
//! single-borrow hit metadata + template wrapping, zero-allocation epoch-keyed
//! `querySelector` cache, and zero-boxing `ParentNode.querySelector*` entry
//! points split out of `domcore_query_fast.rs`.

use std::cell::RefCell;
use std::mem::MaybeUninit;
use std::sync::OnceLock;

use diting_dom::diting_html5ever::{LocalName, local_name, ns};
use diting_dom::{DomReadView, DomTree, NodeData, NodeId};
use v8::{FunctionCallbackArguments, Local, ReturnValue};

use super::cache::{
    QsaHits, QueryAccelCaches, find_class_val_hoisted, walk_elem_raw_all_i32, walk_elem_raw_first,
    walk_pair_all_i32, walk_pair_first,
};
use super::{
    CSS_WS_MASK, DirectAtom, DirectSel, fnv1a_64, is_ascii_case_insensitive_html_attr,
    matches_direct_attr_parts, matches_prepared_atom, matches_two_class_parts, static_local_name,
    try_matches_selector_fast, try_query_selector_all_i32_with_accel,
    try_query_selector_with_accel,
};
use crate::dom_wrapper::{
    DOM_BRAND_DOCUMENT, DOM_BRAND_ELEMENT, DOM_BRAND_FRAGMENT, DOM_BRAND_HTML,
    DOM_BRAND_SHADOW_ROOT, HTML_TAG_FORM, HTML_TAG_SCRIPT, HTML_TAG_SELECT,
    alloc_dom_node_from_template, dom_brand_with_tag, dom_node_nid_and_brand_fast,
    has_child_iframes, known_html_tag_id, resolve_fast_wrap_template, v8_str_ascii_fast,
    with_fast_dom_tree, with_fast_realm, wrapper_get_fast, wrapper_insert_strong,
    wrapper_insert_weak,
};
use crate::webidl::fetch::blob_form::call_method;
use crate::webidl::svg::svg_values::svg_throw_type;

/// Compact match metadata extracted inside the single `with_fast_dom_tree`
/// query borrow so callers can skip `parser_script_filter` on non-`<script>`
/// hits and wrap fresh HTML nodes without a second `DomTree` borrow or
/// `global` / `top_g` lookup.
#[derive(Clone, Copy)]
pub(crate) struct QueryHit {
    pub(crate) nid: i32,
    pub(crate) is_script: bool,
    pub(crate) fast_html_tag_id: u8,
    pub(crate) in_main_doc: bool,
    pub(crate) root_nid: i32,
}

// ============================================================================
// Zero-allocation single-epoch `querySelector` cache (owned by DomWrapperTable)
// ============================================================================

const QSEL_CACHE_SLOTS: usize = 8;
const QSEL_MAX_KEY_LEN: usize = 64;

#[derive(Clone, Copy)]
struct QuerySelCacheEntry {
    root_raw: u32,
    hash: u64,
    sel_len: u8,
    sel_buf: [u8; QSEL_MAX_KEY_LEN],
    hit: Option<QueryHit>,
}

impl QuerySelCacheEntry {
    const EMPTY: Self = Self {
        root_raw: 0,
        hash: 0,
        sel_len: 0,
        sel_buf: [0; QSEL_MAX_KEY_LEN],
        hit: None,
    };
}

/// 8-slot single-epoch cache for pure fast `querySelector` hits/misses (never
/// stores pseudo-classes, XML docs, or invalid selectors), plus the unified
/// `QueryAccelCaches` (`QsaEpochCache` + `ClassEpochIndex`) so V8 realms never
/// pay `_tlv_get_addr` TLS overhead.
pub(crate) struct QuerySelEpochCache {
    tree_id: u64,
    epoch: u64,
    qxml: u8,
    len: u8,
    next_evict: u8,
    entries: [QuerySelCacheEntry; QSEL_CACHE_SLOTS],
    accel: QueryAccelCaches,
}

impl QuerySelEpochCache {
    pub(crate) const fn new() -> Self {
        Self {
            tree_id: 0,
            epoch: u64::MAX,
            qxml: 0,
            len: 0,
            next_evict: 0,
            entries: [QuerySelCacheEntry::EMPTY; QSEL_CACHE_SLOTS],
            accel: QueryAccelCaches::new(),
        }
    }

    #[inline]
    fn lookup(
        &self,
        tree_id: u64,
        epoch: u64,
        qxml: u8,
        root_raw: u32,
        hash: u64,
        sel: &[u8],
    ) -> Option<Option<QueryHit>> {
        if self.epoch != epoch || self.tree_id != tree_id || self.qxml != qxml {
            return None;
        }
        let n = self.len as usize;
        let slen = sel.len() as u8;
        for e in &self.entries[..n] {
            if e.hash == hash
                && e.root_raw == root_raw
                && e.sel_len == slen
                && &e.sel_buf[..sel.len()] == sel
            {
                return Some(e.hit);
            }
        }
        None
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn store(
        &mut self,
        tree_id: u64,
        epoch: u64,
        qxml: u8,
        root_raw: u32,
        hash: u64,
        sel: &[u8],
        hit: Option<QueryHit>,
    ) {
        if self.epoch != epoch || self.tree_id != tree_id || self.qxml != qxml {
            self.tree_id = tree_id;
            self.epoch = epoch;
            self.qxml = qxml;
            self.len = 0;
            self.next_evict = 0;
        }
        let slot = if (self.len as usize) < QSEL_CACHE_SLOTS {
            let s = self.len as usize;
            self.len += 1;
            s
        } else {
            let s = self.next_evict as usize;
            self.next_evict = ((s + 1) & (QSEL_CACHE_SLOTS - 1)) as u8;
            s
        };
        let e = &mut self.entries[slot];
        e.root_raw = root_raw;
        e.hash = hash;
        e.sel_len = sel.len() as u8;
        e.sel_buf[..sel.len()].copy_from_slice(sel);
        e.hit = hit;
    }
}

// ============================================================================
// TLS 16-entry LocalName atom cache for custom elements & non-static attrs
// ============================================================================

const ATOM_CACHE_CAP: usize = 16;

struct AtomCacheEntry {
    hash: u64,
    key: String,
    atom: LocalName,
}

thread_local! {
    static LOCAL_ATOM_CACHE: RefCell<Vec<AtomCacheEntry>> =
        RefCell::new(Vec::with_capacity(ATOM_CACHE_CAP));
}

#[cold]
#[inline(never)]
fn intern_local_name_tls(s: &str) -> LocalName {
    let hash = fnv1a_64(s.as_bytes());
    LOCAL_ATOM_CACHE.with(|cell| {
        if let Ok(mut entries) = cell.try_borrow_mut() {
            if let Some(pos) = entries.iter().position(|e| e.hash == hash && e.key == s) {
                if pos > 0 {
                    entries[..=pos].rotate_right(1);
                }
                return entries[0].atom.clone();
            }
            let atom = LocalName::from(s);
            if entries.len() >= ATOM_CACHE_CAP {
                entries.pop();
            }
            entries.insert(
                0,
                AtomCacheEntry {
                    hash,
                    key: s.to_string(),
                    atom: atom.clone(),
                },
            );
            atom
        } else {
            LocalName::from(s)
        }
    })
}

static ATOM_DATA_ID: OnceLock<LocalName> = OnceLock::new();
static ATOM_DATA_TESTID: OnceLock<LocalName> = OnceLock::new();

/// Resolve a lowercase HTML/SVG/custom-element tag or attribute name to a
/// `LocalName` atom: zero-TLS static table first, `OnceLock` for hot `data-*`
/// attrs (`data-id`, `data-testid`), and 16-slot MRU TLS cache for others.
#[inline(always)]
pub(super) fn intern_local_name_fast(s: &str) -> LocalName {
    if let Some(a) = static_local_name(s) {
        return a;
    }
    if s == "data-id" {
        return ATOM_DATA_ID
            .get_or_init(|| LocalName::from("data-id"))
            .clone();
    }
    if s == "data-testid" {
        return ATOM_DATA_TESTID
            .get_or_init(|| LocalName::from("data-testid"))
            .clone();
    }
    intern_local_name_tls(s)
}

// ============================================================================
// Inline word-stride byte equality + hoisted `ClassMatcher` (zero `memcmp`)
// ============================================================================

/// Zero-call inline byte equality (avoids `bl _memcmp` caller-save register
/// spills in hot DOM walker loops).
///
/// # Safety
/// Both `a` and `b` must be valid for reads of `len` bytes.
#[inline(always)]
pub(super) unsafe fn eq_bytes_inline(mut a: *const u8, mut b: *const u8, mut len: usize) -> bool {
    unsafe {
        if len <= 16 {
            if len >= 8 {
                return a.cast::<u64>().read_unaligned() == b.cast::<u64>().read_unaligned()
                    && a.add(len - 8).cast::<u64>().read_unaligned()
                        == b.add(len - 8).cast::<u64>().read_unaligned();
            }
            if len >= 4 {
                return a.cast::<u32>().read_unaligned() == b.cast::<u32>().read_unaligned()
                    && a.add(len - 4).cast::<u32>().read_unaligned()
                        == b.add(len - 4).cast::<u32>().read_unaligned();
            }
            if len >= 2 {
                return a.cast::<u16>().read_unaligned() == b.cast::<u16>().read_unaligned()
                    && *a.add(len - 1) == *b.add(len - 1);
            }
            return len == 0 || *a == *b;
        }
        while len >= 8 {
            if a.cast::<u64>().read_unaligned() != b.cast::<u64>().read_unaligned() {
                return false;
            }
            a = a.add(8);
            b = b.add(8);
            len -= 8;
        }
        if len > 0 {
            a = a.add(len).sub(8);
            b = b.add(len).sub(8);
            return a.cast::<u64>().read_unaligned() == b.cast::<u64>().read_unaligned();
        }
        true
    }
}

/// Pre-extracted class token matcher kept in registers across an entire DOM
/// traversal, with `limit = clen - wlen` early exit on non-matching tokens and
/// inline word-stride equality (zero `memcmp` spills).
#[derive(Clone, Copy)]
pub(super) struct ClassMatcher<'a> {
    ptr: *const u8,
    len: usize,
    first: u8,
    last: u8,
    _marker: std::marker::PhantomData<&'a [u8]>,
}

impl<'a> ClassMatcher<'a> {
    #[inline(always)]
    pub(super) fn new(want: &'a str) -> Self {
        let wb = want.as_bytes();
        let len = wb.len();
        let (first, last) = if len > 0 {
            (wb[0], wb[len - 1])
        } else {
            (0, 0)
        };
        Self {
            ptr: wb.as_ptr(),
            len,
            first,
            last,
            _marker: std::marker::PhantomData,
        }
    }

    #[inline(always)]
    pub(super) fn matches(&self, class_val: &str) -> bool {
        let wlen = self.len;
        let cb = class_val.as_bytes();
        let clen = cb.len();
        if clen < wlen || wlen == 0 {
            return false;
        }
        let ptr = cb.as_ptr();
        let first = self.first;
        let last = self.last;
        // SAFETY: Every pointer load below is bounded by `clen` / `wlen`.
        unsafe {
            if clen == wlen {
                return eq_bytes_inline(ptr, self.ptr, wlen);
            }
            let limit = clen - wlen;
            let mut i = 0usize;
            loop {
                let mut b = *ptr.add(i);
                while b <= b' ' && ((CSS_WS_MASK >> b) & 1) != 0 {
                    i += 1;
                    if i > limit {
                        return false;
                    }
                    b = *ptr.add(i);
                }
                let end = i + wlen;
                if b == first
                    && *ptr.add(end - 1) == last
                    && (end == clen || {
                        let next = *ptr.add(end);
                        next <= b' ' && ((CSS_WS_MASK >> next) & 1) != 0
                    })
                    && eq_bytes_inline(ptr.add(i), self.ptr, wlen)
                {
                    return true;
                }
                // Any subsequent match requires a whitespace byte strictly
                // before `limit = clen - wlen` so at least `wlen` bytes remain.
                i += 1;
                // SWAR 8-byte skip over printable ASCII non-space bytes (0x21..=0x7F).
                while i + 8 <= limit {
                    let w = ptr.add(i).cast::<u64>().read_unaligned();
                    let m = (w | w.wrapping_sub(0x2121_2121_2121_2121)) & 0x8080_8080_8080_8080;
                    if m == 0 {
                        i += 8;
                        continue;
                    }
                    #[cfg(target_endian = "little")]
                    {
                        i += (m.trailing_zeros() >> 3) as usize;
                    }
                    break;
                }
                loop {
                    if i >= limit {
                        return false;
                    }
                    let nb = *ptr.add(i);
                    if nb <= b' ' && ((CSS_WS_MASK >> nb) & 1) != 0 {
                        i += 1;
                        if i > limit {
                            return false;
                        }
                        break;
                    }
                    i += 1;
                }
            }
        }
    }
}

#[inline(always)]
pub(crate) fn has_class_token(class_val: &str, want: &str) -> bool {
    ClassMatcher::new(want).matches(class_val)
}

#[inline]
fn resolve_root_meta(rv: &DomReadView<'_>, dom: &DomTree, root: NodeId) -> (bool, i32) {
    let doc_id = dom.document();
    if root == doc_id {
        return (true, doc_id.raw() as i32);
    }
    let has_shadow = rv.has_shadow_roots();
    let has_tmpl = rv.has_template_hosts();
    let mut cur = root;
    for _ in 0..100_000 {
        if cur == doc_id {
            return (true, doc_id.raw() as i32);
        }
        if let Some(p) = rv.get(cur).and_then(|n| n.parent) {
            cur = p;
            continue;
        }
        if has_shadow && let Some(host) = rv.shadow_host(cur) {
            cur = host;
            continue;
        }
        if has_tmpl && let Some(thost) = rv.template_host(cur) {
            cur = thost;
            continue;
        }
        break;
    }
    (cur == doc_id, cur.raw() as i32)
}

#[inline]
fn build_query_hit(dom: &DomTree, root: NodeId, hit_id: NodeId) -> QueryHit {
    let rv = dom.read_view();
    let mut is_script = false;
    let mut fast_html_tag_id = 0u8;
    if let Some(node) = rv.get(hit_id)
        && let NodeData::Element { name, .. } = &node.data
    {
        is_script = name.local == local_name!("script");
        if name.ns == ns!(html) && name.prefix.is_none() {
            let tid = known_html_tag_id(name.local.as_str());
            if tid != 0 && tid != HTML_TAG_FORM && tid != HTML_TAG_SELECT && tid != HTML_TAG_SCRIPT
            {
                fast_html_tag_id = tid;
            }
        }
    }
    let (in_main_doc, root_nid) = if fast_html_tag_id != 0 {
        resolve_root_meta(&rv, dom, root)
    } else {
        (false, -1)
    };
    QueryHit {
        nid: hit_id.raw() as i32,
        is_script,
        fast_html_tag_id,
        in_main_doc,
        root_nid,
    }
}

// ============================================================================
// Tight `[NodeId; 64]` sibling-stack DFS walkers (zero parent unwind)
// ============================================================================

#[cold]
#[inline(never)]
fn push_spill(spill: &mut Vec<NodeId>, id: NodeId) {
    spill.push(id);
}

#[cold]
#[inline(never)]
fn push_spill_depth(spill: &mut Vec<(NodeId, u16)>, entry: (NodeId, u16)) {
    spill.push(entry);
}

macro_rules! step_stack_dfs {
    ($node:expr, $cur:expr, $stack:expr, $sp:expr, $spill:expr, $can_descend:expr, $on_done:expr) => {{
        if $can_descend
            && let Some(fc) = $node.first_child
            && fc != $cur
        {
            if let Some(ns) = $node.next_sibling
                && ns != $cur
            {
                if $sp < 64 {
                    $stack[$sp] = ns;
                    $sp += 1;
                } else {
                    push_spill(&mut $spill, ns);
                }
            }
            $cur = fc;
            continue;
        }
        if let Some(ns) = $node.next_sibling
            && ns != $cur
        {
            $cur = ns;
            continue;
        }
        if !$spill.is_empty() {
            $cur = $spill.pop().unwrap();
        } else if $sp > 0 {
            $sp -= 1;
            $cur = $stack[$sp];
        } else {
            $on_done
        }
    }};
}

/// Stack-DFS preorder first-match element walker over strict descendants of `root`.
#[inline]
pub(super) fn walk_elements_stack_first(
    rv: &DomReadView<'_>,
    root: NodeId,
    mut pred: impl FnMut(&diting_dom::tree::Node) -> bool,
) -> Option<NodeId> {
    let mut cur = rv.get(root)?.first_child?;
    let mut stack = [NodeId::new(0); 64];
    let mut sp = 0usize;
    let mut spill: Vec<NodeId> = Vec::new();
    loop {
        let node = rv.get(cur)?;
        let can_descend = if matches!(node.data, NodeData::Element { .. }) {
            if pred(node) {
                return Some(cur);
            }
            true
        } else {
            matches!(node.data, NodeData::Document | NodeData::DocumentFragment)
        };
        step_stack_dfs!(node, cur, stack, sp, spill, can_descend, return None);
    }
}

/// Top-down depth-tagged sibling-stack preorder scan for direct-child pairs
/// `anc > child` (zero parent-unwind `rv.get(parent)` fetches).
pub(super) fn walk_child_pair_stack(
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
    let mut depth: u16 = 1;
    let mut stack = [(NodeId::new(0), 0u16); 64];
    let mut sp = 0usize;
    let mut spill: Vec<(NodeId, u16)> = Vec::new();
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
            if let Some(fc) = node.first_child
                && fc != cur
            {
                if depth < 64 {
                    if match_anc(node) {
                        anc_mask |= 1u64 << depth;
                    } else {
                        anc_mask &= !(1u64 << depth);
                    }
                }
                if let Some(ns) = node.next_sibling
                    && ns != cur
                {
                    if sp < 64 {
                        stack[sp] = (ns, depth);
                        sp += 1;
                    } else {
                        push_spill_depth(&mut spill, (ns, depth));
                    }
                }
                cur = fc;
                depth = depth.saturating_add(1);
                continue;
            }
        } else if matches!(node.data, NodeData::Document | NodeData::DocumentFragment)
            && let Some(fc) = node.first_child
            && fc != cur
        {
            if depth < 64 {
                anc_mask &= !(1u64 << depth);
            }
            if let Some(ns) = node.next_sibling
                && ns != cur
            {
                if sp < 64 {
                    stack[sp] = (ns, depth);
                    sp += 1;
                } else {
                    push_spill_depth(&mut spill, (ns, depth));
                }
            }
            cur = fc;
            depth = depth.saturating_add(1);
            continue;
        }
        if let Some(ns) = node.next_sibling
            && ns != cur
        {
            cur = ns;
            continue;
        }
        if !spill.is_empty() {
            let (n, d) = spill.pop().unwrap();
            cur = n;
            depth = d;
        } else if sp > 0 {
            sp -= 1;
            let (n, d) = stack[sp];
            cur = n;
            depth = d;
        } else {
            return;
        }
    }
}

/// Top-down leaf-skipping depth-tagged sibling-stack preorder scan for 2-part
/// descendant chains `anc_pred desc_pred` (zero parent-unwind fetches).
pub(super) fn walk_descendant_pair_stack(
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
        let Some(mut cur) = rv.get(root).and_then(|n| n.first_child) else {
            return;
        };
        let mut stack = [NodeId::new(0); 64];
        let mut sp = 0usize;
        let mut spill: Vec<NodeId> = Vec::new();
        loop {
            let Some(node) = rv.get(cur) else { return };
            let can_descend = if matches!(node.data, NodeData::Element { .. }) {
                if match_desc(node) && on_match(cur) {
                    return;
                }
                true
            } else {
                matches!(node.data, NodeData::Document | NodeData::DocumentFragment)
            };
            step_stack_dfs!(node, cur, stack, sp, spill, can_descend, return);
        }
    }
    let Some(mut cur) = rv.get(root).and_then(|n| n.first_child) else {
        return;
    };
    let mut depth: u16 = 1;
    let mut matched_depth: u16 = 0;
    let mut stack = [(NodeId::new(0), 0u16); 64];
    let mut sp = 0usize;
    let mut spill: Vec<(NodeId, u16)> = Vec::new();
    loop {
        let Some(node) = rv.get(cur) else { return };
        let can_descend = if matches!(node.data, NodeData::Element { .. }) {
            if matched_depth > 0 {
                if match_desc(node) && on_match(cur) {
                    return;
                }
            } else if node.first_child.is_some() && match_anc(node) {
                matched_depth = depth;
            }
            true
        } else {
            matches!(node.data, NodeData::Document | NodeData::DocumentFragment)
        };
        if can_descend
            && let Some(fc) = node.first_child
            && fc != cur
        {
            if let Some(ns) = node.next_sibling
                && ns != cur
            {
                if sp < 64 {
                    stack[sp] = (ns, depth);
                    sp += 1;
                } else {
                    push_spill_depth(&mut spill, (ns, depth));
                }
            }
            cur = fc;
            depth = depth.saturating_add(1);
            continue;
        }
        if matched_depth == depth {
            matched_depth = 0;
        }
        if let Some(ns) = node.next_sibling
            && ns != cur
        {
            cur = ns;
            continue;
        }
        if !spill.is_empty() {
            let (n, d) = spill.pop().unwrap();
            cur = n;
            depth = d;
            if matched_depth >= depth {
                matched_depth = 0;
            }
        } else if sp > 0 {
            sp -= 1;
            let (n, d) = stack[sp];
            cur = n;
            depth = d;
            if matched_depth >= depth {
                matched_depth = 0;
            }
        } else {
            return;
        }
    }
}

#[inline]
pub(super) fn exec_direct_first(
    rv: &DomReadView<'_>,
    root: NodeId,
    direct_sel: DirectSel<'_>,
) -> Option<NodeId> {
    let (class_atom, empty_ns) = (local_name!("class"), ns!());
    match direct_sel {
        DirectSel::AnyElem => walk_elem_raw_first(rv, root, |_, _, _, _| true),
        DirectSel::Atom(DirectAtom::Class(cls)) => {
            let m = ClassMatcher::new(cls);
            walk_elem_raw_first(rv, root, |_, _, _, attrs| {
                find_class_val_hoisted(attrs, &class_atom, &empty_ns)
                    .is_some_and(|cv| m.matches(cv))
            })
        }
        DirectSel::Atom(DirectAtom::Tag(tag)) => {
            if let Some(ta) = static_local_name(tag) {
                walk_elem_raw_first(rv, root, |_, _, name, _| name.local == ta)
            } else {
                let tb = tag.as_bytes();
                walk_elem_raw_first(rv, root, |_, _, name, _| {
                    name.local.as_str().as_bytes() == tb
                })
            }
        }
        DirectSel::Atom(DirectAtom::TagClass(tag, cls)) => {
            let m = ClassMatcher::new(cls);
            if let Some(ta) = static_local_name(tag) {
                walk_elem_raw_first(rv, root, |_, _, name, attrs| {
                    name.local == ta
                        && find_class_val_hoisted(attrs, &class_atom, &empty_ns)
                            .is_some_and(|cv| m.matches(cv))
                })
            } else {
                let tb = tag.as_bytes();
                walk_elem_raw_first(rv, root, |_, _, name, attrs| {
                    name.local.as_str().as_bytes() == tb
                        && find_class_val_hoisted(attrs, &class_atom, &empty_ns)
                            .is_some_and(|cv| m.matches(cv))
                })
            }
        }
        DirectSel::TwoClass(tag, c1, c2) => {
            let (tag_a, m1, m2) = (
                tag.map(intern_local_name_fast),
                ClassMatcher::new(c1),
                ClassMatcher::new(c2),
            );
            walk_elem_raw_first(rv, root, |_, _, name, attrs| {
                matches_two_class_parts(name, attrs, &tag_a, &m1, &m2)
            })
        }
        DirectSel::Attr(tag, cls, attr, val_opt) => {
            let exact = val_opt.map(|v| (v, is_ascii_case_insensitive_html_attr(attr)));
            let (tag_a, cm, attr_a) = (
                tag.map(intern_local_name_fast),
                cls.map(ClassMatcher::new),
                intern_local_name_fast(attr),
            );
            walk_elem_raw_first(rv, root, |_, _, name, attrs| {
                matches_direct_attr_parts(name, attrs, &tag_a, cm.as_ref(), &attr_a, exact)
            })
        }
        DirectSel::Pair(anc, child, is_child) => {
            let (ap, cp) = (anc.prepare(), child.prepare());
            walk_pair_first(
                rv,
                root,
                is_child,
                |n| matches_prepared_atom(n, &ap),
                |n| matches_prepared_atom(n, &cp),
            )
        }
        DirectSel::BareId(_) => None,
    }
}

#[inline]
pub(super) fn exec_direct_all_i32(
    rv: &DomReadView<'_>,
    root: NodeId,
    direct_sel: DirectSel<'_>,
    out: &mut QsaHits,
) -> (bool, usize) {
    let (class_atom, empty_ns) = (local_name!("class"), ns!());
    match direct_sel {
        DirectSel::AnyElem => walk_elem_raw_all_i32::<true>(rv, root, |_, _, _, _| true, out),
        DirectSel::Atom(DirectAtom::Class(cls)) => {
            let m = ClassMatcher::new(cls);
            walk_elem_raw_all_i32::<true>(
                rv,
                root,
                |_, _, _, attrs| {
                    find_class_val_hoisted(attrs, &class_atom, &empty_ns)
                        .is_some_and(|cv| m.matches(cv))
                },
                out,
            )
        }
        DirectSel::Atom(DirectAtom::Tag(tag)) => {
            let is_scr = tag == "script";
            let (_, visited) = if let Some(ta) = static_local_name(tag) {
                walk_elem_raw_all_i32::<false>(rv, root, |_, _, name, _| name.local == ta, out)
            } else {
                let tb = tag.as_bytes();
                walk_elem_raw_all_i32::<false>(
                    rv,
                    root,
                    |_, _, name, _| name.local.as_str().as_bytes() == tb,
                    out,
                )
            };
            (is_scr && !out.is_empty(), visited)
        }
        DirectSel::Atom(DirectAtom::TagClass(tag, cls)) => {
            let is_scr = tag == "script";
            let m = ClassMatcher::new(cls);
            let (_, visited) = if let Some(ta) = static_local_name(tag) {
                walk_elem_raw_all_i32::<false>(
                    rv,
                    root,
                    |_, _, name, attrs| {
                        name.local == ta
                            && find_class_val_hoisted(attrs, &class_atom, &empty_ns)
                                .is_some_and(|cv| m.matches(cv))
                    },
                    out,
                )
            } else {
                let tb = tag.as_bytes();
                walk_elem_raw_all_i32::<false>(
                    rv,
                    root,
                    |_, _, name, attrs| {
                        name.local.as_str().as_bytes() == tb
                            && find_class_val_hoisted(attrs, &class_atom, &empty_ns)
                                .is_some_and(|cv| m.matches(cv))
                    },
                    out,
                )
            };
            (is_scr && !out.is_empty(), visited)
        }
        DirectSel::TwoClass(tag, c1, c2) => {
            let (tag_a, m1, m2) = (
                tag.map(intern_local_name_fast),
                ClassMatcher::new(c1),
                ClassMatcher::new(c2),
            );
            if let Some(t) = tag {
                let (_, v) = walk_elem_raw_all_i32::<false>(
                    rv,
                    root,
                    |_, _, name, attrs| matches_two_class_parts(name, attrs, &tag_a, &m1, &m2),
                    out,
                );
                (t == "script" && !out.is_empty(), v)
            } else {
                walk_elem_raw_all_i32::<true>(
                    rv,
                    root,
                    |_, _, name, attrs| matches_two_class_parts(name, attrs, &tag_a, &m1, &m2),
                    out,
                )
            }
        }
        DirectSel::Attr(tag, cls, attr, val_opt) => {
            let exact = val_opt.map(|v| (v, is_ascii_case_insensitive_html_attr(attr)));
            let (tag_a, cm, attr_a) = (
                tag.map(intern_local_name_fast),
                cls.map(ClassMatcher::new),
                intern_local_name_fast(attr),
            );
            if let Some(t) = tag {
                let (_, v) = walk_elem_raw_all_i32::<false>(
                    rv,
                    root,
                    |_, _, name, attrs| {
                        matches_direct_attr_parts(name, attrs, &tag_a, cm.as_ref(), &attr_a, exact)
                    },
                    out,
                );
                (t == "script" && !out.is_empty(), v)
            } else {
                walk_elem_raw_all_i32::<true>(
                    rv,
                    root,
                    |_, _, name, attrs| {
                        matches_direct_attr_parts(name, attrs, &tag_a, cm.as_ref(), &attr_a, exact)
                    },
                    out,
                )
            }
        }
        DirectSel::Pair(anc, child, is_child) => {
            let check_scr = matches!(
                child,
                DirectAtom::Class(_)
                    | DirectAtom::Tag("script")
                    | DirectAtom::TagClass("script", _)
            );
            let (ap, cp) = (anc.prepare(), child.prepare());
            let any_scr = walk_pair_all_i32(
                rv,
                root,
                is_child,
                |n| matches_prepared_atom(n, &ap),
                |n| matches_prepared_atom(n, &cp),
                check_scr,
                out,
            );
            (any_scr, 0)
        }
        DirectSel::BareId(_) => (false, 0),
    }
}

/// Single-borrow `querySelector` returning compact wrap & script-filter
/// metadata with an 8-slot single-epoch hit/miss cache + zero-TLS
/// `ClassEpochIndex` on `DomWrapperTable`. Supports both element/fragment roots
/// (`root_i32 >= 0`) and main-document queries (`root_i32 < 0` -> `dom.document()`).
#[inline]
pub(crate) fn query_selector_hit_in_scope(
    scope: &v8::PinScope<'_, '_>,
    root_i32: i32,
    sel: &str,
) -> Option<Result<Option<QueryHit>, String>> {
    if let Some(res) = with_fast_realm(scope, |st| {
        let dom = st.dom_tree.borrow().clone()?;
        let root = if root_i32 < 0 {
            dom.document()
        } else {
            NodeId::new(root_i32 as u32)
        };
        if st.dom_wrappers.borrow().query_sel_cache.is_none() {
            st.dom_wrappers.borrow_mut().query_sel_cache =
                Some(Box::new(RefCell::new(QuerySelEpochCache::new())));
        }
        let dw = st.dom_wrappers.borrow();
        let mut cache = dw.query_sel_cache.as_deref()?.borrow_mut();
        let sel_bytes = sel.as_bytes();
        let cacheable = sel_bytes.len() <= QSEL_MAX_KEY_LEN && !sel_bytes.contains(&b':');
        let (tree_id, epoch, qxml, hash) = if cacheable {
            let tid = dom.tree_id();
            let ep = dom.mutation_epoch();
            let qx = u8::from(dom.is_quirks()) | (u8::from(dom.is_xml_document()) << 1);
            let h = fnv1a_64(sel_bytes);
            if (qx & 2) == 0
                && let Some(hit_opt) = cache.lookup(tid, ep, qx, root.raw(), h, sel_bytes)
            {
                return Some(Ok(hit_opt));
            }
            (tid, ep, qx, h)
        } else {
            (0, 0, 2, 0)
        };
        if let Some(hit_opt) =
            try_query_selector_with_accel(&dom, root, sel, Some(&mut cache.accel))
        {
            let hit = hit_opt.map(|id| build_query_hit(&dom, root, id));
            if cacheable && (qxml & 2) == 0 {
                cache.store(tree_id, epoch, qxml, root.raw(), hash, sel_bytes, hit);
            }
            return Some(Ok(hit));
        }
        drop(cache);
        drop(dw);
        Some(
            dom.query_selector_from(root, sel)
                .map(|opt| opt.map(|id| build_query_hit(&dom, root, id)))
                .map_err(|e| e.to_string()),
        )
    })
    .flatten()
    {
        return Some(res);
    }
    crate::dom_direct::with_dom_tree_ref(scope, |h| {
        let root = if root_i32 < 0 {
            h.0.document()
        } else {
            NodeId::new(root_i32 as u32)
        };
        h.0.query_selector_from(root, sel)
            .map(|opt| opt.map(|id| build_query_hit(h.0, root, id)))
            .map_err(|e| e.to_string())
    })
}

#[inline]
fn finish_fallback_qsa(dom: &DomTree, ids: Vec<NodeId>) -> (QsaHits, bool) {
    if ids.is_empty() {
        return (QsaHits::new(), false);
    }
    let rv = dom.read_view();
    let script_atom = local_name!("script");
    let nodes = rv.raw_nodes_slice();
    let mut any_script = false;
    let mut out = QsaHits::new();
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
    (out, any_script)
}

#[inline]
fn query_selector_all_hits_small_in_scope(
    scope: &v8::PinScope<'_, '_>,
    root_i32: i32,
    sel: &str,
) -> Option<Result<(QsaHits, bool), String>> {
    if let Some(res) = with_fast_realm(scope, |st| {
        let dom = st.dom_tree.borrow().clone()?;
        let root = if root_i32 < 0 {
            dom.document()
        } else {
            NodeId::new(root_i32 as u32)
        };
        if st.dom_wrappers.borrow().query_sel_cache.is_none() {
            st.dom_wrappers.borrow_mut().query_sel_cache =
                Some(Box::new(RefCell::new(QuerySelEpochCache::new())));
        }
        let dw = st.dom_wrappers.borrow();
        let mut cache = dw.query_sel_cache.as_deref()?.borrow_mut();
        if let Some(res) =
            try_query_selector_all_i32_with_accel(&dom, root, sel, Some(&mut cache.accel))
        {
            return Some(Ok(res));
        }
        drop(cache);
        drop(dw);
        Some(
            dom.query_selector_all_from(root, sel)
                .map(|ids| finish_fallback_qsa(&dom, ids))
                .map_err(|e| e.to_string()),
        )
    })
    .flatten()
    {
        return Some(res);
    }
    crate::dom_direct::with_dom_tree_ref(scope, |h| {
        let root = if root_i32 < 0 {
            h.0.document()
        } else {
            NodeId::new(root_i32 as u32)
        };
        h.0.query_selector_all_from(root, sel)
            .map(|ids| finish_fallback_qsa(h.0, ids))
            .map_err(|e| e.to_string())
    })
}

/// Single-borrow zero-TLS `querySelectorAll` returning `(ids, any_script)`.
/// Supports both element/fragment roots (`root_i32 >= 0`) and main-document
/// queries (`root_i32 < 0` -> `dom.document()`).
#[inline]
pub(crate) fn query_selector_all_hits_in_scope(
    scope: &v8::PinScope<'_, '_>,
    root_i32: i32,
    sel: &str,
) -> Option<Result<(Vec<i32>, bool), String>> {
    query_selector_all_hits_small_in_scope(scope, root_i32, sel)
        .map(|r| r.map(|(hits, any_scr)| (hits.into_vec(), any_scr)))
}

/// Wrap a matched `QueryHit` without touching `global` / `top_g` or re-borrowing
/// `DomTree` when the node is already cached or matches a warm HTML template.
#[inline]
pub(crate) fn wrap_query_hit_fast<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    hit: QueryHit,
) -> Local<'s, v8::Value> {
    if hit.nid < 0 {
        return v8::null(scope).into();
    }
    if let Some(obj) = wrapper_get_fast(scope, hit.nid) {
        return obj.into();
    }
    if hit.fast_html_tag_id != 0
        && let Some((tmpl, is_strong)) = resolve_fast_wrap_template(
            scope,
            hit.nid,
            hit.fast_html_tag_id,
            None,
            hit.in_main_doc,
            hit.root_nid,
        )
    {
        let brand = dom_brand_with_tag(DOM_BRAND_ELEMENT | DOM_BRAND_HTML, hit.fast_html_tag_id);
        if let Some(el) = alloc_dom_node_from_template(scope, tmpl, hit.nid, brand) {
            if is_strong {
                wrapper_insert_strong(scope, hit.nid, el);
            } else {
                wrapper_insert_weak(scope, hit.nid, el);
            }
            return el.into();
        }
    }
    let global = scope.get_current_context().global(scope);
    let top_g = if has_child_iframes(scope) {
        crate::webidl::iframe::iframe_context::top_global_for_child_global(scope, global)
            .unwrap_or(global)
    } else {
        global
    };
    super::super::dom_wrap_sel::wrap_nid_fast(scope, top_g, hit.nid)
}

#[inline]
pub(crate) fn arg_as_v8_string<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    v: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::String>> {
    Local::<v8::String>::try_from(v)
        .ok()
        .map(|s| Local::new(scope, s))
        .or_else(|| v.to_string(scope))
}

/// Fast path for `Element.prototype.querySelector`,
/// `DocumentFragment.prototype.querySelector`, and
/// `ShadowRoot.prototype.querySelector`. Returns `true` when handled (including
/// throwing on invalid receiver / invalid selector); `false` asks caller to run
/// the slow proxy/custom-receiver path.
#[inline]
pub(crate) fn try_cb_parent_query_selector_fast(
    scope: &mut v8::PinScope<'_, '_>,
    args: &FunctionCallbackArguments<'_>,
    rv: &mut ReturnValue<'_, v8::Value>,
) -> bool {
    let this = args.this();
    // fast-path: non-packed / proxy receivers return `false` so caller runs slow path.
    let Some((root_i32, brand)) = dom_node_nid_and_brand_fast(this) else {
        return false;
    };
    if (brand
        & (DOM_BRAND_ELEMENT | DOM_BRAND_DOCUMENT | DOM_BRAND_FRAGMENT | DOM_BRAND_SHADOW_ROOT))
        == 0
    {
        svg_throw_type(scope, "Illegal invocation");
        return true;
    }
    let Some(sel_s) = arg_as_v8_string(scope, args.get(0)) else {
        return true;
    };
    let mut sel_buf = [0u8; 256];
    let sel_owned: String;
    let sel_trim: &str = match v8_str_ascii_fast(scope, sel_s, &mut sel_buf) {
        Some(a) => a,
        None => {
            sel_owned = sel_s.to_rust_string_lossy(scope);
            &sel_owned
        }
    };
    if sel_trim.is_ascii()
        && sel_trim.as_bytes().contains(&b':')
        && sel_trim.trim_matches(|c: char| matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0C'))
            == ":target"
    {
        return false;
    }
    let Some(res) = query_selector_hit_in_scope(scope, root_i32, sel_trim) else {
        rv.set_null();
        return true;
    };
    let hit_opt = match res {
        Ok(h) => h,
        Err(msg) => {
            super::super::domcore_node::throw_dom_in_node_realm(scope, this, &msg, "SyntaxError");
            return true;
        }
    };
    let Some(hit) = hit_opt else {
        rv.set_null();
        return true;
    };
    if hit.is_script {
        let global = scope.get_current_context().global(scope);
        if let Some((ceil, map_v)) =
            super::super::domcore_elem_query::parser_script_filter(scope, global)
        {
            let id_v: Local<v8::Value> = v8::Integer::new(scope, hit.nid).into();
            if super::super::domcore_elem_query::parser_map_idx(scope, map_v, id_v)
                .is_some_and(|idx| idx > ceil)
            {
                if let Some(nl) = call_method(scope, this, "querySelectorAll", &[sel_s.into()])
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    rv.set(
                        nl.get_index(scope, 0)
                            .filter(|v| v.boolean_value(scope))
                            .unwrap_or_else(|| v8::null(scope).into()),
                    );
                }
                return true;
            }
        }
    }
    rv.set(wrap_query_hit_fast(scope, hit));
    true
}

/// Fast path for `Element.prototype.querySelectorAll`,
/// `DocumentFragment.prototype.querySelectorAll`, and
/// `ShadowRoot.prototype.querySelectorAll`.
#[inline]
pub(crate) fn try_cb_parent_query_selector_all_fast(
    scope: &mut v8::PinScope<'_, '_>,
    args: &FunctionCallbackArguments<'_>,
    rv: &mut ReturnValue<'_, v8::Value>,
) -> bool {
    let this = args.this();
    // fast-path: non-packed / proxy receivers return `false` so caller runs slow path.
    let Some((root_i32, brand)) = dom_node_nid_and_brand_fast(this) else {
        return false;
    };
    if (brand
        & (DOM_BRAND_ELEMENT | DOM_BRAND_DOCUMENT | DOM_BRAND_FRAGMENT | DOM_BRAND_SHADOW_ROOT))
        == 0
    {
        svg_throw_type(scope, "Illegal invocation");
        return true;
    }
    let Some(sel_s) = arg_as_v8_string(scope, args.get(0)) else {
        return true;
    };
    let mut sel_buf = [0u8; 256];
    let sel_owned: String;
    let sel_trim: &str = match v8_str_ascii_fast(scope, sel_s, &mut sel_buf) {
        Some(a) => a,
        None => {
            sel_owned = sel_s.to_rust_string_lossy(scope);
            &sel_owned
        }
    };
    if sel_trim.is_ascii()
        && sel_trim.as_bytes().contains(&b':')
        && sel_trim.trim_matches(|c: char| matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0C'))
            == ":target"
    {
        return false;
    }
    let global = scope.get_current_context().global(scope);
    let Some(res) = query_selector_all_hits_small_in_scope(scope, root_i32, sel_trim) else {
        if let Some(nl) = super::build_static_nodelist_direct(scope, global, this, &[]) {
            rv.set(nl);
        }
        return true;
    };
    let (hits, any_script) = match res {
        Ok(v) => v,
        Err(msg) => {
            super::super::domcore_node::throw_dom_in_node_realm(scope, this, &msg, "SyntaxError");
            return true;
        }
    };
    let ids = hits.as_slice();
    if ids.is_empty() {
        if let Some(nl) = super::build_static_nodelist_direct(scope, global, this, &[]) {
            rv.set(nl);
        }
        return true;
    }
    let pfilter = if any_script {
        super::super::domcore_elem_query::parser_script_filter(scope, global)
    } else {
        None
    };
    let top_g = if has_child_iframes(scope) {
        crate::webidl::iframe::iframe_context::top_global_for_child_global(scope, global)
            .unwrap_or(global)
    } else {
        global
    };
    if ids.len() <= 128 {
        let mut stack_elems = [MaybeUninit::<Local<v8::Value>>::uninit(); 128];
        let mut count = 0usize;
        for &id in ids {
            if id < 0 {
                continue;
            }
            if let Some((ceil, map_v)) = pfilter {
                let id_v: Local<v8::Value> = v8::Integer::new(scope, id).into();
                if super::super::domcore_elem_query::parser_map_idx(scope, map_v, id_v)
                    .is_some_and(|idx| idx > ceil)
                {
                    continue;
                }
            }
            if let Some(hit) = wrapper_get_fast(scope, id) {
                stack_elems[count].write(hit.into());
                count += 1;
                continue;
            }
            let w = super::super::dom_wrap_sel::wrap_nid_fast(scope, top_g, id);
            if w.boolean_value(scope) {
                stack_elems[count].write(w);
                count += 1;
            }
        }
        // SAFETY: `stack_elems[0..count]` were all initialized above.
        let slice = unsafe {
            std::slice::from_raw_parts(stack_elems.as_ptr().cast::<Local<v8::Value>>(), count)
        };
        if let Some(nl) = super::build_static_nodelist_direct(scope, global, this, slice) {
            rv.set(nl);
        }
        return true;
    }
    let mut elems: Vec<Local<v8::Value>> = Vec::with_capacity(ids.len());
    for &id in ids {
        if id < 0 {
            continue;
        }
        if let Some((ceil, map_v)) = pfilter {
            let id_v: Local<v8::Value> = v8::Integer::new(scope, id).into();
            if super::super::domcore_elem_query::parser_map_idx(scope, map_v, id_v)
                .is_some_and(|idx| idx > ceil)
            {
                continue;
            }
        }
        if let Some(hit) = wrapper_get_fast(scope, id) {
            elems.push(hit.into());
            continue;
        }
        let w = super::super::dom_wrap_sel::wrap_nid_fast(scope, top_g, id);
        if w.boolean_value(scope) {
            elems.push(w);
        }
    }
    if let Some(nl) = super::build_static_nodelist_direct(scope, global, this, &elems) {
        rv.set(nl);
    }
    true
}

/// Zero-JS-hop fast path for `frag_query_selector` (used by detached
/// `DOMParser` documents whose root is an `Element`). Returns `Some(val)` on
/// match/miss or `None` to fall back to `call_method` (`matches` + `querySelector`).
#[inline]
pub(crate) fn try_frag_query_selector_fast<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    root_el: Local<'s, v8::Object>,
    sel: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    // fast-path: non-packed / proxy root falls back to `frag_query_selector` slow path.
    let (r_nid, brand) = dom_node_nid_and_brand_fast(root_el)?;
    if (brand & DOM_BRAND_ELEMENT) == 0 || r_nid < 0 {
        return None;
    }
    let sel_s = Local::<v8::String>::try_from(sel).ok()?;
    let mut sel_buf = [0u8; 256];
    let sel_trim = v8_str_ascii_fast(scope, sel_s, &mut sel_buf)?;
    if sel_trim.as_bytes().contains(&b':') {
        return None;
    }
    enum FragFast {
        SelfHit,
        DescHit(QueryHit),
        Miss,
    }
    let outcome = with_fast_dom_tree(scope, |h| {
        let r_id = NodeId::new(r_nid as u32);
        if try_matches_selector_fast(h.0, r_id, sel_trim)? {
            return Some(FragFast::SelfHit);
        }
        match super::try_query_selector_fast(h.0, r_id, sel_trim)? {
            Some(hit_id) => Some(FragFast::DescHit(build_query_hit(h.0, r_id, hit_id))),
            None => Some(FragFast::Miss),
        }
    })
    .flatten()?;
    match outcome {
        FragFast::SelfHit => Some(root_el.into()),
        FragFast::DescHit(hit) => Some(wrap_query_hit_fast(scope, hit)),
        FragFast::Miss => Some(v8::null(scope).into()),
    }
}
