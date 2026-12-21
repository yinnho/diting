//! Thin stealth entry points on [`HttpClient`] delegating directly into the
//! unified [`super::transport`] pipeline (zero duplicate `StealthHttpClient`
//! state sync or guesswork header assembly).

use std::collections::HashMap;

use diting_wire::Method;
use url::Url;

use super::transport::FetchPipelineSpec;
use super::{validate_url, CallbackRegistry, HttpClient, NetError, ResourceType, Response};

impl HttpClient {
    /// Fetch a Document with optional `Fetch.continueRequest` overrides.
    #[allow(clippy::too_many_arguments)]
    pub async fn fetch_document_with_overrides(
        &self,
        method: Method,
        url: &Url,
        body: Option<&[u8]>,
        override_headers: Option<&HashMap<String, String>>,
        callbacks: Option<&CallbackRegistry>,
        referrer: Option<&str>,
    ) -> Result<Response, NetError> {
        let mut spec = FetchPipelineSpec::standard(method, url, ResourceType::Document);
        spec.body = body;
        spec.request_headers = override_headers;
        spec.callbacks = callbacks;
        spec.referrer = referrer;
        self.execute_fetch_pipeline(spec).await.map(|(r, _, _)| r)
    }

    /// #116 transport-layer fix: the stealth-first scripted hop. On a
    /// stealth page the JS fetch()/XHR attempt rides the emulated TLS/H2
    /// wire profile — the same fingerprint the navigation above it presented —
    /// BEFORE the plain client: one cookie jar behind one JA3, not two.
    ///
    /// Returns `None` when the stealth posture doesn't apply (a plain context).
    #[allow(clippy::too_many_arguments)]
    pub async fn scripted_stealth_hop(
        &self,
        method: &Method,
        url: &Url,
        body: Option<&[u8]>,
        content_type: Option<&str>,
        request_headers: Option<&HashMap<String, String>>,
        include_cookies: bool,
    ) -> Option<Result<Response, NetError>> {
        self.scripted_stealth_hop_with_initiator(
            method,
            url,
            None,
            body,
            content_type,
            request_headers,
            include_cookies,
        )
        .await
    }

    /// Like [`Self::scripted_stealth_hop`], carrying the initiating document's
    /// URL (`initiator_url`) so SameSite cookie context, redirect-hop
    /// `Sec-Fetch-Site`, and subresource proxy route coherence match the
    /// initiating document without overriding the hop's resolved `Referer`.
    #[allow(clippy::too_many_arguments)]
    pub async fn scripted_stealth_hop_with_initiator(
        &self,
        method: &Method,
        url: &Url,
        initiator_url: Option<&str>,
        body: Option<&[u8]>,
        content_type: Option<&str>,
        request_headers: Option<&HashMap<String, String>>,
        include_cookies: bool,
    ) -> Option<Result<Response, NetError>> {
        self.scripted_stealth_hop_inner(
            method,
            url,
            initiator_url,
            body,
            content_type,
            request_headers,
            include_cookies,
            true,
        )
        .await
    }

    /// Single-hop variant of [`Self::scripted_stealth_hop_with_initiator`] that
    /// never follows 3xx redirects internally so Fetch/XHR and CORS preflight
    /// can inspect every redirect response before sending the next hop.
    #[allow(clippy::too_many_arguments)]
    pub async fn scripted_stealth_single_hop_with_initiator(
        &self,
        method: &Method,
        url: &Url,
        initiator_url: Option<&str>,
        body: Option<&[u8]>,
        content_type: Option<&str>,
        request_headers: Option<&HashMap<String, String>>,
        include_cookies: bool,
    ) -> Option<Result<Response, NetError>> {
        self.scripted_stealth_hop_inner(
            method,
            url,
            initiator_url,
            body,
            content_type,
            request_headers,
            include_cookies,
            false,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn scripted_stealth_hop_inner(
        &self,
        method: &Method,
        url: &Url,
        initiator_url: Option<&str>,
        body: Option<&[u8]>,
        content_type: Option<&str>,
        request_headers: Option<&HashMap<String, String>>,
        include_cookies: bool,
        follow_redirects: bool,
    ) -> Option<Result<Response, NetError>> {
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
        spec.follow_redirects = follow_redirects;
        Some(self.execute_fetch_pipeline(spec).await.map(|(r, _, _)| r))
    }

    /// Drain the redirect trail recorded by the most recent failed fetch.
    pub fn take_last_failed_redirects(&self) -> Vec<crate::RedirectHop> {
        self.last_failed_redirects
            .lock()
            .map(|mut slot| std::mem::take(&mut *slot))
            .unwrap_or_default()
    }
}
