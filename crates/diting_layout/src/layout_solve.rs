//! Public layout entry: solve the box tree, then the `layout_dom*` faces.
//!
//! The public names stay re-exported from the crate root. `SolvedGeometry`'s
//! fields stay crate-visible: the collect walk and the fixup passes read them.
//! This module names the builders and the fixup passes it runs.

use std::collections::{HashMap, HashSet};

use rustc_hash::{FxHashMap, FxHashSet};

use diting_css::ComputedStyle;
use diting_dom::tree::{DomTree, NodeId};
use diting_taffy::prelude::{AvailableSpace, Display, Size, Style};

use crate::Rect;
use crate::element_build::build_element_with_flags;
use crate::float_lines;
use crate::flow_tree::FlowTree as TaffyTree;
use crate::image::{DecodedImage, PersistentImageCache};
use crate::layout_collect::layout_collect;
use crate::paint_items::PaintItem;
use crate::replaced::{repair_replaced_sizes, resolve_img_source};
use crate::solve_fixup::{
    PostSolveStaticEntry, StaticHarvestPlan, StyleLookup, apply_post_solve_static_positions,
    collect_candidate_img_nodes, continue_floats, harvest_needs_static_into, plan_static_positions,
    pre_resolve_icb_calc_widths, re_solve_taffy, repair_box_sizes, repair_calc_widths,
    repair_wrap_host_intrinsics, reparent_out_of_flow_subset, scan_fixup_candidates,
};
use crate::sticky::{LayoutCollect, PseudoHit};
use crate::table::{TableBuildMeta, place_table_spans};
use crate::text::{self, FontBook};
use crate::text_run::{TextLeaf, leaf_descent, run_tokens, shift_pad};
use crate::text_src;

/// Lay a DOM tree out at a fixed viewport size and return each element's
/// absolute border-box rect. Elements are keyed by diting_dom NodeId; the
/// root's containing block is the viewport (a definite-sized root taffy
/// node, so bottom/percentage insets on fixed boxes resolve against it —
/// obscura#675 lineage fix).
pub fn layout_dom(
    tree: &DomTree,
    styles: &HashMap<NodeId, ComputedStyle>,
    fonts: &FontBook,
    viewport_width: f32,
    viewport_height: f32,
) -> HashMap<NodeId, Rect> {
    layout_dom_with_paint(tree, styles, fonts, viewport_width, viewport_height).0
}

/// [`layout_dom`] plus the paint item list in document order (an element's
/// `Bg` precedes the items of its subtree, so a solid background lands
/// under its descendants' ink).
pub fn layout_dom_with_paint(
    tree: &DomTree,
    styles: &HashMap<NodeId, ComputedStyle>,
    fonts: &FontBook,
    viewport_width: f32,
    viewport_height: f32,
) -> (HashMap<NodeId, Rect>, Vec<PaintItem>) {
    layout_dom_with_paint_and_images(
        tree,
        styles,
        fonts,
        viewport_width,
        viewport_height,
        None,
        None,
    )
}

/// [`layout_dom_with_paint`] with an injected table of fetched image bodies
/// (batch 6c): absolute `http(s)`/`file` URL → response body. `<img src>`
/// entries pointing at those URLs decode like data: URLs (PNG only); misses
/// keep the placeholder. The fetch itself is the caller's job — the screenshot
/// prefetch pass fills this from diting_net. `base_url` is the document URL
/// relative srcs resolve against to reach the table's absolute keys (same
/// join the fetchers used).
#[allow(clippy::too_many_arguments)] // Public layout entrypoint passing borrowed DOM, styles, viewport, fonts, and caches
pub fn layout_dom_with_paint_and_images(
    tree: &DomTree,
    styles: &HashMap<NodeId, ComputedStyle>,
    fonts: &FontBook,
    viewport_width: f32,
    viewport_height: f32,
    network_bytes: Option<&HashMap<String, std::sync::Arc<Vec<u8>>>>,
    base_url: Option<&str>,
) -> (HashMap<NodeId, Rect>, Vec<PaintItem>) {
    let (rects, items, _order, _local_geom, _sticky_spans, _scroller_spans) =
        layout_dom_with_paint_order_and_images(
            tree,
            styles,
            fonts,
            viewport_width,
            viewport_height,
            network_bytes,
            base_url,
        );
    (rects, items)
}

/// Map a rect through a CSS-order affine array [a,b,c,d,e,f]: the diagonal
/// fast path keeps the historical two-corner normalize (negative scales
/// mirror); anything else maps all four corners and unions them — Chrome's
/// gBCR bounding-box behavior under rotation. Free-standing so
/// [`expand_wrapped_leaves`] can map through a recorded array — the walk's
/// `Xf` type is fn-local.
pub(crate) fn map_rect_arr(m: [f32; 6], r: Rect) -> Rect {
    if m == [1.0, 0.0, 0.0, 1.0, 0.0, 0.0] {
        return r;
    }
    if m[1] == 0.0 && m[2] == 0.0 {
        let x1 = r.x * m[0] + m[4];
        let y1 = r.y * m[3] + m[5];
        let width = r.width * m[0].abs();
        let height = r.height * m[3].abs();
        Rect {
            x: if m[0] < 0.0 { x1 - width } else { x1 },
            y: if m[3] < 0.0 { y1 - height } else { y1 },
            width,
            height,
        }
    } else {
        let pt = |x: f32, y: f32| (m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5]);
        let (x0, y0) = pt(r.x, r.y);
        let (x1, y1) = pt(r.x + r.width, r.y);
        let (x2, y2) = pt(r.x, r.y + r.height);
        let (x3, y3) = pt(r.x + r.width, r.y + r.height);
        let xs = [x0, x1, x2, x3];
        let ys = [y0, y1, y2, y3];
        let min_x = xs.iter().cloned().fold(f32::MAX, f32::min);
        let max_x = xs.iter().cloned().fold(f32::MIN, f32::max);
        let min_y = ys.iter().cloned().fold(f32::MAX, f32::min);
        let max_y = ys.iter().cloned().fold(f32::MIN, f32::max);
        Rect {
            x: min_x,
            y: min_y,
            width: max_x - min_x,
            height: max_y - min_y,
        }
    }
}

/// Collect the canvas-space rects of everything a flattened inline hoisted:
/// descend through run wrappers (nested flattening wraps wrapper into
/// wrapper) and stop at leaves / boxed nodes, which carry their LOCAL rect
/// plus the accumulated map in `local_by_node` and a first-item index in
/// `node_first_item`. A wrapped run leaf is one taffy box covering every
/// line it broke into — split it with the same greedy-wrap truth the paint
/// path uses (in LOCAL space, where the wrap width still means what the
/// paint item's `wrap_at` means), then map each line band to canvas —
/// under rotation a horizontal line band is a vertical stripe, and the
/// mapped bbox of each band is the closest an axis-aligned Bg can get.
const MAX_SOLVE_WALK_DEPTH: usize = 256;

pub(crate) fn expand_wrapped_leaves(
    node: diting_taffy::tree::NodeId,
    taffy_tree: &TaffyTree<TextLeaf>,
    wrapper_set: &FxHashSet<diting_taffy::tree::NodeId>,
    local_by_node: &HashMap<diting_taffy::tree::NodeId, (Rect, [f32; 6])>,
    fonts: &FontBook,
    pieces: &mut Vec<Rect>,
    owners: &mut Vec<diting_taffy::tree::NodeId>,
) {
    expand_wrapped_leaves_depth(
        node,
        taffy_tree,
        wrapper_set,
        local_by_node,
        fonts,
        pieces,
        owners,
        0,
    );
}

#[allow(clippy::too_many_arguments)] // Recursive inline-wrapper expansion carrying borrowed Taffy/style tables
fn expand_wrapped_leaves_depth(
    node: diting_taffy::tree::NodeId,
    taffy_tree: &TaffyTree<TextLeaf>,
    wrapper_set: &FxHashSet<diting_taffy::tree::NodeId>,
    local_by_node: &HashMap<diting_taffy::tree::NodeId, (Rect, [f32; 6])>,
    fonts: &FontBook,
    pieces: &mut Vec<Rect>,
    owners: &mut Vec<diting_taffy::tree::NodeId>,
    depth: usize,
) {
    if depth >= MAX_SOLVE_WALK_DEPTH {
        return;
    }
    if wrapper_set.contains(&node) {
        for &c in taffy_tree.children_slice(node) {
            expand_wrapped_leaves_depth(
                c,
                taffy_tree,
                wrapper_set,
                local_by_node,
                fonts,
                pieces,
                owners,
                depth + 1,
            );
        }
        return;
    }
    let Some((r, m)) = local_by_node.get(&node) else {
        return;
    };
    if let Some(TextLeaf::Run {
        text,
        font_size,
        bold,
        line_height,
        mono,
        word_spacing,
        ws,
        line_clamp,
        tokens,
        small_caps,
        han,
        ..
    }) = taffy_tree.get_node_context(node)
    {
        let tokens = run_tokens(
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
        // no-soft-wrap modes keep their single line here too: the affine
        // path expands a leaf into per-line tiles, and wrapping such a run
        // at the box width would split ink the rasterizer lays on one line.
        let mut lines = text::greedy_wrap(
            &tokens,
            if ws.no_soft_wrap() {
                None
            } else {
                Some(r.width.max(0.0))
            },
            *ws,
        );
        // line-clamp (#271): band pieces stop at the Nth line — the same
        // count-only rule the measure path applies, so an inline span's
        // background never bands over the clamped-out lines.
        if let Some(n) = line_clamp.filter(|n| lines.len() > *n as usize) {
            lines.truncate(n as usize);
        }
        for (i, line) in lines.iter().enumerate() {
            if line.width <= 0.0 {
                continue;
            }
            pieces.push(map_rect_arr(
                *m,
                Rect {
                    x: r.x,
                    y: r.y + i as f32 * line_height,
                    width: line.width,
                    height: *line_height,
                },
            ));
            owners.push(node);
        }
        return;
    }
    pieces.push(map_rect_arr(*m, *r));
    owners.push(node);
}

/// Baseline of a text line box below its top edge, from real font metrics
/// (the same quantized model the paint path rasterizes against).
fn text_baseline(fonts: &FontBook, font_size: f32, bold: bool, line_height: f32) -> f32 {
    let m = fonts
        .metrics(font_size, bold)
        .unwrap_or(text::ScaledMetrics {
            ascent: font_size,
            descent: font_size * 0.2,
            line_gap: 0.0,
        });
    text::baseline_offset(m.ascent, m.descent, line_height)
}

/// The LAST in-flow line baseline inside an atomic inline-level box (CSS2:
/// an inline-block baseline-aligns to the baseline of its last in-flow line
/// box), as a y offset from the box's border-box top. `rel_y` accumulates
/// taffy locations plus already-computed baseline shifts (inner runs are
/// processed before outer ones). Returns None when the subtree carries no
/// text — the caller then falls back to the bottom edge, which is the CSS
/// behavior for a box with no in-flow line boxes.
fn subtree_last_baseline(
    taffy_tree: &TaffyTree<TextLeaf>,
    node: diting_taffy::tree::NodeId,
    rel_y: f32,
    shifts: &FxHashMap<diting_taffy::tree::NodeId, f32>,
    fonts: &FontBook,
    best: &mut Option<f32>,
    depth: usize,
) {
    if depth >= MAX_SOLVE_WALK_DEPTH {
        return;
    }
    let Ok(layout) = taffy_tree.layout(node) else {
        return;
    };
    let rel_y = rel_y + shifts.get(&node).copied().unwrap_or(0.0);
    match taffy_tree.get_node_context(node) {
        Some(TextLeaf::Word {
            font_size,
            bold,
            line_height,
            baseline_shift,
            ..
        }) => {
            if layout.size.height > 0.0 {
                let b =
                    rel_y + text_baseline(fonts, *font_size, *bold, *line_height) - baseline_shift;
                *best = Some(best.map_or(b, |x: f32| x.max(b)));
            }
            return;
        }
        Some(TextLeaf::Run {
            font_size,
            bold,
            line_height,
            baseline_shift,
            ..
        }) => {
            // A wrapped run's last line sits one line box above its bottom;
            // the shift pad is empty reservation, not a text line.
            let pad = shift_pad(*baseline_shift, leaf_descent(fonts, *font_size, *bold));
            let b = rel_y + layout.size.height - pad - line_height
                + text_baseline(fonts, *font_size, *bold, *line_height)
                - baseline_shift;
            *best = Some(best.map_or(b, |x: f32| x.max(b)));
            return;
        }
        Some(TextLeaf::Replaced { strut_descent }) => {
            // Baseline = the element box's bottom edge (the pad below it is
            // strut reservation, not element box).
            let b = rel_y + layout.size.height - strut_descent;
            *best = Some(best.map_or(b, |x: f32| x.max(b)));
            return;
        }
        // A pseudo box is textless (#172): its children (none) hold no
        // baseline, the bottom-edge fallback applies.
        Some(TextLeaf::Pseudo { .. }) | Some(TextLeaf::EmptyInline { .. }) | None => {}
    }
    for &child in taffy_tree.children_slice(node) {
        let Ok(cl) = taffy_tree.layout(child) else {
            continue;
        };
        subtree_last_baseline(
            taffy_tree,
            child,
            rel_y + cl.location.y,
            shifts,
            fonts,
            best,
            depth + 1,
        );
    }
}

/// Baseline alignment for inline runs (blitz#750 family): CSS aligns the
/// boxes of one line by their baselines, but taffy leaves cannot report
/// baselines (the measure closure returns Size only — still true at the
/// taffy rev blitz's own baseline PR pins), so run wrappers lay out
/// FLEX_START and we shift afterwards. Wrapping is width-driven, so the
/// flex lines taffy already formed ARE the CSS line boxes; per line every
/// item drops by (line max baseline − its own baseline). For uniform-font
/// runs every dy is zero, leaving existing geometry bit-identical — only
/// runs mixing font metrics or atomic boxes move.
pub(crate) fn compute_baseline_shifts<S: StyleLookup>(
    tree: &DomTree,
    node_map: &FxHashMap<diting_taffy::tree::NodeId, NodeId>,
    styles: &S,
    taffy_tree: &TaffyTree<TextLeaf>,
    run_wrappers: &FxHashSet<diting_taffy::tree::NodeId>,
    fonts: &FontBook,
) -> FxHashMap<diting_taffy::tree::NodeId, f32> {
    let mut shifts: FxHashMap<diting_taffy::tree::NodeId, f32> = FxHashMap::default();
    if run_wrappers.is_empty() {
        return shifts;
    }
    // First-line baselines of processed wrappers: a nested wrapper (flattened
    // inline content) joins an outer run as ONE item and, as a flex
    // container, contributes its FIRST baseline (css-align, blitz#750's
    // Display::Flex arm).
    let mut first_baselines: rustc_hash::FxHashMap<diting_taffy::tree::NodeId, f32> =
        rustc_hash::FxHashMap::default();
    // Inner wrappers first: outer runs read their shifts and first baselines.
    // Skip lone-child wrappers whose parent isn't a run wrapper — nothing can
    // shift inside them or read their `first_baselines` entry.
    let mut ordered: Vec<(usize, u64, diting_taffy::tree::NodeId)> = run_wrappers
        .iter()
        .copied()
        .filter(|&w| {
            taffy_tree.children_slice(w).len() >= 2
                || taffy_tree
                    .parent(w)
                    .is_some_and(|p| run_wrappers.contains(&p))
        })
        .map(|w| {
            let mut d = 0usize;
            let mut cur = w;
            while let Some(p) = taffy_tree.parent(cur) {
                d += 1;
                cur = p;
            }
            (d, u64::from(w), w)
        })
        .collect();
    if ordered.is_empty() {
        return shifts;
    }
    ordered.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));

    for (_, _, wrapper) in ordered {
        // Vertical writing-mode run wrappers stack items along `y` (Column),
        // not along a shared horizontal baseline row.
        if taffy_tree
            .style(wrapper)
            .is_ok_and(|s| s.flex_direction == diting_taffy::prelude::FlexDirection::Column)
        {
            continue;
        }
        let children = taffy_tree.children_slice(wrapper);
        if children.len() < 2 {
            // A lone item aligns to itself; nothing to shift. Still record
            // the first baseline for an enclosing run.
            if let Some(&only) = children.first()
                && let Ok(l) = taffy_tree.layout(only)
                && l.size.height > 0.0
            {
                let b = item_baseline(
                    tree,
                    node_map,
                    styles,
                    taffy_tree,
                    only,
                    &shifts,
                    &first_baselines,
                    fonts,
                    l.size.height,
                );
                first_baselines.insert(wrapper, b);
            }
            continue;
        }
        // Group into flex lines by y (taffy rounds locations to the pixel
        // grid, so same-line items share a y).
        let mut lines: Vec<(f32, Vec<(diting_taffy::tree::NodeId, f32)>)> = Vec::new();
        for &child in children {
            let Ok(l) = taffy_tree.layout(child) else {
                continue;
            };
            // Whitespace-only word leaves carry no height and no ink.
            // Real DOM elements (e.g. an empty 0x0 `display: inline-block` with
            // `box-shadow`) and empty inline anchors still participate in
            // baseline alignment per CSS 2.1 §10.8.1.
            let is_empty_inline = matches!(
                taffy_tree.get_node_context(child),
                Some(TextLeaf::EmptyInline { .. })
            );
            if l.size.height <= 0.0 && !node_map.contains_key(&child) && !is_empty_inline {
                continue;
            }
            let b = item_baseline(
                tree,
                node_map,
                styles,
                taffy_tree,
                child,
                &shifts,
                &first_baselines,
                fonts,
                l.size.height,
            );
            match lines
                .iter_mut()
                .find(|(y, _)| (*y - l.location.y).abs() < 0.5)
            {
                Some((_, items)) => items.push((child, b)),
                None => lines.push((l.location.y, vec![(child, b)])),
            }
        }
        if lines.len() > 1 {
            lines.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
        }
        if let Some((_, items)) = lines.first() {
            let b = items
                .iter()
                .fold(f32::NEG_INFINITY, |m, (_, b)| m.max(*b))
                .max(0.0);
            first_baselines.insert(wrapper, b);
        }
        for (_, items) in lines {
            let line_b = items
                .iter()
                .fold(f32::NEG_INFINITY, |m, (_, b)| m.max(*b))
                .max(0.0);
            for (child, b) in items {
                let dy = line_b - b;
                if dy > 0.01 {
                    shifts.insert(child, dy);
                }
            }
        }
    }
    shifts
}

/// Baseline raise from CSS `vertical-align` on an atomic inline-level box
/// (inline-block or replaced): positive values raise the box (increase its
/// effective baseline offset from top so siblings drop relative to it),
/// negative values lower the box below the line baseline.
fn atomic_vertical_align_raise<S: StyleLookup>(
    tree: &DomTree,
    node_map: &FxHashMap<diting_taffy::tree::NodeId, NodeId>,
    styles: &S,
    child: diting_taffy::tree::NodeId,
    fonts: &FontBook,
) -> f32 {
    let Some(&dom_id) = node_map.get(&child) else {
        return 0.0;
    };
    let Some(st) = styles.get_style(&dom_id) else {
        return 0.0;
    };
    match st.vertical_align {
        Some(diting_css::VerticalAlign::Length(px)) => px,
        Some(diting_css::VerticalAlign::Percent(p)) => {
            let own_lh = crate::text_run::font_context(tree, dom_id, styles, fonts).2;
            (p / 100.0) * own_lh
        }
        Some(diting_css::VerticalAlign::Sub) => {
            let pfs = tree
                .with_node(dom_id, |n| n.parent)
                .flatten()
                .map(|p| crate::text_run::font_context(tree, p, styles, fonts).0)
                .unwrap_or(16.0);
            -0.2 * pfs
        }
        Some(diting_css::VerticalAlign::Super) => {
            let pfs = tree
                .with_node(dom_id, |n| n.parent)
                .flatten()
                .map(|p| crate::text_run::font_context(tree, p, styles, fonts).0)
                .unwrap_or(16.0);
            0.4 * pfs
        }
        _ => 0.0,
    }
}

/// Baseline of one run item below its border-box top.
#[allow(clippy::too_many_arguments)] // Recursive baseline measurement carrying borrowed Taffy/DOM/style tables
fn item_baseline<S: StyleLookup>(
    tree: &DomTree,
    node_map: &FxHashMap<diting_taffy::tree::NodeId, NodeId>,
    styles: &S,
    taffy_tree: &TaffyTree<TextLeaf>,
    child: diting_taffy::tree::NodeId,
    shifts: &FxHashMap<diting_taffy::tree::NodeId, f32>,
    first_baselines: &rustc_hash::FxHashMap<diting_taffy::tree::NodeId, f32>,
    fonts: &FontBook,
    height: f32,
) -> f32 {
    match taffy_tree.get_node_context(child) {
        Some(TextLeaf::Word {
            font_size,
            bold,
            line_height,
            baseline_shift,
            ..
        }) => text_baseline(fonts, *font_size, *bold, *line_height) - baseline_shift,
        Some(TextLeaf::Run {
            font_size,
            bold,
            line_height,
            baseline_shift,
            ..
        }) => {
            let pad = shift_pad(*baseline_shift, leaf_descent(fonts, *font_size, *bold));
            height - pad - line_height + text_baseline(fonts, *font_size, *bold, *line_height)
                - baseline_shift
        }
        Some(TextLeaf::Replaced { strut_descent }) => {
            height - strut_descent
                + atomic_vertical_align_raise(tree, node_map, styles, child, fonts)
        }
        Some(TextLeaf::EmptyInline { baseline, .. }) => *baseline,
        // A pseudo box is textless (#172): bottom-edge fallback, same as a
        // textless box.
        Some(TextLeaf::Pseudo { .. }) | None => {
            if let Some(b) = first_baselines.get(&child) {
                return *b;
            }
            let base = if !taffy_tree.children_slice(child).is_empty() {
                // Atomic inline-level box: last in-flow line baseline.
                let mut best = None;
                subtree_last_baseline(taffy_tree, child, 0.0, shifts, fonts, &mut best, 0);
                best.unwrap_or(height)
            } else {
                // Textless box: bottom edge (CSS bottom margin-edge fallback —
                // run items carry no vertical margins in this model).
                height
            };
            base + atomic_vertical_align_raise(tree, node_map, styles, child, fonts)
        }
    }
}

/// [`layout_dom_with_paint_and_images`] plus the paint order: every boxed
/// element in the sequence the flat item list paints it, so the LAST entry
/// whose rect contains a point is the element a pixel there shows. This is
/// the ranking `elementFromPoint` needs — document order is not paint order
/// once positioned siblings with z-index hoist out of it (obscura #738).
/// Boxless flattened inline wrappers (span/a/label — obscura#722 lineage)
/// are absent; hit testing ranks them with their nearest boxed ancestor,
/// which paints their hoisted ink in-flow anyway.
pub fn layout_dom_with_paint_order_and_images(
    tree: &DomTree,
    styles: &HashMap<NodeId, ComputedStyle>,
    fonts: &FontBook,
    viewport_width: f32,
    viewport_height: f32,
    network_bytes: Option<&HashMap<String, std::sync::Arc<Vec<u8>>>>,
    base_url: Option<&str>,
) -> LayoutCollect {
    let solved = layout_solve(
        tree,
        styles,
        fonts,
        viewport_width,
        viewport_height,
        network_bytes,
        base_url,
    );
    layout_collect(tree, styles, fonts, &solved, viewport_width)
}

/// Whether `layout_solve*` decodes full RGBA8 pixel buffers (for painting /
/// screenshots) or reads image headers only (for `GeometryOnly` queries).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageDecodeMode {
    FullRgba,
    DimensionsOnly,
}

/// The solved half of a layout run: taffy tree + per-node bookkeeping,
/// independent of paint-only style writes (transform/opacity/color).
pub struct SolvedGeometry {
    pub(crate) taffy_tree: TaffyTree<TextLeaf>,
    pub(crate) node_map: FxHashMap<diting_taffy::tree::NodeId, NodeId>,
    pub(crate) images: HashMap<NodeId, DecodedImage>,
    /// `<img>` `(dom_id, resolved_src)` pairs captured during a `DimensionsOnly`
    /// solve so a subsequent lazy paint upgrade can hydrate full RGBA8 pixels
    /// without re-walking the DOM or re-solving Taffy.
    pub(crate) img_srcs: Vec<(NodeId, String)>,
    pub(crate) images_dims_only: bool,
    pub(crate) static_pos: FxHashMap<NodeId, (f32, f32)>,
    pub(crate) baseline_shifts: FxHashMap<diting_taffy::tree::NodeId, f32>,
    pub(crate) run_wrappers: FxHashSet<diting_taffy::tree::NodeId>,
    pub(crate) collapsed_edges: FxHashMap<NodeId, [bool; 4]>,
    pub(crate) flattened: FxHashMap<NodeId, Vec<diting_taffy::tree::NodeId>>,
    /// The synthetic ICB the walk roots at; `None` marks an aborted solve
    /// (no element root, or a taffy error) — collect returns the same empty
    /// outputs the undivided pipeline returned on those paths.
    pub(crate) icb_node: Option<diting_taffy::tree::NodeId>,
    /// Which DOM text node(s) each text leaf carries (range / client-rect queries).
    pub(crate) text_src: text_src::SrcMap,
    /// Per-line float slots recorded for text leaves beside floats (`float_lines`).
    pub(crate) float_lines: float_lines::FloatLineMap,
    /// Settled classic-scrollbar reservation per scroll container (the root
    /// element carries the viewport's); see `scrollbars`.
    pub(crate) used_scrollbars: HashMap<NodeId, diting_css::UsedScrollbar>,
    /// Document viewport height (CSS px) for viewport-relative SVG units (`vh`/`vw`).
    pub(crate) viewport_height: f32,
    /// Hit-testable `::before`/`::after` boxes populated during the most recent
    /// `collect` walk over this solved geometry (both geometry-only and paint passes).
    pub(crate) pseudo_hits: std::cell::RefCell<Vec<PseudoHit>>,
    /// True when `continue_floats` mutated at least one later BFC sibling's width.
    pub(crate) floats_continued: bool,
    /// True when any table in this solve lifted `rowspan > 1` span cells.
    pub(crate) has_table_spans: bool,
    pub(crate) has_any_table: bool,
}

impl SolvedGeometry {
    /// True when this solve was built in [`ImageDecodeMode::DimensionsOnly`]
    /// and still has `<img>` elements whose RGBA8 pixel buffers need decoding
    /// before paint collection.
    pub fn needs_paint_images(&self) -> bool {
        self.images_dims_only && !self.img_srcs.is_empty()
    }

    /// Upgrade a `DimensionsOnly` solve's `<img>` map to full RGBA8 pixels
    /// using the persistent cache (decoding in parallel on cache misses).
    /// Idempotent and a no-op once full pixels are present.
    pub fn upgrade_images_for_paint(
        &mut self,
        cache: &PersistentImageCache,
        network_bytes: Option<&HashMap<String, std::sync::Arc<Vec<u8>>>>,
    ) {
        if !self.images_dims_only {
            return;
        }
        let img_srcs = std::mem::take(&mut self.img_srcs);
        self.images.clear();
        if !img_srcs.is_empty() {
            let unique_srcs: Vec<String> = {
                let mut seen = HashSet::with_capacity(img_srcs.len());
                img_srcs
                    .iter()
                    .filter(|(_, s)| seen.insert(s.as_str()))
                    .map(|(_, s)| s.clone())
                    .collect()
            };
            cache.prefetch_rgba(&unique_srcs, network_bytes);
            for (id, src) in img_srcs {
                if let Some(img) = cache.resolve_rgba(&src, network_bytes) {
                    self.images.insert(id, (*img).clone());
                } else if let Some((w, h)) = cache.resolve_dimensions(&src, network_bytes) {
                    self.images.insert(id, DecodedImage::dimensions_only(w, h));
                }
            }
        }
        self.images_dims_only = false;
    }
    /// DOM-side solved border boxes (DOM id → (w, h)): the container-query
    /// pass reads candidate container widths from here without a full
    /// collect. Display:none nodes have no taffy box and are absent — a
    /// missing box means "not queryable", matching the containment contract.
    pub fn dom_boxes(&self) -> HashMap<NodeId, (f32, f32)> {
        self.node_map
            .iter()
            .filter_map(|(t, d)| {
                self.taffy_tree
                    .layout(*t)
                    .ok()
                    .map(|l| (*d, (l.size.width, l.size.height)))
            })
            .collect()
    }

    /// Chrome's resolved `grid-template-rows` / `grid-template-columns` for
    /// one DOM node. `None` when that node was not laid out as a grid
    /// container (a block, `display: none`, or a boxless descendant).
    pub fn used_grid_templates(&self, dom_id: NodeId) -> Option<(String, String)> {
        let tid = self
            .node_map
            .iter()
            .find(|(_, dom)| **dom == dom_id)
            .map(|(tid, _)| *tid)?;
        self.taffy_tree.used_grid_templates(tid)
    }

    /// Hit-testable generated pseudo-element boxes (`::before`/`::after`) captured
    /// by the last collect pass over this geometry.
    pub fn pseudo_hits(&self) -> Vec<PseudoHit> {
        self.pseudo_hits.borrow().clone()
    }

    /// The empty solve the early-return paths hand back: nothing walked,
    /// nothing collected.
    pub(crate) fn aborted() -> Self {
        float_lines::reset();
        SolvedGeometry {
            taffy_tree: TaffyTree::new(),
            node_map: FxHashMap::default(),
            images: HashMap::new(),
            img_srcs: Vec::new(),
            images_dims_only: false,
            static_pos: FxHashMap::default(),
            baseline_shifts: FxHashMap::default(),
            run_wrappers: FxHashSet::default(),
            collapsed_edges: FxHashMap::default(),
            flattened: FxHashMap::default(),
            icb_node: None,
            text_src: Default::default(),
            float_lines: Default::default(),
            used_scrollbars: HashMap::new(),
            viewport_height: 0.0,
            pseudo_hits: std::cell::RefCell::new(Vec::new()),
            floats_continued: false,
            has_table_spans: false,
            has_any_table: false,
        }
    }
}

/// Solve the taffy tree for the live DOM (the first half of what
/// [`layout_dom_with_paint_order_and_images`] used to do in one body): build
/// the node tree, harvest static positions, reparent out-of-flow boxes onto
/// their containing blocks, run the block/flex/grid solve, then the
/// float-continuation, calc-repair and table-span fixups that re-solve when
/// they adjust geometry. See [`SolvedGeometry`] for why the result is worth
/// caching separately from the collected items.
pub fn layout_solve<S: StyleLookup>(
    tree: &DomTree,
    styles: &S,
    fonts: &FontBook,
    viewport_width: f32,
    viewport_height: f32,
    network_bytes: Option<&HashMap<String, std::sync::Arc<Vec<u8>>>>,
    base_url: Option<&str>,
) -> SolvedGeometry {
    layout_solve_with_cache(
        tree,
        styles,
        fonts,
        viewport_width,
        viewport_height,
        network_bytes,
        base_url,
        None,
        ImageDecodeMode::FullRgba,
    )
}

/// [`layout_solve`] backed by a persistent [`PersistentImageCache`] and
/// selectable [`ImageDecodeMode`] (`DimensionsOnly` for `GeometryOnly` layout
/// solves, `FullRgba` for paint/screenshot runs).
#[allow(clippy::too_many_arguments)] // Public cached layout solve API taking explicit borrowed inputs
pub fn layout_solve_with_cache<S: StyleLookup>(
    tree: &DomTree,
    styles: &S,
    fonts: &FontBook,
    viewport_width: f32,
    viewport_height: f32,
    network_bytes: Option<&HashMap<String, std::sync::Arc<Vec<u8>>>>,
    base_url: Option<&str>,
    image_cache: Option<&PersistentImageCache>,
    decode_mode: ImageDecodeMode,
) -> SolvedGeometry {
    // The document node is not an element; lay out from the first element
    // descendant (the <html> root), like upstream.
    let root = tree
        .children(tree.document())
        .into_iter()
        .find(|id| tree.with_node(*id, |n| n.is_element()).unwrap_or(false));
    layout_solve_rooted_with_cache(
        tree,
        styles,
        fonts,
        viewport_width,
        viewport_height,
        network_bytes,
        base_url,
        root,
        image_cache,
        decode_mode,
    )
}

/// Explicit-root variant (fabricated iframe documents): `root` is the
/// orphan subtree's topmost element — the whole downstream build
/// (build_element walk, layout_collect) runs from it, and the ICB is that
/// subtree's own viewport.
#[allow(clippy::too_many_arguments)] // Public subtree layout solve API taking explicit borrowed inputs
pub fn layout_solve_rooted<S: StyleLookup>(
    tree: &DomTree,
    styles: &S,
    fonts: &FontBook,
    viewport_width: f32,
    viewport_height: f32,
    network_bytes: Option<&HashMap<String, std::sync::Arc<Vec<u8>>>>,
    base_url: Option<&str>,
    root: Option<NodeId>,
) -> SolvedGeometry {
    layout_solve_rooted_with_cache(
        tree,
        styles,
        fonts,
        viewport_width,
        viewport_height,
        network_bytes,
        base_url,
        root,
        None,
        ImageDecodeMode::FullRgba,
    )
}

/// [`layout_solve_rooted`] with a persistent [`PersistentImageCache`] and
/// [`ImageDecodeMode`].
#[allow(clippy::too_many_arguments)]
pub fn layout_solve_rooted_with_cache<S: StyleLookup>(
    tree: &DomTree,
    styles: &S,
    fonts: &FontBook,
    viewport_width: f32,
    viewport_height: f32,
    network_bytes: Option<&HashMap<String, std::sync::Arc<Vec<u8>>>>,
    base_url: Option<&str>,
    root: Option<NodeId>,
    image_cache: Option<&PersistentImageCache>,
    decode_mode: ImageDecodeMode,
) -> SolvedGeometry {
    layout_solve_rooted_core(
        tree,
        styles,
        fonts,
        viewport_width,
        viewport_height,
        network_bytes,
        base_url,
        root,
        image_cache,
        decode_mode,
        false,
    )
    .0
}

#[allow(clippy::too_many_arguments)] // Core scrollbar-converging solve shared by cold and incremental paths
pub(crate) fn layout_solve_rooted_core<S: StyleLookup>(
    tree: &DomTree,
    styles: &S,
    fonts: &FontBook,
    viewport_width: f32,
    viewport_height: f32,
    network_bytes: Option<&HashMap<String, std::sync::Arc<Vec<u8>>>>,
    base_url: Option<&str>,
    root: Option<NodeId>,
    image_cache: Option<&PersistentImageCache>,
    decode_mode: ImageDecodeMode,
    keep_caches: bool,
) -> (
    SolvedGeometry,
    diting_css::UsedScrollbar,
    rustc_hash::FxHashMap<NodeId, diting_taffy::tree::NodeId>,
) {
    let owned_cache;
    let cache: &PersistentImageCache = match image_cache {
        Some(c) => c,
        None => {
            owned_cache = PersistentImageCache::new();
            &owned_cache
        }
    };
    crate::scrollbars::reset();
    let mut vp = root.map_or_else(diting_css::UsedScrollbar::default, |r| {
        crate::scrollbars::viewport_plan(tree, styles, r)
    });
    let (mut solved, mut fast_vp_entries, mut dom_of) = solve_pass(
        tree,
        styles,
        fonts,
        viewport_width,
        viewport_height,
        network_bytes,
        base_url,
        root,
        vp,
        cache,
        decode_mode,
    );
    let Some(root_id) = root else {
        if !keep_caches {
            solved.taffy_tree.drop_caches();
        }
        return (solved, vp, dom_of);
    };
    let available = Size {
        width: AvailableSpace::Definite(viewport_width),
        height: AvailableSpace::MaxContent,
    };
    for _ in 0..4 {
        let Some(icb_node) = solved.icb_node else {
            break;
        };
        let outcome = crate::scrollbars::detect(&solved, tree, styles, root_id);
        if !outcome.any() {
            break;
        }
        vp = crate::scrollbars::viewport_plan(tree, styles, root_id);
        if !outcome.elem_changed
            && let Some(ref post_entries) = fast_vp_entries
        {
            if solved
                .taffy_tree
                .with_style_mut(icb_node, |icb_style| {
                    icb_style.border = diting_taffy::geometry::Rect {
                        left: diting_taffy::style::LengthPercentage::length(vp.left),
                        right: diting_taffy::style::LengthPercentage::length(vp.right),
                        top: diting_taffy::style::LengthPercentage::length(vp.top),
                        bottom: diting_taffy::style::LengthPercentage::length(vp.bottom),
                    };
                })
                .is_ok()
            {
                let pre_resolved = pre_resolve_icb_calc_widths(
                    styles,
                    &mut solved.taffy_tree,
                    &solved.node_map,
                    icb_node,
                    (viewport_width - vp.left - vp.right).max(0.0),
                );
                let mut repaired = HashMap::new();
                float_lines::reset();
                let cands = scan_fixup_candidates(
                    styles,
                    &solved.taffy_tree,
                    &solved.node_map,
                    &pre_resolved,
                    &repaired,
                );
                let mut rep_changed = false;
                let re_ok = re_solve_taffy(&mut solved.taffy_tree, fonts, icb_node, available)
                    .is_ok()
                    && repair_calc_widths(
                        styles,
                        fonts,
                        &mut solved.taffy_tree,
                        &cands.calc_cands,
                        icb_node,
                        available,
                        &mut repaired,
                    )
                    .is_ok()
                    && repair_box_sizes(
                        styles,
                        fonts,
                        &mut solved.taffy_tree,
                        &cands.box_cands,
                        icb_node,
                        available,
                        &mut repaired,
                    )
                    .is_ok()
                    && match repair_replaced_sizes(
                        tree,
                        styles,
                        &solved.images,
                        fonts,
                        &mut solved.taffy_tree,
                        &cands.replaced_cands,
                        &solved.run_wrappers,
                        icb_node,
                        available,
                    ) {
                        Ok(ch) => {
                            rep_changed = ch;
                            true
                        }
                        Err(_) => false,
                    };
                if re_ok {
                    if !post_entries.is_empty() {
                        solved.static_pos.clear();
                        apply_post_solve_static_positions(
                            styles,
                            &solved.taffy_tree,
                            &solved.node_map,
                            icb_node,
                            post_entries,
                            &mut solved.static_pos,
                        );
                    }
                    if rep_changed {
                        fast_vp_entries = None;
                    }
                    solved.baseline_shifts = compute_baseline_shifts(
                        tree,
                        &solved.node_map,
                        styles,
                        &solved.taffy_tree,
                        &solved.run_wrappers,
                        fonts,
                    );
                    solved.float_lines = float_lines::take_slots();
                    continue;
                }
            }
            solved = SolvedGeometry::aborted();
            dom_of.clear();
            break;
        }
        // Return previous pass's FlowTree to the pool before allocating the retry pass.
        std::mem::take(&mut solved.taffy_tree).recycle_pooled();
        let next = solve_pass(
            tree,
            styles,
            fonts,
            viewport_width,
            viewport_height,
            network_bytes,
            base_url,
            root,
            vp,
            cache,
            decode_mode,
        );
        solved = next.0;
        fast_vp_entries = next.1;
        dom_of = next.2;
    }
    if solved.icb_node.is_some() {
        solved.used_scrollbars = crate::scrollbars::finalize(&solved, tree, styles, root_id);
        vp = solved
            .used_scrollbars
            .get(&root_id)
            .copied()
            .unwrap_or_default();
        if !keep_caches {
            solved.taffy_tree.drop_caches();
        }
    }
    crate::scrollbars::reset();
    (solved, vp, dom_of)
}

#[allow(clippy::too_many_arguments)] // Core layout solve pass passing borrowed DOM, styles, fonts, and caches
pub(crate) fn solve_pass<S: StyleLookup>(
    tree: &DomTree,
    styles: &S,
    fonts: &FontBook,
    viewport_width: f32,
    viewport_height: f32,
    network_bytes: Option<&HashMap<String, std::sync::Arc<Vec<u8>>>>,
    base_url: Option<&str>,
    root: Option<NodeId>,
    vp: diting_css::UsedScrollbar,
    image_cache: &PersistentImageCache,
    decode_mode: ImageDecodeMode,
) -> (
    SolvedGeometry,
    Option<Vec<PostSolveStaticEntry>>,
    rustc_hash::FxHashMap<NodeId, diting_taffy::tree::NodeId>,
) {
    text_src::reset();
    float_lines::reset();
    crate::style_map::reset_track_exprs();
    let mut taffy_tree = TaffyTree::acquire_pooled(styles.style_len());
    let mut node_map: FxHashMap<diting_taffy::tree::NodeId, NodeId> =
        FxHashMap::with_capacity_and_hasher(styles.style_len(), Default::default());

    // Image pre-pass backed by the persistent realm cache:
    // - `DimensionsOnly` (`GeometryOnly` layouts): reads only headers (0 RGBA8
    //   buffers, cached across layouts) and records `(id, src)` for lazy paint
    //   upgrade.
    // - `FullRgba` (paint/screenshot): parallel-decodes only cache-missed srcs
    //   across up to 8 worker threads (#112) and reuses cached Arcs on hits.
    let mut images: HashMap<NodeId, DecodedImage> = HashMap::new();
    let mut img_srcs: Vec<(NodeId, String)> = Vec::new();
    let images_dims_only = decode_mode == ImageDecodeMode::DimensionsOnly;
    let has_shadows = root.is_some_and(|r| tree.subtree_has_shadow_roots(r));
    if let Some(root_id) = &root {
        let mut candidate_imgs: Vec<NodeId> = Vec::new();
        collect_candidate_img_nodes(tree, *root_id, has_shadows, &mut candidate_imgs);
        for id in candidate_imgs {
            if let Some(src) = resolve_img_source(tree, id, viewport_width, base_url) {
                img_srcs.push((id, src));
            }
        }
        if !img_srcs.is_empty() {
            if images_dims_only {
                for (id, src) in &img_srcs {
                    if let Some((w, h)) = image_cache.resolve_dimensions(src, network_bytes) {
                        images.insert(*id, DecodedImage::dimensions_only(w, h));
                    }
                }
            } else {
                let unique_srcs: Vec<String> = {
                    let mut seen = HashSet::with_capacity(img_srcs.len());
                    img_srcs
                        .iter()
                        .filter(|(_, s)| seen.insert(s.as_str()))
                        .map(|(_, s)| s.clone())
                        .collect()
                };
                image_cache.prefetch_rgba(&unique_srcs, network_bytes);
                for (id, src) in img_srcs.drain(..) {
                    if let Some(img) = image_cache.resolve_rgba(&src, network_bytes) {
                        images.insert(id, (*img).clone());
                    } else if let Some((w, h)) = image_cache.resolve_dimensions(&src, network_bytes)
                    {
                        images.insert(id, DecodedImage::dimensions_only(w, h));
                    }
                }
            }
        }
    }

    // Flattened inline wrappers (see build_element) recorded as
    // dom id → hoisted taffy children, for the union pass after the walk.
    let mut flattened: FxHashMap<NodeId, Vec<diting_taffy::tree::NodeId>> =
        FxHashMap::with_capacity_and_hasher(styles.style_len() / 4, Default::default());
    let mut run_wrappers: FxHashSet<diting_taffy::tree::NodeId> =
        FxHashSet::with_capacity_and_hasher(styles.style_len() / 4, Default::default());
    // Table span bookkeeping (rowspan/colspan): build_table logs each spanned
    // table here; the post-layout fixup reads the placeholder geometry and
    // places the lifted absolute cells over their spanned band.
    let mut table_meta = TableBuildMeta::default();
    let Some(root_id) = root else {
        return (SolvedGeometry::aborted(), None, Default::default());
    };
    let page_has_floats = styles.any_style(|s| s.float_side.is_some());
    let Some(root_node) = build_element_with_flags(
        tree,
        root_id,
        styles,
        &images,
        fonts,
        &mut taffy_tree,
        &mut node_map,
        &mut flattened,
        &mut run_wrappers,
        &mut table_meta,
        page_has_floats,
    ) else {
        return (SolvedGeometry::aborted(), None, Default::default());
    };
    // CSS 2.1 §8.3.1 / §10.6.7: root establishes a BFC so margins never collapse into ICB.
    let _ = taffy_tree.with_style_mut(root_node, |root_taffy| {
        root_taffy.overflow = diting_taffy::geometry::Point {
            x: diting_taffy::style::Overflow::Hidden,
            y: diting_taffy::style::Overflow::Hidden,
        };
    });
    let mut dom_of: rustc_hash::FxHashMap<NodeId, diting_taffy::tree::NodeId> =
        rustc_hash::FxHashMap::with_capacity_and_hasher(node_map.len(), Default::default());
    for (&t, &d) in &node_map {
        dom_of.insert(d, t);
    }

    // Synthetic definite viewport-sized ICB wrapper (obscura#675): anchors
    // fixed boxes and root-level percentages to the viewport rather than html's
    // content height; absent from node_map so collect/paint skip it.
    let icb_node = taffy_tree
        .new_leaf(Style {
            display: Display::Block,
            size: Size {
                width: diting_taffy::style::Dimension::length(viewport_width),
                height: diting_taffy::style::Dimension::length(viewport_height),
            },
            border: diting_taffy::geometry::Rect {
                left: diting_taffy::style::LengthPercentage::length(vp.left),
                right: diting_taffy::style::LengthPercentage::length(vp.right),
                top: diting_taffy::style::LengthPercentage::length(vp.top),
                bottom: diting_taffy::style::LengthPercentage::length(vp.bottom),
            },
            ..Default::default()
        })
        .expect("synthetic ICB node");
    let _ = taffy_tree.add_child(icb_node, root_node);

    let available = Size {
        width: AvailableSpace::Definite(viewport_width),
        height: AvailableSpace::MaxContent,
    };

    let mut vp = vp;
    static TRACE_SOLVE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let trace_solve =
        *TRACE_SOLVE.get_or_init(|| std::env::var_os("DITING_LAYOUT_TRACE").is_some());
    let t_s0 = trace_solve.then(std::time::Instant::now);
    let mut static_pos = FxHashMap::default();
    let static_plan = plan_static_positions(
        tree,
        styles,
        &taffy_tree,
        &node_map,
        &node_map,
        Some(&dom_of),
        icb_node,
    );
    let mut ran_pre_solve = false;
    let post_static_entries = match static_plan {
        StaticHarvestPlan::NoneNeeded => Vec::new(),
        StaticHarvestPlan::PostSolve(entries) => entries,
        StaticHarvestPlan::NeedsPreSolve(needs_static) => {
            ran_pre_solve = harvest_needs_static_into(
                tree,
                styles,
                fonts,
                &mut taffy_tree,
                &node_map,
                Some(&dom_of),
                icb_node,
                available,
                &needs_static,
                &mut static_pos,
            );
            if !static_pos.is_empty()
                && vp.left == 0.0
                && vp.right == 0.0
                && let Some(new_vp) = crate::scrollbars::pre_check_viewport_vertical(
                    tree,
                    styles,
                    root_id,
                    &taffy_tree,
                    root_node,
                    viewport_height,
                )
            {
                vp = new_vp;
                if taffy_tree
                    .with_style_mut(icb_node, |icb_style| {
                        icb_style.border = diting_taffy::geometry::Rect {
                            left: diting_taffy::style::LengthPercentage::length(vp.left),
                            right: diting_taffy::style::LengthPercentage::length(vp.right),
                            top: diting_taffy::style::LengthPercentage::length(vp.top),
                            bottom: diting_taffy::style::LengthPercentage::length(vp.bottom),
                        };
                    })
                    .is_ok()
                {
                    float_lines::reset();
                    static_pos.clear();
                    ran_pre_solve = harvest_needs_static_into(
                        tree,
                        styles,
                        fonts,
                        &mut taffy_tree,
                        &node_map,
                        Some(&dom_of),
                        icb_node,
                        available,
                        &needs_static,
                        &mut static_pos,
                    );
                }
            }
            Vec::new()
        }
    };
    let t_harvest = t_s0.map(|t| t.elapsed()).unwrap_or_default();
    let reparent_roots: Vec<NodeId> = root.into_iter().collect();
    let did_reparent = reparent_out_of_flow_subset(
        tree,
        styles,
        &mut taffy_tree,
        &node_map,
        &node_map,
        Some(&dom_of),
        icb_node,
        &reparent_roots,
    );
    let pre_resolved = pre_resolve_icb_calc_widths(
        styles,
        &mut taffy_tree,
        &node_map,
        icb_node,
        (viewport_width - vp.left - vp.right).max(0.0),
    );
    let mut repaired = HashMap::new();
    if !(ran_pre_solve && !did_reparent && pre_resolved.is_empty()) {
        float_lines::reset();
        if re_solve_taffy(&mut taffy_tree, fonts, icb_node, available).is_err() {
            return (SolvedGeometry::aborted(), None, Default::default());
        }
    }
    if !post_static_entries.is_empty() {
        apply_post_solve_static_positions(
            styles,
            &taffy_tree,
            &node_map,
            icb_node,
            &post_static_entries,
            &mut static_pos,
        );
    }
    let t_main = t_s0.map(|t| t.elapsed()).unwrap_or_default();

    let cands = scan_fixup_candidates(styles, &taffy_tree, &node_map, &pre_resolved, &repaired);
    let Ok(floats_changed) = continue_floats(
        tree,
        styles,
        fonts,
        &mut taffy_tree,
        &cands.floats,
        &dom_of,
        icb_node,
        available,
    ) else {
        return (SolvedGeometry::aborted(), None, Default::default());
    };
    if repair_calc_widths(
        styles,
        fonts,
        &mut taffy_tree,
        &cands.calc_cands,
        icb_node,
        available,
        &mut repaired,
    )
    .is_err()
    {
        return (SolvedGeometry::aborted(), None, Default::default());
    }
    let Ok(box_repaired) = repair_box_sizes(
        styles,
        fonts,
        &mut taffy_tree,
        &cands.box_cands,
        icb_node,
        available,
        &mut repaired,
    ) else {
        return (SolvedGeometry::aborted(), None, Default::default());
    };
    let Ok(replaced_repaired) = repair_replaced_sizes(
        tree,
        styles,
        &images,
        fonts,
        &mut taffy_tree,
        &cands.replaced_cands,
        &run_wrappers,
        icb_node,
        available,
    ) else {
        return (SolvedGeometry::aborted(), None, Default::default());
    };
    let Ok(wrap_repaired) = repair_wrap_host_intrinsics(
        tree,
        styles,
        fonts,
        &mut taffy_tree,
        &node_map,
        &cands.floats,
        &dom_of,
        has_shadows,
        icb_node,
        available,
    ) else {
        return (SolvedGeometry::aborted(), None, Default::default());
    };
    if place_table_spans(fonts, &mut taffy_tree, icb_node, available, &table_meta).is_err() {
        return (SolvedGeometry::aborted(), None, Default::default());
    }
    let has_table_spans = !table_meta.span_jobs.is_empty();
    let calc_repaired = !pre_resolved.is_empty() || !repaired.is_empty();
    let has_floats = !cands.floats.is_empty();
    let can_fast_vp = !ran_pre_solve
        && !floats_changed
        && !has_floats
        && !calc_repaired
        && !box_repaired
        && !replaced_repaired
        && !wrap_repaired
        && !has_table_spans;
    let t_fixup = t_s0.map(|t| t.elapsed()).unwrap_or_default();
    let baseline_shifts =
        compute_baseline_shifts(tree, &node_map, styles, &taffy_tree, &run_wrappers, fonts);
    if let Some(t0) = t_s0 {
        let t_end = t0.elapsed();
        let _ = std::io::Write::write_fmt(
            &mut std::io::stderr(),
            format_args!(
                "[solve-trace] nodes={} vp_r={} static={} harvest={:?} main={:?} fixup={:?} base={:?} total={:?}\n",
                node_map.len(),
                vp.right,
                static_pos.len(),
                t_harvest,
                t_main.saturating_sub(t_harvest),
                t_fixup.saturating_sub(t_main),
                t_end.saturating_sub(t_fixup),
                t_end,
            ),
        );
    }

    (
        SolvedGeometry {
            taffy_tree,
            node_map,
            images,
            img_srcs,
            images_dims_only,
            static_pos,
            baseline_shifts,
            run_wrappers,
            collapsed_edges: table_meta.collapsed_edges,
            flattened,
            icb_node: Some(icb_node),
            text_src: text_src::take(),
            float_lines: float_lines::take_slots(),
            used_scrollbars: HashMap::new(),
            viewport_height,
            pseudo_hits: std::cell::RefCell::new(Vec::new()),
            floats_continued: floats_changed,
            has_table_spans,
            has_any_table: table_meta.has_any_table || has_table_spans,
        },
        can_fast_vp.then_some(post_static_entries),
        dom_of,
    )
}
