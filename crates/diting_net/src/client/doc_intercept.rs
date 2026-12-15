//! Per-hop CDP `Fetch.enable` interception for top-level Document navigations:
//! Request-stage pauses on every redirect hop, 401 server auth challenges
//! (`Fetch.authRequired`), and Response-stage pauses (`Fetch.requestPaused`
//! with `responseStatusCode`/`responseHeaders`/`responseBody`).

use std::collections::HashMap;

use diting_wire::header::{HeaderMap, HeaderName, HeaderValue, USER_AGENT};
use diting_wire::Method;
use url::Url;

use super::metadata::{metadata_for, FetchMetadata, ResourceType};
use super::observer::{
    CallbackRegistry, InterceptResolution, InterceptedRequest, RequestInfo,
    INTERCEPT_RESOLUTION_TIMEOUT_MS,
};
use super::{fetch_file_url, validate_url, HttpClient, InFlightDecrement, NetError, Response};
use crate::chrome_headers::derive_client_hints;
use crate::RedirectHop;

/// Map a CDP `Fetch.failRequest` `errorReason` string to a typed [`NetError`].
pub fn map_intercept_fail(reason: &str) -> NetError {
    match reason {
        "BlockedByClient" => NetError::Transport {
            kind: crate::NetFailure::BlockedByClient,
            message: "net::ERR_BLOCKED_BY_CLIENT".to_string(),
        },
        "Aborted" => NetError::Transport {
            kind: crate::NetFailure::Aborted,
            message: "net::ERR_ABORTED".to_string(),
        },
        "TimedOut" => NetError::Transport {
            kind: crate::NetFailure::TimedOut,
            message: "net::ERR_TIMED_OUT".to_string(),
        },
        "ConnectionRefused" => NetError::Transport {
            kind: crate::NetFailure::ConnectionRefused,
            message: "net::ERR_CONNECTION_REFUSED".to_string(),
        },
        "ConnectionReset" => NetError::Transport {
            kind: crate::NetFailure::ConnectionReset,
            message: "net::ERR_CONNECTION_RESET".to_string(),
        },
        "InternetDisconnected" => NetError::Transport {
            kind: crate::NetFailure::InternetDisconnected,
            message: "net::ERR_INTERNET_DISCONNECTED".to_string(),
        },
        "NameNotResolved" => NetError::Transport {
            kind: crate::NetFailure::NameNotResolved,
            message: "net::ERR_NAME_NOT_RESOLVED".to_string(),
        },
        other => NetError::Network(format!("request blocked by client, reason: {other}")),
    }
}

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

async fn send_pause(
    tx: &tokio::sync::mpsc::UnboundedSender<InterceptedRequest>,
    request: InterceptedRequest,
) -> Option<InterceptResolution> {
    let (resolver, rx) = tokio::sync::oneshot::channel();
    let req = InterceptedRequest {
        resolver,
        ..request
    };
    tx.send(req).ok()?;
    let timeout_ms = INTERCEPT_RESOLUTION_TIMEOUT_MS.load(std::sync::atomic::Ordering::Relaxed);
    match tokio::time::timeout(std::time::Duration::from_millis(timeout_ms), rx).await {
        Ok(Ok(resolution)) => Some(resolution),
        Ok(Err(_)) | Err(_) => None,
    }
}

pub(super) fn parse_intercept_url(raw: &str, allow_private_network: bool) -> Result<Url, NetError> {
    let parsed = Url::parse(raw)
        .map_err(|e| NetError::Network(format!("Intercept rewrite to unparseable URL: {e}")))?;
    validate_url(&parsed, allow_private_network)?;
    Ok(parsed)
}

impl HttpClient {
    /// Execute a top-level Document navigation with per-hop Request interception,
    /// 401 server auth challenge (`Fetch.authRequired`), and Response-stage
    /// interception (`Fetch.requestPaused` with `responseStatusCode`).
    #[allow(clippy::too_many_arguments)]
    pub async fn fetch_document_intercepted(
        &self,
        initial_method: Method,
        url: &Url,
        initial_body: Option<Vec<u8>>,
        initial_content_type: Option<&str>,
        callbacks: &CallbackRegistry,
        referrer: Option<&str>,
        doc_intercept_id: &str,
    ) -> Result<Response, NetError> {
        if self.is_offline() && url.scheme() != "file" && url.scheme() != "data" {
            return Err(NetError::Transport {
                kind: crate::NetFailure::InternetDisconnected,
                message: "net::ERR_INTERNET_DISCONNECTED".to_string(),
            });
        }
        validate_url(url, self.allow_private_network)?;
        let Some(tx) = callbacks.intercept_tx() else {
            return self
                .fetch_document_with_overrides(
                    initial_method,
                    url,
                    initial_body.as_deref(),
                    None,
                    Some(callbacks),
                    referrer,
                )
                .await;
        };

        let mut method = initial_method;
        let mut body = initial_body;
        let mut content_type = initial_content_type.map(str::to_string);
        let mut current_url = url.clone();
        let mut redirects: Vec<Url> = Vec::new();
        let mut redirect_hops: Vec<RedirectHop> = Vec::new();
        let mut redirect_crossed_origin = false;
        if let Ok(mut slot) = self.last_failed_redirects.lock() {
            slot.clear();
        }
        let initiator = referrer.and_then(|s| Url::parse(s).ok());
        let FetchMetadata {
            dest: fetch_dest,
            mode: fetch_mode,
            default_accept,
        } = metadata_for(ResourceType::Document);

        for _redirect_count in 0..20 {
            let mut override_headers: Option<HashMap<String, String>> = None;
            let redirect_crossed_site = redirects
                .iter()
                .any(|u| !crate::site::is_same_site(u, &current_url));
            let (_, pre_via_proxy) = self.get_client_for(&current_url).await;
            let (pre_hdr_map, _) = self
                .build_doc_hop_headers(
                    &current_url,
                    &method,
                    body.is_some(),
                    content_type.as_deref(),
                    initiator.as_ref(),
                    referrer,
                    pre_via_proxy,
                    default_accept,
                    fetch_dest,
                    fetch_mode,
                    None,
                    None,
                    redirect_crossed_origin,
                    redirect_crossed_site,
                )
                .await;
            let pause_headers = crate::pipeline::snapshot_wire_headers(&pre_hdr_map);
            let (dummy_tx, _) = tokio::sync::oneshot::channel();
            if let Some(resolution) = send_pause(
                &tx,
                InterceptedRequest {
                    url: current_url.to_string(),
                    method: method.as_str().to_string(),
                    headers: pause_headers.clone(),
                    post_data: body.clone(),
                    resource_type: "Document".to_string(),
                    request_id: doc_intercept_id.to_string(),
                    initial_url: Some(url.to_string()),
                    redirect_hops: redirect_hops.clone(),
                    response_status: None,
                    response_headers: None,
                    response_body: None,
                    resolver: dummy_tx,
                },
            )
            .await
            {
                match resolution {
                    InterceptResolution::Fulfill {
                        status,
                        headers,
                        body: resp_body,
                    } => {
                        return Ok(Response {
                            url: current_url,
                            status,
                            headers,
                            body: resp_body,
                            redirected_from: redirects,
                            redirect_hops,
                            request_headers: pause_headers,
                            from_cache: false,
                            via_proxy: false,
                        });
                    }
                    InterceptResolution::Fail { reason } => {
                        self.record_failed_redirects(redirect_hops);
                        return Err(map_intercept_fail(&reason));
                    }
                    InterceptResolution::Continue {
                        url: new_url,
                        method: new_method,
                        headers: new_headers,
                        body: new_body,
                    } => {
                        if let Some(u) = new_url {
                            current_url = parse_intercept_url(&u, self.allow_private_network)?;
                        }
                        if let Some(m) = new_method {
                            if let Ok(parsed) = m.parse() {
                                method = parsed;
                            }
                        }
                        if let Some(h) = new_headers {
                            override_headers = Some(h);
                        }
                        if let Some(b) = new_body {
                            body = Some(b);
                        }
                    }
                    InterceptResolution::Auth { .. } => {}
                }
            }

            if current_url.scheme() == "file" {
                return fetch_file_url(&current_url).await;
            }

            let mut auth_header: Option<String> = None;
            let mut initial_wire_headers: Option<HashMap<String, String>> = None;
            let mut auth_rounds = 0u8;
            let (
                status,
                mut response_headers,
                mut body_bytes,
                mut wire_headers,
                raw_headers_for_redir,
                hop_via_proxy,
            ) = loop {
                let (client, via_proxy) = self.get_client_for(&current_url).await;
                let (headers, cookie_ctx) = self
                    .build_doc_hop_headers(
                        &current_url,
                        &method,
                        body.is_some(),
                        content_type.as_deref(),
                        initiator.as_ref(),
                        referrer,
                        via_proxy,
                        default_accept,
                        fetch_dest,
                        fetch_mode,
                        override_headers.as_ref(),
                        auth_header.as_deref(),
                        redirect_crossed_origin,
                        redirect_crossed_site,
                    )
                    .await;

                let wire_headers = crate::pipeline::snapshot_wire_headers(&headers);
                if initial_wire_headers.is_none() {
                    initial_wire_headers = Some(wire_headers.clone());
                }
                let mut req_builder = client
                    .request(method.clone(), current_url.as_str())
                    .headers(headers);
                if let Some(ref b) = body {
                    req_builder = req_builder.body(b.clone());
                }

                self.in_flight
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let in_flight = InFlightDecrement(Some(self.in_flight.clone()));
                let resp = match req_builder.send().await {
                    Ok(resp) => {
                        crate::progress::mark_response_started();
                        resp
                    }
                    Err(e) => {
                        drop(in_flight);
                        let kind = crate::classify_transport(&e);
                        self.record_failed_redirects(redirect_hops);
                        return Err(crate::pipeline::transport_error(
                            &e,
                            kind,
                            &current_url,
                            self.proxy_url.as_deref(),
                            false,
                        ));
                    }
                };
                drop(in_flight);

                let status = resp.status();
                crate::pipeline::absorb_set_cookies(
                    &self.cookie_jar,
                    resp.headers(),
                    &current_url,
                    &cookie_ctx,
                    true,
                );
                let raw_hdrs = resp.headers().clone();
                let resp_headers = crate::collect_response_headers(&raw_hdrs);
                let resp_bytes = if status.is_redirection() {
                    Vec::new()
                } else {
                    crate::pipeline::read_response_body_capped(
                        resp,
                        crate::pipeline::response_body_byte_limit(),
                    )
                    .await
                    .map_err(|err| match err {
                        crate::pipeline::BodyReadError::TooLarge { limit } => NetError::Network(
                            format!("Response body exceeded maximum allowed size ({limit} bytes)"),
                        ),
                        crate::pipeline::BodyReadError::ExcessiveContentEncoding {
                            layers,
                            max,
                        } => NetError::Network(format!(
                            "Response Content-Encoding exceeded maximum allowed layers ({layers} > {max})"
                        )),
                        crate::pipeline::BodyReadError::Transport(e) => NetError::Transport {
                            kind: crate::classify_transport(&e),
                            message: format!("Failed to read body: {e}"),
                        },
                    })?
                };

                if status.as_u16() == 401 && auth_rounds < 5 {
                    auth_rounds += 1;
                    let (dummy_tx, _) = tokio::sync::oneshot::channel();
                    match send_pause(
                        &tx,
                        InterceptedRequest {
                            url: current_url.to_string(),
                            method: method.as_str().to_string(),
                            headers: wire_headers.clone(),
                            post_data: body.clone(),
                            resource_type: "Document".to_string(),
                            request_id: doc_intercept_id.to_string(),
                            initial_url: Some(url.to_string()),
                            redirect_hops: redirect_hops.clone(),
                            response_status: Some(401),
                            response_headers: Some(resp_headers.clone()),
                            response_body: None,
                            resolver: dummy_tx,
                        },
                    )
                    .await
                    {
                        Some(InterceptResolution::Auth {
                            username: Some(u),
                            password,
                            cancel: false,
                        }) => {
                            let cred = format!("{u}:{}", password.unwrap_or_default());
                            auth_header = Some(format!("Basic {}", base64_encode(cred.as_bytes())));
                            continue;
                        }
                        Some(InterceptResolution::Fail { reason }) => {
                            self.record_failed_redirects(redirect_hops);
                            return Err(map_intercept_fail(&reason));
                        }
                        Some(InterceptResolution::Fulfill {
                            status: f_status,
                            headers: f_headers,
                            body: f_body,
                        }) => {
                            return Ok(Response {
                                url: current_url,
                                status: f_status,
                                headers: f_headers,
                                body: f_body,
                                redirected_from: redirects,
                                redirect_hops,
                                request_headers: initial_wire_headers.unwrap_or(wire_headers),
                                from_cache: false,
                                via_proxy: false,
                            });
                        }
                        _ => {
                            break (
                                status,
                                resp_headers,
                                resp_bytes,
                                initial_wire_headers.unwrap_or(wire_headers),
                                raw_hdrs,
                                via_proxy,
                            );
                        }
                    }
                }
                break (
                    status,
                    resp_headers,
                    resp_bytes,
                    initial_wire_headers.unwrap_or(wire_headers),
                    raw_hdrs,
                    via_proxy,
                );
            };

            if let Some(redirect) = crate::pipeline::resolve_redirect(
                status,
                &raw_headers_for_redir,
                &current_url,
                self.allow_private_network,
                &mut redirects,
                &mut redirect_hops,
            )? {
                if let Some(hop) = redirect_hops.last_mut() {
                    hop.request_method = Some(method.as_str().to_string());
                    hop.request_headers = Some(wire_headers.clone());
                    hop.request_post_data = body
                        .as_deref()
                        .filter(|b| !b.is_empty())
                        .map(|b| String::from_utf8_lossy(b).into_owned());
                }
                if current_url.origin() != redirect.next_url.origin() {
                    redirect_crossed_origin = true;
                }
                current_url = redirect.next_url;
                if redirect.downgrade_to_get {
                    method = Method::GET;
                    body = None;
                    content_type = None;
                }
                continue;
            }

            let mut final_status = status.as_u16();
            let (dummy_tx, _) = tokio::sync::oneshot::channel();
            if let Some(resolution) = send_pause(
                &tx,
                InterceptedRequest {
                    url: current_url.to_string(),
                    method: method.as_str().to_string(),
                    headers: wire_headers.clone(),
                    post_data: body.clone(),
                    resource_type: "Document".to_string(),
                    request_id: doc_intercept_id.to_string(),
                    initial_url: Some(url.to_string()),
                    redirect_hops: redirect_hops.clone(),
                    response_status: Some(final_status),
                    response_headers: Some(response_headers.clone()),
                    response_body: Some(body_bytes.clone()),
                    resolver: dummy_tx,
                },
            )
            .await
            {
                match resolution {
                    InterceptResolution::Fail { reason } => {
                        self.record_failed_redirects(redirect_hops);
                        return Err(map_intercept_fail(&reason));
                    }
                    InterceptResolution::Fulfill {
                        status: f_status,
                        headers: f_headers,
                        body: f_body,
                    } => {
                        final_status = f_status;
                        response_headers = f_headers;
                        body_bytes = f_body;
                    }
                    InterceptResolution::Continue {
                        headers: new_headers,
                        body: new_body,
                        ..
                    } => {
                        if let Some(mut h) = new_headers {
                            wire_headers.insert(
                                "__diting_raw_status".to_string(),
                                final_status.to_string(),
                            );
                            if let Ok(raw_json) = serde_json::to_string(&response_headers) {
                                wire_headers
                                    .insert("__diting_raw_resp_headers".to_string(), raw_json);
                            }
                            if let Some(override_code) = h
                                .remove("__diting_override_status")
                                .and_then(|s| s.parse::<u16>().ok())
                            {
                                final_status = override_code;
                            }
                            if !h.is_empty() {
                                response_headers = h;
                            }
                        }
                        if let Some(b) = new_body {
                            body_bytes = b;
                        }
                    }
                    InterceptResolution::Auth { .. } => {}
                }
            }

            let response = Response {
                url: current_url,
                status: final_status,
                headers: response_headers,
                body: body_bytes,
                redirected_from: redirects,
                redirect_hops,
                request_headers: wire_headers,
                from_cache: false,
                via_proxy: hop_via_proxy,
            };
            if callbacks.has_response_callbacks().await {
                let info = RequestInfo {
                    url: response.url.clone(),
                    method: method.as_str().to_string(),
                    headers: response.headers.clone(),
                    resource_type: ResourceType::Document,
                };
                callbacks.fire_response(&info, &response).await;
            }
            return Ok(response);
        }

        Err(NetError::TooManyRedirects(current_url.to_string()))
    }

    #[allow(clippy::too_many_arguments)]
    async fn build_doc_hop_headers(
        &self,
        current_url: &Url,
        method: &Method,
        has_body: bool,
        content_type: Option<&str>,
        initiator: Option<&Url>,
        referrer: Option<&str>,
        via_proxy: bool,
        default_accept: &'static str,
        fetch_dest: &'static str,
        fetch_mode: &'static str,
        override_headers: Option<&HashMap<String, String>>,
        auth_header: Option<&str>,
        redirect_crossed_origin: bool,
        redirect_crossed_site: bool,
    ) -> (HeaderMap, crate::cookies::SendContext) {
        let ua = self.user_agent.read().await.clone();
        let (sec_ch_ua, platform) = derive_client_hints(&ua);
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
            HeaderValue::from_str(&ua).unwrap_or_else(|_| {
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
        let sfs = if redirect_crossed_site {
            "cross-site"
        } else {
            crate::site::sec_fetch_site(initiator, current_url)
        };
        headers.insert(
            HeaderName::from_static("sec-fetch-site"),
            HeaderValue::from_str(sfs).unwrap(),
        );
        headers.insert(
            HeaderName::from_static("sec-fetch-user"),
            HeaderValue::from_static("?1"),
        );
        headers.insert(
            HeaderName::from_static("upgrade-insecure-requests"),
            HeaderValue::from_static("1"),
        );
        if let Some(src) = referrer {
            if let Ok(source) = Url::parse(src) {
                let ref_value = Self::navigation_referrer(&source, current_url);
                if !ref_value.is_empty() {
                    if let Ok(v) = HeaderValue::from_str(&ref_value) {
                        headers.insert(diting_wire::header::REFERER, v);
                    }
                }
                if *method != Method::GET
                    && *method != Method::HEAD
                    && !headers.contains_key(diting_wire::header::ORIGIN)
                {
                    let origin_value = source.origin().ascii_serialization();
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
        let cookie_ctx = crate::cookies::SendContext::navigation(
            cross_site,
            *method == Method::GET || *method == Method::HEAD,
        );
        let cookie_header = self
            .cookie_jar
            .get_cookie_header_for(current_url, &cookie_ctx);
        if let Some(val) = crate::cookies::cookie_header_value(&cookie_header) {
            headers.insert(diting_wire::header::COOKIE, val);
        }
        for (k, v) in self.extra_headers.read().await.iter() {
            let Some(wire_k) = super::metadata::extra_header_wire_name(k, true) else {
                continue;
            };
            if redirect_crossed_origin && crate::pipeline::is_cross_origin_sensitive_header(wire_k)
            {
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
            for (k, v) in ov {
                if let (Ok(name), Ok(val)) = (
                    HeaderName::from_bytes(k.as_bytes()),
                    HeaderValue::from_str(v),
                ) {
                    headers.insert(name, val);
                }
            }
        }
        if has_body && *method == Method::POST {
            let ct = content_type
                .and_then(|s| HeaderValue::from_str(s).ok())
                .unwrap_or_else(|| HeaderValue::from_static("application/x-www-form-urlencoded"));
            headers.insert(diting_wire::header::CONTENT_TYPE, ct);
        }
        if let Some(auth) = auth_header {
            if let Ok(val) = HeaderValue::from_str(auth) {
                headers.insert(diting_wire::header::AUTHORIZATION, val);
            }
        }
        (headers, cookie_ctx)
    }

    fn record_failed_redirects(&self, redirect_hops: Vec<RedirectHop>) {
        if !redirect_hops.is_empty() {
            if let Ok(mut slot) = self.last_failed_redirects.lock() {
                *slot = redirect_hops;
            }
        }
    }
}
