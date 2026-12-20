//! CDP bridge hub state: open client sockets, pages, sessions, worlds, and
//! outbound frame batching. Split out of `cdp/mod.rs`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicI64, Ordering};

static HISTORY_ID_BASES: AtomicI64 = AtomicI64::new(1000);

pub(super) fn alloc_history_id_base() -> i64 {
    HISTORY_ID_BASES.fetch_add(1000, Ordering::Relaxed)
}

pub(super) struct DetachCleanup {
    pub engine: String,
    pub v8_inspector: Option<crate::session::InspectorHandle>,
    pub disconnect_inspector_sessions: Vec<String>,
    pub dom_dbg_sync: Option<(serde_json::Value, bool, bool)>,
    pub clear_locale: bool,
    pub clear_tz: bool,
    pub remove_init_scripts: Vec<String>,
    pub remove_bindings: Vec<String>,
    pub disarm_fetch: bool,
    pub pending_fetch: Option<
        std::sync::Arc<
            tokio::sync::Mutex<HashMap<String, diting::diting_js::ops::InterceptedRequest>>,
        >,
    >,
    pub blocked_urls: Option<Vec<String>>,
    pub extra_headers: Option<HashMap<String, String>>,
    pub cache_disabled: Option<bool>,
    pub ua_override: Option<serde_json::Value>,
    pub device_metrics: Option<Option<serde_json::Value>>,
    pub scrollbars_hidden: Option<bool>,
}

use serde_json::json;
use tokio::sync::mpsc;

use super::{deliver, dialog, download, fetch, frames, info_of, new_id, Failure, HOME_PREFIX};

pub(super) async fn apply_detach_cleanups(cleanups: Vec<DetachCleanup>) {
    for c in cleanups {
        super::inspector_v8::disconnect_sessions(
            &c.engine,
            c.v8_inspector.as_ref(),
            &c.disconnect_inspector_sessions,
        )
        .await;
        if let Some((cfg, has_any, has_pers)) = c.dom_dbg_sync {
            super::dom_debugger::sync_engine(&c.engine, &cfg, has_any, has_pers).await;
        }
        if let Some(pending) = c.pending_fetch {
            pending.lock().await.clear();
        }
        if c.disarm_fetch {
            let _ = crate::session::send_command(&c.engine, |reply| {
                crate::session::SessionCommand::Page {
                    op: crate::session::PageOp::FetchIntercept { tx: None },
                    reply,
                }
            })
            .await;
            let _ = crate::session::send_command(&c.engine, |reply| {
                crate::session::SessionCommand::Page {
                    op: crate::session::PageOp::RemoveInitScript {
                        identifier: "__diting_fetch_on".to_string(),
                    },
                    reply,
                }
            })
            .await;
        }
        for eng_id in c.remove_init_scripts {
            let _ = crate::session::send_command(&c.engine, |reply| {
                crate::session::SessionCommand::Page {
                    op: crate::session::PageOp::RemoveInitScript { identifier: eng_id },
                    reply,
                }
            })
            .await;
        }
        for bname in c.remove_bindings {
            if let Ok(lit) = serde_json::to_string(&bname) {
                let js = format!("if (globalThis.__diting_live_bindings) delete globalThis.__diting_live_bindings[{lit}];");
                let _ = crate::session::send_command(&c.engine, |reply| {
                    crate::session::SessionCommand::Eval {
                        script: js,
                        timeout_ms: Some(1500),
                        reply,
                    }
                })
                .await;
            }
        }
        if let Some(disabled) = c.cache_disabled {
            let _ = super::emulation::page_run(
                &c.engine,
                "Network.setCacheDisabled",
                &json!({ "cacheDisabled": disabled }),
            )
            .await;
        }
        if let Some(ua_params) = c.ua_override {
            let _ = super::emulation::emulate_run(
                &c.engine,
                "Emulation.setUserAgentOverride",
                &ua_params,
            )
            .await;
        }
        if let Some(metrics_opt) = c.device_metrics {
            let _ = match metrics_opt {
                Some(params) => {
                    super::emulation::emulate_run(
                        &c.engine,
                        "Emulation.setDeviceMetricsOverride",
                        &params,
                    )
                    .await
                }
                None => {
                    super::emulation::emulate_run(
                        &c.engine,
                        "Emulation.clearDeviceMetricsOverride",
                        &json!({}),
                    )
                    .await
                }
            };
        }
        if let Some(hidden) = c.scrollbars_hidden {
            let _ = super::emulation::emulate_run(
                &c.engine,
                "Emulation.setScrollbarsHidden",
                &json!({ "hidden": hidden }),
            )
            .await;
        }
        if let Some(urls) = c.blocked_urls {
            let _ = crate::session::send_command(&c.engine, |reply| {
                crate::session::SessionCommand::Page {
                    op: crate::session::PageOp::BlockedUrls { urls },
                    reply,
                }
            })
            .await;
        }
        if let Some(headers) = c.extra_headers {
            let _ = crate::session::send_command(&c.engine, |reply| {
                crate::session::SessionCommand::Page {
                    op: crate::session::PageOp::ExtraHeaders { headers },
                    reply,
                }
            })
            .await;
        }
        if c.clear_locale {
            let _ =
                super::emulation::emulate_run(&c.engine, "Emulation.setLocaleOverride", &json!({}))
                    .await;
        }
        if c.clear_tz {
            let _ = super::emulation::emulate_run(
                &c.engine,
                "Emulation.setTimezoneOverride",
                &json!({ "timezoneId": "" }),
            )
            .await;
        }
    }
}

pub(super) async fn handle_page_registry_op(
    hub: &super::SharedHub,
    session: &str,
    target: &str,
    engine: &str,
    method: &str,
    params: &serde_json::Value,
) -> Result<serde_json::Value, Failure> {
    use super::params::{self, kinds, Kind};
    use super::{page_of_mut, runtime, session_msg};
    use crate::session::{send_command, PageOp, SessionCommand};

    if method == "Page.addScriptToEvaluateOnNewDocument" {
        const MAX_INIT_SCRIPT_BYTES: usize = 16 * 1024 * 1024;
        const MAX_INIT_SCRIPTS_PER_PAGE: usize = 256;
        let source = params::string(params, "source")?;
        if source.len() > MAX_INIT_SCRIPT_BYTES {
            return Err(params::invalid("init script exceeds maximum size"));
        }
        kinds(
            params,
            &[
                ("runImmediately", Kind::Bool),
                ("includeCommandLineAPI", Kind::Bool),
                ("worldName", Kind::Text),
            ],
        )?;
        if params.get("includeCommandLineAPI") == Some(&serde_json::Value::Bool(true)) {
            return Err(Failure::from(
                "Page.addScriptToEvaluateOnNewDocument: includeCommandLineAPI is not supported, there is no command line API",
            ));
        }
        let run_immediately = params::optional_boolean(params, "runImmediately")? == Some(true);
        let world_name = params::optional_string(params, "worldName")?
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let (local_id, engine_id, is_world_script) = {
            let mut guard = hub.lock().await;
            if let Ok(page) = page_of_mut(&mut guard, session) {
                let existing_count = page.init_scripts.len() + page.init_worlds.len();
                let existing_bytes: usize = page
                    .init_scripts
                    .iter()
                    .map(|(_, _, _, s)| s.len())
                    .sum::<usize>()
                    + page
                        .init_world_scripts
                        .iter()
                        .map(|(_, _, _, s)| s.len())
                        .sum::<usize>();
                if existing_count >= MAX_INIT_SCRIPTS_PER_PAGE
                    || existing_bytes.saturating_add(source.len()) > MAX_INIT_SCRIPT_BYTES
                {
                    return Err(Failure::from("Maximum init scripts reached"));
                }
            }
            let slot = guard
                .sessions
                .get_mut(session)
                .ok_or(Failure::UnknownSession)?;
            let lid = slot.next_init_script_id.to_string();
            slot.next_init_script_id += 1;
            let eid = format!("{session}:{lid}");
            let is_world = world_name.is_some();
            if let Ok(page) = page_of_mut(&mut guard, session) {
                if let Some(wn) = world_name {
                    page.init_worlds
                        .push((session.to_string(), lid.clone(), wn.clone()));
                    if !source.is_empty() {
                        page.init_world_scripts.push((
                            session.to_string(),
                            lid.clone(),
                            wn,
                            source.to_string(),
                        ));
                    }
                } else if !source.is_empty() {
                    page.init_scripts.push((
                        session.to_string(),
                        lid.clone(),
                        eid.clone(),
                        source.to_string(),
                    ));
                }
            }
            (lid, eid, is_world)
        };
        if !is_world_script {
            let unique_source = format!("{source}\n//# diting-init-id={engine_id}");
            send_command(engine, |reply| SessionCommand::Page {
                op: PageOp::AddInitScript {
                    identifier: engine_id,
                    source: unique_source,
                    run_immediately,
                },
                reply,
            })
            .await
            .map_err(|err| runtime::engine_failure(session_msg(err)))?;
        }
        return Ok(json!({ "identifier": local_id }));
    }
    if method == "Page.removeScriptToEvaluateOnNewDocument" {
        let ident = params::string(params, "identifier")?;
        let (found_eng, had_world) = {
            let mut guard = hub.lock().await;
            let page = page_of_mut(&mut guard, session)?;
            let found_eng = page
                .init_scripts
                .iter()
                .position(|(owner, lid, _, _)| owner == session && lid == ident)
                .map(|pos| page.init_scripts.remove(pos).2);
            let had_world = {
                let before = page.init_worlds.len();
                page.init_worlds
                    .retain(|(owner, lid, _)| !(owner == session && lid == ident));
                let before_s = page.init_world_scripts.len();
                page.init_world_scripts
                    .retain(|(owner, lid, _, _)| !(owner == session && lid == ident));
                page.init_worlds.len() < before || page.init_world_scripts.len() < before_s
            };
            let still_has_scripts = page
                .init_scripts
                .iter()
                .any(|(owner, _, _, _)| owner == session)
                || page
                    .init_worlds
                    .iter()
                    .any(|(owner, _, _)| owner == session);
            if !still_has_scripts {
                if let Some(slot) = guard.sessions.get_mut(session) {
                    slot.next_init_script_id = 1;
                }
            }
            (found_eng, had_world)
        };
        if found_eng.is_none() && !had_world {
            return Err(Failure::from("Script not found"));
        }
        if let Some(engine_id) = found_eng {
            let _ = send_command(engine, |reply| SessionCommand::Page {
                op: PageOp::RemoveInitScript {
                    identifier: engine_id,
                },
                reply,
            })
            .await;
        }
        return Ok(json!({}));
    }
    if method == "Network.setBlockedURLs" {
        const MAX_BLOCKED_URLS: usize = 1024;
        let raw_urls = params::texts(params, "urls")?.unwrap_or_default();
        if raw_urls.len() > MAX_BLOCKED_URLS {
            return Err(params::invalid("Too many blocked URL patterns"));
        }
        let urls: Vec<String> = raw_urls
            .into_iter()
            .filter(|u| {
                let low = u.trim_start().to_ascii_lowercase();
                !low.starts_with("ws:") && !low.starts_with("wss:")
            })
            .map(str::to_string)
            .collect();
        let union = {
            let mut guard = hub.lock().await;
            if let Some(slot) = guard.sessions.get_mut(session) {
                slot.blocked_urls = urls;
            }
            guard.effective_blocked_urls(target)
        };
        send_command(engine, |reply| SessionCommand::Page {
            op: PageOp::BlockedUrls { urls: union },
            reply,
        })
        .await
        .map_err(|err| runtime::engine_failure(session_msg(err)))?;
        return Ok(json!({}));
    }
    let parsed_headers = super::emulation::parse_extra_headers(params)?;
    let merged = {
        let mut guard = hub.lock().await;
        if let Some(slot) = guard.sessions.get_mut(session) {
            slot.extra_headers = parsed_headers;
        }
        let merged = guard.effective_extra_headers(target);
        if let Ok(page) = page_of_mut(&mut guard, session) {
            page.extra_headers = merged.clone();
        }
        merged
    };
    send_command(engine, |reply| SessionCommand::Page {
        op: PageOp::ExtraHeaders { headers: merged },
        reply,
    })
    .await
    .map_err(|err| runtime::engine_failure(session_msg(err)))?;
    Ok(json!({}))
}

/// Everything the bridge remembers, under one lock: the open sockets, the
/// pages, and the sessions attached to either.
#[derive(Default)]
pub(super) struct Hub {
    pub(super) next_client: u64,
    pub(super) next_attach_seq: u64,
    pub(super) next_page_ctx_base: i64,
    pub(super) clients: HashMap<u64, ClientSlot>,
    pub(super) pages: HashMap<String, PageSlot>,
    /// Browser contexts made with `Target.createBrowserContext` (`context_id -> owner_client`).
    /// The default context is [`CONTEXT_ID`] and never listed, as in Chrome.
    pub(super) contexts: HashMap<String, u64>,
    /// Per-browserContext cookie jars so pages in separate
    /// `Target.createBrowserContext` contexts never share cookies.
    pub(super) context_jars: HashMap<String, std::sync::Arc<diting::diting_net::CookieJar>>,
    /// Per-browserContext HTTP caches shared across sibling targets in the
    /// same BrowserContext (while each target keeps its own memory cache and
    /// `Network.setCacheDisabled` switch).
    pub(super) context_caches: HashMap<String, std::sync::Arc<diting::diting_net::HttpCache>>,
    /// Per-browserContext proxy URL set by `Target.createBrowserContext({ proxyServer })`.
    pub(super) context_proxies: HashMap<String, String>,
    /// CDP session id → session. Ids are minted here and mean nothing on
    /// another socket.
    pub(super) sessions: HashMap<String, SessionSlot>,
    /// Permission overrides set via `Browser.grantPermissions` / `Browser.setPermission`.
    pub(super) permissions: HashMap<String, String>,
    /// The browser-global `Tracing` recording, if one is running.
    pub(super) recording: Option<super::trace::Recording>,
    /// `IO` handles the browser itself owns (trace streams).
    pub(super) io: super::fetch::StreamMap,
    /// `IO.resolveBlob` streams partitioned by `browserContextId`.
    pub(super) context_blobs: HashMap<String, super::fetch::StreamMap>,
    /// In-flight downloads addressable by `Browser.cancelDownload`.
    pub(super) active_downloads: HashMap<String, download::ActiveDownload>,
    /// Weak self-handle so synchronous event handlers can spawn background tasks.
    pub(super) self_ref: Option<std::sync::Weak<tokio::sync::Mutex<Hub>>>,
    /// `(opener_target_id, js_popup_id) -> child_target_id` for `window.open` popups.
    pub(super) popup_targets: HashMap<(String, String), String>,
    /// Currently foreground/active page target id (for `document.visibilityState`
    /// and `Page.screencastVisibilityChanged`), plus MRU activation stack.
    pub(super) active_target: Option<String>,
    pub(super) activation_order: Vec<String>,
    /// DedicatedWorker CDP targets (`target_id -> WorkerSlot`).
    pub(super) workers: HashMap<String, super::workers::WorkerSlot>,
    /// Concurrent in-flight page target creations (closes TOCTOU bypass of `MAX_CDP_PAGES`).
    pub(super) in_flight_page_creates: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    /// Per-window bounds and target-to-window mapping (`Browser.*WindowBounds`).
    pub(super) windows: super::window::WindowStore,
}

/// Cancellation-safe RAII reservation for `Hub::in_flight_page_creates`.
pub(super) struct InFlightPageGuard(std::sync::Arc<std::sync::atomic::AtomicUsize>);

impl Drop for InFlightPageGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
    }
}

/// Bounded per-WebSocket CDP outbox capacity.
pub(super) const CDP_OUTBOX_CAPACITY: usize = 4096;

/// An open socket. `outbox` is how another socket's command reaches it:
/// dropping the hub's copy closes the socket, after what is queued goes out.
pub(super) struct ClientSlot {
    pub(super) outbox: mpsc::Sender<String>,
    pub(super) auto_attach: bool,
    pub(super) auto_attach_tabs: bool,
    pub(super) auto_attach_shared_worker: bool,
    pub(super) auto_attach_shared_worker_wait: bool,
    pub(super) wait_debugger: bool,
    pub(super) discover: bool,
    pub(super) downloads: HashMap<Option<String>, download::DownloadConfig>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PauseKind {
    Normal,
    Instrumentation,
}

pub(super) struct PageSlot {
    /// The browser socket that created the page. It is the only one that
    /// can name it.
    pub(super) owner: u64,
    pub(super) target_id: String,
    /// The engine session that holds the page.
    pub(super) engine_session: String,
    /// The browser context the page was made in: [`CONTEXT_ID`] when
    /// `createTarget` named none or the default.
    pub(super) context: String,
    pub(super) url: String,
    pub(super) unreachable_url: Option<String>,
    pub(super) opener_id: Option<String>,
    pub(super) opener_frame_id: Option<String>,
    pub(super) can_access_opener: bool,
    pub(super) pending_popup_url: Option<String>,
    pub(super) title: String,
    pub(super) loader: u64,
    /// The document row each loader id was told as, for
    /// `Network.getResponseBody`: a document's wire id is its loader id
    /// (as in Chrome, where `requestId == loaderId` is what makes the
    /// request the navigation's), and this names the engine row behind it.
    pub(super) doc_rows: HashMap<String, String>,
    /// `Fetch.enable` interception state — armed while any session on the
    /// page wants pauses; see [`fetch`].
    pub(super) fetch: Option<fetch::FetchSlot>,
    pub(super) dialog: Option<dialog::DialogSlot>,
    pub(super) extra_headers: HashMap<String, String>,
    /// Wire ids the Fetch drainer already told as a synthetic
    /// `Network.requestWillBeSent` beside its pause: the row's own frames,
    /// emitted when the fetch lands, must not tell the request twice.
    /// Insert-only (engine ids never repeat within a page), capped by
    /// FIFO eviction.
    pub(super) announced: std::collections::HashSet<String>,
    pub(super) announced_order: std::collections::VecDeque<String>,
    /// Wire ids whose `Network.requestWillBeSentExtraInfo` or
    /// `Network.responseReceivedExtraInfo` was already emitted ahead of a
    /// Response-stage `Fetch.requestPaused` so `network_frames` does not
    /// duplicate them after `Fetch.continueResponse`.
    pub(super) request_extra_announced: std::collections::HashSet<String>,
    pub(super) response_extra_announced: std::collections::HashSet<String>,
    pub(super) announced_req_hops: HashMap<String, usize>,
    pub(super) announced_req_extra_hops: HashMap<String, usize>,
    pub(super) announced_resp_extra_hops: HashMap<String, usize>,
    pub(super) next_ctx: i64,
    /// The next number `DOM.describeNode` hands a node that has none.
    /// Counting goes on through a navigation: a number of a document gone
    /// names nothing in the next one (Chrome counts each document from 1,
    /// so an old number names whatever sits there now).
    pub(super) dom_next: i64,
    pub(super) worlds: Vec<World>,
    pub(super) child_frames: Vec<frames::ChildFrame>,
    pub(super) bindings: HashMap<String, (Option<i64>, Option<String>)>,
    /// `(owner_session, local_id, engine_id, source)`.
    pub(super) init_scripts: Vec<(String, String, String, String)>,
    /// `(owner_session, local_id, world_name)`.
    pub(super) init_worlds: Vec<(String, String, String)>,
    /// `(owner_session, local_id, world_name, source)` for `worldName` init scripts.
    pub(super) init_world_scripts: Vec<(String, String, String, String)>,
    /// Baseline native `(locale, timezone)` captured before `setUserAgentOverride`
    /// pins `acceptLanguage`, so ICU defaults stay unchanged without explicit override.
    pub(super) native_intl: Option<(String, String)>,
    /// Target-local base offset for `Page.getNavigationHistory` entry IDs.
    pub(super) history_id_base: i64,
    pub(super) history_meta: super::history_meta::HistoryMeta,
    pub(super) object_groups: HashMap<String, Vec<String>>,
    pub(super) object_frames: HashMap<String, String>,
    pub(super) dom_front_pushed: bool,
    pub(super) io_streams: fetch::StreamMap,
    pub(super) ignore_input_events: bool,
    pub(super) intercept_file_chooser: bool,
    pub(super) v8_inspector: Option<crate::session::InspectorHandle>,
    pub(super) main_csp: Option<String>,
    pub(super) csp_issue_emitted: bool,
    pub(super) audit_issues: Vec<serde_json::Value>,
    pub(super) manifest_cache: Option<super::manifest::CachedManifest>,
    pub(super) geolocation_script_id: Option<String>,
    pub(super) file_chooser_script_id: Option<String>,
    /// Active touch gesture state for `Input.dispatchTouchEvent` validation.
    pub(super) touch_active: bool,
    /// `(url, method)` hints from `XMLHttpRequest.prototype.send` so CDP reports
    /// `type: "XHR"` instead of `"Fetch"` on `Network.*` / `Fetch.requestPaused`.
    pub(super) pending_xhr_hints: std::sync::Mutex<std::collections::VecDeque<(String, String)>>,
    /// Sender side of this page's `push::follow` task, used to flush queued
    /// `SessionEvent`s (`Network.*`, etc.) before a `Runtime.evaluate` /
    /// `Runtime.callFunctionOn` reply reaches the wire.
    pub(super) push_tx: Option<mpsc::UnboundedSender<crate::session::SessionEvent>>,
    /// Main-frame document MIME type (default `"text/html"`), updated from
    /// the document response `Content-Type` header for `Page.getFrameTree` /
    /// `Page.frameNavigated`.
    pub(super) mime_type: String,
    /// When set, `Page.loadEventFired`, `Page.lifecycleEvent("load")`, and
    /// `Page.frameStoppedLoading` for this loader were deferred because a child
    /// iframe fetch was still in flight when the main document parsed.
    pub(super) deferred_load_loader: Option<u64>,
    /// The loader whose navigation was answered at commit, parser tail still
    /// held back: its DOMContentLoaded / load come with
    /// `SessionEvent::ParserTailSettled`, never from a subframe finishing.
    pub(super) parser_tail_loader: Option<u64>,
    pub(super) pause_kind: std::sync::Arc<std::sync::Mutex<Option<PauseKind>>>,
    pub(super) paused_notify: std::sync::Arc<tokio::sync::Notify>,
    pub(super) resumed_notify: std::sync::Arc<tokio::sync::Notify>,
    /// Target-shared `Log.entryAdded` storage (replayed on `Log.enable`, cleared by `Log.clear`).
    pub(super) log_entries: std::sync::Mutex<Vec<serde_json::Value>>,
    /// Per-page 128-bit random nonce authenticating `Runtime.addBinding` console callbacks.
    pub(super) binding_nonce: String,
}

pub(super) struct World {
    pub(super) id: i64,
    /// `None` is the default main world. `Some` is an isolated world name.
    pub(super) name: Option<String>,
    /// `None` is the main frame (`page.target_id`). `Some` is a child iframe.
    pub(super) frame_id: Option<String>,
    /// `Some(session_id)` for session-owned isolated worlds; `None` for shared/default worlds.
    pub(super) owner_session: Option<String>,
}

/// What a session is attached to. A browser session gets a target id of its
/// own, the way each `Target.attachToBrowserTarget` in Chrome does.
#[derive(Clone, PartialEq)]
pub(super) enum Attached {
    Browser(String),
    Tab(String),
    Page(String),
    Worker(String),
}

impl Attached {
    pub(super) fn id(&self) -> &str {
        match self {
            Attached::Browser(id)
            | Attached::Tab(id)
            | Attached::Page(id)
            | Attached::Worker(id) => id,
        }
    }
}

#[derive(Clone)]
pub(super) struct SessionSlot {
    pub(super) id: String,
    pub(super) client: u64,
    pub(super) attached: Attached,
    /// The session `Target.attachToTarget` ran on. `None` at the root
    /// level of a browser socket.
    pub(super) parent: Option<String>,
    /// `Target.setAutoAttach` made it, so `autoAttach: false` takes it back.
    pub(super) auto: bool,
    /// The root level of a page websocket. Its events carry no `sessionId`.
    pub(super) home: bool,
    /// `Page.enable`: navigation and load events.
    pub(super) page_on: bool,
    /// `Runtime.enable`: world announcements and console calls.
    pub(super) runtime_on: bool,
    /// `Page.setLifecycleEventsEnabled`.
    pub(super) lifecycle_on: bool,
    /// `Network.enable`: the page's requests, responses and their ends.
    pub(super) network_on: bool,
    /// `Fetch.enable`: this session hears `Fetch.requestPaused`.
    pub(super) fetch_on: bool,
    /// `DOM.enable` / `DOM.getDocument`: this session hears `DOM.*` events.
    pub(super) dom_on: bool,
    pub(super) dom_storage_on: bool,
    pub(super) cache_disabled: bool,
    pub(super) discover: bool,
    pub(super) log_on: bool,
    pub(super) audits_on: bool,
    /// `WebMCP.enable`: this session hears `WebMCP.*` events.
    pub(super) webmcp_on: bool,
    pub(super) debugger_on: bool,
    pub(super) profiler_on: bool,
    pub(super) profiler_sampling_interval: Option<i64>,
    pub(super) profiler_recording: bool,
    pub(super) dom_breakpoints: HashMap<(i64, String), u64>,
    pub(super) event_breakpoints: std::collections::HashSet<(String, String)>,
    pub(super) xhr_breakpoints: std::collections::BTreeSet<String>,
    /// `Target.setAutoAttach({ waitForDebuggerOnStart: true })` attached this
    /// session; cleared on `Runtime.runIfWaitingForDebugger`.
    pub(super) waiting_for_debugger: bool,
    /// Session-scoped `Emulation.setLocaleOverride` / `setTimezoneOverride`
    /// ownership flags so detaching restores page defaults.
    pub(super) owns_locale_override: bool,
    pub(super) owns_timezone_override: bool,
    pub(super) attach_seq: u64,
    pub(super) ua_override: Option<serde_json::Value>,
    pub(super) device_metrics: Option<(u64, serde_json::Value)>,
    pub(super) scrollbars_hidden: bool,
    /// `Network.enable` response-body cache limits for this session.
    pub(super) max_resource_buffer_size: Option<i64>,
    pub(super) max_total_buffer_size: Option<i64>,
    /// `DOM.enable({ includeWhitespace })` mode locked on first enable (`Some(true)` = `"all"`, `Some(false)` = `"none"`).
    pub(super) dom_whitespace: Option<bool>,
    /// Whether this session has published the current document via `DOM.getDocument`.
    pub(super) dom_doc_published: bool,
    /// Monotonic generation bumped on `DOM.disable` / navigation / `setDocumentContent`
    /// so stale frontend nodeIds from a prior document or peer session are rejected.
    pub(super) dom_gen: u64,
    /// Whether this session uses flattened (`sessionId`) framing; `false`
    /// wraps events in `Target.receivedMessageFromTarget`.
    pub(super) flat: bool,
    /// `Page.startScreencast` active on this session.
    pub(super) screencast_on: bool,
    /// `Runtime.addBinding` names owned by this session.
    pub(super) bindings: std::collections::HashSet<String>,
    /// Per-session `Page.addScriptToEvaluateOnNewDocument` identifier counter.
    pub(super) next_init_script_id: u64,
    /// Per-session `Network.setBlockedURLs` patterns (effective while `network_on`).
    pub(super) blocked_urls: Vec<String>,
    /// Per-session `Network.setExtraHTTPHeaders` map (merged across sessions on target).
    pub(super) extra_headers: HashMap<String, String>,
    /// Wire requestIds whose `Network.responseReceived` was delivered to this
    /// session while `network_on` was true (cleared on `Network.disable`).
    pub(super) network_seen_ids:
        std::sync::Arc<std::sync::Mutex<std::collections::HashSet<String>>>,
    /// `Runtime.RemoteObjectId` handles minted for this session.
    pub(super) owned_objects: std::collections::HashSet<String>,
    /// Per-session `Input.setIgnoreInputEvents` handle.
    pub(super) ignore_input_events: bool,
    /// Per-session `Performance.enable` state and `timeDomain`.
    pub(super) perf_enabled: bool,
    pub(super) perf_time_domain: String,
    /// Page-level `Target.setAutoAttach` state for worker child targets.
    pub(super) page_auto_attach: bool,
    pub(super) page_auto_attach_wait: bool,
    pub(super) page_auto_attach_flatten: bool,
    pub(super) page_auto_attach_worker: bool,
    /// Browser-session `Target.setAutoAttach` state for `shared_worker` targets.
    pub(super) auto_attach_shared_worker: bool,
    pub(super) auto_attach_shared_worker_wait: bool,
}

impl SessionSlot {
    pub(super) fn new(
        client: u64,
        attached: Attached,
        parent: Option<&str>,
        auto: bool,
        home: bool,
    ) -> Self {
        Self {
            id: new_id(),
            client,
            attached,
            parent: parent.map(str::to_string),
            auto,
            home,
            page_on: false,
            runtime_on: false,
            lifecycle_on: false,
            network_on: false,
            fetch_on: false,
            dom_on: false,
            dom_storage_on: false,
            cache_disabled: false,
            discover: false,
            log_on: false,
            audits_on: false,
            webmcp_on: false,
            debugger_on: false,
            profiler_on: false,
            profiler_sampling_interval: None,
            profiler_recording: false,
            dom_breakpoints: HashMap::new(),
            event_breakpoints: std::collections::HashSet::new(),
            xhr_breakpoints: std::collections::BTreeSet::new(),
            waiting_for_debugger: false,
            owns_locale_override: false,
            owns_timezone_override: false,
            attach_seq: 0,
            ua_override: None,
            device_metrics: None,
            scrollbars_hidden: false,
            max_resource_buffer_size: None,
            max_total_buffer_size: None,
            dom_whitespace: None,
            dom_doc_published: false,
            dom_gen: 1,
            flat: true,
            screencast_on: false,
            bindings: std::collections::HashSet::new(),
            next_init_script_id: 1,
            blocked_urls: Vec::new(),
            extra_headers: HashMap::new(),
            network_seen_ids: std::sync::Arc::new(std::sync::Mutex::new(
                std::collections::HashSet::new(),
            )),
            owned_objects: std::collections::HashSet::new(),
            ignore_input_events: false,
            perf_enabled: false,
            perf_time_domain: "timeTicks".to_string(),
            page_auto_attach: false,
            page_auto_attach_wait: false,
            page_auto_attach_flatten: true,
            page_auto_attach_worker: true,
            auto_attach_shared_worker: false,
            auto_attach_shared_worker_wait: false,
        }
    }

    pub(super) fn on(&self, target: &str) -> bool {
        matches!(&self.attached, Attached::Page(id) | Attached::Tab(id) if id == target)
    }
}

/// For other sockets, each with the outbox that reaches it.
pub(super) type Spill = Vec<(mpsc::Sender<String>, String)>;
pub(super) use super::push::drain_spill;

/// What one command leaves behind.
#[derive(Default)]
pub(super) struct Out {
    /// For the socket the command came in on, in this order.
    pub(super) frames: Vec<String>,
    pub(super) spill: Spill,
    /// The socket the command came in on is done.
    pub(super) close_socket: bool,
}

impl Out {
    pub(super) fn from_frames(frames: Vec<String>) -> Self {
        Self {
            frames,
            spill: Vec::new(),
            close_socket: false,
        }
    }
}

impl Hub {
    /// Register a socket as it is upgraded. With a page, the session its
    /// root level is.
    pub(super) fn open(
        &mut self,
        page: Option<String>,
    ) -> (u64, Option<String>, mpsc::Receiver<String>) {
        let (outbox, inbox) = mpsc::channel(CDP_OUTBOX_CAPACITY);
        self.next_client += 1;
        let client = self.next_client;
        self.clients.insert(
            client,
            ClientSlot {
                outbox,
                auto_attach: false,
                auto_attach_tabs: false,
                auto_attach_shared_worker: false,
                auto_attach_shared_worker_wait: false,
                wait_debugger: false,
                discover: false,
                downloads: HashMap::new(),
            },
        );
        let home = page.map(|target| {
            let mut slot =
                SessionSlot::new(client, Attached::Page(target.clone()), None, false, true);
            let id = format!("{HOME_PREFIX}{client}:{target}");
            slot.id = id.clone();
            self.sessions.insert(id.clone(), slot);
            id
        });
        (client, home, inbox)
    }

    /// A socket is gone: its sessions, and the pages it owned. Engine
    /// sessions to close, override cleanups for detached sessions on surviving
    /// pages, and the frames owed to other sockets — a page websocket on one
    /// of those pages — once the lock is up.
    pub(super) fn close_client(
        &mut self,
        client: u64,
    ) -> (Vec<String>, Vec<DetachCleanup>, Spill, Vec<String>) {
        self.clients.remove(&client);
        if self
            .recording
            .as_ref()
            .is_some_and(|rec| rec.owner() == client)
        {
            if let Some(rec) = self.recording.take() {
                if rec.is_cpu_profiler() {
                    diting::diting_js::set_worker_cpu_profiler_active(false);
                }
            }
        }
        let sessions: Vec<String> = self
            .sessions
            .values()
            .filter(|slot| slot.client == client)
            .map(|slot| slot.id.clone())
            .collect();
        let mut out = Out::default();
        let mut cleanups = Vec::new();
        for session in sessions {
            cleanups.extend(self.detach(&session, client, &mut out));
        }
        let owned: Vec<String> = self
            .owned(client)
            .into_iter()
            .filter(|tid| {
                !self
                    .sessions
                    .values()
                    .any(|s| s.on(tid) && !s.home && s.client != client)
            })
            .collect();
        let closed_engines = self.close_pages(&owned, client, &mut out);
        cleanups.retain(|c| !closed_engines.contains(&c.engine));
        let disposed_contexts = self.dispose_client_contexts(client);
        (
            closed_engines,
            cleanups,
            std::mem::take(&mut out.spill),
            disposed_contexts,
        )
    }

    /// Whether a socket may name a page: any browser/page client on this
    /// shared browser instance can inspect, attach to, or close live pages.
    pub(super) fn owns(&self, _client: u64, _session: Option<&str>, target: &str) -> bool {
        self.pages.contains_key(target)
    }

    pub(super) fn owned(&self, client: u64) -> Vec<String> {
        self.pages
            .values()
            .filter(|page| page.owner == client)
            .map(|page| page.target_id.clone())
            .collect()
    }

    /// Every `(client, session_level)` subscribed to `Target.setDiscoverTargets`.
    pub(super) fn discover_targets(&self) -> Vec<(u64, Option<String>)> {
        let mut out: Vec<(u64, Option<String>)> = self
            .clients
            .iter()
            .filter(|(_, slot)| slot.discover)
            .map(|(cid, _)| (*cid, None))
            .collect();
        for slot in self.sessions.values() {
            if slot.discover {
                out.push((slot.client, self.level(Some(slot.id.as_str()))));
            }
        }
        out
    }

    /// Effective `Network.setCacheDisabled` state for `target`: OR across
    /// enabled Network sessions attached to that target.
    pub(super) fn effective_cache_disabled(&self, target: &str) -> bool {
        self.sessions
            .values()
            .any(|s| s.on(target) && s.network_on && s.cache_disabled)
    }

    /// Effective `Emulation.setUserAgentOverride` params for `target`: latest
    /// attached session with an override wins; empty UA clears when none remain.
    pub(super) fn effective_ua_override(&self, target: &str) -> serde_json::Value {
        self.sessions
            .values()
            .filter(|s| s.on(target))
            .filter_map(|s| s.ua_override.as_ref().map(|u| (s.attach_seq, u)))
            .max_by_key(|(seq, _)| *seq)
            .map(|(_, u)| u.clone())
            .unwrap_or_else(|| json!({ "userAgent": "" }))
    }

    /// The level a session's own events are written on: its socket, and the
    /// session — except a page websocket's root level, which is the socket's.
    pub(super) fn level(&self, session: Option<&str>) -> Option<String> {
        session
            .filter(|session| self.sessions.get(*session).is_some_and(|slot| !slot.home))
            .map(str::to_string)
    }

    /// The level a session's `Target.*` events go to: the one it was
    /// attached on.
    pub(super) fn parent_level(&self, slot: &SessionSlot) -> (u64, Option<String>) {
        (
            slot.client,
            slot.parent
                .as_deref()
                .and_then(|parent| self.level(Some(parent))),
        )
    }

    /// Mint a session on `target` for `client`, attached from `parent`, and
    /// queue its `Target.attachedToTarget` on that level — before the
    /// reply, as Chrome does.
    pub(super) fn attach_page(
        &mut self,
        target: &str,
        client: u64,
        parent: Option<&str>,
        auto: bool,
        waiting: bool,
        out: &mut Out,
    ) -> Result<String, Failure> {
        self.attach_page_from(target, client, client, parent, auto, waiting, out)
    }

    // Separate `local` (command origin) and `client` (target session owner) ids are
    // required so cross-client auto-attach delivers `Target.attachedToTarget` on the
    // right socket while keeping ownership checks scoped to `client`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn attach_page_from(
        &mut self,
        target: &str,
        local: u64,
        client: u64,
        parent: Option<&str>,
        auto: bool,
        waiting: bool,
        out: &mut Out,
    ) -> Result<String, Failure> {
        self.pages
            .get(target)
            .filter(|_| self.owns(client, parent, target))
            .ok_or_else(|| Failure::Invalid("No target with given id found".to_string()))?;
        let level = self.level(parent);
        let mut slot = SessionSlot::new(
            client,
            Attached::Page(target.to_string()),
            parent,
            auto,
            false,
        );
        slot.waiting_for_debugger = waiting;
        self.next_attach_seq += 1;
        slot.attach_seq = self.next_attach_seq;
        let id = slot.id.clone();
        self.sessions.insert(id.clone(), slot);
        // The session is in when the page is described: it says `attached`.
        let info = info_of(self, &self.pages[target]);
        deliver(
            self,
            out,
            local,
            (client, level),
            "Target.attachedToTarget",
            json!({
                "sessionId": id,
                "waitingForDebugger": waiting,
                "targetInfo": info,
            }),
        );
        Ok(id)
    }

    /// End a session, and every session attached through it. The level it
    /// was attached on hears `Target.detachedFromTarget` for that one; the
    /// rest go with it, unannounced — as in Chrome. Returns `(engine_session,
    /// clear_locale, clear_timezone)` cleanups to apply once the hub lock drops.
    pub(super) fn check_object_ids(
        &self,
        session: &str,
        params: &serde_json::Value,
    ) -> Result<(), Failure> {
        let mut refs: Vec<&str> = Vec::new();
        for key in ["objectId", "promiseObjectId", "prototypeObjectId"] {
            if let Some(oid) = params.get(key).and_then(serde_json::Value::as_str) {
                if !oid.is_empty() {
                    refs.push(oid);
                }
            }
        }
        if let Some(args) = params
            .get("arguments")
            .and_then(serde_json::Value::as_array)
        {
            for arg in args {
                if let Some(oid) = arg.get("objectId").and_then(serde_json::Value::as_str) {
                    if !oid.is_empty() {
                        refs.push(oid);
                    }
                }
            }
        }
        if refs.is_empty() {
            return Ok(());
        }
        let Some(slot) = self.sessions.get(session) else {
            return Err(Failure::UnknownSession);
        };
        let target_id = slot.attached.id();
        for oid in refs {
            if slot.owned_objects.contains(oid) {
                continue;
            }
            let owned_by_peer = self.sessions.values().any(|other| {
                other.id != session && other.on(target_id) && other.owned_objects.contains(oid)
            });
            if owned_by_peer {
                return Err(Failure::from("Could not find object with given id"));
            }
        }
        Ok(())
    }

    pub(super) fn effective_extra_headers(&self, target: &str) -> HashMap<String, String> {
        let mut out = HashMap::new();
        for slot in self.sessions.values() {
            if slot.on(target) {
                for (k, v) in &slot.extra_headers {
                    out.insert(k.clone(), v.clone());
                }
            }
        }
        out
    }

    pub(super) fn record_object_ids_in_out(&mut self, session: &str, out: &Out) {
        for frame in &out.frames {
            if !frame.contains("\"objectId\"") {
                continue;
            }
            if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(frame) {
                if let Some(res) = parsed.get("result") {
                    self.record_object_ids(session, res);
                }
            }
        }
    }

    pub(super) fn reserve_page_slot(&self, cap: usize) -> Option<InFlightPageGuard> {
        let in_flight = self
            .in_flight_page_creates
            .load(std::sync::atomic::Ordering::Acquire);
        if self.pages.len().saturating_add(in_flight) >= cap {
            return None;
        }
        self.in_flight_page_creates
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        Some(InFlightPageGuard(self.in_flight_page_creates.clone()))
    }

    pub(super) fn record_object_ids(&mut self, session: &str, value: &serde_json::Value) {
        const MAX_OWNED_OBJECTS: usize = 8192;
        if let Some(slot) = self.sessions.get_mut(session) {
            let mut stack = vec![value];
            while let Some(v) = stack.pop() {
                match v {
                    serde_json::Value::Object(map) => {
                        if let Some(oid) = map.get("objectId").and_then(serde_json::Value::as_str) {
                            if !oid.is_empty()
                                && oid.len() <= super::objects::MAX_OBJECT_ID_BYTES
                                && matches!(
                                    super::objects::handle_parts(oid),
                                    crate::session::HandleParts::Parts {
                                        canonical: true,
                                        ..
                                    }
                                )
                                && slot.owned_objects.len() < MAX_OWNED_OBJECTS
                            {
                                slot.owned_objects.insert(oid.to_string());
                            }
                        }
                        for (k, child) in map {
                            // Never walk page-controlled `returnByValue` payloads —
                            // otherwise untrusted JS returning `{ objectId }` could
                            // steal peer sessions' object handle ownership or flood RAM.
                            if k == "value" {
                                continue;
                            }
                            stack.push(child);
                        }
                    }
                    serde_json::Value::Array(arr) => {
                        for child in arr {
                            stack.push(child);
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    pub(super) fn effective_device_metrics(&self, target_id: &str) -> Option<serde_json::Value> {
        self.sessions
            .values()
            .filter(|s| s.on(target_id))
            .filter_map(|s| s.device_metrics.as_ref().map(|(seq, v)| (*seq, v)))
            .max_by_key(|(seq, _)| *seq)
            .map(|(_, v)| v.clone())
    }

    pub(super) fn effective_scrollbars_hidden(&self, target_id: &str) -> bool {
        self.sessions
            .values()
            .any(|s| s.on(target_id) && s.scrollbars_hidden)
    }

    pub(super) fn effective_blocked_urls(&self, target_id: &str) -> Vec<String> {
        let mut seen = std::collections::HashSet::new();
        let mut union = Vec::new();
        for slot in self.sessions.values() {
            if slot.on(target_id) && slot.network_on {
                for pat in &slot.blocked_urls {
                    if seen.insert(pat.as_str()) {
                        union.push(pat.clone());
                    }
                }
            }
        }
        union
    }

    pub(super) fn detach(
        &mut self,
        session: &str,
        local: u64,
        out: &mut Out,
    ) -> Vec<DetachCleanup> {
        let Some(slot) = self.sessions.remove(session) else {
            return Vec::new();
        };
        let mut removed = vec![slot.clone()];
        // A page websocket's root level was never attached: nothing to hear
        // that it is gone, and its id leaves the bridge in no frame.
        if !slot.home {
            let to = self.parent_level(&slot);
            let wire_tid = match &slot.attached {
                Attached::Tab(t) => format!("tab-{t}"),
                other => other.id().to_string(),
            };
            deliver(
                self,
                out,
                local,
                to,
                "Target.detachedFromTarget",
                json!({ "sessionId": slot.id, "targetId": wire_tid }),
            );
            let mut gone = vec![slot];
            while let Some(parent) = gone.pop() {
                let children: Vec<SessionSlot> = self
                    .sessions
                    .values()
                    .filter(|other| other.parent.as_deref() == Some(parent.id.as_str()))
                    .cloned()
                    .collect();
                for child in children {
                    self.sessions.remove(&child.id);
                    removed.push(child.clone());
                    gone.push(child);
                }
            }
        }
        let mut cleanups = Vec::new();
        for gone in removed {
            if self.recording.as_ref().is_some_and(|rec| {
                rec.owner() == gone.client
                    && rec.level_is(if gone.home {
                        None
                    } else {
                        Some(gone.id.as_str())
                    })
            }) {
                if let Some(rec) = self.recording.take() {
                    if rec.is_cpu_profiler() {
                        diting::diting_js::set_worker_cpu_profiler_active(false);
                    }
                }
            }
            let target = match &gone.attached {
                Attached::Page(tid) | Attached::Tab(tid) => tid.clone(),
                Attached::Browser(_) | Attached::Worker(_) => continue,
            };
            if !self.pages.contains_key(&target) {
                continue;
            }
            let clear_locale = gone.owns_locale_override
                && !self
                    .sessions
                    .values()
                    .any(|s| s.on(&target) && s.owns_locale_override);
            let clear_tz = gone.owns_timezone_override
                && !self
                    .sessions
                    .values()
                    .any(|s| s.on(&target) && s.owns_timezone_override);
            let still_fetch = self.sessions.values().any(|s| s.on(&target) && s.fetch_on);
            let still_ignore_input = self
                .sessions
                .values()
                .any(|s| s.on(&target) && s.ignore_input_events);
            let mut remove_bindings = Vec::new();
            for bname in &gone.bindings {
                let still_bound = self
                    .sessions
                    .values()
                    .any(|s| s.on(&target) && s.bindings.contains(bname));
                if !still_bound {
                    remove_bindings.push(bname.clone());
                }
            }
            let blocked_urls = if gone.network_on && !gone.blocked_urls.is_empty() {
                Some(self.effective_blocked_urls(&target))
            } else {
                None
            };
            let extra_headers = if !gone.extra_headers.is_empty() {
                Some(self.effective_extra_headers(&target))
            } else {
                None
            };
            let cache_disabled = if gone.network_on && gone.cache_disabled {
                Some(self.effective_cache_disabled(&target))
            } else {
                None
            };
            let ua_override = if gone.ua_override.is_some() {
                Some(self.effective_ua_override(&target))
            } else {
                None
            };
            let device_metrics = if gone.device_metrics.is_some() {
                Some(self.effective_device_metrics(&target))
            } else {
                None
            };
            let scrollbars_hidden = if gone.scrollbars_hidden {
                Some(self.effective_scrollbars_hidden(&target))
            } else {
                None
            };
            let dom_dbg_sync = if !gone.dom_breakpoints.is_empty()
                || !gone.event_breakpoints.is_empty()
                || !gone.xhr_breakpoints.is_empty()
            {
                Some(super::dom_debugger::build_target_config(self, &target))
            } else {
                None
            };
            let mut remove_init_scripts = Vec::new();
            let mut disarm_fetch = false;
            let mut pending_fetch = None;
            let (engine, v8_inspector) = {
                let page = self.pages.get_mut(&target).expect("checked above");
                page.ignore_input_events = still_ignore_input;
                if let Some(ref hdrs) = extra_headers {
                    page.extra_headers = hdrs.clone();
                }
                page.init_scripts.retain(|(owner, _, eng_id, _)| {
                    if owner == &gone.id {
                        remove_init_scripts.push(eng_id.clone());
                        false
                    } else {
                        true
                    }
                });
                page.init_worlds.retain(|(owner, _, _)| owner != &gone.id);
                page.init_world_scripts
                    .retain(|(owner, _, _, _)| owner != &gone.id);
                page.worlds
                    .retain(|w| w.owner_session.as_deref() != Some(gone.id.as_str()));
                for bname in &remove_bindings {
                    let bident = format!("__binding:{bname}");
                    page.bindings.remove(bname);
                    page.init_scripts
                        .retain(|(_, _, eng_id, _)| eng_id != &bident);
                    remove_init_scripts.push(bident);
                }
                if gone.fetch_on && !still_fetch {
                    if let Some(fslot) = page.fetch.take() {
                        disarm_fetch = true;
                        pending_fetch = Some(fslot.pending);
                    }
                }
                (page.engine_session.clone(), page.v8_inspector.clone())
            };
            let disconnect_inspector_sessions = if v8_inspector.is_some() {
                vec![gone.id.clone()]
            } else {
                Vec::new()
            };
            if !disconnect_inspector_sessions.is_empty()
                || dom_dbg_sync.is_some()
                || clear_locale
                || clear_tz
                || !remove_init_scripts.is_empty()
                || !remove_bindings.is_empty()
                || disarm_fetch
                || blocked_urls.is_some()
                || extra_headers.is_some()
                || cache_disabled.is_some()
                || ua_override.is_some()
                || device_metrics.is_some()
                || scrollbars_hidden.is_some()
            {
                cleanups.push(DetachCleanup {
                    engine,
                    v8_inspector,
                    disconnect_inspector_sessions,
                    dom_dbg_sync,
                    clear_locale,
                    clear_tz,
                    remove_init_scripts,
                    remove_bindings,
                    disarm_fetch,
                    pending_fetch,
                    blocked_urls,
                    extra_headers,
                    cache_disabled,
                    ua_override,
                    device_metrics,
                    scrollbars_hidden,
                });
            }
        }
        cleanups
    }

    /// Close pages. In Chrome's order: every session on one hears
    /// `Inspector.detached`, then the level each was attached on hears
    /// `Target.detachedFromTarget`, then an owner that asked to discover
    /// hears the page is no longer attached, and that it is gone. A page
    /// websocket on it is closed. `local` is the socket the command came in
    /// on. Engine sessions to close, once the lock is up.
    pub(super) fn close_pages(
        &mut self,
        targets: &[String],
        local: u64,
        out: &mut Out,
    ) -> Vec<String> {
        let mut engine = Vec::new();
        let mut closed_active = false;
        for target in targets {
            super::workers::destroy_page_workers(self, target, local, out);
            let Some(page) = self.pages.remove(target) else {
                continue;
            };
            self.windows.unbind_target(target);
            if let Ok(mut pk) = page.pause_kind.lock() {
                *pk = None;
            }
            page.resumed_notify.notify_waiters();
            self.popup_targets
                .retain(|(op, _), child| op != target && child != target);
            if self.active_target.as_deref() == Some(target.as_str()) {
                self.active_target = None;
                closed_active = true;
            }
            self.activation_order.retain(|id| id != target);
            // Clear live `openerId` on popups created by this target while
            // retaining `openerFrameId` (Chromium FrameTreeNode DevTools attribution).
            for child in self.pages.values_mut() {
                if child.opener_id.as_deref() == Some(target.as_str()) {
                    child.opener_id = None;
                }
            }
            engine.push(page.engine_session.clone());
            let sessions: Vec<SessionSlot> = self
                .sessions
                .values()
                .filter(|slot| slot.on(&page.target_id))
                .cloned()
                .collect();
            for slot in &sessions {
                let own = (slot.client, self.level(Some(slot.id.as_str())));
                deliver(
                    self,
                    out,
                    local,
                    own,
                    "Inspector.detached",
                    json!({ "reason": "target_closed" }),
                );
            }
            for slot in &sessions {
                self.sessions.remove(&slot.id);
                // A page websocket on a closed page is closed too, and hears
                // nothing more: it was never attached.
                if slot.home {
                    self.clients.remove(&slot.client);
                    continue;
                }
                let to = self.parent_level(slot);
                let wire_tid = match &slot.attached {
                    Attached::Tab(t) => format!("tab-{t}"),
                    _ => page.target_id.clone(),
                };
                deliver(
                    self,
                    out,
                    local,
                    to,
                    "Target.detachedFromTarget",
                    json!({ "sessionId": slot.id, "targetId": wire_tid }),
                );
            }
            // Every socket or browser session that asked to discover targets hears it go.
            for to in self.discover_targets() {
                deliver(
                    self,
                    out,
                    local,
                    to.clone(),
                    "Target.targetInfoChanged",
                    json!({ "targetInfo": info_of(self, &page) }),
                );
                deliver(
                    self,
                    out,
                    local,
                    to,
                    "Target.targetDestroyed",
                    json!({ "targetId": page.target_id }),
                );
            }
        }
        if closed_active {
            let next_opt = self
                .activation_order
                .iter()
                .rev()
                .find(|id| self.pages.contains_key(*id))
                .cloned()
                .or_else(|| self.pages.keys().next().cloned());
            if let Some(next_id) = next_opt {
                self.active_target = Some(next_id.clone());
                let screencasts: Vec<(u64, Option<String>)> = self
                    .sessions
                    .values()
                    .filter(|slot| slot.on(&next_id) && slot.screencast_on)
                    .map(|slot| (slot.client, self.level(Some(slot.id.as_str()))))
                    .collect();
                for to in screencasts {
                    deliver(
                        self,
                        out,
                        local,
                        to,
                        "Page.screencastVisibilityChanged",
                        json!({ "visible": true }),
                    );
                }
            }
        }
        engine
    }
}
