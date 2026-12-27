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
    INTERNATIONAL_LANGUAGE, NetError, RedirectHop, ResourceType, Response, validate_url,
    wants_international_language,
};
use crate::cookies::{CookieJar, SendContext};

/// Short-circuit response when `block_trackers` is enabled and `url`'s host is
/// on the tracker blocklist (either neutered stub or empty status-0 drop).
/// Top-level document navigations (`ResourceType::Document`) are never
/// silently neutered so explicit navigation to a domain that happens to appear
/// on a third-party tracker list still loads the user-requested page.
pub(crate) fn maybe_block_tracker(
    block_trackers: bool,
    url: &Url,
    resource_type: ResourceType,
) -> Option<Response> {
    if !block_trackers || matches!(resource_type, ResourceType::Document) {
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
        via_proxy: false,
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
/// route table and noting proxy connect failures on error. Returns the winning
/// response alongside whether it arrived via the proxy leg.
pub(crate) async fn run_hedged_hop<F1, F2, MakeBackup>(
    url: &Url,
    hop_plan: crate::hedge::HopPlan,
    via_proxy: bool,
    primary_fut: F1,
    make_backup: MakeBackup,
) -> Result<(diting_wire::Response, bool), diting_wire::Error>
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
            Ok((outcome.value, outcome.via_proxy))
        }
        Err(e) => {
            if via_proxy
                && (e.is_proxy_connect() || e.is_connect())
                && let Some(h) = url.host_str()
            {
                diting_env::route_table::note_proxy_fail(h);
            }
            Err(e)
        }
    }
}

/// Delay before launching a parallel backup GET when a hedged direct leg
/// delivered headers quickly (e.g. nearby CDN anycast edge) and then stalled or
/// severely throttled the response body stream.
const DIRECT_BODY_HEDGE_DELAY: std::time::Duration = std::time::Duration::from_millis(3_500);

fn backup_body_acceptable(
    primary_status: StatusCode,
    expected_len: Option<usize>,
    b_status: StatusCode,
    b_len: usize,
) -> bool {
    if b_status != primary_status || b_status.is_redirection() {
        return false;
    }
    match expected_len {
        Some(0) => true,
        Some(cl) => b_len.saturating_mul(2) >= cl,
        None => b_len >= 256 || primary_status == StatusCode::NO_CONTENT,
    }
}

fn maybe_demote_throttled_direct(url: &Url, elapsed_ms: u64, byte_len: usize) {
    // If a direct body took >= 6s at < 50 KB/s average throughput when a proxy
    // is available, clear the cached Direct win so subsequent requests hedge.
    if elapsed_ms >= 6_000
        && (byte_len as u64).saturating_mul(1_000) / elapsed_ms < 50_000
        && let Some(h) = url.host_str()
    {
        diting_env::route_table::clear_direct_win(h);
    }
}

/// Hard ceiling on a single buffered HTTP or `file://` response body.
/// Honors `DITING_FETCH_BODY_LIMIT` (`0` disables the cap, default 64 MiB),
/// matching `diting_js`'s scripted-fetch body cap so one env knob governs all
/// buffered network reads (bulk transfers belong on `/download`).
pub fn response_body_byte_limit() -> usize {
    diting_env::env_knobs::fetch_body_limit_bytes().0
}

/// Maximum nested `Content-Encoding` layers accepted on a single HTTP response.
/// Rejects multi-layer compression chains (`gzip, gzip, gzip, gzip, gzip`) that
/// can amplify decompression work or hide bombs behind stacked decoders.
pub const MAX_CONTENT_ENCODING_LAYERS: usize = 4;

/// Count non-identity `Content-Encoding` tokens across all response headers and
/// reject chains exceeding [`MAX_CONTENT_ENCODING_LAYERS`].
pub fn validate_content_encoding_layers(headers: &HeaderMap) -> Result<usize, usize> {
    let mut layers = 0usize;
    for val in headers.get_all(diting_wire::header::CONTENT_ENCODING) {
        let Ok(s) = val.to_str() else {
            return Err(MAX_CONTENT_ENCODING_LAYERS + 1);
        };
        for tok in s.split(',') {
            let enc = tok.trim();
            if enc.is_empty() || enc.eq_ignore_ascii_case("identity") {
                continue;
            }
            layers = layers.saturating_add(1);
            if layers > MAX_CONTENT_ENCODING_LAYERS {
                return Err(layers);
            }
        }
    }
    Ok(layers)
}

/// Headers that carry origin-bound credentials and must never ride a
/// cross-origin redirect hop from `extra_headers`.
pub(crate) fn is_cross_origin_sensitive_header(name: &str) -> bool {
    name.eq_ignore_ascii_case("authorization")
        || name.eq_ignore_ascii_case("proxy-authorization")
        || name.eq_ignore_ascii_case("cookie")
}

pub(crate) enum BodyReadError {
    Transport(diting_wire::Error),
    TooLarge { limit: usize },
    ExcessiveContentEncoding { layers: usize, max: usize },
}

pub(crate) async fn read_response_body_capped(
    mut resp: diting_wire::Response,
    max_bytes: usize,
) -> Result<Vec<u8>, BodyReadError> {
    if let Err(layers) = validate_content_encoding_layers(resp.headers()) {
        return Err(BodyReadError::ExcessiveContentEncoding {
            layers,
            max: MAX_CONTENT_ENCODING_LAYERS,
        });
    }
    if let Some(cl) = resp.content_length()
        && cl > max_bytes as u64
    {
        return Err(BodyReadError::TooLarge { limit: max_bytes });
    }
    let init_cap = resp
        .content_length()
        .and_then(|cl| usize::try_from(cl).ok())
        .map(|cl| cl.min(max_bytes).min(256 * 1024))
        .unwrap_or(0);
    let mut out = Vec::with_capacity(init_cap);
    while let Some(chunk) = resp.chunk().await.map_err(BodyReadError::Transport)? {
        if out.len().saturating_add(chunk.len()) > max_bytes {
            return Err(BodyReadError::TooLarge { limit: max_bytes });
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

/// Read a response body with the workspace body cap, hedging against a
/// parallel backup body download if an auto-hedged direct leg stalls its body
/// stream past [`DIRECT_BODY_HEDGE_DELAY`].
pub(crate) async fn read_hedged_direct_body<F, Fut>(
    url: &Url,
    hop_plan: crate::hedge::HopPlan,
    via_proxy: bool,
    has_auto_proxy: bool,
    resp: diting_wire::Response,
    make_backup_body: Option<F>,
) -> Result<
    (
        Vec<u8>,
        Option<(
            StatusCode,
            diting_wire::header::HeaderMap,
            crate::WireResponseMeta,
        )>,
    ),
    BodyReadError,
>
where
    F: FnOnce() -> Fut,
    Fut: Future<
        Output = Result<
            (
                StatusCode,
                diting_wire::header::HeaderMap,
                crate::WireResponseMeta,
                Vec<u8>,
                u32,
            ),
            BodyReadError,
        >,
    >,
{
    let primary_status = resp.status();
    let expected_len = resp
        .headers()
        .get(diting_wire::header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<usize>().ok());
    let started = std::time::Instant::now();
    let max_bytes = response_body_byte_limit();

    let can_hedge_body = !via_proxy
        && matches!(hop_plan, crate::hedge::HopPlan::Hedge { .. })
        && make_backup_body.is_some();
    if !can_hedge_body {
        return match read_response_body_capped(resp, max_bytes).await {
            Ok(v) => {
                if !via_proxy && has_auto_proxy {
                    maybe_demote_throttled_direct(
                        url,
                        started.elapsed().as_millis() as u64,
                        v.len(),
                    );
                }
                Ok((v, None))
            }
            Err(BodyReadError::TooLarge { limit }) => Err(BodyReadError::TooLarge { limit }),
            Err(BodyReadError::ExcessiveContentEncoding { layers, max }) => {
                Err(BodyReadError::ExcessiveContentEncoding { layers, max })
            }
            Err(BodyReadError::Transport(e)) => {
                if !via_proxy
                    && has_auto_proxy
                    && let Some(h) = url.host_str()
                {
                    diting_env::route_table::note_direct(h, false);
                }
                Err(BodyReadError::Transport(e))
            }
        };
    }

    let make_backup = make_backup_body.expect("checked is_some above");
    let primary_fut = read_response_body_capped(resp, max_bytes);
    tokio::pin!(primary_fut);

    let early = tokio::select! {
        res = &mut primary_fut => Some(res),
        _ = tokio::time::sleep(DIRECT_BODY_HEDGE_DELAY) => None,
    };
    if let Some(res) = early {
        return match res {
            Ok(v) => Ok((v, None)),
            Err(BodyReadError::TooLarge { limit }) => Err(BodyReadError::TooLarge { limit }),
            Err(BodyReadError::ExcessiveContentEncoding { layers, max }) => {
                Err(BodyReadError::ExcessiveContentEncoding { layers, max })
            }
            Err(e1) => {
                if let Some(h) = url.host_str() {
                    diting_env::route_table::note_direct(h, false);
                }
                match make_backup().await {
                    Ok((bs, bh, b_meta, bb, b_ms))
                        if backup_body_acceptable(primary_status, expected_len, bs, bb.len()) =>
                    {
                        if let Some(h) = url.host_str() {
                            diting_env::route_table::note_route_win(h, true, b_ms);
                        }
                        Ok((bb, Some((bs, bh, b_meta))))
                    }
                    _ => Err(e1),
                }
            }
        };
    }

    let backup_fut = make_backup();
    tokio::pin!(backup_fut);
    tokio::select! {
        res = &mut primary_fut => match res {
            Ok(v) => {
                maybe_demote_throttled_direct(url, started.elapsed().as_millis() as u64, v.len());
                Ok((v, None))
            }
            Err(BodyReadError::TooLarge { limit }) => Err(BodyReadError::TooLarge { limit }),
            Err(BodyReadError::ExcessiveContentEncoding { layers, max }) => {
                Err(BodyReadError::ExcessiveContentEncoding { layers, max })
            }
            Err(e1) => {
                if let Some(h) = url.host_str() {
                    diting_env::route_table::note_direct(h, false);
                }
                match backup_fut.await {
                    Ok((bs, bh, b_meta, bb, b_ms))
                        if backup_body_acceptable(primary_status, expected_len, bs, bb.len()) =>
                    {
                        if let Some(h) = url.host_str() {
                            diting_env::route_table::note_route_win(h, true, b_ms);
                        }
                        Ok((bb, Some((bs, bh, b_meta))))
                    }
                    _ => Err(e1),
                }
            }
        },
        res = &mut backup_fut => match res {
            Ok((bs, bh, b_meta, bb, b_ms))
                if backup_body_acceptable(primary_status, expected_len, bs, bb.len()) =>
            {
                tracing::info!(
                    %url,
                    proxy_ms = b_ms,
                    bytes = bb.len(),
                    "hedged proxy body beat stalled direct stream"
                );
                if let Some(h) = url.host_str() {
                    diting_env::route_table::note_route_win(h, true, b_ms);
                }
                Ok((bb, Some((bs, bh, b_meta))))
            }
            _ => match primary_fut.await {
                Ok(v) => {
                    maybe_demote_throttled_direct(url, started.elapsed().as_millis() as u64, v.len());
                    Ok((v, None))
                }
                Err(BodyReadError::TooLarge { limit }) => Err(BodyReadError::TooLarge { limit }),
            Err(BodyReadError::ExcessiveContentEncoding { layers, max }) => {
                Err(BodyReadError::ExcessiveContentEncoding { layers, max })
            }
                Err(e1) => {
                    if let Some(h) = url.host_str() {
                        diting_env::route_table::note_direct(h, false);
                    }
                    Err(e1)
                }
            },
        },
    }
}

/// Redact userinfo (`user:pass@`) from a proxy URL before placing it in logs or
/// error strings, preserving scheme, host, and port for diagnostics.
pub(crate) fn redact_proxy_url(raw: &str) -> String {
    // Only trust `Url::parse` when `://` is present; otherwise `user:pass@host:port`
    // parses as scheme `user:` with opaque path `pass@host:port` and empty username/password.
    if raw.contains("://")
        && let Ok(mut parsed) = Url::parse(raw)
    {
        if !parsed.username().is_empty() || parsed.password().is_some() {
            let _ = parsed.set_username("***");
            let _ = parsed.set_password(None);
            return parsed.to_string();
        }
        return raw.to_string();
    }
    if let Some(scheme_end) = raw.find("://") {
        let after_scheme = &raw[scheme_end + 3..];
        let authority_end = after_scheme.find('/').unwrap_or(after_scheme.len());
        let authority = &after_scheme[..authority_end];
        if let Some(at_pos) = authority.rfind('@') {
            return format!(
                "{}***@{}",
                &raw[..scheme_end + 3],
                &after_scheme[at_pos + 1..]
            );
        }
    } else {
        // Schemeless proxy strings (`user:pass@proxy.corp:8080`) also carry
        // credentials before the first `@` in the authority segment.
        let authority_end = raw.find('/').unwrap_or(raw.len());
        let authority = &raw[..authority_end];
        if let Some(at_pos) = authority.rfind('@') {
            return format!("***@{}", &raw[at_pos + 1..]);
        }
    }
    raw.to_string()
}

fn scrub_one_proxy(mut text: String, proxy: &str) -> String {
    let redacted = redact_proxy_url(proxy);
    if redacted != proxy {
        if text.contains(proxy) {
            text = text.replace(proxy, &redacted);
        }
        if proxy.contains("://") {
            if let Ok(parsed) = Url::parse(proxy) {
                if let Some(pw) = parsed.password().filter(|p| !p.is_empty())
                    && text.contains(pw)
                {
                    text = text.replace(pw, "***");
                }
                let user = parsed.username();
                if !user.is_empty() && text.contains(user) {
                    text = text.replace(user, "***");
                }
            }
        } else {
            let authority_end = proxy.find('/').unwrap_or(proxy.len());
            if let Some(at_pos) = proxy[..authority_end].rfind('@') {
                let creds = &proxy[..at_pos];
                if !creds.is_empty() && text.contains(creds) {
                    text = text.replace(creds, "***");
                }
                if let Some((u, p)) = creds.split_once(':') {
                    if !p.is_empty() && text.contains(p) {
                        text = text.replace(p, "***");
                    }
                    if !u.is_empty() && text.contains(u) {
                        text = text.replace(u, "***");
                    }
                }
            }
        }
    }
    text
}

fn scrub_proxy_secret(mut text: String, raw_proxy: Option<&str>) -> String {
    if let Some(proxy) = raw_proxy {
        text = scrub_one_proxy(text, proxy);
    }
    if let Some(env_proxy) = diting_env::env_knobs::proxy_from_env() {
        text = scrub_one_proxy(text, &env_proxy);
    }
    text
}

/// Whether a connect-phase failure qualifies for a single 1-second retry.
pub(crate) fn should_retry_connect(
    err: &diting_wire::Error,
    connect_retried: bool,
    has_backup: bool,
    method: &Method,
) -> bool {
    if crate::client::is_ssrf_error(err) {
        return false;
    }
    (err.is_connect() || err.is_proxy_connect())
        && !connect_retried
        // A hedged/failover hop already tried the other leg.
        && !has_backup
        && matches!(*method, Method::GET | Method::HEAD)
}

/// Format a transport error, naming an unreachable configured upstream proxy
/// instead of blaming the target URL (obscura#491) while redacting any proxy
/// credentials.
pub(crate) fn transport_error(
    err: &diting_wire::Error,
    kind: crate::NetFailure,
    current_url: &Url,
    proxy_url: Option<&str>,
    include_source: bool,
) -> NetError {
    let unreachable =
        (err.is_connect() || err.is_proxy_connect()) && !crate::client::is_ssrf_error(err);
    let raw_msg = match (proxy_url, unreachable) {
        (Some(proxy), true) => format!(
            "upstream proxy {} unreachable while fetching {}: {} — unset DITING_PROXY to connect directly",
            redact_proxy_url(proxy),
            current_url,
            err
        ),
        _ if include_source => format!("{}: {} (source: {:?})", current_url, err, err.source()),
        _ => format!("{}: {}", current_url, err),
    };
    NetError::Transport {
        kind,
        message: scrub_proxy_secret(raw_msg, proxy_url),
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
        if let Ok(s) = std::str::from_utf8(val.as_bytes()) {
            jar.set_cookie_in_context(s, current_url, cookie_ctx, "http");
        }
    }
}

/// Resolved next hop for a 3xx response with a valid `Location` header.
pub(crate) struct RedirectDecision {
    pub next_url: Url,
    pub downgrade_to_get: bool,
}

/// True for HTTP redirect status codes that carry a `Location` hop target.
pub fn is_redirect_status(status: u16) -> bool {
    matches!(status, 301 | 302 | 303 | 307 | 308)
}

/// Resolve and SSRF-validate a redirect `Location` header against `current_url`.
/// Always forbids redirects into `file://`; when `http_only` is true, also
/// rejects any non-`http(s)` target scheme.
pub fn resolve_redirect_url(
    current_url: &Url,
    location: &str,
    allow_private_network: bool,
    http_only: bool,
) -> Result<Url, NetError> {
    let next_url = current_url
        .join(location)
        .map_err(|e| NetError::Network(format!("Invalid redirect URL: {}", e)))?;
    if http_only && !matches!(next_url.scheme(), "http" | "https") {
        return Err(NetError::Network(format!(
            "redirect to unsupported scheme {}",
            next_url.scheme()
        )));
    }
    validate_url(&next_url, allow_private_network)?;
    // Never allow a remote HTTP(S) redirect to cross into `file://` (local
    // file disclosure when --allow-file-access is enabled).
    if next_url.scheme() == "file" {
        return Err(NetError::Network(
            "redirect to file:// scheme is forbidden".into(),
        ));
    }
    Ok(next_url)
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
    if !is_redirect_status(status.as_u16()) {
        return Ok(None);
    }
    let Some(location) = headers.get(diting_wire::header::LOCATION) else {
        return Ok(None);
    };
    let location_str = location
        .to_str()
        .map_err(|_| NetError::Network("Invalid redirect Location header".into()))?;
    let next_url = resolve_redirect_url(current_url, location_str, allow_private_network, false)?;
    redirects.push(current_url.clone());
    redirect_hops.push(RedirectHop {
        url: next_url.to_string(),
        status: status.as_u16(),
        headers: crate::collect_response_headers(headers),
        ..Default::default()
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

#[cfg(test)]
mod round60_tests {
    use super::*;
    use crate::client::routing::validated_proxy;

    #[test]
    fn round60_validated_proxy_rejects_unsupported_schemes_and_redacts_schemeless_creds() {
        assert!(validated_proxy("socks://127.0.0.1:1080").is_err());
        assert!(validated_proxy("ftp://127.0.0.1:21").is_err());
        assert!(validated_proxy("http://user@").is_err());
        assert!(validated_proxy("alice:secret@proxy.corp:8080").is_err());

        assert!(validated_proxy("http://127.0.0.1:8080").is_ok());
        assert!(validated_proxy("https://proxy.example:8443").is_ok());
        assert!(validated_proxy("socks4://127.0.0.1:1080").is_ok());
        assert!(validated_proxy("socks5://127.0.0.1:1080").is_ok());
        assert!(validated_proxy("socks5h://127.0.0.1:1080").is_ok());

        assert_eq!(
            redact_proxy_url("alice:SUPERSECRET@proxy.corp:8080"),
            "***@proxy.corp:8080"
        );
        let scrubbed = scrub_proxy_secret(
            "connect failed for TOKEN_USER on proxy:8080".to_string(),
            Some("http://TOKEN_USER@proxy:8080"),
        );
        assert!(!scrubbed.contains("TOKEN_USER"), "{scrubbed}");
    }
}
