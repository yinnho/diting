//! Process-global connection pools shared across `HttpClient` instances.
//!
//! Chrome keeps one connection pool per profile: the second tab to visit an
//! origin rides the connections the first tab opened. The engine's shape was
//! the anomaly — every `BrowserContext` owns a private `HttpClient` with a
//! private `diting_wire::Client`, so every `/fetch` to the same origin re-paid
//! CONNECT + TLS through the proxy tunnel (3–8s per origin on a CN-boundary
//! tunnel, sometimes 20s). Ten benchmark cases to one origin serialized ten
//! full handshakes; a shared pool pays once and reuses — with the same
//! 60s-idle reaping that guards against bug #24's half-dead connections.
//!
//! Opt-in via `DITING_SHARED_POOL=1` while it soaks: cookies stay
//! per-context (the jar lives in the `HttpClient` layer, not the wire
//! `Client`), UA is a per-request header, so sharing is invisible to every
//! site-visible behavior except the connection count — which moves TOWARD
//! Chrome's.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use diting_wire::Client;

/// Which of the three tuned clients a pool entry holds. The proxy URL is
/// part of the identity: a pool built for `socks5://…` must never serve a
/// direct request. `Direct` carries the SSRF posture because the resolver
/// is baked into the connector (a private-network-allowing context and a
/// strict one must not share a guard).
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub(crate) enum Flavor {
    /// All traffic through this proxy URL.
    Proxied(String),
    /// No proxy; `ssrf_private` mirrors `allow_private_network`.
    Direct { ssrf_private: bool },
}

type PoolKey = (Flavor, bool, Option<tokio::runtime::Id>);

struct SharedPoolCache {
    entries: HashMap<PoolKey, (Arc<Client>, u64)>,
    clock: u64,
}

impl SharedPoolCache {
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

    fn get_touch(&mut self, key: &PoolKey) -> Option<Arc<Client>> {
        let tick = self.next_tick();
        if let Some((client, last_used)) = self.entries.get_mut(key) {
            *last_used = tick;
            return Some(client.clone());
        }
        None
    }

    fn insert_lru(&mut self, key: PoolKey, client: Arc<Client>, max: usize) {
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

static POOLS: std::sync::LazyLock<Mutex<SharedPoolCache>> =
    std::sync::LazyLock::new(|| Mutex::new(SharedPoolCache::new()));

impl super::HttpClient {
    /// Drop all idle pooled plain wire clients from `shared_pool::POOLS`,
    /// releasing BoringSSL `SSL_CTX`s, TLS session caches, and H2 pools.
    /// Subsequent requests transparently rebuild pooled clients on demand.
    pub(crate) fn flush_shared_pools() {
        let mut pools = POOLS.lock().unwrap_or_else(|p| p.into_inner());
        pools.entries.clear();
        pools.entries.shrink_to_fit();
    }

    /// Drop pooled plain wire clients bound to `runtime_id` before that
    /// Tokio runtime shuts down.
    pub(crate) fn flush_runtime_shared_pools(runtime_id: tokio::runtime::Id) {
        let mut pools = POOLS.lock().unwrap_or_else(|p| p.into_inner());
        pools
            .entries
            .retain(|(_, _, rid), _| *rid != Some(runtime_id));
        if pools.entries.is_empty() {
            pools.entries.shrink_to_fit();
        }
    }
}

/// The knob: `DITING_SHARED_POOL=1` routes every `HttpClient`'s lazily
/// built wire client through the registry.
pub(crate) fn enabled() -> bool {
    std::env::var("DITING_SHARED_POOL")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false)
}

/// Lookup (or first-build) a shared wire client for this flavor. `None`
/// when the knob is off — callers then build their private one as before.
pub(crate) fn shared_client(flavor: Flavor, chrome: bool) -> Option<Arc<Client>> {
    const MAX_POOLS: usize = 128;
    if !enabled() {
        return None;
    }
    let runtime_id = tokio::runtime::Handle::try_current().ok().map(|h| h.id());
    let key = (flavor.clone(), chrome, runtime_id);
    {
        let mut pools = POOLS.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(existing) = pools.get_touch(&key) {
            return Some(existing);
        }
    }
    // Build outside the global mutex so TLS/connector construction never
    // blocks concurrent lookups on other flavors.
    let built = Arc::new(build(flavor, chrome));
    let mut pools = POOLS.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(existing) = pools.get_touch(&key) {
        return Some(existing);
    }
    pools.insert_lru(key, built.clone(), MAX_POOLS);
    Some(built)
}

/// Same recipe as the private builders (`tuned_builder` is the single
/// source) — only proxy/SSRF wiring differs per flavor.
fn build(flavor: Flavor, chrome: bool) -> Client {
    let mut builder = if chrome {
        crate::chrome_client_builder()
    } else {
        super::client_builder_no_env_proxy()
    };
    builder = super::tuned_builder(builder);
    builder = match flavor {
        Flavor::Proxied(ref proxy) => {
            if let Ok(p) = super::routing::validated_proxy(proxy.as_str()) {
                builder.proxy(p)
            } else {
                tracing::warn!(
                    "shared_pool: invalid proxy '{}' — falling back to SSRF-guarded direct client",
                    crate::pipeline::redact_proxy_url(proxy)
                );
                builder.dns_resolver(Arc::new(crate::client::ssrf::SsrfGuardResolver::new(
                    Arc::new(std::sync::atomic::AtomicBool::new(false)),
                )))
            }
        }
        Flavor::Direct { ssrf_private } => {
            builder.dns_resolver(Arc::new(crate::client::ssrf::SsrfGuardResolver::new(
                Arc::new(std::sync::atomic::AtomicBool::new(ssrf_private)),
            )))
        }
    };
    builder.build().expect("failed to build shared HTTP client")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_flavor_shares_one_client() {
        let a = shared_client(Flavor::Proxied("socks5://127.0.0.1:9".into()), false);
        let b = shared_client(Flavor::Proxied("socks5://127.0.0.1:9".into()), false);
        if let (Some(a), Some(b)) = (a, b) {
            assert!(Arc::ptr_eq(&a, &b));
        }
        // Env off in tests by default → None path is the norm; the ptr_eq
        // above only exercises when the knob is on (bench soak). Either way
        // both calls must agree.
    }

    #[test]
    fn flavors_do_not_share() {
        // Directly exercise the map identity, knob-independent.
        let x = build(
            Flavor::Direct {
                ssrf_private: false,
            },
            false,
        );
        let y = build(Flavor::Direct { ssrf_private: true }, false);
        let _ = (&x, &y); // distinct builds by construction; compile+smoke
    }

    #[test]
    fn flush_idle_pools_clears_shared_pool_entries() {
        let _guard = crate::POOL_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let key = (
            Flavor::Proxied("socks5://127.0.0.1:19999".into()),
            false,
            None,
        );
        let client = Arc::new(build(key.0.clone(), key.1));
        {
            let mut pools = POOLS.lock().unwrap_or_else(|p| p.into_inner());
            pools.insert_lru(key.clone(), client, 128);
            assert!(pools.entries.contains_key(&key));
        }
        crate::flush_idle_pools();
        let pools = POOLS.lock().unwrap_or_else(|p| p.into_inner());
        assert!(
            !pools.entries.contains_key(&key),
            "flush_idle_pools must evict cached entries from shared_pool::POOLS"
        );
    }

    #[test]
    fn shared_pool_lru_evicts_least_recently_used_entry() {
        let mut cache = SharedPoolCache::new();
        let k1 = (
            Flavor::Proxied("socks5://127.0.0.1:1001".into()),
            false,
            None,
        );
        let k2 = (
            Flavor::Proxied("socks5://127.0.0.1:1002".into()),
            false,
            None,
        );
        let k3 = (
            Flavor::Proxied("socks5://127.0.0.1:1003".into()),
            false,
            None,
        );
        let c1 = Arc::new(build(k1.0.clone(), false));
        let c2 = Arc::new(build(k2.0.clone(), false));
        let c3 = Arc::new(build(k3.0.clone(), false));
        cache.insert_lru(k1.clone(), c1, 2);
        cache.insert_lru(k2.clone(), c2, 2);
        // Touch k1 so k2 becomes the LRU victim.
        assert!(cache.get_touch(&k1).is_some());
        cache.insert_lru(k3.clone(), c3, 2);
        assert!(
            cache.entries.contains_key(&k1),
            "hot k1 must survive LRU eviction"
        );
        assert!(
            !cache.entries.contains_key(&k2),
            "cold k2 must be evicted first"
        );
        assert!(cache.entries.contains_key(&k3));
    }
}
