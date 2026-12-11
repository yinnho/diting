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
    combined_cors_header_value, cors_response_allows, cors_unsafe_request_header_names,
    is_cors_safelisted_method, parse_cors_header_list, preflight_allows_header,
    preflight_allows_method, request_origin,
};
use super::fetch_body_byte_limit;
use super::fetch_gate::validate_fetch_url;
use super::fetch_intercept::{
    apply_page_hop_defaults, apply_sw_initial_hop, filter_hop_custom_headers,
    maybe_intercept_redirect_hop, prune_redirect_headers, RedirectInterceptState,
};
use super::{fetch_referer, select_request_client, FetchCredentials, FETCH_REDIRECT_LIMIT};
use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use url::Url;

/// op_fetch_url's terminal response. The manual redirect walk yields a live
/// response; the stealth-first hop yields an already-buffered engine
/// response whose redirects were resolved — and per-hop revalidated —
/// inside the HttpClient.
enum OpFetchOutcome {
    Live(diting_net::wire::Response),
    Buffered(diting_net::Response),
}

/// Network-event payload the walk hands back to its driver, which records it
/// into OpState (`fetch-{N}` id space, body store, js_network_events) once
/// the walk returns and OpState is reachable again.
pub(crate) struct FetchNetworkEvent {
    pub(crate) url: String,
    pub(crate) method: String,
    pub(crate) status: u16,
    pub(crate) response_headers: std::collections::HashMap<String, String>,
    pub(crate) request_headers: std::collections::HashMap<String, String>,
    pub(crate) body_size: usize,
    pub(crate) stored_text: Option<String>,
    pub(crate) resp_body_base64: String,
    // #203 redirect observability — threaded to the recorded event.
    pub(crate) final_url: String,
    pub(crate) redirects: Vec<diting_net::RedirectHop>,
    /// Request dispatch time, unix seconds (#229).
    pub(crate) started: f64,
    /// Request body text (if non-empty) for `Network.getRequestPostData`.
    pub(crate) post_data: Option<String>,
}

/// A walk failure to replay into the network-event log. `url` is the
/// REQUESTED address (#203: rows used to carry only the last hop, so a
/// submit.htm bounced to error.taobao.com was unfindable by its original
/// URL); `final_url` is where the walk ended up — the response that
/// triggered the failure, or the redirect target that was refused.
pub(crate) struct FetchFailure {
    pub(crate) url: String,
    pub(crate) method: String,
    pub(crate) reason: String,
    /// What happened, as a value — `reason` is for people.
    pub(crate) kind: diting_net::NetFailure,
    pub(crate) final_url: String,
    pub(crate) redirects: Vec<diting_net::RedirectHop>,
    /// Request dispatch time, unix seconds (#229).
    pub(crate) started: f64,
}

/// What [`fetch_url_walk`] produces: the exact JSON envelope the op returns,
/// plus the network event to record (None on the preflight-reject paths,
/// which carry their failure through `deps.failures` instead).
pub(crate) struct FetchWalkOutcome {
    pub(crate) json: String,
    pub(crate) network: Option<FetchNetworkEvent>,
}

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
    pub(crate) live_stream: Option<super::state::LiveFetchStream>,
    pub(crate) intercept_tx:
        Option<tokio::sync::mpsc::UnboundedSender<super::state::InterceptedRequest>>,
    pub(crate) intercept_row_id: Option<String>,
    pub(crate) intercept_resource_type: String,
    pub(crate) sw_initial_hop: Option<(String, u16, String, String)>,
    pub(crate) base_custom_headers: std::collections::HashMap<String, String>,
    pub(crate) hop_headers_replaced: bool,
    pub(crate) cache_disabled: bool,
}

/// Drop-remove a pushed in-flight entry — the walk returns from a dozen
/// paths (redirect hops, fallback escapes, errors); Drop is the only
/// discipline that keeps the registry honest across all of them (#116).
struct InFlightEntryGuard {
    list: std::sync::Arc<std::sync::Mutex<Vec<diting_net::InFlightScripted>>>,
    pub(crate) url: String,
    pub(crate) method: String,
}

impl Drop for InFlightEntryGuard {
    fn drop(&mut self) {
        let mut l = self
            .list
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(pos) = l
            .iter()
            .position(|f| f.url == self.url && f.method == self.method)
        {
            l.remove(pos);
        }
    }
}

/// Case-insensitive header-name membership, shared by the hop-header merge
/// (custom headers win over browser defaults).
fn header_present(headers: &HashMap<String, String>, name: &str) -> bool {
    headers.keys().any(|k| k.eq_ignore_ascii_case(name))
}

/// Convert a buffered `diting_net::Response` (the stealth-first preflight,
/// #116) into the CORS preflight decision tuple: headers as a HeaderMap for
/// the method/header list parsers below, the two CORS answer headers, the
/// status.
fn buffered_preflight_parts(
    fr: &diting_net::Response,
) -> (diting_net::wire::header::HeaderMap, String, String, u16) {
    let mut headers = diting_net::wire::header::HeaderMap::new();
    for (name, value) in &fr.headers {
        if let (Ok(n), Ok(v)) = (
            diting_net::wire::header::HeaderName::try_from(name.as_str()),
            diting_net::wire::header::HeaderValue::try_from(value.as_str()),
        ) {
            headers.insert(n, v);
        }
    }
    (
        headers,
        fr.header("access-control-allow-origin")
            .unwrap_or("")
            .to_string(),
        fr.header("access-control-allow-credentials")
            .unwrap_or("")
            .to_string(),
        fr.status,
    )
}

/// CORS preflight (Fetch §4.8): an OPTIONS request carrying Origin and the
/// Access-Control-Request-* pair, answered by the method/header allow
/// lists. A transport failure or a refusal is the fetch's network error;
/// failure events go to `deps.failures` like every other hop.
#[allow(clippy::too_many_arguments)]
async fn cors_preflight(
    deps: &mut FetchWalkDeps,
    client: &diting_net::wire::Client,
    http_client: &Option<Arc<HttpClient>>,
    url: &str,
    method: &str,
    page_origin: &str,
    credentials: FetchCredentials,
    req_method: &diting_net::wire::Method,
    unsafe_header_names: &[String],
) -> Result<(), deno_error::JsErrorBox> {
    // Owned copies so the body reads exactly as it did inline (preflight
    // is the rare cross-origin non-simple path; three small clones).
    let (url, method, page_origin) = (url.to_string(), method.to_string(), page_origin.to_string());
    let mut preflight_request = client
        .request(diting_net::wire::Method::OPTIONS, &url)
        .header("Origin", &page_origin)
        .header("Access-Control-Request-Method", method.as_str());
    if !unsafe_header_names.is_empty() {
        preflight_request = preflight_request.header(
            "Access-Control-Request-Headers",
            unsafe_header_names.join(","),
        );
    }
    // The preflight's three headers (never cookies — a CORS preflight
    // is never credentialed), as one map so both transports send the
    // same request.
    let mut preflight_headers: HashMap<String, String> = HashMap::new();
    preflight_headers.insert("Origin".to_string(), page_origin.clone());
    preflight_headers.insert("Access-Control-Request-Method".to_string(), method.clone());
    if !unsafe_header_names.is_empty() {
        preflight_headers.insert(
            "Access-Control-Request-Headers".to_string(),
            unsafe_header_names.join(","),
        );
    }
    // #116: the preflight rides the same transport the main request
    // will — stealth-first on a stealth page, before the plain client.
    // `None` (plain context) leaves the plain path exactly as it was.
    let stealth_preflight = match http_client.as_ref() {
        Some(hc) => match url::Url::parse(&url) {
            Ok(u) => {
                let doc_init =
                    (!deps.document_url.is_empty()).then_some(deps.document_url.as_str());
                hc.scripted_stealth_hop_with_initiator(
                    &diting_net::wire::Method::OPTIONS,
                    &u,
                    doc_init,
                    None,
                    None,
                    Some(&preflight_headers),
                    false,
                )
                .await
            }
            Err(_) => None,
        },
        None => None,
    };
    let (pf_headers, allowed_origin, allow_credentials, preflight_status) = match &stealth_preflight
    {
        Some(Ok(fr)) => buffered_preflight_parts(fr),
        // #62: no plain retry for a preflight the stealth stack could not
        // carry — same one-face-per-session rule as the main hop. Chrome
        // rejects the fetch (network failure) instead of re-asking on a
        // second, un-emulated TLS stack.
        Some(Err(se)) => {
            let error = format!("CORS preflight failed: {se}");
            deps.failures.push(FetchFailure {
                url: url.clone(),
                method: method.clone(),
                reason: error.clone(),
                kind: diting_net::NetFailure::Other,
                final_url: url.clone(),
                redirects: Vec::new(),
                started: deps.started_unix,
            });
            return Err(deno_error::JsErrorBox::generic(error));
        }
        None => match preflight_request.send().await {
            Ok(p) => (
                p.headers().clone(),
                combined_cors_header_value(p.headers(), "access-control-allow-origin"),
                combined_cors_header_value(p.headers(), "access-control-allow-credentials"),
                p.status().as_u16(),
            ),
            Err(e) => {
                let error = format!("CORS preflight failed: {e}");
                deps.failures.push(FetchFailure {
                    url: url.clone(),
                    method: method.clone(),
                    reason: error.clone(),
                    kind: diting_net::NetFailure::Other,
                    final_url: url.clone(),
                    redirects: Vec::new(),
                    started: deps.started_unix,
                });
                return Err(deno_error::JsErrorBox::generic(error));
            }
        },
    };

    // Every preflight rejection below is an early exit the JS side sees as
    // a rejected promise — each must leave a status-0 network event with
    // the reason, or the request vanishes from /network (the same ghost
    // the taobao punished-mtop report chased on the response-side gate).
    let mut reject_preflight = |message: String| -> deno_error::JsErrorBox {
        deps.failures.push(FetchFailure {
            url: url.clone(),
            method: method.clone(),
            reason: message.clone(),
            kind: diting_net::NetFailure::Other,
            final_url: url.clone(),
            redirects: Vec::new(),
            started: deps.started_unix,
        });
        deno_error::JsErrorBox::generic(message)
    };

    // Fetch validates the preflight's HTTP status before its CORS headers;
    // the only observable difference is which error a 403-without-ACAO
    // preflight reports.
    if !(200..300).contains(&preflight_status) {
        return Err(reject_preflight(format!(
            "CORS preflight returned HTTP {}",
            preflight_status
        )));
    }
    if !cors_response_allows(
        credentials,
        &page_origin,
        &allowed_origin,
        &allow_credentials,
    ) {
        return Err(reject_preflight(format!(
            "CORS preflight: Origin '{}' not allowed by Access-Control-Allow-Origin '{}'",
            page_origin, allowed_origin
        )));
    }

    // The preflight must actually authorize the method and the unsafe
    // headers — a server that allows the origin but never listed the
    // method/headers does not consent to this request (obscura "enforce
    // CORS preflight permissions" fix, 04f0475).
    let allowed_methods = parse_cors_header_list(&pf_headers, "access-control-allow-methods")
        .ok_or_else(|| {
            reject_preflight(
                "CORS preflight returned an invalid Access-Control-Allow-Methods value".to_string(),
            )
        })?;
    let allowed_headers = parse_cors_header_list(&pf_headers, "access-control-allow-headers")
        .ok_or_else(|| {
            reject_preflight(
                "CORS preflight returned an invalid Access-Control-Allow-Headers value".to_string(),
            )
        })?;
    let credentialed = credentials == FetchCredentials::Include;
    if !preflight_allows_method(req_method, &allowed_methods, credentialed) {
        return Err(reject_preflight(format!(
            "CORS preflight did not allow method '{}'",
            req_method
        )));
    }
    if let Some(name) = unsafe_header_names
        .iter()
        .find(|name| !preflight_allows_header(name, &allowed_headers, credentialed))
    {
        return Err(reject_preflight(format!(
            "CORS preflight did not allow request header '{}'",
            name
        )));
    }
    Ok(())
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
    let referrer_policy = deps.referrer_policy.clone();
    let referrer_init = deps.referrer_init.clone();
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
        deps.failures.push(FetchFailure {
            url: url.clone(),
            method: method.clone(),
            reason: error.clone(),
            kind: diting_net::NetFailure::Other,
            final_url: url.clone(),
            redirects: Vec::new(),
            started: deps.started_unix,
        });
        return Ok(FetchWalkOutcome {
            json: serde_json::json!({
                "status": 0,
                "body": "",
                "url": url,
                "headers": {},
                "blocked": true,
                "error": error,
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
        && (!is_cors_safelisted_method(&req_method) || !unsafe_header_names.is_empty());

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

    let mut response = loop {
        let mut req = client.request(current_method.clone(), &current_url);

        // Cross-origin and credentials are per-hop: a redirect can change
        // either answer (upstream b744b9b). Browsers send Origin on every
        // non-GET/HEAD request too — same-origin POSTs carry it (SolidStart
        // server functions 403 without it), so gate on method, not just domain.
        let current_is_cross_origin = request_origin(&current_url)
            .map(|o| o != page_origin)
            .unwrap_or(false);
        let method_needs_origin = current_method != diting_net::wire::Method::GET
            && current_method != diting_net::wire::Method::HEAD;

        let credentials_allowed = credentials.allows(&page_origin, &current_url);
        let mut hop_cookie_header: Option<String> = None;
        if credentials_allowed {
            if let Some(ref jar) = cookie_jar {
                if let Ok(parsed_url) = url::Url::parse(&current_url) {
                    // SameSite send gate: fetch()/XHR are subresources, so
                    // Lax/Strict cookies never ride a cross-site hop.
                    let send_ctx = diting_net::cookies::SendContext::subresource(
                        !diting_net::site::is_same_site(&fetch_initiator, &parsed_url),
                    );
                    let cookie_header = jar.get_cookie_header_for(&parsed_url, &send_ctx);
                    if !cookie_header.is_empty() {
                        // #228: the cookie rides `req` only — `hop_headers`
                        // (fed to the stealth hop) must not carry it or the
                        // stealth stack would double-send its own jar copy.
                        hop_cookie_header = Some(cookie_header.clone());
                        req = req.header("Cookie", &cookie_header);
                    }
                }
            }
        }

        // Per-hop effective scripted headers: the first hop sends everything
        // as the script shaped it; after a credential-triggering or
        // method-downgrading redirect the stripped subset rides instead.
        let mut hop_headers =
            filter_hop_custom_headers(&custom_headers, strip_credentials, strip_body_headers);
        apply_page_hop_defaults(
            &mut hop_headers,
            http_client.as_ref(),
            deps.hop_headers_replaced,
            deps.cache_disabled,
        )
        .await;

        // Build the hop's complete browser-default header set ONCE so both the
        // stealth-first hop and the plain wire request send identical headers.
        let effective_origin: &str = if tainted_origin {
            "null"
        } else {
            page_origin.as_str()
        };
        if (method_needs_origin || current_is_cross_origin || tainted_origin)
            && !header_present(&hop_headers, "origin")
        {
            hop_headers.insert("Origin".into(), effective_origin.to_string());
        }
        const DEFAULT_UA: &str = diting_env::chrome_target::UA_DEFAULT;
        let ua_override = hop_headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("user-agent"))
            .map(|(_, v)| v.clone());
        let client_ua = match http_client.as_ref() {
            Some(hc) => hc.user_agent.read().await.clone(),
            None => DEFAULT_UA.to_string(),
        };
        let effective_ua = ua_override.clone().unwrap_or(client_ua);
        let (sec_ch_ua, sec_ch_ua_platform) =
            diting_net::client::derive_client_hints(&effective_ua);
        if ua_override.is_none() {
            hop_headers.insert("User-Agent".into(), effective_ua);
        }
        let sec_fetch_site = diting_net::site::sec_fetch_site(
            Some(&fetch_initiator),
            &url::Url::parse(&current_url).unwrap_or_else(|_| fetch_initiator.clone()),
        );
        let sec_fetch_mode = if mode.is_empty() {
            "cors"
        } else {
            mode.as_str()
        };
        for (name, value) in [
            ("sec-ch-ua", sec_ch_ua),
            ("sec-ch-ua-mobile", "?0".to_string()),
            ("sec-ch-ua-platform", sec_ch_ua_platform),
            ("accept", "*/*".to_string()),
            ("sec-fetch-site", sec_fetch_site.to_string()),
            ("sec-fetch-mode", sec_fetch_mode.to_string()),
            ("sec-fetch-dest", "empty".to_string()),
        ] {
            if !header_present(&hop_headers, name) {
                hop_headers.insert(name.to_string(), value);
            }
        }
        if !header_present(&hop_headers, "referer")
            && (!document_url.is_empty() || referrer_init != "about:client")
        {
            if let Ok(target) = Url::parse(&current_url) {
                let doc = Url::parse(&document_url).unwrap_or_else(|_| target.clone());
                let ref_val = fetch_referer(&referrer_policy, &referrer_init, &doc, &target);
                if !ref_val.is_empty() {
                    hop_headers.insert("Referer".into(), ref_val);
                }
            }
        }
        for (k, v) in &hop_headers {
            req = req.header(k.as_str(), v.as_str());
        }
        let hop_ctype = hop_headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
            .map(|(_, v)| v.clone());
        final_hop_headers = hop_headers.clone();
        // #228: HAR/network faces read the wire set — the hop's headers plus
        // the Cookie the transport sent.
        if let Some(ck) = &hop_cookie_header {
            final_hop_headers.insert("Cookie".to_string(), ck.clone());
        }

        if !current_body.is_empty() {
            req = req.body(current_body.clone());
        }

        if let Some(ref counter) = in_flight {
            counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        // #309: Drop-decrement — the three manual subs below only ran on
        // hop completion; a fetch() op future cancelled mid-send by the
        // next navigation's realm swap never reached any of them and the
        // page's counter leaked +1, permanently disarming the settle fast
        // paths for the session.
        let _in_flight = diting_net::client::InFlightDecrement(in_flight.clone());
        // #116: register the hop so a hung scripted request is observable
        // while it hangs (fetch/XHR promises that never settle read on the
        // surface as a silent EVAL_TIMEOUT). Dropped — i.e. removed — on
        // every exit path of this hop.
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

        // #116 stealth-first hop: on a stealth page the scripted request
        // rides the wreq emulation stack BEFORE the plain client — the same
        // TLS fingerprint the navigation above it presented, so the cookie
        // jar never appears behind two JA3s (the bilibili-412-shaped tell
        // that held scripted requests until xhr.timeout fired while the
        // document request sailed through). Some(Ok) settles the whole
        // request here: the stealth walk re-validates SSRF per hop,
        // downgrades 303-class redirects and stores cookies itself.
        // Some(Err) means the stealth stack fired and failed — fall
        // through to plain. None (plain context) keeps the plain path
        // exactly as it was.
        // Bypass StealthHttpClient's internal auto-redirect walk when Fetch
        // requires per-hop control (non-follow redirect modes, CORS-preflighted
        // hops that may redirect and require re-preflighting, or plain http://
        // requests with custom scripted headers that must survive same-origin
        // redirects).
        let stealth_hop = if redirect_mode != "follow"
            || needs_preflight
            || deps.intercept_tx.is_some()
            || (deps.allow_stream && current_url.starts_with("http://"))
            || (!custom_headers.is_empty() && current_url.starts_with("http://"))
        {
            None
        } else {
            match http_client.as_ref() {
                Some(hc) => match url::Url::parse(&current_url) {
                    Ok(u) => {
                        let doc_init = (!document_url.is_empty()).then_some(document_url.as_str());
                        hc.scripted_stealth_hop_with_initiator(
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
        if let Some(Ok(buffered)) = stealth_hop {
            drop(_in_flight);
            // #231: the stealth walk resolved its redirects inside the
            // client — adopt the trail (target+status hops and the
            // url-only chain) so the network face reports the wander
            // on the stealth build too, not just the final URL.
            for hop in &buffered.redirect_hops {
                if request_origin(&hop.url)
                    .is_some_and(|o| !page_origin.is_empty() && o != page_origin)
                {
                    cors_tainted = true;
                    if mode == "same-origin" {
                        let error = format!(
                            "Same-origin mode error: redirect to cross-origin URL '{}' blocked",
                            hop.url
                        );
                        deps.failures.push(FetchFailure {
                            url: url.clone(),
                            method: current_method.as_str().to_string(),
                            reason: error.clone(),
                            kind: diting_net::NetFailure::Other,
                            final_url: hop.url.clone(),
                            redirects: redirect_hops.clone(),
                            started: deps.started_unix,
                        });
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
                }
            }
            redirects_followed += buffered.redirect_hops.len();
            redirect_hops.extend(buffered.redirect_hops.iter().cloned());
            redirect_chain.extend(buffered.redirect_hops.iter().map(|h| h.url.clone()));
            break OpFetchOutcome::Buffered(buffered);
        }
        if let Some(Err(e)) = stealth_hop {
            // #62: a stealth page never swaps TLS stacks mid-session.
            // Chrome fails the fetch when its connection fails; the old
            // fall-through to the plain client let one transient
            // ProxyConnect resurface the request on the raw, un-emulated
            // face — the same cookie jar behind two JA3s the hop comment
            // above warns about. The JS face converts this to TypeError
            // "Failed to fetch"; the real reason stays in the network
            // event for observability.
            drop(_in_flight);
            deps.failures.push(FetchFailure {
                url: url.clone(),
                method: current_method.as_str().to_string(),
                reason: e.to_string(),
                kind: e.failure(),
                final_url: current_url.clone(),
                redirects: redirect_hops.clone(),
                started: deps.started_unix,
            });
            return Err(deno_error::JsErrorBox::generic(e.to_string()));
        }

        let resp = match req.send().await {
            Ok(r) => r,
            Err(e) => {
                drop(_in_flight);
                deps.failures.push(FetchFailure {
                    url: url.clone(),
                    method: current_method.as_str().to_string(),
                    reason: e.to_string(),
                    kind: diting_net::classify_transport(&e),
                    final_url: current_url.clone(),
                    redirects: redirect_hops.clone(),
                    started: deps.started_unix,
                });
                return Err(deno_error::JsErrorBox::generic(e.to_string()));
            }
        };

        drop(_in_flight);

        if credentials_allowed {
            if let Some(ref jar) = cookie_jar {
                if let Ok(parsed_url) = url::Url::parse(&current_url) {
                    let send_ctx = diting_net::cookies::SendContext::subresource(
                        !diting_net::site::is_same_site(&fetch_initiator, &parsed_url),
                    );
                    for val in resp.headers().get_all(diting_net::wire::header::SET_COOKIE) {
                        if let Ok(s) = val.to_str() {
                            jar.set_cookie_in_context(s, &parsed_url, &send_ctx, "http");
                        }
                    }
                }
            }
        }

        let is_fetch_redirect_status =
            matches!(resp.status().as_u16(), 301 | 302 | 303 | 307 | 308);
        if !is_fetch_redirect_status {
            break OpFetchOutcome::Live(resp);
        }

        // Fetch §4.2 step 6: `redirect: "manual"` returns an opaque-redirect
        // filtered response without following Location; `redirect: "error"`
        // rejects any redirect status with a network error.
        if redirect_mode == "manual" {
            manual_redirect_hit = true;
            break OpFetchOutcome::Live(resp);
        }
        if redirect_mode == "error" {
            let error = format!(
                "Redirect blocked by RequestRedirect 'error' (HTTP {})",
                resp.status().as_u16()
            );
            deps.failures.push(FetchFailure {
                url: url.clone(),
                method: current_method.as_str().to_string(),
                reason: error.clone(),
                kind: diting_net::NetFailure::Other,
                final_url: current_url.clone(),
                redirects: redirect_hops.clone(),
                started: deps.started_unix,
            });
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

        let location_header = resp
            .headers()
            .get(diting_net::wire::header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let Some(location) = location_header else {
            // 3xx without a Location header is not actually a redirect.
            break OpFetchOutcome::Live(resp);
        };

        let base = match url::Url::parse(&current_url) {
            Ok(b) => b,
            Err(_) => break OpFetchOutcome::Live(resp),
        };
        let next_url = match base.join(&location) {
            Ok(u) => u,
            Err(_) => break OpFetchOutcome::Live(resp),
        };

        // Re-validate every redirect target against the SSRF policy.
        if let Err(reason) = validate_fetch_url(&next_url) {
            let error = format!("Redirect to forbidden URL blocked: {}", reason);
            deps.failures.push(FetchFailure {
                url: url.clone(),
                method: current_method.as_str().to_string(),
                reason: error.clone(),
                kind: super::fetch_gate::gate_failure(&next_url),
                final_url: next_url.to_string(),
                redirects: redirect_hops.clone(),
                started: deps.started_unix,
            });
            return Ok(FetchWalkOutcome {
                json: serde_json::json!({
                    "status": 0,
                    "body": "",
                    "url": next_url.to_string(),
                    "headers": {},
                    "blocked": true,
                    "error": error,
                    "redirect_chain": redirect_chain,
                })
                .to_string(),
                network: None,
            });
        }

        redirect_chain.push(next_url.to_string());
        redirect_hops.push(diting_net::RedirectHop {
            url: next_url.to_string(),
            status: resp.status().as_u16(),
            headers: diting_net::collect_response_headers(resp.headers()),
            request_method: Some(current_method.as_str().to_string()),
            request_headers: Some(final_hop_headers.clone()),
            request_post_data: (!current_body.is_empty())
                .then(|| String::from_utf8_lossy(&current_body).into_owned()),
        });
        redirects_followed += 1;
        if redirects_followed > FETCH_REDIRECT_LIMIT {
            let error = format!("Too many redirects (>{})", FETCH_REDIRECT_LIMIT);
            deps.failures.push(FetchFailure {
                url: url.clone(),
                method: current_method.as_str().to_string(),
                reason: error.clone(),
                kind: diting_net::NetFailure::Other,
                final_url: next_url.to_string(),
                redirects: redirect_hops.clone(),
                started: deps.started_unix,
            });
            return Ok(FetchWalkOutcome {
                json: serde_json::json!({
                    "status": 0,
                    "body": "",
                    "url": next_url.to_string(),
                    "headers": {},
                    "blocked": true,
                    "error": error,
                    "redirect_chain": redirect_chain,
                })
                .to_string(),
                network: None,
            });
        }

        // The CORS check applies to every tainted response, redirect
        // responses included: a cross-origin server must authorize the
        // redirect itself before the follow happens.
        if mode == "cors" && cors_tainted {
            let allowed = combined_cors_header_value(resp.headers(), "access-control-allow-origin");
            let allow_credentials =
                combined_cors_header_value(resp.headers(), "access-control-allow-credentials");
            if !cors_response_allows(credentials, effective_origin, &allowed, &allow_credentials) {
                let error = format!(
                    "CORS error: redirect to '{}' blocked: Origin '{}' not in Access-Control-Allow-Origin '{}'",
                    next_url, effective_origin, allowed
                );
                deps.failures.push(FetchFailure {
                    url: url.clone(),
                    method: current_method.as_str().to_string(),
                    reason: error.clone(),
                    kind: diting_net::NetFailure::Other,
                    final_url: current_url.clone(),
                    redirects: redirect_hops.clone(),
                    started: deps.started_unix,
                });
                return Ok(FetchWalkOutcome {
                    json: serde_json::json!({
                        "status": 0,
                        "body": "",
                        "url": url,
                        "headers": {},
                        "corsBlocked": true,
                        "corsError": error,
                        "redirect_chain": redirect_chain,
                    })
                    .to_string(),
                    network: None,
                });
            }
        }
        let next_is_cross_origin = request_origin(next_url.as_str())
            .map(|o| !page_origin.is_empty() && o != page_origin)
            .unwrap_or(false);
        if mode == "same-origin" && next_is_cross_origin {
            let error = format!(
                "Same-origin mode error: redirect to cross-origin URL '{}' blocked",
                next_url
            );
            deps.failures.push(FetchFailure {
                url: url.clone(),
                method: current_method.as_str().to_string(),
                reason: error.clone(),
                kind: diting_net::NetFailure::Other,
                final_url: next_url.to_string(),
                redirects: redirect_hops.clone(),
                started: deps.started_unix,
            });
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
        // Fetch §4.4 step 10: if current URL's origin != location URL's origin
        // AND request's origin != current URL's origin, set tainted-origin flag.
        if request_origin(next_url.as_str()) != request_origin(&current_url)
            && current_is_cross_origin
        {
            tainted_origin = true;
        }
        cors_tainted = cors_tainted || next_is_cross_origin;

        // Browser semantics: 301/302/303 downgrade to GET with no body (303
        // unconditionally; 301/302 only when the method actually changes —
        // a GET→GET redirect keeps its header list). 307/308 preserve
        // method and body.
        let status_code = resp.status().as_u16();
        let method_downgrades = status_code == 303
            || ((status_code == 301 || status_code == 302)
                && current_method != diting_net::wire::Method::GET
                && current_method != diting_net::wire::Method::HEAD);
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

        // Fetch §4.4 HTTP-redirect fetch: re-preflight cross-origin redirects with unsafe method/headers.
        if mode == "cors" && next_is_cross_origin && redirect_crosses_origin {
            let hop_custom =
                filter_hop_custom_headers(&custom_headers, strip_credentials, strip_body_headers);
            let hop_unsafe = cors_unsafe_request_header_names(&hop_custom);
            if !is_cors_safelisted_method(&current_method) || !hop_unsafe.is_empty() {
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

    // The stealth hop resolved (and revalidated) its redirects inside
    // the HttpClient; adopt its final URL so the CORS check and the passive
    // observers below see where the content actually came from.
    let mut wire_request_headers: Option<std::collections::HashMap<String, String>> = None;
    let (status, resp_headers, buffered_body): (
        u16,
        std::collections::HashMap<String, String>,
        Option<Vec<u8>>,
    ) = match &response {
        OpFetchOutcome::Live(r) => {
            let status = r.status().as_u16();
            let headers = diting_net::collect_response_headers(r.headers());
            (status, headers, None)
        }
        OpFetchOutcome::Buffered(r) => {
            current_url = r.url.to_string();
            // #228: a served Buffered outcome knows its own #97 wire
            // snapshot — the set the transport actually sent, cookies
            // included. Prefer it over the walk's reconstruction; the
            // empty map of a synthesized response falls back below.
            wire_request_headers = Some(r.request_headers.clone());
            (r.status, r.headers.clone(), Some(r.body.clone()))
        }
    };

    // #224: a real wire response is never status 0 — that is the client
    // layer's marker for "no servable response" (tracker block, transport
    // refused, synthesized empty). Chrome rejects those fetches with
    // TypeError; passing the row through as a live response hands the page
    // an opaque status-0 Response or a 0-byte success it cannot tell apart
    // from the real thing, so the page's catch/toast/retry paths never run
    // (the doudian broken-pipe retries completed as exactly this shape).
    if status == 0 {
        let error = "request blocked or the transport produced no response (status 0)".to_string();
        deps.failures.push(FetchFailure {
            url: url.clone(),
            method: current_method.as_str().to_string(),
            reason: error.clone(),
            kind: diting_net::NetFailure::Other,
            final_url: current_url.clone(),
            redirects: redirect_hops.clone(),
            started: deps.started_unix,
        });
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
            deps.failures.push(FetchFailure {
                url: url.clone(),
                method: current_method.as_str().to_string(),
                reason: error.clone(),
                kind,
                final_url: current_url.clone(),
                redirects: redirect_hops.clone(),
                started: deps.started_unix,
            });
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
                deps.failures.push(FetchFailure {
                    url: url.clone(),
                    method: current_method.as_str().to_string(),
                    reason: corp_err.clone(),
                    kind: diting_net::NetFailure::Other,
                    final_url: current_url.clone(),
                    redirects: redirect_hops.clone(),
                    started: deps.started_unix,
                });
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

    // Cap the buffered body (upstream #581): the retained-for-CDP limits
    // above only gate the cache, never the allocation, and everything
    // downstream (utf8-lossy, base64) copies the full buffer again.
    // Content-Length is checked before reading; a lying or absent header
    // still runs into the per-chunk check while streaming.
    let body_limit = fetch_body_byte_limit();
    if let Some(len) = resp_headers
        .get("content-length")
        .and_then(|v| v.trim().parse::<usize>().ok())
    {
        if len > body_limit {
            return Err(deno_error::JsErrorBox::generic(format!(
                "fetch response body too large: content-length {} exceeds limit {} bytes",
                len, body_limit
            )));
        }
    }
    if deps.allow_stream
        && buffered_body.is_none()
        && !manual_redirect_hit
        && (200..300).contains(&status)
    {
        if let OpFetchOutcome::Live(live) = response {
            let event_request_headers = wire_request_headers
                .as_ref()
                .filter(|m| !m.is_empty())
                .cloned()
                .unwrap_or_else(|| final_hop_headers.clone());
            let (aborted, _) = tokio::sync::watch::channel(false);
            deps.live_stream = Some(super::state::LiveFetchStream {
                resp: tokio::sync::Mutex::new(Some(live)),
                aborted,
                recorded: std::sync::atomic::AtomicBool::new(false),
                bytes: tokio::sync::Mutex::new(Vec::new()),
                body_limit,
                url: url.clone(),
                method: method.clone(),
                status,
                response_headers: resp_headers.clone(),
                request_headers: event_request_headers,
                final_url: current_url.clone(),
                redirects: redirect_hops,
                started: deps.started_unix,
                post_data: initial_post_data,
                intercept_row_id: deps.intercept_row_id.clone(),
                worker_wid: None,
            });
            return Ok(FetchWalkOutcome {
                json: serde_json::json!({
                    "status": status, "body": "", "bodyBase64": "", "url": url,
                    "final_url": current_url, "redirected": redirects_followed > 0,
                    "redirect_chain": redirect_chain, "headers": resp_headers,
                    "corsTainted": response_is_cors_tainted,
                })
                .to_string(),
                network: None,
            });
        }
        unreachable!("buffered bodies never take the streaming path")
    }
    let resp_bytes: Vec<u8> = match buffered_body {
        // The fallback pre-buffered its body; the per-chunk cap the
        // streaming path enforces applies to it as one shot.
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
            // buffered_body is Some exactly for the Buffered outcome, so
            // streaming here implies Live.
            let live = match &mut response {
                OpFetchOutcome::Live(r) => r,
                OpFetchOutcome::Buffered(_) => {
                    unreachable!("buffered bodies never take the streaming path")
                }
            };
            let mut bytes: Vec<u8> = Vec::new();
            loop {
                let chunk = match live.chunk().await {
                    Ok(Some(chunk)) => chunk,
                    Ok(None) => break,
                    Err(e) => {
                        // A body that dies mid-stream is a failed request:
                        // it leaves a row, as every other failure does.
                        deps.failures.push(FetchFailure {
                            url: url.clone(),
                            method: current_method.as_str().to_string(),
                            reason: e.to_string(),
                            kind: diting_net::classify_transport(&e),
                            final_url: current_url.clone(),
                            redirects: redirect_hops.clone(),
                            started: deps.started_unix,
                        });
                        return Err(deno_error::JsErrorBox::generic(e.to_string()));
                    }
                };
                bytes.extend_from_slice(&chunk);
                if bytes.len() > body_limit {
                    return Err(deno_error::JsErrorBox::generic(format!(
                        "fetch response body exceeded limit of {} bytes",
                        body_limit
                    )));
                }
            }
            bytes
        }
    };
    // Chromium DevTools body policy (Chrome 152 verified, obscura #791): a
    // declared non-UTF-8 charset (GBK) decodes to text with base64Encoded=false;
    // opaque or undecodable bodies travel base64 byte-exact.
    let stored_text = diting_net::decode_devtools_body(
        &resp_bytes,
        resp_headers.get("content-type").map(|s| s.as_str()),
    );
    let resp_body_base64 = BASE64.encode(&resp_bytes);

    // #228: the transport's own wire snapshot when one exists (stealth
    // Buffered outcome), else the walk's reconstruction (plain
    // Live path — hop headers + the Cookie inserted at hop build time).
    let event_request_headers = wire_request_headers
        .as_ref()
        .filter(|m| !m.is_empty())
        .cloned()
        .unwrap_or_else(|| final_hop_headers.clone());

    // Hand the success network event to the driver (recorded once the walk
    // returns and OpState is reachable again), then fire the passive
    // on_response observers.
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
        if cbs.has_response_callbacks().await {
            let info = diting_net::RequestInfo {
                url: url::Url::parse(&current_url)
                    .unwrap_or_else(|_| url::Url::parse("about:blank").unwrap()),
                method: method.clone(),
                headers: resp_headers.clone(),
                resource_type: diting_net::ResourceType::Fetch,
            };
            let net_resp = diting_net::Response {
                url: url::Url::parse(&current_url)
                    .unwrap_or_else(|_| url::Url::parse("about:blank").unwrap()),
                status,
                headers: resp_headers.clone(),
                body: resp_bytes.to_vec(),
                redirected_from: Vec::new(),
                redirect_hops: Vec::new(),
                request_headers: event_request_headers.clone(),
                from_cache: false,
            };
            cbs.fire_response(&info, &net_resp).await;
        }
    }

    if manual_redirect_hit {
        return Ok(FetchWalkOutcome {
            json: serde_json::json!({
                "status": 0,
                "body": "",
                "bodyBase64": "",
                "url": current_url,
                "final_url": current_url,
                "redirected": false,
                "redirect_chain": redirect_chain,
                "headers": {},
                "responseType": "opaqueredirect",
                "corsTainted": response_is_cors_tainted,
            })
            .to_string(),
            network: Some(network),
        });
    }

    Ok(FetchWalkOutcome {
        json: serde_json::json!({
            "status": status,
            "body": stored_text.unwrap_or_default(),
            "bodyBase64": resp_body_base64,
            "url": url,
            "final_url": current_url,
            "redirected": redirects_followed > 0,
            "redirect_chain": redirect_chain,
            "headers": resp_headers,
            "corsTainted": response_is_cors_tainted,
        })
        .to_string(),
        network: Some(network),
    })
}
