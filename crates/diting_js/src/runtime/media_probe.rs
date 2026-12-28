//! Native V8 media manifest & DOM media candidate probes (Phase F2).
//!
//! Replaces `server/fetch_facts.rs::MEDIA_PROBE` (108L) and
//! `session/interact.rs::DOM_MEDIA_SCRIPT` (15L) with direct V8 C++ API calls
//! and native Rust `serde_json` / `url::Url` parsing — zero JS compilation.

use std::collections::HashSet;
use v8::Local;

use super::JsRuntime;
use super::subresource_boot::{call_method, el_get_attr, get_obj, get_prop, get_str_opt, s_val};

fn parse_srcset(v: &str) -> Vec<String> {
    let mut res: Vec<(String, f64)> = Vec::new();
    let bytes = v.as_bytes();
    let n = bytes.len();
    let mut i = 0;
    while i < n {
        while i < n && (bytes[i].is_ascii_whitespace() || bytes[i] == b',') {
            i += 1;
        }
        if i >= n {
            break;
        }
        let s = i;
        while i < n && !bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let u = &v[s..i];
        if u.ends_with(',') {
            let trimmed = u.trim_end_matches(',');
            if !trimmed.is_empty() {
                res.push((trimmed.to_string(), 1.0));
            }
        } else {
            let d_start = i;
            let mut depth = 0usize;
            while i < n {
                let c = bytes[i];
                i += 1;
                if c == b'(' {
                    depth += 1;
                } else if c == b')' && depth > 0 {
                    depth -= 1;
                } else if c == b',' && depth == 0 {
                    break;
                }
            }
            let d_end = if i > 0 && bytes[i - 1] == b',' {
                i - 1
            } else {
                i
            };
            let desc = v[d_start..d_end].trim();
            let mut score = 1.0f64;
            if let Some(tok) = desc.split_whitespace().next() {
                if let Some(num) = tok.strip_suffix('w') {
                    if !num.is_empty() && num.bytes().all(|b| b.is_ascii_digit()) {
                        score = num.parse::<f64>().unwrap_or(1.0).max(1.0);
                    }
                } else if let Some(num) = tok.strip_suffix('x')
                    && let Ok(x) = num.parse::<f64>()
                    && x.is_finite()
                    && x > 0.0
                {
                    score = x;
                }
            }
            if !u.is_empty() {
                res.push((u.to_string(), score));
            }
        }
    }
    res.sort_by(|a, b| b.1.total_cmp(&a.1));
    res.into_iter().map(|(u, _)| u).collect()
}

fn add_url(out: &mut Vec<String>, seen: &mut HashSet<String>, raw: &str, base: Option<&url::Url>) {
    let u = raw.trim();
    if u.is_empty() || u.starts_with("data:") || u.starts_with("blob:") {
        return;
    }
    let resolved = match base {
        Some(b) => b
            .join(u)
            .map(String::from)
            .unwrap_or_else(|_| u.to_string()),
        None => u.to_string(),
    };
    if seen.insert(resolved.clone()) {
        out.push(resolved);
    }
}

fn is_media_ld_type(v: &serde_json::Value) -> bool {
    match v {
        serde_json::Value::String(s) => {
            let trimmed = s
                .strip_prefix("https://schema.org/")
                .or_else(|| s.strip_prefix("http://schema.org/"))
                .or_else(|| s.strip_prefix("schema:"))
                .unwrap_or(s.as_str());
            matches!(
                trimmed,
                "ImageObject" | "VideoObject" | "AudioObject" | "MediaObject"
            )
        }
        serde_json::Value::Array(arr) => arr.iter().any(is_media_ld_type),
        _ => false,
    }
}

fn add_ld_val(
    out: &mut Vec<String>,
    seen: &mut HashSet<String>,
    v: Option<&serde_json::Value>,
    base: Option<&url::Url>,
) {
    match v {
        Some(serde_json::Value::String(s)) => add_url(out, seen, s, base),
        Some(serde_json::Value::Array(arr)) => {
            for item in arr {
                if let Some(s) = item.as_str() {
                    add_url(out, seen, s, base);
                }
            }
        }
        _ => {}
    }
}

fn walk_ld(
    out: &mut Vec<String>,
    seen: &mut HashSet<String>,
    node: &serde_json::Value,
    base: Option<&url::Url>,
    in_img_prop: bool,
    depth: usize,
) {
    if depth > 16 {
        return;
    }
    match node {
        serde_json::Value::Array(arr) => {
            for item in arr {
                walk_ld(out, seen, item, base, in_img_prop, depth + 1);
            }
        }
        serde_json::Value::Object(map) => {
            if map.get("@type").is_some_and(is_media_ld_type) {
                add_ld_val(out, seen, map.get("contentUrl"), base);
                add_ld_val(out, seen, map.get("embedUrl"), base);
                add_ld_val(out, seen, map.get("thumbnailUrl"), base);
                if in_img_prop && map.get("contentUrl").is_none() {
                    add_ld_val(out, seen, map.get("url"), base);
                }
            }
            if map.contains_key("@type") || map.contains_key("@context") {
                add_ld_val(out, seen, map.get("image"), base);
                add_ld_val(out, seen, map.get("thumbnailUrl"), base);
            }
            for (key, val) in map {
                if val.is_object() || val.is_array() {
                    let is_img = matches!(key.as_str(), "image" | "thumbnail" | "logo");
                    walk_ld(out, seen, val, base, is_img, depth + 1);
                }
            }
        }
        _ => {}
    }
}

fn is_media_resource_url(u: &str) -> bool {
    let base = u.split(['?', '#']).next().unwrap_or(u);
    let Some((_, ext)) = base.rsplit_once('.') else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "m3u8" | "mpd" | "mp4" | "webm" | "mov" | "m4v"
    )
}

fn qsa<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    root: Local<'_, v8::Object>,
    sel: &str,
) -> Vec<Local<'s, v8::Object>> {
    v8::tc_scope!(let tc, scope);
    let sv = s_val(tc, sel);
    let Some(list) = call_method(tc, root, "querySelectorAll", &[sv.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
        }
        return Vec::new();
    };
    let len = get_prop(tc, list, "length")
        .and_then(|v| v.uint32_value(tc))
        .unwrap_or(0);
    let mut v = Vec::with_capacity((len as usize).min(3000));
    for i in 0..len.min(3000) {
        if let Some(el) = list
            .get_index(tc, i)
            .and_then(|x| Local::<v8::Object>::try_from(x).ok())
        {
            v.push(Local::new(tc, el));
        }
    }
    v
}

#[allow(clippy::too_many_arguments)]
fn scan_media_root(
    scope: &mut v8::PinScope<'_, '_>,
    root: Local<'_, v8::Object>,
    base_str: &str,
    seen_roots: Local<'_, v8::Set>,
    out: &mut Vec<String>,
    seen: &mut HashSet<String>,
    saw_blob_media: &mut bool,
    has_shadow: bool,
    depth: usize,
) {
    if depth > 16 || seen_roots.has(scope, root.into()).unwrap_or(false) {
        return;
    }
    let _ = seen_roots.add(scope, root.into());
    let base = url::Url::parse(base_str).ok();

    // 1. OpenGraph / Twitter meta tags
    let metas = qsa(
        scope,
        root,
        r#"meta[property="og:image"],meta[property="og:image:url"],meta[property="og:image:secure_url"],meta[name="og:image"],meta[name="twitter:image"],meta[name="twitter:image:src"],meta[property="twitter:image"],meta[property="og:video"],meta[property="og:video:url"],meta[property="og:video:secure_url"],meta[property="og:audio"],meta[property="og:audio:url"],meta[property="og:audio:secure_url"]"#,
    );
    for m in metas {
        if let Some(c) = el_get_attr(scope, m, "content") {
            add_url(out, seen, &c, base.as_ref());
        }
    }

    // 2. <link rel="image_src" | "preload">
    for lk in qsa(scope, root, "link[rel]") {
        let rel = el_get_attr(scope, lk, "rel")
            .unwrap_or_default()
            .to_ascii_lowercase();
        let toks: Vec<&str> = rel.split_whitespace().collect();
        if toks.contains(&"image_src") {
            if let Some(h) = el_get_attr(scope, lk, "href") {
                add_url(out, seen, &h, base.as_ref());
            }
        } else if toks.contains(&"preload") {
            let as_attr = el_get_attr(scope, lk, "as")
                .unwrap_or_default()
                .to_ascii_lowercase();
            if matches!(as_attr.as_str(), "image" | "video" | "audio") {
                if let Some(ss) = el_get_attr(scope, lk, "imagesrcset") {
                    for u in parse_srcset(&ss) {
                        add_url(out, seen, &u, base.as_ref());
                    }
                }
                if let Some(h) = el_get_attr(scope, lk, "href") {
                    add_url(out, seen, &h, base.as_ref());
                }
            }
        }
    }

    // 3. JSON-LD
    for ld in qsa(scope, root, r#"script[type="application/ld+json"]"#) {
        if let Some(txt) = get_str_opt(scope, ld, "textContent")
            && let Ok(val) = serde_json::from_str::<serde_json::Value>(&txt)
        {
            walk_ld(out, seen, &val, base.as_ref(), false, 0);
        }
    }

    // 4. <video>, <audio>, <source>
    for v in qsa(scope, root, "video,audio,video source,audio source") {
        let cur_src = get_str_opt(scope, v, "currentSrc").unwrap_or_default();
        let prop_src = get_str_opt(scope, v, "src").unwrap_or_default();
        if cur_src.starts_with("blob:") || prop_src.starts_with("blob:") {
            *saw_blob_media = true;
        }
        add_url(out, seen, &cur_src, base.as_ref());
        add_url(out, seen, &prop_src, base.as_ref());
        for attr in ["src", "data-src", "poster"] {
            if let Some(val) = el_get_attr(scope, v, attr) {
                add_url(out, seen, &val, base.as_ref());
            }
        }
    }

    // 5. <img>
    for im in qsa(scope, root, "img") {
        if let Some(cs) = get_str_opt(scope, im, "currentSrc") {
            add_url(out, seen, &cs, base.as_ref());
        }
        for attr in ["src", "data-src", "data-original", "data-lazy-src"] {
            if let Some(val) = el_get_attr(scope, im, attr) {
                add_url(out, seen, &val, base.as_ref());
            }
        }
        for attr in ["srcset", "data-srcset"] {
            if let Some(ss) = el_get_attr(scope, im, attr) {
                for u in parse_srcset(&ss) {
                    add_url(out, seen, &u, base.as_ref());
                }
            }
        }
    }

    // 6. <picture> <source>
    for src in qsa(scope, root, "picture source") {
        for attr in ["srcset", "data-srcset"] {
            if let Some(ss) = el_get_attr(scope, src, attr) {
                for u in parse_srcset(&ss) {
                    add_url(out, seen, &u, base.as_ref());
                }
            }
        }
        if let Some(val) = el_get_attr(scope, src, "src") {
            add_url(out, seen, &val, base.as_ref());
        }
    }

    // 7. Shadow roots (skip O(N) `querySelectorAll("*")` wrapper walk when the
    // document tree has no shadow roots attached).
    if has_shadow {
        for el in qsa(scope, root, "*") {
            if let Some(sr) =
                get_obj(scope, el, "_shadowRoot").or_else(|| get_obj(scope, el, "shadowRoot"))
            {
                scan_media_root(
                    scope,
                    sr,
                    base_str,
                    seen_roots,
                    out,
                    seen,
                    saw_blob_media,
                    has_shadow,
                    depth + 1,
                );
            }
        }
    }

    // 8. Loaded iframes/frames (cap 32)
    for f in qsa(scope, root, "iframe, frame").into_iter().take(32) {
        let idoc = {
            v8::tc_scope!(let tc, scope);
            let d = diting_webidl::get_iframe_doc(tc, f);
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
                None
            } else {
                d
            }
        };
        if let Some(d) = idoc {
            let child_base = get_str_opt(scope, d, "baseURI")
                .filter(|s| !s.is_empty())
                .or_else(|| get_str_opt(scope, d, "_url").filter(|s| !s.is_empty()))
                .unwrap_or_else(|| base_str.to_string());
            scan_media_root(
                scope,
                d,
                &child_base,
                seen_roots,
                out,
                seen,
                saw_blob_media,
                has_shadow,
                depth + 1,
            );
        }
    }
}

impl JsRuntime {
    /// Collect live post-settle media manifest URLs from the rendered DOM,
    /// Shadow DOM, JSON-LD, loaded iframes, and (when blob media is present)
    /// Resource Timing entries, natively via V8 APIs with zero JS compilation.
    pub fn probe_media_urls(&mut self) -> Vec<String> {
        self.recover_heap_limit();
        let has_shadow = self
            .with_dom(|dom| !dom.shadow_roots().is_empty())
            .unwrap_or(false);
        self.runtime.with_scope(|scope| {
            v8::tc_scope!(let tc, scope);
            let global = tc.get_current_context().global(tc);
            let Some(doc) = get_obj(tc, global, "document") else {
                return Vec::new();
            };
            let loc = get_obj(tc, global, "location");
            let base_str = get_str_opt(tc, doc, "baseURI")
                .filter(|s| !s.is_empty())
                .or_else(|| loc.and_then(|l| get_str_opt(tc, l, "href")))
                .unwrap_or_default();
            let seen_roots = v8::Set::new(tc);
            let mut out = Vec::new();
            let mut seen = HashSet::new();
            let mut saw_blob_media = false;

            scan_media_root(
                tc,
                doc,
                &base_str,
                seen_roots,
                &mut out,
                &mut seen,
                &mut saw_blob_media,
                has_shadow,
                0,
            );

            if saw_blob_media && let Some(perf) = get_obj(tc, global, "performance") {
                let rt_v = s_val(tc, "resource");
                if let Some(entries) = call_method(tc, perf, "getEntriesByType", &[rt_v.into()])
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let len = get_prop(tc, entries, "length")
                        .and_then(|v| v.uint32_value(tc))
                        .unwrap_or(0);
                    for k in 0..len {
                        if let Some(entry) = entries
                            .get_index(tc, k)
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                            && let Some(name) = get_str_opt(tc, entry, "name")
                            && is_media_resource_url(&name)
                        {
                            add_url(&mut out, &mut seen, &name, None);
                        }
                    }
                }
            }
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
            }
            out
        })
    }

    /// Collect playback-relevant `<video>`/`<audio>`/`<source>`/`<iframe>` DOM
    /// `src` attributes as deduplicated `(resolved_url, lowercase_tag)` pairs
    /// natively via V8 APIs with zero JS compilation.
    pub fn probe_dom_media_candidates(&mut self) -> Vec<(String, String)> {
        self.recover_heap_limit();
        self.runtime.with_scope(|scope| {
            v8::tc_scope!(let tc, scope);
            let global = tc.get_current_context().global(tc);
            let Some(doc) = get_obj(tc, global, "document") else {
                return Vec::new();
            };
            let base = get_obj(tc, global, "location")
                .and_then(|l| get_str_opt(tc, l, "href"))
                .and_then(|h| url::Url::parse(&h).ok());
            let sel = s_val(tc, "video,audio,source,iframe");
            let Some(els) = call_method(tc, doc, "querySelectorAll", &[sel.into()])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                if tc.has_caught() {
                    diting_runtime::tc_reset_safe!(tc);
                }
                return Vec::new();
            };
            let len = get_prop(tc, els, "length")
                .and_then(|v| v.uint32_value(tc))
                .unwrap_or(0);
            let mut out = Vec::new();
            let mut seen = HashSet::new();
            for i in 0..len {
                let Some(el) = els
                    .get_index(tc, i)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                else {
                    continue;
                };
                let Some(raw) = el_get_attr(tc, el, "src").filter(|s| !s.is_empty()) else {
                    continue;
                };
                let Ok(resolved) = (match &base {
                    Some(b) => b.join(&raw),
                    None => url::Url::parse(&raw),
                }) else {
                    continue;
                };
                let href: String = resolved.into();
                if seen.insert(href.clone()) {
                    let tag = get_str_opt(tc, el, "tagName")
                        .unwrap_or_default()
                        .to_ascii_lowercase();
                    out.push((href, tag));
                }
            }
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
            }
            out
        })
    }
}
