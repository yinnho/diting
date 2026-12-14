//! Stateless output entrypoints: screenshot / video / pdf.
//!
//! Thin glue over live-page paint (`screenshot` / `video` / `pages`). Gated on
//! the `screenshot` feature — same as the HTTP routes that call these.

#![cfg(feature = "screenshot")]

use super::browser::{inject_cookies, run_on_local_runtime};
use crate::{ScreenshotRequest, ScreenshotResponse};
use anyhow::Result;

/// /screenshot: render the JS-rendered DOM of a page to a PNG via the diting
/// engine.
///
/// Unlike /fetch (which can short-circuit to raw HTTP for static pages), this
/// always drives the diting browser so SPA/JS-rendered content is captured.
/// The page's `document.documentElement.outerHTML` is then fed to the diting
/// engine (own css+layout+paint stack) — no Chromium. Sub-resources (images,
/// head stylesheets) are pre-fetched through the page's own HTTP client (same
/// cookies/UA/proxy, plus stealth TLS when enabled) and served to the renderer
/// synchronously by PrefetchedNetProvider; misses answer empty so nothing
/// blocks paint.
#[cfg(feature = "screenshot")]
pub fn do_screenshot(req: ScreenshotRequest) -> Result<ScreenshotResponse> {
    run_on_local_runtime(move |_rt| {
        Box::pin(async move {
            // Literal-HTML mode: the bytes ride the request, nothing crosses
            // the wire — the robots/rate gates are URL-fetch contracts and
            // don't apply. The HTML is base64-encoded into a data: URL so
            // page.goto's existing data: branch (decoder + content-type)
            // feeds the very same load path a fetched document takes.
            let (target, html_mode) = match req.html.as_deref() {
                Some(h) if !h.trim().is_empty() => {
                    use base64::Engine;
                    (
                        format!(
                            "data:text/html;charset=utf-8;base64,{}",
                            base64::engine::general_purpose::STANDARD.encode(h)
                        ),
                        true,
                    )
                }
                _ => (req.url.clone(), false),
            };
            if !html_mode {
                crate::rate::check_domain(&req.url).map_err(anyhow::Error::msg)?;
            }
            let browser = super::browser::build_browser_with_jar(
                req.use_proxy,
                &target,
                req.tls_fingerprint.as_deref(),
                html_mode || req.cookies.is_empty(),
            )?;
            if !html_mode {
                inject_cookies(&browser, &req.cookies, &req.url);
            }
            let mut page = browser.new_page().await?;
            page.inner
                .set_layout_policy(diting::diting_browser::LayoutPolicy::OnDemand);
            // Pin the viewport before navigation (same as /video and /pdf):
            // JS-time layout (media queries) — and a bare SVG document's
            // root intrinsic — must agree with the requested render size.
            page.set_viewport_override(req.width as f32, req.height as f32, false, None);
            page.goto(&target).await?;

            if let Some(wait) = req.wait_secs {
                page.settle(super::fetch::user_wait_ms(wait)).await;
            }

            let final_url = page.url();
            let title: Option<String> = {
                let v = page.evaluate("document.title");
                v.as_str()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
            };

            // JS-rendered DOM — the same source /fetch uses for OutputFormat::Html.
            let html = page.content();
            // Pre-fetch while the page (its cookie'd HTTP client) is still alive.
            let resources = crate::screenshot::prefetch_render_resources(
                &page,
                &final_url,
                &html,
                req.width as f32,
            )
            .await;
            drop(page);
            drop(browser);

            // Render off-thread-ish: layout/paint is sync and CPU-bound.
            // We're already on a blocking runtime thread, so just call it directly.
            // diting — our own css+layout+paint stack (no Stylo/vello/parley in
            // the path) — is the only engine; "blitz" (the retired comparison
            // pipeline, deleted 2026-11-06) gets an explicit error.
            if let Some(e) = req.engine.as_deref().filter(|e| *e != "diting") {
                anyhow::bail!(
                    "engine={e:?} is not available (\"blitz\" was retired 2026-11-06; this build renders with diting only)"
                );
            }
            let rendered = crate::screenshot::render_html_to_png_diting(
                &html,
                &final_url,
                req.width,
                req.height,
                req.scale,
                req.full_page,
                req.selector.as_deref(),
                req.selector_all,
                &[],
                Some(&resources),
            )?;

            // Computed before the response struct moves `final_url`.
            let css_urls = crate::screenshot::stylesheet_hrefs(&html, &final_url);
            Ok(ScreenshotResponse {
                url: final_url,
                title,
                width: rendered.pixel_width,
                height: rendered.pixel_height,
                image_base64: base64_png(&rendered.png),
                format: "png".to_string(),
                selector_rects: if req.selector.is_some() {
                    Some(rendered.rects)
                } else {
                    None
                },
                selector_rects_diting: match req.selector.as_deref().filter(|_| req.diting_rects) {
                    Some(sel) => {
                        // css_urls computed above the response struct (before
                        // `final_url` moved) — link hrefs resolved absolute,
                        // not a `.css` suffix guess (MediaWiki's load.php
                        // sheets have no extension).
                        crate::screenshot::element_rects_diting(
                            &html,
                            sel,
                            req.selector_all,
                            req.width as f32,
                            req.height as f32,
                            // External <link> sheet bodies the prefetch pass already
                            // fetched — feed them to diting so its cascade sees what
                            // Blitz saw. Inline <style> blocks come from the HTML.
                            Some(
                                &resources
                                    .iter()
                                    .filter(|(k, v)| {
                                        !v.is_empty()
                                            && (css_urls.contains(k.as_str())
                                                || k.ends_with(".css"))
                                    })
                                    .map(|(_, v)| String::from_utf8_lossy(v.as_ref()).into_owned())
                                    .collect::<Vec<_>>()
                                    .join("\n"),
                            ),
                        )
                        .ok()
                    }
                    None => None,
                },
            })
        })
    })
}

#[cfg(feature = "screenshot")]
fn base64_png(bytes: &[u8]) -> String {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    STANDARD.encode(bytes)
}

/// /video: render the page's registered timelines (window.__timelines —
/// GSAP-style objects with `duration()` + `pause(t)`) to an MP4.
///
/// Unlike /screenshot, which extracts outerHTML and renders offline, this
/// needs the LIVE page: the timelines live in the page's own V8 isolate, so
/// the seek loop (pause(t) → viewport band paint → ffmpeg stdin) runs while
/// the browser is still up. Requires ffmpeg on PATH. See src/video.rs for
/// the protocol.
#[cfg(all(feature = "screenshot", feature = "authoring"))]
pub fn do_video(req: crate::VideoRequest) -> Result<crate::VideoResponse> {
    run_on_local_runtime(move |_rt| {
        Box::pin(async move {
            // Literal-HTML mode (the deterministic media pipeline): bytes ride
            // the request, nothing crosses the wire — same data:-URL load
            // path /screenshot's html mode uses.
            let html_mode = req.html.as_deref().is_some_and(|h| !h.trim().is_empty());
            let target = if html_mode {
                use base64::Engine;
                format!(
                    "data:text/html;charset=utf-8;base64,{}",
                    base64::engine::general_purpose::STANDARD
                        .encode(req.html.as_deref().unwrap_or(""))
                )
            } else {
                req.url.clone()
            };
            if !html_mode {
                crate::rate::check_domain(&req.url).map_err(anyhow::Error::msg)?;
            }
            let browser = super::browser::build_browser_with_jar(
                req.use_proxy,
                &target,
                req.tls_fingerprint.as_deref(),
                html_mode || req.cookies.is_empty(),
            )?;
            if !html_mode {
                inject_cookies(&browser, &req.cookies, &req.url);
            }
            let mut page = browser.new_page().await?;
            page.inner
                .set_layout_policy(diting::diting_browser::LayoutPolicy::OnDemand);
            // Pin the viewport so JS-time layout (media queries) and the band
            // paint below agree on the requested size.
            page.set_viewport_override(req.width as f32, req.height as f32, false, None);
            page.goto(&target).await?;

            let opts = crate::authoring::video::TimelineVideoOptions {
                fps: req.fps,
                viewport: (req.width as f32, req.height as f32),
                hold_tail_secs: req.hold_tail_secs,
                max_duration_secs: req.max_duration_secs,
                wait_timelines: std::time::Duration::from_millis(req.wait_timelines_ms),
                audio: req.audio.map(|a| crate::authoring::video::AudioTrack {
                    url: a.url,
                    volume: a.volume,
                    fade_out_secs: a.fade_out_secs,
                    loop_audio: a.loop_audio,
                }),
                narration: req
                    .narration
                    .into_iter()
                    .map(|c| crate::authoring::video::NarrationClip {
                        url: c.url,
                        start_secs: c.start_secs,
                        volume: c.volume,
                    })
                    .collect(),
                subtitles_srt: req.subtitles_srt,
                subtitles_language: req.subtitles_language,
                burn_subtitles: req.burn_subtitles,
            };
            let video =
                crate::authoring::video::render_timeline_video(&mut page.inner, &opts).await?;
            let final_url = page.url();
            let title: Option<String> = {
                let v =
                    page.evaluate_with_timeout("document.title", std::time::Duration::from_secs(5));
                v.as_str()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
            };

            Ok(crate::VideoResponse {
                url: final_url,
                title,
                frames: video.frames,
                timeline_secs: video.timeline_secs,
                duration_secs: video.duration_secs,
                width: video.width,
                height: video.height,
                video_base64: base64_png(&video.mp4),
                has_audio: video.has_audio,
                has_subtitles: video.has_subtitles,
                burned_subtitles: video.burned_subtitles,
                format: "mp4".to_string(),
            })
        })
    })
}

/// /pdf: cut the page into a set of pages and package as PDF (default),
/// per-page PNGs, image-based PPTX/DOCX, or native (editable) PPTX — the
/// logical page-slicing layer (print pagination at block boundaries, or one
/// page per `selector` match in slides mode). Same live-page shape as
/// /video: the geometry comes from the live tree's layout, so the whole run
/// happens while the browser is up. See src/pages.rs, src/ooxml.rs, and
/// src/pptx_native.rs.
#[cfg(all(feature = "screenshot", feature = "authoring"))]
pub fn do_pdf(req: crate::PdfRequest) -> Result<crate::PdfResponse> {
    run_on_local_runtime(move |rt| {
        Box::pin(async move {
            crate::rate::check_domain(&req.url).map_err(anyhow::Error::msg)?;
            let page_px = u64::from(req.width).saturating_mul(u64::from(req.height));
            if page_px == 0 || page_px > crate::authoring::pages::MAX_PAGE_PIXELS {
                anyhow::bail!(
                    "requested page area {}x{} ({} px) exceeds max {} px",
                    req.width,
                    req.height,
                    page_px,
                    crate::authoring::pages::MAX_PAGE_PIXELS
                );
            }
            let browser = super::browser::build_browser_with_jar(
                req.use_proxy,
                &req.url,
                req.tls_fingerprint.as_deref(),
                req.cookies.is_empty(),
            )?;
            inject_cookies(&browser, &req.cookies, &req.url);
            let mut page = browser.new_page().await?;
            page.inner
                .set_layout_policy(diting::diting_browser::LayoutPolicy::OnDemand);
            // Pin the viewport so JS-time layout and the band paints agree
            // on the requested page width.
            page.set_viewport_override(req.width as f32, req.height as f32, false, None);
            // Print-media export semantics (what Chrome's save-as-PDF runs
            // under): decks that park their page-per-slide layout in an
            // `@media print` block un-stack here — the flex-row +
            // translateX carousel renders one slide per page instead of the
            // overflow-clipped screen frame. No-op for pages without a
            // print block. Realm replay carries it past the navigation.
            page.inner
                .set_emulated_media(None, Some(Some("print".into())));
            page.goto(&req.url).await?;

            // Native PPTX branches BEFORE the page-set render: its walker
            // collects element rects itself — painting page bands first
            // would be wasted work. Slides semantics only (one slide per
            // selector match), so a missing selector is an explicit error.
            if req.format.eq_ignore_ascii_case("pptx-native") {
                let selector = req.selector.clone().ok_or_else(|| {
                    anyhow::anyhow!("format=pptx-native requires `selector` (one slide per match)")
                })?;
                let (bytes, slides) = crate::authoring::pptx_native::pptx_native_deck(
                    &mut page.inner,
                    &selector,
                    req.max_pages,
                )
                .await?;
                return Ok(crate::PdfResponse {
                    url: page.url(),
                    title: {
                        let v = page.evaluate_with_timeout(
                            "document.title",
                            std::time::Duration::from_secs(5),
                        );
                        v.as_str()
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty())
                    },
                    pages: slides,
                    width: req.width,
                    height: req.height,
                    pdf_base64: None,
                    pages_base64: Vec::new(),
                    pptx_base64: Some(base64_png(&bytes)),
                    docx_base64: None,
                    format: "pptx-native".to_string(),
                });
            }

            let mode = match req.selector.as_deref() {
                Some(sel) => crate::authoring::pages::PageMode::Slides(sel.to_string()),
                None => crate::authoring::pages::PageMode::Print,
            };
            // Only the PDF path consumes the vector text layer — collecting
            // it strips vectorizable text from the band raster, so the
            // raster-only formats must not turn it on.
            let format = if req.format.eq_ignore_ascii_case("png") {
                "png"
            } else if req.format.eq_ignore_ascii_case("pptx") {
                "pptx"
            } else if req.format.eq_ignore_ascii_case("docx") {
                "docx"
            } else {
                "pdf"
            };
            let opts = crate::authoring::pages::PagePumpOptions {
                mode,
                page_size: (req.width as f32, req.height as f32),
                max_pages: req.max_pages,
                collect_text: format == "pdf",
            };
            // Pipeline the JPEG branch: each band hands its rgba to a
            // blocking-pool encoder the moment it paints, while the V8
            // thread starts the next band — render and encode overlap
            // instead of running back to back. Handles collect at the end
            // (join order = page order). PNG keeps the simple post pass.
            // The hook and the post-join both live in this async block —
            // a plain Rc<RefCell<Vec>> avoids Send bounds a raw pointer or
            // Arc<Mutex> would force (spawn_blocking gets only the rgba).
            type BandJob = tokio::task::JoinHandle<Result<(u32, u32, Vec<u8>), String>>;
            #[allow(clippy::rc_buffer)]
            let handles: std::rc::Rc<std::cell::RefCell<Vec<BandJob>>> =
                std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
            let encode_sem = std::sync::Arc::new(tokio::sync::Semaphore::new(8));
            let set = if format != "png" {
                let hh = handles.clone();
                let quality = req.jpeg_quality;
                let sem = encode_sem.clone();
                let rt_handle = rt.handle().clone();
                let mut on_page = move |img: crate::authoring::pages::PageImage| {
                    let (w, h, rgba) = (img.width, img.height, img.rgba);
                    let sem = sem.clone();
                    let hnd = rt_handle.clone();
                    hh.borrow_mut().push(rt_handle.spawn(async move {
                        let _permit = sem.acquire_owned().await.map_err(|e| e.to_string())?;
                        hnd.spawn_blocking(move || {
                            crate::authoring::pages::jpeg_of(w, h, &rgba, quality)
                                .map(|j| (w, h, j))
                        })
                        .await
                        .map_err(|e| format!("encode panicked: {e}"))?
                    }));
                };
                crate::authoring::pages::render_page_set_with(
                    &mut page.inner,
                    &opts,
                    Some(&mut on_page),
                )
                .await?
            } else {
                crate::authoring::pages::render_page_set(&mut page.inner, &opts).await?
            };
            // JoinHandle isn't Clone; take the vec out of the cell instead — the
            // render finished, nobody else holds a borrow.
            let encode_handles = handles.borrow_mut().drain(..).collect::<Vec<_>>();
            tracing::debug!(
                "page set: {} pages, content {}x{}, break origins {:?}",
                set.pages.len(),
                set.content_size.0 as u32,
                set.content_size.1 as u32,
                set.pages
                    .iter()
                    .map(|p| p.origin_y as u32)
                    .collect::<Vec<_>>()
            );
            let final_url = page.url();
            let title: Option<String> = {
                let v =
                    page.evaluate_with_timeout("document.title", std::time::Duration::from_secs(5));
                v.as_str()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
            };

            const MAX_OUTPUT_BYTES: usize = 64 * 1024 * 1024;
            let mut pngs: Vec<String> = Vec::new();
            let mut jpegs: Vec<(u32, u32, Vec<u8>)> = Vec::new();
            let mut total_encoded_bytes: usize = 0;
            if format == "png" {
                for p in &set.pages {
                    let png = crate::authoring::pages::png_of(p.width, p.height, &p.rgba)
                        .map_err(anyhow::Error::msg)?;
                    total_encoded_bytes = total_encoded_bytes.saturating_add(png.len());
                    if total_encoded_bytes > MAX_OUTPUT_BYTES {
                        anyhow::bail!("encoded PNG output exceeded {MAX_OUTPUT_BYTES} byte cap");
                    }
                    pngs.push(base64_png(&png));
                }
            } else {
                for h in encode_handles {
                    let encoded = h
                        .await
                        .map_err(|e| anyhow::anyhow!("encode panicked: {e}"))?
                        .map_err(anyhow::Error::msg)?;
                    total_encoded_bytes = total_encoded_bytes.saturating_add(encoded.2.len());
                    if total_encoded_bytes > MAX_OUTPUT_BYTES {
                        anyhow::bail!("encoded page output exceeded {MAX_OUTPUT_BYTES} byte cap");
                    }
                    jpegs.push(encoded);
                }
            }
            let refs: Vec<(u32, u32, &[u8])> = jpegs
                .iter()
                .map(|(w, h, j)| (*w, *h, j.as_slice()))
                .collect();
            let pdf_refs: Vec<(u32, u32, &[u8], &[diting::diting_layout::paint::PdfOp])> = jpegs
                .iter()
                .zip(set.text_ops.iter())
                .map(|((w, h, j), ops)| (*w, *h, j.as_slice(), ops.as_slice()))
                .collect();
            let checked_b64 = |bytes: Vec<u8>| -> Result<String> {
                if bytes.len() > MAX_OUTPUT_BYTES {
                    anyhow::bail!(
                        "packaged output ({} B) exceeded {MAX_OUTPUT_BYTES} B cap",
                        bytes.len()
                    );
                }
                Ok(base64_png(&bytes))
            };
            let (pdf_base64, pptx_base64, docx_base64) = match format {
                "pptx" => (
                    None,
                    Some(checked_b64(crate::authoring::ooxml::pptx_of_pages(&refs))?),
                    None,
                ),
                "docx" => (
                    None,
                    None,
                    Some(checked_b64(crate::authoring::ooxml::docx_of_pages(&refs))?),
                ),
                "pdf" => (
                    Some(checked_b64(crate::authoring::pages::pdf_of_pages(
                        &pdf_refs,
                    ))?),
                    None,
                    None,
                ),
                _ => (None, None, None),
            };

            Ok(crate::PdfResponse {
                url: final_url,
                title,
                pages: set.pages.len(),
                width: req.width,
                height: req.height,
                pdf_base64,
                pages_base64: pngs,
                pptx_base64,
                docx_base64,
                format: format.to_string(),
            })
        })
    })
}
