//! Web Font (`@font-face` / `FontFace` / `FontFaceSet`) bridge in `diting_js`.
//!
//! Validates decoded font payloads (`local(...)`, `data:` URLs, or base64 SFNT /
//! WOFF2 / WOFF1 buffers), reflects live CSS `@font-face` rules with stylesheet
//! base-URL resolution, and feeds the active per-document `WebFontFace` list
//! into `diting_layout::web_fonts::with_web_fonts` during layout solves.

#[cfg(feature = "screenshot")]
use std::collections::{HashMap, VecDeque};
#[cfg(feature = "screenshot")]
use std::sync::Arc;

#[cfg(feature = "screenshot")]
use base64::Engine as _;
#[cfg(feature = "screenshot")]
use diting_css::FontFaceSource;
use diting_dom::DomTree;
#[cfg(feature = "screenshot")]
use diting_dom::NodeId;
#[cfg(feature = "screenshot")]
use diting_layout::web_fonts::{
    decode_data_url_font, decode_font_bytes, parse_stretch_range, parse_style_range,
    parse_unicode_ranges, parse_weight_range, resolve_local_font, WebFontFace, WebFontStyle,
};
#[cfg(feature = "screenshot")]
use url::Url;

use super::JsState;

#[cfg(feature = "screenshot")]
#[derive(Debug, Clone)]
pub(crate) struct SyncedFace {
    pub id: u64,
    pub css_key: Option<String>,
    pub family: String,
    pub weight: String,
    pub stretch: String,
    pub style: String,
    pub unicode_range: String,
    pub is_manual: bool,
}

#[derive(Default)]
pub(crate) struct WebFontRegistry {
    #[cfg(feature = "screenshot")]
    decoded: HashMap<u64, Option<Arc<Vec<u8>>>>,
    #[cfg(feature = "screenshot")]
    data_url_cache: HashMap<String, Option<Arc<Vec<u8>>>>,
    #[cfg(feature = "screenshot")]
    data_url_order: VecDeque<String>,
    #[cfg(feature = "screenshot")]
    data_url_bytes: usize,
    #[cfg(feature = "screenshot")]
    per_doc: HashMap<u32, Vec<SyncedFace>>,
}

#[cfg(feature = "screenshot")]
const MAX_FONT_PAYLOAD_BYTES: usize = 16 * 1024 * 1024;
#[cfg(feature = "screenshot")]
const MAX_DECODED_FONTS: usize = 256;
#[cfg(feature = "screenshot")]
const MAX_DECODED_FONT_BYTES: usize = 16 * 1024 * 1024;
#[cfg(feature = "screenshot")]
const MAX_DATA_URL_CACHE: usize = 32;
#[cfg(feature = "screenshot")]
const MAX_DATA_URL_CACHE_BYTES: usize = 8 * 1024 * 1024;
#[cfg(feature = "screenshot")]
const MAX_SYNCED_FACES_PER_DOC: usize = 512;
#[cfg(feature = "screenshot")]
const MAX_FONT_DOCS: usize = 128;

impl WebFontRegistry {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    #[cfg(feature = "screenshot")]
    fn cache_data_url(&mut self, key: String, val: Option<Arc<Vec<u8>>>) {
        let entry_bytes = key
            .len()
            .saturating_add(val.as_ref().map(|b| b.len()).unwrap_or(0));
        if entry_bytes > MAX_DATA_URL_CACHE_BYTES {
            return;
        }
        if let Some(prev) = self.data_url_cache.remove(&key) {
            let prev_bytes = key
                .len()
                .saturating_add(prev.as_ref().map(|b| b.len()).unwrap_or(0));
            self.data_url_bytes = self.data_url_bytes.saturating_sub(prev_bytes);
            if let Some(pos) = self.data_url_order.iter().position(|k| k == &key) {
                self.data_url_order.remove(pos);
            }
        }
        while self.data_url_cache.len() >= MAX_DATA_URL_CACHE
            || self.data_url_bytes.saturating_add(entry_bytes) > MAX_DATA_URL_CACHE_BYTES
        {
            let Some(oldest) = self.data_url_order.pop_front() else {
                break;
            };
            if let Some(removed) = self.data_url_cache.remove(&oldest) {
                let removed_bytes = oldest
                    .len()
                    .saturating_add(removed.as_ref().map(|b| b.len()).unwrap_or(0));
                self.data_url_bytes = self.data_url_bytes.saturating_sub(removed_bytes);
            }
        }
        self.data_url_bytes = self.data_url_bytes.saturating_add(entry_bytes);
        self.data_url_order.push_back(key.clone());
        self.data_url_cache.insert(key, val);
    }

    #[cfg(feature = "screenshot")]
    pub(crate) fn decoded_total_bytes(&self) -> usize {
        self.decoded
            .values()
            .filter_map(|v| v.as_ref())
            .fold(0usize, |acc, b| acc.saturating_add(b.len()))
    }

    #[cfg(feature = "screenshot")]
    pub(crate) fn validate_and_store(&mut self, id: u64, payload: &str) -> bool {
        if payload.len() > MAX_FONT_PAYLOAD_BYTES {
            return false;
        }
        if !self.decoded.contains_key(&id) && self.decoded.len() >= MAX_DECODED_FONTS {
            return false;
        }
        let decoded = if let Some(local_name) = payload.strip_prefix("local:") {
            resolve_local_font(local_name)
        } else if payload.starts_with("data:") {
            decode_data_url_font(payload)
        } else {
            let cleaned: String = payload
                .chars()
                .filter(|c| !c.is_ascii_whitespace())
                .collect();
            base64::engine::general_purpose::STANDARD
                .decode(&cleaned)
                .ok()
                .and_then(|bytes| decode_font_bytes(&bytes))
        };
        if let Some(dec) = decoded {
            let sfnt = dec.sfnt_bytes();
            let add_bytes = sfnt.as_ref().map(|b| b.len()).unwrap_or(0);
            let prev_bytes = self
                .decoded
                .get(&id)
                .and_then(|v| v.as_ref())
                .map(|b| b.len())
                .unwrap_or(0);
            let projected = self
                .decoded_total_bytes()
                .saturating_sub(prev_bytes)
                .saturating_add(add_bytes);
            if projected > MAX_DECODED_FONT_BYTES {
                return false;
            }
            self.decoded.insert(id, sfnt);
            true
        } else {
            false
        }
    }

    #[cfg(not(feature = "screenshot"))]
    pub(crate) fn validate_and_store(&mut self, _id: u64, _payload: &str) -> bool {
        true
    }

    #[cfg(feature = "screenshot")]
    pub(crate) fn sync_doc_faces(&mut self, doc_nid: u32, json: &str) {
        if !self.per_doc.contains_key(&doc_nid) && self.per_doc.len() >= MAX_FONT_DOCS {
            return;
        }
        let Ok(serde_json::Value::Array(arr)) = serde_json::from_str::<serde_json::Value>(json)
        else {
            return;
        };
        let mut faces = Vec::with_capacity(arr.len().min(MAX_SYNCED_FACES_PER_DOC));
        for item in arr.into_iter().take(MAX_SYNCED_FACES_PER_DOC) {
            let Some(obj) = item.as_object() else {
                continue;
            };
            let status = obj.get("status").and_then(|v| v.as_str()).unwrap_or("");
            if status != "loaded" {
                continue;
            }
            let Some(id) = obj.get("id").and_then(|v| v.as_u64()) else {
                continue;
            };
            let css_key = obj
                .get("cssKey")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string());
            let family = obj
                .get("family")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let weight = obj
                .get("weight")
                .and_then(|v| v.as_str())
                .unwrap_or("normal")
                .to_string();
            let stretch = obj
                .get("stretch")
                .and_then(|v| v.as_str())
                .unwrap_or("normal")
                .to_string();
            let style = obj
                .get("style")
                .and_then(|v| v.as_str())
                .unwrap_or("normal")
                .to_string();
            let unicode_range = obj
                .get("unicodeRange")
                .and_then(|v| v.as_str())
                .unwrap_or("U+0-10FFFF")
                .to_string();
            let is_manual = obj
                .get("isManual")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            faces.push(SyncedFace {
                id,
                css_key,
                family,
                weight,
                stretch,
                style,
                unicode_range,
                is_manual,
            });
        }
        self.per_doc.insert(doc_nid, faces);
    }

    #[cfg(not(feature = "screenshot"))]
    pub(crate) fn sync_doc_faces(&mut self, _doc_nid: u32, _json: &str) {}
}

#[cfg(feature = "screenshot")]
use super::layout_run::sheet_base_url as doc_base_url;

#[cfg(feature = "screenshot")]
fn collect_doc_sheets(gs: &JsState, dom: &DomTree, doc_nid: u32) -> Vec<(String, String, String)> {
    let mut out = Vec::new();
    let doc_url = gs.document.url();
    if doc_nid == 0 {
        let base_str = doc_base_url(dom, &doc_url)
            .map(|u| u.to_string())
            .unwrap_or_else(|| doc_url.clone());
        let base_parsed = Url::parse(&base_str).ok();
        if let Ok(els) = dom.query_selector_all("style, link") {
            for el in els {
                let meta = dom.with_node(el, |n| {
                    let tag = n.as_element()?.local.to_ascii_lowercase();
                    if &*tag == "link" && n.get_attribute("disabled").is_some() {
                        return None;
                    }
                    Some((
                        tag,
                        n.get_attribute("rel").map(|v| v.to_ascii_lowercase()),
                        n.get_attribute("href").map(|v| v.to_string()),
                    ))
                });
                let Some((tag, rel, href)) = meta.flatten() else {
                    continue;
                };
                match &*tag {
                    "style" => {
                        let edited = gs
                            .ext_sheets
                            .borrow()
                            .get(&format!("\u{0}style:{}", el.raw()))
                            .and_then(|v| v.strip_prefix('\u{2}'))
                            .map(|s| s.to_string());
                        let body = edited.unwrap_or_else(|| dom.text_content(el));
                        out.push((format!("style:{}", el.raw()), base_str.clone(), body));
                    }
                    "link" => {
                        let is_sheet = rel.as_deref().is_some_and(|r| {
                            let has_sheet = r.split_ascii_whitespace().any(|t| t == "stylesheet");
                            let is_alt = r.split_ascii_whitespace().any(|t| t == "alternate");
                            has_sheet && !is_alt
                        });
                        if !is_sheet {
                            continue;
                        }
                        let Some(href) = href.filter(|h| !h.is_empty()) else {
                            continue;
                        };
                        let abs = base_parsed
                            .as_ref()
                            .and_then(|b| b.join(&href).ok())
                            .map(|u| u.to_string())
                            .unwrap_or(href);
                        let edited = gs
                            .ext_sheets
                            .borrow()
                            .get(&format!("\u{0}link:{}", el.raw()))
                            .and_then(|v| v.strip_prefix('\u{2}'))
                            .map(|s| s.to_string());
                        let body = edited.or_else(|| gs.ext_sheets.borrow().get(&abs).cloned());
                        if let Some(body) = body {
                            out.push((format!("link:{}:{}", el.raw(), abs), abs, body));
                        }
                    }
                    _ => {}
                }
            }
        }
        let adopted = gs.ext_sheets.borrow().get("\u{0}adopted").cloned();
        if let Some(adopted) = adopted {
            if !adopted.is_empty() {
                out.push(("adopted".to_string(), base_str, adopted));
            }
        }
    } else {
        // Pre-order walk of iframe subtree preserving document order.
        let root = NodeId(doc_nid);
        let mut stack: Vec<NodeId> = dom.children(root).into_iter().rev().collect();
        while let Some(cur) = stack.pop() {
            let mut kids = dom.children(cur);
            kids.reverse();
            stack.extend(kids);
            let is_style = dom
                .with_node(cur, |n| {
                    n.as_element()
                        .map(|e| *e.local.to_ascii_lowercase() == *"style")
                })
                .flatten()
                .unwrap_or(false);
            if is_style {
                let body = dom.text_content(cur);
                out.push((format!("style:{}", cur.raw()), doc_url.clone(), body));
            }
        }
    }
    out
}

#[cfg(feature = "screenshot")]
fn resolve_sources(src: &str, base_url: &str) -> (Vec<(&'static str, String)>, String) {
    let base = Url::parse(base_url).ok();
    let parsed = diting_css::parse_font_face_sources(src);
    let mut resolved = Vec::with_capacity(parsed.len());
    let mut sig = String::new();
    for (i, item) in parsed.into_iter().enumerate() {
        if i > 0 {
            sig.push(',');
        }
        match item {
            FontFaceSource::Local(name) => {
                sig.push_str("local:");
                sig.push_str(&name);
                resolved.push(("local", name));
            }
            FontFaceSource::Url(u) => {
                let abs = if u.starts_with("data:")
                    || u.starts_with("blob:")
                    || u.starts_with("http://")
                    || u.starts_with("https://")
                {
                    u
                } else {
                    base.as_ref()
                        .and_then(|b| b.join(&u).ok())
                        .map(|joined| joined.to_string())
                        .unwrap_or(u)
                };
                sig.push_str("url:");
                sig.push_str(&abs);
                resolved.push(("url", abs));
            }
        }
    }
    (resolved, sig)
}

#[cfg(feature = "screenshot")]
pub(crate) fn collect_css_font_face_rules_json(
    gs: &JsState,
    dom: &DomTree,
    doc_nid: u32,
) -> String {
    let sheets = collect_doc_sheets(gs, dom, doc_nid);
    let mut out = Vec::new();
    for (sheet_id, base_url, css_text) in sheets {
        if !css_text.contains("@font-face") && !css_text.contains("@FONT-FACE") {
            let lower = css_text.to_ascii_lowercase();
            if !lower.contains("@font-face") {
                continue;
            }
        }
        let rules = diting_css::parse_font_face_rules(&css_text);
        for (rule_idx, rule) in rules.into_iter().enumerate() {
            let (resolved, sig) = resolve_sources(&rule.src, &base_url);
            let key = format!("{sheet_id}#{rule_idx}|{}|{sig}", rule.family);
            let sources_json: Vec<serde_json::Value> = resolved
                .into_iter()
                .map(|(kind, val)| serde_json::json!([kind, val]))
                .collect();
            let mut obj = serde_json::Map::new();
            obj.insert("key".into(), serde_json::Value::String(key));
            obj.insert("family".into(), serde_json::Value::String(rule.family));
            obj.insert("src".into(), serde_json::Value::String(rule.src));
            obj.insert(
                "baseUrl".into(),
                serde_json::Value::String(base_url.clone()),
            );
            obj.insert("sources".into(), serde_json::Value::Array(sources_json));
            if let Some(v) = rule.style {
                obj.insert("style".into(), serde_json::Value::String(v));
            }
            if let Some(v) = rule.weight {
                obj.insert("weight".into(), serde_json::Value::String(v));
            }
            if let Some(v) = rule.stretch {
                obj.insert("stretch".into(), serde_json::Value::String(v));
            }
            if let Some(v) = rule.unicode_range {
                obj.insert("unicodeRange".into(), serde_json::Value::String(v));
            }
            if let Some(v) = rule.display {
                obj.insert("display".into(), serde_json::Value::String(v));
            }
            if let Some(v) = rule.variant {
                obj.insert("variant".into(), serde_json::Value::String(v));
            }
            if let Some(v) = rule.feature_settings {
                obj.insert("featureSettings".into(), serde_json::Value::String(v));
            }
            if let Some(v) = rule.variation_settings {
                obj.insert("variationSettings".into(), serde_json::Value::String(v));
            }
            if let Some(v) = rule.ascent_override {
                obj.insert("ascentOverride".into(), serde_json::Value::String(v));
            }
            if let Some(v) = rule.descent_override {
                obj.insert("descentOverride".into(), serde_json::Value::String(v));
            }
            if let Some(v) = rule.line_gap_override {
                obj.insert("lineGapOverride".into(), serde_json::Value::String(v));
            }
            if let Some(v) = rule.size_adjust {
                obj.insert("sizeAdjust".into(), serde_json::Value::String(v));
            }
            out.push(serde_json::Value::Object(obj));
        }
    }
    serde_json::Value::Array(out).to_string()
}

#[cfg(not(feature = "screenshot"))]
pub(crate) fn collect_css_font_face_rules_json(
    _gs: &JsState,
    _dom: &DomTree,
    _doc_nid: u32,
) -> String {
    "[]".to_string()
}

#[cfg(feature = "screenshot")]
fn norm_family(fam: &str) -> String {
    fam.trim()
        .trim_matches('"')
        .trim_matches('\'')
        .to_ascii_lowercase()
}

#[cfg(feature = "screenshot")]
#[allow(clippy::too_many_arguments)] // 1:1 field constructor for WebFontFace
fn build_web_font_face(
    family: &str,
    weight: &str,
    stretch: &str,
    style: &str,
    unicode_range: &str,
    bytes: Option<Arc<Vec<u8>>>,
    is_manual: bool,
    order: u64,
) -> WebFontFace {
    WebFontFace {
        family: norm_family(family),
        weight: parse_weight_range(weight).unwrap_or((400.0, 400.0)),
        stretch: parse_stretch_range(stretch).unwrap_or((100.0, 100.0)),
        style: parse_style_range(style).unwrap_or(WebFontStyle::Normal),
        unicode_ranges: {
            let r = parse_unicode_ranges(unicode_range);
            if r.is_empty() {
                vec![(0, 0x10_FFFF)]
            } else {
                r
            }
        },
        bytes,
        is_manual,
        order,
    }
}

/// Build the active `WebFontFace` list for a document layout solve.
///
/// CSS `@font-face` rules stay in exact stylesheet order (whether loaded via
/// `document.fonts` or decoded directly from pure-CSS `data:` URLs without
/// ever accessing `document.fonts`), followed by manually added `FontFace`
/// entries in `FontFaceSet` insertion order.
#[cfg(feature = "screenshot")]
pub(crate) fn active_faces_for_layout(
    gs: &JsState,
    dom: &DomTree,
    doc_nid: u32,
) -> Vec<WebFontFace> {
    let sheets = collect_doc_sheets(gs, dom, doc_nid);
    let mut reg = gs.web_fonts.borrow_mut();

    let synced_doc = reg.per_doc.get(&doc_nid).cloned().unwrap_or_default();
    let mut synced_css_by_key: HashMap<String, SyncedFace> = HashMap::new();
    let mut manual_faces: Vec<SyncedFace> = Vec::new();
    for sf in synced_doc {
        if sf.is_manual {
            manual_faces.push(sf);
        } else if let Some(k) = sf.css_key.clone() {
            synced_css_by_key.insert(k, sf);
        }
    }

    let mut active = Vec::new();
    let mut order_counter = 0u64;

    for (sheet_id, base_url, css_text) in sheets {
        if !css_text.to_ascii_lowercase().contains("@font-face") {
            continue;
        }
        let rules = diting_css::parse_font_face_rules(&css_text);
        for (rule_idx, rule) in rules.into_iter().enumerate() {
            let (resolved, sig) = resolve_sources(&rule.src, &base_url);
            let key = format!("{sheet_id}#{rule_idx}|{}|{sig}", rule.family);
            let cur_order = order_counter;
            order_counter += 1;

            if let Some(sf) = synced_css_by_key.get(&key) {
                if let Some(bytes_opt) = reg.decoded.get(&sf.id) {
                    active.push(build_web_font_face(
                        &sf.family,
                        &sf.weight,
                        &sf.stretch,
                        &sf.style,
                        &sf.unicode_range,
                        bytes_opt.clone(),
                        false,
                        cur_order,
                    ));
                }
                continue;
            }

            // Pure-CSS `data:` URL auto-decode (used when page never reads
            // `document.fonts`, e.g. `run_css_font_order_contract`).
            let mut found_data: Option<Option<Arc<Vec<u8>>>> = None;
            for (kind, val) in resolved {
                if kind == "url" && val.starts_with("data:") {
                    if val.len() > MAX_FONT_PAYLOAD_BYTES {
                        continue;
                    }
                    if let Some(cached) = reg.data_url_cache.get(&val) {
                        if cached.is_some() {
                            found_data = Some(cached.clone());
                            break;
                        }
                    } else if let Some(dec) = decode_data_url_font(&val) {
                        let b = dec.sfnt_bytes();
                        if val.len() <= 2 * 1024 * 1024 {
                            reg.cache_data_url(val, b.clone());
                        }
                        found_data = Some(b);
                        break;
                    } else if val.len() <= 4096 {
                        reg.cache_data_url(val, None);
                    }
                }
            }
            if let Some(bytes_opt) = found_data {
                active.push(build_web_font_face(
                    &rule.family,
                    rule.weight.as_deref().unwrap_or("normal"),
                    rule.stretch.as_deref().unwrap_or("normal"),
                    rule.style.as_deref().unwrap_or("normal"),
                    rule.unicode_range.as_deref().unwrap_or("U+0-10FFFF"),
                    bytes_opt,
                    false,
                    cur_order,
                ));
            }
        }
    }

    for sf in manual_faces {
        if let Some(bytes_opt) = reg.decoded.get(&sf.id) {
            let cur_order = order_counter;
            order_counter += 1;
            active.push(build_web_font_face(
                &sf.family,
                &sf.weight,
                &sf.stretch,
                &sf.style,
                &sf.unicode_range,
                bytes_opt.clone(),
                true,
                cur_order,
            ));
        }
    }

    active
}

#[cfg(feature = "screenshot")]
pub(crate) fn with_doc_web_fonts<R>(
    gs: &JsState,
    dom: &DomTree,
    doc_nid: u32,
    f: impl FnOnce() -> R,
) -> R {
    let active = active_faces_for_layout(gs, dom, doc_nid);
    diting_layout::web_fonts::with_web_fonts(&active, f)
}

pub(crate) fn handle_font_dom_cmd(
    gs: &JsState,
    dom: &DomTree,
    cmd: &str,
    arg1: &str,
    arg2: &str,
) -> Option<String> {
    match cmd {
        "font_validate" => {
            let id = arg1.parse::<u64>().unwrap_or(0);
            let ok = gs.web_fonts.borrow_mut().validate_and_store(id, arg2);
            Some(if ok {
                "ok".to_string()
            } else {
                "err".to_string()
            })
        }
        "font_sync" => {
            let doc_nid = arg1.parse::<u32>().unwrap_or(0);
            gs.web_fonts.borrow_mut().sync_doc_faces(doc_nid, arg2);
            #[cfg(feature = "screenshot")]
            {
                if doc_nid == 0 {
                    gs.drop_layout();
                } else {
                    gs.drop_iframe_layout();
                }
            }
            Some("ok".to_string())
        }
        "font_css_rules" => {
            let doc_nid = arg1.parse::<u32>().unwrap_or(0);
            Some(collect_css_font_face_rules_json(gs, dom, doc_nid))
        }
        _ => None,
    }
}

#[cfg(all(test, feature = "screenshot"))]
mod tests {
    use super::*;

    #[test]
    fn data_url_cache_enforces_entry_and_byte_caps() {
        let mut reg = WebFontRegistry::new();
        // Entry cap: 32 entries max with FIFO eviction.
        for i in 0..(MAX_DATA_URL_CACHE + 10) {
            reg.cache_data_url(
                format!("data:font/ttf;base64,k{i}"),
                Some(Arc::new(vec![0u8; 64])),
            );
        }
        assert_eq!(reg.data_url_cache.len(), MAX_DATA_URL_CACHE);
        assert_eq!(reg.data_url_order.len(), MAX_DATA_URL_CACHE);
        assert!(
            !reg.data_url_cache.contains_key("data:font/ttf;base64,k0"),
            "oldest entry must be evicted"
        );

        // Byte cap: 8 MiB total across keys + decoded SFNT payloads.
        let mut reg = WebFontRegistry::new();
        let big = Arc::new(vec![1u8; 3 * 1024 * 1024]);
        for i in 0..5 {
            reg.cache_data_url(
                format!("data:font/ttf;base64,big{i}"),
                Some(Arc::clone(&big)),
            );
        }
        assert!(
            reg.data_url_bytes <= MAX_DATA_URL_CACHE_BYTES,
            "byte cap must hold: {} <= {}",
            reg.data_url_bytes,
            MAX_DATA_URL_CACHE_BYTES
        );
        assert_eq!(reg.data_url_cache.len(), 2);
        assert!(reg.data_url_cache.contains_key("data:font/ttf;base64,big3"));
        assert!(reg.data_url_cache.contains_key("data:font/ttf;base64,big4"));
    }
}
