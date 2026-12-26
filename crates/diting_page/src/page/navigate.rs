//! Navigation and settle: the navigate family (document fetch, redirect
//! chains, referrer/history bookkeeping) plus the event-loop settle/pump
//! family sessions drive between actions. Split from page/mod.rs
//! (ARCHITECTURE.md P2 batch 3); behavior unchanged. This module names the
//! page helpers a navigation calls.

use diting_dom::{DomTree, parse_html};
use url::Url;

use super::{Page, PageError};

/// Returns true when a JS-initiated navigation would step from a
/// non-file scheme into a file: URL. We treat that move as an SOP
/// violation because the existing realm survives the navigation and
/// can read the new document's body.
pub(super) fn cross_scheme_to_file(from: &str, to: &str) -> bool {
    let to_is_file = Url::parse(to)
        .map(|u| u.scheme().eq_ignore_ascii_case("file"))
        .unwrap_or(false);
    if !to_is_file {
        return false;
    }
    Url::parse(from)
        .map(|u| !u.scheme().eq_ignore_ascii_case("file"))
        .unwrap_or(true)
}

/// Chrome renders a response whose MIME says "this is not HTML" as a plain
/// text document: body is a single `<pre>` holding the source verbatim, so
/// newlines survive and markup characters stay inert. Feeding the bytes to
/// the HTML parser instead collapses the formatting and interprets any
/// `<tag>`-looking text as real elements.
pub(super) fn renders_as_text_document(mime: &str) -> bool {
    if mime == "text/html" || mime == "application/xhtml+xml" || mime.starts_with("image/") {
        return false;
    }
    mime.starts_with("text/")
        || mime == "application/json"
        || mime == "application/javascript"
        || mime.ends_with("+json")
        || mime == "application/xml"
        || mime.ends_with("+xml")
}

pub(super) fn plain_text_document(body: &str) -> DomTree {
    let mut escaped = String::with_capacity(body.len());
    for ch in body.chars() {
        match ch {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            _ => escaped.push(ch),
        }
    }
    parse_html(&format!("<pre>{escaped}</pre>"))
}

/// Escape a value for safe inclusion inside a JavaScript template
/// literal. The previous implementation only escaped `\`, `` ` `` and
/// `${`; that left U+2028 / U+2029 (the JS-specific line terminators)
/// and other control characters as breakout vectors. Done at the
/// callsite means future tweaks come back to one function.
#[cfg(test)]
pub(super) fn escape_for_js_template_literal(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '`' => out.push_str("\\`"),
            '$' => out.push_str("\\$"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            '\u{0000}' => out.push_str("\\0"),
            '\r' => out.push_str("\\r"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out
}
use crate::lifecycle::LifecycleState;

impl Page {
    pub fn take_pending_navigation(&self) -> Option<(String, String, String)> {
        if let Some(js) = &self.js {
            js.take_pending_navigation()
        } else {
            None
        }
    }

    fn take_pending_navigation_with_mode(&mut self) -> Option<(String, String, String)> {
        let (url, mut method, body) = self.take_pending_navigation()?;
        if method == "GET"
            && let Some(js) = self.js.as_mut()
        {
            match js.take_nav_mode() {
                "reload" => method = "GET_RELOAD".to_string(),
                "replace" => method = "GET_REPLACE".to_string(),
                "push" => method = "GET_PUSH".to_string(),
                _ => {}
            }
        }
        Some((url, method, body))
    }

    /// Non-consuming peek: does the page have a JS-initiated navigation
    /// (location/form) queued and undrained? Settle loops ask this before
    /// paying for the drain attempt.
    pub fn has_pending_navigation(&self) -> bool {
        self.js
            .as_ref()
            .is_some_and(|js| js.has_pending_navigation())
    }

    /// Session-history jump queued by page JS (`history.back()` past this
    /// document's first entry, `forward()` into seeded forward entries) —
    /// an absolute index into `self.history`.
    /// Whether the page asked to step through session history across
    /// documents (`history.back()` past this document's own entries).
    pub fn has_pending_history_jump(&self) -> bool {
        self.js
            .as_ref()
            .is_some_and(|js| js.has_pending_history_jump())
    }

    pub fn take_pending_history_jump(&self) -> Option<i32> {
        if let Some(js) = &self.js {
            js.take_pending_history_jump()
        } else {
            None
        }
    }

    pub fn take_pending_write_nav(&self) -> bool {
        match &self.js {
            Some(js) => js.take_pending_write_nav(),
            None => false,
        }
    }

    pub fn take_file_chooser_events(&mut self) -> Vec<(String, i64)> {
        match &mut self.js {
            Some(js) => js.take_file_chooser_events(),
            None => Vec::new(),
        }
    }

    /// Drain any downloads captured during navigation (`Content-Disposition:
    /// attachment` or `<a download>`).
    pub fn take_downloads(&mut self) -> Vec<super::PageDownload> {
        std::mem::take(&mut self.pending_downloads)
    }

    pub async fn process_pending_navigation(&mut self) -> Result<bool, PageError> {
        self.process_pending_navigation_with_wait(crate::lifecycle::WaitUntil::Load)
            .await
    }

    pub async fn process_pending_navigation_with_wait(
        &mut self,
        wait_until: crate::lifecycle::WaitUntil,
    ) -> Result<bool, PageError> {
        // Session-history jump (history.back/forward past this document's
        // boundaries — obscura#1105): navigate to the EXISTING entry, never
        // append. A stale or out-of-range target (hostile page, raced CDP
        // edit) falls through to the regular pending-navigation arm.
        let blank_offset = usize::from(
            self.history.first().map(String::as_str) == Some("about:blank")
                && self.url_string() != "about:blank",
        );
        let history_jump = self
            .take_pending_history_jump()
            .filter(|&t| t >= 0)
            .map(|t| t as usize + blank_offset)
            .filter(|&t| t != self.history_index && t < self.history.len());
        if let Some(t) = history_jump {
            let url = self.history[t].clone();
            let prev_index = self.history_index;
            // Move the cursor FIRST: init_js seeds the landing document's JS
            // history from the cursor position, and push_history's
            // consecutive-dedupe then sees the same URL and early-returns —
            // the jump MOVES the session history instead of appending.
            self.history_index = t;
            let result = self
                .navigate_with_wait_post_ref(&url, wait_until, "GET_TRAVERSE", "", "")
                .await;
            if result.is_err() {
                // The outgoing document is still live (obscura#920 failed-nav
                // semantics): restore the cursor it was seeded with.
                self.history_index = prev_index;
            }
            return result.map(|_| true);
        }
        if let Some((url, method, body)) = self.take_pending_navigation_with_mode() {
            if cross_scheme_to_file(&self.url_string(), &url) {
                tracing::warn!("blocked cross-scheme pending navigation to file://: {url}");
                return Ok(false);
            }
            // Adopt any same-document `history.pushState`/`replaceState` entries
            // performed before this navigation without letting `location.href`
            // overwrite `self.url` with the destination before referrer capture.
            let _ = self.sync_virtual_url_for_pending(&url);
            // A navigation the page asked for itself is document-initiated:
            // the first hop carries a referrer per
            // strict-origin-when-cross-origin, unlike direct automation
            // navigations which send none (upstream parity).
            let source_url = self
                .url
                .as_ref()
                .and_then(|source| {
                    Url::parse(&url).ok().map(|target| {
                        diting_net::client::HttpClient::navigation_referrer(source, &target)
                    })
                })
                .unwrap_or_default();
            self.navigate_with_wait_post_ref(&url, wait_until, &method, &body, &source_url)
                .await?;
            Ok(true)
        } else {
            // A page that routed itself through history has still navigated
            // (SPA pushState adoption — see fork_virtual_url.rs).
            Ok(self.sync_virtual_url())
        }
    }

    pub async fn navigate(&mut self, url_str: &str) -> Result<(), PageError> {
        self.navigate_with_wait(url_str, crate::lifecycle::WaitUntil::Load)
            .await
    }

    pub async fn navigate_with_wait(
        &mut self,
        url_str: &str,
        wait_until: crate::lifecycle::WaitUntil,
    ) -> Result<(), PageError> {
        self.navigate_with_wait_post(url_str, wait_until, "GET", "")
            .await
    }

    pub async fn navigate_with_wait_post(
        &mut self,
        url_str: &str,
        wait_until: crate::lifecycle::WaitUntil,
        method: &str,
        body: &str,
    ) -> Result<(), PageError> {
        // Direct automation navigations carry no referrer (upstream edb1785:
        // only document-initiated navigations set one; the JS-triggered chain
        // inside the inner loop stamps each subsequent hop).
        self.navigate_with_wait_post_ref(url_str, wait_until, method, body, "")
            .await
    }

    /// Page-scoped navigation deadline: `set_navigation_timeout` when the
    /// automation request carries an explicit timeout, else
    /// `DITING_NAV_TIMEOUT_MS` (default 30s). Complements the env var the
    /// way upstream does (structured field over process-wide default).
    pub(super) fn navigation_timeout(&self) -> tokio::time::Duration {
        let ms = self.navigation_timeout_ms.unwrap_or_else(|| {
            diting_env::env_knobs::nav_timeout_ms(
                diting_env::env_knobs::DEFAULT_PAGE_NAV_TIMEOUT_MS,
            )
        });
        tokio::time::Duration::from_millis(ms)
    }

    /// Set a page-scoped navigation deadline in milliseconds; `None` restores
    /// the process-wide default.
    pub fn set_navigation_timeout(&mut self, ms: Option<u64>) {
        self.navigation_timeout_ms = ms;
    }

    pub async fn navigate_with_wait_post_initiator(
        &mut self,
        url_str: &str,
        wait_until: crate::lifecycle::WaitUntil,
        method: &str,
        body: &str,
        initial_referrer: &str,
    ) -> Result<(), PageError> {
        self.navigate_with_wait_post_ref(url_str, wait_until, method, body, initial_referrer)
            .await
    }

    pub(super) async fn navigate_with_wait_post_ref(
        &mut self,
        url_str: &str,
        wait_until: crate::lifecycle::WaitUntil,
        method: &str,
        body: &str,
        initial_referrer: &str,
    ) -> Result<(), PageError> {
        // The initiating document's contribution to `document.referrer` on
        // the first hop. Empty for direct automation navigations; the page's
        // own pending navigation (process_pending_navigation) passes a
        // strict-origin-when-cross-origin value here. Subsequent hops of a
        // JS-triggered chain are stamped inside the inner loop.
        self.draft().set_referrer(initial_referrer);
        // Hard ceiling on a single end-to-end navigation. Without this a slow
        // primary fetch or a runaway settle loop can hold the V8 lock for
        // arbitrarily long (we've measured 60+ seconds on JS-heavy news
        // sites), wedging every other in-flight CDP request because the
        // dispatcher holds the lock across the entire handler. 30 seconds
        // matches the clients' 30s read timeout — the worst case is
        // one slow primary GET plus one slow JS-redirect chain step. Override
        // with `DITING_NAV_TIMEOUT_MS=NN`, or set a page-scoped deadline when
        // the automation request already has an explicit timeout.
        let nav_timeout = self
            .navigation_timeout()
            .min(std::time::Duration::from_secs(86_400));
        let nav_timeout_ms = nav_timeout.as_millis() as u64;
        let now0 = tokio::time::Instant::now();
        let nav_deadline = now0.checked_add(nav_timeout).unwrap_or(now0);
        let epoch_before_call = self.navigation_epoch;
        // Fresh progress cell contents for this attempt: the observer (the
        // /fetch starvation checkpoint) may have cloned the Arc before
        // calling in, and must not see the previous attempt's commit or
        // script counts.
        self.nav_progress.reset();

        let result = match tokio::time::timeout(
            nav_timeout,
            self.navigate_with_wait_post_inner(url_str, wait_until, method, body, nav_deadline),
        )
        .await
        {
            Ok(r) => r,
            Err(_) => {
                // #101: one deadline, four different failures. Name the
                // phase and the document that is actually live — computed
                // BEFORE `Failed` overwrites the lifecycle evidence.
                let epoch = self.navigation_epoch;
                let committed = self.realm_epoch == epoch;
                let committed_earlier_hop = !committed && self.realm_epoch > epoch_before_call;
                let doc_received = self
                    .network_events
                    .iter()
                    .any(|e| e.nav == epoch && e.resource_type == "Document");
                let active = if committed || committed_earlier_hop {
                    self.url_string()
                } else if self.carried_network_url.is_empty() {
                    "about:blank".to_string()
                } else {
                    self.carried_network_url.clone()
                };
                let phase = if committed {
                    match self.lifecycle {
                        crate::lifecycle::LifecycleState::Loading => {
                            "document committed, scripts/settle still running"
                        }
                        _ => "loaded after the deadline raced",
                    }
                } else if committed_earlier_hop {
                    "document committed, client redirect still in flight"
                } else if doc_received {
                    "document received, not yet committed"
                } else {
                    "document fetch in flight"
                };
                if committed_earlier_hop {
                    self.lifecycle = crate::lifecycle::LifecycleState::Loaded;
                } else {
                    self.lifecycle = crate::lifecycle::LifecycleState::Failed;
                }
                Err(PageError::NetworkError(format!(
                    "navigation exceeded {nav_timeout_ms}ms deadline ({phase}; \
                     active document: {active}; requested: {url_str}; navigation #{epoch} — \
                     /network rows carry the generation as \"nav\")"
                )))
            }
        };
        if result.is_err() {
            // The attempt did not commit this draft (or a later chain hop
            // staged a referrer it never navigated). Drop it and any in-flight
            // preload state so timed-out navigations never leak prefetched
            // script/module handles into the next navigation.
            self.pending_document = None;
            self.preloaded_scripts.clear();
            self.preloaded_module_graph = None;
            if let Some(js) = self.js.as_ref() {
                js.clear_pending_module_preloads();
            }
        }
        result
    }

    async fn navigate_with_wait_post_inner(
        &mut self,
        url_str: &str,
        wait_until: crate::lifecycle::WaitUntil,
        method: &str,
        body: &str,
        nav_deadline: tokio::time::Instant,
    ) -> Result<(), PageError> {
        let mut current_url = url_str.to_string();
        let mut current_method = method.to_string();
        let mut current_body = body.to_string();
        let mut visited_client_urls = std::collections::HashSet::new();
        visited_client_urls.insert(current_url.clone());
        // This cap counts documents in a JS-initiated navigation chain
        // (location/form hops), not HTTP 3xx redirects — those are budgeted
        // separately (20) by the net client. The low default is right: it is
        // what stops a page that resets `location` on every load. But a
        // legitimate long chain (SSO handover across providers) must be
        // raisable by the operator — env knob in the shape of
        // DITING_NAV_TIMEOUT_MS (obscura#664).
        let chain_limit = std::env::var("DITING_NAV_CHAIN_LIMIT")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
            .filter(|&n| n > 0)
            .unwrap_or(10);
        for chain in 0..chain_limit {
            self.document_completely_loaded = false;
            self.navigate_single(
                &current_url,
                wait_until,
                &current_method,
                &current_body,
                nav_deadline,
            )
            .await?;
            if self.parked_nav.is_some() {
                // Committed at a blocking script: the actor resumes the rest.
                return Ok(());
            }
            visited_client_urls.insert(self.url_string());
            let blank_offset = usize::from(
                self.history.first().map(String::as_str) == Some("about:blank")
                    && self.url_string() != "about:blank",
            );
            let history_jump = self
                .take_pending_history_jump()
                .filter(|&t| t >= 0)
                .map(|t| t as usize + blank_offset)
                .filter(|&t| t != self.history_index && t < self.history.len());
            if let Some(t) = history_jump {
                let target_url = self.history[t].clone();
                self.history_index = t;
                current_url = target_url;
                current_method = "GET_TRAVERSE".to_string();
                current_body.clear();
                if chain + 1 == chain_limit {
                    return Err(PageError::TooManyClientNavigations(chain_limit));
                }
                continue;
            }
            let mut next_hop = self.take_pending_navigation_with_mode();
            if let Some((ref target_url, _, _)) = next_hop {
                let _ = self.sync_virtual_url_for_pending(target_url);
            }
            if next_hop.is_none()
                && wait_until != crate::lifecycle::WaitUntil::DomContentLoaded
                && let Some((delay_secs, meta_target)) = self.pending_meta_refresh_redirect()
                && !visited_client_urls.contains(&meta_target)
            {
                if delay_secs > 0.0 {
                    let wait_ms = ((delay_secs * 1000.0) as u64).min(1_000);
                    if wait_ms > 0 {
                        self.settle(wait_ms).await;
                    }
                    next_hop = self.take_pending_navigation_with_mode();
                }
                if next_hop.is_none() {
                    next_hop = Some((meta_target, "GET_REPLACE".to_string(), String::new()));
                }
            }
            if let Some((next_url, next_method, next_body)) = next_hop {
                if cross_scheme_to_file(&current_url, &next_url) {
                    // SOP gate. A web page must not be able to drive
                    // a navigation to file:// and then read the loaded
                    // document. Without this an http(s) page sets
                    // window.onload, calls location.href = "file:..."
                    // and harvests document.body from a local file
                    // once the new document loads.
                    tracing::warn!(
                        "blocking JS-initiated cross-scheme navigation to file: {} -> {}",
                        current_url,
                        next_url,
                    );
                    break;
                }
                tracing::info!(
                    "client-triggered navigation chain: {} {} -> {}",
                    current_method,
                    current_url,
                    next_url
                );
                // The chain step is document-initiated: the new document sees
                // the strict-origin-when-cross-origin referrer of this one.
                let referrer = Url::parse(&self.url_string())
                    .ok()
                    .and_then(|src| {
                        Url::parse(&next_url).ok().map(|dst| {
                            diting_net::client::HttpClient::navigation_referrer(&src, &dst)
                        })
                    })
                    .unwrap_or_default();
                self.draft().set_referrer(&referrer);
                visited_client_urls.insert(next_url.clone());
                current_url = next_url;
                // WHATWG HTML §7.4.2: a client navigation triggered before the
                // outgoing document finished loading replaces its entry rather
                // than trapping Back in a redirect loop. Once `load` has
                // completed, a subsequent `location` assignment pushes a normal
                // session-history entry so `history.back()` returns here.
                current_method = if next_method == "GET" && !self.document_completely_loaded {
                    "GET_REPLACE".to_string()
                } else {
                    next_method
                };
                current_body = next_body;
                if chain + 1 == chain_limit {
                    // Hit the cap and the page still wants to keep
                    // chaining. Surface that as an error instead of
                    // returning Ok(()) so callers can distinguish a
                    // successful load from a redirect storm.
                    return Err(PageError::TooManyClientNavigations(chain_limit));
                }
                continue;
            }
            break;
        }
        Ok(())
    }

    pub fn navigate_blank(&mut self) {
        self.pending_parser_media.clear();
        self.deferred_parser_media = None;
        self.snapshot_session_storage();
        if let Some(js) = self.js.as_mut() {
            let calls = js.take_pending_console_calls();
            self.push_suspended_console(calls);
        }
        self.js = None;
        self.clear_response_bodies();
        self.url = Some(Url::parse("about:blank").unwrap());
        self.dom = Some(parse_html(
            "<!DOCTYPE html><html><head></head><body></body></html>",
        ));
        // about:blank keeps the previous document's encoding and referrer
        // policy — this path never cleared them. The hop's referrer was
        // staged on the draft; a direct call has no draft and only clears
        // title, content type, and url on the live document. The realm is
        // already dropped, so mutating the live document does not change
        // one JS can still see.
        if let Some(pending) = self.pending_document.take() {
            self.document.set_referrer(&pending.referrer());
        }
        self.document.set_title("");
        self.document.set_content_type("");
        self.document.set_url("about:blank");
        self.lifecycle = LifecycleState::Loaded;
    }

    pub fn url_string(&self) -> String {
        self.url
            .as_ref()
            .map(|u| u.to_string())
            .unwrap_or_else(|| "about:blank".to_string())
    }
}
