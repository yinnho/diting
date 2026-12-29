//! Real-time `/live` WebSocket takeover handlers for [`SessionActor`]:
//! native interactive input (`LiveInput`) and differential dirty-rect PNG
//! capture (`LiveFrameDiff`). Zero `unsafe`.

use tokio::sync::oneshot;

use super::super::super::commands::LiveDiffPayload;
use super::SessionActor;

#[cfg(feature = "screenshot")]
const CHALLENGE_REPROBE_MIN_INTERVAL: std::time::Duration = std::time::Duration::from_millis(250);

/// Per-session state backing `/session/:id/live/ws` differential streaming.
#[cfg(feature = "screenshot")]
#[derive(Default)]
pub(super) struct LiveStreamState {
    diff_state: Option<diting::diting_js::ops::BandDiffState>,
    shadow_rgba: Option<(u32, u32, Vec<u8>)>,
    last_composited_rgba: Option<(u32, u32, Vec<u8>)>,
    challenge_cache_key: Option<(u64, u64, usize, String)>,
    challenge_last_probe: Option<std::time::Instant>,
    challenge_active: bool,
    challenge_box: Option<[f32; 4]>,
}

#[cfg(feature = "screenshot")]
impl LiveStreamState {
    pub(super) fn has_buffers(&self) -> bool {
        self.diff_state.is_some()
            || self.shadow_rgba.is_some()
            || self.last_composited_rgba.is_some()
    }

    pub(super) fn clear_buffers(&mut self) {
        self.diff_state = None;
        self.shadow_rgba = None;
        self.last_composited_rgba = None;
    }
}

impl SessionActor {
    /// Dispatch a real-time native input event from `/session/:id/live/ws`
    /// directly onto the session's live V8 realm without releasing layout
    /// caches between rapid pointer/touch moves.
    pub(super) async fn on_live_input(
        &mut self,
        op: diting::diting_js::NativeInputOp,
        reply: oneshot::Sender<Result<(), String>>,
    ) {
        self.page.inner.materialize_deferred_realm();
        if !self.page.inner.has_js() {
            let err = format!(
                "page has no JS runtime — the last navigation did not complete{}; navigate again",
                self.last_nav_error
                    .as_deref()
                    .map(|nav| format!(" ({nav})"))
                    .unwrap_or_default()
            );
            let _ = reply.send(Err(err));
            return;
        }
        let res = self
            .page
            .inner
            .dispatch_native_input(&op, crate::page::INTERACTION_EVAL_TIMEOUT)
            .map(|_| ());
        let _ = reply.send(res);
    }

    /// Capture a differential viewport frame for `/session/:id/live/ws`.
    /// Returns `unchanged: true` with 0 PNG encoding when nothing changed.
    pub(super) async fn on_live_frame_diff(
        &mut self,
        reset: bool,
        reply: oneshot::Sender<Result<LiveDiffPayload, String>>,
    ) {
        #[cfg(feature = "screenshot")]
        {
            let res = self.capture_live_frame_diff(reset).await;
            let _ = reply.send(res);
        }
        #[cfg(not(feature = "screenshot"))]
        {
            let _ = reset;
            let _ = reply.send(Err("screenshot feature not enabled".to_string()));
        }
    }

    #[cfg(feature = "screenshot")]
    async fn capture_live_frame_diff(&mut self, reset: bool) -> Result<LiveDiffPayload, String> {
        use diting::diting_js::ops::BandDirtyKind;
        use diting::diting_layout::image::encode_png_rgba_fastest;

        if self.page.inner.has_pending_navigation() || self.page.inner.has_pending_history_jump() {
            self.follow_page_navigation().await;
        }
        self.page.inner.materialize_deferred_realm();

        let t0 = std::time::Instant::now();
        let mut reset = reset;
        if reset {
            self.live_stream.clear_buffers();
        }

        let (loaded_bg, _) = self.page.inner.load_demanded_css_background_images().await;
        self.page.inner.load_demanded_css_resources().await;
        self.page.inner.sync_canvas_bitmaps();

        let (sx, sy) = self.page.inner.scroll_offset();
        let (vw, vh) = self.page.inner.effective_viewport();
        let url = self.page.url();
        let mobile = self.page.inner.is_mobile_session();
        let visible_iframes = self.page.inner.collect_visible_iframes(false);
        if visible_iframes.is_empty() && self.live_stream.last_composited_rgba.is_some() {
            // A previously composited iframe disappeared (e.g. CAPTCHA dismissed):
            // drop the stale composited snapshot and emit a clean full frame.
            self.live_stream.last_composited_rgba = None;
            reset = true;
        }

        if loaded_bg && let Some(state) = self.live_stream.diff_state.as_mut() {
            state.reset();
        }

        let mut diff_state = self.live_stream.diff_state.take().unwrap_or_default();

        let diff_res = self
            .page
            .inner
            .viewport_band_frame_diff(sx, sy, (vw, vh), &mut diff_state);
        let Some((mut diff, missing)) = diff_res else {
            self.live_stream.diff_state = Some(diff_state);
            return Err("page has no live renderable runtime".to_string());
        };
        if !missing.is_empty() {
            self.page.inner.fetch_band_images(missing).await;
            diff_state.reset();
            if let Some((refetched, _)) =
                self.page
                    .inner
                    .viewport_band_frame_diff(sx, sy, (vw, vh), &mut diff_state)
            {
                diff = refetched;
            }
        }

        let (challenge_active, challenge_box) = self.detect_live_challenge(&url, reset);
        let full_w = diff.full_width.max(1);
        let full_h = diff.full_height.max(1);

        // When visible iframes (same-origin OR cross-origin) are present, keep
        // `shadow_rgba` as the clean main-document frame, composite the live
        // iframe subdocuments onto a working buffer, and diff against the last
        // composited frame so static frames pay 0 PNG encode and interactive
        // iframe sliders stream tight dirty rects at 30 FPS.
        if !visible_iframes.is_empty() {
            let expected_len = (full_w as usize)
                .saturating_mul(full_h as usize)
                .saturating_mul(4);
            match diff.kind {
                BandDirtyKind::Full { rgba } => {
                    self.live_stream.shadow_rgba = Some((full_w, full_h, rgba));
                }
                BandDirtyKind::SubRect { x, y, w, h, rgba } => {
                    if let Some((sw, sh, ref mut shadow)) = self.live_stream.shadow_rgba
                        && sw == full_w
                        && sh == full_h
                        && shadow.len() == expected_len
                    {
                        patch_subrect_rgba(shadow, full_w, full_h, x, y, w, h, &rgba);
                    } else {
                        self.live_stream.shadow_rgba = None;
                    }
                }
                BandDirtyKind::SubRects { rects } => {
                    if let Some((sw, sh, ref mut shadow)) = self.live_stream.shadow_rgba
                        && sw == full_w
                        && sh == full_h
                        && shadow.len() == expected_len
                    {
                        for r in &rects {
                            if r.w > 0 && r.h > 0 {
                                patch_subrect_rgba(
                                    shadow, full_w, full_h, r.x, r.y, r.w, r.h, &r.rgba,
                                );
                            }
                        }
                    } else {
                        self.live_stream.shadow_rgba = None;
                    }
                }
                BandDirtyKind::ScrollShift {
                    shift_x,
                    shift_y,
                    strips,
                } => {
                    if let Some((sw, sh, ref mut shadow)) = self.live_stream.shadow_rgba
                        && sw == full_w
                        && sh == full_h
                        && shadow.len() == expected_len
                    {
                        shift_rgba_buffer(shadow, full_w, full_h, shift_x, shift_y);
                        for strip in &strips {
                            patch_subrect_rgba(
                                shadow,
                                full_w,
                                full_h,
                                strip.x,
                                strip.y,
                                strip.w,
                                strip.h,
                                &strip.rgba,
                            );
                        }
                    } else {
                        self.live_stream.shadow_rgba = None;
                    }
                }
                BandDirtyKind::Unchanged | BandDirtyKind::GpuResident { .. } => {}
            }

            let shadow_ready =
                self.live_stream
                    .shadow_rgba
                    .as_ref()
                    .is_some_and(|(sw, sh, buf)| {
                        *sw == full_w && *sh == full_h && buf.len() == expected_len
                    });
            if !shadow_ready {
                diff_state.reset();
                let Some((full_frame, _)) = self.page.inner.viewport_band_frame(sx, sy, (vw, vh))
                else {
                    self.live_stream.diff_state = Some(diff_state);
                    return Err("live iframe viewport frame unavailable".to_string());
                };
                self.live_stream.shadow_rgba = Some((
                    full_frame.width.max(1),
                    full_frame.height.max(1),
                    full_frame.rgba,
                ));
            }

            let (cw, ch, mut composited) = match self.live_stream.shadow_rgba.as_ref() {
                Some((sw, sh, buf)) => (*sw, *sh, buf.clone()),
                None => {
                    self.live_stream.diff_state = Some(diff_state);
                    return Err("live iframe shadow buffer unavailable".to_string());
                }
            };
            self.page
                .inner
                .composite_iframes_into(&mut composited, cw, ch, &visible_iframes, 1.0, (0.0, 0.0))
                .await;

            let payload = if !reset
                && let Some((pw, ph, ref prev)) = self.live_stream.last_composited_rgba
                && pw == cw
                && ph == ch
                && prev.len() == composited.len()
            {
                match diff_rgba_dirty_rect(prev, &composited, cw, ch) {
                    None => LiveDiffPayload {
                        unchanged: true,
                        url,
                        width: cw,
                        height: ch,
                        dirty_x: 0,
                        dirty_y: 0,
                        dirty_w: 0,
                        dirty_h: 0,
                        render_ms: t0.elapsed().as_millis() as u32,
                        png: Vec::new(),
                        mobile,
                        challenge_active,
                        challenge_box,
                    },
                    Some((dx, dy, dw, dh)) => {
                        let png = if dx == 0 && dy == 0 && dw == cw && dh == ch {
                            encode_png_rgba_fastest(cw, ch, &composited)
                        } else {
                            let crop = crop_rgba_rect(&composited, cw, dx, dy, dw, dh);
                            encode_png_rgba_fastest(dw, dh, &crop)
                        }
                        .map_err(|e| format!("live iframe png encode failed: {e}"))?;
                        LiveDiffPayload {
                            unchanged: false,
                            url,
                            width: cw,
                            height: ch,
                            dirty_x: dx,
                            dirty_y: dy,
                            dirty_w: dw,
                            dirty_h: dh,
                            render_ms: t0.elapsed().as_millis() as u32,
                            png,
                            mobile,
                            challenge_active,
                            challenge_box,
                        }
                    }
                }
            } else {
                let png = encode_png_rgba_fastest(cw, ch, &composited)
                    .map_err(|e| format!("live iframe full png encode failed: {e}"))?;
                LiveDiffPayload {
                    unchanged: false,
                    url,
                    width: cw,
                    height: ch,
                    dirty_x: 0,
                    dirty_y: 0,
                    dirty_w: cw,
                    dirty_h: ch,
                    render_ms: t0.elapsed().as_millis() as u32,
                    png,
                    mobile,
                    challenge_active,
                    challenge_box,
                }
            };
            self.live_stream.last_composited_rgba = Some((cw, ch, composited));
            self.live_stream.diff_state = Some(diff_state);
            return Ok(payload);
        }

        let payload = match diff.kind {
            BandDirtyKind::Unchanged if !reset => LiveDiffPayload {
                unchanged: true,
                url,
                width: full_w,
                height: full_h,
                dirty_x: 0,
                dirty_y: 0,
                dirty_w: 0,
                dirty_h: 0,
                render_ms: t0.elapsed().as_millis() as u32,
                png: Vec::new(),
                mobile,
                challenge_active,
                challenge_box,
            },
            BandDirtyKind::Unchanged => {
                // `reset` was requested, so guarantee a full frame if diff state
                // somehow reported Unchanged.
                diff_state.reset();
                let Some((refreshed, _)) =
                    self.page
                        .inner
                        .viewport_band_frame_diff(sx, sy, (vw, vh), &mut diff_state)
                else {
                    self.live_stream.diff_state = Some(diff_state);
                    return Err("page has no live renderable runtime".to_string());
                };
                match refreshed.kind {
                    BandDirtyKind::Full { rgba } => {
                        let rw = refreshed.full_width.max(1);
                        let rh = refreshed.full_height.max(1);
                        let png = encode_png_rgba_fastest(rw, rh, &rgba)
                            .map_err(|e| format!("live frame png encode failed: {e}"))?;
                        self.live_stream.shadow_rgba = Some((rw, rh, rgba));
                        LiveDiffPayload {
                            unchanged: false,
                            url,
                            width: rw,
                            height: rh,
                            dirty_x: 0,
                            dirty_y: 0,
                            dirty_w: rw,
                            dirty_h: rh,
                            render_ms: t0.elapsed().as_millis() as u32,
                            png,
                            mobile,
                            challenge_active,
                            challenge_box,
                        }
                    }
                    _ => LiveDiffPayload {
                        unchanged: true,
                        url,
                        width: full_w,
                        height: full_h,
                        dirty_x: 0,
                        dirty_y: 0,
                        dirty_w: 0,
                        dirty_h: 0,
                        render_ms: t0.elapsed().as_millis() as u32,
                        png: Vec::new(),
                        mobile,
                        challenge_active,
                        challenge_box,
                    },
                }
            }
            BandDirtyKind::Full { rgba } => {
                let png = encode_png_rgba_fastest(full_w, full_h, &rgba)
                    .map_err(|e| format!("live frame png encode failed: {e}"))?;
                self.live_stream.shadow_rgba = Some((full_w, full_h, rgba));
                LiveDiffPayload {
                    unchanged: false,
                    url,
                    width: full_w,
                    height: full_h,
                    dirty_x: 0,
                    dirty_y: 0,
                    dirty_w: full_w,
                    dirty_h: full_h,
                    render_ms: t0.elapsed().as_millis() as u32,
                    png,
                    mobile,
                    challenge_active,
                    challenge_box,
                }
            }
            BandDirtyKind::SubRect { x, y, w, h, rgba } => {
                if w == 0 || h == 0 {
                    LiveDiffPayload {
                        unchanged: true,
                        url,
                        width: full_w,
                        height: full_h,
                        dirty_x: 0,
                        dirty_y: 0,
                        dirty_w: 0,
                        dirty_h: 0,
                        render_ms: t0.elapsed().as_millis() as u32,
                        png: Vec::new(),
                        mobile,
                        challenge_active,
                        challenge_box,
                    }
                } else {
                    if let Some((sw, sh, ref mut shadow)) = self.live_stream.shadow_rgba
                        && sw == full_w
                        && sh == full_h
                    {
                        patch_subrect_rgba(shadow, full_w, full_h, x, y, w, h, &rgba);
                    }
                    let png = encode_png_rgba_fastest(w, h, &rgba)
                        .map_err(|e| format!("live sub-rect png encode failed: {e}"))?;
                    LiveDiffPayload {
                        unchanged: false,
                        url,
                        width: full_w,
                        height: full_h,
                        dirty_x: x,
                        dirty_y: y,
                        dirty_w: w,
                        dirty_h: h,
                        render_ms: t0.elapsed().as_millis() as u32,
                        png,
                        mobile,
                        challenge_active,
                        challenge_box,
                    }
                }
            }
            BandDirtyKind::SubRects { rects } => {
                let expected_len = (full_w as usize)
                    .saturating_mul(full_h as usize)
                    .saturating_mul(4);
                let has_valid_shadow =
                    self.live_stream
                        .shadow_rgba
                        .as_ref()
                        .is_some_and(|(sw, sh, buf)| {
                            *sw == full_w && *sh == full_h && buf.len() == expected_len
                        });
                let mut min_x = full_w;
                let mut min_y = full_h;
                let mut max_x = 0u32;
                let mut max_y = 0u32;
                if has_valid_shadow {
                    let (_, _, shadow) = self.live_stream.shadow_rgba.as_mut().expect("checked");
                    for r in &rects {
                        if r.w == 0 || r.h == 0 {
                            continue;
                        }
                        patch_subrect_rgba(shadow, full_w, full_h, r.x, r.y, r.w, r.h, &r.rgba);
                        min_x = min_x.min(r.x);
                        min_y = min_y.min(r.y);
                        max_x = max_x.max(r.x.saturating_add(r.w).min(full_w));
                        max_y = max_y.max(r.y.saturating_add(r.h).min(full_h));
                    }
                    if max_x <= min_x || max_y <= min_y {
                        LiveDiffPayload {
                            unchanged: true,
                            url,
                            width: full_w,
                            height: full_h,
                            dirty_x: 0,
                            dirty_y: 0,
                            dirty_w: 0,
                            dirty_h: 0,
                            render_ms: t0.elapsed().as_millis() as u32,
                            png: Vec::new(),
                            mobile,
                            challenge_active,
                            challenge_box,
                        }
                    } else {
                        let ux = min_x;
                        let uy = min_y;
                        let uw = max_x - min_x;
                        let uh = max_y - min_y;
                        let crop = crop_rgba_rect(shadow, full_w, ux, uy, uw, uh);
                        let png = encode_png_rgba_fastest(uw, uh, &crop)
                            .map_err(|e| format!("live multi-rect png encode failed: {e}"))?;
                        LiveDiffPayload {
                            unchanged: false,
                            url,
                            width: full_w,
                            height: full_h,
                            dirty_x: ux,
                            dirty_y: uy,
                            dirty_w: uw,
                            dirty_h: uh,
                            render_ms: t0.elapsed().as_millis() as u32,
                            png,
                            mobile,
                            challenge_active,
                            challenge_box,
                        }
                    }
                } else {
                    diff_state.reset();
                    let Some((full_frame, _)) =
                        self.page.inner.viewport_band_frame(sx, sy, (vw, vh))
                    else {
                        return Err("live multi-rect fallback viewport frame unavailable".into());
                    };
                    self.live_stream.shadow_rgba =
                        Some((full_frame.width, full_frame.height, full_frame.rgba.clone()));
                    let png = encode_png_rgba_fastest(
                        full_frame.width,
                        full_frame.height,
                        &full_frame.rgba,
                    )
                    .map_err(|e| format!("live multi-rect full png encode failed: {e}"))?;
                    LiveDiffPayload {
                        unchanged: false,
                        url,
                        width: full_frame.width,
                        height: full_frame.height,
                        dirty_x: 0,
                        dirty_y: 0,
                        dirty_w: full_frame.width,
                        dirty_h: full_frame.height,
                        render_ms: t0.elapsed().as_millis() as u32,
                        png,
                        mobile,
                        challenge_active,
                        challenge_box,
                    }
                }
            }
            BandDirtyKind::ScrollShift {
                shift_x,
                shift_y,
                strips,
            } => {
                let expected_len = (full_w as usize)
                    .saturating_mul(full_h as usize)
                    .saturating_mul(4);
                let has_valid_shadow =
                    self.live_stream
                        .shadow_rgba
                        .as_ref()
                        .is_some_and(|(sw, sh, buf)| {
                            *sw == full_w && *sh == full_h && buf.len() == expected_len
                        });
                if has_valid_shadow {
                    let (_, _, shadow) = self.live_stream.shadow_rgba.as_mut().expect("checked");
                    shift_rgba_buffer(shadow, full_w, full_h, shift_x, shift_y);
                    for strip in &strips {
                        patch_subrect_rgba(
                            shadow,
                            full_w,
                            full_h,
                            strip.x,
                            strip.y,
                            strip.w,
                            strip.h,
                            &strip.rgba,
                        );
                    }
                    let png = encode_png_rgba_fastest(full_w, full_h, shadow)
                        .map_err(|e| format!("live scroll-shift png encode failed: {e}"))?;
                    LiveDiffPayload {
                        unchanged: false,
                        url,
                        width: full_w,
                        height: full_h,
                        dirty_x: 0,
                        dirty_y: 0,
                        dirty_w: full_w,
                        dirty_h: full_h,
                        render_ms: t0.elapsed().as_millis() as u32,
                        png,
                        mobile,
                        challenge_active,
                        challenge_box,
                    }
                } else {
                    // Shadow buffer missing or resized — fall back to a clean full frame.
                    diff_state.reset();
                    let Some((refreshed, _)) =
                        self.page
                            .inner
                            .viewport_band_frame_diff(sx, sy, (vw, vh), &mut diff_state)
                    else {
                        self.live_stream.diff_state = Some(diff_state);
                        return Err("page has no live renderable runtime".to_string());
                    };
                    match refreshed.kind {
                        BandDirtyKind::Full { rgba } => {
                            let rw = refreshed.full_width.max(1);
                            let rh = refreshed.full_height.max(1);
                            let png = encode_png_rgba_fastest(rw, rh, &rgba)
                                .map_err(|e| format!("live fallback png encode failed: {e}"))?;
                            self.live_stream.shadow_rgba = Some((rw, rh, rgba));
                            LiveDiffPayload {
                                unchanged: false,
                                url,
                                width: rw,
                                height: rh,
                                dirty_x: 0,
                                dirty_y: 0,
                                dirty_w: rw,
                                dirty_h: rh,
                                render_ms: t0.elapsed().as_millis() as u32,
                                png,
                                mobile,
                                challenge_active,
                                challenge_box,
                            }
                        }
                        _ => LiveDiffPayload {
                            unchanged: true,
                            url,
                            width: full_w,
                            height: full_h,
                            dirty_x: 0,
                            dirty_y: 0,
                            dirty_w: 0,
                            dirty_h: 0,
                            render_ms: t0.elapsed().as_millis() as u32,
                            png: Vec::new(),
                            mobile,
                            challenge_active,
                            challenge_box,
                        },
                    }
                }
            }
            BandDirtyKind::GpuResident { .. } => LiveDiffPayload {
                unchanged: true,
                url,
                width: full_w,
                height: full_h,
                dirty_x: 0,
                dirty_y: 0,
                dirty_w: 0,
                dirty_h: 0,
                render_ms: t0.elapsed().as_millis() as u32,
                png: Vec::new(),
                mobile,
                challenge_active,
                challenge_box,
            },
        };

        self.live_stream.diff_state = Some(diff_state);
        Ok(payload)
    }

    /// Lightweight cached challenge / visible verification-box detection.
    /// Avoids running JS on static polls (O(1) key check on `(realm_gen,
    /// dom_epoch, net_events, url)`) and throttles DOM re-probes during rapid
    /// 25 FPS drags so real-time input stays lag-free.
    #[cfg(feature = "screenshot")]
    fn detect_live_challenge(&mut self, url: &str, force: bool) -> (bool, Option<[f32; 4]>) {
        let realm_gen = self.page.inner.realm_gen();
        let dom_epoch = self.page.inner.dom_epoch();
        let net_len = self.page.inner.navigation_record().events.len();

        let same_full_key =
            self.live_stream
                .challenge_cache_key
                .as_ref()
                .is_some_and(|(rg, de, nl, u)| {
                    *rg == realm_gen && *de == dom_epoch && *nl == net_len && u == url
                });
        if same_full_key && !force {
            return (
                self.live_stream.challenge_active,
                self.live_stream.challenge_box,
            );
        }

        let nav_changed = self
            .live_stream
            .challenge_cache_key
            .as_ref()
            .is_none_or(|(rg, _, _, u)| *rg != realm_gen || u != url);
        if !force
            && !nav_changed
            && self
                .live_stream
                .challenge_last_probe
                .is_some_and(|t| t.elapsed() < CHALLENGE_REPROBE_MIN_INTERVAL)
        {
            return (
                self.live_stream.challenge_active,
                self.live_stream.challenge_box,
            );
        }

        let record = self.page.inner.navigation_record();
        let events = &record.events;
        let body_of = |rid: &str| self.page.inner.get_response_body(rid);
        let rows = crate::har::challenge_rows(events, &body_of);
        let mut active = !rows.is_empty() || crate::har::challenge_kind(url).is_some();

        let (dom_active, box_rect) = if self.page.inner.has_js() {
            probe_visible_challenge_box(&mut self.page.inner)
        } else {
            (false, None)
        };
        if dom_active {
            active = true;
        }

        self.live_stream.challenge_cache_key =
            Some((realm_gen, dom_epoch, net_len, url.to_string()));
        self.live_stream.challenge_last_probe = Some(std::time::Instant::now());
        self.live_stream.challenge_active = active;
        self.live_stream.challenge_box = box_rect;
        (active, box_rect)
    }
}

/// Fast single-pass DOM + 1-level same-origin iframe check for a visible
/// challenge/slider/CAPTCHA card bounding rect (`[x, y, w, h]`).
#[cfg(feature = "screenshot")]
fn probe_visible_challenge_box(
    page: &mut diting::diting_browser::Page,
) -> (bool, Option<[f32; 4]>) {
    const PROBE: &str = r#"(function(){
      var SEL = '[id*="nc_1"],[class*="nc-container"],[class*="nc_wrapper"],[id*="baxia"],[class*="baxia-dialog"],[class*="geetest"],[id*="geetest"],[class*="slideverify"],[id*="slideverify"],[class*="slider-verify"],[class*="secsdk-captcha"],[class*="tcaptcha"],[class*="滑块"],[id*="滑块"],.g-recaptcha,.h-captcha,.cf-turnstile,iframe[src*="captcha"],iframe[src*="punish"],iframe[src*="turnstile"],iframe[src*="geetest"],iframe[src*="baxia"],iframe[src*="recaptcha"],iframe[src*="hcaptcha"],iframe[src*="challenge"],iframe[src*="arkose"],iframe[src*="funcaptcha"]';
      var TITLE_TXT = /(验证码拦截|安全验证|人机验证|行为验证|Just a moment|Attention Required)/i;
      var vw = window.innerWidth || 1280, vh = window.innerHeight || 720;
      var best = null, bestScore = -1, found = false;
      function consider(el, offX, offY) {
        try {
          var cs = getComputedStyle(el);
          if (cs && (cs.display === 'none' || cs.visibility === 'hidden' || Number(cs.opacity) === 0)) return;
          var r = el.getBoundingClientRect();
          if (!r || r.width < 24 || r.height < 20) return;
          found = true;
          var w = Math.round(r.width), h = Math.round(r.height);
          var fullPage = (w >= vw * 0.95 && h >= vh * 0.95);
          var score = (fullPage ? 0 : 10000000) + Math.min(w * h, 1000000);
          if (score > bestScore) {
            bestScore = score;
            best = [Math.round(r.left + offX), Math.round(r.top + offY), w, h];
          }
        } catch (e) {}
      }
      function scan(doc, offX, offY, depth) {
        if (!doc || depth > 1) return;
        try { if (TITLE_TXT.test(String(doc.title || ''))) found = true; } catch (e) {}
        try {
          var els = doc.querySelectorAll(SEL);
          for (var i = 0; i < els.length && i < 10; i++) consider(els[i], offX, offY);
        } catch (e) {}
        if (depth === 0) {
          try {
            var __c = globalThis.__diting_cdp;
            var frames = doc.querySelectorAll('iframe');
            for (var k = 0; k < frames.length && k < 12; k++) {
              var fr = frames[k], idoc = null;
              try {
                var fh = (__c && typeof __c.iframeHandles === 'function') ? __c.iframeHandles(fr, false) : null;
                idoc = (fh && fh.doc) || null;
              } catch (e) {}
              if (!idoc) {
                try { idoc = fr.contentDocument; } catch (e) {}
              }
              if (!idoc) continue;
              var fx = offX, fy = offY;
              try {
                var br = fr.getBoundingClientRect();
                if (br) { fx += br.left; fy += br.top; }
              } catch (e) {}
              scan(idoc, fx, fy, 1);
            }
          } catch (e) {}
        }
      }
      scan(document, 0, 0, 0);
      return JSON.stringify({ active: found, box: best });
    })()"#;

    let Ok(val) =
        page.evaluate_with_timeout_privileged_result(PROBE, std::time::Duration::from_millis(120))
    else {
        return (false, None);
    };
    let Some(raw) = val.as_str() else {
        return (false, None);
    };
    let Ok(parsed) = serde_json::from_str::<serde_json::Value>(raw) else {
        return (false, None);
    };
    let active = parsed
        .get("active")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let box_rect = parsed.get("box").and_then(|v| {
        let arr = v.as_array()?;
        if arr.len() != 4 {
            return None;
        }
        let x = arr[0].as_f64()? as f32;
        let y = arr[1].as_f64()? as f32;
        let w = arr[2].as_f64()? as f32;
        let h = arr[3].as_f64()? as f32;
        (x.is_finite() && y.is_finite() && w.is_finite() && h.is_finite() && w >= 24.0 && h >= 20.0)
            .then_some([x, y, w, h])
    });
    (active, box_rect)
}

#[cfg(feature = "screenshot")]
fn crop_rgba_rect(buf: &[u8], full_w: u32, ux: u32, uy: u32, uw: u32, uh: u32) -> Vec<u8> {
    let mut crop = Vec::with_capacity((uw as usize).saturating_mul(uh as usize).saturating_mul(4));
    let stride = (full_w as usize).saturating_mul(4);
    let row_bytes = (uw as usize).saturating_mul(4);
    for row in uy..uy.saturating_add(uh) {
        let start = (row as usize)
            .saturating_mul(stride)
            .saturating_add((ux as usize).saturating_mul(4));
        if start + row_bytes <= buf.len() {
            crop.extend_from_slice(&buf[start..start + row_bytes]);
        }
    }
    crop
}

#[cfg(feature = "screenshot")]
fn diff_rgba_dirty_rect(prev: &[u8], curr: &[u8], w: u32, h: u32) -> Option<(u32, u32, u32, u32)> {
    let fw = w as usize;
    let fh = h as usize;
    let stride = fw.checked_mul(4)?;
    let expected = fh.checked_mul(stride)?;
    if prev.len() < expected || curr.len() < expected || fw == 0 || fh == 0 {
        return Some((0, 0, w, h));
    }
    let mut min_x = fw;
    let mut min_y = fh;
    let mut max_x = 0usize;
    let mut max_y = 0usize;
    for y in 0..fh {
        let row_start = y * stride;
        let p_row = &prev[row_start..row_start + stride];
        let c_row = &curr[row_start..row_start + stride];
        if p_row == c_row {
            continue;
        }
        if y < min_y {
            min_y = y;
        }
        max_y = y + 1;
        let mut x0 = 0usize;
        while x0 < fw {
            let off = x0 * 4;
            if p_row[off..off + 4] != c_row[off..off + 4] {
                break;
            }
            x0 += 1;
        }
        let mut x1 = fw;
        while x1 > x0 {
            let off = (x1 - 1) * 4;
            if p_row[off..off + 4] != c_row[off..off + 4] {
                break;
            }
            x1 -= 1;
        }
        if x0 < min_x {
            min_x = x0;
        }
        if x1 > max_x {
            max_x = x1;
        }
    }
    if max_x <= min_x || max_y <= min_y {
        None
    } else {
        Some((
            min_x as u32,
            min_y as u32,
            (max_x - min_x) as u32,
            (max_y - min_y) as u32,
        ))
    }
}

#[cfg(feature = "screenshot")]
#[allow(clippy::too_many_arguments)]
fn patch_subrect_rgba(
    dst: &mut [u8],
    full_w: u32,
    full_h: u32,
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    src: &[u8],
) {
    let fw = full_w as usize;
    let fh = full_h as usize;
    let ux = x as usize;
    let uy = y as usize;
    let uw = w as usize;
    let uh = h as usize;
    if uw == 0 || uh == 0 || ux >= fw || uy >= fh {
        return;
    }
    let copy_w = uw.min(fw - ux);
    let copy_h = uh.min(fh - uy);
    let dst_stride = fw.saturating_mul(4);
    let src_stride = uw.saturating_mul(4);
    let copy_bytes = copy_w.saturating_mul(4);
    for row in 0..copy_h {
        let s0 = row.saturating_mul(src_stride);
        let d0 = (uy + row).saturating_mul(dst_stride) + ux.saturating_mul(4);
        if s0 + copy_bytes <= src.len() && d0 + copy_bytes <= dst.len() {
            dst[d0..d0 + copy_bytes].copy_from_slice(&src[s0..s0 + copy_bytes]);
        }
    }
}

#[cfg(feature = "screenshot")]
fn shift_rgba_buffer(buf: &mut [u8], full_w: u32, full_h: u32, shift_x: i32, shift_y: i32) {
    if shift_x == 0 && shift_y == 0 {
        return;
    }
    let w = full_w as usize;
    let h = full_h as usize;
    let stride = w.saturating_mul(4);
    let abs_x = shift_x.unsigned_abs() as usize;
    let abs_y = shift_y.unsigned_abs() as usize;
    if abs_x >= w || abs_y >= h || buf.len() < h.saturating_mul(stride) {
        return;
    }
    let abs_bytes = abs_x.saturating_mul(4);
    let copy_len = stride - abs_bytes;
    let mut copy_row = |src_y: usize, dst_y: usize| {
        let src_row = src_y * stride;
        let dst_row = dst_y * stride;
        if shift_x >= 0 {
            buf.copy_within(src_row..src_row + copy_len, dst_row + abs_bytes);
        } else {
            buf.copy_within(src_row + abs_bytes..src_row + stride, dst_row);
        }
    };
    if shift_y > 0 {
        for dst_y in (abs_y..h).rev() {
            copy_row(dst_y - abs_y, dst_y);
        }
    } else {
        for dst_y in 0..(h - abs_y) {
            copy_row(dst_y + abs_y, dst_y);
        }
    }
}
