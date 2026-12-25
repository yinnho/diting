//! `/search` orchestration façade: registry, cache, validation, fetch_top glue.
//!
//! Engine implementations live in `crate::search`; this module is the HTTP-facing
//! acquire path that fans out and optionally hydrates result bodies.

use super::fetch::fetch_url_text_with_cookies_async;
use crate::{SearchRequest, SearchResponse};

/// Error type for /search (separate from anyhow so we can map to HTTP status).
#[derive(Debug)]
pub enum SearchError {
    /// Internal error → 500
    Other(String),
    /// Caller error (unknown engine name, bad time_range) → 400
    BadRequest(String),
}

/// Shared search engine registry. LazyLock so engine clients are built once
/// on first use.
pub(crate) static SEARCH_REGISTRY: std::sync::LazyLock<crate::search::SearchEngineRegistry> =
    std::sync::LazyLock::new(crate::search::SearchEngineRegistry::new);

/// Live per-engine suspension state for /doctor.
pub(crate) async fn search_engine_health() -> Vec<crate::search::EngineHealth> {
    SEARCH_REGISTRY.health_snapshot().await
}

/// Validate a SearchRequest's engine filter and time_range before dispatch.
///
/// v0.3.1 Windows report P1-1: `engines: ["baidu"]` (or a typo like
/// "wechat") could silently yield zero results in 0.0s — an unknown name
/// filtered the registry to nothing, or the named engine was benched by a
/// CAPTCHA, and the response looked identical to "no results found". Two
/// of those three failures are caller errors and get a 400 with the valid
/// vocabulary; the suspension case is surfaced per-engine in the response
/// (`engine_errors`) instead. Catalog comes from the caller so tests drive
/// it against mock registries.
fn validate_search_request(
    catalog: &[(String, Vec<String>)],
    req: &crate::SearchRequest,
) -> Result<(), String> {
    if let Some(tr) = req.time_range.as_deref() {
        if crate::search::SearchTimeRange::parse(tr).is_none() {
            return Err(format!(
                "invalid time_range {tr:?}: expected one of day, week, month, year"
            ));
        }
    }
    if req.engines.is_empty() {
        return Ok(());
    }
    let requested: Vec<String> = req
        .categories
        .split(',')
        .map(|s| s.trim().to_string())
        .collect();
    for name in &req.engines {
        match catalog.iter().find(|(n, _)| n == name) {
            None => {
                let valid: Vec<&str> = catalog.iter().map(|(n, _)| n.as_str()).collect();
                return Err(format!(
                    "unknown engine {name:?}; valid engines: {} (also check GET /engines)",
                    valid.join(", ")
                ));
            }
            Some((_, cats)) => {
                if !cats.iter().any(|c| requested.contains(c)) {
                    return Err(format!(
                        "engine {name:?} does not serve category {:?} (it serves: {})",
                        req.categories,
                        cats.join(", ")
                    ));
                }
            }
        }
    }
    Ok(())
}

/// Rescue candidates for the fallback round (v0.3.2 Windows report #9):
/// the engines serving the requested categories that the caller did NOT
/// name. Non-empty only when an explicit `engines` filter errored in its
/// entirety — every named engine is in `engine_errors` — so a real
/// zero-hits answer from any surviving engine stands as-is and the
/// fallback never rewrites a deliberate engine choice that worked.
fn fallback_candidates(
    requested: &[String],
    categories: &str,
    engine_errors: &std::collections::BTreeMap<String, String>,
    catalog: &[(String, Vec<String>)],
) -> Vec<String> {
    if requested.is_empty() || !requested.iter().all(|e| engine_errors.contains_key(e)) {
        return Vec::new();
    }
    let cats: Vec<&str> = categories.split(',').map(|s| s.trim()).collect();
    catalog
        .iter()
        .filter(|(n, cs)| {
            !requested.iter().any(|r| r == n) && cs.iter().any(|c| cats.contains(&c.as_str()))
        })
        .map(|(n, _)| n.clone())
        .collect()
}

/// /search: native search across built-in engines (plus any additive plugin
/// `search_providers`), optionally grab body for top N results.
pub async fn do_search(req: SearchRequest) -> Result<SearchResponse, SearchError> {
    do_search_with_registry_and_plugins(
        &SEARCH_REGISTRY,
        crate::plugins::global_plugins().map(|m| m.as_ref()),
        req,
    )
    .await
}

/// [`do_search`] over a caller-supplied registry (tests drive mock engine
/// sets through the full orchestration, fallback round included).
#[cfg(test)]
pub(crate) async fn do_search_with_registry(
    registry: &crate::search::SearchEngineRegistry,
    req: SearchRequest,
) -> Result<SearchResponse, SearchError> {
    do_search_with_registry_and_plugins(registry, None, req).await
}

fn plugin_search_catalog(
    plugins: Option<&crate::plugins::PluginManager>,
) -> Vec<(String, Vec<String>)> {
    let Some(mgr) = plugins else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for slot in &mgr.slots {
        for p in &slot.spec.manifest.search_providers {
            out.push((p.clone(), vec!["general".into(), "plugin".into()]));
        }
    }
    out
}

async fn dispatch_additive_plugin_searches(
    plugins: Option<&crate::plugins::PluginManager>,
    req: &SearchRequest,
) -> (
    Vec<crate::SearchResultItem>,
    std::collections::BTreeMap<String, String>,
) {
    let Some(mgr) = plugins else {
        return (Vec::new(), std::collections::BTreeMap::new());
    };
    let requested_cats: Vec<&str> = req.categories.split(',').map(str::trim).collect();
    let cat_matches = requested_cats
        .iter()
        .any(|c| matches!(*c, "general" | "plugin"));

    let mut targets = Vec::new();
    for slot in &mgr.slots {
        for provider in &slot.spec.manifest.search_providers {
            let selected = if req.engines.is_empty() {
                cat_matches
            } else {
                req.engines.iter().any(|e| e == provider)
            };
            if selected {
                targets.push(provider.clone());
            }
        }
    }
    if targets.is_empty() {
        return (Vec::new(), std::collections::BTreeMap::new());
    }

    let mut items = Vec::new();
    let mut errors = std::collections::BTreeMap::new();
    let extra = serde_json::json!({
        "categories": req.categories,
        "language": req.language,
        "time_range": req.time_range,
    });
    for provider in targets {
        match crate::plugins::proxy::search_via_plugin(
            mgr,
            &provider,
            &req.q,
            req.max_results,
            extra.clone(),
        )
        .await
        {
            Ok(val) => {
                if let Some(arr) = val.get("results").and_then(|v| v.as_array()) {
                    let total = arr.len().max(1) as f64;
                    for (idx, row) in arr.iter().enumerate() {
                        let Some(url) = row.get("url").and_then(|v| v.as_str()) else {
                            continue;
                        };
                        let url_trimmed = url.trim();
                        if url_trimmed.is_empty()
                            || !url::Url::parse(url_trimmed)
                                .is_ok_and(|u| matches!(u.scheme(), "http" | "https"))
                        {
                            continue;
                        }
                        let title = row
                            .get("title")
                            .and_then(|v| v.as_str())
                            .unwrap_or(url)
                            .to_string();
                        let snippet = row
                            .get("snippet")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();
                        let score = ((total - idx as f64) / total).clamp(0.05, 1.0);
                        items.push(crate::SearchResultItem {
                            title,
                            url: url.to_string(),
                            snippet,
                            engines: vec![provider.clone()],
                            score,
                            content: None,
                            content_truncated: false,
                            fetch_error: None,
                            cookies: Vec::new(),
                            js_extract_result: row.get("extra").cloned(),
                            image_url: None,
                            source_url: None,
                            width: None,
                            height: None,
                        });
                    }
                }
            }
            Err(err) => {
                errors.insert(provider, format!("plugin: {err}"));
            }
        }
    }
    (items, errors)
}

pub(crate) async fn do_search_with_registry_and_plugins(
    registry: &crate::search::SearchEngineRegistry,
    plugins: Option<&crate::plugins::PluginManager>,
    req: SearchRequest,
) -> Result<SearchResponse, SearchError> {
    let native_catalog = registry.engine_catalog();
    let plugin_catalog = plugin_search_catalog(plugins);
    let mut full_catalog = native_catalog.clone();
    full_catalog.extend(plugin_catalog.iter().cloned());
    validate_search_request(&full_catalog, &req).map_err(SearchError::BadRequest)?;

    // Step 0: short-lived in-process cache (v0.3.1 Windows report P2-5: the
    // same query re-fired back-to-back paid the full ~12s every time). Same
    // TTL knob and eviction shape as the /fetch cache in main.rs.
    let cache_key = search_cache_key(&req);
    if let Some(cached) = search_cache_get(&cache_key) {
        return Ok(cached);
    }

    // Step 0.5: persistent-layer hit (offloaded from Tokio async worker).
    // Only applies to default-locale, unfiltered searches because the SQLite
    // row is keyed by (owner, query, categories) without engines/time_range/language.
    if req.fetch_top == 0
        && plugin_catalog.is_empty()
        && req.engines.is_empty()
        && req.time_range.is_none()
        && req.language.eq_ignore_ascii_case("zh-CN")
    {
        let q_lookup = req.q.clone();
        let cat_lookup = req.categories.clone();
        let persisted = tokio::task::spawn_blocking(move || {
            crate::store::lookup_search(crate::store::REST_OWNER, &q_lookup, &cat_lookup)
        })
        .await
        .ok()
        .flatten();
        if let Some((results_json, _ts)) = persisted {
            if let Ok(mut items) =
                serde_json::from_str::<Vec<crate::SearchResultItem>>(&results_json)
            {
                items.truncate(req.max_results);
                if !items.is_empty() {
                    tracing::debug!("do_search: persistent-layer hit ({} items)", items.len());
                    let n = items.len();
                    let resp = SearchResponse {
                        query: req.q,
                        number_of_results: n,
                        results: items,
                        captcha_events: Vec::new(),
                        engine_errors: std::collections::BTreeMap::new(),
                        fallback_engines: None,
                    };
                    search_cache_put(&cache_key, &resp);
                    return Ok(resp);
                }
            }
        }
    }

    // Step 1: native search via built-in engines (only pass native names in engine_filter
    // so requesting solely an additive plugin provider doesn't run all native engines).
    let native_only_filter: Vec<String> = req
        .engines
        .iter()
        .filter(|name| native_catalog.iter().any(|(n, _)| n == *name))
        .cloned()
        .collect();
    let run_native = req.engines.is_empty() || !native_only_filter.is_empty();

    let (mut items, mut captcha_events, mut engine_errors) = if run_native {
        let params = crate::search::SearchParams {
            language: req.language.clone(),
            pageno: 1,
            use_proxy: req.use_proxy,
            timeout_secs: 15,
            engine_filter: native_only_filter,
            time_range: req
                .time_range
                .as_deref()
                .and_then(crate::search::SearchTimeRange::parse),
        };
        let (it, _raw_total, ce, ee) = crate::search::native_search(
            registry,
            &req.q,
            params,
            &req.categories,
            req.max_results,
        )
        .await;
        (it, ce, ee)
    } else {
        (Vec::new(), Vec::new(), std::collections::BTreeMap::new())
    };

    let (plugin_items, plugin_errors) = dispatch_additive_plugin_searches(plugins, &req).await;
    engine_errors.extend(plugin_errors);
    if !plugin_items.is_empty() {
        for p_item in plugin_items {
            if let Some(existing) = items.iter_mut().find(|x| x.url == p_item.url) {
                for eng in p_item.engines {
                    if !existing.engines.contains(&eng) {
                        existing.engines.push(eng);
                    }
                }
                existing.score += p_item.score;
            } else {
                items.push(p_item);
            }
        }
        items.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        items.truncate(req.max_results);
    }

    // Step 1.5: fallback round. An explicit engines filter that failed in
    // its entirety (every named engine errored, zero results) is usually a
    // site-specific wall — the same query over the rest of the category's
    // engines still answers. The substitution is disclosed via
    // `fallback_engines`, never silent (v0.3.2 Windows report #9).
    let mut fallback_engines = None;
    if items.is_empty() {
        let rescue = fallback_candidates(
            &req.engines,
            &req.categories,
            &engine_errors,
            &registry.engine_catalog(),
        );
        if !rescue.is_empty() {
            tracing::info!(
                "search: engines {:?} all failed, retrying over {:?}",
                req.engines,
                rescue
            );
            let fb_params = crate::search::SearchParams {
                language: req.language.clone(),
                pageno: 1,
                use_proxy: req.use_proxy,
                timeout_secs: 15,
                engine_filter: rescue.clone(),
                time_range: req
                    .time_range
                    .as_deref()
                    .and_then(crate::search::SearchTimeRange::parse),
            };
            let (fb_items, _t, fb_events, fb_errors) = crate::search::native_search(
                registry,
                &req.q,
                fb_params,
                &req.categories,
                req.max_results,
            )
            .await;
            engine_errors.extend(fb_errors);
            captcha_events.extend(fb_events);
            if !fb_items.is_empty() {
                items = fb_items;
                fallback_engines = Some(rescue);
            }
        }
    }

    // Step 2: optionally grab body for the top fetch_top results (bounded concurrency).
    // Each fetch runs in its own blocking thread + current-thread runtime
    // (V8 is !Send), so spawn_blocking behind a semaphore gives isolation while
    // preventing large `fetch_top` values from spawning dozens of simultaneous V8
    // isolates and exhausting memory.
    const MAX_FETCH_TOP: usize = 20;
    const MAX_FETCH_TOP_CONCURRENCY: usize = 6;
    let n = req.fetch_top.min(MAX_FETCH_TOP).min(items.len());
    if n > 0 {
        let sem = std::sync::Arc::new(tokio::sync::Semaphore::new(MAX_FETCH_TOP_CONCURRENCY));
        let mut handles = Vec::with_capacity(n);
        for (i, item) in items.iter_mut().enumerate().take(n) {
            // Image results: `url` is a binary image link, not a page — fetching
            // it as HTML is meaningless. Leave content as None for images.
            if item.image_url.is_some() {
                continue;
            }
            // Scheme gate: only HTTP(S) results may be fetched by `fetch_top`
            // (blocks `file://` disclosure when `--allow-file-access` is set
            // and `data:` script execution).
            if !url::Url::parse(item.url.trim())
                .is_ok_and(|u| matches!(u.scheme(), "http" | "https"))
            {
                item.fetch_error = Some("unsupported url scheme for fetch_top".to_string());
                continue;
            }
            // robots.txt gates the body-grab too: /search must not become a
            // side door around the /fetch policy check. A denied item keeps
            // its result entry; only the content fetch is skipped, with the
            // reason in fetch_error so the agent can see why. Same for the
            // per-domain page budget — the reason text carries the stance.
            if let Err(reason) = crate::rate::check_domain(&item.url) {
                item.fetch_error = Some(reason);
                continue;
            }
            if let Err(reason) = crate::robots::assert_allowed(&item.url).await {
                item.fetch_error = Some(reason);
                continue;
            }
            let url = item.url.clone();
            let cookies = item.cookies.clone();
            let use_proxy = req.use_proxy;
            let wait = req.wait_secs;
            let max_chars = if req.max_chars_per == 0 {
                200_000
            } else {
                req.max_chars_per.min(200_000)
            };
            if !cookies.is_empty() {
                tracing::debug!(
                    "do_search: item {} url={} has {} cookies",
                    i,
                    url,
                    cookies.len()
                );
            }
            let sem_clone = sem.clone();
            handles.push(tokio::spawn(async move {
                let _permit = sem_clone.acquire_owned().await.ok();
                let res =
                    fetch_url_text_with_cookies_async(url, use_proxy, wait, max_chars, cookies)
                        .await;
                (i, res)
            }));
        }
        for h in handles {
            let (i, res) = h
                .await
                .map_err(|e| SearchError::Other(format!("fetch task panicked: {e}")))?;
            match res {
                Ok((content, truncated, final_url)) => {
                    // Redirect-hop re-check (#175): a result whose fetch
                    // redirected onto a robots-disallowed page keeps its
                    // entry but loses the body — same posture as the
                    // pre-fetch item gate above.
                    if !url::Url::parse(final_url.trim())
                        .is_ok_and(|u| matches!(u.scheme(), "http" | "https"))
                    {
                        items[i].fetch_error =
                            Some("redirected to unsupported url scheme".to_string());
                        continue;
                    }
                    if let Err(reason) = crate::robots::assert_allowed(&final_url).await {
                        items[i].fetch_error = Some(reason);
                        continue;
                    }
                    items[i].content = Some(content);
                    items[i].content_truncated = truncated;
                }
                Err(e) => {
                    items[i].fetch_error = Some(format!("{e}"));
                }
            }
        }
    }

    let mut resp = SearchResponse {
        query: req.q,
        // Post-merge, post-truncate count: equals results.len(). The old
        // pre-merge raw total drifted (19 vs 20 between identical queries)
        // and read as "max_results is ignored" to callers comparing it with
        // their cap (v0.3.1 Windows report P2-4).
        number_of_results: items.len(),
        results: items,
        captcha_events,
        engine_errors,
        fallback_engines,
    };
    // Section-locate hits against cached page samples (single blocking hop off
    // the Tokio async worker thread).
    {
        let targets: Vec<(usize, String)> = resp
            .results
            .iter()
            .take(10)
            .enumerate()
            .filter(|(_, item)| item.image_url.is_none() && !item.snippet.starts_with("[§ "))
            .map(|(idx, item)| (idx, item.url.clone()))
            .collect();
        if !targets.is_empty() {
            let query_owned = resp.query.clone();
            let sections = tokio::task::spawn_blocking(move || {
                let terms: Vec<&str> = query_owned.split_whitespace().collect();
                targets
                    .into_iter()
                    .filter_map(|(idx, url)| {
                        crate::store::section_for_hit(&url, &terms)
                            .filter(|s| !s.is_empty())
                            .map(|section| (idx, section))
                    })
                    .collect::<Vec<(usize, String)>>()
            })
            .await
            .unwrap_or_default();
            for (idx, section) in sections {
                if let Some(item) = resp.results.get_mut(idx) {
                    item.snippet = format!("[§ {section}] {}", item.snippet);
                }
            }
        }
    }

    // Cache successes and clean zeros only. A walled answer (0 results +
    // engine errors) is transient by nature — caching it for the full TTL
    // would keep serving the wall after it lifts (v0.3.2 Windows report:
    // the follow-up search hours later still paid for the morning's wall).
    if !resp.results.is_empty() || resp.engine_errors.is_empty() {
        search_cache_put(&cache_key, &resp);
    }
    Ok(resp)
}

/// Cache key: SHA-256 of the request fields that change the response, keeping
/// cache map keys fixed-size (64 hex chars) even for huge queries.
fn search_cache_key(req: &SearchRequest) -> String {
    use sha2::{Digest as _, Sha256};
    let mut h = Sha256::new();
    for field in [
        req.q.as_str(),
        req.categories.as_str(),
        req.language.as_str(),
        req.time_range.as_deref().unwrap_or(""),
    ] {
        h.update((field.len() as u64).to_le_bytes());
        h.update(field.as_bytes());
    }
    h.update((req.max_results as u64).to_le_bytes());
    h.update((req.fetch_top as u64).to_le_bytes());
    h.update((req.max_chars_per as u64).to_le_bytes());
    h.update(req.wait_secs.to_le_bytes());
    h.update([u8::from(req.use_proxy)]);
    h.update((req.engines.len() as u64).to_le_bytes());
    for eng in &req.engines {
        h.update((eng.len() as u64).to_le_bytes());
        h.update(eng.as_bytes());
    }
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// Max cached searches before eviction. Search responses (with fetch_top
/// bodies) are large, so this stays well under the /fetch cache's 256.
const SEARCH_CACHE_CAPACITY: usize = 64;
const MAX_CACHED_SEARCH_BYTES: usize = 2 * 1024 * 1024;
/// Default total byte budget for `SEARCH_CACHE` (16 MiB; overridable via
/// `DITING_SEARCH_CACHE_MB`).
const DEFAULT_SEARCH_CACHE_MB: usize = 16;

static SEARCH_CACHE: std::sync::LazyLock<super::TtlCache<SearchResponse>> =
    std::sync::LazyLock::new(|| {
        super::register_idle_cache_clearer(clear_search_cache);
        super::TtlCache::new(SEARCH_CACHE_CAPACITY)
    });

fn clear_search_cache() {
    let _write_guard = SEARCH_CACHE_WRITE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    SEARCH_CACHE.clear();
}
/// Serializes byte-budget eviction + insert so concurrent `/search` puts never
/// interleave between reclaiming space and inserting into `SEARCH_CACHE`.
static SEARCH_CACHE_WRITE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn parse_search_cache_budget_bytes(raw: Option<&str>, default_mb: usize) -> usize {
    raw.and_then(|s| s.trim().parse::<usize>().ok())
        .unwrap_or(default_mb)
        .saturating_mul(1024 * 1024)
}

fn search_cache_max_bytes() -> usize {
    parse_search_cache_budget_bytes(
        std::env::var("DITING_SEARCH_CACHE_MB").ok().as_deref(),
        DEFAULT_SEARCH_CACHE_MB,
    )
}

fn search_response_approx_bytes(resp: &SearchResponse) -> usize {
    let results_bytes: usize = resp
        .results
        .iter()
        .map(|r| {
            r.title
                .len()
                .saturating_add(r.url.len())
                .saturating_add(r.snippet.len())
                .saturating_add(r.content.as_deref().map_or(0, str::len))
                .saturating_add(r.fetch_error.as_deref().map_or(0, str::len))
                .saturating_add(r.image_url.as_deref().map_or(0, str::len))
                .saturating_add(r.source_url.as_deref().map_or(0, str::len))
                .saturating_add(r.engines.iter().map(String::len).sum::<usize>())
        })
        .fold(0usize, usize::saturating_add);
    let err_bytes: usize = resp
        .engine_errors
        .iter()
        .map(|(k, v)| k.len().saturating_add(v.len()))
        .fold(0usize, usize::saturating_add);
    resp.query
        .len()
        .saturating_add(results_bytes)
        .saturating_add(err_bytes)
}

fn search_cache_get(key: &str) -> Option<SearchResponse> {
    SEARCH_CACHE.get(key, crate::cache_ttl_secs())
}

fn search_cache_put_with_budget(
    cache: &super::TtlCache<SearchResponse>,
    key: &str,
    resp: &SearchResponse,
    ttl: u64,
    max_total_bytes: usize,
) {
    if ttl == 0 || max_total_bytes == 0 {
        return;
    }
    let approx_bytes = search_response_approx_bytes(resp);
    if approx_bytes > MAX_CACHED_SEARCH_BYTES || approx_bytes > max_total_bytes {
        return;
    }
    if let Ok(mut entries) = cache.entries.lock() {
        let mut total_bytes: usize = entries
            .iter()
            .filter(|(k, _)| k.as_str() != key)
            .map(|(_, (_, v))| search_response_approx_bytes(v))
            .fold(0usize, usize::saturating_add);
        if total_bytes.saturating_add(approx_bytes) > max_total_bytes {
            let now = crate::now_secs();
            entries.retain(|_, (ts, _)| now.saturating_sub(*ts) < ttl);
            total_bytes = entries
                .iter()
                .filter(|(k, _)| k.as_str() != key)
                .map(|(_, (_, v))| search_response_approx_bytes(v))
                .fold(0usize, usize::saturating_add);
            while total_bytes.saturating_add(approx_bytes) > max_total_bytes {
                let oldest = entries
                    .iter()
                    .filter(|(k, _)| k.as_str() != key)
                    .min_by_key(|(k, (ts, _))| (*ts, k.as_str()))
                    .map(|(k, _)| k.clone());
                let Some(oldest_key) = oldest else {
                    break;
                };
                if let Some((_, removed)) = entries.remove(&oldest_key) {
                    total_bytes =
                        total_bytes.saturating_sub(search_response_approx_bytes(&removed));
                }
            }
        }
    }
    cache.put(key, resp, ttl);
}

fn search_cache_put(key: &str, resp: &SearchResponse) {
    let _write_guard = SEARCH_CACHE_WRITE_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    search_cache_put_with_budget(
        &SEARCH_CACHE,
        key,
        resp,
        crate::cache_ttl_secs(),
        search_cache_max_bytes(),
    );
}

#[cfg(test)]
mod round60_tests {
    use super::*;

    #[test]
    fn round60_search_cache_key_is_fixed_sha256_and_skips_oversized() {
        let req = SearchRequest {
            q: "a".repeat(256 * 1024),
            categories: "general".to_string(),
            language: "auto".to_string(),
            max_results: 10,
            fetch_top: 0,
            max_chars_per: 4000,
            wait_secs: 0,
            use_proxy: false,
            time_range: None,
            engines: vec![],
        };
        let key = search_cache_key(&req);
        assert_eq!(key.len(), 64);
        assert!(key.bytes().all(|b| b.is_ascii_hexdigit()));

        let huge_resp = SearchResponse {
            query: "huge".to_string(),
            number_of_results: 1,
            results: vec![crate::SearchResultItem {
                title: "t".to_string(),
                url: "https://example.com".to_string(),
                snippet: "s".to_string(),
                engines: vec![],
                score: 1.0,
                content: Some("x".repeat(MAX_CACHED_SEARCH_BYTES + 1024)),
                content_truncated: false,
                fetch_error: None,
                cookies: vec![],
                js_extract_result: None,
                image_url: None,
                source_url: None,
                width: None,
                height: None,
            }],
            captcha_events: vec![],
            engine_errors: Default::default(),
            fallback_engines: None,
        };
        let unique_key = format!("round60_huge_{}", key);
        search_cache_put(&unique_key, &huge_resp);
        assert!(search_cache_get(&unique_key).is_none());
    }

    #[test]
    fn search_cache_evicts_expired_then_oldest_on_byte_budget() {
        let cache = super::super::TtlCache::new(SEARCH_CACHE_CAPACITY);
        let ttl = 600;
        let budget = 250 * 1024;
        let now = crate::now_secs();

        let make_resp = |query: &str, body_bytes: usize| SearchResponse {
            query: query.to_string(),
            number_of_results: 1,
            results: vec![crate::SearchResultItem {
                title: "t".to_string(),
                url: "https://example.com".to_string(),
                snippet: "s".to_string(),
                engines: vec!["baidu".to_string()],
                score: 1.0,
                content: Some("x".repeat(body_bytes)),
                content_truncated: false,
                fetch_error: None,
                cookies: vec![],
                js_extract_result: None,
                image_url: None,
                source_url: None,
                width: None,
                height: None,
            }],
            captcha_events: vec![],
            engine_errors: Default::default(),
            fallback_engines: None,
        };

        {
            let mut entries = cache.entries.lock().unwrap();
            entries.insert("expired".to_string(), (0, make_resp("exp", 100 * 1024)));
            entries.insert(
                "older".to_string(),
                (now.saturating_sub(20), make_resp("old", 100 * 1024)),
            );
        }

        // Over budget: expired entry evicted first, fresh "older" entry kept.
        search_cache_put_with_budget(
            &cache,
            "fresh",
            &make_resp("fresh", 100 * 1024),
            ttl,
            budget,
        );
        assert!(cache.get("expired", ttl).is_none());
        assert!(cache.get("older", ttl).is_some());
        assert!(cache.get("fresh", ttl).is_some());

        // Over budget again: oldest fresh entry ("older") evicted.
        search_cache_put_with_budget(
            &cache,
            "newest",
            &make_resp("newest", 100 * 1024),
            ttl,
            budget,
        );
        assert!(cache.get("older", ttl).is_none());
        assert!(cache.get("fresh", ttl).is_some());
        assert!(cache.get("newest", ttl).is_some());

        // Oversized entry (> budget) skipped without evicting live entries.
        search_cache_put_with_budget(
            &cache,
            "too_big",
            &make_resp("big", 300 * 1024),
            ttl,
            budget,
        );
        assert!(cache.get("too_big", ttl).is_none());
        assert!(cache.get("fresh", ttl).is_some());
        assert!(cache.get("newest", ttl).is_some());

        let total_bytes: usize = cache
            .entries
            .lock()
            .unwrap()
            .values()
            .map(|(_, v)| search_response_approx_bytes(v))
            .sum();
        assert!(
            total_bytes <= budget,
            "search cache bytes {total_bytes} exceeded budget {budget}"
        );

        assert_eq!(
            parse_search_cache_budget_bytes(None, DEFAULT_SEARCH_CACHE_MB),
            16 * 1024 * 1024
        );
        assert_eq!(
            parse_search_cache_budget_bytes(Some("32"), DEFAULT_SEARCH_CACHE_MB),
            32 * 1024 * 1024
        );
        assert_eq!(
            parse_search_cache_budget_bytes(Some("0"), DEFAULT_SEARCH_CACHE_MB),
            0
        );
        assert_eq!(
            parse_search_cache_budget_bytes(Some("bad"), DEFAULT_SEARCH_CACHE_MB),
            16 * 1024 * 1024
        );
    }
}
