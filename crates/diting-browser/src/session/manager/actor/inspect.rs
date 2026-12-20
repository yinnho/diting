//! Read/export/diagnostic command handlers for [`SessionActor`]: eval,
//! storage, console, dialog, cookies, HAR, screenshot, wait, challenges,
//! and verdict. Split out of `actor.rs`.

use serde_json::{json, Value};
use tokio::sync::oneshot;

use super::super::super::record::RecordedAction;
use super::super::super::state::{drain_console_publish, ConsoleFilter, SessionError};
use super::SessionActor;

impl SessionActor {
    async fn drain_pending_navigation(&mut self) {
        if self.page.inner.has_pending_navigation() || self.page.inner.has_pending_history_jump() {
            self.follow_page_navigation().await;
        }
    }

    pub(super) async fn on_eval(
        &mut self,
        script: String,
        timeout_ms: Option<u64>,
        reply: oneshot::Sender<Result<Value, SessionError>>,
    ) {
        // Wait for any already-queued JS/form navigation (e.g. an async
        // login submit that assigned `location.href` right before this eval)
        // so the script runs against the landed document rather than an
        // unloading split-brain page.
        self.drain_pending_navigation().await;
        let outcome = {
            let Self {
                page,
                recorder,
                last_nav_error,
                ..
            } = self;
            // A healthy blank page whose realm was deferred materializes on
            // this first JS touch; a failed navigation still has no runtime
            // and reports #80 below.
            page.inner.materialize_deferred_realm();
            let outcome = if !page.inner.has_js() {
                // #80: without a JS runtime every eval would
                // silently answer null (only document.title /
                // URL are stub-served) — a navigation that
                // "succeeded" into an error page leaves the
                // page runtime-less. Say it instead of null.
                Err(format!(
                    "page has no JS runtime — the last navigation did not \
                                         complete{}; navigate again",
                    last_nav_error
                        .as_deref()
                        .map(|nav| format!(" ({})", nav))
                        .unwrap_or_default()
                ))
            } else {
                page.evaluate_async_checked(&script, timeout_ms).await
            };
            // A null result on the post-failure fallback page
            // (about:blank after a failed goto) reads as
            // "page is broken"; the navigation error is the
            // actionable truth, so surface it (#80). Real
            // values pass through untouched — the fallback
            // page is alive and the script genuinely ran.
            let outcome = match outcome {
                Ok(v) if v.is_null() && last_nav_error.is_some() => Err(format!(
                    "{} — the last navigation did not complete, \
                                         the session is on the fallback page; navigate again",
                    last_nav_error.as_deref().unwrap_or_default()
                )),
                other => other,
            };
            recorder.push(RecordedAction::Eval { script });
            outcome
        };
        // Drain any JS-initiated navigation the script started
        // (location.href / form submit) so the session's current URL,
        // cookies, element_map, and live_url move with it before replying.
        self.follow_page_navigation().await;
        let _ = reply.send(outcome.map_err(SessionError::Eval));
    }

    pub(super) fn sync_live_url(&self) {
        self.nav_shared.set_live_url(&self.page.url());
    }

    pub(super) fn sync_live_url_after_v8(&mut self) {
        self.sync_live_url();
    }

    pub(super) async fn on_url(&mut self, reply: oneshot::Sender<Result<String, String>>) {
        self.drain_pending_navigation().await;
        self.sync_live_url();
        let _ = reply.send(Ok(self.page.url()));
    }

    pub(super) async fn on_storage(&mut self, reply: oneshot::Sender<Result<String, String>>) {
        self.drain_pending_navigation().await;
        let Self { page, .. } = self;
        let (ls, ss) = page.inner.snapshot_web_storage();
        let payload = serde_json::json!({
            "url": page.url(),
            "local_storage": ls,
            "session_storage": ss,
        });
        let _ = reply.send(Ok(payload.to_string()));
    }

    pub(super) fn on_login_snapshot(
        &mut self,
        reply: oneshot::Sender<Result<super::super::super::commands::LoginSnapshotData, String>>,
    ) {
        let Self { page, .. } = self;
        let url = page.url();
        let cookies_v2 = page.context.cookie_jar.get_all_cookies();
        let cookies = cookies_v2
            .iter()
            .map(diting::diting_net::cookies::CookieInfo::to_set_cookie_line)
            .collect();
        let (local_storage, session_storage) = page.inner.snapshot_web_storage();
        let viewport = page.viewport_override();
        let (accept, dialog_prompt_text) = page.inner.dialog_policy();
        let dialog_policy = if accept { "accept" } else { "dismiss" }.to_string();
        let _ = reply.send(Ok(super::super::super::commands::LoginSnapshotData {
            url,
            cookies,
            cookies_v2,
            local_storage,
            session_storage,
            viewport,
            dialog_policy,
            dialog_prompt_text,
        }));
    }

    pub(super) async fn on_console(
        &mut self,
        filter: ConsoleFilter,
        reply: oneshot::Sender<Result<String, String>>,
    ) {
        let Self {
            page,
            console_ring,
            console_subs,
            ..
        } = self;
        drain_console_publish(page, console_ring, console_subs);
        let total = console_ring.len();
        let mut messages: Vec<Value> = console_ring
            .iter()
            .filter(|e| filter.matches(e))
            .cloned()
            .collect();
        let matched = messages.len();
        if let Some(cap) = filter.limit {
            if messages.len() > cap {
                messages = messages.split_off(messages.len() - cap);
            }
        }
        let payload = serde_json::json!({
            "url": page.url(),
            "total": total,
            "matched": matched,
            "messages": messages,
        });
        let _ = reply.send(Ok(payload.to_string()));
    }

    pub(super) async fn on_dialog(
        &mut self,
        action: String,
        prompt_text: Option<String>,
        reply: oneshot::Sender<Result<String, String>>,
    ) {
        let Self {
            page,
            console_ring,
            console_subs,
            ..
        } = self;
        let out = match action.as_str() {
            "list" => {
                drain_console_publish(page, console_ring, console_subs);
                let (accept, prompt_text) = page.inner.dialog_policy();
                let dialogs: Vec<Value> = console_ring
                    .iter()
                    .filter(|e| e["level"] == "dialog")
                    .cloned()
                    .collect();
                Ok(serde_json::json!({
                    "policy": if accept { "accept" } else { "dismiss" },
                    "prompt_text": prompt_text,
                    "dialogs": dialogs,
                })
                .to_string())
            }
            "accept" | "dismiss" => {
                page.inner
                    .set_dialog_policy(action == "accept", prompt_text);
                let (accept, prompt_text) = page.inner.dialog_policy();
                Ok(serde_json::json!({
                    "policy": if accept { "accept" } else { "dismiss" },
                    "prompt_text": prompt_text,
                })
                .to_string())
            }
            other => Err(format!(
                "unknown dialog action {:?} (expected list | accept | dismiss)",
                other
            )),
        };
        let _ = reply.send(out);
    }

    pub(super) async fn on_cookies(&mut self, reply: oneshot::Sender<Result<String, String>>) {
        self.drain_pending_navigation().await;
        let Self { page, .. } = self;
        let url_str = page.url();
        // The jar owns the Set-Cookie export form. Domain stays as
        // stored, so a sibling-domain cookie survives snapshot/clone.
        let cookies = page.context.cookie_jar.export_set_cookie_lines();
        let resp = serde_json::json!({ "url": url_str, "cookies": cookies });
        let _ = reply.send(Ok(resp.to_string()));
    }

    pub(super) async fn on_cookie_meta(&mut self, reply: oneshot::Sender<Result<String, String>>) {
        self.drain_pending_navigation().await;
        let Self { page, .. } = self;
        // #102: metadata-only view — which cookies exist
        // and how they're scoped (domain/path/flags/
        // expiry), never the values. Cookie values are
        // credentials; the account face already holds
        // that line (AccountSummary), this is the same
        // discipline one layer down.
        let url_str = page.url();
        let cookies = page.context.cookie_jar.get_all_cookie_metadata();
        let resp = serde_json::json!({ "url": url_str, "cookies": cookies });
        let _ = reply.send(Ok(resp.to_string()));
    }

    pub(super) async fn on_cookie_trace(&mut self, reply: oneshot::Sender<Result<String, String>>) {
        self.drain_pending_navigation().await;
        let Self { page, .. } = self;
        // #203: the mutation ring — the metadata-only
        // answer to "which response deleted unb/sn",
        // "which redirect hop minted the SSO cookie".
        // Read-only, values never enter the rows.
        let url_str = page.url();
        let trace = page.context.cookie_jar.cookie_trace();
        let resp = serde_json::json!({
            "url": url_str,
            "total": trace.len(),
            "trace": trace,
        });
        let _ = reply.send(Ok(resp.to_string()));
    }

    pub(super) async fn on_export(&mut self, reply: oneshot::Sender<Result<String, String>>) {
        let Self { recorder, .. } = self;
        let jsonl = recorder
            .iter()
            .filter_map(|a| serde_json::to_string(a).ok())
            .collect::<Vec<_>>()
            .join("\n");
        let _ = reply.send(Ok(jsonl));
    }
    pub(super) async fn on_har(&mut self, reply: oneshot::Sender<Result<String, String>>) {
        let Self { page, .. } = self;
        let record = page.inner.navigation_record();
        let title = page
            .evaluate_with_timeout("document.title", std::time::Duration::from_secs(5))
            .as_str()
            .unwrap_or("")
            .to_string();
        let events = &record.events;
        let body_of = |rid: &str| page.inner.get_response_body(rid);
        let har = crate::har::har_log(&title, events, &body_of);
        let _ = reply.send(Ok(har.to_string()));
    }

    #[allow(clippy::too_many_arguments)] // one arg per screenshot protocol field
    pub(super) async fn on_screenshot(
        &mut self,
        width: Option<u32>,
        height: Option<u32>,
        full_page: bool,
        selector: Option<String>,
        selector_all: bool,
        dpr: Option<f32>,
        reply: oneshot::Sender<Result<String, String>>,
    ) {
        self.drain_pending_navigation().await;
        #[cfg(feature = "screenshot")]
        {
            let result = crate::session::screenshot::screenshot(
                &mut self.page,
                width,
                height,
                full_page,
                selector.as_deref(),
                selector_all,
                dpr,
            )
            .await;
            let _ = reply.send(result);
        }
        #[cfg(not(feature = "screenshot"))]
        {
            let _ = (&width, &height, &full_page, &selector, &selector_all, &dpr);
            let _ = reply.send(Err(
                "session screenshot requires the `screenshot` feature".to_string()
            ));
        }
    }

    pub(super) async fn on_wait(
        &mut self,
        selector: Option<String>,
        predicate: Option<String>,
        timeout_ms: u64,
        reply: oneshot::Sender<Result<String, String>>,
    ) {
        let Self { page, .. } = self;
        let result = if selector.is_some() == predicate.is_some() {
            Err("wait takes exactly one of `selector` or `predicate`".to_string())
        } else {
            crate::session::interact::wait(
                page,
                selector.as_deref(),
                predicate.as_deref(),
                timeout_ms,
            )
            .await
        };
        let _ = reply.send(result);
    }

    pub(super) async fn on_challenges(&mut self, reply: oneshot::Sender<Result<String, String>>) {
        let Self {
            page,
            session_id,
            account,
            ..
        } = self;
        let record = page.inner.navigation_record();
        let events = &record.events;
        let body_of = |rid: &str| page.inner.get_response_body(rid);
        let rows = crate::har::challenge_rows(events, &body_of);
        let mut payload = serde_json::json!({
            "url": page.url(),
            "total": rows.len(),
            "events": rows,
        });
        if !rows.is_empty() {
            // Which identity got walled matters as much as
            // the wall itself — a multi-account run wants
            // to know whether the scraper or the publisher
            // hit risk control.
            if let Some((_, name)) = &account {
                payload["account"] = json!(name);
            }
            // Human handoff (taobao 0.4.1 report P1-6):
            // the engine detects and surfaces, it does not
            // auto-bypass. A person opens the live view
            // (served by the binary at /live), solves the
            // slider in this session, and the retry below
            // rides the x5sec cookie that solving sets.
            payload["handoff"] = json!(format!(
                "anti-bot wall detected — hand this session to a human: open \
                                     /live?session={session_id} in a browser (this engine's HTTP \
                                     port; clicks, drags and typing land on the real page), solve \
                                     the challenge there, then retry the same request in this session"
            ));
        } else {
            // #102: zero known signatures is not an auth
            // verdict. `total: 0` reads as "passed" to a
            // caller who can't see the detector's scope —
            // say in-band that it means "no wall fired",
            // and where the login question is actually
            // answered.
            payload["note"] = json!(
                "no known challenge signatures in this session's traffic — \
                                     absence of a wall, not a login verdict; check auth state \
                                     separately (session_verdict / account_verify)"
            );
        }
        let _ = reply.send(Ok(payload.to_string()));
    }

    pub(super) async fn on_verdict(&mut self, reply: oneshot::Sender<Result<String, String>>) {
        let Self {
            page,
            console_ring,
            console_subs,
            session_id,
            account,
            ..
        } = self;
        // The fact sheet's inputs, all eval-free: the
        // risk-control rows, the main document's
        // status/size, console errors, and the current
        // URL. The classification itself is pure code
        // (verdict.rs) — no model, no page scripts.
        let started = std::time::Instant::now();
        drain_console_publish(page, console_ring, console_subs);
        let record = page.inner.navigation_record();
        let events = &record.events;
        let body_of = |rid: &str| page.inner.get_response_body(rid);
        let rows = crate::har::challenge_rows(events, &body_of);
        let doc = events
            .iter()
            .rev()
            .find(|e| e.resource_type == "Document" && e.status != 0);
        let console_errors: Vec<&Value> = console_ring
            .iter()
            .filter(|e| e["level"] == "error")
            .collect();
        let console_last: Vec<String> = console_errors
            .iter()
            .rev()
            .take(3)
            .rev()
            .filter_map(|e| {
                e["text"]
                    .as_str()
                    .map(|s| s.chars().take(160).collect::<String>())
            })
            .collect();
        let input = crate::verdict::VerdictInput {
            url: &page.url(),
            session_id,
            account: account.as_ref().map(|(_, name)| name.as_str()),
            challenge_events: rows.len(),
            doc_status: doc.map(|e| e.status),
            doc_bytes: doc.map(|e| e.body_size),
            requests: events.len(),
            console_errors: console_errors.len(),
            console_last,
        };
        let payload = crate::verdict::fact_sheet(&input, started.elapsed().as_millis() as u64);
        let _ = reply.send(Ok(payload.to_string()));
    }
}
