//! Firecrawl-compatible `/v1/scrape` endpoint.
//!
//! Lets existing Firecrawl clients switch to diting by changing only the
//! base URL. Plain scrapes (no actions) use the fast layered renderer. When the
//! request carries actions or a screenshot, we run a real single-page browser
//! session: navigate once, execute the actions in order on that page, then
//! extract content (and optionally a screenshot) from its final state.

use axum::{http::StatusCode, response::IntoResponse, Json};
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
    /// Deduplicated 1-based reference links when `formats` includes `"citations"`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub references: Option<Vec<crate::html_md::FetchReference>>,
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
/// explicit `http:` or `https:` scheme — blocks `file://`, `data:`, `javascript:`,
/// etc. from reading local files or escaping the HTTP surface.
pub(crate) fn is_http_or_https(raw: &str) -> bool {
    url::Url::parse(raw.trim())
        .map(|u| matches!(u.scheme(), "http" | "https"))
        .unwrap_or(false)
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

/// Handle `POST /v1/scrape` and `POST /v2/scrape`.
pub async fn scrape_handler(Json(req): Json<ScrapeRequest>) -> Result<impl IntoResponse, AppError> {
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
    crate::robots::assert_allowed(&req.url)
        .await
        .map_err(AppError::Forbidden)?;
    let wants_html = req.formats.iter().any(|f| f == "html" || f == "rawHtml");
    let wants_citations = req.formats.iter().any(|f| f == "citations");
    let wants_markdown = wants_citations || req.formats.iter().any(|f| f == "markdown");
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

/// `metadata.status_code` for a failed scrape: a timeout is 504, the rest 500.
fn failure_code(e: &anyhow::Error) -> u16 {
    if e.is::<ScrapeTimeout>() {
        504
    } else {
        500
    }
}

/// Firecrawl's failure shape: HTTP 200, `success:false`, the reason in
/// `metadata.error` — never a bare transport error.
fn scrape_failure(
    url: &str,
    status_code: u16,
    error: String,
) -> (StatusCode, Json<ScrapeResponse>) {
    (
        StatusCode::OK,
        Json(ScrapeResponse {
            success: false,
            data: ScrapeData {
                markdown: None,
                html: None,
                links: None,
                references: None,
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
async fn scrape_with_fetch(
    req: &ScrapeRequest,
    wants_html: bool,
    wants_markdown: bool,
    wants_citations: bool,
    wants_links: bool,
    deadline: ScrapeDeadline,
) -> (StatusCode, Json<ScrapeResponse>) {
    // Request raw HTML when the caller asked for html, links, or explicitly
    // disabled main-content pruning (`onlyMainContent: false`).
    let need_raw_html = wants_html || wants_links || !req.only_main_content;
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
    let wait_secs = if wait_ms > 0 {
        Some(wait_ms.div_ceil(1000))
    } else {
        None
    };
    let fetch_req = FetchRequest {
        url: req.url.clone(),
        format: format.clone(),
        selector: eff_selector,
        wait_secs,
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
        chunks: false,
        chunk_max_chars: None,
        tables: false,
    };

    match under_deadline(deadline, smart_fetch(fetch_req)).await {
        Ok(resp) => {
            let base = url::Url::parse(&resp.url).ok();
            let (markdown, html, links, references) = match format {
                OutputFormat::Html => {
                    let raw = &resp.content;
                    let md_and_refs = if wants_markdown {
                        let stripped = crate::render::strip_non_content(raw);
                        let raw_md = if req.only_main_content {
                            crate::html_md::parse_main_html_filtered(
                                &stripped,
                                base.as_ref(),
                                &req.exclude_tags,
                                false,
                            )
                        } else {
                            crate::html_md::parse_html_filtered(
                                &stripped,
                                base.as_ref(),
                                &req.exclude_tags,
                                false,
                            )
                        };
                        if wants_citations {
                            let cited = diting_html2md::fold_reference_links(&raw_md);
                            let refs: Vec<crate::html_md::FetchReference> =
                                cited.references.into_iter().map(Into::into).collect();
                            (Some(cited.markdown), (!refs.is_empty()).then_some(refs))
                        } else {
                            (Some(raw_md), None)
                        }
                    } else {
                        (None, None)
                    };
                    let h = if wants_html {
                        Some(resp.content.clone())
                    } else {
                        None
                    };
                    let l = if wants_links {
                        Some(crate::html_md::extract_links(raw, base.as_ref()))
                    } else {
                        None
                    };
                    (md_and_refs.0, h, l, md_and_refs.1)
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
                    (md, None, None, refs)
                }
                OutputFormat::Text => (Some(resp.content.clone()), None, None, None),
            };

            let description = html.as_deref().and_then(extract_description);
            let data = ScrapeData {
                markdown,
                html,
                links,
                references,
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
async fn scrape_with_session(
    req: &ScrapeRequest,
    wants_html: bool,
    wants_markdown: bool,
    wants_citations: bool,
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

    // run_on_local_runtime creates its own current-thread runtime (V8 is !Send),
    // so it must run on a blocking thread — same pattern as do_click/do_eval/
    // do_screenshot. Otherwise "cannot start a runtime from within a runtime".
    let outcome = tokio::task::spawn_blocking(move || {
        crate::server::run_on_local_runtime(move |_rt| {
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
            if !landed.is_empty() {
                if let Err(e) = crate::robots::assert_allowed_walk(&landed, &[]).await {
                    return Err(anyhow::anyhow!("robots disallowed: {e}"));
                }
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
                        // Click the element first so SPA click/hashchange listeners
                        // fire (a #fragment anchor's routing is driven by the click
                        // event, not by navigating to the href). Then, for http(s)
                        // anchors, also goto the href so the chain continues on the
                        // target when the site relies on native navigation. JS
                        // navigations the click handler starts are drained next.
                        let nav = page.evaluate_with_timeout(&format!(
                            "(() => {{ const el = document.querySelector({sel}); if (!el) return ''; el.click(); if (el.tagName === 'A' && el.href) {{ const attr = el.getAttribute('href') || ''; if (el.href.startsWith('javascript:') || attr.startsWith('#')) return ''; return el.href; }} return ''; }})()",
                            sel = js_str(selector),
                        ), eval_budget(deadline));
                        let mut navigated = false;
                        if let Some(url) = nav.as_str().filter(|s| is_http_or_https(s)) {
                            if crate::rate::check_domain(url).is_ok()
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
                            page.evaluate_with_timeout(&format!(
                                "(() => {{ const el = document.querySelector({sel}); if (!el) return false; el.focus(); const setter = Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype,'value')?.set || Object.getOwnPropertyDescriptor(window.HTMLTextAreaElement.prototype,'value')?.set; if (setter) setter.call(el, {text}); else el.value = {text}; el.dispatchEvent(new Event('input',{{bubbles:true}})); el.dispatchEvent(new Event('change',{{bubbles:true}})); return true; }})()",
                                sel = js_str(sel),
                                text = js_str(text),
                            ), eval_budget(deadline));
                        }
                    }
                    ScrapeAction::PressKey { key } => {
                        let (code, key_code) = key_code_for(key);
                        // Synthetic KeyboardEvents don't trigger native form
                        // implicit submission, and JS-initiated navigation inside
                        // evaluate is unreliable. So: dispatch the key events,
                        // and when Enter lands in a GET form, have the script
                        // RETURN the form's action URL (controls serialized) and
                        // navigate with page.goto() — the browser's real nav path.
                        // Serialization matches real form submission: skip disabled
                        // controls, checkbox/radio only when checked, <select
                        // multiple> appends every selected option's value.
                        let submit = if key.eq_ignore_ascii_case("enter") { "true" } else { "false" };
                        let nav = page.evaluate_with_timeout(&format!(
                            "(() => {{ const el = document.activeElement; if (!el) return ''; const opts = {{ key: {key}, code: {code}, keyCode: {key_code}, which: {key_code}, bubbles: true }}; el.dispatchEvent(new KeyboardEvent('keydown', opts)); el.dispatchEvent(new KeyboardEvent('keypress', opts)); el.dispatchEvent(new KeyboardEvent('keyup', opts)); if ({submit}) {{ const form = el.form; if (form && !(form.method && form.method.toLowerCase() === 'post')) {{ try {{ const u = new URL(form.action || window.location.href, window.location.href); for (const c of form.elements) {{ if (!c.name || c.disabled) continue; const t = c.type; if (t === 'submit' || t === 'button' || t === 'image' || t === 'file' || t === 'reset') continue; if (t === 'checkbox' || t === 'radio') {{ if (c.checked) u.searchParams.append(c.name, c.value || 'on'); continue; }} if (t === 'select-multiple') {{ for (const o of c.selectedOptions) u.searchParams.append(c.name, o.value); continue; }} u.searchParams.append(c.name, c.value !== undefined ? c.value : ''); }} return u.toString(); }} catch (e) {{ return ''; }} }} }} return ''; }})()",
                            key = js_str(key),
                            code = js_str(&code),
                            key_code = key_code,
                            submit = submit,
                        ), eval_budget(deadline));
                        let mut navigated = false;
                        if let Some(url) = nav.as_str().filter(|s| is_http_or_https(s)) {
                            if crate::rate::check_domain(url).is_ok()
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
            if !final_url.is_empty() {
                if let Err(e) = crate::robots::assert_allowed_walk(&final_url, &[]).await {
                    return Err(anyhow::anyhow!("robots disallowed: {e}"));
                }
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

            // Free the V8 page/browser before the CPU-bound Blitz layout/paint
            // (do_screenshot drops them first for the same reason) so peak memory
            // stays bounded on large pages. full_page: an explicit Screenshot
            // action's fullPage wins; otherwise the request-level screenshot_full_page
            // (default true, matches Firecrawl) applies for formats-only requests.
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
            // Pre-fetch images/stylesheets while the page's cookie'd HTTP
            // client is still alive (dropped right below, before paint).
            #[cfg(feature = "screenshot")]
            let resources = crate::screenshot::prefetch_render_resources(&page, &final_url, &full_html, 1280.0).await;
            drop(page);
            drop(browser);

            #[cfg(feature = "screenshot")]
            let screenshot_png = if wants_screenshot {
                if deadline_expired(deadline) {
                    return Err(ScrapeTimeout(deadline.map(|(_, ms)| ms).unwrap_or(0)).into());
                }
                // A render failure must not abort the scrape — the markdown/html
                // are already extracted; just omit the screenshot (like the old
                // capture_screenshot, which warned and returned None).
                // Renderer is diting — the product default everywhere; the
                // firecrawl surface has no engine knob and shouldn't smuggle
                // the reference pipeline into production renders.
                match crate::screenshot::render_html_to_png_diting(
                    &full_html,
                    &final_url,
                    1280,
                    800,
                    1.0,
                    full_page,
                    None,
                    false,
                    &[],
                    Some(&resources),
                ) {
                    Ok(rendered) => Some(rendered.png),
                    Err(e) => {
                        tracing::warn!("firecrawl screenshot render failed: {}", e);
                        None
                    }
                }
            } else {
                None
            };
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
    })
    .await;

    match outcome {
        Ok(Ok(outcome)) => {
            // Only strip+convert when markdown was requested — strip_non_content
            // allocates a lowercased copy + same-capacity output, wasted on a
            // screenshot-only or html-only request.
            let base = url::Url::parse(&outcome.url).ok();
            let (markdown, references) = if wants_markdown {
                let stripped = crate::render::strip_non_content(&outcome.html);
                let raw_md = if req.only_main_content {
                    crate::html_md::parse_main_html_filtered(
                        &stripped,
                        base.as_ref(),
                        &req.exclude_tags,
                        false,
                    )
                } else {
                    crate::html_md::parse_html_filtered(
                        &stripped,
                        base.as_ref(),
                        &req.exclude_tags,
                        false,
                    )
                };
                if wants_citations {
                    let cited = diting_html2md::fold_reference_links(&raw_md);
                    let refs: Vec<crate::html_md::FetchReference> =
                        cited.references.into_iter().map(Into::into).collect();
                    (Some(cited.markdown), (!refs.is_empty()).then_some(refs))
                } else {
                    (Some(raw_md), None)
                }
            } else {
                (None, None)
            };
            let links = if wants_links {
                Some(crate::html_md::extract_links(&outcome.html, base.as_ref()))
            } else {
                None
            };
            let html = if wants_html { Some(outcome.html) } else { None };
            let description = html.as_deref().and_then(extract_description);
            let screenshot = outcome.screenshot_png.map(|png| {
                use base64::{engine::general_purpose::STANDARD, Engine as _};
                format!("data:image/png;base64,{}", STANDARD.encode(&png))
            });

            let data = ScrapeData {
                markdown,
                html,
                links,
                references,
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
                    data,
                }),
            )
        }
        Ok(Err(e)) => scrape_failure(&req.url, failure_code(&e), e.to_string()),
        Err(e) => scrape_failure(&req.url, 500, e.to_string()),
    }
}
/// Encode a Rust string as a JSON string literal (also a valid JS string literal).
fn js_str(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into())
}

/// Map a key name to its DOM `code` and numeric `keyCode`.
fn key_code_for(key: &str) -> (String, u32) {
    match key.to_ascii_lowercase().as_str() {
        "enter" => ("Enter".into(), 13),
        "escape" | "esc" => ("Escape".into(), 27),
        "backspace" => ("Backspace".into(), 8),
        "tab" => ("Tab".into(), 9),
        "arrowup" => ("ArrowUp".into(), 38),
        "arrowdown" => ("ArrowDown".into(), 40),
        "arrowleft" => ("ArrowLeft".into(), 37),
        "arrowright" => ("ArrowRight".into(), 39),
        "space" => ("Space".into(), 32),
        "delete" => ("Delete".into(), 46),
        other => (other.to_string(), 0),
    }
}

/// Extract `<meta name="description" content="...">` from raw HTML.
/// Scopes `content=` strictly to the enclosing `<meta ...>` tag and slices the
/// original (non-lowered) HTML so casing and multibyte UTF-8 text stay intact.
fn extract_description(html: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut cursor = 0usize;
    while cursor < bytes.len() {
        let Some(rel) = lower[cursor..].find("<meta") else {
            break;
        };
        let tag_start = cursor + rel;
        let after_name = tag_start + 5;
        if after_name >= bytes.len() || !bytes[after_name].is_ascii_whitespace() {
            cursor = after_name;
            continue;
        }
        // Find closing `>` respecting quoted attribute values.
        let mut i = after_name;
        let mut quote: Option<u8> = None;
        while i < bytes.len() {
            let b = bytes[i];
            if let Some(q) = quote {
                if b == q {
                    quote = None;
                }
            } else if b == b'"' || b == b'\'' {
                quote = Some(b);
            } else if b == b'>' {
                break;
            }
            i += 1;
        }
        let tag_end = i;
        cursor = (tag_end + 1).min(bytes.len());
        let tag_lower = &lower[tag_start..tag_end];
        let tag_orig = &html[tag_start..tag_end];
        let is_desc = tag_lower.contains(r#"name="description""#)
            || tag_lower.contains(r#"name='description'"#);
        if !is_desc {
            continue;
        }
        // Find `content=` on an attribute boundary (preceded by ASCII whitespace).
        let mut search_from = 5usize;
        while let Some(pos) = tag_lower[search_from..].find("content=") {
            let abs = search_from + pos;
            if abs > 0 && tag_lower.as_bytes()[abs - 1].is_ascii_whitespace() {
                let after = &tag_orig[abs + 8..];
                let desc = match after.chars().next() {
                    Some(q @ ('"' | '\'')) => after.strip_prefix(q)?.split(q).next()?,
                    _ => after.split_whitespace().next()?,
                };
                let desc = desc.trim();
                if !desc.is_empty() {
                    return Some(desc.to_string());
                }
            }
            search_from = abs + 8;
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
            std::env::set_var("DITING_EPHEMERAL", "1");
            Self { _lock: lock, saved }
        }
    }

    impl Drop for Ephemeral {
        fn drop(&mut self) {
            match &self.saved {
                Some(v) => std::env::set_var("DITING_EPHEMERAL", v),
                None => std::env::remove_var("DITING_EPHEMERAL"),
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
        let (status, Json(resp)) =
            scrape_with_fetch(&req, false, true, false, false, scrape_deadline(&req)).await;
        assert_eq!(status, StatusCode::OK);
        assert!(!resp.success, "{resp:?}");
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
            scrape_deadline(&req),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(!resp.success, "{resp:?}");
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
}
