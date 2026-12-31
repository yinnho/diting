//! Document stylesheet collection and bounded per-sheet parse cache for
//! `layout_run_all`.
//!
//! When a page holds multi-MB immutable `<link rel="stylesheet">` bundles and
//! CSS-in-JS mutates a tiny `<style>` element, `JsState::sheet_parse_cache`
//! misses on the combined key. Caching parsed results per large self-contained
//! stylesheet piece avoids re-concatenating and re-parsing the unchanged
//! external bundles while falling back to full concatenated parsing whenever
//! cross-sheet `@layer`, `@property`, malformed boundaries, or group-nested
//! `@keyframes` collisions could differ.

#[cfg(feature = "screenshot")]
use std::borrow::Cow;
#[cfg(feature = "screenshot")]
use std::cell::RefCell;
#[cfg(feature = "screenshot")]
use std::collections::HashMap;
#[cfg(feature = "screenshot")]
use std::hash::{Hash, Hasher};
#[cfg(feature = "screenshot")]
use std::sync::Arc;

#[cfg(feature = "screenshot")]
use diting_dom::{DomTree, NodeId};

#[cfg(feature = "screenshot")]
use super::super::JsState;
#[cfg(feature = "screenshot")]
use super::super::state::{ParsedSheets, RegisteredPropEntry};
#[cfg(feature = "screenshot")]
use super::sheet_base_url;
#[cfg(feature = "screenshot")]
use url::Url;

#[cfg(feature = "screenshot")]
const MIN_CACHEABLE_BYTES: usize = 1024;
#[cfg(feature = "screenshot")]
const MAX_CACHE_ENTRIES: usize = 24;
#[cfg(feature = "screenshot")]
const MAX_SINGLE_PIECE_RULES: usize = 25_000;
#[cfg(feature = "screenshot")]
const MAX_CACHE_TOTAL_RULES: usize = 30_000;

#[cfg(feature = "screenshot")]
pub(in crate::ops) enum CssPiece<'a> {
    Sheet {
        body: Cow<'a, str>,
        media: Option<String>,
        base_url: Option<String>,
    },
    Raw(&'a str),
}

#[cfg(feature = "screenshot")]
impl CssPiece<'_> {
    fn body(&self) -> &str {
        match self {
            CssPiece::Sheet { body, .. } => body.as_ref(),
            CssPiece::Raw(s) => s,
        }
    }

    fn media(&self) -> Option<&str> {
        match self {
            CssPiece::Sheet { media, .. } => media.as_deref(),
            CssPiece::Raw(_) => None,
        }
    }

    fn base_url(&self) -> Option<&str> {
        match self {
            CssPiece::Sheet { base_url, .. } => base_url.as_deref(),
            CssPiece::Raw(_) => None,
        }
    }
}

#[cfg(feature = "screenshot")]
pub(in crate::ops) fn push_sheet<'a>(
    pieces: &mut Vec<CssPiece<'a>>,
    css_bytes: &mut usize,
    body: Cow<'a, str>,
    media: Option<String>,
    base_url: Option<String>,
) {
    *css_bytes += body.len() + 1;
    if let Some(ref mq) = media {
        *css_bytes += mq.len() + 12;
    }
    pieces.push(CssPiece::Sheet {
        body,
        media,
        base_url,
    });
}

/// Collect light-tree `<style>` and `<link>` elements in exact document
/// pre-order via a single `DomReadView` borrow, avoiding full Stylo selector
/// matching and per-node `RefCell` churn on every layout run.
#[cfg(feature = "screenshot")]
pub(in crate::ops) fn collect_style_and_link_elements(dom: &DomTree) -> Vec<NodeId> {
    if dom.stylesheet_elem_count() == 0 {
        return Vec::new();
    }
    let view = dom.read_view();
    let cap = view.node_slot_count();
    let mut out = Vec::new();
    let mut stack = Vec::new();
    let doc = view.document();
    let mut c = view.get(doc).and_then(|n| n.last_child);
    let mut steps = 0usize;
    while let Some(cid) = c {
        steps += 1;
        if steps > cap {
            break;
        }
        stack.push(cid);
        c = view.get(cid).and_then(|n| n.prev_sibling);
    }
    let mut visited = 0usize;
    while let Some(nid) = stack.pop() {
        visited += 1;
        if visited > cap {
            break;
        }
        let Some(node) = view.get(nid) else {
            continue;
        };
        if let Some(el) = node.as_element()
            && (el.local.as_str().eq_ignore_ascii_case("style")
                || el.local.as_str().eq_ignore_ascii_case("link"))
        {
            out.push(nid);
        }
        let mut child = node.last_child;
        let mut sibs = 0usize;
        while let Some(cid) = child {
            sibs += 1;
            if sibs > cap {
                break;
            }
            stack.push(cid);
            child = view.get(cid).and_then(|n| n.prev_sibling);
        }
    }
    out
}

#[cfg(feature = "screenshot")]
pub(in crate::ops) struct CollectedLightSheets<'a> {
    pub pieces: Vec<CssPiece<'a>>,
    pub css_bytes: usize,
    pub font_meta_h: std::collections::hash_map::DefaultHasher,
    pub font_hint_exact: bool,
    pub doc_base: Option<Option<Url>>,
}

#[cfg(feature = "screenshot")]
pub(in crate::ops) fn env_hash(gs: &JsState) -> u64 {
    let mut h = rustc_hash::FxHasher::default();
    gs.viewport.0.to_bits().hash(&mut h);
    gs.viewport.1.to_bits().hash(&mut h);
    std::mem::discriminant(&gs.media_type).hash(&mut h);
    gs.media_overrides.features.hash(&mut h);
    h.finish()
}

#[cfg(feature = "screenshot")]
#[inline]
pub(super) fn ext_sheets_fingerprint(
    ext_map: &diting_webidl::dom_core::VersionedExtSheets,
) -> (usize, usize, u64) {
    (ext_map.len(), ext_map.total_bytes(), ext_map.rev())
}

#[cfg(feature = "screenshot")]
fn doc_pi_fingerprint(dom: &DomTree) -> u64 {
    let view = dom.read_view();
    let doc = view.document();
    let mut h = rustc_hash::FxHasher::default();
    let mut cur = view.get(doc).and_then(|n| n.first_child);
    let mut steps = 0usize;
    let cap = view.node_slot_count();
    while let Some(cid) = cur {
        steps += 1;
        if steps > cap {
            break;
        }
        let Some(n) = view.get(cid) else { break };
        if let diting_dom::NodeData::ProcessingInstruction { target, data } = &n.data
            && target == "xml-stylesheet"
        {
            cid.raw().hash(&mut h);
            data.hash(&mut h);
        }
        cur = n.next_sibling;
    }
    h.finish()
}

#[cfg(feature = "screenshot")]
#[derive(PartialEq, Eq)]
pub(in crate::ops) struct LightSheetFastKey {
    tree_id: u64,
    stylesheet_epoch: u64,
    doc_pi_hash: u64,
    doc_url: String,
    env_hash: u64,
    ext_fp: (usize, usize, u64),
    reg_props_hash: u64,
}

#[cfg(feature = "screenshot")]
#[derive(Clone, Copy)]
pub(in crate::ops) struct LightSheetFastVal {
    pub css_key: u64,
    pub light_css_key: u64,
    pub font_hint_key: Option<u64>,
    pub css_bytes: usize,
}

#[cfg(feature = "screenshot")]
thread_local! {
    static LIGHT_SHEET_FAST_CACHE: RefCell<Vec<(LightSheetFastKey, LightSheetFastVal)>> =
        const { RefCell::new(Vec::new()) };
}

#[cfg(feature = "screenshot")]
pub(in crate::ops) fn build_light_sheet_fast_key(
    gs: &JsState,
    dom: &DomTree,
    _ext_map: &HashMap<String, String>,
    reg_props: &[RegisteredPropEntry],
) -> Option<LightSheetFastKey> {
    if dom.has_connected_shadow_roots() || dom.may_have_base() || !gs.csp.borrow().is_empty() {
        return None;
    }
    let mut rh = rustc_hash::FxHasher::default();
    reg_props.hash(&mut rh);
    let ext_fp = {
        let ext = gs.ext_sheets.borrow();
        ext_sheets_fingerprint(&ext)
    };
    Some(LightSheetFastKey {
        tree_id: dom.tree_id(),
        stylesheet_epoch: dom.stylesheet_epoch(),
        doc_pi_hash: doc_pi_fingerprint(dom),
        doc_url: gs.document.url(),
        env_hash: env_hash(gs),
        ext_fp,
        reg_props_hash: rh.finish(),
    })
}

#[cfg(feature = "screenshot")]
pub(in crate::ops) fn lookup_light_sheet_fast(
    key: &LightSheetFastKey,
) -> Option<LightSheetFastVal> {
    LIGHT_SHEET_FAST_CACHE.with(|c| c.borrow().iter().find(|(k, _)| k == key).map(|(_, v)| *v))
}

#[cfg(feature = "screenshot")]
pub(in crate::ops) fn store_light_sheet_fast(key: LightSheetFastKey, val: LightSheetFastVal) {
    LIGHT_SHEET_FAST_CACHE.with(|c| {
        let mut v = c.borrow_mut();
        if let Some(pos) = v.iter().position(|(k, _)| k == &key) {
            v[pos].1 = val;
            return;
        }
        if v.len() >= 4 {
            v.remove(0);
        }
        v.push((key, val));
    });
}

#[cfg(feature = "screenshot")]
pub(in crate::ops) fn env_signature(gs: &JsState) -> String {
    format!(
        "{:?}|{:?}|{:?}",
        gs.viewport, gs.media_type, gs.media_overrides
    )
}

#[cfg(feature = "screenshot")]
pub(in crate::ops) fn light_css_cache_key(
    css_content_hash: u64,
    css_bytes: usize,
    _reg_props_snap: &[RegisteredPropEntry],
    env_sig: &str,
) -> u64 {
    // Parsed light stylesheets only depend on stylesheet bytes and media/env
    // conditions; `CSS.registerProperty` entries are always overlaid on top of
    // parsed `@property` snapshots via `sync_js_entries` / `PropsScopeGuard`
    // while `css_key` still hashes `reg_props_snap` for style/layout caching.
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    css_content_hash.hash(&mut hasher);
    css_bytes.hash(&mut hasher);
    env_sig.hash(&mut hasher);
    hasher.finish()
}

/// Collect active light-tree `<style>`, `<link rel="stylesheet">`, and
/// `document.adoptedStyleSheets` slices in document order into `CssPiece`s,
/// also computing the font-hint fingerprint used by `layout_run_all`.
#[cfg(feature = "screenshot")]
pub(in crate::ops) fn collect_light_sheets<'a>(
    gs: &JsState,
    dom: &DomTree,
    ext_map: &'a HashMap<String, String>,
) -> CollectedLightSheets<'a> {
    let mut pieces: Vec<CssPiece<'a>> = Vec::new();
    let mut css_bytes = 0usize;
    let mut font_meta_h = std::collections::hash_map::DefaultHasher::new();
    let mut font_hint_exact = true;
    let els = collect_style_and_link_elements(dom);
    let mut doc_base: Option<Option<Url>> = None;
    // Collect valid top-level `<?xml-stylesheet ...?>` ProcessingInstructions.
    for child in dom.children(dom.document()) {
        let pi_css = dom.with_node(child, |n| {
            if let diting_dom::NodeData::ProcessingInstruction { target, data } = &n.data
                && target == "xml-stylesheet"
            {
                return extract_valid_xml_stylesheet_data_css(data);
            }
            None
        });
        if let Some(Some(css)) = pi_css {
            push_sheet(&mut pieces, &mut css_bytes, Cow::Owned(css), None, None);
        }
    }
    if !els.is_empty() {
        let mut preferred_title: Option<String> = ext_map
            .get("\u{0}pref_title")
            .filter(|t| !t.is_empty())
            .cloned();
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
                    n.get_attribute("media")
                        .map(str::trim)
                        .filter(|m| !m.is_empty() && !m.eq_ignore_ascii_case("all"))
                        .map(|m| m.to_string()),
                    n.get_attribute("title")
                        .filter(|t| !t.is_empty())
                        .map(|t| t.to_string()),
                ))
            });
            let Some((tag, rel, href, media, title)) = meta.flatten() else {
                continue;
            };
            let nonce = dom.effective_nonce(el);
            match &*tag {
                "style" => {
                    let edited = ext_map
                        .get(&format!("\u{0}style:{}", el.raw()))
                        .and_then(|v| v.strip_prefix('\u{2}'));
                    if let Some(ref t) = title {
                        if preferred_title.is_none() {
                            preferred_title = Some(t.clone());
                        } else if preferred_title.as_deref() != Some(t.as_str()) && edited.is_none()
                        {
                            font_hint_exact = false;
                            continue;
                        }
                    }
                    match edited {
                        Some(ed) => {
                            el.raw().hash(&mut font_meta_h);
                            push_sheet(&mut pieces, &mut css_bytes, Cow::Borrowed(ed), media, None);
                        }
                        None => {
                            let imp_expanded = ext_map.get(&format!("\u{0}style_imp:{}", el.raw()));
                            let raw_css = dom.text_content(el);
                            let csp_ok = {
                                let csp = gs.csp.borrow();
                                csp.is_empty()
                                    || csp.allows_inline_style(&raw_css, nonce.as_deref())
                            };
                            if csp_ok {
                                el.raw().hash(&mut font_meta_h);
                                match imp_expanded {
                                    Some(exp) => push_sheet(
                                        &mut pieces,
                                        &mut css_bytes,
                                        Cow::Borrowed(exp.as_str()),
                                        media,
                                        None,
                                    ),
                                    None => push_sheet(
                                        &mut pieces,
                                        &mut css_bytes,
                                        Cow::Owned(raw_css),
                                        media,
                                        None,
                                    ),
                                }
                            } else {
                                font_hint_exact = false;
                            }
                        }
                    }
                }
                "link" => {
                    let has_sheet = rel
                        .as_deref()
                        .is_some_and(|r| r.split_ascii_whitespace().any(|t| t == "stylesheet"));
                    if !has_sheet {
                        continue;
                    }
                    let is_alt = rel
                        .as_deref()
                        .is_some_and(|r| r.split_ascii_whitespace().any(|t| t == "alternate"));
                    let explicitly_enabled = ext_map
                        .get(&format!("\u{0}link_en:{}", el.raw()))
                        .is_some_and(|v| v == "1");
                    if !is_alt && !explicitly_enabled {
                        if let Some(ref t) = title {
                            if preferred_title.is_none() {
                                preferred_title = Some(t.clone());
                            } else if preferred_title.as_deref() != Some(t.as_str()) {
                                font_hint_exact = false;
                                continue;
                            }
                        }
                    } else if is_alt && !explicitly_enabled {
                        continue;
                    } else if is_alt {
                        font_hint_exact = false;
                    }
                    if let Some(edited) = ext_map
                        .get(&format!("\u{0}link:{}", el.raw()))
                        .and_then(|v| v.strip_prefix('\u{2}'))
                    {
                        font_hint_exact = false;
                        let link_base = href.as_deref().filter(|h| !h.is_empty()).and_then(|h| {
                            let base = doc_base
                                .get_or_insert_with(|| {
                                    let doc_url = gs.document.url();
                                    sheet_base_url(dom, &doc_url)
                                })
                                .as_ref();
                            base.and_then(|b| b.join(h).ok()).map(|u| u.to_string())
                        });
                        push_sheet(
                            &mut pieces,
                            &mut css_bytes,
                            Cow::Borrowed(edited),
                            media,
                            link_base,
                        );
                        continue;
                    }
                    let Some(href) = href.filter(|h| !h.is_empty()) else {
                        continue;
                    };
                    let base = doc_base
                        .get_or_insert_with(|| {
                            let doc_url = gs.document.url();
                            sheet_base_url(dom, &doc_url)
                        })
                        .as_ref();
                    let abs = base.and_then(|b| b.join(&href).ok()).map(|u| u.to_string());
                    let Some(abs) = abs else { continue };
                    if let Some(body) = ext_map
                        .get(&format!("\u{0}expanded:{abs}"))
                        .or_else(|| ext_map.get(&abs))
                    {
                        el.raw().hash(&mut font_meta_h);
                        abs.hash(&mut font_meta_h);
                        push_sheet(
                            &mut pieces,
                            &mut css_bytes,
                            Cow::Borrowed(body.as_str()),
                            media,
                            Some(abs),
                        );
                    }
                }
                _ => {}
            }
        }
    }
    if let Some(adopted) = ext_map.get("\u{0}adopted") {
        css_bytes += adopted.len();
        pieces.push(CssPiece::Raw(adopted.as_str()));
    }
    CollectedLightSheets {
        pieces,
        css_bytes,
        font_meta_h,
        font_hint_exact,
        doc_base,
    }
}

/// Hash the sheet slices in exact concatenated byte order so `sheet_parse_cache`
/// hits without materializing a multi-MB joined string.
#[cfg(feature = "screenshot")]
pub(in crate::ops) fn hash_css_pieces(pieces: &[CssPiece<'_>], css_bytes: usize) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for piece in pieces {
        match piece {
            CssPiece::Sheet {
                body,
                media,
                base_url,
            } => {
                if let Some(b) = base_url {
                    h.write_u8(0xfe);
                    h.write(b.as_bytes());
                }
                if let Some(mq) = media {
                    h.write(b"@media ");
                    h.write(mq.as_bytes());
                    h.write(b" {\n");
                    h.write(body.as_bytes());
                    h.write(b"\n}\n");
                } else {
                    h.write(body.as_bytes());
                    h.write(b"\n");
                }
            }
            CssPiece::Raw(s) => h.write(s.as_bytes()),
        }
    }
    css_bytes.hash(&mut h);
    h.finish()
}

#[cfg(feature = "screenshot")]
#[derive(Clone, Copy, Debug)]
struct PieceScan {
    has_layer: bool,
    has_property: bool,
    has_group_at_rule: bool,
    clean_end: bool,
}

#[cfg(feature = "screenshot")]
fn starts_with_ci(bytes: &[u8], kw: &[u8]) -> bool {
    bytes.len() >= kw.len() && bytes[..kw.len()].eq_ignore_ascii_case(kw)
}

#[cfg(feature = "screenshot")]
fn media_prelude_is_clean(mq: &str) -> bool {
    let b = mq.as_bytes();
    let mut i = 0usize;
    while i < b.len() {
        match b[i] {
            b'{' | b'}' | b'"' | b'\'' | b'\\' => return false,
            b'/' if b.get(i + 1) == Some(&b'*') => return false,
            _ => {}
        }
        i += 1;
    }
    true
}

#[cfg(feature = "screenshot")]
fn scan_css_piece(body: &str, media: Option<&str>) -> PieceScan {
    if let Some(mq) = media
        && !media_prelude_is_clean(mq)
    {
        return PieceScan {
            has_layer: false,
            has_property: false,
            has_group_at_rule: true,
            clean_end: false,
        };
    }
    let bytes = body.as_bytes();
    let mut in_comment = false;
    let mut in_quote: Option<u8> = None;
    let mut block_depth = 0usize;
    let mut has_dangling_top_text = false;
    let mut has_layer = false;
    let mut has_property = false;
    let mut has_group_at_rule = media.is_some();
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if in_comment {
            if b == b'*' && bytes.get(i + 1) == Some(&b'/') {
                in_comment = false;
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        if let Some(q) = in_quote {
            if b == b'\\' {
                if i + 1 >= bytes.len() {
                    return PieceScan {
                        has_layer,
                        has_property,
                        has_group_at_rule,
                        clean_end: false,
                    };
                }
                i += 2;
                continue;
            }
            if b == q {
                in_quote = None;
            }
            i += 1;
            continue;
        }
        if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            in_comment = true;
            i += 2;
            continue;
        }
        if b == b'\\' {
            if block_depth == 0 {
                has_dangling_top_text = true;
            }
            if i + 1 >= bytes.len() {
                return PieceScan {
                    has_layer,
                    has_property,
                    has_group_at_rule,
                    clean_end: false,
                };
            }
            i += 2;
            continue;
        }
        if b == b'"' || b == b'\'' {
            in_quote = Some(b);
            if block_depth == 0 {
                has_dangling_top_text = true;
            }
            i += 1;
            continue;
        }
        match b {
            b'{' => {
                block_depth += 1;
            }
            b'}' => {
                if block_depth == 0 {
                    has_dangling_top_text = false;
                } else {
                    block_depth -= 1;
                    if block_depth == 0 {
                        has_dangling_top_text = false;
                    }
                }
            }
            b';' if block_depth == 0 => {
                has_dangling_top_text = false;
            }
            b'@' => {
                if block_depth == 0 {
                    has_dangling_top_text = true;
                }
                let rest = &bytes[i + 1..];
                if starts_with_ci(rest, b"layer") {
                    has_layer = true;
                    has_group_at_rule = true;
                } else if starts_with_ci(rest, b"property") {
                    has_property = true;
                } else if starts_with_ci(rest, b"media")
                    || starts_with_ci(rest, b"supports")
                    || starts_with_ci(rest, b"scope")
                {
                    has_group_at_rule = true;
                }
            }
            _ if block_depth == 0 && !b.is_ascii_whitespace() => {
                has_dangling_top_text = true;
            }
            _ => {}
        }
        i += 1;
    }
    PieceScan {
        has_layer,
        has_property,
        has_group_at_rule,
        clean_end: !in_comment && in_quote.is_none() && block_depth == 0 && !has_dangling_top_text,
    }
}

#[cfg(feature = "screenshot")]
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct PieceCacheKey {
    h1: u64,
    h2: u64,
    body_len: usize,
    media_len: usize,
    env_hash: u64,
}

#[cfg(feature = "screenshot")]
fn hash_piece_key(
    body: &str,
    media: Option<&str>,
    base_url: Option<&str>,
    env_hash: u64,
) -> PieceCacheKey {
    let mut h1 = rustc_hash::FxHasher::with_seed(0x7069_6563_6531_3131usize);
    let mut h2 = rustc_hash::FxHasher::with_seed(0x9e37_79b9_7f4a_7c15usize);
    if let Some(mq) = media {
        1u8.hash(&mut h1);
        h1.write(mq.as_bytes());
        h1.write_u8(0xff);
        h2.write(&[1]);
        h2.write(mq.as_bytes());
        h2.write(&[0xff]);
    } else {
        0u8.hash(&mut h1);
        h2.write(&[0]);
    }
    if let Some(bu) = base_url {
        1u8.hash(&mut h1);
        h1.write(bu.as_bytes());
        h1.write_u8(0xfe);
        h2.write(&[1]);
        h2.write(bu.as_bytes());
        h2.write(&[0xfe]);
    } else {
        0u8.hash(&mut h1);
        h2.write(&[0]);
    }
    h1.write(body.as_bytes());
    h2.write(body.as_bytes());
    PieceCacheKey {
        h1: h1.finish(),
        h2: h2.finish(),
        body_len: body.len(),
        media_len: media.map_or(0, str::len),
        env_hash,
    }
}

#[cfg(feature = "screenshot")]
struct CachedPiece {
    scan: PieceScan,
    rules: Vec<diting_css::ParsedRule>,
    keyframes: diting_css::KeyframesMap,
    containers: Vec<diting_css::ContainerRule>,
    props_snap: diting_css::props::RegistrySnapshot,
    layers: diting_css::LayerPieceData,
}

#[cfg(feature = "screenshot")]
#[derive(Default)]
struct PieceCache {
    entries: HashMap<PieceCacheKey, (u64, Arc<CachedPiece>)>,
    tick: u64,
    total_rules: usize,
}

#[cfg(feature = "screenshot")]
impl PieceCache {
    fn get(&mut self, key: &PieceCacheKey) -> Option<Arc<CachedPiece>> {
        let entry = self.entries.get_mut(key)?;
        self.tick = self.tick.wrapping_add(1);
        entry.0 = self.tick;
        Some(Arc::clone(&entry.1))
    }

    fn insert(&mut self, key: PieceCacheKey, piece: Arc<CachedPiece>) {
        let n = piece.rules.len();
        if n > MAX_SINGLE_PIECE_RULES {
            return;
        }
        if let Some((_, old)) = self.entries.remove(&key) {
            self.total_rules = self.total_rules.saturating_sub(old.rules.len());
        }
        while !self.entries.is_empty()
            && (self.entries.len() >= MAX_CACHE_ENTRIES
                || self.total_rules.saturating_add(n) > MAX_CACHE_TOTAL_RULES)
        {
            let oldest = self
                .entries
                .iter()
                .min_by_key(|(_, (t, _))| *t)
                .map(|(k, _)| *k);
            if let Some(evict_key) = oldest {
                if let Some((_, evicted)) = self.entries.remove(&evict_key) {
                    self.total_rules = self.total_rules.saturating_sub(evicted.rules.len());
                }
            } else {
                break;
            }
        }
        self.tick = self.tick.wrapping_add(1);
        self.total_rules = self.total_rules.saturating_add(n);
        self.entries.insert(key, (self.tick, piece));
    }
}

#[cfg(feature = "screenshot")]
thread_local! {
    static PIECE_CACHE: RefCell<PieceCache> = RefCell::new(PieceCache::default());
}

/// Clear and shrink the calling thread's per-sheet CSS parse cache so idle or
/// closed sessions return parsed rule storage promptly to the OS.
#[cfg(feature = "screenshot")]
pub(crate) fn clear_thread_piece_cache() {
    PIECE_CACHE.with(|cell| {
        if let Ok(mut cache) = cell.try_borrow_mut() {
            cache.entries.clear();
            cache.entries.shrink_to_fit();
            cache.total_rules = 0;
        }
    });
    LIGHT_SHEET_FAST_CACHE.with(|cell| {
        if let Ok(mut cache) = cell.try_borrow_mut() {
            cache.clear();
            cache.shrink_to_fit();
        }
    });
}

#[cfg(all(test, feature = "screenshot"))]
thread_local! {
    pub(super) static LAST_PIECE_CACHE_STATS: std::cell::Cell<(usize, usize)> =
        const { std::cell::Cell::new((0, 0)) };
}

#[cfg(feature = "screenshot")]
fn parse_single_piece(
    body: &str,
    media: Option<&str>,
    base_url: Option<&str>,
    scan: PieceScan,
    viewport: (f32, f32),
    media_type: diting_css::CssMediaType,
    media_overrides: &diting_css::MediaOverrides,
) -> (
    Vec<diting_css::ParsedRule>,
    diting_css::KeyframesMap,
    Vec<diting_css::ContainerRule>,
    diting_css::props::RegistrySnapshot,
    diting_css::LayerPieceData,
) {
    if body.trim().is_empty() {
        return (
            Vec::new(),
            diting_css::KeyframesMap::new(),
            Vec::new(),
            diting_css::props::RegistrySnapshot::default(),
            diting_css::LayerPieceData::default(),
        );
    }
    // Parse with empty JS registry so any `@property` rules inside the piece
    // land unconditionally in its cached snapshot; `sync_js_entries` applies
    // document JS overrides on top at assembly time.
    diting_css::props::restore_snapshot(&diting_css::props::RegistrySnapshot::default());
    diting_css::props::sync_js_entries(&[]);
    let (rules, kf, containers, layers) = if let Some(mq) = media {
        let mut wrapped = String::with_capacity(body.len() + mq.len() + 12);
        wrapped.push_str("@media ");
        wrapped.push_str(mq);
        wrapped.push_str(" {\n");
        wrapped.push_str(body);
        wrapped.push_str("\n}\n");
        diting_css::parse_stylesheet_piece_with_layers(
            wrapped.as_str(),
            base_url,
            viewport,
            media_type,
            media_overrides,
        )
    } else {
        diting_css::parse_stylesheet_piece_with_layers(
            body,
            base_url,
            viewport,
            media_type,
            media_overrides,
        )
    };
    let snap = if scan.has_property {
        diting_css::props::registry_snapshot()
    } else {
        diting_css::props::RegistrySnapshot::default()
    };
    (rules, kf, containers, snap, layers)
}

#[cfg(feature = "screenshot")]
fn parse_concatenated(
    pieces: &[CssPiece<'_>],
    _css_bytes: usize,
    viewport: (f32, f32),
    media_type: diting_css::CssMediaType,
    media_overrides: &diting_css::MediaOverrides,
    reg_props_snap: &[RegisteredPropEntry],
) -> ParsedSheets {
    let mut owned_texts: Vec<(String, Option<&str>)> = Vec::with_capacity(pieces.len());
    for piece in pieces {
        match piece {
            CssPiece::Sheet {
                body,
                media,
                base_url,
            } => {
                if let Some(mq) = media {
                    let mut w = String::with_capacity(body.len() + mq.len() + 12);
                    w.push_str("@media ");
                    w.push_str(mq);
                    w.push_str(" {\n");
                    w.push_str(body);
                    w.push_str("\n}\n");
                    owned_texts.push((w, base_url.as_deref()));
                } else {
                    owned_texts.push((body.to_string(), base_url.as_deref()));
                }
            }
            CssPiece::Raw(s) => owned_texts.push(((*s).to_string(), None)),
        }
    }
    let piece_refs: Vec<(&str, Option<&str>)> =
        owned_texts.iter().map(|(s, b)| (s.as_str(), *b)).collect();
    diting_css::props::restore_snapshot(&diting_css::props::RegistrySnapshot::default());
    diting_css::props::sync_js_entries(reg_props_snap);
    let (r, kf, c) =
        diting_css::parse_stylesheet_pieces(&piece_refs, viewport, media_type, media_overrides);
    let snap = diting_css::props::registry_snapshot();
    Arc::new((r, kf, c, snap))
}

#[cfg(feature = "screenshot")]
enum PiecePlan {
    Cached(Arc<CachedPiece>),
    Parse {
        key: Option<PieceCacheKey>,
        scan: PieceScan,
    },
}

/// Parse collected stylesheet pieces, reusing cached per-sheet parses for large
/// self-contained sheets whenever provably equivalent to concatenated parsing.
#[cfg(feature = "screenshot")]
pub(in crate::ops) fn parse_css_pieces(
    pieces: &[CssPiece<'_>],
    css_bytes: usize,
    viewport: (f32, f32),
    media_type: diting_css::CssMediaType,
    media_overrides: &diting_css::MediaOverrides,
    env_sig: &str,
    reg_props_snap: &[RegisteredPropEntry],
) -> ParsedSheets {
    #[cfg(test)]
    LAST_PIECE_CACHE_STATS.with(|c| c.set((0, 0)));

    if pieces.len() < 2 || !pieces.iter().any(|p| p.body().len() >= MIN_CACHEABLE_BYTES) {
        return parse_concatenated(
            pieces,
            css_bytes,
            viewport,
            media_type,
            media_overrides,
            reg_props_snap,
        );
    }

    let env_hash = {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        env_sig.hash(&mut h);
        h.finish()
    };

    let mut plans: Vec<PiecePlan> = Vec::with_capacity(pieces.len());
    let mut layer_pieces = 0usize;
    let mut cache_hits = 0usize;
    let mut cache_misses = 0usize;

    for piece in pieces {
        let body = piece.body();
        let media = piece.media();
        let base_url = piece.base_url();
        if body.len() >= MIN_CACHEABLE_BYTES {
            let key = hash_piece_key(body, media, base_url, env_hash);
            if let Some(hit) = PIECE_CACHE.with(|c| c.borrow_mut().get(&key)) {
                if !hit.scan.clean_end {
                    return parse_concatenated(
                        pieces,
                        css_bytes,
                        viewport,
                        media_type,
                        media_overrides,
                        reg_props_snap,
                    );
                }
                if hit.scan.has_layer {
                    layer_pieces += 1;
                }
                cache_hits += 1;
                plans.push(PiecePlan::Cached(hit));
                continue;
            }
            cache_misses += 1;
            let scan = scan_css_piece(body, media);
            if !scan.clean_end {
                return parse_concatenated(
                    pieces,
                    css_bytes,
                    viewport,
                    media_type,
                    media_overrides,
                    reg_props_snap,
                );
            }
            if scan.has_layer {
                layer_pieces += 1;
            }
            plans.push(PiecePlan::Parse {
                key: Some(key),
                scan,
            });
        } else {
            let scan = scan_css_piece(body, media);
            if !scan.clean_end {
                return parse_concatenated(
                    pieces,
                    css_bytes,
                    viewport,
                    media_type,
                    media_overrides,
                    reg_props_snap,
                );
            }
            if scan.has_layer {
                layer_pieces += 1;
            }
            plans.push(PiecePlan::Parse { key: None, scan });
        }
    }

    enum ResolvedPiece {
        Cached(Arc<CachedPiece>),
        Owned {
            scan: PieceScan,
            rules: Vec<diting_css::ParsedRule>,
            keyframes: diting_css::KeyframesMap,
            containers: Vec<diting_css::ContainerRule>,
            props_snap: diting_css::props::RegistrySnapshot,
            layers: diting_css::LayerPieceData,
        },
    }

    let mut resolved: Vec<ResolvedPiece> = Vec::with_capacity(pieces.len());
    let mut total_rules = 0usize;
    let mut total_containers = 0usize;
    for (piece, plan) in pieces.iter().zip(plans) {
        match plan {
            PiecePlan::Cached(cached) => {
                total_rules += cached.rules.len();
                total_containers += cached.containers.len();
                resolved.push(ResolvedPiece::Cached(cached));
            }
            PiecePlan::Parse { key, scan } => {
                let (rules, keyframes, containers, props_snap, layers) = parse_single_piece(
                    piece.body(),
                    piece.media(),
                    piece.base_url(),
                    scan,
                    viewport,
                    media_type,
                    media_overrides,
                );
                total_rules += rules.len();
                total_containers += containers.len();
                if let Some(cache_key) = key {
                    let arc = Arc::new(CachedPiece {
                        scan,
                        rules,
                        keyframes,
                        containers,
                        props_snap,
                        layers,
                    });
                    PIECE_CACHE.with(|c| c.borrow_mut().insert(cache_key, Arc::clone(&arc)));
                    resolved.push(ResolvedPiece::Cached(arc));
                } else {
                    resolved.push(ResolvedPiece::Owned {
                        scan,
                        rules,
                        keyframes,
                        containers,
                        props_snap,
                        layers,
                    });
                }
            }
        }
    }

    let layer_remaps: Vec<Vec<u32>> = if layer_pieces > 1 {
        let mut merger = diting_css::LayerMerger::with_capacity(resolved.len());
        for res in &resolved {
            match res {
                ResolvedPiece::Cached(c) => merger.push(&c.layers.table),
                ResolvedPiece::Owned { layers, .. } => merger.push(&layers.table),
            };
        }
        merger.finalize()
    } else {
        Vec::new()
    };

    let mut all_rules = Vec::with_capacity(total_rules);
    let mut all_keyframes = diting_css::KeyframesMap::new();
    let mut all_containers = Vec::with_capacity(total_containers);
    let mut prop_snaps: Vec<diting_css::props::RegistrySnapshot> = Vec::new();

    for (idx, (piece, res)) in pieces.iter().zip(resolved).enumerate() {
        let has_media_wrap = piece.media().is_some();
        let r_start = all_rules.len();
        let c_start = all_containers.len();
        match res {
            ResolvedPiece::Cached(c) => {
                if !has_media_wrap
                    && c.scan.has_group_at_rule
                    && c.keyframes.keys().any(|k| all_keyframes.contains_key(k))
                {
                    return parse_concatenated(
                        pieces,
                        css_bytes,
                        viewport,
                        media_type,
                        media_overrides,
                        reg_props_snap,
                    );
                }
                all_rules.extend(c.rules.iter().cloned());
                all_containers.extend(c.containers.iter().cloned());
                if layer_pieces > 1 && !c.layers.is_empty() {
                    c.layers.apply_remap(
                        &mut all_rules[r_start..],
                        &mut all_containers[c_start..],
                        &layer_remaps[idx],
                    );
                }
                if has_media_wrap {
                    for (k, v) in &c.keyframes {
                        all_keyframes.entry(k.clone()).or_insert_with(|| v.clone());
                    }
                } else {
                    for (k, v) in &c.keyframes {
                        all_keyframes.insert(k.clone(), v.clone());
                    }
                }
                if c.scan.has_property && !c.props_snap.is_empty() {
                    prop_snaps.push(c.props_snap.clone());
                }
            }
            ResolvedPiece::Owned {
                scan,
                rules,
                keyframes,
                containers,
                props_snap,
                layers,
            } => {
                if !has_media_wrap
                    && scan.has_group_at_rule
                    && keyframes.keys().any(|k| all_keyframes.contains_key(k))
                {
                    return parse_concatenated(
                        pieces,
                        css_bytes,
                        viewport,
                        media_type,
                        media_overrides,
                        reg_props_snap,
                    );
                }
                all_rules.extend(rules);
                all_containers.extend(containers);
                if layer_pieces > 1 && !layers.is_empty() {
                    layers.apply_remap(
                        &mut all_rules[r_start..],
                        &mut all_containers[c_start..],
                        &layer_remaps[idx],
                    );
                }
                if has_media_wrap {
                    for (k, v) in keyframes {
                        all_keyframes.entry(k).or_insert(v);
                    }
                } else {
                    all_keyframes.extend(keyframes);
                }
                if scan.has_property && !props_snap.is_empty() {
                    prop_snaps.push(props_snap);
                }
            }
        }
    }

    let merged_props = match prop_snaps.len() {
        0 => diting_css::props::RegistrySnapshot::default(),
        1 => prop_snaps.pop().unwrap(),
        _ => {
            let refs: Vec<&diting_css::props::RegistrySnapshot> = prop_snaps[1..].iter().collect();
            diting_css::props::merge_snapshots(&prop_snaps[0], &refs)
        }
    };
    diting_css::props::restore_snapshot(&merged_props);
    diting_css::props::sync_js_entries(reg_props_snap);
    let final_snap = diting_css::props::registry_snapshot();

    #[cfg(test)]
    LAST_PIECE_CACHE_STATS.with(|c| c.set((cache_hits, cache_misses)));
    let _ = (cache_hits, cache_misses);

    Arc::new((all_rules, all_keyframes, all_containers, final_snap))
}

/// Collect shadow-tree scoped stylesheets, honoring both `adoptedStyleSheets`
/// (`\0adopted_shadow:{host_nid}`) and CSSOM edits to `<style>` elements
/// (`\0style:{style_nid}`).
#[cfg(feature = "screenshot")]
pub(in crate::ops) fn collect_shadow_groups(
    dom: &DomTree,
    ext_map: &HashMap<String, String>,
) -> Vec<(String, Vec<NodeId>)> {
    if !dom.has_connected_shadow_roots() {
        return Vec::new();
    }
    let mut adopted_shadow_by_host: HashMap<u32, String> = HashMap::new();
    let mut edited_styles: HashMap<u32, String> = HashMap::new();
    for (k, v) in ext_map.iter() {
        if let Some(rest) = k.strip_prefix("\u{0}adopted_shadow:") {
            if let Ok(hnid) = rest.parse::<u32>()
                && !v.is_empty()
            {
                adopted_shadow_by_host.insert(hnid, v.clone());
            }
        } else if let Some(rest) = k.strip_prefix("\u{0}style:")
            && let Ok(snid) = rest.parse::<u32>()
            && let Some(ed) = v.strip_prefix('\u{2}')
        {
            edited_styles.insert(snid, ed.to_string());
        }
    }
    diting_layout::shadow_scoped_style_roots_with_edits(
        dom,
        &adopted_shadow_by_host,
        &edited_styles,
    )
}

#[cfg(feature = "screenshot")]
#[derive(Clone)]
pub(in crate::ops) enum IframeSheetRef {
    Style(NodeId),
    Link(NodeId, String),
}

#[cfg(feature = "screenshot")]
struct IframeSheetScan {
    tree_id: u64,
    root: NodeId,
    within_ss_epoch: u64,
    refs: Vec<IframeSheetRef>,
}

#[cfg(feature = "screenshot")]
thread_local! {
    static IFRAME_SHEET_SCAN_CACHE: std::cell::RefCell<Vec<IframeSheetScan>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(feature = "screenshot")]
pub(super) fn clear_iframe_sheet_scan_cache() {
    IFRAME_SHEET_SCAN_CACHE.with(|c| c.borrow_mut().clear());
}

#[cfg(feature = "screenshot")]
fn scan_iframe_sheet_refs(dom: &DomTree, root: NodeId) -> Vec<IframeSheetRef> {
    let view = dom.read_view();
    let max_nodes = view.node_slot_count();
    let mut refs = Vec::new();
    let Some(root_node) = view.get(root) else {
        return refs;
    };
    let mut stack = Vec::new();
    let push_kids = |mut c: Option<NodeId>, stack: &mut Vec<NodeId>| {
        let mut n = 0usize;
        while let Some(cid) = c {
            n += 1;
            if n > max_nodes {
                break;
            }
            stack.push(cid);
            c = view.get(cid).and_then(|cn| cn.prev_sibling);
        }
    };
    push_kids(root_node.last_child, &mut stack);
    let mut steps = 0usize;
    while let Some(cur) = stack.pop() {
        steps += 1;
        if steps > max_nodes {
            break;
        }
        let Some(node) = view.get(cur) else { continue };
        if let Some(el) = node.as_element() {
            let local = el.local.as_str();
            if local.eq_ignore_ascii_case("style") {
                refs.push(IframeSheetRef::Style(cur));
            } else if local.eq_ignore_ascii_case("link")
                && node.get_attribute("disabled").is_none()
                && let Some(rel) = node.get_attribute("rel")
                && rel
                    .split_ascii_whitespace()
                    .any(|t| t.eq_ignore_ascii_case("stylesheet"))
                && !rel
                    .split_ascii_whitespace()
                    .any(|t| t.eq_ignore_ascii_case("alternate"))
                && let Some(href) = node.get_attribute("href")
                && !href.is_empty()
            {
                refs.push(IframeSheetRef::Link(cur, href.to_string()));
            }
        }
        push_kids(node.last_child, &mut stack);
    }
    refs
}

/// Borrow cached `<style>` / `<link rel="stylesheet">` refs of an iframe subtree (4-slot LRU).
#[cfg(feature = "screenshot")]
pub(in crate::ops) fn with_iframe_sheet_refs<R>(
    dom: &DomTree,
    root: NodeId,
    f: impl FnOnce(&[IframeSheetRef]) -> R,
) -> R {
    let (tree_id, within_ss_epoch) = (dom.tree_id(), dom.within_stylesheet_epoch());
    IFRAME_SHEET_SCAN_CACHE.with(|cell| {
        let mut guard = cell.borrow_mut();
        let idx = if let Some(p) = guard.iter().position(|c| {
            c.tree_id == tree_id && c.root == root && c.within_ss_epoch == within_ss_epoch
        }) {
            p
        } else {
            let refs = scan_iframe_sheet_refs(dom, root);
            if let Some(p) = guard
                .iter()
                .position(|c| c.tree_id == tree_id && c.root == root)
            {
                guard[p].within_ss_epoch = within_ss_epoch;
                guard[p].refs = refs;
                p
            } else {
                if guard.len() >= 4 {
                    guard.remove(0);
                }
                guard.push(IframeSheetScan {
                    tree_id,
                    root,
                    within_ss_epoch,
                    refs,
                });
                guard.len() - 1
            }
        };
        f(&guard[idx].refs)
    })
}

/// Zero-allocation `(style_text_byte_len, has_link_sheets)` for an iframe subtree.
#[cfg(feature = "screenshot")]
pub(super) fn iframe_style_text_meta(dom: &DomTree, root: NodeId) -> (usize, bool) {
    with_iframe_sheet_refs(dom, root, |refs| {
        let view = dom.read_view();
        let max_nodes = view.node_slot_count();
        let (mut total, mut has_links) = (0usize, false);
        for entry in refs {
            match entry {
                IframeSheetRef::Style(cur) => {
                    let mut child = view.get(*cur).and_then(|n| n.first_child);
                    let mut steps = 0usize;
                    while let Some(cid) = child {
                        steps += 1;
                        if steps > max_nodes {
                            break;
                        }
                        let Some(cn) = view.get(cid) else { break };
                        if let diting_dom::NodeData::Text { contents } = &cn.data {
                            total = total.saturating_add(contents.len());
                        }
                        child = cn.next_sibling;
                    }
                }
                IframeSheetRef::Link(..) => has_links = true,
            }
        }
        (total, has_links)
    })
}

/// Collect CSS text for an iframe subtree in document order.
#[cfg(feature = "screenshot")]
pub(in crate::ops) fn collect_iframe_css(
    dom: &DomTree,
    root: NodeId,
    ext_map: &HashMap<String, String>,
) -> String {
    let iframe_base = ext_map
        .get(&format!("\u{0}iframe_base:{}", root.raw()))
        .and_then(|b| url::Url::parse(b).ok());
    let mut css = String::new();
    with_iframe_sheet_refs(dom, root, |refs| {
        for entry in refs {
            match entry {
                IframeSheetRef::Style(cur) => {
                    if let Some(ed) = ext_map
                        .get(&format!("\u{0}style:{}", cur.raw()))
                        .and_then(|v| v.strip_prefix('\u{2}'))
                    {
                        css.push_str(ed);
                    } else {
                        css.push_str(&dom.text_content(*cur));
                    }
                    css.push('\n');
                }
                IframeSheetRef::Link(_, raw_href) => {
                    let href = raw_href.trim();
                    if href.is_empty() {
                        continue;
                    }
                    let abs = iframe_base
                        .as_ref()
                        .and_then(|b| b.join(href).ok())
                        .map(|u| u.to_string())
                        .or_else(|| {
                            (href.starts_with("http://") || href.starts_with("https://"))
                                .then(|| href.to_string())
                        });
                    if let Some(abs_url) = abs
                        && let Some(sheet_css) = ext_map.get(&abs_url)
                    {
                        css.push_str(sheet_css);
                        css.push('\n');
                    }
                }
            }
        }
    });
    if let Some(adopted) = ext_map.get(&format!("\u{0}adopted_iframe:{}", root.raw()))
        && !adopted.is_empty()
    {
        css.push_str(adopted);
        css.push('\n');
    }
    css
}

/// Strict W3C `xml-stylesheet` `PseudoAtts` parser for `data:text/css,...` PIs.
#[cfg(feature = "screenshot")]
fn extract_valid_xml_stylesheet_data_css(raw: &str) -> Option<String> {
    let attrs = diting_webidl::parse_xml_stylesheet_pseudo_attrs(raw)?;
    let mut href: Option<String> = None;
    let mut ty: Option<String> = None;
    for (name, val) in attrs {
        if name == "href" {
            href = Some(val);
        } else if name == "type" {
            ty = Some(val);
        }
    }
    if let Some(ref t) = ty
        && !t.is_empty()
        && !t.eq_ignore_ascii_case("text/css")
    {
        return None;
    }
    let h = href?;
    let rest = h.strip_prefix("data:")?;
    let (meta, body) = rest.split_once(',')?;
    if !meta.to_ascii_lowercase().starts_with("text/css") {
        return None;
    }
    Some(body.to_string())
}
