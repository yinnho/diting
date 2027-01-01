//! Epoch-keyed query result caches, coalesced multi-class traversal, and
//! zero-allocation `QsaHits` buffer split out of [`super`]:
//! - `QsaEpochCache`: 8-slot `querySelectorAll` result cache storing `Vec<i32>`
//!   plus `any_script` directly, with structure-epoch survival for pure tag / `*`
//!   selectors and sticky multi-class coalesced scans (single DOM walk fills
//!   all 2..=4 delegated `.class` selectors queried on the same root).
//! - `ClassEpochIndex`: lazy per-epoch `.class` inverted index shared by BOTH
//!   `querySelector` and `querySelectorAll` (accelerating `.cls`, `tag.cls`,
//!   `.c1.c2`, and `.anc .desc` on large trees).
//! - `QueryAccelCaches`: unified cache container embedded inside
//!   `QuerySelEpochCache` on `DomWrapperTable` (zero `_tlv_get_addr` TLS calls
//!   inside V8 realms), with a single TLS fallback for direct Rust callers.

use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};
use std::mem::MaybeUninit;

use diting_dom::diting_html5ever::{LocalName, QualName, local_name, ns};
use diting_dom::{DomReadView, NodeData, NodeId};
use v8::Local;

use super::direct::ClassMatcher;
use super::{DirectAtom, DirectSel, direct, is_css_ws, matches_prepared_atom};

pub(super) const QSA_CACHE_MAX_KEY: usize = 64;
const QSA_CACHE_SLOTS: usize = 8;
const QSA_CACHE_MAX_IDS: usize = 256;
const STICKY_MAX: usize = 4;
const STICKY_KEY_MAX: usize = 48;
const INLINE_HITS_CAP: usize = 128;

#[inline]
pub(super) fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h = (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// Inline-or-heap `querySelectorAll` hit buffer: zero heap allocations for
/// `<= 128` matched elements (covers all 100-item TodoMVC queries).
#[allow(clippy::large_enum_variant)] // Intentional stack-inline small-vector avoiding heap allocs for <=128 QSA hits.
pub(super) enum QsaHits {
    Inline {
        buf: [i32; INLINE_HITS_CAP],
        len: u8,
    },
    Heap(Vec<i32>),
}

impl QsaHits {
    #[inline(always)]
    pub(super) const fn new() -> Self {
        Self::Inline {
            buf: [0; INLINE_HITS_CAP],
            len: 0,
        }
    }

    #[inline]
    pub(super) fn from_slice(src: &[i32]) -> Self {
        if src.len() <= INLINE_HITS_CAP {
            let mut buf = [0i32; INLINE_HITS_CAP];
            buf[..src.len()].copy_from_slice(src);
            Self::Inline {
                buf,
                len: src.len() as u8,
            }
        } else {
            Self::Heap(src.to_vec())
        }
    }

    #[inline(always)]
    pub(super) fn as_slice(&self) -> &[i32] {
        match self {
            Self::Inline { buf, len } => &buf[..usize::from(*len)],
            Self::Heap(v) => v.as_slice(),
        }
    }

    #[inline(always)]
    pub(super) fn is_empty(&self) -> bool {
        match self {
            Self::Inline { len, .. } => *len == 0,
            Self::Heap(v) => v.is_empty(),
        }
    }

    #[inline(always)]
    pub(super) fn push(&mut self, id: i32) {
        match self {
            Self::Inline { buf, len } => {
                let n = usize::from(*len);
                if n < INLINE_HITS_CAP {
                    buf[n] = id;
                    *len = (n + 1) as u8;
                    return;
                }
                self.spill_and_push(id);
            }
            Self::Heap(v) => v.push(id),
        }
    }

    #[cold]
    #[inline(never)]
    fn spill_and_push(&mut self, id: i32) {
        let mut v = Vec::with_capacity(INLINE_HITS_CAP * 2);
        if let Self::Inline { buf, len } = self {
            v.extend_from_slice(&buf[..usize::from(*len)]);
        }
        v.push(id);
        *self = Self::Heap(v);
    }

    #[inline]
    pub(super) fn extend_from_slice(&mut self, src: &[i32]) {
        if src.is_empty() {
            return;
        }
        match self {
            Self::Inline { buf, len } => {
                let n = usize::from(*len);
                if n + src.len() <= INLINE_HITS_CAP {
                    buf[n..n + src.len()].copy_from_slice(src);
                    *len = (n + src.len()) as u8;
                    return;
                }
                self.spill_and_extend(src);
            }
            Self::Heap(v) => v.extend_from_slice(src),
        }
    }

    #[cold]
    #[inline(never)]
    fn spill_and_extend(&mut self, src: &[i32]) {
        let mut v = Vec::with_capacity(INLINE_HITS_CAP + src.len());
        if let Self::Inline { buf, len } = self {
            v.extend_from_slice(&buf[..usize::from(*len)]);
        }
        v.extend_from_slice(src);
        *self = Self::Heap(v);
    }

    #[inline]
    pub(super) fn into_vec(self) -> Vec<i32> {
        match self {
            Self::Inline { buf, len } => buf[..usize::from(len)].to_vec(),
            Self::Heap(v) => v,
        }
    }

    #[cfg(test)]
    #[inline]
    pub(super) fn into_node_ids(self) -> Vec<NodeId> {
        let s = self.as_slice();
        let mut out = Vec::with_capacity(s.len());
        for &raw in s {
            out.push(NodeId::new(raw as u32));
        }
        out
    }
}

#[derive(Clone, Copy)]
struct StickyClass {
    hash: u64,
    len: u8,
    buf: [u8; STICKY_KEY_MAX],
}

impl StickyClass {
    const EMPTY: Self = Self {
        hash: 0,
        len: 0,
        buf: [0; STICKY_KEY_MAX],
    };

    #[inline(always)]
    fn matches(&self, hash: u64, bytes: &[u8]) -> bool {
        self.hash == hash
            && usize::from(self.len) == bytes.len()
            && &self.buf[..bytes.len()] == bytes
    }
}

struct QsaSlot {
    root: u32,
    hash: u64,
    sel_len: u8,
    struct_only: bool,
    any_script: bool,
    sel_buf: [u8; QSA_CACHE_MAX_KEY],
    ids: Vec<i32>,
}

impl QsaSlot {
    const EMPTY: Self = Self {
        root: 0,
        hash: 0,
        sel_len: 0,
        struct_only: false,
        any_script: false,
        sel_buf: [0; QSA_CACHE_MAX_KEY],
        ids: Vec::new(),
    };
}

pub(super) struct QsaEpochCache {
    tree_id: u64,
    mut_epoch: u64,
    struct_epoch: (u64, u64),
    is_quirks: bool,
    len: u8,
    next: u8,
    slots: [QsaSlot; QSA_CACHE_SLOTS],
    // Sticky multi-class affinity tracker for coalesced delegated-listener scans.
    sticky_tree_id: u64,
    sticky_root: u32,
    sticky_mut_epoch: u64,
    sticky_prev_large: bool,
    sticky_cur_len: u8,
    sticky_prev_len: u8,
    sticky_cur: [StickyClass; STICKY_MAX],
    sticky_prev: [StickyClass; STICKY_MAX],
}

impl QsaEpochCache {
    pub(super) const fn new() -> Self {
        Self {
            tree_id: 0,
            mut_epoch: u64::MAX,
            struct_epoch: (u64::MAX, u64::MAX),
            is_quirks: false,
            len: 0,
            next: 0,
            slots: [QsaSlot::EMPTY; QSA_CACHE_SLOTS],
            sticky_tree_id: 0,
            sticky_root: 0,
            sticky_mut_epoch: u64::MAX,
            sticky_prev_large: false,
            sticky_cur_len: 0,
            sticky_prev_len: 0,
            sticky_cur: [StickyClass::EMPTY; STICKY_MAX],
            sticky_prev: [StickyClass::EMPTY; STICKY_MAX],
        }
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn lookup(
        &mut self,
        tree_id: u64,
        mut_epoch: u64,
        struct_epoch: (u64, u64),
        is_quirks: bool,
        root: u32,
        h: u64,
        sel: &[u8],
        struct_only: bool,
        is_bare_class: bool,
    ) -> Option<(QsaHits, bool)> {
        if self.tree_id != tree_id
            || self.is_quirks != is_quirks
            || self.struct_epoch != struct_epoch
        {
            return None;
        }
        let mut_ok = self.mut_epoch == mut_epoch;
        if !struct_only && !mut_ok {
            return None;
        }
        let hit = self.slots[..usize::from(self.len)]
            .iter()
            .find(|s| {
                (s.struct_only || mut_ok)
                    && s.hash == h
                    && s.root == root
                    && usize::from(s.sel_len) == sel.len()
                    && &s.sel_buf[..sel.len()] == sel
            })
            .map(|s| (QsaHits::from_slice(&s.ids), s.any_script));
        if hit.is_some() && is_bare_class {
            self.record_sticky_class(tree_id, mut_epoch, root, h, sel);
        }
        hit
    }

    #[inline]
    pub(super) fn record_sticky_class(
        &mut self,
        tree_id: u64,
        mut_epoch: u64,
        root: u32,
        h: u64,
        sel: &[u8],
    ) {
        if sel.len() < 2 || sel.len() > STICKY_KEY_MAX || sel[0] != b'.' {
            return;
        }
        if self.sticky_tree_id != tree_id || self.sticky_root != root {
            self.sticky_tree_id = tree_id;
            self.sticky_root = root;
            self.sticky_mut_epoch = mut_epoch;
            self.sticky_prev_large = false;
            self.sticky_prev_len = 0;
            self.sticky_cur_len = 0;
        } else if self.sticky_mut_epoch != mut_epoch {
            let n = usize::from(self.sticky_cur_len);
            self.sticky_prev[..n].copy_from_slice(&self.sticky_cur[..n]);
            self.sticky_prev_len = self.sticky_cur_len;
            self.sticky_cur_len = 0;
            self.sticky_mut_epoch = mut_epoch;
        }
        let cur_n = usize::from(self.sticky_cur_len);
        if self.sticky_cur[..cur_n].iter().any(|e| e.matches(h, sel)) {
            return;
        }
        if cur_n < STICKY_MAX {
            let e = &mut self.sticky_cur[cur_n];
            e.hash = h;
            e.len = sel.len() as u8;
            e.buf[..sel.len()].copy_from_slice(sel);
            self.sticky_cur_len = (cur_n + 1) as u8;
        }
    }

    #[inline]
    pub(super) fn note_walk_size(&mut self, tree_id: u64, root: u32, visited: usize) {
        if self.sticky_tree_id == tree_id && self.sticky_root == root {
            self.sticky_prev_large = visited >= 48;
        }
    }

    /// Return sibling `.class` selectors queried on the same `root` in the
    /// immediately preceding epoch when `self` qualifies for a coalesced
    /// single-pass scan.
    #[inline]
    fn piggyback_siblings(
        &self,
        tree_id: u64,
        root: u32,
        h: u64,
        sel: &[u8],
    ) -> ([([u8; STICKY_KEY_MAX], u8, u64); STICKY_MAX - 1], usize) {
        let mut out = [([0u8; STICKY_KEY_MAX], 0u8, 0u64); STICKY_MAX - 1];
        if !self.sticky_prev_large
            || self.sticky_tree_id != tree_id
            || self.sticky_root != root
            || self.sticky_prev_len < 2
        {
            return (out, 0);
        }
        let prev = &self.sticky_prev[..usize::from(self.sticky_prev_len)];
        if !prev.iter().any(|e| e.matches(h, sel)) {
            return (out, 0);
        }
        let mut n = 0usize;
        for e in prev {
            if !e.matches(h, sel) && n < out.len() {
                out[n] = (e.buf, e.len, e.hash);
                n += 1;
            }
        }
        (out, n)
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn store(
        &mut self,
        tree_id: u64,
        mut_epoch: u64,
        struct_epoch: (u64, u64),
        is_quirks: bool,
        root: u32,
        h: u64,
        sel: &[u8],
        struct_only: bool,
        any_script: bool,
        ids: &[i32],
    ) {
        if ids.len() > QSA_CACHE_MAX_IDS || sel.len() > QSA_CACHE_MAX_KEY {
            return;
        }
        if self.tree_id != tree_id
            || self.is_quirks != is_quirks
            || self.struct_epoch != struct_epoch
        {
            (
                self.tree_id,
                self.mut_epoch,
                self.struct_epoch,
                self.is_quirks,
                self.len,
                self.next,
            ) = (tree_id, mut_epoch, struct_epoch, is_quirks, 0, 0);
        } else if self.mut_epoch != mut_epoch {
            // Pure attribute/text edit: retain `struct_only` (tag / `*`) slots!
            let mut dst = 0usize;
            for src in 0..usize::from(self.len) {
                if self.slots[src].struct_only {
                    if dst != src {
                        self.slots.swap(dst, src);
                    }
                    dst += 1;
                }
            }
            (self.mut_epoch, self.len, self.next) = (mut_epoch, dst as u8, 0);
        }
        // Overwrite existing matching slot if present to avoid duplicates.
        let idx = if let Some(pos) = self.slots[..usize::from(self.len)].iter().position(|s| {
            s.hash == h
                && s.root == root
                && usize::from(s.sel_len) == sel.len()
                && &s.sel_buf[..sel.len()] == sel
        }) {
            pos
        } else if usize::from(self.len) < QSA_CACHE_SLOTS {
            let i = usize::from(self.len);
            self.len += 1;
            i
        } else {
            let i = usize::from(self.next);
            self.next = ((i + 1) & (QSA_CACHE_SLOTS - 1)) as u8;
            i
        };
        let s = &mut self.slots[idx];
        s.root = root;
        s.hash = h;
        s.sel_len = sel.len() as u8;
        s.struct_only = struct_only;
        s.any_script = any_script;
        s.sel_buf[..sel.len()].copy_from_slice(sel);
        s.ids.clear();
        s.ids.extend_from_slice(ids);
    }
}

#[cold]
#[inline(never)]
fn push_spill_node(spill: &mut Vec<NodeId>, ns: NodeId) {
    spill.push(ns);
}

#[cold]
#[inline(never)]
fn flush_hits_qsa(out: &mut QsaHits, buf: &[i32]) {
    out.extend_from_slice(buf);
}

#[cold]
#[inline(never)]
fn flush_hits_vec(out: &mut Vec<i32>, buf: &[i32]) {
    out.extend_from_slice(buf);
}

#[inline(always)]
pub(super) fn find_class_val_hoisted<'a>(
    attrs: &'a [diting_dom::tree::Attribute],
    class_atom: &LocalName,
    empty_ns: &diting_dom::diting_html5ever::Namespace,
) -> Option<&'a str> {
    let first = attrs.first()?;
    if first.name.local == *class_atom && first.name.ns == *empty_ns {
        return Some(first.value.as_str());
    }
    for a in &attrs[1..] {
        if a.name.local == *class_atom && a.name.ns == *empty_ns {
            return Some(a.value.as_str());
        }
    }
    None
}

macro_rules! raw_arena_descend {
    ($node:expr, $cur:expr, $stack:expr, $sp:expr, $spill:expr) => {
        if let Some(fc) = $node.first_child
            && fc != $cur
        {
            if let Some(ns) = $node.next_sibling
                && ns != $cur
            {
                if $sp < 64 {
                    $stack[$sp].write(ns);
                    $sp += 1;
                } else {
                    push_spill_node(&mut $spill, ns);
                }
            }
            $cur = fc;
            continue;
        }
    };
}

macro_rules! raw_arena_advance {
    ($node:expr, $cur:expr, $stack:expr, $sp:expr, $spill:expr) => {
        if let Some(ns) = $node.next_sibling
            && ns != $cur
        {
            $cur = ns;
        } else if $sp == 64
            && let Some(next) = $spill.pop()
        {
            $cur = next;
        } else if $sp > 0 {
            $sp -= 1;
            // SAFETY: `$stack[$sp]` was initialized before `$sp` incremented.
            $cur = unsafe { $stack[$sp].assume_init() };
        } else {
            break;
        }
    };
}

/// Zero-generation-check, zero-stack-memset, single-`NodeData`-match stack-DFS
/// first-match walker over verified live arena slots (`rv.raw_nodes_slice()`).
#[cfg_attr(not(debug_assertions), inline(always))]
pub(super) fn walk_elem_raw_first(
    rv: &DomReadView<'_>,
    root: NodeId,
    mut pred: impl FnMut(
        NodeId,
        &diting_dom::tree::Node,
        &QualName,
        &[diting_dom::tree::Attribute],
    ) -> bool,
) -> Option<NodeId> {
    let (mut cur, nodes) = (rv.get(root)?.first_child?, rv.raw_nodes_slice());
    let mut stack = [MaybeUninit::<NodeId>::uninit(); 64];
    let (mut sp, mut spill) = (0usize, Vec::new());
    while let Some(Some(node)) = nodes.get(cur.index()) {
        match &node.data {
            NodeData::Element { name, attrs, .. } => {
                if pred(cur, node, name, attrs) {
                    return Some(cur);
                }
                raw_arena_descend!(node, cur, stack, sp, spill);
            }
            NodeData::Document | NodeData::DocumentFragment => {
                raw_arena_descend!(node, cur, stack, sp, spill);
            }
            _ => {}
        }
        raw_arena_advance!(node, cur, stack, sp, spill);
    }
    None
}

/// Zero-generation-check, zero-stack-memset, single-`NodeData`-match stack-DFS
/// all-matches walker writing `i32` IDs directly into `QsaHits` and tracking
/// `any_script` inline (eliminating post-walk `rv.get` scans & `Vec` copies).
#[cfg_attr(not(debug_assertions), inline(always))]
pub(super) fn walk_elem_raw_all_i32<const CHECK_SCRIPT: bool>(
    rv: &DomReadView<'_>,
    root: NodeId,
    mut pred: impl FnMut(
        NodeId,
        &diting_dom::tree::Node,
        &QualName,
        &[diting_dom::tree::Attribute],
    ) -> bool,
    out: &mut QsaHits,
) -> (bool, usize) {
    let Some(mut cur) = rv.get(root).and_then(|n| n.first_child) else {
        return (false, 0);
    };
    let nodes = rv.raw_nodes_slice();
    let script_atom = local_name!("script");
    let mut stack = [MaybeUninit::<NodeId>::uninit(); 64];
    let mut hits = [MaybeUninit::<i32>::uninit(); 64];
    let (mut sp, mut nhits, mut spill) = (0usize, 0usize, Vec::new());
    let (mut any_script, mut visited) = (false, 0usize);
    while let Some(Some(node)) = nodes.get(cur.index()) {
        match &node.data {
            NodeData::Element { name, attrs, .. } => {
                visited += 1;
                if pred(cur, node, name, attrs) {
                    if CHECK_SCRIPT && !any_script && name.local == script_atom {
                        any_script = true;
                    }
                    hits[nhits].write(cur.raw() as i32);
                    nhits += 1;
                    if nhits == 64 {
                        // SAFETY: `hits[0..64]` were all initialized above.
                        flush_hits_qsa(out, unsafe {
                            std::slice::from_raw_parts(hits.as_ptr().cast::<i32>(), 64)
                        });
                        nhits = 0;
                    }
                }
                raw_arena_descend!(node, cur, stack, sp, spill);
            }
            NodeData::Document | NodeData::DocumentFragment => {
                raw_arena_descend!(node, cur, stack, sp, spill);
            }
            _ => {}
        }
        raw_arena_advance!(node, cur, stack, sp, spill);
    }
    if nhits > 0 {
        // SAFETY: `hits[0..nhits]` were initialized above.
        flush_hits_qsa(out, unsafe {
            std::slice::from_raw_parts(hits.as_ptr().cast::<i32>(), nhits)
        });
    }
    (any_script, visited)
}

#[inline(always)]
pub(super) fn walk_pair_first(
    rv: &DomReadView<'_>,
    root: NodeId,
    is_child: bool,
    m_anc: impl FnMut(&diting_dom::tree::Node) -> bool,
    m_desc: impl FnMut(&diting_dom::tree::Node) -> bool,
) -> Option<NodeId> {
    let mut hit = None;
    let mut on_match = |id| {
        hit = Some(id);
        true
    };
    if is_child {
        direct::walk_child_pair_stack(rv, root, m_anc, m_desc, &mut on_match);
    } else {
        direct::walk_descendant_pair_stack(rv, root, m_anc, m_desc, &mut on_match);
    }
    hit
}

#[inline(always)]
pub(super) fn walk_pair_all_i32(
    rv: &DomReadView<'_>,
    root: NodeId,
    is_child: bool,
    m_anc: impl FnMut(&diting_dom::tree::Node) -> bool,
    m_desc: impl FnMut(&diting_dom::tree::Node) -> bool,
    check_script: bool,
    out: &mut QsaHits,
) -> bool {
    let (mut buf, mut n, mut any_script) = ([MaybeUninit::<i32>::uninit(); 64], 0usize, false);
    let script_atom = local_name!("script");
    let nodes = rv.raw_nodes_slice();
    let mut on_match = |id: NodeId| {
        if check_script
            && !any_script
            && let Some(Some(node)) = nodes.get(id.index())
            && let NodeData::Element { name, .. } = &node.data
            && name.local == script_atom
        {
            any_script = true;
        }
        buf[n].write(id.raw() as i32);
        n += 1;
        if n == 64 {
            // SAFETY: `buf[0..64]` were initialized above.
            flush_hits_qsa(out, unsafe {
                std::slice::from_raw_parts(buf.as_ptr().cast::<i32>(), 64)
            });
            n = 0;
        }
        false
    };
    if is_child {
        direct::walk_child_pair_stack(rv, root, m_anc, m_desc, &mut on_match);
    } else {
        direct::walk_descendant_pair_stack(rv, root, m_anc, m_desc, &mut on_match);
    }
    if n > 0 {
        // SAFETY: `buf[0..n]` were initialized above.
        flush_hits_qsa(out, unsafe {
            std::slice::from_raw_parts(buf.as_ptr().cast::<i32>(), n)
        });
    }
    any_script
}

/// Coalesced 2-class raw-arena preorder walk: evaluates two `.class` selectors
/// in ONE single DOM traversal, touching each element's `class` attribute once.
fn walk_elem_raw_2class(
    rv: &DomReadView<'_>,
    root: NodeId,
    cls0: &str,
    cls1: &str,
    out0: &mut QsaHits,
    out1: &mut Vec<i32>,
) -> (bool, bool, usize) {
    let Some(mut cur) = rv.get(root).and_then(|n| n.first_child) else {
        return (false, false, 0);
    };
    let nodes = rv.raw_nodes_slice();
    let m0 = ClassMatcher::new(cls0);
    let m1 = ClassMatcher::new(cls1);
    let min_len = cls0.len().min(cls1.len());
    let class_atom = local_name!("class");
    let empty_ns = ns!();
    let script_atom = local_name!("script");
    let mut stack = [MaybeUninit::<NodeId>::uninit(); 64];
    let mut hits0 = [MaybeUninit::<i32>::uninit(); 64];
    let mut hits1 = [MaybeUninit::<i32>::uninit(); 64];
    let (mut sp, mut n0, mut n1, mut spill) = (0usize, 0usize, 0usize, Vec::new());
    let (mut scr0, mut scr1, mut visited) = (false, false, 0usize);
    while let Some(Some(node)) = nodes.get(cur.index()) {
        match &node.data {
            NodeData::Element { name, attrs, .. } => {
                visited += 1;
                if let Some(cv) = find_class_val_hoisted(attrs, &class_atom, &empty_ns)
                    && cv.len() >= min_len
                {
                    if m0.matches(cv) {
                        if !scr0 && name.local == script_atom {
                            scr0 = true;
                        }
                        hits0[n0].write(cur.raw() as i32);
                        n0 += 1;
                        if n0 == 64 {
                            // SAFETY: `hits0[0..64]` were all initialized above.
                            flush_hits_qsa(out0, unsafe {
                                std::slice::from_raw_parts(hits0.as_ptr().cast::<i32>(), 64)
                            });
                            n0 = 0;
                        }
                    }
                    if m1.matches(cv) {
                        if !scr1 && name.local == script_atom {
                            scr1 = true;
                        }
                        hits1[n1].write(cur.raw() as i32);
                        n1 += 1;
                        if n1 == 64 {
                            // SAFETY: `hits1[0..64]` were all initialized above.
                            flush_hits_vec(out1, unsafe {
                                std::slice::from_raw_parts(hits1.as_ptr().cast::<i32>(), 64)
                            });
                            n1 = 0;
                        }
                    }
                }
                raw_arena_descend!(node, cur, stack, sp, spill);
            }
            NodeData::Document | NodeData::DocumentFragment => {
                raw_arena_descend!(node, cur, stack, sp, spill);
            }
            _ => {}
        }
        raw_arena_advance!(node, cur, stack, sp, spill);
    }
    if n0 > 0 {
        // SAFETY: `hits0[0..n0]` were initialized above.
        flush_hits_qsa(out0, unsafe {
            std::slice::from_raw_parts(hits0.as_ptr().cast::<i32>(), n0)
        });
    }
    if n1 > 0 {
        // SAFETY: `hits1[0..n1]` were initialized above.
        flush_hits_vec(out1, unsafe {
            std::slice::from_raw_parts(hits1.as_ptr().cast::<i32>(), n1)
        });
    }
    (scr0, scr1, visited)
}

/// Coalesced 3..=4-class raw-arena preorder walk for multi-listener roots.
fn walk_elem_raw_multi_class(
    rv: &DomReadView<'_>,
    root: NodeId,
    cls0: &str,
    siblings: &[&str],
    out0: &mut QsaHits,
    outs: &mut [Vec<i32>],
    scripts: &mut [bool],
) -> (bool, usize) {
    let Some(mut cur) = rv.get(root).and_then(|n| n.first_child) else {
        return (false, 0);
    };
    let nodes = rv.raw_nodes_slice();
    let m0 = ClassMatcher::new(cls0);
    let mut sib_m = [ClassMatcher::new(""); STICKY_MAX - 1];
    let mut min_len = cls0.len();
    for (i, &s) in siblings.iter().enumerate() {
        sib_m[i] = ClassMatcher::new(s);
        min_len = min_len.min(s.len());
    }
    let class_atom = local_name!("class");
    let empty_ns = ns!();
    let script_atom = local_name!("script");
    let mut stack = [MaybeUninit::<NodeId>::uninit(); 64];
    let (mut sp, mut spill) = (0usize, Vec::new());
    let (mut scr0, mut visited) = (false, 0usize);
    while let Some(Some(node)) = nodes.get(cur.index()) {
        match &node.data {
            NodeData::Element { name, attrs, .. } => {
                visited += 1;
                if let Some(cv) = find_class_val_hoisted(attrs, &class_atom, &empty_ns)
                    && cv.len() >= min_len
                {
                    let raw_id = cur.raw() as i32;
                    let is_scr = name.local == script_atom;
                    if m0.matches(cv) {
                        scr0 |= is_scr;
                        out0.push(raw_id);
                    }
                    for i in 0..siblings.len() {
                        if sib_m[i].matches(cv) {
                            scripts[i] |= is_scr;
                            outs[i].push(raw_id);
                        }
                    }
                }
                raw_arena_descend!(node, cur, stack, sp, spill);
            }
            NodeData::Document | NodeData::DocumentFragment => {
                raw_arena_descend!(node, cur, stack, sp, spill);
            }
            _ => {}
        }
        raw_arena_advance!(node, cur, stack, sp, spill);
    }
    (scr0, visited)
}

#[derive(Default)]
struct FnvStrHasher(u64);

impl Hasher for FnvStrHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        self.0 = fnv1a_64(bytes);
    }
}

type FnvStrMap<V> = HashMap<String, V, BuildHasherDefault<FnvStrHasher>>;

pub(super) struct ClassEpochIndex {
    key: (u64, u64, u32, bool),
    misses: u8,
    built: bool,
    has_script_with_class: bool,
    map: Option<FnvStrMap<Vec<NodeId>>>,
}

impl ClassEpochIndex {
    pub(super) const fn new() -> Self {
        Self {
            key: (0, u64::MAX, 0, false),
            misses: 0,
            built: false,
            has_script_with_class: false,
            map: None,
        }
    }

    fn build(&mut self, rv: &DomReadView<'_>, root: NodeId) {
        let map = self
            .map
            .get_or_insert_with(|| HashMap::with_capacity_and_hasher(64, Default::default()));
        map.clear();
        self.has_script_with_class = false;
        let Some(mut cur) = rv.get(root).and_then(|n| n.first_child) else {
            self.built = true;
            return;
        };
        let nodes = rv.raw_nodes_slice();
        let class_atom = local_name!("class");
        let empty_ns = ns!();
        let script_atom = local_name!("script");
        let mut stack = [MaybeUninit::<NodeId>::uninit(); 64];
        let (mut sp, mut spill) = (0usize, Vec::new());
        while let Some(Some(node)) = nodes.get(cur.index()) {
            match &node.data {
                NodeData::Element { name, attrs, .. } => {
                    if let Some(cv) = find_class_val_hoisted(attrs, &class_atom, &empty_ns)
                        && !cv.is_empty()
                    {
                        if !self.has_script_with_class && name.local == script_atom {
                            self.has_script_with_class = true;
                        }
                        if !cv.as_bytes().iter().any(|&b| is_css_ws(b)) {
                            if let Some(v) = map.get_mut(cv) {
                                v.push(cur);
                            } else {
                                map.insert(cv.to_string(), vec![cur]);
                            }
                        } else {
                            for tok in cv.split(|c: char| c.is_ascii() && is_css_ws(c as u8)) {
                                if tok.is_empty() {
                                    continue;
                                }
                                if let Some(v) = map.get_mut(tok) {
                                    if v.last() != Some(&cur) {
                                        v.push(cur);
                                    }
                                } else {
                                    map.insert(tok.to_string(), vec![cur]);
                                }
                            }
                        }
                    }
                    raw_arena_descend!(node, cur, stack, sp, spill);
                }
                NodeData::Document | NodeData::DocumentFragment => {
                    raw_arena_descend!(node, cur, stack, sp, spill);
                }
                _ => {}
            }
            raw_arena_advance!(node, cur, stack, sp, spill);
        }
        self.built = true;
    }

    #[inline]
    fn get_or_maybe_build(
        &mut self,
        dom_len: usize,
        is_doc_root: bool,
        key: (u64, u64, u32, bool),
        rv: &DomReadView<'_>,
        root: NodeId,
        allow_build: bool,
    ) -> Option<(&FnvStrMap<Vec<NodeId>>, bool)> {
        if dom_len < 1024 {
            return None;
        }
        if self.key == key {
            if self.built {
                return self.map.as_ref().map(|m| (m, self.has_script_with_class));
            }
            if !allow_build {
                return None;
            }
            let thresh = if is_doc_root { 1 } else { 2 };
            if self.misses >= thresh {
                self.build(rv, root);
                return self.map.as_ref().map(|m| (m, self.has_script_with_class));
            }
            self.misses += 1;
            None
        } else {
            if !allow_build {
                return None;
            }
            self.key = key;
            self.misses = 1;
            self.built = false;
            None
        }
    }
}

/// Unified per-realm query acceleration state embedded in `QuerySelEpochCache`
/// (zero `_tlv_get_addr` TLS overhead in V8 realms).
pub(super) struct QueryAccelCaches {
    pub(super) qsa: QsaEpochCache,
    pub(super) class_idx: ClassEpochIndex,
}

impl QueryAccelCaches {
    pub(super) const fn new() -> Self {
        Self {
            qsa: QsaEpochCache::new(),
            class_idx: ClassEpochIndex::new(),
        }
    }

    /// Try resolving a `DirectSel` first-match via `ClassEpochIndex`.
    /// Builds the index lazily on the 2nd `.class` / `tag.class` query against
    /// a large document root (or 3rd on a large subtree), and also serves
    /// `TwoClass` and class-tailed `Pair` queries whenever the index is warm.
    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn try_direct_first_via_class_idx(
        &mut self,
        dom_len: usize,
        is_doc_root: bool,
        key: (u64, u64, u32, bool),
        rv: &DomReadView<'_>,
        root: NodeId,
        direct: DirectSel<'_>,
    ) -> Option<Option<NodeId>> {
        let allow_build = matches!(
            direct,
            DirectSel::Atom(DirectAtom::Class(_) | DirectAtom::TagClass(..))
        );
        if !allow_build && !matches!(direct, DirectSel::TwoClass(..) | DirectSel::Pair(..)) {
            return None;
        }
        let (map, _) =
            self.class_idx
                .get_or_maybe_build(dom_len, is_doc_root, key, rv, root, allow_build)?;
        let nodes = rv.raw_nodes_slice();
        match direct {
            DirectSel::Atom(DirectAtom::Class(cls)) => {
                Some(map.get(cls).and_then(|v| v.first().copied()))
            }
            DirectSel::Atom(DirectAtom::TagClass(tag, cls)) => {
                let Some(cands) = map.get(cls) else {
                    return Some(None);
                };
                let ta = super::direct::intern_local_name_fast(tag);
                for &id in cands {
                    if let Some(Some(node)) = nodes.get(id.index())
                        && let NodeData::Element { name, .. } = &node.data
                        && name.local == ta
                    {
                        return Some(Some(id));
                    }
                }
                Some(None)
            }
            DirectSel::TwoClass(tag_opt, c1, c2) => {
                let (Some(s1), Some(s2)) = (map.get(c1), map.get(c2)) else {
                    return Some(None);
                };
                let (cands, other) = if s1.len() <= s2.len() {
                    (s1, c2)
                } else {
                    (s2, c1)
                };
                let tag_a = tag_opt.map(super::direct::intern_local_name_fast);
                let om = ClassMatcher::new(other);
                let class_atom = local_name!("class");
                let empty_ns = ns!();
                for &id in cands {
                    if let Some(Some(node)) = nodes.get(id.index())
                        && let NodeData::Element { name, attrs, .. } = &node.data
                        && tag_a.as_ref().is_none_or(|t| name.local == *t)
                        && find_class_val_hoisted(attrs, &class_atom, &empty_ns)
                            .is_some_and(|cv| om.matches(cv))
                    {
                        return Some(Some(id));
                    }
                }
                Some(None)
            }
            DirectSel::Pair(anc, child, is_child) => {
                let (child_tag, child_cls) = match child {
                    DirectAtom::Class(c) => (None, c),
                    DirectAtom::TagClass(t, c) => (Some(t), c),
                    DirectAtom::Tag(_) => return None,
                };
                let Some(cands) = map.get(child_cls) else {
                    return Some(None);
                };
                if cands.len().saturating_mul(8) > dom_len {
                    return None;
                }
                let ap = anc.prepare();
                let child_ta = child_tag.map(super::direct::intern_local_name_fast);
                for &id in cands {
                    let Some(Some(node)) = nodes.get(id.index()) else {
                        continue;
                    };
                    if let Some(ref ta) = child_ta {
                        let NodeData::Element { name, .. } = &node.data else {
                            continue;
                        };
                        if name.local != *ta {
                            continue;
                        }
                    }
                    if is_child {
                        if node
                            .parent
                            .and_then(|p| rv.get(p))
                            .is_some_and(|pn| matches_prepared_atom(pn, &ap))
                        {
                            return Some(Some(id));
                        }
                    } else {
                        let mut cur_p = node.parent;
                        while let Some(p) = cur_p {
                            let Some(pn) = rv.get(p) else { break };
                            if matches_prepared_atom(pn, &ap) {
                                return Some(Some(id));
                            }
                            cur_p = pn.parent;
                        }
                    }
                }
                Some(None)
            }
            _ => None,
        }
    }

    /// Try resolving a `DirectSel` all-matches via `ClassEpochIndex`.
    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn try_direct_all_via_class_idx(
        &mut self,
        dom_len: usize,
        is_doc_root: bool,
        key: (u64, u64, u32, bool),
        rv: &DomReadView<'_>,
        root: NodeId,
        direct: DirectSel<'_>,
    ) -> Option<(QsaHits, bool)> {
        let allow_build = matches!(
            direct,
            DirectSel::Atom(DirectAtom::Class(_) | DirectAtom::TagClass(..))
        );
        if !allow_build && !matches!(direct, DirectSel::TwoClass(..) | DirectSel::Pair(..)) {
            return None;
        }
        let (map, has_scr) =
            self.class_idx
                .get_or_maybe_build(dom_len, is_doc_root, key, rv, root, allow_build)?;
        let nodes = rv.raw_nodes_slice();
        let script_atom = local_name!("script");
        match direct {
            DirectSel::Atom(DirectAtom::Class(cls)) => {
                let mut out = QsaHits::new();
                let mut any_scr = false;
                if let Some(cands) = map.get(cls) {
                    for &id in cands {
                        if has_scr
                            && !any_scr
                            && let Some(Some(node)) = nodes.get(id.index())
                            && let NodeData::Element { name, .. } = &node.data
                            && name.local == script_atom
                        {
                            any_scr = true;
                        }
                        out.push(id.raw() as i32);
                    }
                }
                Some((out, any_scr))
            }
            DirectSel::Atom(DirectAtom::TagClass(tag, cls)) => {
                let mut out = QsaHits::new();
                let Some(cands) = map.get(cls) else {
                    return Some((out, false));
                };
                let ta = super::direct::intern_local_name_fast(tag);
                let is_scr_tag = ta == script_atom;
                for &id in cands {
                    if let Some(Some(node)) = nodes.get(id.index())
                        && let NodeData::Element { name, .. } = &node.data
                        && name.local == ta
                    {
                        out.push(id.raw() as i32);
                    }
                }
                let any_scr = is_scr_tag && !out.is_empty();
                Some((out, any_scr))
            }
            DirectSel::TwoClass(tag_opt, c1, c2) => {
                let mut out = QsaHits::new();
                let (Some(s1), Some(s2)) = (map.get(c1), map.get(c2)) else {
                    return Some((out, false));
                };
                let (cands, other) = if s1.len() <= s2.len() {
                    (s1, c2)
                } else {
                    (s2, c1)
                };
                let tag_a = tag_opt.map(super::direct::intern_local_name_fast);
                let om = ClassMatcher::new(other);
                let class_atom = local_name!("class");
                let empty_ns = ns!();
                let mut any_scr = false;
                for &id in cands {
                    if let Some(Some(node)) = nodes.get(id.index())
                        && let NodeData::Element { name, attrs, .. } = &node.data
                        && tag_a.as_ref().is_none_or(|t| name.local == *t)
                        && find_class_val_hoisted(attrs, &class_atom, &empty_ns)
                            .is_some_and(|cv| om.matches(cv))
                    {
                        if has_scr && !any_scr && name.local == script_atom {
                            any_scr = true;
                        }
                        out.push(id.raw() as i32);
                    }
                }
                Some((out, any_scr))
            }
            DirectSel::Pair(anc, child, is_child) => {
                let (child_tag, child_cls) = match child {
                    DirectAtom::Class(c) => (None, c),
                    DirectAtom::TagClass(t, c) => (Some(t), c),
                    DirectAtom::Tag(_) => return None,
                };
                let mut out = QsaHits::new();
                let Some(cands) = map.get(child_cls) else {
                    return Some((out, false));
                };
                if cands.len().saturating_mul(8) > dom_len {
                    return None;
                }
                let ap = anc.prepare();
                let child_ta = child_tag.map(super::direct::intern_local_name_fast);
                let mut any_scr = false;
                for &id in cands {
                    let Some(Some(node)) = nodes.get(id.index()) else {
                        continue;
                    };
                    let NodeData::Element { name, .. } = &node.data else {
                        continue;
                    };
                    if let Some(ref ta) = child_ta
                        && name.local != *ta
                    {
                        continue;
                    }
                    let ok = if is_child {
                        node.parent
                            .and_then(|p| rv.get(p))
                            .is_some_and(|pn| matches_prepared_atom(pn, &ap))
                    } else {
                        let mut cur_p = node.parent;
                        let mut hit = false;
                        while let Some(p) = cur_p {
                            let Some(pn) = rv.get(p) else { break };
                            if matches_prepared_atom(pn, &ap) {
                                hit = true;
                                break;
                            }
                            cur_p = pn.parent;
                        }
                        hit
                    };
                    if ok {
                        if has_scr && !any_scr && name.local == script_atom {
                            any_scr = true;
                        }
                        out.push(id.raw() as i32);
                    }
                }
                Some((out, any_scr))
            }
            _ => None,
        }
    }

    /// Attempt a coalesced multi-class single-pass scan when the same `root`
    /// queried `>= 2` distinct `.class` selectors in the previous epoch.
    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn try_coalesced_class_qsa(
        &mut self,
        rv: &DomReadView<'_>,
        root: NodeId,
        tree_id: u64,
        mut_epoch: u64,
        struct_epoch: (u64, u64),
        is_quirks: bool,
        sel_bytes: &[u8],
        sel_hash: u64,
        cls: &str,
    ) -> Option<(QsaHits, bool)> {
        self.qsa
            .record_sticky_class(tree_id, mut_epoch, root.raw(), sel_hash, sel_bytes);
        let (sibs, nsibs) = self
            .qsa
            .piggyback_siblings(tree_id, root.raw(), sel_hash, sel_bytes);
        if nsibs == 0 {
            return None;
        }
        let mut out0 = QsaHits::new();
        if nsibs == 1 {
            let (sbuf, slen, shash) = sibs[0];
            let sbytes = &sbuf[..usize::from(slen)];
            let scls = std::str::from_utf8(&sbytes[1..]).ok()?;
            let mut out1 = Vec::new();
            let (scr0, scr1, visited) =
                walk_elem_raw_2class(rv, root, cls, scls, &mut out0, &mut out1);
            self.qsa.note_walk_size(tree_id, root.raw(), visited);
            self.qsa.store(
                tree_id,
                mut_epoch,
                struct_epoch,
                is_quirks,
                root.raw(),
                shash,
                sbytes,
                false,
                scr1,
                &out1,
            );
            return Some((out0, scr0));
        }
        let mut sib_strs = [""; STICKY_MAX - 1];
        for i in 0..nsibs {
            let (ref sbuf, slen, _) = sibs[i];
            sib_strs[i] = std::str::from_utf8(&sbuf[1..usize::from(slen)]).ok()?;
        }
        let mut outs = [Vec::new(), Vec::new(), Vec::new()];
        let mut scrs = [false; STICKY_MAX - 1];
        let (scr0, visited) = walk_elem_raw_multi_class(
            rv,
            root,
            cls,
            &sib_strs[..nsibs],
            &mut out0,
            &mut outs[..nsibs],
            &mut scrs[..nsibs],
        );
        self.qsa.note_walk_size(tree_id, root.raw(), visited);
        for i in 0..nsibs {
            let (ref sbuf, slen, shash) = sibs[i];
            self.qsa.store(
                tree_id,
                mut_epoch,
                struct_epoch,
                is_quirks,
                root.raw(),
                shash,
                &sbuf[..usize::from(slen)],
                false,
                scrs[i],
                &outs[i],
            );
        }
        Some((out0, scr0))
    }
}

thread_local! {
    static QUERY_ACCEL_TLS: RefCell<QueryAccelCaches> = const { RefCell::new(QueryAccelCaches::new()) };
}

/// Run `f` against the single TLS `QueryAccelCaches` fallback (used only by
/// direct Rust callers outside a V8 realm).
#[inline]
pub(super) fn with_tls_accel<R>(f: impl FnOnce(&mut QueryAccelCaches) -> R) -> Option<R> {
    QUERY_ACCEL_TLS.with(|c| c.try_borrow_mut().ok().map(|mut g| f(&mut g)))
}

#[inline]
fn fmt_u32_ascii(mut n: u32, buf: &mut [u8; 16]) -> &[u8] {
    let mut i = 16usize;
    loop {
        i -= 1;
        buf[i] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            return &buf[i..];
        }
    }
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
    use crate::webidl::core::v8_util;
    let nl: Local<'s, v8::Value> = if (elems.is_empty() || elems.len() > 8)
        && let Some(nl_obj) =
            super::super::collections_api::try_build_static_nodelist_native(scope, global, elems)
    {
        nl_obj.into()
    } else if v8_util::priv_get(scope, global, b"diting#g:mkCollection").is_some()
        && let Some(nl_obj) = super::super::dom_shims_events::alloc_nodelist_obj(scope, global)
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
        let len_pk = v8_util::priv_key_bytes(scope, b"diting#static-nl-len");
        let items_pk = v8_util::priv_key_bytes(scope, b"diting#static-nl-items");
        let _ = nl_obj.set_private(
            scope,
            len_pk,
            v8::Integer::new_from_unsigned(scope, len).into(),
        );
        let _ = nl_obj.set_private(scope, items_pk, items_copy.into());
        nl_obj.into()
    } else {
        let out = v8::Array::new_with_elements(scope, elems);
        let k = v8_util::istr(scope, b"_nodeList");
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
