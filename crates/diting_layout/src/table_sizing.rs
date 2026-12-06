//! Sizing and post-layout span placement for `display: table` (`table.rs`).
//!
//! `size_table` runs the max-content pre-measure pass, attributes column widths
//! (auto and `table-layout: fixed`), pins flex bases/grow/shrink and cell
//! `vertical-align`, distributes rowspan row heights, records collapsed-border
//! edge marks, lifts rowspan cells, and computes table shrink-to-fit width.
//! `place_table_spans` pins lifted rowspan cells onto their solved grid bands.

use std::collections::HashMap;

use diting_css::ComputedStyle;
use diting_dom::tree::NodeId;
use diting_taffy::prelude::{
    AvailableSpace, Dimension, Display, FlexDirection, JustifyContent, LengthPercentageAuto,
    Position, Size, TaffyAuto,
};

use crate::float_lines;
use crate::flow_tree::FlowTree as TaffyTree;
use crate::solve_fixup::SolveAborted;
use crate::style_map::side_px;
use crate::table::{CellSlot, SpanCell, TableBuildMeta, TableSpans};
use crate::text::FontBook;
use crate::text_run::{leaf_descent, measure_text_leaf, run_tokens, shift_pad, TextLeaf};

/// The `vertical-align` slot (declaration or legacy `valign` attribute,
/// already merged in the cascade) as the cell-content justify rule.
fn cell_valign_justify(styles: &HashMap<NodeId, ComputedStyle>, dom: &NodeId) -> JustifyContent {
    match styles.get(dom).and_then(|s| s.vertical_align) {
        Some(diting_css::VerticalAlign::Top) | Some(diting_css::VerticalAlign::Baseline) => {
            JustifyContent::FLEX_START
        }
        Some(diting_css::VerticalAlign::Bottom) => JustifyContent::FLEX_END,
        // Absent/unknown = Chrome's UA middle default.
        _ => JustifyContent::CENTER,
    }
}

/// Sizing of `build_table`: max-content pre-measure, per-column attribution and
/// pinned bases, rowspan row heights, collapsed edge marks, lifted rowspan
/// cells, and shrink-to-fit.
#[allow(clippy::too_many_arguments)]
pub(super) fn size_table(
    style: &ComputedStyle,
    styles: &HashMap<NodeId, ComputedStyle>,
    fonts: &FontBook,
    taffy_tree: &mut TaffyTree<TextLeaf>,
    meta: &mut TableBuildMeta,
    col_authored: &[Option<f32>],
    fixed: bool,
    gap: f32,
    n_rows: usize,
    row_wrappers: &[(usize, diting_taffy::tree::NodeId, Vec<CellSlot>)],
    span_cells: &mut Vec<SpanCell>,
    caption_node: Option<diting_taffy::tree::NodeId>,
    table_node: diting_taffy::tree::NodeId,
    col_gutter: &[f32],
    row_gutter: &[f32],
) {
    // Pre-measure each row wrapper at max-content and harvest per-column
    // maxima. The measured closure is the same TextLeaf dispatch as the
    // root pass — a plain compute_layout would zero the text runs.
    let measure_pass = |taffy_tree: &mut TaffyTree<TextLeaf>,
                        node: diting_taffy::tree::NodeId|
     -> Option<(f32, f32)> {
        let space = diting_taffy::geometry::Size {
            width: AvailableSpace::MaxContent,
            height: AvailableSpace::MaxContent,
        };
        // Rounding OFF for the pre-measure: word-leaf widths are fractional
        // advances, and taffy's round-to-nearest would drop the fractional
        // residue of a run's sum (61.4 -> 61) — the pinned column then sits
        // BELOW the content width and the final layout wraps a word
        // (batch-58 probe: `AA<span>BB</span>CC` needed 61.4, measured 61,
        // wrapped to two lines). Heights keep the old rounded behavior via
        // .round() at the harvest sites. The layout MUST be read before
        // re-enabling: with rounding off `layout()` reads unrounded_layout
        // (fresh), otherwise it reads final_layout, which the skipped
        // round_layout never wrote — i.e. stale values.
        taffy_tree.disable_rounding();
        let _ = taffy_tree.compute_layout_with_block_measure(
            node,
            space,
            |inputs, id, ctx, style, block| {
                float_lines::measure_node(fonts, inputs, id, ctx, style, block)
            },
        );
        let out = taffy_tree
            .layout(node)
            .ok()
            .map(|l| (l.size.width, l.size.height));
        taffy_tree.enable_rounding();
        out
    };
    // A lifted (rowspan) cell sits in no row wrapper: measure it standalone
    // at the given width availability.
    let measure_cell =
        |taffy_tree: &mut TaffyTree<TextLeaf>,
         node: diting_taffy::tree::NodeId,
         width: AvailableSpace|
         -> (f32, f32) {
            let space = diting_taffy::geometry::Size {
                width,
                height: AvailableSpace::MaxContent,
            };
            taffy_tree.disable_rounding();
            let _ =
                taffy_tree.compute_layout_with_measure(node, space, |inputs, _id, ctx, style| {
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
                            let pad =
                                shift_pad(*baseline_shift, leaf_descent(fonts, *font_size, *bold));
                            let shaped = run_tokens(
                                text,
                                *font_size,
                                *bold,
                                fonts,
                                *mono,
                                *word_spacing,
                                *ws,
                                tokens,
                                *small_caps,
                                *han,
                            );
                            measure_text_leaf(&shaped, *line_height, pad, &inputs, *ws, *line_clamp)
                        }
                        Some(TextLeaf::Word { .. })
                        | Some(TextLeaf::Replaced { .. })
                        | Some(TextLeaf::Pseudo { .. })
                        | None => diting_taffy::compute_leaf_layout(
                            inputs,
                            style,
                            |_, _| 0.0,
                            |_, _| Size::ZERO,
                        ),
                    }
                });
            let out = taffy_tree
                .layout(node)
                .map(|l| (l.size.width, l.size.height))
                .unwrap_or((0.0, 0.0));
            taffy_tree.enable_rounding();
            out
        };
    // Column attribution in two passes: single-column cells land wholly in
    // their column; spanning cells then distribute their DEFICIT equally
    // across the spanned columns (the simple spec algorithm — a group
    // already wide enough takes nothing). Document order within each pass.
    let lifted: HashMap<(usize, usize), diting_taffy::tree::NodeId> = span_cells
        .iter()
        .map(|c| ((c.row, c.col), c.taffy))
        .collect();
    let mut col_max: Vec<f32> = Vec::new();
    let mut pass_b: Vec<(usize, usize, f32)> = Vec::new();
    for (row_idx, row_node, cells) in row_wrappers.iter() {
        if measure_pass(taffy_tree, *row_node).is_none() {
            continue;
        }
        for cell in cells {
            let w = if let Some(real) = lifted.get(&(*row_idx, cell.col)) {
                measure_cell(taffy_tree, *real, AvailableSpace::MaxContent)
                    .0
                    .ceil()
            } else {
                taffy_tree.unrounded_layout(cell.taffy).size.width.ceil()
            };
            if cell.col_span > 1 {
                pass_b.push((cell.col, cell.col_span, w));
            } else {
                if cell.col >= col_max.len() {
                    col_max.resize(cell.col + 1, 0.0);
                }
                col_max[cell.col] = col_max[cell.col].max(w);
            }
        }
    }
    for (col, span, w) in pass_b {
        if col + span > col_max.len() {
            col_max.resize(col + span, 0.0);
        }
        let group = col_max[col..col + span].iter().sum::<f32>() + gap * (span - 1) as f32;
        if w > group {
            let share = (w - group) / span as f32;
            for m in &mut col_max[col..col + span] {
                *m += share;
            }
        }
    }

    // Pin every cell to its column(-group) max: uniform bases per column
    // keep the columns aligned under any final width; a spanning cell's
    // basis is the summed group so surplus and deficit move the group as a
    // unit. grow = basis makes surplus table width distribute across
    // columns proportional to their content width (the auto-layout
    // behavior); a zero-content column gets the minimal grow of 1 so it
    // still absorbs its share of an authored table width (Chrome: a single
    // empty column in `width:100px` is 100px wide). Shrink 1 takes the
    // deficit back proportionally. Both preserve alignment because the
    // ratios are uniform per column.
    let group_width = |col: usize, span: usize| -> f32 {
        let end = (col + span).min(col_max.len());
        let mut w = if col < end {
            col_max[col..end].iter().sum::<f32>()
        } else {
            0.0
        };
        if span > 1 {
            w += gap * (span - 1) as f32;
        }
        w
    };
    // Fixed-layout authored group: the summed spanned authored widths plus
    // interior gaps; None when any spanned column is auto (that group then
    // grows for its equal per-column share of the leftover instead).
    let authored_group = |col: usize, span: usize| -> Option<f32> {
        let end = (col + span).min(col_authored.len());
        (col < end && (col..end).all(|i| col_authored[i].is_some())).then(|| {
            col_authored[col..end]
                .iter()
                .map(|w| w.unwrap_or(0.0))
                .sum::<f32>()
                + if span > 1 {
                    gap * (span - 1) as f32
                } else {
                    0.0
                }
        })
    };
    for (_, _, cells) in row_wrappers.iter() {
        for cell in cells {
            // Fixed: an authored group is exact and frozen (no grow, no
            // shrink); an auto group takes zero basis and grows by its
            // spanned-column count — every row then distributes the same
            // leftover over the same per-column grow total, keeping columns
            // aligned (authored-ness is a property of the column, so rows
            // that cover all columns freeze the same total). Auto keeps the
            // content-measured basis with proportional grow/shrink.
            let (basis, grow, shrink) = if fixed {
                match authored_group(cell.col, cell.col_span) {
                    Some(w) => (w, 0.0, 0.0),
                    None => (0.0, cell.col_span as f32, 0.0),
                }
            } else {
                let basis = group_width(cell.col, cell.col_span);
                (basis, if basis > 0.0 { basis } else { 1.0 }, 1.0)
            };
            if let Ok(mut st) = taffy_tree.style(cell.taffy).cloned() {
                st.flex_basis = Dimension::length(basis);
                st.flex_grow = grow;
                st.flex_shrink = shrink;
                if fixed {
                    // Fixed columns don't clamp to their content: a long cell
                    // wraps or overflows its column instead of widening it.
                    st.min_size.width = LengthPercentageAuto::length(0.0);
                } else if cell.phantom {
                    // A rowspan placeholder holds the lifted cell's width: it counts
                    // toward the row's intrinsic width (nested tables collapsed, #305).
                    st.min_size.width = LengthPercentageAuto::length(basis);
                }
                // vertical-align (blitz#508): the declaration or the legacy
                // valign attribute (same computed slot) moves cell CONTENT,
                // not the box — the cell still fills the row via the
                // wrapper's STRETCH. A flex-column cell plus justify_content
                // models it; absent/unknown values take Chrome's UA middle
                // default (every browser's vertical-align:middle on cells).
                // Placeholders only carry the basis — no content to move.
                if !cell.phantom {
                    st.display = Display::Flex;
                    st.flex_direction = FlexDirection::Column;
                    st.justify_content = cell_valign_justify(styles, &cell.dom);
                }
                let _ = taffy_tree.set_style(cell.taffy, st);
            }
        }
    }

    // --- row heights under rowspan (spans batch) -------------------------
    // Natural heights at the pinned bases (the lifted cells are out of the
    // rows, so rows size to their remaining content); each lifted cell's
    // height need then spreads across its spanned rows — a deficit over
    // their natural sum distributes equally, applied as row min-heights so
    // taller content can still grow a row.
    if !span_cells.is_empty() {
        let mut row_h: Vec<f32> = vec![0.0; n_rows];
        let mut raised: Vec<bool> = vec![false; n_rows];
        for (grid_row, row_node, _) in row_wrappers.iter() {
            if let Some((_, h)) = measure_pass(taffy_tree, *row_node) {
                row_h[*grid_row] = h.round();
            }
        }
        for cell in span_cells.iter() {
            // Under fixed the lifted cell's real width is its authored group;
            // the content-measured group is the fallback for auto groups (the
            // final auto width only exists post-layout — the estimate only
            // shapes this row-height pre-pass).
            let group_w = if fixed {
                authored_group(cell.col, cell.col_span)
                    .unwrap_or_else(|| group_width(cell.col, cell.col_span))
            } else {
                group_width(cell.col, cell.col_span)
            };
            let (_, ch) = measure_cell(taffy_tree, cell.taffy, AvailableSpace::Definite(group_w));
            let ch = ch.round();
            let spanned: Vec<usize> = (cell.row..(cell.row + cell.row_span).min(n_rows)).collect();
            if spanned.is_empty() {
                continue;
            }
            let cur: f32 = spanned.iter().map(|r| row_h[*r]).sum();
            if ch > cur {
                let share = (ch - cur) / spanned.len() as f32;
                for r in spanned {
                    row_h[r] += share;
                    raised[r] = true;
                }
            }
        }
        for (grid_row, row_node, _) in row_wrappers.iter() {
            if raised[*grid_row] {
                if let Ok(mut st) = taffy_tree.style(*row_node).cloned() {
                    st.min_size.height = LengthPercentageAuto::length(row_h[*grid_row]);
                    let _ = taffy_tree.set_style(*row_node, st);
                }
            }
        }
    }

    // --- collapsed-border edge marks (spans batch) -----------------------
    // Under collapse each cell side paints at half width inside its own
    // gutter padding: internal lines from the two neighbors meet centered
    // on the grid line (Chrome's resolved-border rendering for equal
    // widths; unequal widths keep the documented proportional-halves
    // approximation), and outer sides stay inside the table box. A side
    // with no gutter paints nothing — there is no reserved space for it.
    // Marks key off the gutter widths, not grid indices.
    if matches!(
        style.border_collapse,
        Some(diting_css::BorderCollapse::Collapse)
    ) {
        for (_, _, cells) in row_wrappers.iter() {
            for cell in cells {
                // Phantoms paint nothing (no node_map entry); the lifted cell
                // itself carries its true grid extent from its origin row.
                // Anonymous cells own no DOM box either — the mark would land
                // on a member element and halve its authored border.
                if cell.phantom || cell.anon {
                    continue;
                }
                let cend = (cell.col + cell.col_span).min(col_gutter.len().saturating_sub(1));
                let rend = (cell.row + cell.row_span).min(n_rows);
                meta.collapsed_edges.insert(
                    cell.dom,
                    [
                        row_gutter.get(cell.row).copied().unwrap_or(0.0) > 0.0,
                        col_gutter.get(cend).copied().unwrap_or(0.0) > 0.0,
                        row_gutter.get(rend).copied().unwrap_or(0.0) > 0.0,
                        col_gutter.get(cell.col).copied().unwrap_or(0.0) > 0.0,
                    ],
                );
            }
        }
    }

    // Lift the rowspan cells onto the table node as absolute children; the
    // post-layout fixup pass resolves their insets from the final row and
    // placeholder boxes. Taffy resolves a `left/top` inset against the
    // parent's border-box origin plus its border width (flexbox.rs
    // `offset_main = start + border`), so carry the effective border — the
    // row wrappers' own locations already include the table's padding.
    if !span_cells.is_empty() {
        for cell in span_cells.iter() {
            if let Ok(mut st) = taffy_tree.style(cell.taffy).cloned() {
                st.position = Position::Absolute;
                st.flex_grow = 0.0;
                st.flex_shrink = 0.0;
                st.display = Display::Flex;
                st.flex_direction = FlexDirection::Column;
                st.justify_content = cell_valign_justify(styles, &cell.dom);
                let _ = taffy_tree.set_style(cell.taffy, st);
            }
            let _ = taffy_tree.add_child(table_node, cell.taffy);
        }
        meta.span_jobs.push(TableSpans {
            rows: row_wrappers.iter().map(|(g, n, _)| (*g, *n)).collect(),
            cells: std::mem::take(span_cells),
            origin: (
                if style.border_style.is_some() {
                    side_px(style.border_width.left)
                } else {
                    0.0
                },
                if style.border_style.is_some() {
                    side_px(style.border_width.top)
                } else {
                    0.0
                },
            ),
        });
    }

    // Shrink-to-fit: without an authored width (an explicit `width: auto`
    // parses to None too), the table sizes to the summed column maxima
    // plus gaps, capped at the containing block width by a 100% max clamp
    // (the same fit-content idiom resolve_sizing_keywords uses).
    if style.width.is_none() && !col_max.is_empty() {
        let gaps = gap * col_max.len().saturating_sub(1) as f32;
        // The caption's longest word is a floor: a table is never narrower.
        let cap_min = caption_node.map_or(0.0, |c| {
            measure_cell(taffy_tree, c, AvailableSpace::MinContent).0
        });
        let shrink = (col_max.iter().sum::<f32>() + gaps).max(cap_min);
        if shrink > 0.0 {
            if let Ok(mut st) = taffy_tree.style(table_node).cloned() {
                st.size.width = Dimension::length(shrink);
                st.max_size.width = LengthPercentageAuto::percent(1.0);
                let _ = taffy_tree.set_style(table_node, st);
            }
        }
    }
}

/// Table span placement of `layout_solve_rooted`: lifted rowspan/colspan cells
/// take their grid-derived boxes.
pub(crate) fn place_table_spans(
    fonts: &FontBook,
    taffy_tree: &mut TaffyTree<TextLeaf>,
    icb_node: diting_taffy::tree::NodeId,
    available: Size<AvailableSpace>,
    table_meta: &TableBuildMeta,
) -> Result<(), SolveAborted> {
    // --- table span placement (spans batch) --------------------------------
    // The lifted rowspan cells sit on their table node as absolute children
    // with auto insets; now that the final layout exists, read each
    // placeholder's slot geometry and the spanned row wrappers' bands, and
    // pin the real cell over them (width = slot, height = first-row top to
    // last-row bottom). Registry order is inner-table-first (children build
    // before their parent table finishes), so walk it in REVERSE: an outer
    // table's lift re-runs layout before an inner table inside the lifted
    // cell reads its own rows, keeping nested spanned tables honest.
    if !table_meta.span_jobs.is_empty() {
        for job in table_meta.span_jobs.iter().rev() {
            let mut dirty = false;
            for cell in &job.cells {
                let Ok(ph) = taffy_tree.layout(cell.placeholder) else {
                    continue;
                };
                let Some(row_layout) = job
                    .rows
                    .iter()
                    .find(|(g, _)| *g == cell.row)
                    .and_then(|(_, n)| taffy_tree.layout(*n).ok())
                else {
                    continue;
                };
                // Band bottom: the last row wrapper inside the span (clamped
                // when the rowspan ran past the table's last row at build).
                let last = job
                    .rows
                    .iter()
                    .rfind(|(g, _)| *g < cell.row + cell.row_span)
                    .or_else(|| job.rows.last());
                let Some(last_layout) = last.and_then(|(_, n)| taffy_tree.layout(*n).ok()) else {
                    continue;
                };
                // Slot x and band y are table-border-box coordinates: the row
                // wrapper's location already folds the table's border+padding
                // in, the placeholder's location the row wrapper's.
                let x = row_layout.location.x + ph.location.x;
                let y_top = row_layout.location.y;
                let y_bot = last_layout.location.y + last_layout.size.height;
                if let Ok(mut st) = taffy_tree.style(cell.taffy).cloned() {
                    st.position = Position::Absolute;
                    st.inset = diting_taffy::geometry::Rect {
                        left: LengthPercentageAuto::length((x - job.origin.0).max(0.0)),
                        top: LengthPercentageAuto::length((y_top - job.origin.1).max(0.0)),
                        right: LengthPercentageAuto::AUTO,
                        bottom: LengthPercentageAuto::AUTO,
                    };
                    st.size = diting_taffy::geometry::Size {
                        width: Dimension::length(ph.size.width.max(0.0)),
                        height: Dimension::length((y_bot - y_top).max(0.0)),
                    };
                    let _ = taffy_tree.set_style(cell.taffy, st);
                    dirty = true;
                }
            }
            if dirty {
                let re = taffy_tree.compute_layout_with_block_measure(
                    icb_node,
                    available,
                    |inputs, id, ctx, style, block| {
                        float_lines::measure_node(fonts, inputs, id, ctx, style, block)
                    },
                );
                if re.is_err() {
                    return Err(SolveAborted);
                }
            }
        }
    }
    Ok(())
}
