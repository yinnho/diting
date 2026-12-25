use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::pin::Pin;
use std::rc::Rc;

use diting_runtime::modules::ModuleLoadResponse;
use diting_runtime::modules::ModuleLoader;
use diting_runtime::modules::ModuleLoaderError;
use diting_runtime::modules::ModuleSource;
use diting_runtime::modules::RequestedModuleType;
use diting_runtime::modules::resolve_import;
use url::Url as ModuleSpecifier;

use crate::import_map::ImportMap;

mod fetch;
#[cfg(test)]
use fetch::check_dynamic_module_security;
use fetch::{
    WorkerFetchParams, fetch_module_code, fetch_worker_module_code, is_module_url_blocked,
};

/// Dedicated Worker module-loading policy attached by `worker_thread.rs` so
/// initial static imports check the creator document's CSP (`worker-src` /
/// `connect-src` for JSON) across redirect hops and report violations back to
/// the creator document, while post-boot dynamic `import()` checks the
/// worker's own response CSP (`script-src-elem` / `connect-src`) and enforces
/// `data:` opaque origin, `WorkerOptions.credentials`, and `Referrer-Policy`.
#[derive(Clone)]
pub(crate) struct WorkerModuleConfig {
    pub initial_graph: bool,
    pub creator_url: String,
    pub creator_referrer: String,
    pub creator_origin: String,
    pub creator_csp: crate::security::CspPolicyList,
    pub report_creator_violations:
        std::sync::Arc<dyn Fn(Vec<crate::security::QueuedCspViolation>) + Send + Sync>,
    pub credentials: String,
    pub referrer_policy: String,
    pub creator_referrer_policy: String,
    pub worker_url: String,
    pub cookie_jar: Option<std::sync::Arc<diting_net::CookieJar>>,
}

#[derive(Clone, Debug)]
pub struct CachedModuleEntry {
    pub code: String,
    pub final_url: String,
    pub content_type: String,
    pub resp_referrer_policy: Option<String>,
}

/// Handle to a speculatively preloaded transitive ES module spawned alongside
/// stylesheet fetches (`PreloadedModuleGraph`). Handed into `DitingModuleLoader`
/// so `load_with_type` awaits an already-in-flight HTTP/2 transfer instead of
/// aborting and restarting it; dropping aborts any unconsumed background task.
pub struct PreloadedModuleHandle {
    pub rx: tokio::sync::watch::Receiver<Option<Result<CachedModuleEntry, String>>>,
    pub _abort_guard: Option<std::sync::Arc<crate::ops::AbortOnDrop>>,
}

const MAX_CACHED_MODULES: usize = 1024;
const MAX_CACHED_MODULE_BYTES: usize = 16 * 1024 * 1024;
const MAX_INFLIGHT_MODULES: usize = 1024;
const MAX_CONCURRENT_MODULE_FETCHES: usize = 24;
const MAX_INFLIGHT_WAITERS_PER_URL: usize = 256;

type ModuleCacheKey = (String, RequestedModuleType);
type ModuleWaiter = tokio::sync::oneshot::Sender<Result<CachedModuleEntry, String>>;

#[derive(Default)]
struct ModuleCache {
    ready: HashMap<ModuleCacheKey, CachedModuleEntry>,
    ready_bytes: usize,
    preloaded: HashMap<String, PreloadedModuleHandle>,
    inflight: HashMap<ModuleCacheKey, Vec<ModuleWaiter>>,
    /// Per-module effective `Referrer-Policy` (HTTP response header or `<script referrerpolicy>`).
    referrer_policies: HashMap<String, String>,
    /// Per-resolved dynamic import credentials override (`"include"` / `"same-origin"`).
    import_credentials: HashMap<String, String>,
    /// Per-resolved dynamic import referrer-policy override.
    import_referrer_policies: HashMap<String, String>,
}

impl ModuleCache {
    fn insert_ready(
        &mut self,
        url: String,
        module_type: RequestedModuleType,
        entry: CachedModuleEntry,
    ) {
        if let Some(ref rp) = entry.resp_referrer_policy
            && !rp.is_empty()
            && self.referrer_policies.len() < 2048
        {
            self.referrer_policies.insert(url.clone(), rp.clone());
            if !entry.final_url.is_empty() && entry.final_url != url {
                self.referrer_policies
                    .insert(entry.final_url.clone(), rp.clone());
            }
        }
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

    fn clear_ready(&mut self) {
        self.ready.clear();
        self.ready.shrink_to_fit();
        self.ready_bytes = 0;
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
    /// Storage partition key for `blob:` URL isolation.
    blob_partition_key: RefCell<String>,
    /// Proxy URL threaded through to every dynamic ES-module fetch (#139).
    pub proxy_url: Option<String>,
    /// Document import maps, shared with JsState and the runtime.
    pub(crate) import_map: Rc<RefCell<ImportMap>>,
    /// Lossless cross-Isolate `blob:` URL registry (`v0.15.0`).
    pub blob_store: diting_webidl::worker_bridge::SharedBlobRegistry,
    /// The page's context `HttpClient` (`None` only in standalone `JsRuntime` tests).
    pub(crate) http_client: RefCell<Option<std::sync::Arc<diting_net::HttpClient>>>,
    cache: Rc<RefCell<ModuleCache>>,
    blocked_urls: RefCell<Vec<String>>,
    csp: RefCell<Rc<RefCell<crate::security::CspPolicyList>>>,
    blob_snapshots:
        RefCell<HashMap<String, VecDeque<Option<diting_webidl::worker_bridge::SharedBlobEntry>>>>,
    pending_import_nonces: RefCell<HashMap<String, VecDeque<Option<String>>>>,
    script_ctx: RefCell<Rc<RefCell<diting_webidl::ScriptCtxRegistry>>>,
    worker_cfg: RefCell<Option<WorkerModuleConfig>>,
    referrer_policy: RefCell<String>,
    pending_async_rt:
        RefCell<Option<std::sync::Arc<std::sync::Mutex<Vec<crate::ops::ResourceTimingRecord>>>>>,
    /// Bounds active wire module fetches without rejecting large ES module
    /// graphs (Vite/Nuxt/Astro route chunks often import 80-200+ modules in
    /// one wave while sharing a single HTTP/2 connection).
    fetch_sem: std::sync::Arc<tokio::sync::Semaphore>,
}

impl DitingModuleLoader {
    pub fn new(base_url: &str) -> Self {
        Self::with_proxy(base_url, None)
    }

    pub fn with_proxy(base_url: &str, proxy_url: Option<String>) -> Self {
        let import_map = Rc::new(RefCell::new(ImportMap::default()));
        let blob_store = diting_webidl::worker_bridge::SharedBlobRegistry::new();
        Self::with_proxy_and_import_map(base_url, proxy_url, import_map, blob_store)
    }

    pub(crate) fn with_proxy_and_import_map(
        base_url: &str,
        proxy_url: Option<String>,
        import_map: Rc<RefCell<ImportMap>>,
        blob_store: diting_webidl::worker_bridge::SharedBlobRegistry,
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
            script_ctx: RefCell::new(Rc::new(RefCell::new(
                diting_webidl::ScriptCtxRegistry::default(),
            ))),
            worker_cfg: RefCell::new(None),
            referrer_policy: RefCell::new(String::new()),
            pending_async_rt: RefCell::new(None),
            fetch_sem: std::sync::Arc::new(tokio::sync::Semaphore::new(
                MAX_CONCURRENT_MODULE_FETCHES,
            )),
        }
    }

    pub(crate) fn set_pending_async_rt(
        &self,
        sink: std::sync::Arc<std::sync::Mutex<Vec<crate::ops::ResourceTimingRecord>>>,
    ) {
        *self.pending_async_rt.borrow_mut() = Some(sink);
    }

    pub(crate) fn set_referrer_policy(&self, policy: &str) {
        *self.referrer_policy.borrow_mut() = policy.to_string();
    }
    pub(crate) fn set_module_referrer_policy(&self, url: &str, policy: &str) {
        if !url.is_empty() && !policy.is_empty() {
            self.cache
                .borrow_mut()
                .referrer_policies
                .insert(url.to_string(), policy.to_string());
        }
    }

    pub(crate) fn set_worker_module_config(&self, cfg: WorkerModuleConfig) {
        *self.worker_cfg.borrow_mut() = Some(cfg);
    }

    pub(crate) fn finish_worker_initial_graph(&self) {
        if let Some(cfg) = self.worker_cfg.borrow_mut().as_mut() {
            cfg.initial_graph = false;
        }
    }

    pub(crate) fn set_script_ctx_ref(&self, ctx: Rc<RefCell<diting_webidl::ScriptCtxRegistry>>) {
        *self.script_ctx.borrow_mut() = ctx;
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
            if let Some(entry) = ready_entry
                && !cache.ready.contains_key(&(url.clone(), js_ty))
            {
                let fk = (entry.final_url.clone(), js_ty);
                if entry.final_url != url && !cache.ready.contains_key(&fk) {
                    cache.insert_ready(entry.final_url.clone(), js_ty, entry.clone());
                }
                cache.insert_ready(url, js_ty, entry);
            }
        }
    }

    pub(crate) fn clear_ready_cache(&self) {
        self.cache.borrow_mut().clear_ready();
    }

    pub(crate) fn clear_cache(&self) {
        let mut cache = self.cache.borrow_mut();
        cache.clear_ready();
        cache.preloaded.clear();
        cache.inflight.clear();
        cache.referrer_policies.clear();
        cache.import_credentials.clear();
        cache.import_referrer_policies.clear();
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
    ) -> Option<Option<diting_webidl::worker_bridge::SharedBlobEntry>> {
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
        self.script_ctx.borrow().borrow().nonce_for_resolved(url)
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

/// All 16 WHATWG MIME Sniffing §4.2 JavaScript MIME essences (canonical table
/// in `diting_runtime::modules::is_javascript_mime_essence`).
pub fn is_javascript_mime_essence(raw: &str) -> bool {
    diting_runtime::modules::is_javascript_mime_essence(raw)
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
        } else if raw_type.eq_ignore_ascii_case("module") {
            // HTML §4.12.1.1 steps 13-14: "module" and "importmap" match the
            // untrimmed `type` attribute ASCII case-insensitively.
            "module"
        } else if raw_type.eq_ignore_ascii_case("importmap") {
            "importmap"
        } else {
            let trimmed = trim_html_ascii_whitespace(raw_type);
            if trimmed.is_empty() {
                "datablock"
            } else if is_exact_javascript_mime_essence(trimmed) {
                "classic"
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

    if kind == "classic"
        && let (Some(for_val), Some(ev_val)) = (for_attr, event_attr)
    {
        let for_trimmed = trim_html_ascii_whitespace(for_val);
        let ev_trimmed = trim_html_ascii_whitespace(ev_val).to_ascii_lowercase();
        if !for_trimmed.eq_ignore_ascii_case("window")
            || !matches!(ev_trimmed.as_str(), "onload" | "onload()")
        {
            return "datablock";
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
            let base_escaped = serde_json::to_string(&entry.final_url).map_err(|e| {
                io_err(format!(
                    "Failed to serialize CSS module baseURL {}: {}",
                    entry.final_url, e
                ))
            })?;
            let code = format!(
                "const __diting_sheet = new CSSStyleSheet({{ baseURL: {base_escaped} }});\n__diting_sheet.replaceSync({escaped});\nexport default __diting_sheet;\n"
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

/// Build a module source from a `data:` URL using the shared WHATWG Fetch §6
/// decoder (`diting_dom::data_url`), enforcing the module MIME essence gate and
/// byte limit before allocation.
fn data_module_source(
    _module_specifier: &ModuleSpecifier,
    url: &str,
    module_type: RequestedModuleType,
) -> Result<ModuleSource, ModuleLoaderError> {
    let limit = crate::ops::fetch_body_byte_limit();
    let decoded =
        diting_dom::data_url::decode_data_url_bounded(url, Some(limit)).map_err(|e| match e {
            diting_dom::data_url::DataUrlError::InvalidSyntax => {
                io_err(format!("Invalid data: module URL (no comma): {}", url))
            }
            diting_dom::data_url::DataUrlError::InvalidBase64 => {
                io_err("Invalid base64 payload in module data: URL".to_string())
            }
            diting_dom::data_url::DataUrlError::TooLarge => io_err(format!(
                "Module {} body exceeds limit of {} bytes",
                url, limit
            )),
        })?;
    let code = diting_runtime::modules::decode_utf8_bom_only(&decoded.bytes);
    validate_and_synthesize_module_source(
        url,
        CachedModuleEntry {
            code,
            final_url: url.to_string(),
            content_type: decoded.meta.raw_essence,
            resp_referrer_policy: None,
        },
        module_type,
    )
}

/// Resolve a `blob:` module from the shared cross-Isolate `SharedBlobRegistry`.
/// Same MIME gate as data: (Chrome refuses blob modules whose type does not
/// match the requested module type), and a revoked or unknown URL is a
/// catchable rejection.
#[allow(clippy::too_many_arguments)] // matches worker/main blob resolution inputs without extra wrapper struct
fn blob_module_source(
    _module_specifier: &ModuleSpecifier,
    url: &str,
    base_url: &str,
    partition_key: &str,
    blob_store: &diting_webidl::worker_bridge::SharedBlobRegistry,
    snapped: Option<Option<diting_webidl::worker_bridge::SharedBlobEntry>>,
    module_type: RequestedModuleType,
    allow_empty_js_mime: bool,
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
    let content_type = if allow_empty_js_mime
        && module_type == RequestedModuleType::JavaScript
        && entry.mime.trim().is_empty()
    {
        "application/javascript".to_string()
    } else {
        entry.mime
    };
    validate_and_synthesize_module_source(
        url,
        CachedModuleEntry {
            code,
            final_url: url.to_string(),
            content_type,
            resp_referrer_policy: None,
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
        if referrer == "." {
            let resolved =
                resolve_import(specifier, &eff_base).map_err(|error| io_err(error.to_string()))?;
            let nonce = self
                .script_ctx
                .borrow()
                .borrow()
                .nonce_for_resolved(resolved.as_str());
            if resolved.scheme() == "blob" {
                self.snapshot_blob_url(resolved.as_str(), &eff_base);
            }
            self.record_import_nonce(resolved.as_str(), nonce.clone());
            if let Some(n) = nonce {
                self.script_ctx
                    .borrow()
                    .borrow_mut()
                    .record_nonce_if_absent(resolved.as_str(), n);
            }
            return Ok(resolved);
        }

        // V8 hands the host callback the import() call site's resource
        // name; inside indirect-eval / inline classic code that value may be
        // empty, `<...>`, `about:blank`, or `"undefined"`. Consult the active
        // script `{ base_url, nonce }` registry before falling back to document
        // base URL so dynamic import() resolves against the referencing script
        // and propagates its CSP nonce.
        let (base_str, active_nonce) = self
            .script_ctx
            .borrow()
            .borrow()
            .resolve_referrer(referrer, &eff_base);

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
            self.script_ctx
                .borrow()
                .borrow_mut()
                .record_nonce_if_absent(resolved.as_str(), n);
        }
        Ok(resolved)
    }

    fn allow_css_modules(&self) -> bool {
        self.worker_cfg.borrow().is_none()
    }

    fn resolve_with_options(
        &self,
        specifier: &str,
        referrer: &str,
        options: Option<&diting_runtime::modules::ScriptHostOptions>,
    ) -> Result<ModuleSpecifier, ModuleLoaderError> {
        let eff_base = self.effective_base_url();
        if referrer == "." {
            return self.resolve(specifier, referrer);
        }
        let Some(opts) = options else {
            return self.resolve(specifier, referrer);
        };
        let resolved = if opts.opaque_base {
            ModuleSpecifier::parse(specifier).map_err(|_| {
                io_err(format!(
                    "Failed to resolve relative module specifier \"{specifier}\" against null base URL."
                ))
            })?
        } else {
            let base_str = if !opts.base_url.is_empty() {
                opts.base_url.clone()
            } else {
                self.script_ctx
                    .borrow()
                    .borrow()
                    .resolve_referrer(referrer, &eff_base)
                    .0
            };
            let base = ModuleSpecifier::parse(&base_str)
                .map_err(|e| io_err(format!("Invalid module referrer {}: {}", base_str, e)))?;
            self.import_map
                .try_borrow_mut()
                .map_err(|_| io_err("Import map is already borrowed".to_string()))?
                .resolve(specifier, &base)
                .map_err(io_err)?
        };
        if resolved.scheme() == "blob" {
            self.snapshot_blob_url(resolved.as_str(), &eff_base);
        }
        let active_nonce = (!opts.nonce.is_empty()).then(|| opts.nonce.clone());
        self.record_import_nonce(resolved.as_str(), active_nonce.clone());
        if let Some(n) = active_nonce {
            self.script_ctx
                .borrow()
                .borrow_mut()
                .record_nonce_if_absent(resolved.as_str(), n);
        }
        if !opts.credentials.is_empty() || !opts.referrer_policy.is_empty() {
            let mut cache = self.cache.borrow_mut();
            if !opts.credentials.is_empty() {
                cache
                    .import_credentials
                    .insert(resolved.as_str().to_string(), opts.credentials.clone());
            }
            if !opts.referrer_policy.is_empty() {
                cache
                    .import_referrer_policies
                    .insert(resolved.as_str().to_string(), opts.referrer_policy.clone());
            }
        }
        Ok(resolved)
    }

    fn host_options_for_module(
        &self,
        name: &str,
        base_url: &str,
    ) -> Option<diting_runtime::modules::ScriptHostOptions> {
        let mut opts = self
            .script_ctx
            .borrow()
            .borrow()
            .options_for_referrer(name)
            .or_else(|| {
                self.script_ctx
                    .borrow()
                    .borrow()
                    .options_for_referrer(base_url)
            })
            .unwrap_or_else(|| diting_runtime::modules::ScriptHostOptions {
                base_url: base_url.to_string(),
                credentials: "same-origin".to_string(),
                ..Default::default()
            });
        if opts.base_url.is_empty() {
            opts.base_url = base_url.to_string();
        }
        if opts.referrer_policy.is_empty() {
            let cache = self.cache.borrow();
            if let Some(rp) = cache
                .referrer_policies
                .get(name)
                .or_else(|| cache.referrer_policies.get(base_url))
            {
                opts.referrer_policy = rp.clone();
            }
        }
        Some(opts)
    }

    fn on_module_compiled(
        &self,
        script_id: i32,
        _name: &str,
        _base_url: &str,
        opts: &diting_runtime::modules::ScriptHostOptions,
    ) {
        self.script_ctx
            .borrow()
            .borrow_mut()
            .register_script_id_opts(script_id, opts.clone());
    }

    fn options_for_script_ids(
        &self,
        ids: &[i32],
    ) -> Option<diting_runtime::modules::ScriptHostOptions> {
        self.script_ctx
            .borrow()
            .borrow()
            .options_for_script_ids(ids)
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
        maybe_referrer: Option<&str>,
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
        let worker_cfg = self.worker_cfg.borrow().clone();
        if let Some(ref wcfg) = worker_cfg {
            if module_type == RequestedModuleType::Css {
                return ModuleLoadResponse::Sync(Err(io_err(
                    "Failed to load module script: CSS modules are not supported in workers"
                        .to_string(),
                )));
            }
            if wcfg.initial_graph {
                let csp_kind = if module_type == RequestedModuleType::Json {
                    "connect"
                } else {
                    "worker"
                };
                if !wcfg.creator_csp.is_empty() {
                    let mut csp_clone = wcfg.creator_csp.clone();
                    let doc_u = ModuleSpecifier::parse(&wcfg.creator_url).ok();
                    let ctx = crate::security::ViolationCtx::simple(
                        doc_u.as_ref(),
                        &wcfg.creator_url,
                        &wcfg.creator_referrer,
                    );
                    let allowed = csp_clone.check_url_and_record(
                        ctx,
                        csp_kind,
                        module_specifier,
                        None,
                        false,
                    );
                    let vs = csp_clone.take_violations();
                    if !vs.is_empty() {
                        (wcfg.report_creator_violations)(vs);
                    }
                    if !allowed {
                        return ModuleLoadResponse::Sync(Err(io_err(format!(
                            "Refused to load worker script '{url}' because it violates Content Security Policy."
                        ))));
                    }
                }
            } else {
                let csp_kind = match module_type {
                    RequestedModuleType::Json | RequestedModuleType::Text => "connect",
                    RequestedModuleType::Css => "style",
                    RequestedModuleType::JavaScript => "script-elem",
                };
                let csp_rc = self.csp.borrow().clone();
                let mut csp_ref = csp_rc.borrow_mut();
                if !csp_ref.is_empty() {
                    let doc_u = ModuleSpecifier::parse(&eff_base).ok();
                    let ctx = crate::security::ViolationCtx::simple(doc_u.as_ref(), &eff_base, "");
                    let allowed = csp_ref.check_url_and_record(
                        ctx,
                        csp_kind,
                        module_specifier,
                        active_nonce.as_deref(),
                        false,
                    );
                    if !allowed {
                        return ModuleLoadResponse::Sync(Err(io_err(format!(
                            "Failed to fetch dynamically imported module '{url}': Refused to load script because it violates Content Security Policy."
                        ))));
                    }
                }
            }
        } else {
            let csp_kind = match module_type {
                RequestedModuleType::Json | RequestedModuleType::Text => "connect",
                RequestedModuleType::Css => "style",
                RequestedModuleType::JavaScript => "script-dynamic",
            };
            let csp_rc = self.csp.borrow().clone();
            let mut csp_ref = csp_rc.borrow_mut();
            if !csp_ref.is_empty() {
                let doc_u = ModuleSpecifier::parse(&eff_base).ok();
                let ctx = crate::security::ViolationCtx::simple(doc_u.as_ref(), &eff_base, "");
                let allowed = csp_ref.check_url_and_record(
                    ctx,
                    csp_kind,
                    module_specifier,
                    active_nonce.as_deref(),
                    false,
                );
                if !allowed {
                    return ModuleLoadResponse::Sync(Err(io_err(format!(
                        "Failed to fetch module {}: violates Content Security Policy",
                        url
                    ))));
                }
            }
        }
        let csp_snapshot = self.csp.borrow().borrow().clone();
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
                    worker_cfg.is_some(),
                ));
            }
            _ => {}
        }
        // 1. Per-document cache hit keyed by `(url, module_type)`. Kept during
        //    an active module batch so concurrent roots importing a shared
        //    transitive dependency fetch it once, then flushed via
        //    `clear_ready_cache()` once scripts finish or the realm shrinks.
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
        let is_render_blocking = self
            .script_ctx
            .borrow()
            .borrow_mut()
            .take_render_blocking_url(&url);
        let pending_rt_sink = if maybe_referrer.is_some() {
            self.pending_async_rt.borrow().clone()
        } else {
            None
        };
        let doc_base = eff_base;
        let http_referrer = maybe_referrer
            .map(|r| r.split("#inline-module-").next().unwrap_or(r))
            .filter(|r| {
                !r.is_empty()
                    && *r != "."
                    && !r.starts_with('<')
                    && *r != "about:blank"
                    && *r != "undefined"
                    && ModuleSpecifier::parse(r).is_ok()
            })
            .map(str::to_string)
            .unwrap_or_else(|| doc_base.clone());
        let cache_rc = self.cache.clone();
        let worker_csp_rc = self.csp.borrow().clone();
        let (doc_ref_policy, fetch_creds) = {
            let mut cache = cache_rc.borrow_mut();
            let creds = cache
                .import_credentials
                .remove(&url)
                .unwrap_or_else(|| "same-origin".to_string());
            let rp = cache
                .import_referrer_policies
                .remove(&url)
                .or_else(|| {
                    maybe_referrer
                        .and_then(|r| cache.referrer_policies.get(r))
                        .cloned()
                })
                .or_else(|| cache.referrer_policies.get(&http_referrer).cloned())
                .unwrap_or_else(|| self.referrer_policy.borrow().clone());
            (rp, creds)
        };
        let fetch_sem = self.fetch_sem.clone();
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
                    let _fetch_permit = fetch_sem.acquire_owned().await.ok();
                    if let Some(wcfg) = worker_cfg {
                        let creds = match wcfg.credentials.as_str() {
                            "omit" => crate::ops::FetchCredentials::Omit,
                            "include" => crate::ops::FetchCredentials::Include,
                            _ => crate::ops::FetchCredentials::SameOrigin,
                        };
                        let (csp_kind, doc_url_str, doc_referrer, csp_list, report_cb, init_origin) =
                            if wcfg.initial_graph {
                                let ck = if module_type == RequestedModuleType::Json {
                                    "connect"
                                } else {
                                    "worker"
                                };
                                (
                                    ck,
                                    wcfg.creator_url.clone(),
                                    wcfg.creator_referrer.clone(),
                                    wcfg.creator_csp.clone(),
                                    wcfg.report_creator_violations.clone(),
                                    wcfg.creator_origin.clone(),
                                )
                            } else {
                                let ck = if module_type == RequestedModuleType::Json {
                                    "connect"
                                } else {
                                    "script-elem"
                                };
                                let worker_orig =
                                    if wcfg.worker_url.to_ascii_lowercase().starts_with("data:") {
                                        "null".to_string()
                                    } else {
                                        ModuleSpecifier::parse(&wcfg.worker_url)
                                            .ok()
                                            .map(|u| u.origin().ascii_serialization())
                                            .unwrap_or_else(|| "null".to_string())
                                    };
                                let pending_dyn_vs =
                                    std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
                                let sink = pending_dyn_vs.clone();
                                let cb: std::sync::Arc<
                                    dyn Fn(Vec<crate::security::QueuedCspViolation>) + Send + Sync,
                                > = std::sync::Arc::new(move |vs| {
                                    if let Ok(mut g) = sink.lock() {
                                        g.extend(vs);
                                    }
                                });
                                let res = fetch_worker_module_code(
                                    &url,
                                    proxy_url.as_deref(),
                                    http_client,
                                    module_type,
                                    &blocked_urls,
                                    WorkerFetchParams {
                                        csp_kind: ck,
                                        doc_url_str: doc_base.clone(),
                                        doc_referrer: String::new(),
                                        csp: csp_snapshot,
                                        report_violations: cb,
                                        credentials: creds,
                                        initiator_origin: worker_orig,
                                        referrer_policy: wcfg.referrer_policy.clone(),
                                        referrer_init: wcfg.worker_url.clone(),
                                        cookie_jar: wcfg.cookie_jar.clone(),
                                    },
                                )
                                .await;
                                if let Ok(mut g) = pending_dyn_vs.lock()
                                    && !g.is_empty()
                                {
                                    let mut wcsp = worker_csp_rc.borrow_mut();
                                    for v in g.drain(..) {
                                        wcsp.push_violation(v);
                                    }
                                }
                                guard.finish(&res);
                                return match res {
                                    Ok(entry) => {
                                        let validated = validate_and_synthesize_module_source(
                                            &url,
                                            entry.clone(),
                                            module_type,
                                        );
                                        if validated.as_ref().is_ok_and(|s| {
                                            !s.code.starts_with("/* Invalid JSON module:")
                                        }) {
                                            let mut cache = cache_rc.borrow_mut();
                                            let fk = (entry.final_url.clone(), module_type);
                                            if entry.final_url != url
                                                && !cache.ready.contains_key(&fk)
                                            {
                                                cache.insert_ready(
                                                    entry.final_url.clone(),
                                                    module_type,
                                                    entry.clone(),
                                                );
                                            }
                                            cache.insert_ready(url.clone(), module_type, entry);
                                        }
                                        validated
                                    }
                                    Err(e) => Err(io_err(e)),
                                };
                            };
                        fetch_worker_module_code(
                            &url,
                            proxy_url.as_deref(),
                            http_client,
                            module_type,
                            &blocked_urls,
                            WorkerFetchParams {
                                csp_kind,
                                doc_url_str,
                                doc_referrer,
                                csp: csp_list,
                                report_violations: report_cb,
                                credentials: creds,
                                initiator_origin: init_origin,
                                referrer_policy: if !wcfg.creator_referrer_policy.is_empty() {
                                    wcfg.creator_referrer_policy.clone()
                                } else {
                                    wcfg.referrer_policy.clone()
                                },
                                referrer_init: wcfg.worker_url.clone(),
                                cookie_jar: wcfg.cookie_jar.clone(),
                            },
                        )
                        .await
                    } else {
                        match fetch_module_code(
                            &url,
                            &doc_base,
                            &http_referrer,
                            &doc_ref_policy,
                            &fetch_creds,
                            proxy_url.as_deref(),
                            http_client,
                            module_type,
                            &blocked_urls,
                            &csp_snapshot,
                            active_nonce.as_deref(),
                            pending_rt_sink.as_ref(),
                            is_render_blocking,
                        )
                        .await
                        {
                            Ok((entry, resp_rp)) => {
                                let child_rp = resp_rp.or_else(|| {
                                    (!doc_ref_policy.is_empty()).then(|| doc_ref_policy.clone())
                                });
                                if let Some(rp) = child_rp {
                                    let mut cache = cache_rc.borrow_mut();
                                    cache.referrer_policies.insert(url.clone(), rp.clone());
                                    cache.referrer_policies.insert(entry.final_url.clone(), rp);
                                }
                                Ok(entry)
                            }
                            Err(e) => Err(e),
                        }
                    }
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

/// MODULE_TRACE bracketing + ModuleSource build.
fn format_module_source(
    url: &str,
    code: String,
    module_url_found: Option<ModuleSpecifier>,
) -> ModuleSource {
    let code = if diting_env::env_knobs::parse_env_bool(
        std::env::var("DITING_MODULE_TRACE").ok().as_deref(),
        false,
    ) {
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
                resp_referrer_policy: None,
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
                assert!(src.code.contains("new CSSStyleSheet("));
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
        assert!(
            check_dynamic_module_security(
                &corp_hdrs,
                "https://evil.example",
                &target,
                RequestedModuleType::JavaScript
            )
            .is_err()
        );
        assert!(
            check_dynamic_module_security(
                &corp_hdrs,
                "https://victim.example",
                &target,
                RequestedModuleType::JavaScript
            )
            .is_ok()
        );

        // Cross-origin JSON / CSS modules require CORS ACAO even without CORP.
        let empty = HashMap::new();
        assert!(
            check_dynamic_module_security(
                &empty,
                "https://evil.example",
                &target,
                RequestedModuleType::Json
            )
            .is_err()
        );
        assert!(
            check_dynamic_module_security(
                &empty,
                "https://evil.example",
                &target,
                RequestedModuleType::Css
            )
            .is_err()
        );
        let mut allow_star = HashMap::new();
        allow_star.insert("access-control-allow-origin".to_string(), "*".to_string());
        assert!(
            check_dynamic_module_security(
                &allow_star,
                "https://evil.example",
                &target,
                RequestedModuleType::Json
            )
            .is_ok()
        );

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
                    resp_referrer_policy: None,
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
        assert!(
            check_dynamic_module_security(
                &empty,
                "https://evil.example",
                &target,
                RequestedModuleType::JavaScript
            )
            .is_err()
        );
        let mut allow_star = HashMap::new();
        allow_star.insert("access-control-allow-origin".to_string(), "*".to_string());
        assert!(
            check_dynamic_module_security(
                &allow_star,
                "https://evil.example",
                &target,
                RequestedModuleType::JavaScript
            )
            .is_ok()
        );
        // Same-origin JS module needs no ACAO.
        assert!(
            check_dynamic_module_security(
                &empty,
                "https://victim.example",
                &target,
                RequestedModuleType::JavaScript
            )
            .is_ok()
        );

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

    #[test]
    fn cached_module_flushed_on_clear_ready_releases_bytes_and_enforces_tighter_caps() {
        assert_eq!(MAX_CACHED_MODULES, 1024);
        assert_eq!(MAX_CACHED_MODULE_BYTES, 16 * 1024 * 1024);

        let loader = DitingModuleLoader::new("https://example.com/page/");
        let spec = ModuleSpecifier::parse("https://example.com/assets/app.js").unwrap();
        let code = "export const payload = 'hello-world';".to_string();
        let code_len = code.len();
        loader.seed_cache_entry(
            spec.to_string(),
            CachedModuleEntry {
                code: code.clone(),
                final_url: spec.to_string(),
                content_type: "application/javascript".to_string(),
                resp_referrer_policy: None,
            },
        );
        assert_eq!(loader.cache.borrow().ready.len(), 1);
        assert_eq!(loader.cache.borrow().ready_bytes, code_len);

        // Concurrent sibling module roots in the same batch both hit cache synchronously.
        for _ in 0..2 {
            match loader.load(&spec, None) {
                ModuleLoadResponse::Sync(Ok(src)) => assert_eq!(src.code, code),
                _ => panic!("expected synchronous cache hit during batch load"),
            }
        }
        // Flushing once scripts compile releases all source bytes back to zero.
        loader.clear_ready_cache();
        assert!(loader.cache.borrow().ready.is_empty());
        assert_eq!(loader.cache.borrow().ready_bytes, 0);

        // Oversized entries above MAX_CACHED_MODULE_BYTES are never cached.
        let mut cache = ModuleCache::default();
        let oversized = "x".repeat(MAX_CACHED_MODULE_BYTES + 1);
        cache.insert_ready(
            "https://example.com/huge.js".to_string(),
            RequestedModuleType::JavaScript,
            CachedModuleEntry {
                code: oversized,
                final_url: "https://example.com/huge.js".to_string(),
                content_type: "text/javascript".to_string(),
                resp_referrer_policy: None,
            },
        );
        assert!(cache.ready.is_empty());
        assert_eq!(cache.ready_bytes, 0);
    }

    #[test]
    fn large_module_graph_over_64_concurrent_loads_and_cdn_origin_header_succeed() {
        let _env_guard = crate::PRIVATE_NET_ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let prev_priv = std::env::var_os("DITING_ALLOW_PRIVATE_NETWORK");
        // SAFETY: serialized test-only process env mutation.
        unsafe { std::env::set_var("DITING_ALLOW_PRIVATE_NETWORK", "1") };
        struct RestoreEnv(Option<std::ffi::OsString>);
        impl Drop for RestoreEnv {
            fn drop(&mut self) {
                match self.0.take() {
                    Some(v) => unsafe { std::env::set_var("DITING_ALLOW_PRIVATE_NETWORK", v) },
                    None => unsafe { std::env::remove_var("DITING_ALLOW_PRIVATE_NETWORK") },
                }
            }
        }
        let _restore = RestoreEnv(prev_priv);

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let server = tokio::spawn(async move {
                while let Ok((mut sock, _)) = listener.accept().await {
                    tokio::spawn(async move {
                        let mut buf = [0u8; 4096];
                        let n = sock.read(&mut buf).await.unwrap_or(0);
                        let req = String::from_utf8_lossy(&buf[..n]);
                        let path = req
                            .lines()
                            .next()
                            .and_then(|l| l.split_whitespace().nth(1))
                            .unwrap_or("/");
                        let origin = req.lines().find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            k.eq_ignore_ascii_case("origin").then(|| v.trim().to_string())
                        });
                        // Mimic real CDN CORS behavior: only echo ACAO when the
                        // client actually sent an Origin header.
                        let acao_line = match origin {
                            Some(o) => format!("Access-Control-Allow-Origin: {o}\r\n"),
                            None => String::new(),
                        };
                        let body = format!("export const id = '{path}';");
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/javascript\r\n{acao_line}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = sock.write_all(resp.as_bytes()).await;
                    });
                }
            });

            let mut client = diting_net::HttpClient::new();
            client.allow_private_network = true;
            let client = std::sync::Arc::new(client);

            // 1. Cross-origin CDN parent module importing a sibling CDN chunk
            //    must still send the document's `Origin` header (not omit it
            //    because Referer == target origin).
            let cdn_loader = DitingModuleLoader::new("https://app.example/docs/table");
            cdn_loader.set_http_client(client.clone());
            let parent_ref = format!("http://127.0.0.1:{port}/assets/entry.js");
            let child_spec =
                ModuleSpecifier::parse(&format!("http://127.0.0.1:{port}/assets/chunk.js"))
                    .unwrap();
            let fut = match cdn_loader.load_with_type(
                &child_spec,
                Some(parent_ref.as_str()),
                RequestedModuleType::JavaScript,
            ) {
                ModuleLoadResponse::Async(f) => f,
                ModuleLoadResponse::Sync(r) => panic!("expected async load, got sync: {r:?}"),
            };
            let src = fut
                .await
                .expect("CDN sibling import must carry document Origin and pass CORS");
            assert!(src.code.contains("/assets/chunk.js"), "got: {}", src.code);

            // 2. Launching 80 concurrent module loads in one wave (> old 64 cap)
            //    must queue behind the fetch semaphore without failing.
            let same_origin_base = format!("http://127.0.0.1:{port}/page");
            let loader = DitingModuleLoader::new(&same_origin_base);
            loader.set_http_client(client);
            let mut futs = Vec::with_capacity(80);
            for i in 0..80 {
                let spec =
                    ModuleSpecifier::parse(&format!("http://127.0.0.1:{port}/chunk-{i}.js"))
                        .unwrap();
                match loader.load_with_type(
                    &spec,
                    Some(&same_origin_base),
                    RequestedModuleType::JavaScript,
                ) {
                    ModuleLoadResponse::Async(f) => futs.push(f),
                    ModuleLoadResponse::Sync(Err(e)) => {
                        panic!("chunk {i} failed synchronously under 80-module wave: {e}")
                    }
                    ModuleLoadResponse::Sync(Ok(_)) => {}
                }
            }
            for (i, f) in futs.into_iter().enumerate() {
                let loaded = f
                    .await
                    .unwrap_or_else(|e| panic!("chunk {i} failed in 80-module wave: {e}"));
                assert!(loaded.code.contains(&format!("/chunk-{i}.js")));
            }
            server.abort();
        });
    }
}
