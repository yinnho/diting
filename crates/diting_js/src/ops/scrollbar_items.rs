// Classic scrollbar paint splice for the viewport-band painter.
//
// The cached layout run is scroll-blind, so the bars (whose thumbs follow the
// live scroll offsets) are generated per paint and spliced into the item
// list: an element's bars right after its clip is popped (so they paint over
// its own content but under later siblings, and translate with any enclosing
// scroller), the viewport's at the very end under a viewport-fixed shift.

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
    border_sides_px as border_px, compute_client_offset_box, compute_scroll_extent, root_html_node,
};

/// `scrollWidth`/`scrollHeight` of one scroll container: its box unioned
/// with every descendant's border box, except that a nested clipping box
/// contributes only itself. rtl boxes grow leftwards, which this engine's
/// left-anchored placement mirrors back into a width.
#[cfg(feature = "screenshot")]
pub(crate) fn element_scroll_extent(
    dom: &DomTree,
    rects: &HashMap<NodeId, [f32; 4]>,
    styles: &HashMap<NodeId, diting_css::ComputedStyle>,
    nid: NodeId,
) -> Option<(f32, f32)> {
    let &[ox, oy, ow, oh] = rects.get(&nid)?;
    let reserved = styles
        .get(&nid)
        .and_then(|st| st.used_scrollbar)
        .unwrap_or_default();
    let (mut max_w, mut max_h) = (
        ow - reserved.left - reserved.right,
        oh - reserved.top - reserved.bottom,
    );
    let mut stack = dom.children(nid);
    while let Some(cur) = stack.pop() {
        let st = styles.get(&cur);
        if st.is_some_and(|s| s.position == Some(diting_css::PositionMode::Fixed)) {
            continue;
        }
        if !st.is_some_and(|s| s.clips_descendants()) {
            stack.extend(dom.children(cur));
        }
        if let Some(&[x, y, w, h]) = rects.get(&cur) {
            max_w = max_w.max((x + w - ox).max(0.0));
            max_h = max_h.max((y + h - oy).max(0.0));
        }
    }
    if let Some(st) = styles.get(&nid) {
        if st.direction == Some(diting_css::TextDirection::Rtl) {
            let [_, br, _, bl] = border_px(st);
            let u = st.used_scrollbar.unwrap_or_default();
            max_w = ow.max(max_w - (bl + u.left) + br + u.right);
        }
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
    styles: &HashMap<NodeId, diting_css::ComputedStyle>,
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
pub(crate) fn iframe_client_offset_geom(
    gs: &super::JsState,
    dom: &DomTree,
    nid: NodeId,
    op_arg: &str,
    ivp_arg: &str,
) -> String {
    let mut root = nid;
    while let Some(p) = dom.get_node(root).and_then(|n| n.parent) {
        root = p;
    }
    if root == dom.document() {
        return "null".into();
    }
    let (vw, vh) = super::layout_run::parse_iframe_viewport(ivp_arg);
    let run = super::layout_run::iframe_layout_run(gs, dom, root, vw, vh);
    let box_rect = run
        .4
        .get(&nid)
        .map(|(r, _)| *r)
        .or_else(|| run.0.get(&nid).copied());
    let Some(rect) = box_rect else {
        return "[0,0,0,0,0,0]".into();
    };
    let [ct, cl, cw, ch, ot, ol] =
        compute_client_offset_box(dom, nid, rect, &run.0, &run.2, &run.4, op_arg, 1.0, &|_| {
            [0.0, 0.0]
        });
    format!("[{ct},{cl},{cw},{ch},{ot},{ol}]")
}

#[cfg(feature = "screenshot")]
pub(crate) fn iframe_scroll_extent(
    gs: &super::JsState,
    dom: &DomTree,
    nid: NodeId,
    root: NodeId,
    ivp_arg: &str,
) -> String {
    let (vw, vh) = super::layout_run::parse_iframe_viewport(ivp_arg);
    let run = super::layout_run::iframe_layout_run(gs, dom, root, vw, vh);
    let Some((max_w, max_h)) =
        compute_scroll_extent(dom, nid, root, &run.0, &run.2, (vw, vh), || {
            diting_layout::paint::text_ink_extent(&run.3)
        })
    else {
        return "null".into();
    };
    format!("[{max_w},{max_h}]")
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
        return Some((2, 0.0));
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
        return Some((2, 0.0));
    }
    None
}

#[cfg(feature = "screenshot")]
fn parse_pair(json_s: &str) -> Option<[f32; 2]> {
    let inner = json_s.strip_prefix('[')?.strip_suffix(']')?;
    let (a, b) = inner.split_once(',')?;
    Some([a.trim().parse().ok()?, b.trim().parse().ok()?])
}

/// Hit-test `nid`'s own classic scrollbar at document-viewport point `(x, y)`
/// (`arg2` = `"x,y@"` for main document or `"x,y@vw,vh"` for an iframe).
/// Returns `"[axis,next]"` (`0` = scrollLeft, `1` = scrollTop, `2` = thumb/corner)
/// or `"null"` when `(x, y)` does not land on an active bar of `nid`.
#[cfg(feature = "screenshot")]
pub(crate) fn scrollbar_hit(gs: &super::JsState, dom: &DomTree, nid: NodeId, arg2: &str) -> String {
    let Some((coords_s, ivp_s)) = arg2.split_once('@') else {
        return "null".into();
    };
    let Some((xs, ys)) = coords_s.split_once(',') else {
        return "null".into();
    };
    let (Ok(x), Ok(y)) = (xs.trim().parse::<f32>(), ys.trim().parse::<f32>()) else {
        return "null".into();
    };
    let mut root = nid;
    while let Some(p) = dom.get_node(root).and_then(|n| n.parent) {
        root = p;
    }
    let in_main = root == dom.document();
    if in_main {
        let epoch = dom.layout_epoch();
        super::layout_run::ensure_layout_run(gs, dom, epoch);
        let shifts = super::layout_run::sticky_shifts(gs, dom);
        let guard = gs.layout_cache.borrow();
        let Some((_, run)) = guard.as_ref().filter(|(e, _)| *e == epoch) else {
            return "null".into();
        };
        let html = dom
            .children(root)
            .into_iter()
            .find(|c| run.2.contains_key(c));
        let Some(st) = run.2.get(&nid) else {
            return "null".into();
        };
        let Some(u) = st.used_scrollbar else {
            return "null".into();
        };
        if Some(nid) == html {
            let (vw, vh) = gs.viewport;
            drop(guard);
            let Some([sw, sh]) = super::dom_style::scroll_extent_vals(gs, dom, Some(nid), "")
            else {
                return "null".into();
            };
            let scroll = [sw as f32, sh as f32];
            let off = [gs.scroll_offset.0, gs.scroll_offset.1];
            return match hit_bar_geom(x, y, [0.0, 0.0, vw, vh], [0.0; 4], u, scroll, off, false) {
                Some((ax, v)) => format!("[{ax},{v}]"),
                None => "null".into(),
            };
        }
        let Some(&[bx, by, bw, bh]) = run.0.get(&nid) else {
            return "null".into();
        };
        let (sx, sy) = if super::layout_run::is_in_viewport_fixed_subtree(dom, &run.2, nid) {
            (0.0, 0.0)
        } else {
            gs.scroll_offset
        };
        let sh = shifts.get(&nid).copied().unwrap_or([0.0, 0.0]);
        let Some((sw, sh_ext)) = element_scroll_extent(dom, &run.0, &run.2, nid) else {
            return "null".into();
        };
        let off = dom.node_scroll(nid);
        let rtl = st.direction == Some(diting_css::TextDirection::Rtl);
        let border = border_px(st);
        match hit_bar_geom(
            x,
            y,
            [bx + sh[0] - sx, by + sh[1] - sy, bw, bh],
            border,
            u,
            [sw, sh_ext],
            off,
            rtl,
        ) {
            Some((ax, v)) => format!("[{ax},{v}]"),
            None => "null".into(),
        }
    } else {
        let (vw, vh) = super::layout_run::parse_iframe_viewport(ivp_s);
        let run = super::layout_run::iframe_layout_run(gs, dom, root, vw, vh);
        let html = root_html_node(dom, root, &run.2);
        let Some(st) = run.2.get(&nid) else {
            return "null".into();
        };
        let Some(u) = st.used_scrollbar else {
            return "null".into();
        };
        if Some(nid) == html {
            let Some(scroll) = parse_pair(&iframe_scroll_extent(gs, dom, nid, root, ivp_s)) else {
                return "null".into();
            };
            let off = dom.node_scroll(nid);
            return match hit_bar_geom(x, y, [0.0, 0.0, vw, vh], [0.0; 4], u, scroll, off, false) {
                Some((ax, v)) => format!("[{ax},{v}]"),
                None => "null".into(),
            };
        }
        let Some(&[bx, by, bw, bh]) = run.0.get(&nid) else {
            return "null".into();
        };
        let (mut anc_sx, mut anc_sy) = (0.0f32, 0.0f32);
        let mut cur = dom.get_node(nid).and_then(|n| n.parent);
        while let Some(anc) = cur {
            if Some(anc) == html || super::layout_run::is_element_scroller(dom, &run.0, &run.2, anc)
            {
                let o = dom.node_scroll(anc);
                anc_sx += o[0];
                anc_sy += o[1];
            }
            if Some(anc) == html {
                break;
            }
            cur = dom.get_node(anc).and_then(|n| n.parent);
        }
        let Some((sw, sh_ext)) = element_scroll_extent(dom, &run.0, &run.2, nid) else {
            return "null".into();
        };
        let off = dom.node_scroll(nid);
        let rtl = st.direction == Some(diting_css::TextDirection::Rtl);
        match hit_bar_geom(
            x,
            y,
            [bx - anc_sx, by - anc_sy, bw, bh],
            border_px(st),
            u,
            [sw, sh_ext],
            off,
            rtl,
        ) {
            Some((ax, v)) => format!("[{ax},{v}]"),
            None => "null".into(),
        }
    }
}
