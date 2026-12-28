//! Fetch §4.5 / RFC 7234 private HTTP cache operations on the single
//! [`HttpCache`] storage engine (partitioned by `(origin, url)`, supporting
//! `Request.cache` modes, multi-variant `Vary`, cacheable 301/302/307/308
//! redirects, `Set-Cookie`/`Authorization` guards, and `304 Not Modified`
//! revalidation + `no-store` eviction).

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;

use super::Response;
use super::cache::{
    CachedEntry, HttpCache, MAX_ENTRIES, MAX_VARIANTS_PER_URL, compute_entry_bytes,
    cors_origin_compatible,
};
use super::cache_policy::{
    compute_expires_at, extract_validators, get_header_ci, has_conditional_request_header,
    merge_not_modified_headers, parse_response_cache_policy, parse_vary_header_names,
    request_forbids_cache_lookup, request_forbids_cache_storage, request_requires_validation,
    snapshot_vary_headers, vary_matches,
};

/// Default total/entry limits for a standalone per-realm `JsRuntime` `HttpCache`
/// when no shared `HttpClient` is attached.
pub const SESSION_FETCH_CACHE_TOTAL_BYTES: usize = 1024 * 1024;
pub const SESSION_FETCH_CACHE_ENTRY_BYTES: usize = 256 * 1024;
pub const IDLE_FETCH_CACHE_TOTAL_BYTES: usize = 256 * 1024;
pub const IDLE_FETCH_CACHE_ENTRY_BYTES: usize = 128 * 1024;

const MAX_FETCH_VARY_HEADERS: usize = 16;

/// Extra Fetch/Resource-Timing metadata retained alongside a cached response.
#[derive(Clone, Debug, Default)]
pub struct FetchResponseMeta {
    pub status_text: String,
    pub encoded_body_size: usize,
    pub content_encoding: String,
    pub tao_passed: bool,
    pub next_hop_protocol: String,
}

/// Snapshot returned to Fetch/XHR callers on cache hit or 304 revalidation.
#[derive(Clone, Debug)]
pub struct FetchCacheEntry {
    pub status: u16,
    pub status_text: String,
    pub headers: HashMap<String, String>,
    pub body: Vec<u8>,
    pub encoded_body_size: usize,
    pub content_encoding: String,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub tao_passed: bool,
    pub next_hop_protocol: String,
}

/// Outcome of a Fetch §4.5 cache lookup honoring `Request.cache`.
#[derive(Clone, Debug)]
pub enum FetchCacheLookup {
    Hit(FetchCacheEntry),
    Revalidate {
        entry: FetchCacheEntry,
        add_max_age_zero: bool,
    },
    Miss {
        add_no_cache_headers: bool,
    },
    OnlyIfCachedMiss,
}

/// Parameters for storing a Fetch/XHR response into [`HttpCache`].
pub struct FetchCacheStore<'a> {
    pub origin: &'a str,
    pub url: &'a str,
    pub cookie_fp: Option<u64>,
    pub method: &'a str,
    pub effective_mode: &'a str,
    pub status: u16,
    pub status_text: &'a str,
    pub resp_headers: &'a HashMap<String, String>,
    pub req_headers: &'a HashMap<String, String>,
    pub body: &'a [u8],
    pub encoded_body_size: usize,
    pub content_encoding: &'a str,
    pub tao_passed: bool,
    pub next_hop_protocol: &'a str,
}

fn partitioned_key(origin: &str, url: &str) -> String {
    let mut k = String::with_capacity(origin.len() + 1 + url.len());
    k.push_str(origin);
    k.push('\0');
    k.push_str(url);
    k
}

fn response_to_fetch_entry(
    response: &Response,
    meta: Option<&FetchResponseMeta>,
) -> FetchCacheEntry {
    let encoded_body_size = meta.map_or(response.body.len(), |m| m.encoded_body_size);
    let content_encoding = meta.map_or_else(
        || {
            get_header_ci(&response.headers, "content-encoding")
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase()
        },
        |m| m.content_encoding.clone(),
    );
    FetchCacheEntry {
        status: response.status,
        status_text: meta.map_or_else(String::new, |m| m.status_text.clone()),
        headers: response.headers.clone(),
        body: response.body.clone(),
        encoded_body_size,
        content_encoding,
        etag: get_header_ci(&response.headers, "etag").map(str::to_string),
        last_modified: get_header_ci(&response.headers, "last-modified").map(str::to_string),
        tao_passed: meta.is_none_or(|m| m.tao_passed),
        next_hop_protocol: meta.map_or_else(String::new, |m| m.next_hop_protocol.clone()),
    }
}

fn entry_matches_fetch_request(
    entry: &CachedEntry,
    cookie_fp: Option<u64>,
    req_headers: &HashMap<String, String>,
) -> bool {
    entry.cookie_fingerprint == cookie_fp
        && cors_origin_compatible(&entry.response, Some(req_headers))
        && !entry.vary_star
        && vary_matches(&entry.vary_snapshot, Some(req_headers), true)
}

fn should_store_fetch_response(
    effective_mode: &str,
    method: &str,
    status: u16,
    resp_headers: &HashMap<String, String>,
    req_headers: &HashMap<String, String>,
) -> bool {
    if effective_mode == "no-store"
        || !method.eq_ignore_ascii_case("GET")
        || request_forbids_cache_storage(Some(req_headers))
        || get_header_ci(resp_headers, "set-cookie").is_some()
    {
        return false;
    }
    if !parse_response_cache_policy(resp_headers, false).store {
        return false;
    }
    let cacheable_status = status == 200
        || (matches!(status, 301 | 302 | 307 | 308)
            && get_header_ci(resp_headers, "location").is_some());
    if !cacheable_status {
        return false;
    }
    get_header_ci(resp_headers, "cache-control").is_some()
        || get_header_ci(resp_headers, "expires").is_some()
        || get_header_ci(resp_headers, "etag").is_some()
        || get_header_ci(resp_headers, "last-modified").is_some()
}

/// Resolve the effective Fetch `Request.cache` mode per Fetch §5.4:
/// `"default"` with user-supplied conditional headers becomes `"no-store"`.
pub fn effective_cache_mode<'a>(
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

/// Apply conditional validation or `no-cache` headers to an outbound Fetch hop
/// based on a [`FetchCacheLookup`] decision.
pub fn apply_request_cache_headers(
    hop_headers: &mut HashMap<String, String>,
    lookup: &FetchCacheLookup,
) {
    let has = |hdrs: &HashMap<String, String>, name: &str| {
        hdrs.keys().any(|k| k.eq_ignore_ascii_case(name))
    };
    match lookup {
        FetchCacheLookup::Revalidate {
            entry,
            add_max_age_zero,
        } => {
            if let Some(ref etag) = entry.etag {
                if !has(hop_headers, "if-none-match") {
                    hop_headers.insert("If-None-Match".to_string(), etag.clone());
                }
            } else if let Some(ref lm) = entry.last_modified
                && !has(hop_headers, "if-modified-since")
            {
                hop_headers.insert("If-Modified-Since".to_string(), lm.clone());
            }
            if *add_max_age_zero && !has(hop_headers, "cache-control") {
                hop_headers.insert("Cache-Control".to_string(), "max-age=0".to_string());
            }
        }
        FetchCacheLookup::Miss {
            add_no_cache_headers: true,
        } => {
            if !has(hop_headers, "pragma") {
                hop_headers.insert("Pragma".to_string(), "no-cache".to_string());
            }
            if !has(hop_headers, "cache-control") {
                hop_headers.insert("Cache-Control".to_string(), "no-cache".to_string());
            }
        }
        _ => {}
    }
}

impl HttpCache {
    /// Fetch §4.5 cache lookup honoring all 6 `Request.cache` modes, origin
    /// partitioning, cookie fingerprint, CORS `Origin`, and multi-variant `Vary`.
    ///
    /// In `"default"` mode, if no partitioned Fetch entry exists, also checks
    /// unpartitioned shared subresource entries stored in this same [`HttpCache`]
    /// (avoiding duplicate storage/dual-writes between `HttpClient` and `fetch()`).
    #[allow(clippy::too_many_arguments)]
    pub fn lookup_fetch(
        &self,
        origin: &str,
        url: &str,
        cookie_fp: Option<u64>,
        method: &str,
        effective_mode: &str,
        req_headers: &HashMap<String, String>,
        cache_disabled: bool,
    ) -> FetchCacheLookup {
        if cache_disabled
            || !method.eq_ignore_ascii_case("GET")
            || request_forbids_cache_storage(Some(req_headers))
        {
            if effective_mode == "only-if-cached" {
                return FetchCacheLookup::OnlyIfCachedMiss;
            }
            return FetchCacheLookup::Miss {
                add_no_cache_headers: matches!(effective_mode, "no-store" | "reload"),
            };
        }
        match effective_mode {
            "no-store" | "reload" => {
                return FetchCacheLookup::Miss {
                    add_no_cache_headers: true,
                };
            }
            _ => {}
        }

        enum PickedFetch {
            Hit(Arc<Response>, Option<FetchResponseMeta>),
            Revalidate {
                resp: Arc<Response>,
                meta: Option<FetchResponseMeta>,
                add_max_age_zero: bool,
            },
            Miss {
                add_no_cache_headers: bool,
            },
            OnlyIfCachedMiss,
        }

        // Hold `self.entries` only long enough to bump the `Arc<Response>`
        // refcount; materialize the cloned body/headers OUTSIDE the mutex so
        // concurrent `bg-net-rt` fetches never contend on multi-MB memmove.
        let picked = {
            let map = self
                .entries
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let now = Instant::now();
            let part_key = partitioned_key(origin, url);

            let (matched, fallback_reval) = match map.get(&part_key) {
                Some(variants) => {
                    let exact = variants
                        .iter()
                        .find(|e| entry_matches_fetch_request(e, cookie_fp, req_headers));
                    let fallback = if exact.is_none() {
                        variants.iter().find(|e| {
                            e.vary_star
                                && e.cookie_fingerprint == cookie_fp
                                && cors_origin_compatible(&e.response, Some(req_headers))
                                && !extract_validators(&e.response.headers).is_empty()
                        })
                    } else {
                        None
                    };
                    (exact, fallback)
                }
                None => (None, None),
            };

            let clone_ref = |e: &CachedEntry| (Arc::clone(&e.response), e.fetch_meta.clone());
            let mut pick = match effective_mode {
                "no-cache" => match matched.or(fallback_reval) {
                    Some(entry) => {
                        let (resp, meta) = clone_ref(entry);
                        PickedFetch::Revalidate {
                            resp,
                            meta,
                            add_max_age_zero: true,
                        }
                    }
                    None => PickedFetch::Miss {
                        add_no_cache_headers: true,
                    },
                },
                "force-cache" => match matched {
                    Some(entry) => {
                        let (resp, meta) = clone_ref(entry);
                        PickedFetch::Hit(resp, meta)
                    }
                    None => match fallback_reval {
                        Some(entry) => {
                            let (resp, meta) = clone_ref(entry);
                            PickedFetch::Revalidate {
                                resp,
                                meta,
                                add_max_age_zero: false,
                            }
                        }
                        None => PickedFetch::Miss {
                            add_no_cache_headers: false,
                        },
                    },
                },
                "only-if-cached" => match matched {
                    Some(entry) => {
                        let (resp, meta) = clone_ref(entry);
                        PickedFetch::Hit(resp, meta)
                    }
                    None => PickedFetch::OnlyIfCachedMiss,
                },
                _ => match matched {
                    Some(entry) => {
                        let (resp, meta) = clone_ref(entry);
                        if !request_requires_validation(Some(req_headers))
                            && entry.expires_at.is_some_and(|exp| now < exp)
                        {
                            PickedFetch::Hit(resp, meta)
                        } else {
                            PickedFetch::Revalidate {
                                resp,
                                meta,
                                add_max_age_zero: false,
                            }
                        }
                    }
                    None => match fallback_reval {
                        Some(entry) => {
                            let (resp, meta) = clone_ref(entry);
                            PickedFetch::Revalidate {
                                resp,
                                meta,
                                add_max_age_zero: false,
                            }
                        }
                        None => PickedFetch::Miss {
                            add_no_cache_headers: false,
                        },
                    },
                },
            };

            // Fallback to unpartitioned shared subresource entries stored in this
            // same HttpCache (e.g. preloaded scripts/JSON fetched via HttpClient)
            // in "default" mode, eliminating cross-cache dual-writes.
            if matches!(pick, PickedFetch::Miss { .. })
                && effective_mode == "default"
                && !request_forbids_cache_lookup(Some(req_headers))
                && !request_requires_validation(Some(req_headers))
                && let Some(variants) = map.get(url)
                && let Some(entry) = variants.iter().find(|e| {
                    e.cookie_fingerprint == cookie_fp
                        && cors_origin_compatible(&e.response, Some(req_headers))
                        && !e.vary_star
                        && vary_matches(&e.vary_snapshot, Some(req_headers), false)
                        && e.expires_at.is_some_and(|exp| now < exp)
                })
            {
                let (resp, meta) = clone_ref(entry);
                pick = PickedFetch::Hit(resp, meta);
            }
            pick
        };

        match picked {
            PickedFetch::Hit(resp, meta) => {
                FetchCacheLookup::Hit(response_to_fetch_entry(&resp, meta.as_ref()))
            }
            PickedFetch::Revalidate {
                resp,
                meta,
                add_max_age_zero,
            } => FetchCacheLookup::Revalidate {
                entry: response_to_fetch_entry(&resp, meta.as_ref()),
                add_max_age_zero,
            },
            PickedFetch::Miss {
                add_no_cache_headers,
            } => FetchCacheLookup::Miss {
                add_no_cache_headers,
            },
            PickedFetch::OnlyIfCachedMiss => FetchCacheLookup::OnlyIfCachedMiss,
        }
    }

    /// Store a Fetch/XHR response (200 or cacheable 301/302/307/308 redirect)
    /// into this [`HttpCache`] under its partitioned `(origin, url)` key,
    /// preserving up to `MAX_VARIANTS_PER_URL` `Vary` variants.
    pub fn store_fetch(&self, input: FetchCacheStore<'_>) {
        if !should_store_fetch_response(
            input.effective_mode,
            input.method,
            input.status,
            input.resp_headers,
            input.req_headers,
        ) {
            return;
        }
        if input.body.len() > self.max_entry_bytes || input.body.len() > self.max_total_bytes {
            return;
        }
        let Ok(parsed_url) = url::Url::parse(input.url) else {
            return;
        };
        let now = Instant::now();
        let policy = parse_response_cache_policy(input.resp_headers, false);
        let expires_at = compute_expires_at(
            &policy,
            now,
            diting_env::http_date::unix_now_secs(),
            None,
            false,
        );
        let (vary_star, vary_snapshot) =
            match parse_vary_header_names(input.resp_headers, Some(MAX_FETCH_VARY_HEADERS)) {
                None => (true, Vec::new()),
                Some(names) => (
                    false,
                    snapshot_vary_headers(&names, Some(input.req_headers)),
                ),
            };

        let mut req_headers = HashMap::new();
        if let Some(origin_hdr) = get_header_ci(input.req_headers, "origin")
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            req_headers.insert("origin".to_string(), origin_hdr.to_string());
        }
        let response = Response {
            url: parsed_url,
            status: input.status,
            headers: input.resp_headers.clone(),
            body: input.body.to_vec(),
            redirected_from: Vec::new(),
            redirect_hops: Vec::new(),
            request_headers: req_headers,
            from_cache: false,
            via_proxy: false,
        };
        let part_key = partitioned_key(input.origin, input.url);
        let entry_bytes = compute_entry_bytes(&part_key, &response, &vary_snapshot);
        if entry_bytes > self.max_entry_bytes || entry_bytes > self.max_total_bytes {
            return;
        }
        let entry = CachedEntry {
            response: Arc::new(response),
            expires_at,
            entry_bytes,
            vary_snapshot,
            vary_star,
            cookie_fingerprint: input.cookie_fp,
            stored_at: now,
            fetch_meta: Some(FetchResponseMeta {
                status_text: input.status_text.to_string(),
                encoded_body_size: input.encoded_body_size,
                content_encoding: input.content_encoding.to_string(),
                tao_passed: input.tao_passed,
                next_hop_protocol: input.next_hop_protocol.to_string(),
            }),
        };
        self.insert_fetch_variant(part_key, entry);
    }

    /// Merge a `304 Not Modified` response onto a revalidated [`FetchCacheEntry`].
    /// If the 304 carries `Cache-Control: no-store`, `Set-Cookie`, or an
    /// unstorable policy, the stale variant is evicted from the cache.
    #[allow(clippy::too_many_arguments)]
    pub fn merge_304_fetch(
        &self,
        origin: &str,
        url: &str,
        cookie_fp: Option<u64>,
        base: &FetchCacheEntry,
        resp_headers: &HashMap<String, String>,
        req_headers: &HashMap<String, String>,
        tao_passed: bool,
        next_hop_protocol: &str,
    ) -> FetchCacheEntry {
        let mut merged = base.clone();
        merged.headers = merge_not_modified_headers(&merged.headers, resp_headers);
        let policy = parse_response_cache_policy(&merged.headers, false);
        merged.etag = get_header_ci(&merged.headers, "etag").map(str::to_string);
        merged.last_modified = get_header_ci(&merged.headers, "last-modified").map(str::to_string);
        merged.tao_passed = tao_passed;
        if !next_hop_protocol.is_empty() {
            merged.next_hop_protocol = next_hop_protocol.to_string();
        }

        let must_evict = !policy.store
            || get_header_ci(resp_headers, "set-cookie").is_some()
            || get_header_ci(&merged.headers, "set-cookie").is_some()
            || request_forbids_cache_storage(Some(req_headers));
        if must_evict {
            self.evict_fetch_variant(origin, url, cookie_fp, req_headers);
            return merged;
        }

        self.store_fetch(FetchCacheStore {
            origin,
            url,
            cookie_fp,
            method: "GET",
            effective_mode: "default",
            status: merged.status,
            status_text: &merged.status_text,
            resp_headers: &merged.headers,
            req_headers,
            body: &merged.body,
            encoded_body_size: merged.encoded_body_size,
            content_encoding: &merged.content_encoding,
            tao_passed: merged.tao_passed,
            next_hop_protocol: &merged.next_hop_protocol,
        });
        merged
    }

    fn evict_fetch_variant(
        &self,
        origin: &str,
        url: &str,
        cookie_fp: Option<u64>,
        req_headers: &HashMap<String, String>,
    ) {
        let part_key = partitioned_key(origin, url);
        let mut map = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(variants) = map.get_mut(&part_key) else {
            return;
        };
        variants.retain(|e| {
            let matches = e.cookie_fingerprint == cookie_fp
                && cors_origin_compatible(&e.response, Some(req_headers))
                && (e.vary_star || vary_matches(&e.vary_snapshot, Some(req_headers), true));
            if matches {
                self.total_bytes.fetch_sub(e.entry_bytes, Ordering::Relaxed);
                self.entry_count.fetch_sub(1, Ordering::Relaxed);
            }
            !matches
        });
        if variants.is_empty() {
            map.remove(&part_key);
        }
    }

    fn insert_fetch_variant(&self, part_key: String, entry: CachedEntry) {
        let new_bytes = entry.entry_bytes;
        let req_origin = get_header_ci(&entry.response.request_headers, "origin")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        let mut map = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        if let Some(variants) = map.get_mut(&part_key) {
            if let Some(pos) = variants.iter().position(|e| {
                e.cookie_fingerprint == entry.cookie_fingerprint
                    && e.vary_star == entry.vary_star
                    && e.vary_snapshot == entry.vary_snapshot
                    && get_header_ci(&e.response.request_headers, "origin")
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        == req_origin.as_deref()
            }) {
                let prev = variants.remove(pos);
                self.total_bytes
                    .fetch_sub(prev.entry_bytes, Ordering::Relaxed);
                self.entry_count.fetch_sub(1, Ordering::Relaxed);
            } else if variants.len() >= MAX_VARIANTS_PER_URL {
                let evicted = variants.remove(0);
                self.total_bytes
                    .fetch_sub(evicted.entry_bytes, Ordering::Relaxed);
                self.entry_count.fetch_sub(1, Ordering::Relaxed);
            }
        }

        // Evict oldest entries until we fit both MAX_ENTRIES and max_total_bytes.
        let budget = self.max_total_bytes.saturating_sub(new_bytes);
        while self.entry_count.load(Ordering::Relaxed) >= MAX_ENTRIES
            || self.total_bytes.load(Ordering::Relaxed) > budget
        {
            let victim = map
                .iter()
                .flat_map(|(k, variants)| {
                    variants
                        .iter()
                        .enumerate()
                        .map(move |(idx, v)| (v.stored_at, k.clone(), idx))
                })
                .min_by_key(|(ts, _, _)| *ts);
            let Some((_, vkey, idx)) = victim else {
                break;
            };
            let remove_key = if let Some(variants) = map.get_mut(&vkey) {
                let evicted = variants.remove(idx);
                self.total_bytes
                    .fetch_sub(evicted.entry_bytes, Ordering::Relaxed);
                self.entry_count.fetch_sub(1, Ordering::Relaxed);
                variants.is_empty()
            } else {
                false
            };
            if remove_key {
                map.remove(&vkey);
            }
        }

        map.entry(part_key).or_default().push(entry);
        self.total_bytes.fetch_add(new_bytes, Ordering::Relaxed);
        self.entry_count.fetch_add(1, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store_sample(
        cache: &HttpCache,
        url: &str,
        cookie_fp: Option<u64>,
        resp_headers: &HashMap<String, String>,
        req_headers: &HashMap<String, String>,
        body: &[u8],
    ) {
        cache.store_fetch(FetchCacheStore {
            origin: "https://app.example.test",
            url,
            cookie_fp,
            method: "GET",
            effective_mode: "default",
            status: 200,
            status_text: "OK",
            resp_headers,
            req_headers,
            body,
            encoded_body_size: body.len(),
            content_encoding: "",
            tao_passed: true,
            next_hop_protocol: "h2",
        });
    }

    #[test]
    fn fetch_cache_preserves_multiple_vary_variants_and_evicts_on_304_no_store() {
        let cache = HttpCache::for_session();
        let mut resp_h = HashMap::new();
        resp_h.insert("cache-control".to_string(), "max-age=600".to_string());
        resp_h.insert("vary".to_string(), "Accept-Language".to_string());
        resp_h.insert("etag".to_string(), "\"v1\"".to_string());

        let en_req = HashMap::from([("Accept-Language".to_string(), "en-US".to_string())]);
        let zh_req = HashMap::from([("Accept-Language".to_string(), "zh-CN".to_string())]);
        let url = "https://app.example.test/i18n.json";

        store_sample(&cache, url, None, &resp_h, &en_req, b"english");
        store_sample(&cache, url, None, &resp_h, &zh_req, b"chinese");

        assert!(matches!(
            cache.lookup_fetch("https://app.example.test", url, None, "GET", "default", &en_req, false),
            FetchCacheLookup::Hit(e) if e.body == b"english"
        ));
        let zh_entry = match cache.lookup_fetch(
            "https://app.example.test",
            url,
            None,
            "GET",
            "default",
            &zh_req,
            false,
        ) {
            FetchCacheLookup::Hit(e) => e,
            other => panic!("expected Hit for zh-CN, got {other:?}"),
        };
        assert_eq!(zh_entry.body, b"chinese");

        // 304 carrying Cache-Control: no-store must evict the zh-CN variant while leaving en-US intact.
        let no_store_304 = HashMap::from([("cache-control".to_string(), "no-store".to_string())]);
        let _ = cache.merge_304_fetch(
            "https://app.example.test",
            url,
            None,
            &zh_entry,
            &no_store_304,
            &zh_req,
            true,
            "h2",
        );
        assert!(matches!(
            cache.lookup_fetch(
                "https://app.example.test",
                url,
                None,
                "GET",
                "default",
                &zh_req,
                false
            ),
            FetchCacheLookup::Miss { .. }
        ));
        assert!(matches!(
            cache.lookup_fetch("https://app.example.test", url, None, "GET", "default", &en_req, false),
            FetchCacheLookup::Hit(e) if e.body == b"english"
        ));
    }

    #[test]
    fn fetch_cache_rejects_set_cookie_and_authorization_and_isolates_cookies() {
        let cache = HttpCache::for_session();
        let req_empty = HashMap::new();
        let mut sc_resp = HashMap::new();
        sc_resp.insert("cache-control".to_string(), "max-age=600".to_string());
        sc_resp.insert("set-cookie".to_string(), "sid=1".to_string());
        store_sample(
            &cache,
            "https://app.example.test/login",
            None,
            &sc_resp,
            &req_empty,
            b"secret",
        );
        assert!(matches!(
            cache.lookup_fetch(
                "https://app.example.test",
                "https://app.example.test/login",
                None,
                "GET",
                "default",
                &req_empty,
                false
            ),
            FetchCacheLookup::Miss { .. }
        ));

        let ok_resp = HashMap::from([("cache-control".to_string(), "max-age=600".to_string())]);
        let auth_req = HashMap::from([("Authorization".to_string(), "Bearer tok".to_string())]);
        store_sample(
            &cache,
            "https://app.example.test/auth",
            None,
            &ok_resp,
            &auth_req,
            b"priv",
        );
        assert!(matches!(
            cache.lookup_fetch(
                "https://app.example.test",
                "https://app.example.test/auth",
                None,
                "GET",
                "default",
                &auth_req,
                false
            ),
            FetchCacheLookup::Miss { .. }
        ));

        // Cookie fingerprint isolation (Wave C2).
        let fp_alice = super::super::cache_policy::cookie_fingerprint_str(Some("sid=alice"));
        let fp_bob = super::super::cache_policy::cookie_fingerprint_str(Some("sid=bob"));
        store_sample(
            &cache,
            "https://app.example.test/me",
            fp_alice,
            &ok_resp,
            &req_empty,
            b"alice",
        );
        assert!(matches!(
            cache.lookup_fetch(
                "https://app.example.test",
                "https://app.example.test/me",
                fp_alice,
                "GET",
                "default",
                &req_empty,
                false
            ),
            FetchCacheLookup::Hit(e) if e.body == b"alice"
        ));
        assert!(matches!(
            cache.lookup_fetch(
                "https://app.example.test",
                "https://app.example.test/me",
                fp_bob,
                "GET",
                "default",
                &req_empty,
                false
            ),
            FetchCacheLookup::Miss { .. }
        ));
    }
}
