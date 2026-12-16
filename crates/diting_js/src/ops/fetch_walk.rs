//! The transport half of the scripted fetch()/XHR path, split out of
//! ops/mod.rs (god-file ratchet): the walk's send-clonable input/output
//! types and the manual SSRF-revalidated redirect walk itself. Everything
//! here is OpState-free by design — the sync-XHR driver runs this walk on
//! a worker thread where Rc/RefCell state cannot follow.

use std::collections::HashMap;
use std::sync::Arc;

use diting_net::cookies::CookieJar;
use diting_net::HttpClient;

use super::cors::{
    combined_cors_header_value, cors_preflight, cors_response_allows,
    cors_unsafe_request_header_names, is_cors_safelisted_method, request_origin,
};
use super::fetch_body_byte_limit;
use super::fetch_gate::validate_fetch_url;
use super::fetch_intercept::{
    apply_page_hop_defaults, apply_sw_initial_hop, filter_hop_custom_headers,
    maybe_intercept_redirect_hop, prune_redirect_headers, RedirectInterceptState,
};
use super::fetch_ops::fetch_ops_preload::{
    attach_hop_headers_to_req, build_fetch_walk_json, build_terminal_walk_json,
    check_manual_redirect_gate, decode_buffered_wire_body, has_non_identity_encoding,
    lookup_shared_http_cache, parse_referrer_policy_header, populate_browser_hop_headers,
    read_live_response_body, store_terminal_fetch_caches, tao_hop_allows, FetchWalkJsonInput,
    InFlightEntryGuard,
};
use super::http_cache::{
    apply_request_cache_headers, effective_cache_mode, CacheLookup, HttpCacheEntry,
};
use super::{select_request_client, FetchCredentials, FETCH_REDIRECT_LIMIT};
use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use url::Url;

/// op_fetch_url's terminal response. The manual redirect walk yields a live
/// response; the stealth-first hop yields an already-buffered engine
/// response whose redirects were resolved — and per-hop revalidated —
/// inside the HttpClient.
enum OpFetchOutcome {
    Live(diting_net::wire::Response),
    Buffered(diting_net::Response, diting_net::WireResponseMeta, bool),
    Cached(HttpCacheEntry),
}

pub(crate) use super::fetch_ops::fetch_ops_preload::{
    FetchFailure, FetchNetworkEvent, FetchWalkOutcome,
};

/// Send-clonable inputs both fetch drivers (the deferred async op and the
/// sync-XHR op) hand to [`fetch_url_walk`]. Nothing here borrows OpState —
/// the sync driver runs the walk on a worker thread, where the Rc/RefCell
/// state cannot follow. Failure network events recorded mid-walk are
/// collected here and replayed by the driver.
pub(crate) struct FetchWalkDeps {
    pub(crate) url: String,
    pub(crate) method: String,
    pub(crate) custom_headers: std::collections::HashMap<String, String>,
    pub(crate) body_bytes: Vec<u8>,
    pub(crate) page_origin: String,
    pub(crate) mode: String,
    pub(crate) redirect_mode: String,
    pub(crate) credentials: FetchCredentials,
    pub(crate) cookie_jar: Option<Arc<CookieJar>>,
    pub(crate) in_flight: Option<Arc<std::sync::atomic::AtomicU32>>,
    pub(crate) in_flight_list:
        Option<std::sync::Arc<std::sync::Mutex<Vec<diting_net::InFlightScripted>>>>,
    pub(crate) http_client: Option<Arc<HttpClient>>,
    pub(crate) proxy_url: Option<String>,
    pub(crate) document_url: String,
    pub(crate) referrer_policy: String,
    pub(crate) referrer_init: String,
    pub(crate) callbacks: Option<std::sync::Arc<diting_net::CallbackRegistry>>,
    pub(crate) failures: Vec<FetchFailure>,
    /// Unix seconds at op entry (#229) — request dispatch, before the first
    /// hop goes out. Threading this apart from the completion-time stamp is
    /// what lets the HAR face reconstruct wire causality (a request that
    /// left first but answered second must read as started earlier).
    pub(crate) started_unix: f64,
    pub(crate) allow_stream: bool,
    pub(crate) has_explicit_signal: bool,
    pub(crate) cache_mode: String,
    pub(crate) live_stream: Option<super::state::LiveFetchStream>,
    pub(crate) intercept_tx:
        Option<tokio::sync::mpsc::UnboundedSender<super::state::InterceptedRequest>>,
    pub(crate) intercept_row_id: Option<String>,
    pub(crate) intercept_resource_type: String,
    pub(crate) sw_initial_hop: Option<(String, u16, String, String)>,
    pub(crate) base_custom_headers: std::collections::HashMap<String, String>,
    pub(crate) hop_headers_replaced: bool,
    pub(crate) cache_disabled: bool,
    pub(crate) preflight_cache: std::sync::Arc<std::sync::Mutex<super::cors::CorsPreflightCache>>,
    pub(crate) http_cache: std::sync::Arc<std::sync::Mutex<super::http_cache::HttpCache>>,
    pub(crate) force_preflight: bool,
    pub(crate) is_stream_upload: bool,
}

impl FetchWalkDeps {
    fn push_failure(
        &mut self,
        method: &str,
        reason: String,
        kind: diting_net::NetFailure,
        final_url: &str,
        redirects: &[diting_net::RedirectHop],
    ) {
        self.failures.push(FetchFailure {
            url: self.url.clone(),
            method: method.to_string(),
            reason,
            kind,
            final_url: final_url.to_string(),
            redirects: redirects.to_vec(),
            started: self.started_unix,
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn blocked_outcome(
        &mut self,
        method: &str,
        error: String,
        kind: diting_net::NetFailure,
        fail_url: &str,
        json_url: &str,
        redirect_hops: &[diting_net::RedirectHop],
        redirect_chain: &[String],
        cors: bool,
    ) -> FetchWalkOutcome {
        self.push_failure(method, error.clone(), kind, fail_url, redirect_hops);
        let json = if cors {
            serde_json::json!({
                "status": 0, "body": "", "url": json_url, "headers": {},
                "corsBlocked": true, "corsError": error, "redirect_chain": redirect_chain,
            })
        } else {
            serde_json::json!({
                "status": 0, "body": "", "url": json_url, "headers": {},
                "blocked": true, "error": error, "redirect_chain": redirect_chain,
            })
        };
        FetchWalkOutcome {
            json: json.to_string(),
            network: None,
        }
    }
}

/// The transport half of op_fetch_url, shared verbatim by the deferred async
/// op and the sync-XHR op (obscura#908): client selection, CORS preflight,
/// the manual SSRF-revalidated redirect walk, scripted per-hop headers, the
/// terminal CORS check, the body cap, and response-callback dispatch. Touches
/// no OpState — everything stateful rides inside `deps` as Send clones;
/// failure events collect into `deps.failures` and the success network event
/// returns in the outcome, both for the driver to record once the walk
/// returns and OpState is reachable again.
pub(crate) async fn fetch_url_walk(
    deps: &mut FetchWalkDeps,
) -> Result<FetchWalkOutcome, deno_error::JsErrorBox> {
    let url = deps.url.clone();
    let method = deps.method.clone();
    let mode = deps.mode.clone();
    let redirect_mode = if deps.redirect_mode.is_empty() {
        "follow".to_string()
    } else {
        deps.redirect_mode.clone()
    };
    let page_origin = deps.page_origin.clone();
    let document_url = deps.document_url.clone();
    // The fetch's initiator for site classification: the document, else the
    // origin string, else an opaque sentinel (bare tool fetch — no page).
    let fetch_initiator: url::Url = url::Url::parse(&document_url)
        .ok()
        .or_else(|| url::Url::parse(&page_origin).ok())
        .unwrap_or_else(|| url::Url::parse("about:blank").unwrap());
    let mut referrer_policy = deps.referrer_policy.clone();
    let mut referrer_init = deps.referrer_init.clone();
    let mut custom_headers = deps.custom_headers.clone();
    let mut intercept_tracker = RedirectInterceptState::default();
    intercept_tracker.record_hop_headers(&custom_headers);
    let body_bytes = deps.body_bytes.clone();
    let initial_post_data = if body_bytes.is_empty() {
        None
    } else {
        Some(String::from_utf8_lossy(&body_bytes).into_owned())
    };
    let credentials = deps.credentials;
    let cookie_jar = deps.cookie_jar.clone();
    let in_flight = deps.in_flight.clone();
    let in_flight_list = deps.in_flight_list.clone();
    let http_client = deps.http_client.clone();
    let callbacks = deps.callbacks.clone();
    let proxy_url = deps.proxy_url.clone();

    // Pages use their context-scoped client so sequential runtimes never
    // share an async connection pool (upstream ab6fa0e, #453). The
    // process-wide cache remains the fallback for runtimes with no owning
    // HttpClient (e.g. a bare module-loader runtime).
    let client = match &http_client {
        Some(client) => client.request_client(&url).await,
        None => select_request_client(&url, proxy_url.as_deref())
            .await
            .map_err(deno_error::JsErrorBox::generic)?,
    };

    let req_method: diting_net::wire::Method =
        method.parse().unwrap_or(diting_net::wire::Method::GET);

    let is_cross_origin = request_origin(&url)
        .map(|initial| !page_origin.is_empty() && initial != page_origin)
        .unwrap_or(false);

    // Fetch §4.1 main fetch: `mode: "same-origin"` rejects cross-origin requests
    // with a network error before any network traffic or preflight goes out.
    if mode == "same-origin" && is_cross_origin {
        let error = format!(
            "Same-origin mode error: cannot fetch cross-origin URL '{}' from origin '{}'",
            url, page_origin
        );
        deps.push_failure(
            &method,
            error.clone(),
            diting_net::NetFailure::Other,
            &url,
            &[],
        );
        return Ok(FetchWalkOutcome {
            json: serde_json::json!({
                "status": 0, "body": "", "url": url, "headers": {},
                "blocked": true, "error": error,
            })
            .to_string(),
            network: None,
        });
    }

    let unsafe_header_names = if is_cross_origin && mode == "cors" {
        let preflight_src = if deps.hop_headers_replaced {
            &deps.base_custom_headers
        } else {
            &custom_headers
        };
        cors_unsafe_request_header_names(preflight_src)
    } else {
        Vec::new()
    };
    let needs_preflight = is_cross_origin
        && mode == "cors"
        && (deps.force_preflight
            || !is_cors_safelisted_method(&req_method)
            || !unsafe_header_names.is_empty());

    if needs_preflight {
        cors_preflight(
            deps,
            &client,
            &http_client,
            &url,
            &method,
            &page_origin,
            credentials,
            &req_method,
            &unsafe_header_names,
        )
        .await?;
    }

    // Follow redirects manually so the SSRF policy applies to every hop.
    // The client's auto-follow would bypass validate_fetch_url on the redirect
    // target and let an attacker-allowed origin 302 to http://127.0.0.1
    // (GHSA-8v6v-g4rh-jmcm).
    let mut current_url = url.clone();
    let mut current_method = req_method;
    let mut current_body = body_bytes;
    let mut redirects_followed: usize = 0;
    // Every hop target, in order — bounded by FETCH_REDIRECT_LIMIT because
    // the walk stops there. Surfaced on the success JSON (and the
    // redirect-shaped failures) so JS consumers can see where a fetch that
    // "went somewhere else" actually went; the walk stops at the limit so
    // the vec needs no separate cap.
    let mut redirect_chain: Vec<String> = Vec::new();
    // Same trail with each hop's 3xx status — the network-event face
    // (#203); `redirect_chain` above stays the url-only JSON envelope.
    let mut redirect_hops: Vec<diting_net::RedirectHop> = Vec::new();
    // Fetch's redirect stripping (obscura#967 same hole): once the chain
    // crosses an origin, credentials scripted into custom headers stop
    // riding (browsers never forward Authorization to the redirect target),
    // and a 301/302/303 that downgrades the method to GET drops the request
    // body headers with it. Both sticky for the rest of the chain.
    let mut strip_credentials = false;
    let mut strip_body_headers = false;
    // Fetch's response tainting: once a cors-mode request touches a
    // cross-origin URL, every response in the chain gets the CORS check —
    // including the intermediate redirect responses (obscura#973 same hole:
    // only the terminal response used to be checked).
    let mut cors_tainted = request_origin(&url)
        .map(|o| !page_origin.is_empty() && o != page_origin)
        .unwrap_or(false);
    // Fetch §4.4 step 10 tainted-origin flag: a cross-origin hop that redirects
    // to ANOTHER distinct origin serializes `Origin: null` for all subsequent
    // hops and CORS checks.
    let mut tainted_origin = false;
    let walk_start = std::time::Instant::now();
    let mut tao_passed = true;
    let mut saw_redirect = false;
    let mut redirect_start_ms: f64 = 0.0;
    let mut redirect_end_ms: f64 = 0.0;
    let mut manual_redirect_hit = false;
    // #97: the header set of the hop that produced the final response —
    // rebuilt every iteration alongside `hop_headers` (assigned before any
    // hop can break or continue), so after the loop it holds the LAST hop's
    // outbound set (redirects re-shape headers: credentials stripped on
    // cross-origin jumps, body headers dropped on method downgrades).
    // Surfaced on every network face.
    let mut final_hop_headers: HashMap<String, String>;

    // Passive on_request observers (upstream #408): fire with the request as
    // the script shaped it, once, before the first hop goes out.
    if let Some(cbs) = callbacks.as_ref() {
        if cbs.has_request_callbacks().await {
            let sent_headers: HashMap<String, String> = custom_headers
                .iter()
                .map(|(k, v)| (k.to_lowercase(), v.clone()))
                .collect();
            let info = diting_net::RequestInfo {
                url: url::Url::parse(&current_url)
                    .unwrap_or_else(|_| url::Url::parse("about:blank").unwrap()),
                method: current_method.to_string(),
                headers: sent_headers,
                resource_type: diting_net::ResourceType::Fetch,
            };
            cbs.fire_request(&info).await;
        }
    }

    let eff_cache_mode = effective_cache_mode(&deps.cache_mode, &custom_headers).to_string();
    let mut revalidate_entry: Option<HttpCacheEntry>;

    let mut response = loop {
        let current_is_cross_origin = request_origin(&current_url)
            .map(|o| o != page_origin)
            .unwrap_or(false);
        let effective_origin: &str = if tainted_origin {
            "null"
        } else {
            page_origin.as_str()
        };
        let mut hop_headers =
            filter_hop_custom_headers(&custom_headers, strip_credentials, strip_body_headers);
        let cache_lookup = if deps.intercept_tx.is_none() {
            deps.http_cache
                .lock()
                .map(|c| {
                    c.lookup(
                        &page_origin,
                        &current_url,
                        current_method.as_str(),
                        &eff_cache_mode,
                        &hop_headers,
                        deps.cache_disabled,
                    )
                })
                .unwrap_or(CacheLookup::Miss {
                    add_no_cache_headers: false,
                })
        } else {
            CacheLookup::Miss {
                add_no_cache_headers: false,
            }
        };
        revalidate_entry = match &cache_lookup {
            CacheLookup::Revalidate { entry, .. } => Some(entry.clone()),
            _ => None,
        };
        if matches!(cache_lookup, CacheLookup::OnlyIfCachedMiss) {
            let error = format!("only-if-cached miss for '{}'", current_url);
            return Ok(deps.blocked_outcome(
                current_method.as_str(),
                error,
                diting_net::NetFailure::Other,
                &current_url,
                &url,
                &redirect_hops,
                &redirect_chain,
                false,
            ));
        }

        let shared_cached = if matches!(cache_lookup, CacheLookup::Miss { .. })
            && deps.intercept_tx.is_none()
            && eff_cache_mode == "default"
            && !deps.cache_disabled
            && current_method == diting_net::wire::Method::GET
        {
            lookup_shared_http_cache(http_client.as_deref(), &current_url, &hop_headers)
        } else {
            None
        };

        let hop_outcome = if let CacheLookup::Hit(entry) = cache_lookup {
            final_hop_headers = hop_headers;
            OpFetchOutcome::Cached(entry)
        } else if let Some((cached, meta)) = shared_cached {
            final_hop_headers = hop_headers;
            OpFetchOutcome::Buffered(cached, meta, true)
        } else {
            let mut req = client
                .request(current_method.clone(), &current_url)
                .gzip(false)
                .deflate(false)
                .brotli(false)
                .zstd(false);

            let credentials_allowed = credentials.allows(&page_origin, &current_url);
            let mut hop_cookie_header: Option<String> = None;
            if credentials_allowed {
                if let Some(ref jar) = cookie_jar {
                    if let Ok(parsed_url) = url::Url::parse(&current_url) {
                        let redirect_crossed = redirect_hops.iter().any(|h| {
                            url::Url::parse(&h.url)
                                .ok()
                                .is_some_and(|u| !diting_net::site::is_same_site(&u, &parsed_url))
                        });
                        let send_ctx = diting_net::cookies::SendContext::subresource(
                            redirect_crossed
                                || !diting_net::site::is_same_site(&fetch_initiator, &parsed_url),
                        );
                        let cookie_header = jar.get_cookie_header_for(&parsed_url, &send_ctx);
                        if let Some(cookie_val) =
                            diting_net::cookies::cookie_header_value(&cookie_header)
                        {
                            hop_cookie_header = cookie_val.to_str().ok().map(str::to_string);
                            req = req.header("Cookie", cookie_val);
                        }
                    }
                }
            }

            apply_page_hop_defaults(
                &mut hop_headers,
                http_client.as_ref(),
                deps.hop_headers_replaced,
                deps.cache_disabled,
            )
            .await;
            apply_request_cache_headers(&mut hop_headers, &cache_lookup);
            populate_browser_hop_headers(
                &mut hop_headers,
                http_client.as_deref(),
                &current_url,
                &current_method,
                &current_body,
                &fetch_initiator,
                &redirect_hops,
                redirects_followed,
                current_is_cross_origin,
                tainted_origin,
                effective_origin,
                &mode,
                &document_url,
                &referrer_policy,
                &referrer_init,
            )
            .await;
            // Fetch §4.5: latch the hop's resolved Referer as the request's
            // referrer for any subsequent redirect hops (progressive stripping:
            // once stripped to origin or omitted, a redirect's Referrer-Policy
            // header cannot restore the full URL).
            referrer_init = hop_headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("referer"))
                .map(|(_, v)| v.clone())
                .unwrap_or_default();
            req = attach_hop_headers_to_req(req, &hop_headers, hop_cookie_header.is_some());
            let hop_ctype = hop_headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
                .map(|(_, v)| v.clone());
            final_hop_headers = hop_headers.clone();
            if let Some(ck) = &hop_cookie_header {
                final_hop_headers.insert("Cookie".to_string(), ck.clone());
            }

            if !current_body.is_empty() {
                req = req.body(current_body.clone());
            } else if matches!(current_method.as_str(), "POST" | "PUT") {
                req = req.body(Vec::new());
            }

            if let Some(ref counter) = in_flight {
                counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            let _in_flight = diting_net::client::InFlightDecrement(in_flight.clone());
            let _in_flight_guard = in_flight_list.as_ref().map(|list| {
                let entry = diting_net::InFlightScripted {
                    url: current_url.clone(),
                    method: current_method.as_str().to_string(),
                    dispatched_at_ms: diting_net::client::epoch_ms(),
                };
                list.lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(entry);
                InFlightEntryGuard {
                    list: list.clone(),
                    url: current_url.clone(),
                    method: current_method.as_str().to_string(),
                }
            });

            let stealth_hop = if deps.intercept_tx.is_some()
                || (deps.allow_stream && current_url.starts_with("http://"))
                || (!custom_headers.is_empty() && current_url.starts_with("http://"))
            {
                None
            } else {
                match http_client.as_ref() {
                    Some(hc) => match url::Url::parse(&current_url) {
                        Ok(u) => {
                            let doc_init =
                                (!document_url.is_empty()).then_some(document_url.as_str());
                            hc.scripted_stealth_single_hop_with_meta(
                                &current_method,
                                &u,
                                doc_init,
                                (!current_body.is_empty()).then_some(current_body.as_slice()),
                                hop_ctype.as_deref(),
                                Some(&hop_headers),
                                credentials_allowed,
                            )
                            .await
                        }
                        Err(_) => None,
                    },
                    None => None,
                }
            };
            match stealth_hop {
                Some(Ok((buffered, meta, already_dec))) => {
                    drop(_in_flight);
                    OpFetchOutcome::Buffered(buffered, meta, already_dec)
                }
                Some(Err(e)) => {
                    drop(_in_flight);
                    deps.push_failure(
                        current_method.as_str(),
                        e.to_string(),
                        e.failure(),
                        &current_url,
                        &redirect_hops,
                    );
                    return Err(deno_error::JsErrorBox::generic(e.to_string()));
                }
                None => {
                    let resp = match req.send().await {
                        Ok(r) => r,
                        Err(e) => {
                            drop(_in_flight);
                            deps.push_failure(
                                current_method.as_str(),
                                e.to_string(),
                                diting_net::classify_transport(&e),
                                &current_url,
                                &redirect_hops,
                            );
                            return Err(deno_error::JsErrorBox::generic(e.to_string()));
                        }
                    };
                    drop(_in_flight);
                    if credentials_allowed {
                        if let Some(ref jar) = cookie_jar {
                            if let Ok(parsed_url) = url::Url::parse(&current_url) {
                                let redirect_crossed = redirect_hops.iter().any(|h| {
                                    url::Url::parse(&h.url).ok().is_some_and(|u| {
                                        !diting_net::site::is_same_site(&u, &parsed_url)
                                    })
                                });
                                let send_ctx = diting_net::cookies::SendContext::subresource(
                                    redirect_crossed
                                        || !diting_net::site::is_same_site(
                                            &fetch_initiator,
                                            &parsed_url,
                                        ),
                                );
                                for val in
                                    resp.headers().get_all(diting_net::wire::header::SET_COOKIE)
                                {
                                    if let Ok(s) = std::str::from_utf8(val.as_bytes()) {
                                        jar.set_cookie_in_context(
                                            s,
                                            &parsed_url,
                                            &send_ctx,
                                            "http",
                                        );
                                    }
                                }
                            }
                        }
                    }
                    OpFetchOutcome::Live(resp)
                }
            }
        };

        let status_code = match &hop_outcome {
            OpFetchOutcome::Live(resp) => resp.status().as_u16(),
            OpFetchOutcome::Buffered(buffered, _, _) => buffered.status,
            OpFetchOutcome::Cached(entry) => entry.status,
        };
        let is_fetch_redirect_status = matches!(status_code, 301 | 302 | 303 | 307 | 308);
        if !is_fetch_redirect_status {
            if deps.is_stream_upload && status_code == 401 {
                let error = "Streaming upload failed on 401 authentication challenge".to_string();
                return Ok(deps.blocked_outcome(
                    current_method.as_str(),
                    error,
                    diting_net::NetFailure::Other,
                    &current_url,
                    &url,
                    &redirect_hops,
                    &redirect_chain,
                    false,
                ));
            }
            break hop_outcome;
        }
        if deps.is_stream_upload && status_code != 303 && redirect_mode == "follow" {
            let error = format!(
                "Streaming upload cannot follow HTTP {status_code} redirect (body source is null)"
            );
            return Ok(deps.blocked_outcome(
                current_method.as_str(),
                error,
                diting_net::NetFailure::Other,
                &current_url,
                &url,
                &redirect_hops,
                &redirect_chain,
                false,
            ));
        }

        if redirect_mode == "manual" {
            let (hop_acao, hop_acac) = match &hop_outcome {
                OpFetchOutcome::Live(resp) => (
                    combined_cors_header_value(resp.headers(), "access-control-allow-origin"),
                    combined_cors_header_value(resp.headers(), "access-control-allow-credentials"),
                ),
                OpFetchOutcome::Buffered(b, _, _) => (
                    b.headers
                        .get("access-control-allow-origin")
                        .cloned()
                        .unwrap_or_default(),
                    b.headers
                        .get("access-control-allow-credentials")
                        .cloned()
                        .unwrap_or_default(),
                ),
                OpFetchOutcome::Cached(e) => (
                    e.headers
                        .get("access-control-allow-origin")
                        .cloned()
                        .unwrap_or_default(),
                    e.headers
                        .get("access-control-allow-credentials")
                        .cloned()
                        .unwrap_or_default(),
                ),
            };
            if let Some((cors_blocked, error)) = check_manual_redirect_gate(
                &mode,
                cors_tainted,
                current_is_cross_origin,
                credentials,
                effective_origin,
                &hop_acao,
                &hop_acac,
                &current_url,
            ) {
                return Ok(deps.blocked_outcome(
                    current_method.as_str(),
                    error,
                    diting_net::NetFailure::Other,
                    &current_url,
                    &url,
                    &redirect_hops,
                    &redirect_chain,
                    cors_blocked,
                ));
            }
            manual_redirect_hit = true;
            break hop_outcome;
        }
        if redirect_mode == "error" {
            let error = format!("Redirect blocked by RequestRedirect 'error' (HTTP {status_code})");
            return Ok(deps.blocked_outcome(
                current_method.as_str(),
                error,
                diting_net::NetFailure::Other,
                &current_url,
                &url,
                &redirect_hops,
                &redirect_chain,
                false,
            ));
        }

        let location_header = match &hop_outcome {
            OpFetchOutcome::Live(resp) => resp
                .headers()
                .get(diting_net::wire::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string),
            OpFetchOutcome::Buffered(buffered, _, _) => buffered.headers.get("location").cloned(),
            OpFetchOutcome::Cached(entry) => entry.headers.get("location").cloned(),
        };
        let Some(location) = location_header else {
            // 3xx without a Location header is not actually a redirect.
            break hop_outcome;
        };

        let base = match url::Url::parse(&current_url) {
            Ok(b) => b,
            Err(_) => break hop_outcome,
        };
        let next_url = match base.join(&location) {
            Ok(u) => u,
            Err(_) => break hop_outcome,
        };

        // Re-validate every redirect target against the SSRF policy.
        if let Err(reason) = validate_fetch_url(&next_url) {
            let error = format!("Redirect to forbidden URL blocked: {}", reason);
            return Ok(deps.blocked_outcome(
                current_method.as_str(),
                error,
                super::fetch_gate::gate_failure(&next_url),
                next_url.as_str(),
                next_url.as_str(),
                &redirect_hops,
                &redirect_chain,
                false,
            ));
        }

        let (hop_resp_headers, hop_req_headers, hop_allowed_origin, hop_allow_credentials) =
            match &hop_outcome {
                OpFetchOutcome::Live(resp) => (
                    diting_net::collect_response_headers(resp.headers()),
                    final_hop_headers.clone(),
                    combined_cors_header_value(resp.headers(), "access-control-allow-origin"),
                    combined_cors_header_value(resp.headers(), "access-control-allow-credentials"),
                ),
                OpFetchOutcome::Buffered(buffered, _, _) => (
                    buffered.headers.clone(),
                    if !buffered.request_headers.is_empty() {
                        buffered.request_headers.clone()
                    } else {
                        final_hop_headers.clone()
                    },
                    buffered
                        .headers
                        .get("access-control-allow-origin")
                        .cloned()
                        .unwrap_or_default(),
                    buffered
                        .headers
                        .get("access-control-allow-credentials")
                        .cloned()
                        .unwrap_or_default(),
                ),
                OpFetchOutcome::Cached(entry) => (
                    entry.headers.clone(),
                    final_hop_headers.clone(),
                    entry
                        .headers
                        .get("access-control-allow-origin")
                        .cloned()
                        .unwrap_or_default(),
                    entry
                        .headers
                        .get("access-control-allow-credentials")
                        .cloned()
                        .unwrap_or_default(),
                ),
            };
        if !matches!(hop_outcome, OpFetchOutcome::Cached(_)) && deps.intercept_tx.is_none() {
            if let Ok(mut cache) = deps.http_cache.lock() {
                cache.store(
                    &page_origin,
                    &current_url,
                    current_method.as_str(),
                    &eff_cache_mode,
                    status_code,
                    "",
                    &hop_resp_headers,
                    &custom_headers,
                    &[],
                    0,
                    "",
                    tao_passed,
                    "http/1.1",
                );
            }
        }

        if !saw_redirect {
            saw_redirect = true;
            redirect_start_ms = 0.0;
        }
        redirect_end_ms = walk_start.elapsed().as_secs_f64() * 1000.0;
        let tao_origin = if tainted_origin {
            "null"
        } else {
            page_origin.as_str()
        };
        if tao_passed && !tao_hop_allows(&current_url, &hop_resp_headers, tao_origin) {
            tao_passed = false;
        }
        // Fetch §4.4 step 13: apply the redirect response's Referrer-Policy
        // header (if any valid token is present) to subsequent hops.
        if let Some(rp_hdr) = hop_resp_headers.get("referrer-policy") {
            if let Some(new_pol) = parse_referrer_policy_header(rp_hdr) {
                referrer_policy = new_pol;
            }
        }

        redirect_chain.push(next_url.to_string());
        redirect_hops.push(diting_net::RedirectHop {
            url: next_url.to_string(),
            status: status_code,
            headers: hop_resp_headers,
            request_method: Some(current_method.as_str().to_string()),
            request_headers: Some(hop_req_headers),
            request_post_data: (!current_body.is_empty())
                .then(|| String::from_utf8_lossy(&current_body).into_owned()),
        });
        redirects_followed += 1;
        if redirects_followed > FETCH_REDIRECT_LIMIT {
            let error = format!("Too many redirects (>{})", FETCH_REDIRECT_LIMIT);
            return Ok(deps.blocked_outcome(
                current_method.as_str(),
                error,
                diting_net::NetFailure::Other,
                next_url.as_str(),
                next_url.as_str(),
                &redirect_hops,
                &redirect_chain,
                false,
            ));
        }

        if mode == "cors"
            && cors_tainted
            && !cors_response_allows(
                credentials,
                effective_origin,
                &hop_allowed_origin,
                &hop_allow_credentials,
            )
        {
            let error = format!(
                "CORS error: redirect to '{}' blocked: Origin '{}' not in Access-Control-Allow-Origin '{}'",
                next_url, effective_origin, hop_allowed_origin
            );
            return Ok(deps.blocked_outcome(
                current_method.as_str(),
                error,
                diting_net::NetFailure::Other,
                &current_url,
                &url,
                &redirect_hops,
                &redirect_chain,
                true,
            ));
        }
        let next_is_cross_origin = request_origin(next_url.as_str())
            .map(|o| !page_origin.is_empty() && o != page_origin)
            .unwrap_or(false);
        if mode == "same-origin" && next_is_cross_origin {
            let error = format!(
                "Same-origin mode error: redirect to cross-origin URL '{}' blocked",
                next_url
            );
            return Ok(deps.blocked_outcome(
                current_method.as_str(),
                error,
                diting_net::NetFailure::Other,
                next_url.as_str(),
                &url,
                &redirect_hops,
                &redirect_chain,
                false,
            ));
        }
        if mode == "cors" && (!next_url.username().is_empty() || next_url.password().is_some()) {
            let error = "CORS redirect error: redirect URL contains credentials".to_string();
            return Ok(deps.blocked_outcome(
                current_method.as_str(),
                error,
                diting_net::NetFailure::Other,
                next_url.as_str(),
                &url,
                &redirect_hops,
                &redirect_chain,
                true,
            ));
        }
        // Fetch §4.4 step 10: if current URL's origin != location URL's origin
        // AND request's origin != current URL's origin, set tainted-origin flag.
        if request_origin(next_url.as_str()) != request_origin(&current_url)
            && current_is_cross_origin
        {
            tainted_origin = true;
        }
        cors_tainted = cors_tainted || next_is_cross_origin;

        // Fetch §4.4 step 12: 303 downgrades non-GET/HEAD to GET; 301/302
        // downgrade POST to GET; 307/308 preserve method and body. Body headers
        // are only stripped when the method actually downgrades.
        let method_downgrades = (status_code == 303
            && current_method != diting_net::wire::Method::GET
            && current_method != diting_net::wire::Method::HEAD)
            || ((status_code == 301 || status_code == 302)
                && current_method == diting_net::wire::Method::POST);
        if method_downgrades {
            current_method = diting_net::wire::Method::GET;
            current_body.clear();
            strip_body_headers = true;
            intercept_tracker.downgraded_from_body_method = true;
        }
        let redirect_crosses_origin =
            request_origin(next_url.as_str()) != request_origin(&current_url);
        if redirect_crosses_origin {
            strip_credentials = true;
        }
        current_url = next_url.to_string();
        prune_redirect_headers(&mut custom_headers, strip_body_headers, strip_credentials);

        if let Some(outcome) = maybe_intercept_redirect_hop(
            deps,
            &url,
            &page_origin,
            tainted_origin,
            &mut current_url,
            &mut current_method,
            &mut current_body,
            &mut custom_headers,
            &mut strip_body_headers,
            &mut strip_credentials,
            &mut intercept_tracker,
            &final_hop_headers,
            &redirect_hops,
            &redirect_chain,
            &initial_post_data,
        )
        .await
        {
            return Ok(outcome);
        }

        // Fetch §4.4 HTTP-redirect fetch: re-preflight cross-origin or tainted-origin
        // redirects whenever the redirected target requires a CORS preflight
        // (including same-cross-origin redirects like B/1 -> B/2).
        if mode == "cors" && (next_is_cross_origin || tainted_origin) {
            let hop_custom =
                filter_hop_custom_headers(&custom_headers, strip_credentials, strip_body_headers);
            let hop_unsafe = cors_unsafe_request_header_names(&hop_custom);
            if !is_cors_safelisted_method(&current_method)
                || !hop_unsafe.is_empty()
                || deps.force_preflight
            {
                let pf_origin = if tainted_origin {
                    "null"
                } else {
                    page_origin.as_str()
                };
                let cur_method_str = current_method.as_str().to_string();
                cors_preflight(
                    deps,
                    &client,
                    &http_client,
                    &current_url,
                    &cur_method_str,
                    pf_origin,
                    credentials,
                    &current_method,
                    &hop_unsafe,
                )
                .await?;
            }
        }
    };

    let raw_response_start_ms = walk_start.elapsed().as_secs_f64() * 1000.0;
    let mut wire_request_headers: Option<std::collections::HashMap<String, String>> = None;
    let mut revalidated_304 = false;
    let mut cached_enc_size: Option<usize> = None;
    let (
        mut status,
        mut resp_headers,
        mut wire_meta,
        mut buffered_body,
        from_cache,
        mut already_decompressed,
    ) = match &response {
        OpFetchOutcome::Live(r) => {
            let status = r.status().as_u16();
            let meta = diting_net::extract_wire_response_meta(r);
            let headers = diting_net::collect_response_headers(r.headers());
            (status, headers, meta, None, false, false)
        }
        OpFetchOutcome::Buffered(r, meta, already_dec) => {
            current_url = r.url.to_string();
            wire_request_headers = Some(r.request_headers.clone());
            (
                r.status,
                r.headers.clone(),
                meta.clone(),
                Some(r.body.clone()),
                r.from_cache,
                r.from_cache || *already_dec,
            )
        }
        OpFetchOutcome::Cached(e) => {
            cached_enc_size = Some(e.encoded_body_size);
            let meta = diting_net::WireResponseMeta {
                status_text: Some(e.status_text.clone()),
                next_hop_protocol: e.next_hop_protocol.clone(),
                content_encoding: e.content_encoding.clone(),
                encoded_body_size: Some(e.encoded_body_size),
            };
            if !e.tao_passed {
                tao_passed = false;
            }
            (
                e.status,
                e.headers.clone(),
                meta,
                Some(e.body.clone()),
                true,
                true,
            )
        }
    };
    if status == 304 {
        if let Some(base) = revalidate_entry.take() {
            let merged = deps
                .http_cache
                .lock()
                .map(|mut c| {
                    c.merge_304(
                        &page_origin,
                        &current_url,
                        &base,
                        &resp_headers,
                        &custom_headers,
                        tao_passed,
                        &wire_meta.next_hop_protocol,
                    )
                })
                .unwrap_or(base);
            status = merged.status;
            resp_headers = merged.headers;
            wire_meta.status_text = Some(merged.status_text);
            wire_meta.encoded_body_size = Some(merged.encoded_body_size);
            cached_enc_size = Some(merged.encoded_body_size);
            buffered_body = Some(merged.body);
            already_decompressed = true;
            revalidated_304 = true;
        }
    }

    // #224: a real wire response is never status 0 — that is the client
    // layer's marker for "no servable response" (tracker block, transport
    // refused, synthesized empty). Chrome rejects those fetches with
    // TypeError; passing the row through as a live response hands the page
    // an opaque status-0 Response or a 0-byte success it cannot tell apart
    // from the real thing, so the page's catch/toast/retry paths never run
    // (the doudian broken-pipe retries completed as exactly this shape).
    if status == 0 {
        let error = "request blocked or the transport produced no response (status 0)".to_string();
        deps.push_failure(
            current_method.as_str(),
            error.clone(),
            diting_net::NetFailure::Other,
            &current_url,
            &redirect_hops,
        );
        return Ok(FetchWalkOutcome {
            json: serde_json::json!({
                "status": 0,
                "body": "",
                "url": url,
                "headers": {},
                "blocked": true,
                "error": error,
                "redirect_chain": redirect_chain,
            })
            .to_string(),
            network: None,
        });
    }

    let final_is_cross_origin = request_origin(&current_url)
        .map(|o| !page_origin.is_empty() && o != page_origin)
        .unwrap_or(false);
    let response_is_cors_tainted = cors_tainted || final_is_cross_origin;
    if !manual_redirect_hit && response_is_cors_tainted && mode == "cors" {
        let expected_origin: &str = if tainted_origin {
            "null"
        } else {
            page_origin.as_str()
        };
        let allowed = resp_headers
            .get("access-control-allow-origin")
            .map(|s| s.as_str())
            .unwrap_or("");
        let allow_credentials = resp_headers
            .get("access-control-allow-credentials")
            .map(|s| s.as_str())
            .unwrap_or("");

        if !cors_response_allows(credentials, expected_origin, allowed, allow_credentials) {
            if let Ok(mut cache) = deps.preflight_cache.lock() {
                cache.clear_url(
                    expected_origin,
                    credentials == FetchCredentials::Include,
                    &current_url,
                );
            }
            // #163 diagnosability: when the response arrived from a different
            // URL than the one the script asked for, say so — a same-origin
            // request that the server bounced to a cross-origin host reads
            // as "engine misjudged a same-origin fetch" otherwise. Chrome
            // names the redirect too; the no-redirect message stays
            // byte-identical (pinned by fetch_honors_request_credentials_
            // across_origins).
            let redirect_note = if current_url != url.as_str() {
                format!(" (after redirect to '{}')", current_url)
            } else {
                String::new()
            };
            let (error, kind) = if credentials == FetchCredentials::Include {
                (
                    format!(
                        "CORS error: credentialed request requires Access-Control-Allow-Origin '{}' and Access-Control-Allow-Credentials 'true'{}",
                        expected_origin, redirect_note
                    ),
                    diting_net::NetFailure::Other,
                )
            } else {
                (
                    format!(
                        "CORS error: Origin '{}' not in Access-Control-Allow-Origin '{}'{}",
                        expected_origin, allowed, redirect_note
                    ),
                    diting_net::NetFailure::cors_allow_origin(allowed),
                )
            };
            deps.push_failure(
                current_method.as_str(),
                error.clone(),
                kind,
                &current_url,
                &redirect_hops,
            );
            return Ok(FetchWalkOutcome {
                json: serde_json::json!({
                    "status": 0,
                    "body": "",
                    "url": url,
                    "headers": {},
                    "corsBlocked": true,
                    "corsError": error,
                })
                .to_string(),
                network: None,
            });
        }
    }

    // Fetch §4.9 Cross-Origin-Resource-Policy check on cross-origin `no-cors` responses.
    if !manual_redirect_hit && response_is_cors_tainted && mode == "no-cors" {
        if let Ok(final_parsed) = Url::parse(&current_url) {
            let eff_init = if tainted_origin {
                "null"
            } else {
                page_origin.as_str()
            };
            if let Err(corp_err) =
                crate::security::check_corp_headers(&resp_headers, eff_init, &final_parsed)
            {
                deps.push_failure(
                    current_method.as_str(),
                    corp_err.clone(),
                    diting_net::NetFailure::Other,
                    &current_url,
                    &redirect_hops,
                );
                return Ok(FetchWalkOutcome {
                    json: serde_json::json!({
                        "status": 0,
                        "body": "",
                        "url": url,
                        "headers": {},
                        "blocked": true,
                        "error": corp_err,
                        "redirect_chain": redirect_chain,
                    })
                    .to_string(),
                    network: None,
                });
            }
        }
    }

    let final_tao_origin = if tainted_origin {
        "null"
    } else {
        page_origin.as_str()
    };
    if tao_passed && !tao_hop_allows(&current_url, &resp_headers, final_tao_origin) {
        tao_passed = false;
    }
    let content_encoding = if !wire_meta.content_encoding.is_empty() {
        wire_meta.content_encoding.clone()
    } else {
        resp_headers
            .get("content-encoding")
            .map(|s| s.trim().to_ascii_lowercase())
            .unwrap_or_default()
    };
    let is_compressed = !already_decompressed && has_non_identity_encoding(&content_encoding);
    let is_opaque_no_cors = mode == "no-cors" && response_is_cors_tainted;
    let cors_exposed = !response_is_cors_tainted || mode == "cors";
    let response_start_ms = if from_cache {
        0.0
    } else {
        raw_response_start_ms
    };
    let server_timing = resp_headers
        .get("server-timing")
        .cloned()
        .unwrap_or_default();

    let body_limit = fetch_body_byte_limit();
    let advertised_cl = resp_headers
        .get("content-length")
        .and_then(|v| diting_net::parse_content_length_all_str(v));
    let is_chunked = resp_headers
        .get("transfer-encoding")
        .is_some_and(|v| v.to_ascii_lowercase().contains("chunked"));
    let has_small_cl = advertised_cl.is_some_and(|n| n <= 65_536) && !is_chunked;
    let custom_tight_cap =
        std::env::var("DITING_FETCH_BODY_LIMIT").is_ok() && body_limit < 1024 * 1024;
    let allow_over_cl = !custom_tight_cap;
    if deps.allow_stream
        && buffered_body.is_none()
        && !is_compressed
        && !manual_redirect_hit
        && (200..300).contains(&status)
        && (!is_opaque_no_cors || deps.has_explicit_signal)
        && (allow_over_cl || advertised_cl.is_none_or(|n| n <= body_limit))
        && (is_chunked || (!custom_tight_cap && (deps.has_explicit_signal || !has_small_cl)))
    {
        if let OpFetchOutcome::Live(live) = response {
            let event_request_headers = wire_request_headers
                .as_ref()
                .filter(|m| !m.is_empty())
                .cloned()
                .unwrap_or_else(|| final_hop_headers.clone());
            let cache_meta = deps
                .intercept_tx
                .is_none()
                .then(|| super::state::StreamCacheMeta {
                    origin: page_origin.clone(),
                    url: current_url.clone(),
                    effective_mode: eff_cache_mode.clone(),
                    status_text: wire_meta.status_text.clone().unwrap_or_default(),
                    req_headers: custom_headers.clone(),
                    content_encoding: content_encoding.clone(),
                    tao_passed,
                    next_hop_protocol: wire_meta.next_hop_protocol.clone(),
                    http_client: http_client.clone(),
                });
            deps.live_stream = Some(super::fetch_stream::spawn_live_fetch_stream(
                live,
                body_limit,
                url.clone(),
                method.clone(),
                status,
                resp_headers.clone(),
                event_request_headers,
                current_url.clone(),
                redirect_hops,
                deps.started_unix,
                initial_post_data,
                deps.intercept_row_id.clone(),
                Some(Arc::clone(&deps.http_cache)),
                cache_meta,
            ));
            let enc_sz = resp_headers
                .get("content-length")
                .and_then(|v| diting_net::parse_content_length_all_str(v))
                .unwrap_or(0);
            return Ok(FetchWalkOutcome {
                json: build_fetch_walk_json(&FetchWalkJsonInput {
                    status,
                    status_text: wire_meta.status_text.as_deref(),
                    body: "",
                    body_base64: "",
                    url: &url,
                    final_url: &current_url,
                    redirected: redirects_followed > 0,
                    redirect_chain: &redirect_chain,
                    headers: &resp_headers,
                    response_type: None,
                    cors_tainted: response_is_cors_tainted,
                    cors_exposed,
                    next_hop_protocol: &wire_meta.next_hop_protocol,
                    from_cache,
                    revalidated_304,
                    encoded_body_size: enc_sz,
                    content_encoding: &content_encoding,
                    redirect_count: redirects_followed,
                    redirect_start_ms,
                    redirect_end_ms,
                    response_start_ms,
                    tao_passed,
                    is_opaque_no_cors,
                    server_timing: &server_timing,
                    body_decode_error: None,
                }),
                network: None,
            });
        }
        unreachable!("buffered bodies never take the streaming path")
    }
    if let Some(len) = resp_headers
        .get("content-length")
        .and_then(|v| diting_net::parse_content_length_all_str(v))
    {
        if len > body_limit {
            return Err(deno_error::JsErrorBox::generic(format!(
                "fetch response body too large: content-length {} exceeds limit {} bytes",
                len, body_limit
            )));
        }
    }
    let raw_bytes: Vec<u8> = match buffered_body {
        Some(bytes) => {
            if bytes.len() > body_limit {
                return Err(deno_error::JsErrorBox::generic(format!(
                    "fetch response body exceeded limit of {} bytes",
                    body_limit
                )));
            }
            bytes
        }
        None => {
            let live = match &mut response {
                OpFetchOutcome::Live(r) => r,
                OpFetchOutcome::Buffered(_, _, _) | OpFetchOutcome::Cached(_) => {
                    unreachable!("buffered bodies never take the streaming path")
                }
            };
            match read_live_response_body(live, body_limit).await {
                Ok(bytes) => bytes,
                Err(Ok(msg)) => return Err(deno_error::JsErrorBox::generic(msg)),
                Err(Err(e)) => {
                    deps.push_failure(
                        current_method.as_str(),
                        e.to_string(),
                        diting_net::classify_transport(&e),
                        &current_url,
                        &redirect_hops,
                    );
                    return Err(deno_error::JsErrorBox::generic(e.to_string()));
                }
            }
        }
    };
    let encoded_body_size = cached_enc_size
        .or(wire_meta.encoded_body_size)
        .unwrap_or(raw_bytes.len());
    let (resp_bytes, body_decode_error) = match decode_buffered_wire_body(
        raw_bytes,
        &content_encoding,
        body_limit,
        is_compressed,
        current_method == diting_net::wire::Method::HEAD,
    ) {
        Ok(pair) => pair,
        Err(reason) => {
            deps.push_failure(
                current_method.as_str(),
                reason.clone(),
                diting_net::NetFailure::Other,
                &current_url,
                &redirect_hops,
            );
            return Err(deno_error::JsErrorBox::generic(reason));
        }
    };
    if !from_cache && !revalidated_304 && !manual_redirect_hit && deps.intercept_tx.is_none() {
        let req_hdrs = wire_request_headers
            .as_ref()
            .filter(|m| !m.is_empty())
            .unwrap_or(&final_hop_headers);
        store_terminal_fetch_caches(
            &deps.http_cache,
            http_client.as_deref(),
            &page_origin,
            &current_url,
            current_method.as_str(),
            &eff_cache_mode,
            status,
            wire_meta.status_text.as_deref().unwrap_or(""),
            &resp_headers,
            &custom_headers,
            req_hdrs,
            &resp_bytes,
            encoded_body_size,
            &content_encoding,
            tao_passed,
            &wire_meta.next_hop_protocol,
        );
    }
    let stored_text = diting_net::decode_devtools_body(
        &resp_bytes,
        resp_headers.get("content-type").map(|s| s.as_str()),
    );
    let resp_body_base64 = BASE64.encode(&resp_bytes);
    let event_request_headers = wire_request_headers
        .as_ref()
        .filter(|m| !m.is_empty())
        .cloned()
        .unwrap_or_else(|| final_hop_headers.clone());
    let (ev_url, ev_method, ev_redirects) =
        apply_sw_initial_hop(deps.sw_initial_hop.as_ref(), &url, &method, &redirect_hops);
    let network = FetchNetworkEvent {
        url: ev_url,
        method: ev_method,
        status,
        response_headers: resp_headers.clone(),
        request_headers: event_request_headers.clone(),
        body_size: resp_bytes.len(),
        stored_text: stored_text.clone(),
        resp_body_base64: resp_body_base64.clone(),
        final_url: current_url.clone(),
        redirects: ev_redirects,
        started: deps.started_unix,
        post_data: initial_post_data,
    };
    if let Some(cbs) = callbacks.as_ref() {
        super::fetch_intercept::notify_response_callbacks(
            cbs,
            &current_url,
            &method,
            status,
            &resp_headers,
            &event_request_headers,
            &resp_bytes,
        )
        .await;
    }
    let body_text = stored_text.unwrap_or_default();
    let out_json = build_terminal_walk_json(
        manual_redirect_hit,
        status,
        wire_meta.status_text.as_deref(),
        &body_text,
        &resp_body_base64,
        &url,
        &current_url,
        redirects_followed,
        &redirect_chain,
        &resp_headers,
        response_is_cors_tainted,
        cors_exposed,
        &wire_meta.next_hop_protocol,
        from_cache,
        revalidated_304,
        encoded_body_size,
        &content_encoding,
        redirect_start_ms,
        redirect_end_ms,
        response_start_ms,
        tao_passed,
        is_opaque_no_cors,
        &server_timing,
        body_decode_error.as_deref(),
    );
    Ok(FetchWalkOutcome {
        json: out_json,
        network: Some(network),
    })
}
