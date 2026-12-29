//! Native W3C WebDriver Classic HTTP face on the same port as CDP.
//!
//! Lets Selenium (`webdriver.Remote(command_executor="http://127.0.0.1:<port>")`)
//! drive Diting directly without an external ChromeDriver binary.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use axum::body::Bytes;
use axum::extract::{FromRequest, Path, Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde_json::{Value, json};
use tokio::sync::Mutex;

use crate::session::{PageOp, SESSIONS, SessionCommand, close_session_and_wait, send_command};

/// Content-Type-agnostic JSON body extractor for W3C WebDriver Classic.
///
/// Per W3C WebDriver §6.1 (and WPT `tools/webdriver/webdriver/transport.py`),
/// clients frequently omit `Content-Type: application/json` on POST requests.
/// Rejecting those with Axum's default 415 `text/plain` breaks standard clients.
pub(super) struct WdJson(pub Value);

impl<S: Send + Sync> FromRequest<S> for WdJson {
    type Rejection = Response;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        let bytes = Bytes::from_request(req, state).await.map_err(|e| {
            wd_err(
                StatusCode::BAD_REQUEST,
                "invalid argument",
                &format!("failed to read request body: {e}"),
            )
        })?;
        if bytes.iter().all(u8::is_ascii_whitespace) {
            return Ok(Self(json!({})));
        }
        serde_json::from_slice::<Value>(&bytes)
            .map(Self)
            .map_err(|e| {
                wd_err(
                    StatusCode::BAD_REQUEST,
                    "invalid argument",
                    &format!("invalid JSON body: {e}"),
                )
            })
    }
}

const MAX_WD_SESSIONS: usize = 64;
const MAX_WD_WINDOWS: usize = 64;
/// Global cap on WebDriver backing tabs across all sessions — strictly below
/// `DITING_MAX_SESSIONS` (default 64) so WebDriver window bursts cannot thrash
/// global LRU eviction and kill unrelated REST/CDP sessions.
const MAX_WD_TOTAL_WINDOWS: usize = 48;
/// Idle TTL for abandoned WebDriver sessions so unclosed sessions cannot pin
/// `WdHub` slots forever.
const WD_SESSION_IDLE_TTL: Duration = Duration::from_secs(1800);
/// Caps on `element_value` (`sendKeys`) payloads to prevent multi-MB V8 loops.
const MAX_WD_SEND_KEYS_BYTES: usize = 64 * 1024;
const MAX_WD_SEND_KEYS_CHARS: usize = 16_384;
const WD_INTERACTION_TIMEOUT_MS: u64 = 15_000;

struct WdSession {
    windows: HashMap<String, String>,
    order: Vec<String>,
    active: String,
    timeouts: (u64, u64, u64),
}

#[derive(Default)]
pub(crate) struct WdHubState {
    contexts: crate::context_registry::BrowserContextRegistry,
    sessions: HashMap<String, WdSession>,
    in_flight_sessions: Arc<AtomicUsize>,
    in_flight_windows: Arc<AtomicUsize>,
    bidi: Option<crate::bidi::BidiHub>,
}

/// RAII quota reservation for concurrent WebDriver session / window creations.
struct WdQuotaGuard {
    sessions: Option<Arc<AtomicUsize>>,
    windows: Arc<AtomicUsize>,
}

impl Drop for WdQuotaGuard {
    fn drop(&mut self) {
        if let Some(ref s) = self.sessions {
            s.fetch_sub(1, Ordering::AcqRel);
        }
        self.windows.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Cancellation-safe engine-session guard: if the HTTP handler future is
/// dropped (client disconnect) before the engine tab is committed into
/// `WdHubState`, spawn cleanup so no V8 thread leaks.
struct WdEngineCancelGuard(Option<String>);

impl WdEngineCancelGuard {
    fn disarm(&mut self) -> Option<String> {
        self.0.take()
    }
}

impl Drop for WdEngineCancelGuard {
    fn drop(&mut self) {
        if let Some(eng) = self.0.take() {
            tokio::spawn(async move {
                close_session_and_wait(&eng).await;
            });
        }
    }
}

type WdHub = Arc<Mutex<WdHubState>>;
pub(crate) type WdHubWeak = std::sync::Weak<Mutex<WdHubState>>;

/// Mirror a BiDi-created top-level context (tab, window, or popup) into the
/// linked Classic WebDriver session so `GET /session/:sid/window/handles` and
/// WPT `_restore_windows` cleanup see and close it. Never steals `s.active`
/// unless the active handle is missing.
pub(crate) async fn bidi_sync_add_window(
    wd: &WdHubWeak,
    sid: &str,
    handle: String,
    engine: String,
) {
    let Some(hub) = wd.upgrade() else {
        return;
    };
    let mut guard = hub.lock().await;
    if let Some(sess) = guard.sessions.get_mut(sid) {
        sess.windows.insert(handle.clone(), engine);
        if !sess.order.iter().any(|h| h == &handle) {
            sess.order.push(handle.clone());
        }
        if sess.active.is_empty() || !sess.windows.contains_key(&sess.active) {
            sess.active = handle;
        }
    }
}

/// Remove a BiDi-closed top-level context from the linked Classic WebDriver
/// session so Classic window handles stay in sync without closing the session.
pub(crate) async fn bidi_sync_remove_window(wd: &WdHubWeak, sid: &str, handle: &str) {
    let Some(hub) = wd.upgrade() else {
        return;
    };
    let mut guard = hub.lock().await;
    if let Some(sess) = guard.sessions.get_mut(sid) {
        sess.windows.remove(handle);
        sess.order.retain(|h| h != handle);
        if sess.active == handle {
            sess.active = sess.order.first().cloned().unwrap_or_default();
        }
    }
}

fn total_wd_windows(hub: &WdHubState) -> usize {
    hub.sessions.values().map(|s| s.windows.len()).sum()
}

/// Reap abandoned (idle > `WD_SESSION_IDLE_TTL`) or dead (backing engine tab
/// evicted from `SESSIONS`) WebDriver sessions and close any orphan tabs.
async fn reap_stale_wd_sessions(hub: &WdHub) {
    let (stale_engines, disposed_ctxs, dead_sids, bidi_hub): (
        Vec<String>,
        Vec<crate::context_registry::IsolatedContext>,
        Vec<String>,
        Option<crate::bidi::BidiHub>,
    ) = {
        let mgr = SESSIONS.lock().await;
        let mut guard = hub.lock().await;
        let now = Instant::now();
        let mut to_close = Vec::new();
        let mut dead_sids = Vec::new();
        let WdHubState {
            contexts, sessions, ..
        } = &mut *guard;
        for (sid, sess) in sessions.iter_mut() {
            let idle_expired = contexts
                .get(sid)
                .is_none_or(|c| now.duration_since(c.last_active) > WD_SESSION_IDLE_TTL);
            if idle_expired {
                dead_sids.push(sid.clone());
                continue;
            }
            let dead_handles: Vec<String> = sess
                .windows
                .iter()
                .filter(|(_, eng)| !mgr.has_live_session(eng))
                .map(|(h, _)| h.clone())
                .collect();
            for h in dead_handles {
                sess.windows.remove(&h);
                sess.order.retain(|x| x != &h);
            }
            if sess.windows.is_empty() {
                dead_sids.push(sid.clone());
            } else if !sess.windows.contains_key(&sess.active) {
                sess.active = sess.order.first().cloned().unwrap_or_default();
            }
        }
        let mut removed_ctxs = Vec::new();
        for sid in &dead_sids {
            if let Some(sess) = guard.sessions.remove(sid) {
                to_close.extend(sess.windows.into_values());
            }
            if let Some(ctx) = guard.contexts.remove_non_default(sid) {
                removed_ctxs.push(ctx);
            }
        }
        let bidi_hub = guard.bidi.clone();
        (to_close, removed_ctxs, dead_sids, bidi_hub)
    };
    if let Some(ref bidi) = bidi_hub {
        for sid in &dead_sids {
            crate::bidi::hub::detach_classic_session(bidi, sid).await;
        }
    }
    for eng in stale_engines {
        close_session_and_wait(&eng).await;
    }
    for ctx in disposed_ctxs {
        ctx.clear_storage();
    }
}

fn wd_nav_url_allowed(raw: &str) -> bool {
    crate::server::validate_nav_url(raw, false).is_ok()
}

#[cfg(test)]
pub(crate) fn routes() -> Router {
    routes_inner(None)
}

pub(crate) fn routes_with_bidi(bidi: crate::bidi::BidiHub) -> Router {
    routes_inner(Some(bidi))
}

fn routes_inner(bidi: Option<crate::bidi::BidiHub>) -> Router {
    let hub: WdHub = Arc::new(Mutex::new(WdHubState {
        bidi: bidi.clone(),
        ..Default::default()
    }));
    let base = Router::new()
        .route(
            "/session/{sid}/timeouts",
            get(get_timeouts).post(set_timeouts),
        )
        .route("/session/{sid}/url", get(get_url).post(set_url))
        .route("/session/{sid}/title", get(get_title))
        .route("/session/{sid}/source", get(get_source))
        .route("/session/{sid}/refresh", post(refresh))
        .route("/session/{sid}/back", post(go_back))
        .route("/session/{sid}/forward", post(go_forward))
        .route(
            "/session/{sid}/window",
            get(get_window).post(switch_window).delete(close_window),
        )
        .route("/session/{sid}/window/new", post(new_window))
        .route("/session/{sid}/window/handles", get(get_window_handles))
        .route("/session/{sid}/execute/sync", post(execute_sync))
        .route("/session/{sid}/execute/async", post(execute_async))
        .route("/session/{sid}/element", post(find_element))
        .route("/session/{sid}/elements", post(find_elements))
        .route(
            "/session/{sid}/element/{eid}/element",
            post(find_element_from),
        )
        .route(
            "/session/{sid}/element/{eid}/elements",
            post(find_elements_from),
        )
        .route("/session/{sid}/element/{eid}/click", post(element_click))
        .route("/session/{sid}/element/{eid}/clear", post(element_clear))
        .route("/session/{sid}/element/{eid}/value", post(element_value))
        .route("/session/{sid}/element/{eid}/text", get(element_text))
        .route("/session/{sid}/element/{eid}/name", get(element_name))
        .route(
            "/session/{sid}/element/{eid}/attribute/{name}",
            get(element_attribute),
        )
        .route(
            "/session/{sid}/element/{eid}/property/{name}",
            get(element_property),
        )
        .route(
            "/session/{sid}/element/{eid}/selected",
            get(element_selected),
        )
        .route("/session/{sid}/element/{eid}/enabled", get(element_enabled))
        .route(
            "/session/{sid}/element/{eid}/displayed",
            get(element_displayed),
        )
        .route("/session/{sid}/element/{eid}/rect", get(element_rect))
        .route(
            "/session/{sid}/cookie",
            get(get_cookies).post(add_cookie).delete(delete_all_cookies),
        )
        .route("/session/{sid}/cookie/{name}", delete(delete_cookie))
        .route("/session/{sid}/alert/dismiss", post(no_such_alert))
        .route("/session/{sid}/alert/accept", post(no_such_alert))
        .route(
            "/session/{sid}/alert/text",
            get(no_such_alert).post(no_such_alert),
        );
    if let Some(bidi_hub) = bidi {
        base.route(
            "/session",
            post(new_session).get(crate::bidi::ws_standalone),
        )
        .route(
            "/session/{sid}",
            delete(delete_session).get(crate::bidi::ws_session),
        )
        .with_state(hub)
        .layer(axum::Extension(bidi_hub))
    } else {
        base.route("/session", post(new_session))
            .route("/session/{sid}", delete(delete_session))
            .with_state(hub)
    }
}

fn wd_ok(value: Value) -> Response {
    (StatusCode::OK, Json(json!({ "value": value }))).into_response()
}

fn wd_err(status: StatusCode, error: &str, message: &str) -> Response {
    (
        status,
        Json(json!({
            "value": {
                "error": error,
                "message": message,
                "stacktrace": ""
            }
        })),
    )
        .into_response()
}

async fn create_engine_tab(
    cookie_jar: Arc<diting::diting_net::CookieJar>,
    http_cache: Arc<diting::diting_net::HttpCache>,
    origin_ctx: diting::SharedOriginContext,
    storage_partition: String,
) -> Result<String, String> {
    let engine = {
        let mut mgr = SESSIONS.lock().await;
        mgr.evict_expired();
        mgr.create_with_context(
            Some("about:blank"),
            Some(cookie_jar),
            Some(http_cache),
            Some(origin_ctx),
            Some(storage_partition),
            None,
            None,
        )
    };
    if let Err(err) =
        send_command(&engine, |reply| SessionCommand::InitialNavigation { reply }).await
    {
        close_session_and_wait(&engine).await;
        return Err(format!("{err:?}"));
    }
    // Subscribe so the session actor's idle pump and post-eval hooks adopt
    // same-document pushState entries and drain click-triggered form submits.
    let (sink, mut events) = tokio::sync::mpsc::channel(2048);
    if send_command(&engine, |reply| SessionCommand::Subscribe { sink, reply })
        .await
        .is_ok()
    {
        tokio::spawn(async move { while events.recv().await.is_some() {} });
    }
    Ok(engine)
}

#[allow(clippy::result_large_err)] // axum::Response returned directly on handler error paths
async fn active_engine(hub: &WdHub, sid: &str) -> Result<String, Response> {
    let mut guard = hub.lock().await;
    guard.contexts.touch(sid);
    let sess = guard.sessions.get(sid).ok_or_else(|| {
        wd_err(
            StatusCode::NOT_FOUND,
            "invalid session id",
            "session not found",
        )
    })?;
    sess.windows.get(&sess.active).cloned().ok_or_else(|| {
        wd_err(
            StatusCode::NOT_FOUND,
            "no such window",
            "active window closed",
        )
    })
}

#[allow(clippy::result_large_err)] // axum::Response returned directly on handler error paths
async fn active_engine_and_timeouts(
    hub: &WdHub,
    sid: &str,
) -> Result<(String, (u64, u64, u64)), Response> {
    let mut guard = hub.lock().await;
    guard.contexts.touch(sid);
    let sess = guard.sessions.get(sid).ok_or_else(|| {
        wd_err(
            StatusCode::NOT_FOUND,
            "invalid session id",
            "session not found",
        )
    })?;
    let engine = sess.windows.get(&sess.active).cloned().ok_or_else(|| {
        wd_err(
            StatusCode::NOT_FOUND,
            "no such window",
            "active window closed",
        )
    })?;
    Ok((engine, sess.timeouts))
}

#[allow(clippy::result_large_err)] // axum::Response returned directly on handler error paths
async fn active_engine_and_script_timeout(
    hub: &WdHub,
    sid: &str,
) -> Result<(String, u64), Response> {
    let (engine, timeouts) = active_engine_and_timeouts(hub, sid).await?;
    Ok((engine, timeouts.0.clamp(1, 300_000)))
}

#[allow(clippy::result_large_err)] // axum::Response returned directly on handler error paths
async fn eval_val_with_timeout_mode(
    engine: &str,
    script: String,
    timeout_ms: Option<u64>,
    privileged: bool,
) -> Result<Value, Response> {
    let (outcome, _, _, _) = send_command(engine, |reply| {
        if privileged {
            SessionCommand::EvalRemotePrivileged {
                script,
                await_promise: false,
                return_by_value: true,
                timeout_ms,
                reply,
            }
        } else {
            SessionCommand::EvalRemote {
                script,
                await_promise: false,
                return_by_value: true,
                timeout_ms,
                reply,
            }
        }
    })
    .await
    .map_err(|e| {
        wd_err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "unknown error",
            &format!("{e:?}"),
        )
    })?;
    if let Some(ex) = outcome.exception {
        return Err(wd_err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "javascript error",
            ex.text(),
        ));
    }
    Ok(outcome.info.value.unwrap_or(Value::Null))
}

#[allow(clippy::result_large_err)] // axum::Response returned directly on handler error paths
async fn eval_val_priv_with_timeout(
    engine: &str,
    script: String,
    timeout_ms: Option<u64>,
) -> Result<Value, Response> {
    eval_val_with_timeout_mode(engine, script, timeout_ms, true).await
}

#[allow(clippy::result_large_err)] // axum::Response returned directly on handler error paths
async fn eval_val(engine: &str, script: String) -> Result<Value, Response> {
    eval_val_with_timeout_mode(engine, script, None, false).await
}

async fn active_handle_and_bidi(
    hub: &WdHub,
    sid: &str,
) -> (Option<String>, Option<crate::bidi::BidiHub>) {
    let guard = hub.lock().await;
    let handle = guard.sessions.get(sid).map(|s| s.active.clone());
    (handle, guard.bidi.clone())
}

async fn new_session(
    State(hub): State<WdHub>,
    headers: HeaderMap,
    WdJson(body): WdJson,
) -> Response {
    reap_stale_wd_sessions(&hub).await;
    let ws_requested = crate::bidi::hub::parse_web_socket_url_requested(&body);
    let accept_insecure = crate::bidi::hub::parse_accept_insecure_certs(&body);
    let unhandled_prompt = crate::bidi::hub::parse_unhandled_prompt_behavior(&body);
    let sid = uuid::Uuid::new_v4().simple().to_string();
    let _quota_guard = {
        let guard = hub.lock().await;
        let cur_sessions = guard
            .sessions
            .len()
            .saturating_add(guard.in_flight_sessions.load(Ordering::Acquire));
        let cur_windows = total_wd_windows(&guard)
            .saturating_add(guard.in_flight_windows.load(Ordering::Acquire));
        if cur_sessions >= MAX_WD_SESSIONS || cur_windows >= MAX_WD_TOTAL_WINDOWS {
            return wd_err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "session not created",
                "maximum WebDriver sessions reached",
            );
        }
        guard.in_flight_sessions.fetch_add(1, Ordering::AcqRel);
        guard.in_flight_windows.fetch_add(1, Ordering::AcqRel);
        WdQuotaGuard {
            sessions: Some(Arc::clone(&guard.in_flight_sessions)),
            windows: Arc::clone(&guard.in_flight_windows),
        }
    };
    // Build the isolated context locally without registering it yet so an
    // HTTP client disconnect during `create_engine_tab` leaves zero orphaned
    // entry in `hub.contexts`.
    let pending_ctx = crate::context_registry::BrowserContextRegistry::new_isolated(
        sid.clone(),
        None,
        None,
        format!("wd:{sid}"),
        vec![format!("wd:{sid}::")],
    );
    let engine = match create_engine_tab(
        pending_ctx.cookie_jar.clone(),
        pending_ctx.http_cache.clone(),
        pending_ctx.origin_ctx.clone(),
        pending_ctx.storage_partition.clone(),
    )
    .await
    {
        Ok(e) => e,
        Err(msg) => {
            pending_ctx.clear_storage();
            return wd_err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "session not created",
                &msg,
            );
        }
    };
    let mut engine_guard = WdEngineCancelGuard(Some(engine));
    if accept_insecure && let Some(eng) = engine_guard.0.as_deref() {
        let _ = send_command(eng, |reply| SessionCommand::Page {
            op: PageOp::IgnoreCertErrors { ignore: true },
            reply,
        })
        .await;
    }
    let handle = uuid::Uuid::new_v4().simple().to_string();
    let (bidi_attach, committed_engine_for_bidi, ctx_for_bidi) = {
        let mut guard = hub.lock().await;
        if guard.sessions.len() >= MAX_WD_SESSIONS
            || total_wd_windows(&guard) >= MAX_WD_TOTAL_WINDOWS
        {
            drop(guard);
            if let Some(eng) = engine_guard.disarm() {
                close_session_and_wait(&eng).await;
            }
            pending_ctx.clear_storage();
            return wd_err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "session not created",
                "maximum WebDriver sessions reached",
            );
        }
        let committed_engine = engine_guard.disarm().expect("engine present");
        let eng_clone = committed_engine.clone();
        let ctx_clone = ws_requested.then(|| pending_ctx.clone());
        let bidi_hub = guard.bidi.clone();
        let mut windows = HashMap::new();
        windows.insert(handle.clone(), committed_engine);
        guard.contexts.insert(pending_ctx);
        guard.sessions.insert(
            sid.clone(),
            WdSession {
                windows,
                order: vec![handle.clone()],
                active: handle.clone(),
                timeouts: (30_000, 300_000, 0),
            },
        );
        (bidi_hub, eng_clone, ctx_clone)
    };
    let mut ws_url: Option<String> = None;
    if ws_requested && let (Some(bidi_hub), Some(iso_ctx)) = (bidi_attach, ctx_for_bidi) {
        crate::bidi::hub::attach_classic_session(
            &bidi_hub,
            sid.clone(),
            handle,
            committed_engine_for_bidi,
            iso_ctx,
            accept_insecure,
            unhandled_prompt.clone(),
            Some(Arc::downgrade(&hub)),
        )
        .await;
        ws_url = Some(format!(
            "ws://{}/session/{sid}",
            crate::bidi::hub::host_of(&headers)
        ));
    }
    // Match `/json/version["Browser"]` (`cdp::product()`) while keeping
    // `browserName: "diting"`, as required by native WebDriver identity checks.
    let version = crate::cdp::product();
    let platform = if cfg!(target_os = "macos") {
        "mac"
    } else if cfg!(windows) {
        "windows"
    } else {
        "linux"
    };
    let mut caps = json!({
        "browserName": "diting",
        "browserVersion": version,
        "platformName": platform,
        "acceptInsecureCerts": accept_insecure,
        "pageLoadStrategy": "normal",
        "timeouts": { "script": 30000, "pageLoad": 300000, "implicit": 0 },
        "unhandledPromptBehavior": unhandled_prompt
    });
    if let Some(url) = ws_url {
        caps["webSocketUrl"] = json!(url);
    }
    wd_ok(json!({
        "sessionId": sid,
        "capabilities": caps
    }))
}

async fn delete_session(State(hub): State<WdHub>, Path(sid): Path<String>) -> Response {
    let (removed, disposed_ctx, bidi_hub) = {
        let mut guard = hub.lock().await;
        (
            guard.sessions.remove(&sid),
            guard.contexts.remove_non_default(&sid),
            guard.bidi.clone(),
        )
    };
    if let Some(ref bidi) = bidi_hub {
        crate::bidi::hub::detach_classic_session(bidi, &sid).await;
    }
    if let Some(sess) = removed {
        for (_, engine) in sess.windows {
            close_session_and_wait(&engine).await;
        }
        if let Some(ctx) = disposed_ctx {
            ctx.clear_storage();
        }
        return wd_ok(Value::Null);
    }
    if let Some(ctx) = disposed_ctx {
        ctx.clear_storage();
    }
    // If `sid` belongs to the native REST session table (`POST /session/create`),
    // tear it down identically to `POST /session/{id}/close` (including dropping
    // any persistent snapshot) rather than silently returning a no-op 200.
    if close_session_and_wait(&sid).await {
        return (
            StatusCode::OK,
            Json(json!({ "ok": true, "value": Value::Null })),
        )
            .into_response();
    }
    wd_ok(Value::Null)
}

async fn get_timeouts(State(hub): State<WdHub>, Path(sid): Path<String>) -> Response {
    let guard = hub.lock().await;
    let Some(s) = guard.sessions.get(&sid) else {
        return wd_err(
            StatusCode::NOT_FOUND,
            "invalid session id",
            "session not found",
        );
    };
    wd_ok(json!({ "script": s.timeouts.0, "pageLoad": s.timeouts.1, "implicit": s.timeouts.2 }))
}

async fn set_timeouts(
    State(hub): State<WdHub>,
    Path(sid): Path<String>,
    WdJson(body): WdJson,
) -> Response {
    let mut guard = hub.lock().await;
    let Some(s) = guard.sessions.get_mut(&sid) else {
        return wd_err(
            StatusCode::NOT_FOUND,
            "invalid session id",
            "session not found",
        );
    };
    if let Some(v) = body.get("script").and_then(Value::as_u64) {
        s.timeouts.0 = v;
    }
    if let Some(v) = body.get("pageLoad").and_then(Value::as_u64) {
        s.timeouts.1 = v;
    }
    if let Some(v) = body.get("implicit").and_then(Value::as_u64) {
        s.timeouts.2 = v;
    }
    wd_ok(Value::Null)
}

async fn get_url(State(hub): State<WdHub>, Path(sid): Path<String>) -> Response {
    let engine = match active_engine(&hub, &sid).await {
        Ok(e) => e,
        Err(r) => return r,
    };
    match eval_val(&engine, "location.href".into()).await {
        Ok(v) => wd_ok(v),
        Err(r) => r,
    }
}

async fn set_url(
    State(hub): State<WdHub>,
    Path(sid): Path<String>,
    WdJson(body): WdJson,
) -> Response {
    let (engine, timeouts) = match active_engine_and_timeouts(&hub, &sid).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    let Some(url) = body.get("url").and_then(Value::as_str) else {
        return wd_err(StatusCode::BAD_REQUEST, "invalid argument", "missing url");
    };
    if !wd_nav_url_allowed(url) {
        return wd_err(
            StatusCode::BAD_REQUEST,
            "invalid argument",
            "unsupported URL scheme for WebDriver navigation",
        );
    }
    let page_load_ms = timeouts.1.clamp(1, 600_000);
    let nav_fut = send_command(&engine, |reply| SessionCommand::Navigate {
        url: url.to_string(),
        wait_until: None,
        reply,
    });
    match tokio::time::timeout(Duration::from_millis(page_load_ms), nav_fut).await {
        Ok(Ok(nav)) => {
            if let (Some(handle), Some(bidi)) = active_handle_and_bidi(&hub, &sid).await {
                let landed = if nav.url.is_empty() {
                    url
                } else {
                    nav.url.as_str()
                };
                crate::bidi::hub::emit_classic_nav_event(&bidi, &sid, &handle, landed).await;
            }
            wd_ok(Value::Null)
        }
        Ok(Err(e)) => wd_err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "unknown error",
            &format!("{e:?}"),
        ),
        Err(_) => wd_err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "timeout",
            &format!("pageLoad timeout after {page_load_ms}ms"),
        ),
    }
}

async fn get_title(State(hub): State<WdHub>, Path(sid): Path<String>) -> Response {
    let engine = match active_engine(&hub, &sid).await {
        Ok(e) => e,
        Err(r) => return r,
    };
    match eval_val(&engine, "document.title || ''".into()).await {
        Ok(v) => wd_ok(v),
        Err(r) => r,
    }
}

async fn get_source(State(hub): State<WdHub>, Path(sid): Path<String>) -> Response {
    let engine = match active_engine(&hub, &sid).await {
        Ok(e) => e,
        Err(r) => return r,
    };
    match eval_val(
        &engine,
        "document.documentElement ? document.documentElement.outerHTML : ''".into(),
    )
    .await
    {
        Ok(v) => wd_ok(v),
        Err(r) => r,
    }
}

async fn refresh(State(hub): State<WdHub>, Path(sid): Path<String>) -> Response {
    let engine = match active_engine(&hub, &sid).await {
        Ok(e) => e,
        Err(r) => return r,
    };
    let cur = match eval_val(&engine, "location.href".into()).await {
        Ok(v) => v.as_str().unwrap_or("about:blank").to_string(),
        Err(r) => return r,
    };
    let res = send_command(&engine, |reply| SessionCommand::Navigate {
        url: cur.clone(),
        wait_until: None,
        reply,
    })
    .await;
    match res {
        Ok(nav) => {
            if let (Some(handle), Some(bidi)) = active_handle_and_bidi(&hub, &sid).await {
                let landed = if nav.url.is_empty() {
                    cur.as_str()
                } else {
                    nav.url.as_str()
                };
                crate::bidi::hub::emit_classic_nav_event(&bidi, &sid, &handle, landed).await;
            }
            wd_ok(Value::Null)
        }
        Err(e) => wd_err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "unknown error",
            &format!("{e:?}"),
        ),
    }
}

async fn step_history(hub: &WdHub, sid: &str, delta: isize) -> Response {
    let engine = match active_engine(hub, sid).await {
        Ok(e) => e,
        Err(r) => return r,
    };
    let (entries, cur) =
        match send_command(&engine, |reply| SessionCommand::NavigationHistory { reply }).await {
            Ok(h) => h,
            Err(e) => {
                return wd_err(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "unknown error",
                    &format!("{e:?}"),
                );
            }
        };
    let target = cur as isize + delta;
    if target < 0 || (target as usize) >= entries.len() {
        return wd_ok(Value::Null);
    }
    let res = send_command(&engine, |reply| SessionCommand::NavigateHistoryCdp {
        index: target as usize,
        reply,
    })
    .await;
    match res {
        Ok(_) => wd_ok(Value::Null),
        Err(e) => wd_err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "unknown error",
            &format!("{e:?}"),
        ),
    }
}

async fn go_back(State(hub): State<WdHub>, Path(sid): Path<String>) -> Response {
    step_history(&hub, &sid, -1).await
}

async fn go_forward(State(hub): State<WdHub>, Path(sid): Path<String>) -> Response {
    step_history(&hub, &sid, 1).await
}

async fn get_window(State(hub): State<WdHub>, Path(sid): Path<String>) -> Response {
    let guard = hub.lock().await;
    let Some(s) = guard.sessions.get(&sid) else {
        return wd_err(
            StatusCode::NOT_FOUND,
            "invalid session id",
            "session not found",
        );
    };
    wd_ok(json!(s.active))
}

async fn get_window_handles(State(hub): State<WdHub>, Path(sid): Path<String>) -> Response {
    let guard = hub.lock().await;
    let Some(s) = guard.sessions.get(&sid) else {
        return wd_err(
            StatusCode::NOT_FOUND,
            "invalid session id",
            "session not found",
        );
    };
    wd_ok(json!(s.order))
}

async fn switch_window(
    State(hub): State<WdHub>,
    Path(sid): Path<String>,
    WdJson(body): WdJson,
) -> Response {
    let Some(handle) = body.get("handle").and_then(Value::as_str) else {
        return wd_err(
            StatusCode::BAD_REQUEST,
            "invalid argument",
            "missing handle",
        );
    };
    let mut guard = hub.lock().await;
    let Some(s) = guard.sessions.get_mut(&sid) else {
        return wd_err(
            StatusCode::NOT_FOUND,
            "invalid session id",
            "session not found",
        );
    };
    if !s.windows.contains_key(handle) {
        return wd_err(StatusCode::NOT_FOUND, "no such window", "window not found");
    }
    s.active = handle.to_string();
    wd_ok(Value::Null)
}

async fn new_window(
    State(hub): State<WdHub>,
    Path(sid): Path<String>,
    WdJson(body): WdJson,
) -> Response {
    reap_stale_wd_sessions(&hub).await;
    let kind = body.get("type").and_then(Value::as_str).unwrap_or("tab");
    let (_quota_guard, cookie_jar, http_cache, origin_ctx, storage_partition) = {
        let guard = hub.lock().await;
        let Some(s) = guard.sessions.get(&sid) else {
            return wd_err(
                StatusCode::NOT_FOUND,
                "invalid session id",
                "session not found",
            );
        };
        let cur_windows = total_wd_windows(&guard)
            .saturating_add(guard.in_flight_windows.load(Ordering::Acquire));
        if s.windows.len() >= MAX_WD_WINDOWS || cur_windows >= MAX_WD_TOTAL_WINDOWS {
            return wd_err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "unknown error",
                "maximum WebDriver windows reached",
            );
        }
        let Some(ctx) = guard.contexts.get(&sid) else {
            return wd_err(
                StatusCode::NOT_FOUND,
                "invalid session id",
                "session not found",
            );
        };
        guard.in_flight_windows.fetch_add(1, Ordering::AcqRel);
        let qg = WdQuotaGuard {
            sessions: None,
            windows: Arc::clone(&guard.in_flight_windows),
        };
        (
            qg,
            ctx.cookie_jar.clone(),
            ctx.http_cache.clone(),
            ctx.origin_ctx.clone(),
            ctx.storage_partition.clone(),
        )
    };
    let engine =
        match create_engine_tab(cookie_jar, http_cache, origin_ctx, storage_partition).await {
            Ok(e) => e,
            Err(msg) => return wd_err(StatusCode::INTERNAL_SERVER_ERROR, "unknown error", &msg),
        };
    let mut engine_guard = WdEngineCancelGuard(Some(engine));
    let handle = uuid::Uuid::new_v4().simple().to_string();
    let (committed_engine, bidi_hub) = {
        let mut guard = hub.lock().await;
        let global_full = total_wd_windows(&guard) >= MAX_WD_TOTAL_WINDOWS;
        let Some(s) = guard.sessions.get_mut(&sid) else {
            drop(guard);
            if let Some(eng) = engine_guard.disarm() {
                close_session_and_wait(&eng).await;
            }
            return wd_err(
                StatusCode::NOT_FOUND,
                "invalid session id",
                "session not found",
            );
        };
        if s.windows.len() >= MAX_WD_WINDOWS || global_full {
            drop(guard);
            if let Some(eng) = engine_guard.disarm() {
                close_session_and_wait(&eng).await;
            }
            return wd_err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "unknown error",
                "maximum WebDriver windows reached",
            );
        }
        let committed_engine = engine_guard.disarm().expect("engine present");
        let eng_clone = committed_engine.clone();
        s.windows.insert(handle.clone(), committed_engine);
        s.order.push(handle.clone());
        guard.contexts.touch(&sid);
        (eng_clone, guard.bidi.clone())
    };
    if let Some(ref bidi) = bidi_hub {
        crate::bidi::hub::attach_classic_window(bidi, &sid, handle.clone(), committed_engine).await;
    }
    wd_ok(json!({ "handle": handle, "type": kind }))
}

async fn close_window(State(hub): State<WdHub>, Path(sid): Path<String>) -> Response {
    let (active, engine, remaining, disposed_ctx, bidi_hub) = {
        let mut guard = hub.lock().await;
        let Some(s) = guard.sessions.get_mut(&sid) else {
            return wd_err(
                StatusCode::NOT_FOUND,
                "invalid session id",
                "session not found",
            );
        };
        let active = s.active.clone();
        let engine = s.windows.remove(&active);
        s.order.retain(|h| h != &active);
        if let Some(next) = s.order.first() {
            s.active = next.clone();
        } else {
            s.active.clear();
        }
        let remaining = s.order.clone();
        // Per W3C WebDriver §11.3, closing the last top-level browsing context
        // terminates the session instead of leaving a dead entry in the hub.
        let disposed_ctx = if remaining.is_empty() {
            guard.sessions.remove(&sid);
            guard.contexts.remove_non_default(&sid)
        } else {
            None
        };
        (active, engine, remaining, disposed_ctx, guard.bidi.clone())
    };
    if let Some(ref bidi) = bidi_hub {
        if remaining.is_empty() {
            crate::bidi::hub::detach_classic_session(bidi, &sid).await;
        } else {
            crate::bidi::hub::detach_classic_window(bidi, &sid, &active).await;
        }
    }
    if let Some(e) = engine {
        close_session_and_wait(&e).await;
    }
    if let Some(ctx) = disposed_ctx {
        ctx.clear_storage();
    }
    wd_ok(json!(remaining))
}

const WD_REGISTRY_JS: &str = "\
var __wdC = globalThis.__diting_cdp;\
var __wd = (__wdC && __wdC.wdReg) || (__wdC && (__wdC.wdReg = { next: 1, map: Object.create(null), rev: new WeakMap() })) || { next: 1, map: Object.create(null), rev: new WeakMap() };\
function __wdReg(el) {\
    if (!el || typeof el !== 'object') return null;\
    var id = __wd.rev.get(el);\
    if (!id) { id = 'el-' + (__wd.next++); __wd.map[id] = el; __wd.rev.set(el, id); }\
    return { 'element-6066-11e4-a52e-4f735466cecf': id };\
}\
function __wdGet(id) {\
    var el = __wd.map[id] || null;\
    if (el && el.isConnected === false) { delete __wd.map[id]; return null; }\
    return el;\
}\
function __wdUnwrap(v, depth) {\
    var d = depth || 0;\
    if (d > 64) return null;\
    if (Array.isArray(v)) return v.map(function(x){ return __wdUnwrap(x, d + 1); });\
    if (v && typeof v === 'object') {\
        if (typeof v['element-6066-11e4-a52e-4f735466cecf'] === 'string') return __wdGet(v['element-6066-11e4-a52e-4f735466cecf']);\
        var out = {};\
        var keys = Object.keys(v);\
        for (var i = 0; i < keys.length; i++) {\
            var k = keys[i];\
            Object.defineProperty(out, k, { value: __wdUnwrap(v[k], d + 1), enumerable: true, configurable: true, writable: true });\
        }\
        return out;\
    }\
    return v;\
}\
function __wdWrap(v, seen, depth) {\
    var d = depth || 0;\
    if (d > 64) return null;\
    if (v instanceof Node && v.nodeType === 1) return __wdReg(v);\
    if (v && typeof v === 'object') {\
        var s = seen || new WeakSet();\
        if (s.has(v)) return null;\
        s.add(v);\
        var res;\
        if (Array.isArray(v)) {\
            res = v.map(function(x){ return __wdWrap(x, s, d + 1); });\
        } else {\
            res = {};\
            var keys = Object.keys(v);\
            for (var i = 0; i < keys.length; i++) {\
                var k = keys[i];\
                Object.defineProperty(res, k, { value: __wdWrap(v[k], s, d + 1), enumerable: true, configurable: true, writable: true });\
            }\
        }\
        s.delete(v);\
        return res;\
    }\
    return v === undefined ? null : v;\
}";

async fn parse_execute_request(
    hub: &WdHub,
    sid: &str,
    body: &Value,
) -> Result<(String, u64, String, String), Response> {
    let (engine, script_timeout_ms) = active_engine_and_script_timeout(hub, sid).await?;
    let Some(script_src) = body.get("script").and_then(Value::as_str) else {
        return Err(wd_err(
            StatusCode::BAD_REQUEST,
            "invalid argument",
            "missing script",
        ));
    };
    let args = match body.get("args") {
        None => json!([]),
        Some(v) if v.is_array() => v.clone(),
        Some(_) => {
            return Err(wd_err(
                StatusCode::BAD_REQUEST,
                "invalid argument",
                "args must be an array",
            ));
        }
    };
    let src_lit = serde_json::to_string(script_src).unwrap_or_else(|_| "\"\"".into());
    let args_lit = serde_json::to_string(&args).unwrap_or_else(|_| "[]".into());
    Ok((engine, script_timeout_ms, src_lit, args_lit))
}

async fn release_wd_oid(engine: &str, oid: &str) {
    let mut it = oid.split('.');
    let realm = it.next().and_then(|s| s.parse::<i64>().ok());
    let number = it.next().and_then(|s| s.parse::<i64>().ok());
    let canonical = realm.is_some() && number.is_some() && it.next().is_none();
    let _ = send_command(engine, |reply| SessionCommand::ReleaseObject {
        object_id: oid.to_string(),
        parts: crate::session::HandleParts::Parts {
            realm,
            number,
            canonical,
        },
        reply,
    })
    .await;
}

async fn execute_wd_script(hub: &WdHub, sid: &str, body: &Value, is_async: bool) -> Response {
    let (engine, script_timeout_ms, src_lit, args_lit) =
        match parse_execute_request(hub, sid, body).await {
            Ok(v) => v,
            Err(r) => return r,
        };
    // Step 1 (privileged): unwrap any WebDriver element references from the
    // engine-private `diting#g:wdReg` slot without exposing privilege to user JS.
    let args_oid = if args_lit.contains("element-6066-11e4-a52e-4f735466cecf") {
        let unwrap_js =
            format!("(function(){{ {WD_REGISTRY_JS} return __wdUnwrap({args_lit}); }})()");
        match send_command(&engine, |reply| SessionCommand::EvalRemotePrivileged {
            script: unwrap_js,
            await_promise: false,
            return_by_value: false,
            timeout_ms: Some(WD_INTERACTION_TIMEOUT_MS),
            reply,
        })
        .await
        {
            Ok((o, _, _, _)) if o.exception.is_none() => o.info.object_id,
            Ok((o, _, _, _)) => {
                return wd_err(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "javascript error",
                    o.exception
                        .as_ref()
                        .map(|e| e.text())
                        .unwrap_or("unwrap failed"),
                );
            }
            Err(e) => {
                return wd_err(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "unknown error",
                    &format!("{e:?}"),
                );
            }
        }
    } else {
        None
    };

    // Step 2 (UNPRIVILEGED): execute the caller's script with unwrapped args.
    let run_res = if let Some(ref aoid) = args_oid {
        let decl = if is_async {
            format!(
                "function(){{ return new Promise((function(res, rej){{ try {{ var __fn = new Function({src_lit}); var __args = Array.prototype.slice.call(this); __args.push(function(v){{ res(v); }}); __fn.apply(null, __args); }} catch(e){{ rej(e); }} }}).bind(this)); }}"
            )
        } else {
            format!(
                "function(){{ var __fn = new Function({src_lit}); return __fn.apply(null, this); }}"
            )
        };
        send_command(&engine, |reply| SessionCommand::CallOn {
            args: crate::session::CallOnRequest {
                declaration: decl,
                object_id: Some(aoid.clone()),
                arguments: Vec::new(),
                by_value: false,
                await_promise: is_async,
                return_by_value: false,
                timeout_ms: Some(script_timeout_ms),
                receiver: None,
                arg_ids: Vec::new(),
            },
            reply,
        })
        .await
    } else {
        let js = if is_async {
            format!(
                "(function(){{ return new Promise(function(res, rej){{ try {{ var __fn = new Function({src_lit}); var __args = {args_lit}; __args.push(function(v){{ res(v); }}); __fn.apply(null, __args); }} catch(e){{ rej(e); }} }}); }})()"
            )
        } else {
            format!(
                "(function(){{ var __fn = new Function({src_lit}); return __fn.apply(null, {args_lit}); }})()"
            )
        };
        send_command(&engine, |reply| SessionCommand::EvalRemote {
            script: js,
            await_promise: is_async,
            return_by_value: false,
            timeout_ms: Some(script_timeout_ms),
            reply,
        })
        .await
    };
    if let Some(ref aoid) = args_oid {
        release_wd_oid(&engine, aoid).await;
    }
    let (outcome, _, console_calls, _) = match run_res {
        Ok(o) => o,
        Err(e) => {
            return wd_err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "unknown error",
                &format!("{e:?}"),
            );
        }
    };
    if !console_calls.is_empty()
        && let (Some(handle), Some(bidi)) = active_handle_and_bidi(hub, sid).await
    {
        crate::bidi::hub::emit_classic_console_calls(&bidi, sid, &handle, console_calls).await;
    }
    if let Some(ex) = outcome.exception {
        return wd_err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "javascript error",
            ex.text(),
        );
    }

    // Step 3 (privileged): if result is an object/node handle, serialize it
    // through cycle-safe `__wdWrap` registering any Elements in `diting#g:wdReg`.
    if let Some(res_oid) = outcome.info.object_id {
        let wrap_decl = format!("function(){{ {WD_REGISTRY_JS} return __wdWrap(this); }}");
        let wrapped = send_command(&engine, |reply| SessionCommand::CallOnPrivileged {
            args: crate::session::CallOnRequest {
                declaration: wrap_decl,
                object_id: Some(res_oid.clone()),
                arguments: Vec::new(),
                by_value: false,
                await_promise: false,
                return_by_value: true,
                timeout_ms: Some(WD_INTERACTION_TIMEOUT_MS),
                receiver: None,
                arg_ids: Vec::new(),
            },
            reply,
        })
        .await;
        release_wd_oid(&engine, &res_oid).await;
        return match wrapped {
            Ok((o, _, _, _)) if o.exception.is_none() => wd_ok(o.info.value.unwrap_or(Value::Null)),
            Ok((o, _, _, _)) => wd_err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "javascript error",
                o.exception
                    .as_ref()
                    .map(|e| e.text())
                    .unwrap_or("wrap failed"),
            ),
            Err(e) => wd_err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "unknown error",
                &format!("{e:?}"),
            ),
        };
    }
    wd_ok(outcome.info.value.unwrap_or(Value::Null))
}

async fn execute_sync(
    State(hub): State<WdHub>,
    Path(sid): Path<String>,
    WdJson(body): WdJson,
) -> Response {
    execute_wd_script(&hub, &sid, &body, false).await
}

async fn execute_async(
    State(hub): State<WdHub>,
    Path(sid): Path<String>,
    WdJson(body): WdJson,
) -> Response {
    execute_wd_script(&hub, &sid, &body, true).await
}

async fn no_such_alert(State(hub): State<WdHub>, Path(sid): Path<String>) -> Response {
    if let Err(r) = active_engine(&hub, &sid).await {
        return r;
    }
    wd_err(
        StatusCode::NOT_FOUND,
        "no such alert",
        "no open user prompt",
    )
}

mod cookies;
mod elements;
use cookies::{add_cookie, delete_all_cookies, delete_cookie, get_cookies};
use elements::{
    element_attribute, element_clear, element_click, element_displayed, element_enabled,
    element_name, element_property, element_rect, element_selected, element_text, element_value,
    find_element, find_element_from, find_elements, find_elements_from,
};

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use http_body_util::BodyExt as _;
    use tower::ServiceExt as _;

    async fn call_json(
        app: &Router,
        method: &str,
        uri: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut builder = Request::builder().method(method).uri(uri);
        let req_body = if let Some(b) = body {
            builder = builder.header("content-type", "application/json");
            Body::from(b.to_string())
        } else {
            Body::empty()
        };
        let resp = app
            .clone()
            .oneshot(builder.body(req_body).unwrap())
            .await
            .unwrap();
        let status = resp.status();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        let json: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, json)
    }

    #[tokio::test]
    async fn webdriver_cyclic_wrap_stale_element_locator_validation_httponly_cookies_and_last_window_close()
     {
        let app = routes();
        let (st, created) = call_json(&app, "POST", "/session", Some(json!({}))).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(created["value"]["capabilities"]["browserName"], "diting");
        assert_eq!(
            created["value"]["capabilities"]["browserVersion"],
            crate::cdp::product()
        );
        let sid = created["value"]["sessionId"].as_str().unwrap().to_string();

        // 1. Cyclic object returned from execute/sync must not stack-overflow __wdWrap.
        let (st, cyc) = call_json(
            &app,
            "POST",
            &format!("/session/{sid}/execute/sync"),
            Some(json!({
                "script": "const a = { ok: 1 }; a.self = a; return a;",
                "args": []
            })),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{cyc}");
        assert_eq!(cyc["value"]["ok"], 1);
        assert_eq!(cyc["value"]["self"], Value::Null);

        // 2. Non-array args must return 400 invalid argument instead of throwing inside JS.
        let (st, bad_args) = call_json(
            &app,
            "POST",
            &format!("/session/{sid}/execute/async"),
            Some(json!({ "script": "arguments[0](1)", "args": "not-an-array" })),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{bad_args}");
        assert_eq!(bad_args["value"]["error"], "invalid argument");

        // 3. Unknown locator strategy must return 400 invalid argument.
        let (st, bad_loc) = call_json(
            &app,
            "POST",
            &format!("/session/{sid}/element"),
            Some(json!({ "using": "bogus", "value": "div" })),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{bad_loc}");
        assert_eq!(bad_loc["value"]["error"], "invalid argument");

        // 4. Detached element must report 404 stale element reference.
        let _ = call_json(
            &app,
            "POST",
            &format!("/session/{sid}/execute/sync"),
            Some(json!({
                "script": "const d = document.createElement('div'); d.id = 'gone'; document.body.appendChild(d);",
                "args": []
            })),
        )
        .await;
        let (st, found) = call_json(
            &app,
            "POST",
            &format!("/session/{sid}/element"),
            Some(json!({ "using": "css selector", "value": "#gone" })),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{found}");
        let eid = found["value"]["element-6066-11e4-a52e-4f735466cecf"]
            .as_str()
            .unwrap()
            .to_string();
        let _ = call_json(
            &app,
            "POST",
            &format!("/session/{sid}/execute/sync"),
            Some(json!({
                "script": "document.getElementById('gone').remove();",
                "args": []
            })),
        )
        .await;
        let (st, stale) = call_json(
            &app,
            "GET",
            &format!("/session/{sid}/element/{eid}/text"),
            None,
        )
        .await;
        assert_eq!(st, StatusCode::NOT_FOUND, "{stale}");
        assert_eq!(stale["value"]["error"], "stale element reference");

        // 5. HttpOnly cookie set via add_cookie and cleared via delete_all_cookies through CookieJar.
        let (st, _) = call_json(
            &app,
            "POST",
            &format!("/session/{sid}/cookie"),
            Some(json!({
                "cookie": {
                    "name": "sid_secret",
                    "value": "a=b",
                    "domain": "example.com",
                    "path": "/",
                    "httpOnly": true,
                    "secure": true
                }
            })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let (st, got_c) = call_json(&app, "GET", &format!("/session/{sid}/cookie"), None).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(got_c["value"].as_array().unwrap().len(), 1, "{got_c}");
        assert_eq!(got_c["value"][0]["httpOnly"], true);
        let (st, _) = call_json(&app, "DELETE", &format!("/session/{sid}/cookie"), None).await;
        assert_eq!(st, StatusCode::OK);
        let (_, after_del) = call_json(&app, "GET", &format!("/session/{sid}/cookie"), None).await;
        assert_eq!(
            after_del["value"].as_array().unwrap().len(),
            0,
            "{after_del}"
        );

        // 6. Closing the last window must remove the session from the hub.
        let (st, rem) = call_json(&app, "DELETE", &format!("/session/{sid}/window"), None).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(rem["value"], json!([]));
        let (st, dead) = call_json(&app, "GET", &format!("/session/{sid}/url"), None).await;
        assert_eq!(st, StatusCode::NOT_FOUND, "{dead}");
        assert_eq!(dead["value"]["error"], "invalid session id");
    }

    #[tokio::test]
    async fn round61_webdriver_blocks_file_nav_psl_cookie_injection_and_oversized_sendkeys() {
        let app = routes();
        let (st, created) = call_json(&app, "POST", "/session", Some(json!({}))).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(created["value"]["capabilities"]["browserName"], "diting");
        assert_eq!(
            created["value"]["capabilities"]["browserVersion"],
            crate::cdp::product()
        );
        let sid = created["value"]["sessionId"].as_str().unwrap().to_string();

        // 1. file:// and javascript: navigation must be rejected cleanly.
        let (st, bad_nav) = call_json(
            &app,
            "POST",
            &format!("/session/{sid}/url"),
            Some(json!({ "url": "file:///etc/passwd" })),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{bad_nav}");

        // 2. Public suffix supercookies and Cookie: header `;` injection must be rejected.
        let (st, psl) = call_json(
            &app,
            "POST",
            &format!("/session/{sid}/cookie"),
            Some(json!({ "cookie": { "name": "s", "value": "1", "domain": "com" } })),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{psl}");
        let (st, inj) = call_json(
            &app,
            "POST",
            &format!("/session/{sid}/cookie"),
            Some(json!({ "cookie": { "name": "s", "value": "v; admin=1", "domain": "example.com" } })),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{inj}");

        // 3. Deleting a named cookie on about:blank must fail rather than wiping all domains.
        let (st, del_blank) =
            call_json(&app, "DELETE", &format!("/session/{sid}/cookie/any"), None).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{del_blank}");

        // 4. Oversized sendKeys payload must be rejected before running in V8, and Backspace
        // must slice UTF-16 surrogate pairs cleanly in O(1).
        let _ = call_json(
            &app,
            "POST",
            &format!("/session/{sid}/execute/sync"),
            Some(json!({
                "script": "const inp = document.createElement('input'); inp.id='k'; document.body.appendChild(inp);",
                "args": []
            })),
        )
        .await;
        let (_, found) = call_json(
            &app,
            "POST",
            &format!("/session/{sid}/element"),
            Some(json!({ "using": "css selector", "value": "#k" })),
        )
        .await;
        let eid = found["value"]["element-6066-11e4-a52e-4f735466cecf"]
            .as_str()
            .unwrap()
            .to_string();
        let (st, too_big) = call_json(
            &app,
            "POST",
            &format!("/session/{sid}/element/{eid}/value"),
            Some(json!({ "text": "a".repeat(MAX_WD_SEND_KEYS_BYTES + 10) })),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{too_big}");

        let (st, _) = call_json(
            &app,
            "POST",
            &format!("/session/{sid}/element/{eid}/value"),
            Some(json!({ "text": "ab🚀\u{E003}" })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let (_, prop) = call_json(
            &app,
            "GET",
            &format!("/session/{sid}/element/{eid}/property/value"),
            None,
        )
        .await;
        assert_eq!(prop["value"], json!("ab"));

        let _ = call_json(&app, "DELETE", &format!("/session/{sid}"), None).await;
    }

    #[tokio::test]
    async fn webdriver_sessions_isolate_local_storage_and_clear_on_delete() {
        let _net = crate::server::test_util::net_env_guard();
        let (port, _hits) = crate::server::test_util::recording_server(&[(
            "GET /app",
            "<!doctype html><html><body>wd-iso</body></html>",
        )]);
        let page_url = format!("http://127.0.0.1:{port}/app");
        let app = routes();

        let (st1, c1) = call_json(&app, "POST", "/session", Some(json!({}))).await;
        assert_eq!(st1, StatusCode::OK, "{c1}");
        let sid1 = c1["value"]["sessionId"].as_str().unwrap().to_string();

        let (st2, c2) = call_json(&app, "POST", "/session", Some(json!({}))).await;
        assert_eq!(st2, StatusCode::OK, "{c2}");
        let sid2 = c2["value"]["sessionId"].as_str().unwrap().to_string();

        for sid in [&sid1, &sid2] {
            let (st, nav) = call_json(
                &app,
                "POST",
                &format!("/session/{sid}/url"),
                Some(json!({ "url": page_url })),
            )
            .await;
            assert_eq!(st, StatusCode::OK, "{nav}");
        }

        let _ = call_json(
            &app,
            "POST",
            &format!("/session/{sid1}/execute/sync"),
            Some(json!({ "script": "localStorage.setItem('wd_tok', 's1'); return true;", "args": [] })),
        )
        .await;
        let _ = call_json(
            &app,
            "POST",
            &format!("/session/{sid2}/execute/sync"),
            Some(json!({ "script": "localStorage.setItem('wd_tok', 's2'); return true;", "args": [] })),
        )
        .await;

        let (_, r1) = call_json(
            &app,
            "POST",
            &format!("/session/{sid1}/execute/sync"),
            Some(json!({ "script": "return localStorage.getItem('wd_tok');", "args": [] })),
        )
        .await;
        let (_, r2) = call_json(
            &app,
            "POST",
            &format!("/session/{sid2}/execute/sync"),
            Some(json!({ "script": "return localStorage.getItem('wd_tok');", "args": [] })),
        )
        .await;
        assert_eq!(
            r1["value"],
            json!("s1"),
            "session 1 storage leaked/overwritten"
        );
        assert_eq!(
            r2["value"],
            json!("s2"),
            "session 2 storage leaked/overwritten"
        );

        // Second window inside sid1 shares sid1's storage partition.
        let (stw, nw) = call_json(
            &app,
            "POST",
            &format!("/session/{sid1}/window/new"),
            Some(json!({ "type": "tab" })),
        )
        .await;
        assert_eq!(stw, StatusCode::OK, "{nw}");
        let h2 = nw["value"]["handle"].as_str().unwrap().to_string();
        let _ = call_json(
            &app,
            "POST",
            &format!("/session/{sid1}/window"),
            Some(json!({ "handle": h2 })),
        )
        .await;
        let _ = call_json(
            &app,
            "POST",
            &format!("/session/{sid1}/url"),
            Some(json!({ "url": page_url })),
        )
        .await;
        let (_, r1b) = call_json(
            &app,
            "POST",
            &format!("/session/{sid1}/execute/sync"),
            Some(json!({ "script": "return localStorage.getItem('wd_tok');", "args": [] })),
        )
        .await;
        assert_eq!(
            r1b["value"],
            json!("s1"),
            "sibling tab in same WD session must share partition"
        );

        let _ = call_json(&app, "DELETE", &format!("/session/{sid1}"), None).await;
        let _ = call_json(&app, "DELETE", &format!("/session/{sid2}"), None).await;
    }

    #[tokio::test]
    async fn delete_session_closes_native_rest_session_and_preserves_wd_unknown_noop() {
        let app = routes();
        let sid = {
            let mut mgr = crate::session::SESSIONS.lock().await;
            mgr.create_with_strict_direct(
                None,
                false,
                true,
                vec![],
                None,
                None,
                crate::runtime_pool::SessionOverrides::default(),
                false,
                false,
                None,
            )
        };
        assert!(
            crate::session::SESSIONS
                .lock()
                .await
                .list()
                .iter()
                .any(|s| s.session_id == sid),
            "native session must be live before DELETE"
        );

        let (st, body) = call_json(&app, "DELETE", &format!("/session/{sid}"), None).await;
        assert_eq!(st, StatusCode::OK, "{body}");
        assert_eq!(body["ok"], json!(true), "{body}");
        assert_eq!(body["value"], Value::Null, "{body}");
        assert!(
            !crate::session::SESSIONS
                .lock()
                .await
                .list()
                .iter()
                .any(|s| s.session_id == sid),
            "DELETE /session/{{id}} must close native REST session"
        );

        let (st2, body2) =
            call_json(&app, "DELETE", "/session/nonexistent-wd-session-id", None).await;
        assert_eq!(st2, StatusCode::OK, "{body2}");
        assert_eq!(body2["value"], Value::Null, "{body2}");
    }

    #[test]
    fn session_create_request_distinguishes_omitted_vs_explicit_false_use_proxy() {
        let omitted: crate::routers::sessions::SessionCreateRequest =
            serde_json::from_value(json!({ "url": "https://example.com" })).unwrap();
        assert_eq!(omitted.use_proxy, None);

        let explicit_false: crate::routers::sessions::SessionCreateRequest =
            serde_json::from_value(json!({ "url": "https://passport.jd.com", "use_proxy": false }))
                .unwrap();
        assert_eq!(explicit_false.use_proxy, Some(false));

        let explicit_true: crate::routers::sessions::SessionCreateRequest =
            serde_json::from_value(json!({ "url": "https://example.com", "use_proxy": true }))
                .unwrap();
        assert_eq!(explicit_true.use_proxy, Some(true));
    }

    #[test]
    fn session_create_request_accepts_geolocation_and_mobile_user_agent() {
        let req: crate::routers::sessions::SessionCreateRequest = serde_json::from_value(json!({
            "url": "https://h5.ele.me/",
            "use_proxy": false,
            "mobile": true,
            "user_agent": "Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Mobile/15E148",
            "geolocation": { "latitude": 32.0603, "longitude": 118.7969, "accuracy": 25.0 }
        }))
        .unwrap();
        assert!(req.mobile);
        assert!(req.user_agent.as_deref().unwrap().contains("iPhone"));
        let geo = req.geolocation.expect("geolocation parsed");
        assert_eq!(geo.latitude, 32.0603);
        assert_eq!(geo.longitude, 118.7969);
        assert_eq!(geo.accuracy, Some(25.0));
    }
}
