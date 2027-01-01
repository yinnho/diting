//! Per-surface reactive UI compositor session running on a dedicated `!Send`
//! V8/Tokio `LocalSet` thread.
//!
//! Architecture:
//! - Isolated `BrowserContext` + `Page` per surface (never shares cookies,
//!   cache, or V8 isolate with the HTTP server face).
//! - Reactive 0%-idle-CPU event loop: parks exclusively on `cmd_rx.recv()`
//!   when no timers, CSS animations, or async ops are armed.
//! - Coalesces back-to-back `touch move` bursts and caps animated frame
//!   emission at 60 FPS (16ms), while always flushing discrete taps, theme
//!   updates, text input, reloads, and burst-end frames promptly.
//! - Enforces offline sandbox + canonical `file://` root jail, strict V8 heap
//!   cap (`oom`), and strict load/interaction watchdogs (`js_timeout`).

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

use diting::diting_browser::{BrowserContext, Page as InnerPage};
use diting::diting_js::{NativeInputOp, NativeMouseKind};
use tokio::sync::mpsc;

use super::host_bridge::{HostBridge, HostBridgeMessage};
use super::ime::{ImeTracker, ImeTransition};
use super::input_map::{
    ActiveTouchTracker, build_key_events, build_mouse_event, build_touch_op,
    coalesce_touch_move_burst, is_mouse_move, is_timeout_error, is_touch_move, write_band_kind,
};
pub(crate) use super::media_loader::resolve_entry_and_root;
use super::media_loader::{
    DEFAULT_MEDIA_LRU_BYTES, MAX_SESSION_CANVAS_IMAGE_BYTES, MediaLoader, canonicalize_media_roots,
    canvas_images_resident_bytes, is_managed_media_url,
};
#[cfg(unix)]
use super::shm::ShmSurface;
use super::shm::{
    ChannelFrameSink, FramePatch, FrameSink, SLOT_RELEASE_SAFETY_TIMEOUT, SlotSyncState,
};
pub use super::{ClientCommand, CompositorEvent, DmaBufWireInfo, OpenParams, SessionCmd};

const FRAME_INTERVAL: Duration = Duration::from_micros(16_667);
const RAF_EARLY_PUBLISH_MIN_ELAPSED: Duration = Duration::from_millis(14);
const RAF_EARLY_PUBLISH_LEAD: Duration = Duration::from_millis(2);
const DEFAULT_WATCHDOG_LOAD_MS: u64 = 200;
const DEFAULT_WATCHDOG_INTERACT_MS: u64 = 100;
const DEFAULT_WATCHDOG_MAX_CONSECUTIVE: u32 = 3;

/// Handle to a running UI surface worker thread owned by one UDS connection.
pub struct SurfaceHandle {
    session: String,
    cmd_tx: Option<mpsc::UnboundedSender<SessionCmd>>,
    join: Option<std::thread::JoinHandle<()>>,
}

enum SinkKind {
    #[cfg(unix)]
    Shm,
    Channel(mpsc::Sender<FramePatch>),
    #[cfg(test)]
    Custom(Box<dyn FrameSink + Send>),
}

impl SurfaceHandle {
    /// Spawn a dedicated worker thread with the V8 stack budget backed by a
    /// POSIX SHM surface (Unix UDS compositor face).
    #[cfg(unix)]
    pub fn spawn(
        params: OpenParams,
        event_tx: mpsc::Sender<CompositorEvent>,
    ) -> Result<Self, String> {
        Self::spawn_inner(params, event_tx, SinkKind::Shm)
    }

    /// Spawn a dedicated worker thread backed by a cross-platform in-memory
    /// [`ChannelFrameSink`] that emits one [`FramePatch`] strictly before each
    /// matching [`CompositorEvent::FrameReady`].
    pub fn spawn_channel(
        params: OpenParams,
        event_tx: mpsc::Sender<CompositorEvent>,
        patch_tx: mpsc::Sender<FramePatch>,
    ) -> Result<Self, String> {
        Self::spawn_inner(params, event_tx, SinkKind::Channel(patch_tx))
    }

    #[cfg(test)]
    pub(crate) fn spawn_with_sink(
        params: OpenParams,
        event_tx: mpsc::Sender<CompositorEvent>,
        sink: Box<dyn FrameSink + Send>,
    ) -> Result<Self, String> {
        Self::spawn_inner(params, event_tx, SinkKind::Custom(sink))
    }

    fn spawn_inner(
        params: OpenParams,
        event_tx: mpsc::Sender<CompositorEvent>,
        sink_kind: SinkKind,
    ) -> Result<Self, String> {
        let session = params.session.clone();
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let thread_name = format!("ui-surface-{}", super::shm::sanitize_session_name(&session));
        let join = std::thread::Builder::new()
            .name(thread_name)
            .stack_size(crate::server::v8_stack_size())
            .spawn(move || {
                let rt = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .max_blocking_threads(8)
                    .build()
                {
                    Ok(rt) => rt,
                    Err(err) => {
                        let _ = event_tx.try_send(CompositorEvent::Error {
                            session: params.session,
                            code: "load_error",
                            message: format!("failed to build surface runtime: {err}"),
                        });
                        return;
                    }
                };
                let _audio_guard = super::host_bridge::install_session_audio_host(
                    params.session.clone(),
                    event_tx.clone(),
                );
                let local = tokio::task::LocalSet::new();
                rt.block_on(
                    local.run_until(run_surface_worker(params, cmd_rx, event_tx, sink_kind)),
                );
                drop(_audio_guard);
                diting::diting_js::clear_thread_caches();
                crate::release_mem::release_to_os();
            })
            .map_err(|e| format!("failed to spawn UI surface thread: {e}"))?;

        Ok(Self {
            session,
            cmd_tx: Some(cmd_tx),
            join: Some(join),
        })
    }

    #[cfg(unix)]
    pub fn session_id(&self) -> &str {
        &self.session
    }

    pub fn send(&self, cmd: SessionCmd) -> bool {
        self.cmd_tx.as_ref().is_some_and(|tx| tx.send(cmd).is_ok())
    }

    /// Ask the worker thread to tear down immediately and await thread exit so
    /// the SHM file and V8 isolate are reclaimed before returning.
    pub async fn shutdown(mut self) {
        if let Some(tx) = self.cmd_tx.take() {
            let _ = tx.send(SessionCmd::Close);
        }
        if let Some(join) = self.join.take() {
            let _ = tokio::task::spawn_blocking(move || {
                let _ = join.join();
            })
            .await;
        }
    }
}

impl Drop for SurfaceHandle {
    fn drop(&mut self) {
        if let Some(tx) = self.cmd_tx.take() {
            let _ = tx.send(SessionCmd::Close);
        }
    }
}

struct SurfaceConfig {
    session: String,
    entry_url: String,
    width: u32,
    height: u32,
    interact_timeout_ms: u64,
    watchdog_max_consecutive: u32,
    heap_cap_mb: usize,
    heap_cap_bytes: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HealthOutcome {
    Healthy,
    SoftTimeout,
    Fatal,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FrameSig {
    realm_gen: u64,
    dom_epoch: u64,
    layout_rev: u64,
    scroll_gen: u64,
    scroll_x_bits: u32,
    scroll_y_bits: u32,
    width: u32,
    height: u32,
}

struct SurfaceSession {
    cfg: SurfaceConfig,
    page: crate::page::Page,
    sink: Box<dyn FrameSink>,
    band_diff: diting::diting_js::ops::BandDiffState,
    #[cfg(all(any(target_os = "linux", target_os = "android"), feature = "gpu"))]
    zero_copy_gpu_surface: Option<diting::diting_gpu::GpuSurfaceId>,
    bridge: HostBridge,
    ime: ImeTracker,
    media_loader: MediaLoader,
    event_tx: mpsc::Sender<CompositorEvent>,
    event_closed: bool,
    dropped_control_events: u32,
    frame_seq: u64,
    last_painted_sig: Option<FrameSig>,
    last_frame_at: Instant,
    next_frame_at: Instant,
    pending_frame_flush: bool,
    backpressure_retry_at: Option<Instant>,
    slot_sync: SlotSyncState,
    deferred_publish: Option<(bool, bool)>,
    active_touches: ActiveTouchTracker,
    mouse_buttons_mask: u64,
    consecutive_js_timeouts: u32,
    gesture_had_timeout: bool,
}

impl SurfaceSession {
    fn advance_frame_clock(&mut self, frame_start: Instant) {
        self.last_frame_at = frame_start;
        let phase = self.next_frame_at + FRAME_INTERVAL;
        self.next_frame_at = if phase > frame_start {
            phase
        } else {
            frame_start + FRAME_INTERVAL
        };
    }

    fn emit(&mut self, ev: CompositorEvent) {
        match self.event_tx.try_send(ev) {
            Ok(()) => {
                self.dropped_control_events = 0;
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {
                self.event_closed = true;
            }
            Err(mpsc::error::TrySendError::Full(ev)) => {
                if matches!(ev, CompositorEvent::FrameReady { .. }) {
                    self.pending_frame_flush = true;
                    self.backpressure_retry_at = Some(Instant::now() + FRAME_INTERVAL);
                } else {
                    self.dropped_control_events = self.dropped_control_events.saturating_add(1);
                    tracing::warn!(
                        session = %self.cfg.session,
                        dropped = self.dropped_control_events,
                        "ui-compositor: client event queue full; dropping control event"
                    );
                    if self.dropped_control_events >= 16
                        || matches!(ev, CompositorEvent::Error { .. })
                    {
                        self.event_closed = true;
                    }
                }
            }
        }
    }

    fn emit_error(&mut self, code: &'static str, message: impl Into<String>) {
        self.emit(CompositorEvent::Error {
            session: self.cfg.session.clone(),
            code,
            message: message.into(),
        });
    }

    fn blocked_slot_unblock_at(&self, now: Instant) -> Option<Instant> {
        let slot = self.sink.next_slot_index()?;
        self.slot_sync.blocked_until(slot, now)
    }

    fn defer_publish(&mut self, force_raster: bool, force_emit: bool) {
        let (pr, pe) = self.deferred_publish.unwrap_or((false, false));
        self.deferred_publish = Some((pr || force_raster, pe || force_emit));
    }

    fn current_frame_sig(&self) -> FrameSig {
        let (sx, sy) = self.page.inner.scroll_offset();
        FrameSig {
            realm_gen: self.page.inner.realm_gen(),
            dom_epoch: self.page.inner.dom_epoch(),
            layout_rev: self.page.inner.layout_rev(),
            scroll_gen: self.page.inner.scroll_gen(),
            scroll_x_bits: sx.to_bits(),
            scroll_y_bits: sy.to_bits(),
            width: self.cfg.width,
            height: self.cfg.height,
        }
    }

    /// Check OOM BEFORE `js_timeout` because a strict heap-cap termination sets
    /// `heap_guard_strikes() > 0` while unwinding execution. Accounts for both
    /// V8 heap/external bytes and resident `st.canvas_images` RGBA buffers.
    fn check_oom(&mut self) -> Option<String> {
        let strikes = self.page.inner.heap_guard_strikes();
        if strikes > 0 {
            return Some(format!(
                "V8 heap limit exceeded ({strikes} strike(s), cap {} MiB)",
                self.cfg.heap_cap_mb
            ));
        }
        let v8_used = self.page.inner.heap_used_plus_external_bytes();
        let canvas_bytes = canvas_images_resident_bytes(&self.page);
        let total_used = v8_used.saturating_add(canvas_bytes);
        if total_used > self.cfg.heap_cap_bytes {
            return Some(format!(
                "session memory (V8 {v8_used} B + images {canvas_bytes} B = {total_used} B) exceeded cap ({} bytes)",
                self.cfg.heap_cap_bytes
            ));
        }
        None
    }

    /// Enforce heap cap and watchdog soft isolation after any JS turn.
    ///
    /// A single watchdog timeout terminates only the runaway JS turn (V8
    /// `cancel_terminate_execution` runs inside `disarm_watchdog`) and emits a
    /// non-fatal `js_warning` while keeping the session, DOM, SHM, and UDS
    /// connection alive. Once `consecutive_js_timeouts` reaches
    /// `watchdog_max_consecutive`, a fatal `error` is emitted instead.
    fn check_health(
        &mut self,
        task: &str,
        op_err: Option<&str>,
        reset_on_success: bool,
    ) -> HealthOutcome {
        if let Some(oom_msg) = self.check_oom() {
            self.emit_error("oom", oom_msg);
            return HealthOutcome::Fatal;
        }
        let timeout_msg = self.page.inner.take_script_timeout_error().or_else(|| {
            op_err
                .filter(|err| is_timeout_error(err))
                .map(str::to_string)
        });
        if let Some(msg) = timeout_msg {
            self.consecutive_js_timeouts = self.consecutive_js_timeouts.saturating_add(1);
            if self.consecutive_js_timeouts < self.cfg.watchdog_max_consecutive {
                self.emit(CompositorEvent::JsWarning {
                    session: self.cfg.session.clone(),
                    code: "js_timeout",
                    task: task.to_string(),
                    message: msg,
                    consecutive: self.consecutive_js_timeouts,
                    max_consecutive: self.cfg.watchdog_max_consecutive,
                });
                return HealthOutcome::SoftTimeout;
            }
            self.emit_error("js_timeout", msg);
            return HealthOutcome::Fatal;
        }
        if reset_on_success {
            self.consecutive_js_timeouts = 0;
        }
        HealthOutcome::Healthy
    }

    fn sync_media_images(&mut self) {
        let _ = self
            .media_loader
            .sync_dom_images(&self.page, self.cfg.width as f32);
        #[cfg(test)]
        super::media_loader::record_test_session_stats(
            &self.cfg.session,
            self.media_loader
                .test_stats(&self.page, self.page.inner.watchdog_fired_total()),
        );
    }

    fn drain_host_bridge(&mut self) {
        for msg in self.bridge.drain_messages(&mut self.page) {
            match msg {
                HostBridgeMessage::Call { id, method, params } => {
                    self.emit(CompositorEvent::HostCall {
                        session: self.cfg.session.clone(),
                        id,
                        method,
                        params,
                    });
                }
                HostBridgeMessage::Toast { message } => {
                    self.emit(CompositorEvent::Toast {
                        session: self.cfg.session.clone(),
                        message,
                    });
                }
                HostBridgeMessage::CloseRequest => {
                    self.emit(CompositorEvent::CloseRequest {
                        session: self.cfg.session.clone(),
                    });
                }
            }
        }
    }

    fn sync_ime(&mut self) {
        if let Some(transition) = self.ime.sync(&self.page) {
            match transition {
                ImeTransition::Focus {
                    rect,
                    input_type,
                    value,
                } => {
                    self.emit(CompositorEvent::ImeFocus {
                        session: self.cfg.session.clone(),
                        rect,
                        input_type,
                        value,
                    });
                }
                ImeTransition::Blur => {
                    self.emit(CompositorEvent::ImeBlur {
                        session: self.cfg.session.clone(),
                    });
                }
            }
        }
    }

    /// Rasterize only the dirty display-list sub-rect or scroll-shift strips
    /// for the current viewport and publish changed rows to the [`FrameSink`].
    async fn render_and_publish(
        &mut self,
        force_raster: bool,
        force_emit: bool,
    ) -> Result<bool, String> {
        if self.event_tx.is_closed() {
            self.event_closed = true;
            return Ok(false);
        }
        let now = Instant::now();
        if self.blocked_slot_unblock_at(now).is_some() {
            self.defer_publish(force_raster, force_emit);
            return Ok(false);
        }
        if self.event_tx.capacity() == 0 {
            self.pending_frame_flush = true;
            self.backpressure_retry_at = Some(now + FRAME_INTERVAL);
            return Ok(false);
        }

        self.page.inner.sync_canvas_bitmaps();
        let sig = self.current_frame_sig();
        if !force_raster && !force_emit && self.last_painted_sig == Some(sig) {
            if self.sink.has_pending_backpressure_frame() {
                let permit = match self.event_tx.try_reserve() {
                    Ok(p) => p,
                    Err(mpsc::error::TrySendError::Full(())) => {
                        self.backpressure_retry_at = Some(Instant::now() + FRAME_INTERVAL);
                        return Ok(false);
                    }
                    Err(mpsc::error::TrySendError::Closed(())) => {
                        self.event_closed = true;
                        return Ok(false);
                    }
                };
                let fw = self
                    .sink
                    .flush_pending_backpressure_frame()
                    .map_err(|e| format!("frame write failed: {e}"))?;
                if let Some(write) = fw {
                    self.frame_seq += 1;
                    let published_at = Instant::now();
                    self.backpressure_retry_at = None;
                    if let Some(slot) = write.slot {
                        self.slot_sync.mark_published(slot, published_at);
                    }
                    permit.send(CompositorEvent::FrameReady {
                        session: self.cfg.session.clone(),
                        seq: self.frame_seq,
                        dirty: write.dirty,
                        dirty_rects: write.dirty_rects,
                        slot: write.slot,
                        render_ms: 0,
                    });
                    self.advance_frame_clock(published_at);
                    return Ok(true);
                }
                if self.sink.has_pending_backpressure_frame() {
                    self.backpressure_retry_at = Some(Instant::now() + FRAME_INTERVAL);
                }
            }
            return Ok(false);
        }

        let t0 = Instant::now();
        self.page.inner.load_demanded_css_background_images().await;
        self.page.inner.load_demanded_css_resources().await;

        let (sx, sy) = self.page.inner.scroll_offset();
        let viewport = (self.cfg.width as f32, self.cfg.height as f32);
        if force_emit {
            self.band_diff.reset();
        }
        let Some((mut diff, missing)) =
            self.page
                .inner
                .viewport_band_frame_diff(sx, sy, viewport, &mut self.band_diff)
        else {
            return Ok(false);
        };
        let remote_missing: Vec<String> = missing
            .into_iter()
            .filter(|url| !is_managed_media_url(url))
            .collect();
        if !remote_missing.is_empty() {
            self.page.inner.fetch_band_images(remote_missing).await;
            self.band_diff.reset();
            if let Some((refetched, _)) =
                self.page
                    .inner
                    .viewport_band_frame_diff(sx, sy, viewport, &mut self.band_diff)
            {
                diff = refetched;
            }
        }

        let permit = match self.event_tx.try_reserve() {
            Ok(p) => p,
            Err(mpsc::error::TrySendError::Full(())) => {
                self.band_diff.recycle_kind(diff.kind);
                self.pending_frame_flush = true;
                self.backpressure_retry_at = Some(Instant::now() + FRAME_INTERVAL);
                return Ok(false);
            }
            Err(mpsc::error::TrySendError::Closed(())) => {
                self.band_diff.recycle_kind(diff.kind);
                self.event_closed = true;
                return Ok(false);
            }
        };

        let is_incremental = !matches!(
            diff.kind,
            diting::diting_js::ops::BandDirtyKind::Unchanged
                | diting::diting_js::ops::BandDirtyKind::Full { .. }
        );
        let mut write_res = write_band_kind(&mut *self.sink, &diff.kind, force_emit);
        self.band_diff.recycle_kind(diff.kind);
        if let Err(ref partial_err) = write_res
            && is_incremental
        {
            tracing::warn!(
                session = %self.cfg.session,
                "ui-compositor: incremental frame publish failed ({partial_err}); resetting band diff for full repaint"
            );
            self.band_diff.reset();
            if let Some((full_diff, _)) =
                self.page
                    .inner
                    .viewport_band_frame_diff(sx, sy, viewport, &mut self.band_diff)
            {
                write_res = match &full_diff.kind {
                    diting::diting_js::ops::BandDirtyKind::Full { rgba } => {
                        self.sink.write_full_rgba(rgba)
                    }
                    other => write_band_kind(&mut *self.sink, other, false),
                };
                #[cfg(all(any(target_os = "linux", target_os = "android"), feature = "gpu"))]
                if write_res.is_err()
                    && matches!(
                        full_diff.kind,
                        diting::diting_js::ops::BandDirtyKind::GpuResident { .. }
                    )
                {
                    let saved_sid = self.zero_copy_gpu_surface;
                    self.band_diff.set_zero_copy_gpu_surface(None);
                    self.band_diff.reset();
                    if let Some((cpu_diff, _)) = self.page.inner.viewport_band_frame_diff(
                        sx,
                        sy,
                        viewport,
                        &mut self.band_diff,
                    ) {
                        if let diting::diting_js::ops::BandDirtyKind::Full { rgba } = &cpu_diff.kind
                        {
                            write_res = self.sink.write_full_rgba(rgba);
                        }
                        self.band_diff.recycle_kind(cpu_diff.kind);
                    }
                    self.band_diff.set_zero_copy_gpu_surface(saved_sid);
                }
                self.band_diff.recycle_kind(full_diff.kind);
            }
        }
        let fw = write_res.map_err(|e| format!("SHM frame write failed: {e}"))?;
        let render_ms = t0.elapsed().as_millis() as u64;
        self.last_painted_sig = Some(sig);

        if let Some(write) = fw {
            self.frame_seq += 1;
            let published_at = Instant::now();
            self.backpressure_retry_at = None;
            if let Some(slot) = write.slot {
                self.slot_sync.mark_published(slot, published_at);
            }
            permit.send(CompositorEvent::FrameReady {
                session: self.cfg.session.clone(),
                seq: self.frame_seq,
                dirty: write.dirty,
                dirty_rects: write.dirty_rects,
                slot: write.slot,
                render_ms,
            });
            self.advance_frame_clock(t0);
            return Ok(true);
        }
        if self.sink.has_pending_backpressure_frame() {
            self.backpressure_retry_at = Some(Instant::now() + FRAME_INTERVAL);
        }
        Ok(false)
    }

    async fn render_throttled(&mut self, force_raster: bool) -> Result<(), String> {
        if Instant::now() >= self.next_frame_at {
            self.pending_frame_flush = false;
            self.render_and_publish(force_raster, false).await?;
        } else {
            self.page.inner.sync_canvas_bitmaps();
            if force_raster || self.last_painted_sig != Some(self.current_frame_sig()) {
                self.pending_frame_flush = true;
            }
        }
        Ok(())
    }

    fn dispatch_checked(
        &mut self,
        task: &str,
        op: &NativeInputOp,
        budget: Duration,
        reset_on_success: bool,
    ) -> HealthOutcome {
        let res = self.page.inner.dispatch_native_input(op, budget);
        self.check_health(
            task,
            res.as_ref().err().map(String::as_str),
            reset_on_success,
        )
    }

    async fn finish_turn(&mut self, throttled: bool, force_raster: bool) -> bool {
        let mt_res = self
            .page
            .inner
            .drain_microtasks(Duration::from_millis(self.cfg.interact_timeout_ms));
        if self.check_health(
            "microtask",
            mt_res.as_ref().err().map(String::as_str),
            false,
        ) == HealthOutcome::Fatal
        {
            return false;
        }
        let anim_raster = self.page.inner.has_active_css_animations()
            && self.page.inner.sync_live_css_animations();
        self.drain_host_bridge();
        self.sync_ime();
        self.sync_media_images();
        if let Some(oom_msg) = self.check_oom() {
            self.emit_error("oom", oom_msg);
            return false;
        }
        let res = if throttled {
            self.render_throttled(force_raster || anim_raster).await
        } else {
            self.pending_frame_flush = false;
            self.render_and_publish(force_raster || anim_raster, false)
                .await
                .map(|_| ())
        };
        if let Err(err) = res {
            self.emit_error("load_error", err);
            return false;
        }
        if let Some(oom_msg) = self.check_oom() {
            self.emit_error("oom", oom_msg);
            return false;
        }
        !self.event_closed
    }

    async fn handle_command(&mut self, cmd: SessionCmd) -> bool {
        let budget = Duration::from_millis(self.cfg.interact_timeout_ms);
        match cmd {
            SessionCmd::Close => return false,
            SessionCmd::Touch { phase, id, x, y } => {
                let Some((op, is_move)) =
                    build_touch_op(&phase, id, x, y, &mut self.active_touches)
                else {
                    tracing::debug!("ui_compositor: ignoring touch phase {phase:?} for id={id}");
                    return true;
                };
                let is_down_or_move = phase == "down" || phase == "move";
                if phase == "down" && self.active_touches.len() == 1 {
                    self.gesture_had_timeout = false;
                }
                let reset = !is_down_or_move && !self.gesture_had_timeout;
                match self.dispatch_checked("touch", &op, budget, reset) {
                    HealthOutcome::Fatal => return false,
                    HealthOutcome::SoftTimeout => {
                        if is_down_or_move {
                            self.gesture_had_timeout = true;
                        }
                    }
                    HealthOutcome::Healthy => {
                        if !is_down_or_move {
                            self.gesture_had_timeout = false;
                        }
                    }
                }
                return self.finish_turn(is_move, false).await;
            }
            SessionCmd::Key {
                phase,
                key,
                code,
                text,
                modifiers,
                repeat,
            } => {
                let Some(events) = build_key_events(
                    &phase,
                    &key,
                    code.as_deref(),
                    text.as_deref(),
                    modifiers,
                    repeat,
                ) else {
                    tracing::debug!("ui_compositor: ignoring unknown key phase {phase:?}");
                    return true;
                };
                let is_down_only = phase.eq_ignore_ascii_case("down");
                let total = events.len();
                for (idx, ev) in events.into_iter().enumerate() {
                    let reset = !is_down_only && idx + 1 == total;
                    match self.dispatch_checked("key", &NativeInputOp::Key(ev), budget, reset) {
                        HealthOutcome::Fatal => return false,
                        HealthOutcome::SoftTimeout => break,
                        HealthOutcome::Healthy => {}
                    }
                }
                return self.finish_turn(false, false).await;
            }
            SessionCmd::Mouse {
                phase,
                x,
                y,
                button,
                buttons,
                click_count,
                modifiers,
            } => {
                let Some(ev) = build_mouse_event(
                    &phase,
                    x,
                    y,
                    button.as_deref(),
                    buttons,
                    click_count,
                    modifiers,
                    &mut self.mouse_buttons_mask,
                ) else {
                    tracing::debug!("ui_compositor: ignoring unknown mouse phase {phase:?}");
                    return true;
                };
                let is_move = matches!(ev.kind, NativeMouseKind::Move);
                let is_down_or_move =
                    matches!(ev.kind, NativeMouseKind::Down | NativeMouseKind::Move);
                if matches!(ev.kind, NativeMouseKind::Down) {
                    self.gesture_had_timeout = false;
                }
                let reset = !is_down_or_move && !self.gesture_had_timeout;
                match self.dispatch_checked("mouse", &NativeInputOp::Mouse(ev), budget, reset) {
                    HealthOutcome::Fatal => return false,
                    HealthOutcome::SoftTimeout => {
                        if is_down_or_move {
                            self.gesture_had_timeout = true;
                        }
                    }
                    HealthOutcome::Healthy => {
                        if !is_down_or_move {
                            self.gesture_had_timeout = false;
                        }
                    }
                }
                return self.finish_turn(is_move, false).await;
            }
            SessionCmd::Wheel { x, y, dx, dy } => {
                if self.dispatch_checked(
                    "wheel",
                    &NativeInputOp::Wheel { x, y, dx, dy },
                    budget,
                    true,
                ) == HealthOutcome::Fatal
                {
                    return false;
                }
                return self.finish_turn(false, false).await;
            }
            SessionCmd::ThemeUpdate { theme } => {
                let expr = self.bridge.build_theme_update_eval(&theme);
                if self.run_privileged_bridge_eval("theme_update", &expr).await
                    == HealthOutcome::Fatal
                {
                    return false;
                }
                return self.finish_turn(false, true).await;
            }
            SessionCmd::Reload => {
                if let Some(ImeTransition::Blur) = self.ime.reset() {
                    self.emit(CompositorEvent::ImeBlur {
                        session: self.cfg.session.clone(),
                    });
                }
                self.media_loader.reset_dom_bindings();
                self.gesture_had_timeout = false;
                // Re-install the privileged preload with the latest theme so
                // reloaded page scripts observe up-to-date `:root` vars immediately.
                self.bridge.install_preload(&mut self.page);
                let nav_res = self.page.goto(&self.cfg.entry_url).await;
                let reload_health = self.check_health("reload", None, true);
                if reload_health == HealthOutcome::Fatal {
                    return false;
                }
                if let Err(err) = nav_res
                    && reload_health != HealthOutcome::SoftTimeout
                {
                    let violations = self.page.inner.take_sandbox_violations();
                    let code = if !violations.is_empty() {
                        "sandbox"
                    } else {
                        "load_error"
                    };
                    self.emit_error(code, err.to_string());
                    return false;
                }
                self.last_painted_sig = None;
                self.band_diff.reset();
                self.pending_frame_flush = false;
                self.active_touches.clear();
                self.mouse_buttons_mask = 0;
                self.sync_media_images();
                if let Err(err) = self.render_and_publish(true, true).await {
                    self.emit_error("load_error", err);
                    return false;
                }
                self.drain_host_bridge();
                self.sync_ime();
            }
            SessionCmd::TextInput { text, submit } => {
                let mut timed_out = false;
                if !text.is_empty() {
                    match self.dispatch_checked(
                        "text_input",
                        &NativeInputOp::InsertText { text },
                        budget,
                        !submit,
                    ) {
                        HealthOutcome::Fatal => return false,
                        HealthOutcome::SoftTimeout => timed_out = true,
                        HealthOutcome::Healthy => {}
                    }
                }
                if !timed_out
                    && submit
                    && let Some(events) = build_key_events("press", "Enter", None, None, 0, false)
                {
                    let total = events.len();
                    for (idx, ev) in events.into_iter().enumerate() {
                        let reset = idx + 1 == total;
                        match self.dispatch_checked(
                            "text_input",
                            &NativeInputOp::Key(ev),
                            budget,
                            reset,
                        ) {
                            HealthOutcome::Fatal => return false,
                            HealthOutcome::SoftTimeout => break,
                            HealthOutcome::Healthy => {}
                        }
                    }
                }
                return self.finish_turn(false, false).await;
            }
            SessionCmd::HostReply {
                id,
                ok,
                result,
                error,
            } => {
                let expr = self
                    .bridge
                    .build_host_reply_eval(id, ok, &result, error.as_deref());
                if self.run_privileged_bridge_eval("host_reply", &expr).await
                    == HealthOutcome::Fatal
                {
                    return false;
                }
                return self.finish_turn(false, false).await;
            }
            SessionCmd::HostEvent {
                event_type,
                payload,
            } => {
                let expr = self.bridge.build_host_event_eval(&event_type, &payload);
                if self.run_privileged_bridge_eval("host_event", &expr).await
                    == HealthOutcome::Fatal
                {
                    return false;
                }
                return self.finish_turn(false, false).await;
            }
            SessionCmd::FrameReleased { slot } => {
                self.slot_sync.mark_released(slot);
                if let Some((fr, fe)) = self.deferred_publish.take() {
                    self.pending_frame_flush = false;
                    if let Err(err) = self.render_and_publish(fr, fe).await {
                        self.emit_error("load_error", err);
                        return false;
                    }
                }
                return !self.event_closed;
            }
        }
        !self.event_closed
    }

    async fn run_privileged_bridge_eval(&mut self, task: &str, expr: &str) -> HealthOutcome {
        let budget_ms = self.cfg.interact_timeout_ms;
        let outcome = self
            .page
            .inner
            .evaluate_remote_outcome_privileged_strict(expr, true, false, budget_ms, None)
            .await;
        let exc_desc = outcome.exception.as_ref().map(|e| e.description.as_str());
        match self.check_health(task, exc_desc, false) {
            HealthOutcome::Fatal => return HealthOutcome::Fatal,
            HealthOutcome::SoftTimeout => return HealthOutcome::SoftTimeout,
            HealthOutcome::Healthy => {}
        }
        let pump_res = self
            .page
            .inner
            .pump_due_event_loop_once(Duration::from_millis(budget_ms))
            .await;
        self.check_health(task, pump_res.as_ref().err().map(String::as_str), true)
    }

    fn next_wake_deadline(&self) -> Option<Instant> {
        let now = Instant::now();
        let mut wake: Option<Instant> = None;
        let slot_unblock = self.blocked_slot_unblock_at(now);
        if let Some(unblock_at) = slot_unblock {
            if self.deferred_publish.is_some()
                || self.pending_frame_flush
                || self.page.inner.has_active_css_animations()
            {
                wake = Some(unblock_at);
            }
        } else if let Some(retry_at) = self.backpressure_retry_at {
            wake = Some(retry_at);
        } else {
            if self.deferred_publish.is_some()
                || self.pending_frame_flush
                || self.sink.has_pending_backpressure_frame()
                || self.page.inner.has_active_css_animations()
            {
                wake = Some(self.next_frame_at);
            }
        }
        if let Some(delay_ms) = self.page.inner.next_timer_delay_ms() {
            let timer_at = now + Duration::from_millis(delay_ms);
            wake = Some(match wake {
                Some(prev) => prev.min(timer_at),
                None => timer_at,
            });
        }
        wake
    }

    async fn run_loop(&mut self, mut cmd_rx: mpsc::UnboundedReceiver<SessionCmd>) {
        let mut buffered_cmds: VecDeque<SessionCmd> = VecDeque::new();
        loop {
            if self.event_closed {
                break;
            }
            if let Some(cmd) = buffered_cmds.pop_front() {
                if !self.handle_command(cmd).await {
                    break;
                }
                continue;
            }

            let next_wake = self.next_wake_deadline();
            let has_async = self.page.inner.has_pending_async_ops();
            let has_media_inflight = self.media_loader.has_inflight();

            tokio::select! {
                biased;

                maybe_cmd = cmd_rx.recv() => {
                    let Some(mut cmd) = maybe_cmd else {
                        break;
                    };
                    // Coalesce back-to-back queued `touch move` bursts per finger `id`
                    // (never dropping another finger's pending move) or `mouse move`
                    // bursts without reordering past any non-move command.
                    if is_touch_move(&cmd) {
                        let (batch, trailing) =
                            coalesce_touch_move_burst(cmd, || cmd_rx.try_recv().ok());
                        buffered_cmds.extend(batch);
                        if let Some(next) = trailing {
                            buffered_cmds.push_back(next);
                        }
                        continue;
                    } else if is_mouse_move(&cmd) {
                        while let Ok(next) = cmd_rx.try_recv() {
                            if is_mouse_move(&next) {
                                cmd = next;
                            } else {
                                buffered_cmds.push_back(next);
                                break;
                            }
                        }
                    }
                    if !self.handle_command(cmd).await {
                        break;
                    }
                }

                maybe_media = self.media_loader.recv_ready(), if has_media_inflight => {
                    if let Some(batch) = maybe_media {
                        let updated = self.media_loader.apply_ready_batch(
                            &self.page,
                            self.cfg.width as f32,
                            batch,
                        );
                        #[cfg(test)]
                        super::media_loader::record_test_session_stats(
                            &self.cfg.session,
                            self.media_loader
                                .test_stats(&self.page, self.page.inner.watchdog_fired_total()),
                        );
                        if let Some(oom_msg) = self.check_oom() {
                            self.emit_error("oom", oom_msg);
                            break;
                        }
                        if updated && let Err(err) = self.render_throttled(false).await {
                            self.emit_error("load_error", err);
                            break;
                        }
                    }
                }

                _ = async {
                    match next_wake {
                        Some(deadline) => {
                            tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)).await;
                        }
                        None => std::future::pending::<()>().await,
                    }
                } => {
                    self.backpressure_retry_at = None;
                    let mut force_raster = false;
                    let mut force_emit = false;
                    let mut ran_js = false;
                    if self.page.inner.has_active_css_animations()
                        && self.page.inner.sync_live_css_animations()
                    {
                        force_raster = true;
                    }
                    if self.page.inner.next_timer_delay_ms().is_some_and(|d| d <= 2) {
                        let budget = Duration::from_millis(self.cfg.interact_timeout_ms);
                        let pump_res = self.page.inner.pump_due_event_loop_once(budget).await;
                        ran_js = matches!(pump_res, Ok(true));
                        if self.check_health(
                            "timer",
                            pump_res.as_ref().err().map(String::as_str),
                            ran_js,
                        ) == HealthOutcome::Fatal
                        {
                            break;
                        }
                    } else if self.check_health("animation", None, false) == HealthOutcome::Fatal {
                        break;
                    }
                    self.drain_host_bridge();
                    self.sync_ime();
                    self.sync_media_images();
                    let had_deferred = if let Some((dfr, dfe)) = self.deferred_publish.take() {
                        force_raster |= dfr;
                        force_emit |= dfe;
                        true
                    } else {
                        false
                    };
                    let now_pub = Instant::now();
                    let frame_due = now_pub >= self.next_frame_at
                        || (ran_js
                            && (now_pub + RAF_EARLY_PUBLISH_LEAD >= self.next_frame_at
                                || self.last_frame_at.elapsed() >= RAF_EARLY_PUBLISH_MIN_ELAPSED));
                    if had_deferred
                        || self.pending_frame_flush
                        || self.sink.has_pending_backpressure_frame()
                        || force_raster
                        || frame_due
                    {
                        self.pending_frame_flush = false;
                        if let Err(err) = self.render_and_publish(force_raster, force_emit).await {
                            self.emit_error("load_error", err);
                            break;
                        }
                    } else {
                        self.page.inner.sync_canvas_bitmaps();
                        if self.last_painted_sig != Some(self.current_frame_sig()) {
                            self.pending_frame_flush = true;
                        }
                    }
                }

                _ = async {
                    if has_async {
                        self.page.inner.wait_for_async_op_ready().await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                } => {
                    let budget = Duration::from_millis(self.cfg.interact_timeout_ms);
                    let pump_res = self.page.inner.pump_due_event_loop_once(budget).await;
                    let ran_js = matches!(pump_res, Ok(true));
                    if self.check_health(
                        "async_op",
                        pump_res.as_ref().err().map(String::as_str),
                        ran_js,
                    ) == HealthOutcome::Fatal
                    {
                        break;
                    }
                    self.drain_host_bridge();
                    self.sync_ime();
                    self.sync_media_images();
                    if let Err(err) = self.render_throttled(false).await {
                        self.emit_error("load_error", err);
                        break;
                    }
                }
            }
        }
    }
}

async fn run_surface_worker(
    params: OpenParams,
    cmd_rx: mpsc::UnboundedReceiver<SessionCmd>,
    event_tx: mpsc::Sender<CompositorEvent>,
    sink_kind: SinkKind,
) {
    let session_id = params.session.clone();
    let emit_err = |code: &'static str, message: String| {
        let _ = event_tx.try_send(CompositorEvent::Error {
            session: session_id.clone(),
            code,
            message,
        });
    };

    let (entry_url, canon_root) =
        match resolve_entry_and_root(&params.entry, params.app_root.as_deref(), params.sandbox) {
            Ok(resolved) => resolved,
            Err((code, msg)) => {
                emit_err(code, msg);
                return;
            }
        };

    let width = params.width.clamp(1, 8192);
    let height = params.height.clamp(1, 8192);
    let load_timeout_ms = params
        .watchdog_load_ms
        .map(|ms| ms.clamp(10, 5_000))
        .or_else(|| params.load_timeout_ms.map(|ms| ms.clamp(10, 30_000)))
        .unwrap_or(DEFAULT_WATCHDOG_LOAD_MS);
    let interact_timeout_ms = params
        .watchdog_interact_ms
        .map(|ms| ms.clamp(10, 5_000))
        .or_else(|| params.interact_timeout_ms.map(|ms| ms.clamp(10, 10_000)))
        .unwrap_or(DEFAULT_WATCHDOG_INTERACT_MS);
    let watchdog_max_consecutive = params
        .watchdog_max_consecutive
        .unwrap_or(DEFAULT_WATCHDOG_MAX_CONSECUTIVE)
        .clamp(1, 20);
    let heap_cap_mb = params.heap_cap_mb.clamp(4, 2048);
    let heap_cap_bytes = heap_cap_mb.saturating_mul(1024 * 1024);
    let allowed_media_roots = canonicalize_media_roots(&params.media_roots, canon_root.as_deref());

    let cfg = SurfaceConfig {
        session: params.session.clone(),
        entry_url,
        width,
        height,
        interact_timeout_ms,
        watchdog_max_consecutive,
        heap_cap_mb,
        heap_cap_bytes,
    };

    #[cfg(feature = "gpu")]
    diting::diting_gpu::warmup_gpu_async();

    let ctx = Arc::new(BrowserContext::with_storage_and_network(
        format!("ui-surface-{}", cfg.session),
        None,
        false,
        None,
        None,
        false,
        None,
    ));
    let inner = InnerPage::new(format!("ui-page-{}", cfg.session), ctx.clone());
    let mut page = crate::page::Page::new(inner, ctx);

    if params.sandbox {
        if let Some(root) = canon_root {
            if let Err(err) = page.inner.enable_offline_sandbox(
                root,
                cfg.heap_cap_bytes,
                load_timeout_ms,
                cfg.interact_timeout_ms,
            ) {
                emit_err("sandbox", err);
                return;
            }
        } else {
            page.inner.set_offline(true);
            page.inner.set_script_timeout_ms(Some(load_timeout_ms));
            page.inner.set_strict_script_timeout(true);
            page.inner
                .set_strict_pump_task_watchdog_ms(Some(cfg.interact_timeout_ms));
            page.inner
                .set_strict_heap_cap_bytes(Some(cfg.heap_cap_bytes));
        }
    } else {
        if let Some(root) = canon_root
            && let Err(err) = page.inner.http_client.set_file_jail_root(root)
        {
            emit_err("sandbox", err.to_string());
            return;
        }
        page.inner.set_script_timeout_ms(Some(load_timeout_ms));
        page.inner.set_strict_script_timeout(true);
        page.inner
            .set_strict_pump_task_watchdog_ms(Some(cfg.interact_timeout_ms));
        page.inner
            .set_strict_heap_cap_bytes(Some(cfg.heap_cap_bytes));
    }

    page.inner
        .set_layout_policy(diting::diting_browser::LayoutPolicy::OnDemand);
    page.inner.set_raf_frame_ms(Some(16));
    page.inner
        .set_viewport_override(cfg.width as f32, cfg.height as f32, true, None);

    let mut bridge = HostBridge::new(params.state_path, params.theme);
    bridge.install_preload(&mut page);
    if let Some(preload_js) = params.preload_js
        && !preload_js.trim().is_empty()
    {
        page.inner.add_preload_script(preload_js);
    }

    let nav_res = page.goto(&cfg.entry_url).await;

    // Check OOM before js_timeout before generic load_error.
    let strikes = page.inner.heap_guard_strikes();
    if strikes > 0 {
        emit_err(
            "oom",
            format!(
                "V8 heap limit exceeded during load ({strikes} strike(s), cap {} MiB)",
                cfg.heap_cap_mb
            ),
        );
        return;
    }
    let v8_used = page.inner.heap_used_plus_external_bytes();
    let canvas_bytes = canvas_images_resident_bytes(&page);
    let total_used = v8_used.saturating_add(canvas_bytes);
    if total_used > cfg.heap_cap_bytes {
        emit_err(
            "oom",
            format!(
                "session memory (V8 {v8_used} B + images {canvas_bytes} B = {total_used} B) exceeded cap ({} bytes) during load",
                cfg.heap_cap_bytes
            ),
        );
        return;
    }
    let mut initial_load_warning: Option<String> = None;
    let mut initial_consecutive_timeouts: u32 = 0;
    if let Some(timeout_msg) = page.inner.take_script_timeout_error() {
        if cfg.watchdog_max_consecutive <= 1 {
            emit_err("js_timeout", timeout_msg);
            return;
        }
        initial_load_warning = Some(timeout_msg);
        initial_consecutive_timeouts = 1;
    }
    if let Err(err) = nav_res
        && initial_load_warning.is_none()
    {
        let violations = page.inner.take_sandbox_violations();
        let code = if !violations.is_empty() {
            "sandbox"
        } else {
            "load_error"
        };
        emit_err(code, err.to_string());
        return;
    }

    #[allow(unused_mut)]
    let mut dmabuf_wire: Option<DmaBufWireInfo> = None;
    #[cfg(unix)]
    #[allow(unused_mut)]
    let mut dmabuf_fds: Option<Arc<Vec<std::os::fd::OwnedFd>>> = None;
    #[cfg(all(any(target_os = "linux", target_os = "android"), feature = "gpu"))]
    let mut zero_copy_gpu_surface: Option<diting::diting_gpu::GpuSurfaceId> = None;

    let (sink, format): (Box<dyn FrameSink>, &'static str) = match sink_kind {
        #[cfg(unix)]
        SinkKind::Shm => {
            #[cfg(all(any(target_os = "linux", target_os = "android"), feature = "gpu"))]
            let dmabuf_attempt: Option<(Box<dyn FrameSink>, &'static str)> = if params.dmabuf {
                // 1. Prefer true zero-copy Vulkan linear DMA-BUF export
                //    (e.g. Mesa Freedreno Turnip KGSL on Pixel 5 / RADV / ANV).
                match super::dmabuf_sink::VulkanDmaBufFrameSink::create(
                    cfg.width,
                    cfg.height,
                    params.double_buffer,
                ) {
                    Ok((vsink, sid, info, fds)) => {
                        tracing::info!(
                            session = %cfg.session,
                            fourcc = info.fourcc,
                            stride = info.stride,
                            slots = info.slots,
                            "ui-compositor: zero-copy Vulkan DMA-BUF swapchain active"
                        );
                        zero_copy_gpu_surface = Some(sid);
                        let fmt = if info.fourcc == "AB24" {
                            "abgr8888"
                        } else {
                            "xrgb8888"
                        };
                        dmabuf_wire = Some(DmaBufWireInfo {
                            fourcc: info.fourcc,
                            modifier: info.modifier,
                            stride: info.stride,
                            slots: info.slots,
                        });
                        dmabuf_fds = Some(Arc::new(fds));
                        Some((Box::new(vsink) as Box<dyn FrameSink>, fmt))
                    }
                    Err(vk_err) => {
                        tracing::debug!(
                            "ui-compositor: Vulkan DMA-BUF unavailable ({vk_err}); trying DRM PRIME dumb buffer"
                        );
                        // 2. Fallback to DRM PRIME dumb buffer when `/dev/dri` is accessible.
                        match super::dmabuf_sink::DmaBufFrameSink::create(
                            cfg.width,
                            cfg.height,
                            params.double_buffer,
                        ) {
                            Ok((dsink, info, fds)) => {
                                dmabuf_wire = Some(DmaBufWireInfo {
                                    fourcc: info.fourcc,
                                    modifier: info.modifier,
                                    stride: info.stride,
                                    slots: info.slots,
                                });
                                dmabuf_fds = Some(Arc::new(fds));
                                Some((Box::new(dsink) as Box<dyn FrameSink>, "xrgb8888"))
                            }
                            Err(err) => {
                                tracing::debug!(
                                    "ui-compositor: DMA-BUF requested but unavailable (vk={vk_err}; drm={err}); falling back to SHM"
                                );
                                None
                            }
                        }
                    }
                }
            } else {
                None
            };
            #[cfg(not(all(any(target_os = "linux", target_os = "android"), feature = "gpu")))]
            let dmabuf_attempt: Option<(Box<dyn FrameSink>, &'static str)> = {
                if params.dmabuf {
                    tracing::debug!(
                        "ui-compositor: DMA-BUF requires Linux/Android + gpu feature; falling back to SHM"
                    );
                }
                None
            };

            if let Some((dsink, fmt)) = dmabuf_attempt {
                (dsink, fmt)
            } else {
                match ShmSurface::create(&cfg.session, cfg.width, cfg.height, params.double_buffer)
                {
                    Ok(s) => (Box::new(s), "xrgb8888"),
                    Err(err) => {
                        emit_err(
                            "load_error",
                            format!("failed to allocate SHM surface: {err}"),
                        );
                        return;
                    }
                }
            }
        }
        SinkKind::Channel(patch_tx) => match ChannelFrameSink::new(cfg.width, cfg.height, patch_tx)
        {
            Ok(s) => (Box::new(s), "png"),
            Err(err) => {
                emit_err(
                    "load_error",
                    format!("failed to allocate channel frame sink: {err}"),
                );
                return;
            }
        },
        #[cfg(test)]
        SinkKind::Custom(s) => (s, "xrgb8888"),
    };

    let opened = CompositorEvent::Opened {
        session: cfg.session.clone(),
        shm_path: sink.path().to_string_lossy().into_owned(),
        width: sink.width(),
        height: sink.height(),
        stride: sink.stride(),
        format,
        slots: if sink.double_buffered() {
            Some(2)
        } else {
            None
        },
        dmabuf: dmabuf_wire,
        #[cfg(unix)]
        dmabuf_fds,
    };
    let _ = event_tx.try_send(opened);
    if let Some(msg) = initial_load_warning {
        let _ = event_tx.try_send(CompositorEvent::JsWarning {
            session: cfg.session.clone(),
            code: "js_timeout",
            task: "load".to_string(),
            message: msg,
            consecutive: initial_consecutive_timeouts,
            max_consecutive: cfg.watchdog_max_consecutive,
        });
    }

    #[allow(unused_mut)]
    let mut band_diff = diting::diting_js::ops::BandDiffState::default();
    #[cfg(all(any(target_os = "linux", target_os = "android"), feature = "gpu"))]
    if let Some(sid) = zero_copy_gpu_surface {
        band_diff.set_zero_copy_gpu_surface(Some(sid));
    }

    let media_cache_budget = DEFAULT_MEDIA_LRU_BYTES.min(cfg.heap_cap_bytes);
    let canvas_img_budget = MAX_SESSION_CANVAS_IMAGE_BYTES
        .min(cfg.heap_cap_bytes.saturating_mul(3) / 4)
        .max(1024 * 1024);

    let mut session = SurfaceSession {
        cfg,
        page,
        sink,
        band_diff,
        #[cfg(all(any(target_os = "linux", target_os = "android"), feature = "gpu"))]
        zero_copy_gpu_surface,
        bridge,
        ime: ImeTracker::new(),
        media_loader: MediaLoader::new(allowed_media_roots, media_cache_budget, canvas_img_budget),
        event_tx,
        event_closed: false,
        dropped_control_events: 0,
        frame_seq: 0,
        last_painted_sig: None,
        last_frame_at: Instant::now() - FRAME_INTERVAL,
        next_frame_at: Instant::now(),
        pending_frame_flush: false,
        backpressure_retry_at: None,
        slot_sync: SlotSyncState::new(SLOT_RELEASE_SAFETY_TIMEOUT),
        deferred_publish: None,
        active_touches: ActiveTouchTracker::new(),
        mouse_buttons_mask: 0,
        consecutive_js_timeouts: initial_consecutive_timeouts,
        gesture_had_timeout: false,
    };

    session.sync_media_images();
    if let Some(oom_msg) = session.check_oom() {
        session.emit_error("oom", oom_msg);
        return;
    }
    if let Err(err) = session.render_and_publish(true, true).await {
        session.emit_error("load_error", err);
        return;
    }
    if let Some(oom_msg) = session.check_oom() {
        session.emit_error("oom", oom_msg);
        return;
    }
    session.drain_host_bridge();
    session.sync_ime();

    session.run_loop(cmd_rx).await;
    #[cfg(test)]
    super::media_loader::record_test_session_stats(
        &session.cfg.session,
        session
            .media_loader
            .test_stats(&session.page, session.page.inner.watchdog_fired_total()),
    );
}
