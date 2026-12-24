//! What a page is allowed to load, and how a `data:` URI becomes bytes.
//!
//! Navigation and script loading both use this. `http`/`https`/`data` are
//! allowed; `file` only when the page itself came from `file:`.

use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use url::Url;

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

    pub(super) async fn fetch_with_initiator(
        &self,
        parsed: &Url,
        resource_type: ResourceType,
        referrer: Option<&str>,
        initiator: Option<&str>,
        fire_observers: bool,
    ) -> Result<Response, NetError> {
        self.client
            .fetch_with_headers_and_initiator(
                parsed,
                None,
                fire_observers.then_some(self.callbacks.as_ref()),
                resource_type,
                referrer,
                initiator,
            )
            .await
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn fetch_with_referrer_policy(
        &self,
        parsed: &Url,
        resource_type: ResourceType,
        raw_referrer: Option<&str>,
        referrer_policy: &str,
        doc_url: Option<&Url>,
        initiator: Option<&str>,
        fire_observers: bool,
    ) -> Result<Response, NetError> {
        let base_doc = doc_url.unwrap_or(parsed);
        let ref_init = raw_referrer.unwrap_or("about:client");
        let computed = diting_js::ops::fetch_referer(referrer_policy, ref_init, base_doc, parsed);
        let mut hdrs = std::collections::HashMap::new();
        if !computed.is_empty() {
            hdrs.insert("referer".to_string(), computed);
        }
        let extra = (!hdrs.is_empty()).then_some(hdrs);
        self.client
            .fetch_with_headers_and_initiator(
                parsed,
                extra.as_ref(),
                fire_observers.then_some(self.callbacks.as_ref()),
                resource_type,
                None,
                initiator,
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

const MAX_DATA_URI_BYTES: usize = 32 * 1024 * 1024;

pub(super) fn decode_data_uri(uri: &str) -> Option<Vec<u8>> {
    diting_dom::data_url::decode_data_url_with_options(uri, Some(MAX_DATA_URI_BYTES), false)
        .ok()
        .map(|d| d.bytes)
}

/// True when the response (and every hop in its redirect chain) shares the
/// document's origin — or is a same-document `data:` URL. Used for both quirks
/// MIME sniffing and CSSOM `origin-clean` (`SecurityError`) checks.
pub(super) fn response_is_same_origin_chain(
    resp: &Response,
    req_url: Option<&Url>,
    doc_url: &Url,
) -> bool {
    if req_url.is_some_and(|u| u.scheme().eq_ignore_ascii_case("data"))
        || resp.url.scheme().eq_ignore_ascii_case("data")
    {
        return true;
    }
    let doc_orig = doc_url.origin();
    if req_url.is_some_and(|u| u.origin() != doc_orig) {
        return false;
    }
    if resp.url.origin() != doc_orig {
        return false;
    }
    resp.redirected_from.iter().all(|u| u.origin() == doc_orig)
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
    is_quirks && response_is_same_origin_chain(resp, None, doc_url)
}

const MAX_CSS_IMPORT_DEPTH: usize = 3;
const MAX_CSS_IMPORTS_PER_SHEET: usize = 16;
const MAX_TOTAL_CSS_IMPORTS: usize = 64;
const MAX_EXPANDED_CSS_BYTES: usize = 16 * 1024 * 1024;
const MAX_CONCURRENT_CSS_IMPORTS: usize = 16;

/// Shared document-wide policy & resource budget across recursive CSS `@import`
/// expansion trees: enforces CSP `style-src`, caps total fetches across the
/// whole tree (preventing 16^3 = 4,096 fan-out amplification), bounds concurrent
/// network streams, and caps total expanded CSS bytes.
pub(super) struct CssImportContext {
    pub(super) doc_url: Url,
    pub(super) is_quirks: bool,
    pub(super) transport: SubresourceTransport,
    pub(super) budget_ms: u64,
    pub(super) blocked_urls: Arc<[String]>,
    pub(super) doc_csp: Option<Arc<diting_js::security::CspPolicyList>>,
    pub(super) imported_log: Option<ImportedCssLog>,
    pub(super) media_vp: (f32, f32),
    pub(super) media_type: diting_js::CssMediaType,
    pub(super) media_overrides: diting_js::MediaOverrides,
    pub(super) import_count: Arc<AtomicUsize>,
    pub(super) expanded_bytes: Arc<AtomicUsize>,
    pub(super) sem: Arc<tokio::sync::Semaphore>,
}

impl CssImportContext {
    pub(super) fn new(
        doc_url: Url,
        is_quirks: bool,
        transport: SubresourceTransport,
        budget_ms: u64,
        blocked_urls: Arc<[String]>,
        doc_csp: Option<Arc<diting_js::security::CspPolicyList>>,
        imported_log: Option<ImportedCssLog>,
    ) -> Self {
        Self {
            doc_url,
            is_quirks,
            transport,
            budget_ms,
            blocked_urls,
            doc_csp,
            imported_log,
            media_vp: (1280.0, 800.0),
            media_type: diting_js::CssMediaType::Screen,
            media_overrides: diting_js::MediaOverrides::default(),
            import_count: Arc::new(AtomicUsize::new(0)),
            expanded_bytes: Arc::new(AtomicUsize::new(0)),
            sem: Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_CSS_IMPORTS)),
        }
    }

    pub(super) fn with_media_env(
        mut self,
        media_vp: (f32, f32),
        media_type: diting_js::CssMediaType,
        media_overrides: diting_js::MediaOverrides,
    ) -> Self {
        self.media_vp = media_vp;
        self.media_type = media_type;
        self.media_overrides = media_overrides;
        self
    }
}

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
    if rest
        .as_bytes()
        .get(..4)
        .is_some_and(|p| p.eq_ignore_ascii_case(b"url("))
    {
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

fn import_media_query(modifiers: &str) -> &str {
    let m = modifiers.trim();
    if m.is_empty() {
        return "";
    }
    let lower = m.to_ascii_lowercase();
    if lower == "layer" {
        return "";
    }
    if let Some(after_kw) = lower.strip_prefix("layer") {
        let orig_after = &m[5..];
        if after_kw.starts_with(char::is_whitespace) {
            return orig_after.trim();
        }
        if orig_after.starts_with('(') {
            if let Some(close) = orig_after.find(')') {
                return orig_after[close + 1..].trim();
            }
        }
    }
    m
}

pub(super) struct ImportedCssEntry {
    pub(super) url: String,
    pub(super) response: Response,
    pub(super) start_ms: f64,
    pub(super) dur_ms: f64,
    pub(super) render_blocking: bool,
    pub(super) parent_origin_clean: bool,
}

/// Resolve and inline leading CSS `@import` rules (up to depth 3) per CSS
/// Cascade L4 §6.2, honoring `@charset` / parent encoding fallback, media
/// query wrappers, cycle detection, and the WHATWG stylesheet MIME/status gate.
/// Sibling `@import` fetches run concurrently while splicing back in exact
pub(super) type ImportedCssLog = std::sync::Arc<std::sync::Mutex<Vec<ImportedCssEntry>>>;

fn tao_allows_origin(tao: &str, origin: &str) -> bool {
    diting_js::tao_header_allows(tao, origin)
}

/// Build an expanded [`diting_js::ops::ResourceTimingRecord`] from a real
/// subresource [`Response`] with full TAO, sizes, content-type/encoding,
/// redirect timing, protocol, and Server-Timing metadata.
#[allow(clippy::too_many_arguments)] // ResourceTiming record builder mapping HTTP timing/size fields directly
pub(super) fn build_rt_record(
    req_url: &str,
    initiator: &'static str,
    resp: &Response,
    start_epoch_ms: f64,
    duration_ms: f64,
    render_blocking: bool,
    doc_url: Option<&Url>,
    is_cors: bool,
) -> diting_js::ops::ResourceTimingRecord {
    let req_parsed = Url::parse(req_url).ok();
    let doc_origin = doc_url
        .map(|u| u.origin().ascii_serialization())
        .unwrap_or_default();
    let is_data = req_parsed
        .as_ref()
        .is_some_and(|u| matches!(u.scheme(), "data" | "blob"));
    let mut tao_passed = true;
    let mut any_cross_origin = false;
    if !is_data {
        if let Some(d_url) = doc_url {
            // Check every redirect hop's TAO when cross-origin.
            for (idx, hop) in resp.redirect_hops.iter().enumerate() {
                let hop_from = resp
                    .redirected_from
                    .get(idx)
                    .cloned()
                    .or_else(|| Url::parse(&hop.url).ok());
                let hop_cross = hop_from
                    .as_ref()
                    .is_some_and(|u| u.origin() != d_url.origin());
                if hop_cross {
                    any_cross_origin = true;
                    let hop_tao = hop
                        .headers
                        .iter()
                        .find(|(k, _)| k.eq_ignore_ascii_case("timing-allow-origin"))
                        .map(|(_, v)| v.as_str());
                    if !hop_tao.is_some_and(|v| tao_allows_origin(v, &doc_origin)) {
                        tao_passed = false;
                    }
                }
            }
            let req_cross = req_parsed
                .as_ref()
                .is_some_and(|u| u.origin() != d_url.origin());
            let final_cross = resp.url.origin() != d_url.origin();
            if req_cross || final_cross {
                any_cross_origin = true;
                let final_tao = resp.header("timing-allow-origin");
                if !final_tao.is_some_and(|v| tao_allows_origin(v, &doc_origin)) {
                    tao_passed = false;
                }
            }
        }
    }
    let has_redirects = !resp.redirected_from.is_empty() || !resp.redirect_hops.is_empty();
    let (redirect_start_ms, redirect_end_ms) = if has_redirects && tao_passed {
        (start_epoch_ms, start_epoch_ms)
    } else {
        (0.0, 0.0)
    };
    let ct = resp
        .content_type()
        .map(diting_js::module_loader::mime_essence)
        .unwrap_or_default();
    let ce_raw = resp
        .header("content-encoding")
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let content_encoding = if ce_raw == "identity" {
        String::new()
    } else {
        ce_raw
    };
    let encoded_body_size = if !content_encoding.is_empty() {
        resp.header("content-length")
            .and_then(|v| v.trim().parse::<usize>().ok())
            .or(Some(resp.body.len()))
    } else {
        Some(resp.body.len())
    };
    let next_hop_protocol = if is_data || resp.status == 0 {
        String::new()
    } else {
        "http/1.1".to_string()
    };
    let server_timing = resp
        .header("server-timing")
        .map(str::to_string)
        .unwrap_or_default();
    let is_opaque_no_cors = !is_data && !is_cors && any_cross_origin;
    diting_js::ops::ResourceTimingRecord {
        name: req_url.to_string(),
        initiator,
        start_epoch_ms,
        duration_ms,
        status: resp.status,
        body_size: resp.body.len(),
        render_blocking,
        content_type: ct,
        content_encoding,
        next_hop_protocol,
        from_cache: resp.from_cache,
        tao_passed,
        encoded_body_size,
        redirect_start_ms,
        redirect_end_ms,
        server_timing,
        is_opaque_no_cors,
    }
}

/// Expand `@import` rules recursively while preserving CSS
/// cascade source order.
#[allow(clippy::too_many_arguments)] // Recursive @import expansion carrying URL, depth, CSP, and sheet cache state
pub(super) fn expand_css_imports<'a>(
    css: &'a str,
    base_url: &'a Url,
    parent_encoding: &'a str,
    ctx: &'a CssImportContext,
    depth: usize,
    visited: &'a HashSet<String>,
    parent_render_blocking: bool,
    parent_origin_clean: bool,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = String> + Send + 'a>> {
    Box::pin(async move {
        if depth >= MAX_CSS_IMPORT_DEPTH
            || !css
                .as_bytes()
                .windows(7)
                .any(|w| w.eq_ignore_ascii_case(b"@import"))
        {
            return css.to_string();
        }
        enum Segment<'s> {
            Raw(&'s str),
            Import {
                resolved: Url,
                resolved_str: String,
                modifiers: String,
            },
        }
        let mut segments: Vec<Segment<'_>> = Vec::new();
        let mut pos = 0usize;
        let mut import_count = 0usize;
        let b = css.as_bytes();
        while pos < b.len() {
            let ws_end = skip_css_ws_and_comments(css, pos);
            if ws_end > pos {
                segments.push(Segment::Raw(&css[pos..ws_end]));
            }
            pos = ws_end;
            if pos >= b.len() {
                break;
            }
            if b[pos] != b'@' {
                segments.push(Segment::Raw(&css[pos..]));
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
                segments.push(Segment::Raw(&css[pos..]));
                break;
            }
            if kw.eq_ignore_ascii_case("layer") {
                let (end, term) = scan_css_statement_end(css, kw_end);
                if term == b';' {
                    segments.push(Segment::Raw(&css[pos..end]));
                    pos = end;
                    continue;
                }
                segments.push(Segment::Raw(&css[pos..]));
                break;
            }
            if kw.eq_ignore_ascii_case("import") {
                let (end, term) = scan_css_statement_end(css, kw_end);
                if term != b';' && term != 0 {
                    pos = end;
                    continue;
                }
                let prelude = if term == b';' {
                    &css[kw_end..end - 1]
                } else {
                    &css[kw_end..end]
                };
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
                if !subresource_allowed(Some(&ctx.doc_url), &resolved_str)
                    || ctx
                        .blocked_urls
                        .iter()
                        .any(|pat| diting_net::url_pattern_matches(pat, &resolved_str))
                    || visited.contains(&resolved_str)
                {
                    continue;
                }
                if let Some(csp) = ctx.doc_csp.as_deref() {
                    if !csp.is_empty()
                        && !csp.allows_external_style(Some(&ctx.doc_url), &resolved, None)
                    {
                        tracing::info!("Blocked CSS @import by CSP: {}", resolved_str);
                        continue;
                    }
                }
                if ctx.import_count.fetch_add(1, Ordering::Relaxed) >= MAX_TOTAL_CSS_IMPORTS {
                    continue;
                }
                import_count += 1;
                segments.push(Segment::Import {
                    resolved,
                    resolved_str,
                    modifiers,
                });
                continue;
            }
            segments.push(Segment::Raw(&css[pos..]));
            break;
        }
        if import_count == 0 {
            let mut out = String::with_capacity(css.len());
            for seg in segments {
                if let Segment::Raw(s) = seg {
                    out.push_str(s);
                }
            }
            return out;
        }
        let import_futs = segments.iter().map(|seg| async move {
            let Segment::Import {
                resolved,
                resolved_str,
                modifiers,
            } = seg
            else {
                return None;
            };
            if ctx.expanded_bytes.load(Ordering::Relaxed) >= MAX_EXPANDED_CSS_BYTES {
                return None;
            }
            let mq = import_media_query(modifiers);
            let child_rb = parent_render_blocking
                && (mq.is_empty()
                    || diting_js::media_query_applies_with(
                        mq,
                        ctx.media_vp,
                        ctx.media_type,
                        &ctx.media_overrides,
                    ));
            let fetched_sheet: Option<(String, &'static str, Url, bool)> = if resolved.scheme()
                == "data"
            {
                decode_data_uri(resolved_str).map(|bytes| {
                    let ct = resolved_str
                        .strip_prefix("data:")
                        .and_then(|s| s.split(',').next());
                    let (decoded, enc) =
                        diting_net::decode_css_stylesheet(&bytes, ct, Some(parent_encoding));
                    (decoded, enc, base_url.clone(), parent_origin_clean)
                })
            } else {
                let _permit = ctx.sem.acquire().await.ok()?;
                let imp_start_ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs_f64() * 1000.0)
                    .unwrap_or(0.0);
                let imp_t0 = std::time::Instant::now();
                let fetched = tokio::time::timeout(
                    tokio::time::Duration::from_millis(ctx.budget_ms),
                    ctx.transport.fetch(
                        resolved,
                        ResourceType::Stylesheet,
                        Some(base_url.as_str()),
                        true,
                    ),
                )
                .await;
                match fetched {
                    Ok(Ok(resp)) => {
                        let imp_dur_ms = imp_t0.elapsed().as_secs_f64() * 1000.0;
                        let child_origin_clean = parent_origin_clean
                            && response_is_same_origin_chain(&resp, Some(resolved), &ctx.doc_url);
                        if let Some(log) = ctx.imported_log.as_ref() {
                            if let Ok(mut guard) = log.lock() {
                                guard.push(ImportedCssEntry {
                                    url: resolved_str.clone(),
                                    response: resp.clone(),
                                    start_ms: imp_start_ms,
                                    dur_ms: imp_dur_ms,
                                    render_blocking: child_rb,
                                    parent_origin_clean,
                                });
                            }
                        }
                        if super::scripts_security::subresource_passes_corp_and_sri(
                            &resp,
                            Some(&ctx.doc_url),
                            None,
                            None,
                        )
                        .is_ok()
                            && should_accept_stylesheet_response(&resp, &ctx.doc_url, ctx.is_quirks)
                        {
                            let (decoded, enc) = diting_net::decode_css_stylesheet(
                                &resp.body,
                                resp.content_type(),
                                Some(parent_encoding),
                            );
                            Some((decoded, enc, resp.url, child_origin_clean))
                        } else {
                            None
                        }
                    }
                    _ => None,
                }
            };
            let (child_css, child_enc, child_base, child_origin_clean) = fetched_sheet?;
            if ctx
                .expanded_bytes
                .fetch_add(child_css.len(), Ordering::Relaxed)
                + child_css.len()
                > MAX_EXPANDED_CSS_BYTES
            {
                return None;
            }
            let mut child_visited = visited.clone();
            child_visited.insert(resolved_str.clone());
            let expanded = expand_css_imports(
                &child_css,
                &child_base,
                child_enc,
                ctx,
                depth + 1,
                &child_visited,
                child_rb,
                child_origin_clean,
            )
            .await;
            Some(wrap_imported_css(&expanded, modifiers))
        });
        let expanded_imports = futures::future::join_all(import_futs).await;
        let mut out = String::with_capacity(css.len());
        for (seg, expanded_opt) in segments.into_iter().zip(expanded_imports) {
            match seg {
                Segment::Raw(s) => out.push_str(s),
                Segment::Import { .. } => {
                    if let Some(expanded) = expanded_opt {
                        if out.len().saturating_add(expanded.len()) > MAX_EXPANDED_CSS_BYTES {
                            continue;
                        }
                        out.push_str(&expanded);
                        out.push('\n');
                    }
                }
            }
        }
        out
    })
}

/// Collect all HTML-namespace and SVG-namespace `<script>` elements in
/// closing-tag order (identical to tree order for siblings, and inner-first
/// when an SVG `<script>` contains a nested `<script>`).
pub(super) fn collect_script_nodes(dom: &diting_dom::DomTree) -> Vec<diting_dom::NodeId> {
    const HTML_NS: &str = "http://www.w3.org/1999/xhtml";
    const SVG_NS: &str = "http://www.w3.org/2000/svg";
    fn walk(dom: &diting_dom::DomTree, nid: diting_dom::NodeId, out: &mut Vec<diting_dom::NodeId>) {
        let is_script = dom
            .get_node(nid)
            .and_then(|n| {
                n.as_element()
                    .map(|e| &*e.local == "script" && (&*e.ns == HTML_NS || &*e.ns == SVG_NS))
            })
            .unwrap_or(false);
        for child in dom.children(nid) {
            walk(dom, child, out);
        }
        if is_script {
            out.push(nid);
        }
    }
    let mut out = Vec::new();
    walk(dom, dom.document(), &mut out);
    out
}

/// Extract the external script URL attribute (`src` for HTML `<script>`,
/// `href` or `xlink:href` for SVG `<script>`).
pub(super) fn script_external_url(node: &diting_dom::tree::Node) -> Option<String> {
    const SVG_NS: &str = "http://www.w3.org/2000/svg";
    const XLINK_NS: &str = "http://www.w3.org/1999/xlink";
    let is_svg = node.as_element().is_some_and(|e| &*e.ns == SVG_NS);
    if is_svg {
        if let Some(href) = node.get_attribute("href") {
            return Some(href.to_string());
        }
        if let Some(attrs) = node.attrs() {
            for a in attrs {
                if &*a.name.local == "href" && &*a.name.ns == XLINK_NS {
                    return Some(a.value.clone());
                }
            }
        }
        node.get_attribute("xlink:href").map(str::to_string)
    } else {
        node.get_attribute("src").map(str::to_string)
    }
}

/// Collect parser-discovered `<img src>`, `<audio src>`, `<video src>`,
/// `<audio|video> <source src>`, and `<track default src>` subresources to
/// fetch before the `load` event so CDP `Network.*` and `Fetch.enable`
/// observe them with their Chromium resource types (`Image`, `Media`,
/// `TextTrack`).
pub(super) fn collect_parser_media_resources(
    dom: &diting_dom::DomTree,
    base_url: &Url,
    doc_url: &Url,
    blocked_urls: &[String],
) -> Vec<(String, ResourceType)> {
    const MAX_ITEMS: usize = 16;
    let mut out: Vec<(String, ResourceType)> = Vec::new();
    let mut seen: HashSet<(String, ResourceType)> = HashSet::new();
    let selectors: &[(&str, ResourceType, bool, bool)] = &[
        ("img", ResourceType::Image, true, false),
        ("input", ResourceType::Image, false, false),
        ("audio", ResourceType::Media, false, false),
        ("video", ResourceType::Media, false, false),
        ("source", ResourceType::Media, false, false),
        ("track", ResourceType::TextTrack, false, true),
    ];
    for &(tag, rt, skip_lazy, require_default) in selectors {
        let Ok(nids) = dom.query_selector_all(tag) else {
            continue;
        };
        for nid in nids {
            if out.len() >= MAX_ITEMS {
                return out;
            }
            let Some(node) = dom.get_node(nid) else {
                continue;
            };
            if tag == "input"
                && !node
                    .get_attribute("type")
                    .is_some_and(|v| v.trim().eq_ignore_ascii_case("image"))
            {
                continue;
            }
            if require_default && node.get_attribute("default").is_none() {
                continue;
            }
            if skip_lazy
                && node
                    .get_attribute("loading")
                    .is_some_and(|v| v.trim().eq_ignore_ascii_case("lazy"))
            {
                continue;
            }
            if tag == "source" {
                if let Some(pid) = node.parent {
                    if let Some(parent) = dom.get_node(pid) {
                        if parent
                            .get_attribute("src")
                            .map(str::trim)
                            .is_some_and(|s| !s.is_empty())
                        {
                            continue;
                        }
                    }
                }
            }
            let Some(raw) = node.get_attribute("src").map(str::trim) else {
                continue;
            };
            if raw.is_empty()
                || raw.starts_with("data:")
                || raw.starts_with("blob:")
                || raw.starts_with("javascript:")
            {
                continue;
            }
            let resolved = match base_url.join(raw) {
                Ok(u) if matches!(u.scheme(), "http" | "https") => u.to_string(),
                _ => continue,
            };
            if !subresource_allowed(Some(doc_url), &resolved) {
                continue;
            }
            if blocked_urls
                .iter()
                .any(|pat| diting_net::url_pattern_matches(pat, &resolved))
            {
                continue;
            }
            if seen.insert((resolved.clone(), rt)) {
                out.push((resolved, rt));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "current_thread")]
    async fn round31_expand_css_imports_preserves_order_and_breaks_cycles() {
        let doc_url = Url::parse("https://example.test/page").unwrap();
        let transport = SubresourceTransport {
            client: Arc::new(diting_net::HttpClient::new()),
            callbacks: Arc::new(diting_net::CallbackRegistry::new()),
        };
        let css = r#"@import "data:text/css,.first{color:red}";
@import "data:text/css,.second{color:blue}" screen;
body { margin: 0; }"#;
        let visited = HashSet::new();
        let ctx = CssImportContext::new(
            doc_url.clone(),
            false,
            transport,
            2000,
            Arc::from([]),
            None,
            None,
        );
        let expanded =
            expand_css_imports(css, &doc_url, "utf-8", &ctx, 0, &visited, true, true).await;
        let first_idx = expanded.find(".first{color:red}").expect("first import");
        let second_idx = expanded
            .find("@media screen {\n.second{color:blue}\n}")
            .expect("second media import");
        let body_idx = expanded.find("body { margin: 0; }").expect("body rule");
        assert!(
            first_idx < second_idx && second_idx < body_idx,
            "{expanded}"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn round59_expand_css_imports_enforces_csp_and_global_caps() {
        let doc_url = Url::parse("https://example.test/page").unwrap();
        let transport = SubresourceTransport {
            client: Arc::new(diting_net::HttpClient::new()),
            callbacks: Arc::new(diting_net::CallbackRegistry::new()),
        };
        let mut csp = diting_js::security::CspPolicyList::default();
        csp.add_header_value("style-src 'self'");
        let css = r#"@import "data:text/css,.blocked{color:red}";
body { color: green; }"#;
        let visited = HashSet::new();
        let ctx = CssImportContext::new(
            doc_url.clone(),
            false,
            transport,
            2000,
            Arc::from([]),
            Some(Arc::new(csp)),
            None,
        );
        let expanded =
            expand_css_imports(css, &doc_url, "utf-8", &ctx, 0, &visited, true, true).await;
        assert!(
            !expanded.contains(".blocked"),
            "CSP style-src 'self' must block data: @import: {expanded}"
        );
        assert!(expanded.contains("body { color: green; }"));

        // Oversized data URI must be rejected cleanly before allocation blowup.
        let huge = format!(
            "data:text/plain;base64,{}",
            "A".repeat(MAX_DATA_URI_BYTES * 2 + 8)
        );
        assert!(decode_data_uri(&huge).is_none());
    }
}
