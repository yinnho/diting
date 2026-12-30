//! Incremental pixel-rounding for [`FlowTree`].
//!
//! Tracks `round_subtree_dirty` and `last_round_origin` per node/word so warm
//! incremental solves skip rounding clean subtrees while matching
//! `diting_taffy::round_layout`'s `(v + 0.5).floor()` and `ScrollableOverflow`
//! rounding bit-for-bit.

use super::*;

impl<C> FlowTree<C> {
    #[inline]
    pub(super) fn invalidate_round_origin(&mut self, id: NodeId) {
        if let Some(i) = word_index(id) {
            if let Some(Some(w)) = self.words.get_mut(i) {
                (w.round_dirty, w.last_round_origin) = (true, (f32::NAN, f32::NAN));
            }
        } else if let Some(Some(n)) = self.nodes.get_mut(usize::from(id)) {
            (n.round_subtree_dirty, n.last_round_origin) = (true, (f32::NAN, f32::NAN));
        }
    }

    /// Mark `node` and its ancestors round-dirty (used when an in-place OOF
    /// solve falls back to a full Taffy pass).
    #[inline]
    pub fn invalidate_round_subtree(&mut self, node: NodeId) {
        self.mark_round_dirty(node);
    }

    #[inline]
    pub(super) fn mark_round_dirty(&mut self, node: NodeId) {
        let mut cur = Some(node);
        while let Some(id) = cur {
            if let Some(i) = word_index(id) {
                let Some(Some(w)) = self.words.get_mut(i) else {
                    break;
                };
                w.round_dirty = true;
                cur = w.parent;
            } else {
                let Some(Some(n)) = self.nodes.get_mut(usize::from(id)) else {
                    break;
                };
                if n.round_subtree_dirty {
                    break;
                }
                n.round_subtree_dirty = true;
                cur = n.parent;
            }
        }
    }

    pub(super) fn round_layout_incremental(&mut self, root: NodeId) {
        self.round_layout_incremental_inner(root, 0.0, 0.0);
    }

    pub(super) fn round_layout_incremental_inner(
        &mut self,
        root: NodeId,
        start_x: f32,
        start_y: f32,
    ) {
        let mut stack: Vec<(NodeId, f32, f32)> = Vec::with_capacity(64);
        stack.push((root, start_x, start_y));
        while let Some((node_id, parent_x, parent_y)) = stack.pop() {
            if let Some(i) = word_index(node_id) {
                let Some(Some(w)) = self.words.get_mut(i) else {
                    continue;
                };
                if !w.round_dirty
                    && w.last_round_origin.0.to_bits() == parent_x.to_bits()
                    && w.last_round_origin.1.to_bits() == parent_y.to_bits()
                {
                    continue;
                }
                let (layout, _, _) = round_single_layout(w.unrounded, parent_x, parent_y);
                w.final_layout = layout;
                w.round_dirty = false;
                w.last_round_origin = (parent_x, parent_y);
                continue;
            }
            let slot = usize::from(node_id);
            let (cumulative_x, cumulative_y, child_count, hoisted_count) = {
                let Some(Some(n)) = self.nodes.get_mut(slot) else {
                    continue;
                };
                if !n.round_subtree_dirty
                    && n.last_round_origin.0.to_bits() == parent_x.to_bits()
                    && n.last_round_origin.1.to_bits() == parent_y.to_bits()
                {
                    continue;
                }
                let (layout, cx, cy) = round_single_layout(n.unrounded, parent_x, parent_y);
                n.final_layout = layout;
                n.last_round_origin = (parent_x, parent_y);
                n.round_subtree_dirty = false;
                (cx, cy, n.children.len(), n.hoisted.len())
            };
            let cx_bits = cumulative_x.to_bits();
            let cy_bits = cumulative_y.to_bits();
            for idx in (0..hoisted_count).rev() {
                let child = self
                    .nodes
                    .get(slot)
                    .and_then(|n| n.as_ref())
                    .expect("live")
                    .hoisted[idx];
                stack.push((child, cumulative_x, cumulative_y));
            }
            for idx in (0..child_count).rev() {
                let child = self
                    .nodes
                    .get(slot)
                    .and_then(|n| n.as_ref())
                    .expect("live")
                    .children[idx];
                if let Some(wi) = word_index(child) {
                    if let Some(Some(w)) = self.words.get_mut(wi)
                        && (w.round_dirty
                            || w.last_round_origin.0.to_bits() != cx_bits
                            || w.last_round_origin.1.to_bits() != cy_bits)
                    {
                        let (layout, _, _) =
                            round_single_layout(w.unrounded, cumulative_x, cumulative_y);
                        w.final_layout = layout;
                        w.round_dirty = false;
                        w.last_round_origin = (cumulative_x, cumulative_y);
                    }
                } else {
                    let cn = self
                        .nodes
                        .get(usize::from(child))
                        .and_then(|n| n.as_ref())
                        .expect("live child");
                    let oof =
                        cn.style.position.is_out_of_flow() && cn.style.display != Display::None;
                    if !oof
                        && (cn.round_subtree_dirty
                            || cn.last_round_origin.0.to_bits() != cx_bits
                            || cn.last_round_origin.1.to_bits() != cy_bits)
                    {
                        stack.push((child, cumulative_x, cumulative_y));
                    }
                }
            }
        }
    }
}

#[inline(always)]
fn taffy_round(value: f32) -> f32 {
    (value + 0.5).floor()
}

#[inline]
fn round_single_layout(
    unrounded_layout: Layout,
    parent_x: f32,
    parent_y: f32,
) -> (Layout, f32, f32) {
    let mut layout = unrounded_layout;
    let cumulative_x = parent_x + unrounded_layout.location.x;
    let cumulative_y = parent_y + unrounded_layout.location.y;
    let rx = taffy_round(cumulative_x);
    let ry = taffy_round(cumulative_y);
    let rx_w = taffy_round(cumulative_x + unrounded_layout.size.width);
    let ry_h = taffy_round(cumulative_y + unrounded_layout.size.height);

    layout.location.x = rx - taffy_round(parent_x);
    layout.location.y = ry - taffy_round(parent_y);
    layout.size.width = rx_w - rx;
    layout.size.height = ry_h - ry;
    layout.scrollbar_size.width = taffy_round(unrounded_layout.scrollbar_size.width);
    layout.scrollbar_size.height = taffy_round(unrounded_layout.scrollbar_size.height);
    layout.border.left = taffy_round(cumulative_x + unrounded_layout.border.left) - rx;
    layout.border.right = rx_w
        - taffy_round(cumulative_x + unrounded_layout.size.width - unrounded_layout.border.right);
    layout.border.top = taffy_round(cumulative_y + unrounded_layout.border.top) - ry;
    layout.border.bottom = ry_h
        - taffy_round(cumulative_y + unrounded_layout.size.height - unrounded_layout.border.bottom);
    layout.padding.left = taffy_round(cumulative_x + unrounded_layout.padding.left) - rx;
    layout.padding.right = rx_w
        - taffy_round(cumulative_x + unrounded_layout.size.width - unrounded_layout.padding.right);
    layout.padding.top = taffy_round(cumulative_y + unrounded_layout.padding.top) - ry;
    layout.padding.bottom = ry_h
        - taffy_round(
            cumulative_y + unrounded_layout.size.height - unrounded_layout.padding.bottom,
        );

    let unrounded_overflow = unrounded_layout.scrollable_overflow_rect;
    let unrounded_rect = unrounded_overflow.rect();
    let round_edge = |offset: f32, ro: f32, edge: f32| {
        let rounded = taffy_round(offset + edge) - ro;
        if rounded == 0.0 {
            rounded.copysign(edge)
        } else {
            rounded
        }
    };
    layout.scrollable_overflow_rect = diting_taffy::tree::ScrollableOverflow::new(
        Rect {
            left: round_edge(cumulative_x, rx, unrounded_rect.left),
            right: round_edge(cumulative_x, rx, unrounded_rect.right),
            top: round_edge(cumulative_y, ry, unrounded_rect.top),
            bottom: round_edge(cumulative_y, ry, unrounded_rect.bottom),
        },
        unrounded_overflow.is_reversed(),
    );
    (layout, cumulative_x, cumulative_y)
}

#[inline]
pub(super) fn layout_bits_eq(a: &Layout, b: &Layout) -> bool {
    let eq_r = |x: Rect<f32>, y: Rect<f32>| {
        x.left.to_bits() == y.left.to_bits()
            && x.right.to_bits() == y.right.to_bits()
            && x.top.to_bits() == y.top.to_bits()
            && x.bottom.to_bits() == y.bottom.to_bits()
    };
    a.order == b.order
        && a.location.x.to_bits() == b.location.x.to_bits()
        && a.location.y.to_bits() == b.location.y.to_bits()
        && a.size.width.to_bits() == b.size.width.to_bits()
        && a.size.height.to_bits() == b.size.height.to_bits()
        && a.scrollable_overflow_rect == b.scrollable_overflow_rect
        && a.scrollbar_size.width.to_bits() == b.scrollbar_size.width.to_bits()
        && a.scrollbar_size.height.to_bits() == b.scrollbar_size.height.to_bits()
        && eq_r(a.border, b.border)
        && eq_r(a.padding, b.padding)
        && eq_r(a.margin, b.margin)
}

const FLOW_TREE_POOL_CAP: usize = 2;
const FLOW_TREE_POOL_MAX_NODE_CHUNKS: usize = 8;
const FLOW_TREE_POOL_MAX_WORD_CHUNKS: usize = 8;
const FLOW_TREE_POOL_MAX_CACHE_CAP: usize = 8192;

thread_local! {
    /// Bounded pool of cleared [`FlowTree<TextLeaf>`] instances retaining warm
    /// chunk (`Vec<Option<Node>>`) and `Vec<Cache>` allocations across cold
    /// solves and session clears, eliminating repeated large `mmap`/`madvise`
    /// churn while strictly bounding retained RSS.
    static FLOW_TREE_POOL: std::cell::RefCell<Vec<FlowTree<crate::text_run::TextLeaf>>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

pub(crate) struct CollectNodeSnapshot<'a, C> {
    pub(crate) layout: &'a Layout,
    pub(crate) unrounded: &'a Layout,
    pub(crate) ctx: Option<&'a C>,
    pub(crate) children: &'a [NodeId],
    pub(crate) is_word: bool,
}

impl<C> FlowTree<C> {
    /// Layout is done: free every node's result cache.
    pub fn drop_caches(&mut self) {
        if !self.caches.is_empty() {
            for chunk in &mut self.nodes.chunks {
                for n in chunk.iter_mut().flatten() {
                    n.cache_idx = NO_CACHE;
                }
            }
            self.caches = Vec::new();
            self.free_caches.clear();
        }
    }

    /// Number of currently allocated live Taffy layout cache entries.
    #[inline]
    pub fn live_cache_count(&self) -> usize {
        self.caches.len().saturating_sub(self.free_caches.len())
    }

    /// Single-lookup geometry-collect snapshot: returns layout, unrounded
    /// layout, context, children, and `is_word` in one chunk index instead of
    /// 4 separate `FlowTree` lookups.
    #[inline(always)]
    pub(crate) fn collect_node_snapshot(&self, id: NodeId) -> Option<CollectNodeSnapshot<'_, C>> {
        if let Some(i) = word_index(id) {
            let w = self.words.get(i)?.as_ref()?;
            Some(CollectNodeSnapshot {
                layout: &w.final_layout,
                unrounded: &w.unrounded,
                ctx: Some(&w.ctx),
                children: &[],
                is_word: true,
            })
        } else {
            let n = self.nodes.get(usize::from(id))?.as_ref()?;
            Some(CollectNodeSnapshot {
                layout: &n.final_layout,
                unrounded: &n.unrounded,
                ctx: n.ctx.as_ref(),
                children: &n.children,
                is_word: false,
            })
        }
    }

    #[inline]
    pub(crate) fn has_retained_storage(&self) -> bool {
        !self.nodes.chunks.is_empty() || !self.words.chunks.is_empty() || self.caches.capacity() > 0
    }

    /// Clear all live nodes, words, and caches in place while keeping bounded
    /// chunk & cache capacities warm for reuse (zero `madvise` on typical pages).
    pub(crate) fn reset_for_reuse(
        &mut self,
        max_node_chunks: usize,
        max_word_chunks: usize,
        max_cache_cap: usize,
    ) {
        if self.nodes.chunks.len() > max_node_chunks {
            self.nodes.chunks.truncate(max_node_chunks);
            self.nodes.chunks.shrink_to(max_node_chunks);
        }
        for chunk in &mut self.nodes.chunks {
            chunk.clear();
        }
        self.nodes.len = 0;

        if self.words.chunks.len() > max_word_chunks {
            self.words.chunks.truncate(max_word_chunks);
            self.words.chunks.shrink_to(max_word_chunks);
        }
        for chunk in &mut self.words.chunks {
            chunk.clear();
        }
        self.words.len = 0;

        self.caches.clear();
        if self.caches.capacity() > max_cache_cap {
            self.caches.shrink_to(max_cache_cap);
        }
        self.free_nodes.clear();
        if self.free_nodes.capacity() > max_cache_cap {
            self.free_nodes.shrink_to(1024);
        }
        self.free_words.clear();
        if self.free_words.capacity() > max_cache_cap {
            self.free_words.shrink_to(1024);
        }
        self.free_caches.clear();
        if self.free_caches.capacity() > max_cache_cap {
            self.free_caches.shrink_to(1024);
        }
        self.min_as_max.clear();
        if self.min_as_max.capacity() > 256 {
            self.min_as_max.shrink_to(64);
        }
        self.rounding = true;
    }
}

impl FlowTree<crate::text_run::TextLeaf> {
    /// Acquire a warm [`FlowTree`] from the thread-local pool if available,
    /// falling back to [`FlowTree::with_capacity`].
    pub(crate) fn acquire_pooled(node_cap: usize) -> Self {
        let pooled = FLOW_TREE_POOL
            .try_with(|cell| cell.try_borrow_mut().ok().and_then(|mut p| p.pop()))
            .ok()
            .flatten();
        if let Some(mut tree) = pooled {
            if tree.caches.capacity() < node_cap {
                tree.caches.reserve(node_cap);
            }
            return tree;
        }
        Self::with_capacity(node_cap)
    }

    /// Return a cleared [`FlowTree`] to the bounded thread-local pool so its
    /// chunk and cache buffers stay warm without triggering `madvise`.
    pub(crate) fn recycle_pooled(mut self) {
        if !self.has_retained_storage() {
            return;
        }
        let _ = FLOW_TREE_POOL.try_with(|cell| {
            if let Ok(mut pool) = cell.try_borrow_mut()
                && pool.len() < FLOW_TREE_POOL_CAP
            {
                self.reset_for_reuse(
                    FLOW_TREE_POOL_MAX_NODE_CHUNKS,
                    FLOW_TREE_POOL_MAX_WORD_CHUNKS,
                    FLOW_TREE_POOL_MAX_CACHE_CAP,
                );
                pool.push(self);
            }
        });
    }
}

impl Drop for crate::layout_solve::SolvedGeometry {
    fn drop(&mut self) {
        let tree = std::mem::take(&mut self.taffy_tree);
        tree.recycle_pooled();
    }
}

#[cfg(test)]
mod pool_tests {
    use super::*;

    #[test]
    fn flow_tree_reset_for_reuse_preserves_chunk_capacity_and_reuses_from_slot_zero() {
        let mut tree: FlowTree<u32> = FlowTree::with_capacity(128);
        let mut ids = Vec::new();
        for i in 0..1100u32 {
            ids.push(tree.new_leaf_with_context(Style::default(), i).unwrap());
        }
        assert_eq!(tree.nodes.chunks.len(), 2);
        let chunk0_ptr = tree.nodes.chunks[0].as_ptr();
        let cache_cap = tree.caches.capacity();

        tree.reset_for_reuse(8, 8, 8192);
        assert_eq!(tree.nodes.len, 0);
        assert_eq!(tree.nodes.chunks.len(), 2);
        assert_eq!(tree.nodes.chunks[0].len(), 0);
        assert_eq!(tree.nodes.chunks[0].as_ptr(), chunk0_ptr);
        assert_eq!(tree.caches.capacity(), cache_cap);

        // Re-populating must start at slot 0 inside the reused chunk 0 allocation.
        let n0 = tree.new_leaf_with_context(Style::default(), 42).unwrap();
        assert_eq!(usize::from(n0), 0);
        assert_eq!(tree.nodes.chunks[0].len(), 1);
        assert_eq!(tree.nodes.chunks[0].as_ptr(), chunk0_ptr);
        assert_eq!(tree.get_node_context(n0), Some(&42));
        let snap = tree.collect_node_snapshot(n0).unwrap();
        assert!(!snap.is_word);
        assert_eq!(snap.ctx, Some(&42));
    }

    #[test]
    #[ignore = "Wave 14D Target 5 microbench: FlowTree pooled reuse vs cold alloc+drop"]
    fn bench_wave14d_flow_tree_pool_vs_cold() {
        use crate::text_run::TextLeaf;
        let t_cold = std::time::Instant::now();
        let mut sum = 0usize;
        for _ in 0..100 {
            let mut ft: FlowTree<TextLeaf> = FlowTree::with_capacity(2048);
            for _ in 0..2000 {
                let id = ft.new_leaf(Style::default()).unwrap();
                sum += usize::from(id);
            }
            drop(ft);
        }
        let dt_cold = t_cold.elapsed();

        let t_pool = std::time::Instant::now();
        for _ in 0..100 {
            let mut ft = FlowTree::<TextLeaf>::acquire_pooled(2048);
            for _ in 0..2000 {
                let id = ft.new_leaf(Style::default()).unwrap();
                sum += usize::from(id);
            }
            ft.recycle_pooled();
        }
        let dt_pool = t_pool.elapsed();
        std::hint::black_box(sum);
        eprintln!(
            "=== WAVE14D T5 FLOW_TREE POOL (100x 2000-node alloc+drop) === cold={:?} pooled={:?} speedup={:.2}x",
            dt_cold,
            dt_pool,
            dt_cold.as_secs_f64() / dt_pool.as_secs_f64()
        );
    }
}
