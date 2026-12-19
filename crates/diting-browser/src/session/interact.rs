//! Page interaction: native indexed-state extractor, DOM media candidate
//! merger, and re-exports of the click/input/drag executors (Phase F2: zero
//! embedded JS blobs on non-CDP session hotpaths).
use std::collections::HashMap;

use serde_json::Value;

use crate::page::Page;

/// Merge DOM-observed `(url, lowercase_tag)` candidates into the
/// network-derived media list. A candidate the network log already confirms
/// (same URL ignoring query — players append auth/expiry tokens the markup
/// never carries) is dropped; iframes surface as kind `"iframe"`; the rest
/// must classify as media or they are dropped.
pub(crate) fn merge_dom_candidates(media: &mut Vec<Value>, dom: &[(String, String)]) {
    let bare = |u: &str| u.split(['?', '#']).next().unwrap_or(u).to_ascii_lowercase();
    let confirmed: std::collections::HashSet<String> = media
        .iter()
        .filter_map(|m| m["url"].as_str())
        .map(bare)
        .collect();
    for (url, tag) in dom {
        if confirmed.contains(&bare(url)) {
            continue;
        }
        let kind = if tag == "iframe" {
            "iframe".to_string()
        } else {
            match crate::har::media_kind(url, None) {
                Some(k) => k.to_string(),
                None => continue,
            }
        };
        media.push(serde_json::json!({
            "url": url,
            "kind": kind,
            "via": "dom",
            "tag": tag,
        }));
    }
}

// ---------------------------------------------------------------------------
// Indexed state extraction
// ---------------------------------------------------------------------------

/// Stable metadata recorded per interactive element ref (`eN`) when `/state`
/// or `/snapshot` runs, used to validate ref integrity and produce actionable
/// stale-ref errors on subsequent clicks/inputs.
#[derive(Clone, Debug)]
pub(crate) struct ElementRefMeta {
    pub nid: u64,
    pub tag: String,
    pub role: String,
    pub name: String,
    pub shadow_path: Vec<String>,
    pub frame_path: Vec<String>,
}

/// Extract interactive state natively via `diting_page::Page::collect_interactive_state`,
/// rebuild `element_map` directly from the returned JSON (avoiding page-tamperable
/// `window.__session_element_map` round-trips), and return the parsed JSON.
/// Shared by compact `/state` text and `/snapshot` JSON.
pub(super) fn collect_interactive_raw(
    page: &mut Page,
    element_map: &mut HashMap<usize, ElementRefMeta>,
) -> Result<Value, String> {
    let mut parsed = page
        .inner
        .collect_interactive_state(crate::page::INTERACTION_EVAL_TIMEOUT)?;

    element_map.clear();
    let mut nids: HashMap<usize, u64> = HashMap::new();
    if let Some(map_val) = parsed
        .as_object_mut()
        .and_then(|obj| obj.remove("index_map"))
    {
        if let Some(map_obj) = map_val.as_object() {
            for (k, v) in map_obj {
                if let (Ok(idx), Some(nid)) = (k.parse::<usize>(), v.as_u64()) {
                    nids.insert(idx, nid);
                }
            }
        }
    }
    if let Some(elements) = parsed.get("elements").and_then(Value::as_array) {
        for el in elements {
            let Some(idx) = el.get("index").and_then(Value::as_u64).map(|v| v as usize) else {
                continue;
            };
            let Some(&nid) = nids.get(&idx) else {
                continue;
            };
            let str_vec = |key: &str| -> Vec<String> {
                el.get(key)
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|v| v.as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default()
            };
            element_map.insert(
                idx,
                ElementRefMeta {
                    nid,
                    tag: el
                        .get("tag")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    role: el
                        .get("role")
                        .and_then(Value::as_str)
                        .unwrap_or("generic")
                        .to_string(),
                    name: el
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    shadow_path: str_vec("shadowPath"),
                    frame_path: str_vec("framePath"),
                },
            );
        }
    }

    Ok(parsed)
}

fn sanitize_state_inline(s: &str) -> String {
    s.replace(['\r', '\n'], " ")
}

fn sanitize_state_attr(s: &str) -> String {
    s.replace(['\r', '\n'], " ").replace('"', "&quot;")
}

pub(crate) fn extract_indexed_state(
    page: &mut Page,
    element_map: &mut HashMap<usize, ElementRefMeta>,
) -> Result<String, String> {
    let parsed = collect_interactive_raw(page, element_map)?;

    let url = sanitize_state_inline(parsed.get("url").and_then(|v| v.as_str()).unwrap_or(""));
    let title = sanitize_state_inline(parsed.get("title").and_then(|v| v.as_str()).unwrap_or(""));
    let mut out = String::new();
    out.push_str(&format!("url={}\n", url));
    out.push_str(&format!("title={}\n", title));
    if let Some(vp) = parsed.get("viewport") {
        out.push_str(&format!(
            "viewport={}x{}\n\n",
            vp.get("w").and_then(|v| v.as_i64()).unwrap_or(0),
            vp.get("h").and_then(|v| v.as_i64()).unwrap_or(0)
        ));
    } else {
        out.push('\n');
    }

    if let Some(elements) = parsed.get("elements").and_then(|v| v.as_array()) {
        for el in elements {
            let idx = el.get("index").and_then(|v| v.as_u64()).unwrap_or(0);
            let tag = el.get("tag").and_then(|v| v.as_str()).unwrap_or("");
            let text = el.get("text").and_then(|v| v.as_str()).unwrap_or("");
            let attrs = el.get("attrs").and_then(|v| v.as_object());

            let mut attr_parts = Vec::new();
            if let Some(attrs) = attrs {
                for (k, v) in attrs {
                    let vs = sanitize_state_attr(v.as_str().unwrap_or(""));
                    if k == "class" && vs.chars().count() > 50 {
                        let t: String = vs.chars().take(50).collect();
                        attr_parts.push(format!("{}=\"{}…\"", k, t));
                    } else {
                        attr_parts.push(format!("{}=\"{}\"", k, vs));
                    }
                }
            }
            let attr_str = if attr_parts.is_empty() {
                String::new()
            } else {
                format!(" {}", attr_parts.join(" "))
            };
            let rect = format!(
                " rect=[{},{},{}x{}]",
                el.get("x").and_then(|v| v.as_i64()).unwrap_or(0),
                el.get("y").and_then(|v| v.as_i64()).unwrap_or(0),
                el.get("w").and_then(|v| v.as_i64()).unwrap_or(0),
                el.get("h").and_then(|v| v.as_i64()).unwrap_or(0)
            );

            if text.is_empty() {
                out.push_str(&format!("[{}] <{}{}{} />\n", idx, tag, attr_str, rect));
            } else {
                let clean_text = sanitize_state_inline(text);
                let display_text = if clean_text.chars().count() > 80 {
                    let t: String = clean_text.chars().take(80).collect();
                    format!("{}…", t)
                } else {
                    clean_text
                };
                out.push_str(&format!(
                    "[{}] <{}{}{}>{}</{}>\n",
                    idx, tag, attr_str, rect, display_text, tag
                ));
            }
        }
    }

    Ok(out)
}

pub(super) use super::interact_actions::wait;
pub(crate) use super::interact_actions::{
    click_by_index, click_xy, drag_xy, input_by_index, mouse_button_code, mouse_button_mask,
    set_files_by_selector,
};
#[cfg(test)]
pub(super) use super::interact_actions::{humanized_drag_plan, XorShift64};
