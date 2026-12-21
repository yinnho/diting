//! Response facts for `/fetch`: the media manifest (#232), the `layout:true`
//! geometry, and the `resources:true` body pass (#279).
//!
//! Live media probing runs natively in `diting_js` (`Page::probe_media_urls`,
//! Phase F2) with zero JS compilation.

#[cfg(feature = "screenshot")]
use std::collections::HashMap;
#[cfg(feature = "screenshot")]
use std::sync::Arc;
#[cfg(feature = "screenshot")]
use std::time::Duration;

/// Bodies of sub-resources (images, stylesheets) fetched for `/fetch`
/// `resources: true` metadata reporting, keyed by normalized `Url::as_str()`.
#[cfg(feature = "screenshot")]
pub(crate) type PrefetchedResources = HashMap<String, Arc<Vec<u8>>>;

/// Parse a JSON-array string of URLs into the response's `media` list.
/// Retained for direct JSON-payload unit testing; live `/fetch` uses native
/// `Page::probe_media_urls` + `crate::render::finalize_media`.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn media_from_eval(v: serde_json::Value) -> Vec<String> {
    let raw = match v.as_str() {
        Some(s) => s,
        None => return Vec::new(),
    };
    match serde_json::from_str::<Vec<String>>(raw) {
        Ok(urls) => crate::render::finalize_media(urls),
        Err(_) => Vec::new(),
    }
}

/// Parse the `layout:true` geometry probe: the eval returns a JSON string
/// `{"h":<scrollHeight>,"w":<scrollWidth>}`. Any hiccup (null, non-JSON,
/// NaN-ish values) is `None` — the knob reports what layout measured, not
/// an error page's zeros.
pub(crate) fn parse_layout_facts(v: &serde_json::Value) -> Option<crate::LayoutFacts> {
    let raw = v.as_str()?;
    let obj: serde_json::Map<String, serde_json::Value> = serde_json::from_str(raw).ok()?;
    Some(crate::LayoutFacts {
        scroll_height: obj.get("h")?.as_i64()?,
        scroll_width: obj.get("w")?.as_i64()?,
    })
}

/// Cap on pre-fetched sub-resource URLs for `/fetch` `resources: true`.
#[cfg(feature = "screenshot")]
const MAX_RESOURCES: usize = 32;

/// Absolute sub-resource URLs for `resources: true` probing, resolved against
/// `base`, deduped, capped at [`MAX_RESOURCES`] (`<link rel=stylesheet>` first,
/// then one srcset winner + plain `src` per `<img>`).
#[cfg(feature = "screenshot")]
fn collect_resource_urls(html: &str, base: &url::Url, viewport_width: f32) -> Vec<url::Url> {
    use crate::dom_query::{attr, parse_html, tag_name, DomTree, NodeId};

    fn push_resolved(base: &url::Url, raw: &str, out: &mut Vec<url::Url>) {
        let raw = raw.trim();
        if raw.is_empty() || raw.starts_with("data:") || raw.starts_with("blob:") {
            return;
        }
        if out.len() >= MAX_RESOURCES {
            return;
        }
        if let Ok(u) = base.join(raw) {
            let scheme_ok = match u.scheme() {
                "http" | "https" => true,
                "file" => {
                    base.scheme() == "file" && diting::diting_net::client::allow_file_access()
                }
                _ => false,
            };
            if scheme_ok && !out.contains(&u) {
                out.push(u);
            }
        }
    }

    fn selection_winner(doc: &DomTree, el: NodeId, vw: f32) -> Option<String> {
        let parent = doc.with_node(el, |n| n.parent).flatten();
        if let Some(pic) = parent.filter(|&p| tag_name(doc, p).as_deref() == Some("picture")) {
            for sib in doc.children(pic) {
                if sib == el {
                    break;
                }
                if tag_name(doc, sib).as_deref() != Some("source") {
                    continue;
                }
                let media = attr(doc, sib, "media");
                if !diting::diting_layout::media_matches_width(media.as_deref(), vw) {
                    continue;
                }
                if let Some(srcset) = attr(doc, sib, "srcset") {
                    let cands = diting::diting_layout::image::parse_srcset(&srcset);
                    if let Some(c) =
                        diting::diting_layout::image::select_srcset_candidate(&cands, vw)
                    {
                        return Some(c.url.clone());
                    }
                }
            }
        }
        let srcset = attr(doc, el, "srcset")?;
        let cands = diting::diting_layout::image::parse_srcset(&srcset);
        diting::diting_layout::image::select_srcset_candidate(&cands, vw).map(|c| c.url.clone())
    }

    let mut urls: Vec<url::Url> = Vec::new();
    let doc = parse_html(html);
    if let Ok(links) = doc.query_selector_all("link[href]") {
        for el in links {
            let href = doc
                .with_node(el, |n| {
                    let is_css = n
                        .get_attribute("rel")
                        .map(|r| {
                            r.split_ascii_whitespace()
                                .any(|t| t.eq_ignore_ascii_case("stylesheet"))
                        })
                        .unwrap_or(false);
                    is_css
                        .then(|| n.get_attribute("href").map(str::to_string))
                        .flatten()
                })
                .flatten();
            if let Some(href) = href {
                push_resolved(base, &href, &mut urls);
            }
        }
    }
    if let Ok(imgs) = doc.query_selector_all("img") {
        for el in imgs {
            if let Some(winner) = selection_winner(&doc, el, viewport_width) {
                push_resolved(base, &winner, &mut urls);
            }
            if let Some(src) = attr(&doc, el, "src") {
                push_resolved(base, &src, &mut urls);
            }
        }
    }
    urls
}

#[cfg(feature = "screenshot")]
async fn prefetch_render_resources(
    page: &crate::page::Page,
    base_url: &str,
    html: &str,
    viewport_width: f32,
) -> PrefetchedResources {
    const MAX_BODY_BYTES: usize = 2 * 1024 * 1024;
    const PER_REQUEST_TIMEOUT: Duration = Duration::from_secs(3);

    async fn fetch_via(
        page: &crate::page::Page,
        u: &url::Url,
        doc: Option<&str>,
    ) -> Option<diting::diting_net::Response> {
        if page.inner.url_blocked(u.as_str()) {
            tracing::info!("Blocked prefetch by Network.setBlockedURLs: {}", u);
            return None;
        }
        page.inner.http_client.fetch_subresource(u, doc).await.ok()
    }

    let Ok(base) = url::Url::parse(base_url) else {
        return PrefetchedResources::new();
    };
    let urls = collect_resource_urls(html, &base, viewport_width);
    if urls.is_empty() {
        return PrefetchedResources::new();
    }
    let requested = urls.len();
    let doc_referrer = base.as_str().to_string();

    let futs = urls.into_iter().map(|u| {
        let doc_referrer = doc_referrer.clone();
        async move {
            let resp = tokio::time::timeout(
                PER_REQUEST_TIMEOUT,
                fetch_via(page, &u, Some(doc_referrer.as_str())),
            )
            .await
            .ok()
            .flatten()?;
            if resp.status != 200 || resp.body.is_empty() || resp.body.len() > MAX_BODY_BYTES {
                return None;
            }
            Some((u.as_str().to_string(), Arc::new(resp.body)))
        }
    });
    let map: PrefetchedResources = futures::future::join_all(futs)
        .await
        .into_iter()
        .flatten()
        .collect();
    tracing::debug!(
        "fetch resources prefetch: {}/{} sub-resources fetched",
        map.len(),
        requested
    );
    map
}

/// Turn the prefetched bodies into `resources` response rows: size always,
/// pixel dimensions when the bytes decode (magic sniff, PNG/JPEG/WebP/GIF).
/// Bodies stay out of the response — the caller has the URLs in `media`.
pub(super) async fn prefetch_resource_facts(
    #[cfg_attr(not(feature = "screenshot"), allow(unused_variables))] page: &mut crate::page::Page,
) -> Vec<crate::ResourceFact> {
    #[cfg(feature = "screenshot")]
    {
        let t0 = std::time::Instant::now();
        let html = page.content();
        let url = page.url();
        let fetched = prefetch_render_resources(page, &url, &html, 1280.0).await;
        let facts = resource_facts(&fetched);
        tracing::info!(
            "fetch resources forced: {} bodies, {} with dimensions, in {:?}",
            facts.len(),
            facts.iter().filter(|f| f.width.is_some()).count(),
            t0.elapsed()
        );
        facts
    }
    #[cfg(not(feature = "screenshot"))]
    {
        Vec::new()
    }
}

#[cfg(feature = "screenshot")]
pub(crate) fn resource_facts(fetched: &PrefetchedResources) -> Vec<crate::ResourceFact> {
    let mut facts: Vec<crate::ResourceFact> = fetched
        .iter()
        .map(|(url, body)| {
            let decoded = diting::diting_layout::image::decode_bytes(body);
            crate::ResourceFact {
                url: url.clone(),
                bytes: body.len(),
                width: decoded.as_ref().map(|d| d.width),
                height: decoded.as_ref().map(|d| d.height),
            }
        })
        .collect();
    // Stable order across runs — HashMap iteration is not.
    facts.sort_by(|a, b| a.url.cmp(&b.url));
    facts
}

#[cfg(all(test, feature = "screenshot"))]
mod tests {
    use super::*;

    #[test]
    fn collect_resource_urls_admits_file_subresources_for_file_pages() {
        use crate::test_support::file_access_guard;
        let html = concat!(
            r#"<html><head><link rel="stylesheet" href="style.css"></head>"#,
            r#"<body><img src="dot.png" width="16" height="16"></body></html>"#,
        );
        let file_base = url::Url::parse("file:///tmp/agx-shot/page.html").unwrap();
        let http_base = url::Url::parse("https://example.com/page.html").unwrap();

        {
            let _g = file_access_guard(true);
            let urls = collect_resource_urls(html, &file_base, 1280.0);
            assert!(urls.iter().any(|u| u.as_str().ends_with("/style.css")));
            assert!(urls.iter().any(|u| u.as_str().ends_with("/dot.png")));
            let urls = collect_resource_urls(
                r#"<html><link rel="stylesheet" href="file:///etc/passwd"></html>"#,
                &http_base,
                1280.0,
            );
            assert!(urls.is_empty(), "{urls:?}");
        }
        {
            let _g = file_access_guard(false);
            let urls = collect_resource_urls(html, &file_base, 1280.0);
            assert!(urls.is_empty(), "{urls:?}");
        }
    }

    #[test]
    fn srcset_collects_the_selection_winner_not_every_candidate() {
        let html = r#"<img src="/a.jpg" srcset="/a1.jpg 480w, /a2.jpg 1024w, /a3.jpg 2048w">"#;
        let base = url::Url::parse("https://x.test/").unwrap();
        let urls = collect_resource_urls(html, &base, 1280.0);
        let strs: Vec<&str> = urls.iter().map(|u| u.as_str()).collect();
        assert_eq!(strs, vec!["https://x.test/a2.jpg", "https://x.test/a.jpg"]);
    }

    #[test]
    fn picture_media_gate_picks_one_and_video_sources_are_skipped() {
        let html = r#"
            <picture>
              <source media="(min-width: 800px)" srcset="/wide1.jpg 480w, /wide2.jpg 1600w">
              <source srcset="/narrow.jpg 1x">
              <img src="/fallback.jpg">
            </picture>
            <video><source srcset="/v1.jpg 1x, /v2.jpg 2x"></video>
        "#;
        let base = url::Url::parse("https://x.test/").unwrap();
        let urls = collect_resource_urls(html, &base, 1280.0);
        let strs: Vec<&str> = urls.iter().map(|u| u.as_str()).collect();
        assert_eq!(
            strs,
            vec!["https://x.test/wide1.jpg", "https://x.test/fallback.jpg"]
        );
    }

    #[test]
    fn stylesheets_are_collected_before_image_urls() {
        let mut html = String::from(r##"<link rel="stylesheet" href="/style.css">"##);
        for i in 0..40 {
            html.push_str(&format!(r##"<img src="/i{i}.jpg">"##));
        }
        let base = url::Url::parse("https://x.test/").unwrap();
        let urls = collect_resource_urls(&html, &base, 1280.0);
        assert_eq!(urls.len(), MAX_RESOURCES);
        assert_eq!(urls[0].as_str(), "https://x.test/style.css");
    }
}
