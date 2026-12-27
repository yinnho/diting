pub mod arxiv;
pub mod baidu;
pub mod baidu_images;
pub mod bing;
pub mod bing_images;
pub mod bing_news;
pub mod duckduckgo;
pub mod github_repos;
pub mod hn;
pub mod hongguo;
pub mod huggingface;
pub mod mdn;
pub mod meilisearch;
pub mod npm;
pub mod openalex;
pub mod pypi;
pub mod rubygems;
pub mod sogou;
pub mod sogou_wechat;
pub mod stackexchange;
pub mod wikipedia;

mod captcha;
mod dual_path;
mod obs;
mod query_plan;
mod validate;

#[cfg(test)]
mod tests;

pub use dual_path::{get_api_direct_first_if, get_direct_first, get_direct_first_if};
pub use obs::search_obs_snapshot;
#[cfg(test)]
pub use validate::BodyRejectClass;
pub use validate::classify_rejected_body;

use captcha::{
    CaptchaPolicy, bing_news_enabled, captcha_policy, captcha_suspend_duration, disabled_engines,
};
use obs::{SEARCH_OBS, obs_inc};

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use tokio::sync::RwLock;
use url::Url;

use crate::SearchResultItem;

/// RFC 3986 unreserved set excluded — byte-identical to `urlencoding::encode`.
const UNRESERVED_ENCODE_SET: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~');

pub(crate) fn encode_query_component(s: &str) -> std::borrow::Cow<'_, str> {
    utf8_percent_encode(s, UNRESERVED_ENCODE_SET).into()
}

// ---------------------------------------------------------------------------
// Core types
// ---------------------------------------------------------------------------

/// Freshness window for news-style queries. Engines without a server-side
/// filter (or a dated response body to filter on) ignore it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchTimeRange {
    Day,
    Week,
    Month,
    Year,
}

impl SearchTimeRange {
    /// Parse the API vocabulary ("day"|"week"|"month"|"year").
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "day" => Some(Self::Day),
            "week" => Some(Self::Week),
            "month" => Some(Self::Month),
            "year" => Some(Self::Year),
            _ => None,
        }
    }
}

/// Parameters passed from the /search API request, adapted for engine use.
pub struct SearchParams {
    pub language: String,
    pub pageno: usize,
    pub use_proxy: bool,
    pub timeout_secs: u64,
    /// Restrict to these engine names; empty = all eligible engines for the category.
    pub engine_filter: Vec<String>,
    /// Freshness window; None = no restriction.
    pub time_range: Option<SearchTimeRange>,
}

/// Image-specific result fields. Populated only for `images`-category results.
/// Kept in a sub-struct so general-result construction sites only add
/// `image: None` instead of four separate fields.
#[derive(Debug, Clone)]
pub struct ImageResult {
    /// Binary direct link to the image — `curl -o` downloadable as jpg/png.
    /// NOT the URL of the page where the image appears.
    pub image_url: String,
    /// Page where the image appears (attribution / source tracing).
    pub source_url: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
}

/// A single raw result from one engine, before merging.
#[derive(Debug, Clone)]
pub struct RawSearchResult {
    pub title: String,
    pub url: String,
    pub snippet: String,
    pub engine: String,
    /// Position-based score: N - position (0-indexed).
    pub score: f64,
    /// Cookies needed to fetch this URL (e.g. sogou session cookies for
    /// /link redirect URLs). Passed to the diting browser during fetch.
    pub cookies: Vec<String>,
    /// Reserved structured-extraction payload for this result. No engine
    /// populates it today; kept in the API shape for the extraction tier.
    pub js_extract_result: Option<serde_json::Value>,
    /// Present only for `images`-category results. None for general results.
    pub image: Option<ImageResult>,
}

/// Error from a single engine.
#[derive(Debug)]
pub enum SearchEngineError {
    /// Engine hit a CAPTCHA; should be suspended. Carries metadata for reporting.
    Captcha {
        url: String,
        captcha_type: Option<crate::captcha::CaptchaType>,
    },
    /// Network / parse error; transient, do not suspend.
    Transient(String),
    /// Engine is currently suspended (skipped).
    Suspended,
}

// ---------------------------------------------------------------------------
// SearchEngine trait
// ---------------------------------------------------------------------------

#[async_trait]
pub trait SearchEngine: Send + Sync {
    fn name(&self) -> &str;
    fn categories(&self) -> &[&str];
    /// Minimum CAPTCHA suspension for this engine. Override for engines
    /// whose anti-spider cooldown requires a longer minimum suspension.
    fn base_captcha_suspend(&self) -> Duration {
        Duration::from_secs(300)
    }
    /// Execute a search. The engine holds and picks its own HTTP client.
    async fn search(
        &self,
        query: &str,
        params: SearchParams,
    ) -> Result<Vec<RawSearchResult>, SearchEngineError>;
}

// ---------------------------------------------------------------------------
// SearchEngineRegistry
// ---------------------------------------------------------------------------

/// Per-engine suspension and backoff state.
struct EngineSuspendState {
    /// Resume time if currently suspended.
    resume_at: Option<std::time::Instant>,
    /// Consecutive CAPTCHA count. Reset on success or expiry.
    captcha_count: u32,
    /// Consecutive transient failures (network/parse). Three in a row
    /// cools the engine for a short window — softer than the CAPTCHA
    /// ladder because transients are usually the network's fault, not
    /// the engine's, but a persistently dead route shouldn't be
    /// re-dialled on every query for its full 15s timeout.
    transient_streak: u32,
    /// On probation after a transient cooldown: participating again, but
    /// its hits merge at a discount until the first clean success — a
    /// flaky engine's barely-parsable answers shouldn't outrank steady
    /// ones until it proves itself.
    on_probation: bool,
}

pub struct SearchEngineRegistry {
    engines: Vec<Arc<dyn SearchEngine>>,
    /// Per-engine suspension + CAPTCHA backoff state.
    state: Arc<RwLock<HashMap<String, EngineSuspendState>>>,
}

impl SearchEngineRegistry {
    pub fn new() -> Self {
        let mut registry = SearchEngineRegistry {
            engines: Vec::new(),
            state: Arc::new(RwLock::new(HashMap::new())),
        };

        // Register engines; each holds its own client.
        // DITING_DISABLE_ENGINES / DITING_BING_NEWS=0 drop names
        // before register — CN research ops use this to silence bing_news.
        let disabled = disabled_engines();
        let mut register = |engine: Arc<dyn SearchEngine>| {
            let name = engine.name().to_string();
            if disabled.contains(&name.to_ascii_lowercase()) {
                tracing::info!("search: engine {name} disabled via DITING_DISABLE_ENGINES");
                return;
            }
            tracing::info!("search: registered engine {name}");
            registry.engines.push(engine);
        };
        register(Arc::new(baidu::BaiduEngine::new()));
        register(Arc::new(baidu_images::BaiduImagesEngine::new()));
        register(Arc::new(bing::BingEngine::new()));
        register(Arc::new(bing_images::BingImagesEngine::new()));
        register(Arc::new(sogou::SogouEngine::new()));
        register(Arc::new(sogou_wechat::SogouWechatEngine::new()));
        register(Arc::new(duckduckgo::DuckDuckGoEngine::new()));
        register(Arc::new(wikipedia::WikipediaEngine::new()));
        register(Arc::new(stackexchange::StackExchangeEngine::new()));
        register(Arc::new(mdn::MdnEngine::new()));
        register(Arc::new(github_repos::GithubEngine::new()));
        register(Arc::new(arxiv::ArxivEngine::new()));
        if bing_news_enabled() {
            register(Arc::new(bing_news::BingNewsEngine::new()));
        } else {
            tracing::info!("search: engine bing_news disabled via DITING_BING_NEWS");
        }
        register(Arc::new(huggingface::HuggingFaceEngine::new()));
        register(Arc::new(hn::HnEngine::new()));
        register(Arc::new(hongguo::HongguoEngine::new()));
        register(Arc::new(npm::NpmEngine::new()));
        register(Arc::new(pypi::PypiEngine::new()));
        register(Arc::new(rubygems::RubygemsEngine::new()));
        register(Arc::new(openalex::OpenalexEngine::new()));
        if let Some(meili) = meilisearch::MeilisearchEngine::from_env() {
            tracing::info!("search: registered engine meilisearch (private index)");
            register(Arc::new(meili));
        }

        registry
    }

    /// Registry from a caller-supplied engine list — the production set is
    /// fixed in `new()`, but the fallback/orchestration layer above (and
    /// its tests) needs to drive `native_search` against a controlled set
    /// of engines (e.g. one that always walls, one that answers).
    /// Test-only: the binary crate exports nothing, so an un-gated
    /// constructor reads as dead code in non-test builds.
    #[cfg(test)]
    pub fn with_engines(engines: Vec<Arc<dyn SearchEngine>>) -> Self {
        SearchEngineRegistry {
            engines,
            state: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    /// Suspend an engine after CAPTCHA, using progressive backoff.
    /// Duration is max(backoff_ladder, engine's base_captcha_suspend).
    /// Returns the engine's consecutive-CAPTCHA count after the increment
    /// (the backoff-ladder step), which callers surface in CaptchaEvent.
    async fn suspend_engine(&self, name: &str, base_suspend: Duration) -> u32 {
        let mut state = self.state.write().await;
        let s = state.entry(name.to_string()).or_insert(EngineSuspendState {
            resume_at: None,
            captcha_count: 0,
            transient_streak: 0,
            on_probation: false,
        });
        s.captcha_count += 1;
        let duration = captcha_suspend_duration(s.captcha_count, base_suspend);
        let resume_at = std::time::Instant::now() + duration;
        s.resume_at = Some(resume_at);
        obs_inc(&SEARCH_OBS.captcha_suspend_total);
        let policy = match captcha_policy() {
            CaptchaPolicy::Suspend => "suspend",
            CaptchaPolicy::Demote => "demote",
        };
        tracing::warn!(
            "search: engine {} suspended for {:?} (CAPTCHA #{}, policy={})",
            name,
            duration,
            s.captcha_count,
            policy
        );
        s.captcha_count
    }

    /// Record a transient failure; returns true when this strike landed
    /// the engine in a 90s cooldown. The streak resets on any success.
    async fn record_transient(&self, name: &str) -> bool {
        let mut state = self.state.write().await;
        let s = state.entry(name.to_string()).or_insert(EngineSuspendState {
            resume_at: None,
            captcha_count: 0,
            transient_streak: 0,
            on_probation: false,
        });
        s.transient_streak += 1;
        if s.transient_streak >= 3 {
            s.resume_at = Some(std::time::Instant::now() + Duration::from_secs(90));
            s.transient_streak = 0;
            s.on_probation = true;
            tracing::warn!(
                "search: engine {} cooled down 90s (3 consecutive transients)",
                name
            );
            true
        } else {
            false
        }
    }

    async fn reset_transient_streak(&self, name: &str) {
        let mut state = self.state.write().await;
        if let Some(s) = state.get_mut(name) {
            s.transient_streak = 0;
            s.on_probation = false; // clean success ends probation
        }
    }

    /// Whether this engine's hits should merge at a discount right now.
    async fn on_probation(&self, name: &str) -> bool {
        self.state
            .read()
            .await
            .get(name)
            .is_some_and(|s| s.on_probation)
    }

    /// Reset CAPTCHA count for an engine after a successful search.
    async fn reset_captcha_count(&self, name: &str) {
        let mut state = self.state.write().await;
        if let Some(s) = state.get_mut(name) {
            s.captcha_count = 0;
        }
    }

    /// Clean up expired suspensions and reset their backoff counts so
    /// the engine starts fresh after the cooldown period.
    async fn cleanup_suspensions(&self) {
        // Fast path: check under read lock if there's anything to clean up.
        {
            let state = self.state.read().await;
            let now = std::time::Instant::now();
            let needs_cleanup = state
                .values()
                .any(|s| s.resume_at.is_some_and(|t| t <= now));
            if !needs_cleanup {
                return;
            }
        }
        let mut state = self.state.write().await;
        let now = std::time::Instant::now();
        state.retain(|_, s| {
            if let Some(resume_at) = s.resume_at
                && resume_at <= now
            {
                s.resume_at = None;
                s.captcha_count = 0;
            }
            s.resume_at.is_some() || s.captcha_count > 0
        });
    }

    /// Catalog for discovery/validation: every registered engine's name and
    /// the categories it serves. Owned strings — the trait's borrowed
    /// returns don't outlive the registry lock-free read.
    pub fn engine_catalog(&self) -> Vec<(String, Vec<String>)> {
        self.engines
            .iter()
            .map(|e| {
                (
                    e.name().to_string(),
                    e.categories().iter().map(|c| c.to_string()).collect(),
                )
            })
            .collect()
    }

    /// Live per-engine suspension state for /doctor: who is currently
    /// benched, until when, and how many CAPTCHAs stacked up.
    pub async fn health_snapshot(&self) -> Vec<EngineHealth> {
        self.cleanup_suspensions().await;
        let state = self.state.read().await;
        let now = std::time::Instant::now();
        self.engines
            .iter()
            .map(|e| {
                let name = e.name();
                let (suspended, remaining, count, streak) = match state.get(name) {
                    Some(s) => match s.resume_at {
                        Some(t) if t > now => (
                            true,
                            (t - now).as_secs(),
                            s.captcha_count,
                            s.transient_streak,
                        ),
                        _ => (false, 0, s.captcha_count, s.transient_streak),
                    },
                    None => (false, 0, 0, 0),
                };
                let probation = state.get(name).is_some_and(|s| s.on_probation);
                EngineHealth {
                    name: name.to_string(),
                    categories: e.categories().iter().map(|c| c.to_string()).collect(),
                    suspended,
                    suspend_remaining_secs: remaining,
                    captcha_count: count,
                    transient_streak: streak,
                    on_probation: probation,
                    available: !suspended,
                }
            })
            .collect()
    }
}

/// One engine's health row for /doctor and /engines.
pub struct EngineHealth {
    pub name: String,
    pub categories: Vec<String>,
    pub suspended: bool,
    pub suspend_remaining_secs: u64,
    pub captcha_count: u32,
    /// Current consecutive transient failures (resets on success; 3 lands
    /// a 90s cooldown). An engine at 2 is one bad hop from being benched.
    pub transient_streak: u32,
    /// Post-cooldown discount state (merges at half weight until one
    /// clean success).
    pub on_probation: bool,
    /// `!suspended` — the set callers can actually use right now.
    pub available: bool,
}

// ---------------------------------------------------------------------------
// Native search: concurrent dispatch + merge/dedup
// ---------------------------------------------------------------------------

/// Execute native search across all eligible engines, merge and dedup results.
/// Also returns per-engine error reasons (transient failures, CAPTCHA
/// suspensions, task panics) so a zero-result response explains itself
/// instead of silently reporting nothing (v0.3.1 Windows report P1-1: a
/// filtered engine that fails looks identical to "no results found").
pub async fn native_search(
    registry: &SearchEngineRegistry,
    query: &str,
    params: SearchParams,
    categories: &str,
    max_results: usize,
) -> (
    Vec<SearchResultItem>,
    usize,
    Vec<crate::captcha::CaptchaEvent>,
    std::collections::BTreeMap<String, String>,
) {
    registry.cleanup_suspensions().await;

    // Parse `site:<domain>` clauses and query terms once for routing + scoring.
    let plan = query_plan::QueryPlan::parse(query);
    let has_explicit_filter = !params.engine_filter.is_empty();

    // Filter engines by category + `site:<domain>` routing.
    let requested: Vec<&str> = categories.split(',').map(|s| s.trim()).collect();
    let cjk_heavy = is_cjk_heavy(if plan.clean_query.is_empty() {
        query
    } else {
        &plan.clean_query
    });
    // Explicit engine_filter always wins; otherwise CJK-heavy general queries
    // drop registry/AI engines that fuzzy-match Chinese into irrelevant
    // English hits (measured: huggingface/arxiv-class noise on TCM queries).
    let general_only = requested.iter().all(|c| *c == "general")
        || (requested.contains(&"general")
            && !requested.iter().any(|c| {
                matches!(
                    *c,
                    "code" | "packages" | "ai" | "academic" | "news" | "images"
                )
            }));
    let has_github_token = std::env::var("GITHUB_TOKEN")
        .ok()
        .or_else(|| std::env::var("GH_TOKEN").ok())
        .is_some_and(|v| !v.trim().is_empty());
    let eligible: Vec<(Arc<dyn SearchEngine>, String)> = registry
        .engines
        .iter()
        .filter(|e| {
            !has_explicit_filter || params.engine_filter.iter().any(|n| n.as_str() == e.name())
        })
        .filter_map(|e| {
            let in_cats = e.categories().iter().any(|c| requested.contains(c));
            let engine_q = plan.engine_query_and_allowed(e.name(), in_cats, has_explicit_filter)?;
            if !has_explicit_filter
                && plan.site_domains.is_empty()
                && general_only
                && e.name() == "github"
                && !has_github_token
                && !plan.github_should_run_unauthenticated()
            {
                return None;
            }
            if !has_explicit_filter
                && plan.site_domains.is_empty()
                && cjk_heavy
                && general_only
                && is_cjk_noise_engine(e.name())
            {
                tracing::debug!(
                    "search: skipping engine {} for CJK-heavy general query",
                    e.name()
                );
                return None;
            }
            Some((Arc::clone(e), engine_q))
        })
        .collect();

    // Dispatch to all eligible engines concurrently.
    let mut handles = Vec::with_capacity(eligible.len());
    for (engine, engine_query) in eligible {
        let name = engine.name().to_string();
        let query = engine_query;
        let params = SearchParams {
            language: params.language.clone(),
            pageno: params.pageno.clamp(1, 1000),
            use_proxy: params.use_proxy,
            timeout_secs: params.timeout_secs,
            engine_filter: Vec::new(),
            time_range: params.time_range,
        };

        let state = registry.state.clone();

        handles.push((
            name.clone(),
            tokio::spawn(async move {
                // Check suspension inside the task.
                {
                    let s = state.read().await;
                    if let Some(es) = s.get(&name)
                        && let Some(resume_at) = es.resume_at
                        && std::time::Instant::now() < resume_at
                    {
                        return (name, Err(SearchEngineError::Suspended));
                    }
                }

                obs_inc(&SEARCH_OBS.engine_dispatch_total);
                if name == "bing_news" {
                    obs_inc(&SEARCH_OBS.bing_news_attempt_total);
                }
                let result = engine.search(&query, params).await;
                (name, result)
            }),
        ));
    }

    // Collect results.
    let mut all_results: Vec<RawSearchResult> = Vec::new();
    let mut total_count = 0usize;
    let mut captcha_events: Vec<crate::captcha::CaptchaEvent> = Vec::new();
    let mut engine_errors: std::collections::BTreeMap<String, String> =
        std::collections::BTreeMap::new();

    // Overall deadline: a hung engine must not hold the whole /search.
    // Engines carry their own client timeouts (~15s), but the merge waited
    // for EVERY handle — one slow proxy route pinned the response. We
    // collect until the deadline (env-tunable), then return with what
    // arrived; late engines surface as `slow` in engine_errors so the
    // response explains its own shape.
    let deadline = {
        let secs = std::env::var("DITING_SEARCH_DEADLINE_SECS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(9);
        tokio::time::Instant::now() + Duration::from_secs(secs.clamp(1, 3_600))
    };
    for (handle_name, handle) in handles {
        match tokio::time::timeout_at(deadline, handle).await {
            Ok(Ok((name, Ok(mut results)))) => {
                // Rescale this engine's batch to (0,1]: engines score
                // `total - i` (position), so a 50-hit engine and a 5-hit
                // engine previously merged on utterly different scales —
                // verbosity decided consensus weight. After rescale, every
                // engine's top hit is 1.0 and cross-engine consensus sums
                // fairly.
                let max = results
                    .iter()
                    .map(|r| r.score)
                    .fold(f64::NEG_INFINITY, f64::max);
                let probation = registry.on_probation(&name).await;
                if max > 0.0 {
                    for r in results.iter_mut() {
                        r.score = (r.score / max).clamp(0.0, 1.0);
                        if probation {
                            // Post-cooldown probation: the engine just proved
                            // flaky three times in a row — its hits stay in
                            // the merge at half weight until one clean answer.
                            r.score *= 0.5;
                        }
                    }
                }
                total_count += results.len();
                all_results.extend(results);
                registry.reset_captcha_count(&name).await;
                registry.reset_transient_streak(&name).await;
            }
            Ok(Ok((name, Err(SearchEngineError::Captcha { url, captcha_type })))) => {
                let base_suspend = registry
                    .engines
                    .iter()
                    .find(|e| e.name() == name)
                    .map(|e| e.base_captcha_suspend())
                    .unwrap_or(Duration::from_secs(300));
                let hit_count = registry.suspend_engine(&name, base_suspend).await;
                captcha_events.push(crate::captcha::CaptchaEvent {
                    engine: name.clone(),
                    captcha_type: captcha_type.unwrap_or(crate::captcha::CaptchaType::Unknown),
                    url,
                    detected_at: crate::now_secs(),
                    hit_count,
                    auto_solve_attempted: false,
                    auto_solve_succeeded: false,
                });
                engine_errors.insert(
                    name,
                    "CAPTCHA hit — engine suspended, other engines still serve results".into(),
                );
            }
            Ok(Ok((name, Err(SearchEngineError::Transient(msg))))) => {
                tracing::warn!("search: engine {} transient error: {}", name, msg);
                let cooled = registry.record_transient(&name).await;
                engine_errors.insert(
                    name,
                    if cooled {
                        format!("transient: {msg} — 3 in a row, engine cooling down for 90s")
                    } else {
                        format!("transient: {msg}")
                    },
                );
            }
            Ok(Ok((name, Err(SearchEngineError::Suspended)))) => {
                let (remaining, is_captcha) = {
                    let state = registry.state.read().await;
                    state
                        .get(&name)
                        .map(|s| {
                            (
                                s.resume_at
                                    .map(|t| {
                                        t.saturating_duration_since(std::time::Instant::now())
                                            .as_secs()
                                    })
                                    .unwrap_or(0),
                                s.captcha_count > 0,
                            )
                        })
                        .unwrap_or((0, false))
                };
                tracing::debug!("search: engine {} skipped (suspended)", name);
                engine_errors.insert(
                    name,
                    if is_captcha {
                        format!("skipped: CAPTCHA suspension, resumes in {remaining}s")
                    } else {
                        format!(
                            "skipped: cooling down after repeated transient failures, resumes in {remaining}s"
                        )
                    },
                );
            }
            // Deadline hit while this engine was still in flight. Elapsed is
            // just another Err to a bare arm — so there deliberately is no
            // bare Err arm here (it would be unreachable and swallow this
            // one's meaning); task panics arrive as Ok(Err(JoinError)).
            Err(_elapsed) => {
                tracing::warn!("search: engine {} missed the overall deadline", handle_name);
                obs_inc(&SEARCH_OBS.engine_deadline_miss_total);
                engine_errors.insert(
                    handle_name,
                    "slow: exceeded the overall search deadline — results returned without this engine".into(),
                );
            }
            Ok(Err(e)) => {
                tracing::error!("search: engine task panicked: {}", e);
                engine_errors.insert(handle_name, format!("engine task panicked: {e}"));
            }
        }
    }

    // Merge, enforce explicit `site:<domain>` filters, apply query-term
    // relevance weighting, and dedup.
    let merged = merge_results_with_plan(all_results, max_results, params.time_range, &plan);
    (merged, total_count, captcha_events, engine_errors)
}

// ---------------------------------------------------------------------------
// Merge and dedup
// ---------------------------------------------------------------------------

/// Normalize a URL for dedup: lowercase scheme+host, strip trailing /, strip
/// common tracking params, strip www. prefix.
fn normalize_url(raw: &str) -> String {
    let Ok(mut url) = Url::parse(raw) else {
        return raw.to_lowercase();
    };

    // Lowercase scheme and host.
    if let Some(host) = url.host_str() {
        let normalized = host.strip_prefix("www.").unwrap_or(host).to_lowercase();
        // This is a no-op if the host is already the same; we just ensure
        // consistent casing. Url::set_host is unavailable, so we rebuild.
        // Preserve port number if present.
        let port_suffix = url.port().map(|p| format!(":{}", p)).unwrap_or_default();
        if let Ok(new) = Url::parse(&format!(
            "{}://{}{}{}{}{}",
            url.scheme(),
            normalized,
            port_suffix,
            url.path().strip_suffix('/').unwrap_or(url.path()),
            if url.query().is_some() { "?" } else { "" },
            url.query().unwrap_or(""),
        )) {
            url = new;
        }
    }

    // Strip tracking parameters. utm_* plus the CN-SEO brigade Baidu/Sogou
    // hang off result links (spm/scm/from/sid/tn and friends) and the
    // social share set — without these, one article syndicated with
    // different promo tags dedups as N results.
    let tracking_params = [
        "utm_source",
        "utm_medium",
        "utm_campaign",
        "utm_term",
        "utm_content",
        // CN engines' promo/session params
        "spm",
        "scm",
        "from",
        "sid",
        "tn",
        "srcid",
        "qq-pf-to",
        // social share trackers
        "fbclid",
        "gclid",
        "igshid",
        "mc_cid",
        "mc_eid",
        "ref_src",
        "share_token",
    ];
    if url.query().is_some() {
        let mut pairs: Vec<(String, String)> = url
            .query_pairs()
            .filter(|(k, _)| !tracking_params.contains(&k.as_ref()))
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        if pairs.is_empty() {
            url.set_query(None);
        } else {
            pairs.sort_by(|a, b| a.0.cmp(&b.0));
            let qs: String = pairs
                .iter()
                .map(|(k, v)| format!("{}={}", k, v))
                .collect::<Vec<_>>()
                .join("&");
            url.set_query(Some(&qs));
        }
    }

    // Strip trailing / from path.
    let path = url.path();
    let stripped = path.strip_suffix('/').unwrap_or(path);
    if stripped != path {
        // Cannot mutate path in-place easily; rebuild.
        // Preserve port number.
        let port_suffix = url.port().map(|p| format!(":{}", p)).unwrap_or_default();
        if let Ok(new) = Url::parse(&format!(
            "{}://{}{}{}{}{}",
            url.scheme(),
            url.host_str().unwrap_or(""),
            port_suffix,
            stripped,
            if url.query().is_some() { "?" } else { "" },
            url.query().unwrap_or(""),
        )) {
            url = new;
        }
    }

    // Lowercase scheme+host only (done above); path and query keep their
    // case — many sites serve case-sensitive paths, and folding them here
    // merged distinct documents into one dedup key.
    url.to_string()
}

/// Engines that apply the caller's time_range natively (SERP-level date
/// filtering). Their results keep full score under a time-scoped query.
fn engine_supports_time_range(name: &str) -> bool {
    matches!(
        name,
        "baidu" | "bing" | "sogou" | "duckduckgo" | "bing_news" | "hn"
    )
}

/// merge_results with a time-range tilt: hits from engines that already
/// filtered server-side keep their score; hits from engines that cannot
/// (wikipedia/npm/arxiv...) are demoted by a fixed factor — present if
/// genuinely relevant, but not competing head-to-head with time-scoped hits.
#[cfg(test)]
fn merge_results_with_time(
    results: Vec<RawSearchResult>,
    max_results: usize,
    time_range: Option<SearchTimeRange>,
) -> Vec<SearchResultItem> {
    let Some(_tr) = time_range else {
        return merge_results(results, max_results);
    };
    let tilted: Vec<RawSearchResult> = results
        .into_iter()
        .map(|mut r| {
            if !engine_supports_time_range(&r.engine) {
                r.score *= 0.5;
            }
            r
        })
        .collect();
    merge_results(tilted, max_results)
}

fn merge_results_with_plan(
    results: Vec<RawSearchResult>,
    max_results: usize,
    time_range: Option<SearchTimeRange>,
    plan: &query_plan::QueryPlan,
) -> Vec<SearchResultItem> {
    let scoped: Vec<RawSearchResult> = results
        .into_iter()
        .filter(|r| plan.url_matches_site(&r.url))
        .map(|mut r| {
            if time_range.is_some() && !engine_supports_time_range(&r.engine) {
                r.score *= 0.5;
            }
            r.score *= plan.relevance_multiplier(&r.title, &r.url, &r.snippet);
            r
        })
        .collect();
    merge_results_inner(scoped, max_results, plan.site_domains.is_empty())
}

/// Merge raw results from all engines: dedup by normalized URL, combine engine
/// lists and scores, sort by total score descending.
#[cfg(test)]
fn merge_results(results: Vec<RawSearchResult>, max_results: usize) -> Vec<SearchResultItem> {
    merge_results_inner(results, max_results, true)
}

fn merge_results_inner(
    results: Vec<RawSearchResult>,
    max_results: usize,
    enforce_host_diversity: bool,
) -> Vec<SearchResultItem> {
    // Group by normalized URL.
    let mut grouped: HashMap<String, Vec<RawSearchResult>> = HashMap::new();
    for r in results {
        let key = normalize_url(&r.url);
        grouped.entry(key).or_default().push(r);
    }

    // Merge each group.
    let mut merged: Vec<SearchResultItem> = grouped
        .into_values()
        .map(|group| {
            let mut engines = Vec::new();
            let mut total_score = 0.0;
            // best_title/best_url 无初值：pick 选定后无条件覆写（845 行起），
            // String::new() 是死赋值。best_snippet 保留空初值——最长者胜，
            // 空组也能落空串。

            let mut best_snippet = String::new();

            let mut cookies = Vec::new();
            let mut js_extract_result = None;
            let mut image: Option<ImageResult> = None;

            // The group's representative title/url/snippet come from its
            // highest-scored entry (the engine that ranked it best); the
            // longest text wins only on a tie. Longest-first favored
            // boilerplate-heavy titles ("X_Y_【官网】Z - Z") over the
            // relevant one.
            let mut pick = &group[0];
            for r in &group {
                if r.score > pick.score
                    || (r.score == pick.score && r.title.len() > pick.title.len())
                {
                    pick = r;
                }
            }
            let best_title = pick.title.clone();
            let best_url = pick.url.clone();
            for r in &group {
                if !engines.contains(&r.engine) {
                    engines.push(r.engine.clone());
                }
                total_score += r.score;
                if r.snippet.len() > best_snippet.len() {
                    best_snippet = r.snippet.clone();
                }
                if cookies.is_empty() && !r.cookies.is_empty() {
                    cookies = r.cookies.clone();
                }
                if js_extract_result.is_none() && r.js_extract_result.is_some() {
                    js_extract_result = r.js_extract_result.clone();
                }
                if image.is_none() && r.image.is_some() {
                    image = r.image.clone();
                }
            }

            SearchResultItem {
                title: best_title,
                url: best_url,
                snippet: best_snippet,
                engines,
                score: total_score,
                content: None,
                content_truncated: false,
                fetch_error: None,
                cookies,
                js_extract_result,
                image_url: image.as_ref().map(|i| i.image_url.clone()),
                source_url: image.as_ref().and_then(|i| i.source_url.clone()),
                width: image.as_ref().and_then(|i| i.width),
                height: image.as_ref().and_then(|i| i.height),
            }
        })
        .collect();

    // Sort by score descending.
    merged.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    if enforce_host_diversity {
        diversify_by_host(merged, max_results)
    } else {
        merged.truncate(max_results);
        merged
    }
}

// ---------------------------------------------------------------------------
// Query / merge helpers (CJK selection + host diversity)
// ---------------------------------------------------------------------------

/// True when ≥40% of non-whitespace/punctuation characters are CJK/Kana/Hangul.
pub(crate) fn is_cjk_heavy(query: &str) -> bool {
    let mut cjk = 0usize;
    let mut letters = 0usize;
    for c in query.chars() {
        if c.is_whitespace() || c.is_ascii_punctuation() {
            continue;
        }
        letters += 1;
        if is_cjk_char(c) {
            cjk += 1;
        }
    }
    letters > 0 && (cjk as f64 / letters as f64) >= 0.4
}

fn is_cjk_char(c: char) -> bool {
    matches!(
        c,
        '\u{4E00}'..='\u{9FFF}' // CJK Unified Ideographs
            | '\u{3400}'..='\u{4DBF}' // Extension A
            | '\u{F900}'..='\u{FAFF}' // Compatibility Ideographs
            | '\u{3040}'..='\u{30FF}' // Hiragana + Katakana
            | '\u{AC00}'..='\u{D7AF}' // Hangul Syllables
    )
}

/// Engines whose fuzzy / namespace matching turns CJK medical / news queries
/// into irrelevant English registry hits when the request is general-only.
fn is_cjk_noise_engine(name: &str) -> bool {
    matches!(
        name,
        "huggingface" | "npm" | "pypi" | "rubygems" | "hn" | "github" | "stackexchange"
    )
}

const MAX_PER_HOST: usize = 2;

fn host_of(url: &str) -> String {
    Url::parse(url)
        .ok()
        .and_then(|u| {
            u.host_str()
                .map(|h| h.trim_start_matches("www.").to_lowercase())
        })
        .unwrap_or_default()
}

fn diversify_by_host(merged: Vec<SearchResultItem>, max_results: usize) -> Vec<SearchResultItem> {
    // Prefer breadth: take up to MAX_PER_HOST per host first, then fill any
    // remaining slots from the deferred surplus so a single-host SERP still
    // reaches max_results. The early slots therefore cannot be all-arxiv
    // when another host is available.
    let mut counts: HashMap<String, usize> = HashMap::new();
    let mut out = Vec::with_capacity(max_results.min(merged.len()));
    let mut deferred = Vec::new();
    for item in merged {
        let h = host_of(&item.url);
        let n = counts.entry(h).or_insert(0);
        if *n < MAX_PER_HOST {
            *n += 1;
            out.push(item);
        } else {
            deferred.push(item);
        }
    }
    for item in deferred {
        if out.len() >= max_results {
            break;
        }
        out.push(item);
    }
    out.truncate(max_results);
    out
}

// ---------------------------------------------------------------------------
// Helpers for engine implementations
// ---------------------------------------------------------------------------

/// Unescape common HTML entities. Shared by image-search engines; Baidu image
/// titles and Bing `m.t` fields arrive HTML-entity-encoded. Decode `&amp;` last
/// so doubly-encoded strings like `&amp;lt;` become `&lt;`, not `<`.
pub fn html_unescape(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&nbsp;", " ")
        .replace("&amp;", "&")
}

/// Strip inline markup (`<em>` highlights and friends) from a text run
/// lifted out of SERP HTML or embedded JSON. Shared by the engines that
/// read highlight-tagged snippets (baidu, and friends).
pub(crate) fn strip_tags(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_tag = false;
    for ch in s.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            c if !in_tag => out.push(c),
            _ => {}
        }
    }
    out.trim().to_string()
}

/// Process-cached Chrome-emulating search client backed by the unified
/// `diting_net::client::pool` (runtime-scoped, `validated_proxy` socks5h
/// normalization, automatically reclaimed by `flush_idle_pools` /
/// `flush_runtime_pools`).
fn cached_search_client_with_profile(
    timeout_secs: u64,
    proxy_url: Option<&str>,
    profile: diting::diting_net::client::pool::ClientTlsProfile,
) -> diting::diting_net::wire::Client {
    use diting::diting_net::client::pool::{
        ClientPoolRoute, ClientPoolSpec, get_or_build_with_fallback,
    };
    let route = match proxy_url {
        Some(proxy) => ClientPoolRoute::Proxied(proxy.to_string()),
        None => ClientPoolRoute::Direct {
            allow_private_network: false,
        },
    };
    let spec = ClientPoolSpec::total(route, profile, timeout_secs);
    (*get_or_build_with_fallback(spec)).clone()
}

fn cached_search_client(
    timeout_secs: u64,
    proxy_url: Option<&str>,
) -> diting::diting_net::wire::Client {
    cached_search_client_with_profile(
        timeout_secs,
        proxy_url,
        diting::diting_net::client::pool::ClientTlsProfile::ChromeDefault,
    )
}

/// One-shot search client: Chrome-emulating, no auto-redirect, total
/// `timeout_secs` cap.
pub fn build_plain_client(timeout_secs: u64) -> diting::diting_net::wire::Client {
    cached_search_client(timeout_secs, None)
}

/// Stock-TLS REST API client (no Chrome emulation headers) for public JSON/Atom
/// APIs like Wikimedia and arXiv that require a descriptive application UA.
pub(crate) fn build_api_client(timeout_secs: u64) -> diting::diting_net::wire::Client {
    cached_search_client_with_profile(
        timeout_secs,
        None,
        diting::diting_net::client::pool::ClientTlsProfile::Plain,
    )
}

/// Proxied counterpart of [`build_api_client`].
pub(crate) fn proxied_api_client() -> Option<diting::diting_net::wire::Client> {
    crate::config::proxy_from_env().map(|proxy_str| {
        cached_search_client_with_profile(
            12,
            Some(&proxy_str),
            diting::diting_net::client::pool::ClientTlsProfile::Plain,
        )
    })
}

/// Build a search client through the unified top-level proxy resolver
/// (`crate::config::proxy_from_env`) — the proxy-retry / proxy-first leg of
/// [`get_direct_first_if`]. Returns `None` when no proxy is configured and
/// the local default stunnel is down. Shared by every direct-first engine
/// (bing_news, duckduckgo, wikipedia, huggingface, github, arxiv, …).
pub(crate) fn proxied_plain_client() -> Option<diting::diting_net::wire::Client> {
    proxied_plain_client_timeout(12)
}

/// Like [`proxied_plain_client`] with an explicit timeout — challenge/geo
/// retries use a ≤2s budget so dual-path Object-moved spam does not eat the
/// full 12s (aginxos REQ search-captcha-challenge).
pub(crate) fn proxied_plain_client_timeout(
    timeout_secs: u64,
) -> Option<diting::diting_net::wire::Client> {
    crate::config::proxy_from_env()
        .map(|proxy_str| cached_search_client(timeout_secs, Some(&proxy_str)))
}

/// Build a stealth `HttpClient` (`WireProfile::Emulated`), with `DITING_PROXY`
/// when it is set and `use_proxy` is true.
pub fn build_stealth_client(use_proxy: bool) -> Arc<diting::diting_net::HttpClient> {
    let proxy_url = if use_proxy {
        crate::config::proxy_from_env()
    } else {
        None
    };
    let cookie_jar = Arc::new(diting::diting_net::cookies::CookieJar::new());
    let client = diting::diting_net::HttpClient::new_stealth(cookie_jar, proxy_url.as_deref());
    Arc::new(client)
}

fn is_captcha_redirect_target(url: &str) -> bool {
    crate::render::is_antispider_url(url)
}

/// Fetch a URL via the stealth `HttpClient`, returning the decoded text and the
/// final URL. Handles CAPTCHA detection via 302 redirects.
pub async fn stealth_fetch(
    client: &diting::diting_net::HttpClient,
    url: &str,
) -> Result<(String, String), SearchEngineError> {
    let parsed =
        Url::parse(url).map_err(|e| SearchEngineError::Transient(format!("bad url: {e}")))?;
    let resp = client
        .fetch(&parsed)
        .await
        .map_err(|e| SearchEngineError::Transient(format!("fetch error: {e}")))?;

    // CAPTCHA detection: check if any intermediate redirect went to an
    // anti-spider URL, or if the final URL landed on one. The stealth client
    // follows redirects internally; redirected_from holds the *source* URLs
    // and resp.url is the final destination.
    let final_url = resp.url.as_str();
    tracing::debug!(
        "stealth_fetch: {} -> final={} redirects={:?} status={}",
        url,
        final_url,
        resp.redirected_from
            .iter()
            .map(|u| u.as_str())
            .collect::<Vec<_>>(),
        resp.status,
    );
    for candidate in std::iter::once(final_url).chain(resp.redirected_from.iter().map(Url::as_str))
    {
        if is_captcha_redirect_target(candidate) {
            return Err(SearchEngineError::Captcha {
                url: candidate.to_string(),
                captcha_type: crate::captcha::detect_captcha_type(candidate, None),
            });
        }
    }

    let text = resp.text();
    let final_url = resp.url.to_string();
    Ok((text, final_url))
}

const JSON_SEARCH_HEADERS: &[(&str, &str)] = &[
    ("Accept", "application/json"),
    ("User-Agent", diting::chrome_target::UA_DEFAULT),
];

/// Hard cap on any single search engine HTTP response body so a hostile
/// captive portal or upstream gzip bomb cannot OOM `/search`.
const MAX_SEARCH_RESPONSE_BYTES: usize = 16 * 1024 * 1024;

pub(super) async fn read_search_bytes(
    mut resp: diting::diting_net::wire::Response,
) -> Result<Vec<u8>, SearchEngineError> {
    if let Some(cl) = resp.content_length()
        && cl > MAX_SEARCH_RESPONSE_BYTES as u64
    {
        return Err(SearchEngineError::Transient(format!(
            "response body exceeded {MAX_SEARCH_RESPONSE_BYTES} bytes"
        )));
    }
    let init_cap = resp
        .content_length()
        .and_then(|cl| usize::try_from(cl).ok())
        .map(|cl| cl.min(MAX_SEARCH_RESPONSE_BYTES).min(256 * 1024))
        .unwrap_or(0);
    let mut out = Vec::with_capacity(init_cap);
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| SearchEngineError::Transient(format!("read body failed: {e}")))?
    {
        if out.len().saturating_add(chunk.len()) > MAX_SEARCH_RESPONSE_BYTES {
            return Err(SearchEngineError::Transient(format!(
                "response body exceeded {MAX_SEARCH_RESPONSE_BYTES} bytes"
            )));
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

pub(super) async fn read_search_text(
    resp: diting::diting_net::wire::Response,
) -> Result<String, SearchEngineError> {
    let ct = resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let bytes = read_search_bytes(resp).await?;
    Ok(diting::diting_net::encoding::decode_response(
        &bytes,
        ct.as_deref(),
    ))
}

/// Perform a JSON GET on `client` with standard browser UA + JSON `Accept`,
/// mapping transport and non-2xx responses to `SearchEngineError::Transient`.
pub(super) async fn fetch_json_text(
    client: &diting::diting_net::wire::Client,
    url: &str,
    source_host: &str,
) -> Result<String, SearchEngineError> {
    let resp = client
        .get(url)
        .header(JSON_SEARCH_HEADERS[0].0, JSON_SEARCH_HEADERS[0].1)
        .header(JSON_SEARCH_HEADERS[1].0, JSON_SEARCH_HEADERS[1].1)
        .send()
        .await
        .map_err(|e| SearchEngineError::Transient(format!("fetch error: {e}")))?;
    if !resp.status().is_success() {
        return Err(SearchEngineError::Transient(format!(
            "HTTP {} from {source_host}",
            resp.status()
        )));
    }
    read_search_text(resp).await
}

/// Fetch a URL via a one-shot search client, returning the decoded text. Handles
/// charset decoding for Chinese engines (GBK/GB2312). Follows non-CAPTCHA
/// redirects up to `max_redirects` hops.
pub async fn plain_fetch(
    client: &diting::diting_net::wire::Client,
    url: &str,
) -> Result<String, SearchEngineError> {
    let mut current_url = url.to_string();
    let max_redirects = 5;

    for _ in 0..max_redirects {
        let resp = client
            .get(&current_url)
            .send()
            .await
            .map_err(|e| SearchEngineError::Transient(format!("fetch error: {e}")))?;

        // CAPTCHA detection: check for 3xx redirects to known anti-spider locations.
        if diting::diting_net::is_redirect_status(resp.status().as_u16()) {
            if let Some(location) = resp.headers().get("location") {
                let loc = location.to_str().unwrap_or("");
                if is_captcha_redirect_target(loc) {
                    return Err(SearchEngineError::Captcha {
                        url: current_url.clone(),
                        captcha_type: crate::captcha::detect_captcha_type(loc, None),
                    });
                }
                // Normal redirect — resolve and SSRF-validate through unified helper.
                let base = url::Url::parse(&current_url)
                    .map_err(|e| SearchEngineError::Transient(format!("bad url: {e}")))?;
                let next = diting::diting_net::resolve_redirect_url(&base, loc, false, true)
                    .map_err(|e| {
                        SearchEngineError::Transient(format!("blocked redirect target: {e}"))
                    })?;
                current_url = next.to_string();
                continue;
            }
            return Err(SearchEngineError::Transient(
                "redirect without location".into(),
            ));
        }

        // Non-redirect response — read body with cap and decode with HTTP/meta charset detection.
        return read_search_text(resp).await;
    }

    Err(SearchEngineError::Transient("too many redirects".into()))
}
