use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::RwLock;
use url::Url;

use crate::client::{NetError, ResourceType, Response};
use crate::cookies::CookieJar;
use crate::WireResponseMeta;

#[path = "wreq_client_profile.rs"]
mod wreq_client_profile;

#[cfg(test)]
use wreq_client_profile::fingerprint_family_version;
pub use wreq_client_profile::{
    chrome_client_builder, emulation_os_for_ua, parse_tls_fingerprint, ua_browser_version,
    warn_on_ua_tls_mismatch, CLAIMED_CHROME_MAJOR, DEFAULT_TLS_FINGERPRINT, STEALTH_USER_AGENT,
};
use wreq_client_profile::{merge_orig_header_order, send_get_with_connection_reset_retry};

/// Route dimension of [`StealthPoolKey`]: explicit/auto-proxied clients vs
/// direct clients (split on `allow_private_network` so SSRF-guarded and
/// private-allowing contexts never share a DNS resolver).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum StealthPoolRoute {
    Proxied(String),
    Direct { allow_private_network: bool },
}

/// Identity key for process-global [`STEALTH_POOLS`]: includes every
/// client-level option baked into `diting_wire::Client` PLUS the owning Tokio
/// runtime's [`tokio::runtime::Id`].
///
/// Keying by `runtime_id` is load-bearing: `diting_wire::Client` spawns Hyper
/// HTTP/2 background connection drivers onto the caller's current Tokio
/// runtime (`TokioExecutor`). Isolate worker threads (`diting-iso-wN`) and
/// stateless `v8-page` threads each own a separate `current_thread` runtime —
/// sharing one pooled `Client` across runtimes pins Worker B's HTTPS/H2
/// requests onto Worker A's reactor (stalling whenever Worker A runs V8 JS and
/// poisoning the pool permanently if Worker A or a `v8-page` thread exits).
/// Sibling sessions on the SAME worker share one `runtime_id` and keep reusing
/// a single BoringSSL `SslConnector` + H2 pool.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct StealthPoolKey {
    route: StealthPoolRoute,
    os: diting_profiles::Platform,
    emulation: diting_profiles::Profile,
    ssl_cert_file: Option<std::ffi::OsString>,
    ssl_cert_dir: Option<std::ffi::OsString>,
    runtime_id: Option<tokio::runtime::Id>,
}

struct StealthPoolCache {
    entries: HashMap<StealthPoolKey, (diting_wire::Client, u64)>,
    clock: u64,
}

impl StealthPoolCache {
    fn new() -> Self {
        Self {
            entries: HashMap::new(),
            clock: 0,
        }
    }

    fn next_tick(&mut self) -> u64 {
        self.clock = self.clock.wrapping_add(1);
        self.clock
    }

    fn get_touch(&mut self, key: &StealthPoolKey) -> Option<diting_wire::Client> {
        let tick = self.next_tick();
        if let Some((client, last_used)) = self.entries.get_mut(key) {
            *last_used = tick;
            return Some(client.clone());
        }
        None
    }

    fn insert_lru(&mut self, key: StealthPoolKey, client: diting_wire::Client, max: usize) {
        let tick = self.next_tick();
        if self.entries.len() >= max && !self.entries.contains_key(&key) {
            if let Some(evict) = self
                .entries
                .iter()
                .min_by_key(|(_, (_, ts))| *ts)
                .map(|(k, _)| k.clone())
            {
                self.entries.remove(&evict);
            }
        }
        self.entries.insert(key, (client, tick));
    }
}

static STEALTH_POOLS: std::sync::LazyLock<Mutex<StealthPoolCache>> =
    std::sync::LazyLock::new(|| Mutex::new(StealthPoolCache::new()));

/// Drop all cached stealth `diting_wire::Client` entries from [`STEALTH_POOLS`],
/// releasing idle BoringSSL `SSL_CTX`s, TLS session caches, and H2 connection
/// pools. Subsequent requests transparently rebuild pooled clients on demand.
pub(crate) fn flush_idle_pools() {
    let mut pools = STEALTH_POOLS.lock().unwrap_or_else(|p| p.into_inner());
    pools.entries.clear();
    pools.entries.shrink_to_fit();
}

/// Drop cached stealth `diting_wire::Client` entries owned by `runtime_id`.
/// Called before a `current_thread` worker or stateless `v8-page` runtime shuts
/// down so its BoringSSL contexts and Hyper H2 pools release immediately
/// without disturbing live sibling runtimes.
pub(crate) fn flush_runtime_pools(runtime_id: tokio::runtime::Id) {
    let mut pools = STEALTH_POOLS.lock().unwrap_or_else(|p| p.into_inner());
    pools
        .entries
        .retain(|k, _| k.runtime_id != Some(runtime_id));
    if pools.entries.is_empty() {
        pools.entries.shrink_to_fit();
    }
}

pub struct StealthHttpClient {
    /// Private proxy-configured client (populated only for `_fresh` instances;
    /// pooled instances resolve from [`STEALTH_POOLS`] on demand so
    /// [`flush_idle_pools`] truly drops idle BoringSSL contexts and H2 pools).
    proxied_client: Option<diting_wire::Client>,
    /// Private auto-proxy client for known-blocked domains (populated only for
    /// `_fresh` instances).
    auto_proxied_client: Option<diting_wire::Client>,
    /// Private direct-connect client (populated only for `_fresh` instances;
    /// pooled instances resolve from [`STEALTH_POOLS`] keyed by the live
    /// `allow_private_network` flag, OS, and TLS profile).
    direct_client: Option<diting_wire::Client>,
    /// Resolved TLS emulation platform for pooled client lookup.
    pool_os: diting_profiles::Platform,
    /// TLS emulation browser profile for pooled client lookup.
    pool_emulation: diting_profiles::Profile,
    /// Auto-proxy URL snapshotted from `DITING_PROXY` when no explicit proxy
    /// was configured. Same per-domain fallback the plain transport applies, so
    /// stealth document requests reach blocked origins too.
    auto_proxy_url: Option<String>,
    /// The configured upstream proxy, kept for routing and error reporting —
    /// an unreachable proxy must be named in the error, not folded into
    /// "error sending request" (obscura#491).
    proxy_url: Option<String>,
    pub cookie_jar: Arc<CookieJar>,
    pub extra_headers: RwLock<HashMap<String, String>>,
    /// Override the emulation's built-in User-Agent. wreq's Chrome emulation
    /// hardcodes a Linux UA, which clashes with anti-bot heuristics expecting
    /// the UA to match the TLS fingerprint's advertised platform.
    pub user_agent: RwLock<String>,
    pub accept_language: RwLock<String>,
    /// True once the language was explicitly chosen — `DITING_ACCEPT_LANGUAGE`
    /// at construction or a `set_accept_language` call (persona override).
    /// Pinned means every leg advertises it; unpinned means the language
    /// follows the route/table (proxied and variant-table legs speak en-US,
    /// the rest the default zh-CN — see `INTERNATIONAL_LANGUAGE`).
    pub lang_pinned: AtomicBool,
    /// When true, `validate_url` lets localhost / RFC1918 / link-local hosts
    /// through on the stealth path too, and the direct client's SSRF resolver
    /// (#247) passes private resolutions. Shared with that resolver as an
    /// `Arc<AtomicBool>` — contexts set the flag AFTER construction (the
    /// obscura#793 shape), so a build-time snapshot inside the wreq client
    /// would go stale the moment `store` lands. Mirrors the HttpClient field
    /// of the same name; the env var (`DITING_ALLOW_PRIVATE_NETWORK`)
    /// is OR'd inside `validate_url` and the resolver itself, so this field
    /// only carries the per-context flag.
    pub allow_private_network: Arc<AtomicBool>,
    /// Whether the bundled tracker blocklist is consulted before any
    /// request. Stealth documents block trackers as documented, so this
    /// defaults on — but HttpClient carries the same field and honors the
    /// same env release (`DITING_BLOCK_TRACKERS=0`), because auditing
    /// a page's real third-party stack needs stealth TLS with the blocklist
    /// off (obscura#995: the stealth path used to check unconditionally).
    pub block_trackers: bool,
    /// Per-host connect-failure circuit breaker (host_gate.rs): a hard-
    /// refusing edge fast-fails instead of re-paying the connect window
    /// for every one of the page's own retries. std Mutex, never held
    /// across an await — the critical sections are table lookups.
    pub host_gate: Mutex<crate::host_gate::HostGate>,
    pub last_failed_redirects: Mutex<Vec<crate::RedirectHop>>,
}

impl StealthHttpClient {
    pub fn new(cookie_jar: Arc<CookieJar>) -> Self {
        Self::with_proxy(cookie_jar, None)
    }

    fn resolve_os(os_override: Option<diting_profiles::Platform>) -> diting_profiles::Platform {
        if let Some(os) = os_override {
            os
        } else {
            // The emulation OS must match the advertised User-Agent, otherwise the
            // TLS/JA3 fingerprint (OS-specific) clashes with the HTTP UA — a strong
            // anti-bot signal ("shape coherence"). Pages pass the OS derived from
            // the context's resolved UA explicitly; this env fallback applies only
            // to callers that construct the client standalone (search engines).
            emulation_os_for_ua(&wreq_client_profile::effective_env_ua())
        }
    }

    /// Build a stealth wreq client with an optional explicit OS override and a
    /// chosen TLS `emulation` (browser fingerprint). When `os_override` is Some,
    /// it takes precedence over the UA-derived OS, allowing engines like Google
    /// to use Android TLS fingerprints for GSA User-Agent requests.
    ///
    /// `ssrf_flag` wires the post-DNS SSRF guard (#247): Some(flag) attaches a
    /// resolver that vets every resolved address against the deny-set before
    /// wreq dials it. Only the DIRECT client passes a flag — with a proxy the
    /// target resolves at the proxy, and the proxy host itself is often
    /// deliberately loopback (socks5://127.0.0.1), which the guard would
    /// misfire on. The flag is read live at resolve time.
    fn build_stealth_client_with_os(
        proxy_url: Option<&str>,
        os_override: Option<diting_profiles::Platform>,
        emulation: diting_profiles::Profile,
        ssrf_flag: Option<Arc<AtomicBool>>,
    ) -> diting_wire::Client {
        let os = Self::resolve_os(os_override);

        let emulation_opts = diting_profiles::Emulation::builder()
            .profile(emulation)
            .platform(os)
            .build();

        let mut builder = crate::client::client_builder_no_env_proxy()
            .emulation(emulation_opts)
            // read_timeout (per-chunk stall, #49), not a total-duration cap:
            // `.timeout()` kills a large-but-live body (32MB wasm over a slow
            // CDN) mid-stream at 30s while browsers stream it to completion.
            // connect_timeout (#310): the read window only starts after the
            // handshake — without this, an unreachable host parks in SYN_SENT
            // until the OS gives up on TCP retries (~75s on macOS) with the
            // in_flight count pinned the whole time. 5s is ample for TCP+TLS
            // handshake while failing fast on dead hosts or hanging proxies.
            .connect_timeout(Duration::from_secs(5))
            .read_timeout(Duration::from_secs(30))
            .pool_idle_timeout(Duration::from_secs(20))
            .pool_max_idle_per_host(6)
            .tcp_keepalive(Duration::from_secs(30))
            .redirect(diting_wire::redirect::Policy::none());

        let mut has_proxy = false;
        if let Some(proxy) = proxy_url {
            match crate::client::routing::validated_proxy(proxy) {
                Ok(p) => {
                    builder = builder.proxy(p);
                    has_proxy = true;
                }
                Err(e) => tracing::warn!(
                    "stealth proxy '{}' ignored ({}); falling back to SSRF-guarded direct client",
                    crate::pipeline::redact_proxy_url(proxy),
                    e
                ),
            }
        }
        // #247: attach the post-DNS SSRF gate whenever the client connects
        // directly (including fallback from an invalid proxy URL).
        if !has_proxy {
            let flag = ssrf_flag.unwrap_or_else(|| Arc::new(AtomicBool::new(false)));
            builder = builder.dns_resolver(Arc::new(crate::client::SsrfGuardResolver::new(flag)));
        }

        builder
            .build()
            .expect("failed to build wreq stealth client")
    }

    /// Process-global shared pool for both proxied and direct stealth
    /// `diting_wire::Client`s. Reuses BoringSSL TLS contexts and HTTP/2
    /// connection pools across sessions with matching `(route, os, profile,
    /// custom_ca_paths)`, keeping `allow_private_network=false` and `=true`
    /// strictly separated so SSRF postures never bleed across contexts.
    fn shared_stealth_client(
        route: StealthPoolRoute,
        os: diting_profiles::Platform,
        emulation: diting_profiles::Profile,
    ) -> diting_wire::Client {
        const MAX_POOLS: usize = 128;
        let runtime_id = tokio::runtime::Handle::try_current().ok().map(|h| h.id());
        let key = StealthPoolKey {
            route: route.clone(),
            os,
            emulation,
            ssl_cert_file: std::env::var_os("SSL_CERT_FILE").filter(|s| !s.is_empty()),
            ssl_cert_dir: std::env::var_os("SSL_CERT_DIR").filter(|s| !s.is_empty()),
            runtime_id,
        };
        {
            let mut pools = STEALTH_POOLS.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(existing) = pools.get_touch(&key) {
                return existing;
            }
        }
        // Build outside the global mutex so BoringSSL context construction
        // never blocks concurrent lookups on other routes/profiles.
        let built = match &route {
            StealthPoolRoute::Proxied(proxy_url) => {
                Self::build_stealth_client_with_os(Some(proxy_url), Some(os), emulation, None)
            }
            StealthPoolRoute::Direct {
                allow_private_network,
            } => Self::build_stealth_client_with_os(
                None,
                Some(os),
                emulation,
                Some(Arc::new(AtomicBool::new(*allow_private_network))),
            ),
        };
        let mut pools = STEALTH_POOLS.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(existing) = pools.get_touch(&key) {
            return existing;
        }
        pools.insert_lru(key, built.clone(), MAX_POOLS);
        built
    }

    pub fn with_proxy(cookie_jar: Arc<CookieJar>, proxy_url: Option<&str>) -> Self {
        Self::with_proxy_and_os(cookie_jar, proxy_url, None)
    }

    /// Build a StealthHttpClient with an explicit OS override for TLS emulation.
    /// This allows Google engine to use Android TLS fingerprints matching its GSA
    /// User-Agent, so Google returns server-rendered HTML instead of JS-only pages.
    pub fn with_proxy_and_os(
        cookie_jar: Arc<CookieJar>,
        proxy_url: Option<&str>,
        os_override: Option<diting_profiles::Platform>,
    ) -> Self {
        Self::with_proxy_and_emulation(
            cookie_jar,
            proxy_url,
            os_override,
            parse_tls_fingerprint(DEFAULT_TLS_FINGERPRINT)
                .unwrap_or_else(diting_env::chrome_target::target_tls_profile),
        )
    }

    /// Build a StealthHttpClient with an explicit TLS `emulation` (browser
    /// fingerprint) and optional OS override. Use this to switch between
    /// Chrome/Firefox/Safari/Edge fingerprints per request.
    pub fn with_proxy_and_emulation(
        cookie_jar: Arc<CookieJar>,
        proxy_url: Option<&str>,
        os_override: Option<diting_profiles::Platform>,
        emulation: diting_profiles::Profile,
    ) -> Self {
        Self::with_proxy_and_emulation_inner(cookie_jar, proxy_url, os_override, emulation, true)
    }

    /// Like [`Self::with_proxy_and_emulation`], but always constructs fresh
    /// private connection pools instead of reusing the process-global
    /// `STEALTH_POOLS`. Required when driving requests on a separate
    /// `current_thread` Tokio runtime (synchronous XHR / Worker `importScripts`)
    /// while the page runtime is parked: reusing a pooled HTTP/2 connection
    /// whose Hyper driver lives on the parked runtime deadlocks until timeout.
    pub fn with_proxy_and_emulation_fresh(
        cookie_jar: Arc<CookieJar>,
        proxy_url: Option<&str>,
        os_override: Option<diting_profiles::Platform>,
        emulation: diting_profiles::Profile,
    ) -> Self {
        Self::with_proxy_and_emulation_inner(cookie_jar, proxy_url, os_override, emulation, false)
    }

    fn with_proxy_and_emulation_inner(
        cookie_jar: Arc<CookieJar>,
        proxy_url: Option<&str>,
        os_override: Option<diting_profiles::Platform>,
        emulation: diting_profiles::Profile,
        use_shared_pool: bool,
    ) -> Self {
        // The shared flag the direct client's SSRF resolver reads live —
        // same cell `validate_url` consults, so the two doors can never
        // disagree about what is allowed.
        let allow_flag = Arc::new(AtomicBool::new(false));
        let pool_os = Self::resolve_os(os_override);
        let normalized_proxy = proxy_url.map(diting_env::env_knobs::normalize_proxy_url);
        let auto_proxy_url = if normalized_proxy.is_none() {
            diting_env::env_knobs::proxy_from_env()
        } else {
            None
        };
        let (proxied_client, auto_proxied_client, direct_client) = if use_shared_pool {
            // Pooled instances resolve direct and proxied wire clients on
            // demand from `STEALTH_POOLS`, eliminating per-session BoringSSL
            // `SslConnector` + H2 pool construction and allowing
            // `flush_idle_pools()` to release idle contexts cleanly.
            (None, None, None)
        } else {
            let proxied = normalized_proxy.as_deref().map(|p| {
                Self::build_stealth_client_with_os(Some(p), Some(pool_os), emulation, None)
            });
            let auto_proxied = auto_proxy_url.as_deref().map(|p| {
                Self::build_stealth_client_with_os(Some(p), Some(pool_os), emulation, None)
            });
            let direct = Self::build_stealth_client_with_os(
                None,
                Some(pool_os),
                emulation,
                Some(allow_flag.clone()),
            );
            (proxied, auto_proxied, Some(direct))
        };

        StealthHttpClient {
            proxied_client,
            auto_proxied_client,
            direct_client,
            pool_os,
            pool_emulation: emulation,
            auto_proxy_url,
            proxy_url: normalized_proxy,
            cookie_jar,
            extra_headers: RwLock::new(HashMap::new()),
            user_agent: RwLock::new(diting_env::env_knobs::default_user_agent()),
            accept_language: RwLock::new(diting_env::locale::default_accept_language()),
            lang_pinned: AtomicBool::new(diting_env::env_knobs::accept_language_pinned()),
            allow_private_network: allow_flag,
            block_trackers: crate::blocklist::block_trackers_from_env(),
            host_gate: Mutex::new(crate::host_gate::HostGate::new()),
            last_failed_redirects: Mutex::new(Vec::new()),
        }
    }

    fn resolve_direct_client(&self) -> diting_wire::Client {
        if let Some(ref c) = self.direct_client {
            return c.clone();
        }
        let allow_private = self.allow_private_network.load(Ordering::Relaxed);
        Self::shared_stealth_client(
            StealthPoolRoute::Direct {
                allow_private_network: allow_private,
            },
            self.pool_os,
            self.pool_emulation,
        )
    }

    fn resolve_proxied_client(
        &self,
        proxy_url: &str,
        private: Option<&diting_wire::Client>,
    ) -> diting_wire::Client {
        if let Some(c) = private {
            return c.clone();
        }
        Self::shared_stealth_client(
            StealthPoolRoute::Proxied(proxy_url.to_string()),
            self.pool_os,
            self.pool_emulation,
        )
    }

    /// Pick the client for a resolved [`crate::hedge::HopPlan`].
    fn select_hop_clients(
        &self,
        plan: crate::hedge::HopPlan,
    ) -> (diting_wire::Client, Option<diting_wire::Client>, bool) {
        if let Some(ref proxy) = self.proxy_url {
            return (
                self.resolve_proxied_client(proxy, self.proxied_client.as_ref()),
                None,
                true,
            );
        }
        match plan {
            crate::hedge::HopPlan::Single { via_proxy } => {
                if via_proxy {
                    if let Some(ref auto_proxy) = self.auto_proxy_url {
                        return (
                            self.resolve_proxied_client(
                                auto_proxy,
                                self.auto_proxied_client.as_ref(),
                            ),
                            None,
                            true,
                        );
                    }
                }
                (self.resolve_direct_client(), None, false)
            }
            crate::hedge::HopPlan::FailoverOnly { primary_via_proxy }
            | crate::hedge::HopPlan::Hedge {
                primary_via_proxy, ..
            } => match &self.auto_proxy_url {
                Some(auto_proxy) if primary_via_proxy => (
                    self.resolve_proxied_client(auto_proxy, self.auto_proxied_client.as_ref()),
                    Some(self.resolve_direct_client()),
                    true,
                ),
                Some(auto_proxy) => (
                    self.resolve_direct_client(),
                    Some(
                        self.resolve_proxied_client(auto_proxy, self.auto_proxied_client.as_ref()),
                    ),
                    false,
                ),
                None => (self.resolve_direct_client(), None, false),
            },
        }
    }

    pub async fn fetch(&self, url: &Url) -> Result<Response, NetError> {
        self.fetch_inner(
            url,
            None,
            None,
            diting_wire::Method::GET,
            None,
            None,
            None,
            true,
            ResourceType::Document,
        )
        .await
    }

    /// Navigation fetch (`fetch_document`): like [`fetch`] but carrying the
    /// referring document, so link-click navigations send the initiator's
    /// Referer and a `sec-fetch-site` keyed to it instead of the emulation's
    /// hardcoded `none` (#254).
    pub async fn fetch_navigation(
        &self,
        url: &Url,
        referrer: Option<&str>,
    ) -> Result<Response, NetError> {
        self.fetch_inner(
            url,
            referrer,
            None,
            diting_wire::Method::GET,
            None,
            None,
            None,
            true,
            ResourceType::Document,
        )
        .await
    }

    /// Subresource GET (band-paint image fetch, 反馈⑫ shape): like [`fetch`]
    /// but carrying the initiating document as Referer, recomputed per redirect
    /// hop by the same strict-origin-when-cross-origin trim the plain client's
    /// subresource path applies. Referer-checking image CDNs reject a bare
    /// request even with a perfect TLS fingerprint.
    pub async fn fetch_subresource(
        &self,
        url: &Url,
        referrer: Option<&str>,
    ) -> Result<Response, NetError> {
        self.fetch_inner(
            url,
            referrer,
            None,
            diting_wire::Method::GET,
            None,
            None,
            None,
            true,
            ResourceType::Image,
        )
        .await
    }

    /// Classic `<script src>` on a stealth page. Uses the same `diting_wire::Client`
    /// as [`fetch_navigation`], so a same-origin script reuses the document's
    /// HTTP/2 connection instead of opening a second stack.
    pub async fn fetch_script(
        &self,
        url: &Url,
        referrer: Option<&str>,
    ) -> Result<Response, NetError> {
        self.fetch_inner(
            url,
            referrer,
            None,
            diting_wire::Method::GET,
            None,
            None,
            None,
            true,
            ResourceType::Script,
        )
        .await
    }

    /// Any-method transport for the scripted stealth hop
    /// (`HttpClient::scripted_stealth_hop`): body and Content-Type ride
    /// along. `request_headers` is the hop's scripted header set (Origin,
    /// Referer, Fetch-Metadata, client hints) — Referer-checking WAFs 403 the
    /// bare shape even after the handshake succeeds — and `include_cookies`
    /// carries the fetch credentials policy.
    #[allow(clippy::too_many_arguments)]
    pub async fn fetch_with_body(
        &self,
        url: &Url,
        referrer: Option<&str>,
        method: &str,
        body: Option<&[u8]>,
        content_type: Option<&str>,
        request_headers: Option<&HashMap<String, String>>,
        include_cookies: bool,
    ) -> Result<Response, NetError> {
        self.fetch_with_body_and_initiator(
            url,
            referrer,
            None,
            method,
            body,
            content_type,
            request_headers,
            include_cookies,
        )
        .await
    }

    /// Like [`Self::fetch_with_body`], additionally carrying `initiator_url`
    /// separately from `referrer` so scripted `fetch()`/`XHR` hops compute
    /// SameSite cookie context, redirect-hop `Sec-Fetch-Site`, and subresource
    /// route coherence against the initiating document without overriding an
    /// omitted `Referer` (e.g. `Referrer-Policy: no-referrer`).
    #[allow(clippy::too_many_arguments)]
    pub async fn fetch_with_body_and_initiator(
        &self,
        url: &Url,
        referrer: Option<&str>,
        initiator_url: Option<&str>,
        method: &str,
        body: Option<&[u8]>,
        content_type: Option<&str>,
        request_headers: Option<&HashMap<String, String>>,
        include_cookies: bool,
    ) -> Result<Response, NetError> {
        let method = diting_wire::Method::from_bytes(method.as_bytes())
            .map_err(|e| NetError::Network(format!("invalid method {method:?}: {e}")))?;
        self.fetch_inner(
            url,
            referrer,
            initiator_url,
            method,
            body,
            content_type,
            request_headers,
            include_cookies,
            ResourceType::Fetch,
        )
        .await
    }

    /// Like [`Self::fetch_with_body_and_initiator`], executing strictly one
    /// HTTP hop without following 3xx redirects so scripted Fetch/XHR and CORS
    /// preflight can enforce mode, credentials, `Origin: null`, header
    /// stripping, and ACAO checks before sending the next hop.
    #[allow(clippy::too_many_arguments)]
    pub async fn fetch_single_hop_with_body_and_initiator(
        &self,
        url: &Url,
        referrer: Option<&str>,
        initiator_url: Option<&str>,
        method: &str,
        body: Option<&[u8]>,
        content_type: Option<&str>,
        request_headers: Option<&HashMap<String, String>>,
        include_cookies: bool,
    ) -> Result<Response, NetError> {
        let method = diting_wire::Method::from_bytes(method.as_bytes())
            .map_err(|e| NetError::Network(format!("invalid method {method:?}: {e}")))?;
        self.fetch_inner_with_meta(
            url,
            referrer,
            initiator_url,
            method,
            body,
            content_type,
            request_headers,
            include_cookies,
            ResourceType::Fetch,
            false,
            true,
        )
        .await
        .map(|(r, _)| r)
    }

    /// Single-hop scripted fetch variant returning both the raw wire `Response`
    /// (with `tower_http` auto-decompression disabled so `Content-Encoding`,
    /// `Content-Length`, raw RFC 1951 deflate, and `encodedBodySize` survive)
    /// and its captured [`WireResponseMeta`].
    #[allow(clippy::too_many_arguments)]
    pub async fn fetch_single_hop_with_meta(
        &self,
        url: &Url,
        referrer: Option<&str>,
        initiator_url: Option<&str>,
        method: &str,
        body: Option<&[u8]>,
        content_type: Option<&str>,
        request_headers: Option<&HashMap<String, String>>,
        include_cookies: bool,
    ) -> Result<(Response, WireResponseMeta), NetError> {
        let method = diting_wire::Method::from_bytes(method.as_bytes())
            .map_err(|e| NetError::Network(format!("invalid method {method:?}: {e}")))?;
        self.fetch_inner_with_meta(
            url,
            referrer,
            initiator_url,
            method,
            body,
            content_type,
            request_headers,
            include_cookies,
            ResourceType::Fetch,
            false,
            false,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn fetch_inner(
        &self,
        url: &Url,
        referrer: Option<&str>,
        initiator_override: Option<&str>,
        method: diting_wire::Method,
        body: Option<&[u8]>,
        content_type: Option<&str>,
        request_headers: Option<&HashMap<String, String>>,
        include_cookies: bool,
        resource_type: ResourceType,
    ) -> Result<Response, NetError> {
        self.fetch_inner_with_meta(
            url,
            referrer,
            initiator_override,
            method,
            body,
            content_type,
            request_headers,
            include_cookies,
            resource_type,
            true,
            true,
        )
        .await
        .map(|(r, _)| r)
    }

    #[allow(clippy::too_many_arguments)]
    async fn fetch_inner_with_meta(
        &self,
        url: &Url,
        referrer: Option<&str>,
        initiator_override: Option<&str>,
        method: diting_wire::Method,
        body: Option<&[u8]>,
        content_type: Option<&str>,
        request_headers: Option<&HashMap<String, String>>,
        include_cookies: bool,
        resource_type: ResourceType,
        follow_redirects: bool,
        auto_decompress: bool,
    ) -> Result<(Response, WireResponseMeta), NetError> {
        // The stealth path must enforce the same SSRF rules as the plain
        // path — without this, StealthHttpClient could reach loopback/private
        // addresses that HttpClient rejects. The per-context opt-in rides the
        // `allow_private_network` field (obscura#793 shape); the env var is
        // OR'd inside `validate_url`.
        crate::client::validate_url(url, self.allow_private_network.load(Ordering::Relaxed))?;
        if url.scheme() == "file" {
            return crate::client::fetch_file_url(url)
                .await
                .map(|r| (r, WireResponseMeta::default()));
        }

        let mut current_url = url.clone();

        if let Some(resp) =
            crate::pipeline::maybe_block_tracker(self.block_trackers, &current_url, resource_type)
        {
            return Ok((resp, WireResponseMeta::default()));
        }

        let mut redirects = Vec::new();
        // One extra GET when the body stalls. A pooled connection can return
        // headers and then sit silent for the 30s read clock (Kabum's ~1MB
        // category HTML). The send path already retries a reset; this covers
        // the timeout that happens after headers.
        let mut body_read_retried = false;
        // One extra round-trip when the connection never came up. Tunnel
        // health flaps in whole seconds — the CN proxy answers "unreachable"
        // for one request and serves the next (LexBench run3/run4 2026-11-20:
        // github/wikipedia 502 "upstream proxy unreachable", books.toscrape
        // Connect/TimedOut, all fine minutes later). Connect-phase failures
        // sent no bytes, so a re-request is safe; still gated to idempotent
        // methods to match the other retries.
        let mut connect_retried = false;
        // #231: hop targets with status, mirroring the plain walk so the
        // scripted-fetch face gets the same trail whichever transport served.
        let mut redirect_hops: Vec<crate::RedirectHop> = Vec::new();
        if let Ok(mut slot) = self.last_failed_redirects.lock() {
            slot.clear();
        }
        let mut method = method;
        let mut body = body;
        let mut content_type = content_type;
        let mut redirect_pinned_proxy = false;
        let mut redirect_crossed_origin = false;
        let mut ever_cross_origin = false;
        let mut tainted_origin = false;

        for _ in 0..20 {
            // Circuit breaker before any work: a host that keeps refusing
            // the connect fast-fails with its own refusal shape. The page
            // sees the identical network error it would have seen anyway —
            // what it stops paying is the connect window per retry, which
            // is what starved live requests in the mmstat storm.
            if crate::host_gate::breaker_enabled() {
                let key = crate::host_gate::gate_key(&current_url);
                let refusal = self
                    .host_gate
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .check(&key);
                if let Some(kind) = refusal {
                    tracing::debug!(%current_url, "fast-failed: host circuit open");
                    return Err(NetError::Transport {
                        kind,
                        message: format!(
                            "{}: fast-failed — host connect-failure circuit open (repeated transport refusals)",
                            current_url
                        ),
                    });
                }
            }
            let is_idempotent =
                matches!(method, diting_wire::Method::GET | diting_wire::Method::HEAD);
            let effective_initiator = initiator_override.or(referrer);
            let subresource_initiator = (!crate::client::metadata::is_navigation(resource_type))
                .then_some(effective_initiator)
                .flatten();
            let mut hop_plan = if self.proxy_url.is_some() {
                crate::hedge::HopPlan::Single { via_proxy: true }
            } else {
                let base_plan = crate::hedge::plan_auto_hop_with_initiator(
                    current_url.as_str(),
                    subresource_initiator,
                    is_idempotent,
                    self.auto_proxy_url.is_some(),
                );
                crate::hedge::enforce_redirect_proxy_coherence(
                    current_url.as_str(),
                    base_plan,
                    redirect_pinned_proxy,
                    is_idempotent,
                    self.auto_proxy_url.is_some(),
                )
            };
            if self.proxy_url.is_some() {
                let allow_priv = self.allow_private_network.load(Ordering::Relaxed);
                if let crate::client::ssrf::AutoProxyVet::Blocked(msg) =
                    crate::client::ssrf::pre_vet_auto_proxy_host(&current_url, allow_priv).await
                {
                    return Err(NetError::Network(msg));
                }
            } else if !matches!(hop_plan, crate::hedge::HopPlan::Single { via_proxy: false }) {
                let allow_priv = self.allow_private_network.load(Ordering::Relaxed);
                let vet =
                    crate::client::ssrf::pre_vet_auto_proxy_host(&current_url, allow_priv).await;
                hop_plan = crate::client::ssrf::apply_auto_proxy_vet_to_plan(hop_plan, vet)?;
            }
            let (route_client, backup_client, via_proxy) = self.select_hop_clients(hop_plan);
            let mut req = route_client.request(method.clone(), current_url.as_str());
            if !auto_decompress {
                req = req.gzip(false).deflate(false).brotli(false).zstd(false);
            }

            // Override the emulation's hardcoded Linux UA + en-US locale so the
            // advertised identity is internally consistent (UA platform must
            // match sec-ch-ua-platform; Chinese sites expect zh-CN).
            let ua = self.user_agent.read().await.clone();
            let lang = crate::pipeline::effective_accept_language(
                current_url.as_str(),
                via_proxy,
                &self.lang_pinned,
                &self.accept_language,
            )
            .await;
            // The emulation preset bakes its own major into Sec-Ch-Ua (the
            // preset the profile table pins). The fleet UA follows
            // chrome-target — override brands to match the UA, same as the
            // plain client path. Leaving the bake-in is a WAF tell
            // (UA 154 + CH 145), measured on httpbin 2026-10-19.
            let (sec_ch_ua, platform) = crate::client::derive_client_hints(&ua);
            // Request-local scripted headers (the fetch()/XHR hop) win over
            // both the transport defaults and extra_headers — on the first hop
            // only, matching line 920 where `request_headers` are attached only
            // while `redirects.is_empty()`.
            let is_first_hop = redirects.is_empty();
            let request_local = |name: &str| {
                is_first_hop
                    && request_headers
                        .iter()
                        .flat_map(|h| h.keys())
                        .any(|k| k.eq_ignore_ascii_case(name))
            };
            // Owned clone, not a held guard: the guard's block spans
            // `req.send().await` and `resp.bytes().await` below, and one
            // request parked on a dead h2 stream would hold the read lock
            // forever — `scripted_stealth_hop`'s per-hop `set_extra_headers`
            // write then queues, and tokio RwLock fairness parks every later
            // reader behind it: one stalled fetch wedges the whole session
            // (the fxg mcs-beacon shape).
            let extra = self.extra_headers.read().await.clone();
            // Case-insensitive: CDP clients (Puppeteer) send lowercase keys,
            // and RequestBuilder::header APPENDS, so a case-sensitive check
            // emitted duplicate headers (a WAF fingerprint).
            let extra_has = |name: &str| extra.keys().any(|k| k.eq_ignore_ascii_case(name));
            if !request_local("user-agent") && !extra_has("user-agent") {
                req = req.header("User-Agent", &ua);
            }
            // Only set Accept-Language automatically if not overridden in extra_headers.
            if !request_local("accept-language") && !extra_has("accept-language") {
                req = req.header("Accept-Language", &lang);
            }
            // Override Sec-Ch-Ua / Mobile / Platform when not scripted.
            // Some engines (e.g. Google with GSA UA) set platform to "" in
            // extra_headers to suppress it — honour that.
            if !request_local("sec-ch-ua") && !extra_has("sec-ch-ua") {
                req = req.header("Sec-Ch-Ua", &sec_ch_ua);
            }
            if !request_local("sec-ch-ua-mobile") && !extra_has("sec-ch-ua-mobile") {
                req = req.header("Sec-Ch-Ua-Mobile", "?0");
            }
            if !request_local("sec-ch-ua-platform") && !extra_has("sec-ch-ua-platform") {
                req = req.header("Sec-Ch-Ua-Platform", &platform);
            }

            // Fetch-Metadata per resource class: the emulation bakes the
            // navigation triple (document/navigate/none) into every request
            // as transport defaults, so a subresource or scripted fetch that
            // stays silent still advertises a navigation — a WAF tell
            // (#254). Scripted request-local triples win on the first hop;
            // redirect hops fall back to the per-class values, never the
            // emulation's navigation default. `sec-fetch-site` is keyed per
            // hop against the original initiator, like the plain client.
            let metadata = crate::client::metadata::metadata_for(resource_type);
            let scripted_this_hop = |name: &str| redirects.is_empty() && request_local(name);
            if !scripted_this_hop("sec-fetch-dest") {
                req = req.header("sec-fetch-dest", metadata.dest);
            }
            if !scripted_this_hop("sec-fetch-mode") {
                req = req.header("sec-fetch-mode", metadata.mode);
            }
            if !scripted_this_hop("sec-fetch-site") {
                let initiator = effective_initiator.and_then(|s| url::Url::parse(s).ok());
                let sfs = crate::site::sec_fetch_site_for_chain(
                    initiator.as_ref(),
                    &redirects,
                    &current_url,
                );
                req = req.header("sec-fetch-site", sfs);
            }
            if crate::client::metadata::is_navigation(resource_type) {
                // Chrome marks navigations with these two; the emulation
                // ships neither, so a stealth navigation was identifiable
                // by their absence alone.
                if !scripted_this_hop("sec-fetch-user") {
                    req = req.header("sec-fetch-user", "?1");
                }
                if !scripted_this_hop("upgrade-insecure-requests") {
                    req = req.header("upgrade-insecure-requests", "1");
                }
            }
            if !scripted_this_hop("accept") && !extra_has("accept") {
                req = req.header("Accept", metadata.default_accept);
            }

            // Document-initiated subresource requests carry the initiator's
            // Referer — recomputed per hop (a redirect can change the
            // same/cross-origin answer); extra_headers overrides it.
            if let Some(src) = referrer {
                if !request_local("referer") && !extra_has("referer") {
                    if let Ok(source) = url::Url::parse(src) {
                        let ref_value =
                            crate::client::HttpClient::navigation_referrer(&source, &current_url);
                        if !ref_value.is_empty() {
                            req = req.header("Referer", &ref_value);
                        }
                    }
                }
            }

            // SameSite context per hop against the initiator document
            // (initiator_override or referrer); top-level navigations always
            // use navigation SameSite semantics even when a Referer is present.
            let (cookie_ctx, cookie_header) = {
                let initiator = effective_initiator.and_then(|s| url::Url::parse(s).ok());
                let redirect_crossed_site = redirects
                    .iter()
                    .any(|u| !crate::site::is_same_site(u, &current_url));
                let cross_site = redirect_crossed_site
                    || initiator
                        .as_ref()
                        .map(|i| !crate::site::is_same_site(i, &current_url))
                        .unwrap_or(false);
                let ctx = if crate::client::metadata::is_navigation(resource_type) {
                    crate::cookies::SendContext::navigation(
                        cross_site,
                        method == diting_wire::Method::GET || method == diting_wire::Method::HEAD,
                    )
                } else {
                    crate::cookies::SendContext::subresource(cross_site)
                };
                let header = self.cookie_jar.get_cookie_header_for(&current_url, &ctx);
                (ctx, header)
            };
            // CORS subresources (`<script type="module">`, `<script crossorigin>`,
            // `<link rel="stylesheet" crossorigin>`): cross-origin hops carry
            // `Origin`, omitting cookies unless `use-credentials` was requested.
            let parsed_initiator = effective_initiator.and_then(|s| url::Url::parse(s).ok());
            if parsed_initiator
                .as_ref()
                .is_some_and(|i| i.origin() != current_url.origin())
            {
                ever_cross_origin = true;
            }
            let cors_hop = crate::client::metadata::cross_origin_cors_hop(
                resource_type,
                parsed_initiator.as_ref(),
                &current_url,
                tainted_origin,
                ever_cross_origin,
            );
            if let Some((origin, _)) = &cors_hop {
                if !request_local("origin") {
                    req = req.header("Origin", origin);
                }
            }
            let omit_cookies = cors_hop.as_ref().is_some_and(|(_, omit)| *omit);
            if include_cookies && !omit_cookies {
                if let Some(val) = crate::cookies::cookie_header_value(&cookie_header) {
                    req = req.header("Cookie", val);
                }
            }

            let is_nav = crate::client::metadata::is_navigation(resource_type);
            for (k, v) in extra.iter() {
                let Some(wire_k) = crate::client::metadata::extra_header_wire_name(k, is_nav)
                else {
                    continue;
                };
                if redirect_crossed_origin
                    && crate::pipeline::is_cross_origin_sensitive_header(wire_k)
                {
                    continue;
                }
                if (!include_cookies || omit_cookies) && wire_k.eq_ignore_ascii_case("cookie") {
                    continue;
                }
                if !request_local(wire_k) {
                    req = req.header(wire_k, v.as_str());
                }
            }
            // Request-local headers ride the first hop only: they were
            // computed for the hop that failed (Origin, Referer,
            // sec-fetch-site keyed to that origin), and redirect hops are
            // new requests back on the transport's own defaults.
            if let Some(headers) = request_headers.filter(|_| redirects.is_empty()) {
                for (k, v) in headers {
                    req = req.header(k.as_str(), v.as_str());
                }
            }

            // The scripted stealth hop rides here with a method and payload;
            // the plain GET paths pass None for both. Content-Type only on
            // methods that can carry one — a GET advertising a content-type
            // is a WAF tell, and the body drops naturally when a 3xx
            // downgrade sets `body = None` below.
            if method != diting_wire::Method::GET && method != diting_wire::Method::HEAD {
                if let Some(ct) = content_type {
                    if !request_local("content-type") {
                        req = req.header("Content-Type", ct);
                    }
                }
            }
            if let Some(b) = body {
                req = req.body(b.to_vec());
            }

            // Chrome's wire layout (chrome_headers.rs): the preset seeds a
            // plain HeaderMap with no real Chrome order and no
            // accept-encoding, and wreq's decompression layer then appends
            // its own "zstd,gzip,deflate,br" last; navigation/fetch priority
            // also differs (`u=0, i` is only the top-level document).
            if !request_local("accept-encoding") && !extra_has("accept-encoding") {
                req = req.header("Accept-Encoding", crate::chrome_headers::ACCEPT_ENCODING);
            }
            if !request_local("priority") && !extra_has("priority") {
                req = req.header("Priority", crate::chrome_headers::priority(resource_type));
            }
            if method != diting_wire::Method::GET
                && method != diting_wire::Method::HEAD
                && !request_local("content-length")
            {
                req = req.header(
                    "Content-Length",
                    body.map(|b| b.len()).unwrap_or(0).to_string(),
                );
            }
            let orig_order = {
                let navigation = crate::client::metadata::is_navigation(resource_type)
                    || (redirects.is_empty()
                        && request_headers.is_some_and(|h| {
                            h.iter().any(|(k, v)| {
                                k.eq_ignore_ascii_case("sec-fetch-mode")
                                    && v.eq_ignore_ascii_case("navigate")
                            })
                        }));
                let authored = (redirects.is_empty()
                    && request_headers
                        .map(|h| {
                            crate::chrome_headers::has_author_headers(h.keys().map(|k| k.as_str()))
                        })
                        .unwrap_or(false))
                    || crate::chrome_headers::has_author_headers(extra.keys().map(|k| k.as_str()));
                // `accept: */*` is what the browser itself sends when the page
                // set nothing, and the page layer mirrors it into
                // `request_headers`; only a different value is author-set (its
                // slot in Blink's author-header map is what the list models).
                let authored_accept = redirects.is_empty()
                    && request_headers
                        .and_then(|h| h.iter().find(|(k, _)| k.eq_ignore_ascii_case("accept")))
                        .map(|(_, v)| v.trim() != "*/*")
                        .unwrap_or(false);
                let base_order =
                    crate::chrome_headers::header_order(navigation, authored, authored_accept);
                merge_orig_header_order(
                    base_order,
                    request_headers.filter(|_| redirects.is_empty()),
                )
            };
            req = req.orig_headers(orig_order.clone());

            // #97: snapshot the request's header set right before it goes
            // out — everything this code set on the builder (identity,
            // cookies, extra/request-local headers, content-type). The
            // emulation's own transport defaults merge inside wreq's
            // config layer at send time, so they are not part of the
            // snapshot; lowercased like `Response.headers`. try_clone
            // clones the buffered body too — the Vec is cheap next to the
            // request it rides.
            let built_headers = req
                .try_clone()
                .and_then(|b| b.build().ok())
                .map(|r| r.headers().clone());
            let wire_headers = built_headers
                .as_ref()
                .map(crate::pipeline::snapshot_wire_headers)
                .unwrap_or_default();

            // GET/HEAD are idempotent, so hedged dual-path racing / instant
            // cross-leg failover and connection-reset retry apply; non-GET
            // methods send once on the decided leg.
            let resp = if let (Some(backup_client), Some(hdrs)) =
                (backup_client.as_ref(), built_headers.as_ref())
            {
                let backup_lang = crate::pipeline::effective_accept_language(
                    current_url.as_str(),
                    !via_proxy,
                    &self.lang_pinned,
                    &self.accept_language,
                )
                .await;
                let backup_override_lang =
                    !request_local("accept-language") && !extra_has("accept-language");
                let primary_fut = send_get_with_connection_reset_retry(req, &current_url);
                let backup_url = current_url.clone();
                let backup_method = method.clone();
                let make_backup = || {
                    let mut b = backup_client.request(backup_method, backup_url.as_str());
                    if !auto_decompress {
                        b = b.gzip(false).deflate(false).brotli(false).zstd(false);
                    }
                    for (k, v) in hdrs.iter() {
                        if k == diting_wire::header::ACCEPT_LANGUAGE && backup_override_lang {
                            b = b.header(k, &backup_lang);
                        } else {
                            b = b.header(k, v);
                        }
                    }
                    b = b.orig_headers(orig_order.clone());
                    async move { send_get_with_connection_reset_retry(b, &backup_url).await }
                };
                crate::pipeline::run_hedged_hop(
                    &current_url,
                    hop_plan,
                    via_proxy,
                    primary_fut,
                    make_backup,
                )
                .await
            } else if is_idempotent {
                send_get_with_connection_reset_retry(req, &current_url)
                    .await
                    .map(|r| (r, via_proxy))
            } else {
                req.send().await.map(|r| (r, via_proxy))
            };
            let (resp, mut actual_via_proxy) = match resp {
                Ok((resp, actual_via_proxy)) => {
                    crate::progress::mark_response_started();
                    if crate::host_gate::breaker_enabled() {
                        let key = crate::host_gate::gate_key(&current_url);
                        self.host_gate
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .record_success(&key);
                    }
                    (resp, actual_via_proxy)
                }
                Err(e) => {
                    if crate::pipeline::should_retry_connect(
                        &e,
                        connect_retried,
                        backup_client.is_some(),
                        &method,
                    ) {
                        connect_retried = true;
                        tracing::info!(
                            %current_url,
                            "connect-phase failure ({}), one retry after 1s",
                            e
                        );
                        tokio::time::sleep(std::time::Duration::from_millis(1_000)).await;
                        continue;
                    }
                    let kind = crate::classify_transport(&e);
                    if crate::host_gate::breaker_enabled() && !crate::client::is_ssrf_error(&e) {
                        let key = crate::host_gate::gate_key(&current_url);
                        let closed = self
                            .host_gate
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .record_failure(&key, kind.clone());
                        if closed {
                            tracing::warn!(
                                host = %key,
                                "connect-failure circuit closed — host fast-fails for the backoff window"
                            );
                        }
                    }
                    if !redirect_hops.is_empty() {
                        if let Ok(mut slot) = self.last_failed_redirects.lock() {
                            *slot = redirect_hops;
                        }
                    }
                    return Err(crate::pipeline::transport_error(
                        &e,
                        kind,
                        &current_url,
                        self.proxy_url.as_deref(),
                        true,
                    ));
                }
            };

            let mut status = resp.status();
            let mut wire_meta = crate::extract_wire_response_meta(&resp);
            tracing::info!("stealth fetch {} -> status {}", current_url, status);

            crate::pipeline::absorb_set_cookies(
                &self.cookie_jar,
                resp.headers(),
                &current_url,
                &cookie_ctx,
                include_cookies && !omit_cookies,
            );

            let mut response_headers = crate::collect_response_headers(resp.headers());

            if !follow_redirects {
                if matches!(status.as_u16(), 301 | 302 | 303 | 307 | 308)
                    && resp.headers().contains_key(diting_wire::header::LOCATION)
                {
                    return Ok((
                        Response {
                            url: current_url,
                            status: status.as_u16(),
                            headers: response_headers,
                            body: Vec::new(),
                            redirected_from: redirects,
                            redirect_hops,
                            request_headers: wire_headers,
                            from_cache: false,
                            via_proxy: actual_via_proxy,
                        },
                        wire_meta,
                    ));
                }
            } else if let Some(redirect) = crate::pipeline::resolve_redirect(
                status,
                resp.headers(),
                &current_url,
                self.allow_private_network.load(Ordering::Relaxed),
                &mut redirects,
                &mut redirect_hops,
            )? {
                if let Some(hop) = redirect_hops.last_mut() {
                    hop.request_method = Some(method.as_str().to_string());
                    hop.request_headers = Some(wire_headers.clone());
                    hop.request_post_data = body
                        .filter(|b| !b.is_empty())
                        .map(|b| String::from_utf8_lossy(b).into_owned());
                }
                tracing::info!("stealth redirect {} -> {}", current_url, redirect.next_url);
                redirect_pinned_proxy |= actual_via_proxy;
                if current_url.origin() != redirect.next_url.origin() {
                    redirect_crossed_origin = true;
                }
                if current_url.origin() != redirect.next_url.origin()
                    && parsed_initiator
                        .as_ref()
                        .is_some_and(|i| i.origin() != current_url.origin())
                {
                    tainted_origin = true;
                }
                current_url = redirect.next_url;
                if redirect.downgrade_to_get {
                    method = diting_wire::Method::GET;
                    body = None;
                    content_type = None;
                }
                continue;
            }

            let backup_body_plan = if !via_proxy && is_idempotent {
                if let (Some(backup_client), Some(hdrs)) =
                    (backup_client.as_ref(), built_headers.as_ref())
                {
                    let backup_lang = crate::pipeline::effective_accept_language(
                        current_url.as_str(),
                        true,
                        &self.lang_pinned,
                        &self.accept_language,
                    )
                    .await;
                    let backup_override_lang =
                        !request_local("accept-language") && !extra_has("accept-language");
                    let b_url = current_url.clone();
                    let b_method = method.clone();
                    let b_hdrs = hdrs.clone();
                    let b_orig = orig_order.clone();
                    Some(move || async move {
                        let t0 = std::time::Instant::now();
                        let mut b = backup_client.request(b_method, b_url.as_str());
                        if !auto_decompress {
                            b = b.gzip(false).deflate(false).brotli(false).zstd(false);
                        }
                        for (k, v) in b_hdrs.iter() {
                            if k == diting_wire::header::ACCEPT_LANGUAGE && backup_override_lang {
                                b = b.header(k, &backup_lang);
                            } else {
                                b = b.header(k, v);
                            }
                        }
                        b = b.orig_headers(b_orig);
                        let br = send_get_with_connection_reset_retry(b, &b_url)
                            .await
                            .map_err(crate::pipeline::BodyReadError::Transport)?;
                        let bs = br.status();
                        let bh = crate::collect_response_headers(br.headers());
                        let bb = crate::pipeline::read_response_body_capped(
                            br,
                            crate::pipeline::response_body_byte_limit(),
                        )
                        .await?;
                        let b_ms = t0.elapsed().as_millis().min(u32::MAX as u128) as u32;
                        Ok((bs, bh, bb, b_ms))
                    })
                } else {
                    None
                }
            } else {
                None
            };

            let body = match crate::pipeline::read_hedged_direct_body(
                &current_url,
                hop_plan,
                via_proxy,
                self.auto_proxy_url.is_some(),
                resp,
                backup_body_plan,
            )
            .await
            {
                Ok((bytes, Some((b_status, b_headers)))) => {
                    status = b_status;
                    response_headers = b_headers;
                    actual_via_proxy = true;
                    bytes
                }
                Ok((bytes, None)) => bytes,
                Err(crate::pipeline::BodyReadError::TooLarge { limit }) => {
                    return Err(NetError::Network(format!(
                        "Response body exceeded maximum allowed size ({limit} bytes)"
                    )));
                }
                Err(crate::pipeline::BodyReadError::ExcessiveContentEncoding { layers, max }) => {
                    return Err(NetError::Network(format!(
                        "Response Content-Encoding exceeded maximum allowed layers ({layers} > {max})"
                    )));
                }
                Err(crate::pipeline::BodyReadError::Transport(e))
                    if e.is_timeout()
                        && !body_read_retried
                        && matches!(
                            method,
                            diting_wire::Method::GET | diting_wire::Method::HEAD
                        ) =>
                {
                    body_read_retried = true;
                    tracing::debug!(%current_url, "retrying GET after body read timeout");
                    continue;
                }
                Err(crate::pipeline::BodyReadError::Transport(e)) => {
                    return Err(NetError::Transport {
                        kind: crate::classify_transport(&e),
                        message: format!("Failed to read body: {}", e),
                    });
                }
            };

            if !auto_decompress {
                wire_meta.encoded_body_size = Some(body.len());
            }

            return Ok((
                Response {
                    url: current_url,
                    status: status.as_u16(),
                    headers: response_headers,
                    body,
                    redirected_from: redirects,
                    redirect_hops,
                    request_headers: wire_headers,
                    from_cache: false,
                    via_proxy: actual_via_proxy,
                },
                wire_meta,
            ));
        }

        Err(NetError::TooManyRedirects(url.to_string()))
    }

    pub async fn set_extra_headers(&self, headers: HashMap<String, String>) {
        *self.extra_headers.write().await = headers;
    }

    pub async fn set_user_agent(&self, ua: &str) {
        *self.user_agent.write().await = ua.to_string();
    }

    pub async fn set_accept_language(&self, lang: &str) {
        *self.accept_language.write().await = lang.to_string();
        // An explicit setter pins the language on both routes.
        self.lang_pinned
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }

    /// Put the language back the way the caller found it: the string and
    /// the pin move together, so a client that followed its route follows
    /// it again.
    pub async fn restore_accept_language(&self, lang: &str, pinned: bool) {
        *self.accept_language.write().await = lang.to_string();
        self.lang_pinned
            .store(pinned, std::sync::atomic::Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod pool_tests {
    use super::*;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    fn pool_count_for(
        route: &StealthPoolRoute,
        os: diting_profiles::Platform,
        emulation: diting_profiles::Profile,
    ) -> usize {
        let pools = STEALTH_POOLS.lock().unwrap_or_else(|p| p.into_inner());
        pools
            .entries
            .keys()
            .filter(|k| &k.route == route && k.os == os && k.emulation == emulation)
            .count()
    }

    #[test]
    fn direct_client_pools_by_ssrf_posture_and_fresh_stays_unpooled() {
        let _guard = crate::POOL_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let os = diting_profiles::Platform::IOS;
        let emu = diting_profiles::Profile::Firefox133;
        let route_strict = StealthPoolRoute::Direct {
            allow_private_network: false,
        };
        let route_priv = StealthPoolRoute::Direct {
            allow_private_network: true,
        };

        let c1 = StealthHttpClient::with_proxy_and_emulation(
            Arc::new(CookieJar::new()),
            None,
            Some(os),
            emu,
        );
        let c2 = StealthHttpClient::with_proxy_and_emulation(
            Arc::new(CookieJar::new()),
            None,
            Some(os),
            emu,
        );
        let _ = c1.resolve_direct_client();
        let _ = c2.resolve_direct_client();
        assert_eq!(
            pool_count_for(&route_strict, os, emu),
            1,
            "two pooled sessions with identical profile must reuse one STEALTH_POOLS entry"
        );
        assert_eq!(
            pool_count_for(&route_priv, os, emu),
            0,
            "strict sessions must not populate allow_private_network=true slot"
        );

        // Flipping allow_private_network post-construction routes into its own
        // isolated pool entry without bleeding into the strict slot.
        c2.allow_private_network.store(true, Ordering::Relaxed);
        let _ = c2.resolve_direct_client();
        assert_eq!(pool_count_for(&route_priv, os, emu), 1);
        assert_eq!(pool_count_for(&route_strict, os, emu), 1);

        // Isolated `_fresh` clients must never enter `STEALTH_POOLS`.
        let fresh_os = diting_profiles::Platform::Android;
        let fresh_emu = diting_profiles::Profile::Safari17_5;
        let fresh = StealthHttpClient::with_proxy_and_emulation_fresh(
            Arc::new(CookieJar::new()),
            None,
            Some(fresh_os),
            fresh_emu,
        );
        let _ = fresh.resolve_direct_client();
        assert_eq!(
            pool_count_for(&route_strict, fresh_os, fresh_emu),
            0,
            "with_proxy_and_emulation_fresh must stay unpooled"
        );
    }

    #[allow(clippy::await_holding_lock)] // serializes process-global STEALTH_POOLS flush test
    #[tokio::test]
    async fn flush_idle_pools_clears_stealth_direct_entry_and_rebuilds_on_next_request() {
        let _guard = crate::POOL_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let mut buf = [0u8; 1024];
                    let _ = sock.read(&mut buf).await;
                    let _ = sock
                        .write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                        )
                        .await;
                });
            }
        });

        let os = diting_profiles::Platform::IOS;
        let emu = diting_profiles::Profile::Safari18;
        let route_priv = StealthPoolRoute::Direct {
            allow_private_network: true,
        };
        let url = Url::parse(&format!("http://127.0.0.1:{port}/ping")).unwrap();

        let c1 = StealthHttpClient::with_proxy_and_emulation(
            Arc::new(CookieJar::new()),
            None,
            Some(os),
            emu,
        );
        c1.allow_private_network.store(true, Ordering::Relaxed);
        let r1 = c1.fetch(&url).await.expect("initial direct fetch");
        assert_eq!(r1.status, 200);
        assert_eq!(r1.body, b"ok");
        assert_eq!(pool_count_for(&route_priv, os, emu), 1);

        // Flushing idle pools drops the cached stealth client entry.
        crate::flush_idle_pools();
        assert_eq!(
            pool_count_for(&route_priv, os, emu),
            0,
            "flush_idle_pools must clear STEALTH_POOLS"
        );

        // Existing and fresh pooled clients transparently rebuild on the next request.
        let r2 = c1.fetch(&url).await.expect("post-flush direct fetch");
        assert_eq!(r2.status, 200);
        assert_eq!(r2.body, b"ok");
        assert_eq!(pool_count_for(&route_priv, os, emu), 1);

        let c2 = StealthHttpClient::with_proxy_and_emulation(
            Arc::new(CookieJar::new()),
            None,
            Some(os),
            emu,
        );
        c2.allow_private_network.store(true, Ordering::Relaxed);
        let r3 = c2.fetch(&url).await.expect("second session direct fetch");
        assert_eq!(r3.status, 200);
        assert_eq!(r3.body, b"ok");
        assert_eq!(pool_count_for(&route_priv, os, emu), 1);

        server.abort();
    }

    #[test]
    fn stealth_pools_isolate_separate_current_thread_runtimes_and_flush_on_exit() {
        let _guard = crate::POOL_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let os = diting_profiles::Platform::MacOS;
        let emu = diting_profiles::Profile::Chrome136;
        let route = StealthPoolRoute::Direct {
            allow_private_network: true,
        };
        crate::flush_idle_pools();

        let rt1 = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let rt2 = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let id1 = rt1.handle().id();
        let id2 = rt2.handle().id();
        assert_ne!(id1, id2);

        rt1.block_on(async {
            let c1 = StealthHttpClient::with_proxy_and_emulation(
                Arc::new(CookieJar::new()),
                None,
                Some(os),
                emu,
            );
            c1.allow_private_network.store(true, Ordering::Relaxed);
            let _ = c1.resolve_direct_client();
            // Second session on the SAME worker runtime reuses the same slot.
            let c1b = StealthHttpClient::with_proxy_and_emulation(
                Arc::new(CookieJar::new()),
                None,
                Some(os),
                emu,
            );
            c1b.allow_private_network.store(true, Ordering::Relaxed);
            let _ = c1b.resolve_direct_client();
        });
        assert_eq!(pool_count_for(&route, os, emu), 1);

        // Separate worker runtime gets its own isolated pool entry (never
        // inheriting rt1's H2 connection drivers).
        rt2.block_on(async {
            let c2 = StealthHttpClient::with_proxy_and_emulation(
                Arc::new(CookieJar::new()),
                None,
                Some(os),
                emu,
            );
            c2.allow_private_network.store(true, Ordering::Relaxed);
            let _ = c2.resolve_direct_client();
        });
        assert_eq!(
            pool_count_for(&route, os, emu),
            2,
            "separate current_thread runtimes must not share a STEALTH_POOLS entry"
        );

        // Shutting down rt1 flushes only rt1's pool entry while rt2 stays intact.
        crate::flush_runtime_pools(id1);
        drop(rt1);
        assert_eq!(pool_count_for(&route, os, emu), 1);

        // rt2's pool entry still serves live HTTP traffic after rt1 is gone.
        rt2.block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let srv = tokio::spawn(async move {
                if let Ok((mut sock, _)) = listener.accept().await {
                    let mut buf = [0u8; 1024];
                    let _ = sock.read(&mut buf).await;
                    let _ = sock
                        .write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                        )
                        .await;
                }
            });
            let c2 = StealthHttpClient::with_proxy_and_emulation(
                Arc::new(CookieJar::new()),
                None,
                Some(os),
                emu,
            );
            c2.allow_private_network.store(true, Ordering::Relaxed);
            let url = Url::parse(&format!("http://127.0.0.1:{port}/rt2")).unwrap();
            let resp = c2.fetch(&url).await.expect("rt2 fetch after rt1 exit");
            assert_eq!(resp.status, 200);
            assert_eq!(resp.body, b"ok");
            srv.abort();
        });

        crate::flush_runtime_pools(id2);
        drop(rt2);
        assert_eq!(pool_count_for(&route, os, emu), 0);
    }

    #[test]
    fn wave_a7_default_stealth_os_matches_default_ua() {
        // When DITING_UA is unset/empty, standalone Stealth TLS OS must align
        // with `UA_DEFAULT` (macOS) rather than silently falling back to Linux.
        let default_ua = diting_env::chrome_target::UA_DEFAULT;
        assert_eq!(
            emulation_os_for_ua(default_ua),
            diting_profiles::Platform::MacOS
        );
        let prev = std::env::var_os("DITING_UA");
        std::env::remove_var("DITING_UA");
        let resolved = wreq_client_profile::effective_env_ua();
        if let Some(v) = prev {
            std::env::set_var("DITING_UA", v);
        }
        assert_eq!(resolved, default_ua);
        assert_eq!(
            emulation_os_for_ua(&resolved),
            diting_profiles::Platform::MacOS
        );
    }
}
