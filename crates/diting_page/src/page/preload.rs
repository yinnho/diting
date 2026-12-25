//! Speculative script, `<link rel="preload" as="script">`, `<link rel="modulepreload">`,
//! and recursive ES module graph preloading + two-wave classic script fetch scheduler.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use url::Url;

use diting_dom::DomTree;
use diting_net::{ResourceType, Response};

use super::load::{decode_data_uri, subresource_allowed, SubresourceTransport};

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
    // Also include `<link rel="modulepreload" href="...">` and
    // `<link rel="preload" as="script" href="...">` hints (capped at 128,
    // matching `scripts.rs::MAX_MODULEPRELOAD_HINTS`) so Vite/Nuxt/SvelteKit/
    // Astro/GitHub ESM chunks and Angular/Boq/Next.js preloaded dynamic
    // bootstrap scripts start downloading at t=0 on the warm HTTP/2 connection
    // alongside stylesheets (HTML §4.6.6.11 / W3C Preload §3).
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
        let is_modulepreload = rel
            .split_ascii_whitespace()
            .any(|t| t.eq_ignore_ascii_case("modulepreload"));
        let is_preload_script = !is_modulepreload
            && rel
                .split_ascii_whitespace()
                .any(|t| t.eq_ignore_ascii_case("preload"))
            && node
                .get_attribute("as")
                .is_some_and(|a| a.trim().eq_ignore_ascii_case("script"));
        if !is_modulepreload && !is_preload_script {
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
        let rt = ResourceType::for_script(is_modulepreload, node.get_attribute("crossorigin"));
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

/// Collect `(absolute_url, ResourceType)` keys for parser-discovered
/// `<link rel="preload" as="script" href="...">` tags so `execute_scripts` can
/// hand matching t=0 background preload handles directly into `JsRuntime`'s
/// document script preload map before `__prepareInitialStylesheets()` runs.
pub(super) fn collect_preload_as_script_keys(
    dom: &DomTree,
    page_url: Option<&Url>,
    sheet_base: Option<&Url>,
    blocked: impl Fn(&str) -> bool,
) -> Vec<(String, ResourceType)> {
    const MAX_PRELOAD_HINTS: usize = 128;
    let mut seen: HashSet<(String, ResourceType)> = HashSet::new();
    let mut out = Vec::new();
    for nid in dom.query_selector_all("link[href]").unwrap_or_default() {
        if out.len() >= MAX_PRELOAD_HINTS {
            break;
        }
        let Some(node) = dom.get_node(nid) else {
            continue;
        };
        let Some(rel) = node.get_attribute("rel") else {
            continue;
        };
        let is_preload_script = rel
            .split_ascii_whitespace()
            .any(|t| t.eq_ignore_ascii_case("preload"))
            && node
                .get_attribute("as")
                .is_some_and(|a| a.trim().eq_ignore_ascii_case("script"));
        if !is_preload_script {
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
        let rt = ResourceType::for_script(false, node.get_attribute("crossorigin"));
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
            let next_ch = src[i + 1..].chars().next()?;
            match next_ch {
                '\\' | '"' | '\'' => out.push(next_ch),
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                other => out.push(other),
            }
            i += 1 + next_ch.len_utf8();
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

/// Outcome of a background `<script src>` / `<link rel="modulepreload">` /
/// `<link rel="preload" as="script">` prefetch. Separating terminal network
/// failures from task cancellation keeps `execute_scripts` from re-fetching a
/// dead/timed-out URL a second time.
pub(super) enum PreloadOutcome {
    Ok(Box<Response>, f64),
    Failed(String),
    Aborted,
}

/// Handle to a background script prefetch spawned alongside CSS fetches.
/// Shares its completion via a `tokio::sync::watch` channel and aborts the
/// underlying task when the last owning handle (or `DocumentScriptPreload`
/// handoff) drops so timed-out navigations never leak tasks.
pub(super) struct PreloadedScript {
    rx: tokio::sync::watch::Receiver<Option<diting_js::ops::DocumentPreloadOutcome>>,
    abort_guard: Arc<diting_js::ops::AbortOnDrop>,
    started: Arc<std::sync::atomic::AtomicBool>,
}

impl PreloadedScript {
    pub(super) fn watch_rx(
        &self,
    ) -> tokio::sync::watch::Receiver<Option<diting_js::ops::DocumentPreloadOutcome>> {
        self.rx.clone()
    }

    pub(super) fn started_flag(&self) -> Arc<std::sync::atomic::AtomicBool> {
        self.started.clone()
    }

    /// Clone this preload handle for zero-abort handoff if a fetch wave exits
    /// early while a speculative `<link rel="modulepreload">` is still live.
    pub(super) fn clone_handle(&self) -> Self {
        Self {
            rx: self.rx.clone(),
            abort_guard: self.abort_guard.clone(),
            started: self.started.clone(),
        }
    }

    /// Share this in-flight or completed preload with `JsState` so
    /// `<link rel="preload" as="script">` and dynamic `<script src>` reuse the
    /// single t=0 wire fetch without copying or re-downloading.
    pub(super) fn document_preload_handle(&self) -> diting_js::ops::DocumentScriptPreload {
        diting_js::ops::DocumentScriptPreload {
            rx: self.rx.clone(),
            _abort_guard: Some(self.abort_guard.clone()),
        }
    }

    /// Convert a still-in-flight script preload into a `PreloadedModuleHandle`
    /// so `DitingModuleLoader` can await the existing HTTP/2 stream instead of
    /// aborting and re-downloading it if the module graph imports it.
    pub(super) fn into_module_preload_handle(
        mut self,
        url: String,
        doc_url: Option<Url>,
        csp: Arc<diting_js::security::CspPolicyList>,
        rt_sink: Option<Arc<std::sync::Mutex<Vec<diting_js::ops::ResourceTimingRecord>>>>,
    ) -> diting_js::module_loader::PreloadedModuleHandle {
        let (tx, rx) = tokio::sync::watch::channel(None);
        let orig_guard = self.abort_guard;
        let adapter = tokio::spawn(async move {
            let _keep_orig = orig_guard;
            let outcome = match self.rx.wait_for(|v| v.is_some()).await {
                Ok(guard) => guard.clone(),
                Err(_) => None,
            };
            let mapped = match outcome {
                Some(diting_js::ops::DocumentPreloadOutcome::Ok(resp_arc, dur_ms)) => {
                    if let Some(sink) = rt_sink.as_ref() {
                        let now_ms = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map(|d| d.as_secs_f64() * 1000.0)
                            .unwrap_or(0.0);
                        let rec = super::load::build_rt_record(
                            &url,
                            "other",
                            &resp_arc,
                            (now_ms - dur_ms).max(0.0),
                            dur_ms,
                            false,
                            doc_url.as_ref(),
                            true,
                        );
                        if let Ok(mut q) = sink.lock() {
                            if q.len() < 2048 {
                                q.push(rec);
                            }
                        }
                    }
                    if !(200..=299).contains(&resp_arc.status) {
                        Err(format!("Module {url} returned HTTP {}", resp_arc.status))
                    } else if let Err(reason) =
                        super::scripts_security::subresource_passes_corp_and_sri(
                            &resp_arc,
                            doc_url.as_ref(),
                            Some("anonymous"),
                            None,
                        )
                    {
                        Err(format!("Blocked module {url} ({reason})"))
                    } else if let Err(reason) = super::scripts_security::resp_passes_module_csp(
                        &resp_arc,
                        doc_url.as_ref(),
                        &csp,
                        "",
                    ) {
                        Err(format!("Blocked module {url} ({reason})"))
                    } else {
                        let content_type = resp_arc.content_type().unwrap_or("").to_string();
                        if diting_js::module_loader::is_javascript_mime_essence(&content_type) {
                            let code =
                                super::scripts::helpers::decode_utf8_bom_only(&resp_arc.body);
                            let resp_referrer_policy = resp_arc
                                .header("referrer-policy")
                                .and_then(diting_js::ops::last_valid_referrer_token);
                            Ok(diting_js::module_loader::CachedModuleEntry {
                                code,
                                final_url: resp_arc.url.to_string(),
                                content_type,
                                resp_referrer_policy,
                            })
                        } else {
                            Err(format!("Module {url} non-JS MIME ({content_type})"))
                        }
                    }
                }
                Some(diting_js::ops::DocumentPreloadOutcome::Failed(reason)) => {
                    Err(format!("Failed to preload module {url}: {reason}"))
                }
                Some(diting_js::ops::DocumentPreloadOutcome::Aborted) | None => {
                    Err(format!("Preload aborted for {url}"))
                }
            };
            let _ = tx.send(Some(mapped));
        });
        diting_js::module_loader::PreloadedModuleHandle {
            rx,
            _abort_guard: Some(Arc::new(diting_js::ops::AbortOnDrop(
                adapter.abort_handle(),
            ))),
        }
    }

    pub(super) async fn finish(mut self) -> PreloadOutcome {
        let outcome = match self.rx.wait_for(|v| v.is_some()).await {
            Ok(guard) => guard.clone(),
            Err(_) => None,
        };
        match outcome {
            Some(diting_js::ops::DocumentPreloadOutcome::Ok(resp_arc, dur_ms)) => {
                let resp = Arc::try_unwrap(resp_arc).unwrap_or_else(|arc| (*arc).clone());
                PreloadOutcome::Ok(Box::new(resp), dur_ms)
            }
            Some(diting_js::ops::DocumentPreloadOutcome::Failed(reason)) => {
                PreloadOutcome::Failed(reason)
            }
            Some(diting_js::ops::DocumentPreloadOutcome::Aborted) | None => PreloadOutcome::Aborted,
        }
    }
}

/// A speculatively preloaded transitive ES module ready to seed into
/// `JsRuntime`'s module source cache before `preload_module_graphs`.
pub(super) struct PreloadedModuleEntry {
    pub(super) final_url: String,
    pub(super) content_type: String,
    pub(super) code: String,
    pub(super) resp_referrer_policy: Option<String>,
    pub(super) rt_record: Option<diting_js::ops::ResourceTimingRecord>,
}

struct SeenTransitiveBudget {
    urls: HashSet<String>,
    transitive_spawned: usize,
}

struct PreloadedModuleGraphInner {
    page_url: Option<Url>,
    import_map: Arc<diting_js::ImportMap>,
    csp: Arc<diting_js::security::CspPolicyList>,
    blocked_patterns: Arc<Vec<String>>,
    transport: SubresourceTransport,
    budget_ms: u64,
    sem: Arc<tokio::sync::Semaphore>,
    seen: std::sync::Mutex<SeenTransitiveBudget>,
    completed: std::sync::Mutex<HashMap<String, PreloadedModuleEntry>>,
    inflight: std::sync::Mutex<HashMap<String, diting_js::module_loader::PreloadedModuleHandle>>,
    failed_rt: std::sync::Mutex<Vec<diting_js::ops::ResourceTimingRecord>>,
    rt_sink:
        std::sync::Mutex<Option<Arc<std::sync::Mutex<Vec<diting_js::ops::ResourceTimingRecord>>>>>,
    stop_spawning: std::sync::atomic::AtomicBool,
    aborted: std::sync::atomic::AtomicBool,
}

/// Bounded speculative background fetcher for transitive static ES module
/// imports discovered as root modules finish downloading alongside CSS.
/// Supports zero-abort handoff into `DitingModuleLoader` (so active HTTP/2
/// transfers finish instead of being cancelled and restarted) while aborting
/// all unconsumed tasks on drop so cancelled navigations never leak tasks.
pub(super) struct PreloadedModuleGraph {
    inner: Arc<PreloadedModuleGraphInner>,
    handed_off: bool,
}

impl PreloadedModuleGraph {
    #[allow(clippy::too_many_arguments)] // Preload coordinator constructor wiring client, CSP, and timing handles
    pub(super) fn new(
        page_url: Option<Url>,
        import_map: Arc<diting_js::ImportMap>,
        csp: Arc<diting_js::security::CspPolicyList>,
        blocked_patterns: Vec<String>,
        transport: SubresourceTransport,
        budget_ms: u64,
        sem: Arc<tokio::sync::Semaphore>,
        initial_urls: impl IntoIterator<Item = String>,
    ) -> Self {
        let urls: HashSet<String> = initial_urls.into_iter().collect();
        Self {
            inner: Arc::new(PreloadedModuleGraphInner {
                page_url,
                import_map,
                csp,
                blocked_patterns: Arc::new(blocked_patterns),
                transport,
                budget_ms,
                sem,
                seen: std::sync::Mutex::new(SeenTransitiveBudget {
                    urls,
                    transitive_spawned: 0,
                }),
                completed: std::sync::Mutex::new(HashMap::new()),
                inflight: std::sync::Mutex::new(HashMap::new()),
                failed_rt: std::sync::Mutex::new(Vec::new()),
                rt_sink: std::sync::Mutex::new(None),
                stop_spawning: std::sync::atomic::AtomicBool::new(false),
                aborted: std::sync::atomic::AtomicBool::new(false),
            }),
            handed_off: false,
        }
    }

    /// Hand off completed modules AND still-in-flight preload handles without
    /// aborting active HTTP/2 streams. Stops spawning new depth+1 fetches so
    /// `preload_module_graphs` owns graph expansion from this point on.
    #[cfg(test)]
    pub(super) fn into_handoff(
        self,
    ) -> (
        HashMap<String, PreloadedModuleEntry>,
        HashMap<String, diting_js::module_loader::PreloadedModuleHandle>,
    ) {
        self.into_handoff_with_rt(None)
    }

    pub(super) fn into_handoff_with_rt(
        mut self,
        rt_sink: Option<Arc<std::sync::Mutex<Vec<diting_js::ops::ResourceTimingRecord>>>>,
    ) -> (
        HashMap<String, PreloadedModuleEntry>,
        HashMap<String, diting_js::module_loader::PreloadedModuleHandle>,
    ) {
        self.handed_off = true;
        if let Some(ref sink) = rt_sink {
            if let Ok(mut f) = self.inner.failed_rt.lock() {
                if let Ok(mut q) = sink.lock() {
                    for r in f.drain(..) {
                        if q.len() < 2048 {
                            q.push(r);
                        }
                    }
                }
            }
        }
        if let Ok(mut slot) = self.inner.rt_sink.lock() {
            *slot = rt_sink;
        }
        // Acquire `completed` before flipping `stop_spawning` so any task that
        // finishes pre-handoff is guaranteed to be visible in `completed` below
        // and pruned from `inflight` (avoiding duplicate module source copies).
        let (completed, mut inflight) = {
            let mut done = self
                .inner
                .completed
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            self.inner
                .stop_spawning
                .store(true, std::sync::atomic::Ordering::Release);
            let mut inf = self
                .inner
                .inflight
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            (std::mem::take(&mut *done), std::mem::take(&mut *inf))
        };
        inflight.retain(|url, _| !completed.contains_key(url));
        (completed, inflight)
    }

    #[cfg(test)]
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
            .stop_spawning
            .store(true, std::sync::atomic::Ordering::Release);
        self.inner
            .aborted
            .store(true, std::sync::atomic::Ordering::Release);
        if let Ok(mut inflight) = self.inner.inflight.lock() {
            inflight.clear();
        }
    }
}

impl Drop for PreloadedModuleGraph {
    fn drop(&mut self) {
        if !self.handed_off {
            self.abort_all();
        }
    }
}

fn spawn_transitive_module_deps(
    inner: &Arc<PreloadedModuleGraphInner>,
    base_url: &Url,
    source: &str,
    referrer_policy: &str,
    depth: usize,
) {
    const MAX_DEPTH: usize = 8;
    const MAX_TRANSITIVE_MODULES: usize = 128;
    if depth >= MAX_DEPTH
        || inner.aborted.load(std::sync::atomic::Ordering::Acquire)
        || inner
            .stop_spawning
            .load(std::sync::atomic::Ordering::Acquire)
    {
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
            || (!inner.csp.is_empty()
                && !inner
                    .csp
                    .allows_url_kind("script", inner.page_url.as_ref(), &resolved, None))
        {
            continue;
        }
        // Count ONLY newly spawned transitive fetches against MAX_TRANSITIVE_MODULES
        // so pages with 80+ parser `<script>` tags still get the full transitive
        // prefetch budget.
        let allowed_new = inner
            .seen
            .lock()
            .map(|mut s| {
                if s.transitive_spawned < MAX_TRANSITIVE_MODULES && s.urls.insert(full_url.clone())
                {
                    s.transitive_spawned += 1;
                    true
                } else {
                    false
                }
            })
            .unwrap_or(false);
        if !allowed_new {
            continue;
        }
        let inner_bg = inner.clone();
        let ref_bg = referrer.clone();
        let policy_bg = referrer_policy.to_string();
        let url_key = full_url.clone();
        let (tx, rx) = tokio::sync::watch::channel(None);
        let handle = tokio::spawn(async move {
            let outcome: Result<Option<diting_js::module_loader::CachedModuleEntry>, String> =
                async {
                    let _permit = inner_bg
                        .sem
                        .clone()
                        .acquire_owned()
                        .await
                        .map_err(|_| "semaphore closed".to_string())?;
                    if inner_bg.aborted.load(std::sync::atomic::Ordering::Acquire) {
                        return Err("preloaded module graph aborted".to_string());
                    }
                    let start_epoch_ms = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_secs_f64() * 1000.0)
                        .unwrap_or(0.0);
                    let t_fetch = std::time::Instant::now();
                    let resp = tokio::time::timeout(
                        tokio::time::Duration::from_millis(inner_bg.budget_ms),
                        inner_bg.transport.fetch_with_referrer_policy(
                            &resolved,
                            ResourceType::ModuleScript,
                            Some(&ref_bg),
                            &policy_bg,
                            inner_bg.page_url.as_ref(),
                            inner_bg.page_url.as_ref().map(Url::as_str),
                            false,
                        ),
                    )
                    .await
                    .map_err(|_| format!("preload timed out for {full_url}"))?
                    .map_err(|e| format!("preload failed for {full_url}: {e}"))?;
                    let dur_ms = t_fetch.elapsed().as_secs_f64() * 1000.0;
                    let rt_rec = super::load::build_rt_record(
                        &full_url,
                        "script",
                        &resp,
                        start_epoch_ms,
                        dur_ms,
                        false,
                        inner_bg.page_url.as_ref(),
                        true,
                    );
                    if inner_bg.aborted.load(std::sync::atomic::Ordering::Acquire) {
                        return Err("preloaded module graph aborted".to_string());
                    }
                    if !(200..=299).contains(&resp.status) {
                        if let Ok(slot) = inner_bg.rt_sink.lock() {
                            if let Some(sink) = slot.as_ref() {
                                if let Ok(mut q) = sink.lock() {
                                    if q.len() < 2048 {
                                        q.push(rt_rec);
                                    }
                                }
                            } else if let Ok(mut f) = inner_bg.failed_rt.lock() {
                                if f.len() < 512 {
                                    f.push(rt_rec);
                                }
                            }
                        }
                        return Err(format!("Module {full_url} returned HTTP {}", resp.status));
                    }
                    if let Err(reason) = super::scripts_security::subresource_passes_corp_and_sri(
                        &resp,
                        inner_bg.page_url.as_ref(),
                        Some("anonymous"),
                        None,
                    ) {
                        return Err(format!("Blocked module {full_url} ({reason})"));
                    }
                    if let Err(reason) = super::scripts_security::resp_passes_module_csp(
                        &resp,
                        inner_bg.page_url.as_ref(),
                        &inner_bg.csp,
                        "",
                    ) {
                        return Err(format!("Blocked module {full_url} ({reason})"));
                    }
                    let content_type = resp.content_type().unwrap_or("").to_string();
                    if !diting_js::module_loader::is_javascript_mime_essence(&content_type) {
                        return Err(format!("Module {full_url} non-JS MIME ({content_type})"));
                    }
                    let code = super::scripts::helpers::decode_utf8_bom_only(&resp.body);
                    let resp_rp = resp
                        .header("referrer-policy")
                        .and_then(diting_js::ops::last_valid_referrer_token);
                    let child_policy = resp_rp.unwrap_or_else(|| policy_bg.clone());
                    let effective_rp = (!child_policy.is_empty()).then_some(child_policy.clone());
                    let final_url = resp.url.to_string();
                    if !inner_bg
                        .stop_spawning
                        .load(std::sync::atomic::Ordering::Acquire)
                    {
                        spawn_transitive_module_deps(
                            &inner_bg,
                            &resp.url,
                            &code,
                            &child_policy,
                            depth + 1,
                        );
                    }
                    let mut done = inner_bg.completed.lock().unwrap_or_else(|e| e.into_inner());
                    if !inner_bg
                        .stop_spawning
                        .load(std::sync::atomic::Ordering::Acquire)
                    {
                        // Pre-handoff completion: move `code` into `completed`
                        // (cloning only on redirect) and skip sending a
                        // duplicate copy into the watch channel; `into_handoff`
                        // prunes already-completed entries from `inflight`.
                        if final_url != resolved.as_str() {
                            done.entry(final_url.clone())
                                .or_insert_with(|| PreloadedModuleEntry {
                                    final_url: final_url.clone(),
                                    content_type: content_type.clone(),
                                    code: code.clone(),
                                    resp_referrer_policy: effective_rp.clone(),
                                    rt_record: None,
                                });
                        }
                        done.insert(
                            full_url,
                            PreloadedModuleEntry {
                                final_url,
                                content_type,
                                code,
                                resp_referrer_policy: effective_rp,
                                rt_record: Some(rt_rec),
                            },
                        );
                        Ok(None)
                    } else {
                        if let Ok(slot) = inner_bg.rt_sink.lock() {
                            if let Some(sink) = slot.as_ref() {
                                if let Ok(mut q) = sink.lock() {
                                    if q.len() < 2048 {
                                        q.push(rt_rec);
                                    }
                                }
                            }
                        }
                        // Post-handoff (or aborted): `completed` was already
                        // drained, so move `code` straight into the watch
                        // channel with zero clone.
                        Ok(Some(diting_js::module_loader::CachedModuleEntry {
                            code,
                            final_url,
                            content_type,
                            resp_referrer_policy: effective_rp,
                        }))
                    }
                }
                .await;
            match outcome {
                Ok(Some(entry)) => {
                    let _ = tx.send(Some(Ok(entry)));
                }
                Ok(None) => {}
                Err(err) => {
                    let _ = tx.send(Some(Err(err)));
                }
            }
        });
        let preload_handle = diting_js::module_loader::PreloadedModuleHandle {
            rx,
            _abort_guard: Some(Arc::new(diting_js::ops::AbortOnDrop(handle.abort_handle()))),
        };
        if let Ok(mut inflight) = inner.inflight.lock() {
            if inner.aborted.load(std::sync::atomic::Ordering::Acquire)
                || inner
                    .stop_spawning
                    .load(std::sync::atomic::Ordering::Acquire)
            {
                drop(preload_handle);
            } else {
                inflight.insert(url_key, preload_handle);
            }
        } else {
            drop(preload_handle);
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
    doc_url: Option<Url>,
    doc_referrer_policy: String,
    budget_ms: u64,
    sem: Arc<tokio::sync::Semaphore>,
    module_graph: Option<&PreloadedModuleGraph>,
) -> HashMap<(String, ResourceType), PreloadedScript> {
    if urls.is_empty() || transport.callbacks.intercept_tx().is_some() {
        return HashMap::new();
    }
    let policy_arc: Arc<str> = Arc::from(doc_referrer_policy);
    let mut out = HashMap::with_capacity(urls.len());
    for (url_str, resource_type) in urls {
        let transport = transport.clone();
        let doc_url = doc_url.clone();
        let policy = Arc::clone(&policy_arc);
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
        let (tx, rx) = tokio::sync::watch::channel(None);
        let handle = tokio::spawn(async move {
            let outcome = async move {
                let _permit = match pre_permit {
                    Some(p) => p,
                    None => match sem.acquire_owned().await {
                        Ok(p) => p,
                        Err(_) => return diting_js::ops::DocumentPreloadOutcome::Aborted,
                    },
                };
                let parsed = match Url::parse(&url_str) {
                    Ok(u) => u,
                    Err(e) => {
                        return diting_js::ops::DocumentPreloadOutcome::Failed(format!(
                            "invalid script URL: {e}"
                        ));
                    }
                };
                let rt_t0 = std::time::Instant::now();
                let fetched = diting_net::progress::track_response_start(
                    started_bg.clone(),
                    tokio::time::timeout(
                        tokio::time::Duration::from_millis(budget_ms),
                        transport.fetch_with_referrer_policy(
                            &parsed,
                            resource_type,
                            None,
                            &policy,
                            doc_url.as_ref(),
                            doc_url.as_ref().map(Url::as_str),
                            false,
                        ),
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
                                && super::scripts_security::subresource_passes_corp_and_sri(
                                    &resp,
                                    graph.page_url.as_ref(),
                                    None,
                                    None,
                                )
                                .is_ok()
                                && diting_js::module_loader::is_javascript_mime_essence(
                                    resp.content_type().unwrap_or(""),
                                )
                            {
                                let code =
                                    super::scripts::helpers::decode_utf8_bom_only(&resp.body);
                                let child_policy = resp
                                    .header("referrer-policy")
                                    .and_then(diting_js::ops::last_valid_referrer_token)
                                    .unwrap_or_else(|| policy.to_string());
                                spawn_transitive_module_deps(
                                    &graph,
                                    &resp.url,
                                    &code,
                                    &child_policy,
                                    0,
                                );
                            }
                        }
                        diting_js::ops::DocumentPreloadOutcome::Ok(Arc::new(resp), dur_ms)
                    }
                    Ok(Err(e)) => diting_js::ops::DocumentPreloadOutcome::Failed(e.to_string()),
                    Err(_) => diting_js::ops::DocumentPreloadOutcome::Failed(format!(
                        "preload timed out after {budget_ms}ms"
                    )),
                }
            }
            .await;
            let _ = tx.send(Some(outcome));
        });
        let abort_guard = Arc::new(diting_js::ops::AbortOnDrop(handle.abort_handle()));
        out.insert(
            key,
            PreloadedScript {
                rx,
                abort_guard,
                started,
            },
        );
    }
    out
}

pub(super) struct ClassicFetchTask {
    pub(super) indices: Vec<usize>,
    pub(super) url: String,
    pub(super) script_rt: ResourceType,
    pub(super) preloaded: Option<PreloadedScript>,
    pub(super) blocking: bool,
}

pub(super) type ClassicFetchEntry = (
    Vec<usize>,
    String,
    Result<Response, (String, diting_net::NetFailure)>,
    Option<(f64, f64)>,
    Option<String>,
);

/// Drive one wave of classic external `<script src>` fetches (either the
/// parse-blocking sync/defer wave or the post-parse async wave) concurrently
/// with `buffer_unordered(12)`, keeping every body that arrives before the
/// deadline and applying `async_grace` once all blocking entries in the wave
/// have settled.
#[allow(clippy::too_many_arguments)] // Parallel classic script wave fetcher carrying client, CSP, SRI, and headers
pub(super) async fn fetch_classic_script_wave(
    tasks: Vec<ClassicFetchTask>,
    transport: SubresourceTransport,
    doc_referrer: Option<String>,
    script_deadline: tokio::time::Instant,
    fetch_backstop: tokio::time::Instant,
    async_grace: tokio::time::Duration,
    arrivals_counter: Arc<super::NavProgress>,
) -> (Vec<ClassicFetchEntry>, bool) {
    use futures::StreamExt as _;
    let total = tasks.len();
    if total == 0 {
        return (Vec::new(), false);
    }
    let mut blocking = Vec::with_capacity(total);
    let mut started = Vec::with_capacity(total);
    let mut fetch_futures = Vec::with_capacity(total);
    for (k, task) in tasks.into_iter().enumerate() {
        let flag = task
            .preloaded
            .as_ref()
            .map(PreloadedScript::started_flag)
            .unwrap_or_else(|| Arc::new(std::sync::atomic::AtomicBool::new(false)));
        blocking.push(task.blocking);
        started.push(flag.clone());
        let transport = transport.clone();
        let doc_referrer = doc_referrer.clone();
        let fut = async move {
            let parsed =
                Url::parse(&task.url).unwrap_or_else(|_| Url::parse("about:blank").unwrap());
            if let Some(handle) = task.preloaded {
                match handle.finish().await {
                    PreloadOutcome::Ok(resp, dur_ms) => {
                        let resp = *resp;
                        transport
                            .notify_observers(&parsed, task.script_rt, &resp)
                            .await;
                        let rt_start_ms = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map(|d| d.as_secs_f64() * 1000.0)
                            .unwrap_or(0.0);
                        return Some((
                            task.indices,
                            task.url,
                            Ok(resp),
                            Some((rt_start_ms, dur_ms)),
                            None,
                        ));
                    }
                    PreloadOutcome::Failed(reason) => {
                        tracing::warn!("Failed to fetch script {} (preload): {}", task.url, reason);
                        return Some((
                            task.indices,
                            task.url,
                            Err((reason, diting_net::NetFailure::Other)),
                            None,
                            None,
                        ));
                    }
                    PreloadOutcome::Aborted => {}
                }
            }
            if parsed.scheme() == "data" {
                let body = decode_data_uri(&task.url).unwrap_or_default();
                let content_type = parsed
                    .as_str()
                    .strip_prefix("data:")
                    .and_then(|s| s.split(',').next())
                    .unwrap_or("application/javascript")
                    .split(';')
                    .next()
                    .unwrap_or("application/javascript")
                    .to_string();
                let mut headers = HashMap::new();
                headers.insert("content-type".to_string(), content_type);
                let resp = Response {
                    url: parsed,
                    status: 200,
                    headers,
                    body,
                    redirected_from: Vec::new(),
                    redirect_hops: Vec::new(),
                    request_headers: HashMap::new(),
                    from_cache: false,
                    via_proxy: false,
                };
                return Some((task.indices, task.url, Ok(resp), None, None));
            }
            let rt_t0 = std::time::Instant::now();
            let (fetched, intercept_row_id) = transport
                .fetch_script_with_intercept(&parsed, task.script_rt, doc_referrer.as_deref())
                .await;
            match fetched {
                Ok(resp) => {
                    let rt_start_ms = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_secs_f64() * 1000.0)
                        .unwrap_or(0.0);
                    let dur_ms = rt_t0.elapsed().as_secs_f64() * 1000.0;
                    Some((
                        task.indices,
                        task.url,
                        Ok(resp),
                        Some((rt_start_ms, dur_ms)),
                        intercept_row_id,
                    ))
                }
                Err(e) => {
                    tracing::warn!("Failed to fetch script {}: {}", task.url, e);
                    let fail = e.failure();
                    Some((
                        task.indices,
                        task.url,
                        Err((e.to_string(), fail)),
                        None,
                        intercept_row_id,
                    ))
                }
            }
        };
        fetch_futures.push(async move {
            (
                k,
                diting_net::progress::track_response_start(flag, fut).await,
            )
        });
    }

    let mut settled = vec![false; total];
    let counter = arrivals_counter;
    // Cap concurrent fetch/decompression waves at 12 (down from 48): 48
    // parallel Brotli/Zstd streams can allocate up to 48 × 1–4 MiB
    // decompression ringbuffers and spike Tokio blocking threads, while 12
    // saturates HTTP/2 multiplexing with 4× lower peak RAM.
    const CLASSIC_SCRIPT_FETCH_CONCURRENCY: usize = 12;
    let fetch_stream = futures::stream::iter(fetch_futures)
        .buffer_unordered(CLASSIC_SCRIPT_FETCH_CONCURRENCY)
        .inspect(move |(_, result)| {
            if result.is_some() {
                counter.note_script_arrival();
            }
        });
    let mut fetch_stream = std::pin::pin!(fetch_stream);
    let mut out = Vec::with_capacity(total);
    let mut cut = false;
    let mut async_only_since: Option<tokio::time::Instant> = None;
    loop {
        let now = tokio::time::Instant::now();
        let any_blocking_pending = (0..total).any(|k| blocking[k] && !settled[k]);
        if !any_blocking_pending {
            let since = *async_only_since.get_or_insert(now);
            if now.duration_since(since) >= async_grace {
                cut = true;
                break;
            }
        }
        if now >= fetch_backstop {
            cut = true;
            break;
        }
        if now >= script_deadline {
            let live = (0..total).any(|k| {
                blocking[k] && !settled[k] && started[k].load(std::sync::atomic::Ordering::Relaxed)
            });
            if !live {
                cut = true;
                break;
            }
        }
        let next_wakeup = match async_only_since {
            Some(since) => (since + async_grace)
                .min(script_deadline)
                .min(fetch_backstop),
            None => {
                if now < script_deadline {
                    script_deadline.min(fetch_backstop)
                } else {
                    fetch_backstop
                }
            }
        };
        match tokio::time::timeout_at(next_wakeup, fetch_stream.next()).await {
            Ok(Some((k, item))) => {
                settled[k] = true;
                if let Some(entry) = item {
                    out.push(entry);
                }
            }
            Ok(None) => break,
            Err(_) => {}
        }
    }
    (out, cut)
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
            String::new(),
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
                Arc::new(diting_js::security::CspPolicyList::default()),
                Vec::new(),
                transport.clone(),
                5_000,
                sem.clone(),
                urls.iter().map(|(u, _)| u.clone()),
            );
            let mut map = spawn_script_prefetches(
                urls,
                transport,
                Some(page_url.clone()),
                String::new(),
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

    #[test]
    fn round38_collect_preload_script_urls_includes_link_preload_as_script() {
        let html = r#"<!doctype html><html><head>
            <link rel="preload" as="script" href="/lazy.js">
            <link rel="preload" as="SCRIPT" crossorigin="anonymous" href="/cors-lazy.js">
            <link rel="preload" as="style" href="/app.css">
            <link rel="preload" as="image" href="/hero.png">
            <link rel="modulepreload" href="/mod.js">
            <script src="/sync.js"></script>
            <link rel="preload" as="script" href="/sync.js">
        </head><body></body></html>"#;
        let dom = diting_dom::parse_html(html);
        let page_url = Url::parse("https://example.test/page").unwrap();
        let urls = collect_preload_script_urls(&dom, Some(&page_url), Some(&page_url), |_| false);
        assert_eq!(
            urls,
            vec![
                (
                    "https://example.test/sync.js".to_string(),
                    ResourceType::Script,
                ),
                (
                    "https://example.test/lazy.js".to_string(),
                    ResourceType::Script,
                ),
                (
                    "https://example.test/cors-lazy.js".to_string(),
                    ResourceType::CorsScript,
                ),
                (
                    "https://example.test/mod.js".to_string(),
                    ResourceType::ModuleScript,
                ),
            ]
        );
        let link_keys =
            collect_preload_as_script_keys(&dom, Some(&page_url), Some(&page_url), |_| false);
        assert_eq!(
            link_keys,
            vec![
                (
                    "https://example.test/lazy.js".to_string(),
                    ResourceType::Script,
                ),
                (
                    "https://example.test/cors-lazy.js".to_string(),
                    ResourceType::CorsScript,
                ),
                (
                    "https://example.test/sync.js".to_string(),
                    ResourceType::Script,
                ),
            ]
        );
    }

    #[test]
    fn round40_preloaded_module_graph_ignores_initial_urls_in_budget_and_preserves_inflight_on_handoff(
    ) {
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
            let slow_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let slow_hits_srv = slow_hits.clone();
            let server = tokio::spawn(async move {
                loop {
                    let Ok((mut stream, _)) = listener.accept().await else {
                        break;
                    };
                    let slow_hits_req = slow_hits_srv.clone();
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
                            "/root.js" => "import './slow-dep.js';",
                            "/slow-dep.js" => {
                                slow_hits_req.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                                tokio::time::sleep(std::time::Duration::from_millis(80)).await;
                                "export const answer = 99;"
                            }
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
            let root_url = format!("http://127.0.0.1:{port}/root.js");
            let dep_url = format!("http://127.0.0.1:{port}/slow-dep.js");
            // Seed 300 dummy initial URLs (> MAX_TRANSITIVE_MODULES = 128) to prove
            // initial parser scripts never eat into the transitive prefetch budget.
            let mut initial_urls: Vec<String> = (0..300)
                .map(|i| format!("http://127.0.0.1:{port}/initial-{i}.js"))
                .collect();
            initial_urls.push(root_url.clone());

            let transport = SubresourceTransport {
                client: Arc::new(diting_net::HttpClient::new()),
                callbacks: Arc::new(diting_net::CallbackRegistry::new()),
            };
            let sem = Arc::new(tokio::sync::Semaphore::new(8));
            let graph = PreloadedModuleGraph::new(
                Some(page_url.clone()),
                Arc::new(diting_js::ImportMap::default()),
                Arc::new(diting_js::security::CspPolicyList::default()),
                Vec::new(),
                transport.clone(),
                5_000,
                sem.clone(),
                initial_urls,
            );
            let mut map = spawn_script_prefetches(
                vec![(root_url.clone(), ResourceType::ModuleScript)],
                transport,
                Some(page_url.clone()),
                String::new(),
                5_000,
                sem,
                Some(&graph),
            );
            let root_res = map
                .remove(&(root_url, ResourceType::ModuleScript))
                .unwrap()
                .finish()
                .await;
            assert!(matches!(root_res, PreloadOutcome::Ok(_, _)));

            // Immediately hand off while `/slow-dep.js` (80ms) is still in flight.
            let (completed, mut inflight) = graph.into_handoff();
            assert!(
                !(completed.contains_key(&dep_url) && inflight.contains_key(&dep_url)),
                "completed and inflight must be disjoint (zero duplicate module copies)"
            );
            let landed_or_inflight =
                completed.contains_key(&dep_url) || inflight.contains_key(&dep_url);
            assert!(
                landed_or_inflight,
                "transitive dep must spawn even with 300 initial_urls"
            );
            if let Some(mut h) = inflight.remove(&dep_url) {
                let outcome = h.rx.wait_for(|v| v.is_some()).await.unwrap().clone();
                let entry = outcome.unwrap().expect("inflight preload must finish without abort");
                assert!(entry.code.contains("answer = 99"));
            }
            assert_eq!(
                slow_hits.load(std::sync::atomic::Ordering::SeqCst),
                1,
                "handoff must complete the single in-flight transfer without re-fetching"
            );
            server.abort();
        });
    }

    #[test]
    fn non_ascii_escapes_and_import_or_refresh_preludes_do_not_panic_on_utf8() {
        // Previously panicked at &src[i..] after pushing 1st byte of '你' and i += 2.
        let specs = extract_static_module_specifiers(r#"import x from "./\你.js";"#);
        assert_eq!(specs, vec!["./你.js".to_string()]);

        // Previously panicked in parse_meta_refresh_content on rest[..3].eq_ignore_ascii_case("url") with 4-byte emoji.
        let parsed = crate::page::readiness::parse_meta_refresh_content("0; 😀");
        assert!(parsed.is_some());
    }

    #[test]
    fn round44_module_preload_enforces_corp_same_origin() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let server = tokio::spawn(async move {
                while let Ok((mut sock, _)) = listener.accept().await {
                    tokio::spawn(async move {
                        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
                        let mut buf = [0u8; 2048];
                        let _ = sock.read(&mut buf).await;
                        let body = "export const secret = 42;";
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/javascript\r\n\
                             Cross-Origin-Resource-Policy: same-origin\r\n\
                             Content-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = sock.write_all(resp.as_bytes()).await;
                    });
                }
            });
            let mut client = diting_net::HttpClient::new();
            client.allow_private_network = true;
            let transport = SubresourceTransport {
                client: Arc::new(client),
                callbacks: Arc::new(diting_net::CallbackRegistry::new()),
            };
            let sem = Arc::new(tokio::sync::Semaphore::new(4));
            let doc_url = Url::parse("https://attacker.example/page").unwrap();
            let victim_url = format!("http://127.0.0.1:{port}/secret.mjs");
            let mut map = spawn_script_prefetches(
                vec![(victim_url.clone(), ResourceType::ModuleScript)],
                transport,
                Some(doc_url.clone()),
                String::new(),
                5_000,
                sem,
                None,
            );
            let preloaded = map
                .remove(&(victim_url.clone(), ResourceType::ModuleScript))
                .unwrap();
            let mut handle = preloaded.into_module_preload_handle(
                victim_url,
                Some(doc_url),
                Arc::new(diting_js::security::CspPolicyList::default()),
                None,
            );
            let res = handle
                .rx
                .wait_for(|v| v.is_some())
                .await
                .unwrap()
                .clone()
                .unwrap();
            assert!(
                res.is_err(),
                "CORP: same-origin module preload must be blocked cross-origin"
            );
            server.abort();
        });
    }

    #[test]
    fn wave_r_p1_2_resp_passes_module_csp_rejects_blocked_hop_and_final_url() {
        let doc_url = Url::parse("https://app.test/index.html").unwrap();
        let mut csp = diting_js::security::CspPolicyList::default();
        csp.add_header_value("script-src https://app.test");

        let mut resp = diting_net::Response {
            url: Url::parse("https://evil.test/m.js").unwrap(),
            status: 200,
            headers: HashMap::new(),
            body: Vec::new(),
            from_cache: false,
            redirected_from: vec![Url::parse("https://app.test/redir.js").unwrap()],
            redirect_hops: vec![diting_net::RedirectHop {
                url: "https://evil.test/m.js".to_string(),
                status: 302,
                ..Default::default()
            }],
            request_headers: HashMap::new(),
            via_proxy: false,
        };
        assert!(
            super::super::scripts_security::resp_passes_module_csp(&resp, Some(&doc_url), &csp, "")
                .is_err(),
            "redirect to disallowed final origin must be rejected by module CSP"
        );

        // Even if the final URL bounces back to https://app.test, an intermediate
        // redirect hop to https://evil.test must still be rejected by CSP.
        resp.url = Url::parse("https://app.test/final.js").unwrap();
        resp.redirected_from = vec![
            Url::parse("https://app.test/start.js").unwrap(),
            Url::parse("https://evil.test/bounce.js").unwrap(),
        ];
        assert!(
            super::super::scripts_security::resp_passes_module_csp(&resp, Some(&doc_url), &csp, "")
                .is_err(),
            "disallowed intermediate redirect hop must be rejected by module CSP"
        );
    }
}
