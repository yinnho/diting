//! CDP `Fetch` request-stage interception helpers shared across async `fetch()`,
//! async XHR, synchronous XHR, and multi-hop redirect walks.
//!
//! Split out of `fetch_ops.rs` / `fetch_walk.rs` to stay well under the
//! 1,500-line god-file cap while keeping Chromium's per-hop interception,
//! redirect-replay header diffing, and unsafe-port ordering in one place.

use std::collections::HashMap;

use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use tokio::sync::mpsc::UnboundedSender;

use super::cors::request_origin;
use super::fetch_gate::{gate_failure, validate_fetch_url};
use super::fetch_walk::{FetchFailure, FetchNetworkEvent, FetchWalkOutcome};
use super::state::{InterceptResolution, InterceptedRequest, INTERCEPT_RESOLUTION_TIMEOUT_MS};

pub(crate) fn is_upload_header(lower: &str) -> bool {
    matches!(
        lower,
        "content-type"
            | "content-length"
            | "content-encoding"
            | "content-language"
            | "content-location"
    )
}

pub(crate) fn is_credential_header(lower: &str) -> bool {
    matches!(lower, "authorization" | "proxy-authorization" | "cookie")
}

/// True when `url` is `http://` or `https://` and fails `validate_fetch_url`
/// solely because of a restricted port (`net::ERR_UNSAFE_PORT`). Chromium
/// pauses such requests in `Fetch.requestPaused` before rejecting them.
pub(crate) fn is_unsafe_port_only_error(url: &url::Url, err: &str) -> bool {
    matches!(url.scheme(), "http" | "https") && err == "net::ERR_UNSAFE_PORT"
}

/// Tracks upload-header replay state across redirect hops so `Fetch.continueRequest`
/// matches Chromium's `FollowDeferredRedirect` vs restarted-URL semantics:
/// - Supplying `url` (even unchanged) restarts header application.
/// - Replaying an unchanged upload header from a downgraded POST strips it;
///   supplying a new value or re-supplying after a hop that dropped it keeps it.
/// - Replayed POST `Origin` is stripped on same-origin GET redirects unless
///   the request was restarted via `url`.
#[derive(Default)]
pub(crate) struct RedirectInterceptState {
    pub(crate) prev_upload_headers: HashMap<String, String>,
    pub(crate) downgraded_from_body_method: bool,
}

impl RedirectInterceptState {
    pub(crate) fn record_hop_headers(&mut self, headers: &HashMap<String, String>) {
        self.prev_upload_headers.clear();
        for (k, v) in headers {
            let lower = k.to_ascii_lowercase();
            if is_upload_header(&lower) && lower != "content-length" {
                self.prev_upload_headers.insert(lower, v.clone());
            }
        }
    }
}

/// Byte-safe check for internal `__diting_*` header keys (avoids UTF-8
/// char-boundary slicing panics on untrusted multi-byte header names).
pub(crate) fn is_internal_diting_header(k: &str) -> bool {
    k.as_bytes()
        .get(..9)
        .is_some_and(|p| p.eq_ignore_ascii_case(b"__diting_"))
}

/// Build the request headers visible to `Fetch.requestPaused` for a hop.
pub(crate) fn build_paused_headers(
    custom_headers: &HashMap<String, String>,
    url: &str,
    method: &str,
    page_origin: &str,
    tainted_origin: bool,
) -> HashMap<String, String> {
    let mut view = HashMap::with_capacity(custom_headers.len() + 1);
    for (k, v) in custom_headers {
        if is_internal_diting_header(k) && !k.eq_ignore_ascii_case("__diting_worker_wid") {
            continue;
        }
        view.insert(k.clone(), v.clone());
    }
    let has_origin = view.keys().any(|k| k.eq_ignore_ascii_case("origin"));
    let is_cross = request_origin(url)
        .map(|o| !page_origin.is_empty() && o != page_origin)
        .unwrap_or(false);
    let method_needs_origin =
        !method.eq_ignore_ascii_case("GET") && !method.eq_ignore_ascii_case("HEAD");
    if !has_origin && !page_origin.is_empty() && (method_needs_origin || is_cross) {
        let eff = if tainted_origin { "null" } else { page_origin };
        view.insert("Origin".to_string(), eff.to_string());
    }
    view
}

/// Pause a single request hop on `tx` and await the client's `InterceptResolution`.
pub(crate) async fn pause_request_hop(
    tx: &UnboundedSender<InterceptedRequest>,
    url: &str,
    method: &str,
    headers: HashMap<String, String>,
    body: Option<Vec<u8>>,
    resource_type: &str,
    row_id: &str,
) -> Option<InterceptResolution> {
    let (resolve_tx, resolve_rx) = tokio::sync::oneshot::channel();
    let intercepted = InterceptedRequest {
        url: url.to_string(),
        method: method.to_string(),
        headers,
        post_data: body,
        resource_type: resource_type.to_string(),
        request_id: row_id.to_string(),
        initial_url: None,
        redirect_hops: Vec::new(),
        response_status: None,
        response_headers: None,
        response_body: None,
        resolver: resolve_tx,
    };
    if tx.send(intercepted).is_err() {
        return None;
    }
    let timeout_ms = INTERCEPT_RESOLUTION_TIMEOUT_MS.load(std::sync::atomic::Ordering::Relaxed);
    match tokio::time::timeout(std::time::Duration::from_millis(timeout_ms), resolve_rx).await {
        Ok(Ok(res)) => Some(res),
        _ => None,
    }
}

/// Outcome of pausing a redirect hop inside `fetch_url_walk`.
pub(crate) enum RedirectPauseAction {
    Continue,
    Fulfill {
        status: u16,
        headers: HashMap<String, String>,
        body: Vec<u8>,
    },
    Fail {
        url: String,
        reason: String,
    },
}

/// Pause a redirect follow-up hop and apply Chromium's `Fetch.continueRequest`
/// header/URL/method/body semantics in place.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn apply_redirect_hop_interception(
    tx: &UnboundedSender<InterceptedRequest>,
    row_id: &str,
    resource_type: &str,
    page_origin: &str,
    tainted_origin: bool,
    current_url: &mut String,
    current_method: &mut diting_net::wire::Method,
    current_body: &mut Vec<u8>,
    custom_headers: &mut HashMap<String, String>,
    strip_body_headers: &mut bool,
    strip_credentials: &mut bool,
    tracker: &mut RedirectInterceptState,
    hop_replaced: &mut bool,
) -> RedirectPauseAction {
    let view_headers = build_paused_headers(
        custom_headers,
        current_url,
        current_method.as_str(),
        page_origin,
        tainted_origin,
    );
    let post_data = if current_body.is_empty() {
        None
    } else {
        Some(current_body.clone())
    };
    let Some(res) = pause_request_hop(
        tx,
        current_url,
        current_method.as_str(),
        view_headers,
        post_data,
        resource_type,
        row_id,
    )
    .await
    else {
        tracker.record_hop_headers(custom_headers);
        return RedirectPauseAction::Continue;
    };
    match res {
        InterceptResolution::Fulfill {
            status,
            headers,
            body,
        } => RedirectPauseAction::Fulfill {
            status,
            headers,
            body,
        },
        InterceptResolution::Fail { reason } => RedirectPauseAction::Fail {
            url: current_url.clone(),
            reason,
        },
        InterceptResolution::Auth { .. } => {
            tracker.record_hop_headers(custom_headers);
            RedirectPauseAction::Continue
        }
        InterceptResolution::Continue {
            url: new_url,
            method: new_method,
            headers: new_headers,
            body: new_body,
        } => {
            let restarted = new_url.is_some();
            if let Some(u) = new_url {
                let block_err = match url::Url::parse(&u) {
                    Ok(parsed) => validate_fetch_url(&parsed)
                        .err()
                        .map(|r| format!("Intercept rewrite to forbidden URL blocked: {r}")),
                    Err(_) => Some("Intercept rewrite to unparseable URL blocked".to_string()),
                };
                if let Some(reason) = block_err {
                    return RedirectPauseAction::Fail { url: u, reason };
                }
                *current_url = u;
            }
            if let Some(m) = new_method {
                if let Ok(parsed_m) = m.parse::<diting_net::wire::Method>() {
                    *current_method = parsed_m;
                }
            }
            if let Some(b) = new_body {
                *current_body = b;
            }
            if restarted {
                *strip_body_headers = false;
                *strip_credentials = false;
                tracker.downgraded_from_body_method = false;
                if let Some(h) = new_headers {
                    *hop_replaced = true;
                    let mut cleaned = HashMap::with_capacity(h.len());
                    for (k, v) in h {
                        if k.eq_ignore_ascii_case("content-length") && current_body.is_empty() {
                            continue;
                        }
                        cleaned.insert(k, v);
                    }
                    *custom_headers = cleaned;
                }
                tracker.record_hop_headers(custom_headers);
            } else if let Some(h) = new_headers {
                *hop_replaced = true;
                let is_cross = request_origin(current_url)
                    .map(|o| !page_origin.is_empty() && o != page_origin)
                    .unwrap_or(false);
                let mut next_custom = HashMap::with_capacity(h.len());
                let mut next_prev_uploads = HashMap::new();
                for (k, v) in h {
                    let lower = k.to_ascii_lowercase();
                    if lower == "content-length" && current_body.is_empty() {
                        continue;
                    }
                    if tracker.downgraded_from_body_method && current_body.is_empty() {
                        if lower == "origin" && !is_cross {
                            continue;
                        }
                        if is_upload_header(&lower) && lower != "content-length" {
                            if tracker.prev_upload_headers.get(&lower) == Some(&v) {
                                // Replayed unchanged upload header from prior downgraded hop:
                                // strip on wire, keep remembered so chained replays also strip.
                                next_prev_uploads.insert(lower, v);
                                continue;
                            }
                            next_prev_uploads.insert(lower, v.clone());
                        }
                    } else if is_upload_header(&lower) && lower != "content-length" {
                        next_prev_uploads.insert(lower, v.clone());
                    }
                    next_custom.insert(k, v);
                }
                *custom_headers = next_custom;
                *strip_body_headers = false;
                *strip_credentials = false;
                tracker.prev_upload_headers = next_prev_uploads;
            } else {
                // No headers override on this hop: update remembered upload headers from
                // the post-strip set (so dropping on an intermediate hop lets a subsequent
                // hop re-introduce the header as fresh).
                tracker.record_hop_headers(custom_headers);
            }
            RedirectPauseAction::Continue
        }
    }
}

/// Remove stripped headers from `custom_headers` in place after a redirect.
pub(crate) fn prune_redirect_headers(
    custom_headers: &mut HashMap<String, String>,
    strip_body_headers: bool,
    strip_credentials: bool,
) {
    custom_headers.retain(|k, _| {
        let lower = k.to_ascii_lowercase();
        if strip_credentials && is_credential_header(&lower) {
            return false;
        }
        if strip_body_headers && is_upload_header(&lower) {
            return false;
        }
        true
    });
}

/// Outcome of initial (hop 0) CDP Fetch request-stage interception.
pub(crate) enum InitialInterceptOutcome {
    Proceed {
        headers_replaced: bool,
        intercept_response: bool,
    },
    Fulfill {
        status: u16,
        headers: HashMap<String, String>,
        body: Vec<u8>,
        request_headers: HashMap<String, String>,
    },
    Fail {
        url: String,
        reason: String,
        kind: diting_net::NetFailure,
    },
}

/// Pause hop 0 on `tx`, apply any `Continue` overrides, and run
/// `validate_fetch_url` on the resulting URL (catching both rewritten
/// forbidden URLs and deferred `UnsafePort` rejections).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn pause_initial_hop(
    tx: &UnboundedSender<InterceptedRequest>,
    row_id: &str,
    resource_type: &str,
    page_origin: &str,
    url: &mut String,
    method: &mut String,
    custom_headers: &mut HashMap<String, String>,
    body_bytes: &mut Vec<u8>,
) -> InitialInterceptOutcome {
    let view_headers = build_paused_headers(custom_headers, url, method, page_origin, false);
    let post_data = Some(body_bytes.clone());
    let resolution = pause_request_hop(
        tx,
        url,
        method,
        view_headers.clone(),
        post_data,
        resource_type,
        row_id,
    )
    .await;
    let mut was_rewritten = false;
    let mut headers_replaced = false;
    let mut intercept_response = false;
    match resolution {
        Some(InterceptResolution::Fulfill {
            status,
            headers,
            body,
        }) => {
            return InitialInterceptOutcome::Fulfill {
                status,
                headers,
                body,
                request_headers: view_headers,
            };
        }
        Some(InterceptResolution::Fail { reason }) => {
            let kind = match reason.as_str() {
                "BlockedByClient" => diting_net::NetFailure::BlockedByClient,
                "Aborted" => diting_net::NetFailure::Aborted,
                "InternetDisconnected" => diting_net::NetFailure::InternetDisconnected,
                "ConnectionRefused" => diting_net::NetFailure::ConnectionRefused,
                "ConnectionReset" => diting_net::NetFailure::ConnectionReset,
                "NameNotResolved" => diting_net::NetFailure::NameNotResolved,
                "TimedOut" => diting_net::NetFailure::TimedOut,
                _ => diting_net::NetFailure::Other,
            };
            return InitialInterceptOutcome::Fail {
                url: url.clone(),
                reason: format!("request blocked by client, reason: {reason}"),
                kind,
            };
        }
        Some(InterceptResolution::Continue {
            url: new_url,
            method: new_method,
            headers: new_headers,
            body: new_body,
        }) => {
            if let Some(u) = new_url {
                was_rewritten = true;
                *url = u;
            }
            if let Some(m) = new_method {
                *method = m;
            }
            if let Some(b) = new_body {
                *body_bytes = b;
            }
            if let Some(mut h) = new_headers {
                intercept_response = h.remove("__diting_intercept_response").is_some();
                let unspecified = h.remove("__diting_headers_unspecified").is_some();
                if !unspecified {
                    *custom_headers = h;
                    headers_replaced = true;
                }
            }
        }
        Some(InterceptResolution::Auth { .. }) | None => {}
    }
    match url::Url::parse(url) {
        Ok(parsed) => {
            if let Err(reason) = validate_fetch_url(&parsed) {
                let kind = gate_failure(&parsed);
                let msg = if was_rewritten {
                    format!("Intercept rewrite to forbidden URL blocked: {reason}")
                } else {
                    reason
                };
                return InitialInterceptOutcome::Fail {
                    url: url.clone(),
                    reason: msg,
                    kind,
                };
            }
        }
        Err(_) => {
            return InitialInterceptOutcome::Fail {
                url: url.clone(),
                reason: "Intercept rewrite to unparseable URL blocked".to_string(),
                kind: diting_net::NetFailure::Other,
            };
        }
    }
    InitialInterceptOutcome::Proceed {
        headers_replaced,
        intercept_response,
    }
}

/// Run the initial hop-0 CDP Fetch pause (if armed) followed by `fetch_url_walk`
/// on the sync-XHR worker thread.
pub(crate) async fn run_sync_walk_with_intercept(
    deps: &mut super::fetch_walk::FetchWalkDeps,
) -> Result<FetchWalkOutcome, deno_error::JsErrorBox> {
    if let Some(tx) = deps.intercept_tx.clone() {
        let row_id = deps.intercept_row_id.clone().unwrap_or_default();
        let origin_s = deps.page_origin.clone();
        match pause_initial_hop(
            &tx,
            &row_id,
            "XHR",
            &origin_s,
            &mut deps.url,
            &mut deps.method,
            &mut deps.custom_headers,
            &mut deps.body_bytes,
        )
        .await
        {
            InitialInterceptOutcome::Proceed {
                headers_replaced,
                intercept_response: _,
            } => {
                deps.hop_headers_replaced = headers_replaced;
            }
            InitialInterceptOutcome::Fulfill {
                status,
                headers,
                body,
                request_headers,
            } => {
                let b64 = BASE64.encode(&body);
                let json = serde_json::json!({
                    "status": status, "bodyBase64": b64,
                    "url": deps.url, "headers": headers,
                })
                .to_string();
                let pd = (!deps.body_bytes.is_empty())
                    .then(|| String::from_utf8_lossy(&deps.body_bytes).into_owned());
                return Ok(FetchWalkOutcome {
                    json,
                    network: Some(FetchNetworkEvent {
                        url: deps.url.clone(),
                        method: deps.method.clone(),
                        status,
                        response_headers: headers,
                        request_headers,
                        body_size: body.len(),
                        stored_text: None,
                        resp_body_base64: b64,
                        final_url: deps.url.clone(),
                        redirects: Vec::new(),
                        started: deps.started_unix,
                        post_data: pd,
                    }),
                });
            }
            InitialInterceptOutcome::Fail {
                url: f_url,
                reason,
                kind,
            } => {
                deps.failures.push(FetchFailure {
                    url: f_url.clone(),
                    method: deps.method.clone(),
                    reason: reason.clone(),
                    kind,
                    final_url: f_url.clone(),
                    redirects: Vec::new(),
                    started: deps.started_unix,
                });
                return Ok(FetchWalkOutcome {
                    json: serde_json::json!({
                        "status": 0, "body": "", "url": f_url,
                        "headers": {}, "blocked": true, "error": reason,
                    })
                    .to_string(),
                    network: None,
                });
            }
        }
    }
    deps.custom_headers
        .retain(|k, _| !is_internal_diting_header(k));
    super::fetch_walk::fetch_url_walk(deps).await
}

/// Convert a redirect-hop `Fulfill`/`Fail` action into a terminal `FetchWalkOutcome`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn finish_redirect_pause_action(
    action: RedirectPauseAction,
    orig_url: &str,
    current_url: String,
    current_method: &str,
    final_hop_headers: HashMap<String, String>,
    redirect_hops: Vec<diting_net::RedirectHop>,
    redirect_chain: Vec<String>,
    started_unix: f64,
    initial_post_data: Option<String>,
    failures: &mut Vec<FetchFailure>,
) -> Option<FetchWalkOutcome> {
    match action {
        RedirectPauseAction::Continue => None,
        RedirectPauseAction::Fulfill {
            status,
            headers,
            body,
        } => {
            let b64 = BASE64.encode(&body);
            let json = serde_json::json!({
                "status": status,
                "bodyBase64": b64,
                "url": current_url,
                "headers": headers,
            })
            .to_string();
            Some(FetchWalkOutcome {
                json,
                network: Some(FetchNetworkEvent {
                    url: orig_url.to_string(),
                    method: current_method.to_string(),
                    status,
                    response_headers: headers,
                    request_headers: final_hop_headers,
                    body_size: body.len(),
                    stored_text: None,
                    resp_body_base64: b64,
                    final_url: current_url,
                    redirects: redirect_hops,
                    started: started_unix,
                    post_data: initial_post_data,
                }),
            })
        }
        RedirectPauseAction::Fail { url: f_url, reason } => {
            let kind = match reason.as_str() {
                "BlockedByClient" => diting_net::NetFailure::BlockedByClient,
                "Aborted" => diting_net::NetFailure::Aborted,
                "InternetDisconnected" => diting_net::NetFailure::InternetDisconnected,
                "ConnectionRefused" => diting_net::NetFailure::ConnectionRefused,
                "ConnectionReset" => diting_net::NetFailure::ConnectionReset,
                "NameNotResolved" => diting_net::NetFailure::NameNotResolved,
                "TimedOut" => diting_net::NetFailure::TimedOut,
                _ => diting_net::NetFailure::Other,
            };
            let formatted = if reason.contains("reason: ") {
                reason
            } else {
                format!("request blocked by client, reason: {reason}")
            };
            failures.push(FetchFailure {
                url: orig_url.to_string(),
                method: current_method.to_string(),
                reason: formatted.clone(),
                kind,
                final_url: f_url.clone(),
                redirects: redirect_hops,
                started: started_unix,
            });
            Some(FetchWalkOutcome {
                json: serde_json::json!({
                    "status": 0, "body": "", "url": f_url, "headers": {},
                    "blocked": true, "error": formatted, "redirect_chain": redirect_chain,
                })
                .to_string(),
                network: None,
            })
        }
    }
}

/// Filter `custom_headers` for a hop after redirect credential/upload stripping.
pub(crate) fn filter_hop_custom_headers(
    custom_headers: &HashMap<String, String>,
    strip_credentials: bool,
    strip_body_headers: bool,
) -> HashMap<String, String> {
    custom_headers
        .iter()
        .filter(|(k, _)| {
            let lower = k.to_ascii_lowercase();
            !(strip_credentials && is_credential_header(&lower))
                && !(strip_body_headers && is_upload_header(&lower))
        })
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

/// Merge page-level `extra_headers` and `Cache-Control: no-cache` when the
/// current hop was NOT explicitly header-replaced by `Fetch.continueRequest`.
pub(crate) async fn apply_page_hop_defaults(
    hop_headers: &mut HashMap<String, String>,
    http_client: Option<&std::sync::Arc<diting_net::HttpClient>>,
    hop_headers_replaced: bool,
    cache_disabled: bool,
) {
    if !hop_headers_replaced {
        if let Some(hc) = http_client {
            for (k, v) in hc.extra_headers.read().await.iter() {
                if !hop_headers.keys().any(|ek| ek.eq_ignore_ascii_case(k)) {
                    hop_headers.insert(k.clone(), v.clone());
                }
            }
        }
        if cache_disabled
            && !hop_headers
                .keys()
                .any(|ek| ek.eq_ignore_ascii_case("cache-control"))
        {
            hop_headers.insert("Cache-Control".to_string(), "no-cache".to_string());
        }
    }
}

/// Convenience wrapper for redirect-hop interception inside `fetch_url_walk`.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn maybe_intercept_redirect_hop(
    deps: &mut super::fetch_walk::FetchWalkDeps,
    orig_url: &str,
    page_origin: &str,
    tainted_origin: bool,
    current_url: &mut String,
    current_method: &mut diting_net::wire::Method,
    current_body: &mut Vec<u8>,
    custom_headers: &mut HashMap<String, String>,
    strip_body_headers: &mut bool,
    strip_credentials: &mut bool,
    tracker: &mut RedirectInterceptState,
    final_hop_headers: &HashMap<String, String>,
    redirect_hops: &[diting_net::RedirectHop],
    redirect_chain: &[String],
    initial_post_data: &Option<String>,
) -> Option<FetchWalkOutcome> {
    if deps.hop_headers_replaced {
        *custom_headers = deps.base_custom_headers.clone();
        prune_redirect_headers(custom_headers, *strip_body_headers, *strip_credentials);
        deps.hop_headers_replaced = false;
    }
    let tx = deps.intercept_tx.as_ref()?;
    let row_id = deps.intercept_row_id.as_deref().unwrap_or("");
    let mut hop_replaced = false;
    let action = apply_redirect_hop_interception(
        tx,
        row_id,
        &deps.intercept_resource_type,
        page_origin,
        tainted_origin,
        current_url,
        current_method,
        current_body,
        custom_headers,
        strip_body_headers,
        strip_credentials,
        tracker,
        &mut hop_replaced,
    )
    .await;
    deps.hop_headers_replaced = hop_replaced;
    finish_redirect_pause_action(
        action,
        orig_url,
        current_url.clone(),
        current_method.as_str(),
        final_hop_headers.clone(),
        redirect_hops.to_vec(),
        redirect_chain.to_vec(),
        deps.started_unix,
        initial_post_data.clone(),
        &mut deps.failures,
    )
}

/// Prepend a service-worker redirect hop (if present) onto the network event's
/// initial URL, method, and redirect list.
pub(crate) fn apply_sw_initial_hop(
    sw_initial_hop: Option<&(String, u16, String, String)>,
    url: &str,
    method: &str,
    redirect_hops: &[diting_net::RedirectHop],
) -> (String, String, Vec<diting_net::RedirectHop>) {
    if let Some((sw_url, sw_status, sw_loc, sw_method)) = sw_initial_hop {
        let mut hops = Vec::with_capacity(redirect_hops.len() + 1);
        hops.push(diting_net::RedirectHop {
            url: url.to_string(),
            status: *sw_status,
            headers: HashMap::from([("location".to_string(), sw_loc.clone())]),
            ..Default::default()
        });
        hops.extend(redirect_hops.iter().cloned());
        (sw_url.clone(), sw_method.clone(), hops)
    } else {
        (url.to_string(), method.to_string(), redirect_hops.to_vec())
    }
}

/// Execute CDP `Fetch.authRequired` (401 server challenge) and Response-stage
/// `Fetch.requestPaused` (`requestStage: "Response"`) after `fetch_url_walk`.
/// Returns `Some(json)` when `Fulfill` or `Fail` short-circuits the response.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_post_walk_intercept(
    state: &std::rc::Rc<std::cell::RefCell<diting_runtime::state::OpState>>,
    tx: &UnboundedSender<InterceptedRequest>,
    deps: &mut super::fetch_walk::FetchWalkDeps,
    outcome: &mut FetchWalkOutcome,
    fetch_rt: &str,
    settle_key: &str,
    intercept_row_id: Option<&str>,
    worker_wid: Option<&str>,
    started_unix: f64,
) -> Option<String> {
    let timeout_ms = INTERCEPT_RESOLUTION_TIMEOUT_MS.load(std::sync::atomic::Ordering::Relaxed);
    // 1. 401 HTTP Basic Auth challenge (`Fetch.authRequired`), up to 5 rounds.
    for _ in 0..5 {
        let Some(ev) = outcome.network.as_ref().filter(|e| e.status == 401) else {
            break;
        };
        let (resolve_tx, resolve_rx) = tokio::sync::oneshot::channel();
        let mut pause_hdrs = ev.request_headers.clone();
        if let Some(wid) = worker_wid {
            pause_hdrs.insert("__diting_worker_wid".to_string(), wid.to_string());
        }
        let req = InterceptedRequest {
            url: ev.final_url.clone(),
            method: ev.method.clone(),
            headers: pause_hdrs,
            post_data: None,
            resource_type: fetch_rt.to_string(),
            request_id: intercept_row_id.unwrap_or_default().to_string(),
            initial_url: Some(ev.url.clone()),
            redirect_hops: ev.redirects.clone(),
            response_status: Some(401),
            response_headers: Some(ev.response_headers.clone()),
            response_body: None,
            resolver: resolve_tx,
        };
        if tx.send(req).is_err() {
            break;
        }
        match tokio::time::timeout(std::time::Duration::from_millis(timeout_ms), resolve_rx).await {
            Ok(Ok(InterceptResolution::Auth {
                username: Some(user),
                password,
                cancel: false,
            })) => {
                let creds = format!("{user}:{}", password.unwrap_or_default());
                deps.custom_headers.insert(
                    "Authorization".to_string(),
                    format!("Basic {}", BASE64.encode(creds.as_bytes())),
                );
                deps.allow_stream = false;
                match super::fetch_walk::fetch_url_walk(deps).await {
                    Ok(retried) => *outcome = retried,
                    Err(_) => break,
                }
            }
            _ => break,
        }
    }
    // 2. Response-stage pause (`requestStage: "Response"`).
    if let Some(ev) = outcome.network.as_mut() {
        let raw_body = if !ev.resp_body_base64.is_empty() {
            BASE64.decode(&ev.resp_body_base64).unwrap_or_default()
        } else if let Some(t) = &ev.stored_text {
            t.as_bytes().to_vec()
        } else {
            Vec::new()
        };
        let (resolve_tx, resolve_rx) = tokio::sync::oneshot::channel();
        let mut pause_hdrs = ev.request_headers.clone();
        if let Some(wid) = worker_wid {
            pause_hdrs.insert("__diting_worker_wid".to_string(), wid.to_string());
        }
        let req = InterceptedRequest {
            url: ev.final_url.clone(),
            method: ev.method.clone(),
            headers: pause_hdrs,
            post_data: None,
            resource_type: fetch_rt.to_string(),
            request_id: intercept_row_id.unwrap_or_default().to_string(),
            initial_url: Some(ev.url.clone()),
            redirect_hops: ev.redirects.clone(),
            response_status: Some(ev.status),
            response_headers: Some(ev.response_headers.clone()),
            response_body: Some(raw_body),
            resolver: resolve_tx,
        };
        if tx.send(req).is_ok() {
            match tokio::time::timeout(std::time::Duration::from_millis(timeout_ms), resolve_rx)
                .await
            {
                Ok(Ok(InterceptResolution::Fulfill {
                    status,
                    headers: h,
                    body: b,
                })) => {
                    return Some(super::fetch_stream::finish_fulfilled_fetch(
                        state,
                        settle_key,
                        intercept_row_id,
                        worker_wid,
                        &deps.redirect_mode,
                        ev.final_url.clone(),
                        ev.method.clone(),
                        status,
                        h,
                        ev.request_headers.clone(),
                        b,
                        started_unix,
                        ev.post_data.clone(),
                    ));
                }
                Ok(Ok(InterceptResolution::Fail { reason })) => {
                    return Some(super::fetch_stream::finish_blocked_fetch(
                        state,
                        settle_key,
                        intercept_row_id,
                        fetch_rt == "Font",
                        worker_wid,
                        ev.final_url.clone(),
                        ev.method.clone(),
                        format!("request blocked by client, reason: {reason}"),
                        started_unix,
                    ));
                }
                Ok(Ok(InterceptResolution::Continue {
                    headers: Some(mut h),
                    body: new_body,
                    ..
                })) => {
                    if let Some(override_code) = h
                        .remove("__diting_override_status")
                        .and_then(|s| s.parse::<u16>().ok())
                    {
                        ev.status = override_code;
                    }
                    if !h.is_empty() {
                        let mut lower_h = HashMap::with_capacity(h.len());
                        for (k, v) in h {
                            lower_h.insert(k.to_ascii_lowercase(), v);
                        }
                        ev.response_headers = lower_h;
                    }
                    if let Some(b) = new_body {
                        ev.body_size = b.len();
                        ev.resp_body_base64 = BASE64.encode(&b);
                        ev.stored_text = diting_net::decode_devtools_body(
                            &b,
                            ev.response_headers.get("content-type").map(String::as_str),
                        );
                    }
                    if let Ok(mut jv) = serde_json::from_str::<serde_json::Value>(&outcome.json) {
                        if let Some(obj) = jv.as_object_mut() {
                            obj.insert("status".to_string(), serde_json::json!(ev.status));
                            obj.insert(
                                "headers".to_string(),
                                serde_json::json!(ev.response_headers),
                            );
                            obj.insert(
                                "bodyBase64".to_string(),
                                serde_json::json!(ev.resp_body_base64),
                            );
                            if let Some(t) = &ev.stored_text {
                                obj.insert("body".to_string(), serde_json::json!(t));
                            }
                        }
                        outcome.json = jv.to_string();
                    }
                }
                _ => {}
            }
        }
    }
    None
}

/// Forward a completed scripted fetch response to passive `CallbackRegistry`
/// observers (`page.on_response`).
pub(super) async fn notify_response_callbacks(
    cbs: &diting_net::CallbackRegistry,
    current_url: &str,
    method: &str,
    status: u16,
    resp_headers: &std::collections::HashMap<String, String>,
    event_request_headers: &std::collections::HashMap<String, String>,
    resp_bytes: &[u8],
) {
    if !cbs.has_response_callbacks().await {
        return;
    }
    let resp_url =
        url::Url::parse(current_url).unwrap_or_else(|_| url::Url::parse("about:blank").unwrap());
    let info = diting_net::RequestInfo {
        url: resp_url.clone(),
        method: method.to_string(),
        headers: resp_headers.clone(),
        resource_type: diting_net::ResourceType::Fetch,
    };
    let net_resp = diting_net::Response {
        url: resp_url,
        status,
        headers: resp_headers.clone(),
        body: resp_bytes.to_vec(),
        redirected_from: Vec::new(),
        redirect_hops: Vec::new(),
        request_headers: event_request_headers.clone(),
        from_cache: false,
        via_proxy: false,
    };
    cbs.fire_response(&info, &net_resp).await;
}
