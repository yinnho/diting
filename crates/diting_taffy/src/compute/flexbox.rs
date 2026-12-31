//! Computes the [flexbox](https://css-tricks.com/snippets/css/a-guide-to-flexbox/) layout algorithm on [`TaffyTree`](crate::TaffyTree) according to the [spec](https://www.w3.org/TR/css-flexbox-1/)
use crate::compute::common::alignment::{
    child_first_baseline, compute_alignment_offset, resolve_self_alignment_safety,
};
use crate::geometry::{Line, Point, Rect, Size};
use crate::style::{
    AlignContent, AlignContentKeyword, AlignItems, AlignItemsKeyword, AlignSelf, AvailableSpace,
    CompactLength, Contain, JustifyContent, LengthPercentageAuto, Overflow, Position,
};
use crate::style::{CoreStyle, FlexDirection, FlexboxContainerStyle, FlexboxItemStyle};
use crate::style_helpers::{TaffyMaxContent, TaffyMinContent};
use crate::tree::{
    AxisStaticAlign, AxisStaticEdge, AxisStaticPosition, LayoutFlexboxContainer,
    LayoutPartialTreeExt, NodeId, OofPositioningArea,
};
use crate::tree::{
    Baselines, Layout, LayoutInput, LayoutOutput, OofCandidate, OofCandidates, RunMode, SizingMode,
};
use crate::util::MaybeMath;
use crate::util::debug::debug_log;
use crate::util::sys::{
    INLINE_FLEX_ITEMS_CAP, InlineFlexItems, Vec, f32_max, f32_min, new_vec_with_capacity,
};
use crate::util::{
    MaybeResolve, ResolveOrZero, resolve_rect_lp_or_zero, resolve_rect_lpa_or_zero,
};
use crate::{BoxGenerationMode, BoxSizing, Dimension, Direction, RequestedAxis};
use core::ops::{Deref, DerefMut};

use super::common::alignment::apply_alignment_fallback;
#[cfg(feature = "content_size")]
use super::common::scrollable_overflow::{
    ScrollableOverflowContainer, compute_scrollable_overflow_contribution,
    finalize_scrollable_overflow,
};
use super::common::sizing_keyword::{SizingKeywordResolution, resolve_sizing_keyword};

/// Summary flags collected while generating [`FlexItem`]s so later passes can
/// skip O(N) scans for baseline alignment, auto margins, cross-axis alignment,
/// out-of-flow children, and hidden children on the common path.
struct FlexItemsSummary {
    /// Whether any direct child has an out-of-flow `position`.
    has_oof_child: bool,
    /// Whether any direct child has `display: none`.
    has_hidden_child: bool,
    /// Whether any flex item participates in baseline alignment.
    any_baseline: bool,
    /// Whether any flex item has an `auto` margin along the main axis.
    any_auto_main_margin: bool,
    /// Whether every flex item has non-auto cross margins and zero cross offset.
    all_zero_cross_offset: bool,
    /// Whether every flex item has `flex-grow == 0` and `flex-shrink == 0`.
    all_flex_zero: bool,
}

/// Exact sum of main-axis sides of `a + b` preserving `(a.s0 + b.s0) + (a.s1 + b.s1)`
/// float addition order while avoiding summing the unused cross-axis sides.
#[inline(always)]
fn rect_pair_main_sum(a: Rect<f32>, b: Rect<f32>, dir: FlexDirection) -> f32 {
    if dir.is_row() {
        (a.left + b.left) + (a.right + b.right)
    } else {
        (a.top + b.top) + (a.bottom + b.bottom)
    }
}

/// Exact sum of cross-axis sides of `a + b` preserving `(a.s0 + b.s0) + (a.s1 + b.s1)`
/// float addition order while avoiding summing the unused main-axis sides.
#[inline(always)]
fn rect_pair_cross_sum(a: Rect<f32>, b: Rect<f32>, dir: FlexDirection) -> f32 {
    if dir.is_row() {
        (a.top + b.top) + (a.bottom + b.bottom)
    } else {
        (a.left + b.left) + (a.right + b.right)
    }
}

/// The intermediate results of a flexbox calculation for a single item
#[derive(Clone, Copy)]
struct FlexItem {
    /// The identifier for the associated node
    node: NodeId,
    /// The raw size style of this item. Used to detect and resolve sizing
    /// keywords (`min-content`, `max-content`, `fit-content`, `fit-content(...)`, and `stretch`)
    size_style: Size<Dimension>,
    /// Raw `flex-basis` style cached during item generation to avoid a second style lookup
    flex_basis_style: Dimension,

    /// The order of the node relative to it's siblings
    order: u32,
    /// The base size of this item
    size: Size<Option<f32>>,
    /// The minimum allowable size of this item
    min_size: Size<Option<f32>>,
    /// The maximum allowable size of this item
    max_size: Size<Option<f32>>,
    /// The aspect ratio of this item
    aspect_ratio: Option<f32>,
    /// The width of the scrollbars (if it has any)
    scrollbar_width: f32,
    /// The flex shrink style of the item
    flex_shrink: f32,
    /// The flex grow style of the item
    flex_grow: f32,
    /// Padding + border size adjustment for `box-sizing: content-box` (`Size::ZERO` for `border-box`)
    box_sizing_adjustment: Size<f32>,
    /// The minimum size of the item. This differs from min_size above because it also
    /// takes into account content based automatic minimum sizes
    resolved_minimum_main_size: f32,
    /// The `position: relative` offset of this item, resolved to (width, height) in the
    /// container's coordinate space (zero for non-relative items)
    relative_inset: Size<f32>,
    /// The margin of this item
    margin: Rect<f32>,
    /// The padding of this item
    padding: Rect<f32>,
    /// The border of this item
    border: Rect<f32>,
    /// The default size of this item
    flex_basis: f32,
    /// The default size of this item, minus padding and border
    inner_flex_basis: f32,
    /// The amount by which this item has deviated from its target size
    violation: f32,
    /// Either the max- or min- content flex fraction (also carries cached Branch E
    /// content measurement from `determine_flex_base_size` into `determine_container_main_size`
    /// when non-NaN).
    /// See https://www.w3.org/TR/css-flexbox-1/#intrinsic-main-sizes
    content_flex_fraction: f32,
    /// The proposed inner size of this item
    hypothetical_inner_size: Size<f32>,
    /// The proposed outer size of this item
    hypothetical_outer_size: Size<f32>,
    /// The size that this item wants to be
    target_size: Size<f32>,
    /// The size that this item wants to be, plus any padding and border
    outer_target_size: Size<f32>,
    /// The position of the bottom edge of this item
    baseline: f32,
    /// A temporary value for the main offset
    offset_main: f32,
    /// A temporary value for the cross offset
    offset_cross: f32,

    /// The cross-alignment of this item
    align_self: AlignSelf,
    /// The overflow style of the item
    overflow: Point<Overflow>,
    /// The contain style of the item
    contain: Contain,
    /// Whether each margin is an auto margin or not
    margin_is_auto: Rect<bool>,
    /// Whether the item's used flex basis is definite (rather than derived from the item's content)
    flex_basis_is_definite: bool,
    /// Is the size of this item locked
    frozen: bool,
}

impl FlexItem {
    /// Returns true if the item is a <https://www.w3.org/TR/css-overflow-3/#scroll-container>
    fn is_scroll_container(&self) -> bool {
        self.overflow.x.is_scroll_container() | self.overflow.y.is_scroll_container()
    }

    /// Whether the used cross size of the item is the cross size of its flex line: it has a cross size of
    /// `stretch`, or of `auto` with `align-self: stretch`, and neither of its cross-axis margins is `auto`.
    #[inline(always)]
    fn is_stretched(&self, dir: FlexDirection) -> bool {
        let cross_size = self.size_style.cross(dir);
        !self.margin_is_auto.cross_start(dir)
            && !self.margin_is_auto.cross_end(dir)
            && (cross_size.is_stretch()
                || (self.align_self == AlignSelf::STRETCH && cross_size.is_auto()))
    }

    /// Returns true if the item participates in baseline alignment: it has `align-self: baseline`
    /// and neither of its cross-axis margins are `auto`.
    /// See <https://www.w3.org/TR/css-flexbox-1/#baseline-participation>
    fn participates_in_baseline_alignment(&self, dir: FlexDirection) -> bool {
        self.align_self == AlignSelf::BASELINE
            && !self.margin_is_auto.cross_start(dir)
            && !self.margin_is_auto.cross_end(dir)
    }
}

/// A line of [`FlexItem`] used for intermediate computation
struct FlexLine<'a> {
    /// The slice of items to iterate over during computation of this line
    items: &'a mut [FlexItem],
    /// The dimensions of the cross-axis
    cross_size: f32,
    /// The relative offset of the cross-axis
    offset_cross: f32,
}

#[cfg(feature = "std")]
std::thread_local! {
    /// Bounded thread-local pool of warm `Vec<FlexItem>` buffers for containers
    /// with more than `INLINE_FLEX_ITEMS_CAP` children.
    static FLEX_ITEMS_POOL: core::cell::RefCell<Vec<Vec<FlexItem>>> =
        const { core::cell::RefCell::new(Vec::new()) };
}

/// Reusable flex-item storage: stack-inlined for `<= INLINE_FLEX_ITEMS_CAP`
/// children, backed by a warm thread-local `Vec` pool for larger containers.
enum FlexItemsBuf {
    /// Stack-backed inline storage for small containers.
    Inline(InlineFlexItems<FlexItem>),
    /// Warm thread-local pooled `Vec` for containers exceeding inline capacity.
    #[cfg(feature = "std")]
    Pooled(Vec<FlexItem>),
}

impl FlexItemsBuf {
    /// Create storage sized for a container with `child_count` raw children.
    #[inline]
    fn with_child_count(child_count: usize) -> Self {
        #[cfg(feature = "std")]
        if child_count > INLINE_FLEX_ITEMS_CAP {
            let mut v = FLEX_ITEMS_POOL
                .try_with(|pool| pool.try_borrow_mut().ok().and_then(|mut p| p.pop()))
                .ok()
                .flatten()
                .unwrap_or_else(|| new_vec_with_capacity(child_count));
            if v.capacity() < child_count {
                v.reserve(child_count - v.len());
            }
            return Self::Pooled(v);
        }
        Self::Inline(InlineFlexItems::new())
    }

    /// Append one generated [`FlexItem`].
    #[inline(always)]
    fn push(&mut self, item: FlexItem) {
        match self {
            Self::Inline(v) => v.push(item),
            #[cfg(feature = "std")]
            Self::Pooled(v) => v.push(item),
        }
    }

    /// Return the current item slice mutably.
    #[inline(always)]
    fn as_mut_slice(&mut self) -> &mut [FlexItem] {
        match self {
            Self::Inline(v) => v.as_mut_slice(),
            #[cfg(feature = "std")]
            Self::Pooled(v) => v.as_mut_slice(),
        }
    }
}

#[cfg(feature = "std")]
impl Drop for FlexItemsBuf {
    #[inline]
    fn drop(&mut self) {
        if let Self::Pooled(v) = self {
            if v.capacity() <= 128 {
                let mut recycled = core::mem::take(v);
                recycled.clear();
                let _ = FLEX_ITEMS_POOL.try_with(|pool| {
                    if let Ok(mut p) = pool.try_borrow_mut() {
                        if p.len() < 16 {
                            p.push(recycled);
                        }
                    }
                });
            }
        }
    }
}

/// Inline storage for the common single-line flex container case, falling back
/// to a heap [`Vec`] only when items wrap onto multiple lines (or zero lines).
enum FlexLines<'a> {
    /// Single flex line stored inline on the stack without heap allocation.
    Single([FlexLine<'a>; 1]),
    /// Zero or multiple flex lines stored on the heap.
    Multi(Vec<FlexLine<'a>>),
}

impl<'a> Deref for FlexLines<'a> {
    type Target = [FlexLine<'a>];

    #[inline]
    fn deref(&self) -> &[FlexLine<'a>] {
        match self {
            Self::Single(one) => one,
            Self::Multi(many) => many,
        }
    }
}

impl<'a> DerefMut for FlexLines<'a> {
    #[inline]
    fn deref_mut(&mut self) -> &mut [FlexLine<'a>] {
        match self {
            Self::Single(one) => one,
            Self::Multi(many) => many,
        }
    }
}

/// Container box dimensions already resolved in [`compute_flexbox_layout`] and
/// forwarded into [`compute_preliminary`] / [`compute_constants`] to avoid
/// re-resolving `padding`, `border`, `min_size`, and `max_size`.
struct PrecomputedContainerMetrics {
    /// Resolved container padding in physical axes.
    padding: Rect<f32>,
    /// Resolved container border in physical axes.
    border: Rect<f32>,
    /// Resolved container min-size (aspect-ratio and box-sizing adjusted).
    min_size: Size<Option<f32>>,
    /// Resolved container max-size (aspect-ratio and box-sizing adjusted).
    max_size: Size<Option<f32>>,
}

/// Values that can be cached during the flexbox algorithm
struct AlgoConstants {
    /// The direction of the current segment being laid out
    dir: FlexDirection,
    /// The layout direction of the current segment being laid out
    layout_direction: Direction,
    /// Is this segment a row
    is_row: bool,
    /// Is this segment a column
    is_column: bool,
    /// Is wrapping enabled (in either direction)
    is_wrap: bool,
    /// Is the wrap direction inverted
    is_wrap_reverse: bool,
    /// Are items balanced across lines (`flex-wrap: balance`)?
    #[cfg(feature = "flexbox_balance")]
    is_balance: bool,
    /// The requested minimum number of lines (`flex-line-count`). `Some` for every
    /// multi-line container, `None` for `nowrap`.
    #[cfg(feature = "flexbox_balance")]
    line_count: Option<u16>,

    /// The item's min_size style
    min_size: Size<Option<f32>>,
    /// The item's max_size style
    max_size: Size<Option<f32>>,
    /// The border of this section
    border: Rect<f32>,
    /// The space between the content box and the border box.
    /// This consists of padding + border + scrollbar_gutter.
    content_box_inset: Rect<f32>,
    /// The border and scrollbar gutters surrounding the padding box.
    padding_box_inset: Rect<f32>,
    /// The resolved padding used for scrollable overflow contributions.
    #[cfg(feature = "content_size")]
    padding: Rect<f32>,
    /// The size reserved for scrollbar gutters in each axis
    scrollbar_gutter: Point<f32>,
    /// Whether the node being laid out is a scroll container
    #[cfg(feature = "content_size")]
    is_scroll_container: bool,
    /// The gap of this section
    gap: Size<f32>,
    /// Whether the main-axis gap uses a percentage or `calc()` that must be
    /// re-resolved once an indefinite container main size is determined.
    main_gap_depends_on_container: bool,
    /// The align_items property of this node
    align_items: AlignItems,
    /// The align_content property of this node
    align_content: AlignContent,
    /// The justify_content property of this node
    justify_content: JustifyContent,

    /// The border-box size of the node being laid out (if known)
    node_outer_size: Size<Option<f32>>,
    /// The content-box size of the node being laid out (if known)
    node_inner_size: Size<Option<f32>>,
    /// Whether the known main size of the node (if any) is definite. This is `false` when a parent
    /// imposes a main size on this node that is derived from the node's own content, in which case
    /// it is indefinite for the purposes of resolving percentage sizes of items and collecting items
    /// into flex lines. See <https://www.w3.org/TR/css-flexbox-1/#definite-sizes>.
    known_main_size_is_definite: bool,
    /// Whether the node has a known main size which is definite (as of the start of layout,
    /// before the main size is determined from the node's contents)
    has_definite_main_size: bool,
    /// Whether the node has a known cross size which is definite
    has_definite_cross_size: bool,
    /// Whether the cross-axis space that non-stretched items are fit-content sized into is
    /// definite (either the node's cross size is definite, or the cross-axis available space is).
    /// A size resolved by fit-content sizing against definite available space is itself definite
    /// (see <https://www.w3.org/TR/css-sizing-3/#definite>).
    cross_axis_available_space_is_definite: bool,

    /// The size of the virtual container containing the flex items.
    container_size: Size<f32>,
    /// The size of the internal container
    inner_container_size: Size<f32>,
}

impl AlgoConstants {
    /// When a multi-line container requests a minimum number of lines (`flex-line-count`),
    /// definite cross-axis available space for measuring items is divided between the requested
    /// number of lines (after subtracting the cross-axis gaps between them).
    /// See <https://github.com/w3c/csswg-drafts/issues/13414>
    #[inline]
    fn divided_cross_space(&self, cross_available_space: f32) -> f32 {
        #[cfg(feature = "flexbox_balance")]
        if let Some(line_count) = self.line_count {
            if line_count > 1 {
                let line_count = line_count as f32;
                return (cross_available_space - (line_count - 1.0) * self.gap.cross(self.dir))
                    / line_count;
            }
        }
        cross_available_space
    }
}

/// Computes the layout of a box according to the flexbox algorithm
pub fn compute_flexbox_layout(
    tree: &mut impl LayoutFlexboxContainer,
    node: NodeId,
    inputs: LayoutInput,
) -> LayoutOutput {
    let LayoutInput {
        known_dimensions,
        parent_size,
        run_mode,
        ..
    } = inputs;
    let style = tree.get_flexbox_container_style(node);

    // Pull these out earlier to avoid borrowing issues
    let contain = style.contain();
    let aspect_ratio = style.aspect_ratio();
    let padding = resolve_rect_lp_or_zero(style.padding(), parent_size.width, |val, basis| {
        tree.calc(val, basis)
    });
    let border = resolve_rect_lp_or_zero(style.border(), parent_size.width, |val, basis| {
        tree.calc(val, basis)
    });
    let padding_border_sum = padding.sum_axes() + border.sum_axes();
    let box_sizing_adjustment = if style.box_sizing() == BoxSizing::ContentBox {
        padding_border_sum
    } else {
        Size::ZERO
    };

    let min_raw = style.min_size();
    let min_size = if min_raw.width.is_auto() && min_raw.height.is_auto() {
        Size::NONE
    } else {
        let s = min_raw.maybe_resolve(parent_size, |val, basis| tree.calc(val, basis));
        let s = if aspect_ratio.is_some() {
            s.maybe_apply_aspect_ratio(aspect_ratio)
        } else {
            s
        };
        if box_sizing_adjustment != Size::ZERO {
            s.maybe_add(box_sizing_adjustment)
        } else {
            s
        }
    };
    let max_raw = style.max_size();
    let max_size = if max_raw.width.is_auto() && max_raw.height.is_auto() {
        Size::NONE
    } else {
        let s = max_raw.maybe_resolve(parent_size, |val, basis| tree.calc(val, basis));
        let s = if aspect_ratio.is_some() {
            s.maybe_apply_aspect_ratio(aspect_ratio)
        } else {
            s
        };
        if box_sizing_adjustment != Size::ZERO {
            s.maybe_add(box_sizing_adjustment)
        } else {
            s
        }
    };
    let clamped_style_size = if inputs.sizing_mode == SizingMode::InherentSize {
        let raw_size = style.size();
        if raw_size.width.is_auto() && raw_size.height.is_auto() {
            Size::NONE
        } else {
            let s = raw_size.maybe_resolve(parent_size, |val, basis| tree.calc(val, basis));
            let s = if aspect_ratio.is_some() {
                s.maybe_apply_aspect_ratio(aspect_ratio)
            } else {
                s
            };
            let s = if box_sizing_adjustment != Size::ZERO {
                s.maybe_add(box_sizing_adjustment)
            } else {
                s
            };
            s.maybe_clamp(min_size, max_size)
        }
    } else {
        Size::NONE
    };

    // If both min and max in a given axis are set and max <= min then this determines the size in that axis
    let min_max_definite_size = if min_size.width.is_none() && min_size.height.is_none()
        || (max_size.width.is_none() && max_size.height.is_none())
    {
        Size::NONE
    } else {
        min_size.zip_map(max_size, |min, max| match (min, max) {
            (Some(min), Some(max)) if max <= min => Some(min),
            _ => None,
        })
    };

    // The size of the container should be floored by the padding and border
    let styled_based_known_dimensions = known_dimensions.or(min_max_definite_size
        .or(clamped_style_size)
        .maybe_max(padding_border_sum));

    // Short-circuit layout if the container's size is fully determined by the container's size and the run mode
    // is ComputeSize (and thus the container's size is all that we're interested in)
    if run_mode == RunMode::ComputeSize {
        if let Size {
            width: Some(width),
            height: Some(height),
        } = styled_based_known_dimensions
        {
            return LayoutOutput::from_outer_size(Size { width, height });
        }

        // We can also short-circuit if the width is known and only the width has been requested.
        if inputs.axis == RequestedAxis::Horizontal {
            if let Some(width) = styled_based_known_dimensions.width {
                return LayoutOutput::from_outer_size(Size { width, height: 0.0 });
            }
        }
    }

    debug_log!("FLEX:", dbg:style.flex_direction());

    // Normalize the definiteness flags: they only apply to dimensions which were passed in as known
    // by the parent. Dimensions resolved from the node's own style are always definite.
    let known_dimensions_are_definite = inputs
        .known_dimensions_are_definite
        .zip_map(known_dimensions, |is_definite, known_dimension| {
            is_definite || known_dimension.is_none()
        });

    let constants = compute_constants(
        tree,
        style,
        styled_based_known_dimensions,
        known_dimensions_are_definite,
        inputs.available_space,
        PrecomputedContainerMetrics {
            padding,
            border,
            min_size,
            max_size,
        },
    );

    let mut output = compute_preliminary(
        tree,
        node,
        LayoutInput {
            known_dimensions: styled_based_known_dimensions,
            known_dimensions_are_definite,
            ..inputs
        },
        constants,
    );

    // Layout containment suppresses the box's baseline for baseline-alignment purposes
    if contain.suppresses_baseline() {
        output.baselines = Baselines::NONE;
    }

    output
}

/// Compute a preliminary size for an item
fn compute_preliminary(
    tree: &mut impl LayoutFlexboxContainer,
    node: NodeId,
    inputs: LayoutInput,
    mut constants: AlgoConstants,
) -> LayoutOutput {
    let LayoutInput {
        known_dimensions,
        available_space,
        run_mode,
        ..
    } = inputs;

    // A container with no children has no flex items or lines, so its size follows directly
    // from its own style and the available space.
    let child_count = tree.child_count(node);
    if child_count == 0 {
        return compute_empty_container_layout(tree, inputs, constants);
    }

    // 9. Flex Layout Algorithm

    // 9.1. Initial Setup

    // 1. Generate anonymous flex items as described in §4 Flex Items.
    debug_log!("generate_anonymous_flex_items");
    let mut flex_items = FlexItemsBuf::with_child_count(child_count);
    let summary = generate_anonymous_flex_items(tree, node, &constants, &mut flex_items);
    let flex_items_slice = flex_items.as_mut_slice();

    // 9.2. Line Length Determination

    // 2. Determine the available main and cross space for the flex items
    debug_log!("determine_available_space");
    let available_space = determine_available_space(known_dimensions, available_space, &constants);

    // 3. Determine the flex base size and hypothetical main size of each item.
    debug_log!("determine_flex_base_size");
    determine_flex_base_size(tree, &constants, available_space, flex_items_slice);

    // 4. Determine the main size of the flex container
    // This has already been done as part of compute_constants. The inner size is exposed as constants.node_inner_size.

    // 9.3. Main Size Determination

    // 5. Collect flex items into flex lines.
    debug_log!("collect_flex_lines");
    #[cfg(feature = "flexbox_balance")]
    let mut flex_lines = if constants.is_balance {
        FlexLines::Multi(collect_balanced_flex_lines(
            &constants,
            available_space,
            flex_items_slice,
        ))
    } else {
        collect_flex_lines(&constants, available_space, flex_items_slice)
    };
    #[cfg(not(feature = "flexbox_balance"))]
    let mut flex_lines = collect_flex_lines(&constants, available_space, flex_items_slice);

    // If container size is undefined, determine the container's main size
    // and then re-resolve gaps based on newly determined size
    debug_log!("determine_container_main_size");
    if let Some(inner_main_size) = constants.node_inner_size.main(constants.dir) {
        let outer_main_size =
            inner_main_size + constants.content_box_inset.main_axis_sum(constants.dir);
        constants
            .inner_container_size
            .set_main(constants.dir, inner_main_size);
        constants
            .container_size
            .set_main(constants.dir, outer_main_size);
    } else {
        // Sets constants.container_size and constants.outer_container_size
        determine_container_main_size(tree, available_space, &mut flex_lines, &mut constants);
        constants.node_inner_size.set_main(
            constants.dir,
            Some(constants.inner_container_size.main(constants.dir)),
        );
        constants.node_outer_size.set_main(
            constants.dir,
            Some(constants.container_size.main(constants.dir)),
        );

        debug_log!("constants.node_outer_size", dbg:constants.node_outer_size);
        debug_log!("constants.node_inner_size", dbg:constants.node_inner_size);

        // Re-resolve percentage/calc main gaps only when the container's main gap
        // depends on container size.
        if constants.main_gap_depends_on_container {
            let style = tree.get_flexbox_container_style(node);
            let inner_container_size = constants.inner_container_size.main(constants.dir);
            let new_gap = style
                .gap()
                .main(constants.dir)
                .maybe_resolve(inner_container_size, |val, basis| tree.calc(val, basis))
                .unwrap_or(0.0);
            constants.gap.set_main(constants.dir, new_gap);
        }
    }

    // If only the container's main size has been requested then we are done, as nothing below changes it. This
    // avoids measuring the cross size of every item.
    if run_mode == RunMode::ComputeSize && constants.dir.main_axis_is_requested_axis(inputs.axis) {
        let size =
            Size::ZERO.with_main(constants.dir, constants.container_size.main(constants.dir));
        return LayoutOutput::from_outer_size(size);
    }

    // 6. Resolve the flexible lengths of all the flex items to find their used main size.
    debug_log!("resolve_flexible_lengths");
    for line in flex_lines.iter_mut() {
        resolve_flexible_lengths(tree, line, &constants, available_space, summary.all_flex_zero);
    }

    // 9.4. Cross Size Determination

    // 7. Determine the hypothetical cross size of each item.
    debug_log!("determine_hypothetical_cross_size");
    for line in flex_lines.iter_mut() {
        determine_hypothetical_cross_size(
            tree,
            line,
            &constants,
            known_dimensions,
            available_space,
        );
    }

    // Calculate child baselines. Only run when the container is a row and at least
    // one item participates in baseline alignment.
    if constants.is_row && summary.any_baseline {
        debug_log!("calculate_children_base_lines");
        calculate_children_base_lines(
            tree,
            known_dimensions,
            available_space,
            &mut flex_lines,
            &constants,
        );
    }

    // 8. Calculate the cross size of each flex line.
    debug_log!("calculate_cross_size");
    calculate_cross_size(
        &mut flex_lines,
        known_dimensions,
        &constants,
        summary.any_baseline,
    );

    // 9. Handle 'align-content: stretch'.
    debug_log!("handle_align_content_stretch");
    handle_align_content_stretch(&mut flex_lines, known_dimensions, &constants);

    // 10. Collapse visibility:collapse items.
    // TODO implement once (if ever) we support visibility:collapse

    // 15. Determine the flex container’s used cross size.
    // Steps 11–13 only compute per-item target sizes, auto margins, and offsets
    // without touching `flex_lines[i].cross_size` or `constants`, so computing the
    // container cross size here lets `RunMode::ComputeSize` exit without running
    // three per-item alignment passes.
    debug_log!("determine_container_cross_size");
    let total_line_cross_size =
        determine_container_cross_size(&flex_lines, known_dimensions, &mut constants);

    // We have the container size.
    // If our caller does not care about performing layout we are done now.
    if run_mode == RunMode::ComputeSize {
        return LayoutOutput::from_outer_size(constants.container_size);
    }

    // 11. Determine the used cross size of each flex item.
    debug_log!("determine_used_cross_size");
    determine_used_cross_size(tree, &mut flex_lines, &constants);

    // 9.5. Main-Axis Alignment

    // 12. Distribute any remaining free space.
    debug_log!("distribute_remaining_free_space");
    distribute_remaining_free_space(&mut flex_lines, &constants, summary.any_auto_main_margin);

    // 9.6. Cross-Axis Alignment

    // 13. Resolve cross-axis auto margins (also includes 14).
    if !summary.all_zero_cross_offset {
        debug_log!("resolve_cross_axis_auto_margins");
        resolve_cross_axis_auto_margins(&mut flex_lines, &constants, summary.any_baseline);
    }

    // 16. Align all flex lines per align-content.
    debug_log!("align_flex_lines_per_align_content");
    align_flex_lines_per_align_content(&mut flex_lines, &constants, total_line_cross_size);

    // Do a final layout pass and gather the resulting layouts
    debug_log!("final_layout_pass");
    let mut candidates = OofCandidates::new();
    let direct_oof_append =
        !summary.has_oof_child && !constants.dir.is_reverse() && !constants.is_wrap_reverse;
    let mut item_oofs: Vec<(u32, OofCandidates)> = Vec::new();
    let inflow_overflow_rect = final_layout_pass(
        tree,
        &mut flex_lines,
        &constants,
        &mut candidates,
        direct_oof_append,
        &mut item_oofs,
    );

    // Collect out-of-flow candidates in document order (direct out-of-flow children interleaved
    // with candidates bubbled from in-flow children's subtrees). These are laid out by the
    // out-of-flow positioning pass (`compute_oof_layout`), which runs after this algorithm.
    if summary.has_oof_child {
        if item_oofs.len() > 1 && (constants.dir.is_reverse() || constants.is_wrap_reverse) {
            item_oofs.sort_by_key(|(ord, _)| *ord);
        }
        collect_oof_candidates(tree, node, &constants, &mut item_oofs, &mut candidates);
    } else if !item_oofs.is_empty() {
        if item_oofs.len() > 1 {
            item_oofs.sort_by_key(|(ord, _)| *ord);
        }
        for (_, mut oof) in item_oofs {
            candidates.append(&mut oof);
        }
    }

    let absolute_position_area = constants.container_size - constants.padding_box_inset.sum_axes();
    let absolute_position_offset = Point {
        x: constants.padding_box_inset.left,
        y: constants.padding_box_inset.top,
    };

    if summary.has_hidden_child {
        layout_hidden_children(tree, node);
    }

    // 8.5. Flex Container Baselines: calculate the flex container's first baseline
    // See https://www.w3.org/TR/css-flexbox-1/#flex-baselines
    // The baselines are generated from the startmost flex line, where "startmost" refers to the
    // line's visual position: for wrap-reverse containers the cross axis is flipped, so the
    // startmost line is the last line in flex-line order rather than the first.
    let first_line = if constants.is_wrap_reverse {
        flex_lines.last()
    } else {
        flex_lines.first()
    };
    let first_vertical_baseline = first_line.and_then(|line| {
        if constants.is_column {
            // For column containers the baseline is generated from the startmost item in the line,
            // which for reverse-direction containers is the last item in flex order.
            let item = if constants.dir.is_reverse() {
                line.items.last()
            } else {
                line.items.first()
            };
            item.map(|child| child.baseline)
        } else if summary.any_baseline {
            line.items
                .iter()
                .find(|item| item.participates_in_baseline_alignment(constants.dir))
                .or_else(|| line.items.first())
                .map(|child| child.baseline)
        } else {
            line.items.first().map(|child| child.baseline)
        }
    });

    let mut output = LayoutOutput::from_sizes_and_baselines(
        constants.container_size,
        {
            #[cfg(feature = "content_size")]
            {
                finalize_scrollable_overflow(
                    inflow_overflow_rect,
                    constants.container_size
                        - constants.border.sum_axes()
                        - Size {
                            width: constants.scrollbar_gutter.x,
                            height: constants.scrollbar_gutter.y,
                        },
                    constants.scroll_origin_reversed(),
                    constants.is_scroll_container,
                )
            }
            #[cfg(not(feature = "content_size"))]
            {
                let _ = inflow_overflow_rect;
                crate::tree::ScrollableOverflow::ZERO
            }
        },
        Baselines::from_first(first_vertical_baseline),
    );
    output.oof_candidates = candidates;
    output.oof_positioning_area = Some(OofPositioningArea {
        size: absolute_position_area,
        offset: absolute_position_offset,
    });
    output
}

/// Compute the layout of a flex container with no children. Equivalent to running the remainder of
/// [`compute_preliminary`] with zero flex items, without generating items or lines.
#[cold]
#[inline(never)]
fn compute_empty_container_layout(
    tree: &mut impl LayoutFlexboxContainer,
    inputs: LayoutInput,
    mut constants: AlgoConstants,
) -> LayoutOutput {
    let LayoutInput {
        known_dimensions,
        available_space,
        run_mode,
        ..
    } = inputs;
    let dir = constants.dir;

    let available_space = determine_available_space(known_dimensions, available_space, &constants);

    if let Some(inner_main_size) = constants.node_inner_size.main(dir) {
        let outer_main_size = inner_main_size + constants.content_box_inset.main_axis_sum(dir);
        constants
            .inner_container_size
            .set_main(dir, inner_main_size);
        constants.container_size.set_main(dir, outer_main_size);
    } else {
        determine_container_main_size(tree, available_space, &mut [], &mut constants);
    }

    if run_mode == RunMode::ComputeSize && dir.main_axis_is_requested_axis(inputs.axis) {
        let size = Size::ZERO.with_main(dir, constants.container_size.main(dir));
        return LayoutOutput::from_outer_size(size);
    }

    let _ = determine_container_cross_size(&[], known_dimensions, &mut constants);

    // With no children there are no out-of-flow candidates, so the positioning area's value is
    // never read. It still has to be `Some`: that is what makes `compute_oof_layout` clear a
    // stale hoisted-children list from a run in which the container still had descendants.
    let mut output = LayoutOutput::from_outer_size(constants.container_size);
    #[cfg(feature = "content_size")]
    {
        output.scrollable_overflow_rect = finalize_scrollable_overflow(
            Rect {
                right: if constants.layout_direction.is_rtl() {
                    (constants.container_size.width
                        - constants.border.horizontal_axis_sum()
                        - constants.scrollbar_gutter.x)
                        .max(0.0)
                } else {
                    0.0
                },
                ..Rect::ZERO
            },
            constants.container_size
                - constants.border.sum_axes()
                - Size {
                    width: constants.scrollbar_gutter.x,
                    height: constants.scrollbar_gutter.y,
                },
            constants.scroll_origin_reversed(),
            constants.is_scroll_container,
        );
    }
    output.oof_positioning_area = Some(OofPositioningArea {
        size: Size::ZERO,
        offset: Point::ZERO,
    });
    output
}

/// Resolve the `normal` alignment keyword, which behaves as `stretch` for flex items.
/// <https://www.w3.org/TR/css-align-3/#align-flex>
#[inline(always)]
fn resolve_normal_alignment(alignment: AlignItems) -> AlignItems {
    match alignment.keyword {
        AlignItemsKeyword::Normal => AlignItems::STRETCH,
        _ => alignment,
    }
}

/// Compute constants that can be reused during the flexbox algorithm.
#[inline]
fn compute_constants(
    tree: &impl LayoutFlexboxContainer,
    style: impl FlexboxContainerStyle,
    known_dimensions: Size<Option<f32>>,
    known_dimensions_are_definite: Size<bool>,
    available_space: Size<AvailableSpace>,
    pre: PrecomputedContainerMetrics,
) -> AlgoConstants {
    let dir = style.flex_direction();
    let is_row = dir.is_row();
    let is_column = dir.is_column();
    let flex_wrap = style.flex_wrap();
    let is_wrap = flex_wrap.is_multi_line();
    let is_wrap_reverse = flex_wrap.is_reverse();
    #[cfg(feature = "flexbox_balance")]
    let is_balance = flex_wrap.is_balance();
    #[cfg(feature = "flexbox_balance")]
    let line_count = if is_wrap {
        Some(style.flex_line_count().max(1))
    } else {
        None
    };

    let padding = pre.padding;
    let border = pre.border;

    // `normal` behaves as `stretch` for flex items. This is resolved once here so that
    // items with an `align_self` of `None`, which defer to this value, are also resolved.
    let align_items = resolve_normal_alignment(style.align_items());
    // `normal` behaves as `stretch` for flex containers. In the main axis `stretch` behaves as
    // `flex-start`, so a `normal` justify-content is resolved straight to `flex-start`.
    // <https://www.w3.org/TR/css-align-3/#distribution-flex>
    let align_content = match style.align_content() {
        AlignContent {
            keyword: AlignContentKeyword::Normal,
            ..
        } => AlignContent::STRETCH,
        align_content => align_content,
    };
    let justify_content = match style.justify_content() {
        JustifyContent {
            keyword: AlignContentKeyword::Normal,
            ..
        } => JustifyContent::FLEX_START,
        justify_content => justify_content,
    };
    let layout_direction = style.direction();

    // Scrollbar gutters are reserved when the `overflow` property is set to `Overflow::Scroll`.
    // However, the axis are switched (transposed) because a node that scrolls vertically needs
    // *horizontal* space to be reserved for a scrollbar
    let overflow = style.overflow();
    let scrollbar_gutter = overflow.transpose().map(|overflow| match overflow {
        Overflow::Scroll => style.scrollbar_width(),
        _ => 0.0,
    });
    #[cfg(feature = "content_size")]
    let is_scroll_container = overflow.x.is_scroll_container() || overflow.y.is_scroll_container();
    let mut content_box_inset = padding + border;
    content_box_inset.bottom += scrollbar_gutter.y;

    match layout_direction {
        Direction::Ltr => content_box_inset.right += scrollbar_gutter.x,
        Direction::Rtl => content_box_inset.left += scrollbar_gutter.x,
    };

    let padding_box_inset = border
        + Rect {
            left: if layout_direction.is_rtl() {
                scrollbar_gutter.x
            } else {
                0.0
            },
            right: if layout_direction.is_rtl() {
                0.0
            } else {
                scrollbar_gutter.x
            },
            top: 0.0,
            bottom: scrollbar_gutter.y,
        };
    #[cfg(feature = "content_size")]
    let padding = Rect {
        left: content_box_inset.left
            - border.left
            - if layout_direction.is_rtl() {
                scrollbar_gutter.x
            } else {
                0.0
            },
        right: content_box_inset.right
            - border.right
            - if layout_direction.is_rtl() {
                0.0
            } else {
                scrollbar_gutter.x
            },
        top: content_box_inset.top - border.top,
        bottom: content_box_inset.bottom - border.bottom - scrollbar_gutter.y,
    };

    let node_outer_size = known_dimensions;
    let node_inner_size = node_outer_size.maybe_sub(content_box_inset.sum_axes());
    let known_main_size_is_definite = known_dimensions_are_definite.main(dir);
    let has_definite_main_size =
        known_main_size_is_definite && known_dimensions.main(dir).is_some();
    let has_definite_cross_size =
        known_dimensions_are_definite.cross(dir) && known_dimensions.cross(dir).is_some();
    let cross_axis_available_space_is_definite = has_definite_cross_size
        || matches!(available_space.cross(dir), AvailableSpace::Definite(_));
    let style_gap = style.gap();
    let main_gap_depends_on_container =
        style_gap.main(dir).into_raw().tag() != CompactLength::LENGTH_TAG;
    let gap = style_gap.resolve_or_zero(node_inner_size.or(Size::zero()), |val, basis| {
        tree.calc(val, basis)
    });

    let container_size = Size::zero();
    let inner_container_size = Size::zero();

    AlgoConstants {
        dir,
        layout_direction,
        is_row,
        is_column,
        is_wrap,
        is_wrap_reverse,
        #[cfg(feature = "flexbox_balance")]
        is_balance,
        #[cfg(feature = "flexbox_balance")]
        line_count,
        min_size: pre.min_size,
        max_size: pre.max_size,
        border,
        gap,
        main_gap_depends_on_container,
        content_box_inset,
        padding_box_inset,
        #[cfg(feature = "content_size")]
        padding,
        scrollbar_gutter,
        #[cfg(feature = "content_size")]
        is_scroll_container,
        align_items,
        align_content,
        justify_content,
        node_outer_size,
        node_inner_size,
        known_main_size_is_definite,
        has_definite_main_size,
        has_definite_cross_size,
        cross_axis_available_space_is_definite,
        container_size,
        inner_container_size,
    }
}

/// Resolve a `position: relative` item's inset to a single offset in the container's flex axes,
/// accounting for flex direction and writing direction.
fn resolve_relative_inset(inset: Rect<Option<f32>>, constants: &AlgoConstants) -> Size<f32> {
    let direction = constants.dir;
    let is_rtl_row = direction.is_row() && constants.layout_direction.is_rtl();
    let is_rtl_column = direction.is_column() && constants.layout_direction.is_rtl();
    let main = if is_rtl_row {
        inset
            .main_end(direction)
            .or(inset.main_start(direction).map(|pos| -pos))
            .unwrap_or(0.0)
    } else {
        inset
            .main_start(direction)
            .or(inset.main_end(direction).map(|pos| -pos))
            .unwrap_or(0.0)
    };
    let cross = if is_rtl_column {
        inset
            .cross_end(direction)
            .map(|pos| -pos)
            .or(inset.cross_start(direction))
            .unwrap_or(0.0)
    } else {
        inset
            .cross_start(direction)
            .or(inset.cross_end(direction).map(|pos| -pos))
            .unwrap_or(0.0)
    };
    let mut out = Size::ZERO;
    out.set_main(direction, main);
    out.set_cross(direction, cross);
    out
}

/// Generate anonymous flex items.
///
/// # [9.1. Initial Setup](https://www.w3.org/TR/css-flexbox-1/#box-manip)
///
/// - [**Generate anonymous flex items**](https://www.w3.org/TR/css-flexbox-1/#algo-anon-box) as described in [§4 Flex Items](https://www.w3.org/TR/css-flexbox-1/#flex-items).
///   Also reports whether any direct child is out-of-flow or `display: none` so later passes
///   can skip redundant child-style rescans on the common all-in-flow path.
#[inline]
fn generate_anonymous_flex_items(
    tree: &impl LayoutFlexboxContainer,
    node: NodeId,
    constants: &AlgoConstants,
    flex_items: &mut FlexItemsBuf,
) -> FlexItemsSummary {
    // Percentage sizes of items resolve against the container's inner size, but only if that size
    // is definite. A known main size which is derived from the container's own content is treated
    // as indefinite here.
    let dir = constants.dir;
    let percent_resolution_size = if constants.known_main_size_is_definite {
        constants.node_inner_size
    } else {
        constants.node_inner_size.with_main(dir, None)
    };

    let mut has_oof_child = false;
    let mut has_hidden_child = false;
    let mut any_baseline = false;
    let mut any_auto_main_margin = false;
    let mut all_zero_cross_offset =
        !constants.is_wrap_reverse && !(constants.is_column && constants.layout_direction.is_rtl());
    let mut all_flex_zero = true;
    for (index, child) in tree.child_ids(node).enumerate() {
        let child_style = tree.get_flexbox_child_style(child);
        if child_style.box_generation_mode() == BoxGenerationMode::None {
            has_hidden_child = true;
            continue;
        }
        let position = child_style.position();
        if position.is_out_of_flow() {
            has_oof_child = true;
            continue;
        }
        let aspect_ratio = child_style.aspect_ratio();
        let padding =
            resolve_rect_lp_or_zero(child_style.padding(), constants.node_inner_size.width, |val, basis| {
                tree.calc(val, basis)
            });
        let border =
            resolve_rect_lp_or_zero(child_style.border(), constants.node_inner_size.width, |val, basis| {
                tree.calc(val, basis)
            });
        let box_sizing_adjustment = if child_style.box_sizing() == BoxSizing::ContentBox {
            (padding + border).sum_axes()
        } else {
            Size::ZERO
        };
        let has_bsa = box_sizing_adjustment != Size::ZERO;
        let size_style = child_style.size();
        let raw_margin = child_style.margin();
        let margin_is_auto = if ((raw_margin.left.into_raw().tag()
            | raw_margin.right.into_raw().tag()
            | raw_margin.top.into_raw().tag()
            | raw_margin.bottom.into_raw().tag())
            & CompactLength::KEYWORD_BIT)
            == 0
        {
            Rect {
                left: false,
                right: false,
                top: false,
                bottom: false,
            }
        } else {
            raw_margin.map(LengthPercentageAuto::is_auto)
        };
        let align_self = resolve_normal_alignment(
            child_style.align_self().unwrap_or(constants.align_items),
        )
        .resolve_self_relative(
            child_style.direction(),
            constants.layout_direction,
            constants.is_column,
        );
        let has_auto_cross =
            margin_is_auto.cross_start(dir) || margin_is_auto.cross_end(dir);
        if margin_is_auto.main_start(dir) || margin_is_auto.main_end(dir) {
            any_auto_main_margin = true;
        }
        if align_self == AlignSelf::BASELINE && !has_auto_cross {
            any_baseline = true;
        }
        if all_zero_cross_offset
            && (has_auto_cross
                || !matches!(
                    align_self.keyword,
                    AlignItemsKeyword::Start
                        | AlignItemsKeyword::FlexStart
                        | AlignItemsKeyword::Stretch
                ))
        {
            all_zero_cross_offset = false;
        }
        let flex_grow = child_style.flex_grow();
        let flex_shrink = child_style.flex_shrink();
        if flex_grow != 0.0 || flex_shrink != 0.0 {
            all_flex_zero = false;
        }
        let resolved_size = if size_style.width.is_auto() && size_style.height.is_auto() {
            Size::NONE
        } else {
            let s = size_style.maybe_resolve(percent_resolution_size, |val, basis| tree.calc(val, basis));
            let s = if aspect_ratio.is_some() {
                s.maybe_apply_aspect_ratio(aspect_ratio)
            } else {
                s
            };
            if has_bsa {
                s.maybe_add(box_sizing_adjustment)
            } else {
                s
            }
        };
        let min_raw = child_style.min_size();
        let min_size = if min_raw.width.is_auto() && min_raw.height.is_auto() {
            Size::NONE
        } else {
            let s = min_raw.maybe_resolve(percent_resolution_size, |val, basis| tree.calc(val, basis));
            if has_bsa {
                s.maybe_add(box_sizing_adjustment)
            } else {
                s
            }
        };
        let max_raw = child_style.max_size();
        let max_size = if max_raw.width.is_auto() && max_raw.height.is_auto() {
            Size::NONE
        } else {
            let s = max_raw.maybe_resolve(percent_resolution_size, |val, basis| tree.calc(val, basis));
            if has_bsa {
                s.maybe_add(box_sizing_adjustment)
            } else {
                s
            }
        };
        flex_items.push(FlexItem {
            node: child,
            order: index as u32,
            size: resolved_size,
            size_style,
            min_size,
            max_size,
            aspect_ratio,

            relative_inset: if position == Position::Relative {
                let raw_inset = child_style.inset();
                if raw_inset.left.is_auto()
                    && raw_inset.right.is_auto()
                    && raw_inset.top.is_auto()
                    && raw_inset.bottom.is_auto()
                {
                    Size::ZERO
                } else {
                    let inset = raw_inset.zip_size(constants.node_inner_size, |p, s| {
                        p.maybe_resolve(s, |val, basis| tree.calc(val, basis))
                    });
                    resolve_relative_inset(inset, constants)
                }
            } else {
                Size::ZERO
            },
            margin: resolve_rect_lpa_or_zero(
                raw_margin,
                constants.node_inner_size.width,
                |val, basis| tree.calc(val, basis),
            ),
            margin_is_auto,
            padding,
            border,
            align_self,
            overflow: child_style.overflow(),
            contain: child_style.contain(),
            scrollbar_width: child_style.scrollbar_width(),
            flex_grow,
            flex_shrink,
            flex_basis_style: child_style.flex_basis(),
            box_sizing_adjustment,
            flex_basis_is_definite: false,
            flex_basis: 0.0,
            inner_flex_basis: 0.0,
            violation: 0.0,
            frozen: false,

            resolved_minimum_main_size: 0.0,
            hypothetical_inner_size: Size::zero(),
            hypothetical_outer_size: Size::zero(),
            target_size: Size::zero(),
            outer_target_size: Size::zero(),
            content_flex_fraction: f32::NAN,

            baseline: 0.0,

            offset_main: 0.0,
            offset_cross: 0.0,
        });
    }
    FlexItemsSummary {
        has_oof_child,
        has_hidden_child,
        any_baseline,
        any_auto_main_margin,
        all_zero_cross_offset,
        all_flex_zero,
    }
}

/// Determine the available main and cross space for the flex items.
///
/// # [9.2. Line Length Determination](https://www.w3.org/TR/css-flexbox-1/#line-sizing)
///
/// - [**Determine the available main and cross space for the flex items**](https://www.w3.org/TR/css-flexbox-1/#algo-available).
///
/// For each dimension, if that dimension of the flex container’s content box is a definite size, use that;
/// if that dimension of the flex container is being sized under a min or max-content constraint, the available space in that dimension is that constraint;
/// otherwise, subtract the flex container’s margin, border, and padding from the space available to the flex container in that dimension and use that value.
/// **This might result in an infinite value**.
///
/// Note: the flex container's margins have already been subtracted from `outer_available_space` by its parent.
#[inline]
#[must_use]
fn determine_available_space(
    known_dimensions: Size<Option<f32>>,
    outer_available_space: Size<AvailableSpace>,
    constants: &AlgoConstants,
) -> Size<AvailableSpace> {
    // Note: min/max/preferred size styles have already been applied to known_dimensions in the `compute` function above
    let width = match known_dimensions.width {
        Some(node_width) => AvailableSpace::Definite(
            (node_width - constants.content_box_inset.horizontal_axis_sum()).max(0.0),
        ),
        None => outer_available_space
            .width
            .maybe_sub(constants.content_box_inset.horizontal_axis_sum())
            .maybe_max(0.0),
    };

    let height = match known_dimensions.height {
        Some(node_height) => AvailableSpace::Definite(
            (node_height - constants.content_box_inset.vertical_axis_sum()).max(0.0),
        ),
        None => outer_available_space
            .height
            .maybe_sub(constants.content_box_inset.vertical_axis_sum())
            .maybe_max(0.0),
    };

    Size { width, height }
}

/// Determine the flex base size and hypothetical main size of each item.
///
/// # [9.2. Line Length Determination](https://www.w3.org/TR/css-flexbox-1/#line-sizing)
///
/// - [**Determine the flex base size and hypothetical main size of each item:**](https://www.w3.org/TR/css-flexbox-1/#algo-main-item)
///
///     - A. If the item has a definite used flex basis, that’s the flex base size.
///
///     - B. If the flex item has ...
///
///         - an intrinsic aspect ratio,
///         - a used flex basis of content, and
///         - a definite cross size,
///
///       then the flex base size is calculated from its inner cross size and the flex item’s intrinsic aspect ratio.
///
///     - C. If the used flex basis is content or depends on its available space, and the flex container is being sized under a min-content
///       or max-content constraint (e.g. when performing automatic table layout \[CSS21\]), size the item under that constraint.
///       The flex base size is the item’s resulting main size.
///
///     - E. Otherwise, size the item into the available space using its used flex basis in place of its main size, treating a value of content as max-content.
///       If a cross size is needed to determine the main size (e.g. when the flex item’s main size is in its block axis) and the flex item’s cross size is auto and not definite,
///       in this calculation use fit-content as the flex item’s cross size. The flex base size is the item’s resulting main size.
///
///   When determining the flex base size, the item’s min and max main sizes are ignored (no clamping occurs).
///   Furthermore, the sizing calculations that floor the content box size at zero when applying box-sizing are also ignored.
///   (For example, an item with a specified size of zero, positive padding, and box-sizing: border-box will have an outer flex base size of zero—and hence a negative inner flex base size.)
#[inline]
fn determine_flex_base_size(
    tree: &mut impl LayoutFlexboxContainer,
    constants: &AlgoConstants,
    available_space: Size<AvailableSpace>,
    flex_items: &mut [FlexItem],
) {
    let dir = constants.dir;
    let percent_resolution_main_size = if constants.known_main_size_is_definite {
        constants.node_inner_size.main(dir)
    } else {
        None
    };

    for child in flex_items.iter_mut() {
        let transferred_min_size = if child.aspect_ratio.is_some() {
            child.min_size.maybe_apply_aspect_ratio(child.aspect_ratio)
        } else {
            child.min_size
        };
        let transferred_max_size = if child.aspect_ratio.is_some() {
            child.max_size.maybe_apply_aspect_ratio(child.aspect_ratio)
        } else {
            child.max_size
        };
        let padding_border_main =
            child.padding.main_axis_sum(dir) + child.border.main_axis_sum(dir);
        let box_sizing_adjustment = child.box_sizing_adjustment.main(dir);
        let flex_basis_style = child.flex_basis_style;
        let style_min_main_size = child.min_size.main(dir).or_else(|| {
            let ov = if constants.is_row {
                child.overflow.x
            } else {
                child.overflow.y
            };
            ov.maybe_into_automatic_min_size()
        });

        // Fast path for definite flex-basis (Branch A) when automatic min-size
        // either comes from `style_min_main_size` or can be lazily deferred:
        // skips all cross-axis available-space and known-dimensions setup.
        if !flex_basis_style.is_content() && !flex_basis_style.is_sizing_keyword() {
            let resolved_fb = flex_basis_style
                .maybe_resolve(percent_resolution_main_size, |val, basis| {
                    tree.calc(val, basis)
                })
                .maybe_add(box_sizing_adjustment);
            let main_size = child.size.main(dir);
            if let Some(fb_raw) = resolved_fb.or(main_size.filter(|_| flex_basis_style.is_auto())) {
                let fb = fb_raw.max(padding_border_main);
                let can_defer_min_main = style_min_main_size.is_none()
                    && (main_size.is_some_and(|s| s <= fb)
                        || transferred_max_size.main(dir).is_some_and(|mx| mx <= fb));
                if style_min_main_size.is_some() || can_defer_min_main {
                    child.flex_basis_is_definite = true;
                    child.flex_basis = fb;
                    child.inner_flex_basis = fb - padding_border_main;
                    child.resolved_minimum_main_size =
                        style_min_main_size.unwrap_or(f32::NAN);
                    let effective_min_main = style_min_main_size.unwrap_or(padding_border_main);
                    let hypothetical_inner_min_main = effective_min_main
                        .maybe_max(transferred_min_size.main(dir))
                        .max(padding_border_main);
                    let hypothetical_inner_size = fb.maybe_clamp(
                        Some(hypothetical_inner_min_main),
                        transferred_max_size.main(dir),
                    );
                    let hypothetical_outer_size =
                        hypothetical_inner_size + child.margin.main_axis_sum(dir);
                    child
                        .hypothetical_inner_size
                        .set_main(dir, hypothetical_inner_size);
                    child
                        .hypothetical_outer_size
                        .set_main(dir, hypothetical_outer_size);
                    continue;
                }
            }
        }

        // Parent size for child sizing
        let cross_axis_parent_size = constants.node_inner_size.cross(dir);
        let child_parent_size = Size::from_cross(dir, cross_axis_parent_size);

        // Available space for child sizing (excluding the child's margins)
        // Min/max sizes transferred through the aspect ratio are taken into account here
        // https://github.com/w3c/csswg-drafts/issues/10997
        let child_min_cross = transferred_min_size.cross(dir);
        let child_max_cross = transferred_max_size.cross(dir);

        // Clamp available space by min- and max- size
        let cross_axis_available_space: AvailableSpace = match available_space.cross(dir) {
            AvailableSpace::Definite(val) => AvailableSpace::Definite(
                (constants.divided_cross_space(cross_axis_parent_size.unwrap_or(val))
                    - child.margin.cross_axis_sum(dir))
                .max(0.0)
                .maybe_clamp(child_min_cross, child_max_cross),
            ),
            AvailableSpace::MinContent => match child_min_cross {
                Some(min) => AvailableSpace::Definite(min),
                None => AvailableSpace::MinContent,
            },
            AvailableSpace::MaxContent => match child_max_cross {
                Some(max) => AvailableSpace::Definite(max),
                None => AvailableSpace::MaxContent,
            },
        };

        // Known dimensions for child sizing
        let mut child_cross_size_is_definite = child.size.cross(dir).is_some();
        let child_known_dimensions = {
            let mut ckd = child.size.with_main(dir, None);
            // Clamp the definite cross size by the cross min/max sizes so that sizes
            // transferred through an intrinsic aspect ratio (e.g. for replaced elements)
            // are based on the used cross size.
            ckd.set_cross(
                dir,
                ckd.cross(dir).maybe_clamp(
                    transferred_min_size.cross(dir),
                    transferred_max_size.cross(dir),
                ),
            );
            if child.align_self == AlignSelf::STRETCH
                && !child.margin_is_auto.cross_start(constants.dir)
                && !child.margin_is_auto.cross_end(constants.dir)
                && ckd.cross(dir).is_none()
            {
                ckd.set_cross(dir, cross_axis_available_space.into_option());
                // The cross size of a stretched item is definite if the container has a definite
                // cross size (https://www.w3.org/TR/css-flexbox-1/#definite-sizes)
                child_cross_size_is_definite = !constants.is_wrap
                    && constants.has_definite_cross_size
                    && cross_axis_parent_size.is_some();
            }
            ckd
        };

        let flex_basis = flex_basis_style
            .maybe_resolve(percent_resolution_main_size, |val, basis| {
                tree.calc(val, basis)
            })
            .maybe_add(box_sizing_adjustment);

        let mut measured_min_content: Option<f32> = None;
        child.flex_basis = 'flex_basis: {
            // A. If the item has a definite used flex basis, that’s the flex base size.

            // B. If the flex item has an intrinsic aspect ratio,
            //    a used flex basis of content, and a definite cross size,
            //    then the flex base size is calculated from its inner
            //    cross size and the flex item’s intrinsic aspect ratio.

            let main_size = child.size.main(dir);
            let main_stretch_size = percent_resolution_main_size
                .maybe_sub(child.margin.main_axis_sum(dir))
                .maybe_max(0.0);

            // A flex basis that is a sizing keyword (min-content, max-content, fit-content,
            // fit-content(...), stretch) is used in place of the main size property: `stretch`
            // resolves to an exact (definite) size while the other keywords determine the
            // available space constraint the item is measured under. A keyword that cannot be
            // resolved in the current context behaves as `content`.
            let keyword_main_available_space = if flex_basis_style.is_content() {
                // A flex basis of `content` indicates an automatic size based on the item's
                // content: the item is measured (ignoring its main size property) under the
                // default constraint below
                None
            } else if flex_basis_style.is_sizing_keyword() {
                match resolve_sizing_keyword(
                    flex_basis_style,
                    main_stretch_size,
                    percent_resolution_main_size,
                    |val, basis| tree.calc(val, basis),
                ) {
                    Some(SizingKeywordResolution::Exact(size)) => {
                        child.flex_basis_is_definite = true;
                        break 'flex_basis size;
                    }
                    Some(SizingKeywordResolution::Measure(available)) => Some(available),
                    None => None,
                }
            } else {
                if let Some(flex_basis) =
                    flex_basis.or(main_size.filter(|_| flex_basis_style.is_auto()))
                {
                    child.flex_basis_is_definite = true;
                    break 'flex_basis flex_basis;
                };

                // A main size that is a sizing keyword either resolves to an exact size or
                // determines the available space constraint the item is measured under
                if flex_basis_style.is_auto() {
                    match resolve_sizing_keyword(
                        child.size_style.main(dir),
                        main_stretch_size,
                        percent_resolution_main_size,
                        |val, basis| tree.calc(val, basis),
                    ) {
                        Some(SizingKeywordResolution::Exact(size)) => {
                            child.flex_basis_is_definite = true;
                            break 'flex_basis size;
                        }
                        Some(SizingKeywordResolution::Measure(available)) => Some(available),
                        None => None,
                    }
                } else {
                    None
                }
            };

            // C. If the used flex basis is content or depends on its available space,
            //    and the flex container is being sized under a min-content or max-content
            //    constraint (e.g. when performing automatic table layout [CSS21]),
            //    size the item under that constraint. The flex base size is the item’s
            //    resulting main size.

            // This is covered by the implementation of E below, which passes the available_space constraint
            // through to the child size computation. It may need a separate implementation if/when D is implemented.

            // D. Otherwise, if the used flex basis is content or depends on its
            //    available space, the available main size is infinite, and the flex item’s
            //    inline axis is parallel to the main axis, lay the item out using the rules
            //    for a box in an orthogonal flow [CSS3-WRITING-MODES]. The flex base size
            //    is the item’s max-content main size.

            // TODO if/when vertical writing modes are supported

            // If the item has an aspect ratio and a definite cross size then the flex base size
            // is calculated by transferring that cross size through the aspect ratio (case B
            // above), and is therefore definite.
            if child_cross_size_is_definite {
                if let (Some(ratio), Some(cross)) =
                    (child.aspect_ratio, child_known_dimensions.cross(dir))
                {
                    child.flex_basis_is_definite = true;
                    break 'flex_basis if dir.is_row() {
                        cross * ratio
                    } else {
                        cross / ratio
                    };
                }
            }

            // E. Otherwise, size the item into the available space using its used flex basis
            //    in place of its main size, treating a value of content as max-content.
            //    If a cross size is needed to determine the main size (e.g. when the
            //    flex item’s main size is in its block axis) and the flex item’s cross size
            //    is auto and not definite, in this calculation use fit-content as the
            //    flex item’s cross size. The flex base size is the item’s resulting main size.

            let main_avail = keyword_main_available_space.unwrap_or(
                // Map AvailableSpace::Definite to AvailableSpace::MaxContent
                if available_space.main(dir) == AvailableSpace::MinContent {
                    AvailableSpace::MinContent
                } else {
                    AvailableSpace::MaxContent
                },
            );
            let child_available_space = Size::MAX_CONTENT
                .with_main(dir, main_avail)
                .with_cross(dir, cross_axis_available_space);

            debug_log!("COMPUTE CHILD BASE SIZE:");
            let measured = tree.measure_child_size(
                child.node,
                child_known_dimensions,
                child_parent_size,
                child_available_space,
                SizingMode::ContentSize,
                dir.main_axis(),
                Line::FALSE,
            );
            if main_avail == AvailableSpace::MinContent {
                measured_min_content = Some(measured);
            }
            // When `determine_container_main_size` runs on an auto-main-size container
            // under MinContent/MaxContent, its Branch `_ =>` calls `measure_child_size`
            // with the exact same arguments when the conditions below hold. Stash the
            // measurement in `content_flex_fraction` (unused until then) to avoid a
            // duplicate measure call.
            if constants.node_outer_size.main(dir).is_none()
                && matches!(
                    available_space.main(dir),
                    AvailableSpace::MinContent | AvailableSpace::MaxContent
                )
                && keyword_main_available_space.is_none()
                && child.aspect_ratio.is_none()
                && !child.margin_is_auto.cross_start(dir)
                && !child.margin_is_auto.cross_end(dir)
                && (available_space.cross(dir).is_definite()
                    || (child.min_size.cross(dir).is_none()
                        && child.max_size.cross(dir).is_none()))
            {
                child.content_flex_fraction = measured;
            }
            break 'flex_basis measured;
        };

        // Floor flex-basis by the padding_border_sum (floors inner_flex_basis at zero)
        // This seems to be in violation of the spec which explicitly states that the content box should not be floored at zero
        // (like it usually is) when calculating the flex-basis. But including this matches both Chrome and Firefox's behaviour.
        //
        // TODO: resolve spec violation
        // Spec: https://www.w3.org/TR/css-flexbox-1/#intrinsic-item-contributions
        // Spec: https://www.w3.org/TR/css-flexbox-1/#change-2016-max-contribution
        child.flex_basis = child.flex_basis.max(padding_border_main);

        // The hypothetical main size is the item’s flex base size clamped according to its
        // used min and max main sizes (and flooring the content box size at zero).

        child.inner_flex_basis = child.flex_basis - padding_border_main;

        // Defer the min-content measurement when `child.size.main(dir)` is
        // definite and `<= child.flex_basis`: `resolved_minimum_main_size` is
        // bounded above by `max(pb, min(size.main, transferred_max))`, so it can
        // never raise `hypothetical_inner_size`, and is only needed if the item
        // later shrinks or enters intrinsic `determine_container_main_size`.
        let pb_main = Some(padding_border_main);
        let can_defer_min_main = style_min_main_size.is_none()
            && measured_min_content.is_none()
            && (child.size.main(dir).is_some_and(|s| s <= child.flex_basis)
                || transferred_max_size
                    .main(dir)
                    .is_some_and(|mx| mx <= child.flex_basis));

        child.resolved_minimum_main_size = if let Some(min_main) = style_min_main_size {
            min_main
        } else if can_defer_min_main {
            f32::NAN
        } else {
            let min_content_main_size = measured_min_content.unwrap_or_else(|| {
                let child_available_space =
                    Size::MIN_CONTENT.with_cross(dir, cross_axis_available_space);

                debug_log!("COMPUTE CHILD MIN SIZE:");
                tree.measure_child_size(
                    child.node,
                    child_known_dimensions,
                    child_parent_size,
                    child_available_space,
                    SizingMode::ContentSize,
                    dir.main_axis(),
                    Line::FALSE,
                )
            });

            // 4.5. Automatic Minimum Size of Flex Items
            // https://www.w3.org/TR/css-flexbox-1/#min-size-auto
            let clamped_min_content_size = min_content_main_size
                .maybe_min(child.size.main(dir))
                .maybe_min(transferred_max_size.main(dir));
            clamped_min_content_size.maybe_max(pb_main)
        };

        // Sizes transferred through the aspect ratio clamp the hypothetical main size,
        // but do not participate in resolving flexible lengths or clamping the final size.
        // https://github.com/w3c/csswg-drafts/issues/10997
        let effective_min_main = if can_defer_min_main {
            pb_main.unwrap_or(0.0)
        } else {
            child.resolved_minimum_main_size
        };
        let hypothetical_inner_min_main = effective_min_main
            .maybe_max(transferred_min_size.main(constants.dir))
            .maybe_max(pb_main);
        let hypothetical_inner_size = child.flex_basis.maybe_clamp(
            Some(hypothetical_inner_min_main),
            transferred_max_size.main(constants.dir),
        );
        let hypothetical_outer_size =
            hypothetical_inner_size + child.margin.main_axis_sum(constants.dir);

        child
            .hypothetical_inner_size
            .set_main(constants.dir, hypothetical_inner_size);
        child
            .hypothetical_outer_size
            .set_main(constants.dir, hypothetical_outer_size);
    }
}

/// Materialize a deferred `resolved_minimum_main_size` (marked `f32::NAN` in
/// `determine_flex_base_size`) with the exact same measurement inputs.
#[inline(never)]
fn resolve_lazy_min_main_size(
    tree: &mut impl LayoutFlexboxContainer,
    constants: &AlgoConstants,
    available_space: Size<AvailableSpace>,
    child: &mut FlexItem,
) -> f32 {
    let dir = constants.dir;
    let cross_axis_parent_size = constants.node_inner_size.cross(dir);
    let child_parent_size = Size::from_cross(dir, cross_axis_parent_size);
    let transferred_min_size = child.min_size.maybe_apply_aspect_ratio(child.aspect_ratio);
    let transferred_max_size = child.max_size.maybe_apply_aspect_ratio(child.aspect_ratio);
    let child_min_cross = transferred_min_size.cross(dir);
    let child_max_cross = transferred_max_size.cross(dir);
    let cross_axis_available_space: AvailableSpace = match available_space.cross(dir) {
        AvailableSpace::Definite(val) => AvailableSpace::Definite(
            (constants.divided_cross_space(cross_axis_parent_size.unwrap_or(val))
                - child.margin.cross_axis_sum(dir))
            .max(0.0)
            .maybe_clamp(child_min_cross, child_max_cross),
        ),
        AvailableSpace::MinContent => match child_min_cross {
            Some(min) => AvailableSpace::Definite(min),
            None => AvailableSpace::MinContent,
        },
        AvailableSpace::MaxContent => match child_max_cross {
            Some(max) => AvailableSpace::Definite(max),
            None => AvailableSpace::MaxContent,
        },
    };
    let mut ckd = child.size.with_main(dir, None);
    ckd.set_cross(
        dir,
        ckd.cross(dir).maybe_clamp(child_min_cross, child_max_cross),
    );
    if child.align_self == AlignSelf::STRETCH
        && !child.margin_is_auto.cross_start(dir)
        && !child.margin_is_auto.cross_end(dir)
        && ckd.cross(dir).is_none()
    {
        ckd.set_cross(dir, cross_axis_available_space.into_option());
    }
    let child_available_space = Size::MIN_CONTENT.with_cross(dir, cross_axis_available_space);
    let min_content_main_size = tree.measure_child_size(
        child.node,
        ckd,
        child_parent_size,
        child_available_space,
        SizingMode::ContentSize,
        dir.main_axis(),
        Line::FALSE,
    );
    let pb_main = (child.padding + child.border).sum_axes().map(Some).main(dir);
    let resolved = min_content_main_size
        .maybe_min(child.size.main(dir))
        .maybe_min(transferred_max_size.main(dir))
        .maybe_max(pb_main);
    child.resolved_minimum_main_size = resolved;
    resolved
}

/// Collect flex items into flex lines.
///
/// # [9.3. Main Size Determination](https://www.w3.org/TR/css-flexbox-1/#main-sizing)
///
/// - [**Collect flex items into flex lines**](https://www.w3.org/TR/css-flexbox-1/#algo-line-break):
///
///     - If the flex container is single-line, collect all the flex items into a single flex line.
///
///     - Otherwise, starting from the first uncollected item, collect consecutive items one by one until the first time that the next collected item would not fit into the flex container’s inner main size
///       (or until a forced break is encountered, see [§10 Fragmenting Flex Layout](https://www.w3.org/TR/css-flexbox-1/#pagination)).
///       If the very first uncollected item wouldn't fit, collect just it into the line.
///
///       For this step, the size of a flex item is its outer hypothetical main size. (**Note: This can be negative**.)
///
///       Repeat until all flex items have been collected into flex lines.
///
///       **Note that the "collect as many" line will collect zero-sized flex items onto the end of the previous line even if the last non-zero item exactly "filled up" the line**.
#[inline]
fn collect_flex_lines<'a>(
    constants: &AlgoConstants,
    available_space: Size<AvailableSpace>,
    flex_items: &'a mut [FlexItem],
) -> FlexLines<'a> {
    // Wrapping into multiple lines requires a definite main size. If the container's known main size
    // is derived from its own content (and is thus indefinite) then all items are collected into a
    // single flex line, matching how the container was sized under a min/max-content constraint.
    if !constants.is_wrap || !constants.known_main_size_is_definite {
        FlexLines::Single([FlexLine {
            items: flex_items,
            cross_size: 0.0,
            offset_cross: 0.0,
        }])
    } else {
        let main_axis_available_space = match constants.max_size.main(constants.dir) {
            Some(max_size) => AvailableSpace::Definite({
                let available = available_space
                    .main(constants.dir)
                    .into_option()
                    .unwrap_or(max_size);
                // If the container's main size is not definite then it is at most the max main size,
                // so the max size (and not the available space) is the limit that items wrap against.
                let available = if constants.has_definite_main_size {
                    available
                } else {
                    available.min(max_size)
                };
                available.maybe_max(constants.min_size.main(constants.dir))
            }),
            // A column container's automatic main size is content-based, so definite available space
            // handed down by an ancestor does not constrain where its lines wrap. Automatic widths
            // resolve against available space, so rows do wrap against it.
            None if !constants.dir.is_row()
                && !constants.has_definite_main_size
                && available_space.main(constants.dir).is_definite() =>
            {
                AvailableSpace::MaxContent
            }
            None => available_space.main(constants.dir),
        };

        match main_axis_available_space {
            // If we're sizing under a max-content constraint then the flex items will never wrap
            // (at least for now - future extensions to the CSS spec may add provisions for forced wrap points)
            AvailableSpace::MaxContent => FlexLines::Single([FlexLine {
                items: flex_items,
                cross_size: 0.0,
                offset_cross: 0.0,
            }]),
            // If flex-wrap is Wrap and we're sizing under a min-content constraint, then we take every possible wrapping opportunity
            // and place each item in it's own line
            AvailableSpace::MinContent => {
                if flex_items.len() == 1 {
                    return FlexLines::Single([FlexLine {
                        items: flex_items,
                        cross_size: 0.0,
                        offset_cross: 0.0,
                    }]);
                }
                let mut lines = new_vec_with_capacity(flex_items.len());
                let mut items = &mut flex_items[..];
                while !items.is_empty() {
                    let (line_items, rest) = items.split_at_mut(1);
                    lines.push(FlexLine {
                        items: line_items,
                        cross_size: 0.0,
                        offset_cross: 0.0,
                    });
                    items = rest;
                }
                FlexLines::Multi(lines)
            }
            AvailableSpace::Definite(main_axis_available_space) => {
                let flex_items = &mut flex_items[..];
                if flex_items.is_empty() {
                    return FlexLines::Multi(Vec::new());
                }
                let main_axis_gap = constants.gap.main(constants.dir);
                let find_break = |slice: &[FlexItem]| -> usize {
                    let mut line_length = 0.0;
                    slice
                        .iter()
                        .enumerate()
                        .find(|&(idx, child)| {
                            // Gaps only occur between items (not before the first one or after the last one)
                            // So first item in the line does not contribute a gap to the line length
                            let gap_contribution = if idx == 0 { 0.0 } else { main_axis_gap };
                            line_length += child.hypothetical_outer_size.main(constants.dir)
                                + gap_contribution;
                            line_length > main_axis_available_space && idx != 0
                        })
                        .map(|(idx, _)| idx)
                        .unwrap_or(slice.len())
                };
                let first_break = find_break(flex_items);
                if first_break == flex_items.len() {
                    return FlexLines::Single([FlexLine {
                        items: flex_items,
                        cross_size: 0.0,
                        offset_cross: 0.0,
                    }]);
                }
                let mut lines = new_vec_with_capacity(2);
                let (first_items, mut rest) = flex_items.split_at_mut(first_break);
                lines.push(FlexLine {
                    items: first_items,
                    cross_size: 0.0,
                    offset_cross: 0.0,
                });
                while !rest.is_empty() {
                    let index = find_break(rest);
                    let (items, next_rest) = rest.split_at_mut(index);
                    lines.push(FlexLine {
                        items,
                        cross_size: 0.0,
                        offset_cross: 0.0,
                    });
                    rest = next_rest;
                }
                FlexLines::Multi(lines)
            }
        }
    }
}

/// Collect flex items into balanced flex lines (`flex-wrap: balance`), such that the largest
/// line is as small as possible.
///
/// See <https://drafts.csswg.org/css-flexbox-2/#balance-values>
#[cfg(feature = "flexbox_balance")]
fn collect_balanced_flex_lines<'a>(
    constants: &AlgoConstants,
    available_space: Size<AvailableSpace>,
    flex_items: &'a mut [FlexItem],
) -> Vec<FlexLine<'a>> {
    if flex_items.is_empty() {
        return new_vec_with_capacity(0);
    }

    // If the container's known main size is derived from its own content (and is thus indefinite)
    // then items are balanced without a size limit, matching how the container was sized under a
    // min/max-content constraint.
    let main_axis_available_space = if constants.known_main_size_is_definite {
        match constants.max_size.main(constants.dir) {
            Some(max_size) => AvailableSpace::Definite({
                let available = available_space
                    .main(constants.dir)
                    .into_option()
                    .unwrap_or(max_size);
                // If the container's main size is not definite then it is at most the max main size,
                // so the max size (and not the available space) is the limit that items wrap against.
                let available = if constants.has_definite_main_size {
                    available
                } else {
                    available.min(max_size)
                };
                available.maybe_max(constants.min_size.main(constants.dir))
            }),
            // A column container's automatic main size is content-based, so definite available space
            // handed down by an ancestor does not constrain where its lines wrap. Automatic widths
            // resolve against available space, so rows do wrap against it.
            None if !constants.dir.is_row()
                && !constants.has_definite_main_size
                && available_space.main(constants.dir).is_definite() =>
            {
                AvailableSpace::MaxContent
            }
            None => available_space.main(constants.dir),
        }
    } else {
        AvailableSpace::MaxContent
    };

    // If we're sizing under a min-content constraint then we take every possible wrapping
    // opportunity and place each item in its own line, the same as greedy wrapping (the
    // min-content main size of a multi-line container is the size of its largest item)
    if main_axis_available_space == AvailableSpace::MinContent {
        let mut lines = new_vec_with_capacity(flex_items.len());
        let mut items = &mut flex_items[..];
        while !items.is_empty() {
            let (line_items, rest) = items.split_at_mut(1);
            lines.push(FlexLine {
                items: line_items,
                cross_size: 0.0,
                offset_cross: 0.0,
            });
            items = rest;
        }
        return lines;
    }

    let line_break_size = main_axis_available_space
        .into_option()
        .unwrap_or(f32::INFINITY);
    let min_line_count = constants.line_count.unwrap_or(1) as usize;
    let item_counts = balance::balanced_line_item_counts(
        flex_items
            .iter()
            .map(|item| item.hypothetical_outer_size.main(constants.dir)),
        line_break_size,
        constants.gap.main(constants.dir),
        min_line_count,
    );

    let mut lines = new_vec_with_capacity(item_counts.len());
    let mut items = &mut flex_items[..];
    for count in item_counts {
        let (line_items, rest) = items.split_at_mut(count);
        lines.push(FlexLine {
            items: line_items,
            cross_size: 0.0,
            offset_cross: 0.0,
        });
        items = rest;
    }
    debug_assert!(items.is_empty());
    lines
}

/// Compute whether each of an item's known dimensions should be treated as definite when performing
/// layout on the item. An item's post-flexing main size is only treated as definite if the container
/// has a definite main size or the item's used flex basis is definite.
/// See <https://www.w3.org/TR/css-flexbox-1/#definite-sizes>
#[inline]
fn item_known_dimension_definiteness(constants: &AlgoConstants, item: &FlexItem) -> Size<bool> {
    let dir = constants.dir;
    let main_is_definite = constants.has_definite_main_size || item.flex_basis_is_definite;

    // An item's cross size is definite if it is stretched (it stretches to the flex line, whose
    // size is known by the time the item's final layout is performed), or if its cross size style
    // resolved to a definite size. Additionally, a non-stretched item's cross *width* is fit-content
    // sized, and a size resolved by fit-content sizing against definite available space is itself
    // definite (<https://www.w3.org/TR/css-sizing-3/#definite>). The same does not apply to cross
    // heights, which are content-based and therefore indefinite when not stretched.

    let has_cross_auto_margins =
        item.margin_is_auto.cross_start(dir) || item.margin_is_auto.cross_end(dir);
    let cross_size = item.size_style.cross(dir);
    let is_stretched = !has_cross_auto_margins
        && (cross_size.is_stretch()
            || (item.align_self == AlignSelf::STRETCH && cross_size.is_auto()));
    let cross_is_definite = is_stretched
        || item.size.cross(dir).is_some()
        || (!dir.is_row() && constants.cross_axis_available_space_is_definite);

    Size {
        width: true,
        height: true,
    }
    .with_main(dir, main_is_definite)
    .with_cross(dir, cross_is_definite)
}

/// Determine the container's main size (if not already known)
fn determine_container_main_size(
    tree: &mut impl LayoutFlexboxContainer,
    available_space: Size<AvailableSpace>,
    lines: &mut [FlexLine<'_>],
    constants: &mut AlgoConstants,
) {
    let dir = constants.dir;
    let main_content_box_inset = constants.content_box_inset.main_axis_sum(constants.dir);

    let outer_main_size: f32 = constants
        .node_outer_size
        .main(constants.dir)
        .unwrap_or_else(|| {
            match available_space.main(dir) {
                AvailableSpace::Definite(main_axis_available_space) => {
                    let main_axis_gap = constants.gap.main(constants.dir);
                    let item_main_length = |child: &FlexItem| {
                        let padding_border_sum =
                            (child.padding + child.border).main_axis_sum(constants.dir);
                        (child
                            .flex_basis
                            .maybe_max(child.min_size.main(constants.dir))
                            + child.margin.main_axis_sum(constants.dir))
                        .max(padding_border_sum)
                    };
                    let longest_line_length: f32 = lines
                        .iter()
                        .map(|line| {
                            let line_main_axis_gap = sum_axis_gaps(main_axis_gap, line.items.len());
                            let total_target_size =
                                line.items.iter().map(item_main_length).sum::<f32>();
                            total_target_size + line_main_axis_gap
                        })
                        .max_by(|a, b| a.total_cmp(b))
                        .unwrap_or(0.0);
                    let size = longest_line_length + main_content_box_inset;

                    // A balanced container can produce multiple lines that all fit within the
                    // available space (via `flex-line-count`), in which case fit-content sizing
                    // uses its max-content size: the longest line when items are balanced across
                    // the minimum line count without a size limit.
                    #[cfg(feature = "flexbox_balance")]
                    if constants.is_balance {
                        let min_line_count = constants.line_count.unwrap_or(1);
                        let item_count = lines.iter().map(|line| line.items.len()).sum::<usize>();
                        if item_count == 0 {
                            return size;
                        }
                        let mut item_lengths: Vec<f32> = new_vec_with_capacity(item_count);
                        for line in lines.iter() {
                            for child in line.items.iter() {
                                item_lengths.push(item_main_length(child));
                            }
                        }
                        let item_counts = balance::balanced_line_item_counts(
                            item_lengths.iter().copied(),
                            f32::INFINITY,
                            main_axis_gap,
                            min_line_count.max(1) as usize,
                        );
                        let mut widest_line_length: f32 = 0.0;
                        let mut index = 0;
                        for count in item_counts {
                            let line_length: f32 =
                                item_lengths[index..index + count].iter().sum::<f32>()
                                    + sum_axis_gaps(main_axis_gap, count);
                            widest_line_length = widest_line_length.max(line_length);
                            index += count;
                        }
                        let max_content_size = widest_line_length + main_content_box_inset;
                        return f32_max(size, f32_min(max_content_size, main_axis_available_space));
                    }

                    if lines.len() > 1 {
                        f32_max(size, main_axis_available_space)
                    } else {
                        size
                    }
                }
                AvailableSpace::MinContent if constants.is_wrap => {
                    let longest_line_length: f32 = lines
                        .iter()
                        .map(|line| {
                            let line_main_axis_gap =
                                sum_axis_gaps(constants.gap.main(constants.dir), line.items.len());
                            let total_target_size = line
                                .items
                                .iter()
                                .map(|child| {
                                    let padding_border_sum =
                                        (child.padding + child.border).main_axis_sum(constants.dir);
                                    (child
                                        .flex_basis
                                        .maybe_max(child.min_size.main(constants.dir))
                                        + child.margin.main_axis_sum(constants.dir))
                                    .max(padding_border_sum)
                                })
                                .sum::<f32>();
                            total_target_size + line_main_axis_gap
                        })
                        .max_by(|a, b| a.total_cmp(b))
                        .unwrap_or(0.0);
                    longest_line_length + main_content_box_inset
                }
                AvailableSpace::MinContent | AvailableSpace::MaxContent => {
                    // Define a base main_size variable. This is mutated once for iteration over the outer
                    // loop over the flex lines as:
                    //   "The flex container’s max-content size is the largest sum of the afore-calculated sizes of all items within a single line."
                    let mut main_size = 0.0;

                    for line in lines.iter_mut() {
                        for item in line.items.iter_mut() {
                            let style_min = item.min_size.main(constants.dir);
                            let margin_sum = item.margin.main_axis_sum(constants.dir);
                            let style_preferred = item.size.main(constants.dir);
                            let style_max = item.max_size.main(constants.dir);

                            // The spec seems a bit unclear on this point (my initial reading was that the `.maybe_max(style_preferred)` should
                            // not be included here), however for row containers this matches both Chrome and Firefox as of 9th March 2023.
                            // For column containers the flex base size alone is the clamping basis (as the spec says): a column item's
                            // `height` must not inflate the container's max-content size beyond the item's flex-basis.
                            //
                            // Spec: https://www.w3.org/TR/css-flexbox-1/#intrinsic-item-contributions
                            // Spec modification: https://www.w3.org/TR/css-flexbox-1/#change-2016-max-contribution
                            // Issue: https://github.com/w3c/csswg-drafts/issues/1435
                            // Gentest: padding_border_overrides_size_flex_basis_0.html
                            // Gentest: blockflex_min_content_ignores_own_height_as_percentage_basis.html
                            let clamping_basis = if constants.is_row {
                                Some(item.flex_basis).maybe_max(style_preferred)
                            } else {
                                Some(item.flex_basis)
                            };
                            let flex_basis_min = clamping_basis.filter(|_| item.flex_shrink == 0.0);
                            let flex_basis_max = clamping_basis.filter(|_| item.flex_grow == 0.0);

                            let resolved_min = if item.resolved_minimum_main_size.is_nan() {
                                // Only materialize when `resolved_minimum_main_size` can actually
                                // exceed `style_min` / `flex_basis_min` or influence clamping.
                                let known_floor = style_min.maybe_max(flex_basis_min).or(flex_basis_min);
                                if let Some(pref) = style_preferred {
                                    let pb = (item.padding + item.border).main_axis_sum(dir);
                                    if known_floor.is_some_and(|f| f >= pref.max(pb)) {
                                        pb
                                    } else {
                                        resolve_lazy_min_main_size(tree, constants, available_space, item)
                                    }
                                } else {
                                    resolve_lazy_min_main_size(tree, constants, available_space, item)
                                }
                            } else {
                                item.resolved_minimum_main_size
                            };

                            let min_main_size = style_min
                                .maybe_max(flex_basis_min)
                                .or(flex_basis_min)
                                .unwrap_or(resolved_min)
                                .max(resolved_min);
                            let max_main_size = style_max
                                .maybe_min(flex_basis_max)
                                .or(flex_basis_max)
                                .unwrap_or(f32::INFINITY);

                            let content_contribution =
                                match (min_main_size, style_preferred, max_main_size) {
                                    // If the clamping values are such that max <= min, then we can avoid the expensive step of computing the content size
                                    // as we know that the clamping values will override it anyway
                                    (min, Some(pref), max) if max <= min || max <= pref => {
                                        pref.min(max).max(min) + margin_sum
                                    }
                                    (min, _, max) if max <= min => min + margin_sum,

                                    // Else compute the min- or -max content size and apply the full formula for computing the
                                    // min- or max- content contribution
                                    _ if item.is_scroll_container() => item.flex_basis + margin_sum,

                                    // If the item has a definite preferred main size then that is its content
                                    // contribution (an inherent-size measure of the item would return it), floored
                                    // by the item's main-axis padding+border, so measuring the item can be skipped.
                                    // Min/max clamping is applied in the same way as for measured contributions.
                                    (_, Some(pref), _) => {
                                        let item_pb_main =
                                            item.padding.main_axis_sum(constants.dir)
                                                + item.border.main_axis_sum(constants.dir);
                                        let inner_main_size = pref.max(item_pb_main);
                                        if constants.is_row {
                                            (inner_main_size + margin_sum)
                                                .maybe_clamp(style_min, style_max)
                                        } else {
                                            (inner_main_size.max(item.flex_basis) + margin_sum)
                                                .maybe_clamp(style_min, style_max)
                                        }
                                    }

                                    _ => {
                                        let (measured_main_size, transferred_main_size) =
                                            if !item.content_flex_fraction.is_nan() {
                                                // Reused directly from `determine_flex_base_size`
                                                // Branch E (where `aspect_ratio` is guaranteed None).
                                                (item.content_flex_fraction, None)
                                            } else {
                                                // Parent size for child sizing
                                                let cross_axis_parent_size =
                                                    constants.node_inner_size.cross(dir);

                                                // Available space for child sizing (excluding the child's margins)
                                                let child_min_cross = item.min_size.cross(dir);
                                                let child_max_cross = item.max_size.cross(dir);
                                                let cross_axis_available_space: AvailableSpace =
                                                    available_space
                                                        .cross(dir)
                                                        .map_definite_value(|val| {
                                                            (constants.divided_cross_space(
                                                                cross_axis_parent_size
                                                                    .unwrap_or(val),
                                                            ) - item.margin.cross_axis_sum(dir))
                                                            .max(0.0)
                                                        })
                                                        .maybe_clamp(
                                                            child_min_cross,
                                                            child_max_cross,
                                                        );

                                                let child_available_space = available_space
                                                    .with_cross(dir, cross_axis_available_space);

                                                // Known dimensions for child sizing
                                                let child_known_dimensions = {
                                                    let mut ckd = item.size.with_main(dir, None);
                                                    // Clamp the definite cross size by the cross min/max sizes, as
                                                    // `determine_flex_base_size` does: an item measured wider than its
                                                    // max-width wraps onto fewer lines and under-reports its height.
                                                    let transferred_min_size = item
                                                        .min_size
                                                        .maybe_apply_aspect_ratio(
                                                            item.aspect_ratio,
                                                        );
                                                    let transferred_max_size = item
                                                        .max_size
                                                        .maybe_apply_aspect_ratio(
                                                            item.aspect_ratio,
                                                        );
                                                    ckd.set_cross(
                                                        dir,
                                                        ckd.cross(dir).maybe_clamp(
                                                            transferred_min_size.cross(dir),
                                                            transferred_max_size.cross(dir),
                                                        ),
                                                    );
                                                    if item.align_self == AlignSelf::STRETCH
                                                        && ckd.cross(dir).is_none()
                                                    {
                                                        ckd.set_cross(
                                                            dir,
                                                            cross_axis_available_space
                                                                .into_option(),
                                                        );
                                                    }
                                                    ckd
                                                };

                                                // Either the min- or max- content size depending on which constraint we are sizing under.
                                                debug_log!(
                                                    "COMPUTE CHILD BASE SIZE (for intrinsic main size):"
                                                );
                                                let measured = tree.measure_child_size(
                                                    item.node,
                                                    child_known_dimensions,
                                                    constants.node_inner_size,
                                                    child_available_space,
                                                    SizingMode::ContentSize,
                                                    dir.main_axis(),
                                                    Line::FALSE,
                                                );

                                                // A known cross size is transferred through the item's aspect-ratio
                                                // and floors the measured content size
                                                let transferred = item
                                                    .aspect_ratio
                                                    .zip(child_known_dimensions.cross(dir))
                                                    .map(|(ratio, cross)| {
                                                        if constants.is_row {
                                                            cross * ratio
                                                        } else {
                                                            cross / ratio
                                                        }
                                                    });
                                                (measured, transferred)
                                            };

                                        let inner_main_size =
                                            measured_main_size.maybe_max(transferred_main_size);

                                        // This is somewhat bizarre in that it's asymmetrical depending whether the flex container is a column or a row.
                                        //
                                        // I *think* this might relate to https://drafts.csswg.org/css-flexbox-1/#algo-main-container:
                                        //
                                        //    "The automatic block size of a block-level flex container is its max-content size."
                                        //
                                        // Which could suggest that flex-basis defining a vertical size does not shrink because it is in the block axis, and the automatic size
                                        // in the block axis is a MAX content size. Whereas a flex-basis defining a horizontal size does shrink because the automatic size in
                                        // inline axis is MIN content size (although I don't have a reference for that).
                                        //
                                        // Ultimately, this was not found by reading the spec, but by trial and error fixing tests to align with Webkit/Firefox output.
                                        // (see the `flex_basis_unconstraint_row` and `flex_basis_uncontraint_column` generated tests which demonstrate this)
                                        if constants.is_row {
                                            (inner_main_size + margin_sum)
                                                .maybe_clamp(style_min, style_max)
                                        } else {
                                            (inner_main_size.max(item.flex_basis) + margin_sum)
                                                .maybe_clamp(style_min, style_max)
                                        }
                                    }
                                };
                            item.content_flex_fraction = {
                                let diff = content_contribution - margin_sum - item.flex_basis;
                                if diff > 0.0 {
                                    diff / f32_max(1.0, item.flex_grow)
                                } else if diff < 0.0 {
                                    let scaled_shrink_factor =
                                        f32_max(1.0, item.flex_shrink) * item.inner_flex_basis;
                                    diff / scaled_shrink_factor
                                } else {
                                    // We are assuming that diff is 0.0 here and that we haven't accidentally introduced a NaN
                                    0.0
                                }
                            };
                        }

                        // TODO Spec says to scale everything by the line's max flex fraction. But neither Chrome nor firefox implement this
                        // so we don't either. But if we did want to, we'd need this computation here (and to use it below):
                        //
                        // Within each line, find the largest max-content flex fraction among all the flex items.
                        // let line_flex_fraction = line
                        //     .items
                        //     .iter()
                        //     .map(|item| item.content_flex_fraction)
                        //     .max_by(|a, b| a.total_cmp(b))
                        //     .unwrap_or(0.0); // Unwrap case never gets hit because there is always at least one item a line

                        // Add each item’s flex base size to the product of:
                        //   - its flex grow factor (or scaled flex shrink factor,if the chosen max-content flex fraction was negative)
                        //   - the chosen max-content flex fraction
                        // then clamp that result by the max main size floored by the min main size.
                        //
                        // The flex container’s max-content size is the largest sum of the afore-calculated sizes of all items within a single line.
                        // A wrapping row container is at least as large as its largest item (which matters when another item
                        // has a negative margin). This matches Chrome. Firefox does not apply this floor.
                        let floor_by_largest_item = constants.is_wrap && constants.is_row;
                        let mut largest_item_size = 0.0f32;
                        let item_main_size_sum = line
                            .items
                            .iter_mut()
                            .map(|item| {
                                let flex_fraction = item.content_flex_fraction;
                                // let flex_fraction = line_flex_fraction;

                                let flex_contribution = if item.content_flex_fraction > 0.0 {
                                    f32_max(1.0, item.flex_grow) * flex_fraction
                                } else if item.content_flex_fraction < 0.0 {
                                    let scaled_shrink_factor =
                                        f32_max(1.0, item.flex_shrink) * item.inner_flex_basis;
                                    if scaled_shrink_factor == 0.0 {
                                        0.0
                                    } else {
                                        scaled_shrink_factor * flex_fraction
                                    }
                                } else {
                                    0.0
                                };
                                let size = item.flex_basis
                                    + flex_contribution
                                    + item.margin.main_axis_sum(constants.dir);
                                if floor_by_largest_item {
                                    largest_item_size = f32_max(largest_item_size, size);
                                }
                                size
                            })
                            .sum::<f32>();

                        let gap_sum =
                            sum_axis_gaps(constants.gap.main(constants.dir), line.items.len());
                        main_size = f32_max(
                            main_size,
                            f32_max(largest_item_size, item_main_size_sum + gap_sum),
                        )
                    }

                    main_size + main_content_box_inset
                }
            }
        });

    let outer_main_size = outer_main_size
        .maybe_clamp(
            constants.min_size.main(constants.dir),
            constants.max_size.main(constants.dir),
        )
        .max(main_content_box_inset - constants.scrollbar_gutter.main(constants.dir));

    // let outer_main_size = inner_main_size + constants.padding_border.main_axis_sum(constants.dir);
    let inner_main_size = f32_max(outer_main_size - main_content_box_inset, 0.0);
    constants
        .container_size
        .set_main(constants.dir, outer_main_size);
    constants
        .inner_container_size
        .set_main(constants.dir, inner_main_size);
    constants
        .node_inner_size
        .set_main(constants.dir, Some(inner_main_size));
}

/// Resolve the flexible lengths of the items within a flex line.
/// Sets the `main` component of each item's `target_size` and `outer_target_size`
///
/// # [9.7. Resolving Flexible Lengths](https://www.w3.org/TR/css-flexbox-1/#resolve-flexible-lengths)
#[inline]
fn resolve_flexible_lengths(
    tree: &mut impl LayoutFlexboxContainer,
    line: &mut FlexLine,
    constants: &AlgoConstants,
    available_space: Size<AvailableSpace>,
    all_flex_zero: bool,
) {
    let dir = constants.dir;
    if all_flex_zero {
        for child in line.items.iter_mut() {
            child
                .target_size
                .set_main(dir, child.hypothetical_inner_size.main(dir));
            child
                .outer_target_size
                .set_main(dir, child.hypothetical_outer_size.main(dir));
        }
        return;
    }

    let total_main_axis_gap = sum_axis_gaps(constants.gap.main(dir), line.items.len());

    // 1. Determine the used flex factor. Sum the outer hypothetical main sizes of all
    //    items on the line. If the sum is less than the flex container’s inner main size,
    //    use the flex grow factor for the rest of this algorithm; otherwise, use the
    //    flex shrink factor.

    let total_hypothetical_outer_main_size = line
        .items
        .iter()
        .map(|child| child.hypothetical_outer_size.main(dir))
        .sum::<f32>();
    let used_flex_factor: f32 = total_main_axis_gap + total_hypothetical_outer_main_size;
    let node_inner_main = constants.node_inner_size.main(dir);
    let node_inner_main_or_zero = node_inner_main.unwrap_or(0.0);
    let growing = used_flex_factor < node_inner_main_or_zero;
    let shrinking = used_flex_factor > node_inner_main_or_zero;
    let exactly_sized = !growing & !shrinking;

    // 2. Size inflexible items and simultaneously accumulate Step 3 (`initial_free_space`)
    //    and first-iteration Step 4a sums in a single pass.

    let mut unfrozen_count: usize = 0;
    let mut any_active_flex = false;
    let mut all_unfrozen_basis_eq_hyp = true;
    let mut items_space: f32 = 0.0;
    let mut sum_abs_basis: f32 = 0.0;
    let mut sum_flex_grow: f32 = 0.0;
    let mut sum_flex_shrink: f32 = 0.0;
    let mut sum_scaled_shrink_factor: f32 = 0.0;
    for child in line.items.iter_mut() {
        let inner_target_size = child.hypothetical_inner_size.main(dir);
        let outer_hyp = child.hypothetical_outer_size.main(dir);
        child.target_size.set_main(dir, inner_target_size);
        child.outer_target_size.set_main(dir, outer_hyp);

        if exactly_sized
            || (child.flex_grow == 0.0 && child.flex_shrink == 0.0)
            || (growing && child.flex_basis > inner_target_size)
            || (shrinking && child.flex_basis < inner_target_size)
        {
            child.frozen = true;
            items_space += outer_hyp;
        } else {
            unfrozen_count += 1;
            if (growing && child.flex_grow > 0.0) || (shrinking && child.flex_shrink > 0.0) {
                any_active_flex = true;
            }
            if child.flex_basis != inner_target_size {
                all_unfrozen_basis_eq_hyp = false;
            }
            items_space += child.flex_basis + child.margin.main_axis_sum(dir);
            sum_abs_basis += child.flex_basis.abs();
            sum_flex_grow += child.flex_grow;
            sum_flex_shrink += child.flex_shrink;
            if shrinking {
                sum_scaled_shrink_factor += child.inner_flex_basis * child.flex_shrink;
            }
        }
    }

    if exactly_sized || unfrozen_count == 0 || (!any_active_flex && all_unfrozen_basis_eq_hyp) {
        return;
    }

    // 3. Calculate initial free space from the sums accumulated in Step 2.
    let initial_free_space = node_inner_main
        .maybe_sub(total_main_axis_gap + items_space)
        .unwrap_or(0.0);

    // 4. Loop
    let mut first_iter = true;
    loop {
        if !first_iter {
            unfrozen_count = 0;
            items_space = 0.0;
            sum_abs_basis = 0.0;
            sum_flex_grow = 0.0;
            sum_flex_shrink = 0.0;
            sum_scaled_shrink_factor = 0.0;
            for child in line.items.iter() {
                if child.frozen {
                    items_space += child.outer_target_size.main(dir);
                } else {
                    unfrozen_count += 1;
                    items_space += child.flex_basis + child.margin.main_axis_sum(dir);
                    sum_abs_basis += child.flex_basis.abs();
                    sum_flex_grow += child.flex_grow;
                    sum_flex_shrink += child.flex_shrink;
                    if shrinking {
                        sum_scaled_shrink_factor += child.inner_flex_basis * child.flex_shrink;
                    }
                }
            }
            if unfrozen_count == 0 {
                break;
            }
        }
        first_iter = false;

        // b. Calculate the remaining free space as for initial free space, above.
        let used_space: f32 = total_main_axis_gap + items_space;

        let free_space = if growing && sum_flex_grow < 1.0 {
            (initial_free_space * sum_flex_grow - total_main_axis_gap)
                .maybe_min(node_inner_main.maybe_sub(used_space))
        } else if shrinking && sum_flex_shrink < 1.0 {
            (initial_free_space * sum_flex_shrink - total_main_axis_gap)
                .maybe_max(node_inner_main.maybe_sub(used_space))
        } else {
            node_inner_main
                .maybe_sub(used_space)
                .unwrap_or(used_flex_factor - used_space)
        };

        // c. Distribute free space proportional to the flex factors.
        if free_space.is_normal() {
            if growing && sum_flex_grow > 0.0 {
                for child in line.items.iter_mut().filter(|child| !child.frozen) {
                    child.target_size.set_main(
                        dir,
                        child.flex_basis + free_space * (child.flex_grow / sum_flex_grow),
                    );
                }
            } else if shrinking && sum_flex_shrink > 0.0 && sum_scaled_shrink_factor > 0.0 {
                for child in line.items.iter_mut().filter(|child| !child.frozen) {
                    let scaled_shrink_factor = child.inner_flex_basis * child.flex_shrink;
                    child.target_size.set_main(
                        dir,
                        child.flex_basis
                            + free_space * (scaled_shrink_factor / sum_scaled_shrink_factor),
                    );
                }
            }
        }

        // d. Fix min/max violations.
        let total_violation =
            line.items
                .iter_mut()
                .filter(|child| !child.frozen)
                .fold(0.0, |acc, child| -> f32 {
                    let target_main = child.target_size.main(dir);
                    let resolved_min = if child.resolved_minimum_main_size.is_nan() {
                        if target_main >= child.flex_basis {
                            rect_pair_main_sum(child.padding, child.border, dir)
                        } else {
                            resolve_lazy_min_main_size(tree, constants, available_space, child)
                        }
                    } else {
                        child.resolved_minimum_main_size
                    };
                    let resolved_min_main: Option<f32> = resolved_min.into();
                    let max_main = child.max_size.main(dir);
                    let clamped = target_main
                        .maybe_clamp(resolved_min_main, max_main)
                        .max(0.0);
                    child.violation = clamped - target_main;
                    child.target_size.set_main(dir, clamped);
                    child
                        .outer_target_size
                        .set_main(dir, clamped + child.margin.main_axis_sum(dir));

                    acc + child.violation
                });

        // e. Freeze over-flexed items.
        let tolerance =
            2.0 * f32::EPSILON * (used_space.abs().max(sum_abs_basis) + free_space.abs());
        if total_violation > tolerance {
            let item_tolerance = tolerance / (2 * unfrozen_count) as f32;
            for child in line.items.iter_mut().filter(|child| !child.frozen) {
                child.frozen = child.violation > item_tolerance;
            }
        } else if total_violation < -tolerance {
            let item_tolerance = tolerance / (2 * unfrozen_count) as f32;
            for child in line.items.iter_mut().filter(|child| !child.frozen) {
                child.frozen = child.violation < -item_tolerance;
            }
        } else {
            break;
        }
    }
}

/// Determine the hypothetical cross size of each item.
///
/// # [9.4. Cross Size Determination](https://www.w3.org/TR/css-flexbox-1/#cross-sizing)
///
/// - [**Determine the hypothetical cross size of each item**](https://www.w3.org/TR/css-flexbox-1/#algo-cross-item)
///   by performing layout with the used main size and the available space, treating auto as fit-content.
#[inline]
fn determine_hypothetical_cross_size(
    tree: &mut impl LayoutFlexboxContainer,
    line: &mut FlexLine,
    constants: &AlgoConstants,
    node_size: Size<Option<f32>>,
    available_space: Size<AvailableSpace>,
) {
    // If the flex container is single-line and has a definite cross size then that is the cross size of the
    // line, whatever the hypothetical cross sizes of the items are
    let line_cross_size_is_known = !constants.is_wrap && node_size.cross(constants.dir).is_some();

    for child in line.items.iter_mut() {
        // An item that will be stretched to a line whose cross size is already known is not measured: its
        // hypothetical cross size would be used neither for the line nor for the item
        // (see `calculate_cross_size` and `determine_used_cross_size`)
        if line_cross_size_is_known
            && child.is_stretched(constants.dir)
            && !child.participates_in_baseline_alignment(constants.dir)
        {
            continue;
        }

        let padding_border_sum = rect_pair_cross_sum(child.padding, child.border, constants.dir);

        // Sizes transferred through the aspect ratio clamp the hypothetical cross size
        // https://github.com/w3c/csswg-drafts/issues/10997
        let (transferred_min_cross, transferred_max_cross) = if child.aspect_ratio.is_some() {
            (
                child
                    .min_size
                    .maybe_apply_aspect_ratio(child.aspect_ratio)
                    .cross(constants.dir),
                child
                    .max_size
                    .maybe_apply_aspect_ratio(child.aspect_ratio)
                    .cross(constants.dir),
            )
        } else {
            (
                child.min_size.cross(constants.dir),
                child.max_size.cross(constants.dir),
            )
        };

        let child_cross = child
            .size
            .cross(constants.dir)
            .maybe_clamp(transferred_min_cross, transferred_max_cross)
            .maybe_max(padding_border_sum);

        let child_inner_cross = child_cross.unwrap_or_else(|| {
            // The available space passed to the child excludes the child's margins
            let child_available_main = (constants.container_size.main(constants.dir)
                - child.margin.main_axis_sum(constants.dir))
            .max(0.0)
            .into();

            let child_available_cross = available_space
                .cross(constants.dir)
                .map_definite_value(|val| {
                    (constants.divided_cross_space(val)
                        - child.margin.cross_axis_sum(constants.dir))
                    .max(0.0)
                })
                .maybe_clamp(transferred_min_cross, transferred_max_cross)
                .maybe_max(padding_border_sum);

            // A cross size that is a sizing keyword (min-content, max-content, fit-content,
            // fit-content(...)) determines the available space constraint the item is measured under.
            // The `stretch` keyword is not resolved here: it stretches to the flex line, which is
            // handled in `determine_used_cross_size`
            let cross_style = child.size_style.cross(constants.dir);
            let child_available_cross = if cross_style.into_raw().is_sizing_keyword() {
                let cross_stretch_size = constants
                    .node_inner_size
                    .cross(constants.dir)
                    .map(|val| constants.divided_cross_space(val))
                    .maybe_sub(child.margin.cross_axis_sum(constants.dir))
                    .maybe_max(0.0);
                match resolve_sizing_keyword(
                    cross_style,
                    cross_stretch_size,
                    constants.node_inner_size.cross(constants.dir),
                    |val, basis| tree.calc(val, basis),
                ) {
                    Some(SizingKeywordResolution::Measure(available)) => available,
                    _ => child_available_cross,
                }
            } else {
                child_available_cross
            };

            tree.compute_child_layout(
                child.node,
                LayoutInput {
                    run_mode: RunMode::ComputeSize,
                    sizing_mode: SizingMode::ContentSize,
                    axis: constants.dir.cross_axis().into(),
                    known_dimensions: Size {
                        width: if constants.is_row {
                            child.target_size.width.into()
                        } else {
                            child_cross
                        },
                        height: if constants.is_row {
                            child_cross
                        } else {
                            child.target_size.height.into()
                        },
                    },
                    known_dimensions_are_definite: item_known_dimension_definiteness(
                        constants, child,
                    ),
                    parent_size: constants.node_inner_size,
                    available_space: Size {
                        width: if constants.is_row {
                            child_available_main
                        } else {
                            child_available_cross
                        },
                        height: if constants.is_row {
                            child_available_cross
                        } else {
                            child_available_main
                        },
                    },
                    vertical_margins_are_collapsible: Line::FALSE,
                },
            )
            .size
            .get_abs(constants.dir.cross_axis())
            .maybe_clamp(transferred_min_cross, transferred_max_cross)
            .max(padding_border_sum)
        });
        let child_outer_cross = child_inner_cross + child.margin.cross_axis_sum(constants.dir);

        child
            .hypothetical_inner_size
            .set_cross(constants.dir, child_inner_cross);
        child
            .hypothetical_outer_size
            .set_cross(constants.dir, child_outer_cross);
    }
}

/// Calculate the base lines of the children.
#[cold]
#[inline(never)]
fn calculate_children_base_lines(
    tree: &mut impl LayoutFlexboxContainer,
    node_size: Size<Option<f32>>,
    available_space: Size<AvailableSpace>,
    flex_lines: &mut [FlexLine],
    constants: &AlgoConstants,
) {
    // Only compute baselines for flex rows because we only support baseline alignment in the cross axis
    // where that axis is also the inline axis
    // TODO: this may need revisiting if/when we support vertical writing modes
    if !constants.is_row {
        return;
    }

    for line in flex_lines {
        // If a flex line has one or zero items participating in baseline alignment then baseline alignment is a no-op so we skip
        let line_baseline_child_count = line
            .items
            .iter()
            .filter(|child| child.participates_in_baseline_alignment(constants.dir))
            .count();
        if line_baseline_child_count <= 1 {
            continue;
        }

        for child in line.items.iter_mut() {
            // Only calculate baselines for children participating in baseline alignment
            if !child.participates_in_baseline_alignment(constants.dir) {
                continue;
            }

            let measured_size_and_baselines = tree.compute_child_layout(
                child.node,
                LayoutInput {
                    run_mode: RunMode::PerformLayout,
                    sizing_mode: SizingMode::ContentSize,
                    axis: RequestedAxis::Both,
                    known_dimensions: Size {
                        width: if constants.is_row {
                            child.target_size.width.into()
                        } else {
                            child.hypothetical_inner_size.width.into()
                        },
                        height: if constants.is_row {
                            child.hypothetical_inner_size.height.into()
                        } else {
                            child.target_size.height.into()
                        },
                    },
                    known_dimensions_are_definite: item_known_dimension_definiteness(
                        constants, child,
                    ),
                    parent_size: constants.node_inner_size,
                    // The available space passed to the child excludes the child's margins
                    available_space: Size {
                        width: if constants.is_row {
                            constants.container_size.width.into()
                        } else {
                            available_space.width.maybe_set(node_size.width)
                        },
                        height: if constants.is_row {
                            available_space.height.maybe_set(node_size.height)
                        } else {
                            constants.container_size.height.into()
                        },
                    }
                    .maybe_sub(child.margin.sum_axes())
                    .maybe_max(Size::ZERO),
                    vertical_margins_are_collapsible: Line::FALSE,
                },
            );

            let height = measured_size_and_baselines.size.height;
            let baseline = child_first_baseline(
                measured_size_and_baselines.baselines.first,
                height,
                child.overflow.y,
            )
            .unwrap_or(height);

            child.baseline = baseline + child.margin.top;
        }
    }
}

/// Calculate the cross size of each flex line.
///
/// # [9.4. Cross Size Determination](https://www.w3.org/TR/css-flexbox-1/#cross-sizing)
///
/// - [**Calculate the cross size of each flex line**](https://www.w3.org/TR/css-flexbox-1/#algo-cross-line).
#[inline]
fn calculate_cross_size(
    flex_lines: &mut [FlexLine],
    node_size: Size<Option<f32>>,
    constants: &AlgoConstants,
    any_baseline: bool,
) {
    // If the flex container is single-line and has a definite cross size,
    // the cross size of the flex line is the flex container’s inner cross size.
    if !constants.is_wrap && node_size.cross(constants.dir).is_some() {
        let cross_axis_padding_border = constants.content_box_inset.cross_axis_sum(constants.dir);
        let cross_min_size = constants.min_size.cross(constants.dir);
        let cross_max_size = constants.max_size.cross(constants.dir);
        flex_lines[0].cross_size = node_size
            .cross(constants.dir)
            .maybe_clamp(cross_min_size, cross_max_size)
            .maybe_sub(cross_axis_padding_border)
            .maybe_max(0.0)
            .unwrap_or(0.0);
    } else {
        for line in flex_lines.iter_mut() {
            let has_baseline = constants.is_row
                && any_baseline
                && line
                    .items
                    .iter()
                    .any(|child| child.participates_in_baseline_alignment(constants.dir));
            if has_baseline {
                let max_baseline: f32 = line
                    .items
                    .iter()
                    .map(|child| child.baseline)
                    .fold(0.0, |acc, x| acc.max(x));
                line.cross_size = line
                    .items
                    .iter()
                    .map(|child| {
                        if child.participates_in_baseline_alignment(constants.dir) {
                            max_baseline - child.baseline
                                + child.hypothetical_outer_size.cross(constants.dir)
                        } else {
                            child.hypothetical_outer_size.cross(constants.dir)
                        }
                    })
                    .fold(0.0, |acc, x| acc.max(x));
            } else {
                line.cross_size = line
                    .items
                    .iter()
                    .map(|child| child.hypothetical_outer_size.cross(constants.dir))
                    .fold(0.0, |acc, x| acc.max(x));
            }
        }

        // If the flex container is single-line, then clamp the line’s cross-size to be within the container’s computed min and max cross sizes.
        // Note that if CSS 2.1’s definition of min/max-width/height applied more generally, this behavior would fall out automatically.
        if !constants.is_wrap {
            let cross_axis_padding_border =
                constants.content_box_inset.cross_axis_sum(constants.dir);
            let cross_min_size = constants.min_size.cross(constants.dir);
            let cross_max_size = constants.max_size.cross(constants.dir);
            flex_lines[0].cross_size = flex_lines[0].cross_size.maybe_clamp(
                cross_min_size.maybe_sub(cross_axis_padding_border),
                cross_max_size.maybe_sub(cross_axis_padding_border),
            );
        }
    }
}

/// Handle 'align-content: stretch'.
///
/// # [9.4. Cross Size Determination](https://www.w3.org/TR/css-flexbox-1/#cross-sizing)
///
/// - [**Handle 'align-content: stretch'**](https://www.w3.org/TR/css-flexbox-1/#algo-line-stretch). If the flex container has a definite cross size, align-content is stretch,
///   and the sum of the flex lines' cross sizes is less than the flex container’s inner cross size,
///   increase the cross size of each flex line by equal amounts such that the sum of their cross sizes exactly equals the flex container’s inner cross size.
#[inline]
fn handle_align_content_stretch(
    flex_lines: &mut [FlexLine],
    node_size: Size<Option<f32>>,
    constants: &AlgoConstants,
) {
    if constants.align_content == AlignContent::STRETCH {
        let cross_axis_padding_border = constants.content_box_inset.cross_axis_sum(constants.dir);
        let cross_min_size = constants.min_size.cross(constants.dir);
        let cross_max_size = constants.max_size.cross(constants.dir);
        let container_min_inner_cross = node_size
            .cross(constants.dir)
            .or(cross_min_size)
            .maybe_clamp(cross_min_size, cross_max_size)
            .maybe_sub(cross_axis_padding_border)
            .maybe_max(0.0)
            .unwrap_or(0.0);

        let total_cross_axis_gap =
            sum_axis_gaps(constants.gap.cross(constants.dir), flex_lines.len());
        let lines_total_cross: f32 =
            flex_lines.iter().map(|line| line.cross_size).sum::<f32>() + total_cross_axis_gap;

        if lines_total_cross < container_min_inner_cross {
            let remaining = container_min_inner_cross - lines_total_cross;
            let addition = remaining / flex_lines.len() as f32;
            flex_lines
                .iter_mut()
                .for_each(|line| line.cross_size += addition);
        }
    }
}

/// Determine the used cross size of each flex item.
///
/// # [9.4. Cross Size Determination](https://www.w3.org/TR/css-flexbox-1/#cross-sizing)
///
/// - [**Determine the used cross size of each flex item**](https://www.w3.org/TR/css-flexbox-1/#algo-stretch). If a flex item has align-self: stretch, its computed cross size property is auto,
///   and neither of its cross-axis margins are auto, the used outer cross size is the used cross size of its flex line, clamped according to the item’s used min and max cross sizes.
///   Otherwise, the used cross size is the item’s hypothetical cross size.
///
///   If the flex item has align-self: stretch, redo layout for its contents, treating this used size as its definite cross size so that percentage-sized children can be resolved.
///
///   **Note that this step does not affect the main size of the flex item, even if it has an intrinsic aspect ratio**.
#[inline]
fn determine_used_cross_size(
    _tree: &impl LayoutFlexboxContainer,
    flex_lines: &mut [FlexLine],
    constants: &AlgoConstants,
) {
    for line in flex_lines {
        let line_cross_size = line.cross_size;

        for child in line.items.iter_mut() {
            // A cross size of `stretch` stretches to the flex line like align-self: stretch
            // (but regardless of the alignment style). `child.max_size.cross(dir)` was already
            // resolved against `constants.node_inner_size.cross(dir)` without aspect-ratio transfer.
            child.target_size.set_cross(
                constants.dir,
                if child.is_stretched(constants.dir) {
                    (line_cross_size - child.margin.cross_axis_sum(constants.dir))
                        .max(0.0)
                        .maybe_clamp(
                            child.min_size.cross(constants.dir),
                            child.max_size.cross(constants.dir),
                        )
                } else {
                    child.hypothetical_inner_size.cross(constants.dir)
                },
            );

            child.outer_target_size.set_cross(
                constants.dir,
                child.target_size.cross(constants.dir) + child.margin.cross_axis_sum(constants.dir),
            );
        }
    }
}

/// Distribute any remaining free space.
///
/// # [9.5. Main-Axis Alignment](https://www.w3.org/TR/css-flexbox-1/#main-alignment)
///
/// - [**Distribute any remaining free space**](https://www.w3.org/TR/css-flexbox-1/#algo-main-align). For each flex line:
///
///   1. If the remaining free space is positive and at least one main-axis margin on this line is `auto`, distribute the free space equally among these margins.
///      Otherwise, set all `auto` margins to zero.
///
///   2. Align the items along the main-axis per `justify-content`.
#[inline]
fn distribute_remaining_free_space(
    flex_lines: &mut [FlexLine],
    constants: &AlgoConstants,
    any_auto_main_margin: bool,
) {
    let layout_reverse = constants.dir.is_reverse();
    let gap = constants.gap.main(constants.dir);
    if !any_auto_main_margin
        && !layout_reverse
        && matches!(
            constants.justify_content.keyword,
            AlignContentKeyword::Start
                | AlignContentKeyword::FlexStart
                | AlignContentKeyword::Stretch
                | AlignContentKeyword::Normal
        )
    {
        if gap != 0.0 {
            for line in flex_lines {
                if let Some((_, rest)) = line.items.split_first_mut() {
                    for child in rest {
                        child.offset_main = gap;
                    }
                }
            }
        }
        return;
    }

    for line in flex_lines {
        let total_main_axis_gap = sum_axis_gaps(gap, line.items.len());
        let mut items_main_sum = 0.0f32;
        let mut num_auto_margins = 0;

        if any_auto_main_margin {
            for child in line.items.iter() {
                items_main_sum += child.outer_target_size.main(constants.dir);
                if child.margin_is_auto.main_start(constants.dir) {
                    num_auto_margins += 1;
                }
                if child.margin_is_auto.main_end(constants.dir) {
                    num_auto_margins += 1;
                }
            }
        } else {
            for child in line.items.iter() {
                items_main_sum += child.outer_target_size.main(constants.dir);
            }
        }
        let mut free_space = constants.inner_container_size.main(constants.dir)
            - (total_main_axis_gap + items_main_sum);

        if free_space > 0.0 && num_auto_margins > 0 {
            let margin = free_space / num_auto_margins as f32;

            for child in line.items.iter_mut() {
                if child.margin_is_auto.main_start(constants.dir) {
                    if constants.is_row {
                        child.margin.left = margin;
                    } else {
                        child.margin.top = margin;
                    }
                }
                if child.margin_is_auto.main_end(constants.dir) {
                    if constants.is_row {
                        child.margin.right = margin;
                    } else {
                        child.margin.bottom = margin;
                    }
                }
            }

            // The auto margins have absorbed all of the free space, leaving none for `justify-content`
            free_space = 0.0;
        }

        let num_items = line.items.len();
        let justify_content_mode =
            apply_alignment_fallback(free_space, num_items, constants.justify_content);

        let justify_item = |(i, child): (usize, &mut FlexItem)| {
            child.offset_main = compute_alignment_offset(
                free_space,
                num_items,
                gap,
                justify_content_mode,
                layout_reverse,
                i == 0,
            );
        };

        if layout_reverse {
            line.items
                .iter_mut()
                .rev()
                .enumerate()
                .for_each(justify_item);
        } else {
            line.items.iter_mut().enumerate().for_each(justify_item);
        }
    }
}

/// Resolve cross-axis `auto` margins.
///
/// # [9.6. Cross-Axis Alignment](https://www.w3.org/TR/css-flexbox-1/#cross-alignment)
///
/// - [**Resolve cross-axis `auto` margins**](https://www.w3.org/TR/css-flexbox-1/#algo-cross-margins).
///   If a flex item has auto cross-axis margins:
///
///   - If its outer cross size (treating those auto margins as zero) is less than the cross size of its flex line,
///     distribute the difference in those sizes equally to the auto margins.
///
///   - Otherwise, if the block-start or inline-start margin (whichever is in the cross axis) is auto, set it to zero.
///     Set the opposite margin so that the outer cross size of the item equals the cross size of its flex line.
#[inline]
fn resolve_cross_axis_auto_margins(
    flex_lines: &mut [FlexLine],
    constants: &AlgoConstants,
    any_baseline: bool,
) {
    for line in flex_lines {
        let line_cross_size = line.cross_size;
        let (max_baseline, max_baseline_to_bottom_distance) = if constants.is_row
            && any_baseline
            && line
                .items
                .iter()
                .any(|child| child.participates_in_baseline_alignment(constants.dir))
        {
            let mut mb = 0.0f32;
            let mut mb_dist = 0.0f32;
            for child in line.items.iter() {
                mb = mb.max(child.baseline);
                if child.participates_in_baseline_alignment(constants.dir) {
                    mb_dist = mb_dist.max(child.outer_target_size.cross(constants.dir) - child.baseline);
                }
            }
            (mb, mb_dist)
        } else {
            (0.0, 0.0)
        };

        for child in line.items.iter_mut() {
            let free_space = line_cross_size - child.outer_target_size.cross(constants.dir);

            if child.margin_is_auto.cross_start(constants.dir)
                && child.margin_is_auto.cross_end(constants.dir)
            {
                if constants.is_row {
                    child.margin.top = free_space / 2.0;
                    child.margin.bottom = free_space / 2.0;
                } else {
                    child.margin.left = free_space / 2.0;
                    child.margin.right = free_space / 2.0;
                }
            } else if child.margin_is_auto.cross_start(constants.dir) {
                if constants.is_row {
                    child.margin.top = free_space;
                } else {
                    child.margin.left = free_space;
                }
            } else if child.margin_is_auto.cross_end(constants.dir) {
                if constants.is_row {
                    child.margin.bottom = free_space;
                } else {
                    child.margin.right = free_space;
                }
            } else {
                // 14. Align all flex items along the cross-axis.
                child.offset_cross = align_flex_items_along_cross_axis(
                    child,
                    free_space,
                    max_baseline,
                    max_baseline_to_bottom_distance,
                    constants,
                );
            }
        }
    }
}

/// Align all flex items along the cross-axis.
///
/// # [9.6. Cross-Axis Alignment](https://www.w3.org/TR/css-flexbox-1/#cross-alignment)
///
/// - [**Align all flex items along the cross-axis**](https://www.w3.org/TR/css-flexbox-1/#algo-cross-align) per `align-self`,
///   if neither of the item's cross-axis margins are `auto`.
#[inline]
fn align_flex_items_along_cross_axis(
    child: &FlexItem,
    free_space: f32,
    max_baseline: f32,
    max_baseline_to_bottom_distance: f32,
    constants: &AlgoConstants,
) -> f32 {
    let cross_axis_should_reverse =
        constants.is_column && matches!(constants.layout_direction, Direction::Rtl);

    // If align-self uses a "safe" overflow-position keyword and the item would overflow its
    // line cross size, fall back to logical Start to avoid data loss. See CSS Box Alignment 3
    // §4.3 <https://www.w3.org/TR/css-align-3/#overflow-values>. Otherwise, drop the safety
    // field so the match below operates on a bare keyword and stays exhaustive.
    let align_keyword = if child.align_self.is_safe() && free_space < 0.0 {
        AlignItemsKeyword::Start
    } else {
        child.align_self.keyword
    };

    match align_keyword {
        AlignItemsKeyword::Start => {
            if cross_axis_should_reverse {
                free_space
            } else {
                0.0
            }
        }
        AlignItemsKeyword::FlexStart => {
            if constants.is_wrap_reverse ^ cross_axis_should_reverse {
                free_space
            } else {
                0.0
            }
        }
        AlignItemsKeyword::End => {
            if cross_axis_should_reverse {
                0.0
            } else {
                free_space
            }
        }
        AlignItemsKeyword::FlexEnd => {
            if constants.is_wrap_reverse ^ cross_axis_should_reverse {
                0.0
            } else {
                free_space
            }
        }
        AlignItemsKeyword::Center => free_space / 2.0,
        AlignItemsKeyword::Baseline => {
            if constants.is_row {
                if constants.is_wrap_reverse {
                    // In a wrap-reverse container the cross axis is flipped, so the baseline-aligned
                    // group of items is aligned to the cross-start edge, which is the bottom of the line.
                    let line_cross_size = free_space + child.outer_target_size.cross(constants.dir);
                    line_cross_size - max_baseline_to_bottom_distance - child.baseline
                } else {
                    max_baseline - child.baseline
                }
            } else {
                // Until we support vertical writing modes, baseline alignment only makes sense if
                // the constants.direction is row, so we treat it as flex-start alignment in columns.
                let baseline_column_should_reverse =
                    cross_axis_should_reverse && !constants.is_wrap;
                if constants.is_wrap_reverse ^ baseline_column_should_reverse {
                    free_space
                } else {
                    0.0
                }
            }
        }
        AlignItemsKeyword::Stretch => {
            if constants.is_wrap_reverse ^ cross_axis_should_reverse {
                free_space
            } else {
                0.0
            }
        }
        // Normal is resolved to Stretch, and SelfStart/SelfEnd are resolved to Start/End
        // against the item's own direction when flex items are generated.
        AlignItemsKeyword::Normal | AlignItemsKeyword::SelfStart | AlignItemsKeyword::SelfEnd => {
            unreachable!()
        }
    }
}

/// Determine the flex container’s used cross size.
///
/// # [9.6. Cross-Axis Alignment](https://www.w3.org/TR/css-flexbox-1/#cross-alignment)
///
/// - [**Determine the flex container’s used cross size**](https://www.w3.org/TR/css-flexbox-1/#algo-cross-container):
///
///     - If the cross size property is a definite size, use that, clamped by the used min and max cross sizes of the flex container.
///
///     - Otherwise, use the sum of the flex lines' cross sizes, clamped by the used min and max cross sizes of the flex container.
#[inline]
#[must_use]
fn determine_container_cross_size(
    flex_lines: &[FlexLine],
    node_size: Size<Option<f32>>,
    constants: &mut AlgoConstants,
) -> f32 {
    let total_cross_axis_gap = sum_axis_gaps(constants.gap.cross(constants.dir), flex_lines.len());
    let total_line_cross_size: f32 = flex_lines.iter().map(|line| line.cross_size).sum::<f32>();

    let padding_border_sum = constants.content_box_inset.cross_axis_sum(constants.dir);
    let cross_scrollbar_gutter = constants.scrollbar_gutter.cross(constants.dir);
    let min_cross_size = constants.min_size.cross(constants.dir);
    let max_cross_size = constants.max_size.cross(constants.dir);
    let outer_container_size = node_size
        .cross(constants.dir)
        .unwrap_or(total_line_cross_size + total_cross_axis_gap + padding_border_sum)
        .maybe_clamp(min_cross_size, max_cross_size)
        .max(padding_border_sum - cross_scrollbar_gutter);
    let inner_container_size = f32_max(outer_container_size - padding_border_sum, 0.0);

    constants
        .container_size
        .set_cross(constants.dir, outer_container_size);
    constants
        .inner_container_size
        .set_cross(constants.dir, inner_container_size);

    total_line_cross_size
}

/// Align all flex lines per `align-content`.
///
/// # [9.6. Cross-Axis Alignment](https://www.w3.org/TR/css-flexbox-1/#cross-alignment)
///
/// - [**Align all flex lines**](https://www.w3.org/TR/css-flexbox-1/#algo-line-align) per `align-content`.
#[inline]
fn align_flex_lines_per_align_content(
    flex_lines: &mut [FlexLine],
    constants: &AlgoConstants,
    total_cross_size: f32,
) {
    let num_lines = flex_lines.len();
    let gap = constants.gap.cross(constants.dir);
    if !constants.is_wrap_reverse
        && matches!(
            constants.align_content.keyword,
            AlignContentKeyword::Start
                | AlignContentKeyword::FlexStart
                | AlignContentKeyword::Stretch
                | AlignContentKeyword::Normal
        )
    {
        if gap != 0.0 {
            if let Some((_, rest)) = flex_lines.split_first_mut() {
                for line in rest {
                    line.offset_cross = gap;
                }
            }
        }
        return;
    }
    let total_cross_axis_gap = sum_axis_gaps(gap, num_lines);
    let free_space = constants.inner_container_size.cross(constants.dir)
        - total_cross_size
        - total_cross_axis_gap;

    let align_content_mode =
        apply_alignment_fallback(free_space, num_lines, constants.align_content);

    let align_line = |(i, line): (usize, &mut FlexLine)| {
        line.offset_cross = compute_alignment_offset(
            free_space,
            num_lines,
            gap,
            align_content_mode,
            constants.is_wrap_reverse,
            i == 0,
        );
    };

    if constants.is_wrap_reverse {
        flex_lines.iter_mut().rev().enumerate().for_each(align_line);
    } else {
        flex_lines.iter_mut().enumerate().for_each(align_line);
    }
}

/// Calculates the layout for a flex-item
#[allow(clippy::too_many_arguments)]
fn calculate_flex_item(
    tree: &mut impl LayoutFlexboxContainer,
    item: &mut FlexItem,
    total_offset_main: &mut f32,
    total_offset_cross: f32,
    line_offset_cross: f32,
    candidates: &mut OofCandidates,
    direct_oof_append: bool,
    item_oofs: &mut Vec<(u32, OofCandidates)>,
    #[cfg(feature = "content_size")] total_overflow_rect: &mut Rect<f32>,
    #[cfg(feature = "content_size")] overflow_container: &ScrollableOverflowContainer,
    constants: &AlgoConstants,
) {
    let container_size = constants.container_size;
    let node_inner_size = constants.node_inner_size;
    let direction = constants.dir;
    let layout_direction = constants.layout_direction;
    let item_known_dimension_definiteness = item_known_dimension_definiteness(constants, item);
    let mut layout_output = tree.compute_child_layout(
        item.node,
        LayoutInput {
            run_mode: RunMode::PerformLayout,
            sizing_mode: SizingMode::ContentSize,
            axis: RequestedAxis::Both,
            known_dimensions: item.target_size.map(|s| s.into()),
            known_dimensions_are_definite: item_known_dimension_definiteness,
            parent_size: node_inner_size,
            // The available space passed to the child excludes the child's margins
            available_space: (container_size - item.margin.sum_axes()).map(|s| s.max(0.0).into()),
            vertical_margins_are_collapsible: Line::FALSE,
        },
    );
    let LayoutOutput {
        size,
        #[cfg(feature = "content_size")]
        scrollable_overflow_rect,
        ..
    } = layout_output;

    let is_rtl_row = direction.is_row() && layout_direction.is_rtl();
    let is_rtl_column = direction.is_column() && layout_direction.is_rtl();
    let main_relative_inset = item.relative_inset.main(direction);
    let cross_relative_inset = item.relative_inset.cross(direction);
    let effective_line_offset_cross = if is_rtl_column {
        0.0
    } else {
        line_offset_cross
    };

    let offset_main = if is_rtl_row {
        *total_offset_main
            - item.offset_main
            - item.margin.main_end(direction)
            - main_relative_inset
            - size.width
    } else {
        *total_offset_main
            + item.offset_main
            + item.margin.main_start(direction)
            + main_relative_inset
    };

    let offset_cross = total_offset_cross
        + item.offset_cross
        + effective_line_offset_cross
        + item.margin.cross_start(direction)
        + cross_relative_inset;

    let inner_baseline =
        child_first_baseline(layout_output.baselines.first, size.height, item.overflow.y)
            .unwrap_or(size.height);
    if direction.is_row() {
        let baseline_offset_cross = total_offset_cross
            + item.offset_cross
            + effective_line_offset_cross
            + item.margin.cross_start(direction);
        item.baseline = baseline_offset_cross + inner_baseline;
    } else {
        let baseline_offset_main =
            *total_offset_main + item.offset_main + item.margin.main_start(direction);
        item.baseline = baseline_offset_main + inner_baseline;
    }

    let location = if direction.is_row() {
        Point {
            x: offset_main,
            y: offset_cross,
        }
    } else {
        Point {
            x: offset_cross,
            y: offset_main,
        }
    };
    let scrollbar_size = Size {
        width: if item.overflow.y == Overflow::Scroll {
            item.scrollbar_width
        } else {
            0.0
        },
        height: if item.overflow.x == Overflow::Scroll {
            item.scrollbar_width
        } else {
            0.0
        },
    };

    tree.set_unrounded_layout(
        item.node,
        &Layout {
            order: item.order,
            size,
            #[cfg(feature = "content_size")]
            scrollable_overflow_rect,
            scrollbar_size,
            location,
            padding: item.padding,
            border: item.border,
            margin: item.margin,
        },
    );

    // Keep out-of-flow candidates from the item's subtree, translating anchors from
    // item-relative to container-relative coordinates
    let mut item_oof = layout_output.oof_candidates.take();
    if !item_oof.is_empty() {
        item_oof.translate(location);
        if direct_oof_append {
            candidates.append(&mut item_oof);
        } else {
            item_oofs.push((item.order, item_oof));
        }
    }

    if is_rtl_row {
        *total_offset_main -=
            item.offset_main + item.margin.main_axis_sum(direction) + size.main(direction);
    } else {
        *total_offset_main +=
            item.offset_main + item.margin.main_axis_sum(direction) + size.main(direction);
    }

    #[cfg(feature = "content_size")]
    {
        let contribution_location = Point {
            x: location.x - constants.padding_box_inset.left,
            y: location.y - constants.padding_box_inset.top,
        };
        let contribution = compute_scrollable_overflow_contribution(
            contribution_location,
            size,
            scrollable_overflow_rect.rect(),
            item.border,
            item.overflow,
            item.contain,
            overflow_container,
            item.margin,
        );
        *total_overflow_rect = total_overflow_rect.union(contribution);
    }
}

/// Calculates the layout line
#[allow(clippy::too_many_arguments)]
fn calculate_layout_line(
    tree: &mut impl LayoutFlexboxContainer,
    line: &mut FlexLine,
    total_offset_cross: &mut f32,
    candidates: &mut OofCandidates,
    direct_oof_append: bool,
    item_oofs: &mut Vec<(u32, OofCandidates)>,
    #[cfg(feature = "content_size")] overflow_rect: &mut Rect<f32>,
    #[cfg(feature = "content_size")] overflow_container: &ScrollableOverflowContainer,
    constants: &AlgoConstants,
) {
    let container_size = constants.container_size;
    let padding_border = constants.content_box_inset;
    let direction = constants.dir;
    let layout_direction = constants.layout_direction;
    let mut total_offset_main = if layout_direction.is_rtl() && direction.is_row() {
        container_size.width - padding_border.main_end(direction)
    } else {
        padding_border.main_start(direction)
    };
    let line_offset_cross = line.offset_cross;

    let is_rtl_column = layout_direction.is_rtl() && direction.is_column();
    if is_rtl_column {
        *total_offset_cross -= line_offset_cross + line.cross_size;
    }

    if direction.is_reverse() {
        for item in line.items.iter_mut().rev() {
            calculate_flex_item(
                tree,
                item,
                &mut total_offset_main,
                *total_offset_cross,
                line_offset_cross,
                candidates,
                direct_oof_append,
                item_oofs,
                #[cfg(feature = "content_size")]
                overflow_rect,
                #[cfg(feature = "content_size")]
                overflow_container,
                constants,
            );
        }
    } else {
        for item in line.items.iter_mut() {
            calculate_flex_item(
                tree,
                item,
                &mut total_offset_main,
                *total_offset_cross,
                line_offset_cross,
                candidates,
                direct_oof_append,
                item_oofs,
                #[cfg(feature = "content_size")]
                overflow_rect,
                #[cfg(feature = "content_size")]
                overflow_container,
                constants,
            );
        }
    }

    if !is_rtl_column {
        *total_offset_cross += line_offset_cross + line.cross_size;
    }
}

/// Do a final layout pass and collect the resulting layouts.
#[inline]
fn final_layout_pass(
    tree: &mut impl LayoutFlexboxContainer,
    flex_lines: &mut [FlexLine],
    constants: &AlgoConstants,
    candidates: &mut OofCandidates,
    direct_oof_append: bool,
    item_oofs: &mut Vec<(u32, OofCandidates)>,
) -> Rect<f32> {
    #[cfg(feature = "content_size")]
    let overflow_container = ScrollableOverflowContainer {
        parent_is_scroll_container: constants.is_scroll_container,
        parent_size: constants.container_size
            - constants.border.sum_axes()
            - Size {
                width: constants.scrollbar_gutter.x,
                height: constants.scrollbar_gutter.y,
            },
        reversed: constants.scroll_origin_reversed(),
        padding: constants.padding,
    };
    let mut total_offset_cross = if constants.is_column && constants.layout_direction.is_rtl() {
        constants.container_size.width - constants.content_box_inset.cross_end(constants.dir)
    } else {
        constants.content_box_inset.cross_start(constants.dir)
    };

    #[cfg_attr(not(feature = "content_size"), allow(unused_mut))]
    let mut overflow_rect = Rect::ZERO;

    if constants.is_wrap_reverse {
        for line in flex_lines.iter_mut().rev() {
            calculate_layout_line(
                tree,
                line,
                &mut total_offset_cross,
                candidates,
                direct_oof_append,
                item_oofs,
                #[cfg(feature = "content_size")]
                &mut overflow_rect,
                #[cfg(feature = "content_size")]
                &overflow_container,
                constants,
            );
        }
    } else {
        for line in flex_lines.iter_mut() {
            calculate_layout_line(
                tree,
                line,
                &mut total_offset_cross,
                candidates,
                direct_oof_append,
                item_oofs,
                #[cfg(feature = "content_size")]
                &mut overflow_rect,
                #[cfg(feature = "content_size")]
                &overflow_container,
                constants,
            );
        }
    }

    #[cfg(feature = "content_size")]
    if constants.layout_direction.is_rtl() {
        let client_width = (constants.container_size.width
            - constants.border.horizontal_axis_sum()
            - constants.scrollbar_gutter.x)
            .max(0.0);
        overflow_rect = overflow_rect.union(Rect {
            right: client_width,
            ..Rect::ZERO
        });
    }

    #[cfg(feature = "content_size")]
    if constants.is_scroll_container {
        let client_width = (constants.container_size.width
            - constants.border.horizontal_axis_sum()
            - constants.scrollbar_gutter.x)
            .max(0.0);
        overflow_rect = overflow_rect.union(Rect {
            left: if constants.layout_direction.is_rtl() {
                (client_width
                    - (constants.content_box_inset.left
                        - constants.border.left
                        - constants.scrollbar_gutter.x))
                    .min(0.0)
            } else {
                0.0
            },
            right: if constants.layout_direction.is_rtl() {
                client_width
            } else {
                constants.content_box_inset.right
                    - constants.border.right
                    - constants.scrollbar_gutter.x
            },
            top: 0.0,
            bottom: constants.content_box_inset.bottom
                - constants.border.bottom
                - constants.scrollbar_gutter.y,
        });
    }
    overflow_rect
}

/// Collect out-of-flow candidates in document order: direct out-of-flow children (computing their
/// static positions per the flexbox alignment rules) interleaved with the candidates bubbled out
/// of each in-flow item's subtree. Final sizing and positioning happens in the shared
/// out-of-flow positioning pass at the containing block.
#[cold]
#[inline(never)]
fn collect_oof_candidates(
    tree: &mut impl LayoutFlexboxContainer,
    node: NodeId,
    constants: &AlgoConstants,
    item_oofs: &mut [(u32, OofCandidates)],
    candidates: &mut OofCandidates,
) {
    let mut items = item_oofs.iter_mut().peekable();

    let dir = constants.dir;
    let container_size = constants.container_size;
    let content_box_inset = constants.content_box_inset;

    let main_axis_is_horizontal = constants.is_row;
    let cross_axis_is_horizontal = !constants.is_row;
    let main_is_rtl = main_axis_is_horizontal && constants.layout_direction.is_rtl();
    let cross_is_rtl = cross_axis_is_horizontal && constants.layout_direction.is_rtl();
    let main_axis_flex_start_reversed = dir.is_reverse() ^ main_is_rtl;
    let cross_axis_flex_start_reversed = constants.is_wrap_reverse ^ cross_is_rtl;

    // The static-position area in each axis is the container's content box
    let main_area = Line {
        start: content_box_inset.main_start(dir),
        end: container_size.main(dir) - content_box_inset.main_end(dir),
    };
    let cross_area = Line {
        start: content_box_inset.cross_start(dir),
        end: container_size.cross(dir) - content_box_inset.cross_end(dir),
    };

    for order in 0..tree.child_count(node) {
        let child = tree.get_child_id(node, order);
        let child_style = tree.get_flexbox_child_style(child);
        let position = child_style.position();

        if child_style.box_generation_mode() == BoxGenerationMode::None {
            continue;
        }
        // In-flow item: merge the candidates bubbled out of its subtree
        if !position.is_out_of_flow() {
            drop(child_style);
            if let Some((_, item_oof)) = items.next_if(|(ord, _)| *ord == order as u32) {
                candidates.append(item_oof);
            }
            continue;
        }

        let align_self =
            resolve_normal_alignment(child_style.align_self().unwrap_or(constants.align_items))
                .resolve_self_relative(
                    child_style.direction(),
                    constants.layout_direction,
                    constants.is_column,
                );
        drop(child_style);

        // Main-axis static position (justify-content).
        //
        // Stretch is an invalid value for justify_content in the flexbox algorithm, so we
        // treat it as if it wasn't set (and thus we default to FlexStart behaviour).
        // Normal has already been resolved to FlexStart.
        //
        // The `safe` overflow-position keyword is intentionally NOT applied here, even when
        // the abs-positioned item would overflow the main axis: Chrome does not apply safe
        // fallback to `justify-content` on absolutely-positioned flex items (only the
        // cross-axis `align-self` does so). Matching the layout authority over a strict
        // spec read keeps gentest fixtures green; reconsider if Chromium changes behavior.
        //
        // `start`/`end` are writing-mode relative (they flip for RTL but not for
        // reversed flex-directions), whereas `flex-start`/`flex-end` and the
        // distributed keywords' fallbacks are flex-relative.
        let main_keyword = constants.justify_content.keyword();
        let main_start_position = match main_keyword {
            AlignContentKeyword::Start => !main_is_rtl,
            AlignContentKeyword::End => main_is_rtl,
            _ => true,
        };
        let main_edge = match (main_keyword, main_axis_flex_start_reversed) {
            (AlignContentKeyword::SpaceBetween, false)
            | (AlignContentKeyword::Normal | AlignContentKeyword::Stretch, false)
            | (AlignContentKeyword::FlexStart, false)
            | (AlignContentKeyword::FlexEnd, true) => AxisStaticEdge::Start,
            (AlignContentKeyword::Start | AlignContentKeyword::End, _) => {
                if main_start_position {
                    AxisStaticEdge::Start
                } else {
                    AxisStaticEdge::End
                }
            }
            (AlignContentKeyword::FlexEnd, false)
            | (AlignContentKeyword::FlexStart, true)
            | (AlignContentKeyword::Normal | AlignContentKeyword::Stretch, true)
            | (AlignContentKeyword::SpaceBetween, true) => AxisStaticEdge::End,
            (AlignContentKeyword::SpaceEvenly, _)
            | (AlignContentKeyword::SpaceAround, _)
            | (AlignContentKeyword::Center, _) => AxisStaticEdge::Center,
        };

        // Cross-axis static position (align-self).
        //
        // `start`/`end` (and `baseline`, whose static-position fallback is `start`) are
        // writing-mode relative: they flip for RTL but not for `wrap-reverse`.
        // `flex-start`/`flex-end` and the `stretch` fallback are flex-relative.
        let cross_edge_for = |keyword: AlignItemsKeyword| {
            let start_position = match keyword {
                AlignItemsKeyword::Start | AlignItemsKeyword::Baseline => !cross_is_rtl,
                AlignItemsKeyword::End => cross_is_rtl,
                _ => true,
            };
            match (keyword, cross_axis_flex_start_reversed) {
                // Stretch alignment does not apply to absolutely positioned items
                // See "Example 3" at https://www.w3.org/TR/css-flexbox-1/#abspos-items
                // Note: Stretch should be FlexStart not Start when we support both
                (
                    AlignItemsKeyword::Start | AlignItemsKeyword::End | AlignItemsKeyword::Baseline,
                    _,
                ) => {
                    if start_position {
                        AxisStaticEdge::Start
                    } else {
                        AxisStaticEdge::End
                    }
                }
                (AlignItemsKeyword::Stretch | AlignItemsKeyword::FlexStart, false)
                | (AlignItemsKeyword::FlexEnd, true) => AxisStaticEdge::Start,
                (AlignItemsKeyword::Stretch | AlignItemsKeyword::FlexStart, true)
                | (AlignItemsKeyword::FlexEnd, false) => AxisStaticEdge::End,
                (AlignItemsKeyword::Center, _) => AxisStaticEdge::Center,
                // Normal is resolved to Stretch, and SelfStart/SelfEnd are resolved to Start/End
                // against the item's own direction where `align_self` is read above.
                (
                    AlignItemsKeyword::Normal
                    | AlignItemsKeyword::SelfStart
                    | AlignItemsKeyword::SelfEnd,
                    _,
                ) => {
                    unreachable!()
                }
            }
        };

        let cross = AxisStaticPosition {
            area: cross_area,
            align: AxisStaticAlign {
                keyword: cross_edge_for(align_self.keyword),
                safety: align_self.safety,
                fallback: cross_edge_for(resolve_self_alignment_safety(align_self, true)),
            },
        };
        let main = AxisStaticPosition {
            area: main_area,
            align: AxisStaticAlign::from_keyword(main_edge),
        };

        let static_position = if constants.is_row {
            Point { x: main, y: cross }
        } else {
            Point { x: cross, y: main }
        };
        candidates.push(OofCandidate {
            node: child,
            order: order as u32,
            position,
            static_position,
        });
    }
}

/// Lay out `display: none` direct children on the cold hidden-child path.
#[cold]
#[inline(never)]
fn layout_hidden_children(tree: &mut impl LayoutFlexboxContainer, node: NodeId) {
    debug_log!("hidden_layout");
    let len = tree.child_count(node);
    for order in 0..len {
        let child = tree.get_child_id(node, order);
        if tree.get_flexbox_child_style(child).box_generation_mode() == BoxGenerationMode::None {
            tree.set_unrounded_layout(child, &Layout::with_order(order as u32));
            tree.perform_child_layout(
                child,
                Size::NONE,
                Size::NONE,
                Size::MAX_CONTENT,
                SizingMode::ContentSize,
                Line::FALSE,
            );
        }
    }
}

/// Computes the total space taken up by gaps in an axis given:
///   - The size of each gap
///   - The number of items (children or flex-lines) between which there are gaps
#[inline(always)]
fn sum_axis_gaps(gap: f32, num_items: usize) -> f32 {
    // Gaps only exist between items, so...
    if num_items <= 1 {
        // ...if there are less than 2 items then there are no gaps
        0.0
    } else {
        // ...otherwise there are (num_items - 1) gaps
        gap * (num_items - 1) as f32
    }
}

/// Balanced line breaking for `flex-wrap: balance`.
///
/// Implements the balancing algorithm from the CSS Flexbox Level 2 draft
/// (<https://drafts.csswg.org/css-flexbox-2/#balancing>). Items are divided into exactly
/// `line_count` contiguous sequences (lines), where `line_count` is the number of lines that
/// greedy line breaking would produce (with item sizes floored at zero), raised to the minimum
/// flex line count (`flex-line-count`, clamped to the number of items), such that:
///
/// - every line holds at least one item;
/// - no line's size exceeds the container's inner main size, unless the line holds a single
///   (overflowing) item;
/// - a zero-sized item is assigned to the end of the preceding line rather than the beginning
///   of a line, unless no valid division can glue it there: because extending the preceding
///   line through the item would make it exceed the container's inner main size (which covers
///   a preceding single overflowing item), or because gluing leaves the remaining lines
///   without a valid division of the remaining items;
/// - calling the difference between a line's size and the container's inner main size the
///   line's *error*, the sum of the squared errors of all lines is minimized;
/// - ties are broken by assigning the most items to the first line, then the most items to the
///   second line, and so on.
///
/// Because every division has the same line count, total item size, and total gap size,
/// minimizing the sum of squared errors is equivalent to minimizing the sum of squared *line
/// sizes*, which is what is actually computed: it needs no target size, so an indefinite
/// (infinite) container size needs no special handling — no line overflows, and the
/// minimization equalizes the line sizes. All arithmetic uses `f64`: finite `f32` sizes
/// convert exactly, and the squares and sums involved are far from `f64`'s limits, so
/// equally-balanced divisions compare equal and are resolved by the tie-break rather than by
/// rounding noise.
///
/// The minimization is a dynamic program over (line count, first item of suffix) accelerated
/// with the divide-and-conquer optimization, running in `O(line_count * item_count *
/// log(item_count))` time; the naive `O(line_count * item_count²)` dynamic program is kept as
/// a test oracle.
#[cfg(feature = "flexbox_balance")]
mod balance {
    use crate::util::sys::{Vec, new_vec_with_capacity};

    /// Score assigned to divisions that violate the line size constraint
    const INFEASIBLE: f64 = f64::INFINITY;

    /// Convert an item size in pixels to an `f64`, flooring negative sizes at zero. (An
    /// infinite size is clamped to the largest finite `f32` so that sums stay meaningful.)
    fn to_size(value: f32) -> f64 {
        (value as f64).clamp(0.0, f32::MAX as f64)
    }

    /// Line sizing shared by the scoring and readback phases
    struct LineSizes {
        /// Per item, the prefix sum of the item sizes through it (each item also contributes
        /// one trailing gap, so the size of the line holding items `start..=end` is
        /// `sums[end].0 - sums[start - 1].0 - gap_between_items`), paired with whether the
        /// item's (floored) size is zero
        sums: Vec<(f64, bool)>,
        /// The size of the gap between adjacent items on a line
        gap_between_items: f64,
        /// The container's inner main size, which lines may not exceed (unless they hold a
        /// single item)
        limit: f64,
    }

    impl LineSizes {
        /// The total number of items
        fn item_count(&self) -> usize {
            self.sums.len()
        }

        /// Whether the item at `index` has a (floored) size of zero
        fn is_zero_item(&self, index: usize) -> bool {
            self.sums[index].1
        }

        /// The size of the line holding items `start..=end`
        fn line_size(&self, start: usize, end: usize) -> f64 {
            let start_sum = if start == 0 {
                0.0
            } else {
                self.sums[start - 1].0
            };
            self.sums[end].0 - start_sum - self.gap_between_items
        }

        /// The squared size of the line holding items `start..=end`, or [`INFEASIBLE`] for a
        /// line of more than one item exceeding the limit
        fn line_cost(&self, start: usize, end: usize) -> f64 {
            let size = self.line_size(start, end);
            if end > start && size > self.limit {
                return INFEASIBLE;
            }
            size * size
        }

        /// For every suffix of the items, the number of lines that greedy line breaking
        /// produces for it: each line collects consecutive items until the next item no longer
        /// fits, and if even the first item of a line doesn't fit, that line takes just the one
        /// (overflowing) item. (The entry for the empty suffix is zero.)
        ///
        /// This is also the *fewest* lines each suffix can validly be divided into, and a
        /// suffix can validly be divided into any number of lines from that count up to its
        /// item count: dividing at greedy line ends never violates the zero-sized-item rule
        /// (a line that can hold no more of the following items can never glue them), and
        /// from any in-range line count the same holds with line ends capped to leave one
        /// item per remaining line.
        fn suffix_greedy_line_counts(&self) -> Vec<u32> {
            let item_count = self.item_count();
            let mut counts: Vec<u32> = new_vec_with_capacity(item_count + 1);
            counts.extend(core::iter::repeat(0).take(item_count + 1));
            // The (exclusive) end of the greedy first line of the suffix, which only moves
            // down as the suffix grows leftwards since lines starting earlier are larger
            let mut line_end = item_count;
            for start in (0..item_count).rev() {
                while line_end > start + 1 && self.line_size(start, line_end - 1) > self.limit {
                    line_end -= 1;
                }
                counts[start] = 1 + counts[line_end];
            }
            counts
        }

        /// For every `start`, the largest `end` such that the line holding items `start..=end`
        /// does not exceed the limit (or `start` itself if even that one item overflows)
        fn fit_ends(&self) -> Vec<u32> {
            let item_count = self.item_count();
            let mut fit_ends: Vec<u32> = new_vec_with_capacity(item_count);
            // Lines starting later are smaller, so the fit end only moves up
            let mut fit_end = 0;
            for start in 0..item_count {
                if fit_end < start {
                    fit_end = start;
                }
                while fit_end + 1 < item_count && self.line_size(start, fit_end + 1) <= self.limit {
                    fit_end += 1;
                }
                fit_ends.push(fit_end as u32);
            }
            fit_ends
        }
    }

    /// One row of the balancing dynamic program: divisions of item suffixes into exactly
    /// `lines` lines
    struct Row<'a> {
        /// The line sizing for the items being divided
        sizes: &'a LineSizes,
        /// See [`LineSizes::fit_ends`]
        fit_ends: &'a [u32],
        /// The previous row: `prev[start]` is the minimum score of any valid division of items
        /// `start..` into exactly `lines - 1` lines ([`INFEASIBLE`] if there is none)
        prev: &'a [f64],
        /// The line ends that precede a non-zero item, in ascending order and capped to
        /// `max_end`. Line ends preceding a *zero* item are constrained by the
        /// zero-sized-item rule and handled separately: for a first line starting at `start`,
        /// the only end preceding a zero item that can be part of a valid division is
        /// `min(fit_ends[start], max_end)` — the line extended as far as the limit and the
        /// remaining lines' one-item-each budget allow. Ending earlier is forbidden by the
        /// rule (the zero item could be glued: the extended line fits and, per
        /// [`LineSizes::suffix_greedy_line_counts`], what remains after even the longest glued
        /// line divides validly into the remaining lines whenever what remains after the
        /// shorter line does, which it must for the division to be feasible at all), and
        /// ending later exceeds the limit on a line of more than one item.
        nonzero_ends: &'a [u32],
        /// The largest possible end of the first line: the remaining `lines - 1` lines need
        /// one item each
        max_end: usize,
    }

    /// Compute `cur[start]` and `opts[start]` for `start` in `start_lo..=start_hi`, where
    /// `cur[start]` is the minimum over valid ends `end` of
    /// `row.sizes.line_cost(start, end) + row.prev[end + 1]` and `opts[start]` is the largest
    /// `end` achieving that minimum. Ends preceding a non-zero item are minimized over
    /// `row.nonzero_ends[col_lo..col_hi]`; the (at most one) end preceding a zero item allowed
    /// by the zero-sized-item rule is merged in afterwards.
    ///
    /// Uses the divide-and-conquer dynamic programming optimization: over the ends preceding
    /// non-zero items, the cost function satisfies the concave quadrangle inequality (it is
    /// the square of a quantity that increases in `end` and decreases in `start`, plus a term
    /// depending on `end` alone, with infeasibility monotone in line length), so the largest
    /// minimizing end is non-decreasing in `start`. Solving the middle `start` therefore
    /// splits the end range in two, and each recursion level scans each candidate end a
    /// bounded number of times. (The ends constrained by the zero-sized-item rule are *not*
    /// monotone this way, which is why they are excluded from the scan and merged in
    /// separately.)
    fn fill_row(
        row: &Row,
        cur: &mut [f64],
        opts: &mut [u32],
        start_lo: usize,
        start_hi: usize,
        col_lo: usize,
        col_hi: usize,
    ) {
        if start_lo > start_hi {
            return;
        }
        let start = start_lo + (start_hi - start_lo) / 2;

        // Minimize over the in-range ends preceding a non-zero item, starting from `start`
        // (the line must hold at least one item)
        let first_col = col_lo
            + row.nonzero_ends[col_lo..col_hi].partition_point(|&end| (end as usize) < start);
        let mut min_cost = INFEASIBLE;
        let mut min_col = None;
        for col in first_col..col_hi {
            let end = row.nonzero_ends[col] as usize;
            let line_cost = row.sizes.line_cost(start, end);
            if line_cost == INFEASIBLE {
                // Every longer line also exceeds the limit
                break;
            }
            let cost = line_cost + row.prev[end + 1];
            // `<=` keeps the *largest* minimizing end, assigning the most items to the
            // earliest lines as the tie-break requires
            if cost <= min_cost {
                min_cost = cost;
                min_col = Some(col);
            }
        }

        // Merge the single end preceding a zero item that the zero-sized-item rule allows
        let mut min_end = min_col.map(|col| row.nonzero_ends[col] as usize);
        let zero_end = (row.fit_ends[start] as usize).min(row.max_end);
        if row.sizes.is_zero_item(zero_end + 1) {
            let cost = row.sizes.line_cost(start, zero_end) + row.prev[zero_end + 1];
            if cost < min_cost || (cost == min_cost && min_end.map_or(true, |end| end < zero_end)) {
                min_cost = cost;
                min_end = Some(zero_end);
            }
        }

        // Infeasible states are excluded from the range by the caller, and every feasible
        // state has a valid transition (see [`LineSizes::suffix_greedy_line_counts`])
        debug_assert!(min_cost.is_finite());
        cur[start] = min_cost;
        opts[start] = min_end.unwrap_or(start) as u32;

        // The zero-rule end is excluded from the narrowing: only the non-zero ends' minima
        // are monotone
        if start > start_lo {
            let col_hi = min_col.map_or(col_hi, |col| col + 1);
            fill_row(row, cur, opts, start_lo, start - 1, col_lo, col_hi);
        }
        if start < start_hi {
            let col_lo = min_col.unwrap_or(first_col);
            fill_row(row, cur, opts, start + 1, start_hi, col_lo, col_hi);
        }
    }

    /// Determine the number of items on each line that balances items across lines, such that
    /// the largest line is as small as possible, with a minimum of `min_line_count` lines
    /// (or one line per item if there are fewer items).
    ///
    /// `item_sizes` must be non-empty. The returned line item counts are all non-zero and sum to
    /// the number of items.
    ///
    /// Runs in `O(line_count * item_count * log(item_count))` time using
    /// `O(line_count * item_count)` transient memory.
    pub(super) fn balanced_line_item_counts(
        item_sizes: impl ExactSizeIterator<Item = f32>,
        line_limit: f32,
        gap_between_items: f32,
        min_line_count: usize,
    ) -> Vec<usize> {
        let item_count = item_sizes.len();
        debug_assert!(item_count > 0);
        let gap_between_items = to_size(gap_between_items);
        let limit = line_limit as f64;

        let mut sums: Vec<(f64, bool)> = new_vec_with_capacity(item_count);
        let mut sum = 0.0;
        for size in item_sizes {
            let size = to_size(size);
            sum += size + gap_between_items;
            sums.push((sum, size == 0.0));
        }
        let sizes = LineSizes {
            sums,
            gap_between_items,
            limit,
        };

        // `suffix_greedy[start]` is the number of lines greedy line breaking produces for items
        // `start..`, which is also the *fewest* lines the suffix can validly be divided into
        let suffix_greedy = sizes.suffix_greedy_line_counts();
        let line_count = (suffix_greedy[0] as usize).max(min_line_count.clamp(1, item_count));

        let mut item_counts: Vec<usize> = new_vec_with_capacity(line_count);
        if line_count == item_count {
            // One item per line is the only division (this covers `flex-line-count` of at least
            // the item count as well as every item overflowing a line of its own)
            item_counts.extend(core::iter::repeat(1).take(item_count));
            return item_counts;
        }

        let fit_ends = sizes.fit_ends();
        let mut nonzero_ends: Vec<u32> = new_vec_with_capacity(item_count - 1);
        for end in 0..item_count - 1 {
            if !sizes.is_zero_item(end + 1) {
                nonzero_ends.push(end as u32);
            }
        }

        // `prev[start]` is the minimum total score of any valid division of items `start..`
        // into exactly `lines - 1` lines ([`INFEASIBLE`] if there is none), and `cur` is the
        // row being computed for `lines` lines: a division into `lines` lines is a first line
        // `start..=end` plus a division of `end + 1..` into `lines - 1` lines.
        // `opts[(lines - 2) * item_count + start]` records the largest `end` achieving
        // `cur[start]`, from which the chosen division is read back.
        let mut prev: Vec<f64> = new_vec_with_capacity(item_count);
        for start in 0..item_count {
            prev.push(sizes.line_cost(start, item_count - 1));
        }
        let mut cur: Vec<f64> = new_vec_with_capacity(item_count);
        cur.extend(core::iter::repeat(INFEASIBLE).take(item_count));
        let mut opts: Vec<u32> = new_vec_with_capacity((line_count - 1) * item_count);
        opts.extend(core::iter::repeat(0).take((line_count - 1) * item_count));
        for lines in 2..=line_count {
            // The remaining `lines - 1` lines need one item each, bounding this line's end
            let max_end = item_count - lines;
            // Starts whose suffix doesn't fit in `lines` lines even with greedy breaking are
            // infeasible; they form a prefix (a longer suffix never needs fewer lines), and
            // excluding them keeps every state `fill_row` solves feasible
            let mut first_start = 0;
            while first_start < max_end && suffix_greedy[first_start] as usize > lines {
                cur[first_start] = INFEASIBLE;
                first_start += 1;
            }
            let col_hi = nonzero_ends.partition_point(|&end| (end as usize) <= max_end);
            let row = Row {
                sizes: &sizes,
                fit_ends: &fit_ends,
                prev: &prev,
                nonzero_ends: &nonzero_ends,
                max_end,
            };
            let opts_row = &mut opts[(lines - 2) * item_count..(lines - 1) * item_count];
            fill_row(&row, &mut cur, opts_row, first_start, max_end, 0, col_hi);
            core::mem::swap(&mut prev, &mut cur);
        }

        // Read the division back out front to back
        debug_assert!(prev[0].is_finite());
        let mut start = 0;
        for lines in (2..=line_count).rev() {
            let end = opts[(lines - 2) * item_count + start] as usize;
            item_counts.push(end - start + 1);
            start = end + 1;
        }
        item_counts.push(item_count - start);
        item_counts
    }
}

#[cfg(feature = "content_size")]
impl AlgoConstants {
    /// Map main/cross reversal to physical axes, including RTL inline progression.
    fn scroll_origin_reversed(&self) -> Point<bool> {
        let main = self.dir.is_reverse();
        let cross = self.is_wrap_reverse;
        let (x, y) = if self.is_column {
            (cross, main)
        } else {
            (main, cross)
        };
        Point {
            x: x ^ self.layout_direction.is_rtl(),
            y,
        }
    }
}

#[cfg(all(test, feature = "taffy_tree"))]
mod flex_violation_rounding_tests {
    use crate::prelude::*;

    fn row_widths(
        container_width: f32,
        items: &[(f32, f32, f32, Option<f32>, f32)],
    ) -> crate::sys::Vec<f32> {
        let mut taffy: TaffyTree<()> = TaffyTree::new();
        taffy.disable_rounding();
        let children: crate::sys::Vec<_> = items
            .iter()
            .map(|&(flex_basis, flex_shrink, min_width, max_width, margin_left)| {
                taffy
                    .new_leaf(Style {
                        flex_basis: length(flex_basis),
                        flex_shrink,
                        min_size: Size {
                            width: length(min_width),
                            height: auto(),
                        },
                        max_size: Size {
                            width: max_width.map_or(auto(), length),
                            height: auto(),
                        },
                        margin: Rect {
                            left: length(margin_left),
                            right: length(0.0),
                            top: length(0.0),
                            bottom: length(0.0),
                        },
                        ..Default::default()
                    })
                    .unwrap()
            })
            .collect();
        let root = taffy
            .new_with_children(
                Style {
                    size: Size {
                        width: length(container_width),
                        height: length(10.0),
                    },
                    ..Default::default()
                },
                &children,
            )
            .unwrap();
        taffy.compute_layout(root, Size::MAX_CONTENT).unwrap();
        children
            .iter()
            .map(|&child| taffy.layout(child).unwrap().size.width)
            .collect()
    }

    #[test]
    fn cancelling_flex_violations_freeze_cleanly_including_negative_margins() {
        // DioxusLabs/taffy#1544 base repro
        let w1 = row_widths(
            72.0,
            &[(168.0, 0.7, 72.0, None, 0.0), (16.0, 1.0, 0.0, Some(0.0), 0.0)],
        );
        assert!((w1[0] - 72.0).abs() < 0.01 && w1[1].abs() < 0.01, "{w1:?}");

        // Item shrinking to exact zero without violation
        let w2 = row_widths(
            116.0,
            &[
                (9.2, 0.6, 0.0, None, 0.0),
                (52.2, 0.2, 120.6, None, 0.0),
                (279.1, 0.4, 0.0, None, 0.0),
            ],
        );
        assert!(
            w2[0].abs() < 0.01 && (w2[1] - 120.6).abs() < 0.01 && (w2[2] - 161.94).abs() < 0.01,
            "{w2:?}"
        );

        // Large flex_basis paired with compensating negative margin
        let w3 = row_widths(
            72.0,
            &[
                (10_000.0, 0.7, 9_904.0, None, -9_832.0),
                (16.0, 1.0, 0.0, Some(0.0), 0.0),
            ],
        );
        assert!((w3[0] - 9_904.0).abs() < 0.01 && w3[1].abs() < 0.01, "{w3:?}");
    }
}
