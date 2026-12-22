//! RFC 6265 / 6265bis cookie attribute, date, domain, path, prefix, and
//! control-byte parsing helpers — split from `cookies.rs` to keep the jar
//! storage module under the god-file cap.

use url::Url;

/// RFC 6265bis §5.6: maximum byte length of an individual cookie attribute
/// value; attributes whose trimmed value exceeds 1024 bytes are ignored
/// (leaving any prior valid attribute value or default intact).
pub(super) const MAX_COOKIE_ATTR_BYTES: usize = 1024;

pub(super) fn trim_cookie_ows(s: &str) -> &str {
    s.trim_matches(|c| c == ' ' || c == '\t')
}

pub(super) struct ParsedCookieAttrs {
    pub(super) domain_attr: Option<String>,
    pub(super) path: String,
    pub(super) path_attr: Option<String>,
    pub(super) secure: bool,
    pub(super) http_only: bool,
    pub(super) header_expires: Option<u64>,
    pub(super) max_age_expires: Option<u64>,
    pub(super) same_site: String,
}

/// Parse the `;`-delimited attribute list of a `Set-Cookie` or `document.cookie`
/// string per RFC 6265bis §5.6. Returns `None` when the cookie must be rejected
/// (e.g. `HttpOnly` from JS, or a winning `Path` attribute containing non-ASCII
/// bytes).
pub(super) fn parse_cookie_attrs(
    attrs_raw: Option<&str>,
    request_path: &str,
    from_js: bool,
) -> Option<ParsedCookieAttrs> {
    let mut domain_attr: Option<String> = None;
    let mut path = default_cookie_path(request_path);
    // Whether the cookie carried an explicit Path attribute — the __Host-
    // prefix rule (#137) and non-ASCII Path check read this, not the derived path.
    let mut path_attr: Option<String> = None;
    let mut secure = false;
    let mut http_only = false;
    let mut header_expires: Option<u64> = None;
    let mut max_age_expires: Option<u64> = None;
    let mut same_site = "Lax".to_string();

    if let Some(raw) = attrs_raw {
        for attr in raw.split(';') {
            let attr = trim_cookie_ows(attr);
            if attr.is_empty() {
                continue;
            }
            if let Some((raw_key, raw_val)) = attr.split_once('=') {
                let key = trim_cookie_ows(raw_key);
                let val = trim_cookie_ows(raw_val);
                if val.len() > MAX_COOKIE_ATTR_BYTES {
                    continue;
                }
                match key.to_ascii_lowercase().as_str() {
                    "domain" => {
                        if val.is_empty() {
                            // RFC 6265 §5.2.3: empty Domain attribute resets to host-only.
                            domain_attr = None;
                        } else if val == "." {
                            // Single-dot Domain is invalid (rejects cookie unless overridden
                            // by a later valid Domain attribute).
                            domain_attr = Some(".".to_string());
                        } else {
                            // Strip AT MOST ONE leading '.' (double '..' or '. host' stay
                            // invalid and are rejected in resolve_cookie_domain).
                            let stripped = val.strip_prefix('.').unwrap_or(val);
                            domain_attr = Some(stripped.to_lowercase());
                        }
                    }
                    "path" => {
                        let p = val.to_string();
                        path = if p.starts_with('/') {
                            p.clone()
                        } else {
                            default_cookie_path(request_path)
                        };
                        path_attr = Some(p);
                    }
                    "expires" => {
                        if let Ok(ts) = parse_http_date(val) {
                            header_expires = Some(ts);
                        }
                    }
                    "max-age" => {
                        if let Some(exp) = parse_max_age_expires(val) {
                            max_age_expires = Some(exp);
                        }
                    }
                    "samesite" => {
                        same_site = normalize_same_site(val);
                    }
                    "httponly" if from_js => return None,
                    "httponly" => http_only = true,
                    "secure" => secure = true,
                    _ => {}
                }
            } else {
                match attr.to_ascii_lowercase().as_str() {
                    "secure" => secure = true,
                    "httponly" if from_js => return None,
                    "httponly" => http_only = true,
                    _ => {}
                }
            }
        }
    }

    // RFC 6265bis / WHATWG URL #814: a non-ASCII byte in the winning Path
    // attribute is a parse failure for the entire cookie (must not fall back
    // to default path). Losing non-ASCII Path attributes overridden by a later
    // valid ASCII Path are permitted.
    if path_attr.as_deref().is_some_and(|p| !p.is_ascii()) {
        return None;
    }

    Some(ParsedCookieAttrs {
        domain_attr,
        path,
        path_attr,
        secure,
        http_only,
        header_expires,
        max_age_expires,
        same_site,
    })
}

/// RFC 6265bis §5.6: control bytes (`0x00..=0x08`, `0x0A..=0x1F`, `0x7F` —
/// everything except HTAB `0x09`) are forbidden in cookie names/values/paths
/// and would otherwise poison outbound HTTP `Cookie:` headers.
pub(super) fn has_cookie_ctl(s: &str) -> bool {
    s.bytes().any(|b| (b <= 0x1F && b != b'\t') || b == 0x7F)
}

pub use diting_env::http_date::format_http_date as http_date;

pub(crate) fn parse_http_date(s: &str) -> Result<u64, ()> {
    diting_env::http_date::parse_http_date(s).ok_or(())
}

pub(super) fn normalize_same_site(value: &str) -> String {
    match value.trim().to_ascii_lowercase().as_str() {
        "strict" => "Strict",
        "none" => "None",
        _ => "Lax",
    }
    .to_string()
}

// RFC 6265bis §4.1.3 cookie name prefixes (#67): __Secure- demands the
// Secure attribute; __Host- demands Secure, host-only scope (no effective
// Domain attribute), and an *explicit* Path=/ attribute (#137, obscura
// #1099) — a default-path of "/" derived from a root request URL does not
// qualify, and an explicit Path=/ on a deep URL must be honored (the old
// check read the request path and got both directions wrong). Prefix
// matching is case-insensitive. A violating cookie is dropped like any
// other invalid Set-Cookie — on both the HTTP and document.cookie paths.
//
// The Secure demands additionally require a trustworthy origin: Chromium
// rejects Secure-flag cookies over plain HTTP even with the attribute
// present, except on loopback (obscura#1107), where http://localhost is
// treated as potentially trustworthy and the prefixes DO unlock.
pub(super) fn cookie_prefix_ok(
    name: &str,
    secure: bool,
    trustworthy: bool,
    host_only: bool,
    has_domain_attr: bool,
    path_attr: Option<&str>,
) -> bool {
    let lower = name.to_ascii_lowercase();
    if lower.starts_with("__secure-") {
        return secure && trustworthy;
    }
    if lower.starts_with("__host-") {
        return secure && trustworthy && host_only && !has_domain_attr && path_attr == Some("/");
    }
    true
}

/// RFC 6265bis §5.6 step 5/21: a nameless cookie whose value starts with
/// `__Host-` or `__Secure-` (case-insensitive) must be rejected so insecure
/// origins cannot forge a prefix cookie on the wire (`Cookie: __Host-x=1`).
pub(super) fn nameless_prefix_forbidden(name: &str, value: &str) -> bool {
    if !name.is_empty() {
        return false;
    }
    let lower = value.trim_start().to_ascii_lowercase();
    lower.starts_with("__host-") || lower.starts_with("__secure-")
}

/// True when the origin Chromium would consider potentially trustworthy for
/// cookie purposes: HTTPS anywhere, or plain HTTP on a loopback host —
/// "localhost" (and its subdomains), 127.0.0.0/8, [::1], and IPv4-mapped
/// loopback (obscura#1107: Secure cookies are both set and sent over
/// http://localhost in Chrome; any other plain-HTTP host is refused).
/// IPv6 hosts arrive bracketed from `Url::host_str` serialization.
pub(super) fn is_trustworthy_origin(url: &Url) -> bool {
    if url.scheme() == "https" {
        return true;
    }
    if url.scheme() != "http" {
        return false;
    }
    let host = url.host_str().unwrap_or("");
    let h = host
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host);
    let h_nodot = h.trim_end_matches('.');
    if h_nodot.eq_ignore_ascii_case("localhost")
        || h_nodot.to_ascii_lowercase().ends_with(".localhost")
    {
        return true;
    }
    match h.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(v4)) => v4.is_loopback(),
        Ok(std::net::IpAddr::V6(v6)) => {
            v6.is_loopback() || matches!(v6.to_ipv4_mapped(), Some(v4) if v4.is_loopback())
        }
        Err(_) => false,
    }
}

/// Parse RFC 6265 §5.2.2 `Max-Age` attribute value into a unix expiry second.
/// Only optional leading `-` followed by ASCII digits is valid (rejects `+`);
/// positive overflow saturates to `u64::MAX` (later capped by 400-day ceiling)
/// and negative overflow expires immediately (`0`).
pub(super) fn parse_max_age_expires(raw: &str) -> Option<u64> {
    let raw = raw.trim();
    let digits = raw.strip_prefix('-').unwrap_or(raw);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    match raw.parse::<i64>() {
        Ok(secs) if secs <= 0 => Some(0),
        Ok(secs) => {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs();
            Some(now.saturating_add(secs as u64))
        }
        Err(_) if raw.starts_with('-') => Some(0),
        Err(_) => Some(u64::MAX),
    }
}

// RFC 6265 §5.1.3: the domain-match algorithm's suffix case applies only
// when "the string is a host name (i.e., not an IP address)". IPv6 hosts
// arrive bracketed from Url::host_str serialization, so strip the brackets
// before asking std.
fn is_ip_literal(host: &str) -> bool {
    let h = host
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host);
    h.parse::<std::net::IpAddr>().is_ok()
}

// Resolve the effective cookie domain per RFC 6265 5.3: a Domain attribute
// that is not a parent domain of the request host is ignored and the cookie
// falls back to host-only on the origin. Returns (domain, host_only).
pub(super) fn resolve_cookie_domain(
    origin_host: &str,
    domain_attr: Option<&str>,
) -> Option<(String, bool)> {
    let origin = origin_host.trim().trim_start_matches('.').to_lowercase();
    if origin.is_empty() {
        return None;
    }
    let dom = match domain_attr {
        None => return Some((origin, true)),
        Some(raw) => raw.to_lowercase(),
    };
    if dom.is_empty() || dom.starts_with('.') || dom.chars().any(char::is_whitespace) {
        return None;
    }
    // An IP-literal origin never widens (#68): suffix matching on the
    // string "192.168.1.100" would let Domain=168.1.100 scope a cookie
    // that domain_matches then sends to unrelated IPs like 10.168.1.100.
    // Per RFC 6265 §5.1.3 & §5.3 step 6, an explicit Domain attribute on an
    // IP host only matches if it equals the origin IP; any other Domain
    // attribute is rejected.
    if is_ip_literal(&origin) {
        return if origin == dom {
            Some((origin, true))
        } else {
            None
        };
    }
    // RFC 6265 §5.3 step 5: reject public-suffix supercookies (e.g. Domain=com,
    // Domain=co.uk, Domain=github.io) unless the origin host itself equals the
    // public suffix, in which case ignore Domain and anchor host-only.
    if crate::site::is_known_public_suffix(&dom) {
        return if origin == dom {
            Some((origin, true))
        } else {
            None
        };
    }
    // RFC 6265 §5.3 step 6: an explicit Domain attribute must domain-match
    // the request host; otherwise reject the cookie entirely.
    // Single-label `localhost` (without trailing dot) is a special non-PSL
    // domain (RFC 6761) whose explicit `Domain=localhost` / `Domain=.localhost`
    // scopes across `*.localhost` subdomains; trailing-dot `localhost.` stays
    // host-only.
    let allows_subdomains = dom.trim_end_matches('.').contains('.') || dom == "localhost";
    if allows_subdomains && (origin == dom || origin.ends_with(&format!(".{dom}"))) {
        Some((dom, false))
    } else if origin == dom {
        Some((origin, true))
    } else {
        None
    }
}

// RFC 6265 5.1.4 default-path: the directory of the request URI — everything
// up to but not including the right-most '/'. Using the full request path
// scopes a session cookie to the exact URL that set it, so a cookie set on
// /app/login would not match /app/dashboard.
pub fn default_cookie_path(request_path: &str) -> String {
    if !request_path.starts_with('/') {
        return "/".to_string();
    }
    match request_path.rfind('/') {
        Some(0) | None => "/".to_string(),
        Some(idx) => request_path[..idx].to_string(),
    }
}

// RFC 6265 5.1.4 path-match: bare starts_with over-matches sibling paths that
// share a string prefix (Path=/admin leaking to /administrator), so a prefix
// match must end on a '/' boundary.
pub(super) fn path_matches(request_path: &str, cookie_path: &str) -> bool {
    if request_path == cookie_path {
        return true;
    }
    if !request_path.starts_with(cookie_path) {
        return false;
    }
    cookie_path.ends_with('/') || request_path.as_bytes().get(cookie_path.len()) == Some(&b'/')
}

pub(super) fn domain_matches(host: &str, domain: &str) -> bool {
    // Avoid allocations on the hot path. Cookie lookup runs per fetch
    // (every subresource on a page) and walks every domain in the jar.
    // Previously this allocated 2 lowercase Strings + a "." prefix
    // per (host, domain) pair.
    let domain = domain.trim_start_matches('.');
    // IP literals never suffix-match (#68): a cookie stored for
    // 192.0.2.1 must not leak to a host whose string merely ends in
    // that suffix (10.192.0.2.1). RFC 6265 §5.1.3 domain-match for an
    // IP host is exact string identity.
    if is_ip_literal(host) || is_ip_literal(domain) {
        return host.eq_ignore_ascii_case(domain);
    }
    if host.len() < domain.len() {
        return false;
    }
    // Exact match (case-insensitive)
    if host.eq_ignore_ascii_case(domain) {
        return true;
    }
    // Suffix match with a '.' boundary: host = "sub.example.com",
    // domain = "example.com". The byte before the suffix in host
    // must be '.'.
    let prefix_len = host.len() - domain.len();
    if prefix_len < 1 {
        return false;
    }
    if !host.is_char_boundary(prefix_len) {
        return false;
    }
    if host.as_bytes()[prefix_len - 1] != b'.' {
        return false;
    }
    host[prefix_len..].eq_ignore_ascii_case(domain)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_cookie_attrs_enforces_domain_path_and_samesite_rules() {
        // Non-ASCII winning Path rejects the cookie; overridden non-ASCII Path succeeds.
        assert!(parse_cookie_attrs(Some("Path=/\u{00E9}"), "/a", false).is_none());
        let ok = parse_cookie_attrs(Some("Path=/\u{00E9}; Path=/ok"), "/a", false)
            .expect("later ASCII path overrides");
        assert_eq!(ok.path, "/ok");

        // HttpOnly from JS must be rejected; from HTTP allowed.
        assert!(parse_cookie_attrs(Some("HttpOnly"), "/", true).is_none());
        let http = parse_cookie_attrs(Some("HttpOnly; Secure; SameSite=none"), "/", false)
            .expect("http cookie");
        assert!(http.http_only);
        assert!(http.secure);
        assert_eq!(http.same_site, "None");

        // Single-dot Domain stays "." so domain resolution rejects it; empty Domain resets to host-only.
        let dot = parse_cookie_attrs(Some("Domain=."), "/", false).expect("parsed");
        assert_eq!(dot.domain_attr.as_deref(), Some("."));
        let reset =
            parse_cookie_attrs(Some("Domain=example.test; Domain="), "/", false).expect("reset");
        assert_eq!(reset.domain_attr, None);
    }
}
