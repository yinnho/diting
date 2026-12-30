//! Page pump — the logical page-slicing layer above the engine.
//!
//! Slicing a rendered page two ways: **print** paginates the document into
//! fixed-height pages, breaking at top-level block boundaries (greedy: the
//! deepest block bottom that fits, with a half-page floor so pages never
//! collapse to slivers); **slides** turns every CSS-selector match into one
//! page sized to that element. Each page is painted as a viewport band off
//! the live tree's memoized layout — same primitive the timeline pump and
//! the screencast ride, no outerHTML re-parse, no Chromium.
//!
//! The final band of a print run uses a deliberately short viewport
//! (`vh = content_h - y`): band paint clamps `dy` to `content_h - vh`, so a
//! short last viewport makes the clamp land exactly on the page's start
//! offset instead of pulling it back into the previous page's content.

use crate::pages_ttf::subset_ttf_inner;
#[cfg(test)]
use crate::pages_ttf::subset_ttf_preserve_gids;
use diting::diting_browser::Page;

/// JS helper used by `print_bands` and `slide_bands` to detect whether an
/// element sits inside a viewport-fixed subtree (`position: fixed` with no
/// containing-block transform/filter/perspective ancestor). Viewport-fixed
/// elements are not shifted by `-window.scrollX/-window.scrollY` in
/// `getBoundingClientRect()`.
const JS_IS_FIXED: &str = "const isFixed = (el) => { \
    let fixed = false; \
    for (let cur = el; cur && cur.nodeType === 1; cur = cur.parentElement) { \
      try { \
        const cs = getComputedStyle(cur); \
        if (!cs) continue; \
        if (fixed) { \
          if ((cs.transform && cs.transform !== 'none') || \
              (cs.filter && cs.filter !== 'none') || \
              (cs.backdropFilter && cs.backdropFilter !== 'none') || \
              (cs.perspective && cs.perspective !== 'none')) return false; \
        } else if (cs.position === 'fixed') { \
          fixed = true; \
        } \
      } catch (_) {} \
    } \
    return fixed; \
  };";

/// How the page set is cut.
#[derive(Debug, Clone)]
pub enum PageMode {
    /// Fixed-height pages over the whole document, breaking at top-level
    /// block boundaries where possible.
    Print,
    /// Browser / W3C `browsingContext.print` pagination: slices at exact
    /// printable `page_h` (no greedy 0.55 block-pulling or tail merging),
    /// honors CSS forced page breaks, and paints root backgrounds even on
    /// empty documents.
    BrowserPrint,
    /// One page per CSS-selector match, sized to the element.
    Slides(String),
}

pub struct PagePumpOptions {
    pub mode: PageMode,
    /// Page size in CSS px — width always applies; height applies to print
    /// pagination (slides size each page to its element). Default A4 @96dpi.
    pub page_size: (f32, f32),
    /// Safety cap on emitted pages.
    pub max_pages: usize,
    /// Collect the vector text layer (PDF path): vectorizable text drops out
    /// of the band raster and comes back as font ops in `PageSet::text_ops`.
    /// Raster-only formats must leave this off or their pages lose text.
    pub collect_text: bool,
}

impl Default for PagePumpOptions {
    fn default() -> Self {
        Self {
            mode: PageMode::Print,
            page_size: (794.0, 1123.0),
            max_pages: 50,
            collect_text: false,
        }
    }
}

/// One painted page: raw RGBA at `width`×`height`, cut from `origin_y` in
/// document space.
#[derive(Debug, Clone)]
pub struct PageImage {
    pub rgba: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub origin_y: f32,
}

#[derive(Debug)]
pub struct PageSet {
    pub pages: Vec<PageImage>,
    /// Per-page PDF text ops (band-local), parallel to `pages`; empty vecs
    /// when the pump ran without `collect_text`.
    pub text_ops: Vec<Vec<diting::diting_layout::paint::PdfOp>>,
    /// Document content extent the set was cut from (CSS px).
    pub content_size: (f32, f32),
}

#[derive(Debug)]
pub enum PageError {
    /// No live document behind the page (pre-navigation or torn down).
    NoLiveDocument,
    /// Layout produced no positive content height — nothing to paginate.
    EmptyDocument,
    /// Slides mode: the selector matched nothing.
    NoSelectorMatches { selector: String },
    /// More pages than the cap; the caller should narrow the input.
    PageCapExceeded { asked: usize, cap: usize },
}

impl std::fmt::Display for PageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PageError::NoLiveDocument => write!(f, "no live document to cut pages from"),
            PageError::EmptyDocument => write!(f, "document layout has no content height"),
            PageError::NoSelectorMatches { selector } => {
                write!(f, "selector `{selector}` matched no elements")
            }
            PageError::PageCapExceeded { asked, cap } => {
                write!(f, "{asked} pages exceeds the cap of {cap}")
            }
        }
    }
}

impl std::error::Error for PageError {}

/// Print remainders below this (CSS px) merge into the previous page rather
/// than emitting a near-blank tail page.
const MIN_TAIL: f32 = 64.0;

/// A page break's document-space origin and size. Print bands always start
/// at `x = 0` (documents flow down); slide bands carry the element's own
/// origin — which for the standard horizontal flex-row deck means every
/// band shares `y = 0` and differs only in `x` (#60).
struct Band {
    x: f32,
    y: f32,
    vw: f32,
    vh: f32,
}

/// Render the live page into a set of page images. The page must already be
/// navigated; a probe band warms layout and fetches missing images before
/// breaks are read, so geometry comes from the fully-laid-out tree.
pub async fn render_page_set(
    page: &mut Page,
    opts: &PagePumpOptions,
) -> Result<PageSet, PageError> {
    render_page_set_with(page, opts, None).await
}

/// [`render_page_set`] with a per-page completion hook: called with the
/// finished `PageImage` right after its band paints, BEFORE the next band
/// starts. The output pipeline uses this to hand the rgba off to a
/// blocking-pool encoder while the V8 thread paints the next page —
/// render and encode overlap instead of running back to back.
/// Per-page and cumulative pixel ceilings for page-set rendering so extreme
/// requested sizes or untrusted Slides CSS boxes cannot trigger multi-GB OOM.
pub const MAX_PAGE_PIXELS: u64 = 16_777_216;
pub const MAX_TOTAL_PIXELS: u64 = 134_217_728;
const MAX_SLIDE_DIM: f32 = 8192.0;
const MAX_PRINT_PAGES: usize = 1_000;
const PAGE_EVAL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

pub async fn render_page_set_with(
    page: &mut Page,
    opts: &PagePumpOptions,
    mut on_page: Option<&mut dyn FnMut(PageImage)>,
) -> Result<PageSet, PageError> {
    let (w, page_h) = opts.page_size;
    if !(w.is_finite() && page_h.is_finite() && w >= 1.0 && page_h >= 1.0)
        || (w.ceil() as u64).saturating_mul(page_h.ceil() as u64) > MAX_PAGE_PIXELS
    {
        return Err(PageError::PageCapExceeded { asked: 1, cap: 0 });
    }

    // Probe band: forces a layout run and reports every img the tree is
    // missing (the collection walks the whole content extent, not just the
    // band). Fetch those through the page's client so later geometry sees
    // intrinsic sizes instead of placeholders.
    let (probe, missing) = paint(page, 0.0, 0.0, (w, page_h)).ok_or(PageError::NoLiveDocument)?;
    page.fetch_band_images(missing).await;
    let content_size = probe.content_size;

    let bands = match &opts.mode {
        PageMode::Print => print_bands(page, w, page_h, opts.max_pages, false)?,
        PageMode::BrowserPrint => print_bands(page, w, page_h, opts.max_pages, true)?,
        PageMode::Slides(selector) => slide_bands(page, selector, opts.max_pages)?,
    };
    if bands.len() > opts.max_pages {
        return Err(PageError::PageCapExceeded {
            asked: bands.len(),
            cap: opts.max_pages,
        });
    }

    let mut pages = Vec::with_capacity(bands.len());
    let mut text_ops = Vec::with_capacity(bands.len());
    let mut total_pixels: u64 = 0;
    for band in bands {
        let band_px =
            (band.vw.ceil().max(1.0) as u64).saturating_mul(band.vh.ceil().max(1.0) as u64);
        if band_px > MAX_PAGE_PIXELS || total_pixels.saturating_add(band_px) > MAX_TOTAL_PIXELS {
            return Err(PageError::PageCapExceeded {
                asked: pages.len() + 1,
                cap: pages.len(),
            });
        }
        total_pixels = total_pixels.saturating_add(band_px);
        // Missing images that surface per-page (fetch failures stay missing;
        // a painted placeholder beats a stall). Cut semantics: (x, y) is a
        // document-space origin, not a scroll offset (#60).
        let (_, missing) =
            paint(page, band.x, band.y, (band.vw, band.vh)).ok_or(PageError::NoLiveDocument)?;
        if !missing.is_empty() {
            page.fetch_band_images(missing).await;
        }
        let (frame, _) = if opts.collect_text {
            paint_with_text(page, band.x, band.y, (band.vw, band.vh))
        } else {
            paint(page, band.x, band.y, (band.vw, band.vh))
        }
        .ok_or(PageError::NoLiveDocument)?;
        text_ops.push(filter_band_text_ops(frame.text_ops, band.vh));
        let (fw, fh) = (frame.width, frame.height);
        let img = PageImage {
            rgba: frame.rgba,
            width: fw,
            height: fh,
            origin_y: band.y,
        };
        if let Some(cb) = on_page.as_mut() {
            // Hand RGBA ownership directly to the streaming encoder without
            // cloning or retaining a duplicate full-page buffer in `pages`.
            cb(img);
            pages.push(PageImage {
                rgba: Vec::new(),
                width: fw,
                height: fh,
                origin_y: band.y,
            });
        } else {
            pages.push(img);
        }
    }
    Ok(PageSet {
        pages,
        text_ops,
        content_size,
    })
}

/// Print pagination: honors CSS forced page breaks (`page-break-after`,
/// `break-after`, `page-break-before`, `break-before`), and in authoring
/// `Print` mode breaks greedily at top-level block bottoms with a 0.55 floor.
/// In `BrowserPrint` mode, slices at exact `page_h` without greedy pulling or
/// `MIN_TAIL` merging, and renders a single full-viewport band for empty docs
/// so `:root` / `body` backgrounds still paint.
fn print_bands(
    page: &mut Page,
    page_w: f32,
    page_h: f32,
    max_pages: usize,
    browser_mode: bool,
) -> Result<Vec<Band>, PageError> {
    if !(page_w.is_finite() && page_w > 0.0 && page_h.is_finite() && page_h > 0.0) {
        return Err(PageError::EmptyDocument);
    }
    // Bottoms of body's direct children (document coords — add `window.scrollY`
    // to viewport-relative `getBoundingClientRect()` for non-fixed elements so
    // scrolled pages never shift pagination cuts), forced CSS page-break
    // positions across body descendants, plus scroll/viewport extents in one probe.
    let probe = diting::diting_layout::without_classic_scrollbars(|| {
        page.evaluate_with_timeout(
            &format!(
                "(() => {{ \
                 const skip = new Set(['SCRIPT','STYLE','NOSCRIPT','TEMPLATE','LINK','META']); \
                 const forced = new Set(['always','page','left','right','recto','verso']); \
                 const sy = Number(window.scrollY || window.pageYOffset || 0) || 0; \
                 {JS_IS_FIXED} \
                 const kids = (document.body && document.body.children) || []; \
                 const out = []; \
                 for (const e of kids) {{ \
                   if (skip.has(e.tagName)) continue; \
                   const r = e.getBoundingClientRect(); \
                   const addY = sy && !isFixed(e) ? sy : 0; \
                   out.push(r.bottom + addY); \
                 }} \
                 const brk = []; let maxB = 0; \
                 if (document.body && typeof document.body.querySelectorAll === 'function') {{ \
                   const all = document.body.querySelectorAll('*'); \
                   const lim = Math.min(all.length, 4096); \
                   for (let i = 0; i < lim; i++) {{ \
                     const el = all[i]; if (skip.has(el.tagName)) continue; \
                     const r = el.getBoundingClientRect(); \
                     const addY = sy && !isFixed(el) ? sy : 0; \
                     const top = r ? r.top + addY : NaN; \
                     const bot = r ? r.bottom + addY : NaN; \
                     if (r && isFinite(bot) && r.height > 0 && bot > maxB) maxB = bot; \
                     try {{ \
                       const cs = getComputedStyle(el); \
                       if (!cs || cs.display === 'none') continue; \
                       const bb = String(cs.breakBefore || cs.pageBreakBefore || '').trim().toLowerCase(); \
                       const ba = String(cs.breakAfter || cs.pageBreakAfter || '').trim().toLowerCase(); \
                       if (forced.has(bb) && isFinite(top) && top > 0.5) brk.push(top); \
                       if (forced.has(ba) && isFinite(bot) && bot > 0.5) brk.push(bot); \
                     }} catch (_) {{}} \
                   }} \
                 }} \
                 const d = document.documentElement; \
                 return {{ b: out, f: brk, mb: maxB, sh: d.scrollHeight, ih: window.innerHeight }}; }})()"
            ),
            PAGE_EVAL_TIMEOUT,
        )
    });
    let obj = probe.as_object();
    let mut bottoms: Vec<f32> = obj
        .and_then(|o| o.get("b"))
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_f64().map(|n| n as f32))
                .collect()
        })
        .unwrap_or_default();
    bottoms.retain(|b| b.is_finite() && *b > 0.0);
    bottoms.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));

    let max_box_bottom = obj
        .and_then(|o| o.get("mb"))
        .and_then(|v| v.as_f64())
        .filter(|v| v.is_finite() && *v > 0.0)
        .unwrap_or(0.0) as f32;

    let (sh, ih) = obj
        .map(|o| {
            (
                o.get("sh").and_then(|v| v.as_f64()).unwrap_or(0.0),
                o.get("ih").and_then(|v| v.as_f64()).unwrap_or(0.0),
            )
        })
        .unwrap_or((0.0, 0.0));
    let block_h = bottoms.last().copied().unwrap_or(0.0).max(max_box_bottom);
    let ink_h = diting::diting_layout::without_classic_scrollbars(|| page.text_ink_extent())
        .map(|(_, h)| h)
        .unwrap_or(0.0);
    let content_h = if browser_mode {
        let visual_h = block_h.max(ink_h);
        if visual_h > 0.0 {
            visual_h
        } else if sh.is_finite() && sh > 0.0 && sh <= f32::MAX as f64 && sh > ih {
            sh as f32
        } else {
            0.0
        }
    } else if sh.is_finite() && sh > 0.0 && sh <= f32::MAX as f64 && sh > ih {
        sh as f32
    } else {
        block_h.max(ink_h)
    };
    if !(content_h.is_finite() && content_h > 0.0) {
        if browser_mode {
            return Ok(vec![Band {
                x: 0.0,
                y: 0.0,
                vw: page_w,
                vh: page_h,
            }]);
        }
        return Err(PageError::EmptyDocument);
    }

    let break_limit = if max_box_bottom > 0.5 {
        max_box_bottom.min(content_h) - 0.5
    } else {
        content_h - 0.5
    };
    let mut forced_breaks: Vec<f32> = obj
        .and_then(|o| o.get("f"))
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_f64().map(|n| n as f32))
                .filter(|b| b.is_finite() && *b > 0.5 && *b < break_limit)
                .collect()
        })
        .unwrap_or_default();
    forced_breaks.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let mut dedup_breaks: Vec<f32> = Vec::with_capacity(forced_breaks.len());
    for b in forced_breaks {
        if dedup_breaks.last().is_none_or(|&prev| b - prev > 0.5) {
            dedup_breaks.push(b);
        }
    }

    let mut bands: Vec<Band> = Vec::new();
    let mut y = 0.0f32;
    let mut last_ended_at_forced = false;
    let effective_cap = max_pages.min(MAX_PRINT_PAGES);
    let loop_cap = effective_cap.saturating_add(2);
    while y < content_h - 0.5 || bands.is_empty() {
        if bands.len() >= loop_cap {
            return Err(PageError::PageCapExceeded {
                asked: bands.len(),
                cap: effective_cap,
            });
        }
        let ceiling = (y + page_h).min(content_h);
        if let Some(&fb) = dedup_breaks
            .iter()
            .find(|&&b| b > y + 0.5 && b <= ceiling + 0.01)
        {
            bands.push(Band {
                x: 0.0,
                y,
                vw: page_w,
                vh: (fb - y).max(1.0),
            });
            y = fb;
            last_ended_at_forced = true;
            continue;
        }
        let remaining = content_h - y;
        if remaining <= page_h {
            // Last page: short viewport makes the dy clamp land exactly on y.
            bands.push(Band {
                x: 0.0,
                y,
                vw: page_w,
                vh: remaining.max(1.0),
            });
            break;
        }
        let next = if browser_mode {
            y + page_h
        } else {
            let floor = y + page_h * 0.55;
            let raw_ceil = y + page_h;
            // Largest block bottom that fits with the half-page floor behind it.
            bottoms
                .iter()
                .rev()
                .find(|b| **b > floor && **b <= raw_ceil)
                .copied()
                .unwrap_or(raw_ceil)
        };
        if next <= y {
            break;
        }
        bands.push(Band {
            x: 0.0,
            y,
            vw: page_w,
            vh: (next - y).max(1.0),
        });
        y = next;
        last_ended_at_forced = false;
    }
    // Merge a sub-MIN_TAIL remainder into the previous page in authoring Print
    // mode (never across an explicit forced CSS page break, and never in
    // BrowserPrint mode where exact page breaks and overflow pages matter).
    if !browser_mode && !last_ended_at_forced && bands.len() >= 2 {
        let last = bands.last().expect("len checked").vh;
        if last < MIN_TAIL {
            let tail = bands.pop().expect("len checked");
            bands.last_mut().expect("len checked").vh += tail.vh;
        }
    }
    Ok(bands)
}

/// Slides pagination: every selector match becomes one band at the element's
/// own origin and size. Horizontal decks (the flex-row + translateX layout)
/// share `y = 0` and differ only in `x` — the band must carry both axes or
/// every match renders the first viewport's frame (#60).
fn slide_bands(page: &mut Page, selector: &str, max_pages: usize) -> Result<Vec<Band>, PageError> {
    // The selector rides in as a JSON-encoded string literal — it is page
    // input, never trusted JS source. Bound DOM inspection inside JS so a
    // selector matching tens of thousands of nodes cannot stall layout/eval.
    let lit = serde_json::to_string(selector).unwrap_or_else(|_| "''".to_string());
    let effective_cap = max_pages.min(MAX_PRINT_PAGES);
    let max_scan = effective_cap.saturating_mul(4).clamp(256, 4096);
    let rects_json = page.evaluate_with_timeout(
        &format!(
            "(() => {{ const nodes = document.querySelectorAll({lit}); \
             if (nodes.length > {max_scan}) return {{ overflow: nodes.length }}; \
             const sx = Number(window.scrollX || window.pageXOffset || 0) || 0; \
             const sy = Number(window.scrollY || window.pageYOffset || 0) || 0; \
             {JS_IS_FIXED} \
             const out = []; \
             for (const e of nodes) {{ \
               const r = e.getBoundingClientRect(); \
               const fixed = (sx || sy) ? isFixed(e) : false; \
               out.push([r.x + (fixed ? 0 : sx), r.y + (fixed ? 0 : sy), r.width, r.height]); \
               if (out.length > {effective_cap} + 16) break; \
             }} \
             return {{ rects: out, total: nodes.length }}; }})()"
        ),
        PAGE_EVAL_TIMEOUT,
    );
    if let Some(overflow) = rects_json.get("overflow").and_then(|v| v.as_u64()) {
        return Err(PageError::PageCapExceeded {
            asked: overflow as usize,
            cap: max_pages,
        });
    }
    let rects: Vec<(f32, f32, f32, f32)> = rects_json
        .get("rects")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|v| {
                    let quad = v.as_array()?;
                    let x = quad.first()?.as_f64()? as f32;
                    let y = quad.get(1)?.as_f64()? as f32;
                    let w = quad.get(2)?.as_f64()? as f32;
                    let h = quad.get(3)?.as_f64()? as f32;
                    Some((x, y, w, h))
                })
                .collect()
        })
        .unwrap_or_default();
    let bands: Vec<Band> = rects
        .into_iter()
        .filter(|(x, y, w, h)| {
            x.is_finite()
                && y.is_finite()
                && w.is_finite()
                && h.is_finite()
                && *w >= 1.0
                && *h >= 1.0
                && *w <= MAX_SLIDE_DIM
                && *h <= MAX_SLIDE_DIM
                && (w.ceil() as u64).saturating_mul(h.ceil() as u64) <= MAX_PAGE_PIXELS
        })
        .map(|(x, y, w, h)| Band { x, y, vw: w, vh: h })
        .collect();
    if bands.is_empty() {
        return Err(PageError::NoSelectorMatches {
            selector: selector.to_string(),
        });
    }
    Ok(bands)
}

/// Drop `PdfOp::Line` runs that sit strictly outside `[0, band_h]` in band-local
/// coordinates (e.g., a previous page's descender touching `band.y` so its
/// baseline falls at `glyph.y <= 0.0`), while preserving oversized single-line
/// glyphs taller than `band_h` (`#218`) that legitimately span multiple pages.
fn filter_band_text_ops(
    ops: Vec<diting::diting_layout::paint::PdfOp>,
    band_h: f32,
) -> Vec<diting::diting_layout::paint::PdfOp> {
    use diting::diting_layout::paint::PdfOp;
    ops.into_iter()
        .filter(|op| match op {
            PdfOp::Line(l) => {
                if l.glyphs.is_empty() {
                    return false;
                }
                let all_above = l.glyphs.iter().all(|g| g.y <= 0.0);
                let all_below = l.font_size <= band_h
                    && l.glyphs.iter().all(|g| g.y - l.font_size * 0.85 >= band_h);
                !(all_above || all_below)
            }
            _ => true,
        })
        .collect()
}

/// One band paint, the shared primitive. Cut semantics (#60): `(x, y)` is
/// the page's document-space origin, not a scroll offset — the root-overflow
/// extent collapse must not eat it. Print/authoring cuts paint without classic
/// viewport scrollbars so multi-page documents do not lose 15px on the right.
fn paint(
    page: &Page,
    x: f32,
    y: f32,
    viewport: (f32, f32),
) -> Option<(diting::diting_js::ops::BandFrame, Vec<String>)> {
    diting::diting_layout::without_classic_scrollbars(|| page.viewport_band_cut(x, y, viewport))
}

/// One band paint with the vector text layer collected (the PDF path): the
/// band raster comes back without vectorizable text; `frame.text_ops` carries
/// the glyph lines to re-emit as font objects.
fn paint_with_text(
    page: &Page,
    x: f32,
    y: f32,
    viewport: (f32, f32),
) -> Option<(diting::diting_js::ops::BandFrame, Vec<String>)> {
    diting::diting_layout::without_classic_scrollbars(|| {
        page.viewport_band_cut_with_text(x, y, viewport)
    })
}

// ---------------------------------------------------------------------------
// Packaging encoders — bytes out of the painted pages.
// ---------------------------------------------------------------------------

/// Encode an RGBA frame as JPEG (the PDF embedding path; quality 1-100).
/// Baseline JPEG has no alpha — the channels drop here — and the encoder is
/// the house port of image 0.25.10's (#42 ④), so bytes match its output.
pub fn jpeg_of(width: u32, height: u32, rgba: &[u8], quality: u8) -> Result<Vec<u8>, String> {
    let Some(expect) = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(4))
    else {
        return Err("frame dimensions overflow".to_string());
    };
    if rgba.len() != expect {
        return Err("frame buffer size mismatch".to_string());
    }
    let mut rgb = Vec::with_capacity(rgba.len() / 4 * 3);
    for &[r, g, b, _] in rgba.as_chunks::<4>().0 {
        rgb.extend_from_slice(&[r, g, b]);
    }
    let mut out = Vec::new();
    diting::diting_layout::image::encode_jpeg_rgb(&mut out, &rgb, width, height, quality)
        .map_err(|e| format!("jpeg encode: {e}"))?;
    Ok(out)
}

/// Encode an RGBA frame as lossless PDF `/Filter /RunLengthDecode` RGB bytes
/// (PDF 1.4 §7.4.5). Repeat runs require length `>= 3` (`header <= 254 = 0xFE`)
/// so byte 0 is never `0xFF`, guaranteeing zero collision with JPEG `0xFF 0xD8`.
pub fn rle_rgb_of(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>, String> {
    let Some(expect) = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(4))
    else {
        return Err("frame dimensions overflow".to_string());
    };
    if rgba.len() != expect {
        return Err("frame buffer size mismatch".to_string());
    }
    let mut rgb = Vec::with_capacity(rgba.len() / 4 * 3);
    for &[r, g, b, _] in rgba.as_chunks::<4>().0 {
        rgb.extend_from_slice(&[r, g, b]);
    }
    let mut out = Vec::with_capacity((rgb.len() / 4).max(64));
    let mut i = 0usize;
    let n = rgb.len();
    while i < n {
        let mut run = 1usize;
        while i + run < n && run < 128 && rgb[i + run] == rgb[i] {
            run += 1;
        }
        if run >= 3 {
            out.push((257 - run) as u8);
            out.push(rgb[i]);
            i += run;
            continue;
        }
        let start = i;
        let mut lit = 0usize;
        while i < n && lit < 128 {
            if i + 2 < n && rgb[i] == rgb[i + 1] && rgb[i] == rgb[i + 2] {
                break;
            }
            i += 1;
            lit += 1;
        }
        out.push((lit - 1) as u8);
        out.extend_from_slice(&rgb[start..start + lit]);
    }
    out.push(128);
    Ok(out)
}

/// Like [`rle_rgb_of`], but collapses any uniform solid-color RGBA frame into
/// a 5-byte 1×1 PDF `RunLengthDecode` stream (`[2, r, g, b, 128]`) that
/// [`pdf_of_pages_with_layout`] pairs with `/Width 1 /Height 1` while scaling
/// to the full page box. Eliminates ~90 KB white-band bloat on text-only PDFs.
pub fn rle_rgb_or_solid_of(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>, String> {
    let Some(expect) = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(4))
    else {
        return Err("frame dimensions overflow".to_string());
    };
    if rgba.len() != expect {
        return Err("frame buffer size mismatch".to_string());
    }
    if expect >= 4 {
        let (r0, g0, b0) = (rgba[0], rgba[1], rgba[2]);
        if rgba
            .as_chunks::<4>()
            .0
            .iter()
            .all(|&[r, g, b, _]| r == r0 && g == g0 && b == b0)
        {
            return Ok(vec![2, r0, g0, b0, 128]);
        }
    }
    rle_rgb_of(width, height, rgba)
}

/// Encode an RGBA frame as PNG (the standalone-pages path).
pub fn png_of(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>, String> {
    diting::diting_layout::image::encode_png_rgba(width.max(1), height.max(1), rgba)
}

/// CSS px → PDF points (96dpi assumption, the same one CSS `px` carries).
const PX_TO_PT: f64 = 72.0 / 96.0;

/// Optional paper box + margin placement for [`pdf_of_pages_with_layout`]
/// (used by CDP `Page.printToPDF`). All box coordinates are in PDF points
/// (72 pt = 1 in); `scale` multiplies CSS px into PDF points (`PX_TO_PT * scale`).
#[derive(Debug, Clone, Copy)]
pub struct PdfPageLayout {
    pub paper_width_pt: f64,
    pub paper_height_pt: f64,
    pub margin_left_pt: f64,
    pub margin_top_pt: f64,
    pub scale: f64,
}

impl PdfPageLayout {
    /// Validate that paper dimensions, margins, and scale are finite and
    /// geometrically valid (positive paper size & scale, non-negative margins
    /// strictly smaller than the corresponding paper dimension).
    pub fn validate(&self) -> Result<(), String> {
        if !(self.paper_width_pt.is_finite() && self.paper_width_pt > 0.0) {
            return Err(format!(
                "invalid PDF paper_width_pt: {} (must be finite and > 0)",
                self.paper_width_pt
            ));
        }
        if !(self.paper_height_pt.is_finite() && self.paper_height_pt > 0.0) {
            return Err(format!(
                "invalid PDF paper_height_pt: {} (must be finite and > 0)",
                self.paper_height_pt
            ));
        }
        if !(self.margin_left_pt.is_finite()
            && self.margin_left_pt >= 0.0
            && self.margin_left_pt < self.paper_width_pt)
        {
            return Err(format!(
                "invalid PDF margin_left_pt: {} for paper_width_pt {}",
                self.margin_left_pt, self.paper_width_pt
            ));
        }
        if !(self.margin_top_pt.is_finite()
            && self.margin_top_pt >= 0.0
            && self.margin_top_pt < self.paper_height_pt)
        {
            return Err(format!(
                "invalid PDF margin_top_pt: {} for paper_height_pt {}",
                self.margin_top_pt, self.paper_height_pt
            ));
        }
        if !(self.scale.is_finite() && self.scale > 0.0) {
            return Err(format!(
                "invalid PDF scale: {} (must be finite and > 0)",
                self.scale
            ));
        }
        Ok(())
    }

    /// Validate this layout together with opposite right/bottom margins so the
    /// sum of opposite margins stays strictly smaller than the paper size.
    pub fn validate_margins(
        &self,
        margin_right_pt: f64,
        margin_bottom_pt: f64,
    ) -> Result<(), String> {
        self.validate()?;
        if !(margin_right_pt.is_finite() && margin_right_pt >= 0.0) {
            return Err(format!(
                "invalid PDF margin_right_pt: {margin_right_pt} (must be finite and >= 0)"
            ));
        }
        if !(margin_bottom_pt.is_finite() && margin_bottom_pt >= 0.0) {
            return Err(format!(
                "invalid PDF margin_bottom_pt: {margin_bottom_pt} (must be finite and >= 0)"
            ));
        }
        let h_margins = self.margin_left_pt + margin_right_pt;
        if !(h_margins.is_finite() && h_margins < self.paper_width_pt) {
            return Err(format!(
                "invalid PDF horizontal margins ({} + {} >= paper_width_pt {})",
                self.margin_left_pt, margin_right_pt, self.paper_width_pt
            ));
        }
        let v_margins = self.margin_top_pt + margin_bottom_pt;
        if !(v_margins.is_finite() && v_margins < self.paper_height_pt) {
            return Err(format!(
                "invalid PDF vertical margins ({} + {} >= paper_height_pt {})",
                self.margin_top_pt, margin_bottom_pt, self.paper_height_pt
            ));
        }
        Ok(())
    }
}

/// Checked variant of [`pdf_of_pages_with_layout`] that rejects non-finite,
/// non-positive, or geometrically inconsistent paper/margin settings with a
/// clean error instead of emitting broken coordinates.
pub fn try_pdf_of_pages_with_layout(
    pages: &[(u32, u32, &[u8], &[diting::diting_layout::paint::PdfOp])],
    layout: Option<PdfPageLayout>,
) -> Result<Vec<u8>, String> {
    if let Some(l) = layout {
        l.validate()?;
    }
    Ok(pdf_of_pages_with_layout(pages, layout))
}

/// Pack per-page JPEGs + vector text layers as a PDF 1.4: each page embeds
/// the painted band as a DCTDecode XObject (`/Filter /DCTDecode` — the JPEG
/// stream goes in verbatim, no re-encode) and redraws vectorizable text on
/// top as a real text layer — Type0/CIDFontType2 fonts with the bundled
/// TTFs as FontFile2, per-glyph /W widths, and a ToUnicode CMap so text
/// extraction gets real Unicode back. Text ops are band-local px; the
/// writer flips y to the PDF bottom-up point space itself. Hand-rolled
/// writer — zero new dependencies.
pub fn pdf_of_pages(
    pages: &[(u32, u32, &[u8], &[diting::diting_layout::paint::PdfOp])],
) -> Vec<u8> {
    pdf_of_pages_with_layout(pages, None)
}

/// [`pdf_of_pages`] with an optional explicit paper MediaBox, margin offset,
/// and scale factor (CDP `Page.printToPDF`).
pub fn pdf_of_pages_with_layout(
    pages: &[(u32, u32, &[u8], &[diting::diting_layout::paint::PdfOp])],
    layout: Option<PdfPageLayout>,
) -> Vec<u8> {
    use diting::diting_layout::paint::PdfOp;
    use diting::diting_layout::text::PdfFace;
    use std::collections::BTreeMap;

    let fonts = diting::diting_fonts::font_book();

    // Face usage scan: widths stored as px/em ratio (scaled to font units
    // once the face's upem is known) and first-text-per-gid for ToUnicode.
    let mut widths: BTreeMap<PdfFace, BTreeMap<u16, f32>> = BTreeMap::new();
    let mut to_unicode: BTreeMap<PdfFace, BTreeMap<u16, String>> = BTreeMap::new();
    for (_, _, _, ops) in pages {
        for op in *ops {
            let PdfOp::Line(l) = op else { continue };
            if !l.font_size.is_finite() || l.font_size <= 0.0 {
                continue;
            }
            for g in &l.glyphs {
                let ratio = if g.advance.is_finite() {
                    (g.advance / l.font_size.max(1.0)).clamp(0.0, 100.0)
                } else {
                    0.0
                };
                widths
                    .entry(g.face)
                    .or_default()
                    .entry(g.gid)
                    .or_insert(ratio);
                if !g.unicode.is_empty() {
                    to_unicode
                        .entry(g.face)
                        .or_default()
                        .entry(g.gid)
                        .or_insert_with(|| g.unicode.clone());
                }
            }
        }
    }
    let used_faces: Vec<PdfFace> = [PdfFace::Regular, PdfFace::Bold, PdfFace::Mono]
        .into_iter()
        .filter(|f| widths.contains_key(f))
        .collect();
    let mut metrics: BTreeMap<PdfFace, (f32, f32, f32)> = BTreeMap::new();
    for f in &used_faces {
        let m = fonts
            .pdf_face_metrics(*f)
            .unwrap_or((800.0, -200.0, 1000.0));
        metrics.insert(*f, m);
    }
    for (f, ws) in widths.iter_mut() {
        let raw_upem = metrics[f].2;
        let upem = if raw_upem.is_finite() && raw_upem > 0.0 {
            raw_upem
        } else {
            1000.0
        };
        for w in ws.values_mut() {
            let scaled = (*w * upem).round();
            *w = if scaled.is_finite() { scaled } else { 0.0 };
        }
    }

    // Pre-subset every used face before emitting pages so sparse high GIDs
    // (> 2048, e.g. digits at GID 8050+) can be densely remapped consistently
    // across `Tj`, `/W`, `/ToUnicode`, and `FontFile2`.
    type FaceSubset<'a> = (std::borrow::Cow<'a, [u8]>, Option<BTreeMap<u16, u16>>);
    let mut face_subsets: BTreeMap<PdfFace, FaceSubset<'_>> = BTreeMap::new();
    for f in &used_faces {
        let used_gids: std::collections::BTreeSet<u16> = widths[f].keys().copied().collect();
        let max_gid = used_gids.iter().next_back().copied().unwrap_or(0);
        let dense = max_gid > 2048;
        face_subsets.insert(
            *f,
            subset_ttf_inner(fonts.pdf_face_bytes(*f), &used_gids, dense),
        );
    }
    let remap_gid = |f: &PdfFace, gid: u16| -> u16 {
        face_subsets
            .get(f)
            .and_then(|(_, m)| m.as_ref())
            .and_then(|m| m.get(&gid).copied())
            .unwrap_or(gid)
    };

    let base_font = |f: &PdfFace| -> &'static str {
        match f {
            PdfFace::Regular => "DitingCJK-Regular",
            PdfFace::Bold => "DitingCJK-Bold",
            PdfFace::Mono => "DitingMono-Regular",
        }
    };
    let res_name = |f: &PdfFace| -> &'static str {
        match f {
            PdfFace::Regular => "F1",
            PdfFace::Bold => "F2",
            PdfFace::Mono => "F3",
        }
    };
    let w_array = |f: &PdfFace| -> String {
        let mut s = String::from("[");
        for (&gid, &w) in &widths[f] {
            let out_gid = remap_gid(f, gid);
            s.push_str(&format!(" {out_gid} [{w:.0}]"));
        }
        s.push_str(" ]");
        s
    };
    let to_unicode_stream = |f: &PdfFace| -> String {
        let mut s = String::from(
            "/CIDInit /ProcSet findresource begin\n12 dict begin\nbegincmap\n\
             /CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n\
             /CMapName /Adobe-Identity-UCS def\n/CMapType 2 def\n\
             1 begincodespacerange\n<0000> <FFFF>\nendcodespacerange\n",
        );
        let entries: Vec<(u16, &String)> = to_unicode
            .get(f)
            .map(|m| {
                m.iter()
                    .map(|(&gid, text)| (remap_gid(f, gid), text))
                    .collect()
            })
            .unwrap_or_default();
        for chunk in entries.chunks(100) {
            s.push_str(&format!("{} beginbfchar\n", chunk.len()));
            for (gid, text) in chunk {
                let mut hex = String::new();
                for u in text.encode_utf16() {
                    hex.push_str(&format!("{u:04X}"));
                }
                s.push_str(&format!("<{gid:04X}> <{hex}>\n"));
            }
            s.push_str("endbfchar\n");
        }
        s.push_str("endcmap\nCMapName currentdict /CMap defineresource pop\nend\nend\n");
        s
    };

    let face_base = 3 + 3 * pages.len();
    let face_ids: BTreeMap<PdfFace, usize> = used_faces
        .iter()
        .enumerate()
        .map(|(j, f)| (*f, face_base + 5 * j))
        .collect();

    let mut out: Vec<u8> = Vec::new();
    // The binary marker comment line flags the file as containing binary
    // streams (the JPEG data), so transport that peeks at the head doesn't
    // treat the file as text.
    out.extend_from_slice(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n");
    // offsets[i] is the byte offset of object (i + 1).
    let mut offsets: Vec<usize> = Vec::with_capacity(2 + 3 * pages.len() + 5 * used_faces.len());

    offsets.push(out.len());
    out.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");
    let kids: Vec<String> = (0..pages.len())
        .map(|i| format!("{} 0 R", 3 + 3 * i))
        .collect();
    offsets.push(out.len());
    out.extend_from_slice(
        format!(
            "2 0 obj\n<< /Type /Pages /Kids [{}] /Count {} >>\nendobj\n",
            kids.join(" "),
            pages.len()
        )
        .as_bytes(),
    );

    for (i, &(w, h, jpeg, text_ops)) in pages.iter().enumerate() {
        let (px_to_pt, media_w, media_h, offset_x, band_top_pt, img_w_pt, img_h_pt, img_bottom_pt) =
            match layout {
                Some(l) if l.validate().is_ok() => {
                    let s = PX_TO_PT * l.scale;
                    let iw = w as f64 * s;
                    let ih = h as f64 * s;
                    let top = l.paper_height_pt - l.margin_top_pt;
                    (
                        s,
                        l.paper_width_pt,
                        l.paper_height_pt,
                        l.margin_left_pt,
                        top,
                        iw,
                        ih,
                        top - ih,
                    )
                }
                _ => {
                    let iw = w as f64 * PX_TO_PT;
                    let ih = h as f64 * PX_TO_PT;
                    (PX_TO_PT, iw, ih, 0.0, ih, iw, ih, 0.0)
                }
            };
        let page_num = 3 + 3 * i;
        let img_num = page_num + 1;
        let content_num = page_num + 2;
        let font_res = if used_faces.is_empty() {
            String::new()
        } else {
            let list: Vec<String> = used_faces
                .iter()
                .map(|f| format!("/{} {} 0 R", res_name(f), face_ids[f]))
                .collect();
            format!(" /Font << {} >>", list.join(" "))
        };

        // Text layer over the flattened raster: clip brackets re-expressed
        // as `q re W n` pairs, then BT/Tf/Tm/Tj runs with decoration fills.
        let mut content = if offset_x == 0.0 && img_bottom_pt == 0.0 {
            format!("q {img_w_pt:.2} 0 0 {img_h_pt:.2} 0 0 cm /Im0 Do Q\n")
        } else {
            format!(
                "q {img_w_pt:.2} 0 0 {img_h_pt:.2} {offset_x:.2} {img_bottom_pt:.2} cm /Im0 Do Q\n"
            )
        };
        let mut clip_depth = 0usize;
        for op in text_ops {
            match op {
                PdfOp::Clip { x, y, w: cw, h: ch } => {
                    if !x.is_finite() || !y.is_finite() || !cw.is_finite() || !ch.is_finite() {
                        continue;
                    }
                    let clip_x = offset_x + *x as f64 * px_to_pt;
                    let clip_y = band_top_pt - (*y as f64 + *ch as f64) * px_to_pt;
                    let clip_w = *cw as f64 * px_to_pt;
                    let clip_h = *ch as f64 * px_to_pt;
                    if !clip_x.is_finite()
                        || !clip_y.is_finite()
                        || !clip_w.is_finite()
                        || !clip_h.is_finite()
                    {
                        continue;
                    }
                    content.push_str(&format!(
                        "q {clip_x:.2} {clip_y:.2} {clip_w:.2} {clip_h:.2} re W n\n",
                    ));
                    clip_depth += 1;
                }
                PdfOp::PopClip => {
                    if clip_depth > 0 {
                        content.push_str("Q\n");
                        clip_depth -= 1;
                    }
                }
                PdfOp::Line(l) => {
                    if !l.font_size.is_finite() || l.font_size <= 0.0 {
                        continue;
                    }
                    let [r, g, b, _] = l.color;
                    content.push_str(&format!(
                        "{:.3} {:.3} {:.3} rg\nBT\n",
                        r as f64 / 255.0,
                        g as f64 / 255.0,
                        b as f64 / 255.0,
                    ));
                    let mut cur: Option<PdfFace> = None;
                    for glyph in &l.glyphs {
                        if !glyph.x.is_finite() || !glyph.y.is_finite() {
                            continue;
                        }
                        if cur != Some(glyph.face) {
                            content.push_str(&format!(
                                "/{} {:.3} Tf\n",
                                res_name(&glyph.face),
                                l.font_size as f64 * px_to_pt,
                            ));
                            cur = Some(glyph.face);
                        }
                        content.push_str(&format!(
                            "1 0 0 1 {:.2} {:.2} Tm <{:04X}> Tj\n",
                            offset_x + glyph.x as f64 * px_to_pt,
                            band_top_pt - glyph.y as f64 * px_to_pt,
                            remap_gid(&glyph.face, glyph.gid),
                        ));
                    }
                    content.push_str("ET\n");
                    let th = (l.font_size as f64 / 16.0).round().max(1.0);
                    let th_pt = th * px_to_pt;
                    if th_pt.is_finite() {
                        for &(sx, sy, sw) in &l.strokes {
                            if !sx.is_finite() || !sy.is_finite() || !sw.is_finite() {
                                continue;
                            }
                            let stroke_x = offset_x + sx as f64 * px_to_pt;
                            let stroke_y = band_top_pt - (sy as f64 + th) * px_to_pt;
                            let stroke_w = sw as f64 * px_to_pt;
                            if !stroke_x.is_finite()
                                || !stroke_y.is_finite()
                                || !stroke_w.is_finite()
                            {
                                continue;
                            }
                            content.push_str(&format!(
                                "{stroke_x:.2} {stroke_y:.2} {stroke_w:.2} {th_pt:.2} re f\n",
                            ));
                        }
                    }
                }
            }
        }
        for _ in 0..clip_depth {
            content.push_str("Q\n");
        }

        offsets.push(out.len());
        out.extend_from_slice(
            format!(
                "{page_num} 0 obj\n<< /Type /Page /Parent 2 0 R \
                 /MediaBox [0 0 {media_w:.2} {media_h:.2}] \
                 /Resources <<{font_res} /XObject << /Im0 {img_num} 0 R >> >> \
                 /Contents {content_num} 0 R >>\nendobj\n"
            )
            .as_bytes(),
        );
        offsets.push(out.len());
        let img_filter = if jpeg.starts_with(&[0xFF, 0xD8]) {
            "/DCTDecode"
        } else {
            "/RunLengthDecode"
        };
        let (img_w, img_h) = if jpeg.len() == 5 && jpeg[0] == 2 && jpeg[4] == 128 {
            (1, 1)
        } else {
            (w, h)
        };
        out.extend_from_slice(
            format!(
                "{img_num} 0 obj\n<< /Type /XObject /Subtype /Image \
                 /Width {img_w} /Height {img_h} /ColorSpace /DeviceRGB \
                 /BitsPerComponent 8 /Filter {img_filter} /Length {} >>\nstream\n",
                jpeg.len()
            )
            .as_bytes(),
        );
        out.extend_from_slice(jpeg);
        out.extend_from_slice(b"\nendstream\nendobj\n");

        offsets.push(out.len());
        out.extend_from_slice(
            format!(
                "{content_num} 0 obj\n<< /Length {} >>\nstream\n{content}endstream\nendobj\n",
                content.len()
            )
            .as_bytes(),
        );
    }

    // Embedded font programs: five objects per used face — Type0 wrapper,
    // CIDFontType2, FontDescriptor, FontFile2 (raw TTF), ToUnicode CMap.
    for f in &used_faces {
        let fid = face_ids[f];
        let (cid, desc, file, cmap) = (fid + 1, fid + 2, fid + 3, fid + 4);
        let name = base_font(f);
        let (asc, dsc, upem) = metrics[f];
        let bytes = &face_subsets[f].0;

        offsets.push(out.len());
        out.extend_from_slice(
            format!(
                "{fid} 0 obj\n<< /Type /Font /Subtype /Type0 /BaseFont /{name} \
                 /Encoding /Identity-H /DescendantFonts [{cid} 0 R] \
                 /ToUnicode {cmap} 0 R >>\nendobj\n"
            )
            .as_bytes(),
        );

        offsets.push(out.len());
        out.extend_from_slice(
            format!(
                "{cid} 0 obj\n<< /Type /Font /Subtype /CIDFontType2 /BaseFont /{name} \
                 /CIDSystemInfo << /Registry (Adobe) /Ordering (Identity) /Supplement 0 >> \
                 /FontDescriptor {desc} 0 R /DW {:.0} /W {} /CIDToGIDMap /Identity >>\nendobj\n",
                upem * 0.6,
                w_array(f),
            )
            .as_bytes(),
        );

        offsets.push(out.len());
        out.extend_from_slice(
            format!(
                "{desc} 0 obj\n<< /Type /FontDescriptor /FontName /{name} /Flags 4 \
                 /FontBBox [-1000 -300 2100 1100] /ItalicAngle 0 \
                 /Ascent {asc:.0} /Descent {dsc:.0} /CapHeight 700 /StemV 80 \
                 /FontFile2 {file} 0 R >>\nendobj\n"
            )
            .as_bytes(),
        );

        offsets.push(out.len());
        out.extend_from_slice(
            format!(
                "{file} 0 obj\n<< /Length {} /Length1 {} >>\nstream\n",
                bytes.len(),
                bytes.len()
            )
            .as_bytes(),
        );
        out.extend_from_slice(bytes);
        out.extend_from_slice(b"\nendstream\nendobj\n");

        let tounicode = to_unicode_stream(f);
        offsets.push(out.len());
        out.extend_from_slice(
            format!(
                "{cmap} 0 obj\n<< /Length {} >>\nstream\n{tounicode}endstream\nendobj\n",
                tounicode.len()
            )
            .as_bytes(),
        );
    }

    let xref_pos = out.len();
    let total_objs = 2 + 3 * pages.len() + 5 * used_faces.len();
    out.extend_from_slice(format!("xref\n0 {}\n", total_objs + 1).as_bytes());
    out.extend_from_slice(b"0000000000 65535 f \n");
    for off in &offsets {
        out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_pos}\n%%EOF\n",
            total_objs + 1
        )
        .as_bytes(),
    );
    out
}

#[cfg(all(test, feature = "screenshot"))]
mod tests {
    use super::*;
    use diting::diting_browser::lifecycle::WaitUntil;
    use diting::diting_browser::{BrowserContext, LayoutPolicy, Page as EnginePage};
    use std::io::Write;
    use std::net::TcpListener;
    use std::sync::Arc;

    /// Four 200px blocks at width 400; paginated at page_h=300 every block
    /// is its own page (each 200 fits, none shares a page under the 0.55
    /// floor: two blocks = 400 > 300).
    const PRINT_HTML: &str = r#"<!doctype html><html><head><style>
html,body{margin:0;padding:0}
.blk{width:400px;height:200px}
</style></head><body>
<div class="blk" style="background:#c0392b"></div>
<div class="blk" style="background:#27ae60"></div>
<div class="blk" style="background:#2980b9"></div>
<div class="blk" style="background:#8e44ad"></div>
</body></html>"#;

    /// Three .slide elements of different heights stacked with gaps.
    const SLIDES_HTML: &str = r#"<!doctype html><html><head><style>
html,body{margin:0;padding:0}
.slide{width:400px}
#s1{height:120px;background:#c0392b}
.gap{width:400px;height:80px;background:#dddddd}
#s2{height:200px;background:#27ae60}
#s3{height:160px;background:#2980b9}
</style></head><body>
<div class="slide" id="s1"></div>
<div class="gap"></div>
<div class="slide" id="s2"></div>
<div class="slide" id="s3"></div>
</body></html>"#;

    /// The standard horizontal deck: flex row, every slide 100% of the row,
    /// `overflow: hidden` on the root (translateX carousels all carry it).
    /// Every match shares y=0 and differs only in x — pins both layers of
    /// #60: the y-only band collection AND the root-overflow extent collapse
    /// that would clamp a naive scroll_x back to 0.
    const HSLIDES_HTML: &str = r#"<!doctype html><html><head><style>
html,body{margin:0;padding:0;overflow:hidden}
.deck{display:flex;width:800px;height:300px}
.slide{flex:0 0 400px;height:300px}
#h1{background:#c0392b}
#h2{background:#2980b9}
</style></head><body>
<div class="deck"><div class="slide" id="h1"></div><div class="slide" id="h2"></div></div>
</body></html>"#;

    /// The export idiom the 智能体手机 deck rides: screen layout is the flex
    /// carousel (script writes inline viewport-unit transforms), and the
    /// author parks the one-slide-per-page layout in `@media print` —
    /// `display:block` un-stack plus `transform:none !important` to cancel
    /// the inline offsets, with the deck's `height:100%` folding to auto
    /// against the now-auto body (§10.5) so it grows to stack every slide —
    /// the fixed-height deck would keep clipping slides 2+ via its own
    /// `overflow:hidden` (#65). Print slides are 1500px so the stacked
    /// content (3000) exceeds every persona viewport (≤2452): the deck
    /// height probe below is then deterministic — folded it's 3000, unfixed
    /// it sticks at the viewport. Chrome's save-as-PDF runs under print
    /// media, and `/pdf` now does the same. Discriminators: block-stretched
    /// slide width (800, not the flex 400) catches a dead print arm; the
    /// stacked y origins (0/1500) catch a surviving inline transform; the
    /// deck height catches the §10.5 fold; distinct inked pages catch the
    /// rest.
    const DECK_PRINT_HTML: &str = r#"<!doctype html><html><head><style>
html,body{margin:0;padding:0;overflow:hidden;height:100%}
.deck{display:flex;width:800px;height:100%;overflow:hidden}
.slide{flex:0 0 400px;height:300px}
#h1{background:#c0392b}
#h2{background:#2980b9}
@media print {
  html,body{overflow:visible;height:auto}
  .deck{display:block}
  .slide{page-break-after:always;height:1500px;transform:none !important}
}
</style></head><body>
<div class="deck"><div class="slide" id="h1"></div><div class="slide" id="h2"></div></div>
<script>
document.querySelectorAll('.slide').forEach(function(el, i) {
  el.style.transform = 'translateY(' + (100 * i) + 'vh)';
});
</script>
</body></html>"#;

    /// Text nodes only — body has no element children, so the probe's child
    /// bottoms list is empty and body's own box stretches to the viewport:
    /// the extent must come from the Text paint items. ~24 wrapped lines at
    /// line-height 20px ≈ 480px: paginates at page_h 300 but is far shorter
    /// than the 1000px test viewport — the old fallback (viewport-clamped
    /// scrollHeight) turned this into 4 mostly-blank pages.
    fn bare_text_html() -> &'static str {
        let text = "lorem ipsum dolor sit amet consectetur adipiscing elit sed do \
             eiusmod tempor incididunt ut labore et dolore magna aliqua ut enim ad \
             minim veniam quis nostrud exercitation ullamco laboris nisi ut aliquip \
             ex ea commodo consequat duis aute irure dolor in reprehenderit in \
             voluptate velit esse cillum dolore eu fugiat nulla pariatur ";
        let html = format!(
            r#"<!doctype html><html><head><style>
html,body{{margin:0;padding:0;width:400px;font-size:16px;line-height:20px;color:#000}}
</style></head><body>{}</body></html>"#,
            text.repeat(3)
        );
        Box::leak(html.into_boxed_str())
    }

    fn spawn_html_server(html: &'static str) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut buf = [0u8; 1024];
                let _ = std::io::Read::read(&mut stream, &mut buf);
                let body = html.as_bytes();
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(body);
                let _ = stream.flush();
            }
        });
        port
    }

    fn test_page() -> EnginePage {
        let context = Arc::new(BrowserContext::with_storage_and_network(
            "pages-test".into(),
            None,
            false,
            None,
            None,
            true, // allow_private_network: the fixture server is 127.0.0.1
            None,
        ));
        let mut page = EnginePage::new("pages-page".into(), context);
        page.set_layout_policy(LayoutPolicy::OnDemand);
        page
    }

    async fn navigated(html: &'static str, path: &str) -> EnginePage {
        let port = spawn_html_server(html);
        let mut page = test_page();
        page.navigate_with_wait(&format!("http://127.0.0.1:{port}/{path}"), WaitUntil::Load)
            .await
            .expect("navigate fixture");
        page.settle_until_idle(5000).await;
        page
    }

    /// Every page must carry real content — a blank (all-white) band means
    /// the break logic walked past the content.
    fn has_ink(frame: &diting::diting_js::ops::BandFrame) -> bool {
        frame
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .any(|px| px[0] != 255 || px[1] != 255 || px[2] != 255)
    }

    /// #218 (takumi #1804): a line taller than the page must not blow up
    /// or truncate the pump — the pages covering it carry its fragments
    /// (raster mode paints the partial tile per page; vector mode retains
    /// the line op on each covering page, the PDF page box clipping it),
    /// and content after the line keeps flowing onto later pages.
    #[tokio::test(flavor = "current_thread")]
    async fn print_line_taller_than_page_fragments_across_pages() {
        let html: &'static str = r#"<!doctype html><html><head><style>
html,body{margin:0;padding:0}
#tall{width:400px;height:1000px;display:flex;background:#c0392b}
#after{width:400px;height:120px;background:#27ae60}
#giant{width:400px;font-size:500px;line-height:1;color:#2980b9}
#tail{width:400px;height:80px;background:#8e44ad}
</style></head><body>
<div id="tall"><div style="width:100px;background:#2980b9"></div></div>
<div id="after"></div>
<div id="giant">M</div>
<div id="tail"></div>
</body></html>"#;
        let blue_px = |p: &PageImage| {
            p_rgba_frame(p)
                .rgba
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|px| px[0] < 100 && px[1] < 130 && px[2] > 140)
                .count()
        };
        // Raster mode: the giant glyph's ink splits across the two pages
        // covering its line (1120-1700 document space).
        let mut page = navigated(html, "tall.html").await;
        let set = render_page_set(
            &mut page,
            &PagePumpOptions {
                mode: PageMode::Print,
                page_size: (400.0, 300.0),
                max_pages: 30,
                collect_text: false,
            },
        )
        .await
        .expect("oversized line does not error");
        let shape: Vec<_> = set.pages.iter().map(|p| (p.origin_y, p.height)).collect();
        assert_eq!(
            shape,
            vec![
                (0.0, 300),
                (300.0, 300),
                (600.0, 300),
                (900.0, 220),
                (1120.0, 300),
                (1420.0, 280)
            ],
            "greedy break at #after's bottom (1120), guillotine inside the giant line"
        );
        assert!(
            blue_px(&set.pages[4]) > 5000,
            "giant glyph top fragment paints"
        );
        assert!(
            blue_px(&set.pages[5]) > 5000,
            "giant glyph bottom fragment paints"
        );
        assert!(
            has_ink(&p_rgba_frame(&set.pages[5])),
            "tail block continues after the line"
        );

        // Vector mode: the line op is retained on both covering pages —
        // band-local baseline below page 4's bottom (only the glyph's top
        // shows there), on-page on page 5.
        let mut page = navigated(html, "tall.html").await;
        let set = render_page_set(
            &mut page,
            &PagePumpOptions {
                mode: PageMode::Print,
                page_size: (400.0, 300.0),
                max_pages: 30,
                collect_text: true,
            },
        )
        .await
        .expect("oversized line does not error (vector)");
        let m_ops = |i: usize| {
            set.text_ops[i]
                .iter()
                .filter_map(|op| match op {
                    diting::diting_layout::paint::PdfOp::Line(l)
                        if l.glyphs.iter().any(|g| g.unicode == "M") =>
                    {
                        Some(l.glyphs[0].y)
                    }
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        let p4 = m_ops(4);
        assert_eq!(p4.len(), 1, "page 4 retains the giant line op: {p4:?}");
        assert!(
            p4[0] > 300.0 && p4[0] < 300.0 + 500.0,
            "page 4 baseline sits below the page bottom (glyph top fragment): {}",
            p4[0]
        );
        let p5 = m_ops(5);
        assert_eq!(p5.len(), 1, "page 5 retains the giant line op: {p5:?}");
        assert!(
            p5[0] > 0.0 && p5[0] < 280.0,
            "page 5 baseline on-page: {}",
            p5[0]
        );
        assert!(
            has_ink(&p_rgba_frame(&set.pages[5])),
            "tail continues (vector mode)"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn print_breaks_on_block_boundaries() {
        let mut page = navigated(PRINT_HTML, "print.html").await;
        let opts = PagePumpOptions {
            mode: PageMode::Print,
            page_size: (400.0, 300.0),
            max_pages: 10,
            collect_text: false,
        };
        let set = render_page_set(&mut page, &opts)
            .await
            .expect("page set renders");
        assert_eq!(
            set.pages.len(),
            4,
            "one page per 200px block at page_h 300: {:?}",
            set.pages
                .iter()
                .map(|p| (p.origin_y, p.height))
                .collect::<Vec<_>>()
        );
        for (i, p) in set.pages.iter().enumerate() {
            assert_eq!((p.width, p.height), (400, 200), "page {i} size");
            assert_eq!(p.origin_y, (i as f32) * 200.0, "page {i} origin");
            assert!(has_ink(&p_rgba_frame(p)), "page {i} is not blank");
        }
    }

    // Helper: build a BandFrame view of a PageImage for has_ink (origin_y
    // and content size don't matter for the ink check).
    fn p_rgba_frame(p: &PageImage) -> diting::diting_js::ops::BandFrame {
        diting::diting_js::ops::BandFrame {
            rgba: p.rgba.clone(),
            width: p.width,
            height: p.height,
            dx: 0.0,
            dy: 0.0,
            content_size: (p.width as f32, p.height as f32),
            text_ops: Vec::new(),
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn slides_one_page_per_match() {
        let mut page = navigated(SLIDES_HTML, "slides.html").await;
        let opts = PagePumpOptions {
            mode: PageMode::Slides(".slide".to_string()),
            page_size: (400.0, 300.0),
            max_pages: 10,
            collect_text: false,
        };
        let set = render_page_set(&mut page, &opts)
            .await
            .expect("slides render");
        assert_eq!(
            set.pages.len(),
            3,
            "gap div is not a .slide: {:?}",
            set.pages
                .iter()
                .map(|p| (p.origin_y, p.height))
                .collect::<Vec<_>>()
        );
        // Heights match the elements: 120 / 200 / 160 (±1px layout rounding).
        let heights: Vec<u32> = set.pages.iter().map(|p| p.height).collect();
        assert_eq!(heights[0], 120);
        assert_eq!(heights[1], 200);
        assert_eq!(heights[2], 160);
        // Origins are the document offsets: 0, 200 (120 + 80 gap), 400.
        assert_eq!(set.pages[0].origin_y, 0.0);
        assert_eq!(set.pages[1].origin_y, 200.0);
        assert_eq!(set.pages[2].origin_y, 400.0);
        for (i, p) in set.pages.iter().enumerate() {
            assert!(has_ink(&p_rgba_frame(p)), "slide {i} is not blank");
        }
    }

    /// #60: a horizontal flex-row deck with the root `overflow: hidden` —
    /// every match shares y=0, so the y-only band collection used to emit
    /// the first viewport's frame for every slide (and the scroll-semantics
    /// extent collapse would have eaten a naive scroll_x too). The two pages
    /// must be distinct pixels, each sized to its element.
    #[tokio::test(flavor = "current_thread")]
    async fn slides_horizontal_deck_pages_differ() {
        let mut page = navigated(HSLIDES_HTML, "hslides.html").await;
        let opts = PagePumpOptions {
            mode: PageMode::Slides(".slide".to_string()),
            page_size: (400.0, 300.0),
            max_pages: 10,
            collect_text: false,
        };
        let set = render_page_set(&mut page, &opts)
            .await
            .expect("horizontal slides render");
        assert_eq!(set.pages.len(), 2);
        for (i, p) in set.pages.iter().enumerate() {
            assert_eq!(
                (p.width, p.height),
                (400, 300),
                "slide {i} sized to its element"
            );
            assert!(has_ink(&p_rgba_frame(p)), "slide {i} is not blank");
        }
        assert_ne!(
            set.pages[0].rgba, set.pages[1].rgba,
            "horizontal deck must not emit the same frame for every match (#60)"
        );
    }

    /// The `/pdf` export contract for deck pages (the 智能体手机 PPT incident):
    /// print-media emulation must activate the `@media print` un-stack (block
    /// layout, slides stacked vertically), the block's
    /// `transform:none !important` must cancel the inline viewport-unit
    /// transforms the carousel script wrote, and the deck's `height:100%`
    /// must fold to auto against the auto-height body (§10.5, #65) so the
    /// deck grows to its stacked content instead of sticking at one viewport
    /// and clipping slides 2+ through its own `overflow:hidden`.
    #[tokio::test(flavor = "current_thread")]
    async fn slides_print_media_unstacks_deck_over_inline_transform() {
        let mut page = navigated(DECK_PRINT_HTML, "deckprint.html").await;
        // What do_pdf pins before navigation: print media (Chrome's
        // save-as-PDF semantics).
        page.set_emulated_media(None, Some(Some("print".into())));
        let opts = PagePumpOptions {
            mode: PageMode::Slides(".slide".to_string()),
            page_size: (800.0, 300.0),
            max_pages: 10,
            collect_text: false,
        };
        // The §10.5 fold, directly: the deck's own box must span the stacked
        // slides (2 × 1500). Unfolded it sticks at the persona viewport
        // (902..2452 observed) — 3000 clears every persona, so the assert is
        // deterministic both ways.
        let deck_h = page
            .evaluate("document.querySelector('.deck').getBoundingClientRect().height")
            .as_f64()
            .unwrap_or(0.0);
        assert!(
            deck_h >= 2999.0,
            "deck height:100% must fold to auto against the auto body and span the stacked slides (#65); got {deck_h}"
        );
        let set = render_page_set(&mut page, &opts)
            .await
            .expect("print deck renders");
        assert_eq!(set.pages.len(), 2);
        for (i, p) in set.pages.iter().enumerate() {
            assert_eq!(
                (p.width, p.height),
                (800, 1500),
                "slide {i} block-stretched, print height honored"
            );
            assert!(has_ink(&p_rgba_frame(p)), "slide {i} is not blank");
        }
        assert_eq!(set.pages[0].origin_y, 0.0, "slide 1 at the top");
        assert_eq!(
            set.pages[1].origin_y, 1500.0,
            "slide 2 stacked below slide 1 — the print un-stack with the inline transform canceled"
        );
        assert_ne!(
            set.pages[0].rgba, set.pages[1].rgba,
            "the two slides carry distinct backgrounds"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn selector_without_matches_errors() {
        let mut page = navigated(PRINT_HTML, "nomatch.html").await;
        let opts = PagePumpOptions {
            mode: PageMode::Slides(".missing".to_string()),
            page_size: (400.0, 300.0),
            max_pages: 10,
            collect_text: false,
        };
        let err = render_page_set(&mut page, &opts).await.unwrap_err();
        assert!(matches!(err, PageError::NoSelectorMatches { .. }), "{err}");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn page_cap_is_enforced() {
        let mut page = navigated(PRINT_HTML, "cap.html").await;
        let opts = PagePumpOptions {
            mode: PageMode::Print,
            page_size: (400.0, 300.0),
            max_pages: 2,
            collect_text: false,
        };
        let err = render_page_set(&mut page, &opts).await.unwrap_err();
        assert!(
            matches!(err, PageError::PageCapExceeded { asked: 4, cap: 2 }),
            "{err}"
        );
    }

    /// Bare-text body: no element children → the extent must come from the
    /// text paint items (html/body stretch to the viewport, so even body's
    /// own box lies). The text's ink extent (est. 480px) paginates into
    /// exactly 2 pages, every page carries ink. The old fallback was
    /// viewport-clamped scrollHeight = innerHeight — and the test viewport is
    /// persona-random (902..2452 observed), so the bug paginated into a
    /// persona-dependent 3-8 mostly-blank pages.
    #[tokio::test(flavor = "current_thread")]
    async fn bare_text_body_paginates_without_blank_tail() {
        let mut page = navigated(bare_text_html(), "bare.html").await;
        let opts = PagePumpOptions {
            mode: PageMode::Print,
            page_size: (400.0, 300.0),
            max_pages: 10,
            collect_text: false,
        };
        let set = render_page_set(&mut page, &opts)
            .await
            .expect("bare text renders");
        assert_eq!(
            set.pages.len(),
            2,
            "ink extent 480px at page_h 300 is 2 pages: {:?}",
            set.pages
                .iter()
                .map(|p| (p.origin_y, p.height))
                .collect::<Vec<_>>()
        );
        for (i, p) in set.pages.iter().enumerate() {
            assert!(
                has_ink(&p_rgba_frame(p)),
                "page {i} is blank — blank-tail bug"
            );
        }
    }

    /// The PDF writer's shape: header with binary marker, per-page objects,
    /// a well-formed xref + trailer, and verbatim JPEG bytes inside streams.
    #[test]
    fn pdf_packaging_shape() {
        // Minimal real JPEGs (SOI + EOI is enough for the writer — it never
        // parses the stream).
        let j1 = vec![0xFF, 0xD8, 0xFF, 0xE0, 1, 2, 3, 0xFF, 0xD9];
        let j2 = vec![0xFF, 0xD8, 9, 9, 0xFF, 0xD9];
        let pdf = pdf_of_pages(&[(794, 1123, &j1, &[]), (794, 200, &j2, &[])]);
        assert!(
            pdf.starts_with(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3"),
            "header + binary marker"
        );
        assert!(pdf.ends_with(b"%%EOF\n"), "trailer");
        let text = String::from_utf8_lossy(&pdf);
        assert!(text.contains("/Count 2"), "pages count");
        assert!(text.contains("/Filter /DCTDecode"), "jpeg embedding");
        assert!(text.contains("startxref"), "xref pointer");
        // xref offsets must point at real objects: the first listed offset
        // is object 1's "1 0 obj".
        let start = text.rfind("startxref").expect("marker");
        let xref_at: usize = text[start..]
            .trim_start_matches("startxref\n")
            .split_whitespace()
            .next()
            .and_then(|s| s.parse().ok())
            .expect("numeric startxref");
        assert_eq!(
            &pdf[xref_at..xref_at + 4],
            b"xref",
            "startxref points at the xref table"
        );
        // Every "n" entry's offset should land on "<n> 0 obj". The walk runs
        // on raw bytes, not the lossy `text`: the binary marker and the JPEG
        // streams contain invalid UTF-8 that from_utf8_lossy widens to
        // U+FFFD, shifting every later byte offset in the string. skip(3)
        // walks past "xref", the count line, and the free entry (…65535 f)
        // that precedes them; entries carry the 20-byte trailing space, so
        // the line is trimmed before the n-check.
        let entries: Vec<&[u8]> = pdf[xref_at..]
            .split(|&b| b == b'\n')
            .skip(3)
            .take_while(|l| l.trim_ascii().ends_with(b"n"))
            .collect();
        assert_eq!(entries.len(), 8, "2 fixed + 3×2 objects");
        for (i, e) in entries.iter().enumerate() {
            let off: usize = std::str::from_utf8(&e[..10])
                .ok()
                .and_then(|s| s.parse().ok())
                .expect("10-digit offset");
            let expect = format!("{} 0 obj", i + 1);
            assert!(
                pdf[off..].starts_with(expect.as_bytes()),
                "obj {} offset",
                i + 1
            );
        }
    }

    /// The vector text layer end-to-end at the writer level: hand-built
    /// glyph ops in, Type0/CIDFontType2/FontFile2/ToUnicode out, BT/Tf/Tm/Tj
    /// runs with clip brackets and decoration fills, and an xref that still
    /// points at every object once the 5-per-face block is appended.
    #[test]
    fn pdf_text_layer_embeds_fonts_and_glyph_ops() {
        use diting::diting_layout::paint::{PdfLine, PdfOp};
        use diting::diting_layout::text::{PdfFace, PdfGlyph};

        let j1 = vec![0xFF, 0xD8, 0xFF, 0xE0, 0xFF, 0xD9];
        let ops = vec![
            PdfOp::Clip {
                x: 0.0,
                y: 0.0,
                w: 400.0,
                h: 100.0,
            },
            PdfOp::Line(PdfLine {
                font_size: 16.0,
                color: [0, 0, 0, 255],
                glyphs: vec![
                    PdfGlyph {
                        gid: 68,
                        x: 10.0,
                        y: 20.0,
                        advance: 9.0,
                        face: PdfFace::Regular,
                        unicode: "A".into(),
                    },
                    PdfGlyph {
                        gid: 120,
                        x: 25.0,
                        y: 20.0,
                        advance: 8.0,
                        face: PdfFace::Regular,
                        unicode: String::new(),
                    },
                    PdfGlyph {
                        gid: 1234,
                        x: 50.0,
                        y: 40.0,
                        advance: 16.0,
                        face: PdfFace::Regular,
                        unicode: "中".into(),
                    },
                ],
                strokes: vec![(10.0, 24.0, 9.0)],
            }),
            PdfOp::PopClip,
            PdfOp::Line(PdfLine {
                font_size: 16.0,
                color: [0, 0, 0, 255],
                glyphs: vec![PdfGlyph {
                    gid: 70,
                    x: 10.0,
                    y: 60.0,
                    advance: 9.0,
                    face: PdfFace::Bold,
                    unicode: "B".into(),
                }],
                strokes: Vec::new(),
            }),
        ];
        let pdf = pdf_of_pages(&[(794, 1123, &j1, &ops)]);
        // contains() is position-free, so the lossy whole-file string is
        // safe even though the JPEG bytes sit mid-file; the xref walk below
        // stays on raw bytes.
        let text = String::from_utf8_lossy(&pdf);

        // Font stack: one 5-object block per used face (Regular + Bold, no
        // Mono since nothing routes to it).
        assert!(text.contains("/Subtype /Type0"), "Type0 wrapper");
        assert!(text.contains("/Subtype /CIDFontType2"), "CID font");
        assert!(text.contains("/Encoding /Identity-H"));
        assert!(text.contains("/FontFile2"), "embedded TTF");
        assert!(
            text.contains("/ToUnicode 10 0 R") && text.contains("/ToUnicode 15 0 R"),
            "Type0 dict links its CMap (what extractors follow)"
        );
        assert!(text.contains("DitingCJK-Regular"), "regular base font");
        assert!(text.contains("DitingCJK-Bold"), "bold base font");
        assert!(
            !text.contains("DitingMono-Regular"),
            "unused mono face not embedded"
        );

        // The FontFile2 stream embeds a compact subsetted TTF carrying the
        // used glyphs while preserving GIDs.
        let fonts = diting::diting_fonts::font_book();
        let regular = fonts.pdf_face_bytes(PdfFace::Regular);
        assert!(
            text.contains("/Length1 "),
            "FontFile2 carries Length1 for the subsetted TTF"
        );
        assert!(
            pdf.len() < regular.len(),
            "subsetted PDF ({} B) must be smaller than the full regular TTF ({} B)",
            pdf.len(),
            regular.len()
        );

        // Content stream: image draw, clip bracket (y flipped), color +
        // BT/ET, face-switched Tf, per-glyph Tm/Tj, underline fill.
        assert!(
            text.contains("q 595.50 0 0 842.25 0 0 cm /Im0 Do Q"),
            "image draw"
        );
        assert!(text.contains("/MediaBox [0 0 595.50 842.25]"), "px → pt");
        assert!(
            text.contains("q 0.00 767.25 300.00 75.00 re W n"),
            "clip, y flipped"
        );
        assert!(text.contains("0.000 0.000 0.000 rg\nBT\n"), "color then BT");
        assert!(text.contains("/F1 12.000 Tf"), "16px @96dpi → 12pt");
        assert!(
            text.contains("1 0 0 1 7.50 827.25 Tm <0044> Tj"),
            "glyph 'A'"
        );
        assert!(
            text.contains("<0078> Tj"),
            "continuation glyph, no extra Tf"
        );
        assert!(text.contains("<04D2> Tj"), "CJK glyph '中'");
        assert!(text.contains("/F2 12.000 Tf"), "bold face switch");
        assert!(text.contains("<0046> Tj"), "bold glyph 'B'");
        assert!(text.contains("ET\n"));
        assert!(
            text.contains("7.50 823.50 6.75 0.75 re f"),
            "underline fill"
        );
        assert!(text.contains("Q\n"), "pop clip");

        // Page resources reference exactly the used faces.
        assert!(
            text.contains("/Font << /F1 6 0 R /F2 11 0 R >>"),
            "F1@6 F2@11"
        );

        // CID widths: px advances scaled to font units per em.
        let (_, _, upem) = fonts.pdf_face_metrics(PdfFace::Regular).unwrap();
        assert!(
            text.contains(&format!("68 [{}", (9.0 / 16.0 * upem).round())),
            "/W entry for gid 68"
        );
        assert!(
            text.contains(&format!("/DW {:.0}", upem * 0.6)),
            "default width"
        );

        // ToUnicode CMap: first text per gid as UTF-16BE, decoded back the
        // way a PDF text extractor reads it.
        assert!(text.contains("beginbfchar"));
        fn decode_cmap_entry(text: &str, gid_hex: &str) -> Option<String> {
            let marker = format!("<{gid_hex}> <");
            let at = text.find(&marker)? + marker.len();
            let hex: String = text[at..].chars().take_while(|c| *c != '>').collect();
            let units: Vec<u16> = (0..hex.len())
                .step_by(4)
                .filter_map(|i| u16::from_str_radix(&hex[i..i + 4], 16).ok())
                .collect();
            String::from_utf16(&units).ok()
        }
        assert_eq!(decode_cmap_entry(&text, "0044").as_deref(), Some("A"));
        assert_eq!(decode_cmap_entry(&text, "04D2").as_deref(), Some("中"));
        assert_eq!(decode_cmap_entry(&text, "0046").as_deref(), Some("B"));

        // xref integrity with the face block appended.
        let start = text.rfind("startxref").expect("marker");
        let xref_at: usize = text[start..]
            .trim_start_matches("startxref\n")
            .split_whitespace()
            .next()
            .and_then(|s| s.parse().ok())
            .expect("numeric startxref");
        let entries: Vec<&[u8]> = pdf[xref_at..]
            .split(|&b| b == b'\n')
            .skip(3)
            .take_while(|l| l.trim_ascii().ends_with(b"n"))
            .collect();
        assert_eq!(entries.len(), 15, "2 fixed + 3×1 page objs + 5×2 face objs");
        for (i, e) in entries.iter().enumerate() {
            let off: usize = std::str::from_utf8(&e[..10])
                .ok()
                .and_then(|s| s.parse().ok())
                .expect("10-digit offset");
            let expect = format!("{} 0 obj", i + 1);
            assert!(
                pdf[off..].starts_with(expect.as_bytes()),
                "obj {} offset",
                i + 1
            );
        }
    }

    /// The collection half of the flag: ordinary text comes back as glyph
    /// ops while a text-shadow run stays raster-only and never reaches the
    /// text layer (it would paint twice).
    #[tokio::test(flavor = "current_thread")]
    async fn collect_text_vectors_plain_and_skips_shadow() {
        use diting::diting_layout::paint::PdfOp;

        const HTML: &str = r#"<!doctype html><html><head><style>
html,body{margin:0;padding:0}
</style></head><body>
<div style="font-size:16px;color:#111">PLAINTEXT</div>
<div style="font-size:16px;text-shadow:2px 2px 2px #888">zzshadowzz</div>
</body></html>"#;
        let mut page = navigated(HTML, "collect.html").await;
        let opts = PagePumpOptions {
            mode: PageMode::Print,
            page_size: (400.0, 300.0),
            max_pages: 10,
            collect_text: true,
        };
        let set = render_page_set(&mut page, &opts).await.expect("render");
        let has_glyph = |needle: char| {
            set.text_ops.iter().flatten().any(|op| match op {
                PdfOp::Line(l) => l.glyphs.iter().any(|g| g.unicode.contains(needle)),
                _ => false,
            })
        };
        assert!(has_glyph('P'), "plain text run vectorizes");
        assert!(!has_glyph('z'), "text-shadow run stays raster");
    }

    /// Emoji glyphs come from the fallback face — the shaper can't route
    /// them to an embedded face, so an emoji-only page yields no glyph lines.
    #[tokio::test(flavor = "current_thread")]
    async fn emoji_only_page_stays_raster() {
        use diting::diting_layout::paint::PdfOp;

        const HTML: &str = r#"<!doctype html><html><head><style>
html,body{margin:0;padding:0}
</style></head><body><div style="font-size:32px">🚀🔥</div></body></html>"#;
        let mut page = navigated(HTML, "emoji.html").await;
        let opts = PagePumpOptions {
            mode: PageMode::Print,
            page_size: (400.0, 300.0),
            max_pages: 10,
            collect_text: true,
        };
        let set = render_page_set(&mut page, &opts).await.expect("render");
        assert!(
            set.text_ops
                .iter()
                .flatten()
                .all(|op| !matches!(op, PdfOp::Line(_))),
            "no glyph lines for fallback-face glyphs: {:?}",
            set.text_ops
        );
    }

    /// The encoders produce their format magics from an RGBA frame.
    #[test]
    fn encoders_emit_format_magics() {
        // 2×2 frame, one red pixel — enough for a valid encode.
        let rgba = [
            255, 0, 0, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255,
        ];
        let jpeg = jpeg_of(2, 2, &rgba, 90).expect("jpeg");
        assert_eq!(&jpeg[..2], &[0xFF, 0xD8], "jpeg SOI magic");
        let png = png_of(2, 2, &rgba).expect("png");
        assert_eq!(&png[..4], &[0x89, b'P', b'N', b'G'], "png magic");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn round61_pages_enforces_pixel_caps() {
        let mut page = navigated("<!doctype html><html><body>hi</body></html>", "cap.html").await;
        let huge_opts = PagePumpOptions {
            mode: PageMode::Print,
            page_size: (16_000.0, 16_000.0),
            max_pages: 5,
            collect_text: false,
        };
        let err = render_page_set(&mut page, &huge_opts).await.unwrap_err();
        assert!(matches!(err, PageError::PageCapExceeded { .. }), "{err}");
    }

    #[test]
    fn round63_pdf_handles_empty_unicode_face_and_nonfinite_metrics() {
        use diting::diting_layout::paint::{PdfLine, PdfOp};
        use diting::diting_layout::text::{PdfFace, PdfGlyph};

        let ops = [
            PdfOp::Clip {
                x: 0.0,
                y: f32::MAX,
                w: 10.0,
                h: f32::MAX,
            },
            PdfOp::Line(PdfLine {
                font_size: 16.0,
                color: [0, 0, 0, 255],
                glyphs: vec![PdfGlyph {
                    gid: 3,
                    x: 10.0,
                    y: 20.0,
                    advance: f32::NAN,
                    face: PdfFace::Regular,
                    unicode: String::new(),
                }],
                strokes: vec![(0.0, f32::MAX, 10.0)],
            }),
            PdfOp::PopClip,
        ];
        let jpeg = [0xFFu8, 0xD8, 0xFF, 0xD9];
        let pdf = pdf_of_pages(&[(100, 100, &jpeg[..], &ops[..])]);
        assert!(pdf.starts_with(b"%PDF-1.4\n"));
        // Inspect the textual PDF objects before the raw embedded FontFile2
        // binary stream (content stream + CIDFont /W + FontDescriptor).
        let font_bin = pdf
            .windows(b"/Length1 ".len())
            .position(|w| w == b"/Length1 ")
            .unwrap_or(pdf.len());
        let head = String::from_utf8_lossy(&pdf[..font_bin]);
        assert!(!head.contains("NaN"), "PDF objects must never contain NaN");
        assert!(!head.contains("inf"), "PDF objects must never contain inf");
        assert!(
            head.contains("/W [ 3 [0] ]"),
            "NaN advance should clamp to 0 width, got: {head}"
        );
        // ToUnicode CMap after FontFile2 must exist even when all glyphs had
        // empty unicode strings (used to panic indexing to_unicode[f]).
        assert!(
            pdf.windows(b"begincmap".len()).any(|w| w == b"begincmap"),
            "ToUnicode CMap stream must be emitted without panicking"
        );
    }

    #[test]
    fn wave3_rle_rgb_roundtrip_and_no_jpeg_magic_collision() {
        fn decode_rle(encoded: &[u8]) -> Vec<u8> {
            let mut out = Vec::new();
            let mut i = 0;
            while i < encoded.len() {
                let b = encoded[i];
                i += 1;
                if b == 128 {
                    break;
                } else if b < 128 {
                    let len = usize::from(b) + 1;
                    out.extend_from_slice(&encoded[i..i + len]);
                    i += len;
                } else {
                    let count = 257 - usize::from(b);
                    let val = encoded[i];
                    i += 1;
                    out.extend(std::iter::repeat_n(val, count));
                }
            }
            out
        }

        // Top-left pixel starts with [0xD8, 0xD8, 0x11] — would collide with
        // JPEG magic [0xFF, 0xD8] if 2-byte repeat runs were emitted.
        let rgba = [
            0xD8, 0xD8, 0x11, 255, // pixel 0
            0x00, 0x00, 0x00, 255, // pixel 1
            0x00, 0x00, 0x00, 255, // pixel 2
            0xFF, 0xFF, 0xFF, 255, // pixel 3
        ];
        let enc = rle_rgb_of(4, 1, &rgba).expect("rle encode");
        assert_ne!(
            &enc[..2],
            &[0xFF, 0xD8],
            "RLE stream must never begin with JPEG SOI magic"
        );
        let expected_rgb: Vec<u8> = rgba
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|px| [px[0], px[1], px[2]])
            .collect();
        assert_eq!(decode_rle(&enc), expected_rgb, "lossless RLE roundtrip");

        let pdf = pdf_of_pages(&[(4, 1, &enc, &[])]);
        let s = String::from_utf8_lossy(&pdf);
        assert!(
            s.contains("/Filter /RunLengthDecode"),
            "non-JPEG stream uses /RunLengthDecode"
        );
        assert!(!s.contains("/Filter /DCTDecode"));
    }

    #[test]
    fn wave3_ttf_subsetter_preserves_gids_and_shrinks_bundled_font() {
        use diting::diting_layout::text::PdfFace;
        use std::collections::BTreeSet;

        let fonts = diting::diting_fonts::font_book();
        let orig = fonts.pdf_face_bytes(PdfFace::Regular);
        let used: BTreeSet<u16> = [3, 36, 55, 70].into_iter().collect();
        let sub = subset_ttf_preserve_gids(orig, &used);
        assert!(
            sub.len() < 64 * 1024,
            "subsetted TTF ({} B) should be compact (orig {} B)",
            sub.len(),
            orig.len()
        );
        assert_eq!(&sub[0..4], &0x0001_0000u32.to_be_bytes(), "SFNT version");
        // Verify whole-font checksum matches OpenType invariant 0xB1B0AFBA.
        let mut sum = 0u32;
        for chunk in sub.chunks(4) {
            let mut w = [0u8; 4];
            w[..chunk.len()].copy_from_slice(chunk);
            sum = sum.wrapping_add(u32::from_be_bytes(w));
        }
        assert_eq!(sum, 0xB1B0_AFBA, "head.checkSumAdjustment must validate");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn wave3_browser_print_honors_page_break_after_and_root_background() {
        let html = r#"<!doctype html><html><head><style>
div { page-break-after: always; }
</style></head><body>
<div>Page 1</div><div>Page 2</div><div>Page 3</div><div>Page 4</div><div>Page 5</div>
</body></html>"#;
        let mut page = navigated(html, "breaks.html").await;
        let opts = PagePumpOptions {
            mode: PageMode::BrowserPrint,
            page_size: (740.0, 980.0),
            max_pages: 20,
            collect_text: true,
        };
        let set = render_page_set(&mut page, &opts).await.expect("render");
        assert_eq!(
            set.pages.len(),
            5,
            "5 page-break-after divs must yield exactly 5 pages"
        );

        let bg_html = r#"<!doctype html><html><head><style>:root{background-color:black;}</style></head></html>"#;
        let mut bg_page = navigated(bg_html, "rootbg.html").await;
        let bg_opts = PagePumpOptions {
            mode: PageMode::BrowserPrint,
            page_size: (2.0, 2.0),
            max_pages: 5,
            collect_text: false,
        };
        let bg_set = render_page_set(&mut bg_page, &bg_opts)
            .await
            .expect("empty-body root bg renders 1 band");
        assert_eq!(bg_set.pages.len(), 1);
        assert_eq!(
            &bg_set.pages[0].rgba[0..3],
            &[0, 0, 0],
            "root black background must paint black pixels"
        );
    }

    #[test]
    fn wave3b_dense_ttf_subset_and_solid_rle_stay_compact() {
        use diting::diting_layout::paint::{PdfLine, PdfOp};
        use diting::diting_layout::text::{PdfFace, PdfGlyph};
        use std::collections::BTreeSet;

        let fonts = diting::diting_fonts::font_book();
        let orig = fonts.pdf_face_bytes(PdfFace::Regular);
        // Simulate high GIDs (e.g. digits at GID 8044..8053 in DitingCJK-Regular).
        let used: BTreeSet<u16> = [3, 8044, 8045, 8050].into_iter().collect();
        let (sub, map) = subset_ttf_inner(orig, &used, true);
        let map = map.expect("dense subset returns gid map");
        assert!(
            sub.len() < 8 * 1024,
            "dense TTF subset ({} B) must not carry 64 KB loca/hmtx padding",
            sub.len()
        );
        assert_eq!(*map.get(&0).unwrap(), 0, ".notdef stays GID 0");
        assert!(map.values().all(|&g| g < 32), "dense GIDs stay small");
        let mut sum = 0u32;
        for chunk in sub.chunks(4) {
            let mut w = [0u8; 4];
            w[..chunk.len()].copy_from_slice(chunk);
            sum = sum.wrapping_add(u32::from_be_bytes(w));
        }
        assert_eq!(sum, 0xB1B0_AFBA, "dense TTF checksum must validate");

        // Uniform solid-white page raster collapses to 5 bytes and emits /Width 1 /Height 1.
        let white = vec![255u8; 1200 * 1600 * 4];
        let enc = rle_rgb_or_solid_of(1200, 1600, &white).expect("solid rle");
        assert_eq!(enc, vec![2, 255, 255, 255, 128]);
        let ops = [PdfOp::Line(PdfLine {
            font_size: 16.0,
            color: [0, 0, 0, 255],
            glyphs: vec![PdfGlyph {
                x: 10.0,
                y: 20.0,
                gid: 8044,
                advance: 8.0,
                face: PdfFace::Regular,
                unicode: "1".to_string(),
            }],
            strokes: Vec::new(),
        })];
        let pdf = pdf_of_pages(&[(1200, 1600, &enc, &ops)]);
        assert!(
            pdf.len() < 12 * 1024,
            "1200x1600 text-only PDF ({} B) must stay compact",
            pdf.len()
        );
        let font_bin = pdf
            .windows(b"/Length1 ".len())
            .position(|w| w == b"/Length1 ")
            .unwrap_or(pdf.len());
        let head = String::from_utf8_lossy(&pdf[..font_bin]);
        assert!(head.contains("/Width 1 /Height 1"), "solid image is 1x1");
        assert!(
            head.contains("q 900.00 0 0 1200.00 0 0 cm /Im0 Do Q"),
            "1x1 solid image scales to full page box"
        );
        assert!(
            head.contains("<0001> Tj"),
            "high GID 8044 remapped densely to 0001: {head}"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn wave3b_page_breaks_do_not_bleed_previous_line_text() {
        use diting::diting_layout::paint::PdfOp;

        let html = r#"<!doctype html><html><head><style>
div { page-break-after: always; }
</style></head><body>
<div>Page 1</div><div>Page 2</div><div>Page 3</div>
</body></html>"#;
        let mut page = navigated(html, "no-bleed.html").await;
        let opts = PagePumpOptions {
            mode: PageMode::BrowserPrint,
            page_size: (740.0, 980.0),
            max_pages: 10,
            collect_text: true,
        };
        let set = render_page_set(&mut page, &opts).await.expect("render");
        assert_eq!(set.pages.len(), 3);
        let page_texts: Vec<String> = set
            .text_ops
            .iter()
            .map(|ops| {
                let mut s = String::new();
                for op in ops {
                    if let PdfOp::Line(l) = op {
                        for g in &l.glyphs {
                            s.push_str(&g.unicode);
                        }
                    }
                }
                s
            })
            .collect();
        assert_eq!(page_texts, vec!["Page 1", "Page 2", "Page 3"]);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn scrolled_print_and_slide_bands_preserve_document_coordinates() {
        const SCROLLED_PRINT_HTML: &str = r#"<!doctype html><html><head><style>
html,body{margin:0;padding:0}
#hdr{position:fixed;top:0;left:0;width:400px;height:40px;background:#111}
.blk{width:400px;height:200px}
</style></head><body>
<div id="hdr"></div>
<div class="blk" style="background:#c0392b"></div>
<div class="blk" style="background:#27ae60"></div>
<div class="blk" style="background:#2980b9"></div>
<div class="blk" style="background:#8e44ad"></div>
</body></html>"#;

        let mut page = navigated(SCROLLED_PRINT_HTML, "scrolled-print.html").await;
        // Shrink viewport so scrollY can advance well past the first two blocks.
        page.set_viewport_override(400.0, 300.0, false, Some(1.0));
        let _ = page.evaluate("window.scrollTo(0, 350)");
        let sy = page.evaluate("window.scrollY").as_f64().unwrap_or(0.0);
        assert!(sy >= 300.0, "expected scrolled page, got scrollY={sy}");

        let opts = PagePumpOptions {
            mode: PageMode::Print,
            page_size: (400.0, 300.0),
            max_pages: 10,
            collect_text: false,
        };
        let set = render_page_set(&mut page, &opts)
            .await
            .expect("scrolled print renders");
        let shape: Vec<(f32, u32)> = set.pages.iter().map(|p| (p.origin_y, p.height)).collect();
        assert_eq!(
            shape,
            vec![(0.0, 200), (200.0, 200), (400.0, 200), (600.0, 200)],
            "scrolled print pagination must match unscrolled document-space breaks"
        );

        let mut slide_page = navigated(SLIDES_HTML, "scrolled-slides.html").await;
        slide_page.set_viewport_override(400.0, 200.0, false, Some(1.0));
        let _ = slide_page.evaluate("window.scrollTo(0, 250)");
        let slide_sy = slide_page
            .evaluate("window.scrollY")
            .as_f64()
            .unwrap_or(0.0);
        assert!(
            slide_sy >= 200.0,
            "expected scrolled slides page, got scrollY={slide_sy}"
        );
        let slide_opts = PagePumpOptions {
            mode: PageMode::Slides(".slide".to_string()),
            page_size: (400.0, 300.0),
            max_pages: 10,
            collect_text: false,
        };
        let slide_set = render_page_set(&mut slide_page, &slide_opts)
            .await
            .expect("scrolled slides render");
        let slide_shape: Vec<(f32, u32)> = slide_set
            .pages
            .iter()
            .map(|p| (p.origin_y, p.height))
            .collect();
        assert_eq!(
            slide_shape,
            vec![(0.0, 120), (200.0, 200), (400.0, 160)],
            "scrolled slide bands must keep document-space origins"
        );
    }

    #[test]
    fn ttf_subset_emits_post_v3_whenever_num_glyphs_changes_without_dense_remap() {
        use std::collections::{BTreeMap, BTreeSet};

        fn read_table<'a>(ttf: &'a [u8], want: &[u8; 4]) -> Option<&'a [u8]> {
            let nt = usize::from(u16::from_be_bytes([ttf[4], ttf[5]]));
            for i in 0..nt {
                let rec = 12 + i * 16;
                if &ttf[rec..rec + 4] == want {
                    let off = u32::from_be_bytes(ttf[rec + 8..rec + 12].try_into().ok()?) as usize;
                    let len = u32::from_be_bytes(ttf[rec + 12..rec + 16].try_into().ok()?) as usize;
                    return ttf.get(off..off + len);
                }
            }
            None
        }

        // Build a minimal valid TTF with 10 glyphs and a `post` v2.0 table
        // whose `numberOfGlyphs` is 10 and header bytes [4..32] carry a sentinel.
        let orig_ng = 10u16;
        let mut head = vec![0u8; 54];
        head[50..52].copy_from_slice(&1u16.to_be_bytes()); // long loca
        let mut maxp = vec![0u8; 6];
        maxp[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
        maxp[4..6].copy_from_slice(&orig_ng.to_be_bytes());
        let mut hhea = vec![0u8; 36];
        hhea[34..36].copy_from_slice(&orig_ng.to_be_bytes());
        let hmtx = vec![0u8; usize::from(orig_ng) * 4];
        let loca = vec![0u8; (usize::from(orig_ng) + 1) * 4];
        let glyf = vec![0u8; 4];
        let mut post = vec![0u8; 34 + usize::from(orig_ng) * 2];
        post[0..4].copy_from_slice(&0x0002_0000u32.to_be_bytes()); // post v2.0
        post[4..8].copy_from_slice(&0x1234_5678u32.to_be_bytes()); // sentinel italicAngle
        post[32..34].copy_from_slice(&orig_ng.to_be_bytes()); // numberOfGlyphs = 10

        let mut tables: BTreeMap<[u8; 4], Vec<u8>> = BTreeMap::new();
        tables.insert(*b"glyf", glyf);
        tables.insert(*b"head", head);
        tables.insert(*b"hhea", hhea);
        tables.insert(*b"hmtx", hmtx);
        tables.insert(*b"loca", loca);
        tables.insert(*b"maxp", maxp);
        tables.insert(*b"post", post);

        let mut synth = Vec::new();
        let nt = tables.len() as u16;
        synth.extend_from_slice(&0x0001_0000u32.to_be_bytes());
        synth.extend_from_slice(&nt.to_be_bytes());
        synth.extend_from_slice(&[0u8; 6]);
        let mut off = 12 + usize::from(nt) * 16;
        for (tag, data) in &tables {
            synth.extend_from_slice(tag);
            synth.extend_from_slice(&0u32.to_be_bytes());
            synth.extend_from_slice(&(off as u32).to_be_bytes());
            synth.extend_from_slice(&(data.len() as u32).to_be_bytes());
            off += (data.len() + 3) & !3;
        }
        for data in tables.values() {
            synth.extend_from_slice(data);
            while !synth.len().is_multiple_of(4) {
                synth.push(0);
            }
        }

        // Subset keeping GIDs {0, 3} with remap_dense = false (max_gid = 3 <= 2048):
        // new_ng = 4 != orig_ng = 10, so `post` must downgrade to 32-byte v3.0.
        let used: BTreeSet<u16> = [3].into_iter().collect();
        let sub = subset_ttf_preserve_gids(&synth, &used);
        let sub_maxp = read_table(&sub, b"maxp").expect("maxp present");
        assert_eq!(u16::from_be_bytes([sub_maxp[4], sub_maxp[5]]), 4);
        let sub_post = read_table(&sub, b"post").expect("post present");
        assert_eq!(sub_post.len(), 32, "post v3.0 must be 32 bytes");
        assert_eq!(
            u32::from_be_bytes(sub_post[0..4].try_into().unwrap()),
            0x0003_0000,
            "post must be upgraded to format 3.0 when numGlyphs shrinks"
        );
        assert_eq!(
            &sub_post[4..8],
            &0x1234_5678u32.to_be_bytes(),
            "post v3.0 must preserve metric header fields [4..32]"
        );

        // Bundled font with small GIDs (<= 2048) also gets a 32-byte post v3.0 table.
        let fonts = diting::diting_fonts::font_book();
        let orig = fonts.pdf_face_bytes(diting::diting_layout::text::PdfFace::Regular);
        let sub_bundled = subset_ttf_preserve_gids(orig, &[3, 36, 55].into_iter().collect());
        let bundled_post = read_table(&sub_bundled, b"post").expect("bundled post present");
        assert_eq!(bundled_post.len(), 32);
        assert_eq!(
            u32::from_be_bytes(bundled_post[0..4].try_into().unwrap()),
            0x0003_0000
        );
    }

    #[test]
    fn pdf_page_layout_rejects_invalid_paper_and_margins() {
        let valid = PdfPageLayout {
            paper_width_pt: 612.0,
            paper_height_pt: 792.0,
            margin_left_pt: 36.0,
            margin_top_pt: 36.0,
            scale: 1.0,
        };
        assert!(valid.validate().is_ok());
        assert!(valid.validate_margins(36.0, 36.0).is_ok());

        let j1 = [0xFFu8, 0xD8, 0xFF, 0xD9];
        assert!(try_pdf_of_pages_with_layout(&[(100, 100, &j1, &[])], Some(valid)).is_ok());

        let invalid_cases = [
            PdfPageLayout {
                paper_width_pt: f64::NAN,
                ..valid
            },
            PdfPageLayout {
                paper_height_pt: f64::INFINITY,
                ..valid
            },
            PdfPageLayout {
                paper_width_pt: 0.0,
                ..valid
            },
            PdfPageLayout {
                paper_height_pt: -100.0,
                ..valid
            },
            PdfPageLayout {
                margin_left_pt: -1.0,
                ..valid
            },
            PdfPageLayout {
                margin_top_pt: f64::NAN,
                ..valid
            },
            PdfPageLayout {
                margin_left_pt: 612.0,
                ..valid
            },
            PdfPageLayout {
                margin_top_pt: 800.0,
                ..valid
            },
            PdfPageLayout {
                scale: f64::NEG_INFINITY,
                ..valid
            },
            PdfPageLayout {
                scale: 0.0,
                ..valid
            },
        ];
        for bad in invalid_cases {
            assert!(bad.validate().is_err(), "expected Err for {bad:?}");
            assert!(
                try_pdf_of_pages_with_layout(&[(100, 100, &j1, &[])], Some(bad)).is_err(),
                "try_pdf_of_pages_with_layout must reject {bad:?}"
            );
            let fallback_pdf = pdf_of_pages_with_layout(&[(100, 100, &j1, &[])], Some(bad));
            let s = String::from_utf8_lossy(&fallback_pdf);
            assert!(!s.contains("NaN") && !s.contains("inf"));
            assert!(s.contains("/MediaBox [0 0 75.00 75.00]"));
        }

        // Opposite margins summing to >= paper size must also be rejected.
        assert!(valid.validate_margins(576.0, 36.0).is_err());
        assert!(valid.validate_margins(36.0, 756.0).is_err());
        assert!(valid.validate_margins(-1.0, 36.0).is_err());
        assert!(valid.validate_margins(36.0, f64::NAN).is_err());
        assert!(valid.validate_margins(f64::INFINITY, 36.0).is_err());
    }
}
