use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use super::{HttpClient, ResourceType, Response};

const MAX_ENTRIES: usize = 256;
const MAX_VARIANTS_PER_URL: usize = 4;
const MAX_TOTAL_BYTES: usize = 16 * 1024 * 1024;
const MAX_ENTRY_BYTES: usize = 2 * 1024 * 1024;
const MAX_TTL_SECS: u64 = 86_400;

struct CachedEntry {
    response: Response,
    expires_at: Option<Instant>,
    body_len: usize,
    /// Normalized lowercase `Vary` header names paired with the outbound request's
    /// header value (if present) that produced this representation.
    vary_snapshot: Vec<(String, Option<String>)>,
}

pub(crate) enum CacheLookup {
    Miss,
    Fresh(Response),
    Revalidate {
        cached: Response,
        validators: Vec<(&'static str, String)>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ParsedCachePolicy {
    store: bool,
    requires_validation: bool,
    max_age_secs: Option<u64>,
    expires_secs: Option<u64>,
    date_secs: Option<u64>,
    age_secs: u64,
}

/// Bounded in-memory HTTP GET response cache supporting `Cache-Control`,
/// `Pragma: no-cache`, `Set-Cookie` exclusion, `Expires`/`Date`/`Age` freshness,
/// `Vary` header matching (`Vary: *` rejection), and `ETag`/`Last-Modified`
/// conditional `304 Not Modified` revalidation.
pub struct HttpCache {
    total_bytes: AtomicUsize,
    entry_count: AtomicUsize,
    entries: Mutex<HashMap<String, Vec<CachedEntry>>>,
}

impl Default for HttpCache {
    fn default() -> Self {
        Self::new()
    }
}

impl HttpCache {
    pub fn new() -> Self {
        Self {
            total_bytes: AtomicUsize::new(0),
            entry_count: AtomicUsize::new(0),
            entries: Mutex::new(HashMap::new()),
        }
    }

    pub(crate) fn get(&self, url: &str) -> Option<Response> {
        match self.lookup(url, None) {
            CacheLookup::Fresh(resp) => Some(resp),
            _ => None,
        }
    }

    pub(crate) fn lookup(
        &self,
        url: &str,
        req_headers: Option<&HashMap<String, String>>,
    ) -> CacheLookup {
        if request_forbids_cache_lookup(req_headers) {
            return CacheLookup::Miss;
        }
        let force_validate = request_requires_validation(req_headers);
        let mut map = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = Instant::now();
        let Some(variants) = map.get_mut(url) else {
            return CacheLookup::Miss;
        };
        let Some(idx) = variants.iter().position(|entry| {
            vary_matches(&entry.vary_snapshot, req_headers)
                && cors_origin_compatible(&entry.response, req_headers)
        }) else {
            return CacheLookup::Miss;
        };
        if !force_validate && variants[idx].expires_at.is_some_and(|exp| now < exp) {
            let mut resp = variants[idx].response.clone();
            resp.from_cache = true;
            return CacheLookup::Fresh(resp);
        }
        let validators = extract_validators(&variants[idx].response.headers);
        if !validators.is_empty() {
            return CacheLookup::Revalidate {
                cached: variants[idx].response.clone(),
                validators,
            };
        }
        let removed = variants.remove(idx);
        self.total_bytes
            .fetch_sub(removed.body_len, Ordering::Relaxed);
        self.entry_count.fetch_sub(1, Ordering::Relaxed);
        if variants.is_empty() {
            map.remove(url);
        }
        CacheLookup::Miss
    }

    pub(crate) fn maybe_store_with_req(
        &self,
        url: &str,
        req_headers: Option<&HashMap<String, String>>,
        response: &Response,
    ) {
        if request_forbids_cache_storage(req_headers) {
            return;
        }
        if !(200..300).contains(&response.status)
            || !response.redirected_from.is_empty()
            || response.body.len() > MAX_ENTRY_BYTES
            || get_header_ci(&response.headers, "set-cookie").is_some()
        {
            return;
        }
        let Some(vary_names) = parse_vary_header_names(&response.headers) else {
            return;
        };
        let policy = parse_response_cache_policy(&response.headers);
        if !policy.store {
            return;
        }
        let now_unix = unix_now_secs();
        let expires_at = compute_expires_at(&policy, now_unix);
        let has_validators = !extract_validators(&response.headers).is_empty();
        if expires_at.is_none() && !has_validators {
            return;
        }

        let eff_req = req_headers.or({
            if response.request_headers.is_empty() {
                None
            } else {
                Some(&response.request_headers)
            }
        });
        // If Vary names headers but we have no request header snapshot to key on,
        // skip storing rather than poisoning mismatched future requests.
        if !vary_names.is_empty() && eff_req.is_none() {
            return;
        }
        let vary_snapshot: Vec<(String, Option<String>)> = vary_names
            .into_iter()
            .map(|name| {
                let val = eff_req.and_then(|h| get_header_ci(h, &name).map(str::to_string));
                (name, val)
            })
            .collect();

        let body_len = response.body.len();
        let mut map = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        let req_origin = eff_req
            .and_then(|h| get_header_ci(h, "origin"))
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(variants) = map.get_mut(url) {
            if let Some(pos) = variants.iter().position(|e| {
                e.vary_snapshot == vary_snapshot
                    && get_header_ci(&e.response.request_headers, "origin")
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        == req_origin
            }) {
                let prev = variants.remove(pos);
                self.total_bytes.fetch_sub(prev.body_len, Ordering::Relaxed);
                self.entry_count.fetch_sub(1, Ordering::Relaxed);
            } else if variants.len() >= MAX_VARIANTS_PER_URL {
                let evicted = variants.remove(0);
                self.total_bytes
                    .fetch_sub(evicted.body_len, Ordering::Relaxed);
                self.entry_count.fetch_sub(1, Ordering::Relaxed);
            }
        }

        if self.entry_count.load(Ordering::Relaxed) >= MAX_ENTRIES
            || self.total_bytes.load(Ordering::Relaxed) + body_len > MAX_TOTAL_BYTES
        {
            let now = Instant::now();
            map.retain(|_, variants| {
                variants.retain(|v| {
                    let keep = v.expires_at.is_some_and(|exp| now < exp);
                    if !keep {
                        self.total_bytes.fetch_sub(v.body_len, Ordering::Relaxed);
                        self.entry_count.fetch_sub(1, Ordering::Relaxed);
                    }
                    keep
                });
                !variants.is_empty()
            });
            if self.entry_count.load(Ordering::Relaxed) >= MAX_ENTRIES
                || self.total_bytes.load(Ordering::Relaxed) + body_len > MAX_TOTAL_BYTES
            {
                map.clear();
                self.total_bytes.store(0, Ordering::Relaxed);
                self.entry_count.store(0, Ordering::Relaxed);
            }
        }

        let mut stored = response.clone();
        stored.from_cache = false;
        if let Some(origin) = req_origin {
            if get_header_ci(&stored.request_headers, "origin").is_none() {
                stored
                    .request_headers
                    .insert("origin".to_string(), origin.to_string());
            }
        }
        map.entry(url.to_string()).or_default().push(CachedEntry {
            response: stored,
            expires_at,
            body_len,
            vary_snapshot,
        });
        self.total_bytes.fetch_add(body_len, Ordering::Relaxed);
        self.entry_count.fetch_add(1, Ordering::Relaxed);
    }

    fn evict_matching_variant(&self, url: &str, req_headers: Option<&HashMap<String, String>>) {
        let mut map = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(variants) = map.get_mut(url) else {
            return;
        };
        if let Some(idx) = variants.iter().position(|entry| {
            vary_matches(&entry.vary_snapshot, req_headers)
                && cors_origin_compatible(&entry.response, req_headers)
        }) {
            let removed = variants.remove(idx);
            self.total_bytes
                .fetch_sub(removed.body_len, Ordering::Relaxed);
            self.entry_count.fetch_sub(1, Ordering::Relaxed);
            if variants.is_empty() {
                map.remove(url);
            }
        }
    }

    pub(crate) fn fulfill_not_modified(
        &self,
        url: &str,
        req_headers: Option<&HashMap<String, String>>,
        mut cached: Response,
        not_modified_headers: &HashMap<String, String>,
        wire_request_headers: HashMap<String, String>,
    ) -> Response {
        // Inspect the incoming 304 for `Set-Cookie` BEFORE `merge_not_modified_headers`
        // strips it, so 304 responses mutating session state always evict the entry.
        let nm_sets_cookie = get_header_ci(not_modified_headers, "set-cookie").is_some();
        cached.headers = merge_not_modified_headers(&cached.headers, not_modified_headers);
        if !wire_request_headers.is_empty() {
            cached.request_headers = wire_request_headers;
        }
        let policy = parse_response_cache_policy(&cached.headers);
        let vary_ok = parse_vary_header_names(&cached.headers).is_some();
        if !policy.store
            || !vary_ok
            || nm_sets_cookie
            || get_header_ci(&cached.headers, "set-cookie").is_some()
        {
            self.evict_matching_variant(url, req_headers);
        } else {
            self.maybe_store_with_req(url, req_headers, &cached);
        }
        cached.from_cache = true;
        cached
            .request_headers
            .insert("__diting_raw_status".to_string(), "304".to_string());
        if let Ok(raw_json) = serde_json::to_string(not_modified_headers) {
            cached
                .request_headers
                .insert("__diting_raw_resp_headers".to_string(), raw_json);
        }
        cached
    }
}

impl HttpClient {
    /// Replace this client's shared context HTTP cache while keeping its page-local memory cache.
    pub fn set_shared_http_cache(&mut self, cache: Arc<HttpCache>) {
        self.http_cache = cache;
    }

    pub fn set_cache_disabled(&self, disabled: bool) {
        self.cache_disabled.store(disabled, Ordering::Relaxed);
    }

    pub(super) fn is_cache_disabled(&self) -> bool {
        self.cache_disabled.load(Ordering::Relaxed)
    }

    pub(super) fn cache_lookup(
        &self,
        url: &str,
        req_headers: Option<&HashMap<String, String>>,
        resource_type: ResourceType,
    ) -> CacheLookup {
        if self.is_cache_disabled() {
            return CacheLookup::Miss;
        }
        if resource_type != ResourceType::Document {
            if let CacheLookup::Fresh(resp) = self.memory_cache.lookup(url, req_headers) {
                return CacheLookup::Fresh(resp);
            }
        }
        let lookup = self.http_cache.lookup(url, req_headers);
        if let CacheLookup::Fresh(ref resp) = lookup {
            if resource_type != ResourceType::Document {
                self.memory_cache
                    .maybe_store_with_req(url, req_headers, resp);
            }
        }
        lookup
    }

    pub(super) fn cache_store(
        &self,
        url: &str,
        req_headers: Option<&HashMap<String, String>>,
        response: &Response,
        resource_type: ResourceType,
    ) {
        self.http_cache
            .maybe_store_with_req(url, req_headers, response);
        if resource_type != ResourceType::Document {
            self.memory_cache
                .maybe_store_with_req(url, req_headers, response);
        }
    }

    pub(super) fn cache_fulfill_not_modified(
        &self,
        url: &str,
        req_headers: Option<&HashMap<String, String>>,
        cached: Response,
        not_modified_headers: &HashMap<String, String>,
        wire_request_headers: HashMap<String, String>,
        resource_type: ResourceType,
    ) -> Response {
        let merged = self.http_cache.fulfill_not_modified(
            url,
            req_headers,
            cached,
            not_modified_headers,
            wire_request_headers,
        );
        if resource_type != ResourceType::Document {
            let policy = parse_response_cache_policy(&merged.headers);
            let vary_ok = parse_vary_header_names(&merged.headers).is_some();
            if !policy.store
                || !vary_ok
                || get_header_ci(not_modified_headers, "set-cookie").is_some()
            {
                self.memory_cache.evict_matching_variant(url, req_headers);
            } else {
                self.memory_cache
                    .maybe_store_with_req(url, req_headers, &merged);
            }
        }
        merged
    }

    pub fn cache_get(&self, url: &str) -> Option<Response> {
        if self.is_cache_disabled() {
            return None;
        }
        self.memory_cache
            .get(url)
            .or_else(|| self.http_cache.get(url))
    }
}

fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn get_header_ci<'a>(headers: &'a HashMap<String, String>, target: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(target))
        .map(|(_, v)| v.as_str())
}

fn split_outside_quotes(value: &str, sep: char) -> Vec<&str> {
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

fn parse_response_cache_policy(headers: &HashMap<String, String>) -> ParsedCachePolicy {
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
                if d_name.eq_ignore_ascii_case("no-store") || d_name.eq_ignore_ascii_case("private")
                {
                    store = false;
                } else if d_name.eq_ignore_ascii_case("no-cache") {
                    requires_validation = true;
                } else if d_name.eq_ignore_ascii_case("max-age") {
                    if let Some(raw) = d_val {
                        match unquote_param(raw).and_then(|u| u.parse::<u64>().ok()) {
                            Some(secs) => max_age_secs = Some(secs),
                            None => max_age_secs = Some(0),
                        }
                    }
                }
            }
        } else if name.eq_ignore_ascii_case("pragma") {
            if split_outside_quotes(value, ',')
                .into_iter()
                .map(str::trim)
                .any(|d| d.eq_ignore_ascii_case("no-cache"))
            {
                store = false;
            }
        } else if name.eq_ignore_ascii_case("expires") {
            expires_secs = Some(crate::cookies::parse_http_date(value.trim()).unwrap_or(0));
        } else if name.eq_ignore_ascii_case("date") {
            if let Ok(ts) = crate::cookies::parse_http_date(value.trim()) {
                date_secs = Some(ts);
            }
        } else if name.eq_ignore_ascii_case("age") {
            let trimmed = value.trim();
            if !trimmed.is_empty() && trimmed.bytes().all(|b| b.is_ascii_digit()) {
                // RFC 9111 §1.2.2: overflowing delta-seconds MUST saturate to
                // the maximum representable value rather than falling back to 0.
                age_secs = trimmed.parse::<u64>().unwrap_or(u64::MAX);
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

fn compute_expires_at(policy: &ParsedCachePolicy, now_unix: u64) -> Option<Instant> {
    if policy.requires_validation {
        return None;
    }
    if let Some(max_age) = policy.max_age_secs {
        let apparent_age = policy
            .date_secs
            .map(|d| now_unix.saturating_sub(d))
            .unwrap_or(0);
        let resp_age = apparent_age.max(policy.age_secs);
        let fresh_secs = max_age.saturating_sub(resp_age);
        if fresh_secs == 0 {
            return None;
        }
        return Some(Instant::now() + Duration::from_secs(fresh_secs.min(MAX_TTL_SECS)));
    }
    if let Some(exp_secs) = policy.expires_secs {
        let base_secs = policy.date_secs.unwrap_or(now_unix);
        if exp_secs <= base_secs {
            return None;
        }
        let lifetime = exp_secs - base_secs;
        let apparent_age = policy
            .date_secs
            .map(|d| now_unix.saturating_sub(d))
            .unwrap_or(0);
        let resp_age = apparent_age.max(policy.age_secs);
        let fresh_secs = lifetime.saturating_sub(resp_age);
        if fresh_secs == 0 {
            return None;
        }
        return Some(Instant::now() + Duration::from_secs(fresh_secs.min(MAX_TTL_SECS)));
    }
    None
}

fn parse_vary_header_names(headers: &HashMap<String, String>) -> Option<Vec<String>> {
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
                out.push(lower);
            }
        }
    }
    Some(out)
}

fn vary_matches(
    snapshot: &[(String, Option<String>)],
    req_headers: Option<&HashMap<String, String>>,
) -> bool {
    snapshot.iter().all(|(name, expected)| {
        let actual = req_headers.and_then(|h| get_header_ci(h, name));
        expected.as_deref().map(str::trim) == actual.map(str::trim)
    })
}

/// Prevent a cached `no-cors` (no `Origin`) or different-origin representation
/// from satisfying a CORS request even when the origin server omitted
/// `Vary: Origin`, so the browser re-fetches with `Origin:` and gets `ACAO`.
fn cors_origin_compatible(
    cached: &Response,
    req_headers: Option<&HashMap<String, String>>,
) -> bool {
    let Some(req_origin) = req_headers
        .and_then(|h| get_header_ci(h, "origin"))
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return true;
    };
    let cached_origin = get_header_ci(&cached.request_headers, "origin")
        .map(str::trim)
        .filter(|s| !s.is_empty());
    cached_origin == Some(req_origin)
}

fn extract_validators(headers: &HashMap<String, String>) -> Vec<(&'static str, String)> {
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

fn request_forbids_cache_lookup(req_headers: Option<&HashMap<String, String>>) -> bool {
    let Some(headers) = req_headers else {
        return false;
    };
    for (k, v) in headers {
        if k.eq_ignore_ascii_case("authorization")
            || k.eq_ignore_ascii_case("range")
            || k.eq_ignore_ascii_case("if-none-match")
            || k.eq_ignore_ascii_case("if-modified-since")
        {
            return true;
        }
        if k.eq_ignore_ascii_case("cache-control") && request_cc_forbids_storage(v) {
            return true;
        }
    }
    false
}

fn request_forbids_cache_storage(req_headers: Option<&HashMap<String, String>>) -> bool {
    let Some(headers) = req_headers else {
        return false;
    };
    for (k, v) in headers {
        if k.eq_ignore_ascii_case("authorization") || k.eq_ignore_ascii_case("range") {
            return true;
        }
        if k.eq_ignore_ascii_case("cache-control") && request_cc_forbids_storage(v) {
            return true;
        }
    }
    false
}

fn request_cc_forbids_storage(value: &str) -> bool {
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

fn request_requires_validation(req_headers: Option<&HashMap<String, String>>) -> bool {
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

pub(crate) fn merge_not_modified_headers(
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
        if let Some((existing_key, _)) = merged
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(k, v)| (k.clone(), v.clone()))
        {
            merged.insert(existing_key, value.clone());
        } else {
            merged.insert(lower, value.clone());
        }
    }
    merged
}

#[cfg(test)]
mod tests {
    use super::*;
    use url::Url;

    fn make_resp(url: &str, headers: &[(&str, &str)], body: &[u8]) -> Response {
        let mut h = HashMap::new();
        for (k, v) in headers {
            h.insert(k.to_ascii_lowercase(), (*v).to_string());
        }
        Response {
            url: Url::parse(url).unwrap(),
            status: 200,
            headers: h,
            body: body.to_vec(),
            redirected_from: Vec::new(),
            redirect_hops: Vec::new(),
            request_headers: HashMap::new(),
            from_cache: false,
            via_proxy: false,
        }
    }

    #[test]
    fn round21_cache_set_cookie_pragma_private_vary_expires_and_304_merge() {
        let cache = HttpCache::new();
        let u = "https://cdn.example.com/asset.js";

        // 1. Set-Cookie, Cache-Control: private / no-store, Pragma: no-cache, Vary: * never store.
        for bad_hdrs in [
            &[("cache-control", "max-age=600"), ("set-cookie", "sid=1")][..],
            &[(
                "cache-control",
                "max-age=600, private=\"Set-Cookie, X-Auth\"",
            )][..],
            &[("cache-control", "max-age=600"), ("pragma", "no-cache")][..],
            &[("cache-control", "max-age=600"), ("vary", "*")][..],
        ] {
            cache.maybe_store_with_req(u, None, &make_resp(u, bad_hdrs, b"secret"));
            assert!(matches!(cache.lookup(u, None), CacheLookup::Miss));
        }

        // Quoted extension containing "no-store" does NOT block caching.
        cache.maybe_store_with_req(
            u,
            None,
            &make_resp(
                u,
                &[("cache-control", "max-age=600, ext=\"x, no-store, y\"")],
                b"quoted-ok",
            ),
        );
        assert!(matches!(cache.lookup(u, None), CacheLookup::Fresh(r) if r.body == b"quoted-ok"));

        // 2. Expires + Date + Age fallback when max-age is absent.
        let u_exp = "https://cdn.example.com/expires.js";
        cache.maybe_store_with_req(
            u_exp,
            None,
            &make_resp(
                u_exp,
                &[
                    ("date", "Thu, 01 Jan 2099 00:00:00 GMT"),
                    ("expires", "Thu, 01 Jan 2099 01:00:00 GMT"),
                    ("age", "60"),
                ],
                b"from-expires",
            ),
        );
        assert!(
            matches!(cache.lookup(u_exp, None), CacheLookup::Fresh(r) if r.body == b"from-expires")
        );

        // 3. Vary matching separates representations by outbound request headers.
        let u_vary = "https://cdn.example.com/i18n.json";
        let mut req_en = HashMap::new();
        req_en.insert("accept-language".to_string(), "en-US".to_string());
        let mut req_zh = HashMap::new();
        req_zh.insert("accept-language".to_string(), "zh-CN".to_string());
        cache.maybe_store_with_req(
            u_vary,
            Some(&req_en),
            &make_resp(
                u_vary,
                &[
                    ("cache-control", "max-age=600"),
                    ("vary", "Accept-Language"),
                ],
                b"hello",
            ),
        );
        cache.maybe_store_with_req(
            u_vary,
            Some(&req_zh),
            &make_resp(
                u_vary,
                &[
                    ("cache-control", "max-age=600"),
                    ("vary", "Accept-Language"),
                ],
                b"nihao",
            ),
        );
        assert!(
            matches!(cache.lookup(u_vary, Some(&req_en)), CacheLookup::Fresh(r) if r.body == b"hello")
        );
        assert!(
            matches!(cache.lookup(u_vary, Some(&req_zh)), CacheLookup::Fresh(r) if r.body == b"nihao")
        );

        // 4. Cache-Control: no-cache + ETag/Last-Modified triggers Revalidate, then 304 merges.
        let u_reval = "https://cdn.example.com/data.json";
        cache.maybe_store_with_req(
            u_reval,
            Some(&req_en),
            &make_resp(
                u_reval,
                &[
                    ("cache-control", "no-cache"),
                    ("etag", "\"v1\""),
                    ("last-modified", "Wed, 01 Jan 2025 00:00:00 GMT"),
                    ("content-type", "application/json"),
                ],
                b"{\"v\":1}",
            ),
        );
        let CacheLookup::Revalidate { cached, validators } = cache.lookup(u_reval, Some(&req_en))
        else {
            panic!("expected Revalidate lookup");
        };
        assert!(validators.contains(&("if-none-match", "\"v1\"".to_string())));
        assert!(validators.contains(&(
            "if-modified-since",
            "Wed, 01 Jan 2025 00:00:00 GMT".to_string()
        )));

        let mut nm_hdrs = HashMap::new();
        nm_hdrs.insert("cache-control".to_string(), "max-age=300".to_string());
        nm_hdrs.insert("etag".to_string(), "\"v2\"".to_string());
        nm_hdrs.insert("connection".to_string(), "x-hop-temp".to_string());
        nm_hdrs.insert("x-hop-temp".to_string(), "drop-me".to_string());
        let merged =
            cache.fulfill_not_modified(u_reval, Some(&req_en), cached, &nm_hdrs, req_en.clone());
        assert!(merged.from_cache);
        assert_eq!(
            merged
                .request_headers
                .get("__diting_raw_status")
                .map(String::as_str),
            Some("304")
        );
        assert!(merged
            .request_headers
            .contains_key("__diting_raw_resp_headers"));
        assert_eq!(merged.body, b"{\"v\":1}");
        assert_eq!(
            merged.headers.get("etag").map(String::as_str),
            Some("\"v2\"")
        );
        assert!(!merged.headers.contains_key("x-hop-temp"));
        // Subsequent lookup is now Fresh thanks to the 304's max-age=300,
        // and the stored entry does not leak internal raw-304 markers.
        assert!(
            matches!(cache.lookup(u_reval, Some(&req_en)), CacheLookup::Fresh(r) if r.body == b"{\"v\":1}" && !r.request_headers.contains_key("__diting_raw_status"))
        );

        // 5. A cached no-cors representation (no Origin header) must never
        // satisfy a subsequent CORS request carrying Origin even if the server
        // omitted Vary: Origin, and both variants can coexist in the cache.
        let u_cors = "https://cdn.example.com/bundle.js";
        let req_nocors = HashMap::new();
        let mut req_cors = HashMap::new();
        req_cors.insert("origin".to_string(), "https://app.example.com".to_string());

        let resp_nocors = make_resp(u_cors, &[("cache-control", "max-age=600")], b"nocors");
        cache.maybe_store_with_req(u_cors, Some(&req_nocors), &resp_nocors);
        assert!(matches!(
            cache.lookup(u_cors, Some(&req_cors)),
            CacheLookup::Miss
        ));

        let mut resp_cors = make_resp(
            u_cors,
            &[
                ("cache-control", "max-age=600"),
                ("access-control-allow-origin", "https://app.example.com"),
            ],
            b"cors",
        );
        resp_cors.request_headers = req_cors.clone();
        cache.maybe_store_with_req(u_cors, Some(&req_cors), &resp_cors);
        assert!(matches!(
            cache.lookup(u_cors, Some(&req_cors)),
            CacheLookup::Fresh(r) if r.body == b"cors"
        ));
        assert!(matches!(
            cache.lookup(u_cors, Some(&req_nocors)),
            CacheLookup::Fresh(r) if r.body == b"nocors"
        ));
    }

    #[test]
    fn round33_cache_expires_apparent_age_304_nostore_eviction_and_cors_origin_record() {
        let cache = HttpCache::new();

        // 1. Historical Date/Expires already in the past must compute apparent_age
        // per RFC 9111 §4.2.3 and NOT be cached as fresh.
        let u_old = "https://cdn.example.com/expired-2020.js";
        cache.maybe_store_with_req(
            u_old,
            None,
            &make_resp(
                u_old,
                &[
                    ("date", "Wed, 01 Jan 2020 00:00:00 GMT"),
                    ("expires", "Thu, 02 Jan 2020 00:00:00 GMT"),
                ],
                b"ancient",
            ),
        );
        assert!(matches!(cache.lookup(u_old, None), CacheLookup::Miss));

        // 2. A 304 response carrying Cache-Control: no-store must evict the stale
        // cached representation rather than leaving it parked in the cache.
        let u_evict = "https://cdn.example.com/revoked.json";
        cache.maybe_store_with_req(
            u_evict,
            None,
            &make_resp(
                u_evict,
                &[("cache-control", "no-cache"), ("etag", "\"v1\"")],
                b"secret-v1",
            ),
        );
        let cached = match cache.lookup(u_evict, None) {
            CacheLookup::Revalidate { cached, .. } => cached,
            _ => panic!("expected Revalidate before 304 no-store"),
        };
        let mut nm_nostore = HashMap::new();
        nm_nostore.insert("cache-control".to_string(), "no-store".to_string());
        let _ = cache.fulfill_not_modified(u_evict, None, cached, &nm_nostore, HashMap::new());
        assert!(matches!(cache.lookup(u_evict, None), CacheLookup::Miss));

        // 3. Storing with req_headers containing Origin records Origin even when
        // response.request_headers was initially empty.
        let u_origin = "https://api.example.com/cors-data";
        let mut req_a = HashMap::new();
        req_a.insert("origin".to_string(), "https://a.example".to_string());
        let mut req_b = HashMap::new();
        req_b.insert("origin".to_string(), "https://b.example".to_string());
        let resp_a = make_resp(
            u_origin,
            &[
                ("cache-control", "max-age=600"),
                ("access-control-allow-origin", "https://a.example"),
            ],
            b"for-a",
        );
        cache.maybe_store_with_req(u_origin, Some(&req_a), &resp_a);
        assert!(
            matches!(cache.lookup(u_origin, Some(&req_a)), CacheLookup::Fresh(r) if r.body == b"for-a")
        );
        assert!(matches!(
            cache.lookup(u_origin, Some(&req_b)),
            CacheLookup::Miss
        ));
    }

    #[test]
    fn round60_304_set_cookie_evicts_both_caches_and_age_overflow_saturates() {
        // 1. Overflowing Age header must saturate to u64::MAX (never fall back to 0).
        let mut hdrs = HashMap::new();
        hdrs.insert("cache-control".to_string(), "max-age=3600".to_string());
        hdrs.insert(
            "age".to_string(),
            "999999999999999999999999999999999".to_string(),
        );
        let pol = parse_response_cache_policy(&hdrs);
        assert_eq!(pol.age_secs, u64::MAX);

        // 2. 304 carrying Set-Cookie must evict BOTH http_cache and memory_cache.
        let client = HttpClient::new();
        let u = "https://cdn.example.com/asset.js";
        let resp = make_resp(
            u,
            &[("cache-control", "no-cache"), ("etag", "\"v1\"")],
            b"console.log(1)",
        );
        client.cache_store(u, None, &resp, ResourceType::Script);
        let cached = match client.http_cache.lookup(u, None) {
            CacheLookup::Revalidate { cached, .. } => cached,
            _ => panic!("expected Revalidate"),
        };
        let mut nm_sc = HashMap::new();
        nm_sc.insert("set-cookie".to_string(), "sid=rotated; Path=/".to_string());
        let _ = client.cache_fulfill_not_modified(
            u,
            None,
            cached,
            &nm_sc,
            HashMap::new(),
            ResourceType::Script,
        );
        assert!(matches!(
            client.http_cache.lookup(u, None),
            CacheLookup::Miss
        ));
        assert!(matches!(
            client.memory_cache.lookup(u, None),
            CacheLookup::Miss
        ));
    }
}
