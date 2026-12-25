//! Single-source-of-truth HTTP transport pipeline parameterized by [`WireProfile`].
//!
//! Unifies plain, Chrome-plain, and full TLS/H2-emulated ("stealth") requests
//! under one hop loop, one header builder, one client-pool selector, one
//! `HostGate` circuit breaker, one RFC 7234 `HttpCache` integration, one
//! redirect resolver, and one streaming GET-with-redirects surface.

use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use diting_wire::header::{HeaderMap, HeaderName, HeaderValue, OrigHeaderMap, USER_AGENT};
use diting_wire::{Client, Method};
use url::Url;

use super::cache::CacheLookup;
use super::metadata::{self, ResourceType};
use super::observer::{CallbackRegistry, InterceptResolution, RedirectHop, RequestInfo};
use super::pool::{
    build_unpooled_with_ssrf_flag, get_or_build_with_fallback, shared_plain_pool_enabled,
    ClientPoolRoute, ClientPoolSpec, ClientTlsProfile,
};
use super::ssrf;
use super::{
    derive_client_hints, fetch_file_url, fire_response_callbacks, insert_header_map_overrides,
    record_redirect_hop_request, validate_url, HttpClient, InFlightDecrement, NetError, Response,
};
use crate::wreq_client::wreq_client_profile::{
    merge_orig_header_order, send_get_with_connection_reset_retry,
};
use crate::WireResponseMeta;

/// Wire-level TLS + HTTP header presentation profile for an [`HttpClient`] hop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WireProfile {
    /// Stock BoringSSL TLS handshake and standard browser headers.
    Plain,
    /// Chrome-emulated TLS handshake (`chrome_client_builder`) without custom
    /// HTTP/1.1 header-order or `Priority` shaping.
    ChromePlain,
    /// Full `diting_profiles` browser + platform TLS/H2 emulation, Chrome wire
    /// header ordering (`orig_headers`), `Priority`, and explicit
    /// `Accept-Encoding`.
    Emulated {
        profile: diting_profiles::Profile,
        platform: diting_profiles::Platform,
    },
}

impl WireProfile {
    fn pool_tls(self) -> ClientTlsProfile {
        match self {
            WireProfile::Plain => ClientTlsProfile::Plain,
            WireProfile::ChromePlain => ClientTlsProfile::ChromeDefault,
            WireProfile::Emulated { profile, platform } => {
                ClientTlsProfile::Emulated { profile, platform }
            }
        }
    }

    fn connect_timeout_secs(self) -> u64 {
        match self {
            WireProfile::Emulated { .. } => 5,
            WireProfile::Plain | WireProfile::ChromePlain => 10,
        }
    }

    pub(super) fn is_emulated(self) -> bool {
        matches!(self, WireProfile::Emulated { .. })
    }
}

/// Live streaming response returned by [`HttpClient::fetch_stream_with_redirects`].
pub struct StreamFetchResponse {
    pub response: diting_wire::Response,
    pub url: Url,
    pub redirected_from: Vec<Url>,
    pub redirect_hops: Vec<RedirectHop>,
    pub via_proxy: bool,
}

/// Internal specification driving [`HttpClient::execute_fetch_pipeline`].
pub(crate) struct FetchPipelineSpec<'a> {
    pub method: Method,
    pub url: &'a Url,
    pub body: Option<&'a [u8]>,
    pub content_type: Option<&'a str>,
    pub resource_type: ResourceType,
    pub referrer: Option<&'a str>,
    pub referrer_policy: Option<&'a str>,
    pub initiator_override: Option<&'a str>,
    pub request_headers: Option<&'a HashMap<String, String>>,
    pub include_cookies: bool,
    pub follow_redirects: bool,
    pub auto_decompress: bool,
    pub use_cache: bool,
    pub callbacks: Option<&'a CallbackRegistry>,
    pub intercept_request_id: Option<&'a str>,
    pub max_redirects: usize,
    pub block_trackers_override: Option<bool>,
    pub force_cross_site: bool,
}

impl<'a> FetchPipelineSpec<'a> {
    pub(crate) fn standard(method: Method, url: &'a Url, resource_type: ResourceType) -> Self {
        Self {
            method,
            url,
            body: None,
            content_type: None,
            resource_type,
            referrer: None,
            referrer_policy: None,
            initiator_override: None,
            request_headers: None,
            include_cookies: true,
            follow_redirects: true,
            auto_decompress: true,
            use_cache: true,
            callbacks: None,
            intercept_request_id: None,
            max_redirects: 20,
            block_trackers_override: None,
            force_cross_site: false,
        }
    }
}

impl HttpClient {
    /// Effective private-network opt-in combining the struct bool and live
    /// atomic flag shared with [`crate::StealthHttpClient`] and unpooled SSRF
    /// resolvers.
    pub(crate) fn effective_allow_private_network(&self) -> bool {
        self.allow_private_network || self.allow_private_network_atomic.load(Ordering::Relaxed)
    }

    /// Resolve the active [`WireProfile`] for a hop given the current UA.
    pub(crate) fn resolve_wire_profile(&self, ua: &str) -> WireProfile {
        if self.rides_stealth {
            let profile = self
                .emulation_override
                .or_else(|| {
                    self.tls_fingerprint
                        .as_deref()
                        .and_then(crate::parse_tls_fingerprint)
                })
                .unwrap_or_else(diting_env::chrome_target::target_tls_profile);
            let platform = self
                .os_override
                .unwrap_or_else(|| crate::emulation_os_for_ua(ua));
            WireProfile::Emulated { profile, platform }
        } else if self.emulate_chrome {
            WireProfile::ChromePlain
        } else {
            WireProfile::Plain
        }
    }

    /// Resolve a direct (SSRF-guarded) wire client for `profile`, pulling from
    /// the unified `client::pool` when pooled or a live-atomic-flag private
    /// client when `fresh_pool` is enabled.
    pub(crate) fn resolve_direct_wire_client(&self, profile: WireProfile) -> Arc<Client> {
        let allow_priv = self.effective_allow_private_network();
        let use_shared = !self.fresh_pool && (profile.is_emulated() || shared_plain_pool_enabled());
        if use_shared {
            return get_or_build_with_fallback(
                ClientPoolSpec::stream(
                    ClientPoolRoute::Direct {
                        allow_private_network: allow_priv,
                    },
                    profile.pool_tls(),
                    profile.connect_timeout_secs(),
                    30_000,
                )
                .with_isolation_id(self.cookie_jar.isolation_id()),
            );
        }
        let flag = Arc::clone(&self.allow_private_network_atomic);
        if allow_priv {
            flag.store(true, Ordering::Relaxed);
        }
        Arc::new(build_unpooled_with_ssrf_flag(
            ClientPoolSpec::stream(
                ClientPoolRoute::Direct {
                    allow_private_network: allow_priv,
                },
                profile.pool_tls(),
                profile.connect_timeout_secs(),
                30_000,
            ),
            Some(flag),
        ))
    }

    fn resolve_proxied_wire_client(&self, proxy_url: &str, profile: WireProfile) -> Arc<Client> {
        let use_shared = !self.fresh_pool && (profile.is_emulated() || shared_plain_pool_enabled());
        if use_shared {
            return get_or_build_with_fallback(
                ClientPoolSpec::stream(
                    ClientPoolRoute::Proxied(proxy_url.to_string()),
                    profile.pool_tls(),
                    profile.connect_timeout_secs(),
                    30_000,
                )
                .with_isolation_id(self.cookie_jar.isolation_id()),
            );
        }
        Arc::new(build_unpooled_with_ssrf_flag(
            ClientPoolSpec::stream(
                ClientPoolRoute::Proxied(proxy_url.to_string()),
                profile.pool_tls(),
                profile.connect_timeout_secs(),
                30_000,
            ),
            None,
        ))
    }

    async fn resolve_fresh_or_pooled_direct(&self, profile: WireProfile) -> Arc<Client> {
        let use_shared = !self.fresh_pool && (profile.is_emulated() || shared_plain_pool_enabled());
        if use_shared {
            return self.resolve_direct_wire_client(profile);
        }
        self.fresh_direct_client
            .get_or_init(|| async { self.resolve_direct_wire_client(profile) })
            .await
            .clone()
    }

    async fn resolve_fresh_or_pooled_proxy(
        &self,
        proxy_url: &str,
        profile: WireProfile,
        is_auto: bool,
    ) -> Arc<Client> {
        let use_shared = !self.fresh_pool && (profile.is_emulated() || shared_plain_pool_enabled());
        if use_shared {
            return self.resolve_proxied_wire_client(proxy_url, profile);
        }
        let slot = if is_auto {
            &self.fresh_auto_proxy_client
        } else {
            &self.fresh_proxied_client
        };
        slot.get_or_init(|| async { self.resolve_proxied_wire_client(proxy_url, profile) })
            .await
            .clone()
    }

    /// Resolve the active auto-proxy URL (live `proxy_from_env()` when no
    /// explicit proxy was configured).
    fn effective_auto_proxy_url(&self) -> Option<String> {
        if self.proxy_url.is_some() {
            return None;
        }
        diting_env::env_knobs::proxy_from_env()
    }

    /// Unified per-hop route planning, SSRF pre-vetting for proxied legs, and
    /// wire-client selection for all [`WireProfile`] variants.
    pub(super) async fn select_pipeline_clients(
        &self,
        url: &Url,
        subresource_initiator: Option<&str>,
        redirect_pinned_proxy: bool,
        is_idempotent: bool,
        profile: WireProfile,
    ) -> Result<
        (
            crate::hedge::HopPlan,
            Arc<Client>,
            Option<Arc<Client>>,
            bool,
            bool,
        ),
        NetError,
    > {
        let allow_priv = self.effective_allow_private_network();
        let eff_proxy = self.proxy_url_for(url.as_str());
        if self.ignore_cert_errors() {
            let via_proxy = eff_proxy.is_some();
            if via_proxy {
                match ssrf::pre_vet_auto_proxy_host(url, allow_priv).await {
                    ssrf::AutoProxyVet::Allowed => {}
                    ssrf::AutoProxyVet::Blocked(msg) => return Err(NetError::Network(msg)),
                    ssrf::AutoProxyVet::DeferredDns => {
                        return Err(NetError::Network(format!(
                            "SSRF guard: DNS pre-vet timed out for proxied host {}",
                            url.host_str().unwrap_or("")
                        )));
                    }
                }
            }
            let insecure = if via_proxy {
                self.get_insecure_client_arc().await
            } else {
                self.get_insecure_direct_client_arc().await
            };
            return Ok((
                crate::hedge::HopPlan::Single { via_proxy },
                insecure,
                None,
                via_proxy,
                false,
            ));
        }

        if let Some(proxy) = eff_proxy {
            match ssrf::pre_vet_auto_proxy_host(url, allow_priv).await {
                ssrf::AutoProxyVet::Allowed => {}
                ssrf::AutoProxyVet::Blocked(msg) => return Err(NetError::Network(msg)),
                ssrf::AutoProxyVet::DeferredDns => {
                    return Err(NetError::Network(format!(
                        "SSRF guard: DNS pre-vet timed out for proxied host {}",
                        url.host_str().unwrap_or("")
                    )));
                }
            }
            let c = self
                .resolve_fresh_or_pooled_proxy(proxy, profile, false)
                .await;
            return Ok((
                crate::hedge::HopPlan::Single { via_proxy: true },
                c,
                None,
                true,
                false,
            ));
        }
        if self.proxy_url.is_some() {
            let c = self.resolve_fresh_or_pooled_direct(profile).await;
            return Ok((
                crate::hedge::HopPlan::Single { via_proxy: false },
                c,
                None,
                false,
                false,
            ));
        }

        let auto_proxy_url = self.effective_auto_proxy_url();
        let has_auto_proxy = auto_proxy_url.is_some();
        let base_plan = crate::hedge::plan_auto_hop_with_initiator(
            url.as_str(),
            subresource_initiator,
            is_idempotent,
            has_auto_proxy,
        );
        let mut hop_plan = crate::hedge::enforce_redirect_proxy_coherence(
            url.as_str(),
            base_plan,
            redirect_pinned_proxy,
            is_idempotent,
            has_auto_proxy,
        );
        if !matches!(hop_plan, crate::hedge::HopPlan::Single { via_proxy: false }) {
            let vet = ssrf::pre_vet_auto_proxy_host(url, allow_priv).await;
            hop_plan = ssrf::apply_auto_proxy_vet_to_plan(hop_plan, vet)?;
        }

        let (primary, backup, via_proxy) = match hop_plan {
            crate::hedge::HopPlan::Single { via_proxy: true } => match auto_proxy_url.as_deref() {
                Some(p) => (
                    self.resolve_fresh_or_pooled_proxy(p, profile, true).await,
                    None,
                    true,
                ),
                None => (
                    self.resolve_fresh_or_pooled_direct(profile).await,
                    None,
                    false,
                ),
            },
            crate::hedge::HopPlan::Single { via_proxy: false } => (
                self.resolve_fresh_or_pooled_direct(profile).await,
                None,
                false,
            ),
            crate::hedge::HopPlan::FailoverOnly { primary_via_proxy }
            | crate::hedge::HopPlan::Hedge {
                primary_via_proxy, ..
            } => match auto_proxy_url.as_deref() {
                Some(p) if primary_via_proxy => {
                    let proxy_c = self.resolve_fresh_or_pooled_proxy(p, profile, true).await;
                    let direct_c = self.resolve_fresh_or_pooled_direct(profile).await;
                    (proxy_c, Some(direct_c), true)
                }
                Some(p) => {
                    let direct_c = self.resolve_fresh_or_pooled_direct(profile).await;
                    let proxy_c = self.resolve_fresh_or_pooled_proxy(p, profile, true).await;
                    (direct_c, Some(proxy_c), false)
                }
                None => (
                    self.resolve_fresh_or_pooled_direct(profile).await,
                    None,
                    false,
                ),
            },
        };
        Ok((hop_plan, primary, backup, via_proxy, has_auto_proxy))
    }

    /// Unified per-hop header assembly serving both plain and Chrome-emulated
    /// wire profiles, producing the exact [`HeaderMap`] used for cache lookup,
    /// request observers, and wire dispatch (plus `OrigHeaderMap` when emulated).
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn build_pipeline_hop_headers(
        &self,
        current_url: &Url,
        method: &Method,
        body_len: Option<usize>,
        content_type: Option<&str>,
        resource_type: ResourceType,
        initiator: Option<&Url>,
        referrer: Option<&str>,
        referrer_policy: Option<&str>,
        redirects: &[Url],
        via_proxy: bool,
        override_headers: Option<&HashMap<String, String>>,
        include_cookies: bool,
        redirect_crossed_origin: bool,
        redirect_crossed_site: bool,
        tainted_origin: bool,
        ever_cross_origin: bool,
        profile: WireProfile,
        ua: &str,
    ) -> (
        HeaderMap,
        crate::cookies::SendContext,
        bool,
        Option<OrigHeaderMap>,
    ) {
        let is_navigation = metadata::is_navigation(resource_type);
        let metadata::FetchMetadata {
            dest: fetch_dest,
            mode: fetch_mode,
            default_accept,
        } = metadata::metadata_for(resource_type);
        let (sec_ch_ua, platform) = derive_client_hints(ua);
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
            HeaderValue::from_str(ua).unwrap_or_else(|_| {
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
        let sfs = if profile.is_emulated() {
            crate::site::sec_fetch_site_for_chain(initiator, redirects, current_url)
        } else {
            crate::site::sec_fetch_site_with_chain_flags(
                initiator,
                current_url,
                redirect_crossed_site,
                redirect_crossed_origin || ever_cross_origin,
            )
        };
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
            let ref_value = match referrer_policy {
                Some(pol) => Self::compute_referer_for_policy(pol, src, None, current_url),
                None => Url::parse(src)
                    .ok()
                    .map(|source| Self::navigation_referrer(&source, current_url))
                    .unwrap_or_default(),
            };
            if !ref_value.is_empty() {
                if let Ok(v) = HeaderValue::from_str(&ref_value) {
                    headers.insert(diting_wire::header::REFERER, v);
                }
            }
            if let Ok(source) = Url::parse(src) {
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
        let omit_cookies = !include_cookies || cors_hop.as_ref().is_some_and(|(_, omit)| *omit);
        if !omit_cookies {
            let cookie_header = self
                .cookie_jar
                .get_cookie_header_for(current_url, &cookie_ctx);
            if let Some(val) = crate::cookies::cookie_header_value(&cookie_header) {
                headers.insert(diting_wire::header::COOKIE, val);
            }
        }

        // Chrome wire-shaping headers for Emulated profile (added before
        // `extra_headers` and `override_headers` so author/CDP overrides win).
        if profile.is_emulated() {
            headers.insert(
                diting_wire::header::ACCEPT_ENCODING,
                HeaderValue::from_static(crate::chrome_headers::ACCEPT_ENCODING),
            );
            headers.insert(
                HeaderName::from_static("priority"),
                HeaderValue::from_static(crate::chrome_headers::priority(resource_type)),
            );
        }

        // Owned clone of extra_headers so the RwLock guard is never held across awaits.
        let extra = self.extra_headers.read().await.clone();
        for (k, v) in extra.iter() {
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
            let is_first_hop = redirects.is_empty();
            if is_first_hop {
                insert_header_map_overrides(&mut headers, ov);
            } else {
                // On redirect hops preserve caller headers (stripping cross-origin
                // sensitive ones on cross-origin hops) without clobbering client
                // identity (`User-Agent`) or configured `extra_headers`.
                let filtered: HashMap<String, String> = ov
                    .iter()
                    .filter(|(k, _)| {
                        !(redirect_crossed_origin
                            && crate::pipeline::is_cross_origin_sensitive_header(k))
                            && !k.eq_ignore_ascii_case("user-agent")
                            && !extra.keys().any(|ek| ek.eq_ignore_ascii_case(k))
                    })
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect();
                insert_header_map_overrides(&mut headers, &filtered);
            }
        }

        if *method != Method::GET && *method != Method::HEAD {
            if !headers.contains_key(diting_wire::header::CONTENT_TYPE) {
                if let Some(ct) = content_type {
                    if let Ok(v) = HeaderValue::from_str(ct) {
                        headers.insert(diting_wire::header::CONTENT_TYPE, v);
                    }
                } else if body_len.is_some() && *method == Method::POST {
                    headers.insert(
                        diting_wire::header::CONTENT_TYPE,
                        HeaderValue::from_static("application/x-www-form-urlencoded"),
                    );
                }
            }
            if profile.is_emulated() && !headers.contains_key(diting_wire::header::CONTENT_LENGTH) {
                if let Ok(v) = HeaderValue::from_str(&body_len.unwrap_or(0).to_string()) {
                    headers.insert(diting_wire::header::CONTENT_LENGTH, v);
                }
            }
        }

        let orig_order = if profile.is_emulated() {
            let navigation = is_navigation
                || override_headers.is_some_and(|h| {
                    h.iter().any(|(k, v)| {
                        k.eq_ignore_ascii_case("sec-fetch-mode")
                            && v.eq_ignore_ascii_case("navigate")
                    })
                });
            let authored = override_headers
                .map(|h| crate::chrome_headers::has_author_headers(h.keys().map(|k| k.as_str())))
                .unwrap_or(false)
                || crate::chrome_headers::has_author_headers(extra.keys().map(|k| k.as_str()));
            let authored_accept = override_headers
                .and_then(|h| h.iter().find(|(k, _)| k.eq_ignore_ascii_case("accept")))
                .map(|(_, v)| v.trim() != "*/*")
                .unwrap_or(false);
            let base_order =
                crate::chrome_headers::header_order(navigation, authored, authored_accept);
            Some(merge_orig_header_order(base_order, override_headers))
        } else {
            None
        };

        (headers, cookie_ctx, omit_cookies, orig_order)
    }

    /// Single unified HTTP execution pipeline covering plain, Chrome-plain, and
    /// full TLS/H2-emulated stealth hops. Returns `(response, wire_meta,
    /// served_from_cache_or_304)`.
    pub(crate) async fn execute_fetch_pipeline(
        &self,
        spec: FetchPipelineSpec<'_>,
    ) -> Result<(Response, WireResponseMeta, bool), NetError> {
        self.check_offline(spec.url)?;
        let allow_priv = self.effective_allow_private_network();
        validate_url(spec.url, allow_priv)?;

        if spec.url.scheme() == "file" {
            let r = fetch_file_url(spec.url).await?;
            return Ok((r, WireResponseMeta::default(), false));
        }

        let block_trackers = spec.block_trackers_override.unwrap_or(self.block_trackers);
        if let Some(resp) =
            crate::pipeline::maybe_block_tracker(block_trackers, spec.url, spec.resource_type)
        {
            return Ok((resp, WireResponseMeta::default(), false));
        }

        let mut method = spec.method;
        let mut body = spec.body;
        let mut content_type = spec.content_type;
        let mut current_url = spec.url.clone();
        let mut redirects = Vec::new();
        let mut redirect_hops: Vec<RedirectHop> = Vec::new();
        if let Ok(mut slot) = self.last_failed_redirects.lock() {
            slot.clear();
        }

        let has_url_userinfo = !spec.url.username().is_empty() || spec.url.password().is_some();
        let can_use_cache = spec.use_cache
            && method == Method::GET
            && body.is_none()
            && !has_url_userinfo
            && spec.callbacks.and_then(|c| c.intercept_tx()).is_none();

        let effective_initiator = spec.initiator_override.or(spec.referrer);
        let parsed_initiator = effective_initiator.and_then(|s| Url::parse(s).ok());
        let is_navigation = metadata::is_navigation(spec.resource_type);

        let mut connect_retried = false;
        let mut body_read_retried = false;
        let mut body_override: Option<Vec<u8>> = None;
        let mut intercept_headers_override: Option<HashMap<String, String>> = None;
        let mut intercepted_once = false;
        let mut redirect_pinned_proxy = false;
        let mut redirect_crossed_origin = false;
        let mut ever_cross_origin = false;
        let mut tainted_origin = false;
        let mut active_referrer_policy: Option<String> = spec.referrer_policy.map(str::to_string);
        let mut hop_idx: usize = 0;

        while hop_idx < spec.max_redirects {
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

            let ua = self.user_agent.read().await.clone();
            let wire_profile = self.resolve_wire_profile(&ua);
            let is_idempotent = matches!(method, Method::GET | Method::HEAD);
            let subresource_initiator = (!is_navigation).then_some(effective_initiator).flatten();
            let (hop_plan, route_client, backup_client, via_proxy, has_auto_proxy) = self
                .select_pipeline_clients(
                    &current_url,
                    subresource_initiator,
                    redirect_pinned_proxy,
                    is_idempotent,
                    wire_profile,
                )
                .await?;

            let redirect_crossed_site = spec.force_cross_site
                || redirects
                    .iter()
                    .any(|u| !crate::site::is_same_site(u, &current_url));
            if parsed_initiator
                .as_ref()
                .is_some_and(|i| i.origin() != current_url.origin())
            {
                ever_cross_origin = true;
            }
            let is_first_hop = redirects.is_empty();
            let active_body_len = body_override.as_deref().or(body).map(|b| b.len());
            let (mut headers, cookie_ctx, omit_cookies, orig_order) = self
                .build_pipeline_hop_headers(
                    &current_url,
                    &method,
                    active_body_len,
                    content_type,
                    spec.resource_type,
                    parsed_initiator.as_ref(),
                    spec.referrer,
                    active_referrer_policy.as_deref(),
                    &redirects,
                    via_proxy,
                    spec.request_headers,
                    spec.include_cookies,
                    redirect_crossed_origin,
                    redirect_crossed_site,
                    tainted_origin,
                    ever_cross_origin,
                    wire_profile,
                    &ua,
                )
                .await;
            if let Some(ref ov_h) = intercept_headers_override {
                headers = HeaderMap::new();
                insert_header_map_overrides(&mut headers, ov_h);
            }

            let mut revalidate_state: Option<(Response, HashMap<String, String>)> = None;
            if can_use_cache && is_first_hop && hop_idx == 0 {
                let lookup_hdrs = crate::pipeline::snapshot_wire_headers(&headers);
                match self.cache_lookup(spec.url.as_str(), Some(&lookup_hdrs), spec.resource_type) {
                    CacheLookup::Fresh(cached) => {
                        let meta = WireResponseMeta {
                            status_text: None,
                            next_hop_protocol: String::new(),
                            content_encoding: cached
                                .header("content-encoding")
                                .unwrap_or("")
                                .trim()
                                .to_ascii_lowercase(),
                            encoded_body_size: Some(cached.body.len()),
                            first_interim_response_at: None,
                            final_response_headers_at: None,
                        };
                        return Ok((cached, meta, true));
                    }
                    CacheLookup::Revalidate { cached, validators } => {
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
                    CacheLookup::Miss => {}
                }
            }

            let mut wire_headers = crate::pipeline::snapshot_wire_headers(&headers);

            if spec.resource_type != ResourceType::Document && !intercepted_once {
                if let Some(cbs) = spec.callbacks {
                    if let Some(resolution) = cbs
                        .pause_for_intercept(
                            &current_url,
                            method.as_str(),
                            wire_headers.clone(),
                            body_override.as_deref().or(body).map(|b| b.to_vec()),
                            spec.resource_type,
                            spec.intercept_request_id.unwrap_or_default().to_string(),
                        )
                        .await
                    {
                        match resolution {
                            InterceptResolution::Fulfill {
                                status,
                                headers: h,
                                body: b,
                            } => {
                                return Ok((
                                    Response {
                                        url: current_url,
                                        status,
                                        headers: h,
                                        body: b,
                                        redirected_from: redirects,
                                        redirect_hops,
                                        request_headers: wire_headers,
                                        from_cache: false,
                                        via_proxy: false,
                                    },
                                    WireResponseMeta::default(),
                                    false,
                                ));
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
                                intercepted_once = true;
                                if let Some(h) = new_headers {
                                    headers = HeaderMap::new();
                                    insert_header_map_overrides(&mut headers, &h);
                                    wire_headers = crate::pipeline::snapshot_wire_headers(&headers);
                                    intercept_headers_override = Some(h);
                                }
                                if let Some(m) = new_method {
                                    method = m.parse().unwrap_or(Method::GET);
                                }
                                if let Some(b) = new_body {
                                    body_override = Some(b);
                                }
                                if let Some(u) = new_url {
                                    current_url = super::doc_intercept::parse_intercept_url(
                                        &u,
                                        self.effective_allow_private_network(),
                                    )?;
                                    hop_idx += 1;
                                    continue;
                                }
                            }
                            InterceptResolution::Auth { .. } => {}
                        }
                    }
                }
            }

            let fire_request = match spec.callbacks {
                Some(cbs) if cbs.has_request_callbacks().await => Some(cbs),
                _ => None,
            };
            if let Some(cbs) = fire_request {
                let info = RequestInfo {
                    url: current_url.clone(),
                    method: method.as_str().to_string(),
                    headers: wire_headers.clone(),
                    resource_type: spec.resource_type,
                };
                cbs.fire_request(&info).await;
            }

            let send_body = body_override.as_deref().or(body);
            let backup_headers = backup_client.as_ref().map(|_| headers.clone());
            let mut req_builder = route_client
                .request(method.clone(), current_url.as_str())
                .headers(headers);
            if !spec.auto_decompress {
                req_builder = req_builder
                    .gzip(false)
                    .deflate(false)
                    .brotli(false)
                    .zstd(false);
            }
            if let Some(ref orig) = orig_order {
                req_builder = req_builder.orig_headers(orig.clone());
            }
            if let Some(b) = send_body {
                req_builder = req_builder.body(b.to_vec());
            }
            let first_interim_slot: Arc<std::sync::Mutex<Option<std::time::Instant>>> =
                Arc::new(std::sync::Mutex::new(None));
            {
                let slot_cl = Arc::clone(&first_interim_slot);
                req_builder = req_builder.on_informational(move |_status| {
                    if let Ok(mut g) = slot_cl.lock() {
                        g.get_or_insert_with(std::time::Instant::now);
                    }
                });
            }

            self.in_flight.fetch_add(1, Ordering::Relaxed);
            let _in_flight = InFlightDecrement(Some(self.in_flight.clone()));
            let send_res = self
                .send_pipeline_hop(
                    hop_plan,
                    via_proxy,
                    req_builder,
                    backup_client.as_deref(),
                    backup_headers.as_ref(),
                    orig_order.as_ref(),
                    &method,
                    &current_url,
                    spec.auto_decompress,
                )
                .await;
            let (resp, mut actual_via_proxy) = match send_res {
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
                        hop_idx += 1;
                        continue;
                    }
                    let kind = crate::classify_transport(&e);
                    let trips_host_gate = matches!(
                        kind,
                        crate::NetFailure::ConnectionRefused
                            | crate::NetFailure::ConnectionReset
                            | crate::NetFailure::TimedOut
                            | crate::NetFailure::NameNotResolved
                            | crate::NetFailure::EmptyResponse
                    );
                    if trips_host_gate
                        && crate::host_gate::breaker_enabled()
                        && !ssrf::is_ssrf_error(&e)
                    {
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
                    self.record_failed_redirects(redirect_hops);
                    return Err(crate::pipeline::transport_error(
                        &e,
                        kind,
                        &current_url,
                        self.proxy_url.as_deref(),
                        wire_profile.is_emulated(),
                    ));
                }
            };
            drop(_in_flight);

            let mut status = resp.status();
            let mut wire_meta = crate::extract_wire_response_meta(&resp);
            wire_meta.first_interim_response_at = first_interim_slot.lock().ok().and_then(|g| *g);
            crate::pipeline::absorb_set_cookies(
                &self.cookie_jar,
                resp.headers(),
                &current_url,
                &cookie_ctx,
                !omit_cookies,
            );
            let mut response_headers =
                crate::collect_response_headers_with_ext(resp.headers(), resp.extensions());

            if status.as_u16() == 304 && redirects.is_empty() {
                if let Some((cached, req_hdrs)) = revalidate_state.take() {
                    let response = self.cache_fulfill_not_modified(
                        spec.url.as_str(),
                        Some(&req_hdrs),
                        cached,
                        &response_headers,
                        wire_headers,
                        spec.resource_type,
                    );
                    if let Some(cbs) = spec.callbacks {
                        fire_response_callbacks(cbs, &method, spec.resource_type, &response).await;
                    }
                    return Ok((response, wire_meta, true));
                }
            }

            if !spec.follow_redirects {
                if crate::pipeline::is_redirect_status(status.as_u16())
                    && resp.headers().contains_key(diting_wire::header::LOCATION)
                {
                    let response = Response {
                        url: current_url,
                        status: status.as_u16(),
                        headers: response_headers,
                        body: Vec::new(),
                        redirected_from: redirects,
                        redirect_hops,
                        request_headers: wire_headers,
                        from_cache: false,
                        via_proxy: actual_via_proxy,
                    };
                    return Ok((response, wire_meta, false));
                }
            } else if let Some(redirect) = crate::pipeline::resolve_redirect(
                status,
                resp.headers(),
                &current_url,
                self.effective_allow_private_network(),
                &mut redirects,
                &mut redirect_hops,
            )? {
                record_redirect_hop_request(&mut redirect_hops, &method, &wire_headers, send_body);
                if let Some(rp_val) = resp
                    .headers()
                    .get("referrer-policy")
                    .and_then(|v| v.to_str().ok())
                    .and_then(Self::last_valid_referrer_policy_token)
                {
                    active_referrer_policy = Some(rp_val);
                }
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
                    method = Method::GET;
                    body = None;
                    body_override = None;
                    content_type = None;
                }
                hop_idx += 1;
                continue;
            }

            let backup_body_plan = if !via_proxy && is_idempotent {
                if let (Some(backup_client), Some(b_hdrs)) =
                    (backup_client.clone(), backup_headers.clone())
                {
                    let backup_lang = crate::pipeline::effective_accept_language(
                        current_url.as_str(),
                        true,
                        &self.lang_pinned,
                        &self.accept_language,
                    )
                    .await;
                    let primary_auto_lang = crate::pipeline::effective_accept_language(
                        current_url.as_str(),
                        false,
                        &self.lang_pinned,
                        &self.accept_language,
                    )
                    .await;
                    let override_lang = b_hdrs
                        .get(diting_wire::header::ACCEPT_LANGUAGE)
                        .and_then(|v| v.to_str().ok())
                        .is_none_or(|v| v == primary_auto_lang);
                    let b_url = current_url.clone();
                    let b_method = method.clone();
                    let b_orig = orig_order.clone();
                    let auto_dec = spec.auto_decompress;
                    Some(move || async move {
                        let t0 = std::time::Instant::now();
                        let mut hdrs = b_hdrs;
                        if override_lang {
                            if let Ok(v) = HeaderValue::from_str(&backup_lang) {
                                hdrs.insert(diting_wire::header::ACCEPT_LANGUAGE, v);
                            }
                        }
                        let mut b = backup_client
                            .request(b_method, b_url.as_str())
                            .headers(hdrs);
                        if !auto_dec {
                            b = b.gzip(false).deflate(false).brotli(false).zstd(false);
                        }
                        if let Some(orig) = b_orig {
                            b = b.orig_headers(orig);
                        }
                        let br = send_get_with_connection_reset_retry(b, &b_url)
                            .await
                            .map_err(crate::pipeline::BodyReadError::Transport)?;
                        let bs = br.status();
                        let b_meta = crate::extract_wire_response_meta(&br);
                        let bh = br.headers().clone();
                        let bb = crate::pipeline::read_response_body_capped(
                            br,
                            crate::pipeline::response_body_byte_limit(),
                        )
                        .await?;
                        let b_ms = t0.elapsed().as_millis().min(u32::MAX as u128) as u32;
                        Ok((bs, bh, b_meta, bb, b_ms))
                    })
                } else {
                    None
                }
            } else {
                None
            };

            let skip_denied_attachment_body = spec.resource_type == ResourceType::Document
                && self
                    .deny_attachment_body
                    .load(std::sync::atomic::Ordering::Acquire)
                && response_headers.iter().any(|(k, v)| {
                    k.eq_ignore_ascii_case("content-disposition")
                        && v.trim_start()
                            .to_ascii_lowercase()
                            .starts_with("attachment")
                });
            let body_bytes = if skip_denied_attachment_body {
                drop(resp);
                Vec::new()
            } else {
                match crate::pipeline::read_hedged_direct_body(
                    &current_url,
                    hop_plan,
                    via_proxy,
                    has_auto_proxy,
                    resp,
                    backup_body_plan,
                )
                .await
                {
                    Ok((bytes, Some((b_status, b_raw_headers, b_meta)))) => {
                        status = b_status;
                        wire_meta = b_meta;
                        crate::pipeline::absorb_set_cookies(
                            &self.cookie_jar,
                            &b_raw_headers,
                            &current_url,
                            &cookie_ctx,
                            !omit_cookies,
                        );
                        response_headers = crate::collect_response_headers(&b_raw_headers);
                        actual_via_proxy = true;
                        if spec.follow_redirects {
                            if let Some(redirect) = crate::pipeline::resolve_redirect(
                                b_status,
                                &b_raw_headers,
                                &current_url,
                                self.effective_allow_private_network(),
                                &mut redirects,
                                &mut redirect_hops,
                            )? {
                                record_redirect_hop_request(
                                    &mut redirect_hops,
                                    &method,
                                    &wire_headers,
                                    send_body,
                                );
                                redirect_pinned_proxy = true;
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
                                    method = Method::GET;
                                    body = None;
                                    body_override = None;
                                    content_type = None;
                                }
                                hop_idx += 1;
                                continue;
                            }
                        }
                        bytes
                    }
                    Ok((bytes, None)) => bytes,
                    Err(crate::pipeline::BodyReadError::TooLarge { limit }) => {
                        return Err(NetError::Network(format!(
                            "Response body exceeded maximum allowed size ({limit} bytes)"
                        )));
                    }
                    Err(crate::pipeline::BodyReadError::ExcessiveContentEncoding {
                        layers,
                        max,
                    }) => {
                        return Err(NetError::Network(format!(
                            "Response Content-Encoding exceeded maximum allowed layers ({layers} > {max})"
                        )));
                    }
                    Err(crate::pipeline::BodyReadError::Transport(e))
                        if e.is_timeout() && !body_read_retried && is_idempotent =>
                    {
                        body_read_retried = true;
                        tracing::debug!(%current_url, "retrying GET after body read timeout");
                        hop_idx += 1;
                        continue;
                    }
                    Err(crate::pipeline::BodyReadError::Transport(e)) => {
                        return Err(NetError::Transport {
                            kind: crate::classify_transport(&e),
                            message: format!("Failed to read body: {}", e),
                        });
                    }
                }
            };

            if !spec.auto_decompress {
                wire_meta.encoded_body_size = Some(body_bytes.len());
            }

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
                && response.url == *spec.url
                && !final_has_userinfo
                && !crate::pipeline::is_redirect_status(response.status)
                && (spec.auto_decompress || wire_meta.content_encoding.is_empty())
            {
                self.cache_store(
                    spec.url.as_str(),
                    Some(&response.request_headers),
                    &response,
                    spec.resource_type,
                );
            }

            if let Some(cbs) = spec.callbacks {
                fire_response_callbacks(cbs, &method, spec.resource_type, &response).await;
            }

            return Ok((response, wire_meta, false));
        }

        Err(NetError::TooManyRedirects(spec.url.to_string()))
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn send_pipeline_hop(
        &self,
        hop_plan: crate::hedge::HopPlan,
        via_proxy: bool,
        req_builder: diting_wire::RequestBuilder,
        backup_client: Option<&Client>,
        backup_headers: Option<&HeaderMap>,
        orig_order: Option<&OrigHeaderMap>,
        method: &Method,
        current_url: &Url,
        auto_decompress: bool,
    ) -> Result<(diting_wire::Response, bool), diting_wire::Error> {
        let is_idempotent = matches!(*method, Method::GET | Method::HEAD);
        if !is_idempotent {
            return req_builder.send().await.map(|r| (r, via_proxy));
        }
        let (Some(backup_client), Some(hdrs)) = (backup_client, backup_headers) else {
            return send_get_with_connection_reset_retry(req_builder, current_url)
                .await
                .map(|r| (r, via_proxy));
        };
        let primary_auto_lang = crate::pipeline::effective_accept_language(
            current_url.as_str(),
            via_proxy,
            &self.lang_pinned,
            &self.accept_language,
        )
        .await;
        let primary_is_auto = hdrs
            .get(diting_wire::header::ACCEPT_LANGUAGE)
            .and_then(|v| v.to_str().ok())
            .is_none_or(|v| v == primary_auto_lang);
        let backup_lang = crate::pipeline::effective_accept_language(
            current_url.as_str(),
            !via_proxy,
            &self.lang_pinned,
            &self.accept_language,
        )
        .await;
        let mut b_headers = hdrs.clone();
        if primary_is_auto {
            if let Ok(v) = HeaderValue::from_str(&backup_lang) {
                b_headers.insert(diting_wire::header::ACCEPT_LANGUAGE, v);
            }
        }
        let b_method = method.clone();
        let b_url = current_url.clone();
        let b_orig = orig_order.cloned();
        let primary_fut = send_get_with_connection_reset_retry(req_builder, current_url);
        let make_backup = || {
            let mut b = backup_client
                .request(b_method, b_url.as_str())
                .headers(b_headers);
            if !auto_decompress {
                b = b.gzip(false).deflate(false).brotli(false).zstd(false);
            }
            if let Some(orig) = b_orig {
                b = b.orig_headers(orig);
            }
            async move { send_get_with_connection_reset_retry(b, &b_url).await }
        };
        crate::pipeline::run_hedged_hop(current_url, hop_plan, via_proxy, primary_fut, make_backup)
            .await
    }
}
