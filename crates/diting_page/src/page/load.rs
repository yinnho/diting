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
use diting_net::{CallbackRegistry, HttpClient, NetError, ResourceType, Response};

/// Single unified subresource transport for a `Page`.
///
/// Every subresource fetch (stylesheets, classic scripts, ES modules, images,
/// and the preload scanner) routes through `HttpClient`, which transparently
/// rides its shared stealth HTTP/2 transport when `rides_stealth` is enabled.
#[derive(Clone)]
pub(super) struct SubresourceTransport {
    pub(super) client: Arc<HttpClient>,
    pub(super) callbacks: Arc<CallbackRegistry>,
}

impl SubresourceTransport {
    pub(super) async fn fetch(
        &self,
        parsed: &Url,
        resource_type: ResourceType,
        referrer: Option<&str>,
        fire_observers: bool,
    ) -> Result<Response, NetError> {
        self.client
            .fetch_with_callbacks(
                parsed,
                fire_observers.then_some(self.callbacks.as_ref()),
                resource_type,
                referrer,
            )
            .await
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
        resource_type: ResourceType,
        referrer: Option<&str>,
    ) -> (Result<Response, NetError>, Option<String>) {
        let minted = self
            .callbacks
            .intercept_tx()
            .map(|_| self.callbacks.mint_intercept_row_id());
        let fetched = self
            .client
            .fetch_with_callbacks_and_request_id(
                parsed,
                Some(self.callbacks.as_ref()),
                resource_type,
                referrer,
                minted.as_deref(),
            )
            .await;
        (fetched, minted)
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
/// URLs paired with their CORS-aware `ResourceType` from the parsed DOM so they
/// can be downloaded concurrently with `<link rel=stylesheet>` instead of
/// waiting for every stylesheet to finish.
pub(super) fn collect_preload_script_urls(
    dom: &DomTree,
    page_url: Option<&Url>,
    sheet_base: Option<&Url>,
    blocked: impl Fn(&str) -> bool,
) -> Vec<(String, ResourceType)> {
    let mut seen: HashSet<(String, ResourceType)> = HashSet::new();
    let mut out = Vec::new();
    for nid in dom.query_selector_all("script[src]").unwrap_or_default() {
        let Some(node) = dom.get_node(nid) else {
            continue;
        };
        // Skip non-JS data blocks (`application/ld+json`, `importmap`,
        // `language="vbscript"`, mismatched `for`/`event`, whitespace-only `type`)
        // and classic `<script nomodule>` legacy bundles (HTML §4.12.1.1).
        let classified = diting_js::module_loader::classify_script_attributes(
            node.get_attribute("type"),
            node.get_attribute("language"),
            node.get_attribute("for"),
            node.get_attribute("event"),
        );
        let is_module = match classified {
            "module" => true,
            "classic" => {
                if node.get_attribute("nomodule").is_some() {
                    continue;
                }
                false
            }
            _ => continue,
        };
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
        let rt = ResourceType::for_script(is_module, node.get_attribute("crossorigin"));
        if seen.insert((full_url.clone(), rt)) {
            out.push((full_url, rt));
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
        let rt = ResourceType::for_script(true, node.get_attribute("crossorigin"));
        if seen.insert((full_url.clone(), rt)) {
            out.push((full_url, rt));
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
/// with stylesheet fetches, without blocking document commit. Shares `sem` with
/// render-blocking stylesheet fetches (which pre-claim permits first) so cold
/// origins coalesce onto HTTP/2 without starving render-blocking CSS. Skipped
/// when CDP Fetch interception is armed so intercept pauses still happen inside
/// `execute_scripts` with their row ids.
pub(super) fn spawn_script_prefetches(
    urls: Vec<(String, ResourceType)>,
    transport: SubresourceTransport,
    doc_referrer: Option<String>,
    budget_ms: u64,
    sem: Arc<tokio::sync::Semaphore>,
) -> HashMap<(String, ResourceType), PreloadedScript> {
    if urls.is_empty() || transport.callbacks.intercept_tx().is_some() {
        return HashMap::new();
    }
    let mut out = HashMap::with_capacity(urls.len());
    for (url_str, resource_type) in urls {
        let transport = transport.clone();
        let doc_referrer = doc_referrer.clone();
        let sem = sem.clone();
        let key = (url_str.clone(), resource_type);
        let started = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let started_bg = started.clone();
        let handle = tokio::spawn(async move {
            let _permit = sem.acquire_owned().await.ok()?;
            let parsed = Url::parse(&url_str).ok()?;
            let rt_t0 = std::time::Instant::now();
            let fetched = diting_net::progress::track_response_start(
                started_bg.clone(),
                tokio::time::timeout(
                    tokio::time::Duration::from_millis(budget_ms),
                    transport.fetch(&parsed, resource_type, doc_referrer.as_deref(), false),
                ),
            )
            .await;
            match fetched {
                Ok(Ok(resp)) => {
                    started_bg.store(true, std::sync::atomic::Ordering::Release);
                    let dur_ms = if resp.from_cache {
                        0.0
                    } else {
                        rt_t0.elapsed().as_secs_f64() * 1000.0
                    };
                    Some((resp, dur_ms))
                }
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

/// WHATWG HTML §4.2.4.1 stylesheet response gate:
/// - Non-2xx responses (404/500 error pages) are never applied as CSS.
/// - `X-Content-Type-Options: nosniff` requires `text/css`.
/// - Standards Mode (`!is_quirks`) and cross-origin sheets require `text/css`
///   (or an empty/unknown Content-Type); only Quirks Mode accepts same-origin
///   non-CSS Content-Type headers.
pub(super) fn should_accept_stylesheet_response(
    resp: &Response,
    doc_url: &Url,
    is_quirks: bool,
) -> bool {
    if !(200..300).contains(&resp.status) {
        return false;
    }
    let essence = resp
        .content_type()
        .map(diting_js::module_loader::mime_essence)
        .unwrap_or_default();
    let nosniff = resp
        .header("x-content-type-options")
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("nosniff"));
    if nosniff {
        return essence == "text/css";
    }
    if essence.is_empty()
        || essence == "text/css"
        || essence == "application/unknown"
        || essence == "unknown/unknown"
    {
        return true;
    }
    is_quirks && doc_url.origin() == resp.url.origin()
}

const MAX_CSS_IMPORT_DEPTH: usize = 3;
const MAX_CSS_IMPORTS_PER_SHEET: usize = 16;

fn skip_css_ws_and_comments(css: &str, mut i: usize) -> usize {
    let b = css.as_bytes();
    while i < b.len() {
        if b[i].is_ascii_whitespace() {
            i += 1;
        } else if i + 1 < b.len() && b[i] == b'/' && b[i + 1] == b'*' {
            i += 2;
            while i + 1 < b.len() && !(b[i] == b'*' && b[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(b.len());
        } else if b[i..].starts_with(b"<!--") {
            i += 4;
        } else if b[i..].starts_with(b"-->") {
            i += 3;
        } else {
            break;
        }
    }
    i
}

fn scan_css_statement_end(css: &str, mut i: usize) -> (usize, u8) {
    let b = css.as_bytes();
    let mut quote = 0u8;
    let mut parens = 0usize;
    while i < b.len() {
        let c = b[i];
        if quote != 0 {
            if c == b'\\' {
                i = (i + 2).min(b.len());
                continue;
            }
            if c == quote {
                quote = 0;
            }
            i += 1;
            continue;
        }
        if c == b'/' && i + 1 < b.len() && b[i + 1] == b'*' {
            i += 2;
            while i + 1 < b.len() && !(b[i] == b'*' && b[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(b.len());
            continue;
        }
        match c {
            b'"' | b'\'' => quote = c,
            b'(' => parens += 1,
            b')' => parens = parens.saturating_sub(1),
            b';' if parens == 0 => return (i + 1, b';'),
            b'{' if parens == 0 => return (i + 1, b'{'),
            _ => {}
        }
        i += 1;
    }
    (b.len(), 0)
}

fn unquote_css_string(raw: &str) -> String {
    let trimmed = raw.trim();
    let inner = if (trimmed.starts_with('"') && trimmed.ends_with('"') && trimmed.len() >= 2)
        || (trimmed.starts_with('\'') && trimmed.ends_with('\'') && trimmed.len() >= 2)
    {
        &trimmed[1..trimmed.len() - 1]
    } else {
        trimmed
    };
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(next) = chars.next() {
                out.push(next);
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn parse_css_import_prelude(prelude: &str) -> Option<(String, String)> {
    let i = skip_css_ws_and_comments(prelude, 0);
    let rest = &prelude[i..];
    if rest.is_empty() {
        return None;
    }
    let b = rest.as_bytes();
    if b[0] == b'"' || b[0] == b'\'' {
        let quote = b[0];
        let mut j = 1;
        while j < b.len() {
            if b[j] == b'\\' {
                j = (j + 2).min(b.len());
                continue;
            }
            if b[j] == quote {
                let target = unquote_css_string(&rest[..=j]);
                let after = rest[j + 1..].trim().to_string();
                return (!target.is_empty()).then_some((target, after));
            }
            j += 1;
        }
        return None;
    }
    if rest.len() >= 4 && rest[..4].eq_ignore_ascii_case("url(") {
        let mut j = 4;
        let mut quote = 0u8;
        while j < b.len() {
            let c = b[j];
            if quote != 0 {
                if c == b'\\' {
                    j = (j + 2).min(b.len());
                    continue;
                }
                if c == quote {
                    quote = 0;
                }
                j += 1;
                continue;
            }
            match c {
                b'"' | b'\'' => quote = c,
                b')' => {
                    let target = unquote_css_string(&rest[4..j]);
                    let after = rest[j + 1..].trim().to_string();
                    return (!target.is_empty()).then_some((target, after));
                }
                _ => {}
            }
            j += 1;
        }
    }
    None
}

fn wrap_imported_css(body: &str, modifiers: &str) -> String {
    let m = modifiers.trim();
    if m.is_empty() {
        return body.to_string();
    }
    let lower = m.to_ascii_lowercase();
    if lower == "layer" {
        return format!("@layer {{\n{body}\n}}");
    }
    if let Some(after_kw) = lower.strip_prefix("layer") {
        let orig_after = &m[5..];
        if after_kw.starts_with(char::is_whitespace) {
            let mq = orig_after.trim();
            return if mq.is_empty() {
                format!("@layer {{\n{body}\n}}")
            } else {
                format!("@media {mq} {{\n@layer {{\n{body}\n}}\n}}")
            };
        }
        if orig_after.starts_with('(') {
            if let Some(close) = orig_after.find(')') {
                let layer_name = orig_after[1..close].trim();
                let mq = orig_after[close + 1..].trim();
                let layered = if layer_name.is_empty() {
                    format!("@layer {{\n{body}\n}}")
                } else {
                    format!("@layer {layer_name} {{\n{body}\n}}")
                };
                return if mq.is_empty() {
                    layered
                } else {
                    format!("@media {mq} {{\n{layered}\n}}")
                };
            }
        }
    }
    format!("@media {m} {{\n{body}\n}}")
}

/// Resolve and inline leading CSS `@import` rules (up to depth 3) per CSS
/// Cascade L4 §6.2, honoring `@charset` / parent encoding fallback, media
/// query wrappers, cycle detection, and the WHATWG stylesheet MIME/status gate.
#[allow(clippy::too_many_arguments)]
pub(super) fn expand_css_imports<'a>(
    css: &'a str,
    base_url: &'a Url,
    parent_encoding: &'a str,
    doc_url: &'a Url,
    is_quirks: bool,
    transport: &'a SubresourceTransport,
    budget_ms: u64,
    depth: usize,
    visited: &'a mut HashSet<String>,
    blocked_urls: &'a [String],
) -> std::pin::Pin<Box<dyn std::future::Future<Output = String> + 'a>> {
    Box::pin(async move {
        if depth >= MAX_CSS_IMPORT_DEPTH
            || !css
                .as_bytes()
                .windows(7)
                .any(|w| w.eq_ignore_ascii_case(b"@import"))
        {
            return css.to_string();
        }
        let mut out = String::with_capacity(css.len());
        let mut pos = 0usize;
        let mut import_count = 0usize;
        let b = css.as_bytes();
        while pos < b.len() {
            let ws_end = skip_css_ws_and_comments(css, pos);
            out.push_str(&css[pos..ws_end]);
            pos = ws_end;
            if pos >= b.len() {
                break;
            }
            if b[pos] != b'@' {
                out.push_str(&css[pos..]);
                break;
            }
            let mut kw_end = pos + 1;
            while kw_end < b.len() && (b[kw_end].is_ascii_alphanumeric() || b[kw_end] == b'-') {
                kw_end += 1;
            }
            let kw = &css[pos + 1..kw_end];
            if kw.eq_ignore_ascii_case("charset") {
                let (end, term) = scan_css_statement_end(css, kw_end);
                if term == b';' {
                    pos = end;
                    continue;
                }
                out.push_str(&css[pos..]);
                break;
            }
            if kw.eq_ignore_ascii_case("layer") {
                let (end, term) = scan_css_statement_end(css, kw_end);
                if term == b';' {
                    out.push_str(&css[pos..end]);
                    pos = end;
                    continue;
                }
                out.push_str(&css[pos..]);
                break;
            }
            if kw.eq_ignore_ascii_case("import") {
                let (end, term) = scan_css_statement_end(css, kw_end);
                if term != b';' {
                    pos = end;
                    continue;
                }
                let prelude = &css[kw_end..end - 1];
                pos = end;
                if import_count >= MAX_CSS_IMPORTS_PER_SHEET {
                    continue;
                }
                let Some((href, modifiers)) = parse_css_import_prelude(prelude) else {
                    continue;
                };
                let Ok(resolved) = base_url.join(&href) else {
                    continue;
                };
                let resolved_str = resolved.to_string();
                if !subresource_allowed(Some(doc_url), &resolved_str)
                    || blocked_urls
                        .iter()
                        .any(|pat| diting_net::url_pattern_matches(pat, &resolved_str))
                    || !visited.insert(resolved_str.clone())
                {
                    continue;
                }
                import_count += 1;
                let fetched_sheet: Option<(String, &'static str, Url)> = if resolved.scheme()
                    == "data"
                {
                    decode_data_uri(&resolved_str).map(|bytes| {
                        let ct = resolved_str
                            .strip_prefix("data:")
                            .and_then(|s| s.split(',').next());
                        let (decoded, enc) =
                            diting_net::decode_css_stylesheet(&bytes, ct, Some(parent_encoding));
                        (decoded, enc, base_url.clone())
                    })
                } else {
                    let fetched = tokio::time::timeout(
                        tokio::time::Duration::from_millis(budget_ms),
                        transport.fetch(
                            &resolved,
                            ResourceType::Stylesheet,
                            Some(base_url.as_str()),
                            true,
                        ),
                    )
                    .await;
                    match fetched {
                        Ok(Ok(resp))
                            if should_accept_stylesheet_response(&resp, doc_url, is_quirks) =>
                        {
                            let (decoded, enc) = diting_net::decode_css_stylesheet(
                                &resp.body,
                                resp.content_type(),
                                Some(parent_encoding),
                            );
                            Some((decoded, enc, resp.url))
                        }
                        _ => None,
                    }
                };
                if let Some((child_css, child_enc, child_base)) = fetched_sheet {
                    let expanded = expand_css_imports(
                        &child_css,
                        &child_base,
                        child_enc,
                        doc_url,
                        is_quirks,
                        transport,
                        budget_ms,
                        depth + 1,
                        visited,
                        blocked_urls,
                    )
                    .await;
                    out.push_str(&wrap_imported_css(&expanded, &modifiers));
                    out.push('\n');
                }
                visited.remove(&resolved_str);
                continue;
            }
            out.push_str(&css[pos..]);
            break;
        }
        out
    })
}
