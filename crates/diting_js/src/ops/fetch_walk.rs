//! The transport half of the scripted fetch()/XHR path, split out of
//! ops/mod.rs (god-file ratchet): the walk's send-clonable input/output
//! types and the manual SSRF-revalidated redirect walk itself. Everything
//! here is OpState-free by design — the sync-XHR driver runs this walk on
//! a worker thread where Rc/RefCell state cannot follow.

use std::collections::HashMap;
use std::sync::Arc;

use super::FETCH_REDIRECT_LIMIT;
use super::cors::{
    combined_cors_header_value, cors_preflight, cors_response_allows,
    cors_unsafe_request_header_names, is_cors_safelisted_method, request_origin,
};
use super::fetch_gate::validate_fetch_url_with_private;
use super::fetch_intercept::{
    RedirectInterceptState, apply_page_hop_defaults, filter_hop_custom_headers,
    maybe_intercept_redirect_hop, prune_redirect_headers,
};
use super::fetch_ops::fetch_ops_preload::{
    InFlightEntryGuard, attach_hop_headers_to_req, check_manual_redirect_gate,
    populate_browser_hop_headers, tao_hop_allows_ex,
};
use super::fetch_walk_finalize::{TerminalWalkState, finalize_fetch_walk_response};
use super::referrer::last_valid_referrer_token;
use diting_net::cache_fetch::{
    FetchCacheEntry, FetchCacheLookup, FetchCacheStore, apply_request_cache_headers,
    effective_cache_mode,
};
use url::Url;

/// op_fetch_url's terminal response. The manual redirect walk yields a live
/// response; the stealth-first hop yields an already-buffered engine
/// response whose redirects were resolved — and per-hop revalidated —
/// inside the HttpClient.
pub(super) enum OpFetchOutcome {
    Live(diting_net::wire::Response),
    Buffered(diting_net::Response, diting_net::WireResponseMeta, bool),
    Cached(FetchCacheEntry),
}

pub(crate) use super::fetch_ops::fetch_ops_preload::{
    FetchFailure, FetchNetworkEvent, FetchWalkOutcome,
};
pub(crate) use super::fetch_types::{FetchOpResponse, FetchWalkDeps};

/// The transport half of op_fetch_url, shared verbatim by the deferred async
/// op and the sync-XHR op (obscura#908): client selection, CORS preflight,
/// the manual SSRF-revalidated redirect walk, scripted per-hop headers, the
/// terminal CORS check, the body cap, and response-callback dispatch. Touches
/// no OpState — everything stateful rides inside `deps` as Send clones;
/// failure events collect into `deps.failures` and the success network event
/// returns in the outcome, both for the driver to record once the walk
/// returns and OpState is reachable again.
#[optimize(size)]
pub(crate) async fn fetch_url_walk(
    deps: &mut FetchWalkDeps,
) -> Result<FetchWalkOutcome, diting_runtime::JsErrorBox> {
    let mut url = deps.url.clone();
    if deps.upgrade_insecure_requests
        && url.len() >= 7
        && url.as_bytes()[..7].eq_ignore_ascii_case(b"http://")
    {
        url = format!("https://{}", &url[7..]);
    }
    let method = deps.method.clone();
    let mode = deps.mode.clone();
    let redirect_mode = if deps.redirect_mode.is_empty() {
        "follow".to_string()
    } else {
        deps.redirect_mode.clone()
    };
    let page_origin = deps.page_origin.clone();
    let document_url = deps.document_url.clone();
    // The fetch's initiator for site classification: an explicit frame/incumbent
    // initiator (or `"null"` when sandboxed-opaque), else the document, else the
    // origin string, else an opaque sentinel (bare tool fetch — no page).
    let initial_opaque_initiator = deps.initiator_url.as_deref() == Some("null");
    let fetch_initiator: url::Url = deps
        .initiator_url
        .as_deref()
        .filter(|s| *s != "null")
        .and_then(|s| url::Url::parse(s).ok())
        .or_else(|| url::Url::parse(&document_url).ok())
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

    if let Ok(parsed_file) = Url::parse(&url)
        && parsed_file.scheme() == "file"
    {
        let allow = document_url.starts_with("file://")
            && matches!(method.to_ascii_uppercase().as_str(), "GET" | "HEAD")
            && http_client
                .as_ref()
                .is_some_and(|c| c.file_jail_root().is_some());
        if !allow {
            let error = "net::ERR_FAILED".to_string();
            deps.push_failure(
                &method,
                error.clone(),
                diting_net::NetFailure::Other,
                &url,
                &[],
            );
            return Ok(FetchWalkOutcome {
                resp: FetchOpResponse::blocked(url, Some(error)),
                network: None,
            });
        }
        let hc = http_client.as_ref().expect("checked above");
        return match hc.fetch_file_url_checked(&parsed_file).await {
            Ok(resp) => {
                let raw = if method.eq_ignore_ascii_case("HEAD") {
                    Vec::new()
                } else {
                    resp.body
                };
                let len = raw.len();
                let ct = resp.headers.get("content-type").map(String::as_str);
                let (body_str, exact_utf8) = match String::from_utf8(raw) {
                    Ok(s) => (s, true),
                    Err(e) => {
                        let b64 =
                            super::fetch_ops::fetch_ops_preload::fast_base64_encode(e.as_bytes());
                        return Ok(FetchWalkOutcome {
                            resp: FetchOpResponse {
                                status: resp.status,
                                status_text: Some("OK".to_string()),
                                url: url.clone(),
                                final_url: Some(resp.url.to_string()),
                                redirected: Some(false),
                                redirect_chain: Some(Vec::new()),
                                headers: resp.headers,
                                response_type: Some("basic".to_string()),
                                cors_tainted: Some(false),
                                cors_exposed: Some(true),
                                encoded_body_size: Some(len),
                                decoded_body_size: Some(len),
                                body_is_exact_utf8: false,
                                body: Some(String::from_utf8_lossy(e.as_bytes()).into_owned()),
                                body_base64: Some(b64),
                                ..FetchOpResponse::default()
                            },
                            network: None,
                        });
                    }
                };
                let (body_b64, omit_b64) =
                    super::fetch_ops::fetch_ops_preload::encode_optional_body_base64(
                        deps.require_b64,
                        &mode,
                        &deps.intercept_resource_type,
                        ct,
                        Some(&body_str),
                        body_str.as_bytes(),
                    );
                Ok(FetchWalkOutcome {
                    resp: FetchOpResponse {
                        status: resp.status,
                        status_text: Some("OK".to_string()),
                        url: url.clone(),
                        final_url: Some(resp.url.to_string()),
                        redirected: Some(false),
                        redirect_chain: Some(Vec::new()),
                        headers: resp.headers,
                        response_type: Some("basic".to_string()),
                        cors_tainted: Some(false),
                        cors_exposed: Some(true),
                        encoded_body_size: Some(len),
                        decoded_body_size: Some(len),
                        body_is_exact_utf8: exact_utf8 && omit_b64,
                        body: Some(body_str),
                        body_base64: (!omit_b64).then_some(body_b64),
                        ..FetchOpResponse::default()
                    },
                    network: None,
                })
            }
            Err(e) => {
                let error = e.to_string();
                deps.push_failure(&method, error.clone(), e.failure(), &url, &[]);
                Ok(FetchWalkOutcome {
                    resp: FetchOpResponse::blocked(url, Some(error)),
                    network: None,
                })
            }
        };
    }

    let allow_private_network = http_client
        .as_ref()
        .is_some_and(|client| client.allow_private_network);
    let pick_hop_client = |target_url: String| {
        let http_client = http_client.clone();
        let proxy_url = proxy_url.clone();
        async move {
            match &http_client {
                Some(hc) => hc
                    .request_client_vetted(&target_url)
                    .await
                    .map_err(|e| (e.to_string(), e.failure())),
                None => super::fetch_client::select_request_client_with_private(
                    &target_url,
                    proxy_url.as_deref(),
                    allow_private_network,
                )
                .await
                .map_err(|e| (e, diting_net::NetFailure::Other)),
            }
        }
    };

    let req_method: diting_net::wire::Method =
        method.parse().unwrap_or(diting_net::wire::Method::GET);

    // W3C Mixed Content §4.1: block insecure `http://` fetches from `https://`
    // document/window origins (excluding potentially trustworthy loopback/localhost
    // hosts and ServiceWorker global fetches).
    if mode != "navigate"
        && !deps.skip_doc_csp
        && super::fetch_auth::is_mixed_content_blocked(&page_origin, &url)
    {
        let error = format!(
            "Mixed Content: blocked insecure request to '{}' from '{}'",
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
            resp: FetchOpResponse::blocked(url, Some(error)),
            network: None,
        });
    }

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
            resp: FetchOpResponse::blocked(url, Some(error)),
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
        let pf_client = match pick_hop_client(url.clone()).await {
            Ok(c) => c,
            Err((msg, kind)) => {
                deps.push_failure(&method, msg.clone(), kind, &url, &[]);
                return Err(diting_runtime::JsErrorBox::generic(msg));
            }
        };
        cors_preflight(
            deps,
            &pf_client,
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
    let mut explicit_basic_auth = deps.explicit_basic_auth.clone();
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
    let mut ever_crossed_site = false;
    let mut ever_crossed_origin = false;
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
    if let Some(cbs) = callbacks.as_ref()
        && cbs.has_request_callbacks().await
    {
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

    let eff_cache_mode = effective_cache_mode(&deps.cache_mode, &custom_headers).to_string();
    let mut revalidate_entry: Option<FetchCacheEntry>;

    let mut final_cookie_fp: Option<u64>;
    let mut live_first_interim_at: Option<std::time::Instant>;
    let response = loop {
        live_first_interim_at = None;
        let current_is_cross_origin = request_origin(&current_url)
            .map(|o| o != page_origin)
            .unwrap_or(false);
        if initial_opaque_initiator {
            ever_crossed_site = true;
        }
        if let Ok(parsed_cur) = Url::parse(&current_url) {
            if !diting_net::site::is_same_site(&fetch_initiator, &parsed_cur) {
                ever_crossed_site = true;
            }
            if !ever_crossed_site {
                for anc in &deps.site_chain {
                    if anc == "null" {
                        ever_crossed_site = true;
                        break;
                    }
                    if let Ok(anc_u) = Url::parse(anc)
                        && !diting_net::site::is_same_site(&anc_u, &parsed_cur)
                    {
                        ever_crossed_site = true;
                        break;
                    }
                }
            }
            if fetch_initiator.origin() != parsed_cur.origin() {
                ever_crossed_origin = true;
            }
        }
        let effective_origin: &str = if tainted_origin {
            "null"
        } else {
            page_origin.as_str()
        };
        let mut hop_headers =
            filter_hop_custom_headers(&custom_headers, strip_credentials, strip_body_headers);
        let credentials_allowed = credentials.allows(&page_origin, &current_url);
        let has_explicit_auth = hop_headers
            .keys()
            .any(|k| k.eq_ignore_ascii_case("authorization"));
        let mut used_cached_auth = false;
        if !has_explicit_auth
            && credentials_allowed
            && !current_is_cross_origin
            && !strip_credentials
            && explicit_basic_auth.is_none()
            && let Some((u, p)) =
                super::fetch_auth::lookup_basic_auth(&deps.basic_auth_store, &current_url)
        {
            hop_headers.insert(
                "Authorization".to_string(),
                super::fetch_auth::encode_basic_header(&u, &p),
            );
            used_cached_auth = true;
        }
        let mut hop_cookie_header: Option<diting_net::wire::header::HeaderValue> = None;
        if credentials_allowed
            && let Some(ref jar) = cookie_jar
            && let Ok(parsed_url) = url::Url::parse(&current_url)
        {
            let send_ctx = diting_net::cookies::SendContext::subresource(ever_crossed_site);
            let cookie_header = jar.get_cookie_header_for(&parsed_url, &send_ctx);
            if let Some(cookie_val) = diting_net::cookies::cookie_header_value(&cookie_header) {
                hop_cookie_header = Some(cookie_val);
            }
        }
        let hop_cookie_fp = diting_net::cache_policy::cookie_fingerprint_bytes(
            hop_cookie_header
                .as_ref()
                .map(|v| v.as_bytes())
                .or_else(|| {
                    diting_net::cache_policy::get_header_ci(&hop_headers, "cookie")
                        .map(str::as_bytes)
                }),
        );
        final_cookie_fp = hop_cookie_fp;
        let mut cache_lookup_headers = hop_headers.clone();
        let hop_is_cross_origin = url::Url::parse(&current_url)
            .ok()
            .is_some_and(|u| u.origin().ascii_serialization() != page_origin);
        if !mode.eq_ignore_ascii_case("no-cors")
            && (hop_is_cross_origin || tainted_origin)
            && !effective_origin.is_empty()
            && !cache_lookup_headers
                .keys()
                .any(|k| k.eq_ignore_ascii_case("origin"))
        {
            cache_lookup_headers.insert("Origin".to_string(), effective_origin.to_string());
        }
        let cache_lookup = if deps.intercept_tx.is_none() {
            deps.http_cache.lookup_fetch(
                &page_origin,
                &current_url,
                hop_cookie_fp,
                current_method.as_str(),
                &eff_cache_mode,
                &cache_lookup_headers,
                deps.cache_disabled,
            )
        } else {
            FetchCacheLookup::Miss {
                add_no_cache_headers: false,
            }
        };
        revalidate_entry = match &cache_lookup {
            FetchCacheLookup::Revalidate { entry, .. } => Some(entry.clone()),
            _ => None,
        };
        if matches!(cache_lookup, FetchCacheLookup::OnlyIfCachedMiss) {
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

        let hop_outcome = if let FetchCacheLookup::Hit(entry) = cache_lookup {
            final_hop_headers = hop_headers;
            OpFetchOutcome::Cached(entry)
        } else {
            // Pick and SSRF-vet the client per hop so redirect hops cannot
            // reuse an unguarded auto-proxy client or bypass `pre_vet_auto_proxy_host`.
            let client = match pick_hop_client(current_url.clone()).await {
                Ok(c) => c,
                Err((msg, kind)) => {
                    deps.push_failure(
                        current_method.as_str(),
                        msg.clone(),
                        kind,
                        &current_url,
                        &redirect_hops,
                    );
                    return Err(diting_runtime::JsErrorBox::generic(msg));
                }
            };
            let mut req = client
                .request(current_method.clone(), &current_url)
                .gzip(false)
                .deflate(false)
                .brotli(false)
                .zstd(false);

            if let Some(ref ck) = hop_cookie_header {
                req = req.header("Cookie", ck.clone());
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
                ever_crossed_site,
                ever_crossed_origin,
                redirects_followed,
                current_is_cross_origin,
                tainted_origin,
                effective_origin,
                &mode,
                &deps.intercept_resource_type,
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
                final_hop_headers.insert(
                    "Cookie".to_string(),
                    String::from_utf8_lossy(ck.as_bytes()).into_owned(),
                );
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
                || deps.force_stream
                || explicit_basic_auth.is_some()
                || used_cached_auth
                || (deps.allow_stream && current_url.starts_with("http://"))
                || (!custom_headers.is_empty() && current_url.starts_with("http://"))
            {
                None
            } else {
                match http_client.as_ref() {
                    Some(hc) => match url::Url::parse(&current_url) {
                        Ok(u) => {
                            let doc_init = deps
                                .initiator_url
                                .as_deref()
                                .filter(|s| *s != "null")
                                .or_else(|| {
                                    (!document_url.is_empty()).then_some(document_url.as_str())
                                });
                            hc.scripted_stealth_single_hop_with_meta(
                                &current_method,
                                &u,
                                doc_init,
                                (!current_body.is_empty()).then_some(current_body.as_slice()),
                                hop_ctype.as_deref(),
                                Some(&hop_headers),
                                credentials_allowed,
                                ever_crossed_site,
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
                    return Err(diting_runtime::JsErrorBox::generic(e.to_string()));
                }
                None => {
                    let live_interim_slot: Arc<std::sync::Mutex<Option<std::time::Instant>>> =
                        Arc::new(std::sync::Mutex::new(None));
                    let build_retry_req =
                        |retry_client: &diting_net::wire::Client,
                         force_close: bool,
                         extra_auth: Option<&str>| {
                            if let Ok(mut g) = live_interim_slot.lock() {
                                *g = None;
                            }
                            let mut r = retry_client
                                .request(current_method.clone(), &current_url)
                                .gzip(false)
                                .deflate(false)
                                .brotli(false)
                                .zstd(false);
                            if let Some(ref ck) = hop_cookie_header {
                                r = r.header("Cookie", ck.clone());
                            }
                            r = attach_hop_headers_to_req(
                                r,
                                &hop_headers,
                                hop_cookie_header.is_some(),
                            );
                            if let Some(auth_val) = extra_auth {
                                r = r.header("Authorization", auth_val);
                            }
                            if force_close {
                                r = r.header("Connection", "close");
                            }
                            if !current_body.is_empty() {
                                r = r.body(current_body.clone());
                            } else if matches!(current_method.as_str(), "POST" | "PUT") {
                                r = r.body(Vec::new());
                            }
                            let slot_cl = Arc::clone(&live_interim_slot);
                            r.on_informational(move |_status| {
                                if let Ok(mut g) = slot_cl.lock() {
                                    g.get_or_insert_with(std::time::Instant::now);
                                }
                            })
                        };
                    let fresh_retry_client = || {
                        let http_client = http_client.clone();
                        let current_url = current_url.clone();
                        let fallback = client.clone();
                        async move {
                            match &http_client {
                                Some(hc) => hc
                                    .clone_fresh_pool()
                                    .request_client_vetted(&current_url)
                                    .await
                                    .unwrap_or(fallback),
                                None => fallback,
                            }
                        }
                    };
                    let req = {
                        let slot_cl = Arc::clone(&live_interim_slot);
                        req.on_informational(move |_status| {
                            if let Ok(mut g) = slot_cl.lock() {
                                g.get_or_insert_with(std::time::Instant::now);
                            }
                        })
                    };
                    let mut resp_res = req.send().await;
                    if let Err(ref e) = resp_res {
                        let es = format!("{e:?}").to_ascii_lowercase();
                        let stale_eof = !deps.is_stream_upload
                            && (es.contains("incomplete")
                                || es.contains("closed before message completed")
                                || es.contains("unexpected eof")
                                || es.contains("connection closed")
                                || es.contains("broken pipe")
                                || es.contains("connection reset")
                                || es.contains("channel closed")
                                || es.contains("parse")
                                || es.contains("invalid"));
                        if stale_eof {
                            // RFC 9112 §9.6: automatically retry once on a fresh
                            // connection pool when a reused pooled keep-alive socket
                            // hits premature EOF after a server closed it.
                            let rc = fresh_retry_client().await;
                            resp_res = build_retry_req(&rc, true, None).send().await;
                        }
                    }
                    // RFC 9110 §15.5.22: retry HTTP 421 Misdirected Request once
                    // on a genuinely new non-coalesced connection when the body is replayable.
                    if let Ok(ref r) = resp_res
                        && r.status().as_u16() == 421
                        && !deps.is_stream_upload
                    {
                        let rc = fresh_retry_client().await;
                        resp_res = build_retry_req(&rc, true, None).send().await;
                    }
                    // RFC 7617 / XHR §4.5.1: transparently answer an HTTP 401 Basic
                    // challenge once when explicit XHR credentials or cached session
                    // credentials are available and no explicit Authorization header
                    // was supplied by the caller.
                    if let Ok(ref r) = resp_res
                        && r.status().as_u16() == 401
                        && !deps.is_stream_upload
                        && credentials_allowed
                        && !current_is_cross_origin
                        && !strip_credentials
                        && !has_explicit_auth
                        && super::fetch_auth::has_basic_challenge(r.headers())
                        && let Some((u, p)) = explicit_basic_auth.clone().or_else(|| {
                            super::fetch_auth::lookup_basic_auth(
                                &deps.basic_auth_store,
                                &current_url,
                            )
                        })
                    {
                        super::fetch_auth::store_basic_auth(
                            &deps.basic_auth_store,
                            &current_url,
                            &u,
                            &p,
                        );
                        let auth_hdr = super::fetch_auth::encode_basic_header(&u, &p);
                        final_hop_headers.insert("Authorization".to_string(), auth_hdr.clone());
                        let rc = fresh_retry_client().await;
                        resp_res = build_retry_req(&rc, false, Some(&auth_hdr)).send().await;
                    }
                    let resp = match resp_res {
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
                            return Err(diting_runtime::JsErrorBox::generic(e.to_string()));
                        }
                    };
                    drop(_in_flight);
                    live_first_interim_at = live_interim_slot.lock().ok().and_then(|g| *g);
                    if credentials_allowed
                        && let Some(ref jar) = cookie_jar
                        && let Ok(parsed_url) = url::Url::parse(&current_url)
                    {
                        let send_ctx =
                            diting_net::cookies::SendContext::subresource(ever_crossed_site);
                        for val in resp.headers().get_all(diting_net::wire::header::SET_COOKIE) {
                            if let Ok(s) = std::str::from_utf8(val.as_bytes()) {
                                jar.set_cookie_in_context(s, &parsed_url, &send_ctx, "http");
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
        let is_fetch_redirect_status = diting_net::is_redirect_status(status_code);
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
        let mut next_url = match base.join(&location) {
            Ok(u) => u,
            Err(_) => break hop_outcome,
        };
        let raw_next_url = next_url.to_string();

        // Re-validate every redirect target against the SSRF policy.
        if let Err(reason) = validate_fetch_url_with_private(&next_url, allow_private_network) {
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
        // Pre-hop CSP redirect check (Fetch §4.4 / CSP3 §4.1.2): runs BEFORE
        // mixed-content blocking and before sending the redirected request so
        // CSP reports are generated and blocked targets are never hit.
        if let (Some(csp), Some(kind)) = (deps.csp_policy.as_ref(), deps.csp_kind.as_deref()) {
            let doc_u = url::Url::parse(&document_url).ok();
            if !csp.is_empty()
                && !csp.allows_url_kind_redirect(
                    kind,
                    doc_u.as_ref(),
                    &next_url,
                    deps.csp_nonce.as_deref(),
                )
            {
                deps.csp_blocked_url = Some(next_url.to_string());
                let error = format!(
                    "Blocked redirected request to '{}' by Content-Security-Policy",
                    next_url
                );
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
        }
        // W3C Upgrade Insecure Requests §4.1: upgrade `http:` redirect targets
        // AFTER CSP evaluation (so Report-Only `*-src https:` still sees the
        // pre-upgrade hop) and BEFORE Mixed Content blocking.
        if deps.upgrade_insecure_requests && next_url.scheme().eq_ignore_ascii_case("http") {
            let _ = next_url.set_scheme("https");
        }
        // W3C Mixed Content §4.1: block redirects from HTTPS origins to insecure HTTP URLs.
        if mode != "navigate"
            && !deps.skip_doc_csp
            && super::fetch_auth::is_mixed_content_blocked(&page_origin, next_url.as_str())
        {
            let error = format!(
                "Mixed Content: blocked redirected request to insecure '{}'",
                next_url
            );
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

        let (hop_resp_headers, hop_req_headers, hop_allowed_origin, hop_allow_credentials) =
            match &hop_outcome {
                OpFetchOutcome::Live(resp) => (
                    diting_net::collect_response_headers_with_ext(
                        resp.headers(),
                        resp.extensions(),
                    ),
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
        if !deps.cache_disabled
            && !matches!(hop_outcome, OpFetchOutcome::Cached(_))
            && deps.intercept_tx.is_none()
        {
            deps.http_cache.store_fetch(FetchCacheStore {
                origin: &page_origin,
                url: &current_url,
                cookie_fp: hop_cookie_fp,
                method: current_method.as_str(),
                effective_mode: &eff_cache_mode,
                status: status_code,
                status_text: "",
                resp_headers: &hop_resp_headers,
                req_headers: &cache_lookup_headers,
                body: &[],
                encoded_body_size: 0,
                content_encoding: "",
                tao_passed,
                next_hop_protocol: "http/1.1",
            });
        }

        if !saw_redirect {
            saw_redirect = true;
            redirect_start_ms = 0.0;
        }
        redirect_end_ms = walk_start.elapsed().as_secs_f64() * 1000.0;
        if tao_passed
            && !tao_hop_allows_ex(
                &current_url,
                &hop_resp_headers,
                &page_origin,
                tainted_origin,
            )
        {
            tao_passed = false;
        }
        // Fetch §4.4 step 13: apply the redirect response's Referrer-Policy
        // header (if any valid token is present) to subsequent hops.
        if let Some(rp_hdr) = hop_resp_headers.get("referrer-policy")
            && let Some(new_pol) = last_valid_referrer_token(rp_hdr)
        {
            referrer_policy = new_pol;
        }

        redirect_chain.push(raw_next_url);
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
            explicit_basic_auth = None;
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
                let pf_client = match pick_hop_client(current_url.clone()).await {
                    Ok(c) => c,
                    Err((msg, kind)) => {
                        deps.push_failure(
                            current_method.as_str(),
                            msg.clone(),
                            kind,
                            &current_url,
                            &redirect_hops,
                        );
                        return Err(diting_runtime::JsErrorBox::generic(msg));
                    }
                };
                cors_preflight(
                    deps,
                    &pf_client,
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

    finalize_fetch_walk_response(
        deps,
        TerminalWalkState {
            response,
            url,
            current_url,
            method,
            current_method,
            mode,
            credentials,
            page_origin,
            eff_cache_mode,
            custom_headers,
            final_hop_headers,
            final_cookie_fp,
            revalidate_entry,
            cors_tainted,
            tainted_origin,
            manual_redirect_hit,
            tao_passed,
            redirects_followed,
            redirect_chain,
            redirect_hops,
            redirect_start_ms,
            redirect_end_ms,
            walk_start,
            live_first_interim_at,
            initial_post_data,
            callbacks,
        },
    )
    .await
}
