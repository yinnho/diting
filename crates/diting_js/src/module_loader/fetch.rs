//! HTTP transport and CORS/CORP/CSP checks for dynamic ES module fetches.

use std::collections::HashMap;

use diting_runtime::modules::RequestedModuleType;
use url::Url as ModuleSpecifier;

use super::CachedModuleEntry;

pub(super) fn is_module_url_blocked(url: &str, patterns: &[String]) -> bool {
    if patterns.is_empty() {
        return false;
    }
    patterns.iter().any(|pat| {
        !pat.is_empty()
            && (pat == "*" || url.contains(pat.as_str()) || crate::ops::glob_match(pat, url))
    })
}

pub(super) fn check_dynamic_module_security(
    headers: &HashMap<String, String>,
    initiator_origin: &str,
    final_url: &ModuleSpecifier,
    module_type: RequestedModuleType,
) -> Result<(), String> {
    if initiator_origin.is_empty() {
        return Ok(());
    }
    crate::security::check_corp_headers(headers, initiator_origin, final_url)?;
    if matches!(final_url.scheme(), "http" | "https") {
        let resp_origin = final_url.origin().ascii_serialization();
        let cross_origin = initiator_origin == "null" || initiator_origin != resp_origin;
        if cross_origin {
            let acao = headers
                .get("access-control-allow-origin")
                .map(String::as_str)
                .unwrap_or("");
            let acac = headers
                .get("access-control-allow-credentials")
                .map(String::as_str)
                .unwrap_or("");
            if !crate::ops::cors_response_allows(
                crate::ops::FetchCredentials::SameOrigin,
                initiator_origin,
                acao,
                acac,
            ) {
                let kind = match module_type {
                    RequestedModuleType::JavaScript => "JavaScript",
                    RequestedModuleType::Json => "JSON",
                    RequestedModuleType::Css => "CSS",
                    RequestedModuleType::Text => "Text",
                };
                return Err(format!(
                    "Blocked cross-origin {kind} module {final_url} by CORS (missing/mismatched Access-Control-Allow-Origin for '{initiator_origin}')"
                ));
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)] // Async module fetch carries HTTP, CORS, CSP, SRI, and timing context
pub(super) async fn fetch_module_code(
    url: &str,
    referrer: &str,
    http_referrer: &str,
    referrer_policy: &str,
    credentials: &str,
    proxy_url: Option<&str>,
    http_client: Option<std::sync::Arc<diting_net::HttpClient>>,
    module_type: RequestedModuleType,
    blocked_urls: &[String],
    csp: &crate::security::CspPolicyList,
    nonce: Option<&str>,
    rt_sink: Option<&std::sync::Arc<std::sync::Mutex<Vec<crate::ops::ResourceTimingRecord>>>>,
    render_blocking: bool,
) -> Result<(CachedModuleEntry, Option<String>), String> {
    let start_epoch_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64() * 1000.0)
        .unwrap_or(0.0);
    let started = std::time::Instant::now();
    let specifier =
        ModuleSpecifier::parse(url).map_err(|e| format!("Invalid module URL {}: {}", url, e))?;
    if let Err(reason) = crate::ops::validate_fetch_url(&specifier) {
        return Err(format!("Failed to fetch module {}: {}", url, reason));
    }
    if is_module_url_blocked(specifier.as_str(), blocked_urls)
        || is_module_url_blocked(url, blocked_urls)
    {
        return Err(format!(
            "Failed to fetch module {}: blocked by URL blocklist",
            url
        ));
    }
    let doc_url = ModuleSpecifier::parse(referrer).ok();
    let csp_kind = match module_type {
        RequestedModuleType::Json | RequestedModuleType::Text => "connect",
        RequestedModuleType::Css => "style",
        RequestedModuleType::JavaScript => "script-dynamic",
    };
    if !csp.is_empty() && !csp.allows_url_kind(csp_kind, doc_url.as_ref(), &specifier, nonce) {
        return Err(format!(
            "Failed to fetch module {}: violates Content Security Policy",
            url
        ));
    }
    let initiator_origin = if referrer.is_empty() {
        String::new()
    } else {
        doc_url
            .as_ref()
            .map(|u| u.origin().ascii_serialization())
            .unwrap_or_else(|| "null".to_string())
    };

    let module_accept = match module_type {
        RequestedModuleType::Json => Some("application/json,*/*;q=0.5"),
        RequestedModuleType::Css => Some("text/css,*/*;q=0.1"),
        RequestedModuleType::Text => Some("text/plain,*/*;q=0.5"),
        RequestedModuleType::JavaScript => None,
    };

    let eff_referer = {
        let base_doc = doc_url.as_ref().unwrap_or(&specifier);
        let computed = crate::ops::fetch_referer(
            referrer_policy,
            if http_referrer.is_empty() {
                "about:client"
            } else {
                http_referrer
            },
            base_doc,
            &specifier,
        );
        (!computed.is_empty()).then_some(computed)
    };

    if let Some(hc) = http_client {
        let mut hdrs: HashMap<String, String> = HashMap::new();
        if let Some(v) = module_accept {
            hdrs.insert("accept".to_string(), v.to_string());
        }
        if let Some(ref r) = eff_referer {
            hdrs.insert("referer".to_string(), r.clone());
        }
        // Per Fetch §4.5, CORS `Origin` and `Sec-Fetch-Site` come from the
        // document's origin (`initiator_origin`), not from `Referer`. Passing
        // `eff_referer` via `hdrs` with `referrer = None` preserves policies
        // like `unsafe-url` without `transport.rs` re-stripping cross-origin.
        let initiator_url = (!initiator_origin.is_empty())
            .then(|| doc_url.as_ref().map(|u| u.as_str()))
            .flatten();
        if initiator_origin == "null" && initiator_url.is_none() {
            hdrs.insert("origin".to_string(), "null".to_string());
        }
        let extra_hdrs = (!hdrs.is_empty()).then_some(hdrs);
        let res_type = if credentials.eq_ignore_ascii_case("include") {
            diting_net::ResourceType::CorsScriptCredentials
        } else {
            diting_net::ResourceType::ModuleScript
        };
        let resp = hc
            .fetch_with_headers_and_initiator(
                &specifier,
                extra_hdrs.as_ref(),
                None,
                res_type,
                None,
                initiator_url,
            )
            .await
            .map_err(|e| format!("Failed to fetch module {}: {}", url, e))?;
        if !(200..300).contains(&resp.status) {
            if let Some(sink) = rt_sink {
                let mut hdr_map = HashMap::with_capacity(resp.headers.len());
                for (k, v) in &resp.headers {
                    hdr_map.insert(k.to_ascii_lowercase(), v.clone());
                }
                let ct = resp.content_type().unwrap_or("");
                push_module_rt(
                    sink,
                    url,
                    resp.status,
                    start_epoch_ms,
                    started.elapsed().as_secs_f64() * 1000.0,
                    &hdr_map,
                    &resp.body,
                    ct,
                    "http/1.1",
                    resp.from_cache,
                    &initiator_origin,
                    resp.url.as_str(),
                    render_blocking,
                );
            }
            return Err(format!("Module {} returned HTTP {}", url, resp.status));
        }
        let mut eff_origin = initiator_origin.clone();
        let mut prev_origin = specifier.origin().ascii_serialization();
        for hop_u in &resp.redirected_from {
            if is_module_url_blocked(hop_u.as_str(), blocked_urls) {
                return Err(format!(
                    "Failed to fetch module {}: redirect blocked by URL blocklist",
                    hop_u
                ));
            }
            if !csp.is_empty() && !csp.allows_url_kind(csp_kind, doc_url.as_ref(), hop_u, nonce) {
                return Err(format!(
                    "Failed to fetch module {}: redirect violates Content Security Policy",
                    hop_u
                ));
            }
            let hop_orig = hop_u.origin().ascii_serialization();
            if !eff_origin.is_empty() && hop_orig != prev_origin && eff_origin != prev_origin {
                eff_origin = "null".to_string();
            }
            prev_origin = hop_orig;
        }
        let mut hop_eff_origin = initiator_origin.clone();
        let mut hop_prev_origin = specifier.origin().ascii_serialization();
        for hop in &resp.redirect_hops {
            if is_module_url_blocked(&hop.url, blocked_urls) {
                return Err(format!(
                    "Failed to fetch module {}: redirect blocked by URL blocklist",
                    hop.url
                ));
            }
            if let Ok(hu) = ModuleSpecifier::parse(&hop.url) {
                if !csp.is_empty() && !csp.allows_url_kind(csp_kind, doc_url.as_ref(), &hu, nonce) {
                    return Err(format!(
                        "Failed to fetch module {}: redirect violates Content Security Policy",
                        hop.url
                    ));
                }
                let hu_orig = hu.origin().ascii_serialization();
                // Fetch §4.4 / HTML §8.1.5.2: `hop.headers` are the 3xx response
                // headers returned by `hop_prev_origin` (which redirected to
                // `hop.url`). Whenever that responding hop was cross-origin to
                // `hop_eff_origin`, its 3xx response must pass CORS ACAO validation.
                if !hop_eff_origin.is_empty() && hop_prev_origin != hop_eff_origin {
                    let acao = hop
                        .headers
                        .iter()
                        .find(|(k, _)| k.eq_ignore_ascii_case("access-control-allow-origin"))
                        .map(|(_, v)| v.trim())
                        .unwrap_or("");
                    if acao != "*" && acao != hop_eff_origin {
                        return Err(format!(
                            "Failed to fetch module {}: redirect hop from {} to {} blocked by CORS policy",
                            url, hop_prev_origin, hop.url
                        ));
                    }
                }
                if !hop_eff_origin.is_empty()
                    && hu_orig != hop_prev_origin
                    && hop_eff_origin != hop_prev_origin
                {
                    hop_eff_origin = "null".to_string();
                }
                hop_prev_origin = hu_orig;
            }
        }
        if is_module_url_blocked(resp.url.as_str(), blocked_urls) {
            return Err(format!(
                "Failed to fetch module {}: redirect blocked by URL blocklist",
                resp.url
            ));
        }
        if !csp.is_empty() && !csp.allows_url_kind(csp_kind, doc_url.as_ref(), &resp.url, nonce) {
            return Err(format!(
                "Failed to fetch module {}: redirect violates Content Security Policy",
                resp.url
            ));
        }
        let final_orig = resp.url.origin().ascii_serialization();
        if !eff_origin.is_empty() && final_orig != prev_origin && eff_origin != prev_origin {
            eff_origin = "null".to_string();
        }
        let mut hdr_map = HashMap::with_capacity(resp.headers.len());
        for (k, v) in &resp.headers {
            let lk = k.to_ascii_lowercase();
            hdr_map
                .entry(lk)
                .and_modify(|existing: &mut String| {
                    existing.push_str(", ");
                    existing.push_str(v);
                })
                .or_insert_with(|| v.clone());
        }
        check_dynamic_module_security(&hdr_map, &eff_origin, &resp.url, module_type)?;
        if resp.body.len() > crate::ops::fetch_body_byte_limit() {
            return Err(format!(
                "Module {} response body exceeded limit of {} bytes",
                url,
                crate::ops::fetch_body_byte_limit()
            ));
        }
        let content_type = resp.content_type().unwrap_or("").to_string();
        if let Some(sink) = rt_sink {
            push_module_rt(
                sink,
                url,
                resp.status,
                start_epoch_ms,
                started.elapsed().as_secs_f64() * 1000.0,
                &hdr_map,
                &resp.body,
                &content_type,
                "http/1.1",
                resp.from_cache,
                &initiator_origin,
                resp.url.as_str(),
                render_blocking,
            );
        }
        let resp_rp = resp
            .header("referrer-policy")
            .and_then(crate::ops::last_valid_referrer_token);
        let code = diting_runtime::modules::decode_utf8_bom_only(&resp.body);
        return Ok((
            CachedModuleEntry {
                code,
                final_url: resp.url.to_string(),
                content_type,
                resp_referrer_policy: resp_rp.clone(),
            },
            resp_rp,
        ));
    }

    tracing::debug!(
        "Loading ES module: {} (proxy: {})",
        url,
        proxy_url.unwrap_or("direct")
    );

    let mut cur_url = specifier;
    let mut effective_origin = initiator_origin.clone();
    let mut hop = 0usize;
    let (mut resp, final_spec) = loop {
        let client = crate::ops::select_vetted_fallback_client(&cur_url, proxy_url).await?;
        let accept_val = module_accept.unwrap_or("application/javascript, text/javascript, */*");
        let mut req = client.get(cur_url.as_str()).header("Accept", accept_val);
        let hop_ref = {
            let base_doc = doc_url.as_ref().unwrap_or(&cur_url);
            crate::ops::fetch_referer(
                referrer_policy,
                if http_referrer.is_empty() {
                    "about:client"
                } else {
                    http_referrer
                },
                base_doc,
                &cur_url,
            )
        };
        if !hop_ref.is_empty() {
            req = req.header("Referer", &hop_ref);
        }
        let cur_origin = cur_url.origin().ascii_serialization();
        if !effective_origin.is_empty()
            && (effective_origin == "null" || effective_origin != cur_origin)
        {
            req = req.header("Origin", &effective_origin);
        }
        let r = req
            .send()
            .await
            .map_err(|e| format!("Failed to fetch module {}: {}", cur_url, e))?;
        let st = r.status().as_u16();
        if diting_net::is_redirect_status(st) {
            if let Some(loc) = r
                .headers()
                .get(diting_net::wire::header::LOCATION)
                .and_then(|v| v.to_str().ok())
            {
                let mut hop_hdrs = HashMap::new();
                for (k, v) in r.headers().iter() {
                    if let Ok(vs) = v.to_str() {
                        let lk = k.as_str().to_ascii_lowercase();
                        hop_hdrs
                            .entry(lk)
                            .and_modify(|existing: &mut String| {
                                existing.push_str(", ");
                                existing.push_str(vs);
                            })
                            .or_insert_with(|| vs.to_string());
                    }
                }
                check_dynamic_module_security(&hop_hdrs, &effective_origin, &cur_url, module_type)?;
                hop += 1;
                if hop > crate::ops::FETCH_REDIRECT_LIMIT {
                    return Err(format!("Module {} exceeded redirect limit", url));
                }
                let next_u = cur_url
                    .join(loc.trim())
                    .map_err(|e| format!("Invalid module redirect Location: {}", e))?;
                if let Err(reason) = crate::ops::validate_fetch_url(&next_u) {
                    return Err(format!("Failed to fetch module {}: {}", next_u, reason));
                }
                if is_module_url_blocked(next_u.as_str(), blocked_urls) {
                    return Err(format!(
                        "Failed to fetch module {}: redirect blocked by URL blocklist",
                        next_u
                    ));
                }
                if !csp.is_empty()
                    && !csp.allows_url_kind(csp_kind, doc_url.as_ref(), &next_u, nonce)
                {
                    return Err(format!(
                        "Failed to fetch module {}: redirect violates Content Security Policy",
                        next_u
                    ));
                }
                let next_origin = next_u.origin().ascii_serialization();
                if !effective_origin.is_empty()
                    && next_origin != cur_origin
                    && effective_origin != cur_origin
                {
                    effective_origin = "null".to_string();
                }
                cur_url = next_u;
                continue;
            }
        }
        break (r, cur_url);
    };

    if !resp.status().is_success() {
        if let Some(sink) = rt_sink {
            let mut hdr_map = HashMap::new();
            for (k, v) in resp.headers().iter() {
                if let Ok(vs) = v.to_str() {
                    hdr_map.insert(k.as_str().to_ascii_lowercase(), vs.to_string());
                }
            }
            let ct = hdr_map
                .get("content-type")
                .map(String::as_str)
                .unwrap_or("");
            push_module_rt(
                sink,
                url,
                resp.status().as_u16(),
                start_epoch_ms,
                started.elapsed().as_secs_f64() * 1000.0,
                &hdr_map,
                &[],
                ct,
                "http/1.1",
                false,
                &initiator_origin,
                final_spec.as_str(),
                render_blocking,
            );
        }
        return Err(format!("Module {} returned HTTP {}", url, resp.status()));
    }
    if let Err(layers) = diting_net::validate_content_encoding_layers(resp.headers()) {
        return Err(format!(
            "Module {} rejected: excessive Content-Encoding layers ({layers})",
            url
        ));
    }

    let mut hdr_map = HashMap::new();
    for (k, v) in resp.headers().iter() {
        if let Ok(vs) = v.to_str() {
            let lk = k.as_str().to_ascii_lowercase();
            hdr_map
                .entry(lk)
                .and_modify(|existing: &mut String| {
                    existing.push_str(", ");
                    existing.push_str(vs);
                })
                .or_insert_with(|| vs.to_string());
        }
    }
    check_dynamic_module_security(&hdr_map, &effective_origin, &final_spec, module_type)?;

    let final_url = final_spec.to_string();
    let content_type = resp
        .headers()
        .get(diting_net::wire::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();

    let body_limit = crate::ops::fetch_body_byte_limit();
    if let Some(len) = resp
        .headers()
        .get(diting_net::wire::header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<usize>().ok())
    {
        if len > body_limit {
            return Err(format!(
                "Module {} response body too large: content-length {} exceeds limit {} bytes",
                url, len, body_limit
            ));
        }
    }
    let mut code_bytes: Vec<u8> = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| format!("Failed to read module body {}: {}", url, e))?
    {
        code_bytes.extend_from_slice(&chunk);
        if code_bytes.len() > body_limit {
            return Err(format!(
                "Module {} response body exceeded limit of {} bytes",
                url, body_limit
            ));
        }
    }
    if let Some(sink) = rt_sink {
        push_module_rt(
            sink,
            url,
            resp.status().as_u16(),
            start_epoch_ms,
            started.elapsed().as_secs_f64() * 1000.0,
            &hdr_map,
            &code_bytes,
            &content_type,
            "http/1.1",
            false,
            &initiator_origin,
            &final_url,
            render_blocking,
        );
    }
    let resp_rp = hdr_map
        .get("referrer-policy")
        .and_then(|v| crate::ops::last_valid_referrer_token(v));
    let code = diting_runtime::modules::decode_utf8_bom_only(&code_bytes);
    Ok((
        CachedModuleEntry {
            code,
            final_url,
            content_type,
            resp_referrer_policy: resp_rp.clone(),
        },
        resp_rp,
    ))
}

#[allow(clippy::too_many_arguments)] // ResourceTiming record helper taking raw HTTP timing/header fields
fn push_module_rt(
    sink: &std::sync::Arc<std::sync::Mutex<Vec<crate::ops::ResourceTimingRecord>>>,
    url: &str,
    status: u16,
    start_epoch_ms: f64,
    duration_ms: f64,
    hdr_map: &HashMap<String, String>,
    body: &[u8],
    content_type: &str,
    next_hop_protocol: &str,
    from_cache: bool,
    initiator_origin: &str,
    final_url: &str,
    render_blocking: bool,
) {
    let ce = hdr_map.get("content-encoding").cloned().unwrap_or_default();
    let encoded_size = if !ce.is_empty() {
        hdr_map
            .get("content-length")
            .and_then(|v| v.trim().parse::<usize>().ok())
            .unwrap_or(body.len())
    } else {
        body.len()
    };
    let same_origin = url::Url::parse(url)
        .ok()
        .is_some_and(|u| u.origin().ascii_serialization() == initiator_origin)
        && url::Url::parse(final_url)
            .ok()
            .is_some_and(|u| u.origin().ascii_serialization() == initiator_origin);
    let tao = crate::ops::tao_header_allows(
        hdr_map.get("timing-allow-origin").map(String::as_str),
        initiator_origin,
    );
    let st_hdr = hdr_map.get("server-timing").cloned().unwrap_or_default();
    let rec = crate::ops::ResourceTimingRecord {
        name: url.to_string(),
        initiator: "script",
        start_epoch_ms,
        duration_ms,
        status,
        body_size: body.len(),
        render_blocking,
        content_type: content_type.to_string(),
        content_encoding: ce,
        next_hop_protocol: if next_hop_protocol.is_empty() {
            "http/1.1".to_string()
        } else {
            next_hop_protocol.to_string()
        },
        from_cache,
        tao_passed: same_origin || tao,
        encoded_body_size: Some(encoded_size),
        redirect_start_ms: 0.0,
        redirect_end_ms: 0.0,
        server_timing: st_hdr,
        is_opaque_no_cors: false,
    };
    if let Ok(mut q) = sink.lock() {
        if q.len() < 2048 {
            q.push(rec);
        }
    }
}

pub(super) struct WorkerFetchParams {
    pub csp_kind: &'static str,
    pub doc_url_str: String,
    pub doc_referrer: String,
    pub csp: crate::security::CspPolicyList,
    pub report_violations:
        std::sync::Arc<dyn Fn(Vec<crate::security::QueuedCspViolation>) + Send + Sync>,
    pub credentials: crate::ops::FetchCredentials,
    pub initiator_origin: String,
    pub referrer_policy: String,
    pub referrer_init: String,
    pub cookie_jar: Option<std::sync::Arc<diting_net::CookieJar>>,
}

/// Dedicated Worker module fetch (both initial static graph and post-boot
/// dynamic `import()`): enforces CSP before the initial request and before
/// every redirect hop (forwarding creator-doc or worker violations), honors
/// `WorkerOptions.credentials`, `Referrer-Policy`, CORS tainting across
/// cross-origin redirects, CORP, and redirect fragment preservation.
#[allow(clippy::too_many_arguments)] // Worker module fetch carries HTTP, CSP, CORS, and redirect context
pub(super) async fn fetch_worker_module_code(
    url: &str,
    proxy_url: Option<&str>,
    http_client: Option<std::sync::Arc<diting_net::HttpClient>>,
    module_type: RequestedModuleType,
    blocked_urls: &[String],
    mut params: WorkerFetchParams,
) -> Result<CachedModuleEntry, String> {
    let mut current_url =
        ModuleSpecifier::parse(url).map_err(|e| format!("Invalid module URL {url}: {e}"))?;
    let doc_url = ModuleSpecifier::parse(&params.doc_url_str).ok();
    let module_accept = match module_type {
        RequestedModuleType::Json => Some("application/json,*/*;q=0.5"),
        RequestedModuleType::Text => Some("text/plain,*/*;q=0.5"),
        RequestedModuleType::Css => {
            return Err(
                "Failed to load module script: CSS modules are not supported in workers".into(),
            )
        }
        RequestedModuleType::JavaScript => None,
    };

    let mut effective_origin = params.initiator_origin.clone();
    let mut cors_tainted = effective_origin == "null"
        || (!effective_origin.is_empty()
            && current_url.origin().ascii_serialization() != effective_origin);
    let mut ever_crossed_site = false;

    for _hop in 0..=crate::ops::FETCH_REDIRECT_LIMIT {
        if !matches!(current_url.scheme(), "http" | "https") {
            return Err(format!(
                "Failed to fetch module {current_url}: unsupported scheme"
            ));
        }
        if let Err(reason) = crate::ops::validate_fetch_url(&current_url) {
            return Err(format!("Failed to fetch module {current_url}: {reason}"));
        }
        if is_module_url_blocked(current_url.as_str(), blocked_urls) {
            return Err(format!(
                "Failed to fetch module {current_url}: blocked by URL blocklist"
            ));
        }

        let client = match &http_client {
            Some(hc) => hc
                .request_client_vetted(current_url.as_str())
                .await
                .map_err(|e| format!("Failed to fetch module {current_url}: {e}"))?,
            None => crate::ops::select_vetted_fallback_client(&current_url, proxy_url).await?,
        };
        let mut req = client.get(current_url.as_str());
        if let Some(acc) = module_accept {
            req = req.header("Accept", acc);
        }
        req = req.header("Sec-Fetch-Mode", "cors");
        let cur_origin = current_url.origin().ascii_serialization();
        let is_cross = effective_origin == "null"
            || (!effective_origin.is_empty() && cur_origin != effective_origin);
        if is_cross {
            cors_tainted = true;
        }
        if !effective_origin.is_empty() {
            req = req.header("Origin", effective_origin.as_str());
        }
        if let Some(du) = doc_url.as_ref() {
            let r = crate::ops::fetch_referer(
                &params.referrer_policy,
                &params.referrer_init,
                du,
                &current_url,
            );
            if !r.is_empty() {
                req = req.header("Referer", r);
            }
        }
        let send_creds = match params.credentials {
            crate::ops::FetchCredentials::Omit => false,
            crate::ops::FetchCredentials::Include => true,
            crate::ops::FetchCredentials::SameOrigin => {
                effective_origin != "null" && cur_origin == effective_origin
            }
        };
        let hop_cross_site = match doc_url.as_ref() {
            Some(du) => !diting_net::site::is_same_site(du, &current_url),
            None => effective_origin == "null" || cur_origin != effective_origin,
        };
        if hop_cross_site {
            ever_crossed_site = true;
        }
        if send_creds {
            if let Some(ref jar) = params.cookie_jar {
                let send_ctx = diting_net::cookies::SendContext::subresource(ever_crossed_site);
                let cookie_hdr = jar.get_cookie_header_for(&current_url, &send_ctx);
                if let Some(cv) = diting_net::cookies::cookie_header_value(&cookie_hdr) {
                    req = req.header("Cookie", cv);
                }
            }
        }

        let mut resp = req
            .send()
            .await
            .map_err(|e| format!("Failed to fetch module {current_url}: {e}"))?;
        let status = resp.status().as_u16();
        let resp_headers =
            diting_net::collect_response_headers_with_ext(resp.headers(), resp.extensions());
        let acao =
            crate::ops::combined_cors_header_value(resp.headers(), "access-control-allow-origin");
        let acac = crate::ops::combined_cors_header_value(
            resp.headers(),
            "access-control-allow-credentials",
        );

        if diting_net::is_redirect_status(status) {
            if let Some(loc) = resp_headers.get("location").filter(|s| !s.is_empty()) {
                if cors_tainted
                    && !crate::ops::cors_response_allows(
                        params.credentials,
                        &effective_origin,
                        &acao,
                        &acac,
                    )
                {
                    return Err(format!("CORS error on module redirect {current_url}"));
                }
                let next_url = current_url
                    .join(loc.trim())
                    .map_err(|e| format!("Invalid module redirect Location: {e}"))?;
                if !next_url.username().is_empty() || next_url.password().is_some() {
                    return Err(format!("CORS redirect contains credentials: {next_url}"));
                }
                if !params.csp.is_empty() {
                    let ctx = crate::security::ViolationCtx::simple(
                        doc_url.as_ref(),
                        &params.doc_url_str,
                        &params.doc_referrer,
                    );
                    let allowed = params.csp.check_url_and_record(
                        ctx,
                        params.csp_kind,
                        &next_url,
                        None,
                        true,
                    );
                    let vs = params.csp.take_violations();
                    if !vs.is_empty() {
                        (params.report_violations)(vs);
                    }
                    if !allowed {
                        return Err(format!(
                            "Refused to load module '{next_url}' because it violates Content Security Policy."
                        ));
                    }
                }
                let next_origin = next_url.origin().ascii_serialization();
                if next_origin != cur_origin {
                    if cors_tainted && next_origin != effective_origin {
                        effective_origin = "null".to_string();
                    }
                    cors_tainted = true;
                }
                current_url = next_url;
                continue;
            }
        }

        if cors_tainted
            && !crate::ops::cors_response_allows(
                params.credentials,
                &effective_origin,
                &acao,
                &acac,
            )
        {
            return Err(format!("Blocked cross-origin module {current_url} by CORS"));
        }
        if !resp.status().is_success() {
            return Err(format!("Module {url} returned HTTP {status}"));
        }
        crate::security::check_corp_headers(&resp_headers, &effective_origin, &current_url)?;
        if let Err(layers) = diting_net::validate_content_encoding_layers(resp.headers()) {
            return Err(format!(
                "Module {url} rejected: excessive Content-Encoding layers ({layers})"
            ));
        }

        let body_limit = crate::ops::fetch_body_byte_limit();
        if let Some(len) = resp_headers
            .get("content-length")
            .and_then(|v| v.trim().parse::<usize>().ok())
        {
            if len > body_limit {
                return Err(format!(
                    "Module {url} response body too large: {len} exceeds {body_limit}"
                ));
            }
        }
        let mut code_bytes: Vec<u8> = Vec::new();
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|e| format!("Failed to read module body {url}: {e}"))?
        {
            code_bytes.extend_from_slice(&chunk);
            if code_bytes.len() > body_limit {
                return Err(format!(
                    "Module {url} response body exceeded limit of {body_limit} bytes"
                ));
            }
        }
        let content_type = resp_headers
            .get("content-type")
            .cloned()
            .unwrap_or_default();
        let final_url = diting_runtime::modules::apply_redirect_fragment(url, current_url.as_str());
        let code = diting_runtime::modules::decode_utf8_bom_only(&code_bytes);
        return Ok(CachedModuleEntry {
            code,
            final_url,
            content_type,
            resp_referrer_policy: None,
        });
    }
    Err(format!("Module {url} exceeded redirect limit"))
}
