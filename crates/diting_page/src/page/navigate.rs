//! Navigation and settle: the navigate family (document fetch, redirect
//! chains, referrer/history bookkeeping) plus the event-loop settle/pump
//! family sessions drive between actions. Split from page/mod.rs
//! (ARCHITECTURE.md P2 batch 3); behavior unchanged. This module names the
//! page helpers a navigation calls.

use diting_dom::{parse_html, DomTree};
use diting_net::{NetError, Response};
use url::Url;

use super::load::{decode_data_uri, subresource_allowed};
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

/// Document base for a commit-time stylesheet. The first `<base href>` in
/// the parse tree, resolved against the document URL; otherwise the
/// document URL. These sheets are fetched before the JS realm owns the
/// DOM, so this reads the parse tree directly — the same rule as
/// [`Page::resolve_base_url`].
fn stylesheet_base(doc_url: &Url, dom: &DomTree) -> Url {
    // Tag walk, not `base[href]`: the attribute form does not match on this
    // parse tree, so a present <base href="/"> was ignored and the sheet
    // was joined against the document path.
    let href = dom
        .query_selector_all("base")
        .ok()
        .into_iter()
        .flatten()
        .find_map(|nid| {
            dom.get_node(nid).and_then(|n| {
                n.get_attribute("href")
                    .map(|s| s.to_string())
                    .filter(|s| !s.is_empty())
            })
        });
    match href {
        Some(href) => doc_url.join(&href).unwrap_or_else(|_| doc_url.clone()),
        None => doc_url.clone(),
    }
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
    /// Fetch the main document. Stealth mode bypasses the tracing client —
    /// the wreq-backed stealth transport has no callback hook (and stealth
    /// pages are exactly the ones whose observers should not double-fire on
    /// a side channel); observers still see scripts/stylesheets/fetches.
    pub(super) async fn fetch_document(&self, url: &Url) -> Result<Response, NetError> {
        // CDP Fetch interception covers navigation documents too (Playwright
        // `page.route` / Puppeteer `setRequestInterception`). The document
        // request parks on the same resolution channel as a script-initiated
        // fetch; the load task runs spawned off the CDP loop, so the bridge
        // can answer it from a later command or the idle pump. No answer
        // inside the shared resolution timeout → fall through to the real
        // request (Continue semantics). Intercept resolution `Continue`
        // overrides (url/method/headers rewrites) are not applied to
        // documents — clients rewrite the bare `route.continue_()` case in
        // practice, and honored rewrites would need re-running the SSRF gate
        // on the substituted URL before commit.
        if let Some(tx) = &self.intercept_tx {
            let (resolver, rx) = tokio::sync::oneshot::channel();
            let mut headers = std::collections::HashMap::new();
            if let Ok(ua) = self.http_client.user_agent.try_read() {
                headers.insert("User-Agent".to_string(), ua.clone());
            }
            let request = diting_js::ops::InterceptedRequest {
                url: url.to_string(),
                method: "GET".to_string(),
                headers,
                post_data: None,
                resource_type: "Document".to_string(),
                request_id: String::new(),
                response_status: None,
                response_headers: None,
                response_body: None,
                resolver,
            };
            if tx.send(request).is_ok() {
                let timeout_ms = diting_js::ops::INTERCEPT_RESOLUTION_TIMEOUT_MS
                    .load(std::sync::atomic::Ordering::Relaxed);
                match tokio::time::timeout(std::time::Duration::from_millis(timeout_ms), rx).await {
                    Ok(Ok(diting_js::ops::InterceptResolution::Fulfill {
                        status,
                        headers,
                        body,
                    })) => {
                        return Ok(Response {
                            url: url.clone(),
                            status,
                            headers,
                            body,
                            redirected_from: Vec::new(),
                            redirect_hops: Vec::new(),
                            request_headers: std::collections::HashMap::new(),
                            from_cache: false,
                        });
                    }
                    Ok(Ok(diting_js::ops::InterceptResolution::Fail { reason })) => {
                        return Err(NetError::Network(format!(
                            "request blocked by client, reason: {reason}"
                        )));
                    }
                    // Continue / dropped resolver / timeout: real request below.
                    Ok(Ok(_)) | Ok(Err(_)) | Err(_) => {}
                }
            }
        }
        // A JS/link-initiated navigation carries the referring document's
        // URL per browser semantics; direct automation navigations leave
        // the staged referrer empty (edb1785) and go out bare. `facts`
        // prefers the in-flight draft: the live document still belongs to
        // the outgoing realm.
        let staged_referrer = self.facts().referrer();
        let referrer = if staged_referrer.is_empty() {
            None
        } else {
            Some(staged_referrer.as_str())
        };
        self.http_client
            .fetch_with_callbacks(
                url,
                Some(&self.callbacks),
                diting_net::ResourceType::Document,
                referrer,
            )
            .await
    }

    pub fn take_pending_navigation(&self) -> Option<(String, String, String)> {
        if let Some(js) = &self.js {
            js.take_pending_navigation()
        } else {
            None
        }
    }

    fn take_pending_navigation_with_mode(&mut self) -> Option<(String, String, String)> {
        let (url, mut method, body) = self.take_pending_navigation()?;
        if method == "GET" {
            if let Some(js) = self.js.as_mut() {
                let is_replace = js
                    .evaluate("(function(){var r=!!globalThis.__diting_nav_replace;globalThis.__diting_nav_replace=false;return r;})()")
                    .ok()
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                if is_replace {
                    method = "GET_REPLACE".to_string();
                }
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

    /// Drain any downloads captured during navigation (`Content-Disposition:
    /// attachment` or `<a download>`).
    pub fn take_downloads(&mut self) -> Vec<super::PageDownload> {
        std::mem::take(&mut self.pending_downloads)
    }

    pub async fn process_pending_navigation(&mut self) -> Result<bool, PageError> {
        // Session-history jump (history.back/forward past this document's
        // boundaries — obscura#1105): navigate to the EXISTING entry, never
        // append. A stale or out-of-range target (hostile page, raced CDP
        // edit) falls through to the regular pending-navigation arm.
        let history_jump = self
            .take_pending_history_jump()
            .filter(|&t| t >= 0)
            .map(|t| t as usize)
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
                .navigate_with_wait_post_ref(
                    &url,
                    crate::lifecycle::WaitUntil::Load,
                    "GET_TRAVERSE",
                    "",
                    "",
                )
                .await;
            if result.is_err() {
                // The outgoing document is still live (obscura#920 failed-nav
                // semantics): restore the cursor it was seeded with.
                self.history_index = prev_index;
            }
            return result.map(|_| true);
        }
        if let Some((url, method, body)) = self.take_pending_navigation_with_mode() {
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
            self.navigate_with_wait_post_ref(
                &url,
                crate::lifecycle::WaitUntil::Load,
                &method,
                &body,
                &source_url,
            )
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
            std::env::var("DITING_NAV_TIMEOUT_MS")
                .ok()
                .and_then(|s| s.parse().ok())
                .unwrap_or(30_000)
        });
        tokio::time::Duration::from_millis(ms)
    }

    /// Set a page-scoped navigation deadline in milliseconds; `None` restores
    /// the process-wide default.
    pub fn set_navigation_timeout(&mut self, ms: Option<u64>) {
        self.navigation_timeout_ms = ms;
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
        let nav_timeout = self.navigation_timeout();
        let nav_timeout_ms = nav_timeout.as_millis() as u64;
        let nav_deadline = tokio::time::Instant::now() + nav_timeout;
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
            // staged a referrer it never navigated). Drop it so the live
            // document stays the one the realm shows.
            self.pending_document = None;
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
            self.navigate_single(
                &current_url,
                wait_until,
                &current_method,
                &current_body,
                nav_deadline,
            )
            .await?;
            visited_client_urls.insert(self.url_string());
            let mut next_hop = self.take_pending_navigation_with_mode();
            if next_hop.is_none() && wait_until != crate::lifecycle::WaitUntil::DomContentLoaded {
                if let Some((delay_secs, meta_target)) = self.pending_meta_refresh_redirect() {
                    if !visited_client_urls.contains(&meta_target) {
                        if delay_secs > 0.0 {
                            let wait_ms = ((delay_secs * 1000.0) as u64).min(1_000);
                            if wait_ms > 0 {
                                self.settle(wait_ms).await;
                            }
                            next_hop = self.take_pending_navigation_with_mode();
                        }
                        if next_hop.is_none() {
                            next_hop =
                                Some((meta_target, "GET_REPLACE".to_string(), String::new()));
                        }
                    }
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
                // than trapping Back in a redirect loop.
                current_method = if next_method == "GET" {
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

    async fn navigate_single(
        &mut self,
        url_str: &str,
        wait_until: crate::lifecycle::WaitUntil,
        method: &str,
        body: &str,
        nav_deadline: tokio::time::Instant,
    ) -> Result<(), PageError> {
        let url = Url::parse(url_str).map_err(|e| PageError::InvalidUrl(e.to_string()))?;
        // Navigation phase clocks (DITING_NAV_TIMING): permanent forensics
        // for the navigation-lifecycle campaign — which phase the fixed
        // per-navigation cost actually lives in.
        let t_nav = std::time::Instant::now();

        // The outgoing document's events must outlive this navigation: the
        // CDP drain that emits Network events only runs after the new
        // document settles, `network_events` is reset below, and `init_js`
        // swaps the runtime whose queue still holds script-initiated
        // fetch/XHR events. Sync those into the page-side list now and
        // carry the whole thing across (obscura #920 shape — and broader
        // than the history-jump case there: every navigation dropped them).
        self.sync_js_network_events();
        self.carried_network_url = self.url_string();
        let mut outgoing = std::mem::take(&mut self.network_events);
        self.carried_network_events.append(&mut outgoing);
        const MAX_CARRIED_NETWORK_EVENTS: usize = 2000;
        if self.carried_network_events.len() > MAX_CARRIED_NETWORK_EVENTS {
            let excess = self.carried_network_events.len() - MAX_CARRIED_NETWORK_EVENTS;
            self.carried_network_events.drain(..excess);
        }

        // A new navigation attempt begins: bump the generation so every
        // row recorded below attributes to it (#101). After the sync above,
        // which stamps the outgoing document's drained rows with the old
        // epoch.
        self.navigation_epoch += 1;
        self.lifecycle = LifecycleState::Loading;

        if url.scheme() == "about" {
            self.redirect_chain.clear();
            self.navigate_blank();
            self.commit_navigation_history(method);
            self.deferred_blank_realm = true;
            return Ok(());
        }

        let t_fetch = std::time::Instant::now();
        let response = if url.scheme() == "data" {
            let content_type = url_str
                .strip_prefix("data:")
                .and_then(|s| s.split(',').next())
                .unwrap_or("text/html")
                .split(';')
                .next()
                .unwrap_or("text/html")
                .to_string();
            let body_bytes = decode_data_uri(url_str).unwrap_or_default();
            let mut headers = std::collections::HashMap::new();
            headers.insert("content-type".to_string(), content_type);
            Ok(diting_net::Response {
                url: url.clone(),
                status: 200,
                headers,
                body: body_bytes,
                redirected_from: Vec::new(),
                redirect_hops: Vec::new(),
                request_headers: std::collections::HashMap::new(),
                from_cache: false,
            })
        } else if let Some(boundary) = method.strip_prefix("POST_MULTIPART:") {
            let staged_referrer = self.facts().referrer();
            let doc_referrer = if !staged_referrer.is_empty() {
                Some(staged_referrer)
            } else {
                self.url
                    .as_ref()
                    .filter(|u| matches!(u.scheme(), "http" | "https"))
                    .map(|u| u.to_string())
                    .or_else(|| Some(url.to_string()))
            };
            let raw = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, body)
                .unwrap_or_else(|_| body.as_bytes().to_vec());
            let content_type = format!("multipart/form-data; boundary={boundary}");
            self.http_client
                .post_body_with_content_type_and_callbacks(
                    &url,
                    raw,
                    &content_type,
                    Some(&self.callbacks),
                    diting_net::ResourceType::Document,
                    doc_referrer.as_deref(),
                )
                .await
        } else if method == "POST" {
            // The submitting document initiates the POST: it is both the
            // Referer (policy-trimmed per hop) and the Origin source.
            let staged_referrer = self.facts().referrer();
            let doc_referrer = if !staged_referrer.is_empty() {
                Some(staged_referrer)
            } else {
                self.url
                    .as_ref()
                    .filter(|u| matches!(u.scheme(), "http" | "https"))
                    .map(|u| u.to_string())
                    .or_else(|| Some(url.to_string()))
            };
            self.http_client
                .post_form_with_callbacks(
                    &url,
                    body,
                    Some(&self.callbacks),
                    diting_net::ResourceType::Document,
                    doc_referrer.as_deref(),
                )
                .await
        } else if matches!(method, "GET" | "GET_REPLACE" | "GET_TRAVERSE")
            && self.prefetched_document.as_ref().is_some_and(|(u, _)| {
                u == url.as_str() || Url::parse(u).ok().as_ref() == Some(&url)
            })
        {
            let (_, prefetched) = self.prefetched_document.take().unwrap();
            self.subresource_transport()
                .notify_observers(&url, diting_net::ResourceType::Document, &prefetched)
                .await;
            Ok(prefetched)
        } else {
            self.fetch_document(&url).await
        }
        .map_err(|e| {
            self.lifecycle = LifecycleState::Failed;
            let log_method = if method.starts_with("POST_MULTIPART:") {
                "POST"
            } else if matches!(method, "GET_REPLACE" | "GET_TRAVERSE") {
                "GET"
            } else {
                method
            };
            // The document never came: the log says so, as a browser's does.
            self.record_failed_network_event(
                url.as_str(),
                log_method,
                "Document",
                e.to_string(),
                e.failure(),
            );
            PageError::from(e)
        })?;
        let fetch_ms = t_fetch.elapsed().as_micros();
        self.nav_progress.note_doc_received();
        if self.abort_on_cn_geo_redirect
            && diting_env::routing::is_cn_geo_redirect(url.as_str(), response.url.as_str())
        {
            let mut redirect_chain: Vec<String> = response
                .redirected_from
                .iter()
                .map(ToString::to_string)
                .collect();
            redirect_chain.push(response.url.to_string());
            self.lifecycle = LifecycleState::Failed;
            return Err(PageError::CnGeoRedirect {
                requested: url.to_string(),
                landed: response.url.to_string(),
                redirect_chain,
            });
        }
        let t_parse = std::time::Instant::now();

        let log_method = if method.starts_with("POST_MULTIPART:") {
            "POST"
        } else if method.starts_with("DOWNLOAD:")
            || matches!(method, "GET_REPLACE" | "GET_TRAVERSE")
        {
            "GET"
        } else {
            method
        };
        let prev_origin = Url::parse(&self.carried_network_url)
            .ok()
            .filter(|u| matches!(u.scheme(), "http" | "https"))
            .map(|u| u.origin().ascii_serialization());
        let next_origin = matches!(response.url.scheme(), "http" | "https")
            .then(|| response.url.origin().ascii_serialization());
        let is_attachment = response
            .header("content-disposition")
            .is_some_and(|cd| cd.to_ascii_lowercase().contains("attachment"));
        if !is_attachment && prev_origin.is_some() && prev_origin != next_origin {
            self.response_bodies.clear();
            self.response_body_order.clear();
        }
        self.record_network_event_with_body(
            url.as_str(),
            log_method,
            "Document",
            response.status,
            &response.headers,
            &response.request_headers,
            &response.body,
        );
        if response.from_cache {
            self.mark_last_network_event_from_cache();
        }
        if !response.redirect_hops.is_empty() {
            self.fill_redirect_trail(response.url.to_string(), response.redirect_hops.clone());
        }

        let forced_download = method.strip_prefix("DOWNLOAD:");
        let disposition = response
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("content-disposition"))
            .map(|(_, v)| v.as_str());
        let is_attachment = disposition
            .map(|d| {
                d.trim_start()
                    .to_ascii_lowercase()
                    .starts_with("attachment")
            })
            .unwrap_or(false);
        if forced_download.is_some() || is_attachment {
            let suggested_filename = forced_download
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| disposition.and_then(extract_disposition_filename))
                .or_else(|| {
                    response
                        .url
                        .path_segments()
                        .and_then(|mut segs| segs.next_back())
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                })
                .unwrap_or_else(|| "download".to_string());
            self.pending_downloads.push(super::PageDownload {
                url: response.url.to_string(),
                suggested_filename,
                bytes: response.body,
            });
            // Keep the live document intact; undo any `__virtualUrl` preview
            // set by `location.assign` before the attachment response arrived.
            if let Some(js) = self.js.as_mut() {
                let _ = js.evaluate("globalThis.__virtualUrl = null;");
            }
            self.lifecycle = LifecycleState::Loaded;
            return Ok(());
        }

        // Honor the response charset: HTTP Content-Type → <meta charset> sniff
        // in the first 1KB → UTF-8 fallback. Without this, every non-UTF-8
        // page (GBK, Big5, Shift-JIS, Windows-125x, EUC-KR, ISO-8859-x)
        // came through as replacement characters.
        let (body_text, encoding_name) =
            diting_net::decode_response_with_name(&response.body, response.content_type());
        let draft = self.draft();
        draft.set_encoding(encoding_name);
        // Main-response MIME (lowercased, parameters stripped) backs
        // `document.contentType`. An absent Content-Type stays empty so the
        // JS layer keeps its URL-sniffing fallback. The local is what the
        // svg / plain-text branch below reads — the draft is not committed
        // yet, and the live document must not move.
        let content_type = response
            .content_type()
            .map(|ct| ct.split(';').next().unwrap_or("").trim().to_lowercase())
            .filter(|ct| !ct.is_empty());
        draft.set_content_type(content_type.as_deref().unwrap_or(""));
        // Referrer Policy §"Determine request's Referrer Policy": a policy
        // delivered via the response header wins outright over <meta>. Keep
        // only the last valid comma token (invalid ones are skipped).
        draft.set_referrer_policy(
            &response
                .header("referrer-policy")
                .and_then(diting_js::ops::last_valid_referrer_token)
                .unwrap_or_default(),
        );
        // A bare SVG document navigated as a document (content-type
        // image/svg+xml; the html5 parser wraps it in html>body>svg):
        // Chrome sizes the root svg at 100%x100% of the initial containing
        // block with no body UA margin. Reproduce that by injecting the
        // effective viewport as width/height attributes on the root svg
        // (author attributes win — only absent ones are filled in) plus a
        // head style resetting the body margin. The replaced-leaf intrinsic
        // arm and the viewBox meet scaling (svg.rs) do the rest. Layout
        // only runs in the screenshot pipeline, so the whole branch gates
        // with it.
        #[cfg(feature = "screenshot")]
        let dom = {
            let is_svg_doc = response
                .content_type()
                .is_some_and(|ct| ct.starts_with("image/svg"));
            if is_svg_doc {
                let dom = parse_html(&format!(
                    "<style>html,body{{margin:0;padding:0}}</style>{body_text}"
                ));
                if let Some(svg_id) = dom.query_selector("svg").ok().flatten() {
                    let (vw, vh) = self.effective_viewport();
                    dom.with_node_mut(svg_id, |n| {
                        if n.get_attribute("width").is_none() {
                            n.set_attribute("width", vw.to_string());
                        }
                        if n.get_attribute("height").is_none() {
                            n.set_attribute("height", vh.to_string());
                        }
                    });
                }
                dom
            } else if content_type
                .as_deref()
                .is_some_and(renders_as_text_document)
            {
                plain_text_document(&body_text)
            } else {
                parse_html(&body_text)
            }
        };
        #[cfg(not(feature = "screenshot"))]
        let dom = if content_type
            .as_deref()
            .is_some_and(renders_as_text_document)
        {
            plain_text_document(&body_text)
        } else {
            parse_html(&body_text)
        };

        let parse_ms = t_parse.elapsed().as_micros();
        let t_css = std::time::Instant::now();

        let title = dom
            .query_selector("title")
            .ok()
            .flatten()
            .map(|title_id| dom.text_content(title_id))
            .unwrap_or_default();
        draft.set_title(&title);

        let doc_csp = super::scripts_security::extract_document_csp(&response.headers, &dom);

        type StylesheetLinkSpec = (String, Option<String>, Option<String>, Option<String>);
        let (media_vp, media_type, media_overrides) = self.media_eval_environment();
        let stylesheet_links: Vec<StylesheetLinkSpec> = dom
            .query_selector_all("link")
            .unwrap_or_default()
            .iter()
            .filter_map(|&nid| {
                let node = dom.get_node(nid)?;
                let rel = node.get_attribute("rel")?;
                let mut has_stylesheet = false;
                let mut has_alternate = false;
                for tok in rel.split_ascii_whitespace() {
                    if tok.eq_ignore_ascii_case("stylesheet") {
                        has_stylesheet = true;
                    } else if tok.eq_ignore_ascii_case("alternate") {
                        has_alternate = true;
                    }
                }
                if !has_stylesheet || has_alternate || node.get_attribute("disabled").is_some() {
                    return None;
                }
                if let Some(media) = node.get_attribute("media") {
                    let trimmed = media.trim();
                    if !trimmed.is_empty()
                        && !diting_js::media_query_applies_with(
                            trimmed,
                            media_vp,
                            media_type,
                            &media_overrides,
                        )
                    {
                        return None;
                    }
                }
                Some((
                    node.get_attribute("href")?.to_string(),
                    node.get_attribute("nonce").map(str::to_string),
                    node.get_attribute("integrity").map(str::to_string),
                    node.get_attribute("crossorigin").map(str::to_string),
                ))
            })
            .collect();

        let sheet_base = stylesheet_base(&response.url, &dom);
        let mut css_fetch_urls: Vec<(String, diting_net::ResourceType)> = Vec::new();
        let mut seen_css_urls: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut css_sec_meta: std::collections::HashMap<String, (Option<String>, Option<String>)> =
            std::collections::HashMap::new();
        let mut pre_rejected_css_urls: Vec<String> = Vec::new();
        for (href, nonce, integrity, crossorigin) in &stylesheet_links {
            let full_url = if href.starts_with("http://") || href.starts_with("https://") {
                href.clone()
            } else {
                sheet_base
                    .join(href)
                    .map(|u| u.to_string())
                    .unwrap_or_else(|_| href.clone())
            };
            if !subresource_allowed(Some(&response.url), &full_url) {
                tracing::warn!(
                    "blocking cross-scheme <link rel=stylesheet href>: page={} href={}",
                    response.url,
                    full_url,
                );
                continue;
            }
            if self.url_blocked(&full_url) {
                tracing::info!("Blocked stylesheet by Network.setBlockedURLs: {}", full_url);
                continue;
            }
            if !doc_csp.is_empty() {
                let allowed = Url::parse(&full_url).ok().is_some_and(|u| {
                    doc_csp.allows_external_style(Some(&response.url), &u, nonce.as_deref())
                });
                if !allowed {
                    tracing::info!("Blocked stylesheet by CSP: {}", full_url);
                    pre_rejected_css_urls.push(full_url);
                    continue;
                }
            }
            css_sec_meta
                .entry(full_url.clone())
                .or_insert_with(|| (integrity.clone(), crossorigin.clone()));
            if seen_css_urls.insert(full_url.clone()) {
                let css_rt = diting_net::ResourceType::for_stylesheet(crossorigin.as_deref());
                css_fetch_urls.push((full_url, css_rt));
            }
        }

        // Preload external `<script src>` and `<link rel="modulepreload">` in
        // the background while stylesheets download (Chrome HTML preload
        // scanner), sharing `subresource_sem` behind pre-claimed CSS permits.
        let preload_script_urls = super::preload::collect_preload_script_urls(
            &dom,
            Some(&response.url),
            Some(&sheet_base),
            |u| self.url_blocked(u),
        );

        let transport = self.subresource_transport();
        let doc_referrer = Some(response.url.to_string());
        // Stylesheets block script execution, never document commit (WHATWG
        // HTML §7.4.2). Cap the default per-sheet wait to half the remaining
        // navigation budget so a stalled sheet after a slow document download
        // still leaves headroom for scripts and DCL/load; an explicit
        // DITING_STYLESHEET_TIMEOUT_MS override keeps operator/test pins exact.
        let sheet_budget_ms = std::env::var("DITING_STYLESHEET_TIMEOUT_MS")
            .ok()
            .and_then(|s| s.parse::<u64>().ok())
            .filter(|&ms| ms > 0)
            .unwrap_or_else(|| {
                let rem_ms = nav_deadline
                    .saturating_duration_since(tokio::time::Instant::now())
                    .as_millis() as u64;
                (rem_ms / 2).clamp(1_000, 10_000)
            });
        // Shared navigation subresource scheduler (48 concurrent HTTP/2 streams,
        // matching `scripts.rs` and `prefetch_module_sources`): render-blocking
        // stylesheets pre-claim up to 32 permits synchronously so CSS gets head-
        // of-line priority while leaving up to 16 streams immediately free for
        // `<script src>` / `modulepreload` / inline-module prefetches on pages
        // with dozens of stylesheets (e.g. 56 CSS links).
        const MAX_CSS_PRECLAIM: usize = 32;
        let subresource_sem = std::sync::Arc::new(tokio::sync::Semaphore::new(48));
        let mut css_handles = Vec::with_capacity(css_fetch_urls.len());
        for (idx, (full_url, css_rt)) in css_fetch_urls.iter().enumerate() {
            let transport = transport.clone();
            let url_str = full_url.clone();
            let css_rt = *css_rt;
            let doc_referrer = doc_referrer.clone();
            let pre_permit = if idx < MAX_CSS_PRECLAIM {
                subresource_sem.clone().try_acquire_owned().ok()
            } else {
                None
            };
            let sem = subresource_sem.clone();
            css_handles.push(tokio::spawn(async move {
                let _permit = match pre_permit {
                    Some(p) => Some(p),
                    None => sem.acquire_owned().await.ok(),
                };
                let parsed =
                    Url::parse(&url_str).unwrap_or_else(|_| Url::parse("about:blank").unwrap());
                let rt_start_ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs_f64() * 1000.0)
                    .unwrap_or(0.0);
                let rt_t0 = std::time::Instant::now();
                let fetched = tokio::time::timeout(
                    tokio::time::Duration::from_millis(sheet_budget_ms),
                    transport.fetch(&parsed, css_rt, doc_referrer.as_deref(), true),
                )
                .await;
                match fetched {
                    Ok(Ok(resp)) => {
                        let dur_ms = rt_t0.elapsed().as_secs_f64() * 1000.0;
                        Some((url_str, resp, rt_start_ms, dur_ms))
                    }
                    Ok(Err(e)) => {
                        tracing::debug!("Failed to fetch stylesheet {}: {}", url_str, e);
                        None
                    }
                    Err(_) => {
                        tracing::warn!(
                            "stylesheet {} exceeded {}ms budget — continuing without it",
                            url_str,
                            sheet_budget_ms
                        );
                        None
                    }
                }
            }));
        }

        let has_module_preloads = preload_script_urls
            .iter()
            .any(|(_, rt)| *rt == diting_net::ResourceType::ModuleScript);
        let module_graph = if has_module_preloads && transport.callbacks.intercept_tx().is_none() {
            let import_map = super::preload::extract_document_import_map(&dom, Some(&sheet_base));
            Some(super::preload::PreloadedModuleGraph::new(
                Some(response.url.clone()),
                import_map,
                self.blocked_urls.clone(),
                transport.clone(),
                30_000,
                subresource_sem.clone(),
                preload_script_urls.iter().map(|(u, _)| u.clone()),
            ))
        } else {
            None
        };
        self.preloaded_scripts = super::preload::spawn_script_prefetches(
            preload_script_urls,
            transport,
            doc_referrer,
            30_000,
            subresource_sem,
            module_graph.as_ref(),
        );
        self.preloaded_module_graph = module_graph;

        let is_quirks_doc = dom.is_quirks();
        let inline_style_imports: Vec<(u32, String)> = dom
            .query_selector_all("style")
            .unwrap_or_default()
            .into_iter()
            .filter_map(|nid| {
                let nonce = dom
                    .get_node(nid)
                    .and_then(|n| n.get_attribute("nonce").map(str::to_string));
                let raw = dom.text_content(nid);
                if !doc_csp.is_empty() && !doc_csp.allows_inline_style(&raw, nonce.as_deref()) {
                    return None;
                }
                raw.as_bytes()
                    .windows(7)
                    .any(|w| w.eq_ignore_ascii_case(b"@import"))
                    .then_some((nid.raw(), raw))
            })
            .collect();

        let t_realm = std::time::Instant::now();
        self.redirect_chain = response
            .redirected_from
            .iter()
            .map(|u| u.to_string())
            .collect();
        let doc_url_for_css = response.url.clone();
        self.url = Some(response.url.clone());
        self.dom = Some(dom);
        self.commit_navigation_history(method);
        self.init_js();
        if !doc_csp.is_empty() {
            if let Some(js) = &self.js {
                js.set_csp(doc_csp);
            }
        }
        let realm_ms = t_realm.elapsed().as_micros();

        let css_transport = self.subresource_transport();
        let blocked_snapshot = self.blocked_urls.clone();
        let mut css_results = Vec::with_capacity(css_handles.len());
        for handle in css_handles {
            css_results.push(handle.await.ok().flatten());
        }
        let mut accepted_css: Vec<(String, String, &'static str, Url)> = Vec::new();
        let mut rejected_css_urls: Vec<String> = pre_rejected_css_urls;
        let mut css_timings: Vec<diting_js::ops::ResourceTimingRecord> = Vec::new();
        for (url_str, resp, rt_start_ms, dur_ms) in css_results.into_iter().flatten() {
            self.record_network_event_with_body(
                &url_str,
                "GET",
                "Stylesheet",
                resp.status,
                &resp.headers,
                &resp.request_headers,
                &resp.body,
            );
            css_timings.push(diting_js::ops::ResourceTimingRecord {
                name: url_str.clone(),
                initiator: "link",
                start_epoch_ms: rt_start_ms,
                duration_ms: dur_ms,
                status: resp.status,
                body_size: resp.body.len(),
                render_blocking: true,
            });
            let (integ_opt, co_opt) = css_sec_meta
                .get(&url_str)
                .map(|(i, c)| (i.as_deref(), c.as_deref()))
                .unwrap_or((None, None));
            if super::scripts_security::subresource_passes_corp_and_sri(
                &resp,
                Some(&doc_url_for_css),
                co_opt,
                integ_opt,
            )
            .is_err()
                || !super::load::should_accept_stylesheet_response(
                    &resp,
                    &doc_url_for_css,
                    is_quirks_doc,
                )
            {
                tracing::debug!(
                    "Ignoring rejected stylesheet {} (status={}, content-type={:?})",
                    url_str,
                    resp.status,
                    resp.content_type()
                );
                rejected_css_urls.push(url_str);
                continue;
            }
            let (raw_css, sheet_enc) = diting_net::decode_css_stylesheet(
                &resp.body,
                resp.content_type(),
                Some(encoding_name),
            );
            accepted_css.push((url_str, raw_css, sheet_enc, resp.url));
        }

        // Expand `@import` trees across all external stylesheets and inline
        // `<style>` blocks concurrently while preserving exact cascade order.
        let ext_expand_futs =
            accepted_css
                .into_iter()
                .map(|(url_str, raw_css, sheet_enc, resp_url)| {
                    let css_transport = &css_transport;
                    let doc_url_for_css = &doc_url_for_css;
                    let blocked_snapshot = &blocked_snapshot;
                    async move {
                        let mut visited = std::collections::HashSet::new();
                        visited.insert(url_str.clone());
                        visited.insert(resp_url.to_string());
                        let css = super::load::expand_css_imports(
                            &raw_css,
                            &resp_url,
                            sheet_enc,
                            doc_url_for_css,
                            is_quirks_doc,
                            css_transport,
                            sheet_budget_ms,
                            0,
                            &visited,
                            blocked_snapshot,
                        )
                        .await;
                        (url_str, css)
                    }
                });
        let inline_expand_futs =
            inline_style_imports
                .into_iter()
                .map(|(style_nid, raw_inline_css)| {
                    let css_transport = &css_transport;
                    let sheet_base = &sheet_base;
                    let doc_url_for_css = &doc_url_for_css;
                    let blocked_snapshot = &blocked_snapshot;
                    async move {
                        let visited = std::collections::HashSet::new();
                        let expanded = super::load::expand_css_imports(
                            &raw_inline_css,
                            sheet_base,
                            encoding_name,
                            doc_url_for_css,
                            is_quirks_doc,
                            css_transport,
                            sheet_budget_ms,
                            0,
                            &visited,
                            blocked_snapshot,
                        )
                        .await;
                        (expanded != raw_inline_css).then(|| {
                            (
                                format!("\u{0}style:{style_nid}"),
                                format!("\u{2}{expanded}"),
                            )
                        })
                    }
                });
        let (css_sources, inline_expanded_opts) = futures::future::join(
            futures::future::join_all(ext_expand_futs),
            futures::future::join_all(inline_expand_futs),
        )
        .await;
        let inline_expanded_sheets: Vec<(String, String)> =
            inline_expanded_opts.into_iter().flatten().collect();

        let css_ms = t_css.elapsed().as_micros();
        let t_scripts = std::time::Instant::now();

        if let Some(js) = &mut self.js {
            let mut sheets: std::collections::HashMap<String, String> =
                css_sources.iter().cloned().collect();
            for (k, v) in inline_expanded_sheets {
                sheets.insert(k, v);
            }
            for u in rejected_css_urls {
                sheets.insert(format!("\u{0}rejected_sheet:{u}"), "1".to_string());
            }
            js.set_ext_sheets(sheets);
            // #126: hand the real fetch timings over with the sheet bodies.
            js.push_resource_timings(css_timings);
        }
        // Inject CSS as a global so any CSS-aware page shim can read the
        // joined text directly (window.__diting_css).
        if !css_sources.is_empty() {
            if let Some(js) = &mut self.js {
                let combined_css = css_sources
                    .iter()
                    .map(|(_, c)| c.as_str())
                    .collect::<Vec<_>>()
                    .join("\n");
                // Use the thorough template-literal escape that
                // covers U+2028 / U+2029 and other control chars.
                // The previous escaper only handled `, \, and ${,
                // letting attacker-controlled CSS containing a raw
                // U+2028 break out of the template literal and run
                // arbitrary JS in the page's V8 realm.
                let escaped = escape_for_js_template_literal(&combined_css);
                let code = format!("globalThis.__diting_css = `{}`;", escaped);
                let _ = js.execute_script("<css>", &code);
            }
        }
        if let Some(js) = &mut self.js {
            let _ = js.execute_script(
                "<iframe-load>",
                "(function() { var rq = [document], seen = new Set(), frames = []; while (rq.length && seen.size < 128) { var r = rq.shift(); if (!r || !r.querySelectorAll || seen.has(r)) continue; seen.add(r); var fs = r.querySelectorAll('iframe[src],iframe[srcdoc],frame[src]'); for (var i = 0; i < fs.length; i++) frames.push(fs[i]); var all = r.querySelectorAll('*'); for (var j = 0; j < all.length && j < 4000; j++) { var sr = all[j]._shadowRoot || all[j].shadowRoot; if (sr && !seen.has(sr)) rq.push(sr); } } for (var k = 0; k < frames.length; k++) { var f = frames[k]; if (f.tagName === 'IFRAME' && f.hasAttribute('srcdoc')) { globalThis.__diting_loadIframeSrc(f, 'about:srcdoc'); continue; } var src = f.getAttribute('src'); if (src && src !== 'about:blank') globalThis.__diting_loadIframeSrc(f, src); } })()",
            );
        }

        // Spec: DOMContentLoaded fires AFTER parser-blocking scripts run,
        // not before. Skipping execute_scripts() on the DCL path meant
        // every inline <script> in the page was silently dropped: form
        // listeners never registered, frameworks never bootstrapped,
        // page.click() handlers were no-ops. Now scripts run regardless
        // of waitUntil and DCL means "DOM parsed AND scripts executed".
        self.execute_scripts(nav_deadline).await;
        let scripts_ms = t_scripts.elapsed().as_micros();

        // One structured line per navigation (DITING_NAV_TIMING). The
        // settled/lifecycle split lives inside `scripts` — the dynamic
        // settle loops run as part of execute_scripts.
        let log_nav_timing = |netidle_ms: u128| {
            if diting_env::env_knobs::nav_timing() {
                tracing::info!(
                    "nav timing [{url_str}]: fetch {}us parse {}us css {}us realm {}us \
                     scripts {}us netidle {}us total {}us",
                    fetch_ms,
                    parse_ms,
                    css_ms,
                    realm_ms,
                    scripts_ms,
                    netidle_ms,
                    t_nav.elapsed().as_micros(),
                );
            }
        };

        self.lifecycle = LifecycleState::DomContentLoaded;

        if wait_until == crate::lifecycle::WaitUntil::DomContentLoaded {
            log_nav_timing(0);
            return Ok(());
        }

        if let Some(js) = &mut self.js {
            if let Ok(new_title) = js.evaluate("document.title") {
                if let Some(t) = new_title.as_str() {
                    self.document.set_title(t);
                }
            }
        }

        self.lifecycle = LifecycleState::Loaded;

        let t_netidle = std::time::Instant::now();
        if matches!(
            wait_until,
            crate::lifecycle::WaitUntil::NetworkIdle0 | crate::lifecycle::WaitUntil::NetworkIdle2
        ) {
            let threshold = match wait_until {
                crate::lifecycle::WaitUntil::NetworkIdle0 => 0,
                crate::lifecycle::WaitUntil::NetworkIdle2 => 2,
                _ => 0,
            };

            // Same hazard as the post-script settle: a synchronous commit can
            // pin the thread past the 5s network-idle deadline. Each pump is
            // bounded per task rather than against the whole idle window, so a
            // slow legitimate commit finishes while one true spin remains cut.
            let deadline = tokio::time::Instant::now() + tokio::time::Duration::from_secs(5);
            let mut idle_since: Option<tokio::time::Instant> = None;

            loop {
                let active = self.http_client.active_requests();
                let now = tokio::time::Instant::now();

                if active <= threshold {
                    if idle_since.is_none() {
                        idle_since = Some(now);
                    }
                    if now.duration_since(idle_since.unwrap())
                        >= tokio::time::Duration::from_millis(500)
                    {
                        break;
                    }
                } else {
                    idle_since = None;
                }

                if now >= deadline {
                    tracing::debug!(
                        "Network idle timeout reached with {} active requests",
                        active
                    );
                    break;
                }

                if let Some(js) = &mut self.js {
                    let _ = js.run_event_loop_until_idle(50).await;
                } else {
                    tokio::time::sleep(tokio::time::Duration::from_millis(100)).await;
                }
            }

            self.lifecycle = LifecycleState::NetworkIdle;
        }

        log_nav_timing(t_netidle.elapsed().as_micros());
        Ok(())
    }

    pub fn navigate_blank(&mut self) {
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

fn extract_disposition_filename(header: &str) -> Option<String> {
    for part in header.split(';').skip(1) {
        let trimmed = part.trim();
        let lower = trimmed.to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix("filename=") {
            let offset = trimmed.len() - rest.len();
            let raw = trimmed[offset..]
                .trim()
                .trim_matches('"')
                .trim_matches('\'');
            if !raw.is_empty() {
                return Some(raw.to_string());
            }
        }
    }
    None
}
