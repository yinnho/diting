//! Unified process-global `diting_wire::Client` pool & builder recipe.
//!
//! Single source of truth replacing `STEALTH_POOLS`, `shared_pool::POOLS`,
//! `FETCH_CLIENT_CACHE`, and `search/mod.rs::POOL`:
//! - Every pooled client is keyed by its full wire identity (`route`, `tls`,
//!   `timeouts`, `tls_verify`, `SSL_CERT_FILE`, `SSL_CERT_DIR`, and owning
//!   `tokio::runtime::Id`) so separate `current_thread` isolate/worker runtimes
//!   never share Hyper HTTP/2 drivers.
//! - Every proxied client validates and normalizes its proxy via
//!   [`super::routing::validated_proxy`] (upgrading `socks5://` → `socks5h://`
//!   and `socks4://` → `socks4a://` so DNS never leaks locally).
//! - Every direct client carries [`super::ssrf::SsrfGuardResolver`].
//! - [`flush_idle_pools`] and [`flush_runtime_pools`] tear down every pooled
//!   client across stealth, plain, JS fetch, and search in one place.

use std::collections::{HashMap, VecDeque};
use std::ffi::OsString;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use diting_wire::redirect::Policy;
use diting_wire::tls::session::{Key as TlsSessionKey, TlsSession, TlsSessionCache};
use diting_wire::tls::TlsVersion;
use diting_wire::Client;

/// Route dimension of a pooled wire client: proxied vs direct with SSRF posture.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ClientPoolRoute {
    /// Route all traffic through this upstream proxy URL (normalized via
    /// `validated_proxy` to upgrade `socks5`/`socks4` to remote DNS).
    Proxied(String),
    /// Direct connection protected by `SsrfGuardResolver`.
    Direct { allow_private_network: bool },
}

/// TLS / HTTP2 fingerprint profile baked into a pooled wire client.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ClientTlsProfile {
    /// Stock BoringSSL TLS without Chrome emulation headers/presets.
    Plain,
    /// Chrome target handshake preset (`chrome_client_builder`).
    ChromeDefault,
    /// Explicit `diting_profiles` browser + OS emulation (`StealthHttpClient`).
    Emulated {
        profile: diting_profiles::Profile,
        platform: diting_profiles::Platform,
    },
}

/// Timeout posture baked into a pooled wire client.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ClientTimeouts {
    /// Browser streaming semantics (#49): per-chunk `read_timeout` +
    /// `connect_timeout`, no total duration cap.
    Stream { connect_secs: u64, read_ms: u64 },
    /// One-shot bounded total timeout (e.g. search engine queries).
    Total { total_secs: u64 },
}

/// Caller-supplied specification for acquiring or building a wire client.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ClientPoolSpec {
    pub route: ClientPoolRoute,
    pub tls: ClientTlsProfile,
    pub timeouts: ClientTimeouts,
    pub tls_verify: bool,
    /// BrowserContext / session isolation partition key (`0` = stateless
    /// process-wide callers like `/search` and `robots.txt`; non-zero =
    /// `CookieJar::isolation_id()` so distinct contexts never share TCP/H2
    /// connections or TLS session tickets).
    pub isolation_id: u64,
}

impl ClientPoolSpec {
    pub fn stream(
        route: ClientPoolRoute,
        tls: ClientTlsProfile,
        connect_secs: u64,
        read_ms: u64,
    ) -> Self {
        Self {
            route,
            tls,
            timeouts: ClientTimeouts::Stream {
                connect_secs,
                read_ms,
            },
            tls_verify: true,
            isolation_id: 0,
        }
    }

    pub fn total(route: ClientPoolRoute, tls: ClientTlsProfile, total_secs: u64) -> Self {
        Self {
            route,
            tls,
            timeouts: ClientTimeouts::Total { total_secs },
            tls_verify: true,
            isolation_id: 0,
        }
    }

    pub fn with_isolation_id(mut self, isolation_id: u64) -> Self {
        self.isolation_id = isolation_id;
        self
    }
}

/// Full identity key in [`CLIENT_POOL`], including ambient custom CA env vars
/// and the calling Tokio runtime ID.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ClientPoolKey {
    pub spec: ClientPoolSpec,
    pub ssl_cert_file: Option<OsString>,
    pub ssl_cert_dir: Option<OsString>,
    pub runtime_id: Option<tokio::runtime::Id>,
}

impl ClientPoolKey {
    fn from_spec(spec: ClientPoolSpec) -> Self {
        let (ssl_cert_file, ssl_cert_dir) = diting_env::env_knobs::ssl_cert_overrides();
        Self {
            spec,
            ssl_cert_file,
            ssl_cert_dir,
            runtime_id: tokio::runtime::Handle::try_current().ok().map(|h| h.id()),
        }
    }
}

struct ClientPoolCache {
    entries: HashMap<ClientPoolKey, (Arc<Client>, u64)>,
    clock: u64,
}

impl ClientPoolCache {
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

    fn get_touch(&mut self, key: &ClientPoolKey) -> Option<Arc<Client>> {
        let tick = self.next_tick();
        if let Some((client, last_used)) = self.entries.get_mut(key) {
            *last_used = tick;
            return Some(Arc::clone(client));
        }
        None
    }

    fn insert_lru(&mut self, key: ClientPoolKey, client: Arc<Client>, max: usize) {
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

const MAX_POOLED_CLIENTS: usize = 128;

static CLIENT_POOL: LazyLock<Mutex<ClientPoolCache>> =
    LazyLock::new(|| Mutex::new(ClientPoolCache::new()));

/// Per-`Client` bounded TLS session cache: limits BOTH tickets per host AND
/// total cached hosts so long-running crawlers cannot leak BoringSSL
/// `SSL_SESSION` structs unboundedly, while keeping sessions strictly
/// partitioned per pooled client `(isolation_id, route, tls_profile,
/// tls_verify, ssl_cert_file, ssl_cert_dir, runtime_id)` and freeing them
/// completely when `flush_idle_pools()` drops the owning `Client`.
struct BoundedTlsSessionCache {
    inner: Mutex<BoundedTlsInner>,
    per_host_cap: usize,
    max_hosts: usize,
}

struct BoundedTlsInner {
    hosts: HashMap<TlsSessionKey, (VecDeque<TlsSession>, u64)>,
    clock: u64,
}

impl BoundedTlsSessionCache {
    fn new(per_host_cap: usize, max_hosts: usize) -> Self {
        Self {
            inner: Mutex::new(BoundedTlsInner {
                hosts: HashMap::new(),
                clock: 0,
            }),
            per_host_cap: per_host_cap.max(1),
            max_hosts: max_hosts.max(1),
        }
    }
}

impl TlsSessionCache for BoundedTlsSessionCache {
    fn put(&self, key: TlsSessionKey, session: TlsSession) {
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        inner.clock = inner.clock.wrapping_add(1);
        let tick = inner.clock;
        if !inner.hosts.contains_key(&key) && inner.hosts.len() >= self.max_hosts {
            if let Some(evict) = inner
                .hosts
                .iter()
                .min_by_key(|(_, (_, ts))| *ts)
                .map(|(k, _)| k.clone())
            {
                inner.hosts.remove(&evict);
            }
        }
        let (queue, last_used) = inner
            .hosts
            .entry(key)
            .or_insert_with(|| (VecDeque::new(), tick));
        *last_used = tick;
        while queue.len() >= self.per_host_cap {
            queue.pop_front();
        }
        queue.push_back(session);
    }

    fn pop(&self, key: &TlsSessionKey) -> Option<TlsSession> {
        let mut inner = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        inner.clock = inner.clock.wrapping_add(1);
        let tick = inner.clock;
        let (session, remove_empty) = {
            let (queue, last_used) = inner.hosts.get_mut(key)?;
            *last_used = tick;
            let front = queue.front()?.clone();
            // RFC 8446 §C.4: TLS 1.3 tickets are single-use to prevent tracking
            // correlation across concurrent handshakes; TLS 1.2 sessions remain
            // reusable until evicted.
            if front.protocol_version() == TlsVersion::TLS_1_3 {
                let s = queue.pop_front()?;
                (s, queue.is_empty())
            } else {
                (front, false)
            }
        };
        if remove_empty {
            inner.hosts.remove(key);
        }
        Some(session)
    }
}

/// Whether plain `HttpClient` wire legs route through the unified pool
/// (default `true`, partitioned by `CookieJar::isolation_id()`; opt out with
/// `DITING_SHARED_POOL=0`).
pub fn shared_plain_pool_enabled() -> bool {
    diting_env::env_knobs::parse_env_bool(std::env::var("DITING_SHARED_POOL").ok().as_deref(), true)
}

/// Drop all cached `diting_wire::Client` entries across every profile (stealth,
/// plain shared, JS fetch, and search), releasing BoringSSL `SSL_CTX`s, TLS
/// session caches, and H2 pools. Subsequent requests rebuild lazily on demand.
pub(crate) fn flush_idle_pools() {
    let mut pools = CLIENT_POOL.lock().unwrap_or_else(|p| p.into_inner());
    pools.entries.clear();
    pools.entries.shrink_to_fit();
}

/// Drop cached `diting_wire::Client` entries owned by `runtime_id` before that
/// Tokio runtime exits so Hyper H2 drivers and BoringSSL contexts release
/// immediately without disturbing sibling runtimes.
pub(crate) fn flush_runtime_pools(runtime_id: tokio::runtime::Id) {
    let mut pools = CLIENT_POOL.lock().unwrap_or_else(|p| p.into_inner());
    pools
        .entries
        .retain(|k, _| k.runtime_id != Some(runtime_id));
    if pools.entries.is_empty() {
        pools.entries.shrink_to_fit();
    }
}

/// Single `diting_wire::ClientBuilder` recipe shared by all pooled and unpooled
/// clients in the workspace.
fn build_client_inner(
    spec: &ClientPoolSpec,
    strict_proxy: bool,
    ssrf_flag_override: Option<Arc<AtomicBool>>,
) -> Result<Client, String> {
    let mut builder = match spec.tls {
        ClientTlsProfile::Plain => super::client_builder_no_env_proxy(),
        ClientTlsProfile::ChromeDefault => crate::chrome_client_builder(),
        ClientTlsProfile::Emulated { profile, platform } => {
            let emulation_opts = diting_profiles::Emulation::builder()
                .profile(profile)
                .platform(platform)
                .build();
            super::client_builder_no_env_proxy().emulation(emulation_opts)
        }
    };

    builder = builder
        .redirect(Policy::none())
        .http1_options(
            diting_wire::http1::Http1Options::builder()
                .allow_obsolete_multiline_headers_in_responses(true)
                .ignore_invalid_headers_in_responses(true)
                .build(),
        )
        .pool_idle_timeout(Duration::from_secs(20))
        .pool_max_idle_per_host(8)
        .pool_max_size(128)
        .tcp_keepalive(Duration::from_secs(30));

    // Attach a bounded per-Client TLS session cache ONLY when certificate
    // verification is enabled so unverified sessions can never be resumed via
    // PSK and tickets stay partitioned by `(isolation_id, route, tls_profile,
    // CA roots, runtime_id)`.
    if spec.tls_verify {
        builder = builder.tls_session_cache(Arc::new(BoundedTlsSessionCache::new(16, 256)));
    }

    builder = match spec.timeouts {
        ClientTimeouts::Stream {
            connect_secs,
            read_ms,
        } => builder
            .connect_timeout(Duration::from_secs(connect_secs))
            .read_timeout(Duration::from_millis(read_ms)),
        ClientTimeouts::Total { total_secs } => builder.timeout(Duration::from_secs(total_secs)),
    };

    if !spec.tls_verify {
        builder = builder.tls_cert_verification(false);
    }

    match &spec.route {
        ClientPoolRoute::Proxied(raw_proxy) => match super::routing::validated_proxy(raw_proxy) {
            Ok(proxy) => {
                builder = builder.proxy(proxy);
            }
            Err(err) if strict_proxy => {
                return Err(format!("Invalid proxy configuration ({err})"));
            }
            Err(err) => {
                tracing::warn!(
                    "pool: proxy '{}' ignored ({}); falling back to SSRF-guarded direct client",
                    crate::pipeline::redact_proxy_url(raw_proxy),
                    err
                );
                let flag = ssrf_flag_override.unwrap_or_else(|| Arc::new(AtomicBool::new(false)));
                builder = builder.dns_resolver(Arc::new(super::ssrf::SsrfGuardResolver::new(flag)));
            }
        },
        ClientPoolRoute::Direct {
            allow_private_network,
        } => {
            let flag = ssrf_flag_override
                .unwrap_or_else(|| Arc::new(AtomicBool::new(*allow_private_network)));
            builder = builder.dns_resolver(Arc::new(super::ssrf::SsrfGuardResolver::new(flag)));
        }
    }

    builder
        .build()
        .map_err(|e| format!("failed to build HTTP client: {e}"))
}

/// Build an isolated unpooled client (for `_fresh` single-use runtimes that
/// must never share H2 drivers or enter [`CLIENT_POOL`]).
pub fn build_unpooled_with_ssrf_flag(
    spec: ClientPoolSpec,
    ssrf_flag: Option<Arc<AtomicBool>>,
) -> Client {
    build_client_inner(&spec, false, ssrf_flag).expect("failed to build unpooled HTTP client")
}

/// Acquire a pooled client for `spec`, returning an error on invalid proxy URLs
/// (used by JS `fetch()` / XHR / module loader where bad proxy specs must error).
pub fn get_or_build_strict(spec: ClientPoolSpec) -> Result<Arc<Client>, String> {
    let key = ClientPoolKey::from_spec(spec);
    {
        let mut pools = CLIENT_POOL.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(existing) = pools.get_touch(&key) {
            return Ok(existing);
        }
    }
    // Build outside the mutex so BoringSSL/connector initialization never
    // blocks concurrent lookups on other specs.
    let built = Arc::new(build_client_inner(&key.spec, true, None)?);
    let mut pools = CLIENT_POOL.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(existing) = pools.get_touch(&key) {
        return Ok(existing);
    }
    pools.insert_lru(key, Arc::clone(&built), MAX_POOLED_CLIENTS);
    Ok(built)
}

/// Acquire a pooled client for `spec`, warning and falling back to an
/// SSRF-guarded direct client if a configured proxy URL is invalid (used by
/// `StealthHttpClient`, `HttpClient` shared pool, and `/search`).
pub fn get_or_build_with_fallback(spec: ClientPoolSpec) -> Arc<Client> {
    let key = ClientPoolKey::from_spec(spec);
    {
        let mut pools = CLIENT_POOL.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(existing) = pools.get_touch(&key) {
            return existing;
        }
    }
    let built = Arc::new(
        build_client_inner(&key.spec, false, None).expect("failed to build pooled HTTP client"),
    );
    let mut pools = CLIENT_POOL.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(existing) = pools.get_touch(&key) {
        return existing;
    }
    pools.insert_lru(key, Arc::clone(&built), MAX_POOLED_CLIENTS);
    built
}

#[cfg(test)]
pub(crate) fn count_matching(pred: impl Fn(&ClientPoolKey) -> bool) -> usize {
    let pools = CLIENT_POOL.lock().unwrap_or_else(|p| p.into_inner());
    pools.entries.keys().filter(|k| pred(k)).count()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_spec_reuses_one_client_and_flush_evicts() {
        let _guard = crate::POOL_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        crate::flush_idle_pools();
        let spec = ClientPoolSpec::stream(
            ClientPoolRoute::Proxied("socks5://127.0.0.1:19991".into()),
            ClientTlsProfile::Plain,
            10,
            30_000,
        );
        let a = get_or_build_strict(spec.clone()).expect("builds");
        let b = get_or_build_strict(spec.clone()).expect("reuses");
        assert!(Arc::ptr_eq(&a, &b));
        assert_eq!(count_matching(|k| k.spec == spec), 1);

        crate::flush_idle_pools();
        assert_eq!(count_matching(|k| k.spec == spec), 0);
    }

    #[test]
    fn strict_rejects_bad_proxy_scheme() {
        let spec = ClientPoolSpec::stream(
            ClientPoolRoute::Proxied("ftp://127.0.0.1:21".into()),
            ClientTlsProfile::Plain,
            10,
            30_000,
        );
        assert!(get_or_build_strict(spec).is_err());
    }

    #[test]
    fn lru_evicts_coldest_entry() {
        let mut cache = ClientPoolCache::new();
        let mk = |port: u16| {
            ClientPoolKey::from_spec(ClientPoolSpec::stream(
                ClientPoolRoute::Proxied(format!("socks5://127.0.0.1:{port}")),
                ClientTlsProfile::Plain,
                10,
                30_000,
            ))
        };
        let (k1, k2, k3) = (mk(1001), mk(1002), mk(1003));
        let c1 = Arc::new(build_client_inner(&k1.spec, true, None).unwrap());
        let c2 = Arc::new(build_client_inner(&k2.spec, true, None).unwrap());
        let c3 = Arc::new(build_client_inner(&k3.spec, true, None).unwrap());
        cache.insert_lru(k1.clone(), c1, 2);
        cache.insert_lru(k2.clone(), c2, 2);
        assert!(cache.get_touch(&k1).is_some());
        cache.insert_lru(k3.clone(), c3, 2);
        assert!(cache.entries.contains_key(&k1), "hot k1 must survive");
        assert!(!cache.entries.contains_key(&k2), "cold k2 must be evicted");
        assert!(cache.entries.contains_key(&k3));
    }

    #[test]
    fn runtime_flush_isolates_search_and_fetch_clients() {
        let _guard = crate::POOL_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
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
        let spec = ClientPoolSpec::total(
            ClientPoolRoute::Direct {
                allow_private_network: false,
            },
            ClientTlsProfile::ChromeDefault,
            12,
        );
        rt1.block_on(async {
            let _ = get_or_build_with_fallback(spec.clone());
        });
        rt2.block_on(async {
            let _ = get_or_build_with_fallback(spec.clone());
        });
        assert_eq!(count_matching(|k| k.spec == spec), 2);
        crate::flush_runtime_pools(id1);
        assert_eq!(count_matching(|k| k.spec == spec), 1);
        crate::flush_runtime_pools(id2);
        assert_eq!(count_matching(|k| k.spec == spec), 0);
    }

    #[test]
    fn distinct_isolation_ids_partition_client_pool() {
        let _guard = crate::POOL_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        crate::flush_idle_pools();
        let jar1 = crate::CookieJar::new();
        let jar2 = crate::CookieJar::new();
        assert_ne!(jar1.isolation_id(), 0);
        assert_ne!(jar1.isolation_id(), jar2.isolation_id());

        let base = ClientPoolSpec::stream(
            ClientPoolRoute::Direct {
                allow_private_network: false,
            },
            ClientTlsProfile::ChromeDefault,
            10,
            30_000,
        );
        let s1 = base.clone().with_isolation_id(jar1.isolation_id());
        let s2 = base.with_isolation_id(jar2.isolation_id());

        let c1a = get_or_build_strict(s1.clone()).expect("ctx 1 builds");
        let c1b = get_or_build_strict(s1.clone()).expect("ctx 1 reuses");
        let c2 = get_or_build_strict(s2.clone()).expect("ctx 2 builds");
        assert!(Arc::ptr_eq(&c1a, &c1b));
        assert!(
            !Arc::ptr_eq(&c1a, &c2),
            "separate BrowserContexts must not share pooled Client or TLS ticket cache"
        );
        assert_eq!(count_matching(|k| k.spec == s1 || k.spec == s2), 2);
        crate::flush_idle_pools();
        assert_eq!(count_matching(|k| k.spec == s1 || k.spec == s2), 0);
    }
}
