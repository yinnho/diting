use async_trait::async_trait;

use base64::Engine;

use super::{RawSearchResult, SearchEngine, SearchEngineError, SearchParams};

/// Bing search engine.
pub struct BingEngine {
    client: diting::diting_net::wire::Client,
}

impl BingEngine {
    pub fn new() -> Self {
        BingEngine {
            client: super::build_plain_client(10),
        }
    }
}

#[async_trait]
impl SearchEngine for BingEngine {
    fn name(&self) -> &str {
        "bing"
    }

    fn categories(&self) -> &[&str] {
        &["general"]
    }

    async fn search(
        &self,
        query: &str,
        params: SearchParams,
    ) -> Result<Vec<RawSearchResult>, SearchEngineError> {
        let offset = params.pageno.saturating_sub(1).saturating_mul(10);
        let qft = match params.time_range {
            Some(crate::search::SearchTimeRange::Day) => "&qft=interval%3d%221%22",
            Some(crate::search::SearchTimeRange::Week) => "&qft=interval%3d%227%22",
            Some(crate::search::SearchTimeRange::Month) => "&qft=interval%3d%2230%22",
            Some(crate::search::SearchTimeRange::Year) => "&qft=interval%3d%22365%22",
            None => "",
        };
        let is_zh = params.language.to_ascii_lowercase().starts_with("zh");
        let html = if is_zh && crate::config::proxy_from_env().is_none() {
            let url = format!(
                "https://cn.bing.com/search?q={}&count=10&offset={}&setlang={}{}",
                super::encode_query_component(query),
                offset,
                super::encode_query_component(&params.language),
                qft,
            );
            super::plain_fetch(&self.client, &url).await?
        } else {
            let cc = if is_zh { "" } else { "&cc=US" };
            let url = format!(
                "https://www.bing.com/search?q={}&count=10&offset={}&setlang={}{}{}",
                super::encode_query_component(query),
                offset,
                super::encode_query_component(&params.language),
                cc,
                qft,
            );
            const BING_HEADERS: &[(&str, &str)] = &[
                ("User-Agent", diting::chrome_target::UA_DEFAULT),
                (
                    "Accept",
                    "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
                ),
            ];
            fn is_bing_serp(body: &str) -> bool {
                body.contains("b_algo") && !body.to_ascii_lowercase().contains("object moved")
            }
            super::get_direct_first_if(
                &url,
                BING_HEADERS,
                super::proxied_plain_client,
                is_bing_serp,
            )
            .await?
        };
        let results = parse_bing_html(&html)?;
        if super::query_plan::looks_like_first_word_decoy(query, &results) {
            return Err(SearchEngineError::Transient(
                "bing soft-blocked (first-word-only decoy SERP)".into(),
            ));
        }
        Ok(results)
    }
}

/// Parse Bing's HTML search results.
fn parse_bing_html(html: &str) -> Result<Vec<RawSearchResult>, SearchEngineError> {
    let document = crate::dom_query::parse_html(html);
    let items = document
        .query_selector_all("ol#b_results li.b_algo")
        .map_err(|e| SearchEngineError::Transient(format!("selector parse: {e}")))?;

    let total = items.len().max(1) as f64;
    let mut results = Vec::new();

    for (i, item) in items.into_iter().enumerate() {
        let Some(link_el) = document
            .query_selector_from(item, "h2 a")
            .map_err(|e| SearchEngineError::Transient(format!("selector parse: {e}")))?
        else {
            continue;
        };

        let title = document.text_content(link_el);
        let raw_url = crate::dom_query::attr(&document, link_el, "href").unwrap_or_default();

        if title.is_empty() || raw_url.is_empty() {
            continue;
        }

        // Unwrap Bing redirect URLs.
        let url = unwrap_bing_url(&raw_url);

        // Extract snippet from the first <p> under the result item.
        let snippet = document
            .query_selector_from(item, "p")
            .ok()
            .flatten()
            .map(|p| document.text_content(p))
            .unwrap_or_default()
            .trim()
            .to_string();

        results.push(RawSearchResult {
            title,
            url,
            snippet,
            engine: "bing".to_string(),
            score: total - i as f64,
            cookies: vec![],
            js_extract_result: None,
            image: None,
        });
    }

    Ok(results)
}

/// Decode Bing's redirect URL format.
/// Bing sometimes wraps URLs as: https://www.bing.com/ck/a?u=a1<base64url>&...
/// The `u` parameter, when starting with "a1", contains a base64url-encoded
/// real URL.
fn unwrap_bing_url(raw: &str) -> String {
    if !(raw.starts_with("https://www.bing.com/ck/a?")
        || raw.starts_with("https://cn.bing.com/ck/a?"))
    {
        return raw.to_string();
    }

    // Parse the query string to extract the `u` parameter.
    let url = match url::Url::parse(raw) {
        Ok(u) => u,
        Err(_) => return raw.to_string(),
    };

    let u_param = url
        .query_pairs()
        .find(|(k, _)| k == "u")
        .map(|(_, v)| v.to_string());

    let Some(u_val) = u_param else {
        return raw.to_string();
    };

    if !u_val.starts_with("a1") {
        return raw.to_string();
    }

    // Base64url decode the part after "a1". Bing emits UNPADDED base64url —
    // SearXNG's bing.py re-pads before decoding (`encoded += "=" *
    // (-len(encoded) % 4)`) — and the padded URL_SAFE engine rejects every
    // such input (#180), so strip any trailing '=' and decode NO_PAD, which
    // tolerates both padded and unpadded forms.
    let b64 = u_val[2..].trim_end_matches('=');

    match base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(b64) {
        Ok(bytes) => match String::from_utf8(bytes) {
            Ok(decoded) => {
                // The decoded string may contain a URL directly or may have
                // additional formatting. Try to extract a clean URL.
                if decoded.starts_with("http") {
                    decoded
                } else {
                    raw.to_string()
                }
            }
            Err(_) => raw.to_string(),
        },
        Err(_) => raw.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::unwrap_bing_url;
    use base64::Engine;

    #[test]
    fn plain_urls_pass_through() {
        assert_eq!(
            unwrap_bing_url("https://example.com/page"),
            "https://example.com/page"
        );
    }

    // #180: Bing's u=a1 payloads are unpadded base64url — the padded
    // URL_SAFE engine rejected them all, so every wrapped result stayed
    // wrapped. Pinned with both the unpadded shape (what Bing sends) and a
    // padded one (tolerated, not required).
    #[test]
    fn unwraps_unpadded_base64url_redirect() {
        let target = "https://example.com/rust-roadmap";
        let encoded = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(target);
        assert!(
            !encoded.contains('='),
            "fixture must be the unpadded shape bing emits"
        );
        let wrapped = format!("https://www.bing.com/ck/a?!&u=a1{encoded}&nto=1");
        assert_eq!(unwrap_bing_url(&wrapped), target);
        let wrapped_cn = format!("https://cn.bing.com/ck/a?!&u=a1{encoded}&nto=1");
        assert_eq!(unwrap_bing_url(&wrapped_cn), target);
    }

    #[test]
    fn unwraps_padded_base64url_redirect() {
        let target = "https://example.com/a";
        let encoded = base64::engine::general_purpose::URL_SAFE.encode(target);
        let wrapped = format!("https://www.bing.com/ck/a?!&u=a1{encoded}&nto=1");
        assert_eq!(unwrap_bing_url(&wrapped), target);
    }

    #[test]
    fn non_a1_or_non_http_payloads_stay_wrapped() {
        // u= without the a1 prefix is not a base64url URL wrapper.
        assert_eq!(
            unwrap_bing_url("https://www.bing.com/ck/a?u=bm90LWEx&nto=1"),
            "https://www.bing.com/ck/a?u=bm90LWEx&nto=1"
        );
        // A decoded non-URL payload falls back to the wrapper.
        let encoded = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode("not a url");
        let wrapped = format!("https://www.bing.com/ck/a?!&u=a1{encoded}");
        assert_eq!(unwrap_bing_url(&wrapped), wrapped);
    }
}
