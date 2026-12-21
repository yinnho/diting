//! DNS-rebinding / cross-site request guard for the token-less face.
//!
//! With no `DITING_TOKEN` the HTTP + CDP + WebDriver surface is open to any
//! caller that can reach the socket. On the default loopback bind that is
//! "this machine only" — except for a web page in the user's own browser:
//! a hostile site can POST cross-origin (CSRF) or rebind its hostname to
//! 127.0.0.1 (DNS rebinding) and drive logged-in sessions. Two checks close
//! that without touching CLI / Puppeteer / Playwright / curl (they send
//! `Host: 127.0.0.1:<port>` and no `Origin`):
//!
//! * loopback bind: the `Host` header's host part must be a loopback name;
//! * any bind: an `Origin` header must be loopback, or same-origin with the
//!   `Host` (so a LAN-bound panel page keeps working). `Origin: null` is
//!   refused.
//!
//! WebSocket upgrades (CDP) are plain GET requests through the same router,
//! so the layer covers them too. `DITING_ALLOW_ANY_HOST=1` disables it.

use axum::extract::Request;
use axum::http::{header, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

pub const ALLOW_ANY_HOST_ENV: &str = "DITING_ALLOW_ANY_HOST";

/// True when the operator opted out of the guard.
pub fn disabled_by_env() -> bool {
    std::env::var(ALLOW_ANY_HOST_ENV).is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}

/// Host part of an authority (`host[:port]`, `[v6]:port`, bare v6), lowercased.
/// Returns `None` for malformed authorities containing whitespace, control
/// bytes, userinfo (`@`), path separators, or a non-numeric port.
pub(crate) fn parse_host_part(authority: &str) -> Option<String> {
    let a = authority.trim();
    if a.is_empty()
        || a.bytes().any(|b| {
            b.is_ascii_control()
                || b.is_ascii_whitespace()
                || matches!(b, b'@' | b'/' | b'\\' | b'?' | b'#')
        })
    {
        return None;
    }
    let host = if let Some(rest) = a.strip_prefix('[') {
        let end = rest.find(']')?;
        let after = &rest[end + 1..];
        if !after.is_empty() {
            let port = after.strip_prefix(':')?;
            if port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
        }
        &a[..end + 2]
    } else if a.matches(':').count() == 1 {
        let (h, port) = a.split_once(':')?;
        if h.is_empty() || port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        h
    } else {
        a
    };
    let normalized = host.trim_end_matches('.').to_ascii_lowercase();
    (!normalized.is_empty()).then_some(normalized)
}

#[cfg(test)]
fn host_part(authority: &str) -> String {
    parse_host_part(authority).unwrap_or_default()
}

/// Is `host` (already the host part) one of the loopback names we accept?
pub fn is_loopback_host(host: &str) -> bool {
    matches!(host, "127.0.0.1" | "localhost" | "[::1]" | "::1")
}

/// Host part of an `Origin` header value; `None` for `null`, non-HTTP(S)
/// schemes, userinfo/path tricks, or unparsable values.
fn origin_host(origin: &str) -> Option<String> {
    let o = origin.trim();
    let (scheme, rest) = o.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return None;
    }
    // RFC 6454 serialized origins carry only `scheme "://" host [ ":" port ]`
    // — reject any path/query/fragment/userinfo/whitespace tricks.
    if rest.is_empty()
        || rest
            .bytes()
            .any(|b| matches!(b, b'/' | b'\\' | b'?' | b'#' | b'@'))
    {
        return None;
    }
    parse_host_part(rest)
}

/// Host and optional explicit port of an authority, lowercased.
fn parse_host_and_port(authority: &str) -> Option<(String, Option<u16>)> {
    let a = authority.trim();
    if a.is_empty()
        || a.bytes().any(|b| {
            b.is_ascii_control()
                || b.is_ascii_whitespace()
                || matches!(b, b'@' | b'/' | b'\\' | b'?' | b'#')
        })
    {
        return None;
    }
    let (host, port) = if let Some(rest) = a.strip_prefix('[') {
        let end = rest.find(']')?;
        let after = &rest[end + 1..];
        let port = if !after.is_empty() {
            let p_str = after.strip_prefix(':')?;
            if p_str.is_empty() || !p_str.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            Some(p_str.parse::<u16>().ok()?)
        } else {
            None
        };
        (&a[..end + 2], port)
    } else if a.matches(':').count() == 1 {
        let (h, p_str) = a.split_once(':')?;
        if h.is_empty() || p_str.is_empty() || !p_str.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        (h, Some(p_str.parse::<u16>().ok()?))
    } else {
        (a, None)
    };
    let normalized = host.trim_end_matches('.').to_ascii_lowercase();
    (!normalized.is_empty()).then_some((normalized, port))
}

fn is_ip_literal_host(host: &str) -> bool {
    let unbracketed = host
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host);
    unbracketed.parse::<std::net::IpAddr>().is_ok()
}

fn origin_host_and_port(origin: &str) -> Option<(String, Option<u16>)> {
    let o = origin.trim();
    let (scheme, rest) = o.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return None;
    }
    if rest.is_empty()
        || rest
            .bytes()
            .any(|b| matches!(b, b'/' | b'\\' | b'?' | b'#' | b'@'))
    {
        return None;
    }
    let (h, p) = parse_host_and_port(rest)?;
    let default_port = if scheme.eq_ignore_ascii_case("https") {
        443
    } else {
        80
    };
    Some((h, Some(p.unwrap_or(default_port))))
}

/// The guard predicate: `Ok(())` lets the request through, `Err` names why not.
pub fn check(
    loopback_bind: bool,
    host: Option<&str>,
    origin: Option<&str>,
) -> Result<(), &'static str> {
    let host = match host {
        Some(raw) => match parse_host_part(raw) {
            Some(h) => Some(h),
            None => return Err("malformed Host header refused (DNS rebinding guard)"),
        },
        None => None,
    };
    if loopback_bind {
        if let Some(h) = &host {
            if !is_loopback_host(h) {
                return Err("Host header is not a loopback name (DNS rebinding guard)");
            }
        }
    }
    if let Some(o) = origin {
        let Some(oh) = origin_host(o) else {
            return Err("opaque or malformed Origin refused (cross-site request guard)");
        };
        // On non-loopback binds, only allow `same_origin` for IP-literal or
        // loopback hosts so an attacker's domain rebound to the LAN IP cannot
        // match `Origin: http://evil.com` == `Host: evil.com`.
        let same_origin =
            host.as_deref() == Some(oh.as_str()) && (loopback_bind || is_ip_literal_host(&oh));
        if !is_loopback_host(&oh) && !same_origin {
            return Err("cross-site Origin refused (cross-site request guard)");
        }
    }
    Ok(())
}

/// WebSocket upgrade `Origin` check: require exact host+port match against
/// `Host` whenever `Origin` is sent so an unrelated localhost dev server on
/// another port cannot open a CDP WebSocket to this daemon.
pub fn check_ws_origin(host: Option<&str>, origin: Option<&str>) -> Result<(), &'static str> {
    let Some(o) = origin else {
        return Ok(());
    };
    let Some((oh, op)) = origin_host_and_port(o) else {
        return Err("opaque or malformed WebSocket Origin refused");
    };
    let Some((hh, hp)) = host.and_then(parse_host_and_port) else {
        return Err("WebSocket Origin requires matching Host header");
    };
    let eff_hp = hp.or(Some(80));
    if oh != hh || op != eff_hp {
        return Err("cross-origin WebSocket Origin refused (host:port mismatch)");
    }
    Ok(())
}

/// Validate `Sec-Fetch-Site` so cross-site browser requests that omit `Origin`
/// (e.g. `GET /json/new`, `GET /json/close/:id` via `<img>`/`<iframe>`/top-level
/// nav) cannot bypass `host_guard`. Non-browser clients (curl/Playwright/tests)
/// omit `Sec-Fetch-Site` and remain unaffected.
pub fn check_sec_fetch_site(
    loopback_bind: bool,
    sec_fetch_site: Option<&str>,
) -> Result<(), &'static str> {
    let Some(raw) = sec_fetch_site else {
        return Ok(());
    };
    let sfs = raw.trim().to_ascii_lowercase();
    if sfs == "cross-site" || (loopback_bind && sfs == "same-site") {
        return Err("cross-site Sec-Fetch-Site refused (cross-site request guard)");
    }
    Ok(())
}

/// Axum middleware wrapping [`check`] and [`check_sec_fetch_site`].
pub async fn guard(loopback_bind: bool, req: Request, next: Next) -> Response {
    let host_headers: Vec<&header::HeaderValue> =
        req.headers().get_all(header::HOST).iter().collect();
    let host = if host_headers.len() > 1 {
        return (
            StatusCode::FORBIDDEN,
            format!(
                "forbidden: multiple Host headers refused (DNS rebinding guard); set DITING_TOKEN, or {ALLOW_ANY_HOST_ENV}=1 to disable"
            ),
        )
            .into_response();
    } else if let Some(val) = host_headers.first() {
        match val.to_str() {
            Ok(s) => Some(s.to_owned()),
            Err(_) => {
                return (
                    StatusCode::FORBIDDEN,
                    format!(
                        "forbidden: malformed Host header refused (DNS rebinding guard); set DITING_TOKEN, or {ALLOW_ANY_HOST_ENV}=1 to disable"
                    ),
                )
                    .into_response();
            }
        }
    } else {
        req.uri().authority().map(|a| a.as_str().to_owned())
    };
    let origin_headers: Vec<&header::HeaderValue> =
        req.headers().get_all(header::ORIGIN).iter().collect();
    let origin = if origin_headers.len() > 1 {
        return (
            StatusCode::FORBIDDEN,
            format!(
                "forbidden: multiple Origin headers refused (cross-site request guard); set DITING_TOKEN, or {ALLOW_ANY_HOST_ENV}=1 to disable"
            ),
        )
            .into_response();
    } else if let Some(val) = origin_headers.first() {
        match val.to_str() {
            Ok(s) => Some(s.to_owned()),
            Err(_) => {
                return (
                    StatusCode::FORBIDDEN,
                    format!(
                        "forbidden: malformed Origin header refused (cross-site request guard); set DITING_TOKEN, or {ALLOW_ANY_HOST_ENV}=1 to disable"
                    ),
                )
                    .into_response();
            }
        }
    } else {
        None
    };
    let sfs_headers: Vec<&header::HeaderValue> = req
        .headers()
        .get_all(header::HeaderName::from_static("sec-fetch-site"))
        .iter()
        .collect();
    let sec_fetch_site = if sfs_headers.len() > 1 {
        return (
            StatusCode::FORBIDDEN,
            format!(
                "forbidden: multiple Sec-Fetch-Site headers refused (cross-site request guard); set DITING_TOKEN, or {ALLOW_ANY_HOST_ENV}=1 to disable"
            ),
        )
            .into_response();
    } else if let Some(val) = sfs_headers.first() {
        match val.to_str() {
            Ok(s) => Some(s.to_owned()),
            Err(_) => {
                return (
                    StatusCode::FORBIDDEN,
                    format!(
                        "forbidden: malformed Sec-Fetch-Site header refused (cross-site request guard); set DITING_TOKEN, or {ALLOW_ANY_HOST_ENV}=1 to disable"
                    ),
                )
                    .into_response();
            }
        }
    } else {
        None
    };
    let is_ws_upgrade = req
        .headers()
        .get(header::UPGRADE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.eq_ignore_ascii_case("websocket"));
    match check(loopback_bind, host.as_deref(), origin.as_deref())
        .and_then(|()| check_sec_fetch_site(loopback_bind, sec_fetch_site.as_deref()))
        .and_then(|()| {
            if is_ws_upgrade {
                check_ws_origin(host.as_deref(), origin.as_deref())
            } else {
                Ok(())
            }
        }) {
        Ok(()) => next.run(req).await,
        Err(why) => (
            StatusCode::FORBIDDEN,
            format!("forbidden: {why}; set DITING_TOKEN, or {ALLOW_ANY_HOST_ENV}=1 to disable"),
        )
            .into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_part_shapes() {
        assert_eq!(host_part("127.0.0.1:8089"), "127.0.0.1");
        assert_eq!(host_part("LocalHost"), "localhost");
        assert_eq!(host_part("[::1]:8089"), "[::1]");
        assert_eq!(host_part("::1"), "::1");
        assert_eq!(host_part("evil.com:80"), "evil.com");
    }

    #[test]
    fn loopback_bind_host_matrix() {
        for h in [
            "127.0.0.1:8089",
            "localhost:1",
            "[::1]:8089",
            "::1",
            "localhost",
        ] {
            assert!(check(true, Some(h), None).is_ok(), "{h}");
        }
        for h in [
            "evil.com",
            "evil.com:8089",
            "127.0.0.1.evil.com",
            "10.0.0.2:8089",
        ] {
            assert!(check(true, Some(h), None).is_err(), "{h}");
        }
        // No Host at all (HTTP/1.0 tooling) passes.
        assert!(check(true, None, None).is_ok());
        // Non-loopback bind: any Host passes when there is no Origin.
        assert!(check(false, Some("evil.com"), None).is_ok());
    }

    #[test]
    fn origin_matrix() {
        let h = Some("127.0.0.1:8089");
        assert!(check(true, h, Some("http://127.0.0.1:8089")).is_ok());
        assert!(check(true, h, Some("http://localhost:3000")).is_ok());
        assert!(check(true, h, Some("http://[::1]:9")).is_ok());
        assert!(check(true, h, Some("https://evil.com")).is_err());
        assert!(check(true, h, Some("null")).is_err());
        assert!(check(true, h, Some("garbage")).is_err());
        // LAN bind: same-origin IP-literal page passes, foreign origin and
        // DNS-rebound domain names do not.
        let lan = Some("192.168.1.5:8089");
        assert!(check(false, lan, Some("http://192.168.1.5:8089")).is_ok());
        assert!(check(false, lan, Some("http://evil.com")).is_err());
        assert!(check(
            false,
            Some("rebind.evil.com:8089"),
            Some("http://rebind.evil.com:8089")
        )
        .is_err());
        // WebSocket upgrades must require exact host+port match when Origin is present.
        assert!(check_ws_origin(Some("127.0.0.1:8089"), None).is_ok());
        assert!(check_ws_origin(Some("127.0.0.1:8089"), Some("http://127.0.0.1:8089")).is_ok());
        assert!(check_ws_origin(Some("127.0.0.1:8089"), Some("http://127.0.0.1:9999")).is_err());
        assert!(check_ws_origin(Some("127.0.0.1:8089"), Some("http://localhost:8089")).is_err());
    }

    #[tokio::test]
    async fn guard_rejects_malformed_and_duplicate_host_headers() {
        use axum::{body::Body, routing::get, Router};
        use tower::ServiceExt as _;

        let app =
            Router::new()
                .route("/", get(|| async { "ok" }))
                .layer(axum::middleware::from_fn(|req, next| {
                    guard(true, req, next)
                }));

        // Non-UTF8 Host header must be refused (not collapsed to None).
        let bad_utf8 = axum::http::Request::builder()
            .uri("/")
            .header(
                header::HOST,
                header::HeaderValue::from_bytes(&[0xFF, 0xFE]).unwrap(),
            )
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(bad_utf8).await.unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);

        // Duplicate Host headers must be refused.
        let dup_host = axum::http::Request::builder()
            .uri("/")
            .header(header::HOST, "127.0.0.1:8089")
            .header(header::HOST, "evil.com")
            .body(Body::empty())
            .unwrap();
        let resp = app.oneshot(dup_host).await.unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn round57_host_guard_blocks_non_http_origins_userinfo_malformed_host_and_duplicate_origin(
    ) {
        use axum::{body::Body, routing::get, Router};
        use tower::ServiceExt as _;

        // Non-HTTP(S) schemes, userinfo, and path suffixes in Origin must be rejected.
        for bad_origin in [
            "javascript://localhost",
            "file://localhost",
            "data://127.0.0.1",
            "http://evil.com@127.0.0.1:8089",
            "http://127.0.0.1:8089/extra",
            "http://localhost:notaport",
        ] {
            assert!(
                check(true, Some("127.0.0.1:8089"), Some(bad_origin)).is_err(),
                "must refuse origin {bad_origin}"
            );
        }
        // Malformed Host headers with userinfo / bad port must be rejected.
        for bad_host in [
            "evil.com@127.0.0.1:8089",
            "localhost:notaport",
            "127.0.0.1/path",
            "[::1]:bad",
        ] {
            assert!(
                check(true, Some(bad_host), None).is_err(),
                "must refuse host {bad_host}"
            );
        }

        let app =
            Router::new()
                .route("/", get(|| async { "ok" }))
                .layer(axum::middleware::from_fn(|req, next| {
                    guard(true, req, next)
                }));
        // Duplicate Origin headers must be rejected.
        let dup_origin = axum::http::Request::builder()
            .uri("/")
            .header(header::HOST, "127.0.0.1:8089")
            .header(header::ORIGIN, "http://127.0.0.1:8089")
            .header(header::ORIGIN, "https://evil.com")
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(dup_origin).await.unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);

        // Non-UTF8 Origin header must be rejected.
        let bad_origin = axum::http::Request::builder()
            .uri("/")
            .header(header::HOST, "127.0.0.1:8089")
            .header(
                header::ORIGIN,
                header::HeaderValue::from_bytes(&[0xFF, 0xFE]).unwrap(),
            )
            .body(Body::empty())
            .unwrap();
        let resp = app.oneshot(bad_origin).await.unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn round62_sec_fetch_site_blocks_cross_site_loopback_csrf() {
        use axum::{body::Body, routing::get, Router};
        use tower::ServiceExt;

        assert!(check_sec_fetch_site(true, Some("cross-site")).is_err());
        assert!(check_sec_fetch_site(true, Some("same-site")).is_err());
        assert!(check_sec_fetch_site(true, Some("same-origin")).is_ok());
        assert!(check_sec_fetch_site(true, Some("none")).is_ok());
        assert!(check_sec_fetch_site(true, None).is_ok());

        let app = Router::new()
            .route("/json/new", get(|| async { "ok" }))
            .layer(axum::middleware::from_fn(|req, next| {
                guard(true, req, next)
            }));
        let csrf_get = axum::http::Request::builder()
            .uri("/json/new")
            .header(header::HOST, "127.0.0.1:8089")
            .header("sec-fetch-site", "cross-site")
            .body(Body::empty())
            .unwrap();
        let resp = app.oneshot(csrf_get).await.unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    }
}
