//! Shared plain-client cache + builder (god-file ratchet split from mod.rs).

// op_fetch_url backs JS-level `fetch()` and XHR. Pre-#139 it used a
// process-wide `OnceLock<Client>` initialised with no proxy, so
// every JS network call bypassed the configured upstream proxy. We now
// build a client per request, threading whatever `proxy_url` the page's
// HttpClient was configured with.
//
// The per-request build cost is negligible (≪1ms) compared with the actual
// network round-trip; the simplification is worth not having to invalidate
// a cache when the proxy is reconfigured between fetches.
//
// Process-wide cache keyed by proxy URL. Previously we built a fresh
// client on every op_fetch_url call (every JS fetch(), XHR,
// dynamic script load). Each build re-initialised TLS roots and a
// fresh connection pool with zero reuse, costing ~5ms per fetch on top
// of any real network work. On an asset-heavy page with 30+ subresources
// that adds ~150ms of pure waste. With the cache, the first fetch on a
// given proxy pays the build cost once and every subsequent fetch reuses
// the same connection pool.
const MAX_FETCH_CLIENTS: usize = 64;

type FetchClientKey = (Option<tokio::runtime::Id>, String, bool);

pub(super) struct BoundedClientCache<V> {
    clients: std::collections::HashMap<FetchClientKey, V>,
    order: std::collections::VecDeque<FetchClientKey>,
    max_entries: usize,
}

impl<V> BoundedClientCache<V> {
    fn new(max_entries: usize) -> Self {
        Self {
            clients: std::collections::HashMap::new(),
            order: std::collections::VecDeque::new(),
            max_entries,
        }
    }

    fn get(&self, key: &FetchClientKey) -> Option<&V> {
        self.clients.get(key)
    }

    fn insert(&mut self, key: FetchClientKey, val: V) {
        if self.max_entries == 0 || self.clients.contains_key(&key) {
            return;
        }
        while self.clients.len() >= self.max_entries {
            let evicted_key = self
                .order
                .pop_front()
                .or_else(|| self.clients.keys().next().cloned());
            let Some(k) = evicted_key else {
                break;
            };
            self.clients.remove(&k);
        }
        self.clients.insert(key.clone(), val);
        self.order.push_back(key);
    }

    fn retain_not_runtime(&mut self, runtime_id: tokio::runtime::Id) {
        self.clients
            .retain(|(rid, _, _), _| *rid != Some(runtime_id));
        self.order.retain(|(rid, _, _)| *rid != Some(runtime_id));
        if self.clients.is_empty() {
            self.clients.shrink_to_fit();
            self.order.shrink_to_fit();
        }
    }

    fn clear(&mut self) {
        self.clients.clear();
        self.clients.shrink_to_fit();
        self.order.clear();
        self.order.shrink_to_fit();
    }
}

pub(super) static FETCH_CLIENT_CACHE: std::sync::OnceLock<
    std::sync::RwLock<BoundedClientCache<diting_net::wire::Client>>,
> = std::sync::OnceLock::new();

/// Drop all pooled HTTP clients from `FETCH_CLIENT_CACHE` when the process has
/// no active sessions. Future fetches rebuild their pool lazily on demand.
pub(crate) fn clear_fetch_client_cache() {
    if let Some(lock) = FETCH_CLIENT_CACHE.get() {
        let mut write = lock
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        write.clear();
    }
}

/// Drop pooled HTTP clients belonging to `runtime_id` before that runtime exits.
pub(crate) fn clear_runtime_fetch_client_cache(runtime_id: tokio::runtime::Id) {
    if let Some(lock) = FETCH_CLIENT_CACHE.get() {
        let mut write = lock
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        write.retain_not_runtime(runtime_id);
    }
}

/// Shared HTTP client cache for any code in diting-js that needs a
/// diting_net::wire::Client (op_fetch_url for JS-side fetch/XHR, the ES module
/// loader for dynamic imports). Keyed by `(runtime_id, proxy_url)` so separate
/// `current_thread` runtimes never share Hyper H2 connection drivers, capped at
/// `MAX_FETCH_CLIENTS` entries with FIFO eviction.
pub fn cached_request_client(proxy_url: Option<&str>) -> Result<diting_net::wire::Client, String> {
    cached_request_client_with_private(proxy_url, false)
}

pub fn cached_request_client_with_private(
    proxy_url: Option<&str>,
    allow_private_network: bool,
) -> Result<diting_net::wire::Client, String> {
    let runtime_id = tokio::runtime::Handle::try_current().ok().map(|h| h.id());
    let key = (
        runtime_id,
        proxy_url.unwrap_or("").to_string(),
        allow_private_network,
    );
    let cache = FETCH_CLIENT_CACHE
        .get_or_init(|| std::sync::RwLock::new(BoundedClientCache::new(MAX_FETCH_CLIENTS)));
    if let Ok(read) = cache.read() {
        if let Some(client) = read.get(&key) {
            return Ok(client.clone());
        }
    }
    let client = build_request_client(proxy_url, allow_private_network)?;
    if let Ok(mut write) = cache.write() {
        write.insert(key, client.clone());
    }
    Ok(client)
}

/// Pick a client for `url`. When the page was opened without a proxy
/// (`proxy_url` is None), subresources also go direct. When the page opened
/// through a proxy (foreign sites), subresources follow it too.
pub(crate) async fn select_request_client(
    _url: &str,
    proxy_url: Option<&str>,
) -> Result<diting_net::wire::Client, String> {
    cached_request_client(proxy_url)
}

pub(crate) async fn select_request_client_with_private(
    _url: &str,
    proxy_url: Option<&str>,
    allow_private_network: bool,
) -> Result<diting_net::wire::Client, String> {
    cached_request_client_with_private(proxy_url, allow_private_network)
}

/// Per-hop SSRF-vetted fallback client selector shared by `worker_fetch` and
/// `module_loader/fetch`: when an upstream proxy URL is active and private
/// network access is disabled, pre-vets the target host before tunneling over
/// the proxy (failing closed on `Blocked`, falling back to a direct client
/// with `SsrfGuardResolver` on `DeferredDns`).
pub(crate) async fn select_vetted_fallback_client(
    url: &url::Url,
    proxy_url: Option<&str>,
) -> Result<diting_net::wire::Client, String> {
    let eff_proxy = if let Some(proxy) = proxy_url {
        if !diting_net::env_allows_private_network() {
            match diting_net::client::ssrf::pre_vet_auto_proxy_host(url, false).await {
                diting_net::client::ssrf::AutoProxyVet::Blocked(reason) => return Err(reason),
                diting_net::client::ssrf::AutoProxyVet::DeferredDns => None,
                diting_net::client::ssrf::AutoProxyVet::Allowed => Some(proxy),
            }
        } else {
            Some(proxy)
        }
    } else {
        None
    };
    cached_request_client(eff_proxy)
}

pub(super) fn build_request_client(
    proxy_url: Option<&str>,
    allow_private_network: bool,
) -> Result<diting_net::wire::Client, String> {
    // Redirects are followed manually below so each hop can be re-validated
    // against the same SSRF policy as the initial URL (GHSA-8v6v-g4rh-jmcm).
    // With the client's default auto-follow, an attacker-controlled origin can
    // 302 to http://127.0.0.1 and read the internal-service body.
    // Per-request timeout so a scripted fetch()/XHR, or a CORS preflight OPTIONS
    // (issue #251), to a server that accepts the connection but never responds
    // cannot hang forever. Without it op_fetch_url never returns, the fetch
    // promise never settles, and the JS XHR is stuck at readyState 1 with no
    // completion event (which stranded Angular HttpClient). On timeout
    // send().await errors, which op_fetch_url propagates and the fetch shim turns
    // into an XHR `error`/`loadend`. 30s matches the other clients in the
    // workspace; DITING_FETCH_TIMEOUT_MS overrides it for tighter cloud limits.
    // The knob is a READ-stall timeout (#49), not a total-duration cap:
    // `.read_timeout` gives the header phase 30s from request start
    // (the never-responding server above still times out) and then resets the
    // clock on every body chunk, so a large-but-flowing body (32MB wasm over a
    // slow CDN) completes instead of dying mid-stream with a DecodeError —
    // which used to strand the page's bootstrap promise forever.
    let timeout_ms: u64 = std::env::var("DITING_FETCH_TIMEOUT_MS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(30_000);
    let mut builder = diting_net::client::client_builder_no_env_proxy()
        .redirect(diting_net::wire::redirect::Policy::none())
        .read_timeout(std::time::Duration::from_millis(timeout_ms))
        .connect_timeout(std::time::Duration::from_secs(10))
        // Be explicit about pool hygiene: these clients are cached
        // process-wide (FETCH_CLIENT_CACHE), and a half-dead idle connection
        // handed back out of the pool stalls every later request to that
        // origin (the "long-run dispatch degradation", bug #24). A short
        // idle window plus TCP keepalive reaps stale connections instead of
        // trusting them.
        .pool_idle_timeout(std::time::Duration::from_secs(20))
        .pool_max_idle_per_host(6)
        .tcp_keepalive(std::time::Duration::from_secs(30));
    if let Some(proxy) = proxy_url {
        let parsed =
            url::Url::parse(proxy).map_err(|_| "Invalid op_fetch_url proxy URL".to_string())?;
        if !matches!(parsed.scheme(), "http" | "https" | "socks5" | "socks5h") {
            return Err(format!(
                "Unsupported op_fetch_url proxy scheme '{}'",
                parsed.scheme()
            ));
        }
        let p = diting_net::wire::Proxy::all(proxy)
            .map_err(|_| "Invalid op_fetch_url proxy configuration".to_string())?;
        builder = builder.proxy(p);
    } else {
        // Attach SsrfGuardResolver on every direct fallback client so DNS
        // rebinding cannot bypass SSRF when no HttpClient is attached.
        builder = builder.dns_resolver(std::sync::Arc::new(
            diting_net::client::ssrf::SsrfGuardResolver::new(std::sync::Arc::new(
                std::sync::atomic::AtomicBool::new(allow_private_network),
            )),
        ));
    }
    builder
        .build()
        .map_err(|e| format!("failed to build fetch client: {}", e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fetch_client_cache_enforces_cap_with_fifo_eviction() {
        let k = |s: &str| (None, s.to_string(), false);
        let mut cache = BoundedClientCache::new(3);
        cache.insert(k("p0"), 0usize);
        cache.insert(k("p1"), 1usize);
        cache.insert(k("p2"), 2usize);
        // Duplicate insert must not evict or duplicate order entries.
        cache.insert(k("p0"), 99usize);
        assert_eq!(cache.clients.len(), 3);
        assert_eq!(cache.order.len(), 3);
        assert_eq!(cache.get(&k("p0")), Some(&0));

        // Inserting a 4th distinct key evicts the oldest ("p0").
        cache.insert(k("p3"), 3usize);
        assert_eq!(cache.clients.len(), 3);
        assert!(cache.get(&k("p0")).is_none());
        assert_eq!(cache.get(&k("p1")), Some(&1));
        assert_eq!(cache.get(&k("p2")), Some(&2));
        assert_eq!(cache.get(&k("p3")), Some(&3));

        // Process-global FETCH_CLIENT_CACHE stays capped at MAX_FETCH_CLIENTS.
        for i in 0..(MAX_FETCH_CLIENTS + 4) {
            let proxy = format!("http://127.0.0.1:{}", 18_100 + i);
            assert!(cached_request_client(Some(&proxy)).is_ok());
        }
        let guard = FETCH_CLIENT_CACHE
            .get()
            .expect("cache initialized")
            .read()
            .expect("cache readable");
        assert!(
            guard.clients.len() <= MAX_FETCH_CLIENTS,
            "FETCH_CLIENT_CACHE grew to {} (cap {})",
            guard.clients.len(),
            MAX_FETCH_CLIENTS
        );
        assert!(guard.order.len() <= MAX_FETCH_CLIENTS);
    }

    #[test]
    fn clear_fetch_client_cache_empties_entries_and_rebuilds_on_demand() {
        let k = |s: &str| (None, s.to_string(), false);
        let mut cache = BoundedClientCache::new(3);
        cache.insert(k("p0"), 0usize);
        cache.insert(k("p1"), 1usize);
        cache.clear();
        assert!(cache.clients.is_empty());
        assert!(cache.order.is_empty());

        assert!(cached_request_client(None).is_ok());
        clear_fetch_client_cache();
        assert!(cached_request_client(None).is_ok());
    }
}
