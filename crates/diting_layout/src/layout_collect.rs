//! Collect half of a layout run, plus viewport overflow propagation.
//!
//! The public entry points stay re-exported from the crate root. This
//! module names the walk types and the helpers that turn a solved tree
//! into paint items.

use std::collections::HashMap;

use diting_css::Overflow;
use diting_dom::tree::{DomTree, NodeId};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::Rect;
use crate::collect::{self, Xf, ZEscape, collect, collect_geometry_shared};
use crate::float_lines;
use crate::flow_tree::FlowTree as TaffyTree;
use crate::image::DecodedImage;
use crate::layout_solve::{SolvedGeometry, expand_wrapped_leaves};
use crate::paint_items::PaintItem;
use crate::solve_fixup::StyleLookup;
use crate::sticky::{LayoutCollect, PseudoHit, StickySpan};
use crate::style_map::side_px;
use crate::style_tree::SharedStyleMap;
use crate::text::FontBook;
use crate::text_run::{TextLeaf, clamp_corner_radii, effective_line_height, font_context};
use crate::text_src;

/// css-overflow-3 §3.3 overflow propagation (blitz#880): overflow on the
/// root element applies to the VIEWPORT itself; when that value is
/// `visible`, the first `body` child that generates a box hands ITS overflow
/// to the viewport instead (a `display:none` body generates no box and
/// propagates nothing). `hidden`/`clip` arriving there makes the page
/// unscrollable — the scrolling area collapses to exactly the viewport.
/// Every reader of the root scroll range (`scroll_extent`, `band_frame`)
/// must consult this or they disagree on the scrollable range.
pub fn effective_viewport_overflow<S: StyleLookup>(
    dom: &DomTree,
    styles: &S,
    root: NodeId,
    has_box: impl Fn(NodeId) -> bool,
) -> Overflow {
    let ov = |id: NodeId| {
        styles
            .get_style(&id)
            .map(|s| s.effective_overflow())
            .unwrap_or(Overflow::Visible)
    };
    let local = |id: NodeId| -> Option<String> {
        dom.get_node(id).and_then(|n| {
            n.as_element()
                .map(|e| e.local.to_ascii_lowercase().as_str().to_string())
        })
    };
    // The viewport-carrying element: a body query climbs to its parent (the
    // root element in a normal document); anything else is taken as-is.
    let root_elem = if local(root).as_deref() == Some("body") {
        dom.get_node(root).and_then(|n| n.parent).unwrap_or(root)
    } else {
        root
    };
    let root_ov = ov(root_elem);
    if root_ov != Overflow::Visible {
        return root_ov;
    }
    for child in dom.children(root_elem) {
        if local(child).as_deref() == Some("body") {
            // First body child only: no box → no propagation, and no
            // fallback to a later body (WPT overflow-body-propagation-016).
            return if has_box(child) { ov(child) } else { root_ov };
        }
    }
    root_ov
}

/// Whether `body`'s overflow propagated to the viewport (css-overflow-3
/// §3.3, blitz#880): its used value then flips back to `visible`, so the
/// body must not clip its own descendants in paint.
pub fn body_overflow_propagates<S: StyleLookup>(
    dom: &DomTree,
    styles: &S,
    body: NodeId,
    has_box: impl Fn(NodeId) -> bool,
) -> bool {
    body_overflow_propagates_with(dom, styles, body, has_box)
}

pub(crate) fn body_overflow_propagates_with<S: crate::solve_fixup::StyleLookup>(
    dom: &DomTree,
    styles: &S,
    body: NodeId,
    has_box: impl Fn(NodeId) -> bool,
) -> bool {
    let Some(html) = dom.get_node(body).and_then(|n| n.parent) else {
        return false;
    };
    let html_ov = styles
        .get_style(&html)
        .map(|s| s.effective_overflow())
        .unwrap_or(Overflow::Visible);
    if html_ov != Overflow::Visible {
        return false;
    }
    // Propagation only ever happens for the first body child of the root
    // element, and only when it generates a box and carries a non-visible
    // value (visible hands up nothing).
    let first_body = dom.children(html).into_iter().find(|c| {
        dom.get_node(*c)
            .and_then(|n| {
                n.as_element()
                    .map(|e| e.local.to_ascii_lowercase().as_str() == "body")
            })
            .unwrap_or(false)
    });
    first_body == Some(body)
        && has_box(body)
        && styles
            .get_style(&body)
            .map(|s| s.effective_overflow())
            .unwrap_or(Overflow::Visible)
            != Overflow::Visible
}

/// Re-run ONLY the collect half against a cached solve. Layout splits in
/// two halves for #395: the taffy solve (build, static-position harvest,
/// reparent, main solve, float continuation, calc repair, table placement)
/// is blind to paint-only properties — transform and opacity never reach
/// `to_taffy_style` — so this is the half a paint-only style write must
/// re-run, against the cached solve, instead of paying for a fresh taffy
/// pass (43 solves × 114ms on the probe page).
pub fn layout_collect<S: StyleLookup>(
    tree: &DomTree,
    styles: &S,
    fonts: &FontBook,
    solved: &SolvedGeometry,
    viewport_width: f32,
) -> LayoutCollect {
    layout_collect_with_images(tree, styles, fonts, solved, viewport_width, None)
}

#[allow(clippy::too_many_arguments)]
fn run_collect_pass<S: StyleLookup>(
    tree: &DomTree,
    styles: &S,
    fonts: &FontBook,
    solved: &SolvedGeometry,
    images: &HashMap<NodeId, DecodedImage>,
    icb_node: diting_taffy::tree::NodeId,
    viewport_width: f32,
    collect_paint: bool,
    compute_ink: bool,
    rects: &mut HashMap<NodeId, Rect>,
    local_geom: &mut HashMap<NodeId, (Rect, [f32; 6])>,
    abs_by_node: &mut HashMap<diting_taffy::tree::NodeId, Rect>,
    local_by_node: &mut HashMap<diting_taffy::tree::NodeId, (Rect, [f32; 6])>,
    node_first_item: &mut HashMap<diting_taffy::tree::NodeId, usize>,
    sticky_spans: &mut Vec<StickySpan>,
    scroller_spans: &mut Vec<StickySpan>,
    items: &mut Vec<PaintItem>,
    paint_order: &mut Vec<NodeId>,
) -> (f32, f32) {
    let mut root_escapes: Vec<ZEscape> = Vec::new();
    let mut pseudo_hits_buf = solved.pseudo_hits.borrow_mut();
    pseudo_hits_buf.clear();
    let dom_view = tree.read_view();
    let cx = collect::Ctx {
        tree,
        dom_view: &dom_view,
        taffy_tree: &solved.taffy_tree,
        node_map: &solved.node_map,
        styles,
        fonts,
        images,
        static_pos: &solved.static_pos,
        baseline_shifts: &solved.baseline_shifts,
        collapsed_edges: &solved.collapsed_edges,
        viewport_width,
        viewport_height: solved.viewport_height,
        collect_paint,
        compute_ink,
        record_abs_by_node: collect_paint || !solved.flattened.is_empty(),
    };
    let mut out = collect::Out {
        rects,
        local_geom,
        abs_by_node,
        local_by_node,
        node_first_item,
        sticky_spans,
        scroller_spans,
        items,
        paint_order,
        pseudo_hits: &mut pseudo_hits_buf,
        text_ink_extent: (0.0, 0.0),
    };
    collect(
        &cx,
        &mut out,
        &mut root_escapes,
        icb_node,
        (0.0, 0.0),
        (0.0, 0.0),
        Xf::IDENTITY,
        1.0,
        None,
    );
    debug_assert!(root_escapes.is_empty());
    out.text_ink_extent
}

/// Geometry-only collect over a [`SolvedGeometry`]: populates border-box rects,
/// z-sorted paint order, local event-coordinate geometry, and bare-text ink
/// extent WITHOUT building `Vec<PaintItem>`, compiling SVGs, or splicing inline
/// decoration bands. Callers that need rasters or text-range rects collect
/// paint items lazily via [`layout_collect_with_images`] against the same
/// cached solve.
#[allow(clippy::type_complexity)]
pub fn layout_collect_geometry<S: StyleLookup>(
    tree: &DomTree,
    styles: &S,
    fonts: &FontBook,
    solved: &SolvedGeometry,
    viewport_width: f32,
) -> (
    HashMap<NodeId, Rect>,
    Vec<NodeId>,
    HashMap<NodeId, (Rect, [f32; 6])>,
    (f32, f32),
) {
    layout_collect_geometry_opts(tree, styles, fonts, solved, viewport_width, true)
}

/// Like [`layout_collect_geometry`], with an explicit `compute_ink` toggle so
/// callers that only need element rects/hit-test geometry (e.g.
/// `getBoundingClientRect`) can skip bare-text ink extent estimation.
#[allow(clippy::type_complexity)]
pub fn layout_collect_geometry_opts<S: StyleLookup>(
    tree: &DomTree,
    styles: &S,
    fonts: &FontBook,
    solved: &SolvedGeometry,
    viewport_width: f32,
    compute_ink: bool,
) -> (
    HashMap<NodeId, Rect>,
    Vec<NodeId>,
    HashMap<NodeId, (Rect, [f32; 6])>,
    (f32, f32),
) {
    let cap = solved.node_map.len();
    let mut rects = HashMap::with_capacity(cap);
    let mut paint_order: Vec<NodeId> = Vec::with_capacity(cap);
    let mut local_geom: HashMap<NodeId, (Rect, [f32; 6])> = HashMap::with_capacity(cap);
    let Some(icb_node) = solved.icb_node else {
        return (rects, paint_order, local_geom, (0.0, 0.0));
    };
    let mut abs_by_node = HashMap::new();
    let mut local_by_node = HashMap::new();
    let mut node_first_item = HashMap::new();
    let mut sticky_spans = Vec::new();
    let mut scroller_spans = Vec::new();
    let mut items = Vec::new();
    let text_ink_extent = run_collect_pass(
        tree,
        styles,
        fonts,
        solved,
        &solved.images,
        icb_node,
        viewport_width,
        false,
        compute_ink,
        &mut rects,
        &mut local_geom,
        &mut abs_by_node,
        &mut local_by_node,
        &mut node_first_item,
        &mut sticky_spans,
        &mut scroller_spans,
        &mut items,
        &mut paint_order,
    );
    debug_assert!(items.is_empty());
    union_flattened_rects(
        tree,
        styles,
        fonts,
        &solved.flattened,
        &abs_by_node,
        &mut rects,
    );
    (rects, paint_order, local_geom, text_ink_extent)
}

/// Incremental geometry-only collect directly over `&SharedStyleMap` used by
/// [`crate::PersistentLayoutSession`]: skips clean subtrees via `cache`,
/// updates `rects` / `local_geom` / `paint_order` in place, prunes
/// `removed_nodes`, and emits exact `dirty_visual_rects` (old + new rects of
/// every moved, resized, added, removed, or paint-dirty element).
#[allow(clippy::too_many_arguments)]
pub(crate) fn layout_collect_geometry_incremental_shared(
    tree: &DomTree,
    styles: &SharedStyleMap,
    fonts: &FontBook,
    solved: &SolvedGeometry,
    viewport_width: f32,
    compute_ink: bool,
    dirty_taffy: Option<&FxHashSet<diting_taffy::tree::NodeId>>,
    dirty_paint_dom: &FxHashSet<NodeId>,
    removed_nodes: &[NodeId],
    newly_flattened: &[NodeId],
    candidate_stale_doms: Option<&[NodeId]>,
    dom_to_taffy: Option<&FxHashMap<NodeId, diting_taffy::tree::NodeId>>,
    cache: &mut SubtreeCollectCache,
    rects: &mut FxHashMap<NodeId, Rect>,
    paint_order: &mut Vec<NodeId>,
    local_geom: &mut FxHashMap<NodeId, (Rect, [f32; 6])>,
    dirty_visual_rects: &mut Vec<Rect>,
) -> (f32, f32) {
    dirty_visual_rects.clear();
    let had_prev_rects = !rects.is_empty();
    let is_cold = dirty_taffy.is_none();
    let full_flattened_union = is_cold || !cache.flattened_index_ready;
    if is_cold {
        paint_order.clear();
        cache.clear_entries();
        cache.prev_paint_order.clear();
        cache.prev_pseudo_hits.clear();
        cache.abs_by_node.clear();
        let est = solved.node_map.len();
        if est > 0 {
            let est_flat = est.saturating_add(solved.flattened.len());
            rects.reserve(est_flat.saturating_sub(rects.len()));
            local_geom.reserve(est.saturating_sub(local_geom.len()));
            paint_order.reserve(est);
            if !had_prev_rects {
                dirty_visual_rects.reserve(est);
            }
        }
        let slots = solved.taffy_tree.node_slot_count();
        if cache.entries.len() < slots {
            cache.entries.resize(slots, SubtreeCollectEntry::EMPTY);
        }
    } else {
        std::mem::swap(&mut cache.prev_paint_order, paint_order);
        paint_order.clear();
    }
    for &rm in removed_nodes {
        if let Some(old_r) = rects.remove(&rm)
            && (old_r.width > 0.0 || old_r.height > 0.0)
        {
            dirty_visual_rects.push(old_r);
        }
        local_geom.remove(&rm);
    }
    let Some(icb_node) = solved.icb_node else {
        rects.clear();
        local_geom.clear();
        cache.clear();
        return (0.0, 0.0);
    };
    let dom_to_taffy_ref = dom_to_taffy;
    if full_flattened_union {
        cache.kid_to_flattened.clear();
        cache.flattened_kid_bits.clear();
        if !solved.flattened.is_empty() {
            cache.kid_to_flattened.reserve(solved.flattened.len());
            for (&dom, kids) in &solved.flattened {
                for &k in kids {
                    cache
                        .kid_to_flattened
                        .entry(k)
                        .and_modify(|e| e.push_unique(dom))
                        .or_insert(FlattenedOwners::One(dom));
                    SubtreeCollectCache::set_node_bit(&mut cache.flattened_kid_bits, k);
                }
            }
            cache.abs_by_node.reserve(
                cache
                    .kid_to_flattened
                    .len()
                    .saturating_sub(cache.abs_by_node.len()),
            );
        }
        cache.flattened_index_ready = true;
    }
    let has_static_pos_bits =
        if let (false, Some(d2t)) = (solved.static_pos.is_empty(), dom_to_taffy_ref) {
            cache.static_pos_bits.fill(0);
            for dom_id in solved.static_pos.keys() {
                if let Some(&t) = d2t.get(dom_id) {
                    SubtreeCollectCache::set_node_bit(&mut cache.static_pos_bits, t);
                }
            }
            true
        } else {
            false
        };
    let track_touched = !full_flattened_union && !cache.kid_to_flattened.is_empty();
    let mut touched_abs: Vec<diting_taffy::tree::NodeId> = Vec::new();
    let mut root_escapes: Vec<SharedZEscape> = Vec::new();
    let mut pseudo_hits_buf = solved.pseudo_hits.borrow_mut();
    pseudo_hits_buf.clear();
    let dom_view = tree.read_view();
    let cx = SharedGeomCtx {
        dom_view: &dom_view,
        taffy_tree: &solved.taffy_tree,
        node_map: &solved.node_map,
        styles,
        static_pos: &solved.static_pos,
        has_static_pos_bits,
        baseline_shifts: &solved.baseline_shifts,
        viewport_width,
        compute_ink,
        has_any_table: solved.has_any_table,
        record_abs_by_node: !cache.kid_to_flattened.is_empty(),
        dirty_taffy,
        dirty_paint_dom,
    };
    let mut out = SharedGeomOut {
        rects,
        local_geom,
        paint_order,
        pseudo_hits: &mut pseudo_hits_buf,
        dirty_visual_rects,
        text_ink_extent: (0.0, 0.0),
        cache,
        touched_abs_nodes: track_touched.then_some(&mut touched_abs),
    };
    collect_geometry_shared(
        &cx,
        &mut out,
        &mut root_escapes,
        icb_node,
        (0.0, 0.0),
        (0.0, 0.0),
        Xf::IDENTITY,
        0,
        0,
        0,
    );
    let ink = out.text_ink_extent;
    cache.prev_pseudo_hits.clear();
    if !pseudo_hits_buf.is_empty() {
        cache.prev_pseudo_hits.extend_from_slice(&pseudo_hits_buf);
    }
    drop(pseudo_hits_buf);

    // Union rects for flattened inline wrappers (`<span>`/`<a>`/`<label>`)
    // directly over `&SharedStyleMap` — O(dirty) when incremental; builds
    // `kid_to_flattened` lazily on the first incremental collect so cold
    // layouts skip the reverse index entirely.
    if !solved.flattened.is_empty() {
        let mut last_lh: Option<(u32, bool, Option<diting_css::LineHeightSpec>, f32)> = None;
        let mut union_one = |dom: NodeId, kids: &[diting_taffy::tree::NodeId]| {
            let mut min_x = f32::MAX;
            let mut min_y = f32::MAX;
            let mut max_x = f32::MIN;
            let mut max_y = f32::MIN;
            let mut any = false;
            for k in kids {
                let Some(r) = cache.abs_by_node.get(k) else {
                    continue;
                };
                any = true;
                min_x = min_x.min(r.x);
                min_y = min_y.min(r.y);
                max_x = max_x.max(r.x + r.width);
                max_y = max_y.max(r.y + r.height);
            }
            if any {
                let lh = shared_font_line_height_view(&dom_view, dom, styles, fonts, &mut last_lh);
                let h = max_y - min_y;
                if h > 0.0 && lh - h > 1.0 {
                    let grow = (lh - h) / 2.0;
                    min_y -= grow;
                    max_y += grow;
                }
                let next_r = Rect {
                    x: min_x,
                    y: min_y,
                    width: max_x - min_x,
                    height: max_y - min_y,
                };
                let prev = rects.insert(dom, next_r);
                if prev != Some(next_r) || dirty_paint_dom.contains(&dom) {
                    if let Some(old_r) = prev
                        && old_r != next_r
                        && (old_r.width > 0.0 || old_r.height > 0.0)
                    {
                        dirty_visual_rects.push(old_r);
                    }
                    if next_r.width > 0.0 || next_r.height > 0.0 {
                        dirty_visual_rects.push(next_r);
                    }
                }
            }
        };
        if full_flattened_union {
            for (&dom, kids) in &solved.flattened {
                union_one(dom, kids);
            }
        } else {
            let mut affected: FxHashSet<NodeId> = FxHashSet::default();
            for k in &touched_abs {
                if let Some(owners) = cache.kid_to_flattened.get(k) {
                    owners.extend_into(&mut affected);
                }
            }
            for &dom in newly_flattened {
                if solved.flattened.contains_key(&dom) {
                    affected.insert(dom);
                }
            }
            for &dom in dirty_paint_dom {
                if solved.flattened.contains_key(&dom) {
                    affected.insert(dom);
                }
            }
            for dom in affected {
                if let Some(kids) = solved.flattened.get(&dom) {
                    union_one(dom, kids);
                }
            }
        }
    }
    drop(dom_view);

    // Prune any stale rect entries belonging to nodes no longer in `solved`
    // (e.g. elements whose display transitioned to `none`). O(dirty) when
    // candidate stale DOMs are supplied by the incremental splice pass.
    if let (Some(cands), Some(d2t)) = (candidate_stale_doms, dom_to_taffy) {
        for &dom_id in cands {
            if !d2t.contains_key(&dom_id)
                && !solved.flattened.contains_key(&dom_id)
                && let Some(old_r) = rects.remove(&dom_id)
            {
                if old_r.width > 0.0 || old_r.height > 0.0 {
                    dirty_visual_rects.push(old_r);
                }
                local_geom.remove(&dom_id);
            }
        }
    } else if had_prev_rects {
        let mut stale: Vec<NodeId> = Vec::new();
        let live_boxed: FxHashSet<NodeId> = paint_order.iter().copied().collect();
        for &dom_id in rects.keys() {
            if !live_boxed.contains(&dom_id) && !solved.flattened.contains_key(&dom_id) {
                stale.push(dom_id);
            }
        }
        for dom_id in stale {
            if let Some(old_r) = rects.remove(&dom_id)
                && (old_r.width > 0.0 || old_r.height > 0.0)
            {
                dirty_visual_rects.push(old_r);
            }
            local_geom.remove(&dom_id);
        }
    }

    ink
}

/// Resolve an element's line-height directly from `&SharedStyleMap` over an
/// active `DomReadView` with a 1-slot cache (matching `text_run::font_context`).
/// Fast path: `ComputedStyle` in `StyleTree` already inherits `font_size`,
/// `font_weight`, and `line_height` from ancestors during cascade, so a direct
/// hit on `styles.get(&dom)` avoids climbing 20+ parent hops.
#[inline]
fn shared_font_line_height_view(
    view: &diting_dom::DomReadView<'_>,
    dom: NodeId,
    styles: &SharedStyleMap,
    fonts: &FontBook,
    last: &mut Option<(u32, bool, Option<diting_css::LineHeightSpec>, f32)>,
) -> f32 {
    let (fs, bold, lh_spec) = if let Some(s) = styles.get(&dom) {
        (
            s.font_size.unwrap_or(diting_css::DEFAULT_ROOT_FONT_SIZE),
            s.font_weight.is_some_and(|w| w >= 600),
            s.line_height,
        )
    } else {
        let mut cur = view.get(dom).and_then(|n| n.parent);
        let mut fs = None;
        let mut bold = None;
        let mut lh_spec = None;
        let mut hops = 0usize;
        while let Some(id) = cur {
            hops += 1;
            if hops > 512 {
                break;
            }
            if let Some(s) = styles.get(&id) {
                fs = s.font_size;
                bold = s.font_weight.map(|w| w >= 600);
                lh_spec = s.line_height;
                break;
            }
            cur = view.get(id).and_then(|n| n.parent);
        }
        (
            fs.unwrap_or(diting_css::DEFAULT_ROOT_FONT_SIZE),
            bold.unwrap_or(false),
            lh_spec,
        )
    };
    let key = (fs.to_bits(), bold, lh_spec);
    if let Some((kfs, kb, klh, val)) = *last
        && kfs == key.0
        && kb == key.1
        && klh == key.2
    {
        return val;
    }
    let val = effective_line_height(fonts, lh_spec.as_ref(), fs, bold);
    *last = Some((key.0, key.1, key.2, val));
    val
}

fn union_flattened_rects<S: StyleLookup>(
    tree: &DomTree,
    styles: &S,
    fonts: &FontBook,
    flattened: &FxHashMap<NodeId, Vec<diting_taffy::tree::NodeId>>,
    abs_by_node: &HashMap<diting_taffy::tree::NodeId, Rect>,
    rects: &mut HashMap<NodeId, Rect>,
) {
    for (dom, kids) in flattened {
        if rects.contains_key(dom) {
            continue;
        }
        let mut min_x = f32::MAX;
        let mut min_y = f32::MAX;
        let mut max_x = f32::MIN;
        let mut max_y = f32::MIN;
        let mut any = false;
        for k in kids {
            let Some(r) = abs_by_node.get(k) else {
                continue;
            };
            any = true;
            min_x = min_x.min(r.x);
            min_y = min_y.min(r.y);
            max_x = max_x.max(r.x + r.width);
            max_y = max_y.max(r.y + r.height);
        }
        if any {
            let (_, _, lh) = font_context(tree, *dom, styles, fonts);
            let h = max_y - min_y;
            if h > 0.0 && lh - h > 1.0 {
                let grow = (lh - h) / 2.0;
                min_y -= grow;
                max_y += grow;
            }
            rects.insert(
                *dom,
                Rect {
                    x: min_x,
                    y: min_y,
                    width: max_x - min_x,
                    height: max_y - min_y,
                },
            );
        }
    }
}

/// [`layout_collect`] with host-supplied replaced-element bitmaps layered
/// over the solve's own `<img>` map (canvas compositing, #210): the JS
/// realm owns canvas pixels, so the page host pushes them in per render
/// instead of the solve resolving them from resource bytes. Entries here
/// win over the same-nid img entry (a node is one or the other).
pub fn layout_collect_with_images<S: StyleLookup>(
    tree: &DomTree,
    styles: &S,
    fonts: &FontBook,
    solved: &SolvedGeometry,
    viewport_width: f32,
    extra_images: Option<&HashMap<NodeId, DecodedImage>>,
) -> LayoutCollect {
    let mut rects = HashMap::new();
    let mut items: Vec<PaintItem> = Vec::new();
    // Paint sequence of the boxed elements (obscura #738): filled by the
    // `collect` walk, sibling bands already z-sorted. See the doc on
    // [`layout_dom_with_paint_order_and_images`].
    let mut paint_order: Vec<NodeId> = Vec::new();
    // Per-element LOCAL geometry for the event-coordinate surface (blitz
    // #663 family): the PRE-map border box plus the element's TOTAL
    // accumulated map (own linear part composed over ancestors — the same
    // map gBCR's `rects` entry was produced with). offsetX/Y inverse-maps
    // the hit point through it into the element's local space; hit testing
    // uses it to keep rotate/skew elements from swallowing corners of their
    // mapped bounding box. Keyed by DOM nid directly; the inline-band pass's
    // taffy-keyed `local_by_node` keeps its own shape untouched.
    let mut local_geom: HashMap<NodeId, (Rect, [f32; 6])> = HashMap::new();
    let mut sticky_spans: Vec<StickySpan> = Vec::new();
    // Scroller spans (sticky v2): one per real scroll container, recorded
    // unconditionally at layout time — scroll offsets are read-time paint
    // state that changes without a layout epoch bump, so the spans cannot
    // be gated on the current offset.
    let mut scroller_spans: Vec<StickySpan> = Vec::new();
    let Some(icb_node) = solved.icb_node else {
        return (
            rects,
            items,
            paint_order,
            local_geom,
            sticky_spans,
            scroller_spans,
        );
    };
    let _src_armed = text_src::arm(solved.text_src.clone());
    let _float_lines_armed = float_lines::arm_slots(&solved.float_lines);
    let SolvedGeometry {
        taffy_tree,
        run_wrappers,
        flattened,
        ..
    } = solved;
    let merged_images: Option<HashMap<NodeId, DecodedImage>> = extra_images.map(|extra| {
        let mut m: HashMap<NodeId, DecodedImage> =
            solved.images.iter().map(|(k, v)| (*k, v.clone())).collect();
        for (k, v) in extra.iter() {
            m.insert(*k, v.clone());
        }
        m
    });
    let images: &HashMap<NodeId, DecodedImage> = merged_images.as_ref().unwrap_or(&solved.images);

    let mut abs_by_node: HashMap<diting_taffy::tree::NodeId, Rect> = HashMap::new();
    let mut local_by_node: HashMap<diting_taffy::tree::NodeId, (Rect, [f32; 6])> = HashMap::new();
    let mut node_first_item: HashMap<diting_taffy::tree::NodeId, usize> = HashMap::new();
    let _ = run_collect_pass(
        tree,
        styles,
        fonts,
        solved,
        images,
        icb_node,
        viewport_width,
        true,
        false,
        &mut rects,
        &mut local_geom,
        &mut abs_by_node,
        &mut local_by_node,
        &mut node_first_item,
        &mut sticky_spans,
        &mut scroller_spans,
        &mut items,
        &mut paint_order,
    );
    // Flattened inline wrappers (span/label/a/… — obscura#722 lineage) own no
    // taffy box: the run hoisted their children. getBoundingClientRect still
    // owes them a rect, so union the hoisted kids' absolute boxes into one
    // bounding box. CSS unions the element's own fragments; kids approximate
    // that closely for text content (exact for the common cases).
    union_flattened_rects(tree, styles, fonts, flattened, &abs_by_node, &mut rects);
    // Inline backgrounds (blitz#340 family): a flattened inline element has
    // no taffy box, so the collect walk never reaches the boxed-Bg emission
    // for it and the background-color silently vanished (nicoburns'
    // diagnosis in that issue is the same shape). Paint it as per-line bands
    // over the hoisted content's absolute rects, spliced at the content's
    // first paint item so the color lands under the element's own ink.
    // Nested inlines record a later first item, so their bands splice after
    // the outer's and overpaint it — outer bg under inner bg under ink, the
    // CSS inline paint order.
    if !flattened.is_empty() {
        // A rotated ancestor's SetXf bracket maps everything inside it, and
        // the band rects below are CANVAS-space (each line band maps through
        // the leaf's recorded map) — splicing them raw there would
        // double-map. Bands falling inside a bracket get wrapped in a
        // SetXfCanvas/ClearXf pair that cancels the enclosing map (see the
        // enum doc), so the rotated inline background paints at its canvas
        // rect, still under the leaf's own ink.
        let mut inside_xf = vec![false; items.len()];
        {
            let mut depth = 0usize;
            for (i, it) in items.iter().enumerate() {
                inside_xf[i] = depth > 0;
                match it {
                    PaintItem::SetXf { .. } => depth += 1,
                    PaintItem::ClearXf => depth = depth.saturating_sub(1),
                    _ => {}
                }
            }
        }
        let wrapper_set = run_wrappers;
        let mut inserts: Vec<(usize, usize, Vec<PaintItem>)> = Vec::new();
        for (dom, kids) in flattened {
            // Paint-contributing decoration on a flattened inline (#21):
            // the solid per-line bands this pass always had, a
            // background-image gradient, or a border. The old guard skipped
            // on missing bg-COLOR, silently dropping gradient-only and
            // border-only spans entirely.
            let st = styles.get_style(dom);
            let bg = st.and_then(|s| s.background_color).filter(|c| c.3 != 0);
            // clip:text spans: the band gradient moves into the glyphs (#218).
            let grad = st
                .filter(|s| !s.is_background_clip_text())
                .and_then(|s| s.background_image.as_deref())
                .and_then(diting_css::parse_linear_gradient);
            // (#26): box-shadow layers paint even on a span with no
            // background, gradient, or border at all — shadow-only spans
            // previously fell straight through this guard.
            let shadows = st
                .and_then(|s| s.box_shadow.as_deref().cloned())
                .filter(|v| !v.is_empty());
            let border = st.filter(|s| s.border_style.is_some()).and_then(|s| {
                let widths = [
                    side_px(s.border_width.top),
                    side_px(s.border_width.right),
                    side_px(s.border_width.bottom),
                    side_px(s.border_width.left),
                ];
                widths.iter().any(|w| *w > 0.0).then(|| {
                    let color = s
                        .border_color
                        .or(s.color)
                        .map(|c| [c.0, c.1, c.2, c.3])
                        .unwrap_or([0, 0, 0, 255]);
                    (widths, color)
                })
            });
            if bg.is_none() && grad.is_none() && border.is_none() && shadows.is_none() {
                continue;
            }
            // The recorded kids can be leaves directly or run wrappers
            // holding them at any depth (nested inlines flatten wrapper
            // into wrapper); descend through wrappers so bands measure
            // text geometry, not wrapper spans.
            let mut pieces: Vec<Rect> = Vec::new();
            let mut owners: Vec<diting_taffy::tree::NodeId> = Vec::new();
            for k in kids {
                expand_wrapped_leaves(
                    *k,
                    taffy_tree,
                    wrapper_set,
                    &local_by_node,
                    fonts,
                    &mut pieces,
                    &mut owners,
                );
            }
            let Some(&idx) = owners.iter().filter_map(|n| node_first_item.get(n)).min() else {
                continue;
            };
            let inside = inside_xf.get(idx).copied().unwrap_or(false);
            // Group pieces into line bands by vertical overlap: same-line
            // leaves share the line box even where baseline shifts split
            // their tops; different lines never overlap.
            pieces.sort_by(|a, b| a.y.total_cmp(&b.y).then(a.x.total_cmp(&b.x)));
            let mut bands: Vec<Rect> = Vec::new();
            for r in pieces {
                match bands.last_mut() {
                    Some(last) if r.y < last.y + last.height => {
                        let bottom = (last.y + last.height).max(r.y + r.height);
                        let right = (last.x + last.width).max(r.x + r.width);
                        last.y = last.y.min(r.y);
                        last.x = last.x.min(r.x);
                        last.width = right - last.x;
                        last.height = bottom - last.y;
                    }
                    _ => bands.push(r),
                }
            }
            let mut band_items: Vec<PaintItem> = Vec::new();
            // (#26) slice corner radii: resolve the span's corner_radii
            // against each band box, then box-decoration-break: slice — the
            // FIRST fragment keeps the left corners (TL/BL), the LAST the
            // right (TR/BR), middles are square (Chrome headless evidence on
            // the issue). Per-band clamping shrinks oversized radii the way
            // Chrome's proportional reduction turns a too-tall 16px radius
            // into the elliptical arc on a short line fragment.
            let corners = st.and_then(|s| s.corner_radii);
            let res = |l: &diting_css::Length, basis: f32| match l {
                diting_css::Length::Px(v) => *v,
                diting_css::Length::Percent(p) => p * basis / 100.0,
                diting_css::Length::Calc { percent, .. } => percent * basis / 100.0,
                diting_css::Length::Auto
                | diting_css::Length::MinContent
                | diting_css::Length::MaxContent
                | diting_css::Length::FitContent => 0.0,
            };
            let n_bands = bands.len();
            let frag_radii = |i: usize, band: &Rect| -> [(f32, f32); 4] {
                corners
                    .map(|cs| {
                        let mut rs = std::array::from_fn(|k| {
                            (res(&cs[k].0, band.width), res(&cs[k].1, band.height))
                        });
                        if n_bands > 1 {
                            if i == 0 {
                                rs[1] = (0.0, 0.0);
                                rs[2] = (0.0, 0.0);
                            } else if i + 1 == n_bands {
                                rs[0] = (0.0, 0.0);
                                rs[3] = (0.0, 0.0);
                            } else {
                                rs = [(0.0, 0.0); 4];
                            }
                        }
                        clamp_corner_radii(rs, band.width, band.height)
                    })
                    .unwrap_or([(0.0, 0.0); 4])
            };
            // Shadow geometry rides the fragment border box: the band grown
            // outward by the border widths (left edge only on the first
            // fragment, right only on the last — same slice rule the border
            // strips below follow).
            let [bt, br_, bb, bl] = border.as_ref().map(|(w, _)| *w).unwrap_or([0.0; 4]);
            let frag_rect = |i: usize, band: &Rect| Rect {
                x: if i == 0 { band.x - bl } else { band.x },
                y: band.y - bt,
                width: (if i + 1 == n_bands {
                    band.x + band.width + br_
                } else {
                    band.x + band.width
                }) - (if i == 0 { band.x - bl } else { band.x }),
                height: band.height + bt + bb,
            };
            // Layer order mirrors the block walk: outer shadows below the
            // background, bg-color, bg-image gradient, inset shadows above
            // the background, border strips on top.
            if let Some(ref list) = shadows {
                for sh in list.iter().rev().filter(|sh| !sh.inset) {
                    for (i, band) in bands.iter().enumerate() {
                        band_items.push(PaintItem::BoxShadow {
                            rect: frag_rect(i, band),
                            color: [sh.color.0, sh.color.1, sh.color.2, sh.color.3],
                            radii: frag_radii(i, band),
                            dx: sh.dx,
                            dy: sh.dy,
                            blur: sh.blur,
                            spread: sh.spread,
                            inset: false,
                        });
                    }
                }
            }
            if let Some(color) = bg {
                let color = [color.0, color.1, color.2, color.3];
                for (i, rect) in bands.iter().enumerate() {
                    let radii = frag_radii(i, rect);
                    if radii.iter().all(|r| *r == radii[0]) {
                        band_items.push(PaintItem::Bg {
                            rect: *rect,
                            color,
                            radius: radii[0].0,
                        });
                    } else {
                        band_items.push(PaintItem::BgCorner {
                            rect: *rect,
                            color,
                            radii,
                        });
                    }
                }
            }
            if let Some(g) = grad {
                // Continuous strip (Blink PaintRectForImageStrip): every
                // fragment samples the gradient defined over the UNION of
                // the bands, clipped to its own band — a to-right gradient
                // never restarts on later lines.
                let ux = bands.iter().map(|r| r.x).fold(f32::INFINITY, f32::min);
                let uy = bands.iter().map(|r| r.y).fold(f32::INFINITY, f32::min);
                let ur = bands
                    .iter()
                    .map(|r| r.x + r.width)
                    .fold(f32::NEG_INFINITY, f32::max);
                let ub = bands
                    .iter()
                    .map(|r| r.y + r.height)
                    .fold(f32::NEG_INFINITY, f32::max);
                if ur > ux && ub > uy {
                    let union = Rect {
                        x: ux,
                        y: uy,
                        width: ur - ux,
                        height: ub - uy,
                    };
                    let stops: Vec<(f32, [u8; 4])> = g
                        .stops
                        .iter()
                        .map(|(p, c)| (*p, [c.0, c.1, c.2, c.3]))
                        .collect();
                    for (i, band) in bands.iter().enumerate() {
                        band_items.push(PaintItem::Clip { rect: *band });
                        band_items.push(PaintItem::BgGradient {
                            rect: union,
                            stops: stops.clone(),
                            css_deg: g.css_deg,
                            radii: frag_radii(i, band),
                        });
                        band_items.push(PaintItem::PopClip);
                    }
                }
            }
            if let Some(ref list) = shadows {
                for sh in list.iter().rev().filter(|sh| sh.inset) {
                    for (i, band) in bands.iter().enumerate() {
                        band_items.push(PaintItem::BoxShadow {
                            rect: frag_rect(i, band),
                            color: [sh.color.0, sh.color.1, sh.color.2, sh.color.3],
                            radii: frag_radii(i, band),
                            dx: sh.dx,
                            dy: sh.dy,
                            blur: sh.blur,
                            spread: sh.spread,
                            inset: true,
                        });
                    }
                }
            }
            if let Some((widths, color)) = border {
                // box-decoration-break: slice — top/bottom edges ride every
                // fragment; left only the first, right only the last. The
                // strips sit OUTSIDE the text bands (Chrome grows the
                // fragment border-box outward), so they never cover glyphs.
                let [t, r, b, l] = widths;
                for (i, band) in bands.iter().enumerate() {
                    let x0 = if i == 0 { band.x - l } else { band.x };
                    let x1 = if i + 1 == bands.len() {
                        band.x + band.width + r
                    } else {
                        band.x + band.width
                    };
                    if t > 0.0 {
                        band_items.push(PaintItem::Bg {
                            rect: Rect {
                                x: x0,
                                y: band.y - t,
                                width: x1 - x0,
                                height: t,
                            },
                            color,
                            radius: 0.0,
                        });
                    }
                    if b > 0.0 {
                        band_items.push(PaintItem::Bg {
                            rect: Rect {
                                x: x0,
                                y: band.y + band.height,
                                width: x1 - x0,
                                height: b,
                            },
                            color,
                            radius: 0.0,
                        });
                    }
                    if i == 0 && l > 0.0 {
                        band_items.push(PaintItem::Bg {
                            rect: Rect {
                                x: band.x - l,
                                y: band.y - t,
                                width: l,
                                height: band.height + t + b,
                            },
                            color,
                            radius: 0.0,
                        });
                    }
                    if i + 1 == bands.len() && r > 0.0 {
                        band_items.push(PaintItem::Bg {
                            rect: Rect {
                                x: band.x + band.width,
                                y: band.y - t,
                                width: r,
                                height: band.height + t + b,
                            },
                            color,
                            radius: 0.0,
                        });
                    }
                }
            }
            if inside {
                band_items.insert(0, PaintItem::SetXfCanvas);
                band_items.push(PaintItem::ClearXf);
            }
            inserts.push((idx, tree.ancestors(*dom).len(), band_items));
        }
        // Later splice points first, deeper element first on ties, so each
        // batch lands under everything recorded after it.
        inserts.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)));
        // By reference: the sticky-span adjustment below re-reads the
        // pre-splice indices and band sizes after this loop.
        for (idx, _, band_items) in &inserts {
            items.splice(*idx..*idx, band_items.iter().cloned());
        }
        // Sticky spans were recorded pre-splice, and the insert indices are
        // pre-splice too: shift each endpoint by every insert landing inside
        // it. A start counts an insert AT the boundary (a band spliced at
        // the sticky node's own first item is its inline background); an
        // end is exclusive, so only strictly-inside inserts count.
        if !sticky_spans.is_empty() {
            for (_, start, end) in sticky_spans.iter_mut() {
                let (s0, e0) = (*start, *end);
                *start = s0
                    + inserts
                        .iter()
                        .map(|(idx, _, band)| usize::from(*idx <= s0) * band.len())
                        .sum::<usize>();
                *end = e0
                    + inserts
                        .iter()
                        .map(|(idx, _, band)| usize::from(*idx < e0) * band.len())
                        .sum::<usize>();
            }
        }
    }
    (
        rects,
        items,
        paint_order,
        local_geom,
        sticky_spans,
        scroller_spans,
    )
}

#[derive(Clone, Copy)]
pub(crate) struct SubtreeCollectEntry {
    pub(crate) in_offset: (f32, f32),
    pub(crate) in_raw_offset: (f32, f32),
    pub(crate) in_xf: [f32; 6],
    pub(crate) loc: (f32, f32),
    pub(crate) size: (f32, f32),
    pub(crate) ul_loc: (f32, f32),
    pub(crate) ul_size: (f32, f32),
    pub(crate) baseline_shift: f32,
    pub(crate) static_pos: Option<(f32, f32)>,
    pub(crate) order_start: u32,
    pub(crate) order_len: u32,
    pub(crate) pending_order_delta: i32,
    pub(crate) pseudo_start: u32,
    pub(crate) pseudo_len: u32,
    pub(crate) pending_pseudo_delta: i32,
    pub(crate) ink_extent: (f32, f32),
    pub(crate) entry_gen: u32,
    /// Cached child stacking classification: `0` = plain, `1` = floated (`z=0`),
    /// `2` = positioned (`z=0`), `3` = special (`z!=0`, table-row-group, or pseudo).
    pub(crate) paint_kind: u8,
}

impl SubtreeCollectEntry {
    pub(crate) const EMPTY: Self = Self {
        in_offset: (0.0, 0.0),
        in_raw_offset: (0.0, 0.0),
        in_xf: [0.0; 6],
        loc: (0.0, 0.0),
        size: (0.0, 0.0),
        ul_loc: (0.0, 0.0),
        ul_size: (0.0, 0.0),
        baseline_shift: 0.0,
        static_pos: None,
        order_start: 0,
        order_len: 0,
        pending_order_delta: 0,
        pseudo_start: 0,
        pseudo_len: 0,
        pending_pseudo_delta: 0,
        ink_extent: (0.0, 0.0),
        entry_gen: 0,
        paint_kind: 3,
    };
}

/// Inline-allocated reverse map value for `kid_to_flattened`: 99%+ of hoisted
/// leaves belong to 1 or 2 flattened wrappers (`<span>`, `<a><span>`), avoiding
/// per-entry heap `Vec` allocations on cold build.
pub(crate) enum FlattenedOwners {
    One(NodeId),
    Two(NodeId, NodeId),
    Many(Vec<NodeId>),
}

impl FlattenedOwners {
    #[inline]
    fn push_unique(&mut self, dom: NodeId) {
        match self {
            FlattenedOwners::One(a) => {
                if *a != dom {
                    *self = FlattenedOwners::Two(*a, dom);
                }
            }
            FlattenedOwners::Two(a, b) => {
                if *a != dom && *b != dom {
                    *self = FlattenedOwners::Many(vec![*a, *b, dom]);
                }
            }
            FlattenedOwners::Many(v) => {
                if !v.contains(&dom) {
                    v.push(dom);
                }
            }
        }
    }

    #[inline]
    fn remove_dom(&mut self, dom: NodeId) -> bool {
        match self {
            FlattenedOwners::One(a) => *a == dom,
            FlattenedOwners::Two(a, b) => {
                if *a == dom {
                    *self = FlattenedOwners::One(*b);
                } else if *b == dom {
                    *self = FlattenedOwners::One(*a);
                }
                false
            }
            FlattenedOwners::Many(v) => {
                v.retain(|&d| d != dom);
                v.is_empty()
            }
        }
    }

    #[inline]
    pub(crate) fn extend_into(&self, out: &mut FxHashSet<NodeId>) {
        match self {
            FlattenedOwners::One(a) => {
                out.insert(*a);
            }
            FlattenedOwners::Two(a, b) => {
                out.insert(*a);
                out.insert(*b);
            }
            FlattenedOwners::Many(v) => {
                out.extend(v.iter().copied());
            }
        }
    }
}

/// Per-Taffy-node geometry collect cache enabling O(dirty) subtree skipping
/// during incremental geometry updates (`PersistentLayoutSession`).
pub(crate) struct SubtreeCollectCache {
    pub(crate) entries: Vec<SubtreeCollectEntry>,
    pub(crate) entry_gen: u32,
    pub(crate) prev_paint_order: Vec<NodeId>,
    pub(crate) prev_pseudo_hits: Vec<PseudoHit>,
    pub(crate) abs_by_node: FxHashMap<diting_taffy::tree::NodeId, Rect>,
    pub(crate) kid_to_flattened: FxHashMap<diting_taffy::tree::NodeId, FlattenedOwners>,
    pub(crate) flattened_kid_bits: Vec<u64>,
    pub(crate) static_pos_bits: Vec<u64>,
    pub(crate) flattened_index_ready: bool,
    pub(crate) scratch_neg: Vec<(i32, usize)>,
    pub(crate) scratch_mid: Vec<(i32, usize)>,
    pub(crate) scratch_pos: Vec<(i32, usize)>,
    pub(crate) scratch_seq: Vec<(i32, SharedPosSlot)>,
    pub(crate) scratch_esc: Vec<SharedZEscape>,
}

impl Default for SubtreeCollectCache {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            entry_gen: 1,
            prev_paint_order: Vec::new(),
            prev_pseudo_hits: Vec::new(),
            abs_by_node: FxHashMap::default(),
            kid_to_flattened: FxHashMap::default(),
            flattened_kid_bits: Vec::new(),
            static_pos_bits: Vec::new(),
            flattened_index_ready: false,
            scratch_neg: Vec::new(),
            scratch_mid: Vec::new(),
            scratch_pos: Vec::new(),
            scratch_seq: Vec::new(),
            scratch_esc: Vec::new(),
        }
    }
}

impl SubtreeCollectCache {
    #[inline]
    pub(crate) fn clear_entries(&mut self) {
        self.entry_gen = self.entry_gen.wrapping_add(1);
        if self.entry_gen == 0 {
            self.entry_gen = 1;
            self.entries.clear();
        }
    }

    #[inline(always)]
    pub(crate) fn get_entry_ref(
        &self,
        id: diting_taffy::tree::NodeId,
    ) -> Option<&SubtreeCollectEntry> {
        let idx = usize::from(id);
        let g = self.entry_gen;
        self.entries.get(idx).filter(|e| e.entry_gen == g)
    }

    #[inline(always)]
    pub(crate) fn put_entry(
        &mut self,
        id: diting_taffy::tree::NodeId,
        mut entry: SubtreeCollectEntry,
    ) {
        let idx = usize::from(id);
        if idx >= (1usize << 28) {
            return;
        }
        if idx >= self.entries.len() {
            self.entries.resize(idx + 1, SubtreeCollectEntry::EMPTY);
        }
        entry.entry_gen = self.entry_gen;
        self.entries[idx] = entry;
    }

    #[inline(always)]
    pub(crate) fn remove_entry(&mut self, id: diting_taffy::tree::NodeId) {
        let idx = usize::from(id);
        if let Some(e) = self.entries.get_mut(idx) {
            e.entry_gen = 0;
        }
    }

    #[cfg(test)]
    pub(crate) fn has_entries(&self) -> bool {
        let g = self.entry_gen;
        self.entries.iter().any(|e| e.entry_gen == g)
    }

    #[inline(always)]
    fn node_bit_index(id: diting_taffy::tree::NodeId) -> Option<usize> {
        let u = usize::from(id);
        let is_word = (u & crate::flow_tree::WORD) != 0;
        let slot = u & !crate::flow_tree::WORD;
        if slot >= (1usize << 27) {
            return None;
        }
        Some((slot << 1) | usize::from(is_word))
    }

    #[inline(always)]
    pub(crate) fn set_node_bit(bits: &mut Vec<u64>, id: diting_taffy::tree::NodeId) {
        let Some(idx) = Self::node_bit_index(id) else {
            return;
        };
        let word = idx >> 6;
        if word >= bits.len() {
            bits.resize(word + 1, 0);
        }
        bits[word] |= 1u64 << (idx & 63);
    }

    #[inline(always)]
    fn clear_node_bit(bits: &mut [u64], id: diting_taffy::tree::NodeId) {
        let Some(idx) = Self::node_bit_index(id) else {
            return;
        };
        let word = idx >> 6;
        if let Some(w) = bits.get_mut(word) {
            *w &= !(1u64 << (idx & 63));
        }
    }

    #[inline(always)]
    pub(crate) fn is_flattened_kid(&self, id: diting_taffy::tree::NodeId) -> bool {
        let Some(idx) = Self::node_bit_index(id) else {
            return self.kid_to_flattened.contains_key(&id);
        };
        self.flattened_kid_bits
            .get(idx >> 6)
            .is_some_and(|&w| (w & (1u64 << (idx & 63))) != 0)
    }

    #[inline(always)]
    pub(crate) fn has_static_pos_node(&self, id: diting_taffy::tree::NodeId) -> bool {
        let Some(idx) = Self::node_bit_index(id) else {
            return true;
        };
        self.static_pos_bits
            .get(idx >> 6)
            .is_some_and(|&w| (w & (1u64 << (idx & 63))) != 0)
    }

    pub(crate) fn clear(&mut self) {
        self.clear_entries();
        self.prev_paint_order.clear();
        self.prev_pseudo_hits.clear();
        self.abs_by_node.clear();
        self.kid_to_flattened.clear();
        self.flattened_kid_bits.clear();
        self.static_pos_bits.clear();
        self.flattened_index_ready = false;
        self.scratch_neg.clear();
        self.scratch_mid.clear();
        self.scratch_pos.clear();
        self.scratch_seq.clear();
        self.scratch_esc.clear();
        if self.scratch_mid.capacity() > 4096 {
            self.scratch_mid.shrink_to(256);
        }
        if self.scratch_seq.capacity() > 1024 {
            self.scratch_seq.shrink_to(64);
        }
        if self.scratch_esc.capacity() > 1024 {
            self.scratch_esc.shrink_to(64);
        }
    }

    pub(crate) fn remove(&mut self, id: diting_taffy::tree::NodeId) {
        self.remove_entry(id);
        self.abs_by_node.remove(&id);
        if self.flattened_index_ready {
            self.kid_to_flattened.remove(&id);
            Self::clear_node_bit(&mut self.flattened_kid_bits, id);
        }
    }

    pub(crate) fn unregister_flattened(
        &mut self,
        dom: NodeId,
        kids: &[diting_taffy::tree::NodeId],
    ) {
        if !self.flattened_index_ready {
            return;
        }
        for k in kids {
            if let Some(owners) = self.kid_to_flattened.get_mut(k)
                && owners.remove_dom(dom)
            {
                self.kid_to_flattened.remove(k);
                Self::clear_node_bit(&mut self.flattened_kid_bits, *k);
            }
        }
    }

    pub(crate) fn register_flattened(&mut self, dom: NodeId, kids: &[diting_taffy::tree::NodeId]) {
        if !self.flattened_index_ready {
            return;
        }
        for &k in kids {
            self.kid_to_flattened
                .entry(k)
                .and_modify(|e| e.push_unique(dom))
                .or_insert(FlattenedOwners::One(dom));
            Self::set_node_bit(&mut self.flattened_kid_bits, k);
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct SharedZEscape {
    pub(crate) z: i32,
    pub(crate) child: diting_taffy::tree::NodeId,
    pub(crate) offset: (f32, f32),
    pub(crate) raw_offset: (f32, f32),
    pub(crate) xf: Xf,
    pub(crate) order_delta: i32,
    pub(crate) pseudo_delta: i32,
}

#[derive(Clone, Copy)]
pub(crate) enum SharedPosSlot {
    Own(usize),
    Up(SharedZEscape),
}

#[derive(Clone, Copy)]
pub(crate) struct SharedGeomCtx<'a> {
    pub(crate) dom_view: &'a diting_dom::DomReadView<'a>,
    pub(crate) taffy_tree: &'a TaffyTree<TextLeaf>,
    pub(crate) node_map: &'a FxHashMap<diting_taffy::tree::NodeId, NodeId>,
    pub(crate) styles: &'a SharedStyleMap,
    pub(crate) static_pos: &'a FxHashMap<NodeId, (f32, f32)>,
    pub(crate) has_static_pos_bits: bool,
    pub(crate) baseline_shifts: &'a FxHashMap<diting_taffy::tree::NodeId, f32>,
    pub(crate) viewport_width: f32,
    pub(crate) compute_ink: bool,
    pub(crate) has_any_table: bool,
    pub(crate) record_abs_by_node: bool,
    pub(crate) dirty_taffy: Option<&'a FxHashSet<diting_taffy::tree::NodeId>>,
    pub(crate) dirty_paint_dom: &'a FxHashSet<NodeId>,
}

pub(crate) struct SharedGeomOut<'a> {
    pub(crate) rects: &'a mut FxHashMap<NodeId, Rect>,
    pub(crate) local_geom: &'a mut FxHashMap<NodeId, (Rect, [f32; 6])>,
    pub(crate) paint_order: &'a mut Vec<NodeId>,
    pub(crate) pseudo_hits: &'a mut Vec<PseudoHit>,
    pub(crate) dirty_visual_rects: &'a mut Vec<Rect>,
    pub(crate) text_ink_extent: (f32, f32),
    pub(crate) cache: &'a mut SubtreeCollectCache,
    pub(crate) touched_abs_nodes: Option<&'a mut Vec<diting_taffy::tree::NodeId>>,
}

#[cfg(test)]
mod paint_recollect_tests {
    use super::layout_collect;
    use crate::PaintItem;
    use crate::diting_fonts::font_book;
    use crate::layout_solve::layout_solve;
    use diting_css::Length;
    use diting_dom::tree_sink::parse_html;

    /// A paint-only edit (z-index, border-radius) keeps the cached solve and
    /// must still show up in the next collect. The solve key strips those
    /// fields; the collect reads them off the current cascade.
    #[test]
    fn cached_solve_recollects_z_order_and_corner_radii() {
        let html = r#"<html><body style="margin:0">
            <div id="a" style="position:relative;z-index:1;width:80px;height:40px;background:#f00"></div>
            <div id="b" style="position:relative;width:80px;height:40px;background:#00f"></div>
        </body></html>"#;
        let tree = parse_html(html);
        let a = tree.query_selector("#a").unwrap().unwrap();
        let b = tree.query_selector("#b").unwrap().unwrap();
        let mut styles = crate::compute_styles(&tree, &[], (1280.0, 720.0));
        let fonts = font_book();
        let solved = layout_solve(&tree, &styles, &fonts, 400.0, 300.0, None, None);
        let (_, items0, order0, _, _, _) = layout_collect(&tree, &styles, &fonts, &solved, 400.0);
        let pos = |order: &[diting_dom::tree::NodeId]| {
            (
                order.iter().position(|id| *id == a),
                order.iter().position(|id| *id == b),
            )
        };
        let (pa, pb) = pos(&order0);
        assert!(
            pa.unwrap() > pb.unwrap(),
            "z-index 1 paints after its sibling: {pa:?} {pb:?} {order0:?}"
        );
        assert!(
            red_radius(&items0) < 1.0,
            "no radius on the first collect: {}",
            red_radius(&items0)
        );

        let mut before = styles.get(&a).unwrap().clone();
        {
            let style = styles.get_mut(&a).unwrap();
            style.z_index = Some(-1);
            let px = Length::Px(12.0);
            style.corner_radii = Some([(px, px); 4]);
        }
        let mut after = styles.get(&a).unwrap().clone();
        before.strip_paint_for_solve_eq();
        after.strip_paint_for_solve_eq();
        assert_eq!(
            before, after,
            "z-index and radius stay out of the solve key"
        );

        let (_, items1, order1, _, _, _) = layout_collect(&tree, &styles, &fonts, &solved, 400.0);
        let (pa, pb) = pos(&order1);
        assert!(
            pa.unwrap() < pb.unwrap(),
            "negative z paints first on the recollect: {pa:?} {pb:?} {order1:?}"
        );
        let radius = red_radius(&items1);
        assert!(
            (radius - 12.0).abs() < 0.51,
            "corner radius comes from the new style, not the cached solve: {radius}"
        );
    }

    fn red_radius(items: &[PaintItem]) -> f32 {
        items
            .iter()
            .find_map(|item| match item {
                PaintItem::BgCorner { color, radii, .. }
                    if color[0] == 255 && color[1] == 0 && color[2] == 0 =>
                {
                    Some(radii[0].0)
                }
                PaintItem::Bg { color, radius, .. }
                    if color[0] == 255 && color[1] == 0 && color[2] == 0 =>
                {
                    Some(*radius)
                }
                _ => None,
            })
            .unwrap_or(0.0)
    }

    #[test]
    fn native_calc_widths_and_geometry_collect_without_ink_match_full_geometry() {
        let html = r#"<!DOCTYPE html><html><body style="margin:0">
            <div style="display:flex; width:400px;">
                <div id="c1" style="box-sizing:border-box; width:calc(50% - 10px); padding:12px;">Card One</div>
                <div id="c2" style="box-sizing:content-box; width:calc(50% - 20px); padding:10px; border:2px solid black;">Card Two</div>
            </div>
            <div style="width:300px;">
                <div id="p1" style="box-sizing:content-box; width:50%; padding:10px;">Pct Content Box</div>
            </div>
        </body></html>"#;
        let tree = parse_html(html);
        let (rules, _kf) = diting_css::parse_stylesheet_timed(
            "",
            (800.0, 600.0),
            diting_css::CssMediaType::Screen,
        );
        let styles = crate::compute_styles(&tree, &rules, (800.0, 600.0));
        let fonts = font_book();
        let solved = layout_solve(&tree, &styles, &fonts, 800.0, 600.0, None, None);

        let (rects_ink, order_ink, local_ink, ink) =
            super::layout_collect_geometry_opts(&tree, &styles, &fonts, &solved, 800.0, true);
        let (rects_no_ink, order_no_ink, local_no_ink, no_ink) =
            super::layout_collect_geometry_opts(&tree, &styles, &fonts, &solved, 800.0, false);

        assert_eq!(rects_ink, rects_no_ink);
        assert_eq!(order_ink, order_no_ink);
        assert_eq!(local_ink, local_no_ink);
        assert!(ink.0 > 0.0 && ink.1 > 0.0);
        assert_eq!(no_ink, (0.0, 0.0));

        let c1 = tree.get_element_by_id("c1").unwrap();
        let c2 = tree.get_element_by_id("c2").unwrap();
        let p1 = tree.get_element_by_id("p1").unwrap();
        // c1: border-box calc(50% of 400 - 10) = 190px
        assert!(
            (rects_ink[&c1].width - 190.0).abs() < 1.0,
            "c1={:?}",
            rects_ink[&c1]
        );
        // c2: content-box calc(50% of 400 - 20) + 20 pad + 4 border = 204px
        assert!(
            (rects_ink[&c2].width - 204.0).abs() < 1.0,
            "c2={:?}",
            rects_ink[&c2]
        );
        // p1: content-box 50% of 300 + 20 pad = 170px
        assert!(
            (rects_ink[&p1].width - 170.0).abs() < 1.0,
            "p1={:?}",
            rects_ink[&p1]
        );
    }
}
