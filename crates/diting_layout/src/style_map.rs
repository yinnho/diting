//! CSS computed style → taffy Style translation: [`to_taffy_style`], the
//! intrinsic sizing-keyword resolver, grid track/area mapping, and the
//! padding carry-over helpers. Everything here is a pure translation of one
//! element's ComputedStyle — no DOM walk, no tree mutation. This module
//! names the taffy style vocabulary and the text measure it asks for sizes.

use diting_css::{
    AlignContentMode, AlignMode, ComputedStyle, Display as CssDisplay,
    FlexDirection as CssFlexDirection, FlexWrapMode, GridTrack, JustifyMode, LaidTrack, MathNode,
    PositionMode, TextAlign, explicit_track_line_names, grid_layout_tracks,
};
use diting_taffy::prelude::{
    AlignContent, AlignItems, AvailableSpace, Dimension, Display, FlexDirection, FlexWrap,
    JustifyContent, LengthPercentage, LengthPercentageAuto, Position, Size, Style, TaffyAuto, auto,
    fit_content, fr, length, line, minmax, percent, span,
};
use diting_taffy::style::{
    GridAutoFlow, GridPlacement, GridTemplateComponent, GridTemplateRepetition, RepetitionCount,
    TrackSizingFunction,
};

use crate::flow_tree::FlowTree as TaffyTree;
use crate::text::{self, FontBook};
use crate::text_run::{TextLeaf, leaf_descent, shift_pad};

/// Map a CSS `Length` into taffy `LengthPercentage` (unset/keywords → `0`).
pub(crate) fn lp_zero(v: Option<diting_css::Length>) -> LengthPercentage {
    match v {
        Some(diting_css::Length::Px(px)) => LengthPercentage::length(px),
        Some(diting_css::Length::Percent(p)) => LengthPercentage::percent(p / 100.0),
        Some(diting_css::Length::Calc { percent, .. }) => {
            LengthPercentage::percent(percent / 100.0)
        }
        _ => LengthPercentage::length(0.0),
    }
}

/// Margin mapping: `Auto` stays auto, unset/sizing keywords fall back to `0`.
pub(crate) fn lpa_zero(v: Option<diting_css::Length>) -> LengthPercentageAuto {
    match v {
        Some(diting_css::Length::Px(px)) => LengthPercentageAuto::length(px),
        Some(diting_css::Length::Percent(p)) => LengthPercentageAuto::percent(p / 100.0),
        Some(diting_css::Length::Calc { percent, .. }) => {
            LengthPercentageAuto::percent(percent / 100.0)
        }
        Some(diting_css::Length::Auto) => LengthPercentageAuto::auto(),
        _ => LengthPercentageAuto::length(0.0),
    }
}

/// Inset/clamp mapping: unset and keywords map to CSS `auto`; px values add `extra_px`.
pub(crate) fn lpa_clamp(v: Option<diting_css::Length>, extra_px: f32) -> LengthPercentageAuto {
    match v {
        Some(diting_css::Length::Px(px)) => LengthPercentageAuto::length(px + extra_px),
        Some(diting_css::Length::Percent(p)) => LengthPercentageAuto::percent(p / 100.0),
        Some(diting_css::Length::Calc { percent, .. }) => {
            LengthPercentageAuto::percent(percent / 100.0)
        }
        _ => LengthPercentageAuto::auto(),
    }
}

/// True when `width` / `min-width` / `max-width` `calc()` and content-box `%`
/// expressions on `style` can be evaluated natively inside Taffy via
/// `Dimension::calc` / `LengthPercentageAuto::calc`, eliminating the post-solve
/// `repair_calc_widths` re-solve pass.
pub(crate) fn can_native_calc_width(style: &ComputedStyle) -> bool {
    style.width_expr.is_none()
        && style.min_width_expr.is_none()
        && style.max_width_expr.is_none()
        && !matches!(
            style.position,
            Some(PositionMode::Absolute | PositionMode::Fixed)
        )
        && style.float_side.is_none()
        && !matches!(
            style.display,
            Some(
                CssDisplay::Table
                    | CssDisplay::TableRow
                    | CssDisplay::TableCell
                    | CssDisplay::TableCaption
            )
        )
}

/// True when every `calc()` / content-box `%` width slot on `style` was
/// already encoded natively as a Taffy `calc()` handle on `ts`.
pub(crate) fn is_native_calc_width_done(style: &ComputedStyle, ts: &Style) -> bool {
    if !can_native_calc_width(style) {
        return false;
    }
    let infl = if matches!(style.box_sizing, Some(diting_css::BoxSizing::BorderBox)) {
        0.0
    } else {
        side_px(style.padding.left)
            + side_px(style.padding.right)
            + if style.border_style.is_some() {
                side_px(style.border_width.left) + side_px(style.border_width.right)
            } else {
                0.0
            }
    };
    let width_ok = match style.width {
        Some(diting_css::Length::Calc { .. }) => matches!(
            ts.size.width.expand(),
            diting_taffy::style::ExpandedDimension::Calc(_)
        ),
        Some(diting_css::Length::Percent(_)) if infl > 0.0 => matches!(
            ts.size.width.expand(),
            diting_taffy::style::ExpandedDimension::Calc(_)
        ),
        _ => true,
    };
    let min_ok = match style.min_width {
        Some(diting_css::Length::Calc { .. }) => matches!(
            ts.min_size.width.expand(),
            diting_taffy::style::ExpandedLengthPercentageAuto::Calc(_)
        ),
        Some(diting_css::Length::Percent(_)) if infl > 0.0 => matches!(
            ts.min_size.width.expand(),
            diting_taffy::style::ExpandedLengthPercentageAuto::Calc(_)
        ),
        _ => true,
    };
    let max_ok = match style.max_width {
        Some(diting_css::Length::Calc { .. }) => matches!(
            ts.max_size.width.expand(),
            diting_taffy::style::ExpandedLengthPercentageAuto::Calc(_)
        ),
        Some(diting_css::Length::Percent(_)) if infl > 0.0 => matches!(
            ts.max_size.width.expand(),
            diting_taffy::style::ExpandedLengthPercentageAuto::Calc(_)
        ),
        _ => true,
    };
    width_ok && min_ok && max_ok
}

fn lpa_clamp_width(
    v: Option<diting_css::Length>,
    extra_px: f32,
    native_calc: bool,
) -> LengthPercentageAuto {
    if native_calc {
        match v {
            Some(diting_css::Length::Calc { percent, px }) => {
                return LengthPercentageAuto::calc(pack_clamped_calc(percent, px, extra_px));
            }
            Some(diting_css::Length::Percent(p)) if extra_px > 0.0 => {
                return LengthPercentageAuto::calc(pack_clamped_calc(p, 0.0, extra_px));
            }
            _ => {}
        }
    }
    lpa_clamp(v, extra_px)
}

pub(crate) fn lpa_auto(v: Option<diting_css::Length>) -> LengthPercentageAuto {
    lpa_clamp(v, 0.0)
}

pub(crate) fn margin_rect(
    style: &ComputedStyle,
) -> diting_taffy::geometry::Rect<LengthPercentageAuto> {
    diting_taffy::geometry::Rect {
        top: lpa_zero(style.margin.top),
        right: lpa_zero(style.margin.right),
        bottom: lpa_zero(style.margin.bottom),
        left: lpa_zero(style.margin.left),
    }
}

pub(crate) fn inset_rect(
    style: &ComputedStyle,
) -> diting_taffy::geometry::Rect<LengthPercentageAuto> {
    diting_taffy::geometry::Rect {
        top: lpa_auto(style.top),
        right: lpa_auto(style.right),
        bottom: lpa_auto(style.bottom),
        left: lpa_auto(style.left),
    }
}

/// True when `style` establishes a vertical writing mode (`vertical-lr`,
/// `vertical-rl`, `sideways-lr`, `sideways-rl`).
pub(crate) fn is_vertical_writing_mode(style: &ComputedStyle) -> bool {
    matches!(
        style.writing_mode,
        Some(
            diting_css::WritingMode::VerticalLr
                | diting_css::WritingMode::VerticalRl
                | diting_css::WritingMode::SidewaysLr
                | diting_css::WritingMode::SidewaysRl
        )
    )
}

/// True for non-scrolling `vertical-rl` / `sideways-rl` blocks whose block-start
/// edge is the physical right edge (shared by `to_taffy_style` and child alignment).
pub(crate) fn is_non_scrolling_vert_rl(style: &ComputedStyle) -> bool {
    matches!(
        style.writing_mode,
        Some(diting_css::WritingMode::VerticalRl | diting_css::WritingMode::SidewaysRl)
    ) && !matches!(
        style.overflow_x,
        Some(diting_css::Overflow::Scroll | diting_css::Overflow::Auto)
    )
}

/// True for non-scrolling vertical blocks with `direction: rtl`, whose inline-start
/// edge is the physical bottom edge (for `vertical-lr`/`vertical-rl` + `rtl`).
pub(crate) fn is_non_scrolling_vert_rtl(style: &ComputedStyle) -> bool {
    is_vertical_writing_mode(style)
        && matches!(style.direction, Some(diting_css::TextDirection::Rtl))
        && !matches!(
            style.overflow_x,
            Some(diting_css::Overflow::Scroll | diting_css::Overflow::Auto)
        )
        && !matches!(
            style.overflow_y,
            Some(diting_css::Overflow::Scroll | diting_css::Overflow::Auto)
        )
}

/// True when `s` is a flex-column stand-in promoted for a non-scrolling
/// vertical `rtl` block container (excluding genuine CSS flex containers).
pub(crate) fn is_vert_rtl_promote(s: &Style, style: &ComputedStyle) -> bool {
    !matches!(style.display, Some(CssDisplay::Flex))
        && !style.display_inline_flex
        && s.display == Display::Flex
        && is_non_scrolling_vert_rtl(style)
}

/// Map a computed style onto a taffy style. Mirrors upstream `to_taffy_style`
/// for the modeled subset, including the block→flex-column promotion that
/// stands in for text alignment in a block formatting context.
/// `pct_h_resolves` is whether a percent/calc height on this element may
/// resolve (computed by the caller via [`pct_height_resolves`] — this fn has
/// no DOM access). Percent heights are folded to auto per §10.5 when the
/// containing block is content-sized.
pub(crate) fn to_taffy_style(style: &ComputedStyle, pct_h_resolves: bool) -> Style {
    to_taffy_style_with_display(
        style,
        style.display.unwrap_or(CssDisplay::Block),
        pct_h_resolves,
    )
}

/// Like [`to_taffy_style`], overriding the effective CSS `display` (e.g.
/// blockifying a floated/abspos `inline` element without cloning `ComputedStyle`).
pub(crate) fn to_taffy_style_with_display(
    style: &ComputedStyle,
    display: CssDisplay,
    pct_h_resolves: bool,
) -> Style {
    let mut s = Style::default();
    // A block box (or table cell) with centered/right inline content needs a
    // flex-column stand-in because taffy's native block algorithm has no
    // line alignment (upstream to_taffy_style's promote_for_alignment).
    // Cells join the promote: `td { text-align: center }` is everywhere in
    // HTML-email-era markup. So do inline-blocks: text-align inside them
    // aligns the interior's inline content the same way (§9.4.2).
    // Logical alignment resolves physical here (#188-3, blitz#981) — an rtl
    // block with no text-align right-aligns its inline content like Chrome;
    // ltr pages resolve to Left and keep the no-promote fast path.
    // Non-scrolling `vertical-rl` / `sideways-rl` blocks also start on the
    // right edge (block-start = right), and non-scrolling vertical `rtl` blocks
    // start inline flow at the bottom edge, so they share the flex-column
    // promote path while preserving native `Display::Block` for scroll
    // containers and float environments (`element_build.rs`).
    let is_vert_rl = is_non_scrolling_vert_rl(style);
    let is_vert_rtl = is_non_scrolling_vert_rtl(style);
    let text_align = style.physical_text_align();
    let promote = matches!(
        display,
        CssDisplay::Block | CssDisplay::TableCell | CssDisplay::InlineBlock
    ) && (is_vert_rl
        || is_vert_rtl
        || matches!(text_align, Some(TextAlign::Center) | Some(TextAlign::Right)));
    s.display = match display {
        CssDisplay::Block if promote => Display::Flex,
        CssDisplay::TableCell if promote => Display::Flex,
        CssDisplay::Block | CssDisplay::TableCell | CssDisplay::TableCaption => Display::Block,
        CssDisplay::Flex => Display::Flex,
        CssDisplay::Grid => Display::Grid,
        // The inline/IFC stand-in is a wrapping flex row (upstream model).
        CssDisplay::Inline => Display::Flex,
        // An inline-block's INTERIOR is its own block formatting context
        // (§9.4.1: an inline-block establishes an independent BFC): children
        // stack vertically and block width:auto fills the box, same as any
        // block container's children.
        CssDisplay::InlineBlock if promote => Display::Flex,
        CssDisplay::InlineBlock => Display::Block,
        // Table stand-ins (table layout batch): a table is a column of row
        // wrappers, a row a non-wrapping row of cell items; cells already
        // mapped to Block above.
        CssDisplay::Table => Display::Flex,
        CssDisplay::TableRow => Display::Flex,
        CssDisplay::None => Display::None,
    };
    if promote {
        s.flex_direction = FlexDirection::Column;
        s.align_items = if is_vert_rl {
            AlignItems::FLEX_END
        } else if is_vert_rtl {
            AlignItems::FLEX_START
        } else {
            match text_align {
                Some(TextAlign::Center) => AlignItems::CENTER,
                Some(TextAlign::Right) => AlignItems::FLEX_END,
                _ => AlignItems::NORMAL,
            }
        };
        if is_vert_rtl {
            s.justify_content = JustifyContent::FLEX_END;
        }
    } else if display == CssDisplay::Table {
        s.flex_direction = FlexDirection::Column;
        s.align_items = AlignItems::STRETCH;
        s.flex_wrap = FlexWrap::NoWrap;
    } else if display == CssDisplay::TableRow {
        s.flex_direction = FlexDirection::Row;
        s.align_items = AlignItems::STRETCH;
        s.flex_wrap = FlexWrap::NoWrap;
    } else if display == CssDisplay::Inline {
        s.flex_direction = FlexDirection::Row;
        s.flex_wrap = FlexWrap::Wrap;
        s.align_items = AlignItems::FLEX_START;
    }
    // diting_taffy::geometry::Rect spelled in full — this module's own Rect shadows
    // the prelude name.
    s.margin = margin_rect(style);
    s.padding = diting_taffy::geometry::Rect {
        top: lp_zero(style.padding.top),
        right: lp_zero(style.padding.right),
        bottom: lp_zero(style.padding.bottom),
        left: lp_zero(style.padding.left),
    };
    // Border widths (batch 4b): taffy insets the content box by them, like
    // blitz does. A `none`/unset style computes the widths to 0.
    let bline = style.border_style.is_some();
    let is_collapsed_table = display == CssDisplay::Table
        && style.border_collapse == Some(diting_css::BorderCollapse::Collapse);
    let bmul = if is_collapsed_table { 0.5 } else { 1.0 };
    let (bt, br, bb, bl) = (
        if bline {
            side_px(style.border_width.top) * bmul
        } else {
            0.0
        },
        if bline {
            side_px(style.border_width.right) * bmul
        } else {
            0.0
        },
        if bline {
            side_px(style.border_width.bottom) * bmul
        } else {
            0.0
        },
        if bline {
            side_px(style.border_width.left) * bmul
        } else {
            0.0
        },
    );
    if is_collapsed_table {
        s.padding = diting_taffy::geometry::Rect::zero();
    }
    s.border = diting_taffy::geometry::Rect {
        top: LengthPercentage::length(bt),
        right: LengthPercentage::length(br),
        bottom: LengthPercentage::length(bb),
        left: LengthPercentage::length(bl),
    };
    let (pt_sz, pr_sz, pb_sz, pl_sz) = if is_collapsed_table {
        (0.0, 0.0, 0.0, 0.0)
    } else {
        (
            side_px(style.padding.top),
            side_px(style.padding.right),
            side_px(style.padding.bottom),
            side_px(style.padding.left),
        )
    };
    let border_box = matches!(style.box_sizing, Some(diting_css::BoxSizing::BorderBox));
    let native_calc_w = can_native_calc_width(style);
    let extra_x_sz = if border_box {
        0.0
    } else {
        pl_sz + pr_sz + bl + br
    };
    s.size = Size {
        width: match style.width {
            Some(diting_css::Length::Px(w)) => Dimension::length(w + extra_x_sz),
            Some(diting_css::Length::Percent(p)) if native_calc_w && extra_x_sz > 0.0 => {
                Dimension::calc(pack_clamped_calc(p, 0.0, extra_x_sz))
            }
            Some(diting_css::Length::Percent(p)) => Dimension::percent(p / 100.0),
            Some(diting_css::Length::Calc { percent, px }) if native_calc_w => {
                Dimension::calc(pack_clamped_calc(percent, px, extra_x_sz))
            }
            // Mixed calc that cannot ride natively (e.g. non-linear math expr
            // or abspos/float/table) stays a percent placeholder and resolves
            // in the post-layout calc repair pass.
            Some(diting_css::Length::Calc { percent, .. }) => Dimension::percent(percent / 100.0),
            // width/min/max: auto is the CSS initial value = unset. Sizing
            // keywords ride in as auto — resolve_sizing_keywords replaces
            // them with the measured intrinsic width right after the node
            // is built (before the global layout pass).
            Some(
                diting_css::Length::Auto
                | diting_css::Length::MinContent
                | diting_css::Length::MaxContent
                | diting_css::Length::FitContent,
            )
            | None => auto(),
        },
        height: match style.height {
            Some(diting_css::Length::Px(h)) => Dimension::length(if border_box {
                h
            } else {
                h + pt_sz + pb_sz + bt + bb
            }),
            Some(diting_css::Length::Percent(p)) if pct_h_resolves => Dimension::percent(p / 100.0),
            Some(diting_css::Length::Calc { percent, .. }) if pct_h_resolves => {
                Dimension::percent(percent / 100.0)
            }
            // §10.5 fold: a percent height against a content-sized
            // containing block computes to auto. taffy would otherwise
            // resolve it against the viewport-derived available space,
            // pinning e.g. a print deck's `height:100%` at one viewport
            // tall while its un-stacked slides run past it — the deck's own
            // overflow clip then blanks every slide but the first (#65).
            Some(diting_css::Length::Percent(_))
            | Some(diting_css::Length::Calc { .. })
            | Some(
                diting_css::Length::Auto
                | diting_css::Length::MinContent
                | diting_css::Length::MaxContent
                | diting_css::Length::FitContent,
            )
            | None => auto(),
        },
    };

    // --- flex/grid pass-through (batch 2c), mirroring upstream to_taffy_style ---
    let is_rtl = matches!(style.direction, Some(diting_css::TextDirection::Rtl));
    if let Some(fd) = style.flex_direction {
        s.flex_direction = match (fd, is_rtl && display == CssDisplay::Flex) {
            (CssFlexDirection::Row, true) => FlexDirection::RowReverse,
            (CssFlexDirection::RowReverse, true) => FlexDirection::Row,
            (CssFlexDirection::Row, false) => FlexDirection::Row,
            (CssFlexDirection::RowReverse, false) => FlexDirection::RowReverse,
            (CssFlexDirection::Column, _) => FlexDirection::Column,
            (CssFlexDirection::ColumnReverse, _) => FlexDirection::ColumnReverse,
        };
    } else if display == CssDisplay::Flex && is_rtl {
        s.flex_direction = FlexDirection::RowReverse;
    }
    if let Some(fw) = style.flex_wrap {
        s.flex_wrap = match fw {
            FlexWrapMode::NoWrap => FlexWrap::NoWrap,
            FlexWrapMode::Wrap => FlexWrap::Wrap,
        };
    }
    // Real alignment only reaches flex/grid containers; on a block formatting
    // context align-items has no effect (and text_align promotion above is a
    // separate concern, like upstream keeps them).
    if matches!(display, CssDisplay::Flex | CssDisplay::Grid) {
        if let Some(ai) = style.align_items {
            s.align_items = match ai {
                AlignMode::Stretch => AlignItems::STRETCH,
                AlignMode::FlexStart | AlignMode::Start => AlignItems::FLEX_START,
                AlignMode::Center => AlignItems::CENTER,
                AlignMode::FlexEnd | AlignMode::End => AlignItems::FLEX_END,
            };
        }
        if let Some(jc) = style.justify_content {
            s.justify_content = match jc {
                JustifyMode::FlexStart | JustifyMode::Start | JustifyMode::Stretch => {
                    JustifyContent::FLEX_START
                }
                JustifyMode::Center => JustifyContent::CENTER,
                JustifyMode::FlexEnd | JustifyMode::End => JustifyContent::FLEX_END,
                JustifyMode::SpaceBetween => JustifyContent::SPACE_BETWEEN,
                JustifyMode::SpaceAround => JustifyContent::SPACE_AROUND,
                JustifyMode::SpaceEvenly => JustifyContent::SPACE_EVENLY,
            };
        }
        // Cross-axis line/track distribution (blitz#1059). Single-line
        // containers have nothing to distribute; taffy's align-content is a
        // no-op there, so no wrap guard is needed.
        if let Some(ac) = style.align_content {
            s.align_content = match ac {
                AlignContentMode::FlexStart | AlignContentMode::Start => AlignContent::FLEX_START,
                AlignContentMode::Center => AlignContent::CENTER,
                AlignContentMode::FlexEnd | AlignContentMode::End => AlignContent::FLEX_END,
                AlignContentMode::SpaceBetween => AlignContent::SPACE_BETWEEN,
                AlignContentMode::SpaceAround => AlignContent::SPACE_AROUND,
                AlignContentMode::SpaceEvenly => AlignContent::SPACE_EVENLY,
                AlignContentMode::Stretch => AlignContent::STRETCH,
            };
        }
    }
    if let Some(fg) = style.flex_grow {
        s.flex_grow = fg;
    }
    if let Some(fs) = style.flex_shrink {
        s.flex_shrink = fs;
    }
    // #176: a float never shrinks. Floats are reified as items of synthetic
    // flex rows (the float zone machinery); with the flow column's
    // content-based flex-basis, wide flow content would proportionally
    // squeeze the float — CSS floats keep their computed width and the
    // wrapping content adjusts instead. Deliberately overrides an author-set
    // flex-shrink: inside the synthetic row the float semantics win.
    if style.float_side.is_some() {
        s.flex_shrink = 0.0;
    }
    // flex-basis/gap carry %: taffy's percent matches CSS —
    // flex-basis resolves against the container main-axis inner size, gap
    // against the per-axis container size — so it passes through and
    // resolves at layout time, same posture as the slots above.
    if let Some(fb) = style.flex_basis {
        s.flex_basis = match fb {
            // The px carry-over (basis + main-axis padding/border to the
            // border-box measure, #216) lives in fix_flex_basis_carry at the
            // flex PARENT's tail — to_taffy_style only sees the item's own
            // style, and flex-basis measures along the parent's main axis
            // (#220). % parts can't ride (same "no Dimension shape" limit as
            // the size slots), and under authored border-box the basis
            // already measures border-edge.
            diting_css::Length::Px(px) => Dimension::length(px),
            diting_css::Length::Percent(p) => Dimension::percent(p / 100.0),
            diting_css::Length::Calc { percent, .. } => Dimension::percent(percent / 100.0),
            // Gap's grammar never stores auto/sizing keywords here; auto is
            // flex-basis's initial anyway.
            diting_css::Length::Auto
            | diting_css::Length::MinContent
            | diting_css::Length::MaxContent
            | diting_css::Length::FitContent => Dimension::auto(),
        };
    }
    s.gap = Size {
        width: lp_zero(style.column_gap),
        height: lp_zero(style.row_gap),
    };
    if display == CssDisplay::Table {
        // `border-collapse: collapse` means shared borders — realized as
        // zero gaps between rows/cells; `separate` uses `border-spacing`
        // (defaulting to Chrome's 2px UA value).
        let (gx, gy) = match style.border_collapse {
            Some(diting_css::BorderCollapse::Collapse) => (0.0, 0.0),
            _ => style.border_spacing.unwrap_or((2.0, 2.0)),
        };
        s.gap = Size {
            width: LengthPercentage::length(gx),
            height: LengthPercentage::length(gy),
        };
    }
    s.grid_auto_flow = match style.grid_auto_flow_specified.as_deref() {
        Some("column") => GridAutoFlow::Column,
        Some("column dense") => GridAutoFlow::ColumnDense,
        Some("dense") => GridAutoFlow::RowDense,
        _ => GridAutoFlow::Row,
    };
    if display == CssDisplay::Grid {
        if auto_repeat(style.grid_cols_specified.as_deref()) {
            if let Some(css) = &style.grid_cols_specified
                && let Some(parts) = grid_layout_tracks(css)
            {
                s.grid_template_columns = parts_to_taffy(parts);
                // Taffy reads a repeat's own line names only while walking
                // one outer name set per template component.
                s.grid_template_column_names = vec![Vec::new(); s.grid_template_columns.len()];
            }
        } else if let Some(cols) = &style.grid_template_columns {
            s.grid_template_columns = cols.iter().map(|t| to_grid_track(*t)).collect();
            assign_line_names(
                &mut s.grid_template_column_names,
                style.grid_cols_specified.as_deref(),
                cols.len(),
            );
        }
        if auto_repeat(style.grid_rows_specified.as_deref()) {
            if let Some(css) = &style.grid_rows_specified
                && let Some(parts) = grid_layout_tracks(css)
            {
                s.grid_template_rows = parts_to_taffy(parts);
                s.grid_template_row_names = vec![Vec::new(); s.grid_template_rows.len()];
            }
        } else if let Some(rows) = &style.grid_template_rows {
            s.grid_template_rows = rows.iter().map(|t| to_grid_track(*t)).collect();
            assign_line_names(
                &mut s.grid_template_row_names,
                style.grid_rows_specified.as_deref(),
                rows.len(),
            );
        }
        if let Some(matrix) = &style.grid_template_areas
            && let Some(areas) = template_areas_from_matrix(matrix)
        {
            s.grid_template_areas = Some(areas);
        }
    }
    // Named-area placement: `grid-area: <name>` expands to the area's
    // implicit `<name>-start`/`<name>-end` lines on both axes (CSS §8,
    // exactly the convention taffy's NamedLineResolver implements).
    if let Some(name) = &style.grid_area {
        let start = GridPlacement::NamedLine(format!("{}-start", name), 1);
        let end = GridPlacement::NamedLine(format!("{}-end", name), 1);
        s.grid_row = diting_taffy::geometry::Line {
            start: start.clone(),
            end: end.clone(),
        };
        s.grid_column = diting_taffy::geometry::Line { start, end };
    } else if style.grid_row_start.is_some()
        || style.grid_row_end.is_some()
        || style.grid_column_start.is_some()
        || style.grid_column_end.is_some()
    {
        s.grid_row = diting_taffy::geometry::Line {
            start: grid_line(&style.grid_row_start),
            end: grid_line(&style.grid_row_end),
        };
        s.grid_column = diting_taffy::geometry::Line {
            start: grid_line(&style.grid_column_start),
            end: grid_line(&style.grid_column_end),
        };
    }

    // --- positioning + clamps (batch 2d) ---
    let pos = style.position.unwrap_or(PositionMode::Static);
    s.position = match pos {
        // In-flow boxes map to taffy's Relative — including UNDECLARED
        // position and CSS static. taffy 0.15's Style default is
        // Static, which does not claim absolute descendants, so an
        // undeclared box would leave its out-of-flow children to the
        // root pass and fold their percent insets against the viewport
        // (#223: a transformed ancestor pins fixed children to itself,
        // the reparent pass leaves them in place, and the fold must
        // follow). Mapping every in-flow box to Relative is safe
        // because the reparent pass has already normalized each
        // absolute/fixed box's taffy parent to its CSS containing
        // block — a claiming parent is always the right one.
        PositionMode::Static | PositionMode::Relative => Position::Relative,
        // Fixed pins to the viewport; the nearest slice stands is the
        // root as containing block (see the reparent pass in layout_dom).
        PositionMode::Absolute | PositionMode::Fixed => Position::Absolute,
        // Sticky lays out exactly in flow — the insets are stick
        // thresholds against the scrollport, NOT relative offsets, so
        // they must never reach taffy as insets. Readers compute the
        // scroll-dependent shift (see sticky_axis_shift).
        PositionMode::Sticky => Position::Relative,
    };
    if style.position != Some(PositionMode::Sticky)
        && (style.top.is_some()
            || style.right.is_some()
            || style.bottom.is_some()
            || style.left.is_some())
    {
        s.inset = inset_rect(style);
    }
    // Clamps follow the same box-sizing edge as the main sizes: border-box
    // min/max measure to the border edge (no carry-over), content-box adds
    // padding + border (px only; % passes through in both modes).
    let extra_x = if border_box {
        0.0
    } else {
        side_px(style.padding.left) + side_px(style.padding.right) + bl + br
    };
    let extra_y = if border_box {
        0.0
    } else {
        side_px(style.padding.top) + side_px(style.padding.bottom) + bt + bb
    };
    s.min_size = Size {
        width: lpa_clamp_width(style.min_width, extra_x, native_calc_w),
        height: lpa_clamp(style.min_height, extra_y),
    };
    s.max_size = Size {
        width: lpa_clamp_width(style.max_width, extra_x, native_calc_w),
        height: lpa_clamp(style.max_height, extra_y),
    };
    if let Some(ar) = style.aspect_ratio
        && ar.is_finite()
        && ar > 0.0
    {
        s.aspect_ratio = Some(ar);
        // CSS Sizing 4 §5.2: a definite width + aspect-ratio on a box with
        // non-visible overflow (min-height: auto is 0) makes the block size
        // definite so percentage-height descendants resolve against it.
        if style.clips_descendants()
            && matches!(style.height, None | Some(diting_css::Length::Auto))
            && let Some(diting_css::Length::Px(w)) = style.width
        {
            let derived_h = if border_box {
                w / ar
            } else {
                w / ar + side_px(style.padding.top) + side_px(style.padding.bottom) + bt + bb
            };
            s.size.height = Dimension::length(derived_h);
        }
    }
    // CSS 2.1 §9.4.1 / §8.3.1 & CSS Flexbox §4.5: non-visible overflow
    // establishes an independent BFC (preventing parent-child margin collapse)
    // and zeroes flex/grid automatic minimum size. Use `Hidden` rather than
    // `Scroll` because `crate::scrollbars` folds scrollbar thickness into padding.
    if style.clips_descendants() {
        s.overflow = diting_taffy::geometry::Point {
            x: diting_taffy::style::Overflow::Hidden,
            y: diting_taffy::style::Overflow::Hidden,
        };
    }
    s
}

/// CSS sizing keywords (`width: min-content` / `max-content` /
/// `fit-content`): taffy's Dimension has no intrinsic keyword, so the width
/// resolves at build time with measure passes over the just-built subtree —
/// taffy's own intrinsic sizing produces both widths (the text measure
/// closure already handles AvailableSpace::MinContent/MaxContent).
/// `fit-content` ships as the max-content width with a min-content
/// min-size floor and a 100%-of-containing-block max-size clamp, so taffy
/// applies the CSS `fit-content(stretch, max-content)` clamp inside its own
/// size resolution (indefinite containing block → plain max-content).
/// Direct unfloated leaf measurement shared by intrinsic keyword sizing
/// (`resolve_sizing_keywords`) and table cell pre-measurement (`table_sizing`).
pub(crate) fn measure_leaf_unfloated(
    fonts: &FontBook,
    inputs: diting_taffy::LayoutInput,
    ctx: Option<&mut TextLeaf>,
    style: &Style,
) -> diting_taffy::LayoutOutput {
    match ctx {
        Some(TextLeaf::Run {
            text,
            font_size,
            bold,
            line_height,
            baseline_shift,
            mono,
            word_spacing,
            ws,
            tokens,
            small_caps,
            han,
            line_clamp,
            ..
        }) => {
            let pad = if *baseline_shift == 0.0 {
                0.0
            } else {
                let descent = if *baseline_shift > 0.0 {
                    leaf_descent(fonts, *font_size, *bold)
                } else {
                    0.0
                };
                shift_pad(*baseline_shift, descent)
            };
            if tokens.borrow().is_none() {
                let built = text::cached_shaped_run(
                    text,
                    *font_size,
                    *bold,
                    fonts,
                    *mono,
                    *word_spacing,
                    *ws,
                    *small_caps,
                    *han,
                );
                *tokens.borrow_mut() = Some(built);
            }
            let guard = tokens.borrow();
            let shaped = guard.as_deref().expect("populated above");
            text::measure_text_leaf_shaped(shaped, *line_height, pad, &inputs, *ws, *line_clamp)
        }
        Some(TextLeaf::Word { .. })
        | Some(TextLeaf::Replaced { .. })
        | Some(TextLeaf::Pseudo { .. })
        | Some(TextLeaf::EmptyInline { .. })
        | None => {
            diting_taffy::compute_leaf_layout(inputs, style, resolve_track_expr, |_, _| Size::ZERO)
        }
    }
}

pub(crate) fn resolve_sizing_keywords(
    taffy_tree: &mut TaffyTree<TextLeaf>,
    node: diting_taffy::tree::NodeId,
    style: &ComputedStyle,
    fonts: &FontBook,
) {
    let w_kw = matches!(
        style.width,
        Some(
            diting_css::Length::MinContent
                | diting_css::Length::MaxContent
                | diting_css::Length::FitContent
        )
    );
    let h_kw = matches!(
        style.height,
        Some(
            diting_css::Length::MinContent
                | diting_css::Length::MaxContent
                | diting_css::Length::FitContent
        )
    );
    if !w_kw && !h_kw {
        return;
    }
    // Same measured-leaf dispatch as the root pass: plain compute_layout
    // would zero the TextLeaf runs (no measure fn attached).
    let measured = |taffy_tree: &mut TaffyTree<TextLeaf>,
                    w: AvailableSpace,
                    h: AvailableSpace|
     -> (f32, f32) {
        let space = diting_taffy::geometry::Size {
            width: w,
            height: h,
        };
        let _ = taffy_tree.compute_layout_with_measure(node, space, |inputs, _id, ctx, style| {
            measure_leaf_unfloated(fonts, inputs, ctx, style)
        });
        taffy_tree
            .layout(node)
            .map(|l| (l.size.width, l.size.height))
            .unwrap_or((0.0, 0.0))
    };
    let resolved_w = if w_kw {
        let (w_min, _) = measured(
            taffy_tree,
            AvailableSpace::MinContent,
            AvailableSpace::MaxContent,
        );
        let w_max = if matches!(style.width, Some(diting_css::Length::MinContent)) {
            w_min
        } else {
            measured(
                taffy_tree,
                AvailableSpace::MaxContent,
                AvailableSpace::MaxContent,
            )
            .0
        };
        Some((w_min, w_max))
    } else {
        None
    };
    let resolved_h = if h_kw {
        let w_avail = if let Some((_, w_max)) = resolved_w {
            AvailableSpace::Definite(w_max)
        } else if let Some(diting_css::Length::Px(px)) = style.width {
            AvailableSpace::Definite(px)
        } else {
            AvailableSpace::MaxContent
        };
        let h_avail = if matches!(style.height, Some(diting_css::Length::MinContent)) {
            AvailableSpace::MinContent
        } else {
            AvailableSpace::MaxContent
        };
        Some(measured(taffy_tree, w_avail, h_avail).1)
    } else {
        None
    };
    if let Ok(mut st) = taffy_tree.style(node).cloned() {
        if let Some((w_min, w_max)) = resolved_w {
            st.size.width = Dimension::length(w_max);
            if matches!(style.width, Some(diting_css::Length::FitContent)) {
                if style.min_width.is_none() {
                    st.min_size.width = LengthPercentageAuto::length(w_min);
                }
                if style.max_width.is_none() {
                    st.max_size.width = LengthPercentageAuto::percent(1.0);
                }
            }
        }
        if let Some(h_val) = resolved_h {
            st.size.height = Dimension::length(h_val);
            if matches!(style.height, Some(diting_css::Length::FitContent))
                && style.max_height.is_none()
            {
                st.max_size.height = LengthPercentageAuto::percent(1.0);
            }
        }
        let _ = taffy_tree.set_style(node, st);
    }
}

/// Expressions a grid track asks the layout tree to resolve against the
/// container size. Registered while the tree is built, dropped at the
/// start of the next solve. The handle's low 3 bits are taffy's tag.
enum TrackExpr {
    Add { percent: f32, px: f32 },
    ClampedAdd { percent: f32, px: f32, infl: f32 },
    Tree { root: u8, nodes: [MathNode; 8] },
}

std::thread_local! {
    static TRACK_EXPRS: std::cell::RefCell<Vec<TrackExpr>> = const { std::cell::RefCell::new(Vec::new()) };
}

pub(crate) fn reset_track_exprs() {
    TRACK_EXPRS.with(|slot| slot.borrow_mut().clear());
}

/// Clear and release backing capacity of thread-local grid track expressions
/// before OS memory reclamation runs.
pub(crate) fn clear_thread_caches() {
    TRACK_EXPRS.with(|slot| {
        let mut slot = slot.borrow_mut();
        slot.clear();
        slot.shrink_to_fit();
    });
}

fn register_track_expr(expr: TrackExpr) -> *const () {
    TRACK_EXPRS.with(|slot| {
        let mut slot = slot.borrow_mut();
        slot.push(expr);
        (slot.len() << 3) as *const ()
    })
}

pub(crate) fn resolve_track_expr(ptr: *const (), basis: f32) -> f32 {
    let idx = (ptr as usize) >> 3;
    if idx == 0 {
        return 0.0;
    }
    TRACK_EXPRS.with(|slot| {
        let slot = slot.borrow();
        let Some(expr) = slot.get(idx - 1) else {
            return 0.0;
        };
        match expr {
            TrackExpr::Add { percent, px } => basis * percent / 100.0 + px,
            TrackExpr::ClampedAdd { percent, px, infl } => {
                (basis * percent / 100.0 + px).max(0.0) + infl
            }
            TrackExpr::Tree { root, nodes } => eval_math_node(nodes, *root, basis),
        }
    })
}

fn eval_math_node(nodes: &[MathNode; 8], i: u8, basis: f32) -> f32 {
    let node = nodes.get(i as usize).copied().unwrap_or(MathNode::ZERO);
    match node.op {
        0 => basis * node.percent / 100.0 + node.px,
        1 => (0..node.n).fold(f32::MAX, |acc, k| {
            acc.min(eval_math_node(nodes, node.kids[k as usize], basis))
        }),
        2 => (0..node.n).fold(f32::MIN, |acc, k| {
            acc.max(eval_math_node(nodes, node.kids[k as usize], basis))
        }),
        3 if node.n == 3 => {
            let min = eval_math_node(nodes, node.kids[0], basis);
            let val = eval_math_node(nodes, node.kids[1], basis);
            let max = eval_math_node(nodes, node.kids[2], basis);
            min.max(val.min(max))
        }
        _ => 0.0,
    }
}

/// Line names from the specified track list. The groups line up with the
/// expanded tracks (`len == tracks + 1`); a list with no names stays empty
/// so an unnamed grid serializes as bare px.
fn assign_line_names(slot: &mut Vec<Vec<String>>, css: Option<&str>, track_count: usize) {
    let Some(css) = css else {
        return;
    };
    let names = explicit_track_line_names(css);
    if names.len() == track_count + 1 {
        *slot = names;
    }
}

fn fit_limit(pct: f32, px: f32) -> GridTemplateComponent<String> {
    let limit = if pct == 0.0 {
        length(px)
    } else if px == 0.0 {
        percent(pct / 100.0)
    } else {
        diting_taffy::style::LengthPercentage::calc(pack_track_calc(pct, px))
    };
    fit_content(limit)
}

fn to_sizing(track: GridTrack) -> TrackSizingFunction {
    match to_grid_track(track) {
        GridTemplateComponent::Single(size) => size,
        GridTemplateComponent::Repeat(_) => TrackSizingFunction::AUTO,
    }
}

fn parts_to_taffy(parts: Vec<LaidTrack>) -> Vec<GridTemplateComponent<String>> {
    parts
        .into_iter()
        .map(|part| match part {
            LaidTrack::One(track) => to_grid_track(track),
            LaidTrack::Auto {
                fill,
                tracks,
                names,
            } => {
                let named = names.iter().any(|g| !g.is_empty());
                GridTemplateComponent::Repeat(GridTemplateRepetition {
                    count: if fill {
                        RepetitionCount::AutoFill
                    } else {
                        RepetitionCount::AutoFit
                    },
                    tracks: tracks.into_iter().map(to_sizing).collect(),
                    line_names: if named { names } else { Vec::new() },
                })
            }
        })
        .collect()
}

fn auto_repeat(css: Option<&str>) -> bool {
    css.is_some_and(|s| s.contains("auto-fill") || s.contains("auto-fit"))
}

pub(crate) fn grid_line(v: &Option<String>) -> GridPlacement<String> {
    const MAX_GRID_LINE: i32 = 10_000;
    let Some(v) = v else {
        return GridPlacement::Auto;
    };
    if v == "auto" {
        return GridPlacement::Auto;
    }
    if let Some(rest) = v.strip_prefix("span ") {
        if let Ok(n) = rest.parse::<u32>()
            && n > 0
        {
            return span(n.min(MAX_GRID_LINE as u32) as u16);
        }
        return GridPlacement::NamedSpan(rest.to_string(), 1);
    }
    if let Ok(n) = v.parse::<i32>()
        && n != 0
    {
        return line(n.clamp(-MAX_GRID_LINE, MAX_GRID_LINE) as i16);
    }
    GridPlacement::NamedLine(v.clone(), 1)
}

/// diting_css track → taffy track: `1fr` maps to minmax(auto, 1fr), a px
/// track is fixed, a % track is fixed percent (taffy resolves it against
/// the grid container's content box), `auto` sizes to content.
pub(crate) fn pack_track_calc(percent: f32, px: f32) -> *const () {
    register_track_expr(TrackExpr::Add { percent, px })
}

fn pack_clamped_calc(percent: f32, px: f32, infl: f32) -> *const () {
    register_track_expr(TrackExpr::ClampedAdd { percent, px, infl })
}

fn pack_track_math(root: u8, nodes: [MathNode; 8]) -> *const () {
    register_track_expr(TrackExpr::Tree { root, nodes })
}

fn expr_track(ptr: *const ()) -> diting_taffy::style::TrackSizingFunction {
    diting_taffy::style::TrackSizingFunction {
        min: diting_taffy::style::MinTrackSizingFunction::calc(ptr),
        max: diting_taffy::style::MaxTrackSizingFunction::calc(ptr),
    }
}

fn calc_track(percent: f32, px: f32) -> diting_taffy::style::TrackSizingFunction {
    expr_track(pack_track_calc(percent, px))
}

fn to_grid_track(track: GridTrack) -> diting_taffy::style::GridTemplateComponent<String> {
    use diting_taffy::style::{
        MaxTrackSizingFunction, MinTrackSizingFunction, TrackSizingFunction,
    };
    match track {
        GridTrack::Fr(f) => {
            let tsf: TrackSizingFunction = fr(f);
            tsf.into()
        }
        GridTrack::Px(px) => {
            let tsf: TrackSizingFunction = length(px);
            tsf.into()
        }
        GridTrack::Percent(p) => {
            let tsf: TrackSizingFunction = percent(p / 100.0);
            tsf.into()
        }
        GridTrack::Calc { percent, px } => calc_track(percent, px).into(),
        GridTrack::Math { root, nodes } => expr_track(pack_track_math(root, nodes)).into(),
        GridTrack::FitContent { percent, px } => fit_limit(percent, px),
        GridTrack::Auto => TrackSizingFunction::AUTO.into(),
        GridTrack::MinMax { min, max } => {
            // min-side fr is invalid CSS; treat it as auto like the spec's
            // clamping does for the min track sizing function.
            let t_min: MinTrackSizingFunction = match min {
                diting_css::TrackSize::Px(px) => length(px),
                diting_css::TrackSize::Percent(p) => percent(p / 100.0),
                diting_css::TrackSize::Calc { percent, px } => {
                    diting_taffy::style::MinTrackSizingFunction::calc(pack_track_calc(percent, px))
                }
                diting_css::TrackSize::Math { root, nodes } => {
                    diting_taffy::style::MinTrackSizingFunction::calc(pack_track_math(root, nodes))
                }
                _ => MinTrackSizingFunction::AUTO,
            };
            let t_max: MaxTrackSizingFunction = match max {
                diting_css::TrackSize::Px(px) => length(px),
                diting_css::TrackSize::Percent(p) => percent(p / 100.0),
                diting_css::TrackSize::Fr(f) => fr(f),
                diting_css::TrackSize::Calc { percent, px } => {
                    diting_taffy::style::MaxTrackSizingFunction::calc(pack_track_calc(percent, px))
                }
                diting_css::TrackSize::Math { root, nodes } => {
                    diting_taffy::style::MaxTrackSizingFunction::calc(pack_track_math(root, nodes))
                }
                _ => MaxTrackSizingFunction::AUTO,
            };
            let tsf: TrackSizingFunction = minmax(t_min, t_max);
            tsf.into()
        }
    }
}

/// `'nav main' 'nav footer'` cell matrix → taffy `GridTemplateAreas`: each
/// distinct name becomes the bounding rectangle of its cells (CSS requires
/// named areas to be rectangular; `.` cells are null). Taffy's resolver then
/// derives the implicit `<name>-start`/`<name>-end` grid lines that
/// `grid-area: <name>` items reference.
fn template_areas_from_matrix(
    matrix: &[Vec<String>],
) -> Option<diting_taffy::style::GridTemplateAreas<String>> {
    use diting_taffy::style::GridTemplateArea;
    use std::collections::HashMap;
    const MAX_GRID_AREA_ROWS: usize = 1_000;
    const MAX_GRID_AREA_COLS: usize = 1_000;
    const MAX_GRID_AREA_CELLS: usize = 100_000;
    let cols = matrix.first()?.len();
    if cols == 0
        || cols > MAX_GRID_AREA_COLS
        || matrix.len() > MAX_GRID_AREA_ROWS
        || matrix.len().saturating_mul(cols) > MAX_GRID_AREA_CELLS
        || matrix.iter().any(|r| r.len() != cols)
    {
        return None;
    }
    let mut areas: Vec<GridTemplateArea<String>> = Vec::new();
    let mut by_name: HashMap<&str, usize> = HashMap::new();
    for (r, row) in matrix.iter().enumerate() {
        for (c, cell) in row.iter().enumerate() {
            if cell == "." {
                continue;
            }
            if let Some(&idx) = by_name.get(cell.as_str()) {
                let a = &mut areas[idx];
                a.row_start = a.row_start.min((r + 1) as u16);
                a.row_end = a.row_end.max((r + 2) as u16);
                a.column_start = a.column_start.min((c + 1) as u16);
                a.column_end = a.column_end.max((c + 2) as u16);
            } else {
                by_name.insert(cell.as_str(), areas.len());
                areas.push(GridTemplateArea {
                    name: cell.clone(),
                    // GridTemplateArea fields are 1-based LINE indices
                    // (row 1 = before the first track), matching how CSS
                    // numbers grid lines. Feeding 0-based track indices
                    // lands items on line 0, which the spec makes invalid
                    // — placement silently degrades to auto.
                    row_start: (r + 1) as u16,
                    row_end: (r + 2) as u16,
                    column_start: (c + 1) as u16,
                    column_end: (c + 2) as u16,
                });
            }
        }
    }
    Some(diting_taffy::style::GridTemplateAreas {
        areas,
        row_count: matrix.len() as u16,
        column_count: cols as u16,
    })
}

/// Padding contribution in px for the content-box→border-box carry-over
/// (percent padding contributes nothing addable — see the % note in
/// to_taffy_style).
pub(crate) fn side_px(v: Option<diting_css::Length>) -> f32 {
    match v {
        Some(diting_css::Length::Px(px)) => px,
        _ => 0.0,
    }
}
