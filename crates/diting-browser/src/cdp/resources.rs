//! `Page.getResourceTree` (HAR-backed subresources including `@import` CSS) and
//! `Page.searchInResource` (searching original response bytes for HTML/CSS/JS).

use base64::Engine as _;
use serde_json::{json, Value};
use std::collections::HashSet;

use super::params::{optional_boolean, string};
use super::runtime::{engine_failure, side_value, value_of, words};
use super::{frame_of, page_of, session_msg, Failure, SharedHub};
use crate::session::{send_command, SessionCommand};

fn strip_mime_params(raw: &str) -> &str {
    raw.split(';').next().unwrap_or("").trim()
}

fn classify_resource(res_type: &str, mime_raw: &str, url: &str) -> Option<(&'static str, String)> {
    let rt = res_type.to_ascii_lowercase();
    let mime = strip_mime_params(mime_raw).to_ascii_lowercase();
    let path = url
        .split(['?', '#'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();

    if rt == "document" || rt == "xhr" || rt == "fetch" || rt == "websocket" || rt == "eventsource"
    {
        return None;
    }
    if rt == "stylesheet" || rt == "css" || mime == "text/css" || path.ends_with(".css") {
        let m = if mime.is_empty() {
            "text/css".to_string()
        } else {
            mime
        };
        return Some(("Stylesheet", m));
    }
    if rt == "script"
        || mime.contains("javascript")
        || mime == "application/ecmascript"
        || path.ends_with(".js")
        || path.ends_with(".mjs")
    {
        let m = if mime.is_empty() {
            "application/javascript".to_string()
        } else {
            mime
        };
        return Some(("Script", m));
    }
    if rt == "image" || mime.starts_with("image/") {
        let m = if mime.is_empty() {
            "image/*".to_string()
        } else {
            mime
        };
        return Some(("Image", m));
    }
    if rt == "font" || mime.starts_with("font/") {
        let m = if mime.is_empty() {
            "font/woff2".to_string()
        } else {
            mime
        };
        return Some(("Font", m));
    }
    if rt == "media" || mime.starts_with("audio/") || mime.starts_with("video/") {
        return Some(("Media", mime));
    }
    None
}

async fn fetch_har_entries(engine: &str) -> Vec<Value> {
    let Ok(raw) = send_command(engine, |reply| SessionCommand::Har { reply }).await else {
        return Vec::new();
    };
    let Ok(parsed) = serde_json::from_str::<Value>(&raw) else {
        return Vec::new();
    };
    parsed
        .get("log")
        .and_then(|l| l.get("entries"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

pub(super) async fn get_resource_tree(
    hub: &SharedHub,
    session: &str,
    engine: &str,
    params: &Value,
) -> Result<(Value, Option<Value>), Failure> {
    let (frame, frame_url) = {
        let guard = hub.lock().await;
        let page = page_of(&guard, session)?;
        (frame_of(page), page.url.clone())
    };

    let mut resources: Vec<Value> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    for entry in fetch_har_entries(engine).await {
        let Some(url) = entry
            .get("request")
            .and_then(|r| r.get("url"))
            .and_then(Value::as_str)
            .filter(|u| !u.is_empty())
        else {
            continue;
        };
        if url == frame_url {
            continue;
        }
        let rt = entry
            .get("_resourceType")
            .and_then(Value::as_str)
            .unwrap_or("");
        let mime = entry
            .get("response")
            .and_then(|r| r.get("content"))
            .and_then(|c| c.get("mimeType"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if let Some((cdp_type, cdp_mime)) = classify_resource(rt, mime, url) {
            if seen.insert(url.to_string()) {
                resources.push(json!({
                    "url": url,
                    "type": cdp_type,
                    "mimeType": cdp_mime,
                }));
            }
        }
    }

    let (outcome, _, calls, write_nav) =
        send_command(engine, |reply| SessionCommand::EvalRemote {
            script: "(function(){\
                var out = [];\
                var seen = Object.create(null);\
                function push(url, type, mime) {\
                    if (!url || seen[url] || out.length >= 4096) return; seen[url] = 1;\
                    out.push({ url: String(url), type: type, mimeType: mime });\
                }\
                var scripts = document.querySelectorAll('script[src]');\
                for (var i = 0; i < scripts.length; i++) push(scripts[i].src, 'Script', 'application/javascript');\
                var links = document.querySelectorAll('link[rel=\"stylesheet\"][href]');\
                for (var j = 0; j < links.length; j++) push(links[j].href, 'Stylesheet', 'text/css');\
                var imgs = document.querySelectorAll('img[src]');\
                for (var k = 0; k < imgs.length; k++) push(imgs[k].src, 'Image', 'image/*');\
                return out;\
            })()"
                .into(),
            await_promise: false,
            return_by_value: true,
            timeout_ms: None,
            reply,
        })
        .await
        .map_err(|err| engine_failure(session_msg(err)))?;

    if let Ok(Value::Array(dom_items)) = value_of(&outcome) {
        for item in dom_items {
            if let Some(u) = item.get("url").and_then(Value::as_str) {
                if seen.insert(u.to_string()) {
                    resources.push(item);
                }
            }
        }
    }

    Ok((
        json!({ "frameTree": { "frame": frame, "resources": resources } }),
        side_value(calls, write_nav, params),
    ))
}

const MAX_HAR_B64_DECODE_BYTES: usize = 88 * 1024 * 1024;
const MAX_SEARCH_MATCHES: usize = 4096;
const MAX_SEARCH_LINE_BYTES: usize = 4096;

fn truncate_search_line(line: &str) -> &str {
    if line.len() <= MAX_SEARCH_LINE_BYTES {
        return line;
    }
    let mut end = MAX_SEARCH_LINE_BYTES;
    while end > 0 && !line.is_char_boundary(end) {
        end -= 1;
    }
    &line[..end]
}

fn decode_har_body(entry: &Value) -> Option<String> {
    let content = entry.get("response")?.get("content")?;
    let text = content.get("text")?.as_str()?;
    let is_b64 = content
        .get("encoding")
        .and_then(Value::as_str)
        .is_some_and(|e| e.eq_ignore_ascii_case("base64"));
    if is_b64 {
        if text.len() > MAX_HAR_B64_DECODE_BYTES {
            return None;
        }
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(text)
            .ok()?;
        Some(String::from_utf8_lossy(&bytes).into_owned())
    } else {
        Some(text.to_string())
    }
}

async fn search_lines(
    engine: &str,
    body: &str,
    query: &str,
    case_sensitive: bool,
    is_regex: bool,
) -> Result<Vec<Value>, Failure> {
    if is_regex {
        let body_lit = serde_json::to_string(body).map_err(|e| Failure::from(e.to_string()))?;
        let q_lit = serde_json::to_string(query).map_err(|e| Failure::from(e.to_string()))?;
        let script = format!(
            "(function(){{\
                var lines = ({body_lit}).split(/\\r?\\n/);\
                var re = new RegExp({q_lit}, {flags});\
                var out = [];\
                for (var i = 0; i < lines.length && out.length < {MAX_SEARCH_MATCHES}; i++) {{\
                    if (re.test(lines[i])) {{\
                        var lc = lines[i].length > {MAX_SEARCH_LINE_BYTES} ? lines[i].slice(0, {MAX_SEARCH_LINE_BYTES}) : lines[i];\
                        out.push({{ lineNumber: i, lineContent: lc }});\
                    }}\
                }}\
                return out;\
            }})()",
            flags = if case_sensitive { "\"\"" } else { "\"i\"" },
        );
        let (outcome, _, _, _) = send_command(engine, |reply| SessionCommand::EvalRemote {
            script,
            await_promise: false,
            return_by_value: true,
            timeout_ms: Some(3000),
            reply,
        })
        .await
        .map_err(|err| engine_failure(session_msg(err)))?;
        let val = value_of(&outcome).map_err(words)?;
        return Ok(val.as_array().cloned().unwrap_or_default());
    }
    let needle_lower = if case_sensitive {
        String::new()
    } else {
        query.to_lowercase()
    };
    let mut matches = Vec::new();
    for (idx, line) in body.lines().enumerate() {
        if matches.len() >= MAX_SEARCH_MATCHES {
            break;
        }
        let hit = if case_sensitive {
            line.contains(query)
        } else {
            line.to_lowercase().contains(&needle_lower)
        };
        if hit {
            matches.push(json!({
                "lineNumber": idx,
                "lineContent": truncate_search_line(line),
            }));
        }
    }
    Ok(matches)
}

pub(super) async fn search_in_resource(
    hub: &SharedHub,
    session: &str,
    engine: &str,
    target_id: &str,
    params: &Value,
) -> Result<(Value, Option<Value>), Failure> {
    let frame_id = string(params, "frameId")?;
    let url = string(params, "url")?;
    let query = string(params, "query")?;
    let case_sensitive = optional_boolean(params, "caseSensitive")?.unwrap_or(false);
    let is_regex = optional_boolean(params, "isRegex")?.unwrap_or(false);
    if frame_id != target_id {
        return Err(Failure::from("No frame for given id found"));
    }

    let page_url = {
        let guard = hub.lock().await;
        page_of(&guard, session)?.url.clone()
    };

    let entries = fetch_har_entries(engine).await;
    let url_no_frag = url.split('#').next().unwrap_or(url);
    let har_body = entries.iter().rev().find_map(|entry| {
        let req_url = entry
            .get("request")
            .and_then(|r| r.get("url"))
            .and_then(Value::as_str)?;
        let req_no_frag = req_url.split('#').next().unwrap_or(req_url);
        if req_url == url || req_no_frag == url_no_frag {
            decode_har_body(entry)
        } else {
            None
        }
    });

    if let Some(body) = har_body {
        let result = search_lines(engine, &body, query, case_sensitive, is_regex).await?;
        return Ok((json!({ "result": result }), None));
    }

    if url == page_url || url_no_frag == page_url.split('#').next().unwrap_or(&page_url) {
        let (outcome, _, calls, write_nav) =
            send_command(engine, |reply| SessionCommand::EvalRemote {
                script: "document.documentElement ? document.documentElement.outerHTML : ''"
                    .to_string(),
                await_promise: false,
                return_by_value: true,
                timeout_ms: None,
                reply,
            })
            .await
            .map_err(|err| engine_failure(session_msg(err)))?;
        let val = value_of(&outcome).map_err(words)?;
        let html = val.as_str().unwrap_or("");
        let result = search_lines(engine, html, query, case_sensitive, is_regex).await?;
        return Ok((
            json!({ "result": result }),
            side_value(calls, write_nav, params),
        ));
    }

    Ok((json!({ "result": [] }), None))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round55_search_line_truncation_is_utf8_safe_and_har_b64_is_capped() {
        let utf8_line = "汉".repeat(MAX_SEARCH_LINE_BYTES);
        let clipped = truncate_search_line(&utf8_line);
        assert!(clipped.len() <= MAX_SEARCH_LINE_BYTES);
        assert!(clipped.len() >= MAX_SEARCH_LINE_BYTES - 3);

        let huge_har = json!({
            "response": {
                "content": {
                    "encoding": "base64",
                    "text": "A".repeat(MAX_HAR_B64_DECODE_BYTES + 1),
                }
            }
        });
        assert!(decode_har_body(&huge_har).is_none());
    }
}
