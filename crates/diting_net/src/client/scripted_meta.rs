//! Scripted single-hop stealth helper returning `WireResponseMeta` alongside
//! `Response`, plus `NetError` split out of `client/mod.rs` to stay under the
//! 1,500-line cap.

use std::collections::HashMap;

use diting_wire::Method;
use url::Url;

use super::metadata::ResourceType;
use super::transport::FetchPipelineSpec;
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
        force_cross_site: bool,
    ) -> Option<Result<(Response, WireResponseMeta, bool), NetError>> {
        if !self.rides_stealth || validate_url(url, self.effective_allow_private_network()).is_err()
        {
            return None;
        }
        let mut spec = FetchPipelineSpec::standard(method.clone(), url, ResourceType::Fetch);
        spec.body = body;
        spec.content_type = content_type;
        spec.initiator_override = initiator_url;
        spec.request_headers = request_headers;
        spec.include_cookies = include_cookies;
        spec.follow_redirects = false;
        spec.auto_decompress = false;
        spec.force_cross_site = force_cross_site;
        Some(self.execute_fetch_pipeline(spec).await)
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
