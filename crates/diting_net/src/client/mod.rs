use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use diting_wire::header::{HeaderMap, HeaderName, HeaderValue, USER_AGENT};
use diting_wire::redirect::Policy;
use diting_wire::{Client, Method};
use tokio::sync::RwLock;
use url::Url;

use crate::cookies::CookieJar;

mod cache;
pub mod cache_fetch;
pub mod cache_policy;
mod doc_intercept;
pub(crate) mod metadata;
mod observer;
pub mod policy;
pub mod pool;
pub(crate) mod routing;
mod scripted_meta;
pub mod ssrf;
mod stealth;

pub use cache::HttpCache;
pub use cache_fetch::{
    apply_request_cache_headers, effective_cache_mode, FetchCacheEntry, FetchCacheLookup,
    FetchCacheStore, FetchResponseMeta, IDLE_FETCH_CACHE_ENTRY_BYTES, IDLE_FETCH_CACHE_TOTAL_BYTES,
};
pub use doc_intercept::map_intercept_fail;
pub use metadata::ResourceType;
pub use observer::{
    CallbackRegistry, InterceptResolution, InterceptedRequest, RedirectHop, RequestCallback,
    RequestInfo, ResponseCallback, INTERCEPT_RESOLUTION_TIMEOUT_MS,
};
pub use scripted_meta::NetError;

use policy::custom_cert_store_requested;
pub(crate) use policy::fetch_file_url;
pub use policy::{
    allow_file_access, env_allows_private_network, parse_scoped_cidrs, set_allow_file_access,
    set_allow_network, set_allow_private_network, validate_url, ScopedCidr,
};

pub use crate::chrome_headers::derive_client_hints;
pub use ssrf::{
    forbidden_after_dns, is_forbidden_base, is_forbidden_ip, is_private_host_str, is_ssrf_error,
    SsrfBlockedError, SsrfGuardResolver,
};

/// The international Accept-Language a leg advertises when the route or the
/// variant table says so (the geo-variant class, LexBench challenge
/// 2026-11-21): openai/shopify/canva answer a zh-CN request with a 30x
/// straight into the localized page. A proxied leg — whose exit is anyway
/// abroad — and a variant-table domain (see
/// [`wants_international_language`]) speak this; every other direct leg
/// keeps the configured default (zh-CN), and an explicit
/// `DITING_ACCEPT_LANGUAGE` / `set_accept_language` pins all legs.
pub const INTERNATIONAL_LANGUAGE: &str = "en-US,en;q=0.9";

/// Whether the request for `url` riding `via_proxy` should advertise
/// [`INTERNATIONAL_LANGUAGE`]: proxied legs, plus the variant table's
/// direct-leg domains that negotiate a zh shell to zh-CN requests
/// (`diting_env::env_knobs::en_variant_language`). A pinned language wins
/// over both at the call sites.
pub fn wants_international_language(url: &str, via_proxy: bool) -> bool {
    via_proxy || diting_env::env_knobs::en_variant_language(url)
}

/// A script-initiated fetch()/XHR currently flying (one entry per redirect
/// hop, mirroring the `in_flight` counter). Exists so a caller whose eval
/// timed out can ask "is it still executing?" instead of re-issuing the
/// request — a hung scripted request used to be invisible until its 30s
/// read timeout (tmall publish report, #116). `age_ms` is computed by the
/// reader against `dispatched_at_ms`.
#[derive(Debug, Clone)]
pub struct InFlightScripted {
    pub url: String,
    pub method: String,
    pub dispatched_at_ms: u64,
}

pub fn epoch_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Drop-decrement twin of the manual `in_flight` fetch_add (#309): the
/// add/sub pairs leaked a count whenever the enclosing future was
/// cancelled between them — a realm swap (init_js drops the old Vm)
/// mid-send kills a page's fetch() op future, none of the exit paths run
/// the sub, and the session's settle fast paths (both require
/// `active_requests() == 0`) stay dead for its remaining life. In the
/// 940-page crawl the leak climbed monotonically per session and every
/// settle window burned its full budget. `drop(guard)` at the old sub
/// sites keeps the counted window identical; cancellation lands on Drop
/// instead of on nothing. `None` (a runtime with no owning HttpClient)
/// is a no-op, matching the old `if let Some(counter)` subs.
pub struct InFlightDecrement(pub Option<Arc<std::sync::atomic::AtomicU32>>);

impl Drop for InFlightDecrement {
    fn drop(&mut self) {
        if let Some(counter) = self.0.take() {
            counter.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
        }
    }
}

/// A client builder with the implicit system/env proxy matcher turned off.
/// Every HTTP client the engine builds goes through here — the plain
/// clients below and the stealth ones in `wreq_client`.
///
/// The transport would otherwise read `HTTP_PROXY` / `HTTPS_PROXY` /
/// `ALL_PROXY` from the environment, which silently routes engine traffic
/// through a proxy the operator never configured in the engine —
/// `use_proxy:false` fetches, search's direct-first tier, robots checks,
/// downloads, all of it. When that env proxy dies, every public fetch fails
/// with an error that never mentions a proxy (obscura#491). The engine's
/// proxy decision is explicit instead: `DITING_PROXY` / the context
/// `proxy_url`, attached with `.proxy()` at the call sites — and
/// `.no_proxy()` must come BEFORE that attach, since it also clears any
/// already-pushed proxy.
///
/// SSL_CERT_FILE / SSL_CERT_DIR (opt-in only) load a cert store from those
/// paths, so hosts behind a private/national CA verify; unset (or a failed
/// build) keeps the bundled default roots.
pub fn client_builder_no_env_proxy() -> diting_wire::ClientBuilder {
    let builder = diting_wire::Client::builder().no_proxy();
    if !custom_cert_store_requested(
        std::env::var_os("SSL_CERT_FILE").as_deref(),
        std::env::var_os("SSL_CERT_DIR").as_deref(),
    ) {
        return builder;
    }
    match diting_wire::tls::trust::CertStore::builder()
        .set_default_paths()
        .build()
    {
        Ok(store) => builder.tls_cert_store(store),
        Err(e) => {
            tracing::warn!(
                "SSL_CERT_FILE/SSL_CERT_DIR set but cert store failed to build ({}); using default roots",
                e
            );
            builder
        }
    }
}

/// The option set every plain (non-stealth) client shares — the private
/// `HttpClient` builders and `shared_pool::build` both come through here,
/// so a shared pool entry and a private client can never drift apart.
///
/// Browser timeout semantics (#49), not scraper semantics: no total-cap
/// `.timeout()` — headers get 30s from request start, then every body
/// chunk resets the stall clock, so a large-but-live body (the xhs
/// publish page's 32MB ffmpeg-core.wasm at real CDN speed, ~40s) streams
/// to completion instead of dying mid-read at 30s. Plus the bug #24
/// half-dead-pool hygiene: short idle window + TCP keepalive so a
/// connection NAT-dropped while idle is reaped, not handed back out.
pub(crate) fn tuned_builder(builder: diting_wire::ClientBuilder) -> diting_wire::ClientBuilder {
    builder
        .redirect(Policy::none())
        .read_timeout(Duration::from_secs(30))
        .connect_timeout(Duration::from_secs(10))
        .pool_idle_timeout(Duration::from_secs(20))
        .pool_max_idle_per_host(6)
        .tcp_keepalive(Duration::from_secs(30))
}

#[derive(Debug, Clone)]
pub struct Response {
    pub url: Url,
    pub status: u16,
    pub headers: HashMap<String, String>,
    pub body: Vec<u8>,
    pub redirected_from: Vec<Url>,
    /// The redirect trail WITH per-hop status: TARGET url + the 3xx that
    /// sent it — the same shape the network-event face reports (#203).
    /// Filled by both engine walks (plain and the wreq stealth
    /// stack), so the scripted-fetch walk can surface a stealth-served
    /// chain's hops (#231 — wreq resolves redirects internally and the
    /// trail used to vanish on the stealth build). Synthesized responses
    /// (tracker blocks, file://, intercepts) carry an empty vec.
    pub redirect_hops: Vec<RedirectHop>,
    /// The outbound header set of the final hop, lowercased like
    /// `headers` (#97). Snapshot of what the engine itself put on the
    /// request — the fully-built set on the plain transport, the
    /// builder-level set on the wreq transport (the emulation's
    /// transport defaults merge at send time inside wreq and are not
    /// visible here). Synthesized responses (file://, data:, tracker
    /// blocks, intercept fulfillments) carry an honest empty map: no
    /// request went on any wire.
    pub request_headers: HashMap<String, String>,
    /// True when this response was served from the bounded in-memory HTTP cache.
    pub from_cache: bool,
    /// True when the final wire hop of this response was delivered via the
    /// upstream proxy leg (explicit proxy, auto-proxy, hedge winner, or
    /// failover). `false` for direct wire hops and synthesized responses.
    pub via_proxy: bool,
}

impl Response {
    /// Decode the body as text, honoring the response charset.
    ///
    /// Uses the HTTP `Content-Type` header's `charset=` parameter, then for
    /// HTML responses falls back to sniffing `<meta charset>` in the first
    /// 1KB, then UTF-8. Mirrors browser behaviour per the HTML5 spec.
    pub fn text(&self) -> String {
        if self.is_html() {
            crate::encoding::decode_response(&self.body, self.content_type())
        } else {
            crate::encoding::decode_non_html(&self.body, self.content_type())
        }
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .get(&name.to_lowercase())
            .or_else(|| {
                self.headers
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case(name))
                    .map(|(_, v)| v)
            })
            .map(|s| s.as_str())
    }

    pub fn content_type(&self) -> Option<&str> {
        self.header("content-type")
    }

    pub fn is_html(&self) -> bool {
        self.content_type()
            .map(|ct| ct.contains("text/html"))
            .unwrap_or(false)
    }
}

pub struct HttpClient {
    client: tokio::sync::OnceCell<Arc<Client>>,
    /// Direct-connect client (no proxy). Built once on first use.
    direct_client: tokio::sync::OnceCell<Arc<Client>>,
    /// Proxy client for known-blocked domains when no explicit proxy was
    /// configured. Built once on first auto-proxy hit from `DITING_PROXY`;
    /// `None` inside means the env var is unset (every later check falls
    /// through to the direct client without rebuilding).
    auto_proxy_client: tokio::sync::OnceCell<Option<Arc<Client>>>,
    proxy_url: Option<String>,
    pub cookie_jar: Arc<CookieJar>,
    pub user_agent: RwLock<String>,
    /// Same default and env knob as the stealth transport (`diting_net::wreq_client`),
    /// so both transports advertise one Accept-Language (obscura #777 class).
    pub accept_language: RwLock<String>,
    /// True once the language was explicitly chosen — `DITING_ACCEPT_LANGUAGE`
    /// at construction or a `set_accept_language` call. Pinned means every
    /// leg advertises it; unpinned means the language follows the route/table
    /// (proxied and variant-table legs speak [`INTERNATIONAL_LANGUAGE`], the
    /// rest the default zh-CN).
    pub lang_pinned: std::sync::atomic::AtomicBool,
    pub extra_headers: RwLock<HashMap<String, String>>,
    pub in_flight: Arc<std::sync::atomic::AtomicU32>,
    /// Per-hop registry of the requests behind `in_flight` — url/method/
    /// dispatch time, so hung scripted fetches are observable while they
    /// hang, not only after their 30s read timeout (#116).
    pub in_flight_list: std::sync::Arc<std::sync::Mutex<Vec<InFlightScripted>>>,
    pub block_trackers: bool,
    /// When true, `validate_url` lets localhost / RFC1918 / link-local addresses
    /// through in addition to the `DITING_ALLOW_PRIVATE_NETWORK` env var.
    /// Set via `--allow-private-network` on the CLI (issue #33).
    pub allow_private_network: bool,
    /// On a stealth page every request this client makes rides the wreq
    /// emulation stack (same TLS fingerprint the navigation presented):
    /// stylesheets, module scripts, render prefetches and form posts
    /// through the `fetch*` entry points, and JS fetch()/XHR hops through
    /// [`Self::scripted_stealth_hop`] — one cookie jar behind two JA3s is a
    /// bot tell (#116, the bilibili 412 lesson: the WAF held the scripted
    /// request until xhr.timeout fired while the document sailed through on
    /// the stealth handshake). Set by `BrowserContext` when
    /// `context.stealth`; plain contexts never set it.
    pub rides_stealth: bool,
    /// The context's requested TLS fingerprint (`tls_fingerprint` param),
    /// baked into the wreq transport so the scripted hop presents the same
    /// profile — and the same platform, derived from the UA — as the page's
    /// own stealth client.
    pub tls_fingerprint: Option<String>,
    /// Build the plain clients on [`crate::chrome_client_builder`] (Chrome
    /// handshake + default headers) instead of the stock BoringSSL one. Set
    /// before the first request; the product tools that borrow this client
    /// (download) turn it on so a tool fetch presents the same handshake a
    /// stealth session does.
    pub emulate_chrome: bool,
    /// The emulating transport scripted hops ride on a stealth page, built
    /// once on first need, sharing this client's cookie jar and proxy
    /// posture.
    stealth_transport: tokio::sync::OnceCell<Arc<crate::StealthHttpClient>>,
    /// Shared context-level HTTP cache.
    pub(super) http_cache: Arc<cache::HttpCache>,
    /// Page-local subresource memory cache checked before `http_cache`.
    /// Aliases `http_cache` on standalone clients so a single-tab `HttpClient`
    /// never allocates two 8 MiB caches storing duplicate subresource copies;
    /// `set_shared_http_cache` swaps only `http_cache`, preserving an
    /// independent page-local `memory_cache` for multi-target contexts.
    pub(super) memory_cache: Arc<cache::HttpCache>,
    pub(super) cache_disabled: std::sync::atomic::AtomicBool,
    pub(super) last_failed_redirects: Arc<std::sync::Mutex<Vec<RedirectHop>>>,
    ignore_cert_errors: std::sync::atomic::AtomicBool,
    offline: std::sync::atomic::AtomicBool,
    insecure_client: tokio::sync::OnceCell<Arc<Client>>,
    /// When true (set by `clone_fresh_pool`), bypass process-global shared
    /// connection pools so a request running on an auxiliary `current_thread`
    /// Tokio runtime (sync XHR / `importScripts`) never shares an HTTP/2
    /// connection whose driver is parked on the page's main runtime.
    fresh_pool: bool,
}

impl HttpClient {
    pub fn new() -> Self {
        Self::with_cookie_jar(Arc::new(CookieJar::new()))
    }

    pub fn with_cookie_jar(cookie_jar: Arc<CookieJar>) -> Self {
        Self::with_options(cookie_jar, None)
    }

    pub fn with_options(cookie_jar: Arc<CookieJar>, proxy_url: Option<&str>) -> Self {
        Self::with_full_options(cookie_jar, proxy_url, false)
    }

    pub fn with_full_options(
        cookie_jar: Arc<CookieJar>,
        proxy_url: Option<&str>,
        allow_private_network: bool,
    ) -> Self {
        let http_cache = Arc::new(cache::HttpCache::new());
        let memory_cache = Arc::clone(&http_cache);
        HttpClient {
            client: tokio::sync::OnceCell::new(),
            direct_client: tokio::sync::OnceCell::new(),
            auto_proxy_client: tokio::sync::OnceCell::new(),
            proxy_url: proxy_url.map(diting_env::env_knobs::normalize_proxy_url),
            cookie_jar,
            user_agent: RwLock::new(diting_env::env_knobs::default_user_agent()),
            accept_language: RwLock::new(diting_env::locale::default_accept_language()),
            lang_pinned: std::sync::atomic::AtomicBool::new(
                diting_env::env_knobs::accept_language_pinned(),
            ),
            extra_headers: RwLock::new(HashMap::new()),
            in_flight: Arc::new(std::sync::atomic::AtomicU32::new(0)),
            in_flight_list: Arc::new(std::sync::Mutex::new(Vec::new())),
            block_trackers: false,
            allow_private_network,
            rides_stealth: false,
            tls_fingerprint: None,
            emulate_chrome: false,
            stealth_transport: tokio::sync::OnceCell::new(),
            http_cache,
            memory_cache,
            cache_disabled: std::sync::atomic::AtomicBool::new(false),
            last_failed_redirects: Arc::new(std::sync::Mutex::new(Vec::new())),
            ignore_cert_errors: std::sync::atomic::AtomicBool::new(false),
            offline: std::sync::atomic::AtomicBool::new(false),
            insecure_client: tokio::sync::OnceCell::new(),
            fresh_pool: false,
        }
    }

    /// Build a sibling `HttpClient` that preserves this client's configuration,
    /// shared cookie jar, and in-flight tracking, but starts with empty
    /// connection pools (`OnceCell::new()`). Required when driving a request on
    /// a separate `current_thread` Tokio runtime (e.g. synchronous XHR) while
    /// the owning runtime is parked: reusing a pooled HTTP/2 connection whose
    /// driver task lives on the parked runtime would deadlock until timeout.
    pub fn clone_fresh_pool(&self) -> Self {
        let ua = self
            .user_agent
            .try_read()
            .map(|g| g.clone())
            .unwrap_or_else(|_| diting_env::chrome_target::UA_DEFAULT.to_string());
        let lang = self
            .accept_language
            .try_read()
            .map(|g| g.clone())
            .unwrap_or_else(|_| diting_env::locale::default_accept_language());
        let extra = self
            .extra_headers
            .try_read()
            .map(|g| g.clone())
            .unwrap_or_default();
        HttpClient {
            client: tokio::sync::OnceCell::new(),
            direct_client: tokio::sync::OnceCell::new(),
            auto_proxy_client: tokio::sync::OnceCell::new(),
            proxy_url: self.proxy_url.clone(),
            cookie_jar: self.cookie_jar.clone(),
            user_agent: RwLock::new(ua),
            accept_language: RwLock::new(lang),
            lang_pinned: std::sync::atomic::AtomicBool::new(
                self.lang_pinned.load(std::sync::atomic::Ordering::Relaxed),
            ),
            extra_headers: RwLock::new(extra),
            in_flight: self.in_flight.clone(),
            in_flight_list: self.in_flight_list.clone(),
            block_trackers: self.block_trackers,
            allow_private_network: self.allow_private_network,
            rides_stealth: self.rides_stealth,
            tls_fingerprint: self.tls_fingerprint.clone(),
            emulate_chrome: self.emulate_chrome,
            stealth_transport: tokio::sync::OnceCell::new(),
            http_cache: self.http_cache.clone(),
            memory_cache: self.memory_cache.clone(),
            cache_disabled: std::sync::atomic::AtomicBool::new(
                self.cache_disabled
                    .load(std::sync::atomic::Ordering::Relaxed),
            ),
            last_failed_redirects: Arc::new(std::sync::Mutex::new(Vec::new())),
            ignore_cert_errors: std::sync::atomic::AtomicBool::new(
                self.ignore_cert_errors
                    .load(std::sync::atomic::Ordering::Relaxed),
            ),
            offline: std::sync::atomic::AtomicBool::new(
                self.offline.load(std::sync::atomic::Ordering::Relaxed),
            ),
            insecure_client: tokio::sync::OnceCell::new(),
            fresh_pool: true,
        }
    }

    pub fn set_ignore_cert_errors(&self, ignore: bool) {
        self.ignore_cert_errors
            .store(ignore, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn ignore_cert_errors(&self) -> bool {
        self.ignore_cert_errors
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn set_offline(&self, offline: bool) {
        self.offline
            .store(offline, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn is_offline(&self) -> bool {
        self.offline.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub(super) fn check_offline(&self, url: &Url) -> Result<(), NetError> {
        if self.is_offline() && url.scheme() != "file" && url.scheme() != "data" {
            return Err(NetError::Transport {
                kind: crate::NetFailure::InternetDisconnected,
                message: "net::ERR_INTERNET_DISCONNECTED".to_string(),
            });
        }
        Ok(())
    }

    pub(super) fn record_failed_redirects(&self, redirect_hops: Vec<RedirectHop>) {
        if !redirect_hops.is_empty() {
            if let Ok(mut slot) = self.last_failed_redirects.lock() {
                *slot = redirect_hops;
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn build_hop_headers(
        &self,
        current_url: &Url,
        method: &Method,
        has_body: bool,
        content_type: Option<&str>,
        resource_type: ResourceType,
        initiator: Option<&Url>,
        referrer: Option<&str>,
        via_proxy: bool,
        override_headers: Option<&HashMap<String, String>>,
        auth_header: Option<&str>,
        redirect_crossed_origin: bool,
        redirect_crossed_site: bool,
        tainted_origin: bool,
        ever_cross_origin: bool,
    ) -> (HeaderMap, crate::cookies::SendContext, bool) {
        let is_navigation = metadata::is_navigation(resource_type);
        let metadata::FetchMetadata {
            dest: fetch_dest,
            mode: fetch_mode,
            default_accept,
        } = metadata::metadata_for(resource_type);
        let ua = self.user_agent.read().await.clone();
        let (sec_ch_ua, platform) = derive_client_hints(&ua);
        let lang = crate::pipeline::effective_accept_language(
            current_url.as_str(),
            via_proxy,
            &self.lang_pinned,
            &self.accept_language,
        )
        .await;
        let mut headers = HeaderMap::new();
        headers.insert(
            USER_AGENT,
            HeaderValue::from_str(&ua).unwrap_or_else(|_| {
                HeaderValue::from_static(diting_env::chrome_target::UA_DEFAULT)
            }),
        );
        headers.insert(
            diting_wire::header::ACCEPT,
            HeaderValue::from_static(default_accept),
        );
        headers.insert(
            diting_wire::header::ACCEPT_LANGUAGE,
            HeaderValue::from_str(&lang).unwrap_or_else(|_| {
                HeaderValue::from_static(diting_env::locale::FALLBACK_ACCEPT_LANGUAGE)
            }),
        );
        if let Ok(v) = HeaderValue::from_str(&sec_ch_ua) {
            headers.insert(HeaderName::from_static("sec-ch-ua"), v);
        }
        headers.insert(
            HeaderName::from_static("sec-ch-ua-mobile"),
            HeaderValue::from_static("?0"),
        );
        if let Ok(v) = HeaderValue::from_str(&platform) {
            headers.insert(HeaderName::from_static("sec-ch-ua-platform"), v);
        }
        headers.insert(
            HeaderName::from_static("sec-fetch-dest"),
            HeaderValue::from_static(fetch_dest),
        );
        headers.insert(
            HeaderName::from_static("sec-fetch-mode"),
            HeaderValue::from_static(fetch_mode),
        );
        let sfs = crate::site::sec_fetch_site_with_chain_flags(
            initiator,
            current_url,
            redirect_crossed_site,
            redirect_crossed_origin || ever_cross_origin,
        );
        headers.insert(
            HeaderName::from_static("sec-fetch-site"),
            HeaderValue::from_str(sfs).unwrap(),
        );
        if is_navigation {
            headers.insert(
                HeaderName::from_static("sec-fetch-user"),
                HeaderValue::from_static("?1"),
            );
            headers.insert(
                HeaderName::from_static("upgrade-insecure-requests"),
                HeaderValue::from_static("1"),
            );
        }
        if let Some(src) = referrer {
            if let Ok(source) = Url::parse(src) {
                let ref_value = Self::navigation_referrer(&source, current_url);
                if !ref_value.is_empty() {
                    if let Ok(v) = HeaderValue::from_str(&ref_value) {
                        headers.insert(diting_wire::header::REFERER, v);
                    }
                }
                if *method != Method::GET
                    && *method != Method::HEAD
                    && !headers.contains_key(diting_wire::header::ORIGIN)
                {
                    let origin_value = if tainted_origin {
                        "null".to_string()
                    } else {
                        source.origin().ascii_serialization()
                    };
                    if let Ok(v) = HeaderValue::from_str(&origin_value) {
                        headers.insert(diting_wire::header::ORIGIN, v);
                    }
                }
            }
        }
        let cross_site = redirect_crossed_site
            || initiator
                .map(|i| !crate::site::is_same_site(i, current_url))
                .unwrap_or(false);
        let cookie_ctx = if is_navigation {
            crate::cookies::SendContext::navigation(
                cross_site,
                *method == Method::GET || *method == Method::HEAD,
            )
        } else {
            crate::cookies::SendContext::subresource(cross_site)
        };
        let cors_hop = metadata::cross_origin_cors_hop(
            resource_type,
            initiator,
            current_url,
            tainted_origin,
            ever_cross_origin,
        );
        if let Some((origin, _)) = &cors_hop {
            if let Ok(v) = HeaderValue::from_str(origin) {
                headers.insert(diting_wire::header::ORIGIN, v);
            }
        }
        let omit_cookies = cors_hop.as_ref().is_some_and(|(_, omit)| *omit);
        let cookie_header = if omit_cookies {
            String::new()
        } else {
            self.cookie_jar
                .get_cookie_header_for(current_url, &cookie_ctx)
        };
        tracing::debug!(
            "Cookie header for {}: {} cookies ({} bytes)",
            current_url.host_str().unwrap_or("?"),
            cookie_header.split("; ").filter(|s| !s.is_empty()).count(),
            cookie_header.len(),
        );
        if let Some(val) = crate::cookies::cookie_header_value(&cookie_header) {
            headers.insert(diting_wire::header::COOKIE, val);
        }
        for (k, v) in self.extra_headers.read().await.iter() {
            let Some(wire_k) = metadata::extra_header_wire_name(k, is_navigation) else {
                continue;
            };
            if redirect_crossed_origin && crate::pipeline::is_cross_origin_sensitive_header(wire_k)
            {
                continue;
            }
            if omit_cookies && wire_k.eq_ignore_ascii_case("cookie") {
                continue;
            }
            if let (Ok(name), Ok(val)) = (
                HeaderName::from_bytes(wire_k.as_bytes()),
                HeaderValue::from_str(v),
            ) {
                headers.insert(name, val);
            }
        }
        if let Some(ov) = override_headers {
            insert_header_map_overrides(&mut headers, ov);
        }
        if has_body && *method == Method::POST {
            let ct = content_type
                .and_then(|s| HeaderValue::from_str(s).ok())
                .unwrap_or_else(|| HeaderValue::from_static("application/x-www-form-urlencoded"));
            headers.insert(diting_wire::header::CONTENT_TYPE, ct);
        }
        if let Some(auth) = auth_header {
            if let Ok(val) = HeaderValue::from_str(auth) {
                headers.insert(diting_wire::header::AUTHORIZATION, val);
            }
        }
        (headers, cookie_ctx, omit_cookies)
    }

    pub(super) fn base_builder(&self) -> diting_wire::ClientBuilder {
        if self.emulate_chrome {
            crate::chrome_client_builder()
        } else {
            client_builder_no_env_proxy()
        }
    }

    /// Read-only accessor for the proxy URL the client was configured with
    /// (if any). Exposed so callers outside the net module — notably
    /// `op_fetch_url` in `diting-js` (#139) — can route their own
    /// requests through the same upstream proxy.
    pub fn proxy_url(&self) -> Option<&str> {
        self.proxy_url.as_deref()
    }

    /// The plain client this request should use (context-scoped, tied to
    /// this browser context). Cloning a `Client` is cheap — it shares
    /// the underlying connection pool — so callers that need an owned handle
    /// (e.g. `op_fetch_url`, which builds a request and follows redirects
    /// itself) can take one without copying the pool.
    pub async fn request_client(&self, url: &str) -> Client {
        match url::Url::parse(url) {
            Ok(u) => self.get_client_for(&u).await.0.clone(),
            Err(_) => self.get_direct_client().await.clone(),
        }
    }

    /// Return the direct (non-proxy, `SsrfGuardResolver`-protected) client.
    pub async fn direct_request_client(&self) -> Client {
        self.get_direct_client().await.clone()
    }

    /// Per-hop SSRF-vetted request client: explicit operator proxies pass
    /// through as configured, while auto-proxy hops run `pre_vet_auto_proxy_host`
    /// and downgrade to the direct `SsrfGuardResolver` client on `DeferredDns`
    /// (or error on `Blocked`) so redirect hops cannot escape SSRF protection.
    pub async fn request_client_vetted(&self, url: &str) -> Result<Client, NetError> {
        let Ok(u) = url::Url::parse(url) else {
            return Ok(self.get_direct_client().await.clone());
        };
        if self.proxy_url.is_some() {
            if let ssrf::AutoProxyVet::Blocked(msg) =
                ssrf::pre_vet_auto_proxy_host(&u, self.allow_private_network).await
            {
                return Err(NetError::Network(msg));
            }
            return Ok(self.get_client_for(&u).await.0.clone());
        }
        let (client, via_proxy) = self.get_client_for(&u).await;
        if !via_proxy {
            return Ok(client.clone());
        }
        match ssrf::pre_vet_auto_proxy_host(&u, self.allow_private_network).await {
            ssrf::AutoProxyVet::Allowed => Ok(client.clone()),
            ssrf::AutoProxyVet::Blocked(msg) => Err(NetError::Network(msg)),
            ssrf::AutoProxyVet::DeferredDns => Ok(self.get_direct_client().await.clone()),
        }
    }

    /// Currently-flying script-initiated fetch()/XHR hops (per-redirect-hop,
    /// like the counter). Readers compute `age_ms` from `dispatched_at_ms`.
    pub fn scripted_in_flight(&self) -> Vec<InFlightScripted> {
        self.in_flight_list
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub async fn fetch(&self, url: &Url) -> Result<Response, NetError> {
        self.fetch_with_method(Method::GET, url, None).await
    }

    /// Compute the default `strict-origin-when-cross-origin` referrer for a
    /// document-initiated request (upstream edb1785). Same-origin sends the
    /// full source URL minus fragment/credentials; cross-origin sends only
    /// the origin; downgrades (https -> http) and non-HTTP(S) schemes send
    /// nothing. Referrer-Policy overrides are not yet plumbed through.
    pub fn navigation_referrer(source: &Url, target: &Url) -> String {
        if !matches!(source.scheme(), "http" | "https")
            || !matches!(target.scheme(), "http" | "https")
            || (source.scheme() == "https" && target.scheme() == "http")
        {
            return String::new();
        }

        if source.origin() == target.origin() {
            let mut sanitized = source.clone();
            sanitized.set_fragment(None);
            let _ = sanitized.set_username("");
            let _ = sanitized.set_password(None);
            return sanitized.to_string();
        }

        let mut origin = source.origin().ascii_serialization();
        origin.push('/');
        origin
    }

    /// Page-subresource fetch (render-time img/media prefetch): a plain GET
    /// that carries the initiating document's Referer. `referrer` is the raw
    /// document URL; the policy trim happens per hop in the traced path.
    pub async fn fetch_subresource(
        &self,
        url: &Url,
        referrer: Option<&str>,
    ) -> Result<Response, NetError> {
        self.fetch_with_method_traced(
            Method::GET,
            url,
            None,
            None,
            ResourceType::Image,
            referrer,
            None,
        )
        .await
    }

    /// Passive-observer variants (upstream issue #408): fire the registry's
    /// on_request callbacks with the fully-built request just before each hop
    /// is sent, and on_response with the completed response. `None` behaves
    /// exactly like the untraced entry points. `referrer` is the initiating
    /// document URL for page-driven loads; top-level tool fetches pass None.
    pub async fn fetch_with_callbacks(
        &self,
        url: &Url,
        callbacks: Option<&CallbackRegistry>,
        resource_type: ResourceType,
        referrer: Option<&str>,
    ) -> Result<Response, NetError> {
        self.fetch_with_method_traced(
            Method::GET,
            url,
            None,
            callbacks,
            resource_type,
            referrer,
            None,
        )
        .await
    }

    /// Like [`fetch_with_callbacks`], with optional request header overrides
    /// (e.g. `Accept` for JSON/CSS/Text ES module requests).
    pub async fn fetch_with_headers(
        &self,
        url: &Url,
        override_headers: Option<&HashMap<String, String>>,
        callbacks: Option<&CallbackRegistry>,
        resource_type: ResourceType,
        referrer: Option<&str>,
    ) -> Result<Response, NetError> {
        self.check_offline(url)?;
        if self.rides_stealth && url.scheme() != "file" {
            return self
                .fetch_via_stealth(
                    Method::GET,
                    url,
                    None,
                    None,
                    override_headers,
                    callbacks,
                    resource_type,
                    referrer,
                    None,
                )
                .await;
        }
        self.fetch_with_method_traced_inner(
            Method::GET,
            url,
            None,
            None,
            override_headers,
            callbacks,
            resource_type,
            referrer,
            None,
        )
        .await
    }

    /// Like [`fetch_with_callbacks`], attaching a pre-minted `request_id` to
    /// any CDP `Fetch.requestPaused` event so the caller can pair the pause
    /// with its recorded network row.
    pub async fn fetch_with_callbacks_and_request_id(
        &self,
        url: &Url,
        callbacks: Option<&CallbackRegistry>,
        resource_type: ResourceType,
        referrer: Option<&str>,
        intercept_request_id: Option<&str>,
    ) -> Result<Response, NetError> {
        self.fetch_with_method_traced(
            Method::GET,
            url,
            None,
            callbacks,
            resource_type,
            referrer,
            intercept_request_id,
        )
        .await
    }

    /// See `fetch_with_callbacks`.
    pub async fn post_form_with_callbacks(
        &self,
        url: &Url,
        body: &str,
        callbacks: Option<&CallbackRegistry>,
        resource_type: ResourceType,
        referrer: Option<&str>,
    ) -> Result<Response, NetError> {
        self.post_body_with_content_type_and_callbacks(
            url,
            body.as_bytes().to_vec(),
            "application/x-www-form-urlencoded",
            callbacks,
            resource_type,
            referrer,
        )
        .await
    }

    /// POST raw bytes with an explicit `Content-Type` (e.g. `multipart/form-data`).
    pub async fn post_body_with_content_type_and_callbacks(
        &self,
        url: &Url,
        body: Vec<u8>,
        content_type: &str,
        callbacks: Option<&CallbackRegistry>,
        resource_type: ResourceType,
        referrer: Option<&str>,
    ) -> Result<Response, NetError> {
        if self.rides_stealth && url.scheme() != "file" {
            return self
                .fetch_via_stealth(
                    Method::POST,
                    url,
                    Some(&body),
                    Some(content_type),
                    None,
                    callbacks,
                    resource_type,
                    referrer,
                    None,
                )
                .await;
        }
        self.fetch_with_method_traced_inner(
            Method::POST,
            url,
            Some(&body),
            Some(content_type),
            None,
            callbacks,
            resource_type,
            referrer,
            None,
        )
        .await
    }

    pub async fn fetch_with_method(
        &self,
        initial_method: Method,
        url: &Url,
        initial_body: Option<Vec<u8>>,
    ) -> Result<Response, NetError> {
        self.fetch_with_method_traced(
            initial_method,
            url,
            initial_body,
            None,
            ResourceType::Document,
            None,
            None,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn fetch_with_method_traced(
        &self,
        initial_method: Method,
        url: &Url,
        initial_body: Option<Vec<u8>>,
        callbacks: Option<&CallbackRegistry>,
        resource_type: ResourceType,
        referrer: Option<&str>,
        intercept_request_id: Option<&str>,
    ) -> Result<Response, NetError> {
        self.check_offline(url)?;
        if self.rides_stealth && url.scheme() != "file" {
            return self
                .fetch_via_stealth(
                    initial_method,
                    url,
                    initial_body.as_deref(),
                    None,
                    None,
                    callbacks,
                    resource_type,
                    referrer,
                    intercept_request_id,
                )
                .await;
        }
        self.fetch_with_method_traced_inner(
            initial_method,
            url,
            initial_body.as_deref(),
            None,
            None,
            callbacks,
            resource_type,
            referrer,
            intercept_request_id,
        )
        .await
    }

    /// See `fetch_with_method_traced_inner` and `stealth.rs`.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn fetch_with_method_traced_inner(
        &self,
        initial_method: Method,
        url: &Url,
        initial_body: Option<&[u8]>,
        content_type: Option<&str>,
        override_headers: Option<&HashMap<String, String>>,
        callbacks: Option<&CallbackRegistry>,
        resource_type: ResourceType,
        referrer: Option<&str>,
        intercept_request_id: Option<&str>,
    ) -> Result<Response, NetError> {
        validate_url(url, self.allow_private_network)?;

        if url.scheme() == "file" {
            return fetch_file_url(url).await;
        }

        let mut method = initial_method;
        let mut body = initial_body;
        let has_url_userinfo = !url.username().is_empty() || url.password().is_some();
        let is_plain_get = method == Method::GET && body.is_none() && !has_url_userinfo;
        let can_use_cache = is_plain_get && callbacks.and_then(|c| c.intercept_tx()).is_none();
        if let Some(resp) =
            crate::pipeline::maybe_block_tracker(self.block_trackers, url, resource_type)
        {
            return Ok(resp);
        }

        let mut current_url = url.clone();
        let mut redirects = Vec::new();
        // #231 twin of `redirects`: hop targets WITH status — the network
        // face shape, so a scripted walk served by this client can adopt
        // the whole trail without re-deriving it.
        let mut redirect_hops: Vec<RedirectHop> = Vec::new();
        if let Ok(mut slot) = self.last_failed_redirects.lock() {
            slot.clear();
        }
        let max_redirects = 20;

        // Fetch-Metadata + SameSite context, fixed for the whole redirect
        // chain: the initiator is the referring document (None = address-bar
        // / tool navigation); the header triple comes from the resource
        // class (metadata.rs, #203).
        let initiator = referrer.and_then(|s| url::Url::parse(s).ok());
        let is_navigation = metadata::is_navigation(resource_type);

        // Connect-phase retry flag (see the Err arm in the loop): tunnels
        // flap for whole seconds; one re-request after a 1s pause converts a
        // "proxy unreachable" blip into a pass instead of a 502.
        let mut connect_retried = false;
        // A `Fetch.continueRequest` body override, owned because the wire
        // body itself is a borrow of the caller's buffer.
        let mut body_override: Option<Vec<u8>> = None;
        let mut redirect_pinned_proxy = false;
        let mut redirect_crossed_origin = false;
        let mut ever_cross_origin = false;
        let mut tainted_origin = false;
        for _redirect_count in 0..max_redirects {
            // Route picked up front: the via-proxy flag also drives the
            // route-following Accept-Language below.
            let is_idempotent = matches!(method, Method::GET | Method::HEAD);
            let subresource_initiator = (!is_navigation).then_some(referrer).flatten();
            let (mut hop_plan, mut route_client, mut backup_client, mut via_proxy) = self
                .plan_and_clients_for(
                    &current_url,
                    subresource_initiator,
                    redirect_pinned_proxy,
                    is_idempotent,
                )
                .await;
            // Pre-vet ALL proxied hops (both auto-proxy and explicit `use_proxy`)
            // unless `allow_private_network` is set so DNS-rebinding hosts resolving
            // to internal/metadata IPs cannot bypass `SsrfGuardResolver` via a proxy.
            if self.proxy_url.is_some() {
                if let ssrf::AutoProxyVet::Blocked(msg) =
                    ssrf::pre_vet_auto_proxy_host(&current_url, self.allow_private_network).await
                {
                    return Err(NetError::Network(msg));
                }
            } else if via_proxy || backup_client.is_some() {
                let vet =
                    ssrf::pre_vet_auto_proxy_host(&current_url, self.allow_private_network).await;
                hop_plan = ssrf::apply_auto_proxy_vet_to_plan(hop_plan, vet)?;
                match hop_plan {
                    crate::hedge::HopPlan::Single { via_proxy: false } => {
                        route_client = self.get_direct_client().await;
                        backup_client = None;
                        via_proxy = false;
                    }
                    crate::hedge::HopPlan::FailoverOnly {
                        primary_via_proxy: false,
                    } if via_proxy => {
                        let prev_proxy = route_client;
                        route_client = self.get_direct_client().await;
                        backup_client = Some(prev_proxy);
                        via_proxy = false;
                    }
                    _ => {}
                }
            }
            let redirect_crossed_site = redirects
                .iter()
                .any(|u| !crate::site::is_same_site(u, &current_url));
            if initiator
                .as_ref()
                .is_some_and(|i| i.origin() != current_url.origin())
            {
                ever_cross_origin = true;
            }
            let (mut headers, cookie_ctx, omit_cookies) = self
                .build_hop_headers(
                    &current_url,
                    &method,
                    body.is_some(),
                    content_type,
                    resource_type,
                    initiator.as_ref(),
                    referrer,
                    via_proxy,
                    (_redirect_count == 0).then_some(override_headers).flatten(),
                    None,
                    redirect_crossed_origin,
                    redirect_crossed_site,
                    tainted_origin,
                    ever_cross_origin,
                )
                .await;

            let mut revalidate_state: Option<(Response, HashMap<String, String>)> = None;
            if can_use_cache && _redirect_count == 0 {
                let lookup_hdrs = crate::pipeline::snapshot_wire_headers(&headers);
                match self.cache_lookup(url.as_str(), Some(&lookup_hdrs), resource_type) {
                    cache::CacheLookup::Fresh(cached) => return Ok(cached),
                    cache::CacheLookup::Revalidate { cached, validators } => {
                        for (v_name, v_val) in validators {
                            let h_name = HeaderName::from_static(v_name);
                            if !headers.contains_key(&h_name) {
                                if let Ok(hv) = HeaderValue::from_str(&v_val) {
                                    headers.insert(h_name, hv);
                                }
                            }
                        }
                        revalidate_state = Some((cached, lookup_hdrs));
                    }
                    cache::CacheLookup::Miss => {}
                }
            }

            // #97: snapshot the fully-built outbound header set (it is
            // moved into the request below) — lowercased like
            // `Response.headers`. Computed unconditionally: the response
            // carries it to the network-event faces even when no passive
            // on_request observer listens.
            let mut wire_headers = crate::pipeline::snapshot_wire_headers(&headers);
            // Passive on_request observers (upstream #408): fire with the
            // same snapshot just before the request goes out. Skipped
            // entirely when nobody listens.
            let fire_request = match callbacks {
                Some(cbs) if cbs.has_request_callbacks().await => Some(cbs),
                _ => None,
            };

            // Fetch-domain interception (CDP `Fetch.enable`): an armed
            // page pauses this hop until the client answers
            // continue/fulfill/fail. Non-Document classes only — document
            // navigations pause in `Page::fetch_document`, and JS
            // fetch()/XHR pause in the ops layer; both own their own
            // resolution handling. Checked per hop so redirect hops pause
            // the way Chrome's do. The stealth arm (`fetch_via_stealth`)
            // is not hooked: its transport builds headers internally, so a
            // pause there could not report the wire set honestly.
            if resource_type != ResourceType::Document {
                if let Some(cbs) = callbacks {
                    if let Some(resolution) = cbs
                        .pause_for_intercept(
                            &current_url,
                            method.as_str(),
                            wire_headers.clone(),
                            body.map(|b| b.to_vec()),
                            resource_type,
                            intercept_request_id.unwrap_or_default().to_string(),
                        )
                        .await
                    {
                        match resolution {
                            InterceptResolution::Fulfill {
                                status,
                                headers: h,
                                body: b,
                            } => {
                                return Ok(Response {
                                    url: current_url,
                                    status,
                                    headers: h,
                                    body: b,
                                    redirected_from: redirects,
                                    redirect_hops,
                                    request_headers: wire_headers,
                                    from_cache: false,
                                    via_proxy: false,
                                });
                            }
                            InterceptResolution::Fail { reason } => {
                                return Err(NetError::Network(format!(
                                    "request blocked by client, reason: {reason}"
                                )));
                            }
                            InterceptResolution::Continue {
                                url: new_url,
                                method: new_method,
                                headers: new_headers,
                                body: new_body,
                            } => {
                                if let Some(h) = new_headers {
                                    headers = HeaderMap::new();
                                    insert_header_map_overrides(&mut headers, &h);
                                    wire_headers = crate::pipeline::snapshot_wire_headers(&headers);
                                }
                                if let Some(m) = new_method {
                                    method = m.parse().unwrap_or(Method::GET);
                                }
                                if let Some(b) = new_body {
                                    body_override = Some(b);
                                }
                                if let Some(u) = new_url {
                                    current_url = doc_intercept::parse_intercept_url(
                                        &u,
                                        self.allow_private_network,
                                    )?;
                                    continue;
                                }
                            }
                            InterceptResolution::Auth { .. } => {}
                        }
                    }
                }
            }

            let send_body = body_override.as_deref().or(body);
            let backup_headers = backup_client.map(|_| headers.clone());
            let mut req_builder = route_client
                .request(method.clone(), current_url.as_str())
                .headers(headers);

            if let Some(b) = send_body {
                req_builder = req_builder.body(b.to_vec());
            }

            if let Some(cbs) = fire_request {
                let info = RequestInfo {
                    url: current_url.clone(),
                    method: method.as_str().to_string(),
                    headers: wire_headers.clone(),
                    resource_type,
                };
                cbs.fire_request(&info).await;
            }

            self.in_flight
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            // #309: the counter decrements on Drop, so a cancelled
            // navigation (this future dropped mid-send by a newer goto)
            // can no longer strand it at +1 for the session's life.
            let _in_flight = InFlightDecrement(Some(self.in_flight.clone()));
            let send_res = self
                .send_hedged_plain(
                    hop_plan,
                    via_proxy,
                    req_builder,
                    backup_client,
                    backup_headers,
                    &method,
                    &current_url,
                )
                .await;
            let (resp, actual_via_proxy) = match send_res {
                Ok((resp, actual_via_proxy)) => {
                    crate::progress::mark_response_started();
                    (resp, actual_via_proxy)
                }
                Err(e) => {
                    drop(_in_flight);
                    if crate::pipeline::should_retry_connect(
                        &e,
                        connect_retried,
                        backup_client.is_some(),
                        &method,
                    ) {
                        connect_retried = true;
                        tracing::info!(
                            url = %current_url,
                            "connect-phase failure ({}), one retry after 1s",
                            e
                        );
                        tokio::time::sleep(std::time::Duration::from_millis(1_000)).await;
                        continue;
                    }
                    let kind = crate::classify_transport(&e);
                    self.record_failed_redirects(redirect_hops);
                    return Err(crate::pipeline::transport_error(
                        &e,
                        kind,
                        &current_url,
                        self.proxy_url.as_deref(),
                        false,
                    ));
                }
            };
            drop(_in_flight);

            let status = resp.status();

            crate::pipeline::absorb_set_cookies(
                &self.cookie_jar,
                resp.headers(),
                &current_url,
                &cookie_ctx,
                !omit_cookies,
            );

            let response_headers = crate::collect_response_headers(resp.headers());

            if status.as_u16() == 304 {
                if let Some((cached, req_hdrs)) = revalidate_state.take() {
                    let response = self.cache_fulfill_not_modified(
                        url.as_str(),
                        Some(&req_hdrs),
                        cached,
                        &response_headers,
                        wire_headers,
                        resource_type,
                    );
                    if let Some(cbs) = callbacks {
                        fire_response_callbacks(cbs, &method, resource_type, &response).await;
                    }
                    return Ok(response);
                }
            }

            if let Some(redirect) = crate::pipeline::resolve_redirect(
                status,
                resp.headers(),
                &current_url,
                self.allow_private_network,
                &mut redirects,
                &mut redirect_hops,
            )? {
                record_redirect_hop_request(&mut redirect_hops, &method, &wire_headers, send_body);
                redirect_pinned_proxy |= actual_via_proxy;
                if current_url.origin() != redirect.next_url.origin() {
                    redirect_crossed_origin = true;
                }
                if current_url.origin() != redirect.next_url.origin()
                    && initiator
                        .as_ref()
                        .is_some_and(|i| i.origin() != current_url.origin())
                {
                    tainted_origin = true;
                }
                current_url = redirect.next_url;
                if redirect.downgrade_to_get {
                    method = Method::GET;
                    body = None;
                    body_override = None;
                }
                continue;
            }

            let body_bytes = crate::pipeline::read_response_body_capped(
                resp,
                crate::pipeline::response_body_byte_limit(),
            )
            .await
            .map_err(|err| map_body_read_error(err, &current_url, status, &response_headers))?;

            let response = Response {
                url: current_url,
                status: status.as_u16(),
                headers: response_headers,
                body: body_bytes,
                redirected_from: redirects,
                redirect_hops,
                request_headers: wire_headers,
                from_cache: false,
                via_proxy: actual_via_proxy,
            };
            let final_has_userinfo =
                !response.url.username().is_empty() || response.url.password().is_some();
            if can_use_cache
                && method == Method::GET
                && body.is_none()
                && body_override.is_none()
                && response.redirected_from.is_empty()
                && response.url == *url
                && !final_has_userinfo
            {
                self.cache_store(
                    url.as_str(),
                    Some(&response.request_headers),
                    &response,
                    resource_type,
                );
            }

            // Passive on_response observers: fired with the completed final
            // response (post-redirect, body read).
            if let Some(cbs) = callbacks {
                fire_response_callbacks(cbs, &method, resource_type, &response).await;
            }

            return Ok(response);
        }

        Err(NetError::TooManyRedirects(current_url.to_string()))
    }
}

pub(super) fn insert_header_map_overrides(headers: &mut HeaderMap, ov: &HashMap<String, String>) {
    for (k, v) in ov {
        if let (Ok(name), Ok(val)) = (
            HeaderName::from_bytes(k.as_bytes()),
            HeaderValue::from_str(v),
        ) {
            headers.insert(name, val);
        }
    }
}

pub(super) fn record_redirect_hop_request(
    redirect_hops: &mut [RedirectHop],
    method: &Method,
    wire_headers: &HashMap<String, String>,
    send_body: Option<&[u8]>,
) {
    if let Some(hop) = redirect_hops.last_mut() {
        hop.request_method = Some(method.as_str().to_string());
        hop.request_headers = Some(wire_headers.clone());
        hop.request_post_data = send_body
            .filter(|b| !b.is_empty())
            .map(|b| String::from_utf8_lossy(b).into_owned());
    }
}

pub(super) fn map_body_read_error(
    err: crate::pipeline::BodyReadError,
    current_url: &Url,
    status: diting_wire::StatusCode,
    response_headers: &HashMap<String, String>,
) -> NetError {
    match err {
        crate::pipeline::BodyReadError::TooLarge { limit } => NetError::Network(format!(
            "Response body exceeded maximum allowed size ({limit} bytes)"
        )),
        crate::pipeline::BodyReadError::ExcessiveContentEncoding { layers, max } => {
            NetError::Network(format!(
                "Response Content-Encoding exceeded maximum allowed layers ({layers} > {max})"
            ))
        }
        crate::pipeline::BodyReadError::Transport(e) => {
            tracing::warn!(
                "body read failed for {}: {} (status={}, ctype={:?})",
                current_url,
                e,
                status,
                response_headers.get("content-type")
            );
            NetError::Transport {
                kind: crate::classify_transport(&e),
                message: format!("Failed to read body: {e}"),
            }
        }
    }
}

pub(super) async fn fire_response_callbacks(
    callbacks: &CallbackRegistry,
    method: &Method,
    resource_type: ResourceType,
    response: &Response,
) {
    if callbacks.has_response_callbacks().await {
        let info = RequestInfo {
            url: response.url.clone(),
            method: method.as_str().to_string(),
            headers: response.headers.clone(),
            resource_type,
        };
        callbacks.fire_response(&info, response).await;
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod memory_cache_tests {
    use super::*;

    #[test]
    fn standalone_client_aliases_memory_cache_and_shared_cache_separates_it() {
        let mut client = HttpClient::new();
        assert!(
            Arc::ptr_eq(&client.http_cache, &client.memory_cache),
            "standalone HttpClient should alias memory_cache to http_cache to avoid duplicate 8 MiB storage"
        );
        let shared = Arc::new(HttpCache::new());
        client.set_shared_http_cache(Arc::clone(&shared));
        assert!(Arc::ptr_eq(&client.http_cache, &shared));
        assert!(
            !Arc::ptr_eq(&client.http_cache, &client.memory_cache),
            "set_shared_http_cache must leave a dedicated page-local memory_cache"
        );
    }
}
