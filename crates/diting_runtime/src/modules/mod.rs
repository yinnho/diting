//! The module machinery — ES module compilation, graph loading, dynamic
//! `import()`, and top-level-await evaluation, owned.
//!
//! Batch 10b of the claim campaign. The law is deno_core 0.411's
//! (`modules/map.rs`, `recursive_load.rs`, `map/dynamic.rs`,
//! `map/evaluation.rs`, `runtime/bindings.rs` — studied line by line, helpers
//! copied verbatim where marked); the shape is ours: std-only futures
//! plumbing (no tokio, no futures crate), one context per isolate, no ext
//! machinery. The known dropped weight, each with its reason, is noted at
//! the drop sites; the plan doc holds the full table.
//!
//! The load-bearing design is upstream's and stays: imports are
//! PRE-RESOLVED at compile time. `new_module_from_js_source` compiles the
//! source, walks `get_module_requests()`, and resolves every specifier
//! eagerly into [`ModuleInfo::requests`]; the recursive loader then walks
//! those resolved URLs to fetch the graph, and V8's instantiate-time
//! resolve callback answers from the same table in O(1) — the loader is
//! never called during instantiation (that ordering is what makes redirect
//! aliasing and import maps work at all).

use std::future::Future;
use std::pin::Pin;
use url::Url;

/// Resolved module specifier. Same alias as deno_core
/// (module_specifier.rs: `pub type ModuleSpecifier = Url`) — a URL IS the
/// specifier; 10a made the flip type-identical and this crate keeps it.
pub type ModuleSpecifier = Url;

/// A module's numeric identity. Index into the module map's handle/info
/// vecs; stable for the isolate's lifetime.
pub type ModuleId = usize;

/// A dynamic-import load's identity (one counter, mirroring upstream's
/// `next_load_id`).
pub type ModuleLoadId = i32;

/// The error face loaders speak. deno_core 0.411 aliases this to
/// deno_error's `JsErrorBox`; our embedder only ever constructs
/// `ModuleLoaderError::generic(msg)` and our machinery only ever renders a
/// message (string) or a Chrome-shaped TypeError — so the class machinery
/// would be dead weight. Our own 30-line type; deliberate divergence, the
/// message strings stay identical.
#[derive(Debug, Clone)]
pub struct ModuleLoaderError(String);

impl ModuleLoaderError {
    pub fn generic(msg: impl Into<String>) -> Self {
        Self(msg.into())
    }

    pub fn message(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for ModuleLoaderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ModuleLoaderError {}

/// Module type requested by import attributes (`with { type: "json" | "css" | "text" }`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum RequestedModuleType {
    #[default]
    JavaScript,
    Json,
    Css,
    Text,
}

impl RequestedModuleType {
    /// Stable integer encoding shared by V8 async continuation boxes across
    /// worker, worklet, and iframe module pipelines.
    #[inline]
    pub const fn to_code(self) -> i32 {
        match self {
            Self::JavaScript => 0,
            Self::Json => 1,
            Self::Css => 2,
            Self::Text => 3,
        }
    }

    /// Decode an integer previously produced by [`Self::to_code`].
    #[inline]
    pub const fn from_code(code: i32) -> Self {
        match code {
            1 => Self::Json,
            2 => Self::Css,
            3 => Self::Text,
            _ => Self::JavaScript,
        }
    }
}

/// WHATWG HTML §8.1.6.1 "resolve a module specifier" without import maps,
/// returning a canonical URL string (shared by workers, worklets, and iframes).
pub fn resolve_module_specifier_str(specifier: &str, referrer: &str) -> Result<String, String> {
    if specifier.is_empty() {
        return Err("Relative references must start with either \"/\", \"./\", or \"../\".".into());
    }
    if let Ok(abs) = Url::parse(specifier) {
        return Ok(abs.to_string());
    }
    let is_rel = specifier.starts_with('/')
        || specifier.starts_with("./")
        || specifier.starts_with("../")
        || specifier == "."
        || specifier == "..";
    if !is_rel {
        return Err(format!(
            "Failed to resolve module specifier \"{specifier}\". Relative references must start with either \"/\", \"./\", or \"../\"."
        ));
    }
    let base = Url::parse(referrer)
        .map_err(|_| format!("Invalid referrer URL \"{referrer}\" for \"{specifier}\"."))?;
    if base.cannot_be_a_base() {
        return Err(format!(
            "Failed to resolve relative module specifier \"{specifier}\" against opaque-path base \"{referrer}\"."
        ));
    }
    base.join(specifier)
        .map(|u| u.to_string())
        .map_err(|_| format!("Failed to resolve module specifier \"{specifier}\"."))
}

/// Fetch spec fragment preservation on redirect: if the response URL already
/// carries a fragment, keep it; otherwise inherit the request URL's fragment.
pub fn apply_redirect_fragment(req_url: &str, resp_url: &str) -> String {
    let effective_resp = if resp_url.is_empty() {
        req_url
    } else {
        resp_url
    };
    if effective_resp.contains('#') {
        return effective_resp.to_string();
    }
    if let Some(hash_idx) = req_url.find('#') {
        return format!("{effective_resp}{}", &req_url[hash_idx..]);
    }
    effective_resp.to_string()
}

/// WHATWG Encoding §4.2 "UTF-8 decode": strip ONLY a leading UTF-8 BOM
/// (`0xEF 0xBB 0xBF`) — never sniff UTF-16 BOMs or honor HTTP `charset=` —
/// and decode the remaining bytes as UTF-8 with U+FFFD replacement.
pub fn decode_utf8_bom_only(bytes: &[u8]) -> String {
    let stripped = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    String::from_utf8_lossy(stripped).into_owned()
}

fn is_http_token_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric()
        || matches!(
            b,
            b'!' | b'#'
                | b'$'
                | b'%'
                | b'&'
                | b'\''
                | b'*'
                | b'+'
                | b'-'
                | b'.'
                | b'^'
                | b'_'
                | b'`'
                | b'|'
                | b'~'
        )
}

/// Strict WHATWG MIME Sniffing §4.4 + §4.6 JSON MIME type check.
/// Rejects malformed types/subtypes containing spaces, control characters,
/// non-ASCII bytes, quotes, separators, extra `/`, or missing `/` (e.g.
/// `text+json`, `text/json/json+json`, `image/json`).
pub fn is_valid_json_mime(raw: &str) -> bool {
    let trimmed = raw.trim_matches(['\t', '\n', '\r', ' ']);
    let before_semi = trimmed.split(';').next().unwrap_or("");
    let Some((ty, sub_raw)) = before_semi.split_once('/') else {
        return false;
    };
    let sub = sub_raw.trim_end_matches(['\t', '\n', '\r', ' ']);
    if ty.is_empty()
        || sub.is_empty()
        || !ty.bytes().all(is_http_token_byte)
        || !sub.bytes().all(is_http_token_byte)
    {
        return false;
    }
    let ty_lo = ty.to_ascii_lowercase();
    let sub_lo = sub.to_ascii_lowercase();
    (sub_lo == "json" && (ty_lo == "application" || ty_lo == "text")) || sub_lo.ends_with("+json")
}

/// WHATWG URL §6 origin serialization: `blob:` only inherits its inner URL's
/// origin when the inner scheme is `http` or `https` (otherwise `"null"`).
pub fn whatwg_url_origin(u: &url::Url) -> String {
    if u.scheme() == "blob" {
        if let Ok(inner) = url::Url::parse(u.path()) {
            if matches!(inner.scheme(), "http" | "https") {
                return inner.origin().ascii_serialization();
            }
        }
        return "null".to_string();
    }
    u.origin().ascii_serialization()
}

/// Parse `raw` as a WHATWG URL and serialize its origin per [`whatwg_url_origin`],
/// returning `None` when `raw` is not a valid URL.
pub fn whatwg_url_origin_str(raw: &str) -> Option<String> {
    url::Url::parse(raw).ok().map(|u| whatwg_url_origin(&u))
}

/// Canonical WHATWG MIME Sniffing §4.2 JavaScript MIME essence check (all 16
/// essences), shared across `diting_webidl` (ServiceWorker/script MIME gates),
/// `diting_js` (`module_loader`, `worker_fetch`), and `diting_page`.
pub fn is_javascript_mime_essence(raw: &str) -> bool {
    let base = raw
        .split(';')
        .next()
        .unwrap_or("")
        .trim_matches(['\t', '\n', '\r', '\x0C', ' '])
        .to_ascii_lowercase();
    matches!(
        base.as_str(),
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

/// A loaded module's body and optional post-redirect canonical URL.
#[derive(Debug, Clone)]
pub struct ModuleSource {
    pub code: String,
    /// Post-redirect URL when the transport followed HTTP 3xx redirects so
    /// `import.meta.url`, `import.meta.resolve`, and relative child imports
    /// resolve against the final response URL per WHATWG HTML.
    pub module_url_found: Option<ModuleSpecifier>,
}

/// What a loader's `load` hands back: bytes now, or a future that produces
/// them. Kept shape-compatible with deno_core's enum so the embedder's
/// loader flip stays mechanical.
pub enum ModuleLoadResponse {
    Sync(Result<ModuleSource, ModuleLoaderError>),
    Async(Pin<Box<dyn Future<Output = Result<ModuleSource, ModuleLoaderError>> + 'static>>),
}

/// The embedder's module face. Two calls, both sync to enter:
/// `resolve` maps a specifier + referrer to a URL (import-map and base-url
/// territory — runs at compile time for every import edge), `load_with_type`
/// fetches a resolved URL's body and synthesizes JSON/CSS modules when asked.
pub trait ModuleLoader {
    /// Resolve `specifier` as imported from `referrer`.
    ///
    /// The referrer `"."` denotes the root module passed to the side-load
    /// face (a page's `<script type=module src>` resolved against the
    /// document base — import maps must not remap the root).
    fn resolve(
        &self,
        specifier: &str,
        referrer: &str,
    ) -> Result<ModuleSpecifier, ModuleLoaderError>;

    /// Fetch a resolved module's source as JavaScript.
    fn load(&self, specifier: &ModuleSpecifier, maybe_referrer: Option<&str>)
        -> ModuleLoadResponse;

    /// Whether `with { type: "css" }` module imports are allowed in this realm.
    /// HTML §8.1.6.5 forbids CSS module scripts in Worker/ServiceWorker contexts.
    fn allow_css_modules(&self) -> bool {
        true
    }

    /// Resolve `specifier` with per-script [`ScriptHostOptions`] attached via
    /// V8 `ScriptOrigin::host_defined_options`, stack inspection, or CPED.
    fn resolve_with_options(
        &self,
        specifier: &str,
        referrer: &str,
        options: Option<&ScriptHostOptions>,
    ) -> Result<ModuleSpecifier, ModuleLoaderError> {
        let _ = options;
        self.resolve(specifier, referrer)
    }

    /// Look up [`ScriptHostOptions`] to embed in a compiled module's
    /// `ScriptOrigin::host_defined_options`.
    fn host_options_for_module(&self, _name: &str, _base_url: &str) -> Option<ScriptHostOptions> {
        None
    }

    /// Record a freshly compiled V8 module's `script_id` alongside its
    /// [`ScriptHostOptions`] so `setTimeout(string)` and indirect `eval` can
    /// recover the active script's base URL, nonce, credentials, and referrer
    /// policy via `v8::StackTrace`.
    fn on_module_compiled(
        &self,
        _script_id: i32,
        _name: &str,
        _base_url: &str,
        _opts: &ScriptHostOptions,
    ) {
    }

    /// Look up active [`ScriptHostOptions`] for a list of V8 `script_id`s
    /// walked from the top of the current JS call stack.
    fn options_for_script_ids(&self, _ids: &[i32]) -> Option<ScriptHostOptions> {
        None
    }

    /// Fetch a resolved module's source for a specific [`RequestedModuleType`].
    /// Default implementation accepts JavaScript and rejects non-JS attributes
    /// unless overridden by an embedder supporting JSON/CSS module scripts.
    fn load_with_type(
        &self,
        specifier: &ModuleSpecifier,
        maybe_referrer: Option<&str>,
        module_type: RequestedModuleType,
    ) -> ModuleLoadResponse {
        match module_type {
            RequestedModuleType::JavaScript => self.load(specifier, maybe_referrer),
            RequestedModuleType::Json => ModuleLoadResponse::Sync(Err(ModuleLoaderError::generic(
                format!("JSON modules are not supported by this loader ({specifier})"),
            ))),
            RequestedModuleType::Css => ModuleLoadResponse::Sync(Err(ModuleLoaderError::generic(
                format!("CSS modules are not supported by this loader ({specifier})"),
            ))),
            RequestedModuleType::Text => ModuleLoadResponse::Sync(Err(ModuleLoaderError::generic(
                format!("Text modules are not supported by this loader ({specifier})"),
            ))),
        }
    }
}

/// Why a module op failed. `Exception` carries a live V8 exception
/// (compile error, instantiation error, evaluation throw) that must be
/// re-thrown/rejected VERBATIM; `Loader` is a message-shaped failure
/// (resolution, fetch) that renders as a TypeError on the dynamic-import
/// path — Chrome's face for both resolution and network failures.
/// `Terminated` is the watchdog interrupt (no exception object exists).
pub(crate) enum ModuleError {
    Exception(v8::Global<v8::Value>),
    Loader(ModuleLoaderError),
    Terminated,
}

/// Resolves a module using this algorithm:
/// <https://html.spec.whatwg.org/multipage/webappapis.html#resolve-a-module-specifier>
///
/// Verbatim from deno_core 0.411 `module_specifier.rs` (MIT, Copyright
/// 2018-2026 the Deno authors) minus the error enum's field shapes — the
/// branches and their order are the algorithm, and the algorithm is the
/// compatibility.
pub fn resolve_import(specifier: &str, base: &str) -> Result<ModuleSpecifier, url::ParseError> {
    match Url::parse(specifier) {
        // 1. Apply the URL parser to specifier.
        //    If the result is not failure, return the result.
        Ok(url) => Ok(url),

        // 2. If specifier does not start with the character U+002F SOLIDUS (/),
        //    the two-character sequence U+002E FULL STOP, U+002F SOLIDUS (./),
        //    or the three-character sequence U+002E FULL STOP, U+002E FULL STOP,
        //    U+002F SOLIDUS (../), return failure.
        Err(url::ParseError::RelativeUrlWithoutBase)
            if !(specifier.starts_with('/')
                || specifier.starts_with("./")
                || specifier.starts_with("../")) =>
        {
            Err(url::ParseError::RelativeUrlWithoutBase)
        }

        // 3. Return the result of applying the URL parser to specifier with
        //    base URL as the base URL.
        Err(url::ParseError::RelativeUrlWithoutBase) => {
            let base = Url::parse(base)?;
            base.join(specifier)
        }

        // If parsing the specifier as a URL failed for a different reason
        // than it being relative, always return the original error. We don't
        // want to return `ImportPrefixMissing` or `InvalidBaseUrl` if the
        // real problem lies somewhere else.
        Err(err) => Err(err),
    }
}

pub mod child_graph;
pub(crate) mod dynamic;
pub(crate) mod eval;
pub mod host_options;
pub mod import_map;
pub(crate) mod load;
pub(crate) mod map;

pub use child_graph::{
    eval_synthetic_default, ChildCompileError, ChildEvalOutcome, ChildModEntry, ChildModuleGraph,
    ChildModuleRequest,
};
pub use dynamic::import_module_dynamically;
pub use eval::ModuleEvalError;
pub use host_options::ScriptHostOptions;
pub use import_map::ImportMap;
pub use map::{parse_import_attributes, ImportAttrError, ModuleMap};
