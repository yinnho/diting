//! SVG geometry, length/unit parsing, and element bounding-box helpers.

use std::collections::HashMap;

use diting_css::{Color, ComputedStyle, FontStyle, Length, SvgPaint};
use diting_dom::tree::{DomTree, NodeId};

use super::{
    IDENTITY, SvgOp, TextAnchor, apply, attr_f, mul, parse_path, parse_transform, scale_of,
};
#[cfg(test)]
use super::{SvgAttrLen, parse_svg_attr_len};
use crate::FontBook;
use crate::solve_fixup::StyleLookup;

/// Strip at most one trailing ASCII-case-insensitive `"px"` suffix.
pub(super) fn strip_single_px_suffix(s: &str) -> &str {
    if s.len() >= 2 && s.as_bytes()[s.len() - 2..].eq_ignore_ascii_case(b"px") {
        &s[..s.len() - 2]
    } else {
        s
    }
}

/// Parse an SVG length that may be a bare number, `px`, or `%` (resolved
/// against `pct_base`).
pub(super) fn parse_svg_len_pct(raw: &str, pct_base: f32) -> Option<f32> {
    let s = raw.trim();
    if let Some(p) = s.strip_suffix('%') {
        let v = p.trim().parse::<f32>().ok()?;
        let out = v * pct_base / 100.0;
        return (v.is_finite() && out.is_finite()).then_some(out);
    }
    let v = strip_single_px_suffix(s).trim().parse::<f32>().ok()?;
    v.is_finite().then_some(v)
}

/// Parse an SVG `font-size` attribute (bare number, `px`, `em`, `rem`, `%`).
pub(super) fn parse_svg_font_size(raw: &str, parent_fs: f32, root_fs: f32) -> Option<f32> {
    let s = raw.trim();
    let low = s.to_ascii_lowercase();
    let val = if let Some(n) = low.strip_suffix("rem") {
        n.trim().parse::<f32>().ok().map(|v| v * root_fs)
    } else if let Some(n) = low.strip_suffix("em") {
        n.trim().parse::<f32>().ok().map(|v| v * parent_fs)
    } else if let Some(n) = low.strip_suffix('%') {
        n.trim().parse::<f32>().ok().map(|v| v * parent_fs / 100.0)
    } else if let Some(n) = low.strip_suffix("px") {
        n.trim().parse::<f32>().ok()
    } else {
        low.parse::<f32>().ok()
    }?;
    (val.is_finite() && val >= 0.0).then_some(val)
}

/// Parse `stroke-dasharray` allowing `%` tokens (resolved against normalized
/// SVG viewport diagonal `pct_base`).
pub(super) fn parse_svg_dasharray_pct(raw: &str, pct_base: f32) -> Option<Vec<f32>> {
    let v = raw.trim();
    if v.eq_ignore_ascii_case("none") {
        return None;
    }
    let out: Vec<f32> = v
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|t| !t.is_empty())
        .filter_map(|t| parse_svg_len_pct(t, pct_base))
        .filter(|n| *n >= 0.0)
        .collect();
    (!out.is_empty() && out.iter().any(|n| *n > 0.0)).then_some(out)
}

/// Axis-aligned bounding box `[x, y, width, height]` of a point set.
pub(super) fn pts_bbox(pts: &[(f32, f32)]) -> Option<[f32; 4]> {
    let first = *pts.first()?;
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (first.0, first.1, first.0, first.1);
    for &(x, y) in &pts[1..] {
        min_x = min_x.min(x);
        min_y = min_y.min(y);
        max_x = max_x.max(x);
        max_y = max_y.max(y);
    }
    Some([min_x, min_y, max_x - min_x, max_y - min_y])
}

/// Bounding box over multiple subpaths.
pub(super) fn subpaths_bbox(polys: &[Vec<(f32, f32)>]) -> Option<[f32; 4]> {
    let mut acc: Option<[f32; 4]> = None;
    for poly in polys {
        if let Some(b) = pts_bbox(poly) {
            acc = Some(union_bbox(acc, b));
        }
    }
    acc
}

/// Union of an optional existing bounding box with a new `[x, y, w, h]`.
pub(super) fn union_bbox(acc: Option<[f32; 4]>, b: [f32; 4]) -> [f32; 4] {
    match acc {
        None => b,
        Some(a) => {
            let x0 = a[0].min(b[0]);
            let y0 = a[1].min(b[1]);
            let x1 = (a[0] + a[2]).max(b[0] + b[2]);
            let y1 = (a[1] + a[3]).max(b[1] + b[3]);
            [x0, y0, x1 - x0, y1 - y0]
        }
    }
}

/// Bounding box of an SVG `<text>` run in SVG user units.
pub(super) fn text_bbox(
    fonts: &FontBook,
    content: &str,
    tx: f32,
    ty: f32,
    anchor: TextAnchor,
    font_size: f32,
    bold: bool,
) -> [f32; 4] {
    if !font_size.is_finite() || font_size <= 0.0 || content.is_empty() {
        return [tx, ty, 0.0, 0.0];
    }
    let w = fonts.advance_width(content, font_size, bold, false, None);
    let (ascent, height) = crate::web_fonts::try_metrics(font_size).unwrap_or_else(|| match fonts
        .metrics(font_size, bold)
    {
        Some(m) => {
            let h = fonts
                .normal_line_height(font_size, bold)
                .max(m.ascent + m.descent);
            (m.ascent, h)
        }
        None => (font_size * 0.8, font_size * 1.2),
    });
    let x_off = match anchor {
        TextAnchor::Start => 0.0,
        TextAnchor::Middle => -w / 2.0,
        TextAnchor::End => -w,
    };
    // Quantize to 1/64 px (exact binary fractions in f32/f64, matching Blink
    // LayoutUnit) so `getBoxQuads()[0].getBounds()` (`max - min`) agrees
    // bit-for-bit with `getBoundingClientRect()` without 1-ULP subtraction drift.
    let q = |v: f32| (v * 64.0).round() / 64.0;
    [q(tx + x_off), q(ty - ascent), q(w), q(height)]
}

/// Find the first element in `tree` whose `id` attribute matches `target_id`.
pub(super) fn find_element_by_id(tree: &DomTree, target_id: &str) -> Option<NodeId> {
    if target_id.is_empty() {
        return None;
    }
    let mut stack = vec![tree.document()];
    while let Some(nid) = stack.pop() {
        let hit = tree
            .with_node(nid, |n| n.get_attribute("id") == Some(target_id))
            .unwrap_or(false);
        if hit {
            return Some(nid);
        }
        let kids = tree.children(nid);
        for c in kids.into_iter().rev() {
            stack.push(c);
        }
    }
    None
}

/// Extract a local fragment target (`#id`) from `href` or `xlink:href`.
pub(super) fn href_fragment_id(tree: &DomTree, id: NodeId) -> Option<String> {
    let raw = tree
        .with_node(id, |n| {
            n.get_attribute("href")
                .or_else(|| n.get_attribute("xlink:href"))
                .map(str::to_string)
        })
        .flatten()?;
    let frag = raw.trim().strip_prefix('#')?;
    (!frag.is_empty()).then(|| frag.to_string())
}

/// Parse an SVG length supporting bare numbers, `px`, `%`, `em`, `rem`,
/// `vw`, `vh`, `vmin`, and `vmax`.
pub(super) fn parse_svg_len_vp(
    raw: &str,
    pct_base: f32,
    doc_vp: (f32, f32),
    font_size: f32,
) -> Option<f32> {
    let s = raw.trim();
    if let Some(p) = s.strip_suffix('%') {
        let v = p.trim().parse::<f32>().ok()?;
        let out = v * pct_base / 100.0;
        return (v.is_finite() && out.is_finite()).then_some(out);
    }
    let low = s.to_ascii_lowercase();
    let val = if let Some(n) = low.strip_suffix("vmin") {
        n.trim()
            .parse::<f32>()
            .ok()
            .map(|v| v * doc_vp.0.min(doc_vp.1) / 100.0)
    } else if let Some(n) = low.strip_suffix("vmax") {
        n.trim()
            .parse::<f32>()
            .ok()
            .map(|v| v * doc_vp.0.max(doc_vp.1) / 100.0)
    } else if let Some(n) = low.strip_suffix("vw") {
        n.trim().parse::<f32>().ok().map(|v| v * doc_vp.0 / 100.0)
    } else if let Some(n) = low.strip_suffix("vh") {
        n.trim().parse::<f32>().ok().map(|v| v * doc_vp.1 / 100.0)
    } else if let Some(n) = low.strip_suffix("rem") {
        n.trim().parse::<f32>().ok().map(|v| v * 16.0)
    } else if let Some(n) = low.strip_suffix("em") {
        n.trim().parse::<f32>().ok().map(|v| v * font_size)
    } else {
        strip_single_px_suffix(s).trim().parse::<f32>().ok()
    }?;
    val.is_finite().then_some(val)
}

/// Parse an SVG coordinate/dimension attribute with optional `%` or CSS viewport/font units.
pub(super) fn attr_len_vp(
    tree: &DomTree,
    id: NodeId,
    name: &str,
    pct_base: f32,
    doc_vp: (f32, f32),
    font_size: f32,
) -> Option<f32> {
    let raw = tree
        .with_node(id, |n| n.get_attribute(name).map(str::to_string))
        .flatten()?;
    parse_svg_len_vp(&raw, pct_base, doc_vp, font_size)
}

/// Compute mapped bounding box (and optional pre-transform local box) for a
/// rectangular SVG element (`<image>`, `<foreignObject>`).
pub(super) fn rect_box_mapped(
    tree: &DomTree,
    id: NodeId,
    m: &[f32; 6],
    view_box_extent: Option<(f32, f32)>,
    doc_vp: (f32, f32),
    font_size: f32,
) -> Option<([f32; 4], [f32; 4])> {
    let (vb_w, vb_h) = view_box_extent.unwrap_or((0.0, 0.0));
    let x = attr_len_vp(tree, id, "x", vb_w, doc_vp, font_size).unwrap_or(0.0);
    let y = attr_len_vp(tree, id, "y", vb_h, doc_vp, font_size).unwrap_or(0.0);
    let w = attr_len_vp(tree, id, "width", vb_w, doc_vp, font_size).unwrap_or(0.0);
    let h = attr_len_vp(tree, id, "height", vb_h, doc_vp, font_size).unwrap_or(0.0);
    if !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 {
        return None;
    }
    let corners = [
        apply(m, (x, y)),
        apply(m, (x + w, y)),
        apply(m, (x + w, y + h)),
        apply(m, (x, y + h)),
    ];
    Some((pts_bbox(&corners)?, [x, y, w, h]))
}

/// Layout simple HTML children inside an SVG `<foreignObject>` box so CSSOM
/// `getBoundingClientRect` and `elementsFromPoint` see the hosted HTML subtree.
#[allow(clippy::too_many_arguments)] // SVG foreignObject layout forwards borrowed DOM, styles, fonts, and transforms
pub(super) fn layout_foreign_object<S: StyleLookup>(
    tree: &DomTree,
    styles: &S,
    id: NodeId,
    m: &[f32; 6],
    view_box_extent: Option<(f32, f32)>,
    doc_vp: (f32, f32),
    font_size: f32,
    node_boxes: &mut Vec<(NodeId, [f32; 4])>,
    node_local: &mut HashMap<NodeId, ([f32; 4], [f32; 6])>,
) -> Option<[f32; 4]> {
    layout_foreign_object_with(
        tree,
        &|nid| styles.get_style(&nid),
        id,
        m,
        view_box_extent,
        doc_vp,
        font_size,
        node_boxes,
        node_local,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn layout_foreign_object_with<'a>(
    tree: &DomTree,
    style_of: &dyn Fn(NodeId) -> Option<&'a ComputedStyle>,
    id: NodeId,
    m: &[f32; 6],
    view_box_extent: Option<(f32, f32)>,
    doc_vp: (f32, f32),
    font_size: f32,
    node_boxes: &mut Vec<(NodeId, [f32; 4])>,
    node_local: &mut HashMap<NodeId, ([f32; 4], [f32; 6])>,
) -> Option<[f32; 4]> {
    let (fo_bb, [fx, fy, fw, fh]) =
        rect_box_mapped(tree, id, m, view_box_extent, doc_vp, font_size)?;
    if m[1] != 0.0 || m[2] != 0.0 {
        node_local.insert(id, ([fx, fy, fw, fh], *m));
    }
    fn resolve_dim(l: &Option<Length>, base: f32) -> Option<f32> {
        match l {
            Some(Length::Px(v)) if v.is_finite() => Some(*v),
            Some(Length::Percent(p)) if p.is_finite() => Some(p * base / 100.0),
            Some(Length::Calc { percent, px }) => Some(percent * base / 100.0 + px),
            _ => None,
        }
    }
    #[allow(clippy::too_many_arguments)] // Recursive HTML walk inside foreignObject carrying transform and clip state
    fn walk_fo_html<'a>(
        tree: &DomTree,
        style_of: &dyn Fn(NodeId) -> Option<&'a ComputedStyle>,
        parent: NodeId,
        px: f32,
        py: f32,
        pw: f32,
        ph: f32,
        m: &[f32; 6],
        doc_vp: (f32, f32),
        font_size: f32,
        node_boxes: &mut Vec<(NodeId, [f32; 4])>,
        node_local: &mut HashMap<NodeId, ([f32; 4], [f32; 6])>,
        depth: usize,
    ) {
        if depth >= 32 {
            return;
        }
        let mut cursor_y = py;
        for child in tree.children(parent) {
            let is_el = tree
                .with_node(child, |n| n.as_element().is_some())
                .unwrap_or(false);
            if !is_el {
                continue;
            }
            let cs = style_of(child);
            if cs.and_then(|s| s.display) == Some(diting_css::Display::None) {
                continue;
            }
            let ml = cs
                .and_then(|s| resolve_dim(&s.margin.left, pw))
                .unwrap_or(0.0);
            let mr = cs
                .and_then(|s| resolve_dim(&s.margin.right, pw))
                .unwrap_or(0.0);
            let mt = cs
                .and_then(|s| resolve_dim(&s.margin.top, ph))
                .unwrap_or(0.0);
            let mb = cs
                .and_then(|s| resolve_dim(&s.margin.bottom, ph))
                .unwrap_or(0.0);
            let cw = cs
                .and_then(|s| resolve_dim(&s.width, pw))
                .or_else(|| attr_len_vp(tree, child, "width", pw, doc_vp, font_size))
                .unwrap_or((pw - ml - mr).max(0.0));
            let ch = cs
                .and_then(|s| resolve_dim(&s.height, ph))
                .or_else(|| attr_len_vp(tree, child, "height", ph, doc_vp, font_size))
                .unwrap_or(0.0);
            let cx = px + ml;
            let cy = cursor_y + mt;
            if cw > 0.0 && ch > 0.0 {
                let corners = [
                    apply(m, (cx, cy)),
                    apply(m, (cx + cw, cy)),
                    apply(m, (cx + cw, cy + ch)),
                    apply(m, (cx, cy + ch)),
                ];
                if let Some(bb) = pts_bbox(&corners) {
                    node_boxes.push((child, bb));
                    // Always record pre-viewBox local CSS box for hosted
                    // foreignObject children (e.g. `<svg id="foreign-svg">`
                    // observed by ResizeObserver).
                    node_local.insert(child, ([cx, cy, cw, ch], *m));
                }
            }
            walk_fo_html(
                tree,
                style_of,
                child,
                cx,
                cy,
                cw,
                if ch > 0.0 { ch } else { ph },
                m,
                doc_vp,
                font_size,
                node_boxes,
                node_local,
                depth + 1,
            );
            cursor_y = cy + ch + mb;
        }
    }
    walk_fo_html(
        tree, style_of, id, fx, fy, fw, fh, m, doc_vp, font_size, node_boxes, node_local, 0,
    );
    Some(fo_bb)
}

/// Resolve an SVG text element's effective font-family (CSS > attr > ancestor).
///
/// CSS `font-family` is inherited, so comparing `style_of(nid)` against
/// `style_of(parent)` prevents an inherited ancestor rule (such as `html { font-family: ... }`)
/// from shadowing an SVG `font-family="..."` presentation attribute on `nid` or a closer ancestor.
pub(super) fn svg_font_family<'a>(
    tree: &DomTree,
    style_of: &dyn Fn(NodeId) -> Option<&'a ComputedStyle>,
    id: NodeId,
) -> Option<String> {
    let mut cur = Some(id);
    while let Some(nid) = cur {
        let parent = tree.with_node(nid, |n| n.parent).flatten();
        let own_css = style_of(nid).and_then(|s| s.font_family.as_deref());
        let parent_css = parent
            .and_then(style_of)
            .and_then(|s| s.font_family.as_deref());
        if let Some(f) = own_css
            && own_css != parent_css
        {
            return Some(f.to_string());
        }
        if let Some(attr) = tree
            .with_node(nid, |n| n.get_attribute("font-family").map(str::to_string))
            .flatten()
            && !attr.trim().is_empty()
        {
            return Some(attr);
        }
        cur = parent;
    }
    style_of(id)
        .and_then(|s| s.font_family.as_deref())
        .map(str::to_string)
}

/// Measure a run with web font binding and map its local bbox through `m`.
#[allow(clippy::too_many_arguments)] // SVG text run measurement takes font metrics, spacing, and scale params
pub(super) fn measure_svg_run(
    fonts: &FontBook,
    fams: Option<&str>,
    content: &str,
    x: f32,
    y: f32,
    anchor: TextAnchor,
    user_fs: f32,
    bold: bool,
    m: &[f32; 6],
) -> ([f32; 4], [f32; 4], f32) {
    let run = || {
        let local = text_bbox(fonts, content, x, y, anchor, user_fs, bold);
        let corners = [
            apply(m, (local[0], local[1])),
            apply(m, (local[0] + local[2], local[1])),
            apply(m, (local[0] + local[2], local[1] + local[3])),
            apply(m, (local[0], local[1] + local[3])),
        ];
        let mapped = pts_bbox(&corners).unwrap_or(local);
        (mapped, local, local[2])
    };
    if let Some(f) = fams {
        let weight = if bold { 700.0 } else { 400.0 };
        crate::web_fonts::with_resolved_web_font(f, weight, FontStyle::Normal, 100.0, run)
    } else {
        run()
    }
}

/// Parse an SVG `color` presentation attribute, ignoring `inherit` /
/// `currentColor` (which defer to the inherited context color).
pub(super) fn elem_attr_color(tree: &DomTree, id: NodeId) -> Option<Color> {
    let raw = tree
        .with_node(id, |n| n.get_attribute("color").map(str::to_string))
        .flatten()?;
    let v = raw.trim();
    if v.eq_ignore_ascii_case("currentColor") || v.eq_ignore_ascii_case("inherit") {
        return None;
    }
    diting_css::parse_color(v)
}

/// Walk `start` and its DOM ancestors to resolve the inherited CSS/SVG `color`
/// for inline `<svg>` `currentColor` resolution (CSS `color` > SVG `color`
/// attribute > opaque black default).
pub(super) fn resolve_svg_ancestor_color<S: StyleLookup>(
    tree: &DomTree,
    styles: &S,
    start: NodeId,
) -> Color {
    let mut cur = Some(start);
    while let Some(nid) = cur {
        if let Some(c) = styles.get_style(&nid).and_then(|s| s.color) {
            return c;
        }
        if let Some(c) = elem_attr_color(tree, nid) {
            return c;
        }
        cur = tree.with_node(nid, |n| n.parent).flatten();
    }
    Color(0, 0, 0, 255)
}

/// Resolve an SVG element's effective `color` for `currentColor`:
/// own CSS `color` declaration > own `color` presentation attribute >
/// inherited `Ctx.color` (handles ancestor HTML `style="color:..."`,
/// `<g color="...">`, `<g style="color:...">`, `<use>` clones, and partial
/// style maps).
pub(super) fn resolve_elem_color<S: StyleLookup>(
    tree: &DomTree,
    styles: &S,
    id: NodeId,
    inherited: Color,
) -> Color {
    let own_css = styles.get_style(&id).and_then(|s| s.color);
    let parent_css = tree
        .with_node(id, |n| n.parent)
        .flatten()
        .and_then(|p| styles.get_style(&p))
        .and_then(|s| s.color);
    if let Some(c) = own_css
        && Some(c) != parent_css
    {
        return c;
    }
    if let Some(c) = elem_attr_color(tree, id) {
        return c;
    }
    if parent_css.is_none()
        && let Some(c) = own_css
    {
        return c;
    }
    inherited
}

/// Layout and emit ops/boxes for an SVG `<text>` element including direct text
/// runs, `<tspan>`, and `<textPath>` descendants.
#[allow(clippy::too_many_arguments)] // SVG text layout takes DOM, styles, font book, transform, and paint sink
pub(super) fn layout_svg_text<S: StyleLookup>(
    tree: &DomTree,
    styles: &S,
    fonts: &FontBook,
    id: NodeId,
    m: &[f32; 6],
    user_fs: f32,
    bold: bool,
    fill_rgba: Option<[u8; 4]>,
    inherited_fill: Option<SvgPaint>,
    cur_color: Color,
    group_opacity: f32,
    ops: &mut Vec<SvgOp>,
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
    let text_fams = svg_font_family(tree, &|nid| styles.get_style(&nid), id);
    let k = scale_of(m);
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
            if let Some(c) = fill_rgba.filter(|c| c[3] > 0) {
                let (tx, ty) = apply(m, (cur_x, cur_y));
                ops.push(SvgOp::Text {
                    content: raw_text,
                    x: tx,
                    y: ty,
                    anchor,
                    font_size: user_fs * k,
                    bold,
                    color: c,
                });
            }
            cur_x += adv;
            continue;
        }
        let ctag = tree
            .with_node(child, |n| n.as_element().map(|e| e.local.to_string()))
            .flatten();
        match ctag.as_deref() {
            Some("tspan") => {
                let c_cs = styles.get_style(&child);
                if c_cs.and_then(|s| s.display) == Some(diting_css::Display::None) {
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
                let p_css_fs = styles.get_style(&id).and_then(|s| s.font_size);
                let c_fs = tree
                    .with_node(child, |n| n.get_attribute("font-size").map(str::to_string))
                    .flatten()
                    .and_then(|v| parse_svg_font_size(&v, user_fs, 16.0))
                    .or_else(|| {
                        c_cs.and_then(|s| s.font_size)
                            .filter(|fs| Some(*fs) != p_css_fs)
                    })
                    .unwrap_or(user_fs);
                let c_fams = svg_font_family(tree, &|nid| styles.get_style(&nid), child);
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
                let c_color = resolve_elem_color(tree, styles, child, cur_color);
                let c_fill_paint = c_cs
                    .and_then(|s| s.svg_fill)
                    .or_else(|| {
                        tree.with_node(child, |n| n.get_attribute("fill").map(str::to_string))
                            .flatten()
                            .and_then(|v| super::attr_paint(&v))
                    })
                    .or(inherited_fill);
                let tspan_rgba = if c_cs.and_then(|s| s.svg_fill).is_some()
                    || tree
                        .with_node(child, |n| n.get_attribute("fill").is_some())
                        .unwrap_or(false)
                    || c_color != cur_color
                {
                    let mut c = c_fill_paint
                        .map(|p| super::rgba(p, Some(c_color)))
                        .unwrap_or([0, 0, 0, 255]);
                    let fill_op = attr_f(tree, child, "fill-opacity")
                        .filter(|o| o.is_finite())
                        .unwrap_or(1.0)
                        .clamp(0.0, 1.0);
                    c[3] = (c[3] as f32 * group_opacity * fill_op).round() as u8;
                    Some(c)
                } else {
                    fill_rgba
                };
                if let Some(c) = tspan_rgba.filter(|c| c[3] > 0) {
                    let (tx, ty) = apply(&cm, (cur_x, cur_y));
                    ops.push(SvgOp::Text {
                        content,
                        x: tx,
                        y: ty,
                        anchor,
                        font_size: c_fs * scale_of(&cm),
                        bold,
                        color: c,
                    });
                }
                cur_x += adv;
            }
            Some("textPath") => {
                let c_cs = styles.get_style(&child);
                if c_cs.and_then(|s| s.display) == Some(diting_css::Display::None) {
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
                let c_fams = svg_font_family(tree, &|nid| styles.get_style(&nid), child);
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
                if let Some(c) = fill_rgba.filter(|c| c[3] > 0) {
                    let (tx, ty) = apply(m, (px, py));
                    ops.push(SvgOp::Text {
                        content,
                        x: tx,
                        y: ty,
                        anchor,
                        font_size: user_fs * k,
                        bold,
                        color: c,
                    });
                }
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

/// True if `(px, py)` lies within `half_w` of any polyline segment.
pub fn point_near_polylines(polylines: &[Vec<(f32, f32)>], px: f32, py: f32, half_w: f32) -> bool {
    let thresh_sq = half_w * half_w;
    for poly in polylines {
        for seg in poly.windows(2) {
            let (ax, ay) = seg[0];
            let (bx, by) = seg[1];
            let dx = bx - ax;
            let dy = by - ay;
            let len_sq = dx * dx + dy * dy;
            let t = if len_sq > 0.0 {
                (((px - ax) * dx + (py - ay) * dy) / len_sq).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let cx = ax + t * dx;
            let cy = ay + t * dy;
            let d2 = (px - cx) * (px - cx) + (py - cy) * (py - cy);
            if d2 <= thresh_sq {
                return true;
            }
        }
    }
    false
}

/// Normalized SVG viewport diagonal for `%` stroke/dash lengths:
/// `sqrt((w^2 + h^2) / 2)`. Uses `hypot` to avoid `w*w` f32 overflow.
pub(super) fn normalized_diag(w: f32, h: f32) -> f32 {
    if !w.is_finite() || !h.is_finite() {
        return 0.0;
    }
    let d = w.hypot(h) / std::f32::consts::SQRT_2;
    if d.is_finite() { d } else { 0.0 }
}

#[cfg(test)]
mod round47_tests {
    use super::*;

    #[test]
    fn svg_geom_rejects_overflow_and_double_px_and_large_diag() {
        assert_eq!(parse_svg_attr_len("1e38in", 16.0), SvgAttrLen::Missing);
        assert_eq!(parse_svg_len_pct("1e38%", 1000.0), None);
        assert_eq!(parse_svg_len_pct("10PX", 100.0), Some(10.0));
        assert_eq!(parse_svg_len_pct("10pxpx", 100.0), None);
        let d = normalized_diag(1e20, 1e20);
        assert!(d.is_finite() && d > 0.0);
    }
}
