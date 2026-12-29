use axum::{
    Router,
    extract::{Json, Query},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use serde::{Deserialize, Serialize};

mod account;
mod auth;
mod bidi;
// Authoring 线（出片/出文档，ARCHITECTURE.md §4/D4）：独立 crate
// crates/diting_authoring，经 `authoring` feature 挂载（默认开）；别名保住
// 产品侧 `crate::authoring::…` 的既有路径。
#[cfg(feature = "authoring")]
use diting_authoring as authoring;
mod browser;
mod browser_import;
mod captcha;
mod cdp;
mod config;
mod context_registry;
mod cookie;
mod curl_import;
mod webdriver;
// Panic persistence (aginxos REQ #414): append panics to {data}/crash.log —
// the device respawned with zero death trace anywhere else.
mod crash;
mod doctor_cli;
mod dom_query;
mod download;
mod error;
mod firecrawl_compat;
mod firecrawl_routes;
mod flow;
mod har;
mod host_guard;
mod html_md;
mod mcp;
mod oneshot_cli;
mod page;
mod panel;
mod panic_guard;
// Same gate as its only consumer (panel::on): without screenshot+unix the
// whole DRM family is unreferenced and dead-code-warns on plain dev builds.
#[cfg(all(feature = "screenshot", unix))]
mod panel_drm;
mod rate;
mod risk_markers;
// HTTP route handlers split by surface (ARCHITECTURE.md P2 batch 2):
// acquisition (fetch/search/click/eval/download), sessions (the stateful
// actor face + flows + accounts), outputs (screenshot/video/pdf). The
// re-exports below are exactly the names other modules consume at
// `crate::` paths.
mod plugins;
mod release_mem;
mod render;
mod robots;
mod routers;
mod runtime_pool;
mod sanitize;
mod search;
mod server;
mod session;
mod setup_cli;
mod store;
mod ui_check_cli;
mod ui_compositor;
// Session verdict (决策层 v1): the code-only fact sheet that answers
// "where did this session land" — challenge/captcha/login/empty/landed/
// unknown from signals the engine already holds. No evals, no model.
mod verdict;
// Env-knob test guards shared by this crate's single test binary (see the
// module docs for why the engine's own guards can't be reused).
#[cfg(test)]
mod test_support;
mod tmpl;
mod ws_upgrade;

pub use routers::acquisition::{
    ClickRequest, ClickResponse, EvalRequest, EvalResponse, FetchRequest, FetchResponse,
    FetchViewport, JsExtractConfig, LayoutFacts, OutputFormat, RenderTier, ResourceFact,
    SearchRequest, SearchResponse, SearchResultItem,
};
#[cfg(feature = "screenshot")]
pub use routers::outputs::{
    PdfRequest, PdfResponse, ScreenshotRequest, ScreenshotResponse, VideoAudioRequest,
    VideoNarrationClip, VideoRequest, VideoResponse,
};
pub use routers::sessions::SessionCreateRequest;

use routers::acquisition::{
    click_handler, download_handler, engines_handler, eval_handler, fetch_handler,
    search_engine_rows, search_handler,
};
#[cfg(feature = "screenshot")]
use routers::outputs::screenshot_handler;
#[cfg(all(feature = "screenshot", feature = "authoring"))]
use routers::outputs::{pdf_handler, video_handler};
use routers::sessions::{
    account_delete_handler, account_import_browser_handler, account_login_handler,
    account_verify_handler, accounts_handler, flow_run_handler, import_curl_handler,
    max_body_bytes, session_challenges_handler, session_click_handler, session_click_xy_handler,
    session_clone_handler, session_close_handler, session_console_handler,
    session_cookie_trace_handler, session_cookies_handler, session_create_handler,
    session_dialog_handler, session_drag_handler, session_eval_handler, session_export_handler,
    session_har_handler, session_input_handler, session_list_handler, session_navigate_handler,
    session_net_watch_handler, session_net_watch_hits_handler, session_network_handler,
    session_preload_handler, session_qr_handler, session_qr_live_handler,
    session_screenshot_handler, session_scroll_handler, session_set_files_handler,
    session_snapshot_handler, session_state_handler, session_storage_handler,
    session_verdict_handler, session_viewport_handler, session_wait_handler, sessions_handler,
};

use server::do_fetch_async;

#[derive(Debug, Serialize)]
pub struct ErrorResponse {
    pub error: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_kind: Option<&'static str>,
}

pub enum AppError {
    BadRequest(String),
    Forbidden(String),
    NotFound(String),
    Conflict(String),
    PayloadTooLarge(String),
    TooManyRequests(String),
    BadGateway(String),
    GatewayTimeout(String),
    ServiceUnavailable(String),
    Internal(String),
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        let (status, error_kind, message) = match self {
            AppError::BadRequest(msg) => (StatusCode::BAD_REQUEST, "bad_request", msg),
            AppError::Forbidden(msg) => (StatusCode::FORBIDDEN, "forbidden", msg),
            AppError::NotFound(msg) => (StatusCode::NOT_FOUND, "not_found", msg),
            AppError::Conflict(msg) => (StatusCode::CONFLICT, "conflict", msg),
            AppError::PayloadTooLarge(msg) => {
                (StatusCode::PAYLOAD_TOO_LARGE, "payload_too_large", msg)
            }
            AppError::TooManyRequests(msg) => (StatusCode::TOO_MANY_REQUESTS, "rate_limited", msg),
            AppError::BadGateway(msg) => (StatusCode::BAD_GATEWAY, "network", msg),
            AppError::GatewayTimeout(msg) => (StatusCode::GATEWAY_TIMEOUT, "timeout", msg),
            AppError::ServiceUnavailable(msg) => {
                (StatusCode::SERVICE_UNAVAILABLE, "service_unavailable", msg)
            }
            AppError::Internal(msg) => (StatusCode::INTERNAL_SERVER_ERROR, "internal", msg),
        };
        (
            status,
            Json(ErrorResponse {
                error: message,
                error_kind: Some(error_kind),
            }),
        )
            .into_response()
    }
}

fn app_error_from_net_failure(
    kind: &diting::diting_net::NetFailure,
    msg: &str,
) -> Option<AppError> {
    use diting::diting_net::NetFailure;
    match kind {
        NetFailure::TimedOut => Some(AppError::GatewayTimeout(msg.to_string())),
        NetFailure::BlockedByClient | NetFailure::BlockedByInspector => {
            Some(AppError::Forbidden(msg.to_string()))
        }
        NetFailure::ConnectionRefused
        | NetFailure::NameNotResolved
        | NetFailure::ConnectionReset
        | NetFailure::EmptyResponse
        | NetFailure::ContentLengthMismatch
        | NetFailure::IncompleteChunkedEncoding
        | NetFailure::UnsafePort
        | NetFailure::InternetDisconnected
        | NetFailure::Aborted => Some(AppError::BadGateway(msg.to_string())),
        NetFailure::CorsMissingAllowOrigin
        | NetFailure::CorsAllowOriginMismatch(_)
        | NetFailure::Other => None,
    }
}

impl<E: Into<anyhow::Error>> From<E> for AppError {
    fn from(err: E) -> Self {
        let e = err.into();
        let msg = e.to_string();
        if msg.starts_with("rate limit:") {
            // Stance gate (crate::rate) must surface as 429, not the generic
            // catch-all — the status IS part of the message.
            return AppError::TooManyRequests(msg);
        }
        if msg.starts_with("robots.txt ") {
            // Robots denials from the redirect-hop re-check inside smart_fetch
            // (#175) travel as anyhow strings; the prefix is the type. Same
            // Forbidden the pre-fetch gate gives — and matched BEFORE the
            // connect/dns arms because a DenyAll reason embeds transport
            // error text ("unreachable (dns ... )") that would otherwise
            // reclassify a policy answer as a gateway error.
            return AppError::Forbidden(msg);
        }

        // Prefer typed transport/navigation errors carried in the anyhow chain
        // before falling back to string matching.
        for cause in e.chain() {
            if let Some(crate_err) = cause.downcast_ref::<crate::error::Error>() {
                match crate_err {
                    crate::error::Error::Timeout(_) => return AppError::GatewayTimeout(msg),
                    crate::error::Error::ElementNotFound(_) => return AppError::NotFound(msg),
                    crate::error::Error::NavigationFailed { kind, .. } => {
                        if let Some(mapped) = app_error_from_net_failure(kind, &msg) {
                            return mapped;
                        }
                    }
                    _ => {}
                }
            }
            if let Some(page_err) = cause.downcast_ref::<diting::diting_browser::page::PageError>()
            {
                if matches!(
                    page_err,
                    diting::diting_browser::page::PageError::InvalidUrl(_)
                ) {
                    return AppError::BadRequest(msg);
                }
                if let Some(mapped) = app_error_from_net_failure(&page_err.failure(), &msg) {
                    return mapped;
                }
            }
            if let Some(net_err) = cause.downcast_ref::<diting::diting_net::NetError>() {
                match net_err {
                    diting::diting_net::NetError::Transport { kind, .. } => {
                        if let Some(mapped) = app_error_from_net_failure(kind, &msg) {
                            return mapped;
                        }
                    }
                    diting::diting_net::NetError::TooManyRedirects(_) => {
                        return AppError::BadGateway(msg);
                    }
                    diting::diting_net::NetError::Network(_) => {}
                }
            }
            if let Some(wire_err) = cause.downcast_ref::<diting::diting_net::wire::Error>() {
                if wire_err.is_timeout() {
                    return AppError::GatewayTimeout(msg);
                }
                if wire_err.is_connect()
                    || wire_err.is_dns()
                    || wire_err.is_proxy_connect()
                    || wire_err.is_connection_reset()
                    || wire_err.is_incomplete_body()
                    || wire_err.is_incomplete_chunks()
                    || wire_err.is_incomplete_message()
                {
                    return AppError::BadGateway(msg);
                }
            }
        }

        let lower = msg.to_ascii_lowercase();
        if lower.contains("timeout")
            || lower.contains("timed out")
            || lower.contains("timedout")
            || (lower.contains("exceeded") && lower.contains("deadline"))
            || lower.contains("deadline has elapsed")
            || lower.contains("starved")
        {
            AppError::GatewayTimeout(msg)
        } else if lower.contains("resolve")
            || lower.contains("connect")
            || lower.contains("dns")
            || lower.contains("tls")
            || lower.contains("ssl")
            || lower.contains("handshake")
            || lower.contains("certificate")
            || lower.contains("reset by peer")
            || lower.contains("broken pipe")
            || lower.contains("unexpected eof")
            || lower.contains("early eof")
            || lower.contains("error sending request")
            || lower.contains("sendrequest")
            || lower.contains("upstream proxy")
            || lower.contains("network error")
        {
            AppError::BadGateway(msg)
        } else if lower.contains("selector")
            || lower.contains("parse")
            || lower.contains("invalid url")
            || lower.contains("unsupported scheme")
        {
            AppError::BadRequest(msg)
        } else {
            AppError::Internal(msg)
        }
    }
}

/// Flags that consume the following token as their value — the token after
/// one of these is never a flag position.
const VALUE_FLAGS: &[&str] = &["--allow-network", "--font-dir"];

/// First unrecognized flag-shaped argument, if any. `--port` and friends
/// must refuse instead of silently starting a misconfigured server.
fn first_unknown_flag(args: &[String]) -> Option<String> {
    const KNOWN: &[&str] = &[
        "--allow-file-access",
        "--allow-private-network",
        "--hide-scrollbars",
        "--panel",
        "--version",
        "-V",
        "--help",
        "-h",
    ];
    let mut i = 1usize;
    while i < args.len() {
        let a = args[i].as_str();
        if VALUE_FLAGS.contains(&a) {
            i += 2;
            continue;
        }
        if a == "--ui-compositor" {
            if args
                .get(i + 1)
                .is_some_and(|next| !next.is_empty() && !next.starts_with('-'))
            {
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        if a.starts_with("--ui-compositor=") {
            i += 1;
            continue;
        }
        if KNOWN.contains(&a) {
            i += 1;
            continue;
        }
        if a.starts_with('-') && a.len() > 1 {
            return Some(args[i].clone());
        }
        i += 1;
    }
    None
}

const CLI_HELP: &str = "\
diting — agent-owned browser & information engine (CLI / HTTP / CDP / WebDriver / MCP)

USAGE:
    diting [serve] [FLAGS]
    diting <html|markdown|text|links|extract|eval|screenshot|pdf|search> <TARGET> [OPTIONS]
    diting mcp [FLAGS]
    diting setup <CLIENT> [FLAGS]
    diting ui-check <FILE> [FLAGS]
    diting preview <FILE> [FLAGS]
    diting doctor

ONE-SHOT CLI COMMANDS (no server required):
    html <URL>                render page (V8 JS) and print HTML
    markdown, md <URL>        render page and print clean Agent Markdown
    text <URL>                render page and print plain text
    links <URL>               list deduplicated resolved page links (--json)
    extract <URL> --spec JSON extract structured JSON via CSS selector spec
    eval <URL> --script JS    evaluate JS on rendered page and print JSON
    screenshot <URL>          capture PNG screenshot (-o file.png, --full-page)
    pdf <URL>                 export paginated PDF (-o page.pdf, --landscape)
    search <QUERY>            21-engine meta-search directly from terminal

DAEMON & TOOL SUBCOMMANDS:
    serve                     start HTTP / CDP / WebDriver / Firecrawl server (same as bare `diting`)
    mcp                       run built-in Model Context Protocol (MCP) JSON-RPC 2.0 stdio server
    setup                     configure Claude Code, Cursor, OpenCode, Windsurf, VS Code, or Codex
    ui-check                  validate local Generative UI HTML/CSS/JS bundle (JSON verdict)
    preview                   launch interactive browser-streamed UI preview for a local HTML file
    doctor                    diagnose this box (GPU, env knobs, net, fonts), then exit

FLAGS:
    --allow-private-network   permit fetches to private/loopback ranges
    --allow-file-access       permit file:// fetches
    --allow-network <CIDRS>   comma-separated allowed network ranges
    --hide-scrollbars         suppress classic scrollbars by default
    --font-dir <DIR>          extra font fallback directory (screenshot builds)
    --panel                   paint straight to the phone's DRM glass (screenshot builds)
    --ui-compositor[=<PATH>]  serve NDJSON+SHM UI compositor over a Unix socket (default /run/diting-ui.sock or DITING_UI_SOCKET)
    --version, -V             print version and exit
    --help, -h                print this help and exit

Bind address comes from DITING_BIND (default 127.0.0.1:8089; bind
0.0.0.0:8089 explicitly for LAN/container access and set DITING_TOKEN).
Run `diting <subcommand> --help` for per-command flags, or `diting doctor` for diagnostics.";

fn main() -> anyhow::Result<()> {
    // Configure mimalloc, cap glibc C-malloc arenas (Linux/gnu `M_ARENA_MAX=2`),
    // and raise `RLIMIT_NOFILE` BEFORE Tokio spawns its multi-threaded worker
    // pool so glibc arenas never fan out across worker threads and `diting doctor`
    // observes the real runtime limits.
    let nofile_raised = release_mem::raise_nofile_limit();
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(async_main(nofile_raised))
}

async fn async_main(nofile_raised: Option<(u64, u64)>) -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let is_mcp = args.get(1).map(String::as_str) == Some("mcp");
    let is_ui_check = args.get(1).map(String::as_str) == Some("ui-check");
    let is_preview = args.get(1).map(String::as_str) == Some("preview");
    let is_oneshot = args
        .get(1)
        .is_some_and(|cmd| oneshot_cli::is_subcommand(cmd));

    let env_filter = tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| {
        tracing_subscriber::EnvFilter::new(config::default_log_filter(is_oneshot))
    });
    if is_mcp || is_ui_check || is_preview || is_oneshot {
        // MCP stdio transport, `diting ui-check`, and one-shot CLI commands
        // own stdout exclusively for clean structured/document output.
        tracing_subscriber::fmt()
            .with_writer(std::io::stderr)
            .with_ansi(false)
            .with_env_filter(env_filter)
            .init();
    } else {
        tracing_subscriber::fmt()
            .with_ansi(false)
            .with_env_filter(env_filter)
            .init();
    }

    // Before anything else can die: the crash hook must be in place before
    // the first isolate construction, not after (device died mid-search with no
    // trace; REQ #414).
    crash::install();

    // CLI subcommands exit before the server boots — doctor especially must
    // not pay the V8 warmup below (self-hosters run it to debug a box that
    // may not even reach the network).

    // CLI face: `diting setup` configures MCP clients and exits before V8 or
    // global `--help` handling so `diting setup --help` prints setup usage.
    if args.get(1).map(String::as_str) == Some("setup") {
        release_mem::exit_cleanly(setup_cli::run(&args[2..]));
    }

    // CLI face: `diting ui-check` validates local UI HTML/CSS/JS bundles and
    // emits pure JSON on stdout before global `--help` handling.
    if is_ui_check {
        release_mem::exit_cleanly(ui_check_cli::run(&args[2..]).await);
    }

    // CLI face: `diting preview` serves an interactive loopback UI preview
    // session for a local HTML file before global `--help` handling.
    if is_preview {
        release_mem::exit_cleanly(ui_compositor::run_preview_cli(&args[2..]).await);
    }

    // CLI face: zero-server one-shot commands (`html`, `markdown`, `text`,
    // `links`, `extract`, `eval`, `screenshot`, `pdf`, `search`) handle their
    // own `--help` and exit with their POSIX status code.
    if is_oneshot {
        release_mem::exit_cleanly(oneshot_cli::run(&args[1], &args[2..]).await);
    }

    // Metadata flags exit before anything boots — before #98 these were
    // silently ignored and `diting --version` left a listening engine
    // behind (found live on port 8089).
    if args.iter().skip(1).any(|a| a == "--version" || a == "-V") {
        println!("diting {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    if args.iter().skip(1).any(|a| a == "--help" || a == "-h") {
        println!("{CLI_HELP}");
        return Ok(());
    }

    // CLI face: doctor's contract is "exit code = diagnosis outcome".
    if args.get(1).map(String::as_str) == Some("doctor") {
        release_mem::exit_cleanly(doctor_cli::run().await);
    }

    // Log any `RLIMIT_NOFILE` increase performed in `main()` before Tokio booted.
    if let Some((from, to)) = nofile_raised {
        tracing::info!("raised open-file soft limit (RLIMIT_NOFILE): {from} -> {to}");
    }

    // A typo'd or stale recipe (the historical `--port` never bound anything)
    // must not start a silently-misconfigured server.
    if let Some(bad) = first_unknown_flag(&args) {
        eprintln!("diting: unrecognized argument {bad:?} (see --help)");
        release_mem::exit_cleanly(2);
    }

    // The workflow directory is the agent's home for its own flows; a failure
    // here costs the manual on disk, not the server.
    if let Err(e) = flow::provision_workflow_dir() {
        tracing::warn!("workflow dir {}: {e}", flow::workflow_dir().display());
    }

    // UA/TLS coherence (taobao compat report ⑤): DITING_UA overrides
    // the UA while the stealth transport keeps the chrome-target preset's
    // TLS handshake (chrome157 today); warn when the UA major disagrees
    // with that claim (WAF tell).
    if let Some(ua) = diting::env_knobs::user_agent_override() {
        diting::diting_net::warn_on_ua_tls_mismatch(&ua, None);
    }

    // V8 init is deferred to the first session: both production isolate
    // constructions (session realms and one-shot ops) serialize through
    // ISOLATE_CONSTRUCT_LOCK and set the pre-first-isolate flags inside
    // that lock, so the #430 first-isolate race is guarded by the lock,
    // not by an eager bare isolate at boot. Warmup used to build one here,
    // costing ~7.8 MiB resident on an idle serve that may never run a
    // page (12MB-idle 对拍, plan ①); the first session now pays the
    // platform init inline, measured ~1-2 ms, and 12-way concurrent
    // first-session creates on a cold serve came back clean.

    // Opt-in relaxations, parsed before any mode branches. Both were
    // previously documented as CLI flags without wiring (only the env vars
    // worked) — issue #33 and requirements-aginxos P2.
    if args.contains(&"--allow-file-access".to_string()) {
        diting::diting_net::client::set_allow_file_access(true);
        tracing::info!("file:// access enabled (--allow-file-access)");
    }
    if args.contains(&"--allow-private-network".to_string()) {
        diting::diting_net::client::set_allow_private_network(true);
        tracing::info!("private-network fetch enabled (--allow-private-network)");
    }
    let env_hide_scrollbars = std::env::var("DITING_HIDE_SCROLLBARS")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    if args.iter().any(|a| a == "--hide-scrollbars") || env_hide_scrollbars {
        diting::diting_browser::set_default_scrollbars_hidden(true);
        tracing::info!("classic scrollbars hidden by default (--hide-scrollbars)");
    }
    if let Some(pos) = args.iter().position(|a| a == "--allow-network") {
        let spec = args.get(pos + 1).map(|s| s.as_str()).unwrap_or("");
        diting::diting_net::client::set_allow_network(Some(spec));
        tracing::info!(
            "scoped allow-network list set (--allow-network): {} parsed entries",
            diting::diting_net::client::parse_scoped_cidrs(spec).len()
        );
    }
    // The font supply itself is screenshot-gated (diting_layout renders with
    // it); a bare server build has no faces to point at.
    #[cfg(feature = "screenshot")]
    if let Some(pos) = args.iter().position(|a| a == "--font-dir") {
        let dir = args.get(pos + 1).map(|s| s.as_str());
        diting::diting_fonts::set_font_dir(dir);
        tracing::info!(
            "font dir fallbacks (--font-dir): {:?}",
            dir.unwrap_or("(none)")
        );
    }

    // The phone's glass is this browser's viewport. --panel paints straight to
    // DRM instead of handing JPEG frames to another process to paste.
    #[cfg(feature = "screenshot")]
    if args.iter().any(|a| a == "--panel") {
        panel::start();
    }

    // #162: opt-in token gate. Validated here — a mis-shaped token is a
    // hard refusal, never a silently half-open surface.
    let auth_token = auth::token_from_env().map_err(|e| anyhow::anyhow!(e))?;
    if auth_token.is_some() {
        tracing::info!(
            "auth gate on ({}): every route except /health requires the token",
            auth::TOKEN_ENV
        );
    }

    let app = build_core_router();

    if is_mcp {
        let app = app.layer(panic_guard::layer());
        tracing::info!(
            "diting MCP stdio server ready (v{})",
            env!("CARGO_PKG_VERSION")
        );
        mcp::run(app).await?;
        let _ = crate::session::SESSIONS
            .lock()
            .await
            .flush_for_shutdown()
            .await;
        let _ = tokio::task::spawn_blocking(|| {
            diting::diting_js::ops::flush_local_storage_now();
            diting::route_table::flush_persisted_now();
            server::persist_shared_cookies();
            crate::store::shrink_memory();
        })
        .await;
        release_mem::exit_cleanly(0);
    }

    // #162: the gate layers on AFTER every route above (screenshot routes
    // included) so it
    // wraps the whole face; /health stays open inside the middleware.
    // Unset env = no layer at all — the open-loopback default keeps its
    // exact behavior (dogfood, install.sh, DSH, carrier untouched).
    // #246: loopback by default — the binary's own dogfood shape (curl
    // 127.0.0.1:8089) never needs the LAN, and a default 0.0.0.0 with the
    // opt-in token gate meant every fresh install was an open driving
    // surface for the whole network until someone remembered the env var.
    // LAN/container deployments set DITING_BIND explicitly.
    let bind_addr = std::env::var("DITING_BIND").unwrap_or_else(|_| "127.0.0.1:8089".to_string());
    let listener = match tokio::net::TcpListener::bind(&bind_addr).await {
        Ok(l) => l,
        Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
            anyhow::bail!("{}", doctor_cli::bind_conflict_hint(&bind_addr).await);
        }
        Err(e) => return Err(e.into()),
    };
    let host_url = plugins::loopback_host_url(listener.local_addr()?);
    let plugin_mgr = plugins::init_plugins(host_url).map_err(anyhow::Error::msg)?;

    let plugin_introspection = Router::new()
        .route("/plugins", get(plugins::plugins_list_handler))
        .route("/plugins/{id}/docs", get(plugins::plugin_docs_handler))
        .with_state(plugin_mgr.clone());
    let app = app
        .merge(plugin_introspection)
        .fallback(unknown_route_handler)
        .layer(axum::middleware::from_fn_with_state(
            plugin_mgr.clone(),
            plugins::proxy_middleware,
        ));

    let auth_gate_on = auth_token.is_some();
    let app = match auth_token {
        Some(t) => {
            let pm = plugin_mgr.clone();
            app.layer(axum::middleware::from_fn(move |req, next| {
                auth::gate_with_plugins(t.clone(), Some(pm.clone()), req, next)
            }))
        }
        // No token: refuse unauthenticated non-loopback binds unless the
        // operator explicitly opted in via `DITING_ALLOW_ANY_HOST=1`; on
        // loopback binds enforce the Host/Origin/WS guard against CSRF and
        // DNS rebinding.
        None if !host_guard::disabled_by_env() => {
            let local_addr = listener.local_addr()?;
            let loopback_bind = local_addr.ip().is_loopback();
            if !loopback_bind {
                anyhow::bail!(
                    "refusing to bind non-loopback address {local_addr} without DITING_TOKEN; \
                     set DITING_TOKEN (or {}=1 to explicitly allow unauthenticated LAN binding)",
                    host_guard::ALLOW_ANY_HOST_ENV
                );
            }
            app.layer(axum::middleware::from_fn(move |req, next| {
                host_guard::guard(loopback_bind, req, next)
            }))
        }
        None => app,
    };
    // Outermost: a handler panic (auth gate included) answers JSON 500.
    let app = app.layer(panic_guard::layer());

    // #88: sessions the previous process flushed at ITS shutdown revive
    // here, under their own ids, before the listener opens — a binary swap
    // costs no login state, and the first /sessions shows the fleet the
    // operator left running. (Lazy revival remains the standing fallback:
    // any snapshot id still revives on first touch.)
    // Gated by DITING_RESTORE_SESSIONS (0|skip-keepalive|all); parallel
    // serves must also isolate via DITING_STORE_PATH /
    // DITING_COOKIE_STORE_DIR so they do not share cache.db snapshots.
    {
        let restored = crate::session::SESSIONS.lock().await.restore_all();
        if restored > 0 {
            tracing::info!(
                "restored {restored} session(s) from the previous run — same ids, login state intact"
            );
        }
    }

    tracing::info!("diting listening on {}", listener.local_addr()?);
    // #162: a non-loopback bind with no token is an open driving surface
    // for the whole LAN — say so once at startup instead of letting it
    // look "configured" (obscura#491's env-mismatch precedent).
    if !auth_gate_on {
        let addr = listener.local_addr()?;
        let loopback = addr.ip().is_loopback();
        if !loopback {
            tracing::warn!(
                "HTTP surface has NO auth on {} — any process on this \
                 machine (and, on this bind, the LAN) can drive logged-in \
                 sessions; set {} to gate it (#162)",
                addr,
                auth::TOKEN_ENV
            );
        }
    }

    // Surface the resolved upstream proxy source once at startup so operators
    // can see whether DITING_PROXY, standard HTTPS_PROXY/HTTP_PROXY/ALL_PROXY,
    // or the local default stunnel is active for unified routing.
    match config::resolve_proxy() {
        Some((p, config::ProxySource::StandardEnv)) => {
            let via = config::standard_proxy_env().unwrap_or_else(|| p.clone());
            tracing::info!(
                "proxy: using {p} from standard env ({via}) for unified routing (override with DITING_PROXY or disable with DITING_PROXY=none)"
            );
        }
        Some((p, config::ProxySource::LocalDefault)) => {
            tracing::info!(
                "proxy: auto-detected local default {p} for unified routing (set DITING_PROXY=none to disable)"
            );
        }
        Some((_, config::ProxySource::Env)) | None => {}
    }

    // Periodically persist the process-global shared cookie jar and reap
    // expired/dead sessions so idle 32 MB-stack V8 threads cannot accumulate.
    let (reaper_stop_tx, mut reaper_stop_rx) = tokio::sync::watch::channel(false);
    let reaper_task = tokio::spawn(async move {
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(60));
        loop {
            tokio::select! {
                _ = tick.tick() => {
                    let _ = tokio::task::spawn_blocking(server::persist_shared_cookies).await;
                    session::SessionManager::evict_expired_global().await;
                }
                _ = reaper_stop_rx.changed() => break,
            }
        }
    });

    plugin_mgr.start_eager().await;

    // Optional generic NDJSON+SHM UI compositor face running alongside `:8089`
    // on an isolated background accept loop so surface faults never disturb HTTP.
    let ui_compositor_handle = if let Some(sock_path) = ui_compositor::parse_cli_flag(&args) {
        match ui_compositor::start(sock_path).await {
            Ok(handle) => Some(handle),
            Err(err) => {
                tracing::warn!("ui-compositor disabled: {err}");
                None
            }
        }
    } else {
        None
    };

    // Reclaim one-shot startup/router/plugin-init allocations before idling.
    release_mem::release_to_os();

    let shutdown_fired = std::sync::Arc::new(tokio::sync::Notify::new());
    let shutdown_fired_bg = std::sync::Arc::clone(&shutdown_fired);
    let mut serve_fut = std::pin::pin!(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                wait_for_shutdown_signal().await;
                shutdown_fired_bg.notify_waiters();
            })
            .await
    });
    let serve_res = tokio::select! {
        res = &mut serve_fut => Some(res),
        _ = async {
            shutdown_fired.notified().await;
            tokio::time::sleep(std::time::Duration::from_secs(10)).await;
        } => {
            tracing::warn!("shutdown drain exceeded 10s budget — proceeding to final state flush");
            None
        }
    };

    // Stop UI compositor accept loop, close active UI surfaces, and unlink socket.
    if let Some(handle) = ui_compositor_handle {
        handle.shutdown().await;
    }

    // Stop background cookie/session reaper before final persistence flush.
    let _ = reaper_stop_tx.send(true);
    let _ = tokio::time::timeout(std::time::Duration::from_secs(2), reaper_task).await;

    // Flush live sessions, localStorage/IDB, route table, shared cookies, and
    // SQLite AFTER HTTP handlers have stopped accepting and drained so final
    // request mutations are never dropped.
    flush_state_on_shutdown().await;
    plugin_mgr.shutdown_all().await;
    if let Some(res) = serve_res {
        res?;
    }
    Ok(())
}

/// Core HTTP + CDP + WebDriver router, shared by the HTTP daemon and the
/// built-in in-process `diting mcp` stdio face.
pub(crate) fn build_core_router() -> Router {
    let app = Router::new()
        .route("/", get(status_handler))
        .route("/status", get(status_handler))
        .route("/health", get(health_handler))
        .route("/doctor", get(doctor_handler))
        // Human-takeover live view — embedded so a bare local binary serves it
        // (the hosted deployment also fronts it via nginx; same file). The
        // challenge handoff in session punish detection points here.
        .route("/live", get(live_handler))
        .route("/live.html", get(live_handler))
        .route("/open", post(open_handler))
        .route("/fetch", post(fetch_handler))
        .route("/click", post(click_handler))
        .route("/eval", post(eval_handler))
        .route("/search", post(search_handler))
        .route("/engines", get(engines_handler))
        .route("/download", post(download_handler))
        .route("/v1/scrape", post(firecrawl_compat::scrape_handler))
        .route("/v1/search", post(firecrawl_routes::search_compat_handler))
        .route("/v1/map", post(firecrawl_routes::map_compat_handler))
        .route("/v2/scrape", post(firecrawl_compat::scrape_handler))
        .route("/v2/search", post(firecrawl_routes::search_compat_handler))
        .route("/v2/map", post(firecrawl_routes::map_compat_handler))
        .route("/session/create", post(session_create_handler))
        // Flow vars legitimately carry base64 images (doudian-upload's
        // images array — same payload class as /session/:id/files), so the
        // same raised ceiling applies; axum's 2 MiB default rejected a
        // 5-image upload run with a bare 413.
        .route(
            "/flow/run",
            post(flow_run_handler).layer(axum::extract::DefaultBodyLimit::max(max_body_bytes())),
        )
        .route("/session/{id}/clone", post(session_clone_handler))
        .route("/import/curl", post(import_curl_handler))
        .route("/session/list", get(session_list_handler))
        .route("/session/{id}/navigate", post(session_navigate_handler))
        .route(
            "/session/{id}/preload",
            post(session_preload_handler)
                .layer(axum::extract::DefaultBodyLimit::max(max_body_bytes())),
        )
        .route("/session/{id}/state", post(session_state_handler))
        .route(
            "/session/{id}/snapshot",
            get(session_snapshot_handler).post(session_snapshot_handler),
        )
        .route("/session/{id}/cookies", get(session_cookies_handler))
        .route(
            "/session/{id}/cookie_trace",
            get(session_cookie_trace_handler),
        )
        .route("/session/{id}/storage", get(session_storage_handler))
        .route("/session/{id}/console", get(session_console_handler))
        .route("/session/{id}/dialog", post(session_dialog_handler))
        .route("/session/{id}/export", get(session_export_handler))
        .route("/session/{id}/network", get(session_network_handler))
        .route("/session/{id}/net-watch", post(session_net_watch_handler))
        .route(
            "/session/{id}/net-watch/hits",
            get(session_net_watch_hits_handler),
        )
        .route("/session/{id}/challenges", get(session_challenges_handler))
        .route("/session/{id}/verdict", get(session_verdict_handler))
        .route("/session/{id}/har", get(session_har_handler))
        .route("/session/{id}/click", post(session_click_handler))
        .route("/session/{id}/click_xy", post(session_click_xy_handler))
        .route("/session/{id}/drag", post(session_drag_handler))
        .route(
            "/session/{id}/input",
            post(session_input_handler)
                .layer(axum::extract::DefaultBodyLimit::max(max_body_bytes())),
        )
        // File content rides in the JSON body as base64 — the axum default
        // 2 MiB cap would reject real product images/videos outright. Accept
        // both `/files` and `/set_files` so callers never hit a surprise 404.
        .route(
            "/session/{id}/files",
            post(session_set_files_handler)
                .layer(axum::extract::DefaultBodyLimit::max(max_body_bytes())),
        )
        .route(
            "/session/{id}/set_files",
            post(session_set_files_handler)
                .layer(axum::extract::DefaultBodyLimit::max(max_body_bytes())),
        )
        .route("/session/{id}/scroll", post(session_scroll_handler))
        .route("/session/{id}/viewport", post(session_viewport_handler))
        .route("/session/{id}/screenshot", post(session_screenshot_handler))
        .route(
            "/session/{id}/live/ws",
            get(routers::live_ws::session_live_ws_handler),
        )
        .route("/session/{id}/qr", get(session_qr_handler))
        .route("/session/{id}/qr/live", get(session_qr_live_handler))
        .route("/session/{id}/wait", post(session_wait_handler))
        .route(
            "/session/{id}/eval",
            post(session_eval_handler)
                .layer(axum::extract::DefaultBodyLimit::max(max_body_bytes())),
        )
        .route("/sessions", get(sessions_handler))
        .route("/session/{id}/close", post(session_close_handler))
        .route("/accounts", get(accounts_handler))
        .route("/accounts/{name}", delete(account_delete_handler))
        .route("/account/verify", post(account_verify_handler))
        .route("/account/login", post(account_login_handler))
        .route(
            "/account/import_browser",
            post(account_import_browser_handler),
        );
    #[cfg(feature = "authoring")]
    let app = app
        .route("/render", post(routers::render::render_handler))
        .route(
            "/render_markdown",
            post(routers::render::render_markdown_handler),
        );
    #[cfg(feature = "screenshot")]
    let app = app.route(
        "/screenshot",
        post(screenshot_handler).layer(axum::extract::DefaultBodyLimit::max(max_body_bytes())),
    );
    #[cfg(all(feature = "screenshot", feature = "authoring"))]
    let app = app
        .route(
            "/video",
            post(video_handler).layer(axum::extract::DefaultBodyLimit::max(max_body_bytes())),
        )
        .route(
            "/pdf",
            post(pdf_handler).layer(axum::extract::DefaultBodyLimit::max(max_body_bytes())),
        );

    // Interactive `/ui` sandbox preview, CDP (Playwright `connectOverCDP`), and native W3C WebDriver Classic + BiDi: same port.
    app.merge(ui_compositor::preview_routes())
        .merge(cdp::routes_with_initial_page())
        .merge(bidi::routes_with_webdriver())
}

/// #88: upgrades must not cost live sessions. On SIGTERM/SIGINT the live
/// fleet is flushed to the snapshot/account stores before the server stops
/// accepting — the replacement binary's startup restores every flushed
/// session under its own id (see the restore call before the listener
/// opens). The flush is budgeted: a session stuck mid-command keeps its
/// last per-command snapshot instead of holding the process past the
/// supervisor's kill timeout.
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
    tracing::info!("shutdown signal — stopping HTTP accept and draining in-flight requests");
}

async fn flush_state_on_shutdown() {
    tracing::info!("shutdown flush — persisting live sessions and browser state");
    let flushed = crate::session::SESSIONS
        .lock()
        .await
        .flush_for_shutdown()
        .await;
    if crate::store::is_enabled() {
        tracing::info!(
            "shutdown flush complete: {flushed} session(s) persisted; a restart restores them under the same ids"
        );
    } else {
        tracing::info!(
            "shutdown: local store disabled (DITING_STORE=0) — no session snapshots written"
        );
    }
    // Flush pending localStorage/IndexedDB writes, debounced route table, and
    // shared cookie jar before process exit so final writes survive cleanly.
    let _ = tokio::task::spawn_blocking(|| {
        diting::diting_js::ops::flush_local_storage_now();
        diting::route_table::flush_persisted_now();
        server::persist_shared_cookies();
        crate::store::shrink_memory();
    })
    .await;
}

/// 调用方交 JSON 和模板名。浏览器用自己文件夹里的模板生成 HTML，并交给面板显示。
/// 失败是结构化的：unknown_template 返 404 并带 known 清单——母体据此走
/// 「安排模型写一次模板并登记」，不用解析自由文本猜原因。
async fn open_handler(Json(body): Json<serde_json::Value>) -> impl IntoResponse {
    let template = body
        .get("template")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if template.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"ok": false, "error": "missing_template"})),
        );
    }
    let data = body.get("data").cloned().unwrap_or(serde_json::json!({}));
    match tmpl::open(&template, &data) {
        Ok(n) => (
            StatusCode::OK,
            Json(serde_json::json!({
                "ok": true,
                "template": template,
                "bytes": n,
            })),
        ),
        Err(e) => {
            let status = match &e {
                tmpl::OpenError::UnknownTemplate { .. } => StatusCode::NOT_FOUND,
                _ => StatusCode::BAD_REQUEST,
            };
            let mut body = serde_json::json!({
                "ok": false,
                "error": e.code(),
                "why": e.to_string(),
            });
            if let tmpl::OpenError::UnknownTemplate { id, known } = &e {
                body["template"] = serde_json::json!(id);
                body["known"] = serde_json::json!(known);
            }
            (status, Json(body))
        }
    }
}

async fn health_handler() -> impl IntoResponse {
    Json(health_body())
}

/// The /health body, split out so tests can assert on it directly.
///
/// Beyond liveness this carries the build identity — version, source commit,
/// the UA browser traffic presents, the default TLS fingerprint — so "which
/// binary am I talking to and what is it showing sites" is one cheap call
/// instead of a traffic sniff (the 0.3.0 tmall report hit exactly that gap:
/// the UA a session carried didn't match the docs and nothing on the box
/// could say why — it was an imported session keeping the copied request's
/// own Chrome UA, by design, but /health couldn't answer either way).
fn health_body() -> serde_json::Value {
    // The UA the browser paths carry: the DITING_UA override, else the
    // pinned persona (see BrowserContext's resolution chain — search-engine
    // transports keep their own defaults).
    let ua = diting::env_knobs::user_agent_override().unwrap_or_else(|| {
        diting::diting_browser::profiles::select_profile()
            .user_agent
            .to_string()
    });
    let tls = diting::diting_net::DEFAULT_TLS_FINGERPRINT;
    serde_json::json!({
        "status": "ok",
        "engine": "diting",
        "version": env!("CARGO_PKG_VERSION"),
        // Baked by diting's build.rs (single source; its rustc-env never
        // crosses crate boundaries, so this must ride diting's const).
        "commit": diting::BUILD_COMMIT,
        // The JS kernel the UA string only implies (#102): the actual V8
        // executing scripts, so "which engine is this really" doesn't
        // depend on the persona a session happened to carry.
        "v8": diting::diting_js::v8_version(),
        "ua": ua,
        "tls": tls,
        "rss_bytes": release_mem::current_rss_bytes(),
        "isolate_workers": runtime_pool::active_worker_count(),
        "bg_net": diting::diting_js::bg_net_stats(),
        "capabilities": {
            "screenshot": cfg!(feature = "screenshot"),
            "authoring": cfg!(feature = "authoring"),
            "stealth": true,
        }
    })
}

/// Process start, for the status page's uptime readout.
static STARTED: std::sync::LazyLock<std::time::Instant> =
    std::sync::LazyLock::new(std::time::Instant::now);

fn fmt_uptime(d: std::time::Duration) -> String {
    let secs = d.as_secs();
    let (days, rest) = (secs / 86400, secs % 86400);
    let (hours, mins) = (rest / 3600, (rest % 3600) / 60);
    match (days, hours) {
        (0, 0) => format!("{mins}m"),
        (0, _) => format!("{hours}h {mins}m"),
        _ => format!("{days}d {hours}h {mins}m"),
    }
}

/// Strict Content-Security-Policy for the embedded `/live` takeover page:
/// allows the single embedded `<script>`/`<style>`, same-origin API + WS,
/// `data:`/`blob:` screenshot frames, and blocks framing & base-URI injection.
const LIVE_HTML_CSP: &str = concat!(
    "default-src 'self'; script-src 'self' 'un",
    "safe-inline'; style-src 'self' 'un",
    "safe-inline'; img-src 'self' data: blob:; connect-src 'self' ws: wss:; ",
    "frame-ancestors 'none'; base-uri 'none'"
);

/// Human-takeover live view, embedded at compile time — a bare local binary
/// serves it without nginx (the hosted deployment fronts the same file).
/// `/session/:id/challenges` punish detection points a human here: clicks,
/// drags and typing land on the real session page, so a wall (taobao slider
/// etc.) can be solved in the very session the agent owns.
async fn live_handler() -> impl IntoResponse {
    (
        [
            (axum::http::header::CONTENT_SECURITY_POLICY, LIVE_HTML_CSP),
            (axum::http::header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (axum::http::header::REFERRER_POLICY, "no-referrer"),
        ],
        axum::response::Html(include_str!("../../../web/live.html")),
    )
}

/// Human-facing status page at `/`. Umbrel (and any self-hoster poking the
/// port) needs a page the browser can open after install; agents keep using
/// /health and /doctor. Everything is server-rendered — no client JS, no
/// external assets, works on an offline LAN box.
async fn status_handler() -> axum::response::Html<String> {
    let (sessions, uptime) = {
        let mut mgr = session::SESSIONS.lock().await;
        mgr.evict_expired();
        (mgr.session_count(), STARTED.elapsed())
    };
    let engine_rows = search_engine_rows().await;
    let available_n = engine_rows
        .iter()
        .filter(|e| e.get("available").and_then(|v| v.as_bool()) == Some(true))
        .count();
    let total_n = engine_rows.len();
    let available_list: String = engine_rows
        .iter()
        .filter(|e| e.get("available").and_then(|v| v.as_bool()) == Some(true))
        .filter_map(|e| e.get("name").and_then(|v| v.as_str()))
        .take(12)
        .collect::<Vec<_>>()
        .join(", ")
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;");
    let version = env!("CARGO_PKG_VERSION");
    let caps = [
        ("screenshot", cfg!(feature = "screenshot")),
        ("stealth", true),
    ]
    .map(|(name, on)| {
        if on {
            format!(r#"<span class="cap on">{name}</span>"#)
        } else {
            format!(r#"<span class="cap">{name}</span>"#)
        }
    })
    .join("");

    let html = format!(
        r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>diting</title>
<style>
  :root {{ color-scheme: light dark; }}
  body {{ font: 16px/1.6 ui-sans-serif, system-ui, sans-serif; margin: 0;
         display: flex; justify-content: center; min-height: 100vh;
         background: Canvas; color: CanvasText; }}
  main {{ max-width: 40rem; padding: 3rem 1.5rem 4rem; }}
  h1 {{ font-size: 1.4rem; margin: 0 0 .25rem; }}
  p.tag {{ margin: 0 0 2rem; opacity: .7; }}
  .ok {{ color: #1a7f37; }}
  dl {{ display: grid; grid-template-columns: max-content 1fr; gap: .4rem 1.5rem;
        margin: 0 0 2rem; }}
  dt {{ opacity: .7; }}
  dd {{ margin: 0; font-variant-numeric: tabular-nums; }}
  .cap {{ display: inline-block; border: 1px solid; border-radius: 1em;
          padding: .05rem .7rem; margin: 0 .35rem .35rem 0; opacity: .55; }}
  .cap.on {{ opacity: 1; border-color: #1a7f37; color: #1a7f37; }}
  table {{ border-collapse: collapse; width: 100%; font: .9rem/1.5 ui-monospace, monospace; }}
  td {{ padding: .3rem .6rem .3rem 0; vertical-align: top; }}
  td:first-child {{ opacity: .7; white-space: nowrap; }}
  footer {{ margin-top: 2.5rem; font-size: .85rem; opacity: .7; }}
  a {{ color: inherit; }}
</style>
</head>
<body>
<main>
  <h1>diting <small style="font-weight:400">v{version}</small></h1>
  <p class="tag">server-side browser for AI agents &mdash; one Rust binary, no Chromium</p>

  <dl>
    <dt>status</dt><dd><span class="ok">&#9679; running</span></dd>
    <dt>uptime</dt><dd>{}</dd>
    <dt>active sessions</dt><dd>{sessions}</dd>
    <dt>engine</dt><dd>diting</dd>
    <dt>search engines</dt><dd>{available_n}/{total_n} available — {available_list}</dd>
  </dl>

  <p style="margin-bottom:.5rem">capabilities</p>
  <p style="margin:0 0 2rem">{caps}</p>

  <table>
    <tr><td>GET&nbsp;&nbsp;/health</td><td>liveness + capabilities (JSON)</td></tr>
    <tr><td>GET&nbsp;&nbsp;/doctor</td><td>deep self-report, <code>?probe=true</code> for a live fetch</td></tr>
    <tr><td>GET&nbsp;&nbsp;/engines</td><td>search engines: names, categories, suspension state</td></tr>
    <tr><td>POST&nbsp;/fetch</td><td>fetch a URL, render JS, return markdown/HTML</td></tr>
    <tr><td>POST&nbsp;/search</td><td>multi-engine meta-search</td></tr>
    <tr><td>POST&nbsp;/screenshot</td><td>render a page to PNG (CPU)</td></tr>
    <tr><td>POST&nbsp;/video</td><td>page timelines &rarr; MP4 (needs ffmpeg)</td></tr>
    <tr><td>POST&nbsp;/pdf</td><td>page &rarr; paginated PDF / PNGs</td></tr>
    <tr><td>POST&nbsp;/download</td><td>streaming file download</td></tr>
    <tr><td>POST&nbsp;/session/:id/&hellip;</td><td>stateful browser session (navigate/click/eval/&hellip;)</td></tr>
  </table>

  <footer>
    <a href="https://github.com/yinnho/diting">github.com/yinnho/diting</a>
    &middot; <a href="https://github.com/yinnho/diting/blob/main/SKILL.md">agent guide</a>
    &middot; Apache-2.0
  </footer>
</main>
</body>
</html>"#,
        fmt_uptime(uptime)
    );

    axum::response::Html(html)
}

/// Query params for /doctor.
#[derive(Deserialize)]
struct DoctorParams {
    /// `?probe=true` runs a live micro-fetch (proves the fetch pipeline +
    /// network egress actually work, not just that the binary is up). Off by
    /// default - a probe spins up a browser and hits the network, so it's
    /// opt-in (borrowing agent-reach's lesson: "shutil.which() alone is NOT
    /// proof of health - really execute a lightweight command").
    #[serde(default)]
    probe: Option<bool>,
}

/// Deep capability self-report + optional live probe. Agents should call this
/// (not /health) when they want to know which features are usable before
/// relying on them.
async fn doctor_handler(Query(params): Query<DoctorParams>) -> impl IntoResponse {
    let capabilities = serde_json::json!({
        "screenshot": cfg!(feature = "screenshot"),
        "authoring": cfg!(feature = "authoring"),
        "stealth": true,
        // Where an agent lands the flows it distills (and reads README.md).
        "workflow_dir": flow::workflow_dir().to_string_lossy(),
        // /video's one external dependency, visible here too (the agent-browser
        // #2011 lesson: a doctor silent about ffmpeg reads healthy on a box
        // where every recording dies with EPIPE). Null = not probed.
        "ffmpeg": doctor_cli::ffmpeg_probe_json(),
        // The product stance, visible where agents and operators look first.
        "robots_honored": config::honor_robots(),
    });

    // Live engine health, not a static list: an agent deciding between
    // engines wants to know who is benched by a CAPTCHA right now.
    let search_engines = search_engine_rows().await;

    let probe = if params.probe.unwrap_or(false) {
        let probe_url = std::env::var("DITING_DOCTOR_URL")
            .unwrap_or_else(|_| "https://example.com".to_string());
        let req = FetchRequest {
            url: probe_url.clone(),
            format: OutputFormat::Markdown,
            selector: None,
            wait_secs: None,
            wait_until: None,
            timeout_ms: None,
            use_proxy: false,
            cookies: vec![],
            max_chars: 500,
            auto_bypass_challenge: true,
            render_tier: RenderTier::Auto,
            tls_fingerprint: None,
            js_extract: None,
            sanitize: true,
            capture_xhr: None,
            layout: false,
            resources: false,
            ..Default::default()
        };
        // do_fetch_async runs directly on the unified isolate worker pool
        // without occupying a Tokio blocking thread.
        let start = std::time::Instant::now();
        let result = do_fetch_async(req).await;
        let latency_ms = start.elapsed().as_millis() as u64;
        match result {
            Ok(resp) => serde_json::json!({
                "url": probe_url,
                "ok": true,
                "latency_ms": latency_ms,
                "title": resp.title,
                "content_chars": resp.content.chars().count(),
            }),
            Err(e) => serde_json::json!({
                "url": probe_url,
                "ok": false,
                "latency_ms": latency_ms,
                "error": format!("{:?}", e),
            }),
        }
    } else {
        serde_json::Value::Null
    };

    let available_engines: Vec<String> = search_engines
        .iter()
        .filter_map(|e| {
            if e.get("available").and_then(|v| v.as_bool()) == Some(true) {
                e.get("name")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
            } else {
                None
            }
        })
        .collect();
    Json(serde_json::json!({
        "status": "ok",
        "engine": "diting",
        "version": env!("CARGO_PKG_VERSION"),
        "commit": diting::BUILD_COMMIT,
        "v8": diting::diting_js::v8_version(),
        "capabilities": capabilities,
        "search_engines": search_engines,
        "available_engines": available_engines,
        "search_obs": crate::search::search_obs_snapshot(),
        "endpoints": doctor_cli::doctor_endpoints(),
        "session_endpoints": doctor_cli::doctor_session_endpoints(),
        "probe": probe,
    }))
}

async fn unknown_route_handler(
    method: axum::http::Method,
    uri: axum::http::Uri,
) -> impl IntoResponse {
    (
        StatusCode::NOT_FOUND,
        Json(serde_json::json!({
            "error": format!("unknown route: {} {}", method, uri.path()),
            "error_kind": "not_found",
            "hint": "GET /doctor for available endpoints and session_endpoints",
        })),
    )
}

/// Lazy-initialized TTL read from env (parsed once, then cached). Shared by
/// the /fetch and /search caches.
pub(crate) fn cache_ttl_secs() -> u64 {
    static TTL: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *TTL.get_or_init(|| {
        std::env::var("DITING_CACHE_TTL_SECS")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(600)
    })
}

pub(crate) fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

pub(crate) fn now_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

pub(crate) fn now_nanos() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
}

#[cfg(test)]
mod tests {
    use super::*;

    // #98: unknown flags are named, value flags shield their argument, and
    // bare "-" (stdin convention) passes through. --version/--help exit
    // paths are too trivial to pin; the guard logic is where bugs would live.
    #[test]
    fn unknown_flag_guard_names_offenders_and_shields_values() {
        let a = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(first_unknown_flag(&a(&["diting"])), None);
        assert_eq!(
            first_unknown_flag(&a(&["diting", "--panel", "--hide-scrollbars", "--version"])),
            None
        );
        assert_eq!(
            first_unknown_flag(&a(&["diting", "--allow-network", "10.0.0.0/8"])),
            None
        );
        assert_eq!(
            first_unknown_flag(&a(&["diting", "--port", "8089"])),
            Some("--port".to_string())
        );
        assert_eq!(
            first_unknown_flag(&a(&["diting", "--allow-network", "10.0.0.0/8", "-x"])),
            Some("-x".to_string())
        );
        assert_eq!(first_unknown_flag(&a(&["diting", "-"])), None);
        assert_eq!(
            first_unknown_flag(&a(&["diting", "mcp", "--allow-private-network"])),
            None
        );
        assert_eq!(
            first_unknown_flag(&a(&["diting", "serve", "--allow-private-network"])),
            None
        );
        assert_eq!(
            first_unknown_flag(&a(&["diting", "serve", "--port", "8089"])),
            Some("--port".to_string())
        );
        assert_eq!(first_unknown_flag(&a(&["diting", "--ui-compositor"])), None);
        assert_eq!(
            first_unknown_flag(&a(&["diting", "--ui-compositor=/tmp/custom-ui.sock"])),
            None
        );
        assert_eq!(
            first_unknown_flag(&a(&["diting", "--ui-compositor", "/tmp/custom-ui.sock"])),
            None
        );
        assert_eq!(
            first_unknown_flag(&a(&["diting", "--ui-compositor", "--hide-scrollbars"])),
            None
        );
        assert_eq!(
            first_unknown_flag(&a(&["diting", "--ui-compositor", "--bogus"])),
            Some("--bogus".to_string())
        );
        assert_eq!(
            first_unknown_flag(&a(&[
                "diting",
                "--ui-compositor",
                "/tmp/custom-ui.sock",
                "--port",
                "8089"
            ])),
            Some("--port".to_string())
        );
    }

    // 0.3.0 tmall report P2: /health must answer "which build am I talking
    // to and what is it presenting" — commit, UA, TLS — in one cheap call,
    // no network probe.
    #[test]
    fn health_body_reports_build_identity_and_fingerprint() {
        let body = health_body();
        assert_eq!(body["status"], "ok");
        assert_eq!(body["version"], env!("CARGO_PKG_VERSION"));
        let commit = body["commit"].as_str().expect("commit present");
        assert!(
            !commit.is_empty(),
            "commit is the git short hash or 'unknown'"
        );
        let ua = body["ua"].as_str().expect("ua present");
        assert!(ua.contains("Chrome/"), "persona UA expected, got: {ua}");
        // #102: the JS kernel version — engine truth behind the UA string,
        // V8 reports like "15.0.274.2".
        let v8 = body["v8"].as_str().expect("v8 version present");
        assert!(v8.contains('.'), "V8 version expected, got: {v8}");
        assert_eq!(body["tls"], diting::diting_net::DEFAULT_TLS_FINGERPRINT);
    }

    #[tokio::test]
    async fn app_error_classifies_typed_and_message_transport_failures() {
        use http_body_util::BodyExt as _;

        async fn decode(err: AppError) -> (StatusCode, serde_json::Value) {
            let resp = err.into_response();
            let status = resp.status();
            let bytes = resp.into_body().collect().await.unwrap().to_bytes();
            let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            (status, body)
        }

        // Typed NetFailure::TimedOut -> 504 + error_kind: "timeout".
        let (st, body) = decode(AppError::from(crate::error::Error::NavigationFailed {
            kind: diting::diting_net::NetFailure::TimedOut,
            message: "request aborted".into(),
        }))
        .await;
        assert_eq!(st, StatusCode::GATEWAY_TIMEOUT);
        assert_eq!(body["error_kind"], "timeout");

        // Typed NetFailure::ConnectionRefused -> 502 + error_kind: "network".
        let (st, body) = decode(AppError::from(crate::error::Error::NavigationFailed {
            kind: diting::diting_net::NetFailure::ConnectionRefused,
            message: "peer refused".into(),
        }))
        .await;
        assert_eq!(st, StatusCode::BAD_GATEWAY);
        assert_eq!(body["error_kind"], "network");

        // Navigation deadline message -> 504 + error_kind: "timeout" (never opaque 500).
        let (st, body) = decode(AppError::from(anyhow::anyhow!(
            "navigation error: Network error: navigation exceeded 8000ms deadline before commit"
        )))
        .await;
        assert_eq!(st, StatusCode::GATEWAY_TIMEOUT);
        assert_eq!(body["error_kind"], "timeout");

        // TLS handshake / uppercase Connect error -> 502 + error_kind: "network".
        let (st, body) = decode(AppError::from(anyhow::anyhow!(
            "navigation error: Network error: client error (Connect): TLS handshake eof"
        )))
        .await;
        assert_eq!(st, StatusCode::BAD_GATEWAY);
        assert_eq!(body["error_kind"], "network");

        // Policy errors must stay 403 / 429 even if they embed transport words.
        let (st, body) = decode(AppError::from(anyhow::anyhow!(
            "robots.txt denied https://example.com/ (unreachable dns timeout)"
        )))
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN);
        assert_eq!(body["error_kind"], "forbidden");

        let (st, body) = decode(AppError::from(anyhow::anyhow!(
            "rate limit: slow down on example.com"
        )))
        .await;
        assert_eq!(st, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(body["error_kind"], "rate_limited");
    }

    #[tokio::test]
    async fn unknown_route_returns_structured_json_404_and_doctor_lists_session_routes() {
        use http_body_util::BodyExt as _;
        let resp = unknown_route_handler(
            axum::http::Method::POST,
            "/session/s_1/typo_route".parse().unwrap(),
        )
        .await
        .into_response();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["error_kind"], "not_found");
        assert!(
            body["hint"].as_str().unwrap_or("").contains("/doctor"),
            "{body}"
        );
        let sess_eps = doctor_cli::doctor_session_endpoints();
        assert!(sess_eps.contains(&"/session/:id/files"));
        assert!(sess_eps.contains(&"/session/:id/set_files"));
        assert!(sess_eps.contains(&"/session/:id/verdict"));
    }

    #[tokio::test]
    async fn live_handler_sets_csp_and_live_html_avoids_raw_innerhtml_and_cross_origin_token() {
        let resp = live_handler().await.into_response();
        assert_eq!(resp.status(), StatusCode::OK);
        let csp = resp
            .headers()
            .get(axum::http::header::CONTENT_SECURITY_POLICY)
            .and_then(|v| v.to_str().ok())
            .expect("CSP header must be present on /live");
        assert!(csp.contains("default-src 'self'"), "unexpected CSP: {csp}");
        assert!(
            csp.contains("frame-ancestors 'none'"),
            "unexpected CSP: {csp}"
        );
        assert!(csp.contains("base-uri 'none'"), "unexpected CSP: {csp}");
        assert!(
            csp.contains("connect-src 'self' ws: wss:"),
            "unexpected CSP: {csp}"
        );
        assert_eq!(
            resp.headers()
                .get(axum::http::header::X_CONTENT_TYPE_OPTIONS)
                .and_then(|v| v.to_str().ok()),
            Some("nosniff")
        );
        assert_eq!(
            resp.headers()
                .get(axum::http::header::REFERRER_POLICY)
                .and_then(|v| v.to_str().ok()),
            Some("no-referrer")
        );

        let html = include_str!("../../../web/live.html");
        assert!(
            !html.contains(".innerHTML"),
            "web/live.html must not use raw innerHTML interpolation"
        );
        assert!(
            html.contains("API_SAME_ORIGIN") && html.contains("isSameOriginUrl"),
            "web/live.html must gate Bearer/?token= strictly on same-origin URLs"
        );
    }
}
