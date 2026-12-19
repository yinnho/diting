//! Network bookkeeping: event recording (page-side and drained script-side
//! rows), retained response bodies, scoped on_request/on_response callbacks
//! and Network.setBlockedURLs, plus the identity overrides (extra headers,
//! user-agent override) CDP's Network/Emulation domains drive. Split from
//! page/mod.rs (ARCHITECTURE.md P2 batch 3); behavior unchanged. This
//! module names the page log and the body-size caps it stores against.

use std::sync::Arc;

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;

use super::{IdentityDefaults, Page};

/// One recorded network exchange (CDP `Network.requestWillBeSent` /
/// `responseReceived` shape). Recorded for every document + subresource
/// fetch and drained from the JS runtime for script-initiated requests;
/// read by the session /network and /har surfaces.
#[derive(Debug, Clone)]
pub struct NetworkEvent {
    /// Order the row was filed in, for the life of the page — a reader
    /// that remembers the last one it saw asks for what came after, however
    /// many navigations have moved the rows since.
    pub seq: u64,
    pub request_id: String,
    pub url: String,
    pub method: String,
    pub resource_type: String,
    /// Navigation generation this row belongs to (#101): the epoch that
    /// was live when the request was issued. `Page.navigation_epoch` is
    /// the current generation — rows whose `nav` is lower are leftovers of
    /// earlier navigation attempts (a timed-out attempt's log is NOT
    /// dropped until the next navigation resets it).
    pub nav: u64,
    pub status: u16,
    /// The REQUEST's outbound header set, lowercased (#97) — what the
    /// CDP `Network.requestWillBeSent` params and the HAR `request.headers`
    /// read. Populated from the transport's wire snapshot (document and
    /// subresource rows) or the fetch walk's hop set (script rows).
    pub headers: std::collections::HashMap<String, String>,
    pub response_headers: Arc<std::collections::HashMap<String, String>>,
    pub body_size: usize,
    pub timestamp: f64,
    /// Set on `status: 0` script-initiated rows that never produced a
    /// servable response (SSRF block, CORS refusal, transport failure).
    /// Navigation/subresource rows leave it `None`.
    pub error: Option<String>,
    /// What `error` was, as a value: how the request failed. `None` on a
    /// row that did not fail, and on a failure nothing classified.
    pub failure: Option<diting_net::NetFailure>,
    /// Where a redirected request actually landed (#203). `url` keeps the
    /// REQUESTED address on every row — a taobao submit that bounced to
    /// error.taobao.com used to read as "never issued" because failure rows
    /// carried only the final target. Empty (or equal to `url`) when the
    /// request never redirected; navigation/subresource rows leave it empty
    /// (their face is the page-level `redirect_chain`, #102).
    pub final_url: String,
    /// The redirect hops followed, in order, each with the 3xx status that
    /// sent it there (#203). Empty when the request went straight through.
    pub redirects: Vec<diting_net::RedirectHop>,
    /// When the request was DISPATCHED (#229). `None` on
    /// navigation/subresource rows (their `timestamp` already stamps early
    /// in the lifecycle); `Some` on script rows, whose `timestamp` is
    /// response completion. The HAR face reads the pair as
    /// startedDateTime + time.
    pub started: Option<f64>,
    /// True when the response was served from the in-memory HTTP cache.
    pub from_cache: bool,
    /// Optional request body (POST/PUT/PATCH) for `Network.getRequestPostData`.
    pub post_data: Option<String>,
}

/// A response body retained for `get_response_body` (upstream #360). Bodies
/// are classified with the Chromium DevTools policy (see
/// `diting_net::decode_devtools_body`): replacement-free text is stored as a
/// string (`base64_encoded = false`, declared-GBK pages included, matching
/// Chrome); opaque or undecodable bodies are stored base64 so
/// `take_response_body_raw` is byte-exact.
#[derive(Debug, Clone)]
pub struct StoredResponseBody {
    pub body: String,
    pub base64_encoded: bool,
}

/// Compact raw-byte body entry stored inside `Page.response_bodies`: avoids
/// eager text decoding and 1.33x base64 inflation on every fetched resource,
/// and lets `alias_response_body` share the same `Arc<Vec<u8>>` without copying.
/// Decoding / base64 encoding runs lazily only when `get_response_body` is called.
#[derive(Debug, Clone)]
pub(super) struct RetainedResponseBody {
    raw: Arc<Vec<u8>>,
    content_type: Option<Arc<str>>,
}

impl RetainedResponseBody {
    fn new(body: &[u8], content_type: Option<&str>) -> Self {
        Self {
            raw: Arc::new(body.to_vec()),
            content_type: content_type.map(Arc::<str>::from),
        }
    }

    fn len(&self) -> usize {
        self.raw.len()
    }

    fn raw_bytes(&self) -> &[u8] {
        &self.raw
    }

    fn into_raw(self) -> Vec<u8> {
        Arc::try_unwrap(self.raw).unwrap_or_else(|arc| (*arc).clone())
    }

    pub(super) fn to_stored(&self) -> StoredResponseBody {
        match diting_net::decode_devtools_body(&self.raw, self.content_type.as_deref()) {
            Some(text) => StoredResponseBody {
                body: text,
                base64_encoded: false,
            },
            None => StoredResponseBody {
                body: BASE64.encode(&*self.raw),
                base64_encoded: true,
            },
        }
    }

    pub(super) fn to_utf8_text(&self) -> String {
        match diting_net::decode_devtools_body(&self.raw, self.content_type.as_deref()) {
            Some(text) => text,
            None => String::from_utf8_lossy(&self.raw).into_owned(),
        }
    }
}

use diting_env::env_knobs::{
    network_body_byte_limit as response_body_byte_limit,
    network_body_entry_limit as response_body_entry_limit,
    network_body_total_byte_limit as response_body_total_byte_limit,
};

/// Maximum retained network events for the current navigation.
const MAX_NETWORK_EVENTS: usize = 2_048;
/// Tighter response-body retention caps when CDP `Network.enable` is not
/// active and no `DITING_NETWORK_BODY_BUFFER_*` env override is set.
/// Static bundles (`Stylesheet`/`Script`/`Image`/`Font`) above 64 KiB are
/// skipped outright, while API/document payloads keep a 1 MiB single / 2 MiB
/// total budget so large JSON tables and receipts are never dropped silently.
const NON_CDP_BODY_ENTRY_LIMIT: usize = 96;
const NON_CDP_BODY_BYTE_LIMIT: usize = 1024 * 1024;
const NON_CDP_DOC_BODY_BYTE_LIMIT: usize = 1024 * 1024;
const NON_CDP_BODY_TOTAL_BYTE_LIMIT: usize = 2 * 1024 * 1024;
const NON_CDP_SUBRESOURCE_BODY_CAP: usize = 64 * 1024;
const IDLE_NON_CDP_BODY_TOTAL_BYTE_LIMIT: usize = 1024 * 1024;

#[derive(Clone, Copy)]
struct ResponseBodyLimits {
    max_entries: usize,
    max_bytes: usize,
    max_total_bytes: usize,
}

impl ResponseBodyLimits {
    fn for_page(cdp_enabled: bool, is_document: bool) -> Self {
        let max_entries =
            if cdp_enabled || std::env::var_os("DITING_NETWORK_BODY_BUFFER_ENTRIES").is_some() {
                response_body_entry_limit()
            } else {
                NON_CDP_BODY_ENTRY_LIMIT
            };
        let max_bytes =
            if cdp_enabled || std::env::var_os("DITING_NETWORK_BODY_BUFFER_BYTES").is_some() {
                response_body_byte_limit()
            } else if is_document {
                NON_CDP_DOC_BODY_BYTE_LIMIT
            } else {
                NON_CDP_BODY_BYTE_LIMIT
            };
        let max_total_bytes = if cdp_enabled
            || std::env::var_os("DITING_NETWORK_BODY_BUFFER_TOTAL_BYTES").is_some()
        {
            response_body_total_byte_limit()
        } else {
            NON_CDP_BODY_TOTAL_BYTE_LIMIT
        };
        Self {
            max_entries,
            max_bytes,
            max_total_bytes,
        }
    }
}

/// Non-allocating MIME classification matching `diting_net::decode_devtools_body`
/// so binary bodies whose lazy base64 wire form would exceed budget are rejected
/// before allocating.
fn is_binary_devtools_mime(content_type: Option<&str>) -> bool {
    let Some(header) = content_type else {
        return false;
    };
    let mime = header.split(';').next().unwrap_or(header).trim();
    if mime.is_empty() {
        return false;
    }
    if mime.eq_ignore_ascii_case("text/vtt") {
        return true;
    }
    if mime.len() >= 5 && mime[..5].eq_ignore_ascii_case("text/") {
        return false;
    }
    let lower = mime.to_ascii_lowercase();
    !(lower == "application/json"
        || lower.ends_with("+json")
        || lower.contains("javascript")
        || lower.contains("ecmascript")
        || lower == "application/xml"
        || lower.ends_with("+xml")
        || lower == "image/svg+xml")
}

/// One navigation's request log, copied out so the caller can keep using
/// the page (response bodies, the URL) while it formats the log.
pub struct NavigationRecord {
    pub events: Vec<NetworkEvent>,
    pub epoch: u64,
    pub redirect_chain: Vec<String>,
}

impl Page {
    /// Upstream HTTP status code of the current committed document navigation,
    /// if one has landed (`200`, `404`, `403`, etc.).
    pub fn document_status(&self) -> Option<u16> {
        if self.realm_epoch == 0
            || self
                .url
                .as_ref()
                .is_none_or(|u| u.scheme().eq_ignore_ascii_case("about"))
        {
            return None;
        }
        let target_epoch = self.realm_epoch;
        self.network_events
            .iter()
            .rev()
            .chain(self.carried_network_events.iter().rev())
            .find(|e| e.nav == target_epoch && e.resource_type == "Document" && e.status > 0)
            .map(|e| e.status)
    }

    /// Script-initiated fetch()/XHR hops currently flying (#116): url,
    /// method, dispatch epoch-ms. The answer to "my eval timed out — is
    /// the save still executing?" — a hung request stays listed until its
    /// transport actually ends, instead of being invisible until then.
    pub fn scripted_in_flight(&self) -> Vec<diting_net::InFlightScripted> {
        self.http_client.scripted_in_flight()
    }

    /// Hard block from `Network.setBlockedURLs`: matched resources fail
    /// outright (Chrome semantics — no pause, no client round trip).
    /// `pub(crate)`: render-path fetchers outside this module (screenshot
    /// prefetch, pptx_native image export) share the same hard block.
    pub fn url_blocked(&self, url: &str) -> bool {
        if self.blocked_urls.is_empty() {
            return false;
        }
        self.blocked_urls
            .iter()
            .any(|p| diting_net::url_pattern_matches(p, url))
    }

    /// Arm / disarm the Fetch-domain interception kernel. `Some(tx)` routes
    /// every script-initiated fetch()/XHR through the CDP bridge as an
    /// `InterceptedRequest` (the bridge answers via the per-request oneshot);
    /// `None` disarms and lets in-flight resolvers fall through to the real
    /// request. Arming survives navigation — `init_js` carries the channel
    /// into each rebuilt realm.
    pub fn set_fetch_intercept(
        &mut self,
        tx: Option<tokio::sync::mpsc::UnboundedSender<diting_js::ops::InterceptedRequest>>,
    ) {
        self.intercept_tx = tx.clone();
        // The same channel arms the transport-level hook: script-loaded
        // subresources (stylesheets, images, module scripts) pause inside
        // `fetch_with_method_traced_inner` through the page's callback
        // registry, which every page-driven fetch carries.
        self.callbacks.set_intercept_tx(tx.clone());
        if let Some(js) = &self.js {
            match tx {
                Some(tx) => {
                    js.set_intercept_tx(tx);
                    js.set_intercept_enabled(true);
                }
                None => js.set_intercept_enabled(false),
            }
        }
    }

    pub fn set_blocked_urls(&mut self, patterns: Vec<String>) {
        self.blocked_urls = patterns.clone();
        if let Some(js) = &self.js {
            js.set_blocked_urls(patterns);
        }
    }

    pub fn set_bypass_service_worker(&mut self, bypass: bool) {
        self.bypass_service_worker = bypass;
        if let Some(js) = &self.js {
            js.set_bypass_service_worker(bypass);
        }
    }

    // 8 args mirrors the CDP event shape (url/method/type/status/response
    // set/#97 request set/size) — a params struct would split one record
    // across two types for every caller.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn record_network_event(
        &mut self,
        url: &str,
        method: &str,
        resource_type: &str,
        status: u16,
        response_headers: &std::collections::HashMap<String, String>,
        request_headers: &std::collections::HashMap<String, String>,
        body_size: usize,
    ) -> String {
        self.net_watch.observe(url, status, None);
        self.record_network_event_raw(
            url,
            method,
            resource_type,
            status,
            response_headers,
            request_headers,
            body_size,
        )
    }

    fn push_network_event(&mut self, ev: NetworkEvent) {
        self.network_events.push(ev);
        if self.network_events.len() > MAX_NETWORK_EVENTS {
            let excess = self.network_events.len() - MAX_NETWORK_EVENTS;
            self.network_events.drain(..excess);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn record_network_event_raw(
        &mut self,
        url: &str,
        method: &str,
        resource_type: &str,
        status: u16,
        response_headers: &std::collections::HashMap<String, String>,
        request_headers: &std::collections::HashMap<String, String>,
        body_size: usize,
    ) -> String {
        self.network_event_counter += 1;
        let request_id = format!("{}.{}", self.id, self.network_event_counter);
        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs_f64();
        self.network_seq += 1;
        self.push_network_event(NetworkEvent {
            seq: self.network_seq,
            request_id: request_id.clone(),
            url: url.to_string(),
            method: method.to_string(),
            resource_type: resource_type.to_string(),
            nav: self.navigation_epoch,
            status,
            headers: request_headers.clone(),
            response_headers: Arc::new(response_headers.clone()),
            body_size,
            timestamp,
            error: None,
            failure: None,
            // Navigation/subresource rows don't track hops here (the
            // document's trail lives on the page-level `redirect_chain`,
            // #102); script rows get theirs from sync_js_network_events.
            final_url: String::new(),
            redirects: Vec::new(),
            started: None,
            from_cache: false,
            post_data: None,
        });
        request_id
    }

    pub(super) fn mark_last_network_event_from_cache(&mut self) {
        if let Some(row) = self.network_events.last_mut() {
            row.from_cache = true;
        }
    }

    pub fn set_cache_disabled(&self, disabled: bool) {
        self.http_client.set_cache_disabled(disabled);
    }

    pub fn clear_cache(&self) {
        self.http_client.clear_cache();
        if let Some(js) = &self.js {
            js.clear_http_cache();
        }
    }

    /// Toggle CDP `Network.enable` mode on this page and its live JS realm.
    /// Disabling shrinks buffered response bodies back to the non-CDP budget.
    pub fn set_fetch_parser_media(&mut self, enabled: bool) {
        self.fetch_parser_media = enabled;
        if let Some(js) = &self.js {
            js.set_cdp_network_enabled(enabled);
        }
        if !enabled {
            let limits = ResponseBodyLimits::for_page(false, false);
            self.evict_response_bodies(limits.max_entries, limits.max_total_bytes);
            self.shrink_response_bodies_storage();
        }
    }

    /// Idle-shrink trim for page-side HTTP caches and non-CDP response bodies.
    pub(super) fn trim_network_memory_idle(&mut self) {
        self.http_client.trim_caches_idle();
        if !self.fetch_parser_media {
            let limits = ResponseBodyLimits::for_page(false, false);
            self.evict_response_bodies(
                limits.max_entries,
                limits
                    .max_total_bytes
                    .min(IDLE_NON_CDP_BODY_TOTAL_BYTE_LIMIT),
            );
            self.shrink_response_bodies_storage();
        }
    }

    pub fn set_ignore_cert_errors(&self, ignore: bool) {
        self.http_client.set_ignore_cert_errors(ignore);
    }

    pub fn set_offline(&self, offline: bool) {
        self.http_client.set_offline(offline);
    }

    pub fn get_request_post_data(&mut self, request_id: &str) -> Option<String> {
        self.sync_js_network_events();
        self.network_events
            .iter()
            .rev()
            .find(|e| e.request_id == request_id)
            .and_then(|e| e.post_data.clone())
    }

    /// Fetch a resource directly through the page's HTTP client for CDP
    /// `Network.loadNetworkResource`.
    pub async fn load_network_resource(
        &self,
        raw_url: &str,
    ) -> Result<(u16, std::collections::HashMap<String, String>, Vec<u8>), String> {
        let parsed = url::Url::parse(raw_url).map_err(|e| format!("Invalid URL: {e}"))?;
        if parsed.scheme().eq_ignore_ascii_case("data")
            || !super::load::subresource_allowed(self.url.as_ref(), raw_url)
        {
            return Err(format!(
                "blocked cross-scheme or unsupported resource URL: {raw_url}"
            ));
        }
        if self.url_blocked(raw_url) {
            return Err(format!(
                "resource blocked by Network.setBlockedURLs: {raw_url}"
            ));
        }
        let resp = self
            .http_client
            .fetch(&parsed)
            .await
            .map_err(|e| e.to_string())?;
        Ok((resp.status, resp.headers, resp.body))
    }

    /// Fetch a Web App Manifest through the page's HTTP client, recording a
    /// `Manifest` network event (including redirects and stored response body)
    /// and returning `(final_url, status, headers, body, network_event)`.
    pub async fn load_app_manifest(
        &mut self,
        raw_url: &str,
    ) -> Result<
        (
            String,
            u16,
            std::collections::HashMap<String, String>,
            Vec<u8>,
            Option<NetworkEvent>,
        ),
        String,
    > {
        let parsed = url::Url::parse(raw_url).map_err(|e| format!("Invalid URL: {e}"))?;
        if parsed.scheme().eq_ignore_ascii_case("data")
            || !super::load::subresource_allowed(self.url.as_ref(), raw_url)
        {
            return Err(format!("blocked cross-scheme manifest URL: {raw_url}"));
        }
        if self.url_blocked(raw_url) {
            return Err(format!(
                "manifest blocked by Network.setBlockedURLs: {raw_url}"
            ));
        }
        let referrer = self.url_string();
        let ref_opt = if referrer.is_empty() {
            None
        } else {
            Some(referrer.as_str())
        };
        match self
            .http_client
            .fetch_with_callbacks(
                &parsed,
                Some(&self.callbacks),
                diting_net::ResourceType::Fetch,
                ref_opt,
            )
            .await
        {
            Ok(resp) => {
                self.record_network_event_with_body(
                    raw_url,
                    "GET",
                    "Manifest",
                    resp.status,
                    &resp.headers,
                    &resp.request_headers,
                    &resp.body,
                );
                let final_url = resp.url.to_string();
                self.fill_redirect_trail(final_url.clone(), resp.redirect_hops);
                let row = self.network_events.last().cloned();
                Ok((final_url, resp.status, resp.headers, resp.body, row))
            }
            Err(err) => {
                let failure = err.failure();
                self.record_failed_network_event(
                    raw_url,
                    "GET",
                    "Manifest",
                    err.to_string(),
                    failure,
                );
                let row = self.network_events.last().cloned();
                Ok((
                    raw_url.to_string(),
                    0,
                    std::collections::HashMap::new(),
                    Vec::new(),
                    row,
                ))
            }
        }
    }

    /// Fill the hops of the row just filed: a redirect chain is known
    /// only when the final response lands, after the row exists.
    pub(super) fn fill_redirect_trail(
        &mut self,
        final_url: String,
        redirects: Vec<diting_net::RedirectHop>,
    ) {
        let redirect_obs = if self.net_watch.has_rules() {
            self.network_events.last().and_then(|row| {
                (row.status > 0 && !final_url.is_empty() && final_url != row.url)
                    .then(|| (row.url.clone(), row.request_id.clone(), row.status))
            })
        } else {
            None
        };
        if let Some((initial_url, req_id, status)) = redirect_obs {
            let raw = self.response_bodies.get(&req_id).map(|b| b.raw_bytes());
            self.net_watch
                .observe_redirect_only(&initial_url, &final_url, status, raw);
        }
        if let Some(row) = self.network_events.last_mut() {
            row.final_url = final_url;
            row.redirects = redirects;
        }
    }

    /// File a request that got no response: the document a navigation
    /// asked for and never received. A browser's network log shows these
    /// as failed rows, and so does this one — `error` is what happened in
    /// words, `failure` as a value.
    pub(super) fn record_failed_network_event(
        &mut self,
        url: &str,
        method: &str,
        resource_type: &str,
        error: String,
        failure: diting_net::NetFailure,
    ) -> String {
        self.network_event_counter += 1;
        let request_id = format!("{}.{}", self.id, self.network_event_counter);
        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs_f64();
        self.network_seq += 1;
        self.push_network_event(NetworkEvent {
            seq: self.network_seq,
            request_id: request_id.clone(),
            url: url.to_string(),
            method: method.to_string(),
            resource_type: resource_type.to_string(),
            nav: self.navigation_epoch,
            status: 0,
            headers: std::collections::HashMap::new(),
            response_headers: Arc::new(std::collections::HashMap::new()),
            body_size: 0,
            timestamp,
            error: Some(error),
            failure: Some(failure),
            final_url: String::new(),
            redirects: Vec::new(),
            started: None,
            from_cache: false,
            post_data: None,
        });
        request_id
    }

    /// Renames a just-recorded row (and its retained body) to the id an
    /// interception pause minted for the request. The CDP layer pairs
    /// `Fetch.requestPaused` with the row's `Network.requestWillBeSent` on
    /// that id; recording minted a fresh one because rows are written when
    /// the fetch lands, after the pause already went out.
    pub(super) fn rekey_network_row(&mut self, old_id: &str, new_id: &str) {
        if old_id == new_id {
            return;
        }
        if let Some(row) = self
            .network_events
            .iter_mut()
            .find(|row| row.request_id == old_id)
        {
            row.request_id = new_id.to_string();
        }
        if let Some(stored) = self.response_bodies.remove(old_id) {
            self.response_bodies.insert(new_id.to_string(), stored);
            for key in self.response_body_order.iter_mut() {
                if key == old_id {
                    *key = new_id.to_string();
                }
            }
        }
    }

    /// Record the event and retain the body for `get_response_body`. The
    /// text/base64 split follows the Chromium DevTools body policy (Chrome
    /// 152 verified, obscura #791).
    #[allow(clippy::too_many_arguments)] // same record shape as above, body instead of size
    pub(super) fn record_network_event_with_body(
        &mut self,
        url: &str,
        method: &str,
        resource_type: &str,
        status: u16,
        response_headers: &std::collections::HashMap<String, String>,
        request_headers: &std::collections::HashMap<String, String>,
        body: &[u8],
    ) -> String {
        self.net_watch.observe(url, status, Some(body));
        let request_id = self.record_network_event_raw(
            url,
            method,
            resource_type,
            status,
            response_headers,
            request_headers,
            body.len(),
        );
        let skip_large_subresource = !self.fetch_parser_media
            && !self.net_watch.has_rules()
            && matches!(resource_type, "Stylesheet" | "Script" | "Image" | "Font")
            && body.len() > NON_CDP_SUBRESOURCE_BODY_CAP;
        if !skip_large_subresource {
            let limits =
                ResponseBodyLimits::for_page(self.fetch_parser_media, resource_type == "Document");
            self.store_response_body_with_limits(
                request_id.clone(),
                body,
                response_headers.get("content-type").map(|s| s.as_str()),
                limits,
            );
        }
        request_id
    }

    /// Keep `body` under an externally minted request id (CDP-side media/track
    /// loads whose `Network.*` events carry their own wire id).
    pub fn store_response_body(
        &mut self,
        request_id: String,
        body: &[u8],
        content_type: Option<&str>,
    ) {
        let limits = ResponseBodyLimits::for_page(self.fetch_parser_media, false);
        self.store_response_body_with_limits(request_id, body, content_type, limits);
    }

    fn store_response_body_with_limits(
        &mut self,
        request_id: String,
        body: &[u8],
        content_type: Option<&str>,
        limits: ResponseBodyLimits,
    ) {
        if limits.max_entries == 0
            || limits.max_bytes == 0
            || limits.max_total_bytes == 0
            || body.len() > limits.max_bytes
            || body.len() > limits.max_total_bytes
        {
            return;
        }
        if is_binary_devtools_mime(content_type) {
            let encoded_len = body.len().div_ceil(3).saturating_mul(4);
            if encoded_len > limits.max_bytes || encoded_len > limits.max_total_bytes {
                return;
            }
        }
        let retained = RetainedResponseBody::new(body, content_type);
        let stored_len = retained.len();
        if let Some(prev) = self.response_bodies.insert(request_id.clone(), retained) {
            self.response_body_bytes = self.response_body_bytes.saturating_sub(prev.len());
            self.response_body_order.retain(|id| id != &request_id);
        }
        self.response_body_bytes = self.response_body_bytes.saturating_add(stored_len);
        self.response_body_order.push_back(request_id);
        self.evict_response_bodies(limits.max_entries, limits.max_total_bytes);
    }

    fn evict_response_bodies(&mut self, max_entries: usize, max_total_bytes: usize) {
        while self.response_body_order.len() > max_entries
            || self.response_body_bytes > max_total_bytes
        {
            let Some(oldest) = self.response_body_order.pop_front() else {
                break;
            };
            if let Some(evicted) = self.response_bodies.remove(&oldest) {
                self.response_body_bytes = self.response_body_bytes.saturating_sub(evicted.len());
            }
        }
    }

    fn shrink_response_bodies_storage(&mut self) {
        if self.response_bodies.is_empty()
            || self.response_bodies.capacity()
                > self.response_bodies.len().saturating_mul(2).max(16)
        {
            self.response_bodies.shrink_to_fit();
            self.response_body_order.shrink_to_fit();
        }
    }

    /// Body stored for a request id: page-side (`{page}.{N}`) or
    /// script-initiated (`fetch-{N}`, retained in the JS runtime).
    pub fn get_response_body(&self, request_id: &str) -> Option<StoredResponseBody> {
        self.response_bodies
            .get(request_id)
            .map(RetainedResponseBody::to_stored)
            .or_else(|| {
                self.js
                    .as_ref()?
                    .get_network_response_body(request_id)
                    .map(|body| StoredResponseBody {
                        body: body.body,
                        base64_encoded: body.base64_encoded,
                    })
            })
    }

    /// Take a stored response body as raw bytes for CDP streaming
    /// (Fetch.takeResponseBodyAsStream). Removes it from the page-side cache
    /// and transfers ownership to the caller, so a large body is held once
    /// and freed when the stream is closed rather than lingering in this
    /// long-running process (upstream #360). Returns None if the body was
    /// never cached (e.g. exceeded budget) or the id is unknown.
    pub fn take_response_body_raw(&mut self, request_id: &str) -> Option<Vec<u8>> {
        if let Some(body) = self.response_bodies.remove(request_id) {
            self.response_body_bytes = self.response_body_bytes.saturating_sub(body.len());
            self.response_body_order.retain(|id| id != request_id);
            return Some(body.into_raw());
        }
        let stored = self.js.as_ref()?.get_network_response_body(request_id)?;
        if stored.base64_encoded {
            BASE64.decode(stored.body.as_bytes()).ok()
        } else {
            Some(stored.body.into_bytes())
        }
    }

    /// Make the body stored under `from_id` also retrievable under `to_id`.
    /// The main navigation resource is stored under its internal request id,
    /// but the CDP layer reports it with the navigation's loaderId as the
    /// requestId (Chrome's `requestId === loaderId` convention). Without this
    /// alias, `Network.getResponseBody(loaderId)` misses (upstream #340).
    pub fn alias_response_body(&mut self, from_id: &str, to_id: &str) {
        let limits = ResponseBodyLimits::for_page(self.fetch_parser_media, true);
        self.alias_response_body_with_limits(
            from_id,
            to_id,
            limits.max_entries,
            limits.max_total_bytes,
        );
    }

    fn alias_response_body_with_limits(
        &mut self,
        from_id: &str,
        to_id: &str,
        max_entries: usize,
        max_total_bytes: usize,
    ) {
        if from_id == to_id
            || self.response_bodies.contains_key(to_id)
            || max_entries == 0
            || max_total_bytes == 0
        {
            return;
        }
        if let Some(body) = self.response_bodies.get(from_id).cloned() {
            let added = body.len();
            if added > max_total_bytes {
                return;
            }
            self.response_bodies.insert(to_id.to_string(), body);
            self.response_body_bytes = self.response_body_bytes.saturating_add(added);
            self.response_body_order.push_back(to_id.to_string());
            self.evict_response_bodies(max_entries, max_total_bytes);
        }
    }

    pub fn clear_response_bodies(&mut self) {
        self.response_bodies.clear();
        self.response_bodies.shrink_to_fit();
        self.response_body_order.clear();
        self.response_body_order.shrink_to_fit();
        self.response_body_bytes = 0;
        if let Some(js) = &self.js {
            js.clear_network_response_bodies();
        }
    }

    /// Move network events recorded for script-initiated requests
    /// (fetch/XHR) from the JS runtime into this page's `network_events`, so
    /// the CDP layer emits Network.requestWillBeSent / responseReceived for
    /// them (upstream #406). Idempotent: the runtime's queue is drained. The
    /// `fetch-{N}` request id is preserved so get_response_body resolves.
    /// The session /network and /har surfaces call this before reading.
    pub fn sync_js_network_events(&mut self) {
        let events = match self.js.as_ref() {
            Some(js) => js.take_js_network_events(),
            None => return,
        };
        let watch_active = self.net_watch.has_rules();
        for ev in events {
            if watch_active {
                let body_bytes = self
                    .js
                    .as_ref()
                    .and_then(|js| js.get_network_response_body(&ev.request_id))
                    .and_then(|stored| {
                        if stored.base64_encoded {
                            BASE64.decode(stored.body.as_bytes()).ok()
                        } else {
                            Some(stored.body.into_bytes())
                        }
                    });
                self.net_watch.observe_pair(
                    &ev.url,
                    &ev.final_url,
                    ev.status,
                    body_bytes.as_deref(),
                );
            }
            self.network_seq += 1;
            let resource_type = if ev.request_headers.iter().any(|(k, v)| {
                k.eq_ignore_ascii_case("sec-fetch-dest") && v.eq_ignore_ascii_case("font")
            }) {
                "Font".to_string()
            } else {
                "Fetch".to_string()
            };
            self.push_network_event(NetworkEvent {
                seq: self.network_seq,
                request_id: ev.request_id,
                url: ev.url,
                method: ev.method,
                resource_type,
                // Stamped at drain time with the generation then current:
                // rows the live realm issued get its epoch, and the drain
                // at the top of navigate_single (before the epoch bump)
                // attributes the outgoing document's rows to it (#101).
                nav: self.navigation_epoch,
                status: ev.status,
                headers: ev.request_headers,
                response_headers: Arc::new(ev.response_headers),
                body_size: ev.body_size,
                timestamp: ev.timestamp,
                error: ev.error,
                failure: ev.failure,
                // #203: the requested url rides in `url`; where it landed
                // and the hops it took follow it onto the page-level rows.
                final_url: ev.final_url,
                redirects: ev.redirects,
                // #229: script rows know their dispatch time; nav rows keep
                // None (timestamp already stamps early in their lifecycle).
                started: Some(ev.started),
                from_cache: false,
                post_data: ev.post_data,
            });
        }
    }

    /// Every row filed after `seen` (a [`NetworkEvent::seq`]), oldest
    /// first — the current navigation's and the ones it carried. Script
    /// rows are drained first.
    pub fn network_events_since(&mut self, seen: u64) -> Vec<NetworkEvent> {
        self.sync_js_network_events();
        let mut rows: Vec<NetworkEvent> = self
            .carried_network_events
            .iter()
            .chain(self.network_events.iter())
            .filter(|row| row.seq > seen)
            .cloned()
            .collect();
        rows.sort_by_key(|row| row.seq);
        rows
    }

    /// This navigation's request log, generation, and redirect trail.
    /// Script-issued rows are drained first, so the log matches the realm.
    pub fn navigation_record(&mut self) -> NavigationRecord {
        self.sync_js_network_events();
        NavigationRecord {
            events: self.network_events.clone(),
            epoch: self.navigation_epoch,
            redirect_chain: self.redirect_chain.clone(),
        }
    }

    /// Register a passive callback fired for every request this page's
    /// fetches (document, subresources) and its JS fetch()/XHR make, once the
    /// method/headers are known and before it is sent. Non-blocking; use
    /// `enable_interception` to mutate or block. Returns a stable id; pass it
    /// to `off_request` to detach (upstream #408). Scoped to this page: it
    /// never sees sibling pages' requests and dies with the page.
    pub fn on_request(&mut self, cb: diting_net::RequestCallback) -> u64 {
        self.callbacks.add_request(cb)
    }

    /// Register a passive callback fired with every response this page
    /// receives, including its body. Non-blocking. The main path for crawlers
    /// that need to capture API response payloads. Returns a stable id.
    /// Page-scoped like `on_request`.
    pub fn on_response(&mut self, cb: diting_net::ResponseCallback) -> u64 {
        self.callbacks.add_response(cb)
    }

    /// Detach a request observer registered with `on_request`. Returns true
    /// if one was removed.
    pub fn off_request(&mut self, id: u64) -> bool {
        self.callbacks.remove_request(id)
    }

    /// Apply `Network.setExtraHTTPHeaders` on this page's `HttpClient` (which
    /// automatically syncs them into its stealth transport when `rides_stealth`
    /// is enabled).
    pub async fn set_extra_headers(&self, headers: std::collections::HashMap<String, String>) {
        self.http_client.set_extra_headers(headers).await;
    }

    /// Apply a CDP `setUserAgentOverride` (Network + Emulation domains) to
    /// the page's HTTP transport and live JS persona so navigator.userAgent /
    /// platform / fonts follow immediately instead of on the next navigation.
    pub async fn set_user_agent_override(
        &mut self,
        ua: &str,
        lang: Option<&str>,
        platform: Option<&str>,
    ) {
        let defaults = self.identity_defaults().await;
        let effective_ua = if ua.is_empty() {
            defaults.user_agent.as_str()
        } else {
            ua
        };
        self.http_client.set_user_agent(effective_ua).await;
        if let Some(ref mut rt) = self.js {
            rt.set_user_agent(effective_ua);
        }
        // set_user_agent republished the persona viewport; put the
        // override back on top of it.
        self.apply_viewport_override();
        self.apply_emulated_media();
        self.apply_touch_override();

        // A language left out or empty is the page's own again, pin
        // included.
        let language = match lang.filter(|lang| !lang.is_empty()) {
            Some(lang) => (lang.to_string(), true),
            None => defaults.language.clone(),
        };
        self.http_client
            .restore_accept_language(&language.0, language.1)
            .await;
        // Unpinned, the page speaks what its route calls for, as a new
        // realm does.
        let spoken = if language.1 {
            language.0.clone()
        } else {
            self.navigator_language()
        };
        if let Some(ref mut rt) = self.js {
            rt.set_navigator_language(&spoken);
        }
        self.platform_override = platform.filter(|p| !p.is_empty()).map(str::to_string);
        if let Some(ref mut rt) = self.js {
            match self.platform_override.as_deref() {
                Some(platform) => rt.set_navigator_platform(platform),
                // An empty pin: the bootstrap's getter reads it as none.
                None => rt.set_navigator_platform(""),
            }
        }
    }

    /// What an empty `userAgent` or `acceptLanguage` puts back: the page's
    /// identity as it stood before its first override, taken at that call.
    async fn identity_defaults(&mut self) -> IdentityDefaults {
        if let Some(defaults) = &self.identity_defaults {
            return defaults.clone();
        }
        let user_agent = self.http_client.user_agent.read().await.clone();
        let language = self.http_client.accept_language.read().await.clone();
        let pinned = self
            .http_client
            .lang_pinned
            .load(std::sync::atomic::Ordering::Relaxed);
        let defaults = IdentityDefaults {
            user_agent,
            language: (language, pinned),
        };
        self.identity_defaults = Some(defaults.clone());
        defaults
    }

    /// Commit a browser-owned error document (`chrome-error://chromewebdata/`)
    /// after a main-document transport failure, replacing the live JS realm and
    /// advancing session history with `unreachable_url` (as Chromium does).
    pub fn commit_error_document(&mut self, unreachable_url: &str, error_text: &str) {
        self.snapshot_session_storage();
        if let Some(js) = self.js.as_mut() {
            let calls = js.take_pending_console_calls();
            self.push_suspended_console(calls);
        }
        self.js = None;
        self.clear_response_bodies();
        let error_url = "chrome-error://chromewebdata/";
        let title = format!("Error: {error_text}");
        let escaped_title = escape_html_text(&title);
        let escaped_err = escape_html_text(error_text);
        let html = format!(
            "<!DOCTYPE html><html><head><title>{escaped_title}</title></head><body><h1>{escaped_err}</h1></body></html>"
        );
        self.url = url::Url::parse(error_url).ok();
        self.dom = Some(diting_dom::parse_html(&html));
        self.document.set_title(&title);
        self.document.set_content_type("text/html");
        self.document.set_url(error_url);
        self.lifecycle = super::LifecycleState::Loaded;
        if self.history.is_empty() {
            self.history.push(unreachable_url.to_string());
            self.history_index = 0;
        } else {
            self.history.truncate(self.history_index + 1);
            self.history.push(unreachable_url.to_string());
            self.history_index = self.history.len() - 1;
        }
        self.init_js();
        if let Some(js) = self.js.as_mut() {
            let _ = js.evaluate("try { Object.defineProperty(document, 'readyState', { value: 'complete', configurable: true }); } catch (e) {}");
        }
    }

    /// Fetch the main document, honoring CDP `Fetch.enable` interception
    /// (`Request`, 401 `Auth`, and `Response` stages across redirect hops).
    pub(super) async fn fetch_document(
        &self,
        url: &url::Url,
    ) -> Result<diting_net::Response, diting_net::NetError> {
        self.fetch_document_with_method(url, diting_net::wire::Method::GET, None, None)
            .await
    }

    pub(super) async fn fetch_document_with_method(
        &self,
        url: &url::Url,
        method: diting_net::wire::Method,
        body: Option<Vec<u8>>,
        content_type: Option<&str>,
    ) -> Result<diting_net::Response, diting_net::NetError> {
        let doc_intercept_id = self.callbacks.mint_intercept_row_id();
        if let Some(ref proxy_url) = self.proxy_url {
            let mut req_url = url.clone();
            let mut req_method = method;
            let mut req_headers: Option<std::collections::HashMap<String, String>> = None;
            if let Some(tx) = &self.intercept_tx {
                let (resolver, rx) = tokio::sync::oneshot::channel();
                let mut headers = std::collections::HashMap::new();
                if let Ok(ua) = self.http_client.user_agent.try_read() {
                    headers.insert("User-Agent".to_string(), ua.clone());
                }
                let request = diting_js::ops::InterceptedRequest {
                    url: url.to_string(),
                    method: req_method.as_str().to_string(),
                    headers,
                    post_data: body.clone(),
                    resource_type: "Document".to_string(),
                    request_id: doc_intercept_id.clone(),
                    initial_url: None,
                    redirect_hops: Vec::new(),
                    response_status: None,
                    response_headers: None,
                    response_body: None,
                    resolver,
                };
                if tx.send(request).is_ok() {
                    let timeout_ms = diting_js::ops::INTERCEPT_RESOLUTION_TIMEOUT_MS
                        .load(std::sync::atomic::Ordering::Relaxed);
                    match tokio::time::timeout(std::time::Duration::from_millis(timeout_ms), rx)
                        .await
                    {
                        Ok(Ok(diting_js::ops::InterceptResolution::Fulfill {
                            status,
                            headers,
                            body,
                        })) => {
                            return Ok(diting_net::Response {
                                url: url.clone(),
                                status,
                                headers,
                                body,
                                redirected_from: Vec::new(),
                                redirect_hops: Vec::new(),
                                request_headers: std::collections::HashMap::new(),
                                from_cache: false,
                                via_proxy: false,
                            });
                        }
                        Ok(Ok(diting_js::ops::InterceptResolution::Fail { reason })) => {
                            return Err(diting_net::client::map_intercept_fail(&reason));
                        }
                        Ok(Ok(diting_js::ops::InterceptResolution::Continue {
                            url: new_url,
                            method: new_method,
                            headers: new_headers,
                            ..
                        })) => {
                            if let Some(u) = new_url {
                                let parsed = url::Url::parse(&u).map_err(|e| {
                                    diting_net::NetError::Network(format!(
                                        "Intercept rewrite to unparseable URL: {e}"
                                    ))
                                })?;
                                diting_net::client::validate_url(
                                    &parsed,
                                    self.http_client.allow_private_network,
                                )?;
                                req_url = parsed;
                            }
                            if let Some(m) = new_method {
                                if let Ok(parsed) = m.parse() {
                                    req_method = parsed;
                                }
                            }
                            req_headers = new_headers;
                        }
                        Ok(Ok(_)) | Ok(Err(_)) | Err(_) => {}
                    }
                }
            }
            return self
                .fetch_document_via_proxy(
                    proxy_url,
                    &req_url,
                    &req_method,
                    req_headers.as_ref(),
                    &doc_intercept_id,
                )
                .await;
        }
        let staged_referrer = self.facts().referrer();
        let referrer = if staged_referrer.is_empty() {
            None
        } else {
            Some(staged_referrer.as_str())
        };
        if self.intercept_tx.is_some() {
            return self
                .http_client
                .fetch_document_intercepted(
                    method,
                    url,
                    body,
                    content_type,
                    &self.callbacks,
                    referrer,
                    &doc_intercept_id,
                )
                .await;
        }
        if method == diting_net::wire::Method::POST {
            self.http_client
                .post_body_with_content_type_and_callbacks(
                    url,
                    body.unwrap_or_default(),
                    content_type.unwrap_or("application/x-www-form-urlencoded"),
                    Some(&self.callbacks),
                    diting_net::ResourceType::Document,
                    referrer,
                )
                .await
        } else {
            self.http_client
                .fetch_with_callbacks(
                    url,
                    Some(&self.callbacks),
                    diting_net::ResourceType::Document,
                    referrer,
                )
                .await
        }
    }

    /// Demand paint-triggered CSS resources (`@font-face` fonts referenced by
    /// rendered elements' `font-family` and `background-image: url(...)`
    /// images) before rasterizing a screenshot. Routes both through the
    /// page's CDP `Fetch.enable` interception and `Network.*` event log so
    /// paint-demanded CSS resources share the same interception admission as
    /// script-initiated loads.
    #[cfg(feature = "screenshot")]
    pub async fn load_demanded_css_resources(&mut self) {
        if self.js.is_none() {
            return;
        }
        const PROBE_AND_LOAD_JS: &str = r#"(async () => {
  if (typeof document === 'undefined' || !document) return [];
  const usedFamilies = new Set();
  const bgUrls = [];
  const seenBg = globalThis.__diting_css_bg_seen || (globalThis.__diting_css_bg_seen = new Set());
  const urlRe = /url\(\s*(?:"([^"]+)"|'([^']+)'|([^)"'\s]+))\s*\)/gi;
  const base = document.baseURI || (typeof location !== 'undefined' && location.href) || 'about:blank';
  const els = document.querySelectorAll('*');
  for (let i = 0; i < els.length; i++) {
    const cs = getComputedStyle(els[i]);
    if (!cs) continue;
    const ff = cs.fontFamily;
    if (ff) {
      const parts = ff.split(',');
      for (let j = 0; j < parts.length; j++) {
        const name = parts[j].trim().replace(/^['"]|['"]$/g, '').toLowerCase();
        if (name) usedFamilies.add(name);
      }
    }
    const bg = cs.backgroundImage;
    if (bg && bg !== 'none' && bg.indexOf('url(') !== -1) {
      urlRe.lastIndex = 0;
      let m;
      while ((m = urlRe.exec(bg)) !== null) {
        const raw = m[1] || m[2] || m[3] || '';
        if (!raw || raw.startsWith('data:') || raw.startsWith('blob:')) continue;
        try {
          const abs = new URL(raw, base).href;
          if ((abs.startsWith('http://') || abs.startsWith('https://')) && !seenBg.has(abs)) {
            seenBg.add(abs);
            bgUrls.push(abs);
          }
        } catch (_) {}
      }
    }
  }
  if (document.fonts) {
    const loads = [];
    for (const face of document.fonts) {
      if (face.status !== 'unloaded') continue;
      const fam = String(face.family || '').trim().replace(/^['"]|['"]$/g, '').toLowerCase();
      if (fam && usedFamilies.has(fam)) {
        loads.push(face.load());
      }
    }
    if (loads.length > 0) {
      await Promise.allSettled(loads);
    }
  }
  return bgUrls;
})()"#;
        let info = self.evaluate_remote(PROBE_AND_LOAD_JS, true, true).await;
        let urls: Vec<String> = info
            .value
            .and_then(|v| v.as_array().cloned())
            .map(|arr| {
                arr.into_iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        if !urls.is_empty() {
            self.fetch_css_background_images(urls).await;
        }
    }

    /// Demand paint-triggered CSS `background-image: url(...)` resources
    /// through the page's JS realm natively (so active Service Worker
    /// `FetchEvent` interception, CDP `Fetch.enable`, extra headers, blocked
    /// URLs, offline mode, and `Network.getResponseBody` all apply), storing
    /// decoded bodies into the band image table. Returns `(loaded_any, root_bg_url)`.
    #[cfg(feature = "screenshot")]
    pub async fn load_demanded_css_background_images(&mut self) -> (bool, Option<String>) {
        let Some(js) = &mut self.js else {
            return (false, None);
        };
        let (items, root_bg_url) = js.demand_css_bg_images().await;
        let mut loaded_any = false;
        for (url, bytes) in items {
            self.store_band_image(url, bytes);
            loaded_any = true;
        }
        (loaded_any, root_bg_url)
    }

    /// Fetch paint-demanded CSS `background-image` URLs through the page's
    /// interceptable subresource transport and record correlated `Network.*`
    /// rows (success or failure).
    #[cfg(feature = "screenshot")]
    async fn fetch_css_background_images(&mut self, urls: Vec<String>) {
        const MAX_BODY_BYTES: usize = 2 * 1024 * 1024;
        const MAX_CSS_BG_IMAGES: usize = 128;
        const MAX_CONCURRENT_BG_FETCHES: usize = 16;
        let per_request_timeout = if self.intercept_tx.is_some() {
            std::time::Duration::from_secs(15)
        } else {
            std::time::Duration::from_secs(3)
        };
        let base = self.url_string();
        let transport = self.subresource_transport();
        let mut eligible = Vec::with_capacity(urls.len().min(MAX_CSS_BG_IMAGES));
        for u in urls.into_iter().take(MAX_CSS_BG_IMAGES) {
            if !super::load::subresource_allowed(self.url.as_ref(), &u) {
                continue;
            }
            if self.url_blocked(&u) {
                self.record_failed_network_event(
                    &u,
                    "GET",
                    "Image",
                    "blocked by Network.setBlockedURLs".to_string(),
                    diting_net::NetFailure::BlockedByInspector,
                );
                continue;
            }
            let Ok(parsed) = url::Url::parse(&u) else {
                continue;
            };
            if diting_js::ops::validate_fetch_url(&parsed).is_err() {
                continue;
            }
            eligible.push((u, parsed));
        }
        let sem = Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_BG_FETCHES));
        let futs = eligible.into_iter().map(|(u, parsed)| {
            let transport = transport.clone();
            let base = base.clone();
            let sem = sem.clone();
            async move {
                let _permit = sem.acquire_owned().await.ok();
                let outcome = tokio::time::timeout(
                    per_request_timeout,
                    transport.fetch_script_with_intercept(
                        &parsed,
                        diting_net::ResourceType::Image,
                        Some(base.as_str()),
                    ),
                )
                .await;
                (u, outcome)
            }
        });
        let results = futures::future::join_all(futs).await;
        for (u, outcome) in results {
            match outcome {
                Ok((Ok(resp), minted)) => {
                    let rid = self.record_network_event_with_body(
                        &u,
                        "GET",
                        "Image",
                        resp.status,
                        &resp.headers,
                        &resp.request_headers,
                        &resp.body,
                    );
                    if let Some(pre) = minted {
                        self.rekey_network_row(&rid, &pre);
                    }
                    if resp.status == 200
                        && !resp.body.is_empty()
                        && resp.body.len() <= MAX_BODY_BYTES
                    {
                        self.store_band_image(u, resp.body);
                    }
                }
                Ok((Err(err), minted)) => {
                    let msg = err.to_string();
                    let failure = classify_css_image_error(&msg);
                    let rid = self.record_failed_network_event(&u, "GET", "Image", msg, failure);
                    if let Some(pre) = minted {
                        self.rekey_network_row(&rid, &pre);
                    }
                }
                Err(_) => {
                    self.record_failed_network_event(
                        &u,
                        "GET",
                        "Image",
                        "net::ERR_TIMED_OUT".to_string(),
                        diting_net::NetFailure::TimedOut,
                    );
                }
            }
        }
    }
}

fn escape_html_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

#[cfg(feature = "screenshot")]
fn classify_css_image_error(msg: &str) -> diting_net::NetFailure {
    let low = msg.to_ascii_lowercase();
    if low.contains("blockedbyclient") {
        diting_net::NetFailure::BlockedByClient
    } else if low.contains("aborted") {
        diting_net::NetFailure::Aborted
    } else if low.contains("internetdisconnected") {
        diting_net::NetFailure::InternetDisconnected
    } else if low.contains("connectionrefused") {
        diting_net::NetFailure::ConnectionRefused
    } else if low.contains("connectionreset") {
        diting_net::NetFailure::ConnectionReset
    } else if low.contains("namenotresolved") {
        diting_net::NetFailure::NameNotResolved
    } else if low.contains("timedout") {
        diting_net::NetFailure::TimedOut
    } else {
        diting_net::NetFailure::Other
    }
}

#[cfg(test)]
mod round59_tests {
    #[tokio::test(flavor = "current_thread")]
    async fn round59_error_document_escapes_html_and_cross_scheme_manifest_blocked() {
        let mut page = super::super::tests::test_page();
        page.url = Some(url::Url::parse("https://example.test/app").unwrap());

        // Cross-scheme file:// manifest and loadNetworkResource from https:// must fail.
        let man_err = page
            .load_app_manifest("file:///etc/passwd")
            .await
            .unwrap_err();
        assert!(man_err.contains("blocked cross-scheme"), "{man_err}");
        let res_err = page
            .load_network_resource("file:///etc/passwd")
            .await
            .unwrap_err();
        assert!(res_err.contains("blocked cross-scheme"), "{res_err}");

        // Blocked manifest URL honors Network.setBlockedURLs.
        page.set_blocked_urls(vec!["*blocked.webmanifest*".to_string()]);
        let blk_err = page
            .load_app_manifest("https://example.test/blocked.webmanifest")
            .await
            .unwrap_err();
        assert!(blk_err.contains("setBlockedURLs"), "{blk_err}");

        // Error document must HTML-escape untrusted error text (no <script> injection).
        page.commit_error_document(
            "https://evil.test/",
            "bad</title><script>window.__xss=1</script>",
        );
        let html = page
            .export_rendered_dom(&diting_dom::DomExportOptions::default())
            .html;
        assert!(!html.contains("<script>window.__xss"), "unescaped: {html}");
        assert!(
            html.contains("&lt;script&gt;"),
            "escaped text missing: {html}"
        );
        assert_eq!(page.evaluate("typeof window.__xss"), "undefined");
    }

    #[test]
    fn network_events_cap_and_binary_response_body_budget() {
        let mut page = super::super::tests::test_page();
        let empty = std::collections::HashMap::new();
        for i in 0..(super::MAX_NETWORK_EVENTS + 64) {
            page.record_network_event(
                &format!("https://example.test/r/{i}"),
                "GET",
                "Fetch",
                200,
                &empty,
                &empty,
                0,
            );
        }
        assert_eq!(page.network_events.len(), super::MAX_NETWORK_EVENTS);
        assert_eq!(
            page.network_events.last().unwrap().url,
            format!("https://example.test/r/{}", super::MAX_NETWORK_EVENTS + 63)
        );

        let limits = super::ResponseBodyLimits {
            max_entries: 16,
            max_bytes: 100,
            max_total_bytes: 120,
        };

        // 80 binary bytes encode to 108 base64 bytes -> rejected when max_bytes is 100.
        page.store_response_body_with_limits(
            "bin-too-big".to_string(),
            &[0xFF; 80],
            Some("application/octet-stream"),
            limits,
        );
        assert!(page.get_response_body("bin-too-big").is_none());

        // 60 binary bytes encode to 80 base64 bytes -> stored.
        page.store_response_body_with_limits(
            "bin-ok".to_string(),
            &[0xAB; 60],
            Some("application/octet-stream"),
            limits,
        );
        assert!(page.get_response_body("bin-ok").is_some());

        // Aliasing under a 120-byte total cap evicts oldest rather than breaching the cap.
        page.alias_response_body_with_limits("bin-ok", "bin-alias", 16, 120);
        assert!(page.get_response_body("bin-alias").is_some());
        assert!(
            page.response_body_bytes <= 120,
            "response_body_bytes {} exceeded cap 120",
            page.response_body_bytes
        );

        // Alias shares the same Arc<Vec<u8>> without copying bytes.
        let orig = page.response_bodies.get("bin-ok").unwrap();
        let aliased = page.response_bodies.get("bin-alias").unwrap();
        assert!(std::sync::Arc::ptr_eq(&orig.raw, &aliased.raw));
        assert_eq!(
            orig.len(),
            60,
            "binary body stored as raw 60 bytes, not 80-byte base64"
        );

        // Non-CDP sessions skip large Stylesheet/Script subresources (> 64 KiB)
        // while CDP Network.enable sessions retain them.
        let big_css = vec![b'a'; super::NON_CDP_SUBRESOURCE_BODY_CAP + 1024];
        let mut css_hdrs = std::collections::HashMap::new();
        css_hdrs.insert("content-type".to_string(), "text/css".to_string());
        let non_cdp_rid = page.record_network_event_with_body(
            "https://example.test/app.css",
            "GET",
            "Stylesheet",
            200,
            &css_hdrs,
            &empty,
            &big_css,
        );
        assert!(page.get_response_body(&non_cdp_rid).is_none());

        page.set_fetch_parser_media(true);
        let cdp_rid = page.record_network_event_with_body(
            "https://example.test/app.css",
            "GET",
            "Stylesheet",
            200,
            &css_hdrs,
            &empty,
            &big_css,
        );
        assert!(page.get_response_body(&cdp_rid).is_some());

        page.clear_response_bodies();
        assert_eq!(page.response_bodies.capacity(), 0);
    }
}
