//! The session Screenshot command's body. Split from the manager loop —
//! ARCHITECTURE.md §6 P2 god-file ratchet (#86). Closes over only the
//! page and its six request parameters.
use crate::page::{BandFrameCache, Page};

/// #185: clamp a requested device-pixel ratio. 1.0..=3.0 covers every
/// shipping display (1x desktop, 1.5/2x laptop, 3x phone); outside that or
/// non-finite falls back to 1× rather than allocating a 10× bitmap.
pub(crate) fn resolve_dpr(dpr: Option<f32>) -> f32 {
    dpr.filter(|d| d.is_finite())
        .map(|d| d.clamp(1.0, 3.0))
        .unwrap_or(1.0)
}

/// A cached band frame as the HTTP JSON response — shared by the poll
/// cache-hit path and the mid-navigation serve (#193), so both faces
/// return byte-identical shapes.
pub(crate) fn cached_frame_json(url: &str, width: u32, height: u32, png: &[u8]) -> String {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    serde_json::json!({
        "url": url,
        "width": width,
        "height": height,
        "image_base64": STANDARD.encode(png),
        "format": "png",
    })
    .to_string()
}

/// Capture the session's live page via the single `Page::capture_rgba`
/// pipeline (preserving dirty form values, Shadow DOM, dynamic stylesheets,
/// and canvas bitmaps across viewport, explicit-size, full-page, and selector
/// modes). Default-shape viewport polls check the damage-signature PNG cache
/// first so static polling pays zero re-rasterization.
#[allow(clippy::too_many_arguments)]
pub(super) async fn screenshot(
    page: &mut Page,
    width: Option<u32>,
    height: Option<u32>,
    full_page: bool,
    selector: Option<&str>,
    selector_all: bool,
    dpr: Option<f32>,
) -> Result<String, String> {
    let url = page.url();
    let scale = resolve_dpr(dpr);
    let default_viewport = !full_page && selector.is_none() && width.is_none() && height.is_none();

    if default_viewport {
        let (loaded_bg, _) = page.inner.load_demanded_css_background_images().await;
        if loaded_bg {
            page.band_frame_cache = None;
        }
        page.inner.load_demanded_css_resources().await;
        page.inner.sync_canvas_bitmaps();
        let (sx, sy) = page.inner.scroll_offset();
        let (vw, vh) = page.inner.effective_viewport();
        let sig = (
            page.inner.realm_gen(),
            page.inner.dom_epoch(),
            page.inner.layout_rev(),
            page.inner.scroll_gen(),
            sx,
            sy,
            vw,
            vh,
            scale,
        );
        let has_iframes = !page.inner.collect_visible_iframes(false).is_empty();
        if !has_iframes
            && let Some(hit) = page.band_frame_cache.as_ref()
            && hit.sig == sig
        {
            return Ok(cached_frame_json(&url, hit.width, hit.height, &hit.png));
        }
        let frame = page
            .inner
            .capture_rgba(diting::diting_browser::CaptureRgbaRequest {
                width: None,
                height: None,
                full_page: false,
                selector: None,
                selector_all: false,
                scale,
                clip: None,
            })
            .await
            .map_err(|e| format!("screenshot failed: {e}"))?;
        let png = diting::diting_layout::image::encode_png_rgba(
            frame.width.max(1),
            frame.height.max(1),
            &frame.rgba,
        )
        .map_err(|e| format!("screenshot png encode failed: {e}"))?;
        page.band_frame_cache = Some(BandFrameCache {
            sig,
            width: frame.width,
            height: frame.height,
            png: png.clone(),
        });
        return Ok(cached_frame_json(&url, frame.width, frame.height, &png));
    }

    let frame = page
        .inner
        .capture_rgba(diting::diting_browser::CaptureRgbaRequest {
            width,
            height,
            full_page,
            selector,
            selector_all,
            scale,
            clip: None,
        })
        .await
        .map_err(|e| format!("screenshot failed: {e}"))?;
    let png = diting::diting_layout::image::encode_png_rgba(
        frame.width.max(1),
        frame.height.max(1),
        &frame.rgba,
    )
    .map_err(|e| format!("screenshot png encode failed: {e}"))?;
    Ok(cached_frame_json(&url, frame.width, frame.height, &png))
}

#[cfg(test)]
mod tests {
    use super::screenshot;
    use crate::page::Page;
    use diting::diting_browser::lifecycle::WaitUntil;
    use diting::diting_browser::{BrowserContext, Page as EnginePage};
    use std::net::TcpListener;
    use std::sync::Arc;

    // Two structurally identical static documents that differ only in
    // paint color — the exact shape under which per-realm (epoch, rev)
    // collide across a navigation (#189).
    const PAGE_A: &str = "<html><body style=\"margin:0\"><div style=\"width:200px;height:200px;background:#ff0000\"></div></body></html>";
    const PAGE_B: &str = "<html><body style=\"margin:0\"><div style=\"width:200px;height:200px;background:#0000ff\"></div></body></html>";

    fn spawn_two_page_server(a: &'static str, b: &'static str) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let mut buf = [0u8; 1024];
                let _ = std::io::Read::read(&mut stream, &mut buf);
                let req = String::from_utf8_lossy(&buf);
                let body = if req.contains("GET /b.html") { b } else { a };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = std::io::Write::write_all(&mut stream, resp.as_bytes());
            }
        });
        port
    }

    fn test_page() -> Page {
        let context = Arc::new(BrowserContext::with_storage_and_network(
            "shot-test".into(),
            None,
            false,
            None,
            None,
            true, // allow_private_network: the fixture server is 127.0.0.1
            None,
        ));
        let mut inner = EnginePage::new("shot-page".into(), context.clone());
        inner.set_layout_policy(diting::diting_browser::LayoutPolicy::OnDemand);
        Page::new(inner, context)
    }

    fn dims(resp: &str) -> (u64, u64) {
        let v: serde_json::Value = serde_json::from_str(resp).unwrap();
        (v["width"].as_u64().unwrap(), v["height"].as_u64().unwrap())
    }

    /// Compare the pixel payload only — the `url` field differs across
    /// navigations, which would mask a stale-cache hit.
    fn pixels(resp: &str) -> String {
        serde_json::from_str::<serde_json::Value>(resp).unwrap()["image_base64"]
            .as_str()
            .unwrap()
            .to_string()
    }

    #[tokio::test(flavor = "current_thread")]
    async fn static_page_second_poll_hits_cache() {
        let port = spawn_two_page_server(PAGE_A, PAGE_B);
        let mut page = test_page();
        page.inner
            .navigate_with_wait(&format!("http://127.0.0.1:{port}/a.html"), WaitUntil::Load)
            .await
            .expect("navigate fixture");
        page.inner.settle_until_idle(2000).await;

        let first = screenshot(&mut page, None, None, false, None, false, None)
            .await
            .expect("first frame");
        let paints = page.inner.band_paint_count();
        let (w1, h1) = dims(&first);

        let second = screenshot(&mut page, None, None, false, None, false, None)
            .await
            .expect("second frame");
        assert_eq!(
            pixels(&second),
            pixels(&first),
            "static page: second poll returns the cached frame"
        );
        assert_eq!(
            page.inner.band_paint_count(),
            paints,
            "cached poll must not re-raster"
        );

        // A different dpr is a different cache key — never served the 1x
        // bitmap (#185 interplay).
        let hidp = screenshot(&mut page, None, None, false, None, false, Some(2.0))
            .await
            .expect("dpr=2 frame");
        let (w2, h2) = dims(&hidp);
        assert_eq!(
            (w2, h2),
            (w1 * 2, h1 * 2),
            "dpr=2 rasterizes at device resolution"
        );

        // Damage: a style mutation must invalidate the cache.
        page.inner
            .evaluate("document.querySelector('div').style.background = '#00ff00'");
        let third = screenshot(&mut page, None, None, false, None, false, None)
            .await
            .expect("third frame");
        assert_ne!(third, first, "a style mutation must re-raster");
        assert!(page.inner.band_paint_count() > paints);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn navigation_between_static_pages_invalidates_cache() {
        let port = spawn_two_page_server(PAGE_A, PAGE_B);
        let mut page = test_page();
        page.inner
            .navigate_with_wait(&format!("http://127.0.0.1:{port}/a.html"), WaitUntil::Load)
            .await
            .expect("navigate a");
        page.inner.settle_until_idle(2000).await;
        let a = screenshot(&mut page, None, None, false, None, false, None)
            .await
            .expect("frame a");

        // Structurally identical document: same epoch, same layout rev,
        // same scroll, same viewport — only the realm generation differs.
        page.inner
            .navigate_with_wait(&format!("http://127.0.0.1:{port}/b.html"), WaitUntil::Load)
            .await
            .expect("navigate b");
        page.inner.settle_until_idle(2000).await;
        let b = screenshot(&mut page, None, None, false, None, false, None)
            .await
            .expect("frame b");
        assert_ne!(
            pixels(&b),
            pixels(&a),
            "two static pages collide on (epoch, rev, scroll, viewport); realm gen must break the tie"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn screenshot_css_demand_scan_skips_v8_get_computed_style_loop() {
        let port = spawn_two_page_server(PAGE_A, PAGE_B);
        let mut page = test_page();
        page.inner
            .navigate_with_wait(&format!("http://127.0.0.1:{port}/a.html"), WaitUntil::Load)
            .await
            .expect("navigate a");
        page.inner.settle_until_idle(2000).await;
        // Poison V8 `window.getComputedStyle` and `document.querySelectorAll`:
        // screenshot CSS demand loading must read computed styles directly in
        // Rust via `with_computed_styles_map` without invoking JS FFI loops.
        page.inner.evaluate(
            "window.__gcsCalls = 0; \
             const orig = window.getComputedStyle; \
             window.getComputedStyle = function() { window.__gcsCalls++; return orig.apply(this, arguments); };",
        );
        let first = screenshot(&mut page, None, None, false, None, false, None)
            .await
            .expect("first screenshot");
        let second = screenshot(&mut page, None, None, false, None, false, None)
            .await
            .expect("second screenshot");
        assert_eq!(first, second);
        assert_eq!(
            page.inner.evaluate("window.__gcsCalls"),
            serde_json::json!(0.0),
            "screenshot CSS demand loading must not call V8 getComputedStyle per element"
        );
    }
}
