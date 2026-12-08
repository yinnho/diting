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
    let mut sync_classic = Vec::new();
    let mut defer_classic = Vec::new();
    let mut non_async_module = Vec::new();
    let mut async_scripts = Vec::new();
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
        // Prioritize by execution phase (HTML §4.12.1.1) so parser-blocking
        // and deferred classic scripts claim shared HTTP/2 semaphore permits
        // ahead of dozens of deferred module chunks or async scripts.
        let has_async = node.get_attribute("async").is_some();
        let has_defer = node.get_attribute("defer").is_some();
        let bucket = if has_async {
            &mut async_scripts
        } else if is_module {
            &mut non_async_module
        } else if has_defer {
            &mut defer_classic
        } else {
            &mut sync_classic
        };
        bucket.push((full_url, rt));
    }
    let mut seen: HashSet<(String, ResourceType)> = HashSet::new();
    let mut out = Vec::new();
    for entry in sync_classic
        .into_iter()
        .chain(defer_classic)
        .chain(non_async_module)
        .chain(async_scripts)
    {
        if seen.insert(entry.clone()) {
            out.push(entry);
        }
    }
    // Also include `<link rel="modulepreload" href="...">` hints (capped at 128,
    // matching `scripts.rs::MAX_MODULEPRELOAD_HINTS`) so Vite/Nuxt/SvelteKit/Astro/
    // GitHub ESM chunks start downloading at t=0 on the warm HTTP/2 connection
    // alongside stylesheets.
    const MAX_PRELOAD_HINTS: usize = 128;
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
    // Also preload static `import` entrypoints inside inline `<script type="module">`
    // tags resolved against `<script type="importmap">` (HTML §4.12.1.1 — e.g.
    // Rails `importmap-rails` `<script type="module">import "application"</script>`).
    for (full_url, rt) in
        collect_inline_module_import_urls(dom, page_url, sheet_base.or(page_url), &blocked)
    {
        if seen.insert((full_url.clone(), rt)) {
            out.push((full_url, rt));
        }
    }
    out
}

/// Parse and merge all inline `<script type="importmap">` declarations in the
/// document (HTML §4.12.1.1) so both inline-module preload hints and recursive
/// background ES module preloading can resolve bare specifiers before V8 runs.
pub(super) fn extract_document_import_map(
    dom: &DomTree,
    doc_base: Option<&Url>,
) -> Arc<diting_js::ImportMap> {
    let mut import_map = diting_js::ImportMap::default();
    let Some(base_str) = doc_base.map(Url::as_str) else {
        return Arc::new(import_map);
    };
    for nid in dom.query_selector_all("script").unwrap_or_default() {
        let Some(node) = dom.get_node(nid) else {
            continue;
        };
        if node.get_attribute("src").is_some() {
            continue;
        }
        let classified = diting_js::module_loader::classify_script_attributes(
            node.get_attribute("type"),
            node.get_attribute("language"),
            node.get_attribute("for"),
            node.get_attribute("event"),
        );
        if classified == "importmap" {
            let raw = dom.text_content(nid);
            if let Ok(parsed) = diting_js::ImportMap::parse(&raw, base_str) {
                import_map.merge(parsed);
            }
        }
    }
    Arc::new(import_map)
}

/// Collect resolved HTTP(S) URLs for top-level static `import`/`export ... from`
/// specifiers inside inline `<script type="module">` blocks, resolving bare
/// specifiers through the document's `<script type="importmap">` declarations.
pub(super) fn collect_inline_module_import_urls(
    dom: &DomTree,
    page_url: Option<&Url>,
    doc_base: Option<&Url>,
    blocked: impl Fn(&str) -> bool,
) -> Vec<(String, ResourceType)> {
    const MAX_INLINE_MODULE_HINTS: usize = 64;
    let Some(base) = doc_base.or(page_url) else {
        return Vec::new();
    };
    let import_map = extract_document_import_map(dom, Some(base));
    let scripts = dom.query_selector_all("script").unwrap_or_default();
    let mut inline_modules: Vec<(String, Option<String>)> = Vec::new();
    for nid in scripts {
        let Some(node) = dom.get_node(nid) else {
            continue;
        };
        if node.get_attribute("src").is_some() {
            continue;
        }
        let classified = diting_js::module_loader::classify_script_attributes(
            node.get_attribute("type"),
            node.get_attribute("language"),
            node.get_attribute("for"),
            node.get_attribute("event"),
        );
        if classified == "module" {
            let raw = dom.text_content(nid);
            if !raw.trim().is_empty() {
                inline_modules.push((raw, node.get_attribute("crossorigin").map(str::to_string)));
            }
        }
    }
    if inline_modules.is_empty() {
        return Vec::new();
    }
    let mut seen: HashSet<(String, ResourceType)> = HashSet::new();
    let mut out = Vec::new();
    for (code, crossorigin) in inline_modules {
        let rt = ResourceType::for_script(true, crossorigin.as_deref());
        for spec in extract_static_module_specifiers(&code) {
            if out.len() >= MAX_INLINE_MODULE_HINTS {
                return out;
            }
            let Ok(resolved) = import_map.resolve_readonly(&spec, base) else {
                continue;
            };
            let scheme = resolved.scheme();
            if scheme != "http" && scheme != "https" {
                continue;
            }
            let full_url = resolved.to_string();
            if !subresource_allowed(page_url, &full_url) || blocked(&full_url) {
                continue;
            }
            if seen.insert((full_url.clone(), rt)) {
                out.push((full_url, rt));
            }
        }
    }
    out
}

fn is_js_ident_continue(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
}

fn skip_js_ws_and_comments(src: &[u8], mut i: usize) -> usize {
    while i < src.len() {
        if src[i].is_ascii_whitespace() {
            i += 1;
        } else if i + 1 < src.len() && src[i] == b'/' && src[i + 1] == b'/' {
            i += 2;
            while i < src.len() && src[i] != b'\n' && src[i] != b'\r' {
                i += 1;
            }
        } else if i + 1 < src.len() && src[i] == b'/' && src[i + 1] == b'*' {
            i += 2;
            while i + 1 < src.len() && !(src[i] == b'*' && src[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(src.len());
        } else {
            break;
        }
    }
    i
}

fn read_js_string_literal(src: &str, start: usize) -> Option<(String, usize)> {
    let b = src.as_bytes();
    if start >= b.len() || (b[start] != b'"' && b[start] != b'\'') {
        return None;
    }
    let quote = b[start];
    let mut i = start + 1;
    let mut out = String::new();
    while i < b.len() {
        let ch = b[i];
        if ch == b'\\' && i + 1 < b.len() {
            let next = b[i + 1];
            match next {
                b'\\' | b'"' | b'\'' => out.push(next as char),
                b'n' => out.push('\n'),
                b'r' => out.push('\r'),
                b't' => out.push('\t'),
                _ => out.push(next as char),
            }
            i += 2;
            continue;
        }
        if ch == quote {
            return Some((out, i + 1));
        }
        if ch == b'\n' || ch == b'\r' {
            return None;
        }
        let s = &src[i..];
        let c = s.chars().next()?;
        out.push(c);
        i += c.len_utf8();
    }
    None
}

fn skip_js_template_literal(src: &[u8], start: usize) -> usize {
    let mut i = start + 1;
    while i < src.len() {
        if src[i] == b'\\' {
            i = (i + 2).min(src.len());
            continue;
        }
        if src[i] == b'`' {
            return i + 1;
        }
        i += 1;
    }
    src.len()
}

/// Lightweight lexical scanner for top-level static ESM `import`/`export ... from`
/// module specifiers inside inline `<script type="module">` blocks. Skips comments,
/// string literals, template literals, dynamic `import(...)`, and `import.meta`.
pub(super) fn extract_static_module_specifiers(source: &str) -> Vec<String> {
    const MAX_SPECS: usize = 128;
    let b = source.as_bytes();
    let mut out = Vec::new();
    let mut i = 0usize;
    let mut prev_non_ws: u8 = 0;

    while i < b.len() && out.len() < MAX_SPECS {
        let next_i = skip_js_ws_and_comments(b, i);
        i = next_i;
        if i >= b.len() {
            break;
        }
        let c = b[i];
        if c == b'"' || c == b'\'' {
            if let Some((_, end)) = read_js_string_literal(source, i) {
                i = end;
            } else {
                i += 1;
            }
            prev_non_ws = c;
            continue;
        }
        if c == b'`' {
            i = skip_js_template_literal(b, i);
            prev_non_ws = b'`';
            continue;
        }
        if c.is_ascii_alphabetic() || c == b'_' || c == b'$' {
            let word_start = i;
            i += 1;
            while i < b.len() && is_js_ident_continue(b[i]) {
                i += 1;
            }
            let word = &source[word_start..i];
            if prev_non_ws != b'.' && (word == "import" || word == "export") {
                let mut cur = skip_js_ws_and_comments(b, i);
                if cur < b.len() {
                    if word == "import" && (b[cur] == b'"' || b[cur] == b'\'') {
                        if let Some((spec, end)) = read_js_string_literal(source, cur) {
                            if !spec.is_empty() {
                                out.push(spec);
                            }
                            i = end;
                            prev_non_ws = b'"';
                            continue;
                        }
                    } else if word == "import" && (b[cur] == b'(' || b[cur] == b'.') {
                        prev_non_ws = b't';
                        continue;
                    } else {
                        // Scan `import <bindings> from "spec"` or `export <bindings> from "spec"`.
                        let mut brace_depth = 0usize;
                        let mut scanned = 0usize;
                        while cur < b.len() && scanned < 1024 {
                            cur = skip_js_ws_and_comments(b, cur);
                            if cur >= b.len() {
                                break;
                            }
                            let ch = b[cur];
                            match ch {
                                b';' | b'=' | b'(' | b')' => break,
                                b'{' => {
                                    brace_depth += 1;
                                    if brace_depth > 1 {
                                        break;
                                    }
                                    cur += 1;
                                }
                                b'}' => {
                                    if brace_depth == 0 {
                                        break;
                                    }
                                    brace_depth -= 1;
                                    cur += 1;
                                }
                                b'"' | b'\'' => {
                                    if let Some((_, end)) = read_js_string_literal(source, cur) {
                                        cur = end;
                                    } else {
                                        break;
                                    }
                                }
                                _ if ch.is_ascii_alphabetic() || ch == b'_' || ch == b'$' => {
                                    let ws = cur;
                                    cur += 1;
                                    while cur < b.len() && is_js_ident_continue(b[cur]) {
                                        cur += 1;
                                    }
                                    let kw = &source[ws..cur];
                                    if brace_depth == 0 && kw == "from" {
                                        let after_from = skip_js_ws_and_comments(b, cur);
                                        if let Some((spec, end)) =
                                            read_js_string_literal(source, after_from)
                                        {
                                            if !spec.is_empty() {
                                                out.push(spec);
                                            }
                                            i = end;
                                            prev_non_ws = b'"';
                                        }
                                        break;
                                    }
                                    if brace_depth == 0
                                        && matches!(
                                            kw,
                                            "function"
                                                | "class"
                                                | "const"
                                                | "let"
                                                | "var"
                                                | "default"
                                                | "async"
                                        )
                                    {
                                        break;
                                    }
                                }
                                _ => cur += 1,
                            }
                            scanned += 1;
                        }
                        if prev_non_ws == b'"' {
                            continue;
                        }
                    }
                }
            }
            prev_non_ws = b'a';
            continue;
        }
        prev_non_ws = c;
        i += 1;
    }
    out
}

/// Outcome of a background `<script src>` / `<link rel="modulepreload">` prefetch.
/// Separating terminal network failures from task cancellation keeps
/// `execute_scripts` from re-fetching a dead/timed-out URL a second time.
pub(super) enum PreloadOutcome {
    Ok(Box<Response>, f64),
    Failed(String),
    Aborted,
}

/// Handle to a background `<script src>` prefetch spawned alongside CSS fetches.
/// Aborts the background task on drop so timed-out navigations never leak tasks.
pub(super) struct PreloadedScript {
    handle: Option<tokio::task::JoinHandle<PreloadOutcome>>,
    started: Arc<std::sync::atomic::AtomicBool>,
}

impl PreloadedScript {
    pub(super) fn started_flag(&self) -> Arc<std::sync::atomic::AtomicBool> {
        self.started.clone()
    }

    pub(super) async fn finish(mut self) -> PreloadOutcome {
        match self.handle.take() {
            Some(handle) => handle.await.unwrap_or(PreloadOutcome::Aborted),
            None => PreloadOutcome::Aborted,
        }
    }
}

impl Drop for PreloadedScript {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            handle.abort();
        }
    }
}

/// A speculatively preloaded transitive ES module ready to seed into
/// `JsRuntime`'s module source cache before `preload_module_graphs`.
pub(super) struct PreloadedModuleEntry {
    pub(super) final_url: String,
    pub(super) content_type: String,
    pub(super) code: String,
}

struct PreloadedModuleGraphInner {
    page_url: Option<Url>,
    import_map: Arc<diting_js::ImportMap>,
    blocked_patterns: Arc<Vec<String>>,
    transport: SubresourceTransport,
    budget_ms: u64,
    sem: Arc<tokio::sync::Semaphore>,
    seen: std::sync::Mutex<HashSet<String>>,
    completed: std::sync::Mutex<HashMap<String, PreloadedModuleEntry>>,
    handles: std::sync::Mutex<Vec<tokio::task::JoinHandle<()>>>,
    aborted: std::sync::atomic::AtomicBool,
}

/// Bounded speculative background fetcher for transitive static ES module
/// imports discovered as root modules finish downloading alongside CSS.
/// Aborts all spawned tasks on drop or drain so cancelled navigations never
/// leak tasks or race with `preload_module_graphs`.
pub(super) struct PreloadedModuleGraph {
    inner: Arc<PreloadedModuleGraphInner>,
}

impl PreloadedModuleGraph {
    pub(super) fn new(
        page_url: Option<Url>,
        import_map: Arc<diting_js::ImportMap>,
        blocked_patterns: Vec<String>,
        transport: SubresourceTransport,
        budget_ms: u64,
        sem: Arc<tokio::sync::Semaphore>,
        initial_urls: impl IntoIterator<Item = String>,
    ) -> Self {
        let seen: HashSet<String> = initial_urls.into_iter().collect();
        Self {
            inner: Arc::new(PreloadedModuleGraphInner {
                page_url,
                import_map,
                blocked_patterns: Arc::new(blocked_patterns),
                transport,
                budget_ms,
                sem,
                seen: std::sync::Mutex::new(seen),
                completed: std::sync::Mutex::new(HashMap::new()),
                handles: std::sync::Mutex::new(Vec::new()),
                aborted: std::sync::atomic::AtomicBool::new(false),
            }),
        }
    }

    pub(super) fn drain_completed(&self) -> HashMap<String, PreloadedModuleEntry> {
        self.abort_all();
        self.inner
            .completed
            .lock()
            .map(|mut map| std::mem::take(&mut *map))
            .unwrap_or_default()
    }

    fn abort_all(&self) {
        self.inner
            .aborted
            .store(true, std::sync::atomic::Ordering::Release);
        if let Ok(mut handles) = self.inner.handles.lock() {
            for h in handles.drain(..) {
                h.abort();
            }
        }
    }
}

impl Drop for PreloadedModuleGraph {
    fn drop(&mut self) {
        self.abort_all();
    }
}

fn spawn_transitive_module_deps(
    inner: &Arc<PreloadedModuleGraphInner>,
    base_url: &Url,
    source: &str,
    depth: usize,
) {
    const MAX_DEPTH: usize = 8;
    const MAX_TRANSITIVE_MODULES: usize = 128;
    if depth >= MAX_DEPTH || inner.aborted.load(std::sync::atomic::Ordering::Acquire) {
        return;
    }
    let referrer = base_url.to_string();
    for spec in extract_static_module_specifiers(source) {
        let Ok(resolved) = inner.import_map.resolve_readonly(&spec, base_url) else {
            continue;
        };
        if !matches!(resolved.scheme(), "http" | "https") {
            continue;
        }
        let full_url = resolved.to_string();
        if !subresource_allowed(inner.page_url.as_ref(), &full_url)
            || inner
                .blocked_patterns
                .iter()
                .any(|p| diting_net::url_pattern_matches(p, &full_url))
        {
            continue;
        }
        let allowed_new = inner
            .seen
            .lock()
            .map(|mut s| s.len() < MAX_TRANSITIVE_MODULES && s.insert(full_url.clone()))
            .unwrap_or(false);
        if !allowed_new {
            continue;
        }
        let inner_bg = inner.clone();
        let ref_bg = referrer.clone();
        let handle = tokio::spawn(async move {
            let Ok(_permit) = inner_bg.sem.clone().acquire_owned().await else {
                return;
            };
            if inner_bg.aborted.load(std::sync::atomic::Ordering::Acquire) {
                return;
            }
            let fetched = tokio::time::timeout(
                tokio::time::Duration::from_millis(inner_bg.budget_ms),
                inner_bg.transport.fetch(
                    &resolved,
                    ResourceType::ModuleScript,
                    Some(&ref_bg),
                    false,
                ),
            )
            .await;
            let Ok(Ok(resp)) = fetched else {
                return;
            };
            if inner_bg.aborted.load(std::sync::atomic::Ordering::Acquire)
                || !(200..=299).contains(&resp.status)
            {
                return;
            }
            let content_type = resp.content_type().unwrap_or("").to_string();
            if !diting_js::module_loader::is_javascript_mime_essence(&content_type) {
                return;
            }
            let code = diting_net::decode_non_html(&resp.body, resp.content_type());
            let final_url = resp.url.to_string();
            if let Ok(mut done) = inner_bg.completed.lock() {
                done.insert(
                    full_url,
                    PreloadedModuleEntry {
                        final_url: final_url.clone(),
                        content_type: content_type.clone(),
                        code: code.clone(),
                    },
                );
                if final_url != resolved.as_str() {
                    done.entry(final_url.clone())
                        .or_insert(PreloadedModuleEntry {
                            final_url,
                            content_type,
                            code: code.clone(),
                        });
                }
            }
            spawn_transitive_module_deps(&inner_bg, &resp.url, &code, depth + 1);
        });
        if let Ok(mut handles) = inner.handles.lock() {
            if inner.aborted.load(std::sync::atomic::Ordering::Acquire) {
                handle.abort();
            } else {
                handles.push(handle);
            }
        } else {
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
    module_graph: Option<&PreloadedModuleGraph>,
) -> HashMap<(String, ResourceType), PreloadedScript> {
    if urls.is_empty() || transport.callbacks.intercept_tx().is_some() {
        return HashMap::new();
    }
    let mut out = HashMap::with_capacity(urls.len());
    for (url_str, resource_type) in urls {
        let transport = transport.clone();
        let doc_referrer = doc_referrer.clone();
        let pre_permit = sem.clone().try_acquire_owned().ok();
        let sem = sem.clone();
        let graph_bg = if resource_type == ResourceType::ModuleScript {
            module_graph.map(|g| g.inner.clone())
        } else {
            None
        };
        let key = (url_str.clone(), resource_type);
        let started = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let started_bg = started.clone();
        let handle = tokio::spawn(async move {
            let _permit = match pre_permit {
                Some(p) => p,
                None => match sem.acquire_owned().await {
                    Ok(p) => p,
                    Err(_) => return PreloadOutcome::Aborted,
                },
            };
            let parsed = match Url::parse(&url_str) {
                Ok(u) => u,
                Err(e) => return PreloadOutcome::Failed(format!("invalid script URL: {e}")),
            };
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
                    if let Some(graph) = graph_bg {
                        if (200..=299).contains(&resp.status)
                            && diting_js::module_loader::is_javascript_mime_essence(
                                resp.content_type().unwrap_or(""),
                            )
                        {
                            let code = diting_net::decode_non_html(&resp.body, resp.content_type());
                            spawn_transitive_module_deps(&graph, &resp.url, &code, 0);
                        }
                    }
                    PreloadOutcome::Ok(Box::new(resp), dur_ms)
                }
                Ok(Err(e)) => PreloadOutcome::Failed(e.to_string()),
                Err(_) => PreloadOutcome::Failed(format!("preload timed out after {budget_ms}ms")),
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
/// Sibling `@import` fetches run concurrently while splicing back in exact
/// cascade source order.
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
    visited: &'a HashSet<String>,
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
                    || visited.contains(&resolved_str)
                {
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
                let fetched = tokio::time::timeout(
                    tokio::time::Duration::from_millis(budget_ms),
                    transport.fetch(
                        resolved,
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
            let (child_css, child_enc, child_base) = fetched_sheet?;
            let mut child_visited = visited.clone();
            child_visited.insert(resolved_str.clone());
            let expanded = expand_css_imports(
                &child_css,
                &child_base,
                child_enc,
                doc_url,
                is_quirks,
                transport,
                budget_ms,
                depth + 1,
                &child_visited,
                blocked_urls,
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
                        out.push_str(&expanded);
                        out.push('\n');
                    }
                }
            }
        }
        out
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round31_extract_static_module_specifiers_parses_esm_forms_and_ignores_non_static() {
        let src = r#"
            // import "commented-out"
            /* export * from "block-commented" */
            const s = 'import "in-single-quote"';
            const t = `import "in-template"`;
            import "application";
            import def, { foo as bar } from "./local.js";
            import * as ns from '@pkg/utils';
            export { x } from "../shared.mjs";
            export * from "./all.js";
            export const value = 1;
            const dyn = import("./dynamic.js");
            const meta = import.meta.url;
            obj.import("not-a-statement");
        "#;
        let specs = extract_static_module_specifiers(src);
        assert_eq!(
            specs,
            vec![
                "application".to_string(),
                "./local.js".to_string(),
                "@pkg/utils".to_string(),
                "../shared.mjs".to_string(),
                "./all.js".to_string(),
            ]
        );
    }

    #[test]
    fn round31_collect_preload_script_urls_resolves_inline_module_via_importmap() {
        let html = r#"<!doctype html><html><head>
            <script type="importmap">
            {
              "imports": {
                "application": "/assets/application-abc.js",
                "controllers/": "/assets/controllers/"
              }
            }
            </script>
            <script type="module">
              import "application";
              import { boot } from "controllers/stats_controller";
              import "./inline-helper.js";
            </script>
        </head><body></body></html>"#;
        let dom = diting_dom::parse_html(html);
        let page_url = Url::parse("https://example.test/stats").unwrap();
        let urls = collect_preload_script_urls(&dom, Some(&page_url), Some(&page_url), |_| false);
        let just_urls: Vec<&str> = urls.iter().map(|(u, _)| u.as_str()).collect();
        assert!(
            just_urls.contains(&"https://example.test/assets/application-abc.js"),
            "missing importmap bare entry: {just_urls:?}"
        );
        assert!(
            just_urls.contains(&"https://example.test/assets/controllers/stats_controller"),
            "missing importmap prefix entry: {just_urls:?}"
        );
        assert!(
            just_urls.contains(&"https://example.test/inline-helper.js"),
            "missing relative inline module import: {just_urls:?}"
        );
    }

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
        let expanded = expand_css_imports(
            css,
            &doc_url,
            "utf-8",
            &doc_url,
            false,
            &transport,
            2000,
            0,
            &visited,
            &[],
        )
        .await;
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

    #[test]
    fn round36_collect_preload_script_urls_prioritizes_by_execution_phase() {
        let html = r#"<!doctype html><html><head>
            <script async src="/async.js"></script>
            <script async src="/dup.js"></script>
            <script type="module" src="/mod1.js"></script>
            <link rel="modulepreload" href="/mp.js">
            <script defer src="/defer.js"></script>
            <script src="/sync.js"></script>
            <script src="/dup.js"></script>
            <script type="module" async src="/mod-async.js"></script>
        </head><body></body></html>"#;
        let dom = diting_dom::parse_html(html);
        let page_url = Url::parse("https://example.test/page").unwrap();
        let urls = collect_preload_script_urls(&dom, Some(&page_url), Some(&page_url), |_| false);
        let just_urls: Vec<&str> = urls.iter().map(|(u, _)| u.as_str()).collect();
        assert_eq!(
            just_urls,
            vec![
                "https://example.test/sync.js",
                "https://example.test/dup.js",
                "https://example.test/defer.js",
                "https://example.test/mod1.js",
                "https://example.test/async.js",
                "https://example.test/mod-async.js",
                "https://example.test/mp.js",
            ]
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn round36_failed_preload_reports_failed_not_aborted() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let dead_port = listener.local_addr().unwrap().port();
        drop(listener);
        let dead_url = format!("http://127.0.0.1:{dead_port}/dead.js");
        let transport = SubresourceTransport {
            client: Arc::new(diting_net::HttpClient::new()),
            callbacks: Arc::new(diting_net::CallbackRegistry::new()),
        };
        let sem = Arc::new(tokio::sync::Semaphore::new(4));
        let mut map = spawn_script_prefetches(
            vec![(dead_url.clone(), ResourceType::Script)],
            transport,
            None,
            2_000,
            sem,
            None,
        );
        let handle = map
            .remove(&(dead_url, ResourceType::Script))
            .expect("preload handle");
        let outcome = handle.finish().await;
        assert!(
            matches!(outcome, PreloadOutcome::Failed(_)),
            "expected PreloadOutcome::Failed so execute_scripts skips duplicate fetch"
        );
    }

    #[test]
    fn round37_preloaded_module_graph_recursively_prefetches_static_imports_via_importmap() {
        let _env_guard = crate::PRIVATE_NET_ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        std::env::set_var("DITING_ALLOW_PRIVATE_NETWORK", "1");

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let server = tokio::spawn(async move {
                loop {
                    let Ok((mut stream, _)) = listener.accept().await else {
                        break;
                    };
                    tokio::spawn(async move {
                        let mut buf = [0u8; 2048];
                        let n = stream.read(&mut buf).await.unwrap_or(0);
                        let req = String::from_utf8_lossy(&buf[..n]);
                        let path = req
                            .lines()
                            .next()
                            .and_then(|l| l.split_whitespace().nth(1))
                            .unwrap_or("/");
                        let body = match path {
                            "/app.js" => "import 'lib';",
                            "/lib-v1.js" => "export { helper } from './util.js';",
                            "/util.js" => "export const helper = 42;",
                            _ => "",
                        };
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\ncontent-type: application/javascript\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = stream.write_all(resp.as_bytes()).await;
                    });
                }
            });

            let page_url = Url::parse(&format!("http://127.0.0.1:{port}/")).unwrap();
            let html = r#"<!doctype html><html><head>
                <script type="importmap">{"imports":{"lib":"/lib-v1.js"}}</script>
                <script type="module" src="/app.js"></script>
            </head><body></body></html>"#;
            let dom = diting_dom::parse_html(html);
            let import_map = extract_document_import_map(&dom, Some(&page_url));
            let urls =
                collect_preload_script_urls(&dom, Some(&page_url), Some(&page_url), |_| false);
            let transport = SubresourceTransport {
                client: Arc::new(diting_net::HttpClient::new()),
                callbacks: Arc::new(diting_net::CallbackRegistry::new()),
            };
            let sem = Arc::new(tokio::sync::Semaphore::new(8));
            let graph = PreloadedModuleGraph::new(
                Some(page_url.clone()),
                import_map,
                Vec::new(),
                transport.clone(),
                5_000,
                sem.clone(),
                urls.iter().map(|(u, _)| u.clone()),
            );
            let mut map = spawn_script_prefetches(
                urls,
                transport,
                Some(page_url.to_string()),
                5_000,
                sem,
                Some(&graph),
            );
            let app_url = format!("http://127.0.0.1:{port}/app.js");
            let lib_url = format!("http://127.0.0.1:{port}/lib-v1.js");
            let util_url = format!("http://127.0.0.1:{port}/util.js");
            let root_out = map
                .remove(&(app_url, ResourceType::ModuleScript))
                .expect("root handle")
                .finish()
                .await;
            assert!(matches!(root_out, PreloadOutcome::Ok(_, _)));
            let deadline = tokio::time::Instant::now() + tokio::time::Duration::from_secs(3);
            let completed = loop {
                let ready = {
                    let done = graph.inner.completed.lock().unwrap();
                    done.contains_key(&lib_url) && done.contains_key(&util_url)
                };
                if ready {
                    break graph.drain_completed();
                }
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "timed out waiting for recursive module preload"
                );
                tokio::time::sleep(tokio::time::Duration::from_millis(15)).await;
            };
            assert!(completed[&lib_url].code.contains("./util.js"));
            assert!(completed[&util_url].code.contains("42"));
            server.abort();
        });
        std::env::remove_var("DITING_ALLOW_PRIVATE_NETWORK");
    }
}
