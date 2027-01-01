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
