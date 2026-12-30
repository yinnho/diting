// Classic scrollbar paint splice for the viewport-band painter.
//
// The cached layout run is scroll-blind, so the bars (whose thumbs follow the
// live scroll offsets) are generated per paint and spliced into the item
// list: an element's bars right after its clip is popped (so they paint over
// its own content but under later siblings, and translate with any enclosing
// scroller), the viewport's at the very end under a viewport-fixed shift.

#[cfg(feature = "screenshot")]
#[path = "scrollbar_items_fast.rs"]
mod fast;
#[cfg(feature = "screenshot")]
pub(crate) use fast::{
    css_zoom_in_val, fast_elem_box_size_val, has_display_none_chain_in_val, is_display_none_in_val,
    is_inline_display_val,
};

#[cfg(feature = "screenshot")]
use std::collections::HashMap;

#[cfg(feature = "screenshot")]
use diting_dom::tree::{DomTree, NodeId};
#[cfg(feature = "screenshot")]
use diting_layout::{PaintItem, ScrollbarGeom, StickySpan};

#[cfg(feature = "screenshot")]
pub(crate) struct Spliced {
    pub items: Vec<PaintItem>,
    pub sticky: Vec<StickySpan>,
    pub scrollers: Vec<StickySpan>,
    /// Item span of the viewport's bars: shifted by the band origin so they
    /// stay put while the page scrolls under them.
    pub viewport: Option<(usize, usize)>,
}

#[cfg(feature = "screenshot")]
use super::dom_style::{
    LocalGeomView, RectMapView, StyleMapView, border_sides_px as border_px,
    compute_client_offset_box, compute_scroll_extent, is_element_scroller_view,
    is_in_viewport_fixed_subtree_view, root_html_node,
};
#[cfg(feature = "screenshot")]
use super::layout_run::incremental::{
    cb_parent_rust, doc_body_node, flat_elem_parent_within, iframe_node_viewport_rect,
    subtree_doc_root,
};

/// `scrollWidth`/`scrollHeight` of one scroll container: its box unioned
/// with every descendant's border box, except that a nested clipping box
/// contributes only itself. rtl boxes grow leftwards, which this engine's
/// left-anchored placement mirrors back into a width.
#[cfg(feature = "screenshot")]
pub(crate) fn element_scroll_extent<R: RectMapView + ?Sized, S: StyleMapView + ?Sized>(
    dom: &DomTree,
    rects: &R,
    styles: &S,
    nid: NodeId,
) -> Option<(f32, f32)> {
    let [ox, oy, ow, oh] = rects.get_rect(&nid)?;
    let reserved = styles
        .get_style(&nid)
        .and_then(|st| st.used_scrollbar)
        .unwrap_or_default();
    let (mut max_w, mut max_h) = (
        ow - reserved.left - reserved.right,
        oh - reserved.top - reserved.bottom,
    );
    let mut stack = dom.children(nid);
    while let Some(cur) = stack.pop() {
        let st = styles.get_style(&cur);
        if st.is_some_and(|s| s.position == Some(diting_css::PositionMode::Fixed)) {
            continue;
        }
        if !st.is_some_and(|s| s.clips_descendants()) {
            stack.extend(dom.children(cur));
        }
        if let Some([x, y, w, h]) = rects.get_rect(&cur) {
            max_w = max_w.max((x + w - ox).max(0.0));
            max_h = max_h.max((y + h - oy).max(0.0));
        }
    }
    if let Some(st) = styles.get_style(&nid)
        && st.direction == Some(diting_css::TextDirection::Rtl)
    {
        let [_, br, _, bl] = border_px(st);
        let u = st.used_scrollbar.unwrap_or_default();
        max_w = ow.max(max_w - (bl + u.left) + br + u.right);
    }
    Some((max_w, max_h))
}

/// Splice every present scrollbar into the item list. `None` when the page
/// has none (the cached list is then painted untouched).
#[cfg(feature = "screenshot")]
#[allow(clippy::too_many_arguments)]
pub(crate) fn splice(
    dom: &DomTree,
    rects: &HashMap<NodeId, [f32; 4]>,
    styles: &diting_layout::SharedStyleMap,
    items: &[PaintItem],
    sticky_spans: &[StickySpan],
    scroller_spans: &[StickySpan],
    root: Option<NodeId>,
    viewport: (f32, f32),
    content: (f32, f32),
    band: (f32, f32),
) -> Option<Spliced> {
    // (insertion index, items)
    let mut inserts: Vec<(usize, Vec<PaintItem>)> = Vec::new();
    for &(n, _start, end) in scroller_spans {
        let Some(st) = styles.get(&n) else { continue };
        let Some(u) = st.used_scrollbar else { continue };
        if !(u.vertical || u.horizontal) {
            continue;
        }
        let Some(&[x, y, w, h]) = rects.get(&n) else {
            continue;
        };
        let Some((sw, sh)) = element_scroll_extent(dom, rects, styles, n) else {
            continue;
        };
        let off = dom.node_scroll(n);
        let bars = diting_layout::scrollbar_items(&ScrollbarGeom {
            rect: diting_layout::Rect {
                x,
                y,
                width: w,
                height: h,
            },
            border: border_px(st),
            used: u,
            scroll: [sw, sh],
            offset: off,
            colors: st.scrollbar_color,
            rtl: st.direction == Some(diting_css::TextDirection::Rtl),
        });
        if !bars.is_empty() {
            // `end` is the PopClip index: the bars land after it.
            inserts.push((end + 1, bars));
        }
    }
    let viewport_bars = root
        .and_then(|r| styles.get(&r))
        .and_then(|st| st.used_scrollbar.map(|u| (st, u)))
        .filter(|(_, u)| u.vertical || u.horizontal)
        .map(|(st, u)| {
            diting_layout::scrollbar_items(&ScrollbarGeom {
                rect: diting_layout::Rect {
                    x: 0.0,
                    y: 0.0,
                    width: viewport.0,
                    height: viewport.1,
                },
                border: [0.0; 4],
                used: u,
                scroll: [content.0, content.1],
                offset: [band.0, band.1],
                colors: st.scrollbar_color,
                rtl: false,
            })
        })
        .filter(|b| !b.is_empty());
    if inserts.is_empty() && viewport_bars.is_none() {
        return None;
    }
    inserts.sort_by_key(|(k, _)| *k);
    // prefix[i] = items inserted at indices <= i.
    let shift = |i: usize| -> usize {
        inserts
            .iter()
            .take_while(|(k, _)| *k <= i)
            .map(|(_, v)| v.len())
            .sum()
    };
    let mut out: Vec<PaintItem> = Vec::with_capacity(items.len() + 64);
    let mut next = inserts.iter().peekable();
    for (i, it) in items.iter().enumerate() {
        while let Some((_, v)) = next.next_if(|(k, _)| *k == i) {
            out.extend(v.iter().cloned());
        }
        out.push(it.clone());
    }
    // Insertions at (or past) the end.
    for (_, v) in next {
        out.extend(v.iter().cloned());
    }
    let remap = |&(n, s, e): &StickySpan| (n, s + shift(s), e + shift(e));
    let sticky: Vec<StickySpan> = sticky_spans.iter().map(remap).collect();
    let scrollers: Vec<StickySpan> = scroller_spans.iter().map(remap).collect();
    let viewport_span = viewport_bars.map(|b| {
        let start = out.len();
        out.extend(b);
        (start, out.len())
    });
    Some(Spliced {
        items: out,
        sticky,
        scrollers,
        viewport: viewport_span,
    })
}

#[cfg(feature = "screenshot")]
enum IframeClientSvgNeed {
    Done([f64; 6]),
    NeedSvgLeaf { is_line: bool },
    NeedSvgLocal,
}

#[cfg(feature = "screenshot")]
#[inline]
fn inv_zoom_of(style: Option<&diting_css::ComputedStyle>) -> f32 {
    let zoom = style
        .map(|s| s.zoom_accum)
        .filter(|z| z.is_finite() && *z > 0.0)
        .unwrap_or(1.0);
    if (zoom - 1.0).abs() > 1e-6 {
        1.0 / zoom
    } else {
        1.0
    }
}

/// Classify whether an SVG descendant inside an iframe qualifies for the
/// O(depth) diagonal-only leaf rect path (`svg_iframe_layout_rect`) where
/// `rects[nid] == local_geom[nid]`, avoiding both full-SVG traversal and
/// materialized `HashMap<NodeId, ComputedStyle>` clones.
#[cfg(feature = "screenshot")]
fn classify_iframe_svg_for_client<S: StyleMapView + ?Sized, L: LocalGeomView + ?Sized>(
    dom: &DomTree,
    local_geom: &L,
    styles: &S,
    root: NodeId,
    nid: NodeId,
) -> IframeClientSvgNeed {
    if !dom.scroll_offsets().is_empty() {
        return IframeClientSvgNeed::NeedSvgLocal;
    }
    let view = dom.read_view();
    let Some(leaf_tag) = view
        .get(nid)
        .and_then(|n| n.as_element())
        .map(|e| e.local.as_str())
    else {
        return IframeClientSvgNeed::NeedSvgLocal;
    };
    if !matches!(leaf_tag, "rect" | "circle" | "ellipse" | "line") {
        return IframeClientSvgNeed::NeedSvgLocal;
    }
    let mut svg_root = None;
    let mut cur = Some(nid);
    for _ in 0..64 {
        let Some(id) = cur else {
            break;
        };
        if id == root {
            break;
        }
        let Some(node) = view.get(id) else {
            return IframeClientSvgNeed::NeedSvgLocal;
        };
        let Some(tag) = node.as_element().map(|e| e.local.as_str()) else {
            return IframeClientSvgNeed::NeedSvgLocal;
        };
        if let Some(tf) = node.get_attribute("transform")
            && (super::layout_run::incremental::contains_ascii_ci(tf, "rotate")
                || super::layout_run::incremental::contains_ascii_ci(tf, "skew")
                || super::layout_run::incremental::contains_ascii_ci(tf, "matrix"))
        {
            return IframeClientSvgNeed::NeedSvgLocal;
        }
        if tag.eq_ignore_ascii_case("svg") {
            if svg_root.is_some() {
                // Nested `<svg>` — let `svg_iframe_local_geom` compute exact local rect.
                return IframeClientSvgNeed::NeedSvgLocal;
            }
            svg_root = Some(id);
        } else if svg_root.is_none() {
            if tag.eq_ignore_ascii_case("foreignobject") || tag.eq_ignore_ascii_case("use") {
                return IframeClientSvgNeed::NeedSvgLocal;
            }
            if styles
                .get_style(&id)
                .is_some_and(|s| s.effective_transform().is_some())
            {
                return IframeClientSvgNeed::NeedSvgLocal;
            }
        }
        cur = node.parent;
    }
    let Some(sr) = svg_root else {
        return IframeClientSvgNeed::NeedSvgLocal;
    };
    let Some((_, svg_xf)) = local_geom.get_local(&sr) else {
        return IframeClientSvgNeed::Done([0.0; 6]);
    };
    if svg_xf[1] != 0.0 || svg_xf[2] != 0.0 {
        return IframeClientSvgNeed::NeedSvgLocal;
    }
    IframeClientSvgNeed::NeedSvgLeaf {
        is_line: leaf_tag == "line",
    }
}

#[cfg(feature = "screenshot")]
pub(crate) fn iframe_client_offset_geom_vals(
    gs: &super::JsState,
    dom: &DomTree,
    nid: NodeId,
    op_arg: &str,
    ivp_arg: &str,
) -> Option<[f64; 6]> {
    let root = subtree_doc_root(dom, nid);
    if root == dom.document() {
        return None;
    }
    let (vw, vh, no_scroll) = super::layout_run::parse_iframe_viewport_opts(ivp_arg);
    let first = super::layout_run::with_iframe_layout_shared(
        gs,
        dom,
        root,
        vw,
        vh,
        no_scroll,
        |out, styles| {
            let box_rect = out
                .local_geom
                .get_local(&nid)
                .map(|(r, _)| r)
                .or_else(|| out.rects.get_rect(&nid));
            let Some(rect) = box_rect else {
                if super::dom_style::is_svg_descendant(dom, nid) {
                    return classify_iframe_svg_for_client(
                        dom,
                        &out.local_geom,
                        &styles,
                        root,
                        nid,
                    );
                }
                return IframeClientSvgNeed::Done([0.0; 6]);
            };
            let inv_z = inv_zoom_of(styles.get_style(&nid));
            let [ct, cl, cw, ch, ot, ol] = compute_client_offset_box(
                dom,
                nid,
                rect,
                &out.rects,
                &styles,
                &out.local_geom,
                op_arg,
                inv_z,
                &|_| [0.0, 0.0],
            );
            IframeClientSvgNeed::Done([
                f64::from(ct),
                f64::from(cl),
                f64::from(cw),
                f64::from(ch),
                f64::from(ot),
                f64::from(ol),
            ])
        },
    );
    match first {
        Some(IframeClientSvgNeed::Done(vals)) => return Some(vals),
        Some(need) => {
            // Zero-clone SVG descendant resolution (never materialize a full
            // SipHash `HashMap<NodeId, ComputedStyle>` via `iframe_layout_run_for_node`).
            let svg_rect_opt: Option<Option<[f32; 4]>> = match need {
                IframeClientSvgNeed::NeedSvgLeaf { is_line } => {
                    let leaf_rect = super::layout_run::svg_geom::svg_iframe_layout_rect(
                        gs, dom, nid, vw, vh, no_scroll,
                    )
                    .flatten();
                    match leaf_rect {
                        Some(r) if r[2] > 0.0 || r[3] > 0.0 => {
                            Some(Some([r[0] as f32, r[1] as f32, r[2] as f32, r[3] as f32]))
                        }
                        Some(r) if !is_line && r == [0.0; 4] => Some(None),
                        _ => super::layout_run::svg_geom::svg_iframe_local_geom(
                            gs, dom, nid, vw, vh, no_scroll,
                        )
                        .map(|opt| {
                            opt.map(|g| [g[0] as f32, g[1] as f32, g[2] as f32, g[3] as f32])
                        }),
                    }
                }
                IframeClientSvgNeed::NeedSvgLocal => {
                    super::layout_run::svg_geom::svg_iframe_local_geom(
                        gs, dom, nid, vw, vh, no_scroll,
                    )
                    .map(|opt| opt.map(|g| [g[0] as f32, g[1] as f32, g[2] as f32, g[3] as f32]))
                }
                IframeClientSvgNeed::Done(_) => unreachable!(),
            };
            if let Some(rect_opt) = svg_rect_opt {
                let Some(rect) = rect_opt else {
                    return Some([0.0; 6]);
                };
                if let Some(vals) = super::layout_run::with_iframe_layout_shared(
                    gs,
                    dom,
                    root,
                    vw,
                    vh,
                    no_scroll,
                    |out, styles| {
                        let inv_z = inv_zoom_of(styles.get_style(&nid));
                        let [ct, cl, cw, ch, ot, ol] = compute_client_offset_box(
                            dom,
                            nid,
                            rect,
                            &out.rects,
                            &styles,
                            &out.local_geom,
                            op_arg,
                            inv_z,
                            &|_| [0.0, 0.0],
                        );
                        [
                            f64::from(ct),
                            f64::from(cl),
                            f64::from(cw),
                            f64::from(ch),
                            f64::from(ot),
                            f64::from(ol),
                        ]
                    },
                ) {
                    return Some(vals);
                }
            }
        }
        None => {}
    }
    let run = super::layout_run::iframe_layout_run_for_node(gs, dom, root, nid, vw, vh, no_scroll);
    let box_rect = run
        .4
        .get(&nid)
        .map(|(r, _)| *r)
        .or_else(|| run.0.get(&nid).copied());
    let Some(rect) = box_rect else {
        return Some([0.0; 6]);
    };
    let inv_z = inv_zoom_of(run.2.get(&nid).map(std::sync::Arc::as_ref));
    let [ct, cl, cw, ch, ot, ol] = compute_client_offset_box(
        dom,
        nid,
        rect,
        &*run.0,
        &run.2,
        &*run.4,
        op_arg,
        inv_z,
        &|_| [0.0, 0.0],
    );
    Some([
        f64::from(ct),
        f64::from(cl),
        f64::from(cw),
        f64::from(ch),
        f64::from(ot),
        f64::from(ol),
    ])
}

#[cfg(feature = "screenshot")]
pub(crate) fn iframe_scroll_extent_vals(
    gs: &super::JsState,
    dom: &DomTree,
    nid: NodeId,
    root: NodeId,
    ivp_arg: &str,
) -> Option<[f64; 2]> {
    let root = subtree_doc_root(dom, root);
    let (vw, vh, no_scroll) = super::layout_run::parse_iframe_viewport_opts(ivp_arg);
    if let Some(res) = super::layout_run::with_iframe_layout_shared(
        gs,
        dom,
        root,
        vw,
        vh,
        no_scroll,
        |out, styles| {
            let (max_w, max_h) = compute_scroll_extent(
                gs,
                dom,
                nid,
                root,
                &out.rects,
                &styles,
                &out.local_geom,
                (vw, vh),
                || out.text_ink_extent,
            )?;
            Some([f64::from(max_w), f64::from(max_h)])
        },
    ) {
        return res;
    }
    let (run, ink) =
        super::layout_run::iframe_layout_run_opts_with_ink(gs, dom, root, vw, vh, no_scroll, false);
    let (max_w, max_h) = compute_scroll_extent(
        gs,
        dom,
        nid,
        root,
        &*run.0,
        &run.2,
        &*run.4,
        (vw, vh),
        || ink,
    )?;
    Some([f64::from(max_w), f64::from(max_h)])
}

#[cfg(feature = "screenshot")]
fn thumb_span(track: f32, client: f32, content: f32, off: f32, min_len: f32) -> (f32, f32) {
    if track <= 0.0 {
        return (0.0, 0.0);
    }
    let range = (content - client).max(0.0);
    let len = if content > 0.0 {
        (track * client / content).round()
    } else {
        track
    }
    .max(min_len)
    .min(track);
    let pos = if range > 0.0 {
        ((track - len) * (off / range).clamp(0.0, 1.0)).round()
    } else {
        0.0
    };
    (len, pos)
}

#[cfg(feature = "screenshot")]
#[allow(clippy::too_many_arguments)]
fn hit_bar_geom(
    x: f32,
    y: f32,
    rect: [f32; 4],
    border: [f32; 4],
    u: diting_css::UsedScrollbar,
    scroll: [f32; 2],
    offset: [f32; 2],
    rtl: bool,
) -> Option<(u8, f32)> {
    const LINE_STEP: f32 = 40.0;
    if !(u.vertical || u.horizontal) || u.thickness <= 0.0 {
        return None;
    }
    let t = u.thickness;
    let [rx, ry, rw, rh] = rect;
    let [bt, br, bb, bl] = border;
    let x0 = rx + bl + u.left;
    let y0 = ry + bt + u.top;
    let cw = (rw - bl - br - u.left - u.right).max(0.0);
    let ch = (rh - bt - bb - u.top - u.bottom).max(0.0);
    let vx = if rtl { rx + bl } else { rx + rw - br - u.right };
    let hy = ry + rh - bb - u.bottom;
    if u.vertical && u.horizontal && x >= vx && x < vx + t && y >= hy && y < hy + t {
        return Some((2, 0.0));
    }
    if u.vertical && x >= vx && x < vx + t && y >= y0 && y < y0 + ch {
        let max_y = (scroll[1] - ch).max(0.0);
        let cur = offset[1];
        let buttons = ch >= 2.0 * t;
        if buttons && y < y0 + t {
            return Some((1, (cur - LINE_STEP).clamp(0.0, max_y)));
        }
        if buttons && y >= y0 + ch - t {
            return Some((1, (cur + LINE_STEP).clamp(0.0, max_y)));
        }
        let (ty, tl) = if buttons {
            (y0 + t, ch - 2.0 * t)
        } else {
            (y0, ch)
        };
        let (len, pos) = thumb_span(tl, ch, scroll[1], cur, t);
        let page = (ch * 0.875).max(1.0);
        if y < ty + pos {
            return Some((1, (cur - page).clamp(0.0, max_y)));
        }
        if y >= ty + pos + len {
            return Some((1, (cur + page).clamp(0.0, max_y)));
        }
        // Vertical thumb hit: axis=3, value = scroll px per track px.
        let ratio = if max_y > 0.0 {
            max_y / (tl - len).max(1.0)
        } else {
            0.0
        };
        return Some((3, ratio));
    }
    if u.horizontal && x >= x0 && x < x0 + cw && y >= hy && y < hy + t {
        let max_x = (scroll[0] - cw).max(0.0);
        let cur = offset[0];
        let buttons = cw >= 2.0 * t;
        if buttons && x < x0 + t {
            return Some((0, (cur - LINE_STEP).clamp(0.0, max_x)));
        }
        if buttons && x >= x0 + cw - t {
            return Some((0, (cur + LINE_STEP).clamp(0.0, max_x)));
        }
        let (tx, tl) = if buttons {
            (x0 + t, cw - 2.0 * t)
        } else {
            (x0, cw)
        };
        let (len, pos) = thumb_span(tl, cw, scroll[0], cur, t);
        let page = (cw * 0.875).max(1.0);
        if x < tx + pos {
            return Some((0, (cur - page).clamp(0.0, max_x)));
        }
        if x >= tx + pos + len {
            return Some((0, (cur + page).clamp(0.0, max_x)));
        }
        // Horizontal thumb hit: axis=4, value = scroll px per track px.
        let ratio = if max_x > 0.0 {
            max_x / (tl - len).max(1.0)
        } else {
            0.0
        };
        return Some((4, ratio));
    }
    None
}

#[cfg(feature = "screenshot")]
#[allow(clippy::too_many_arguments)]
fn iframe_scrollbar_hit_views<
    R: RectMapView + ?Sized,
    S: StyleMapView + ?Sized,
    L: LocalGeomView + ?Sized,
>(
    gs: &super::JsState,
    dom: &DomTree,
    rects: &R,
    styles: &S,
    local_geom: &L,
    root: NodeId,
    nid: NodeId,
    x: f32,
    y: f32,
    vw: f32,
    vh: f32,
    ink_fn: impl FnOnce() -> (f32, f32),
) -> Option<(u8, f64)> {
    let html = root_html_node(dom, root, styles);
    let st = styles.get_style(&nid)?;
    let u = st.used_scrollbar?;
    if Some(nid) == html {
        let (sw, sh) = compute_scroll_extent(
            gs,
            dom,
            nid,
            root,
            rects,
            styles,
            local_geom,
            (vw, vh),
            ink_fn,
        )?;
        let off = dom.node_scroll(nid);
        return hit_bar_geom(x, y, [0.0, 0.0, vw, vh], [0.0; 4], u, [sw, sh], off, false)
            .map(|(ax, v)| (ax, f64::from(v)));
    }
    let [bx, by, bw, bh] = rects.get_rect(&nid)?;
    let (mut anc_sx, mut anc_sy) = (0.0f32, 0.0f32);
    let mut cur = flat_elem_parent_within(dom, nid, root);
    while let Some(anc) = cur {
        if Some(anc) == html || is_element_scroller_view(dom, rects, styles, anc) {
            let o = dom.node_scroll(anc);
            anc_sx += o[0];
            anc_sy += o[1];
        }
        if Some(anc) == html {
            break;
        }
        cur = flat_elem_parent_within(dom, anc, root);
    }
    let (sw, sh_ext) = element_scroll_extent(dom, rects, styles, nid)?;
    let off = dom.node_scroll(nid);
    let rtl = st.direction == Some(diting_css::TextDirection::Rtl);
    hit_bar_geom(
        x,
        y,
        [bx - anc_sx, by - anc_sy, bw, bh],
        border_px(st),
        u,
        [sw, sh_ext],
        off,
        rtl,
    )
    .map(|(ax, v)| (ax, f64::from(v)))
}

/// Hit-test `nid`'s own classic scrollbar at document-viewport point `(x, y)`
/// (`ivp_s` = `""` for main document or `"vw,vh"` for an iframe).
/// Returns `Some((axis, next))` (`0` = scrollLeft, `1` = scrollTop, `2` = thumb/corner)
/// or `None` when `(x, y)` does not land on an active bar of `nid`.
#[cfg(feature = "screenshot")]
pub(crate) fn scrollbar_hit(
    gs: &super::JsState,
    dom: &DomTree,
    nid: NodeId,
    x: f32,
    y: f32,
    ivp_s: &str,
) -> Option<(u8, f64)> {
    let root = subtree_doc_root(dom, nid);
    let in_main = root == dom.document();
    if in_main {
        let epoch = super::layout_run::ensure_layout_run(gs, dom, dom.main_doc_layout_epoch());
        let shifts = super::layout_run::sticky_shifts(gs, dom);
        let guard = gs.layout_cache.borrow();
        let (_, run) = guard.as_ref().filter(|(e, _)| *e == epoch)?;
        let html = dom
            .children(root)
            .into_iter()
            .find(|c| run.2.contains_key(c));
        let st = run.2.get(&nid)?;
        let u = st.used_scrollbar?;
        if Some(nid) == html {
            let (vw, vh) = gs.viewport;
            drop(guard);
            let [sw, sh] = super::dom_style::scroll_extent_vals(gs, dom, Some(nid), "")?;
            let scroll = [sw as f32, sh as f32];
            let off = [gs.scroll_offset.0, gs.scroll_offset.1];
            return hit_bar_geom(x, y, [0.0, 0.0, vw, vh], [0.0; 4], u, scroll, off, false)
                .map(|(ax, v)| (ax, f64::from(v)));
        }
        let &[bx, by, bw, bh] = run.0.get(&nid)?;
        let (sx, sy) = if super::layout_run::is_in_viewport_fixed_subtree(dom, &run.2, nid) {
            (0.0, 0.0)
        } else {
            gs.scroll_offset
        };
        let sh = shifts.get(&nid).copied().unwrap_or([0.0, 0.0]);
        let (sw, sh_ext) = element_scroll_extent(dom, &*run.0, &run.2, nid)?;
        let off = dom.node_scroll(nid);
        let rtl = st.direction == Some(diting_css::TextDirection::Rtl);
        let border = border_px(st);
        hit_bar_geom(
            x,
            y,
            [bx + sh[0] - sx, by + sh[1] - sy, bw, bh],
            border,
            u,
            [sw, sh_ext],
            off,
            rtl,
        )
        .map(|(ax, v)| (ax, f64::from(v)))
    } else {
        let (vw, vh, no_scroll) = super::layout_run::parse_iframe_viewport_opts(ivp_s);
        if let Some(res) = super::layout_run::with_iframe_layout_shared(
            gs,
            dom,
            root,
            vw,
            vh,
            no_scroll,
            |out, styles| {
                iframe_scrollbar_hit_views(
                    gs,
                    dom,
                    &out.rects,
                    &styles,
                    &out.local_geom,
                    root,
                    nid,
                    x,
                    y,
                    vw,
                    vh,
                    || out.text_ink_extent,
                )
            },
        ) {
            return res;
        }
        let (run, ink) = super::layout_run::iframe_layout_run_opts_with_ink(
            gs, dom, root, vw, vh, no_scroll, false,
        );
        iframe_scrollbar_hit_views(
            gs,
            dom,
            &*run.0,
            &run.2,
            &*run.4,
            root,
            nid,
            x,
            y,
            vw,
            vh,
            || ink,
        )
    }
}

#[cfg(feature = "screenshot")]
#[allow(clippy::too_many_arguments)]
fn iframe_hit_clipped_by_ancestors<R: RectMapView + ?Sized, S: StyleMapView + ?Sized>(
    dom: &DomTree,
    rects: &R,
    styles: &S,
    root: NodeId,
    html_root: Option<NodeId>,
    body_node: Option<NodeId>,
    scrolls: &HashMap<NodeId, [f32; 2]>,
    x: f64,
    y: f64,
    nid: NodeId,
) -> bool {
    use diting_css::Overflow;
    let mut cur = cb_parent_rust(dom, styles, nid, root, false, false);
    for _ in 0..512 {
        let Some(anc) = cur else { break };
        if Some(anc) == html_root {
            break;
        }
        let Some(ast) = styles.get_style(&anc) else {
            cur = flat_elem_parent_within(dom, anc, root);
            continue;
        };
        let body_prop = Some(anc) == body_node
            && html_root
                .and_then(|hr| styles.get_style(&hr))
                .is_none_or(|hs| hs.resolved_overflow() == (Overflow::Visible, Overflow::Visible));
        if !body_prop && ast.clips_descendants() && rects.contains_rect(&anc) {
            let [ax, ay, aw, ah] =
                iframe_node_viewport_rect(dom, rects, styles, root, html_root, scrolls, anc);
            let [bt, br, bb, bl] = border_px(ast);
            let u = ast.used_scrollbar.unwrap_or_default();
            let cx0 = ax + f64::from(bl + u.left);
            let cx1 = (ax + aw - f64::from(br + u.right)).max(cx0);
            let cy0 = ay + f64::from(bt + u.top);
            let cy1 = (ay + ah - f64::from(bb + u.bottom)).max(cy0);
            let (ox, oy) = ast.resolved_overflow();
            if ox != Overflow::Visible && (x < cx0 || x >= cx1) {
                return true;
            }
            if oy != Overflow::Visible && (y < cy0 || y >= cy1) {
                return true;
            }
        }
        cur = cb_parent_rust(dom, styles, anc, root, false, false);
    }
    false
}

#[cfg(feature = "screenshot")]
#[allow(clippy::too_many_arguments)]
fn iframe_hit_test_views<
    R: RectMapView + ?Sized,
    S: StyleMapView + ?Sized,
    L: LocalGeomView + ?Sized,
>(
    dom: &DomTree,
    rect_entries: impl Iterator<Item = (NodeId, [f32; 4])> + Clone,
    rects: &R,
    styles: &S,
    local_geom: &L,
    paint_order: &[NodeId],
    doc_root_nid: NodeId,
    vh: f32,
    no_scroll: bool,
    allow_svg_upgrade: bool,
    x: f32,
    y: f32,
) -> Option<diting_webidl::layout_host::HitTestPointResult> {
    use diting_css::Display;
    use diting_webidl::layout_host::HitTestPointResult;
    use rustc_hash::FxHashMap;

    if styles
        .get_style(&doc_root_nid)
        .is_some_and(|s| s.display == Some(Display::None))
    {
        return Some(HitTestPointResult::RootHidden);
    }
    let html_root = root_html_node(dom, doc_root_nid, styles);
    let scrolls = dom.scroll_offsets();
    let (xf, yf) = (f64::from(x), f64::from(y));
    if allow_svg_upgrade && !no_scroll {
        let scrolls_empty = scrolls.is_empty();
        let view = dom.read_view();
        let hits_svg = rect_entries.clone().any(|(id, [rx, ry, rw, rh])| {
            if rw <= 0.0 || rh <= 0.0 {
                return false;
            }
            if scrolls_empty
                && !(xf >= f64::from(rx) - 1e-3
                    && xf < f64::from(rx + rw) + 1e-3
                    && yf >= f64::from(ry) - 1e-3
                    && yf < f64::from(ry + rh) + 1e-3)
            {
                return false;
            }
            let is_svg = view.get(id).is_some_and(|n| {
                n.as_element().is_some_and(|e| {
                    e.ns == diting_html5ever::ns!(svg)
                        || e.local.as_str().eq_ignore_ascii_case("svg")
                })
            });
            if !is_svg {
                return false;
            }
            let [lx, ly, lw, lh] = iframe_node_viewport_rect(
                dom,
                rects,
                styles,
                doc_root_nid,
                html_root,
                &scrolls,
                id,
            );
            xf >= lx && xf < lx + lw && yf >= ly && yf < ly + lh
        });
        drop(view);
        if hits_svg {
            return None;
        }
    }
    let body_node = doc_body_node(dom, html_root);
    let is_quirks = dom.is_quirks();
    let scrolls_empty = scrolls.is_empty();

    let mut matched: Vec<NodeId> = Vec::new();
    for (nid, [rx, ry, rw, rh]) in rect_entries {
        if Some(nid) == html_root || nid == doc_root_nid {
            continue;
        }
        let is_quirks_body = Some(nid) == body_node && is_quirks;
        if rw <= 0.0 || (!is_quirks_body && rh <= 0.0) {
            continue;
        }
        if scrolls_empty
            && !is_quirks_body
            && !(xf >= f64::from(rx) - 1e-3
                && xf < f64::from(rx + rw) + 1e-3
                && yf >= f64::from(ry) - 1e-3
                && yf < f64::from(ry + rh) + 1e-3)
        {
            continue;
        }
        let st = styles.get_style(&nid);
        if st.is_some_and(|s| {
            s.display == Some(Display::None)
                || s.display_contents
                || s.pointer_events_none
                || matches!(
                    s.visibility,
                    Some(diting_css::Visibility::Hidden | diting_css::Visibility::Collapse)
                )
        }) {
            continue;
        }
        let [lx, ly, lw, mut lh] =
            iframe_node_viewport_rect(dom, rects, styles, doc_root_nid, html_root, &scrolls, nid);
        if is_quirks_body && f64::from(vh) > ly {
            lh = lh.max(f64::from(vh) - ly);
        }
        if lw <= 0.0 || lh <= 0.0 {
            continue;
        }
        if !(xf >= lx && xf < lx + lw && yf >= ly && yf < ly + lh) {
            continue;
        }
        if st.and_then(|s| s.display) == Some(Display::TableRow) {
            continue;
        }
        if let Some(([lx0, ly0, llw, llh], [a, b, c, d, e, f])) = local_geom.get_local(&nid)
            && (b != 0.0 || c != 0.0)
        {
            let det = a * d - b * c;
            if det != 0.0 {
                let fixed = is_in_viewport_fixed_subtree_view(dom, styles, nid, doc_root_nid);
                let [sx, sy] = if fixed {
                    [0.0, 0.0]
                } else {
                    html_root
                        .and_then(|hr| scrolls.get(&hr).copied())
                        .unwrap_or([0.0, 0.0])
                };
                let (gx, gy) = (x + sx, y + sy);
                let ilx = (d * (gx - e) - c * (gy - f)) / det;
                let ily = (a * (gy - f) - b * (gx - e)) / det;
                if !(ilx >= lx0 && ilx < lx0 + llw && ily >= ly0 && ily < ly0 + llh) {
                    continue;
                }
            }
        }
        if iframe_hit_clipped_by_ancestors(
            dom,
            rects,
            styles,
            doc_root_nid,
            html_root,
            body_node,
            &scrolls,
            xf,
            yf,
            nid,
        ) {
            continue;
        }
        matched.push(nid);
    }
    if matched.is_empty() {
        return Some(HitTestPointResult::Hits(Vec::new()));
    }
    if matched.len() == 1 {
        return Some(HitTestPointResult::Hits(vec![matched[0].raw() as i32]));
    }
    let mut cands: Vec<(i64, u32)> = matched.iter().map(|&id| (-1i64, id.raw())).collect();
    let mut unresolved = cands.len();
    for (pos, &pid) in paint_order.iter().enumerate() {
        let raw = pid.raw();
        for item in &mut cands {
            if item.1 == raw && item.0 == -1 {
                item.0 = pos as i64;
                unresolved -= 1;
                break;
            }
        }
        if unresolved == 0 {
            break;
        }
    }
    if unresolved > 0 {
        let rank_map: FxHashMap<NodeId, usize> = paint_order
            .iter()
            .enumerate()
            .map(|(i, &id)| (id, i))
            .collect();
        for item in &mut cands {
            if item.0 == -1 {
                let mut cur = flat_elem_parent_within(dom, NodeId::new(item.1), doc_root_nid);
                while let Some(c) = cur {
                    if let Some(&pos) = rank_map.get(&c) {
                        item.0 = pos as i64;
                        break;
                    }
                    cur = flat_elem_parent_within(dom, c, doc_root_nid);
                }
            }
        }
    }
    cands.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    Some(HitTestPointResult::Hits(
        cands.into_iter().map(|(_, raw)| raw as i32).collect(),
    ))
}

/// Scope `set_live_css_time` invalidations so iframe-only transitions/animations
/// never drop an untouched main-document `layout_cache`.
#[cfg(feature = "screenshot")]
pub(crate) fn on_live_css_time_changed(gs: &super::JsState) {
    let main_has_anim =
        gs.css_transitions.borrow().iter().any(|tr| {
            gs.dom
                .as_ref()
                .is_none_or(|d| d.is_connected(NodeId::new(tr.nid as u32)))
        }) || gs.anim_custom_overrides.borrow().as_ref().is_some_and(|m| {
            gs.dom
                .as_ref()
                .is_none_or(|d| m.keys().any(|&id| d.is_connected(id)))
        }) || gs.layout_cache.borrow().as_ref().is_none_or(|(_, run)| {
            run.2.len() > 256 || run.2.values().any(|s| s.animation.is_some())
        });
    if main_has_anim {
        gs.drop_paint_only();
    } else {
        gs.drop_iframe_layout();
    }
}

/// Scope `set_anim_custom_overrides` invalidations so detached/iframe custom
/// property animations never drop an untouched main-document `layout_cache`.
#[cfg(feature = "screenshot")]
pub(crate) fn on_anim_custom_overrides_changed(
    gs: &super::JsState,
    prev: &Option<std::sync::Arc<diting_layout::AnimCustomOverrides>>,
    next: &Option<std::sync::Arc<diting_layout::AnimCustomOverrides>>,
) {
    let touches_main = match gs.dom.as_ref() {
        None => true,
        Some(dom) => {
            let any_conn = |opt: &Option<std::sync::Arc<diting_layout::AnimCustomOverrides>>| {
                opt.as_ref()
                    .is_some_and(|m| m.keys().any(|&id| dom.is_connected(id)))
            };
            any_conn(prev) || any_conn(next)
        }
    };
    if touches_main {
        gs.drop_paint_only();
    } else {
        gs.drop_iframe_layout();
    }
}

/// Cascade-free pure-Rust `elementFromPoint` / `elementsFromPoint` for both
/// main documents and fabricated iframe subdocuments (D.3.3).
#[cfg(feature = "screenshot")]
pub(crate) fn hit_test_doc_point_impl(
    gs: &super::JsState,
    dom: &DomTree,
    doc_root_nid: NodeId,
    iframe_vp: Option<(f32, f32, bool)>,
    x: f32,
    y: f32,
    plural: bool,
) -> Option<diting_webidl::layout_host::HitTestPointResult> {
    use diting_css::Display;
    use diting_webidl::layout_host::HitTestPointResult;
    if !gs.layout_policy.uses_real_layout() {
        return None;
    }
    if !x.is_finite() || !y.is_finite() {
        return Some(HitTestPointResult::Hits(Vec::new()));
    }
    let Some((vw, vh, no_scroll)) = iframe_vp else {
        let epoch = super::layout_run::ensure_layout_run(gs, dom, dom.main_doc_layout_epoch());
        let root_hidden = gs
            .layout_cache
            .borrow()
            .as_ref()
            .filter(|(e, _)| *e == epoch)
            .is_some_and(|(_, run)| {
                run.2
                    .get(&doc_root_nid)
                    .is_some_and(|s| s.display == Some(Display::None))
            });
        if root_hidden {
            return Some(HitTestPointResult::RootHidden);
        }
        let ids = super::hit_test::hit_test_point_mode_impl(gs, dom, x, y, plural)?;
        return Some(HitTestPointResult::Hits(ids));
    };
    if doc_root_nid == dom.document() {
        return None;
    }
    if x < 0.0 || y < 0.0 || x >= vw || y >= vh {
        return Some(HitTestPointResult::Hits(Vec::new()));
    }
    if let Some(res) = super::layout_run::with_iframe_layout_shared(
        gs,
        dom,
        doc_root_nid,
        vw,
        vh,
        no_scroll,
        |out, styles| {
            let entries = out
                .rects
                .iter()
                .map(|(&id, r)| (id, [r.x, r.y, r.width, r.height]));
            iframe_hit_test_views(
                dom,
                entries,
                &out.rects,
                &styles,
                &out.local_geom,
                &out.paint_order,
                doc_root_nid,
                vh,
                no_scroll,
                true,
                x,
                y,
            )
        },
    ) {
        if let Some(hit) = res {
            return Some(hit);
        }
        let run = super::layout_run::iframe_layout_run_paint(gs, dom, doc_root_nid, vw, vh, None);
        let entries = run.0.iter().map(|(&id, &r)| (id, r));
        return iframe_hit_test_views(
            dom,
            entries,
            &*run.0,
            &run.2,
            &*run.4,
            &run.1,
            doc_root_nid,
            vh,
            no_scroll,
            false,
            x,
            y,
        );
    }
    let mut run =
        super::layout_run::iframe_layout_run_opts(gs, dom, doc_root_nid, vw, vh, no_scroll);
    let entries = run.0.iter().map(|(&id, &r)| (id, r));
    if let Some(hit) = iframe_hit_test_views(
        dom,
        entries,
        &*run.0,
        &run.2,
        &*run.4,
        &run.1,
        doc_root_nid,
        vh,
        no_scroll,
        true,
        x,
        y,
    ) {
        return Some(hit);
    }
    run = super::layout_run::iframe_layout_run_paint(gs, dom, doc_root_nid, vw, vh, None);
    let entries = run.0.iter().map(|(&id, &r)| (id, r));
    iframe_hit_test_views(
        dom,
        entries,
        &*run.0,
        &run.2,
        &*run.4,
        &run.1,
        doc_root_nid,
        vh,
        no_scroll,
        false,
        x,
        y,
    )
}

#[cfg(all(test, feature = "screenshot"))]
mod tests {
    use super::*;
    use crate::ops::JsState;
    use diting_dom::{NodeData, parse_html};
    use diting_html5ever::{LocalName, QualName, ns};

    #[test]
    fn main_doc_layout_cache_survives_iframe_mutations_and_hit_tests() {
        let dom = parse_html(
            "<html><body style='margin:0;padding:0'>\
             <div id='host' style='width:400px;height:300px'></div>\
             </body></html>",
        );
        let gs = JsState::default();
        let html_nid = dom.query_selector("html").unwrap().unwrap();
        let host_nid = dom.query_selector("#host").unwrap().unwrap();

        // Warm main-document layout once via hit_test_doc_point_impl.
        let hit0 = hit_test_doc_point_impl(&gs, &dom, html_nid, None, 50.0, 50.0, false);
        assert!(hit0.is_some());
        assert_eq!(gs.solves.get(), 1);

        // Build and repeatedly mutate a detached iframe subtree + iframe CSS target + live css time.
        let mk_el = |tag: &str| {
            dom.new_node(NodeData::Element {
                name: QualName::new(None, ns!(html), LocalName::from(tag)),
                attrs: Vec::new(),
                template_contents: None,
                mathml_annotation_xml_integration_point: false,
                live_value: None,
                live_checked: None,
                live_indeterminate: false,
            })
        };
        let iframe_root = mk_el("html");
        let iframe_body = mk_el("body");
        dom.append_child(iframe_root, iframe_body);
        for i in 0..20 {
            let item = mk_el("div");
            let txt = dom.new_node(NodeData::Text {
                contents: format!("item-{i}"),
            });
            dom.append_child(iframe_body, item);
            dom.append_child(item, txt);
            dom.set_attribute_noted(item, "class", "row");
            dom.set_css_target("iframe-only-hash");
            // Simulate an active iframe CSS animation setting shared css_extent.
            gs.css_extent.set(1.0);
            on_live_css_time_changed(&gs);
            let h = hit_test_doc_point_impl(&gs, &dom, html_nid, None, 50.0, 50.0, false);
            assert!(h.is_some());
        }
        assert_eq!(
            gs.solves.get(),
            1,
            "main-doc layout_cache must not be invalidated by detached/iframe mutations or iframe-only css time ticks"
        );

        // Mutating a connected main-doc node MUST invalidate and trigger a fresh solve.
        let extra = mk_el("div");
        dom.append_child(host_nid, extra);
        let hit1 = hit_test_doc_point_impl(&gs, &dom, html_nid, None, 50.0, 50.0, false);
        assert!(hit1.is_some());
        assert_eq!(
            gs.solves.get(),
            2,
            "connected main-doc mutation must invalidate main-doc layout_cache"
        );
    }

    #[test]
    fn shadow_dom_iframe_geom_and_scrollbar_hit_use_canonical_root() {
        let dom = parse_html("<html><body></body></html>");
        let gs = JsState::default();
        let mk_el = |tag: &str, style: &str| {
            let id = dom.new_node(NodeData::Element {
                name: QualName::new(None, ns!(html), LocalName::from(tag)),
                attrs: Vec::new(),
                template_contents: None,
                mathml_annotation_xml_integration_point: false,
                live_value: None,
                live_checked: None,
                live_indeterminate: false,
            });
            if !style.is_empty() {
                dom.set_attribute_noted(id, "style", style);
            }
            id
        };

        // Detached iframe subtree with nested ShadowRoots (mirrors Perf-Dashboard Web Components).
        let iframe_root = mk_el("html", "margin:0;padding:0");
        let iframe_body = mk_el("body", "margin:0;padding:0");
        let outer_host = mk_el("div", "width:300px;height:200px");
        dom.append_child(iframe_root, iframe_body);
        dom.append_child(iframe_body, outer_host);

        let sr1 = dom
            .attach_shadow_root(outer_host, diting_dom::ShadowRootMode::Open)
            .expect("attach outer shadow root");
        let inner_host = mk_el("div", "width:240px;height:160px");
        dom.append_child(sr1, inner_host);

        let sr2 = dom
            .attach_shadow_root(inner_host, diting_dom::ShadowRootMode::Open)
            .expect("attach nested shadow root");
        let scroller = mk_el(
            "div",
            "box-sizing:border-box;width:200px;height:120px;border:4px solid #000;overflow:scroll",
        );
        let tall_child = mk_el("div", "width:150px;height:400px");
        dom.append_child(sr2, scroller);
        dom.append_child(scroller, tall_child);

        // Query offset/client geometry across nested shadow roots and light DOM in the same iframe.
        let g_scroller =
            iframe_client_offset_geom_vals(&gs, &dom, scroller, "", "400,300,1").expect("geom");
        assert_eq!(g_scroller[0], 4.0, "clientTop == border-top");
        assert_eq!(g_scroller[1], 4.0, "clientLeft == border-left");
        assert_eq!(
            g_scroller[2], 177.0,
            "clientWidth == 200 - 8 (border) - 15 (classic overflow:scroll gutter)"
        );
        assert_eq!(
            g_scroller[3], 97.0,
            "clientHeight == 120 - 8 (border) - 15 (classic overflow:scroll gutter)"
        );

        let g_inner =
            iframe_client_offset_geom_vals(&gs, &dom, inner_host, "", "400,300,1").expect("geom");
        assert_eq!(g_inner[2], 240.0);
        assert_eq!(g_inner[3], 160.0);

        let g_outer =
            iframe_client_offset_geom_vals(&gs, &dom, outer_host, "", "400,300,1").expect("geom");
        assert_eq!(g_outer[2], 300.0);
        assert_eq!(g_outer[3], 200.0);

        // Scroll extent & scrollbar_hit on nested shadow element must also resolve to iframe_root,
        // even if a caller passes the ShadowRoot `sr2` as the initial root hint.
        let ext =
            iframe_scroll_extent_vals(&gs, &dom, scroller, sr2, "400,300").expect("scroll extent");
        assert!(
            ext[1] >= 400.0,
            "scrollHeight should include 400px child, got {ext:?}"
        );
        let hit = scrollbar_hit(&gs, &dom, scroller, 190.0, 90.0, "400,300");
        assert!(
            hit.is_some(),
            "classic vertical scrollbar track inside nested shadow DOM should hit"
        );

        // Crucially, only ONE incremental iframe session keyed on `iframe_root` must exist
        // (never per-ShadowRoot slots on sr1 / sr2).
        let slot_roots: Vec<NodeId> = gs
            .incremental_sessions
            .borrow()
            .iframes
            .iter()
            .map(|(root, _)| *root)
            .collect();
        assert_eq!(
            slot_roots,
            vec![iframe_root],
            "iframe incremental sessions must canonicalize ShadowRoot queries to iframe <html> root"
        );
    }

    #[test]
    fn iframe_svg_descendant_client_offset_geom_never_materializes_styles() {
        let dom = parse_html("<html><body></body></html>");
        let gs = JsState::default();
        let mk_el = |ns_url: diting_html5ever::Namespace, tag: &str, attrs: &[(&str, &str)]| {
            let id = dom.new_node(NodeData::Element {
                name: QualName::new(None, ns_url, LocalName::from(tag)),
                attrs: Vec::new(),
                template_contents: None,
                mathml_annotation_xml_integration_point: false,
                live_value: None,
                live_checked: None,
                live_indeterminate: false,
            });
            for &(k, v) in attrs {
                dom.set_attribute_noted(id, k, v);
            }
            id
        };

        let iframe_root = mk_el(ns!(html), "html", &[("style", "margin:0;padding:0")]);
        let iframe_body = mk_el(ns!(html), "body", &[("style", "margin:0;padding:0")]);
        let svg = mk_el(
            ns!(svg),
            "svg",
            &[
                ("viewBox", "0 0 100 50"),
                ("style", "display:block;width:200px;height:100px"),
            ],
        );
        let g = mk_el(ns!(svg), "g", &[("transform", "translate(5, 5)")]);
        let rect = mk_el(
            ns!(svg),
            "rect",
            &[("x", "10"), ("y", "5"), ("width", "30"), ("height", "20")],
        );
        let rot_rect = mk_el(
            ns!(svg),
            "rect",
            &[
                ("x", "10"),
                ("y", "5"),
                ("width", "12"),
                ("height", "8"),
                ("transform", "rotate(30 16 9)"),
            ],
        );
        let defs = mk_el(ns!(svg), "defs", &[]);
        let hidden_rect = mk_el(
            ns!(svg),
            "rect",
            &[("x", "0"), ("y", "0"), ("width", "10"), ("height", "10")],
        );
        let path = mk_el(ns!(svg), "path", &[("d", "M 0 0 L 25 0 L 25 10 Z")]);

        dom.append_child(iframe_root, iframe_body);
        dom.append_child(iframe_body, svg);
        dom.append_child(svg, g);
        dom.append_child(g, rect);
        dom.append_child(g, rot_rect);
        dom.append_child(g, path);
        dom.append_child(svg, defs);
        dom.append_child(defs, hidden_rect);

        // Unrotated SVG leaf `<rect>` hits zero-clone O(depth) leaf fast path.
        let g_rect = iframe_client_offset_geom_vals(&gs, &dom, rect, "", "400,300").expect("rect");
        assert_eq!(g_rect[0], 0.0, "SVG borderless rect has 0 clientTop");
        assert_eq!(g_rect[1], 0.0, "SVG borderless rect has 0 clientLeft");
        assert_eq!(g_rect[2], 60.0, "clientWidth matches 30 * 2");
        assert_eq!(g_rect[3], 40.0, "clientHeight matches 20 * 2");
        assert_eq!(g_rect[4], 20.0, "offsetTop matches (5 + 5) * 2");
        assert_eq!(g_rect[5], 30.0, "offsetLeft matches (5 + 10) * 2");

        // `<path>` and rotated `<rect>` use cached zero-clone `svg_iframe_local_geom`.
        let g_path = iframe_client_offset_geom_vals(&gs, &dom, path, "", "400,300").expect("path");
        assert_eq!(g_path[4], 10.0, "path offsetTop matches 5 * 2");
        assert_eq!(g_path[5], 10.0, "path offsetLeft matches 5 * 2");

        let g_rot =
            iframe_client_offset_geom_vals(&gs, &dom, rot_rect, "", "400,300").expect("rot_rect");
        assert!(g_rot[4].is_finite() && g_rot[5].is_finite());

        // `<defs><rect>` has no box -> all zeros.
        let g_hid = iframe_client_offset_geom_vals(&gs, &dom, hidden_rect, "", "400,300")
            .expect("hidden_rect");
        assert_eq!(g_hid, [0.0; 6]);

        // Crucially, `iframe_layout_cache` must STILL hold the empty incremental marker
        // (never materialized a SipHash `HashMap<NodeId, ComputedStyle>` or upgraded to paint!).
        let (has_paint, materialized_styles_len) = gs
            .iframe_layout_cache
            .borrow()
            .as_ref()
            .map(|(_, _, _, _, hp, _, run, _)| (*hp, run.2.len()))
            .expect("iframe_layout_cache should hold incremental marker");
        assert!(
            !has_paint,
            "SVG client_offset_geom must never upgrade iframe to paint layout"
        );
        assert_eq!(
            materialized_styles_len, 0,
            "SVG client_offset_geom must never materialize HashMap<NodeId, ComputedStyle>"
        );
    }
}
