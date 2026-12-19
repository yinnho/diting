//! Stealth-transport delegation for [`HttpClient`]: the `rides_stealth` leg
//! of `fetch_with_method_traced` and the `#116` stealth-first scripted hop.

use std::collections::HashMap;
use std::sync::Arc;

use diting_wire::Method;
use url::Url;

use super::{
    validate_url, CallbackRegistry, HttpClient, InFlightDecrement, InterceptResolution, NetError,
    RequestInfo, ResourceType, Response,
};

pub(super) enum ScriptedCachePrep {
    Fresh(Box<Response>),
    Fetch {
        is_cacheable_get: bool,
        conditional_headers: Option<HashMap<String, String>>,
        revalidate_cached: Option<Box<Response>>,
    },
}

impl HttpClient {
    /// The stealth-context arm of the `fetch*` entry points: same request on
    /// the emulating transport — per-class Fetch-Metadata, Chrome header
    /// order and Priority come from the stealth walk, which also re-validates
    /// SSRF per hop and stores cookies. The transport has no observer hook,
    /// so callbacks fire here with the headers that actually went out, and
    /// the in-flight counter the settle loop reads covers it like the plain
    /// path.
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
        self.check_offline(url)?;
        if self.rides_stealth && url.scheme() != "file" {
            return self
                .fetch_via_stealth(
                    method,
                    url,
                    body,
                    None,
                    override_headers,
                    callbacks,
                    ResourceType::Document,
                    referrer,
                    None,
                )
                .await;
        }
        self.fetch_with_method_traced_inner(
            method,
            url,
            body,
            None,
            override_headers,
            callbacks,
            ResourceType::Document,
            referrer,
            None,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn fetch_via_stealth(
        &self,
        method: Method,
        url: &Url,
        body: Option<&[u8]>,
        content_type: Option<&str>,
        initial_headers: Option<&HashMap<String, String>>,
        callbacks: Option<&CallbackRegistry>,
        resource_type: ResourceType,
        referrer: Option<&str>,
        intercept_request_id: Option<&str>,
    ) -> Result<Response, NetError> {
        let mut method = method;
        let mut current_url = url.clone();
        let mut body_override: Option<Vec<u8>> = None;
        let mut header_override: Option<HashMap<String, String>> = initial_headers.cloned();
        if resource_type != ResourceType::Document {
            if let Some(cbs) = callbacks {
                if let Some(resolution) = cbs
                    .pause_for_intercept(
                        &current_url,
                        method.as_str(),
                        HashMap::new(),
                        body.map(|b| b.to_vec()),
                        resource_type,
                        intercept_request_id.unwrap_or_default().to_string(),
                    )
                    .await
                {
                    match resolution {
                        InterceptResolution::Fulfill {
                            status,
                            headers: h,
                            body: b,
                        } => {
                            return Ok(Response {
                                url: current_url,
                                status,
                                headers: h,
                                body: b,
                                redirected_from: Vec::new(),
                                redirect_hops: Vec::new(),
                                request_headers: HashMap::new(),
                                from_cache: false,
                                via_proxy: false,
                            });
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
                            if let Some(m) = new_method {
                                method = m.parse().unwrap_or(Method::GET);
                            }
                            if let Some(h) = new_headers {
                                header_override = Some(h);
                            }
                            if let Some(b) = new_body {
                                body_override = Some(b);
                            }
                            if let Some(u) = new_url {
                                current_url = super::doc_intercept::parse_intercept_url(
                                    &u,
                                    self.allow_private_network,
                                )?;
                            }
                        }
                        InterceptResolution::Auth { .. } => {}
                    }
                }
            }
        }
        let eff_body: Option<&[u8]> = body_override.as_deref().or(body);
        let is_cacheable_get = method == Method::GET
            && eff_body.is_none()
            && callbacks.and_then(|c| c.intercept_tx()).is_none()
            && current_url.username().is_empty()
            && current_url.password().is_none();
        let mut revalidate_cached: Option<Response> = None;
        if is_cacheable_get {
            let (cors_origin, omit_cookies) = match super::metadata::cross_origin_cors(
                resource_type,
                referrer.and_then(|s| Url::parse(s).ok()).as_ref(),
                &current_url,
            ) {
                Some((origin, omit)) => (Some(origin), omit),
                None => (None, false),
            };
            let lookup_hdrs = self
                .stealth_cache_lookup_headers(
                    &current_url,
                    header_override.as_ref(),
                    resource_type,
                    cors_origin,
                    referrer,
                    None,
                    !omit_cookies,
                )
                .await;
            match self.cache_lookup(current_url.as_str(), Some(&lookup_hdrs), resource_type) {
                super::cache::CacheLookup::Fresh(cached) => return Ok(cached),
                super::cache::CacheLookup::Revalidate { cached, validators } => {
                    let hdrs = header_override.get_or_insert_with(HashMap::new);
                    for (v_name, v_val) in validators {
                        if !hdrs.keys().any(|k| k.eq_ignore_ascii_case(v_name)) {
                            hdrs.insert(v_name.to_string(), v_val);
                        }
                    }
                    revalidate_cached = Some(cached);
                }
                super::cache::CacheLookup::Miss => {}
            }
        }
        // Mirror the plain path's default for a POST with a body.
        let content_type = (eff_body.is_some() && method == Method::POST)
            .then(|| content_type.unwrap_or("application/x-www-form-urlencoded"));
        let stealth = self.synced_stealth_transport().await;
        self.in_flight
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let in_flight = InFlightDecrement(Some(self.in_flight.clone()));
        let resp = stealth
            .fetch_inner(
                &current_url,
                referrer,
                None,
                method.clone(),
                eff_body,
                content_type,
                header_override.as_ref(),
                true,
                resource_type,
            )
            .await;
        drop(in_flight);
        let mut resp = resp?;
        if resp.status == 304 && resp.redirected_from.is_empty() {
            if let Some(cached) = revalidate_cached.take() {
                let wire_req = resp.request_headers.clone();
                resp = self.cache_fulfill_not_modified(
                    current_url.as_str(),
                    Some(&resp.request_headers),
                    cached,
                    &resp.headers,
                    wire_req,
                    resource_type,
                );
            }
        } else if is_cacheable_get {
            self.cache_store(
                current_url.as_str(),
                Some(&resp.request_headers),
                &resp,
                resource_type,
            );
        }
        if let Some(cbs) = callbacks {
            if cbs.has_request_callbacks().await || cbs.has_response_callbacks().await {
                let info = RequestInfo {
                    url: resp.url.clone(),
                    method: method.as_str().to_string(),
                    headers: resp.request_headers.clone(),
                    resource_type,
                };
                cbs.fire_request(&info).await;
                cbs.fire_response(&info, &resp).await;
            }
        }
        Ok(resp)
    }

    /// The stealth transport with this client's current identity (UA,
    /// Accept-Language, extra headers) copied in — they can change after
    /// the transport was built.
    pub(super) async fn synced_stealth_transport(&self) -> &Arc<crate::StealthHttpClient> {
        let stealth = self.stealth_transport().await;
        // Fast read-only checks avoid taking 3 exclusive write locks on every
        // concurrent stealth request when identity/headers are unchanged.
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

    /// #116 transport-layer fix: the stealth-first scripted hop. On a
    /// stealth page the JS fetch()/XHR attempt rides the wreq emulation
    /// stack — the same TLS fingerprint the navigation above it presented
    /// — BEFORE the plain client: one cookie jar behind one JA3, not two.
    ///
    /// Returns `None` when the stealth posture doesn't apply (a plain
    /// context) and the caller keeps its plain path unchanged. `Some(Ok)`
    /// is a complete response — redirects walked, cookies sent and stored,
    /// every hop re-validated against SSRF inside the stealth walk — and
    /// `Some(Err)` means the stealth stack was tried and failed; the
    /// caller then falls through to plain.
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
    /// initiating document without overriding the hop's resolved `Referer`
    /// policy (e.g. `Referrer-Policy: no-referrer`).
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

    /// Shared pre-hop cache lookup/revalidation preparation for scripted stealth
    /// fetches.
    pub(super) async fn prepare_scripted_stealth_cache(
        &self,
        method: &Method,
        url: &Url,
        initiator_url: Option<&str>,
        body: Option<&[u8]>,
        request_headers: Option<&HashMap<String, String>>,
        include_cookies: bool,
    ) -> ScriptedCachePrep {
        let is_cacheable_get = *method == Method::GET
            && body.is_none()
            && url.username().is_empty()
            && url.password().is_none();
        if !is_cacheable_get {
            return ScriptedCachePrep::Fetch {
                is_cacheable_get: false,
                conditional_headers: None,
                revalidate_cached: None,
            };
        }
        let lookup_hdrs = self
            .stealth_cache_lookup_headers(
                url,
                request_headers,
                ResourceType::Fetch,
                None,
                None,
                initiator_url,
                include_cookies,
            )
            .await;
        match self.cache_lookup(url.as_str(), Some(&lookup_hdrs), ResourceType::Fetch) {
            super::cache::CacheLookup::Fresh(cached) => ScriptedCachePrep::Fresh(Box::new(cached)),
            super::cache::CacheLookup::Revalidate { cached, validators } => {
                let mut merged = request_headers.cloned().unwrap_or_default();
                for (v_name, v_val) in validators {
                    if !merged.keys().any(|k| k.eq_ignore_ascii_case(v_name)) {
                        merged.insert(v_name.to_string(), v_val);
                    }
                }
                ScriptedCachePrep::Fetch {
                    is_cacheable_get: true,
                    conditional_headers: Some(merged),
                    revalidate_cached: Some(Box::new(cached)),
                }
            }
            super::cache::CacheLookup::Miss => ScriptedCachePrep::Fetch {
                is_cacheable_get: true,
                conditional_headers: None,
                revalidate_cached: None,
            },
        }
    }

    /// Shared post-hop 304 fulfillment / cache storage for scripted stealth
    /// fetches. Returns `true` when `resp` was replaced by a revalidated 304 hit.
    pub(super) fn finish_scripted_stealth_cache(
        &self,
        url: &Url,
        is_cacheable_get: bool,
        allow_store: bool,
        revalidate_cached: Option<Box<Response>>,
        resp: &mut Response,
    ) -> bool {
        if resp.status == 304 && resp.redirected_from.is_empty() {
            if let Some(cached) = revalidate_cached {
                let wire_req = resp.request_headers.clone();
                *resp = self.cache_fulfill_not_modified(
                    url.as_str(),
                    Some(&resp.request_headers),
                    *cached,
                    &resp.headers,
                    wire_req,
                    ResourceType::Fetch,
                );
                return true;
            }
        } else if is_cacheable_get && allow_store {
            self.cache_store(
                url.as_str(),
                Some(&resp.request_headers),
                resp,
                ResourceType::Fetch,
            );
        }
        false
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
            ScriptedCachePrep::Fresh(cached) => return Some(Ok(*cached)),
            ScriptedCachePrep::Fetch {
                is_cacheable_get,
                conditional_headers,
                revalidate_cached,
            } => (is_cacheable_get, conditional_headers, revalidate_cached),
        };
        let eff_req_headers = conditional_headers.as_ref().or(request_headers);
        let stealth = self.synced_stealth_transport().await;
        let mut res = if follow_redirects {
            stealth
                .fetch_with_body_and_initiator(
                    url,
                    None,
                    initiator_url,
                    method.as_str(),
                    body,
                    content_type,
                    eff_req_headers,
                    include_cookies,
                )
                .await
        } else {
            stealth
                .fetch_single_hop_with_body_and_initiator(
                    url,
                    None,
                    initiator_url,
                    method.as_str(),
                    body,
                    content_type,
                    eff_req_headers,
                    include_cookies,
                )
                .await
        };
        if let Ok(resp) = &mut res {
            let allow_store =
                follow_redirects || !matches!(resp.status, 301 | 302 | 303 | 307 | 308);
            self.finish_scripted_stealth_cache(
                url,
                is_cacheable_get,
                allow_store,
                revalidate_cached,
                resp,
            );
        }
        Some(res)
    }

    /// Assemble the outbound headers that `wreq_client::fetch_inner` will send
    /// for a cacheable GET so `Vary:` checks (`Accept-Encoding`, `Accept`,
    /// `Accept-Language`, `User-Agent`, `Origin`, `Cookie`, `Referer`,
    /// `Sec-Fetch-*`, `extra_headers`) match the wire snapshot recorded at
    /// store time.
    #[allow(clippy::too_many_arguments)]
    async fn stealth_cache_lookup_headers(
        &self,
        url: &Url,
        base: Option<&HashMap<String, String>>,
        resource_type: ResourceType,
        cors_origin: Option<String>,
        referrer: Option<&str>,
        initiator_url: Option<&str>,
        include_cookies: bool,
    ) -> HashMap<String, String> {
        let mut hdrs = base.cloned().unwrap_or_default();
        let has_ci = |map: &HashMap<String, String>, name: &str| {
            map.keys().any(|k| k.eq_ignore_ascii_case(name))
        };
        if let Some(origin) = cors_origin {
            if !has_ci(&hdrs, "origin") {
                hdrs.insert("origin".to_string(), origin);
            }
        }
        let is_nav = super::metadata::is_navigation(resource_type);
        let meta = super::metadata::metadata_for(resource_type);
        let eff_init = initiator_url.or(referrer);
        let parsed_init = eff_init.and_then(|s| Url::parse(s).ok());
        if let Some(ref_val) = referrer.filter(|r| !r.is_empty()) {
            if !has_ci(&hdrs, "referer") {
                hdrs.insert("referer".to_string(), ref_val.to_string());
            }
        }
        if !has_ci(&hdrs, "sec-fetch-dest") {
            hdrs.insert("sec-fetch-dest".to_string(), meta.dest.to_string());
        }
        if !has_ci(&hdrs, "sec-fetch-mode") {
            hdrs.insert("sec-fetch-mode".to_string(), meta.mode.to_string());
        }
        if !has_ci(&hdrs, "sec-fetch-site") {
            hdrs.insert(
                "sec-fetch-site".to_string(),
                crate::site::sec_fetch_site(parsed_init.as_ref(), url).to_string(),
            );
        }
        if include_cookies && !has_ci(&hdrs, "cookie") {
            let cross_site = parsed_init
                .as_ref()
                .map(|i| !crate::site::is_same_site(i, url))
                .unwrap_or(false);
            let ctx = if is_nav {
                crate::cookies::SendContext::navigation(cross_site, true)
            } else {
                crate::cookies::SendContext::subresource(cross_site)
            };
            let cookie_val = self.cookie_jar.get_cookie_header_for(url, &ctx);
            if !cookie_val.is_empty() {
                hdrs.insert("cookie".to_string(), cookie_val);
            }
        }
        for (k, v) in self.extra_headers.read().await.iter() {
            let Some(wire_k) = super::metadata::extra_header_wire_name(k, is_nav) else {
                continue;
            };
            if !has_ci(&hdrs, wire_k) {
                hdrs.insert(wire_k.to_string(), v.clone());
            }
        }
        if !has_ci(&hdrs, "user-agent") {
            hdrs.insert(
                "user-agent".to_string(),
                self.user_agent.read().await.clone(),
            );
        }
        if !has_ci(&hdrs, "accept-language") {
            let via_proxy = self.proxy_url.is_some();
            let lang = crate::pipeline::effective_accept_language(
                url.as_str(),
                via_proxy,
                &self.lang_pinned,
                &self.accept_language,
            )
            .await;
            hdrs.insert("accept-language".to_string(), lang);
        }
        if !has_ci(&hdrs, "accept") {
            hdrs.insert("accept".to_string(), meta.default_accept.to_string());
        }
        if !has_ci(&hdrs, "accept-encoding") {
            hdrs.insert(
                "accept-encoding".to_string(),
                crate::chrome_headers::ACCEPT_ENCODING.to_string(),
            );
        }
        hdrs
    }

    /// Build the stealth transport on first need, mirroring this client's
    /// cookie jar, proxy, private-network and tracker-blocking posture. It bakes the page's
    pub fn take_last_failed_redirects(&self) -> Vec<crate::RedirectHop> {
        let mut hops = self
            .last_failed_redirects
            .lock()
            .map(|mut slot| std::mem::take(&mut *slot))
            .unwrap_or_default();
        if hops.is_empty() {
            if let Some(stealth) = self.stealth_transport.get() {
                if let Ok(mut slot) = stealth.last_failed_redirects.lock() {
                    hops = std::mem::take(&mut *slot);
                }
            }
        }
        hops
    }

    /// Own handshake posture — the context `tls_fingerprint` profile and the
    /// UA-derived platform — instead of the stock chrome-target default, so
    /// the scripted hop never swaps one JA3-mismatch tell for another (#116).
    async fn stealth_transport(&self) -> &Arc<crate::StealthHttpClient> {
        self.stealth_transport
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
            .await
    }
}
