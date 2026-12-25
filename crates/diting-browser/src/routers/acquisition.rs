//! Stateless acquisition routes (ARCHITECTURE.md P2): fetch/click/eval/
//! search/download plus the engine-vocabulary /engines endpoint and the
//! /fetch response cache. Split from the crate root; behavior unchanged.

use axum::extract::Json;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use serde::{Deserialize, Serialize};

use crate::render::smart_fetch;
use crate::robots;
use crate::server::{self, SearchError, do_click_async, do_eval_async, do_search};
use crate::store;
use crate::{AppError, cache_ttl_secs, download};

#[derive(Debug, Deserialize, Clone)]
pub struct FetchRequest {
    pub url: String,
    #[serde(default)]
    pub format: OutputFormat,
    #[serde(default)]
    pub selector: Option<String>,
    #[serde(default)]
    pub wait_secs: Option<u64>,
    /// Optional explicit post-readiness settle wait in milliseconds (clamped
    /// to 60s). Takes precedence over `wait_secs` when supplied.
    #[serde(default)]
    pub wait_ms: Option<u64>,
    /// Explicit page readiness condition (`domcontentloaded`, `load`,
    /// `networkidle`, `domstable`, `done`). Overrides the default `wait_secs`
    /// heuristic when supplied.
    #[serde(default)]
    pub wait_until: Option<crate::server::FetchWaitUntil>,
    /// Caller's overall deadline budget in milliseconds. Drives the settle
    /// tail cap instead of a hardcoded 23s cutoff so slow SPAs under a 45s
    /// budget aren't cut short prematurely.
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    /// Route through DITING_PROXY. Default false (direct) — set true for
    /// foreign sites that are blocked or slow without a proxy.
    #[serde(default)]
    pub use_proxy: bool,
    /// Cookies to inject before navigation. Entries are `"name=value"`
    /// strings or CDP-style objects `{"name","value","domain",...}` —
    /// browser-exported login state arrives in the object shape.
    #[serde(default, deserialize_with = "crate::server::cookie_list_from_json")]
    pub cookies: Vec<String>,
    /// Truncate `content` to at most this many characters. 0 = no limit.
    /// Default 50000 — keeps responses from blowing up an LLM context window.
    #[serde(default = "default_max_chars")]
    pub max_chars: usize,
    /// Automatically detect and bypass Cloudflare Turnstile challenges.
    /// When a "Just a moment..." page is detected, waits up to 25s for
    /// the `cf_clearance` cookie and re-navigates. Default: true.
    #[serde(default = "default_true")]
    pub auto_bypass_challenge: bool,
    ///Rendering strategy. `auto` (default): try fast HTTP-direct first, fall
    /// back to the JS browser only if the page needs rendering. `http`: pure
    /// HTTP (fastest, no JS; errors instead of upgrading). `browser`: always
    /// use the full browser.
    #[serde(default)]
    pub render_tier: RenderTier,
    /// TLS fingerprint override (stealth mode only): "chrome157", "firefox133",
    /// "safari17_5", "edge145", etc. None → chrome-target default.
    #[serde(default)]
    pub tls_fingerprint: Option<String>,
    /// Optional JS expression to evaluate after page load. The result is
    /// returned as `js_extract_result` in the response. Example:
    /// `"JSON.stringify(window.__INITIAL_STATE__)"`.
    #[serde(default)]
    pub js_extract: Option<JsExtractConfig>,
    /// Strip prompt-injection carriers from `content` before it reaches the
    /// caller (zero-width characters, human-invisible text spans,
    /// instruction-shaped lines). Default true; set false when studying
    /// injection content itself. See the `sanitize_report` response field.
    #[serde(default = "default_true")]
    pub sanitize: bool,
    /// Return the bodies of background XHR/fetch requests the page issued,
    /// as the `xhr` response array. Each entry is a URL substring an entry
    /// must contain; an empty array matches every XHR/fetch. Forces the
    /// browser tier (script-initiated requests only exist post-JS).
    #[serde(default)]
    pub capture_xhr: Option<Vec<String>>,
    /// Cost knob (#279): force one layout pass after the page settles and
    /// report page geometry in the `layout` response field. Default false —
    /// the fetch path never lays out unless something reads geometry
    /// (post-#278 laziness). Browser tier only: forces `render_tier=browser`
    /// like `capture_xhr`.
    #[serde(default)]
    pub layout: bool,
    /// Cost knob (#279): fetch the page's image/media subresource bodies
    /// (bounded: same client/cookies as the navigation, ≤2 MiB per body,
    /// 3s per request) and report per-asset size + decoded pixel
    /// dimensions in the `resources` response field. Default false —
    /// normally only the URL leads (`media`) come back, bytes are the
    /// screenshot path's bill. Forces `render_tier=browser`.
    #[serde(default)]
    pub resources: bool,
    /// Fold inline Markdown links `[text](url)` into numbered reference-style
    /// citations `[text][1]` with a deduplicated `[1]: url` table at the
    /// bottom (also implied by `format: "citations"`). Populates `references`.
    #[serde(default)]
    pub reference_links: bool,
    /// CSS selectors whose matching subtrees are dropped before Markdown
    /// conversion (e.g. `[".sidebar", ".ads", "nav"]`).
    #[serde(default)]
    pub exclude_selectors: Vec<String>,
    /// Split the returned Markdown into heading-aware RAG chunks (`chunks`
    /// field on the response), never breaking inside fenced code blocks.
    #[serde(default)]
    pub chunks: bool,
    /// Maximum character budget per chunk when `chunks: true` (default 2000).
    #[serde(default)]
    pub chunk_max_chars: Option<usize>,
    /// Extract HTML `<table>` elements into structured JSON (`tables` field).
    #[serde(default)]
    pub tables: bool,
    /// When true, skip main-content landmark pruning and convert the full
    /// document (used by Firecrawl `onlyMainContent: false` without degrading
    /// live-DOM extraction to static `outerHTML` re-parse).
    #[serde(default)]
    pub full_document: bool,
    /// Optional browser viewport override (`width` × `height` CSS pixels,
    /// clamped to 1..=7680 × 1..=20000) so `IntersectionObserver`, media
    /// queries, and virtualized lists observe the requested viewport size.
    /// Forces `render_tier=browser`.
    #[serde(default)]
    pub viewport: Option<FetchViewport>,
    /// Skip external `<link rel="stylesheet">` and `<style>@import</style>`
    /// fetches during browser-tier navigation (default false). Useful for
    /// fast DOM/HTML/Markdown extraction when computed CSS is not needed.
    #[serde(default)]
    pub disable_css: bool,
}

/// Viewport dimensions for stateless `/fetch` browser renders.
#[derive(Debug, Deserialize, Serialize, Clone, Copy, PartialEq, Eq)]
pub struct FetchViewport {
    pub width: u32,
    pub height: u32,
}

impl FetchViewport {
    pub(crate) fn clamped_f32(self) -> (f32, f32) {
        (
            self.width.clamp(1, 7_680) as f32,
            self.height.clamp(1, 20_000) as f32,
        )
    }
}

impl Default for FetchRequest {
    fn default() -> Self {
        Self {
            url: String::new(),
            format: OutputFormat::Markdown,
            selector: None,
            wait_secs: None,
            wait_ms: None,
            wait_until: None,
            timeout_ms: None,
            use_proxy: false,
            cookies: Vec::new(),
            max_chars: default_max_chars(),
            auto_bypass_challenge: true,
            render_tier: RenderTier::Auto,
            tls_fingerprint: None,
            js_extract: None,
            sanitize: true,
            capture_xhr: None,
            layout: false,
            resources: false,
            reference_links: false,
            exclude_selectors: Vec::new(),
            chunks: false,
            chunk_max_chars: None,
            tables: false,
            full_document: false,
            viewport: None,
            disable_css: false,
        }
    }
}

/// Configuration for JS global extraction after page load.
#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct JsExtractConfig {
    /// JS expression to evaluate. Must return a JSON-serializable value.
    pub expression: String,
    /// Maximum time (ms) to wait for the expression to return non-null.
    /// The page is settled and the expression retried until it succeeds or
    /// this timeout expires. Default 5000.
    #[serde(default = "default_js_extract_timeout_ms")]
    pub timeout_ms: u64,
}

fn default_js_extract_timeout_ms() -> u64 {
    5000
}

/// Tiered rendering strategy selector.
#[derive(Debug, Deserialize, Serialize, Clone, Default, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum RenderTier {
    /// HTTP-direct first, fall back to diting browser. (default)
    #[default]
    Auto,
    /// Pure HTTP, no V8/JS. Fastest; misses JS-rendered content.
    Http,
    /// Always use the diting browser (current behaviour pre-tiering).
    /// Wire name is "browser".
    Browser,
}

fn default_max_chars() -> usize {
    50_000
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Deserialize, Default, Clone, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum OutputFormat {
    #[default]
    Markdown,
    Citations,
    Html,
    Text,
}

#[derive(Debug, Deserialize)]
pub struct ClickRequest {
    pub url: String,
    pub selector: String,
    #[serde(default)]
    pub wait_secs: Option<u64>,
    /// Route through DITING_PROXY. Default false (direct).
    #[serde(default)]
    pub use_proxy: bool,
    /// Cookies to inject before navigation. Entries are `"name=value"`
    /// strings or CDP-style objects `{"name","value","domain",...}`.
    #[serde(default, deserialize_with = "crate::server::cookie_list_from_json")]
    pub cookies: Vec<String>,
    /// TLS fingerprint override (stealth mode only).
    #[serde(default)]
    pub tls_fingerprint: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct EvalRequest {
    pub url: String,
    pub script: String,
    #[serde(default)]
    pub wait_secs: Option<u64>,
    /// Route through DITING_PROXY. Default false (direct).
    #[serde(default)]
    pub use_proxy: bool,
    /// Cookies to inject before navigation. Entries are `"name=value"`
    /// strings or CDP-style objects `{"name","value","domain",...}`.
    #[serde(default, deserialize_with = "crate::server::cookie_list_from_json")]
    pub cookies: Vec<String>,
    /// TLS fingerprint override (stealth mode only).
    #[serde(default)]
    pub tls_fingerprint: Option<String>,
}

#[derive(Debug, Serialize, Clone, Deserialize, Default)]
pub struct FetchResponse {
    pub url: String,
    pub title: Option<String>,
    pub content: String,
    /// Upstream HTTP status code of the fetched document (`200`, `404`, etc.).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    /// Root `<html lang>` / `xml:lang` attribute per HTML5 §3.2.6.2 (`Some("")`
    /// when `<html>` declares no language, `None` for non-HTML responses).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub document_language: Option<String>,
    /// True when `content` was truncated to `max_chars`.
    #[serde(default)]
    pub truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub captcha_event: Option<crate::captcha::CaptchaEvent>,
    /// Result of evaluating `js_extract.expression` after page load.
    /// Only present when `js_extract` was set in the request.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub js_extract_result: Option<serde_json::Value>,
    /// Which tier served the request: `"http"` (Tier 1, plain HTTP+convert)
    /// or `"browser"` (Tier 2, V8 render). Absent on surfaces that predate
    /// tiering. Lets callers see WHY a fetch was fast/slow — and the
    /// benchmark measure tier hit-rate.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tier: Option<&'static str>,
    /// URLs that each issued a redirect before the response landed at
    /// `url` — so `redirected_from.first().unwrap_or(&url)` is the requested
    /// URL and `url` the effective one. Always empty on the browser tier.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub redirected_from: Vec<String>,
    /// SHA-256 of `content` — consecutive samples of the same URL can be
    /// diffed. Present when the local store is on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_hash: Option<String>,
    /// Whether `content_hash` differs from the previous stored sample of
    /// this URL (`false` across samples = a frozen/echoing origin). `None`
    /// on the first sample.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub changed_since_prev: Option<bool>,
    /// What the injection stripper removed — present only when sanitization
    /// was on and actually stripped something (observable, never silent).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sanitize_report: Option<crate::sanitize::SanitizeReport>,
    /// Background XHR/fetch responses captured for `capture_xhr` requests:
    /// `[{url, method, status, mime, body, body_truncated}]` — the page's
    /// own API face, usually cleaner than the rendered DOM.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub xhr: Vec<serde_json::Value>,
    /// Media resource URLs found on the page: `img` current/src plus the
    /// common lazyload attributes (data-src/data-original/srcset first
    /// candidate), `video`/`audio` sources and posters, og:image. Deduped,
    /// `data:` URIs dropped, capped — so one /fetch returns the article AND
    /// its asset leads without a second `format:html` hop (#232, research
    /// loops keep valuable media found during取材). Populated on both tiers;
    /// absent when the page genuinely has none.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub media: Vec<String>,
    /// Page geometry from the forced layout pass — present only when
    /// `layout:true` was requested. The one-hop answer to "how tall is this
    /// page" without opening a session and eval-ing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub layout: Option<LayoutFacts>,
    /// Per-asset fetch outcomes for `resources:true` requests: fetched
    /// bodies only (failures stay out — `media` already lists every lead),
    /// pixel dimensions when the bytes decode (PNG/JPEG/WebP/GIF sniff).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub resources: Vec<ResourceFact>,
    /// Deduplicated 1-based reference links when `reference_links: true` or
    /// `format: "citations"`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub references: Vec<crate::html_md::FetchReference>,
    /// Heading-aware RAG chunks when `chunks: true`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub chunks: Vec<crate::html_md::FetchChunk>,
    /// Structured HTML tables when `tables: true`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tables: Vec<crate::html_md::ExtractedTable>,
}

/// Geometry facts reported by the `layout:true` forced pass.
#[derive(Debug, Serialize, Clone, Deserialize, Default)]
pub struct LayoutFacts {
    pub scroll_height: i64,
    pub scroll_width: i64,
}

/// One fetched subresource from the `resources:true` pass.
#[derive(Debug, Serialize, Clone, Deserialize, Default)]
pub struct ResourceFact {
    pub url: String,
    /// Body size in bytes.
    pub bytes: usize,
    /// Decoded pixel dimensions — absent for undecodable bodies.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
}

#[derive(Debug, Serialize)]
pub struct ClickResponse {
    pub url: String,
    pub selector: String,
    pub clicked: bool,
    pub text_after: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct EvalResponse {
    pub url: String,
    pub result: serde_json::Value,
}

#[derive(Debug, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct SearchRequest {
    pub q: String,
    #[serde(default)]
    pub fetch_top: usize,
    #[serde(default = "default_categories")]
    pub categories: String,
    #[serde(default = "default_language")]
    pub language: String,
    #[serde(default = "default_max_results")]
    pub max_results: usize,
    #[serde(default = "default_max_chars_per")]
    pub max_chars_per: usize,
    #[serde(default = "default_wait_secs_search")]
    pub wait_secs: u64,
    #[serde(default)]
    pub use_proxy: bool,
    /// Restrict search to these engine names (e.g. ["baidu"]). Empty = all eligible engines.
    /// Unknown names are a 400 carrying the valid list — GET /engines discovers them.
    #[serde(default)]
    pub engines: Vec<String>,
    /// Freshness window: "day" | "week" | "month" | "year". Currently honored
    /// by bing_news (items are filtered by their pubDate); engines without a
    /// server-side filter ignore it. Invalid values are a 400.
    #[serde(default)]
    pub time_range: Option<String>,
}

fn default_categories() -> String {
    "general".into()
}
fn default_language() -> String {
    "zh-CN".into()
}
fn default_max_results() -> usize {
    10
}
fn default_max_chars_per() -> usize {
    4000
}
fn default_wait_secs_search() -> u64 {
    3
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct SearchResultItem {
    pub title: String,
    pub url: String,
    pub snippet: String,
    pub engines: Vec<String>,
    pub score: f64,
    /// 正文（仅 index < fetch_top 才有值，否则 None）
    pub content: Option<String>,
    pub content_truncated: bool,
    pub fetch_error: Option<String>,
    /// Cookies needed to fetch this URL (e.g. sogou session for /link redirect).
    /// Not serialized in API response — only used internally during fetch.
    #[serde(skip)]
    pub cookies: Vec<String>,
    /// Result of evaluating `js_extract` expression for this result's page.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub js_extract_result: Option<serde_json::Value>,
    /// 图片直链（二进制，curl -o 可直接下成 jpg/png）。仅 `images` 分类结果有值。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image_url: Option<String>,
    /// 图片所在网页 URL（溯源/版权）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
}

#[derive(Debug, Serialize, Clone)]
pub struct SearchResponse {
    pub query: String,
    pub number_of_results: usize,
    pub results: Vec<SearchResultItem>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub captcha_events: Vec<crate::captcha::CaptchaEvent>,
    /// Why an engine contributed nothing: CAPTCHA suspension (with resume
    /// countdown), transient fetch/parse failure, or a panicked task. Absent
    /// when every eligible engine answered — a zero-result response with an
    /// empty map is then genuinely "no hits", not a swallowed failure
    /// (v0.3.1 Windows report P1-1).
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub engine_errors: std::collections::BTreeMap<String, String>,
    /// Engines that served in place of an explicitly requested set where
    /// EVERY named engine errored (CAPTCHA wall / transient failure): the
    /// same query re-ran over the rest of the category's engines so a
    /// site-specific wall doesn't leave the agent empty-handed, and the
    /// substitution is disclosed here — never silent (v0.3.2 Windows
    /// report #9). Absent when no fallback ran.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_engines: Option<Vec<String>>,
}

/// Engine health rows shared by /doctor and /engines: name, categories
/// served, live suspension state and stacked CAPTCHA count, plus any additive
/// out-of-process plugin `search_providers`.
pub(crate) async fn search_engine_rows() -> Vec<serde_json::Value> {
    let mut rows: Vec<serde_json::Value> = server::search_engine_health()
        .await
        .into_iter()
        .map(|e| {
            serde_json::json!({
                "name": e.name,
                "categories": e.categories,
                "suspended": e.suspended,
                "suspend_remaining_secs": if e.suspended { Some(e.suspend_remaining_secs) } else { None },
                "captcha_count": e.captcha_count,
                "transient_streak": e.transient_streak,
                "on_probation": e.on_probation,
                "available": e.available,
            })
        })
        .collect();
    if let Some(mgr) = crate::plugins::global_plugins() {
        for slot in &mgr.slots {
            if slot.spec.manifest.search_providers.is_empty() {
                continue;
            }
            let status = slot.status_label().await;
            let available = status != "degraded";
            for provider in &slot.spec.manifest.search_providers {
                rows.push(serde_json::json!({
                    "name": provider,
                    "categories": ["general", "plugin"],
                    "suspended": false,
                    "suspend_remaining_secs": serde_json::Value::Null,
                    "captcha_count": 0,
                    "transient_streak": 0,
                    "on_probation": false,
                    "available": available,
                    "plugin": slot.spec.manifest.id,
                }));
            }
        }
    }
    rows
}

/// GET /engines: the search-engine vocabulary for /search's `engines` filter
/// plus live health — so an agent discovers valid names AND who is currently
/// benched by a CAPTCHA in one call (v0.3.1 Windows report P1-1: the
/// alternative was guessing names and reading zero results as "no hits").
///
/// Also carries `available_engines` (names with `available: true`) and
/// `search_obs` counters (CAPTCHA suspend share, bing_news dual-path fail
/// rate) for the aginxos search-captcha-challenge REQ.
pub(crate) async fn engines_handler() -> impl IntoResponse {
    let engines = search_engine_rows().await;
    let available_engines: Vec<String> = engines
        .iter()
        .filter_map(|e| {
            if e.get("available").and_then(|v| v.as_bool()) == Some(true) {
                e.get("name")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
            } else {
                None
            }
        })
        .collect();
    Json(serde_json::json!({
        "engines": engines,
        "available_engines": available_engines,
        "search_obs": crate::search::search_obs_snapshot(),
    }))
}

const MAX_COOKIES_PER_REQ: usize = 512;
const MAX_CAPTURE_XHR_PATTERNS: usize = 128;

pub(crate) async fn fetch_handler(
    Json(mut req): Json<FetchRequest>,
) -> Result<impl IntoResponse, AppError> {
    if req.cookies.len() > MAX_COOKIES_PER_REQ {
        return Err(AppError::BadRequest(format!(
            "too many cookies ({} > max {MAX_COOKIES_PER_REQ})",
            req.cookies.len()
        )));
    }
    if req
        .capture_xhr
        .as_ref()
        .is_some_and(|v| v.len() > MAX_CAPTURE_XHR_PATTERNS)
    {
        return Err(AppError::BadRequest(format!(
            "too many capture_xhr patterns (max {MAX_CAPTURE_XHR_PATTERNS})"
        )));
    }
    if let Some(w) = req.wait_secs.as_mut() {
        *w = (*w).min(120);
    }
    if let Some(w_ms) = req.wait_ms.as_mut() {
        *w_ms = (*w_ms).min(60_000);
    }
    if let Some(t) = req.timeout_ms.as_mut() {
        *t = (*t).min(300_000);
    }
    if let Some(js) = req.js_extract.as_mut() {
        js.timeout_ms = js.timeout_ms.min(60_000);
    }
    crate::server::validate_nav_url(&req.url, false)
        .map_err(|msg| AppError::BadRequest(msg.to_string()))?;
    // robots.txt gate before the cache — a policy flip applies to cached
    // content too, and the robots policy itself is host-cached so this is
    // cheap on the hot path.
    robots::assert_allowed(&req.url)
        .await
        .map_err(AppError::Forbidden)?;
    // Short-lived in-process cache. Each /fetch spins up a fresh V8 browser
    // (expensive), so repeated grabs of the same URL in one session benefit a
    // lot. Keyed by everything that affects the result (url/format/selector/
    // cookies/use_proxy/max_chars). TTL via DITING_CACHE_TTL_SECS
    // (default 600s; 0 disables).
    let cache_key = fetch_cache_key(&req);
    if let Some(cached) = fetch_cache_get(&cache_key) {
        return Ok((StatusCode::OK, Json(cached)));
    }
    let mut resp = smart_fetch(req).await?;
    let (resp_back, receipt) = tokio::task::spawn_blocking(move || {
        let receipt = store::record_fetch(store::REST_OWNER, &resp);
        (resp, receipt)
    })
    .await
    .map_err(|e| AppError::Internal(format!("store fetch record panicked: {e}")))?;
    resp = resp_back;
    if let Some((hash, changed)) = receipt
        && !hash.is_empty()
    {
        resp.content_hash = Some(hash);
        resp.changed_since_prev = changed;
    }
    fetch_cache_put(&cache_key, &resp);
    Ok((StatusCode::OK, Json(resp)))
}

/// Cache key: SHA-256 over the request fields that change the response.
/// Fixed 64-byte hex key prevents oversized URLs/cookies/expressions from
/// bloating the cache map and avoids retaining plaintext cookies in keys.
fn fetch_cache_key(req: &FetchRequest) -> String {
    use sha2::{Digest as _, Sha256};
    let raw = format!(
        "{}|{:?}|{:?}|{}|{:?}|{}|{}|{:?}|{}|{:?}|{:?}|{}|{:?}|{}|{}|{:?}|{:?}|{:?}|{}|{:?}|{}|{:?}|{}|{}|{:?}|{}",
        req.url,
        req.format,
        req.selector,
        req.use_proxy,
        req.cookies,
        req.max_chars,
        req.wait_secs.unwrap_or(0),
        req.wait_ms,
        req.auto_bypass_challenge,
        req.render_tier,
        req.tls_fingerprint,
        req.sanitize,
        req.capture_xhr,
        req.layout,
        req.resources,
        req.js_extract,
        req.wait_until,
        req.timeout_ms,
        req.reference_links,
        req.exclude_selectors,
        req.chunks,
        req.chunk_max_chars,
        req.tables,
        req.full_document,
        req.viewport,
        req.disable_css,
    );
    let digest = Sha256::digest(raw.as_bytes());
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

/// Max entries before triggering eviction.
const CACHE_CAPACITY: usize = 256;
/// Max single cached `/fetch` response size in bytes.
const MAX_CACHED_CONTENT_BYTES: usize = 2 * 1024 * 1024;
/// Default total byte budget for `FETCH_CACHE` (32 MiB; overridable via
/// `DITING_FETCH_CACHE_MB`).
const DEFAULT_FETCH_CACHE_MB: usize = 32;

static FETCH_CACHE: std::sync::LazyLock<crate::server::TtlCache<FetchResponse>> =
    std::sync::LazyLock::new(|| {
        crate::server::register_idle_cache_clearer(clear_fetch_cache);
        crate::server::TtlCache::new(CACHE_CAPACITY)
    });

fn clear_fetch_cache() {
    let _write_guard = FETCH_CACHE_WRITE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    FETCH_CACHE.clear();
}
/// Serializes byte-budget eviction + insert so concurrent `/fetch` puts never
/// interleave between reclaiming space and inserting into `FETCH_CACHE`.
static FETCH_CACHE_WRITE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn parse_fetch_cache_budget_bytes(raw: Option<&str>, default_mb: usize) -> usize {
    raw.and_then(|s| s.trim().parse::<usize>().ok())
        .unwrap_or(default_mb)
        .saturating_mul(1024 * 1024)
}

fn fetch_cache_max_bytes() -> usize {
    parse_fetch_cache_budget_bytes(
        std::env::var("DITING_FETCH_CACHE_MB").ok().as_deref(),
        DEFAULT_FETCH_CACHE_MB,
    )
}

fn fetch_response_approx_bytes(resp: &FetchResponse) -> usize {
    let xhr_bytes: usize = resp
        .xhr
        .iter()
        .map(|v| {
            v.get("body")
                .and_then(|b| b.as_str())
                .map_or(128, |s| s.len().saturating_add(128))
        })
        .sum();
    let media_bytes: usize = resp.media.iter().map(String::len).sum();
    let ref_bytes: usize = resp
        .references
        .iter()
        .map(|r| {
            r.url
                .len()
                .saturating_add(r.title.as_deref().map_or(0, str::len))
        })
        .sum();
    let chunk_bytes: usize = resp
        .chunks
        .iter()
        .map(|c| {
            c.text
                .len()
                .saturating_add(c.heading_path.iter().map(String::len).sum::<usize>())
        })
        .sum();
    let table_bytes: usize = resp
        .tables
        .iter()
        .map(|t| {
            t.caption
                .as_deref()
                .map_or(0, str::len)
                .saturating_add(t.headers.iter().map(String::len).sum::<usize>())
                .saturating_add(t.rows.iter().flatten().map(String::len).sum::<usize>())
        })
        .sum();
    let resource_bytes: usize = resp.resources.iter().map(|r| r.url.len()).sum();
    let redirect_bytes: usize = resp.redirected_from.iter().map(String::len).sum();
    let js_extract_bytes = resp
        .js_extract_result
        .as_ref()
        .and_then(|v| serde_json::to_string(v).ok())
        .as_deref()
        .map_or(0, str::len);
    resp.url
        .len()
        .saturating_add(resp.title.as_deref().map_or(0, str::len))
        .saturating_add(resp.content.len())
        .saturating_add(xhr_bytes)
        .saturating_add(media_bytes)
        .saturating_add(ref_bytes)
        .saturating_add(chunk_bytes)
        .saturating_add(table_bytes)
        .saturating_add(resource_bytes)
        .saturating_add(redirect_bytes)
        .saturating_add(js_extract_bytes)
}

fn fetch_cache_get(key: &str) -> Option<FetchResponse> {
    FETCH_CACHE.get(key, cache_ttl_secs())
}

fn fetch_cache_put_with_budget(
    cache: &crate::server::TtlCache<FetchResponse>,
    key: &str,
    resp: &FetchResponse,
    ttl: u64,
    max_total_bytes: usize,
) {
    if ttl == 0 || max_total_bytes == 0 {
        return;
    }
    let entry_bytes = fetch_response_approx_bytes(resp);
    if entry_bytes > MAX_CACHED_CONTENT_BYTES || entry_bytes > max_total_bytes {
        return;
    }
    if let Ok(mut entries) = cache.entries.lock() {
        let mut total_bytes: usize = entries
            .iter()
            .filter(|(k, _)| k.as_str() != key)
            .map(|(_, (_, v))| fetch_response_approx_bytes(v))
            .fold(0usize, usize::saturating_add);
        if total_bytes.saturating_add(entry_bytes) > max_total_bytes {
            let now = crate::now_secs();
            entries.retain(|_, (ts, _)| now.saturating_sub(*ts) < ttl);
            total_bytes = entries
                .iter()
                .filter(|(k, _)| k.as_str() != key)
                .map(|(_, (_, v))| fetch_response_approx_bytes(v))
                .fold(0usize, usize::saturating_add);
            while total_bytes.saturating_add(entry_bytes) > max_total_bytes {
                let oldest = entries
                    .iter()
                    .filter(|(k, _)| k.as_str() != key)
                    .min_by_key(|(k, (ts, _))| (*ts, k.as_str()))
                    .map(|(k, _)| k.clone());
                let Some(oldest_key) = oldest else {
                    break;
                };
                if let Some((_, removed)) = entries.remove(&oldest_key) {
                    total_bytes = total_bytes.saturating_sub(fetch_response_approx_bytes(&removed));
                }
            }
        }
    }
    cache.put(key, resp, ttl);
}

fn fetch_cache_put(key: &str, resp: &FetchResponse) {
    let _write_guard = FETCH_CACHE_WRITE_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    fetch_cache_put_with_budget(
        &FETCH_CACHE,
        key,
        resp,
        cache_ttl_secs(),
        fetch_cache_max_bytes(),
    );
}

pub(crate) async fn click_handler(
    Json(mut req): Json<ClickRequest>,
) -> Result<impl IntoResponse, AppError> {
    if req.cookies.len() > MAX_COOKIES_PER_REQ {
        return Err(AppError::BadRequest(format!(
            "too many cookies ({} > max {MAX_COOKIES_PER_REQ})",
            req.cookies.len()
        )));
    }
    if let Some(w) = req.wait_secs.as_mut() {
        *w = (*w).min(120);
    }
    // /click fetches the URL autonomously before acting on it — same robots
    // gate as /fetch (see robots.rs for the contract).
    crate::server::validate_nav_url(&req.url, true)
        .map_err(|msg| AppError::BadRequest(msg.to_string()))?;
    robots::assert_allowed(&req.url)
        .await
        .map_err(AppError::Forbidden)?;
    let resp = do_click_async(req).await?;
    // Redirect hops (#175): the page navigated on its own — the effective
    // URL must clear the same gate. No hops observable here (session
    // navigations), so the final URL is the check.
    robots::assert_allowed(&resp.url)
        .await
        .map_err(AppError::Forbidden)?;
    Ok((StatusCode::OK, Json(resp)))
}

pub(crate) async fn eval_handler(
    Json(mut req): Json<EvalRequest>,
) -> Result<impl IntoResponse, AppError> {
    if req.cookies.len() > MAX_COOKIES_PER_REQ {
        return Err(AppError::BadRequest(format!(
            "too many cookies ({} > max {MAX_COOKIES_PER_REQ})",
            req.cookies.len()
        )));
    }
    if let Some(w) = req.wait_secs.as_mut() {
        *w = (*w).min(120);
    }
    // /eval fetches the URL autonomously to run the script on it — same
    // robots gate as /fetch (see robots.rs for the contract).
    crate::server::validate_nav_url(&req.url, true)
        .map_err(|msg| AppError::BadRequest(msg.to_string()))?;
    robots::assert_allowed(&req.url)
        .await
        .map_err(AppError::Forbidden)?;
    let resp = do_eval_async(req).await?;
    // Redirect hops (#175), including script-driven navigation: the drained
    // effective URL is where the script ran, so it clears the gate too.
    robots::assert_allowed(&resp.url)
        .await
        .map_err(AppError::Forbidden)?;
    Ok((StatusCode::OK, Json(resp)))
}

pub(crate) async fn search_handler(
    Json(mut req): Json<SearchRequest>,
) -> Result<impl IntoResponse, AppError> {
    req.max_results = req.max_results.clamp(1, 100);
    req.fetch_top = req.fetch_top.min(20);
    req.wait_secs = req.wait_secs.min(30);
    req.max_chars_per = req.max_chars_per.clamp(1, 200_000);
    let categories = req.categories.clone();
    let should_persist = req.engines.is_empty()
        && req.time_range.is_none()
        && req.language.eq_ignore_ascii_case("zh-CN");
    let resp = do_search(req).await.map_err(|e| match e {
        SearchError::Other(msg) => AppError::Internal(msg),
        SearchError::BadRequest(msg) => AppError::BadRequest(msg),
    })?;
    let resp = if should_persist {
        tokio::task::spawn_blocking(move || {
            store::record_search(store::REST_OWNER, &resp.query, &categories, &resp);
            resp
        })
        .await
        .map_err(|e| AppError::Internal(format!("store search record panicked: {e}")))?
    } else {
        resp
    };
    Ok((StatusCode::OK, Json(resp)))
}

pub(crate) async fn download_handler(
    Json(req): Json<download::DownloadRequest>,
) -> Result<impl IntoResponse, AppError> {
    robots::assert_allowed(&req.url)
        .await
        .map_err(AppError::Forbidden)?;
    let resp = download::do_download(req).await?;
    if let Err(e) = tokio::task::spawn_blocking(server::persist_shared_cookies).await {
        tracing::warn!("download_handler: persist_shared_cookies task failed: {e}");
    }
    Ok((StatusCode::OK, Json(resp)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(url: &str) -> FetchRequest {
        FetchRequest {
            url: url.into(),
            format: OutputFormat::Markdown,
            selector: None,
            wait_secs: None,
            wait_ms: None,
            wait_until: None,
            timeout_ms: None,
            use_proxy: false,
            cookies: vec![],
            max_chars: 50000,
            auto_bypass_challenge: true,
            render_tier: RenderTier::Auto,
            tls_fingerprint: None,
            js_extract: None,
            sanitize: true,
            capture_xhr: None,
            layout: false,
            resources: false,
            ..Default::default()
        }
    }

    fn resp(url: &str) -> FetchResponse {
        FetchResponse {
            url: url.into(),
            title: Some("t".into()),
            content: "c".into(),
            ..Default::default()
        }
    }

    #[test]
    fn finalize_media_dedups_drops_data_and_caps() {
        let urls = vec![
            " https://a/1.jpg ".to_string(),
            "https://a/1.jpg".to_string(),            // dup after trim
            "data:image/gif;base64,AAAA".to_string(), // /download can't fetch these
            "".to_string(),
            "https://a/2.jpg".to_string(),
        ];
        assert_eq!(
            crate::render::finalize_media(urls),
            vec!["https://a/1.jpg".to_string(), "https://a/2.jpg".to_string()]
        );
        let many: Vec<String> = (0..600).map(|i| format!("https://a/{i}.jpg")).collect();
        assert_eq!(crate::render::finalize_media(many).len(), 500);
    }

    #[test]
    fn fetch_request_accepts_string_and_object_cookie_entries() {
        let r: FetchRequest = serde_json::from_str(
            r#"{"url":"https://shop.miceal.taobao.com/","cookies":[
                "bare=1",
                {"name":"cookie1","value":"t","domain":".taobao.com",
                 "path":"/","secure":true,"httpOnly":true,"sameSite":"None"}
            ]}"#,
        )
        .unwrap();
        assert_eq!(r.cookies[0], "bare=1");
        assert_eq!(
            r.cookies[1],
            "cookie1=t; Domain=.taobao.com; Path=/; SameSite=None; Secure; HttpOnly"
        );
    }

    #[test]
    fn fetch_request_rejects_cookie_objects_without_value() {
        let err = serde_json::from_str::<FetchRequest>(
            r#"{"url":"https://e.com/","cookies":[{"name":"x"}]}"#,
        );
        assert!(err.is_err());
    }

    #[test]
    fn cache_key_distinguishes_fields() {
        let a = req("https://e.com");
        let mut b = req("https://e.com");
        // Same → same key.
        assert_eq!(fetch_cache_key(&a), fetch_cache_key(&b));

        // Different url → different key.
        b.url = "https://other.com".into();
        assert_ne!(fetch_cache_key(&a), fetch_cache_key(&b));

        // Different max_chars → different key.
        b = req("https://e.com");
        b.max_chars = 100;
        assert_ne!(fetch_cache_key(&a), fetch_cache_key(&b));

        // Different render_tier → different key.
        b = req("https://e.com");
        b.render_tier = RenderTier::Http;
        assert_ne!(fetch_cache_key(&a), fetch_cache_key(&b));

        // Different use_proxy → different key.
        b = req("https://e.com");
        b.use_proxy = true;
        assert_ne!(fetch_cache_key(&a), fetch_cache_key(&b));

        // Different tls_fingerprint → different key.
        b = req("https://e.com");
        b.tls_fingerprint = Some("firefox133".into());
        assert_ne!(fetch_cache_key(&a), fetch_cache_key(&b));

        // Cost knobs (#279): a resources:true fetch must never be served
        // the cheap posture's cached body — and vice versa.
        b = req("https://e.com");
        b.layout = true;
        assert_ne!(fetch_cache_key(&a), fetch_cache_key(&b));
        b = req("https://e.com");
        b.resources = true;
        assert_ne!(fetch_cache_key(&a), fetch_cache_key(&b));
        b.layout = true;
        assert_ne!(
            fetch_cache_key(&req("https://e.com")),
            fetch_cache_key(&b),
            "layout+resources must differ from resources alone"
        );
    }

    static FETCH_CACHE_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn cache_put_then_get_hits() {
        let _guard = FETCH_CACHE_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let key = format!("test_put_get:{}", crate::now_secs());
        fetch_cache_put(&key, &resp("https://e.com"));
        let got = fetch_cache_get(&key);
        assert!(got.is_some());
        assert_eq!(got.unwrap().url, "https://e.com");
    }

    #[test]
    fn cache_get_miss_for_unknown_key() {
        let _guard = FETCH_CACHE_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let key = format!("test_miss:{}:{}", crate::now_secs(), std::process::id());
        assert!(fetch_cache_get(&key).is_none());
    }

    #[test]
    fn cache_evicts_oldest_when_over_capacity() {
        let _guard = FETCH_CACHE_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        // Clear the shared global cache so other tests' entries don't interfere.
        if let Ok(mut cache) = FETCH_CACHE.entries.lock() {
            cache.clear();
        }
        // Insert well over CACHE_CAPACITY entries.
        let base = crate::now_secs();
        for i in 0..CACHE_CAPACITY + 10 {
            let key = format!("test_evict:{i}:{base}");
            fetch_cache_put(&key, &resp(&format!("https://e.com/{i}")));
        }
        // The cache should stay at or below CACHE_CAPACITY (not grow unbounded).
        if let Ok(cache) = FETCH_CACHE.entries.lock() {
            assert!(
                cache.len() <= CACHE_CAPACITY,
                "cache grew to {} entries (capacity {})",
                cache.len(),
                CACHE_CAPACITY,
            );
        }
    }

    #[test]
    fn cache_expired_entry_removed_on_get() {
        let _guard = FETCH_CACHE_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        // Insert with a timestamp far in the past to simulate expiry.
        let key = format!("test_expired:{}", crate::now_secs());
        if let Ok(mut cache) = FETCH_CACHE.entries.lock() {
            cache.insert(key.clone(), (0, resp("https://expired.com")));
        }
        // get should return None and remove the stale entry.
        assert!(fetch_cache_get(&key).is_none());
        // Confirm it was actually removed from the map.
        if let Ok(cache) = FETCH_CACHE.entries.lock() {
            assert!(!cache.contains_key(&key));
        }
    }

    #[test]
    fn clear_idle_caches_drops_fetch_cache_entries() {
        let _guard = FETCH_CACHE_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let key = format!("test_idle_clear:{}", crate::now_secs());
        fetch_cache_put(&key, &resp("https://idle-clear.example"));
        assert!(fetch_cache_get(&key).is_some());
        crate::server::clear_idle_caches();
        assert!(fetch_cache_get(&key).is_none());
    }

    // v0.3.1 Windows report P2-4: guessed parameter names (count/limit/num)
    // were silently ignored by serde, so the response read as "max_results
    // is ignored" when the caller's cap never landed. Unknown fields now
    // 400 at the door instead of being swallowed.
    #[test]
    fn search_request_rejects_guessed_param_names() {
        for bad in [
            r#"{"q":"x","count":5}"#,
            r#"{"q":"x","limit":5}"#,
            r#"{"q":"x","num":5}"#,
        ] {
            assert!(
                serde_json::from_str::<SearchRequest>(bad).is_err(),
                "guessed param must be rejected loudly: {bad}"
            );
        }
    }

    #[test]
    fn search_request_accepts_engines_and_time_range() {
        let r: SearchRequest =
            serde_json::from_str(r#"{"q":"x","engines":["baidu"],"time_range":"day"}"#).unwrap();
        assert_eq!(r.engines, vec!["baidu"]);
        assert_eq!(r.time_range.as_deref(), Some("day"));
    }

    #[test]
    fn render_tier_browser_is_canonical() {
        let browser: FetchRequest =
            serde_json::from_str(r#"{"url":"https://e.com","render_tier":"browser"}"#).unwrap();
        assert_eq!(browser.render_tier, RenderTier::Browser);
        // The retired alias must now FAIL to parse — unknown tiers are
        // rejected at the door, not silently coerced.
        assert!(
            serde_json::from_str::<FetchRequest>(
                r#"{"url":"https://e.com","render_tier":"obscura"}"#
            )
            .is_err()
        );
        assert_eq!(
            serde_json::to_value(RenderTier::Browser).unwrap(),
            serde_json::json!("browser")
        );
    }

    #[test]
    fn round57_fetch_cache_key_is_fixed_sha256_and_caps_xhr_payloads() {
        let mut r1 = req("https://e.com/page");
        r1.cookies = vec!["session=SUPER_SECRET_COOKIE_TOKEN".into()];
        let k1 = fetch_cache_key(&r1);
        assert_eq!(k1.len(), 64, "SHA-256 hex digest must be fixed 64 bytes");
        assert!(k1.bytes().all(|b| b.is_ascii_hexdigit()));
        assert!(!k1.contains("SUPER_SECRET_COOKIE_TOKEN"));

        let mut r2 = r1.clone();
        r2.cookies = vec!["session=OTHER_COOKIE".into()];
        assert_ne!(k1, fetch_cache_key(&r2));

        // Oversized XHR payload must skip caching even when content is empty.
        let mut huge_xhr = resp("https://e.com/huge-xhr");
        huge_xhr.content.clear();
        huge_xhr.xhr.push(serde_json::json!({
            "url": "https://e.com/api",
            "body": "x".repeat(3 * 1024 * 1024),
        }));
        let key = format!("test_huge_xhr:{}", crate::now_secs());
        fetch_cache_put(&key, &huge_xhr);
        assert!(fetch_cache_get(&key).is_none());
    }

    #[test]
    fn fetch_cache_evicts_expired_then_oldest_on_byte_budget() {
        let cache = crate::server::TtlCache::new(CACHE_CAPACITY);
        let ttl = 600;
        let budget = 250 * 1024;
        let now = crate::now_secs();

        let make_sized = |url: &str, bytes: usize| {
            let mut r = resp(url);
            r.content = "x".repeat(bytes);
            r
        };

        // Seed one expired entry and one older-but-fresh entry (100 KiB each).
        {
            let mut entries = cache.entries.lock().unwrap();
            entries.insert(
                "expired".to_string(),
                (0, make_sized("https://e.com/exp", 100 * 1024)),
            );
            entries.insert(
                "older".to_string(),
                (
                    now.saturating_sub(20),
                    make_sized("https://e.com/old", 100 * 1024),
                ),
            );
        }

        // Inserting a 100 KiB entry pushes past 250 KiB -> evicts expired first,
        // keeping the still-fresh "older" entry.
        fetch_cache_put_with_budget(
            &cache,
            "fresh",
            &make_sized("https://e.com/fresh", 100 * 1024),
            ttl,
            budget,
        );
        assert!(cache.get("expired", ttl).is_none());
        assert!(cache.get("older", ttl).is_some());
        assert!(cache.get("fresh", ttl).is_some());

        // Another 100 KiB entry must evict the oldest fresh entry ("older").
        fetch_cache_put_with_budget(
            &cache,
            "newest",
            &make_sized("https://e.com/newest", 100 * 1024),
            ttl,
            budget,
        );
        assert!(cache.get("older", ttl).is_none());
        assert!(cache.get("fresh", ttl).is_some());
        assert!(cache.get("newest", ttl).is_some());

        // Single entry larger than budget is skipped without evicting live entries.
        fetch_cache_put_with_budget(
            &cache,
            "too_big",
            &make_sized("https://e.com/big", 300 * 1024),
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
            .map(|(_, v)| fetch_response_approx_bytes(v))
            .sum();
        assert!(
            total_bytes <= budget,
            "cache bytes {total_bytes} exceeded budget {budget}"
        );

        assert_eq!(
            parse_fetch_cache_budget_bytes(None, DEFAULT_FETCH_CACHE_MB),
            32 * 1024 * 1024
        );
        assert_eq!(
            parse_fetch_cache_budget_bytes(Some("64"), DEFAULT_FETCH_CACHE_MB),
            64 * 1024 * 1024
        );
        assert_eq!(
            parse_fetch_cache_budget_bytes(Some("0"), DEFAULT_FETCH_CACHE_MB),
            0
        );
        assert_eq!(
            parse_fetch_cache_budget_bytes(Some("invalid"), DEFAULT_FETCH_CACHE_MB),
            32 * 1024 * 1024
        );
    }
}
