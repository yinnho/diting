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
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    serde_json::json!({
        "url": url,
        "width": width,
        "height": height,
        "image_base64": STANDARD.encode(png),
        "format": "png",
    })
    .to_string()
}

/// Demand paint-triggered CSS `background-image: url(...)` resources through the
/// page's JS realm so active Service Worker `FetchEvent` interception, CDP
/// `Fetch.enable` (`Request` and `Response` stages), `Network.setExtraHTTPHeaders`,
/// `Network.setBlockedURLs`, offline mode, and `Network.getResponseBody` all apply
/// identically to other subresource loads.
async fn load_demanded_css_background_images(page: &mut Page) -> (bool, Option<String>) {
    if !page.inner.has_js() {
        return (false, None);
    }
    const BG_LOAD_JS: &str = r#"(async () => {
  if (typeof document === 'undefined' || !document) return { loaded: [], rootBgUrl: null };
  const bgUrls = [];
  const seenBg = globalThis.__diting_css_bg_seen || (globalThis.__diting_css_bg_seen = new Set());
  const urlRe = /url\(\s*(?:"([^"]+)"|'([^']+)'|([^)"'\s]+))\s*\)/gi;
  const base = document.baseURI || (typeof location !== 'undefined' && location.href) || 'about:blank';
  let rootBgUrl = null;
  const extractFirstUrl = (bg) => {
    if (!bg || bg === 'none' || bg.indexOf('url(') === -1) return null;
    urlRe.lastIndex = 0;
    const m = urlRe.exec(bg);
    if (!m) return null;
    const raw = m[1] || m[2] || m[3] || '';
    if (!raw || raw.startsWith('data:') || raw.startsWith('blob:')) return null;
    try {
      const abs = new URL(raw, base).href;
      return (abs.startsWith('http://') || abs.startsWith('https://')) ? abs : null;
    } catch (_) { return null; }
  };
  if (document.documentElement) {
    rootBgUrl = extractFirstUrl(getComputedStyle(document.documentElement)?.backgroundImage);
  }
  if (!rootBgUrl && document.body) {
    rootBgUrl = extractFirstUrl(getComputedStyle(document.body)?.backgroundImage);
  }
  const MAX_BG_URLS = 32;
  const MAX_BG_BYTES = 2 * 1024 * 1024;
  const els = document.querySelectorAll('*');
  for (let i = 0; i < els.length && bgUrls.length < MAX_BG_URLS; i++) {
    const cs = getComputedStyle(els[i]);
    if (!cs) continue;
    const bg = cs.backgroundImage;
    if (bg && bg !== 'none' && bg.indexOf('url(') !== -1) {
      urlRe.lastIndex = 0;
      let m;
      while ((m = urlRe.exec(bg)) !== null && bgUrls.length < MAX_BG_URLS) {
        const raw = m[1] || m[2] || m[3] || '';
        if (!raw || raw.startsWith('data:') || raw.startsWith('blob:')) continue;
        try {
          const abs = new URL(raw, base).href;
          if ((abs.startsWith('http://') || abs.startsWith('https://')) && !seenBg.has(abs)) {
            seenBg.add(abs);
            bgUrls.push(abs);
          }
        } catch (_) {}
      }
    }
  }
  if (bgUrls.length === 0) return { loaded: [], rootBgUrl };
  const toBase64 = (buf) => {
    const bytes = new Uint8Array(buf);
    let bin = '';
    const chunk = 0x8000;
    for (let i = 0; i < bytes.length; i += chunk) {
      bin += String.fromCharCode.apply(null, bytes.subarray(i, i + chunk));
    }
    return btoa(bin);
  };
  const origin = (typeof location !== 'undefined' && location.origin && location.origin !== 'null') ? location.origin : '';
  const loaded = [];
  await Promise.all(bgUrls.map(async (abs) => {
    let swHandled = false;
    if (typeof fetch === 'function') {
      try {
        const swResp = await fetch(abs, { __diting_sw_only: true, mode: 'no-cors', credentials: 'same-origin' });
        if (swResp !== null && swResp !== undefined) {
          swHandled = true;
          const ab = await swResp.arrayBuffer();
          if (ab.byteLength > MAX_BG_BYTES) return;
          const swB64 = toBase64(ab);
          const swHdrs = {};
          if (swResp.headers && typeof swResp.headers.forEach === 'function') {
            swResp.headers.forEach((v, k) => { swHdrs[k] = v; });
          }
          if (typeof _OPS !== 'undefined' && _OPS && typeof _OPS.op_fetch_url === 'function') {
            await _OPS.op_fetch_url(
              abs,
              '__DITING_SW_RECORD',
              JSON.stringify({ __diting_resource_type: 'Image', __diting_sw_status: swResp.status || 200, __diting_sw_headers: swHdrs }),
              swB64,
              origin,
              'no-cors',
              'same-origin',
              '\0about:client'
            );
          }
          if (swResp.status === 200 && swB64) {
            loaded.push({ url: abs, b64: swB64 });
          }
        }
      } catch (_) {
        swHandled = true;
        if (typeof _OPS !== 'undefined' && _OPS && typeof _OPS.op_fetch_url === 'function') {
          await _OPS.op_fetch_url(
            abs,
            '__DITING_SW_FAIL',
            '{"__diting_resource_type":"Image"}',
            '',
            origin,
            'no-cors',
            'same-origin',
            '\0about:client'
          );
        }
      }
    }
    if (!swHandled && typeof _OPS !== 'undefined' && _OPS && typeof _OPS.op_fetch_url === 'function') {
      try {
        const rawRes = await _OPS.op_fetch_url(
          abs,
          'GET',
          '{"__diting_resource_type":"Image","Sec-Fetch-Dest":"image"}',
          '',
          origin,
          'no-cors',
          'same-origin',
          '\0about:client'
        );
        const parsed = typeof rawRes === 'string' ? JSON.parse(rawRes) : rawRes;
        if (parsed && parsed.status === 200 && typeof parsed.bodyBase64 === 'string' && parsed.bodyBase64.length > 0 && parsed.bodyBase64.length <= 2800000) {
          loaded.push({ url: abs, b64: parsed.bodyBase64 });
        }
      } catch (_) {}
    }
  }));
  return { loaded, rootBgUrl };
})()"#;
    let info = page.inner.evaluate_remote(BG_LOAD_JS, true, true).await;
    let mut loaded_any = false;
    let mut root_bg_url = None;
    if let Some(obj) = info.value.as_ref().and_then(|v| v.as_object()) {
        root_bg_url = obj
            .get("rootBgUrl")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        if let Some(items) = obj.get("loaded").and_then(|v| v.as_array()) {
            use base64::{engine::general_purpose::STANDARD, Engine as _};
            const MAX_BG_ITEMS: usize = 32;
            const MAX_BG_IMAGE_BYTES: usize = 2 * 1024 * 1024;
            const MAX_BG_B64_BYTES: usize = (MAX_BG_IMAGE_BYTES / 3 + 2) * 4;
            for item in items.iter().take(MAX_BG_ITEMS) {
                let Some(u) = item.get("url").and_then(|v| v.as_str()) else {
                    continue;
                };
                let Some(b64) = item.get("b64").and_then(|v| v.as_str()) else {
                    continue;
                };
                if b64.len() > MAX_BG_B64_BYTES {
                    continue;
                }
                if let Ok(bytes) = STANDARD.decode(b64) {
                    if !bytes.is_empty() && bytes.len() <= MAX_BG_IMAGE_BYTES {
                        page.inner.store_band_image(u.to_string(), bytes);
                        loaded_any = true;
                    }
                }
            }
        }
    }
    (loaded_any, root_bg_url)
}

fn composite_root_bg_image(
    page: &Page,
    root_bg_url: Option<&str>,
    width: u32,
    height: u32,
    rgba: &mut [u8],
) {
    let Some(url) = root_bg_url else {
        return;
    };
    let Some(bytes) = page
        .inner
        .js
        .as_ref()
        .and_then(|js| js.get_image_bytes(url))
    else {
        return;
    };
    let Some(decoded) = diting::diting_layout::image::decode_bytes(&bytes) else {
        return;
    };
    let (iw, ih) = (decoded.width as usize, decoded.height as usize);
    if iw == 0 || ih == 0 || decoded.rgba.len() < iw * ih * 4 {
        return;
    }
    let (w, h) = (width as usize, height as usize);
    for y in 0..h {
        let sy = y % ih;
        for x in 0..w {
            let dst_idx = (y * w + x) * 4;
            if dst_idx + 3 >= rgba.len() {
                continue;
            }
            // Only paint canvas-white background pixels so foreground text/boxes remain crisp.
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

/// The no-argument default is the hosted live page's frame poll: it paints
/// the LIVE tree's viewport band. The serialized re-parse below drops
/// everything Chrome's outerHTML drops — dirty form values first of all:
/// the live page exists to watch the agent type, and typed text lives in
/// NodeData::Element::live_value, which a re-parse of page.content()
/// cannot see. Any explicit size/full_page/selector request keeps the
/// re-parse path unchanged.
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

    // Default path: the live band, with the CDP screencast pump's damage
    // signature (realm gen, dom epoch, layout rev, scroll, viewport) plus
    // the requested dpr checked FIRST (#189). A poll on a static page —
    // browser86's display path, the hosted live view — used to pay a full
    // band re-raster + PNG encode every call (4-13s on a settled baidu);
    // an unchanged signature now returns the cached PNG at base64 cost.
    // Viewport and scroll come from the engine-side mirrors the screencast
    // path uses, so HTTP frames and screencast frames key identically (and
    // the poll no longer needs the four JS evaluates to size itself).
    if !full_page && selector.is_none() && width.is_none() && height.is_none() {
        // Demand paint-triggered CSS `@font-face` and `background-image`
        // resources so intercepted / SW loads settle and update layout/bitmaps
        // before the band signature and raster run.
        let (loaded_bg, root_bg_url) = load_demanded_css_background_images(page).await;
        if loaded_bg {
            page.band_frame_cache = None;
        }
        page.inner.load_demanded_css_resources().await;
        // Canvas pixels live in the JS realm (#210): push any drawn canvases
        // into the layout bitmap table before the signature is read — a
        // changed buffer moves layout_rev, which is exactly what the band
        // cache below keys on.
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
        if let Some(hit) = page.band_frame_cache.as_ref() {
            if hit.sig == sig {
                return Ok(cached_frame_json(&url, hit.width, hit.height, &hit.png));
            }
        }
        let vp = (vw.max(1.0), vh.max(1.0));
        let grab = |scale: f32| {
            if (scale - 1.0).abs() < f32::EPSILON {
                page.inner.viewport_band_frame(sx, sy, vp)
            } else {
                page.inner.viewport_band_frame_dpr(sx, sy, vp, scale)
            }
        };
        if let Some((frame, missing)) = grab(scale) {
            // Lazily fetch the images the band found missing and repaint
            // once — a frame with placeholders beats a stall (same deal as
            // the video pump).
            let mut frame = if missing.is_empty() {
                frame
            } else {
                page.inner.fetch_band_images(missing).await;
                grab(scale).map(|(f, _)| f).unwrap_or(frame)
            };
            composite_root_bg_image(
                page,
                root_bg_url.as_deref(),
                frame.width,
                frame.height,
                &mut frame.rgba,
            );
            if let Ok(png) = diting::diting_layout::image::encode_png_rgba(
                frame.width.max(1),
                frame.height.max(1),
                &frame.rgba,
            ) {
                page.band_frame_cache = Some(BandFrameCache {
                    sig,
                    width: frame.width,
                    height: frame.height,
                    png: png.clone(),
                });
                return Ok(cached_frame_json(&url, frame.width, frame.height, &png));
            }
        }
        // No live band (pre-navigation) or encode failure: fall through to
        // the re-parse path below.
    }

    let vw = page.evaluate_with_timeout("innerWidth", crate::page::INTERACTION_EVAL_TIMEOUT);
    let vh = page.evaluate_with_timeout("innerHeight", crate::page::INTERACTION_EVAL_TIMEOUT);
    let w = width
        .unwrap_or_else(|| vw.as_f64().unwrap_or(1280.0) as u32)
        .clamp(1, 16384);
    let h = height
        .unwrap_or_else(|| vh.as_f64().unwrap_or(800.0) as u32)
        .clamp(1, 16384);

    let html = page.content();
    // Canvas pixels live only in the JS realm; the re-parse below builds a
    // fresh tree with no realm at all, so carry them across by document
    // order (#210).
    page.inner.sync_canvas_bitmaps();
    let canvases = page.inner.canvas_bitmaps_in_order();
    let resources = crate::screenshot::prefetch_render_resources(page, &url, &html, w as f32).await;
    crate::screenshot::render_html_to_png_diting(
        &html,
        &url,
        w,
        h,
        scale,
        full_page,
        selector,
        selector_all,
        &canvases,
        Some(&resources),
    )
    .map_err(|e| format!("screenshot failed: {e}"))
    .map(|rendered| {
        use base64::{engine::general_purpose::STANDARD, Engine as _};
        serde_json::json!({
            "url": url,
            "width": rendered.pixel_width,
            "height": rendered.pixel_height,
            "image_base64": STANDARD.encode(&rendered.png),
            "format": "png",
        })
        .to_string()
    })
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
}
