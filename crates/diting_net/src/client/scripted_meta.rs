//! Scripted single-hop stealth helper returning `WireResponseMeta` alongside
//! `Response`, plus `NetError` split out of `client/mod.rs` to stay under the
//! 1,500-line cap.

use std::collections::HashMap;

use diting_wire::Method;
use url::Url;

use super::{validate_url, HttpClient, Response};
use crate::WireResponseMeta;

impl HttpClient {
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
        if !self.rides_stealth || validate_url(url, self.allow_private_network).is_err() {
            return None;
        }
        let (is_cacheable_get, conditional_headers, revalidate_cached) = match self
            .prepare_scripted_stealth_cache(
                method,
                url,
                initiator_url,
                body,
                request_headers,
                include_cookies,
            )
            .await
        {
            super::stealth::ScriptedCachePrep::Fresh(cached) => {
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
                return Some(Ok((*cached, meta, true)));
            }
            super::stealth::ScriptedCachePrep::Fetch {
                is_cacheable_get,
                conditional_headers,
                revalidate_cached,
            } => (is_cacheable_get, conditional_headers, revalidate_cached),
        };
        let eff_req_headers = conditional_headers.as_ref().or(request_headers);
        let stealth = self.synced_stealth_transport().await;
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
                let allow_store = !matches!(resp.status, 301 | 302 | 303 | 307 | 308)
                    && meta.content_encoding.is_empty();
                let from_304 = self.finish_scripted_stealth_cache(
                    url,
                    is_cacheable_get,
                    allow_store,
                    revalidate_cached,
                    &mut resp,
                );
                Some(Ok((resp, meta, from_304)))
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
