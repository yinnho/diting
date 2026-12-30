// Viewport-band capture family — split out of the god file (ratchet).

#[cfg(feature = "screenshot")]
use super::JsState;
#[cfg(feature = "screenshot")]
use super::layout_run::{ensure_paint_layout_run, is_viewport_fixed, sticky_shifts};

/// Alpha-composite a clipped source RGBA buffer (`sub_w x sub_h`) onto a
/// destination RGBA buffer (`bw x bh`) at top-left offset `(dst_x0, dst_y0)`.
#[cfg(feature = "screenshot")]
#[allow(clippy::too_many_arguments)]
pub fn blit_rgba_clipped(
    dst: &mut [u8],
    bw: usize,
    bh: usize,
    src: &[u8],
    sub_w: usize,
    sub_h: usize,
    dst_x0: i64,
    dst_y0: i64,
) {
    let Some(src_bytes) = sub_w.checked_mul(sub_h).and_then(|n| n.checked_mul(4)) else {
        return;
    };
    let Some(dst_bytes) = bw.checked_mul(bh).and_then(|n| n.checked_mul(4)) else {
        return;
    };
    if src.len() < src_bytes || dst.len() < dst_bytes || sub_w == 0 || sub_h == 0 {
        return;
    }
    let y_start = dst_y0.saturating_neg().max(0) as u64;
    let y_end = (bh as i64).saturating_sub(dst_y0).max(0) as u64;
    let sy_start = y_start.min(sub_h as u64) as usize;
    let sy_end = y_end.min(sub_h as u64) as usize;
    let x_start = dst_x0.saturating_neg().max(0) as u64;
    let x_end = (bw as i64).saturating_sub(dst_x0).max(0) as u64;
    let sx_start = x_start.min(sub_w as u64) as usize;
    let sx_end = x_end.min(sub_w as u64) as usize;
    if sy_start >= sy_end || sx_start >= sx_end {
        return;
    }
    for sy in sy_start..sy_end {
        let dy = (dst_y0 + sy as i64) as usize;
        for sx in sx_start..sx_end {
            let dx = (dst_x0 + sx as i64) as usize;
            let si = (sy * sub_w + sx) * 4;
            let sa = src[si + 3] as u16;
            if sa == 0 {
                continue;
            }
            let di = (dy * bw + dx) * 4;
            if sa == 255 {
                dst[di..di + 4].copy_from_slice(&src[si..si + 4]);
            } else {
                let inv = 255 - sa;
                dst[di] = ((src[si] as u16 * sa + dst[di] as u16 * inv) / 255) as u8;
                dst[di + 1] = ((src[si + 1] as u16 * sa + dst[di + 1] as u16 * inv) / 255) as u8;
                dst[di + 2] = ((src[si + 2] as u16 * sa + dst[di + 2] as u16 * inv) / 255) as u8;
                dst[di + 3] = 255;
            }
        }
    }
}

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
pub(super) fn compute_scrollable_extent(
    dom: &diting_dom::DomTree,
    rects: &std::collections::HashMap<diting_dom::NodeId, [f32; 4]>,
    styles: &diting_layout::SharedStyleMap,
    items: &[diting_layout::PaintItem],
    root: Option<diting_dom::NodeId>,
    viewport: (f32, f32),
    apply_overflow_collapse: bool,
) -> (f32, f32) {
    let (vw, vh) = viewport;
    let mut content_w = vw;
    let mut content_h = vh;
    if let Some(root) = root.filter(|r| rects.contains_key(r))
        && let Some(&[ox, oy, ow, oh]) = rects.get(&root)
    {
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
    let (ink_w, ink_h) = diting_layout::paint::text_ink_extent(items);
    content_w = content_w.max(ink_w);
    content_h = content_h.max(ink_h);
    if apply_overflow_collapse && let Some(root) = root.filter(|r| rects.contains_key(r)) {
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
    (content_w, content_h)
}

#[cfg(feature = "screenshot")]
pub(super) fn clamp_scroll_offset(
    styles: &diting_layout::SharedStyleMap,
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
    styles: &'a diting_layout::SharedStyleMap,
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

#[cfg(feature = "screenshot")]
pub(super) struct PreparedBandItems<'a> {
    base: &'a [diting_layout::PaintItem],
    spliced: Option<super::scrollbar_items::Spliced>,
    shifted: Option<Vec<diting_layout::PaintItem>>,
}

#[cfg(feature = "screenshot")]
impl<'a> PreparedBandItems<'a> {
    pub(super) fn items(&self) -> &[diting_layout::PaintItem] {
        self.shifted
            .as_deref()
            .or_else(|| self.spliced.as_ref().map(|s| s.items.as_slice()))
            .unwrap_or(self.base)
    }

    pub(super) fn viewport_span(&self) -> Option<(usize, usize)> {
        self.spliced.as_ref().and_then(|s| s.viewport)
    }
}

#[cfg(feature = "screenshot")]
#[allow(clippy::too_many_arguments)]
pub(super) fn prepare_band_items<'a>(
    dom: &diting_dom::DomTree,
    rects: &std::collections::HashMap<diting_dom::NodeId, [f32; 4]>,
    styles: &diting_layout::SharedStyleMap,
    items: &'a Vec<diting_layout::PaintItem>,
    sticky_spans: &Vec<diting_layout::StickySpan>,
    scroller_spans: &Vec<diting_layout::StickySpan>,
    sticky_map: &std::collections::HashMap<diting_dom::NodeId, [f32; 2]>,
    root: Option<diting_dom::NodeId>,
    viewport: (f32, f32),
    content_size: (f32, f32),
    offset: (f32, f32),
    splice_scrollbars: bool,
) -> PreparedBandItems<'a> {
    let (dx, dy) = offset;
    let spliced = if splice_scrollbars {
        super::scrollbar_items::splice(
            dom,
            rects,
            styles,
            items,
            sticky_spans,
            scroller_spans,
            root.filter(|r| rects.contains_key(r)),
            viewport,
            content_size,
            offset,
        )
    } else {
        None
    };
    let (src_items, sticky_sp, scroller_sp) = match &spliced {
        Some(s) => (&s.items, &s.sticky, &s.scrollers),
        None => (items, sticky_spans, scroller_spans),
    };
    let mut live: Vec<(usize, usize, [f32; 2])> = sticky_sp
        .iter()
        .filter_map(|&(n, s, e)| sticky_map.get(&n).map(|&v| (s, e, v)))
        .collect();
    live.extend(scroller_sp.iter().map(|&(n, s, e)| {
        let [ox, oy] = dom.node_scroll(n);
        let base = sticky_map.get(&n).copied().unwrap_or([0.0, 0.0]);
        (s, e, [base[0] - ox, base[1] - oy])
    }));
    if let Some((s, e)) = spliced.as_ref().and_then(|sp| sp.viewport) {
        live.push((s, e, [dx, dy]));
    }
    let shifted =
        (!live.is_empty()).then(|| diting_layout::apply_sticky_to_items(src_items, &live));
    PreparedBandItems {
        base: items.as_slice(),
        spliced,
        shifted,
    }
}

/// Shared tail for both main-document and iframe-subdocument viewport painting:
/// splices classic scrollbars, applies live sticky/scroller translations, and
/// rasterizes (plus optional PDF text-op extraction) into a [`BandFrame`].
#[cfg(feature = "screenshot")]
fn paint_band_frame(plan: BandPaintPlan<'_>) -> BandFrame {
    let (dx, dy) = plan.offset;
    let (_, vh) = plan.viewport;
    let prepared = prepare_band_items(
        plan.dom,
        plan.rects,
        plan.styles,
        plan.items,
        plan.sticky_spans,
        plan.scroller_spans,
        plan.sticky_map,
        plan.root,
        plan.viewport,
        plan.content_size,
        plan.offset,
        plan.splice_scrollbars,
    );
    let items: &[diting_layout::PaintItem] = prepared.items();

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
        #[cfg(feature = "gpu")]
        let painted = diting_gpu::execute_band_gpu(
            &scaled,
            &fonts,
            &mut canvas,
            dx * plan.scale,
            dy * plan.scale,
        );
        #[cfg(not(feature = "gpu"))]
        let painted = false;
        if !painted {
            #[cfg(feature = "gpu")]
            let mat = crate::ops::canvas::materialize_gpu_canvas_items(&scaled);
            #[cfg(feature = "gpu")]
            let cpu_items = mat.as_deref().unwrap_or(&scaled);
            #[cfg(not(feature = "gpu"))]
            let cpu_items = &scaled;
            diting_layout::paint::execute_band_parallel(
                cpu_items,
                &fonts,
                &mut canvas,
                dx * plan.scale,
                dy * plan.scale,
            );
        }
    } else {
        #[cfg(feature = "gpu")]
        let painted = diting_gpu::execute_band_gpu(items, &fonts, &mut canvas, dx, dy);
        #[cfg(not(feature = "gpu"))]
        let painted = false;
        if !painted {
            #[cfg(feature = "gpu")]
            let mat = crate::ops::canvas::materialize_gpu_canvas_items(items);
            #[cfg(feature = "gpu")]
            let cpu_items = mat.as_deref().unwrap_or(items);
            #[cfg(not(feature = "gpu"))]
            let cpu_items = items;
            diting_layout::paint::execute_band_parallel(cpu_items, &fonts, &mut canvas, dx, dy);
        }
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

    let epoch = ensure_paint_layout_run(gs, dom, dom.layout_epoch());
    let sticky_map = sticky_shifts(gs, dom);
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

    let missing = collect_missing_band_images(gs, dom, vw);
    let scale = if collect_text || !scale.is_finite() || scale <= 0.0 {
        1.0
    } else {
        scale.clamp(1.0, 3.0)
    };
    let canvas_bg = compute_canvas_bg(dom, root, styles);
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

/// Compute the effective scale and backing-buffer pixel dimensions for an
/// iframe subdocument capture, proportionally reducing `scale` so neither axis
/// exceeds 4096 px (preventing right/bottom cropping on wide or tall scaled
/// iframes) and capping total pixels at 16M px (`MAX_SUBDOC_CAPTURE_PIXELS`).
#[cfg(feature = "screenshot")]
fn cap_subdoc_scale_and_dims(vw: f32, vh: f32, scale: f32) -> (f32, usize, usize) {
    const MAX_SUBDOC_CAPTURE_DIM: f32 = 4096.0;
    const MAX_SUBDOC_CAPTURE_PIXELS: u64 = 16_777_216;
    let mut scale = if scale.is_finite() && scale > 0.0 {
        scale.clamp(0.1, 4.0)
    } else {
        1.0
    };
    if vw > 0.0 && vh > 0.0 {
        scale = scale
            .min(MAX_SUBDOC_CAPTURE_DIM / vw)
            .min(MAX_SUBDOC_CAPTURE_DIM / vh)
            .max(0.1);
    }
    let raw_w = (vw * scale).round().max(1.0) as u64;
    let raw_h = (vh * scale).round().max(1.0) as u64;
    if raw_w.saturating_mul(raw_h) > MAX_SUBDOC_CAPTURE_PIXELS {
        let factor = (MAX_SUBDOC_CAPTURE_PIXELS as f64 / (raw_w as f64 * raw_h as f64)).sqrt();
        scale = (scale as f64 * factor).max(0.1) as f32;
    }
    let cw_px = ((vw * scale).round().max(1.0) as usize).min(MAX_SUBDOC_CAPTURE_DIM as usize);
    let ch_px = ((vh * scale).round().max(1.0) as usize).min(MAX_SUBDOC_CAPTURE_DIM as usize);
    (scale, cw_px, ch_px)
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
    band_frame_subdoc_with_base(gs, root_nid, None, viewport, scale)
}

/// Like [`band_frame_subdoc`], resolving relative `<img>` URLs inside the
/// iframe against `doc_url` so fetched subdocument images render instead of
/// grey placeholders.
#[cfg(feature = "screenshot")]
pub fn band_frame_subdoc_with_base(
    gs: &JsState,
    root_nid: u32,
    doc_url: Option<&str>,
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
    let run = super::layout_run::iframe_layout_run_paint(gs, dom, root, vw, vh, doc_url);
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
    let (scale, cw_px, ch_px) = cap_subdoc_scale_and_dims(vw, vh, scale);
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
        canvas_dims: (cw_px, ch_px),
        canvas_bg,
        scale,
        splice_scrollbars: true,
        collect_text: false,
    }))
}

#[cfg(feature = "screenshot")]
pub(super) fn collect_missing_band_images(
    gs: &JsState,
    dom: &diting_dom::DomTree,
    vw: f32,
) -> Vec<String> {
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
                && !table.contains_key(&src)
                && seen.insert(src.clone())
            {
                missing.push(src);
            }
        }
    }
    missing
}

/// Collect missing `<img>` URLs inside an orphan `<iframe>` subdocument rooted
/// at `root_nid`, resolving relative URLs against the iframe's own `doc_url`.
#[cfg(feature = "screenshot")]
pub fn collect_missing_subdoc_images(
    gs: &JsState,
    root_nid: u32,
    doc_url: &str,
    vw: f32,
) -> Vec<String> {
    const MAX_SUBDOC_MISSING_IMAGES: usize = 16;
    let Some(dom) = gs.dom.as_ref() else {
        return Vec::new();
    };
    let root = diting_dom::NodeId::new(root_nid);
    if root == dom.document() {
        return Vec::new();
    }
    let Ok(imgs) = dom.query_selector_all_from(root, "img") else {
        return Vec::new();
    };
    let base_owned = if doc_url.is_empty() {
        gs.document.url()
    } else {
        doc_url.to_string()
    };
    let table = gs.image_bytes.borrow();
    let mut missing = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for nid in imgs {
        if missing.len() >= MAX_SUBDOC_MISSING_IMAGES {
            break;
        }
        if let Some(src) =
            diting_layout::resolve_img_source(dom, nid, vw, Some(base_owned.as_str()))
            && !table.contains_key(&src)
            && seen.insert(src.clone())
        {
            missing.push(src);
        }
    }
    missing
}

#[cfg(feature = "screenshot")]
pub(super) fn compute_canvas_bg(
    dom: &diting_dom::DomTree,
    root: Option<diting_dom::NodeId>,
    styles: &diting_layout::SharedStyleMap,
) -> [u8; 4] {
    let blend_over_white = |c: diting_css::Color| -> [u8; 4] {
        if c.3 == 255 {
            [c.0, c.1, c.2, 255]
        } else {
            let a = c.3 as f32 / 255.0;
            let ch = |v: u8| ((v as f32 * a + 255.0 * (1.0 - a)).round().clamp(0.0, 255.0)) as u8;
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
}

/// Hard cap on device pixels allocated for one live RGBA capture (64M px = 256 MiB RGBA8).
#[cfg(feature = "screenshot")]
pub const MAX_CAPTURE_PIXELS: u64 = 64 * 1024 * 1024;

/// Parameters for [`capture_live_rgba`], the single-source live screenshot
/// rasterizer serving viewport, full-page, selector crop, and CDP captures.
#[cfg(feature = "screenshot")]
pub struct LiveCaptureOptions<'a> {
    pub viewport: (f32, f32),
    pub scroll: (f32, f32),
    pub scale: f32,
    pub full_page: bool,
    pub selector: Option<&'a str>,
    pub selector_all: bool,
    pub splice_scrollbars: bool,
    pub root_bg_url: Option<&'a str>,
    /// Optional explicit CSS-px clip `(x, y, w, h)` in document space.
    pub clip: Option<(f32, f32, f32, f32)>,
}

/// Output of [`capture_live_rgba`]: raw RGBA8 pixels plus matched CSS-px
/// element rects (`[x, y, width, height]`) when a selector was requested.
#[cfg(feature = "screenshot")]
pub struct LiveCaptureFrame {
    pub rgba: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub dx: f32,
    pub dy: f32,
    pub content_size: (f32, f32),
    pub rects: Vec<[f64; 4]>,
}

/// Resolve an element's CSS-px bounding box from the live layout rects map,
/// falling back to the union of descendant boxes for inline elements.
#[cfg(feature = "screenshot")]
fn resolve_live_element_rect(
    dom: &diting_dom::DomTree,
    rects: &std::collections::HashMap<diting_dom::NodeId, [f32; 4]>,
    id: diting_dom::NodeId,
) -> Option<[f64; 4]> {
    if let Some(&[x, y, w, h]) = rects.get(&id) {
        return Some([x as f64, y as f64, w as f64, h as f64]);
    }
    let mut acc: Option<[f64; 4]> = None;
    let mut stack = vec![id];
    while let Some(cur) = stack.pop() {
        if let Some(&[x, y, w, h]) = rects.get(&cur) {
            let b = [x as f64, y as f64, w as f64, h as f64];
            acc = Some(match acc.take() {
                None => b,
                Some(a) => {
                    let min_x = a[0].min(b[0]);
                    let min_y = a[1].min(b[1]);
                    let max_x = (a[0] + a[2]).max(b[0] + b[2]);
                    let max_y = (a[1] + a[3]).max(b[1] + b[3]);
                    [min_x, min_y, max_x - min_x, max_y - min_y]
                }
            });
        }
        stack.extend(dom.children(cur));
    }
    acc
}

/// Single-source live RGBA capture over the memoized live DOM/CSS/layout run.
/// Preserves live form values, Shadow DOM, dynamic CSSStyleSheets, and canvas
/// bitmaps across viewport, full-page, selector crop, and `selector_all` modes.
#[cfg(feature = "screenshot")]
pub fn capture_live_rgba(
    gs: &JsState,
    opts: &LiveCaptureOptions<'_>,
) -> Result<(LiveCaptureFrame, Vec<String>), String> {
    gs.band_paints.set(gs.band_paints.get() + 1);
    let dom = gs
        .dom
        .as_ref()
        .ok_or_else(|| "no live document available for capture".to_string())?;

    const MAX_DIM: f32 = 16_000.0;
    let vw = if opts.viewport.0.is_finite() {
        opts.viewport.0.max(1.0)
    } else {
        1.0
    }
    .min(MAX_DIM);
    let vh = if opts.viewport.1.is_finite() {
        opts.viewport.1.max(1.0)
    } else {
        1.0
    }
    .min(MAX_DIM);

    let epoch = ensure_paint_layout_run(gs, dom, dom.layout_epoch());
    let pre_sticky_map =
        if opts.clip.is_none() && !opts.full_page && (opts.selector.is_none() || opts.selector_all)
        {
            Some(sticky_shifts(gs, dom))
        } else {
            None
        };
    let guard = gs.layout_cache.borrow();
    let (_, (rects, _, styles, items, _, sticky_spans, scroller_spans)) = guard
        .as_ref()
        .filter(|(e, _)| *e == epoch)
        .ok_or_else(|| "live layout cache unavailable for capture".to_string())?;

    let root = dom
        .query_selector_all("html")
        .ok()
        .and_then(|v| v.into_iter().next())
        .or_else(|| {
            dom.query_selector_all("body")
                .ok()
                .and_then(|v| v.into_iter().next())
        });

    let apply_overflow_collapse = !opts.full_page && opts.selector.is_none();
    let content_size = compute_scrollable_extent(
        dom,
        rects,
        styles,
        items,
        root,
        (vw, vh),
        apply_overflow_collapse,
    );

    let eff_scale = if !opts.scale.is_finite() || opts.scale <= 0.0 {
        1.0f32
    } else {
        opts.scale.clamp(1.0, 3.0)
    };
    let mut out_rects: Vec<[f64; 4]> = Vec::new();
    let min_clip_css = (1.0f32 / eff_scale).min(0.5);
    let mut crop: Option<(f32, f32, f32, f32)> = match opts.clip {
        Some((x, y, w, h)) => {
            if !x.is_finite() || !y.is_finite() || !w.is_finite() || !h.is_finite() {
                return Err("screenshot clip coordinates must be finite".into());
            }
            Some((
                x.max(0.0),
                y.max(0.0),
                w.clamp(min_clip_css, MAX_DIM),
                h.clamp(min_clip_css, MAX_DIM),
            ))
        }
        None => None,
    };
    if let Some(sel) = opts.selector {
        let matched = dom
            .query_selector_all(sel)
            .map_err(|e| format!("invalid selector {sel:?}: {e}"))?;
        if opts.selector_all {
            out_rects = matched
                .iter()
                .filter_map(|&id| resolve_live_element_rect(dom, rects, id))
                .collect();
        } else {
            let id = matched
                .first()
                .copied()
                .ok_or_else(|| format!("selector {sel:?} matched no element"))?;
            let r = resolve_live_element_rect(dom, rects, id)
                .ok_or_else(|| format!("selector {sel:?} matched an element with no layout box"))?;
            if r[2] < 0.5 || r[3] < 0.5 {
                return Err(format!(
                    "selector {sel:?} matched an element with no layout box ({}x{}). \
                     Inline elements (bare <a>/<span> with text) carry no box - \
                     target a block ancestor instead",
                    r[2], r[3]
                ));
            }
            let cw = (r[2] as f32).min(MAX_DIM);
            let ch = (r[3] as f32).min(MAX_DIM);
            crop = Some((r[0].max(0.0) as f32, r[1].max(0.0) as f32, cw, ch));
            out_rects.push(r);
        }
    }

    let missing = collect_missing_band_images(gs, dom, vw);

    let scale = if !opts.scale.is_finite() || opts.scale <= 0.0 {
        1.0
    } else {
        opts.scale.clamp(1.0, 3.0)
    };

    let (offset, paint_vp, canvas_w, canvas_h, splice_scrollbars, use_sticky) =
        if let Some((cx, cy, cw, ch)) = crop {
            (
                (cx, cy),
                (cw, ch),
                (cw * scale).round().max(1.0) as usize,
                (ch * scale).round().max(1.0) as usize,
                false,
                false,
            )
        } else if opts.full_page {
            let page_h = content_size.1.max(vh).min(MAX_DIM);
            (
                (0.0, 0.0),
                (vw, page_h),
                (vw * scale).round().max(1.0) as usize,
                (page_h * scale).round().max(1.0) as usize,
                false,
                false,
            )
        } else {
            let off = clamp_scroll_offset(
                styles,
                root,
                (vw, vh),
                content_size,
                opts.scroll,
                opts.splice_scrollbars,
            );
            (
                off,
                (vw, vh),
                (vw * scale) as usize,
                (vh * scale) as usize,
                opts.splice_scrollbars,
                true,
            )
        };

    if canvas_w == 0
        || canvas_h == 0
        || (canvas_w as u64)
            .checked_mul(canvas_h as u64)
            .is_none_or(|px| px > MAX_CAPTURE_PIXELS)
    {
        return Err(format!(
            "Unable to capture screenshot: {canvas_w}x{canvas_h} device px exceeds cap"
        ));
    }

    let canvas_bg = compute_canvas_bg(dom, root, styles);

    let sticky_map = if use_sticky {
        pre_sticky_map.unwrap_or_else(|| std::rc::Rc::new(std::collections::HashMap::new()))
    } else {
        std::rc::Rc::new(std::collections::HashMap::new())
    };

    let mut frame = paint_band_frame(BandPaintPlan {
        dom,
        rects,
        styles,
        items,
        sticky_spans,
        scroller_spans,
        sticky_map: &sticky_map,
        root,
        viewport: paint_vp,
        content_size,
        offset,
        canvas_dims: (canvas_w, canvas_h),
        canvas_bg,
        scale,
        splice_scrollbars,
        collect_text: false,
    });
    drop(guard);
    if !opts.full_page
        && opts.selector.is_none()
        && let Some(bg_url) = opts.root_bg_url
    {
        let bytes = gs.image_bytes.borrow().get(bg_url).cloned();
        if let Some(bytes) = bytes
            && let Some(decoded) = diting_layout::image::decode_bytes(&bytes)
        {
            composite_root_bg_rgba(
                &decoded,
                frame.width as usize,
                frame.height as usize,
                &mut frame.rgba,
            );
        }
    }
    Ok((
        LiveCaptureFrame {
            rgba: frame.rgba,
            width: frame.width,
            height: frame.height,
            dx: frame.dx,
            dy: frame.dy,
            content_size: frame.content_size,
            rects: out_rects,
        },
        missing,
    ))
}

#[cfg(feature = "screenshot")]
fn composite_root_bg_rgba(
    decoded: &diting_layout::DecodedImage,
    w: usize,
    h: usize,
    rgba: &mut [u8],
) {
    let (iw, ih) = (decoded.width as usize, decoded.height as usize);
    if iw == 0 || ih == 0 || decoded.rgba.len() < iw * ih * 4 {
        return;
    }
    for y in 0..h {
        let sy = y % ih;
        for x in 0..w {
            let dst_idx = (y * w + x) * 4;
            if dst_idx + 3 >= rgba.len() {
                continue;
            }
            if rgba[dst_idx] == 255
                && rgba[dst_idx + 1] == 255
                && rgba[dst_idx + 2] == 255
                && rgba[dst_idx + 3] == 255
            {
                let sx = x % iw;
                let src_idx = (sy * iw + sx) * 4;
                let sa = decoded.rgba[src_idx + 3] as f32 / 255.0;
                if sa >= 1.0 {
                    rgba[dst_idx] = decoded.rgba[src_idx];
                    rgba[dst_idx + 1] = decoded.rgba[src_idx + 1];
                    rgba[dst_idx + 2] = decoded.rgba[src_idx + 2];
                    rgba[dst_idx + 3] = 255;
                } else if sa > 0.0 {
                    for c in 0..3 {
                        let v = decoded.rgba[src_idx + c] as f32 * sa + 255.0 * (1.0 - sa);
                        rgba[dst_idx + c] = v.round().clamp(0.0, 255.0) as u8;
                    }
                    rgba[dst_idx + 3] = 255;
                }
            }
        }
    }
}

#[cfg(all(test, feature = "screenshot"))]
mod p2_9_tests {
    use super::{band_frame_subdoc_with_base, cap_subdoc_scale_and_dims};
    use crate::ops::JsState;
    use diting_dom::{NodeData, parse_html};
    use diting_html5ever::{LocalName, QualName, ns};

    #[test]
    fn p2_9_cap_subdoc_scale_and_dims_scales_proportionally_without_cropping() {
        // Wide scaled iframe: 3000 x 400 @ 2.0 -> scale drops proportionally to 4096/3000.
        let (s_wide, w_wide, h_wide) = cap_subdoc_scale_and_dims(3000.0, 400.0, 2.0);
        assert!(
            (s_wide - (4096.0 / 3000.0)).abs() < 1e-5,
            "got scale={s_wide}"
        );
        assert_eq!(w_wide, 4096);
        assert_eq!(h_wide, (400.0 * s_wide).round() as usize);
        assert!(
            h_wide < 800,
            "height must scale proportionally, got {h_wide}"
        );

        // Tall scaled iframe: 400 x 3000 @ 2.0 -> scale drops proportionally to 4096/3000.
        let (s_tall, w_tall, h_tall) = cap_subdoc_scale_and_dims(400.0, 3000.0, 2.0);
        assert!(
            (s_tall - (4096.0 / 3000.0)).abs() < 1e-5,
            "got scale={s_tall}"
        );
        assert_eq!(h_tall, 4096);
        assert_eq!(w_tall, (400.0 * s_tall).round() as usize);

        // Normal iframe stays at requested scale untouched.
        let (s_norm, w_norm, h_norm) = cap_subdoc_scale_and_dims(300.0, 200.0, 2.0);
        assert_eq!(s_norm, 2.0);
        assert_eq!((w_norm, h_norm), (600, 400));
    }

    #[test]
    fn p2_9_wide_scaled_subdoc_paints_right_edge_without_cropping() {
        let dom = parse_html("<!doctype html><html><body></body></html>");
        let make_el = |tag: &str, style: &str| {
            let id = dom.new_node(NodeData::Element {
                name: QualName::new(None, ns!(html), LocalName::from(tag)),
                attrs: Vec::new(),
                template_contents: None,
                mathml_annotation_xml_integration_point: false,
                live_value: None,
                live_checked: None,
                live_indeterminate: false,
            });
            dom.set_attribute_noted(id, "style", style);
            id
        };
        let root = make_el("html", "margin:0;padding:0;overflow:hidden");
        let body = make_el(
            "body",
            "margin:0;padding:0;position:relative;width:3000px;height:200px;background:#ffffff",
        );
        let right_marker = make_el(
            "div",
            "position:absolute;left:2850px;top:0;width:150px;height:200px;background:#ff0000",
        );
        dom.append_child(root, body);
        dom.append_child(body, right_marker);

        let mut gs = JsState::new();
        gs.dom = Some(dom);
        let frame = band_frame_subdoc_with_base(&gs, root.raw(), None, (3000.0, 200.0), 2.0)
            .expect("wide subdoc frame");
        assert_eq!(frame.width, 4096);
        assert_eq!(
            frame.height,
            (200.0 * (4096.0 / 3000.0_f32)).round() as u32,
            "height must scale proportionally with width cap"
        );
        // Sample near right edge of the 4096-wide canvas (x = 4000, y = frame.height / 2):
        // previously cropped off at x > 2048 CSS px, now painted red!
        let sy = (frame.height / 2) as usize;
        let sx = 4000usize;
        let idx = (sy * frame.width as usize + sx) * 4;
        let px = &frame.rgba[idx..idx + 4];
        assert!(
            px[0] > 210 && px[1] < 50 && px[2] < 50,
            "far-right marker in wide scaled iframe must not be cropped off, got {px:?}"
        );
    }
}
