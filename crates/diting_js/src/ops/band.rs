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
    // Same page-height cap the full-page render uses — a malicious client
    // requesting a 1e9-viewport must not allocate for it.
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

    // Scrollable content extent: the root scroller's box unioned with every
    // laid-out descendant, clamped up to the viewport — the same union the
    // `scroll_extent` op serves the JS side, so the pump's clamp and
    // window.scrollY agree on the range.
    let root = dom
        .query_selector_all("html")
        .ok()
        .and_then(|v| v.into_iter().next())
        .or_else(|| {
            dom.query_selector_all("body")
                .ok()
                .and_then(|v| v.into_iter().next())
        });
    let mut content_w = vw;
    let mut content_h = vh;
    if let Some(root) = root.filter(|r| rects.contains_key(r)) {
        if let Some(&[ox, oy, ow, oh]) = rects.get(&root) {
            content_w = content_w.max(ow);
            content_h = content_h.max(oh);
            let mut stack = dom.children(root);
            while let Some(cur) = stack.pop() {
                // Same viewport-fixed skip as the scroll_extent op (blitz#841)
                // — the two walks must agree or JS scrollHeight and the
                // pump's clamp disagree on the scroll range.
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
    // The rect union is element-only and the html/body boxes stretch to the
    // viewport, so a bare-text body (no element children) reports no extent
    // past the viewport — its ink lives only in the Text paint items. Folding
    // their wrap-model extent in fixes both readers of content_h: the scroll
    // clamp (blitz#444 fixed overflowing elements but text-only bodies still
    // couldn't scroll past the first screenful) and the print pump's page
    // count (which saw viewport-clamped scrollHeight and cut blank tail
    // pages).
    let (ink_w, ink_h) = diting_layout::paint::text_ink_extent(items);
    content_w = content_w.max(ink_w);
    content_h = content_h.max(ink_h);
    // Viewport overflow propagation (blitz#880, css-overflow-3 §3.3):
    // hidden/clip carried by the root element — its own or handed up by the
    // first body child — makes the viewport itself unscrollable, so the
    // scrolling area collapses to exactly the viewport, overriding the
    // unions above. Same clamp the `scroll_extent` op serves the JS side:
    // the two walks must agree or window.scrollY and the pump's clamp
    // disagree on the scroll range. Page cuts (`cut`, #60) skip this: their
    // origin is not a scroll position, and slide decks carry
    // `html { overflow: hidden }` as a matter of course.
    if !cut {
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
    // Classic viewport bars take client room: the scroll range ends at
    // `content - (viewport - bars)`, not `content - viewport`.
    let (bar_v, bar_h) = if cut {
        (0.0, 0.0)
    } else {
        root.and_then(|r| styles.get(&r))
            .and_then(|st| st.used_scrollbar)
            .map_or((0.0, 0.0), |u| (u.left + u.right, u.top + u.bottom))
    };
    let dx = (if scroll_x.is_finite() {
        scroll_x.max(0.0)
    } else {
        0.0
    })
    .min((content_w - (vw - bar_v)).max(0.0));
    let dy = (if scroll_y.is_finite() {
        scroll_y.max(0.0)
    } else {
        0.0
    })
    .min((content_h - (vh - bar_h)).max(0.0));

    // Sticky v2 paint half: resolve each layout-recorded span to the
    // total its items must carry — sticky spans take the node's read
    // total (box and all), scroller spans subtract the scroller's own
    // offset (its box and clip stay fixed while its content translates).
    // Sticky spans first so a both-node's sticky span precedes its
    // scroller span in the nesting order. Nothing shifted on the page →
    // paint the cached run untouched, zero copy. Per-frame translate, not
    // memoized: paint-only writes re-collect items without bumping the
    // tree epoch, so a cached shifted copy could go stale mid-animation.
    let sticky_map = sticky_shifts(gs, dom);
    // Classic scrollbars follow live scroll offsets, so they are spliced in
    // per paint (never into the cached run). Page cuts (print/PDF) show none.
    let spliced = if cut || collect_text {
        None
    } else {
        super::scrollbar_items::splice(
            dom,
            rects,
            styles,
            items,
            sticky_spans,
            scroller_spans,
            root.filter(|r| rects.contains_key(r)),
            (vw, vh),
            (content_w, content_h),
            (dx, dy),
        )
    };
    let (items, sticky_spans, scroller_spans): (
        &Vec<diting_layout::PaintItem>,
        &Vec<diting_layout::StickySpan>,
        &Vec<diting_layout::StickySpan>,
    ) = match &spliced {
        Some(s) => (&s.items, &s.sticky, &s.scrollers),
        None => (items, sticky_spans, scroller_spans),
    };
    let mut live: Vec<(usize, usize, [f32; 2])> = sticky_spans
        .iter()
        .filter_map(|&(n, s, e)| sticky_map.get(&n).map(|&v| (s, e, v)))
        .collect();
    live.extend(scroller_spans.iter().map(|&(n, s, e)| {
        let [ox, oy] = dom.node_scroll(n);
        let base = sticky_map.get(&n).copied().unwrap_or([0.0, 0.0]);
        (s, e, [base[0] - ox, base[1] - oy])
    }));
    if let Some((s, e)) = spliced.as_ref().and_then(|sp| sp.viewport) {
        live.push((s, e, [dx, dy]));
    }
    // No zero-VALUE filter here: liveness is per-delta inside
    // apply_sticky_to_items (a pinned sticky inside a scroller has total
    // zero yet a nonzero delta over the scroller's base).
    let shifted_items: Option<Vec<diting_layout::PaintItem>> = if live.is_empty() {
        None
    } else {
        Some(diting_layout::apply_sticky_to_items(items, &live))
    };
    let items: &[diting_layout::PaintItem] = shifted_items.as_deref().unwrap_or(items.as_slice());

    // Images the page references but the byte table lacks. Sources come
    // back absolutized against the document URL (resolve_img_source's base
    // join), so the missing entries are directly fetchable and match the
    // table's absolute keys on the re-blit.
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

    // DPR (#185): the vector-text/PDF branch always stays at 1× — its glyph
    // ops are page-space vectors the PDF layer redraws, where device pixels
    // are meaningless. Guard garbage scales the same defensive way.
    let scale = if collect_text || !scale.is_finite() || scale <= 0.0 {
        1.0
    } else {
        scale.clamp(1.0, 3.0)
    };
    // CSS Backgrounds 3 §2.11.2: propagate the root element's (html) background
    // color to the viewport canvas; if html has transparent background and no
    // background-image, fall back to body's background color.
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
    let mut canvas = diting_layout::paint::Canvas::new_filled(
        (vw * scale) as usize,
        (vh * scale) as usize,
        canvas_bg,
    );
    let fonts = diting_layout::diting_fonts::font_book();
    // Vector-text collect: the items the PDF layer will redraw as glyphs drop
    // out of the raster pass (painting both would double the antialiasing).
    // Their ops come back band-local — the writer needs no per-band offset.
    let mut text_ops: Vec<diting_layout::paint::PdfOp> = Vec::new();
    if collect_text {
        let (ops, vectorized) = diting_layout::paint::pdf_text_ops(items, &fonts);
        let background: Vec<diting_layout::PaintItem> = items
            .iter()
            .enumerate()
            .filter(|(i, _)| !vectorized.contains(i))
            .map(|(_, it)| it.clone())
            .collect();
        diting_layout::paint::execute_band(&background, &fonts, &mut canvas, dx, dy);
        let mut ops = ops;
        // Band-window filter: ops are still document-space here (translate
        // below). Drop glyph lines whose baselines fall outside the band
        // (with a font-size margin) so each PDF page carries only its own
        // text instead of the whole document shifted off-page.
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
    } else if (scale - 1.0).abs() > f32::EPSILON {
        let scaled = diting_layout::paint::scale_items(items, scale);
        diting_layout::paint::execute_band(&scaled, &fonts, &mut canvas, dx * scale, dy * scale);
    } else {
        diting_layout::paint::execute_band(items, &fonts, &mut canvas, dx, dy);
    }
    drop(guard);
    Some((
        BandFrame {
            width: canvas.width as u32,
            height: canvas.height as u32,
            rgba: canvas.data,
            dx,
            dy,
            content_size: (content_w, content_h),
            text_ops,
        },
        missing,
    ))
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
    let (mut content_w, mut content_h) = (vw, vh);
    if let Some(h_id) = html {
        if let Some(&[ox, oy, ow, oh]) = rects.get(&h_id) {
            content_w = content_w.max(ow);
            content_h = content_h.max(oh);
            let mut stack = dom.children(h_id);
            while let Some(cur) = stack.pop() {
                if super::layout_run::is_viewport_fixed(dom, styles, cur, h_id) {
                    continue;
                }
                stack.extend(dom.children(cur));
                if let Some(&[x, y, w, h]) = rects.get(&cur) {
                    content_w = content_w.max((x + w - ox).max(0.0));
                    content_h = content_h.max((y + h - oy).max(0.0));
                }
            }
        }
        let (ink_w, ink_h) = diting_layout::paint::text_ink_extent(items);
        content_w = content_w.max(ink_w);
        content_h = content_h.max(ink_h);
        let eff = diting_layout::effective_viewport_overflow(dom, styles, h_id, |id| {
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
    let (bar_v, bar_h) = html
        .and_then(|h| styles.get(&h))
        .and_then(|st| st.used_scrollbar)
        .map_or((0.0, 0.0), |u| (u.left + u.right, u.top + u.bottom));
    let dx = scroll_x.max(0.0).min((content_w - (vw - bar_v)).max(0.0));
    let dy = scroll_y.max(0.0).min((content_h - (vh - bar_h)).max(0.0));

    let spliced = super::scrollbar_items::splice(
        dom,
        rects,
        styles,
        items,
        sticky_spans,
        scroller_spans,
        html,
        (vw, vh),
        (content_w, content_h),
        (dx, dy),
    );
    let (items, scroller_spans): (
        &Vec<diting_layout::PaintItem>,
        &Vec<diting_layout::StickySpan>,
    ) = match &spliced {
        Some(s) => (&s.items, &s.scrollers),
        None => (items, scroller_spans),
    };
    let mut live: Vec<(usize, usize, [f32; 2])> = scroller_spans
        .iter()
        .map(|&(n, s, e)| {
            let [ox, oy] = dom.node_scroll(n);
            (s, e, [-ox, -oy])
        })
        .collect();
    if let Some((s, e)) = spliced.as_ref().and_then(|sp| sp.viewport) {
        live.push((s, e, [dx, dy]));
    }
    let shifted_items = if live.is_empty() {
        None
    } else {
        Some(diting_layout::apply_sticky_to_items(items, &live))
    };
    let items: &[diting_layout::PaintItem] = shifted_items.as_deref().unwrap_or(items.as_slice());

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
    let mut canvas = diting_layout::paint::Canvas::new_filled(
        (vw * scale).round().max(1.0) as usize,
        (vh * scale).round().max(1.0) as usize,
        canvas_bg,
    );
    let fonts = diting_layout::diting_fonts::font_book();
    if (scale - 1.0).abs() > f32::EPSILON {
        let scaled = diting_layout::paint::scale_items(items, scale);
        diting_layout::paint::execute_band(&scaled, &fonts, &mut canvas, dx * scale, dy * scale);
    } else {
        diting_layout::paint::execute_band(items, &fonts, &mut canvas, dx, dy);
    }
    Some(BandFrame {
        width: canvas.width as u32,
        height: canvas.height as u32,
        rgba: canvas.data,
        dx,
        dy,
        content_size: (content_w, content_h),
        text_ops: Vec::new(),
    })
}
