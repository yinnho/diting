//! In-place out-of-flow (`position: absolute` / `position: fixed`) insertion,
//! recycling, and localized solve for [`FlowTree`].
//!
//! When an incremental DOM mutation only hides or shows definite-inset OOF
//! children under already-laid-out containing blocks, mutating `children` and
//! `hoisted` directly and running [`diting_taffy::compute_oof_layout_for_area`]
//! and targeted [`FlowTree::round_layout_incremental_inner`] preserves every
//! ancestor Taffy cache and skips full-tree `compute_root_layout` and rounding.

use super::*;
use diting_taffy::compute_oof_layout_for_area;
use diting_taffy::tree::{AxisStaticEdge, AxisStaticPosition, OofCandidate, OofPositioningArea};

impl<C> FlowTree<C> {
    /// Detach an out-of-flow child `root` from its parent's `children` and
    /// `hoisted` lists and recycle its entire subtree WITHOUT clearing
    /// ancestor Taffy caches or marking ancestors round-dirty.
    pub fn recycle_oof_subtree_preserving_caches(&mut self, root: NodeId) {
        if !self.exists(root) {
            return;
        }
        if let Some(p) = self.parent(root)
            && let Ok(pn) = self.get_mut(p)
        {
            pn.children.retain(|c| *c != root);
            pn.hoisted.retain(|c| *c != root);
        }
        self.recycle_detached_subtree(root);
    }

    /// Insert an out-of-flow `child` into `parent.children` at `idx` (clamped
    /// to `len`) WITHOUT invalidating ancestor Taffy caches or round-dirty
    /// flags. Callers must subsequently lay out `child` via
    /// [`Self::compute_oof_children_in_place_with_block_measure`] (or mark
    /// `parent` dirty on fallback).
    pub fn insert_oof_child_preserving_caches(
        &mut self,
        parent: NodeId,
        idx: usize,
        child: NodeId,
    ) -> Res<()> {
        if !self.exists(child) {
            return Err(TaffyError::InvalidChildNode(child));
        }
        if let Some(prev) = self.parent(child) {
            let _ = self.remove_child(prev, child);
        }
        self.set_parent(child, Some(parent))?;
        self.invalidate_round_origin(child);
        let kids = &mut self
            .get_mut(parent)
            .map_err(|_| TaffyError::InvalidParentNode(parent))?
            .children;
        kids.insert(idx.min(kids.len()), child);
        Ok(())
    }

    /// Replace an existing out-of-flow `old_child` at `parent.children[idx]`
    /// with `new_child` WITHOUT invalidating ancestor Taffy caches or
    /// round-dirty flags. Removes `old_child` from `parent.hoisted` and detaches
    /// its parent pointer (caller must recycle `old_child` after purging side
    /// maps and lay out `new_child` via
    /// [`Self::compute_oof_children_in_place_with_block_measure`]).
    pub fn replace_oof_child_preserving_caches(
        &mut self,
        parent: NodeId,
        idx: usize,
        old_child: NodeId,
        new_child: NodeId,
    ) -> Res<()> {
        if !self.exists(new_child) {
            return Err(TaffyError::InvalidChildNode(new_child));
        }
        if let Some(prev) = self.parent(new_child) {
            let _ = self.remove_child(prev, new_child);
        }
        {
            let pn = self
                .get_mut(parent)
                .map_err(|_| TaffyError::InvalidParentNode(parent))?;
            if pn.children.get(idx) != Some(&old_child) {
                return Err(TaffyError::InvalidChildNode(old_child));
            }
            pn.children[idx] = new_child;
            pn.hoisted.retain(|c| *c != old_child);
        }
        let _ = self.set_parent(old_child, None);
        self.set_parent(new_child, Some(parent))?;
        self.invalidate_round_origin(new_child);
        Ok(())
    }

    /// Recycle a detached OOF subtree whose root was already detached from its
    /// parent via [`Self::replace_oof_child_preserving_caches`], without
    /// touching any surviving node's Taffy cache.
    pub fn recycle_detached_oof_subtree(&mut self, root: NodeId) {
        if self.exists(root) {
            self.recycle_detached_subtree(root);
        }
    }

    /// Mutable access to a node's or word's attached context (e.g. for
    /// paint-only text color updates without rebuilding the Taffy subtree).
    pub fn get_node_context_mut(&mut self, node: NodeId) -> Option<&mut C> {
        match word_index(node) {
            Some(i) => self.words.get_mut(i)?.as_mut().map(|w| &mut w.ctx),
            None => self.get_mut(node).ok()?.ctx.as_mut(),
        }
    }

    /// Snapshot live nodes/words whose rounding flags are currently clean before
    /// building a detached subtree containing a `<table>` (table intrinsic
    /// sizing temporarily calls `disable_rounding()` / `enable_rounding()`,
    /// which otherwise sets `round_subtree_dirty = true` on every unrelated
    /// node in the persistent `FlowTree`).
    pub fn snapshot_clean_round_flags(&self) -> (Vec<u32>, Vec<u32>) {
        let mut clean_nodes = Vec::new();
        for i in 0..self.nodes.len {
            if let Some(Some(n)) = self.nodes.get(i)
                && !n.round_subtree_dirty
            {
                clean_nodes.push(i as u32);
            }
        }
        let mut clean_words = Vec::new();
        for i in 0..self.words.len {
            if let Some(Some(w)) = self.words.get(i)
                && !w.round_dirty
            {
                clean_words.push(i as u32);
            }
        }
        (clean_nodes, clean_words)
    }

    /// Restore clean rounding flags captured by [`Self::snapshot_clean_round_flags`]
    /// immediately after a detached `build_element_with_flags` call (which only
    /// allocates new detached slots and never modifies live pre-existing nodes).
    pub fn restore_clean_round_flags(&mut self, clean_nodes: &[u32], clean_words: &[u32]) {
        for &i in clean_nodes {
            if let Some(Some(n)) = self.nodes.get_mut(i as usize) {
                n.round_subtree_dirty = false;
            }
        }
        for &i in clean_words {
            if let Some(Some(w)) = self.words.get_mut(i as usize) {
                w.round_dirty = false;
            }
        }
    }

    /// Replace an existing in-flow `old_child` at `parent.children[idx]` with
    /// `new_child` WITHOUT invalidating `parent` or ancestor Taffy caches or
    /// `round_subtree_dirty` flags. Detaches `old_child`'s parent pointer;
    /// caller must recycle `old_child` after purging side maps and lay out
    /// `new_child` via [`Self::compute_contained_subtree_in_place_with_block_measure`].
    pub fn replace_child_preserving_caches(
        &mut self,
        parent: NodeId,
        idx: usize,
        old_child: NodeId,
        new_child: NodeId,
    ) -> Res<()> {
        if !self.exists(new_child) {
            return Err(TaffyError::InvalidChildNode(new_child));
        }
        if let Some(prev) = self.parent(new_child) {
            let _ = self.remove_child(prev, new_child);
        }
        {
            let pn = self
                .get_mut(parent)
                .map_err(|_| TaffyError::InvalidParentNode(parent))?;
            if pn.children.get(idx) != Some(&old_child) {
                return Err(TaffyError::InvalidChildNode(old_child));
            }
            pn.children[idx] = new_child;
        }
        let _ = self.set_parent(old_child, None);
        self.set_parent(new_child, Some(parent))?;
        self.invalidate_round_origin(new_child);
        Ok(())
    }

    /// True when in-flow `node` under `parent` qualifies as a definite-size
    /// relayout boundary whose outer border-box size cannot depend on its
    /// descendants, allowing in-place layout without disturbing ancestor caches.
    pub fn can_solve_contained_subtree_in_place(&self, parent: NodeId, node: NodeId) -> bool {
        use diting_taffy::style::AlignItemsKeyword;
        if word_index(parent).is_some() || word_index(node).is_some() {
            return false;
        }
        let (Ok(pn), Ok(nn)) = (self.get(parent), self.get(node)) else {
            return false;
        };
        if pn.round_subtree_dirty
            || nn.round_subtree_dirty
            || !pn.last_round_origin.0.is_finite()
            || !pn.last_round_origin.1.is_finite()
            || !nn.last_round_origin.0.is_finite()
            || !nn.last_round_origin.1.is_finite()
        {
            return false;
        }
        if nn.style.position.is_out_of_flow()
            || nn.style.display == Display::None
            || nn.style.aspect_ratio.is_some()
            || nn.style.size.height.is_auto()
            || nn
                .style
                .align_self
                .is_some_and(|a| a.keyword == AlignItemsKeyword::Baseline)
            || pn.style.align_items.keyword == AlignItemsKeyword::Baseline
        {
            return false;
        }
        let parent_plain_block = (pn.style.display == Display::Block
            && pn.style.flex_wrap != FlexWrap::Wrap)
            || pn.style.display == Display::FlowRoot;
        if parent_plain_block {
            // In a plain block container, an in-flow block/flex/grid child with
            // definite height has content-independent width whether `width` is
            // explicit or `auto` (stretched to parent content box).
            return matches!(
                nn.style.display,
                Display::Block | Display::FlowRoot | Display::Flex | Display::Grid
            );
        }
        if matches!(pn.style.display, Display::Flex | Display::Grid) {
            if nn.style.size.width.is_auto() {
                return false;
            }
            let min_independent = (nn.style.overflow.x != Overflow::Visible
                && nn.style.overflow.y != Overflow::Visible)
                || (!nn.style.min_size.width.is_auto() && !nn.style.min_size.height.is_auto());
            return min_independent;
        }
        false
    }

    /// Lay out and incrementally round a freshly swapped definite-size
    /// relayout-boundary `node` directly inside `parent_tnid` without running
    /// `compute_root_layout` or invalidating ancestor caches.
    ///
    /// Returns `Ok(true)` iff `node`'s outer size, margin-collapse outputs,
    /// OOF escape set, and unclipped scrollable-overflow contribution are all
    /// bit-identical to `old_ul` (and `node` was incrementally rounded in place);
    /// returns `Ok(false)` if any containment invariant broke (caller must mark
    /// `parent_tnid` dirty and run `re_solve_taffy`).
    #[allow(clippy::too_many_arguments)]
    pub fn compute_contained_subtree_in_place_with_block_measure<M>(
        &mut self,
        parent_tnid: NodeId,
        node: NodeId,
        old_ul: Layout,
        old_margins: Option<(CollapsibleMarginSet, CollapsibleMarginSet, bool)>,
        in_same_bfc: bool,
        mut measure: M,
    ) -> Res<bool>
    where
        M: FnMut(
            LayoutInput,
            NodeId,
            Option<&mut C>,
            &Style,
            Option<&mut BlockContext<'_>>,
        ) -> LayoutOutput,
    {
        if !self.exists(parent_tnid) || !self.exists(node) {
            return Ok(false);
        }
        let (parent_content_size, parent_cum) = {
            let pn = self.get(parent_tnid)?;
            if !pn.last_round_origin.0.is_finite() || !pn.last_round_origin.1.is_finite() {
                return Ok(false);
            }
            let p_ul = pn.unrounded;
            let pcs = Size {
                width: (p_ul.size.width
                    - p_ul.border.horizontal_axis_sum()
                    - p_ul.padding.horizontal_axis_sum()
                    - p_ul.scrollbar_size.width)
                    .max(0.0),
                height: (p_ul.size.height
                    - p_ul.border.vertical_axis_sum()
                    - p_ul.padding.vertical_axis_sum()
                    - p_ul.scrollbar_size.height)
                    .max(0.0),
            };
            let cum = (
                pn.last_round_origin.0 + p_ul.location.x,
                pn.last_round_origin.1 + p_ul.location.y,
            );
            (pcs, cum)
        };
        let (node_overflow, node_contain) = {
            let nn = self.get(node)?;
            (nn.style.overflow, nn.style.contain)
        };

        // Snapshot ancestors whose `round_subtree_dirty` is currently false so
        // `set_unrounded_layout` inside `node` does not leave clean ancestors
        // dirty after we round `node` in place.
        let mut clean_ancestors: Vec<NodeId> = Vec::with_capacity(16);
        let max_hops = self.nodes.len + 16;
        let mut cur = Some(parent_tnid);
        let mut hops = 0usize;
        while let Some(id) = cur {
            hops += 1;
            if hops > max_hops || word_index(id).is_some() {
                break;
            }
            let Ok(n) = self.get(id) else { break };
            if !n.round_subtree_dirty {
                clean_ancestors.push(id);
            }
            cur = n.parent;
        }

        let inputs = LayoutInput {
            run_mode: RunMode::PerformLayout,
            sizing_mode: SizingMode::InherentSize,
            axis: diting_taffy::RequestedAxis::Both,
            known_dimensions: Size {
                width: Some(old_ul.size.width),
                height: Some(old_ul.size.height),
            },
            known_dimensions_are_definite: Size {
                width: true,
                height: true,
            },
            parent_size: Size {
                width: Some(parent_content_size.width),
                height: Some(parent_content_size.height),
            },
            available_space: Size {
                width: AvailableSpace::Definite(old_ul.size.width),
                height: AvailableSpace::Definite(old_ul.size.height),
            },
            vertical_margins_are_collapsible: if in_same_bfc { Line::TRUE } else { Line::FALSE },
        };

        let out = {
            let mut view = View {
                tree: self,
                measure: &mut measure,
            };
            view.compute(node, inputs, None)
        };

        if !out.oof_candidates.is_empty()
            || out.size.width.to_bits() != old_ul.size.width.to_bits()
            || out.size.height.to_bits() != old_ul.size.height.to_bits()
        {
            return Ok(false);
        }

        if in_same_bfc {
            let margins_match = match old_margins {
                Some((tm, bm, ct)) => {
                    out.top_margin == tm
                        && out.bottom_margin == bm
                        && out.margins_can_collapse_through == ct
                }
                None => {
                    (old_ul.border.top > 0.0
                        || old_ul.padding.top > 0.0
                        || out.top_margin == CollapsibleMarginSet::ZERO)
                        && (old_ul.border.bottom > 0.0
                            || old_ul.padding.bottom > 0.0
                            || out.bottom_margin == CollapsibleMarginSet::ZERO)
                        && !out.margins_can_collapse_through
                }
            };
            if !margins_match {
                return Ok(false);
            }
        }

        let clips_overflow = (node_overflow.x != Overflow::Visible
            && node_overflow.y != Overflow::Visible)
            || node_contain.contains(Contain::LAYOUT)
            || node_contain.contains(Contain::PAINT);
        if !clips_overflow {
            let old_r = old_ul.scrollable_overflow_rect.rect();
            let new_r = out.scrollable_overflow_rect.rect();
            let within_box = |r: Rect<f32>, sz: Size<f32>| {
                r.left >= 0.0 && r.top >= 0.0 && r.right <= sz.width && r.bottom <= sz.height
            };
            let same_ov = out.scrollable_overflow_rect == old_ul.scrollable_overflow_rect
                || (within_box(old_r, old_ul.size) && within_box(new_r, out.size));
            if !same_ov {
                return Ok(false);
            }
        }

        {
            let nn = self.get_mut(node)?;
            nn.unrounded = Layout {
                order: old_ul.order,
                location: old_ul.location,
                size: out.size,
                scrollable_overflow_rect: out.scrollable_overflow_rect,
                scrollbar_size: old_ul.scrollbar_size,
                border: old_ul.border,
                padding: old_ul.padding,
                margin: old_ul.margin,
            };
            nn.last_round_origin = (f32::NAN, f32::NAN);
        }
        if self.rounding {
            self.round_layout_incremental_inner(node, parent_cum.0, parent_cum.1);
        }
        for &anc in &clean_ancestors {
            if let Some(Some(n)) = self.nodes.get_mut(usize::from(anc)) {
                n.round_subtree_dirty = false;
            }
        }
        Ok(true)
    }

    /// Compute the exact OOF positioning area, writing direction, and parent
    /// cumulative rounding origin for `parent` (matching
    /// [`Self::compute_oof_children_in_place_with_block_measure`] bit-for-bit).
    pub fn oof_positioning_area(
        &self,
        parent: NodeId,
        icb_node: NodeId,
        viewport_width: f32,
    ) -> Option<(OofPositioningArea, Direction, (f32, f32))> {
        let pn = self.get(parent).ok()?;
        if !pn.last_round_origin.0.is_finite() || !pn.last_round_origin.1.is_finite() {
            return None;
        }
        let layout = pn.unrounded;
        let direction = pn.style.direction;
        let area = if parent == icb_node {
            let area_inset = layout.border
                + Rect {
                    left: 0.0,
                    right: layout.scrollbar_size.width,
                    top: 0.0,
                    bottom: layout.scrollbar_size.height,
                };
            let root_padding_box_h = layout.size.height - area_inset.vertical_axis_sum();
            OofPositioningArea {
                size: Size {
                    width: (viewport_width - layout.scrollbar_size.width).max(0.0),
                    height: root_padding_box_h,
                },
                offset: Point {
                    x: -layout.location.x,
                    y: area_inset.top,
                },
            }
        } else {
            let border = layout.border;
            OofPositioningArea {
                size: layout.size - border.sum_axes(),
                offset: Point {
                    x: border.left,
                    y: border.top,
                },
            }
        };
        let cum = (
            pn.last_round_origin.0 + layout.location.x,
            pn.last_round_origin.1 + layout.location.y,
        );
        Some((area, direction, cum))
    }

    /// Update an existing OOF child's `inset` and `unrounded.location` and
    /// incrementally re-round ONLY its subtree, leaving `parent` and all
    /// ancestor Taffy caches and `round_subtree_dirty` flags untouched.
    pub fn update_oof_inset_and_reposition_preserving_caches(
        &mut self,
        child: NodeId,
        new_inset: Rect<LengthPercentageAuto>,
        new_unrounded_loc: Point<f32>,
        parent_cum: (f32, f32),
    ) -> Res<()> {
        {
            let cn = self.get_mut(child)?;
            cn.style.inset = new_inset;
            cn.style_flags = round::compute_style_flags(&cn.style);
            cn.unrounded.location = new_unrounded_loc;
            cn.last_round_origin = (f32::NAN, f32::NAN);
        }
        if self.rounding {
            self.round_layout_incremental_inner(child, parent_cum.0, parent_cum.1);
        }
        Ok(())
    }

    /// Update an existing OOF child's `Style` and clear ONLY `child`'s own
    /// layout cache (preserving `parent` and all ancestor caches) prior to
    /// [`Self::compute_oof_children_in_place_with_block_measure`].
    pub fn update_oof_style_preserving_caches(&mut self, child: NodeId, style: Style) -> Res<()> {
        let flags = round::compute_style_flags(&style);
        let cache_idx = {
            let cn = self.get_mut(child)?;
            cn.style = style;
            cn.style_flags = flags;
            cn.last_round_origin = (f32::NAN, f32::NAN);
            cn.cache_idx
        };
        if cache_idx != NO_CACHE {
            self.caches[cache_idx as usize].clear();
        }
        Ok(())
    }

    /// True when `parent` is a valid containing block for in-place OOF layout
    /// (clean, finite round origin, no active/forced scrollbars, not wrapped
    /// block, grid has detailed track info).
    pub fn can_solve_oof_parent_in_place(&self, parent: NodeId, icb_node: NodeId) -> bool {
        if word_index(parent).is_some() {
            return false;
        }
        let Ok(pn) = self.get(parent) else {
            return false;
        };
        if pn.round_subtree_dirty
            || !pn.last_round_origin.0.is_finite()
            || !pn.last_round_origin.1.is_finite()
        {
            return false;
        }
        if pn.unrounded.scrollbar_size.width != 0.0
            || pn.unrounded.scrollbar_size.height != 0.0
            || (pn.style.scrollbar_width != 0.0
                && (pn.style.overflow.x == Overflow::Scroll
                    || pn.style.overflow.y == Overflow::Scroll))
        {
            return false;
        }
        if parent == icb_node {
            return true;
        }
        if pn.children.is_empty()
            || !pn.style.position.is_positioned()
            || pn.style.display == Display::None
            || (pn.style.display == Display::Block && pn.style.flex_wrap == FlexWrap::Wrap)
        {
            return false;
        }
        if pn.style.display == Display::Grid && !matches!(pn.detailed, DetailedLayoutInfo::Grid(_))
        {
            return false;
        }
        true
    }

    /// True when a newly built, not-yet-inserted OOF `child` can be solved and
    /// rounded in place directly against `parent`'s existing `unrounded`
    /// geometry and `last_round_origin` without re-solving `parent` or its
    /// ancestors.
    pub fn can_solve_oof_child_in_place(
        &self,
        parent: NodeId,
        icb_node: NodeId,
        child: NodeId,
    ) -> bool {
        if word_index(parent).is_some() || word_index(child).is_some() {
            return false;
        }
        let (Ok(pn), Ok(cn)) = (self.get(parent), self.get(child)) else {
            return false;
        };
        if pn.round_subtree_dirty
            || !pn.last_round_origin.0.is_finite()
            || !pn.last_round_origin.1.is_finite()
        {
            return false;
        }
        if pn.unrounded.scrollbar_size.width != 0.0
            || pn.unrounded.scrollbar_size.height != 0.0
            || (pn.style.scrollbar_width != 0.0
                && (pn.style.overflow.x == Overflow::Scroll
                    || pn.style.overflow.y == Overflow::Scroll))
        {
            return false;
        }
        if cn.style.position != Position::Absolute || cn.style.display == Display::None {
            return false;
        }
        let inset = cn.style.inset;
        let has_horiz = !inset.left.is_auto() || !inset.right.is_auto();
        let has_vert = !inset.top.is_auto() || !inset.bottom.is_auto();
        if !has_horiz || !has_vert {
            return false;
        }
        if parent == icb_node {
            return true;
        }
        if pn.children.is_empty()
            || !pn.style.position.is_positioned()
            || pn.style.display == Display::None
            || (pn.style.display == Display::Block && pn.style.flex_wrap == FlexWrap::Wrap)
        {
            return false;
        }
        if pn.style.display == Display::Grid && !matches!(pn.detailed, DetailedLayoutInfo::Grid(_))
        {
            return false;
        }
        true
    }

    /// Lay out and incrementally round one or more freshly inserted definite-inset
    /// OOF children directly against their containing blocks without running
    /// `compute_root_layout` or disturbing ancestor caches.
    ///
    /// Returns `Ok(true)` if every OOF child was claimed and laid out in place;
    /// returns `Ok(false)` if any child surfaced an unclaimed OOF candidate
    /// (caller should mark the affected parents dirty and run full `re_solve_taffy`).
    pub fn compute_oof_children_in_place_with_block_measure<M>(
        &mut self,
        icb_node: NodeId,
        viewport_width: f32,
        shows: &[(NodeId, NodeId, usize)],
        mut measure: M,
    ) -> Res<bool>
    where
        M: FnMut(
            LayoutInput,
            NodeId,
            Option<&mut C>,
            &Style,
            Option<&mut BlockContext<'_>>,
        ) -> LayoutOutput,
    {
        let mut clean_ancestors: Vec<NodeId> = Vec::with_capacity(16);
        let max_hops = self.nodes.len + 16;
        for &(parent_tnid, child_tnid, order_idx) in shows {
            if !self.exists(parent_tnid) || !self.exists(child_tnid) {
                return Ok(false);
            }
            let (area, direction, claims, parent_cum) = {
                let pn = self.get(parent_tnid)?;
                if !pn.last_round_origin.0.is_finite() || !pn.last_round_origin.1.is_finite() {
                    return Ok(false);
                }
                let layout = pn.unrounded;
                let direction = pn.style.direction;
                let (area, claims) = if parent_tnid == icb_node {
                    // Matches `diting_taffy::compute_root_layout` for
                    // `available_space = { width: Definite(viewport_width), height: MaxContent }`.
                    let area_inset = layout.border
                        + Rect {
                            left: 0.0,
                            right: layout.scrollbar_size.width,
                            top: 0.0,
                            bottom: layout.scrollbar_size.height,
                        };
                    let root_padding_box_h = layout.size.height - area_inset.vertical_axis_sum();
                    (
                        OofPositioningArea {
                            size: Size {
                                width: (viewport_width - layout.scrollbar_size.width).max(0.0),
                                height: root_padding_box_h,
                            },
                            offset: Point {
                                x: -layout.location.x,
                                y: area_inset.top,
                            },
                        },
                        ContainingBlockClaims::ALL,
                    )
                } else {
                    let border = layout.border;
                    (
                        OofPositioningArea {
                            size: layout.size - border.sum_axes(),
                            offset: Point {
                                x: border.left,
                                y: border.top,
                            },
                        },
                        pn.style.is_containing_block(),
                    )
                };
                let cum = (
                    pn.last_round_origin.0 + layout.location.x,
                    pn.last_round_origin.1 + layout.location.y,
                );
                (area, direction, claims, cum)
            };

            // Snapshot ancestors whose `round_subtree_dirty` is currently false
            // so `set_unrounded_layout(child_tnid)`'s upward `mark_round_dirty`
            // does not leave clean ancestors dirty after we round `hoisted`.
            clean_ancestors.clear();
            let mut cur = Some(parent_tnid);
            let mut hops = 0usize;
            while let Some(id) = cur {
                hops += 1;
                if hops > max_hops || word_index(id).is_some() {
                    break;
                }
                let Ok(n) = self.get(id) else { break };
                if !n.round_subtree_dirty {
                    clean_ancestors.push(id);
                }
                cur = n.parent;
            }

            let candidate = OofCandidate {
                node: child_tnid,
                order: order_idx as u32,
                position: Position::Absolute,
                static_position: Point {
                    x: AxisStaticPosition::from_edge(0.0, AxisStaticEdge::Start),
                    y: AxisStaticPosition::from_edge(0.0, AxisStaticEdge::Start),
                },
            };

            let result = {
                let mut view = View {
                    tree: self,
                    measure: &mut measure,
                };
                compute_oof_layout_for_area(
                    &mut view,
                    parent_tnid,
                    &[candidate],
                    area,
                    direction,
                    claims,
                )
            };

            if !result.unclaimed.is_empty() {
                return Ok(false);
            }
            if !result.hoisted.is_empty() {
                let pn = self.get_mut(parent_tnid)?;
                for &h in &result.hoisted {
                    if !pn.hoisted.contains(&h) {
                        pn.hoisted.push(h);
                    }
                }
            }
            if self.rounding {
                for &h in &result.hoisted {
                    self.round_layout_incremental_inner(h, parent_cum.0, parent_cum.1);
                }
            }
            for &anc in &clean_ancestors {
                if let Some(Some(n)) = self.nodes.get_mut(usize::from(anc)) {
                    n.round_subtree_dirty = false;
                }
            }
        }
        Ok(true)
    }
}
