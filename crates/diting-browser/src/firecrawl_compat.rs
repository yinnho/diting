//! Firecrawl-compatible `/v1/scrape` endpoint.
//!
//! Lets existing Firecrawl clients switch to diting by changing only the
//! base URL. Plain scrapes (no actions) use the fast layered renderer. When the
//! request carries actions or a screenshot, we run a real single-page browser
//! session: navigate once, execute the actions in order on that page, then
//! extract content (and optionally a screenshot) from its final state.

use axum::{
    Json,
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
};
use serde::{Deserialize, Serialize};

use crate::render::smart_fetch;
use crate::{AppError, FetchRequest, OutputFormat};

/// Firecrawl `/v1/scrape` (and `/v2/scrape`) request.
///
/// Unknown fields are ignored (serde's default), so existing Firecrawl SDK
/// callers can switch to Diting by changing only the base URL.
#[derive(Debug, Deserialize)]
pub struct ScrapeRequest {
    pub url: String,
    #[serde(default = "default_formats")]
    pub formats: Vec<String>,
    /// Keep only main article content (prunes nav/footer/aside/banner chrome).
    /// Default true (matches Firecrawl).
    #[serde(
        default = "default_true",
        rename = "onlyMainContent",
        alias = "only_main_content"
    )]
    pub only_main_content: bool,
    /// CSS selectors or tag names whose matching subtrees are kept (Firecrawl
    /// `includeTags`). Used when `selector` is not explicitly set.
    #[serde(default, rename = "includeTags", alias = "include_tags")]
    pub include_tags: Vec<String>,
    /// CSS selectors or tag names whose matching subtrees are stripped before
    /// Markdown extraction (Firecrawl `excludeTags`).
    #[serde(default, rename = "excludeTags", alias = "exclude_tags")]
    pub exclude_tags: Vec<String>,
    /// Milliseconds to wait for JS rendering (accepts both `waitFor` and `wait_for`).
    #[serde(default, rename = "waitFor", alias = "wait_for")]
    pub wait_for: Option<u64>,
    /// Overall cap for the whole scrape, in milliseconds (Firecrawl defaults
    /// to 30000). A miss answers `success:false` with `metadata.status_code`
    /// 504. `None` or `0` leaves each path to its own budgets.
    #[serde(default)]
    pub timeout: Option<u32>,
    /// Pre-extraction actions, executed sequentially on a single page.
    #[serde(default)]
    pub actions: Vec<ScrapeAction>,
    /// Optional CSS selector narrowing extraction to matching elements.
    #[serde(default)]
    pub selector: Option<String>,
    /// TLS fingerprint override (stealth mode only): "chrome145", "firefox133", etc.
    #[serde(default)]
    pub tls_fingerprint: Option<String>,
    /// Capture the full scrolled page height (can be large) instead of just the
    /// viewport, when a screenshot is requested via `formats: ["screenshot"]`
    /// with no `screenshot` action. Default true (matches Firecrawl). Ignored
    /// when a `screenshot` action is present — its `fullPage` field wins.
    #[serde(default = "default_screenshot_full_page")]
    pub screenshot_full_page: bool,
    /// Optional Diting extension: fold inline links into numbered `[label][n]`
    /// citations and return `data.references`. Can also be enabled via the
    /// `X-Diting-Citations: 1` header (handy for Firecrawl SDKs whose client
    /// schema validates `formats` strictly and rejects `"citations"`).
    #[serde(default)]
    pub citations: bool,
    /// Optional Diting extension: attach heading-aware, table-header-repeating,
    /// self-contained-citation `data.chunks` alongside Markdown. Can also be
    /// enabled via the `X-Diting-Chunks: 1` header.
    #[serde(default)]
    pub chunks: bool,
    /// Optional character ceiling per chunk when `chunks` is enabled.
    #[serde(default, rename = "chunkMaxChars", alias = "chunk_max_chars")]
    pub chunk_max_chars: Option<usize>,
}

fn default_true() -> bool {
    true
}

fn default_screenshot_full_page() -> bool {
    true
}

fn default_formats() -> Vec<String> {
    vec!["markdown".into()]
}

/// A pre-extraction action, executed in order on the same page. `click`,
/// `writeText`, `pressKey`, `scroll` and `wait` all run against the live page;
/// `screenshot` captures the page's final state (needs the `screenshot` feature).
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type")]
pub enum ScrapeAction {
    #[serde(rename = "click")]
    Click { selector: String },
    #[serde(rename = "wait")]
    Wait { milliseconds: u32 },
    #[serde(rename = "screenshot")]
    Screenshot {
        /// Capture the full scrolled page height (can be large) instead of just
        /// the viewport. Default false — viewport-only keeps buffers bounded.
        #[cfg_attr(not(feature = "screenshot"), allow(dead_code))] // read only by the screenshot-feature path
        #[serde(default, rename = "fullPage")]
        full_page: bool,
    },
    #[serde(rename = "scroll")]
    Scroll,
    #[serde(rename = "writeText")]
    WriteText {
        text: String,
        selector: Option<String>,
    },
    #[serde(rename = "pressKey")]
    PressKey { key: String },
}

/// Firecrawl `/v1/scrape` response.
#[derive(Debug, Serialize)]
pub struct ScrapeResponse {
    pub success: bool,
    /// Top-level error string populated when `success` is false (matches
    /// Firecrawl v1/v2 SDK error parsing alongside `data.metadata.error`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub data: ScrapeData,
}

#[derive(Debug, Serialize)]
pub struct ScrapeData {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub markdown: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub html: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub links: Option<Vec<String>>,
    /// Deduplicated 1-based reference links when citations are requested.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub references: Option<Vec<crate::html_md::FetchReference>>,
    /// Optional heading-aware retrieval chunks when `chunks` / `X-Diting-Chunks` is enabled.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chunks: Option<Vec<crate::html_md::FetchChunk>>,
    /// Base64 data-URI PNG of the rendered page, present when a `screenshot`
    /// action or `formats: ["screenshot"]` is requested and the binary is built
    /// with the `screenshot` feature.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub screenshot: Option<String>,
    pub metadata: ScrapeMetadata,
}

#[derive(Debug, Serialize)]
pub struct ScrapeMetadata {
    pub title: Option<String>,
    /// Firecrawl calls this `sourceURL` (camelCase).
    #[serde(rename = "sourceURL")]
    pub source_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Firecrawl calls this `statusCode` (camelCase).
    #[serde(rename = "statusCode")]
    pub status_code: u16,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Maximum number of actions accepted in a single `/v1/scrape` request so an
/// unbounded action list without `timeout` cannot hold a V8 thread indefinitely.
const MAX_SCRAPE_ACTIONS: usize = 128;
/// Default and hard maximum total wall-clock budget for `/v1/scrape` requests.
const DEFAULT_SCRAPE_TIMEOUT_MS: u64 = 60_000;
const MAX_SCRAPE_TIMEOUT_MS: u64 = 180_000;
/// Cumulative cap across all `ScrapeAction::Wait` actions in one request so
/// 128 × 60s waits cannot hold a `V8_PAGE_GATE` slot for hours.
const MAX_TOTAL_WAIT_MS: u64 = 60_000;
/// Per-evaluation V8 watchdog cap on the Firecrawl session path so a hostile
/// page's infinite synchronous JS loop cannot permanently leak a `v8-page`
/// thread or `V8_PAGE_GATE` permit.
const SCRAPE_EVAL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// Validate that a scrape target or action-triggered navigation URL uses an
/// explicit `http:` or `https:` scheme — delegates to the shared face validator.
pub(crate) fn is_http_or_https(raw: &str) -> bool {
    crate::server::is_http_or_https(raw)
}

fn effective_selector(req: &ScrapeRequest) -> Option<String> {
    if let Some(sel) = req
        .selector
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(sel.to_string());
    }
    let joined: Vec<&str> = req
        .include_tags
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    if joined.is_empty() {
        None
    } else {
        Some(joined.join(", "))
    }
}

fn header_truthy(headers: &HeaderMap, name: &str) -> bool {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .is_some_and(|v| {
            v == "1" || v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("yes")
        })
}

/// Handle `POST /v1/scrape` and `POST /v2/scrape`.
pub async fn scrape_handler(
    headers: HeaderMap,
    Json(req): Json<ScrapeRequest>,
) -> Result<impl IntoResponse, AppError> {
    if !is_http_or_https(&req.url) {
        return Ok(scrape_failure(
            &req.url,
            400,
            "unsupported url scheme: only http and https are allowed".to_string(),
        ));
    }
    if req.actions.len() > MAX_SCRAPE_ACTIONS {
        return Ok(scrape_failure(
            &req.url,
            400,
            format!(
                "too many actions ({} > max {})",
                req.actions.len(),
                MAX_SCRAPE_ACTIONS
            ),
        ));
    }
    if let Err(e) = crate::robots::assert_allowed(&req.url).await {
        return Ok(scrape_failure(&req.url, 403, e));
    }
    let wants_html = req.formats.iter().any(|f| f == "html" || f == "rawHtml");
    let wants_citations = req.citations
        || header_truthy(&headers, "x-diting-citations")
        || req.formats.iter().any(|f| f == "citations");
    let wants_chunks = req.chunks || header_truthy(&headers, "x-diting-chunks");
    let wants_markdown =
        wants_citations || wants_chunks || req.formats.iter().any(|f| f == "markdown");
    let wants_links = req.formats.iter().any(|f| f == "links");
    let wants_screenshot = req
        .actions
        .iter()
        .any(|a| matches!(a, ScrapeAction::Screenshot { .. }))
        || req.formats.iter().any(|f| f == "screenshot");

    // Screenshots can only be produced when built with the `screenshot` feature.
    // Without it, don't route to a session (or imply success) just for one.
    #[cfg(feature = "screenshot")]
    let screenshot_available = true;
    #[cfg(not(feature = "screenshot"))]
    let screenshot_available = false;

    // Any action (including `wait`) or a screenshot needs the single-page
    // session. A `wait` action must drive the V8 event loop — the fast path's
    // Tier-1 HTTP-direct can return an unrendered SPA shell and ignores
    // wait_secs entirely, so a Wait-only scrape of a JS-rendered page would
    // miss the JS-injected content. Plain scrapes (no actions) stay fast.
    let needs_session = !req.actions.is_empty() || (wants_screenshot && screenshot_available);
    let deadline = scrape_deadline(&req);

    if needs_session {
        return Ok(scrape_with_session(
            &req,
            wants_html,
            wants_markdown,
            wants_citations,
            wants_chunks,
            wants_links,
            wants_screenshot,
            deadline,
        )
        .await);
    }
    Ok(scrape_with_fetch(
        &req,
        wants_html,
        wants_markdown,
        wants_citations,
        wants_chunks,
        wants_links,
        deadline,
    )
    .await)
}

/// The request's overall budget: the instant it runs out and the millisecond
/// count it was set from. `None` = no cap.
type ScrapeDeadline = Option<(tokio::time::Instant, u64)>;

/// The scrape ran past its `timeout`. Its own type so a miss answers 504
/// instead of the generic 500.
#[derive(Debug)]
struct ScrapeTimeout(u64);

impl std::fmt::Display for ScrapeTimeout {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "timed out after {} ms", self.0)
    }
}

impl std::error::Error for ScrapeTimeout {}

/// Start the clock for `req.timeout`. Taken here, before either path does
/// any work, so the cap covers the whole scrape. Always bounded by
/// `MAX_SCRAPE_TIMEOUT_MS` (defaulting to `DEFAULT_SCRAPE_TIMEOUT_MS` when
/// omitted or zero) so a single scrape can never hold `V8_PAGE_GATE` forever.
fn scrape_deadline(req: &ScrapeRequest) -> ScrapeDeadline {
    let ms = req
        .timeout
        .filter(|ms| *ms > 0)
        .map(u64::from)
        .unwrap_or(DEFAULT_SCRAPE_TIMEOUT_MS)
        .min(MAX_SCRAPE_TIMEOUT_MS);
    Some((
        tokio::time::Instant::now() + std::time::Duration::from_millis(ms),
        ms,
    ))
}

fn deadline_expired(deadline: ScrapeDeadline) -> bool {
    deadline.is_some_and(|(at, _)| tokio::time::Instant::now() >= at)
}

fn eval_budget(deadline: ScrapeDeadline) -> std::time::Duration {
    match deadline {
        Some((at, _)) => at
            .saturating_duration_since(tokio::time::Instant::now())
            .min(SCRAPE_EVAL_TIMEOUT)
            .max(std::time::Duration::from_millis(100)),
        None => SCRAPE_EVAL_TIMEOUT,
    }
}

/// Run `fut` under the request deadline. An expired future is dropped where
/// it is awaited — for the session path that is the V8 thread, so the page
/// and browser are freed there.
async fn under_deadline<T>(
    deadline: ScrapeDeadline,
    fut: impl std::future::Future<Output = anyhow::Result<T>>,
) -> anyhow::Result<T> {
    match deadline {
        Some((at, ms)) => tokio::time::timeout_at(at, fut)
            .await
            .unwrap_or_else(|_| Err(ScrapeTimeout(ms).into())),
        None => fut.await,
    }
}

/// HTTP + `metadata.statusCode` for a failed scrape: timeout is 504,
/// per-domain rate budget is 429, robots disallow is 403, the rest 500.
fn failure_code(e: &anyhow::Error) -> u16 {
    if e.is::<ScrapeTimeout>() {
        return 504;
    }
    let msg = e.to_string();
    if msg.starts_with("rate limit:") || msg.starts_with("rate limited:") {
        return 429;
    }
    if msg.starts_with("robots disallowed:") {
        return 403;
    }
    500
}

#[allow(clippy::too_many_arguments)]
fn convert_html_to_markdown_and_refs(
    raw_html: &str,
    base: Option<&url::Url>,
    only_main_content: bool,
    exclude_tags: &[String],
    wants_markdown: bool,
    wants_citations: bool,
    wants_chunks: bool,
    chunk_max_chars: Option<usize>,
) -> (
    Option<String>,
    Option<Vec<crate::html_md::FetchReference>>,
    Option<Vec<crate::html_md::FetchChunk>>,
) {
    if !wants_markdown {
        return (None, None, None);
    }
    let stripped = crate::render::strip_non_content(raw_html);
    let raw_md = if only_main_content {
        crate::html_md::parse_main_html_filtered(&stripped, base, exclude_tags, false)
    } else {
        crate::html_md::parse_html_filtered(&stripped, base, exclude_tags, false)
    };
    let max_c = chunk_max_chars.unwrap_or(0);
    if wants_citations {
        let cited = diting_html2md::fold_reference_links(&raw_md);
        let chunks = wants_chunks.then(|| {
            diting_html2md::chunk_cited_markdown(&cited, max_c)
                .into_iter()
                .map(Into::into)
                .collect()
        });
        let refs: Vec<crate::html_md::FetchReference> =
            cited.references.into_iter().map(Into::into).collect();
        (
            Some(cited.markdown),
            (!refs.is_empty()).then_some(refs),
            chunks,
        )
    } else {
        let chunks = wants_chunks.then(|| {
            diting_html2md::chunk_markdown(&raw_md, max_c)
                .into_iter()
                .map(Into::into)
                .collect()
        });
        (Some(raw_md), None, chunks)
    }
}

/// Firecrawl v1/v2 failure shape: real HTTP status code + `success: false` +
/// top-level `error` + `data.metadata.{statusCode, error}` so official SDKs
/// (e.g. `firecrawl-py`) raise the right error class with the real message.
fn scrape_failure(
    url: &str,
    status_code: u16,
    error: String,
) -> (StatusCode, Json<ScrapeResponse>) {
    let http_status =
        StatusCode::from_u16(status_code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    (
        http_status,
        Json(ScrapeResponse {
            success: false,
            error: Some(error.clone()),
            data: ScrapeData {
                markdown: None,
                html: None,
                links: None,
                references: None,
                chunks: None,
                screenshot: None,
                metadata: ScrapeMetadata {
                    title: None,
                    source_url: url.to_string(),
                    description: None,
                    status_code,
                    error: Some(error),
                },
            },
        }),
    )
}

/// Fast path: plain scrape with no interactive actions. Uses the layered
/// renderer (HTTP direct when the page is static, browser when JS is needed).
#[allow(clippy::too_many_arguments)]
async fn scrape_with_fetch(
    req: &ScrapeRequest,
    wants_html: bool,
    wants_markdown: bool,
    wants_citations: bool,
    wants_chunks: bool,
    wants_links: bool,
    deadline: ScrapeDeadline,
) -> (StatusCode, Json<ScrapeResponse>) {
    // Request raw HTML only when the caller asked for html or links.
    // `onlyMainContent: false` rides `FetchRequest::full_document` natively on
    // LiveDom (preserving Shadow DOM / iframes / computed visibility).
    let need_raw_html = wants_html || wants_links;
    let format = if need_raw_html {
        OutputFormat::Html
    } else if wants_citations {
        OutputFormat::Citations
    } else {
        OutputFormat::Markdown
    };
    let eff_selector = effective_selector(req);
    // Fold any `wait` actions into the settle budget. Take the larger of
    // wait_for and the summed wait actions (they express the same intent —
    // don't silently drop one when the other is set). Round up to the next
    // second so a sub-second wait (e.g. 500ms) still yields ≥1s of settle,
    // not zero.
    let extra_wait_ms: u64 = req.actions.iter().fold(0u64, |acc, a| match a {
        ScrapeAction::Wait { milliseconds } => acc.saturating_add(u64::from(*milliseconds)),
        _ => acc,
    });
    let wait_ms = req.wait_for.unwrap_or(0).max(extra_wait_ms).min(60_000);
    let fetch_req = FetchRequest {
        url: req.url.clone(),
        format: format.clone(),
        selector: eff_selector,
        wait_secs: None,
        wait_ms: (wait_ms > 0).then_some(wait_ms),
        wait_until: None,
        timeout_ms: deadline.map(|(_, ms)| ms),
        use_proxy: false,
        cookies: vec![],
        max_chars: 0, // Firecrawl clients expect full content.
        auto_bypass_challenge: true,
        render_tier: Default::default(),
        tls_fingerprint: req.tls_fingerprint.clone(),
        js_extract: None,
        // Firecrawl clients run their own pipelines on the content — the
        // agent-facing sanitize story is ours, not theirs.
        sanitize: false,
        capture_xhr: None,
        // The compat face maps no cost knobs — cheap default stays.
        layout: false,
        resources: false,
        reference_links: wants_citations,
        exclude_selectors: req.exclude_tags.clone(),
        chunks: wants_chunks && !need_raw_html,
        chunk_max_chars: req.chunk_max_chars,
        tables: false,
        full_document: !req.only_main_content,
        viewport: None,
        disable_css: false,
    };

    match under_deadline(deadline, smart_fetch(fetch_req)).await {
        Ok(resp) => {
            let base = url::Url::parse(&resp.url).ok();
            let (markdown, html, links, references, chunks) = match format {
                OutputFormat::Html => {
                    let raw = &resp.content;
                    let (md, refs, ch) = convert_html_to_markdown_and_refs(
                        raw,
                        base.as_ref(),
                        req.only_main_content,
                        &req.exclude_tags,
                        wants_markdown,
                        wants_citations,
                        wants_chunks,
                        req.chunk_max_chars,
                    );
                    let h = wants_html.then(|| resp.content.clone());
                    let l = wants_links.then(|| crate::html_md::extract_links(raw, base.as_ref()));
                    (md, h, l, refs, ch)
                }
                OutputFormat::Markdown | OutputFormat::Citations => {
                    let md = if wants_markdown {
                        Some(resp.content.clone())
                    } else {
                        None
                    };
                    let refs = if wants_citations && !resp.references.is_empty() {
                        Some(resp.references.clone())
                    } else {
                        None
                    };
                    let ch = if wants_chunks && !resp.chunks.is_empty() {
                        Some(resp.chunks.clone())
                    } else {
                        None
                    };
                    (md, None, None, refs, ch)
                }
                OutputFormat::Text => (Some(resp.content.clone()), None, None, None, None),
            };

            let description = html.as_deref().and_then(extract_description);
            let data = ScrapeData {
                markdown,
                html,
                links,
                references,
                chunks,
                screenshot: None,
                metadata: ScrapeMetadata {
                    title: resp.title.clone(),
                    source_url: resp.url.clone(),
                    description,
                    status_code: resp.status.unwrap_or(200),
                    error: None,
                },
            };
            (
                StatusCode::OK,
                Json(ScrapeResponse {
                    success: true,
                    error: None,
                    data,
                }),
            )
        }
        Err(e) => scrape_failure(&req.url, failure_code(&e), e.to_string()),
    }
}

/// Result of a single-page session scrape.
struct ScrapeSessionOutcome {
    url: String,
    title: Option<String>,
    /// JS-rendered DOM (selector-scoped when `selector` was given).
    html: String,
    /// Raw PNG bytes of the rendered page, if requested (screenshot feature).
    screenshot_png: Option<Vec<u8>>,
}

/// Run all actions sequentially on a single page, then extract markdown/html
/// (and optionally a screenshot) from that page's final state.
#[allow(clippy::too_many_arguments)]
async fn scrape_with_session(
    req: &ScrapeRequest,
    wants_html: bool,
    wants_markdown: bool,
    wants_citations: bool,
    wants_chunks: bool,
    wants_links: bool,
    wants_screenshot: bool,
    deadline: ScrapeDeadline,
) -> (StatusCode, Json<ScrapeResponse>) {
    // Per-domain page budget — the actions path must not become a scrape
    // side door around the plain path's gate in smart_fetch.
    if let Err(e) = crate::rate::check_domain(&req.url) {
        return scrape_failure(&req.url, 429, e);
    }
    let url = req.url.clone();
    let actions = req.actions.clone();
    let selector = effective_selector(req);
    let tls_fingerprint = req.tls_fingerprint.clone();
    let wait_for_ms = req.wait_for.unwrap_or(0).min(60_000);
    let screenshot_full_page = req.screenshot_full_page;

    // Acquire V8_PAGE_SEM asynchronously and dispatch directly onto the unified
    // isolate worker pool without occupying a Tokio blocking thread.
    let outcome = crate::server::run_on_local_runtime_async(move |_rt| {
            Box::pin(async move {
            // The deadline is enforced INSIDE the local runtime. An outer
            // `timeout` around the blocking task would only abandon it — the
            // V8 page keeps running on its own thread. Expiring here drops
            // the future at its next await point on the owning thread, which
            // is where page and browser must be freed.
            under_deadline(deadline, async {
            let browser = crate::server::build_browser(false, &url, tls_fingerprint.as_deref())?;
            let mut page = browser.new_page().await?;
            if screenshot_full_page {
                page.inner
                    .set_layout_policy(diting::diting_browser::LayoutPolicy::OnDemand);
            }
            page.goto(&url).await?;
            let landed = page.url();
            if !landed.is_empty()
                && let Err(e) = crate::robots::assert_allowed_walk(&landed, &[]).await {
                    return Err(anyhow::anyhow!("robots disallowed: {e}"));
                }

            // Auto-bypass Cloudflare Turnstile challenges, matching do_fetch —
            // otherwise the "Just a moment..." stub would be scraped as content.
            crate::server::maybe_bypass_challenge(&mut page).await?;

            // Let JS settle after navigation before running actions.
            page.settle(wait_for_ms.max(2000)).await;

            let mut total_wait_ms: u64 = 0;
            for action in &actions {
                if deadline_expired(deadline) {
                    return Err(ScrapeTimeout(deadline.map(|(_, ms)| ms).unwrap_or(0)).into());
                }
                match action {
                    ScrapeAction::Click { selector } => {
                        let nav = page
                            .inner
                            .dispatch_native_input(
                                &diting::diting_js::NativeInputOp::ClickSelectorNav {
                                    selector: selector.clone(),
                                },
                                eval_budget(deadline),
                            )
                            .unwrap_or(serde_json::Value::Null);
                        let mut navigated = false;
                        if let Some(url) = nav.as_str().filter(|s| is_http_or_https(s))
                            && crate::rate::check_domain(url).is_ok()
                                && crate::robots::assert_allowed(url).await.is_ok()
                            {
                                // A dead/timeout target must not abort the scrape —
                                // log and continue with the current page state.
                                if let Err(e) = page.goto(url).await {
                                    tracing::warn!("firecrawl click goto failed: {}", e);
                                } else {
                                    navigated = true;
                                }
                            }
                        // Drain any JS-initiated navigation from the click handler
                        // (location.href / form.submit) that evaluate couldn't
                        // complete.
                        match page.process_pending_navigation().await {
                            Ok(true) => navigated = true,
                            Ok(false) => {}
                            Err(e) => tracing::warn!("firecrawl click nav drain failed: {}", e),
                        }
                        if navigated {
                            let landed = page.url();
                            if !landed.is_empty() {
                                if let Err(e) = crate::rate::check_domain(&landed) {
                                    return Err(anyhow::anyhow!("rate limited: {e}"));
                                }
                                if let Err(e) = crate::robots::assert_allowed_walk(&landed, &[]).await {
                                    return Err(anyhow::anyhow!("robots disallowed: {e}"));
                                }
                            }
                            // Let the target page's async render land before the
                            // next action runs (SPA routes render after load).
                            page.settle(1200).await;
                        }
                    }
                    ScrapeAction::Wait { milliseconds } => {
                        // Caller-supplied (u32 ≈ 49 days): cap both single wait
                        // and cumulative wait across all actions at 60 s.
                        let remaining_wait = MAX_TOTAL_WAIT_MS.saturating_sub(total_wait_ms);
                        let ms = u64::from(*milliseconds).min(remaining_wait);
                        if ms > 0 {
                            total_wait_ms = total_wait_ms.saturating_add(ms);
                            tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
                        }
                    }
                    ScrapeAction::WriteText { text, selector } => {
                        if let Some(sel) = selector {
                            let _ = page.inner.dispatch_native_input(
                                &diting::diting_js::NativeInputOp::WriteTextSelector {
                                    selector: sel.clone(),
                                    text: text.clone(),
                                },
                                eval_budget(deadline),
                            );
                        }
                    }
                    ScrapeAction::PressKey { key } => {
                        let (code, key_code) = key_code_for(key);
                        let nav = page
                            .inner
                            .dispatch_native_input(
                                &diting::diting_js::NativeInputOp::PressKeyNav {
                                    key: key.clone(),
                                    code,
                                    key_code,
                                    submit_get_form: key.eq_ignore_ascii_case("enter"),
                                },
                                eval_budget(deadline),
                            )
                            .unwrap_or(serde_json::Value::Null);
                        let mut navigated = false;
                        if let Some(url) = nav.as_str().filter(|s| is_http_or_https(s))
                            && crate::rate::check_domain(url).is_ok()
                                && crate::robots::assert_allowed(url).await.is_ok()
                            {
                                // A dead/timeout target must not abort the scrape —
                                // log and continue with the current page state.
                                if let Err(e) = page.goto(url).await {
                                    tracing::warn!("firecrawl pressKey goto failed: {}", e);
                                } else {
                                    navigated = true;
                                }
                            }
                        // Drain a navigation the site's own key handler started
                        // (e.g. Enter on a POST form whose submit handler runs).
                        match page.process_pending_navigation().await {
                            Ok(true) => navigated = true,
                            Ok(false) => {}
                            Err(e) => tracing::warn!("firecrawl pressKey nav drain failed: {}", e),
                        }
                        if navigated {
                            let landed = page.url();
                            if !landed.is_empty() {
                                if let Err(e) = crate::rate::check_domain(&landed) {
                                    return Err(anyhow::anyhow!("rate limited: {e}"));
                                }
                                if let Err(e) = crate::robots::assert_allowed_walk(&landed, &[]).await {
                                    return Err(anyhow::anyhow!("robots disallowed: {e}"));
                                }
                            }
                            page.settle(1200).await;
                        }
                    }
                    ScrapeAction::Scroll => {
                        page.scroll_by(0, 800);
                    }
                    ScrapeAction::Screenshot { .. } => {
                        // Captured from the page's final state below.
                    }
                }
            }

            // Let async effects of the actions land before extracting.
            page.settle(1500).await;

            let final_url = page.url();
            if !final_url.is_empty()
                && let Err(e) = crate::robots::assert_allowed_walk(&final_url, &[]).await {
                    return Err(anyhow::anyhow!("robots disallowed: {e}"));
                }
            let title = page
                .evaluate_with_timeout(
                    "(document.title||'').trim()\
                     || ((document.querySelector('meta[property=\"og:title\"],meta[name=\"twitter:title\"]')||{}).content||'').trim()\
                     || ((document.querySelector('h1,#activity-name,.article-title')||{}).textContent||'').trim()\
                     || ''",
                    eval_budget(deadline),
                )
                .as_str()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            let full_html = page
                .evaluate_with_timeout(
                    "document.documentElement ? document.documentElement.outerHTML : ''",
                    eval_budget(deadline),
                )
                .as_str()
                .unwrap_or("")
                .to_string();

            let html = match &selector {
                Some(sel) => page
                    .evaluate_with_timeout(&format!(
                        "(() => {{ const el = document.querySelector({sel}); return el ? el.outerHTML : (document.documentElement ? document.documentElement.outerHTML : ''); }})()",
                        sel = js_str(sel),
                    ), eval_budget(deadline))
                    .as_str()
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| full_html.clone()),
                None => full_html.clone(),
            };

            // Capture directly from the live page via `Page::capture_rgba`
            // before dropping the V8 page/browser. `full_page`: an explicit
            // Screenshot action's fullPage wins; otherwise the request-level
            // screenshot_full_page (default true, matches Firecrawl) applies.
            #[cfg(feature = "screenshot")]
            let full_page = actions
                .iter()
                .find_map(|a| match a {
                    ScrapeAction::Screenshot { full_page } => Some(*full_page),
                    _ => None,
                })
                .unwrap_or(screenshot_full_page);
            #[cfg(not(feature = "screenshot"))]
            let _ = screenshot_full_page;

            #[cfg(feature = "screenshot")]
            let screenshot_png = if wants_screenshot {
                if deadline_expired(deadline) {
                    return Err(ScrapeTimeout(deadline.map(|(_, ms)| ms).unwrap_or(0)).into());
                }
                match page
                    .inner
                    .capture_rgba(diting::diting_browser::CaptureRgbaRequest {
                        width: Some(1280),
                        height: Some(800),
                        full_page,
                        selector: None,
                        selector_all: false,
                        scale: 1.0,
                        clip: None,
                    })
                    .await
                    .and_then(|frame| {
                        diting::diting_layout::image::encode_png_rgba(
                            frame.width.max(1),
                            frame.height.max(1),
                            &frame.rgba,
                        )
                    }) {
                    Ok(png) => Some(png),
                    Err(e) => {
                        tracing::warn!("firecrawl screenshot render failed: {}", e);
                        None
                    }
                }
            } else {
                None
            };
            drop(page);
            drop(browser);
            #[cfg(not(feature = "screenshot"))]
            let screenshot_png: Option<Vec<u8>> = None;
            #[cfg(not(feature = "screenshot"))]
            let _ = wants_screenshot;

            Ok(ScrapeSessionOutcome {
                url: final_url,
                title,
                html,
                screenshot_png,
            })
            })
            .await
            })
        })
    .await;

    match outcome {
        Ok(outcome) => {
            // Only strip+convert when markdown was requested — strip_non_content
            // allocates a lowercased copy + same-capacity output, wasted on a
            // screenshot-only or html-only request.
            let base = url::Url::parse(&outcome.url).ok();
            let (markdown, references, chunks) = convert_html_to_markdown_and_refs(
                &outcome.html,
                base.as_ref(),
                req.only_main_content,
                &req.exclude_tags,
                wants_markdown,
                wants_citations,
                wants_chunks,
                req.chunk_max_chars,
            );
            let links =
                wants_links.then(|| crate::html_md::extract_links(&outcome.html, base.as_ref()));
            let html = if wants_html { Some(outcome.html) } else { None };
            let description = html.as_deref().and_then(extract_description);
            let screenshot = outcome.screenshot_png.map(|png| {
                use base64::{Engine as _, engine::general_purpose::STANDARD};
                format!("data:image/png;base64,{}", STANDARD.encode(&png))
            });

            let data = ScrapeData {
                markdown,
                html,
                links,
                references,
                chunks,
                screenshot,
                metadata: ScrapeMetadata {
                    title: outcome.title,
                    source_url: outcome.url,
                    description,
                    status_code: 200,
                    error: None,
                },
            };
            (
                StatusCode::OK,
                Json(ScrapeResponse {
                    success: true,
                    error: None,
                    data,
                }),
            )
        }
        Err(e) => scrape_failure(&req.url, failure_code(&e), e.to_string()),
    }
}
/// Encode a Rust string as a JSON string literal (also a valid JS string literal).
fn js_str(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into())
}

/// Map a key name to its DOM `code` and numeric `keyCode` via the engine's
/// shared keyboard table (`diting_js::dom_key_code`).
fn key_code_for(key: &str) -> (String, u32) {
    diting::diting_js::dom_key_code(key)
}

/// Extract `<meta name="description" content="...">` using the engine's real
/// HTML5 parser (`diting_dom::parse_html`) instead of ad-hoc string scanning.
fn extract_description(html: &str) -> Option<String> {
    let dom = diting::diting_dom::parse_html(html);
    let metas = dom.query_selector_all("meta").ok()?;
    for nid in metas {
        let Some(node) = dom.get_node(nid) else {
            continue;
        };
        let is_desc = node
            .get_attribute("name")
            .is_some_and(|n| n.trim().eq_ignore_ascii_case("description"));
        if !is_desc {
            continue;
        }
        if let Some(content) = node
            .get_attribute("content")
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(content.to_string());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A loopback server that accepts every connection and never answers —
    /// a page that hangs. The sockets are held open: dropping one closes
    /// the connection, and the hang turns into a fast transport error.
    fn black_hole() -> u16 {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let mut held = Vec::new();
            for stream in listener.incoming().flatten() {
                held.push(stream);
            }
        });
        port
    }

    /// `DITING_EPHEMERAL=1` for the test's duration. A dying direct leg is
    /// exactly what sentences a host in the route table, and that table is
    /// shared with every real instance through `app_data_dir` — ephemeral
    /// keeps it (and the cookie jar) in memory.
    struct Ephemeral {
        /// Held, never read: the guard itself is the point.
        _lock: std::sync::MutexGuard<'static, ()>,
        saved: Option<std::ffi::OsString>,
    }

    impl Ephemeral {
        fn on() -> Self {
            let lock = crate::config::EPHEMERAL_ENV_LOCK
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let saved = std::env::var_os("DITING_EPHEMERAL");
            crate::test_support::set_env("DITING_EPHEMERAL", "1");
            Self { _lock: lock, saved }
        }
    }

    impl Drop for Ephemeral {
        fn drop(&mut self) {
            match &self.saved {
                Some(v) => crate::test_support::set_env("DITING_EPHEMERAL", v),
                None => crate::test_support::remove_env("DITING_EPHEMERAL"),
            }
        }
    }

    fn hanging_request(port: u16, timeout_ms: u32) -> ScrapeRequest {
        serde_json::from_value(serde_json::json!({
            "url": format!("http://127.0.0.1:{port}/"),
            "formats": ["markdown"],
            "timeout": timeout_ms,
        }))
        .unwrap()
    }

    /// `timeout` used to be accepted and ignored. A miss is now Firecrawl's
    /// failure shape with 504 — on both paths.
    #[tokio::test(flavor = "current_thread")]
    async fn timeout_caps_the_fast_path() {
        let _net = crate::server::test_util::net_env_guard();
        let _ephemeral = Ephemeral::on();
        let req = hanging_request(black_hole(), 300);
        let (status, Json(resp)) = scrape_with_fetch(
            &req,
            false,
            true,
            false,
            false,
            false,
            scrape_deadline(&req),
        )
        .await;
        assert_eq!(status, StatusCode::GATEWAY_TIMEOUT);
        assert!(!resp.success, "{resp:?}");
        assert_eq!(resp.error.as_deref(), Some("timed out after 300 ms"));
        assert_eq!(resp.data.metadata.status_code, 504, "{resp:?}");
        assert_eq!(
            resp.data.metadata.error.as_deref(),
            Some("timed out after 300 ms")
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn timeout_caps_the_session_path() {
        let _net = crate::server::test_util::net_env_guard();
        let _ephemeral = Ephemeral::on();
        let mut req = hanging_request(black_hole(), 500);
        // Any action routes the scrape through the single-page session.
        req.actions = vec![ScrapeAction::Wait {
            milliseconds: 30_000,
        }];
        let (status, Json(resp)) = scrape_with_session(
            &req,
            false,
            true,
            false,
            false,
            false,
            false,
            scrape_deadline(&req),
        )
        .await;
        assert_eq!(status, StatusCode::GATEWAY_TIMEOUT);
        assert!(!resp.success, "{resp:?}");
        assert_eq!(resp.error.as_deref(), Some("timed out after 500 ms"));
        assert_eq!(resp.data.metadata.status_code, 504, "{resp:?}");
        assert_eq!(
            resp.data.metadata.error.as_deref(),
            Some("timed out after 500 ms")
        );
    }

    #[test]
    fn missing_or_zero_timeout_uses_bounded_default() {
        let req: ScrapeRequest = serde_json::from_value(serde_json::json!({
            "url": "http://example.com/",
            "timeout": 0,
        }))
        .unwrap();
        assert_eq!(
            scrape_deadline(&req).map(|(_, ms)| ms),
            Some(DEFAULT_SCRAPE_TIMEOUT_MS)
        );
        let req: ScrapeRequest =
            serde_json::from_value(serde_json::json!({ "url": "http://example.com/" })).unwrap();
        assert_eq!(
            scrape_deadline(&req).map(|(_, ms)| ms),
            Some(DEFAULT_SCRAPE_TIMEOUT_MS)
        );
    }

    /// Fields this face has no counterpart for keep parsing — a Firecrawl
    /// client must be able to switch by changing only the base URL.
    #[test]
    fn unknown_firecrawl_fields_still_parse() {
        let req: ScrapeRequest = serde_json::from_value(serde_json::json!({
            "url": "http://example.com/",
            "onlyMainContent": false,
            "includeTags": ["main"],
        }))
        .unwrap();
        assert_eq!(req.url, "http://example.com/");
        assert_eq!(req.formats, ["markdown"]);
    }

    #[test]
    fn round44_url_scheme_guard_and_extract_description_scoping() {
        assert!(is_http_or_https("https://example.com/a"));
        assert!(is_http_or_https("HTTP://example.com/"));
        assert!(!is_http_or_https("file:///etc/passwd"));
        assert!(!is_http_or_https("JAVASCRIPT:alert(1)"));
        assert!(!is_http_or_https("data:text/html,hi"));

        // Must ignore preceding <meta name="viewport" content="..."> and
        // preserve original capitalization + UTF-8 from the description tag.
        let html = r#"<html><head>
            <meta name="viewport" content="width=device-width, initial-scale=1">
            <meta data-content="wrong" name="description" content="Hello World — 中文摘要">
        </head></html>"#;
        assert_eq!(
            extract_description(html).as_deref(),
            Some("Hello World — 中文摘要")
        );

        // Also works when content precedes name inside the same <meta> tag.
        let html_rev = r#"<meta content="Leading Content" NAME="DESCRIPTION">"#;
        assert_eq!(
            extract_description(html_rev).as_deref(),
            Some("Leading Content")
        );
    }

    #[test]
    fn round60_scrape_deadline_is_always_bounded() {
        let base_req = |timeout: Option<u32>| ScrapeRequest {
            url: "https://example.com/".to_string(),
            formats: vec!["markdown".to_string()],
            only_main_content: true,
            include_tags: vec![],
            exclude_tags: vec![],
            wait_for: None,
            timeout,
            actions: vec![],
            selector: None,
            tls_fingerprint: None,
            screenshot_full_page: true,
            citations: false,
            chunks: false,
            chunk_max_chars: None,
        };
        assert_eq!(
            scrape_deadline(&base_req(None)).map(|(_, ms)| ms),
            Some(DEFAULT_SCRAPE_TIMEOUT_MS)
        );
        assert_eq!(
            scrape_deadline(&base_req(Some(0))).map(|(_, ms)| ms),
            Some(DEFAULT_SCRAPE_TIMEOUT_MS)
        );
        assert_eq!(
            scrape_deadline(&base_req(Some(u32::MAX))).map(|(_, ms)| ms),
            Some(MAX_SCRAPE_TIMEOUT_MS)
        );
        assert_eq!(
            scrape_deadline(&base_req(Some(5_000))).map(|(_, ms)| ms),
            Some(5_000)
        );
    }

    #[test]
    fn scrape_failure_carries_http_status_top_level_error_and_camel_status_code() {
        let (status, Json(resp)) =
            scrape_failure("https://example.com/limited", 429, "rate limited".into());
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        let v = serde_json::to_value(&resp).unwrap();
        assert_eq!(v["success"], false);
        assert_eq!(v["error"], "rate limited");
        assert_eq!(v["data"]["metadata"]["statusCode"], 429);
        assert_eq!(
            v["data"]["metadata"]["sourceURL"],
            "https://example.com/limited"
        );
        assert_eq!(v["data"]["metadata"]["error"], "rate limited");

        assert_eq!(failure_code(&anyhow::anyhow!("rate limit: capped")), 429);
        assert_eq!(failure_code(&anyhow::anyhow!("rate limited: capped")), 429);
        assert_eq!(failure_code(&anyhow::anyhow!("robots disallowed: /")), 403);
        assert_eq!(failure_code(&ScrapeTimeout(500).into()), 504);

        let mut hdrs = HeaderMap::new();
        assert!(!header_truthy(&hdrs, "x-diting-citations"));
        hdrs.insert("x-diting-citations", "1".parse().unwrap());
        hdrs.insert("x-diting-chunks", "true".parse().unwrap());
        assert!(header_truthy(&hdrs, "x-diting-citations"));
        assert!(header_truthy(&hdrs, "x-diting-chunks"));
    }
}
