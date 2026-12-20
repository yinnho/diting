//! Chrome DevTools Protocol bridge.
//!
//! `/json/version` names this engine `diting`; the page's own user agent
//! stays the Chrome pin it was built with.
//!
//! Each browser socket owns the pages it opens. A second connection does
//! not see those pages, and disconnecting one does not close the other's.
//! The hub lock is never held across a session await. The session thread
//! does not know about the hub, but an HTTP handler can hold `SESSIONS`
//! while another task wants the hub.
//!
//! A socket's root level is the browser. `Target.attachToTarget` and
//! `Target.attachToBrowserTarget` mint a session on it, a new id for each
//! call, and a page websocket (`/devtools/page/<id>`) is a socket whose
//! root level is that page. A session is its socket's: on another socket
//! its id names nothing. Reporting domains are switched on per session:
//! navigation and load events go to the sessions that ran `Page.enable`,
//! world announcements and console calls to those that ran `Runtime.enable`,
//! on whichever socket they live ([`to_sessions`]). A page closed — by
//! command, or because the socket that owned it left — ends every session
//! on it, each with `Inspector.detached`.
//!
//! A command lands in one of four places: a handler here — the `Target` and
//! `Browser` domains and navigation in [`target`], screenshots in
//! [`screenshot`] — on a build with that feature; [`PAGE_CHANNEL`], the
//! session thread running it on the
//! page; [`STATELESS`], an empty ok because the engine has no state for it
//! to flip; or `-32601`, the method named. A frame is read the way Chrome
//! reads one ([`envelope`]), and so is every parameter ([`params`]): one
//! Chrome would not read is `-32602`. A command that arrives and cannot be
//! applied as sent is `-32000` with the reason — an empty ok would be a lie
//! the client cannot detect. A `sessionId` this bridge did not mint is
//! `-32001`.

mod accessibility;
mod autofill;
mod dialog;
mod discovery;
mod dom;
mod dom_debugger;
mod dom_extra;
mod dom_storage;
mod download;
mod drag_extra;
pub(crate) mod emulation;
mod emulation_extra;
mod envelope;
mod extras;
mod fetch;
mod frames;
mod history_meta;
mod hub;
mod input_extra;
mod inspector_extra;
mod inspector_v8;
mod manifest;
mod media_load;
mod navigation;
mod network_events;
mod objects;
mod page_side;
mod params;
mod pdf;
mod popup;
mod push;
mod resources;
pub(crate) mod runtime;
mod screencast;
#[cfg(feature = "screenshot")]
mod screenshot;
mod target;
mod text_input;
mod trace;
mod webmcp;
mod window;
mod workers;

use std::sync::atomic::AtomicU64;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::Path;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{json, Value};
use tokio::sync::mpsc;

use crate::session::{send_command, CallOnRequest, SessionCommand};

use params::boolean;

use hub::{Attached, Hub, Out, PageSlot, SessionSlot, World};
#[cfg(test)]
mod tests;

const CONTEXT_ID: &str = "default";
/// What `Page.captureScreenshot` answers on a build without the feature.
#[cfg(not(feature = "screenshot"))]
const NEEDS_SCREENSHOT: &str =
    "Page.captureScreenshot needs the `screenshot` feature: this build cannot rasterize";
/// How the session a page websocket's root level files under is spelled.
/// The id never leaves the bridge: no frame carries it ([`framed`]).
const HOME_PREFIX: &str = "home:";
const UNKNOWN_SESSION: &str = "Session with given id not found.";

static BROWSER_ID: std::sync::LazyLock<String> = std::sync::LazyLock::new(new_id);
static SCRIPT_IDS: AtomicU64 = AtomicU64::new(1);
/// The bridge's shared state — one per `routes()` mount, not per
/// process: two servers in one process (tests, embedders) get two hubs.
type SharedHub = std::sync::Arc<tokio::sync::Mutex<Hub>>;
type SeedGate = Option<std::sync::Arc<tokio::sync::OnceCell<()>>>;

#[cfg(test)]
pub(crate) fn routes() -> Router {
    routes_inner(false)
}

pub(crate) fn routes_with_initial_page() -> Router {
    routes_inner(true)
}

fn routes_inner(seed_initial: bool) -> Router {
    let hub: SharedHub = std::sync::Arc::new(tokio::sync::Mutex::new(Hub::default()));
    if let Ok(mut guard) = hub.try_lock() {
        guard.self_ref = Some(std::sync::Arc::downgrade(&hub));
    }
    let seed: SeedGate = seed_initial.then(|| std::sync::Arc::new(tokio::sync::OnceCell::new()));
    Router::new()
        .route("/json/version", get(version))
        .route("/json/version/", get(version))
        .route("/json/list", get(list_with_seed))
        .route("/json", get(list_with_seed))
        .route("/json/protocol", get(discovery::protocol))
        .route(
            "/json/new",
            get(discovery::new_target).put(discovery::new_target),
        )
        .route(
            "/json/new/",
            get(discovery::new_target).put(discovery::new_target),
        )
        .route("/json/close/:id", get(discovery::close))
        .route("/json/activate/:id", get(discovery::activate))
        .route("/devtools/browser/:id", get(browser_ws))
        .route("/devtools/page/:id", get(page_ws))
        .with_state(hub)
        .layer(axum::Extension(seed))
}

fn product() -> String {
    format!("diting/{}", env!("CARGO_PKG_VERSION"))
}

fn cdp_user_agent() -> String {
    std::env::var("DITING_UA").unwrap_or_else(|_| diting::chrome_target::UA_DEFAULT.to_string())
}

fn browser_id() -> &'static str {
    BROWSER_ID.as_str()
}

/// An id in Chrome's spelling: 32 hex digits.
fn new_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

/// Event timestamps: seconds of the wall clock, as a float. Chrome counts
/// monotonic time from an origin of its own; nothing reads the value but
/// as "later is bigger".
pub(super) fn now_secs() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn host_of(headers: &HeaderMap) -> String {
    headers
        .get("host")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty() && crate::host_guard::parse_host_part(s).is_some())
        .unwrap_or("127.0.0.1:8089")
        .to_string()
}

/// Parse a URL's serialized security origin (returning `None` for unparseable URLs).
pub(super) fn url_origin(url: &str) -> Option<String> {
    url::Url::parse(url)
        .ok()
        .map(|u| u.origin().ascii_serialization())
}

async fn version(headers: HeaderMap) -> Json<Value> {
    Json(json!({
        "Browser": product(),
        "Protocol-Version": "1.3",
        "User-Agent": cdp_user_agent(),
        "V8-Version": "diting",
        "WebKit-Version": "537.36",
        // Chrome's own key: `posix` or `windows` by the host. Measured on
        // a posix host; the Windows word is Chrome's, not seen here.
        "File-Path-Style": if cfg!(windows) { "windows" } else { "posix" },
        "webSocketDebuggerUrl": format!("ws://{}/devtools/browser/{}", host_of(&headers), browser_id()),
    }))
}

const MAX_CDP_CLIENTS: usize = 256;
const MAX_CDP_WS_MESSAGE_BYTES: usize = 32 * 1024 * 1024;
const MAX_CDP_WS_FRAME_BYTES: usize = 16 * 1024 * 1024;

async fn list_with_seed(
    State(hub): State<SharedHub>,
    axum::Extension(seed): axum::Extension<SeedGate>,
    headers: HeaderMap,
) -> Json<Value> {
    target::ensure_initial_page(&hub, seed.as_deref()).await;
    discovery::list(State(hub), headers).await
}

async fn browser_ws(
    State(hub): State<SharedHub>,
    axum::Extension(seed): axum::Extension<SeedGate>,
    ws: WebSocketUpgrade,
    Path(id): Path<String>,
) -> Response {
    if id != browser_id() {
        return (StatusCode::NOT_FOUND, "unknown browser").into_response();
    }
    if hub.lock().await.clients.len() >= MAX_CDP_CLIENTS {
        return (StatusCode::SERVICE_UNAVAILABLE, "too many CDP clients").into_response();
    }
    target::ensure_initial_page(&hub, seed.as_deref()).await;
    ws.max_message_size(MAX_CDP_WS_MESSAGE_BYTES)
        .max_frame_size(MAX_CDP_WS_FRAME_BYTES)
        .on_upgrade(move |socket| async move {
            let opened = {
                let mut g = hub.lock().await;
                (g.clients.len() < MAX_CDP_CLIENTS).then(|| g.open(None))
            };
            if let Some((client, home, inbox)) = opened {
                run_socket(hub, socket, client, home, inbox).await;
            }
        })
}

async fn page_ws(
    State(hub): State<SharedHub>,
    ws: WebSocketUpgrade,
    Path(id): Path<String>,
) -> Response {
    let check = {
        let g = hub.lock().await;
        if !g.pages.contains_key(&id) {
            Err((StatusCode::NOT_FOUND, "unknown page"))
        } else if g.clients.len() >= MAX_CDP_CLIENTS {
            Err((StatusCode::SERVICE_UNAVAILABLE, "too many CDP clients"))
        } else {
            Ok(())
        }
    };
    if let Err(err_resp) = check {
        return err_resp.into_response();
    }
    ws.max_message_size(MAX_CDP_WS_MESSAGE_BYTES)
        .max_frame_size(MAX_CDP_WS_FRAME_BYTES)
        .on_upgrade(move |socket| async move {
            let opened = {
                let mut g = hub.lock().await;
                (g.clients.len() < MAX_CDP_CLIENTS && g.pages.contains_key(&id))
                    .then(|| g.open(Some(id)))
            };
            if let Some((client, home, inbox)) = opened {
                run_socket(hub, socket, client, home, inbox).await;
            }
        })
}

/// One socket, browser or page. Commands come in from the socket, events
/// for it from other sockets come in through the inbox. A dropped outbox —
/// its page was closed, it ran `Browser.close` — ends the socket once what
/// is queued has gone out.
///
/// Each command's dispatch is spawned, not awaited in line: a paused
/// request makes the command that raised it (a navigate, an evaluate)
/// wait for the client's `Fetch.continueRequest` — which arrives on this
/// same socket, so the socket must keep reading while a command is in
/// flight. Engine ordering is unaffected: page commands reach the session
/// thread in the order they are sent, and the thread serializes them.
async fn run_socket(
    hub: SharedHub,
    mut socket: WebSocket,
    client: u64,
    home: Option<String>,
    mut inbox: mpsc::UnboundedReceiver<String>,
) {
    let (results_tx, mut results_rx) = mpsc::unbounded_channel::<Out>();
    let mut dispatcher = envelope::SocketDispatcher::default();
    'outer: loop {
        tokio::select! {
            biased;
            frame = inbox.recv() => {
                let Some(frame) = frame else { break };
                if socket.send(Message::Text(frame)).await.is_err() {
                    break;
                }
            }
            out = results_rx.recv() => {
                let Some(out) = out else { continue };
                let mut open = true;
                // Drain any events already queued in `inbox` (e.g. flushed via
                // `push.rs` before `flush_push_barrier` returned) so they always
                // precede the command's JSON-RPC response on the wire.
                while let Ok(frame) = inbox.try_recv() {
                    if socket.send(Message::Text(frame)).await.is_err() {
                        open = false;
                        break;
                    }
                }
                if !open {
                    break 'outer;
                }
                for frame in out.frames {
                    if socket.send(Message::Text(frame)).await.is_err() {
                        open = false;
                        break;
                    }
                }
                for (outbox, frame) in out.spill {
                    let _ = outbox.send(frame);
                }
                if !open || out.close_socket {
                    break 'outer;
                }
            }
            message = socket.recv() => {
                let text = match message {
                    Some(Ok(Message::Text(text))) => text,
                    Some(Ok(Message::Ping(payload))) => {
                        let _ = socket.send(Message::Pong(payload)).await;
                        continue;
                    }
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                    Some(Ok(_)) => continue,
                };
                dispatcher.submit(
                    hub.clone(),
                    client,
                    home.clone(),
                    results_tx.clone(),
                    text,
                );
            }
        }
    }
    let (engine, cleanups, spill, disposed_contexts) = hub.lock().await.close_client(client);
    for (outbox, frame) in spill {
        let _ = outbox.send(frame);
    }
    apply_detach_emulation_cleanups(cleanups).await;
    target::close_engine(hub.clone(), engine).await;
    diting::diting_js::ops::clear_storage_partition(&format!("cdp:{client}:"));
    for ctx in disposed_contexts {
        diting::diting_js::ops::clear_storage_partition(&format!("cdp:ctx:{ctx}::"));
    }
}

async fn dispatch(hub: SharedHub, client: u64, home: Option<&str>, text: &str) -> Out {
    let envelope::Frame {
        id,
        session: named,
        method,
        params,
    } = match envelope::read(text) {
        Ok(frame) => frame,
        Err(out) => return out,
    };
    // A page websocket has the one session, its root level, and names no other.
    let session = match (&named, home) {
        (Some(_), Some(_)) => return refused(&id, None, -32001, UNKNOWN_SESSION),
        (Some(session), _) => Some(session.as_str()),
        (None, home) => home,
    };
    match dispatch_method(hub, client, &id, session, &method, &params).await {
        Ok(out) => out,
        Err(Failure::NotFound(method)) => {
            refused(&id, session, -32601, &format!("'{method}' wasn't found"))
        }
        Err(Failure::Invalid(message)) => refused(&id, session, -32602, &message),
        Err(Failure::Refused(message)) => refused(&id, session, -32000, &message),
        Err(Failure::Internal(message)) => refused(&id, session, -32603, &message),
        // Chrome's reply names no session for an id it does not know.
        Err(Failure::UnknownSession) => refused(&id, None, -32001, UNKNOWN_SESSION),
    }
}

/// How a command failed. Chrome answers a method it does not have with
/// `-32601`, one whose parameters it will not read with `-32602`, one it
/// has but cannot run with `-32000` and the reason, and a session it never
/// minted with `-32001`; a client reads the four differently. `From<String>`
/// and `From<&str>` are the last but one: that is what a handler means by
/// `Err(message)`. The fifth, `Internal`, is Chrome's `-32603` — a failure
/// of the browser's own that no handler could have checked for.
#[derive(Debug, PartialEq)]
pub(crate) enum Failure {
    NotFound(String),
    Invalid(String),
    Refused(String),
    UnknownSession,
    Internal(String),
}

impl From<String> for Failure {
    fn from(message: String) -> Self {
        Failure::Refused(message)
    }
}

impl From<&str> for Failure {
    fn from(message: &str) -> Self {
        Failure::Refused(message.to_string())
    }
}

fn refused(id: &Value, session: Option<&str>, code: i64, message: &str) -> Out {
    Out::from_frames(vec![fail(id, session, code, message)])
}

async fn dispatch_method(
    hub: SharedHub,
    client: u64,
    id: &Value,
    session: Option<&str>,
    method: &str,
    params: &Value,
) -> Result<Out, Failure> {
    // A session is its socket's: an id minted on another socket names
    // nothing here.
    let route = {
        let hub = hub.lock().await;
        match session.filter(|session| {
            hub.sessions
                .get(*session)
                .is_some_and(|slot| slot.client == client)
        }) {
            None if session.is_some() => return Err(Failure::UnknownSession),
            None => 0u8,
            Some(session) => {
                let slot = &hub.sessions[session];
                match &slot.attached {
                    Attached::Worker(_) => 2u8,
                    Attached::Page(_)
                        if !browser_domain(method) || method == "Target.setAutoAttach" =>
                    {
                        1u8
                    }
                    _ => 0u8,
                }
            }
        }
    };
    match (route, session) {
        (2, Some(session)) => workers::dispatch(hub, client, id, session, method, params).await,
        (1, Some(session)) => {
            let res = page_method(hub.clone(), id, session, method, params).await;
            if let Ok(ref out) = res {
                hub.lock().await.record_object_ids_in_out(session, out);
            }
            res
        }
        _ => target::browser_method(hub, client, id, session, method, params).await,
    }
}

/// `Browser.*` and `Target.*` are answered at the level they arrive on.
fn browser_domain(method: &str) -> bool {
    method.starts_with("Browser.") || method.starts_with("Target.")
}

async fn page_method(
    hub: SharedHub,
    id: &Value,
    session: &str,
    method: &str,
    params: &Value,
) -> Result<Out, Failure> {
    // During an instrumentation pause (`beforeScriptExecution`), Chromium only
    // services IO-lane commands (Debugger.*/Profiler.*, Performance.getMetrics,
    // Fetch.*, Page.close/stopLoading); ordinary Main-lane commands wait until
    // `Debugger.resumed`.
    let is_io_lane = method.starts_with("Debugger.")
        || method.starts_with("Profiler.")
        || method.starts_with("Fetch.")
        || method.starts_with("Target.")
        || method.starts_with("Browser.")
        || matches!(
            method,
            "Performance.getMetrics"
                | "Page.close"
                | "Page.stopLoading"
                | "Page.handleJavaScriptDialog"
                | "Runtime.setAsyncCallStackDepth"
                | "IO.read"
                | "IO.close"
        );
    if !is_io_lane {
        loop {
            let wait_for = {
                let guard = hub.lock().await;
                let Ok(page) = page_of(&guard, session) else {
                    break;
                };
                let is_instr = page
                    .pause_kind
                    .lock()
                    .ok()
                    .is_some_and(|g| *g == Some(hub::PauseKind::Instrumentation));
                if is_instr {
                    Some(page.resumed_notify.clone())
                } else {
                    None
                }
            };
            let Some(notify) = wait_for else {
                break;
            };
            notify.notified().await;
        }
    }
    {
        let guard = hub.lock().await;
        guard.check_object_ids(session, params)?;
    }
    let on = Some(session);
    match method {
        "Page.getFrameTree" => {
            let tree = frames::get_frame_tree(hub, session).await?;
            Ok(Out::from_frames(vec![ok(id, on, tree)]))
        }
        "Page.navigate" => {
            if let Some(u) = params.get("url").and_then(Value::as_str) {
                let mut guard = hub.lock().await;
                if let Ok(page) = page_of_mut(&mut guard, session) {
                    page.history_meta.record_typed_navigate(u);
                }
            }
            target::navigate(hub.clone(), id, session, params).await
        }
        "Page.getNavigationHistory" => {
            let history = history_meta::get_navigation_history(hub.clone(), session).await?;
            Ok(Out::from_frames(vec![ok(id, on, history)]))
        }
        "Page.navigateToHistoryEntry" => {
            history_meta::navigate_to_entry(hub.clone(), id, session, params).await
        }
        "Page.reload" => {
            let mut out = target::reload(hub.clone(), id, session, params).await?;
            inspector_extra::emit_quirks_audit_if_needed(&hub, session, &mut out).await;
            Ok(out)
        }
        "Page.close" => target::close_page(hub.clone(), id, session).await,
        "Page.captureScreenshot" => {
            #[cfg(feature = "screenshot")]
            {
                screenshot::capture(hub, id, session, params).await
            }
            #[cfg(not(feature = "screenshot"))]
            {
                Err(NEEDS_SCREENSHOT.into())
            }
        }
        "Page.enable"
        | "Page.disable"
        | "Page.setLifecycleEventsEnabled"
        | "Log.disable"
        | "Audits.disable" => target::page_switch(hub.clone(), id, session, method, params).await,
        "Audits.enable" => {
            let mut out = Out::default();
            let already = {
                let mut guard = hub.lock().await;
                let slot = guard
                    .sessions
                    .get_mut(session)
                    .ok_or(Failure::UnknownSession)?;
                let prev = slot.audits_on;
                slot.audits_on = true;
                prev
            };
            if !already {
                inspector_extra::enable_audits_and_replay(&hub, session, &mut out).await;
            }
            out.frames.push(ok(id, on, json!({})));
            Ok(out)
        }
        "Performance.enable" | "Performance.disable" | "Performance.setTimeDomain" => {
            inspector_extra::handle_performance(hub, id, session, method, params).await
        }
        "Page.createIsolatedWorld" => target::create_world(hub.clone(), id, session, params).await,
        "Runtime.enable" => target::runtime_enable(hub.clone(), id, session).await,
        "Runtime.disable" => target::runtime_disable(hub.clone(), id, session).await,
        "Target.setAutoAttach" => workers::page_auto_attach(hub, id, session, params).await,
        "Emulation.setFocusEmulationEnabled" => {
            standing_switch(params, "enabled", true, method, FOCUS)?;
            Ok(ack(id, session))
        }
        "Security.enable" | "Security.disable" => Ok(ack(id, session)),
        m if screencast::is_handled(m) => {
            screencast::handle_page(hub, id, session, m, params).await
        }
        m if input_extra::is_handled(m) => {
            input_extra::handle_page(hub, id, session, m, params).await
        }
        m if emulation_extra::is_handled(m) => {
            emulation_extra::handle_page(hub, id, session, m, params).await
        }
        m if dom_debugger::is_handled(m) => {
            dom_debugger::handle_page(hub, id, session, m, params).await
        }
        m if inspector_extra::is_handled(m) => {
            inspector_extra::handle_page(hub, id, session, m, params).await
        }
        m if webmcp::is_handled(m) => webmcp::handle_page(hub, id, session, m, params).await,
        m if m.starts_with("Tracing.") => {
            let client = hub
                .lock()
                .await
                .sessions
                .get(session)
                .map(|slot| slot.client)
                .ok_or(Failure::UnknownSession)?;
            trace::handle(hub, client, id, Some(session), m, params).await
        }
        m if inspector_v8::is_handled(m) => {
            inspector_v8::handle_page(hub, id, session, m, params).await
        }
        "Security.setIgnoreCertificateErrors" => {
            let engine = {
                let hub = hub.lock().await;
                page_of(&hub, session)?.engine_session.clone()
            };
            let body = emulation::page_run(&engine, method, params).await?;
            Ok(Out::from_frames(vec![ok(id, on, body)]))
        }
        "Page.handleJavaScriptDialog" => dialog::handle_dialog(hub, id, session, params).await,
        "Runtime.runIfWaitingForDebugger" => target::run_if_waiting(hub, id, session).await,
        "Network.enable" | "Network.disable" | "Network.setCacheDisabled" => {
            emulation_extra::handle_network_session_op(hub, id, session, method, params).await
        }
        "Network.getResponseBody" => {
            let body = network_events::response_body(hub, session, params).await?;
            Ok(Out::from_frames(vec![ok(id, on, body)]))
        }
        "Network.getRequestPostData" => {
            let body = network_events::request_post_data(hub, session, params).await?;
            Ok(Out::from_frames(vec![ok(id, on, body)]))
        }
        "Network.loadNetworkResource" => {
            let body = network_events::load_network_resource(hub, session, params).await?;
            Ok(Out::from_frames(vec![ok(id, on, body)]))
        }
        "Network.emulateNetworkConditions"
        | "Network.setBypassServiceWorker"
        | "Page.setBypassCSP" => {
            let engine = {
                let hub = hub.lock().await;
                page_of(&hub, session)?.engine_session.clone()
            };
            let body = emulation::page_run(&engine, method, params).await?;
            Ok(Out::from_frames(vec![ok(id, on, body)]))
        }
        "Fetch.enable" => fetch::enable(hub, id, session, params).await,
        "Fetch.disable" => fetch::disable(hub, id, session, params).await,
        "Fetch.continueRequest"
        | "Fetch.continueResponse"
        | "Fetch.continueWithAuth"
        | "Fetch.getResponseBody"
        | "Fetch.takeResponseBodyAsStream"
        | "Fetch.fulfillRequest"
        | "Fetch.failRequest"
        | "IO.read"
        | "IO.close" => fetch::resolve(hub, id, session, method, params).await,
        "DOM.enable" => {
            let ws_param = if params.is_object() {
                params::optional_string(params, "includeWhitespace")?
            } else {
                None
            };
            let include_ws = match ws_param {
                None | Some("none") => false,
                Some("all") => true,
                Some(other) => {
                    return Err(params::invalid(&format!(
                        "Invalid includeWhitespace value: {other}"
                    )))
                }
            };
            if let Some(slot) = hub.lock().await.sessions.get_mut(session) {
                if !slot.dom_on {
                    slot.dom_whitespace = Some(include_ws);
                }
                slot.dom_on = true;
            }
            Ok(ack(id, session))
        }
        "DOM.disable" => {
            let sync_tid = {
                let mut guard = hub.lock().await;
                let mut had_dom_bps = false;
                let mut tid = None;
                if let Some(slot) = guard.sessions.get_mut(session) {
                    slot.dom_on = false;
                    slot.dom_whitespace = None;
                    slot.dom_doc_published = false;
                    slot.dom_gen += 1;
                    if !slot.dom_breakpoints.is_empty() {
                        slot.dom_breakpoints.clear();
                        had_dom_bps = true;
                        tid = Some(slot.attached.id().to_string());
                    }
                }
                tid.filter(|_| had_dom_bps)
            };
            if let Some(tid) = sync_tid {
                dom_debugger::sync_target(&hub, &tid).await;
            }
            Ok(ack(id, session))
        }
        "Page.printToPDF" => pdf::print_to_pdf(hub, id, session, params).await,
        _ if dom_extra::handles(method) => {
            dom_extra::handle(hub, id, session, method, params).await
        }
        _ if dom::handles(method) => dom::handle(hub, id, session, method, params).await,
        _ if accessibility::handles(method) => {
            accessibility::handle(hub, id, session, method, params).await
        }
        _ if extras::handles(method) => extras::handle(hub, id, session, method, params).await,
        _ if PAGE_CHANNEL.contains(&method) => {
            runtime_forward(hub, id, session, method, params).await
        }
        _ if STATELESS.contains(&method) => Ok(ack(id, session)),
        _ => Err(Failure::NotFound(method.to_string())),
    }
}

async fn apply_detach_emulation_cleanups(cleanups: Vec<hub::DetachCleanup>) {
    hub::apply_detach_cleanups(cleanups).await;
}

/// Invalidate cached frontend/backend DOM node tables after `document.open()`
/// replaces the document in-place while keeping counters monotonic.
pub(super) async fn reset_dom_registry_on_write_nav(engine: &str) {
    let script = "(function(){\
        var d = globalThis.__diting_cdp_dom;\
        if (d && d.reg) {\
            globalThis.__diting_cdp_front_next = Math.max(globalThis.__diting_cdp_front_next || 1, d.reg.frontNext || 1);\
            globalThis.__diting_cdp_backend_next = Math.max(globalThis.__diting_cdp_backend_next || 1, d.reg.backendNext || 1);\
            d.reg.ids = new WeakMap();\
            d.reg.nodes = Object.create(null);\
            d.reg.frontIds = new WeakMap();\
            d.reg.frontNodes = Object.create(null);\
            d.reg.sessNodes = Object.create(null);\
            d.reg.sessExpanded = Object.create(null);\
        }\
    })()"
        .to_string();
    let _ = send_command(engine, |reply| SessionCommand::EvalRemote {
        script,
        await_promise: false,
        return_by_value: true,
        timeout_ms: None,
        reply,
    })
    .await;
}

fn ack(id: &Value, session: &str) -> Out {
    Out::from_frames(vec![ok(id, Some(session), json!({}))])
}

const FOCUS: &str = "a diting page always reports focus";

/// Page-level commands the session thread runs, where the page and the
/// isolate live (`runtime::dispatch` sorts them).
const PAGE_CHANNEL: &[&str] = &[
    "Runtime.evaluate",
    "Runtime.callFunctionOn",
    "Runtime.releaseObject",
    "Input.dispatchMouseEvent",
    "Input.dispatchKeyEvent",
    "Input.insertText",
    "DOM.getContentQuads",
    "DOM.scrollIntoViewIfNeeded",
    "DOM.describeNode",
    "DOM.resolveNode",
    "DOM.getBoxModel",
    "Emulation.setEmulatedMedia",
    "Emulation.setTouchEmulationEnabled",
    "Emulation.setTimezoneOverride",
    "Emulation.setLocaleOverride",
    "Emulation.setUserAgentOverride",
    "Network.setUserAgentOverride",
    "Emulation.setDeviceMetricsOverride",
    "Emulation.clearDeviceMetricsOverride",
    "Emulation.setScrollbarsHidden",
    "Page.addScriptToEvaluateOnNewDocument",
    "Page.removeScriptToEvaluateOnNewDocument",
    "Page.getLayoutMetrics",
    "Network.setBlockedURLs",
    "Network.setExtraHTTPHeaders",
];

/// Answered with an empty ok: the engine has no state for them to flip —
/// no reporting domain to turn on, no lifecycle gating, no window order.
const STATELESS: &[&str] = &[
    "Inspector.enable",
    "Inspector.disable",
    "Performance.disable",
    "Page.bringToFront",
    "CSS.disable",
    "Runtime.terminateExecution",
];

async fn runtime_forward(
    hub: SharedHub,
    id: &Value,
    session: &str,
    method: &str,
    params: &Value,
) -> Result<Out, Failure> {
    let mut out = Out::default();
    let result = forward(hub.clone(), session, method, params, &mut out).await?;
    {
        let mut guard = hub.lock().await;
        guard.record_object_ids(session, &result);
    }
    out.frames.push(ok(id, Some(session), result));
    Ok(out)
}

/// Run one [`PAGE_CHANNEL`] command on the session thread. What it drags
/// along — console events — goes into `out` before its reply.
async fn forward(
    hub: SharedHub,
    session: &str,
    method: &str,
    params: &Value,
    out: &mut Out,
) -> Result<Value, Failure> {
    let (
        engine,
        local,
        frame_id,
        number,
        contexts,
        child_frame,
        isolated_world,
        include_ws,
        child_init_scripts,
        dom_gen,
        dom_front_pushed,
    ) = {
        let mut hub = hub.lock().await;
        let local = local_of(&hub, session);
        let (include_ws, dom_gen) = hub
            .sessions
            .get(session)
            .map(|s| (s.dom_whitespace.unwrap_or(true), s.dom_gen))
            .unwrap_or((true, 1));
        let page = page_of_mut(&mut hub, session)?;
        // A node named by handle takes its number from the hub, which goes
        // on counting where the last document stopped. A number sent with
        // the handle is what names the node, and no number is asked for.
        let number = (method == "DOM.describeNode"
            && params.get("objectId").is_some()
            && params.get("backendNodeId").is_none()
            && params.get("nodeId").is_none())
        .then(|| {
            let number = page.dom_next;
            page.dom_next += 1;
            number
        });
        let contexts = page.worlds.iter().map(|world| world.id).collect::<Vec<_>>();
        let child_frame = frames::world_frame_id(page, params).or_else(|| {
            (method == "Runtime.callFunctionOn")
                .then(|| params.get("objectId").and_then(Value::as_str))
                .flatten()
                .and_then(|oid| page.object_frames.get(oid).cloned())
        });
        let isolated_world = frames::isolated_world_info(page, params);
        let child_init_scripts = if child_frame.is_some() {
            page.init_scripts
                .iter()
                .map(|(_, _, eng_id, src)| (eng_id.clone(), src.clone()))
                .collect()
        } else {
            Vec::new()
        };
        let engine = page.engine_session.clone();
        let target_id = page.target_id.clone();
        let dom_front = page.dom_front_pushed;
        let debugger_active = hub
            .sessions
            .values()
            .any(|s| s.attached.id() == target_id && s.debugger_on);
        (
            engine,
            local,
            target_id,
            number,
            contexts,
            child_frame,
            isolated_world,
            include_ws,
            child_init_scripts,
            dom_gen,
            dom_front && !debugger_active,
        )
    };
    let mut params = params.clone();
    // A `params` that is no object goes on as it is, for the session thread
    // to refuse; it has no fields to add to.
    if let Some(fields) = params.as_object_mut() {
        // Never allow an external CDP client to forge internal bridge keys.
        fields.retain(|k, _| !k.starts_with("__diting"));
        if matches!(
            method,
            "DOM.describeNode"
                | "DOM.resolveNode"
                | "DOM.getBoxModel"
                | "DOM.getContentQuads"
                | "DOM.scrollIntoViewIfNeeded"
        ) {
            fields.insert(
                "__ditingSessionId".into(),
                json!(format!("{session}:{dom_gen}")),
            );
        }
        if method == "DOM.describeNode" {
            // The frame a document element belongs to, and the number the
            // node takes if it has none. The session thread has no hub to ask.
            fields.insert("__ditingFrameId".into(), json!(frame_id));
            fields.insert("__ditingIncludeWs".into(), json!(include_ws));
            if let Some(number) = number {
                fields.insert("__ditingNodeId".into(), json!(number));
            }
        }
        if matches!(
            method,
            "Runtime.evaluate" | "Runtime.callFunctionOn" | "DOM.resolveNode"
        ) {
            // The contexts the page announced, for a command that names one.
            fields.insert("__ditingContexts".into(), json!(contexts));
        }
    }
    // `Runtime.evaluate` is an IR command now, not a Cdp passthrough: the
    // params are read here, the engine work happens on the session thread
    // as `EvalRemote`, and the wire shape is wrapped back here.
    if method == "Runtime.evaluate" {
        let args = runtime::eval_params(&params)?;
        let script = match (&child_frame, &isolated_world) {
            (cf, Some((wid, ws))) => {
                frames::wrap_eval_for_isolated_world(cf.as_deref(), *wid, &args.script, ws)
            }
            (Some(fid), None) => {
                frames::wrap_eval_for_frame(fid, &args.script, &child_init_scripts)
            }
            (None, None) => args.script,
        };
        let (outcome, pre_info, calls, write_nav) =
            send_command(&engine, |reply| SessionCommand::EvalRemote {
                script,
                await_promise: args.await_promise,
                return_by_value: args.return_by_value,
                timeout_ms: None,
                reply,
            })
            .await
            .map_err(|err| runtime::engine_failure(session_msg(err)))?;
        let value = runtime::eval_result(outcome, pre_info)?;
        let console: Vec<Value> = calls
            .into_iter()
            .filter_map(|(level, text, url)| {
                let kind = runtime::console_type(&level)?;
                Some(json!({ "type": kind, "text": text, "url": url }))
            })
            .collect();
        if write_nav {
            reset_dom_registry_on_write_nav(&engine).await;
        }
        if !console.is_empty() || write_nav {
            let context_id = params
                .get("contextId")
                .or_else(|| params.get("executionContextId"))
                .and_then(|v| v.as_i64())
                .filter(|id| *id > 0);
            let side = json!({
                "console": console,
                "writeNav": write_nav,
                "contextId": context_id,
            });
            let mut hub = hub.lock().await;
            side_frames(&mut hub, local, session, &side, out);
        }
        if let Some(oid) = value
            .get("result")
            .and_then(|r| r.get("objectId"))
            .and_then(Value::as_str)
        {
            let group = params.get("objectGroup").and_then(Value::as_str);
            if group.is_some() || child_frame.is_some() {
                let mut hub = hub.lock().await;
                if let Ok(page) = page_of_mut(&mut hub, session) {
                    objects::record_object_tracking(
                        page,
                        session,
                        group,
                        child_frame.as_deref(),
                        oid,
                    );
                }
            }
        }
        if dom_front_pushed {
            dom_extra::flush_dom_mutations(&hub, &engine, local, session, &params, out).await;
        }
        emulation_extra::drain_file_chooser_events(&hub, session, out).await;
        inspector_extra::emit_csp_audit_if_needed(&hub, session, out).await;
        flush_push_barrier(&hub, session).await;
        return Ok(value);
    }
    // `Runtime.callFunctionOn` is an IR command too — same shape as
    // `Runtime.evaluate` above: params read here, engine work as
    // `CallOn` on the session thread, wire shape wrapped back here.
    if method == "Runtime.callFunctionOn" {
        let args = runtime::call_params(&params)?;
        let declaration = match (&child_frame, &isolated_world) {
            (cf, Some((wid, ws))) => {
                frames::wrap_call_on_for_isolated_world(cf.as_deref(), *wid, &args.declaration, ws)
            }
            (Some(fid), None) => {
                frames::wrap_call_on_for_frame(fid, &args.declaration, &child_init_scripts)
            }
            (None, None) => args.declaration,
        };
        let (outcome, pre_info, calls, write_nav) =
            send_command(&engine, |reply| SessionCommand::CallOn {
                args: CallOnRequest {
                    declaration,
                    object_id: args.object_id,
                    arguments: args.arguments,
                    by_value: false,
                    await_promise: args.await_promise,
                    return_by_value: args.return_by_value,
                    timeout_ms: None,
                    receiver: args.receiver,
                    arg_ids: args.arg_ids,
                },
                reply,
            })
            .await
            .map_err(|err| runtime::engine_failure(session_msg(err)))?;
        let value = runtime::eval_result(outcome, pre_info)?;
        let console: Vec<Value> = calls
            .into_iter()
            .filter_map(|(level, text, url)| {
                let kind = runtime::console_type(&level)?;
                Some(json!({ "type": kind, "text": text, "url": url }))
            })
            .collect();
        if write_nav {
            reset_dom_registry_on_write_nav(&engine).await;
        }
        if !console.is_empty() || write_nav {
            let context_id = params
                .get("executionContextId")
                .or_else(|| params.get("contextId"))
                .and_then(|v| v.as_i64())
                .filter(|id| *id > 0);
            let side = json!({
                "console": console,
                "writeNav": write_nav,
                "contextId": context_id,
            });
            let mut hub = hub.lock().await;
            side_frames(&mut hub, local, session, &side, out);
        }
        if let Some(oid) = value
            .get("result")
            .and_then(|r| r.get("objectId"))
            .and_then(Value::as_str)
        {
            let group = params.get("objectGroup").and_then(Value::as_str);
            if group.is_some() || child_frame.is_some() {
                let mut hub = hub.lock().await;
                if let Ok(page) = page_of_mut(&mut hub, session) {
                    objects::record_object_tracking(
                        page,
                        session,
                        group,
                        child_frame.as_deref(),
                        oid,
                    );
                }
            }
        }
        if dom_front_pushed {
            dom_extra::flush_dom_mutations(&hub, &engine, local, session, &params, out).await;
        }
        emulation_extra::drain_file_chooser_events(&hub, session, out).await;
        inspector_extra::emit_csp_audit_if_needed(&hub, session, out).await;
        flush_push_barrier(&hub, session).await;
        return Ok(value);
    }
    // `Runtime.releaseObject` — the last Runtime-domain command on the
    // IR: the id and its parts go down, the engine lets the handle go.
    if method == "Runtime.releaseObject" {
        let (object_id, parts) = runtime::release_params(&params)?;
        let released_id = object_id.clone();
        send_command(&engine, |reply| SessionCommand::ReleaseObject {
            object_id,
            parts,
            reply,
        })
        .await
        .map_err(|err| runtime::engine_failure(session_msg(err)))?;
        let mut hub = hub.lock().await;
        if let Ok(page) = page_of_mut(&mut hub, session) {
            page.object_frames.remove(&released_id);
        }
        return Ok(json!({}));
    }
    // The five `DOM.*` node commands — IR `CallOn`s orchestrated in
    // `dom_run`: params read here, engine work on the session thread.
    if matches!(
        method,
        "DOM.describeNode"
            | "DOM.resolveNode"
            | "DOM.getBoxModel"
            | "DOM.getContentQuads"
            | "DOM.scrollIntoViewIfNeeded"
    ) {
        let (value, side) = runtime::dom_run(&engine, method, &params).await?;
        if let Some(side) = side {
            let mut hub = hub.lock().await;
            side_frames(&mut hub, local, session, &side, out);
        }
        emulation_extra::drain_file_chooser_events(&hub, session, out).await;
        inspector_extra::emit_csp_audit_if_needed(&hub, session, out).await;
        return Ok(value);
    }
    // The three `Input.*` commands — params become a script here, the
    // script runs as an `EvalRemote` on the session thread.
    if method.starts_with("Input.") {
        let script = runtime::input_script(method, &params)?;
        let ignored = {
            let guard = hub.lock().await;
            page_of(&guard, session)
                .map(|p| p.ignore_input_events)
                .unwrap_or(false)
        };
        if ignored && method != "Input.insertText" {
            return Ok(json!({}));
        }
        if let Some(script) = script {
            let (value, side) = runtime::input_run(&engine, &script).await?;
            if let Some(side) = side {
                let mut hub = hub.lock().await;
                side_frames(&mut hub, local, session, &side, out);
            }
            emulation_extra::drain_file_chooser_events(&hub, session, out).await;
            return Ok(value);
        }
        return Ok(json!({}));
    }
    // The seven `Emulation.*` setters — params become an `EmulateOp`
    // here, the session thread pins the page state.
    if method.starts_with("Emulation.") || method == "Network.setUserAgentOverride" {
        if method == "Emulation.setUserAgentOverride" || method == "Network.setUserAgentOverride" {
            return emulation_extra::handle_ua_override(
                &hub, session, &frame_id, &engine, method, &params,
            )
            .await;
        }
        if matches!(
            method,
            "Emulation.setDeviceMetricsOverride" | "Emulation.clearDeviceMetricsOverride"
        ) {
            return emulation_extra::handle_device_metrics(
                &hub, session, &frame_id, &engine, method, &params,
            )
            .await;
        }
        if method == "Emulation.setScrollbarsHidden" {
            return emulation_extra::handle_scrollbars_hidden(
                &hub, session, &frame_id, &engine, &params,
            )
            .await;
        }
        if method == "Emulation.setLocaleOverride" {
            let active = params
                .get("locale")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty());
            if active {
                let guard = hub.lock().await;
                let conflict = guard
                    .sessions
                    .values()
                    .any(|s| s.id != session && s.on(&frame_id) && s.owns_locale_override);
                if conflict {
                    return Err(Failure::from(
                        "Another locale override is already in effect",
                    ));
                }
            }
        } else if method == "Emulation.setTimezoneOverride" {
            let active = params
                .get("timezoneId")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty());
            if active {
                let guard = hub.lock().await;
                let conflict = guard
                    .sessions
                    .values()
                    .any(|s| s.id != session && s.on(&frame_id) && s.owns_timezone_override);
                if conflict {
                    return Err(Failure::from("Timezone override is already in effect"));
                }
            }
        }
        let res = emulation::emulate_run(&engine, method, &params).await?;
        if method == "Emulation.setLocaleOverride" {
            let active = params
                .get("locale")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty());
            if let Some(slot) = hub.lock().await.sessions.get_mut(session) {
                slot.owns_locale_override = active;
            }
        } else if method == "Emulation.setTimezoneOverride" {
            let active = params
                .get("timezoneId")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty());
            if let Some(slot) = hub.lock().await.sessions.get_mut(session) {
                slot.owns_timezone_override = active;
            }
        }
        return Ok(res);
    }
    if matches!(
        method,
        "Page.addScriptToEvaluateOnNewDocument"
            | "Page.removeScriptToEvaluateOnNewDocument"
            | "Network.setBlockedURLs"
            | "Network.setExtraHTTPHeaders"
    ) {
        return hub::handle_page_registry_op(&hub, session, &frame_id, &engine, method, &params)
            .await;
    }
    if method == "Page.getLayoutMetrics" {
        return emulation::metrics_run(&engine).await;
    }
    // Everything the bridge routes is an IR command now — what is left
    // has no handler, in the words the old Cdp channel gave it.
    Err(Failure::from(format!(
        "'{method}' has no handler on the session thread"
    )))
}

async fn flush_push_barrier(hub: &SharedHub, session: &str) {
    let push_tx = {
        let guard = hub.lock().await;
        page_of(&guard, session)
            .ok()
            .and_then(|p| p.push_tx.clone())
    };
    if let Some(tx) = push_tx {
        let (done_tx, done_rx) = tokio::sync::oneshot::channel();
        if tx
            .send(crate::session::SessionEvent::Barrier(std::sync::Arc::new(
                std::sync::Mutex::new(Some(done_tx)),
            )))
            .is_ok()
        {
            let _ = tokio::time::timeout(std::time::Duration::from_secs(2), done_rx).await;
        }
    }
}

/// Console events first, then the document.write load — for every session
/// of the page that runs the domain. Playwright's setContent clears
/// lifecycle when the debug tag arrives and then waits for `load`. A load
/// that lands first is wiped by that clear.
fn side_frames(hub: &mut Hub, local: u64, session: &str, side: &Value, out: &mut Out) {
    if let Ok(target) = page_of(hub, session).map(|p| p.target_id.clone()) {
        page_side::page_side_frames(hub, local, &target, side, out);
    }
}

/// An event for one place: the socket a command came in on, or another
/// socket's outbox. The session it is written for is `None` on a root
/// level.
fn deliver(
    hub: &Hub,
    out: &mut Out,
    local: u64,
    to: (u64, Option<String>),
    method: &str,
    params: Value,
) {
    if let Some(sid) = to.1.as_deref() {
        if let Some(slot) = hub.sessions.get(sid) {
            if !slot.flat {
                let inner = event(None, method, params);
                let parent = hub.parent_level(slot);
                let wrapped = event(
                    parent.1.as_deref(),
                    "Target.receivedMessageFromTarget",
                    json!({
                        "sessionId": slot.id,
                        "message": inner,
                        "targetId": slot.attached.id(),
                    }),
                );
                if parent.0 == local {
                    out.frames.push(wrapped);
                } else if let Some(c) = hub.clients.get(&parent.0) {
                    out.spill.push((c.outbox.clone(), wrapped));
                }
                return;
            }
        }
    }
    let frame = event(to.1.as_deref(), method, params);
    if to.0 == local {
        out.frames.push(frame);
    } else if let Some(slot) = hub.clients.get(&to.0) {
        out.spill.push((slot.outbox.clone(), frame));
    }
}

/// An event for every session attached to `target` that `wants` it —
/// whatever socket it is on.
fn to_sessions(
    hub: &Hub,
    out: &mut Out,
    local: u64,
    target: &str,
    wants: impl Fn(&SessionSlot) -> bool,
    method: &str,
    params: impl Fn() -> Value,
) {
    for slot in hub.sessions.values() {
        if !slot.on(target) || !wants(slot) {
            continue;
        }
        deliver(
            hub,
            out,
            local,
            (slot.client, hub.level(Some(&slot.id))),
            method,
            params(),
        );
    }
}

/// A switch the engine keeps in one state for good. That state is an empty
/// ok; the other is refused with `why`, because answering it would promise
/// a change that never happens.
fn standing_switch(
    params: &Value,
    field: &str,
    kept: bool,
    method: &str,
    why: &str,
) -> Result<(), Failure> {
    match boolean(params, field)? {
        want if want == kept => Ok(()),
        _ => Err(Failure::from(format!("{method}: {why}"))),
    }
}

/// The socket a session speaks on: where its events go, and the one a
/// command from it keeps its frames on.
fn local_of(hub: &Hub, session: &str) -> u64 {
    hub.sessions.get(session).map_or(0, |slot| slot.client)
}

/// The page a session is attached to. `Err` once the session is gone.
fn page_of<'a>(hub: &'a Hub, session: &str) -> Result<&'a PageSlot, String> {
    let slot = hub
        .sessions
        .get(session)
        .ok_or_else(|| format!("no such session {session}"))?;
    match &slot.attached {
        Attached::Page(target) => hub
            .pages
            .get(target)
            .ok_or_else(|| format!("no such target {target}")),
        Attached::Browser(_) | Attached::Tab(_) | Attached::Worker(_) => {
            Err("not a page session".to_string())
        }
    }
}

fn page_of_mut<'a>(hub: &'a mut Hub, session: &str) -> Result<&'a mut PageSlot, String> {
    let target = hub
        .sessions
        .get(session)
        .ok_or_else(|| format!("no such session {session}"))?
        .attached
        .id()
        .to_string();
    hub.pages
        .get_mut(&target)
        .ok_or_else(|| format!("no such target {target}"))
}

fn loader_of(page: &PageSlot) -> String {
    let pfx = &page.target_id[..page.target_id.len().min(8)];
    format!("{pfx}-ldr{}", page.loader)
}

use network_events::remember_doc_rows;

/// The frame a page is: the main frame, with the target's id.
fn frame_of(page: &PageSlot) -> Value {
    let mut obj = json!({
        "id": page.target_id,
        "loaderId": loader_of(page),
        "url": page.url,
        "mimeType": page.mime_type,
        "securityOrigin": security_origin(&page.url),
        "domainAndRegistry": "",
        "name": "",
        "secureContextType": if page.unreachable_url.is_some() { "InsecureScheme" } else { "Secure" },
        "crossOriginIsolatedContextType": "NotIsolated",
        "gatedAPIFeatures": [],
    });
    if let Some(ref unreachable) = page.unreachable_url {
        obj["unreachableUrl"] = json!(unreachable);
    }
    obj
}

fn security_origin(url: &str) -> String {
    match url::Url::parse(url) {
        Ok(parsed) if matches!(parsed.scheme(), "http" | "https") => {
            parsed.origin().ascii_serialization()
        }
        _ => "://".to_string(),
    }
}

fn info_of(hub: &Hub, page: &PageSlot) -> Value {
    let attached = hub.sessions.values().any(|slot| slot.on(&page.target_id));
    let url = page.unreachable_url.as_deref().unwrap_or(&page.url);
    let mut obj = json!({
        "targetId": page.target_id,
        "type": "page",
        "title": page.title,
        "url": url,
        "attached": attached,
        "canAccessOpener": page.can_access_opener,
        "browserContextId": page.context,
    });
    if let Some(ref opener) = page.opener_id {
        obj["openerId"] = json!(opener);
    }
    if let Some(ref opener_frame) = page.opener_frame_id {
        obj["openerFrameId"] = json!(opener_frame);
    }
    obj
}

/// A world's `uniqueId` as it is announced and as `uniqueContextId` names
/// it back — its own spelling, never the context id's, so the two cannot
/// be confused for one another.
fn unique_id(id: i64) -> String {
    format!("{id}.{id}")
}

use frames::context_of;

/// A `Page.lifecycleEvent`: Chrome counts the timestamp in monotonic
/// seconds; nothing reads the value but as "later is bigger".
fn lifecycle(frame_id: &str, loader: &str, name: &str, timestamp: f64) -> Value {
    json!({
        "frameId": frame_id,
        "loaderId": loader,
        "name": name,
        "timestamp": timestamp,
    })
}

use envelope::{event, fail, ok, session_msg};
