use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::pin::Pin;
use std::rc::Rc;

use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};

use diting_runtime::modules::resolve_import;
use diting_runtime::modules::ModuleLoadResponse;
use diting_runtime::modules::ModuleLoader;
use diting_runtime::modules::ModuleLoaderError;
use diting_runtime::modules::ModuleSource;
use diting_runtime::modules::RequestedModuleType;
use url::Url as ModuleSpecifier;

use crate::import_map::ImportMap;

#[derive(Clone, Debug)]
struct ActiveScriptMeta {
    base_url: String,
    nonce: Option<String>,
}

#[derive(Default)]
struct ActiveScriptRegistry {
    stack: Vec<ActiveScriptMeta>,
    by_referrer: HashMap<String, ActiveScriptMeta>,
    doc_base_override: Option<String>,
}

thread_local! {
    static ACTIVE_SCRIPT_REGISTRIES: RefCell<HashMap<usize, ActiveScriptRegistry>> =
        RefCell::new(HashMap::new());
}

fn import_map_key(import_map: &Rc<RefCell<ImportMap>>) -> usize {
    Rc::as_ptr(import_map) as usize
}

pub fn script_ctx_push(import_map: &Rc<RefCell<ImportMap>>, base_url: &str, nonce: &str) {
    let key = import_map_key(import_map);
    let meta = ActiveScriptMeta {
        base_url: base_url.to_string(),
        nonce: (!nonce.is_empty()).then(|| nonce.to_string()),
    };
    ACTIVE_SCRIPT_REGISTRIES.with(|map| {
        let mut regs = map.borrow_mut();
        let reg = regs.entry(key).or_default();
        if reg.stack.len() < 256 {
            reg.stack.push(meta);
        }
    });
}

pub fn script_ctx_pop(import_map: &Rc<RefCell<ImportMap>>) {
    let key = import_map_key(import_map);
    ACTIVE_SCRIPT_REGISTRIES.with(|map| {
        let mut regs = map.borrow_mut();
        if let Some(reg) = regs.get_mut(&key) {
            reg.stack.pop();
        }
    });
}

pub fn script_ctx_reg(
    import_map: &Rc<RefCell<ImportMap>>,
    referrer: &str,
    base_url: &str,
    nonce: &str,
) {
    if referrer.is_empty() {
        return;
    }
    let key = import_map_key(import_map);
    let meta = ActiveScriptMeta {
        base_url: base_url.to_string(),
        nonce: (!nonce.is_empty()).then(|| nonce.to_string()),
    };
    ACTIVE_SCRIPT_REGISTRIES.with(|map| {
        let mut regs = map.borrow_mut();
        let reg = regs.entry(key).or_default();
        if reg.by_referrer.len() < 4096 {
            reg.by_referrer.insert(referrer.to_string(), meta);
        }
    });
}

pub fn script_ctx_set_doc_base(import_map: &Rc<RefCell<ImportMap>>, doc_base: &str) {
    let key = import_map_key(import_map);
    ACTIVE_SCRIPT_REGISTRIES.with(|map| {
        let mut regs = map.borrow_mut();
        let reg = regs.entry(key).or_default();
        reg.doc_base_override = (!doc_base.is_empty()).then(|| doc_base.to_string());
    });
}

#[derive(Clone, Debug)]
pub struct CachedModuleEntry {
    pub code: String,
    pub final_url: String,
    pub content_type: String,
}

/// Handle to a speculatively preloaded transitive ES module spawned alongside
/// stylesheet fetches (`PreloadedModuleGraph`). Handed into `DitingModuleLoader`
/// so `load_with_type` awaits an already-in-flight HTTP/2 transfer instead of
/// aborting and restarting it; dropping aborts any unconsumed background task.
pub struct PreloadedModuleHandle {
    pub rx: tokio::sync::watch::Receiver<Option<Result<CachedModuleEntry, String>>>,
    pub _abort_guard: Option<std::sync::Arc<crate::ops::AbortOnDrop>>,
}

const MAX_CACHED_MODULES: usize = 2048;
const MAX_CACHED_MODULE_BYTES: usize = 64 * 1024 * 1024;
const MAX_INFLIGHT_MODULES: usize = 64;
const MAX_INFLIGHT_WAITERS_PER_URL: usize = 256;

type ModuleCacheKey = (String, RequestedModuleType);
type ModuleWaiter = tokio::sync::oneshot::Sender<Result<CachedModuleEntry, String>>;

#[derive(Default)]
struct ModuleCache {
    /// Completed and validated module responses keyed by `(requested_url, module_type)`
    /// for the current document (seeded by `<link rel="modulepreload">` /
    /// `<script type=module>` prefetch for JavaScript and populated ONLY after
    /// `validate_and_synthesize_module_source` succeeds so failed MIME/parse
    /// responses never poison subsequent retries or other module types).
    ready: HashMap<ModuleCacheKey, CachedModuleEntry>,
    ready_bytes: usize,
    /// In-flight speculative transitive module prefetches handed off from
    /// `PreloadedModuleGraph` without aborting their active HTTP/2 streams.
    preloaded: HashMap<String, PreloadedModuleHandle>,
    /// Singleflight waiters subscribed to an in-flight network fetch for the
    /// same `(URL, module_type)` so concurrent dynamic `import()` graphs share
    /// one HTTP request without cross-type interference.
    inflight: HashMap<ModuleCacheKey, Vec<ModuleWaiter>>,
}

impl ModuleCache {
    fn insert_ready(
        &mut self,
        url: String,
        module_type: RequestedModuleType,
        entry: CachedModuleEntry,
    ) {
        let key = (url, module_type);
        let sz = entry.code.len();
        if sz > MAX_CACHED_MODULE_BYTES {
            return;
        }
        let existing_sz = self.ready.get(&key).map_or(0, |e| e.code.len());
        let within_count = self.ready.contains_key(&key) || self.ready.len() < MAX_CACHED_MODULES;
        let next_bytes = self
            .ready_bytes
            .saturating_sub(existing_sz)
            .saturating_add(sz);
        if within_count && next_bytes <= MAX_CACHED_MODULE_BYTES {
            self.ready_bytes = next_bytes;
            self.ready.insert(key, entry);
        }
    }
}

struct InflightGuard {
    cache: Rc<RefCell<ModuleCache>>,
    key: (String, RequestedModuleType),
    finished: bool,
}

impl InflightGuard {
    fn finish(mut self, result: &Result<CachedModuleEntry, String>) {
        self.finished = true;
        let waiters = self
            .cache
            .borrow_mut()
            .inflight
            .remove(&self.key)
            .unwrap_or_default();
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
                .remove(&self.key)
                .unwrap_or_default();
            let err = Err(format!("Module fetch cancelled for {}", self.key.0));
            for tx in waiters {
                let _ = tx.send(err.clone());
            }
        }
    }
}

pub struct DitingModuleLoader {
    pub base_url: String,
    /// Updated when `JsRuntime::set_url` / `attach_document` changes the
    /// document URL after runtime creation so `resolve`, `blob:`, and dynamic
    /// module CORS checks see the live document origin.
    dynamic_base_url: RefCell<Option<String>>,
    /// Storage partition key for `blob:` URL isolation (non-empty for opaque
    /// `data:` workers so they cannot load parent or sibling opaque blobs).
    blob_partition_key: RefCell<String>,
    /// Proxy URL threaded through to every dynamic ES-module fetch (#139).
    /// `None` keeps the pre-#139 direct-connection behaviour for callers
    /// that haven't been updated.
    pub proxy_url: Option<String>,
    /// Document import maps, shared with JsState and the runtime so parser
    /// scripts, dynamically inserted maps and this loader all see one map.
    pub(crate) import_map: Rc<RefCell<ImportMap>>,
    /// Lossless cross-Isolate `blob:` URL registry shared across the main Page
    /// Isolate and all Dedicated/Nested Worker Isolates (`v0.15.0`).
    pub blob_store: diting_runtime::worker_bridge::SharedBlobRegistry,
    /// The page's context `HttpClient` (handles both plain and stealth pages,
    /// cookies, redirects, and auto-proxy routing). `None` only in standalone
    /// `JsRuntime` unit tests with no owning page.
    pub(crate) http_client: RefCell<Option<std::sync::Arc<diting_net::HttpClient>>>,
    /// Per-document module source cache + in-flight singleflight dedup table.
    cache: Rc<RefCell<ModuleCache>>,
    /// CDP Network.setBlockedURLs patterns enforced on module fetches and redirect hops.
    blocked_urls: RefCell<Vec<String>>,
    /// Document CSP policy list shared with `JsState::csp` for dynamic & transitive module checks.
    csp: RefCell<Rc<RefCell<crate::security::CspPolicyList>>>,
    /// Synchronous `blob:` snapshots captured at `resolve()` time so immediate
    /// `URL.revokeObjectURL(u)` after `import(u)` still resolves per Fetch/HTML spec.
    blob_snapshots:
        RefCell<HashMap<String, VecDeque<Option<diting_runtime::worker_bridge::SharedBlobEntry>>>>,
    /// Active script nonces captured synchronously at `resolve()` time for `load_with_type`.
    pending_import_nonces: RefCell<HashMap<String, VecDeque<Option<String>>>>,
}

impl Drop for DitingModuleLoader {
    fn drop(&mut self) {
        let key = import_map_key(&self.import_map);
        ACTIVE_SCRIPT_REGISTRIES.with(|map| {
            map.borrow_mut().remove(&key);
        });
    }
}

impl DitingModuleLoader {
    pub fn new(base_url: &str) -> Self {
        Self::with_proxy(base_url, None)
    }

    pub fn with_proxy(base_url: &str, proxy_url: Option<String>) -> Self {
        let import_map = Rc::new(RefCell::new(ImportMap::default()));
        let blob_store = diting_runtime::worker_bridge::SharedBlobRegistry::new();
        Self::with_proxy_and_import_map(base_url, proxy_url, import_map, blob_store)
    }

    pub(crate) fn with_proxy_and_import_map(
        base_url: &str,
        proxy_url: Option<String>,
        import_map: Rc<RefCell<ImportMap>>,
        blob_store: diting_runtime::worker_bridge::SharedBlobRegistry,
    ) -> Self {
        DitingModuleLoader {
            base_url: base_url.to_string(),
            dynamic_base_url: RefCell::new(None),
            blob_partition_key: RefCell::new(String::new()),
            proxy_url,
            import_map,
            blob_store,
            http_client: RefCell::new(None),
            cache: Rc::new(RefCell::new(ModuleCache::default())),
            blocked_urls: RefCell::new(Vec::new()),
            csp: RefCell::new(Rc::new(RefCell::new(
                crate::security::CspPolicyList::default(),
            ))),
            blob_snapshots: RefCell::new(HashMap::new()),
            pending_import_nonces: RefCell::new(HashMap::new()),
        }
    }

    pub(crate) fn set_blocked_urls(&self, patterns: Vec<String>) {
        *self.blocked_urls.borrow_mut() = patterns;
    }

    pub(crate) fn set_csp_ref(&self, csp: Rc<RefCell<crate::security::CspPolicyList>>) {
        *self.csp.borrow_mut() = csp;
    }

    pub(crate) fn set_base_url(&self, url: &str) {
        *self.dynamic_base_url.borrow_mut() = Some(url.to_string());
    }

    pub(crate) fn set_blob_partition_key(&self, key: String) {
        *self.blob_partition_key.borrow_mut() = key;
    }

    fn effective_base_url(&self) -> String {
        self.dynamic_base_url
            .borrow()
            .clone()
            .unwrap_or_else(|| self.base_url.clone())
    }

    pub(crate) fn set_http_client(&self, client: std::sync::Arc<diting_net::HttpClient>) {
        *self.http_client.borrow_mut() = Some(client);
    }

    pub(crate) fn seed_cache_entry(&self, url: String, entry: CachedModuleEntry) {
        let mut cache = self.cache.borrow_mut();
        cache.preloaded.remove(&url);
        let js_ty = RequestedModuleType::JavaScript;
        if entry.final_url != url {
            cache.preloaded.remove(&entry.final_url);
            let fk = (entry.final_url.clone(), js_ty);
            if !cache.ready.contains_key(&fk) {
                cache.insert_ready(entry.final_url.clone(), js_ty, entry.clone());
            }
        }
        cache.insert_ready(url, js_ty, entry);
    }

    pub(crate) fn seed_preloaded_handles(&self, handles: HashMap<String, PreloadedModuleHandle>) {
        let mut cache = self.cache.borrow_mut();
        let js_ty = RequestedModuleType::JavaScript;
        for (url, handle) in handles {
            if cache.ready.contains_key(&(url.clone(), js_ty)) {
                continue;
            }
            let ready_entry = handle
                .rx
                .borrow()
                .as_ref()
                .and_then(|res| res.as_ref().ok().cloned());
            if let Some(entry) = ready_entry {
                let fk = (entry.final_url.clone(), js_ty);
                if entry.final_url != url && !cache.ready.contains_key(&fk) {
                    cache.insert_ready(entry.final_url.clone(), js_ty, entry.clone());
                }
                cache.insert_ready(url, js_ty, entry);
            } else {
                cache.preloaded.entry(url).or_insert(handle);
            }
        }
    }

    /// Promote any completed speculative module preloads into `cache.ready`
    /// and drop still-pending unconsumed handles (firing `AbortOnDrop` so
    /// unimported hung/trickling `modulepreload` streams cannot keep
    /// `http_client.active_requests()` elevated through post-load settle and
    /// `NetworkIdle`).
    pub(crate) fn clear_pending_preloaded_handles(&self) {
        let mut cache = self.cache.borrow_mut();
        let js_ty = RequestedModuleType::JavaScript;
        let pending = std::mem::take(&mut cache.preloaded);
        for (url, handle) in pending {
            let ready_entry = handle
                .rx
                .borrow()
                .as_ref()
                .and_then(|res| res.as_ref().ok().cloned());
            if let Some(entry) = ready_entry {
                if !cache.ready.contains_key(&(url.clone(), js_ty)) {
                    let fk = (entry.final_url.clone(), js_ty);
                    if entry.final_url != url && !cache.ready.contains_key(&fk) {
                        cache.insert_ready(entry.final_url.clone(), js_ty, entry.clone());
                    }
                    cache.insert_ready(url, js_ty, entry);
                }
            }
        }
    }

    pub(crate) fn clear_cache(&self) {
        let mut cache = self.cache.borrow_mut();
        cache.ready.clear();
        cache.ready_bytes = 0;
        cache.preloaded.clear();
        cache.inflight.clear();
    }

    fn snapshot_blob_url(&self, url: &str, base_url: &str) {
        let caller_origin = url::Url::parse(base_url)
            .ok()
            .map(|u| u.origin().ascii_serialization())
            .unwrap_or_default();
        let part_key = self.blob_partition_key.borrow().clone();
        let effective_part: &str = if !part_key.is_empty() {
            &part_key
        } else if !caller_origin.is_empty() && caller_origin != "null" {
            &caller_origin
        } else if caller_origin == "null" {
            "top-local"
        } else {
            ""
        };
        let entry = self
            .blob_store
            .get_for_context(url, &caller_origin, effective_part);
        let mut snaps = self.blob_snapshots.borrow_mut();
        let q = snaps.entry(url.to_string()).or_default();
        if q.len() < 64 {
            q.push_back(entry);
        }
    }

    fn take_blob_snapshot(
        &self,
        url: &str,
    ) -> Option<Option<diting_runtime::worker_bridge::SharedBlobEntry>> {
        let mut snaps = self.blob_snapshots.borrow_mut();
        let out = snaps.get_mut(url).and_then(VecDeque::pop_front);
        if snaps.get(url).is_some_and(VecDeque::is_empty) {
            snaps.remove(url);
        }
        out
    }

    fn record_import_nonce(&self, url: &str, nonce: Option<String>) {
        let mut map = self.pending_import_nonces.borrow_mut();
        let q = map.entry(url.to_string()).or_default();
        if q.len() < 64 {
            q.push_back(nonce);
        }
    }

    fn take_import_nonce(&self, url: &str) -> Option<String> {
        let from_q = {
            let mut map = self.pending_import_nonces.borrow_mut();
            let hit = map.get_mut(url).and_then(VecDeque::pop_front);
            if map.get(url).is_some_and(VecDeque::is_empty) {
                map.remove(url);
            }
            hit
        };
        if let Some(n) = from_q {
            return n;
        }
        let key = import_map_key(&self.import_map);
        ACTIVE_SCRIPT_REGISTRIES.with(|m| {
            let regs = m.borrow();
            let reg = regs.get(&key)?;
            reg.by_referrer
                .get(url)
                .and_then(|meta| meta.nonce.clone())
                .or_else(|| reg.stack.last().and_then(|meta| meta.nonce.clone()))
        })
    }
}

fn io_err(msg: String) -> ModuleLoaderError {
    // Our machinery only renders the message (diting_runtime::modules).
    ModuleLoaderError::generic(msg)
}

fn trim_html_ascii_whitespace(value: &str) -> &str {
    value.trim_matches(|ch: char| matches!(ch, '\t' | '\n' | '\u{000C}' | '\r' | ' '))
}

/// Extract lowercase MIME essence (stripping `;parameters` and HTML ASCII whitespace).
pub fn mime_essence(raw: &str) -> String {
    trim_html_ascii_whitespace(raw.split(';').next().unwrap_or("")).to_ascii_lowercase()
}

/// All 16 WHATWG MIME Sniffing §4.2 JavaScript MIME essences.
pub fn is_javascript_mime_essence(raw: &str) -> bool {
    matches!(
        mime_essence(raw).as_str(),
        "application/ecmascript"
            | "application/javascript"
            | "application/x-ecmascript"
            | "application/x-javascript"
            | "text/ecmascript"
            | "text/javascript"
            | "text/javascript1.0"
            | "text/javascript1.1"
            | "text/javascript1.2"
            | "text/javascript1.3"
            | "text/javascript1.4"
            | "text/javascript1.5"
            | "text/jscript"
            | "text/livescript"
            | "text/x-ecmascript"
            | "text/x-javascript"
    )
}

fn is_exact_javascript_mime_essence(raw: &str) -> bool {
    !raw.contains(';') && is_javascript_mime_essence(raw)
}

pub fn is_json_mime_essence(raw: &str) -> bool {
    diting_runtime::modules::is_valid_json_mime(raw)
}

pub fn is_css_mime_essence(raw: &str) -> bool {
    mime_essence(raw) == "text/css"
}

/// Classify a `<script>` element per WHATWG HTML §4.12.1.1 steps 8-19.
/// Returns `"classic"`, `"module"`, `"importmap"`, or `"datablock"`.
pub fn classify_script_attributes(
    type_attr: Option<&str>,
    language_attr: Option<&str>,
    for_attr: Option<&str>,
    event_attr: Option<&str>,
) -> &'static str {
    let kind = if let Some(raw_type) = type_attr {
        if raw_type.is_empty() {
            "classic"
        } else {
            let trimmed = trim_html_ascii_whitespace(raw_type);
            if trimmed.is_empty() {
                "datablock"
            } else if is_exact_javascript_mime_essence(trimmed) {
                "classic"
            } else if trimmed.eq_ignore_ascii_case("module") {
                "module"
            } else if trimmed.eq_ignore_ascii_case("importmap") {
                "importmap"
            } else {
                "datablock"
            }
        }
    } else if let Some(lang) = language_attr {
        if lang.is_empty() {
            "classic"
        } else {
            let candidate = format!("text/{lang}");
            if !candidate.contains(';')
                && candidate
                    .trim_matches(|ch: char| matches!(ch, '\t' | '\n' | '\u{000C}' | '\r' | ' '))
                    == candidate
                && is_exact_javascript_mime_essence(&candidate)
            {
                "classic"
            } else {
                "datablock"
            }
        }
    } else {
        "classic"
    };

    if kind == "classic" {
        if let (Some(for_val), Some(ev_val)) = (for_attr, event_attr) {
            let for_trimmed = trim_html_ascii_whitespace(for_val);
            let ev_trimmed = trim_html_ascii_whitespace(ev_val).to_ascii_lowercase();
            if !for_trimmed.eq_ignore_ascii_case("window")
                || !matches!(ev_trimmed.as_str(), "onload" | "onload()")
            {
                return "datablock";
            }
        }
    }
    kind
}

fn validate_and_synthesize_module_source(
    requested_url: &str,
    entry: CachedModuleEntry,
    module_type: RequestedModuleType,
) -> Result<ModuleSource, ModuleLoaderError> {
    let raw_mime = entry.content_type.trim();
    let display_mime = if raw_mime.is_empty() {
        "text/plain"
    } else {
        raw_mime
    };
    let module_url_found = (entry.final_url != requested_url)
        .then(|| ModuleSpecifier::parse(&entry.final_url).ok())
        .flatten();

    match module_type {
        RequestedModuleType::JavaScript => {
            if !is_javascript_mime_essence(raw_mime) {
                return Err(io_err(format!(
                    "Refused to execute module from {}: MIME type ({}) is not a JavaScript MIME type",
                    entry.final_url, display_mime
                )));
            }
            Ok(format_module_source(
                &entry.final_url,
                entry.code,
                module_url_found,
            ))
        }
        RequestedModuleType::Json => {
            if !is_json_mime_essence(raw_mime) {
                return Err(io_err(format!(
                    "Refused to load JSON module from {}: MIME type ({}) is not a JSON MIME type",
                    entry.final_url, display_mime
                )));
            }
            let stripped = entry.code.strip_prefix('\u{FEFF}').unwrap_or(&entry.code);
            if let Err(e) = serde_json::from_str::<serde_json::Value>(stripped) {
                let err_msg = e.to_string();
                if !err_msg.contains("surrogate") {
                    let safe_msg = err_msg.replace("*/", "* /");
                    return Ok(ModuleSource {
                        code: format!("/* Invalid JSON module: {safe_msg} */\nexport default (;\n"),
                        module_url_found,
                    });
                }
            }
            let escaped = serde_json::to_string(stripped).map_err(|e| {
                io_err(format!(
                    "Failed to serialize JSON module {}: {}",
                    entry.final_url, e
                ))
            })?;
            let code = format!(
                "const __diting_json = JSON.parse({escaped});\nexport default __diting_json;\n"
            );
            Ok(ModuleSource {
                code,
                module_url_found,
            })
        }
        RequestedModuleType::Css => {
            if !is_css_mime_essence(raw_mime) {
                return Err(io_err(format!(
                    "Refused to load CSS module from {}: MIME type ({}) is not text/css",
                    entry.final_url, display_mime
                )));
            }
            let escaped = serde_json::to_string(&entry.code).map_err(|e| {
                io_err(format!(
                    "Failed to serialize CSS module {}: {}",
                    entry.final_url, e
                ))
            })?;
            let code = format!(
                "const __diting_sheet = new CSSStyleSheet();\n__diting_sheet.replaceSync({escaped});\nexport default __diting_sheet;\n"
            );
            Ok(ModuleSource {
                code,
                module_url_found,
            })
        }
        RequestedModuleType::Text => {
            // Text modules accept any MIME type (no MIME restriction per spec).
            // Raw bytes were already UTF-8 decoded stripping only a single UTF-8 BOM.
            let escaped = serde_json::to_string(&entry.code).map_err(|e| {
                io_err(format!(
                    "Failed to serialize text module {}: {}",
                    entry.final_url, e
                ))
            })?;
            let code = format!("export default {escaped};\n");
            Ok(ModuleSource {
                code,
                module_url_found,
            })
        }
    }
}

fn percent_decode(payload: &str) -> Vec<u8> {
    diting_env::percent_decode_bytes(payload)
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
    module_type: RequestedModuleType,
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
    // Reject obviously oversized data: payloads before decoding to prevent
    // transient multi-hundred-MB spikes before the post-decode check.
    let limit = crate::ops::fetch_body_byte_limit();
    let max_raw = if base64 {
        limit.saturating_mul(2)
    } else {
        limit.saturating_mul(3)
    };
    if payload.len() > max_raw {
        return Err(io_err(format!(
            "Module {} body exceeds limit of {} bytes",
            url, limit
        )));
    }
    let bytes = if base64 {
        decode_base64_payload(payload)?
    } else {
        percent_decode(payload)
    };
    if bytes.len() > limit {
        return Err(io_err(format!(
            "Module {} body exceeds limit of {} bytes",
            url, limit
        )));
    }
    let code = diting_runtime::modules::decode_utf8_bom_only(&bytes);
    validate_and_synthesize_module_source(
        url,
        CachedModuleEntry {
            code,
            final_url: url.to_string(),
            content_type: mime.to_string(),
        },
        module_type,
    )
}

/// Resolve a `blob:` module from the shared cross-Isolate `SharedBlobRegistry`.
/// Same MIME gate as data: (Chrome refuses blob modules whose type does not
/// match the requested module type), and a revoked or unknown URL is a
/// catchable rejection.
fn blob_module_source(
    _module_specifier: &ModuleSpecifier,
    url: &str,
    base_url: &str,
    partition_key: &str,
    blob_store: &diting_runtime::worker_bridge::SharedBlobRegistry,
    snapped: Option<Option<diting_runtime::worker_bridge::SharedBlobEntry>>,
    module_type: RequestedModuleType,
) -> Result<ModuleSource, ModuleLoaderError> {
    let entry_opt = match snapped {
        Some(s) => s,
        None => {
            let caller_origin = url::Url::parse(base_url)
                .ok()
                .map(|u| u.origin().ascii_serialization())
                .unwrap_or_default();
            let effective_part: &str = if !partition_key.is_empty() {
                partition_key
            } else if !caller_origin.is_empty() && caller_origin != "null" {
                &caller_origin
            } else if caller_origin == "null" {
                "top-local"
            } else {
                ""
            };
            blob_store.get_for_context(url, &caller_origin, effective_part)
        }
    };
    let entry = entry_opt.ok_or_else(|| {
        io_err(format!(
            "Failed to fetch module {}: blob URL not found (revoked, cross-origin, or never created)",
            url
        ))
    })?;
    let code = diting_runtime::modules::decode_utf8_bom_only(&entry.bytes);
    validate_and_synthesize_module_source(
        url,
        CachedModuleEntry {
            code,
            final_url: url.to_string(),
            content_type: entry.mime,
        },
        module_type,
    )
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
        let eff_base = self.effective_base_url();
        let reg_key = import_map_key(&self.import_map);
        if referrer == "." {
            let resolved =
                resolve_import(specifier, &eff_base).map_err(|error| io_err(error.to_string()))?;
            let nonce = ACTIVE_SCRIPT_REGISTRIES.with(|m| {
                let regs = m.borrow();
                let reg = regs.get(&reg_key)?;
                reg.by_referrer
                    .get(resolved.as_str())
                    .and_then(|meta| meta.nonce.clone())
                    .or_else(|| reg.stack.last().and_then(|meta| meta.nonce.clone()))
            });
            if resolved.scheme() == "blob" {
                self.snapshot_blob_url(resolved.as_str(), &eff_base);
            }
            self.record_import_nonce(resolved.as_str(), nonce.clone());
            if let Some(n) = nonce {
                ACTIVE_SCRIPT_REGISTRIES.with(|m| {
                    let mut regs = m.borrow_mut();
                    let reg = regs.entry(reg_key).or_default();
                    if reg.by_referrer.len() < 4096 {
                        reg.by_referrer
                            .entry(resolved.to_string())
                            .or_insert_with(|| ActiveScriptMeta {
                                base_url: resolved.to_string(),
                                nonce: Some(n),
                            });
                    }
                });
            }
            return Ok(resolved);
        }

        // V8 hands the host callback the import() call site's resource
        // name; inside indirect-eval / inline classic code that value may be
        // empty, `<...>`, `about:blank`, or `"undefined"`. Consult the active
        // script `{ base_url, nonce }` registry before falling back to document
        // base URL so dynamic import() resolves against the referencing script
        // and propagates its CSP nonce.
        let (base_str, active_nonce) = ACTIVE_SCRIPT_REGISTRIES.with(|m| {
            let regs = m.borrow();
            let reg = regs.get(&reg_key);
            if referrer == "<inline-handler>" {
                let doc_b = reg
                    .and_then(|r| r.doc_base_override.clone())
                    .unwrap_or_else(|| eff_base.clone());
                return (doc_b, None);
            }
            if referrer.is_empty()
                || referrer.starts_with('<')
                || referrer == "about:blank"
                || referrer == "undefined"
            {
                if let Some(top) = reg.and_then(|r| r.stack.last()) {
                    return (top.base_url.clone(), top.nonce.clone());
                }
                let doc_b = reg
                    .and_then(|r| r.doc_base_override.clone())
                    .unwrap_or_else(|| eff_base.clone());
                return (doc_b, None);
            }
            if let Some(meta) = reg.and_then(|r| r.by_referrer.get(referrer)) {
                return (meta.base_url.clone(), meta.nonce.clone());
            }
            let stack_nonce = reg.and_then(|r| r.stack.last().and_then(|m| m.nonce.clone()));
            (referrer.to_string(), stack_nonce)
        });

        let base = ModuleSpecifier::parse(&base_str)
            .map_err(|e| io_err(format!("Invalid module referrer {}: {}", base_str, e)))?;
        let resolved = self
            .import_map
            .try_borrow_mut()
            .map_err(|_| io_err("Import map is already borrowed".to_string()))?
            .resolve(specifier, &base)
            .map_err(io_err)?;
        if resolved.scheme() == "blob" {
            self.snapshot_blob_url(resolved.as_str(), &eff_base);
        }
        self.record_import_nonce(resolved.as_str(), active_nonce.clone());
        if let Some(n) = active_nonce {
            ACTIVE_SCRIPT_REGISTRIES.with(|m| {
                let mut regs = m.borrow_mut();
                let reg = regs.entry(reg_key).or_default();
                if reg.by_referrer.len() < 4096 {
                    reg.by_referrer
                        .entry(resolved.to_string())
                        .or_insert_with(|| ActiveScriptMeta {
                            base_url: resolved.to_string(),
                            nonce: Some(n),
                        });
                }
            });
        }
        Ok(resolved)
    }

    fn load(
        &self,
        module_specifier: &ModuleSpecifier,
        maybe_referrer: Option<&str>,
    ) -> ModuleLoadResponse {
        self.load_with_type(
            module_specifier,
            maybe_referrer,
            RequestedModuleType::JavaScript,
        )
    }

    fn load_with_type(
        &self,
        module_specifier: &ModuleSpecifier,
        _maybe_referrer: Option<&str>,
        module_type: RequestedModuleType,
    ) -> ModuleLoadResponse {
        let url = module_specifier.to_string();
        let blocked_urls = self.blocked_urls.borrow().clone();
        if is_module_url_blocked(&url, &blocked_urls) {
            return ModuleLoadResponse::Sync(Err(io_err(format!(
                "Failed to fetch module {}: blocked by URL blocklist",
                url
            ))));
        }
        let eff_base = self.effective_base_url();
        let active_nonce = self.take_import_nonce(&url);
        let csp_snapshot = self.csp.borrow().borrow().clone();
        if !csp_snapshot.is_empty() {
            let doc_url = ModuleSpecifier::parse(&eff_base).ok();
            if !csp_snapshot.allows_dynamic_script(
                doc_url.as_ref(),
                module_specifier,
                active_nonce.as_deref(),
            ) {
                return ModuleLoadResponse::Sync(Err(io_err(format!(
                    "Failed to fetch module {}: violates Content Security Policy",
                    url
                ))));
            }
        }
        match module_specifier.scheme() {
            "data" => {
                return ModuleLoadResponse::Sync(data_module_source(
                    module_specifier,
                    &url,
                    module_type,
                ));
            }
            "blob" => {
                let part_key = self.blob_partition_key.borrow().clone();
                let snapped = self.take_blob_snapshot(&url);
                return ModuleLoadResponse::Sync(blob_module_source(
                    module_specifier,
                    &url,
                    &eff_base,
                    &part_key,
                    &self.blob_store,
                    snapped,
                    module_type,
                ));
            }
            _ => {}
        }
        // 1. Per-document cache hit keyed by `(url, module_type)`.
        let cache_key = (url.clone(), module_type);
        let cached = self.cache.borrow().ready.get(&cache_key).cloned();
        if let Some(entry) = cached {
            return ModuleLoadResponse::Sync(validate_and_synthesize_module_source(
                &url,
                entry,
                module_type,
            ));
        }

        // 1b. Speculative background transitive preload handed off from
        //     `PreloadedModuleGraph` (JavaScript modules only).
        let preloaded_handle = if module_type == RequestedModuleType::JavaScript {
            let mut cache = self.cache.borrow_mut();
            if let Some(handle) = cache.preloaded.remove(&url) {
                let landed = handle.rx.borrow().clone();
                match landed {
                    Some(Ok(entry)) => {
                        let validated =
                            validate_and_synthesize_module_source(&url, entry.clone(), module_type);
                        if validated
                            .as_ref()
                            .is_ok_and(|s| !s.code.starts_with("/* Invalid JSON module:"))
                        {
                            let fk = (entry.final_url.clone(), module_type);
                            if entry.final_url != url && !cache.ready.contains_key(&fk) {
                                cache.insert_ready(
                                    entry.final_url.clone(),
                                    module_type,
                                    entry.clone(),
                                );
                            }
                            cache.insert_ready(url.clone(), module_type, entry);
                        }
                        return ModuleLoadResponse::Sync(validated);
                    }
                    Some(Err(_)) => None,
                    None => Some(handle),
                }
            } else {
                None
            }
        } else {
            None
        };

        // 2. Singleflight dedup keyed by `(url, module_type)`.
        let waiter_rx = {
            let mut cache = self.cache.borrow_mut();
            if let Some(waiters) = cache.inflight.get_mut(&cache_key) {
                if waiters.len() >= MAX_INFLIGHT_WAITERS_PER_URL {
                    return ModuleLoadResponse::Sync(Err(io_err(format!(
                        "Too many concurrent module waiters for {}",
                        url
                    ))));
                }
                let (tx, rx) = tokio::sync::oneshot::channel();
                waiters.push(tx);
                Some(rx)
            } else {
                if cache.inflight.len() >= MAX_INFLIGHT_MODULES {
                    return ModuleLoadResponse::Sync(Err(io_err(
                        "Too many concurrent in-flight module fetches".to_string(),
                    )));
                }
                cache.inflight.insert(cache_key.clone(), Vec::new());
                None
            }
        };
        if let Some(rx) = waiter_rx {
            return ModuleLoadResponse::Async(Pin::from(Box::new(async move {
                match rx.await {
                    Ok(Ok(entry)) => {
                        validate_and_synthesize_module_source(&url, entry, module_type)
                    }
                    Ok(Err(e)) => Err(io_err(e)),
                    Err(_) => Err(io_err(format!("Module fetch cancelled for {}", url))),
                }
            })));
        }

        // Capture the loader's proxy here so the async closure below owns a
        // plain Option<String> rather than borrowing &self across an `await`.
        let proxy_url = self.proxy_url.clone();
        let http_client = self.http_client.borrow().clone();
        let referrer = eff_base;
        let cache_rc = self.cache.clone();
        let guard = InflightGuard {
            cache: cache_rc.clone(),
            key: cache_key,
            finished: false,
        };

        ModuleLoadResponse::Async(Pin::from(Box::new(async move {
            let preloaded_ok = if let Some(mut handle) = preloaded_handle {
                match handle.rx.wait_for(|v| v.is_some()).await {
                    Ok(guard_val) => guard_val.as_ref().and_then(|r| r.as_ref().ok().cloned()),
                    Err(_) => None,
                }
            } else {
                None
            };
            let result = match preloaded_ok {
                Some(entry) => Ok(entry),
                None => {
                    fetch_module_code(
                        &url,
                        &referrer,
                        proxy_url.as_deref(),
                        http_client,
                        module_type,
                        &blocked_urls,
                        &csp_snapshot,
                        active_nonce.as_deref(),
                    )
                    .await
                }
            };
            guard.finish(&result);
            match result {
                Ok(entry) => {
                    let validated =
                        validate_and_synthesize_module_source(&url, entry.clone(), module_type);
                    if validated
                        .as_ref()
                        .is_ok_and(|s| !s.code.starts_with("/* Invalid JSON module:"))
                    {
                        let mut cache = cache_rc.borrow_mut();
                        let fk = (entry.final_url.clone(), module_type);
                        if entry.final_url != url && !cache.ready.contains_key(&fk) {
                            cache.insert_ready(entry.final_url.clone(), module_type, entry.clone());
                        }
                        cache.insert_ready(url.clone(), module_type, entry);
                    }
                    validated
                }
                Err(e) => Err(io_err(e)),
            }
        })))
    }
}

fn is_module_url_blocked(url: &str, patterns: &[String]) -> bool {
    if patterns.is_empty() {
        return false;
    }
    patterns.iter().any(|pat| {
        !pat.is_empty()
            && (pat == "*" || url.contains(pat.as_str()) || crate::ops::glob_match(pat, url))
    })
}

fn check_dynamic_module_security(
    headers: &HashMap<String, String>,
    initiator_origin: &str,
    final_url: &ModuleSpecifier,
    module_type: RequestedModuleType,
) -> Result<(), String> {
    if initiator_origin.is_empty() {
        return Ok(());
    }
    crate::security::check_corp_headers(headers, initiator_origin, final_url)?;
    if matches!(final_url.scheme(), "http" | "https") {
        let resp_origin = final_url.origin().ascii_serialization();
        let cross_origin = initiator_origin == "null" || initiator_origin != resp_origin;
        if cross_origin {
            let acao = headers
                .get("access-control-allow-origin")
                .map(String::as_str)
                .unwrap_or("");
            let acac = headers
                .get("access-control-allow-credentials")
                .map(String::as_str)
                .unwrap_or("");
            if !crate::ops::cors_response_allows(
                crate::ops::FetchCredentials::SameOrigin,
                initiator_origin,
                acao,
                acac,
            ) {
                let kind = match module_type {
                    RequestedModuleType::JavaScript => "JavaScript",
                    RequestedModuleType::Json => "JSON",
                    RequestedModuleType::Css => "CSS",
                    RequestedModuleType::Text => "Text",
                };
                return Err(format!(
                    "Blocked cross-origin {kind} module {final_url} by CORS (missing/mismatched Access-Control-Allow-Origin for '{initiator_origin}')"
                ));
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn fetch_module_code(
    url: &str,
    referrer: &str,
    proxy_url: Option<&str>,
    http_client: Option<std::sync::Arc<diting_net::HttpClient>>,
    module_type: RequestedModuleType,
    blocked_urls: &[String],
    csp: &crate::security::CspPolicyList,
    nonce: Option<&str>,
) -> Result<CachedModuleEntry, String> {
    // Same page-reachable policy as fetch()/XHR (obscura #849):
    // dynamic import() must not reach file:// or private/internal
    // hosts just because it took the module-loader path.
    let specifier =
        ModuleSpecifier::parse(url).map_err(|e| format!("Invalid module URL {}: {}", url, e))?;
    if let Err(reason) = crate::ops::validate_fetch_url(&specifier) {
        return Err(format!("Failed to fetch module {}: {}", url, reason));
    }
    if is_module_url_blocked(specifier.as_str(), blocked_urls)
        || is_module_url_blocked(url, blocked_urls)
    {
        return Err(format!(
            "Failed to fetch module {}: blocked by URL blocklist",
            url
        ));
    }
    let doc_url = ModuleSpecifier::parse(referrer).ok();
    if !csp.is_empty() && !csp.allows_dynamic_script(doc_url.as_ref(), &specifier, nonce) {
        return Err(format!(
            "Failed to fetch module {}: violates Content Security Policy",
            url
        ));
    }
    let initiator_origin = if referrer.is_empty() {
        String::new()
    } else {
        doc_url
            .as_ref()
            .map(|u| u.origin().ascii_serialization())
            .unwrap_or_else(|| "null".to_string())
    };

    let module_accept = match module_type {
        RequestedModuleType::Json => Some("application/json,*/*;q=0.5"),
        RequestedModuleType::Css => Some("text/css,*/*;q=0.1"),
        RequestedModuleType::Text => Some("text/plain,*/*;q=0.5"),
        RequestedModuleType::JavaScript => None,
    };

    if let Some(hc) = http_client {
        let extra_hdrs = module_accept.map(|v| {
            let mut m = HashMap::new();
            m.insert("accept".to_string(), v.to_string());
            m
        });
        let resp = hc
            .fetch_with_headers(
                &specifier,
                extra_hdrs.as_ref(),
                None,
                diting_net::ResourceType::ModuleScript,
                Some(referrer),
            )
            .await
            .map_err(|e| format!("Failed to fetch module {}: {}", url, e))?;
        if !(200..300).contains(&resp.status) {
            return Err(format!("Module {} returned HTTP {}", url, resp.status));
        }
        let mut eff_origin = initiator_origin.clone();
        let mut prev_origin = specifier.origin().ascii_serialization();
        for hop_u in &resp.redirected_from {
            if is_module_url_blocked(hop_u.as_str(), blocked_urls) {
                return Err(format!(
                    "Failed to fetch module {}: redirect blocked by URL blocklist",
                    hop_u
                ));
            }
            if !csp.is_empty() && !csp.allows_dynamic_script(doc_url.as_ref(), hop_u, nonce) {
                return Err(format!(
                    "Failed to fetch module {}: redirect violates Content Security Policy",
                    hop_u
                ));
            }
            let hop_orig = hop_u.origin().ascii_serialization();
            if !eff_origin.is_empty() && hop_orig != prev_origin && eff_origin != prev_origin {
                eff_origin = "null".to_string();
            }
            prev_origin = hop_orig;
        }
        for hop in &resp.redirect_hops {
            if is_module_url_blocked(&hop.url, blocked_urls) {
                return Err(format!(
                    "Failed to fetch module {}: redirect blocked by URL blocklist",
                    hop.url
                ));
            }
            if let Ok(hu) = ModuleSpecifier::parse(&hop.url) {
                if !csp.is_empty() && !csp.allows_dynamic_script(doc_url.as_ref(), &hu, nonce) {
                    return Err(format!(
                        "Failed to fetch module {}: redirect violates Content Security Policy",
                        hop.url
                    ));
                }
            }
        }
        if is_module_url_blocked(resp.url.as_str(), blocked_urls) {
            return Err(format!(
                "Failed to fetch module {}: redirect blocked by URL blocklist",
                resp.url
            ));
        }
        if !csp.is_empty() && !csp.allows_dynamic_script(doc_url.as_ref(), &resp.url, nonce) {
            return Err(format!(
                "Failed to fetch module {}: redirect violates Content Security Policy",
                resp.url
            ));
        }
        let final_orig = resp.url.origin().ascii_serialization();
        if !eff_origin.is_empty() && final_orig != prev_origin && eff_origin != prev_origin {
            eff_origin = "null".to_string();
        }
        let mut hdr_map = HashMap::with_capacity(resp.headers.len());
        for (k, v) in &resp.headers {
            let lk = k.to_ascii_lowercase();
            hdr_map
                .entry(lk)
                .and_modify(|existing: &mut String| {
                    existing.push_str(", ");
                    existing.push_str(v);
                })
                .or_insert_with(|| v.clone());
        }
        check_dynamic_module_security(&hdr_map, &eff_origin, &resp.url, module_type)?;
        if resp.body.len() > crate::ops::fetch_body_byte_limit() {
            return Err(format!(
                "Module {} response body exceeded limit of {} bytes",
                url,
                crate::ops::fetch_body_byte_limit()
            ));
        }
        let content_type = resp.content_type().unwrap_or("").to_string();
        let code = diting_runtime::modules::decode_utf8_bom_only(&resp.body);
        return Ok(CachedModuleEntry {
            code,
            final_url: resp.url.to_string(),
            content_type,
        });
    }

    // Reuse the process-wide cached client (same one op_fetch_url uses).
    let client = crate::ops::cached_request_client(proxy_url)?;

    tracing::debug!(
        "Loading ES module: {} (proxy: {})",
        url,
        proxy_url.unwrap_or("direct")
    );

    let mut cur_url = specifier;
    let mut effective_origin = initiator_origin;
    let mut hop = 0usize;
    let (mut resp, final_spec) = loop {
        let accept_val = module_accept.unwrap_or("application/javascript, text/javascript, */*");
        let mut req = client.get(cur_url.as_str()).header("Accept", accept_val);
        let cur_origin = cur_url.origin().ascii_serialization();
        if !effective_origin.is_empty()
            && (effective_origin == "null" || effective_origin != cur_origin)
        {
            req = req.header("Origin", &effective_origin);
        }
        let r = req
            .send()
            .await
            .map_err(|e| format!("Failed to fetch module {}: {}", cur_url, e))?;
        let st = r.status().as_u16();
        if matches!(st, 301 | 302 | 303 | 307 | 308) {
            if let Some(loc) = r
                .headers()
                .get(diting_net::wire::header::LOCATION)
                .and_then(|v| v.to_str().ok())
            {
                let mut hop_hdrs = HashMap::new();
                for (k, v) in r.headers().iter() {
                    if let Ok(vs) = v.to_str() {
                        let lk = k.as_str().to_ascii_lowercase();
                        hop_hdrs
                            .entry(lk)
                            .and_modify(|existing: &mut String| {
                                existing.push_str(", ");
                                existing.push_str(vs);
                            })
                            .or_insert_with(|| vs.to_string());
                    }
                }
                check_dynamic_module_security(&hop_hdrs, &effective_origin, &cur_url, module_type)?;
                hop += 1;
                if hop > crate::ops::FETCH_REDIRECT_LIMIT {
                    return Err(format!("Module {} exceeded redirect limit", url));
                }
                let next_u = cur_url
                    .join(loc.trim())
                    .map_err(|e| format!("Invalid module redirect Location: {}", e))?;
                if let Err(reason) = crate::ops::validate_fetch_url(&next_u) {
                    return Err(format!("Failed to fetch module {}: {}", next_u, reason));
                }
                if is_module_url_blocked(next_u.as_str(), blocked_urls) {
                    return Err(format!(
                        "Failed to fetch module {}: redirect blocked by URL blocklist",
                        next_u
                    ));
                }
                if !csp.is_empty() && !csp.allows_dynamic_script(doc_url.as_ref(), &next_u, nonce) {
                    return Err(format!(
                        "Failed to fetch module {}: redirect violates Content Security Policy",
                        next_u
                    ));
                }
                let next_origin = next_u.origin().ascii_serialization();
                if !effective_origin.is_empty()
                    && next_origin != cur_origin
                    && effective_origin != cur_origin
                {
                    effective_origin = "null".to_string();
                }
                cur_url = next_u;
                continue;
            }
        }
        break (r, cur_url);
    };

    if !resp.status().is_success() {
        return Err(format!("Module {} returned HTTP {}", url, resp.status()));
    }

    let mut hdr_map = HashMap::new();
    for (k, v) in resp.headers().iter() {
        if let Ok(vs) = v.to_str() {
            let lk = k.as_str().to_ascii_lowercase();
            hdr_map
                .entry(lk)
                .and_modify(|existing: &mut String| {
                    existing.push_str(", ");
                    existing.push_str(vs);
                })
                .or_insert_with(|| vs.to_string());
        }
    }
    check_dynamic_module_security(&hdr_map, &effective_origin, &final_spec, module_type)?;

    let final_url = final_spec.to_string();
    let content_type = resp
        .headers()
        .get(diting_net::wire::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();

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
    let code = diting_runtime::modules::decode_utf8_bom_only(&code_bytes);
    Ok(CachedModuleEntry {
        code,
        final_url,
        content_type,
    })
}

/// MODULE_TRACE bracketing + ModuleSource build.
fn format_module_source(
    url: &str,
    code: String,
    module_url_found: Option<ModuleSpecifier>,
) -> ModuleSource {
    let code = if std::env::var("DITING_MODULE_TRACE").is_ok() {
        let enter = serde_json::to_string(&format!("MODULE_ENTER:{url}"))
            .unwrap_or_else(|_| "\"MODULE_ENTER\"".to_string());
        let exit = serde_json::to_string(&format!("MODULE_EXIT:{url}"))
            .unwrap_or_else(|_| "\"MODULE_EXIT\"".to_string());
        format!("console.log({enter});\n{code}\nconsole.log({exit});")
    } else {
        code
    };
    ModuleSource {
        code,
        module_url_found,
    }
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
        loader.seed_cache_entry(
            spec.to_string(),
            CachedModuleEntry {
                code: "export const x = 42;".to_string(),
                final_url: spec.to_string(),
                content_type: "application/javascript".to_string(),
            },
        );
        match loader.load(&spec, None) {
            ModuleLoadResponse::Sync(Ok(src)) => assert_eq!(src.code, "export const x = 42;"),
            _ => panic!("expected synchronous cache hit"),
        }
        loader.clear_cache();
        assert!(loader.cache.borrow().ready.is_empty());
    }

    #[test]
    fn round20_script_classification_16_mimes_language_for_event_and_json_css_modules() {
        let all_16 = [
            "application/ecmascript",
            "application/javascript",
            "application/x-ecmascript",
            "application/x-javascript",
            "text/ecmascript",
            "text/javascript",
            "text/javascript1.0",
            "text/javascript1.1",
            "text/javascript1.2",
            "text/javascript1.3",
            "text/javascript1.4",
            "text/javascript1.5",
            "text/jscript",
            "text/livescript",
            "text/x-ecmascript",
            "text/x-javascript",
        ];
        for mime in all_16 {
            assert!(is_javascript_mime_essence(mime), "mime={mime}");
            assert_eq!(
                classify_script_attributes(Some(mime), None, None, None),
                "classic",
                "type={mime}"
            );
        }
        assert_eq!(
            classify_script_attributes(Some(""), None, None, None),
            "classic"
        );
        assert_eq!(
            classify_script_attributes(Some("   "), None, None, None),
            "datablock"
        );
        assert_eq!(
            classify_script_attributes(None, Some("javascript1.3"), None, None),
            "classic"
        );
        assert_eq!(
            classify_script_attributes(None, Some("vbscript"), None, None),
            "datablock"
        );
        assert_eq!(
            classify_script_attributes(None, Some("   "), None, None),
            "datablock"
        );
        assert_eq!(
            classify_script_attributes(None, None, Some("window"), Some("onload()")),
            "classic"
        );
        assert_eq!(
            classify_script_attributes(None, None, Some("btn"), Some("onclick")),
            "datablock"
        );

        let loader = DitingModuleLoader::new("https://example.com/");
        let json_spec = ModuleSpecifier::parse("data:application/json,%7B%22k%22%3A7%7D").unwrap();
        match loader.load_with_type(&json_spec, None, RequestedModuleType::Json) {
            ModuleLoadResponse::Sync(Ok(src)) => {
                assert!(src.code.contains("JSON.parse"));
            }
            _ => panic!("expected synthesized JSON module"),
        }
        match loader.load_with_type(&json_spec, None, RequestedModuleType::JavaScript) {
            ModuleLoadResponse::Sync(Err(_)) => {}
            _ => panic!("JSON MIME without type:json must fail JS MIME gate"),
        }
        let css_spec = ModuleSpecifier::parse("data:text/css,%23box%7Bcolor%3Ared%7D").unwrap();
        match loader.load_with_type(&css_spec, None, RequestedModuleType::Css) {
            ModuleLoadResponse::Sync(Ok(src)) => {
                assert!(src.code.contains("new CSSStyleSheet()"));
            }
            _ => panic!("expected synthesized CSS module"),
        }
    }

    #[test]
    fn round54_dynamic_module_security_enforces_corp_and_cross_origin_json_css_cors() {
        let target = ModuleSpecifier::parse("https://victim.example/data.json").unwrap();
        let mut corp_hdrs = HashMap::new();
        corp_hdrs.insert(
            "cross-origin-resource-policy".to_string(),
            "same-origin".to_string(),
        );
        // CORP: same-origin blocks cross-origin JS, JSON, and CSS modules.
        assert!(check_dynamic_module_security(
            &corp_hdrs,
            "https://evil.example",
            &target,
            RequestedModuleType::JavaScript
        )
        .is_err());
        assert!(check_dynamic_module_security(
            &corp_hdrs,
            "https://victim.example",
            &target,
            RequestedModuleType::JavaScript
        )
        .is_ok());

        // Cross-origin JSON / CSS modules require CORS ACAO even without CORP.
        let empty = HashMap::new();
        assert!(check_dynamic_module_security(
            &empty,
            "https://evil.example",
            &target,
            RequestedModuleType::Json
        )
        .is_err());
        assert!(check_dynamic_module_security(
            &empty,
            "https://evil.example",
            &target,
            RequestedModuleType::Css
        )
        .is_err());
        let mut allow_star = HashMap::new();
        allow_star.insert("access-control-allow-origin".to_string(), "*".to_string());
        assert!(check_dynamic_module_security(
            &allow_star,
            "https://evil.example",
            &target,
            RequestedModuleType::Json
        )
        .is_ok());

        // ModuleCache::insert_ready bounds cached module count.
        let mut cache = ModuleCache::default();
        for i in 0..(MAX_CACHED_MODULES + 20) {
            let u = format!("https://a.test/m{i}.js");
            cache.insert_ready(
                u.clone(),
                RequestedModuleType::JavaScript,
                CachedModuleEntry {
                    code: "export default 1;".to_string(),
                    final_url: u,
                    content_type: "text/javascript".to_string(),
                },
            );
        }
        assert_eq!(cache.ready.len(), MAX_CACHED_MODULES);
    }

    #[test]
    fn round65_module_loader_enforces_blocklist_csp_and_js_module_cors() {
        // 1. Cross-origin JavaScript modules now require CORS ACAO per WHATWG HTML §8.1.6.4.
        let target = ModuleSpecifier::parse("https://victim.example/mod.js").unwrap();
        let empty = HashMap::new();
        assert!(check_dynamic_module_security(
            &empty,
            "https://evil.example",
            &target,
            RequestedModuleType::JavaScript
        )
        .is_err());
        let mut allow_star = HashMap::new();
        allow_star.insert("access-control-allow-origin".to_string(), "*".to_string());
        assert!(check_dynamic_module_security(
            &allow_star,
            "https://evil.example",
            &target,
            RequestedModuleType::JavaScript
        )
        .is_ok());
        // Same-origin JS module needs no ACAO.
        assert!(check_dynamic_module_security(
            &empty,
            "https://victim.example",
            &target,
            RequestedModuleType::JavaScript
        )
        .is_ok());

        // 2. DitingModuleLoader enforces blocked_urls and document CSP synchronously.
        let loader = DitingModuleLoader::new("https://app.example/");
        loader.set_blocked_urls(vec!["*tracker*".to_string()]);
        let blocked_spec = ModuleSpecifier::parse("https://app.example/tracker.js").unwrap();
        match loader.load_with_type(&blocked_spec, None, RequestedModuleType::JavaScript) {
            ModuleLoadResponse::Sync(Err(e)) => {
                assert!(e.message().contains("blocklist"), "got: {}", e.message())
            }
            _ => panic!("blocked URL must be rejected synchronously by module loader"),
        }

        let mut csp = crate::security::CspPolicyList::default();
        csp.add_header_value("script-src 'self'");
        loader.set_csp_ref(Rc::new(RefCell::new(csp)));
        let evil_spec = ModuleSpecifier::parse("https://evil.example/a.js").unwrap();
        match loader.load_with_type(&evil_spec, None, RequestedModuleType::JavaScript) {
            ModuleLoadResponse::Sync(Err(e)) => {
                assert!(
                    e.message().contains("Content Security Policy"),
                    "got: {}",
                    e.message()
                )
            }
            _ => panic!("CSP-disallowed cross-origin module must be rejected synchronously"),
        }
    }
}
