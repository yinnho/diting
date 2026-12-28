//! svg rendering v1 (AginxOS svg zoom batch).
//!
//! The engine had zero svg code — an inline `<svg>` leaked its children as
//! flow text (the shapes were never pixels; layout probes reporting
//! "component boxes" were the only testimony). This module compiles the svg
//! subtree at collect time into a flat op list in viewBox user units, and
//! paints it into the element's replaced box at paint time. Element box size
//! comes from CSS/attributes like any replaced leaf; the viewBox→box mapping
//! IS the zoom semantics the device report asked for (pinch-zoom = scale the
//! element, the diagram scales with it).
//!
//! v1 scope (the archify artifact shape): rect / circle / ellipse / line /
//! polyline / polygon / path (M L Q C H V Z; A degrades to a line) / text /
//! g transforms (translate scale rotate matrix, flattened at compile) /
//! marker-end + marker-start triangles / presentation attributes with the
//! spec's own-CSS > own-attr > inherited priority / CSS `fill`/`stroke`
//! through the normal cascade (var() included) / stroke-dasharray /
//! viewBox xMidYMid meet. Hard edges, no antialiasing — same stance as the
//! rest of the raster painter. Out of scope: gradients, patterns, clipPath,
//! masks, filters, nested viewBox, tspan positioning, fill-rule distinction
//! (everything is even-odd).

use std::collections::HashMap;

use diting_css::{Color, ComputedStyle, Display, SvgPaint};
use diting_dom::tree::{DomTree, NodeId};

use super::paint::Canvas;
use super::{FontBook, Rect};

// The path-measure family (批240: getTotalLength/getPointAtLength, split from
// this file so it rides back under the layering audit's god-file ratchet cap
// — the text/wrap.rs precedent) lives in `svg/measure.rs`. The path-data
// lexer moved along with it; `parse_path` here consumes it through the
// re-export below.
mod fast_geom;
mod geom;
mod measure;
mod raster;

pub use diting_imgcodec::parse_view_box;
pub(crate) use diting_imgcodec::{SvgAttrLen, parse_svg_attr_len};
pub use fast_geom::{SvgDescendantGeoms, compute_svg_descendant_geoms};
pub use geom::point_near_polylines;
pub use measure::{PathMeasure, build_path_measure};
use raster::{fill_even_odd, polyline_length, stroke_polyline};

/// A compiled svg: the viewBox (None = user units map 1:1 from the element
/// box origin) plus the flattened op list in user units. Group transforms
/// are already baked into every coordinate at compile time, so paint is a
/// pure affine map away.
pub type SvgStrokePaths = HashMap<NodeId, (Vec<Vec<(f32, f32)>>, f32)>;

#[derive(Debug, Clone)]
pub struct SvgRender {
    pub view_box: Option<(f32, f32, f32, f32)>,
    pub user_scale: f32,
    pub ops: Vec<SvgOp>,
    pub node_boxes: Vec<(NodeId, [f32; 4])>,
    pub node_local: HashMap<NodeId, ([f32; 4], [f32; 6])>,
    pub stroke_paths: SvgStrokePaths,
    /// Precomputed structural content hash over `ops`, `view_box`, and
    /// `user_scale` (`0` = uncomputed, populated once in `compile_svg_with_fonts`).
    pub content_hash: u64,
}

impl Default for SvgRender {
    fn default() -> Self {
        Self {
            view_box: None,
            user_scale: 1.0,
            ops: Vec::new(),
            node_boxes: Vec::new(),
            node_local: HashMap::new(),
            stroke_paths: HashMap::new(),
            content_hash: 0,
        }
    }
}

/// One paint op, self-contained. Geometry is in viewBox user units with all
/// ancestor transforms pre-applied; colors are fully resolved (currentColor
/// folded against the element's computed `color`).
#[derive(Debug, Clone)]
pub enum SvgOp {
    /// Even-odd fill over one or more subpaths (the fill-rule distinction
    /// is out of scope; simple shapes agree under both rules).
    Fill {
        polys: Vec<Vec<(f32, f32)>>,
        color: [u8; 4],
    },
    /// Polyline stroke; `closed` adds the closing segment.
    Stroke {
        poly: Vec<(f32, f32)>,
        closed: bool,
        width: f32,
        dash: Option<Vec<f32>>,
        /// Dash phase start in the same user units as `dash`. None = 0.
        dash_offset: Option<f32>,
        color: [u8; 4],
    },
    Text {
        content: String,
        /// Baseline origin (svg `y` IS the baseline).
        x: f32,
        y: f32,
        anchor: TextAnchor,
        font_size: f32,
        bold: bool,
        color: [u8; 4],
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextAnchor {
    Start,
    Middle,
    End,
}

/// Elements that carry shapes but never paint themselves (their children are
/// defs/references or metadata). Anything NOT in this list and not a shape
/// recurses like `<g>`.
fn is_non_visual(tag: &str) -> bool {
    matches!(
        tag,
        "title"
            | "desc"
            | "style"
            | "script"
            | "metadata"
            | "defs"
            | "symbol"
            | "clipPath"
            | "mask"
            | "pattern"
            | "linearGradient"
            | "radialGradient"
            | "filter"
            | "marker"
            | "animate"
            | "animateTransform"
    )
}

// ---------------------------------------------------------------------------
// Compile: DOM subtree → op list
// ---------------------------------------------------------------------------

/// Compile the subtree of an `<svg>` element into renderable ops.
pub fn compile_svg(
    tree: &DomTree,
    styles: &HashMap<NodeId, ComputedStyle>,
    root: NodeId,
) -> SvgRender {
    let fonts = crate::diting_fonts::font_book();
    compile_svg_with_fonts(
        tree,
        styles,
        &fonts,
        root,
        1.0,
        (300.0, 150.0),
        (1280.0, 720.0),
    )
}

/// Compile `<svg>` with explicit `FontBook`, `user_scale` (zoom × outer
/// diagonal transform when `viewBox` is absent), unzoomed viewport extent
/// `(vp_w, vp_h)` for `%` SVG lengths, and document viewport `(doc_vw, doc_vh)`
/// for `vw`/`vh` CSS units. Also computes per-node bounding boxes in SVG user
/// units for `getBoundingClientRect` / `Range.getClientRects`.
pub fn compile_svg_with_fonts(
    tree: &DomTree,
    styles: &HashMap<NodeId, ComputedStyle>,
    fonts: &FontBook,
    root: NodeId,
    user_scale: f32,
    viewport_size: (f32, f32),
    doc_viewport: (f32, f32),
) -> SvgRender {
    let view_box = tree
        .with_node(root, |n| n.get_attribute("viewBox").map(str::to_string))
        .flatten()
        .and_then(|v| parse_view_box(&v));
    let mut markers = HashMap::new();
    collect_markers(tree, styles, root, &mut markers, 0);
    let mut out = SvgRender {
        view_box,
        user_scale: if user_scale.is_finite() && user_scale > 0.0 {
            user_scale
        } else {
            1.0
        },
        ops: Vec::new(),
        node_boxes: Vec::new(),
        node_local: HashMap::new(),
        stroke_paths: HashMap::new(),
        content_hash: 0,
    };
    let root_cs = styles.get(&root);
    let root_z = root_cs
        .map(|s| s.zoom_accum)
        .filter(|z| z.is_finite() && *z > 0.0)
        .unwrap_or(1.0);
    let root_fs = root_cs
        .and_then(|s| s.font_size)
        .map(|fs| fs / root_z)
        .unwrap_or(16.0);
    let extent = view_box.map(|(_, _, w, h)| (w, h)).unwrap_or(viewport_size);
    let ctx = Ctx {
        m: IDENTITY,
        fill: None,
        stroke: None,
        stroke_w: None,
        dash: None,
        view_box_extent: Some(extent),
        doc_vp: doc_viewport,
        font_size: root_fs,
        bold: root_cs
            .and_then(|s| s.font_weight)
            .is_some_and(|w| w >= 600),
        opacity: 1.0,
        color: geom::resolve_svg_ancestor_color(tree, styles, root),
    };
    let mut budget = WalkBudget::new();
    walk(
        tree,
        styles,
        fonts,
        root,
        root,
        ctx,
        &markers,
        &mut out.ops,
        &mut out.node_boxes,
        &mut out.node_local,
        &mut out.stroke_paths,
        &mut budget,
        0,
    );
    out.content_hash = crate::paint::tile_cache::compute_svg_content_hash(&out);
    out
}

/// Inherited-and-transform context for the compile walk.
#[derive(Clone)]
struct Ctx {
    /// Accumulated affine [a b c d e f]: p' = (a·x + c·y + e, b·x + d·y + f).
    m: [f32; 6],
    fill: Option<SvgPaint>,
    stroke: Option<SvgPaint>,
    stroke_w: Option<f32>,
    dash: Option<Vec<f32>>,
    /// viewBox (w, h) in user units — percentage CSS transforms resolve
    /// against it (the svg referencing model's only size truth).
    view_box_extent: Option<(f32, f32)>,
    /// Document layout viewport `(vw, vh)` for CSS viewport-percentage units (`vw`/`vh`).
    doc_vp: (f32, f32),
    font_size: f32,
    bold: bool,
    /// Accumulated group `opacity` (ancestor product). SVG composites a
    /// group's opacity as a unit; multiplying per element is the flat
    /// approximation — identical whenever one factor covers the subtree,
    /// which is how authored artifacts and dimming viewers use it.
    opacity: f32,
    /// Inherited CSS/SVG `color` for `currentColor` resolution.
    color: Color,
}

const IDENTITY: [f32; 6] = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];

fn apply(m: &[f32; 6], p: (f32, f32)) -> (f32, f32) {
    (
        m[0] * p.0 + m[2] * p.1 + m[4],
        m[1] * p.0 + m[3] * p.1 + m[5],
    )
}

/// Compose parent ∘ child (child's transform applies first).
fn mul(m: &[f32; 6], n: &[f32; 6]) -> [f32; 6] {
    [
        m[0] * n[0] + m[2] * n[1],
        m[1] * n[0] + m[3] * n[1],
        m[0] * n[2] + m[2] * n[3],
        m[1] * n[2] + m[3] * n[3],
        m[0] * n[4] + m[2] * n[5] + m[4],
        m[1] * n[4] + m[3] * n[5] + m[5],
    ]
}

/// Uniform scale factor of a transform (stroke widths and font sizes ride it).
fn scale_of(m: &[f32; 6]) -> f32 {
    let k = ((m[0] * m[3] - m[1] * m[2]).abs()).sqrt();
    if k.is_finite() { k } else { 1.0 }
}

fn attr_f(tree: &DomTree, id: NodeId, name: &str) -> Option<f32> {
    let raw = tree
        .with_node(id, |n| n.get_attribute(name).map(str::to_string))
        .flatten()?;
    num(&raw)
}

/// SVG lengths: bare numbers and `px` (other units fall back to the number —
/// good enough for the artifacts that actually carry units).
fn num(v: &str) -> Option<f32> {
    let v = geom::strip_single_px_suffix(v.trim()).trim();
    v.parse::<f32>().ok().filter(|n| n.is_finite())
}

/// Attr paint: `none` = transparent, `currentColor` symbolic, else a color.
pub(super) fn attr_paint(v: &str) -> Option<SvgPaint> {
    let v = v.trim();
    if v.eq_ignore_ascii_case("none") {
        return Some(SvgPaint::Color(Color(0, 0, 0, 0)));
    }
    if v.eq_ignore_ascii_case("currentColor") {
        return Some(SvgPaint::CurrentColor);
    }
    diting_css::parse_color(v).map(SvgPaint::Color)
}

pub(super) fn rgba(p: SvgPaint, cs_color: Option<Color>) -> [u8; 4] {
    let c = match p {
        SvgPaint::Color(c) => c,
        SvgPaint::CurrentColor => cs_color.unwrap_or(Color(0, 0, 0, 255)),
    };
    [c.0, c.1, c.2, c.3]
}

const MAX_SVG_DEPTH: usize = 64;
const MAX_SVG_VISITS: usize = 65_536;
const MAX_SVG_OPS: usize = 65_536;

struct WalkBudget {
    remaining_visits: usize,
    active_use_targets: Vec<NodeId>,
}

impl WalkBudget {
    fn new() -> Self {
        Self {
            remaining_visits: MAX_SVG_VISITS,
            active_use_targets: Vec::new(),
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn walk(
    tree: &DomTree,
    styles: &HashMap<NodeId, ComputedStyle>,
    fonts: &FontBook,
    root: NodeId,
    id: NodeId,
    ctx: Ctx,
    markers: &HashMap<String, MarkerDef>,
    ops: &mut Vec<SvgOp>,
    node_boxes: &mut Vec<(NodeId, [f32; 4])>,
    node_local: &mut HashMap<NodeId, ([f32; 4], [f32; 6])>,
    stroke_paths: &mut SvgStrokePaths,
    budget: &mut WalkBudget,
    depth: usize,
) -> Option<[f32; 4]> {
    if depth >= MAX_SVG_DEPTH || budget.remaining_visits == 0 || ops.len() >= MAX_SVG_OPS {
        return None;
    }
    budget.remaining_visits -= 1;
    let cs = styles.get(&id);
    if cs.and_then(|s| s.display) == Some(Display::None) {
        return None;
    }
    let tag = tree
        .with_node(id, |n| n.as_element().map(|e| e.local.to_string()))
        .flatten()?;
    if is_non_visual(&tag) {
        return None;
    }

    // Transform attr composes onto the accumulated matrix. A CSS `transform`
    // (the animation sampler's output) composes after the attr per the
    // cascade-vs-presentation rule. Skip root's own CSS transform — the
    // outer layout collect pass already applies it to the `<svg>` box.
    let tf = tree
        .with_node(id, |n| n.get_attribute("transform").map(str::to_string))
        .flatten()
        .and_then(|t| parse_transform(&t))
        .unwrap_or(IDENTITY);
    let mut m = if id != root {
        if let Some(css_t) = cs.and_then(|s| s.effective_transform()) {
            let ref_w = ctx.view_box_extent.map(|v| v.0).unwrap_or(0.0);
            let ref_h = ctx.view_box_extent.map(|v| v.1).unwrap_or(0.0);
            mul(&mul(&ctx.m, &tf), &css_t.to_matrix_with(ref_w, ref_h))
        } else {
            mul(&ctx.m, &tf)
        }
    } else {
        mul(&ctx.m, &tf)
    };
    let mut view_box_extent = ctx.view_box_extent;
    let (vb_w, vb_h) = view_box_extent.unwrap_or((0.0, 0.0));
    if id != root && tag == "svg" {
        let nx = geom::attr_len_vp(tree, id, "x", vb_w, ctx.doc_vp, ctx.font_size).unwrap_or(0.0);
        let ny = geom::attr_len_vp(tree, id, "y", vb_h, ctx.doc_vp, ctx.font_size).unwrap_or(0.0);
        if nx != 0.0 || ny != 0.0 {
            m = mul(&m, &[1.0, 0.0, 0.0, 1.0, nx, ny]);
        }
        if let Some((vx, vy, vw, vh)) = tree
            .with_node(id, |n| n.get_attribute("viewBox").map(str::to_string))
            .flatten()
            .and_then(|v| parse_view_box(&v))
        {
            let nw =
                geom::attr_len_vp(tree, id, "width", vb_w, ctx.doc_vp, ctx.font_size).unwrap_or(vw);
            let nh = geom::attr_len_vp(tree, id, "height", vb_h, ctx.doc_vp, ctx.font_size)
                .unwrap_or(vh);
            if nw > 0.0 && nh > 0.0 {
                let s = (nw / vw).min(nh / vh);
                let ox = (nw - vw * s) / 2.0 - vx * s;
                let oy = (nh - vh * s) / 2.0 - vy * s;
                m = mul(&m, &[s, 0.0, 0.0, s, ox, oy]);
            }
            view_box_extent = Some((vw, vh));
        }
    }
    let k = scale_of(&m);
    let pct_diag = view_box_extent
        .map(|(w, h)| geom::normalized_diag(w, h))
        .unwrap_or(0.0);

    // Paint priority per spec: own CSS declaration > presentation attr >
    // inherited. The CSS layer keeps svg_* NON-inherited precisely so an
    // "own declaration" stays distinguishable here.
    let fill = cs.and_then(|s| s.svg_fill).or_else(|| {
        tree.with_node(id, |n| n.get_attribute("fill").map(str::to_string))
            .flatten()
            .and_then(|v| attr_paint(&v))
    });
    let stroke = cs.and_then(|s| s.svg_stroke).or_else(|| {
        tree.with_node(id, |n| n.get_attribute("stroke").map(str::to_string))
            .flatten()
            .and_then(|v| attr_paint(&v))
    });
    let stroke_w = cs
        .and_then(|s| s.svg_stroke_width)
        .or_else(|| {
            tree.with_node(id, |n| n.get_attribute("stroke-width").map(str::to_string))
                .flatten()
                .and_then(|v| geom::parse_svg_len_pct(&v, pct_diag))
        })
        .or(ctx.stroke_w);
    let dash = cs
        .and_then(|s| s.svg_dasharray.as_deref().cloned())
        .or_else(|| {
            tree.with_node(id, |n| {
                n.get_attribute("stroke-dasharray").map(str::to_string)
            })
            .flatten()
            .and_then(|v| geom::parse_svg_dasharray_pct(&v, pct_diag))
        });
    let dash_offset = cs.and_then(|s| s.svg_dashoffset).or_else(|| {
        tree.with_node(id, |n| {
            n.get_attribute("stroke-dashoffset").map(str::to_string)
        })
        .flatten()
        .and_then(|v| geom::parse_svg_len_pct(&v, pct_diag))
    });
    let path_len_norm = tree
        .with_node(id, |n| n.get_attribute("pathLength").map(str::to_string))
        .flatten()
        .and_then(|v| v.trim().parse::<f32>().ok())
        .filter(|pl| pl.is_finite() && *pl > 0.0);
    let cs_z = cs
        .map(|s| s.zoom_accum)
        .filter(|z| z.is_finite() && *z > 0.0)
        .unwrap_or(1.0);
    let unzoomed_cs_fs = cs.and_then(|s| s.font_size).map(|fs| fs / cs_z);
    let attr_fs = tree
        .with_node(id, |n| n.get_attribute("font-size").map(str::to_string))
        .flatten()
        .and_then(|v| geom::parse_svg_font_size(&v, ctx.font_size, 16.0));
    let font_size = attr_fs.or(unzoomed_cs_fs).unwrap_or(ctx.font_size) * k;
    let attr_bold = tree
        .with_node(id, |n| {
            n.get_attribute("font-weight").map(|v| {
                v.trim().eq_ignore_ascii_case("bold")
                    || v.trim().parse::<u16>().is_ok_and(|w| w >= 600)
            })
        })
        .flatten()
        .unwrap_or(false);
    let bold = attr_bold || cs.and_then(|s| s.font_weight).is_some_and(|w| w >= 600) || ctx.bold;

    // Opacity: `opacity` composes down the subtree (accumulated in Ctx);
    // `fill-opacity`/`stroke-opacity` scale only this element's own paints.
    // All three clamp to [0, 1]; anything unparsable falls back to opaque.
    // CSS cascade wins over the presentation attr — the animation sampler
    // writes the interpolated value into ComputedStyle.opacity.
    let clamp01 = |v: Option<f32>| v.filter(|o| o.is_finite()).unwrap_or(1.0).clamp(0.0, 1.0);
    let group_op = clamp01(
        cs.and_then(|s| s.opacity)
            .or_else(|| attr_f(tree, id, "opacity")),
    );
    let fill_op = clamp01(attr_f(tree, id, "fill-opacity"));
    let stroke_op = clamp01(attr_f(tree, id, "stroke-opacity"));

    let cur_color = geom::resolve_elem_color(tree, styles, id, ctx.color);
    let next = Ctx {
        m,
        fill: fill.or(ctx.fill),
        stroke: stroke.or(ctx.stroke),
        stroke_w,
        dash: dash.clone().or(ctx.dash),
        view_box_extent,
        doc_vp: ctx.doc_vp,
        font_size,
        bold,
        opacity: ctx.opacity * group_op,
        color: cur_color,
    };

    // Resolve paints for THIS element's shapes. Draw-time defaults are the
    // SVG initial values: fill = opaque black, stroke = none ("none" itself
    // folds to alpha 0 and the emitters filter it out).
    let dim_fill = |mut c: [u8; 4]| {
        c[3] = (c[3] as f32 * next.opacity * fill_op).round() as u8;
        c
    };
    let dim_stroke = |mut c: [u8; 4]| {
        c[3] = (c[3] as f32 * next.opacity * stroke_op).round() as u8;
        c
    };
    let fill_rgba = Some(dim_fill(
        next.fill
            .map(|p| rgba(p, Some(cur_color)))
            .unwrap_or([0, 0, 0, 255]),
    ));
    let stroke_rgba = next
        .stroke
        .map(|p| rgba(p, Some(cur_color)))
        .map(dim_stroke);
    let sw = stroke_w.unwrap_or(1.0);

    let map_all = |pts: &[(f32, f32)]| pts.iter().map(|&p| apply(&m, p)).collect::<Vec<_>>();

    // pathLength renormalization: pattern/offset are authored against a
    // nominal length; scale into the real flattened user-unit length. The
    // flattened length is shape-dependent, so each geometry arm supplies its
    // mapped polyline through `norm_dash` before emitting the stroke.
    let norm_dash = |mapped: &[(f32, f32)], closed: bool| -> (Option<Vec<f32>>, Option<f32>) {
        if let Some(pl) = path_len_norm {
            let real = polyline_length(mapped, closed);
            let k = if real > 0.0 { real / pl } else { 1.0 };
            (
                dash.as_ref().map(|d| d.iter().map(|n| n * k).collect()),
                dash_offset.map(|o| o * k),
            )
        } else {
            (dash.clone(), dash_offset)
        }
    };

    let box_slot = if id != root {
        let idx = node_boxes.len();
        node_boxes.push((id, [0.0, 0.0, 0.0, 0.0]));
        Some(idx)
    } else {
        None
    };
    let (cur_vb_w, cur_vb_h) = view_box_extent.unwrap_or((0.0, 0.0));
    let cur_fs = attr_fs.or(unzoomed_cs_fs).unwrap_or(ctx.font_size);
    let len_x = |name: &str| geom::attr_len_vp(tree, id, name, cur_vb_w, ctx.doc_vp, cur_fs);
    let len_y = |name: &str| geom::attr_len_vp(tree, id, name, cur_vb_h, ctx.doc_vp, cur_fs);
    let bbox: Option<[f32; 4]> = match tag.as_str() {
        "rect" => {
            let (x, y) = (len_x("x").unwrap_or(0.0), len_y("y").unwrap_or(0.0));
            let (w, h) = (
                len_x("width").unwrap_or(0.0),
                len_y("height").unwrap_or(0.0),
            );
            if !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 {
                if let Some(idx) = box_slot {
                    node_boxes.remove(idx);
                }
                return None;
            }
            let mut rx = len_x("rx").unwrap_or(0.0);
            let mut ry = len_y("ry").unwrap_or(rx);
            if ry == 0.0 && rx > 0.0 {
                ry = rx;
            }
            if rx == 0.0 && ry > 0.0 {
                rx = ry;
            }
            rx = if rx.is_finite() {
                rx.clamp(0.0, w / 2.0)
            } else {
                0.0
            };
            ry = if ry.is_finite() {
                ry.clamp(0.0, h / 2.0)
            } else {
                0.0
            };
            let poly = rounded_rect_poly(x, y, w, h, rx, ry);
            let mapped = map_all(&poly);
            let bb = geom::pts_bbox(&mapped);
            if m[1] != 0.0 || m[2] != 0.0 {
                node_local.insert(id, ([x, y, w, h], m));
            }
            let (d, dof) = norm_dash(&mapped, true);
            emit_fill_stroke(
                mapped,
                true,
                fill_rgba,
                stroke_rgba,
                sw,
                d.as_ref(),
                dof,
                ops,
            );
            bb
        }
        "circle" | "ellipse" => {
            let (cx, cy) = (len_x("cx").unwrap_or(0.0), len_y("cy").unwrap_or(0.0));
            let (rx, ry) = if tag == "circle" {
                let r =
                    geom::attr_len_vp(tree, id, "r", pct_diag, ctx.doc_vp, cur_fs).unwrap_or(0.0);
                (r, r)
            } else {
                (len_x("rx").unwrap_or(0.0), len_y("ry").unwrap_or(0.0))
            };
            if rx <= 0.0 || ry <= 0.0 {
                if let Some(idx) = box_slot {
                    node_boxes.remove(idx);
                }
                return None;
            }
            let segs = if rx <= 2.0 && ry <= 2.0 { 12 } else { 48 };
            let pts: Vec<(f32, f32)> = unit_circle(segs)
                .iter()
                .map(|&(ux, uy)| apply(&m, (cx + ux * rx, cy + uy * ry)))
                .collect();
            let bb = geom::pts_bbox(&pts);
            let (d, dof) = norm_dash(&pts, true);
            emit_fill_stroke(pts, true, fill_rgba, stroke_rgba, sw, d.as_ref(), dof, ops);
            bb
        }
        "line" => {
            let p1 = (
                attr_f(tree, id, "x1").unwrap_or(0.0),
                attr_f(tree, id, "y1").unwrap_or(0.0),
            );
            let p2 = (
                attr_f(tree, id, "x2").unwrap_or(0.0),
                attr_f(tree, id, "y2").unwrap_or(0.0),
            );
            let mapped = vec![apply(&m, p1), apply(&m, p2)];
            let bb = geom::pts_bbox(&mapped);
            stroke_paths.insert(id, (vec![mapped.clone()], sw));
            let (d, dof) = norm_dash(&mapped, false);
            emit_stroke_if_any(mapped.clone(), false, stroke_rgba, sw, d.as_ref(), dof, ops);
            emit_markers(tree, id, markers, &[mapped], sw, cur_color, ops);
            bb
        }
        "polyline" | "polygon" => {
            let closed = tag == "polygon";
            let pts = tree
                .with_node(id, |n| n.get_attribute("points").map(str::to_string))
                .flatten()
                .map(|v| parse_points(&v))
                .unwrap_or_default();
            if pts.len() < 2 {
                if let Some(idx) = box_slot {
                    node_boxes.remove(idx);
                }
                return None;
            }
            let mapped = map_all(&pts);
            let bb = geom::pts_bbox(&mapped);
            let (d, dof) = norm_dash(&mapped, closed);
            if closed {
                emit_fill_stroke(
                    mapped.clone(),
                    true,
                    fill_rgba,
                    stroke_rgba,
                    sw,
                    d.as_ref(),
                    dof,
                    ops,
                );
            } else {
                if fill_rgba.is_none_or(|c| c[3] == 0) {
                    stroke_paths.insert(id, (vec![mapped.clone()], sw));
                }
                emit_stroke_if_any(mapped.clone(), false, stroke_rgba, sw, d.as_ref(), dof, ops);
            }
            emit_markers(tree, id, markers, &[mapped], sw, cur_color, ops);
            bb
        }
        "path" => {
            let d = tree
                .with_node(id, |n| n.get_attribute("d").map(str::to_string))
                .flatten()
                .unwrap_or_default();
            let subpaths = parse_path(&d, &m);
            if subpaths.is_empty() {
                if let Some(idx) = box_slot {
                    node_boxes.remove(idx);
                }
                return None;
            }
            let all: Vec<Vec<(f32, f32)>> = subpaths.iter().map(|s| s.pts.clone()).collect();
            let bb = geom::subpaths_bbox(&all);
            if fill_rgba.is_none_or(|c| c[3] == 0) {
                stroke_paths.insert(id, (all.clone(), sw));
            } else if let Some(c) = fill_rgba.filter(|c| c[3] > 0)
                && all.iter().any(|p| p.len() >= 3)
            {
                ops.push(SvgOp::Fill {
                    polys: all.clone(),
                    color: c,
                });
            }
            for s in &subpaths {
                let (d, dof) = norm_dash(&s.pts, s.closed);
                emit_stroke_if_any(
                    s.pts.clone(),
                    s.closed,
                    stroke_rgba,
                    sw,
                    d.as_ref(),
                    dof,
                    ops,
                );
            }
            emit_markers(tree, id, markers, &all, sw, cur_color, ops);
            bb
        }
        "image" => geom::rect_box_mapped(tree, id, &m, view_box_extent, ctx.doc_vp, cur_fs).map(
            |(bb, loc)| {
                if m[1] != 0.0 || m[2] != 0.0 {
                    node_local.insert(id, (loc, m));
                }
                bb
            },
        ),
        "foreignObject" => geom::layout_foreign_object(
            tree,
            styles,
            id,
            &m,
            view_box_extent,
            ctx.doc_vp,
            cur_fs,
            node_boxes,
            node_local,
        ),
        "use" => geom::href_fragment_id(tree, id)
            .and_then(|fid| geom::find_element_by_id(tree, &fid))
            .and_then(|target| {
                // Reject self-references and cyclic `<use>` chains before
                // recursing so SVG `<use>` bombs cannot explode exponentially.
                if target == id || budget.active_use_targets.contains(&target) {
                    return None;
                }
                let ux = len_x("x").unwrap_or(0.0);
                let uy = len_y("y").unwrap_or(0.0);
                let mut uctx = next.clone();
                if ux != 0.0 || uy != 0.0 {
                    uctx.m = mul(&uctx.m, &[1.0, 0.0, 0.0, 1.0, ux, uy]);
                }
                let mut scratch_boxes = Vec::new();
                let mut scratch_local = HashMap::new();
                let mut scratch_strokes = HashMap::new();
                budget.active_use_targets.push(target);
                let res = walk(
                    tree,
                    styles,
                    fonts,
                    root,
                    target,
                    uctx,
                    markers,
                    ops,
                    &mut scratch_boxes,
                    &mut scratch_local,
                    &mut scratch_strokes,
                    budget,
                    depth + 1,
                );
                budget.active_use_targets.pop();
                res
            }),
        "text" => {
            let user_fs = attr_fs.or(unzoomed_cs_fs).unwrap_or(ctx.font_size);
            geom::layout_svg_text(
                tree,
                styles,
                fonts,
                id,
                &m,
                user_fs,
                bold,
                fill_rgba,
                next.fill,
                cur_color,
                next.opacity,
                ops,
                node_boxes,
                node_local,
            )
        }
        // g, nested svg, unknown containers: recurse and union child bboxes.
        _ => {
            let mut acc: Option<[f32; 4]> = None;
            for child in tree.children(id) {
                if budget.remaining_visits == 0 || ops.len() >= MAX_SVG_OPS {
                    break;
                }
                if let Some(cb) = walk(
                    tree,
                    styles,
                    fonts,
                    root,
                    child,
                    next.clone(),
                    markers,
                    ops,
                    node_boxes,
                    node_local,
                    stroke_paths,
                    budget,
                    depth + 1,
                ) {
                    acc = Some(geom::union_bbox(acc, cb));
                }
            }
            acc
        }
    };
    if let Some(idx) = box_slot {
        if let Some(bb) = bbox {
            node_boxes[idx].1 = bb;
        } else {
            node_boxes.remove(idx);
        }
    }
    bbox
}

fn unit_circle(segments: usize) -> Vec<(f32, f32)> {
    (0..segments)
        .map(|i| {
            let a = i as f32 * std::f32::consts::TAU / segments as f32;
            (a.cos(), a.sin())
        })
        .collect()
}

/// Rectangle outline with quarter-ellipse corners (8 segments each).
fn rounded_rect_poly(x: f32, y: f32, w: f32, h: f32, rx: f32, ry: f32) -> Vec<(f32, f32)> {
    if rx <= 0.0 || ry <= 0.0 {
        return vec![(x, y), (x + w, y), (x + w, y + h), (x, y + h)];
    }
    let mut pts = Vec::new();
    // One continuous clockwise (screen) sweep around the perimeter: each
    // quarter-arc must END on the edge where the next corner's arc begins,
    // otherwise the implicit chords between arcs cut through the interior
    // and the corner arcs detach as isolated petals.
    let mut corner = |cx: f32, cy: f32, a0: f32| {
        for i in 0..8 {
            let a = a0 - i as f32 * (std::f32::consts::FRAC_PI_2 / 8.0);
            pts.push((cx + rx * a.cos(), cy - ry * a.sin()));
        }
    };
    corner(x + rx, y + ry, std::f32::consts::PI); // TL: left edge -> top edge
    corner(x + w - rx, y + ry, std::f32::consts::FRAC_PI_2); // TR: top -> right
    corner(x + w - rx, y + h - ry, 0.0); // BR: right -> bottom
    corner(x + rx, y + h - ry, -std::f32::consts::FRAC_PI_2); // BL: bottom -> left
    pts
}

#[allow(clippy::too_many_arguments)] // svg plumbing — see run_tokens
fn emit_fill_stroke(
    poly: Vec<(f32, f32)>,
    closed: bool,
    fill: Option<[u8; 4]>,
    stroke: Option<[u8; 4]>,
    sw: f32,
    dash: Option<&Vec<f32>>,
    dash_offset: Option<f32>,
    ops: &mut Vec<SvgOp>,
) {
    if poly.len() >= 3
        && let Some(c) = fill.filter(|c| c[3] > 0)
    {
        ops.push(SvgOp::Fill {
            polys: vec![poly.clone()],
            color: c,
        });
    }
    emit_stroke_if_any(poly, closed, stroke, sw, dash, dash_offset, ops);
}

fn emit_stroke_if_any(
    poly: Vec<(f32, f32)>,
    closed: bool,
    stroke: Option<[u8; 4]>,
    sw: f32,
    dash: Option<&Vec<f32>>,
    dash_offset: Option<f32>,
    ops: &mut Vec<SvgOp>,
) {
    if let Some(c) = stroke.filter(|c| c[3] > 0 && sw > 0.0) {
        ops.push(SvgOp::Stroke {
            poly,
            closed,
            width: sw,
            dash: dash.cloned(),
            dash_offset,
            color: c,
        });
    }
}

/// Concatenate the text content under a `<text>` element (tspans join inline;
/// their x/y positioning is out of scope).
fn collect_text(tree: &DomTree, id: NodeId, depth: usize) -> String {
    if depth >= MAX_SVG_DEPTH {
        return String::new();
    }
    let mut out = String::new();
    for child in tree.children(id) {
        if let Some(t) = tree
            .with_node(child, |n| n.text_content_of_text_node().map(str::to_string))
            .flatten()
        {
            out.push_str(&t);
        } else if tree
            .with_node(child, |n| {
                n.as_element().map(|e| e.local.to_string() == "tspan")
            })
            .flatten()
            .unwrap_or(false)
        {
            out.push_str(&collect_text(tree, child, depth + 1));
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Markers
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct MarkerDef {
    /// Polygon points in marker units (local marker space).
    points: Vec<(f32, f32)>,
    /// The marker-space point that anchors to the path endpoint.
    ref_pt: (f32, f32),
    fill: SvgPaint,
    own_color: Option<Color>,
}

fn collect_markers(
    tree: &DomTree,
    styles: &HashMap<NodeId, ComputedStyle>,
    id: NodeId,
    out: &mut HashMap<String, MarkerDef>,
    depth: usize,
) {
    if depth >= MAX_SVG_DEPTH {
        return;
    }
    let tag = tree
        .with_node(id, |n| n.as_element().map(|e| e.local.to_string()))
        .flatten()
        .unwrap_or_default();
    if tag == "marker"
        && let Some(mid) = tree
            .with_node(id, |n| n.get_attribute("id").map(str::to_string))
            .flatten()
    {
        // The marker's shape is its first polygon/path child; the
        // archify shape is a polygon "0 0, 10 3.5, 0 7".
        for child in tree.children(id) {
            let ctag = tree
                .with_node(child, |n| n.as_element().map(|e| e.local.to_string()))
                .flatten()
                .unwrap_or_default();
            let pts = match ctag.as_str() {
                "polygon" | "polyline" => tree
                    .with_node(child, |n| n.get_attribute("points").map(str::to_string))
                    .flatten()
                    .map(|v| parse_points(&v)),
                "path" => tree
                    .with_node(child, |n| n.get_attribute("d").map(str::to_string))
                    .flatten()
                    .and_then(|v| parse_path(&v, &IDENTITY).into_iter().next().map(|s| s.pts)),
                _ => None,
            };
            if let Some(points) = pts.filter(|p| p.len() >= 2) {
                // Fill color: the shape's own CSS class (.m-* in archify)
                // or attr, else wrong-but-visible black — archify always
                // classes it.
                let cs = styles.get(&child);
                let fill = cs
                    .and_then(|s| s.svg_fill)
                    .or_else(|| {
                        tree.with_node(child, |n| n.get_attribute("fill").map(str::to_string))
                            .flatten()
                            .and_then(|v| attr_paint(&v))
                    })
                    .unwrap_or(SvgPaint::Color(Color(0, 0, 0, 255)));
                let parent_css = tree
                    .with_node(child, |n| n.parent)
                    .flatten()
                    .and_then(|p| styles.get(&p))
                    .and_then(|s| s.color);
                let own_color = cs
                    .and_then(|s| s.color)
                    .filter(|c| Some(*c) != parent_css)
                    .or_else(|| geom::elem_attr_color(tree, child));
                let ref_pt = (
                    attr_f(tree, id, "refX").unwrap_or(0.0),
                    attr_f(tree, id, "refY").unwrap_or(0.0),
                );
                out.insert(
                    mid,
                    MarkerDef {
                        points,
                        ref_pt,
                        fill,
                        own_color,
                    },
                );
                break;
            }
        }
    }
    for child in tree.children(id) {
        collect_markers(tree, styles, child, out, depth + 1);
    }
}

/// Emit marker geometry for marker-start / marker-end on a shape. `subpaths`
/// is the flattened geometry; the end marker orients on the LAST subpath's
/// final segment, the start marker on the FIRST subpath's first segment.
fn emit_markers(
    tree: &DomTree,
    id: NodeId,
    markers: &HashMap<String, MarkerDef>,
    subpaths: &[Vec<(f32, f32)>],
    sw: f32,
    host_color: Color,
    ops: &mut Vec<SvgOp>,
) {
    let url = |name: &str| {
        tree.with_node(id, |n| n.get_attribute(name).map(str::to_string))
            .flatten()
            .and_then(|v| {
                v.trim()
                    .strip_prefix("url(#")
                    .and_then(|r| r.strip_suffix(')'))
                    .map(str::to_string)
            })
    };
    // markerUnits default = strokeWidth: one marker unit = one stroke-width
    // unit in user space.
    let k = sw.max(0.01);
    if let Some(def) = url("marker-end").and_then(|mid| markers.get(&mid))
        && let Some(dir) = end_direction(subpaths, false)
    {
        ops.push(marker_op(
            def,
            subpaths.last().and_then(|s| s.last().copied()),
            dir,
            k,
            host_color,
        ));
    }
    if let Some(def) = url("marker-start").and_then(|mid| markers.get(&mid))
        && let (Some(first), Some(dir)) = (
            subpaths.first().and_then(|s| s.first().copied()),
            end_direction(subpaths, true),
        )
    {
        ops.push(marker_op(def, Some(first), dir, k, host_color));
    }
}

fn marker_op(
    def: &MarkerDef,
    at: Option<(f32, f32)>,
    dir: (f32, f32),
    k: f32,
    host_color: Color,
) -> SvgOp {
    let (ex, ey) = at.unwrap_or_default();
    let len = dir.0.hypot(dir.1);
    let (ux, uy) = if len > f32::EPSILON {
        (dir.0 / len, dir.1 / len)
    } else {
        (1.0, 0.0)
    };
    // Rotate the marker polygon so +x follows `dir`, scale by k, translate
    // so ref_pt lands on the endpoint.
    let pts = def
        .points
        .iter()
        .map(|&(px, py)| {
            let dx = (px - def.ref_pt.0) * k;
            let dy = (py - def.ref_pt.1) * k;
            (ex + dx * ux - dy * uy, ey + dx * uy + dy * ux)
        })
        .collect();
    SvgOp::Fill {
        polys: vec![pts],
        color: rgba(def.fill, Some(def.own_color.unwrap_or(host_color))),
    }
}

/// Unit direction at the end (start=false) or start (true) of the geometry.
fn end_direction(subpaths: &[Vec<(f32, f32)>], start: bool) -> Option<(f32, f32)> {
    let path = if start {
        subpaths.first()?
    } else {
        subpaths.last()?
    };
    if path.len() < 2 {
        return None;
    }
    let n = path.len();
    if start {
        Some((path[1].0 - path[0].0, path[1].1 - path[0].1))
    } else {
        Some((path[n - 1].0 - path[n - 2].0, path[n - 1].1 - path[n - 2].1))
    }
}

// ---------------------------------------------------------------------------
// Parsers: transform / path / points / dasharray
// ---------------------------------------------------------------------------

fn parse_transform(v: &str) -> Option<[f32; 6]> {
    let mut acc = IDENTITY;
    let mut rest = v.trim();
    while let Some(open) = rest.find('(') {
        let close = rest.find(')')?;
        if close < open {
            break; // malformed; keep what composed so far
        }
        let name = rest[..open].trim().to_ascii_lowercase();
        let args: Option<Vec<f32>> = rest[open + 1..close]
            .split(|c: char| c == ',' || c.is_whitespace())
            .filter(|t| !t.is_empty())
            .map(|t| t.parse::<f32>().ok().filter(|n| n.is_finite()))
            .collect();
        let Some(args) = args else {
            rest = rest[close + 1..].trim_start();
            continue;
        };
        let m = match (name.as_str(), args.as_slice()) {
            ("translate", [tx]) => [1.0, 0.0, 0.0, 1.0, *tx, 0.0],
            ("translate", [tx, ty]) => [1.0, 0.0, 0.0, 1.0, *tx, *ty],
            ("scale", [sx]) => [*sx, 0.0, 0.0, *sx, 0.0, 0.0],
            ("scale", [sx, sy]) => [*sx, 0.0, 0.0, *sy, 0.0, 0.0],
            ("rotate", [deg]) => {
                let r = deg.to_radians();
                [r.cos(), r.sin(), -r.sin(), r.cos(), 0.0, 0.0]
            }
            ("rotate", [deg, cx, cy]) => {
                let r = deg.to_radians();
                // translate(cx,cy) · R · translate(-cx,-cy)
                let rot = [r.cos(), r.sin(), -r.sin(), r.cos(), 0.0, 0.0];
                let pre = [1.0, 0.0, 0.0, 1.0, *cx, *cy];
                let post = [1.0, 0.0, 0.0, 1.0, -cx, -cy];
                mul(&mul(&pre, &rot), &post)
            }
            ("matrix", [a, b, c, d, e, f]) => [*a, *b, *c, *d, *e, *f],
            _ => IDENTITY, // unknown function: ignore, keep parsing
        };
        acc = mul(&acc, &m);
        rest = rest[close + 1..].trim_start();
    }
    Some(acc)
}

fn parse_points(v: &str) -> Vec<(f32, f32)> {
    let nums: Vec<f32> = v
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|t| !t.is_empty())
        .filter_map(|t| t.parse::<f32>().ok().filter(|n| n.is_finite()))
        .collect();
    nums.as_chunks::<2>()
        .0
        .iter()
        .filter_map(|c| c.first().zip(c.get(1)).map(|(&a, &b)| (a, b)))
        .collect()
}

/// One flattened subpath.
struct Subpath {
    pts: Vec<(f32, f32)>,
    closed: bool,
}

/// Path data → flattened subpaths through the given transform (Q subdivides
/// into 12 segments, C and elliptical A/a cubics into 16). Relative commands
/// resolve against the current point; H/V against the respective axis.
fn parse_path(d: &str, m: &[f32; 6]) -> Vec<Subpath> {
    let mut subpaths: Vec<Subpath> = Vec::new();
    measure::walk_path(d, |cmd| match cmd {
        measure::PathCmd::Move(p) => subpaths.push(Subpath {
            pts: vec![apply(m, p)],
            closed: false,
        }),
        measure::PathCmd::Line(_, p) => push_pt(&mut subpaths, apply(m, p)),
        measure::PathCmd::Cubic {
            p0,
            c1,
            c2,
            p1,
            from_quad,
        } => {
            flatten_bezier(
                &mut subpaths,
                p0,
                c1,
                c2,
                p1,
                if from_quad { 12 } else { 16 },
                m,
            );
        }
        measure::PathCmd::Close(_, _) => {
            if let Some(s) = subpaths.last_mut() {
                s.closed = true;
            }
        }
    });
    subpaths.retain(|s| s.pts.len() >= 2);
    subpaths
}

fn push_pt(subpaths: &mut [Subpath], p: (f32, f32)) {
    if let Some(s) = subpaths.last_mut() {
        s.pts.push(p);
    }
}

/// Cubic bezier flattening.
fn flatten_bezier(
    subpaths: &mut [Subpath],
    p0: (f32, f32),
    c1: (f32, f32),
    c2: (f32, f32),
    p1: (f32, f32),
    segments: usize,
    m: &[f32; 6],
) {
    for i in 1..=segments {
        let t = i as f32 / segments as f32;
        let mt = 1.0 - t;
        let x = mt * mt * mt * p0.0
            + 3.0 * mt * mt * t * c1.0
            + 3.0 * mt * t * t * c2.0
            + t * t * t * p1.0;
        let y = mt * mt * mt * p0.1
            + 3.0 * mt * mt * t * c1.1
            + 3.0 * mt * t * t * c2.1
            + t * t * t * p1.1;
        push_pt(subpaths, apply(m, (x, y)));
    }
}

// ---------------------------------------------------------------------------
// Paint: op list → canvas, through the viewBox → element-box map
// ---------------------------------------------------------------------------

/// Paint a compiled svg into its element box on the canvas. `dx`/`dy` are
/// the band shift shared with [`super::paint::execute_band`]; `alpha`
/// (animation batch A) scales every op color's alpha — the compiled op list
/// is shared/immutable, so a group opacity folds in at draw time.
pub fn paint_svg(
    render: &SvgRender,
    rect: &Rect,
    fonts: &FontBook,
    out: &mut Canvas,
    dx: f32,
    dy: f32,
    alpha: f32,
) {
    let alpha = if alpha.is_finite() {
        alpha.clamp(0.0, 1.0)
    } else {
        return;
    };
    if alpha <= 0.0
        || !rect.x.is_finite()
        || !rect.y.is_finite()
        || !rect.width.is_finite()
        || !rect.height.is_finite()
        || !dx.is_finite()
        || !dy.is_finite()
        || rect.width <= 0.0
        || rect.height <= 0.0
        || render.ops.is_empty()
    {
        return;
    }
    let (bx, by) = (rect.x - dx, rect.y - dy);
    let ix = bx.round();
    let iy = by.round();
    let w_px = (bx + rect.width).round() as i64 - ix as i64;
    let h_px = (by + rect.height).round() as i64 - iy as i64;
    if out.xf().is_none()
        && !out.has_affine_clip()
        && (bx - ix).abs() < 1e-4
        && (by - iy).abs() < 1e-4
        && rect.width <= crate::paint::tile_cache::MAX_SVG_TILE_SIDE
        && rect.height <= crate::paint::tile_cache::MAX_SVG_TILE_SIDE
        && w_px > 0
        && h_px > 0
        && w_px == rect.width.round() as i64
        && h_px == rect.height.round() as i64
        && crate::paint::tile_cache::is_svg_tile_cacheable(render, alpha)
    {
        let tile = crate::paint::tile_cache::get_or_render_svg(
            render,
            rect.width,
            rect.height,
            w_px as u32,
            h_px as u32,
            fonts,
        );
        out.blit_image(&tile, ix as i64, iy as i64, w_px, h_px, alpha);
        return;
    }
    paint_svg_direct(render, rect, fonts, out, dx, dy, alpha);
}

/// Direct uncached SVG rasterization onto `out`.
pub(crate) fn paint_svg_direct(
    render: &SvgRender,
    rect: &Rect,
    fonts: &FontBook,
    out: &mut Canvas,
    dx: f32,
    dy: f32,
    alpha: f32,
) {
    let alpha = if alpha.is_finite() {
        alpha.clamp(0.0, 1.0)
    } else {
        return;
    };
    // Straight-alpha source-over throughout, so folding the group opacity
    // into each op color composites the whole subtree at once.
    let col = |c: [u8; 4]| -> [u8; 4] {
        if alpha >= 1.0 {
            c
        } else {
            [c[0], c[1], c[2], (c[3] as f32 * alpha).round() as u8]
        }
    };
    if !rect.x.is_finite()
        || !rect.y.is_finite()
        || !rect.width.is_finite()
        || !rect.height.is_finite()
        || !dx.is_finite()
        || !dy.is_finite()
        || rect.width <= 0.0
        || rect.height <= 0.0
        || render.ops.is_empty()
    {
        return;
    }
    let (bx, by) = (rect.x - dx, rect.y - dy);
    // viewBox → box: xMidYMid `meet` (the SVG default): uniform scale to
    // fit, centered. No viewBox: user units are px from the box origin.
    let (s, vbx, vby, ox, oy) = match render.view_box {
        Some((vx, vy, vw, vh)) => {
            let s = (rect.width / vw).min(rect.height / vh);
            (
                s,
                vx,
                vy,
                bx + (rect.width - vw * s) / 2.0,
                by + (rect.height - vh * s) / 2.0,
            )
        }
        None => (render.user_scale, 0.0, 0.0, bx, by),
    };
    if !s.is_finite() || s <= 0.0 || !ox.is_finite() || !oy.is_finite() {
        return;
    }
    let map = |p: (f32, f32)| (ox + (p.0 - vbx) * s, oy + (p.1 - vby) * s);

    out.push_clip(
        bx.round() as i64,
        by.round() as i64,
        (bx + rect.width).round() as i64,
        (by + rect.height).round() as i64,
    );
    for op in &render.ops {
        match op {
            SvgOp::Fill { polys, color } => {
                let mapped: Vec<Vec<(f32, f32)>> = polys
                    .iter()
                    .map(|p| p.iter().map(|&q| map(q)).collect())
                    .collect();
                fill_even_odd(&mapped, col(*color), out);
            }
            SvgOp::Stroke {
                poly,
                closed,
                width,
                dash,
                dash_offset,
                color,
            } => {
                let mapped: Vec<(f32, f32)> = poly.iter().map(|&q| map(q)).collect();
                stroke_polyline(
                    &mapped,
                    *closed,
                    width * s,
                    dash.as_ref()
                        .map(|d| d.iter().map(|n| n * s).collect::<Vec<_>>())
                        .as_deref(),
                    dash_offset.unwrap_or(0.0) * s,
                    col(*color),
                    out,
                );
            }
            SvgOp::Text {
                content,
                x,
                y,
                anchor,
                font_size,
                bold,
                color,
            } => {
                let fs = font_size * s;
                if !fs.is_finite() || fs < 1.0 {
                    continue;
                }
                let fs = fs.min(512.0);
                let (sx, sy) = map((*x, *y));
                if !sx.is_finite() || !sy.is_finite() {
                    continue;
                }
                // `normal` line height from the face metrics (#16), not a
                // flat 1.2× — multi-line <text> pitch follows the real font.
                let r = fonts.rasterize(
                    content,
                    fs,
                    *bold,
                    col(*color),
                    fonts.normal_line_height(fs, *bold),
                    false,
                    None,
                );
                if r.width == 0 || r.height == 0 {
                    continue;
                }
                let x_off = match anchor {
                    TextAnchor::Start => 0.0,
                    TextAnchor::Middle => -(r.width as f32) / 2.0,
                    TextAnchor::End => -(r.width as f32),
                };
                // svg `y` is the baseline; the tile's `baseline` field is the
                // baseline's offset from the tile top.
                out.blit_text(
                    &r,
                    (sx + x_off).round() as i64,
                    (sy - r.baseline).round() as i64,
                );
            }
        }
    }
    out.pop_clip();
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use diting_dom::tree_sink::parse_html;

    fn compile_of(html: &str) -> SvgRender {
        let tree = parse_html(html);
        let svg_id = tree
            .query_selector("svg")
            .expect("parse ok")
            .expect("an svg element");
        let styles = super::super::compute_styles(&tree, &[], (1280.0, 720.0));
        compile_svg(&tree, &styles, svg_id)
    }

    #[test]
    fn viewbox_and_points_parse() {
        assert_eq!(
            parse_view_box("0 0 345 230"),
            Some((0.0, 0.0, 345.0, 230.0))
        );
        assert_eq!(
            parse_view_box("200,0,880,588"),
            Some((200.0, 0.0, 880.0, 588.0))
        );
        assert_eq!(parse_view_box("0 0 0 10"), None, "zero extent is invalid");
        let pts = parse_points("0 0, 10 3.5, 0 7");
        assert_eq!(pts, vec![(0.0, 0.0), (10.0, 3.5), (0.0, 7.0)]);
    }

    #[test]
    fn transforms_compose_and_scale() {
        let t = parse_transform("translate(10 20) scale(0.6875)").unwrap();
        let p = apply(&t, (100.0, 80.0));
        assert!(
            (p.0 - 78.75).abs() < 1e-3 && (p.1 - 75.0).abs() < 1e-3,
            "{p:?}"
        );
        assert!(
            (scale_of(&t) - 0.6875).abs() < 1e-4,
            "stroke width rides the uniform scale"
        );
        let r = parse_transform("rotate(90)").unwrap();
        let q = apply(&r, (10.0, 0.0));
        assert!((q.1 - 10.0).abs() < 1e-4 && q.0.abs() < 1e-4, "{q:?}");
    }

    #[test]
    fn path_flattens_with_transform() {
        let subpaths = parse_path("M 0 0 L 100 0 Q 100 100 0 100 Z", &IDENTITY);
        assert_eq!(subpaths.len(), 1);
        assert!(subpaths[0].closed);
        // M + L + 12 Q samples (Z does not add a point).
        assert_eq!(subpaths[0].pts.len(), 14);
        assert_eq!(subpaths[0].pts[0], (0.0, 0.0));
        assert_eq!(subpaths[0].pts[1], (100.0, 0.0));
        // Q midpoint: exact lift puts t=0.5 at (75, 75) for this control.
        let mid = subpaths[0].pts[7];
        assert!(
            (mid.0 - 75.0).abs() < 1e-3 && (mid.1 - 75.0).abs() < 1e-3,
            "{mid:?}"
        );
        // Relative form walks the same ground.
        let rel = parse_path("m 10 10 l 90 0 z", &IDENTITY);
        assert_eq!(rel[0].pts, vec![(10.0, 10.0), (100.0, 10.0)]);
        // Glued tokens (no separators before commands) lex correctly.
        let glued = parse_path("M0,0L100,0L100,50Z", &IDENTITY);
        assert_eq!(glued[0].pts, vec![(0.0, 0.0), (100.0, 0.0), (100.0, 50.0)]);
        // Elliptical arc converts to cubic Beziers passing through (30, -30)
        // before continuing cleanly into `L 60 30`.
        let arc = parse_path("M 0 0 A 30 30 0 0 1 60 0 L 60 30", &IDENTITY);
        assert_eq!(arc[0].pts.first(), Some(&(0.0, 0.0)));
        assert_eq!(arc[0].pts.last(), Some(&(60.0, 30.0)));
        assert!(
            arc[0]
                .pts
                .iter()
                .any(|&(x, y)| (x - 30.0).abs() < 0.5 && (y - (-30.0)).abs() < 0.5),
            "semicircle arc must bow through (30, -30): {:?}",
            arc[0].pts
        );
    }

    #[test]
    fn lucide_mic_arc_rasterizes_lower_semicircle() {
        let fonts = crate::diting_fonts::font_book();
        let rect = Rect {
            x: 0.0,
            y: 0.0,
            width: 24.0,
            height: 24.0,
        };
        let render = |d: &str| {
            let svg = format!(
                r#"<svg viewBox="0 0 24 24"><path d="{d}" fill="none" stroke="black" stroke-width="2"/></svg>"#
            );
            let r = compile_of(&svg);
            let mut c = Canvas::new_filled(24, 24, [255, 255, 255, 255]);
            paint_svg(&r, &rect, &fonts, &mut c, 0.0, 0.0, 1.0);
            c
        };

        let spaced = render("M5 11a7 7 0 0 0 14 0M12 18v3");
        let compact = render("M5 11a7 7 0 0014 0M12 18v3");
        assert_eq!(
            spaced.data, compact.data,
            "compact and spaced arc flags must rasterize identically"
        );

        let is_ink = |c: &Canvas, x: usize, y: usize| c.data[(y * 24 + x) * 4] < 128;
        // Lower semicircle bottom (12, 18) and stand stem (12, 20) are painted.
        assert!(is_ink(&spaced, 12, 18), "bottom of mic arc (12,18) painted");
        assert!(is_ink(&spaced, 12, 20), "mic stand stem (12,20) painted");
        // Lower arc flanks ~(7, 16) and (17, 16) are painted.
        assert!(is_ink(&spaced, 7, 16), "left arc flank (7,16) painted");
        assert!(is_ink(&spaced, 17, 16), "right arc flank (17,16) painted");
        // Interior center (12, 11) must stay unpainted (not a degraded horizontal chord!).
        assert!(
            !is_ink(&spaced, 12, 11),
            "interior center (12,11) must remain unpainted"
        );
    }

    #[test]
    fn rounded_rect_walks_the_perimeter() {
        // A scrambled corner order draws a pinwheel: the chords between arc
        // groups slice the interior and the corner arcs detach as isolated
        // petals (found rendering a brand icon — window shrank by ~2*rx on
        // every side with stray wedges at the bottom corners).
        let pts = rounded_rect_poly(100.0, 136.0, 312.0, 240.0, 26.0, 26.0);
        assert_eq!(pts.len(), 32);
        // Starts on the left edge beside the TL corner.
        assert_eq!(pts[0], (100.0, 162.0));
        for &(px, py) in &pts {
            assert!(
                (100.0..=412.0).contains(&px) && (136.0..=376.0).contains(&py),
                "({px},{py}) escapes the box"
            );
            // No vertex pokes into a cut corner (arc vertices sit exactly on
            // the corner circle; chords stay within cos(pi/32) of it).
            for (cx, cy) in [
                (126.0, 162.0),
                (386.0, 162.0),
                (386.0, 350.0),
                (126.0, 350.0),
            ] {
                let d = ((px - cx).powi(2) + (py - cy).powi(2)).sqrt();
                assert!(d >= 25.0, "({px},{py}) enters cut corner at ({cx},{cy})");
            }
        }
        // Convex and consistently wound: cross products of consecutive edge
        // pairs share a sign (zero allowed on collinear chord/arc joints).
        let n = pts.len();
        let mut sign = 0.0f32;
        for i in 0..n {
            let a = pts[i];
            let b = pts[(i + 1) % n];
            let c = pts[(i + 2) % n];
            let cross = (b.0 - a.0) * (c.1 - b.1) - (b.1 - a.1) * (c.0 - b.0);
            if cross.abs() > 1e-6 {
                let s = cross.signum();
                assert!(
                    sign == 0.0 || sign == s,
                    "non-convex turn at {b:?} (cross {cross})"
                );
                sign = s;
            }
        }
        assert!(sign != 0.0, "degenerate: all edges collinear");
    }

    #[test]
    fn rect_and_paint_priority() {
        // fill attr with no CSS around → attr wins the unset chain.
        let r = compile_of(
            r##"<svg viewBox="0 0 100 100"><rect x="10" y="10" width="30" height="20" fill="#ff0000"/></svg>"##,
        );
        assert_eq!(r.view_box, Some((0.0, 0.0, 100.0, 100.0)));
        match r.ops.as_slice() {
            [SvgOp::Fill { polys, color }] => {
                assert_eq!(*color, [255, 0, 0, 255]);
                assert_eq!(polys[0][0], (10.0, 10.0));
                assert_eq!(polys[0][2], (40.0, 30.0));
            }
            other => panic!("expected one fill op: {other:?}"),
        }

        // CSS fill beats the attr (spec priority: own CSS > own attr).
        let tree = parse_html(
            r##"<svg viewBox="0 0 10 10"><rect x="0" y="0" width="5" height="5" fill="#ff0000"/></svg>"##,
        );
        let svg_id = tree.query_selector("svg").unwrap().unwrap();
        let rules = diting_css::parse_stylesheet_for(
            "rect { fill: #00ff00; }",
            (1280.0, 720.0),
            diting_css::CssMediaType::Screen,
        );
        let styles = super::super::compute_styles(&tree, &rules, (1280.0, 720.0));
        let r = compile_svg(&tree, &styles, svg_id);
        match r.ops.as_slice() {
            [SvgOp::Fill { color, .. }] => assert_eq!(*color, [0, 255, 0, 255]),
            other => panic!("CSS fill must outrank the attr: {other:?}"),
        }

        // Inherited attr paint: a g-level fill reaches an attr-less child;
        // the child's own fill="none" wins over the inherited fill and is
        // filtered at emit (alpha 0), leaving exactly the inherited stroke.
        let r = compile_of(
            r#"<svg viewBox="0 0 10 10"><g fill="blue" stroke="red"><circle cx="5" cy="5" r="3" fill="none"/></g></svg>"#,
        );
        match r.ops.as_slice() {
            [SvgOp::Stroke { color, poly, .. }] => {
                assert_eq!(*color, [255, 0, 0, 255], "g stroke inherits to the circle");
                assert_eq!(poly.len(), 48, "circle is a 48-gon");
            }
            other => panic!("fill=none circle emits only the inherited stroke: {other:?}"),
        }
    }

    #[test]
    fn opacity_attrs_scale_alpha() {
        // Group opacity composes down the subtree and multiplies into every
        // paint's alpha; nested groups multiply.
        let r = compile_of(
            r##"<svg viewBox="0 0 10 10"><g opacity="0.5"><g opacity="0.5"><rect x="0" y="0" width="4" height="4" fill="#0000ff"/></g><rect x="5" y="0" width="4" height="4" fill="#0000ff"/></g></svg>"##,
        );
        match r.ops.as_slice() {
            [
                SvgOp::Fill { color: inner, .. },
                SvgOp::Fill { color: outer, .. },
            ] => {
                assert_eq!(inner[3], 64, "0.5 * 0.5 * 255 rounds to 64: {inner:?}");
                assert_eq!(outer[3], 128, "single 0.5 * 255 rounds to 128: {outer:?}");
            }
            other => panic!("two fills expected: {other:?}"),
        }

        // fill-opacity / stroke-opacity scale only their own channel, and
        // compose with the group factor.
        let r = compile_of(
            r##"<svg viewBox="0 0 10 10"><g opacity="0.5"><rect x="0" y="0" width="4" height="4" fill="#ff0000" fill-opacity="0.5" stroke="#00ff00" stroke-opacity="0.25" stroke-width="1"/></g></svg>"##,
        );
        match r.ops.as_slice() {
            [SvgOp::Fill { color, .. }, SvgOp::Stroke { color: sc, .. }] => {
                assert_eq!(color[3], 64, "0.5 group * 0.5 fill = 0.25: {color:?}");
                assert_eq!(sc[3], 32, "0.5 group * 0.25 stroke = 0.125: {sc:?}");
            }
            other => panic!("fill+stroke expected: {other:?}"),
        }

        // opacity="0" folds to alpha 0 and the emitters filter it out —
        // the dimming viewer's "hidden" state needs a real absence.
        let r = compile_of(
            r##"<svg viewBox="0 0 10 10"><rect x="0" y="0" width="4" height="4" fill="#ff0000" opacity="0"/></svg>"##,
        );
        assert!(
            r.ops.is_empty(),
            "fully transparent shape draws nothing: {:?}",
            r.ops
        );

        // Text rides fill_rgba, so a dimmed group dims its labels too.
        let r = compile_of(
            r#"<svg viewBox="0 0 10 10"><g opacity="0.12"><text x="1" y="5">hi</text></g></svg>"#,
        );
        match r.ops.as_slice() {
            [SvgOp::Text { color, .. }] => assert_eq!(color[3], 31, "0.12 * 255 rounds to 31"),
            other => panic!("one text op expected: {other:?}"),
        }

        // No opacity attrs anywhere = fully opaque, bytes of behavior
        // unchanged (255 stays 255 — the pre-existing default).
        let r = compile_of(
            r##"<svg viewBox="0 0 10 10"><rect x="0" y="0" width="4" height="4" fill="#123456"/></svg>"##,
        );
        match r.ops.as_slice() {
            [SvgOp::Fill { color, .. }] => assert_eq!(*color, [0x12, 0x34, 0x56, 255]),
            other => panic!("one fill op expected: {other:?}"),
        }
    }

    #[test]
    fn text_leak_children_compile_not_flow() {
        // A <text> child is an op, never flow content; <title>/metadata don't
        // contribute.
        let r = compile_of(
            r#"<svg viewBox="0 0 100 50"><title>meta</title><text x="4" y="20" font-size="12">Label</text></svg>"#,
        );
        match r.ops.as_slice() {
            [
                SvgOp::Text {
                    content,
                    x,
                    y,
                    anchor,
                    font_size,
                    ..
                },
            ] => {
                assert_eq!(content, "Label");
                assert_eq!((*x, *y), (4.0, 20.0));
                assert_eq!(*anchor, TextAnchor::Start);
                assert!(
                    (*font_size - 12.0).abs() < 1e-4,
                    "attr font-size beats inherited CSS"
                );
            }
            other => panic!("expected one text op: {other:?}"),
        }
    }

    /// blitz#897 data point: upstream renders SVG text blank where system
    /// fonts are unavailable. Here `<text>` rasterizes through the shared
    /// bundled font book (CJK + ASCII + mono, `include_bytes!`d) — the
    /// compiler doesn't model font-family at all, so an unavailable family
    /// is a no-op attribute and text ink is independent of the host's
    /// installed fonts. A font-less container keeps painting labels.
    #[test]
    fn svg_text_paints_with_unavailable_font_family() {
        let r = compile_of(
            r#"<svg viewBox="0 0 120 40"><text x="2" y="28" font-size="20" font-family="Totally Missing Font">Hello</text></svg>"#,
        );
        match r.ops.as_slice() {
            [SvgOp::Text { content, .. }] => assert_eq!(content, "Hello"),
            other => panic!("expected one text op: {other:?}"),
        }
        let fonts = crate::diting_fonts::font_book();
        let rect = Rect {
            x: 0.0,
            y: 0.0,
            width: 120.0,
            height: 40.0,
        };
        let mut canvas = Canvas::new_filled(120, 40, [255, 255, 255, 255]);
        paint_svg(&r, &rect, &fonts, &mut canvas, 0.0, 0.0, 1.0);
        let ink = canvas
            .data
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|p| p[0] < 128)
            .count();
        assert!(
            ink > 20,
            "svg text must paint ink regardless of host fonts ({ink} px)"
        );
    }

    #[test]
    fn group_transform_bakes_into_geometry() {
        let r = compile_of(
            r#"<svg viewBox="0 0 200 100"><g transform="translate(10 5) scale(0.5)"><rect x="0" y="0" width="100" height="40" fill="blue"/></g></svg>"#,
        );
        match r.ops.as_slice() {
            [SvgOp::Fill { polys, .. }] => {
                let p = &polys[0];
                assert!(
                    (p[0].0 - 10.0).abs() < 1e-3 && (p[0].1 - 5.0).abs() < 1e-3,
                    "{p:?}"
                );
                assert!(
                    (p[2].0 - 60.0).abs() < 1e-3 && (p[2].1 - 25.0).abs() < 1e-3,
                    "{p:?}"
                );
            }
            other => panic!("expected one fill op: {other:?}"),
        }
    }

    #[test]
    fn scanline_fill_paints_square_and_hole() {
        let fonts = crate::diting_fonts::font_book();
        let render = SvgRender {
            view_box: None,
            ops: vec![
                // 20×20 square with a 8×8 hole at the center (even-odd).
                SvgOp::Fill {
                    polys: vec![
                        vec![(0.0, 0.0), (20.0, 0.0), (20.0, 20.0), (0.0, 20.0)],
                        vec![(6.0, 6.0), (14.0, 6.0), (14.0, 14.0), (6.0, 14.0)],
                    ],
                    color: [0, 128, 0, 255],
                },
            ],
            ..Default::default()
        };
        let rect = Rect {
            x: 0.0,
            y: 0.0,
            width: 20.0,
            height: 20.0,
        };
        let mut canvas = Canvas::new_filled(20, 20, [255, 255, 255, 255]);
        paint_svg(&render, &rect, &fonts, &mut canvas, 0.0, 0.0, 1.0);
        let px = |x: usize, y: usize| canvas.data[(y * 20 + x) * 4];
        assert_eq!(px(0, 0), 0, "corner filled (green R=0)");
        assert_eq!(px(19, 19), 0);
        assert_eq!(px(10, 10), 255, "even-odd hole stays empty");
        assert_eq!(px(3, 3), 0, "ring filled");
    }

    #[test]
    fn viewbox_meet_scales_into_box() {
        let fonts = crate::diting_fonts::font_book();
        // viewBox 200 wide → box 100 wide: scale 0.5, xMid letterboxes none
        // (ratio kept by the layout arm), yMid centers.
        let render = SvgRender {
            view_box: Some((0.0, 0.0, 200.0, 100.0)),
            ops: vec![SvgOp::Fill {
                polys: vec![vec![(0.0, 0.0), (200.0, 0.0), (200.0, 100.0), (0.0, 100.0)]],
                color: [0, 0, 0, 255],
            }],
            ..Default::default()
        };
        let rect = Rect {
            x: 10.0,
            y: 20.0,
            width: 100.0,
            height: 50.0,
        };
        let mut canvas = Canvas::new_filled(120, 90, [255, 255, 255, 255]);
        paint_svg(&render, &rect, &fonts, &mut canvas, 0.0, 0.0, 1.0);
        let px = |x: usize, y: usize| canvas.data[(y * 120 + x) * 4];
        assert_eq!(px(60, 45), 0, "box center painted");
        assert_eq!(px(60, 15), 255, "above the box untouched (letterbox)");
        assert_eq!(px(5, 45), 255, "left of the box untouched");
    }

    #[test]
    fn stroke_and_dash_paint() {
        let fonts = crate::diting_fonts::font_book();
        // Solid horizontal line: stamps collapse into a 2px band.
        let mut canvas = Canvas::new_filled(40, 10, [255, 255, 255, 255]);
        paint_svg(
            &SvgRender {
                view_box: None,
                ops: vec![SvgOp::Stroke {
                    poly: vec![(2.0, 5.0), (38.0, 5.0)],
                    closed: false,
                    width: 2.0,
                    dash: None,
                    dash_offset: None,
                    color: [0, 0, 0, 255],
                }],
                ..Default::default()
            },
            &Rect {
                x: 0.0,
                y: 0.0,
                width: 40.0,
                height: 10.0,
            },
            &fonts,
            &mut canvas,
            0.0,
            0.0,
            1.0,
        );
        let row_ink = |y: usize| (0..40).any(|x| canvas.data[(y * 40 + x) * 4] < 128);
        assert!(row_ink(4) && row_ink(5), "2px band covers rows 4-5");
        assert!(!row_ink(3) && !row_ink(6), "band edges stay sharp");

        // Dashed: 4-on 4-off leaves periodic gaps.
        let mut canvas = Canvas::new_filled(40, 10, [255, 255, 255, 255]);
        paint_svg(
            &SvgRender {
                view_box: None,
                ops: vec![SvgOp::Stroke {
                    poly: vec![(0.0, 5.0), (40.0, 5.0)],
                    closed: false,
                    width: 2.0,
                    dash: Some(vec![4.0, 4.0]),
                    dash_offset: None,
                    color: [0, 0, 0, 255],
                }],
                ..Default::default()
            },
            &Rect {
                x: 0.0,
                y: 0.0,
                width: 40.0,
                height: 10.0,
            },
            &fonts,
            &mut canvas,
            0.0,
            0.0,
            1.0,
        );
        let ink_at = |x: usize| canvas.data[(5 * 40 + x) * 4] < 128;
        assert!(ink_at(1), "first dash on");
        assert!(!ink_at(6), "first gap off");
        assert!(ink_at(9), "second dash on");
    }

    #[test]
    fn dash_offset_rotates_pattern_phase() {
        // offset 4 on a 4-on/4-off pattern: the line starts inside the gap,
        // so the first dash shifts +4 — same 8px period, rotated phase.
        let fonts = crate::diting_fonts::font_book();
        let mut canvas = Canvas::new_filled(40, 10, [255, 255, 255, 255]);
        paint_svg(
            &SvgRender {
                view_box: None,
                ops: vec![SvgOp::Stroke {
                    poly: vec![(0.0, 5.0), (40.0, 5.0)],
                    closed: false,
                    width: 2.0,
                    dash: Some(vec![4.0, 4.0]),
                    dash_offset: Some(4.0),
                    color: [0, 0, 0, 255],
                }],
                ..Default::default()
            },
            &Rect {
                x: 0.0,
                y: 0.0,
                width: 40.0,
                height: 10.0,
            },
            &fonts,
            &mut canvas,
            0.0,
            0.0,
            1.0,
        );
        let ink_at = |x: usize| canvas.data[(5 * 40 + x) * 4] < 128;
        assert!(!ink_at(1), "phase 4: leading gap");
        assert!(ink_at(6), "phase 4: first dash at +4");
        assert!(!ink_at(10), "phase 4: gap repeats at +8");
        assert!(ink_at(14), "phase 4: second dash at +12");
    }

    #[test]
    fn path_length_rescales_dash_pattern_and_offset() {
        // The declarative self-draw grammar: pathLength="1", dasharray 1,
        // offset 1 (hidden). Real polyline length 40 vs nominal 1 → pattern
        // and phase both scale ×40 before hitting the rasterizer.
        let r = compile_of(
            r#"<svg viewBox="0 0 40 10"><path d="M 0 5 L 40 5" pathLength="1" stroke="black" stroke-dasharray="1" stroke-dashoffset="1"/></svg>"#,
        );
        let (dash, off) = r
            .ops
            .iter()
            .find_map(|op| match op {
                SvgOp::Stroke {
                    dash, dash_offset, ..
                } => Some((dash.clone(), *dash_offset)),
                _ => None,
            })
            .expect("stroke op emitted");
        assert_eq!(dash, Some(vec![40.0]), "dasharray 1 → 40 user units");
        assert_eq!(off, Some(40.0), "dashoffset 1 → 40 user units");

        // Without pathLength the authored values pass through unscaled.
        let r = compile_of(
            r#"<svg viewBox="0 0 40 10"><path d="M 0 5 L 40 5" stroke="black" stroke-dasharray="4 4" stroke-dashoffset="2"/></svg>"#,
        );
        let (dash, off) = r
            .ops
            .iter()
            .find_map(|op| match op {
                SvgOp::Stroke {
                    dash, dash_offset, ..
                } => Some((dash.clone(), *dash_offset)),
                _ => None,
            })
            .expect("stroke op emitted");
        assert_eq!(dash, Some(vec![4.0, 4.0]));
        assert_eq!(off, Some(2.0));
    }

    #[test]
    fn css_dashoffset_and_opacity_override_presentation_attributes() {
        // The animated props arrive via the CSS cascade (the sampler writes
        // them there); presentation attributes are the static fallback. CSS
        // must win for both, exactly like a browser.
        let html = r#"<svg viewBox="0 0 40 10"><path d="M 0 5 L 40 5" pathLength="1" stroke="black" stroke-dasharray="1" stroke-dashoffset="1" opacity="1"/></svg>"#;
        let tree = parse_html(html);
        let svg_id = tree.query_selector("svg").unwrap().unwrap();
        let rules = diting_css::parse_stylesheet_for(
            "path { stroke-dashoffset: 0.5; opacity: 0.5 }",
            (1280.0, 720.0),
            diting_css::CssMediaType::Screen,
        );
        let styles = super::super::compute_styles(&tree, &rules, (1280.0, 720.0));
        let r = compile_svg(&tree, &styles, svg_id);
        match r.ops.as_slice() {
            [
                SvgOp::Stroke {
                    dash,
                    dash_offset,
                    color,
                    ..
                },
            ] => {
                assert_eq!(dash, &Some(vec![40.0]));
                // CSS 0.5 (not attr 1) renormalized against pathLength.
                assert_eq!(dash_offset, &Some(20.0));
                assert_eq!(color[3], 128, "CSS opacity 0.5 scales alpha");
            }
            other => panic!("one stroke op expected: {other:?}"),
        }
    }

    #[test]
    fn markers_orient_on_path_end() {
        let r = compile_of(
            r#"<svg viewBox="0 0 100 100"><defs><marker id="a" refX="9" refY="3.5" markerWidth="10" markerHeight="7" orient="auto"><polygon points="0 0, 10 3.5, 0 7"/></marker></defs><path d="M 0 10 L 80 10" stroke="black" marker-end="url(#a)"/></svg>"#,
        );
        // Stroke + marker fill; the marker tip sits at (80,10) + direction
        // (marker ref 9 of a 10-unit tip → tip 1 unit past the endpoint).
        let mut saw_stroke = false;
        let mut saw_marker = false;
        for op in &r.ops {
            match op {
                SvgOp::Stroke { .. } => saw_stroke = true,
                SvgOp::Fill { polys, .. } => {
                    saw_marker = true;
                    // stroke-width defaults to 1 → marker units scale 1.
                    // Tip = endpoint + (10-9, 3.5-3.5) rotated by 0° = (81, 10).
                    let tip = polys[0][1];
                    assert!(
                        (tip.0 - 81.0).abs() < 1e-3 && (tip.1 - 10.0).abs() < 1e-3,
                        "{tip:?}"
                    );
                }
                _ => {}
            }
        }
        assert!(
            saw_stroke && saw_marker,
            "path emits stroke + marker: {:?}",
            r.ops
        );
    }

    #[test]
    fn adversarial_svg_dash_huge_line_deep_nesting_and_extreme_blur_do_not_hang_or_panic() {
        let fonts = crate::diting_fonts::font_book();
        let rect = Rect {
            x: 0.0,
            y: 0.0,
            width: 100.0,
            height: 100.0,
        };
        // 1. Sub-ULP dasharray previously spun in an infinite loop + OOM in dash_on_runs.
        let r1 = compile_of(
            r#"<svg viewBox="0 0 100 100"><line x1="0" y1="50" x2="100" y2="50" stroke="black" stroke-dasharray="1e-10 1e-10"/></svg>"#,
        );
        let mut c = Canvas::new_filled(100, 100, [255, 255, 255, 255]);
        paint_svg(&r1, &rect, &fonts, &mut c, 0.0, 0.0, 1.0);

        // 2. Huge coordinate line previously looped 2.1 billion times in stroke_polyline.
        let r2 = compile_of(
            r#"<svg viewBox="0 0 100 100"><line x1="0" y1="50" x2="1e10" y2="50" stroke="black"/></svg>"#,
        );
        paint_svg(&r2, &rect, &fonts, &mut c, 0.0, 0.0, 1.0);

        // 3. Deeply nested <g> and <tspan> trees must not overflow the native stack.
        let deep_svg = format!(
            "<svg viewBox=\"0 0 100 100\">{}<text>{}hi{}</text>{}</svg>",
            "<g>".repeat(250),
            "<tspan>".repeat(250),
            "</tspan>".repeat(250),
            "</g>".repeat(250),
        );
        let _ = compile_of(&deep_svg);

        // 4. Extreme backdrop blur previously panicked on i64 / usize overflow.
        c.blur_backdrop(0.0, 0.0, 50.0, 50.0, [(0.0, 0.0); 4], 1e20);

        // 5. Negative/NaN SVG <rect> dimensions previously panicked in rx.clamp(0.0, w / 2.0).
        let pm = build_path_measure("rect", &|k| match k {
            "width" => Some("-10".to_string()),
            "height" => Some("10".to_string()),
            "rx" => Some("5".to_string()),
            _ => None,
        })
        .expect("rect measure");
        assert_eq!(pm.total(), 0.0);
        assert_eq!(pm.point_at(f32::NAN), (0.0, 0.0));

        // 6. Blurred text-shadow on zero-size text run previously panicked in chunks_exact(0).
        let empty_ts_tree = parse_html(
            r#"<!doctype html><html><body><span style="font-size:0;text-shadow:2px 2px 4px red">x</span></body></html>"#,
        );
        let ts_styles = super::super::compute_styles(&empty_ts_tree, &[], (100.0, 100.0));
        let (_, items, _, _, _, _) = super::super::layout_dom_with_paint_order_and_images(
            &empty_ts_tree,
            &ts_styles,
            &fonts,
            100.0,
            100.0,
            None,
            None,
        );
        crate::paint::execute_band(&items, &fonts, &mut c, 0.0, 0.0);

        // 7. Extreme scale SVG <text> and non-finite Rect/alpha must not OOM or panic.
        let huge_text = compile_of(
            r#"<svg viewBox="0 0 1 1"><g transform="scale(1e6)"><text font-size="1000">Hi</text></g></svg>"#,
        );
        paint_svg(&huge_text, &rect, &fonts, &mut c, 0.0, 0.0, 1.0);
        paint_svg(
            &huge_text,
            &Rect {
                x: f32::NAN,
                y: 0.0,
                width: 100.0,
                height: 100.0,
            },
            &fonts,
            &mut c,
            0.0,
            0.0,
            f32::NAN,
        );
    }

    #[test]
    fn svg_use_cycle_and_exponential_bomb_and_deep_svg_img_stay_bounded() {
        // 1. Direct `<use>` self-cycle must terminate cleanly.
        let self_cycle = compile_of(
            r##"<svg viewBox="0 0 100 100"><g id="u"><use href="#u"/><rect width="10" height="10"/></g><use href="#u"/></svg>"##,
        );
        assert!(self_cycle.ops.len() <= MAX_SVG_OPS);

        // 2. 25-level binary-tree `<use>` DAG bomb (2^25 expansions without budget)
        // must finish quickly and stay within `MAX_SVG_OPS`.
        let mut bomb = String::from(
            r##"<svg viewBox="0 0 100 100"><defs><rect id="g0" width="1" height="1"/>"##,
        );
        for i in 1..=25 {
            bomb.push_str(&format!(
                r##"<g id="g{i}"><use href="#g{p}"/><use href="#g{p}"/></g>"##,
                p = i - 1
            ));
        }
        bomb.push_str(r##"</defs><use href="#g25"/></svg>"##);
        let started = std::time::Instant::now();
        let compiled = compile_of(&bomb);
        assert!(compiled.ops.len() <= MAX_SVG_OPS);
        assert!(
            started.elapsed() < std::time::Duration::from_secs(2),
            "SVG <use> bomb took too long: {:?}",
            started.elapsed()
        );

        // 3. 3,000 nested `<g>` tags in `<img>` SVG bytes must not overflow stack.
        let mut deep =
            String::from(r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10">"#);
        for _ in 0..3_000 {
            deep.push_str("<g>");
        }
        deep.push_str(r#"<rect width="10" height="10" fill="red"/>"#);
        for _ in 0..3_000 {
            deep.push_str("</g>");
        }
        deep.push_str("</svg>");
        let img = crate::image::decode_svg_bytes(deep.as_bytes());
        assert!(img.is_some());
    }

    #[test]
    fn inline_svg_current_color_inherits_from_ancestor_html_and_rasterizes_blue() {
        // Baize P0-3b acceptance case: ancestor HTML `<div style="color:#007aff">`
        // drives `<path stroke="currentColor">` all the way through rasterization.
        let html = r##"<!doctype html><html><body style="margin:0;background:#ffffff">
            <div style="color:#007aff">
                <svg width="24" height="24" viewBox="0 0 24 24">
                    <path stroke="currentColor" stroke-width="2" fill="none" d="M2 12h20"/>
                </svg>
            </div>
        </body></html>"##;
        let tree = parse_html(html);
        let styles = super::super::compute_styles(&tree, &[], (100.0, 100.0));
        let fonts = crate::diting_fonts::font_book();
        let (_, items, _, _, _, _) = crate::layout_dom_with_paint_order_and_images(
            &tree, &styles, &fonts, 100.0, 100.0, None, None,
        );
        let mut canvas = Canvas::new_filled(24, 24, [255, 255, 255, 255]);
        crate::paint::execute_band(&items, &fonts, &mut canvas, 0.0, 0.0);
        let center = (12 * 24 + 12) * 4;
        assert_eq!(
            &canvas.data[center..center + 4],
            &[0, 122, 255, 255],
            "horizontal stroke at (12, 12) must render #007aff blue"
        );

        // Lucide icon shape (`stroke="currentColor"` on `<svg>` inherited by `<path>`),
        // plus partial-styles fallback when `<svg>`/`<path>` entries are absent from `styles`.
        let lucide = r##"<div id="host" style="color:#007aff"><svg width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><path d="M2 12h20"/></svg></div>"##;
        let ltree = parse_html(lucide);
        let svg_id = ltree.query_selector("svg").unwrap().unwrap();
        let path_id = ltree.query_selector("path").unwrap().unwrap();
        let mut partial_styles = super::super::compute_styles(&ltree, &[], (100.0, 100.0));
        partial_styles.remove(&svg_id);
        partial_styles.remove(&path_id);
        let compiled = compile_svg(&ltree, &partial_styles, svg_id);
        match compiled.ops.as_slice() {
            [SvgOp::Stroke { color, .. }] => assert_eq!(
                *color,
                [0, 122, 255, 255],
                "currentColor must walk up to ancestor HTML color even with partial styles"
            ),
            other => panic!("expected one blue stroke op: {other:?}"),
        }

        // Closer overrides: CSS `<g style="color:#34c759">`, SVG attr `<g color="#ff3b30">`,
        // child CSS override `<path style="color:#5856d6">`, `<use>` host color over `<defs>`,
        // and `<marker>` resolving `currentColor` against its host path.
        let overrides = r##"<div style="color:#007aff"><svg viewBox="0 0 40 40">
            <defs>
                <g id="ic"><path stroke="currentColor" fill="none" d="M0 0L10 0"/></g>
                <marker id="arr" refX="0" refY="0" markerWidth="4" markerHeight="4">
                    <path d="M0 0L4 2L0 4Z" fill="currentColor"/>
                </marker>
            </defs>
            <g style="color:#34c759">
                <path stroke="currentColor" fill="none" d="M0 5L10 5"/>
            </g>
            <g color="#ff3b30">
                <path stroke="currentColor" fill="none" d="M0 10L10 10"/>
                <path style="color:#5856d6" stroke="currentColor" fill="none" d="M0 15L10 15"/>
            </g>
            <g style="color:#ff9500">
                <use href="#ic"/>
                <line x1="0" y1="20" x2="10" y2="20" stroke="currentColor" marker-end="url(#arr)"/>
            </g>
        </svg></div>"##;
        let r = compile_of(overrides);
        let colors: Vec<[u8; 4]> = r
            .ops
            .iter()
            .filter_map(|op| match op {
                SvgOp::Stroke { color, .. } | SvgOp::Fill { color, .. } => Some(*color),
                _ => None,
            })
            .collect();
        assert_eq!(
            colors,
            vec![
                [52, 199, 89, 255], // <g style="color:#34c759">
                [255, 59, 48, 255], // <g color="#ff3b30">
                [88, 86, 214, 255], // <path style="color:#5856d6">
                [255, 149, 0, 255], // <use href="#ic"> inherits host #ff9500
                [255, 149, 0, 255], // <line> stroke
                [255, 149, 0, 255], // <marker> fill="currentColor" resolves against host #ff9500
            ],
            "all SVG currentColor inheritance/override cases must resolve accurately"
        );
    }
}
