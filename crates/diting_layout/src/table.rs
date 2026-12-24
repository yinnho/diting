//! Table layout (`display: table` family).
//!
//! `build_table` reifies rows as flex rows of cells; `place_table_spans`
//! pins lifted rowspan/colspan cells onto the grid the solve just produced.
//! This module names the cell builders and the measure helpers it uses.

use std::collections::HashMap;

use diting_css::{ComputedStyle, Display as CssDisplay, WhiteSpace};
use diting_dom::tree::{DomTree, NodeId};
use diting_taffy::prelude::{
    auto, AlignItems, Dimension, Display, FlexDirection, FlexWrap, LengthPercentage, Style,
};

use crate::element_build::{build_element, build_normal_sibling};
use crate::flow_tree::FlowTree as TaffyTree;
use crate::image::DecodedImage;
use crate::replaced::pct_height_resolves;
use crate::style_map::{side_px, to_taffy_style};
pub(crate) use crate::table_sizing::place_table_spans;
use crate::table_sizing::size_table;
use crate::text::FontBook;
use crate::text_run::{
    font_context, ifc_white_space, pin_leaf_widths, run_wrapper_style, ws_rank, TextLeaf,
};

/// A `rowspan > 1` cell lifted out of its row wrapper. Its grid slot stays
/// occupied by an invisible placeholder leaf (no `node_map` entry, so paint
/// and hit-testing skip it) that keeps the column-group geometry, while the
/// cell itself becomes an absolutely-positioned child of the table node —
/// the post-layout fixup pass resolves its insets from the final row and
/// placeholder boxes.
pub(super) struct SpanCell {
    pub(super) taffy: diting_taffy::tree::NodeId,
    pub(super) placeholder: diting_taffy::tree::NodeId,
    pub(super) dom: NodeId,
    pub(super) col: usize,
    pub(super) col_span: usize,
    pub(super) row: usize,
    pub(super) row_span: usize,
}

/// One table's build-side record for the post-layout span fixup: the row
/// wrappers tagged with their GRID row index (rows without cells generate
/// no wrapper) and the border inset the absolute offsets resolve against.
pub(super) struct TableSpans {
    pub(super) rows: Vec<(usize, diting_taffy::tree::NodeId)>,
    pub(super) cells: Vec<SpanCell>,
    pub(super) origin: (f32, f32),
}

/// Build-time accumulators threaded through `build_element` for the table
/// engine: the fixup jobs (consumed after the main layout) and the
/// collapsed-border edge marks (consumed by the paint walk).
#[derive(Default)]
pub(crate) struct TableBuildMeta {
    pub(crate) span_jobs: Vec<TableSpans>,
    /// dom id → [top, right, bottom, left]: that border side sits on a
    /// shared grid line under `border-collapse` → paint it at half width
    /// so two adjacent 2px borders read as one 2px line (Chrome centers
    /// the resolved border on the grid line; halves reproduce that for
    /// equal widths. Width conflicts keep proportional halves, not
    /// winner-takes-all — a documented v2 approximation).
    pub(super) collapsed_edges: HashMap<NodeId, [bool; 4]>,
}

// Rows in document order, row groups flattened; CSS `display: table-row`
// children count as rows too (the CSS-authored minimum). The caption and
// the colgroup/col width sources ride the same scan. `row_group` keeps
// each row's thead/tbody/tfoot ancestor (parallel to `rows`) so the
// wrapper assembly can re-group what this scan flattens — a group with
// a real (stand-in) box gets rects/gBCR/sticky for free, and the box is
// what `position: sticky` on a row group keys off in Chrome.
//
// CSS2.2 §17.2.1's anonymous-ROW half: a run of consecutive table
// children that are not rows — table-cells most of all (Fusion's
// `.next-input` puts `display: table-cell` spans directly inside its
// `display: inline-table` root), stray elements, or non-blank text —
// wraps into ONE anonymous row. Previously those children matched no
// arm and vanished, so an inline-table laid out empty.
enum RowSrc {
    Tr(NodeId),
    Anon(Vec<NodeId>),
}

fn flush_anon(
    pending: &mut Vec<NodeId>,
    rows: &mut Vec<RowSrc>,
    row_group: &mut Vec<Option<NodeId>>,
) {
    if !pending.is_empty() {
        rows.push(RowSrc::Anon(std::mem::take(pending)));
        row_group.push(None);
    }
}

// Grid placement (spans batch): each cell claims the leftmost run of
// free column slots wide enough for its colspan; a rowspan cell also
// occupies those slots in the FOLLOWING rows, so later rows skip under
// it — HTML table formatting. Ragged rows keep the leftmost-placement
// behavior of the pre-span engine (no spans ⇒ column == cell index,
// byte-identical attribution to the old path).
pub(super) struct CellSlot {
    pub(super) taffy: diting_taffy::tree::NodeId,
    pub(super) dom: NodeId,
    pub(super) col: usize,
    pub(super) col_span: usize,
    pub(super) row: usize,
    pub(super) row_span: usize,
    /// An invisible slot-holder for a lifted rowspan cell — carries the
    /// column basis but paints nothing and takes no valign treatment.
    pub(super) phantom: bool,
    /// A synthesized anonymous cell (CSS2.2 §17.2.1): no DOM box of its
    /// own, so it takes no collapsed-edge marks and never pins a fixed
    /// column from a member's style.
    pub(super) anon: bool,
}

// CSS2.2 §17.2.1 anonymous cell synthesis: a run of consecutive row
// children that are not table-cells — bare text most of all (a real
// HTML parser foster-parents it out of the table; ours keeps it in
// place, and skipping it here rendered the content invisible) or stray
// elements — wraps into ONE anonymous cell box that claims a column
// slot like any td. Whitespace-only text, comments, and display:none
// elements generate no box.
enum RowItem {
    Cell(NodeId),
    Anon(Vec<NodeId>),
}

/// Per-row cell build of `build_table` (moved out verbatim): grid placement
/// of each cell (rowspan/colspan claims, placeholders owed to rows below),
/// anonymous cell synthesis and the row wrappers.
#[allow(clippy::too_many_arguments)]
fn build_table_rows(
    tree: &DomTree,
    id: NodeId,
    styles: &HashMap<NodeId, ComputedStyle>,
    images: &HashMap<NodeId, DecodedImage>,
    fonts: &FontBook,
    taffy_tree: &mut TaffyTree<TextLeaf>,
    node_map: &mut HashMap<diting_taffy::tree::NodeId, NodeId>,
    flattened: &mut HashMap<NodeId, Vec<diting_taffy::tree::NodeId>>,
    run_wrappers: &mut std::collections::HashSet<diting_taffy::tree::NodeId>,
    meta: &mut TableBuildMeta,
    rows: &[RowSrc],
    col_authored: &mut Vec<Option<f32>>,
    fixed: bool,
    gap: f32,
    is_vertical: bool,
    is_rtl: bool,
    has_explicit_block_size: bool,
    n_rows: usize,
    span_attr: &impl Fn(NodeId, &str) -> usize,
    occupied: &mut [Vec<bool>],
    pend_ph: &mut [Vec<(diting_taffy::tree::NodeId, NodeId, usize, usize)>],
    row_wrappers: &mut Vec<(usize, diting_taffy::tree::NodeId, Vec<CellSlot>)>,
    span_cells: &mut Vec<SpanCell>,
) {
    // Per-table caps on total rowspan placeholders and occupied slot cells so
    // an adversarial N-row × M-cell `rowspan="65534"` table cannot allocate
    // millions of phantom taffy nodes or hundreds of MB of occupancy vectors.
    const MAX_TABLE_PLACEHOLDERS: usize = 32_768;
    const MAX_TABLE_OCCUPIED_CELLS: usize = 250_000;
    let mut total_placeholders = 0usize;
    let mut total_occupied_cells = 0usize;
    for (row_idx, row_src) in rows.iter().enumerate() {
        // An anonymous row has no DOM node: its members are the table's own
        // children, and font context inherits from the table itself.
        let (row_dom, members): (NodeId, Vec<NodeId>) = match row_src {
            RowSrc::Tr(rid) => (*rid, tree.children(*rid)),
            RowSrc::Anon(members) => (id, members.clone()),
        };
        let mut items: Vec<RowItem> = Vec::new();
        for cid in members {
            if styles.get(&cid).and_then(|s| s.display) == Some(CssDisplay::TableCell) {
                items.push(RowItem::Cell(cid));
                continue;
            }
            if tree.with_node(cid, |n| n.is_text()).unwrap_or(false) {
                let blank = tree
                    .with_node(cid, |n| {
                        n.text_content_of_text_node()
                            .unwrap_or("")
                            .trim()
                            .is_empty()
                    })
                    .unwrap_or(true);
                if blank {
                    continue;
                }
            } else if tree
                .with_node(cid, |n| n.as_element().map(|_| ()))
                .flatten()
                .is_none()
                || styles.get(&cid).and_then(|s| s.display) == Some(CssDisplay::None)
            {
                continue;
            }
            match items.last_mut() {
                Some(RowItem::Anon(group)) => group.push(cid),
                _ => items.push(RowItem::Anon(vec![cid])),
            }
        }
        let (row_fs, _, row_lh) = font_context(tree, row_dom, styles, fonts);
        let mut cells: Vec<CellSlot> = Vec::new();
        // Upper bound on total columns per table (matches MAX_AUTHORED_COLS)
        // so adversarial `colspan="1000"` × thousands of cells/rows cannot
        // allocate gigabytes in `occupied`, `col_gutter`, or `col_max`.
        const MAX_TABLE_COLS: usize = 10_000;
        let mut first_free = 0usize;
        for item in items {
            let (cell_dom, mut col_span, anon) = match &item {
                RowItem::Cell(cid) => (*cid, span_attr(*cid, "colspan").min(1000), false),
                RowItem::Anon(group) => (group[0], 1, true),
            };
            let mut row_span = if anon {
                1
            } else {
                span_attr(cell_dom, "rowspan")
                    .min(65534)
                    .min(n_rows - row_idx)
                    .max(1)
            };
            // Leftmost run of col_span free slots in this row. Advance past
            // any leading occupied prefix and jump straight over busy slots
            // so wide rows stay O(N) instead of O(N² × colspan).
            let occ_row = &mut occupied[row_idx];
            while first_free < occ_row.len() && occ_row[first_free] {
                first_free += 1;
            }
            let mut col = first_free;
            loop {
                if col >= MAX_TABLE_COLS {
                    break;
                }
                let span_end = col.saturating_add(col_span).min(MAX_TABLE_COLS);
                if let Some(busy_rel) = occ_row
                    .get(col..span_end.min(occ_row.len()))
                    .and_then(|sl| sl.iter().position(|&b| b))
                {
                    col += busy_rel + 1;
                    continue;
                }
                break;
            }
            if col >= MAX_TABLE_COLS {
                break;
            }
            col_span = col_span.min(MAX_TABLE_COLS - col).max(1);
            if row_span > 1 {
                let rem_ph = MAX_TABLE_PLACEHOLDERS.saturating_sub(total_placeholders);
                row_span = row_span.min(rem_ph.saturating_add(1));
                let rem_occ = MAX_TABLE_OCCUPIED_CELLS.saturating_sub(total_occupied_cells);
                let max_rows_for_occ = (rem_occ / col_span.max(1)).max(1);
                row_span = row_span.min(max_rows_for_occ);
            }
            let Some(cell_node) = (match &item {
                RowItem::Cell(cid) => build_element(
                    tree,
                    *cid,
                    styles,
                    images,
                    fonts,
                    taffy_tree,
                    node_map,
                    flattened,
                    run_wrappers,
                    meta,
                ),
                RowItem::Anon(group) => {
                    // Members build through the normal sibling path (text
                    // runs, inline flattening, replaced atoms included).
                    // An all-inline group sits on one shared line (the same
                    // flex row wrap a text run rides); a block-level member
                    // stacks the group vertically — the block-in-inline
                    // split reads top to bottom.
                    let mut kids: Vec<diting_taffy::tree::NodeId> = Vec::new();
                    for &mid in group {
                        build_normal_sibling(
                            mid,
                            tree,
                            styles,
                            images,
                            fonts,
                            taffy_tree,
                            node_map,
                            flattened,
                            run_wrappers,
                            meta,
                            false,
                            row_fs,
                            row_lh,
                            &mut kids,
                        );
                    }
                    if kids.is_empty() {
                        None
                    } else {
                        let any_block = group.iter().any(|&mid| {
                            if tree.with_node(mid, |n| n.is_text()).unwrap_or(false) {
                                return false;
                            }
                            // Same default as build_normal_sibling: an element
                            // with no computed display is block-level.
                            !matches!(
                                styles.get(&mid).and_then(|s| s.display),
                                Some(CssDisplay::Inline) | Some(CssDisplay::InlineBlock)
                            )
                        });
                        // Two-level shape, mirroring a real cell: the OUTER
                        // node is the cell the pin pass restyles into a
                        // valign flex-COLUMN (a single-level row-wrap container
                        // would get clobbered into a column and stack its run
                        // wrappers); the inner node carries the content.
                        let inner = if any_block {
                            // Block-level member: the group stacks vertically
                            // — the block-in-inline split reads top to bottom.
                            taffy_tree
                                .new_with_children(
                                    Style {
                                        display: Display::Block,
                                        ..Default::default()
                                    },
                                    &kids,
                                )
                                .ok()
                        } else {
                            // All-inline: merge the per-member run wrappers
                            // into ONE wrapper, the same shape a real cell's
                            // mixed run builds — nested wrappers inside a
                            // wrap container wrap at exact-fit widths. Kids
                            // are reparented before the empty shells drop
                            // (the span-flatten order at the sibling path).
                            // ONLY true run wrappers are shells: a bare
                            // member in `kids` — an out-of-flow replaced
                            // atom leaf or abs-positioned inline box pushed
                            // straight to `direct` — owns its node_map
                            // entry; unwrapping-and-freeing it would strand
                            // a stale SlotMap key and panic the reparent
                            // pass on every rebuild (#119).
                            let mut leaves: Vec<diting_taffy::tree::NodeId> = Vec::new();
                            let mut shells: Vec<diting_taffy::tree::NodeId> = Vec::new();
                            for w in &kids {
                                if run_wrappers.contains(w) {
                                    shells.push(*w);
                                    leaves.extend(
                                        taffy_tree.children(*w).unwrap_or_default().to_vec(),
                                    );
                                } else {
                                    leaves.push(*w);
                                }
                            }
                            for w in shells {
                                run_wrappers.remove(&w);
                                let _ = taffy_tree.remove(w);
                            }
                            // #158: the merged run inherits the members' most
                            // restrictive white-space — a nowrap inline split
                            // by a block keeps its pieces on one line.
                            let ws = group.iter().fold(WhiteSpace::Normal, |acc, &mid| {
                                let is_text = tree.with_node(mid, |n| n.is_text()).unwrap_or(false);
                                let w = ifc_white_space(tree, styles, mid, is_text);
                                if ws_rank(w) > ws_rank(acc) {
                                    w
                                } else {
                                    acc
                                }
                            });
                            if ws.no_soft_wrap() {
                                pin_leaf_widths(taffy_tree, &leaves);
                            }
                            match taffy_tree.new_with_children(run_wrapper_style(ws), &leaves) {
                                Ok(wrapper) => {
                                    run_wrappers.insert(wrapper);
                                    Some(wrapper)
                                }
                                Err(_) => None,
                            }
                        };
                        match inner {
                            Some(inner) => taffy_tree
                                .new_with_children(Style::default(), &[inner])
                                .ok(),
                            None => None,
                        }
                    }
                }
            }) else {
                continue; // display:none builds no box and claims no slot
            };
            // Fixed layout: a first-row single-column cell pins its column
            // (the computed width already folds the td/th `width` attribute
            // hint in below every author declaration). A `<col>` width
            // outranks it — CSS2.2 §17.5.2.1: the col element sets the
            // column, the first-row cell only fills a column the cols left
            // auto.
            if fixed && !anon && row_idx == 0 && col_span == 1 {
                let w = styles
                    .get(&cell_dom)
                    .and_then(|s| s.width)
                    .and_then(|l| match l {
                        diting_css::Length::Px(px) => Some(px),
                        _ => None,
                    })
                    .filter(|w| *w > 0.0);
                if let Some(px) = w {
                    if col_authored.len() < col + 1 {
                        col_authored.resize(col + 1, None);
                    }
                    if col_authored[col].is_none() {
                        col_authored[col] = Some(px);
                    }
                }
            }
            // Claim the slots in this row and (for a rowspan) the rows below.
            for occ in &mut occupied[row_idx..row_idx + row_span] {
                let target_len = col + col_span;
                if occ.len() < target_len {
                    let grow = target_len - occ.len();
                    if total_occupied_cells.saturating_add(grow) > MAX_TABLE_OCCUPIED_CELLS {
                        break;
                    }
                    total_occupied_cells = total_occupied_cells.saturating_add(grow);
                    occ.resize(target_len, false);
                }
                occ[col..target_len].fill(true);
            }
            if row_span > 1 {
                // Lift the cell out of the flow: an invisible placeholder
                // holds its slot in this row (sized later to the column
                // group, so the row keeps its geometry), the real box joins
                // the table node as an absolute child once the fixup pass
                // knows the final bands. Every continuation row gets its own
                // placeholder too — same slot, same column basis.
                if let Ok(placeholder) = taffy_tree.new_leaf(Style::default()) {
                    span_cells.push(SpanCell {
                        taffy: cell_node,
                        placeholder,
                        dom: cell_dom,
                        col,
                        col_span,
                        row: row_idx,
                        row_span,
                    });
                    cells.push(CellSlot {
                        taffy: placeholder,
                        dom: cell_dom,
                        col,
                        col_span,
                        row: row_idx,
                        row_span,
                        phantom: true,
                        anon,
                    });
                    for pend in &mut pend_ph[row_idx + 1..row_idx + row_span] {
                        if total_placeholders >= MAX_TABLE_PLACEHOLDERS {
                            break;
                        }
                        if let Ok(ph) = taffy_tree.new_leaf(Style::default()) {
                            total_placeholders += 1;
                            pend.push((ph, cell_dom, col, col_span));
                        }
                    }
                } else {
                    cells.push(CellSlot {
                        taffy: cell_node,
                        dom: cell_dom,
                        col,
                        col_span,
                        row: row_idx,
                        row_span,
                        phantom: false,
                        anon,
                    });
                }
            } else {
                cells.push(CellSlot {
                    taffy: cell_node,
                    dom: cell_dom,
                    col,
                    col_span,
                    row: row_idx,
                    row_span: 1,
                    phantom: false,
                    anon,
                });
            }
        }
        // Slot order is column order: with rowspans above, a later DOM cell
        // can land LEFT of an earlier one (the earlier one's leftmost free
        // run jumped past occupied slots). Stable sort keeps DOM order
        // within a column (impossible — slots are exclusive — but cheap).
        cells.extend(
            pend_ph[row_idx]
                .drain(..)
                .map(|(ph, dom, col, col_span)| CellSlot {
                    taffy: ph,
                    dom,
                    col,
                    col_span,
                    row: row_idx,
                    row_span: 1,
                    phantom: true,
                    anon: false,
                }),
        );
        cells.sort_by_key(|c| c.col);
        if cells.is_empty() {
            continue;
        }
        // The `height` attribute on tr (blitz#507) landed in the tr's
        // computed style as a px presentational hint; the wrapper is
        // synthetic, so carry it across here. Spec: it's a MINIMUM row
        // height — the row still grows for taller cells (STRETCH below).
        // An anonymous row has no tr: no authored height to carry.
        let row_height = match row_src {
            RowSrc::Tr(rid) => styles
                .get(rid)
                .and_then(|s| s.height)
                .and_then(|l| match l {
                    diting_css::Length::Px(px) => Some(px),
                    _ => None,
                }),
            RowSrc::Anon(_) => None,
        };
        let row_dir = match (is_vertical, is_rtl) {
            (false, false) => FlexDirection::Row,
            (false, true) => FlexDirection::RowReverse,
            (true, false) => FlexDirection::Column,
            (true, true) => FlexDirection::ColumnReverse,
        };
        let row_style = Style {
            display: Display::Flex,
            flex_direction: row_dir,
            align_items: AlignItems::STRETCH,
            flex_wrap: FlexWrap::NoWrap,
            flex_grow: if has_explicit_block_size && row_height.is_none() {
                1.0
            } else {
                0.0
            },
            gap: diting_taffy::geometry::Size {
                width: LengthPercentage::length(if is_vertical { 0.0 } else { gap }),
                height: LengthPercentage::length(if is_vertical { gap } else { 0.0 }),
            },
            size: if is_vertical {
                diting_taffy::geometry::Size {
                    width: row_height.map(Dimension::length).unwrap_or_else(auto),
                    height: auto(),
                }
            } else {
                diting_taffy::geometry::Size {
                    width: auto(),
                    height: row_height.map(Dimension::length).unwrap_or_else(auto),
                }
            },
            ..Default::default()
        };
        let cell_nodes: Vec<diting_taffy::tree::NodeId> = cells.iter().map(|c| c.taffy).collect();
        if let Ok(row_node) = taffy_tree.new_with_children(row_style, &cell_nodes) {
            // Only a real tr owns a DOM node to attribute the wrapper to;
            // an anonymous row's wrapper stays a pure layout stand-in.
            if let RowSrc::Tr(rid) = row_src {
                node_map.insert(row_node, *rid);
            }
            row_wrappers.push((row_idx, row_node, cells));
        }
    }
}

/// Collapsed-border gutters of `build_table` (blitz #1005 absorption, #205;
/// moved out verbatim): under collapse the cell borders are the grid lines,
/// each cell carries half its gutters as padding. Returns (column, row)
/// gutter widths.
fn collapsed_gutters(
    style: &ComputedStyle,
    styles: &HashMap<NodeId, ComputedStyle>,
    taffy_tree: &mut TaffyTree<TextLeaf>,
    n_rows: usize,
    row_wrappers: &[(usize, diting_taffy::tree::NodeId, Vec<CellSlot>)],
    span_cells: &[SpanCell],
) -> (Vec<f32>, Vec<f32>) {
    // --- collapsed-border gutters (blitz #1005 absorption, #205) ---------
    // Under collapse the cell borders ARE the grid lines: their space is a
    // shared gutter between cells, not per-cell border-box inflation.
    // Chrome lays `2×(width:100;border:10)` out at 220px; the per-cell
    // border model computed 240 (#205). Model: every grid line's gutter =
    // the max of the adjacent cell borders on it; each cell side reserves
    // HALF its gutters as padding, the layout border drops to zero, and
    // the paint walk's collapsed-edge halving centers internal lines on
    // the seam (each neighbor paints its half inside its own gutter).
    // Outer lines read at half weight — Chrome centers them on the table
    // edge with the outer half outside the box; v1 keeps them inside.
    let mut col_gutter: Vec<f32> = Vec::new();
    let mut row_gutter: Vec<f32> = vec![0.0; n_rows + 1];
    if matches!(
        style.border_collapse,
        Some(diting_css::BorderCollapse::Collapse)
    ) {
        let edge_px = |dom: NodeId| -> [f32; 4] {
            styles
                .get(&dom)
                .map(|s| {
                    if s.border_style.is_some() {
                        [
                            side_px(s.border_width.top),
                            side_px(s.border_width.right),
                            side_px(s.border_width.bottom),
                            side_px(s.border_width.left),
                        ]
                    } else {
                        [0.0; 4]
                    }
                })
                .unwrap_or([0.0; 4])
        };
        // (edges, col, col_span, row, row_span) — real cells only; anon
        // cells own no border style and phantoms paint nothing.
        let mut all: Vec<([f32; 4], usize, usize, usize, usize)> = Vec::new();
        let mut total_cols = 0usize;
        for (_, _, cells) in row_wrappers.iter() {
            for cell in cells {
                if cell.phantom || cell.anon {
                    continue;
                }
                total_cols = total_cols.max(cell.col + cell.col_span);
                all.push((
                    edge_px(cell.dom),
                    cell.col,
                    cell.col_span,
                    cell.row,
                    cell.row_span,
                ));
            }
        }
        for cell in span_cells.iter() {
            total_cols = total_cols.max(cell.col + cell.col_span);
            all.push((
                edge_px(cell.dom),
                cell.col,
                cell.col_span,
                cell.row,
                cell.row_span,
            ));
        }
        col_gutter = vec![0.0; total_cols + 1];
        for (e, col, cspan, row, rspan) in &all {
            col_gutter[*col] = col_gutter[*col].max(e[3]);
            col_gutter[*col + *cspan] = col_gutter[*col + *cspan].max(e[1]);
            row_gutter[*row] = row_gutter[*row].max(e[0]);
            row_gutter[*row + *rspan] = row_gutter[*row + *rspan].max(e[2]);
        }
        let patch_cell = |taffy_tree: &mut TaffyTree<TextLeaf>,
                          node: diting_taffy::tree::NodeId,
                          cell_dom: Option<NodeId>,
                          col: usize,
                          cspan: usize,
                          row: usize,
                          rspan: usize| {
            let Ok(mut st) = taffy_tree.style(node).cloned() else {
                return;
            };
            // Anonymous / phantom cells own no border, so the gutters (sized
            // from real cells) may not reach them.
            let half = |g: &[f32], i: usize| g.get(i).copied().unwrap_or(0.0) / 2.0;
            let gl = half(&col_gutter, col);
            let gr = half(&col_gutter, col + cspan);
            let gt = half(&row_gutter, row);
            let gb = half(&row_gutter, row + rspan);
            st.border = diting_taffy::geometry::Rect {
                top: LengthPercentage::length(0.0),
                right: LengthPercentage::length(0.0),
                bottom: LengthPercentage::length(0.0),
                left: LengthPercentage::length(0.0),
            };
            let widen = |cur: &LengthPercentage, half: f32| -> LengthPercentage {
                match cur.expand() {
                    diting_taffy::style::ExpandedLengthPercentage::Length(v) => {
                        LengthPercentage::length(v + half)
                    }
                    _ => *cur,
                }
            };
            st.padding.top = widen(&st.padding.top, gt);
            st.padding.right = widen(&st.padding.right, gr);
            st.padding.bottom = widen(&st.padding.bottom, gb);
            st.padding.left = widen(&st.padding.left, gl);
            // A content-box authored px size was mapped over by the OLD
            // border and padding at build time — retarget it at the new
            // gutter halves so the authored CONTENT size survives.
            if let Some(dom) = cell_dom {
                if let Some(cs) = styles.get(&dom) {
                    let border_box =
                        matches!(cs.box_sizing, Some(diting_css::BoxSizing::BorderBox));
                    let e = edge_px(dom);
                    if !border_box && matches!(cs.width, Some(diting_css::Length::Px(_))) {
                        if let diting_taffy::style::ExpandedDimension::Length(w) =
                            st.size.width.expand()
                        {
                            st.size.width = Dimension::length(w - e[1] - e[3] + gl + gr);
                        }
                    }
                    if !border_box && matches!(cs.height, Some(diting_css::Length::Px(_))) {
                        if let diting_taffy::style::ExpandedDimension::Length(h) =
                            st.size.height.expand()
                        {
                            st.size.height = Dimension::length(h - e[0] - e[2] + gt + gb);
                        }
                    }
                }
            }
            let _ = taffy_tree.set_style(node, st);
        };
        for (_, _, cells) in row_wrappers.iter() {
            for cell in cells {
                if cell.phantom {
                    continue;
                }
                patch_cell(
                    taffy_tree,
                    cell.taffy,
                    (!cell.anon).then_some(cell.dom),
                    cell.col,
                    cell.col_span,
                    cell.row,
                    cell.row_span,
                );
            }
        }
        for cell in span_cells.iter() {
            patch_cell(
                taffy_tree,
                cell.taffy,
                Some(cell.dom),
                cell.col,
                cell.col_span,
                cell.row,
                cell.row_span,
            );
        }
    }

    (col_gutter, row_gutter)
}

/// Table layout (display:table family), v1 model:
///
/// The table becomes a taffy flex COLUMN of row wrappers; each row wrapper
/// is a non-wrapping flex ROW of its cells (cells themselves build through
/// the normal element paths, so every inline/block behavior inside a cell
/// keeps working); thead/tbody/tfoot flatten into their tr children.
///
/// Column alignment comes from a pre-measure pass — each row wrapper is laid
/// out at max-content width, per-column maxima are collected, then every
/// cell's flex-basis is pinned to its column max (grow 0 / shrink 1). With
/// a uniform basis per column, taffy's proportional shrink/grow preserves
/// alignment under ANY final table width (authored or shrink-to-fit), so
/// columns line up across rows the way a real table algorithm produces.
///
/// Width: authored table width passes through; otherwise the table
/// shrink-to-fits the summed column maxima with a 100%-of-containing-block
/// max clamp (the same fit-content idiom `resolve_sizing_keywords` uses).
/// `border-collapse: collapse` realizes as zero gaps between rows/cells;
/// the separate initial gets Chrome's default 2px border-spacing.
///
/// v1 known limits: caption renders top-only
/// (caption-side:bottom unstyled); colgroup/col contribute widths only;
/// `table-layout: fixed` requires an authored table width (an auto-width
/// fixed table falls back to the auto algorithm).
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_table(
    tree: &DomTree,
    id: NodeId,
    style: &ComputedStyle,
    styles: &HashMap<NodeId, ComputedStyle>,
    images: &HashMap<NodeId, DecodedImage>,
    fonts: &FontBook,
    taffy_tree: &mut TaffyTree<TextLeaf>,
    node_map: &mut HashMap<diting_taffy::tree::NodeId, NodeId>,
    flattened: &mut HashMap<NodeId, Vec<diting_taffy::tree::NodeId>>,
    run_wrappers: &mut std::collections::HashSet<diting_taffy::tree::NodeId>,
    meta: &mut TableBuildMeta,
) -> Option<diting_taffy::tree::NodeId> {
    let tag_of = |nid: NodeId| -> String {
        tree.with_node(nid, |n| n.as_element().map(|e| e.local.to_string()))
            .flatten()
            .unwrap_or_default()
    };
    let mut rows: Vec<RowSrc> = Vec::new();
    let mut row_group: Vec<Option<NodeId>> = Vec::new();
    let mut caption_id: Option<NodeId> = None;
    let mut col_nodes: Vec<NodeId> = Vec::new();
    let mut anon_pending: Vec<NodeId> = Vec::new();
    for child in tree.children(id) {
        // Box-less children never open an anonymous row: blank text and
        // display:none (same skips as the per-row cell scan below).
        let generates_box = if tree.with_node(child, |n| n.is_text()).unwrap_or(false) {
            tree.with_node(child, |n| {
                n.text_content_of_text_node().map(|t| !t.trim().is_empty())
            })
            .flatten()
            .unwrap_or(false)
        } else {
            styles.get(&child).and_then(|s| s.display) != Some(CssDisplay::None)
        };
        match tag_of(child).as_str() {
            "tr" => {
                flush_anon(&mut anon_pending, &mut rows, &mut row_group);
                rows.push(RowSrc::Tr(child));
                row_group.push(None);
            }
            "caption" => caption_id = caption_id.or(Some(child)),
            _ if styles.get(&child).and_then(|s| s.display) == Some(CssDisplay::TableCaption) => {
                caption_id = caption_id.or(Some(child))
            }
            "colgroup" | "col" => col_nodes.push(child),
            "thead" | "tbody" | "tfoot" => {
                flush_anon(&mut anon_pending, &mut rows, &mut row_group);
                for gc in tree
                    .children(child)
                    .into_iter()
                    .filter(|gc| tag_of(*gc) == "tr")
                {
                    rows.push(RowSrc::Tr(gc));
                    row_group.push(Some(child));
                }
            }
            _ => {
                if styles.get(&child).and_then(|s| s.display) == Some(CssDisplay::TableRow) {
                    flush_anon(&mut anon_pending, &mut rows, &mut row_group);
                    rows.push(RowSrc::Tr(child));
                    row_group.push(None);
                } else if generates_box {
                    anon_pending.push(child);
                }
            }
        }
    }
    flush_anon(&mut anon_pending, &mut rows, &mut row_group);

    // `collapse` = shared borders → zero gaps; separate (the UA initial)
    // gets Chrome's default 2px border-spacing. Same value on both axes:
    // vertical between row wrappers, horizontal between cells.
    let (gap_x, gap_y) = match style.border_collapse {
        Some(diting_css::BorderCollapse::Collapse) => (0.0, 0.0),
        _ => style.border_spacing.unwrap_or((2.0, 2.0)),
    };
    let gap = gap_x;

    let n_rows = rows.len();
    let mut occupied: Vec<Vec<bool>> = vec![Vec::new(); n_rows];
    let span_attr = |cid: NodeId, name: &str| -> usize {
        tree.with_node(cid, |n| n.get_attribute(name).map(|v| v.to_string()))
            .flatten()
            .and_then(|v: String| v.trim().parse::<usize>().ok())
            .filter(|v| *v >= 1)
            .unwrap_or(1)
    };
    // `table-layout: fixed` needs an authored table width (an auto-width
    // fixed table falls back to the auto algorithm — the browser guidance
    // posture for "fixed needs width"). Under fixed, column widths come
    // from authored sources only: colgroup/col `width` attributes and
    // first-row cells; later-row content never widens a column. The
    // content-measurement passes still run (row heights under rowspan read
    // them), but the pinning below ignores their column maxima.
    let fixed =
        matches!(style.table_layout, Some(diting_css::TableLayout::Fixed)) && style.width.is_some();
    // Per-column authored widths for the fixed layout. None = auto column
    // (its share of the leftover width comes from flex-grow at layout).
    let mut col_authored: Vec<Option<f32>> = Vec::new();
    if fixed && !col_nodes.is_empty() {
        let px_attr = |nid: NodeId| -> Option<f32> {
            tree.with_node(nid, |n| {
                n.get_attribute("width").map(|v| v.trim().to_string())
            })
            .flatten()
            .and_then(|v| {
                // HTML bare number; tolerate a px suffix (pages write
                // width="100px" against the spec). Percentages stay
                // unparsed — no resolved table width to fold against.
                let t = v.trim();
                let t = t.strip_suffix("px").map(str::trim).unwrap_or(t);
                t.parse::<f32>().ok().filter(|w| w.is_finite() && *w > 0.0)
            })
        };
        for cn in &col_nodes {
            // A colgroup's own width covers its span when it carries no col
            // children; each col child carries its own (span spreads one
            // width over a run of columns).
            let cols: Vec<NodeId> = tree
                .children(*cn)
                .into_iter()
                .filter(|gc| tag_of(*gc) == "col")
                .collect();
            const MAX_COL_SPAN: usize = 1000;
            const MAX_AUTHORED_COLS: usize = 10_000;
            let sources: Vec<(NodeId, usize)> = if cols.is_empty() {
                vec![(*cn, span_attr(*cn, "span").min(MAX_COL_SPAN))]
            } else {
                cols.into_iter()
                    .map(|c| (c, span_attr(c, "span").min(MAX_COL_SPAN)))
                    .collect()
            };
            for (c, span) in sources {
                let authored = px_attr(c);
                let start = col_authored.len();
                let target = start.saturating_add(span).min(MAX_AUTHORED_COLS);
                if target <= start {
                    break;
                }
                col_authored.resize(target, None);
                if let Some(w) = authored {
                    for slot in &mut col_authored[start..target] {
                        *slot = Some(w);
                    }
                }
            }
        }
    }
    let mut span_cells: Vec<SpanCell> = Vec::new();
    // Placeholders owed to rows below by rowspan cells processed above: each
    // continuation row needs its own slot-holder leaf (a taffy node has one
    // parent), else its own cells collapse to x=0.
    let mut pend_ph: Vec<Vec<(diting_taffy::tree::NodeId, NodeId, usize, usize)>> =
        vec![Vec::new(); n_rows];
    // (grid row, wrapper node, cells) — wrappers only exist for rows that
    // produced at least one cell box.
    let mut row_wrappers: Vec<(usize, diting_taffy::tree::NodeId, Vec<CellSlot>)> = Vec::new();
    let is_vertical = matches!(
        style.writing_mode,
        Some(
            diting_css::WritingMode::VerticalLr
                | diting_css::WritingMode::VerticalRl
                | diting_css::WritingMode::SidewaysLr
                | diting_css::WritingMode::SidewaysRl
        )
    );
    let is_vrl = matches!(
        style.writing_mode,
        Some(diting_css::WritingMode::VerticalRl | diting_css::WritingMode::SidewaysRl)
    );
    let is_rtl = matches!(style.direction, Some(diting_css::TextDirection::Rtl));
    let has_explicit_block_size = if is_vertical {
        style.width.is_some()
    } else {
        style.height.is_some()
    };
    build_table_rows(
        tree,
        id,
        styles,
        images,
        fonts,
        taffy_tree,
        node_map,
        flattened,
        run_wrappers,
        meta,
        &rows,
        &mut col_authored,
        fixed,
        gap,
        is_vertical,
        is_rtl,
        has_explicit_block_size,
        n_rows,
        &span_attr,
        &mut occupied,
        &mut pend_ph,
        &mut row_wrappers,
        &mut span_cells,
    );
    // The caption box rides first: a block-flow first child of the table,
    // spanning its width (caption-side top is the UA default; bottom is out
    // of scope for v1). Previously the element was dropped entirely — no box
    // built — so wikipedia infobox captions were invisible.
    let mut table_children: Vec<diting_taffy::tree::NodeId> =
        Vec::with_capacity(row_wrappers.len());
    let mut caption_node: Option<diting_taffy::tree::NodeId> = None;
    if let Some(cap) = caption_id {
        if let Some(cap_node) = build_element(
            tree,
            cap,
            styles,
            images,
            fonts,
            taffy_tree,
            node_map,
            flattened,
            run_wrappers,
            meta,
        ) {
            // A caption sizes the table by its longest word, not its line.
            taffy_tree.mark_min_as_max(cap_node);
            caption_node = Some(cap_node);
        }
    }
    // Re-group consecutive rows that share a thead/tbody/tfoot ancestor
    // into a group wrapper (flex column, same border-spacing gap, keyed to
    // the group's DOM id). Geometry is unchanged: the table's own gap still
    // spaces the top-level children, and each group's internal gap spaces
    // its rows, so the total inter-row gaps are exactly the pre-grouping
    // N-1. What the wrapper BUYS: the group lands in node_map, so the
    // harvest gives it a rect — gBCR, backgrounds, and `position: sticky`
    // on row groups (Chrome sticks the whole group) all inherit the box.
    {
        let mut gi = 0usize;
        while gi < row_wrappers.len() {
            let (row_idx, row_node, _) = &row_wrappers[gi];
            match row_group.get(*row_idx).copied().flatten() {
                None => {
                    table_children.push(*row_node);
                    gi += 1;
                }
                Some(group_dom) => {
                    let mut members = vec![*row_node];
                    gi += 1;
                    while gi < row_wrappers.len()
                        && row_group.get(row_wrappers[gi].0).copied().flatten() == Some(group_dom)
                    {
                        members.push(row_wrappers[gi].1);
                        gi += 1;
                    }
                    let group_dir = if !is_vertical {
                        FlexDirection::Column
                    } else if is_vrl {
                        FlexDirection::RowReverse
                    } else {
                        FlexDirection::Row
                    };
                    let group_style = Style {
                        display: Display::Flex,
                        flex_direction: group_dir,
                        align_items: AlignItems::STRETCH,
                        flex_wrap: FlexWrap::NoWrap,
                        flex_grow: if has_explicit_block_size {
                            members.len() as f32
                        } else {
                            0.0
                        },
                        gap: diting_taffy::geometry::Size {
                            width: LengthPercentage::length(if is_vertical { gap_y } else { 0.0 }),
                            height: LengthPercentage::length(if is_vertical { 0.0 } else { gap_y }),
                        },
                        ..Default::default()
                    };
                    if let Ok(group_node) = taffy_tree.new_with_children(group_style, &members) {
                        node_map.insert(group_node, group_dom);
                        table_children.push(group_node);
                    } else {
                        table_children.extend(members);
                    }
                }
            }
        }
    }
    let mut grid_style = to_taffy_style(style, pct_height_resolves(tree, styles, id));
    if is_vertical {
        grid_style.flex_direction = if is_vrl {
            FlexDirection::RowReverse
        } else {
            FlexDirection::Row
        };
        grid_style.gap = diting_taffy::geometry::Size {
            width: LengthPercentage::length(gap_y),
            height: LengthPercentage::length(0.0),
        };
    }
    if !matches!(
        style.border_collapse,
        Some(diting_css::BorderCollapse::Collapse)
    ) && (gap_x > 0.0 || gap_y > 0.0)
        && (style.width.is_some() || style.height.is_some() || style.border_spacing.is_some())
    {
        // CSS 2.1 §17.6.1: separated-borders tables reserve outer border-spacing
        // around the cell grid between the table's border/padding edge and the
        // outer cells.
        let (pad_x, pad_y) = if is_vertical {
            (gap_y, gap_x)
        } else {
            (gap_x, gap_y)
        };
        let add_lp = |cur: LengthPercentage, extra: f32| -> LengthPercentage {
            match cur.expand() {
                diting_taffy::style::ExpandedLengthPercentage::Length(v) => {
                    LengthPercentage::length(v + extra)
                }
                _ => cur,
            }
        };
        grid_style.padding.left = add_lp(grid_style.padding.left, pad_x);
        grid_style.padding.right = add_lp(grid_style.padding.right, pad_x);
        grid_style.padding.top = add_lp(grid_style.padding.top, pad_y);
        grid_style.padding.bottom = add_lp(grid_style.padding.bottom, pad_y);
    }
    let mut wrapper_outer_style: Option<Style> = None;
    if caption_node.is_some() {
        // CSS 2.1 §17.4: the table wrapper box wraps caption + table grid
        // box with zero gap/border/padding, carrying the table's outer
        // margin and positioning while the grid box keeps width/height/border/padding.
        let mut ws = Style {
            display: Display::Flex,
            flex_direction: FlexDirection::Column,
            align_items: AlignItems::STRETCH,
            flex_wrap: FlexWrap::NoWrap,
            position: grid_style.position,
            inset: grid_style.inset,
            margin: grid_style.margin,
            ..Default::default()
        };
        if style.display_inline_table {
            ws.align_self = grid_style.align_self;
        }
        grid_style.position = diting_taffy::prelude::Position::Relative;
        grid_style.inset = diting_taffy::geometry::Rect::auto();
        grid_style.margin = diting_taffy::geometry::Rect::zero();
        wrapper_outer_style = Some(ws);
    }
    let table_node = if table_children.is_empty() {
        taffy_tree.new_leaf(grid_style).ok()?
    } else {
        taffy_tree
            .new_with_children(grid_style, &table_children)
            .ok()?
    };

    if !row_wrappers.is_empty() {
        let (col_gutter, row_gutter) = collapsed_gutters(
            style,
            styles,
            taffy_tree,
            n_rows,
            &row_wrappers,
            &span_cells,
        );
        size_table(
            style,
            styles,
            fonts,
            taffy_tree,
            meta,
            &col_authored,
            fixed,
            gap,
            n_rows,
            &row_wrappers,
            &mut span_cells,
            caption_node,
            table_node,
            &col_gutter,
            &row_gutter,
        );
    }

    if let (Some(cap_node), Some(mut ws)) = (caption_node, wrapper_outer_style) {
        let cap_margin_x = caption_id
            .and_then(|cid| styles.get(&cid))
            .map(|cs| side_px(cs.margin.left) + side_px(cs.margin.right))
            .unwrap_or(0.0);
        let cap_has_explicit_w = caption_id
            .and_then(|cid| styles.get(&cid))
            .is_some_and(|cs| matches!(cs.width, Some(diting_css::Length::Px(_))));
        let cap_avail = if cap_has_explicit_w || row_wrappers.is_empty() {
            diting_taffy::prelude::AvailableSpace::MaxContent
        } else {
            diting_taffy::prelude::AvailableSpace::MinContent
        };
        let cap_w = {
            let space = diting_taffy::geometry::Size {
                width: cap_avail,
                height: diting_taffy::prelude::AvailableSpace::MaxContent,
            };
            taffy_tree.disable_rounding();
            let _ = taffy_tree.compute_layout_with_block_measure(
                cap_node,
                space,
                |inputs, nid, ctx, st, block| {
                    crate::float_lines::measure_node(fonts, inputs, nid, ctx, st, block)
                },
            );
            let w = taffy_tree
                .layout(cap_node)
                .ok()
                .map(|l| l.size.width)
                .unwrap_or(0.0);
            taffy_tree.enable_rounding();
            w + cap_margin_x
        };
        let grid_px_w = taffy_tree
            .style(table_node)
            .ok()
            .and_then(|st| st.size.width.into_option());
        if let Some(gw) = grid_px_w {
            ws.size.width = Dimension::length(gw.max(cap_w));
        } else if row_wrappers.is_empty() && style.width.is_none() && cap_w > 0.0 {
            ws.size.width = Dimension::length(cap_w);
        }
        let kids = if style.caption_side_bottom {
            [table_node, cap_node]
        } else {
            [cap_node, table_node]
        };
        if let Ok(wrapper_node) = taffy_tree.new_with_children(ws, &kids) {
            node_map.insert(wrapper_node, id);
            return Some(wrapper_node);
        }
    }
    node_map.insert(table_node, id);
    Some(table_node)
}

#[cfg(test)]
mod table_audit_tests {
    #[test]
    fn round40_right_hand_rowspan_does_not_truncate_occupied_and_huge_colspan_is_bounded() {
        let fonts = crate::diting_fonts::font_book();
        // Row 0 has normal cell (col 0) and rowspan=2 cell (col 1).
        // Row 1 has two cells: cell C must land in col 0 and cell D must skip col 1
        // (occupied by row 0's rowspan) and land in col 2, NOT collide with col 1.
        let html = r#"<html><body style="margin:0"><table style="border-collapse:collapse">
            <tr>
                <td id="a" style="width:40px;height:20px">A</td>
                <td id="b" rowspan="2" style="width:40px;height:40px">B</td>
                <td id="e" style="width:40px;height:20px">E</td>
            </tr>
            <tr>
                <td id="c" style="width:40px;height:20px">C</td>
                <td id="d" style="width:40px;height:20px">D</td>
            </tr>
        </table></body></html>"#;
        let dom = diting_dom::parse_html(html);
        let rules =
            diting_css::parse_stylesheet_for("", (400.0, 200.0), diting_css::CssMediaType::Screen);
        let styles = crate::compute_styles(&dom, &rules, (400.0, 200.0));
        let (rects, _, _, _, _, _) = crate::layout_dom_with_paint_order_and_images(
            &dom, &styles, &fonts, 400.0, 200.0, None, None,
        );
        let find = |id: &str| {
            let nid = dom.get_element_by_id(id).unwrap();
            *rects.get(&nid).unwrap()
        };
        let rb = find("b");
        let rc = find("c");
        let rd = find("d");
        assert!(
            rd.x >= rb.x + rb.width - 1.0,
            "cell D (x={}) must land to the right of rowspan cell B (x={}, w={}), C={:?}",
            rd.x,
            rb.x,
            rb.width,
            rc
        );

        // Adversarial colspan="1000" rowspan="20" grid must stay bounded and fast.
        let mut wide = String::from("<html><body><table>");
        for _ in 0..20 {
            wide.push_str("<tr>");
            for _ in 0..20 {
                wide.push_str("<td colspan='1000' rowspan='20'>x</td>");
            }
            wide.push_str("</tr>");
        }
        wide.push_str("</table></body></html>");
        let wide_dom = diting_dom::parse_html(&wide);
        let wide_styles = crate::compute_styles(&wide_dom, &rules, (400.0, 200.0));
        let _ = crate::layout_dom_with_paint_order_and_images(
            &wide_dom,
            &wide_styles,
            &fonts,
            400.0,
            200.0,
            None,
            None,
        );
    }
}
