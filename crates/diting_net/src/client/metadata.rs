//! Per-resource-class Fetch-Metadata, split out of client/mod.rs (god-file
//! ratchet): the Chrome vocabulary of `sec-fetch-dest` / `sec-fetch-mode` /
//! default `Accept` triples and the navigation markers that ride them. A
//! parser-loaded subresource never carries the navigation's
//! `document`/`navigate` pair, and `sec-fetch-user ?1` +
//! `upgrade-insecure-requests` exist only on navigations (#203).

/// The Chrome header triple for a resource class.
pub(crate) struct FetchMetadata {
    pub(crate) dest: &'static str,
    pub(crate) mode: &'static str,
    pub(crate) default_accept: &'static str,
}

pub(crate) fn metadata_for(rt: ResourceType) -> FetchMetadata {
    match rt {
        ResourceType::Document => FetchMetadata {
            dest: "document",
            mode: "navigate",
            default_accept: "text/html,application/xhtml+xml,application/xml;q=0.9,image/avif,image/webp,image/apng,*/*;q=0.8,application/signed-exchange;v=b3;q=0.7",
        },
        ResourceType::Script => FetchMetadata {
            dest: "script",
            mode: "no-cors",
            default_accept: "*/*",
        },
        // `<script type=module>`, import(), and `<script crossorigin>`:
        // CORS-mode script fetches.
        ResourceType::ModuleScript
        | ResourceType::CorsScript
        | ResourceType::CorsScriptCredentials => FetchMetadata {
            dest: "script",
            mode: "cors",
            default_accept: "*/*",
        },
        ResourceType::Stylesheet => FetchMetadata {
            dest: "style",
            mode: "no-cors",
            default_accept: "text/css,*/*;q=0.1",
        },
        ResourceType::CorsStylesheet | ResourceType::CorsStylesheetCredentials => FetchMetadata {
            dest: "style",
            mode: "cors",
            default_accept: "text/css,*/*;q=0.1",
        },
        ResourceType::Image => FetchMetadata {
            dest: "image",
            mode: "no-cors",
            default_accept: "image/avif,image/webp,image/apng,image/svg+xml,image/*,*/*;q=0.8",
        },
        ResourceType::Media => FetchMetadata {
            dest: "audio",
            mode: "no-cors",
            default_accept: "*/*",
        },
        ResourceType::TextTrack => FetchMetadata {
            dest: "track",
            mode: "cors",
            default_accept: "*/*",
        },
        ResourceType::Fetch => FetchMetadata {
            dest: "empty",
            mode: "cors",
            default_accept: "*/*",
        },
    }
}

pub(crate) fn is_navigation(rt: ResourceType) -> bool {
    matches!(rt, ResourceType::Document)
}

/// Cross-origin CORS metadata for subresources (`<script type="module">`,
/// `<script crossorigin>`, `<link rel="stylesheet" crossorigin>`), accounting
/// for cross-origin redirect chains (Fetch §4.4 & §4.6).
///
/// - When `tainted_origin` is true (a cross-origin redirect crossed another
///   origin boundary), `Origin` serializes as `"null"`.
/// - For `same-origin` credentials mode (`ModuleScript`, `CorsScript`,
///   `CorsStylesheet`), once any hop in the chain is cross-origin
///   (`ever_cross_origin`), cookies remain omitted even if a redirect bounces
///   back to the initiator's origin.
pub(crate) fn cross_origin_cors_hop(
    rt: ResourceType,
    initiator: Option<&url::Url>,
    target: &url::Url,
    tainted_origin: bool,
    ever_cross_origin: bool,
) -> Option<(String, bool)> {
    let same_origin_creds = match rt {
        ResourceType::ModuleScript | ResourceType::CorsScript | ResourceType::CorsStylesheet => {
            true
        }
        ResourceType::CorsScriptCredentials | ResourceType::CorsStylesheetCredentials => false,
        _ => return None,
    };
    let initiator = initiator?;
    let cross = initiator.origin() != target.origin();
    if !cross && !ever_cross_origin && !tainted_origin {
        return None;
    }
    let origin = if tainted_origin {
        "null".to_string()
    } else {
        initiator.origin().ascii_serialization()
    };
    Some((origin, same_origin_creds))
}

pub(crate) fn cross_origin_cors(
    rt: ResourceType,
    initiator: Option<&url::Url>,
    target: &url::Url,
) -> Option<(String, bool)> {
    cross_origin_cors_hop(rt, initiator, target, false, false)
}

/// CDP `Network.ResourceType`-shaped label for a request. Drives
/// `RequestInfo.resource_type` and the page's NetworkEvent kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ResourceType {
    Document,
    Script,
    ModuleScript,
    CorsScript,
    CorsScriptCredentials,
    Stylesheet,
    CorsStylesheet,
    CorsStylesheetCredentials,
    Image,
    Media,
    TextTrack,
    Fetch,
}

impl ResourceType {
    /// Choose the `ResourceType` for a `<script>` or `<link rel="modulepreload">`
    /// element per WHATWG HTML §2.6.5 ("CORS settings attribute"):
    /// - `crossorigin="use-credentials"` → CORS with credentials (`include`)
    /// - `<script type="module">` (with or without `crossorigin="anonymous"`) →
    ///   CORS with `same-origin` credentials (`ModuleScript`)
    /// - classic `<script crossorigin>` (empty, `"anonymous"`, or invalid value)
    ///   → CORS with `same-origin` credentials (`CorsScript`)
    /// - classic `<script>` without `crossorigin` → `no-cors` (`Script`)
    pub fn for_script(is_module: bool, crossorigin: Option<&str>) -> Self {
        let use_creds = crossorigin
            .map(str::trim)
            .is_some_and(|v| v.eq_ignore_ascii_case("use-credentials"));
        if use_creds {
            return Self::CorsScriptCredentials;
        }
        if is_module {
            Self::ModuleScript
        } else if crossorigin.is_some() {
            Self::CorsScript
        } else {
            Self::Script
        }
    }

    /// Choose the `ResourceType` for a `<link rel="stylesheet">` element per
    /// WHATWG HTML §2.6.5 ("CORS settings attribute").
    pub fn for_stylesheet(crossorigin: Option<&str>) -> Self {
        match crossorigin.map(str::trim) {
            None => Self::Stylesheet,
            Some(v) if v.eq_ignore_ascii_case("use-credentials") => Self::CorsStylesheetCredentials,
            Some(_) => Self::CorsStylesheet,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Document => "Document",
            Self::Script | Self::ModuleScript | Self::CorsScript | Self::CorsScriptCredentials => {
                "Script"
            }
            Self::Stylesheet | Self::CorsStylesheet | Self::CorsStylesheetCredentials => {
                "Stylesheet"
            }
            Self::Image => "Image",
            Self::Media => "Media",
            Self::TextTrack => "TextTrack",
            Self::Fetch => "Fetch",
        }
    }
}

/// Map an `extra_headers` entry key to its wire header name for a request hop.
/// Internal navigation-only reload directives (`__diting_doc_cache_control`)
/// translate to `Cache-Control` on navigation hops and are skipped on
/// subresources; any other internal `__diting_*` sentinel is never sent on the
/// wire.
pub(crate) fn extra_header_wire_name(name: &str, is_navigation: bool) -> Option<&str> {
    if name.eq_ignore_ascii_case("__diting_doc_cache_control") {
        is_navigation.then_some("Cache-Control")
    } else if name
        .get(..9)
        .is_some_and(|p| p.eq_ignore_ascii_case("__diting_"))
    {
        None
    } else {
        Some(name)
    }
}
