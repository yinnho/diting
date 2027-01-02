//! Engine-agnostic WHATWG ES module types, specifier resolution, import maps,
//! MIME sniffing, origin serialization, and the [`ModuleLoader`] trait.

use std::future::Future;
use std::pin::Pin;
use url::Url;

pub mod import_map;
pub use import_map::ImportMap;

/// Resolved module specifier (`Url`).
pub type ModuleSpecifier = Url;

/// A module's numeric identity (index into the module map).
pub type ModuleId = usize;

/// A dynamic-import load's identity.
pub type ModuleLoadId = i32;

const CPED_PREFIX: &str = "\u{001F}diting_sho\u{001F}";

/// HTML §8.1.5 script fetch options + base URL identity attached to a compiled
/// classic script or ES module.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScriptHostOptions {
    /// Script base URL (empty = inherit current document/realm base URL).
    pub base_url: String,
    /// Cryptographic CSP nonce inherited by dynamic `import()` / string timers.
    pub nonce: String,
    /// Credentials mode (`""`, `"same-origin"`, `"include"`, `"omit"`).
    pub credentials: String,
    /// Referrer policy token (`""` = inherit document/realm policy).
    pub referrer_policy: String,
    /// True for cross-origin classic scripts without `crossorigin` and
    /// cross-origin `importScripts()` (`base URL = null` per HTML §8.1.5.1).
    pub opaque_base: bool,
}

impl ScriptHostOptions {
    /// Serialize into a compact delimiter-framed string suitable for CPED or
    /// host-defined script metadata storage.
    pub fn encode_cped_string(&self) -> String {
        let mut buf = String::with_capacity(
            CPED_PREFIX.len()
                + self.base_url.len()
                + self.nonce.len()
                + self.credentials.len()
                + self.referrer_policy.len()
                + 8,
        );
        buf.push_str(CPED_PREFIX);
        buf.push_str(&self.base_url);
        buf.push('\u{001F}');
        buf.push_str(&self.nonce);
        buf.push('\u{001F}');
        buf.push_str(&self.credentials);
        buf.push('\u{001F}');
        buf.push_str(&self.referrer_policy);
        buf.push('\u{001F}');
        buf.push(if self.opaque_base { '1' } else { '0' });
        buf
    }

    /// Parse a string previously produced by [`Self::encode_cped_string`].
    pub fn decode_cped_string(s: &str) -> Option<Self> {
        let rest = s.strip_prefix(CPED_PREFIX)?;
        let mut parts = rest.split('\u{001F}');
        let base_url = parts.next()?.to_string();
        let nonce = parts.next()?.to_string();
        let credentials = parts.next()?.to_string();
        let referrer_policy = parts.next()?.to_string();
        let opaque_base = parts.next()? == "1";
        Some(Self {
            base_url,
            nonce,
            credentials,
            referrer_policy,
            opaque_base,
        })
    }

    /// Normalize a `<script crossorigin>` attribute string into HTML fetch
    /// credentials mode (`"include"` for `"use-credentials"`, else `"same-origin"`).
    pub fn credentials_from_crossorigin(crossorigin: Option<&str>) -> String {
        if crossorigin.is_some_and(|c| c.trim().eq_ignore_ascii_case("use-credentials")) {
            "include".to_string()
        } else {
            "same-origin".to_string()
        }
    }
}

/// Error returned by [`ModuleLoader::resolve`] and [`ModuleLoader::load`].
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
    /// Stable integer encoding shared by async continuation boxes across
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
        if let Ok(inner) = url::Url::parse(u.path())
            && matches!(inner.scheme(), "http" | "https")
        {
            return inner.origin().ascii_serialization();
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
/// essences).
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

/// What a loader's `load` hands back: bytes now, or a future that produces them.
pub enum ModuleLoadResponse {
    Sync(Result<ModuleSource, ModuleLoaderError>),
    Async(Pin<Box<dyn Future<Output = Result<ModuleSource, ModuleLoaderError>> + 'static>>),
}

/// The embedder's module loader interface shared by V8 (`diting_runtime`) and
/// Yinglong (`diting_runtime_yl`).
pub trait ModuleLoader {
    /// Resolve `specifier` as imported from `referrer`.
    fn resolve(
        &self,
        specifier: &str,
        referrer: &str,
    ) -> Result<ModuleSpecifier, ModuleLoaderError>;

    /// Fetch a resolved module's source as JavaScript.
    fn load(&self, specifier: &ModuleSpecifier, maybe_referrer: Option<&str>)
    -> ModuleLoadResponse;

    /// Whether `with { type: "css" }` module imports are allowed in this realm.
    fn allow_css_modules(&self) -> bool {
        true
    }

    /// Resolve `specifier` with per-script [`ScriptHostOptions`].
    fn resolve_with_options(
        &self,
        specifier: &str,
        referrer: &str,
        options: Option<&ScriptHostOptions>,
    ) -> Result<ModuleSpecifier, ModuleLoaderError> {
        let _ = options;
        self.resolve(specifier, referrer)
    }

    /// Look up [`ScriptHostOptions`] to embed in a compiled module.
    fn host_options_for_module(&self, _name: &str, _base_url: &str) -> Option<ScriptHostOptions> {
        None
    }

    /// Record a freshly compiled module's `script_id` alongside its
    /// [`ScriptHostOptions`].
    fn on_module_compiled(
        &self,
        _script_id: i32,
        _name: &str,
        _base_url: &str,
        _opts: &ScriptHostOptions,
    ) {
    }

    /// Look up active [`ScriptHostOptions`] for a list of `script_id`s walked
    /// from the top of the current JS call stack.
    fn options_for_script_ids(&self, _ids: &[i32]) -> Option<ScriptHostOptions> {
        None
    }

    /// Fetch a resolved module's source for a specific [`RequestedModuleType`].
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

/// Resolves a module using the WHATWG HTML algorithm:
/// <https://html.spec.whatwg.org/multipage/webappapis.html#resolve-a-module-specifier>
pub fn resolve_import(specifier: &str, base: &str) -> Result<ModuleSpecifier, url::ParseError> {
    match Url::parse(specifier) {
        Ok(url) => Ok(url),
        Err(url::ParseError::RelativeUrlWithoutBase)
            if !(specifier.starts_with('/')
                || specifier.starts_with("./")
                || specifier.starts_with("../")) =>
        {
            Err(url::ParseError::RelativeUrlWithoutBase)
        }
        Err(url::ParseError::RelativeUrlWithoutBase) => {
            let base = Url::parse(base)?;
            base.join(specifier)
        }
        Err(err) => Err(err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn script_host_options_cped_roundtrip_and_credentials() {
        assert_eq!(
            ScriptHostOptions::credentials_from_crossorigin(Some("use-credentials")),
            "include"
        );
        assert_eq!(
            ScriptHostOptions::credentials_from_crossorigin(Some("  USE-CREDENTIALS ")),
            "include"
        );
        assert_eq!(
            ScriptHostOptions::credentials_from_crossorigin(Some("anonymous")),
            "same-origin"
        );
        assert_eq!(
            ScriptHostOptions::credentials_from_crossorigin(None),
            "same-origin"
        );

        let opts = ScriptHostOptions {
            base_url: "https://example.test/a/b.js".into(),
            nonce: "n123".into(),
            credentials: "include".into(),
            referrer_policy: "origin".into(),
            opaque_base: true,
        };
        let enc = opts.encode_cped_string();
        assert_eq!(ScriptHostOptions::decode_cped_string(&enc), Some(opts));
    }
}
