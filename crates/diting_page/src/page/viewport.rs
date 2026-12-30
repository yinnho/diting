//! Viewport overrides, emulated media, and the viewport band-capture family
//! (frame pump + CSS-time control). Split from page/mod.rs (ARCHITECTURE.md
//! P2 batch 3); behavior unchanged.

use super::Page;

/// The panel CDP's `setDeviceMetricsOverride` puts the page on: what
/// `screen.width/height/availWidth/availHeight` and `screen.orientation`
/// answer. Each call replaces the whole panel, and a part left out is back
/// on the persona's — so the two are remembered apart.
#[derive(Clone, Debug, PartialEq)]
pub struct ScreenOverride {
    /// `screenWidth`/`screenHeight`. Under mobile emulation Chrome sizes
    /// the panel from the viewport when they are left out, so the caller
    /// sends the viewport for that.
    pub panel: Option<(f32, f32)>,
    /// `screenOrientation`: a `"portrait-primary"`-style kind and its angle.
    pub orientation: Option<(String, i64)>,
}

/// Request parameters for [`Page::capture_rgba`], the single-source live RGBA
/// screenshot capture entrypoint.
#[cfg(feature = "screenshot")]
#[derive(Debug, Clone, Copy)]
pub struct CaptureRgbaRequest<'a> {
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub full_page: bool,
    pub selector: Option<&'a str>,
    pub selector_all: bool,
    pub scale: f32,
    pub clip: Option<(f32, f32, f32, f32)>,
}

/// Emulated media environment from CDP `Emulation.setEmulatedMedia`
/// (Playwright's `page.emulateMedia`). `features` holds `prefers-*`
/// (name, value) pairs; `media` is the emulated media type, `Some(None)`
/// meaning an explicit clear back to `screen` (Chrome's `""`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EmulatedMedia {
    pub features: Vec<(String, String)>,
    pub media: Option<Option<String>>,
}

impl Page {
    /// Pin the session's viewport: scripts see innerWidth/innerHeight/
    /// visualViewport move, matchMedia answers coarse-pointer/hover-none
    /// when `mobile`, and the layout ICB (element rects, @media cascade)
    /// follows via the same set_viewport op the persona publishes through.
    pub fn set_viewport_override(&mut self, w: f32, h: f32, mobile: bool, dpr: Option<f64>) {
        self.viewport_override = Some((w, h, mobile));
        self.dpr_override = dpr.filter(|d| *d > 0.0);
        self.apply_viewport_override();
    }

    /// The pinned viewport, if any — read back by session_clone so the
    /// derived session reproduces the same device emulation.
    pub fn viewport_override(&self) -> Option<(f32, f32, bool)> {
        self.viewport_override
    }

    /// Stage CDP `Emulation.setScrollbarsHidden` for the next navigation
    /// commit (matching Chromium's deferred activation semantics).
    pub fn set_scrollbars_hidden(&mut self, hidden: bool) {
        self.emulated_scrollbars_hidden = hidden;
    }

    /// Snapshot the current emulated media override so scoped renders
    /// (`Page.printToPDF`) can restore it verbatim afterward.
    pub fn emulated_media(&self) -> Option<EmulatedMedia> {
        self.emulated_media.clone()
    }

    /// Restore a previously snapshotted emulated media state.
    pub fn restore_emulated_media(&mut self, prev: Option<EmulatedMedia>) {
        self.emulated_media = prev;
        if self.emulated_media.is_some() {
            self.apply_emulated_media();
        } else if let Some(js) = &mut self.js {
            js.set_media_features("[]", "screen");
        }
    }

    /// Snapshot the current screen override so scoped viewport pins can restore it.
    pub fn screen_override(&self) -> Option<ScreenOverride> {
        self.screen_override.clone()
    }

    /// Restore a previously snapshotted viewport/DPR/screen override tuple.
    pub fn restore_viewport_state(
        &mut self,
        vp: Option<(f32, f32, bool)>,
        dpr: Option<f64>,
        screen: Option<ScreenOverride>,
    ) {
        self.viewport_override = vp;
        self.dpr_override = dpr;
        self.screen_override = screen;
        if self.viewport_override.is_some() {
            self.apply_viewport_override();
        } else if let Some(js) = &mut self.js {
            js.clear_viewport_emulation();
            if self.screen_override.is_some() {
                self.apply_screen_override();
            }
        }
    }

    /// Set the emulated media environment (CDP `Emulation.setEmulatedMedia`).
    /// Each `None` keeps that param unchanged; a present list replaces the
    /// whole feature set (an empty one clears it), and `Some(None)` clears
    /// the media type back to `screen`.
    pub fn set_emulated_media(
        &mut self,
        features: Option<Vec<(String, String)>>,
        media: Option<Option<String>>,
    ) {
        let cur = self.emulated_media.take().unwrap_or(EmulatedMedia {
            features: Vec::new(),
            media: None,
        });
        self.emulated_media = Some(EmulatedMedia {
            features: features.unwrap_or(cur.features),
            media: match media {
                Some(m) => Some(m),
                None => cur.media,
            },
        });
        self.apply_emulated_media();
    }

    /// Pin CDP `Emulation.setTouchEmulationEnabled` (#151): `enabled` swaps
    /// the interaction-media answers (pointer:coarse / hover:none) and
    /// reports `navigator.maxTouchPoints = points` — WITHOUT touching the
    /// viewport, which is `setDeviceMetricsOverride`'s knob (Chrome's
    /// touch emulation is orthogonal to device metrics). Disabling restores
    /// the device class's own touch story (0 desktop, 5 under a mobile
    /// viewport pin).
    pub fn set_touch_emulation(&mut self, enabled: bool, points: u32) {
        self.touch_override = enabled.then_some(points.max(1));
        // Live change both ways: disabling has to actively restore the
        // realm's answers (apply_* below is a no-op when the pin is None).
        if let Some(js) = &mut self.js {
            js.set_touch_emulation(enabled, points.max(1));
        }
    }

    /// Replay the touch pin into the current realm (realm-rebuild path).
    /// No-op when none is set, so navigation on a default session costs
    /// one branch.
    pub(super) fn apply_touch_override(&mut self) {
        let Some(points) = self.touch_override else {
            return;
        };
        if let Some(js) = &mut self.js {
            js.set_touch_emulation(true, points);
        }
    }

    /// Pin `Emulation.setTimezoneOverride`. `None` clears back to the
    /// language-derived zone. Replay happens from `init_js` because every
    /// navigation rebuilds the realm.
    pub fn set_timezone_override(&mut self, tz: Option<String>) {
        self.timezone_override = tz.filter(|tz| !tz.is_empty());
        self.apply_timezone_override();
    }

    /// True when ICU accepts `tz` as a time zone id. The check runs in the
    /// page so it sees the same `Intl` the override will use.
    pub fn timezone_id_supported(&mut self, tz: &str) -> bool {
        if tz.is_empty()
            || tz.len() > 80
            || !tz
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '+' | '-' | '/'))
        {
            return false;
        }
        let Some(js) = &mut self.js else {
            return false;
        };
        js.timezone_id_supported(tz)
    }

    pub(super) fn apply_timezone_override(&mut self) {
        let tz = self.timezone_override.clone();
        if let Some(js) = &mut self.js {
            js.set_timezone(tz.as_deref());
        }
    }

    /// Pin or clear the native `navigator.geolocation` override for this page.
    /// Replay happens in `init_js` so the override persists across navigations.
    pub fn set_geolocation_override(&mut self, geo: Option<(f64, f64, f64)>) {
        self.geolocation_override = geo;
        self.apply_geolocation_override();
    }

    pub(super) fn apply_geolocation_override(&mut self) {
        let geo = self.geolocation_override;
        if let Some(js) = &mut self.js {
            js.set_geolocation(geo);
        }
    }

    /// Pin `Emulation.setLocaleOverride` (#153). `None` clears back to the
    /// persona language. The effect face is `globalThis.__diting_locale` —
    /// a pin the bootstrap's `__ditingLocaleArg` reads ahead of the persona
    /// language (same pin-over-derivation shape as `__diting_tz`), so it
    /// moves Intl's default locale live, without re-pinning the
    /// process-global ICU default (sticky per-isolate; the bootstrap
    /// binding is the authoritative fix, see `set_navigator_language`).
    /// It moves nothing else: navigator.language follows the language —
    /// `setUserAgentOverride`'s `acceptLanguage` moves that, as in Chrome,
    /// where the two pins are two faces and neither outranks the other.
    pub fn set_locale_override(&mut self, locale: Option<String>) {
        self.locale_override = locale.filter(|l| !l.is_empty());
        self.apply_locale_override();
    }

    pub(super) fn apply_locale_override(&mut self) {
        let locale = self.locale_override.clone();
        if let Some(js) = &mut self.js {
            js.set_locale(locale.as_deref());
        }
    }

    /// Pin a session-wide locale across HTTP `Accept-Language`,
    /// `navigator.language(s)`, and `Intl` default locale so all three faces
    /// agree before the first navigation.
    pub async fn set_session_locale(&mut self, primary_bcp47: &str, accept_language: &str) {
        self.set_locale_override(Some(primary_bcp47.to_string()));
        self.http_client.set_accept_language(accept_language).await;
        if let Some(js) = &mut self.js {
            js.set_navigator_language(accept_language);
        }
    }

    /// True when the session emulates a mobile/touch device via viewport pin,
    /// touch emulation, or a mobile User-Agent.
    pub fn is_mobile_session(&self) -> bool {
        if self.viewport_override.is_some_and(|(_, _, mobile)| mobile)
            || self.touch_override.is_some()
        {
            return true;
        }
        if let Ok(ua) = self.http_client.user_agent.try_read() {
            return ua.contains("Mobile")
                || ua.contains("Android")
                || ua.contains("iPhone")
                || ua.contains("iPad");
        }
        false
    }

    /// Replay the emulated media into the current realm: the bootstrap
    /// recomputes its matchMedia truth tables (firing change events on
    /// crossing MQLs) and pushes the same pairs to the Rust layout state
    /// via the `set_media_env` op, so @media arms re-parse in agreement.
    pub(super) fn apply_emulated_media(&mut self) {
        let Some(env) = &self.emulated_media else {
            return;
        };
        let features = serde_json::to_string(&env.features).unwrap_or_else(|_| "[]".into());
        let media = match &env.media {
            Some(Some(m)) if m.eq_ignore_ascii_case("print") => "print",
            _ => "screen",
        };
        if let Some(js) = &mut self.js {
            js.set_media_features(&features, media);
        }
    }

    /// Effective viewport for CSS `@media` / `<link media>` evaluation in all
    /// feature configurations (including builds without `screenshot`).
    pub(super) fn media_eval_environment(
        &self,
    ) -> (
        (f32, f32),
        diting_js::CssMediaType,
        diting_js::MediaOverrides,
    ) {
        #[cfg(feature = "screenshot")]
        let vp = self.effective_viewport();
        #[cfg(not(feature = "screenshot"))]
        let vp = self
            .viewport_override
            .filter(|&(w, h, _)| w.is_finite() && w > 0.0 && h.is_finite() && h > 0.0)
            .map(|(w, h, _)| (w, h))
            .unwrap_or((1280.0, 720.0));

        let (media_type, features) = match &self.emulated_media {
            Some(env) => {
                let mt = match &env.media {
                    Some(Some(m)) if m.eq_ignore_ascii_case("print") => {
                        diting_js::CssMediaType::Print
                    }
                    _ => diting_js::CssMediaType::Screen,
                };
                (mt, env.features.clone())
            }
            None => (diting_js::CssMediaType::Screen, Vec::new()),
        };
        (vp, media_type, diting_js::MediaOverrides { features })
    }

    /// The pinned device-pixel ratio, if any — read back so scoped viewport
    /// changes (Page.printToPDF pins paper size for the render) restore the
    /// session's emulation exactly, dpr included.
    pub fn dpr_override(&self) -> Option<f64> {
        self.dpr_override
    }

    /// The viewport every frame-producing surface agrees on: the pinned
    /// emulation override when valid, else the live realm's persona
    /// viewport, else the CDP default 1280x720 (what getLayoutMetrics used
    /// to hard-code — the AginxOS report's P1 mismatch).
    #[cfg(feature = "screenshot")]
    pub fn effective_viewport(&self) -> (f32, f32) {
        if let Some((w, h, _)) = self.viewport_override
            && w.is_finite()
            && w > 0.0
            && h.is_finite()
            && h > 0.0
        {
            return (w, h);
        }
        if let Some(js) = &self.js {
            return js.with_state(|st| st.viewport);
        }
        (1280.0, 720.0)
    }

    /// One viewport-band frame from the live realm's cached layout (live band
    /// paint). Returns the frame plus any missing img URLs the caller should
    /// fetch (async, page client) and store via [`Self::store_band_image`]
    /// before calling again.
    #[cfg(feature = "screenshot")]
    pub fn viewport_band_frame(
        &self,
        scroll_x: f32,
        scroll_y: f32,
        viewport: (f32, f32),
    ) -> Option<(diting_js::ops::BandFrame, Vec<String>)> {
        let js = self.js.as_ref()?;
        js.with_state(|st| diting_js::ops::band_frame(st, scroll_x, scroll_y, viewport))
    }

    /// Differential viewport-band frame from the live realm's cached layout:
    /// emits `Unchanged`, a tight dirty `SubRect`, a root `ScrollShift` with
    /// exposed strips, or a `Full` frame while staying pixel-identical to
    /// [`Self::viewport_band_frame`].
    #[cfg(feature = "screenshot")]
    pub fn viewport_band_frame_diff(
        &self,
        scroll_x: f32,
        scroll_y: f32,
        viewport: (f32, f32),
        state: &mut diting_js::ops::BandDiffState,
    ) -> Option<(diting_js::ops::BandDirtyFrame, Vec<String>)> {
        let js = self.js.as_ref()?;
        js.with_state(|st| diting_js::ops::band_frame_diff(st, scroll_x, scroll_y, viewport, state))
    }

    /// Rasterize a live `<iframe>` subdocument rooted at `root_nid` with its
    /// current scroll offsets and classic scrollbars.
    #[cfg(feature = "screenshot")]
    pub fn subdoc_band_frame_dpr(
        &self,
        root_nid: u32,
        viewport: (f32, f32),
        scale: f32,
    ) -> Option<diting_js::ops::BandFrame> {
        self.subdoc_band_frame_dpr_with_base(root_nid, None, viewport, scale)
    }

    #[cfg(feature = "screenshot")]
    pub fn subdoc_band_frame_dpr_with_base(
        &self,
        root_nid: u32,
        doc_url: Option<&str>,
        viewport: (f32, f32),
        scale: f32,
    ) -> Option<diting_js::ops::BandFrame> {
        let js = self.js.as_ref()?;
        js.with_state(|st| {
            diting_js::ops::band_frame_subdoc_with_base(st, root_nid, doc_url, viewport, scale)
        })
    }

    /// Collect all visible `<iframe>` subdocuments (both same-origin and
    /// cross-origin, recursively) with their CSS-px geometry and `DomTree` root.
    pub fn collect_visible_iframes(
        &mut self,
        whole_document: bool,
    ) -> Vec<diting_js::VisibleIframe> {
        self.js
            .as_mut()
            .map(|js| js.collect_visible_iframes(whole_document))
            .unwrap_or_default()
    }

    /// Composite visible `<iframe>` subdocuments (both same-origin and
    /// cross-origin) onto an RGBA8 frame buffer of `(width, height)` pixels.
    /// Fetches any missing `<img>` subresources inside visible iframe
    /// subdocuments before rasterizing one iframe at a time.
    #[cfg(feature = "screenshot")]
    pub async fn composite_iframes_into(
        &mut self,
        rgba: &mut [u8],
        width: u32,
        height: u32,
        iframes: &[diting_js::VisibleIframe],
        scale: f64,
        origin_css: (f64, f64),
    ) -> usize {
        const MAX_COMPOSITED_IFRAMES: usize = 32;
        const MAX_IFRAME_COMPOSITE_PIXELS: u64 = 16_777_216;

        if iframes.is_empty() || !scale.is_finite() || scale <= 0.0 {
            return 0;
        }
        let bw = width as usize;
        let bh = height as usize;
        let Some(base_bytes) = bw.checked_mul(bh).and_then(|n| n.checked_mul(4)) else {
            return 0;
        };
        if rgba.len() < base_bytes {
            return 0;
        }

        // Collect missing `<img>` resources inside visible iframes once before
        // rasterizing so CAPTCHA / embedded iframe graphics never paint blank.
        // Each fetch carries the owning iframe's `doc_url` as Referer (not the
        // host page URL) so slider/CAPTCHA CDNs checking iframe Referer succeed.
        let host_url = self.url_string();
        let mut missing_items: Vec<(String, Option<String>, Option<String>)> = Vec::new();
        let mut seen_urls: std::collections::HashSet<String> = std::collections::HashSet::new();
        if let Some(js) = &self.js {
            for ifr in iframes.iter().take(MAX_COMPOSITED_IFRAMES) {
                if !ifr.cw.is_finite() || ifr.cw <= 0.0 {
                    continue;
                }
                let (urls, ref_policy) = js.with_state(|st| {
                    let urls = diting_js::ops::collect_missing_subdoc_images(
                        st,
                        ifr.root_nid,
                        &ifr.doc_url,
                        ifr.cw as f32,
                    );
                    let policy = (!urls.is_empty())
                        .then(|| subdoc_meta_referrer_policy(st, ifr.root_nid))
                        .flatten();
                    (urls, policy)
                });
                let referer =
                    select_iframe_image_referer(&ifr.doc_url, &host_url).map(str::to_string);
                for u in urls {
                    if missing_items.len() >= 32 {
                        break;
                    }
                    if seen_urls.insert(u.clone()) {
                        missing_items.push((u, referer.clone(), ref_policy.clone()));
                    }
                }
            }
        }
        if !missing_items.is_empty() {
            self.fetch_band_images_with_referers(missing_items).await;
        }

        let mut composited = 0usize;
        for ifr in iframes.iter().take(MAX_COMPOSITED_IFRAMES) {
            if !ifr.x.is_finite()
                || !ifr.y.is_finite()
                || !ifr.cw.is_finite()
                || !ifr.ch.is_finite()
                || !ifr.scale_x.is_finite()
                || ifr.cw <= 0.0
                || ifr.ch <= 0.0
            {
                continue;
            }
            let mut eff_scale = ((scale * ifr.scale_x) as f32).clamp(0.1, 4.0);
            let dst_x0 = ((ifr.x - origin_css.0) * scale).round();
            let dst_y0 = ((ifr.y - origin_css.1) * scale).round();
            let cw = (ifr.cw as f32).clamp(1.0, 4096.0);
            let ch = (ifr.ch as f32).clamp(1.0, 4096.0);
            let approx_w_full = (cw * eff_scale).ceil() as f64;
            let approx_h_full = (ch * eff_scale).ceil() as f64;
            if dst_x0 >= bw as f64
                || dst_y0 >= bh as f64
                || dst_x0 + approx_w_full <= 0.0
                || dst_y0 + approx_h_full <= 0.0
            {
                continue;
            }
            let est_px =
                ((cw * eff_scale).ceil() as u64).saturating_mul((ch * eff_scale).ceil() as u64);
            if est_px > MAX_IFRAME_COMPOSITE_PIXELS {
                let factor = (MAX_IFRAME_COMPOSITE_PIXELS as f64 / est_px as f64).sqrt();
                eff_scale = (eff_scale as f64 * factor).max(0.1) as f32;
            }
            let doc_url = (!ifr.doc_url.is_empty()).then_some(ifr.doc_url.as_str());
            if let Some(sub) =
                self.subdoc_band_frame_dpr_with_base(ifr.root_nid, doc_url, (cw, ch), eff_scale)
            {
                diting_js::ops::blit_rgba_clipped(
                    rgba,
                    bw,
                    bh,
                    &sub.rgba,
                    sub.width as usize,
                    sub.height as usize,
                    dst_x0 as i64,
                    dst_y0 as i64,
                );
                composited += 1;
            }
        }
        composited
    }

    /// Single-source live RGBA screenshot capture serving REST `/screenshot`,
    /// session screenshots, CDP `Page.captureScreenshot`, CDP screencast, and
    /// Firecrawl screenshot mode. Preserves live form values, Shadow DOM,
    /// dynamic stylesheets, and canvas bitmaps, fetching demanded CSS/image
    /// resources and compositing root background-image tiling in one pass.
    #[cfg(feature = "screenshot")]
    pub async fn capture_rgba(
        &mut self,
        req: CaptureRgbaRequest<'_>,
    ) -> Result<diting_js::ops::LiveCaptureFrame, String> {
        self.materialize_deferred_realm();

        let resized = req.width.is_some() || req.height.is_some();
        let prev_vp = self.viewport_override();
        let prev_dpr = self.dpr_override();
        let prev_screen = self.screen_override();

        if resized {
            let (cur_w, cur_h) = self.effective_viewport();
            let w = req
                .width
                .map(|v| v.clamp(1, 16_384) as f32)
                .unwrap_or(cur_w);
            let h = req
                .height
                .map(|v| v.clamp(1, 16_384) as f32)
                .unwrap_or(cur_h);
            self.set_viewport_override(w, h, false, prev_dpr);
        }

        let (_, root_bg_url) = self.load_demanded_css_background_images().await;
        self.load_demanded_css_resources().await;
        self.sync_canvas_bitmaps();

        let (vw, vh) = self.effective_viewport();
        let scroll = if req.full_page || req.selector.is_some() || resized {
            (0.0, 0.0)
        } else {
            self.scroll_offset()
        };
        let opts = diting_js::ops::LiveCaptureOptions {
            viewport: (vw.max(1.0), vh.max(1.0)),
            scroll,
            scale: req.scale,
            full_page: req.full_page,
            selector: req.selector,
            selector_all: req.selector_all,
            splice_scrollbars: !req.full_page
                && req.selector.is_none()
                && req.clip.is_none()
                && !resized,
            root_bg_url: root_bg_url.as_deref(),
            clip: req.clip,
        };

        let capture_once =
            |page: &Self| -> Result<(diting_js::ops::LiveCaptureFrame, Vec<String>), String> {
                let js = page
                    .js
                    .as_ref()
                    .ok_or_else(|| "no live document available for capture".to_string())?;
                js.with_state(|st| diting_js::ops::capture_live_rgba(st, &opts))
            };

        let mut result = match capture_once(self) {
            Ok((frame, missing)) => {
                let frame = if missing.is_empty() {
                    frame
                } else {
                    self.fetch_band_images(missing).await;
                    capture_once(self).map(|(f, _)| f).unwrap_or(frame)
                };
                Ok(frame)
            }
            Err(e) => Err(e),
        };

        if let Ok(ref mut frame) = result {
            let eff_scale = if !req.scale.is_finite() || req.scale <= 0.0 {
                1.0f64
            } else {
                req.scale.clamp(1.0, 3.0) as f64
            };
            let (whole_document, origin_css) =
                capture_iframe_space(req, resized, frame.dx, frame.dy);
            let iframes = self.collect_visible_iframes(whole_document);
            if !iframes.is_empty() {
                self.composite_iframes_into(
                    &mut frame.rgba,
                    frame.width,
                    frame.height,
                    &iframes,
                    eff_scale,
                    origin_css,
                )
                .await;
            }
        }

        if resized {
            self.restore_viewport_state(prev_vp, prev_dpr, prev_screen);
        }

        result
    }

    /// Page-cut band frame (print/slides pumps, #60): `(x, y)` is a
    /// document-space band origin, not a scroll offset — root
    /// `overflow: hidden` must not collapse the paintable extent, or every
    /// page of such a deck renders the first viewport's frame. Scroll
    /// semantics (the collapse, so `window.scrollY` and the scroll pump
    /// agree) stay on [`Self::viewport_band_frame`].
    #[cfg(feature = "screenshot")]
    pub fn viewport_band_cut(
        &self,
        x: f32,
        y: f32,
        viewport: (f32, f32),
    ) -> Option<(diting_js::ops::BandFrame, Vec<String>)> {
        let js = self.js.as_ref()?;
        js.with_state(|st| diting_js::ops::band_frame_cut(st, x, y, viewport))
    }

    /// [`Self::viewport_band_cut`] with the PDF text layer collected.
    #[cfg(feature = "screenshot")]
    pub fn viewport_band_cut_with_text(
        &self,
        x: f32,
        y: f32,
        viewport: (f32, f32),
    ) -> Option<(diting_js::ops::BandFrame, Vec<String>)> {
        let js = self.js.as_ref()?;
        js.with_state(|st| diting_js::ops::band_frame_cut_with_text(st, x, y, viewport))
    }

    /// The document's text-ink extent (CSS px) from the same cached layout
    /// run band paint rides — the true content height of a bare-text body,
    /// whose only element boxes (html/body) stretch to the viewport.
    #[cfg(feature = "screenshot")]
    pub fn text_ink_extent(&self) -> Option<(f32, f32)> {
        let js = self.js.as_ref()?;
        js.with_state(diting_js::ops::text_ink_extent)
    }

    /// Store a fetched image body for band paint (FIFO-capped; drops the
    /// layout cache since intrinsic sizes can reflow placeholder boxes).
    #[cfg(feature = "screenshot")]
    pub fn store_band_image(&self, url: String, bytes: Vec<u8>) {
        if let Some(js) = &self.js {
            js.with_state_mut(|st| diting_js::ops::store_image_bytes(st, url, bytes));
        }
    }

    /// Run a closure with read access to the live JS realm's
    /// [`diting_js::ops::JsState`] (used by the UI compositor's async media
    /// loader to inspect DOM `<img>` sources and inject pre-decoded bitmaps).
    #[cfg(feature = "screenshot")]
    pub fn with_js_state<R>(&self, f: impl FnOnce(&diting_js::ops::JsState) -> R) -> Option<R> {
        self.js.as_ref().map(|js| js.with_state(f))
    }

    /// Fetch the img bodies band paint is missing, through the page's own
    /// identity: the stealth stack when armed (its TLS/UA fingerprint and
    /// cookie jar are what fingerprint-gated image CDNs — the bilibili-412
    /// family — let through), else the plain subresource path. Both carry
    /// the document as Referer (strict-origin-when-cross-origin, the plain
    /// client's subresource policy — Referer-checking CDNs reject a bare
    /// request). Shared by every band-paint pump (CDP capture, screencast,
    /// video, print/PDF); same per-URL policy everywhere: SSRF gate, ≤2 MiB
    /// per body, 3 s per request, 200-only. Failures just leave the
    /// placeholder — a frame beats a stall.
    #[cfg(feature = "screenshot")]
    pub async fn fetch_band_images(&self, urls: Vec<String>) {
        let base = self.url_string();
        let items = urls
            .into_iter()
            .map(|u| (u, Some(base.clone()), None))
            .collect();
        self.fetch_band_images_with_referers(items).await;
    }

    #[cfg(feature = "screenshot")]
    async fn fetch_band_images_with_referers(
        &self,
        items: Vec<(String, Option<String>, Option<String>)>,
    ) {
        const MAX_BODY_BYTES: usize = 2 * 1024 * 1024;
        const PER_REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);
        // Same hard block the static script/stylesheet loaders enforce: a
        // `Network.setBlockedURLs` match must not reach the wire from the
        // render path either (the frame keeps its placeholder).
        let items: Vec<(String, Option<String>, Option<String>)> = items
            .into_iter()
            .filter(|(u, _, _)| {
                if self.url_blocked(u) {
                    tracing::info!("Blocked band image by Network.setBlockedURLs: {}", u);
                    false
                } else {
                    true
                }
            })
            .collect();
        let page_url = self.url.clone();
        let has_file_jail = self.http_client.file_jail_root().is_some();
        let transport = self.subresource_transport();
        let futs = items.into_iter().map(|(u, referer, ref_policy)| {
            let transport = transport.clone();
            let page_url = page_url.clone();
            async move {
                let Ok(parsed) = url::Url::parse(&u) else {
                    return None;
                };
                let allow_jailed_file = parsed.scheme() == "file"
                    && has_file_jail
                    && super::load::subresource_allowed(page_url.as_ref(), &u);
                if !allow_jailed_file && diting_js::ops::validate_fetch_url(&parsed).is_err() {
                    return None;
                }
                let req_fut = async {
                    if let Some(policy) = ref_policy.as_deref() {
                        transport
                            .fetch_with_referrer_policy(
                                &parsed,
                                diting_net::ResourceType::Image,
                                referer.as_deref(),
                                policy,
                                None,
                                None,
                                false,
                            )
                            .await
                    } else {
                        transport
                            .fetch(
                                &parsed,
                                diting_net::ResourceType::Image,
                                referer.as_deref(),
                                false,
                            )
                            .await
                    }
                };
                let resp = tokio::time::timeout(PER_REQUEST_TIMEOUT, req_fut)
                    .await
                    .ok()?
                    .ok()?;
                if resp.status != 200 || resp.body.is_empty() || resp.body.len() > MAX_BODY_BYTES {
                    return None;
                }
                Some((u, resp.body))
            }
        });
        let got: Vec<(String, Vec<u8>)> = futures_util::future::join_all(futs)
            .await
            .into_iter()
            .flatten()
            .collect();
        for (u, body) in got {
            self.store_band_image(u, body);
        }
    }

    /// The root scroller's mirrored offset (screencast damage signatures and
    /// frame metadata).
    #[cfg(feature = "screenshot")]
    pub fn scroll_offset(&self) -> (f32, f32) {
        self.js
            .as_ref()
            .map(|js| js.with_state(|st| st.scroll_offset))
            .unwrap_or((0.0, 0.0))
    }

    /// Advance the CSS animation clock. The video pump calls this per frame
    /// before painting; a static render never does, so animated SVGs frame
    /// their finished state (poster semantics).
    #[cfg(feature = "screenshot")]
    pub fn set_css_time(&mut self, t: f64) {
        if let Some(js) = &self.js {
            js.set_css_time(t);
        }
    }

    /// Longest CSS animation on the page (max delay+duration over every
    /// element's computed `animation`), from the last layout run. 0 when no
    /// animations exist — the video pump falls back to `__timelines` then.
    #[cfg(feature = "screenshot")]
    pub fn css_animation_extent(&self) -> f64 {
        self.js
            .as_ref()
            .map(|js| js.with_state(|st| st.css_extent.get()))
            .unwrap_or(0.0)
    }

    /// The live tree's mutation epoch — part of the screencast damage
    /// signature, so DOM changes retrigger frames while a static scroll
    /// position does not. `wait_until: "domstable"` also watches it in
    /// fetch-tier builds, so this face is not render-only.
    pub fn dom_epoch(&self) -> u64 {
        self.js
            .as_ref()
            .and_then(|js| js.with_state(|st| st.dom.as_ref().map(|d| d.layout_epoch())))
            .unwrap_or(0)
    }

    /// Monotonic element/subdocument scroll generation so band frame caches
    /// invalidate when non-root scrollers move.
    #[cfg(feature = "screenshot")]
    pub fn scroll_gen(&self) -> u64 {
        self.js
            .as_ref()
            .and_then(|js| js.with_state(|st| st.dom.as_ref().map(|d| d.scroll_gen())))
            .unwrap_or(0)
    }

    /// How many full taffy solves this page has run. Test probe for the
    /// #395 paint-only path: transform/opacity style writes must repaint
    /// without moving this counter. Compiled whenever the render stack is
    /// (not cfg(test)): the product crate's own tests probe it across the
    /// workspace split — same posture as `layout_rev` below.
    #[cfg(feature = "screenshot")]
    pub fn layout_solve_count(&self) -> u64 {
        self.js
            .as_ref()
            .map(|js| js.with_state(|st| st.solves.get()))
            .unwrap_or(0)
    }

    /// How many band paints this page has produced. Test probe for the
    /// video pump's static-frame reuse (#398): held frames must skip the
    /// paint entirely, so this counter sits below the pumped frame count.
    /// Compiled whenever the render stack is (not cfg(test)) — the product
    /// crate's /video tests probe it across the workspace split.
    #[cfg(feature = "screenshot")]
    pub fn band_paint_count(&self) -> u64 {
        self.js
            .as_ref()
            .map(|js| js.with_state(|st| st.band_paints.get()))
            .unwrap_or(0)
    }

    /// Layout invalidation revision — the other half of the screencast damage
    /// signature. The tree epoch above is a shape stamp: attribute-level
    /// writes (style/class/attr) drop the layout cache without allocating
    /// nodes, so without this rev a style change freezes the cast while
    /// layout probes report fresh geometry.
    #[cfg(feature = "screenshot")]
    pub fn layout_rev(&self) -> u64 {
        self.js
            .as_ref()
            .and_then(|js| js.with_state(|st| Some(st.observe_layout_rev())))
            .unwrap_or(0)
    }

    /// Process-wide realm generation — the navigation-disambiguating half of
    /// the damage signature (#189). The tree epoch and layout rev above are
    /// per-realm counters that restart at 0 with every cross-document
    /// navigation, so two equally static documents can collide on
    /// (epoch, rev, scroll, viewport) and hand a frame consumer the previous
    /// page's pixels; this stamp never repeats. 0 only when no realm exists
    /// (pre-navigation), where there is no frame to confuse either.
    #[cfg(feature = "screenshot")]
    pub fn realm_gen(&self) -> u64 {
        self.js
            .as_ref()
            .map(|js| js.with_state(|st| st.realm_gen.get()))
            .unwrap_or(0)
    }

    /// #278 on-demand layout policy: drop the memoized layout run without
    /// touching the invalidation rev above. The session actor calls this
    /// at every command boundary — a session at rest owns no live layout
    /// tree; the DOM, the epoch/rev stamps, and the host-side band frame
    /// cache survive, and the next geometry read or paint rebuilds the
    /// run. No-op before the first navigation.
    #[cfg(feature = "screenshot")]
    pub fn release_layout(&self) {
        if let Some(js) = self.js.as_ref() {
            js.with_state(|st| st.release_layout_quiet());
        }
    }

    /// Put `setUserAgentOverride`'s `platform` back into the current realm.
    /// No-op without one, so a realm rebuild on a default page costs one
    /// branch.
    pub(super) fn apply_platform_override(&mut self) {
        let Some(platform) = self.platform_override.clone() else {
            return;
        };
        if let Some(js) = &mut self.js {
            js.set_navigator_platform(&platform);
        }
    }

    /// Drop the override and return to the persona viewport everywhere —
    /// the panel too, if the override carried one.
    pub fn clear_viewport_override(&mut self) {
        self.viewport_override = None;
        self.dpr_override = None;
        self.screen_override = None;
        if let Some(js) = &mut self.js {
            js.clear_viewport_emulation();
        }
    }

    /// Put an emulated device's panel on the page (see [`ScreenOverride`]).
    /// Each call replaces the one before: a part left out is back on the
    /// persona's. Call it while a viewport pin is in place — the pin's
    /// replay carries the panel into every new realm, and
    /// [`Self::clear_viewport_override`] drops it.
    pub fn set_screen_override(
        &mut self,
        panel: Option<(f32, f32)>,
        orientation: Option<(&str, i64)>,
    ) {
        self.screen_override = Some(ScreenOverride {
            panel: panel.map(|(w, h)| (w.max(1.0), h.max(1.0))),
            orientation: orientation.map(|(kind, angle)| (kind.to_string(), angle)),
        });
        self.apply_screen_override();
    }

    fn apply_screen_override(&mut self) {
        let Some(screen) = self.screen_override.clone() else {
            return;
        };
        if let Some(js) = &mut self.js {
            js.set_screen_emulation(
                screen.panel,
                screen
                    .orientation
                    .as_ref()
                    .map(|(kind, angle)| (kind.as_str(), *angle)),
            );
        }
    }

    /// Replay the stored override into the current realm. No-op when none
    /// is set, so navigation on a default session costs one branch.
    pub(super) fn apply_viewport_override(&mut self) {
        let Some((w, h, mobile)) = self.viewport_override else {
            return;
        };
        // 0 = "persona default" per the CDP deviceScaleFactor semantics the
        // bootstrap side implements; a pinned dpr rides every replay.
        let dpr = self.dpr_override.unwrap_or(0.0);
        if let Some(js) = &mut self.js {
            js.set_viewport_emulation(w, h, mobile, dpr);
        }
        self.apply_screen_override();
    }
}

/// Choose `(whole_document, origin_css)` for iframe compositing in
/// [`Page::capture_rgba`]. Must stay aligned with the scroll-zeroing condition
/// (`req.full_page || req.selector.is_some() || resized`) and explicit crop
/// modes (`req.clip.is_some()`) so composited iframes never subtract live
/// `window.scrollX/Y` when the base capture rendered from document origin.
#[cfg(feature = "screenshot")]
fn capture_iframe_space(
    req: CaptureRgbaRequest<'_>,
    resized: bool,
    frame_dx: f32,
    frame_dy: f32,
) -> (bool, (f64, f64)) {
    let whole_document = req.full_page || req.clip.is_some() || req.selector.is_some() || resized;
    let origin_css = if whole_document {
        (frame_dx as f64, frame_dy as f64)
    } else {
        (0.0, 0.0)
    };
    (whole_document, origin_css)
}

/// Choose the HTTP `Referer` source URL when prefetching missing `<img>`
/// resources inside an `<iframe>` subdocument. Prefers the iframe's own
/// `http(s)` document URL so cross-origin slider/CAPTCHA CDNs checking iframe
/// Referer succeed; inherits `host_url` for `about:blank`/`about:srcdoc`/empty
/// iframes; omits Referer for opaque schemes (`data:`, etc.).
#[cfg(feature = "screenshot")]
fn select_iframe_image_referer<'a>(iframe_doc_url: &'a str, host_url: &'a str) -> Option<&'a str> {
    let trimmed = iframe_doc_url.trim();
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("about:blank")
        || trimmed.eq_ignore_ascii_case("about:srcdoc")
    {
        let host = host_url.trim();
        return url::Url::parse(host)
            .ok()
            .filter(|u| matches!(u.scheme(), "http" | "https"))
            .map(|_| host);
    }
    url::Url::parse(trimmed)
        .ok()
        .filter(|u| matches!(u.scheme(), "http" | "https"))
        .map(|_| trimmed)
}

/// Read the last valid `<meta name="referrer" content="...">` policy inside an
/// iframe subdocument rooted at `root_nid`, if any.
#[cfg(feature = "screenshot")]
fn subdoc_meta_referrer_policy(st: &diting_js::ops::JsState, root_nid: u32) -> Option<String> {
    let dom = st.dom.as_ref()?;
    let root = diting_dom::NodeId::new(root_nid);
    if root == dom.document() {
        return None;
    }
    let metas = dom.query_selector_all_from(root, "meta[name]").ok()?;
    let mut policy = None;
    for nid in metas {
        let content = dom
            .with_node(nid, |n| {
                let is_ref = n
                    .get_attribute("name")
                    .is_some_and(|v| v.trim().eq_ignore_ascii_case("referrer"));
                is_ref
                    .then(|| n.get_attribute("content").map(str::to_string))
                    .flatten()
            })
            .flatten();
        if let Some(c) = content
            && let Some(tok) = diting_net::HttpClient::last_valid_referrer_policy_token(&c)
        {
            policy = Some(tok);
        }
    }
    policy
}

#[cfg(all(test, feature = "screenshot"))]
mod viewport_unit_tests {
    use super::{CaptureRgbaRequest, capture_iframe_space, select_iframe_image_referer};

    fn base_req() -> CaptureRgbaRequest<'static> {
        CaptureRgbaRequest {
            width: None,
            height: None,
            full_page: false,
            selector: None,
            selector_all: false,
            scale: 1.0,
            clip: None,
        }
    }

    #[test]
    fn p1_36_capture_iframe_space_aligns_with_scroll_zeroing() {
        // Plain viewport capture keeps viewport-relative iframe coordinates.
        assert_eq!(
            capture_iframe_space(base_req(), false, 0.0, 200.0),
            (false, (0.0, 0.0))
        );
        // Resized capture zeros scroll -> must use whole_document space.
        let mut r_resized = base_req();
        r_resized.width = Some(800);
        assert_eq!(
            capture_iframe_space(r_resized, true, 0.0, 0.0),
            (true, (0.0, 0.0))
        );
        // selector_all capture zeros scroll -> must use whole_document space.
        let mut r_sel_all = base_req();
        r_sel_all.selector = Some(".item");
        r_sel_all.selector_all = true;
        assert_eq!(
            capture_iframe_space(r_sel_all, false, 0.0, 0.0),
            (true, (0.0, 0.0))
        );
        // Single selector crop uses whole_document space with crop origin.
        let mut r_sel = base_req();
        r_sel.selector = Some("#box");
        assert_eq!(
            capture_iframe_space(r_sel, false, 30.0, 120.0),
            (true, (30.0, 120.0))
        );
        // Explicit clip uses whole_document space with clip origin.
        let mut r_clip = base_req();
        r_clip.clip = Some((10.0, 40.0, 100.0, 100.0));
        assert_eq!(
            capture_iframe_space(r_clip, false, 10.0, 40.0),
            (true, (10.0, 40.0))
        );
        // full_page uses whole_document space.
        let mut r_full = base_req();
        r_full.full_page = true;
        assert_eq!(
            capture_iframe_space(r_full, false, 0.0, 0.0),
            (true, (0.0, 0.0))
        );
    }

    #[test]
    fn p2_9_select_iframe_image_referer_prefers_iframe_doc_url() {
        let host = "https://shop.example/product/123";
        // Cross-origin http(s) iframe sends its own doc_url as Referer.
        assert_eq!(
            select_iframe_image_referer("https://captcha.cdn.example/slider?id=9", host),
            Some("https://captcha.cdn.example/slider?id=9")
        );
        assert_eq!(
            select_iframe_image_referer("  http://127.0.0.1:8080/frame.html  ", host),
            Some("http://127.0.0.1:8080/frame.html")
        );
        // about:blank / about:srcdoc / empty inherit host http(s) URL.
        assert_eq!(select_iframe_image_referer("about:blank", host), Some(host));
        assert_eq!(
            select_iframe_image_referer("about:srcdoc", host),
            Some(host)
        );
        assert_eq!(select_iframe_image_referer("", host), Some(host));
        // Opaque schemes must not leak the host page URL as Referer.
        assert_eq!(
            select_iframe_image_referer("data:text/html,<img src=https://x.test/a.png>", host),
            None
        );
    }
}
