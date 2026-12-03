//! Shared HTTP fetch pipeline helpers used by both [`crate::HttpClient`] and
//! [`crate::StealthHttpClient`] so redirect handling, tracker blocking,
//! Set-Cookie absorption, route-following Accept-Language, hedged hop
//! accounting, and connect-error classification stay in one place.

use std::collections::HashMap;
use std::error::Error as _;
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};

use diting_wire::header::HeaderMap;
use diting_wire::{Method, StatusCode};
use tokio::sync::RwLock;
use url::Url;

use crate::client::{
    validate_url, wants_international_language, NetError, RedirectHop, ResourceType, Response,
    INTERNATIONAL_LANGUAGE,
};
use crate::cookies::{CookieJar, SendContext};

/// Short-circuit response when `block_trackers` is enabled and `url`'s host is
/// on the tracker blocklist (either neutered stub or empty status-0 drop).
pub(crate) fn maybe_block_tracker(
    block_trackers: bool,
    url: &Url,
    resource_type: ResourceType,
) -> Option<Response> {
    if !block_trackers {
        return None;
    }
    let host = url.host_str()?;
    if !crate::blocklist::is_blocked(host) {
        return None;
    }
    if crate::neuter::tracker_neuter_enabled() {
        tracing::debug!("Neutered tracker: {}", url);
        return Some(crate::neuter::neutered_tracker_response(url, resource_type));
    }
    tracing::debug!("Blocked tracker: {}", url);
    Some(Response {
        status: 0,
        url: url.clone(),
        headers: HashMap::new(),
        body: Vec::new(),
        redirected_from: Vec::new(),
        redirect_hops: Vec::new(),
        request_headers: HashMap::new(),
        from_cache: false,
    })
}

/// Route-following `Accept-Language`: proxied exits and geo-variant domains
/// speak [`INTERNATIONAL_LANGUAGE`] unless an explicit choice pinned the
/// language.
pub(crate) async fn effective_accept_language(
    url: &str,
    via_proxy: bool,
    lang_pinned: &AtomicBool,
    accept_language: &RwLock<String>,
) -> String {
    if wants_international_language(url, via_proxy) && !lang_pinned.load(Ordering::Relaxed) {
        INTERNATIONAL_LANGUAGE.to_string()
    } else {
        accept_language.read().await.clone()
    }
}

/// Lowercased outbound wire-header snapshot carried on [`Response::request_headers`].
pub(crate) fn snapshot_wire_headers(headers: &HeaderMap) -> HashMap<String, String> {
    headers
        .iter()
        .map(|(k, v)| {
            (
                k.as_str().to_lowercase(),
                v.to_str().unwrap_or("").to_string(),
            )
        })
        .collect()
}

/// Run a dual-leg hedged/failover hop, recording the winning leg's TTFB in the
/// route table and noting proxy connect failures on error.
pub(crate) async fn run_hedged_hop<F1, F2, MakeBackup>(
    url: &Url,
    hop_plan: crate::hedge::HopPlan,
    via_proxy: bool,
    primary_fut: F1,
    make_backup: MakeBackup,
) -> Result<diting_wire::Response, diting_wire::Error>
where
    F1: Future<Output = Result<diting_wire::Response, diting_wire::Error>>,
    F2: Future<Output = Result<diting_wire::Response, diting_wire::Error>>,
    MakeBackup: FnOnce() -> F2,
{
    let hedge_delay = match hop_plan {
        crate::hedge::HopPlan::Hedge { hedge_delay, .. } => Some(hedge_delay),
        _ => None,
    };
    match crate::hedge::race_or_failover(
        via_proxy,
        hedge_delay,
        primary_fut,
        make_backup,
        crate::hedge::is_failover_worthy,
    )
    .await
    {
        Ok(outcome) => {
            crate::hedge::record_hop_outcome(
                url.as_str(),
                hop_plan,
                outcome.via_proxy,
                outcome.ttfb_ms,
            );
            Ok(outcome.value)
        }
        Err(e) => {
            if via_proxy && (e.is_proxy_connect() || e.is_connect()) {
                if let Some(h) = url.host_str() {
                    diting_env::route_table::note_proxy_fail(h);
                }
            }
            Err(e)
        }
    }
}

/// Whether a connect-phase failure qualifies for a single 1-second retry.
pub(crate) fn should_retry_connect(
    err: &diting_wire::Error,
    connect_retried: bool,
    has_backup: bool,
    method: &Method,
) -> bool {
    (err.is_connect() || err.is_proxy_connect())
        && !connect_retried
        // A hedged/failover hop already tried the other leg.
        && !has_backup
        && matches!(*method, Method::GET | Method::HEAD)
}

/// Format a transport error, naming an unreachable configured upstream proxy
/// instead of blaming the target URL (obscura#491).
pub(crate) fn transport_error(
    err: &diting_wire::Error,
    kind: crate::NetFailure,
    current_url: &Url,
    proxy_url: Option<&str>,
    include_source: bool,
) -> NetError {
    let unreachable = err.is_connect() || err.is_proxy_connect();
    match (proxy_url, unreachable) {
        (Some(proxy), true) => NetError::Transport {
            kind,
            message: format!(
                "upstream proxy {} unreachable while fetching {}: {} — unset DITING_PROXY to connect directly",
                proxy, current_url, err
            ),
        },
        _ if include_source => NetError::Transport {
            kind,
            message: format!("{}: {} (source: {:?})", current_url, err, err.source()),
        },
        _ => NetError::Transport {
            kind,
            message: format!("{}: {}", current_url, err),
        },
    }
}

/// Persist all `Set-Cookie` response headers into `jar` when credentials are
/// included for this fetch.
pub(crate) fn absorb_set_cookies(
    jar: &CookieJar,
    headers: &HeaderMap,
    current_url: &Url,
    cookie_ctx: &SendContext,
    include_cookies: bool,
) {
    if !include_cookies {
        return;
    }
    for val in headers.get_all(diting_wire::header::SET_COOKIE) {
        if let Ok(s) = val.to_str() {
            jar.set_cookie_in_context(s, current_url, cookie_ctx, "http");
        }
    }
}

/// Resolved next hop for a 3xx response with a valid `Location` header.
pub(crate) struct RedirectDecision {
    pub next_url: Url,
    pub downgrade_to_get: bool,
}

/// Validate and record a 3xx redirect hop (SSRF check, `file://` scheme block,
/// and 301/302/303 method downgrade). Returns `Ok(None)` when `status` is not a
/// redirect or has no `Location` header.
pub(crate) fn resolve_redirect(
    status: StatusCode,
    headers: &HeaderMap,
    current_url: &Url,
    allow_private_network: bool,
    redirects: &mut Vec<Url>,
    redirect_hops: &mut Vec<RedirectHop>,
) -> Result<Option<RedirectDecision>, NetError> {
    if !status.is_redirection() {
        return Ok(None);
    }
    let Some(location) = headers.get(diting_wire::header::LOCATION) else {
        return Ok(None);
    };
    let location_str = location
        .to_str()
        .map_err(|_| NetError::Network("Invalid redirect Location header".into()))?;
    let next_url = current_url
        .join(location_str)
        .map_err(|e| NetError::Network(format!("Invalid redirect URL: {}", e)))?;
    validate_url(&next_url, allow_private_network)?;
    // Never allow a remote HTTP(S) redirect to cross into `file://` (local
    // file disclosure when --allow-file-access is enabled).
    if next_url.scheme() == "file" {
        return Err(NetError::Network(
            "redirect to file:// scheme is forbidden".into(),
        ));
    }
    redirects.push(current_url.clone());
    redirect_hops.push(RedirectHop {
        url: next_url.to_string(),
        status: status.as_u16(),
    });
    let downgrade_to_get = matches!(
        status,
        StatusCode::MOVED_PERMANENTLY | StatusCode::FOUND | StatusCode::SEE_OTHER
    );
    Ok(Some(RedirectDecision {
        next_url,
        downgrade_to_get,
    }))
}
