//! Tiered rendering strategy: try cheap HTTP-direct first, fall back to the
//! diting browser only when the page needs JS rendering.
//!
//! - Tier 1 (`http_fetch`): pure `HttpClient`, no V8. ~100ms. Works for
//!   static HTML. Returns `None` when the content looks insufficient (SPA shell,
//!   antispider redirect, non-200) so the caller upgrades to Tier 2.
//! - Tier 2 (`do_fetch` in `server/fetch.rs`): full diting browser with V8/JS.
//!   ~1-2s. Handles SPAs, Cloudflare, JS-rendered content.

use std::sync::Arc;

use crate::{FetchResponse, OutputFormat, RenderTier};

use diting::diting_net::{CookieJar, HttpClient};

/// Does the URL point at a known antispider/CAPTCHA redirect target?
/// Shared by the render tier and the search module.
pub fn is_antispider_url(url: &str) -> bool {
    url.contains("/antispider")
        || url.contains("wappass.baidu.com")
        || url.contains("sorry.google.com")
        || url.contains("challenge-platform")
}

/// Heuristic: is this HTML "sufficient" to return without JS rendering?
///
/// Returns `false` (→ upgrade to Tier 2) when:
/// - It carries a `<noscript>` "enable JS" hint, OR
/// - It's a known SPA shell (`<div id="app">` / `<div id="root">`) with almost
///   no visible text, OR
/// - The extracted text is suspiciously tiny (< 200 chars — covers near-empty
///   challenge stubs and redirect placeholders).
///
/// Otherwise `true` — the static HTML already carries the content.
fn is_content_sufficient(html: &str) -> bool {
    let lower = html.to_ascii_lowercase();

    // Measure text after dropping script/style/noscript/head bodies, the same
    // drop the markdown conversion applies. Measuring the raw HTML let a
    // JS-only SPA shell (17KB inline bundle, zero text nodes) pass the bar on
    // its script text, and Tier 1 then served the empty conversion result
    // (gongkaoleida class) instead of deferring to Tier 2.
    let stripped = strip_non_content(html);
    let text_only: String = strip_html_tags(&stripped);
    let text_chars = text_only.chars().count();

    // <noscript> with a JS-required hint → defer ONLY when the static page
    // itself is short (SPA shell). Full SSR articles frequently embed a
    // Disqus/widget `<noscript>Please enable JavaScript...</noscript>` footer
    // alongside thousands of characters of real prose and must NOT be rejected.
    if lower.contains("<noscript") && lower.contains("enable javascript") && text_chars < 400 {
        return false;
    }

    // SPA framework shells: a mount point with near-empty body text. Count
    // Unicode scalar values rather than UTF-8 bytes so a 65-character CJK
    // navbar shell (≈200 bytes) doesn't masquerade as rendered content.
    let has_spa_mount = lower.contains(r#"id="app""#)
        || lower.contains(r#"id='app'"#)
        || lower.contains(r#"id="root""#)
        || lower.contains(r#"id='root'"#)
        || lower.contains(r#"id="__next""#)
        || lower.contains(r#"id="__nuxt""#);
    if has_spa_mount && text_chars < 200 {
        return false;
    }

    // Unhydrated in-DOM client templates (Vue / Angular / Mustache / Handlebars
    // placeholders or cloak directives outside <code>/<pre>/<template>) need V8
    // hydration so Tier 1 never leaks raw `{{item.title}}` template syntax.
    if has_unhydrated_client_template(&stripped) {
        return false;
    }

    // Too little visible text to be a real page (challenge stubs, redirects).
    // Many legit small pages exist, so the bar is low here — we only defer
    // when there's essentially nothing readable.
    if text_chars < 64 {
        return false;
    }

    true
}

/// Detect unhydrated client-side template markup in body HTML (after
/// `strip_non_content` has already removed `<script>`, `<style>`, `<noscript>`,
/// and `<head>`). Ignores `<code>`, `<pre>`, `<textarea>`, and `<template>`
/// subtrees so technical documentation discussing template syntax stays on Tier 1.
fn has_unhydrated_client_template(stripped_html: &str) -> bool {
    let non_code = strip_tags_with_body(
        stripped_html,
        &[b"<code", b"<pre", b"<textarea", b"<template"],
    );
    let lower = non_code.to_ascii_lowercase();
    if has_tag_directive(
        &lower,
        &[
            "v-cloak",
            "ng-cloak",
            "data-ng-cloak",
            "x-cloak",
            "v-for=",
            "ng-repeat=",
            "data-ng-repeat=",
        ],
    ) {
        return true;
    }
    let visible = strip_html_tags(&non_code);
    let mustache_hits = count_mustache_placeholders(&visible);
    if mustache_hits >= 3 {
        return true;
    }
    mustache_hits >= 1
        && has_tag_directive(
            &lower,
            &["v-if=", "v-bind:", "ng-if=", "ng-bind=", "data-bind="],
        )
}

fn has_tag_directive(lower_html: &str, needles: &[&str]) -> bool {
    let mut rest = lower_html;
    while let Some(lt) = rest.find('<') {
        let after = &rest[lt + 1..];
        let Some(gt) = after.find('>') else {
            break;
        };
        let tag_body = &after[..gt];
        if !tag_body.starts_with('/') && !tag_body.starts_with('!') {
            for needle in needles {
                if let Some(pos) = tag_body.find(needle) {
                    let prev_ok = pos == 0
                        || matches!(
                            tag_body.as_bytes()[pos - 1],
                            b' ' | b'\t' | b'\n' | b'\r' | b'"' | b'\''
                        );
                    let end = pos + needle.len();
                    let next_ok = needle.ends_with('=')
                        || needle.ends_with(':')
                        || end >= tag_body.len()
                        || matches!(
                            tag_body.as_bytes()[end],
                            b' ' | b'\t' | b'\n' | b'\r' | b'=' | b'/' | b'>'
                        );
                    if prev_ok && next_ok {
                        return true;
                    }
                }
            }
        }
        rest = &after[gt + 1..];
    }
    false
}

fn count_mustache_placeholders(text: &str) -> usize {
    let mut count = 0usize;
    let mut rest = text;
    while let Some(open) = rest.find("{{") {
        let after_open = &rest[open + 2..];
        if let Some(stripped) = after_open.strip_prefix('{') {
            rest = stripped;
            continue;
        }
        let Some(close) = after_open.find("}}") else {
            break;
        };
        let expr = after_open[..close].trim();
        let valid_start = expr
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphabetic() || matches!(b, b'_' | b'$' | b'!'));
        let valid_body = !expr.is_empty()
            && expr.len() <= 80
            && !expr.contains('{')
            && expr.bytes().all(|b| {
                b.is_ascii_alphanumeric()
                    || matches!(
                        b,
                        b'_' | b'$'
                            | b'.'
                            | b' '
                            | b'?'
                            | b':'
                            | b'!'
                            | b'\''
                            | b'"'
                            | b'['
                            | b']'
                            | b'|'
                    )
            });
        if valid_start && valid_body {
            count += 1;
        }
        rest = &after_open[close + 2..];
    }
    count
}

fn strip_tags_with_body(html: &str, drop_tags: &[&[u8]]) -> String {
    let lower = html.to_ascii_lowercase();
    let mut out = String::with_capacity(html.len());
    let bytes = html.as_bytes();
    let b = lower.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if b[i] == b'<' {
            let matched = drop_tags.iter().any(|tag| {
                b[i..].starts_with(tag)
                    && matches!(
                        b.get(i + tag.len()),
                        Some(b'>' | b'/' | b' ' | b'\t' | b'\n' | b'\r')
                    )
            });
            if matched && let Some(pos) = find_close_tag(&lower, i) {
                i = pos;
                continue;
            }
        }
        let ch = html[i..].chars().next().unwrap_or('\u{FFFD}');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Extract root `<html lang>` / `xml:lang` attribute per HTML5 §3.2.6.2.
fn extract_document_language_dom(doc: &crate::dom_query::DomTree) -> Option<String> {
    let el = doc.query_selector("html").ok()??;
    let lang = doc
        .with_node(el, |n| {
            n.get_attribute("lang")
                .or_else(|| n.get_attribute("xml:lang"))
                .unwrap_or("")
                .trim()
                .to_string()
        })
        .unwrap_or_default();
    Some(lang)
}

/// Extract `<title>` from raw HTML per HTML5 §4.2.2 (preferring `<head><title>`,
/// decoding character references, and avoiding `<svg><title>` collisions).
#[cfg(test)]
fn extract_title(html: &str) -> Option<String> {
    extract_title_dom(&crate::dom_query::parse_html(html))
}

fn extract_title_dom(doc: &crate::dom_query::DomTree) -> Option<String> {
    for pat in ["head > title", "title"] {
        if let Ok(els) = doc.query_selector_all(pat) {
            for el in els {
                let in_svg = doc.ancestors(el).into_iter().any(|a| {
                    doc.with_node(a, |n| {
                        n.as_element()
                            .is_some_and(|e| str::eq_ignore_ascii_case(&e.local, "svg"))
                    })
                    .unwrap_or(false)
                });
                if in_svg {
                    continue;
                }
                let text = doc.text_content(el);
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_string());
                }
            }
        }
    }
    None
}

/// Remove `<style>`, `<script>`, `<noscript>`, and `<head>` blocks from HTML so
/// they don't leak into markdown/text output (html2md doesn't strip them).
pub fn strip_non_content(html: &str) -> String {
    let lower = html.to_ascii_lowercase();
    let mut out = String::with_capacity(html.len());
    let bytes = html.as_bytes();
    let mut i = 0;
    let b = lower.as_bytes();
    // Tags whose entire contents (incl. inner text) we drop.
    const DROP: &[&[u8]] = &[b"<style", b"<script", b"<noscript", b"<head"];
    while i < bytes.len() {
        if b[i] == b'<' {
            // Require a tag-name delimiter after the tag so `<head` never
            // swallows `<header>` or `<heading>`.
            let matched = DROP.iter().any(|tag| {
                lower.as_bytes()[i..].starts_with(tag)
                    && matches!(
                        lower.as_bytes().get(i + tag.len()),
                        Some(b'>' | b'/' | b' ' | b'\t' | b'\n' | b'\r')
                    )
            });
            if matched {
                // Skip to the matching close tag.
                let close = find_close_tag(&lower, i);
                if let Some(pos) = close {
                    i = pos;
                    continue;
                }
            }
        }
        // 按 UTF-8 字符边界 push，而非单字节（否则中文/日文等非 ASCII 被拆成 Latin-1 乱码）
        let ch = html[i..].chars().next().unwrap_or('\u{FFFD}');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Find the position just after the close tag matching the tag starting at `start`.
fn find_close_tag(lower: &str, start: usize) -> Option<usize> {
    // Determine the tag name (letters after '<').
    let bytes = lower.as_bytes();
    let mut name_end = start + 1;
    while name_end < bytes.len() && bytes[name_end].is_ascii_alphabetic() {
        name_end += 1;
    }
    let tag_name = &lower[start + 1..name_end];
    let close = format!("</{}>", tag_name);
    lower[name_end..]
        .find(&close)
        .map(|p| name_end + p + close.len())
}

/// Strip HTML tags → plain text (very rough; for `OutputFormat::Text` on Tier 1).
fn strip_html_tags(html: &str) -> String {
    let mut out = String::with_capacity(html.len() / 2);
    let mut in_tag = false;
    for c in html.chars() {
        match c {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Bytedance WAF JS challenge stub (juejin.cn class)? Detected by signature:
/// the stub must reference the `_wafchallengeid` answer cookie and its
/// `readygo` driver. Size-based deferral misses it because the inline PoW
/// script's text inflates the visible-text heuristic past the bar.
fn is_byte_waf_challenge_html(html: &str) -> bool {
    html.contains("_wafchallengeid") && html.contains("readygo")
}

/// Shared media-list finisher for both fetch tiers (#232): trim, drop empty
/// and `data:` URIs (/download can't fetch those), dedupe preserving
/// document order, cap so a pathological page can't flood the response.
/// Lives in core (not the acquisition face) so both tiers can call it.
pub(crate) fn finalize_media(urls: Vec<String>) -> Vec<String> {
    const MEDIA_CAP: usize = 500;
    let mut seen = std::collections::HashSet::new();
    urls.into_iter()
        .map(|u| u.trim().to_string())
        .filter(|u| !u.is_empty() && !u.starts_with("data:"))
        .filter(|u| seen.insert(u.clone()))
        .take(MEDIA_CAP)
        .collect()
}

fn is_schema_media_type(ty: &serde_json::Value) -> bool {
    match ty {
        serde_json::Value::String(s) => {
            let trimmed = s
                .trim()
                .strip_prefix("https://schema.org/")
                .or_else(|| s.trim().strip_prefix("http://schema.org/"))
                .or_else(|| s.trim().strip_prefix("schema:"))
                .unwrap_or(s.trim());
            matches!(
                trimmed,
                "ImageObject" | "VideoObject" | "AudioObject" | "MediaObject"
            )
        }
        serde_json::Value::Array(items) => items.iter().any(is_schema_media_type),
        _ => false,
    }
}

fn collect_ld_json_media(
    node: &serde_json::Value,
    in_img_prop: bool,
    depth: usize,
    push: &mut impl FnMut(&str),
) {
    if depth > 16 {
        return;
    }
    match node {
        serde_json::Value::Array(items) => {
            for item in items {
                collect_ld_json_media(item, in_img_prop, depth + 1, push);
            }
        }
        serde_json::Value::Object(map) => {
            let push_val = |v: &serde_json::Value, push: &mut dyn FnMut(&str)| match v {
                serde_json::Value::String(s) => push(s),
                serde_json::Value::Array(arr) => {
                    for elem in arr {
                        if let serde_json::Value::String(s) = elem {
                            push(s);
                        }
                    }
                }
                _ => {}
            };
            if map.get("@type").is_some_and(is_schema_media_type) {
                for key in ["contentUrl", "embedUrl", "thumbnailUrl"] {
                    if let Some(v) = map.get(key) {
                        push_val(v, push);
                    }
                }
                if in_img_prop
                    && !map.contains_key("contentUrl")
                    && let Some(v) = map.get("url")
                {
                    push_val(v, push);
                }
            }
            if map.contains_key("@type") || map.contains_key("@context") {
                for key in ["image", "thumbnailUrl"] {
                    if let Some(v) = map.get(key) {
                        push_val(v, push);
                    }
                }
            }
            for (k, v) in map {
                if v.is_object() || v.is_array() {
                    let img_ctx = matches!(k.as_str(), "image" | "thumbnail" | "logo");
                    collect_ld_json_media(v, img_ctx, depth + 1, push);
                }
            }
        }
        _ => {}
    }
}

/// Tier 1 media collection (#232): static scan of the downloaded HTML for
/// the same attribute set the browser-tier probe reads — img src + lazyload
/// attrs + srcset largest candidate, picture sources, OpenGraph/Twitter media
/// meta, preload/image_src links, Schema.org JSON-LD MediaObjects, and
/// video/audio sources + poster — resolved against `<base href>` and `base_url`
/// (HTML5 §4.2.3).
#[cfg(test)]
fn collect_media(html: &str, base_url: Option<&url::Url>) -> Vec<String> {
    collect_media_dom(&crate::dom_query::parse_html(html), base_url)
}

/// Single-pass media collector over a pre-parsed [`DomTree`] (eliminates 6×
/// `query_selector_all` full-tree scans and a duplicate HTML5 parse).
fn collect_media_dom(doc: &crate::dom_query::DomTree, base_url: Option<&url::Url>) -> Vec<String> {
    use crate::dom_query::{NodeId, attr};
    let eff_base = crate::html_md::effective_document_base(doc, base_url);
    let push_resolved = |raw: &str, out: &mut Vec<String>| {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with("data:") || trimmed.starts_with("blob:") {
            return;
        }
        let resolved = crate::html_md::resolve_url_against(trimmed, eff_base.as_ref())
            .unwrap_or_else(|| trimmed.to_string());
        out.push(resolved);
    };
    let take = |el: NodeId, attrs: &[&str], out: &mut Vec<String>| {
        for a in attrs {
            if let Some(v) = attr(doc, el, a) {
                push_resolved(&v, out);
            }
        }
    };
    let take_largest_candidate = |el: NodeId, attrs: &[&str], out: &mut Vec<String>| {
        for a in attrs {
            if let Some(v) = attr(doc, el, a)
                && let Some(best) = diting_html2md::parse_srcset(&v)
                    .into_iter()
                    .filter(|c| !c.url.is_empty() && !c.url.starts_with("data:"))
                    .max_by(|l, r| {
                        let score = |c: &diting_html2md::SrcsetCandidate<'_>| {
                            c.width.map(|w| w as f64).or(c.density).unwrap_or(1.0)
                        };
                        score(l).total_cmp(&score(r))
                    })
            {
                push_resolved(best.url, out);
            }
        }
    };
    let (mut meta_urls, mut link_urls, mut ld_urls, mut av_urls, mut img_urls, mut pic_urls) = (
        Vec::new(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );
    for el in doc.descendants(doc.document()) {
        let Some(tag) = doc
            .with_node(el, |n| n.as_element().map(|e| e.local.clone()))
            .flatten()
        else {
            continue;
        };
        match tag.as_ref() {
            "meta" => {
                let prop = attr(doc, el, "property").unwrap_or_default();
                let name = attr(doc, el, "name").unwrap_or_default();
                if (matches!(
                    prop.as_str(),
                    "og:image"
                        | "og:image:url"
                        | "og:image:secure_url"
                        | "twitter:image"
                        | "og:video"
                        | "og:video:url"
                        | "og:video:secure_url"
                        | "og:audio"
                        | "og:audio:url"
                        | "og:audio:secure_url"
                ) || matches!(
                    name.as_str(),
                    "og:image" | "twitter:image" | "twitter:image:src"
                )) && let Some(c) = attr(doc, el, "content")
                {
                    push_resolved(&c, &mut meta_urls);
                }
            }
            "link" => {
                if let Some(rel) = attr(doc, el, "rel") {
                    if rel
                        .split_ascii_whitespace()
                        .any(|t| t.eq_ignore_ascii_case("image_src"))
                    {
                        take(el, &["href"], &mut link_urls);
                    } else if rel
                        .split_ascii_whitespace()
                        .any(|t| t.eq_ignore_ascii_case("preload"))
                    {
                        let as_attr = attr(doc, el, "as").unwrap_or_default();
                        if as_attr.eq_ignore_ascii_case("image")
                            || as_attr.eq_ignore_ascii_case("video")
                            || as_attr.eq_ignore_ascii_case("audio")
                        {
                            take_largest_candidate(el, &["imagesrcset"], &mut link_urls);
                            take(el, &["href"], &mut link_urls);
                        }
                    }
                }
            }
            "script" => {
                if attr(doc, el, "type").as_deref() == Some("application/ld+json") {
                    let raw_json = doc.text_content(el);
                    if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&raw_json) {
                        collect_ld_json_media(&parsed, false, 0, &mut |u| {
                            push_resolved(u, &mut ld_urls)
                        });
                    }
                }
            }
            "video" | "audio" => take(el, &["src", "data-src", "poster"], &mut av_urls),
            "img" => {
                take(
                    el,
                    &["src", "data-src", "data-original", "data-lazy-src"],
                    &mut img_urls,
                );
                take_largest_candidate(el, &["srcset", "data-srcset"], &mut img_urls);
            }
            "source" => {
                let mut in_av = false;
                let mut in_pic = false;
                for anc in doc.ancestors(el) {
                    if let Some(atag) = doc
                        .with_node(anc, |n| n.as_element().map(|e| e.local.clone()))
                        .flatten()
                    {
                        if matches!(&*atag, "video" | "audio") {
                            in_av = true;
                        }
                        if &*atag == "picture" {
                            in_pic = true;
                        }
                    }
                }
                if in_av {
                    take(el, &["src", "data-src", "poster"], &mut av_urls);
                }
                if in_pic {
                    take_largest_candidate(el, &["srcset", "data-srcset"], &mut pic_urls);
                    take(el, &["src"], &mut pic_urls);
                }
            }
            _ => {}
        }
    }
    meta_urls.extend(link_urls);
    meta_urls.extend(ld_urls);
    meta_urls.extend(av_urls);
    meta_urls.extend(img_urls);
    meta_urls.extend(pic_urls);
    finalize_media(meta_urls)
}

fn iframe_elem_hidden(el: &diting::diting_dom::tree::Node) -> bool {
    if el.get_attribute("hidden").is_some() {
        return true;
    }
    if el
        .get_attribute("aria-hidden")
        .is_some_and(|s| s.trim().eq_ignore_ascii_case("true"))
    {
        return true;
    }
    if ["width", "height"].into_iter().any(|attr| {
        el.get_attribute(attr)
            .map(str::trim)
            .is_some_and(|v| v == "0" || v.eq_ignore_ascii_case("0px"))
    }) {
        return true;
    }
    if let Some(style) = el.get_attribute("style") {
        for decl in style.split(';') {
            let Some((prop, val)) = decl.split_once(':') else {
                continue;
            };
            let prop = prop.trim();
            let val = val
                .trim()
                .trim_end_matches("!important")
                .trim()
                .to_ascii_lowercase();
            if (prop.eq_ignore_ascii_case("display") && val == "none")
                || (prop.eq_ignore_ascii_case("visibility")
                    && matches!(val.as_str(), "hidden" | "collapse"))
            {
                return true;
            }
        }
    }
    false
}

/// True when `html` contains a visible `<iframe>` whose content belongs to this
/// document (same-origin `src` or non-empty `srcdoc`) and cannot be fetched or
/// rendered by plain-HTTP Tier 1. Cross-origin ad/video/tracker iframes and
/// hidden/0x0 iframes remain eligible for Tier 1.
pub(crate) fn has_embedded_same_origin_iframe(html: &str, page_url: &url::Url) -> bool {
    if !html
        .as_bytes()
        .windows(7)
        .any(|w| w.eq_ignore_ascii_case(b"<iframe"))
    {
        return false;
    }
    let doc = crate::dom_query::parse_html(html);
    let Ok(iframes) = doc.query_selector_all("iframe") else {
        return false;
    };
    let base = crate::html_md::effective_document_base(&doc, Some(page_url))
        .unwrap_or_else(|| page_url.clone());
    let page_origin = page_url.origin();
    for el in iframes {
        let hidden = doc.with_node(el, iframe_elem_hidden).unwrap_or(false);
        if hidden {
            continue;
        }
        if doc.ancestors(el).into_iter().any(|anc| {
            doc.with_node(anc, |n| {
                n.as_element().is_some_and(|name| {
                    matches!(name.local.as_ref(), "noscript" | "template") || iframe_elem_hidden(n)
                })
            })
            .unwrap_or(false)
        }) {
            continue;
        }
        let has_srcdoc = doc
            .with_node(el, |n| {
                n.get_attribute("srcdoc")
                    .is_some_and(|s| !s.trim().is_empty())
            })
            .unwrap_or(false);
        if has_srcdoc {
            return true;
        }
        if let Some(raw_src) = crate::dom_query::attr(&doc, el, "src") {
            let raw_src = raw_src.trim();
            if raw_src.is_empty()
                || raw_src.eq_ignore_ascii_case("about:blank")
                || raw_src
                    .get(..11)
                    .is_some_and(|p| p.eq_ignore_ascii_case("javascript:"))
            {
                continue;
            }
            if let Ok(resolved) = base.join(raw_src)
                && matches!(resolved.scheme(), "http" | "https")
                && resolved.origin() == page_origin
            {
                return true;
            }
        }
    }
    false
}

enum Tier1Outcome {
    Served {
        response: FetchResponse,
    },
    Upgrade {
        prefetched: Option<diting::diting_net::Response>,
        force_proxy: bool,
        rewrite_url: Option<String>,
    },
}

/// Compute a `www.` fallback URL for a bare apex domain on `/fetch` (e.g.
/// `https://haodf.com/` -> `Some("https://www.haodf.com/")`,
/// `https://zol.com.cn/news` -> `Some("https://www.zol.com.cn/news")`).
///
/// Uses the PSL-backed `diting_net::registrable_domain` check (`host == eTLD+1`)
/// so apex domains under any multi-label public suffix (`.com.cn`, `.co.uk`,
/// etc.) qualify without duplicating suffix tables, while non-apex subdomains
/// (`api.github.com`), IPs, `localhost`/`.local`/`.invalid`, and hosts already
/// starting with `www.` return `None`.
/// Strictly for `/fetch` (Agent acquisition) — never used by CDP/WPT.
pub(crate) fn www_fallback_url(raw: &str) -> Option<String> {
    let mut parsed = url::Url::parse(raw).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    let host = parsed.host_str()?.to_ascii_lowercase();
    if host.starts_with("www.")
        || host == "localhost"
        || host.ends_with(".localhost")
        || host.ends_with(".local")
        || host.ends_with(".invalid")
        || host.parse::<std::net::IpAddr>().is_ok()
    {
        return None;
    }
    if diting::diting_net::registrable_domain(&host) != host {
        return None;
    }
    parsed.set_host(Some(&format!("www.{host}"))).ok()?;
    Some(parsed.to_string())
}

/// True when an error string indicates a transport / DNS / TLS / pre-commit
/// failure where retrying `www.<apex>` makes sense (never HTTP 4xx/5xx or
/// robots policy refusals).
fn is_transport_or_tls_error(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    lower.contains("connect")
        || lower.contains("dns")
        || lower.contains("resolve")
        || lower.contains("tls")
        || lower.contains("ssl")
        || lower.contains("cert")
        || lower.contains("handshake")
        || lower.contains("timed out")
        || lower.contains("timeout")
        || lower.contains("refused")
        || lower.contains("reset")
        || lower.contains("eof")
        || lower.contains("sendrequest")
        || lower.contains("error sending request")
        || lower.contains("network error")
}

/// Tier 1: fetch via plain HTTP and return if the content is sufficient.
///
/// Returns `None` when the page needs JS rendering (Tier 2). On hard network
/// errors returns `Some(Err)` so the caller can surface it instead of silently
/// falling through to the slower path.
///
/// `proxy_url`: the `DITING_PROXY` value, applied when `use_proxy` is set or
/// the domain is known-blocked (mirrors `build_browser` in `server/browser.rs`).
#[derive(Default, Clone, Copy)]
struct ExtractOpts<'a> {
    reference_links: bool,
    exclude_selectors: &'a [String],
    chunks: bool,
    chunk_max_chars: Option<usize>,
    tables: bool,
    full_document: bool,
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)] // mirrors build_browser in server/browser.rs — a params struct would split the public API
pub async fn http_fetch(
    url: &str,
    use_proxy: bool,
    proxy_url: Option<&str>,
    format: OutputFormat,
    selector: Option<&str>,
    cookies: &[String],
    max_chars: usize,
    sanitize: bool,
) -> Result<Option<FetchResponse>, String> {
    match http_fetch_inner(
        url,
        use_proxy,
        proxy_url,
        format,
        selector,
        cookies,
        max_chars,
        sanitize,
        false,
        true,
        ExtractOpts::default(),
    )
    .await?
    {
        Tier1Outcome::Served { response, .. } => Ok(Some(response)),
        Tier1Outcome::Upgrade { .. } => Ok(None),
    }
}

#[allow(clippy::too_many_arguments)]
async fn http_fetch_inner(
    url: &str,
    use_proxy: bool,
    proxy_url: Option<&str>,
    format: OutputFormat,
    selector: Option<&str>,
    cookies: &[String],
    max_chars: usize,
    sanitize: bool,
    share_jar: bool,
    defer_for_iframes: bool,
    extract: ExtractOpts<'_>,
) -> Result<Tier1Outcome, String> {
    let mut parsed = match url::Url::parse(url) {
        Ok(u) => u,
        Err(e) => return Err(format!("invalid url: {e}")),
    };
    let mut rewrite_url: Option<String> = None;

    // Only pin the whole HttpClient when the caller explicitly requested
    // `use_proxy`. Otherwise leave `proxy_url` unset so `HttpClient::fetch`
    // routes every hop (document + redirects) per-host through the unified
    // `diting_env::routing::decide_route` + hedged racing / failover pipeline
    // (mirroring `server::browser::build_browser_with_jar`).
    let explicit_proxy = if use_proxy { proxy_url } else { None };

    let jar = if share_jar {
        crate::server::shared_cookie_jar()
    } else {
        Arc::new(CookieJar::new())
    };
    // Inject request cookies into the jar (same logic as server::inject_cookies,
    // but on the jar used for Tier 1).
    for c in cookies {
        let (full, anchor) = crate::server::normalize_cookie_entry(c, url);
        if let Ok(anchor_url) = url::Url::parse(&anchor) {
            jar.set_cookie(&full, &anchor_url);
        }
    }

    let mut client = HttpClient::with_full_options(jar.clone(), explicit_proxy, false);
    client.emulate_chrome = true;
    let mut resp = match client.fetch(&parsed).await {
        Ok(r) => r,
        Err(e) => {
            let msg = e.to_string();
            if is_transport_or_tls_error(&msg) {
                if let Some(www) = www_fallback_url(parsed.as_str()) {
                    if let Ok(www_parsed) = url::Url::parse(&www) {
                        tracing::info!(
                            url = %parsed,
                            fallback = %www_parsed,
                            "http_fetch: bare apex transport/TLS error ({msg}); retrying with www."
                        );
                        match client.fetch(&www_parsed).await {
                            Ok(r) => {
                                parsed = www_parsed;
                                rewrite_url = Some(www);
                                r
                            }
                            Err(_) => return Err(msg),
                        }
                    } else {
                        return Err(msg);
                    }
                } else {
                    return Err(msg);
                }
            } else {
                return Err(msg);
            }
        }
    };
    let mut proxy_rescued = resp.via_proxy;

    // CN-IP geo-redirect rescue at Tier 1: if a direct plain-HTTP fetch of a
    // global URL was redirected to `.cn`, `/zh-cn`, or `/zh-hans` while a
    // proxy is configured, pin every foreign host along the redirect chain and
    // immediately re-fetch once via proxy instead of serving or caching the
    // localized CN response.
    if !resp.via_proxy
        && proxy_url.is_some()
        && diting::routing::is_cn_geo_redirect(parsed.as_str(), resp.url.as_str())
    {
        tracing::info!(
            url = %parsed,
            landed = %resp.url,
            "http_fetch: CN geo-redirect detected; retrying through proxy"
        );
        crate::server::route_fallback::note_proxy_hosts(
            std::iter::once(parsed.as_str())
                .chain(resp.redirected_from.iter().map(url::Url::as_str))
                .chain(std::iter::once(resp.url.as_str())),
            true,
        );
        let mut proxy_client = HttpClient::with_full_options(jar.clone(), proxy_url, false);
        proxy_client.emulate_chrome = true;
        resp = proxy_client
            .fetch(&parsed)
            .await
            .map_err(|e| e.to_string())?;
        proxy_rescued = true;
        if resp.status == 200 {
            crate::server::route_fallback::note_proxy_hosts(
                std::iter::once(parsed.as_str())
                    .chain(resp.redirected_from.iter().map(url::Url::as_str))
                    .chain(std::iter::once(resp.url.as_str())),
                false,
            );
        }
    }

    // Direct-leg geo-block / access-denied rescue (mit.edu, netflix.com,
    // yahoo.com class): when a direct fetch gets 403/451 while a proxy is
    // configured, probe once via proxy at plain-HTTP cost before escalating
    // to V8. If the proxy leg returns 200, pin the host and serve at Tier 1.
    if !resp.via_proxy && !use_proxy && proxy_url.is_some() && matches!(resp.status, 403 | 451) {
        tracing::info!(
            url = %parsed,
            status = resp.status,
            "http_fetch: direct leg returned {}; probing once via proxy",
            resp.status
        );
        let mut proxy_client = HttpClient::with_full_options(jar, proxy_url, false);
        proxy_client.emulate_chrome = true;
        if let Ok(Ok(presp)) = tokio::time::timeout(
            std::time::Duration::from_millis(4_500),
            proxy_client.fetch(&parsed),
        )
        .await
            && presp.status == 200
        {
            crate::server::route_fallback::note_proxy_hosts(
                std::iter::once(parsed.as_str())
                    .chain(presp.redirected_from.iter().map(url::Url::as_str))
                    .chain(std::iter::once(presp.url.as_str())),
                false,
            );
            resp = presp;
            proxy_rescued = true;
        }
    }

    // Non-200 → let Tier 2 try (it handles redirects/challenges differently).
    // Hand over HTTP 202 HTML challenge stubs (AWS WAF / EdgeOne) as
    // `prefetched` so Tier 2 doesn't pay a duplicate 3-5s network round-trip
    // before running the challenge JS. Never prefetch 403 responses: Tier 2's
    // browser session frequently receives 200 on a fresh navigation.
    if resp.status != 200 {
        tracing::debug!(
            "http_fetch: status {} for {}, deferring to Tier 2",
            resp.status,
            parsed
        );
        let prefetched = (resp.is_html() && resp.status == 202).then_some(resp);
        return Ok(Tier1Outcome::Upgrade {
            prefetched,
            force_proxy: proxy_rescued,
            rewrite_url,
        });
    }

    // Non-HTML → handle direct PDF/DOCX text extraction straight from the
    // downloaded bytes without spinning up V8 or re-fetching; other non-HTML
    // responses defer to Tier 2.
    if !resp.is_html() {
        if matches!(
            format,
            OutputFormat::Markdown | OutputFormat::Citations | OutputFormat::Text
        ) && (resp.body.starts_with(b"%PDF") || resp.body.starts_with(b"PK\x03\x04"))
        {
            let body_bytes = resp.body.clone();
            let extracted = tokio::task::spawn_blocking(move || {
                crate::server::extract_binary_document_bytes(&body_bytes)
            })
            .await
            .ok()
            .flatten();
            if let Some(raw_text) = extracted {
                let (sanitized, sanitize_report) = if sanitize {
                    let (clean, report) = crate::sanitize::sanitize_text(&raw_text, &[]);
                    let report = if report.is_clean() {
                        None
                    } else {
                        Some(report)
                    };
                    (clean, report)
                } else {
                    (raw_text, None)
                };
                let (content, truncated) = if max_chars > 0 && sanitized.chars().count() > max_chars
                {
                    (sanitized.chars().take(max_chars).collect(), true)
                } else {
                    (sanitized, false)
                };
                tracing::info!(
                    url = %parsed,
                    chars = content.len(),
                    "http_fetch: extracted binary document text directly at Tier 1"
                );
                return Ok(Tier1Outcome::Served {
                    response: FetchResponse {
                        url: resp.url.to_string(),
                        title: None,
                        content,
                        status: Some(resp.status),
                        document_language: None,
                        truncated,
                        captcha_event: None,
                        js_extract_result: None,
                        tier: Some("http"),
                        redirected_from: resp
                            .redirected_from
                            .iter()
                            .map(|u| u.to_string())
                            .collect(),
                        content_hash: None,
                        changed_since_prev: None,
                        sanitize_report,
                        xhr: Vec::new(),
                        media: Vec::new(),
                        layout: None,
                        resources: Vec::new(),
                        references: Vec::new(),
                        chunks: Vec::new(),
                        tables: Vec::new(),
                    },
                });
            }
        }
        tracing::debug!(
            "http_fetch: non-HTML content-type for {}, deferring to Tier 2",
            parsed
        );
        return Ok(Tier1Outcome::Upgrade {
            prefetched: None,
            force_proxy: proxy_rescued,
            rewrite_url,
        });
    }

    // Antispider redirect → defer (Tier 2 has the challenge-bypass logic).
    if is_antispider_url(resp.url.as_str())
        || resp
            .redirected_from
            .iter()
            .any(|u| is_antispider_url(u.as_str()))
    {
        tracing::debug!(
            "http_fetch: antispider redirect for {}, deferring to Tier 2",
            parsed
        );
        return Ok(Tier1Outcome::Upgrade {
            prefetched: None,
            force_proxy: proxy_rescued,
            rewrite_url,
        });
    }

    let html = resp.text();

    // Bytedance WAF JS challenge stub or Akamai sec-if-cpt interstitial →
    // defer (Tier 2 rides out JS challenges and reports captcha_event).
    if is_byte_waf_challenge_html(&html) || crate::captcha::is_akamai_sec_cpt_html(&html) {
        tracing::debug!(
            "http_fetch: WAF challenge stub for {}, deferring to Tier 2",
            parsed
        );
        return Ok(Tier1Outcome::Upgrade {
            prefetched: Some(resp),
            force_proxy: proxy_rescued,
            rewrite_url,
        });
    }

    // Insufficient (SPA shell / too short) → defer to JS rendering without re-GETting.
    if !is_content_sufficient(&html) {
        tracing::debug!(
            "http_fetch: content insufficient (len={}) for {}, deferring to Tier 2",
            html.len(),
            parsed
        );
        return Ok(Tier1Outcome::Upgrade {
            prefetched: Some(resp),
            force_proxy: proxy_rescued,
            rewrite_url,
        });
    }

    // Embedded same-origin / srcdoc iframe → Tier 1 never fetches subframes;
    // hand the prefetched document to Tier 2 without a duplicate main GET.
    if defer_for_iframes && has_embedded_same_origin_iframe(&html, &resp.url) {
        tracing::debug!(
            "http_fetch: same-origin/srcdoc iframe in {}, deferring to Tier 2",
            parsed
        );
        return Ok(Tier1Outcome::Upgrade {
            prefetched: Some(resp),
            force_proxy: proxy_rescued,
            rewrite_url,
        });
    }

    // Parse HTML once and reuse across title, lang, markdown, tables, and media.
    let doc = crate::dom_query::parse_html(&html);
    let title = extract_title_dom(&doc);
    let document_language = extract_document_language_dom(&doc);
    let want_refs = extract.reference_links || format == OutputFormat::Citations;
    let content = match format {
        OutputFormat::Html => {
            if let Some(sel) = selector {
                extract_selector_html(&strip_non_content(&html), sel)
            } else {
                html.clone()
            }
        }
        OutputFormat::Text => strip_html_tags(&strip_non_content(&html)),
        OutputFormat::Markdown | OutputFormat::Citations => {
            if let Some(sel) = selector {
                let eff_base = crate::html_md::effective_document_base(&doc, Some(&resp.url));
                let h = extract_selector_html(&strip_non_content(&html), sel);
                if h.is_empty() {
                    String::new()
                } else {
                    crate::html_md::parse_html_filtered(
                        &h,
                        eff_base.as_ref(),
                        extract.exclude_selectors,
                        false,
                    )
                }
            } else if extract.full_document {
                crate::html_md::parse_dom_filtered(
                    &doc,
                    Some(&resp.url),
                    extract.exclude_selectors,
                    false,
                )
            } else {
                crate::html_md::parse_main_dom_filtered(
                    &doc,
                    Some(&resp.url),
                    extract.exclude_selectors,
                    false,
                )
            }
        }
    };

    // Safety net under the sufficiency bar: if the conversion produced
    // nothing at all, this page had no content outside script/style (or the
    // selector didn't match the static DOM). Tier 2 may still render real
    // content — serving an empty result at tier "http" is the worst outcome.
    if content.trim().is_empty() {
        tracing::debug!(
            "http_fetch: converted content empty for {}, deferring to Tier 2",
            parsed
        );
        return Ok(Tier1Outcome::Upgrade {
            prefetched: Some(resp),
            force_proxy: proxy_rescued,
            rewrite_url,
        });
    }

    let captcha_event = crate::captcha::detect_captcha_event(resp.url.as_ref(), &html);

    // Injection stripper, same contract as the browser tier. Run before
    // reference-link folding and chunking so `cited.body` is already sanitized
    // and every chunk attaches only its own `[n]: url` definitions.
    let (content, sanitize_report) = if format == OutputFormat::Html || !sanitize {
        (content, None)
    } else {
        let (clean, report) = crate::sanitize::sanitize_text(&content, &[]);
        let report = if report.is_clean() {
            None
        } else {
            Some(report)
        };
        (clean, report)
    };

    let (content, references, cited_for_chunks) =
        if want_refs && matches!(format, OutputFormat::Markdown | OutputFormat::Citations) {
            let cited = diting_html2md::fold_reference_links(&content);
            let refs = cited.references.iter().cloned().map(Into::into).collect();
            let md = cited.markdown.clone();
            (md, refs, Some(cited))
        } else {
            (content, Vec::new(), None)
        };

    let chunks = if extract.chunks
        && matches!(
            format,
            OutputFormat::Markdown | OutputFormat::Citations | OutputFormat::Text
        ) {
        let max_c = extract.chunk_max_chars.unwrap_or(0);
        let raw_chunks = match cited_for_chunks.as_ref() {
            Some(cited) => diting_html2md::chunk_cited_markdown(cited, max_c),
            None => diting_html2md::chunk_markdown(&content, max_c),
        };
        raw_chunks.into_iter().map(Into::into).collect()
    } else {
        Vec::new()
    };

    let (content, truncated) = if max_chars > 0 && content.chars().count() > max_chars {
        (content.chars().take(max_chars).collect::<String>(), true)
    } else {
        (content, false)
    };
    let tables = if extract.tables {
        crate::html_md::extract_tables_json_dom(&doc)
    } else {
        Vec::new()
    };

    Ok(Tier1Outcome::Served {
        response: FetchResponse {
            url: resp.url.to_string(),
            title,
            content,
            status: Some(resp.status),
            document_language,
            truncated,
            captcha_event,
            js_extract_result: None,
            tier: Some("http"),
            redirected_from: resp.redirected_from.iter().map(|u| u.to_string()).collect(),
            content_hash: None,
            changed_since_prev: None,
            sanitize_report,
            xhr: Vec::new(),
            media: collect_media_dom(&doc, Some(&resp.url)),
            // Tier 1 has no engine: the cost knobs forced it ineligible, so
            // their response fields never exist on this path.
            layout: None,
            resources: Vec::new(),
            references,
            chunks,
            tables,
        },
    })
}

/// Extract the outer HTML of the first element matching `selector` using
/// `scraper`. Returns the full document if parsing/selecting fails.
fn extract_selector_html(html: &str, selector: &str) -> String {
    const MAX_SELECTOR_HTML_BYTES: usize = 16 * 1024 * 1024;
    crate::dom_query::extract_selector_html_bounded(html, selector, MAX_SELECTOR_HTML_BYTES)
}

/// Decide whether Tier 1 (HTTP) should be attempted at all for this request.
fn tier1_eligible(req: &crate::FetchRequest) -> bool {
    // capture_xhr reads script-initiated requests — they only exist after
    // JS runs, so the HTTP tier (no JS) can never serve it. The cost knobs
    // (#279) are the same deal: `layout` needs the engine's layout pass,
    // `resources` fetches bodies through the page's own client — neither
    // exists on the plain-HTTP tier.
    // Requests requiring JS execution, browser settle waits, layout, or
    // engine-side resource inspection cannot be satisfied on the plain HTTP tier.
    if req.capture_xhr.is_some()
        || req.layout
        || req.resources
        || req.viewport.is_some()
        || req.js_extract.is_some()
        || req.wait_ms.is_some()
        || req.wait_secs.is_some()
        || req.wait_until.is_some()
    {
        return false;
    }
    !matches!(req.render_tier, RenderTier::Browser)
}

/// Dispatch a fetch through the tiered strategy.
///
/// Tier 1 (HTTP direct) runs on the ambient Tokio runtime — it's pure async
/// HTTP with no V8, so it needs no `run_on_local_runtime`. Only if Tier 1
/// declines (returns `None`) do we fall back to Tier 2, which spins up the
/// current-thread runtime for V8.
pub async fn smart_fetch(mut req: crate::FetchRequest) -> Result<FetchResponse, anyhow::Error> {
    // Per-domain page budget — see rate.rs for the stance. Runs before the
    // tiers (and before the caller's response cache, whose hits never count:
    // a repeat the target never sees costs it nothing).
    crate::rate::check_domain(&req.url).map_err(anyhow::Error::msg)?;
    let mut prefetched_doc: Option<diting::diting_net::Response> = None;
    // Tier 1: HTTP direct (only when not forced to the browser).
    if tier1_eligible(&req) {
        let proxy_url = crate::config::proxy_from_env();
        let pure_direct = proxy_url.is_none()
            || (!req.use_proxy
                && matches!(
                    diting::routing::decide_route(&req.url),
                    diting::routing::RouteDecision::Direct
                ));
        let tier1_budget_ms = match req.render_tier {
            RenderTier::Auto => {
                if pure_direct {
                    req.timeout_ms
                        .map(|t| (t / 3).clamp(2_000, 3_800))
                        .unwrap_or(3_800)
                } else {
                    // Hosts that route via proxy or hedged-race pay tunnel RTT;
                    // give Tier 1 up to 8s (enough for single-shot HTTP wins on
                    // slower proxied sites like coursera/linkedin/washingtonpost
                    // and direct-403 -> proxy-200 rescue) while still leaving
                    // Tier 2 >= 7s on a 15s request.
                    req.timeout_ms
                        .map(|t| (t * 2 / 3).clamp(5_000, 8_000))
                        .unwrap_or(8_000)
                }
            }
            RenderTier::Http => req.timeout_ms.unwrap_or(30_000).max(500),
            RenderTier::Browser => 6_000,
        };
        let t0 = std::time::Instant::now();
        let tier1_res = match tokio::time::timeout(
            std::time::Duration::from_millis(tier1_budget_ms),
            http_fetch_inner(
                &req.url,
                req.use_proxy,
                proxy_url.as_deref(),
                req.format.clone(),
                req.selector.as_deref(),
                &req.cookies,
                req.max_chars,
                req.sanitize,
                true,
                req.render_tier != RenderTier::Http,
                ExtractOpts {
                    reference_links: req.reference_links,
                    exclude_selectors: &req.exclude_selectors,
                    chunks: req.chunks,
                    chunk_max_chars: req.chunk_max_chars,
                    tables: req.tables,
                    full_document: req.full_document,
                },
            ),
        )
        .await
        {
            Ok(res) => res,
            Err(_) => Err(format!(
                "Tier 1 HTTP probe timed out after {tier1_budget_ms}ms"
            )),
        };
        let tier1_elapsed_ms = t0.elapsed().as_millis() as u64;

        // Successful Tier 1 fetches already recorded their true winning leg
        // inside `diting_net::hedge::record_hop_outcome` (never overwrite a
        // hedged proxy win with `note_direct(true)` here). Only record a hard
        // direct-leg failure / timeout so Tier 2 starts proxy-first.
        if proxy_url.is_some()
            && pure_direct
            && tier1_res.is_err()
            && let Some(host) = diting::route_table::host_of(&req.url)
        {
            diting::route_table::note_direct(&host, false);
            diting::route_table::note_proxy_pending(&host);
        }

        match tier1_res {
            Ok(Tier1Outcome::Served { response: resp, .. }) => {
                tracing::info!("smart_fetch: Tier 1 (HTTP) succeeded for {}", req.url);
                crate::robots::assert_allowed_walk(&resp.url, &resp.redirected_from)
                    .await
                    .map_err(anyhow::Error::msg)?;
                return Ok(resp);
            }
            Ok(Tier1Outcome::Upgrade {
                prefetched,
                force_proxy,
                rewrite_url,
            }) => {
                prefetched_doc = prefetched;
                if force_proxy {
                    req.use_proxy = true;
                }
                if let Some(www) = rewrite_url {
                    req.url = www;
                }
                tracing::info!(
                    "smart_fetch: Tier 1 deferred {} to Tier 2 (reuse_doc={}, force_proxy={})",
                    req.url,
                    prefetched_doc.is_some(),
                    force_proxy
                );
            }
            Err(e) => {
                if req.render_tier == RenderTier::Http {
                    return Err(anyhow::Error::msg(e));
                }
                tracing::warn!(
                    "smart_fetch: Tier 1 error for {}: {}, trying Tier 2",
                    req.url,
                    e
                );
            }
        }

        if let Some(rem) = req.timeout_ms {
            req.timeout_ms = Some(rem.saturating_sub(tier1_elapsed_ms).max(5_000));
        }
    }

    if req.render_tier == RenderTier::Http {
        return Err(anyhow::anyhow!(
            "render_tier=http: {} is not servable over plain HTTP (SPA shell, challenge page, or non-200). Retry with render_tier=auto for JS rendering.",
            req.url
        ));
    }

    let tier2_t0 = std::time::Instant::now();
    let www_candidate = www_fallback_url(&req.url);
    let req_backup = www_candidate.as_ref().map(|_| req.clone());

    tracing::info!("smart_fetch: Tier 2 (browser) for {}", req.url);
    let tier2_res = crate::server::do_fetch_with_prefetch_async(req, prefetched_doc).await;

    match tier2_res {
        // Same redirect-hop re-check as Tier 1 (#175). The browser tier
        // reports no hops, but `resp.url` is the post-redirect effective URL,
        // which is where the content came from.
        Ok(resp) => {
            crate::robots::assert_allowed_walk(&resp.url, &resp.redirected_from)
                .await
                .map_err(anyhow::Error::msg)?;
            Ok(resp)
        }
        Err(e) => {
            // Explicit `render_tier: "browser"` (or Tier 2 pre-commit failure)
            // on a bare apex domain: retry once with `www.` if budget remains.
            if let (Some(www_url), Some(mut retry_req)) = (www_candidate, req_backup) {
                let err_msg = e.to_string();
                let rem_ms = retry_req
                    .timeout_ms
                    .map(|t| t.saturating_sub(tier2_t0.elapsed().as_millis() as u64));
                if is_transport_or_tls_error(&err_msg) && rem_ms.is_none_or(|m| m >= 2_500) {
                    tracing::info!(
                        url = %retry_req.url,
                        fallback = %www_url,
                        "smart_fetch: Tier 2 bare apex failed ({err_msg}); retrying with www."
                    );
                    retry_req.url = www_url;
                    if let Some(rem) = rem_ms {
                        retry_req.timeout_ms = Some(rem);
                    }
                    let resp = crate::server::do_fetch_with_prefetch_async(retry_req, None).await?;
                    crate::robots::assert_allowed_walk(&resp.url, &resp.redirected_from)
                        .await
                        .map_err(anyhow::Error::msg)?;
                    return Ok(resp);
                }
            }
            Err(e)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collect_media_static_scan() {
        let html = r#"<html><head>
            <meta property="og:image" content="https://cdn.example.com/og.jpg">
            <meta property="og:image" content="https://cdn.example.com/og.jpg">
            </head><body>
            <img src="https://cdn.example.com/a.jpg">
            <img src="placeholder.gif" data-src="https://cdn.example.com/b.jpg">
            <img data-srcset="https://cdn.example.com/c.jpg 2x, https://cdn.example.com/c2.jpg 3x">
            <img src="data:image/gif;base64,AAAA">
            <video poster="https://cdn.example.com/poster.jpg">
              <source src="https://cdn.example.com/v.mp4">
            </video>
            </body></html>"#;
        let base = url::Url::parse("https://site.example.com/dir/page.html").unwrap();
        let m = collect_media(html, Some(&base));
        for want in [
            "https://cdn.example.com/a.jpg",
            "https://site.example.com/dir/placeholder.gif",
            "https://cdn.example.com/b.jpg", // lazyload attr is the lead on Tier 1
            "https://cdn.example.com/c2.jpg", // srcset: largest candidate (3x > 2x)
            "https://cdn.example.com/og.jpg",
            "https://cdn.example.com/poster.jpg",
            "https://cdn.example.com/v.mp4",
        ] {
            assert!(m.contains(&want.to_string()), "missing {want} in {m:?}");
        }
        assert!(!m.contains(&"https://cdn.example.com/c.jpg".to_string()));
        assert!(!m.iter().any(|u| u.starts_with("data:")));
        // og:image appeared twice in the head — must come out once.
        let set: std::collections::HashSet<&String> = m.iter().collect();
        assert_eq!(set.len(), m.len());
    }

    #[test]
    fn collect_media_discovers_ld_json_preload_links_and_picture_sources() {
        let html = r#"<html><head>
            <link rel="preload" as="image" href="/hero.webp" imagesrcset="https://cdn.example.com/c_fill,w_800/hero.webp 800w, https://cdn.example.com/c_fill,w_1600/hero.webp 1600w">
            <link rel="preload" as="script" href="/app.js">
            <script type="application/ld+json">
            {
              "@context": "https://schema.org",
              "@type": "ImageObject",
              "url": "https://site.example.com/photos/42",
              "contentUrl": "https://cdn.example.com/photos/42-original.jpeg",
              "thumbnailUrl": "https://cdn.example.com/photos/42-thumb.jpeg"
            }
            </script>
          </head><body>
            <picture>
              <source type="image/avif" srcset="https://cdn.example.com/pic-small.avif 1x, https://cdn.example.com/pic-hd.avif 2x">
              <img src="https://cdn.example.com/pic-fallback.jpg">
            </picture>
          </body></html>"#;
        let base = url::Url::parse("https://site.example.com/photos/42").unwrap();
        let m = collect_media(html, Some(&base));
        assert!(
            m.contains(&"https://cdn.example.com/c_fill,w_1600/hero.webp".to_string()),
            "{m:?}"
        );
        assert!(
            m.contains(&"https://site.example.com/hero.webp".to_string()),
            "{m:?}"
        );
        assert!(
            m.contains(&"https://cdn.example.com/photos/42-original.jpeg".to_string()),
            "{m:?}"
        );
        assert!(
            m.contains(&"https://cdn.example.com/photos/42-thumb.jpeg".to_string()),
            "{m:?}"
        );
        assert!(
            m.contains(&"https://cdn.example.com/pic-hd.avif".to_string()),
            "{m:?}"
        );
        assert!(
            !m.contains(&"https://site.example.com/app.js".to_string()),
            "non-media preload must not enter media: {m:?}"
        );
        assert!(
            !m.contains(&"https://site.example.com/photos/42".to_string()),
            "ImageObject page url must not pollute media when contentUrl exists: {m:?}"
        );
    }

    // ---- is_content_sufficient ----

    #[test]
    fn content_sufficient_static_html() {
        let html = r#"<html><head><title>Hello World Page Title</title></head>
            <body><h1>Welcome to the site</h1>
            <p>This is a real page with more than enough visible text content to clearly pass the threshold for sufficiency checking.</p></body></html>"#;
        assert!(is_content_sufficient(html));
    }

    #[test]
    fn content_insufficient_spa_shell() {
        // SPA mount point with near-empty body text.
        let html = r#"<html><body><div id="app"></div></body></html>"#;
        assert!(!is_content_sufficient(html));
    }

    #[test]
    fn content_sufficient_spa_with_text() {
        // SPA mount that already has substantial SSR text (> 200 chars) —
        // passes the stricter SPA-shell threshold.
        let html = r#"<html><body><div id="app">This rendered content contains substantially more than two hundred characters of real visible text so it passes the stricter SPA-shell threshold that the content sufficiency heuristic applies whenever a known framework mount point is detected in the page markup.</div></body></html>"#;
        assert!(is_content_sufficient(html));
    }

    #[test]
    fn content_insufficient_noscript_js_hint() {
        let html = r#"<html><head><title>x</title></head>
            <body><noscript>Please enable JavaScript to run this app.</noscript></body></html>"#;
        assert!(!is_content_sufficient(html));
    }

    #[test]
    fn content_insufficient_near_empty() {
        // Very little visible text — looks like a challenge stub.
        let html = "<html><body>ok</body></html>";
        assert!(!is_content_sufficient(html));
    }

    #[test]
    fn round37_same_origin_and_srcdoc_iframes_defer_tier1() {
        let base = url::Url::parse("https://docs.example.test/pages/iframes/").unwrap();
        assert!(has_embedded_same_origin_iframe(
            r#"<html><body><iframe src="frames/list.html"></iframe></body></html>"#,
            &base,
        ));
        assert!(has_embedded_same_origin_iframe(
            r#"<html><body><iframe srcdoc="<p>embedded</p>"></iframe></body></html>"#,
            &base,
        ));
        // Cross-origin embeds (YouTube, GTM, ads) and hidden/0x0 iframes stay on Tier 1.
        assert!(!has_embedded_same_origin_iframe(
            r#"<html><body>
                <iframe src="https://www.youtube.com/embed/abc"></iframe>
                <noscript><iframe src="/pixel.html"></iframe></noscript>
                <iframe src="/zero.html" width="0" height="0"></iframe>
                <iframe src="/hidden.html" style="display: none !important"></iframe>
                <iframe src="about:blank"></iframe>
            </body></html>"#,
            &base,
        ));
    }

    // ---- is_antispider_url ----

    #[test]
    fn antispider_url_detection() {
        assert!(is_antispider_url("https://wappass.baidu.com/captcha"));
        assert!(is_antispider_url("https://example.com/antispider/check"));
        assert!(is_antispider_url("https://sorry.google.com/sorry"));
        assert!(is_antispider_url(
            "https://x.com/cdn-cgi/challenge-platform/h/g/"
        ));
    }

    // ---- tier1_eligible ----

    fn tier_req(url: &str, tier: crate::RenderTier) -> crate::FetchRequest {
        crate::FetchRequest {
            url: url.into(),
            format: crate::OutputFormat::Markdown,
            selector: None,
            wait_secs: None,
            wait_until: None,
            timeout_ms: None,
            use_proxy: false,
            cookies: vec![],
            max_chars: 50_000,
            auto_bypass_challenge: true,
            render_tier: tier,
            tls_fingerprint: None,
            js_extract: None,
            sanitize: true,
            capture_xhr: None,
            layout: false,
            resources: false,
            ..Default::default()
        }
    }

    #[test]
    fn tier1_eligibility_follows_render_tier_without_host_hardcoding() {
        use crate::RenderTier;
        let url = "https://example.com/a";
        assert!(tier1_eligible(&tier_req(url, RenderTier::Auto)));
        assert!(tier1_eligible(&tier_req(url, RenderTier::Http)));
        assert!(!tier1_eligible(&tier_req(url, RenderTier::Browser)));
    }

    /// #279: the cost knobs need engine machinery (the layout pass, the
    /// page's own client) that the plain-HTTP tier doesn't have — they
    /// force the browser tier exactly like capture_xhr.
    #[test]
    fn cost_knobs_force_the_browser_tier() {
        for req in [
            crate::FetchRequest {
                layout: true,
                ..tier_req("https://example.com/a", crate::RenderTier::Auto)
            },
            crate::FetchRequest {
                resources: true,
                ..tier_req("https://example.com/a", crate::RenderTier::Auto)
            },
        ] {
            assert!(!tier1_eligible(&req));
        }
    }

    #[test]
    fn normal_url_not_antispider() {
        assert!(!is_antispider_url("https://example.com/"));
        assert!(!is_antispider_url("https://mp.weixin.qq.com/s/article"));
    }

    // ---- is_byte_waf_challenge_html ----

    #[test]
    fn byte_waf_stub_detected_by_signature() {
        // Realistic challenge stub: inline PoW script text far exceeds the
        // 64-char visible-text bar, so size heuristics alone would keep it.
        let html = r#"<html><head><meta charset="utf-8"><title>challenge</title></head>
            <body onload="readygo()"><script src="https://lf3-short.ibytedapm.com/slardar.js"></script>
            <script>var cs="eyJ2Ijp7ImEiOiJhYmMiLCJiIjoxNzAwLCJjIjoiZGVmIn0sInMiOiJzaWcifQ==";
            function readygo(){var c=JSON.parse(atob(cs));
            document.cookie="_wafchallengeid="+btoa(JSON.stringify(c))+"; Max-Age=1";location.reload();}</script>
            Please wait...</body></html>"#;
        assert!(is_byte_waf_challenge_html(html));
        // The signature gate is what actually catches this stub (it fires
        // first in http_fetch). The sufficiency bar now rejects it too —
        // script bodies don't count as visible text, leaving "Please
        // wait..." under the 64-char bar — so an unsigned variant of the
        // same stub can't slip through Tier 1 either.
        assert!(!is_content_sufficient(html));
    }

    #[test]
    fn normal_article_not_byte_waf() {
        let html = r#"<html><body><article><h1>readygo launched a new product</h1>
            <p>An article mentioning readygo, the observability tool, in running text
            without any WAF cookie reference. This is enough text to be sufficient.</p></article></body></html>"#;
        assert!(!is_byte_waf_challenge_html(html));
    }

    // ---- extract_title ----

    #[test]
    fn extract_title_present() {
        assert_eq!(
            extract_title("<html><head><title>My Page</title></head></html>").as_deref(),
            Some("My Page")
        );
    }

    #[test]
    fn extract_title_missing() {
        assert_eq!(extract_title("<html><body>no title</body></html>"), None);
    }

    #[test]
    fn extract_title_case_insensitive_tag() {
        assert_eq!(
            extract_title("<TITLE>Mixed Case</TITLE>").as_deref(),
            Some("Mixed Case")
        );
    }

    // ---- strip_non_content ----

    #[test]
    fn strip_non_content_removes_style_script() {
        let html = r#"<style>body{color:red}</style><script>alert(1)</script><p>keep me</p>"#;
        let out = strip_non_content(html);
        assert!(!out.contains("color:red"));
        assert!(!out.contains("alert(1)"));
        assert!(out.contains("keep me"));
    }

    #[test]
    fn strip_non_content_keeps_body() {
        let html = "<head><meta charset='utf-8'></head><body><p>text</p></body>";
        let out = strip_non_content(html);
        assert!(out.contains("text"));
        assert!(!out.contains("charset"));
    }

    // ---- strip_html_tags ----

    #[test]
    fn strip_html_tags_collapses_whitespace() {
        let html = "<p>hello</p>\n  <b>world</b>";
        let out = strip_html_tags(html);
        assert_eq!(out, "hello world");
    }

    #[test]
    fn strip_html_tags_nested() {
        let out = strip_html_tags("<div><span>a</span><span>b</span></div>");
        assert_eq!(out, "ab");
    }

    // ---- UTF-8 multibyte preservation ----

    #[test]
    fn strip_non_content_preserves_multibyte_utf8() {
        // The old byte-wise copy split each UTF-8 code unit into Latin-1
        // mojibake ("这" -> "è ¿ \x99"). Chinese/Japanese text must survive.
        let html = "<p>这是一段中文。</p><script>alert(1)</script>";
        let out = strip_non_content(html);
        assert!(out.contains("这是一段中文。"));
        assert!(!out.contains("alert(1)"));
    }

    #[test]
    fn strip_html_tags_preserves_multibyte_utf8() {
        let out = strip_html_tags("<div>日本語のテキスト</div>");
        assert_eq!(out, "日本語のテキスト");
    }

    // ---- sufficiency bar vs script/style bodies (gongkaoleida class) ----

    #[test]
    fn content_sufficient_rejects_script_only_shell() {
        // The gongkaoleida shape: a big inline bundle, zero text nodes, no
        // <title>. The script text alone used to pass the 64-char bar, Tier 1
        // accepted the page, and the markdown conversion came back empty.
        let bundle = "var a=1;function f(){return document.getElementById('x')};".repeat(60);
        let html = format!(
            r#"<html><head><script>{bundle}</script></head><body><div id="page"></div><script>{bundle}</script></body></html>"#
        );
        assert!(!is_content_sufficient(&html));
    }

    #[test]
    fn content_sufficient_counts_text_outside_scripts() {
        // A bundle plus real body text must still pass — the fix defers
        // script-only shells, not every scripting-heavy page.
        let bundle =
            "var longVariableName=function(anotherArgument){return anotherArgument*2};".repeat(20);
        let html = format!(
            r#"<html><head><script>{bundle}</script></head><body><h1>Welcome to the site</h1>
            <p>This is a real page with more than enough visible text content to clearly pass the threshold for sufficiency checking.</p></body></html>"#
        );
        assert!(is_content_sufficient(&html));
    }

    #[test]
    fn content_sufficient_keeps_ssr_article_with_disqus_noscript_and_header() {
        let prose =
            "This is a real server-rendered news article paragraph with substantial body text. "
                .repeat(10);
        let html = format!(
            "<html><head><title>News</title></head><body><header><h1>Site</h1></header>\
             <article><p>{prose}</p></article>\
             <noscript>Please enable JavaScript to view the comments powered by Disqus.</noscript></body></html>"
        );
        assert!(is_content_sufficient(&html));
        let stripped = strip_non_content(&html);
        assert!(
            stripped.contains("<header>"),
            "strip_non_content must not swallow <header>"
        );
        assert!(!stripped.contains("<head>"));
    }

    // ---- http_fetch deferral over a loopback fixture ----

    /// Serve one fixed raw HTTP response to every request on an ephemeral
    /// port; returns the port. Raw bytes so fixtures control the exact wire
    /// (gzip members, header casing).
    async fn raw_response_fixture(response: Vec<u8>) -> u16 {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let r = response.clone();
                tokio::spawn(async move {
                    use tokio::io::{AsyncReadExt, AsyncWriteExt};
                    let mut buf = vec![0u8; 4096];
                    let _ = stream.read(&mut buf).await;
                    let _ = stream.write_all(&r).await;
                });
            }
        });
        port
    }

    /// Hand-roll a one-member gzip stream holding a single stored
    /// (uncompressed) deflate block, so a fixture can serve a gzip response
    /// without pulling a compression crate into dev-deps.
    fn gzip_stored(data: &[u8]) -> Vec<u8> {
        assert!(data.len() <= 65535);
        fn crc32_ieee(data: &[u8]) -> u32 {
            let mut table = [0u32; 256];
            for i in 0..256u32 {
                let mut c = i;
                for _ in 0..8 {
                    c = if c & 1 != 0 {
                        0xEDB8_8320 ^ (c >> 1)
                    } else {
                        c >> 1
                    };
                }
                table[i as usize] = c;
            }
            let mut crc = 0xFFFF_FFFFu32;
            for &b in data {
                crc = table[((crc ^ b as u32) & 0xFF) as usize] ^ (crc >> 8);
            }
            crc ^ 0xFFFF_FFFF
        }
        let mut out = vec![0x1f, 0x8b, 0x08, 0x00, 0, 0, 0, 0, 0x00, 0x03];
        let len = data.len() as u16;
        out.push(0x01); // BFINAL=1, BTYPE=00 (stored)
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&(!len).to_le_bytes());
        out.extend_from_slice(data);
        out.extend_from_slice(&crc32_ieee(data).to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out
    }

    // A script-only shell must defer to Tier 2, not come back as an empty
    // tier-"http" result: the sufficiency bar ignores script text and the
    // converted-content emptiness check catches whatever else slips through.
    #[tokio::test(flavor = "current_thread")]
    async fn http_fetch_defers_script_only_shell_to_tier_2() {
        let _guard = crate::server::test_util::net_env_guard();
        let bundle = "var a=1;function f(){return document.getElementById('x')};".repeat(60);
        let body = format!(
            r#"<html><head><script>{bundle}</script></head><body><div id="page"></div></body></html>"#
        );
        let response = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: text/html; charset=utf-8\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        let port = raw_response_fixture(response.into_bytes()).await;
        let got = http_fetch(
            &format!("http://127.0.0.1:{port}/"),
            false,
            None,
            OutputFormat::Markdown,
            None,
            &[],
            50000,
            true,
        )
        .await
        .unwrap();
        assert!(
            got.is_none(),
            "script-only shell must defer to Tier 2, got {:?}",
            got.map(|r| r.content.chars().count())
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn http_fetch_accepts_real_static_content() {
        let _guard = crate::server::test_util::net_env_guard();
        let body = "<html><head><title>static ok</title></head><body><p>Plenty of real text on this page, comfortably past the sufficiency bar for the tier-one HTTP gate.</p></body></html>";
        let response = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: text/html; charset=utf-8\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        let port = raw_response_fixture(response.into_bytes()).await;
        let got = http_fetch(
            &format!("http://127.0.0.1:{port}/"),
            false,
            None,
            OutputFormat::Markdown,
            None,
            &[],
            50000,
            true,
        )
        .await
        .unwrap()
        .expect("static content must be served at tier http");
        assert_eq!(got.tier, Some("http"));
        assert_eq!(got.title.as_deref(), Some("static ok"));
        assert!(!got.content.trim().is_empty());
    }

    // requested/effective pairing: the tier-"http" response must carry the
    // redirect trail — `url` alone can't tell a 200 at the requested address
    // from a 200 somewhere the request was bounced to.
    #[tokio::test(flavor = "current_thread")]
    async fn http_fetch_exposes_the_redirect_trail() {
        let _guard = crate::server::test_util::net_env_guard();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                tokio::spawn(async move {
                    use tokio::io::{AsyncReadExt, AsyncWriteExt};
                    let mut buf = vec![0u8; 4096];
                    let n = stream.read(&mut buf).await.unwrap_or(0);
                    let head = String::from_utf8_lossy(&buf[..n]);
                    let out = if head.starts_with("GET /start") {
                        "HTTP/1.1 302 Found\r\nlocation: /final\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                            .to_string()
                    } else {
                        let body = "<html><head><title>after hop</title></head><body><p>Plenty of real text on this page, comfortably past the sufficiency bar for the tier-one HTTP gate.</p></body></html>";
                        format!(
                            "HTTP/1.1 200 OK\r\ncontent-type: text/html; charset=utf-8\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        )
                    };
                    let _ = stream.write_all(out.as_bytes()).await;
                });
            }
        });
        let got = http_fetch(
            &format!("http://127.0.0.1:{port}/start"),
            false,
            None,
            OutputFormat::Markdown,
            None,
            &[],
            50000,
            true,
        )
        .await
        .unwrap()
        .expect("redirected fetch must land at tier http");
        assert_eq!(got.url, format!("http://127.0.0.1:{port}/final"));
        assert_eq!(
            got.redirected_from,
            vec![format!("http://127.0.0.1:{port}/start")]
        );
    }

    // render_tier:http is a pure-HTTP promise: when Tier 1 declines, the
    // caller gets an error naming the contract, never a silently-upgraded
    // browser fetch (which would also burn the V8 cost they opted out of).
    #[tokio::test(flavor = "current_thread")]
    async fn http_tier_refuses_the_tier_two_upgrade() {
        let _guard = crate::server::test_util::net_env_guard();
        let port = raw_response_fixture(
            b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n".to_vec(),
        )
        .await;
        let req = crate::FetchRequest {
            url: format!("http://127.0.0.1:{port}/"),
            format: OutputFormat::Markdown,
            selector: None,
            wait_secs: None,
            wait_until: None,
            timeout_ms: None,
            use_proxy: false,
            cookies: vec![],
            max_chars: 50000,
            auto_bypass_challenge: true,
            render_tier: crate::RenderTier::Http,
            tls_fingerprint: None,
            js_extract: None,
            sanitize: true,
            capture_xhr: None,
            layout: false,
            resources: false,
            ..Default::default()
        };
        let Err(err) = smart_fetch(req).await else {
            panic!("tier http must refuse the upgrade instead of serving tier browser")
        };
        assert!(
            err.to_string().contains("render_tier=http"),
            "error must name the contract, got: {err}"
        );
    }

    // Aliyun Tengine fronts (gongkaoleida class) reply `Content-Encoding:
    // gzip` even though we never advertise Accept-Encoding. The engine must
    // decode by the response header — a title pulled out of the gunzipped
    // page is the proof (a raw-bytes pass would leave title None).
    #[tokio::test(flavor = "current_thread")]
    async fn http_fetch_decodes_unconditional_gzip_by_response_header() {
        let _guard = crate::server::test_util::net_env_guard();
        let html = "<html><head><title>gz ok</title></head><body><p>Enough real text on this page to clear the sufficiency gate without any help at all.</p></body></html>";
        let gz = gzip_stored(html.as_bytes());
        let mut response = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: text/html; charset=utf-8\r\ncontent-encoding: gzip\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
            gz.len()
        )
        .into_bytes();
        response.extend_from_slice(&gz);
        let port = raw_response_fixture(response).await;
        let got = http_fetch(
            &format!("http://127.0.0.1:{port}/"),
            false,
            None,
            OutputFormat::Markdown,
            None,
            &[],
            50000,
            true,
        )
        .await
        .unwrap()
        .expect("gunzipped page must be accepted");
        assert_eq!(
            got.title.as_deref(),
            Some("gz ok"),
            "body must be gunzipped before parsing"
        );
    }

    #[test]
    fn content_sufficiency_defers_unhydrated_templates_but_keeps_code_docs() {
        let unhydrated_vue = r#"<html><head><title>Search</title></head><body>
            <nav>Plenty of navigation links and boilerplate text so the character count easily exceeds two hundred characters on the shell.</nav>
            <ul class="results">
                <li v-for="item in results">
                    <p>{{ item.title }}</p>
                    <span>{{ item.system }}</span>
                    <span>{{ item.price }}</span>
                </li>
            </ul>
        </body></html>"#;
        assert!(
            !is_content_sufficient(unhydrated_vue),
            "unhydrated Vue/Mustache body template must upgrade to Tier 2"
        );

        let docs_with_code = r#"<html><head><title>Template Docs</title></head><body>
            <article>
                <h1>Interpolation Guide</h1>
                <p>Static documentation prose explaining how template interpolation works in detail across web frameworks.</p>
                <pre><code>&lt;li v-for="item in items"&gt;{{ item.title }} - {{ item.price }} - {{ item.id }}&lt;/li&gt;</code></pre>
                <p>Inline examples like <code>{{ user.name }}</code> and <code>{{ user.email }}</code> stay inside code elements.</p>
            </article>
        </body></html>"#;
        assert!(
            is_content_sufficient(docs_with_code),
            "documentation articles with template syntax inside <code>/<pre> must stay on Tier 1"
        );
    }

    #[test]
    fn www_fallback_url_matches_bare_apex_only() {
        assert_eq!(
            www_fallback_url("https://haodf.com/"),
            Some("https://www.haodf.com/".to_string())
        );
        assert_eq!(
            www_fallback_url("https://zol.com.cn/news?a=1#top"),
            Some("https://www.zol.com.cn/news?a=1#top".to_string())
        );
        assert_eq!(www_fallback_url("https://www.haodf.com/"), None);
        assert_eq!(www_fallback_url("https://api.github.com/repos"), None);
        assert_eq!(www_fallback_url("http://localhost:8080/"), None);
        assert_eq!(www_fallback_url("http://127.0.0.1:8080/"), None);
    }

    #[test]
    fn wave_s_p1_22_tier1_eligible_defers_js_extract_and_wait_options() {
        let base = crate::FetchRequest {
            url: "https://example.com/".to_string(),
            format: OutputFormat::Markdown,
            selector: None,
            wait_secs: None,
            wait_ms: None,
            wait_until: None,
            timeout_ms: None,
            use_proxy: false,
            cookies: vec![],
            max_chars: 0,
            auto_bypass_challenge: false,
            render_tier: RenderTier::Auto,
            tls_fingerprint: None,
            js_extract: None,
            sanitize: false,
            capture_xhr: None,
            layout: false,
            resources: false,
            reference_links: false,
            exclude_selectors: vec![],
            chunks: false,
            chunk_max_chars: None,
            tables: false,
            full_document: false,
            viewport: None,
            disable_css: false,
        };
        assert!(tier1_eligible(&base));

        let mut with_js = base.clone();
        with_js.js_extract = Some(crate::JsExtractConfig {
            expression: "document.title".to_string(),
            timeout_ms: 1000,
        });
        assert!(!tier1_eligible(&with_js));

        let mut with_wait_ms = base.clone();
        with_wait_ms.wait_ms = Some(500);
        assert!(!tier1_eligible(&with_wait_ms));

        let mut with_wait_secs = base.clone();
        with_wait_secs.wait_secs = Some(2);
        assert!(!tier1_eligible(&with_wait_secs));

        let mut with_wait_until = base.clone();
        with_wait_until.wait_until = Some(crate::server::FetchWaitUntil::NetworkIdle);
        assert!(!tier1_eligible(&with_wait_until));
    }
}
