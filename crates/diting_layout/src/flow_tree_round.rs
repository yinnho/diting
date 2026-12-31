//! Incremental pixel-rounding for [`FlowTree`].
//!
//! Tracks `round_subtree_dirty` and `last_round_origin` per node/word so warm
//! incremental solves skip rounding clean subtrees while matching
//! `diting_taffy::round_layout`'s `(v + 0.5).floor()` and `ScrollableOverflow`
//! rounding bit-for-bit.

use super::*;

#[inline]
pub(super) fn normalize_cache_input_node<C>(n: &Node<C>, input: &LayoutInput) -> LayoutInput {
    let mut norm = *input;
    let style = &n.style;
    let is_plain_block = !n.children.is_empty()
        && ((style.display == Display::Block && style.flex_wrap != FlexWrap::Wrap)
            || style.display == Display::FlowRoot);

    // `compute_block_layout` never reads `inputs.available_space.height`
    // (and never forwards it to children).
    if is_plain_block && norm.known_dimensions.height.is_none() {
        norm.available_space.height = AvailableSpace::MaxContent;
    }

    // Drop `parent_size.height` whenever `style`'s vertical sizing cannot
    // depend on it (all 4 Taffy algorithms only read `parent_size.height`
    // for `size.height`, `min_size.height`, and `max_size.height`).
    if norm.parent_size.height.is_some() {
        let min_max_independent = !style.min_size.height.into_raw().uses_percentage()
            && !style.max_size.height.into_raw().uses_percentage();
        let size_independent = !style.size.height.into_raw().uses_percentage()
            || (norm.sizing_mode == SizingMode::ContentSize
                && norm.known_dimensions.width.is_some()
                && norm.known_dimensions.height.is_some()
                && norm.vertical_margins_are_collapsible == Line::FALSE);
        if min_max_independent && size_independent {
            norm.parent_size.height = None;
        }
    }

    norm
}

impl<C, M> View<'_, C, M> {
    #[inline]
    pub(super) fn store_cache_norm(
        &mut self,
        id: NodeId,
        idx: u32,
        norm: &LayoutInput,
        out: &LayoutOutput,
    ) {
        if idx == NO_CACHE {
            let new_idx = if let Some(recycled) = self.tree.free_caches.pop() {
                let c = &mut self.tree.caches[recycled as usize];
                c.clear();
                c.store_ref(norm, out);
                recycled
            } else {
                let i = self.tree.caches.len() as u32;
                let mut c = Cache::new();
                c.store_ref(norm, out);
                self.tree.caches.push(c);
                i
            };
            self.n_mut(id).cache_idx = new_idx;
        } else {
            self.tree.caches[idx as usize].store_ref(norm, out);
        }
    }
}

#[inline(always)]
pub(super) fn compute_word_leaf(inputs: LayoutInput, size: Size<f32>) -> LayoutOutput {
    let (w, h) = match inputs.sizing_mode {
        SizingMode::ContentSize => (
            inputs.known_dimensions.width.unwrap_or(0.0).max(0.0),
            inputs.known_dimensions.height.unwrap_or(0.0).max(0.0),
        ),
        SizingMode::InherentSize => (
            inputs.known_dimensions.width.unwrap_or(size.width).max(0.0),
            inputs
                .known_dimensions
                .height
                .unwrap_or(size.height)
                .max(0.0),
        ),
    };
    LayoutOutput {
        size: Size {
            width: w,
            height: h,
        },
        scrollable_overflow_rect: diting_taffy::tree::ScrollableOverflow::ZERO,
        baselines: diting_taffy::Baselines::NONE,
        top_margin: CollapsibleMarginSet::ZERO,
        bottom_margin: CollapsibleMarginSet::ZERO,
        margins_can_collapse_through: false,
        oof_candidates: diting_taffy::tree::OofCandidates::NONE,
        oof_positioning_area: None,
    }
}

#[inline(always)]
fn push_round_frame(
    frame: (NodeId, f32, f32, f32, f32),
    stack_buf: &mut [(NodeId, f32, f32, f32, f32); 64],
    sp: &mut usize,
    overflow: &mut Vec<(NodeId, f32, f32, f32, f32)>,
) {
    if *sp < stack_buf.len() {
        stack_buf[*sp] = frame;
        *sp += 1;
    } else {
        overflow.push(frame);
    }
}

#[inline(always)]
fn pop_round_frame(
    stack_buf: &[(NodeId, f32, f32, f32, f32); 64],
    sp: &mut usize,
    overflow: &mut Vec<(NodeId, f32, f32, f32, f32)>,
) -> Option<(NodeId, f32, f32, f32, f32)> {
    if let Some(f) = overflow.pop() {
        Some(f)
    } else if *sp > 0 {
        *sp -= 1;
        Some(stack_buf[*sp])
    } else {
        None
    }
}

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
        let mut stack_buf = [(NodeId::from(0u64), 0.0f32, 0.0f32, 0.0f32, 0.0f32); 64];
        stack_buf[0] = (
            root,
            start_x,
            start_y,
            taffy_round(start_x),
            taffy_round(start_y),
        );
        let mut sp = 1usize;
        let mut overflow: Vec<(NodeId, f32, f32, f32, f32)> = Vec::new();
        let Self { nodes, words, .. } = self;

        while let Some((node_id, parent_x, parent_y, parent_rx, parent_ry)) =
            pop_round_frame(&stack_buf, &mut sp, &mut overflow)
        {
            if let Some(i) = word_index(node_id) {
                let Some(Some(w)) = words.get_mut(i) else {
                    continue;
                };
                if !w.round_dirty
                    && w.last_round_origin.0.to_bits() == parent_x.to_bits()
                    && w.last_round_origin.1.to_bits() == parent_y.to_bits()
                {
                    continue;
                }
                let (layout, _, _, _, _) =
                    round_single_layout(w.unrounded, parent_x, parent_y, parent_rx, parent_ry);
                w.final_layout = layout;
                w.round_dirty = false;
                w.last_round_origin = (parent_x, parent_y);
                continue;
            }
            let slot = usize::from(node_id);
            let (cumulative_x, cumulative_y, rx, ry, has_children, has_hoisted) = {
                let Some(Some(n)) = nodes.get_mut(slot) else {
                    continue;
                };
                if !n.round_subtree_dirty
                    && n.last_round_origin.0.to_bits() == parent_x.to_bits()
                    && n.last_round_origin.1.to_bits() == parent_y.to_bits()
                {
                    continue;
                }
                let (layout, cx, cy, rx, ry) =
                    round_single_layout(n.unrounded, parent_x, parent_y, parent_rx, parent_ry);
                n.final_layout = layout;
                n.last_round_origin = (parent_x, parent_y);
                n.round_subtree_dirty = false;
                (
                    cx,
                    cy,
                    rx,
                    ry,
                    !n.children.is_empty(),
                    !n.hoisted.is_empty(),
                )
            };
            if !has_children && !has_hoisted {
                continue;
            }
            let cx_bits = cumulative_x.to_bits();
            let cy_bits = cumulative_y.to_bits();
            let parent = nodes.get(slot).and_then(|n| n.as_ref()).expect("live");
            if has_hoisted {
                for &child in parent.hoisted.iter().rev() {
                    push_round_frame(
                        (child, cumulative_x, cumulative_y, rx, ry),
                        &mut stack_buf,
                        &mut sp,
                        &mut overflow,
                    );
                }
            }
            if has_children {
                for &child in parent.children.iter().rev() {
                    if let Some(wi) = word_index(child) {
                        if let Some(Some(w)) = words.get_mut(wi)
                            && (w.round_dirty
                                || w.last_round_origin.0.to_bits() != cx_bits
                                || w.last_round_origin.1.to_bits() != cy_bits)
                        {
                            let (layout, _, _, _, _) = round_single_layout(
                                w.unrounded,
                                cumulative_x,
                                cumulative_y,
                                rx,
                                ry,
                            );
                            w.final_layout = layout;
                            w.round_dirty = false;
                            w.last_round_origin = (cumulative_x, cumulative_y);
                        }
                    } else {
                        let cn = nodes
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
                            push_round_frame(
                                (child, cumulative_x, cumulative_y, rx, ry),
                                &mut stack_buf,
                                &mut sp,
                                &mut overflow,
                            );
                        }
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

#[inline(always)]
fn round_single_layout(
    unrounded_layout: Layout,
    parent_x: f32,
    parent_y: f32,
    parent_rx: f32,
    parent_ry: f32,
) -> (Layout, f32, f32, f32, f32) {
    let mut layout = unrounded_layout;
    let cumulative_x = parent_x + unrounded_layout.location.x;
    let cumulative_y = parent_y + unrounded_layout.location.y;
    let rx = taffy_round(cumulative_x);
    let ry = taffy_round(cumulative_y);
    let cx_w = cumulative_x + unrounded_layout.size.width;
    let cy_h = cumulative_y + unrounded_layout.size.height;
    let rx_w = taffy_round(cx_w);
    let ry_h = taffy_round(cy_h);

    layout.location.x = rx - parent_rx;
    layout.location.y = ry - parent_ry;
    layout.size.width = rx_w - rx;
    layout.size.height = ry_h - ry;

    let finite = cumulative_x.is_finite()
        && cumulative_y.is_finite()
        && cx_w.is_finite()
        && cy_h.is_finite();

    if unrounded_layout.scrollbar_size.width != 0.0 || unrounded_layout.scrollbar_size.height != 0.0
    {
        layout.scrollbar_size.width = taffy_round(unrounded_layout.scrollbar_size.width);
        layout.scrollbar_size.height = taffy_round(unrounded_layout.scrollbar_size.height);
    } else {
        layout.scrollbar_size.width = 0.0;
        layout.scrollbar_size.height = 0.0;
    }

    let b = unrounded_layout.border;
    if finite && b.left == 0.0 && b.right == 0.0 && b.top == 0.0 && b.bottom == 0.0 {
        layout.border = Rect::ZERO;
    } else {
        layout.border.left = taffy_round(cumulative_x + b.left) - rx;
        layout.border.right = rx_w - taffy_round(cx_w - b.right);
        layout.border.top = taffy_round(cumulative_y + b.top) - ry;
        layout.border.bottom = ry_h - taffy_round(cy_h - b.bottom);
    }

    let p = unrounded_layout.padding;
    if finite && p.left == 0.0 && p.right == 0.0 && p.top == 0.0 && p.bottom == 0.0 {
        layout.padding = Rect::ZERO;
    } else {
        layout.padding.left = taffy_round(cumulative_x + p.left) - rx;
        layout.padding.right = rx_w - taffy_round(cx_w - p.right);
        layout.padding.top = taffy_round(cumulative_y + p.top) - ry;
        layout.padding.bottom = ry_h - taffy_round(cy_h - p.bottom);
    }

    let unrounded_overflow = unrounded_layout.scrollable_overflow_rect;
    let unrounded_rect = unrounded_overflow.rect();
    if finite
        && unrounded_rect.left == 0.0
        && unrounded_rect.right == 0.0
        && unrounded_rect.top == 0.0
        && unrounded_rect.bottom == 0.0
    {
        // Preserves exact `-0.0` sign bit via `unrounded_rect` unchanged.
        layout.scrollable_overflow_rect = unrounded_overflow;
    } else {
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
    }
    (layout, cumulative_x, cumulative_y, rx, ry)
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
    fn wave16d_round_single_layout_and_compute_word_leaf_bit_exact_parity() {
        use diting_taffy::compute_leaf_layout;
        use diting_taffy::tree::ScrollableOverflow;

        // 1. Verify `compute_word_leaf` matches `compute_leaf_layout` bit-for-bit.
        let blank = Style::default();
        for &(w, h) in &[(0.0f32, 0.0), (42.5, 18.0), (100.0, 0.0), (-3.0, 14.0)] {
            for &sm in &[SizingMode::InherentSize, SizingMode::ContentSize] {
                for &rm in &[RunMode::ComputeSize, RunMode::PerformLayout] {
                    for &kd in &[
                        Size {
                            width: None,
                            height: None,
                        },
                        Size {
                            width: Some(25.0),
                            height: None,
                        },
                        Size {
                            width: None,
                            height: Some(30.0),
                        },
                        Size {
                            width: Some(0.0),
                            height: Some(0.0),
                        },
                    ] {
                        let inputs = LayoutInput {
                            run_mode: rm,
                            sizing_mode: sm,
                            axis: diting_taffy::RequestedAxis::Both,
                            known_dimensions: kd,
                            parent_size: Size {
                                width: Some(800.0),
                                height: Some(600.0),
                            },
                            available_space: Size {
                                width: AvailableSpace::Definite(800.0),
                                height: AvailableSpace::MaxContent,
                            },
                            vertical_margins_are_collapsible: Line::FALSE,
                            ..LayoutInput::HIDDEN
                        };
                        let sr = StyleRef::word(
                            &blank,
                            Size {
                                width: w,
                                height: h,
                            },
                            false,
                        );
                        let expected =
                            compute_leaf_layout(inputs, &sr, |_, _| 0.0, |_, _| Size::ZERO);
                        let actual = compute_word_leaf(
                            inputs,
                            Size {
                                width: w,
                                height: h,
                            },
                        );
                        assert_eq!(actual.size.width.to_bits(), expected.size.width.to_bits());
                        assert_eq!(actual.size.height.to_bits(), expected.size.height.to_bits());
                        assert_eq!(
                            actual.margins_can_collapse_through,
                            expected.margins_can_collapse_through
                        );
                        assert_eq!(
                            actual.scrollable_overflow_rect,
                            expected.scrollable_overflow_rect
                        );
                    }
                }
            }
        }

        // 2. Verify `round_single_layout` matches reference rounding bit-for-bit
        //    (including zero border/padding/scrollbar/overflow fast paths & `-0.0` sign bits).
        let ref_round = |u: Layout, px: f32, py: f32| -> Layout {
            let mut l = u;
            let cx = px + u.location.x;
            let cy = py + u.location.y;
            let rx = taffy_round(cx);
            let ry = taffy_round(cy);
            let rx_w = taffy_round(cx + u.size.width);
            let ry_h = taffy_round(cy + u.size.height);
            l.location.x = rx - taffy_round(px);
            l.location.y = ry - taffy_round(py);
            l.size.width = rx_w - rx;
            l.size.height = ry_h - ry;
            l.scrollbar_size.width = taffy_round(u.scrollbar_size.width);
            l.scrollbar_size.height = taffy_round(u.scrollbar_size.height);
            l.border.left = taffy_round(cx + u.border.left) - rx;
            l.border.right = rx_w - taffy_round(cx + u.size.width - u.border.right);
            l.border.top = taffy_round(cy + u.border.top) - ry;
            l.border.bottom = ry_h - taffy_round(cy + u.size.height - u.border.bottom);
            l.padding.left = taffy_round(cx + u.padding.left) - rx;
            l.padding.right = rx_w - taffy_round(cx + u.size.width - u.padding.right);
            l.padding.top = taffy_round(cy + u.padding.top) - ry;
            l.padding.bottom = ry_h - taffy_round(cy + u.size.height - u.padding.bottom);
            let ov = u.scrollable_overflow_rect;
            let r = ov.rect();
            let re = |o: f32, ro: f32, e: f32| {
                let v = taffy_round(o + e) - ro;
                if v == 0.0 { v.copysign(e) } else { v }
            };
            l.scrollable_overflow_rect = ScrollableOverflow::new(
                Rect {
                    left: re(cx, rx, r.left),
                    right: re(cx, rx, r.right),
                    top: re(cy, ry, r.top),
                    bottom: re(cy, ry, r.bottom),
                },
                ov.is_reversed(),
            );
            l
        };
        let cases = [
            Layout::new(),
            Layout {
                location: Point { x: 10.4, y: -3.5 },
                size: Size {
                    width: 123.6,
                    height: 45.2,
                },
                scrollable_overflow_rect: ScrollableOverflow::new(
                    Rect {
                        left: -0.0,
                        right: 0.0,
                        top: -0.0,
                        bottom: 0.0,
                    },
                    Point { x: false, y: false },
                ),
                ..Layout::new()
            },
            Layout {
                location: Point { x: 0.5, y: 1.5 },
                size: Size {
                    width: 50.3,
                    height: 20.7,
                },
                border: Rect {
                    left: 1.0,
                    right: 2.0,
                    top: 0.5,
                    bottom: 1.5,
                },
                padding: Rect {
                    left: 4.2,
                    right: 3.8,
                    top: 2.1,
                    bottom: 5.9,
                },
                scrollbar_size: Size {
                    width: 15.0,
                    height: 0.0,
                },
                scrollable_overflow_rect: ScrollableOverflow::new(
                    Rect {
                        left: -1.4,
                        right: 80.6,
                        top: 0.0,
                        bottom: 30.2,
                    },
                    Point { x: true, y: false },
                ),
                ..Layout::new()
            },
        ];
        for &u in &cases {
            for &(px, py) in &[(0.0f32, 0.0), (-0.0, 0.0), (12.4, -7.6), (100.5, 200.5)] {
                let expected = ref_round(u, px, py);
                let (actual, cx, cy, rx, ry) =
                    round_single_layout(u, px, py, taffy_round(px), taffy_round(py));
                assert!(
                    layout_bits_eq(&actual, &expected),
                    "layout mismatch on px={px} py={py}"
                );
                assert_eq!(cx.to_bits(), (px + u.location.x).to_bits());
                assert_eq!(cy.to_bits(), (py + u.location.y).to_bits());
                assert_eq!(rx.to_bits(), taffy_round(cx).to_bits());
                assert_eq!(ry.to_bits(), taffy_round(cy).to_bits());
            }
        }
    }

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

    #[test]
    #[ignore = "Wave 16D T3/T4 microbench: real NewsSite-Next CSS + Perf-Dashboard incremental"]
    fn bench_wave16d_newssite_next_and_perf_dashboard() {
        use crate::diting_fonts::font_book;
        use crate::image::PersistentImageCache;
        use crate::incremental_solve::PersistentLayoutSession;
        use crate::layout_solve::ImageDecodeMode;
        use diting_css::{CssMediaType, parse_stylesheet_full};
        use diting_dom::tree_sink::parse_html;
        use std::path::Path;
        use std::time::{Duration, Instant};

        let spd = Path::new(
            "/Users/sophiehe/.gemini/antigravity-cli/brain/e8815681-9feb-4214-8981-e033ad3a1ea1/scratch/Speedometer",
        );
        let vp = (800.0, 600.0);
        let fonts = font_book();
        let img_cache = PersistentImageCache::new();

        // 1. Real NewsSite-Next CSS (81-tag reset + 12 :not(:last-child) + 29 :first/last/nth-child)
        let next_css_dir = spd.join("resources/newssite/news-next/dist/_next/static/css");
        if next_css_dir.exists() {
            let mut css = String::new();
            for fname in ["a0dca1379a01e5cf.css", "2cf5163b53bb0adb.css"] {
                let p = next_css_dir.join(fname);
                if p.exists() {
                    css.push_str(&std::fs::read_to_string(&p).unwrap());
                    css.push('\n');
                }
            }
            let (rules, kf, _) =
                parse_stylesheet_full(&css, vp, CssMediaType::Screen, &Default::default());
            let mut body_html = String::from(
                r##"<div id="__next"><div class="layout_page__DC5B8"><header class="header_page-header__bM8G0"><nav class="navbar_navbar__A9tT1">
                <input type="checkbox" id="navbar_navbar-toggle__MiV_Q" class="navbar_navbar-toggle__MiV_Q">
                <label for="navbar_navbar-toggle__MiV_Q" class="navbar_navbar-label___mMJo"><div><span><span></span><span></span><span></span></span></div></label>
                <div class="navbar_navbar-content__K2oG4"><ul class="navbar_navbar-list__9Z8kE">
                <li class="navbar_navbar-item__HgZek"><a href="#us">US</a></li>
                <li class="navbar_navbar-item__HgZek"><a href="#world">World</a></li>
                <li class="navbar_navbar-item__HgZek"><a href="#politics">Politics</a></li>
                <li class="navbar_navbar-item__HgZek">
                  <div class="dropdown_dropdown__8zK7Q">
                    <input type="checkbox" id="navbar-dropdown-toggle" class="dropdown_dropdown-toggle__MN_ey">
                    <label for="navbar-dropdown-toggle" class="dropdown_dropdown-label__lE2Y2">More<div><span><span></span><span></span></span></div></label>
                    <ul class="dropdown_dropdown-content__6E0xR">
                      <li class="navbar_navbar-dropdown-item__FVlJx"><a href="#tech">Tech</a></li>
                      <li class="navbar_navbar-dropdown-item__FVlJx"><a href="#sci">Science</a></li>
                      <li class="navbar_navbar-dropdown-item__FVlJx"><a href="#art">Arts</a></li>
                      <li class="navbar_navbar-dropdown-item__FVlJx"><a href="#sport">Sports</a></li>
                    </ul>
                  </div>
                </li></ul></div></nav></header><main class="layout_page-main__R1xP4">"##,
            );
            for i in 0..120 {
                body_html.push_str(&format!(
                    r##"<article class="article_article__W5o9d"><div class="article_article-header__iKGnZ"><h2><a href="#a{i}">Headline {i}</a></h2></div><div class="article_article-content__EZF35"><ul class="article_article-list__1E9tL"><li class="article_article-list-item__41r5_"><span class="text">Body {i}</span></li><li class="article_article-list-item__41r5_"><span class="text">More {i}</span></li></ul></div></article>"##
                ));
            }
            body_html.push_str(
                r##"</main><footer class="footer_page-footer__Ot2ge"><div class="footer_footer-row__xD2XM"><ul class="footer_footer-links__XcJdY"><li class="footer_footer-links-item__Wj_SM"><a href="#f1">About</a></li><li class="footer_footer-links-item__Wj_SM"><a href="#f2">Contact</a></li></ul></div><div class="footer_footer-row__xD2XM"><p>Footer</p></div></footer></div></div>"##,
            );
            let tree = parse_html(&format!(
                "<!DOCTYPE html><html><body>{body_html}</body></html>"
            ));
            let root = tree.query_selector("html").unwrap().unwrap();
            let toggle = tree
                .query_selector("#navbar-dropdown-toggle")
                .unwrap()
                .unwrap();
            tree.detach(root);
            tree.set_subdoc_root(root, true);
            let mut sess = PersistentLayoutSession::new(Some(root));
            crate::with_scrollbars_hidden(true, || {
                let ts0 = Instant::now();
                sess.sync_styles(&tree, &rules, &kf, None, &[], vp, Some(0x7777));
                let cold_st = ts0.elapsed();
                let tl0 = Instant::now();
                sess.sync_layout_incremental(
                    &tree,
                    &fonts,
                    vp,
                    &img_cache,
                    ImageDecodeMode::DimensionsOnly,
                );
                let cold_ly = tl0.elapsed();

                let mut checked = false;
                let mut st_150 = Duration::ZERO;
                let mut ly_150 = Duration::ZERO;
                for _ in 0..150 {
                    checked = !checked;
                    tree.with_node_mut(toggle, |n| {
                        if let diting_dom::tree::NodeData::Element { live_checked, .. } =
                            &mut n.data
                        {
                            *live_checked = Some(checked);
                        }
                    });
                    tree.note_live_change_for(toggle);
                    let a = Instant::now();
                    sess.sync_styles(&tree, &rules, &kf, None, &[], vp, Some(0x7777));
                    let b = Instant::now();
                    sess.sync_layout_incremental(
                        &tree,
                        &fonts,
                        vp,
                        &img_cache,
                        ImageDecodeMode::DimensionsOnly,
                    );
                    let c = Instant::now();
                    st_150 += b - a;
                    ly_150 += c - b;
                }
                eprintln!(
                    "=== WAVE16D NEWSSITE-NEXT REAL CSS (rules={}, elems={}) === cold_st={cold_st:?} cold_ly={cold_ly:?} | 150x st={st_150:?} ({:?}/step) ly={ly_150:?} ({:?}/step)",
                    rules.len(),
                    sess.styles().len(),
                    st_150 / 150,
                    ly_150 / 150,
                );
            });
        }

        // 2. Perf-Dashboard simulation: 200 sibling chart bars, 100 ticks mutating
        //    inline `style="width: ...px"` on 4 bars per tick (exercises
        //    `walk_incremental_roots` + `round_layout_incremental_inner`).
        let mut dash_html = String::from(
            r#"<!DOCTYPE html><html><head><style>
            .dash { display: flex; flex-direction: column; width: 780px; }
            .row { display: flex; height: 14px; align-items: center; }
            .bar { height: 10px; background: #2b7; }
            .lbl { width: 80px; font-size: 11px; }
            </style></head><body><div class="dash">"#,
        );
        for i in 0..200 {
            dash_html.push_str(&format!(
                r#"<div class="row"><span class="lbl">M{i}</span><div class="bar" id="b{i}" style="width:{}px"></div></div>"#,
                50 + (i % 100) * 3
            ));
        }
        dash_html.push_str("</div></body></html>");
        let dash_css = ".dash{display:flex;flex-direction:column;width:780px}.row{display:flex;height:14px;align-items:center}.bar{height:10px;background:#2b7}.lbl{width:80px;font-size:11px}";
        let (d_rules, d_kf, _) =
            parse_stylesheet_full(dash_css, vp, CssMediaType::Screen, &Default::default());
        let dtree = parse_html(&dash_html);
        let droot = dtree.query_selector("html").unwrap().unwrap();
        let bars: Vec<_> = (0..200)
            .map(|i| dtree.query_selector(&format!("#b{i}")).unwrap().unwrap())
            .collect();
        dtree.detach(droot);
        dtree.set_subdoc_root(droot, true);
        let mut dsess = PersistentLayoutSession::new(Some(droot));
        crate::with_scrollbars_hidden(true, || {
            dsess.sync_styles(&dtree, &d_rules, &d_kf, None, &[], vp, Some(0x8888));
            dsess.sync_layout_incremental(
                &dtree,
                &fonts,
                vp,
                &img_cache,
                ImageDecodeMode::DimensionsOnly,
            );
            let mut st_100 = Duration::ZERO;
            let mut ly_100 = Duration::ZERO;
            for tick in 0..100usize {
                for k in 0..4 {
                    let b = bars[(tick * 7 + k * 41) % 200];
                    dtree.set_attribute_fast(
                        b,
                        "style",
                        &format!("width:{}px", 40 + ((tick * 13 + k * 29) % 500)),
                        false,
                        false,
                    );
                }
                let a = Instant::now();
                dsess.sync_styles(&dtree, &d_rules, &d_kf, None, &[], vp, Some(0x8888));
                let b = Instant::now();
                dsess.sync_layout_incremental(
                    &dtree,
                    &fonts,
                    vp,
                    &img_cache,
                    ImageDecodeMode::DimensionsOnly,
                );
                let c = Instant::now();
                st_100 += b - a;
                ly_100 += c - b;
            }
            eprintln!(
                "=== WAVE16D PERF-DASHBOARD (200 bars, 100x4 inline width ticks) === st_100={st_100:?} ({:?}/tick) ly_100={ly_100:?} ({:?}/tick)",
                st_100 / 100,
                ly_100 / 100,
            );
        });
    }
}
