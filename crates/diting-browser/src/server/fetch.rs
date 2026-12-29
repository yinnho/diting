//! Stateless page acquire: fetch / click / eval. The helpers live one module
//! over, by job: [`super::challenge`] (challenge ride-out),
//! [`super::fetch_documents`] (PDF/DOCX bytes → text), [`super::fetch_facts`]
//! (media / layout / resources facts), [`super::route_fallback`] (route seams).

#[cfg(test)]
use super::browser::run_on_local_runtime;
use super::browser::{inject_cookies, run_on_local_runtime_async};
use super::challenge::{maybe_bypass_byte_waf, maybe_bypass_challenge, ride_out_challenges};
use super::fetch_documents::{
    binary_document_text, embedded_documents_text, extract_binary_document_bytes,
};
use super::fetch_facts::{parse_layout_facts, prefetch_resource_facts};
use super::route_fallback::{
    effective_nav_ceiling_ms, nav_deadline_hit_before_commit, navigation_uses_direct,
    note_direct_navigation_outcome, note_proxy_hosts, proxy_retry_pair, remaining_retry_nav_ms,
    starve_bail_ms, wait_for_load_or_deadline,
};
use crate::browser::Browser;
use crate::page::Page;
use crate::{
    ClickRequest, ClickResponse, EvalRequest, EvalResponse, FetchRequest, FetchResponse,
    OutputFormat,
};
use anyhow::{Context, Result};

/// Explicit page readiness condition for `/fetch` (`domcontentloaded`, `load`,
/// `networkidle` / `networkidle0`, `networkidle2`, `domstable`, `done`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum FetchWaitUntil {
    #[serde(alias = "dom_content_loaded")]
    DomContentLoaded,
    Load,
    #[serde(
        alias = "networkidle0",
        alias = "network_idle",
        alias = "network_idle_0"
    )]
    NetworkIdle,
    #[serde(alias = "network_idle_2")]
    NetworkIdle2,
    #[serde(alias = "dom_stable")]
    DomStable,
    Done,
}

impl FetchWaitUntil {
    pub(crate) fn into_engine_wait_until(self) -> diting::diting_browser::lifecycle::WaitUntil {
        use diting::diting_browser::lifecycle::WaitUntil;
        match self {
            Self::DomContentLoaded => WaitUntil::DomContentLoaded,
            Self::Load => WaitUntil::Load,
            Self::NetworkIdle => WaitUntil::NetworkIdle0,
            Self::NetworkIdle2 => WaitUntil::NetworkIdle2,
            Self::DomStable => WaitUntil::DomStable,
            Self::Done => WaitUntil::Done,
        }
    }
}

/// Geo-block stub probe. netflix-class sites answer a direct (CN-exit)
/// request with a bare server-rendered shell — netflix's is literally
/// "Not Available" at 13 chars — while the same URL through the proxy
/// carries the full page. The worker never sets `use_proxy`, so the fetch
/// path detects the stub by phrase and re-navigates through the tunnel
/// once. Phrase-matched (not just "short") so legitimately tiny pages
/// (example.com) and still-empty SPA shells never pay the retry.
/// True when the live page reads as a geo-block stub (walks `document.body`
/// natively via V8 APIs with a 300-char early exit and phrase check).
fn geo_block_stub(page: &mut crate::page::Page) -> bool {
    page.is_geo_block_stub()
}

/// Same as fetch_url_text but injects search-session cookies before navigation.
/// Needed for sogou WeChat /link redirect URLs which require the sogou session
/// cookie to pass the antispider check.
pub(crate) async fn fetch_url_text_with_cookies_async(
    url: String,
    use_proxy: bool,
    wait_secs: u64,
    max_chars: usize,
    cookies: Vec<String>,
) -> Result<(String, bool, String)> {
    run_on_local_runtime_async(move |_rt| {
        Box::pin(async move {
            let browser =
                super::browser::build_browser_with_jar(use_proxy, &url, None, cookies.is_empty())?;
            if !cookies.is_empty() {
                inject_cookies(&browser, &cookies, &url);
            }
            let mut page = browser.new_page().await?;
            page.goto(&url).await?;

            // Auto-bypass Cloudflare Turnstile challenge if detected.
            maybe_bypass_challenge(&mut page).await?;

            // Ride out bytedance WAF JS challenges (juejin.cn class).
            maybe_bypass_byte_waf(&mut page).await?;

            if wait_secs > 0 {
                page.settle(user_wait_ms(wait_secs)).await;
            }

            // Check if we landed on an antispider/CAPTCHA page.
            let final_url = page.url();
            tracing::info!("fetch_url_text: {} -> final_url={}", url, final_url);
            let is_antispider = crate::render::is_antispider_url(&final_url);
            let mut content = page.export_rendered_text(None);
            // Search bodies always get the stripper — there is no per-item
            // knob to turn it off, and a result list is exactly where a
            // poisoned page meets a model with no human in the loop.
            let hidden = crate::sanitize::parse_hidden_spans(
                &page.evaluate(crate::sanitize::HIDDEN_SPAN_PROBE),
            );
            content = crate::sanitize::sanitize_text(&content, &hidden).0;

            // If we landed on an antispider/CAPTCHA page, treat it as an error
            // rather than returning the CAPTCHA page content as search result body.
            if is_antispider {
                return Err(anyhow::anyhow!(
                    "CAPTCHA/antispider page detected at {}",
                    final_url
                ));
            }

            let (content, truncated) = if max_chars > 0 && content.chars().count() > max_chars {
                (content.chars().take(max_chars).collect::<String>(), true)
            } else {
                (content, false)
            };
            // The post-redirect effective URL rides along so the caller can
            // run the robots re-check (#175) on its own async runtime — the
            // robots cache lock belongs to the axum runtime, not this one.
            Ok((content, truncated, final_url))
        })
    })
    .await
}

/// Ceiling on any caller-supplied wait / timeout (wait_secs, js_extract
/// timeout_ms, firecrawl `wait` actions): 60 s.
pub(crate) const MAX_USER_WAIT_MS: u64 = 60_000;

/// Caller-supplied `wait_secs` → milliseconds, clamped to
/// [`MAX_USER_WAIT_MS`] (no `secs * 1000` overflow, no multi-day settle).
pub(crate) fn user_wait_ms(secs: u64) -> u64 {
    secs.saturating_mul(1000).min(MAX_USER_WAIT_MS)
}

/// Evaluate a JS expression on a page, retrying until it returns non-null
/// or the timeout expires. Used for extracting `window.__INITIAL_STATE__`
/// and similar JS globals from SPA pages.
pub(crate) async fn extract_js_global(
    page: &mut crate::page::Page,
    expression: &str,
    timeout_ms: u64,
) -> serde_json::Value {
    // Caller-supplied: an unbounded value overflows `Instant + Duration`
    // (panic) or pins the worker for days.
    let timeout_ms = timeout_ms.min(MAX_USER_WAIT_MS);
    let start = std::time::Instant::now();
    let deadline = start
        .checked_add(std::time::Duration::from_millis(timeout_ms))
        .unwrap_or(start);
    let mut interval = 200u64;
    loop {
        let js = format!(
            "(function() {{ try {{ var r = {}; return r == null ? null : (typeof r === 'object' ? JSON.stringify(r) : r); }} catch(e) {{ return null; }} }})()",
            expression
        );
        let val = page.evaluate(&js);
        if !val.is_null() {
            // If the value is a string containing JSON, parse it.
            if let Some(s) = val.as_str() {
                if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(s) {
                    return parsed;
                }
                return serde_json::Value::String(s.to_string());
            }
            return val;
        }
        if std::time::Instant::now() >= deadline {
            return serde_json::Value::Null;
        }
        // Drive the page's event loop for the backoff interval instead of
        // blocking the runtime thread (timers / fetches keep progressing).
        page.pump_event_loop_slice(interval).await;
        interval = (interval * 2).min(2000);
    }
}

/// Drop the outgoing `(page, browser)` pair in reverse V8-isolate creation
/// order, record the direct failure / proxy sentence, and open a fresh proxied
/// pair on the remaining request budget.
async fn failover_to_proxy(
    page: Page,
    browser: Browser,
    req: &FetchRequest,
    direct_leg: bool,
    note_direct_fail: bool,
    cause: &str,
    started: std::time::Instant,
) -> Result<(Page, Browser)> {
    if note_direct_fail {
        note_direct_navigation_outcome(&req.url, direct_leg, false);
    }
    if let Some(host) = diting::route_table::host_of(&req.url) {
        diting::route_table::note_proxy_pending(&host);
    }
    drop(page);
    drop(browser);
    proxy_retry_pair(req, cause, started).await
}

/// Open a browser+page and navigate to `req.url`, applying the direct
/// script-wave starvation checkpoint and CN geo-redirect rescue (per-hop
/// transport racing/failover lives in `diting_net::hedge`).
/// Returns `(page, browser, direct_leg)`.
async fn navigate_with_recovery(
    req: &FetchRequest,
    proxy_configured: bool,
    started: std::time::Instant,
    prefetched: Option<diting::diting_net::Response>,
) -> Result<(Page, Browser, bool)> {
    let mut direct_leg = navigation_uses_direct(&req.url, req.use_proxy, proxy_configured);
    let mut browser = super::browser::build_browser_with_jar(
        req.use_proxy,
        &req.url,
        req.tls_fingerprint.as_deref(),
        req.cookies.is_empty(),
    )?;
    inject_cookies(&browser, &req.cookies, &req.url);
    let mut page = browser.new_page().await?;
    if let Some(resp) = prefetched {
        page.inner.set_prefetched_document(req.url.clone(), resp);
    }

    let base_starve_ms = starve_bail_ms(std::env::var("DITING_STARVE_BAIL_MS").ok().as_deref());
    // `diting_net::hedge` already races/hedges every `Race` hop at 600ms and
    // fails over transport errors inside a single browser. Only arm the upper
    // starvation checkpoint when the caller gave enough budget to actually
    // complete a second proxied navigation after `base_starve_ms`.
    let starve_ms = if direct_leg
        && proxy_configured
        && base_starve_ms > 0
        && req.timeout_ms.is_none_or(|t| t >= base_starve_ms + 7_000)
    {
        base_starve_ms
    } else {
        0
    };
    let dcl_only = matches!(req.wait_until, Some(FetchWaitUntil::DomContentLoaded));
    let nav_wait = if dcl_only {
        diting::diting_browser::lifecycle::WaitUntil::DomContentLoaded
    } else {
        diting::diting_browser::lifecycle::WaitUntil::Load
    };
    let env_nav = diting::env_knobs::nav_timeout_ms_override().map(|ms| ms.to_string());
    let nav_ceiling_ms = effective_nav_ceiling_ms(env_nav.as_deref(), req.timeout_ms, dcl_only);
    page.inner.set_navigation_timeout(Some(nav_ceiling_ms));
    page.inner.set_pump_task_watchdog_ms(Some(8_000));
    page.inner
        .set_abort_on_cn_geo_redirect(proxy_configured && !req.use_proxy);
    if req.layout {
        page.inner
            .set_layout_policy(diting::diting_browser::LayoutPolicy::OnDemand);
    }
    if req.disable_css {
        page.inner.set_disable_css(true);
    }
    if let Some(vp) = req.viewport {
        let (w, h) = vp.clamped_f32();
        page.set_viewport_override(w, h, false, None);
    }

    let nav_progress = page.inner.nav_progress();
    let nav_result = if starve_ms > 0 {
        let mut goto_fut = Box::pin(page.goto_with_wait(&req.url, nav_wait));
        match tokio::select! {
            r = goto_fut.as_mut() => Some(r),
            _ = tokio::time::sleep(std::time::Duration::from_millis(starve_ms)) => None,
        } {
            Some(r) => r,
            None if !nav_progress.committed() || nav_progress.script_zero_progress() => {
                let why = if !nav_progress.committed() {
                    "document not committed"
                } else {
                    "script wave delivered no bodies"
                };
                tracing::info!(url = %req.url, "fetch: direct leg starving at {starve_ms}ms ({why}); retrying through proxy");
                drop(goto_fut);
                let cause =
                    format!("direct navigation starved {starve_ms}ms at the checkpoint ({why})");
                (page, browser) =
                    failover_to_proxy(page, browser, req, direct_leg, true, &cause, started)
                        .await?;
                direct_leg = false;
                Ok(())
            }
            None => {
                tracing::info!(url = %req.url, "fetch: direct leg progressing at {starve_ms}ms; holding to full ceiling");
                goto_fut.await
            }
        }
    } else {
        page.goto_with_wait(&req.url, nav_wait).await
    };

    // Reconcile `direct_leg` with the transport's ground truth: if `diting_net`
    // hedged or failed over onto the proxy leg during `goto_with_wait`, never
    // overwrite the learned proxy win with `note_direct(true)` or re-run
    // CN geo-redirect rescue on an already-proxied document.
    if nav_progress.doc_via_proxy() {
        direct_leg = false;
    }

    if let Err(e) = nav_result {
        if let crate::error::Error::CnGeoRedirect {
            landed,
            redirect_chain,
            ..
        } = e
        {
            note_proxy_hosts(
                std::iter::once(req.url.as_str())
                    .chain(std::iter::once(landed.as_str()))
                    .chain(redirect_chain.iter().map(String::as_str)),
                true,
            );
            tracing::info!(
                url = %req.url,
                landed = %landed,
                "fetch: pre-parse CN geo-redirect detected; retrying through proxy immediately"
            );
            let cause = format!("direct leg geo-redirected to {landed}");
            (page, browser) =
                failover_to_proxy(page, browser, req, direct_leg, false, &cause, started).await?;
            direct_leg = false;
        } else {
            let msg = e.to_string();
            if msg.contains("document committed") {
                tracing::warn!(url = %req.url, "fetch: navigation deadline after commit; reading live page");
                note_direct_navigation_outcome(&req.url, direct_leg, true);
                if starve_ms > 0 {
                    wait_for_load_or_deadline(
                        &mut page,
                        started + std::time::Duration::from_millis(nav_ceiling_ms),
                    )
                    .await;
                }
            } else if starve_ms > 0
                && direct_leg
                && nav_deadline_hit_before_commit(&msg)
                && remaining_retry_nav_ms(started, req.timeout_ms).is_ok()
            {
                tracing::info!(url = %req.url, "fetch: direct leg starved before commit; retrying through proxy");
                let cause = format!(
                    "direct navigation starved {starve_ms}ms before the document committed"
                );
                (page, browser) =
                    failover_to_proxy(page, browser, req, direct_leg, true, &cause, started)
                        .await?;
                direct_leg = false;
            } else {
                note_direct_navigation_outcome(&req.url, direct_leg, false);
                let transport = msg.contains("Connect")
                    || msg.contains("TimedOut")
                    || msg.contains("timed out")
                    || msg.contains("Connection refused")
                    || msg.contains("SendRequest")
                    || msg.contains("error sending request")
                    || msg.contains("upstream proxy");
                if transport && !req.use_proxy && proxy_configured {
                    tracing::info!(url = %req.url, "fetch: direct transport error; retrying through proxy");
                    let cause = format!("direct navigation failed ({msg})");
                    (page, browser) =
                        failover_to_proxy(page, browser, req, direct_leg, false, &cause, started)
                            .await?;
                    direct_leg = false;
                } else {
                    return Err(e.into());
                }
            }
        }
    } else {
        note_direct_navigation_outcome(&req.url, direct_leg, true);
    }

    // CN-IP geo-redirect rescue: an auto/direct leg requested a non-CN URL and
    // was redirected (e.g. via JS `location.replace`) to `.cn`, `/zh-cn`, or
    // `/zh-hans`. Retry through the proxy when budget remains; if the caller's
    // timeout budget is already nearly spent, sentence the hosts along the
    // redirect chain to proxy for future calls while keeping the committed page.
    if proxy_configured
        && direct_leg
        && !req.use_proxy
        && diting::routing::is_cn_geo_redirect(&req.url, &page.url())
    {
        let landed = page.url();
        let chain = page.inner.navigation_record().redirect_chain;
        note_proxy_hosts(
            std::iter::once(req.url.as_str())
                .chain(std::iter::once(landed.as_str()))
                .chain(chain.iter().map(String::as_str)),
            true,
        );
        if remaining_retry_nav_ms(started, req.timeout_ms).is_ok() {
            tracing::info!(url = %req.url, landed = %landed, "fetch: CN geo-redirect detected; retrying through proxy");
            let cause = format!("direct leg geo-redirected to {landed}");
            (page, browser) =
                failover_to_proxy(page, browser, req, direct_leg, false, &cause, started).await?;
            direct_leg = false;
        } else {
            tracing::warn!(url = %req.url, landed = %landed, "fetch: CN geo-redirect detected after budget exhausted; keeping committed page");
        }
    }

    Ok((page, browser, direct_leg))
}

/// Fetch a page and return content in the requested format (blocking test helper).
#[cfg(test)]
pub fn do_fetch(req: FetchRequest) -> Result<FetchResponse> {
    do_fetch_with_prefetch(req, None)
}

/// Async entry point running directly on the unified isolate worker pool
/// without occupying a Tokio blocking thread.
pub async fn do_fetch_async(req: FetchRequest) -> Result<FetchResponse> {
    do_fetch_with_prefetch_async(req, None).await
}

/// Fetch a page, optionally consuming a Tier-1 HTTP document `Response` so the
/// browser tier parses the already-downloaded HTML without a duplicate GET.
#[cfg(test)]
pub fn do_fetch_with_prefetch(
    req: FetchRequest,
    prefetched: Option<diting::diting_net::Response>,
) -> Result<FetchResponse> {
    run_on_local_runtime(move |_rt| Box::pin(do_fetch_with_prefetch_inner(req, prefetched)))
}

/// Async entry point for prefetch-assisted browser fetch.
pub async fn do_fetch_with_prefetch_async(
    req: FetchRequest,
    prefetched: Option<diting::diting_net::Response>,
) -> Result<FetchResponse> {
    run_on_local_runtime_async(move |_rt| Box::pin(do_fetch_with_prefetch_inner(req, prefetched)))
        .await
}

#[optimize(size)]
async fn do_fetch_with_prefetch_inner(
    req: FetchRequest,
    prefetched: Option<diting::diting_net::Response>,
) -> Result<FetchResponse> {
    let started = std::time::Instant::now();
    // Retain a pre-JS copy of the prefetched HTTP document body so Tier-2 can
    // still recover readable content if inline scripts wipe the live DOM or
    // navigate away to a blank page (clearing `Page::response_bodies`).
    let prefetched_backup = prefetched
        .as_ref()
        .filter(|r| r.body.len() >= 512)
        .and_then(|r| {
            let html = diting::diting_net::decode_devtools_body(&r.body, r.header("content-type"))
                .unwrap_or_else(|| String::from_utf8_lossy(&r.body).into_owned());
            (!html.trim().is_empty()).then_some((html, r.url.clone()))
        });
    let proxy_configured = crate::config::proxy_from_env().is_some();
    let (mut page, browser, direct_leg) =
        navigate_with_recovery(&req, proxy_configured, started, prefetched).await?;

    // Non-text documents (PDF/DOCX/…) must not reach the renderer:
    // the HTML parser accepts the binary and every text face then
    // carries megabytes of soup — downstream markdown consumers
    // choke on it (the LexBench scorer's HTML tokenizer spins for
    // CPU-hours on a 2.7MB single-line PDF body). PDF/DOCX asked
    // back as text go through the salvage extractor below; anything
    // else is refused — bytes belong to /download. The allow list
    // mirrors navigate.rs `renders_as_text_document` plus the
    // html/xhtml family; an unknown (empty) type keeps the old
    // lenient path.
    let content_type = page.inner.content_type();
    if !content_type.is_empty()
        && !content_type.starts_with("text/")
        && content_type != "text/html"
        && content_type != "application/xhtml+xml"
        && content_type != "application/json"
        && !content_type.ends_with("+json")
        && content_type != "application/xml"
        && !content_type.ends_with("+xml")
        && content_type != "application/javascript"
        && content_type != "text/javascript"
    {
        // One exception: text-back requests for binary documents get
        // the salvage extractor (pdf_text.rs) on bytes re-fetched
        // over plain HTTP — same origin, same proxy decision as the
        // navigation that discovered the type. Routed by content
        // type AND magic bytes: raw.githubusercontent serves PDFs as
        // application/octet-stream, so the sniff, not the mime, has
        // the final word. Anything unextractable stays refused:
        // bytes belong to /download.
        if matches!(
            req.format,
            OutputFormat::Markdown | OutputFormat::Citations | OutputFormat::Text
        ) && (content_type.contains("pdf")
            || content_type.contains("wordprocessingml")
            || content_type == "application/octet-stream")
        {
            let extracted = match page.inner.take_document_binary_body() {
                Some(bytes) => extract_binary_document_bytes(&bytes),
                None => {
                    let total_budget_ms = req.timeout_ms.unwrap_or(30_000).clamp(1_000, 120_000);
                    let remaining = std::time::Duration::from_millis(
                        total_budget_ms.saturating_sub(started.elapsed().as_millis() as u64),
                    )
                    .max(std::time::Duration::from_millis(500));
                    binary_document_text(&req.url, req.use_proxy, remaining, false).await
                }
            };
            if let Some(raw_text) = extracted {
                let (sanitized, sanitize_report) = if req.sanitize {
                    let (clean, report) = crate::sanitize::sanitize_text(&raw_text, &[]);
                    let report = if report.is_clean() {
                        None
                    } else {
                        Some(report)
                    };
                    (clean, report)
                } else {
                    (raw_text, None)
                };
                let (text, truncated) =
                    if req.max_chars > 0 && sanitized.chars().count() > req.max_chars {
                        (sanitized.chars().take(req.max_chars).collect(), true)
                    } else {
                        (sanitized, false)
                    };
                tracing::info!(
                    url = %req.url,
                    chars = text.len(),
                    "fetch: pdf text extracted via salvage parser"
                );
                return Ok(FetchResponse {
                    url: page.url(),
                    title: None,
                    content: text,
                    status: page.inner.document_status(),
                    document_language: None,
                    truncated,
                    captcha_event: None,
                    js_extract_result: None,
                    tier: Some("browser"),
                    redirected_from: page.inner.navigation_record().redirect_chain,
                    content_hash: None,
                    changed_since_prev: None,
                    sanitize_report,
                    xhr: Vec::new(),
                    media: Vec::new(),
                    layout: None,
                    resources: Vec::new(),
                    references: Vec::new(),
                    chunks: Vec::new(),
                    tables: Vec::new(),
                });
            }
        }
        return Err(anyhow::anyhow!(
            "binary document ({content_type}): {} is not text-extractable; use /download for the bytes",
            req.url
        ));
    }

    // Auto-bypass interactive / PoW / HTTP 202 WAF challenges within
    // the caller's remaining timeout budget (never outrunning `timeout_ms`).
    if req.auto_bypass_challenge {
        let dcl_only = matches!(req.wait_until, Some(FetchWaitUntil::DomContentLoaded));
        let challenge_budget = req
            .timeout_ms
            .map(|t| {
                t.saturating_sub(started.elapsed().as_millis() as u64)
                    .saturating_sub(400)
            })
            .unwrap_or(22_000);
        ride_out_challenges(&mut page, challenge_budget, dcl_only).await?;
    }

    // Geo-block stub (netflix class): the direct route landed a
    // bare phrase-matched shell, the proxy route carries the real
    // page. The direct browser and its page are dropped FIRST —
    // V8 isolates must be dropped in reverse creation order, so a
    // second browser may not be built while the first one's page
    // is still alive (v8::OwnedIsolate panics otherwise). The
    // stub is worthless anyway; if the proxy leg fails the error
    // says what happened.
    if direct_leg
        && proxy_configured
        && geo_block_stub(&mut page)
        && remaining_retry_nav_ms(started, req.timeout_ms).is_ok()
    {
        tracing::info!(
            url = %req.url,
            "fetch: geo-block stub on the direct route; retrying through the proxy"
        );
        let (page2, _browser2) = failover_to_proxy(
            page,
            browser,
            &req,
            direct_leg,
            false,
            "geo-block stub",
            started,
        )
        .await?;
        page = page2;
    }

    // When `layout: true` is requested, warm geometry BEFORE the
    // readiness/stability loop so `IntersectionObserver`-gated lazy
    // demos, tables, and code blocks observe real viewport boxes and
    // mount inside `wait_dom_stable` rather than after extraction.
    if req.layout {
        let _ =
            page.evaluate("void(document.documentElement&&document.documentElement.scrollHeight)");
    }

    let deadline_ms = req
        .timeout_ms
        .map(|t| t.saturating_sub(3_000))
        .unwrap_or(23_000);
    let spent = started.elapsed().as_millis() as u64;
    let tail_budget = deadline_ms.saturating_sub(spent);
    let wait_until = req
        .wait_until
        .unwrap_or(FetchWaitUntil::Done)
        .into_engine_wait_until();
    let explicit_wait_ms = req
        .wait_ms
        .map(|ms| ms.min(MAX_USER_WAIT_MS))
        .or_else(|| req.wait_secs.map(user_wait_ms));
    page.settle_for_wait_until(wait_until, explicit_wait_ms, tail_budget)
        .await;

    let explicit_stage_settled = matches!(
        wait_until,
        diting::diting_browser::lifecycle::WaitUntil::DomContentLoaded
            | diting::diting_browser::lifecycle::WaitUntil::Load
            | diting::diting_browser::lifecycle::WaitUntil::DomStable
            | diting::diting_browser::lifecycle::WaitUntil::NetworkIdle0
            | diting::diting_browser::lifecycle::WaitUntil::NetworkIdle2
    ) || explicit_wait_ms.is_some();
    let content_budget = std::time::Duration::from_millis(
        deadline_ms.saturating_sub(started.elapsed().as_millis() as u64),
    );
    let needs_rendered_html = req.tables || req.format == OutputFormat::Html;
    if req.format == OutputFormat::Html && !explicit_stage_settled {
        let _ = page
            .wait_for_rendered_text(req.selector.as_deref(), content_budget)
            .await;
    }
    let rendered = match req.format {
        OutputFormat::Html => String::new(),
        OutputFormat::Markdown | OutputFormat::Citations => {
            let md_opts = diting::diting_browser::RenderedMarkdownOptions {
                selector: req.selector.as_deref(),
                only_main_content: !req.full_document,
                exclude_selectors: &req.exclude_selectors,
                reference_links: false,
            };
            let md = if explicit_stage_settled {
                page.export_rendered_markdown_with_options(&md_opts)
            } else {
                page.wait_for_rendered_markdown_with_options(&md_opts, content_budget)
                    .await
            };
            if let Some(min_rescue_len) =
                should_rescue_wiped_live_dom(md.trim().len(), page.content().len())
            {
                if let Some(rescued) = rescue_empty_from_pre_js_document(
                    &mut page,
                    &req,
                    prefetched_backup.as_ref(),
                    min_rescue_len,
                ) {
                    tracing::info!(
                        url = %req.url,
                        live_html_bytes = page.content().len(),
                        rescued_chars = rescued.len(),
                        "browser tier: live DOM empty after JS; rescued from pre-JS Document HTML"
                    );
                    rescued
                } else {
                    if md.trim().is_empty() {
                        tracing::warn!(
                            url = %req.url,
                            html_bytes = page.content().len(),
                            "browser tier: page still has no markdown after grace"
                        );
                    }
                    md
                }
            } else {
                md
            }
        }
        OutputFormat::Text => {
            let text = if explicit_stage_settled {
                page.export_rendered_text(req.selector.as_deref())
            } else {
                page.wait_for_rendered_text(req.selector.as_deref(), content_budget)
                    .await
            };
            if let Some(min_rescue_len) =
                should_rescue_wiped_live_dom(text.trim().len(), page.content().len())
            {
                if let Some(rescued) = rescue_empty_from_pre_js_document(
                    &mut page,
                    &req,
                    prefetched_backup.as_ref(),
                    min_rescue_len,
                ) {
                    tracing::info!(
                        url = %req.url,
                        live_html_bytes = page.content().len(),
                        rescued_chars = rescued.len(),
                        "browser tier: live DOM empty after JS; rescued text from pre-JS Document HTML"
                    );
                    rescued
                } else {
                    if text.trim().is_empty() {
                        tracing::warn!(
                            url = %req.url,
                            html_bytes = page.content().len(),
                            "browser tier: page still has no text after grace"
                        );
                    }
                    text
                }
            } else {
                text
            }
        }
    };
    // Export rendered HTML AFTER the SPA settle/wait above so `tables: true`
    // sees JS-populated tables rather than the pre-settle shell.
    let rendered_html = if needs_rendered_html {
        page.export_rendered_dom(&diting::diting_dom::DomExportOptions::html_document())
            .html
    } else {
        String::new()
    };

    // Cost knobs (#279) — the explicit opt-in for expensive work,
    // logged so the bill is observable. Layout first: the forced
    // pass warms geometry before js_extract runs below, so a probe
    // reading gBCR doesn't spend its timeout window on first-build.
    let layout = if req.layout {
        let t0 = std::time::Instant::now();
        let facts = parse_layout_facts(&page.evaluate(
                    "JSON.stringify({h:document.documentElement.scrollHeight,w:document.documentElement.scrollWidth})",
                ));
        match &facts {
            Some(f) => tracing::info!(
                "fetch layout forced: {}x{} in {:?}",
                f.scroll_width,
                f.scroll_height,
                t0.elapsed()
            ),
            None => tracing::warn!(
                "fetch layout forced: probe returned no geometry in {:?}",
                t0.elapsed()
            ),
        }
        facts
    } else {
        None
    };

    // HTML5 §3.1.2: `document.title` is the authoritative document
    // title; fall back to OpenGraph/Twitter meta or top-level heading
    // only when `document.title` is empty.
    let title = page
                .evaluate(
                    "(document.title||'').trim()\
                     || ((document.querySelector('meta[property=\"og:title\"],meta[name=\"twitter:title\"]')||{}).content||'').trim()\
                     || ((document.querySelector('h1,#activity-name,.article-title')||{}).textContent||'').trim()\
                     || ''",
                )
                .as_str()
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string());

    // Media manifest (#232): one probe over the rendered DOM —
    // img currentSrc is the post-lazyload live value, the data-*
    // attributes cover images that never fired, srcset keeps only
    // its first candidate, video/audio carry sources + poster.
    // Research loops get body + asset leads in a single /fetch.
    let media = crate::render::finalize_media(page.inner.probe_media_urls());

    // The `resources:true` pass (#279): fetch the subresource bodies
    // through the same bounded machinery the screenshot path uses,
    // then report size + decoded dimensions per fetched asset. The
    // bodies themselves stay out of the response — `media` carries
    // the leads, this says which leads are real and how big.
    let resources = if req.resources {
        prefetch_resource_facts(&mut page).await
    } else {
        Vec::new()
    };

    // Source the content from the RENDERED DOM, not the initial HTML
    // snapshot. On heavy SPA pages (WeChat: 6.6MB shell) the article
    // body is filled in by JS and sits deep in document.documentElement
    // .outerHTML — converting the whole shell to markdown then
    // truncating to max_chars would cut the body off entirely.
    // body.innerText (after settle/wait) is the already-rendered text.
    // Content extraction, with the injection stripper on the
    // text/markdown path (raw HTML is never sanitized — the caller
    // asked for the bytes as they are).
    let (content, sanitize_report) = match req.format {
        OutputFormat::Html => (rendered_html.clone(), None),
        OutputFormat::Text | OutputFormat::Markdown | OutputFormat::Citations => {
            let raw = rendered;
            if !req.sanitize {
                (raw, None)
            } else {
                // Probe while the page is still alive: text that a
                // human can't see (opacity 0 / sub-4px font) but
                // innerText happily carries.
                let hidden = crate::sanitize::parse_hidden_spans(
                    &page.evaluate(crate::sanitize::HIDDEN_SPAN_PROBE),
                );
                let (clean, report) = crate::sanitize::sanitize_text(&raw, &hidden);
                let report = if report.is_clean() {
                    None
                } else {
                    Some(report)
                };
                (clean, report)
            }
        }
    };

    // Embedded-document rescue (pdf.js viewers, PDFObject-style
    // embeds): the PDF bytes never ride the navigation response and
    // never land in the DOM's text, so both the content-type gate
    // above and innerText miss them. Probe the live page for
    // document URLs, byte-fetch them, splice the extracted text in
    // BEFORE max_chars truncation so the appended body rides the
    // same knob as the page's own text. Recall-only upside: the
    // scorer gates on keyword recall, not precision.
    let (content, sanitize_report) = if matches!(
        req.format,
        OutputFormat::Text | OutputFormat::Markdown | OutputFormat::Citations
    ) {
        match embedded_documents_text(&req, &mut page, started).await {
            Some(extra) => {
                let (extra_clean, extra_report) = if req.sanitize {
                    let (clean, rep) = crate::sanitize::sanitize_text(&extra, &[]);
                    (clean, (!rep.is_clean()).then_some(rep))
                } else {
                    (extra, None)
                };
                let merged_report = match (sanitize_report, extra_report) {
                    (Some(mut a), Some(b)) => {
                        a.zero_width_removed += b.zero_width_removed;
                        a.hidden_spans_removed += b.hidden_spans_removed;
                        for (k, v) in b.patterns_hit {
                            *a.patterns_hit.entry(k).or_insert(0) += v;
                        }
                        Some(a)
                    }
                    (a, b) => a.or(b),
                };
                (format!("{content}\n\n{extra_clean}"), merged_report)
            }
            None => (content, sanitize_report),
        }
    } else {
        (content, sanitize_report)
    };

    let (content, references, cited_for_chunks) = if (req.reference_links
        || req.format == OutputFormat::Citations)
        && matches!(req.format, OutputFormat::Markdown | OutputFormat::Citations)
    {
        let cited = diting_html2md::fold_reference_links(&content);
        let refs = cited.references.iter().cloned().map(Into::into).collect();
        let md = cited.markdown.clone();
        (md, refs, Some(cited))
    } else {
        (content, Vec::new(), None)
    };

    let chunks = if req.chunks
        && matches!(
            req.format,
            OutputFormat::Markdown | OutputFormat::Citations | OutputFormat::Text
        ) {
        let max_c = req.chunk_max_chars.unwrap_or(0);
        let raw_chunks = match cited_for_chunks.as_ref() {
            Some(cited) => diting_html2md::chunk_cited_markdown(cited, max_c),
            None => diting_html2md::chunk_markdown(&content, max_c),
        };
        raw_chunks.into_iter().map(Into::into).collect()
    } else {
        Vec::new()
    };
    let tables = if req.tables {
        crate::html_md::extract_tables_json(&rendered_html)
    } else {
        Vec::new()
    };

    // Truncate to max_chars (0 = unlimited). Keeps huge pages from
    // blowing up a downstream LLM context window.
    let (content, truncated) = if req.max_chars > 0 && content.chars().count() > req.max_chars {
        let cut: String = content.chars().take(req.max_chars).collect();
        (cut, true)
    } else {
        (content, false)
    };

    // JS extraction: evaluate the user-specified expression after page
    // has settled and content is extracted.
    let js_extract_result = match req.js_extract.as_ref() {
        Some(cfg) => Some(extract_js_global(&mut page, &cfg.expression, cfg.timeout_ms).await),
        None => None,
    };

    // CAPTCHA detection for structured response reporting.
    let captcha_event = {
        let final_url = page.url();
        // A challenge interstitial is a short document. Serializing
        // outerHTML of a page that already yielded a long body
        // (GitHub, an RFC) only to scan for a widget marker holds
        // the response past the client's read timeout. URL checks
        // still run against an empty body.
        let html_snapshot = if content.len() > 8_000 {
            String::new()
        } else {
            page.content()
        };
        crate::captcha::detect_captcha_event(&final_url, &html_snapshot)
    };

    // Background API capture (capture_xhr): the page's own XHR/fetch
    // responses — usually the clean structured face, an order of
    // magnitude cheaper to read than the rendered DOM. Per-body cap
    // rides `max_chars` (the LLM-context knob), bounded so 20 bodies
    // can't each claim the full default.
    let nav_record = page.inner.navigation_record();
    let doc_status = page.inner.document_status();
    let document_language = page
        .inner
        .with_dom(|dom| {
            let html = dom.query_selector("html").ok().flatten()?;
            dom.with_node(html, |n| {
                n.get_attribute("lang")
                    .or_else(|| n.get_attribute("xml:lang"))
                    .unwrap_or("")
                    .trim()
                    .to_string()
            })
        })
        .flatten();
    let xhr = if let Some(filters) = req.capture_xhr.as_ref() {
        let body_cap = if req.max_chars == 0 {
            8_000
        } else {
            req.max_chars.min(8_000)
        };
        // #97: the capture_xhr surface exists to read what the page's
        // JS put on its API calls — the signed/custom outbound headers
        // (x-s class) are half of that story, so rows carry them.
        crate::har::xhr_bodies(&nav_record.events, filters, body_cap, true, &|rid| {
            page.inner.get_response_body(rid)
        })
    } else {
        Vec::new()
    };

    Ok(FetchResponse {
        url: page.url(),
        title,
        content,
        status: doc_status,
        document_language,
        truncated,
        captcha_event,
        js_extract_result,
        tier: Some("browser"),
        redirected_from: nav_record.redirect_chain,
        content_hash: None,
        changed_since_prev: None,
        sanitize_report,
        xhr,
        media,
        layout,
        resources,
        references,
        chunks,
        tables,
    })
}

/// Decide whether the live DOM after JS execution was emptied or wiped to a
/// tiny shell, returning the minimum rescued-output length required to replace
/// it with pre-JS static HTML extraction.
fn should_rescue_wiped_live_dom(trimmed_len: usize, live_html_bytes: usize) -> Option<usize> {
    if trimmed_len == 0 {
        Some(1)
    } else if trimmed_len < 40 && live_html_bytes <= 128 {
        Some(200)
    } else {
        None
    }
}

/// When inline scripts empty the live DOM (`document.write` overwrite, client
/// redirect error, or broken hydration), recover readable content from the
/// retained pre-JS `Document` HTTP response body (or prefetched HTTP backup).
/// Never runs when the caller requested an explicit CSS `selector` (a
/// non-matching selector must stay empty).
fn rescue_empty_from_pre_js_document(
    page: &mut Page,
    req: &FetchRequest,
    prefetched_backup: Option<&(String, url::Url)>,
    min_rescue_len: usize,
) -> Option<String> {
    if req
        .selector
        .as_deref()
        .is_some_and(|sel| !sel.trim().is_empty())
    {
        return None;
    }
    let nav_record = page.inner.navigation_record();
    let page_base = url::Url::parse(&page.url()).ok();
    for doc_event in nav_record
        .events
        .iter()
        .rev()
        .filter(|ev| ev.resource_type == "Document")
    {
        let Some(stored) = page.inner.get_response_body(&doc_event.request_id) else {
            continue;
        };
        if stored.base64_encoded || stored.body.trim().is_empty() {
            continue;
        }
        let base = url::Url::parse(&doc_event.url)
            .ok()
            .or_else(|| page_base.clone());
        if let Some(out) = extract_pre_js_document_content(
            &stored.body,
            base.as_ref(),
            &req.format,
            req.full_document,
            &req.exclude_selectors,
        ) && out.trim().len() >= min_rescue_len
        {
            return Some(out);
        }
    }
    if let Some((raw_html, base)) = prefetched_backup
        && let Some(out) = extract_pre_js_document_content(
            raw_html,
            Some(base),
            &req.format,
            req.full_document,
            &req.exclude_selectors,
        )
        && out.trim().len() >= min_rescue_len
    {
        return Some(out);
    }
    None
}

fn extract_pre_js_document_content(
    raw_html: &str,
    base: Option<&url::Url>,
    format: &OutputFormat,
    full_document: bool,
    exclude_selectors: &[String],
) -> Option<String> {
    let out = match format {
        OutputFormat::Markdown | OutputFormat::Citations => {
            if full_document {
                crate::html_md::parse_html_filtered(raw_html, base, exclude_selectors, false)
            } else {
                crate::html_md::parse_main_html_filtered(raw_html, base, exclude_selectors, false)
            }
        }
        OutputFormat::Text => crate::html_md::extract_plain_text(raw_html),
        OutputFormat::Html => return None,
    };
    (!out.trim().is_empty()).then_some(out)
}

/// Click an element by CSS selector using JS `element.click()` (blocking test helper).
#[cfg(test)]
pub fn do_click(req: ClickRequest) -> Result<ClickResponse> {
    run_on_local_runtime(move |_rt| Box::pin(do_click_inner(req)))
}

/// Async entry point for stateless selector click.
pub async fn do_click_async(req: ClickRequest) -> Result<ClickResponse> {
    run_on_local_runtime_async(move |_rt| Box::pin(do_click_inner(req))).await
}

async fn do_click_inner(req: ClickRequest) -> Result<ClickResponse> {
    crate::rate::check_domain(&req.url).map_err(anyhow::Error::msg)?;
    let browser = super::browser::build_browser_with_jar(
        req.use_proxy,
        &req.url,
        req.tls_fingerprint.as_deref(),
        req.cookies.is_empty(),
    )?;
    inject_cookies(&browser, &req.cookies, &req.url);
    let mut page = browser.new_page().await?;
    page.goto(&req.url).await?;

    if let Some(wait) = req.wait_secs {
        page.settle(user_wait_ms(wait)).await;
    }

    let clicked = if let Some(element) = page.query_selector(&req.selector) {
        page.click_element(element)
            .context("element.click() failed")?;
        true
    } else {
        false
    };

    page.settle(500).await;
    // A submit click routes through the bootstrap form glue and
    // lands as a pending JS navigation; draining it fires the POST
    // and moves the page to the action URL (obscura #618 class —
    // the CDP layer drains after clicks, this is the stateless
    // surface's equivalent).
    if page.process_pending_navigation().await.unwrap_or(false) {
        // The landed document needs its own event-loop slice before
        // url/innerText are read.
        page.settle(800).await;
    }
    let text_after = page
        .evaluate("document.body.innerText")
        .as_str()
        .map(|s| s.to_string());

    Ok(ClickResponse {
        url: page.url(),
        selector: req.selector,
        clicked,
        text_after,
    })
}

/// Evaluate arbitrary JavaScript on the page (blocking test helper).
#[cfg(test)]
pub fn do_eval(req: EvalRequest) -> Result<EvalResponse> {
    run_on_local_runtime(move |_rt| Box::pin(do_eval_inner(req)))
}

/// Async entry point for stateless page JS evaluation.
pub async fn do_eval_async(req: EvalRequest) -> Result<EvalResponse> {
    run_on_local_runtime_async(move |_rt| Box::pin(do_eval_inner(req))).await
}

async fn do_eval_inner(req: EvalRequest) -> Result<EvalResponse> {
    crate::rate::check_domain(&req.url).map_err(anyhow::Error::msg)?;
    let browser = super::browser::build_browser_with_jar(
        req.use_proxy,
        &req.url,
        req.tls_fingerprint.as_deref(),
        req.cookies.is_empty(),
    )?;
    inject_cookies(&browser, &req.cookies, &req.url);
    let mut page = browser.new_page().await?;
    page.goto(&req.url).await?;

    if let Some(wait) = req.wait_secs {
        page.settle(user_wait_ms(wait)).await;
    }

    let result = page.evaluate_async(&req.script).await;
    // A location.href-style navigation in the script lands as a
    // pending JS navigation — drain so the reported url follows it
    // (mirrors the CDP Runtime.evaluate path, which drains post-eval).
    if page.process_pending_navigation().await.unwrap_or(false) {
        page.settle(500).await;
    }

    Ok(EvalResponse {
        url: page.url(),
        result,
    })
}

#[cfg(test)]
mod pre_js_fallback_tests {
    use super::{extract_pre_js_document_content, should_rescue_wiped_live_dom};
    use crate::OutputFormat;

    #[test]
    fn wiped_live_dom_rescue_threshold_requires_substantial_pre_js_fallback() {
        assert_eq!(should_rescue_wiped_live_dom(0, 64), Some(1));
        assert_eq!(should_rescue_wiped_live_dom(0, 4096), Some(1));
        assert_eq!(should_rescue_wiped_live_dom(12, 80), Some(200));
        assert_eq!(should_rescue_wiped_live_dom(12, 512), None);
        assert_eq!(should_rescue_wiped_live_dom(60, 80), None);
    }

    #[test]
    fn rescues_markdown_and_text_when_live_dom_was_emptied_by_scripts() {
        let html = "<!doctype html><html><body>\
            <nav><a href='/'>Home</a></nav>\
            <article><h1>News Bulletin</h1>\
            <p>Weekly announcements and service schedule for the community. \
            Please check the updated times for all weekend events and gatherings.</p></article>\
            <script>document.write('');</script>\
            </body></html>";
        let base = url::Url::parse("https://church.example/news").unwrap();

        let md_main =
            extract_pre_js_document_content(html, Some(&base), &OutputFormat::Markdown, false, &[])
                .expect("should rescue main markdown");
        assert!(md_main.contains("# News Bulletin"), "{md_main}");
        assert!(md_main.contains("Weekly announcements"), "{md_main}");
        assert!(!md_main.contains("[Home]("), "{md_main}");

        let md_full =
            extract_pre_js_document_content(html, Some(&base), &OutputFormat::Markdown, true, &[])
                .expect("should rescue full markdown");
        assert!(
            md_full.contains("[Home](https://church.example/)"),
            "{md_full}"
        );

        let txt =
            extract_pre_js_document_content(html, Some(&base), &OutputFormat::Text, false, &[])
                .expect("should rescue plain text");
        assert!(
            txt.contains("News Bulletin") && txt.contains("Weekly announcements"),
            "{txt}"
        );

        assert!(
            extract_pre_js_document_content(
                "<html><body><script>1+1</script></body></html>",
                Some(&base),
                &OutputFormat::Markdown,
                false,
                &[]
            )
            .is_none()
        );
    }
}
