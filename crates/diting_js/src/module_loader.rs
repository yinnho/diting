use std::cell::RefCell;
use std::collections::HashMap;
use std::pin::Pin;
use std::rc::Rc;

use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};

use diting_runtime::modules::resolve_import;
use diting_runtime::modules::ModuleLoadResponse;
use diting_runtime::modules::ModuleLoader;
use diting_runtime::modules::ModuleLoaderError;
use diting_runtime::modules::ModuleSource;
use url::Url as ModuleSpecifier;

use crate::import_map::ImportMap;

#[derive(Default)]
struct ModuleCache {
    /// Completed module bodies keyed by canonical URL string for the current
    /// document (seeded by `<link rel="modulepreload">` / `<script type=module>`
    /// prefetch and populated by every successful `load()`).
    ready: HashMap<String, String>,
    /// Singleflight waiters subscribed to an in-flight network fetch for the
    /// same URL so concurrent dynamic `import()` graphs share one HTTP request.
    inflight: HashMap<String, Vec<tokio::sync::oneshot::Sender<Result<String, String>>>>,
}

struct InflightGuard {
    cache: Rc<RefCell<ModuleCache>>,
    url: String,
    finished: bool,
}

impl InflightGuard {
    fn finish(mut self, result: &Result<String, String>) {
        self.finished = true;
        let waiters = {
            let mut cache = self.cache.borrow_mut();
            if let Ok(code) = result {
                cache.ready.insert(self.url.clone(), code.clone());
            }
            cache.inflight.remove(&self.url).unwrap_or_default()
        };
        for tx in waiters {
            let _ = tx.send(result.clone());
        }
    }
}

impl Drop for InflightGuard {
    fn drop(&mut self) {
        if !self.finished {
            let waiters = self
                .cache
                .borrow_mut()
                .inflight
                .remove(&self.url)
                .unwrap_or_default();
            let err = Err(format!("Module fetch cancelled for {}", self.url));
            for tx in waiters {
                let _ = tx.send(err.clone());
            }
        }
    }
}

pub struct DitingModuleLoader {
    pub base_url: String,
    /// Proxy URL threaded through to every dynamic ES-module fetch (#139).
    /// `None` keeps the pre-#139 direct-connection behaviour for callers
    /// that haven't been updated.
    pub proxy_url: Option<String>,
    /// Document import maps, shared with JsState and the runtime so parser
    /// scripts, dynamically inserted maps and this loader all see one map.
    pub(crate) import_map: Rc<RefCell<ImportMap>>,
    /// Blob bodies mirrored from JS `URL.createObjectURL` (blob URL → bytes +
    /// MIME), shared with JsState. The JS-side `__blobObjs` table is
    /// unreachable from here, so createObjectURL mirrors each entry in via
    /// `op_blob_register` and `import("blob:…")` resolves through this map.
    pub blob_store: Rc<RefCell<crate::ops::BlobStoreMap>>,
    /// The page's context client when it rides the stealth transport
    /// (`rides_stealth`): module scripts then go through it, so an import
    /// presents the same handshake as the document. `None` keeps the shared
    /// plain client below. Set via `JsRuntime::set_http_client`.
    pub(crate) stealth_client: RefCell<Option<std::sync::Arc<diting_net::HttpClient>>>,
    /// Per-document module source cache + in-flight singleflight dedup table.
    cache: Rc<RefCell<ModuleCache>>,
}

impl DitingModuleLoader {
    pub fn new(base_url: &str) -> Self {
        Self::with_proxy(base_url, None)
    }

    pub fn with_proxy(base_url: &str, proxy_url: Option<String>) -> Self {
        let import_map = Rc::new(RefCell::new(ImportMap::default()));
        let blob_store = Rc::new(RefCell::new(HashMap::new()));
        Self::with_proxy_and_import_map(base_url, proxy_url, import_map, blob_store)
    }

    pub(crate) fn with_proxy_and_import_map(
        base_url: &str,
        proxy_url: Option<String>,
        import_map: Rc<RefCell<ImportMap>>,
        blob_store: Rc<RefCell<crate::ops::BlobStoreMap>>,
    ) -> Self {
        DitingModuleLoader {
            base_url: base_url.to_string(),
            proxy_url,
            import_map,
            blob_store,
            stealth_client: RefCell::new(None),
            cache: Rc::new(RefCell::new(ModuleCache::default())),
        }
    }

    pub(crate) fn set_http_client(&self, client: std::sync::Arc<diting_net::HttpClient>) {
        *self.stealth_client.borrow_mut() = client.rides_stealth.then_some(client);
    }

    pub(crate) fn seed_cache(&self, url: String, code: String) {
        self.cache.borrow_mut().ready.insert(url, code);
    }

    pub(crate) fn clear_cache(&self) {
        let mut cache = self.cache.borrow_mut();
        cache.ready.clear();
        cache.inflight.clear();
    }
}

fn io_err(msg: String) -> ModuleLoaderError {
    // Our machinery only renders the message (diting_runtime::modules).
    ModuleLoaderError::generic(msg)
}

/// The MIME essences HTML calls "JavaScript MIME type". Chromium enforces
/// this allowlist for module scripts (`import()`, `<script type=module>`);
/// an empty essence reads as text/plain and is refused the same way.
/// Classic scripts have no such gate (their network path never checked a
/// content-type either).
fn module_mime_allowed(mime: &str) -> bool {
    matches!(
        mime.trim().to_ascii_lowercase().as_str(),
        "text/javascript" | "application/javascript" | "text/ecmascript" | "application/ecmascript"
    )
}

/// WHATWG percent-decoding with browser leniency: an invalid `%xx` escape
/// passes through literally instead of failing the whole URL.
fn percent_decode(payload: &str) -> Vec<u8> {
    fn hex(b: u8) -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        }
    }
    let bytes = payload.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                out.push(hi * 16 + lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    out
}

/// Decode a data: URL payload flagged `;base64`. Matches the Chromium shape
/// the classic-script decoder already implements: ASCII whitespace stripped,
/// stray `=` before the tail rejected, missing padding tolerated, and a
/// length ≡ 1 (mod 4) is a hard error rather than garbage execution.
fn decode_base64_payload(payload: &str) -> Result<Vec<u8>, ModuleLoaderError> {
    let encoded: String = payload
        .chars()
        .filter(|c| !c.is_ascii_whitespace())
        .collect();
    let stripped = encoded.trim_end_matches('=');
    if encoded.len() - stripped.len() > 2
        || stripped.len() % 4 == 1
        || !stripped
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/')
    {
        return Err(io_err(
            "Invalid base64 payload in module data: URL".to_string(),
        ));
    }
    let mut padded = stripped.to_string();
    while !padded.len().is_multiple_of(4) {
        padded.push('=');
    }
    BASE64
        .decode(padded.as_bytes())
        .map_err(|e| io_err(format!("Invalid base64 payload in module data: URL: {}", e)))
}

/// Build a module source from a `data:` URL. Mirrors the JS-side
/// fetch()/classic-script decoders (b12405d, f841205) with the one module-
/// specific addition: the MIME essence must be a JavaScript type.
fn data_module_source(
    _module_specifier: &ModuleSpecifier,
    url: &str,
) -> Result<ModuleSource, ModuleLoaderError> {
    let comma = url
        .find(',')
        .ok_or_else(|| io_err(format!("Invalid data: module URL (no comma): {}", url)))?;
    // The scheme is `data:`, so index 5 is the first meta byte.
    let meta = &url[5..comma];
    let after = &url[comma + 1..];
    // A fragment is URL syntax, not payload: strip it before any decoding
    // (a %23 escape inside the payload decodes to a literal '#').
    let payload = match after.find('#') {
        Some(frag) => &after[..frag],
        None => after,
    };
    let mime = meta.split(';').next().unwrap_or("");
    let base64 = meta.split(';').any(|p| p.eq_ignore_ascii_case("base64"));
    if !module_mime_allowed(mime) {
        return Err(io_err(format!(
            "Refused to execute module from {}: MIME type ({}) is not a JavaScript MIME type",
            url,
            if mime.is_empty() { "text/plain" } else { mime }
        )));
    }
    let bytes = if base64 {
        decode_base64_payload(payload)?
    } else {
        percent_decode(payload)
    };
    // Same cap as the streaming HTTP path: the page controls module URLs,
    // so a data: URL concatenated to gigabytes must reject, not OOM.
    let limit = crate::ops::fetch_body_byte_limit();
    if bytes.len() > limit {
        return Err(io_err(format!(
            "Module {} body exceeds limit of {} bytes",
            url, limit
        )));
    }
    let code = String::from_utf8_lossy(&bytes).into_owned();
    Ok(ModuleSource { code })
}

/// Resolve a `blob:` module from the Rust-side mirror of
/// `URL.createObjectURL`. Same MIME gate as data: (Chrome refuses blob
/// modules whose type is not a JavaScript MIME), and a revoked or unknown
/// URL is a catchable rejection.
fn blob_module_source(
    _module_specifier: &ModuleSpecifier,
    url: &str,
    blob_store: &RefCell<HashMap<String, (Vec<u8>, String)>>,
) -> Result<ModuleSource, ModuleLoaderError> {
    let entry = blob_store.borrow().get(url).cloned();
    let (bytes, mime) = entry.ok_or_else(|| {
        io_err(format!(
            "Failed to fetch module {}: blob URL not found (revoked or never created)",
            url
        ))
    })?;
    if !module_mime_allowed(&mime) {
        return Err(io_err(format!(
            "Refused to execute module from {}: MIME type ({}) is not a JavaScript MIME type",
            url,
            if mime.is_empty() { "text/plain" } else { &mime }
        )));
    }
    let code = String::from_utf8_lossy(&bytes).into_owned();
    Ok(ModuleSource { code })
}

impl ModuleLoader for DitingModuleLoader {
    fn resolve(
        &self,
        specifier: &str,
        referrer: &str,
    ) -> Result<ModuleSpecifier, ModuleLoaderError> {
        // The module machinery represents the root passed to
        // load_side_es_module with a synthetic "." referrer. A browser
        // resolves <script type=module src> as a resource URL before it
        // starts a graph; the document import map must not remap that root
        // URL.
        if referrer == "." {
            return resolve_import(specifier, &self.base_url)
                .map_err(|error| io_err(error.to_string()));
        }

        // V8 hands the host callback the import() call site's resource
        // name; inside indirect-eval code (inline page scripts run through
        // `(0, eval)` in script_prep) that value is `undefined`, and
        // to_rust_string_lossy stringifies it as "undefined". Treat it as
        // no-referrer — same as the bracketed internal names — and resolve
        // against the document (Anubis v1.28's dynamic main.mjs loader and
        // power-z.cn's magpie bridge both import() from inline eval code).
        let base = if referrer.is_empty()
            || referrer.starts_with('<')
            || referrer == "about:blank"
            || referrer == "undefined"
        {
            &self.base_url
        } else {
            referrer
        };

        let base = ModuleSpecifier::parse(base)
            .map_err(|e| io_err(format!("Invalid module referrer {}: {}", base, e)))?;
        self.import_map
            .try_borrow_mut()
            .map_err(|_| io_err("Import map is already borrowed".to_string()))?
            .resolve(specifier, &base)
            .map_err(io_err)
    }

    fn load(
        &self,
        module_specifier: &ModuleSpecifier,
        _maybe_referrer: Option<&str>,
    ) -> ModuleLoadResponse {
        let url = module_specifier.to_string();
        // data:/blob: resolve locally — no HTTP client can fetch either
        // scheme. fetch()/XHR and classic scripts already handle both on the
        // JS side (b12405d, f841205); the module path (import() and
        // `<script type=module>`) used to die in validate_fetch_url/the client.
        // Both are synchronous: no network, and the blob mirror is a
        // same-thread Rc (load() runs on the JS thread).
        match module_specifier.scheme() {
            "data" => {
                return ModuleLoadResponse::Sync(data_module_source(module_specifier, &url));
            }
            "blob" => {
                return ModuleLoadResponse::Sync(blob_module_source(
                    module_specifier,
                    &url,
                    &self.blob_store,
                ));
            }
            _ => {}
        }
        // 1. Per-document cache hit (e.g. from <link rel=modulepreload> or an
        //    earlier import of the same chunk): return synchronously, 0 RTT.
        let cached = self.cache.borrow().ready.get(&url).cloned();
        if let Some(code) = cached {
            return ModuleLoadResponse::Sync(Ok(format_module_source(&url, code)));
        }

        // 2. Singleflight dedup: if another concurrent import() is already
        //    fetching this exact URL, attach a oneshot waiter instead of
        //    firing a duplicate HTTP request over the wire.
        let waiter_rx = {
            let mut cache = self.cache.borrow_mut();
            if let Some(waiters) = cache.inflight.get_mut(&url) {
                let (tx, rx) = tokio::sync::oneshot::channel();
                waiters.push(tx);
                Some(rx)
            } else {
                cache.inflight.insert(url.clone(), Vec::new());
                None
            }
        };
        if let Some(rx) = waiter_rx {
            return ModuleLoadResponse::Async(Pin::from(Box::new(async move {
                match rx.await {
                    Ok(Ok(code)) => Ok(format_module_source(&url, code)),
                    Ok(Err(e)) => Err(io_err(e)),
                    Err(_) => Err(io_err(format!("Module fetch cancelled for {}", url))),
                }
            })));
        }

        // Capture the loader's proxy here so the async closure below owns a
        // plain Option<String> rather than borrowing &self across an `await`.
        let proxy_url = self.proxy_url.clone();
        let stealth_client = self.stealth_client.borrow().clone();
        let referrer = self.base_url.clone();
        let cache = self.cache.clone();

        ModuleLoadResponse::Async(Pin::from(Box::new(async move {
            let guard = InflightGuard {
                cache,
                url: url.clone(),
                finished: false,
            };
            let result =
                fetch_module_code(&url, &referrer, proxy_url.as_deref(), stealth_client).await;
            guard.finish(&result);
            match result {
                Ok(code) => Ok(format_module_source(&url, code)),
                Err(e) => Err(io_err(e)),
            }
        })))
    }
}

async fn fetch_module_code(
    url: &str,
    referrer: &str,
    proxy_url: Option<&str>,
    stealth_client: Option<std::sync::Arc<diting_net::HttpClient>>,
) -> Result<String, String> {
    // Same page-reachable policy as fetch()/XHR (obscura #849):
    // dynamic import() must not reach file:// or private/internal
    // hosts just because it took the module-loader path.
    let specifier =
        ModuleSpecifier::parse(url).map_err(|e| format!("Invalid module URL {}: {}", url, e))?;
    if let Err(reason) = crate::ops::validate_fetch_url(&specifier) {
        return Err(format!("Failed to fetch module {}: {}", url, reason));
    }

    if let Some(hc) = stealth_client {
        let resp = hc
            .fetch_with_callbacks(
                &specifier,
                None,
                diting_net::ResourceType::ModuleScript,
                Some(referrer),
            )
            .await
            .map_err(|e| format!("Failed to fetch module {}: {}", url, e))?;
        if !(200..300).contains(&resp.status) {
            return Err(format!("Module {} returned HTTP {}", url, resp.status));
        }
        if resp.body.len() > crate::ops::fetch_body_byte_limit() {
            return Err(format!(
                "Module {} response body exceeded limit of {} bytes",
                url,
                crate::ops::fetch_body_byte_limit()
            ));
        }
        return Ok(String::from_utf8_lossy(&resp.body).into_owned());
    }

    // Reuse the process-wide cached client (same one op_fetch_url uses).
    let client = crate::ops::cached_request_client(proxy_url)?;

    tracing::debug!(
        "Loading ES module: {} (proxy: {})",
        url,
        proxy_url.unwrap_or("direct")
    );

    let mut resp = client
        .get(url)
        .header("Accept", "application/javascript, text/javascript, */*")
        .send()
        .await
        .map_err(|e| format!("Failed to fetch module {}: {}", url, e))?;

    if !resp.status().is_success() {
        return Err(format!("Module {} returned HTTP {}", url, resp.status()));
    }

    let body_limit = crate::ops::fetch_body_byte_limit();
    if let Some(len) = resp
        .headers()
        .get(diting_net::wire::header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<usize>().ok())
    {
        if len > body_limit {
            return Err(format!(
                "Module {} response body too large: content-length {} exceeds limit {} bytes",
                url, len, body_limit
            ));
        }
    }
    let mut code_bytes: Vec<u8> = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| format!("Failed to read module body {}: {}", url, e))?
    {
        code_bytes.extend_from_slice(&chunk);
        if code_bytes.len() > body_limit {
            return Err(format!(
                "Module {} response body exceeded limit of {} bytes",
                url, body_limit
            ));
        }
    }
    Ok(String::from_utf8_lossy(&code_bytes).into_owned())
}

/// MODULE_TRACE bracketing + ModuleSource build.
fn format_module_source(url: &str, code: String) -> ModuleSource {
    let code = if std::env::var("DITING_MODULE_TRACE").is_ok() {
        format!("console.log(\"MODULE_ENTER:{url}\");\n{code}\nconsole.log(\"MODULE_EXIT:{url}\");")
    } else {
        code
    };
    ModuleSource { code }
}

#[cfg(test)]
mod tests {
    use super::*;

    // The dynamic-import host callback stringifies an `undefined` resource
    // name (import() called from indirect-eval code — inline page scripts in
    // script_prep run through `(0, eval)`): "undefined" must be treated as
    // no-referrer and resolve against the document. Anubis v1.28's main.mjs
    // loader and power-z.cn's magpie bridge both import() that way.
    #[test]
    fn dynamic_import_undefined_referrer_falls_back_to_document() {
        let loader = DitingModuleLoader::new("https://example.com/page/");
        let spec = loader
            .resolve("https://example.com/static/main.mjs", "undefined")
            .expect("undefined referrer resolves against the document URL");
        assert_eq!(spec.to_string(), "https://example.com/static/main.mjs");
    }

    #[test]
    fn relative_specifier_under_undefined_referrer_resolves() {
        let loader = DitingModuleLoader::new("https://example.com/page/");
        let spec = loader
            .resolve("./mod.js", "undefined")
            .expect("relative specifier resolves against the document URL");
        assert_eq!(spec.to_string(), "https://example.com/page/mod.js");
    }

    #[test]
    fn seeded_module_cache_serves_synchronously_and_clears() {
        let loader = DitingModuleLoader::new("https://example.com/page/");
        let spec = ModuleSpecifier::parse("https://example.com/_nuxt/chunk.js").unwrap();
        loader.seed_cache(spec.to_string(), "export const x = 42;".to_string());
        match loader.load(&spec, None) {
            ModuleLoadResponse::Sync(Ok(src)) => assert_eq!(src.code, "export const x = 42;"),
            _ => panic!("expected synchronous cache hit"),
        }
        loader.clear_cache();
        assert!(loader.cache.borrow().ready.is_empty());
    }
}
