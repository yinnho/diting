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

#[cfg(all(target_os = "linux", feature = "gpu"))]
pub(crate) mod dmabuf_sink;
#[cfg(feature = "screenshot")]
mod host_bridge;
#[cfg(feature = "screenshot")]
mod ime;
#[cfg(feature = "screenshot")]
pub(crate) mod input_map;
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

#[cfg(all(feature = "screenshot", unix))]
mod unix_server {
    use std::os::unix::fs::{FileTypeExt, PermissionsExt};
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::{UnixListener, UnixStream};
    use tokio::sync::{mpsc, watch};

    use super::session::{ClientCommand, CompositorEvent, SessionCmd, SurfaceHandle};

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
    /// `0o600`) and spawn the background accept loop.
    pub async fn start(socket_path: PathBuf) -> Result<UiCompositorHandle, String> {
        prepare_socket_path(&socket_path)?;
        let listener = UnixListener::bind(&socket_path)
            .map_err(|e| format!("failed to bind UI socket {}: {e}", socket_path.display()))?;
        std::fs::set_permissions(&socket_path, std::fs::Permissions::from_mode(0o600)).map_err(
            |e| {
                cleanup_socket_file(&socket_path);
                format!(
                    "failed to set permissions on UI socket {}: {e}",
                    socket_path.display()
                )
            },
        )?;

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

    fn prepare_socket_path(path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
            && !parent.exists()
        {
            std::fs::create_dir_all(parent).map_err(|e| {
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

    async fn handle_connection(stream: UnixStream, mut stop_rx: watch::Receiver<bool>) {
        #[cfg(feature = "gpu")]
        use std::os::fd::AsRawFd;

        let (read_half, mut write_half) = stream.into_split();
        let mut reader = BufReader::new(read_half);
        let (event_tx, mut event_rx) = mpsc::unbounded_channel::<CompositorEvent>();

        let writer_task = tokio::spawn(async move {
            while let Some(ev) = event_rx.recv().await {
                let Ok(mut line) = serde_json::to_string(&ev) else {
                    continue;
                };
                line.push('\n');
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
                        match diting::diting_gpu::dmabuf::send_raw_fd_with_fds(
                            write_half.as_ref().as_raw_fd(),
                            &bytes[sent..],
                            attach,
                        ) {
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
        let mut line = String::new();

        loop {
            line.clear();
            let read_res = tokio::select! {
                r = reader.read_line(&mut line) => r,
                _ = stop_rx.changed() => {
                    if *stop_rx.borrow() {
                        break;
                    }
                    continue;
                }
            };
            let n = match read_res {
                Ok(0) => break,
                Ok(n) => n,
                Err(_) => break,
            };
            if n == 0 {
                break;
            }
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
                    let _ = event_tx.send(CompositorEvent::Error {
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
                            let _ = event_tx.send(CompositorEvent::Error {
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
                    x,
                    y,
                    ..
                } => {
                    dispatch_to_active(&mut active, &session, SessionCmd::Touch { phase, x, y });
                }
                ClientCommand::Key {
                    session,
                    phase,
                    key,
                    code,
                    text,
                    modifiers,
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
