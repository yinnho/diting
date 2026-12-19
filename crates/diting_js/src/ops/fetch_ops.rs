// fetch op 面：请求拼装/凭据门 + 结算窗 + 同步 XHR + glob 门 — split out of the god file (ratchet, #75).

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use base64::Engine as _;
use diting_net::{CookieJar, HttpClient};
use diting_ops::diting_op;
use diting_runtime::state::OpState;

use super::cors::request_origin;
use super::fetch_gate::{gate_failure, validate_fetch_url};
use super::fetch_intercept::{
    is_internal_diting_header, is_unsafe_port_only_error, pause_initial_hop,
    run_post_walk_intercept, run_sync_walk_with_intercept, InitialInterceptOutcome,
};
use super::fetch_stream::{finish_blocked_fetch_kind, finish_fulfilled_fetch};
use super::fetch_walk::{fetch_url_walk, FetchFailure, FetchNetworkEvent, FetchWalkDeps};
use super::referrer::resolve_document_referrer_policy;
use super::state::{
    response_body_byte_limit, response_body_entry_limit, response_body_total_byte_limit,
    InterceptedRequest, JsNetworkEvent, RetainedNetworkBody,
};
use base64::engine::general_purpose::STANDARD as BASE64;

#[path = "fetch_ops_preload.rs"]
pub(super) mod fetch_ops_preload;
use fetch_ops_preload::serve_document_script_preload;

use super::{DocumentScriptPreload, SharedState};

/// Cap on the number of redirect hops op_fetch_url will follow.
///
/// The Fetch standard fixes the number at 20: HTTP-redirect fetch returns a
/// network error as soon as a request's redirect count *reaches* 20, so the
/// twentieth hop still succeeds and the twenty-first fails.
/// https://fetch.spec.whatwg.org/#http-redirect-fetch
///
/// A client's usual default of 10 does not apply here: redirects are followed by
/// hand in this file, one hop per loop iteration, so each hop is re-checked
/// against the SSRF rules (upstream 4b90ec3).
pub(crate) const FETCH_REDIRECT_LIMIT: usize = 20;

/// RequestCredentials from the Fetch standard: whether cookies may be sent to
/// (and stored from) a request's URL (upstream b744b9b).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FetchCredentials {
    Omit,
    SameOrigin,
    Include,
}

impl FetchCredentials {
    fn parse(value: &str) -> Self {
        match value {
            "omit" => Self::Omit,
            "include" => Self::Include,
            _ => Self::SameOrigin,
        }
    }

    pub(super) fn allows(self, page_origin: &str, request_url: &str) -> bool {
        match self {
            Self::Omit => false,
            Self::Include => true,
            Self::SameOrigin => request_origin(request_url)
                .map(|origin| origin == page_origin)
                .unwrap_or(false),
        }
    }
}

/// OpState-cloned inputs the fetch front half gathers before any network
/// I/O, shared by both drivers.
pub(super) struct FetchRequestInit {
    pub(super) cookie_jar: Option<Arc<CookieJar>>,
    pub(super) in_flight: Option<Arc<std::sync::atomic::AtomicU32>>,
    pub(super) in_flight_list:
        Option<std::sync::Arc<std::sync::Mutex<Vec<diting_net::InFlightScripted>>>>,
    pub(super) proxy_url: Option<String>,
    pub(super) http_client: Option<Arc<HttpClient>>,
    pub(super) callbacks: Option<std::sync::Arc<diting_net::CallbackRegistry>>,
    pub(super) document_url: String,
    pub(super) intercept_tx: Option<tokio::sync::mpsc::UnboundedSender<InterceptedRequest>>,
    pub(super) cache_disabled: bool,
    pub(super) preflight_cache: std::sync::Arc<std::sync::Mutex<super::cors::CorsPreflightCache>>,
    pub(super) http_cache: std::sync::Arc<std::sync::Mutex<super::http_cache::HttpCache>>,
}

/// Shared front half of op_fetch_url and op_fetch_url_sync: the SSRF gate,
/// the base64-body marker probe, and the OpState clones both drivers hand
/// to the walk. Returns Err(the exact JSON the op must return) for the two
/// short-circuits (SSRF reject, setBlockedURLs pattern), each recorded into
/// the network-event log first.
pub(super) fn gather_fetch_parts(
    state: &OpState,
    url: &str,
    method: &str,
    headers_json: &str,
    started: f64,
) -> Result<(FetchRequestInit, bool), String> {
    let parsed_hdrs = serde_json::from_str::<serde_json::Value>(headers_json).ok();
    let hdr_ci = |name: &str| {
        parsed_hdrs
            .as_ref()
            .and_then(|v| v.as_object())
            .and_then(|o| o.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)))
            .and_then(|(_, x)| x.as_str())
    };
    let req_dest = hdr_ci("__diting_resource_type")
        .and_then(super::fetch_stream::resource_type_sec_fetch_dest);
    let req_wid = hdr_ci("__diting_worker_wid").map(str::to_string);
    let intercept_active = {
        let gs = state.borrow::<SharedState>().clone();
        let gs = gs.borrow();
        gs.intercept_enabled && gs.intercept_tx.is_some()
    };
    if let Ok(parsed_url) = url::Url::parse(url) {
        if let Err(e) = validate_fetch_url(&parsed_url) {
            if !(intercept_active && is_unsafe_port_only_error(&parsed_url, &e)) {
                let rid = record_failed_fetch(
                    state,
                    &FetchFailure {
                        url: url.to_string(),
                        method: method.to_string(),
                        reason: e.clone(),
                        kind: gate_failure(&parsed_url),
                        final_url: url.to_string(),
                        redirects: Vec::new(),
                        started,
                    },
                );
                super::fetch_stream::tag_row_worker_wid(state, &rid, req_wid.as_deref());
                return Err(serde_json::json!({
                    "status": 0,
                    "body": "",
                    "url": url,
                    "headers": {},
                    "blocked": true,
                    "error": e,
                })
                .to_string());
            }
        }
    } else {
        // Fail closed (#252): an unparseable URL used to skip the gate
        // entirely — harmless while the client re-parsed the same string with
        // the same url crate, a hole the moment a transport disagrees. The
        // JS fetch entry throws Chrome's TypeError face before the op call,
        // so this is the backstop for direct op callers (module loader,
        // XHR's shared closure).
        let reason = "invalid URL (failed to parse)".to_string();
        let rid = record_failed_fetch(
            state,
            &FetchFailure {
                url: url.to_string(),
                method: method.to_string(),
                reason: reason.clone(),
                kind: diting_net::NetFailure::Other,
                final_url: url.to_string(),
                redirects: Vec::new(),
                started,
            },
        );
        super::fetch_stream::tag_row_worker_wid(state, &rid, req_wid.as_deref());
        return Err(serde_json::json!({
            "status": 0,
            "body": "",
            "url": url,
            "headers": {},
            "blocked": true,
            "error": reason,
        })
        .to_string());
    }

    // The JS shim sets this out-of-band header to signal that `body` is
    // base64-encoded raw bytes (upstream obscura #716). Detected from the
    // original headers_json, before any interception rewrite, since a
    // Continue rewrite supplies a plain-text body, never the base64 wire form.
    let body_is_base64 = hdr_ci("__diting_body_b64") == Some("1");

    let (init, blocked_pattern) = {
        let gs = state.borrow::<SharedState>().clone();
        let gs = gs.borrow_mut();
        let blocked_pattern = gs
            .blocked_urls
            .iter()
            .find(|p| *p == "*" || url.contains(p.as_str()) || glob_match(p, url))
            .cloned();
        tracing::debug!(
            "op_fetch_url: intercept_enabled={}, has_tx={}",
            gs.intercept_enabled,
            gs.intercept_tx.is_some()
        );
        let init = FetchRequestInit {
            cookie_jar: gs.cookie_jar.clone(),
            in_flight: gs.http_client.as_ref().map(|c| c.in_flight.clone()),
            in_flight_list: gs.http_client.as_ref().map(|c| c.in_flight_list.clone()),
            // #139: thread the configured proxy through to the per-request
            // diting_net::wire::Client. Without this, op_fetch_url silently bypasses
            // BrowserContext.proxy_url for every JS fetch() / XHR call.
            proxy_url: gs
                .http_client
                .as_ref()
                .and_then(|c| c.proxy_url().map(|s| s.to_string())),
            http_client: gs.http_client.clone(),
            callbacks: gs.callbacks.clone(),
            document_url: gs.document.url(),
            intercept_tx: if gs.intercept_enabled {
                gs.intercept_tx.clone()
            } else {
                None
            },
            cache_disabled: gs.cache_disabled.get(),
            preflight_cache: Arc::clone(&gs.preflight_cache),
            http_cache: Arc::clone(&gs.http_cache),
        };
        (init, blocked_pattern)
    };
    // Recorded after the scope closes — record_failed_fetch re-borrows
    // this state, which cannot nest under the held borrow_mut.
    if let Some(pattern) = blocked_pattern {
        let rid = record_failed_fetch(
            state,
            &FetchFailure {
                url: url.to_string(),
                method: method.to_string(),
                reason: format!("blocked by Network.setBlockedURLs pattern: {pattern}"),
                kind: diting_net::NetFailure::BlockedByInspector,
                final_url: url.to_string(),
                redirects: Vec::new(),
                started,
            },
        );
        super::fetch_stream::tag_row_sec_fetch_dest(state, &rid, req_dest);
        super::fetch_stream::tag_row_worker_wid(state, &rid, req_wid.as_deref());
        return Err(serde_json::json!({
            "status": 0,
            "body": "",
            "url": url,
            "headers": {},
            "blocked": true,
        })
        .to_string());
    }
    if init.http_client.as_ref().is_some_and(|c| c.is_offline())
        && !url.starts_with("data:")
        && !url.starts_with("blob:")
        && !url.starts_with("file:")
    {
        let rid = record_failed_fetch(
            state,
            &FetchFailure {
                url: url.to_string(),
                method: method.to_string(),
                reason: "net::ERR_INTERNET_DISCONNECTED".to_string(),
                kind: diting_net::NetFailure::InternetDisconnected,
                final_url: url.to_string(),
                redirects: Vec::new(),
                started,
            },
        );
        super::fetch_stream::tag_row_sec_fetch_dest(state, &rid, req_dest);
        super::fetch_stream::tag_row_worker_wid(state, &rid, req_wid.as_deref());
        return Err(serde_json::json!({
            "status": 0,
            "body": "",
            "url": url,
            "headers": {},
            "blocked": true,
            "error": "net::ERR_INTERNET_DISCONNECTED",
        })
        .to_string());
    }
    Ok((init, body_is_base64))
}

/// Process-wide monotonic counter for script-initiated `fetch-{N}` request IDs.
/// Keeps `Network.*` `requestId` values unique across realm rebuilds (e.g.
/// mid-navigation client/meta redirects or sequential navigations on one tab).
static FETCH_REQUEST_ID_SEQ: AtomicU64 = AtomicU64::new(1);

fn next_fetch_request_id() -> String {
    format!(
        "fetch-{}",
        FETCH_REQUEST_ID_SEQ.fetch_add(1, Ordering::Relaxed)
    )
}

/// Tighter response-body retention caps when CDP `Network.enable` is not
/// active and no `DITING_NETWORK_BODY_BUFFER_*` env override was supplied.
/// Large static subresources (> 64 KiB) are skipped while XHR/fetch API JSON
/// payloads keep a 1 MiB single / 2 MiB total budget.
pub(crate) const NON_CDP_JS_BODY_ENTRY_LIMIT: usize = 96;
pub(crate) const NON_CDP_JS_BODY_BYTE_LIMIT: usize = 1024 * 1024;
pub(crate) const NON_CDP_JS_BODY_TOTAL_BYTE_LIMIT: usize = 2 * 1024 * 1024;
pub(crate) const IDLE_NON_CDP_JS_BODY_TOTAL_BYTE_LIMIT: usize = 1024 * 1024;
const NON_CDP_SUBRESOURCE_BODY_CAP: usize = 64 * 1024;

pub(crate) fn effective_js_body_limits(cdp_enabled: bool) -> (usize, usize, usize) {
    let entries = if cdp_enabled || std::env::var_os("DITING_NETWORK_BODY_BUFFER_ENTRIES").is_some()
    {
        response_body_entry_limit()
    } else {
        NON_CDP_JS_BODY_ENTRY_LIMIT
    };
    let max_bytes = if cdp_enabled || std::env::var_os("DITING_NETWORK_BODY_BUFFER_BYTES").is_some()
    {
        response_body_byte_limit()
    } else {
        NON_CDP_JS_BODY_BYTE_LIMIT
    };
    let max_total =
        if cdp_enabled || std::env::var_os("DITING_NETWORK_BODY_BUFFER_TOTAL_BYTES").is_some() {
            response_body_total_byte_limit()
        } else {
            NON_CDP_JS_BODY_TOTAL_BYTE_LIMIT
        };
    (entries, max_bytes, max_total)
}

pub(crate) fn trim_js_network_response_bodies(
    gs: &mut super::state::JsState,
    max_entries: usize,
    max_total_bytes: usize,
) {
    while gs.network_response_body_order.len() > max_entries
        || gs.network_response_body_bytes > max_total_bytes
    {
        let Some(oldest) = gs.network_response_body_order.pop_front() else {
            break;
        };
        if let Some(evicted) = gs.network_response_bodies.remove(&oldest) {
            gs.network_response_body_bytes =
                gs.network_response_body_bytes.saturating_sub(evicted.len());
        }
    }
    if gs.network_response_bodies.is_empty()
        || gs.network_response_bodies.capacity()
            > gs.network_response_bodies.len().saturating_mul(2).max(16)
    {
        gs.network_response_bodies.shrink_to_fit();
        gs.network_response_body_order.shrink_to_fit();
    }
}

fn is_large_non_api_subresource(ev: &FetchNetworkEvent) -> bool {
    ev.body_size > NON_CDP_SUBRESOURCE_BODY_CAP
        && ev.request_headers.iter().any(|(k, v)| {
            k.eq_ignore_ascii_case("sec-fetch-dest")
                && matches!(
                    v.to_ascii_lowercase().as_str(),
                    "script" | "style" | "image" | "font"
                )
        })
}

/// Records a successful fetch's body + network event (upstream #406/#360):
/// keyed `fetch-{N}`, LRU-bounded, so the CDP layer can emit Network events
/// and resolve getResponseBody for fetch()/XHR traffic. Extracted from the
/// walk so the sync driver can record after its worker thread returns.
pub(super) fn record_fetch_network_event(state: &OpState, ev: &FetchNetworkEvent) -> String {
    let gs = state.borrow::<SharedState>().clone();
    let mut gs = gs.borrow_mut();
    gs.network_response_body_counter += 1;
    let request_id = next_fetch_request_id();
    let (max_entries, max_bytes, max_total_bytes) =
        effective_js_body_limits(gs.cdp_network_enabled);
    let skip_body = !gs.cdp_network_enabled && is_large_non_api_subresource(ev);
    if !skip_body
        && max_entries > 0
        && max_bytes > 0
        && max_total_bytes > 0
        && ev.body_size <= max_bytes
        && ev.body_size <= max_total_bytes
    {
        let retained = match &ev.stored_text {
            Some(text) => RetainedNetworkBody::Text(text.clone()),
            None => {
                RetainedNetworkBody::Binary(BASE64.decode(&ev.resp_body_base64).unwrap_or_default())
            }
        };
        let stored_len = retained.len();
        if stored_len <= max_bytes && stored_len <= max_total_bytes {
            if let Some(prev) = gs
                .network_response_bodies
                .insert(request_id.clone(), retained)
            {
                gs.network_response_body_bytes =
                    gs.network_response_body_bytes.saturating_sub(prev.len());
                gs.network_response_body_order
                    .retain(|id| id != &request_id);
            }
            gs.network_response_body_bytes =
                gs.network_response_body_bytes.saturating_add(stored_len);
            gs.network_response_body_order.push_back(request_id.clone());
            trim_js_network_response_bodies(&mut gs, max_entries, max_total_bytes);
        }
    }
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64();
    gs.js_network_events.push(JsNetworkEvent {
        request_id: request_id.clone(),
        url: ev.url.clone(),
        method: ev.method.clone(),
        status: ev.status,
        response_headers: ev.response_headers.clone(),
        request_headers: ev.request_headers.clone(),
        body_size: ev.body_size,
        timestamp,
        error: None,
        failure: None,
        final_url: ev.final_url.clone(),
        redirects: ev.redirects.clone(),
        started: ev.started,
        post_data: ev.post_data.clone(),
    });
    const MAX_JS_NETWORK_EVENTS: usize = 4096;
    if gs.js_network_events.len() > MAX_JS_NETWORK_EVENTS {
        let overflow = gs.js_network_events.len() - MAX_JS_NETWORK_EVENTS;
        gs.js_network_events.drain(0..overflow);
    }
    request_id
}

/// Replays the failure events the walk collected into the network-event log
/// (a sequential walk yields at most one).
pub(super) fn replay_fetch_failures(
    state: &OpState,
    failures: &[FetchFailure],
    worker_wid: Option<&str>,
    intercept_row_id: Option<&str>,
) {
    for f in failures {
        let recorded = record_failed_fetch(state, f);
        super::fetch_stream::tag_row_worker_wid(state, &recorded, worker_wid);
        if let Some(pre) = intercept_row_id {
            rekey_js_network_row(state, &recorded, pre);
        }
    }
}

/// #226: mirror of async fetch completions, keyed by the JS shim's per-call
/// key. A watchdog TerminateExecution landing mid event-loop tick eats op
/// settlements silently — deno_core pops the completed batch in
/// `dispatch_event_loop_tick`, the tick (or the microtask carrying the await
/// continuation) dies, and the phase dispatchers swallow the termination as
/// `Ok(false)`, so neither side ever learns. The JS side probes this table
/// from the macrotask-recover hook (which runs on every unwind) and a slow
/// heartbeat, and settles its outer promise manually via `op_fetch_take`.
/// Byte-bounded: a lost settlement that is never probed out is exactly the
/// entry that lingers longest, and bodies can be megabyte configs.
#[derive(Default)]
pub(crate) struct FetchSettlements {
    pub(super) deque: std::collections::VecDeque<(String, String)>,
    pub(super) total_bytes: usize,
}

pub(super) const FETCH_SETTLEMENT_MAX_BYTES: usize = 8 * 1024 * 1024;
pub(super) const FETCH_SETTLEMENT_MAX_ENTRIES: usize = 64;

impl FetchSettlements {
    fn push(&mut self, key: String, payload: String) {
        if payload.len() > FETCH_SETTLEMENT_MAX_BYTES {
            return;
        }
        self.total_bytes += payload.len();
        self.deque.push_back((key, payload));
        while self.deque.len() > FETCH_SETTLEMENT_MAX_ENTRIES
            || self.total_bytes > FETCH_SETTLEMENT_MAX_BYTES
        {
            match self.deque.pop_front() {
                Some((_, p)) => self.total_bytes = self.total_bytes.saturating_sub(p.len()),
                None => break,
            }
        }
    }

    fn take(&mut self, key: &str) -> Option<String> {
        let pos = self.deque.iter().rposition(|(k, _)| k == key)?;
        let (_, payload) = self.deque.remove(pos)?;
        self.total_bytes = self.total_bytes.saturating_sub(payload.len());
        if self.deque.is_empty() {
            self.deque.shrink_to_fit();
        }
        Some(payload)
    }

    /// Drop one settled key once the normal JS `fetch()` promise has received
    /// its payload, freeing the cloned JSON string immediately.
    pub(crate) fn ack(&mut self, key: &str) -> bool {
        let Some(pos) = self.deque.iter().rposition(|(k, _)| k == key) else {
            return false;
        };
        if let Some((_, payload)) = self.deque.remove(pos) {
            self.total_bytes = self.total_bytes.saturating_sub(payload.len());
        }
        if self.deque.is_empty() {
            self.deque.shrink_to_fit();
        }
        true
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.deque.len()
    }

    #[cfg(test)]
    pub(crate) fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    /// Clear all mirrored settlements and release backing capacity when zero
    /// fetches remain in flight.
    pub(crate) fn clear_and_shrink(&mut self) {
        if !self.deque.is_empty() {
            self.deque.clear();
        }
        if self.deque.capacity() > 0 {
            self.deque.shrink_to_fit();
        }
        self.total_bytes = 0;
    }
}

/// Unix seconds "now" — the one clock every fetch-row stamp shares (#229:
/// op entry = request dispatch; stamps taken later, after an intercept
/// wait or gate walk, would misorder HAR rows).
pub(super) fn now_unix() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

/// Mirror one fetch settlement onto the #226 ring. Every async-op exit —
/// the walk's success/error AND the pre-walk short-circuits (SSRF /
/// setBlockedURLs return, intercept Fulfill/Fail, rewrite blocks) — owes
/// the JS probe a settlement; an exit that skips this turns a
/// watchdog-eaten completion into a promise that never settles.
pub(super) fn push_fetch_settlement(
    state: &std::rc::Rc<std::cell::RefCell<OpState>>,
    key: &str,
    value: String,
) {
    if !key.is_empty() {
        state
            .borrow_mut()
            .borrow_mut::<FetchSettlements>()
            .push(key.to_string(), value);
    }
}

/// Probe-and-take one mirrored completion. `""` = not completed (or already
/// evicted); a payload starting with NUL is a rejection notice, anything else
/// is the op's JSON result verbatim.
///
/// Control keys starting with NUL (`"\0"` = clear & shrink all; `"\0<key>"` =
/// ack/drop `<key>`) allow the JS fetch settlement path to free payloads
/// immediately on normal completion without copying them back into V8.
#[diting_op]
#[string]
pub(super) fn op_fetch_take(state: &mut OpState, #[string] key: String) -> String {
    let table = state.borrow_mut::<FetchSettlements>();
    if let Some(rest) = key.strip_prefix('\0') {
        if rest.is_empty() {
            table.clear_and_shrink();
        } else {
            table.ack(rest);
        }
        return String::new();
    }
    table.take(&key).unwrap_or_default()
}

/// 10d host flip: the body runs on OUR Vm host — hand-called from
/// `async_glue::op_fetch_url_impl` (the raw wrapper sees `(promise_id,
/// user args...)`; the JS async stub owns the promise). The `Rc<RefCell<
/// OpState>>` face is our own state cell now; the JsErrorBox error face
/// stays (leaf crate), collapsing to a message string at the glue.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn op_fetch_url_body(
    state: Rc<RefCell<OpState>>,
    url: String,
    method: String,
    headers_json: String,
    body: String,
    origin: String,
    mode: String,
    credentials: String,
    // "policy\0init" — bundled to stay under deno_core's async op arg limit.
    referrer: String,
) -> Result<String, deno_error::JsErrorBox> {
    if method == "__DITING_STREAM_READ" || method == "__DITING_STREAM_ABORT" {
        return super::fetch_stream::handle_stream_op(&state, &url, &method).await;
    }
    if method == "__DITING_SW_RECORD" || method == "__DITING_SW_FAIL" {
        return Ok(super::fetch_stream::handle_sw_record_op(
            &state,
            &url,
            &method,
            &headers_json,
            &body,
        ));
    }
    // deno_core async op codegen caps explicit args; the Referer pair rides one slot
    // (3rd segment: #226 settlement key; 4th segment: RequestRedirect mode; 5th: stream flag).
    let mut referrer_segs = referrer.split('\u{0}');
    let referrer_policy = referrer_segs.next().unwrap_or("").to_string();
    let referrer_init = referrer_segs.next().unwrap_or("about:client").to_string();
    let settle_key = referrer_segs.next().unwrap_or("").to_string();
    let redirect_mode = match referrer_segs.next().unwrap_or("follow") {
        "" => "follow".to_string(),
        other => other.to_string(),
    };
    let stream_seg = referrer_segs.next().unwrap_or("");
    let mut allow_stream = matches!(stream_seg, "stream" | "stream_sig");
    let has_explicit_signal = stream_seg == "stream_sig";
    let cache_mode = match referrer_segs.next().unwrap_or("default") {
        "" => "default".to_string(),
        other => other.to_string(),
    };
    // "" = the caller carried no explicit policy (fetch init unset, loaders,
    // XHR): fall back to the document's own policy (Referrer-Policy header or
    // <meta name=referrer>), else fetch_referer applies the spec default.
    let referrer_policy = if referrer_policy.is_empty() {
        resolve_document_referrer_policy(&state.borrow())
    } else {
        referrer_policy
    };
    tracing::debug!(
        "op_fetch_url called: {} {} (intercept check pending)",
        method,
        url
    );

    // One entry stamp, every exit's truth (#229): rows stamped later —
    // after the intercept wait or gate walk — would order behind requests
    // dispatched after them.
    let started_unix = now_unix();
    // Bind first: the `state.borrow()` temporary must drop before the arm
    // body re-borrows for the settlement push (same nesting rule gather's
    // own record_failed_fetch follows).
    let gathered = gather_fetch_parts(&state.borrow(), &url, &method, &headers_json, started_unix);
    let (init, body_is_base64) = match gathered {
        Ok(parts) => parts,
        Err(json) => {
            // Pre-walk short-circuit (SSRF / blocked pattern): still an
            // op exit, still owes the probe its settlement (#226 — the
            // mirror must cover every exit, not just the walk's).
            push_fetch_settlement(&state, &settle_key, json.clone());
            return Ok(json);
        }
    };
    let FetchRequestInit {
        cookie_jar,
        in_flight,
        in_flight_list,
        proxy_url,
        http_client,
        callbacks,
        document_url,
        intercept_tx,
        cache_disabled,
        preflight_cache,
        http_cache,
    } = init;

    let mut url = url;
    let mut method = method;
    let mut body_bytes: Vec<u8> = if body_is_base64 {
        BASE64.decode(&body).unwrap_or_default()
    } else {
        body.into_bytes()
    };
    let mut custom_headers: std::collections::HashMap<String, String> =
        serde_json::from_str(&headers_json).unwrap_or_default();
    take_header_ci(&mut custom_headers, "__diting_body_b64");
    take_header_ci(&mut custom_headers, "__diting_sync_timeout_ms");
    let force_preflight =
        take_header_ci(&mut custom_headers, "__diting_force_preflight").as_deref() == Some("1");
    let is_stream_upload =
        take_header_ci(&mut custom_headers, "__diting_stream_upload").as_deref() == Some("1");
    let preload_dest = take_header_ci(&mut custom_headers, "__diting_preload_dest");
    let custom_rt = take_header_ci(&mut custom_headers, "__diting_resource_type");
    let require_b64_hdr =
        take_header_ci(&mut custom_headers, "__diting_require_b64").as_deref() == Some("1");
    let fetch_rt = custom_rt.as_deref().unwrap_or("Fetch");
    let sec_fetch_dest_b64 = custom_headers.iter().any(|(k, v)| {
        k.eq_ignore_ascii_case("sec-fetch-dest")
            && matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "image" | "font" | "audio" | "video" | "iframe" | "frame" | "document"
            )
    });
    let require_b64 = require_b64_hdr || sec_fetch_dest_b64;
    let rt_sec_fetch_dest = super::fetch_stream::resource_type_sec_fetch_dest(fetch_rt);
    if let Some(dest) = rt_sec_fetch_dest {
        if !custom_headers
            .keys()
            .any(|k| k.eq_ignore_ascii_case("sec-fetch-dest"))
        {
            custom_headers.insert("Sec-Fetch-Dest".to_string(), dest.to_string());
        }
    }
    let sw_initial_hop: Option<(String, u16, String, String)> =
        take_header_ci(&mut custom_headers, "__diting_sw_hop")
            .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
            .and_then(|v| {
                let u = v.get("url")?.as_str()?.to_string();
                let s = v.get("status")?.as_u64()? as u16;
                let loc = v.get("location")?.as_str()?.to_string();
                let m = v.get("method")?.as_str()?.to_string();
                Some((u, s, loc, m))
            });

    let worker_origin_override = take_header_ci(&mut custom_headers, "__diting_worker_origin");
    let page_origin = resolve_fetch_page_origin(
        &origin,
        worker_origin_override.as_deref(),
        &document_url,
        &url,
    );

    let worker_wid = custom_headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("__diting_worker_wid"))
        .map(|(_, v)| v.clone());
    let mut base_custom_headers = custom_headers.clone();
    base_custom_headers.retain(|k, _| !is_internal_diting_header(k));
    let mut hop_headers_replaced = false;
    let mut intercept_row_id: Option<String> = None;
    let intercept_tx_post = intercept_tx.clone();
    if let Some(tx) = intercept_tx.as_ref() {
        let row_id = mint_fetch_row_id(&state.borrow());
        intercept_row_id = Some(row_id.clone());
        match pause_initial_hop(
            tx,
            &row_id,
            fetch_rt,
            &page_origin,
            &mut url,
            &mut method,
            &mut custom_headers,
            &mut body_bytes,
        )
        .await
        {
            InitialInterceptOutcome::Proceed {
                headers_replaced,
                intercept_response,
            } => {
                hop_headers_replaced = headers_replaced;
                if intercept_response {
                    allow_stream = false;
                }
            }
            InitialInterceptOutcome::Fulfill {
                status,
                headers: h,
                body: b,
                request_headers,
            } => {
                let post_data = (!body_bytes.is_empty())
                    .then(|| String::from_utf8_lossy(&body_bytes).into_owned());
                return Ok(finish_fulfilled_fetch(
                    &state,
                    &settle_key,
                    intercept_row_id.as_deref(),
                    worker_wid.as_deref(),
                    &redirect_mode,
                    url,
                    method,
                    status,
                    h,
                    request_headers,
                    b,
                    started_unix,
                    post_data,
                ));
            }
            InitialInterceptOutcome::Fail {
                url: f_url,
                reason,
                kind,
            } => {
                return Ok(finish_blocked_fetch_kind(
                    &state,
                    &settle_key,
                    intercept_row_id.as_deref(),
                    fetch_rt == "Font",
                    worker_wid.as_deref(),
                    f_url,
                    method,
                    reason,
                    kind,
                    started_unix,
                ));
            }
        }
    } else if let Some(wid) = worker_wid.as_deref() {
        let row_id = mint_fetch_row_id(&state.borrow());
        super::fetch_stream::announce_worker_request(
            &state.borrow(),
            wid,
            &row_id,
            &url,
            &method,
            fetch_rt,
        );
        intercept_row_id = Some(row_id);
    }
    custom_headers.retain(|k, _| !is_internal_diting_header(k));

    // W3C Preload §3: reuse an in-flight or completed document script preload
    // (`<link rel="preload" as="script">` / parser `<script src>`) instead of
    // issuing a duplicate wire request for the same URL + CORS/credentials key.
    let parsed_creds = FetchCredentials::parse(&credentials);
    if intercept_tx_post.is_none()
        && preload_dest.as_deref() == Some("script")
        && method.eq_ignore_ascii_case("GET")
        && body_bytes.is_empty()
        && custom_headers.is_empty()
        && redirect_mode == "follow"
    {
        if let Some(rt) = preload_resource_type(&mode, parsed_creds) {
            let maybe_preload: Option<DocumentScriptPreload> = {
                let op_state = state.borrow();
                let shared = op_state.borrow::<SharedState>();
                let js_state = shared.borrow();
                let mut map = js_state.document_script_preloads.borrow_mut();
                map.remove(&(url.clone(), rt))
            };
            if let Some(preload) = maybe_preload {
                if let Some(json) = serve_document_script_preload(
                    &state,
                    preload,
                    &url,
                    &method,
                    &page_origin,
                    &mode,
                    parsed_creds,
                    &callbacks,
                    started_unix,
                    &settle_key,
                    require_b64,
                )
                .await
                {
                    return Ok(json);
                }
            }
        }
    }

    let mut deps = FetchWalkDeps {
        url,
        method,
        custom_headers,
        body_bytes,
        page_origin,
        mode,
        redirect_mode,
        credentials: parsed_creds,
        cookie_jar,
        in_flight,
        in_flight_list,
        http_client,
        proxy_url,
        document_url,
        referrer_policy,
        referrer_init,
        callbacks,
        failures: Vec::new(),
        // #229: op entry = request dispatch. Stamped before the first hop
        // goes out so the HAR face can order concurrent requests by start,
        // not by which response landed first.
        started_unix,
        allow_stream,
        has_explicit_signal,
        cache_mode,
        live_stream: None,
        intercept_tx,
        intercept_row_id: intercept_row_id.clone(),
        intercept_resource_type: fetch_rt.to_string(),
        sw_initial_hop,
        base_custom_headers,
        hop_headers_replaced,
        cache_disabled,
        preflight_cache,
        http_cache,
        force_preflight,
        is_stream_upload,
        require_b64,
    };

    let mut outcome = match fetch_url_walk(&mut deps).await {
        Ok(outcome) => outcome,
        Err(e) => {
            replay_fetch_failures(
                &state.borrow(),
                &deps.failures,
                worker_wid.as_deref(),
                intercept_row_id.as_deref(),
            );
            push_fetch_settlement(&state, &settle_key, format!("\u{0}{e}"));
            return Err(e);
        }
    };
    // CDP Fetch 401 auth challenge + Response-stage interception.
    if let Some(tx) = intercept_tx_post.as_ref() {
        if let Some(short_circuit_json) = run_post_walk_intercept(
            &state,
            tx,
            &mut deps,
            &mut outcome,
            fetch_rt,
            &settle_key,
            intercept_row_id.as_deref(),
            worker_wid.as_deref(),
            started_unix,
        )
        .await
        {
            return Ok(short_circuit_json);
        }
    }
    replay_fetch_failures(
        &state.borrow(),
        &deps.failures,
        worker_wid.as_deref(),
        intercept_row_id.as_deref(),
    );
    if let Some(mut ls) = deps.live_stream.take() {
        ls.worker_wid = worker_wid.clone();
        super::fetch_stream::register_live_stream(&state, ls, &mut outcome.json);
    }
    if let Some(ev) = outcome.network.as_ref() {
        let request_id = record_fetch_network_event(&state.borrow(), ev);
        super::fetch_stream::tag_row_sec_fetch_dest(
            &state.borrow(),
            &request_id,
            rt_sec_fetch_dest,
        );
        super::fetch_stream::tag_row_worker_wid(
            &state.borrow(),
            &request_id,
            worker_wid.as_deref(),
        );
        if let Some(pre) = &intercept_row_id {
            rekey_js_network_row(&state.borrow(), &request_id, pre);
        }
        // #224: status rides the line — the doudian post-mortem had 0-byte
        // completions whose status was unknowable from the log, and
        // "empty 200" vs "synthesized 0" are different bugs.
        tracing::debug!(
            "op_fetch_url completed: {} {} ({} bytes, status {}, network event {})",
            ev.method,
            ev.url,
            ev.body_size,
            ev.status,
            request_id,
        );
    }
    if !settle_key.is_empty() {
        push_fetch_settlement(&state, &settle_key, outcome.json.clone());
    }
    Ok(outcome.json)
}

#[allow(clippy::too_many_arguments)]
fn preload_resource_type(
    mode: &str,
    credentials: FetchCredentials,
) -> Option<diting_net::ResourceType> {
    match mode {
        "no-cors" if credentials == FetchCredentials::Include => {
            Some(diting_net::ResourceType::Script)
        }
        "cors" if credentials == FetchCredentials::Include => {
            Some(diting_net::ResourceType::CorsScriptCredentials)
        }
        "cors" => Some(diting_net::ResourceType::CorsScript),
        _ => None,
    }
}

/// The seven Referrer Policy tokens ("" is the "unset" marker, not a policy).
pub(crate) const REFERRER_POLICY_TOKENS: [&str; 7] = [
    "no-referrer",
    "no-referrer-when-downgrade",
    "origin",
    "origin-when-cross-origin",
    "strict-origin",
    "strict-origin-when-cross-origin",
    "unsafe-url",
];

/// Resolve the effective `page_origin` for `op_fetch_url` / `op_fetch_url_sync`.
///
/// `__diting_worker_origin` is ONLY honoured when it downgrades an opaque
/// `data:` worker to `"null"` — never allowing an arbitrary user-supplied
/// request header to spoof another origin and bypass SOP/CORS/cookie isolation.
/// When `origin` is empty on an HTTP(S) document, anchor on the authoritative
/// Rust `document_url` origin instead of adopting the target request's origin.
pub(super) fn resolve_fetch_page_origin(
    origin: &str,
    worker_origin_override: Option<&str>,
    document_url: &str,
    target_url: &str,
) -> String {
    if worker_origin_override == Some("null") {
        return "null".to_string();
    }
    if !origin.is_empty() {
        return origin.to_string();
    }
    request_origin(document_url)
        .or_else(|| request_origin(target_url))
        .unwrap_or_default()
}

fn take_header_ci(map: &mut HashMap<String, String>, name: &str) -> Option<String> {
    let mut found = None;
    let keys: Vec<String> = map
        .keys()
        .filter(|k| k.eq_ignore_ascii_case(name))
        .cloned()
        .collect();
    for k in keys {
        if let Some(v) = map.remove(&k) {
            if found.is_none() {
                found = Some(v);
            }
        }
    }
    found
}

pub(crate) fn glob_match(pattern: &str, url: &str) -> bool {
    if pattern == "*" {
        return true;
    }
    if let Some(mid) = pattern.strip_prefix('*').and_then(|p| p.strip_suffix('*')) {
        return url.contains(mid);
    }
    if let Some(tail) = pattern.strip_prefix('*') {
        return url.ends_with(tail);
    }
    if let Some(head) = pattern.strip_suffix('*') {
        return url.starts_with(head);
    }
    url == pattern
}

/// Record a `status: 0` network event for a fetch that never produced a
/// servable response — SSRF-blocked, URL-blocklisted, CORS-refused, or dead
/// at the transport layer. The success path records via
/// `record_fetch_network_event`; without this companion every early exit
/// vanished from the session /network log, and a page whose API calls all
/// died here read as "never issued a request" — exactly the ghost the taobao
/// shop-SPA report chased (punished mtop XHRs are CORS-refused after the
/// body arrives, so the whole call site went dark).
pub(super) fn record_failed_fetch(state: &OpState, f: &FetchFailure) -> String {
    let gs = state.borrow::<SharedState>().clone();
    let mut gs = gs.borrow_mut();
    gs.network_response_body_counter += 1;
    // Same globally monotonic `fetch-{N}` id space as the success path (no
    // body is stored under it — there is none to retrieve); keeps ids unique
    // across interleaved failures, successes, and realm rebuilds.
    let request_id = next_fetch_request_id();
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64();
    gs.js_network_events.push(JsNetworkEvent {
        request_id: request_id.clone(),
        url: f.url.clone(),
        method: f.method.clone(),
        status: 0,
        response_headers: HashMap::new(),
        request_headers: HashMap::new(),
        body_size: 0,
        timestamp,
        error: Some(f.reason.clone()),
        failure: Some(f.kind.clone()),
        final_url: f.final_url.clone(),
        redirects: f.redirects.clone(),
        started: f.started,
        post_data: None,
    });
    const MAX_JS_NETWORK_EVENTS: usize = 4096;
    if gs.js_network_events.len() > MAX_JS_NETWORK_EVENTS {
        let overflow = gs.js_network_events.len() - MAX_JS_NETWORK_EVENTS;
        gs.js_network_events.drain(0..overflow);
    }
    request_id
}

/// Mints the row id an interception pause announces: the same counter the
/// record paths use, so the id is unique in the page regardless of how the
/// request ends. The row written later rekeys to it.
fn mint_fetch_row_id(state: &OpState) -> String {
    let gs = state.borrow::<SharedState>().clone();
    let mut gs = gs.borrow_mut();
    gs.network_response_body_counter += 1;
    next_fetch_request_id()
}

/// Renames a just-recorded network row (and its retained body) to the id
/// the interception pause minted for the request. The CDP layer pairs
/// `Fetch.requestPaused` with the row's `Network.requestWillBeSent` on
/// that id; the row was written under a fresh one because recording mints
/// at write time, after the pause already went out.
pub(super) fn rekey_js_network_row(state: &OpState, old_id: &str, new_id: &str) {
    if old_id == new_id {
        return;
    }
    let gs = state.borrow::<SharedState>().clone();
    let mut gs = gs.borrow_mut();
    if let Some(row) = gs
        .js_network_events
        .iter_mut()
        .find(|row| row.request_id == old_id)
    {
        row.request_id = new_id.to_string();
    }
    if let Some(body) = gs.network_response_bodies.remove(old_id) {
        gs.network_response_bodies.insert(new_id.to_string(), body);
        for key in gs.network_response_body_order.iter_mut() {
            if key == old_id {
                *key = new_id.to_string();
            }
        }
    }
}

/// The driver's give-up horizon comes from the env knob
/// `DITING_SYNC_XHR_TIMEOUT_MS` with a 120 000ms default and 50ms
/// floor — shrinkable so the abandonment row is testable in CI.
pub(super) fn sync_xhr_timeout_ms() -> u64 {
    diting_env::env_knobs::sync_xhr_timeout_ms()
}

/// Synchronous twin of op_fetch_url (obscura#908): XHR.open(..., false) +
/// send() must issue the request and return with status populated, with no
/// event-loop turn in between. deno_core async ops only resolve when the
/// embedding pumps the event loop after the eval returns — impossible while
/// JS holds the thread inside send() — so the shared walk runs on a worker
/// thread with its own current-thread tokio runtime and this op blocks on
/// the reply channel.
///
/// Two divergences from the async path, both inherent to holding the JS
/// thread:
/// - CDP Fetch interception is skipped: a resolution cannot be delivered
///   while the dispatch that raised the request is parked here (the same
///   reason the async path's interception wait is bounded).
/// - The shared fetch client is touched from a second runtime.
#[diting_op]
#[string]
pub(super) fn op_fetch_url_sync(
    state: &OpState,
    #[string] url: String,
    #[string] method: String,
    #[string] headers_json: String,
    #[string] body: String,
    #[string] origin: String,
    #[string] mode: String,
    #[string] credentials: String,
) -> Result<String, deno_error::JsErrorBox> {
    // Same #229 entry stamp as the async driver — gather's short-circuit
    // rows and the walk's deps both read the dispatch time.
    let started_unix = now_unix();
    let (init, body_is_base64) =
        gather_fetch_parts(state, &url, &method, &headers_json, started_unix)
            .map_err(deno_error::JsErrorBox::generic)?;
    let FetchRequestInit {
        cookie_jar,
        in_flight,
        in_flight_list,
        proxy_url,
        http_client,
        callbacks,
        document_url,
        intercept_tx,
        cache_disabled,
        preflight_cache,
        http_cache,
    } = init;
    let body_bytes = if body_is_base64 {
        BASE64.decode(&body).unwrap_or_default()
    } else {
        body.into_bytes()
    };
    let mut custom_headers: std::collections::HashMap<String, String> =
        serde_json::from_str(&headers_json).unwrap_or_default();
    take_header_ci(&mut custom_headers, "__diting_body_b64");
    let force_preflight =
        take_header_ci(&mut custom_headers, "__diting_force_preflight").as_deref() == Some("1");
    take_header_ci(&mut custom_headers, "__diting_stream_upload");
    take_header_ci(&mut custom_headers, "__diting_preload_dest");
    take_header_ci(&mut custom_headers, "__diting_resource_type");
    take_header_ci(&mut custom_headers, "__diting_require_b64");
    take_header_ci(&mut custom_headers, "__diting_sw_hop");
    let worker_wid = custom_headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("__diting_worker_wid"))
        .map(|(_, v)| v.clone());
    let intercept_row_id = if intercept_tx.is_some() {
        Some(mint_fetch_row_id(state))
    } else if let Some(wid) = worker_wid.as_deref() {
        take_header_ci(&mut custom_headers, "__diting_worker_wid");
        let row_id = mint_fetch_row_id(state);
        super::fetch_stream::announce_worker_request(state, wid, &row_id, &url, &method, "XHR");
        Some(row_id)
    } else {
        take_header_ci(&mut custom_headers, "__diting_worker_wid");
        None
    };
    let timeout_cap_ms = take_header_ci(&mut custom_headers, "__diting_sync_timeout_ms")
        .and_then(|s| s.parse::<u64>().ok())
        .map(|ms| ms.max(50));

    let worker_origin_override = take_header_ci(&mut custom_headers, "__diting_worker_origin");
    let page_origin = resolve_fetch_page_origin(
        &origin,
        worker_origin_override.as_deref(),
        &document_url,
        &url,
    );

    let mut base_custom_headers = custom_headers.clone();
    base_custom_headers.retain(|k, _| !is_internal_diting_header(k));
    if intercept_tx.is_none() {
        custom_headers.retain(|k, _| !is_internal_diting_header(k));
    }
    let mut deps = FetchWalkDeps {
        url,
        method,
        custom_headers,
        body_bytes,
        page_origin,
        mode,
        redirect_mode: "follow".to_string(),
        credentials: FetchCredentials::parse(&credentials),
        cookie_jar,
        in_flight,
        in_flight_list,
        // Sync XHR runs on a separate `current_thread` Tokio runtime while the
        // V8 thread's runtime is parked. Fork fresh connection pools so we never
        // reuse an HTTP/2 connection whose driver task is frozen on the parked
        // runtime (which otherwise deadlocks same-origin sync XHR until timeout).
        http_client: http_client.map(|c| std::sync::Arc::new(c.clone_fresh_pool())),
        proxy_url,
        document_url,
        // XHR has no referrerPolicy surface (Fetch-only RequestInit); the
        // document's own policy (header / <meta name=referrer>) applies.
        referrer_policy: resolve_document_referrer_policy(state),
        referrer_init: "about:client".to_string(),
        callbacks,
        failures: Vec::new(),
        // #229: op entry = request dispatch. Stamped before the first hop
        // goes out so the HAR face can order concurrent requests by start,
        // not by which response landed first.
        started_unix,
        allow_stream: false,
        has_explicit_signal: false,
        cache_mode: "default".to_string(),
        live_stream: None,
        intercept_tx: intercept_tx.clone(),
        intercept_row_id: intercept_row_id.clone(),
        intercept_resource_type: "XHR".to_string(),
        sw_initial_hop: None,
        base_custom_headers,
        hop_headers_replaced: false,
        cache_disabled,
        preflight_cache,
        http_cache,
        force_preflight,
        is_stream_upload: false,
        require_b64: true,
    };

    let (tx, rx) = std::sync::mpsc::channel();
    // The driver can give up before the walk does: recv_timeout below fires
    // while the worker is still mid-walk (multi-hop slow hops outlive it),
    // and the worker's eventual failure replay then dies with the thread —
    // the request would vanish from in_flight with no terminal row (#84
    // observability: hung/failed requests must leave a trace). Captured
    // here so the abandonment row can be recorded on the timeout branch.
    let abandon_url = deps.url.clone();
    let abandon_method = deps.method.clone();
    let abandon_started = deps.started_unix;
    let mut timeout_ms = sync_xhr_timeout_ms().min(86_400_000);
    if let Some(cap) = timeout_cap_ms {
        timeout_ms = timeout_ms.min(cap);
    }
    // Cloned before the wait loop. A script watchdog's TerminateExecution
    // does not unwind a thread parked in recv; polling the flag is what
    // lets the 5s script guard and the 30s navigation deadline actually
    // return (hn.algolia.com held a fetch for 7 minutes this way).
    let isolate = state.try_borrow::<v8::IsolateHandle>().cloned();
    // Same bit the phase watchdog and the per-script guard set at fire
    // time. The V8 flag stays false until the op returns and unwinding
    // starts, so polling it never aborted a parked sync XHR (Nintendo's
    // softPickup.js then held the classic phase for 30s and the footer
    // scripts never ran).
    let watchdog_fired = state
        .try_borrow::<crate::runtime::StaleTerminationFlag>()
        .map(|flag| flag.0.clone());
    // Cancels the worker's walk when this op returns on ANY path (result,
    // watchdog, deadline): the sender is dropped with the op frame. Without
    // it an abandoned sync XHR kept its thread, runtime and socket alive for
    // the walk's own (multi-hop) timeouts.
    let (cancel_tx, cancel_rx) = tokio::sync::oneshot::channel::<()>();
    let walk_budget = std::time::Duration::from_millis(timeout_ms.saturating_add(1_000));
    std::thread::Builder::new()
        .name("sync-xhr".to_string())
        .spawn(move || {
            let result = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => {
                    let res = rt.block_on(async {
                        tokio::select! {
                            r = run_sync_walk_with_intercept(&mut deps) => r,
                            _ = cancel_rx => Err(deno_error::JsErrorBox::generic(
                                "sync XHR abandoned by the page thread",
                            )),
                            _ = tokio::time::sleep(walk_budget) => Err(deno_error::JsErrorBox::generic(
                                "sync XHR walk timed out",
                            )),
                        }
                    });
                    rt.shutdown_background();
                    res
                }
                Err(e) => Err(deno_error::JsErrorBox::generic(format!(
                    "sync XHR transport runtime: {}",
                    e
                ))),
            };
            let failures = deps.failures;
            let _ = tx.send((result, failures));
        })
        .map_err(|e| deno_error::JsErrorBox::generic(format!("sync XHR worker: {}", e)))?;
    let _cancel_on_return = cancel_tx;

    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(timeout_ms);
    let (result, failures) = loop {
        if watchdog_fired
            .as_ref()
            .is_some_and(|flag| flag.load(std::sync::atomic::Ordering::SeqCst))
            || isolate
                .as_ref()
                .is_some_and(|handle| handle.is_execution_terminating())
        {
            let recorded = record_failed_fetch(
                state,
                &FetchFailure {
                    url: abandon_url.clone(),
                    method: abandon_method.clone(),
                    reason: "synchronous XHR abandoned: script execution was terminated \
                             — the worker's late result is not logged"
                        .to_string(),
                    kind: diting_net::NetFailure::Other,
                    final_url: abandon_url,
                    redirects: Vec::new(),
                    started: abandon_started,
                },
            );
            super::fetch_stream::tag_row_worker_wid(state, &recorded, worker_wid.as_deref());
            if let Some(pre) = &intercept_row_id {
                rekey_js_network_row(state, &recorded, pre);
            }
            return Err(deno_error::JsErrorBox::generic(
                "Synchronous XMLHttpRequest aborted: script execution was terminated",
            ));
        }
        let now = std::time::Instant::now();
        if now >= deadline {
            // #84: the walk may still be running on the worker — its own
            // failure replay will never be read (the channel's receiver
            // is gone). Record the abandonment as the request's terminal
            // state so /network keeps a row for it.
            let recorded = record_failed_fetch(
                state,
                &FetchFailure {
                    url: abandon_url.clone(),
                    method: abandon_method.clone(),
                    reason: format!(
                        "synchronous XHR driver timed out after {timeout_ms}ms — \
                         the worker's late result is not logged"
                    ),
                    kind: diting_net::NetFailure::Other,
                    final_url: abandon_url,
                    redirects: Vec::new(),
                    started: abandon_started,
                },
            );
            super::fetch_stream::tag_row_worker_wid(state, &recorded, worker_wid.as_deref());
            if let Some(pre) = &intercept_row_id {
                rekey_js_network_row(state, &recorded, pre);
            }
            return Err(deno_error::JsErrorBox::generic(
                "Synchronous XMLHttpRequest timed out or its worker died",
            ));
        }
        let slice =
            std::time::Duration::from_millis(100).min(deadline.saturating_duration_since(now));
        match rx.recv_timeout(slice) {
            Ok(pair) => break pair,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                let recorded = record_failed_fetch(
                    state,
                    &FetchFailure {
                        url: abandon_url.clone(),
                        method: abandon_method.clone(),
                        reason: "synchronous XHR worker died before replying — \
                                 the worker's late result is not logged"
                            .to_string(),
                        kind: diting_net::NetFailure::Other,
                        final_url: abandon_url,
                        redirects: Vec::new(),
                        started: abandon_started,
                    },
                );
                super::fetch_stream::tag_row_worker_wid(state, &recorded, worker_wid.as_deref());
                if let Some(pre) = &intercept_row_id {
                    rekey_js_network_row(state, &recorded, pre);
                }
                return Err(deno_error::JsErrorBox::generic(
                    "Synchronous XMLHttpRequest timed out or its worker died",
                ));
            }
        }
    };
    for f in &failures {
        let recorded = record_failed_fetch(state, f);
        super::fetch_stream::tag_row_worker_wid(state, &recorded, worker_wid.as_deref());
        if let Some(pre) = &intercept_row_id {
            rekey_js_network_row(state, &recorded, pre);
        }
    }
    let outcome = result?;
    if let Some(ev) = outcome.network.as_ref() {
        let recorded = record_fetch_network_event(state, ev);
        super::fetch_stream::tag_row_worker_wid(state, &recorded, worker_wid.as_deref());
        if let Some(pre) = &intercept_row_id {
            rekey_js_network_row(state, &recorded, pre);
        }
    }
    Ok(outcome.json)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fetch_settlements_ack_drops_normally_and_preserves_unacked_for_watchdog() {
        let mut table = FetchSettlements::default();
        table.push("fk1".to_string(), "a".repeat(1024));
        table.push("fk2".to_string(), "b".repeat(2048));
        assert_eq!(table.total_bytes, 3072);
        assert_eq!(table.deque.len(), 2);

        // Normal JS settlement acks fk1 without returning payload; fk2 stays for watchdog recovery.
        assert!(table.ack("fk1"));
        assert!(!table.ack("fk1"));
        assert_eq!(table.total_bytes, 2048);
        assert_eq!(table.deque.len(), 1);

        // Watchdog recovery takes fk2 intact and shrinks empty deque.
        let recovered = table.take("fk2").expect("fk2 must survive fk1 ack");
        assert_eq!(recovered.len(), 2048);
        assert_eq!(table.total_bytes, 0);
        assert!(table.deque.is_empty());
        assert_eq!(table.deque.capacity(), 0);
    }

    #[test]
    fn fetch_settlements_clear_and_shrink_releases_capacity() {
        let mut table = FetchSettlements::default();
        for i in 0..16 {
            table.push(format!("fk{i}"), "x".repeat(4096));
        }
        assert!(table.total_bytes > 0);
        assert!(table.deque.capacity() >= 16);

        table.clear_and_shrink();
        assert_eq!(table.total_bytes, 0);
        assert!(table.deque.is_empty());
        assert_eq!(table.deque.capacity(), 0);
    }

    #[test]
    fn record_fetch_network_event_stores_binary_raw_and_enforces_non_cdp_cap() {
        let mut op_state = OpState::default();
        let shared = Rc::new(RefCell::new(super::super::state::JsState::new()));
        op_state.put(shared.clone());

        let raw_bin = vec![0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];
        let b64 = BASE64.encode(&raw_bin);
        let ev = FetchNetworkEvent {
            url: "https://example.test/icon.png".to_string(),
            method: "GET".to_string(),
            status: 200,
            response_headers: HashMap::new(),
            request_headers: HashMap::new(),
            body_size: raw_bin.len(),
            stored_text: None,
            resp_body_base64: b64.clone(),
            final_url: "https://example.test/icon.png".to_string(),
            redirects: Vec::new(),
            started: 0.0,
            post_data: None,
        };
        let rid = record_fetch_network_event(&op_state, &ev);
        {
            let gs = shared.borrow();
            let stored = gs.network_response_bodies.get(&rid).expect("binary stored");
            assert_eq!(
                stored.len(),
                raw_bin.len(),
                "must store raw bytes, not inflated base64"
            );
            let wire = stored.to_stored();
            assert!(wire.base64_encoded);
            assert_eq!(wire.body, b64);
        }

        // Non-CDP mode skips large static script subresources (> 64 KiB).
        let big_script = "a".repeat(NON_CDP_SUBRESOURCE_BODY_CAP + 1024);
        let mut script_req_hdrs = HashMap::new();
        script_req_hdrs.insert("sec-fetch-dest".to_string(), "script".to_string());
        let script_ev = FetchNetworkEvent {
            url: "https://example.test/chunk.js".to_string(),
            method: "GET".to_string(),
            status: 200,
            response_headers: HashMap::new(),
            request_headers: script_req_hdrs,
            body_size: big_script.len(),
            stored_text: Some(big_script),
            resp_body_base64: String::new(),
            final_url: "https://example.test/chunk.js".to_string(),
            redirects: Vec::new(),
            started: 0.0,
            post_data: None,
        };
        let script_rid = record_fetch_network_event(&op_state, &script_ev);
        assert!(
            !shared
                .borrow()
                .network_response_bodies
                .contains_key(&script_rid),
            "large JS script subresource must not bloat non-CDP response buffer"
        );
    }

    #[allow(clippy::await_holding_lock)]
    #[tokio::test(flavor = "current_thread")]
    async fn normal_js_fetch_drains_fetch_settlements_immediately_without_leaking() {
        let _env_guard = crate::PRIVATE_NET_ENV_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        std::env::set_var("DITING_ALLOW_PRIVATE_NETWORK", "1");

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let body = "Z".repeat(32 * 1024);
        let body_cl = body.clone();
        std::thread::spawn(move || {
            use std::io::{Read, Write};
            for _ in 0..3 {
                let Ok((mut stream, _)) = listener.accept() else {
                    return;
                };
                let payload = body_cl.clone();
                std::thread::spawn(move || {
                    let mut buf = [0u8; 4096];
                    let _ = stream.read(&mut buf);
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: text/plain\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                        payload.len(),
                        payload
                    );
                    let _ = stream.write_all(resp.as_bytes());
                    let _ = stream.flush();
                });
            }
        });

        let mut rt = crate::runtime::JsRuntime::new();
        rt.set_dom(diting_dom::parse_html("<html><body></body></html>"));
        rt.set_url(&format!("http://127.0.0.1:{port}/page"));
        let res = rt
            .call_function_on_remote(
                r#"async () => {
                    const rs = await Promise.all([fetch('/a'), fetch('/b'), fetch('/c')]);
                    let total = 0;
                    for (const r of rs) {
                        total += (await r.text()).length;
                    }
                    return total;
                }"#,
                None,
                &[],
                true,
                true,
            )
            .await
            .expect("fetch promise settled");

        assert_eq!(res.value, Some(serde_json::json!(body.len() * 3)));
        assert_eq!(
            rt.fetch_settlements_stats(),
            (0, 0),
            "normal settled fetches must drain FetchSettlements to 0 bytes immediately"
        );
    }
}
