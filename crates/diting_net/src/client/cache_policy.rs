//! Shared RFC 7234 / RFC 9111 HTTP cache policy primitives:
//! `Cache-Control` directive parsing, `Expires`/`Date`/`Age` freshness
//! computation, `Vary` snapshot & matching, conditional request detection,
//! validator extraction, and `304 Not Modified` header merging.
//!
//! Shared by both `diting_net::HttpCache` (shared context/subresource cache)
//! and `diting_js`'s Fetch §4.5 session cache so HTTP caching rules live once.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParsedCachePolicy {
    pub store: bool,
    pub requires_validation: bool,
    pub max_age_secs: Option<u64>,
    pub expires_secs: Option<u64>,
    pub date_secs: Option<u64>,
    pub age_secs: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VaryState {
    Star,
    Fields(Vec<(String, Option<String>)>),
}

impl VaryState {
    /// Snapshot a response's `Vary` header against the outbound request headers.
    pub fn from_headers(
        resp_headers: &HashMap<String, String>,
        req_headers: Option<&HashMap<String, String>>,
    ) -> Self {
        match parse_vary_header_names(resp_headers, None) {
            None => Self::Star,
            Some(names) => Self::Fields(snapshot_vary_headers(&names, req_headers)),
        }
    }

    pub fn matches(
        &self,
        req_headers: Option<&HashMap<String, String>>,
        empty_matches_missing: bool,
    ) -> bool {
        match self {
            Self::Star => false,
            Self::Fields(snapshot) => vary_matches(snapshot, req_headers, empty_matches_missing),
        }
    }
}

pub fn get_header_ci<'a>(headers: &'a HashMap<String, String>, target: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(target))
        .map(|(_, v)| v.as_str())
}

/// Deterministic 64-bit FNV-1a fingerprint of a raw `Cookie` header byte slice
/// (`None` when absent/blank), isolating credentialed vs uncredentialed and
/// rotated-cookie cache entries — including non-ASCII UTF-8 cookie values —
/// without retaining plaintext credentials.
pub fn cookie_fingerprint_bytes(raw: Option<&[u8]>) -> Option<u64> {
    let raw = raw?;
    let start = raw
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .unwrap_or(raw.len());
    let end = raw
        .iter()
        .rposition(|b| !b.is_ascii_whitespace())
        .map(|i| i + 1)
        .unwrap_or(start);
    let trimmed = &raw[start..end];
    if trimmed.is_empty() {
        return None;
    }
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in trimmed {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    Some(hash)
}

/// Deterministic 64-bit FNV-1a fingerprint of a raw `Cookie` header value
/// (`None` when absent/blank), isolating credentialed vs uncredentialed and
/// rotated-cookie cache entries without retaining plaintext credentials.
pub fn cookie_fingerprint_str(raw: Option<&str>) -> Option<u64> {
    cookie_fingerprint_bytes(raw.map(str::as_bytes))
}

/// 64-bit fingerprint of the outbound `Cookie` header in `req_headers`.
pub fn cookie_fingerprint(req_headers: Option<&HashMap<String, String>>) -> Option<u64> {
    cookie_fingerprint_str(req_headers.and_then(|h| get_header_ci(h, "cookie")))
}

pub fn split_outside_quotes(value: &str, sep: char) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut in_quotes = false;
    let mut escaped = false;
    for (idx, ch) in value.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if in_quotes && ch == '\\' {
            escaped = true;
            continue;
        }
        if ch == '"' {
            in_quotes = !in_quotes;
            continue;
        }
        if !in_quotes && ch == sep {
            out.push(&value[start..idx]);
            start = idx + ch.len_utf8();
        }
    }
    out.push(&value[start..]);
    out
}

fn unquote_param(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if let Some(rest) = raw.strip_prefix('"') {
        let inner = rest.strip_suffix('"')?;
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                out.push(chars.next()?);
            } else {
                out.push(c);
            }
        }
        Some(out)
    } else {
        Some(raw.to_string())
    }
}

/// Parse response caching headers (`Cache-Control`, `Pragma`, `Expires`,
/// `Date`, `Age`). When `shared_cache` is true (RFC 9111 shared cache),
/// `private` and response `Pragma: no-cache` forbid storing and invalid
/// `max-age`/`Expires` conservatively resolve to `0`; when false (private
/// Fetch browser cache), `private` responses remain storable.
pub fn parse_response_cache_policy(
    headers: &HashMap<String, String>,
    shared_cache: bool,
) -> ParsedCachePolicy {
    let mut store = true;
    let mut requires_validation = false;
    let mut max_age_secs = None;
    let mut expires_secs = None;
    let mut date_secs = None;
    let mut age_secs = 0u64;

    for (name, value) in headers {
        if name.eq_ignore_ascii_case("cache-control") {
            for directive in split_outside_quotes(value, ',').into_iter().map(str::trim) {
                if directive.is_empty() {
                    continue;
                }
                let (d_name, d_val) = match directive.split_once('=') {
                    Some((n, v)) => (n.trim(), Some(v.trim())),
                    None => (directive, None),
                };
                if d_name.eq_ignore_ascii_case("no-store")
                    || (shared_cache && d_name.eq_ignore_ascii_case("private"))
                {
                    store = false;
                } else if d_name.eq_ignore_ascii_case("no-cache") {
                    requires_validation = true;
                } else if d_name.eq_ignore_ascii_case("max-age") {
                    if let Some(raw) = d_val {
                        let parsed = unquote_param(raw).and_then(|u| u.parse::<u64>().ok());
                        let secs = if shared_cache {
                            Some(parsed.unwrap_or(0))
                        } else {
                            parsed
                        };
                        if let Some(secs) = secs {
                            max_age_secs =
                                Some(max_age_secs.map_or(secs, |prev: u64| prev.min(secs)));
                        }
                    }
                }
            }
        } else if shared_cache && name.eq_ignore_ascii_case("pragma") {
            if split_outside_quotes(value, ',')
                .into_iter()
                .map(str::trim)
                .any(|d| d.eq_ignore_ascii_case("no-cache"))
            {
                store = false;
            }
        } else if name.eq_ignore_ascii_case("expires") {
            let parsed = diting_env::http_date::parse_http_date(value.trim());
            expires_secs = if shared_cache {
                Some(parsed.unwrap_or(0))
            } else {
                parsed
            };
        } else if name.eq_ignore_ascii_case("date") {
            if let Some(ts) = diting_env::http_date::parse_http_date(value.trim()) {
                date_secs = Some(ts);
            }
        } else if name.eq_ignore_ascii_case("age") {
            for part in value.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                if part.bytes().all(|b| b.is_ascii_digit()) {
                    // RFC 9111 §1.2.2: overflowing delta-seconds MUST saturate to
                    // the maximum representable value rather than falling back to 0.
                    let parsed = part.parse::<u64>().unwrap_or(u64::MAX);
                    age_secs = age_secs.max(parsed);
                }
            }
        }
    }

    ParsedCachePolicy {
        store,
        requires_validation,
        max_age_secs,
        expires_secs,
        date_secs,
        age_secs,
    }
}

/// Compute when a cached representation becomes stale from its parsed policy.
pub fn compute_expires_at(
    policy: &ParsedCachePolicy,
    now: Instant,
    now_unix: u64,
    max_ttl_secs: Option<u64>,
    use_apparent_age: bool,
) -> Option<Instant> {
    if policy.requires_validation {
        return None;
    }
    let lifetime = if let Some(max_age) = policy.max_age_secs {
        max_age
    } else {
        let exp_secs = policy.expires_secs?;
        let base_secs = policy.date_secs.unwrap_or(now_unix);
        exp_secs.checked_sub(base_secs).filter(|&l| l > 0)?
    };
    let apparent_age = if use_apparent_age {
        policy
            .date_secs
            .map(|d| now_unix.saturating_sub(d))
            .unwrap_or(0)
    } else {
        0
    };
    let resp_age = apparent_age.max(policy.age_secs);
    let fresh_secs = lifetime.saturating_sub(resp_age);
    if fresh_secs == 0 {
        return None;
    }
    let capped = max_ttl_secs.map_or(fresh_secs, |cap| fresh_secs.min(cap));
    Some(now + Duration::from_secs(capped))
}

/// Parse normalized lowercase `Vary` header field names. Returns `None` on
/// `Vary: *` or when the number of distinct headers exceeds `max_headers`.
pub fn parse_vary_header_names(
    headers: &HashMap<String, String>,
    max_headers: Option<usize>,
) -> Option<Vec<String>> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for (name, value) in headers {
        if !name.eq_ignore_ascii_case("vary") {
            continue;
        }
        for raw in value.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            if raw == "*" {
                return None;
            }
            let lower = raw.to_ascii_lowercase();
            if seen.insert(lower.clone()) {
                if max_headers.is_some_and(|cap| out.len() >= cap) {
                    return None;
                }
                out.push(lower);
            }
        }
    }
    Some(out)
}

pub fn snapshot_vary_headers(
    vary_names: &[String],
    req_headers: Option<&HashMap<String, String>>,
) -> Vec<(String, Option<String>)> {
    vary_names
        .iter()
        .map(|name| {
            let val = req_headers.and_then(|h| get_header_ci(h, name).map(str::to_string));
            (name.clone(), val)
        })
        .collect()
}

pub fn vary_matches(
    snapshot: &[(String, Option<String>)],
    req_headers: Option<&HashMap<String, String>>,
    empty_matches_missing: bool,
) -> bool {
    snapshot.iter().all(|(name, expected)| {
        let actual = req_headers.and_then(|h| get_header_ci(h, name));
        if empty_matches_missing {
            expected.as_deref().unwrap_or("") == actual.unwrap_or("")
        } else {
            expected.as_deref().map(str::trim) == actual.map(str::trim)
        }
    })
}

pub fn extract_validators(headers: &HashMap<String, String>) -> Vec<(&'static str, String)> {
    let mut out = Vec::new();
    if let Some(etag) = get_header_ci(headers, "etag")
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        out.push(("if-none-match", etag.to_string()));
    }
    if let Some(lm) = get_header_ci(headers, "last-modified")
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        out.push(("if-modified-since", lm.to_string()));
    }
    out
}

pub fn has_conditional_request_header(headers: &HashMap<String, String>) -> bool {
    headers.keys().any(|k| {
        k.eq_ignore_ascii_case("if-modified-since")
            || k.eq_ignore_ascii_case("if-none-match")
            || k.eq_ignore_ascii_case("if-unmodified-since")
            || k.eq_ignore_ascii_case("if-match")
            || k.eq_ignore_ascii_case("if-range")
    })
}

pub fn request_cc_forbids_storage(value: &str) -> bool {
    split_outside_quotes(value, ',')
        .into_iter()
        .map(str::trim)
        .any(|d| {
            d.split_once('=')
                .map(|(n, _)| n.trim())
                .unwrap_or(d)
                .eq_ignore_ascii_case("no-store")
        })
}

pub fn request_forbids_cache_lookup(req_headers: Option<&HashMap<String, String>>) -> bool {
    let Some(headers) = req_headers else {
        return false;
    };
    if has_conditional_request_header(headers) {
        return true;
    }
    request_forbids_cache_storage(Some(headers))
}

pub fn request_forbids_cache_storage(req_headers: Option<&HashMap<String, String>>) -> bool {
    let Some(headers) = req_headers else {
        return false;
    };
    for (k, v) in headers {
        if k.eq_ignore_ascii_case("authorization")
            || k.eq_ignore_ascii_case("proxy-authorization")
            || k.eq_ignore_ascii_case("range")
        {
            return true;
        }
        if k.eq_ignore_ascii_case("cache-control") && request_cc_forbids_storage(v) {
            return true;
        }
    }
    false
}

pub fn request_requires_validation(req_headers: Option<&HashMap<String, String>>) -> bool {
    let Some(headers) = req_headers else {
        return false;
    };
    for (k, v) in headers {
        if k.eq_ignore_ascii_case("cache-control") {
            let needs = split_outside_quotes(v, ',')
                .into_iter()
                .map(str::trim)
                .any(|d| {
                    let (n, val) = match d.split_once('=') {
                        Some((n, val)) => (n.trim(), unquote_param(val)),
                        None => (d, None),
                    };
                    n.eq_ignore_ascii_case("no-cache")
                        || (n.eq_ignore_ascii_case("max-age") && val.as_deref() == Some("0"))
                });
            if needs {
                return true;
            }
        } else if k.eq_ignore_ascii_case("pragma")
            && split_outside_quotes(v, ',')
                .into_iter()
                .map(str::trim)
                .any(|d| d.eq_ignore_ascii_case("no-cache"))
        {
            return true;
        }
    }
    false
}

/// Merge a `304 Not Modified` response's headers onto a cached response's
/// headers per RFC 9111 §3.2 / RFC 7234 §4.3.4, stripping hop-by-hop headers,
/// `Content-Length`, and `Set-Cookie`.
pub fn merge_not_modified_headers(
    cached_headers: &HashMap<String, String>,
    not_modified_headers: &HashMap<String, String>,
) -> HashMap<String, String> {
    let mut merged = cached_headers.clone();
    let nominated: HashSet<String> = not_modified_headers
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case("connection"))
        .flat_map(|(_, v)| v.split(','))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase)
        .collect();
    for (name, value) in not_modified_headers {
        let lower = name.to_ascii_lowercase();
        if nominated.contains(&lower)
            || matches!(
                lower.as_str(),
                "content-length"
                    | "connection"
                    | "keep-alive"
                    | "proxy-authenticate"
                    | "proxy-authorization"
                    | "te"
                    | "trailer"
                    | "transfer-encoding"
                    | "upgrade"
                    | "set-cookie"
            )
        {
            continue;
        }
        if let Some(existing_key) = merged
            .keys()
            .find(|k| k.eq_ignore_ascii_case(name))
            .cloned()
        {
            merged.insert(existing_key, value.clone());
        } else {
            merged.insert(lower, value.clone());
        }
    }
    merged
}
