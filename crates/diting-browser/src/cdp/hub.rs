//! CDP bridge hub state: open client sockets, pages, sessions, worlds, and
//! outbound frame batching. Split out of `cdp/mod.rs`.

use std::collections::HashMap;

use serde_json::json;
use tokio::sync::mpsc;

use super::{deliver, dialog, download, fetch, frames, info_of, new_id, Failure, HOME_PREFIX};

/// Everything the bridge remembers, under one lock: the open sockets, the
/// pages, and the sessions attached to either.
#[derive(Default)]
pub(super) struct Hub {
    pub(super) next_client: u64,
    pub(super) next_page_ctx_base: i64,
    pub(super) clients: HashMap<u64, ClientSlot>,
    pub(super) pages: HashMap<String, PageSlot>,
    /// Browser contexts made with `Target.createBrowserContext`. The
    /// default context is not one: it is [`CONTEXT_ID`], never listed,
    /// as in Chrome. A context here is a label a page carries — the
    /// engine isolates every page's storage already, so the label is
    /// all the isolation there is to name.
    pub(super) contexts: std::collections::HashSet<String>,
    /// Per-browserContext cookie jars so pages in separate
    /// `Target.createBrowserContext` contexts never share cookies.
    pub(super) context_jars: HashMap<String, std::sync::Arc<diting::diting_net::CookieJar>>,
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
}

/// An open socket. `outbox` is how another socket's command reaches it:
/// dropping the hub's copy closes the socket, after what is queued goes out.
pub(super) struct ClientSlot {
    pub(super) outbox: mpsc::UnboundedSender<String>,
    pub(super) auto_attach: bool,
    pub(super) auto_attach_tabs: bool,
    pub(super) wait_debugger: bool,
    pub(super) discover: bool,
    pub(super) download: Option<download::DownloadConfig>,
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
    pub(super) next_ctx: i64,
    /// The next number `DOM.describeNode` hands a node that has none.
    /// Counting goes on through a navigation: a number of a document gone
    /// names nothing in the next one (Chrome counts each document from 1,
    /// so an old number names whatever sits there now).
    pub(super) dom_next: i64,
    pub(super) worlds: Vec<World>,
    pub(super) child_frames: Vec<frames::ChildFrame>,
    pub(super) bindings: HashMap<String, (Option<i64>, Option<String>)>,
    pub(super) init_scripts: Vec<(String, String)>,
    pub(super) init_worlds: Vec<(String, String)>,
    pub(super) compiled_scripts: HashMap<String, String>,
    pub(super) object_groups: HashMap<String, Vec<String>>,
    pub(super) object_frames: HashMap<String, String>,
    pub(super) dom_front_pushed: bool,
    pub(super) io_streams: fetch::StreamMap,
    pub(super) ignore_input_events: bool,
    pub(super) intercept_file_chooser: bool,
    pub(super) v8_inspector: Option<crate::session::InspectorHandle>,
    pub(super) dom_breakpoints: std::collections::HashSet<(i64, String)>,
    pub(super) event_breakpoints: std::collections::HashSet<(String, Option<String>)>,
    pub(super) xhr_breakpoints: std::collections::HashSet<String>,
    pub(super) main_csp: Option<String>,
    pub(super) csp_issue_emitted: bool,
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
}

pub(super) struct World {
    pub(super) id: i64,
    /// `None` is the default main world. `Some` is an isolated world name.
    pub(super) name: Option<String>,
    /// `None` is the main frame (`page.target_id`). `Some` is a child iframe.
    pub(super) frame_id: Option<String>,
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
    pub(super) log_on: bool,
    pub(super) audits_on: bool,
    pub(super) debugger_on: bool,
    pub(super) profiler_on: bool,
    /// `Target.setAutoAttach({ waitForDebuggerOnStart: true })` attached this
    /// session; cleared on `Runtime.runIfWaitingForDebugger`.
    pub(super) waiting_for_debugger: bool,
    /// Session-scoped `Emulation.setLocaleOverride` / `setTimezoneOverride`
    /// ownership flags so detaching restores page defaults.
    pub(super) owns_locale_override: bool,
    pub(super) owns_timezone_override: bool,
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
    /// Page-level `Target.setAutoAttach` state for worker child targets.
    pub(super) page_auto_attach: bool,
    pub(super) page_auto_attach_wait: bool,
    pub(super) page_auto_attach_flatten: bool,
    pub(super) page_auto_attach_worker: bool,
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
            log_on: false,
            audits_on: false,
            debugger_on: false,
            profiler_on: false,
            waiting_for_debugger: false,
            owns_locale_override: false,
            owns_timezone_override: false,
            max_resource_buffer_size: None,
            max_total_buffer_size: None,
            dom_whitespace: None,
            dom_doc_published: false,
            dom_gen: 1,
            flat: true,
            screencast_on: false,
            bindings: std::collections::HashSet::new(),
            page_auto_attach: false,
            page_auto_attach_wait: false,
            page_auto_attach_flatten: true,
            page_auto_attach_worker: true,
        }
    }

    pub(super) fn on(&self, target: &str) -> bool {
        matches!(&self.attached, Attached::Page(id) | Attached::Tab(id) if id == target)
    }
}

/// For other sockets, each with the outbox that reaches it.
type Spill = Vec<(mpsc::UnboundedSender<String>, String)>;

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
    ) -> (u64, Option<String>, mpsc::UnboundedReceiver<String>) {
        let (outbox, inbox) = mpsc::unbounded_channel();
        self.next_client += 1;
        let client = self.next_client;
        self.clients.insert(
            client,
            ClientSlot {
                outbox,
                auto_attach: false,
                auto_attach_tabs: false,
                wait_debugger: false,
                discover: false,
                download: None,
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
    ) -> (Vec<String>, Vec<(String, bool, bool)>, Spill) {
        self.clients.remove(&client);
        if self
            .recording
            .as_ref()
            .is_some_and(|rec| rec.owner() == client)
        {
            self.recording = None;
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
        cleanups.retain(|(eng, _, _)| !closed_engines.contains(eng));
        (closed_engines, cleanups, std::mem::take(&mut out.spill))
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

    /// `(discover, auto_attach, wait_debugger)` of a socket.
    pub(super) fn flags(&self, client: u64) -> (bool, bool, bool) {
        self.clients
            .get(&client)
            .map(|slot| (slot.discover, slot.auto_attach, slot.wait_debugger))
            .unwrap_or((false, false, false))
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
    pub(super) fn detach(
        &mut self,
        session: &str,
        local: u64,
        out: &mut Out,
    ) -> Vec<(String, bool, bool)> {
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
                self.recording = None;
            }
            if !gone.owns_locale_override && !gone.owns_timezone_override {
                continue;
            }
            let target = match &gone.attached {
                Attached::Page(tid) | Attached::Tab(tid) => tid.as_str(),
                Attached::Browser(_) | Attached::Worker(_) => continue,
            };
            let Some(page) = self.pages.get(target) else {
                continue;
            };
            let clear_locale = gone.owns_locale_override
                && !self
                    .sessions
                    .values()
                    .any(|s| s.on(target) && s.owns_locale_override);
            let clear_tz = gone.owns_timezone_override
                && !self
                    .sessions
                    .values()
                    .any(|s| s.on(target) && s.owns_timezone_override);
            if clear_locale || clear_tz {
                cleanups.push((page.engine_session.clone(), clear_locale, clear_tz));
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
            // Every socket that asked to discover targets hears it go, not
            // only the one that made the page.
            let watchers: Vec<u64> = self
                .clients
                .iter()
                .filter(|(_, slot)| slot.discover)
                .map(|(id, _)| *id)
                .collect();
            for watcher in watchers {
                deliver(
                    self,
                    out,
                    local,
                    (watcher, None),
                    "Target.targetInfoChanged",
                    json!({ "targetInfo": info_of(self, &page) }),
                );
                deliver(
                    self,
                    out,
                    local,
                    (watcher, None),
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
