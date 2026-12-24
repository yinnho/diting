//! Streaming GET with unified per-hop SSRF validation, `CookieJar`, `HostGate`
//! circuit breaker, and redirect loop (split out of `client/transport.rs`).

use std::collections::HashMap;

use diting_wire::header::{HeaderMap, HeaderValue, USER_AGENT};
use diting_wire::Method;
use url::Url;

use super::observer::RedirectHop;
use super::ssrf;
use super::transport::StreamFetchResponse;
use super::{insert_header_map_overrides, validate_url, HttpClient, NetError};

impl HttpClient {
    /// Streaming GET with unified per-hop SSRF validation, `CookieJar`
    /// handling, `HostGate` circuit breaker, and redirect loop (used by
    /// `/download` and other streaming consumers so they never hand-roll a
    /// divergent redirect loop).
    pub async fn fetch_stream_with_redirects(
        &self,
        url: &Url,
        extra_headers: Option<&HashMap<String, String>>,
        max_redirects: usize,
        require_http_scheme: bool,
        is_navigation: bool,
    ) -> Result<StreamFetchResponse, NetError> {
        self.check_offline(url)?;
        let allow_priv = self.effective_allow_private_network();
        if require_http_scheme && !matches!(url.scheme(), "http" | "https") {
            return Err(NetError::Network(format!(
                "unsupported scheme {}",
                url.scheme()
            )));
        }
        validate_url(url, allow_priv)?;

        let ua = self.user_agent.read().await.clone();
        let wire_profile = self.resolve_wire_profile(&ua);
        let mut current = url.clone();
        let mut redirects = Vec::new();
        let mut redirect_hops = Vec::new();
        let mut cross_site = false;
        let mut redirect_crossed_origin = false;
        let mut redirect_pinned_proxy = false;

        for _ in 0..=max_redirects {
            if crate::host_gate::breaker_enabled() {
                let key = crate::host_gate::gate_key(&current);
                let refusal = self
                    .host_gate
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .check(&key);
                if let Some(kind) = refusal {
                    return Err(NetError::Transport {
                        kind,
                        message: format!(
                            "{}: fast-failed — host connect-failure circuit open (repeated transport refusals)",
                            current
                        ),
                    });
                }
            }
            let (hop_plan, route_client, backup_client, via_proxy, _) = self
                .select_pipeline_clients(&current, None, redirect_pinned_proxy, true, wire_profile)
                .await?;
            let send_ctx = if is_navigation {
                crate::cookies::SendContext::navigation(cross_site, true)
            } else {
                crate::cookies::SendContext::subresource(cross_site)
            };
            let mut headers = HeaderMap::new();
            headers.insert(
                USER_AGENT,
                HeaderValue::from_str(&ua).unwrap_or_else(|_| {
                    HeaderValue::from_static(diting_env::chrome_target::UA_DEFAULT)
                }),
            );
            headers.insert(diting_wire::header::ACCEPT, HeaderValue::from_static("*/*"));
            let cookie_header = self.cookie_jar.get_cookie_header_for(&current, &send_ctx);
            if let Some(val) = crate::cookies::cookie_header_value(&cookie_header) {
                headers.insert(diting_wire::header::COOKIE, val);
            }
            if let Some(extra) = extra_headers {
                if redirect_crossed_origin {
                    let filtered: HashMap<String, String> = extra
                        .iter()
                        .filter(|(k, _)| !crate::pipeline::is_cross_origin_sensitive_header(k))
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect();
                    insert_header_map_overrides(&mut headers, &filtered);
                } else {
                    insert_header_map_overrides(&mut headers, extra);
                }
            }
            let backup_headers = backup_client.as_ref().map(|_| headers.clone());
            let req_builder = route_client
                .request(Method::GET, current.as_str())
                .headers(headers);
            let (resp, actual_via_proxy) = self
                .send_pipeline_hop(
                    hop_plan,
                    via_proxy,
                    req_builder,
                    backup_client.as_deref(),
                    backup_headers.as_ref(),
                    None,
                    &Method::GET,
                    &current,
                    true,
                )
                .await
                .map_err(|e| {
                    let kind = crate::classify_transport(&e);
                    if crate::host_gate::breaker_enabled() && !ssrf::is_ssrf_error(&e) {
                        let key = crate::host_gate::gate_key(&current);
                        self.host_gate
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .record_failure(&key, kind.clone());
                    }
                    crate::pipeline::transport_error(
                        &e,
                        kind,
                        &current,
                        self.proxy_url.as_deref(),
                        wire_profile.is_emulated(),
                    )
                })?;
            if crate::host_gate::breaker_enabled() {
                let key = crate::host_gate::gate_key(&current);
                self.host_gate
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .record_success(&key);
            }

            crate::pipeline::absorb_set_cookies(
                &self.cookie_jar,
                resp.headers(),
                &current,
                &send_ctx,
                true,
            );
            let status = resp.status();
            if crate::pipeline::is_redirect_status(status.as_u16()) {
                let Some(loc) = resp
                    .headers()
                    .get(diting_wire::header::LOCATION)
                    .and_then(|v| v.to_str().ok())
                else {
                    return Err(NetError::Network(format!(
                        "redirect {} without Location header",
                        status.as_u16()
                    )));
                };
                let next = crate::pipeline::resolve_redirect_url(
                    &current,
                    loc,
                    allow_priv,
                    require_http_scheme,
                )?;
                if current.origin() != next.origin() {
                    redirect_crossed_origin = true;
                }
                if !crate::site::is_same_site(&current, &next) {
                    cross_site = true;
                }
                redirect_pinned_proxy |= actual_via_proxy;
                redirects.push(current.clone());
                redirect_hops.push(RedirectHop {
                    url: next.to_string(),
                    status: status.as_u16(),
                    headers: crate::collect_response_headers_with_ext(
                        resp.headers(),
                        resp.extensions(),
                    ),
                    ..Default::default()
                });
                current = next;
                continue;
            }
            return Ok(StreamFetchResponse {
                response: resp,
                url: current,
                redirected_from: redirects,
                redirect_hops,
                via_proxy: actual_via_proxy,
            });
        }
        Err(NetError::TooManyRedirects(url.to_string()))
    }
}
