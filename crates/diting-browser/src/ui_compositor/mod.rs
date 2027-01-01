//! Generic UI compositor protocol face (`--ui-compositor[=<PATH>]`).
//!
//! Serves NDJSON control/events over a Unix Domain Socket alongside the HTTP
//! server face and publishes XRGB8888 frames through POSIX shared memory.
//! Contains zero product-specific business logic and zero `unsafe` (R3).

use std::path::PathBuf;

/// Default Unix Domain Socket path when `--ui-compositor` is passed without
/// an explicit path and `DITING_UI_SOCKET` is unset.
pub const DEFAULT_UI_SOCKET: &str = "/run/diting-ui.sock";

/// Environment variable overriding [`DEFAULT_UI_SOCKET`].
pub const UI_SOCKET_ENV: &str = "DITING_UI_SOCKET";

#[cfg(all(any(target_os = "linux", target_os = "android"), feature = "gpu"))]
pub(crate) mod dmabuf_sink;
#[cfg(feature = "screenshot")]
mod host_bridge;
#[cfg(feature = "screenshot")]
mod ime;
#[cfg(feature = "screenshot")]
pub(crate) mod input_map;
#[cfg(feature = "screenshot")]
pub(crate) mod media_loader;
mod preview;
#[cfg(feature = "screenshot")]
pub(crate) mod session;
#[cfg(feature = "screenshot")]
pub(crate) mod shm;

#[cfg(all(test, feature = "screenshot"))]
mod tests;

pub use preview::{preview_routes, run_preview_cli};

/// Resolve the default UI compositor socket path (`DITING_UI_SOCKET` if
/// non-empty, else `/run/diting-ui.sock`).
pub fn resolve_default_socket() -> PathBuf {
    if let Ok(val) = std::env::var(UI_SOCKET_ENV) {
        let trimmed = val.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    PathBuf::from(DEFAULT_UI_SOCKET)
}

/// Parse `--ui-compositor`, `--ui-compositor=<PATH>`, or `--ui-compositor <PATH>`
/// (when the following argument does not begin with `-`). Returns `None` if the
/// flag is absent.
pub fn parse_cli_flag(args: &[String]) -> Option<PathBuf> {
    let mut i = 1usize;
    while i < args.len() {
        let arg = args[i].as_str();
        if arg == "--ui-compositor" {
            if let Some(next) = args.get(i + 1)
                && !next.is_empty()
                && !next.starts_with('-')
            {
                return Some(PathBuf::from(next));
            }
            return Some(resolve_default_socket());
        }
        if let Some(rest) = arg.strip_prefix("--ui-compositor=") {
            let trimmed = rest.trim();
            if trimmed.is_empty() {
                return Some(resolve_default_socket());
            }
            return Some(PathBuf::from(trimmed));
        }
        i += 1;
    }
    None
}

#[cfg(feature = "screenshot")]
mod wire {
    #[cfg(unix)]
    use std::sync::Arc;

    use serde::{Deserialize, Serialize};
    use serde_json::Value;

    use super::ime::ImeRect;
    use super::shm::DirtyRect;

    const DEFAULT_HEAP_CAP_MB: usize = 48;

    fn default_true() -> bool {
        true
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
        /// Optional read-only local directories permitted for `baize-media://`,
        /// `diting-media://`, and jailed `file://` image reads.
        #[serde(default)]
        pub media_roots: Vec<String>,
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
        /// Legacy alias for `watchdog_load_ms`.
        #[serde(default)]
        pub load_timeout_ms: Option<u64>,
        /// Legacy alias for `watchdog_interact_ms`.
        #[serde(default)]
        pub interact_timeout_ms: Option<u64>,
        /// Initial page load V8 watchdog threshold in ms (default 200, clamped 10..=5000).
        #[serde(default)]
        pub watchdog_load_ms: Option<u64>,
        /// Per-interaction/timer/host-callback V8 watchdog threshold in ms (default 100, clamped 10..=5000).
        #[serde(default)]
        pub watchdog_interact_ms: Option<u64>,
        /// Consecutive V8 watchdog timeouts allowed before emitting fatal `error`
        /// and closing the session (default 3, clamped 1..=20).
        #[serde(default)]
        pub watchdog_max_consecutive: Option<u32>,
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
            #[serde(default)]
            id: u8,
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
            #[serde(default)]
            repeat: bool,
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
        /// Optional host acknowledgement that DRM/KMS scanout has finished
        /// reading `slot` (`0` or `1`) on a double-buffered surface.
        FrameReleased {
            #[serde(default)]
            session: String,
            slot: u8,
        },
        Close {
            #[serde(default)]
            session: String,
        },
    }

    /// Commands routed to an already-open [`super::session::SurfaceHandle`] worker thread.
    #[derive(Clone, Debug)]
    pub enum SessionCmd {
        Touch {
            phase: String,
            id: u8,
            x: f64,
            y: f64,
        },
        Key {
            phase: String,
            key: String,
            code: Option<String>,
            text: Option<String>,
            modifiers: i64,
            repeat: bool,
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
        FrameReleased {
            slot: u8,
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
        JsWarning {
            session: String,
            code: &'static str,
            task: String,
            message: String,
            consecutive: u32,
            max_consecutive: u32,
        },
        AudioOpen {
            session: String,
            sample_rate: u32,
            channels: u16,
            format: &'static str,
            block_frames: u32,
            transport: &'static str,
            background_policy: &'static str,
            #[cfg(unix)]
            #[serde(skip)]
            memfd: Option<Arc<std::os::fd::OwnedFd>>,
        },
        AudioBlock {
            session: String,
            pcm_b64: String,
        },
        AudioClose {
            session: String,
        },
        Error {
            session: String,
            code: &'static str,
            message: String,
        },
    }
}

#[cfg(feature = "screenshot")]
pub use wire::{ClientCommand, CompositorEvent, DmaBufWireInfo, OpenParams, SessionCmd};

#[cfg(feature = "screenshot")]
pub(crate) const EVENT_CHANNEL_CAP: usize = 128;

#[cfg(all(feature = "screenshot", unix))]
mod unix_server {
    use std::os::unix::fs::{DirBuilderExt, FileTypeExt, PermissionsExt};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::{UnixListener, UnixStream};
    use tokio::sync::{mpsc, watch};

    use super::EVENT_CHANNEL_CAP;
    use super::session::{ClientCommand, CompositorEvent, SessionCmd, SurfaceHandle};

    /// Maximum accepted byte length of one inbound NDJSON command line over UDS (4 MiB).
    pub(crate) const MAX_UDS_LINE_BYTES: usize = 4 * 1024 * 1024;

    static NEXT_BIND_STAGE_SEQ: AtomicU64 = AtomicU64::new(1);

    /// Running UI compositor UDS server handle. Call [`Self::shutdown`] on
    /// graceful daemon exit to stop accepting, close live surfaces, and unlink
    /// the socket path cleanly.
    pub struct UiCompositorHandle {
        socket_path: PathBuf,
        stop_tx: watch::Sender<bool>,
        task: Option<tokio::task::JoinHandle<()>>,
    }

    impl UiCompositorHandle {
        #[cfg(test)]
        pub fn socket_path(&self) -> &Path {
            &self.socket_path
        }

        pub async fn shutdown(mut self) {
            let _ = self.stop_tx.send(true);
            if let Some(task) = self.task.take() {
                let _ = tokio::time::timeout(Duration::from_secs(3), task).await;
            }
            cleanup_socket_file(&self.socket_path);
        }
    }

    impl Drop for UiCompositorHandle {
        fn drop(&mut self) {
            let _ = self.stop_tx.send(true);
            cleanup_socket_file(&self.socket_path);
        }
    }

    /// Bind `socket_path` (removing any stale Unix socket first, setting mode
    /// `0o600` inside a private `0o700` staging directory before atomically
    /// publishing at `socket_path` to eliminate any bind-chmod TOCTOU window)
    /// and spawn the background accept loop.
    pub async fn start(socket_path: PathBuf) -> Result<UiCompositorHandle, String> {
        prepare_socket_path(&socket_path)?;
        let listener = bind_socket_0600_no_toctou(&socket_path)?;

        tracing::info!("ui-compositor listening on {}", socket_path.display());

        let (stop_tx, stop_rx) = watch::channel(false);
        let sock_for_task = socket_path.clone();
        let task = tokio::spawn(async move {
            accept_loop(listener, sock_for_task, stop_rx).await;
        });

        Ok(UiCompositorHandle {
            socket_path,
            stop_tx,
            task: Some(task),
        })
    }

    fn bind_socket_0600_no_toctou(socket_path: &Path) -> Result<UnixListener, String> {
        let parent = socket_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));

        // Create an exclusive `0o700` sibling staging directory so no other
        // local user can traverse or connect to the socket before `chmod 0600`
        // completes, then atomically `rename` the socket into place (zero `unsafe`, R3).
        let mut stage_dir: Option<PathBuf> = None;
        for _ in 0..64 {
            let seq = NEXT_BIND_STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
            let tag = (u64::from(std::process::id())
                .wrapping_mul(2_654_435_761)
                .wrapping_add(seq))
                & 0xFFFF;
            let candidate = parent.join(format!(".d{tag:04x}"));
            match std::fs::DirBuilder::new().mode(0o700).create(&candidate) {
                Ok(()) => {
                    stage_dir = Some(candidate);
                    break;
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => {
                    return Err(format!(
                        "failed to create 0o700 staging directory for UI socket {}: {e}",
                        socket_path.display()
                    ));
                }
            }
        }
        let stage_dir = stage_dir.ok_or_else(|| {
            format!(
                "failed to allocate unique 0o700 staging directory for UI socket {}",
                socket_path.display()
            )
        })?;
        let staged_sock = stage_dir.join("s");

        let bind_res = (|| -> Result<UnixListener, String> {
            let listener = UnixListener::bind(&staged_sock).map_err(|e| {
                format!(
                    "failed to bind staged UI socket {} for {}: {e}",
                    staged_sock.display(),
                    socket_path.display()
                )
            })?;
            std::fs::set_permissions(&staged_sock, std::fs::Permissions::from_mode(0o600))
                .map_err(|e| {
                    format!(
                        "failed to set 0o600 permissions on UI socket {}: {e}",
                        socket_path.display()
                    )
                })?;
            std::fs::rename(&staged_sock, socket_path).map_err(|e| {
                format!(
                    "failed to atomically publish UI socket {}: {e}",
                    socket_path.display()
                )
            })?;
            Ok(listener)
        })();

        if bind_res.is_err() {
            cleanup_socket_file(&staged_sock);
        }
        let _ = std::fs::remove_dir(&stage_dir);
        bind_res
    }

    fn prepare_socket_path(path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
            && !parent.exists()
        {
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(parent)
                .map_err(|e| {
                    format!(
                        "failed to create parent directory for UI socket {}: {e}",
                        path.display()
                    )
                })?;
        }
        match std::fs::symlink_metadata(path) {
            Ok(meta) => {
                if meta.file_type().is_socket() {
                    std::fs::remove_file(path).map_err(|e| {
                        format!("failed to remove stale UI socket {}: {e}", path.display())
                    })?;
                } else {
                    return Err(format!(
                        "refusing to overwrite non-socket file at {}",
                        path.display()
                    ));
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => {
                return Err(format!(
                    "failed to inspect UI socket path {}: {err}",
                    path.display()
                ));
            }
        }
        Ok(())
    }

    fn cleanup_socket_file(path: &Path) {
        if let Ok(meta) = std::fs::symlink_metadata(path)
            && meta.file_type().is_socket()
        {
            let _ = std::fs::remove_file(path);
        }
    }

    async fn accept_loop(
        listener: UnixListener,
        socket_path: PathBuf,
        mut stop_rx: watch::Receiver<bool>,
    ) {
        let mut active_conns: tokio::task::JoinSet<()> = tokio::task::JoinSet::new();
        loop {
            tokio::select! {
                res = listener.accept() => {
                    match res {
                        Ok((stream, _addr)) => {
                            let conn_stop = stop_rx.clone();
                            active_conns.spawn(async move {
                                handle_connection(stream, conn_stop).await;
                            });
                        }
                        Err(err) => {
                            tracing::warn!(
                                "ui-compositor accept error on {}: {err}",
                                socket_path.display()
                            );
                            tokio::time::sleep(Duration::from_millis(25)).await;
                        }
                    }
                    // Reap finished connections opportunistically.
                    while active_conns.try_join_next().is_some() {}
                }
                _ = stop_rx.changed() => {
                    if *stop_rx.borrow() {
                        break;
                    }
                }
            }
        }

        // Wait briefly for live connections to drop their surfaces and unlink SHM files.
        let _ = tokio::time::timeout(Duration::from_secs(2), async {
            while active_conns.join_next().await.is_some() {}
        })
        .await;
        drop(listener);
        cleanup_socket_file(&socket_path);
    }

    enum BoundedLineRead {
        Eof,
        Line(String),
        TooLong,
    }

    async fn read_line_bounded<R: AsyncBufRead + Unpin>(
        reader: &mut R,
        buf: &mut Vec<u8>,
        max_bytes: usize,
    ) -> std::io::Result<BoundedLineRead> {
        loop {
            let available = reader.fill_buf().await?;
            if available.is_empty() {
                if buf.is_empty() {
                    return Ok(BoundedLineRead::Eof);
                }
                break;
            }
            if let Some(nl_pos) = available.iter().position(|&b| b == b'\n') {
                let take = nl_pos + 1;
                if buf.len().saturating_add(take) > max_bytes {
                    buf.clear();
                    return Ok(BoundedLineRead::TooLong);
                }
                buf.extend_from_slice(&available[..take]);
                reader.consume(take);
                break;
            }
            let avail_len = available.len();
            if buf.len().saturating_add(avail_len) > max_bytes {
                buf.clear();
                return Ok(BoundedLineRead::TooLong);
            }
            buf.extend_from_slice(available);
            reader.consume(avail_len);
        }
        let raw = std::mem::take(buf);
        match String::from_utf8(raw) {
            Ok(s) => Ok(BoundedLineRead::Line(s)),
            Err(e) => Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("invalid UTF-8 on UI compositor UDS: {e}"),
            )),
        }
    }

    async fn handle_connection(stream: UnixStream, mut stop_rx: watch::Receiver<bool>) {
        use std::os::fd::AsRawFd;

        let (read_half, mut write_half) = stream.into_split();
        let mut reader = BufReader::new(read_half);
        let (event_tx, mut event_rx) = mpsc::channel::<CompositorEvent>(EVENT_CHANNEL_CAP);

        let writer_task = tokio::spawn(async move {
            while let Some(ev) = event_rx.recv().await {
                let Ok(mut line) = serde_json::to_string(&ev) else {
                    continue;
                };
                line.push('\n');
                if let CompositorEvent::AudioOpen {
                    memfd: Some(ref fd),
                    ..
                } = ev
                {
                    let raw_fd = fd.as_raw_fd();
                    let bytes = line.as_bytes();
                    let mut sent = 0usize;
                    let mut failed = false;
                    while sent < bytes.len() {
                        if write_half.writable().await.is_err() {
                            failed = true;
                            break;
                        }
                        if sent == 0 {
                            let sock_fd = write_half.as_ref().as_raw_fd();
                            match write_half
                                .as_ref()
                                .try_io(tokio::io::Interest::WRITABLE, || {
                                    diting::diting_js::audio_ring::send_audio_open_with_fd(
                                        sock_fd,
                                        &bytes[sent..],
                                        raw_fd,
                                    )
                                }) {
                                Ok(0) => {
                                    failed = true;
                                    break;
                                }
                                Ok(n) => sent += n,
                                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => continue,
                                Err(_) => {
                                    failed = true;
                                    break;
                                }
                            }
                        } else if write_half.write_all(&bytes[sent..]).await.is_err() {
                            failed = true;
                            break;
                        } else {
                            sent = bytes.len();
                        }
                    }
                    if failed {
                        break;
                    }
                    continue;
                }
                #[cfg(feature = "gpu")]
                if let CompositorEvent::Opened {
                    dmabuf_fds: Some(ref fds),
                    ..
                } = ev
                    && !fds.is_empty()
                {
                    let raw_fds: Vec<std::os::fd::RawFd> =
                        fds.iter().map(AsRawFd::as_raw_fd).collect();
                    let bytes = line.as_bytes();
                    let mut sent = 0usize;
                    let mut failed = false;
                    while sent < bytes.len() {
                        if write_half.writable().await.is_err() {
                            failed = true;
                            break;
                        }
                        let attach: &[std::os::fd::RawFd] = if sent == 0 { &raw_fds } else { &[] };
                        let sock_fd = write_half.as_ref().as_raw_fd();
                        match write_half
                            .as_ref()
                            .try_io(tokio::io::Interest::WRITABLE, || {
                                diting::diting_gpu::dmabuf::send_raw_fd_with_fds(
                                    sock_fd,
                                    &bytes[sent..],
                                    attach,
                                )
                            }) {
                            Ok(0) => {
                                failed = true;
                                break;
                            }
                            Ok(n) => sent += n,
                            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => continue,
                            Err(_) => {
                                failed = true;
                                break;
                            }
                        }
                    }
                    if failed {
                        break;
                    }
                    continue;
                }
                if write_half.write_all(line.as_bytes()).await.is_err() {
                    break;
                }
                if write_half.flush().await.is_err() {
                    break;
                }
            }
        });

        let mut active: Option<SurfaceHandle> = None;
        let mut line_buf: Vec<u8> = Vec::new();

        loop {
            let read_res = tokio::select! {
                r = read_line_bounded(&mut reader, &mut line_buf, MAX_UDS_LINE_BYTES) => r,
                _ = stop_rx.changed() => {
                    if *stop_rx.borrow() {
                        break;
                    }
                    continue;
                }
            };
            let line = match read_res {
                Ok(BoundedLineRead::Eof) | Err(_) => break,
                Ok(BoundedLineRead::TooLong) => {
                    let _ = event_tx.try_send(CompositorEvent::Error {
                        session: active
                            .as_ref()
                            .map(|h| h.session_id().to_string())
                            .unwrap_or_default(),
                        code: "load_error",
                        message: format!(
                            "NDJSON command line exceeds {MAX_UDS_LINE_BYTES} byte limit"
                        ),
                    });
                    break;
                }
                Ok(BoundedLineRead::Line(s)) => s,
            };
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }

            let cmd: ClientCommand = match serde_json::from_str(trimmed) {
                Ok(c) => c,
                Err(err) => {
                    let sess = serde_json::from_str::<serde_json::Value>(trimmed)
                        .ok()
                        .and_then(|v| {
                            v.get("session")
                                .and_then(|s| s.as_str())
                                .map(str::to_string)
                        })
                        .unwrap_or_default();
                    let _ = event_tx.try_send(CompositorEvent::Error {
                        session: sess,
                        code: "load_error",
                        message: format!("invalid NDJSON command: {err}"),
                    });
                    continue;
                }
            };

            match cmd {
                ClientCommand::Open(params) => {
                    if let Some(prev) = active.take() {
                        prev.shutdown().await;
                    }
                    let sess = params.session.clone();
                    match SurfaceHandle::spawn(params, event_tx.clone()) {
                        Ok(handle) => active = Some(handle),
                        Err(err) => {
                            let _ = event_tx.try_send(CompositorEvent::Error {
                                session: sess,
                                code: "load_error",
                                message: err,
                            });
                        }
                    }
                }
                ClientCommand::Close { session } => {
                    if let Some(prev) = active.take() {
                        if session.is_empty() || prev.session_id() == session {
                            prev.shutdown().await;
                        } else {
                            active = Some(prev);
                        }
                    }
                }
                ClientCommand::Touch {
                    session,
                    phase,
                    id,
                    x,
                    y,
                    ..
                } => {
                    dispatch_to_active(
                        &mut active,
                        &session,
                        SessionCmd::Touch { phase, id, x, y },
                    );
                }
                ClientCommand::Key {
                    session,
                    phase,
                    key,
                    code,
                    text,
                    modifiers,
                    repeat,
                } => {
                    dispatch_to_active(
                        &mut active,
                        &session,
                        SessionCmd::Key {
                            phase,
                            key,
                            code,
                            text,
                            modifiers,
                            repeat,
                        },
                    );
                }
                ClientCommand::Mouse {
                    session,
                    phase,
                    x,
                    y,
                    button,
                    buttons,
                    click_count,
                    modifiers,
                } => {
                    dispatch_to_active(
                        &mut active,
                        &session,
                        SessionCmd::Mouse {
                            phase,
                            x,
                            y,
                            button,
                            buttons,
                            click_count,
                            modifiers,
                        },
                    );
                }
                ClientCommand::Wheel {
                    session,
                    x,
                    y,
                    dx,
                    dy,
                    ..
                } => {
                    dispatch_to_active(&mut active, &session, SessionCmd::Wheel { x, y, dx, dy });
                }
                ClientCommand::ThemeUpdate { session, theme } => {
                    dispatch_to_active(&mut active, &session, SessionCmd::ThemeUpdate { theme });
                }
                ClientCommand::Reload { session } => {
                    dispatch_to_active(&mut active, &session, SessionCmd::Reload);
                }
                ClientCommand::TextInput {
                    session,
                    text,
                    submit,
                } => {
                    dispatch_to_active(
                        &mut active,
                        &session,
                        SessionCmd::TextInput { text, submit },
                    );
                }
                ClientCommand::HostReply {
                    session,
                    id,
                    ok,
                    result,
                    error,
                } => {
                    dispatch_to_active(
                        &mut active,
                        &session,
                        SessionCmd::HostReply {
                            id,
                            ok,
                            result,
                            error,
                        },
                    );
                }
                ClientCommand::HostEvent {
                    session,
                    event_type,
                    payload,
                } => {
                    dispatch_to_active(
                        &mut active,
                        &session,
                        SessionCmd::HostEvent {
                            event_type,
                            payload,
                        },
                    );
                }
                ClientCommand::FrameReleased { session, slot } => {
                    dispatch_to_active(&mut active, &session, SessionCmd::FrameReleased { slot });
                }
            }
        }

        if let Some(prev) = active.take() {
            prev.shutdown().await;
        }
        drop(event_tx);
        let _ = tokio::time::timeout(Duration::from_secs(1), writer_task).await;
    }

    fn dispatch_to_active(active: &mut Option<SurfaceHandle>, session: &str, cmd: SessionCmd) {
        let matches_active = active
            .as_ref()
            .is_some_and(|h| session.is_empty() || h.session_id() == session);
        if !matches_active {
            return;
        }
        if let Some(handle) = active.as_ref()
            && !handle.send(cmd)
        {
            *active = None;
        }
    }
}

#[cfg(all(feature = "screenshot", unix))]
pub use unix_server::start;

#[cfg(not(all(feature = "screenshot", unix)))]
mod stub {
    use std::path::PathBuf;

    /// No-op handle on non-Unix targets or builds without `--features screenshot`.
    pub struct UiCompositorHandle;

    impl UiCompositorHandle {
        pub async fn shutdown(self) {}
    }

    /// Return a clear diagnostic error when `--ui-compositor` is requested on a
    /// build without Unix UDS/SHM or the `screenshot` render stack.
    pub async fn start(socket_path: PathBuf) -> Result<UiCompositorHandle, String> {
        Err(format!(
            "--ui-compositor ({}) requires a Unix target compiled with `--features screenshot`",
            socket_path.display()
        ))
    }
}

#[cfg(not(all(feature = "screenshot", unix)))]
pub use stub::start;
