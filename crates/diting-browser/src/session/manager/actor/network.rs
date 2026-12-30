//! `SessionCommand::NavigateCdp` and `Subscribe` on the session thread —
//! the pieces of the page's own request and console traffic a face tells
//! on its own terms. Split from actor.rs for the god-file cap.

use diting::diting_net::NetFailure;
use serde_json::json;
use tokio::sync::{mpsc, oneshot};

use super::super::super::commands::{
    NavigateCdpReply, PageNavigation, SameDocumentKind, SessionCommand, SessionEvent,
    SessionNavResponse,
};
use super::super::super::interact::merge_dom_candidates;
use super::SessionActor;

/// A script-initiated request older than this is not "slow", it is hung —
/// every transport the engine rides carries a 30s read timeout and a 120s
/// sync-XHR cap, so a 13-minute in-flight entry (the #203 taobao submit
/// shape) means the completion never reached JS at all. `hung: true` tells
/// the reading agent that waiting longer is pointless and the page's own
/// handler will never fire — the honest signal before a re-issue decision.
const HUNG_INFLIGHT_AFTER_MS: u64 = 300_000;

/// One `in_flight` row for the Network payload: url/method/age, plus the
/// `hung` verdict once the age crosses [`HUNG_INFLIGHT_AFTER_MS`].
fn in_flight_row(f: &diting::diting_net::InFlightScripted, now_ms: u64) -> serde_json::Value {
    let age_ms = now_ms.saturating_sub(f.dispatched_at_ms);
    json!({
        "url": f.url,
        "method": f.method,
        "age_ms": age_ms,
        "hung": age_ms >= HUNG_INFLIGHT_AFTER_MS,
    })
}

/// Publish `js`'s `(IsolateHandle, active_js, cdp_terminated, inspector)` and
/// worker isolate hook into `ISOLATE_INTERRUPTS` immediately upon realm mount
/// (called both from `Page::init_js`'s `on_isolate_ready` hook and lazily from
/// `SessionActor::sync_isolate_handle`).
pub(super) fn register_runtime_isolate_handle(
    session_id: &str,
    actor_gen: u64,
    nav_shared: &super::super::super::state::NavFrameShared,
    js: &mut diting::diting_js::runtime::JsRuntime,
) -> i64 {
    let realm_id = js.realm_id();
    nav_shared.set_realm_id(js.vm_realm_id());
    super::super::pause_eval::clear_session_worker_handles_if_gen(session_id, actor_gen);
    let (handle, active_js, cdp_terminated) = js.isolate_interrupt_state();
    let inspector = js.inspector_interrupt_handle();
    super::super::pause_eval::register_isolate_handle_gen(
        session_id,
        actor_gen,
        realm_id,
        handle,
        active_js,
        cdp_terminated,
        inspector,
    );
    let sid = session_id.to_string();
    js.set_worker_isolate_hook(Some(std::sync::Arc::new(move |wid, state| {
        let key = format!("{sid}#worker:{wid}");
        match state {
            Some((wh, wactive, wcdp)) => {
                super::super::pause_eval::register_isolate_handle_gen(
                    &key, actor_gen, 1, wh, wactive, wcdp, None,
                );
            }
            None => {
                super::super::pause_eval::clear_isolate_handle_if_gen(&key, actor_gen);
            }
        }
    })));
    realm_id
}

/// `url` without its `#fragment`.
fn without_fragment(url: &str) -> &str {
    url.split('#').next().unwrap_or(url)
}

impl SessionActor {
    /// Navigate with optional method, body, and initiating document URL,
    /// while keeping the command channel responsive to screenshot/url/close.
    #[allow(clippy::too_many_arguments)] // Navigation options forwarded from SessionCmd enum fields
    pub(super) async fn on_navigate_opts(
        &mut self,
        url: String,
        wait_until: Option<diting::diting_browser::lifecycle::WaitUntil>,
        method: Option<String>,
        body: Option<String>,
        initiator_url: Option<String>,
        reply: oneshot::Sender<Result<SessionNavResponse, String>>,
        cmd_rx: &mut mpsc::Receiver<SessionCommand>,
    ) {
        let Self {
            page,
            recorder,
            pages_loaded,
            last_nav_error,
            last_nav_failure,
            element_map,
            pending_replay,
            nav_shared,
            close_requested,
            close_notify,
            ..
        } = self;
        let mut nav_deferred: Vec<SessionCommand> = Vec::new();
        let result = match crate::rate::check_page_budget(*pages_loaded)
            .and_then(|_| crate::rate::check_domain(&url))
        {
            Err(reason) => Err(reason),
            Ok(()) => {
                let user = page.inner.user_preload_scripts().to_vec();
                page.inner.set_preload_scripts(user);
                #[cfg(feature = "screenshot")]
                let nav_frame = page.band_frame_cache.clone();
                #[cfg(feature = "screenshot")]
                let nav_frame_url = page.url();
                #[cfg(feature = "screenshot")]
                nav_shared.begin(nav_frame_url.clone(), nav_frame.clone());
                let engine_wait =
                    wait_until.unwrap_or(diting::diting_browser::lifecycle::WaitUntil::Load);
                let has_opts = method.is_some() || body.is_some() || initiator_url.is_some();
                let m_str = method.as_deref().unwrap_or("GET");
                let b_str = body.as_deref().unwrap_or("");
                let init_str = initiator_url.as_deref().unwrap_or("");
                let nav_result = {
                    let mut goto = std::pin::pin!(async {
                        if has_opts {
                            page.goto_with_wait_post_initiator(
                                &url,
                                engine_wait,
                                m_str,
                                b_str,
                                init_str,
                            )
                            .await
                        } else {
                            page.goto_with_wait(&url, engine_wait).await
                        }
                    });
                    loop {
                        let close_fut = close_notify.notified();
                        tokio::pin!(close_fut);
                        close_fut.as_mut().enable();
                        if close_requested.load(std::sync::atomic::Ordering::Acquire) {
                            nav_deferred.clear();
                            pending_replay.clear();
                            break Err(crate::error::Error::Navigation("session closed".into()));
                        }
                        tokio::select! {
                            biased;
                            _ = &mut close_fut => {
                                nav_deferred.clear();
                                pending_replay.clear();
                                break Err(crate::error::Error::Navigation("session closed".into()));
                            }
                            r = &mut goto => break r,
                            incoming = cmd_rx.recv() => {
                                match incoming {
                                    None => break Err(crate::error::Error::Navigation("session closed".into())),
                                    Some(SessionCommand::Close { reply }) => {
                                        close_requested.store(true, std::sync::atomic::Ordering::SeqCst);
                                        nav_deferred.clear();
                                        pending_replay.clear();
                                        pending_replay.push_front(SessionCommand::Close { reply });
                                        break Err(crate::error::Error::Navigation("session closed".into()));
                                    }
                                    #[cfg(feature = "screenshot")]
                                    Some(SessionCommand::Screenshot { width: None, height: None, full_page: false, selector: None, selector_all: false, dpr, reply }) => {
                                        let scale = crate::session::screenshot::resolve_dpr(dpr);
                                        match nav_frame.as_ref().filter(|f| f.sig.8 == scale) {
                                            Some(f) => {
                                                let _ = reply.send(Ok(crate::session::screenshot::cached_frame_json(&nav_frame_url, f.width, f.height, &f.png)));
                                            }
                                            None => nav_deferred.push(SessionCommand::Screenshot { width: None, height: None, full_page: false, selector: None, selector_all: false, dpr, reply }),
                                        }
                                    }
                                    Some(SessionCommand::Url { reply }) => {
                                        let _ = reply.send(Ok(nav_shared.live_url()));
                                    }
                                    Some(
                                        cmd @ (SessionCommand::NavigateCdp { .. }
                                        | SessionCommand::NavigateCdpOpts { .. }),
                                    ) => {
                                        nav_deferred.push(cmd);
                                        break Err(crate::error::Error::Navigation(
                                            "navigation aborted by new navigation".into(),
                                        ));
                                    }
                                    Some(other) => nav_deferred.push(other),
                                }
                            }
                        }
                    }
                };
                nav_shared.end();
                nav_shared.set_live_url(&page.url());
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
                        Ok(SessionNavResponse {
                            url: final_url,
                            title,
                            challenge,
                            redirected_from: page.inner.navigation_record().redirect_chain,
                            preloads: Vec::new(),
                            same_document: false,
                            post_load_same_doc: None,
                            has_inflight_iframes: false,
                            has_pending_parser_media: false,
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
        recorder.push(crate::session::record::RecordedAction::Navigate { ok: nav_ok, url });
        let _ = reply.send(result);
        if nav_ok {
            crate::release_mem::release_to_os();
        }
        if !close_requested.load(std::sync::atomic::Ordering::Acquire) {
            pending_replay.extend(nav_deferred);
        }
    }

    /// Navigate, then claim the request rows filed meanwhile: they come
    /// back with the answer, in order, and move the cursor so the idle
    /// pump does not push them a second time.
    #[allow(clippy::too_many_arguments)] // CDP navigation options forwarded from SessionCmd enum fields
    pub(super) async fn on_navigate_cdp_opts(
        &mut self,
        url: String,
        park: bool,
        method: Option<String>,
        body: Option<String>,
        initiator_url: Option<String>,
        reply: NavigateCdpReply,
        cmd_rx: &mut mpsc::Receiver<SessionCommand>,
    ) {
        let (tx, rx) = oneshot::channel();
        self.last_nav_failure = None;
        self.page.inner.set_parser_commit(park);
        self.on_navigate_opts(url, None, method, body, initiator_url, tx, cmd_rx)
            .await;
        self.page.inner.set_parser_commit(false);
        let mut nav = rx
            .await
            .unwrap_or_else(|_| Err("navigation dropped".to_string()));
        if let Ok(ref mut resp) = nav {
            let before = self.page.url();
            if self.page.inner.sync_virtual_url() {
                let after = self.page.url();
                let kind = if without_fragment(&before) == without_fragment(&after) {
                    SameDocumentKind::Fragment
                } else {
                    SameDocumentKind::History
                };
                resp.post_load_same_doc = Some((after, kind));
            }
            resp.has_inflight_iframes = self.page.inner.has_pending_iframe_loads();
            resp.has_pending_parser_media = self.page.inner.spawn_pending_parser_media();
            resp.parser_parked = self.page.inner.has_parked_navigation();
        }
        let mut rows = self.page.inner.network_events_since(self.net_seen);
        if let Some(last) = rows.last() {
            self.net_seen = last.seq;
        }
        self.resp_capture.enrich_rows(&mut rows);
        let downloads = self.page.inner.take_downloads();
        if !downloads.is_empty() && !self.console_subs.is_empty() {
            for dl in downloads {
                let ev = SessionEvent::Download(Box::new(dl));
                self.console_subs
                    .retain(|sub| super::super::super::state::try_publish_event(sub, ev.clone()));
            }
        }
        let failure = self.last_nav_failure.take().unwrap_or(NetFailure::Other);
        let calls =
            super::super::super::state::drain_console(&mut self.page, &mut self.console_ring);
        let _ = reply.send(Ok((nav, rows, failure, calls)));
    }

    /// The blocking head script of a parser-parked navigation is in: graft
    /// the held-back tail, run the document's scripts, publish what the load
    /// filed, then tell the subscribers the document reached DOMContentLoaded.
    pub(super) async fn resume_parked_navigation(&mut self) {
        if !self.page.inner.resume_parked_navigation().await {
            return;
        }
        let has_inflight_iframes = self.page.inner.has_pending_iframe_loads();
        let has_pending_parser_media = self.page.inner.spawn_pending_parser_media();
        let title = self.page.inner.title();
        super::super::super::state::drain_console_publish(
            &mut self.page,
            &mut self.console_ring,
            &mut self.console_subs,
        );
        super::super::super::state::publish_network(
            &mut self.page,
            &mut self.net_seen,
            &mut self.console_subs,
            Some(&self.resp_capture),
        );
        self.console_subs.retain(|sub| {
            super::super::super::state::try_publish_event(
                sub,
                SessionEvent::ParserTailSettled {
                    title: title.clone(),
                    has_inflight_iframes,
                    has_pending_parser_media,
                },
            )
        });
    }

    /// Deferred parser-discovered media/image/track subresources settled:
    /// record and publish their network rows and, if not stopped/superseded,
    /// notify CDP subscribers to emit `Page.loadEventFired`.
    pub(super) async fn finish_parser_media(&mut self) {
        let fired_load = self.page.inner.finish_deferred_parser_media();
        super::super::super::state::drain_console_publish(
            &mut self.page,
            &mut self.console_ring,
            &mut self.console_subs,
        );
        super::super::super::state::publish_network(
            &mut self.page,
            &mut self.net_seen,
            &mut self.console_subs,
            Some(&self.resp_capture),
        );
        if fired_load {
            self.console_subs.retain(|sub| {
                super::super::super::state::try_publish_event(sub, SessionEvent::ParserMediaSettled)
            });
        }
    }

    /// `SessionCommand::NavigateHistoryCdp`: jump the cursor and navigate,
    /// the rows claimed exactly as a fresh navigation's are.
    pub(super) async fn on_navigate_history_cdp(&mut self, index: usize, reply: NavigateCdpReply) {
        self.last_nav_failure = None;
        let nav = {
            let close_notify = std::sync::Arc::clone(&self.close_notify);
            let close_fut = close_notify.notified();
            tokio::pin!(close_fut);
            close_fut.as_mut().enable();
            if self
                .close_requested
                .load(std::sync::atomic::Ordering::Acquire)
            {
                Err("navigation failed: session closed".to_string())
            } else {
                let jump_res = {
                    let mut jump_fut =
                        std::pin::pin!(self.page.inner.jump_history_to_detailed(index));
                    tokio::select! {
                        biased;
                        _ = &mut close_fut => None,
                        res = &mut jump_fut => Some(res),
                    }
                };
                match jump_res {
                    None => Err("navigation failed: session closed".to_string()),
                    Some(Ok(jump)) => Ok(SessionNavResponse {
                        url: self.page.url(),
                        title: Some(self.page.inner.title()),
                        challenge: None,
                        redirected_from: self.page.inner.navigation_record().redirect_chain.clone(),
                        preloads: Vec::new(),
                        same_document: jump
                            == diting::diting_browser::page::HistoryJump::SameDocument,
                        post_load_same_doc: None,
                        has_inflight_iframes: false,
                        has_pending_parser_media: false,
                        parser_parked: false,
                    }),
                    Some(Err(e)) => {
                        self.last_nav_failure = Some(e.failure());
                        Err(format!("navigation failed: {e}"))
                    }
                }
            }
        };
        let mut rows = self.page.inner.network_events_since(self.net_seen);
        if let Some(last) = rows.last() {
            self.net_seen = last.seq;
        }
        self.resp_capture.enrich_rows(&mut rows);
        let failure = self.last_nav_failure.take().unwrap_or(NetFailure::Other);
        let calls =
            super::super::super::state::drain_console(&mut self.page, &mut self.console_ring);
        let _ = reply.send(Ok((nav, rows, failure, calls)));
    }

    /// `SessionCommand::NavigationHistory`: the URLs and where the cursor is.
    pub(super) fn on_navigation_history(
        &mut self,
        reply: oneshot::Sender<Result<(Vec<String>, usize), String>>,
    ) {
        let inner = &self.page.inner;
        let _ = reply.send(Ok((inner.history.clone(), inner.history_index)));
    }

    /// The stored response body of `request_id`, if the page kept one.
    pub(super) fn on_response_body(
        &mut self,
        request_id: String,
        reply: oneshot::Sender<
            Result<Option<diting::diting_browser::page::StoredResponseBody>, String>,
        >,
    ) {
        let mut stored = self.page.inner.get_response_body(&request_id);
        if let Some(ref mut sb) = stored
            && !sb.base64_encoded
            && let Some(raw) = self.resp_capture.get_raw_body(&request_id)
            && (std::str::from_utf8(&raw).is_err() || sb.body.as_bytes() != raw.as_slice())
        {
            use base64::Engine as _;
            sb.body = base64::engine::general_purpose::STANDARD.encode(&raw);
            sb.base64_encoded = true;
        }
        let _ = reply.send(Ok(stored));
    }

    pub(super) async fn on_fetch_blocking_stylesheet(
        &mut self,
        url: String,
        reply: oneshot::Sender<Result<Option<String>, String>>,
    ) {
        let css = self.page.inner.fetch_blocking_stylesheet(&url).await;
        let _ = reply.send(Ok(css));
    }

    pub(super) fn on_request_post_data(
        &mut self,
        request_id: String,
        reply: oneshot::Sender<Result<Option<String>, String>>,
    ) {
        let _ = reply.send(Ok(self.page.inner.get_request_post_data(&request_id)));
    }

    pub(super) async fn on_load_network_resource(
        &mut self,
        url: String,
        reply: oneshot::Sender<Result<crate::session::commands::LoadedNetworkResource, String>>,
    ) {
        let _ = reply.send(self.page.inner.load_network_resource(&url).await);
    }

    pub(super) async fn on_load_app_manifest(
        &mut self,
        url: String,
        reply: oneshot::Sender<Result<crate::session::commands::LoadedManifestResource, String>>,
    ) {
        let res = self.page.inner.load_app_manifest(&url).await;
        if let Ok((_, _, _, _, Some(ref row))) = res
            && row.seq > self.net_seen
        {
            self.net_seen = row.seq;
        }
        let _ = reply.send(res);
    }

    pub(super) fn sync_isolate_handle(&mut self) {
        if let Some(js) = self.page.inner.js.as_mut() {
            let realm_id = js.realm_id();
            self.nav_shared.set_realm_id(js.vm_realm_id());
            if self
                .last_registered_realm
                .load(std::sync::atomic::Ordering::Acquire)
                != realm_id
            {
                register_runtime_isolate_handle(
                    &self.session_id,
                    self.actor_gen,
                    &self.nav_shared,
                    js,
                );
                self.last_registered_realm
                    .store(realm_id, std::sync::atomic::Ordering::Release);
            }
        }
    }

    pub(super) fn on_attach_inspector(
        &mut self,
        sink: diting::diting_js::NotificationSink,
        reply: oneshot::Sender<Result<crate::session::commands::InspectorHandle, String>>,
    ) {
        let res = self.page.inner.attach_inspector(sink);
        if res.is_ok() {
            self.sync_isolate_handle();
            if let Some(inspector) = self
                .page
                .inner
                .js
                .as_ref()
                .and_then(|j| j.inspector_interrupt_handle())
            {
                super::super::pause_eval::attach_inspector_interrupt_handle_gen(
                    &self.session_id,
                    self.actor_gen,
                    inspector,
                );
            }
        }
        let _ = reply.send(res);
    }

    pub(super) fn on_v8_inspector(
        &mut self,
        call_id: i32,
        message: String,
        reply: oneshot::Sender<Result<String, String>>,
    ) {
        let _ = reply.send(self.page.inner.inspector_dispatch(call_id, &message));
    }

    /// Follow a navigation the page queued for itself — a link clicked, a
    /// `location` assigned by a script, or a form submission — across BOTH
    /// CDP-subscribed sessions and plain HTTP API sessions. When CDP
    /// subscribers are attached, also emit the resulting `SessionEvent` rows.
    pub(super) async fn follow_page_navigation(&mut self) {
        let has_subs = !self.console_subs.is_empty();
        let history = self.page.inner.has_pending_history_jump();
        if !history && !self.page.inner.has_pending_navigation() {
            if has_subs {
                self.follow_same_document_move();
            } else if self.page.inner.sync_virtual_url() {
                self.sync_live_url();
            }
            return;
        }
        #[cfg(feature = "screenshot")]
        self.nav_shared
            .begin(self.page.url(), self.page.band_frame_cache.clone());
        let ran = {
            let close_notify = std::sync::Arc::clone(&self.close_notify);
            let close_fut = close_notify.notified();
            tokio::pin!(close_fut);
            close_fut.as_mut().enable();
            if self
                .close_requested
                .load(std::sync::atomic::Ordering::Acquire)
            {
                Err(crate::error::Error::Navigation("session closed".into()))
            } else {
                let mut nav_fut = std::pin::pin!(self.page.process_pending_navigation());
                tokio::select! {
                    biased;
                    _ = &mut close_fut => Err(crate::error::Error::Navigation("session closed".into())),
                    res = &mut nav_fut => res,
                }
            }
        };
        self.nav_shared.end();
        if matches!(ran, Ok(true)) {
            self.last_nav_error = None;
            self.element_map.clear();
            #[cfg(feature = "screenshot")]
            {
                self.page.band_frame_cache = None;
            }
            self.pages_loaded += 1;
            let _ = self.page.inner.spawn_pending_parser_media();
            self.sync_isolate_handle();
        }
        self.sync_live_url();
        if !has_subs {
            if let Err(error) = ran {
                tracing::debug!("page-started navigation failed: {error}");
            }
            return;
        }
        let downloads = self.page.inner.take_downloads();
        let mut rows = self.page.inner.network_events_since(self.net_seen);
        if let Some(last) = rows.last() {
            self.net_seen = last.seq;
        }
        self.resp_capture.enrich_rows(&mut rows);
        if !downloads.is_empty() {
            let nav_ev = SessionEvent::Navigated(Box::new(PageNavigation {
                landed: None,
                error_doc: None,
                history: false,
                rows,
            }));
            self.console_subs
                .retain(|sub| super::super::super::state::try_publish_event(sub, nav_ev.clone()));
            for dl in downloads {
                let ev = SessionEvent::Download(Box::new(dl));
                self.console_subs
                    .retain(|sub| super::super::super::state::try_publish_event(sub, ev.clone()));
            }
            return;
        }
        let mut error_doc = None;
        let landed = match ran {
            Ok(_) => Some((self.page.url(), self.page.inner.title())),
            Err(error) => {
                tracing::debug!("page-started navigation failed: {error}");
                let failure = error.failure();
                let is_err_doc_kind = matches!(
                    failure,
                    NetFailure::ConnectionRefused
                        | NetFailure::NameNotResolved
                        | NetFailure::UnsafePort
                        | NetFailure::ConnectionReset
                        | NetFailure::EmptyResponse
                        | NetFailure::ContentLengthMismatch
                        | NetFailure::IncompleteChunkedEncoding
                        | NetFailure::BlockedByClient
                        | NetFailure::TimedOut
                        | NetFailure::InternetDisconnected
                );
                if is_err_doc_kind
                    && let Some(doc_row) = rows.iter().rev().find(|r| r.resource_type == "Document")
                    && (doc_row.url.starts_with("http://") || doc_row.url.starts_with("https://"))
                {
                    let unreachable = doc_row
                        .redirects
                        .last()
                        .map(|h| h.url.clone())
                        .unwrap_or_else(|| doc_row.url.clone());
                    let err_text = match failure {
                        NetFailure::ConnectionRefused => "net::ERR_CONNECTION_REFUSED",
                        NetFailure::NameNotResolved => "net::ERR_NAME_NOT_RESOLVED",
                        NetFailure::UnsafePort => "net::ERR_UNSAFE_PORT",
                        NetFailure::ConnectionReset => "net::ERR_CONNECTION_RESET",
                        NetFailure::EmptyResponse => "net::ERR_EMPTY_RESPONSE",
                        NetFailure::ContentLengthMismatch => "net::ERR_CONTENT_LENGTH_MISMATCH",
                        NetFailure::IncompleteChunkedEncoding => {
                            "net::ERR_INCOMPLETE_CHUNKED_ENCODING"
                        }
                        NetFailure::BlockedByClient => "net::ERR_BLOCKED_BY_CLIENT",
                        NetFailure::TimedOut => "net::ERR_TIMED_OUT",
                        NetFailure::InternetDisconnected => "net::ERR_INTERNET_DISCONNECTED",
                        _ => "net::ERR_FAILED",
                    }
                    .to_string();
                    self.last_nav_error = None;
                    self.page
                        .inner
                        .commit_error_document(&unreachable, &err_text);
                    self.sync_isolate_handle();
                    error_doc = Some((unreachable, err_text));
                }
                None
            }
        };
        let event = SessionEvent::Navigated(Box::new(PageNavigation {
            landed,
            error_doc,
            history,
            rows,
        }));
        self.console_subs
            .retain(|sub| super::super::super::state::try_publish_event(sub, event.clone()));
    }

    /// A move the page made inside its document — `history.pushState`, a
    /// fragment, history stepped within it — adopted as the page's URL and
    /// told to the subscribers, as what it is: no new document.
    pub(super) fn follow_same_document_move(&mut self) {
        let before = self.page.url();
        if !self.page.inner.sync_virtual_url() {
            return;
        }
        let url = self.page.url();
        let kind = if without_fragment(&before) == without_fragment(&url) {
            SameDocumentKind::Fragment
        } else {
            SameDocumentKind::History
        };
        let event = SessionEvent::SameDocument { url, kind };
        self.console_subs
            .retain(|sub| super::super::super::state::try_publish_event(sub, event.clone()));
    }

    /// Flush console messages, any page-initiated navigation (form submit,
    /// link click, `location.href`, `history.back/forward`, `pushState`),
    /// and completed network rows at a command boundary so a polling CDP
    /// client cannot starve the idle pump arm.
    pub(super) async fn post_command_flush(&mut self) {
        self.follow_page_navigation().await;
        self.post_command_flush_no_nav().await;
    }

    /// Flush non-navigation command-boundary side effects (live URL, console,
    /// completed network rows, file choosers, pending awaits) without starting
    /// a queued cross-document navigation yet. Used right after `DispatchInput`
    /// so Playwright's immediate post-click `Runtime.callFunctionOn` teardown
    /// runs on the still-live document instead of blocking behind a slow fetch.
    pub(super) async fn post_command_flush_no_nav(&mut self) {
        self.sync_live_url();
        super::drain_console_publish(
            &mut self.page,
            &mut self.console_ring,
            &mut self.console_subs,
        );
        super::publish_network(
            &mut self.page,
            &mut self.net_seen,
            &mut self.console_subs,
            Some(&self.resp_capture),
        );
        self.publish_file_choosers();
        self.poll_pending_awaits().await;
    }

    /// Push this session's page events to `sink` from now on.
    pub(super) fn on_subscribe(
        &mut self,
        sink: mpsc::Sender<SessionEvent>,
        reply: oneshot::Sender<Result<(), String>>,
    ) {
        const MAX_CONSOLE_SUBS: usize = 32;
        self.console_subs.retain(|s| !s.is_closed());
        if self.console_subs.len() >= MAX_CONSOLE_SUBS {
            let _ = reply.send(Err("too many event subscribers".to_string()));
            return;
        }
        self.console_subs.push(sink);
        let _ = reply.send(Ok(()));
    }

    pub(super) async fn on_network(
        &mut self,
        media_only: bool,
        include_bodies: bool,
        include_headers: bool,
        url_contains: Option<String>,
        body_max_chars: usize,
        reply: oneshot::Sender<Result<String, String>>,
    ) {
        let Self { page, .. } = self;
        let record = page.inner.navigation_record();
        let payload = if media_only {
            // Media elements and player iframes are never
            // fetched by the engine (no media/frame
            // loading), so they cannot surface in the
            // network log — collect their DOM sources and
            // merge them in as candidates.
            let dom = page.inner.probe_dom_media_candidates();
            let events = &record.events;
            let mut media = crate::har::media_entries(events);
            merge_dom_candidates(&mut media, &dom);
            let body_of = |rid: &str| page.inner.get_response_body(rid);
            media.extend(crate::har::media_from_bodies(events, &body_of));
            serde_json::json!({
                "url": page.url(),
                "media": media,
            })
        } else {
            let events = &record.events;
            let body_of = |rid: &str| page.inner.get_response_body(rid);
            let mut payload = serde_json::json!({
                "url": page.url(),
                // Current navigation generation (#101):
                // rows with a lower "nav" below are
                // earlier attempts' leftovers.
                "nav": record.epoch,
                "total": events.len(),
                "requests": crate::har::compact_events(events, include_headers),
            });
            // #116: hung script-initiated fetches are
            // invisible in the request log (entries land
            // at completion) — surface what is still
            // flying so a timed-out caller can tell a
            // slow save from a dead one before re-issuing.
            // #130: the key is always present, `[]` when
            // quiet — an absent field is indistinguishable
            // from a wrong endpoint / stale version for
            // the reading agent, so "zero in flight"
            // must read as an empty array, not silence.
            let in_flight = page.inner.scripted_in_flight();
            let now_ms = crate::now_millis();
            payload["in_flight"] = json!(
                in_flight
                    .iter()
                    .map(|f| in_flight_row(f, now_ms))
                    .collect::<Vec<_>>()
            );
            // Live streaming fetches whose headers already landed (so `in_flight`
            // is empty) while the response body reader stays alive on `bg-net-rt`.
            let live_streams = page.inner.active_live_fetch_streams();
            payload["live_streams"] = json!(
                live_streams
                    .iter()
                    .map(|s| json!({
                        "id": s.id,
                        "url": s.url,
                        "method": s.method,
                        "status": s.status,
                        "age_ms": now_ms.saturating_sub(s.started_ms),
                        "received_bytes": s.received_bytes,
                        "net_done": s.net_done,
                    }))
                    .collect::<Vec<_>>()
            );
            // Anti-bot challenges answer 200, so they
            // hide among successful rows — surface the
            // count at the top level so an agent that
            // just asks "did we get punished" doesn't
            // have to scan every URL. Same detection as
            // the Challenges command (URL shape + the
            // MTop risk-control bodies), so the numbers
            // agree. Same always-present contract as
            // in_flight (#130).
            let challenges = crate::har::challenge_rows(events, &body_of).len();
            payload["challenges"] = json!(challenges);
            if include_bodies {
                let filters = url_contains
                    .as_deref()
                    .map(|s| vec![s.to_string()])
                    .unwrap_or_default();
                payload["xhr"] = json!(crate::har::xhr_bodies(
                    events,
                    &filters,
                    body_max_chars,
                    include_headers,
                    &body_of
                ));
            }
            payload
        };
        let _ = reply.send(Ok(payload.to_string()));
    }
}

#[cfg(test)]
mod tests {
    use super::{HUNG_INFLIGHT_AFTER_MS, in_flight_row};
    use diting::diting_net::InFlightScripted;

    /// The #203 taobao submit shape: an entry aged past every engine-side
    /// timeout must read `hung: true` — the reading agent's stop-waiting
    /// signal. A young entry stays `hung: false` even though it is already
    /// surfaced (slow ≠ hung).
    #[test]
    fn in_flight_row_flags_entries_older_than_the_hung_threshold() {
        let now = 1_000_000u64;
        let young = in_flight_row(
            &InFlightScripted {
                url: "https://x/slow".into(),
                method: "POST".into(),
                dispatched_at_ms: now - 5_000,
            },
            now,
        );
        assert_eq!(young["hung"], false, "a 5s-old entry is slow, not hung");
        assert_eq!(young["age_ms"], 5_000);

        let hung = in_flight_row(
            &InFlightScripted {
                url: "https://x/submit.htm".into(),
                method: "POST".into(),
                dispatched_at_ms: now - HUNG_INFLIGHT_AFTER_MS,
            },
            now,
        );
        assert_eq!(hung["hung"], true, "age == threshold counts as hung");
        assert_eq!(hung["age_ms"], HUNG_INFLIGHT_AFTER_MS);
    }
}
