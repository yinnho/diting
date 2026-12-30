//! The paint-collection walk of `layout_collect_with_images`: the `Xf`
//! affine type, z-escape records, the list-marker emitter and the recursive
//! `collect` pre-order walk. This module names the style, paint, and text
//! helpers the walk reads. Its child passes name what they take from here.

use std::collections::HashMap;

use diting_css::{PositionMode, WhiteSpace};
use diting_dom::tree::{DomTree, NodeId};
use rustc_hash::FxHashMap;

use crate::Rect;
use crate::flow_tree::FlowTree as TaffyTree;
use crate::image::DecodedImage;
use crate::layout_collect::{SharedGeomCtx, SharedGeomOut, SharedZEscape, SubtreeCollectEntry};
use crate::layout_solve::map_rect_arr;
use crate::paint_items::{PaintItem, TextGradient};
use crate::pseudo::pseudo_leaf_style;
use crate::solve_fixup::StyleLookup;
use crate::sticky::{PseudoHit, StickySpan, establishes_stacking_context};
use crate::text::FontBook;
use crate::text_run::{TextLeaf, clamp_corner_radii};
use crate::text_src;

mod box_paint;
mod element_box;
mod text_run;
use element_box::{
    BoxState, band_children, element_box, f32_pair_eq, is_positioned_style, is_table_row_group,
    opt_f32_pair_eq, pseudo_leaf_style_shared, resolve_t_len, shared_style, xf_arr_eq,
};
use text_run::paint_text_run;

// Accumulate locations down the taffy tree: child location already
// includes the parent's border+padding offset, so a plain sum is the
// absolute border-box origin (same accumulation blitz-paint performs).
// The same pre-order walk emits paint items: an element's Bg when its
// box is recorded, a run's Text at its leaf — document order, parents
// before children.
/// Resolved 2D affine threaded down the collect walk (animation batch B,
/// widened in the affine batch): x' = a·x + c·y + e, y' = b·x + d·y + f,
/// CSS matrix convention. Identity unless some ancestor declared a
/// transform with a part beyond translate — pure translates fold into
/// `offset` and never appear here, so untouched trees take the exact
/// pre-batch path. Diagonal maps pre-bake into item fields at collect
/// time; a non-diagonal map (rotate/skew) flips descendants into the
/// SetXf/ClearXf local-coordinate paint path.
#[derive(Clone, Copy)]
pub(crate) struct Xf {
    pub(crate) a: f32,
    pub(crate) b: f32,
    pub(crate) c: f32,
    pub(crate) d: f32,
    pub(crate) e: f32,
    pub(crate) f: f32,
}

impl Xf {
    pub(crate) const IDENTITY: Xf = Xf {
        a: 1.0,
        b: 0.0,
        c: 0.0,
        d: 1.0,
        e: 0.0,
        f: 0.0,
    };

    /// Whether the linear part is diagonal (translate/scale lineage
    /// only) — the collect walk pre-bakes geometry on that path.
    pub(crate) fn is_diagonal(&self) -> bool {
        self.b == 0.0 && self.c == 0.0
    }

    /// Compose two maps, `m` outer and `n` inner (matrix product m·n).
    pub(crate) fn compose(m: Xf, n: Xf) -> Xf {
        Xf {
            a: m.a * n.a + m.c * n.b,
            b: m.b * n.a + m.d * n.b,
            c: m.a * n.c + m.c * n.d,
            d: m.b * n.c + m.d * n.d,
            e: m.a * n.e + m.c * n.f + m.e,
            f: m.b * n.e + m.d * n.f + m.f,
        }
    }

    /// Map a rect: the diagonal fast path keeps the historical two-corner
    /// normalize (negative scales mirror); anything else maps all four
    /// corners and unions them — Chrome's gBCR bounding-box behavior
    /// under rotation.
    pub(crate) fn map_rect(&self, r: Rect) -> Rect {
        map_rect_arr(self.to_array(), r)
    }

    pub(crate) fn to_array(self) -> [f32; 6] {
        [self.a, self.b, self.c, self.d, self.e, self.f]
    }
}

/// A positioned z>0 child deferred past a non-context parent: emitted
/// at the nearest stacking-context ancestor instead (cross-parent z,
/// the narrow slice). Carries the deferring frame's walk env — geometry
/// is recursion-order-free, so the subtree paints pixel-identical at
/// its z slot; only the sequence in the flat item list moves. Lives
/// beside `Xf` because that map type is fn-scoped.
pub(crate) struct ZEscape {
    z: i32,
    child: diting_taffy::tree::NodeId,
    offset: (f32, f32),
    raw_offset: (f32, f32),
    xf: Xf,
    alpha: f32,
    gradient: Option<(TextGradient, [f32; 6])>,
}

/// Multiply a straight-alpha color's alpha channel (animation batch A):
/// the paint pipeline is straight-alpha source-over throughout, so
/// folding element opacity into item colors composites the subtree.
pub(crate) fn with_alpha(c: [u8; 4], a: f32) -> [u8; 4] {
    if a >= 1.0 {
        c
    } else {
        [c[0], c[1], c[2], (c[3] as f32 * a).round() as u8]
    }
}

/// The walk's read-only inputs, shared by every frame of the recursion.
pub(crate) struct Ctx<'a, S: StyleLookup> {
    pub(crate) tree: &'a DomTree,
    pub(crate) dom_view: &'a diting_dom::DomReadView<'a>,
    pub(crate) taffy_tree: &'a TaffyTree<TextLeaf>,
    pub(crate) node_map: &'a FxHashMap<diting_taffy::tree::NodeId, NodeId>,
    pub(crate) styles: &'a S,
    pub(crate) fonts: &'a FontBook,
    pub(crate) images: &'a HashMap<NodeId, DecodedImage>,
    pub(crate) static_pos: &'a FxHashMap<NodeId, (f32, f32)>,
    pub(crate) baseline_shifts: &'a FxHashMap<diting_taffy::tree::NodeId, f32>,
    pub(crate) collapsed_edges: &'a FxHashMap<NodeId, [bool; 4]>,
    pub(crate) viewport_width: f32,
    pub(crate) viewport_height: f32,
    pub(crate) collect_paint: bool,
    pub(crate) compute_ink: bool,
    pub(crate) record_abs_by_node: bool,
}

impl<S: StyleLookup> Clone for Ctx<'_, S> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<S: StyleLookup> Copy for Ctx<'_, S> {}

/// What the walk accumulates (geometry maps, paint items, spans).
pub(crate) struct Out<'a> {
    pub(crate) rects: &'a mut HashMap<NodeId, Rect>,
    pub(crate) local_geom: &'a mut HashMap<NodeId, (Rect, [f32; 6])>,
    pub(crate) abs_by_node: &'a mut HashMap<diting_taffy::tree::NodeId, Rect>,
    pub(crate) local_by_node: &'a mut HashMap<diting_taffy::tree::NodeId, (Rect, [f32; 6])>,
    pub(crate) node_first_item: &'a mut HashMap<diting_taffy::tree::NodeId, usize>,
    pub(crate) sticky_spans: &'a mut Vec<StickySpan>,
    pub(crate) scroller_spans: &'a mut Vec<StickySpan>,
    pub(crate) items: &'a mut Vec<PaintItem>,
    pub(crate) paint_order: &'a mut Vec<NodeId>,
    pub(crate) pseudo_hits: &'a mut Vec<PseudoHit>,
    pub(crate) text_ink_extent: (f32, f32),
}

const MAX_COLLECT_DEPTH: usize = 128;

#[allow(clippy::too_many_arguments)]
pub(crate) fn collect<S: StyleLookup>(
    cx: &Ctx<'_, S>,
    out: &mut Out,
    escaped: &mut Vec<ZEscape>,
    node: diting_taffy::tree::NodeId,
    offset: (f32, f32),
    raw_offset: (f32, f32),
    xf: Xf,
    alpha: f32,
    text_gradient: Option<&(TextGradient, [f32; 6])>,
) {
    collect_depth(
        cx,
        out,
        escaped,
        node,
        offset,
        raw_offset,
        xf,
        alpha,
        text_gradient,
        0,
    );
}

#[allow(clippy::too_many_arguments)]
fn collect_depth<S: StyleLookup>(
    cx: &Ctx<'_, S>,
    out: &mut Out,
    escaped: &mut Vec<ZEscape>,
    node: diting_taffy::tree::NodeId,
    offset: (f32, f32),
    raw_offset: (f32, f32),
    xf: Xf,
    alpha: f32,
    text_gradient: Option<&(TextGradient, [f32; 6])>,
    depth: usize,
) {
    if depth >= MAX_COLLECT_DEPTH {
        return;
    }
    let Ctx {
        taffy_tree,
        node_map,
        styles,
        baseline_shifts,
        ..
    } = *cx;
    let Ok(layout) = taffy_tree.layout(node) else {
        return;
    };
    let item0 = out.items.len();
    // background-clip: text (gradient-text batch): inherited from the
    // nearest boxed clip:text ancestor, shadowed locally so a nested
    // clip:text element replaces it for its own subtree only — siblings
    // never see each other's gradient.
    let mut text_gradient = text_gradient.cloned();
    // Hit testing (obscura #738): record this element's slot in the flat
    // paint sequence as the walk reaches it. Because `collect` pushes a
    // node's own items before recursing and sorts children into the
    // z-index bands below, the resulting vector IS the paint order —
    // descendants after ancestors, hoisted z>0 siblings after the flow.
    // Text leaves and the synthetic ICB root never enter `node_map`, so
    // only boxed elements land here.
    if let Some(dom_id) = node_map.get(&node) {
        out.paint_order.push(*dom_id);
    }
    // transform: keep both the translate `(t_tx, t_ty)` and linear part
    // `t_lin` in the element's affine (`own: Xf`), leaving `offset` and
    // `local_geom` strictly pre-transform (so CSSOM `HTMLImageElement.x/y`
    // and `offsetLeft/Top` ignore ancestor translates while `rects` and
    // paint still apply the full composed transform).
    let mut offset = offset;
    let mut raw_offset = raw_offset;
    let ul = taffy_tree.unrounded_layout(node);
    let mut t_lin = (1.0f32, 0.0f32, 0.0f32, 1.0f32);
    let mut t_tr = (0.0f32, 0.0f32);
    if let Some(dom_id) = node_map.get(&node)
        && let Some(t) = styles
            .get_style(dom_id)
            .and_then(|s| s.effective_transform())
    {
        let resolve = |l: diting_css::Length, basis: f32| match l {
            diting_css::Length::Px(v) => v,
            diting_css::Length::Percent(p) => p / 100.0 * basis,
            diting_css::Length::Calc { percent, px } => percent / 100.0 * basis + px,
            diting_css::Length::Auto
            | diting_css::Length::MinContent
            | diting_css::Length::MaxContent
            | diting_css::Length::FitContent => 0.0,
        };
        t_tr = (
            resolve(t.tx, layout.size.width),
            resolve(t.ty, layout.size.height),
        );
        t_lin = (t.a, t.b, t.c, t.d);
    }
    // opacity (animation batch A): non-inherited, multiplies down the
    // subtree — a faded parent fades everything inside it, matching
    // Chrome's group compositing for fades.
    let alpha = if cx.collect_paint {
        alpha
            * node_map
                .get(&node)
                .and_then(|d| styles.get_style(d))
                .and_then(|s| s.opacity)
                .unwrap_or(1.0)
    } else {
        1.0
    };
    // Baseline alignment (blitz#750 family): run items drop onto their
    // line's baseline. Folded into the offset like the translate above,
    // so the item's rect, paint and whole subtree move together.
    if let Some(dy) = baseline_shifts.get(&node) {
        offset.1 += dy;
        raw_offset.1 += dy;
    }
    // Strut descent (replaced inline atoms): the taffy leaf is taller
    // than the element box by the strut's descent so the line box spans
    // it; every recorded box (rect/local/abs — gBCR, paint, hit test)
    // reports the element box.
    let strut_pad = match taffy_tree.get_node_context(node) {
        Some(TextLeaf::Replaced { strut_descent }) => *strut_descent,
        _ => 0.0,
    };
    let mut abs = (offset.0 + layout.location.x, offset.1 + layout.location.y);
    let mut raw_abs = (raw_offset.0 + ul.location.x, raw_offset.1 + ul.location.y);
    // Static-position override (the harvest pass): a both-auto axis of a
    // reparented/flex/grid out-of-flow box takes its harvested offset
    // relative to its containing block (`offset`), and ALL descendants
    // inherit that shifted origin together.
    if let Some(dom_id) = node_map.get(&node)
        && let Some((sx, sy)) = cx.static_pos.get(dom_id)
    {
        let s = styles.get_style(dom_id);
        if s.is_none_or(|s| s.left.is_none() && s.right.is_none()) {
            abs.0 = offset.0 + *sx;
            raw_abs.0 = raw_offset.0 + *sx;
        }
        if s.is_none_or(|s| s.top.is_none() && s.bottom.is_none()) {
            abs.1 = offset.1 + *sy;
            raw_abs.1 = raw_offset.1 + *sy;
        }
    }
    // The map handed to descendants (animation batch B): upgraded below
    // once this element's own box is final, since the scale part pivots
    // on the box center.
    let mut child_xf = xf;
    // Every visited node's absolute border box — the union pass after
    // the walk rebuilds rects for flattened inline wrappers from kids.
    // The local-space twin (affine residuals batch ②) records the
    // PRE-map box plus the incoming map: the inline-band pass splits
    // text runs into line bands where the wrap width still means what
    // the paint item's `wrap_at` means, then maps each band.
    if cx.collect_paint {
        out.local_by_node.insert(
            node,
            (
                Rect {
                    x: abs.0,
                    y: abs.1,
                    width: layout.size.width,
                    height: layout.size.height - strut_pad,
                },
                xf.to_array(),
            ),
        );
    }
    if cx.record_abs_by_node {
        let h_raw = match taffy_tree.get_node_context(node) {
            Some(TextLeaf::EmptyInline { content_h, .. })
                if baseline_shifts.contains_key(&node) =>
            {
                *content_h
            }
            _ => ul.size.height - strut_pad,
        };
        out.abs_by_node.insert(
            node,
            xf.map_rect(Rect {
                x: raw_abs.0,
                y: raw_abs.1,
                width: ul.size.width,
                height: h_raw,
            }),
        );
    }
    let mut clips = false;
    let mut xf_bracket = false;
    let mut blend_bracket = false;
    // Sticky v2: while `clips` is true and the used overflow is
    // scrollable (anything but `clip` — `hidden` IS a scroll container
    // per css-overflow), this element is a scroll container. Its subtree
    // items form a span recorded AFTER the Clip push (the clip rect
    // itself must not translate when the subtree is scrolled) and closed
    // BEFORE the PopClip push.
    let mut scroll_span: Option<(NodeId, usize)> = None;
    if let Some(dom_id) = node_map.get(&node) {
        let state = element_box(
            cx,
            out,
            dom_id,
            node,
            layout,
            abs,
            raw_abs,
            alpha,
            strut_pad,
            t_lin,
            t_tr,
            xf,
            BoxState {
                clips,
                xf_bracket,
                blend_bracket,
                scroll_span,
                child_xf,
                text_gradient,
            },
        );
        BoxState {
            clips,
            xf_bracket,
            blend_bracket,
            scroll_span,
            child_xf,
            text_gradient,
        } = state;
    } else if let Some(&TextLeaf::Pseudo { host, before }) = taffy_tree.get_node_context(node) {
        // A generated-content pseudo box (`::before` / `::after`): the leaf has
        // no DOM id, its ComputedStyle rides the HOST's styles entry. Record
        // its hit-test box in both geometry-only and paint passes, and claim
        // its own decoration layers (background, gradient, shadows, border)
        // when painting.
        if let Some(ps) = pseudo_leaf_style(taffy_tree, styles, node) {
            let raw_rect = Rect {
                x: raw_abs.0,
                y: raw_abs.1,
                width: ul.size.width,
                height: ul.size.height,
            };
            let mut p_xf = xf;
            if let Some(t) = ps.effective_transform() {
                let res_t = |l: diting_css::Length, basis: f32| match l {
                    diting_css::Length::Px(v) => v,
                    diting_css::Length::Percent(p) => p / 100.0 * basis,
                    diting_css::Length::Calc { percent, px } => percent / 100.0 * basis + px,
                    _ => 0.0,
                };
                let tx = res_t(t.tx, raw_rect.width);
                let ty = res_t(t.ty, raw_rect.height);
                let (rcx, rcy) = (
                    raw_rect.x + raw_rect.width / 2.0,
                    raw_rect.y + raw_rect.height / 2.0,
                );
                let own = Xf {
                    a: t.a,
                    b: t.b,
                    c: t.c,
                    d: t.d,
                    e: rcx - (t.a * rcx + t.c * rcy) + tx,
                    f: rcy - (t.b * rcx + t.d * rcy) + ty,
                };
                p_xf = Xf::compose(xf, own);
            }
            out.pseudo_hits.push(PseudoHit {
                host,
                before,
                rect: p_xf.map_rect(raw_rect),
                paint_rank: out.paint_order.len(),
            });
            if cx.collect_paint {
                let alpha = alpha * ps.opacity.unwrap_or(1.0);
                let rect = Rect {
                    x: abs.0,
                    y: abs.1,
                    width: layout.size.width,
                    height: layout.size.height,
                };
                // Same prebake split as the element path: geometry maps
                // through the accumulated affine when diagonal, stays in
                // local coordinates under a SetXf bracket.
                let prebake = xf.is_diagonal();
                let bg_rect = if prebake { xf.map_rect(rect) } else { rect };
                let res = |l: &diting_css::Length, basis: f32| match l {
                    diting_css::Length::Px(v) => *v,
                    diting_css::Length::Percent(p) => p * basis / 100.0,
                    diting_css::Length::Calc { percent, .. } => percent * basis / 100.0,
                    diting_css::Length::Auto
                    | diting_css::Length::MinContent
                    | diting_css::Length::MaxContent
                    | diting_css::Length::FitContent => 0.0,
                };
                let radii: [(f32, f32); 4] = ps
                    .corner_radii
                    .as_ref()
                    .map(|corners| {
                        let rs = std::array::from_fn(|i| {
                            if prebake {
                                (
                                    res(&corners[i].0, rect.width) * xf.a,
                                    res(&corners[i].1, rect.height) * xf.d,
                                )
                            } else {
                                (
                                    res(&corners[i].0, rect.width),
                                    res(&corners[i].1, rect.height),
                                )
                            }
                        });
                        clamp_corner_radii(rs, bg_rect.width, bg_rect.height)
                    })
                    .unwrap_or([(0.0, 0.0); 4]);
                box_paint::paint_box_surface(
                    out,
                    Some(ps),
                    ps.background_color,
                    alpha,
                    bg_rect,
                    xf,
                    radii,
                    rect,
                    None,
                );
                box_paint::paint_border_style(out, ps, alpha, bg_rect, xf, prebake, radii, None);
            }
        }
    }
    if cx.collect_paint {
        // background-clip: text attach: only while this leaf still paints
        // in the captured space (transform mismatch → solid), this leaf's
        // inherited opacity folded into the stops.
        let text_gradient_fill = text_gradient
            .as_ref()
            .filter(|(_, at)| *at == xf.to_array())
            .map(|(g, _)| TextGradient {
                area: g.area,
                stops: g
                    .stops
                    .iter()
                    .map(|(p, c)| (*p, with_alpha(*c, alpha)))
                    .collect(),
                css_deg: g.css_deg,
                clone_per_line: g.clone_per_line,
                clone_lines: g.clone_lines.clone(),
            });
        // Inherited text-shadow layers with this element's opacity folded
        // into each color (the item colors carry alpha, shadows ride along).
        // Text leaves sit outside `node_map` — walk up to the nearest boxed
        // ancestor, whose style already carries the inherited layer list.
        let mut shadow_dom = node_map.get(&node).copied();
        let mut shadow_up = taffy_tree.parent(node);
        while shadow_dom.is_none() {
            match shadow_up {
                Some(p) => {
                    shadow_dom = node_map.get(&p).copied();
                    shadow_up = taffy_tree.parent(p);
                }
                None => break,
            }
        }
        let run_text_shadow = shadow_dom
            .and_then(|dom_id| styles.get_style(&dom_id))
            .and_then(|s| s.text_shadow.as_deref())
            .map(|layers| {
                layers
                    .iter()
                    .copied()
                    .map(|mut sh| {
                        let c = with_alpha([sh.color.0, sh.color.1, sh.color.2, sh.color.3], alpha);
                        sh.color = diting_css::Color(c[0], c[1], c[2], c[3]);
                        sh
                    })
                    .collect()
            });
        let text_origin = raw_abs;
        paint_text_run(
            cx,
            out,
            node,
            text_origin,
            alpha,
            xf,
            &run_text_shadow,
            &text_gradient_fill,
        );
        if let Some(TextLeaf::Word {
            text,
            font_size,
            bold,
            color,
            line_height,
            decorations,
            mono,
            han,
            ..
        }) = taffy_tree.get_node_context(node)
        {
            // A word leaf paints at its own box — the enclosing flex row
            // already did the line breaking (leaf-level wrap). Single-token
            // text can never break, so wrap_at just equals the leaf width.
            // Same diagonal/non-diagonal split as the Run leaf above.
            if xf.is_diagonal() {
                out.items.push(PaintItem::Text {
                    text: text.clone(),
                    font_size: font_size * xf.d,
                    bold: *bold,
                    color: with_alpha(*color, alpha),
                    line_height: line_height * xf.d,
                    x: text_origin.0 * xf.a + xf.e,
                    y: text_origin.1 * xf.d + xf.f,
                    wrap_at: layout.size.width * xf.a,
                    gradient: text_gradient_fill.clone(),
                    decorations: *decorations,
                    mono: *mono,
                    word_spacing: 0.0,
                    truncate_at: None,
                    tokens: None,
                    ws: WhiteSpace::Normal,
                    text_shadow: run_text_shadow.clone(),
                    // Word leaves are pre-uppercased at build time.
                    small_caps: false,
                    han: *han,
                    last_line_align: None,
                    src: text_src::lookup(node),
                });
            } else {
                out.items.push(PaintItem::Text {
                    text: text.clone(),
                    font_size: *font_size,
                    bold: *bold,
                    color: with_alpha(*color, alpha),
                    line_height: *line_height,
                    x: text_origin.0,
                    y: text_origin.1,
                    wrap_at: layout.size.width,
                    gradient: text_gradient_fill.clone(),
                    decorations: *decorations,
                    mono: *mono,
                    word_spacing: 0.0,
                    truncate_at: None,
                    tokens: None,
                    ws: WhiteSpace::Normal,
                    text_shadow: run_text_shadow.clone(),
                    // Word leaves are pre-uppercased at build time.
                    small_caps: false,
                    han: *han,
                    last_line_align: None,
                    src: text_src::lookup(node),
                });
            }
        }
        // Inline background bands (blitz#340 family) splice at the first
        // paint item of the band owner's content — record this node's first
        // item index while the walk is here. +1 past a SetXf pushed at
        // item0, so splices land inside the bracket (and are skipped there
        // — see the splice site).
        let rec = item0 + usize::from(xf_bracket);
        if out.items.len() > rec {
            out.node_first_item.entry(node).or_insert(rec);
        }
    } else if cx.compute_ink {
        // Geometry-only collect: fold bare-text ink extent directly without
        // cloning strings, shaping tokens, or allocating PaintItem::Text.
        let fold_ink = |out_ink: &mut (f32, f32), text: &str, fs: f32, lh: f32, wrap: f32| {
            let mapped = if xf.is_diagonal() {
                let wrap_at = if wrap.is_finite() {
                    (wrap * xf.a).max(1.0)
                } else {
                    f32::INFINITY
                };
                let est = crate::paint::est_width(text, fs * xf.d);
                let lines = (est / wrap_at).ceil().max(1.0);
                Rect {
                    x: abs.0 * xf.a + xf.e,
                    y: abs.1 * xf.d + xf.f,
                    width: est.min(wrap_at),
                    height: lines * (lh * xf.d),
                }
            } else {
                let wrap_at = wrap.max(1.0);
                let est = crate::paint::est_width(text, fs);
                let lines = (est / wrap_at).ceil().max(1.0);
                xf.map_rect(Rect {
                    x: abs.0,
                    y: abs.1,
                    width: est.min(wrap_at),
                    height: lines * lh,
                })
            };
            out_ink.0 = out_ink.0.max(mapped.x + mapped.width);
            out_ink.1 = out_ink.1.max(mapped.y + mapped.height);
        };
        match taffy_tree.get_node_context(node) {
            Some(TextLeaf::Run {
                text,
                font_size,
                line_height,
                ws,
                ..
            }) => {
                let wrap = if ws.no_soft_wrap() {
                    f32::INFINITY
                } else {
                    taffy_tree
                        .parent(node)
                        .and_then(|p| taffy_tree.layout(p).ok())
                        .map(|l| l.content_box_width())
                        .unwrap_or(cx.viewport_width)
                };
                fold_ink(
                    &mut out.text_ink_extent,
                    text,
                    *font_size,
                    *line_height,
                    wrap,
                );
            }
            Some(TextLeaf::Word {
                text,
                font_size,
                line_height,
                ..
            }) => {
                fold_ink(
                    &mut out.text_ink_extent,
                    text,
                    *font_size,
                    *line_height,
                    layout.size.width,
                );
            }
            _ => {}
        }
    }
    // Stacking order (batch 6a, float level in 8f), the blitz-dom
    // damage.rs model per parent: children with z-index ≠ 0 that are
    // positioned hoist out of document order into the negative band
    // (painted first, sorted by z ascending) and the positive band
    // (last, ascending); the rest paint between them in a stable sort
    // by paint level — in-flow (static) 0 first, floats 1 (CSS 2.1
    // App. E step 5: a float paints above the in-flow blocks and text
    // of its own band), positioned z-auto 2 above. Same-z ties keep
    // tree order; text leaves are always in-flow.
    let children = taffy_tree.children_slice(node);
    if !children.is_empty() {
        // Cross-parent z (the narrow slice): a positioned z>0 child of a
        // NON-stacking-context parent must hoist past it — in Chrome,
        // A{relative}>B{absolute z:5} out-paints A's later sibling
        // C{relative z:1}. This frame is a BARRIER when it consumes such
        // children locally: a stacking context, a clipper (a hoisted range
        // would tear its Clip/PopClip pair), or a sticky subtree (its
        // shift span must stay contiguous). Every bracket producer implies
        // a barrier condition — xf_bracket needs a transform, clips needs
        // clips_descendants — so a hoisted subtree can never land inside
        // someone else's brackets. Negative z stays per-parent: the linear
        // walk cannot emit before this node's own background, and a neg-z
        // child already paints above it today (pre-existing inaccuracy,
        // out of this slice). The synthetic ICB is not in node_map →
        // always a barrier.
        // Row-group wrappers hoisted into a z band by their member rows
        // (look-through below) carry positioned subtrees without being
        // stacking contexts themselves — they must stop escapes at the
        // band slot, or their recursion would append back into the
        // consuming barrier's `below` after it drained.
        let self_is_group = node_map.get(&node).is_some_and(|d| {
            cx.dom_view
                .get(*d)
                .and_then(|n| n.as_element())
                .is_some_and(|e| {
                    let l = e.local.as_str();
                    l.eq_ignore_ascii_case("thead")
                        || l.eq_ignore_ascii_case("tbody")
                        || l.eq_ignore_ascii_case("tfoot")
                })
        });
        let barrier = self_is_group
            || match node_map.get(&node).and_then(|d| styles.get_style(d)) {
                None => true,
                Some(s) => {
                    establishes_stacking_context(s)
                        || s.clips_descendants()
                        || s.position == Some(PositionMode::Sticky)
                }
            };
        let mut neg: Vec<(i32, usize)> = Vec::new();
        let mut mid: Vec<(i32, usize)> = Vec::with_capacity(children.len());
        let mut pos: Vec<(i32, usize)> = Vec::new();
        // z>0 children this non-barrier frame defers up to the barrier.
        let mut pending: Vec<ZEscape> = Vec::new();
        band_children(
            cx,
            children,
            abs,
            raw_abs,
            alpha,
            barrier,
            child_xf,
            &text_gradient,
            &mut neg,
            &mut mid,
            &mut pos,
            &mut pending,
        );
        if neg.len() > 1 {
            neg.sort_by_key(|(z, _)| *z);
        }
        if mid.len() > 1 && mid.iter().any(|(lvl, _)| *lvl != mid[0].0) {
            mid.sort_by_key(|(lvl, _)| *lvl);
        }
        if pos.len() > 1 {
            pos.sort_by_key(|(z, _)| *z);
        }
        // Emission, neg → mid → pos as before. `below` catches escapes
        // bubbled up from non-context mid children — neg/pos children carry
        // z≠0, are themselves contexts, and consume locally, so only the
        // mid band can hand escapes up.
        let mut below: Vec<ZEscape> = Vec::new();
        macro_rules! emit {
            ($n:expr, $o:expr, $ro:expr, $x:expr, $a:expr, $g:expr) => {
                collect_depth(cx, out, &mut below, $n, $o, $ro, $x, $a, $g, depth + 1)
            };
        }
        for (_, i) in neg {
            emit!(
                children[i],
                abs,
                raw_abs,
                child_xf,
                alpha,
                text_gradient.as_ref()
            );
        }
        for (_, i) in mid {
            emit!(
                children[i],
                abs,
                raw_abs,
                child_xf,
                alpha,
                text_gradient.as_ref()
            );
        }
        // Positive band: own z>0 children merged with the bubbled escapes,
        // stable-sorted by z — own children precede escapes on equal z
        // (direct children ahead of hoisted descendants). ONLY a barrier
        // may consume escapes here; a non-barrier frame hands `below` up
        // untouched with its own pending, or a nephew would settle at this
        // frame's level instead of the real stacking context.
        if !pos.is_empty() || (barrier && !below.is_empty()) {
            enum PosSlot {
                Own(usize),
                Up(ZEscape),
            }
            let mut seq: Vec<(i32, PosSlot)> =
                pos.into_iter().map(|(z, i)| (z, PosSlot::Own(i))).collect();
            if barrier {
                seq.extend(below.drain(..).map(|e| (e.z, PosSlot::Up(e))));
            }
            if seq.len() > 1 {
                seq.sort_by_key(|(z, _)| *z);
            }
            for (_, slot) in seq {
                match slot {
                    PosSlot::Own(i) => {
                        emit!(
                            children[i],
                            abs,
                            raw_abs,
                            child_xf,
                            alpha,
                            text_gradient.as_ref()
                        )
                    }
                    PosSlot::Up(e) => emit!(
                        e.child,
                        e.offset,
                        e.raw_offset,
                        e.xf,
                        e.alpha,
                        e.gradient.as_ref()
                    ),
                }
            }
        }
        if barrier {
            // Pos-band emission targets are all contexts, so `below` is
            // empty again here — asserted rather than assumed.
            debug_assert!(below.is_empty());
        } else {
            // Hand the deferred band to the parent frame's walk: own
            // pending children first, then bubbled nephews, matching the
            // own-before-escapes tie rule above.
            escaped.append(&mut pending);
            escaped.append(&mut below);
        }
    }
    if cx.collect_paint {
        // Sticky v2: the scroller's span closes before the PopClip — the
        // closing bracket itself must not translate. Same span shape as the
        // sticky spans above, consumed by the same apply_sticky_to_items.
        if let Some((sid, s0)) = scroll_span {
            out.scroller_spans.push((sid, s0, out.items.len()));
        }
        if clips {
            out.items.push(PaintItem::PopClip);
        }
        if xf_bracket {
            out.items.push(PaintItem::ClearXf);
        }
        // #222: the blend bracket closes OUTSIDE the xf bracket — the
        // transform composes the group's content first, then the whole
        // group blends (CSS order: transform is part of the element's
        // rendering that mix-blend-mode composites).
        if blend_bracket {
            out.items.push(PaintItem::BlendEnd);
        }
        // Sticky spans (root-scroller v1): a sticky subtree's items are a
        // contiguous run — the walk emits the node's own band, then its
        // children (z-sorted), then the closing brackets — so the span is
        // exactly [item0, len) recorded here, pre-splice. Item0 was
        // captured at entry, before this node pushed anything.
        if let Some(dom_id) = node_map.get(&node)
            && styles
                .get_style(dom_id)
                .is_some_and(|s| s.position == Some(PositionMode::Sticky))
        {
            out.sticky_spans.push((*dom_id, item0, out.items.len()));
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn collect_geometry_shared(
    cx: &SharedGeomCtx<'_>,
    out: &mut SharedGeomOut<'_>,
    escaped: &mut Vec<SharedZEscape>,
    node: diting_taffy::tree::NodeId,
    offset: (f32, f32),
    raw_offset: (f32, f32),
    xf: Xf,
    in_order_delta: i32,
    in_pseudo_delta: i32,
    depth: usize,
) {
    if depth >= MAX_COLLECT_DEPTH {
        return;
    }
    let Ok(layout) = cx.taffy_tree.layout(node) else {
        return;
    };
    let ul = cx.taffy_tree.unrounded_layout(node);
    let xf_arr = xf.to_array();
    let (loc, size) = (
        (layout.location.x, layout.location.y),
        (layout.size.width, layout.size.height),
    );
    let (ul_loc, ul_size) = (
        (ul.location.x, ul.location.y),
        (ul.size.width, ul.size.height),
    );

    let dy = if cx.baseline_shifts.is_empty() {
        0.0
    } else {
        cx.baseline_shifts.get(&node).copied().unwrap_or(0.0)
    };
    let mut dom_opt_cache: Option<Option<NodeId>> = None;
    let spos = if cx.static_pos.is_empty() {
        None
    } else {
        let d = cx.node_map.get(&node).copied();
        dom_opt_cache = Some(d);
        d.and_then(|id| cx.static_pos.get(&id).copied())
    };

    if let Some(dirty_set) = cx.dirty_taffy
        && !dirty_set.contains(&node)
        && let Some(e) = out.cache.entries.get_mut(&node)
        && e.can_skip
        && e.baseline_shift.to_bits() == dy.to_bits()
        && opt_f32_pair_eq(e.static_pos, spos)
        && f32_pair_eq(e.in_offset, offset)
        && f32_pair_eq(e.in_raw_offset, raw_offset)
        && xf_arr_eq(e.in_xf, xf_arr)
        && f32_pair_eq(e.loc, loc)
        && f32_pair_eq(e.size, size)
        && f32_pair_eq(e.ul_loc, ul_loc)
        && f32_pair_eq(e.ul_size, ul_size)
    {
        let prev_order_start = (e.order_start as isize + in_order_delta as isize) as usize;
        let order_len = e.order_len as usize;
        let new_order_start = out.paint_order.len();
        out.paint_order.extend_from_slice(
            &out.cache.prev_paint_order[prev_order_start..prev_order_start + order_len],
        );
        let new_pseudo_start = out.pseudo_hits.len();
        let pseudo_len = e.pseudo_len as usize;
        if pseudo_len > 0 {
            let prev_pseudo_start = (e.pseudo_start as isize + in_pseudo_delta as isize) as usize;
            let rank_shift = new_order_start as isize - prev_order_start as isize;
            out.pseudo_hits.reserve(pseudo_len);
            for h in &out.cache.prev_pseudo_hits[prev_pseudo_start..prev_pseudo_start + pseudo_len]
            {
                out.pseudo_hits.push(PseudoHit {
                    host: h.host,
                    before: h.before,
                    rect: h.rect,
                    paint_rank: (h.paint_rank as isize + rank_shift) as usize,
                });
            }
        }
        let old_stored_order = e.order_start as i32;
        e.order_start = new_order_start as u32;
        e.pending_order_delta += new_order_start as i32 - old_stored_order;
        let old_stored_pseudo = e.pseudo_start as i32;
        e.pseudo_start = new_pseudo_start as u32;
        e.pending_pseudo_delta += new_pseudo_start as i32 - old_stored_pseudo;
        out.text_ink_extent.0 = out.text_ink_extent.0.max(e.ink_extent.0);
        out.text_ink_extent.1 = out.text_ink_extent.1.max(e.ink_extent.1);
        return;
    }

    let dom_opt = dom_opt_cache.unwrap_or_else(|| cx.node_map.get(&node).copied());
    let (child_order_delta, child_pseudo_delta) = match out.cache.entries.get(&node) {
        Some(prev_e) => (
            in_order_delta + prev_e.pending_order_delta,
            in_pseudo_delta + prev_e.pending_pseudo_delta,
        ),
        None => (in_order_delta, in_pseudo_delta),
    };

    let (order_start, esc_start, pseudo_start) =
        (out.paint_order.len(), escaped.len(), out.pseudo_hits.len());
    let saved_ink = out.text_ink_extent;
    out.text_ink_extent = (0.0, 0.0);

    if let Some(dom_id) = dom_opt {
        out.paint_order.push(dom_id);
    }

    let (mut cur_offset, mut cur_raw_offset) = (offset, raw_offset);
    let (mut t_lin, mut t_tr) = ((1.0f32, 0.0f32, 0.0f32, 1.0f32), (0.0f32, 0.0f32));
    let dom_style = dom_opt.and_then(|d| shared_style(cx.styles, &d));
    let node_ctx = cx.taffy_tree.get_node_context(node);
    if let Some(t) = dom_style.and_then(|s| s.effective_transform()) {
        t_tr = (resolve_t_len(t.tx, size.0), resolve_t_len(t.ty, size.1));
        t_lin = (t.a, t.b, t.c, t.d);
    }
    if dy != 0.0 {
        cur_offset.1 += dy;
        cur_raw_offset.1 += dy;
    }
    let strut_pad = match node_ctx {
        Some(TextLeaf::Replaced { strut_descent }) => *strut_descent,
        _ => 0.0,
    };
    let mut abs = (cur_offset.0 + loc.0, cur_offset.1 + loc.1);
    let mut raw_abs = (cur_raw_offset.0 + ul_loc.0, cur_raw_offset.1 + ul_loc.1);
    if let Some((sx, sy)) = spos {
        if dom_style.is_none_or(|s| s.left.is_none() && s.right.is_none()) {
            abs.0 = cur_offset.0 + sx;
            raw_abs.0 = cur_raw_offset.0 + sx;
        }
        if dom_style.is_none_or(|s| s.top.is_none() && s.bottom.is_none()) {
            abs.1 = cur_offset.1 + sy;
            raw_abs.1 = cur_raw_offset.1 + sy;
        }
    }

    let mut child_xf = xf;
    if cx.record_abs_by_node && out.cache.kid_to_flattened.contains_key(&node) {
        let h_raw = match node_ctx {
            Some(TextLeaf::EmptyInline { content_h, .. })
                if !cx.baseline_shifts.is_empty() && cx.baseline_shifts.contains_key(&node) =>
            {
                *content_h
            }
            _ => ul_size.1 - strut_pad,
        };
        let mapped_abs = xf.map_rect(Rect {
            x: raw_abs.0,
            y: raw_abs.1,
            width: ul_size.0,
            height: h_raw,
        });
        out.cache.abs_by_node.insert(node, mapped_abs);
        if let Some(ref mut touched) = out.touched_abs_nodes {
            touched.push(node);
        }
    }

    if let Some(dom_id) = dom_opt {
        let rect = Rect {
            x: abs.0,
            y: abs.1,
            width: size.0,
            height: size.1 - strut_pad,
        };
        if t_lin != (1.0f32, 0.0, 0.0, 1.0) || t_tr != (0.0f32, 0.0) {
            let origin = |l: diting_css::Length, basis: f32| match l {
                diting_css::Length::Px(v) => v,
                diting_css::Length::Percent(p) => p / 100.0 * basis,
                diting_css::Length::Calc { percent, .. } => percent / 100.0 * basis,
                _ => 0.0,
            };
            let (ox, oy) = match dom_style.and_then(|s| s.transform_origin) {
                Some((lx, ly, _)) => (origin(lx, rect.width), origin(ly, rect.height)),
                None => (rect.width / 2.0, rect.height / 2.0),
            };
            let (rcx, rcy) = (rect.x + ox, rect.y + oy);
            child_xf = Xf::compose(
                xf,
                Xf {
                    a: t_lin.0,
                    b: t_lin.1,
                    c: t_lin.2,
                    d: t_lin.3,
                    e: rcx - (t_lin.0 * rcx + t_lin.2 * rcy) + t_tr.0,
                    f: rcy - (t_lin.1 * rcx + t_lin.3 * rcy) + t_tr.1,
                },
            );
        }
        let raw_rect = Rect {
            x: raw_abs.0,
            y: raw_abs.1,
            width: ul_size.0,
            height: ul_size.1 - strut_pad,
        };
        let mapped = child_xf.map_rect(raw_rect);
        let prev = out.rects.insert(dom_id, mapped);
        if prev != Some(mapped)
            || (!cx.dirty_paint_dom.is_empty() && cx.dirty_paint_dom.contains(&dom_id))
        {
            if let Some(old_r) = prev
                && old_r != mapped
                && (old_r.width > 0.0 || old_r.height > 0.0)
            {
                out.dirty_visual_rects.push(old_r);
            }
            if mapped.width > 0.0 || mapped.height > 0.0 {
                out.dirty_visual_rects.push(mapped);
            }
        }
        out.local_geom
            .insert(dom_id, (raw_rect, child_xf.to_array()));
    } else if let Some(&TextLeaf::Pseudo { host, before }) = node_ctx
        && let Some(ps) = pseudo_leaf_style_shared(cx.taffy_tree, cx.styles, node)
    {
        let raw_rect = Rect {
            x: raw_abs.0,
            y: raw_abs.1,
            width: ul_size.0,
            height: ul_size.1,
        };
        let mut p_xf = xf;
        if let Some(t) = ps.effective_transform() {
            let (tx, ty) = (
                resolve_t_len(t.tx, raw_rect.width),
                resolve_t_len(t.ty, raw_rect.height),
            );
            let (rcx, rcy) = (
                raw_rect.x + raw_rect.width / 2.0,
                raw_rect.y + raw_rect.height / 2.0,
            );
            p_xf = Xf::compose(
                xf,
                Xf {
                    a: t.a,
                    b: t.b,
                    c: t.c,
                    d: t.d,
                    e: rcx - (t.a * rcx + t.c * rcy) + tx,
                    f: rcy - (t.b * rcx + t.d * rcy) + ty,
                },
            );
        }
        let mapped = p_xf.map_rect(raw_rect);
        if !cx.dirty_paint_dom.is_empty()
            && cx.dirty_paint_dom.contains(&host)
            && (mapped.width > 0.0 || mapped.height > 0.0)
        {
            out.dirty_visual_rects.push(mapped);
        }
        out.pseudo_hits.push(PseudoHit {
            host,
            before,
            rect: mapped,
            paint_rank: out.paint_order.len(),
        });
    }

    if cx.compute_ink {
        let fold_ink = |out_ink: &mut (f32, f32), text: &str, fs: f32, lh: f32, wrap: f32| {
            let mapped = if xf.is_diagonal() {
                let wrap_at = if wrap.is_finite() {
                    (wrap * xf.a).max(1.0)
                } else {
                    f32::INFINITY
                };
                let est = crate::paint::est_width(text, fs * xf.d);
                let lines = (est / wrap_at).ceil().max(1.0);
                Rect {
                    x: abs.0 * xf.a + xf.e,
                    y: abs.1 * xf.d + xf.f,
                    width: est.min(wrap_at),
                    height: lines * (lh * xf.d),
                }
            } else {
                let wrap_at = wrap.max(1.0);
                let est = crate::paint::est_width(text, fs);
                let lines = (est / wrap_at).ceil().max(1.0);
                xf.map_rect(Rect {
                    x: abs.0,
                    y: abs.1,
                    width: est.min(wrap_at),
                    height: lines * lh,
                })
            };
            out_ink.0 = out_ink.0.max(mapped.x + mapped.width);
            out_ink.1 = out_ink.1.max(mapped.y + mapped.height);
        };
        match node_ctx {
            Some(TextLeaf::Run {
                text,
                font_size,
                line_height,
                ws,
                ..
            }) => {
                let wrap = if ws.no_soft_wrap() {
                    f32::INFINITY
                } else {
                    cx.taffy_tree
                        .parent(node)
                        .and_then(|p| cx.taffy_tree.layout(p).ok())
                        .map(|l| l.content_box_width())
                        .unwrap_or(cx.viewport_width)
                };
                fold_ink(
                    &mut out.text_ink_extent,
                    text,
                    *font_size,
                    *line_height,
                    wrap,
                );
            }
            Some(TextLeaf::Word {
                text,
                font_size,
                line_height,
                ..
            }) => {
                fold_ink(
                    &mut out.text_ink_extent,
                    text,
                    *font_size,
                    *line_height,
                    size.0,
                );
            }
            _ => {}
        }
    }

    let children = cx.taffy_tree.children_slice(node);
    if !children.is_empty() {
        let barrier = match dom_style {
            None => true,
            Some(s) => {
                establishes_stacking_context(s)
                    || s.clips_descendants()
                    || s.position == Some(PositionMode::Sticky)
            }
        } || dom_opt.is_some_and(|d| is_table_row_group(cx.dom_view, d));
        // Fast path: scan for non-zero z-index, table-row-group, or out-of-order
        // paint levels (plain=0, floated=1, z=0 positioned=2). Monotonic z=0
        // lists (e.g. `li { position: relative }`) and single-child barriers
        // visit in document order with zero Vec allocations.
        let mut first_special: Option<(usize, u8)> = None;
        if !(children.len() == 1 && barrier) {
            let mut max_lvl = 0u8;
            for (i, &child) in children.iter().enumerate() {
                if cx.taffy_tree.is_word(child) {
                    if max_lvl > 0 {
                        first_special = Some((i, max_lvl));
                        break;
                    }
                    continue;
                }
                let child_dom = cx.node_map.get(&child).copied();
                let child_style = match child_dom {
                    Some(d) => shared_style(cx.styles, &d),
                    None => pseudo_leaf_style_shared(cx.taffy_tree, cx.styles, child),
                };
                if child_dom.is_some_and(|d| is_table_row_group(cx.dom_view, d)) {
                    first_special = Some((i, max_lvl));
                    break;
                }
                let positioned = child_style.is_some_and(is_positioned_style);
                if positioned && child_style.and_then(|s| s.z_index).unwrap_or(0) != 0 {
                    first_special = Some((i, max_lvl));
                    break;
                }
                let lvl = if positioned {
                    2
                } else if child_style.is_some_and(|s| s.float_side.is_some()) {
                    1
                } else {
                    0
                };
                if lvl < max_lvl {
                    first_special = Some((i, max_lvl));
                    break;
                }
                max_lvl = lvl;
            }
        }
        let visit_child = |out: &mut SharedGeomOut<'_>, esc: &mut Vec<SharedZEscape>, ch| {
            collect_geometry_shared(
                cx,
                out,
                esc,
                ch,
                abs,
                raw_abs,
                child_xf,
                child_order_delta,
                child_pseudo_delta,
                depth + 1,
            );
        };
        let visit_esc =
            |out: &mut SharedGeomOut<'_>, esc: &mut Vec<SharedZEscape>, e: SharedZEscape| {
                collect_geometry_shared(
                    cx,
                    out,
                    esc,
                    e.child,
                    e.offset,
                    e.raw_offset,
                    e.xf,
                    e.order_delta,
                    e.pseudo_delta,
                    depth + 1,
                );
            };
        if let Some((split_at, prev_max)) = first_special {
            let (mut pos, mut neg) = (Vec::new(), Vec::new());
            let (mut pending, mut below) = (Vec::new(), Vec::new());
            let mut mid: Vec<(i32, usize)> = Vec::with_capacity(children.len());
            let scan_from = if prev_max == 0 {
                mid.extend((0..split_at).map(|i| (0, i)));
                split_at
            } else {
                0
            };
            for (i, &child) in children.iter().enumerate().skip(scan_from) {
                let child_dom = cx.node_map.get(&child).copied();
                let child_style = child_dom
                    .and_then(|d| shared_style(cx.styles, &d))
                    .or_else(|| pseudo_leaf_style_shared(cx.taffy_tree, cx.styles, child));
                let mut positioned = child_style.is_some_and(is_positioned_style);
                let mut member_z_override: Option<i32> = None;
                if !positioned && child_dom.is_some_and(|d| is_table_row_group(cx.dom_view, d)) {
                    let (mut any_pos, mut max_z, mut min_z) = (false, 0i32, 0i32);
                    for &m in cx.taffy_tree.children_slice(child) {
                        if let Some(s) =
                            cx.node_map.get(&m).and_then(|d| shared_style(cx.styles, d))
                            && is_positioned_style(s)
                        {
                            any_pos = true;
                            let mz = s.z_index.unwrap_or(0);
                            max_z = max_z.max(mz);
                            min_z = min_z.min(mz);
                        }
                    }
                    if any_pos {
                        positioned = true;
                        member_z_override = (max_z > 0)
                            .then_some(max_z)
                            .or((min_z < 0).then_some(min_z));
                    }
                }
                let floated = child_style.is_some_and(|s| s.float_side.is_some());
                let z = member_z_override
                    .unwrap_or_else(|| child_style.and_then(|s| s.z_index).unwrap_or(0));
                if z != 0 && positioned {
                    if z < 0 {
                        neg.push((z, i));
                    } else if barrier {
                        pos.push((z, i));
                    } else {
                        pending.push(SharedZEscape {
                            z,
                            child,
                            offset: abs,
                            raw_offset: raw_abs,
                            xf: child_xf,
                            order_delta: child_order_delta,
                            pseudo_delta: child_pseudo_delta,
                        });
                    }
                } else {
                    mid.push((
                        if positioned {
                            2
                        } else if floated {
                            1
                        } else {
                            0
                        },
                        i,
                    ));
                }
            }
            if neg.len() > 1 {
                neg.sort_by_key(|(z, _)| *z);
            }
            if mid.len() > 1 && mid.iter().any(|(lvl, _)| *lvl != mid[0].0) {
                mid.sort_by_key(|(lvl, _)| *lvl);
            }
            if pos.len() > 1 {
                pos.sort_by_key(|(z, _)| *z);
            }
            for (_, i) in neg.into_iter().chain(mid) {
                visit_child(out, &mut below, children[i]);
            }
            if !pos.is_empty() || (barrier && !below.is_empty()) {
                enum PosSlot {
                    Own(usize),
                    Up(SharedZEscape),
                }
                let mut seq: Vec<(i32, PosSlot)> =
                    Vec::with_capacity(pos.len() + if barrier { below.len() } else { 0 });
                seq.extend(pos.into_iter().map(|(z, i)| (z, PosSlot::Own(i))));
                if barrier {
                    seq.extend(below.drain(..).map(|e| (e.z, PosSlot::Up(e))));
                }
                if seq.len() > 1 {
                    seq.sort_by_key(|(z, _)| *z);
                }
                for (_, slot) in seq {
                    match slot {
                        PosSlot::Own(i) => visit_child(out, &mut below, children[i]),
                        PosSlot::Up(e) => visit_esc(out, &mut below, e),
                    }
                }
            }
            if !barrier {
                escaped.append(&mut pending);
                escaped.append(&mut below);
            }
        } else if !barrier {
            for &child in children {
                visit_child(out, escaped, child);
            }
        } else {
            let mut below: Vec<SharedZEscape> = Vec::new();
            for &child in children {
                visit_child(out, &mut below, child);
            }
            if !below.is_empty() {
                let mut esc_items = std::mem::take(&mut below);
                if esc_items.len() > 1 {
                    esc_items.sort_by_key(|e| e.z);
                }
                for e in esc_items {
                    visit_esc(out, &mut below, e);
                }
            }
        }
    }

    let subtree_ink = out.text_ink_extent;
    out.text_ink_extent = (
        saved_ink.0.max(subtree_ink.0),
        saved_ink.1.max(subtree_ink.1),
    );
    let can_skip = escaped.len() == esc_start;
    if can_skip {
        out.cache.entries.insert(
            node,
            SubtreeCollectEntry {
                in_offset: offset,
                in_raw_offset: raw_offset,
                in_xf: xf_arr,
                loc,
                size,
                ul_loc,
                ul_size,
                baseline_shift: dy,
                static_pos: spos,
                order_start: order_start as u32,
                order_len: (out.paint_order.len() - order_start) as u32,
                pending_order_delta: 0,
                pseudo_start: pseudo_start as u32,
                pseudo_len: (out.pseudo_hits.len() - pseudo_start) as u32,
                pending_pseudo_delta: 0,
                ink_extent: subtree_ink,
                can_skip: true,
            },
        );
    } else {
        out.cache.entries.remove(&node);
    }
}
