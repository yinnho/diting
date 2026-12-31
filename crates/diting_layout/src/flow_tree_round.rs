//! Incremental pixel-rounding for [`FlowTree`].
//!
//! Tracks `round_subtree_dirty` and `last_round_origin` per node/word so warm
//! incremental solves skip rounding clean subtrees while matching
//! `diting_taffy::round_layout`'s `(v + 0.5).floor()` and `ScrollableOverflow`
//! rounding bit-for-bit.

use super::*;

pub(super) const STYLE_PLAIN_BLOCK: u8 = 1 << 0;
pub(super) const STYLE_PCT_WIDTH: u8 = 1 << 1;
pub(super) const STYLE_PCT_MIN_MAX_H: u8 = 1 << 2;
pub(super) const STYLE_PCT_SIZE_H: u8 = 1 << 3;
pub(super) const STYLE_IS_OOF: u8 = 1 << 4;
pub(super) const STYLE_WORD_ROW_OK: u8 = 1 << 5;

#[inline]
pub(super) fn compute_style_flags(s: &Style) -> u8 {
    use diting_taffy::style::{
        AlignContentKeyword, AlignItemsKeyword, AlignmentSafety, FlexDirection,
    };
    let mut flags = 0u8;
    if (s.display == Display::Block && s.flex_wrap != FlexWrap::Wrap)
        || s.display == Display::FlowRoot
    {
        flags |= STYLE_PLAIN_BLOCK;
    }
    let width_tags = s.size.width.into_raw().tag()
        | s.min_size.width.into_raw().tag()
        | s.max_size.width.into_raw().tag()
        | s.padding.left.into_raw().tag()
        | s.padding.right.into_raw().tag()
        | s.padding.top.into_raw().tag()
        | s.padding.bottom.into_raw().tag()
        | s.border.left.into_raw().tag()
        | s.border.right.into_raw().tag()
        | s.border.top.into_raw().tag()
        | s.border.bottom.into_raw().tag()
        | s.margin.top.into_raw().tag()
        | s.margin.bottom.into_raw().tag();
    if (width_tags & diting_taffy::style::CompactLength::PERCENTAGE_BIT) != 0 {
        flags |= STYLE_PCT_WIDTH;
    }
    if s.min_size.height.into_raw().uses_percentage()
        || s.max_size.height.into_raw().uses_percentage()
    {
        flags |= STYLE_PCT_MIN_MAX_H;
    }
    if s.size.height.into_raw().uses_percentage() {
        flags |= STYLE_PCT_SIZE_H;
    }
    if s.position.is_out_of_flow() && s.display != Display::None {
        flags |= STYLE_IS_OOF;
    }
    if s.flex_direction == FlexDirection::Row
        && matches!(s.flex_wrap, FlexWrap::Wrap | FlexWrap::NoWrap)
        && s.direction == Direction::Ltr
        && s.aspect_ratio.is_none()
        && s.contain == Contain::NONE
        && s.overflow.x == Overflow::Visible
        && s.overflow.y == Overflow::Visible
        && s.gap.width.into_raw().is_zero()
        && s.gap.height.into_raw().is_zero()
        && s.padding.left.into_raw().is_zero()
        && s.padding.right.into_raw().is_zero()
        && s.padding.top.into_raw().is_zero()
        && s.padding.bottom.into_raw().is_zero()
        && s.border.left.into_raw().is_zero()
        && s.border.right.into_raw().is_zero()
        && s.border.top.into_raw().is_zero()
        && s.border.bottom.into_raw().is_zero()
        && s.size.width.is_auto()
        && s.size.height.is_auto()
        && s.min_size.width.is_auto()
        && s.min_size.height.is_auto()
        && s.max_size.width.is_auto()
        && s.max_size.height.is_auto()
        && matches!(
            s.align_items.keyword,
            AlignItemsKeyword::Normal
                | AlignItemsKeyword::Stretch
                | AlignItemsKeyword::FlexStart
                | AlignItemsKeyword::Start
        )
        && matches!(
            s.align_content.keyword,
            AlignContentKeyword::Normal
                | AlignContentKeyword::Stretch
                | AlignContentKeyword::FlexStart
                | AlignContentKeyword::Start
        )
        && matches!(
            s.justify_content.keyword,
            AlignContentKeyword::Normal
                | AlignContentKeyword::FlexStart
                | AlignContentKeyword::Start
                | AlignContentKeyword::FlexEnd
                | AlignContentKeyword::End
                | AlignContentKeyword::Center
        )
        && !(matches!(s.justify_content.safety, AlignmentSafety::Safe)
            && !matches!(
                s.justify_content.keyword,
                AlignContentKeyword::Normal
                    | AlignContentKeyword::FlexStart
                    | AlignContentKeyword::Start
            ))
    {
        flags |= STYLE_WORD_ROW_OK;
    }
    flags
}

#[inline(always)]
pub(super) fn normalize_cache_input_flags(
    flags: u8,
    has_children: bool,
    input: &LayoutInput,
) -> LayoutInput {
    let mut norm = *input;
    if has_children && (flags & STYLE_PLAIN_BLOCK) != 0 && norm.known_dimensions.height.is_none() {
        norm.available_space.height = AvailableSpace::MaxContent;
    }
    if norm.parent_size.width.is_some() && (flags & STYLE_PCT_WIDTH) == 0 {
        norm.parent_size.width = None;
    }
    if norm.parent_size.height.is_some()
        && (flags & STYLE_PCT_MIN_MAX_H) == 0
        && ((flags & STYLE_PCT_SIZE_H) == 0
            || (norm.sizing_mode == SizingMode::ContentSize
                && norm.known_dimensions.width.is_some()
                && norm.known_dimensions.height.is_some()
                && norm.vertical_margins_are_collapsible == Line::FALSE))
    {
        norm.parent_size.height = None;
    }
    norm
}

#[inline]
pub(super) fn normalize_cache_input_node<C>(n: &Node<C>, input: &LayoutInput) -> LayoutInput {
    normalize_cache_input_flags(n.style_flags, !n.children.is_empty(), input)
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

    /// Zero-allocation bit-exact fast path for pure-[`Word`] row flex containers
    /// (inline text runs with `Display::Block + FlexWrap::Wrap` or
    /// `Display::Flex + FlexWrap::{Wrap, NoWrap}`). Bypasses `FlexItem` heap
    /// allocation and generic 16-step flexbox layout while matching
    /// `compute_flexbox_layout` bit-for-bit on `LayoutOutput` and every word's
    /// unrounded `Layout`. Returns `None` to fall back on any non-trivial style
    /// or shrinking/overflow case.
    pub(super) fn try_compute_word_row(
        &mut self,
        id: NodeId,
        inputs: LayoutInput,
    ) -> Option<LayoutOutput> {
        use diting_taffy::RequestedAxis;
        use diting_taffy::style::AlignContentKeyword;
        use diting_taffy::tree::{
            Baselines, OofCandidates, OofPositioningArea, ScrollableOverflow,
        };

        let (is_wrap, justify_kw, align_content_stretch, child_count) = {
            let n = self.n(id);
            // O(1) fast reject: precomputed `STYLE_WORD_ROW_OK` + first child `WORD` bit.
            if (n.style_flags & STYLE_WORD_ROW_OK) == 0
                || n.children.is_empty()
                || word_index(n.children[0]).is_none()
                || !n.children[1..].iter().all(|&c| word_index(c).is_some())
            {
                return None;
            }
            let s = &n.style;
            (
                s.flex_wrap == FlexWrap::Wrap,
                s.justify_content.keyword,
                matches!(
                    s.align_content.keyword,
                    AlignContentKeyword::Normal | AlignContentKeyword::Stretch
                ),
                n.children.len(),
            )
        };

        let known = inputs.known_dimensions;
        // When the parent passed an indefinite `known.width`, `flexbox` disables wrapping.
        let known_width_definite =
            inputs.known_dimensions_are_definite.width || known.width.is_none();
        let effective_wrap = is_wrap && known_width_definite;

        if inputs.run_mode == RunMode::ComputeSize {
            if let Size {
                width: Some(width),
                height: Some(height),
            } = known
            {
                return Some(LayoutOutput::from_outer_size(Size { width, height }));
            }
            if inputs.axis == RequestedAxis::Horizontal
                && let Some(width) = known.width
            {
                return Some(LayoutOutput::from_outer_size(Size { width, height: 0.0 }));
            }
        }

        let avail_w = match known.width {
            Some(w) => AvailableSpace::Definite(w.max(0.0)),
            None => match inputs.available_space.width {
                AvailableSpace::Definite(w) => AvailableSpace::Definite(w.max(0.0)),
                other => other,
            },
        };

        // Pass 1: compute line breaks and outer dimensions with zero heap allocation.
        // Stack buffer stores `(end_child_idx, line_width, line_height)` for up to 32 lines.
        let mut lines: [(usize, f32, f32); 32] = [(0, 0.0, 0.0); 32];
        let mut line_count = 0usize;
        let mut longest_line = 0.0f32;
        let mut total_line_h = 0.0f32;
        let mut any_unpinned_overflow = false;
        let mut first_word_h = 0.0f32;

        {
            let parent_slot = usize::from(id);
            let children = &self
                .tree
                .nodes
                .get(parent_slot)
                .and_then(|n| n.as_ref())
                .expect("live")
                .children;
            let words = &self.tree.words;

            if !effective_wrap || avail_w == AvailableSpace::MaxContent {
                let mut sum_w = 0.0f32;
                let mut max_h = 0.0f32;
                let mut any_unpinned = false;
                for (i, &cid) in children.iter().enumerate() {
                    let w = words
                        .get(word_index(cid).expect("checked word"))
                        .and_then(|x| x.as_ref())
                        .expect("live word");
                    let ww = w.size.width.max(0.0);
                    let wh = w.size.height.max(0.0);
                    if i == 0 {
                        first_word_h = wh;
                    }
                    sum_w += ww;
                    max_h = max_h.max(wh);
                    if !w.pinned {
                        any_unpinned = true;
                    }
                }
                let outer_w = known.width.unwrap_or(sum_w).max(0.0);
                if sum_w > outer_w && any_unpinned {
                    any_unpinned_overflow = true;
                }
                lines[0] = (child_count, sum_w, max_h);
                line_count = 1;
                longest_line = sum_w;
                total_line_h = max_h;
            } else if avail_w == AvailableSpace::MinContent {
                if inputs.run_mode == RunMode::PerformLayout {
                    return None;
                }
                let mut max_w = 0.0f32;
                for &cid in children.iter() {
                    let w = words
                        .get(word_index(cid).expect("checked word"))
                        .and_then(|x| x.as_ref())
                        .expect("live word");
                    max_w = max_w.max(w.size.width.max(0.0));
                    total_line_h += w.size.height.max(0.0);
                }
                let outer_w = known.width.unwrap_or(max_w).max(0.0);
                if inputs.axis == RequestedAxis::Horizontal {
                    return Some(LayoutOutput::from_outer_size(Size {
                        width: outer_w,
                        height: 0.0,
                    }));
                }
                let outer_h = known.height.unwrap_or(total_line_h).max(0.0);
                return Some(LayoutOutput::from_outer_size(Size {
                    width: outer_w,
                    height: outer_h,
                }));
            } else if let AvailableSpace::Definite(limit) = avail_w {
                let mut line_len = 0.0f32;
                let mut line_h = 0.0f32;
                let mut in_line = 0usize;
                for (i, &cid) in children.iter().enumerate() {
                    let w = words
                        .get(word_index(cid).expect("checked word"))
                        .and_then(|x| x.as_ref())
                        .expect("live word");
                    let ww = w.size.width.max(0.0);
                    let wh = w.size.height.max(0.0);
                    if i == 0 {
                        first_word_h = wh;
                    }
                    let next_len = line_len + ww;
                    if next_len > limit && in_line != 0 {
                        if line_count < lines.len() {
                            lines[line_count] = (i, line_len, line_h);
                        }
                        line_count += 1;
                        longest_line = longest_line.max(line_len);
                        total_line_h += line_h;
                        line_len = ww;
                        line_h = wh;
                        in_line = 1;
                        if ww > limit && !w.pinned {
                            any_unpinned_overflow = true;
                        }
                    } else {
                        line_len = next_len;
                        line_h = line_h.max(wh);
                        in_line += 1;
                        if in_line == 1 && ww > limit && !w.pinned {
                            any_unpinned_overflow = true;
                        }
                    }
                }
                if line_count < lines.len() {
                    lines[line_count] = (child_count, line_len, line_h);
                }
                line_count += 1;
                longest_line = longest_line.max(line_len);
                total_line_h += line_h;
            }
        }

        if any_unpinned_overflow {
            return None;
        }

        let outer_w = known
            .width
            .unwrap_or_else(|| {
                if effective_wrap
                    && matches!(avail_w, AvailableSpace::Definite(_))
                    && line_count > 1
                {
                    longest_line.max(avail_w.into_option().unwrap_or(0.0))
                } else {
                    longest_line
                }
            })
            .max(0.0);

        if inputs.run_mode == RunMode::ComputeSize {
            if inputs.axis == RequestedAxis::Horizontal {
                return Some(LayoutOutput::from_outer_size(Size {
                    width: outer_w,
                    height: 0.0,
                }));
            }
            let outer_h = known.height.unwrap_or(total_line_h).max(0.0);
            return Some(LayoutOutput::from_outer_size(Size {
                width: outer_w,
                height: outer_h,
            }));
        }

        // PerformLayout: bail on >32 lines or multi-line stretched align-content
        // so the generic flexbox solver handles those rare cases.
        if line_count > lines.len() {
            return None;
        }
        let outer_h = known.height.unwrap_or(total_line_h).max(0.0);
        if align_content_stretch && line_count > 1 && outer_h > total_line_h {
            return None;
        }

        // Pass 2: commit word layouts directly and compute scrollable overflow.
        let mut overflow_rect = Rect::ZERO;
        let mut cur_y = 0.0f32;
        let mut start = 0usize;
        let mut any_round_dirty = false;
        let parent_slot = usize::from(id);
        {
            let FlowTree { nodes, words, .. } = self.tree;
            let children = &nodes
                .get(parent_slot)
                .and_then(|n| n.as_ref())
                .expect("live")
                .children;
            for &(end, line_w, line_h) in &lines[..line_count] {
                let free_x = outer_w - line_w;
                let mut cur_x = match justify_kw {
                    AlignContentKeyword::Center => free_x / 2.0,
                    AlignContentKeyword::End | AlignContentKeyword::FlexEnd => free_x,
                    _ => 0.0,
                };
                for (order, &cid) in children[start..end].iter().enumerate() {
                    let wi = word_index(cid).expect("checked word");
                    let w = words
                        .get_mut(wi)
                        .and_then(|x| x.as_mut())
                        .expect("live word");
                    let ww = w.size.width.max(0.0);
                    let wh = w.size.height.max(0.0);
                    let layout = Layout {
                        order: (start + order) as u32,
                        size: Size {
                            width: ww,
                            height: wh,
                        },
                        scrollable_overflow_rect: ScrollableOverflow::ZERO,
                        scrollbar_size: Size::ZERO,
                        location: Point { x: cur_x, y: cur_y },
                        padding: Rect::ZERO,
                        border: Rect::ZERO,
                        margin: Rect::ZERO,
                    };
                    if w.round_dirty || !layout_bits_eq(&w.unrounded, &layout) {
                        w.unrounded = layout;
                        w.round_dirty = true;
                        any_round_dirty = true;
                    }
                    if ww > 0.0 && wh > 0.0 {
                        overflow_rect = overflow_rect.union(Rect {
                            left: cur_x,
                            right: cur_x + ww,
                            top: cur_y,
                            bottom: cur_y + wh,
                        });
                    }
                    cur_x += ww;
                }
                cur_y += line_h;
                start = end;
            }
        }
        if any_round_dirty {
            self.tree.mark_round_dirty(id);
        }

        let container_size = Size {
            width: outer_w,
            height: outer_h,
        };
        let mut out = LayoutOutput::from_sizes_and_baselines(
            container_size,
            ScrollableOverflow::new(overflow_rect, Point { x: false, y: false }),
            Baselines::from_first(Some(first_word_h)),
        );
        out.oof_candidates = OofCandidates::NONE;
        out.oof_positioning_area = Some(OofPositioningArea {
            size: container_size,
            offset: Point::ZERO,
        });
        Some(out)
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
        type RoundFrame = (NodeId, f32, f32, f32, f32);
        let mut stack_buf: [std::mem::MaybeUninit<RoundFrame>; 64] =
            [const { std::mem::MaybeUninit::uninit() }; 64];
        let mut sp = 0usize;
        let mut overflow: Vec<RoundFrame> = Vec::new();
        let Self { nodes, words, .. } = self;

        let mut cur_frame = Some((
            root,
            start_x,
            start_y,
            taffy_round(start_x),
            taffy_round(start_y),
        ));
        let pop_next = |stack_buf: &[std::mem::MaybeUninit<RoundFrame>; 64],
                        sp: &mut usize,
                        overflow: &mut Vec<RoundFrame>|
         -> Option<RoundFrame> {
            if let Some(f) = overflow.pop() {
                return Some(f);
            }
            if *sp > 0 {
                *sp -= 1;
                // SAFETY: `stack_buf[0..*sp]` entries were initialized on push.
                return Some(unsafe { stack_buf[*sp].assume_init() });
            }
            None
        };

        while let Some((node_id, parent_x, parent_y, parent_rx, parent_ry)) = cur_frame
            .take()
            .or_else(|| pop_next(&stack_buf, &mut sp, &mut overflow))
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
            let (cumulative_x, cumulative_y, rx, ry, child_len, has_hoisted, only_child) = {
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
                let clen = n.children.len();
                let hh = !n.hoisted.is_empty();
                let only = if clen == 1 && !hh {
                    Some(n.children[0])
                } else {
                    None
                };
                (cx, cy, rx, ry, clen, hh, only)
            };
            if child_len == 0 && !has_hoisted {
                continue;
            }
            let cx_bits = cumulative_x.to_bits();
            let cy_bits = cumulative_y.to_bits();
            // Zero-stack tail-loop fast path for single-child wrapper chains.
            if let Some(child) = only_child {
                if let Some(wi) = word_index(child) {
                    if let Some(Some(w)) = words.get_mut(wi)
                        && (w.round_dirty
                            || w.last_round_origin.0.to_bits() != cx_bits
                            || w.last_round_origin.1.to_bits() != cy_bits)
                    {
                        let (layout, _, _, _, _) =
                            round_single_layout(w.unrounded, cumulative_x, cumulative_y, rx, ry);
                        w.final_layout = layout;
                        w.round_dirty = false;
                        w.last_round_origin = (cumulative_x, cumulative_y);
                    }
                } else {
                    let cn = nodes
                        .get(usize::from(child))
                        .and_then(|n| n.as_ref())
                        .expect("live child");
                    if (cn.style_flags & STYLE_IS_OOF) == 0
                        && (cn.round_subtree_dirty
                            || cn.last_round_origin.0.to_bits() != cx_bits
                            || cn.last_round_origin.1.to_bits() != cy_bits)
                    {
                        cur_frame = Some((child, cumulative_x, cumulative_y, rx, ry));
                    }
                }
                continue;
            }
            let parent = nodes.get(slot).and_then(|n| n.as_ref()).expect("live");
            if has_hoisted {
                for &child in parent.hoisted.iter().rev() {
                    let f = (child, cumulative_x, cumulative_y, rx, ry);
                    if sp < stack_buf.len() {
                        stack_buf[sp].write(f);
                        sp += 1;
                    } else {
                        overflow.push(f);
                    }
                }
            }
            if child_len > 0 {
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
                        let oof = (cn.style_flags & STYLE_IS_OOF) != 0;
                        if !oof
                            && (cn.round_subtree_dirty
                                || cn.last_round_origin.0.to_bits() != cx_bits
                                || cn.last_round_origin.1.to_bits() != cy_bits)
                        {
                            let f = (child, cumulative_x, cumulative_y, rx, ry);
                            if sp < stack_buf.len() {
                                stack_buf[sp].write(f);
                                sp += 1;
                            } else {
                                overflow.push(f);
                            }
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
    fn wave19d_try_compute_word_row_bit_exact_with_flexbox() {
        use diting_taffy::RequestedAxis;
        use diting_taffy::style::{AlignItems, JustifyContent};

        let word_sets: &[&[(f32, f32, bool)]] = &[
            &[(40.0, 16.0, false)],
            &[
                (42.5, 16.0, false),
                (5.0, 16.0, false),
                (63.25, 18.0, false),
                (5.0, 16.0, false),
                (78.75, 16.0, false),
                (5.0, 16.0, false),
                (31.0, 14.0, false),
            ],
            &[
                (120.0, 20.0, true),
                (85.5, 20.0, true),
                (0.0, 0.0, false),
                (45.25, 24.0, false),
            ],
        ];
        for words in word_sets {
            for &wrap in &[FlexWrap::Wrap, FlexWrap::NoWrap] {
                for &justify in &[
                    JustifyContent::NORMAL,
                    JustifyContent::FLEX_START,
                    JustifyContent::CENTER,
                    JustifyContent::FLEX_END,
                ] {
                    for &rm in &[RunMode::ComputeSize, RunMode::PerformLayout] {
                        for &axis in &[
                            RequestedAxis::Both,
                            RequestedAxis::Horizontal,
                            RequestedAxis::Vertical,
                        ] {
                            for &kd in &[
                                Size {
                                    width: None,
                                    height: None,
                                },
                                Size {
                                    width: Some(150.0),
                                    height: None,
                                },
                                Size {
                                    width: Some(150.0),
                                    height: Some(80.0),
                                },
                                Size {
                                    width: Some(90.0),
                                    height: None,
                                },
                            ] {
                                for &avail_w in &[
                                    AvailableSpace::MinContent,
                                    AvailableSpace::MaxContent,
                                    AvailableSpace::Definite(120.0),
                                    AvailableSpace::Definite(300.0),
                                ] {
                                    let st = Style {
                                        display: Display::Block,
                                        flex_wrap: wrap,
                                        align_items: AlignItems::FLEX_START,
                                        justify_content: justify,
                                        ..Style::default()
                                    };
                                    let mut t_fast: FlowTree<u32> = FlowTree::new();
                                    let mut t_ref: FlowTree<u32> = FlowTree::new();
                                    let mut w_fast = Vec::new();
                                    let mut w_ref = Vec::new();
                                    for (i, &(ww, wh, pin)) in words.iter().enumerate() {
                                        let wf = t_fast.new_word(ww, wh, i as u32);
                                        let wr = t_ref.new_word(ww, wh, i as u32);
                                        if pin {
                                            t_fast.pin_shrink(wf);
                                            t_ref.pin_shrink(wr);
                                        }
                                        w_fast.push(wf);
                                        w_ref.push(wr);
                                    }
                                    let r_fast =
                                        t_fast.new_with_children(st.clone(), &w_fast).unwrap();
                                    let r_ref = t_ref.new_with_children(st, &w_ref).unwrap();
                                    let inp = LayoutInput {
                                        run_mode: rm,
                                        sizing_mode: SizingMode::InherentSize,
                                        axis,
                                        known_dimensions: kd,
                                        known_dimensions_are_definite: Size {
                                            width: true,
                                            height: true,
                                        },
                                        parent_size: Size {
                                            width: Some(400.0),
                                            height: None,
                                        },
                                        available_space: Size {
                                            width: avail_w,
                                            height: AvailableSpace::MaxContent,
                                        },
                                        vertical_margins_are_collapsible: Line::FALSE,
                                    };
                                    fn dummy_measure(
                                        _: LayoutInput,
                                        _: NodeId,
                                        _: Option<&mut u32>,
                                        _: &Style,
                                        _: Option<&mut BlockContext<'_>>,
                                    ) -> LayoutOutput {
                                        LayoutOutput::HIDDEN
                                    }
                                    let mut vf = View {
                                        tree: &mut t_fast,
                                        measure: dummy_measure,
                                    };
                                    let mut vr = View {
                                        tree: &mut t_ref,
                                        measure: dummy_measure,
                                    };
                                    let expected = compute_flexbox_layout(&mut vr, r_ref, inp);
                                    let actual =
                                        vf.try_compute_word_row(r_fast, inp).unwrap_or_else(|| {
                                            compute_flexbox_layout(&mut vf, r_fast, inp)
                                        });
                                    assert_eq!(
                                        actual.size.width.to_bits(),
                                        expected.size.width.to_bits(),
                                        "width mismatch wrap={wrap:?} justify={justify:?} rm={rm:?} axis={axis:?} kd={kd:?} avail_w={avail_w:?}"
                                    );
                                    assert_eq!(
                                        actual.size.height.to_bits(),
                                        expected.size.height.to_bits(),
                                        "height mismatch wrap={wrap:?} justify={justify:?} rm={rm:?} axis={axis:?} kd={kd:?} avail_w={avail_w:?}"
                                    );
                                    if rm == RunMode::PerformLayout {
                                        assert_eq!(
                                            actual.scrollable_overflow_rect,
                                            expected.scrollable_overflow_rect,
                                            "overflow mismatch wrap={wrap:?} justify={justify:?} kd={kd:?} avail_w={avail_w:?}"
                                        );
                                        assert_eq!(
                                            actual.baselines.first.map(f32::to_bits),
                                            expected.baselines.first.map(f32::to_bits),
                                            "baseline mismatch"
                                        );
                                        for (&wf, &wr) in w_fast.iter().zip(w_ref.iter()) {
                                            let lf = t_fast
                                                .words
                                                .get(word_index(wf).unwrap())
                                                .unwrap()
                                                .as_ref()
                                                .unwrap()
                                                .unrounded;
                                            let lr = t_ref
                                                .words
                                                .get(word_index(wr).unwrap())
                                                .unwrap()
                                                .as_ref()
                                                .unwrap()
                                                .unrounded;
                                            assert!(
                                                layout_bits_eq(&lf, &lr),
                                                "word layout mismatch: fast={lf:?} ref={lr:?}"
                                            );
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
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
