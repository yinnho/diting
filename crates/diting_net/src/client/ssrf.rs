//! SSRF deny-set + the DNS-resolver guard — split from the module root
//! (god-file ratchet). One coherent topic: which IPs the engine must never
//! dial, and the resolver that enforces it at connect time.
use std::fmt;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use diting_wire::dns::{Addrs, Name, Resolve, Resolving};

use super::policy::{env_allows_private_network, scoped_allow_network};

/// Typed error raised by [`SsrfGuardResolver`] when DNS resolution returns a
/// forbidden address. Walking an error's `source()` chain with
/// [`is_ssrf_error`] lets retry/failover layers distinguish an intentional SSRF
/// policy block from transient transport/connect failures (so an SSRF denial
/// never fails over to an unguarded auto-proxy leg or retries after 1s).
#[derive(Debug)]
pub struct SsrfBlockedError(pub String);

impl fmt::Display for SsrfBlockedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for SsrfBlockedError {}

/// True when `err` or any error in its `source()` chain is an
/// [`SsrfBlockedError`].
pub fn is_ssrf_error(err: &(dyn std::error::Error + 'static)) -> bool {
    let mut cur: Option<&(dyn std::error::Error + 'static)> = Some(err);
    while let Some(e) = cur {
        if e.downcast_ref::<SsrfBlockedError>().is_some() {
            return true;
        }
        cur = e.source();
    }
    false
}

/// True when `ip` must never be the target of an outbound request from the
/// engine, UNLESS a scoped allow-network entry (`--allow-network` /
/// `DITING_ALLOW_NETWORK`, obscura#856) explicitly covers it. The pure
/// deny-set lives in [`is_forbidden_base`]; this wrapper subtracts the
/// scoped allowlist so the literal-host check, the DNS-resolution check
/// (`SsrfGuardResolver`) and every embedded-IPv4 recursion site can never
/// disagree about what is allowed.
pub fn is_forbidden_ip(ip: IpAddr) -> bool {
    is_forbidden_base(ip) && !scoped_allow_network(ip)
}

/// The pure SSRF deny-set — see [`is_forbidden_ip`] for the public entry.
/// Loopback, RFC1918 private, link-local (incl. the 169.254.169.254
/// cloud-metadata endpoint), broadcast, documentation, the unspecified address
/// (0.0.0.0 / ::, which the OS routes to localhost), IPv6 unique-local
/// (fc00::/7), CGNAT (100.64.0.0/10 — where Alibaba's 100.100.100.200
/// metadata endpoint lives), benchmarking (198.18.0.0/15), multicast and the
/// reserved/future ranges, and ANY IPv6 form with an embedded IPv4
/// (IPv4-mapped, IPv4-compatible, 6to4 2002::/16, NAT64 64:ff9b::/96)
/// whose embedded IPv4 lands in the deny-set — an allow-listed embedded v4
/// stays reachable through those wrappers. Teredo (2001:0000::/32) is the
/// exception: all three attacker-writable slots (server, client, XOR-
/// obfuscated client) must individually clear the deny-set + allowlist, so
/// a CIDR that opens the client obfuscates to a public address and the
/// whole form stays blocked (deliberate — fail closed).
///
/// Public (not just crate): the root crate's robots/rate "operator turf"
/// predicate (`is_private_host`) delegates here so the two never drift —
/// a wrapper form closed here stays closed there.
pub fn is_forbidden_base(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_broadcast()
                || v4.is_documentation()
                || v4.is_unspecified()
                // 0.0.0.0/8: "this network" — some stacks treat it as
                // loopback-adjacent; block the whole /8, not just 0.0.0.0.
                || o[0] == 0
                // 100.64.0.0/10 CGNAT (cloud metadata endpoints live here,
                // e.g. Alibaba 100.100.100.200).
                || (o[0] == 100 && o[1] & 0xc0 == 64)
                // 192.0.0.0/24 (Oracle 192.0.0.192 et al), 192.31.196.0/24
                // and 192.52.193.0/24 (AS112), 192.88.99.0/24 (6to4 relay),
                // 192.175.48.0/24 (Portmap).
                || (o[0] == 192 && o[1] == 0 && o[2] == 0)
                || (o[0] == 192 && o[1] == 31 && o[2] == 196)
                || (o[0] == 192 && o[1] == 52 && o[2] == 193)
                || (o[0] == 192 && o[1] == 88 && o[2] == 99)
                || (o[0] == 192 && o[1] == 175 && o[2] == 48)
                // 198.18.0.0/15 benchmarking.
                || (o[0] == 198 && o[1] & 0xfe == 18)
                || v4.is_multicast() // 224.0.0.0/4
                || (o[0] & 0xf0) == 0xf0 // 240.0.0.0/4 reserved/future
        }
        IpAddr::V6(v6) => {
            if v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_unique_local()
                || v6.is_unicast_link_local()
                || v6.is_multicast()
            // ff00::/8
            {
                return true;
            }
            let seg = v6.segments();
            // fec0::/10 deprecated site-local (RFC 3879).
            if (seg[0] & 0xffc0) == 0xfec0 {
                return true;
            }
            // 64:ff9b:1::/48 local-use NAT64 private translation prefix (RFC 8215).
            if seg[0] == 0x0064 && seg[1] == 0xff9b && seg[2] == 0x0001 {
                return true;
            }
            // 2001:db8::/32 documentation, 2001:2::/48 benchmarking (RFC 5180),
            // and 100::/64 discard-only (RFC 6666).
            if seg[0] == 0x2001 && seg[1] == 0x0db8 {
                return true;
            }
            if seg[0] == 0x2001 && seg[1] == 0x0002 && seg[2] == 0 {
                return true;
            }
            if seg[0] == 0x0100 && seg[1] == 0 && seg[2] == 0 && seg[3] == 0 {
                return true;
            }
            // Teredo 2001:0000::/32 (RFC 4380): the server IPv4 sits in bits
            // 32-63 and the client IPv4 in bits 96-127, XOR-obfuscated with
            // 0xffff. A crafted literal puts attacker bytes in every slot, so
            // check server, raw client, and de-obfuscated client alike.
            if seg[0] == 0x2001 && seg[1] == 0 {
                for (hi, lo) in [
                    (seg[2], seg[3]),
                    (seg[6], seg[7]),
                    (seg[6] ^ 0xffff, seg[7] ^ 0xffff),
                ] {
                    if is_forbidden_ip(IpAddr::V4(std::net::Ipv4Addr::new(
                        (hi >> 8) as u8,
                        hi as u8,
                        (lo >> 8) as u8,
                        lo as u8,
                    ))) {
                        return true;
                    }
                }
            }
            if let Some(v4) = embedded_ipv4(v6) {
                return is_forbidden_ip(IpAddr::V4(v4));
            }
            false
        }
    }
}

/// True when a hostname string denotes operator-local / private turf:
/// `localhost`, `*.localhost`, `*.local`, `*.internal`, or any IP literal
/// (including bracketed IPv6 and embedded-IPv4 wrappers) inside
/// [`is_forbidden_base`].
pub fn is_private_host_str(host: &str) -> bool {
    let h = host.trim_end_matches('.').to_ascii_lowercase();
    if h == "localhost"
        || h.ends_with(".localhost")
        || h.ends_with(".local")
        || h.ends_with(".internal")
    {
        return true;
    }
    let literal = h
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(&h);
    match literal.parse::<IpAddr>() {
        Ok(ip) => is_forbidden_base(ip),
        Err(_) => false,
    }
}

/// Extract the IPv4 address carried inside an IPv6 address, for the
/// single-embedded-address formats: IPv4-mapped (::ffff:a.b.c.d),
/// IPv4-compatible (::a.b.c.d), 6to4 (2002:a.b.c.d::, the public v4 sits in
/// bits 16-47), and NAT64 (64:ff9b::a.b.c.d, well-known prefix). Without the
/// last two, a literal host like [2002:a9fe:a9fe::] (6to4-wrapped
/// 169.254.169.254) or [64:ff9b::7f00:1] (NAT64-wrapped 127.0.0.1) bypasses
/// the v6 arm and dials a forbidden v4 target. Teredo carries two
/// attacker-writable slots (server + XOR-obfuscated client) and is checked
/// directly in `is_forbidden_ip`.
fn embedded_ipv4(v6: std::net::Ipv6Addr) -> Option<std::net::Ipv4Addr> {
    if let Some(v4) = v6.to_ipv4_mapped() {
        return Some(v4);
    }
    let seg = v6.segments();
    // 6to4: 2002:<high16>:<low16>::/48 — embedded v4 is bits 16..48.
    if seg[0] == 0x2002 {
        return Some(std::net::Ipv4Addr::new(
            (seg[1] >> 8) as u8,
            seg[1] as u8,
            (seg[2] >> 8) as u8,
            seg[2] as u8,
        ));
    }
    // NAT64 well-known prefix 64:ff9b::/96 (RFC 6052). (Local-use 64:ff9b:1::/48
    // is blocked unconditionally above as a private prefix.)
    if seg[0] == 0x0064 && seg[1] == 0xff9b {
        return Some(std::net::Ipv4Addr::new(
            (seg[6] >> 8) as u8,
            seg[6] as u8,
            (seg[7] >> 8) as u8,
            seg[7] as u8,
        ));
    }
    // IPv4-translated ::ffff:0:a.b.c.d (RFC 2765 SIIT, ::ffff:0:0:0/96).
    if seg[0] == 0 && seg[1] == 0 && seg[2] == 0 && seg[3] == 0 && seg[4] == 0xffff && seg[5] == 0 {
        return Some(std::net::Ipv4Addr::new(
            (seg[6] >> 8) as u8,
            seg[6] as u8,
            (seg[7] >> 8) as u8,
            seg[7] as u8,
        ));
    }
    // IPv4-compatible ::a.b.c.d (all zero except the low 32 bits).
    v6.to_ipv4()
}

/// 198.18.0.0/15 — the benchmarking block that fake-ip DNS proxies (Clash /
/// mihomo / FlClash TUN, Surge enhanced mode) hand out as synthetic answers.
fn in_fake_ip_range(ip: IpAddr) -> bool {
    matches!(ip, IpAddr::V4(v4) if { let o = v4.octets(); o[0] == 198 && o[1] & 0xfe == 18 })
}

/// How the fake-ip exemption is decided: `DITING_FAKE_IP=1` forces it
/// on, `0` forces it off, anything else (default) probes the resolver.
fn fake_ip_mode() -> Option<bool> {
    match std::env::var("DITING_FAKE_IP")
        .ok()
        .as_deref()
        .map(str::trim)
    {
        Some("1") | Some("true") | Some("on") => Some(true),
        Some("0") | Some("false") | Some("off") => Some(false),
        _ => None,
    }
}

static FAKE_IP_CACHE: std::sync::Mutex<Option<(std::time::Instant, bool)>> =
    std::sync::Mutex::new(None);

/// Dedicated process-global runtime for blocking OS DNS (`libc::getaddrinfo`)
/// lookups so slow or hung DNS queries (30–75s) can NEVER occupy or starve any
/// V8 session worker runtime's blocking pool or the main HTTP server runtime.
static DNS_RUNTIME: std::sync::LazyLock<tokio::runtime::Runtime> = std::sync::LazyLock::new(|| {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .max_blocking_threads(64)
        .thread_keep_alive(Duration::from_secs(10))
        .thread_name("diting-dns")
        .build()
        .expect("failed to build dedicated DNS runtime")
});

/// True when DNS resolution is using the pure-Rust RFC 1035 UDP/TCP fallback
/// (automatic on zero-Android Linux when `/dev/socket/dnsproxyd` is absent, or
/// forced via `DITING_DNS_UDP=1`).
pub fn udp_dns_fallback_active() -> bool {
    super::dns_udp::should_use_udp_fallback()
}

/// Run DNS resolution on [`DNS_RUNTIME`] with a caller-side timeout so
/// dropping a timed-out lookup never strands a blocking thread on the caller's
/// Tokio runtime. Automatically uses pure-Rust RFC 1035 UDP/TCP resolution on
/// zero-Android Linux environments without `/dev/socket/dnsproxyd`.
pub async fn isolated_lookup_host(
    host: String,
    timeout: Duration,
) -> std::io::Result<Vec<SocketAddr>> {
    let use_udp = super::dns_udp::should_use_udp_fallback();
    let (tx, rx) = tokio::sync::oneshot::channel();
    DNS_RUNTIME.spawn(async move {
        let res = if use_udp {
            super::dns_udp::resolve_host(&host, timeout).await
        } else {
            tokio::net::lookup_host((host.as_str(), 0))
                .await
                .map(|iter| iter.collect::<Vec<SocketAddr>>())
        };
        let _ = tx.send(res);
    });
    match tokio::time::timeout(timeout, rx).await {
        Ok(Ok(res)) => res,
        Ok(Err(_)) => Err(std::io::Error::other("DNS resolver worker channel closed")),
        Err(_) => Err(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            "DNS resolution timed out",
        )),
    }
}

static AUTO_PROXY_VET_CACHE: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashMap<String, (std::time::Instant, AutoProxyVet)>>,
> = std::sync::OnceLock::new();

/// Clear process-global SSRF DNS caches (`AUTO_PROXY_VET_CACHE` and
/// `FAKE_IP_CACHE`) when no active sessions remain. Never allocates if the
/// cache has not been initialized.
pub(crate) fn clear_caches() {
    if let Some(cache) = AUTO_PROXY_VET_CACHE.get()
        && let Ok(mut map) = cache.lock()
    {
        map.clear();
        map.shrink_to_fit();
    }
    if let Ok(mut slot) = FAKE_IP_CACHE.lock() {
        *slot = None;
    }
}

/// True when the system resolver is a fake-ip DNS: a TUN proxy answers EVERY
/// name — even one that cannot exist — with a synthetic 198.18.x.x address and
/// maps it back to the real hostname inside the tunnel. A normal resolver
/// answers NXDOMAIN for a random label, so the probe tells the two apart
/// without any per-user configuration. The verdict is cached for 30s (the
/// user can flip the TUN at any time).
async fn fake_ip_dns_active() -> bool {
    if let Some(forced) = fake_ip_mode() {
        return forced;
    }
    if let Ok(slot) = FAKE_IP_CACHE.lock()
        && let Some((at, verdict)) = *slot
        && at.elapsed() < std::time::Duration::from_secs(30)
    {
        return verdict;
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let probe = format!("aginx-probe-{nanos:x}.example.com");
    let verdict = match isolated_lookup_host(probe, std::time::Duration::from_secs(3)).await {
        Ok(addrs) => !addrs.is_empty() && addrs.iter().all(|sa| in_fake_ip_range(sa.ip())),
        Err(_) => false,
    };
    if let Ok(mut slot) = FAKE_IP_CACHE.lock() {
        *slot = Some((std::time::Instant::now(), verdict));
    }
    verdict
}

/// Post-DNS verdict for an address a hostname RESOLVED to (never for IP
/// literals in the URL — those keep the plain [`is_forbidden_ip`]). Same
/// deny-set, with one exception: behind a fake-ip DNS proxy the 198.18.0.0/15
/// answer is not a destination at all, the tunnel resolves the real target
/// remotely, so the local address says nothing about where the request lands.
/// Every other forbidden range (loopback, RFC1918, metadata…) stays blocked
/// even under fake-ip.
pub async fn forbidden_after_dns(ip: IpAddr) -> bool {
    if !is_forbidden_ip(ip) {
        return false;
    }
    if !in_fake_ip_range(ip) {
        return true;
    }
    !fake_ip_dns_active().await
}

/// Result of pre-vetting a hostname via local DNS before routing through an
/// auto-proxy leg (which itself has no `SsrfGuardResolver`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AutoProxyVet {
    /// Local DNS returned only non-forbidden addresses (or private network is
    /// allowed, or host is already a validated IP literal).
    Allowed,
    /// Local DNS did not finish in time (or failed/NXDOMAIN — common for
    /// remote-only / censored names). Safe to try proxy on failover, but
    /// `HopPlan::Hedge` must downgrade to `FailoverOnly` so a slow-DNS
    /// attacker cannot race the 1200ms hedge timer to reach metadata/loopback.
    DeferredDns,
    /// Local DNS resolved to a forbidden SSRF address (loopback, RFC1918,
    /// link-local/metadata, etc.): block immediately without dialing proxy.
    Blocked(String),
}

/// Pre-vet `url` before an auto-proxy hop (redirect coherence, subresource
/// coherence, or hedged backup) so a public hostname resolving to internal
/// addresses cannot bypass `SsrfGuardResolver` via the local auto-proxy.
pub async fn pre_vet_auto_proxy_host(url: &url::Url, allow_private_network: bool) -> AutoProxyVet {
    if allow_private_network || env_allows_private_network() {
        return AutoProxyVet::Allowed;
    }
    let Some(host) = url.host_str().filter(|h| !h.is_empty()) else {
        return AutoProxyVet::Allowed;
    };
    let unbracketed = host
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host);
    if unbracketed.parse::<IpAddr>().is_ok() {
        // IP literals were already validated by `validate_url`.
        return AutoProxyVet::Allowed;
    }
    let key = host.to_ascii_lowercase();
    let cache = AUTO_PROXY_VET_CACHE
        .get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()));
    if let Ok(map) = cache.lock()
        && let Some((at, verdict)) = map.get(&key)
    {
        // Only reuse cached `Blocked` verdicts; never cache `Allowed` across
        // requests so a DNS rebinding attacker cannot ride a 10s positive window.
        if matches!(verdict, AutoProxyVet::Blocked(_)) && at.elapsed() < Duration::from_secs(10) {
            return verdict.clone();
        }
    }
    let verdict = match isolated_lookup_host(host.to_string(), Duration::from_millis(800)).await {
        Ok(addrs) => {
            let mut blocked_msg = None;
            for sa in addrs {
                if forbidden_after_dns(sa.ip()).await {
                    blocked_msg = Some(format!(
                        "SSRF blocked before auto-proxy: '{}' resolves to forbidden address {}{}",
                        host,
                        sa.ip(),
                        super::policy::PRIVATE_NETWORK_HINT
                    ));
                    break;
                }
            }
            match blocked_msg {
                Some(msg) => AutoProxyVet::Blocked(msg),
                None => AutoProxyVet::Allowed,
            }
        }
        Err(_) => AutoProxyVet::DeferredDns,
    };
    if matches!(verdict, AutoProxyVet::Blocked(_))
        && let Ok(mut map) = cache.lock()
    {
        if map.len() >= 256 {
            map.retain(|_, (at, _)| at.elapsed() < Duration::from_secs(10));
            if map.len() >= 256 {
                map.clear();
            }
        }
        map.insert(key, (std::time::Instant::now(), verdict.clone()));
    }
    verdict
}

/// Downgrade unvetted auto-proxy plans when local DNS has not yet cleared the
/// target host so a slow-DNS or proxy-only-DNS attacker cannot bypass
/// `SsrfGuardResolver` via the auto-proxy leg (including failover after a local
/// NXDOMAIN/timeout). Explicit `ProxyMode::All` keeps `Single { via_proxy: true }`
/// as requested by the operator.
pub fn apply_auto_proxy_vet_to_plan(
    plan: crate::hedge::HopPlan,
    vet: AutoProxyVet,
) -> Result<crate::hedge::HopPlan, crate::NetError> {
    match vet {
        AutoProxyVet::Blocked(msg) => Err(crate::NetError::Network(msg)),
        AutoProxyVet::DeferredDns => Ok(match plan {
            crate::hedge::HopPlan::Hedge { .. } | crate::hedge::HopPlan::FailoverOnly { .. } => {
                crate::hedge::HopPlan::Single { via_proxy: false }
            }
            crate::hedge::HopPlan::Single { via_proxy: true }
                if diting_env::routing::proxy_mode() != diting_env::routing::ProxyMode::All =>
            {
                crate::hedge::HopPlan::Single { via_proxy: false }
            }
            other => other,
        }),
        AutoProxyVet::Allowed => Ok(plan),
    }
}

/// Resolve, then reject the whole request if ANY resolved address is in the
/// SSRF deny-set (#247) — the check runs on the very addresses the client
/// will dial, so a public name resolving to 127.0.0.1 / 169.254.169.254 /
/// RFC1918 cannot slip past `validate_url`'s host-string check (DNS
/// rebinding). Redirect hops re-resolve through here too. Only direct
/// clients carry it: behind a proxy the target resolves at the proxy, and
/// the proxy host itself is often deliberately loopback.
///
/// `allow_flag` is read live: contexts flip it after the client is built
/// (obscura#793 shape), and `DITING_ALLOW_PRIVATE_NETWORK` ORs in at
/// resolve time.
pub struct SsrfGuardResolver {
    allow_flag: Arc<AtomicBool>,
}

impl SsrfGuardResolver {
    pub fn new(allow_flag: Arc<AtomicBool>) -> Self {
        Self { allow_flag }
    }
}

/// Opt-in host-to-IP override table (`DITING_HOST_MAP`) honored ONLY when
/// private-network access is explicitly enabled (e.g. local WPT runs mapping
/// `web-platform.test` / `*.web-platform.test` / `not-web-platform.test` to
/// `127.0.0.1` without touching `/etc/hosts`).
///
/// Format: comma-separated rules evaluated left-to-right:
/// - `!host` or `!*.suffix` -> explicit exclusion (returns `None`, falls through to DNS)
/// - `host=ip` or `*.suffix=ip` -> maps matching hostnames to `ip`
pub fn resolve_host_map_override(host: &str) -> Option<std::net::IpAddr> {
    let raw = std::env::var("DITING_HOST_MAP").ok()?;
    let trimmed_raw = raw.trim();
    if trimmed_raw.is_empty() {
        return None;
    }
    let h = host.trim().trim_end_matches('.').to_ascii_lowercase();
    if h.is_empty() {
        return None;
    }
    let matches_pat = |pat: &str| -> bool {
        let p = pat.trim().trim_end_matches('.').to_ascii_lowercase();
        if let Some(suffix) = p.strip_prefix("*.") {
            !suffix.is_empty()
                && h.len() > suffix.len() + 1
                && h.ends_with(suffix)
                && h.as_bytes()[h.len() - suffix.len() - 1] == b'.'
        } else {
            !p.is_empty() && h == p
        }
    };
    for entry in trimmed_raw.split(',') {
        let e = entry.trim();
        if e.is_empty() {
            continue;
        }
        if let Some(neg) = e.strip_prefix('!') {
            if matches_pat(neg) {
                return None;
            }
            continue;
        }
        if let Some((pat, ip_str)) = e.split_once('=')
            && matches_pat(pat)
            && let Ok(ip) = ip_str.trim().parse::<std::net::IpAddr>()
        {
            return Some(ip);
        }
    }
    None
}

impl Resolve for SsrfGuardResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let allow = self.allow_flag.load(Ordering::Relaxed) || env_allows_private_network();
        let host = name.as_str().to_string();
        Box::pin(async move {
            if allow && let Some(ip) = resolve_host_map_override(&host) {
                let iter: Addrs = Box::new(std::iter::once(SocketAddr::new(ip, 0)));
                return Ok(iter);
            }
            let addrs: Vec<SocketAddr> =
                isolated_lookup_host(host.clone(), Duration::from_secs(10))
                    .await
                    .map_err(|e| -> Box<dyn std::error::Error + Send + Sync> {
                        if e.kind() == std::io::ErrorKind::TimedOut {
                            Box::new(std::io::Error::new(
                                std::io::ErrorKind::TimedOut,
                                format!("DNS resolution timed out for '{host}'"),
                            ))
                        } else {
                            Box::new(e)
                        }
                    })?;
            if !allow {
                let mut bad = None;
                for sa in &addrs {
                    if forbidden_after_dns(sa.ip()).await {
                        bad = Some(sa);
                        break;
                    }
                }
                if let Some(bad) = bad {
                    let err: Box<dyn std::error::Error + Send + Sync> =
                        Box::new(SsrfBlockedError(format!(
                            "SSRF blocked: '{}' resolves to forbidden address {}{}",
                            host,
                            bad.ip(),
                            super::policy::PRIVATE_NETWORK_HINT
                        )));
                    return Err(err);
                }
            }
            let iter: Addrs = Box::new(addrs.into_iter());
            Ok(iter)
        })
    }
}

#[cfg(test)]
mod fake_ip_tests {
    use super::*;

    #[test]
    fn fake_ip_range_is_exactly_198_18_slash_15() {
        for ok in ["198.18.0.1", "198.19.255.254"] {
            assert!(in_fake_ip_range(ok.parse().unwrap()), "{ok}");
        }
        for no in [
            "198.17.255.255",
            "198.20.0.0",
            "127.0.0.1",
            "10.0.0.1",
            "169.254.169.254",
        ] {
            assert!(!in_fake_ip_range(no.parse().unwrap()), "{no}");
        }
    }

    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn non_fake_ranges_stay_blocked_whatever_the_dns_looks_like() {
        let _guard = crate::PRIVATE_NET_ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        // These never reach the probe: loopback/RFC1918/metadata are not
        // 198.18/15, so the exemption cannot apply to them.
        for bad in [
            "127.0.0.1",
            "10.1.2.3",
            "169.254.169.254",
            "100.100.100.200",
        ] {
            assert!(forbidden_after_dns(bad.parse().unwrap()).await, "{bad}");
        }
        assert!(!forbidden_after_dns("93.184.216.34".parse().unwrap()).await);
    }

    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn round61_auto_proxy_vet_blocks_local_ssrf_and_downgrades_hedge() {
        let _guard = crate::PRIVATE_NET_ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let prev = std::env::var("DITING_ALLOW_PRIVATE_NETWORK").ok();
        // SAFETY: serialized test-only process env mutation.
        unsafe { std::env::remove_var("DITING_ALLOW_PRIVATE_NETWORK") };

        // `localhost` resolves locally to 127.0.0.1 / ::1 -> Blocked before auto-proxy.
        let local_url = url::Url::parse("http://localhost/meta").unwrap();
        let vet = pre_vet_auto_proxy_host(&local_url, false).await;
        assert!(
            matches!(vet, AutoProxyVet::Blocked(_)),
            "expected Blocked for localhost, got {vet:?}"
        );
        assert!(
            apply_auto_proxy_vet_to_plan(crate::hedge::HopPlan::Single { via_proxy: true }, vet)
                .is_err()
        );

        // DeferredDns must downgrade Hedge(direct-primary) -> Single(direct) so
        // neither the hedge timer nor direct NXDOMAIN failover can escape into
        // an unguarded auto-proxy.
        let hedge = crate::hedge::HopPlan::Hedge {
            primary_via_proxy: false,
            hedge_delay: Duration::from_millis(1200),
        };
        let downgraded = apply_auto_proxy_vet_to_plan(hedge, AutoProxyVet::DeferredDns).unwrap();
        assert_eq!(
            downgraded,
            crate::hedge::HopPlan::Single { via_proxy: false }
        );

        // When allow_private_network=true, pre-vetting passes cleanly.
        assert_eq!(
            pre_vet_auto_proxy_host(&local_url, true).await,
            AutoProxyVet::Allowed
        );

        if let Some(v) = prev {
            // SAFETY: serialized test-only process env mutation.
            unsafe { std::env::set_var("DITING_ALLOW_PRIVATE_NETWORK", v) };
        }
    }

    #[test]
    fn round65_auto_proxy_deferred_dns_downgrades_proxy_primary_and_single() {
        let _guard = crate::PRIVATE_NET_ENV_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let prev_mode = std::env::var("DITING_PROXY_MODE").ok();
        // SAFETY: serialized test-only process env mutation.
        unsafe { std::env::remove_var("DITING_PROXY_MODE") };

        assert_eq!(
            apply_auto_proxy_vet_to_plan(
                crate::hedge::HopPlan::FailoverOnly {
                    primary_via_proxy: true
                },
                AutoProxyVet::DeferredDns,
            )
            .unwrap(),
            crate::hedge::HopPlan::Single { via_proxy: false }
        );
        assert_eq!(
            apply_auto_proxy_vet_to_plan(
                crate::hedge::HopPlan::Hedge {
                    primary_via_proxy: true,
                    hedge_delay: Duration::from_millis(500),
                },
                AutoProxyVet::DeferredDns,
            )
            .unwrap(),
            crate::hedge::HopPlan::Single { via_proxy: false }
        );
        assert_eq!(
            apply_auto_proxy_vet_to_plan(
                crate::hedge::HopPlan::Single { via_proxy: true },
                AutoProxyVet::DeferredDns,
            )
            .unwrap(),
            crate::hedge::HopPlan::Single { via_proxy: false }
        );

        if let Some(v) = prev_mode {
            // SAFETY: serialized test-only process env mutation.
            unsafe { std::env::set_var("DITING_PROXY_MODE", v) };
        }
    }

    #[test]
    fn clear_caches_empties_auto_proxy_vet_and_fake_ip_caches() {
        {
            let cache = AUTO_PROXY_VET_CACHE
                .get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()));
            let mut map = cache.lock().unwrap();
            map.insert(
                "ssrf-clear-test.example".to_string(),
                (std::time::Instant::now(), AutoProxyVet::Allowed),
            );
            assert!(map.contains_key("ssrf-clear-test.example"));
        }
        {
            let mut slot = FAKE_IP_CACHE.lock().unwrap();
            *slot = Some((std::time::Instant::now(), false));
        }

        clear_caches();

        if let Some(cache) = AUTO_PROXY_VET_CACHE.get() {
            assert!(cache.lock().unwrap().is_empty());
        }
        assert!(FAKE_IP_CACHE.lock().unwrap().is_none());
    }

    #[test]
    fn isolated_lookup_host_bypasses_saturated_caller_blocking_pool() {
        // Build a caller runtime with only 1 blocking thread, saturate it, and
        // verify `isolated_lookup_host` still resolves localhost immediately via
        // the dedicated `DNS_RUNTIME` without blocking on the caller pool.
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .max_blocking_threads(1)
            .build()
            .unwrap();
        let release = Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
        let entered = Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
        let r2 = Arc::clone(&release);
        let e2 = Arc::clone(&entered);

        let addrs = rt.block_on(async move {
            let blocker = tokio::task::spawn_blocking(move || {
                {
                    let mut g = e2.0.lock().unwrap();
                    *g = true;
                    e2.1.notify_all();
                }
                let mut g = r2.0.lock().unwrap();
                while !*g {
                    g = r2.1.wait(g).unwrap();
                }
            });
            // Wait until the caller's sole blocking thread is occupied.
            {
                let mut g = entered.0.lock().unwrap();
                while !*g {
                    g = entered.1.wait(g).unwrap();
                }
            }
            let started = std::time::Instant::now();
            let res = isolated_lookup_host("localhost".to_string(), Duration::from_secs(3))
                .await
                .expect("isolated DNS must succeed even when caller blocking pool is full");
            assert!(
                started.elapsed() < Duration::from_secs(2),
                "isolated DNS unexpectedly stalled: {:?}",
                started.elapsed()
            );
            {
                let mut g = release.0.lock().unwrap();
                *g = true;
                release.1.notify_all();
            }
            let _ = blocker.await;
            res
        });
        assert!(
            addrs.iter().any(|sa| sa.ip().is_loopback()),
            "expected loopback address for localhost, got {addrs:?}"
        );
    }
}
