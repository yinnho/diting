// Viewport-band capture family — split out of the god file (ratchet).

#[cfg(feature = "screenshot")]
use super::layout_run::{ensure_paint_layout_run, is_viewport_fixed, sticky_shifts};
#[cfg(feature = "screenshot")]
use super::JsState;

/// One viewport-band frame: RGBA pixels plus the scroll offset actually
/// painted and the document's scrollable extent.
#[cfg(feature = "screenshot")]
pub struct BandFrame {
    pub rgba: Vec<u8>,
    pub width: u32,
    pub height: u32,
    /// The scroll offset actually painted — clamped into
    /// `[0, content − viewport]`, so `metadata.scrollOffsetX/Y` report this,
    /// not the raw request.
    pub dx: f32,
    pub dy: f32,
    /// CSS-pixel content size (root scrollWidth×scrollHeight).
    pub content_size: (f32, f32),
    /// PDF text-layer glyph ops for this band, band-local (vector-text
    /// batch). Empty unless the band was painted via [`band_frame_cut_with_text`].
    pub text_ops: Vec<diting_layout::paint::PdfOp>,
}

/// Paint the viewport band `[dx, dx+vw) × [dy, dy+vh)` of the live tree's
/// cached layout into a viewport-sized canvas — the CDP viewport-capture /
/// screencast frame path. No outerHTML re-parse and no full-page raster:
/// layout is scroll-blind and memoized per tree epoch, so scrolling is a
/// pure re-blit and per-frame cost is independent of page height (the root
/// fix for the ~1.4s/frame full-page re-render the AginxOS report measured).
///
/// Returns the frame plus the absolute img URLs the page references but
/// [`JsState::image_bytes`] lacks — the async caller fetches them (same
/// per-URL policy as `prefetch_render_resources`: page client, SSRF gate,
/// size/timeout caps) via [`store_image_bytes`] and calls again for the
/// image-complete frame. Band paint itself never touches the network.
#[cfg(feature = "screenshot")]
pub fn band_frame(
    gs: &JsState,
    scroll_x: f32,
    scroll_y: f32,
    viewport: (f32, f32),
) -> Option<(BandFrame, Vec<String>)> {
    band_frame_inner(gs, scroll_x, scroll_y, viewport, false, false, 1.0)
}

/// DPR variant of [`band_frame`] (#185): the raster canvas is allocated at
/// `viewport·scale` device pixels and the item stream folds the scale in via
/// [`diting_layout::paint::scale_items`], so edges, gradients and
/// glyphs resolve at device resolution instead of upscaling a 1× bitmap.
/// `dx`/`dy`/`content_size` on the frame stay CSS px — they are scroll
/// semantics, not bitmap geometry.
#[cfg(feature = "screenshot")]
pub fn band_frame_scaled(
    gs: &JsState,
    scroll_x: f32,
    scroll_y: f32,
    viewport: (f32, f32),
    scale: f32,
) -> Option<(BandFrame, Vec<String>)> {
    band_frame_inner(gs, scroll_x, scroll_y, viewport, false, false, scale)
}

/// Page-cut variant for the print/slides pumps (#60): `(x, y)` is a
/// document-space band ORIGIN, not a scroll offset. The only behavioral
/// difference from [`band_frame`] is that the blitz#880 root-overflow
/// collapse must not apply — it exists so `window.scrollY` and the scroll
/// pump agree on the scrollable range, but a page cut is not a scroll.
/// Without this, a slide deck with the standard `html { overflow: hidden }`
/// (translateX carousels all carry it) collapses the extent to the viewport
/// and every emitted page renders the first viewport's frame.
#[cfg(feature = "screenshot")]
pub fn band_frame_cut(
    gs: &JsState,
    x: f32,
    y: f32,
    viewport: (f32, f32),
) -> Option<(BandFrame, Vec<String>)> {
    band_frame_inner(gs, x, y, viewport, false, true, 1.0)
}

/// [`band_frame_cut`] with the PDF text layer collected.
#[cfg(feature = "screenshot")]
pub fn band_frame_cut_with_text(
    gs: &JsState,
    x: f32,
    y: f32,
    viewport: (f32, f32),
) -> Option<(BandFrame, Vec<String>)> {
    band_frame_inner(gs, x, y, viewport, true, true, 1.0)
}

#[cfg(feature = "screenshot")]
#[allow(clippy::too_many_arguments)]
fn compute_scrollable_extent(
    dom: &diting_dom::DomTree,
    rects: &std::collections::HashMap<diting_dom::NodeId, [f32; 4]>,
    styles: &std::collections::HashMap<diting_dom::NodeId, diting_css::ComputedStyle>,
    items: &[diting_layout::PaintItem],
    root: Option<diting_dom::NodeId>,
    viewport: (f32, f32),
    apply_overflow_collapse: bool,
) -> (f32, f32) {
    let (vw, vh) = viewport;
    let mut content_w = vw;
    let mut content_h = vh;
    if let Some(root) = root.filter(|r| rects.contains_key(r)) {
        if let Some(&[ox, oy, ow, oh]) = rects.get(&root) {
            content_w = content_w.max(ow);
            content_h = content_h.max(oh);
            let mut stack = dom.children(root);
            while let Some(cur) = stack.pop() {
                if is_viewport_fixed(dom, styles, cur, root) {
                    continue;
                }
                stack.extend(dom.children(cur));
                if let Some(&[x, y, w, h]) = rects.get(&cur) {
                    content_w = content_w.max((x + w - ox).max(0.0));
                    content_h = content_h.max((y + h - oy).max(0.0));
                }
            }
        }
    }
    let (ink_w, ink_h) = diting_layout::paint::text_ink_extent(items);
    content_w = content_w.max(ink_w);
    content_h = content_h.max(ink_h);
    if apply_overflow_collapse {
        if let Some(root) = root.filter(|r| rects.contains_key(r)) {
            let eff = diting_layout::effective_viewport_overflow(dom, styles, root, |id| {
                rects.contains_key(&id)
            });
            if matches!(
                eff,
                diting_css::Overflow::Hidden | diting_css::Overflow::Clip
            ) {
                content_w = vw;
                content_h = vh;
            }
        }
    }
    (content_w, content_h)
}

#[cfg(feature = "screenshot")]
fn clamp_scroll_offset(
    styles: &std::collections::HashMap<diting_dom::NodeId, diting_css::ComputedStyle>,
    root: Option<diting_dom::NodeId>,
    viewport: (f32, f32),
    content_size: (f32, f32),
    scroll: (f32, f32),
    include_bars: bool,
) -> (f32, f32) {
    let (bar_v, bar_h) = if include_bars {
        root.and_then(|r| styles.get(&r))
            .and_then(|st| st.used_scrollbar)
            .map_or((0.0, 0.0), |u| (u.left + u.right, u.top + u.bottom))
    } else {
        (0.0, 0.0)
    };
    let dx = (if scroll.0.is_finite() {
        scroll.0.max(0.0)
    } else {
        0.0
    })
    .min((content_size.0 - (viewport.0 - bar_v)).max(0.0));
    let dy = (if scroll.1.is_finite() {
        scroll.1.max(0.0)
    } else {
        0.0
    })
    .min((content_size.1 - (viewport.1 - bar_h)).max(0.0));
    (dx, dy)
}

#[cfg(feature = "screenshot")]
struct BandPaintPlan<'a> {
    dom: &'a diting_dom::DomTree,
    rects: &'a std::collections::HashMap<diting_dom::NodeId, [f32; 4]>,
    styles: &'a std::collections::HashMap<diting_dom::NodeId, diting_css::ComputedStyle>,
    items: &'a Vec<diting_layout::PaintItem>,
    sticky_spans: &'a Vec<diting_layout::StickySpan>,
    scroller_spans: &'a Vec<diting_layout::StickySpan>,
    sticky_map: &'a std::collections::HashMap<diting_dom::NodeId, [f32; 2]>,
    root: Option<diting_dom::NodeId>,
    viewport: (f32, f32),
    content_size: (f32, f32),
    offset: (f32, f32),
    canvas_dims: (usize, usize),
    canvas_bg: [u8; 4],
    scale: f32,
    splice_scrollbars: bool,
    collect_text: bool,
}

/// Shared tail for both main-document and iframe-subdocument viewport painting:
/// splices classic scrollbars, applies live sticky/scroller translations, and
/// rasterizes (plus optional PDF text-op extraction) into a [`BandFrame`].
#[cfg(feature = "screenshot")]
fn paint_band_frame(plan: BandPaintPlan<'_>) -> BandFrame {
    let (dx, dy) = plan.offset;
    let (_, vh) = plan.viewport;
    let spliced = if plan.splice_scrollbars {
        super::scrollbar_items::splice(
            plan.dom,
            plan.rects,
            plan.styles,
            plan.items,
            plan.sticky_spans,
            plan.scroller_spans,
            plan.root.filter(|r| plan.rects.contains_key(r)),
            plan.viewport,
            plan.content_size,
            plan.offset,
        )
    } else {
        None
    };
    let (items, sticky_spans, scroller_spans): (
        &Vec<diting_layout::PaintItem>,
        &Vec<diting_layout::StickySpan>,
        &Vec<diting_layout::StickySpan>,
    ) = match &spliced {
        Some(s) => (&s.items, &s.sticky, &s.scrollers),
        None => (plan.items, plan.sticky_spans, plan.scroller_spans),
    };
    let mut live: Vec<(usize, usize, [f32; 2])> = sticky_spans
        .iter()
        .filter_map(|&(n, s, e)| plan.sticky_map.get(&n).map(|&v| (s, e, v)))
        .collect();
    live.extend(scroller_spans.iter().map(|&(n, s, e)| {
        let [ox, oy] = plan.dom.node_scroll(n);
        let base = plan.sticky_map.get(&n).copied().unwrap_or([0.0, 0.0]);
        (s, e, [base[0] - ox, base[1] - oy])
    }));
    if let Some((s, e)) = spliced.as_ref().and_then(|sp| sp.viewport) {
        live.push((s, e, [dx, dy]));
    }
    let shifted_items: Option<Vec<diting_layout::PaintItem>> = if live.is_empty() {
        None
    } else {
        Some(diting_layout::apply_sticky_to_items(items, &live))
    };
    let items: &[diting_layout::PaintItem] = shifted_items.as_deref().unwrap_or(items.as_slice());

    let mut canvas = diting_layout::paint::Canvas::new_filled(
        plan.canvas_dims.0,
        plan.canvas_dims.1,
        plan.canvas_bg,
    );
    let fonts = diting_layout::diting_fonts::font_book();
    let mut text_ops: Vec<diting_layout::paint::PdfOp> = Vec::new();
    if plan.collect_text {
        let (ops, vectorized) = diting_layout::paint::pdf_text_ops(items, &fonts);
        let background: Vec<diting_layout::PaintItem> = items
            .iter()
            .enumerate()
            .filter(|(i, _)| !vectorized.contains(i))
            .map(|(_, it)| it.clone())
            .collect();
        diting_layout::paint::execute_band(&background, &fonts, &mut canvas, dx, dy);
        let mut ops = ops;
        let band_top = dy;
        let band_bottom = dy + vh;
        ops.retain(|op| match op {
            diting_layout::paint::PdfOp::Line(l) => l
                .glyphs
                .iter()
                .any(|g| g.y > band_top - l.font_size * 1.5 && g.y < band_bottom + l.font_size),
            _ => true,
        });
        diting_layout::paint::pdf_ops_translate(&mut ops, dx, dy);
        text_ops = ops;
    } else if (plan.scale - 1.0).abs() > f32::EPSILON {
        let scaled = diting_layout::paint::scale_items(items, plan.scale);
        diting_layout::paint::execute_band(
            &scaled,
            &fonts,
            &mut canvas,
            dx * plan.scale,
            dy * plan.scale,
        );
    } else {
        diting_layout::paint::execute_band(items, &fonts, &mut canvas, dx, dy);
    }
    BandFrame {
        width: canvas.width as u32,
        height: canvas.height as u32,
        rgba: canvas.data,
        dx,
        dy,
        content_size: plan.content_size,
        text_ops,
    }
}

#[cfg(feature = "screenshot")]
fn band_frame_inner(
    gs: &JsState,
    scroll_x: f32,
    scroll_y: f32,
    viewport: (f32, f32),
    collect_text: bool,
    cut: bool,
    scale: f32,
) -> Option<(BandFrame, Vec<String>)> {
    gs.band_paints.set(gs.band_paints.get() + 1);
    let dom = gs.dom.as_ref()?;
    const MAX_BAND: f32 = 16000.0;
    let vw = if viewport.0.is_finite() {
        viewport.0.max(1.0)
    } else {
        1.0
    }
    .min(MAX_BAND);
    let vh = if viewport.1.is_finite() {
        viewport.1.max(1.0)
    } else {
        1.0
    }
    .min(MAX_BAND);

    let epoch = dom.layout_epoch();
    ensure_paint_layout_run(gs, dom, epoch);
    let guard = gs.layout_cache.borrow();
    let (_, (rects, _, styles, items, _, sticky_spans, scroller_spans)) =
        guard.as_ref().filter(|(e, _)| *e == epoch)?;

    let root = dom
        .query_selector_all("html")
        .ok()
        .and_then(|v| v.into_iter().next())
        .or_else(|| {
            dom.query_selector_all("body")
                .ok()
                .and_then(|v| v.into_iter().next())
        });
    let content_size = compute_scrollable_extent(dom, rects, styles, items, root, (vw, vh), !cut);
    let offset = clamp_scroll_offset(
        styles,
        root,
        (vw, vh),
        content_size,
        (scroll_x, scroll_y),
        !cut,
    );
    let sticky_map = sticky_shifts(gs, dom);

    const MAX_BAND_MISSING_IMAGES: usize = 32;
    let mut missing: Vec<String> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    if let Ok(imgs) = dom.query_selector_all("img") {
        let doc_url = gs.document.url();
        let table = gs.image_bytes.borrow();
        for nid in imgs {
            if missing.len() >= MAX_BAND_MISSING_IMAGES {
                break;
            }
            if let Some(src) =
                diting_layout::resolve_img_source(dom, nid, vw, Some(doc_url.as_str()))
            {
                if !table.contains_key(&src) && seen.insert(src.clone()) {
                    missing.push(src);
                }
            }
        }
    }

    let scale = if collect_text || !scale.is_finite() || scale <= 0.0 {
        1.0
    } else {
        scale.clamp(1.0, 3.0)
    };
    let canvas_bg = {
        let blend_over_white = |c: diting_css::Color| -> [u8; 4] {
            if c.3 == 255 {
                [c.0, c.1, c.2, 255]
            } else {
                let a = c.3 as f32 / 255.0;
                let ch =
                    |v: u8| ((v as f32 * a + 255.0 * (1.0 - a)).round().clamp(0.0, 255.0)) as u8;
                [ch(c.0), ch(c.1), ch(c.2), 255]
            }
        };
        let root_st = root.and_then(|r| styles.get(&r));
        if let Some(c) = root_st.and_then(|s| s.background_color).filter(|c| c.3 > 0) {
            blend_over_white(c)
        } else if root_st.is_some_and(|s| s.background_image.is_some()) {
            [255, 255, 255, 255]
        } else {
            let body_bg = dom
                .query_selector_all("body")
                .ok()
                .and_then(|v| v.into_iter().next())
                .and_then(|b| styles.get(&b))
                .and_then(|s| s.background_color)
                .filter(|c| c.3 > 0);
            body_bg
                .map(blend_over_white)
                .unwrap_or([255, 255, 255, 255])
        }
    };
    let frame = paint_band_frame(BandPaintPlan {
        dom,
        rects,
        styles,
        items,
        sticky_spans,
        scroller_spans,
        sticky_map: &sticky_map,
        root,
        viewport: (vw, vh),
        content_size,
        offset,
        canvas_dims: ((vw * scale) as usize, (vh * scale) as usize),
        canvas_bg,
        scale,
        splice_scrollbars: !cut && !collect_text,
        collect_text,
    });
    drop(guard);
    Some((frame, missing))
}

/// Paint the live viewport band of an `<iframe>` orphan subdocument rooted at
/// `root_nid` (`_IframeDocument._root`), preserving its live scroll offsets and
/// classic scrollbar items (`scrollbar_items::splice`).
#[cfg(feature = "screenshot")]
pub fn band_frame_subdoc(
    gs: &JsState,
    root_nid: u32,
    viewport: (f32, f32),
    scale: f32,
) -> Option<BandFrame> {
    let dom = gs.dom.as_ref()?;
    let root = diting_dom::NodeId::new(root_nid);
    if root == dom.document() {
        return None;
    }
    let vw = if viewport.0.is_finite() {
        viewport.0.clamp(1.0, 4096.0)
    } else {
        1.0
    };
    let vh = if viewport.1.is_finite() {
        viewport.1.clamp(1.0, 4096.0)
    } else {
        1.0
    };
    let run = super::layout_run::iframe_layout_run(gs, dom, root, vw, vh);
    let (rects, _, styles, items, _, sticky_spans, scroller_spans) = &*run;
    let html = if rects.contains_key(&root) {
        Some(root)
    } else {
        dom.children(root)
            .into_iter()
            .find(|c| rects.contains_key(c))
    };
    let [scroll_x, scroll_y] = html.map_or([0.0, 0.0], |h| dom.node_scroll(h));
    let content_size = compute_scrollable_extent(dom, rects, styles, items, html, (vw, vh), true);
    let offset = clamp_scroll_offset(
        styles,
        html,
        (vw, vh),
        content_size,
        (scroll_x, scroll_y),
        true,
    );
    let scale = if scale.is_finite() && scale > 0.0 {
        scale.clamp(0.1, 4.0)
    } else {
        1.0
    };
    let root_st = html.and_then(|h| styles.get(&h));
    let body_bg = html.and_then(|h| {
        dom.children(h)
            .into_iter()
            .find(|c| {
                dom.with_node(*c, |n| {
                    n.as_element()
                        .is_some_and(|e| str::eq_ignore_ascii_case(&e.local, "body"))
                })
                .unwrap_or(false)
            })
            .and_then(|b| styles.get(&b))
            .and_then(|s| s.background_color)
            .filter(|c| c.3 > 0)
    });
    let canvas_bg = root_st
        .and_then(|s| s.background_color)
        .filter(|c| c.3 > 0)
        .or(body_bg)
        .map_or([0, 0, 0, 0], |c| [c.0, c.1, c.2, c.3]);
    let empty_sticky = std::collections::HashMap::new();
    Some(paint_band_frame(BandPaintPlan {
        dom,
        rects,
        styles,
        items,
        sticky_spans,
        scroller_spans,
        sticky_map: &empty_sticky,
        root: html,
        viewport: (vw, vh),
        content_size,
        offset,
        canvas_dims: (
            (vw * scale).round().max(1.0) as usize,
            (vh * scale).round().max(1.0) as usize,
        ),
        canvas_bg,
        scale,
        splice_scrollbars: true,
        collect_text: false,
    }))
}
