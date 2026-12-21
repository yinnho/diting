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

#[allow(clippy::too_many_arguments)]
pub(super) async fn fetch_module_code(
    url: &str,
    referrer: &str,
    http_referrer: &str,
    proxy_url: Option<&str>,
    http_client: Option<std::sync::Arc<diting_net::HttpClient>>,
    module_type: RequestedModuleType,
    blocked_urls: &[String],
    csp: &crate::security::CspPolicyList,
    nonce: Option<&str>,
) -> Result<CachedModuleEntry, String> {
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
    if !csp.is_empty() && !csp.allows_dynamic_script(doc_url.as_ref(), &specifier, nonce) {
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

    if let Some(hc) = http_client {
        let extra_hdrs = module_accept.map(|v| {
            let mut m = HashMap::new();
            m.insert("accept".to_string(), v.to_string());
            m
        });
        let resp = hc
            .fetch_with_headers(
                &specifier,
                extra_hdrs.as_ref(),
                None,
                diting_net::ResourceType::ModuleScript,
                Some(http_referrer),
            )
            .await
            .map_err(|e| format!("Failed to fetch module {}: {}", url, e))?;
        if !(200..300).contains(&resp.status) {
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
            if !csp.is_empty() && !csp.allows_dynamic_script(doc_url.as_ref(), hop_u, nonce) {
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
        for hop in &resp.redirect_hops {
            if is_module_url_blocked(&hop.url, blocked_urls) {
                return Err(format!(
                    "Failed to fetch module {}: redirect blocked by URL blocklist",
                    hop.url
                ));
            }
            if let Ok(hu) = ModuleSpecifier::parse(&hop.url) {
                if !csp.is_empty() && !csp.allows_dynamic_script(doc_url.as_ref(), &hu, nonce) {
                    return Err(format!(
                        "Failed to fetch module {}: redirect violates Content Security Policy",
                        hop.url
                    ));
                }
            }
        }
        if is_module_url_blocked(resp.url.as_str(), blocked_urls) {
            return Err(format!(
                "Failed to fetch module {}: redirect blocked by URL blocklist",
                resp.url
            ));
        }
        if !csp.is_empty() && !csp.allows_dynamic_script(doc_url.as_ref(), &resp.url, nonce) {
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
        let code = diting_runtime::modules::decode_utf8_bom_only(&resp.body);
        return Ok(CachedModuleEntry {
            code,
            final_url: resp.url.to_string(),
            content_type,
        });
    }

    tracing::debug!(
        "Loading ES module: {} (proxy: {})",
        url,
        proxy_url.unwrap_or("direct")
    );

    let mut cur_url = specifier;
    let mut effective_origin = initiator_origin;
    let mut hop = 0usize;
    let (mut resp, final_spec) = loop {
        let client = crate::ops::select_vetted_fallback_client(&cur_url, proxy_url).await?;
        let accept_val = module_accept.unwrap_or("application/javascript, text/javascript, */*");
        let mut req = client.get(cur_url.as_str()).header("Accept", accept_val);
        if !http_referrer.is_empty() {
            req = req.header("Referer", http_referrer);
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
        if matches!(st, 301 | 302 | 303 | 307 | 308) {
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
                if !csp.is_empty() && !csp.allows_dynamic_script(doc_url.as_ref(), &next_u, nonce) {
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
    let code = diting_runtime::modules::decode_utf8_bom_only(&code_bytes);
    Ok(CachedModuleEntry {
        code,
        final_url,
        content_type,
    })
}
