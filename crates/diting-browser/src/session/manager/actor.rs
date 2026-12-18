//! The session thread: the per-session actor owning the Browser + Page,
//! executing the commands [`SessionManager`] dispatches to it. Split from
//! manager.rs (batch 281, issue #193) to keep the manager under the
//! layering audit's god-file cap; behavior unchanged.
//!
//! The loop polls the command channel *while a navigation is in flight*
//! (#193): a default-shape screenshot is answered immediately with the
//! pre-navigation frame from the band cache (Chrome shows the old frame
//! until the new document commits), and every other command parks FIFO in
//! `nav_deferred`, replayed after the load lands.

mod cdp_cookies;
pub(crate) use cdp_cookies::to_cdp_cookie;
mod emulate;
mod eval_remote;
mod failure;
mod inspect;
mod network;
mod page_op;

use std::collections::HashMap;

use serde_json::Value;
use tokio::sync::{mpsc, oneshot};

use super::super::commands::{
    ScrollDirection, SessionClickResponse, SessionCommand, SessionEvent, SessionNavResponse,
};
use super::super::interact::{
    click_by_index, click_xy, drag_xy, extract_indexed_state, input_by_index,
    set_files_by_selector, ElementRefMeta,
};
use super::super::record::{inject_storage_js, RecordedAction};
use super::super::snapshot::extract_snapshot;
use super::super::state::{drain_console_publish, publish_network, NavFrameShared};
use super::pool::{with_active_session, SessionLaunch, WorkerTaskContext};

/// Bounds on `SessionActor.recorder` so long-running sessions or repeated large
/// `SetContent`/`Eval` payloads cannot pin unbounded heap memory.
const MAX_RECORDER_ENTRIES: usize = 512;
const MAX_RECORDER_BYTES: usize = 2 * 1024 * 1024;
const MAX_RECORDED_SET_CONTENT_BYTES: usize = 64 * 1024;

/// Evict the cached default-path viewport PNG after this many idle seconds
/// without commands (well above `live.html`'s 5s/10s poll intervals so active
/// viewers keep hitting the cache, while parked tabs reclaim the PNG).
#[cfg(feature = "screenshot")]
const BAND_FRAME_IDLE_EVICT_SECS: u64 = 30;

fn truncate_recorded_html(html: String) -> String {
    if html.len() <= MAX_RECORDED_SET_CONTENT_BYTES {
        return html;
    }
    let mut cut = MAX_RECORDED_SET_CONTENT_BYTES;
    while cut > 0 && !html.is_char_boundary(cut) {
        cut -= 1;
    }
    format!(
        "{}<!-- truncated ({} bytes total) -->",
        &html[..cut],
        html.len()
    )
}

fn recorded_action_bytes(action: &RecordedAction) -> usize {
    match action {
        RecordedAction::Create { .. } => 0,
        RecordedAction::Navigate { url, .. } => url.len(),
        RecordedAction::SetContent { html, .. } => html.len(),
        RecordedAction::Input { text, .. } => text.len(),
        RecordedAction::Eval { script } => script.len(),
        RecordedAction::SetFiles {
            selector, names, ..
        } => {
            selector.as_ref().map_or(0, String::len) + names.iter().map(String::len).sum::<usize>()
        }
        RecordedAction::Scroll { direction, .. } => direction.len(),
        RecordedAction::Click { .. }
        | RecordedAction::ClickXY { .. }
        | RecordedAction::Drag { .. }
        | RecordedAction::Viewport { .. } => 64,
    }
}

fn trim_recorder(recorder: &mut Vec<RecordedAction>) {
    // Keep entry 0 (RecordedAction::Create): replay/export needs it to rebuild
    // the session.
    if recorder.len() > MAX_RECORDER_ENTRIES {
        let drop_n = recorder.len() - MAX_RECORDER_ENTRIES;
        recorder.drain(1..1 + drop_n);
    }
    let mut total_bytes: usize = recorder.iter().skip(1).map(recorded_action_bytes).sum();
    if total_bytes > MAX_RECORDER_BYTES {
        let mut drop_n = 0usize;
        for action in recorder.iter().skip(1) {
            if total_bytes <= MAX_RECORDER_BYTES {
                break;
            }
            total_bytes = total_bytes.saturating_sub(recorded_action_bytes(action));
            drop_n += 1;
        }
        if drop_n > 0 {
            recorder.drain(1..1 + drop_n);
        }
    }
    if recorder.capacity() > MAX_RECORDER_ENTRIES * 2 {
        recorder.shrink_to(MAX_RECORDER_ENTRIES);
    }
}

/// Drain `pending` web-storage into the current page, origin-gated
/// (issue #141). A blob carrying an `"origin"` key (record- or
/// snapshot-sourced — captured storage always knows where it came from)
/// waits for a page of that origin: about:blank and wrong-site landings
/// leave it pending for the next successful navigation. A blob without
/// `"origin"` (hand-written session_create storage) injects on first
/// landing, the pre-existing contract. Consumed even when the injection
/// itself fails: a retry on the same origin would fail identically, and
/// the session should just start logged out, like any fresh visit.
fn try_inject_storage(page: &mut crate::page::Page, pending: &mut Option<Value>) {
    let Some(blob) = pending else { return };
    let want = blob
        .get("origin")
        .and_then(Value::as_str)
        .map(str::to_string);
    if let Some(want) = want {
        let here = crate::account::url_origin(&page.url());
        if here.as_deref() != Some(want.as_str()) {
            return;
        }
    }
    if let Some(js) = inject_storage_js(blob) {
        let v = page.evaluate_with_timeout(&js, std::time::Duration::from_secs(5));
        if let Some(n) = v.as_i64() {
            tracing::info!("session: restored {n} storage entries");
        }
    }
    *pending = None;
}

struct WorkerActiveSessionReg {
    session_id: String,
}

impl WorkerActiveSessionReg {
    fn register(
        session_id: String,
        active_slot: std::sync::Arc<std::sync::Mutex<Option<String>>>,
    ) -> Self {
        super::pause_eval::register_worker_active_session(&session_id, active_slot);
        Self { session_id }
    }
}

impl Drop for WorkerActiveSessionReg {
    fn drop(&mut self) {
        super::pause_eval::clear_worker_active_session(&self.session_id);
    }
}

pub(super) async fn run_session_actor_task(
    launch: SessionLaunch,
    worker_ctx: WorkerTaskContext,
) -> Option<oneshot::Sender<()>> {
    let SessionLaunch {
        session_id,
        start_url,
        use_proxy,
        cookies,
        storage,
        account,
        cookie_jar,
        http_cache,
        storage_partition,
        proxy_url,
        nav_shared,
        mut cmd_rx,
    } = launch;
    let active_slot = std::sync::Arc::clone(worker_ctx.active_session_id());
    let _active_reg =
        WorkerActiveSessionReg::register(session_id.clone(), std::sync::Arc::clone(&active_slot));
    let active_sid = session_id.clone();

    with_active_session(active_slot, active_sid, async move {
                // Account sessions build on the account's private jar
                // (account.rs): same-account sessions share it (two tabs,
                // one profile), other accounts and the anonymous shared jar
                // never see this session's cookies. The jar is seeded from
                // the stored record, so a post-restart session_create
                // {account} starts where the last one left off. The
                // account's device persona rides along too (teach-once in
                // the record): its UA goes to the browser, its fp_seed pins
                // the page's JS hardware identity below — one stable device
                // per identity, not one shared fingerprint with two logins.
                let (browser, persona) = match &account {
                    Some((owner, name)) => {
                        let hint = crate::account::resolve_ua_hint(None);
                        let persona = crate::account::persona_for(owner, name, hint.as_deref());
                        (
                            crate::server::build_browser_for_account(
                                use_proxy,
                                "",
                                None,
                                crate::account::jar_for(owner, name),
                                Some(persona.user_agent.as_str()),
                            )
                            .expect("failed to build session browser"),
                            Some(persona),
                        )
                    }
                    None => (
                        if cookie_jar.is_some() || http_cache.is_some() {
                            crate::server::build_browser_for_context(
                                use_proxy, cookie_jar, http_cache,
                            )
                            .expect("failed to build session browser")
                        } else {
                            crate::server::build_browser(use_proxy, "", None)
                                .expect("failed to build session browser")
                        },
                        None,
                    ),
                };
                // Storage replay (issue #141): the account record's captured
                // local_storage/session_storage rides along when the caller
                // gave none — cookies alone can't carry a localStorage-token
                // login, so post-restart account sessions used to come back
                // logged out. Explicit caller storage always wins.
                let storage = storage.or_else(|| {
                    account
                        .as_ref()
                        .and_then(|(owner, name)| crate::account::record_storage(owner, name))
                });
                // Inject cookies before navigation so a session can start
                // already logged-in (cookies gathered from a prior session via
                // the Cookies command, or hand-exported). Mirrors /fetch. For
                // account sessions the browser's cookie store IS the account
                // jar, so first-time login imports land in the account too.
                if !cookies.is_empty() {
                    let target = start_url.as_deref().unwrap_or("");
                    crate::server::inject_cookies(&browser, &cookies, target);
                }
                let mut page = browser.new_page().await.expect("failed to create session page");
                // An interactive session paints, hits, and reads real rects.
                page.inner
                    .set_layout_policy(diting::diting_browser::LayoutPolicy::OnDemand);

                // Pin the persona's hardware seed before the first
                // navigation: init_js re-bakes the seed into the JS runtime
                // on every navigation (#269), so a pre-goto pin holds for
                // the session's whole life — screen/dpr/GPU/canvas draw from
                // the account's identity, not a fresh random one per page.
                if let Some(persona) = &persona {
                    page.inner.set_fingerprint_seed(persona.fp_seed);
                }
                if storage_partition.is_some() {
                    page.inner.set_storage_partition(storage_partition);
                }
                if proxy_url.is_some() {
                    page.inner.proxy_url = proxy_url;
                }

                // Replay log: every page-changing action this session took,
                // in order. In-memory only, dies with the session; exported
                // explicitly via the Export command. Declared before the
                // initial navigation below (which moves start_url).
                let recorder: Vec<RecordedAction> = vec![RecordedAction::Create {
                    url: start_url.clone(),
                    use_proxy,
                    cookies: cookies.clone(),
                    storage: storage.clone(),
                    account: account.as_ref().map(|(_, name)| name.clone()),
                }];

                // Ring buffer of recent page console output, fed by
                // drain_console after every command (see Console command).
                let mut console_ring: std::collections::VecDeque<Value> =
                    std::collections::VecDeque::new();

                // Navigate to start URL if provided.
                // Page budget: every page this session walks counts (initial
                // navigation included). Bounds bulk walking; working one page
                // (state/scroll/eval/typing) stays free. See rate.rs.
                let mut pages_loaded: u32 = 0;
                // The last navigation error, kept until the next navigation
                // succeeds (issue #80): eval/state on a page whose navigation
                // never completed used to answer `result: null` /
                // "non-string" — reading as a broken page instead of a
                // broken navigation. Eval/state now carry this error back so
                // the caller sees the same failure navigate itself reports.
                let mut last_nav_error: Option<String> = None;
                if let Some(url) = start_url {
                    // Document-start group for the creation navigation —
                    // same path as explicit Navigate. The registered group
                    // lives on the page; site recipes are opt-in
                    // (session_preload recipe= / flow preload), not
                    // host-auto-mounted.
                    let user = page.inner.user_preload_scripts().to_vec();
                    page.inner.set_preload_scripts(user);
                    match page.goto(&url).await {
                        Ok(()) => pages_loaded += 1,
                        Err(e) => {
                            last_nav_error = Some(format!("navigation failed: {}", e));
                            // session_create is fire-and-forget by design (the
                            // id returns before the thread starts navigating),
                            // so a failed initial navigation must not be
                            // silent: the agent sees it in session_console as
                            // an error entry — same observability contract as
                            // page console output (feedback ⑦ family). The
                            // session stays alive; navigating elsewhere works.
                            tracing::warn!("session: initial navigation failed: {}", e);
                            let ts_ms = crate::now_millis();
                            console_ring.push_back(serde_json::json!({
                                "ts_ms": ts_ms,
                                "level": "error",
                                "text": format!("initial navigation failed: {}", e),
                                "url": url,
                            }));
                            // A failed navigation leaves the page with no JS
                            // runtime (js: None) — every eval would silently
                            // return null while document.URL still serves the
                            // stub string, which reads as "logged-in but
                            // scriptless". Chrome keeps a working JS context
                            // on its error page; land on about:blank for the
                            // same guarantee (live-reproven 2026-09-15: an
                            // x.com session behind an unreachable network
                            // returned Null for every flow script). A deadline
                            // after the document committed is different: the
                            // live page is already usable, so resetting it to
                            // about:blank would discard exactly the document
                            // the caller asked for (the fetch route already
                            // treats that shape as a readable page).
                            if failure::should_blank_after_initial_nav_error(&e.to_string()) {
                                let _ = page.goto("about:blank").await;
                            }
                        }
                    }
                } else {
                    // A real browser tab is never runtime-less: about:blank
                    // carries a full JS context. A never-navigated Page has
                    // `js: None`, and eval fell back to a stub that returned
                    // Null for every script (only literal `document.title`
                    // and `document.URL` were served from Rust state) — an
                    // agent evaluating right after session_create saw silent
                    // nulls (the 0.4.1 report's intermittent `result: null`).
                    // Land on about:blank so the runtime exists from birth.
                    let _ = page.goto("about:blank").await;
                }
                crate::release_mem::release_to_os();

                // Inject storage after landing so the entries are scoped to
                // the page's origin — this is what cookies can't carry (the
                // xinzao-class login token lives in localStorage, not the
                // cookie jar). Injection failure is non-fatal: an entry key
                // collision or a storage write error just means the session
                // starts logged out, like any fresh visit. Record-sourced
                // blobs carry their capture origin and wait for a matching
                // landing (see try_inject_storage): a start_url-less session
                // sits on about:blank first, where a one-shot injection used
                // to fire into the void (issue #141's second hole).
                let mut pending_storage = storage;
                try_inject_storage(&mut page, &mut pending_storage);

                // Element index → _nid mapping (rebuilt on each /state call).
                let element_map: HashMap<usize, ElementRefMeta> = HashMap::new();

                // Command loop. Between commands the JS event loop keeps
                // running (200ms slices) instead of freezing on a blocking
                // recv(): timers, fetch callbacks and promise chains must
                // progress while the session idles, exactly like a real
                // browser's main thread. Without the pump, async work
                // started by page scripts stalled until the next command -
                // WorkOS Radar's 5s worker-response window expired with its
                // timer un-pumped (measured 31s frozen).
                //
                // After a command the slice stretches to 1.5s: async work the
                // command started (a fetch fired from a submit/click handler,
                // promise chains, timers) needs event-loop turns to progress,
                // and only evaluating synchronously would strand it. The
                // drain lives in the pump arm so it stays cancellation-safe:
                // a queued command preempts it at once. Draining inside the
                // command handler instead blocked the loop for the full 1.5s
                // on every never-idle page — back-to-back commands each paid
                // ~1505ms (measured), which is the "eval takes seconds" class
                // of report.
                let mut drain_budget: u64 = 0;
                // #276: cumulative quiet pump time (ms) — the idle-shrink clock.
                let mut idle_ms: u64 = 0;
                let mut shrunk_this_idle = false;
                let mut last_v8_active_ns: u64 = 0;
                // #278: defer on-demand layout release until the session has been
                // idle for >= 200ms (checked continuously via `has_layout_caches()`
                // instead of a one-shot flag so background timer/observer rebounds
                // during idle are also reclaimed automatically).
                #[cfg(feature = "screenshot")]
                let mut layout_idle_ms: u64 = 0;
                #[cfg(feature = "screenshot")]
                let mut layout_cache_seen_at: Option<std::time::Instant> = None;
                #[cfg(feature = "screenshot")]
                let mut layout_parse_idle_since: Option<std::time::Instant> = None;
                // #70: the background-budget clock — time since the last
                // command, and the timer level currently applied.
                let background_after = diting::env_knobs::background_after_secs();
                let mut last_command_at = std::time::Instant::now();
                let mut timer_background: u8 = 0;
                // #193: commands that arrived while a navigation owned the
                // page (the Navigate arm serves screenshots from the
                // pre-navigation frame cache and parks everything else
                // here). Replayed in arrival order, ahead of cmd_rx — they
                // were received first.
                let pending_replay: std::collections::VecDeque<SessionCommand> =
                    std::collections::VecDeque::new();
                let mut actor = SessionActor {
                    session_id,
                    account,
                    nav_shared,
                    page,
                    recorder,
                    console_ring,
                    console_subs: Vec::new(),
                    net_seen: 0,
                    pages_loaded,
                    last_nav_error,
                    last_nav_failure: None,
                    pending_storage,
                    element_map,
                    pending_replay,
                    cdp_init_scripts: Vec::new(),
                    pending_awaits: Vec::new(),
                    next_await_id: 1,
                    cache_disabled: false,
                    last_registered_realm: None,
                };
                actor.sync_isolate_handle();
                let mut close_reply: Option<oneshot::Sender<()>> = None;
                loop {
                    // hosted-incident 10-14: a realm the heap guard has
                    // terminated three times is unmanageable — each trip
                    // already lent 512MB, pressure-GC'd, terminated and
                    // re-armed, and the page climbed right back. Chrome
                    // kills a renderer in that state; we drop the realm:
                    // breaking here ends the thread, the isolate and its
                    // heap go back to the process, and the manager reports
                    // ThreadDied on the next touch (the snapshot survives
                    // for a clean revive if the operator wants one).
                    if actor.page.inner.heap_guard_strikes() >= 3 {
                        tracing::warn!(
                            url = %actor.page.url(),
                            "realm dropped: heap guard struck 3 times — isolate released, session task exiting"
                        );
                        worker_ctx.cordon();
                        break;
                    }
                    trim_recorder(&mut actor.recorder);
                    let cmd = if let Some(replay) = actor.pending_replay.pop_front() {
                        replay
                    } else {
                        let shared_worker = worker_ctx.active_sessions() > 1;
                        #[cfg(feature = "screenshot")]
                        let has_layout_caches = actor.page.inner.has_layout_caches();
                        #[cfg(not(feature = "screenshot"))]
                        let has_layout_caches = false;
                        let deep_idle =
                            shrunk_this_idle && actor.console_subs.is_empty() && !has_layout_caches;
                        let base_slice_ms = if !actor.pending_awaits.is_empty() {
                            15
                        } else if drain_budget > 0 {
                            if !actor.console_subs.is_empty() {
                                drain_budget.min(50)
                            } else {
                                drain_budget.min(200)
                            }
                        } else if deep_idle {
                            2000
                        } else {
                            200
                        };
                        let quiet_grace_ms = if deep_idle { 2000 } else { 100 };
                        // Keep active shared-worker slices short (20ms) for
                        // sibling fairness, but never truncate `deep_idle`
                        // (2000ms quiet sleep) into a 50Hz spin.
                        let slice_ms = if shared_worker && !deep_idle {
                            base_slice_ms.min(20)
                        } else {
                            base_slice_ms
                        };
                        let slice_start = std::time::Instant::now();
                        let parser_gate = actor.page.inner.parser_gate();
                        let cmd = tokio::select! {
                        biased;
                        cmd = cmd_rx.recv() => match cmd {
                            Some(c) => c,
                            None => break,
                        },
                        _ = async {
                            match parser_gate {
                                Some(gate) => gate.ready().await,
                                None => std::future::pending::<()>().await,
                            }
                        } => {
                            // The blocking head script of a parser-parked
                            // navigation arrived.
                            actor.resume_parked_navigation().await;
                            drain_budget = drain_budget.max(200);
                            continue;
                        },
                        quiescent = actor.page.inner.pump_event_loop_slice_with_grace(slice_ms, quiet_grace_ms) => {
                            let elapsed_ms = (slice_start.elapsed().as_millis() as u64).max(1);
                            let v8_now = actor.page.inner.v8_active_ns();
                            let v8_ran = v8_now != last_v8_active_ns;
                            if v8_ran {
                                last_v8_active_ns = v8_now;
                                shrunk_this_idle = false;
                                idle_ms = 0;
                                #[cfg(feature = "screenshot")]
                                {
                                    layout_idle_ms = 0;
                                }
                            }
                            let realm_before_nav = actor.page.inner.realm_epoch;
                            actor.follow_page_navigation().await;
                            if actor.page.inner.realm_epoch != realm_before_nav {
                                timer_background = 0;
                            }
                            // A document.write outside any command — a
                            // timer's, a promise's — is owed its events the
                            // same way; nobody's reply will carry them.
                            if !actor.console_subs.is_empty() && actor.page.inner.take_pending_write_nav() {
                                actor.console_subs.retain(|sub| sub.send(SessionEvent::WriteNav).is_ok());
                            }
                            drain_console_publish(&mut actor.page, &mut actor.console_ring, &mut actor.console_subs);
                            publish_network(&mut actor.page, &mut actor.net_seen, &mut actor.console_subs);
                            actor.poll_pending_awaits().await;
                            if quiescent {
                                drain_budget = 0;
                            } else {
                                drain_budget = drain_budget.saturating_sub(elapsed_ms.max(slice_ms));
                            }
                            // #278 two-tier idle layout release: Tier 1 (200ms quiet / 1s
                            // backstop) drops heavy per-run layout/geometry/style maps while
                            // keeping CSS parse & DomTree match/style-memo caches warm across
                            // active ~1s timers; Tier 2 (5s deep quiet) releases the rest.
                            #[cfg(feature = "screenshot")]
                            {
                                let async_busy = actor.page.inner.has_pending_async_work();
                                if !v8_ran && !async_busy {
                                    layout_idle_ms = layout_idle_ms.saturating_add(elapsed_ms);
                                } else {
                                    layout_idle_ms = 0;
                                }
                                if diting::env_knobs::layout_release() {
                                    let cmd_idle = last_command_at.elapsed();
                                    if actor.page.inner.has_layout_run_caches() {
                                        layout_parse_idle_since = None;
                                        let seen_at = *layout_cache_seen_at
                                            .get_or_insert_with(std::time::Instant::now);
                                        let quiet_ready = layout_idle_ms >= 200
                                            && cmd_idle >= std::time::Duration::from_millis(200);
                                        let noisy_backstop = cmd_idle
                                            >= std::time::Duration::from_millis(1000)
                                            && seen_at.elapsed()
                                                >= std::time::Duration::from_millis(1000);
                                        if !async_busy && (quiet_ready || noisy_backstop) {
                                            actor.page.inner.release_layout_run();
                                            crate::release_mem::release_to_os();
                                            layout_cache_seen_at = None;
                                            layout_parse_idle_since = Some(std::time::Instant::now());
                                        }
                                    } else {
                                        layout_cache_seen_at = None;
                                        let tier2_wait = std::time::Duration::from_secs(5);
                                        if actor.page.inner.has_layout_parse_caches() {
                                            let idle_since = *layout_parse_idle_since
                                                .get_or_insert_with(std::time::Instant::now);
                                            if !async_busy
                                                && idle_since.elapsed() >= tier2_wait
                                                && cmd_idle >= tier2_wait
                                                && !actor.page.inner.has_recent_layout_solve(tier2_wait)
                                            {
                                                actor.page.inner.release_layout();
                                                crate::release_mem::release_to_os();
                                                layout_parse_idle_since = None;
                                            }
                                        } else {
                                            layout_parse_idle_since = None;
                                        }
                                    }
                                }
                            }
                            // #276 idle shrink: run once per quiet period (~1s
                            // parked) rather than repeating full V8 GC every 1s
                            // forever on quiescent tabs. On a shared worker,
                            // trim per-realm Rust caches immediately while
                            // throttling isolate-wide STW GC across siblings.
                            if drain_budget == 0 && !shrunk_this_idle {
                                idle_ms = idle_ms.saturating_add(elapsed_ms);
                                if idle_ms >= 1000 {
                                    if diting::env_knobs::realm_shrink() {
                                        let run_gc = !shared_worker
                                            || worker_ctx.try_claim_shared_shrink(
                                                std::time::Duration::from_secs(10),
                                            );
                                        actor.page.shrink_js_heap_with_gc(run_gc);
                                    }
                                    crate::release_mem::release_to_os();
                                    shrunk_this_idle = true;
                                    last_v8_active_ns = actor.page.inner.v8_active_ns();
                                }
                            }
                            #[cfg(feature = "screenshot")]
                            if actor.page.band_frame_cache.is_some()
                                && last_command_at.elapsed().as_secs() >= BAND_FRAME_IDLE_EVICT_SECS
                            {
                                actor.page.band_frame_cache = None;
                                crate::release_mem::release_to_os();
                            }
                            if background_after > 0 && actor.pending_awaits.is_empty() {
                                let idle = last_command_at.elapsed().as_secs();
                                let level = if idle >= 2 * background_after {
                                    2
                                } else if idle >= background_after {
                                    1
                                } else {
                                    0
                                };
                                if level != timer_background {
                                    actor.page.set_timer_background(level);
                                    timer_background = level;
                                }
                            }
                            if shared_worker {
                                tokio::task::yield_now().await;
                            }
                            continue;
                        }
                    };
                        cmd
                    };
                    // #66 command probe: a command on a busy-frozen realm
                    // buys the next pump slice at full speed — the dialog
                    // mounts and module loads a click kicks off run in the
                    // idle pump, not in the command handler itself.
                    actor.page.note_command_arrived();
                    if timer_background != 0 {
                        actor.page.set_timer_background(0);
                        timer_background = 0;
                    }
                    let duty_before = actor.page.inner.v8_active_ns();
                    actor.sync_isolate_handle();
                    match cmd {
                        SessionCommand::Navigate {
                            url,
                            wait_until,
                            reply,
                        } => actor.on_navigate(url, wait_until, reply, &mut cmd_rx).await,
                        SessionCommand::InitialNavigation { reply } => actor.on_initial_navigation(reply).await,
                        SessionCommand::NavigateCdp { url, park, reply } => actor.on_navigate_cdp(url, park, reply, &mut cmd_rx).await,
                        SessionCommand::NavigateHistoryCdp { index, reply } => {
                            let realm_before = actor.page.inner.realm_epoch;
                            let had_js = actor.page.inner.has_js();
                            actor.on_navigate_history_cdp(index, reply).await;
                            if actor.page.inner.realm_epoch != realm_before
                                || (had_js && !actor.page.inner.has_js())
                            {
                                #[cfg(feature = "screenshot")]
                                {
                                    actor.page.band_frame_cache = None;
                                }
                                crate::release_mem::release_to_os();
                            }
                        }
                        SessionCommand::NavigationHistory { reply } => actor.on_navigation_history(reply),
                        SessionCommand::SetPreload { scripts, reply } => actor.on_set_preload(scripts, reply).await,
                        SessionCommand::SetNetWatch { rules, reply } => {
                            let armed = actor.page.inner.net_watch.set_rules_json(&rules);
                            let _ = reply.send(Ok(serde_json::json!({ "armed": armed })));
                        }
                        SessionCommand::NetWatchHits { drain, reply } => {
                            actor.page.inner.sync_js_network_events();
                            let hits = if drain {
                                actor.page.inner.net_watch.take_hits_json()
                            } else {
                                actor.page.inner.net_watch.peek_hits_json()
                            };
                            let _ = reply.send(Ok(serde_json::json!({ "hits": hits })));
                        }
                        SessionCommand::SetContent { html, reply } => actor.on_set_content(html, reply).await,
                        SessionCommand::State { reply } => actor.on_state(reply).await,
                        SessionCommand::Snapshot { reply } => actor.on_snapshot(reply).await,
                        SessionCommand::Click { index, reply } => actor.on_click(index, reply).await,
                        SessionCommand::Input { index, text, full_events, reply } => actor.on_input(index, text, full_events, reply).await,
                        SessionCommand::SetFiles { selector, files, reply } => actor.on_set_files(selector, files, reply).await,
                        SessionCommand::ClickXY { x, y, button, click_count, reply } => actor.on_click_xy(x, y, button, click_count, reply).await,
                        SessionCommand::Drag { from_x, from_y, to_x, to_y, steps, delay_ms, humanize, reply } => actor.on_drag(from_x, from_y, to_x, to_y, steps, delay_ms, humanize, reply).await,
                        SessionCommand::Scroll { direction, amount, reply } => actor.on_scroll(direction, amount, reply).await,
                        SessionCommand::GetViewport { reply } => actor.on_get_viewport(reply).await,
                        SessionCommand::Viewport { width, height, mobile, reply } => actor.on_viewport(width, height, mobile, reply).await,
                        SessionCommand::Eval { script, timeout_ms, reply } => actor.on_eval(script, timeout_ms, reply).await,
                        SessionCommand::EvalRemote { script, await_promise, return_by_value, timeout_ms, reply } => actor.on_eval_remote(script, await_promise, return_by_value, timeout_ms, reply).await,
                        SessionCommand::CallOn { args, reply } => actor.on_call_on(args, reply).await,
                        SessionCommand::ReleaseObject { object_id, parts, reply } => actor.on_release_object(object_id, parts, reply).await,
                        SessionCommand::Subscribe { sink, reply } => actor.on_subscribe(sink, reply),
                        SessionCommand::ResponseBody { request_id, reply } => actor.on_response_body(request_id, reply),
                        SessionCommand::StoreResponseBody { request_id, body, content_type, reply } => actor.on_store_response_body(request_id, body, content_type, reply),
                        SessionCommand::RequestPostData { request_id, reply } => actor.on_request_post_data(request_id, reply),
                        SessionCommand::LoadNetworkResource { url, reply } => actor.on_load_network_resource(url, reply).await,
                        SessionCommand::LoadAppManifest { url, reply } => actor.on_load_app_manifest(url, reply).await,
                        SessionCommand::AttachInspector { sink, reply } => {
                            worker_ctx.cordon();
                            actor.on_attach_inspector(sink, reply);
                        }
                        SessionCommand::V8Inspector { call_id, message, reply } => actor.on_v8_inspector(call_id, message, reply),
                        SessionCommand::Emulate { op, reply } => actor.on_emulate(op, reply).await,
                        SessionCommand::Page { op, reply } => actor.on_page_op(op, reply).await,
                        SessionCommand::PageMetrics { reply } => actor.on_page_metrics(reply).await,
                        SessionCommand::CdpCookies { op, reply } => actor.on_cdp_cookies(op, reply),
                        #[cfg(feature = "screenshot")]
                        SessionCommand::SubdocRaster { root_nid, width, height, scale, reply } => {
                            let out = actor
                                .page
                                .inner
                                .subdoc_band_frame_dpr(root_nid, (width, height), scale)
                                .map(|f| (f.width, f.height, f.rgba));
                            let _ = reply.send(Ok(out));
                        }
                        SessionCommand::Url { reply } => actor.on_url(reply).await,
                        SessionCommand::Storage { reply } => actor.on_storage(reply).await,
                        SessionCommand::Console { filter, reply } => actor.on_console(filter, reply).await,
                        SessionCommand::Dialog { action, prompt_text, reply } => actor.on_dialog(action, prompt_text, reply).await,
                        SessionCommand::Cookies { reply } => actor.on_cookies(reply).await,
                        SessionCommand::CookieMeta { reply } => actor.on_cookie_meta(reply).await,
                        SessionCommand::CookieTrace { reply } => actor.on_cookie_trace(reply).await,
                        SessionCommand::Export { reply } => actor.on_export(reply).await,
                        SessionCommand::Network { media_only, include_bodies, include_headers, url_contains, body_max_chars, reply } => actor.on_network(media_only, include_bodies, include_headers, url_contains, body_max_chars, reply).await,
                        SessionCommand::Har { reply } => actor.on_har(reply).await,
                        SessionCommand::Screenshot { width, height, full_page, selector, selector_all, dpr, reply } => actor.on_screenshot(width, height, full_page, selector, selector_all, dpr, reply).await,
                        SessionCommand::Wait { selector, predicate, timeout_ms, reply } => actor.on_wait(selector, predicate, timeout_ms, reply).await,
                        SessionCommand::Challenges { reply } => actor.on_challenges(reply).await,
                        SessionCommand::Verdict { reply } => actor.on_verdict(reply).await,
                        SessionCommand::StartWorkerEval {
                            wid,
                            expr,
                            is_call,
                            args_json,
                            await_promise,
                            reply,
                        } => {
                            let res = match actor.page.inner.js.as_ref() {
                                Some(js) => js.eval_in_worker(
                                    &wid,
                                    expr,
                                    is_call,
                                    args_json,
                                    await_promise,
                                ),
                                None => Err("Page has no live JS runtime".to_string()),
                            };
                            let _ = reply.send(res);
                        }
                        SessionCommand::Close { reply } => {
                            super::pause_eval::clear_session_worker_handles(&actor.session_id);
                            close_reply = Some(reply);
                            break;
                        }
                    }

                    // Flush console logs, page-initiated navigations (form
                    // submit / link click / location / history), and finished
                    // network rows right at the command boundary so polling
                    // clients cannot starve the idle pump arm.
                    if actor.cache_disabled {
                        if let Some(js) = actor.page.inner.js.as_ref() {
                            js.set_cache_disabled(true);
                        }
                    }
                    actor.post_command_flush().await;
                    actor.sync_isolate_handle();
                    // #278 on-demand layout: reset the idle-release clock at
                    // each command boundary so back-to-back RPCs reuse warm
                    // layout/style caches, while any idle stretch >= 200ms
                    // reclaims them (rev-quiet so #189 band frame cache keeps
                    // hitting). DITING_LAYOUT_RELEASE=0 disables release.
                    #[cfg(feature = "screenshot")]
                    {
                        layout_idle_ms = 0;
                        layout_cache_seen_at = None;
                        layout_parse_idle_since = None;
                    }
                    last_command_at = std::time::Instant::now();
                    drain_budget = 1500;
                    idle_ms = 0;
                    shrunk_this_idle = false;
                    last_v8_active_ns = actor.page.inner.v8_active_ns();
                    // 11f duty enforcement on the command path. v8_active_ns
                    // is fed by every poll_event_loop — idle slices AND the
                    // pumping a command's eval/navigation afterlife does —
                    // but the window sampling used to live only in the idle
                    // pump, where a polling client's constantly-preempted
                    // slices starved it: the freeze never tripped and the
                    // burner ran at ~75% indefinitely (the hours-long spin
                    // incident, reproduced). Sample here too — a command
                    // always completes — and once frozen, park three times
                    // what the command consumed: command-driven duty caps
                    // at 25%, so polling can no longer pump the burner for
                    // free. The park comes after the reply, so it costs the
                    // client throughput, never latency on a healthy realm.
                    let duty_spent = actor.page.inner.v8_active_ns().saturating_sub(duty_before);
                    actor.page.inner.track_busy_window();
                    if duty_spent > 0 && actor.page.inner.js_busy_frozen() {
                        tokio::time::sleep(std::time::Duration::from_nanos(duty_spent.saturating_mul(3))).await;
                    }
                    if worker_ctx.active_sessions() > 1 {
                        tokio::task::yield_now().await;
                    }
                }
                drop(actor);
                close_reply
    })
    .await
}

/// The session task's per-session state, one handler method per
/// [`SessionCommand`]. [`run_session_actor_task`] owns the setup and the
/// command loop (pump slices, nav replay, post-command drain); the handlers
/// below own the commands. Each handler destructures the fields it touches,
/// so its body reads exactly like the match arm it used to be.
struct SessionActor {
    session_id: String,
    account: Option<(String, String)>,
    nav_shared: std::sync::Arc<NavFrameShared>,
    page: crate::page::Page,
    /// Replay log: every page-changing action this session took, in order.
    recorder: Vec<RecordedAction>,
    /// Recent page console output, fed by drain_console after every command.
    console_ring: std::collections::VecDeque<Value>,
    /// Who is pushed console calls as they are drained (`Subscribe`).
    console_subs: Vec<tokio::sync::mpsc::UnboundedSender<super::super::commands::SessionEvent>>,
    /// The last request row pushed or claimed (`NetworkEvent::seq`).
    net_seen: u64,
    /// Page budget counter (rate.rs): every page this session walks.
    pages_loaded: u32,
    /// Kept until the next navigation succeeds (#80).
    last_nav_error: Option<String>,
    /// How the failed navigation's request failed, for the face that tells it.
    last_nav_failure: Option<diting::diting_net::NetFailure>,
    /// Origin-gated storage blob waiting for its landing (#141).
    pending_storage: Option<Value>,
    /// Element index → _nid mapping (rebuilt on each /state call).
    element_map: HashMap<usize, ElementRefMeta>,
    /// Commands parked while a navigation owned the page (#193).
    pending_replay: std::collections::VecDeque<SessionCommand>,
    /// CDP `Page.addScriptToEvaluateOnNewDocument` registrations:
    /// (identifier, source). The sources live in the page's registered
    /// document-start group; this is what maps an identifier back to one.
    cdp_init_scripts: Vec<(String, String)>,
    /// Unsettled `Runtime.evaluate` / `Runtime.callFunctionOn` (`awaitPromise: true`)
    /// commands parked off the hot path so concurrent sessions and `Runtime.addBinding`
    /// callbacks continue executing on the actor without deadlocking.
    pending_awaits: Vec<eval_remote::PendingAwait>,
    next_await_id: u64,
    cache_disabled: bool,
    last_registered_realm: Option<i64>,
}

impl Drop for SessionActor {
    fn drop(&mut self) {
        super::pause_eval::clear_pause_handle(&self.session_id);
        super::pause_eval::clear_isolate_handle(&self.session_id);
        super::pause_eval::clear_session_worker_handles(&self.session_id);
    }
}

impl SessionActor {
    /// Report the create-time navigation without repeating it. Session
    /// creation is deliberately fire-and-forget for the HTTP face; CDP's
    /// target contract is stricter and must answer only after the first
    /// document exists. Because commands are processed after that startup
    /// load, this probe is the synchronization point — a plain Navigate
    /// here used to load the same URL a second time and build two V8
    /// realms for one target.
    async fn on_initial_navigation(
        &mut self,
        reply: oneshot::Sender<Result<SessionNavResponse, String>>,
    ) {
        if let Some(err) = self.last_nav_error.clone() {
            let _ = reply.send(Err(err));
            return;
        }
        let url = self.page.url();
        // The title read must not force the deferred blank realm into
        // existence: a live realm may carry a script-mutated title the
        // native document has not re-synced, but a deferred blank has no
        // scripts at all — its title is exactly the native one (empty).
        // Materializing a whole V8 isolate to read "" was the lazy-blank
        // defeat: createTarget waits on this command, so every new target
        // built the blank realm it was meant to skip.
        let title = if self.page.inner.has_js() {
            self.page
                .evaluate_with_timeout("document.title", std::time::Duration::from_secs(5))
                .as_str()
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string())
        } else {
            Some(self.page.inner.title()).filter(|s| !s.is_empty())
        };
        let challenge = crate::har::challenge_kind(&url).map(|s| s.to_string());
        let redirected_from = self.page.inner.navigation_record().redirect_chain.clone();
        let _ = reply.send(Ok(SessionNavResponse {
            url,
            title,
            challenge,
            redirected_from,
            preloads: Vec::new(),
            same_document: false,
            post_load_same_doc: None,
            has_inflight_iframes: false,
            pending_parser_media: Vec::new(),
            parser_parked: false,
        }));
    }

    async fn on_navigate(
        &mut self,
        url: String,
        wait_until: Option<diting::diting_browser::lifecycle::WaitUntil>,
        reply: oneshot::Sender<Result<SessionNavResponse, String>>,
        cmd_rx: &mut mpsc::UnboundedReceiver<SessionCommand>,
    ) {
        let Self {
            page,
            recorder,
            pages_loaded,
            last_nav_error,
            last_nav_failure,
            pending_storage,
            element_map,
            pending_replay,
            nav_shared,
            ..
        } = self;
        // Budget first (local, free), then the per-domain
        // rate gate — same stance as the stateless paths.
        //
        // #193: the load runs to completion inside this
        // arm, but a biased select below keeps answering
        // the command channel while it does. A
        // default-shape screenshot poll is served the
        // pre-navigation frame (Chrome keeps the old
        // frame until the new document commits — a poll
        // that instead hangs behind the load reads as a
        // frozen browser); every other command parks in
        // FIFO and replays after the load lands, in
        // arrival order — the same order the cmd_rx
        // queue gave them before this arm existed.
        let mut nav_deferred: Vec<SessionCommand> = Vec::new();
        let result = match crate::rate::check_page_budget(*pages_loaded)
            .and_then(|_| crate::rate::check_domain(&url))
        {
            Err(reason) => Err(reason),
            Ok(()) => {
                // Document-start group + optional
                // builtin names echoed on the nav
                // response (empty while host
                // auto-mount is off; recipe= still
                // lands via the user group).
                let user = page.inner.user_preload_scripts().to_vec();
                page.inner.set_preload_scripts(user);
                #[cfg(feature = "screenshot")]
                let nav_frame = page.band_frame_cache.clone();
                #[cfg(feature = "screenshot")]
                let nav_frame_url = page.url();
                // #195: publish the pre-navigation state and
                // raise the in-flight flag BEFORE the load
                // starts — from here the V8 thread may sit
                // inside synchronous page JS for seconds,
                // beyond this loop's polling reach (the
                // in-arm serve below still answers while
                // goto awaits the network; the sender side
                // covers the script-held stretch).
                #[cfg(feature = "screenshot")]
                nav_shared.begin(nav_frame_url.clone(), nav_frame.clone());
                // Scoped so the pinned goto (which holds
                // page) drops before the post-landing
                // bookkeeping borrows the page again.
                let engine_wait =
                    wait_until.unwrap_or(diting::diting_browser::lifecycle::WaitUntil::Load);
                let nav_result = {
                    let mut goto = std::pin::pin!(page.goto_with_wait(&url, engine_wait));
                    loop {
                        tokio::select! {
                            biased;
                            r = &mut goto => break r,
                            incoming = cmd_rx.recv() => {
                                match incoming {
                                    None => break Err(crate::error::Error::Navigation("session closed".into())),
                                    Some(SessionCommand::Close { reply }) => {
                                        nav_deferred.push(SessionCommand::Close { reply });
                                        break Err(crate::error::Error::Navigation("session closed".into()));
                                    }
                                    #[cfg(feature = "screenshot")]
                                    Some(SessionCommand::Screenshot { width: None, height: None, full_page: false, selector: None, selector_all: false, dpr, reply }) => {
                                        // Same shape and dpr as the cached frame:
                                        // serve the pre-navigation PNG. Any other
                                        // request (explicit size, full_page,
                                        // selector, different dpr) needs the
                                        // page and parks like everything else.
                                        let scale = crate::session::screenshot::resolve_dpr(dpr);
                                        match nav_frame.as_ref().filter(|f| f.sig.8 == scale) {
                                            Some(f) => {
                                                let _ = reply.send(Ok(crate::session::screenshot::cached_frame_json(&nav_frame_url, f.width, f.height, &f.png)));
                                            }
                                            None => nav_deferred.push(SessionCommand::Screenshot { width: None, height: None, full_page: false, selector: None, selector_all: false, dpr, reply }),
                                        }
                                    }
                                    Some(other) => nav_deferred.push(other),
                                }
                            }
                        }
                    }
                };
                // #195: the load is over (landed or failed)
                // — sender-side old-frame answers stand
                // down; polls go through the channel again.
                nav_shared.end();
                match nav_result {
                    Ok(()) => {
                        if matches!(
                            wait_until,
                            Some(diting::diting_browser::lifecycle::WaitUntil::DomStable)
                        ) {
                            page.inner.wait_dom_stable(0, 15_000).await;
                        }
                        #[cfg(feature = "screenshot")]
                        {
                            page.band_frame_cache = None;
                        }
                        let final_url = page.url();
                        let title = page
                            .evaluate_with_timeout(
                                "document.title",
                                std::time::Duration::from_secs(5),
                            )
                            .as_str()
                            .filter(|s| !s.is_empty())
                            .map(|s| s.to_string());
                        let challenge =
                            crate::har::challenge_kind(&final_url).map(|s| s.to_string());
                        element_map.clear();
                        *pages_loaded += 1;
                        *last_nav_error = None;
                        // A pending origin-gated storage
                        // blob may belong to exactly this
                        // landing (issue #141): the
                        // start_url-less session that
                        // idled on about:blank, or a
                        // login wizard's Navigate to the
                        // captured site.
                        try_inject_storage(page, pending_storage);
                        Ok(SessionNavResponse {
                            url: final_url,
                            title,
                            challenge,
                            redirected_from: page.inner.navigation_record().redirect_chain,
                            preloads: Vec::new(),
                            same_document: false,
                            post_load_same_doc: None,
                            has_inflight_iframes: false,
                            pending_parser_media: Vec::new(),
                            parser_parked: false,
                        })
                    }
                    Err(e) => {
                        let msg = format!("navigation failed: {}", e);
                        *last_nav_error = Some(msg.clone());
                        *last_nav_failure = Some(e.failure());
                        Err(msg)
                    }
                }
            }
        };
        let nav_ok = result.is_ok();
        recorder.push(RecordedAction::Navigate { ok: nav_ok, url });
        let _ = reply.send(result);
        if nav_ok {
            crate::release_mem::release_to_os();
        }
        pending_replay.extend(nav_deferred);
    }

    async fn on_set_preload(
        &mut self,
        scripts: Vec<String>,
        reply: oneshot::Sender<Result<Value, String>>,
    ) {
        let n = scripts.len();
        // The registered group stays on the page. The running group is the
        // same list until the next navigation merges host recipes over it.
        // CDP's document-start registrations ride after these: each channel
        // keeps its own list, the page holds both.
        let mut all = scripts;
        all.extend(
            self.cdp_init_scripts
                .iter()
                .map(|(_, source)| source.clone()),
        );
        self.page.inner.set_user_preload_scripts(all.clone());
        self.page.inner.set_preload_scripts(all);
        let _ = reply.send(Ok(serde_json::json!({
            "count": n,
        })));
    }

    async fn on_set_content(
        &mut self,
        html: String,
        reply: oneshot::Sender<Result<Value, String>>,
    ) {
        let Self {
            page,
            recorder,
            last_nav_error,
            element_map,
            nav_shared,
            ..
        } = self;
        // Local bytes on the same load path as a
        // navigation: base64 data URL (no escaping
        // games with # , % in the HTML), decoded by
        // the nav layer. pages_loaded stays put —
        // nothing walked the network, so the page
        // budget doesn't spend here.
        use base64::{engine::general_purpose::STANDARD, Engine as _};
        let html_bytes = html.len();
        let url = format!("data:text/html;base64,{}", STANDARD.encode(html.as_bytes()));
        let user = page.inner.user_preload_scripts().to_vec();
        page.inner.set_preload_scripts(user);
        // #195: a data: URL parses inline scripts on the
        // same V8 thread — a long script in setContent
        // HTML holds the actor exactly like a network
        // navigation, so publish + flag around it too.
        #[cfg(feature = "screenshot")]
        nav_shared.begin(page.url(), page.band_frame_cache.clone());
        let nav_res = page.goto(&url).await;
        drop(url);
        let result = match nav_res {
            Ok(()) => {
                #[cfg(feature = "screenshot")]
                {
                    page.band_frame_cache = None;
                }
                let title = page
                    .evaluate_with_timeout("document.title", std::time::Duration::from_secs(5))
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string());
                element_map.clear();
                *last_nav_error = None;
                Ok(serde_json::json!({
                    "bytes": html_bytes,
                    "title": title,
                }))
            }
            Err(e) => {
                let msg = format!("setContent failed: {}", e);
                *last_nav_error = Some(msg.clone());
                Err(msg)
            }
        };
        // #195: same stand-down as the Navigate arm.
        nav_shared.end();
        let set_ok = result.is_ok();
        recorder.push(RecordedAction::SetContent {
            ok: set_ok,
            html: truncate_recorded_html(html),
        });
        trim_recorder(recorder);
        let _ = reply.send(result);
        if set_ok {
            crate::release_mem::release_to_os();
        }
    }

    async fn on_state(&mut self, reply: oneshot::Sender<Result<String, String>>) {
        let Self {
            page,
            last_nav_error,
            element_map,
            ..
        } = self;
        element_map.clear();
        let result = extract_indexed_state(page, element_map).map_err(|e| match &last_nav_error {
            // #80: a failed navigation is the likely
            // cause of a non-string extraction (no JS
            // runtime on the fallback page) — say the
            // navigation error instead of a stringness
            // complaint the caller can't act on.
            Some(nav) => format!(
                "{} — the last navigation did not complete, \
                                         the session is on the fallback page \
                                         (state extraction: {})",
                nav, e
            ),
            None => e,
        });
        let _ = reply.send(result);
    }

    async fn on_snapshot(&mut self, reply: oneshot::Sender<Result<serde_json::Value, String>>) {
        let Self {
            page,
            last_nav_error,
            element_map,
            ..
        } = self;
        element_map.clear();
        let result = extract_snapshot(page, element_map).map_err(|e| match &last_nav_error {
            Some(nav) => format!(
                "{} — the last navigation did not complete, \
                                         the session is on the fallback page \
                                         (snapshot extraction: {})",
                nav, e
            ),
            None => e,
        });
        let _ = reply.send(result);
    }

    async fn on_click(
        &mut self,
        index: usize,
        reply: oneshot::Sender<Result<SessionClickResponse, String>>,
    ) {
        let Self {
            page,
            recorder,
            pages_loaded,
            element_map,
            ..
        } = self;
        // A click that changes the page is a page walk and
        // spends the budget; one that only toggles state
        // (a checkbox, a menu) is free.
        let result = match crate::rate::check_page_budget(*pages_loaded) {
            Err(reason) => Err(reason),
            Ok(()) => {
                let before = page.url();
                click_by_index(page, element_map, index)
                    .await
                    .inspect(|resp| {
                        if resp.url != before {
                            *pages_loaded += 1;
                        }
                    })
            }
        };
        recorder.push(RecordedAction::Click {
            index,
            ok: result.is_ok(),
        });
        let _ = reply.send(result);
    }

    async fn on_input(
        &mut self,
        index: usize,
        text: String,
        full_events: bool,
        reply: oneshot::Sender<Result<Value, String>>,
    ) {
        let Self {
            page,
            recorder,
            element_map,
            ..
        } = self;
        let result = input_by_index(page, element_map, index, &text, full_events);
        // A filled Enter can submit the form implicitly
        // (#194) and a change listener can navigate by
        // itself — drain the queued navigation so the
        // next command sees the landing page, same
        // contract as the click path.
        let filled = result
            .as_ref()
            .map(|v| v.get("filled").and_then(Value::as_bool).unwrap_or(false))
            .unwrap_or(false);
        if filled {
            let _ = page.process_pending_navigation().await;
        }
        recorder.push(RecordedAction::Input {
            index,
            text,
            ok: filled,
        });
        let _ = reply.send(result);
    }

    async fn on_set_files(
        &mut self,
        selector: Option<String>,
        files: Vec<Value>,
        reply: oneshot::Sender<Result<Value, String>>,
    ) {
        let Self { page, recorder, .. } = self;
        let result = set_files_by_selector(page, selector.as_deref(), &files);
        recorder.push(RecordedAction::SetFiles {
            selector,
            names: files
                .iter()
                .filter_map(|f| f.get("name").and_then(Value::as_str).map(str::to_owned))
                .collect(),
            ok: result
                .as_ref()
                .map(|v| v.get("set").and_then(Value::as_bool).unwrap_or(false))
                .unwrap_or(false),
        });
        let _ = reply.send(result);
    }

    async fn on_click_xy(
        &mut self,
        x: f64,
        y: f64,
        button: String,
        click_count: u32,
        reply: oneshot::Sender<Result<String, String>>,
    ) {
        let Self {
            page,
            recorder,
            pages_loaded,
            ..
        } = self;
        // A coordinate click can navigate exactly like an
        // indexed one, so it spends the same page budget.
        // #236: an eval error in the dispatch chain IS the
        // result — "coordinates accepted" no longer masquerades
        // as "event chain actually dispatched".
        let result = match crate::rate::check_page_budget(*pages_loaded) {
            Err(reason) => Err(reason),
            Ok(()) => {
                let before = page.url();
                match click_xy(page, x, y, &button, click_count).await {
                    Err(stage) => Err(format!("click dispatch incomplete: {stage}")),
                    Ok(()) => {
                        let _ = page.process_pending_navigation().await;
                        if page.url() != before {
                            *pages_loaded += 1;
                        }
                        Ok(serde_json::json!({
                            "url": page.url(),
                            "x": x,
                            "y": y,
                        })
                        .to_string())
                    }
                }
            }
        };
        recorder.push(RecordedAction::ClickXY {
            x,
            y,
            ok: result.is_ok(),
        });
        let _ = reply.send(result);
    }

    #[allow(clippy::too_many_arguments)] // one arg per drag protocol field
    async fn on_drag(
        &mut self,
        from_x: f64,
        from_y: f64,
        to_x: f64,
        to_y: f64,
        steps: u32,
        delay_ms: u64,
        humanize: bool,
        reply: oneshot::Sender<Result<String, String>>,
    ) {
        let Self {
            page,
            recorder,
            pages_loaded,
            ..
        } = self;
        let steps = steps.clamp(1, 200);
        let delay_ms = delay_ms.min(1000);
        let result = match crate::rate::check_page_budget(*pages_loaded) {
            Err(reason) => Err(reason),
            Ok(()) => {
                let before = page.url();
                match drag_xy(page, from_x, from_y, to_x, to_y, steps, delay_ms, humanize).await {
                    Err(stage) => Err(format!("drag dispatch incomplete: {stage}")),
                    Ok(()) => {
                        let _ = page.process_pending_navigation().await;
                        if page.url() != before {
                            *pages_loaded += 1;
                        }
                        Ok(serde_json::json!({
                            "url": page.url(),
                            "from": {"x": from_x, "y": from_y},
                            "to": {"x": to_x, "y": to_y},
                            "steps": steps,
                            "humanized": humanize,
                        })
                        .to_string())
                    }
                }
            }
        };
        recorder.push(RecordedAction::Drag {
            from_x,
            from_y,
            to_x,
            to_y,
            steps,
        });
        let _ = reply.send(result);
    }

    async fn on_scroll(
        &mut self,
        direction: ScrollDirection,
        amount: u32,
        reply: oneshot::Sender<Result<bool, String>>,
    ) {
        let Self { page, recorder, .. } = self;
        let delta = i64::from(amount).saturating_mul(100).min(1_000_000_000);
        let dy = match direction {
            ScrollDirection::Up => -delta,
            ScrollDirection::Down => delta,
        };
        let js = format!("window.scrollBy(0, {})", dy);
        page.evaluate_with_timeout(&js, crate::page::INTERACTION_EVAL_TIMEOUT);
        recorder.push(RecordedAction::Scroll {
            direction: match direction {
                ScrollDirection::Up => "up".to_string(),
                ScrollDirection::Down => "down".to_string(),
            },
            amount,
        });
        let _ = reply.send(Ok(true));
    }

    #[allow(clippy::type_complexity)] // mirrors viewport_override's tuple
    async fn on_get_viewport(
        &mut self,
        reply: oneshot::Sender<Result<Option<(f32, f32, bool)>, String>>,
    ) {
        let Self { page, .. } = self;
        let _ = reply.send(Ok(page.viewport_override()));
    }

    async fn on_viewport(
        &mut self,
        width: Option<u32>,
        height: Option<u32>,
        mobile: bool,
        reply: oneshot::Sender<Result<Value, String>>,
    ) {
        let Self { page, recorder, .. } = self;
        // Unspecified dimensions keep the current ones
        // (Chrome's setDeviceMetricsOverride rule), so
        // read the live values before overriding.
        let probe = "(function(){return [innerWidth, innerHeight]})()";
        let current = {
            let v = page.evaluate_with_timeout(probe, crate::page::INTERACTION_EVAL_TIMEOUT);
            match (
                v.get(0).and_then(Value::as_f64),
                v.get(1).and_then(Value::as_f64),
            ) {
                (Some(w), Some(h)) if w > 0.0 && h > 0.0 => (w as f32, h as f32),
                _ => (1920.0, 1000.0),
            }
        };
        let w = width.map(|v| v.clamp(1, 16384) as f32).unwrap_or(current.0);
        let h = height
            .map(|v| v.clamp(1, 16384) as f32)
            .unwrap_or(current.1);
        page.set_viewport_override(w, h, mobile, None);
        let val = serde_json::json!({
            "width": w as u32,
            "height": h as u32,
            "mobile": mobile,
        });
        recorder.push(RecordedAction::Viewport {
            width: Some(w as u32),
            height: Some(h as u32),
            mobile,
        });
        let _ = reply.send(Ok(val));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn create_entry() -> RecordedAction {
        RecordedAction::Create {
            url: Some("about:blank".to_string()),
            use_proxy: false,
            cookies: Vec::new(),
            storage: None,
            account: None,
        }
    }

    #[test]
    fn trim_recorder_enforces_entry_and_byte_caps_while_keeping_create() {
        let mut rec = vec![create_entry()];
        for i in 0..(MAX_RECORDER_ENTRIES + 20) {
            rec.push(RecordedAction::Click { index: i, ok: true });
        }
        trim_recorder(&mut rec);
        assert_eq!(rec.len(), MAX_RECORDER_ENTRIES);
        assert!(matches!(rec[0], RecordedAction::Create { .. }));
        assert!(matches!(
            rec.last(),
            Some(RecordedAction::Click { index, .. }) if *index == MAX_RECORDER_ENTRIES + 19
        ));

        let mut big = vec![create_entry()];
        let chunk = "x".repeat(MAX_RECORDED_SET_CONTENT_BYTES);
        for _ in 0..50 {
            big.push(RecordedAction::SetContent {
                html: chunk.clone(),
                ok: true,
            });
        }
        trim_recorder(&mut big);
        assert!(matches!(big[0], RecordedAction::Create { .. }));
        let total: usize = big.iter().skip(1).map(recorded_action_bytes).sum();
        assert!(
            total <= MAX_RECORDER_BYTES,
            "recorder payload bytes {total} exceeded cap {MAX_RECORDER_BYTES}"
        );
        assert!(big.len() > 1, "must retain recent entries within budget");
    }

    #[test]
    fn truncate_recorded_html_preserves_small_and_caps_huge_utf8_safely() {
        let small = "<html><body>hello</body></html>".to_string();
        assert_eq!(truncate_recorded_html(small.clone()), small);

        // 3-byte UTF-8 characters so truncation tests char-boundary safety.
        let huge = "中".repeat(MAX_RECORDED_SET_CONTENT_BYTES);
        let trimmed = truncate_recorded_html(huge);
        assert!(trimmed.contains("<!-- truncated ("));
        assert!(trimmed.len() <= MAX_RECORDED_SET_CONTENT_BYTES + 64);
    }
}
