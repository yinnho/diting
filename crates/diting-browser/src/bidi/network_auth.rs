//! Pure W3C WebDriver BiDi HTTP status-text, auth-challenge, resource-type,
//! and request-cookie projection helpers split from `network_extra.rs` to keep
//! production modules well under the 1,500-line cap.
//!
//! Loaded from `network.rs` via `#[path = "network_auth.rs"]`.

use std::collections::{HashMap, HashSet};
use std::time::{SystemTime, UNIX_EPOCH};

use diting::diting_net::CookieJar;
use diting::diting_net::cookies::{CookieInfo, domain_matches_host};
use serde_json::{Value, json};
use url::Url;

/// Map an HTTP status code to its RFC 9110 / WPT canonical reason phrase.
pub(crate) fn canonical_status_text(status: u16) -> &'static str {
    if status == 203 {
        return "Non-Authoritative Information";
    }
    axum::http::StatusCode::from_u16(status)
        .ok()
        .and_then(|s| s.canonical_reason())
        .unwrap_or("")
}

/// Map Diting's `resource_type` string to W3C BiDi `RequestData`'s
/// `(destination, initiatorType)` pair.
pub(crate) fn resource_type_dest_and_initiator(rt: &str) -> (&'static str, Option<&'static str>) {
    match rt {
        "Document" => ("document", None),
        "Script" => ("script", Some("script")),
        "Stylesheet" => ("style", Some("link")),
        "Image" => ("image", Some("img")),
        "Font" => ("font", Some("css")),
        "Media" => ("video", Some("video")),
        "TextTrack" => ("track", Some("track")),
        "Fetch" => ("", Some("fetch")),
        "XHR" => ("", Some("xmlhttprequest")),
        "Manifest" => ("manifest", Some("link")),
        "Iframe" | "SubDocument" => ("iframe", Some("iframe")),
        _ => ("", None),
    }
}

/// Split a combined `WWW-Authenticate` or `Proxy-Authenticate` header string
/// into individual challenge strings, respecting quoted strings and params.
pub(crate) fn split_auth_header_values(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in raw.lines().map(str::trim).filter(|s| !s.is_empty()) {
        let bytes = line.as_bytes();
        let (mut start, mut in_quotes, mut escaped) = (0usize, false, false);
        for (i, &b) in bytes.iter().enumerate() {
            if in_quotes {
                if escaped {
                    escaped = false;
                } else if b == b'\\' {
                    escaped = true;
                } else if b == b'"' {
                    in_quotes = false;
                }
            } else if b == b'"' {
                in_quotes = true;
            } else if b == b',' && starts_with_auth_scheme(line[i + 1..].trim_start()) {
                let seg = line[start..i].trim();
                if !seg.is_empty() {
                    out.push(seg.to_string());
                }
                start = i + 1;
            }
        }
        let tail = line[start..].trim();
        if !tail.is_empty() {
            out.push(tail.to_string());
        }
    }
    out
}

fn is_token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || "!#$%&'*+-.^_`|~".contains(c)
}

fn starts_with_auth_scheme(rest: &str) -> bool {
    let tok_end = rest
        .char_indices()
        .find(|(_, c)| !is_token_char(*c))
        .map_or(rest.len(), |(i, _)| i);
    if tok_end == 0 {
        return false;
    }
    let after = &rest[tok_end..];
    after.is_empty()
        || (!after.trim_start_matches([' ', '\t']).starts_with('=')
            && after.starts_with([' ', '\t']))
}

/// Parse `WWW-Authenticate` (401) or `Proxy-Authenticate` (407) headers into
/// W3C BiDi `network.AuthChallenge` objects (`{ scheme, realm }`).
pub(crate) fn parse_auth_challenges(status: u16, headers: &HashMap<String, String>) -> Vec<Value> {
    let target = match status {
        401 => "www-authenticate",
        407 => "proxy-authenticate",
        _ => return Vec::new(),
    };
    let mut challenges = Vec::new();
    for (k, v) in headers {
        if !k.eq_ignore_ascii_case(target) {
            continue;
        }
        for seg in split_auth_header_values(v) {
            let mut parts = seg.splitn(2, |c: char| c.is_ascii_whitespace());
            let scheme = parts.next().unwrap_or("").trim();
            if !scheme.is_empty() {
                let realm =
                    extract_auth_realm(parts.next().unwrap_or("").trim()).unwrap_or_default();
                challenges.push(json!({ "scheme": scheme, "realm": realm }));
            }
        }
    }
    challenges
}

fn extract_auth_realm(params: &str) -> Option<String> {
    let bytes = params.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && matches!(bytes[i], b' ' | b'\t' | b',') {
            i += 1;
        }
        let ks = i;
        while i < bytes.len() && !matches!(bytes[i], b'=' | b',' | b' ' | b'\t') {
            i += 1;
        }
        let key = &params[ks..i];
        while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'=' {
            while i < bytes.len() && bytes[i] != b',' {
                i += 1;
            }
            continue;
        }
        i += 1;
        while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
            i += 1;
        }
        let val = if i < bytes.len() && bytes[i] == b'"' {
            i += 1;
            let (mut out, mut esc) = (String::new(), false);
            while i < bytes.len() {
                let c = params[i..].chars().next()?;
                i += c.len_utf8();
                if esc {
                    out.push(c);
                    esc = false;
                } else if c == '\\' {
                    esc = true;
                } else if c == '"' {
                    break;
                } else {
                    out.push(c);
                }
            }
            out
        } else {
            let vs = i;
            while i < bytes.len() && !matches!(bytes[i], b',' | b' ' | b'\t') {
                i += 1;
            }
            params[vs..i].to_string()
        };
        if key.eq_ignore_ascii_case("realm") {
            return Some(val);
        }
    }
    None
}

fn cookie_path_matches(req_path: &str, cookie_path: &str) -> bool {
    let cp = if cookie_path.is_empty() {
        "/"
    } else {
        cookie_path
    };
    req_path == cp
        || (req_path.starts_with(cp)
            && (cp.ends_with('/') || req_path.as_bytes().get(cp.len()) == Some(&b'/')))
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn cookie_expiry_secs(c: &CookieInfo) -> Option<u64> {
    c.expires_f64
        .filter(|t| t.is_finite() && *t > 0.0)
        .map(|t| t.floor() as u64)
        .or_else(|| c.expires.filter(|&t| t > 0).map(|t| t as u64))
}

fn cookie_info_to_bidi_json(c: &CookieInfo) -> Value {
    let path = if c.path.is_empty() {
        "/"
    } else {
        c.path.as_str()
    };
    let same_site = if c.same_site.eq_ignore_ascii_case("strict") {
        "strict"
    } else if c.same_site.eq_ignore_ascii_case("none") {
        "none"
    } else {
        "lax"
    };
    let mut obj = json!({
        "name": c.name,
        "value": { "type": "string", "value": c.value },
        "domain": c.domain,
        "path": path,
        "size": c.name.len() + c.value.len(),
        "httpOnly": c.http_only,
        "secure": c.secure,
        "sameSite": same_site,
    });
    if let Some(exp) = cookie_expiry_secs(c) {
        obj["expiry"] = json!(exp);
    }
    obj
}

/// Build the W3C BiDi `request.cookies` array for `raw_url` from outbound
/// `Cookie` header names cross-referenced against `jar` (or directly from `jar`
/// when `fallback_to_jar` is true at `beforeRequestSent` pause time).
pub(crate) fn build_request_cookies_with_override(
    raw_url: &str,
    headers: &HashMap<String, String>,
    jar: Option<&CookieJar>,
    fallback_to_jar: bool,
    cookie_override: Option<&HashSet<String>>,
) -> Vec<Value> {
    let (Some(jar), Ok(u)) = (jar, Url::parse(raw_url)) else {
        return Vec::new();
    };
    let Some(host) = u.host_str() else {
        return Vec::new();
    };
    let cookie_hdr = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("cookie"))
        .map(|(_, v)| v.as_str());
    let header_names: Option<HashSet<String>> = if let Some(ov) = cookie_override {
        Some(ov.clone())
    } else {
        match cookie_hdr {
            Some(raw) => Some(
                raw.split(';')
                    .filter_map(|p| p.trim().split_once('=').map(|(n, _)| n.trim()))
                    .filter(|n| !n.is_empty())
                    .map(str::to_string)
                    .collect(),
            ),
            None if fallback_to_jar => None,
            None => return Vec::new(),
        }
    };
    let (now, is_https, req_path) = (
        now_secs(),
        u.scheme().eq_ignore_ascii_case("https"),
        u.path(),
    );
    let mut matched: Vec<CookieInfo> = jar
        .get_all_cookies()
        .into_iter()
        .filter(|c| {
            let host_ok = if c.host_only == Some(true) {
                host.eq_ignore_ascii_case(c.domain.trim_start_matches('.'))
            } else {
                domain_matches_host(host, &c.domain)
            };
            host_ok
                && (!c.secure || is_https)
                && cookie_path_matches(req_path, &c.path)
                && cookie_expiry_secs(c).is_none_or(|e| e > now)
                && header_names.as_ref().is_none_or(|ns| ns.contains(&c.name))
        })
        .collect();
    matched.sort_by(|a, b| {
        a.name
            .cmp(&b.name)
            .then_with(|| a.domain.cmp(&b.domain))
            .then_with(|| a.path.cmp(&b.path))
    });
    matched.iter().map(cookie_info_to_bidi_json).collect()
}
