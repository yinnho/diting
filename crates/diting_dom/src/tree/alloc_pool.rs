//! O(1) topology-stamped parent-root cache (`ParentRootCache`) and bounded
//! per-`DomTree` recycling pool (`DomNodeBufPool`) for `String` and
//! `Vec<Attribute>` buffers.
//!
//! Turns repeated ancestor-root / `is_connected` walks under shared containers
//! (e.g. `React-Stockcharts-SVG` `<g>` groups, `TodoMVC-Svelte`/`Angular`
//! Complex-DOM insertions/deletions, and live `HTMLCollection` owner walks)
//! into O(1) direct-mapped cache hits, preserving hot parent entries across
//! detached-leaf/subtree attaches, detaches, and bulk frees.

use std::cell::{Cell, RefCell};

use super::{Attribute, DomTree, DomTreeInner, NodeData, NodeId};

/// Nonzero monotonic parent/shadow-link topology counter occupying the low
/// 62 bits so `0` denotes an empty `ParentRootCache` entry and bits 62–63
/// carry `(inside_style, crossed_shadow)` for zero-TLS `ancestor_info_inner`.
const TOPO_MASK: u64 = (1u64 << 62) - 1;
const FLAG_INSIDE_STYLE: u64 = 1u64 << 62;
const FLAG_CROSSED_SHADOW: u64 = 1u64 << 63;

const PARENT_CACHE_SLOTS: usize = 16;

/// Bounded per-`DomTree` recycling limits (worst-case ~1.15 MiB per active
/// `innerHTML` tree, zero overhead on trees that never invoke `fast_html_parse`,
/// cleared on `DomTree` drop and on `compact_trailing_none_slots(_, true)`).
/// Sized to span an entire V8 Minor Scavenge interval (~10 full 100-item
/// TodoMVC renders) so burst GC frees stay pooled across subsequent renders
/// instead of thrashing `mi_free` -> `mi_malloc`.
pub const POOL_STR16_CAP: usize = 8_192;
pub const POOL_STR32_CAP: usize = 16_384;
pub const POOL_STR64_CAP: usize = 2_048;
pub const POOL_ATTRS2_CAP: usize = 4_096;
pub const POOL_ATTRS3_CAP: usize = 1_024;

/// Bounded per-`DomTree` buffer pool recycling `String` and `Vec<Attribute>`
/// allocations between `free_detached_subtrees_bulk_stats` and
/// `fast_html_parse`, eliminating mimalloc `mi_malloc`/`mi_free`/`madvise`
/// churn on repeated `innerHTML` replacement cycles (`TodoMVC-jQuery`,
/// `ES6-Webpack-Complex-DOM`).
///
/// Capacity invariants (enforced on every push):
/// - `str_16`: every entry has `len == 0` and `8 <= capacity < 32`
/// - `str_32`: every entry has `len == 0` and `32 <= capacity < 64`
/// - `str_64`: every entry has `len == 0` and `64 <= capacity <= 128`
/// - `attrs_2`: every entry has `len == 0` and `capacity == 2`
/// - `attrs_3`: every entry has `len == 0` and `3 <= capacity <= 8`
#[derive(Default)]
pub(crate) struct DomNodeBufPool {
    /// Flipped to `true` once `take_node_buf_pool` is invoked (i.e. this tree
    /// uses `fast_html_parse`), keeping `bulk_free_fast` zero-overhead on trees
    /// built purely via `createElement`.
    pub(crate) enabled: bool,
    pub(crate) str_16: Vec<String>,
    pub(crate) str_32: Vec<String>,
    pub(crate) str_64: Vec<String>,
    pub(crate) attrs_2: Vec<Vec<Attribute>>,
    pub(crate) attrs_3: Vec<Vec<Attribute>>,
}

impl DomNodeBufPool {
    #[inline(always)]
    pub(crate) fn is_all_full(&self) -> bool {
        self.str_16.len() >= POOL_STR16_CAP
            && self.str_32.len() >= POOL_STR32_CAP
            && self.str_64.len() >= POOL_STR64_CAP
            && self.attrs_2.len() >= POOL_ATTRS2_CAP
            && self.attrs_3.len() >= POOL_ATTRS3_CAP
    }

    #[inline(always)]
    pub(crate) fn recycle_string(&mut self, mut s: String) {
        let cap = s.capacity();
        if cap >= 32 {
            if cap < 64 {
                if self.str_32.len() < POOL_STR32_CAP {
                    s.clear();
                    self.str_32.push(s);
                }
            } else if cap <= 128 && self.str_64.len() < POOL_STR64_CAP {
                s.clear();
                self.str_64.push(s);
            }
        } else if cap >= 8 && self.str_16.len() < POOL_STR16_CAP {
            s.clear();
            self.str_16.push(s);
        }
    }

    /// Single-pass attribute drain & buffer recycling: moves each `Attribute`
    /// out via `ptr::read` after setting `len = 0` so `a.name` drops inline
    /// and `a.value` recycles into `str_16`/`str_32`/`str_64` with zero dead
    /// `String::new()` stores and zero second `Vec::clear()` pass.
    #[inline(always)]
    pub(crate) fn recycle_attrs_mut(&mut self, attrs: &mut Vec<Attribute>) {
        let cap = attrs.capacity();
        if cap == 0 {
            return;
        }
        let len = attrs.len();
        if len != 0 {
            let ptr = attrs.as_mut_ptr();
            // SAFETY: `attrs[0..len]` are initialized; setting `len = 0` first
            // guarantees no element can be double-dropped even on OOM unwind,
            // and every element is read out and either dropped or recycled below.
            unsafe {
                attrs.set_len(0);
                for i in 0..len {
                    let a = std::ptr::read(ptr.add(i));
                    drop(a.name);
                    self.recycle_string(a.value);
                }
            }
        }
        if cap == 2 {
            if self.attrs_2.len() < POOL_ATTRS2_CAP {
                self.attrs_2.push(std::mem::take(attrs));
            }
        } else if (3..=8).contains(&cap) && self.attrs_3.len() < POOL_ATTRS3_CAP {
            self.attrs_3.push(std::mem::take(attrs));
        }
    }

    #[inline(always)]
    pub(crate) fn recycle_node_data(&mut self, data: &mut NodeData) {
        match data {
            NodeData::Element { attrs, .. } if attrs.capacity() != 0 => {
                self.recycle_attrs_mut(attrs);
            }
            NodeData::Text { contents } | NodeData::Comment { contents }
                if contents.capacity() >= 8 =>
            {
                self.recycle_string(std::mem::take(contents));
            }
            _ => {}
        }
    }

    #[inline]
    pub(crate) fn drain_into(
        &mut self,
        str_32: &mut Vec<String>,
        str_64: &mut Vec<String>,
        attrs_2: &mut Vec<Vec<Attribute>>,
        attrs_3: &mut Vec<Vec<Attribute>>,
    ) {
        self.enabled = true;
        #[inline(always)]
        fn move_vec<T>(src: &mut Vec<T>, dst: &mut Vec<T>, cap: usize) {
            if src.is_empty() {
                return;
            }
            if dst.is_empty() {
                std::mem::swap(src, dst);
            } else {
                let room = cap.saturating_sub(dst.len());
                if room > 0 {
                    let take = src.len().min(room);
                    let start = src.len() - take;
                    dst.extend(src.drain(start..));
                }
            }
        }
        move_vec(&mut self.str_32, str_32, POOL_STR32_CAP);
        move_vec(&mut self.str_64, str_64, POOL_STR64_CAP);
        move_vec(&mut self.attrs_2, attrs_2, POOL_ATTRS2_CAP);
        move_vec(&mut self.attrs_3, attrs_3, POOL_ATTRS3_CAP);
    }

    #[inline]
    pub(crate) fn return_from(
        &mut self,
        str_32: &mut Vec<String>,
        str_64: &mut Vec<String>,
        attrs_2: &mut Vec<Vec<Attribute>>,
        attrs_3: &mut Vec<Vec<Attribute>>,
    ) {
        #[inline(always)]
        fn merge_back<T>(src: &mut Vec<T>, dst: &mut Vec<T>, cap: usize) {
            if src.is_empty() {
                return;
            }
            if dst.is_empty() && src.len() <= cap {
                std::mem::swap(src, dst);
            } else {
                let room = cap.saturating_sub(dst.len());
                if room > 0 {
                    let take = src.len().min(room);
                    let start = src.len() - take;
                    dst.extend(src.drain(start..));
                }
                src.clear();
            }
        }
        merge_back(str_32, &mut self.str_32, POOL_STR32_CAP);
        merge_back(str_64, &mut self.str_64, POOL_STR64_CAP);
        merge_back(attrs_2, &mut self.attrs_2, POOL_ATTRS2_CAP);
        merge_back(attrs_3, &mut self.attrs_3, POOL_ATTRS3_CAP);
    }

    #[inline]
    pub(crate) fn drain_small_into(&mut self, str_16: &mut Vec<String>) {
        self.enabled = true;
        if self.str_16.is_empty() {
            return;
        }
        if str_16.is_empty() {
            std::mem::swap(&mut self.str_16, str_16);
        } else {
            let room = POOL_STR16_CAP.saturating_sub(str_16.len());
            if room > 0 {
                let take = self.str_16.len().min(room);
                let start = self.str_16.len() - take;
                str_16.extend(self.str_16.drain(start..));
            }
        }
    }

    #[inline]
    pub(crate) fn return_small_from(&mut self, str_16: &mut Vec<String>) {
        if str_16.is_empty() {
            return;
        }
        if self.str_16.is_empty() && str_16.len() <= POOL_STR16_CAP {
            std::mem::swap(str_16, &mut self.str_16);
        } else {
            let room = POOL_STR16_CAP.saturating_sub(self.str_16.len());
            if room > 0 {
                let take = str_16.len().min(room);
                let start = str_16.len() - take;
                self.str_16.extend(str_16.drain(start..));
            }
            str_16.clear();
        }
    }

    pub(crate) fn clear_and_shrink(&mut self) {
        self.str_16.clear();
        self.str_16.shrink_to_fit();
        self.str_32.clear();
        self.str_32.shrink_to_fit();
        self.str_64.clear();
        self.str_64.shrink_to_fit();
        self.attrs_2.clear();
        self.attrs_2.shrink_to_fit();
        self.attrs_3.clear();
        self.attrs_3.shrink_to_fit();
    }
}

impl DomTree {
    /// Enable bounded `String` / `Vec<Attribute>` buffer recycling into this
    /// tree's pool (used before pre-draining GC prior to `fast_html_parse` so
    /// even the first pre-drain populates the pool).
    #[inline]
    pub fn enable_node_buf_pool(&self) {
        if let Ok(inner) = self.inner.try_borrow()
            && let Ok(mut p) = inner.fast_aux.parent_root_cache.buf_pool.try_borrow_mut()
        {
            p.enabled = true;
        }
    }

    /// Snapshot count of recycled short strings (`8 <= cap < 32`) currently
    /// buffered in this tree's `str_16` pool bucket.
    #[inline]
    pub fn node_buf_pool_small_len(&self) -> usize {
        if let Ok(inner) = self.inner.try_borrow()
            && let Ok(p) = inner.fast_aux.parent_root_cache.buf_pool.try_borrow()
        {
            return p.str_16.len();
        }
        0
    }

    /// Move recycled short `String` buffers (`8 <= cap < 32`, `len == 0`) out
    /// of this tree's pool into `str_16` (O(1) swap when `str_16` is empty).
    #[inline]
    pub fn take_node_buf_pool_small(&self, str_16: &mut Vec<String>) {
        if let Ok(inner) = self.inner.try_borrow()
            && let Ok(mut p) = inner.fast_aux.parent_root_cache.buf_pool.try_borrow_mut()
        {
            p.drain_small_into(str_16);
        }
    }

    /// Return leftover short `String` buffers (`8 <= cap < 32`, `len == 0`)
    /// back into this tree's bounded `str_16` pool.
    #[inline]
    pub fn return_node_buf_pool_small(&self, str_16: &mut Vec<String>) {
        if let Ok(inner) = self.inner.try_borrow()
            && let Ok(mut p) = inner.fast_aux.parent_root_cache.buf_pool.try_borrow_mut()
        {
            p.return_small_from(str_16);
        } else {
            str_16.clear();
        }
    }

    /// Snapshot `(str_32, str_64, attrs_2, attrs_3)` counts currently buffered
    /// in this tree's recycling pool.
    #[inline]
    pub fn node_buf_pool_lens(&self) -> (usize, usize, usize, usize) {
        if let Ok(inner) = self.inner.try_borrow()
            && let Ok(p) = inner.fast_aux.parent_root_cache.buf_pool.try_borrow()
        {
            return (
                p.str_32.len(),
                p.str_64.len(),
                p.attrs_2.len(),
                p.attrs_3.len(),
            );
        }
        (0, 0, 0, 0)
    }

    /// Move bounded recycled `String` and `Vec<Attribute>` buffers out of this
    /// tree's pool into caller scratch vectors (O(1) swap when scratch is empty).
    #[inline]
    pub fn take_node_buf_pool(
        &self,
        str_32: &mut Vec<String>,
        str_64: &mut Vec<String>,
        attrs_2: &mut Vec<Vec<Attribute>>,
        attrs_3: &mut Vec<Vec<Attribute>>,
    ) {
        if let Ok(inner) = self.inner.try_borrow()
            && let Ok(mut p) = inner.fast_aux.parent_root_cache.buf_pool.try_borrow_mut()
        {
            p.drain_into(str_32, str_64, attrs_2, attrs_3);
        }
    }

    /// Return leftover recycled `String` and `Vec<Attribute>` buffers back into
    /// this tree's bounded pool (dropping any excess beyond pool limits).
    #[inline]
    pub fn return_node_buf_pool(
        &self,
        str_32: &mut Vec<String>,
        str_64: &mut Vec<String>,
        attrs_2: &mut Vec<Vec<Attribute>>,
        attrs_3: &mut Vec<Vec<Attribute>>,
    ) {
        if let Ok(inner) = self.inner.try_borrow()
            && let Ok(mut p) = inner.fast_aux.parent_root_cache.buf_pool.try_borrow_mut()
        {
            p.return_from(str_32, str_64, attrs_2, attrs_3);
        } else {
            str_32.clear();
            str_64.clear();
            attrs_2.clear();
            attrs_3.clear();
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct LinkTopoGen(u64);

impl Default for LinkTopoGen {
    #[inline]
    fn default() -> Self {
        Self(1)
    }
}

impl LinkTopoGen {
    #[inline(always)]
    pub(crate) fn get(self) -> u64 {
        self.0
    }

    #[inline(always)]
    pub(crate) fn bump(&mut self, cache: &ParentRootCache) {
        let next = self.0.wrapping_add(1) & TOPO_MASK;
        if next == 0 {
            self.0 = 1;
            cache.clear();
        } else {
            self.0 = next;
        }
    }
}

/// 16-slot direct-mapped cache `(topo_and_flags, parent_id, shadow_including_root)`
/// turning repeated `is_connected`, `set_plain_attr_fast`, and
/// `ancestor_info_inner` walks under shared containers into zero-TLS O(1)
/// lookups (256 bytes total, shared across all three callers), plus the
/// per-`DomTree` bounded [`DomNodeBufPool`].
pub(crate) struct ParentRootCache {
    slots: [Cell<(u64, NodeId, NodeId)>; PARENT_CACHE_SLOTS],
    pub(crate) buf_pool: RefCell<DomNodeBufPool>,
}

impl Default for ParentRootCache {
    #[inline]
    fn default() -> Self {
        Self {
            slots: [const { Cell::new((0, NodeId(0), NodeId(0))) }; PARENT_CACHE_SLOTS],
            buf_pool: RefCell::new(DomNodeBufPool::default()),
        }
    }
}

impl ParentRootCache {
    #[inline]
    pub(crate) fn clear(&self) {
        for s in &self.slots {
            s.set((0, NodeId(0), NodeId(0)));
        }
    }

    #[inline(always)]
    fn slot_idx(parent: NodeId) -> usize {
        let idx = parent.index();
        (idx ^ (idx >> 4)) & (PARENT_CACHE_SLOTS - 1)
    }

    /// Invalidate only the single cache slot for `node` (sound whenever `node`
    /// has no light children and is not a shadow host, since no other node can
    /// have `node` on its shadow-including ancestor chain).
    #[inline(always)]
    pub(crate) fn invalidate_node(&self, node: NodeId) {
        let slot = Self::slot_idx(node);
        let (_, cached_p, _) = self.slots[slot].get();
        if cached_p == node {
            self.slots[slot].set((0, NodeId(0), NodeId(0)));
        }
    }

    /// Invalidate every slot whose shadow-including root was `detached_root`
    /// (sound whenever `detached_root` had `parent == None` and was not a
    /// `ShadowRoot` immediately before linking: every cached inclusive
    /// shadow-including descendant of `detached_root` had `cached_root == detached_root`).
    #[inline]
    pub(crate) fn invalidate_detached_root(&self, topo: u64, detached_root: NodeId) {
        for s in &self.slots {
            let (g, cached_p, cached_root) = s.get();
            if (g & TOPO_MASK) == topo
                && (cached_root == detached_root || cached_p == detached_root)
            {
                s.set((0, NodeId(0), NodeId(0)));
            }
        }
    }

    #[inline(always)]
    fn save_valid(&self, topo: u64, node: NodeId) -> Option<(u64, NodeId, NodeId)> {
        let slot = Self::slot_idx(node);
        let (g, cached_p, cached_root) = self.slots[slot].get();
        ((g & TOPO_MASK) == topo && cached_p == node).then_some((
            g & !TOPO_MASK,
            cached_p,
            cached_root,
        ))
    }

    #[inline(always)]
    fn restore_with_topo(&self, new_topo: u64, saved: (u64, NodeId, NodeId)) {
        let slot = Self::slot_idx(saved.1);
        self.slots[slot].set((new_topo | saved.0, saved.1, saved.2));
    }
}

/// Maintain `ParentRootCache` soundness after attaching a previously detached,
/// non-`ShadowRoot` node `child_id` under a parent, WITHOUT bumping
/// `link_topo_gen` so parent/grandparent entries stay 100% hot across
/// `Adding100Items` loops.
#[inline]
pub(crate) fn on_detached_child_linked(inner: &mut DomTreeInner, child_id: NodeId) {
    inner.fast_aux.bump_elem_tree();
    let is_plain_leaf = inner
        .nodes
        .get(child_id.index())
        .and_then(Option::as_ref)
        .is_some_and(|n| n.first_child.is_none())
        && (inner.shadow_roots_by_host.is_empty()
            || !inner.shadow_roots_by_host.contains_key(&child_id));
    if is_plain_leaf {
        inner.fast_aux.parent_root_cache.invalidate_node(child_id);
    } else {
        let topo = inner.fast_aux.link_topo_gen.get();
        inner
            .fast_aux
            .parent_root_cache
            .invalidate_detached_root(topo, child_id);
    }
}

/// Maintain `ParentRootCache` soundness after unlinking `child_id` from
/// `parent_id`: childless non-shadow leaves only invalidate `child_id`'s single
/// slot, while non-leaf detaches bump `link_topo_gen` and re-stamp already-valid
/// `parent_id` and `parent_id.parent` entries (acyclic DOM guarantees neither
/// lies inside `child_id`'s subtree), keeping `DeletingAllItems` 100% hot.
#[inline]
pub(crate) fn on_child_unlinked(inner: &mut DomTreeInner, parent_id: NodeId, child_id: NodeId) {
    inner.fast_aux.bump_elem_tree();
    let is_plain_leaf = inner
        .nodes
        .get(child_id.index())
        .and_then(Option::as_ref)
        .is_some_and(|n| n.first_child.is_none())
        && (inner.shadow_roots_by_host.is_empty()
            || !inner.shadow_roots_by_host.contains_key(&child_id));
    if is_plain_leaf {
        inner.fast_aux.parent_root_cache.invalidate_node(child_id);
        return;
    }
    bump_topo_preserving_parent(inner, parent_id);
}

/// Maintain `ParentRootCache` soundness after replacing children under `target`
/// with freshly allocated nodes: if `target` previously had no children, zero
/// invalidation is needed; otherwise bump `link_topo_gen` while preserving
/// `target` and `target.parent`.
#[inline]
pub(crate) fn on_children_replaced_under(
    inner: &mut DomTreeInner,
    target: NodeId,
    had_old_children: bool,
) {
    inner.fast_aux.bump_elem_tree();
    if !had_old_children {
        return;
    }
    bump_topo_preserving_parent(inner, target);
}

#[inline]
fn bump_topo_preserving_parent(inner: &mut DomTreeInner, parent_id: NodeId) {
    let old_topo = inner.fast_aux.link_topo_gen.get();
    let gp = inner
        .nodes
        .get(parent_id.index())
        .and_then(Option::as_ref)
        .and_then(|n| n.parent);
    let saved_p = inner
        .fast_aux
        .parent_root_cache
        .save_valid(old_topo, parent_id);
    let saved_gp = gp.and_then(|g| inner.fast_aux.parent_root_cache.save_valid(old_topo, g));
    inner.fast_aux.bump_link_topo();
    let new_topo = inner.fast_aux.link_topo_gen.get();
    if let Some(sp) = saved_p {
        inner
            .fast_aux
            .parent_root_cache
            .restore_with_topo(new_topo, sp);
    }
    if let Some(sgp) = saved_gp {
        inner
            .fast_aux
            .parent_root_cache
            .restore_with_topo(new_topo, sgp);
    }
}

/// Maintain `ParentRootCache` soundness after `free_detached_subtrees_bulk_stats`
/// frees whole detached subtrees: if any shadow topology changed, bump
/// `link_topo_gen`; otherwise prune only slots referencing freed nodes so live
/// parent entries stay hot across GC sweeps.
#[inline]
pub(crate) fn on_fragment_spliced(inner: &mut DomTreeInner, frag_id: NodeId) {
    inner.fast_aux.bump_elem_tree();
    let topo = inner.fast_aux.link_topo_gen.get();
    inner
        .fast_aux
        .parent_root_cache
        .invalidate_detached_root(topo, frag_id);
}

#[inline]
pub(crate) fn on_detached_subtrees_freed(inner: &mut DomTreeInner, sac_dirty: bool) {
    if sac_dirty {
        inner.fast_aux.bump_link_topo();
        return;
    }
    let topo = inner.fast_aux.link_topo_gen.get();
    for s in &inner.fast_aux.parent_root_cache.slots {
        let (g, cached_p, cached_root) = s.get();
        if (g & TOPO_MASK) == topo
            && (!super::dirty_bits::is_live_slot(inner, cached_p)
                || !super::dirty_bits::is_live_slot(inner, cached_root))
        {
            s.set((0, NodeId(0), NodeId(0)));
        }
    }
}

/// Compute `(shadow_including_root, inside_style, crossed_shadow)` for `start`
/// (inclusive of `start` itself for `inside_style`) using `DomFastAux`'s
/// 8-slot zero-TLS `ParentRootCache`, keyed by `link_topo_gen`.
#[inline(always)]
pub(crate) fn parent_ancestor_info_cached(
    inner: &DomTreeInner,
    start: NodeId,
) -> (NodeId, bool, bool) {
    let doc = inner.document;
    if start == doc {
        return (doc, false, false);
    }
    let topo = inner.fast_aux.link_topo_gen.get();
    let slot = ParentRootCache::slot_idx(start);
    let (g, cached_p, cached_root) = inner.fast_aux.parent_root_cache.slots[slot].get();
    if (g & TOPO_MASK) == topo && cached_p == start {
        return (
            cached_root,
            (g & FLAG_INSIDE_STYLE) != 0,
            (g & FLAG_CROSSED_SHADOW) != 0,
        );
    }
    parent_ancestor_info_miss(inner, start, doc, topo, slot)
}

#[cold]
#[inline(never)]
fn parent_ancestor_info_miss(
    inner: &DomTreeInner,
    start: NodeId,
    doc: NodeId,
    topo: u64,
    slot: usize,
) -> (NodeId, bool, bool) {
    let nodes = inner.nodes.as_slice();
    let cap = nodes.len();
    let has_shadow = !inner.shadow_roots.is_empty();
    let mut cur = start;
    let mut inside_style = false;
    let mut crossed_shadow = false;
    let mut steps = 0usize;
    if !has_shadow {
        while steps <= cap {
            steps += 1;
            let idx = cur.index();
            if idx >= cap {
                break;
            }
            // SAFETY: `idx < cap == nodes.len()`.
            let Some(n) = (unsafe { nodes.get_unchecked(idx) }).as_ref() else {
                break;
            };
            if !inside_style && super::style_epoch::is_style_element(n) {
                inside_style = true;
            }
            let Some(p) = n.parent else {
                break;
            };
            cur = p;
            if cur == doc {
                break;
            }
        }
    } else {
        while steps <= cap {
            steps += 1;
            let Some(n) = nodes.get(cur.index()).and_then(Option::as_ref) else {
                break;
            };
            if !inside_style && super::style_epoch::is_style_element(n) {
                inside_style = true;
            }
            if let Some(p) = n.parent {
                cur = p;
                if cur == doc {
                    break;
                }
                continue;
            }
            if let Some(sr) = inner.shadow_roots.get(&cur) {
                crossed_shadow = true;
                cur = sr.host;
                if cur == doc {
                    break;
                }
                continue;
            }
            break;
        }
    }
    let packed = topo
        | if inside_style { FLAG_INSIDE_STYLE } else { 0 }
        | if crossed_shadow {
            FLAG_CROSSED_SHADOW
        } else {
            0
        };
    inner.fast_aux.parent_root_cache.slots[slot].set((packed, start, cur));
    (cur, inside_style, crossed_shadow)
}

/// Compute the shadow-including root of `start` using `inner.fast_aux.parent_root_cache`,
/// keyed by `inner.fast_aux.link_topo_gen`.
#[inline(always)]
pub(crate) fn root_of_parent_cached(inner: &DomTreeInner, start: NodeId) -> NodeId {
    parent_ancestor_info_cached(inner, start).0
}

/// Fast O(1)-cached shadow-including connectivity check for `DomTree::is_connected_inner`.
#[inline(always)]
pub(crate) fn is_connected_cached(inner: &DomTreeInner, node: NodeId) -> bool {
    let doc = inner.document;
    if node == doc {
        return true;
    }
    let Some(n) = inner.nodes.get(node.index()).and_then(Option::as_ref) else {
        return false;
    };
    if let Some(p) = n.parent {
        return root_of_parent_cached(inner, p) == doc;
    }
    if !inner.shadow_roots.is_empty()
        && let Some(sr) = inner.shadow_roots.get(&node)
    {
        return root_of_parent_cached(inner, sr.host) == doc;
    }
    false
}

/// Fast O(1)-cached shadow-including root of `node` (returns `node` itself when
/// detached root).
#[inline(always)]
pub(crate) fn root_of_node_cached(inner: &DomTreeInner, node: NodeId) -> NodeId {
    let doc = inner.document;
    if node == doc {
        return doc;
    }
    let Some(n) = inner.nodes.get(node.index()).and_then(Option::as_ref) else {
        return node;
    };
    if let Some(p) = n.parent {
        return root_of_parent_cached(inner, p);
    }
    if !inner.shadow_roots.is_empty()
        && let Some(sr) = inner.shadow_roots.get(&node)
    {
        return root_of_parent_cached(inner, sr.host);
    }
    node
}

#[cfg(test)]
mod tests {
    use super::super::DomTree;
    use diting_html5ever::local_name;

    #[test]
    fn parent_root_cache_tracks_attach_detach_and_shadow_moves() {
        let tree = DomTree::new();
        let doc = tree.document();
        let html = tree.new_plain_html_element(local_name!("html"), false);
        let g = tree.new_plain_html_element(local_name!("g"), false);
        let r1 = tree.new_plain_html_element(local_name!("rect"), false);
        let r2 = tree.new_plain_html_element(local_name!("rect"), false);
        tree.append_child(html, g);
        tree.append_child(g, r1);
        tree.append_child(g, r2);

        // Detached iframe-like subtree.
        assert!(!tree.is_connected(r1));
        assert!(!tree.is_connected(r2));
        assert_eq!(tree.read_view().root_of_fast(r1), html);
        assert_eq!(tree.read_view().root_of_fast(r2), html);

        // Connect html to doc -> cache invalidates immediately.
        tree.append_child(doc, html);
        assert!(tree.is_connected(r1));
        assert!(tree.is_connected(r2));
        assert_eq!(tree.read_view().root_of_fast(r1), doc);

        // Detach g -> cache invalidates immediately.
        tree.detach(g);
        assert!(!tree.is_connected(r1));
        assert!(!tree.is_connected(r2));
        assert_eq!(tree.read_view().root_of_fast(r2), g);

        // Shadow root attach/detach invalidates cache too.
        let host = tree.new_plain_html_element(local_name!("div"), false);
        tree.append_child(html, host);
        let sr = tree
            .attach_shadow_root(host, crate::ShadowRootMode::Open)
            .unwrap();
        tree.append_child(sr, g);
        assert!(tree.is_connected(r1));
        assert!(tree.is_connected(r2));
        tree.detach(host);
        assert!(!tree.is_connected(r1));
        assert!(!tree.is_connected(r2));
    }

    #[test]
    fn parent_root_cache_stays_hot_across_complex_dom_adds_and_deletes() {
        let tree = DomTree::new();
        let doc = tree.document();
        let mut cur = tree.new_plain_html_element(local_name!("html"), false);
        tree.append_child(doc, cur);
        for _ in 0..18 {
            let d = tree.new_plain_html_element(local_name!("div"), false);
            tree.append_child(cur, d);
            cur = d;
        }
        let section = cur;
        let ul = tree.new_plain_html_element(local_name!("ul"), false);
        tree.append_child(section, ul);
        let anchor = tree.new_node(super::NodeData::Comment {
            contents: "anchor".into(),
        });
        tree.append_child(ul, anchor);

        // Prime cache for `ul` and `section` (`ul.parent`).
        assert!(tree.is_connected(anchor));
        let topo0 = tree.inner.borrow().fast_aux.link_topo_gen.get();

        // 1) Inserting 100 detached `<li><div><label>txt</label></div></li>` via `insert_before`
        //    must NEVER bump `link_topo_gen` and must keep all connectivity queries exact.
        let mut lis = Vec::new();
        for i in 0..100 {
            let li = tree.new_plain_html_element(local_name!("li"), false);
            let div = tree.new_plain_html_element(local_name!("div"), false);
            let lbl = tree.new_plain_html_element(local_name!("label"), false);
            let txt = tree.new_node(super::NodeData::Text {
                contents: format!("todo {i}"),
            });
            tree.append_child(lbl, txt);
            tree.append_child(div, lbl);
            tree.append_child(li, div);
            assert!(!tree.is_connected(txt));
            assert_eq!(tree.read_view().root_of_fast(txt), li);
            tree.insert_before(anchor, li);
            assert!(tree.is_connected(txt));
            assert_eq!(tree.read_view().root_of_fast(txt), doc);
            lis.push((li, div, lbl, txt));
        }
        assert_eq!(
            tree.inner.borrow().fast_aux.link_topo_gen.get(),
            topo0,
            "detached leaf & subtree appends/insert_before must not bump link_topo_gen"
        );

        // 2) Splicing a DocumentFragment must keep `link_topo_gen` untouched and update descendants.
        let frag = tree.new_node(super::NodeData::DocumentFragment);
        let f_li = tree.new_plain_html_element(local_name!("li"), false);
        let f_sp = tree.new_plain_html_element(local_name!("span"), false);
        tree.append_child(f_li, f_sp);
        tree.append_child(frag, f_li);
        assert!(!tree.is_connected(f_sp));
        assert!(tree.splice_fragment_children(ul, frag));
        assert!(tree.is_connected(f_sp));
        assert_eq!(tree.inner.borrow().fast_aux.link_topo_gen.get(), topo0);

        // 3) Detaching all 100 `<li>` items (`DeletingAllItems`) preserves `section` in
        //    `ParentRootCache` while immediately invalidating detached descendants.
        for &(li, _, _, txt) in &lis {
            tree.detach(li);
            {
                let inner = tree.inner.borrow();
                let cur_topo = inner.fast_aux.link_topo_gen.get();
                assert!(
                    inner
                        .fast_aux
                        .parent_root_cache
                        .save_valid(cur_topo, section)
                        .is_some(),
                    "ul.parent (`section`) must remain hot in ParentRootCache right after non-leaf detach"
                );
            }
            assert!(!tree.is_connected(li));
            assert!(!tree.is_connected(txt));
            assert_eq!(tree.read_view().root_of_fast(txt), li);
            // Re-prime `section` if `is_connected(txt)` happened to hash-collide on its slot.
            assert!(tree.is_connected(anchor));
        }

        // 4) Detaching a childless leaf (`anchor`) must NOT bump `link_topo_gen`.
        let topo_before_leaf = tree.inner.borrow().fast_aux.link_topo_gen.get();
        tree.detach(anchor);
        assert!(!tree.is_connected(anchor));
        assert_eq!(
            tree.inner.borrow().fast_aux.link_topo_gen.get(),
            topo_before_leaf
        );

        // 5) `free_detached_subtrees_bulk` keeps live `section` hot while pruning dead entries.
        let roots: Vec<_> = lis.iter().map(|&(li, _, _, _)| li).collect();
        let topo_before_free = tree.inner.borrow().fast_aux.link_topo_gen.get();
        assert!(tree.free_detached_subtrees_bulk(&roots));
        assert_eq!(
            tree.inner.borrow().fast_aux.link_topo_gen.get(),
            topo_before_free
        );
        assert!(tree.is_connected(f_sp));
    }

    #[test]
    fn dom_node_buf_pool_recycles_within_caps_and_clears_on_shrink() {
        use super::{Attribute, NodeData};
        use diting_html5ever::{QualName, ns};

        let tree = DomTree::new();
        let (mut s32, mut s64, mut a2, mut a3) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        // Calling `take_node_buf_pool` enables recycling for this tree.
        tree.take_node_buf_pool(&mut s32, &mut s64, &mut a2, &mut a3);

        let mut roots = Vec::new();
        for i in 0..40usize {
            let mut v2 = Vec::with_capacity(2);
            let mut val32 = String::with_capacity(32);
            val32.push_str("view");
            v2.push(Attribute {
                name: QualName::new(None, ns!(), local_name!("class")),
                value: val32,
            });
            let mut v3 = Vec::with_capacity(3);
            let mut val64 = String::with_capacity(64);
            val64.push_str(&format!("da727230-2bc8-4f73-b0df-bfe6697a07{i:02}"));
            v3.push(Attribute {
                name: QualName::new(None, ns!(), local_name!("id")),
                value: val64,
            });
            let li = tree.new_node(NodeData::Element {
                name: QualName::new(None, ns!(html), local_name!("li")),
                attrs: v3,
                template_contents: None,
                mathml_annotation_xml_integration_point: false,
                live_value: None,
                live_checked: None,
                live_indeterminate: false,
            });
            let div = tree.new_node(NodeData::Element {
                name: QualName::new(None, ns!(html), local_name!("div")),
                attrs: v2,
                template_contents: None,
                mathml_annotation_xml_integration_point: false,
                live_value: None,
                live_checked: None,
                live_indeterminate: false,
            });
            let mut tstr = String::with_capacity(32);
            tstr.push_str("Something to do");
            let txt = tree.new_node(NodeData::Text { contents: tstr });
            tree.append_child(div, txt);
            tree.append_child(li, div);
            roots.push(li);
        }

        assert!(tree.free_detached_subtrees_bulk(&roots));
        tree.take_node_buf_pool(&mut s32, &mut s64, &mut a2, &mut a3);
        assert_eq!(s32.len(), 80);
        assert_eq!(s64.len(), 40);
        assert_eq!(a2.len(), 40);
        assert_eq!(a3.len(), 40);
        assert!(s32.iter().all(|s| s.is_empty() && s.capacity() >= 32));
        assert!(s64.iter().all(|s| s.is_empty() && s.capacity() >= 64));
        assert!(a2.iter().all(|v| v.is_empty() && v.capacity() == 2));
        assert!(a3.iter().all(|v| v.is_empty() && v.capacity() == 3));

        tree.return_node_buf_pool(&mut s32, &mut s64, &mut a2, &mut a3);
        assert!(s32.is_empty() && s64.is_empty() && a2.is_empty() && a3.is_empty());

        // `compact_trailing_none_slots(_, true)` releases 100% of pooled buffers.
        {
            let mut inner = tree.inner.borrow_mut();
            DomTree::compact_trailing_none_slots(&mut inner, true);
            let p = inner.fast_aux.parent_root_cache.buf_pool.get_mut();
            assert_eq!(p.str_32.capacity(), 0);
            assert_eq!(p.str_64.capacity(), 0);
            assert_eq!(p.attrs_2.capacity(), 0);
            assert_eq!(p.attrs_3.capacity(), 0);
        }
    }

    #[test]
    fn wave25e1_elem_tree_gen_and_unlink_children_subset_for_replace() {
        use super::{NodeData, NodeId};
        use diting_html5ever::LocalName;

        let tree = DomTree::new();
        let root = tree.new_plain_html_element(LocalName::from("html"), false);
        let ul = tree.new_plain_html_element(LocalName::from("ul"), false);
        tree.append_child(root, ul);

        let mk_txt = |s: &str| {
            tree.new_node(NodeData::Text {
                contents: s.to_string(),
            })
        };
        let parent_of = |id: NodeId| tree.with_node(id, |n| n.parent).flatten();

        let t0 = mk_txt(" ");
        let li0 = tree.new_plain_html_element(LocalName::from("li"), false);
        let t1 = mk_txt(" ");
        let li1 = tree.new_plain_html_element(LocalName::from("li"), false);
        let t2 = mk_txt(" ");
        for c in [t0, li0, t1, li1, t2] {
            tree.append_child(ul, c);
        }

        // Attribute writes and unrelated detached frees must NOT bump `elem_tree_gen`.
        let (eg0, _, _) = tree.hc_fast_stamp();
        let _ = tree.set_attribute_fast(li0, "class", "completed", false, false);
        let stray = tree.new_plain_html_element(LocalName::from("span"), false);
        assert!(tree.free_detached_subtrees_bulk(&[stray]));
        assert_eq!(tree.hc_fast_stamp().0, eg0);

        // Partial unlink removes only the wrapperless text nodes, preserving `li0` and `li1`.
        let actual_all =
            tree.unlink_children_subset_for_replace(ul, &[t0, t1, t2], false, Some((0, 0, false)));
        assert_eq!(actual_all, Some(false));
        assert!(tree.hc_fast_stamp().0 > eg0);
        assert_eq!(tree.children(ul), vec![li0, li1]);
        assert!(parent_of(t0).is_none());
        assert!(parent_of(t1).is_none());
        assert!(parent_of(t2).is_none());

        // Full unlink removes remaining `[li0, li1]` cleanly and updates child_count to 0.
        let eg1 = tree.hc_fast_stamp().0;
        let actual_all2 =
            tree.unlink_children_subset_for_replace(ul, &[li0, li1], true, Some((0, 0, false)));
        assert_eq!(actual_all2, Some(true));
        assert!(tree.hc_fast_stamp().0 > eg1);
        assert!(tree.children(ul).is_empty());
        assert!(parent_of(li0).is_none());
        assert!(parent_of(li1).is_none());
    }

    #[test]
    fn wave25_s2b_short_string_pool_str16_and_empty_attrs_recycling() {
        use super::{Attribute, NodeData};
        use diting_html5ever::{QualName, ns};

        let tree = DomTree::new();
        tree.enable_node_buf_pool();
        assert_eq!(tree.node_buf_pool_small_len(), 0);

        let mut roots = Vec::new();
        for _ in 0..25 {
            // Short attribute values with `8 <= cap < 32` (`"checkbox"`, `"completed"`)
            // plus a `< 8`-cap string (`"view"`) that must NOT enter `str_16` or `str_32`.
            let mut attrs = Vec::with_capacity(3);
            let mut s_cb = String::with_capacity(12);
            s_cb.push_str("checkbox");
            let mut s_comp = String::with_capacity(16);
            s_comp.push_str("completed");
            let mut s_tiny = String::with_capacity(4);
            s_tiny.push_str("view");
            attrs.push(Attribute {
                name: QualName::new(None, ns!(), local_name!("type")),
                value: s_cb,
            });
            attrs.push(Attribute {
                name: QualName::new(None, ns!(), local_name!("class")),
                value: s_comp,
            });
            attrs.push(Attribute {
                name: QualName::new(None, ns!(), local_name!("name")),
                value: s_tiny,
            });
            let el = tree.new_node(NodeData::Element {
                name: QualName::new(None, ns!(html), local_name!("input")),
                attrs,
                template_contents: None,
                mathml_annotation_xml_integration_point: false,
                live_value: None,
                live_checked: None,
                live_indeterminate: false,
            });
            // Element with an EMPTY `Vec<Attribute>` of capacity 2: must recycle into `attrs_2`!
            let empty_attr_el = tree.new_node(NodeData::Element {
                name: QualName::new(None, ns!(html), local_name!("div")),
                attrs: Vec::with_capacity(2),
                template_contents: None,
                mathml_annotation_xml_integration_point: false,
                live_value: None,
                live_checked: None,
                live_indeterminate: false,
            });
            // Short text node with `cap = 16` -> `str_16`; `cap = 32` -> `str_32`.
            let mut t16 = String::with_capacity(16);
            t16.push_str("todo item");
            let txt16 = tree.new_node(NodeData::Text { contents: t16 });
            let mut t32 = String::with_capacity(32);
            t32.push_str("longer pooled text");
            let txt32 = tree.new_node(NodeData::Text { contents: t32 });

            tree.append_child(empty_attr_el, el);
            tree.append_child(empty_attr_el, txt16);
            tree.append_child(empty_attr_el, txt32);
            roots.push(empty_attr_el);
        }

        assert!(tree.free_detached_subtrees_bulk(&roots));
        // 25 * (2 short attrs + 1 short text) = 75 short strings in `str_16`.
        assert_eq!(tree.node_buf_pool_small_len(), 75);
        // `str_32` MUST strictly preserve `cap >= 32` invariant (never receive `str_16`!).
        let (mut s32, mut s64, mut a2, mut a3) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        let mut s16 = Vec::new();
        tree.take_node_buf_pool(&mut s32, &mut s64, &mut a2, &mut a3);
        tree.take_node_buf_pool_small(&mut s16);
        assert_eq!(s16.len(), 75);
        assert!(
            s16.iter()
                .all(|s| s.is_empty() && (8..32).contains(&s.capacity()))
        );
        assert_eq!(s32.len(), 25);
        assert!(
            s32.iter()
                .all(|s| s.is_empty() && (32..64).contains(&s.capacity()))
        );
        assert_eq!(a2.len(), 25);
        assert!(a2.iter().all(|v| v.is_empty() && v.capacity() == 2));
        assert_eq!(a3.len(), 25);
        assert!(a3.iter().all(|v| v.is_empty() && v.capacity() == 3));

        tree.return_node_buf_pool_small(&mut s16);
        assert!(s16.is_empty());
        assert_eq!(tree.node_buf_pool_small_len(), 75);
        tree.return_node_buf_pool(&mut s32, &mut s64, &mut a2, &mut a3);

        // `compact_trailing_none_slots(_, true)` clears and shrinks `str_16` too.
        {
            let mut inner = tree.inner.borrow_mut();
            DomTree::compact_trailing_none_slots(&mut inner, true);
            let p = inner.fast_aux.parent_root_cache.buf_pool.get_mut();
            assert_eq!(p.str_16.capacity(), 0);
            assert_eq!(p.str_32.capacity(), 0);
        }
    }
}
