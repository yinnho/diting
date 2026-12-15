//! Scripted single-hop stealth helper returning `WireResponseMeta` alongside
//! `Response`, plus `NetError` split out of `client/mod.rs` to stay under the
//! 1,500-line cap.

use std::collections::HashMap;
use std::sync::Arc;

use diting_wire::Method;
use url::Url;

use super::{validate_url, HttpClient, ResourceType, Response};
use crate::WireResponseMeta;

impl HttpClient {
    async fn synced_stealth_for_meta(&self) -> &Arc<crate::StealthHttpClient> {
        let stealth = self
            .stealth_transport
            .get_or_init(|| async {
                let profile = self
                    .tls_fingerprint
                    .as_deref()
                    .and_then(crate::parse_tls_fingerprint)
                    .unwrap_or_else(diting_env::chrome_target::target_tls_profile);
                let os = crate::emulation_os_for_ua(&self.user_agent.read().await.clone());
                let mut client = if self.fresh_pool {
                    crate::StealthHttpClient::with_proxy_and_emulation_fresh(
                        self.cookie_jar.clone(),
                        self.proxy_url.as_deref(),
                        Some(os),
                        profile,
                    )
                } else {
                    crate::StealthHttpClient::with_proxy_and_emulation(
                        self.cookie_jar.clone(),
                        self.proxy_url.as_deref(),
                        Some(os),
                        profile,
                    )
                };
                client.allow_private_network.store(
                    self.allow_private_network,
                    std::sync::atomic::Ordering::Relaxed,
                );
                client.block_trackers = self.block_trackers;
                Arc::new(client)
            })
            .await;
        let ua = self.user_agent.read().await.clone();
        if *stealth.user_agent.read().await != ua {
            stealth.set_user_agent(&ua).await;
        }
        let lang = self.accept_language.read().await.clone();
        let pinned = self.lang_pinned.load(std::sync::atomic::Ordering::Relaxed);
        if *stealth.accept_language.read().await != lang
            || stealth
                .lang_pinned
                .load(std::sync::atomic::Ordering::Relaxed)
                != pinned
        {
            stealth.restore_accept_language(&lang, pinned).await;
        }
        let extra = self.extra_headers.read().await.clone();
        if *stealth.extra_headers.read().await != extra {
            stealth.set_extra_headers(extra).await;
        }
        stealth.allow_private_network.store(
            self.allow_private_network,
            std::sync::atomic::Ordering::Relaxed,
        );
        stealth
    }

    async fn build_meta_cache_lookup_headers(
        &self,
        url: &Url,
        request_headers: Option<&HashMap<String, String>>,
        initiator_url: Option<&str>,
        include_cookies: bool,
    ) -> HashMap<String, String> {
        let mut out: HashMap<String, String> = HashMap::new();
        let has_ci =
            |m: &HashMap<String, String>, k: &str| m.keys().any(|x| x.eq_ignore_ascii_case(k));
        if let Some(hdrs) = request_headers {
            for (k, v) in hdrs {
                out.insert(k.to_ascii_lowercase(), v.clone());
            }
        }
        let extra = self.extra_headers.read().await.clone();
        for (k, v) in &extra {
            if let Some(wire_k) = super::metadata::extra_header_wire_name(k, false) {
                if !has_ci(&out, wire_k) {
                    out.insert(wire_k.to_ascii_lowercase(), v.clone());
                }
            }
        }
        if !has_ci(&out, "user-agent") {
            out.insert("user-agent".into(), self.user_agent.read().await.clone());
        }
        if !has_ci(&out, "accept-language") {
            let lang = crate::pipeline::effective_accept_language(
                url.as_str(),
                self.proxy_url.is_some(),
                &self.lang_pinned,
                &self.accept_language,
            )
            .await;
            out.insert("accept-language".into(), lang);
        }
        if !has_ci(&out, "accept-encoding") {
            out.insert(
                "accept-encoding".into(),
                crate::chrome_headers::ACCEPT_ENCODING.to_string(),
            );
        }
        if include_cookies && !has_ci(&out, "cookie") {
            let initiator = initiator_url.and_then(|s| Url::parse(s).ok());
            let cross_site = initiator
                .as_ref()
                .map(|i| !crate::site::is_same_site(i, url))
                .unwrap_or(false);
            let ctx = crate::cookies::SendContext::subresource(cross_site);
            let cookie = self.cookie_jar.get_cookie_header_for(url, &ctx);
            if !cookie.is_empty() {
                out.insert("cookie".into(), cookie);
            }
        }
        out
    }

    /// Single-hop scripted stealth request returning both the raw wire
    /// `Response` (un-decompressed so `fetch_walk` handles `Content-Encoding`,
    /// raw RFC 1951 deflate, and `encodedBodySize` uniformly) and its
    /// [`WireResponseMeta`].
    #[allow(clippy::too_many_arguments)]
    pub async fn scripted_stealth_single_hop_with_meta(
        &self,
        method: &Method,
        url: &Url,
        initiator_url: Option<&str>,
        body: Option<&[u8]>,
        content_type: Option<&str>,
        request_headers: Option<&HashMap<String, String>>,
        include_cookies: bool,
    ) -> Option<Result<(Response, WireResponseMeta, bool), NetError>> {
        if !self.rides_stealth {
            return None;
        }
        if validate_url(url, self.allow_private_network).is_err() {
            return None;
        }
        let is_cacheable_get = *method == Method::GET
            && body.is_none()
            && url.username().is_empty()
            && url.password().is_none();
        let mut conditional_headers: Option<HashMap<String, String>> = None;
        let mut revalidate_cached: Option<Response> = None;
        if is_cacheable_get {
            let lookup_hdrs = self
                .build_meta_cache_lookup_headers(
                    url,
                    request_headers,
                    initiator_url,
                    include_cookies,
                )
                .await;
            match self.cache_lookup(url.as_str(), Some(&lookup_hdrs), ResourceType::Fetch) {
                super::cache::CacheLookup::Fresh(cached) => {
                    let meta = WireResponseMeta {
                        status_text: None,
                        next_hop_protocol: String::new(),
                        content_encoding: cached
                            .header("content-encoding")
                            .unwrap_or("")
                            .trim()
                            .to_ascii_lowercase(),
                        encoded_body_size: Some(cached.body.len()),
                    };
                    return Some(Ok((cached, meta, true)));
                }
                super::cache::CacheLookup::Revalidate { cached, validators } => {
                    let mut merged = request_headers.cloned().unwrap_or_default();
                    for (v_name, v_val) in validators {
                        if !merged.keys().any(|k| k.eq_ignore_ascii_case(v_name)) {
                            merged.insert(v_name.to_string(), v_val);
                        }
                    }
                    conditional_headers = Some(merged);
                    revalidate_cached = Some(cached);
                }
                super::cache::CacheLookup::Miss => {}
            }
        }
        let eff_req_headers = conditional_headers.as_ref().or(request_headers);
        let stealth = self.synced_stealth_for_meta().await;
        let res = stealth
            .fetch_single_hop_with_meta(
                url,
                None,
                initiator_url,
                method.as_str(),
                body,
                content_type,
                eff_req_headers,
                include_cookies,
            )
            .await;
        match res {
            Ok((mut resp, meta)) => {
                if resp.status == 304 && resp.redirected_from.is_empty() {
                    if let Some(cached) = revalidate_cached.take() {
                        let wire_req = resp.request_headers.clone();
                        resp = self.cache_fulfill_not_modified(
                            url.as_str(),
                            Some(&resp.request_headers),
                            cached,
                            &resp.headers,
                            wire_req,
                            ResourceType::Fetch,
                        );
                        return Some(Ok((resp, meta, true)));
                    }
                } else if is_cacheable_get
                    && !matches!(resp.status, 301 | 302 | 303 | 307 | 308)
                    && meta.content_encoding.is_empty()
                {
                    self.cache_store(
                        url.as_str(),
                        Some(&resp.request_headers),
                        &resp,
                        ResourceType::Fetch,
                    );
                }
                Some(Ok((resp, meta, false)))
            }
            Err(e) => Some(Err(e)),
        }
    }

    pub async fn set_user_agent(&self, ua: &str) {
        *self.user_agent.write().await = ua.to_string();
    }

    pub async fn set_accept_language(&self, lang: &str) {
        *self.accept_language.write().await = lang.to_string();
        self.lang_pinned
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }

    pub async fn restore_accept_language(&self, lang: &str, pinned: bool) {
        *self.accept_language.write().await = lang.to_string();
        self.lang_pinned
            .store(pinned, std::sync::atomic::Ordering::Relaxed);
    }

    pub async fn set_extra_headers(&self, headers: HashMap<String, String>) {
        *self.extra_headers.write().await = headers;
    }

    pub fn active_requests(&self) -> u32 {
        self.in_flight.load(std::sync::atomic::Ordering::Relaxed)
    }
}

impl Default for HttpClient {
    fn default() -> Self {
        Self::new()
    }
}

impl NetError {
    /// How the request failed, where that is known.
    pub fn failure(&self) -> crate::NetFailure {
        match self {
            NetError::Transport { kind, .. } => kind.clone(),
            _ => crate::NetFailure::Other,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum NetError {
    #[error("Network error: {0}")]
    Network(String),

    /// A request that failed in transit: what happened, and the words for
    /// it. Reads exactly as [`NetError::Network`] does.
    #[error("Network error: {message}")]
    Transport {
        kind: crate::NetFailure,
        message: String,
    },

    #[error("Too many redirects: {0}")]
    TooManyRedirects(String),
}
