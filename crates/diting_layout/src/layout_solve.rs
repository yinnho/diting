//! Public layout entry: solve the box tree, then the `layout_dom*` faces.
//!
//! The public names stay re-exported from the crate root. `SolvedGeometry`'s
//! fields stay crate-visible: the collect walk and the fixup passes read them.
//! This module names the builders and the fixup passes it runs.

use std::collections::{HashMap, HashSet};

use diting_css::ComputedStyle;
use diting_dom::tree::{DomTree, NodeId};
use diting_taffy::prelude::{AvailableSpace, Display, Size, Style};

use crate::Rect;
use crate::composed::render_children;
use crate::element_build::build_element;
use crate::float_lines;
use crate::flow_tree::FlowTree as TaffyTree;
use crate::image::{DecodedImage, PersistentImageCache};
use crate::layout_collect::layout_collect;
use crate::paint_items::PaintItem;
use crate::replaced::{repair_replaced_sizes, resolve_img_source};
use crate::solve_fixup::{
    continue_floats, harvest_static_positions, pre_resolve_icb_calc_widths, repair_box_sizes,
    repair_calc_widths, repair_wrap_host_intrinsics, reparent_out_of_flow,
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
    wrapper_set: &std::collections::HashSet<diting_taffy::tree::NodeId>,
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
    wrapper_set: &std::collections::HashSet<diting_taffy::tree::NodeId>,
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
        for c in taffy_tree.children(node).unwrap_or_default() {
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
    shifts: &HashMap<diting_taffy::tree::NodeId, f32>,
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
    for child in taffy_tree.children(node).unwrap_or_default() {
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
fn compute_baseline_shifts(
    tree: &DomTree,
    node_map: &HashMap<diting_taffy::tree::NodeId, NodeId>,
    styles: &HashMap<NodeId, ComputedStyle>,
    taffy_tree: &TaffyTree<TextLeaf>,
    run_wrappers: &std::collections::HashSet<diting_taffy::tree::NodeId>,
    fonts: &FontBook,
) -> HashMap<diting_taffy::tree::NodeId, f32> {
    let mut shifts: HashMap<diting_taffy::tree::NodeId, f32> = HashMap::new();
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
    // Precompute depth once per wrapper instead of recomputing ancestor chains
    // on every comparison inside `sort_by_key`.
    let mut ordered: Vec<(usize, u64, diting_taffy::tree::NodeId)> = run_wrappers
        .iter()
        .map(|&w| {
            let mut d = 0usize;
            let mut cur = w;
            while let Some(p) = taffy_tree.parent(cur) {
                d += 1;
                cur = p;
            }
            (d, u64::from(w), w)
        })
        .collect();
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
        let Ok(children) = taffy_tree.children(wrapper) else {
            continue;
        };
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
        for child in children {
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
fn atomic_vertical_align_raise(
    tree: &DomTree,
    node_map: &HashMap<diting_taffy::tree::NodeId, NodeId>,
    styles: &HashMap<NodeId, ComputedStyle>,
    child: diting_taffy::tree::NodeId,
    fonts: &FontBook,
) -> f32 {
    let Some(&dom_id) = node_map.get(&child) else {
        return 0.0;
    };
    let Some(st) = styles.get(&dom_id) else {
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
fn item_baseline(
    tree: &DomTree,
    node_map: &HashMap<diting_taffy::tree::NodeId, NodeId>,
    styles: &HashMap<NodeId, ComputedStyle>,
    taffy_tree: &TaffyTree<TextLeaf>,
    child: diting_taffy::tree::NodeId,
    shifts: &HashMap<diting_taffy::tree::NodeId, f32>,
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
            let base = if taffy_tree.children(child).map_or(0, |c| c.len()) > 0 {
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

/// The solved half of a layout run, split out for #395: the taffy tree after
/// every pass (build, static-position harvest, reparent, main solve, float
/// continuation, calc repair, table span placement) plus the auxiliary maps
/// the collect walk consumes. Paint-only property writes — transform and
/// opacity, everything a GSAP-style timeline seek lands — are invisible to
/// all of it: `to_taffy_style` maps only geometry families, the solve passes
/// consume only those, and baseline shifts read pure layout. A fresh
/// [`layout_collect`] over a cached [`SolvedGeometry`] is therefore
/// bit-identical to re-running the whole pipeline — which is what lets the
/// video pump repaint per-seek frames without the full-page relayout it used
/// to pay (43 solves × 114ms on the probe page).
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
    pub(crate) node_map: HashMap<diting_taffy::tree::NodeId, NodeId>,
    pub(crate) images: HashMap<NodeId, DecodedImage>,
    /// `<img>` `(dom_id, resolved_src)` pairs captured during a `DimensionsOnly`
    /// solve so a subsequent lazy paint upgrade can hydrate full RGBA8 pixels
    /// without re-walking the DOM or re-solving Taffy.
    pub(crate) img_srcs: Vec<(NodeId, String)>,
    pub(crate) images_dims_only: bool,
    pub(crate) static_pos: HashMap<NodeId, (f32, f32)>,
    pub(crate) baseline_shifts: HashMap<diting_taffy::tree::NodeId, f32>,
    pub(crate) run_wrappers: std::collections::HashSet<diting_taffy::tree::NodeId>,
    pub(crate) collapsed_edges: HashMap<NodeId, [bool; 4]>,
    pub(crate) flattened: HashMap<NodeId, Vec<diting_taffy::tree::NodeId>>,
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
    fn aborted() -> Self {
        float_lines::reset();
        SolvedGeometry {
            taffy_tree: TaffyTree::new(),
            node_map: HashMap::new(),
            images: HashMap::new(),
            img_srcs: Vec::new(),
            images_dims_only: false,
            static_pos: HashMap::new(),
            baseline_shifts: HashMap::new(),
            run_wrappers: std::collections::HashSet::new(),
            collapsed_edges: HashMap::new(),
            flattened: HashMap::new(),
            icb_node: None,
            text_src: Default::default(),
            float_lines: Default::default(),
            used_scrollbars: HashMap::new(),
            viewport_height: 0.0,
            pseudo_hits: std::cell::RefCell::new(Vec::new()),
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
pub fn layout_solve(
    tree: &DomTree,
    styles: &HashMap<NodeId, ComputedStyle>,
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
pub fn layout_solve_with_cache(
    tree: &DomTree,
    styles: &HashMap<NodeId, ComputedStyle>,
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
pub fn layout_solve_rooted(
    tree: &DomTree,
    styles: &HashMap<NodeId, ComputedStyle>,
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
/// [`ImageDecodeMode`]. Even when `image_cache` is `None`, one local cache is
/// shared across classic-scrollbar retry passes so images never re-decode
/// within a single solve.
#[allow(clippy::too_many_arguments)] // Public cached subtree layout solve API taking explicit borrowed inputs
pub fn layout_solve_rooted_with_cache(
    tree: &DomTree,
    styles: &HashMap<NodeId, ComputedStyle>,
    fonts: &FontBook,
    viewport_width: f32,
    viewport_height: f32,
    network_bytes: Option<&HashMap<String, std::sync::Arc<Vec<u8>>>>,
    base_url: Option<&str>,
    root: Option<NodeId>,
    image_cache: Option<&PersistentImageCache>,
    decode_mode: ImageDecodeMode,
) -> SolvedGeometry {
    let owned_cache;
    let cache: &PersistentImageCache = match image_cache {
        Some(c) => c,
        None => {
            owned_cache = PersistentImageCache::new();
            &owned_cache
        }
    };
    // Classic scrollbars: an `overflow: auto` box (or the viewport) only
    // reserves its bar once its content is seen to overflow, so solve,
    // measure, and re-solve until no new bar appears. Each round only ever
    // adds a bar, so this ends; nothing overflows on most pages and the
    // first solve stands.
    crate::scrollbars::reset();
    // A stable gutter reserves from the first solve; bars join as overflow
    // shows up.
    let mut vp = root.map_or_else(diting_css::UsedScrollbar::default, |r| {
        crate::scrollbars::viewport_plan(tree, styles, r)
    });
    let (mut solved, mut can_fast_vp) = solve_pass(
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
        solved.taffy_tree.drop_caches();
        return solved;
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
        if !outcome.elem_changed && can_fast_vp {
            if let Ok(mut icb_style) = solved.taffy_tree.style(icb_node).cloned() {
                icb_style.border = diting_taffy::geometry::Rect {
                    left: diting_taffy::style::LengthPercentage::length(vp.left),
                    right: diting_taffy::style::LengthPercentage::length(vp.right),
                    top: diting_taffy::style::LengthPercentage::length(vp.top),
                    bottom: diting_taffy::style::LengthPercentage::length(vp.bottom),
                };
                let _ = solved.taffy_tree.set_style(icb_node, icb_style);
                let pre_resolved = pre_resolve_icb_calc_widths(
                    styles,
                    &mut solved.taffy_tree,
                    &solved.node_map,
                    icb_node,
                    (viewport_width - vp.left - vp.right).max(0.0),
                );
                let mut repaired = HashMap::new();
                float_lines::reset();
                let re_ok = solved
                    .taffy_tree
                    .compute_layout_with_block_measure(
                        icb_node,
                        available,
                        |inputs, id, ctx, style, block| {
                            float_lines::measure_node(fonts, inputs, id, ctx, style, block)
                        },
                    )
                    .is_ok()
                    && repair_calc_widths(
                        styles,
                        fonts,
                        &mut solved.taffy_tree,
                        &solved.node_map,
                        icb_node,
                        available,
                        &pre_resolved,
                        &mut repaired,
                    )
                    .is_ok()
                    && repair_box_sizes(
                        styles,
                        fonts,
                        &mut solved.taffy_tree,
                        &solved.node_map,
                        icb_node,
                        available,
                        &mut repaired,
                    )
                    .is_ok();
                if re_ok {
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
            break;
        }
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
        can_fast_vp = next.1;
    }
    if solved.icb_node.is_some() {
        solved.used_scrollbars = crate::scrollbars::finalize(&solved, tree, styles, root_id);
        solved.taffy_tree.drop_caches();
    }
    crate::scrollbars::reset();
    solved
}

#[allow(clippy::too_many_arguments)] // Core layout solve pass passing borrowed DOM, styles, fonts, and caches
fn solve_pass(
    tree: &DomTree,
    styles: &HashMap<NodeId, ComputedStyle>,
    fonts: &FontBook,
    viewport_width: f32,
    viewport_height: f32,
    network_bytes: Option<&HashMap<String, std::sync::Arc<Vec<u8>>>>,
    base_url: Option<&str>,
    root: Option<NodeId>,
    vp: diting_css::UsedScrollbar,
    image_cache: &PersistentImageCache,
    decode_mode: ImageDecodeMode,
) -> (SolvedGeometry, bool) {
    text_src::reset();
    float_lines::reset();
    crate::style_map::reset_track_exprs();
    let mut taffy_tree = TaffyTree::new();
    let mut node_map: HashMap<diting_taffy::tree::NodeId, NodeId> =
        HashMap::with_capacity(styles.len());

    // Image pre-pass backed by the persistent realm cache:
    // - `DimensionsOnly` (`GeometryOnly` layouts): reads only headers (0 RGBA8
    //   buffers, cached across layouts) and records `(id, src)` for lazy paint
    //   upgrade.
    // - `FullRgba` (paint/screenshot): parallel-decodes only cache-missed srcs
    //   across up to 8 worker threads (#112) and reuses cached Arcs on hits.
    let mut images: HashMap<NodeId, DecodedImage> = HashMap::new();
    let mut img_srcs: Vec<(NodeId, String)> = Vec::new();
    fn collect_img_nodes_shadow(
        tree: &DomTree,
        id: NodeId,
        out: &mut Vec<(NodeId, String)>,
        viewport_width: f32,
        base_url: Option<&str>,
        depth: usize,
    ) {
        if depth >= MAX_SOLVE_WALK_DEPTH {
            return;
        }
        let is_img = tree
            .with_node(id, |n| {
                n.as_element().is_some_and(|e| {
                    e.local.as_str() == "img"
                        || (e.local.as_str() == "input"
                            && n.get_attribute("type")
                                .is_some_and(|t| t.trim().eq_ignore_ascii_case("image")))
                })
            })
            .unwrap_or(false);
        if is_img && let Some(src) = resolve_img_source(tree, id, viewport_width, base_url) {
            out.push((id, src));
        }
        for child in render_children(tree, id) {
            collect_img_nodes_shadow(tree, child, out, viewport_width, base_url, depth + 1);
        }
    }
    let images_dims_only = decode_mode == ImageDecodeMode::DimensionsOnly;
    let has_shadows = root.is_some_and(|r| tree.subtree_has_shadow_roots(r));
    let mut had_imgs = false;
    if let Some(root_id) = &root {
        if has_shadows {
            collect_img_nodes_shadow(tree, *root_id, &mut img_srcs, viewport_width, base_url, 0);
        } else {
            let mut candidate_imgs: Vec<NodeId> = Vec::new();
            {
                let view = tree.read_view();
                let cap = view.node_slot_count();
                let mut stack = Vec::with_capacity(64);
                stack.push((*root_id, 0usize));
                let mut steps = 0usize;
                while let Some((id, depth)) = stack.pop() {
                    steps += 1;
                    if steps > cap || depth >= MAX_SOLVE_WALK_DEPTH {
                        continue;
                    }
                    let Some(node) = view.get(id) else {
                        continue;
                    };
                    if let Some(e) = node.as_element()
                        && (e.local.as_str() == "img"
                            || (e.local.as_str() == "input"
                                && node
                                    .get_attribute("type")
                                    .is_some_and(|t| t.trim().eq_ignore_ascii_case("image"))))
                    {
                        candidate_imgs.push(id);
                    }
                    let mut c = node.last_child;
                    let mut csteps = 0usize;
                    while let Some(cid) = c {
                        csteps += 1;
                        if csteps > cap {
                            break;
                        }
                        stack.push((cid, depth + 1));
                        c = view.get(cid).and_then(|cn| cn.prev_sibling);
                    }
                }
            }
            for id in candidate_imgs {
                if let Some(src) = resolve_img_source(tree, id, viewport_width, base_url) {
                    img_srcs.push((id, src));
                }
            }
        }
        had_imgs = !img_srcs.is_empty();
        if had_imgs {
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
    let mut flattened: HashMap<NodeId, Vec<diting_taffy::tree::NodeId>> = HashMap::new();
    // Run wrappers (the IFC stand-in flex rows) recorded at assembly for the
    // post-layout baseline-alignment pass (blitz#750 family) — they can't be
    // re-identified structurally (inline-block boxes share the same taffy
    // style), so the builders log them as they create them.
    let mut run_wrappers: std::collections::HashSet<diting_taffy::tree::NodeId> =
        std::collections::HashSet::new();
    // Table span bookkeeping (rowspan/colspan): build_table logs each spanned
    // table here; the post-layout fixup reads the placeholder geometry and
    // places the lifted absolute cells over their spanned band.
    let mut table_meta = TableBuildMeta::default();
    let Some(root_id) = root else {
        return (SolvedGeometry::aborted(), false);
    };
    let Some(root_node) = build_element(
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
    ) else {
        return (SolvedGeometry::aborted(), false);
    };
    // CSS 2.1 §8.3.1 / §10.6.7: the root element establishes a block
    // formatting context, so descendant margins never collapse through `<html>`
    // into the ICB (paint clipping reads `ComputedStyle`, not taffy overflow).
    if let Ok(mut root_taffy) = taffy_tree.style(root_node).cloned() {
        root_taffy.overflow = diting_taffy::geometry::Point {
            x: diting_taffy::style::Overflow::Hidden,
            y: diting_taffy::style::Overflow::Hidden,
        };
        let _ = taffy_tree.set_style(root_node, root_taffy);
    }

    // The initial containing block (obscura#675 lineage fix): CSS anchors a
    // fixed box's insets — and every percentage that bottoms out at the root
    // — to the VIEWPORT, a notional box DISTINCT from the root element's own
    // content-driven box (blitz keeps html at content height too; conflating
    // the two made the cross-check read html=600 vs blitz=140). Wrap the
    // root element in a synthetic definite viewport-sized taffy node; the
    // reparent pass below lands fixed boxes — and ancestor-less absolutes,
    // whose containing block is also the ICB — on it, so taffy's inset math
    // has a real viewport to resolve against. The wrapper has no DOM node,
    // so collect/paint walks keyed by node_map skip it. Children taller
    // than the viewport overflow visibly; taffy doesn't clip.
    let icb_node = taffy_tree
        .new_leaf(Style {
            // Block, not taffy's Flex default: the root element must stay a
            // stretching BLOCK child (a flex item would shrink html to
            // max-content — probe: 500px child → html=500 instead of VW).
            display: Display::Block,
            size: Size {
                width: diting_taffy::style::Dimension::length(viewport_width),
                height: diting_taffy::style::Dimension::length(viewport_height),
            },
            // Viewport scrollbars/gutters inset the initial containing
            // block: border widths shrink both the content box html lays
            // out in and the padding box fixed/absolute boxes resolve
            // their insets against.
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
    let trace_solve = std::env::var("DITING_LAYOUT_TRACE").is_ok();
    let t_s0 = trace_solve.then(std::time::Instant::now);
    let mut static_pos = harvest_static_positions(
        tree,
        styles,
        fonts,
        &mut taffy_tree,
        &node_map,
        icb_node,
        available,
    );
    // If `harvest_static_positions` already ran a full flow layout and proved
    // vertical viewport overflow, reserve the vertical viewport bar right now
    // (while out-of-flow boxes are still in their DOM parents) so the single
    // `TaffyTree` finishes in ONE `solve_pass` without rebuilding from scratch.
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
        if let Ok(mut icb_style) = taffy_tree.style(icb_node).cloned() {
            icb_style.border = diting_taffy::geometry::Rect {
                left: diting_taffy::style::LengthPercentage::length(vp.left),
                right: diting_taffy::style::LengthPercentage::length(vp.right),
                top: diting_taffy::style::LengthPercentage::length(vp.top),
                bottom: diting_taffy::style::LengthPercentage::length(vp.bottom),
            };
            let _ = taffy_tree.set_style(icb_node, icb_style);
            float_lines::reset();
            static_pos = harvest_static_positions(
                tree,
                styles,
                fonts,
                &mut taffy_tree,
                &node_map,
                icb_node,
                available,
            );
        }
    }
    let t_harvest = t_s0.map(|t| t.elapsed()).unwrap_or_default();
    reparent_out_of_flow(tree, styles, &mut taffy_tree, &node_map, icb_node, root);
    let pre_resolved = pre_resolve_icb_calc_widths(
        styles,
        &mut taffy_tree,
        &node_map,
        icb_node,
        (viewport_width - vp.left - vp.right).max(0.0),
    );
    let mut repaired = HashMap::new();
    // Clear any float-slot measurements recorded during `harvest_static_positions`
    // before reparenting out-of-flow boxes.
    float_lines::reset();
    // Measured-leaf dispatch (batch 3a): pure-text runs carry a TextLeaf
    // context and measure through the FontBook; every other leaf must fall
    // through to taffy's own style-based sizing — the closure fires for ALL
    // childless nodes, so returning HIDDEN here would zero plain leaves
    // (that's exactly what stock compute_layout does below via the same fn).
    let measured = taffy_tree.compute_layout_with_block_measure(
        icb_node,
        available,
        |inputs, id, ctx, style, block| {
            float_lines::measure_node(fonts, inputs, id, ctx, style, block)
        },
    );
    if measured.is_err() {
        return (SolvedGeometry::aborted(), false);
    }
    let t_main = t_s0.map(|t| t.elapsed()).unwrap_or_default();

    let Ok(floats_changed) = continue_floats(
        tree,
        styles,
        fonts,
        &mut taffy_tree,
        &node_map,
        icb_node,
        available,
    ) else {
        return (SolvedGeometry::aborted(), false);
    };
    if repair_calc_widths(
        styles,
        fonts,
        &mut taffy_tree,
        &node_map,
        icb_node,
        available,
        &pre_resolved,
        &mut repaired,
    )
    .is_err()
    {
        return (SolvedGeometry::aborted(), false);
    }
    let Ok(box_repaired) = repair_box_sizes(
        styles,
        fonts,
        &mut taffy_tree,
        &node_map,
        icb_node,
        available,
        &mut repaired,
    ) else {
        return (SolvedGeometry::aborted(), false);
    };
    let Ok(replaced_repaired) = repair_replaced_sizes(
        tree,
        styles,
        &images,
        fonts,
        &mut taffy_tree,
        &node_map,
        &run_wrappers,
        icb_node,
        available,
    ) else {
        return (SolvedGeometry::aborted(), false);
    };
    let Ok(wrap_repaired) = repair_wrap_host_intrinsics(
        tree,
        styles,
        fonts,
        &mut taffy_tree,
        &node_map,
        icb_node,
        available,
    ) else {
        return (SolvedGeometry::aborted(), false);
    };
    if place_table_spans(fonts, &mut taffy_tree, icb_node, available, &table_meta).is_err() {
        return (SolvedGeometry::aborted(), false);
    }
    let has_table_spans = !table_meta.span_jobs.is_empty();
    let calc_repaired = !pre_resolved.is_empty() || !repaired.is_empty();
    let has_floats = styles.values().any(|s| s.float_side.is_some());
    let can_fast_vp = static_pos.is_empty()
        && !had_imgs
        && !floats_changed
        && !has_floats
        && !calc_repaired
        && !box_repaired
        && !replaced_repaired
        && !wrap_repaired
        && !has_table_spans;
    let t_fixup = t_s0.map(|t| t.elapsed()).unwrap_or_default();
    // Baseline alignment of inline runs (blitz#750 family): per-line shifts
    // computed against the FINAL layout, applied during the collect walk.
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
        },
        can_fast_vp,
    )
}
