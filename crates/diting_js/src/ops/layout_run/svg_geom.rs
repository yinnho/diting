//! Geometry-only SVG descendant lookup cache, warm iframe paint-upgrade reuse,
//! and O(style_tags)/single-borrow helpers for `scroll_into_view_plan`.

#[cfg(feature = "screenshot")]
use std::cell::RefCell;
#[cfg(feature = "screenshot")]
use std::collections::HashMap;
#[cfg(feature = "screenshot")]
use std::rc::Rc;

#[cfg(feature = "screenshot")]
use diting_css::ComputedStyle;
#[cfg(feature = "screenshot")]
use diting_dom::{DomTree, NodeId};
#[cfg(feature = "screenshot")]
use diting_layout::{Rect, SvgDescendantGeoms};

#[cfg(feature = "screenshot")]
use super::super::JsState;
#[cfg(feature = "screenshot")]
use super::super::dom_style::{
    RectMapView, StyleMapView, is_element_scroller_view, is_in_viewport_fixed_subtree_view,
    materialize_shared_styles, pack_local_geom_rc, pack_rects_rc, root_html_node,
};
#[cfg(feature = "screenshot")]
use super::super::hit_test::sticky_shifts;
#[cfg(feature = "screenshot")]
use super::LayoutRun;
#[cfg(feature = "screenshot")]
use super::iframe_run::{iframe_font_hint_key, with_iframe_layout_shared};
#[cfg(feature = "screenshot")]
use super::incremental::{contains_ascii_ci, subtree_doc_root};
#[cfg(feature = "screenshot")]
use super::sheet_cache;

#[cfg(feature = "screenshot")]
const MAX_SVG_GEOM_CACHE: usize = 8;

#[cfg(feature = "screenshot")]
#[derive(Clone, Copy, PartialEq, Eq)]
struct SvgGeomCacheKey {
    tree_id: u64,
    doc_root: NodeId,
    svg_root: NodeId,
    mutation_epoch: u64,
    layout_epoch: u64,
    within_epoch: u64,
    layout_rev: u64,
    local_rect_bits: [u32; 4],
    xf_bits: [u32; 6],
    doc_vp_bits: (u32, u32),
}

#[cfg(feature = "screenshot")]
thread_local! {
    static SVG_GEOM_CACHE: RefCell<Vec<(SvgGeomCacheKey, Rc<SvgDescendantGeoms>)>> =
        const { RefCell::new(Vec::new()) };
}

#[cfg(feature = "screenshot")]
pub(super) fn clear_thread_svg_geom_cache() {
    SVG_GEOM_CACHE.with(|c| c.borrow_mut().clear());
}

#[cfg(feature = "screenshot")]
pub(super) fn purge_thread_svg_geom_cache_for_root(old_root: NodeId) {
    SVG_GEOM_CACHE.with(|c| c.borrow_mut().retain(|(k, _)| k.doc_root != old_root));
}

/// Walk `nid`'s strict ancestors (stopping at `stop_root`) under a single
/// `DomReadView` borrow and return the outermost `<svg>` ancestor, if any.
#[cfg(feature = "screenshot")]
pub(crate) fn outermost_svg_ancestor(
    dom: &DomTree,
    nid: NodeId,
    stop_root: NodeId,
) -> Option<NodeId> {
    let view = dom.read_view();
    let cap = view.node_slot_count().saturating_add(16);
    let mut cur = view.get(nid).and_then(|n| n.parent);
    let mut found = None;
    for _ in 0..cap {
        let Some(p) = cur else { break };
        if p == stop_root {
            break;
        }
        let Some(node) = view.get(p) else { break };
        if node
            .as_element()
            .is_some_and(|e| e.local.as_str().eq_ignore_ascii_case("svg"))
        {
            found = Some(p);
        }
        cur = node.parent;
    }
    found
}

#[cfg(feature = "screenshot")]
fn is_svg_non_visual_tag(tag: &str) -> bool {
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

#[cfg(feature = "screenshot")]
#[inline]
fn parse_plain_svg_num(attr_opt: Option<&str>) -> Option<f32> {
    let Some(raw) = attr_opt else {
        return Some(0.0);
    };
    let s = raw.trim();
    if s.is_empty() {
        return Some(0.0);
    }
    let s = if s.len() >= 2 && s.as_bytes()[s.len() - 2..].eq_ignore_ascii_case(b"px") {
        s[..s.len() - 2].trim()
    } else {
        s
    };
    s.parse::<f32>().ok().filter(|n| n.is_finite())
}

#[cfg(feature = "screenshot")]
fn parse_view_box_fast(v: &str) -> Option<(f32, f32, f32, f32)> {
    let mut nums = [0.0f32; 4];
    let mut n = 0usize;
    for tok in v.split(|c: char| c == ',' || c.is_whitespace()) {
        if tok.is_empty() {
            continue;
        }
        let val = tok.parse::<f32>().ok().filter(|f| f.is_finite())?;
        if n >= 4 {
            return None;
        }
        nums[n] = val;
        n += 1;
    }
    (n == 4 && nums[2] > 0.0 && nums[3] > 0.0).then_some((nums[0], nums[1], nums[2], nums[3]))
}

/// Parse an SVG `transform` attribute if it is composed solely of diagonal
/// (`translate`, `scale`, or diagonal `matrix(a, 0, 0, d, e, f)`) operations.
/// Returns `None` on rotation/skew/malformed syntax so the caller falls back
/// to full `compute_svg_descendant_geoms`.
#[cfg(feature = "screenshot")]
fn parse_svg_diag_transform(v: &str) -> Option<[f32; 4]> {
    // Represented as [sx, sy, tx, ty] corresponding to affine [sx, 0, 0, sy, tx, ty].
    let mut acc = [1.0f32, 1.0, 0.0, 0.0];
    let mut rest = v.trim();
    while let Some(open) = rest.find('(') {
        let close = rest.find(')')?;
        if close < open {
            return None;
        }
        let name = rest[..open].trim();
        let mut args = [0.0f32; 6];
        let mut argc = 0usize;
        for tok in rest[open + 1..close].split(|c: char| c == ',' || c.is_whitespace()) {
            if tok.is_empty() {
                continue;
            }
            if argc >= 6 {
                return None;
            }
            args[argc] = tok.parse::<f32>().ok().filter(|n| n.is_finite())?;
            argc += 1;
        }
        let step = if name.eq_ignore_ascii_case("translate") {
            match argc {
                1 => [1.0, 1.0, args[0], 0.0],
                2 => [1.0, 1.0, args[0], args[1]],
                _ => return None,
            }
        } else if name.eq_ignore_ascii_case("scale") {
            match argc {
                1 => [args[0], args[0], 0.0, 0.0],
                2 => [args[0], args[1], 0.0, 0.0],
                _ => return None,
            }
        } else if name.eq_ignore_ascii_case("matrix") && argc == 6 {
            if args[1] != 0.0 || args[2] != 0.0 {
                return None;
            }
            [args[0], args[3], args[4], args[5]]
        } else {
            return None;
        };
        acc = [
            acc[0] * step[0],
            acc[1] * step[1],
            acc[0] * step[2] + acc[2],
            acc[1] * step[3] + acc[3],
        ];
        rest = rest[close + 1..].trim_start();
    }
    if !rest.is_empty() {
        return None;
    }
    Some(acc)
}

/// O(depth) single-element bounding-box fast path for `<rect>`, `<circle>`,
/// `<ellipse>`, and `<line>` SVG leaves without walking sibling `<path>` or
/// `<text>` nodes or loading `FontBook`. Matches `compute_svg_descendant_geoms`
/// bit-for-bit; returns `None` for any complex case so the caller falls back
/// to `cached_svg_descendant_geoms`.
#[cfg(feature = "screenshot")]
fn try_single_svg_leaf_rect<'a>(
    dom: &DomTree,
    style_of: &dyn Fn(NodeId) -> Option<&'a ComputedStyle>,
    svg_root: NodeId,
    nid: NodeId,
    svg_local_rect: Rect,
    svg_xf: [f32; 6],
) -> Option<Option<Rect>> {
    // Only handle diagonal outer `<svg>` CSS transforms (`prebake == true`).
    if svg_xf[1] != 0.0 || svg_xf[2] != 0.0 {
        return None;
    }
    let view = dom.read_view();
    let leaf_node = view.get(nid)?;
    let leaf_tag = leaf_node.as_element()?.local.as_str();
    if !matches!(leaf_tag, "rect" | "circle" | "ellipse" | "line") {
        return None;
    }
    // Walk `nid` -> `svg_root` (at most 64 levels).
    let mut chain = [svg_root; 64];
    let mut depth = 0usize;
    let mut cur = nid;
    loop {
        if depth >= chain.len() {
            return None;
        }
        chain[depth] = cur;
        depth += 1;
        if cur == svg_root {
            break;
        }
        cur = view.get(cur)?.parent?;
    }
    // Compose diagonal transforms from `svg_root` down to `nid`.
    let mut m = [1.0f32, 1.0, 0.0, 0.0];
    for &node_id in chain[..depth].iter().rev() {
        let cs = style_of(node_id);
        if cs.and_then(|s| s.display) == Some(diting_css::Display::None) {
            return Some(None);
        }
        let node = view.get(node_id)?;
        let tag = node.as_element()?.local.as_str();
        if is_svg_non_visual_tag(tag) {
            return Some(None);
        }
        if node_id != svg_root {
            if matches!(tag, "svg" | "foreignObject" | "use") {
                return None;
            }
            if cs.is_some_and(|s| s.effective_transform().is_some()) {
                return None;
            }
        }
        if let Some(tf_str) = node.get_attribute("transform") {
            let step = parse_svg_diag_transform(tf_str)?;
            m = [
                m[0] * step[0],
                m[1] * step[1],
                m[0] * step[2] + m[2],
                m[1] * step[3] + m[3],
            ];
        }
    }
    let map_box = |x0: f32, y0: f32, x1: f32, y1: f32| -> [f32; 4] {
        let ax0 = m[0] * x0 + m[2];
        let ax1 = m[0] * x1 + m[2];
        let ay0 = m[1] * y0 + m[3];
        let ay1 = m[1] * y1 + m[3];
        let (min_x, max_x) = (ax0.min(ax1), ax0.max(ax1));
        let (min_y, max_y) = (ay0.min(ay1), ay0.max(ay1));
        [min_x, min_y, max_x - min_x, max_y - min_y]
    };
    let [ux, uy, uw, uh] = match leaf_tag {
        "rect" => {
            let x = parse_plain_svg_num(leaf_node.get_attribute("x"))?;
            let y = parse_plain_svg_num(leaf_node.get_attribute("y"))?;
            let w = parse_plain_svg_num(leaf_node.get_attribute("width"))?;
            let h = parse_plain_svg_num(leaf_node.get_attribute("height"))?;
            if w <= 0.0 || h <= 0.0 {
                return Some(None);
            }
            map_box(x, y, x + w, y + h)
        }
        "circle" | "ellipse" => {
            let cx = parse_plain_svg_num(leaf_node.get_attribute("cx"))?;
            let cy = parse_plain_svg_num(leaf_node.get_attribute("cy"))?;
            let (rx, ry) = if leaf_tag == "circle" {
                let r = parse_plain_svg_num(leaf_node.get_attribute("r"))?;
                (r, r)
            } else {
                (
                    parse_plain_svg_num(leaf_node.get_attribute("rx"))?,
                    parse_plain_svg_num(leaf_node.get_attribute("ry"))?,
                )
            };
            if rx <= 0.0 || ry <= 0.0 {
                return Some(None);
            }
            map_box(cx - rx, cy - ry, cx + rx, cy + ry)
        }
        "line" => {
            let x1 = parse_plain_svg_num(leaf_node.get_attribute("x1"))?;
            let y1 = parse_plain_svg_num(leaf_node.get_attribute("y1"))?;
            let x2 = parse_plain_svg_num(leaf_node.get_attribute("x2"))?;
            let y2 = parse_plain_svg_num(leaf_node.get_attribute("y2"))?;
            map_box(x1, y1, x2, y2)
        }
        _ => return None,
    };
    let root_node = view.get(svg_root)?;
    let view_box = match root_node.get_attribute("viewBox") {
        Some(vb) => Some(parse_view_box_fast(vb)?),
        None => None,
    };
    // Map `svg_local_rect` by diagonal `svg_xf` (matches `Xf::map_rect`).
    let rx0 = svg_xf[0] * svg_local_rect.x + svg_xf[4];
    let rx1 = svg_xf[0] * (svg_local_rect.x + svg_local_rect.width) + svg_xf[4];
    let ry0 = svg_xf[3] * svg_local_rect.y + svg_xf[5];
    let ry1 = svg_xf[3] * (svg_local_rect.y + svg_local_rect.height) + svg_xf[5];
    let bg_rect = Rect {
        x: rx0.min(rx1),
        y: ry0.min(ry1),
        width: (rx0 - rx1).abs(),
        height: (ry0 - ry1).abs(),
    };
    let st = style_of(svg_root);
    let root_zoom = st
        .map(|s| s.zoom_accum)
        .filter(|z| z.is_finite() && *z > 0.0)
        .unwrap_or(1.0);
    let xf_scale = (svg_xf[0].abs() * svg_xf[3].abs()).sqrt();
    let raw_user_scale = root_zoom * xf_scale;
    let user_scale = if raw_user_scale.is_finite() && raw_user_scale > 0.0 {
        raw_user_scale
    } else {
        1.0
    };
    let side_px = |l: &Option<diting_css::Length>, base: f32| match l {
        Some(diting_css::Length::Px(v)) if v.is_finite() => *v,
        Some(diting_css::Length::Percent(p)) if p.is_finite() => p * base / 100.0,
        _ => 0.0,
    };
    let has_b = st.is_some_and(|s| s.border_style.is_some());
    let (bl, br, bt, bb) = if has_b {
        (
            st.map_or(0.0, |s| side_px(&s.border_width.left, bg_rect.width)),
            st.map_or(0.0, |s| side_px(&s.border_width.right, bg_rect.width)),
            st.map_or(0.0, |s| side_px(&s.border_width.top, bg_rect.height)),
            st.map_or(0.0, |s| side_px(&s.border_width.bottom, bg_rect.height)),
        )
    } else {
        (0.0, 0.0, 0.0, 0.0)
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
    Some(Some(Rect {
        x: ox + (ux - vbx) * s,
        y: oy + (uy - vby) * s,
        width: uw * s,
        height: uh * s,
    }))
}

#[cfg(feature = "screenshot")]
fn svg_geom_cache_key(
    gs: &JsState,
    dom: &DomTree,
    doc_root: NodeId,
    svg_root: NodeId,
    svg_local_rect: Rect,
    svg_xf: [f32; 6],
    doc_vp: (f32, f32),
) -> SvgGeomCacheKey {
    SvgGeomCacheKey {
        tree_id: dom.tree_id(),
        doc_root,
        svg_root,
        mutation_epoch: dom.mutation_epoch(),
        layout_epoch: dom.layout_epoch(),
        within_epoch: dom.within_epoch(),
        layout_rev: gs.layout_rev.get(),
        local_rect_bits: [
            svg_local_rect.x.to_bits(),
            svg_local_rect.y.to_bits(),
            svg_local_rect.width.to_bits(),
            svg_local_rect.height.to_bits(),
        ],
        xf_bits: [
            svg_xf[0].to_bits(),
            svg_xf[1].to_bits(),
            svg_xf[2].to_bits(),
            svg_xf[3].to_bits(),
            svg_xf[4].to_bits(),
            svg_xf[5].to_bits(),
        ],
        doc_vp_bits: (doc_vp.0.to_bits(), doc_vp.1.to_bits()),
    }
}

#[cfg(feature = "screenshot")]
fn lookup_svg_geom_cache(key: &SvgGeomCacheKey) -> Option<Rc<SvgDescendantGeoms>> {
    SVG_GEOM_CACHE.with(|c| {
        c.borrow()
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| Rc::clone(v))
    })
}

#[cfg(feature = "screenshot")]
#[allow(clippy::too_many_arguments)]
fn cached_svg_descendant_geoms<'a>(
    gs: &JsState,
    dom: &DomTree,
    doc_root: NodeId,
    svg_root: NodeId,
    svg_local_rect: Rect,
    svg_xf: [f32; 6],
    doc_vp: (f32, f32),
    font_doc_id: u32,
    font_hint: impl FnOnce() -> Option<u64>,
    style_of: &dyn Fn(NodeId) -> Option<&'a ComputedStyle>,
) -> Rc<SvgDescendantGeoms> {
    let key = svg_geom_cache_key(gs, dom, doc_root, svg_root, svg_local_rect, svg_xf, doc_vp);
    if let Some(hit) = lookup_svg_geom_cache(&key) {
        return hit;
    }
    let fonts = diting_layout::diting_fonts::font_book();
    let geoms = Rc::new(super::super::fonts::with_doc_web_fonts_keyed(
        gs,
        dom,
        font_doc_id,
        font_hint(),
        || {
            diting_layout::compute_svg_descendant_geoms(
                dom,
                style_of,
                &fonts,
                svg_root,
                svg_local_rect,
                svg_xf,
                doc_vp,
            )
        },
    ));
    SVG_GEOM_CACHE.with(|c| {
        let mut cache = c.borrow_mut();
        if let Some(pos) = cache.iter().position(|(k, _)| k == &key) {
            cache[pos].1 = Rc::clone(&geoms);
            return;
        }
        if cache.len() >= MAX_SVG_GEOM_CACHE {
            cache.remove(0);
        }
        cache.push((key, Rc::clone(&geoms)));
    });
    geoms
}

#[cfg(feature = "screenshot")]
fn apply_iframe_scroll_to_rect<R: RectMapView + ?Sized, S: StyleMapView + ?Sized>(
    dom: &DomTree,
    rects: &R,
    styles: &S,
    root: NodeId,
    nid: NodeId,
    rect: Rect,
) -> [f64; 4] {
    let (mut x, mut y, w, h) = (rect.x, rect.y, rect.width, rect.height);
    let scrolls = dom.scroll_offsets();
    if !scrolls.is_empty() {
        let html_root = root_html_node(dom, root, styles);
        let fixed_to_vp = is_in_viewport_fixed_subtree_view(dom, styles, nid, root);
        let mut cur = nid;
        for _ in 0..512 {
            let cst = styles.get_style(&cur);
            let is_fixed = cst.is_some_and(|s| s.position == Some(diting_css::PositionMode::Fixed));
            let is_abs =
                cst.is_some_and(|s| s.position == Some(diting_css::PositionMode::Absolute));
            let mut next_cb = None;
            let mut p = dom.get_node(cur).and_then(|n| n.parent);
            while let Some(anc) = p {
                if anc == root {
                    break;
                }
                let ast = styles.get_style(&anc);
                let qualifies = if is_fixed {
                    ast.is_some_and(|s| s.creates_fixed_containing_block())
                } else if is_abs {
                    ast.is_some_and(|s| {
                        !matches!(s.position, None | Some(diting_css::PositionMode::Static))
                            || s.creates_fixed_containing_block()
                    })
                } else {
                    true
                };
                if qualifies {
                    next_cb = Some(anc);
                    break;
                }
                p = dom.get_node(anc).and_then(|n| n.parent);
            }
            let Some(cb) = next_cb else {
                break;
            };
            if Some(cb) != html_root
                && is_element_scroller_view(dom, rects, styles, cb)
                && let Some(o) = scrolls.get(&cb)
            {
                x -= o[0];
                y -= o[1];
            }
            cur = cb;
        }
        if !fixed_to_vp
            && let Some(hr) = html_root
            && let Some(o) = scrolls.get(&hr)
        {
            x -= o[0];
            y -= o[1];
        }
    }
    [f64::from(x), f64::from(y), f64::from(w), f64::from(h)]
}

/// Fast single-`<svg>` `getBoundingClientRect` for an SVG descendant inside an
/// iframe, avoiding full-page paint upgrades and style-map clones.
/// Returns `None` if `nid` is not an SVG descendant or needs the legacy path.
#[cfg(feature = "screenshot")]
pub(crate) fn svg_iframe_layout_rect(
    gs: &JsState,
    dom: &DomTree,
    nid: NodeId,
    vw: f32,
    vh: f32,
    no_scroll: bool,
) -> Option<Option<[f64; 4]>> {
    if !gs.layout_policy.uses_real_layout() {
        return None;
    }
    let root = subtree_doc_root(dom, nid);
    if root == dom.document() {
        return None;
    }
    let svg_root = outermost_svg_ancestor(dom, nid, root)?;
    let res = with_iframe_layout_shared(gs, dom, root, vw, vh, no_scroll, |out, styles| {
        if out.rects.contains_key(&nid) {
            return None;
        }
        let Some(&(svg_local_rect, svg_xf)) = out.local_geom.get(&svg_root) else {
            return Some(Some([0.0; 4]));
        };
        let cache_key =
            svg_geom_cache_key(gs, dom, root, svg_root, svg_local_rect, svg_xf, (vw, vh));
        let rect_opt = if let Some(hit) = lookup_svg_geom_cache(&cache_key) {
            hit.rects.get(&nid).copied()
        } else if let Some(leaf_res) = try_single_svg_leaf_rect(
            dom,
            &|n| styles.get_style(&n),
            svg_root,
            nid,
            svg_local_rect,
            svg_xf,
        ) {
            leaf_res
        } else {
            let geoms = cached_svg_descendant_geoms(
                gs,
                dom,
                root,
                svg_root,
                svg_local_rect,
                svg_xf,
                (vw, vh),
                root.raw(),
                || Some(iframe_font_hint_key(gs, dom, root)),
                &|n| styles.get_style(&n),
            );
            geoms.rects.get(&nid).copied()
        };
        let Some(r) = rect_opt else {
            return Some(Some([0.0; 4]));
        };
        Some(Some(apply_iframe_scroll_to_rect(
            dom, &out.rects, &styles, root, nid, r,
        )))
    });
    res.flatten()
}

/// Fast single-`<svg>` `local_geom` for an SVG descendant inside an iframe.
#[cfg(feature = "screenshot")]
pub(crate) fn svg_iframe_local_geom(
    gs: &JsState,
    dom: &DomTree,
    nid: NodeId,
    vw: f32,
    vh: f32,
    no_scroll: bool,
) -> Option<Option<[f64; 10]>> {
    if !gs.layout_policy.uses_real_layout() {
        return None;
    }
    let root = subtree_doc_root(dom, nid);
    if root == dom.document() {
        return None;
    }
    let svg_root = outermost_svg_ancestor(dom, nid, root)?;
    let res = with_iframe_layout_shared(gs, dom, root, vw, vh, no_scroll, |out, styles| {
        if out.local_geom.contains_key(&nid) {
            return None;
        }
        let Some(&(svg_local_rect, svg_xf)) = out.local_geom.get(&svg_root) else {
            return Some(None);
        };
        let geoms = cached_svg_descendant_geoms(
            gs,
            dom,
            root,
            svg_root,
            svg_local_rect,
            svg_xf,
            (vw, vh),
            root.raw(),
            || Some(iframe_font_hint_key(gs, dom, root)),
            &|n| styles.get_style(&n),
        );
        let packed = geoms.local_geom.get(&nid).map(|(r, [a, b, c, d, e, f])| {
            [
                f64::from(r.x),
                f64::from(r.y),
                f64::from(r.width),
                f64::from(r.height),
                f64::from(*a),
                f64::from(*b),
                f64::from(*c),
                f64::from(*d),
                f64::from(*e),
                f64::from(*f),
            ]
        });
        Some(packed)
    });
    res.flatten()
}

/// Fast single-`<svg>` `getBoundingClientRect` for an SVG descendant in the
/// main document, avoiding `ensure_paint_layout_run` over the full page.
#[cfg(feature = "screenshot")]
pub(crate) fn svg_main_layout_rect(
    gs: &JsState,
    dom: &DomTree,
    nid: NodeId,
) -> Option<Option<[f64; 4]>> {
    if !gs.layout_policy.uses_real_layout() {
        return None;
    }
    let doc = dom.document();
    let svg_root = outermost_svg_ancestor(dom, nid, doc)?;
    let epoch = super::ensure_layout_run(gs, dom, dom.layout_epoch());
    if gs.layout_paint_ready.get() {
        return None;
    }
    let computed: Option<Option<Rect>> = {
        let guard = gs.layout_cache.borrow();
        let (e, run) = guard.as_ref()?;
        if *e != epoch || run.0.contains_key(&nid) {
            return None;
        }
        if gs.layout_burst_borrowed.get() && !run.2.contains_key(&nid) && dom.is_connected(nid) {
            return None;
        }
        let Some(&([lx, ly, lw, lh], svg_xf)) = run.4.get(&svg_root) else {
            return Some(Some([0.0; 4]));
        };
        let svg_local_rect = Rect {
            x: lx,
            y: ly,
            width: lw,
            height: lh,
        };
        let cache_key =
            svg_geom_cache_key(gs, dom, doc, svg_root, svg_local_rect, svg_xf, gs.viewport);
        let rect_opt = if let Some(hit) = lookup_svg_geom_cache(&cache_key) {
            hit.rects.get(&nid).copied()
        } else if let Some(leaf_res) = try_single_svg_leaf_rect(
            dom,
            &|n| run.2.get(&n).map(std::sync::Arc::as_ref),
            svg_root,
            nid,
            svg_local_rect,
            svg_xf,
        ) {
            leaf_res
        } else {
            let geoms = cached_svg_descendant_geoms(
                gs,
                dom,
                doc,
                svg_root,
                svg_local_rect,
                svg_xf,
                gs.viewport,
                0,
                || {
                    gs.web_fonts
                        .borrow()
                        .doc0_hint_for(epoch, gs.layout_rev.get())
                },
                &|n| run.2.get(&n).map(std::sync::Arc::as_ref),
            );
            geoms.rects.get(&nid).copied()
        };
        Some(rect_opt)
    };
    let rect_opt = computed?;
    match rect_opt {
        Some(r) => {
            let sh = *sticky_shifts(gs, dom).get(&nid).unwrap_or(&[0.0, 0.0]);
            Some(Some([
                f64::from(r.x + sh[0]),
                f64::from(r.y + sh[1]),
                f64::from(r.width),
                f64::from(r.height),
            ]))
        }
        None => Some(Some([0.0; 4])),
    }
}

/// Fast single-`<svg>` `local_geom` for an SVG descendant in the main document.
#[cfg(feature = "screenshot")]
pub(crate) fn svg_main_local_geom(
    gs: &JsState,
    dom: &DomTree,
    nid: NodeId,
) -> Option<Option<[f64; 10]>> {
    if !gs.layout_policy.uses_real_layout() {
        return None;
    }
    let doc = dom.document();
    let svg_root = outermost_svg_ancestor(dom, nid, doc)?;
    let epoch = super::ensure_layout_run(gs, dom, dom.layout_epoch());
    if gs.layout_paint_ready.get() {
        return None;
    }
    let found: Option<Option<(Rect, [f32; 6])>> = {
        let guard = gs.layout_cache.borrow();
        let (e, run) = guard.as_ref()?;
        if *e != epoch || run.4.contains_key(&nid) {
            return None;
        }
        let Some(&([lx, ly, lw, lh], svg_xf)) = run.4.get(&svg_root) else {
            return Some(None);
        };
        let svg_local_rect = Rect {
            x: lx,
            y: ly,
            width: lw,
            height: lh,
        };
        let geoms = cached_svg_descendant_geoms(
            gs,
            dom,
            doc,
            svg_root,
            svg_local_rect,
            svg_xf,
            gs.viewport,
            0,
            || {
                gs.web_fonts
                    .borrow()
                    .doc0_hint_for(epoch, gs.layout_rev.get())
            },
            &|n| run.2.get(&n).map(std::sync::Arc::as_ref),
        );
        Some(geoms.local_geom.get(&nid).copied())
    };
    let geom_opt = found?;
    Some(geom_opt.map(|(r, [a, b, c, d, e, f])| {
        let sh = *sticky_shifts(gs, dom).get(&nid).unwrap_or(&[0.0, 0.0]);
        [
            f64::from(r.x + sh[0]),
            f64::from(r.y + sh[1]),
            f64::from(r.width),
            f64::from(r.height),
            f64::from(a),
            f64::from(b),
            f64::from(c),
            f64::from(d),
            f64::from(e + sh[0]),
            f64::from(f + sh[1]),
        ]
    }))
}

/// Order-independent digest over paint-only properties that can still affect
/// geometry-collect output (`rects`, `local_geom`, `paint_order`): transforms,
/// stacking-context opacity, filters, and z-index.
#[cfg(feature = "screenshot")]
pub(super) fn iframe_geom_collect_digest(styles: &diting_layout::SharedStyleMap) -> u64 {
    use std::hash::{Hash, Hasher};
    let hash_len = |l: diting_css::Length, h: &mut rustc_hash::FxHasher| match l {
        diting_css::Length::Px(v) => (1u8, v.to_bits()).hash(h),
        diting_css::Length::Percent(v) => (2u8, v.to_bits()).hash(h),
        diting_css::Length::Calc { percent, px } => (3u8, percent.to_bits(), px.to_bits()).hash(h),
        _ => 0u8.hash(h),
    };
    let (mut sum, mut xor) = (0u64, 0u64);
    for (&id, st) in styles {
        let (tf, has_3d, low_op, has_filter) = (
            st.effective_transform(),
            st.transform_3d.is_some(),
            st.opacity.is_some_and(|o| o < 1.0),
            st.filter.is_some(),
        );
        if tf.is_none() && !has_3d && !low_op && !has_filter && st.z_index.is_none() {
            continue;
        }
        let mut h = rustc_hash::FxHasher::default();
        id.raw().hash(&mut h);
        if let Some(m) = tf {
            (m.a.to_bits(), m.b.to_bits(), m.c.to_bits(), m.d.to_bits()).hash(&mut h);
            hash_len(m.tx, &mut h);
            hash_len(m.ty, &mut h);
        }
        if let Some(ref m3) = st.transform_3d {
            m3.iter().for_each(|v| v.to_bits().hash(&mut h));
        }
        (low_op, has_filter, st.z_index).hash(&mut h);
        let v = h.finish();
        sum = sum.wrapping_add(v);
        xor ^= v.rotate_left(17);
    }
    sum ^ xor.rotate_left(31)
}

/// Reuse a warm incremental iframe session's `SolvedGeometry` when upgrading to
/// paint collection (`need_paint == true`), avoiding redundant style cascade
/// and Taffy solve (mirrors `lazy_upgrade_main_paint`).
#[cfg(feature = "screenshot")]
#[allow(clippy::too_many_arguments)]
pub(super) fn try_upgrade_warm_iframe_paint(
    gs: &JsState,
    dom: &DomTree,
    root: NodeId,
    epoch: u64,
    vw: f32,
    vwb: u32,
    vhb: u32,
    need_ink: bool,
    eff_base: &str,
) -> Option<(Rc<LayoutRun>, (f32, f32))> {
    let styles_map = {
        let sessions = gs.incremental_sessions.borrow();
        let slot = sessions.iframe_slot(root)?;
        if !(slot.layout_ready
            && slot.last_epoch == epoch
            && slot.last_viewport == (vwb, vhb)
            && slot
                .session
                .solved_geometry()
                .is_some_and(|s| !s.needs_paint_images()))
        {
            return None;
        }
        materialize_shared_styles(slot.session.styles(), slot.session.solved_geometry())
    };
    let font_hint_key = iframe_font_hint_key(gs, dom, root);
    let fonts = diting_layout::diting_fonts::font_book();
    let ((rects, items, paint_order, local_geom, sticky_spans, scroller_spans), ink) =
        super::super::fonts::with_doc_web_fonts_keyed(
            gs,
            dom,
            root.raw(),
            Some(font_hint_key),
            || {
                let sessions = gs.incremental_sessions.borrow();
                let slot = sessions.iframe_slot(root).expect("checked above");
                let solved = slot.session.solved_geometry().expect("checked above");
                let canvases = gs.canvas_images.borrow();
                let collected = diting_layout::layout_collect_with_images(
                    dom,
                    &styles_map,
                    &fonts,
                    solved,
                    vw,
                    Some(&canvases),
                );
                let ink = if need_ink {
                    diting_layout::paint::text_ink_extent(&collected.1)
                } else {
                    (-1.0, -1.0)
                };
                (collected, ink)
            },
        );
    let run = Rc::new((
        pack_rects_rc(rects),
        paint_order,
        styles_map,
        items,
        pack_local_geom_rc(local_geom),
        sticky_spans,
        scroller_spans,
    ));
    *gs.iframe_layout_cache.borrow_mut() = Some((
        epoch,
        root,
        vwb,
        vhb,
        true,
        ink,
        Rc::clone(&run),
        eff_base.to_string(),
    ));
    Some((run, ink))
}

/// Scoped main-document check for `scroll-margin` / `scroll-padding` rules
/// without running Stylo `query_selector_all("style")` or scanning unrelated
/// iframe external sheets.
#[cfg(feature = "screenshot")]
pub(crate) fn main_doc_has_scroll_snap_box_css(gs: &JsState, dom: &DomTree) -> bool {
    let has_kw =
        |s: &str| contains_ascii_ci(s, "scroll-margin") || contains_ascii_ci(s, "scroll-padding");
    let elems = sheet_cache::collect_style_and_link_elements(dom);
    let ext = gs.ext_sheets.borrow();
    let ext_map: &HashMap<String, String> = &ext;
    let mut doc_base: Option<Option<url::Url>> = None;
    for id in elems {
        let kind = dom
            .with_node(id, |n| {
                let el = n.as_element()?;
                if el.local.as_str().eq_ignore_ascii_case("style") {
                    Some((true, None))
                } else if el.local.as_str().eq_ignore_ascii_case("link")
                    && n.get_attribute("disabled").is_none()
                    && n.get_attribute("rel").is_some_and(|r| {
                        r.split_ascii_whitespace()
                            .any(|t| t.eq_ignore_ascii_case("stylesheet"))
                            && !r
                                .split_ascii_whitespace()
                                .any(|t| t.eq_ignore_ascii_case("alternate"))
                    })
                {
                    Some((false, n.get_attribute("href").map(str::to_string)))
                } else {
                    None
                }
            })
            .flatten();
        match kind {
            Some((true, _)) => {
                if let Some(ed) = ext_map
                    .get(&format!("\u{0}style:{}", id.raw()))
                    .and_then(|v| v.strip_prefix('\u{2}'))
                {
                    if has_kw(ed) {
                        return true;
                    }
                } else if has_kw(&dom.text_content(id)) {
                    return true;
                }
            }
            Some((false, Some(href))) => {
                if let Some(ed) = ext_map
                    .get(&format!("\u{0}link:{}", id.raw()))
                    .and_then(|v| v.strip_prefix('\u{2}'))
                    && has_kw(ed)
                {
                    return true;
                }
                let trimmed = href.trim();
                if !trimmed.is_empty() {
                    let base = doc_base
                        .get_or_insert_with(|| super::sheet_base_url(dom, &gs.document.url()))
                        .as_ref();
                    let abs = base
                        .and_then(|b| b.join(trimmed).ok())
                        .map(|u| u.to_string())
                        .or_else(|| {
                            (trimmed.starts_with("http://") || trimmed.starts_with("https://"))
                                .then(|| trimmed.to_string())
                        });
                    if let Some(url) = abs
                        && (ext_map
                            .get(&format!("\u{0}expanded:{url}"))
                            .is_some_and(|v| has_kw(v))
                            || ext_map.get(&url).is_some_and(|v| has_kw(v)))
                    {
                        return true;
                    }
                }
            }
            _ => {}
        }
    }
    if ext_map.get("\u{0}adopted").is_some_and(|v| has_kw(v)) {
        return true;
    }
    if dom.has_connected_shadow_roots() {
        let store = gs.dom_core.constructed_sheets.borrow();
        if store
            .collect_shadow_groups(dom, dom.document(), ext_map)
            .iter()
            .any(|g| has_kw(&g.css))
        {
            return true;
        }
    }
    false
}

/// Single-borrow iterative DFS with early exit for `<img loading="lazy">`
/// under `nid` (avoids `dom.descendants(nid)` Vec allocation and per-node
/// `RefCell` borrows).
#[cfg(feature = "screenshot")]
pub(crate) fn subtree_has_lazy_img_fast(dom: &DomTree, nid: NodeId) -> bool {
    let view = dom.read_view();
    let Some(root_node) = view.get(nid) else {
        return false;
    };
    let is_lazy_img = |n: &diting_dom::tree::Node| {
        n.as_element()
            .is_some_and(|e| e.local.as_str().eq_ignore_ascii_case("img"))
            && n.get_attribute("loading")
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("lazy"))
    };
    if is_lazy_img(root_node) {
        return true;
    }
    let Some(first) = root_node.first_child else {
        return false;
    };
    let cap = view.node_slot_count().saturating_add(16);
    let mut stack = vec![first];
    let mut steps = 0usize;
    while let Some(cur) = stack.pop() {
        steps += 1;
        if steps > cap {
            break;
        }
        let Some(node) = view.get(cur) else {
            continue;
        };
        if is_lazy_img(node) {
            return true;
        }
        if let Some(next) = node.next_sibling {
            stack.push(next);
        }
        if let Some(child) = node.first_child {
            stack.push(child);
        }
    }
    false
}

#[cfg(all(test, feature = "screenshot"))]
mod tests {
    use super::*;
    use diting_dom::parse_html;

    #[test]
    fn single_svg_leaf_rect_matches_full_descendant_geoms_bit_for_bit() {
        let html = r#"<!DOCTYPE html><html><body style="margin:0">
            <svg id="chart" viewBox="0 0 200 100" style="display:block;width:400px;height:200px;padding:10px;border:2px solid black">
                <defs><rect id="def_r" x="1" y="1" width="10" height="10"/></defs>
                <g id="grp" transform="translate(10, 5) scale(1.5, 2)">
                    <rect id="r1" x="4" y="6" width="30" height="20"/>
                    <rect id="rzero" x="4" y="6" width="0" height="20"/>
                    <rect id="rrot" x="40" y="10" width="20" height="10" transform="rotate(30 50 15)"/>
                    <rect id="rhide" x="4" y="6" width="10" height="10" style="display:none"/>
                    <circle id="c1" cx="80" cy="40" r="12"/>
                    <ellipse id="e1" cx="50" cy="25" rx="8" ry="4"/>
                    <line id="l1" x1="5" y1="50" x2="95" y2="80"/>
                    <path id="p1" d="M 10 20 L 60 20 L 60 70 Z"/>
                </g>
            </svg>
        </body></html>"#;
        let dom = parse_html(html);
        let vp = (800.0, 600.0);
        let (rules, kf, _) = diting_css::parse_stylesheet_full(
            "",
            vp,
            diting_css::CssMediaType::Screen,
            &Default::default(),
        );
        let styles = diting_layout::compute_styles_timed(&dom, &rules, &kf, None, &[], vp, None);
        let fonts = diting_layout::diting_fonts::font_book();
        let svg_root = dom.get_element_by_id("chart").unwrap();
        let svg_local_rect = Rect {
            x: 12.0,
            y: 16.0,
            width: 424.0,
            height: 224.0,
        };
        let svg_xf = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
        let full = diting_layout::compute_svg_descendant_geoms(
            &dom,
            &|n| styles.get(&n),
            &fonts,
            svg_root,
            svg_local_rect,
            svg_xf,
            vp,
        );

        for id_s in ["r1", "c1", "e1", "l1", "rzero", "rhide", "def_r"] {
            let nid = dom.get_element_by_id(id_s).unwrap();
            let fast = try_single_svg_leaf_rect(
                &dom,
                &|n| styles.get(&n),
                svg_root,
                nid,
                svg_local_rect,
                svg_xf,
            )
            .unwrap_or_else(|| panic!("expected fast path hit for #{id_s}"));
            assert_eq!(
                fast,
                full.rects.get(&nid).copied(),
                "bit-for-bit mismatch on #{id_s}"
            );
        }
        // Rotated rect & `<path>` cleanly return `None` to fall back to `compute_svg_descendant_geoms`.
        for fallback_id in ["rrot", "p1"] {
            let nid = dom.get_element_by_id(fallback_id).unwrap();
            assert_eq!(
                try_single_svg_leaf_rect(
                    &dom,
                    &|n| styles.get(&n),
                    svg_root,
                    nid,
                    svg_local_rect,
                    svg_xf,
                ),
                None,
                "expected fallback None for #{fallback_id}"
            );
        }
    }
}
