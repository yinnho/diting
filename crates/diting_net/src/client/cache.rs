use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use super::cache_fetch::FetchResponseMeta;
use super::cache_policy::{
    self, ParsedCachePolicy, compute_expires_at as compute_policy_expires_at, extract_validators,
    get_header_ci, merge_not_modified_headers, request_forbids_cache_lookup,
    request_forbids_cache_storage, request_requires_validation, snapshot_vary_headers,
    vary_matches,
};
use super::{HttpClient, ResourceType, Response};

pub(super) const MAX_ENTRIES: usize = 512;
pub(super) const MAX_VARIANTS_PER_URL: usize = 4;
const MAX_TOTAL_BYTES: usize = 24 * 1024 * 1024;
const MAX_ENTRY_BYTES: usize = 4 * 1024 * 1024;
/// Tighter live limits for standalone single-tab `HttpClient` instances (where
/// `memory_cache` aliases `http_cache` and is not shared across tabs).
const STANDALONE_MAX_TOTAL_BYTES: usize = 8 * 1024 * 1024;
const STANDALONE_MAX_ENTRY_BYTES: usize = 2 * 1024 * 1024;
/// Tighter limits for the per-tab `memory_cache` when a shared context cache is attached.
const MEMORY_CACHE_MAX_TOTAL_BYTES: usize = 1024 * 1024;
const MEMORY_CACHE_MAX_ENTRY_BYTES: usize = 256 * 1024;
/// Idle shrink budgets (`HttpClient::trim_caches_idle`).
const IDLE_STANDALONE_MAX_TOTAL_BYTES: usize = 512 * 1024;
const IDLE_SHARED_MEM_MAX_TOTAL_BYTES: usize = 256 * 1024;
const IDLE_MAX_ENTRY_BYTES: usize = 128 * 1024;
const MAX_TTL_SECS: u64 = 86_400;
const MAX_VARY_HEADERS: usize = 16;

pub(super) struct CachedEntry {
    pub(super) response: Arc<Response>,
    pub(super) expires_at: Option<Instant>,
    pub(super) entry_bytes: usize,
    /// Normalized lowercase `Vary` header names paired with the outbound request's
    /// header value (if present) that produced this representation.
    pub(super) vary_snapshot: Vec<(String, Option<String>)>,
    /// True when a Fetch private entry carried `Vary: *` (never matches fresh
    /// hits, kept only for explicit conditional revalidation).
    pub(super) vary_star: bool,
    /// 64-bit fingerprint of the outbound `Cookie` header (`None` when absent),
    /// isolating credentialed vs uncredentialed/rotated-cookie variants even
    /// when servers omit `Vary: Cookie`.
    pub(super) cookie_fingerprint: Option<u64>,
    pub(super) stored_at: Instant,
    pub(super) fetch_meta: Option<FetchResponseMeta>,
}

impl CachedEntry {
    fn matches_request(
        &self,
        req_cookie_fp: Option<u64>,
        req_headers: Option<&HashMap<String, String>>,
    ) -> bool {
        self.cookie_fingerprint == req_cookie_fp
            && !self.vary_star
            && vary_matches(&self.vary_snapshot, req_headers, false)
            && cors_origin_compatible(&self.response, req_headers)
    }

    fn is_alive(&self, now: Instant) -> bool {
        self.expires_at.is_some_and(|exp| now < exp)
            || !extract_validators(&self.response.headers).is_empty()
    }
}

use super::cache_policy::cookie_fingerprint;

pub(super) fn compute_entry_bytes(
    url: &str,
    resp: &Response,
    vary: &[(String, Option<String>)],
) -> usize {
    let hdr_bytes: usize = resp
        .headers
        .iter()
        .chain(resp.request_headers.iter())
        .map(|(k, v)| k.len() + v.len())
        .sum();
    let vary_bytes: usize = vary
        .iter()
        .map(|(k, v)| k.len() + v.as_ref().map_or(0, String::len))
        .sum();
    url.len()
        .saturating_add(resp.body.len())
        .saturating_add(hdr_bytes)
        .saturating_add(vary_bytes)
}

pub(crate) enum CacheLookup {
    Miss,
    Fresh(Response),
    Revalidate {
        cached: Response,
        validators: Vec<(&'static str, String)>,
    },
}

/// Bounded in-memory HTTP GET response cache supporting `Cache-Control`,
/// `Pragma: no-cache`, `Set-Cookie` exclusion, `Expires`/`Date`/`Age` freshness,
/// `Vary` header matching (`Vary: *` rejection), and `ETag`/`Last-Modified`
/// conditional `304 Not Modified` revalidation.
pub struct HttpCache {
    pub(super) total_bytes: AtomicUsize,
    pub(super) entry_count: AtomicUsize,
    pub(super) entries: Mutex<HashMap<String, Vec<CachedEntry>>>,
    pub(super) max_total_bytes: usize,
    pub(super) max_entry_bytes: usize,
}

impl Default for HttpCache {
    fn default() -> Self {
        Self::new()
    }
}

impl HttpCache {
    pub fn new() -> Self {
        Self::with_limits(MAX_TOTAL_BYTES, MAX_ENTRY_BYTES)
    }

    pub fn with_limits(max_total_bytes: usize, max_entry_bytes: usize) -> Self {
        Self {
            total_bytes: AtomicUsize::new(0),
            entry_count: AtomicUsize::new(0),
            entries: Mutex::new(HashMap::new()),
            max_total_bytes,
            max_entry_bytes,
        }
    }

    /// Standalone per-realm cache budget when no shared `HttpClient` is attached.
    pub fn for_session() -> Self {
        Self::with_limits(
            super::cache_fetch::SESSION_FETCH_CACHE_TOTAL_BYTES,
            super::cache_fetch::SESSION_FETCH_CACHE_ENTRY_BYTES,
        )
    }

    pub fn clear(&self) {
        let mut map = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        map.clear();
        map.shrink_to_fit();
        self.total_bytes.store(0, Ordering::Relaxed);
        self.entry_count.store(0, Ordering::Relaxed);
    }

    fn retain_variants(
        &self,
        map: &mut HashMap<String, Vec<CachedEntry>>,
        mut keep_entry: impl FnMut(&CachedEntry) -> bool,
        shrink_variants: bool,
    ) {
        map.retain(|_, variants| {
            variants.retain(|v| {
                let keep = keep_entry(v);
                if !keep {
                    self.total_bytes.fetch_sub(v.entry_bytes, Ordering::Relaxed);
                    self.entry_count.fetch_sub(1, Ordering::Relaxed);
                }
                keep
            });
            if !variants.is_empty() {
                if shrink_variants {
                    variants.shrink_to_fit();
                }
                true
            } else {
                false
            }
        });
    }

    /// Drop expired validatorless entries and reclaim excess map capacity
    /// (safe for shared multi-tab caches).
    pub fn trim_expired(&self) {
        let mut map = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if map.is_empty() {
            if map.capacity() > 0 {
                map.shrink_to_fit();
            }
            return;
        }
        let now = Instant::now();
        self.retain_variants(&mut map, |v| v.is_alive(now), true);
        if map.capacity() > map.len().saturating_mul(2).max(8) {
            map.shrink_to_fit();
        }
    }

    /// Idle-shrink eviction: drop expired validatorless entries and any entry
    /// larger than `max_entry_bytes`, then evict largest entries until total
    /// retained bytes are `<= max_total_bytes`, and shrink underlying storage.
    pub fn trim_idle(&self, max_total_bytes: usize, max_entry_bytes: usize) {
        let mut map = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if map.is_empty() {
            if map.capacity() > 0 {
                map.shrink_to_fit();
            }
            return;
        }
        let now = Instant::now();
        self.retain_variants(
            &mut map,
            |v| v.is_alive(now) && v.entry_bytes <= max_entry_bytes,
            false,
        );
        while self.total_bytes.load(Ordering::Relaxed) > max_total_bytes {
            let victim = map
                .iter()
                .flat_map(|(url, variants)| {
                    variants
                        .iter()
                        .enumerate()
                        .map(move |(idx, v)| (v.entry_bytes, url.clone(), idx))
                })
                .max_by_key(|(bytes, _, _)| *bytes);
            let Some((_, url, idx)) = victim else {
                break;
            };
            let remove_url = if let Some(variants) = map.get_mut(&url) {
                let evicted = variants.remove(idx);
                self.total_bytes
                    .fetch_sub(evicted.entry_bytes, Ordering::Relaxed);
                self.entry_count.fetch_sub(1, Ordering::Relaxed);
                variants.is_empty()
            } else {
                false
            };
            if remove_url {
                map.remove(&url);
            }
        }
        for variants in map.values_mut() {
            variants.shrink_to_fit();
        }
        map.shrink_to_fit();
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
        self.lookup_inner(url, req_headers).0
    }

    fn lookup_inner(
        &self,
        url: &str,
        req_headers: Option<&HashMap<String, String>>,
    ) -> (CacheLookup, Option<Instant>) {
        if request_forbids_cache_lookup(req_headers) {
            return (CacheLookup::Miss, None);
        }
        let force_validate = request_requires_validation(req_headers);
        let req_cookie_fp = cookie_fingerprint(req_headers);
        let picked = {
            let mut map = self
                .entries
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let now = Instant::now();
            let Some(variants) = map.get_mut(url) else {
                return (CacheLookup::Miss, None);
            };
            let Some(idx) = variants
                .iter()
                .position(|entry| entry.matches_request(req_cookie_fp, req_headers))
            else {
                return (CacheLookup::Miss, None);
            };
            if !force_validate && variants[idx].expires_at.is_some_and(|exp| now < exp) {
                Ok((
                    Arc::clone(&variants[idx].response),
                    variants[idx].expires_at,
                ))
            } else {
                let validators = extract_validators(&variants[idx].response.headers);
                if !validators.is_empty() {
                    Err(Some((Arc::clone(&variants[idx].response), validators)))
                } else {
                    let removed = variants.remove(idx);
                    self.total_bytes
                        .fetch_sub(removed.entry_bytes, Ordering::Relaxed);
                    self.entry_count.fetch_sub(1, Ordering::Relaxed);
                    if variants.is_empty() {
                        map.remove(url);
                    }
                    drop(map);
                    drop(removed);
                    return (CacheLookup::Miss, None);
                }
            }
        };
        match picked {
            Ok((resp_arc, exp)) => {
                let mut resp = (*resp_arc).clone();
                resp.from_cache = true;
                (CacheLookup::Fresh(resp), exp)
            }
            Err(Some((resp_arc, validators))) => (
                CacheLookup::Revalidate {
                    cached: (*resp_arc).clone(),
                    validators,
                },
                None,
            ),
            Err(None) => (CacheLookup::Miss, None),
        }
    }

    pub(crate) fn maybe_store_with_req(
        &self,
        url: &str,
        req_headers: Option<&HashMap<String, String>>,
        response: &Response,
    ) {
        self.maybe_store_with_limits(
            url,
            req_headers,
            response,
            None,
            self.max_total_bytes,
            self.max_entry_bytes,
        );
    }

    fn maybe_store_with_limits(
        &self,
        url: &str,
        req_headers: Option<&HashMap<String, String>>,
        response: &Response,
        pinned_expires_at: Option<Instant>,
        max_total_bytes: usize,
        max_entry_bytes: usize,
    ) {
        if request_forbids_cache_storage(req_headers) {
            return;
        }
        if !(200..300).contains(&response.status)
            || !response.redirected_from.is_empty()
            || response.body.len() > max_entry_bytes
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
        let now_unix = diting_env::http_date::unix_now_secs();
        let expires_at = pinned_expires_at.or_else(|| {
            compute_policy_expires_at(&policy, Instant::now(), now_unix, Some(MAX_TTL_SECS), true)
        });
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
        let vary_snapshot = snapshot_vary_headers(&vary_names, eff_req);
        let req_cookie_fp = cookie_fingerprint(eff_req);
        let entry_bytes = compute_entry_bytes(url, response, &vary_snapshot);
        if entry_bytes > max_entry_bytes || entry_bytes > max_total_bytes {
            return;
        }

        let req_origin = eff_req
            .and_then(|h| get_header_ci(h, "origin"))
            .map(str::trim)
            .filter(|s| !s.is_empty());
        // Prepare the cached entry (including body Vec clone) BEFORE taking the
        // mutex so concurrent `bg-net-rt` workers never contend on multi-MB memmove.
        let mut stored = response.clone();
        stored.from_cache = false;
        stored
            .request_headers
            .retain(|k, _| !k.starts_with("__diting_raw_"));
        if let Some(origin) = req_origin
            && get_header_ci(&stored.request_headers, "origin").is_none()
        {
            stored
                .request_headers
                .insert("origin".to_string(), origin.to_string());
        }
        let new_entry = CachedEntry {
            response: Arc::new(stored),
            expires_at,
            entry_bytes,
            vary_snapshot,
            vary_star: false,
            cookie_fingerprint: req_cookie_fp,
            stored_at: Instant::now(),
            fetch_meta: None,
        };

        let mut evicted_drop = Vec::new();
        {
            let mut map = self
                .entries
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);

            if let Some(variants) = map.get_mut(url) {
                if let Some(pos) = variants.iter().position(|e| {
                    e.cookie_fingerprint == new_entry.cookie_fingerprint
                        && e.vary_snapshot == new_entry.vary_snapshot
                        && get_header_ci(&e.response.request_headers, "origin")
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            == req_origin
                }) {
                    let prev = variants.remove(pos);
                    self.total_bytes
                        .fetch_sub(prev.entry_bytes, Ordering::Relaxed);
                    self.entry_count.fetch_sub(1, Ordering::Relaxed);
                    evicted_drop.push(prev);
                } else if variants.len() >= MAX_VARIANTS_PER_URL {
                    let evicted = variants.remove(0);
                    self.total_bytes
                        .fetch_sub(evicted.entry_bytes, Ordering::Relaxed);
                    self.entry_count.fetch_sub(1, Ordering::Relaxed);
                    evicted_drop.push(evicted);
                }
            }

            if self.entry_count.load(Ordering::Relaxed) >= MAX_ENTRIES
                || self
                    .total_bytes
                    .load(Ordering::Relaxed)
                    .saturating_add(entry_bytes)
                    > max_total_bytes
            {
                let now = Instant::now();
                self.retain_variants(
                    &mut map,
                    |v| v.expires_at.is_some_and(|exp| now < exp),
                    false,
                );
                while self.entry_count.load(Ordering::Relaxed) >= MAX_ENTRIES
                    || self
                        .total_bytes
                        .load(Ordering::Relaxed)
                        .saturating_add(entry_bytes)
                        > max_total_bytes
                {
                    // Evict the entry with the earliest expiration (or largest entry
                    // when expirations tie) instead of wiping the whole cache.
                    let victim = map
                        .iter()
                        .filter_map(|(k, vs)| {
                            vs.iter()
                                .enumerate()
                                .min_by_key(|(_, v)| v.expires_at)
                                .map(|(idx, v)| (k.clone(), idx, v.expires_at, v.entry_bytes))
                        })
                        .min_by(|a, b| a.2.cmp(&b.2).then_with(|| b.3.cmp(&a.3)));
                    let Some((vk, vidx, _, _)) = victim else {
                        break;
                    };
                    if let Some(vs) = map.get_mut(&vk) {
                        if let Some(ev) = vs.try_remove(vidx) {
                            self.total_bytes
                                .fetch_sub(ev.entry_bytes, Ordering::Relaxed);
                            self.entry_count.fetch_sub(1, Ordering::Relaxed);
                            evicted_drop.push(ev);
                        }
                        if vs.is_empty() {
                            map.remove(&vk);
                        }
                    }
                }
                if map.capacity() > map.len().saturating_mul(2).max(16) {
                    map.shrink_to_fit();
                }
            }

            map.entry(url.to_string()).or_default().push(new_entry);
            self.total_bytes.fetch_add(entry_bytes, Ordering::Relaxed);
            self.entry_count.fetch_add(1, Ordering::Relaxed);
        }
        drop(evicted_drop);
    }

    fn evict_matching_variant(&self, url: &str, req_headers: Option<&HashMap<String, String>>) {
        let req_cookie_fp = cookie_fingerprint(req_headers);
        let mut map = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(variants) = map.get_mut(url) else {
            return;
        };
        variants.retain(|entry| {
            let matches = entry.matches_request(req_cookie_fp, req_headers);
            if matches {
                self.total_bytes
                    .fetch_sub(entry.entry_bytes, Ordering::Relaxed);
                self.entry_count.fetch_sub(1, Ordering::Relaxed);
            }
            !matches
        });
        if variants.is_empty() {
            map.remove(url);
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
        cached.headers = merge_not_modified_headers(&cached.headers, not_modified_headers);
        if !wire_request_headers.is_empty() {
            cached.request_headers = wire_request_headers;
        }
        if should_evict_after_not_modified(&cached.headers, not_modified_headers) {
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

    /// Clear both this client's shared context HTTP cache and its page-local memory cache.
    pub fn clear_cache(&self) {
        self.http_cache.clear();
        if !Arc::ptr_eq(&self.http_cache, &self.memory_cache) {
            self.memory_cache.clear();
        }
    }

    /// Idle-shrink trim: evict expired entries and large cached bodies (> 128 KiB)
    /// and shrink map capacity so idle tabs do not hold megabytes of cached assets.
    pub fn trim_caches_idle(&self) {
        if Arc::ptr_eq(&self.http_cache, &self.memory_cache) {
            self.http_cache
                .trim_idle(IDLE_STANDALONE_MAX_TOTAL_BYTES, IDLE_MAX_ENTRY_BYTES);
        } else {
            self.memory_cache
                .trim_idle(IDLE_SHARED_MEM_MAX_TOTAL_BYTES, IDLE_MAX_ENTRY_BYTES);
            self.http_cache.trim_expired();
        }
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
        let has_distinct_mem = !Arc::ptr_eq(&self.http_cache, &self.memory_cache);
        if has_distinct_mem
            && resource_type != ResourceType::Document
            && let CacheLookup::Fresh(resp) = self.memory_cache.lookup(url, req_headers)
        {
            return CacheLookup::Fresh(resp);
        }
        let (lookup, exp) = self.http_cache.lookup_inner(url, req_headers);
        if has_distinct_mem
            && let CacheLookup::Fresh(ref resp) = lookup
            && resource_type != ResourceType::Document
        {
            self.memory_cache.maybe_store_with_limits(
                url,
                req_headers,
                resp,
                exp,
                MEMORY_CACHE_MAX_TOTAL_BYTES,
                MEMORY_CACHE_MAX_ENTRY_BYTES,
            );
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
        if Arc::ptr_eq(&self.http_cache, &self.memory_cache) {
            self.http_cache.maybe_store_with_limits(
                url,
                req_headers,
                response,
                None,
                STANDALONE_MAX_TOTAL_BYTES,
                STANDALONE_MAX_ENTRY_BYTES,
            );
        } else {
            self.http_cache
                .maybe_store_with_req(url, req_headers, response);
            if resource_type != ResourceType::Document {
                self.memory_cache.maybe_store_with_limits(
                    url,
                    req_headers,
                    response,
                    None,
                    MEMORY_CACHE_MAX_TOTAL_BYTES,
                    MEMORY_CACHE_MAX_ENTRY_BYTES,
                );
            }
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
        if !Arc::ptr_eq(&self.http_cache, &self.memory_cache)
            && resource_type != ResourceType::Document
        {
            if should_evict_after_not_modified(&merged.headers, not_modified_headers) {
                self.memory_cache.evict_matching_variant(url, req_headers);
            } else {
                self.memory_cache.maybe_store_with_limits(
                    url,
                    req_headers,
                    &merged,
                    None,
                    MEMORY_CACHE_MAX_TOTAL_BYTES,
                    MEMORY_CACHE_MAX_ENTRY_BYTES,
                );
            }
        }
        merged
    }

    pub fn cache_get(&self, url: &str) -> Option<Response> {
        if self.is_cache_disabled() {
            return None;
        }
        if Arc::ptr_eq(&self.http_cache, &self.memory_cache) {
            return self.http_cache.get(url);
        }
        self.memory_cache
            .get(url)
            .or_else(|| self.http_cache.get(url))
    }

    /// Share this client's underlying [`HttpCache`] handle with the JS runtime
    /// so `fetch()` / XHR and subresource loads share one cache with zero dual-write.
    pub fn http_cache(&self) -> Arc<HttpCache> {
        Arc::clone(&self.http_cache)
    }
}

fn parse_response_cache_policy(headers: &HashMap<String, String>) -> ParsedCachePolicy {
    cache_policy::parse_response_cache_policy(headers, true)
}

fn parse_vary_header_names(headers: &HashMap<String, String>) -> Option<Vec<String>> {
    cache_policy::parse_vary_header_names(headers, Some(MAX_VARY_HEADERS))
}

fn should_evict_after_not_modified(
    merged_headers: &HashMap<String, String>,
    not_modified_headers: &HashMap<String, String>,
) -> bool {
    let policy = parse_response_cache_policy(merged_headers);
    !policy.store
        || parse_vary_header_names(merged_headers).is_none()
        || get_header_ci(not_modified_headers, "set-cookie").is_some()
        || get_header_ci(merged_headers, "set-cookie").is_some()
}

/// Prevent cross-origin CORS and same-origin/`no-cors` representations from
/// poisoning each other even when the origin server omitted `Vary: Origin`.
pub(super) fn cors_origin_compatible(
    cached: &Response,
    req_headers: Option<&HashMap<String, String>>,
) -> bool {
    let req_origin = req_headers
        .and_then(|h| get_header_ci(h, "origin"))
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let cached_origin = get_header_ci(&cached.request_headers, "origin")
        .map(str::trim)
        .filter(|s| !s.is_empty());
    cached_origin == req_origin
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
        assert!(
            merged
                .request_headers
                .contains_key("__diting_raw_resp_headers")
        );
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

    #[test]
    fn round62_cache_isolates_cookie_fingerprint_symmetric_origin_and_clears() {
        let cache = HttpCache::new();
        let u = "https://api.victim.example/me";

        // 1. Authenticated response cached with Cookie must NOT be served to uncredentialed
        // or rotated-cookie requests even when server omits Vary: Cookie.
        let mut req_alice = HashMap::new();
        req_alice.insert("cookie".to_string(), "sid=alice".to_string());
        let mut resp_alice = make_resp(u, &[("cache-control", "max-age=300")], b"alice-secret");
        resp_alice.request_headers = req_alice.clone();
        cache.maybe_store_with_req(u, Some(&req_alice), &resp_alice);

        assert!(matches!(
            cache.lookup(u, Some(&req_alice)),
            CacheLookup::Fresh(r) if r.body == b"alice-secret"
        ));
        assert!(matches!(cache.lookup(u, None), CacheLookup::Miss));
        let mut req_bob = HashMap::new();
        req_bob.insert("cookie".to_string(), "sid=bob".to_string());
        assert!(matches!(cache.lookup(u, Some(&req_bob)), CacheLookup::Miss));

        // 2. Symmetric cors_origin_compatible: CORS variant (with Origin) must NOT poison
        // a no-cors / same-origin lookup (without Origin).
        let u_cdn = "https://cdn.victim.example/app.js";
        let mut req_evil = HashMap::new();
        req_evil.insert("origin".to_string(), "https://evil.example".to_string());
        let mut resp_evil = make_resp(u_cdn, &[("cache-control", "max-age=300")], b"evil-variant");
        resp_evil.request_headers = req_evil.clone();
        cache.maybe_store_with_req(u_cdn, Some(&req_evil), &resp_evil);
        assert!(matches!(cache.lookup(u_cdn, None), CacheLookup::Miss));

        // 3. Duplicate max-age takes minimum; comma-joined Age takes max; >16 Vary rejected.
        let mut dup_hdrs = HashMap::new();
        dup_hdrs.insert(
            "cache-control".to_string(),
            "max-age=0, max-age=3600".to_string(),
        );
        dup_hdrs.insert("age".to_string(), "100, 500".to_string());
        let pol = parse_response_cache_policy(&dup_hdrs);
        assert_eq!(pol.max_age_secs, Some(0));
        assert_eq!(pol.age_secs, 500);
        let mut huge_vary = HashMap::new();
        huge_vary.insert(
            "vary".to_string(),
            (0..20)
                .map(|i| format!("x-h{i}"))
                .collect::<Vec<_>>()
                .join(", "),
        );
        assert!(parse_vary_header_names(&huge_vary).is_none());

        // 4. HttpCache::clear empties all cached variants.
        cache.clear();
        assert!(matches!(
            cache.lookup(u, Some(&req_alice)),
            CacheLookup::Miss
        ));
    }

    #[test]
    fn http_cache_enforces_default_total_byte_cap() {
        let cache = HttpCache::new();
        let payload = vec![b'a'; 3_500_000];
        for i in 0..9 {
            let url = format!("https://cdn.example.com/chunk-{i}.js");
            cache.maybe_store_with_req(
                &url,
                None,
                &make_resp(&url, &[("cache-control", "max-age=600")], &payload),
            );
            assert!(
                cache.total_bytes.load(Ordering::Relaxed) <= MAX_TOTAL_BYTES,
                "cache exceeded 24 MiB cap: {}",
                cache.total_bytes.load(Ordering::Relaxed)
            );
        }
        assert_eq!(MAX_TOTAL_BYTES, 24 * 1024 * 1024);
        assert_eq!(STANDALONE_MAX_TOTAL_BYTES, 8 * 1024 * 1024);
        assert!(matches!(
            cache.lookup("https://cdn.example.com/chunk-8.js", None),
            CacheLookup::Fresh(_)
        ));
    }

    #[test]
    fn http_cache_clear_shrinks_capacity_and_trim_idle_evicts_large_entries() {
        let cache = HttpCache::new();
        let small = vec![b's'; 4 * 1024];
        let large = vec![b'L'; 300 * 1024];
        for i in 0..32 {
            let u = format!("https://cdn.example.com/small-{i}.json");
            cache.maybe_store_with_req(
                &u,
                None,
                &make_resp(&u, &[("cache-control", "max-age=600")], &small),
            );
        }
        for i in 0..4 {
            let u = format!("https://cdn.example.com/large-{i}.js");
            cache.maybe_store_with_req(
                &u,
                None,
                &make_resp(&u, &[("cache-control", "max-age=600")], &large),
            );
        }
        assert!(cache.total_bytes.load(Ordering::Relaxed) > 1024 * 1024);

        // Idle trim drops entries > 128 KiB and caps total <= 64 KiB.
        cache.trim_idle(64 * 1024, 128 * 1024);
        assert!(
            cache.total_bytes.load(Ordering::Relaxed) <= 64 * 1024,
            "trim_idle failed to cap bytes: {}",
            cache.total_bytes.load(Ordering::Relaxed)
        );
        assert!(matches!(
            cache.lookup("https://cdn.example.com/large-0.js", None),
            CacheLookup::Miss
        ));

        // clear() must release HashMap capacity too.
        cache.clear();
        assert_eq!(cache.total_bytes.load(Ordering::Relaxed), 0);
        assert_eq!(cache.entry_count.load(Ordering::Relaxed), 0);
        assert_eq!(
            cache.entries.lock().unwrap().capacity(),
            0,
            "HttpCache::clear() must shrink_to_fit() to release bucket capacity"
        );
    }

    #[test]
    fn standalone_client_cache_store_enforces_tight_budget_and_idle_trim() {
        let client = HttpClient::new();
        // > 512 KiB single entry is skipped on standalone single-tab HttpClient.
        let oversized = vec![b'b'; STANDALONE_MAX_ENTRY_BYTES + 1];
        client.cache_store(
            "https://cdn.example.com/huge.js",
            None,
            &make_resp(
                "https://cdn.example.com/huge.js",
                &[("cache-control", "max-age=600")],
                &oversized,
            ),
            ResourceType::Script,
        );
        assert!(
            client
                .cache_get("https://cdn.example.com/huge.js")
                .is_none()
        );

        // Entries <= 512 KiB cache up to 2 MiB, then trim_caches_idle drops > 128 KiB.
        let med = vec![b'm'; 200 * 1024];
        let small = vec![b's'; 8 * 1024];
        client.cache_store(
            "https://cdn.example.com/med.js",
            None,
            &make_resp(
                "https://cdn.example.com/med.js",
                &[("cache-control", "max-age=600")],
                &med,
            ),
            ResourceType::Script,
        );
        client.cache_store(
            "https://cdn.example.com/small.json",
            None,
            &make_resp(
                "https://cdn.example.com/small.json",
                &[("cache-control", "max-age=600")],
                &small,
            ),
            ResourceType::Fetch,
        );
        assert!(client.cache_get("https://cdn.example.com/med.js").is_some());
        assert!(
            client
                .cache_get("https://cdn.example.com/small.json")
                .is_some()
        );

        client.trim_caches_idle();
        assert!(client.cache_get("https://cdn.example.com/med.js").is_none());
        assert!(
            client
                .cache_get("https://cdn.example.com/small.json")
                .is_some()
        );
    }

    #[test]
    fn wave_n_custom_cache_limits_and_non_ascii_cookie_fingerprint() {
        let cache = HttpCache::with_limits(1024, 512);
        let u_big = "https://cdn.example.com/big.bin";
        let u_ok = "https://cdn.example.com/ok.bin";
        cache.maybe_store_with_req(
            u_big,
            None,
            &make_resp(u_big, &[("cache-control", "max-age=600")], &[b'x'; 600]),
        );
        assert!(matches!(cache.lookup(u_big, None), CacheLookup::Miss));
        cache.maybe_store_with_req(
            u_ok,
            None,
            &make_resp(u_ok, &[("cache-control", "max-age=600")], &[b'y'; 400]),
        );
        assert!(matches!(cache.lookup(u_ok, None), CacheLookup::Fresh(_)));

        let fp_zh1 =
            crate::cache_policy::cookie_fingerprint_bytes(Some("nick=小明; sid=1".as_bytes()));
        let fp_zh2 =
            crate::cache_policy::cookie_fingerprint_bytes(Some("nick=小红; sid=1".as_bytes()));
        assert!(fp_zh1.is_some());
        assert!(fp_zh2.is_some());
        assert_ne!(fp_zh1, fp_zh2);
    }
}
