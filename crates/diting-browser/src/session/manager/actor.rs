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
mod helpers;
mod inspect;
mod live;
mod network;
mod page_op;

use std::collections::HashMap;

use serde_json::Value;
use tokio::sync::oneshot;

use super::super::commands::{
    ScrollDirection, SessionClickResponse, SessionCommand, SessionEvent, SessionNavResponse,
};
use super::super::interact::{
    ElementRefMeta, click_by_index, click_xy, drag_xy, extract_indexed_state, input_by_index,
    set_files_by_selector,
};
use super::super::record::RecordedAction;
use super::super::snapshot::extract_snapshot;
use super::super::state::{NavFrameShared, drain_console_publish, publish_network};
use crate::runtime_pool::{SessionLaunch, WorkerTaskContext, with_active_session};

use helpers::{
    IdleShrinkTrigger, WorkerActiveSessionReg, classify_idle_shrink, parse_storage_seed,
    trim_recorder, truncate_recorded_html,
};
#[cfg(test)]
use helpers::{
    MAX_RECORDED_SET_CONTENT_BYTES, MAX_RECORDER_BYTES, MAX_RECORDER_ENTRIES, recorded_action_bytes,
};
#[cfg(feature = "screenshot")]
use helpers::{
    TIER2_LONG_ASYNC_RECENT_SOLVE_SECS, TIER2_QUIET_WAIT_SECS, should_release_layout_parse,
    should_release_layout_run,
};

/// Evict the cached default-path viewport PNG after this many idle seconds
/// without commands (well above `live.html`'s 5s/10s poll intervals so active
/// viewers keep hitting the cache, while parked tabs reclaim the PNG).
#[cfg(feature = "screenshot")]
const BAND_FRAME_IDLE_EVICT_SECS: u64 = 30;

#[optimize(size)]
pub(crate) async fn run_session_actor_task(
    launch: SessionLaunch,
    worker_ctx: WorkerTaskContext,
) -> Option<oneshot::Sender<()>> {
    let SessionLaunch {
        session_id,
        start_url,
        use_proxy,
        strict_direct,
        cookies,
        cookies_v2,
        storage,
        account,
        cookie_jar,
        http_cache,
        origin_ctx,
        storage_partition,
        proxy_url,
        proxy_bypass_list,
        nav_shared,
        close_requested,
        mut cmd_rx,
    } = launch;
    let actor_gen = super::pause_eval::next_actor_gen();
    let active_slot = std::sync::Arc::clone(worker_ctx.active_session_id());
    let _active_reg = WorkerActiveSessionReg::register(
        session_id.clone(),
        actor_gen,
        std::sync::Arc::clone(&active_slot),
    );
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
                let (browser, persona, account_storage) = match &account {
                    Some((owner, name)) => {
                        let owner_s = owner.clone();
                        let name_s = name.clone();
                        let need_storage = storage.is_none();
                        let (persona, jar, rec_storage) = tokio::task::spawn_blocking(move || {
                            let hint = crate::account::resolve_ua_hint(None);
                            let persona =
                                crate::account::persona_for(&owner_s, &name_s, hint.as_deref());
                            let jar = crate::account::jar_for(&owner_s, &name_s);
                            let rec_storage = if need_storage {
                                crate::account::record_storage(&owner_s, &name_s)
                            } else {
                                None
                            };
                            (persona, jar, rec_storage)
                        })
                        .await
                        .expect("account bootstrap task failed");
                        (
                            crate::server::build_browser_for_account(
                                use_proxy,
                                "",
                                None,
                                jar,
                                Some(persona.user_agent.as_str()),
                            )
                            .expect("failed to build session browser"),
                            Some(persona),
                            rec_storage,
                        )
                    }
                    None => (
                        if proxy_url.is_some()
                            || cookie_jar.is_some()
                            || http_cache.is_some()
                            || origin_ctx.is_some()
                        {
                            crate::server::build_browser_for_context(
                                use_proxy,
                                proxy_url.as_deref(),
                                proxy_bypass_list.as_deref(),
                                cookie_jar,
                                http_cache,
                                origin_ctx,
                            )
                            .expect("failed to build session browser")
                        } else {
                            // Isolate anonymous interactive sessions from the
                            // process-global stateless SHARED_COOKIE_JAR so
                            // concurrent anonymous windows never overwrite each
                            // other's cookies or leak credentials into /fetch.
                            crate::server::build_browser_with_jar(use_proxy, "", None, false)
                                .expect("failed to build session browser")
                        },
                        None,
                        None,
                    ),
                };
                // Storage replay (issue #141): the account record's captured
                // local_storage/session_storage rides along when the caller
                // gave none — cookies alone can't carry a localStorage-token
                // login, so post-restart account sessions used to come back
                // logged out. Explicit caller storage always wins.
                let storage = storage.or(account_storage);
                // Inject cookies before navigation so a session can start
                // already logged-in (cookies gathered from a prior session via
                // the Cookies command, or hand-exported). Mirrors /fetch. When
                // lossless `cookies_v2` is present (all modern snapshots), apply
                // it directly instead of first re-parsing the same set through
                // legacy `inject_cookies` line-by-line.
                if !cookies_v2.is_empty() {
                    browser.cookie_jar().set_cookies_from_cdp_checked(cookies_v2);
                } else if !cookies.is_empty() {
                    let target = start_url.as_deref().unwrap_or("");
                    crate::server::inject_cookies(&browser, &cookies, target);
                }
                let mut page = browser.new_page().await.expect("failed to create session page");
                if strict_direct && !use_proxy && proxy_url.is_none() {
                    page.inner.http_client.set_disable_auto_proxy(true);
                }
                let resp_capture = super::super::state::ResponseMetaRing::default();
                {
                    let cap = resp_capture.clone();
                    page.inner.on_response(std::sync::Arc::new(move |_req, resp| {
                        let raw_body = (!resp.body.is_empty()
                            && resp.body.len() <= 2 * 1024 * 1024
                            && !resp.body.is_ascii())
                        .then(|| resp.body.clone());
                        cap.push(resp.url.as_str(), resp.status, resp.from_cache, raw_body);
                    }));
                }
                // An interactive session paints, hits, and reads real rects.
                page.inner
                    .set_layout_policy(diting::diting_browser::LayoutPolicy::OnDemand);

                // Stage initial localStorage/sessionStorage BEFORE `page.goto`
                // so `Page::init_js` injects them before the first `<script>`
                // runs — otherwise SPA auth guards see empty sessionStorage on
                // boot and bounce to the login page. Origin-gated (#141): a
                // start_url-less session sitting on about:blank keeps the seed
                // pending until the matching origin commits.
                if let Some(ref blob) = storage {
                    let (origin, ls, ss) = parse_storage_seed(blob);
                    page.inner.set_pending_initial_storage(origin, ls, ss);
                }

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
                nav_shared.set_live_url(&page.url());
                crate::release_mem::release_to_os();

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
                let mut rust_trimmed_this_idle = false;
                let mut last_shrink_at: Option<std::time::Instant> = None;
                let session_started_at = std::time::Instant::now();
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
                #[cfg(feature = "screenshot")]
                let mut last_screenshot_at: Option<std::time::Instant> = None;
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
                    actor_gen,
                    account,
                    nav_shared,
                    page,
                    recorder,
                    console_ring,
                    console_subs: Vec::new(),
                    net_seen: 0,
                    resp_capture,
                    pages_loaded,
                    last_nav_error,
                    last_nav_failure: None,
                    element_map,
                    pending_replay,
                    cdp_init_scripts: Vec::new(),
                    pending_awaits: Vec::new(),
                    next_await_id: 1,
                    cache_disabled: false,
                    touch_emulated: false,
                    last_registered_realm: None,
                    #[cfg(feature = "screenshot")]
                    live_stream: live::LiveStreamState::default(),
                    close_requested,
                };
                actor.sync_isolate_handle();
                let mut close_reply: Option<oneshot::Sender<()>> = None;
                // Brief grace window after `DispatchInput` queues a navigation
                // so Playwright's immediate post-click `Runtime.callFunctionOn`
                // interceptor teardown (`(h) => h.stop()`), `Runtime.releaseObject`,
                // and `Page.enable` barrier execute on the outgoing document
                // instead of stalling behind a slow HTTP nav. Tuple is
                // `(deadline, allow_one_call_on)`: at most one `CallOn` (plus
                // handle releases) slips through before navigation flushes.
                let mut deferred_input_nav: Option<(std::time::Instant, bool)> = None;
                loop {
                    if actor.close_requested.load(std::sync::atomic::Ordering::Acquire) {
                        while let Some(queued) = actor.pending_replay.pop_front() {
                            if let SessionCommand::Close { reply } = queued {
                                close_reply = Some(reply);
                                break;
                            }
                        }
                        if close_reply.is_none() {
                            while let Ok(queued) = cmd_rx.try_recv() {
                                if let SessionCommand::Close { reply } = queued {
                                    close_reply = Some(reply);
                                    break;
                                }
                            }
                        }
                        actor.page.inner.set_preload_scripts(Vec::new());
                        actor.pending_replay.clear();
                        super::pause_eval::clear_session_worker_handles_if_gen(
                            &actor.session_id,
                            actor.actor_gen,
                        );
                        break;
                    }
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
                            session = %actor.session_id,
                            url = %actor.page.url(),
                            "realm dropped: heap guard struck 3 times — isolate cordoned, session quarantined for dedicated worker on revive"
                        );
                        crate::runtime_pool::quarantine_session_for_dedicated_worker(&actor.session_id);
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
                        let parser_media_gate = actor.page.inner.parser_media_gate();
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
                        _ = async {
                            match parser_media_gate {
                                Some(gate) => gate.ready().await,
                                None => std::future::pending::<()>().await,
                            }
                        } => {
                            actor.finish_parser_media().await;
                            drain_budget = drain_budget.max(200);
                            continue;
                        },
                        _ = async {
                            match deferred_input_nav {
                                Some((deadline, _)) => tokio::time::sleep_until(deadline.into()).await,
                                None => std::future::pending::<()>().await,
                            }
                        } => {
                            deferred_input_nav = None;
                            actor.follow_page_navigation().await;
                            actor.sync_isolate_handle();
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
                                rust_trimmed_this_idle = false;
                                idle_ms = 0;
                                #[cfg(feature = "screenshot")]
                                {
                                    layout_idle_ms = 0;
                                }
                            }
                            let realm_before_nav = actor.page.inner.realm_epoch;
                            actor.follow_page_navigation().await;
                            if v8_ran {
                                actor.sync_live_url_after_v8();
                            }
                            if actor.page.inner.realm_epoch != realm_before_nav {
                                timer_background = 0;
                                actor.nav_shared.set_timer_background(0);
                            }
                            // A document.write outside any command — a
                            // timer's, a promise's — is owed its events the
                            // same way; nobody's reply will carry them.
                            if !actor.console_subs.is_empty() && actor.page.inner.take_pending_write_nav() {
                                actor.console_subs.retain(|sub| {
                                    super::super::state::try_publish_event(
                                        sub,
                                        SessionEvent::WriteNav,
                                    )
                                });
                            }
                            drain_console_publish(&mut actor.page, &mut actor.console_ring, &mut actor.console_subs);
                            publish_network(&mut actor.page, &mut actor.net_seen, &mut actor.console_subs, Some(&actor.resp_capture));
                            actor.poll_pending_awaits().await;
                            if quiescent {
                                drain_budget = 0;
                            } else {
                                drain_budget = drain_budget.saturating_sub(elapsed_ms.max(slice_ms));
                            }
                            let cmd_idle = last_command_at.elapsed();
                            // #278 two-tier idle layout release: Tier 1 (200ms quiet / 1s
                            // noisy backstop / 5s long-poll backstop) drops heavy per-run
                            // layout/geometry/style maps AND decoded RGBA8 pixel buffers
                            // while keeping CSS parse, image dimensions, and DomTree
                            // match/style-memo caches warm across active ~1s timers;
                            // Tier 2 (5s deep quiet / 30s long-poll backstop) releases
                            // the rest.
                            #[cfg(feature = "screenshot")]
                            {
                                let async_busy = actor.page.inner.has_pending_async_work();
                                if !v8_ran && !async_busy {
                                    layout_idle_ms = layout_idle_ms.saturating_add(elapsed_ms);
                                } else {
                                    layout_idle_ms = 0;
                                }
                                if diting::env_knobs::layout_release() {
                                    let release_idle = last_screenshot_at
                                        .map_or(cmd_idle, |t| cmd_idle.min(t.elapsed()));
                                    if actor.page.inner.has_layout_run_caches() {
                                        layout_parse_idle_since = None;
                                        let seen_at = *layout_cache_seen_at
                                            .get_or_insert_with(std::time::Instant::now);
                                        if should_release_layout_run(
                                            async_busy,
                                            layout_idle_ms,
                                            release_idle,
                                            seen_at.elapsed(),
                                        ) {
                                            actor.page.inner.release_layout_run();
                                            crate::release_mem::release_to_os();
                                            layout_cache_seen_at = None;
                                            layout_parse_idle_since = Some(std::time::Instant::now());
                                        }
                                    } else {
                                        layout_cache_seen_at = None;
                                        if actor.page.inner.has_layout_parse_caches() {
                                            let idle_since = *layout_parse_idle_since
                                                .get_or_insert_with(std::time::Instant::now);
                                            let had_recent_5s = actor.page.inner.has_recent_layout_solve(
                                                std::time::Duration::from_secs(TIER2_QUIET_WAIT_SECS),
                                            );
                                            let had_recent_15s = actor.page.inner.has_recent_layout_solve(
                                                std::time::Duration::from_secs(
                                                    TIER2_LONG_ASYNC_RECENT_SOLVE_SECS,
                                                ),
                                            );
                                            if should_release_layout_parse(
                                                async_busy,
                                                idle_since.elapsed(),
                                                cmd_idle,
                                                had_recent_5s,
                                                had_recent_15s,
                                            ) {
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
                            // parked) rather than repeating full V8 GC forever
                            // on quiescent tabs, plus a low-frequency noisy-page
                            // backstop so `<1s` heartbeat timers cannot starve
                            // V8 GC and Rust cache trimming. On a shared worker,
                            // trim per-realm Rust caches immediately while
                            // throttling isolate-wide STW GC across siblings.
                            if drain_budget == 0 && !shrunk_this_idle {
                                if !v8_ran {
                                    idle_ms = idle_ms.saturating_add(elapsed_ms);
                                }
                                let trigger = classify_idle_shrink(
                                    drain_budget,
                                    shrunk_this_idle,
                                    idle_ms,
                                    cmd_idle,
                                    last_shrink_at.map(|t| t.elapsed()),
                                    session_started_at.elapsed(),
                                );
                                if trigger != IdleShrinkTrigger::None {
                                    let mut ran_gc = true;
                                    if diting::env_knobs::realm_shrink() {
                                        let run_gc = !shared_worker
                                            || worker_ctx.try_claim_shared_shrink(
                                                std::time::Duration::from_secs(10),
                                            );
                                        ran_gc = run_gc;
                                        if run_gc
                                            || !rust_trimmed_this_idle
                                            || trigger != IdleShrinkTrigger::Quiet
                                        {
                                            actor.page.shrink_js_heap_with_gc(run_gc);
                                            crate::release_mem::release_to_os();
                                            if trigger == IdleShrinkTrigger::Quiet {
                                                rust_trimmed_this_idle = true;
                                            }
                                        }
                                    } else {
                                        crate::release_mem::release_to_os();
                                    }
                                    if ran_gc {
                                        last_shrink_at = Some(std::time::Instant::now());
                                    }
                                    idle_ms = 0;
                                    // Only seal `shrunk_this_idle` once isolate GC actually
                                    // ran; a sibling throttled on a shared worker retries on
                                    // the next quiet window instead of permanently skipping GC.
                                    if trigger == IdleShrinkTrigger::Quiet && ran_gc {
                                        shrunk_this_idle = true;
                                    }
                                    last_v8_active_ns = actor.page.inner.v8_active_ns();
                                }
                            }
                            #[cfg(feature = "screenshot")]
                            if (actor.page.band_frame_cache.is_some()
                                || actor.live_stream.has_buffers())
                                && last_screenshot_at
                                    .map_or(last_command_at, |t| t.max(last_command_at))
                                    .elapsed()
                                    .as_secs()
                                    >= BAND_FRAME_IDLE_EVICT_SECS
                            {
                                actor.page.band_frame_cache = None;
                                actor.live_stream.clear_buffers();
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
                                    actor.nav_shared.set_timer_background(level);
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
                    // Passive reads clear cancelled-pump host_wait only; working
                    // commands arm the #66 probe and lift background timer throttling.
                    let is_dispatch_input = matches!(cmd, SessionCommand::DispatchInput { .. });
                    let is_release_obj = matches!(cmd, SessionCommand::ReleaseObject { .. });
                    let is_call_on = matches!(
                        cmd,
                        SessionCommand::CallOn { .. } | SessionCommand::CallOnPrivileged { .. }
                    );
                    let mut keep_deferred_nav = false;
                    if let Some((deadline, allow_one_call_on)) = deferred_input_nav {
                        if is_release_obj {
                            keep_deferred_nav = true;
                        } else if is_call_on && allow_one_call_on {
                            deferred_input_nav = Some((deadline, false));
                            keep_deferred_nav = true;
                        } else {
                            deferred_input_nav = None;
                            actor.follow_page_navigation().await;
                            actor.sync_isolate_handle();
                        }
                    }
                    let passive_read = cmd.is_passive_read();
                    #[cfg(feature = "screenshot")]
                    let is_screenshot = matches!(
                        cmd,
                        SessionCommand::Screenshot { .. }
                            | SessionCommand::CaptureRgba { .. }
                            | SessionCommand::LiveFrameDiff { .. }
                    );
                    if passive_read {
                        actor.page.clear_host_wait();
                    } else {
                        actor.page.note_command_arrived();
                        if timer_background != 0 {
                            actor.page.set_timer_background(0);
                            timer_background = 0;
                            actor.nav_shared.set_timer_background(0);
                        }
                    }
                    let duty_before = actor.page.inner.v8_active_ns();
                    actor.sync_isolate_handle();
                    match cmd {
                        SessionCommand::Navigate {
                            url,
                            wait_until,
                            reply,
                        } => {
                            actor
                                .on_navigate_opts(url, wait_until, None, None, None, reply, &mut cmd_rx)
                                .await
                        }
                        SessionCommand::InitialNavigation { reply } => actor.on_initial_navigation(reply).await,
                        SessionCommand::NavigateCdp { url, park, reply } => {
                            actor
                                .on_navigate_cdp_opts(url, park, None, None, None, reply, &mut cmd_rx)
                                .await
                        }
                        SessionCommand::NavigateCdpOpts {
                            url,
                            park,
                            method,
                            body,
                            initiator_url,
                            reply,
                        } => {
                            actor
                                .on_navigate_cdp_opts(
                                    url,
                                    park,
                                    method,
                                    body,
                                    initiator_url,
                                    reply,
                                    &mut cmd_rx,
                                )
                                .await
                        }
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
                        SessionCommand::ClickXY { x, y, button, click_count, reply } => actor.on_click_xy(x, y, button, click_count, None, reply).await,
                        SessionCommand::ClickXYTouch { x, y, button, click_count, touch, reply } => actor.on_click_xy(x, y, button, click_count, touch, reply).await,
                        SessionCommand::Drag { from_x, from_y, to_x, to_y, steps, delay_ms, humanize, points, reply } => actor.on_drag(from_x, from_y, to_x, to_y, steps, delay_ms, humanize, points, reply).await,
                        SessionCommand::Scroll { direction, amount, reply } => {
                            let mag = (f64::from(amount) * 100.0).min(1e9);
                            let dy = match direction { ScrollDirection::Up => -mag, ScrollDirection::Down => mag };
                            actor.on_scroll(0.0, dy, None, None, None, direction, amount, reply).await
                        }
                        SessionCommand::ScrollTarget { dx, dy, x, y, selector, direction, amount, reply } => {
                            actor.on_scroll(dx, dy, x, y, selector, direction, amount, reply).await
                        }
                        SessionCommand::Viewport { width, height, mobile, reply } => actor.on_viewport(width, height, mobile, reply).await,
                        SessionCommand::Eval { script, timeout_ms, reply } => actor.on_eval(script, timeout_ms, false, reply).await,
                        SessionCommand::EvalPrivileged { script, timeout_ms, reply } => actor.on_eval(script, timeout_ms, true, reply).await,
                        SessionCommand::EvalRemote { script, await_promise, return_by_value, timeout_ms, reply } => actor.on_eval_remote(script, await_promise, return_by_value, timeout_ms, false, reply).await,
                        SessionCommand::EvalRemotePrivileged { script, await_promise, return_by_value, timeout_ms, reply } => actor.on_eval_remote(script, await_promise, return_by_value, timeout_ms, true, reply).await,
                        SessionCommand::CallOn { args, reply } => actor.on_call_on(args, false, reply).await,
                        SessionCommand::CallOnPrivileged { args, reply } => actor.on_call_on(args, true, reply).await,
                        SessionCommand::ReleaseObject { object_id, parts, reply } => actor.on_release_object(object_id, parts, reply).await,
                        SessionCommand::Subscribe { sink, reply } => actor.on_subscribe(sink, reply),
                        SessionCommand::ResponseBody { request_id, reply } => actor.on_response_body(request_id, reply),
                        SessionCommand::FetchBlockingStylesheet { url, reply } => actor.on_fetch_blocking_stylesheet(url, reply).await,
                        SessionCommand::RequestPostData { request_id, reply } => actor.on_request_post_data(request_id, reply),
                        SessionCommand::LoadNetworkResource { url, reply } => actor.on_load_network_resource(url, reply).await,
                        SessionCommand::LoadAppManifest { url, reply } => actor.on_load_app_manifest(url, reply).await,
                        SessionCommand::AttachInspector { sink, reply } => {
                            worker_ctx.cordon();
                            actor.on_attach_inspector(sink, reply);
                        }
                        SessionCommand::V8Inspector { call_id, message, reply } => {
                            if worker_ctx.active_sessions() > 1
                                && (message.contains("\"Debugger.pause\"")
                                    || message.contains("\"Debugger.setBreakpoint")
                                    || message.contains("\"Debugger.setInstrumentationBreakpoint\""))
                            {
                                let _ = reply.send(Err(
                                    "Debugger pause/breakpoint refused while sibling sessions share this V8 isolate"
                                        .to_string(),
                                ));
                            } else {
                                actor.on_v8_inspector(call_id, message, reply);
                            }
                        }
                        SessionCommand::Emulate { op, reply } => {
                            if let super::super::commands::EmulateOp::TouchEmulation { enabled, .. } = &op {
                                actor.touch_emulated = *enabled;
                            }
                            actor.on_emulate(op, reply).await
                        }
                        SessionCommand::Page { op, reply } => actor.on_page_op(op, reply).await,
                        SessionCommand::Accessibility { req, reply } => actor.on_accessibility(*req, reply),
                        SessionCommand::DispatchInput { op, timeout_ms, reply } => actor.on_dispatch_input(*op, timeout_ms, reply).await,
                        SessionCommand::LiveInput { op, reply } => actor.on_live_input(op, reply).await,
                        SessionCommand::LiveFrameDiff { reset, reply } => actor.on_live_frame_diff(reset, reply).await,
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
                        #[cfg(feature = "screenshot")]
                        SessionCommand::CaptureRgba { full_page, scale, clip, reply } => {
                            actor.on_capture_rgba(full_page, scale, clip, reply).await
                        }
                        #[cfg(all(feature = "screenshot", feature = "authoring"))]
                        SessionCommand::PrintToPdf {
                            paper_w_in,
                            paper_h_in,
                            margin_top,
                            margin_bottom,
                            margin_left,
                            margin_right,
                            scale,
                            page_ranges,
                            reply,
                        } => {
                            actor
                                .on_print_to_pdf(
                                    paper_w_in,
                                    paper_h_in,
                                    margin_top,
                                    margin_bottom,
                                    margin_left,
                                    margin_right,
                                    scale,
                                    page_ranges,
                                    reply,
                                )
                                .await
                        }
                        SessionCommand::Wait { selector, predicate, timeout_ms, reply } => actor.on_wait(selector, predicate, timeout_ms, reply).await,
                        SessionCommand::Challenges { reply } => actor.on_challenges(reply).await,
                        SessionCommand::Verdict { reply } => actor.on_verdict(reply).await,
                        SessionCommand::LoginSnapshot { reply } => actor.on_login_snapshot(reply),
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
                            actor.page.inner.set_preload_scripts(Vec::new());
                            actor.pending_replay.clear();
                            super::pause_eval::clear_session_worker_handles(&actor.session_id);
                            close_reply = Some(reply);
                            break;
                        }
                    }

                    // Flush console logs, page-initiated navigations (form
                    // submit / link click / location / history), and finished
                    // network rows right at the command boundary so polling
                    // clients cannot starve the idle pump arm.
                    if actor.cache_disabled
                        && let Some(js) = actor.page.inner.js.as_ref() {
                            js.set_cache_disabled(true);
                        }
                    if is_dispatch_input
                        && (actor.page.inner.has_pending_navigation()
                            || actor.page.inner.has_pending_history_jump())
                    {
                        deferred_input_nav = Some((
                            std::time::Instant::now() + std::time::Duration::from_millis(25),
                            true,
                        ));
                        actor.post_command_flush_no_nav().await;
                    } else if keep_deferred_nav && deferred_input_nav.is_some() {
                        actor.post_command_flush_no_nav().await;
                    } else {
                        actor.post_command_flush().await;
                    }
                    actor.sync_isolate_handle();
                    if passive_read {
                        #[cfg(feature = "screenshot")]
                        if is_screenshot {
                            last_screenshot_at = Some(std::time::Instant::now());
                            layout_idle_ms = 0;
                            layout_cache_seen_at = None;
                        }
                    } else {
                        // #278 on-demand layout: reset idle clocks only for working commands.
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
                        rust_trimmed_this_idle = false;
                    }
                    last_v8_active_ns = actor.page.inner.v8_active_ns();
                    // 11f duty enforcement on the command path: sample busy window
                    // here and park 3× duty_spent when frozen so polling caps at 25%.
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
    console_subs: Vec<tokio::sync::mpsc::Sender<super::super::commands::SessionEvent>>,
    /// The last request row pushed or claimed (`NetworkEvent::seq`).
    net_seen: u64,
    /// Passive `on_response` metadata ring (`from_cache` + lossless raw bytes).
    resp_capture: super::super::state::ResponseMetaRing,
    /// Page budget counter (rate.rs): every page this session walks.
    pages_loaded: u32,
    /// Kept until the next navigation succeeds (#80).
    last_nav_error: Option<String>,
    /// How the failed navigation's request failed, for the face that tells it.
    last_nav_failure: Option<diting::diting_net::NetFailure>,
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
    touch_emulated: bool,
    last_registered_realm: Option<i64>,
    #[cfg(feature = "screenshot")]
    live_stream: live::LiveStreamState,
    actor_gen: u64,
    close_requested: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl Drop for SessionActor {
    fn drop(&mut self) {
        super::pause_eval::clear_pause_handle_if_gen(&self.session_id, self.actor_gen);
        super::pause_eval::clear_isolate_handle_if_gen(&self.session_id, self.actor_gen);
        super::pause_eval::clear_session_worker_handles_if_gen(&self.session_id, self.actor_gen);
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
            has_pending_parser_media: false,
            parser_parked: false,
        }));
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
        use base64::{Engine as _, engine::general_purpose::STANDARD};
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
        nav_shared.set_live_url(&page.url());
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
        touch: Option<bool>,
        reply: oneshot::Sender<Result<String, String>>,
    ) {
        let Self {
            page,
            recorder,
            pages_loaded,
            touch_emulated,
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
                match click_xy(page, x, y, &button, click_count, touch, *touch_emulated).await {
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
        points: Vec<super::super::commands::DragWaypoint>,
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
        let replayed = points.len();
        let result = match crate::rate::check_page_budget(*pages_loaded) {
            Err(reason) => Err(reason),
            Ok(()) => {
                let before = page.url();
                match drag_xy(
                    page, from_x, from_y, to_x, to_y, steps, delay_ms, humanize, &points,
                )
                .await
                {
                    Err(stage) => Err(format!("drag dispatch incomplete: {stage}")),
                    Ok(()) => {
                        let _ = page.process_pending_navigation().await;
                        if page.url() != before {
                            *pages_loaded += 1;
                        }
                        let mut body = serde_json::json!({
                            "url": page.url(),
                            "from": {"x": from_x, "y": from_y},
                            "to": {"x": to_x, "y": to_y},
                            "steps": if replayed > 0 { replayed as u32 } else { steps },
                            "humanized": humanize,
                        });
                        if replayed > 0 {
                            body["replayed_points"] = serde_json::json!(replayed);
                        }
                        Ok(body.to_string())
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

    #[allow(clippy::too_many_arguments)]
    async fn on_scroll(
        &mut self,
        dx: f64,
        dy: f64,
        x: Option<f64>,
        y: Option<f64>,
        selector: Option<String>,
        direction: ScrollDirection,
        amount: u32,
        reply: oneshot::Sender<Result<bool, String>>,
    ) {
        let Self { page, recorder, .. } = self;
        let res = super::super::interact_actions::scroll_page(page, dx, dy, x, y, selector);
        recorder.push(RecordedAction::Scroll {
            direction: match direction {
                ScrollDirection::Up => "up".to_string(),
                ScrollDirection::Down => "down".to_string(),
            },
            amount,
        });
        let _ = reply.send(res);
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

    #[test]
    fn classify_idle_shrink_covers_quiet_noisy_and_polled_backstops() {
        use std::time::Duration;

        // Drain still active or already shrunk during this quiet stretch -> never fire.
        assert_eq!(
            classify_idle_shrink(
                200,
                false,
                2000,
                Duration::from_secs(60),
                None,
                Duration::from_secs(120),
            ),
            IdleShrinkTrigger::None
        );
        assert_eq!(
            classify_idle_shrink(
                0,
                true,
                2000,
                Duration::from_secs(60),
                None,
                Duration::from_secs(120),
            ),
            IdleShrinkTrigger::None
        );

        // Quiet path fires as soon as uninterrupted V8 silence reaches 1000ms.
        assert_eq!(
            classify_idle_shrink(
                0,
                false,
                1000,
                Duration::from_secs(2),
                Some(Duration::from_secs(2)),
                Duration::from_secs(10),
            ),
            IdleShrinkTrigger::Quiet
        );

        // Noisy tab (idle_ms kept at 0 by <1s heartbeat timers): stays off before 15s,
        // fires first backstop at 15s, respects 30s cooldown, then re-fires at >=30s.
        assert_eq!(
            classify_idle_shrink(
                0,
                false,
                0,
                Duration::from_secs(14),
                None,
                Duration::from_secs(14),
            ),
            IdleShrinkTrigger::None
        );
        assert_eq!(
            classify_idle_shrink(
                0,
                false,
                0,
                Duration::from_secs(15),
                None,
                Duration::from_secs(15),
            ),
            IdleShrinkTrigger::NoisyBackstop
        );
        assert_eq!(
            classify_idle_shrink(
                0,
                false,
                0,
                Duration::from_secs(20),
                Some(Duration::from_secs(29)),
                Duration::from_secs(50),
            ),
            IdleShrinkTrigger::None
        );
        assert_eq!(
            classify_idle_shrink(
                0,
                false,
                0,
                Duration::from_secs(20),
                Some(Duration::from_secs(30)),
                Duration::from_secs(50),
            ),
            IdleShrinkTrigger::NoisyBackstop
        );

        // Continuously polled noisy tab (agent polls every 10s so cmd_idle < 15s):
        // waits for 60s since session start / previous shrink AND a >=3s command gap.
        assert_eq!(
            classify_idle_shrink(
                0,
                false,
                0,
                Duration::from_secs(2),
                None,
                Duration::from_secs(65),
            ),
            IdleShrinkTrigger::None
        );
        assert_eq!(
            classify_idle_shrink(
                0,
                false,
                0,
                Duration::from_secs(3),
                None,
                Duration::from_secs(59),
            ),
            IdleShrinkTrigger::None
        );
        assert_eq!(
            classify_idle_shrink(
                0,
                false,
                0,
                Duration::from_secs(3),
                None,
                Duration::from_secs(60),
            ),
            IdleShrinkTrigger::NoisyBackstop
        );
        assert_eq!(
            classify_idle_shrink(
                0,
                false,
                0,
                Duration::from_secs(4),
                Some(Duration::from_secs(59)),
                Duration::from_secs(125),
            ),
            IdleShrinkTrigger::None
        );
        assert_eq!(
            classify_idle_shrink(
                0,
                false,
                0,
                Duration::from_secs(4),
                Some(Duration::from_secs(60)),
                Duration::from_secs(125),
            ),
            IdleShrinkTrigger::NoisyBackstop
        );
    }

    #[cfg(feature = "screenshot")]
    #[test]
    fn layout_release_policies_break_long_poll_async_starvation() {
        use std::time::Duration;

        // Tier 1 normal quiet (200ms) and noisy backstop (1s).
        assert!(!should_release_layout_run(
            false,
            199,
            Duration::from_millis(200),
            Duration::from_millis(200),
        ));
        assert!(should_release_layout_run(
            false,
            200,
            Duration::from_millis(200),
            Duration::from_millis(200),
        ));
        assert!(should_release_layout_run(
            false,
            0,
            Duration::from_millis(1000),
            Duration::from_millis(1000),
        ));

        // Tier 1 with hanging long-poll request (`async_busy == true`):
        // stays warm through short bursts (<5s), then drops layout + RGBA at 5s.
        assert!(!should_release_layout_run(
            true,
            0,
            Duration::from_secs(4),
            Duration::from_secs(4),
        ));
        assert!(should_release_layout_run(
            true,
            0,
            Duration::from_secs(5),
            Duration::from_secs(5),
        ));

        // Tier 2 normal vs long-poll async backstop.
        assert!(should_release_layout_parse(
            false,
            Duration::from_secs(5),
            Duration::from_secs(5),
            false,
            false,
        ));
        assert!(!should_release_layout_parse(
            false,
            Duration::from_secs(5),
            Duration::from_secs(5),
            true,
            true,
        ));
        assert!(!should_release_layout_parse(
            true,
            Duration::from_secs(29),
            Duration::from_secs(29),
            false,
            false,
        ));
        assert!(!should_release_layout_parse(
            true,
            Duration::from_secs(30),
            Duration::from_secs(30),
            false,
            true,
        ));
        assert!(should_release_layout_parse(
            true,
            Duration::from_secs(30),
            Duration::from_secs(30),
            false,
            false,
        ));
    }
}
