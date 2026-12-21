//! Per-request wire client construction and proxy/SSRF guard helpers.

use std::sync::Arc;

use diting_wire::Client;
use url::Url;

use super::pool::{
    get_or_build_with_fallback, shared_plain_pool_enabled, ClientPoolRoute, ClientPoolSpec,
    ClientTlsProfile,
};
use super::{tuned_builder, HttpClient, SsrfGuardResolver};

/// Parse and validate a proxy URL before handing it to `diting_wire::Proxy`.
/// Rejects unsupported schemes (`socks://`, `ftp://`, etc.) and empty hosts
/// that `diting_wire::Proxy::all` would silently ignore (dropping
/// `SsrfGuardResolver` and connecting directly via `GaiResolver`), and upgrades
/// `socks4://` → `socks4a://` and `socks5://` → `socks5h://` so target DNS is
/// never resolved locally via unguarded `GaiResolver`.
pub(crate) fn validated_proxy(raw: &str) -> Result<diting_wire::Proxy, String> {
    let trimmed = raw.trim();
    let parsed = Url::parse(trimmed).map_err(|_| "malformed proxy URL".to_string())?;
    let host = parsed
        .host_str()
        .filter(|h| !h.is_empty())
        .ok_or_else(|| "proxy URL missing host".to_string())?;
    let _ = host;
    let normalized = match parsed.scheme().to_ascii_lowercase().as_str() {
        "http" | "https" | "socks4a" | "socks5h" => trimmed.to_string(),
        "socks4" => format!("socks4a://{}", &trimmed["socks4://".len()..]),
        "socks5" => format!("socks5h://{}", &trimmed["socks5://".len()..]),
        other => {
            return Err(format!("unsupported proxy scheme '{other}'"));
        }
    };
    diting_wire::Proxy::all(normalized.as_str()).map_err(|_| "invalid proxy URI".to_string())
}

pub(super) fn attach_proxy_or_ssrf_guard(
    mut builder: diting_wire::ClientBuilder,
    proxy_url: Option<&str>,
    allow_private_network: bool,
) -> diting_wire::ClientBuilder {
    let mut has_proxy = false;
    if let Some(proxy) = proxy_url {
        match validated_proxy(proxy) {
            Ok(p) => {
                builder = builder.proxy(p);
                has_proxy = true;
            }
            Err(e) => tracing::warn!(
                "proxy '{}' ignored ({}); falling back to SSRF-guarded direct client",
                crate::pipeline::redact_proxy_url(proxy),
                e
            ),
        }
    }
    if !has_proxy {
        builder = builder.dns_resolver(Arc::new(SsrfGuardResolver::new(Arc::new(
            std::sync::atomic::AtomicBool::new(allow_private_network),
        ))));
    }
    builder
}

impl HttpClient {
    /// The option set every plain (non-stealth) client shares — see
    /// [`tuned_builder`] (module level, also the shared-pool recipe).
    pub(super) async fn get_client(&self) -> &Client {
        &**self
            .client
            .get_or_init(|| async {
                if !self.fresh_pool && shared_plain_pool_enabled() {
                    let tls = if self.emulate_chrome {
                        ClientTlsProfile::ChromeDefault
                    } else {
                        ClientTlsProfile::Plain
                    };
                    let route = match self.proxy_url.as_deref() {
                        Some(p) => ClientPoolRoute::Proxied(p.to_string()),
                        None => ClientPoolRoute::Direct {
                            allow_private_network: self.effective_allow_private_network(),
                        },
                    };
                    return get_or_build_with_fallback(ClientPoolSpec::stream(
                        route, tls, 10, 30_000,
                    ));
                }
                // No manual Accept-Encoding header: with the gzip/brotli/
                // deflate/zstd features the client advertises and decodes on
                // its own, by the RESPONSE's Content-Encoding.
                let builder = attach_proxy_or_ssrf_guard(
                    tuned_builder(self.base_builder()),
                    self.proxy_url.as_deref(),
                    self.effective_allow_private_network(),
                );
                Arc::new(builder.build().expect("failed to build HTTP client"))
            })
            .await
    }

    /// Build (once) a direct-connect client with no upstream proxy.
    pub(super) async fn get_direct_client(&self) -> &Client {
        &**self
            .direct_client
            .get_or_init(|| async {
                if !self.fresh_pool && shared_plain_pool_enabled() {
                    let tls = if self.emulate_chrome {
                        ClientTlsProfile::ChromeDefault
                    } else {
                        ClientTlsProfile::Plain
                    };
                    return get_or_build_with_fallback(ClientPoolSpec::stream(
                        ClientPoolRoute::Direct {
                            allow_private_network: self.effective_allow_private_network(),
                        },
                        tls,
                        10,
                        30_000,
                    ));
                }
                Arc::new(
                    attach_proxy_or_ssrf_guard(
                        tuned_builder(self.base_builder()),
                        None,
                        self.effective_allow_private_network(),
                    )
                    .build()
                    .expect("failed to build direct HTTP client"),
                )
            })
            .await
    }

    pub(super) async fn get_insecure_client_arc(&self) -> Arc<Client> {
        self.insecure_client
            .get_or_init(|| async {
                let builder = attach_proxy_or_ssrf_guard(
                    tuned_builder(self.base_builder()).tls_cert_verification(false),
                    self.proxy_url.as_deref(),
                    self.effective_allow_private_network(),
                );
                Arc::new(
                    builder
                        .build()
                        .expect("failed to build insecure HTTP client"),
                )
            })
            .await
            .clone()
    }

    pub(super) async fn get_insecure_client(&self) -> &Client {
        &**self
            .insecure_client
            .get_or_init(|| async {
                let builder = attach_proxy_or_ssrf_guard(
                    tuned_builder(self.base_builder()).tls_cert_verification(false),
                    self.proxy_url.as_deref(),
                    self.effective_allow_private_network(),
                );
                Arc::new(
                    builder
                        .build()
                        .expect("failed to build insecure HTTP client"),
                )
            })
            .await
    }

    pub(super) async fn get_client_for(&self, url: &Url) -> (&Client, bool) {
        if self
            .ignore_cert_errors
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            return (self.get_insecure_client().await, self.proxy_url.is_some());
        }
        if self.proxy_url.is_some() {
            return (self.get_client().await, true);
        }
        if let Some(c) = self.get_auto_proxy_client(url).await {
            return (c, true);
        }
        (self.get_direct_client().await, false)
    }

    pub(super) async fn get_auto_proxy_client(&self, url: &Url) -> Option<&Client> {
        if !diting_env::env_knobs::should_auto_proxy(url.as_str()) {
            return None;
        }
        if !self.effective_allow_private_network() && !crate::env_allows_private_network() {
            match crate::client::ssrf::pre_vet_auto_proxy_host(url, false).await {
                crate::client::ssrf::AutoProxyVet::Allowed => {}
                crate::client::ssrf::AutoProxyVet::Blocked(_) => return None,
                crate::client::ssrf::AutoProxyVet::DeferredDns => {
                    if diting_env::routing::proxy_mode() != diting_env::routing::ProxyMode::All {
                        return None;
                    }
                }
            }
        }
        self.get_auto_proxy_client_raw().await
    }

    pub(super) async fn get_auto_proxy_client_raw(&self) -> Option<&Client> {
        let proxy = diting_env::env_knobs::proxy_from_env()?;
        self.auto_proxy_client
            .get_or_init(|| async move {
                if !self.fresh_pool && shared_plain_pool_enabled() {
                    let tls = if self.emulate_chrome {
                        ClientTlsProfile::ChromeDefault
                    } else {
                        ClientTlsProfile::Plain
                    };
                    return Some(get_or_build_with_fallback(ClientPoolSpec::stream(
                        ClientPoolRoute::Proxied(proxy.clone()),
                        tls,
                        10,
                        30_000,
                    )));
                }
                let Ok(p) = validated_proxy(&proxy) else {
                    tracing::warn!(
                        "auto-proxy URL '{}' is invalid; ignoring",
                        crate::pipeline::redact_proxy_url(&proxy)
                    );
                    return None;
                };
                let builder = tuned_builder(self.base_builder()).proxy(p);
                Some(std::sync::Arc::new(
                    builder
                        .build()
                        .expect("failed to build auto-proxy HTTP client"),
                ))
            })
            .await
            .as_ref()
            .map(|a| &**a)
    }
}
