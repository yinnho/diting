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
fn host_part(authority: &str) -> String {
    let a = authority.trim();
    let host = if let Some(rest) = a.strip_prefix('[') {
        match rest.find(']') {
            Some(end) => &a[..end + 2],
            None => a,
        }
    } else if a.matches(':').count() == 1 {
        a.split(':').next().unwrap_or(a)
    } else {
        a
    };
    host.trim_end_matches('.').to_ascii_lowercase()
}

/// Is `host` (already the host part) one of the loopback names we accept?
pub fn is_loopback_host(host: &str) -> bool {
    matches!(host, "127.0.0.1" | "localhost" | "[::1]" | "::1")
}

/// Host part of an `Origin` header value; `None` for `null` / unparsable.
fn origin_host(origin: &str) -> Option<String> {
    let o = origin.trim();
    let (_, rest) = o.split_once("://")?;
    let authority = rest.split('/').next().unwrap_or(rest);
    if authority.is_empty() {
        return None;
    }
    Some(host_part(authority))
}

/// The guard predicate: `Ok(())` lets the request through, `Err` names why not.
pub fn check(
    loopback_bind: bool,
    host: Option<&str>,
    origin: Option<&str>,
) -> Result<(), &'static str> {
    let host = host.map(host_part);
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
        let same_origin = host.as_deref() == Some(oh.as_str());
        if !is_loopback_host(&oh) && !same_origin {
            return Err("cross-site Origin refused (cross-site request guard)");
        }
    }
    Ok(())
}

/// Axum middleware wrapping [`check`].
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
    let origin = req
        .headers()
        .get(header::ORIGIN)
        .map(|v| v.to_str().unwrap_or("null").to_owned());
    match check(loopback_bind, host.as_deref(), origin.as_deref()) {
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
        // LAN bind: same-origin page passes, foreign origin does not.
        let lan = Some("192.168.1.5:8089");
        assert!(check(false, lan, Some("http://192.168.1.5:8089")).is_ok());
        assert!(check(false, lan, Some("http://evil.com")).is_err());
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
}
