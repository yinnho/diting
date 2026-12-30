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

    pub(super) fn round_layout_incremental(&mut self, node: NodeId) {
        self.round_layout_incremental_inner(node, 0.0, 0.0);
    }

    pub(super) fn round_layout_incremental_inner(
        &mut self,
        node_id: NodeId,
        parent_x: f32,
        parent_y: f32,
    ) {
        if let Some(i) = word_index(node_id) {
            let Some(Some(w)) = self.words.get_mut(i) else {
                return;
            };
            if !w.round_dirty
                && w.last_round_origin.0.to_bits() == parent_x.to_bits()
                && w.last_round_origin.1.to_bits() == parent_y.to_bits()
            {
                return;
            }
            let (layout, _, _) = round_single_layout(w.unrounded, parent_x, parent_y);
            w.final_layout = layout;
            w.round_dirty = false;
            w.last_round_origin = (parent_x, parent_y);
            return;
        }
        let slot = usize::from(node_id);
        let (cumulative_x, cumulative_y, child_count, hoisted_count) = {
            let Some(Some(n)) = self.nodes.get_mut(slot) else {
                return;
            };
            if !n.round_subtree_dirty
                && n.last_round_origin.0.to_bits() == parent_x.to_bits()
                && n.last_round_origin.1.to_bits() == parent_y.to_bits()
            {
                return;
            }
            let (layout, cx, cy) = round_single_layout(n.unrounded, parent_x, parent_y);
            n.final_layout = layout;
            n.last_round_origin = (parent_x, parent_y);
            (cx, cy, n.children.len(), n.hoisted.len())
        };
        for idx in 0..child_count {
            let child = self
                .nodes
                .get(slot)
                .and_then(|n| n.as_ref())
                .expect("live")
                .children[idx];
            let oof = if word_index(child).is_some() {
                false
            } else {
                let cn = self
                    .nodes
                    .get(usize::from(child))
                    .and_then(|n| n.as_ref())
                    .expect("live child");
                cn.style.position.is_out_of_flow() && cn.style.display != Display::None
            };
            if !oof {
                self.round_layout_incremental_inner(child, cumulative_x, cumulative_y);
            }
        }
        for idx in 0..hoisted_count {
            let child = self
                .nodes
                .get(slot)
                .and_then(|n| n.as_ref())
                .expect("live")
                .hoisted[idx];
            self.round_layout_incremental_inner(child, cumulative_x, cumulative_y);
        }
        if let Some(Some(n)) = self.nodes.get_mut(slot) {
            n.round_subtree_dirty = false;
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
