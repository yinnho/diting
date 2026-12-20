//! Per-session RFC 7234 / Fetch §4.5 in-memory HTTP response cache.
//!
//! Stores GET responses (200 and cacheable 301/302/307/308 redirects) keyed by
//! `(page_origin, url)` so `Request.cache` modes (`default`, `no-store`,
//! `reload`, `no-cache`, `force-cache`, `only-if-cached`) and conditional
//! `If-None-Match` / `If-Modified-Since` 304 revalidation work across `fetch()`
//! and `XMLHttpRequest` within a session.

use std::collections::HashMap;
use std::time::Instant;

use diting_net::cache_policy::{
    compute_expires_at, has_conditional_request_header, merge_not_modified_headers,
    parse_response_cache_policy, request_requires_validation, VaryState,
};

use super::fetch_ops::fetch_ops_preload::header_present;
pub(crate) use diting_net::cache_policy::get_header_ci as find_header_ci;

const MAX_CACHE_ENTRIES: usize = 256;
const MAX_CACHE_TOTAL_BYTES: usize = 4 * 1024 * 1024;
const MAX_CACHE_ENTRY_BYTES: usize = 2 * 1024 * 1024;
/// Tighter live budget for per-realm `JsState.http_cache` (larger GET responses
/// already ride the shared `HttpClient.http_cache` in `default` mode, avoiding
/// double-buffering megabyte bundles).
pub(crate) const SESSION_JS_CACHE_TOTAL_BYTES: usize = 1024 * 1024;
pub(crate) const SESSION_JS_CACHE_ENTRY_BYTES: usize = 256 * 1024;
pub(crate) const IDLE_JS_CACHE_TOTAL_BYTES: usize = 256 * 1024;
pub(crate) const IDLE_JS_CACHE_ENTRY_BYTES: usize = 128 * 1024;

#[derive(Clone, Debug)]
pub(crate) struct HttpCacheEntry {
    pub(crate) status: u16,
    pub(crate) status_text: String,
    pub(crate) headers: HashMap<String, String>,
    pub(crate) body: Vec<u8>,
    pub(crate) encoded_body_size: usize,
    pub(crate) content_encoding: String,
    pub(crate) etag: Option<String>,
    pub(crate) last_modified: Option<String>,
    vary: VaryState,
    stored_at: Instant,
    fresh_until: Option<Instant>,
    pub(crate) tao_passed: bool,
    pub(crate) next_hop_protocol: String,
}

impl HttpCacheEntry {
    pub(crate) fn is_fresh(&self) -> bool {
        self.fresh_until.is_some_and(|until| Instant::now() < until)
    }

    pub(crate) fn vary_matches(&self, req_headers: &HashMap<String, String>) -> bool {
        self.vary.matches(Some(req_headers), true)
    }
}

#[derive(Clone, Debug)]
pub(crate) enum CacheLookup {
    Hit(HttpCacheEntry),
    Revalidate {
        entry: HttpCacheEntry,
        add_max_age_zero: bool,
    },
    Miss {
        add_no_cache_headers: bool,
    },
    OnlyIfCachedMiss,
}

pub(crate) struct HttpCache {
    entries: HashMap<(String, String, Option<u64>), HttpCacheEntry>,
    total_bytes: usize,
    max_total_bytes: usize,
    max_entry_bytes: usize,
}

impl Default for HttpCache {
    fn default() -> Self {
        Self::new()
    }
}

impl HttpCache {
    pub(crate) fn new() -> Self {
        Self::with_limits(MAX_CACHE_TOTAL_BYTES, MAX_CACHE_ENTRY_BYTES)
    }

    pub(crate) fn with_limits(max_total_bytes: usize, max_entry_bytes: usize) -> Self {
        Self {
            entries: HashMap::new(),
            total_bytes: 0,
            max_total_bytes,
            max_entry_bytes,
        }
    }

    pub(crate) fn for_session() -> Self {
        Self::with_limits(SESSION_JS_CACHE_TOTAL_BYTES, SESSION_JS_CACHE_ENTRY_BYTES)
    }

    pub(crate) fn clear(&mut self) {
        self.entries.clear();
        self.entries.shrink_to_fit();
        self.total_bytes = 0;
    }

    /// Idle-shrink trim: evict expired validatorless entries and entries whose
    /// body exceeds `max_entry_bytes`, then evict oldest entries until
    /// `total_bytes <= max_total_bytes`, and shrink map capacity.
    pub(crate) fn trim_idle(&mut self, max_total_bytes: usize, max_entry_bytes: usize) {
        if self.entries.is_empty() {
            if self.entries.capacity() > 0 {
                self.entries.shrink_to_fit();
            }
            return;
        }
        let mut retained_bytes = 0usize;
        self.entries.retain(|_, e| {
            let alive = e.is_fresh() || e.etag.is_some() || e.last_modified.is_some();
            let keep = alive && e.body.len() <= max_entry_bytes;
            if keep {
                retained_bytes = retained_bytes.saturating_add(e.body.len());
            }
            keep
        });
        self.total_bytes = retained_bytes;
        self.evict_oldest_until(usize::MAX, max_total_bytes);
        self.entries.shrink_to_fit();
    }

    fn evict_oldest_until(&mut self, max_entries: usize, max_total_bytes: usize) {
        while self.entries.len() >= max_entries || self.total_bytes > max_total_bytes {
            let Some(oldest_key) = self
                .entries
                .iter()
                .min_by_key(|(_, e)| e.stored_at)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            if let Some(evicted) = self.entries.remove(&oldest_key) {
                self.total_bytes = self.total_bytes.saturating_sub(evicted.body.len());
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn lookup(
        &self,
        origin: &str,
        url: &str,
        cookie_fp: Option<u64>,
        method: &str,
        effective_mode: &str,
        req_headers: &HashMap<String, String>,
        cache_disabled: bool,
    ) -> CacheLookup {
        if cache_disabled || !method.eq_ignore_ascii_case("GET") {
            if effective_mode == "only-if-cached" {
                return CacheLookup::OnlyIfCachedMiss;
            }
            return CacheLookup::Miss {
                add_no_cache_headers: matches!(effective_mode, "no-store" | "reload"),
            };
        }
        let key = (origin.to_string(), url.to_string(), cookie_fp);
        let cached = self.entries.get(&key);
        match effective_mode {
            "no-store" | "reload" => CacheLookup::Miss {
                add_no_cache_headers: true,
            },
            "no-cache" => match cached {
                Some(entry) => CacheLookup::Revalidate {
                    entry: entry.clone(),
                    add_max_age_zero: true,
                },
                None => CacheLookup::Miss {
                    add_no_cache_headers: true,
                },
            },
            "force-cache" => match cached {
                Some(entry) if entry.vary_matches(req_headers) => CacheLookup::Hit(entry.clone()),
                Some(entry) => CacheLookup::Revalidate {
                    entry: entry.clone(),
                    add_max_age_zero: false,
                },
                None => CacheLookup::Miss {
                    add_no_cache_headers: false,
                },
            },
            "only-if-cached" => match cached {
                Some(entry) if entry.vary_matches(req_headers) => CacheLookup::Hit(entry.clone()),
                _ => CacheLookup::OnlyIfCachedMiss,
            },
            _ => match cached {
                Some(entry) => {
                    if !entry.vary_matches(req_headers)
                        || request_requires_validation(Some(req_headers))
                    {
                        CacheLookup::Revalidate {
                            entry: entry.clone(),
                            add_max_age_zero: false,
                        }
                    } else if entry.is_fresh() {
                        CacheLookup::Hit(entry.clone())
                    } else {
                        CacheLookup::Revalidate {
                            entry: entry.clone(),
                            add_max_age_zero: false,
                        }
                    }
                }
                None => CacheLookup::Miss {
                    add_no_cache_headers: false,
                },
            },
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn store(
        &mut self,
        origin: &str,
        url: &str,
        cookie_fp: Option<u64>,
        method: &str,
        effective_mode: &str,
        status: u16,
        status_text: &str,
        resp_headers: &HashMap<String, String>,
        req_headers: &HashMap<String, String>,
        body: &[u8],
        encoded_body_size: usize,
        content_encoding: &str,
        tao_passed: bool,
        next_hop_protocol: &str,
    ) {
        if !should_store_response(effective_mode, method, status, resp_headers) {
            return;
        }
        if body.len() > self.max_entry_bytes || body.len() > self.max_total_bytes {
            return;
        }
        let now = Instant::now();
        let policy = parse_response_cache_policy(resp_headers, false);
        let fresh_until = compute_expires_at(
            &policy,
            now,
            diting_env::http_date::unix_now_secs(),
            None,
            false,
        );
        let entry = HttpCacheEntry {
            status,
            status_text: status_text.to_string(),
            headers: resp_headers.clone(),
            body: body.to_vec(),
            encoded_body_size,
            content_encoding: content_encoding.to_string(),
            etag: find_header_ci(resp_headers, "etag").map(str::to_string),
            last_modified: find_header_ci(resp_headers, "last-modified").map(str::to_string),
            vary: VaryState::from_headers(resp_headers, Some(req_headers)),
            stored_at: now,
            fresh_until,
            tao_passed,
            next_hop_protocol: next_hop_protocol.to_string(),
        };
        self.insert_entry((origin.to_string(), url.to_string(), cookie_fp), entry);
    }

    #[allow(clippy::too_many_arguments)] // RFC 7234 §4.3.4 304 revalidation merge inputs
    pub(crate) fn merge_304(
        &mut self,
        origin: &str,
        url: &str,
        cookie_fp: Option<u64>,
        base: &HttpCacheEntry,
        resp_headers: &HashMap<String, String>,
        req_headers: &HashMap<String, String>,
        tao_passed: bool,
        next_hop_protocol: &str,
    ) -> HttpCacheEntry {
        let mut merged = base.clone();
        merged.headers = merge_not_modified_headers(&merged.headers, resp_headers);
        let now = Instant::now();
        let policy = parse_response_cache_policy(&merged.headers, false);
        merged.etag = find_header_ci(&merged.headers, "etag").map(str::to_string);
        merged.last_modified = find_header_ci(&merged.headers, "last-modified").map(str::to_string);
        merged.vary = VaryState::from_headers(&merged.headers, Some(req_headers));
        merged.stored_at = now;
        merged.fresh_until = compute_expires_at(
            &policy,
            now,
            diting_env::http_date::unix_now_secs(),
            None,
            false,
        );
        merged.tao_passed = tao_passed;
        if !next_hop_protocol.is_empty() {
            merged.next_hop_protocol = next_hop_protocol.to_string();
        }
        if policy.store {
            self.insert_entry(
                (origin.to_string(), url.to_string(), cookie_fp),
                merged.clone(),
            );
        }
        merged
    }

    fn insert_entry(&mut self, key: (String, String, Option<u64>), entry: HttpCacheEntry) {
        let new_len = entry.body.len();
        if let Some(old) = self.entries.remove(&key) {
            self.total_bytes = self.total_bytes.saturating_sub(old.body.len());
        }
        self.evict_oldest_until(
            MAX_CACHE_ENTRIES,
            self.max_total_bytes.saturating_sub(new_len),
        );
        self.total_bytes = self.total_bytes.saturating_add(new_len);
        self.entries.insert(key, entry);
    }
}

pub(crate) fn effective_cache_mode<'a>(
    raw_mode: &'a str,
    custom_headers: &HashMap<String, String>,
) -> &'a str {
    let mode = if raw_mode.is_empty() {
        "default"
    } else {
        raw_mode
    };
    if mode == "default" && has_conditional_request_header(custom_headers) {
        "no-store"
    } else {
        mode
    }
}

pub(crate) fn apply_request_cache_headers(
    hop_headers: &mut HashMap<String, String>,
    lookup: &CacheLookup,
) {
    match lookup {
        CacheLookup::Revalidate {
            entry,
            add_max_age_zero,
        } => {
            if let Some(ref etag) = entry.etag {
                if !header_present(hop_headers, "if-none-match") {
                    hop_headers.insert("If-None-Match".to_string(), etag.clone());
                }
            } else if let Some(ref lm) = entry.last_modified {
                if !header_present(hop_headers, "if-modified-since") {
                    hop_headers.insert("If-Modified-Since".to_string(), lm.clone());
                }
            }
            if *add_max_age_zero && !header_present(hop_headers, "cache-control") {
                hop_headers.insert("Cache-Control".to_string(), "max-age=0".to_string());
            }
        }
        CacheLookup::Miss {
            add_no_cache_headers: true,
        } => {
            if !header_present(hop_headers, "pragma") {
                hop_headers.insert("Pragma".to_string(), "no-cache".to_string());
            }
            if !header_present(hop_headers, "cache-control") {
                hop_headers.insert("Cache-Control".to_string(), "no-cache".to_string());
            }
        }
        _ => {}
    }
}

pub(crate) fn should_store_response(
    effective_mode: &str,
    method: &str,
    status: u16,
    resp_headers: &HashMap<String, String>,
) -> bool {
    if effective_mode == "no-store" || !method.eq_ignore_ascii_case("GET") {
        return false;
    }
    if !parse_response_cache_policy(resp_headers, false).store {
        return false;
    }
    let cacheable_status = status == 200
        || (matches!(status, 301 | 302 | 307 | 308)
            && find_header_ci(resp_headers, "location").is_some());
    if !cacheable_status {
        return false;
    }
    find_header_ci(resp_headers, "cache-control").is_some()
        || find_header_ci(resp_headers, "expires").is_some()
        || find_header_ci(resp_headers, "etag").is_some()
        || find_header_ci(resp_headers, "last-modified").is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn js_http_cache_enforces_4mib_total_byte_cap() {
        let mut cache = HttpCache::new();
        let mut resp_headers = HashMap::new();
        resp_headers.insert("cache-control".to_string(), "max-age=600".to_string());
        let req_headers = HashMap::new();
        let payload = vec![b'x'; 1_500_000];

        for i in 0..4 {
            let url = format!("https://app.example.test/asset-{i}.js");
            cache.store(
                "https://app.example.test",
                &url,
                None,
                "GET",
                "default",
                200,
                "OK",
                &resp_headers,
                &req_headers,
                &payload,
                payload.len(),
                "",
                true,
                "h2",
            );
            assert!(
                cache.total_bytes <= MAX_CACHE_TOTAL_BYTES,
                "JS HttpCache exceeded 4 MiB cap: {}",
                cache.total_bytes
            );
        }
        assert_eq!(MAX_CACHE_TOTAL_BYTES, 4 * 1024 * 1024);
        assert_eq!(cache.entries.len(), 2);
        assert!(matches!(
            cache.lookup(
                "https://app.example.test",
                "https://app.example.test/asset-3.js",
                None,
                "GET",
                "default",
                &req_headers,
                false,
            ),
            CacheLookup::Hit(_)
        ));

        // Single entry > MAX_CACHE_ENTRY_BYTES (2 MiB) is skipped without evicting live entries.
        let oversized = vec![b'z'; MAX_CACHE_ENTRY_BYTES + 1];
        cache.store(
            "https://app.example.test",
            "https://app.example.test/huge.bin",
            None,
            "GET",
            "default",
            200,
            "OK",
            &resp_headers,
            &req_headers,
            &oversized,
            oversized.len(),
            "",
            true,
            "h2",
        );
        assert_eq!(cache.entries.len(), 2);
    }

    #[test]
    fn js_http_cache_trim_idle_and_clear_reclaim_memory() {
        let mut cache = HttpCache::for_session();
        let mut resp_headers = HashMap::new();
        resp_headers.insert("cache-control".to_string(), "max-age=600".to_string());
        let req_headers = HashMap::new();

        // Entries > SESSION_JS_CACHE_ENTRY_BYTES (256 KiB) are skipped in session mode.
        let huge = vec![b'h'; SESSION_JS_CACHE_ENTRY_BYTES + 1];
        cache.store(
            "https://app.example.test",
            "https://app.example.test/huge.js",
            None,
            "GET",
            "default",
            200,
            "OK",
            &resp_headers,
            &req_headers,
            &huge,
            huge.len(),
            "",
            true,
            "h2",
        );
        assert!(cache.entries.is_empty());

        // Medium (200 KiB) + small (16 KiB) both store during active load.
        let med = vec![b'm'; 200 * 1024];
        let small = vec![b's'; 16 * 1024];
        cache.store(
            "https://app.example.test",
            "https://app.example.test/med.js",
            None,
            "GET",
            "default",
            200,
            "OK",
            &resp_headers,
            &req_headers,
            &med,
            med.len(),
            "",
            true,
            "h2",
        );
        cache.store(
            "https://app.example.test",
            "https://app.example.test/small.json",
            None,
            "GET",
            "default",
            200,
            "OK",
            &resp_headers,
            &req_headers,
            &small,
            small.len(),
            "",
            true,
            "h2",
        );
        assert_eq!(cache.entries.len(), 2);

        // Idle trim evicts > 128 KiB entries and keeps small ones.
        cache.trim_idle(IDLE_JS_CACHE_TOTAL_BYTES, IDLE_JS_CACHE_ENTRY_BYTES);
        assert_eq!(cache.entries.len(), 1);
        assert!(matches!(
            cache.lookup(
                "https://app.example.test",
                "https://app.example.test/med.js",
                None,
                "GET",
                "default",
                &req_headers,
                false,
            ),
            CacheLookup::Miss { .. }
        ));
        assert!(matches!(
            cache.lookup(
                "https://app.example.test",
                "https://app.example.test/small.json",
                None,
                "GET",
                "default",
                &req_headers,
                false,
            ),
            CacheLookup::Hit(_)
        ));

        // clear() drops entries and shrinks map capacity.
        cache.clear();
        assert_eq!(cache.total_bytes, 0);
        assert_eq!(cache.entries.capacity(), 0);
    }

    #[test]
    fn wave_c2_js_http_cache_isolates_cookie_fingerprints() {
        let mut cache = HttpCache::new();
        let mut resp_headers = HashMap::new();
        resp_headers.insert("cache-control".to_string(), "max-age=600".to_string());
        let req_headers = HashMap::new();
        let fp_alice = diting_net::cache_policy::cookie_fingerprint_str(Some("sid=alice"));
        let fp_bob = diting_net::cache_policy::cookie_fingerprint_str(Some("sid=bob"));
        assert_ne!(fp_alice, fp_bob);

        cache.store(
            "https://app.example.test",
            "https://app.example.test/api/me",
            fp_alice,
            "GET",
            "default",
            200,
            "OK",
            &resp_headers,
            &req_headers,
            b"alice-data",
            10,
            "",
            true,
            "h2",
        );
        // Same cookie hits.
        assert!(matches!(
            cache.lookup(
                "https://app.example.test",
                "https://app.example.test/api/me",
                fp_alice,
                "GET",
                "default",
                &req_headers,
                false,
            ),
            CacheLookup::Hit(e) if e.body == b"alice-data"
        ));
        // Different cookie or uncredentialed request MUST miss (never cross-contaminate).
        assert!(matches!(
            cache.lookup(
                "https://app.example.test",
                "https://app.example.test/api/me",
                fp_bob,
                "GET",
                "default",
                &req_headers,
                false,
            ),
            CacheLookup::Miss { .. }
        ));
        assert!(matches!(
            cache.lookup(
                "https://app.example.test",
                "https://app.example.test/api/me",
                None,
                "GET",
                "default",
                &req_headers,
                false,
            ),
            CacheLookup::Miss { .. }
        ));
    }
}
