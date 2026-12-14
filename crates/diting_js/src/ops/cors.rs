//! CORS pure helpers (god-file ratchet split from mod.rs): origin
//! derivation, the safelisted-request-header rules, and the preflight
//! authorization predicates the fetch walk consults. Byte/token predicates
//! stay private to this module.

use super::FetchCredentials;

pub(crate) fn request_origin(request_url: &str) -> Option<String> {
    url::Url::parse(request_url)
        .ok()
        .map(|url| url.origin().ascii_serialization())
}

/// Combine all occurrences of a response header field with `", "` per Fetch
/// header-list combination rules so duplicate `Access-Control-Allow-Origin` or
/// `Access-Control-Allow-Credentials` lines cannot smuggle past single-header
/// `.get()` lookups.
pub(crate) fn combined_cors_header_value(
    headers: &diting_net::wire::header::HeaderMap,
    name: &'static str,
) -> String {
    let mut vals = Vec::new();
    for val in headers.get_all(name).iter() {
        vals.push(val.to_str().unwrap_or(""));
    }
    vals.join(", ")
}

/// A CORS response (or preflight) must match the credentials mode:
/// credentialed requests require the exact origin plus
/// Access-Control-Allow-Credentials: true.
pub(crate) fn cors_response_allows(
    credentials: FetchCredentials,
    expected_origin: &str,
    allowed_origin: &str,
    allow_credentials: &str,
) -> bool {
    let allowed_origin = allowed_origin.trim_matches([' ', '\t']);
    let allow_credentials = allow_credentials.trim_matches([' ', '\t']);
    if credentials == FetchCredentials::Include {
        allowed_origin == expected_origin && allow_credentials == "true"
    } else {
        allowed_origin == "*" || allowed_origin == expected_origin
    }
}

pub(crate) fn is_cors_safelisted_method(method: &diting_net::wire::Method) -> bool {
    matches!(method.as_str(), "GET" | "HEAD" | "POST")
}

fn is_cors_unsafe_request_header_byte(byte: u8) -> bool {
    (byte < 0x20 && byte != b'\t')
        || matches!(
            byte,
            b'"' | b'('
                | b')'
                | b':'
                | b'<'
                | b'>'
                | b'?'
                | b'@'
                | b'['
                | b'\\'
                | b']'
                | b'{'
                | b'}'
                | 0x7f
        )
}

fn is_http_token_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric()
        || matches!(
            byte,
            b'!' | b'#'
                | b'$'
                | b'%'
                | b'&'
                | b'\''
                | b'*'
                | b'+'
                | b'-'
                | b'.'
                | b'^'
                | b'_'
                | b'`'
                | b'|'
                | b'~'
        )
}

pub(crate) fn is_cors_safelisted_content_type(value: &str) -> bool {
    if value.bytes().any(is_cors_unsafe_request_header_byte) {
        return false;
    }

    // A MIME type must have a valid type/subtype before its parameters. This
    // is deliberately narrower than merely splitting at ';': malformed values
    // must not turn an application/json request into a simple request.
    let essence = value
        .split_once(';')
        .map_or(value, |(essence, _)| essence)
        .trim_matches([' ', '\t']);
    let Some((type_, subtype)) = essence.split_once('/') else {
        return false;
    };
    if type_.is_empty()
        || subtype.is_empty()
        || !type_.bytes().all(is_http_token_byte)
        || !subtype.bytes().all(is_http_token_byte)
    {
        return false;
    }

    essence.eq_ignore_ascii_case("application/x-www-form-urlencoded")
        || essence.eq_ignore_ascii_case("multipart/form-data")
        || essence.eq_ignore_ascii_case("text/plain")
}

fn decimal_is_at_most(left: &str, right: &str) -> bool {
    let left = left.trim_start_matches('0');
    let right = right.trim_start_matches('0');
    left.len() < right.len() || (left.len() == right.len() && left <= right)
}

fn is_cors_safelisted_range(value: &str) -> bool {
    let Some(range) = value.strip_prefix("bytes=") else {
        return false;
    };
    let Some((start, end)) = range.split_once('-') else {
        return false;
    };
    if start.is_empty()
        || !start.bytes().all(|byte| byte.is_ascii_digit())
        || !end.bytes().all(|byte| byte.is_ascii_digit())
    {
        return false;
    }
    end.is_empty() || decimal_is_at_most(start, end)
}

pub(crate) fn is_cors_safelisted_request_header(name: &str, value: &str) -> bool {
    if value.len() > 128 {
        return false;
    }
    if name.eq_ignore_ascii_case("accept") {
        return !value.bytes().any(is_cors_unsafe_request_header_byte);
    }
    if name.eq_ignore_ascii_case("accept-language") || name.eq_ignore_ascii_case("content-language")
    {
        return value.bytes().all(|byte| {
            byte.is_ascii_alphanumeric()
                || matches!(byte, b' ' | b'*' | b',' | b'-' | b'.' | b';' | b'=')
        });
    }
    if name.eq_ignore_ascii_case("content-type") {
        return is_cors_safelisted_content_type(value);
    }
    if name.eq_ignore_ascii_case("range") {
        return is_cors_safelisted_range(value);
    }
    false
}

/// Return the sorted, lowercase header names that must be authorized by a
/// CORS preflight. The aggregate safelist cap is observable only on unusual
/// requests and does not add work to same-origin requests.
pub(crate) fn cors_unsafe_request_header_names(
    headers: &std::collections::HashMap<String, String>,
) -> Vec<String> {
    let mut unsafe_names = Vec::new();
    let mut safelist_value_size = 0usize;

    for (name, value) in headers {
        // `Origin` is a browser-generated CORS header, never an author header
        // to be authorized via `Access-Control-Request-Headers`.
        if name.eq_ignore_ascii_case("origin") {
            continue;
        }
        if is_cors_safelisted_request_header(name, value) {
            safelist_value_size = safelist_value_size.saturating_add(value.len());
        } else {
            unsafe_names.push(name.to_ascii_lowercase());
        }
    }
    if safelist_value_size > 1024 {
        unsafe_names.extend(
            headers
                .iter()
                .filter(|(name, value)| is_cors_safelisted_request_header(name, value))
                .map(|(name, _)| name.to_ascii_lowercase()),
        );
    }
    unsafe_names.sort_unstable();
    unsafe_names.dedup();
    unsafe_names
}

pub(crate) fn parse_cors_header_list<'a>(
    headers: &'a diting_net::wire::header::HeaderMap,
    name: &'static str,
) -> Option<Vec<&'a str>> {
    let mut items = Vec::new();
    for value in headers.get_all(name).iter() {
        let value = value.to_str().ok()?;
        for item in value.split(',') {
            let item = item.trim_matches([' ', '\t']);
            if item.is_empty() || !item.bytes().all(is_http_token_byte) {
                return None;
            }
            items.push(item);
        }
    }
    Some(items)
}

pub(crate) fn preflight_allows_method(
    method: &diting_net::wire::Method,
    allowed: &[&str],
    credentialed: bool,
) -> bool {
    is_cors_safelisted_method(method)
        || allowed
            .iter()
            .any(|allowed| *allowed == method.as_str() || (*allowed == "*" && !credentialed))
}

pub(crate) fn preflight_allows_header(name: &str, allowed: &[&str], credentialed: bool) -> bool {
    allowed
        .iter()
        .any(|allowed| allowed.eq_ignore_ascii_case(name))
        || (!name.eq_ignore_ascii_case("authorization") && !credentialed && allowed.contains(&"*"))
}

/// Convert a buffered `diting_net::Response` (the stealth-first preflight,
/// #116) into the CORS preflight decision tuple: headers as a HeaderMap for
/// the method/header list parsers below, the two CORS answer headers, the
/// status.
pub(crate) fn buffered_preflight_parts(
    fr: &diting_net::Response,
) -> (diting_net::wire::header::HeaderMap, String, String, u16) {
    let mut headers = diting_net::wire::header::HeaderMap::new();
    for (name, value) in &fr.headers {
        if let (Ok(n), Ok(v)) = (
            diting_net::wire::header::HeaderName::try_from(name.as_str()),
            diting_net::wire::header::HeaderValue::try_from(value.as_str()),
        ) {
            headers.append(n, v);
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
pub(crate) async fn cors_preflight(
    deps: &mut super::fetch_walk::FetchWalkDeps,
    client: &diting_net::wire::Client,
    http_client: &Option<std::sync::Arc<diting_net::HttpClient>>,
    url: &str,
    method: &str,
    page_origin: &str,
    credentials: FetchCredentials,
    req_method: &diting_net::wire::Method,
    unsafe_header_names: &[String],
) -> Result<(), deno_error::JsErrorBox> {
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
    let mut preflight_headers: std::collections::HashMap<String, String> =
        std::collections::HashMap::new();
    preflight_headers.insert("Origin".to_string(), page_origin.clone());
    preflight_headers.insert("Access-Control-Request-Method".to_string(), method.clone());
    if !unsafe_header_names.is_empty() {
        preflight_headers.insert(
            "Access-Control-Request-Headers".to_string(),
            unsafe_header_names.join(","),
        );
    }
    let stealth_preflight = match http_client.as_ref() {
        Some(hc) => match url::Url::parse(&url) {
            Ok(u) => {
                let doc_init =
                    (!deps.document_url.is_empty()).then_some(deps.document_url.as_str());
                hc.scripted_stealth_single_hop_with_initiator(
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
        Some(Ok(fr)) => {
            // WHATWG Fetch §4.9: CORS preflight must never succeed across a redirect.
            if !fr.redirected_from.is_empty() || !fr.redirect_hops.is_empty() {
                let error = "CORS preflight failed: redirects are not allowed".to_string();
                deps.failures.push(super::fetch_walk::FetchFailure {
                    url: url.clone(),
                    method: method.clone(),
                    reason: error.clone(),
                    kind: diting_net::NetFailure::Other,
                    final_url: fr.url.to_string(),
                    redirects: fr.redirect_hops.clone(),
                    started: deps.started_unix,
                });
                return Err(deno_error::JsErrorBox::generic(error));
            }
            buffered_preflight_parts(fr)
        }
        Some(Err(se)) => {
            let error = format!("CORS preflight failed: {se}");
            deps.failures.push(super::fetch_walk::FetchFailure {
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
                deps.failures.push(super::fetch_walk::FetchFailure {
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

    let mut reject_preflight = |message: String| -> deno_error::JsErrorBox {
        deps.failures.push(super::fetch_walk::FetchFailure {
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
