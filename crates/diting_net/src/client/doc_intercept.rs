//! Per-hop CDP `Fetch.enable` interception for top-level Document navigations:
//! Request-stage pauses on every redirect hop, 401 server auth challenges
//! (`Fetch.authRequired`), and Response-stage pauses (`Fetch.requestPaused`
//! with `responseStatusCode`/`responseHeaders`/`responseBody`).

use std::collections::HashMap;

use base64::Engine as _;
use diting_wire::Method;
use url::Url;

use super::metadata::ResourceType;
use super::observer::{
    CallbackRegistry, INTERCEPT_RESOLUTION_TIMEOUT_MS, InterceptResolution, InterceptedRequest,
};
use super::{
    HttpClient, InFlightDecrement, NetError, Response, fetch_file_url, fire_response_callbacks,
    map_body_read_error, record_redirect_hop_request, validate_url,
};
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

async fn send_pause(
    tx: &tokio::sync::mpsc::Sender<InterceptedRequest>,
    request: InterceptedRequest,
) -> Option<InterceptResolution> {
    let (resolver, rx) = tokio::sync::oneshot::channel();
    let req = InterceptedRequest {
        resolver,
        ..request
    };
    tx.try_send(req).ok()?;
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
        self.check_offline(url)?;
        validate_url(url, self.effective_allow_private_network())?;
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

        for _redirect_count in 0..20 {
            let mut override_headers: Option<HashMap<String, String>> = None;
            let redirect_crossed_site = redirects
                .iter()
                .any(|u| !crate::site::is_same_site(u, &current_url));
            let ua = self.user_agent.read().await.clone();
            let wire_profile = self.resolve_wire_profile(&ua);
            let (_, pre_via_proxy) = self.get_client_for(&current_url).await;
            let (pre_hdr_map, _, _, _) = self
                .build_pipeline_hop_headers(
                    &current_url,
                    &method,
                    body.as_ref().map(Vec::len),
                    content_type.as_deref(),
                    ResourceType::Document,
                    initiator.as_ref(),
                    referrer,
                    None,
                    &redirects,
                    pre_via_proxy,
                    None,
                    true,
                    redirect_crossed_origin,
                    redirect_crossed_site,
                    false,
                    false,
                    wire_profile,
                    &ua,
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
                            current_url =
                                parse_intercept_url(&u, self.effective_allow_private_network())?;
                        }
                        if let Some(m) = new_method
                            && let Ok(parsed) = m.parse()
                        {
                            method = parsed;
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
            let mut proxy_auth_header: Option<String> = None;
            let mut initial_wire_headers: Option<HashMap<String, String>> = None;
            let mut auth_rounds = 0u8;
            let (
                status,
                mut response_headers,
                mut body_bytes,
                mut wire_headers,
                raw_headers_for_redir,
                hop_via_proxy,
                hop_wire_meta,
            ) = loop {
                let ua = self.user_agent.read().await.clone();
                let wire_profile = self.resolve_wire_profile(&ua);
                let is_idempotent = matches!(method, Method::GET | Method::HEAD);
                let (_, client, _, via_proxy, _) = self
                    .select_pipeline_clients(&current_url, None, false, is_idempotent, wire_profile)
                    .await?;
                let (mut headers, cookie_ctx, _, orig_order) = self
                    .build_pipeline_hop_headers(
                        &current_url,
                        &method,
                        body.as_ref().map(Vec::len),
                        content_type.as_deref(),
                        ResourceType::Document,
                        initiator.as_ref(),
                        referrer,
                        None,
                        &redirects,
                        via_proxy,
                        override_headers.as_ref(),
                        true,
                        redirect_crossed_origin,
                        redirect_crossed_site,
                        false,
                        false,
                        wire_profile,
                        &ua,
                    )
                    .await;
                if let Some(auth) = auth_header.as_deref()
                    && let Ok(val) = diting_wire::header::HeaderValue::from_str(auth)
                {
                    headers.insert(diting_wire::header::AUTHORIZATION, val);
                }
                if let Some(pauth) = proxy_auth_header.as_deref()
                    && let Ok(val) = diting_wire::header::HeaderValue::from_str(pauth)
                {
                    headers.insert(diting_wire::header::PROXY_AUTHORIZATION, val);
                }

                let wire_headers = crate::pipeline::snapshot_wire_headers(&headers);
                if initial_wire_headers.is_none() {
                    initial_wire_headers = Some(wire_headers.clone());
                }
                let mut req_builder = client
                    .request(method.clone(), current_url.as_str())
                    .headers(headers);
                if let Some(orig) = orig_order {
                    req_builder = req_builder.orig_headers(orig);
                }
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
                let hop_wire_meta = crate::extract_wire_response_meta(&resp);
                crate::pipeline::absorb_set_cookies(
                    &self.cookie_jar,
                    resp.headers(),
                    &current_url,
                    &cookie_ctx,
                    true,
                );
                let raw_hdrs = resp.headers().clone();
                let resp_headers = crate::collect_response_headers(&raw_hdrs);
                let resp_bytes = if crate::pipeline::is_redirect_status(status.as_u16()) {
                    Vec::new()
                } else {
                    crate::pipeline::read_response_body_capped(
                        resp,
                        crate::pipeline::response_body_byte_limit(),
                    )
                    .await
                    .map_err(|err| map_body_read_error(err, &current_url, status, &resp_headers))?
                };

                if matches!(status.as_u16(), 401 | 407) && auth_rounds < 5 {
                    let challenge_status = status.as_u16();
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
                            response_status: Some(challenge_status),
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
                            let encoded =
                                base64::engine::general_purpose::STANDARD.encode(cred.as_bytes());
                            if challenge_status == 407 {
                                proxy_auth_header = Some(format!("Basic {encoded}"));
                            } else {
                                auth_header = Some(format!("Basic {encoded}"));
                            }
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
                                hop_wire_meta,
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
                    hop_wire_meta,
                );
            };

            if let Some(redirect) = crate::pipeline::resolve_redirect(
                status,
                &raw_headers_for_redir,
                &current_url,
                self.effective_allow_private_network(),
                &mut redirects,
                &mut redirect_hops,
            )? {
                crate::progress::note_redirect_resolved();
                record_redirect_hop_request(
                    &mut redirect_hops,
                    &method,
                    &wire_headers,
                    body.as_deref(),
                );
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
            fire_response_callbacks(callbacks, &method, ResourceType::Document, &response).await;
            crate::progress::note_wire_meta(&hop_wire_meta);
            return Ok(response);
        }

        Err(NetError::TooManyRedirects(current_url.to_string()))
    }
}
