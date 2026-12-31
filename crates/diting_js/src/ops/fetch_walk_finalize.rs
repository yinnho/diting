//! Terminal response assembly for [`super::fetch_walk::fetch_url_walk`]:
//! 304 cache merge, status-0 guard, CORS/CORP enforcement, streaming handoff,
//! bounded body read/decompression, terminal HTTP cache storage, and response
//! callback dispatch.

use std::collections::HashMap;
use std::sync::Arc;

use url::Url;

use super::FetchCredentials;
use super::cors::{cors_response_allows, request_origin};
use super::fetch_intercept::apply_sw_initial_hop;
use super::fetch_ops::fetch_ops_preload::{
    FetchNetworkEvent, FetchWalkOutcome, build_stream_walk_resp, build_terminal_walk_resp,
    decode_and_encode_walk_body, decode_buffered_wire_body, has_non_identity_encoding,
    read_live_response_body, tao_hop_allows_ex,
};
use super::fetch_types::{FetchOpResponse, FetchWalkDeps};
use super::fetch_walk::OpFetchOutcome;
use diting_net::{FetchCacheEntry, FetchCacheStore};

pub(super) struct TerminalWalkState {
    pub(super) response: OpFetchOutcome,
    pub(super) url: String,
    pub(super) current_url: String,
    pub(super) method: String,
    pub(super) current_method: diting_net::wire::Method,
    pub(super) mode: String,
    pub(super) credentials: FetchCredentials,
    pub(super) page_origin: String,
    pub(super) eff_cache_mode: String,
    pub(super) custom_headers: HashMap<String, String>,
    pub(super) final_hop_headers: HashMap<String, String>,
    pub(super) final_cookie_fp: Option<u64>,
    pub(super) revalidate_entry: Option<FetchCacheEntry>,
    pub(super) cors_tainted: bool,
    pub(super) tainted_origin: bool,
    pub(super) manual_redirect_hit: bool,
    pub(super) tao_passed: bool,
    pub(super) redirects_followed: usize,
    pub(super) redirect_chain: Vec<String>,
    pub(super) redirect_hops: Vec<diting_net::RedirectHop>,
    pub(super) redirect_start_ms: f64,
    pub(super) redirect_end_ms: f64,
    pub(super) walk_start: std::time::Instant,
    pub(super) live_first_interim_at: Option<std::time::Instant>,
    pub(super) initial_post_data: Option<String>,
    pub(super) callbacks: Option<Arc<diting_net::CallbackRegistry>>,
}

#[optimize(size)]
pub(super) async fn finalize_fetch_walk_response(
    deps: &mut FetchWalkDeps,
    st: TerminalWalkState,
) -> Result<FetchWalkOutcome, diting_runtime::JsErrorBox> {
    let TerminalWalkState {
        mut response,
        url,
        mut current_url,
        method,
        current_method,
        mode,
        credentials,
        page_origin,
        eff_cache_mode,
        custom_headers,
        final_hop_headers,
        final_cookie_fp,
        mut revalidate_entry,
        cors_tainted,
        tainted_origin,
        manual_redirect_hit,
        mut tao_passed,
        redirects_followed,
        redirect_chain,
        redirect_hops,
        redirect_start_ms,
        redirect_end_ms,
        walk_start,
        live_first_interim_at,
        initial_post_data,
        callbacks,
    } = st;

    let raw_response_start_ms = walk_start.elapsed().as_secs_f64() * 1000.0;
    let mut wire_request_headers: Option<HashMap<String, String>> = None;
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
            let mut meta = diting_net::extract_wire_response_meta(r);
            meta.first_interim_response_at = live_first_interim_at;
            let headers =
                diting_net::collect_response_headers_with_ext(r.headers(), r.extensions());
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
                first_interim_response_at: None,
                final_response_headers_at: None,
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
    let build_store_req_headers =
        |base_headers: &HashMap<String, String>| -> HashMap<String, String> {
            let mut out = base_headers.clone();
            let eff_origin = if tainted_origin {
                "null"
            } else {
                page_origin.as_str()
            };
            let is_xo = cors_tainted
                || url::Url::parse(&current_url)
                    .ok()
                    .is_some_and(|u| u.origin().ascii_serialization() != page_origin);
            if !mode.eq_ignore_ascii_case("no-cors")
                && is_xo
                && !eff_origin.is_empty()
                && !out.keys().any(|k| k.eq_ignore_ascii_case("origin"))
            {
                out.insert("Origin".to_string(), eff_origin.to_string());
            }
            out
        };
    if status == 304
        && let Some(base) = revalidate_entry.take()
    {
        let store_req_headers = build_store_req_headers(&custom_headers);
        let merged = deps.http_cache.merge_304_fetch(
            &page_origin,
            &current_url,
            final_cookie_fp,
            &base,
            &resp_headers,
            &store_req_headers,
            tao_passed,
            &wire_meta.next_hop_protocol,
        );
        status = merged.status;
        resp_headers = merged.headers;
        wire_meta.status_text = Some(merged.status_text);
        wire_meta.encoded_body_size = Some(merged.encoded_body_size);
        cached_enc_size = Some(merged.encoded_body_size);
        buffered_body = Some(merged.body);
        already_decompressed = true;
        revalidated_304 = true;
    }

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
            resp: FetchOpResponse::blocked_with_chain(url, error, redirect_chain),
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
                resp: FetchOpResponse::cors_blocked(url, error, None),
                network: None,
            });
        }
    }

    if !manual_redirect_hit
        && response_is_cors_tainted
        && mode == "no-cors"
        && let Ok(final_parsed) = Url::parse(&current_url)
    {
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
                resp: FetchOpResponse::blocked_with_chain(url, corp_err, redirect_chain),
                network: None,
            });
        }
    }

    if tao_passed && !tao_hop_allows_ex(&current_url, &resp_headers, &page_origin, tainted_origin) {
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
    let first_interim_response_start_ms = if from_cache {
        None
    } else {
        wire_meta
            .first_interim_response_at
            .map(|t| t.saturating_duration_since(walk_start).as_secs_f64() * 1000.0)
    };
    let final_response_headers_start_ms = if from_cache {
        None
    } else {
        Some(
            wire_meta
                .final_response_headers_at
                .map(|t| t.saturating_duration_since(walk_start).as_secs_f64() * 1000.0)
                .unwrap_or(raw_response_start_ms),
        )
    };
    let response_start_ms = if from_cache {
        0.0
    } else {
        first_interim_response_start_ms
            .or(final_response_headers_start_ms)
            .unwrap_or(raw_response_start_ms)
    };
    let server_timing = resp_headers
        .get("server-timing")
        .cloned()
        .unwrap_or_default();

    let (body_limit, explicit_limit) = diting_env::env_knobs::fetch_body_limit_bytes();
    let advertised_cl = resp_headers
        .get("content-length")
        .and_then(|v| diting_net::parse_content_length_all_str(v));
    let is_chunked = resp_headers
        .get("transfer-encoding")
        .is_some_and(|v| v.to_ascii_lowercase().contains("chunked"));
    let has_small_cl = advertised_cl.is_some_and(|n| n <= 65_536) && !is_chunked;
    let custom_tight_cap = explicit_limit && body_limit < 1024 * 1024;
    let allow_over_cl = !custom_tight_cap;
    if deps.allow_stream
        && buffered_body.is_none()
        && !is_compressed
        && !manual_redirect_hit
        && (200..300).contains(&status)
        && status != 204
        && status != 205
        && (!is_opaque_no_cors || deps.has_explicit_signal)
        && (allow_over_cl || advertised_cl.is_none_or(|n| n <= body_limit))
        && (is_chunked
            || (deps.force_stream && advertised_cl != Some(0))
            || (!custom_tight_cap && (deps.has_explicit_signal || !has_small_cl)))
    {
        if let OpFetchOutcome::Live(live) = response {
            let event_request_headers = wire_request_headers
                .as_ref()
                .filter(|m| !m.is_empty())
                .cloned()
                .unwrap_or_else(|| final_hop_headers.clone());
            let cache_meta = (!deps.cache_disabled && deps.intercept_tx.is_none()).then(|| {
                super::state::StreamCacheMeta {
                    origin: page_origin.clone(),
                    url: current_url.clone(),
                    cookie_fp: final_cookie_fp,
                    effective_mode: eff_cache_mode.clone(),
                    status_text: wire_meta.status_text.clone().unwrap_or_default(),
                    req_headers: build_store_req_headers(&custom_headers),
                    content_encoding: content_encoding.clone(),
                    tao_passed,
                    next_hop_protocol: wire_meta.next_hop_protocol.clone(),
                }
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
                resp: build_stream_walk_resp(
                    status,
                    wire_meta.status_text.as_deref(),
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
                    enc_sz,
                    &content_encoding,
                    redirect_start_ms,
                    redirect_end_ms,
                    response_start_ms,
                    first_interim_response_start_ms,
                    final_response_headers_start_ms,
                    tao_passed,
                    is_opaque_no_cors,
                    &server_timing,
                ),
                network: None,
            });
        }
        unreachable!("buffered bodies never take the streaming path")
    }
    if let Some(len) = resp_headers
        .get("content-length")
        .and_then(|v| diting_net::parse_content_length_all_str(v))
        && len > body_limit
    {
        return Err(diting_runtime::JsErrorBox::generic(format!(
            "fetch response body too large: content-length {} exceeds limit {} bytes",
            len, body_limit
        )));
    }
    let raw_bytes: Vec<u8> = match buffered_body {
        Some(bytes) => {
            if bytes.len() > body_limit {
                return Err(diting_runtime::JsErrorBox::generic(format!(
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
                Err(Ok(msg)) => return Err(diting_runtime::JsErrorBox::generic(msg)),
                Err(Err(e)) => {
                    deps.push_failure(
                        current_method.as_str(),
                        e.to_string(),
                        diting_net::classify_transport(&e),
                        &current_url,
                        &redirect_hops,
                    );
                    return Err(diting_runtime::JsErrorBox::generic(e.to_string()));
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
            return Err(diting_runtime::JsErrorBox::generic(reason));
        }
    };
    if !deps.cache_disabled
        && !from_cache
        && !revalidated_304
        && !manual_redirect_hit
        && deps.intercept_tx.is_none()
    {
        let store_req_headers = build_store_req_headers(&custom_headers);
        deps.http_cache.store_fetch(FetchCacheStore {
            origin: &page_origin,
            url: &current_url,
            cookie_fp: final_cookie_fp,
            method: current_method.as_str(),
            effective_mode: &eff_cache_mode,
            status,
            status_text: wire_meta.status_text.as_deref().unwrap_or(""),
            resp_headers: &resp_headers,
            req_headers: &store_req_headers,
            body: &resp_bytes,
            encoded_body_size,
            content_encoding: &content_encoding,
            tao_passed,
            next_hop_protocol: &wire_meta.next_hop_protocol,
        });
    }
    let (stored_text, resp_body_base64, omit_b64) = decode_and_encode_walk_body(
        deps.require_b64,
        &deps.mode,
        &deps.intercept_resource_type,
        &resp_headers,
        &resp_bytes,
    );
    let event_request_headers = wire_request_headers
        .as_ref()
        .filter(|m| !m.is_empty())
        .cloned()
        .unwrap_or_else(|| final_hop_headers.clone());
    let (ev_url, ev_method, ev_redirects) =
        apply_sw_initial_hop(deps.sw_initial_hop.as_ref(), &url, &method, &redirect_hops);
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
    let decoded_len = resp_bytes.len();
    // Iframe navigations (`mode == "navigate"`) and image subresources consume
    // `bodyBase64` exclusively when present; omit the duplicate `body` string
    // copy to avoid redundant UTF-8->UTF-16LE conversion in V8 while still
    // retaining `stored_text` on `FetchNetworkEvent` for DevTools.
    let skip_dup_body_text = !omit_b64
        && (mode == "navigate" || deps.intercept_resource_type.eq_ignore_ascii_case("Image"));
    let (ev_stored_text, body_text) = if skip_dup_body_text {
        (stored_text, String::new())
    } else {
        let ev_txt = stored_text.clone();
        (ev_txt, stored_text.unwrap_or_default())
    };
    let network = FetchNetworkEvent {
        url: ev_url,
        method: ev_method,
        status,
        response_headers: resp_headers.clone(),
        request_headers: event_request_headers,
        body_size: decoded_len,
        stored_text: ev_stored_text,
        raw_bytes: resp_bytes,
        final_url: current_url.clone(),
        redirects: ev_redirects,
        started: deps.started_unix,
        post_data: initial_post_data,
    };
    let b64_opt = (!omit_b64).then_some(resp_body_base64);
    let out_resp = build_terminal_walk_resp(
        manual_redirect_hit,
        status,
        wire_meta.status_text.as_deref(),
        body_text,
        b64_opt,
        omit_b64,
        decoded_len,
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
        first_interim_response_start_ms,
        final_response_headers_start_ms,
        tao_passed,
        is_opaque_no_cors,
        &server_timing,
        body_decode_error.as_deref(),
    );
    Ok(FetchWalkOutcome {
        resp: out_resp,
        network: Some(network),
    })
}
