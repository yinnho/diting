//! What a page is allowed to load, and how a `data:` URI becomes bytes.
//!
//! Navigation and script loading both use this. `http`/`https`/`data` are
//! allowed; `file` only when the page itself came from `file:`.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use url::Url;

use diting_dom::DomTree;
use diting_net::{
    CallbackRegistry, HttpClient, NetError, ResourceType, Response, StealthHttpClient,
};

/// Single unified subresource transport for a `Page`.
///
/// Every subresource fetch (stylesheets, classic scripts, ES modules, images,
/// and the preload scanner) routes through this one door so stealth HTTP/2
/// connection reuse, response caching, and observer callbacks stay consistent.
#[derive(Clone)]
pub(super) struct SubresourceTransport {
    pub(super) client: Arc<HttpClient>,
    pub(super) stealth: Option<Arc<StealthHttpClient>>,
    pub(super) callbacks: Arc<CallbackRegistry>,
}

impl SubresourceTransport {
    /// Fetch a subresource through the warm stealth HTTP/2 stack when available
    /// (and no CDP Fetch interception is armed), falling back to `HttpClient`.
    pub(super) async fn fetch(
        &self,
        parsed: &Url,
        resource_type: ResourceType,
        referrer: Option<&str>,
        fire_observers: bool,
    ) -> Result<Response, NetError> {
        let use_stealth = self
            .stealth
            .as_ref()
            .filter(|_| !fire_observers || self.callbacks.intercept_tx().is_none());
        if let Some(s) = use_stealth {
            if let Some(cached) = self.client.cache_get(parsed.as_str()) {
                return Ok(cached);
            }
            let res = match resource_type {
                ResourceType::Stylesheet => s.fetch_stylesheet(parsed, referrer).await,
                ResourceType::Script | ResourceType::ModuleScript => {
                    s.fetch_script(parsed, referrer).await
                }
                _ => s.fetch_subresource(parsed, referrer).await,
            };
            if let Ok(ref resp) = res {
                self.client.cache_maybe_store(parsed.as_str(), resp);
                if fire_observers {
                    self.notify_observers(parsed, resource_type, resp).await;
                }
            }
            res
        } else {
            self.client
                .fetch_with_callbacks(
                    parsed,
                    fire_observers.then_some(self.callbacks.as_ref()),
                    resource_type,
                    referrer,
                )
                .await
        }
    }

    pub(super) async fn notify_observers(
        &self,
        parsed: &Url,
        resource_type: ResourceType,
        resp: &Response,
    ) {
        if self.callbacks.has_request_callbacks().await
            || self.callbacks.has_response_callbacks().await
        {
            let info = diting_net::RequestInfo {
                url: parsed.clone(),
                method: "GET".to_string(),
                headers: resp.request_headers.clone(),
                resource_type,
            };
            self.callbacks.fire_request(&info).await;
            self.callbacks.fire_response(&info, resp).await;
        }
    }

    /// Fetch a classic `<script src>` with full CDP Fetch-domain interception
    /// support, returning `(result, optional_intercept_row_id)`.
    pub(super) async fn fetch_script_with_intercept(
        &self,
        parsed: &Url,
        referrer: Option<&str>,
    ) -> (Result<Response, NetError>, Option<String>) {
        if let Some(stealth) = self.stealth.as_ref() {
            let minted = self.callbacks.mint_intercept_row_id();
            let pause = super::net::intercept_pause(
                self.callbacks.as_ref(),
                parsed,
                "GET",
                "Script",
                minted.clone(),
            )
            .await;
            let fetched = match super::net::intercept_outcome(
                pause,
                parsed,
                self.client.allow_private_network,
            ) {
                super::net::InterceptOutcome::Fulfilled(resp) => Ok(resp),
                super::net::InterceptOutcome::Failed(err) => Err(err),
                super::net::InterceptOutcome::Fetch(target) => {
                    if self.callbacks.intercept_tx().is_none() {
                        if let Some(cached) = self.client.cache_get(target.as_str()) {
                            Ok(cached)
                        } else {
                            let r = stealth.fetch_script(&target, referrer).await;
                            if let Ok(ref resp) = r {
                                self.client.cache_maybe_store(target.as_str(), resp);
                            }
                            r
                        }
                    } else {
                        stealth.fetch_script(&target, referrer).await
                    }
                }
            };
            if let Ok(ref resp) = fetched {
                self.notify_observers(parsed, ResourceType::Script, resp)
                    .await;
            }
            (fetched, Some(minted))
        } else {
            let fetched = self
                .client
                .fetch_with_callbacks(
                    parsed,
                    Some(self.callbacks.as_ref()),
                    ResourceType::Script,
                    referrer,
                )
                .await;
            (fetched, None)
        }
    }
}

/// Sub-resource fetch policy. http(s) is always fine; data: is allowed
/// because the bytes are inline in the URI (no network fetch, no SSRF);
/// file: is only allowed when the page itself was loaded from file:;
/// everything else (javascript:, chrome:, etc) is blocked.
/// Real Chrome allows data: subresources by default; Instagram and most
/// Meta properties depend on this for their inline bootstrap scripts.
pub(super) fn subresource_allowed(page_url: Option<&Url>, resource: &str) -> bool {
    let Ok(target) = Url::parse(resource) else {
        return false;
    };
    let scheme = target.scheme().to_ascii_lowercase();
    match scheme.as_str() {
        "http" | "https" | "data" => true,
        "file" => page_url
            .map(|u| u.scheme().eq_ignore_ascii_case("file"))
            .unwrap_or(false),
        _ => false,
    }
}

pub(super) fn decode_data_uri(uri: &str) -> Option<Vec<u8>> {
    let rest = uri.strip_prefix("data:")?;
    let comma = rest.find(',')?;
    let meta = &rest[..comma];
    let payload = &rest[comma + 1..];
    if meta.split(';').any(|t| t.eq_ignore_ascii_case("base64")) {
        let cleaned: String = payload.chars().filter(|c| !c.is_whitespace()).collect();
        BASE64.decode(cleaned).ok()
    } else {
        Some(percent_decode(payload))
    }
}

pub(super) fn percent_decode(s: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len());
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            let hi = hex_val(b[i + 1]);
            let lo = hex_val(b[i + 2]);
            if let (Some(h), Some(l)) = (hi, lo) {
                out.push((h << 4) | l);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    out
}

pub(super) fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Chrome-style HTML preload scanner: collect deduplicated external `<script src>`
/// URLs from the parsed DOM so they can be downloaded concurrently with
/// `<link rel=stylesheet>` instead of waiting for every stylesheet to finish.
pub(super) fn collect_preload_script_urls(
    dom: &DomTree,
    page_url: Option<&Url>,
    sheet_base: Option<&Url>,
    blocked: impl Fn(&str) -> bool,
) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for nid in dom.query_selector_all("script[src]").unwrap_or_default() {
        let Some(node) = dom.get_node(nid) else {
            continue;
        };
        // Skip non-JS data blocks (`application/ld+json`, `importmap`, etc.).
        if let Some(ty) = node.get_attribute("type") {
            let t = ty.split(';').next().unwrap_or("").trim();
            if !t.is_empty()
                && !t.eq_ignore_ascii_case("text/javascript")
                && !t.eq_ignore_ascii_case("application/javascript")
                && !t.eq_ignore_ascii_case("application/x-javascript")
                && !t.eq_ignore_ascii_case("text/ecmascript")
                && !t.eq_ignore_ascii_case("application/ecmascript")
                && !t.eq_ignore_ascii_case("module")
            {
                continue;
            }
        }
        let Some(src) = node.get_attribute("src").map(str::trim) else {
            continue;
        };
        if src.is_empty() || src.starts_with("data:") {
            continue;
        }
        let full_url = if src.starts_with("http://") || src.starts_with("https://") {
            src.to_string()
        } else if let Some(base) = sheet_base.or(page_url) {
            base.join(src)
                .map(|u| u.to_string())
                .unwrap_or_else(|_| src.to_string())
        } else {
            src.to_string()
        };
        if !subresource_allowed(page_url, &full_url) || blocked(&full_url) {
            continue;
        }
        if seen.insert(full_url.clone()) {
            out.push(full_url);
        }
    }
    // Also include `<link rel="modulepreload" href="...">` hints (capped at 64)
    // so Vite/Nuxt/SvelteKit/Astro ESM chunks start downloading at t=0 on the
    // warm stealth HTTP/2 connection alongside stylesheets.
    const MAX_PRELOAD_HINTS: usize = 64;
    let mut hints = 0usize;
    for nid in dom.query_selector_all("link[href]").unwrap_or_default() {
        if hints >= MAX_PRELOAD_HINTS {
            break;
        }
        let Some(node) = dom.get_node(nid) else {
            continue;
        };
        let Some(rel) = node.get_attribute("rel") else {
            continue;
        };
        if !rel
            .split_ascii_whitespace()
            .any(|t| t.eq_ignore_ascii_case("modulepreload"))
        {
            continue;
        }
        let Some(href) = node.get_attribute("href").map(str::trim) else {
            continue;
        };
        if href.is_empty() || href.starts_with("data:") {
            continue;
        }
        let full_url = if href.starts_with("http://") || href.starts_with("https://") {
            href.to_string()
        } else if let Some(base) = sheet_base.or(page_url) {
            base.join(href)
                .map(|u| u.to_string())
                .unwrap_or_else(|_| href.to_string())
        } else {
            href.to_string()
        };
        if !subresource_allowed(page_url, &full_url) || blocked(&full_url) {
            continue;
        }
        if seen.insert(full_url.clone()) {
            out.push(full_url);
            hints += 1;
        }
    }
    out
}

/// Handle to a background `<script src>` prefetch spawned alongside CSS fetches.
/// Aborts the background task on drop so timed-out navigations never leak tasks.
pub(super) struct PreloadedScript {
    handle: Option<tokio::task::JoinHandle<Option<(Response, f64)>>>,
    started: Arc<std::sync::atomic::AtomicBool>,
}

impl PreloadedScript {
    pub(super) fn started_flag(&self) -> Arc<std::sync::atomic::AtomicBool> {
        self.started.clone()
    }

    pub(super) async fn finish(mut self) -> Option<(Response, f64)> {
        self.handle.take()?.await.ok().flatten()
    }
}

impl Drop for PreloadedScript {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            handle.abort();
        }
    }
}

/// Spawn background prefetches for external `<script src>` bodies in parallel
/// with stylesheet fetches, without blocking document commit. Skipped when CDP
/// Fetch interception is armed so intercept pauses still happen inside
/// `execute_scripts` with their row ids.
pub(super) fn spawn_script_prefetches(
    urls: Vec<String>,
    transport: SubresourceTransport,
    doc_referrer: Option<String>,
    budget_ms: u64,
) -> HashMap<String, PreloadedScript> {
    if urls.is_empty() || transport.callbacks.intercept_tx().is_some() {
        return HashMap::new();
    }
    let sem = Arc::new(tokio::sync::Semaphore::new(32));
    let mut out = HashMap::with_capacity(urls.len());
    for url_str in urls {
        let transport = transport.clone();
        let doc_referrer = doc_referrer.clone();
        let sem = sem.clone();
        let key = url_str.clone();
        let started = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let started_bg = started.clone();
        let handle = tokio::spawn(async move {
            let _permit = sem.acquire_owned().await.ok()?;
            let parsed = Url::parse(&url_str).ok()?;
            if let Some(cached) = transport.client.cache_get(parsed.as_str()) {
                started_bg.store(true, std::sync::atomic::Ordering::Release);
                return Some((cached, 0.0));
            }
            let rt_t0 = std::time::Instant::now();
            let fetched = diting_net::progress::track_response_start(
                started_bg,
                tokio::time::timeout(
                    tokio::time::Duration::from_millis(budget_ms),
                    transport.fetch(
                        &parsed,
                        ResourceType::Script,
                        doc_referrer.as_deref(),
                        false,
                    ),
                ),
            )
            .await;
            match fetched {
                Ok(Ok(resp)) => Some((resp, rt_t0.elapsed().as_secs_f64() * 1000.0)),
                _ => None,
            }
        });
        out.insert(
            key,
            PreloadedScript {
                handle: Some(handle),
                started,
            },
        );
    }
    out
}
