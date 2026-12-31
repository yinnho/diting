use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use diting_wire::header::{HeaderMap, HeaderName, HeaderValue};
use diting_wire::redirect::Policy;
use diting_wire::{Client, Method};
use tokio::sync::RwLock;
use url::Url;

use crate::cookies::CookieJar;

mod cache;
pub mod cache_fetch;
pub mod cache_policy;
pub(crate) mod dns_udp;
mod doc_intercept;
pub(crate) mod metadata;
mod observer;
pub mod policy;
pub mod pool;
pub(crate) mod routing;
mod scripted_meta;
pub mod ssrf;
mod stealth;
mod stream;
pub mod transport;

pub use cache::HttpCache;
pub use cache_fetch::{
    FetchCacheEntry, FetchCacheLookup, FetchCacheStore, FetchResponseMeta,
    IDLE_FETCH_CACHE_ENTRY_BYTES, IDLE_FETCH_CACHE_TOTAL_BYTES, apply_request_cache_headers,
    effective_cache_mode,
};
pub use doc_intercept::map_intercept_fail;
pub use metadata::ResourceType;
pub use observer::{
    CallbackRegistry, INTERCEPT_RESOLUTION_TIMEOUT_MS, InterceptResolution, InterceptedRequest,
    RedirectHop, RequestCallback, RequestInfo, ResponseCallback,
};
pub use scripted_meta::NetError;
pub use transport::{StreamFetchResponse, WireProfile};

use policy::custom_cert_store_requested;
#[cfg(test)]
pub(crate) use policy::fetch_file_url;
pub(crate) use policy::fetch_file_url_with_jail;
pub use policy::{
    ScopedCidr, allow_file_access, env_allows_private_network, parse_scoped_cidrs,
    set_allow_file_access, set_allow_network, set_allow_private_network, validate_url,
};

pub use crate::chrome_headers::derive_client_hints;
pub use ssrf::{
    SsrfBlockedError, SsrfGuardResolver, forbidden_after_dns, is_forbidden_base, is_forbidden_ip,
    is_private_host_str, is_ssrf_error, isolated_lookup_host, udp_dns_fallback_active,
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
    let (cert_file, cert_dir) = diting_env::env_knobs::ssl_cert_overrides();
    if !custom_cert_store_requested(cert_file.as_deref(), cert_dir.as_deref()) {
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
        .http1_options(
            diting_wire::http1::Http1Options::builder()
                .allow_obsolete_multiline_headers_in_responses(true)
                .ignore_invalid_headers_in_responses(true)
                .build(),
        )
        .read_timeout(Duration::from_secs(30))
        .connect_timeout(Duration::from_secs(10))
        .pool_idle_timeout(Duration::from_secs(20))
        .pool_max_idle_per_host(16)
        .pool_max_size(128)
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
    proxy_bypass_list: Option<String>,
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
    /// Live atomic twin of `allow_private_network`, shared with unpooled SSRF
    /// resolvers and the [`crate::StealthHttpClient`] compatibility facade so
    /// post-construction flips take effect without rebuilding clients.
    pub(crate) allow_private_network_atomic: Arc<std::sync::atomic::AtomicBool>,
    /// On a stealth page every request this client makes rides the emulated
    /// TLS/H2 wire profile (same TLS fingerprint the navigation presented).
    pub rides_stealth: bool,
    /// The context's requested TLS fingerprint (`tls_fingerprint` param),
    /// resolved into [`WireProfile::Emulated`] on demand.
    pub tls_fingerprint: Option<String>,
    /// Explicit platform override for [`WireProfile::Emulated`] (e.g. Android
    /// TLS fingerprint alongside a mobile User-Agent).
    pub(crate) os_override: Option<diting_profiles::Platform>,
    /// Explicit browser TLS profile override for [`WireProfile::Emulated`].
    pub(crate) emulation_override: Option<diting_profiles::Profile>,
    /// Build non-stealth clients on [`crate::chrome_client_builder`] (Chrome
    /// handshake + default headers) instead of stock BoringSSL.
    pub emulate_chrome: bool,
    /// Per-host connect-failure circuit breaker shared across all hops of this
    /// client (plain and emulated alike).
    pub host_gate: Arc<std::sync::Mutex<crate::host_gate::HostGate>>,
    /// Private unpooled clients populated lazily only when `fresh_pool` is true.
    pub(super) fresh_direct_client: tokio::sync::OnceCell<Arc<Client>>,
    pub(super) fresh_proxied_client: tokio::sync::OnceCell<Arc<Client>>,
    pub(super) fresh_auto_proxy_client: tokio::sync::OnceCell<Arc<Client>>,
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
    /// Per-client `file://` jail root directory (canonicalized). When `Some`,
    /// `file://` reads inside this directory succeed without flipping the
    /// process-global `FILE_ACCESS_FLAG`, while escapes are rejected.
    file_jail_root: Arc<std::sync::RwLock<Option<std::path::PathBuf>>>,
    /// Sandbox block log (offline egress denials & `file://` jail escapes).
    sandbox_violations: Arc<std::sync::Mutex<Vec<String>>>,
    insecure_client: tokio::sync::OnceCell<Arc<Client>>,
    insecure_direct_client: tokio::sync::OnceCell<Arc<Client>>,
    /// When true (set by CDP `setDownloadBehavior(behavior: "deny")`), document
    /// responses carrying `Content-Disposition: attachment` drop the wire stream
    /// at header stage instead of buffering the body in RAM.
    pub(crate) deny_attachment_body: Arc<std::sync::atomic::AtomicBool>,
    /// When true (explicit `use_proxy: false`), disable automatic proxy
    /// routing and `diting_net::hedge` proxy failover for this client.
    disable_auto_proxy: std::sync::atomic::AtomicBool,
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
            proxy_bypass_list: None,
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
            allow_private_network_atomic: Arc::new(std::sync::atomic::AtomicBool::new(
                allow_private_network,
            )),
            rides_stealth: false,
            tls_fingerprint: None,
            os_override: None,
            emulation_override: None,
            emulate_chrome: false,
            host_gate: Arc::new(std::sync::Mutex::new(crate::host_gate::HostGate::new())),
            fresh_direct_client: tokio::sync::OnceCell::new(),
            fresh_proxied_client: tokio::sync::OnceCell::new(),
            fresh_auto_proxy_client: tokio::sync::OnceCell::new(),
            http_cache,
            memory_cache,
            cache_disabled: std::sync::atomic::AtomicBool::new(false),
            last_failed_redirects: Arc::new(std::sync::Mutex::new(Vec::new())),
            ignore_cert_errors: std::sync::atomic::AtomicBool::new(false),
            offline: std::sync::atomic::AtomicBool::new(false),
            file_jail_root: Arc::new(std::sync::RwLock::new(None)),
            sandbox_violations: Arc::new(std::sync::Mutex::new(Vec::new())),
            insecure_client: tokio::sync::OnceCell::new(),
            insecure_direct_client: tokio::sync::OnceCell::new(),
            deny_attachment_body: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            disable_auto_proxy: std::sync::atomic::AtomicBool::new(false),
            fresh_pool: false,
        }
    }

    /// Construct a stealth (emulated TLS/H2) [`HttpClient`] using the default
    /// Chrome target profile and `DITING_BLOCK_TRACKERS` policy.
    pub fn new_stealth(cookie_jar: Arc<CookieJar>, proxy_url: Option<&str>) -> Self {
        Self::with_stealth_profile(
            cookie_jar,
            proxy_url,
            None,
            crate::parse_tls_fingerprint(crate::DEFAULT_TLS_FINGERPRINT)
                .unwrap_or_else(diting_env::chrome_target::target_tls_profile),
            true,
        )
    }

    /// Construct a stealth [`HttpClient`] with explicit OS platform, TLS
    /// profile, and shared-pool posture (`use_shared_pool = false` keeps
    /// connections unpooled for auxiliary `current_thread` runtimes).
    pub fn with_stealth_profile(
        cookie_jar: Arc<CookieJar>,
        proxy_url: Option<&str>,
        os_override: Option<diting_profiles::Platform>,
        emulation: diting_profiles::Profile,
        use_shared_pool: bool,
    ) -> Self {
        let mut client = Self::with_full_options(cookie_jar, proxy_url, false);
        client.rides_stealth = true;
        client.os_override = os_override;
        client.emulation_override = Some(emulation);
        client.block_trackers = crate::blocklist::block_trackers_from_env();
        client.fresh_pool = !use_shared_pool;
        client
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
            proxy_bypass_list: self.proxy_bypass_list.clone(),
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
            allow_private_network: self.effective_allow_private_network(),
            allow_private_network_atomic: Arc::new(std::sync::atomic::AtomicBool::new(
                self.effective_allow_private_network(),
            )),
            rides_stealth: self.rides_stealth,
            tls_fingerprint: self.tls_fingerprint.clone(),
            os_override: self.os_override,
            emulation_override: self.emulation_override,
            emulate_chrome: self.emulate_chrome,
            host_gate: self.host_gate.clone(),
            fresh_direct_client: tokio::sync::OnceCell::new(),
            fresh_proxied_client: tokio::sync::OnceCell::new(),
            fresh_auto_proxy_client: tokio::sync::OnceCell::new(),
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
            file_jail_root: self.file_jail_root.clone(),
            sandbox_violations: self.sandbox_violations.clone(),
            insecure_client: tokio::sync::OnceCell::new(),
            insecure_direct_client: tokio::sync::OnceCell::new(),
            deny_attachment_body: self.deny_attachment_body.clone(),
            disable_auto_proxy: std::sync::atomic::AtomicBool::new(self.auto_proxy_disabled()),
            fresh_pool: true,
        }
    }

    /// Build a sibling `HttpClient` for a separate long-lived Tokio runtime
    /// (e.g. the shared multi-thread background fetch runtime): resets the
    /// per-instance `OnceCell` slots so it never borrows an HTTP/2 driver from
    /// the caller's `current_thread` runtime, while keeping `fresh_pool: false`
    /// so it reuses warm TLS/H2 pools keyed by the target runtime's own ID.
    pub fn clone_for_other_runtime(&self) -> Self {
        let mut client = self.clone_fresh_pool();
        client.fresh_pool = false;
        client
    }

    pub fn set_deny_attachment_body(&self, deny: bool) {
        self.deny_attachment_body
            .store(deny, std::sync::atomic::Ordering::Release);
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

    /// Pin strict-direct posture (`use_proxy: false`): disables env auto-proxy
    /// and `diting_net::hedge` failover to proxy on this client and its clones.
    pub fn set_disable_auto_proxy(&self, disable: bool) {
        self.disable_auto_proxy
            .store(disable, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn auto_proxy_disabled(&self) -> bool {
        self.disable_auto_proxy
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Pin a per-client canonical `file://` jail directory (never modifies
    /// process-global `FILE_ACCESS_FLAG`).
    pub fn set_file_jail_root(
        &self,
        root: std::path::PathBuf,
    ) -> Result<std::path::PathBuf, NetError> {
        let canon = std::fs::canonicalize(&root).map_err(|e| {
            NetError::Network(format!(
                "sandbox: invalid app_root '{}': {e}",
                root.display()
            ))
        })?;
        if !canon.is_dir() {
            return Err(NetError::Network(format!(
                "sandbox: app_root '{}' is not a directory",
                canon.display()
            )));
        }
        if let Ok(mut slot) = self.file_jail_root.write() {
            *slot = Some(canon.clone());
        }
        Ok(canon)
    }

    /// Return the configured canonical `file://` jail root for this client, if any.
    pub fn file_jail_root(&self) -> Option<std::path::PathBuf> {
        self.file_jail_root.read().ok().and_then(|g| g.clone())
    }

    /// Record a sandbox denial (offline egress block or `file://` path-jail escape).
    pub fn record_sandbox_violation(&self, msg: impl Into<String>) {
        const MAX_SANDBOX_VIOLATIONS: usize = 256;
        if let Ok(mut list) = self.sandbox_violations.lock()
            && list.len() < MAX_SANDBOX_VIOLATIONS
        {
            list.push(msg.into());
        }
    }

    /// Drain all recorded sandbox violations for this client.
    pub fn take_sandbox_violations(&self) -> Vec<String> {
        self.sandbox_violations
            .lock()
            .map(|mut list| std::mem::take(&mut *list))
            .unwrap_or_default()
    }

    pub async fn fetch_file_url_checked(&self, url: &Url) -> Result<Response, NetError> {
        let jail = self.file_jail_root();
        match fetch_file_url_with_jail(url, jail.as_deref()).await {
            Ok(resp) => Ok(resp),
            Err(err) => {
                if jail.is_some()
                    && matches!(
                        &err,
                        NetError::Transport {
                            kind: crate::NetFailure::BlockedByClient,
                            ..
                        }
                    )
                {
                    self.record_sandbox_violation(format!(
                        "sandbox: blocked file:// escape for {url}: {err}"
                    ));
                }
                Err(err)
            }
        }
    }

    pub(super) fn check_offline(&self, url: &Url) -> Result<(), NetError> {
        if self.is_offline() && url.scheme() != "file" && url.scheme() != "data" {
            self.record_sandbox_violation(format!(
                "sandbox: blocked offline network request to {url}"
            ));
            return Err(NetError::Transport {
                kind: crate::NetFailure::InternetDisconnected,
                message: "net::ERR_INTERNET_DISCONNECTED".to_string(),
            });
        }
        Ok(())
    }

    pub(super) fn record_failed_redirects(&self, redirect_hops: Vec<RedirectHop>) {
        if !redirect_hops.is_empty()
            && let Ok(mut slot) = self.last_failed_redirects.lock()
        {
            *slot = redirect_hops;
        }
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

    /// Optional comma/semicolon-separated CDP `proxyBypassList` rules.
    pub fn proxy_bypass_list(&self) -> Option<&str> {
        self.proxy_bypass_list.as_deref()
    }

    /// Configure the optional CDP `proxyBypassList` rules for this client.
    pub fn set_proxy_bypass_list(&mut self, bypass: Option<String>) {
        self.proxy_bypass_list = bypass
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
    }

    /// Effective explicit proxy URL for `url`, returning `None` when no explicit
    /// proxy is configured or when `url` matches `proxy_bypass_list`.
    pub fn proxy_url_for(&self, url: &str) -> Option<&str> {
        let proxy = self.proxy_url.as_deref()?;
        if let Some(bypass) = self.proxy_bypass_list.as_deref()
            && routing::proxy_bypassed(url, bypass)
        {
            return None;
        }
        Some(proxy)
    }

    async fn direct_client_respecting_tls(&self) -> Arc<Client> {
        if self.ignore_cert_errors() {
            self.get_insecure_direct_client_arc().await
        } else {
            self.get_direct_client().await
        }
    }

    /// The plain client this request should use (context-scoped, tied to
    /// this browser context). Cloning a `Client` is cheap — it shares
    /// the underlying connection pool — so callers that need an owned handle
    /// (e.g. `op_fetch_url`, which builds a request and follows redirects
    /// itself) can take one without copying the pool.
    pub async fn request_client(&self, url: &str) -> Client {
        match url::Url::parse(url) {
            Ok(u) => (*self.get_client_for(&u).await.0).clone(),
            Err(_) => (*self.direct_client_respecting_tls().await).clone(),
        }
    }

    /// Return the direct (non-proxy, `SsrfGuardResolver`-protected) client.
    pub async fn direct_request_client(&self) -> Client {
        (*self.direct_client_respecting_tls().await).clone()
    }

    /// Per-hop SSRF-vetted request client: explicit operator proxies pass
    /// through as configured, while auto-proxy hops run `pre_vet_auto_proxy_host`
    /// and downgrade to the direct `SsrfGuardResolver` client on `DeferredDns`
    /// (or error on `Blocked`) so redirect hops cannot escape SSRF protection.
    pub async fn request_client_vetted(&self, url: &str) -> Result<Client, NetError> {
        let Ok(u) = url::Url::parse(url) else {
            if self.is_offline() {
                self.record_sandbox_violation(format!(
                    "sandbox: blocked offline network request to {url}"
                ));
                return Err(NetError::Transport {
                    kind: crate::NetFailure::InternetDisconnected,
                    message: "net::ERR_INTERNET_DISCONNECTED".to_string(),
                });
            }
            return Ok((*self.direct_client_respecting_tls().await).clone());
        };
        self.check_offline(&u)?;
        let allow_priv = self.effective_allow_private_network();
        if self.proxy_url_for(url).is_some() {
            match ssrf::pre_vet_auto_proxy_host(&u, allow_priv).await {
                ssrf::AutoProxyVet::Allowed => {}
                ssrf::AutoProxyVet::Blocked(msg) => return Err(NetError::Network(msg)),
                ssrf::AutoProxyVet::DeferredDns => {
                    return Err(NetError::Network(format!(
                        "SSRF guard: DNS pre-vet timed out for proxied host {}",
                        u.host_str().unwrap_or("")
                    )));
                }
            }
            return Ok((*self.get_client_for(&u).await.0).clone());
        }
        if self.proxy_url.is_some() || self.auto_proxy_disabled() {
            // Explicitly bypassed by `proxy_bypass_list` or strict direct (`use_proxy: false`):
            // always go direct, honor `ignore_cert_errors`, and never fall back to auto-proxy.
            return Ok((*self.direct_client_respecting_tls().await).clone());
        }
        let (client, via_proxy) = self.get_client_for(&u).await;
        if !via_proxy {
            return Ok((*client).clone());
        }
        match ssrf::pre_vet_auto_proxy_host(&u, allow_priv).await {
            ssrf::AutoProxyVet::Allowed => Ok((*client).clone()),
            ssrf::AutoProxyVet::Blocked(msg) => Err(NetError::Network(msg)),
            ssrf::AutoProxyVet::DeferredDns => {
                Ok((*self.direct_client_respecting_tls().await).clone())
            }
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
        Self::compute_referer_for_policy(
            "strict-origin-when-cross-origin",
            source.as_str(),
            None,
            target,
        )
    }

    /// Parse a comma-separated `Referrer-Policy` header / `<meta>` value and
    /// return the last valid policy token per W3C Referrer Policy §8.1.
    pub fn last_valid_referrer_policy_token(value: &str) -> Option<String> {
        const VALID: &[&str] = &[
            "no-referrer",
            "no-referrer-when-downgrade",
            "origin",
            "origin-when-cross-origin",
            "same-origin",
            "strict-origin",
            "strict-origin-when-cross-origin",
            "unsafe-url",
        ];
        let mut found = None;
        for tok in value.split(',') {
            let t = tok.trim().to_ascii_lowercase();
            if VALID.contains(&t.as_str()) {
                found = Some(t);
            }
        }
        found
    }

    /// Derive the outbound HTTP `Referer` header for a single hop `target`
    /// under `policy` per W3C Referrer Policy §8.3. Empty `policy` defaults to
    /// `strict-origin-when-cross-origin`. When `referrer_init == "about:client"`,
    /// uses `document` (`None` yields `""`, never fabricating a self-Referer).
    pub fn compute_referer_for_policy(
        policy: &str,
        referrer_init: &str,
        document: Option<&Url>,
        target: &Url,
    ) -> String {
        if !matches!(target.scheme(), "http" | "https") {
            return String::new();
        }
        let referrer = if referrer_init.is_empty() || referrer_init == "no-referrer" {
            return String::new();
        } else if referrer_init == "about:client" {
            match document {
                Some(doc) if matches!(doc.scheme(), "http" | "https") => doc.clone(),
                _ => return String::new(),
            }
        } else {
            match Url::parse(referrer_init) {
                Ok(u) if matches!(u.scheme(), "http" | "https") => u,
                _ => return String::new(),
            }
        };
        let full = |u: &Url| -> String {
            let mut u = u.clone();
            u.set_fragment(None);
            let _ = u.set_username("");
            let _ = u.set_password(None);
            u.to_string()
        };
        let origin = format!("{}/", referrer.origin().ascii_serialization());
        let same_origin = referrer.origin() == target.origin();
        let downgrade = referrer.scheme() == "https" && target.scheme() != "https";
        let policy = if policy.is_empty() {
            "strict-origin-when-cross-origin"
        } else {
            policy
        };
        match policy {
            "no-referrer" => String::new(),
            "unsafe-url" => full(&referrer),
            "origin" => origin,
            "same-origin" => {
                if same_origin {
                    full(&referrer)
                } else {
                    String::new()
                }
            }
            "strict-origin" => {
                if downgrade {
                    String::new()
                } else {
                    origin
                }
            }
            "no-referrer-when-downgrade" => {
                if downgrade {
                    String::new()
                } else {
                    full(&referrer)
                }
            }
            "origin-when-cross-origin" | "strict-origin-when-cross-origin" => {
                if same_origin {
                    full(&referrer)
                } else if downgrade && policy == "strict-origin-when-cross-origin" {
                    String::new()
                } else {
                    origin
                }
            }
            _ => String::new(),
        }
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
        self.fetch_with_headers_and_initiator(
            url,
            override_headers,
            callbacks,
            resource_type,
            referrer,
            None,
        )
        .await
    }

    /// Like [`fetch_with_headers`], with an explicit `initiator` URL distinct
    /// from the HTTP `Referer` header (e.g. cross-origin ES module graphs
    /// imported from a CDN module where `Referer` is the parent module URL
    /// while CORS `Origin` / `Sec-Fetch-Site` belong to the document origin,
    /// or `Referrer-Policy: no-referrer` where `Referer` is omitted).
    pub async fn fetch_with_headers_and_initiator(
        &self,
        url: &Url,
        override_headers: Option<&HashMap<String, String>>,
        callbacks: Option<&CallbackRegistry>,
        resource_type: ResourceType,
        referrer: Option<&str>,
        initiator: Option<&str>,
    ) -> Result<Response, NetError> {
        let mut spec = transport::FetchPipelineSpec::standard(Method::GET, url, resource_type);
        spec.request_headers = override_headers;
        spec.callbacks = callbacks;
        spec.referrer = referrer;
        spec.initiator_override = initiator;
        self.execute_fetch_pipeline(spec).await.map(|(r, _, _)| r)
    }

    /// Like [`fetch_with_headers_and_initiator`], with a first-class W3C
    /// `referrer_policy` recomputed on **every** redirect hop against each
    /// hop's `current_url` (preventing cross-origin redirect and HTTPS→HTTP
    /// downgrade `Referer` leaks).
    #[allow(clippy::too_many_arguments)]
    pub async fn fetch_with_referrer_policy(
        &self,
        url: &Url,
        override_headers: Option<&HashMap<String, String>>,
        callbacks: Option<&CallbackRegistry>,
        resource_type: ResourceType,
        referrer: Option<&str>,
        referrer_policy: Option<&str>,
        initiator: Option<&str>,
    ) -> Result<Response, NetError> {
        let mut spec = transport::FetchPipelineSpec::standard(Method::GET, url, resource_type);
        spec.request_headers = override_headers;
        spec.callbacks = callbacks;
        spec.referrer = referrer;
        spec.referrer_policy = referrer_policy;
        spec.initiator_override = initiator;
        self.execute_fetch_pipeline(spec).await.map(|(r, _, _)| r)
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
        let mut spec = transport::FetchPipelineSpec::standard(Method::POST, url, resource_type);
        spec.body = Some(&body);
        spec.content_type = Some(content_type);
        spec.callbacks = callbacks;
        spec.referrer = referrer;
        self.execute_fetch_pipeline(spec).await.map(|(r, _, _)| r)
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
        let mut spec = transport::FetchPipelineSpec::standard(initial_method, url, resource_type);
        spec.body = initial_body.as_deref();
        spec.callbacks = callbacks;
        spec.referrer = referrer;
        spec.intercept_request_id = intercept_request_id;
        self.execute_fetch_pipeline(spec).await.map(|(r, _, _)| r)
    }
}

/// Safely construct an `http::HeaderValue` from a WHATWG Fetch Latin-1 string
/// without violating `HeaderValue`'s byte-validity invariants (rejects CTL/DEL
/// bytes rather than using `from_maybe_shared_unchecked`).
pub fn header_value_from_latin1(v: &str) -> Option<HeaderValue> {
    if let Ok(val) = HeaderValue::from_str(v) {
        return Some(val);
    }
    let iso: Vec<u8> = v
        .chars()
        .map(|c| if (c as u32) <= 0xFF { c as u8 } else { b'?' })
        .collect();
    HeaderValue::from_bytes(&iso).ok()
}

pub(super) fn insert_header_map_overrides(headers: &mut HeaderMap, ov: &HashMap<String, String>) {
    for (k, v) in ov {
        let Ok(name) = HeaderName::from_bytes(k.as_bytes()) else {
            continue;
        };
        if let Some(val) = header_value_from_latin1(v) {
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

    #[test]
    fn header_value_from_latin1_rejects_ctl_bytes_and_accepts_obs_text() {
        assert!(header_value_from_latin1("plain-ascii").is_some());
        let latin1 = header_value_from_latin1("caf\u{00e9}").expect("Latin-1 obs-text valid");
        assert_eq!(latin1.as_bytes(), b"caf\xe9");
        assert!(
            header_value_from_latin1("bad\x01ctl").is_none(),
            "CTL byte 0x01 must be rejected safely"
        );
        assert!(
            header_value_from_latin1("bad\x7fdel").is_none(),
            "DEL byte 0x7F must be rejected safely"
        );
    }

    #[test]
    fn wave_r_p1_3_explicit_proxy_fails_closed_on_deferred_dns() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let mut client = HttpClient::new();
            client.allow_private_network = false;
            client.proxy_url = Some("http://127.0.0.1:8888".to_string());
            // RFC 2606 `.invalid` fails local DNS resolution -> AutoProxyVet::DeferredDns.
            let err = client
                .request_client_vetted("https://nonexistent-wave-r-test.invalid/secret")
                .await
                .err()
                .expect("explicit proxy must fail closed on DeferredDns");
            let msg = format!("{err:?}");
            assert!(
                msg.contains("SSRF guard"),
                "expected SSRF guard fail-closed error, got: {msg}"
            );
        });
    }

    #[test]
    fn compute_referer_for_policy_strips_cross_origin_and_downgrade() {
        let src = "https://app.example/reset?token=SECRET#frag";
        let same = Url::parse("https://app.example/script.js").unwrap();
        let xorig = Url::parse("https://cdn.other.test/a.js").unwrap();
        let http_downgrade = Url::parse("http://app.example/script.js").unwrap();

        assert_eq!(
            HttpClient::compute_referer_for_policy(
                "strict-origin-when-cross-origin",
                src,
                None,
                &same,
            ),
            "https://app.example/reset?token=SECRET"
        );
        assert_eq!(
            HttpClient::compute_referer_for_policy(
                "strict-origin-when-cross-origin",
                src,
                None,
                &xorig,
            ),
            "https://app.example/"
        );
        assert_eq!(
            HttpClient::compute_referer_for_policy(
                "strict-origin-when-cross-origin",
                src,
                None,
                &http_downgrade,
            ),
            "",
            "HTTPS -> HTTP downgrade must strip Referer"
        );
        assert_eq!(
            HttpClient::compute_referer_for_policy("no-referrer", src, None, &same),
            ""
        );
        assert_eq!(
            HttpClient::compute_referer_for_policy(
                "strict-origin-when-cross-origin",
                "about:client",
                None,
                &same,
            ),
            "",
            "about:client without document must never fabricate a self-Referer"
        );
        assert_eq!(
            HttpClient::last_valid_referrer_policy_token("no-referrer, invalid-token, origin")
                .as_deref(),
            Some("origin")
        );
    }

    #[tokio::test]
    async fn redirect_recomputes_referer_and_honors_3xx_referrer_policy() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen_referers = Arc::new(std::sync::Mutex::new(Vec::<Option<String>>::new()));
        let seen_clone = Arc::clone(&seen_referers);

        let srv = tokio::spawn(async move {
            for hop in 0..2 {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = [0u8; 4096];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let referer = req.lines().find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    k.eq_ignore_ascii_case("referer")
                        .then(|| v.trim().to_string())
                });
                seen_clone.lock().unwrap().push(referer);
                let resp = if hop == 0 {
                    format!(
                        "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{port}/final\r\nReferrer-Policy: no-referrer\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    )
                } else {
                    "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok"
                        .to_string()
                };
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });

        let client = HttpClient::with_full_options(Arc::new(CookieJar::new()), None, true);
        let url = Url::parse(&format!("http://127.0.0.1:{port}/start")).unwrap();
        let src = format!("http://127.0.0.1:{port}/page?secret=1");
        let resp = client
            .fetch_with_referrer_policy(
                &url,
                None,
                None,
                ResourceType::Script,
                Some(&src),
                Some("strict-origin-when-cross-origin"),
                None,
            )
            .await
            .expect("redirect fetch must succeed");
        assert_eq!(resp.status, 200);
        let _ = srv.await;

        let seen = seen_referers.lock().unwrap();
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[0].as_deref(), Some(src.as_str()));
        assert_eq!(
            seen[1], None,
            "302 Referrer-Policy: no-referrer must suppress Referer on redirected hop"
        );
    }

    #[tokio::test]
    async fn file_jail_root_allows_in_root_rejects_escape_and_symlink_and_preserves_global_flag() {
        let _guard = policy::file_access_test::file_access_guard(false);
        assert!(
            !allow_file_access(),
            "global allow_file_access must start false"
        );

        let base = std::env::temp_dir().join(format!(
            "diting_file_jail_test_{}_{}",
            std::process::id(),
            epoch_ms()
        ));
        let app_root = base.join("app");
        let outside = base.join("outside.txt");
        let inside = app_root.join("index.html");
        std::fs::create_dir_all(&app_root).unwrap();
        std::fs::write(&inside, b"<h1>ok</h1>").unwrap();
        std::fs::write(&outside, b"TOP_SECRET").unwrap();

        #[cfg(unix)]
        let symlink_escape = {
            let link = app_root.join("escape_link.txt");
            std::os::unix::fs::symlink(&outside, &link).unwrap();
            link
        };

        let client = HttpClient::new();
        let canon_root = client.set_file_jail_root(app_root.clone()).unwrap();
        assert!(canon_root.is_dir());
        assert!(
            !allow_file_access(),
            "set_file_jail_root must never flip global FILE_ACCESS_FLAG"
        );

        // 1. In-root file succeeds.
        let inside_url = Url::from_file_path(&inside).unwrap();
        let resp = client
            .fetch(&inside_url)
            .await
            .expect("in-root file allowed");
        assert_eq!(resp.status, 200);
        assert_eq!(resp.body, b"<h1>ok</h1>");
        assert!(client.take_sandbox_violations().is_empty());

        // 2. `..` traversal outside app_root is rejected as BlockedByClient and recorded.
        let traversal_url = Url::parse(&format!(
            "{}../outside.txt",
            Url::from_directory_path(&app_root).unwrap()
        ))
        .unwrap();
        let err = client
            .fetch(&traversal_url)
            .await
            .expect_err(".. traversal outside app_root must fail");
        assert!(
            matches!(
                err,
                NetError::Transport {
                    kind: crate::NetFailure::BlockedByClient,
                    ..
                }
            ),
            "expected BlockedByClient, got: {err:?}"
        );
        let vs = client.take_sandbox_violations();
        assert!(!vs.is_empty(), "escape must record a sandbox violation");

        // 3. Symlink pointing outside app_root is rejected.
        #[cfg(unix)]
        {
            let link_url = Url::from_file_path(&symlink_escape).unwrap();
            let err = client
                .fetch(&link_url)
                .await
                .expect_err("symlink pointing outside app_root must fail");
            assert!(
                matches!(
                    err,
                    NetError::Transport {
                        kind: crate::NetFailure::BlockedByClient,
                        ..
                    }
                ),
                "expected BlockedByClient for symlink escape, got: {err:?}"
            );
            assert!(
                !client.take_sandbox_violations().is_empty(),
                "symlink escape must record a sandbox violation"
            );
        }

        // 4. Unjailed sibling client still sees global file:// disabled.
        let other = HttpClient::new();
        assert!(
            other.fetch(&inside_url).await.is_err(),
            "unjailed client must still refuse file:// when global flag is false"
        );
        assert!(!allow_file_access());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn request_client_vetted_blocks_network_when_offline() {
        let client = HttpClient::new();
        client.set_offline(true);
        let err = client
            .request_client_vetted("https://example.com/api")
            .await
            .err()
            .expect("offline client must reject request_client_vetted");
        assert!(
            matches!(
                err,
                NetError::Transport {
                    kind: crate::NetFailure::InternetDisconnected,
                    ..
                }
            ),
            "expected InternetDisconnected, got: {err:?}"
        );
        let vs = client.take_sandbox_violations();
        assert_eq!(vs.len(), 1);
        assert!(vs[0].contains("https://example.com/api"));
    }

    #[tokio::test]
    async fn request_client_vetted_honors_ignore_cert_errors_under_strict_direct_and_bypass() {
        // 1. Strict direct (`use_proxy: false` -> `auto_proxy_disabled`) + `ignore_cert_errors = true`
        let mut strict_direct = HttpClient::new();
        strict_direct.fresh_pool = true;
        strict_direct.set_disable_auto_proxy(true);
        strict_direct.set_ignore_cert_errors(true);
        let _ = strict_direct
            .request_client_vetted("https://self-signed.example/api")
            .await
            .expect("strict direct vetted client must succeed");
        assert!(
            strict_direct.insecure_direct_client.initialized(),
            "strict direct with ignore_cert_errors must use insecure_direct_client"
        );
        assert!(
            !strict_direct.direct_client.initialized(),
            "strict direct with ignore_cert_errors must not build verifying direct_client"
        );
        assert!(
            !strict_direct.auto_proxy_client.initialized(),
            "strict direct must never fall back to auto-proxy"
        );

        // 2. Explicit proxy + matching `proxy_bypass_list` + `ignore_cert_errors = true`
        let mut bypassed = HttpClient::new();
        bypassed.fresh_pool = true;
        bypassed.proxy_url = Some("http://127.0.0.1:8888".to_string());
        bypassed.set_proxy_bypass_list(Some("*.internal.test,direct.example".to_string()));
        bypassed.set_ignore_cert_errors(true);
        let _ = bypassed
            .request_client_vetted("https://api.internal.test/health")
            .await
            .expect("bypassed host vetted client must succeed");
        assert!(
            bypassed.insecure_direct_client.initialized(),
            "proxy_bypass_list match with ignore_cert_errors must use insecure_direct_client"
        );
        assert!(
            !bypassed.direct_client.initialized(),
            "proxy_bypass_list match with ignore_cert_errors must not build verifying direct_client"
        );
        assert!(
            !bypassed.insecure_client.initialized(),
            "proxy_bypass_list match must not use proxied insecure_client"
        );
        assert!(
            !bypassed.auto_proxy_client.initialized(),
            "proxy_bypass_list match must never fall back to auto-proxy"
        );

        // 3. Control: verifying direct client used when `ignore_cert_errors = false`
        let mut verifying = HttpClient::new();
        verifying.fresh_pool = true;
        verifying.set_disable_auto_proxy(true);
        let _ = verifying
            .request_client_vetted("https://verified.example/api")
            .await
            .expect("verifying direct client must succeed");
        assert!(verifying.direct_client.initialized());
        assert!(!verifying.insecure_direct_client.initialized());
        assert!(!verifying.auto_proxy_client.initialized());
    }
}
