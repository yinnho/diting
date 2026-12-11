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
fn border_px(st: &diting_css::ComputedStyle) -> [f32; 4] {
    if st.border_style.is_none() {
        return [0.0; 4];
    }
    let side = |l: Option<diting_css::Length>| match l {
        Some(diting_css::Length::Px(v)) => v.max(0.0),
        _ => 0.0,
    };
    [
        side(st.border_width.top),
        side(st.border_width.right),
        side(st.border_width.bottom),
        side(st.border_width.left),
    ]
}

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
