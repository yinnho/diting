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

use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use diting::diting_browser::{BrowserContext, Page as InnerPage};
use diting::diting_js::{NativeInputOp, NativeMouseKind};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::mpsc;

use super::host_bridge::{HostBridge, HostBridgeMessage};
use super::ime::{ImeRect, ImeTracker, ImeTransition};
use super::input_map::{build_key_events, build_mouse_event, build_touch_op};
#[cfg(unix)]
use super::shm::ShmSurface;
use super::shm::{ChannelFrameSink, DirtyRect, FramePatch, FrameSink};

const FRAME_INTERVAL: Duration = Duration::from_millis(16);
const DEFAULT_LOAD_TIMEOUT_MS: u64 = 500;
const DEFAULT_INTERACT_TIMEOUT_MS: u64 = 50;
const DEFAULT_HEAP_CAP_MB: usize = 48;

fn default_true() -> bool {
    true
}

fn default_load_timeout_ms() -> u64 {
    DEFAULT_LOAD_TIMEOUT_MS
}

fn default_interact_timeout_ms() -> u64 {
    DEFAULT_INTERACT_TIMEOUT_MS
}

fn default_heap_cap_mb() -> usize {
    DEFAULT_HEAP_CAP_MB
}

fn default_key_phase() -> String {
    "press".to_string()
}

/// Parameters carried by the `open` NDJSON command.
#[derive(Clone, Debug, Deserialize)]
pub struct OpenParams {
    #[serde(default)]
    pub session: String,
    pub entry: String,
    pub width: u32,
    pub height: u32,
    #[serde(default = "default_true")]
    pub sandbox: bool,
    #[serde(default)]
    pub app_root: Option<String>,
    #[serde(default)]
    pub state_path: Option<String>,
    #[serde(default)]
    pub theme: Option<Value>,
    #[serde(default)]
    pub preload_js: Option<String>,
    #[serde(default)]
    pub double_buffer: bool,
    /// Opt-in zero-copy Linux DRM PRIME DMA-BUF export (`SCM_RIGHTS` fd pass
    /// paired with `opened`). Falls back seamlessly to POSIX SHM when the host
    /// lacks `/dev/dri` or is non-Linux.
    #[serde(default)]
    pub dmabuf: bool,
    #[serde(default = "default_load_timeout_ms")]
    pub load_timeout_ms: u64,
    #[serde(default = "default_interact_timeout_ms")]
    pub interact_timeout_ms: u64,
    #[serde(default = "default_heap_cap_mb")]
    pub heap_cap_mb: usize,
}

/// Inbound NDJSON command sent by a host compositor client.
#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ClientCommand {
    Open(OpenParams),
    Touch {
        #[serde(default)]
        session: String,
        phase: String,
        x: f64,
        y: f64,
        #[serde(default)]
        #[allow(dead_code)]
        ts_ms: Option<u64>,
    },
    Key {
        #[serde(default)]
        session: String,
        #[serde(default = "default_key_phase")]
        phase: String,
        key: String,
        #[serde(default)]
        code: Option<String>,
        #[serde(default)]
        text: Option<String>,
        #[serde(default)]
        modifiers: i64,
    },
    Mouse {
        #[serde(default)]
        session: String,
        phase: String,
        x: f64,
        y: f64,
        #[serde(default)]
        button: Option<String>,
        #[serde(default)]
        buttons: Option<u64>,
        #[serde(default)]
        click_count: Option<u64>,
        #[serde(default)]
        modifiers: u64,
    },
    Wheel {
        #[serde(default)]
        session: String,
        x: f64,
        y: f64,
        #[serde(default)]
        dx: f64,
        #[serde(default)]
        dy: f64,
        #[serde(default)]
        #[allow(dead_code)]
        modifiers: u64,
    },
    ThemeUpdate {
        #[serde(default)]
        session: String,
        theme: Value,
    },
    Reload {
        #[serde(default)]
        session: String,
    },
    TextInput {
        #[serde(default)]
        session: String,
        #[serde(default)]
        text: String,
        #[serde(default)]
        submit: bool,
    },
    HostReply {
        #[serde(default)]
        session: String,
        id: u64,
        #[serde(default = "default_true")]
        ok: bool,
        #[serde(default)]
        result: Value,
        #[serde(default)]
        error: Option<String>,
    },
    HostEvent {
        #[serde(default)]
        session: String,
        #[serde(rename = "type")]
        event_type: String,
        #[serde(default)]
        payload: Value,
    },
    Close {
        #[serde(default)]
        session: String,
    },
}

/// Commands routed to an already-open [`SurfaceSession`] worker thread.
#[derive(Clone, Debug)]
pub enum SessionCmd {
    Touch {
        phase: String,
        x: f64,
        y: f64,
    },
    Key {
        phase: String,
        key: String,
        code: Option<String>,
        text: Option<String>,
        modifiers: i64,
    },
    Mouse {
        phase: String,
        x: f64,
        y: f64,
        button: Option<String>,
        buttons: Option<u64>,
        click_count: Option<u64>,
        modifiers: u64,
    },
    Wheel {
        x: f64,
        y: f64,
        dx: f64,
        dy: f64,
    },
    ThemeUpdate {
        theme: Value,
    },
    Reload,
    TextInput {
        text: String,
        submit: bool,
    },
    HostReply {
        id: u64,
        ok: bool,
        result: Value,
        error: Option<String>,
    },
    HostEvent {
        event_type: String,
        payload: Value,
    },
    Close,
}

/// Wire-visible DMA-BUF metadata included in `opened` when zero-copy Linux DRM
/// PRIME export succeeds (paired with `SCM_RIGHTS` file descriptors on the UDS).
#[derive(Clone, Debug, Serialize)]
pub struct DmaBufWireInfo {
    pub fourcc: &'static str,
    pub modifier: u64,
    pub stride: u32,
    pub slots: u8,
}

/// Outbound NDJSON event emitted by the UI compositor face to its host client.
#[derive(Clone, Debug, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum CompositorEvent {
    Opened {
        session: String,
        #[serde(skip_serializing_if = "String::is_empty")]
        shm_path: String,
        width: u32,
        height: u32,
        stride: u32,
        format: &'static str,
        #[serde(skip_serializing_if = "Option::is_none")]
        slots: Option<u8>,
        #[serde(skip_serializing_if = "Option::is_none")]
        dmabuf: Option<DmaBufWireInfo>,
        #[cfg(unix)]
        #[serde(skip)]
        dmabuf_fds: Option<Arc<Vec<std::os::fd::OwnedFd>>>,
    },
    FrameReady {
        session: String,
        seq: u64,
        dirty: DirtyRect,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        dirty_rects: Vec<DirtyRect>,
        #[serde(skip_serializing_if = "Option::is_none")]
        slot: Option<u8>,
        render_ms: u64,
    },
    Toast {
        session: String,
        message: String,
    },
    CloseRequest {
        session: String,
    },
    ImeFocus {
        session: String,
        rect: ImeRect,
        input_type: String,
        value: String,
    },
    ImeBlur {
        session: String,
    },
    HostCall {
        session: String,
        id: u64,
        method: String,
        params: Value,
    },
    Error {
        session: String,
        code: &'static str,
        message: String,
    },
}

/// Handle to a running UI surface worker thread owned by one UDS connection.
pub struct SurfaceHandle {
    session: String,
    cmd_tx: Option<mpsc::UnboundedSender<SessionCmd>>,
    join: Option<std::thread::JoinHandle<()>>,
}

enum SinkKind {
    #[cfg(unix)]
    Shm,
    Channel(mpsc::UnboundedSender<FramePatch>),
}

impl SurfaceHandle {
    /// Spawn a dedicated worker thread with the V8 stack budget backed by a
    /// POSIX SHM surface (Unix UDS compositor face).
    #[cfg(unix)]
    pub fn spawn(
        params: OpenParams,
        event_tx: mpsc::UnboundedSender<CompositorEvent>,
    ) -> Result<Self, String> {
        Self::spawn_inner(params, event_tx, SinkKind::Shm)
    }

    /// Spawn a dedicated worker thread backed by a cross-platform in-memory
    /// [`ChannelFrameSink`] that emits one [`FramePatch`] strictly before each
    /// matching [`CompositorEvent::FrameReady`].
    pub fn spawn_channel(
        params: OpenParams,
        event_tx: mpsc::UnboundedSender<CompositorEvent>,
        patch_tx: mpsc::UnboundedSender<FramePatch>,
    ) -> Result<Self, String> {
        Self::spawn_inner(params, event_tx, SinkKind::Channel(patch_tx))
    }

    fn spawn_inner(
        params: OpenParams,
        event_tx: mpsc::UnboundedSender<CompositorEvent>,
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
                    .build()
                {
                    Ok(rt) => rt,
                    Err(err) => {
                        let _ = event_tx.send(CompositorEvent::Error {
                            session: params.session,
                            code: "load_error",
                            message: format!("failed to build surface runtime: {err}"),
                        });
                        return;
                    }
                };
                let local = tokio::task::LocalSet::new();
                rt.block_on(
                    local.run_until(run_surface_worker(params, cmd_rx, event_tx, sink_kind)),
                );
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
    heap_cap_mb: usize,
    heap_cap_bytes: usize,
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
    bridge: HostBridge,
    ime: ImeTracker,
    event_tx: mpsc::UnboundedSender<CompositorEvent>,
    frame_seq: u64,
    last_painted_sig: Option<FrameSig>,
    last_frame_at: Instant,
    pending_frame_flush: bool,
    mouse_buttons_mask: u64,
}

impl SurfaceSession {
    fn emit(&self, ev: CompositorEvent) {
        let _ = self.event_tx.send(ev);
    }

    fn emit_error(&self, code: &'static str, message: impl Into<String>) {
        self.emit(CompositorEvent::Error {
            session: self.cfg.session.clone(),
            code,
            message: message.into(),
        });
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
    /// `heap_guard_strikes() > 0` while unwinding execution.
    fn check_oom(&mut self) -> Option<String> {
        let strikes = self.page.inner.heap_guard_strikes();
        if strikes > 0 {
            return Some(format!(
                "V8 heap limit exceeded ({strikes} strike(s), cap {} MiB)",
                self.cfg.heap_cap_mb
            ));
        }
        let used = self.page.inner.heap_used_plus_external_bytes();
        if used > self.cfg.heap_cap_bytes {
            return Some(format!(
                "V8 heap + external memory ({used} bytes) exceeded cap ({} bytes)",
                self.cfg.heap_cap_bytes
            ));
        }
        None
    }

    /// Enforce heap cap and watchdog timeout after any JS turn. Returns `false`
    /// when a fatal `oom` or `js_timeout` error was emitted and the session
    /// must tear down.
    fn check_health(&mut self, op_err: Option<&str>) -> bool {
        if let Some(oom_msg) = self.check_oom() {
            self.emit_error("oom", oom_msg);
            return false;
        }
        if let Some(timeout_msg) = self.page.inner.take_script_timeout_error() {
            self.emit_error("js_timeout", timeout_msg);
            return false;
        }
        if let Some(err) = op_err
            && is_timeout_error(err)
        {
            self.emit_error("js_timeout", err.to_string());
            return false;
        }
        true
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
        self.page.inner.sync_canvas_bitmaps();
        let sig = self.current_frame_sig();
        if !force_raster && !force_emit && self.last_painted_sig == Some(sig) {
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
        if !missing.is_empty() {
            self.page.inner.fetch_band_images(missing).await;
            self.band_diff.reset();
            if let Some((refetched, _)) =
                self.page
                    .inner
                    .viewport_band_frame_diff(sx, sy, viewport, &mut self.band_diff)
            {
                diff = refetched;
            }
        }

        let write_res = match &diff.kind {
            diting::diting_js::ops::BandDirtyKind::Unchanged => Ok(None),
            diting::diting_js::ops::BandDirtyKind::Full { rgba } => {
                if force_emit {
                    self.sink.write_full_rgba_force(rgba).map(Some)
                } else {
                    self.sink.write_full_rgba(rgba)
                }
            }
            diting::diting_js::ops::BandDirtyKind::SubRect { x, y, w, h, rgba } => {
                self.sink.write_subrect_rgba(*x, *y, *w, *h, rgba)
            }
            diting::diting_js::ops::BandDirtyKind::SubRects { rects } => {
                let refs: Vec<(u32, u32, u32, u32, &[u8])> = rects
                    .iter()
                    .map(|r| (r.x, r.y, r.w, r.h, r.rgba.as_slice()))
                    .collect();
                self.sink.write_subrects_rgba(&refs)
            }
            diting::diting_js::ops::BandDirtyKind::ScrollShift {
                shift_x,
                shift_y,
                strips,
            } => {
                let refs: Vec<(u32, u32, u32, u32, &[u8])> = strips
                    .iter()
                    .map(|s| (s.x, s.y, s.w, s.h, s.rgba.as_slice()))
                    .collect();
                self.sink
                    .apply_scroll_shift_and_strips(*shift_x, *shift_y, &refs)
            }
        };
        self.band_diff.recycle_kind(diff.kind);
        let fw = write_res.map_err(|e| format!("SHM frame write failed: {e}"))?;
        let render_ms = t0.elapsed().as_millis() as u64;
        self.last_painted_sig = Some(sig);

        if let Some(write) = fw {
            self.frame_seq += 1;
            self.last_frame_at = Instant::now();
            self.emit(CompositorEvent::FrameReady {
                session: self.cfg.session.clone(),
                seq: self.frame_seq,
                dirty: write.dirty,
                dirty_rects: write.dirty_rects,
                slot: write.slot,
                render_ms,
            });
            return Ok(true);
        }
        Ok(false)
    }

    async fn render_throttled(&mut self, force_raster: bool) -> Result<(), String> {
        if self.last_frame_at.elapsed() >= FRAME_INTERVAL {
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

    fn dispatch_checked(&mut self, op: &NativeInputOp, budget: Duration) -> bool {
        let res = self.page.inner.dispatch_native_input(op, budget);
        self.check_health(res.as_ref().err().map(String::as_str))
    }

    async fn finish_turn(&mut self, throttled: bool, force_raster: bool) -> bool {
        self.drain_host_bridge();
        self.sync_ime();
        let res = if throttled {
            self.render_throttled(force_raster).await
        } else {
            self.pending_frame_flush = false;
            self.render_and_publish(force_raster, false)
                .await
                .map(|_| ())
        };
        if let Err(err) = res {
            self.emit_error("load_error", err);
            return false;
        }
        true
    }

    async fn handle_command(&mut self, cmd: SessionCmd) -> bool {
        let budget = Duration::from_millis(self.cfg.interact_timeout_ms);
        match cmd {
            SessionCmd::Close => return false,
            SessionCmd::Touch { phase, x, y } => {
                let Some((op, is_move)) = build_touch_op(&phase, x, y) else {
                    tracing::debug!("ui_compositor: ignoring unknown touch phase {phase:?}");
                    return true;
                };
                if !self.dispatch_checked(&op, budget) {
                    return false;
                }
                return self.finish_turn(is_move, false).await;
            }
            SessionCmd::Key {
                phase,
                key,
                code,
                text,
                modifiers,
            } => {
                let Some(events) =
                    build_key_events(&phase, &key, code.as_deref(), text.as_deref(), modifiers)
                else {
                    tracing::debug!("ui_compositor: ignoring unknown key phase {phase:?}");
                    return true;
                };
                for ev in events {
                    if !self.dispatch_checked(&NativeInputOp::Key(ev), budget) {
                        return false;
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
                if !self.dispatch_checked(&NativeInputOp::Mouse(ev), budget) {
                    return false;
                }
                return self.finish_turn(is_move, false).await;
            }
            SessionCmd::Wheel { x, y, dx, dy } => {
                if !self.dispatch_checked(&NativeInputOp::Wheel { x, y, dx, dy }, budget) {
                    return false;
                }
                return self.finish_turn(false, false).await;
            }
            SessionCmd::ThemeUpdate { theme } => {
                let expr = self.bridge.build_theme_update_eval(&theme);
                if !self.run_privileged_bridge_eval(&expr).await {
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
                // Re-install the privileged preload with the latest theme so
                // reloaded page scripts observe up-to-date `:root` vars immediately.
                self.bridge.install_preload(&mut self.page);
                let nav_res = self.page.goto(&self.cfg.entry_url).await;
                if !self.check_health(None) {
                    return false;
                }
                if let Err(err) = nav_res {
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
                self.mouse_buttons_mask = 0;
                if let Err(err) = self.render_and_publish(true, true).await {
                    self.emit_error("load_error", err);
                    return false;
                }
                self.drain_host_bridge();
                self.sync_ime();
            }
            SessionCmd::TextInput { text, submit } => {
                if !text.is_empty()
                    && !self.dispatch_checked(&NativeInputOp::InsertText { text }, budget)
                {
                    return false;
                }
                if submit && let Some(events) = build_key_events("press", "Enter", None, None, 0) {
                    for ev in events {
                        if !self.dispatch_checked(&NativeInputOp::Key(ev), budget) {
                            return false;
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
                if !self.run_privileged_bridge_eval(&expr).await {
                    return false;
                }
                return self.finish_turn(false, false).await;
            }
            SessionCmd::HostEvent {
                event_type,
                payload,
            } => {
                let expr = self.bridge.build_host_event_eval(&event_type, &payload);
                if !self.run_privileged_bridge_eval(&expr).await {
                    return false;
                }
                return self.finish_turn(false, false).await;
            }
        }
        true
    }

    async fn run_privileged_bridge_eval(&mut self, expr: &str) -> bool {
        let budget_ms = self.cfg.interact_timeout_ms;
        let outcome = self
            .page
            .inner
            .evaluate_remote_outcome_privileged_strict(expr, true, false, budget_ms, None)
            .await;
        let exc_desc = outcome.exception.as_ref().map(|e| e.description.as_str());
        if !self.check_health(exc_desc) {
            return false;
        }
        let pump_res = self
            .page
            .inner
            .pump_due_event_loop_once(Duration::from_millis(budget_ms))
            .await;
        self.check_health(pump_res.as_ref().err().map(String::as_str))
    }

    fn next_wake_deadline(&self) -> Option<Instant> {
        let mut wake: Option<Instant> = None;
        if self.pending_frame_flush {
            wake = Some(self.last_frame_at + FRAME_INTERVAL);
        }
        if self.page.inner.has_active_css_animations() {
            let anim_at = self.last_frame_at + FRAME_INTERVAL;
            wake = Some(match wake {
                Some(prev) => prev.min(anim_at),
                None => anim_at,
            });
        }
        if let Some(delay_ms) = self.page.inner.next_timer_delay_ms() {
            let timer_at = Instant::now() + Duration::from_millis(delay_ms);
            wake = Some(match wake {
                Some(prev) => prev.min(timer_at),
                None => timer_at,
            });
        }
        wake
    }

    async fn run_loop(mut self, mut cmd_rx: mpsc::UnboundedReceiver<SessionCmd>) {
        let mut buffered_cmd: Option<SessionCmd> = None;
        loop {
            if let Some(cmd) = buffered_cmd.take() {
                if !self.handle_command(cmd).await {
                    break;
                }
                continue;
            }

            let next_wake = self.next_wake_deadline();
            let has_async = self.page.inner.has_pending_async_ops();

            tokio::select! {
                biased;

                maybe_cmd = cmd_rx.recv() => {
                    let Some(mut cmd) = maybe_cmd else {
                        break;
                    };
                    // Coalesce back-to-back queued `touch move` or `mouse move`
                    // bursts without dropping any subsequent non-move command.
                    if is_touch_move(&cmd) {
                        while let Ok(next) = cmd_rx.try_recv() {
                            if is_touch_move(&next) {
                                cmd = next;
                            } else {
                                buffered_cmd = Some(next);
                                break;
                            }
                        }
                    } else if is_mouse_move(&cmd) {
                        while let Ok(next) = cmd_rx.try_recv() {
                            if is_mouse_move(&next) {
                                cmd = next;
                            } else {
                                buffered_cmd = Some(next);
                                break;
                            }
                        }
                    }
                    if !self.handle_command(cmd).await {
                        break;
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
                    let mut force_raster = false;
                    if self.page.inner.has_active_css_animations()
                        && self.page.inner.sync_live_css_animations()
                    {
                        force_raster = true;
                    }
                    if self.page.inner.next_timer_delay_ms().is_some_and(|d| d <= 2) {
                        let budget = Duration::from_millis(self.cfg.interact_timeout_ms);
                        let pump_res = self.page.inner.pump_due_event_loop_once(budget).await;
                        if !self.check_health(pump_res.as_ref().err().map(String::as_str)) {
                            break;
                        }
                    } else if !self.check_health(None) {
                        break;
                    }
                    self.drain_host_bridge();
                    self.sync_ime();
                    if self.pending_frame_flush
                        || force_raster
                        || self.last_frame_at.elapsed() >= FRAME_INTERVAL
                    {
                        self.pending_frame_flush = false;
                        if let Err(err) = self.render_and_publish(force_raster, false).await {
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
                    if !self.check_health(pump_res.as_ref().err().map(String::as_str)) {
                        break;
                    }
                    self.drain_host_bridge();
                    self.sync_ime();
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
    event_tx: mpsc::UnboundedSender<CompositorEvent>,
    sink_kind: SinkKind,
) {
    let session_id = params.session.clone();
    let emit_err = |code: &'static str, message: String| {
        let _ = event_tx.send(CompositorEvent::Error {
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
    let load_timeout_ms = params.load_timeout_ms.clamp(10, 30_000);
    let interact_timeout_ms = params.interact_timeout_ms.clamp(10, 10_000);
    let heap_cap_mb = params.heap_cap_mb.clamp(4, 2048);
    let heap_cap_bytes = heap_cap_mb.saturating_mul(1024 * 1024);

    let cfg = SurfaceConfig {
        session: params.session.clone(),
        entry_url,
        width,
        height,
        interact_timeout_ms,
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
    let used = page.inner.heap_used_plus_external_bytes();
    if used > cfg.heap_cap_bytes {
        emit_err(
            "oom",
            format!(
                "V8 heap + external memory ({used} bytes) exceeded cap ({} bytes) during load",
                cfg.heap_cap_bytes
            ),
        );
        return;
    }
    if let Some(timeout_msg) = page.inner.take_script_timeout_error() {
        emit_err("js_timeout", timeout_msg);
        return;
    }
    if let Err(err) = nav_res {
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

    let (sink, format): (Box<dyn FrameSink>, &'static str) = match sink_kind {
        #[cfg(unix)]
        SinkKind::Shm => {
            #[cfg(all(target_os = "linux", feature = "gpu"))]
            let dmabuf_attempt = if params.dmabuf {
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
                        Some(Box::new(dsink) as Box<dyn FrameSink>)
                    }
                    Err(err) => {
                        tracing::debug!(
                            "ui-compositor: DMA-BUF requested but unavailable ({err}); falling back to SHM"
                        );
                        None
                    }
                }
            } else {
                None
            };
            #[cfg(not(all(target_os = "linux", feature = "gpu")))]
            let dmabuf_attempt: Option<Box<dyn FrameSink>> = {
                if params.dmabuf {
                    tracing::debug!(
                        "ui-compositor: DMA-BUF requires Linux + gpu feature; falling back to SHM"
                    );
                }
                None
            };

            if let Some(dsink) = dmabuf_attempt {
                (dsink, "xrgb8888")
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
    let _ = event_tx.send(opened);

    let mut session = SurfaceSession {
        cfg,
        page,
        sink,
        band_diff: diting::diting_js::ops::BandDiffState::default(),
        bridge,
        ime: ImeTracker::new(),
        event_tx,
        frame_seq: 0,
        last_painted_sig: None,
        last_frame_at: Instant::now() - FRAME_INTERVAL,
        pending_frame_flush: false,
        mouse_buttons_mask: 0,
    };

    if let Err(err) = session.render_and_publish(true, true).await {
        session.emit_error("load_error", err);
        return;
    }
    session.drain_host_bridge();
    session.sync_ime();

    session.run_loop(cmd_rx).await;
}

/// Resolve an `open.entry` value and optional `app_root` into `(url_string,
/// optional_canonical_app_root)`, enforcing strict path-jail containment when
/// `sandbox == true` or when an explicit `app_root` is provided.
pub(crate) fn resolve_entry_and_root(
    entry: &str,
    app_root: Option<&str>,
    sandbox: bool,
) -> Result<(String, Option<PathBuf>), (&'static str, String)> {
    let trimmed = entry.trim();
    if trimmed.is_empty() {
        return Err(("load_error", "open.entry must not be empty".to_string()));
    }

    if trimmed.starts_with("data:") {
        let parsed = url::Url::parse(trimmed)
            .map_err(|e| ("load_error", format!("invalid data: URL: {e}")))?;
        let canon_root = if let Some(root_str) = app_root.map(str::trim).filter(|s| !s.is_empty()) {
            let canon = std::fs::canonicalize(root_str)
                .map_err(|e| ("load_error", format!("invalid app_root '{root_str}': {e}")))?;
            if !canon.is_dir() {
                return Err((
                    "load_error",
                    format!("app_root is not a directory: {}", canon.display()),
                ));
            }
            Some(canon)
        } else {
            None
        };
        return Ok((parsed.to_string(), canon_root));
    }

    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        if sandbox {
            return Err((
                "sandbox",
                format!("network entry URL blocked in sandbox mode: {trimmed}"),
            ));
        }
        let parsed = url::Url::parse(trimmed)
            .map_err(|e| ("load_error", format!("invalid entry URL: {e}")))?;
        return Ok((parsed.to_string(), None));
    }

    let entry_path = if trimmed.starts_with("file://") {
        let parsed = url::Url::parse(trimmed)
            .map_err(|e| ("load_error", format!("invalid file:// entry URL: {e}")))?;
        parsed.to_file_path().map_err(|_| {
            (
                "load_error",
                format!("unresolvable file:// entry: {trimmed}"),
            )
        })?
    } else {
        PathBuf::from(trimmed)
    };

    let raw_root = match app_root.map(str::trim).filter(|s| !s.is_empty()) {
        Some(r) => PathBuf::from(r),
        None => entry_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .ok_or_else(|| {
                (
                    "load_error",
                    format!(
                        "entry path has no parent directory: {}",
                        entry_path.display()
                    ),
                )
            })?,
    };

    let canon_root = std::fs::canonicalize(&raw_root).map_err(|e| {
        (
            "load_error",
            format!("app_root '{}' cannot be resolved: {e}", raw_root.display()),
        )
    })?;
    if !canon_root.is_dir() {
        return Err((
            "load_error",
            format!("app_root is not a directory: {}", canon_root.display()),
        ));
    }

    let canon_entry = match std::fs::canonicalize(&entry_path) {
        Ok(p) => p,
        Err(err) => {
            if lexical_escapes_root(&entry_path, &canon_root) {
                return Err((
                    "sandbox",
                    format!(
                        "entry '{}' escapes app_root '{}'",
                        entry_path.display(),
                        canon_root.display()
                    ),
                ));
            }
            return Err((
                "load_error",
                format!("entry '{}' cannot be opened: {err}", entry_path.display()),
            ));
        }
    };

    if (sandbox || app_root.is_some()) && !canon_entry.starts_with(&canon_root) {
        return Err((
            "sandbox",
            format!(
                "entry '{}' escapes app_root '{}'",
                canon_entry.display(),
                canon_root.display()
            ),
        ));
    }

    if !canon_entry.is_file() {
        return Err((
            "load_error",
            format!("entry is not a regular file: {}", canon_entry.display()),
        ));
    }

    let url = url::Url::from_file_path(&canon_entry).map_err(|_| {
        (
            "load_error",
            format!(
                "failed to build file:// URL for '{}'",
                canon_entry.display()
            ),
        )
    })?;
    Ok((url.to_string(), Some(canon_root)))
}

fn lexical_escapes_root(entry: &Path, canon_root: &Path) -> bool {
    let mut stack: Vec<std::ffi::OsString> = Vec::new();
    let has_parent_dir = entry
        .components()
        .any(|c| matches!(c, Component::ParentDir));
    if !has_parent_dir {
        return false;
    }
    let abs = if entry.is_absolute() {
        entry.to_path_buf()
    } else if let Ok(cwd) = std::env::current_dir() {
        cwd.join(entry)
    } else {
        return true;
    };
    for comp in abs.components() {
        match comp {
            Component::Prefix(p) => stack.push(p.as_os_str().to_os_string()),
            Component::RootDir => stack.push(std::ffi::OsString::from("/")),
            Component::CurDir => {}
            Component::ParentDir => {
                if stack.len() > 1 {
                    stack.pop();
                }
            }
            Component::Normal(seg) => stack.push(seg.to_os_string()),
        }
    }
    let mut normalized = PathBuf::new();
    for seg in stack {
        normalized.push(seg);
    }
    !normalized.starts_with(canon_root)
}

fn is_touch_move(cmd: &SessionCmd) -> bool {
    matches!(cmd, SessionCmd::Touch { phase, .. } if phase == "move")
}

fn is_mouse_move(cmd: &SessionCmd) -> bool {
    matches!(cmd, SessionCmd::Mouse { phase, .. } if phase.eq_ignore_ascii_case("move"))
}

fn is_timeout_error(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    lower.contains("js_timeout")
        || lower.contains("timed out")
        || lower.contains("timeout")
        || lower.contains("terminated")
}
