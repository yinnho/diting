//! JS-side `fetch()` / XHR / module loader wire client selection — delegates
//! pooling and `ClientBuilder` construction directly to the unified
//! `diting_net::client::pool` registry (automatically normalizing
//! `socks5://` → `socks5h://` and tearing down on `flush_runtime_pools`).

use diting_net::client::pool::{
    get_or_build_strict, ClientPoolRoute, ClientPoolSpec, ClientTlsProfile,
};

fn fetch_read_timeout_ms() -> u64 {
    std::env::var("DITING_FETCH_TIMEOUT_MS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(30_000)
}

/// Shared HTTP client lookup for JS-side `fetch()` / XHR / module loader.
/// Backed by the process-global `diting_net::client::pool` keyed by
/// `(runtime_id, route, timeouts, CA paths)`.
pub fn cached_request_client(proxy_url: Option<&str>) -> Result<diting_net::wire::Client, String> {
    cached_request_client_with_private(proxy_url, false)
}

pub fn cached_request_client_with_private(
    proxy_url: Option<&str>,
    allow_private_network: bool,
) -> Result<diting_net::wire::Client, String> {
    let route = match proxy_url {
        Some(proxy) => ClientPoolRoute::Proxied(proxy.to_string()),
        None => ClientPoolRoute::Direct {
            allow_private_network,
        },
    };
    let spec = ClientPoolSpec::stream(route, ClientTlsProfile::Plain, 10, fetch_read_timeout_ms());
    get_or_build_strict(spec).map(|c| (*c).clone())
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cached_request_client_validates_proxy_and_rebuilds_after_flush() {
        assert!(cached_request_client(Some("ftp://127.0.0.1:21")).is_err());
        assert!(cached_request_client(Some("socks5://127.0.0.1:18100")).is_ok());
        assert!(cached_request_client(None).is_ok());
        diting_net::flush_idle_pools();
        assert!(cached_request_client(None).is_ok());
    }
}
