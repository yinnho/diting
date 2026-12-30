//! Geometry-only SVG descendant bounding-box and local-transform walk.
//!
//! Computes document-space bounding boxes and local affine transforms for a
//! single `<svg>` element without allocating `SvgOp`s, markers, stroke paths,
//! or `PaintItem`s, and without cloning `ComputedStyle` maps — matching
//! `collect/box_paint.rs:256-387` bit-for-bit.

use std::collections::HashMap;

use diting_css::{ComputedStyle, Display, Length};
use diting_dom::tree::{DomTree, NodeId};
use rustc_hash::FxHashMap;

use super::geom::{
    attr_len_vp, find_element_by_id, href_fragment_id, layout_foreign_object_with, measure_svg_run,
    normalized_diag, parse_svg_font_size, pts_bbox, rect_box_mapped, svg_font_family, union_bbox,
};
use super::{
    IDENTITY, MAX_SVG_DEPTH, MAX_SVG_VISITS, TextAnchor, apply, attr_f, is_non_visual, mul,
    parse_path, parse_points, parse_transform, parse_view_box, rounded_rect_poly, scale_of,
    unit_circle,
};
use crate::collect::Xf;
use crate::{FontBook, Rect};

/// Document-space bounding boxes and local transforms for all visual
/// descendants of a single `<svg>` element.
#[derive(Debug, Default)]
pub struct SvgDescendantGeoms {
    pub rects: FxHashMap<NodeId, Rect>,
    pub local_geom: FxHashMap<NodeId, (Rect, [f32; 6])>,
}

#[derive(Clone, Copy)]
struct GeomCtx {
    m: [f32; 6],
    view_box_extent: Option<(f32, f32)>,
    doc_vp: (f32, f32),
    font_size: f32,
    bold: bool,
}

struct GeomBudget {
    remaining_visits: usize,
    active_use_targets: Vec<NodeId>,
}

#[allow(clippy::too_many_arguments)]
fn layout_svg_text_geom_only<'a>(
    tree: &DomTree,
    style_of: &dyn Fn(NodeId) -> Option<&'a ComputedStyle>,
    fonts: &FontBook,
    id: NodeId,
    m: &[f32; 6],
    user_fs: f32,
    bold: bool,
    node_boxes: &mut Vec<(NodeId, [f32; 4])>,
    node_local: &mut HashMap<NodeId, ([f32; 4], [f32; 6])>,
) -> Option<[f32; 4]> {
    let x0 = attr_f(tree, id, "x").unwrap_or(0.0);
    let y0 = attr_f(tree, id, "y").unwrap_or(0.0);
    let anchor = match tree
        .with_node(id, |n| n.get_attribute("text-anchor").map(str::to_string))
        .flatten()
        .as_deref()
        .map(str::trim)
    {
        Some("middle") => TextAnchor::Middle,
        Some("end") => TextAnchor::End,
        _ => TextAnchor::Start,
    };
    let text_fams = svg_font_family(tree, style_of, id);
    let rotated = m[1] != 0.0 || m[2] != 0.0;
    let mut cur_x = x0;
    let mut cur_y = y0;
    let mut acc_mapped: Option<[f32; 4]> = None;
    let mut acc_local: Option<[f32; 4]> = None;

    for child in tree.children(id) {
        if let Some(raw_text) = tree
            .with_node(child, |n| n.text_content_of_text_node().map(str::to_string))
            .flatten()
        {
            if raw_text.trim().is_empty() {
                continue;
            }
            let (mapped, local, adv) = measure_svg_run(
                fonts,
                text_fams.as_deref(),
                &raw_text,
                cur_x,
                cur_y,
                anchor,
                user_fs,
                bold,
                m,
            );
            acc_mapped = Some(union_bbox(acc_mapped, mapped));
            acc_local = Some(union_bbox(acc_local, local));
            cur_x += adv;
            continue;
        }
        let ctag = tree
            .with_node(child, |n| n.as_element().map(|e| e.local.to_string()))
            .flatten();
        match ctag.as_deref() {
            Some("tspan") => {
                let c_cs = style_of(child);
                if c_cs.and_then(|s| s.display) == Some(Display::None) {
                    continue;
                }
                if let Some(nx) = attr_f(tree, child, "x") {
                    cur_x = nx;
                }
                if let Some(ny) = attr_f(tree, child, "y") {
                    cur_y = ny;
                }
                cur_x += attr_f(tree, child, "dx").unwrap_or(0.0);
                cur_y += attr_f(tree, child, "dy").unwrap_or(0.0);
                let p_css_fs = style_of(id).and_then(|s| s.font_size);
                let c_fs = tree
                    .with_node(child, |n| n.get_attribute("font-size").map(str::to_string))
                    .flatten()
                    .and_then(|v| parse_svg_font_size(&v, user_fs, 16.0))
                    .or_else(|| {
                        c_cs.and_then(|s| s.font_size)
                            .filter(|fs| Some(*fs) != p_css_fs)
                    })
                    .unwrap_or(user_fs);
                let c_fams = svg_font_family(tree, style_of, child);
                let content = super::collect_text(tree, child, 0);
                if content.trim().is_empty() {
                    continue;
                }
                let cm = tree
                    .with_node(child, |n| n.get_attribute("transform").map(str::to_string))
                    .flatten()
                    .and_then(|t| parse_transform(&t))
                    .map(|tf| mul(m, &tf))
                    .unwrap_or(*m);
                let (mapped, local, adv) = measure_svg_run(
                    fonts,
                    c_fams.as_deref(),
                    &content,
                    cur_x,
                    cur_y,
                    anchor,
                    c_fs,
                    bold,
                    &cm,
                );
                node_boxes.push((child, mapped));
                if cm[1] != 0.0 || cm[2] != 0.0 {
                    node_local.insert(child, (local, cm));
                }
                acc_mapped = Some(union_bbox(acc_mapped, mapped));
                acc_local = Some(union_bbox(acc_local, local));
                cur_x += adv;
            }
            Some("textPath") => {
                let c_cs = style_of(child);
                if c_cs.and_then(|s| s.display) == Some(Display::None) {
                    continue;
                }
                let content = super::collect_text(tree, child, 0);
                if content.trim().is_empty() {
                    continue;
                }
                let (px, py) = href_fragment_id(tree, child)
                    .and_then(|fid| find_element_by_id(tree, &fid))
                    .and_then(|pid| {
                        tree.with_node(pid, |n| n.get_attribute("d").map(str::to_string))
                            .flatten()
                    })
                    .and_then(|d| {
                        parse_path(&d, &IDENTITY)
                            .first()
                            .and_then(|sp| sp.pts.first().copied())
                    })
                    .unwrap_or((cur_x, cur_y));
                let c_fams = svg_font_family(tree, style_of, child);
                let (mapped, local, adv) = measure_svg_run(
                    fonts,
                    c_fams.as_deref(),
                    &content,
                    px,
                    py,
                    anchor,
                    user_fs,
                    bold,
                    m,
                );
                node_boxes.push((child, mapped));
                if rotated {
                    node_local.insert(child, (local, *m));
                }
                acc_mapped = Some(union_bbox(acc_mapped, mapped));
                acc_local = Some(union_bbox(acc_local, local));
                cur_x = px + adv;
                cur_y = py;
            }
            _ => {}
        }
    }
    if rotated && let Some(loc) = acc_local {
        node_local.insert(id, (loc, *m));
    }
    acc_mapped
}

#[allow(clippy::too_many_arguments)]
fn walk_geom_only<'a>(
    tree: &DomTree,
    style_of: &dyn Fn(NodeId) -> Option<&'a ComputedStyle>,
    fonts: &FontBook,
    root: NodeId,
    id: NodeId,
    ctx: GeomCtx,
    node_boxes: &mut Vec<(NodeId, [f32; 4])>,
    node_local: &mut HashMap<NodeId, ([f32; 4], [f32; 6])>,
    budget: &mut GeomBudget,
    depth: usize,
) -> Option<[f32; 4]> {
    if depth >= MAX_SVG_DEPTH || budget.remaining_visits == 0 {
        return None;
    }
    budget.remaining_visits -= 1;
    let cs = style_of(id);
    if cs.and_then(|s| s.display) == Some(Display::None) {
        return None;
    }
    let tag = tree
        .with_node(id, |n| n.as_element().map(|e| e.local.to_string()))
        .flatten()?;
    if is_non_visual(&tag) {
        return None;
    }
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
        let nx = attr_len_vp(tree, id, "x", vb_w, ctx.doc_vp, ctx.font_size).unwrap_or(0.0);
        let ny = attr_len_vp(tree, id, "y", vb_h, ctx.doc_vp, ctx.font_size).unwrap_or(0.0);
        if nx != 0.0 || ny != 0.0 {
            m = mul(&m, &[1.0, 0.0, 0.0, 1.0, nx, ny]);
        }
        if let Some((vx, vy, vw, vh)) = tree
            .with_node(id, |n| n.get_attribute("viewBox").map(str::to_string))
            .flatten()
            .and_then(|v| parse_view_box(&v))
        {
            let nw = attr_len_vp(tree, id, "width", vb_w, ctx.doc_vp, ctx.font_size).unwrap_or(vw);
            let nh = attr_len_vp(tree, id, "height", vb_h, ctx.doc_vp, ctx.font_size).unwrap_or(vh);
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
        .map(|(w, h)| normalized_diag(w, h))
        .unwrap_or(0.0);
    let cs_z = cs
        .map(|s| s.zoom_accum)
        .filter(|z| z.is_finite() && *z > 0.0)
        .unwrap_or(1.0);
    let unzoomed_cs_fs = cs.and_then(|s| s.font_size).map(|fs| fs / cs_z);
    let attr_fs = tree
        .with_node(id, |n| n.get_attribute("font-size").map(str::to_string))
        .flatten()
        .and_then(|v| parse_svg_font_size(&v, ctx.font_size, 16.0));
    let cur_fs = attr_fs.or(unzoomed_cs_fs).unwrap_or(ctx.font_size);
    let font_size = cur_fs * k;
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
    let next = GeomCtx {
        m,
        view_box_extent,
        doc_vp: ctx.doc_vp,
        font_size,
        bold,
    };
    let box_slot = if id != root {
        let idx = node_boxes.len();
        node_boxes.push((id, [0.0, 0.0, 0.0, 0.0]));
        Some(idx)
    } else {
        None
    };
    let (cur_vb_w, cur_vb_h) = view_box_extent.unwrap_or((0.0, 0.0));
    let len_x = |name: &str| attr_len_vp(tree, id, name, cur_vb_w, ctx.doc_vp, cur_fs);
    let len_y = |name: &str| attr_len_vp(tree, id, name, cur_vb_h, ctx.doc_vp, cur_fs);
    let rotated = m[1] != 0.0 || m[2] != 0.0;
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
            if rotated {
                node_local.insert(id, ([x, y, w, h], m));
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
            if rotated && rx > 0.0 && ry > 0.0 {
                let poly = rounded_rect_poly(x, y, w, h, rx, ry);
                let mapped: Vec<(f32, f32)> = poly.iter().map(|&p| apply(&m, p)).collect();
                pts_bbox(&mapped)
            } else {
                let corners = [
                    apply(&m, (x, y)),
                    apply(&m, (x + w, y)),
                    apply(&m, (x + w, y + h)),
                    apply(&m, (x, y + h)),
                ];
                pts_bbox(&corners)
            }
        }
        "circle" | "ellipse" => {
            let (cx, cy) = (len_x("cx").unwrap_or(0.0), len_y("cy").unwrap_or(0.0));
            let (rx, ry) = if tag == "circle" {
                let r = attr_len_vp(tree, id, "r", pct_diag, ctx.doc_vp, cur_fs).unwrap_or(0.0);
                (r, r)
            } else {
                (len_x("rx").unwrap_or(0.0), len_y("ry").unwrap_or(0.0))
            };
            if !cx.is_finite()
                || !cy.is_finite()
                || !rx.is_finite()
                || !ry.is_finite()
                || rx <= 0.0
                || ry <= 0.0
            {
                if let Some(idx) = box_slot {
                    node_boxes.remove(idx);
                }
                return None;
            }
            if !rotated {
                let (x0, y0) = (cx - rx, cy - ry);
                let (x1, y1) = (cx + rx, cy + ry);
                if x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite() {
                    let p0 = apply(&m, (x0, y0));
                    let p1 = apply(&m, (x1, y1));
                    if p0.0.is_finite() && p0.1.is_finite() && p1.0.is_finite() && p1.1.is_finite()
                    {
                        let (min_x, max_x) = (p0.0.min(p1.0), p0.0.max(p1.0));
                        let (min_y, max_y) = (p0.1.min(p1.1), p0.1.max(p1.1));
                        let (w, h) = (max_x - min_x, max_y - min_y);
                        (min_x.is_finite() && min_y.is_finite() && w.is_finite() && h.is_finite())
                            .then_some([min_x, min_y, w, h])
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else {
                let segs = if rx <= 2.0 && ry <= 2.0 { 12 } else { 48 };
                let pts: Vec<(f32, f32)> = unit_circle(segs)
                    .iter()
                    .map(|&(ux, uy)| apply(&m, (cx + ux * rx, cy + uy * ry)))
                    .collect();
                if pts.iter().all(|&(x, y)| x.is_finite() && y.is_finite()) {
                    pts_bbox(&pts).filter(|b| b.iter().all(|v| v.is_finite()))
                } else {
                    None
                }
            }
        }
        "line" => {
            let p1 = apply(
                &m,
                (
                    attr_f(tree, id, "x1").unwrap_or(0.0),
                    attr_f(tree, id, "y1").unwrap_or(0.0),
                ),
            );
            let p2 = apply(
                &m,
                (
                    attr_f(tree, id, "x2").unwrap_or(0.0),
                    attr_f(tree, id, "y2").unwrap_or(0.0),
                ),
            );
            pts_bbox(&[p1, p2])
        }
        "polyline" | "polygon" => {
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
            let mut min_x = f32::INFINITY;
            let mut min_y = f32::INFINITY;
            let mut max_x = f32::NEG_INFINITY;
            let mut max_y = f32::NEG_INFINITY;
            for p in pts {
                let (mx, my) = apply(&m, p);
                min_x = min_x.min(mx);
                min_y = min_y.min(my);
                max_x = max_x.max(mx);
                max_y = max_y.max(my);
            }
            Some([min_x, min_y, max_x - min_x, max_y - min_y])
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
            let mut acc: Option<[f32; 4]> = None;
            for sp in &subpaths {
                if let Some(b) = pts_bbox(&sp.pts) {
                    acc = Some(union_bbox(acc, b));
                }
            }
            acc
        }
        "image" => {
            rect_box_mapped(tree, id, &m, view_box_extent, ctx.doc_vp, cur_fs).map(|(bb, loc)| {
                if rotated {
                    node_local.insert(id, (loc, m));
                }
                bb
            })
        }
        "foreignObject" => layout_foreign_object_with(
            tree,
            style_of,
            id,
            &m,
            view_box_extent,
            ctx.doc_vp,
            cur_fs,
            node_boxes,
            node_local,
        ),
        "use" => href_fragment_id(tree, id)
            .and_then(|fid| find_element_by_id(tree, &fid))
            .and_then(|target| {
                if target == id || budget.active_use_targets.contains(&target) {
                    return None;
                }
                let ux = len_x("x").unwrap_or(0.0);
                let uy = len_y("y").unwrap_or(0.0);
                let mut uctx = next;
                if ux != 0.0 || uy != 0.0 {
                    uctx.m = mul(&uctx.m, &[1.0, 0.0, 0.0, 1.0, ux, uy]);
                }
                let mut scratch_boxes = Vec::new();
                let mut scratch_local = HashMap::new();
                budget.active_use_targets.push(target);
                let res = walk_geom_only(
                    tree,
                    style_of,
                    fonts,
                    root,
                    target,
                    uctx,
                    &mut scratch_boxes,
                    &mut scratch_local,
                    budget,
                    depth + 1,
                );
                budget.active_use_targets.pop();
                res
            }),
        "text" => layout_svg_text_geom_only(
            tree, style_of, fonts, id, &m, cur_fs, bold, node_boxes, node_local,
        ),
        _ => {
            let mut acc: Option<[f32; 4]> = None;
            for child in tree.children(id) {
                if budget.remaining_visits == 0 {
                    break;
                }
                if let Some(cb) = walk_geom_only(
                    tree,
                    style_of,
                    fonts,
                    root,
                    child,
                    next,
                    node_boxes,
                    node_local,
                    budget,
                    depth + 1,
                ) {
                    acc = Some(union_bbox(acc, cb));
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

/// Compute document-space bounding boxes and local transforms for all visual
/// descendants of `svg_root` without allocating `SvgOp`s, markers, stroke
/// paths, or paint items — matching `collect/box_paint.rs:256-387` bit-for-bit.
pub fn compute_svg_descendant_geoms<'a>(
    tree: &DomTree,
    style_of: &dyn Fn(NodeId) -> Option<&'a ComputedStyle>,
    fonts: &FontBook,
    svg_root: NodeId,
    svg_local_rect: Rect,
    svg_xf: [f32; 6],
    doc_vp: (f32, f32),
) -> SvgDescendantGeoms {
    let child_xf = Xf {
        a: svg_xf[0],
        b: svg_xf[1],
        c: svg_xf[2],
        d: svg_xf[3],
        e: svg_xf[4],
        f: svg_xf[5],
    };
    let prebake = child_xf.is_diagonal();
    let bg_rect = if prebake {
        child_xf.map_rect(svg_local_rect)
    } else {
        svg_local_rect
    };
    let st = style_of(svg_root);
    let root_zoom = st
        .map(|s| s.zoom_accum)
        .filter(|z| z.is_finite() && *z > 0.0)
        .unwrap_or(1.0);
    let xf_scale = if prebake {
        (child_xf.a.abs() * child_xf.d.abs()).sqrt()
    } else {
        1.0
    };
    let raw_user_scale = root_zoom * xf_scale;
    let user_scale = if raw_user_scale.is_finite() && raw_user_scale > 0.0 {
        raw_user_scale
    } else {
        1.0
    };
    let side_px = |l: &Option<Length>, base: f32| match l {
        Some(Length::Px(v)) if v.is_finite() => *v,
        Some(Length::Percent(p)) if p.is_finite() => p * base / 100.0,
        _ => 0.0,
    };
    let has_b = st.is_some_and(|s| s.border_style.is_some());
    let bl = if has_b {
        st.map_or(0.0, |s| side_px(&s.border_width.left, bg_rect.width))
    } else {
        0.0
    };
    let br = if has_b {
        st.map_or(0.0, |s| side_px(&s.border_width.right, bg_rect.width))
    } else {
        0.0
    };
    let bt = if has_b {
        st.map_or(0.0, |s| side_px(&s.border_width.top, bg_rect.height))
    } else {
        0.0
    };
    let bb = if has_b {
        st.map_or(0.0, |s| side_px(&s.border_width.bottom, bg_rect.height))
    } else {
        0.0
    };
    let pl = st.map_or(0.0, |s| side_px(&s.padding.left, bg_rect.width));
    let pr = st.map_or(0.0, |s| side_px(&s.padding.right, bg_rect.width));
    let pt = st.map_or(0.0, |s| side_px(&s.padding.top, bg_rect.height));
    let pb = st.map_or(0.0, |s| side_px(&s.padding.bottom, bg_rect.height));
    let content_rect = Rect {
        x: bg_rect.x + bl + pl,
        y: bg_rect.y + bt + pt,
        width: (bg_rect.width - bl - br - pl - pr).max(0.0),
        height: (bg_rect.height - bt - bb - pt - pb).max(0.0),
    };
    let vp_unzoomed = (
        content_rect.width / root_zoom,
        content_rect.height / root_zoom,
    );
    let view_box = tree
        .with_node(svg_root, |n| n.get_attribute("viewBox").map(str::to_string))
        .flatten()
        .and_then(|v| parse_view_box(&v));
    let root_fs = st
        .and_then(|s| s.font_size)
        .map(|fs| fs / root_zoom)
        .unwrap_or(16.0);
    let extent = view_box.map(|(_, _, w, h)| (w, h)).unwrap_or(vp_unzoomed);
    let ctx = GeomCtx {
        m: IDENTITY,
        view_box_extent: Some(extent),
        doc_vp,
        font_size: root_fs,
        bold: st.and_then(|s| s.font_weight).is_some_and(|w| w >= 600),
    };
    let mut node_boxes = Vec::new();
    let mut node_local = HashMap::new();
    let mut budget = GeomBudget {
        remaining_visits: MAX_SVG_VISITS,
        active_use_targets: Vec::new(),
    };
    walk_geom_only(
        tree,
        style_of,
        fonts,
        svg_root,
        svg_root,
        ctx,
        &mut node_boxes,
        &mut node_local,
        &mut budget,
        0,
    );

    let (s, vbx, vby, ox, oy) = match view_box {
        Some((vx, vy, vw, vh)) if vw > 0.0 && vh > 0.0 => {
            let s = (content_rect.width / vw).min(content_rect.height / vh);
            (
                s,
                vx,
                vy,
                content_rect.x + (content_rect.width - vw * s) / 2.0,
                content_rect.y + (content_rect.height - vh * s) / 2.0,
            )
        }
        _ => (user_scale, 0.0, 0.0, content_rect.x, content_rect.y),
    };
    let mut out = SvgDescendantGeoms {
        rects: FxHashMap::with_capacity_and_hasher(node_boxes.len(), Default::default()),
        local_geom: FxHashMap::with_capacity_and_hasher(node_boxes.len(), Default::default()),
    };
    for &(cid, [ux, uy, uw, uh]) in &node_boxes {
        if let Some(&([lx, ly, lw, lh], lm)) = node_local.get(&cid) {
            let vb_xf = Xf {
                a: s,
                b: 0.0,
                c: 0.0,
                d: s,
                e: ox - vbx * s,
                f: oy - vby * s,
            };
            let loc_xf = Xf {
                a: lm[0],
                b: lm[1],
                c: lm[2],
                d: lm[3],
                e: lm[4],
                f: lm[5],
            };
            let full_xf = if prebake {
                Xf::compose(vb_xf, loc_xf)
            } else {
                Xf::compose(Xf::compose(child_xf, vb_xf), loc_xf)
            };
            let loc_r = Rect {
                x: lx,
                y: ly,
                width: lw,
                height: lh,
            };
            let screen_r = full_xf.map_rect(loc_r);
            out.rects.insert(cid, screen_r);
            out.local_geom.insert(cid, (loc_r, full_xf.to_array()));
        } else {
            let local_r = Rect {
                x: ox + (ux - vbx) * s,
                y: oy + (uy - vby) * s,
                width: uw * s,
                height: uh * s,
            };
            let screen_r = if prebake {
                local_r
            } else {
                child_xf.map_rect(local_r)
            };
            out.rects.insert(cid, screen_r);
            out.local_geom
                .insert(cid, (screen_r, [1.0, 0.0, 0.0, 1.0, 0.0, 0.0]));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn circle_and_ellipse_reject_non_finite_or_overflowing_geometry() {
        let html = r#"<!doctype html><html><body>
            <svg id="s" width="100" height="100">
                <circle id="c_ok" cx="50" cy="50" r="10" />
                <circle id="c_nan" cx="50" cy="50" r="NaN" />
                <circle id="c_inf" cx="50" cy="50" r="Infinity" />
                <circle id="c_ovf" cx="3e38" cy="0" r="3e38" />
                <circle id="c_rot_ovf" cx="3e38" cy="0" r="3e38" transform="rotate(30)" />
                <circle id="c_scale_ovf" cx="10" cy="10" r="1e30" transform="scale(1e20)" />
                <ellipse id="e_ok" cx="20" cy="30" rx="5" ry="10" />
                <ellipse id="e_nan" cx="20" cy="30" rx="NaN" ry="10" />
                <ellipse id="e_inf" cx="20" cy="30" rx="5" ry="Infinity" />
                <ellipse id="e_ovf" cx="3e38" cy="3e38" rx="3e38" ry="3e38" />
                <ellipse id="e_rot_ovf" cx="3e38" cy="3e38" rx="3e38" ry="3e38" transform="rotate(45)" />
            </svg>
        </body></html>"#;
        let tree = diting_dom::parse_html(html);
        let svg = tree.get_element_by_id("s").unwrap();
        let fonts = crate::diting_fonts::font_book();
        let geoms = compute_svg_descendant_geoms(
            &tree,
            &|_| None,
            &fonts,
            svg,
            Rect {
                x: 0.0,
                y: 0.0,
                width: 100.0,
                height: 100.0,
            },
            IDENTITY,
            (800.0, 600.0),
        );

        let c_ok = tree.get_element_by_id("c_ok").unwrap();
        let e_ok = tree.get_element_by_id("e_ok").unwrap();
        let rc = geoms.rects.get(&c_ok).expect("finite circle has rect");
        assert!((rc.x - 40.0).abs() < 0.01 && (rc.width - 20.0).abs() < 0.01);
        let re = geoms.rects.get(&e_ok).expect("finite ellipse has rect");
        assert!((re.x - 15.0).abs() < 0.01 && (re.height - 20.0).abs() < 0.01);

        for bad_id in [
            "c_nan",
            "c_inf",
            "c_ovf",
            "c_rot_ovf",
            "c_scale_ovf",
            "e_nan",
            "e_inf",
            "e_ovf",
            "e_rot_ovf",
        ] {
            let nid = tree.get_element_by_id(bad_id).unwrap();
            assert!(
                !geoms.rects.contains_key(&nid),
                "non-finite/overflowing SVG shape '{bad_id}' must be rejected cleanly"
            );
        }
    }
}
