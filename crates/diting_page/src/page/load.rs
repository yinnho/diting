//! What a page is allowed to load, and how a `data:` URI becomes bytes.
//!
//! Navigation and script loading both use this. `http`/`https`/`data` are
//! allowed; `file` only when the page itself came from `file:`.

use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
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
    if !uri
        .as_bytes()
        .get(..5)
        .is_some_and(|p| p.eq_ignore_ascii_case(b"data:"))
    {
        return None;
    }
    let rest = &uri[5..];
    let comma = rest.find(',')?;
    let meta = &rest[..comma];
    let payload = &rest[comma + 1..];
    if meta.split(';').any(|t| t.eq_ignore_ascii_case("base64")) {
        // Base64 expands 3 raw bytes to 4 chars; cap raw payload length before
        // filtering/allocating so huge data URIs cannot OOM the process.
        if payload.len() > MAX_DATA_URI_BYTES.saturating_mul(2) {
            return None;
        }
        let cleaned: String = payload.chars().filter(|c| !c.is_whitespace()).collect();
        if cleaned.len() / 4 * 3 > MAX_DATA_URI_BYTES {
            return None;
        }
        let decoded = BASE64.decode(cleaned).ok()?;
        (decoded.len() <= MAX_DATA_URI_BYTES).then_some(decoded)
    } else {
        if payload.len() > MAX_DATA_URI_BYTES.saturating_mul(3) {
            return None;
        }
        let decoded = diting_env::percent_decode_bytes(payload);
        (decoded.len() <= MAX_DATA_URI_BYTES).then_some(decoded)
    }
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
const MAX_TOTAL_CSS_IMPORTS: usize = 64;
const MAX_EXPANDED_CSS_BYTES: usize = 16 * 1024 * 1024;
const MAX_CONCURRENT_CSS_IMPORTS: usize = 16;

/// Shared document-wide policy & resource budget across recursive CSS `@import`
/// expansion trees: enforces CSP `style-src`, caps total fetches across the
/// whole tree (preventing 16^3 = 4,096 fan-out amplification), bounds concurrent
/// network streams, and caps total expanded CSS bytes.
pub(super) struct CssImportContext<'a> {
    pub(super) doc_url: &'a Url,
    pub(super) is_quirks: bool,
    pub(super) transport: &'a SubresourceTransport,
    pub(super) budget_ms: u64,
    pub(super) blocked_urls: &'a [String],
    pub(super) doc_csp: Option<&'a diting_js::security::CspPolicyList>,
    pub(super) imported_log: Option<&'a ImportedCssLog>,
    pub(super) import_count: Arc<AtomicUsize>,
    pub(super) expanded_bytes: Arc<AtomicUsize>,
    pub(super) sem: Arc<tokio::sync::Semaphore>,
}

impl<'a> CssImportContext<'a> {
    pub(super) fn new(
        doc_url: &'a Url,
        is_quirks: bool,
        transport: &'a SubresourceTransport,
        budget_ms: u64,
        blocked_urls: &'a [String],
        doc_csp: Option<&'a diting_js::security::CspPolicyList>,
        imported_log: Option<&'a ImportedCssLog>,
    ) -> Self {
        Self {
            doc_url,
            is_quirks,
            transport,
            budget_ms,
            blocked_urls,
            doc_csp,
            imported_log,
            import_count: Arc::new(AtomicUsize::new(0)),
            expanded_bytes: Arc::new(AtomicUsize::new(0)),
            sem: Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_CSS_IMPORTS)),
        }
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

/// Resolve and inline leading CSS `@import` rules (up to depth 3) per CSS
/// Cascade L4 §6.2, honoring `@charset` / parent encoding fallback, media
/// query wrappers, cycle detection, and the WHATWG stylesheet MIME/status gate.
/// Sibling `@import` fetches run concurrently while splicing back in exact
pub(super) type ImportedCssLog =
    std::sync::Arc<std::sync::Mutex<Vec<(String, Response, f64, f64)>>>;

fn tao_allows_origin(tao: &str, origin: &str) -> bool {
    let valid_origin = !origin.is_empty() && origin != "null";
    for raw in tao.split(',') {
        let tok = raw.trim_matches(|c: char| matches!(c, ' ' | '\t'));
        if tok == "*" || (valid_origin && tok == origin) {
            return true;
        }
    }
    false
}

/// Build an expanded [`diting_js::ops::ResourceTimingRecord`] from a real
/// subresource [`Response`] with full TAO, sizes, content-type/encoding,
/// redirect timing, protocol, and Server-Timing metadata.
#[allow(clippy::too_many_arguments)]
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

/// Boot parser-discovered subresources (`<img>`/`<picture><source>`/`srcset`,
/// `<input type="image">`, `<audio>`, `<video>`/`poster`, `<embed>`, `<object>`,
/// `<svg><image>`) alongside iframe boot, honoring `loading="lazy"`,
/// `__diting_checkElementCsp`, and Resource Timing `initiatorType`.
pub(super) const PARSER_SUBRESOURCE_BOOT_JS: &str = r#"(function(){
  if (!location || (location.protocol !== 'http:' && location.protocol !== 'https:')) return;
  if (!globalThis._OPS || typeof globalThis._OPS.op_fetch_url !== 'function') return;
  var pageOrigin = location.origin || '';
  var baseHref = (document && document.baseURI) || location.href;
  function resolveU(raw) {
    if (!raw) return '';
    var s = String(raw).trim();
    if (!s || /^(?:javascript:|about:)/i.test(s)) return '';
    try {
      var u = new URL(s, baseHref);
      if (u.protocol === 'javascript:' || u.protocol === 'about:') return '';
      return u.href;
    } catch (_) { return ''; }
  }
  function firstSrcsetUrl(srcset) {
    if (!srcset) return '';
    var parts = String(srcset).split(',');
    for (var i = 0; i < parts.length; i++) {
      var tok = parts[i].trim().split(/\s+/)[0];
      if (tok) return tok;
    }
    return '';
  }
  function pickImgUrl(img) {
    var parent = img.parentNode;
    if (parent && parent.tagName && String(parent.tagName).toLowerCase() === 'picture') {
      var ch = parent.children || [];
      for (var i = 0; i < ch.length; i++) {
        var c = ch[i];
        if (c === img) break;
        if (!c.tagName || String(c.tagName).toLowerCase() !== 'source') continue;
        var m = c.getAttribute('media');
        if (m && m.trim() && typeof window.matchMedia === 'function') {
          try { if (!window.matchMedia(m).matches) continue; } catch (_) {}
        }
        var u = firstSrcsetUrl(c.getAttribute('srcset'));
        if (u) return u;
      }
    }
    var ss = firstSrcsetUrl(img.getAttribute('srcset'));
    if (ss) return ss;
    return img.getAttribute('src') || '';
  }
  var items = [];
  var rq = [document], seen = new Set();
  while (rq.length && seen.size < 128 && items.length < 64) {
    var root = rq.shift();
    if (!root || !root.querySelectorAll || seen.has(root)) continue;
    seen.add(root);
    var all = root.querySelectorAll(globalThis.__diting_subresNoShadow ? 'img,input[type="image"],audio,video,track,embed,object,image' : '*');
    for (var j = 0; j < all.length && j < 4000 && items.length < 64; j++) {
      var el = all[j];
      var sr = el._shadowRoot || el.shadowRoot;
      if (sr && !seen.has(sr)) rq.push(sr);
      if (el._ditingRtBooted) continue;
      var tag = el.tagName ? String(el.tagName).toLowerCase() : '';
      var ns = el.namespaceURI || '';
      if (tag === 'img' && ns !== 'http://www.w3.org/2000/svg') {
        var loading = (el.getAttribute('loading') || '').trim().toLowerCase();
        if (loading === 'lazy') continue;
        var u1 = resolveU(pickImgUrl(el));
        if (u1) items.push({ el: el, url: u1, init: 'img', csp: 'img', rt: 'Image', dest: 'image', isImg: true });
      } else if (tag === 'input' && (el.getAttribute('type') || '').trim().toLowerCase() === 'image') {
        var u2 = resolveU(el.getAttribute('src'));
        if (u2) items.push({ el: el, url: u2, init: 'input', csp: 'img', rt: 'Image', dest: 'image' });
      } else if (tag === 'audio') {
        var au = el.getAttribute('src');
        var asrc = null;
        if (!au) {
          asrc = el.querySelector && el.querySelector('source[src]');
          if (asrc && !asrc._ditingRtBooted) au = asrc.getAttribute('src');
        }
        var u3 = resolveU(au);
        if (u3) items.push({ el: el, errTarget: (!el.getAttribute('src') && asrc) ? asrc : el, url: u3, init: 'audio', csp: 'media', rt: 'Media', dest: 'audio', isMedia: true });
      } else if (tag === 'video') {
        var pu = resolveU(el.getAttribute('poster'));
        if (pu) items.push({ el: el, url: pu, init: 'video', csp: 'img', rt: 'Image', dest: 'image', isPoster: true });
        var vu = el.getAttribute('src');
        var vsrc = null;
        if (!vu) {
          vsrc = el.querySelector && el.querySelector('source[src]');
          if (vsrc && !vsrc._ditingRtBooted) vu = vsrc.getAttribute('src');
        }
        var u4 = resolveU(vu);
        if (u4) {
          var vPreload = (el.getAttribute('preload') || '').trim().toLowerCase();
          var vHasHandler = el.hasAttribute('onloadeddata') || el.hasAttribute('oncanplay') || el.hasAttribute('onloadedmetadata') || el.hasAttribute('onerror') || typeof el.onloadeddata === 'function' || typeof el.onerror === 'function' || (vsrc && (vsrc.hasAttribute('onerror') || typeof vsrc.onerror === 'function'));
          var vAutoFetch = el.hasAttribute('autoplay') || vPreload === 'auto' || vHasHandler;
          items.push({ el: el, errTarget: (!el.getAttribute('src') && vsrc) ? vsrc : el, url: u4, init: 'video', csp: 'media', rt: 'Media', dest: 'video', isMedia: true, cspOnly: !vAutoFetch });
        }
      } else if (tag === 'track') {
        var tu = resolveU(el.getAttribute('src'));
        if (tu) items.push({ el: el, errTarget: el, url: tu, init: 'track', csp: 'media', rt: 'Other', dest: 'track', isTrack: true });
      } else if (tag === 'embed') {
        var u5 = resolveU(el.getAttribute('src'));
        if (u5) items.push({ el: el, url: u5, init: 'embed', csp: 'object', rt: 'Other', dest: 'embed' });
      } else if (tag === 'object') {
        var u6 = resolveU(el.getAttribute('data'));
        if (u6) items.push({ el: el, url: u6, init: 'object', csp: 'object', rt: 'Other', dest: 'object' });
      } else if (tag === 'image' && ns === 'http://www.w3.org/2000/svg') {
        var su = el.getAttribute('href') || el.getAttribute('xlink:href');
        var u7 = resolveU(su);
        if (u7) items.push({ el: el, url: u7, init: 'image', csp: 'img', rt: 'Image', dest: 'image' });
      }
    }
  }
  for (var k = 0; k < items.length; k++) {
    (function(it){
      it.el._ditingRtBooted = true;
      var errTgt = it.errTarget || it.el;
      if (errTgt !== it.el) errTgt._ditingRtBooted = true;
      if (typeof globalThis.__diting_checkElementCsp === 'function') {
        var okCsp = true;
        try { okCsp = !!globalThis.__diting_checkElementCsp(it.csp, it.url); } catch (_) {}
        if (!okCsp) {
          if (!it.isPoster) {
            Promise.resolve().then(function(){
              try { errTgt.dispatchEvent(new Event('error')); } catch (_) {}
            });
          }
          return;
        }
      }
      if (it.cspOnly) return;
      if (/^(?:data:|blob:)/i.test(it.url)) {
        if (it.isImg && globalThis.__diting_imgState) {
          var st0 = globalThis.__diting_imgState.get(it.el);
          if (st0) st0.complete = true;
        }
        if (!it.isPoster) {
          var ev0 = it.isMedia ? 'loadeddata' : 'load';
          Promise.resolve().then(function(){
            try { it.el.dispatchEvent(new Event(ev0)); } catch (_) {}
          });
        }
        return;
      }
      if (!/^https?:/i.test(it.url)) return;
      var co = it.el.getAttribute ? it.el.getAttribute('crossorigin') : null;
      var isCors = co !== null && co !== undefined;
      var mode = isCors ? 'cors' : 'no-cors';
      var cred = isCors ? (String(co).trim().toLowerCase() === 'use-credentials' ? 'include' : 'same-origin') : 'include';
      var hdr = JSON.stringify({ __diting_resource_type: it.rt, 'Sec-Fetch-Dest': it.dest });
      var t0 = (globalThis.performance && typeof performance.now === 'function') ? performance.now() : 0;
      Promise.resolve().then(function(){
        return globalThis._OPS.op_fetch_url(it.url, 'GET', hdr, '', pageOrigin, mode, cred, '\0about:client');
      }).then(function(raw){
        var parsed = null;
        try { parsed = typeof raw === 'string' ? JSON.parse(raw) : raw; } catch (_) {}
        if (parsed && parsed.url && parsed.url !== it.url && typeof globalThis.__diting_checkElementCsp === 'function') {
          var rOk = true;
          try { rOk = !!globalThis.__diting_checkElementCsp(it.csp + ':redirect', parsed.url); } catch (_) {}
          if (!rOk) {
            if (!it.isPoster) {
              try { errTgt.dispatchEvent(new Event('error')); } catch (_) {}
            }
            return;
          }
        }
        var ok = parsed && parsed.status >= 200 && parsed.status <= 299;
        if (parsed && !isCors) {
          try {
            if (new URL(it.url).origin !== pageOrigin) parsed.isOpaqueNoCors = true;
          } catch (_) {}
        }
        if (typeof globalThis.__recordFetchTiming === 'function') {
          try { globalThis.__recordFetchTiming(t0, it.url, it.init, parsed); } catch (_) {}
        }
        if (it.isImg && globalThis.__diting_imgState) {
          var st = globalThis.__diting_imgState.get(it.el);
          if (st) {
            st.complete = !!ok;
            if (ok && parsed && parsed.bodyBase64 && typeof globalThis._OPS.op_image_info === 'function') {
              try {
                var info = JSON.parse(globalThis._OPS.op_image_info(parsed.bodyBase64));
                if (info && info.width > 0) {
                  st.naturalWidth = info.width;
                  st.naturalHeight = info.height || 0;
                }
              } catch (_) {}
            }
          }
        }
        if (!it.isPoster) {
          if (ok) {
            var evName = it.isMedia ? 'loadeddata' : 'load';
            try { it.el.dispatchEvent(new Event(evName)); } catch (_) {}
          } else {
            try { errTgt.dispatchEvent(new Event('error')); } catch (_) {}
          }
        }
      }, function(){
        if (!it.isPoster) {
          try { errTgt.dispatchEvent(new Event('error')); } catch (_) {}
        }
      });
    })(items[k]);
  }
})();"#;

/// cascade source order.
pub(super) fn expand_css_imports<'a>(
    css: &'a str,
    base_url: &'a Url,
    parent_encoding: &'a str,
    ctx: &'a CssImportContext<'a>,
    depth: usize,
    visited: &'a HashSet<String>,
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
                if !subresource_allowed(Some(ctx.doc_url), &resolved_str)
                    || ctx
                        .blocked_urls
                        .iter()
                        .any(|pat| diting_net::url_pattern_matches(pat, &resolved_str))
                    || visited.contains(&resolved_str)
                {
                    continue;
                }
                if let Some(csp) = ctx.doc_csp {
                    if !csp.is_empty()
                        && !csp.allows_external_style(Some(ctx.doc_url), &resolved, None)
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
            let fetched_sheet: Option<(String, &'static str, Url)> = if resolved.scheme() == "data"
            {
                decode_data_uri(resolved_str).map(|bytes| {
                    let ct = resolved_str
                        .strip_prefix("data:")
                        .and_then(|s| s.split(',').next());
                    let (decoded, enc) =
                        diting_net::decode_css_stylesheet(&bytes, ct, Some(parent_encoding));
                    (decoded, enc, base_url.clone())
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
                        if let Some(log) = ctx.imported_log {
                            if let Ok(mut guard) = log.lock() {
                                guard.push((
                                    resolved_str.clone(),
                                    resp.clone(),
                                    imp_start_ms,
                                    imp_dur_ms,
                                ));
                            }
                        }
                        if super::scripts_security::subresource_passes_corp_and_sri(
                            &resp,
                            Some(ctx.doc_url),
                            None,
                            None,
                        )
                        .is_ok()
                            && should_accept_stylesheet_response(&resp, ctx.doc_url, ctx.is_quirks)
                        {
                            let (decoded, enc) = diting_net::decode_css_stylesheet(
                                &resp.body,
                                resp.content_type(),
                                Some(parent_encoding),
                            );
                            Some((decoded, enc, resp.url))
                        } else {
                            None
                        }
                    }
                    _ => None,
                }
            };
            let (child_css, child_enc, child_base) = fetched_sheet?;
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

/// Collect all HTML-namespace and SVG-namespace `<script>` elements in tree
/// order (supporting XML prefixes such as `<h:script>` and `<svg:script>`).
pub(super) fn collect_script_nodes(dom: &diting_dom::DomTree) -> Vec<diting_dom::NodeId> {
    const HTML_NS: &str = "http://www.w3.org/1999/xhtml";
    const SVG_NS: &str = "http://www.w3.org/2000/svg";
    let mut out = Vec::new();
    for nid in dom.descendants(dom.document()) {
        let is_script = dom
            .get_node(nid)
            .and_then(|n| {
                n.as_element()
                    .map(|e| &*e.local == "script" && (&*e.ns == HTML_NS || &*e.ns == SVG_NS))
            })
            .unwrap_or(false);
        if is_script {
            out.push(nid);
        }
    }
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

impl super::Page {
    /// Execute a document fetch through an explicit HTTP proxy (for CDP
    /// `Target.createBrowserContext({ proxyServer })`), handling 407 Proxy
    /// Authentication Required via `Fetch.authRequired` for both HTTP GET
    /// retries and HTTPS CONNECT tunnels.
    pub(super) async fn fetch_document_via_proxy(
        &self,
        proxy_url: &str,
        req_url: &Url,
        req_method: &diting_net::wire::Method,
        req_headers: Option<&std::collections::HashMap<String, String>>,
        intercept_row_id: &str,
    ) -> Result<Response, NetError> {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

        let proxy = Url::parse(proxy_url)
            .map_err(|e| NetError::Network(format!("invalid proxy url {proxy_url}: {e}")))?;
        if !matches!(proxy.scheme(), "http" | "https") {
            return Err(NetError::Network(format!(
                "unsupported proxy scheme in {proxy_url}"
            )));
        }
        if !matches!(req_url.scheme(), "http" | "https") {
            return Err(NetError::Network(format!(
                "unsupported request scheme for proxy fetch: {}",
                req_url.scheme()
            )));
        }
        let proxy_host = proxy
            .host_str()
            .ok_or_else(|| NetError::Network(format!("proxy missing host: {proxy_url}")))?
            .to_string();
        let proxy_port = proxy.port_or_known_default().unwrap_or(8080);

        async fn read_http_response(
            stream: &mut tokio::net::TcpStream,
            headers_only: bool,
        ) -> Result<(u16, std::collections::HashMap<String, String>, Vec<u8>), NetError> {
            let mut buf: Vec<u8> = Vec::new();
            let mut tmp = [0u8; 4096];
            let header_end = loop {
                let n = stream
                    .read(&mut tmp)
                    .await
                    .map_err(|e| NetError::Network(format!("proxy read error: {e}")))?;
                if n == 0 {
                    return Err(NetError::Network(
                        "proxy closed connection before headers".to_string(),
                    ));
                }
                buf.extend_from_slice(&tmp[..n]);
                if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    break pos;
                }
                if buf.len() > 65_536 {
                    return Err(NetError::Network("proxy headers too large".to_string()));
                }
            };
            let head_str = String::from_utf8_lossy(&buf[..header_end]);
            let mut lines = head_str.split("\r\n");
            let status_line = lines.next().unwrap_or("");
            let status: u16 = status_line
                .split_whitespace()
                .nth(1)
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
            let mut headers = std::collections::HashMap::new();
            let mut content_len: Option<usize> = None;
            for line in lines {
                if let Some((k, v)) = line.split_once(':') {
                    let kl = k.trim().to_ascii_lowercase();
                    let vv = v.trim().to_string();
                    if kl == "content-length" {
                        content_len = vv.parse::<usize>().ok();
                    }
                    headers.insert(kl, vv);
                }
            }
            const MAX_PROXY_BODY_BYTES: usize = 32 * 1024 * 1024;
            let mut body = buf[header_end + 4..].to_vec();
            if !headers_only {
                if let Some(expected) = content_len {
                    if expected > MAX_PROXY_BODY_BYTES {
                        return Err(NetError::Network(
                            "proxy response body too large".to_string(),
                        ));
                    }
                    while body.len() < expected {
                        let n = stream
                            .read(&mut tmp)
                            .await
                            .map_err(|e| NetError::Network(format!("proxy body read: {e}")))?;
                        if n == 0 {
                            break;
                        }
                        body.extend_from_slice(&tmp[..n]);
                        if body.len() > MAX_PROXY_BODY_BYTES {
                            return Err(NetError::Network(
                                "proxy response body too large".to_string(),
                            ));
                        }
                    }
                    body.truncate(expected);
                } else {
                    loop {
                        let n = stream
                            .read(&mut tmp)
                            .await
                            .map_err(|e| NetError::Network(format!("proxy body read: {e}")))?;
                        if n == 0 {
                            break;
                        }
                        body.extend_from_slice(&tmp[..n]);
                        if body.len() > MAX_PROXY_BODY_BYTES {
                            return Err(NetError::Network(
                                "proxy response body too large".to_string(),
                            ));
                        }
                    }
                }
            }
            Ok((status, headers, body))
        }

        let target_host = req_url.host_str().unwrap_or("");
        if target_host.is_empty() || target_host.bytes().any(|b| b <= 0x20 || b == 0x7f) {
            return Err(NetError::Network(format!(
                "invalid proxy target host in {req_url}"
            )));
        }
        let mut wire_url = req_url.clone();
        wire_url.set_fragment(None);
        let is_https = req_url.scheme().eq_ignore_ascii_case("https");
        let target_port =
            req_url
                .port_or_known_default()
                .unwrap_or(if is_https { 443 } else { 80 });
        let host_header = if req_url.port().is_some() {
            format!("{target_host}:{target_port}")
        } else {
            target_host.to_string()
        };

        let mut clean_req_headers: std::collections::HashMap<String, String> =
            std::collections::HashMap::new();
        clean_req_headers.insert("host".to_string(), host_header.clone());
        if let Ok(ua) = self.http_client.user_agent.try_read() {
            clean_req_headers.insert("user-agent".to_string(), ua.clone());
        }
        if let Some(ov) = req_headers {
            for (k, v) in ov {
                let kl = k.to_ascii_lowercase();
                if kl != "proxy-authorization" {
                    clean_req_headers.insert(kl, v.clone());
                }
            }
        }

        const PROXY_IO_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
        let mut proxy_auth_header: Option<String> = None;
        for attempt in 0..2 {
            let mut stream = tokio::time::timeout(
                PROXY_IO_TIMEOUT,
                tokio::net::TcpStream::connect((proxy_host.as_str(), proxy_port)),
            )
            .await
            .map_err(|_| NetError::Network("net::ERR_PROXY_CONNECTION_FAILED: timed out".into()))?
            .map_err(|e| NetError::Network(format!("net::ERR_PROXY_CONNECTION_FAILED: {e}")))?;
            let wire = if is_https {
                let authority = format!("{target_host}:{target_port}");
                let mut req = format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n");
                if let Some(ref auth) = proxy_auth_header {
                    req.push_str(&format!("Proxy-Authorization: {auth}\r\n"));
                }
                req.push_str("\r\n");
                req
            } else {
                let mut req = format!("{} {} HTTP/1.1\r\n", req_method.as_str(), wire_url.as_str());
                for (k, v) in &clean_req_headers {
                    if k.is_empty()
                        || !k.bytes().all(|b| b > 0x20 && b < 0x7f && b != b':')
                        || v.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0)
                    {
                        continue;
                    }
                    req.push_str(&format!("{k}: {v}\r\n"));
                }
                if let Some(ref auth) = proxy_auth_header {
                    req.push_str(&format!("Proxy-Authorization: {auth}\r\n"));
                }
                req.push_str("Connection: close\r\n\r\n");
                req
            };
            tokio::time::timeout(PROXY_IO_TIMEOUT, stream.write_all(wire.as_bytes()))
                .await
                .map_err(|_| NetError::Network("proxy write timed out".into()))?
                .map_err(|e| NetError::Network(format!("proxy write error: {e}")))?;
            let (status, resp_headers, body) =
                tokio::time::timeout(PROXY_IO_TIMEOUT, read_http_response(&mut stream, is_https))
                    .await
                    .map_err(|_| NetError::Network("proxy read timed out".into()))??;
            if status == 407 && attempt == 0 {
                if let Some(tx) = &self.intercept_tx {
                    let (resolver, rx) = tokio::sync::oneshot::channel();
                    let mut auth_headers = resp_headers.clone();
                    auth_headers.insert(
                        "x-diting-proxy-origin".to_string(),
                        proxy_url.trim_end_matches('/').to_string(),
                    );
                    let req = diting_js::ops::InterceptedRequest {
                        url: req_url.to_string(),
                        method: req_method.as_str().to_string(),
                        headers: clean_req_headers.clone(),
                        post_data: None,
                        resource_type: "Document".to_string(),
                        request_id: intercept_row_id.to_string(),
                        initial_url: None,
                        redirect_hops: Vec::new(),
                        response_status: Some(407),
                        response_headers: Some(auth_headers),
                        response_body: None,
                        resolver,
                    };
                    if tx.send(req).is_ok() {
                        let timeout_ms = diting_js::ops::INTERCEPT_RESOLUTION_TIMEOUT_MS
                            .load(std::sync::atomic::Ordering::Relaxed);
                        match tokio::time::timeout(
                            tokio::time::Duration::from_millis(timeout_ms),
                            rx,
                        )
                        .await
                        {
                            Ok(Ok(diting_js::ops::InterceptResolution::Auth {
                                username,
                                password,
                                cancel: false,
                            })) if username.is_some() || password.is_some() => {
                                let creds = format!(
                                    "{}:{}",
                                    username.unwrap_or_default(),
                                    password.unwrap_or_default()
                                );
                                proxy_auth_header =
                                    Some(format!("Basic {}", BASE64.encode(creds.as_bytes())));
                                continue;
                            }
                            Ok(Ok(diting_js::ops::InterceptResolution::Auth {
                                cancel: true,
                                ..
                            })) => {
                                let tag = if is_https {
                                    "proxy_connect_407"
                                } else {
                                    "proxy_407"
                                };
                                return Err(NetError::Network(format!(
                                    "net::ERR_HTTP_RESPONSE_CODE_FAILURE ({tag})"
                                )));
                            }
                            _ => {}
                        }
                    }
                }
                if is_https {
                    return Err(NetError::Network(
                        "net::ERR_HTTP_RESPONSE_CODE_FAILURE (proxy_connect_407)".to_string(),
                    ));
                }
            }
            if is_https {
                return Err(NetError::Network(
                    "net::ERR_HTTP_RESPONSE_CODE_FAILURE (proxy_connect_407)".to_string(),
                ));
            }
            return Ok(Response {
                url: req_url.clone(),
                status,
                headers: resp_headers,
                body,
                redirected_from: Vec::new(),
                redirect_hops: Vec::new(),
                request_headers: clean_req_headers,
                from_cache: false,
                via_proxy: true,
            });
        }
        Err(NetError::Network(
            "net::ERR_HTTP_RESPONSE_CODE_FAILURE".to_string(),
        ))
    }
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
        let ctx = CssImportContext::new(&doc_url, false, &transport, 2000, &[], None, None);
        let expanded = expand_css_imports(css, &doc_url, "utf-8", &ctx, 0, &visited).await;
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
        let ctx = CssImportContext::new(&doc_url, false, &transport, 2000, &[], Some(&csp), None);
        let expanded = expand_css_imports(css, &doc_url, "utf-8", &ctx, 0, &visited).await;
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
