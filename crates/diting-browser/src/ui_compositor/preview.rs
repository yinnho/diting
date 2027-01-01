//! Cross-platform HTTP `/ui` interactive sandbox preview and `diting preview` CLI.
//!
//! Serves an embedded browser preview client (`web/ui-preview.html`), creates
//! sandboxed in-memory preview sessions (`POST /ui/session`), and streams
//! dirty-rect PNG frames with a 24-byte little-endian binary header over
//! WebSocket (`GET /ui/ws/:id`) using the exact same [`SurfaceSession`] as the
//! Unix UDS compositor face. Zero `unsafe` (R3).

use std::path::PathBuf;

use axum::{
    Json, Router,
    http::StatusCode,
    response::{Html, IntoResponse},
    routing::{get, post},
};
use serde_json::{Map, Value, json};

#[cfg(feature = "screenshot")]
use std::collections::HashMap;
#[cfg(feature = "screenshot")]
use std::sync::{Arc, LazyLock, Mutex};
#[cfg(feature = "screenshot")]
use std::time::{Duration, Instant};

#[cfg(feature = "screenshot")]
use crate::ws_upgrade::{Message, WebSocket, WebSocketUpgrade, WebSocketUpgradeRejection};
#[cfg(feature = "screenshot")]
use axum::extract::{Path as AxumPath, State};
#[cfg(feature = "screenshot")]
use axum::response::Response;
#[cfg(feature = "screenshot")]
use base64::Engine as _;
#[cfg(feature = "screenshot")]
use serde::Deserialize;
#[cfg(feature = "screenshot")]
use tokio::sync::mpsc;

#[cfg(feature = "screenshot")]
use super::session::{
    ClientCommand, CompositorEvent, OpenParams, SessionCmd, SurfaceHandle, resolve_entry_and_root,
};
#[cfg(feature = "screenshot")]
use super::shm::{DirtyRect, FramePatch};

const PREVIEW_HTML: &str = include_str!("../../../../web/ui-preview.html");

const DEFAULT_PREVIEW_WIDTH: u32 = 900;
const DEFAULT_PREVIEW_HEIGHT: u32 = 700;
const MAX_CLI_VIEWPORT_PX: u32 = 8192;
const DEFAULT_LOAD_TIMEOUT_MS: u64 = 500;
const DEFAULT_INTERACT_TIMEOUT_MS: u64 = 50;
const MAX_TIMEOUT_MS: u64 = 600_000;
const DEFAULT_HEAP_CAP_MB: usize = 48;
const MAX_HEAP_CAP_MB: usize = 4096;

#[cfg(feature = "screenshot")]
const MAX_INLINE_HTML_BYTES: usize = 4 * 1024 * 1024;
#[cfg(feature = "screenshot")]
const MAX_SESSION_DIM: u32 = 4096;
#[cfg(feature = "screenshot")]
const MAX_PREVIEW_SESSIONS: usize = 16;
#[cfg(feature = "screenshot")]
pub(crate) const MAX_WS_PER_SESSION: usize = 2;
#[cfg(feature = "screenshot")]
pub(crate) const MAX_TOTAL_PREVIEW_WS: usize = 32;
#[cfg(feature = "screenshot")]
const PREVIEW_PATCH_CHANNEL_CAP: usize = 4;
#[cfg(feature = "screenshot")]
const SESSION_IDLE_TTL: Duration = Duration::from_secs(120);
#[cfg(feature = "screenshot")]
const BINARY_HEADER_BYTES: usize = 24;

const PREVIEW_CLI_HELP: &str = "\
diting preview — interactive browser-streamed preview for local HTML/CSS/JS bundles

USAGE:
    diting preview <path/to/index.html> [OPTIONS]

OPTIONS:
    --width <PX>                  viewport width in CSS px (default: 900, range 1..=8192)
    --height <PX>                 viewport height in CSS px (default: 700, range 1..=8192)
    --port <PORT>                 loopback TCP port to bind (default: 0 = ephemeral)
    --open                        open the preview URL in the OS default browser
    --sandbox                     enable offline sandbox + app-root path jail (default: on)
    --no-sandbox                  disable offline network blocking (keeps local file path jail)
    --app-root <DIR>              path jail root directory (default: parent dir of entry file)
    --theme <JSON>                JSON object of CSS variables to inject on :root
    --font-dir <DIR>              extra font fallback directory or path list
    --load-timeout-ms <MS>        load script watchdog limit in ms (default: 500)
    --interact-timeout-ms <MS>    per-interaction JS watchdog limit in ms (default: 50)
    --heap-cap-mb <MB>            per-session strict V8 heap limit in MiB (default: 48)
    --help, -h                    print usage to stderr and exit 0";

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PreviewCliOpts {
    pub entry: PathBuf,
    pub width: u32,
    pub height: u32,
    pub port: u16,
    pub open: bool,
    pub sandbox: bool,
    pub app_root: Option<PathBuf>,
    pub theme: Option<Map<String, Value>>,
    pub font_dir: Option<String>,
    pub load_timeout_ms: u64,
    pub interact_timeout_ms: u64,
    pub heap_cap_mb: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum PreviewParseOutcome {
    Help,
    Run(PreviewCliOpts),
}

/// Parse arguments after `diting preview`. Pure function for unit testing.
pub(crate) fn parse_preview_cli_args(args: &[String]) -> Result<PreviewParseOutcome, String> {
    if args.iter().any(|a| a == "--help" || a == "-h") {
        return Ok(PreviewParseOutcome::Help);
    }

    let mut entry: Option<PathBuf> = None;
    let mut width = DEFAULT_PREVIEW_WIDTH;
    let mut height = DEFAULT_PREVIEW_HEIGHT;
    let mut port: u16 = 0;
    let mut open = false;
    let mut sandbox = true;
    let mut app_root: Option<PathBuf> = None;
    let mut theme: Option<Map<String, Value>> = None;
    let mut font_dir: Option<String> = None;
    let mut load_timeout_ms = DEFAULT_LOAD_TIMEOUT_MS;
    let mut interact_timeout_ms = DEFAULT_INTERACT_TIMEOUT_MS;
    let mut heap_cap_mb = DEFAULT_HEAP_CAP_MB;

    let mut i = 0usize;
    while i < args.len() {
        let raw = args[i].as_str();
        let (flag, inline_val) = match raw.split_once('=') {
            Some((k, v)) if k.starts_with("--") => (k, Some(v)),
            _ => (raw, None),
        };

        let take_val =
            |idx: &mut usize, inline: Option<&str>, name: &str| -> Result<String, String> {
                if let Some(v) = inline {
                    return Ok(v.to_string());
                }
                let next = args
                    .get(*idx + 1)
                    .ok_or_else(|| format!("missing value for {name}"))?;
                *idx += 1;
                Ok(next.clone())
            };

        match flag {
            "--width" => {
                let v = take_val(&mut i, inline_val, "--width")?;
                width = parse_u32_range(&v, "--width", 1, MAX_CLI_VIEWPORT_PX)?;
            }
            "--height" => {
                let v = take_val(&mut i, inline_val, "--height")?;
                height = parse_u32_range(&v, "--height", 1, MAX_CLI_VIEWPORT_PX)?;
            }
            "--port" => {
                let v = take_val(&mut i, inline_val, "--port")?;
                port = v
                    .trim()
                    .parse::<u16>()
                    .map_err(|_| format!("invalid --port {v:?}: expected integer 0..=65535"))?;
            }
            "--open" => {
                if inline_val.is_some() {
                    return Err("--open does not accept a value".to_string());
                }
                open = true;
            }
            "--sandbox" => {
                if inline_val.is_some() {
                    return Err("--sandbox does not accept a value".to_string());
                }
                sandbox = true;
            }
            "--no-sandbox" => {
                if inline_val.is_some() {
                    return Err("--no-sandbox does not accept a value".to_string());
                }
                sandbox = false;
            }
            "--app-root" => {
                let v = take_val(&mut i, inline_val, "--app-root")?;
                if v.trim().is_empty() {
                    return Err("--app-root must not be empty".to_string());
                }
                app_root = Some(PathBuf::from(v));
            }
            "--theme" => {
                let v = take_val(&mut i, inline_val, "--theme")?;
                let parsed: Value =
                    serde_json::from_str(&v).map_err(|e| format!("invalid --theme JSON: {e}"))?;
                let obj = parsed
                    .as_object()
                    .cloned()
                    .ok_or_else(|| "--theme must be a JSON object".to_string())?;
                theme = Some(obj);
            }
            "--font-dir" => {
                let v = take_val(&mut i, inline_val, "--font-dir")?;
                if v.trim().is_empty() {
                    return Err("--font-dir must not be empty".to_string());
                }
                font_dir = Some(v);
            }
            "--load-timeout-ms" => {
                let v = take_val(&mut i, inline_val, "--load-timeout-ms")?;
                load_timeout_ms = parse_u64_range(&v, "--load-timeout-ms", 10, MAX_TIMEOUT_MS)?;
            }
            "--interact-timeout-ms" => {
                let v = take_val(&mut i, inline_val, "--interact-timeout-ms")?;
                interact_timeout_ms =
                    parse_u64_range(&v, "--interact-timeout-ms", 10, MAX_TIMEOUT_MS)?;
            }
            "--heap-cap-mb" => {
                let v = take_val(&mut i, inline_val, "--heap-cap-mb")?;
                heap_cap_mb = parse_usize_range(&v, "--heap-cap-mb", 4, MAX_HEAP_CAP_MB)?;
            }
            other if other.starts_with('-') => {
                return Err(format!("unrecognized option {other:?}"));
            }
            positional => {
                if entry.is_some() {
                    return Err(format!(
                        "unexpected extra positional argument {positional:?}"
                    ));
                }
                entry = Some(PathBuf::from(positional));
            }
        }
        i += 1;
    }

    let entry =
        entry.ok_or_else(|| "missing required <path/to/index.html> argument".to_string())?;
    Ok(PreviewParseOutcome::Run(PreviewCliOpts {
        entry,
        width,
        height,
        port,
        open,
        sandbox,
        app_root,
        theme,
        font_dir,
        load_timeout_ms,
        interact_timeout_ms,
        heap_cap_mb,
    }))
}

fn parse_u32_range(raw: &str, name: &str, min: u32, max: u32) -> Result<u32, String> {
    let n = raw
        .trim()
        .parse::<u32>()
        .map_err(|_| format!("invalid {name} {raw:?}: expected integer {min}..={max}"))?;
    if !(min..=max).contains(&n) {
        return Err(format!("{name} out of range ({n}): expected {min}..={max}"));
    }
    Ok(n)
}

fn parse_u64_range(raw: &str, name: &str, min: u64, max: u64) -> Result<u64, String> {
    let n = raw
        .trim()
        .parse::<u64>()
        .map_err(|_| format!("invalid {name} {raw:?}: expected integer {min}..={max}"))?;
    if !(min..=max).contains(&n) {
        return Err(format!("{name} out of range ({n}): expected {min}..={max}"));
    }
    Ok(n)
}

fn parse_usize_range(raw: &str, name: &str, min: usize, max: usize) -> Result<usize, String> {
    let n = raw
        .trim()
        .parse::<usize>()
        .map_err(|_| format!("invalid {name} {raw:?}: expected integer {min}..={max}"))?;
    if !(min..=max).contains(&n) {
        return Err(format!("{name} out of range ({n}): expected {min}..={max}"));
    }
    Ok(n)
}

/// HTTP routes merged into Diting's core router for interactive sandboxed UI preview.
pub fn preview_routes() -> Router {
    Router::new()
        .route("/ui", get(ui_page_handler))
        .route("/ui.html", get(ui_page_handler))
        .route("/ui/meta", get(ui_meta_server_handler))
        .route(
            "/ui/session",
            post(create_ui_session_handler)
                .layer(axum::extract::DefaultBodyLimit::max(5 * 1024 * 1024)),
        )
        .route("/ui/ws/{id}", get(ui_ws_server_handler))
}

async fn ui_page_handler() -> Html<&'static str> {
    Html(PREVIEW_HTML)
}

async fn ui_meta_server_handler() -> Json<Value> {
    Json(json!({
        "mode": "server",
        "screenshot": cfg!(feature = "screenshot"),
    }))
}

#[cfg(not(feature = "screenshot"))]
async fn create_ui_session_handler() -> impl IntoResponse {
    (
        StatusCode::NOT_IMPLEMENTED,
        Json(json!({
            "error": "UI preview requires a build compiled with --features screenshot",
            "error_kind": "not_implemented",
        })),
    )
}

#[cfg(not(feature = "screenshot"))]
async fn ui_ws_server_handler() -> impl IntoResponse {
    (
        StatusCode::NOT_IMPLEMENTED,
        Json(json!({
            "error": "UI preview WebSocket requires a build compiled with --features screenshot",
            "error_kind": "not_implemented",
        })),
    )
}

#[cfg(not(feature = "screenshot"))]
pub async fn run_preview_cli(args: &[String]) -> i32 {
    match parse_preview_cli_args(args) {
        Ok(PreviewParseOutcome::Help) => {
            eprintln!("{PREVIEW_CLI_HELP}");
            0
        }
        Err(msg) => {
            eprintln!("diting preview: {msg}\n\n{PREVIEW_CLI_HELP}");
            2
        }
        Ok(PreviewParseOutcome::Run(_)) => {
            eprintln!("diting preview: requires a build compiled with --features screenshot");
            1
        }
    }
}

#[cfg(feature = "screenshot")]
mod enabled {
    use super::*;

    fn default_width() -> u32 {
        DEFAULT_PREVIEW_WIDTH
    }

    fn default_height() -> u32 {
        DEFAULT_PREVIEW_HEIGHT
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

    #[derive(Debug, Deserialize)]
    pub(super) struct CreateUiSessionRequest {
        pub html: String,
        #[serde(default = "default_width")]
        pub width: u32,
        #[serde(default = "default_height")]
        pub height: u32,
        #[serde(default)]
        pub theme: Option<Value>,
        #[serde(default)]
        pub title: Option<String>,
        #[serde(default = "default_load_timeout_ms")]
        pub load_timeout_ms: u64,
        #[serde(default = "default_interact_timeout_ms")]
        pub interact_timeout_ms: u64,
        #[serde(default = "default_heap_cap_mb")]
        pub heap_cap_mb: usize,
    }

    struct PendingUiSession {
        params: OpenParams,
        #[allow(dead_code)]
        title: Option<String>,
        last_used_at: Instant,
        active_conns: usize,
    }

    struct PreviewSessionStore {
        sessions: HashMap<String, PendingUiSession>,
        total_ws: usize,
    }

    static UI_SESSIONS: LazyLock<Mutex<PreviewSessionStore>> = LazyLock::new(|| {
        Mutex::new(PreviewSessionStore {
            sessions: HashMap::new(),
            total_ws: 0,
        })
    });

    fn evict_expired(map: &mut HashMap<String, PendingUiSession>) {
        let now = Instant::now();
        map.retain(|_, entry| {
            entry.active_conns > 0 || now.duration_since(entry.last_used_at) < SESSION_IDLE_TTL
        });
    }

    /// Pack a dirty-rect PNG patch with the 24-byte little-endian header:
    /// `[seq:u32, x:u32, y:u32, w:u32, h:u32, render_ms:u32, png_bytes...]`.
    pub(crate) fn encode_binary_frame(
        seq: u64,
        dirty: DirtyRect,
        render_ms: u64,
        png_bytes: &[u8],
    ) -> Vec<u8> {
        let mut out = Vec::with_capacity(BINARY_HEADER_BYTES + png_bytes.len());
        out.extend_from_slice(&(seq.min(u32::MAX as u64) as u32).to_le_bytes());
        out.extend_from_slice(&dirty.x.to_le_bytes());
        out.extend_from_slice(&dirty.y.to_le_bytes());
        out.extend_from_slice(&dirty.w.to_le_bytes());
        out.extend_from_slice(&dirty.h.to_le_bytes());
        out.extend_from_slice(&(render_ms.min(u32::MAX as u64) as u32).to_le_bytes());
        out.extend_from_slice(png_bytes);
        out
    }

    pub(super) async fn create_ui_session_handler(
        Json(req): Json<CreateUiSessionRequest>,
    ) -> Response {
        if req.html.trim().is_empty() {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "error": "html must not be empty",
                    "error_kind": "bad_request",
                })),
            )
                .into_response();
        }
        if req.html.len() > MAX_INLINE_HTML_BYTES {
            return (
                StatusCode::PAYLOAD_TOO_LARGE,
                Json(json!({
                    "error": format!(
                        "html exceeds maximum inline size ({} > {} bytes)",
                        req.html.len(),
                        MAX_INLINE_HTML_BYTES
                    ),
                    "error_kind": "payload_too_large",
                })),
            )
                .into_response();
        }
        if !(1..=MAX_SESSION_DIM).contains(&req.width)
            || !(1..=MAX_SESSION_DIM).contains(&req.height)
        {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "error": format!(
                        "width and height must be within 1..={MAX_SESSION_DIM} (got {}x{})",
                        req.width, req.height
                    ),
                    "error_kind": "bad_request",
                })),
            )
                .into_response();
        }
        if let Some(theme) = &req.theme
            && !theme.is_object()
        {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "error": "theme must be a JSON object",
                    "error_kind": "bad_request",
                })),
            )
                .into_response();
        }

        let id = uuid::Uuid::new_v4().to_string();
        let b64 = base64::engine::general_purpose::STANDARD.encode(req.html.as_bytes());
        let data_url = format!("data:text/html;charset=utf-8;base64,{b64}");

        // Inline `/ui/session` is ALWAYS strictly sandboxed with zero host FS access.
        let params = OpenParams {
            session: id.clone(),
            entry: data_url,
            width: req.width,
            height: req.height,
            sandbox: true,
            app_root: None,
            media_roots: Vec::new(),
            state_path: None,
            theme: req.theme,
            preload_js: None,
            double_buffer: false,
            dmabuf: false,
            load_timeout_ms: Some(req.load_timeout_ms.clamp(10, 30_000)),
            interact_timeout_ms: Some(req.interact_timeout_ms.clamp(10, 10_000)),
            watchdog_load_ms: None,
            watchdog_interact_ms: None,
            watchdog_max_consecutive: None,
            heap_cap_mb: req.heap_cap_mb.clamp(4, 2048),
        };

        {
            let mut store = UI_SESSIONS
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            evict_expired(&mut store.sessions);
            if store.sessions.len() >= MAX_PREVIEW_SESSIONS {
                return (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(json!({
                        "error": format!(
                            "too many active /ui preview sessions (cap {MAX_PREVIEW_SESSIONS})"
                        ),
                        "error_kind": "service_unavailable",
                    })),
                )
                    .into_response();
            }
            store.sessions.insert(
                id.clone(),
                PendingUiSession {
                    params,
                    title: req.title.clone(),
                    last_used_at: Instant::now(),
                    active_conns: 0,
                },
            );
        }

        let mut body = json!({
            "session_id": id,
            "url": format!("/ui?session={id}"),
            "ws": format!("/ui/ws/{id}"),
            "width": req.width,
            "height": req.height,
        });
        if let Some(title) = req.title {
            body["title"] = Value::String(title);
        }
        (StatusCode::OK, Json(body)).into_response()
    }

    enum WsAcquireError {
        NotFound,
        PerSessionLimit,
        GlobalLimit,
    }

    struct ActiveConnGuard {
        session_id: Option<String>,
    }

    impl ActiveConnGuard {
        fn try_acquire(session_id: &str) -> Result<(OpenParams, Self), WsAcquireError> {
            let mut store = UI_SESSIONS
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            evict_expired(&mut store.sessions);
            if store.total_ws >= MAX_TOTAL_PREVIEW_WS {
                if !store.sessions.contains_key(session_id) {
                    return Err(WsAcquireError::NotFound);
                }
                return Err(WsAcquireError::GlobalLimit);
            }
            let Some(entry) = store.sessions.get_mut(session_id) else {
                return Err(WsAcquireError::NotFound);
            };
            if entry.active_conns >= MAX_WS_PER_SESSION {
                return Err(WsAcquireError::PerSessionLimit);
            }
            entry.active_conns = entry.active_conns.saturating_add(1);
            entry.last_used_at = Instant::now();
            let params = entry.params.clone();
            store.total_ws = store.total_ws.saturating_add(1);
            Ok((
                params,
                Self {
                    session_id: Some(session_id.to_string()),
                },
            ))
        }

        fn try_acquire_cli() -> Option<Self> {
            let mut store = UI_SESSIONS
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if store.total_ws >= MAX_TOTAL_PREVIEW_WS {
                return None;
            }
            store.total_ws = store.total_ws.saturating_add(1);
            Some(Self { session_id: None })
        }
    }

    impl Drop for ActiveConnGuard {
        fn drop(&mut self) {
            let mut store = UI_SESSIONS
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            store.total_ws = store.total_ws.saturating_sub(1);
            if let Some(ref sid) = self.session_id
                && let Some(entry) = store.sessions.get_mut(sid)
            {
                entry.active_conns = entry.active_conns.saturating_sub(1);
                entry.last_used_at = Instant::now();
            }
            evict_expired(&mut store.sessions);
        }
    }

    pub(super) async fn ui_ws_server_handler(
        AxumPath(id): AxumPath<String>,
        ws: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
    ) -> Response {
        let (params, conn_guard) = match ActiveConnGuard::try_acquire(&id) {
            Ok(acquired) => acquired,
            Err(WsAcquireError::NotFound) => {
                return (
                    StatusCode::NOT_FOUND,
                    Json(json!({
                        "error": format!("unknown or expired UI session '{id}'"),
                        "error_kind": "not_found",
                    })),
                )
                    .into_response();
            }
            Err(WsAcquireError::PerSessionLimit) => {
                return (
                    StatusCode::TOO_MANY_REQUESTS,
                    Json(json!({
                        "error": format!(
                            "too many concurrent WebSocket connections for UI session '{id}' (cap {MAX_WS_PER_SESSION})"
                        ),
                        "error_kind": "too_many_requests",
                    })),
                )
                    .into_response();
            }
            Err(WsAcquireError::GlobalLimit) => {
                return (
                    StatusCode::TOO_MANY_REQUESTS,
                    Json(json!({
                        "error": format!(
                            "too many concurrent /ui preview WebSocket connections (cap {MAX_TOTAL_PREVIEW_WS})"
                        ),
                        "error_kind": "too_many_requests",
                    })),
                )
                    .into_response();
            }
        };

        let ws = match ws {
            Ok(upgrade) => upgrade,
            Err(rejection) => return rejection.into_response(),
        };

        ws.max_message_size(4 * 1024 * 1024)
            .on_upgrade(move |socket| async move {
                let _conn_guard = conn_guard;
                run_preview_ws(socket, params).await;
            })
    }

    async fn run_preview_ws(mut socket: WebSocket, params: OpenParams) {
        let session_id = params.session.clone();
        let (event_tx, mut event_rx) =
            mpsc::channel::<CompositorEvent>(super::super::EVENT_CHANNEL_CAP);
        let (patch_tx, mut patch_rx) = mpsc::channel::<FramePatch>(PREVIEW_PATCH_CHANNEL_CAP);

        let handle = match SurfaceHandle::spawn_channel(params, event_tx, patch_tx) {
            Ok(h) => h,
            Err(err) => {
                let ev = CompositorEvent::Error {
                    session: session_id,
                    code: "load_error",
                    message: err,
                };
                if let Ok(text) = serde_json::to_string(&ev) {
                    let _ = socket.send(Message::Text(text.into())).await;
                }
                return;
            }
        };

        loop {
            tokio::select! {
                biased;

                maybe_ev = event_rx.recv() => {
                    let Some(ev) = maybe_ev else {
                        break;
                    };
                    match ev {
                        CompositorEvent::FrameReady { seq, dirty, render_ms, .. } => {
                            let patch = match patch_rx.try_recv() {
                                Ok(p) => p,
                                Err(_) => match patch_rx.recv().await {
                                    Some(p) => p,
                                    None => break,
                                },
                            };
                            let encode_dirty = patch.dirty;
                            let rgba = patch.rgba;
                            let encoded = tokio::task::spawn_blocking(move || {
                                diting::diting_layout::image::encode_png_rgba_fastest(
                                    encode_dirty.w,
                                    encode_dirty.h,
                                    &rgba,
                                )
                            })
                            .await;
                            match encoded {
                                Ok(Ok(png_bytes)) => {
                                    let frame = encode_binary_frame(
                                        seq,
                                        if encode_dirty.w > 0 && encode_dirty.h > 0 {
                                            encode_dirty
                                        } else {
                                            dirty
                                        },
                                        render_ms,
                                        &png_bytes,
                                    );
                                    if socket.send(Message::Binary(frame.into())).await.is_err() {
                                        break;
                                    }
                                }
                                Ok(Err(err)) => {
                                    let err_ev = CompositorEvent::Error {
                                        session: session_id.clone(),
                                        code: "load_error",
                                        message: format!("PNG frame encode failed: {err}"),
                                    };
                                    if let Ok(text) = serde_json::to_string(&err_ev) {
                                        let _ = socket.send(Message::Text(text.into())).await;
                                    }
                                }
                                Err(join_err) => {
                                    let err_ev = CompositorEvent::Error {
                                        session: session_id.clone(),
                                        code: "load_error",
                                        message: format!("PNG frame encode task failed: {join_err}"),
                                    };
                                    if let Ok(text) = serde_json::to_string(&err_ev) {
                                        let _ = socket.send(Message::Text(text.into())).await;
                                    }
                                }
                            }
                        }
                        other => {
                            if let Ok(text) = serde_json::to_string(&other)
                                && socket.send(Message::Text(text.into())).await.is_err()
                            {
                                break;
                            }
                        }
                    }
                }

                maybe_msg = socket.recv() => {
                    match maybe_msg {
                        Some(Ok(Message::Text(text))) => {
                            if !handle_ws_client_text(&mut socket, &handle, &session_id, &text).await {
                                break;
                            }
                        }
                        Some(Ok(Message::Ping(payload))) => {
                            if socket.send(Message::Pong(payload)).await.is_err() {
                                break;
                            }
                        }
                        Some(Ok(Message::Pong(_) | Message::Binary(_) | Message::Frame(_))) => {}
                        Some(Ok(Message::Close(_))) | Some(Err(_)) | None => {
                            break;
                        }
                    }
                }
            }
        }

        handle.shutdown().await;
    }

    async fn handle_ws_client_text(
        socket: &mut WebSocket,
        handle: &SurfaceHandle,
        session_id: &str,
        raw: &str,
    ) -> bool {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return true;
        }
        let cmd: ClientCommand = match serde_json::from_str(trimmed) {
            Ok(c) => c,
            Err(err) => {
                let err_ev = CompositorEvent::Error {
                    session: session_id.to_string(),
                    code: "load_error",
                    message: format!("invalid JSON command: {err}"),
                };
                if let Ok(text) = serde_json::to_string(&err_ev) {
                    let _ = socket.send(Message::Text(text.into())).await;
                }
                return true;
            }
        };

        let target_ok = |sess: &str| sess.is_empty() || sess == session_id;
        match cmd {
            // Security: a WebSocket preview session is pinned to its server-approved
            // `OpenParams` and may never re-open an arbitrary `file://` or URL.
            ClientCommand::Open(_) => {
                let err_ev = CompositorEvent::Error {
                    session: session_id.to_string(),
                    code: "sandbox",
                    message: "open command is not permitted over /ui WebSocket".to_string(),
                };
                if let Ok(text) = serde_json::to_string(&err_ev) {
                    let _ = socket.send(Message::Text(text.into())).await;
                }
                true
            }
            ClientCommand::Close { session } => !target_ok(&session),
            ClientCommand::Touch {
                session,
                phase,
                id,
                x,
                y,
                ..
            } => {
                if target_ok(&session) {
                    handle.send(SessionCmd::Touch { phase, id, x, y })
                } else {
                    true
                }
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
                if target_ok(&session) {
                    handle.send(SessionCmd::Key {
                        phase,
                        key,
                        code,
                        text,
                        modifiers,
                        repeat,
                    })
                } else {
                    true
                }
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
                if target_ok(&session) {
                    handle.send(SessionCmd::Mouse {
                        phase,
                        x,
                        y,
                        button,
                        buttons,
                        click_count,
                        modifiers,
                    })
                } else {
                    true
                }
            }
            ClientCommand::Wheel {
                session,
                x,
                y,
                dx,
                dy,
                ..
            } => {
                if target_ok(&session) {
                    handle.send(SessionCmd::Wheel { x, y, dx, dy })
                } else {
                    true
                }
            }
            ClientCommand::ThemeUpdate { session, theme } => {
                if target_ok(&session) {
                    handle.send(SessionCmd::ThemeUpdate { theme })
                } else {
                    true
                }
            }
            ClientCommand::Reload { session } => {
                if target_ok(&session) {
                    handle.send(SessionCmd::Reload)
                } else {
                    true
                }
            }
            ClientCommand::TextInput {
                session,
                text,
                submit,
            } => {
                if target_ok(&session) {
                    handle.send(SessionCmd::TextInput { text, submit })
                } else {
                    true
                }
            }
            ClientCommand::HostReply {
                session,
                id,
                ok,
                result,
                error,
            } => {
                if target_ok(&session) {
                    handle.send(SessionCmd::HostReply {
                        id,
                        ok,
                        result,
                        error,
                    })
                } else {
                    true
                }
            }
            ClientCommand::HostEvent {
                session,
                event_type,
                payload,
            } => {
                if target_ok(&session) {
                    handle.send(SessionCmd::HostEvent {
                        event_type,
                        payload,
                    })
                } else {
                    true
                }
            }
            ClientCommand::FrameReleased { session, slot } => {
                if target_ok(&session) {
                    handle.send(SessionCmd::FrameReleased { slot })
                } else {
                    true
                }
            }
        }
    }

    #[derive(Clone)]
    struct LocalPreviewState {
        params: OpenParams,
        title: String,
    }

    async fn cli_meta_handler(State(st): State<Arc<LocalPreviewState>>) -> Json<Value> {
        Json(json!({
            "mode": "preview",
            "session": "preview",
            "title": st.title,
            "width": st.params.width,
            "height": st.params.height,
            "screenshot": true,
        }))
    }

    async fn cli_ws_handler(
        State(st): State<Arc<LocalPreviewState>>,
        ws: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
    ) -> Response {
        let Some(conn_guard) = ActiveConnGuard::try_acquire_cli() else {
            return (
                StatusCode::TOO_MANY_REQUESTS,
                Json(json!({
                    "error": format!(
                        "too many concurrent /ui preview WebSocket connections (cap {MAX_TOTAL_PREVIEW_WS})"
                    ),
                    "error_kind": "too_many_requests",
                })),
            )
                .into_response();
        };
        let ws = match ws {
            Ok(upgrade) => upgrade,
            Err(rejection) => return rejection.into_response(),
        };
        let params = st.params.clone();
        ws.max_message_size(4 * 1024 * 1024)
            .on_upgrade(move |socket| async move {
                let _conn_guard = conn_guard;
                run_preview_ws(socket, params).await;
            })
    }

    fn open_in_os_browser(url: &str) {
        #[cfg(target_os = "macos")]
        let res = std::process::Command::new("open").arg(url).spawn();
        #[cfg(target_os = "windows")]
        let res = std::process::Command::new("cmd")
            .args(["/C", "start", "", url])
            .spawn();
        #[cfg(all(unix, not(target_os = "macos")))]
        let res = std::process::Command::new("xdg-open").arg(url).spawn();

        if let Err(err) = res {
            eprintln!("diting preview: failed to launch browser for {url}: {err}");
        }
    }

    async fn wait_for_shutdown_signal() {
        let ctrl_c = async {
            let _ = tokio::signal::ctrl_c().await;
        };
        #[cfg(unix)]
        let terminate = async {
            match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
                Ok(mut sig) => {
                    sig.recv().await;
                }
                Err(_) => std::future::pending::<()>().await,
            }
        };
        #[cfg(not(unix))]
        let terminate = std::future::pending::<()>();
        tokio::select! {
            _ = ctrl_c => {},
            _ = terminate => {},
        }
    }

    /// Run `diting preview <path/to/index.html> [OPTIONS]`.
    pub(super) async fn run_preview_cli(args: &[String]) -> i32 {
        let opts = match parse_preview_cli_args(args) {
            Ok(PreviewParseOutcome::Help) => {
                eprintln!("{PREVIEW_CLI_HELP}");
                return 0;
            }
            Err(msg) => {
                eprintln!("diting preview: {msg}\n\n{PREVIEW_CLI_HELP}");
                return 2;
            }
            Ok(PreviewParseOutcome::Run(opts)) => opts,
        };

        let entry_str = opts.entry.to_string_lossy().into_owned();
        let app_root_str = opts
            .app_root
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned());
        let (entry_url, canon_root) =
            match resolve_entry_and_root(&entry_str, app_root_str.as_deref(), opts.sandbox) {
                Ok(res) => res,
                Err((code, msg)) => {
                    eprintln!("diting preview ({code}): {msg}");
                    return 1;
                }
            };

        if let Some(dir) = opts.font_dir.as_deref() {
            diting::diting_fonts::set_font_dir(Some(dir));
        }

        let title = opts
            .entry
            .file_name()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("preview.html")
            .to_string();

        let params = OpenParams {
            session: "preview".to_string(),
            entry: entry_url,
            width: opts.width,
            height: opts.height,
            sandbox: opts.sandbox,
            app_root: canon_root.map(|p| p.to_string_lossy().into_owned()),
            media_roots: Vec::new(),
            state_path: None,
            theme: opts.theme.map(Value::Object),
            preload_js: None,
            double_buffer: false,
            dmabuf: false,
            load_timeout_ms: Some(opts.load_timeout_ms),
            interact_timeout_ms: Some(opts.interact_timeout_ms),
            watchdog_load_ms: None,
            watchdog_interact_ms: None,
            watchdog_max_consecutive: None,
            heap_cap_mb: opts.heap_cap_mb,
        };

        let listener = match tokio::net::TcpListener::bind(("127.0.0.1", opts.port)).await {
            Ok(l) => l,
            Err(err) => {
                eprintln!(
                    "diting preview: failed to bind 127.0.0.1:{}: {err}",
                    opts.port
                );
                return 1;
            }
        };
        let actual_port = match listener.local_addr() {
            Ok(addr) => addr.port(),
            Err(err) => {
                eprintln!("diting preview: failed to inspect bound address: {err}");
                return 1;
            }
        };

        let state = Arc::new(LocalPreviewState { params, title });
        let app = Router::new()
            .route("/", get(ui_page_handler))
            .route("/ui", get(ui_page_handler))
            .route("/ui.html", get(ui_page_handler))
            .route("/ui/meta", get(cli_meta_handler))
            .route("/ui/ws/preview", get(cli_ws_handler))
            .with_state(state)
            .layer(axum::middleware::from_fn(|req, next| {
                crate::host_guard::guard(true, req, next)
            }))
            .layer(crate::panic_guard::layer());

        let url = format!("http://127.0.0.1:{actual_port}/");
        println!("Diting UI Preview listening at {url}");
        let _ = std::io::Write::flush(&mut std::io::stdout());

        if opts.open {
            open_in_os_browser(&url);
        }

        if let Err(err) = axum::serve(listener, app)
            .with_graceful_shutdown(wait_for_shutdown_signal())
            .await
        {
            eprintln!("diting preview: server error: {err}");
            return 1;
        }
        0
    }
}

#[cfg(feature = "screenshot")]
use enabled::{create_ui_session_handler, ui_ws_server_handler};

#[cfg(feature = "screenshot")]
pub async fn run_preview_cli(args: &[String]) -> i32 {
    enabled::run_preview_cli(args).await
}
