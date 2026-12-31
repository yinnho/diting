//! Web Font (`@font-face` / `FontFace` / `FontFaceSet`) bridge in `diting_js`.
//!
//! Validates decoded font payloads (`local(...)`, `data:` URLs, or base64 SFNT /
//! WOFF2 / WOFF1 buffers), reflects live CSS `@font-face` rules with stylesheet
//! base-URL resolution, and feeds the active per-document `WebFontFace` list
//! into `diting_layout::web_fonts::with_web_fonts` during layout solves.

#[cfg(feature = "screenshot")]
use std::borrow::Cow;
#[cfg(feature = "screenshot")]
use std::collections::{HashMap, VecDeque};
#[cfg(feature = "screenshot")]
use std::hash::{Hash, Hasher};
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
    WebFontFace, WebFontStyle, decode_data_url_font, decode_font_bytes, parse_stretch_range,
    parse_style_range, parse_unicode_ranges, parse_weight_range, resolve_local_font,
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

#[cfg(feature = "screenshot")]
#[derive(Debug, Clone)]
struct ParsedSheetFontFace {
    rule: diting_css::CssFontFaceRule,
    resolved: Vec<(&'static str, String)>,
    sig: String,
}

#[cfg(feature = "screenshot")]
type SheetFontCacheKey = (u64, usize, u64);

#[cfg(feature = "screenshot")]
struct CachedLayoutFaces {
    last_hint: Option<u64>,
    font_sheets_hash: u64,
    sync_gen: u64,
    faces: Arc<Vec<WebFontFace>>,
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
    /// Monotonic generation bumped on `validate_and_store` / `sync_doc_faces`
    /// so memoized layout `WebFontFace` lists invalidate immediately on
    /// dynamic `document.fonts.add` / `FontFace.load` changes.
    #[cfg(feature = "screenshot")]
    sync_gen: u64,
    /// Per-stylesheet parsed `@font-face` cache keyed by
    /// `(css_content_hash, css_len, base_url_hash)`. Even sheets with no
    /// `@font-face` rules cache an empty `Arc` so multi-MB stylesheets are not
    /// re-scanned on repeated layouts.
    #[cfg(feature = "screenshot")]
    sheet_rules_cache: HashMap<SheetFontCacheKey, Arc<Vec<ParsedSheetFontFace>>>,
    #[cfg(feature = "screenshot")]
    sheet_rules_order: VecDeque<SheetFontCacheKey>,
    /// Per-document memoized active `WebFontFace` list keyed by `doc_nid`.
    #[cfg(feature = "screenshot")]
    layout_faces_cache: HashMap<u32, CachedLayoutFaces>,
    /// Last validated `(dom_epoch, layout_rev, hint_key)` for `doc_nid == 0`
    /// so lazy paint upgrades hit `layout_faces_cache` in O(1).
    #[cfg(feature = "screenshot")]
    last_doc0_hint: Option<(u64, u64, u64)>,
    #[cfg(all(test, feature = "screenshot"))]
    pub(crate) sheet_parse_misses: u64,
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
#[cfg(feature = "screenshot")]
const MAX_SHEET_RULES_CACHE: usize = 1024;

impl WebFontRegistry {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    #[cfg(feature = "screenshot")]
    pub(crate) fn clear_parse_caches(&mut self) {
        self.sheet_rules_cache.clear();
        self.sheet_rules_cache.shrink_to_fit();
        self.sheet_rules_order.clear();
        self.sheet_rules_order.shrink_to_fit();
        self.layout_faces_cache.clear();
        self.layout_faces_cache.shrink_to_fit();
        self.last_doc0_hint = None;
    }

    #[cfg(feature = "screenshot")]
    pub(crate) fn has_parse_caches(&self) -> bool {
        !self.sheet_rules_cache.is_empty() || !self.layout_faces_cache.is_empty()
    }

    /// Purge per-document font registrations, unreferenced decoded SFNT bytes,
    /// and excess cross-suite font parse/data-URL caches when an iframe unloads.
    #[cfg(feature = "screenshot")]
    pub(crate) fn purge_iframe_doc(&mut self, old_root_nid: u32) {
        const TRIM_SHEET_RULES: usize = 64;
        const TRIM_DATA_URL_BYTES: usize = 2 * 1024 * 1024;
        if old_root_nid != 0 {
            self.layout_faces_cache.remove(&old_root_nid);
            if let Some(removed) = self.per_doc.remove(&old_root_nid) {
                for sf in removed {
                    let still_used = self
                        .per_doc
                        .values()
                        .any(|faces| faces.iter().any(|f| f.id == sf.id));
                    if !still_used {
                        self.decoded.remove(&sf.id);
                    }
                }
                self.sync_gen = self.sync_gen.wrapping_add(1);
            }
        }
        while self.sheet_rules_cache.len() > TRIM_SHEET_RULES {
            let Some(oldest) = self.sheet_rules_order.pop_front() else {
                self.sheet_rules_cache.clear();
                break;
            };
            self.sheet_rules_cache.remove(&oldest);
        }
        while self.data_url_bytes > TRIM_DATA_URL_BYTES {
            let Some(oldest) = self.data_url_order.pop_front() else {
                self.data_url_cache.clear();
                self.data_url_bytes = 0;
                break;
            };
            if let Some(removed) = self.data_url_cache.remove(&oldest) {
                let bytes = oldest
                    .len()
                    .saturating_add(removed.as_ref().map(|b| b.len()).unwrap_or(0));
                self.data_url_bytes = self.data_url_bytes.saturating_sub(bytes);
            }
        }
    }

    #[cfg(feature = "screenshot")]
    pub(crate) fn record_doc0_hint(&mut self, epoch: u64, layout_rev: u64, hint_key: Option<u64>) {
        self.last_doc0_hint = hint_key.map(|k| (epoch, layout_rev, k));
    }

    #[cfg(feature = "screenshot")]
    pub(crate) fn doc0_hint_for(&self, epoch: u64, layout_rev: u64) -> Option<u64> {
        self.last_doc0_hint
            .and_then(|(e, r, k)| (e == epoch && r == layout_rev).then_some(k))
    }

    #[cfg(feature = "screenshot")]
    fn parse_sheet_cached(
        &mut self,
        css_text: &str,
        css_hash: u64,
        base_url: &str,
        base_hash: u64,
    ) -> Arc<Vec<ParsedSheetFontFace>> {
        let key: SheetFontCacheKey = (css_hash, css_text.len(), base_hash);
        if let Some(hit) = self.sheet_rules_cache.get(&key) {
            return Arc::clone(hit);
        }
        #[cfg(test)]
        {
            self.sheet_parse_misses = self.sheet_parse_misses.saturating_add(1);
        }
        let parsed = if contains_font_face_ci(css_text) {
            let rules = diting_css::parse_font_face_rules(css_text);
            let mut entries = Vec::with_capacity(rules.len());
            for rule in rules {
                let (resolved, sig) = resolve_sources(&rule.src, base_url);
                entries.push(ParsedSheetFontFace {
                    rule,
                    resolved,
                    sig,
                });
            }
            Arc::new(entries)
        } else {
            Arc::new(Vec::new())
        };
        if self.sheet_rules_cache.len() >= MAX_SHEET_RULES_CACHE
            && let Some(oldest) = self.sheet_rules_order.pop_front()
        {
            self.sheet_rules_cache.remove(&oldest);
        }
        self.sheet_rules_order.push_back(key);
        self.sheet_rules_cache.insert(key, Arc::clone(&parsed));
        parsed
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
            self.sync_gen = self.sync_gen.wrapping_add(1);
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
    pub(crate) fn sync_doc_faces(
        &mut self,
        doc_nid: u32,
        incoming: Vec<diting_webidl::layout_host::DomSyncedFontFace>,
    ) {
        if !self.per_doc.contains_key(&doc_nid) && self.per_doc.len() >= MAX_FONT_DOCS {
            return;
        }
        let faces: Vec<SyncedFace> = incoming
            .into_iter()
            .take(MAX_SYNCED_FACES_PER_DOC)
            .map(|f| SyncedFace {
                id: f.id,
                css_key: f.css_key.filter(|s| !s.is_empty()),
                family: f.family,
                weight: f.weight,
                stretch: f.stretch,
                style: f.style,
                unicode_range: f.unicode_range,
                is_manual: f.is_manual,
            })
            .collect();
        self.per_doc.insert(doc_nid, faces);
        self.sync_gen = self.sync_gen.wrapping_add(1);
    }

    #[cfg(not(feature = "screenshot"))]
    pub(crate) fn sync_doc_faces(
        &mut self,
        _doc_nid: u32,
        _incoming: Vec<diting_webidl::layout_host::DomSyncedFontFace>,
    ) {
    }
}

#[cfg(feature = "screenshot")]
use super::layout_run::sheet_base_url as doc_base_url;

#[cfg(feature = "screenshot")]
#[inline]
fn hash_str(s: &str) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    s.hash(&mut h);
    h.finish()
}

/// Zero-allocation ASCII case-insensitive check for `"@font-face"`.
#[cfg(feature = "screenshot")]
#[inline]
fn contains_font_face_ci(css: &str) -> bool {
    let bytes = css.as_bytes();
    let mut i = 0usize;
    while i + 10 <= bytes.len() {
        let Some(rel) = bytes[i..].iter().position(|&b| b == b'@') else {
            return false;
        };
        let pos = i + rel;
        if pos + 10 <= bytes.len() && bytes[pos..pos + 10].eq_ignore_ascii_case(b"@font-face") {
            return true;
        }
        i = pos + 1;
    }
    false
}

#[cfg(feature = "screenshot")]
fn contains_font_keyword_ci(css: &str) -> bool {
    let bytes = css.as_bytes();
    let mut i = 0usize;
    while i + 4 <= bytes.len() {
        let Some(rel) = bytes[i..].iter().position(|&b| b == b'f' || b == b'F') else {
            return false;
        };
        let pos = i + rel;
        if pos + 4 <= bytes.len() && bytes[pos..pos + 4].eq_ignore_ascii_case(b"font") {
            return true;
        }
        i = pos + 1;
    }
    false
}

#[cfg(feature = "screenshot")]
#[inline]
fn style_text_cow<'d>(
    view: &'d diting_dom::DomReadView<'_>,
    dom: &DomTree,
    el: NodeId,
) -> Cow<'d, str> {
    let Some(node) = view.get(el) else {
        return Cow::Borrowed("");
    };
    let Some(first) = node.first_child else {
        return Cow::Borrowed("");
    };
    if node.last_child == Some(first)
        && let Some(cn) = view.get(first)
        && let diting_dom::NodeData::Text { contents } = &cn.data
    {
        return Cow::Borrowed(contents.as_str());
    }
    Cow::Owned(dom.text_content(el))
}

#[cfg(feature = "screenshot")]
fn collect_doc_sheets<'a>(
    gs: &JsState,
    dom: &DomTree,
    doc_nid: u32,
    base_url_hint: &str,
    ext: &'a HashMap<String, String>,
) -> Vec<(String, String, Cow<'a, str>, bool)> {
    collect_doc_sheets_inner(gs, dom, doc_nid, base_url_hint, ext, false)
}

#[cfg(feature = "screenshot")]
fn collect_doc_sheets_inner<'a>(
    gs: &JsState,
    dom: &DomTree,
    doc_nid: u32,
    base_url_hint: &str,
    ext: &'a HashMap<String, String>,
    only_font_face: bool,
) -> Vec<(String, String, Cow<'a, str>, bool)> {
    let mut out = Vec::new();
    let doc_url = gs.document.url();
    if doc_nid == 0 {
        let base_str = doc_base_url(dom, &doc_url)
            .map(|u| u.to_string())
            .unwrap_or_else(|| doc_url.clone());
        let base_parsed = Url::parse(&base_str).ok();
        let els = super::layout_run::sheet_cache::collect_style_and_link_elements(dom);
        let view = dom.read_view();
        for el in els {
            let Some(n) = view.get(el) else { continue };
            let Some(tag_el) = n.as_element() else {
                continue;
            };
            let local = tag_el.local.as_str();
            if local.eq_ignore_ascii_case("style") {
                let edited = ext
                    .get(&format!("\u{0}style:{}", el.raw()))
                    .and_then(|v| v.strip_prefix('\u{2}'));
                let body = match edited {
                    Some(ed) => {
                        if only_font_face && !contains_font_face_ci(ed) {
                            continue;
                        }
                        Cow::Borrowed(ed)
                    }
                    None => match ext.get(&format!("\u{0}style_imp:{}", el.raw())) {
                        Some(exp) => {
                            if only_font_face && !contains_font_face_ci(exp) {
                                continue;
                            }
                            Cow::Borrowed(exp.as_str())
                        }
                        None => {
                            let txt = style_text_cow(&view, dom, el);
                            if only_font_face && !contains_font_face_ci(&txt) {
                                continue;
                            }
                            Cow::Owned(txt.into_owned())
                        }
                    },
                };
                out.push((format!("style:{}", el.raw()), base_str.clone(), body, true));
            } else if local.eq_ignore_ascii_case("link")
                && n.get_attribute("disabled").is_none()
                && let Some(rel) = n.get_attribute("rel")
                && rel
                    .split_ascii_whitespace()
                    .any(|t| t.eq_ignore_ascii_case("stylesheet"))
                && !rel
                    .split_ascii_whitespace()
                    .any(|t| t.eq_ignore_ascii_case("alternate"))
                && let Some(href) = n.get_attribute("href")
                && !href.is_empty()
            {
                let abs = base_parsed
                    .as_ref()
                    .and_then(|b| b.join(href).ok())
                    .map(|u| u.to_string())
                    .unwrap_or_else(|| href.to_string());
                let edited = ext
                    .get(&format!("\u{0}link:{}", el.raw()))
                    .and_then(|v| v.strip_prefix('\u{2}'));
                let body = edited
                    .or_else(|| ext.get(&format!("\u{0}expanded:{abs}")).map(String::as_str))
                    .or_else(|| ext.get(&abs).map(String::as_str));
                if let Some(body) = body {
                    if only_font_face && !contains_font_face_ci(body) {
                        continue;
                    }
                    let origin_clean = !ext.contains_key(&format!("\u{0}dirty_sheet:{abs}"));
                    out.push((
                        format!("link:{}:{}", el.raw(), abs),
                        abs,
                        Cow::Borrowed(body),
                        origin_clean,
                    ));
                }
            }
        }
        if let Some(adopted) = ext.get("\u{0}adopted")
            && !adopted.is_empty()
            && (!only_font_face || contains_font_face_ci(adopted))
        {
            out.push((
                "adopted".to_string(),
                base_str,
                Cow::Borrowed(adopted.as_str()),
                true,
            ));
        }
    } else {
        // Cached pre-order `<style>` / `<link>` scan of iframe subtree (zero per-node Vec allocs).
        let eff_url = if !base_url_hint.is_empty() {
            base_url_hint
        } else {
            &doc_url
        };
        let base_parsed = Url::parse(eff_url).ok();
        super::layout_run::sheet_cache::with_iframe_sheet_refs(dom, NodeId(doc_nid), |refs| {
            let view = dom.read_view();
            for entry in refs {
                match entry {
                    super::layout_run::sheet_cache::IframeSheetRef::Style(cur) => {
                        let txt = style_text_cow(&view, dom, *cur);
                        if only_font_face && !contains_font_face_ci(&txt) {
                            continue;
                        }
                        out.push((
                            format!("style:{}", cur.raw()),
                            eff_url.to_string(),
                            Cow::Owned(txt.into_owned()),
                            true,
                        ));
                    }
                    super::layout_run::sheet_cache::IframeSheetRef::Link(cur, href) => {
                        let abs = base_parsed
                            .as_ref()
                            .and_then(|b| b.join(href).ok())
                            .map(|u| u.to_string())
                            .unwrap_or_else(|| href.clone());
                        let body = ext
                            .get(&format!("\u{0}expanded:{abs}"))
                            .or_else(|| ext.get(&abs))
                            .map(String::as_str);
                        if let Some(body) = body {
                            if only_font_face && !contains_font_face_ci(body) {
                                continue;
                            }
                            let origin_clean =
                                !ext.contains_key(&format!("\u{0}dirty_sheet:{abs}"));
                            out.push((
                                format!("link:{}:{}", cur.raw(), abs),
                                abs,
                                Cow::Borrowed(body),
                                origin_clean,
                            ));
                        }
                    }
                }
            }
        });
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
pub(crate) fn collect_css_font_face_rules_typed(
    gs: &JsState,
    dom: &DomTree,
    doc_nid: u32,
    base_url_hint: &str,
) -> Vec<diting_webidl::layout_host::DomFontCssRule> {
    let ext = gs.ext_sheets.borrow();
    let sheets = collect_doc_sheets(gs, dom, doc_nid, base_url_hint, &ext);
    let mut reg = gs.web_fonts.borrow_mut();
    let mut out = Vec::new();
    for (sheet_id, base_url, css_text, origin_clean) in sheets {
        let css_hash = hash_str(&css_text);
        let base_hash = hash_str(&base_url);
        let parsed = reg.parse_sheet_cached(&css_text, css_hash, &base_url, base_hash);
        for (rule_idx, entry) in parsed.iter().enumerate() {
            let rule = &entry.rule;
            let key = format!("{sheet_id}#{rule_idx}|{}|{}", rule.family, entry.sig);
            let sources = entry
                .resolved
                .iter()
                .map(|(kind, val)| ((*kind).to_string(), val.clone()))
                .collect();
            let mut descriptors = Vec::new();
            let mut push_opt = |name: &'static str, v: &Option<String>| {
                if let Some(s) = v {
                    descriptors.push((name, s.clone()));
                }
            };
            push_opt("style", &rule.style);
            push_opt("weight", &rule.weight);
            push_opt("stretch", &rule.stretch);
            push_opt("unicodeRange", &rule.unicode_range);
            push_opt("display", &rule.display);
            push_opt("variant", &rule.variant);
            push_opt("featureSettings", &rule.feature_settings);
            push_opt("variationSettings", &rule.variation_settings);
            push_opt("ascentOverride", &rule.ascent_override);
            push_opt("descentOverride", &rule.descent_override);
            push_opt("lineGapOverride", &rule.line_gap_override);
            push_opt("sizeAdjust", &rule.size_adjust);
            out.push(diting_webidl::layout_host::DomFontCssRule {
                key,
                family: rule.family.clone(),
                base_url: base_url.clone(),
                sources,
                descriptors,
                origin_clean,
            });
        }
    }
    out
}

#[cfg(not(feature = "screenshot"))]
pub(crate) fn collect_css_font_face_rules_typed(
    _gs: &JsState,
    _dom: &DomTree,
    _doc_nid: u32,
    _base_url_hint: &str,
) -> Vec<diting_webidl::layout_host::DomFontCssRule> {
    Vec::new()
}

#[cfg(feature = "screenshot")]
fn subtree_has_non_empty_text(dom: &DomTree, root: NodeId) -> bool {
    let mut stack = vec![root];
    let mut visited = 0usize;
    while let Some(nid) = stack.pop() {
        visited += 1;
        if visited > 4096 {
            return true;
        }
        let found = dom
            .with_node(nid, |n| {
                if let Some(txt) = n.text_content_of_text_node() {
                    return Some(!txt.is_empty());
                }
                if let Some(el) = n.as_element() {
                    let tag = el.local.as_str();
                    if tag.eq_ignore_ascii_case("input") || tag.eq_ignore_ascii_case("textarea") {
                        return Some(true);
                    }
                    if ["style", "script", "head", "template", "noscript"]
                        .iter()
                        .any(|t| tag.eq_ignore_ascii_case(t))
                    {
                        return Some(false);
                    }
                }
                None
            })
            .flatten();
        match found {
            Some(true) => return true,
            Some(false) => continue,
            None => {
                for ch in dom.children(nid) {
                    stack.push(ch);
                }
            }
        }
    }
    false
}

#[cfg(feature = "screenshot")]
fn match_declared_families_in_value(
    val: &str,
    declared: &std::collections::HashSet<String>,
    out: &mut std::collections::HashSet<String>,
) {
    let clean = val.split('!').next().unwrap_or(val);
    for part in clean.split(',') {
        let fam = norm_family(part);
        if declared.contains(&fam) {
            out.insert(fam);
        }
    }
}

#[cfg(feature = "screenshot")]
fn scan_decl_block_for_families(
    decls: &str,
    declared: &std::collections::HashSet<String>,
    out: &mut std::collections::HashSet<String>,
) {
    for decl in decls.split(';') {
        let Some((raw_prop, raw_val)) = decl.split_once(':') else {
            continue;
        };
        let prop = raw_prop.trim();
        if prop.eq_ignore_ascii_case("font-family") {
            match_declared_families_in_value(raw_val, declared, out);
        } else if prop.eq_ignore_ascii_case("font") {
            // `font` shorthand ends with `<size>[/<line-height>] <family-list>`.
            let mut seen_size = false;
            let mut rest = raw_val.trim();
            while let Some((tok, tail)) = rest.split_once(|c: char| c.is_ascii_whitespace()) {
                let t = tok.trim();
                if t.bytes().any(|b| b.is_ascii_digit())
                    || matches!(
                        t.to_ascii_lowercase().as_str(),
                        "xx-small"
                            | "x-small"
                            | "small"
                            | "medium"
                            | "large"
                            | "x-large"
                            | "xx-large"
                            | "larger"
                            | "smaller"
                    )
                {
                    seen_size = true;
                    match_declared_families_in_value(tail, declared, out);
                    break;
                }
                rest = tail.trim_start();
            }
            if !seen_size {
                match_declared_families_in_value(raw_val, declared, out);
            }
        }
    }
}

/// Strip `@font-face { ... }` blocks from CSS text so style-rule scanning
/// inspects only element-targeting rules (not `@font-face` declarations).
#[cfg(feature = "screenshot")]
fn strip_font_face_blocks<'a>(css: &'a str) -> Cow<'a, str> {
    if !contains_font_face_ci(css) {
        return Cow::Borrowed(css);
    }
    let bytes = css.as_bytes();
    let mut out = String::with_capacity(css.len());
    let mut chunk_start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        let Some(rel) = bytes[i..].iter().position(|&b| b == b'@') else {
            break;
        };
        let pos = i + rel;
        if pos + 10 <= bytes.len() && bytes[pos..pos + 10].eq_ignore_ascii_case(b"@font-face") {
            out.push_str(&css[chunk_start..pos]);
            let mut j = pos + 10;
            while j < bytes.len() && bytes[j] != b'{' {
                j += 1;
            }
            if j < bytes.len() {
                let mut depth = 0usize;
                while j < bytes.len() {
                    if bytes[j] == b'{' {
                        depth += 1;
                    } else if bytes[j] == b'}' {
                        depth = depth.saturating_sub(1);
                        if depth == 0 {
                            j += 1;
                            break;
                        }
                    }
                    j += 1;
                }
            }
            chunk_start = j;
            i = j;
        } else {
            i = pos + 1;
        }
    }
    if chunk_start < css.len() {
        out.push_str(&css[chunk_start..]);
    }
    Cow::Owned(out)
}

/// Return lowercased `@font-face` family names that are actually referenced by
/// connected text-bearing elements in `doc_nid` (CSS Fonts 4 §4.4 demand-loading).
#[cfg(feature = "screenshot")]
pub(crate) fn collect_used_font_families(
    gs: &JsState,
    dom: &DomTree,
    doc_nid: u32,
    base_url_hint: &str,
) -> Vec<String> {
    let rules = collect_css_font_face_rules_typed(gs, dom, doc_nid, base_url_hint);
    if rules.is_empty() {
        return Vec::new();
    }
    let declared: std::collections::HashSet<String> =
        rules.iter().map(|r| norm_family(&r.family)).collect();
    let mut used: std::collections::HashSet<String> = std::collections::HashSet::new();

    let root = if doc_nid == 0 {
        dom.document()
    } else {
        NodeId(doc_nid)
    };

    // 1. Inline `style="..."` declarations on connected elements with text.
    let mut stack: Vec<NodeId> = dom.children(root).into_iter().rev().collect();
    let mut visited = 0usize;
    while let Some(nid) = stack.pop() {
        visited += 1;
        if visited > 8192 {
            break;
        }
        let info = dom.with_node(nid, |n| {
            let el = n.as_element()?;
            let tag = el.local.as_str();
            if tag.eq_ignore_ascii_case("head")
                || tag.eq_ignore_ascii_case("style")
                || tag.eq_ignore_ascii_case("script")
                || tag.eq_ignore_ascii_case("template")
                || tag.eq_ignore_ascii_case("noscript")
            {
                return Some((true, None, None));
            }
            Some((
                false,
                n.get_attribute("style").map(str::to_string),
                n.get_attribute("font-family").map(str::to_string),
            ))
        });
        let Some(Some((skip, style_attr, ff_attr))) = info else {
            continue;
        };
        if skip {
            continue;
        }
        if let Some(style_s) = style_attr {
            let mut local_hits = std::collections::HashSet::new();
            scan_decl_block_for_families(&style_s, &declared, &mut local_hits);
            if !local_hits.is_empty() && subtree_has_non_empty_text(dom, nid) {
                used.extend(local_hits);
            }
        }
        if let Some(ff_s) = ff_attr {
            let mut local_hits = std::collections::HashSet::new();
            for fam in ff_s.split(',') {
                let norm = norm_family(fam);
                if declared.contains(&norm) {
                    local_hits.insert(norm);
                }
            }
            if !local_hits.is_empty() && subtree_has_non_empty_text(dom, nid) {
                used.extend(local_hits);
            }
        }
        let mut kids = dom.children(nid);
        kids.reverse();
        stack.extend(kids);
    }

    // 2. Stylesheet rules referencing declared `@font-face` families whose
    //    selector matches at least one connected text-bearing element.
    if used.len() < declared.len() {
        let ext = gs.ext_sheets.borrow();
        let sheets = collect_doc_sheets(gs, dom, doc_nid, base_url_hint, &ext);
        for (_, _, css_text, _) in sheets {
            if !contains_font_keyword_ci(&css_text) {
                continue;
            }
            let stripped = strip_font_face_blocks(&css_text);
            let mut rest = stripped.as_ref();
            while let Some((head, after_open)) = rest.split_once('{') {
                let Some((body, tail)) = after_open.split_once('}') else {
                    break;
                };
                rest = tail;
                let mut rule_hits = std::collections::HashSet::new();
                scan_decl_block_for_families(body, &declared, &mut rule_hits);
                if rule_hits.is_empty() {
                    continue;
                }
                let sel = head.rsplit(';').next().unwrap_or(head).trim();
                if sel.is_empty() || sel.starts_with('@') {
                    continue;
                }
                let matched = if doc_nid == 0 {
                    dom.query_selector_all(sel).unwrap_or_default()
                } else {
                    dom.query_selector_all_from(root, sel).unwrap_or_default()
                };
                if matched
                    .into_iter()
                    .any(|nid| subtree_has_non_empty_text(dom, nid))
                {
                    used.extend(rule_hits);
                    if used.len() >= declared.len() {
                        break;
                    }
                }
            }
            if used.len() >= declared.len() {
                break;
            }
        }
    }

    used.into_iter().collect()
}

#[cfg(not(feature = "screenshot"))]
pub(crate) fn collect_used_font_families(
    _gs: &JsState,
    _dom: &DomTree,
    _doc_nid: u32,
    _base_url_hint: &str,
) -> Vec<String> {
    Vec::new()
}

#[cfg(feature = "screenshot")]
fn extract_decl_urls(val: &str) -> Vec<String> {
    let mut out = Vec::new();
    let bytes = val.as_bytes();
    let mut i = 0usize;
    while i + 4 < bytes.len() && out.len() < 8 {
        if bytes[i..i + 4].eq_ignore_ascii_case(b"url(")
            && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric())
        {
            i += 4;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i >= bytes.len() {
                break;
            }
            let q = if matches!(bytes[i], b'"' | b'\'') {
                let c = bytes[i];
                i += 1;
                Some(c)
            } else {
                None
            };
            let start = i;
            while i < bytes.len() {
                if let Some(qc) = q {
                    if bytes[i] == qc {
                        break;
                    }
                } else if bytes[i] == b')' || bytes[i].is_ascii_whitespace() {
                    break;
                }
                i += 1;
            }
            let raw = val[start..i].trim();
            if !raw.is_empty()
                && !raw.starts_with('#')
                && !raw
                    .get(..5)
                    .is_some_and(|p| p.eq_ignore_ascii_case("data:"))
                && !raw
                    .get(..5)
                    .is_some_and(|p| p.eq_ignore_ascii_case("blob:"))
            {
                out.push(raw.to_string());
            }
        }
        i += 1;
    }
    out
}

/// Collect matched CSS image (`list-style-image`, `background-image`) and
/// external SVG (`clip-path`, `filter`, `backdrop-filter`, `fill`, `stroke`,
/// `marker-*`) resource URLs for `doc_nid`, carrying each declaring stylesheet's
/// `origin_clean` flag (CSSOM §6.4.1 / RT2 §4.3).
#[cfg(feature = "screenshot")]
pub(crate) fn collect_css_demand_resources(
    gs: &JsState,
    dom: &DomTree,
    doc_nid: u32,
) -> Vec<(String, bool, bool)> {
    let root = if doc_nid == 0 {
        dom.document()
    } else {
        NodeId(doc_nid)
    };
    let ext = gs.ext_sheets.borrow();
    let sheets = collect_doc_sheets(gs, dom, doc_nid, "", &ext);
    let mut out: Vec<(String, bool, bool)> = Vec::new();
    let mut seen: HashMap<(String, bool), usize> = HashMap::new();
    for (_, base_url, css_text, origin_clean) in sheets {
        if !css_text.contains("url(") && !css_text.contains("URL(") {
            continue;
        }
        let base_parsed = Url::parse(&base_url).ok();
        let stripped = strip_font_face_blocks(&css_text);
        let cleaned: Cow<'_, str> = if stripped.contains("/*") {
            Cow::Owned(diting_css::strip_css_comments(&stripped))
        } else {
            stripped
        };
        // Walk leaf rule blocks (skipping wrapper `@media`/`@supports`/`@layer`
        // preludes so nested rules inside at-rules are scanned cleanly).
        let mut cur = 0usize;
        let bytes = cleaned.as_bytes();
        while cur < bytes.len() {
            // Find next `{` outside quotes.
            let head_start = cur;
            let mut open_pos = None;
            let mut q: Option<u8> = None;
            let mut p = cur;
            while p < bytes.len() {
                let b = bytes[p];
                if let Some(qc) = q {
                    if b == b'\\' && p + 1 < bytes.len() {
                        p += 2;
                        continue;
                    }
                    if b == qc {
                        q = None;
                    }
                } else if b == b'"' || b == b'\'' {
                    q = Some(b);
                } else if b == b'{' {
                    open_pos = Some(p);
                    break;
                } else if b == b'}' {
                    // Closing brace of an enclosing `@media`/`@layer` wrapper;
                    // reset prelude start past it.
                    cur = p + 1;
                    p += 1;
                    continue;
                }
                p += 1;
            }
            let Some(ob) = open_pos else {
                break;
            };
            let head = &cleaned[head_start.max(cur)..ob];
            let head_trim = head.trim_start();
            // Wrapper at-rules (`@media`, `@supports`, `@layer`, `@container`,
            // `@document`, `@scope`) contain nested rules — step inside `{`.
            if let Some(after_at) = head_trim.strip_prefix('@') {
                let at_name = after_at
                    .split(|c: char| !c.is_ascii_alphanumeric() && c != '-')
                    .next()
                    .unwrap_or("");
                if at_name.eq_ignore_ascii_case("media")
                    || at_name.eq_ignore_ascii_case("supports")
                    || at_name.eq_ignore_ascii_case("layer")
                    || at_name.eq_ignore_ascii_case("container")
                    || at_name.eq_ignore_ascii_case("scope")
                {
                    cur = ob + 1;
                    continue;
                }
            }
            // Find matching `}` for this rule block.
            let mut depth = 1usize;
            let mut close_pos = None;
            q = None;
            p = ob + 1;
            while p < bytes.len() {
                let b = bytes[p];
                if let Some(qc) = q {
                    if b == b'\\' && p + 1 < bytes.len() {
                        p += 2;
                        continue;
                    }
                    if b == qc {
                        q = None;
                    }
                } else if b == b'"' || b == b'\'' {
                    q = Some(b);
                } else if b == b'{' {
                    depth += 1;
                } else if b == b'}' {
                    depth -= 1;
                    if depth == 0 {
                        close_pos = Some(p);
                        break;
                    }
                }
                p += 1;
            }
            let Some(cb) = close_pos else {
                break;
            };
            let body = &cleaned[ob + 1..cb];
            cur = cb + 1;
            if !body.contains("url(") && !body.contains("URL(") {
                continue;
            }
            let mut rule_urls: Vec<(String, bool)> = Vec::new();
            for decl in body.split(';') {
                let Some((prop, val)) = decl.split_once(':') else {
                    continue;
                };
                if !val.contains("url(") && !val.contains("URL(") {
                    continue;
                }
                let p = prop.trim().to_ascii_lowercase();
                let is_cors = match p.as_str() {
                    "list-style-image" | "list-style" | "background-image" | "background" => false,
                    "clip-path" | "filter" | "backdrop-filter" | "fill" | "stroke"
                    | "marker-start" | "marker-mid" | "marker-end" | "marker" => true,
                    _ => continue,
                };
                for raw in extract_decl_urls(val) {
                    let resolved = Url::parse(&raw)
                        .ok()
                        .or_else(|| base_parsed.as_ref().and_then(|b| b.join(&raw).ok()));
                    let Some(mut u) = resolved else {
                        continue;
                    };
                    if !matches!(u.scheme(), "http" | "https") {
                        continue;
                    }
                    u.set_fragment(None);
                    rule_urls.push((u.to_string(), is_cors));
                }
            }
            if rule_urls.is_empty() {
                continue;
            }
            let sel = head.rsplit(';').next().unwrap_or(head).trim();
            if sel.is_empty() || sel.starts_with('@') {
                continue;
            }
            let matched = if doc_nid == 0 {
                dom.query_selector_all(sel).unwrap_or_default()
            } else {
                dom.query_selector_all_from(root, sel).unwrap_or_default()
            };
            if matched.is_empty() {
                continue;
            }
            for (u, is_cors) in rule_urls {
                if let Some(&idx) = seen.get(&(u.clone(), is_cors)) {
                    out[idx].2 |= origin_clean;
                } else if out.len() < 64 {
                    seen.insert((u.clone(), is_cors), out.len());
                    out.push((u, is_cors, origin_clean));
                }
            }
        }
    }
    out
}

#[cfg(not(feature = "screenshot"))]
pub(crate) fn collect_css_demand_resources(
    _gs: &JsState,
    _dom: &DomTree,
    _doc_nid: u32,
) -> Vec<(String, bool, bool)> {
    Vec::new()
}

#[cfg(all(test, feature = "screenshot"))]
fn collect_css_font_face_rules_json(gs: &JsState, dom: &DomTree, doc_nid: u32) -> String {
    let rules = collect_css_font_face_rules_typed(gs, dom, doc_nid, "");
    let out: Vec<serde_json::Value> = rules
        .into_iter()
        .map(|r| {
            let mut obj = serde_json::Map::new();
            obj.insert("key".into(), serde_json::Value::String(r.key));
            obj.insert("family".into(), serde_json::Value::String(r.family));
            obj.insert("baseUrl".into(), serde_json::Value::String(r.base_url));
            obj.insert(
                "sources".into(),
                serde_json::Value::Array(
                    r.sources
                        .into_iter()
                        .map(|(k, v)| serde_json::json!([k, v]))
                        .collect(),
                ),
            );
            for (k, v) in r.descriptors {
                obj.insert(k.into(), serde_json::Value::String(v));
            }
            serde_json::Value::Object(obj)
        })
        .collect();
    serde_json::Value::Array(out).to_string()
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

/// Build (or recall from cache) the active `WebFontFace` list for a document
/// layout solve.
///
/// CSS `@font-face` rules stay in exact stylesheet order (whether loaded via
/// `document.fonts` or decoded directly from pure-CSS `data:` URLs without
/// ever accessing `document.fonts`), followed by manually added `FontFace`
/// entries in `FontFaceSet` insertion order.
///
/// When `layout_hint_key` is `Some(k)` (provided by `layout_run_all` from its
/// already-hashed stylesheet set), a cache hit returns in O(1) without walking
/// the DOM, borrowing `ext_sheets`, or re-scanning any CSS bytes.
#[cfg(feature = "screenshot")]
pub(crate) fn active_faces_for_layout_keyed(
    gs: &JsState,
    dom: &DomTree,
    doc_nid: u32,
    layout_hint_key: Option<u64>,
) -> Arc<Vec<WebFontFace>> {
    if let Some(hkey) = layout_hint_key {
        let reg = gs.web_fonts.borrow();
        if let Some(entry) = reg.layout_faces_cache.get(&doc_nid)
            && entry.last_hint == Some(hkey)
            && entry.sync_gen == reg.sync_gen
        {
            return Arc::clone(&entry.faces);
        }
    }

    let ext = gs.ext_sheets.borrow();
    let sheets = collect_doc_sheets_inner(gs, dom, doc_nid, "", &ext, true);
    let mut reg = gs.web_fonts.borrow_mut();

    let mut sheet_hashes: Vec<(u64, u64)> = Vec::with_capacity(sheets.len());
    let mut doc_hasher = std::collections::hash_map::DefaultHasher::new();
    sheets.len().hash(&mut doc_hasher);
    for (sheet_id, base_url, css_text, _) in &sheets {
        let css_hash = hash_str(css_text);
        let base_hash = hash_str(base_url);
        sheet_id.hash(&mut doc_hasher);
        base_hash.hash(&mut doc_hasher);
        css_text.len().hash(&mut doc_hasher);
        css_hash.hash(&mut doc_hasher);
        sheet_hashes.push((css_hash, base_hash));
    }
    let font_sheets_hash = doc_hasher.finish();
    let sync_gen = reg.sync_gen;
    if let Some(entry) = reg.layout_faces_cache.get_mut(&doc_nid)
        && entry.font_sheets_hash == font_sheets_hash
        && entry.sync_gen == sync_gen
    {
        if let Some(hkey) = layout_hint_key {
            entry.last_hint = Some(hkey);
        }
        return Arc::clone(&entry.faces);
    }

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

    for ((sheet_id, base_url, css_text, _), (css_hash, base_hash)) in
        sheets.into_iter().zip(sheet_hashes)
    {
        let parsed = reg.parse_sheet_cached(&css_text, css_hash, &base_url, base_hash);
        for (rule_idx, entry) in parsed.iter().enumerate() {
            let rule = &entry.rule;
            let key = format!("{sheet_id}#{rule_idx}|{}|{}", rule.family, entry.sig);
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
            for (kind, val) in &entry.resolved {
                if *kind == "url" && val.starts_with("data:") {
                    if val.len() > MAX_FONT_PAYLOAD_BYTES {
                        continue;
                    }
                    if let Some(cached) = reg.data_url_cache.get(val) {
                        if cached.is_some() {
                            found_data = Some(cached.clone());
                            break;
                        }
                    } else if let Some(dec) = decode_data_url_font(val) {
                        let b = dec.sfnt_bytes();
                        if val.len() <= 2 * 1024 * 1024 {
                            reg.cache_data_url(val.clone(), b.clone());
                        }
                        found_data = Some(b);
                        break;
                    } else if val.len() <= 4096 {
                        reg.cache_data_url(val.clone(), None);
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

    let arc = Arc::new(active);
    if reg.layout_faces_cache.len() >= MAX_FONT_DOCS
        && !reg.layout_faces_cache.contains_key(&doc_nid)
    {
        reg.layout_faces_cache.clear();
    }
    let sync_gen = reg.sync_gen;
    reg.layout_faces_cache.insert(
        doc_nid,
        CachedLayoutFaces {
            last_hint: layout_hint_key,
            font_sheets_hash,
            sync_gen,
            faces: Arc::clone(&arc),
        },
    );
    arc
}

#[cfg(feature = "screenshot")]
pub(crate) fn with_doc_web_fonts<R>(
    gs: &JsState,
    dom: &DomTree,
    doc_nid: u32,
    f: impl FnOnce() -> R,
) -> R {
    with_doc_web_fonts_keyed(gs, dom, doc_nid, None, f)
}

#[cfg(feature = "screenshot")]
pub(crate) fn with_doc_web_fonts_keyed<R>(
    gs: &JsState,
    dom: &DomTree,
    doc_nid: u32,
    layout_hint_key: Option<u64>,
    f: impl FnOnce() -> R,
) -> R {
    let active = active_faces_for_layout_keyed(gs, dom, doc_nid, layout_hint_key);
    diting_layout::web_fonts::with_web_fonts(&active, f)
}

pub(crate) fn font_validate_impl(gs: &JsState, id: u64, payload: &str) -> bool {
    gs.web_fonts.borrow_mut().validate_and_store(id, payload)
}

pub(crate) fn font_sync_impl(
    gs: &JsState,
    doc_nid: u32,
    faces: Vec<diting_webidl::layout_host::DomSyncedFontFace>,
) {
    gs.web_fonts.borrow_mut().sync_doc_faces(doc_nid, faces);
    #[cfg(feature = "screenshot")]
    {
        if doc_nid == 0 {
            gs.drop_layout();
        } else {
            gs.drop_iframe_layout();
        }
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

    #[test]
    fn font_face_parse_cache_reuses_unchanged_sheets_and_invalidates_on_edits_and_sync() {
        let dom = diting_dom::parse_html(
            "<html><head>\
             <link rel='stylesheet' href='https://example.test/main.css'>\
             <style id='s'>@font-face { font-family: 'InlineFace'; src: url('inline.woff2'); }</style>\
             </head><body><p>hi</p></body></html>",
        );
        let gs = JsState::new();
        gs.document.set_url("https://example.test/");
        gs.ext_sheets.borrow_mut().insert(
            "https://example.test/main.css".to_string(),
            "@font-face { font-family: 'ExtFace'; src: url('ext.woff2'); } .x { color: red; }"
                .to_string(),
        );

        // Cold pass parses both sheets once.
        let json1 = collect_css_font_face_rules_json(&gs, &dom, 0);
        assert!(json1.contains("ExtFace") && json1.contains("InlineFace"));
        assert_eq!(gs.web_fonts.borrow().sheet_parse_misses, 2);

        // Repeat query + active_faces_for_layout_keyed hit sheet cache with zero re-parses.
        let json2 = collect_css_font_face_rules_json(&gs, &dom, 0);
        assert_eq!(json1, json2);
        let _faces1 = active_faces_for_layout_keyed(&gs, &dom, 0, Some(12345));
        let _faces2 = active_faces_for_layout_keyed(&gs, &dom, 0, Some(12345));
        assert_eq!(
            gs.web_fonts.borrow().sheet_parse_misses,
            2,
            "unchanged sheets must not re-parse @font-face rules"
        );

        // Editing the <style> via CSSOM re-parses ONLY the edited sheet, not the <link> sheet.
        let style_el = dom.get_element_by_id("s").unwrap();
        gs.ext_sheets.borrow_mut().insert(
            format!("\u{0}style:{}", style_el.raw()),
            "\u{2}@font-face { font-family: 'EditedFace'; src: url('edited.woff2'); }".to_string(),
        );
        let json3 = collect_css_font_face_rules_json(&gs, &dom, 0);
        assert!(json3.contains("ExtFace") && json3.contains("EditedFace"));
        assert!(!json3.contains("InlineFace"));
        assert_eq!(
            gs.web_fonts.borrow().sheet_parse_misses,
            3,
            "only the modified sheet should re-parse"
        );

        // sync_doc_faces bumps sync_gen so layout_faces_cache refreshes immediately.
        let gen_before = gs.web_fonts.borrow().sync_gen;
        gs.web_fonts.borrow_mut().sync_doc_faces(0, Vec::new());
        assert_ne!(gs.web_fonts.borrow().sync_gen, gen_before);

        // release_layout_quiet clears parse caches cleanly.
        assert!(gs.web_fonts.borrow().has_parse_caches());
        gs.release_layout_quiet();
        assert!(!gs.web_fonts.borrow().has_parse_caches());
    }

    #[test]
    fn strip_font_face_blocks_borrows_when_absent_and_strips_mixed_case_utf8() {
        let plain = ".p-button { color: red; content: '你好'; }";
        let borrowed = strip_font_face_blocks(plain);
        assert!(matches!(borrowed, Cow::Borrowed(_)));
        assert_eq!(borrowed.as_ref(), plain);

        let mixed = "/* 头部 */ @Font-Face { font-family: 'A'; src: url(a.woff2); } .x { font-family: 'A'; }";
        assert!(contains_font_face_ci(mixed));
        let stripped = strip_font_face_blocks(mixed);
        assert!(matches!(stripped, Cow::Owned(_)));
        assert_eq!(stripped.as_ref(), "/* 头部 */  .x { font-family: 'A'; }");
    }

    #[test]
    fn sheet_rules_cache_handles_128_dynamic_style_sheets_without_thrashing() {
        let mut reg = WebFontRegistry::new();
        let sheets: Vec<String> = (0..128)
            .map(|i| format!(".c-{i} {{ padding: {i}px; color: #333; }}"))
            .collect();
        for pass in 0..2 {
            for css in &sheets {
                let h = hash_str(css);
                let res = reg.parse_sheet_cached(css, h, "https://example.test/", 42);
                assert!(res.is_empty(), "pass {pass}");
            }
        }
        assert_eq!(
            reg.sheet_parse_misses, 128,
            "128 stylesheets must stay resident across passes without FIFO thrashing"
        );
    }

    #[test]
    fn purge_iframe_doc_releases_iframe_fonts_and_trims_caches() {
        let mut reg = WebFontRegistry::new();
        reg.decoded.insert(1, Some(Arc::new(vec![1u8; 1024])));
        reg.decoded.insert(2, Some(Arc::new(vec![2u8; 2048])));
        reg.per_doc.insert(
            0,
            vec![SyncedFace {
                id: 1,
                css_key: None,
                family: "Main".to_string(),
                weight: "400".to_string(),
                stretch: "100%".to_string(),
                style: "normal".to_string(),
                unicode_range: String::new(),
                is_manual: true,
            }],
        );
        reg.per_doc.insert(
            77,
            vec![SyncedFace {
                id: 2,
                css_key: None,
                family: "IframeFont".to_string(),
                weight: "400".to_string(),
                stretch: "100%".to_string(),
                style: "normal".to_string(),
                unicode_range: String::new(),
                is_manual: true,
            }],
        );
        for i in 0..90 {
            let css = format!(".f-{i} {{ color: red; }}");
            reg.parse_sheet_cached(&css, hash_str(&css), "https://example.test/", i as u64);
        }
        reg.purge_iframe_doc(77);
        assert!(!reg.per_doc.contains_key(&77));
        assert!(!reg.decoded.contains_key(&2));
        assert!(reg.decoded.contains_key(&1));
        assert!(reg.sheet_rules_cache.len() <= 64);
    }

    #[test]
    fn wave20d_iframe_non_font_style_edits_reuse_cached_layout_faces() {
        let dom = diting_dom::parse_html("<html><body></body></html>");
        let iframe_root = dom.new_plain_html_element("html".into(), false);
        let head = dom.new_plain_html_element("head".into(), false);
        let style_el = dom.new_plain_html_element("style".into(), false);
        dom.append_text(style_el, ".card { color: #111; }");
        dom.append_child(head, style_el);
        dom.append_child(iframe_root, head);
        let gs = JsState::new();
        gs.document.set_url("https://example.test/");

        let f1 = active_faces_for_layout_keyed(&gs, &dom, iframe_root.raw(), Some(101));
        assert!(f1.is_empty());
        assert_eq!(gs.web_fonts.borrow().sheet_parse_misses, 0);

        // Mutating a non-@font-face <style> with a new hint key must reuse the
        // cached Arc<Vec<WebFontFace>> without re-parsing or allocating faces.
        dom.append_text(style_el, " .card { color: #222; padding: 8px; }");
        let f2 = active_faces_for_layout_keyed(&gs, &dom, iframe_root.raw(), Some(202));
        assert!(Arc::ptr_eq(&f1, &f2));
        assert_eq!(gs.web_fonts.borrow().sheet_parse_misses, 0);

        // A `None` hint query must also hit without clobbering `last_hint = Some(202)`.
        let f3 = active_faces_for_layout_keyed(&gs, &dom, iframe_root.raw(), None);
        assert!(Arc::ptr_eq(&f1, &f3));
        let f4 = active_faces_for_layout_keyed(&gs, &dom, iframe_root.raw(), Some(202));
        assert!(Arc::ptr_eq(&f1, &f4));

        // Adding a @font-face rule invalidates cleanly and parses once.
        dom.append_text(
            style_el,
            " @font-face { font-family: 'SubFace'; src: url('sub.woff2'); }",
        );
        let f5 = active_faces_for_layout_keyed(&gs, &dom, iframe_root.raw(), Some(303));
        assert!(!Arc::ptr_eq(&f1, &f5));
        assert_eq!(gs.web_fonts.borrow().sheet_parse_misses, 1);
    }
}
