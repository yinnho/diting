//! Stateful session routes (ARCHITECTURE.md P2): the /session/:id/... face
//! over the session actor, plus /sessions, /flow/run, /import/curl and the
//! named-account endpoints. Split from the crate root; behavior unchanged.
use axum::extract::Json;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use serde::{Deserialize, Serialize};

use crate::session;
use crate::{AppError, account, flow};

pub(crate) use super::sessions_accounts_qr::{
    account_delete_handler, account_import_browser_handler, account_login_handler,
    account_verify_handler, accounts_handler, flow_run_handler, import_curl_handler,
    session_qr_handler, session_qr_live_handler,
};

// ---------------------------------------------------------------------------
// Session API types
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Deserialize)]
pub struct SessionGeolocation {
    pub latitude: f64,
    pub longitude: f64,
    #[serde(default)]
    pub accuracy: Option<f64>,
}

#[derive(Debug, Deserialize)]
pub struct SessionCreateRequest {
    /// Initial URL: creation navigates here before the session id is usable
    /// (the wizard pattern). `start_url` is honored as an alias (#115) — a
    /// caller guessing that name must not land on about:blank in silence.
    #[serde(default, alias = "start_url")]
    pub url: Option<String>,
    /// Proxy preference:
    /// - `Some(true)`: force every request through `DITING_PROXY`.
    /// - `Some(false)`: strict direct — disable `diting_net::hedge` failover
    ///   to proxy so single-session cookies never mix direct & proxy IPs.
    /// - `None` (omitted): automatic per-host routing (`DITING_PROXY_MODE`).
    #[serde(default)]
    pub use_proxy: Option<bool>,
    /// Cookies to inject before navigation. Entries are `"name=value"`
    /// strings or CDP-style objects `{"name","value","domain",...}` —
    /// browser-exported login state arrives in the object shape.
    /// Round-trips with GET /session/:id/cookies.
    #[serde(default, deserialize_with = "crate::server::cookie_list_from_json")]
    pub cookies: Vec<String>,
    /// Web Storage to inject after the initial navigation lands:
    /// `{"local_storage": {"k":"v"}, "session_storage": {"k":"v"}}`.
    /// Round-trips with GET /session/:id/storage.
    pub storage: Option<serde_json::Value>,
    /// Idle time-to-live in seconds (default: 480, clamped 60..3600).
    #[serde(default)]
    pub ttl_secs: Option<u64>,
    /// Initial viewport width in CSS pixels — pinned for the session's life.
    #[serde(default)]
    pub width: Option<u32>,
    /// Initial viewport height in CSS pixels.
    #[serde(default)]
    pub height: Option<u32>,
    /// Mobile device emulation for the initial viewport.
    #[serde(default)]
    pub mobile: bool,
    /// Exempt the session from the idle reaper (lives until close/exit).
    #[serde(default)]
    pub keepalive: bool,
    /// Persist the login state to the local store after every action; the
    /// same session id revives logged-in after idle expiry or a server
    /// restart. An explicit DELETE /session/:id drops the snapshot.
    #[serde(default)]
    pub persistent: bool,
    /// Run as a named login identity (the multi-account layer): a private
    /// cookie jar seeded from the account record, write-back to the account
    /// store after every action. `taobao-scraper` vs `taobao-publisher` —
    /// concurrent logins that never clobber each other. The account record
    /// survives the session; a later create with the same name picks up the
    /// warm jar, plus the record's captured localStorage/sessionStorage
    /// (replayed onto the captured origin; an explicit `storage` body field
    /// wins). 1-64 chars of [a-zA-Z0-9_-].
    #[serde(default)]
    pub account: Option<String>,
    /// Optional User-Agent to teach as the account's device persona on first
    /// create (teach-once). Prefer Mac/Win fleet-major Chrome (the fleet UA
    /// claim); mismatched UA majors are coerced to the fleet major
    /// (`chrome_target`). Ignored when the account already has a
    /// stored persona. When omitted on Darwin (or with
    /// `DITING_PERSONA_OS=mac`), the engine pins the Mac fleet Chrome.
    #[serde(default)]
    pub persona_ua: Option<String>,
    /// Explicit per-session User-Agent override applied BEFORE the initial
    /// navigation (overrides both default and stored account persona for this
    /// session, e.g. mobile iPhone/Android H5 pages).
    #[serde(default)]
    pub user_agent: Option<String>,
    /// Optional explicit locale override (e.g. `"zh-CN"`, `"en-US"`, or
    /// `"zh-CN,zh;q=0.9"`) applied BEFORE the initial navigation to HTTP
    /// `Accept-Language`, `navigator.language(s)`, and `Intl` defaults.
    #[serde(default)]
    pub locale: Option<String>,
    /// Optional explicit IANA timezone override (e.g. `"Asia/Shanghai"`)
    /// applied BEFORE the initial navigation to `Intl.DateTimeFormat` and
    /// `Date.prototype.getTimezoneOffset()`. When omitted and `geolocation` is
    /// provided, the timezone is inferred from the coordinates.
    #[serde(default)]
    pub timezone: Option<String>,
    /// Optional explicit geolocation `{ latitude, longitude, accuracy? }`
    /// injected natively into `navigator.geolocation` before navigation.
    /// When omitted, `navigator.geolocation` denies instead of fabricating
    /// coordinates.
    #[serde(default)]
    pub geolocation: Option<SessionGeolocation>,
}

#[derive(Debug, Serialize)]
pub struct SessionCreateResponse {
    pub session_id: String,
    pub url: Option<String>,
    /// Idle budget left before auto-eviction; absent for keepalive sessions.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_in_secs: Option<u64>,
    /// Echoed only for persistent sessions (the snapshot is live).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub persistent: bool,
    /// Echoed only for account sessions (named identity, private jar).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct SessionClickRequest {
    /// Interactive index from `/state` or `/snapshot`. Optional when `ref` is set.
    #[serde(default)]
    pub index: Option<usize>,
    /// Actionable ref from `/snapshot` (`e12`). Optional when `index` is set.
    #[serde(default, rename = "ref")]
    pub element_ref: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct SessionInputRequest {
    /// Interactive index from `/state` or `/snapshot`. Optional when `ref` is set.
    #[serde(default)]
    pub index: Option<usize>,
    /// Actionable ref from `/snapshot` (`e12`). Optional when `index` is set.
    #[serde(default, rename = "ref")]
    pub element_ref: Option<String>,
    pub text: String,
    /// "full" types per-character with keydown/keypress/input/keyup cycles.
    #[serde(default)]
    pub events: Option<String>,
}

/// Resolve `index` and/or `ref=eN` from a click/input body into one interactive index.
fn resolve_element_index(
    index: Option<usize>,
    element_ref: Option<&str>,
) -> Result<usize, AppError> {
    match (index, element_ref.map(str::trim).filter(|s| !s.is_empty())) {
        (Some(i), Some(r)) => {
            let ri = session::snapshot::parse_element_ref(r).map_err(AppError::BadRequest)?;
            if ri != i {
                return Err(AppError::BadRequest(format!(
                    "index ({i}) and ref ({r}) disagree — pass one, or make them match"
                )));
            }
            Ok(i)
        }
        (Some(i), None) => Ok(i),
        (None, Some(r)) => session::snapshot::parse_element_ref(r).map_err(AppError::BadRequest),
        (None, None) => Err(AppError::BadRequest(
            "provide index (from /state) or ref (from /snapshot, e.g. e3)".into(),
        )),
    }
}

#[derive(Debug, Deserialize)]
pub struct SessionSetFilesRequest {
    /// CSS selector for the file input — file inputs are often hidden, so the
    /// interactive index from GET /session/:id/state may not include them.
    /// OMIT it to feed the PENDING FILE CHOOSER instead (#239): the
    /// INPUT[type=file] the page most recently click()-ed (upload widgets
    /// arm one inside their own click handler; their input is often
    /// off-DOM, unreachable by any selector).
    #[serde(default)]
    pub selector: Option<String>,
    #[serde(default)]
    pub files: Vec<SessionFileSpec>,
}

#[derive(Debug, Deserialize)]
pub struct SessionFileSpec {
    pub name: String,
    /// File content, standard base64 (padding allowed).
    pub content_base64: String,
    #[serde(default)]
    pub mime_type: Option<String>,
    /// ECMAScript time, defaults to now.
    #[serde(default)]
    pub last_modified: Option<f64>,
}

#[derive(Debug, Deserialize)]
pub struct SessionScrollRequest {
    #[serde(default = "default_scroll_direction")]
    pub direction: session::ScrollDirection,
    #[serde(default = "default_scroll_amount")]
    pub amount: u32,
    #[serde(default)]
    pub delta_x: Option<f64>,
    #[serde(default)]
    pub delta_y: Option<f64>,
    #[serde(default)]
    pub x: Option<f64>,
    #[serde(default)]
    pub y: Option<f64>,
    #[serde(default)]
    pub selector: Option<String>,
}

/// Request-body ceiling for the JSON-heavy routes (session eval, /screenshot,
/// /video, /pdf). Default 64 MiB, raised via DITING_MAX_BODY_BYTES —
/// the axum default of 2 MiB rejected base64 image payloads before the
/// script even ran (0.4.1 taobao report, problem 1). Read once at router
/// construction; eval's 413 classification re-reads it so the message always
/// names the limit actually in force.
pub(crate) fn max_body_bytes() -> usize {
    std::env::var("DITING_MAX_BODY_BYTES")
        .ok()
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(64 * 1024 * 1024)
        .clamp(1024, 512 * 1024 * 1024)
}

fn default_scroll_direction() -> session::ScrollDirection {
    session::ScrollDirection::Down
}

fn default_scroll_amount() -> u32 {
    3
}

#[derive(Debug, Deserialize)]
pub struct SessionEvalRequest {
    pub script: String,
    /// Await budget for the script's promise in ms (default 5000, clamped
    /// 100..120000). Slow page-side work — uploads through the page's own
    /// fetch — legitimately outlives the default; on expiry the call
    /// returns HTTP 504 with an EVAL_TIMEOUT error (the script may still
    /// be running) instead of a silent `result: null` (0.4.1 taobao
    /// report).
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Deserialize)]
pub struct SessionViewportRequest {
    pub width: Option<u32>,
    pub height: Option<u32>,
    #[serde(default)]
    pub mobile: bool,
}

#[derive(Debug, Deserialize, Default)]
pub struct SessionScreenshotRequest {
    pub width: Option<u32>,
    pub height: Option<u32>,
    #[serde(default)]
    pub full_page: bool,
    pub selector: Option<String>,
    #[serde(default)]
    pub selector_all: bool,
    /// Device pixel ratio (#185): rasterize at device resolution, bitmap
    /// comes back width·dpr × height·dpr. Clamped to 1.0..=3.0.
    pub dpr: Option<f32>,
}

#[derive(Debug, Deserialize, Default)]
pub struct SessionWaitRequest {
    pub selector: Option<String>,
    pub predicate: Option<String>,
    #[serde(default = "default_wait_timeout_ms")]
    pub timeout_ms: u64,
}

fn default_wait_timeout_ms() -> u64 {
    10_000
}

#[derive(Debug, Deserialize)]
pub struct SessionNavigateRequest {
    pub url: String,
    /// Optional page readiness condition (`domcontentloaded`, `load`,
    /// `networkidle` / `networkidle0`, `networkidle2`, `domstable`, `done`).
    /// Defaults to `"load"` when omitted.
    #[serde(default)]
    pub wait_until: Option<crate::server::FetchWaitUntil>,
}

// ---------------------------------------------------------------------------
// Session handlers
// ---------------------------------------------------------------------------

const MAX_SESSION_COOKIES: usize = 512;
const MAX_PRELOAD_SCRIPTS: usize = 64;
const MAX_PRELOAD_TOTAL_BYTES: usize = 8 * 1024 * 1024;
const MAX_SET_FILES: usize = 64;

pub(crate) async fn session_create_handler(
    Json(req): Json<SessionCreateRequest>,
) -> Result<impl IntoResponse, AppError> {
    if let Some(url) = req.url.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        crate::server::validate_nav_url(url, true)
            .map_err(|msg| AppError::BadRequest(msg.to_string()))?;
    }
    if req.cookies.len() > MAX_SESSION_COOKIES {
        return Err(AppError::BadRequest(format!(
            "too many cookies ({} > max {MAX_SESSION_COOKIES})",
            req.cookies.len()
        )));
    }
    let user_agent = match req
        .user_agent
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        None => None,
        Some(ua) if ua.len() > 4096 || ua.contains(['\r', '\n', '\0']) => {
            return Err(AppError::BadRequest(
                "invalid user_agent header value".to_string(),
            ));
        }
        Some(ua) => Some(ua.to_string()),
    };
    let locale = match req
        .locale
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        None => None,
        Some(raw) => {
            if diting::locale::normalize_locale_override(raw).is_none() {
                return Err(AppError::BadRequest(
                    "invalid locale override value".to_string(),
                ));
            }
            Some(raw.to_string())
        }
    };
    let timezone = match req
        .timezone
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        None => None,
        Some(raw) => match diting::locale::normalize_timezone_id(raw) {
            Some(tz) => Some(tz),
            None => {
                return Err(AppError::BadRequest(
                    "invalid timezone override value".to_string(),
                ));
            }
        },
    };
    let geolocation = match req.geolocation {
        None => None,
        Some(g) => {
            let acc = g.accuracy.unwrap_or(20.0);
            if !g.latitude.is_finite() || !(-90.0..=90.0).contains(&g.latitude) {
                return Err(AppError::BadRequest(
                    "geolocation.latitude must be finite and in -90..=90".to_string(),
                ));
            }
            if !g.longitude.is_finite() || !(-180.0..=180.0).contains(&g.longitude) {
                return Err(AppError::BadRequest(
                    "geolocation.longitude must be finite and in -180..=180".to_string(),
                ));
            }
            if !acc.is_finite() || acc < 0.0 {
                return Err(AppError::BadRequest(
                    "geolocation.accuracy must be finite and >= 0".to_string(),
                ));
            }
            Some((g.latitude, g.longitude, acc))
        }
    };
    let account = match req.account.as_deref() {
        None => None,
        Some(name) => {
            account::validate_name(name).map_err(AppError::BadRequest)?;
            Some((crate::store::REST_OWNER.to_string(), name.to_string()))
        }
    };
    // Teach persona before the session thread reads it (same shape as
    // import/curl): explicit persona_ua, else DITING_UA / Darwin Mac pin.
    if let Some((owner, name)) = &account {
        let owner_s = owner.clone();
        let name_s = name.clone();
        let hint = account::resolve_ua_hint(req.persona_ua.as_deref());
        let _ = tokio::task::spawn_blocking(move || {
            let _ = account::persona_for(&owner_s, &name_s, hint.as_deref());
        })
        .await;
    }
    let mut mgr = session::SESSIONS.lock().await;
    mgr.evict_expired();
    let pin = match (
        req.width.map(|w| w.clamp(1, 16384)),
        req.height.map(|h| h.clamp(1, 16384)),
    ) {
        (None, None) if !req.mobile => None,
        (None, None) => Some((Some(390), Some(844), true)),
        (w, h) => Some((w, h, req.mobile)),
    };
    let overrides = crate::runtime_pool::SessionOverrides {
        user_agent,
        locale,
        timezone,
        geolocation,
        viewport: pin,
    };
    let use_proxy = req.use_proxy.unwrap_or(false);
    let strict_direct = req.use_proxy == Some(false);
    let id = mgr.create_with_strict_direct(
        req.url.as_deref(),
        use_proxy,
        strict_direct,
        req.cookies,
        req.storage,
        req.ttl_secs,
        overrides,
        req.keepalive,
        req.persistent,
        account,
    );
    let expires_in_secs = mgr.expires_in_secs(&id);
    Ok((
        StatusCode::OK,
        Json(SessionCreateResponse {
            expires_in_secs,
            session_id: id,
            url: req.url,
            persistent: req.persistent,
            account: req.account,
        }),
    ))
}

/// Derive a session carrying the source's login state (cookies + storage +
/// viewport + dialog policy); the source stays untouched.
pub(crate) async fn session_clone_handler(
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Result<impl IntoResponse, AppError> {
    let resp = session::clone_session_unlocked(&id)
        .await
        .map_err(session_err)?;
    Ok((StatusCode::OK, Json(resp)))
}

/// Live sessions with idle age and time left before auto-eviction — the
/// discovery twin of /session/create (reuse instead of spawning a fresh V8
/// thread per step).
pub(crate) async fn session_list_handler() -> impl IntoResponse {
    let mut mgr = session::SESSIONS.lock().await;
    mgr.evict_expired();
    let sessions = mgr.list();
    axum::Json(serde_json::json!({ "count": sessions.len(), "sessions": sessions }))
}

/// Replace the session's document-start preload group (empty array clears).
/// Sources run before each new document's own scripts — including inline
/// `<script>` tags — the only hook that beats pages whose signing layer
/// captures `window.fetch`/XHR natives at parse time (issue #96, xhs's
/// inline jsvmp). Set before the first navigate of a fresh session and it
/// applies to every navigation from then on.
#[derive(Deserialize)]
pub(crate) struct SessionPreloadBody {
    /// Full JS sources, in order. `[]` clears the group when no recipes.
    #[serde(default)]
    scripts: Vec<String>,
    /// Builtin recipe name appended after `scripts` (e.g. "xhs-sign") —
    /// opt-in document-start wrapper (#84). Not auto-mounted by host;
    /// platform flows own the default path. Kept for back-compat; prefer
    /// `recipes` when mounting several.
    #[serde(default)]
    recipe: Option<String>,
    /// Builtin recipe names appended after `recipe` (same resolve path as
    /// flow `preload` `recipes:[]`). Order: `scripts`, then `recipe`, then
    /// `recipes[]`. Unknown names are an error, not a silent no-op.
    #[serde(default)]
    recipes: Vec<String>,
    /// Also evaluate the same sources on the *current* document (mirrors
    /// flow `preload` `apply_now`). Document-start alone only arms the next
    /// navigation; set this when attaching a recipe to an already-open page.
    #[serde(default)]
    apply_now: bool,
}

pub(crate) async fn session_preload_handler(
    axum::extract::Path(id): axum::extract::Path<String>,
    Json(body): Json<SessionPreloadBody>,
) -> Result<impl IntoResponse, AppError> {
    let scripts = body.scripts;
    if scripts.len() > MAX_PRELOAD_SCRIPTS {
        return Err(AppError::BadRequest(format!(
            "too many preload scripts ({} > max {MAX_PRELOAD_SCRIPTS})",
            scripts.len()
        )));
    }
    let total_bytes: usize = scripts.iter().map(String::len).sum();
    if total_bytes > MAX_PRELOAD_TOTAL_BYTES {
        return Err(AppError::PayloadTooLarge(format!(
            "preload scripts total size ({total_bytes}B) exceeds {MAX_PRELOAD_TOTAL_BYTES}B limit"
        )));
    }
    if let Some(name) = body
        .recipe
        .as_deref()
        .or_else(|| body.recipes.first().map(String::as_str))
    {
        return Err(AppError::BadRequest(format!(
            "unknown preload recipe '{name}'"
        )));
    }
    let resp = session::send_command(&id, |reply| session::SessionCommand::SetPreload {
        scripts: scripts.clone(),
        reply,
    })
    .await
    .map_err(session_err)?;
    // Document-start alone only arms the *next* navigation. Mirror flow
    // preload `apply_now` so HTTP callers can install recipes on a live page.
    if body.apply_now {
        for (i, src) in scripts.iter().enumerate() {
            session::send_command(&id, |reply| session::SessionCommand::Eval {
                script: src.clone(),
                timeout_ms: None,
                reply,
            })
            .await
            .map_err(|e| {
                // Keep session-lifecycle codes (404/503); script failures become
                // a BadRequest naming which source index failed (mirrors flow).
                match &e {
                    session::SessionError::NotFound(_)
                    | session::SessionError::Expired(_)
                    | session::SessionError::ThreadDied(_) => session_err(e),
                    other => {
                        AppError::BadRequest(format!("preload apply_now script[{i}]: {other}"))
                    }
                }
            })?;
        }
    }
    Ok((StatusCode::OK, Json(resp)))
}

pub(crate) async fn session_navigate_handler(
    axum::extract::Path(id): axum::extract::Path<String>,
    Json(req): Json<SessionNavigateRequest>,
) -> Result<impl IntoResponse, AppError> {
    crate::server::validate_nav_url(&req.url, true)
        .map_err(|msg| AppError::BadRequest(msg.to_string()))?;
    let wait_until = req
        .wait_until
        .map(crate::server::FetchWaitUntil::into_engine_wait_until);
    let resp = session::send_command(&id, |reply| session::SessionCommand::Navigate {
        url: req.url.clone(),
        wait_until,
        reply,
    })
    .await
    .map_err(session_err)?;
    Ok((StatusCode::OK, Json(resp)))
}

/// Session-command errors → HTTP semantics: a dead session is 404, a
/// dormant shell 409 (the id exists — wake it with a working command), a
/// crashed thread 503, the stance gate 429, everything else 500.
pub(crate) fn session_err(e: session::SessionError) -> AppError {
    if let session::SessionError::Command(msg) = &e {
        if msg.starts_with("rate limit:") {
            return AppError::TooManyRequests(msg.clone());
        }
        return AppError::from(anyhow::anyhow!("{msg}"));
    }
    match e {
        session::SessionError::NotFound(msg) | session::SessionError::Expired(msg) => {
            AppError::NotFound(msg)
        }
        // An await-budget expiry is a timeout, not a bad script — 504 lets
        // callers branch on "retry slower / raise timeout_ms" separately
        // from "my script threw" (0.4.1 taobao report, problem 2).
        session::SessionError::Eval(msg)
            if msg.contains("timed out") || msg.contains("EVAL_TIMEOUT") =>
        {
            AppError::GatewayTimeout(msg)
        }
        session::SessionError::Eval(msg) => AppError::BadRequest(msg),
        session::SessionError::ThreadDied(msg) => AppError::ServiceUnavailable(msg),
        session::SessionError::Dormant(msg) => AppError::Conflict(msg),
        session::SessionError::Command(msg) => AppError::Internal(msg),
    }
}

pub(crate) async fn session_state_handler(
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Result<impl IntoResponse, AppError> {
    // Read-only probe (hosted-incident 10-14): state must not renew the
    // idle TTL, and a dormant shell answers from its snapshot instead of
    // waking the page.
    {
        let mgr = session::SESSIONS.lock().await;
        if let Some(url) = mgr.dormant_url(&id) {
            let body = serde_json::json!({
                "session_id": id,
                "url": url,
                "dormant": true,
                "hint": "registered at boot without page JS — navigate/eval/click revives it",
            });
            return Ok((
                StatusCode::OK,
                [(axum::http::header::CONTENT_TYPE, "application/json")],
                body.to_string(),
            ));
        }
    }
    let compact_text =
        session::send_command_readonly(&id, |reply| session::SessionCommand::State { reply })
            .await
            .map_err(session_err)?;
    // Return as plain text for token efficiency.
    Ok((
        StatusCode::OK,
        [(
            axum::http::header::CONTENT_TYPE,
            "text/plain; charset=utf-8",
        )],
        compact_text,
    ))
}

#[derive(Debug, Deserialize, Default)]
pub(crate) struct SessionSnapshotQuery {
    /// `json` (default) or `text` (compact a11y-ish lines with `[ref=eN]`).
    #[serde(default)]
    pub format: Option<String>,
}

/// Agent-friendly interactive snapshot: role / name / actionable `ref=eN`
/// (Obscura / Playwright-a11y style). Refs bind the same element_map as
/// `/state`, so `POST .../click {"ref":"e3"}` works after a snapshot.
/// Read-only for idle TTL (same as `/state`).
pub(crate) async fn session_snapshot_handler(
    axum::extract::Path(id): axum::extract::Path<String>,
    axum::extract::Query(q): axum::extract::Query<SessionSnapshotQuery>,
) -> Result<impl IntoResponse, AppError> {
    {
        let mgr = session::SESSIONS.lock().await;
        if let Some(url) = mgr.dormant_url(&id) {
            let body = serde_json::json!({
                "session_id": id,
                "url": url,
                "dormant": true,
                "hint": "registered at boot without page JS — navigate/eval/click revives it",
            });
            return Ok((
                StatusCode::OK,
                [(axum::http::header::CONTENT_TYPE, "application/json")],
                body.to_string(),
            ));
        }
    }
    let snap =
        session::send_command_readonly(&id, |reply| session::SessionCommand::Snapshot { reply })
            .await
            .map_err(session_err)?;

    let format = q.format.as_deref().unwrap_or("json").to_ascii_lowercase();
    if format == "text" || format == "a11y" {
        let text = session::snapshot::format_snapshot_text(&snap);
        return Ok((
            StatusCode::OK,
            [(
                axum::http::header::CONTENT_TYPE,
                "text/plain; charset=utf-8",
            )],
            text,
        ));
    }
    Ok((
        StatusCode::OK,
        [(axum::http::header::CONTENT_TYPE, "application/json")],
        snap.to_string(),
    ))
}

/// Snapshot the session's localStorage/sessionStorage (round-trips with
/// session/create's `storage` field).
pub(crate) async fn session_storage_handler(
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Result<impl IntoResponse, AppError> {
    let text = session::send_command(&id, |reply| session::SessionCommand::Storage { reply })
        .await
        .map_err(session_err)?;
    let val: serde_json::Value = serde_json::from_str(&text)
        .map_err(|e| AppError::Internal(format!("storage parse error: {}", e)))?;
    Ok((StatusCode::OK, Json(val)))
}

/// Recent page console output (ring buffer of 500). Optional query filters:
/// `?level=error&since_ts=<epoch_ms>&url_contains=<substr>&limit=<n>`.
#[derive(Deserialize)]
pub(crate) struct SessionConsoleQuery {
    level: Option<String>,
    since_ts: Option<u64>,
    url_contains: Option<String>,
    limit: Option<usize>,
}

pub(crate) async fn session_console_handler(
    axum::extract::Path(id): axum::extract::Path<String>,
    axum::extract::Query(q): axum::extract::Query<SessionConsoleQuery>,
) -> Result<impl IntoResponse, AppError> {
    let filter = session::ConsoleFilter {
        level: q.level,
        since_ts: q.since_ts,
        url_contains: q.url_contains,
        limit: q.limit.map(|l| l.min(500)),
    };
    let text = session::send_command(&id, |reply| session::SessionCommand::Console {
        filter,
        reply,
    })
    .await
    .map_err(session_err)?;
    let val: serde_json::Value = serde_json::from_str(&text)
        .map_err(|e| AppError::Internal(format!("console parse error: {}", e)))?;
    Ok((StatusCode::OK, Json(val)))
}

#[derive(Deserialize)]
pub(crate) struct SessionDialogBody {
    action: String,
    #[serde(default)]
    prompt_text: Option<String>,
}

/// Inspect or flip the session's dialog policy (window.alert/confirm/prompt
/// are auto-answered, never blocking; entries land in /console at level
/// "dialog"). POST {"action":"list"|"accept"|"dismiss", "prompt_text"?}.
pub(crate) async fn session_dialog_handler(
    axum::extract::Path(id): axum::extract::Path<String>,
    axum::Json(body): axum::Json<SessionDialogBody>,
) -> Result<impl IntoResponse, AppError> {
    let text = session::send_command(&id, |reply| session::SessionCommand::Dialog {
        action: body.action,
        prompt_text: body.prompt_text,
        reply,
    })
    .await
    .map_err(session_err)?;
    let val: serde_json::Value = serde_json::from_str(&text)
        .map_err(|e| AppError::Internal(format!("dialog parse error: {}", e)))?;
    Ok((StatusCode::OK, Json(val)))
}

#[derive(Deserialize)]
pub(crate) struct SessionExportQuery {
    /// `bash` (default) emits a runnable curl replay script;
    /// `jsonl` emits the raw action log;
    /// `json` emits a flow.json document (recorded steps as editable,
    /// replayable ops — cookies/storage stripped; replay via /flow/run).
    #[serde(default)]
    format: Option<String>,
}

/// Export the session's recorded actions: as a bash+curl replay script
/// (default — replay with zero model tokens), as raw JSONL, or as a
/// flow.json document for POST /flow/run.
pub(crate) async fn session_export_handler(
    axum::extract::Path(id): axum::extract::Path<String>,
    axum::extract::Query(q): axum::extract::Query<SessionExportQuery>,
) -> Result<impl IntoResponse, AppError> {
    let jsonl = session::send_command(&id, |reply| session::SessionCommand::Export { reply })
        .await
        .map_err(session_err)?;
    match q.format.as_deref() {
        Some("jsonl") => Ok((
            StatusCode::OK,
            [(axum::http::header::CONTENT_TYPE, "application/x-ndjson")],
            jsonl,
        )),
        Some("json") => {
            let doc = flow::recorded_to_flow(&jsonl);
            Ok((
                StatusCode::OK,
                [(axum::http::header::CONTENT_TYPE, "application/json")],
                doc.to_string(),
            ))
        }
        _ => {
            let script = session::replay_bash(&jsonl, "http://127.0.0.1:8089");
            Ok((
                StatusCode::OK,
                [(
                    axum::http::header::CONTENT_TYPE,
                    "text/x-shellscript; charset=utf-8",
                )],
                script,
            ))
        }
    }
}

#[derive(Deserialize)]
pub(crate) struct SessionNetworkQuery {
    /// `media` extracts playback/stream links (m3u8, mp4, ...) from the
    /// requests the page actually issued; anything else lists all traffic.
    #[serde(default)]
    filter: Option<String>,
    /// Add an `xhr` array of background API responses (the page's own fetch/
    /// XHR traffic with retained bodies) alongside the request rows.
    #[serde(default)]
    include_bodies: Option<bool>,
    /// Add each request's outbound header set to its row (`headers` on the
    /// compact rows, `request_headers` on the `xhr` rows) — what the page's
    /// JS actually sent, customs like `x-s` included (#97). Off by default:
    /// headers can carry tokens.
    #[serde(default)]
    include_headers: Option<bool>,
    /// Narrow the `xhr` array to URLs containing this substring.
    #[serde(default)]
    url_contains: Option<String>,
    /// Per-body character cap for the `xhr` array (default 4000).
    #[serde(default)]
    body_max_chars: Option<usize>,
}

/// The session's network request log: `?filter=media` is the playback-link
/// sniffer; the default returns compact rows for every request, plus an
/// `xhr` array of background API responses when `include_bodies=true`, and
/// each row's outbound request headers when `include_headers=true` (#97).
pub(crate) async fn session_network_handler(
    axum::extract::Path(id): axum::extract::Path<String>,
    axum::extract::Query(q): axum::extract::Query<SessionNetworkQuery>,
) -> Result<impl IntoResponse, AppError> {
    let text = session::send_command(&id, |reply| session::SessionCommand::Network {
        media_only: q.filter.as_deref() == Some("media"),
        include_bodies: q.include_bodies.unwrap_or(false),
        include_headers: q.include_headers.unwrap_or(false),
        url_contains: q.url_contains,
        body_max_chars: match q.body_max_chars {
            Some(0) | None => 4000,
            Some(n) => n.min(2 * 1024 * 1024),
        },
        reply,
    })
    .await
    .map_err(session_err)?;
    let val: serde_json::Value = serde_json::from_str(&text)
        .map_err(|e| AppError::Internal(format!("network parse error: {}", e)))?;
    Ok((StatusCode::OK, Json(val)))
}

#[derive(serde::Deserialize)]
pub(crate) struct NetWatchRequest {
    #[serde(default)]
    pub(crate) rules: serde_json::Value,
}

#[derive(serde::Deserialize)]
pub(crate) struct NetWatchHitsQuery {
    #[serde(default)]
    pub(crate) drain: bool,
}

/// Arm URL/status/body match rules on a session (`POST /session/:id/net-watch`).
pub(crate) async fn session_net_watch_handler(
    axum::extract::Path(id): axum::extract::Path<String>,
    Json(req): Json<NetWatchRequest>,
) -> Result<impl IntoResponse, AppError> {
    let val = session::send_command(&id, |reply| session::SessionCommand::SetNetWatch {
        rules: req.rules,
        reply,
    })
    .await
    .map_err(session_err)?;
    Ok((StatusCode::OK, Json(val)))
}

/// Peek or drain recorded net-watch hits (`GET /session/:id/net-watch/hits?drain=false`).
pub(crate) async fn session_net_watch_hits_handler(
    axum::extract::Path(id): axum::extract::Path<String>,
    axum::extract::Query(q): axum::extract::Query<NetWatchHitsQuery>,
) -> Result<impl IntoResponse, AppError> {
    let val = session::send_command(&id, |reply| session::SessionCommand::NetWatchHits {
        drain: q.drain,
        reply,
    })
    .await
    .map_err(session_err)?;
    Ok((StatusCode::OK, Json(val)))
}

/// Full HAR 1.2 export of the session's current-page traffic (retained
/// response bodies included) — opens in Chrome DevTools / har viewers.
pub(crate) async fn session_har_handler(
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Result<impl IntoResponse, AppError> {
    let text = session::send_command(&id, |reply| session::SessionCommand::Har { reply })
        .await
        .map_err(session_err)?;
    Ok((
        StatusCode::OK,
        [(
            axum::http::header::CONTENT_TYPE,
            axum::http::HeaderValue::from_static("application/json"),
        )],
        text,
    ))
}

/// One-call risk-control report: every anti-bot challenge the session's
/// traffic hit — walls navigated into (punish URLs) and walls swallowed by
/// 200-status MTop JSON bodies (`FAIL_SYS_USER_VALIDATE` / `RGV587` /
/// `x5secdata`). With hits, carries the account name (which identity got
/// walled) and the human-handoff instruction; the engine detects and
/// surfaces, it does not auto-bypass.
pub(crate) async fn session_challenges_handler(
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Result<impl IntoResponse, AppError> {
    let text = session::send_command(&id, |reply| session::SessionCommand::Challenges { reply })
        .await
        .map_err(session_err)?;
    let val: serde_json::Value = serde_json::from_str(&text)
        .map_err(|e| AppError::Internal(format!("challenges parse error: {}", e)))?;
    Ok((StatusCode::OK, Json(val)))
}

/// The decision-layer fact sheet (issue #73): one call classifies where
/// the session landed — `challenge` (risk control engaged, human
/// handoff), `captcha`, `login`, `empty`, `landed`, or `unknown` (a
/// non-2xx document lands here with its status in `facts`). Pure code
/// over signals the engine already holds; no screenshots, no page
/// evals, no model.
pub(crate) async fn session_verdict_handler(
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Result<impl IntoResponse, AppError> {
    let text = session::send_command(&id, |reply| session::SessionCommand::Verdict { reply })
        .await
        .map_err(session_err)?;
    let val: serde_json::Value = serde_json::from_str(&text)
        .map_err(|e| AppError::Internal(format!("verdict parse error: {}", e)))?;
    Ok((StatusCode::OK, Json(val)))
}

pub(crate) async fn session_click_handler(
    axum::extract::Path(id): axum::extract::Path<String>,
    Json(req): Json<SessionClickRequest>,
) -> Result<impl IntoResponse, AppError> {
    let index = resolve_element_index(req.index, req.element_ref.as_deref())?;
    let resp = session::send_command(&id, |reply| session::SessionCommand::Click { index, reply })
        .await
        .map_err(session_err)?;
    Ok((StatusCode::OK, Json(resp)))
}

#[derive(Deserialize)]
pub(crate) struct SessionClickXyRequest {
    x: f64,
    y: f64,
    #[serde(default)]
    button: Option<String>,
    #[serde(default)]
    click_count: Option<u32>,
    #[serde(default)]
    touch: Option<bool>,
}

/// Click at viewport coordinates via the real mouse chain (or touch tap when
/// `touch: true` or mobile viewport / touch emulation is active).
pub(crate) async fn session_click_xy_handler(
    axum::extract::Path(id): axum::extract::Path<String>,
    Json(req): Json<SessionClickXyRequest>,
) -> Result<impl IntoResponse, AppError> {
    if !req.x.is_finite() || !req.y.is_finite() {
        return Err(AppError::BadRequest(
            "click_xy coordinates must be finite numbers".into(),
        ));
    }
    let text = session::send_command(&id, |reply| session::SessionCommand::ClickXYTouch {
        x: req.x,
        y: req.y,
        button: req.button.unwrap_or_else(|| "left".to_string()),
        click_count: req.click_count.unwrap_or(1).clamp(1, 20),
        touch: req.touch,
        reply,
    })
    .await
    .map_err(session_err)?;
    let val: serde_json::Value = serde_json::from_str(&text)
        .map_err(|e| AppError::Internal(format!("click_xy parse error: {}", e)))?;
    Ok((StatusCode::OK, Json(val)))
}

#[derive(Deserialize)]
pub(crate) struct SessionXyBody {
    x: f64,
    y: f64,
}

#[derive(Deserialize)]
pub(crate) struct SessionDragPointBody {
    x: f64,
    y: f64,
    #[serde(default)]
    delay_ms: u64,
}

#[derive(Deserialize)]
pub(crate) struct SessionDragRequest {
    from: SessionXyBody,
    to: SessionXyBody,
    #[serde(default)]
    steps: Option<u32>,
    #[serde(default)]
    delay_ms: Option<u64>,
    /// Humanized trajectory (default true); false = exact linear interpolation
    #[serde(default)]
    humanize: Option<bool>,
    /// Optional real pointer waypoints recorded by `/live` human takeover.
    #[serde(default)]
    points: Option<Vec<SessionDragPointBody>>,
}

/// Drag the mouse from `from` to `to` through mousemove events — replays
/// recorded `points` verbatim when supplied (e.g. from `/live` human drag),
/// otherwise generates a humanized trajectory by default (`humanize:false`
/// keeps exact linear interpolation).
pub(crate) async fn session_drag_handler(
    axum::extract::Path(id): axum::extract::Path<String>,
    Json(req): Json<SessionDragRequest>,
) -> Result<impl IntoResponse, AppError> {
    if !req.from.x.is_finite()
        || !req.from.y.is_finite()
        || !req.to.x.is_finite()
        || !req.to.y.is_finite()
    {
        return Err(AppError::BadRequest(
            "drag coordinates must be finite numbers".into(),
        ));
    }
    let mut points = Vec::new();
    if let Some(raw_pts) = req.points {
        if raw_pts.len() > 1_000 {
            return Err(AppError::BadRequest(
                "drag points must not exceed 1000 waypoints".into(),
            ));
        }
        for p in &raw_pts {
            if !p.x.is_finite() || !p.y.is_finite() {
                return Err(AppError::BadRequest(
                    "drag waypoint coordinates must be finite numbers".into(),
                ));
            }
        }
        const MAX_REPLAY_PTS: usize = 300;
        if raw_pts.len() <= MAX_REPLAY_PTS {
            points.extend(raw_pts.into_iter().map(|p| session::DragWaypoint {
                x: p.x,
                y: p.y,
                delay_ms: p.delay_ms.min(2_000),
            }));
        } else {
            let last = raw_pts.len() - 1;
            let mut acc_delay = 0u64;
            let mut next_keep = 0usize;
            for (idx, p) in raw_pts.into_iter().enumerate() {
                acc_delay = acc_delay.saturating_add(p.delay_ms);
                let target_idx = (next_keep * last) / (MAX_REPLAY_PTS - 1);
                if idx >= target_idx || idx == last {
                    points.push(session::DragWaypoint {
                        x: p.x,
                        y: p.y,
                        delay_ms: acc_delay.min(2_000),
                    });
                    acc_delay = 0;
                    next_keep = (next_keep + 1).min(MAX_REPLAY_PTS - 1);
                }
            }
        }
    }
    let humanize = req.humanize.unwrap_or(true);
    let text = session::send_command(&id, |reply| session::SessionCommand::Drag {
        from_x: req.from.x,
        from_y: req.from.y,
        to_x: req.to.x,
        to_y: req.to.y,
        steps: req
            .steps
            .unwrap_or(if humanize { 24 } else { 10 })
            .clamp(1, 200),
        delay_ms: req
            .delay_ms
            .unwrap_or(if humanize { 18 } else { 30 })
            .min(1000),
        humanize,
        points,
        reply,
    })
    .await
    .map_err(session_err)?;
    let val: serde_json::Value = serde_json::from_str(&text)
        .map_err(|e| AppError::Internal(format!("drag parse error: {}", e)))?;
    Ok((StatusCode::OK, Json(val)))
}

pub(crate) async fn session_input_handler(
    axum::extract::Path(id): axum::extract::Path<String>,
    Json(req): Json<SessionInputRequest>,
) -> Result<impl IntoResponse, AppError> {
    let index = resolve_element_index(req.index, req.element_ref.as_deref())?;
    let filled = session::send_command(&id, |reply| session::SessionCommand::Input {
        index,
        text: req.text,
        full_events: req.events.as_deref() == Some("full"),
        reply,
    })
    .await
    .map_err(session_err)?;
    Ok((StatusCode::OK, Json(filled)))
}

/// Programmatic file selection: build File objects from base64 content and
/// assign them through the page's `input.files` (Playwright setInputFiles
/// semantics), then dispatch input+change so framework onChange handlers fire.
pub(crate) async fn session_set_files_handler(
    axum::extract::Path(id): axum::extract::Path<String>,
    Json(req): Json<SessionSetFilesRequest>,
) -> Result<impl IntoResponse, AppError> {
    if req.files.is_empty() {
        return Err(AppError::BadRequest(
            "files must not be empty — to clear a selection, send one 0-byte file or clear via eval".to_string(),
        ));
    }
    if req.files.len() > MAX_SET_FILES {
        return Err(AppError::BadRequest(format!(
            "too many files ({} > max {MAX_SET_FILES})",
            req.files.len()
        )));
    }
    let specs: Vec<serde_json::Value> = req
        .files
        .iter()
        .map(|f| {
            serde_json::json!({
                "name": f.name,
                "content_base64": f.content_base64,
                "mime_type": f.mime_type,
                "last_modified": f.last_modified,
            })
        })
        .collect();
    let result = session::send_command(&id, |reply| session::SessionCommand::SetFiles {
        selector: req.selector,
        files: specs,
        reply,
    })
    .await
    .map_err(session_err)?;
    Ok((StatusCode::OK, Json(result)))
}

pub(crate) async fn session_scroll_handler(
    axum::extract::Path(id): axum::extract::Path<String>,
    Json(req): Json<SessionScrollRequest>,
) -> Result<impl IntoResponse, AppError> {
    if [req.delta_x, req.delta_y, req.x, req.y]
        .into_iter()
        .flatten()
        .any(|v| !v.is_finite())
    {
        return Err(AppError::BadRequest(
            "scroll coordinates and deltas must be finite numbers".into(),
        ));
    }
    let has_delta = req.delta_x.is_some() || req.delta_y.is_some();
    let (dx, dy) = if has_delta {
        (
            req.delta_x.unwrap_or(0.0).clamp(-1e9, 1e9),
            req.delta_y.unwrap_or(0.0).clamp(-1e9, 1e9),
        )
    } else {
        let mag = (f64::from(req.amount) * 100.0).min(1e9);
        match req.direction {
            session::ScrollDirection::Up => (0.0, -mag),
            session::ScrollDirection::Down => (0.0, mag),
        }
    };
    let direction = if has_delta {
        if dy < 0.0 {
            session::ScrollDirection::Up
        } else {
            session::ScrollDirection::Down
        }
    } else {
        req.direction
    };
    let scrolled = session::send_command(&id, |reply| session::SessionCommand::ScrollTarget {
        dx,
        dy,
        x: req.x,
        y: req.y,
        selector: req.selector.clone(),
        direction,
        amount: req.amount,
        reply,
    })
    .await
    .map_err(session_err)?;
    Ok((
        StatusCode::OK,
        Json(serde_json::json!({ "scrolled": scrolled })),
    ))
}

pub(crate) async fn session_viewport_handler(
    axum::extract::Path(id): axum::extract::Path<String>,
    Json(req): Json<SessionViewportRequest>,
) -> Result<impl IntoResponse, AppError> {
    let viewport = session::send_command(&id, |reply| session::SessionCommand::Viewport {
        width: req.width.map(|w| w.clamp(1, 16384)),
        height: req.height.map(|h| h.clamp(1, 16384)),
        mobile: req.mobile,
        reply,
    })
    .await
    .map_err(session_err)?;
    Ok((
        StatusCode::OK,
        Json(serde_json::json!({ "viewport": viewport })),
    ))
}

/// Screenshot the session's current DOM state. The reply mirrors
/// POST /screenshot's shape (image_base64 PNG) so existing consumers work
/// against either; empty body is allowed (viewport-sized capture). Rides
/// send_screenshot: while a navigation holds the session's V8 thread
/// (#195), the default-shape poll is answered sender-side from the last
/// frame instead of queueing behind the load.
pub(crate) async fn session_screenshot_handler(
    axum::extract::Path(id): axum::extract::Path<String>,
    req: Option<Json<SessionScreenshotRequest>>,
) -> Result<impl IntoResponse, AppError> {
    let req = req.map(|Json(r)| r).unwrap_or_default();
    let dpr = req
        .dpr
        .filter(|d| d.is_finite() && *d > 0.0)
        .map(|d| d.clamp(1.0, 3.0));
    let shot = session::send_screenshot(
        &id,
        req.width.map(|w| w.clamp(1, 16384)),
        req.height.map(|h| h.clamp(1, 16384)),
        req.full_page,
        req.selector.as_deref(),
        req.selector_all,
        dpr,
    )
    .await
    .map_err(session_err)?;
    let body: serde_json::Value =
        serde_json::from_str(&shot).map_err(|_| AppError::Internal(shot.clone()))?;
    Ok((StatusCode::OK, Json(body)))
}

/// Classify an eval-body rejection into a structured AppError. The default
/// axum rejection for an over-limit body is a bare-text 413 ("Failed to
/// buffer the request body: length limit exceeded") — callers pushing
/// base64 payloads through eval need the code and the limit in a shape
/// they can branch on (0.4.1 taobao report, problem 1).
fn eval_body_rejection(body_text: String, limit_bytes: usize) -> AppError {
    if body_text.contains("length limit") {
        AppError::PayloadTooLarge(format!(
            "EVAL_BODY_TOO_LARGE: request body exceeded the {}-byte limit \
             (raise DITING_MAX_BODY_BYTES or move binary payloads off eval): {}",
            limit_bytes, body_text
        ))
    } else {
        AppError::BadRequest(format!("invalid JSON body: {}", body_text))
    }
}

pub(crate) async fn session_eval_handler(
    axum::extract::Path(id): axum::extract::Path<String>,
    payload: Result<Json<SessionEvalRequest>, axum::extract::rejection::JsonRejection>,
) -> Result<impl IntoResponse, AppError> {
    let Json(req) =
        payload.map_err(|rej| eval_body_rejection(rej.body_text(), max_body_bytes()))?;
    let result = session::send_command(&id, |reply| session::SessionCommand::Eval {
        script: req.script,
        timeout_ms: req.timeout_ms,
        reply,
    })
    .await
    .map_err(session_err)?;
    Ok((
        StatusCode::OK,
        Json(serde_json::json!({ "result": result })),
    ))
}

/// Live + dormant sessions with their current URL. Both live entries (from the
/// actor-published `NavFrameShared` live-URL cache) and dormant shells (from
/// their snapshot metadata) resolve directly without entering the V8 actor
/// channel — so busy tabs or shared-isolate siblings can never time out into
/// `url: null`, and polling `/sessions` never wakes backgrounded tabs.
pub(crate) async fn sessions_handler() -> Result<impl IntoResponse, AppError> {
    let entries = {
        let mut mgr = session::SESSIONS.lock().await;
        mgr.evict_expired();
        mgr.list()
    };
    let out: Vec<serde_json::Value> = entries
        .into_iter()
        .map(|e| {
            serde_json::json!({
                "session_id": e.session_id,
                "url": e.url,
                "idle_secs": e.idle_secs,
                "expires_in_secs": e.expires_in_secs,
                "keepalive": e.keepalive,
                "persistent": e.persistent,
                "dormant": e.dormant,
            })
        })
        .collect();
    Ok((
        StatusCode::OK,
        Json(serde_json::json!({
            "count": out.len(),
            "sessions": out,
        })),
    ))
}

/// Cookie read-back for one session (the Cookies command already existed;
/// only the route was missing). Values are the full Set-Cookie form so the output
/// round-trips with `POST /session/create`'s `cookies` field. `?meta=true`
/// switches to the metadata-only view (#102): names/scoping/flags/expiry
/// without a single value — the observability face for callers who must
/// not hold credentials.
#[derive(serde::Deserialize, Default)]
pub(crate) struct CookiesQuery {
    meta: Option<bool>,
}

pub(crate) async fn session_cookies_handler(
    axum::extract::Path(id): axum::extract::Path<String>,
    axum::extract::Query(query): axum::extract::Query<CookiesQuery>,
) -> Result<impl IntoResponse, AppError> {
    let text = if query.meta.unwrap_or(false) {
        session::send_command(&id, |reply| session::SessionCommand::CookieMeta { reply }).await
    } else {
        session::send_command(&id, |reply| session::SessionCommand::Cookies { reply }).await
    }
    .map_err(session_err)?;
    let val: serde_json::Value = serde_json::from_str(&text)
        .map_err(|e| AppError::Internal(format!("cookies parse error: {}", e)))?;
    Ok((StatusCode::OK, Json(val)))
}

/// The session's cookie mutation ring (#203): every observed Set-Cookie
/// write, replacement and expiry-delete — source-tagged (http response /
/// js document.cookie / import seeding), with the URL the write rode on
/// and full metadata. Values never enter the rows; this is the desensitized
/// capture path for "which response deleted the session cookie".
pub(crate) async fn session_cookie_trace_handler(
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Result<impl IntoResponse, AppError> {
    let text = session::send_command(&id, |reply| session::SessionCommand::CookieTrace { reply })
        .await
        .map_err(session_err)?;
    let val: serde_json::Value = serde_json::from_str(&text)
        .map_err(|e| AppError::Internal(format!("cookie_trace parse error: {}", e)))?;
    Ok((StatusCode::OK, Json(val)))
}

/// Wait for a selector/predicate with the page's event loop driven between
/// polls. Errors (timeout) surface as 500 with the message, matching the
/// other session error paths.
pub(crate) async fn session_wait_handler(
    axum::extract::Path(id): axum::extract::Path<String>,
    Json(req): Json<SessionWaitRequest>,
) -> Result<impl IntoResponse, AppError> {
    let out = session::wait_cooperative(
        &id,
        req.selector.clone(),
        req.predicate.clone(),
        req.timeout_ms,
    )
    .await
    .map_err(session_err)?;
    let body: serde_json::Value =
        serde_json::from_str(&out).map_err(|_| AppError::Internal(out.clone()))?;
    Ok((StatusCode::OK, Json(body)))
}

pub(crate) async fn session_close_handler(
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Result<impl IntoResponse, AppError> {
    // Wait for the session thread's ack so `ok` is truthful - a runaway eval
    // can pin the thread inside V8 for up to its watchdog budget. The wait
    // itself stays outside the global session lock: one page in that state
    // must not freeze every other session's commands and target creation.
    let closed = session::close_session_and_wait(&id).await;
    Ok((StatusCode::OK, Json(serde_json::json!({ "ok": closed }))))
}

#[cfg(test)]
mod tests {
    use super::*;

    // 0.4.1 taobao report problem 1: an over-limit body must classify as a
    // structured 413 carrying the code and the limit in force, not axum's
    // bare-text page. The length-limit text below is axum 0.7's verbatim
    // rejection body — pinned so an upstream wording change fails loudly here
    // instead of silently downgrading 413s to 400s.
    #[test]
    fn eval_body_rejection_classifies_length_limit_as_payload_too_large() {
        match eval_body_rejection(
            "Failed to buffer the request body: length limit exceeded".into(),
            67_108_864,
        ) {
            AppError::PayloadTooLarge(msg) => {
                assert!(msg.contains("EVAL_BODY_TOO_LARGE"), "got: {msg}");
                assert!(msg.contains("67108864"), "message names the limit: {msg}");
            }
            _ => panic!("expected PayloadTooLarge"),
        }
        // Any other rejection stays a malformed-JSON 400.
        match eval_body_rejection("expected value at line 1 column 1".into(), 67_108_864) {
            AppError::BadRequest(msg) => assert!(msg.contains("invalid JSON body"), "got: {msg}"),
            _ => panic!("expected BadRequest"),
        }
    }

    #[test]
    fn session_navigate_request_accepts_optional_wait_until() {
        let default_req: SessionNavigateRequest =
            serde_json::from_str(r#"{"url":"https://example.com"}"#).unwrap();
        assert_eq!(default_req.url, "https://example.com");
        assert_eq!(default_req.wait_until, None);

        let dcl_req: SessionNavigateRequest = serde_json::from_str(
            r#"{"url":"https://example.com","wait_until":"domcontentloaded"}"#,
        )
        .unwrap();
        assert_eq!(
            dcl_req.wait_until,
            Some(crate::server::FetchWaitUntil::DomContentLoaded)
        );

        let idle_req: SessionNavigateRequest =
            serde_json::from_str(r#"{"url":"https://example.com","wait_until":"networkidle"}"#)
                .unwrap();
        assert_eq!(
            idle_req.wait_until,
            Some(crate::server::FetchWaitUntil::NetworkIdle)
        );
    }

    #[test]
    fn session_scroll_request_deserializes_delta_and_legacy_forms() {
        let delta_req: SessionScrollRequest = serde_json::from_str(r#"{"delta_y": 200}"#).unwrap();
        assert_eq!(delta_req.delta_y, Some(200.0));
        assert_eq!(delta_req.delta_x, None);
        assert_eq!(delta_req.x, None);
        assert_eq!(delta_req.y, None);
        assert_eq!(delta_req.selector, None);

        let legacy_req: SessionScrollRequest =
            serde_json::from_str(r#"{"direction": "down", "amount": 3}"#).unwrap();
        assert!(matches!(
            legacy_req.direction,
            session::ScrollDirection::Down
        ));
        assert_eq!(legacy_req.amount, 3);
        assert_eq!(legacy_req.delta_y, None);

        let targeted_req: SessionScrollRequest = serde_json::from_str(
            r##"{"delta_x": 20, "delta_y": 150, "x": 100, "y": 200, "selector": "#scroller"}"##,
        )
        .unwrap();
        assert_eq!(targeted_req.delta_x, Some(20.0));
        assert_eq!(targeted_req.delta_y, Some(150.0));
        assert_eq!(targeted_req.x, Some(100.0));
        assert_eq!(targeted_req.y, Some(200.0));
        assert_eq!(targeted_req.selector.as_deref(), Some("#scroller"));
    }

    #[test]
    fn session_click_xy_request_deserializes_optional_touch() {
        let def_req: SessionClickXyRequest = serde_json::from_str(r#"{"x": 40, "y": 80}"#).unwrap();
        assert_eq!(def_req.touch, None);

        let touch_req: SessionClickXyRequest =
            serde_json::from_str(r#"{"x": 40, "y": 80, "touch": true}"#).unwrap();
        assert_eq!(touch_req.touch, Some(true));

        let mouse_req: SessionClickXyRequest =
            serde_json::from_str(r#"{"x": 40, "y": 80, "touch": false}"#).unwrap();
        assert_eq!(mouse_req.touch, Some(false));
    }
}
