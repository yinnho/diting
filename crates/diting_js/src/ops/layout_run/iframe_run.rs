//! Style-only and full-layout runs over orphan fabricated `<iframe>` subtrees.
//!
//! Split out of [`super`] so main-document layout orchestration and iframe
//! subdocument caching stay in cohesive modules.

#![cfg(feature = "screenshot")]

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use diting_dom::{DomTree, NodeId};
use diting_webidl::layout_host::IframeVpLookup;

use super::super::JsState;
use super::super::dom_style::{
    SharedStylesRef, materialize_shared_styles, pack_local_geom_rc, pack_rects_rc,
};
use super::incremental::subtree_doc_root;
use super::sheet_cache;
use super::{LayoutIdentity, LayoutRun};

/// Maximum number of cached iframe viewports kept per realm.
const MAX_IFRAME_VP_CACHE: usize = 16;

/// Resolve any ShadowRoot or nested node inside an iframe to its owning iframe
/// root (`<html>`) so iframe caches and `within_match_cache` never thrash per ShadowRoot.
#[inline]
fn canonical_iframe_root(dom: &DomTree, root: NodeId) -> NodeId {
    if dom.shadow_host(root).is_some() || dom.with_node(root, |n| n.parent).flatten().is_some() {
        subtree_doc_root(dom, root)
    } else {
        root
    }
}

pub(super) use super::session_slot::{
    lazy_upgrade_main_paint, run_main_inc_solve, run_main_inc_styles,
};

/// Revision token for `iframe_vp_cache`:
/// - `drop_layout()`, `release_layout_run_quiet()`, and `purge_iframe_caches()`
///   all clear `iframe_vp_cache` directly whenever main-document geometry, fonts,
///   stylesheets, media env, or viewport change, and `dom.main_doc_layout_epoch()`
///   bumps on every main-doc DOM/attribute/stylesheet mutation.
/// - `drop_canvas_paint` only bumps `layout_rev` (never `css_style_rev`), and
///   `drop_iframe_layout` touches neither. Keying on `layout_rev` thrashed
///   `iframe_vp_cache` on every `<canvas>` draw inside an iframe (Perf-Dashboard,
///   Charts) and on every paint-only tick.
/// - Track `css_style_rev` only while a main-document CSS animation/transition
///   clock is active; otherwise return `0` so canvas draws and iframe-internal
///   mutations never evict a valid host `<iframe>` viewport measurement.
#[inline]
fn iframe_vp_host_rev(gs: &JsState, dom: &DomTree) -> u64 {
    let main_anim_active = (gs.effective_css_time().is_some()
        && gs.layout_cache.borrow().as_ref().is_none_or(|(_, run)| {
            run.2.len() > 256 || run.2.values().any(|s| s.animation.is_some())
        }))
        || (gs.has_css_transitions.get()
            && gs
                .css_transitions
                .borrow()
                .iter()
                .any(|tr| dom.is_connected(NodeId::new(tr.nid as u32))));
    if main_anim_active {
        gs.css_style_rev.get() | (1u64 << 63)
    } else {
        0
    }
}

/// Pure-Rust iframe viewport lookup keyed on `(iframe_root, host_layout_epoch,
/// host_main_anim_rev, host_viewport)`.
pub(crate) fn lookup_iframe_viewport(gs: &JsState, dom: &DomTree, nid: NodeId) -> IframeVpLookup {
    if dom.is_connected(nid) {
        return IframeVpLookup::MainDoc;
    }
    let root = subtree_doc_root(dom, nid);
    if root == dom.document() {
        return IframeVpLookup::MainDoc;
    }
    if dom.is_subdoc_root(root) {
        let host_epoch = dom.main_doc_layout_epoch();
        let host_rev = iframe_vp_host_rev(gs, dom);
        let (vwb, vhb) = (gs.viewport.0.to_bits(), gs.viewport.1.to_bits());
        let cache = gs.iframe_vp_cache.borrow();
        if let Some(&(w, h, no_scroll, ep, rev, cvw, cvh)) = cache.get(&root)
            && ep == host_epoch
            && rev == host_rev
            && cvw == vwb
            && cvh == vhb
        {
            return IframeVpLookup::CachedIframe {
                root_nid: root.raw() as i32,
                w,
                h,
                no_scroll,
            };
        }
    }
    IframeVpLookup::UncachedSubtree {
        root_nid: root.raw() as i32,
    }
}

/// Store a freshly measured 1-level iframe viewport `(w, h, no_scroll)` stamped
/// with the current host document layout epoch/rev and viewport.
pub(crate) fn store_iframe_viewport(
    gs: &JsState,
    dom: &DomTree,
    root: NodeId,
    w: f32,
    h: f32,
    no_scroll: bool,
) {
    let root = canonical_iframe_root(dom, root);
    if root == dom.document() || !dom.is_subdoc_root(root) {
        return;
    }
    if !w.is_finite() || !h.is_finite() || w < 0.0 || h < 0.0 {
        return;
    }
    if gs.layout_burst_borrowed.get() && (w - 300.0).abs() < 0.01 && (h - 150.0).abs() < 0.01 {
        return;
    }
    let host_epoch = dom.main_doc_layout_epoch();
    let host_rev = iframe_vp_host_rev(gs, dom);
    let (vwb, vhb) = (gs.viewport.0.to_bits(), gs.viewport.1.to_bits());
    let mut cache = gs.iframe_vp_cache.borrow_mut();
    if cache.len() >= MAX_IFRAME_VP_CACHE && !cache.contains_key(&root) {
        cache.clear();
    }
    cache.insert(root, (w, h, no_scroll, host_epoch, host_rev, vwb, vhb));
}

/// Synchronously purge all layout, style, viewport, sheet-parse, and thread-local
/// geometry caches owned by an unloaded or navigated iframe rooted at `old_root`.
pub(crate) fn purge_iframe_caches(gs: &JsState, old_root: NodeId) {
    if gs
        .iframe_layout_cache
        .borrow()
        .as_ref()
        .is_some_and(|(_, r, ..)| *r == old_root)
    {
        *gs.iframe_layout_cache.borrow_mut() = None;
    }
    if gs
        .iframe_style_cache
        .borrow()
        .as_ref()
        .is_some_and(|(_, r, ..)| *r == old_root)
    {
        *gs.iframe_style_cache.borrow_mut() = None;
    }
    gs.iframe_vp_cache.borrow_mut().remove(&old_root);
    // Reset main-doc burst cooldown so a replacement iframe inserted right
    // after teardown immediately measures its real host box instead of falling
    // back to 300x150 against a borrowed pre-teardown layout cache.
    gs.last_layout_solve_at.set(None);
    if gs.layout_burst_borrowed.replace(false) {
        *gs.layout_cache.borrow_mut() = None;
    }
    // Keep Tier 2 `gs.iframe_sheet_parse_cache` across iframe reload/teardown
    // (content-addressed, zero DOM refs; reclaimed by `release_layout_quiet`).
    gs.incremental_sessions.borrow_mut().purge_iframe(old_root);
    let mut snap = gs.scroll_snap_css_cache.borrow_mut();
    if snap.1.is_some_and(|(r, ..)| r == old_root) {
        snap.1 = None;
    }
    drop(snap);
    purge_thread_iframe_caches_for_root(old_root);
    if let Some(dom) = gs.dom.as_ref() {
        dom.invalidate_iframe_subtree_caches(old_root);
        diting_layout::purge_iframe_style_memo(dom, old_root);
    }
    if gs.image_decode_cache.rgba_cached_bytes() > 0 {
        gs.image_decode_cache.clear_rgba();
    }
    super::super::storage::trim_image_bytes_on_iframe_unload(gs);
    gs.web_fonts.borrow_mut().purge_iframe_doc(old_root.raw());
    diting_layout::text::trim_thread_text_caches();
}

type CachedIframePackedGeom = (
    u64,
    Rc<HashMap<NodeId, [f32; 4]>>,
    Vec<NodeId>,
    Rc<HashMap<NodeId, ([f32; 4], [f32; 6])>>,
    (f32, f32),
);

struct IframeGeomCacheEntry {
    tree_id: u64,
    root: NodeId,
    struct_epoch: u64,
    vwb: u32,
    vhb: u32,
    sb_hidden: bool,
    web_fonts_key: u64,
    eff_base: String,
    ident: LayoutIdentity,
    solved: diting_layout::SolvedGeometry,
    cached_geom: Option<CachedIframePackedGeom>,
}

#[derive(PartialEq, Eq)]
struct IframeSheetFastKey {
    tree_id: u64,
    root: NodeId,
    within_ss_epoch: u64,
    style_text_len: usize,
    ext_fp: (usize, usize, u64),
    vw_bits: u32,
    vh_bits: u32,
    media_hash: u64,
    doc_url: String,
}

struct IframeSheetFastVal {
    css_key: u64,
    font_hint_key: u64,
    has_scroll_snap_box_css: bool,
    parsed: super::super::state::ParsedShadowSheet,
}

type IframeCssParseLruEntry = ((u64, u64), super::super::state::ParsedShadowSheet, bool);

thread_local! {
    static IFRAME_GEOM_CACHE: std::cell::RefCell<Option<IframeGeomCacheEntry>> =
        const { std::cell::RefCell::new(None) };
    static IFRAME_SHEET_FAST_CACHE: std::cell::RefCell<Vec<(IframeSheetFastKey, IframeSheetFastVal)>> =
        const { std::cell::RefCell::new(Vec::new()) };
    static IFRAME_CSS_PARSE_LRU: std::cell::RefCell<Vec<IframeCssParseLruEntry>> =
        const { std::cell::RefCell::new(Vec::new()) };
    static EMPTY_LAYOUT_MARKER: Rc<LayoutRun> = Rc::new((
        Rc::new(HashMap::new()),
        Vec::new(),
        Default::default(),
        Vec::new(),
        Rc::new(HashMap::new()),
        Vec::new(),
        Vec::new(),
    ));
    static EMPTY_STYLE_MARKER: Rc<diting_layout::SharedStyleMap> = Rc::new(Default::default());
}

pub(crate) fn clear_thread_iframe_geom_cache() {
    IFRAME_GEOM_CACHE.with(|c| *c.borrow_mut() = None);
}

pub(super) fn clear_thread_iframe_caches() {
    IFRAME_GEOM_CACHE.with(|c| *c.borrow_mut() = None);
    IFRAME_SHEET_FAST_CACHE.with(|c| c.borrow_mut().clear());
    IFRAME_CSS_PARSE_LRU.with(|c| c.borrow_mut().clear());
    super::session_slot::clear_thread_shadow_groups_cache();
    diting_layout::StyleTree::clear_thread_share_cache();
    diting_dom::selector::clear_thread_rule_index_cache();
    sheet_cache::clear_iframe_sheet_scan_cache();
    super::svg_geom::clear_thread_svg_geom_cache();
}

/// Synchronously purge thread-local iframe geometry and stylesheet caches
/// belonging to an unloaded or navigated iframe rooted at `old_root`.
pub(super) fn purge_thread_iframe_caches_for_root(old_root: NodeId) {
    IFRAME_GEOM_CACHE.with(|c| {
        let drop_it = c.borrow().as_ref().is_some_and(|e| e.root == old_root);
        if drop_it {
            *c.borrow_mut() = None;
        }
    });
    IFRAME_SHEET_FAST_CACHE.with(|c| {
        c.borrow_mut().retain(|(k, _)| k.root != old_root);
    });
    super::session_slot::purge_thread_shadow_groups_cache_for_root(old_root);
    sheet_cache::clear_iframe_sheet_scan_cache();
    super::svg_geom::purge_thread_svg_geom_cache_for_root(old_root);
}

/// Parse the `"w,h[,noscroll]"` viewport the JS side measured for the iframe
/// element on the host page (arg2 of the iframe layout ops). Anything
/// unparseable or non-positive falls back to the CSS default replaced box
/// `300x150` — the same box the fabricated `_IframeWindow` publishes before
/// layout exists.
pub(crate) fn parse_iframe_viewport_opts(arg2: &str) -> (f32, f32, bool) {
    let mut it = arg2.split(',');
    let w = it.next().and_then(|s| s.parse::<f32>().ok());
    let h = it.next().and_then(|s| s.parse::<f32>().ok());
    let no_scroll = it.next().is_some_and(|s| s.trim() == "noscroll");
    match (w, h) {
        (Some(w), Some(h)) if w > 0.0 && h > 0.0 => (w, h, no_scroll),
        _ => (300.0, 150.0, no_scroll),
    }
}

fn has_scroll_snap_css_fast(css: &str) -> bool {
    let bytes = css.as_bytes();
    let len = bytes.len();
    if len < 13 {
        return false;
    }
    // Both "scroll-margin" (len 13) and "scroll-padding" (len 14) share ASCII
    // '-' at offset 6; jump directly between '-' occurrences in one pass.
    let mut off = 0usize;
    while let Some(rel) = css[off..].find('-') {
        let dash = off + rel;
        if dash >= 6
            && bytes[dash - 6..dash].eq_ignore_ascii_case(b"scroll")
            && ((dash + 7 <= len && bytes[dash + 1..dash + 7].eq_ignore_ascii_case(b"margin"))
                || (dash + 8 <= len && bytes[dash + 1..dash + 8].eq_ignore_ascii_case(b"padding")))
        {
            return true;
        }
        off = dash + 1;
    }
    false
}

const IFRAME_CSS_PARSE_LRU_CAP: usize = 24;
const IFRAME_CSS_PARSE_LRU_MAX_TOTAL_RULES: usize = 40_000;

fn push_iframe_css_parse_lru(entry: IframeCssParseLruEntry) {
    let incoming_rules = entry.1.0.len();
    IFRAME_CSS_PARSE_LRU.with(|c| {
        let mut v = c.borrow_mut();
        let mut total_rules: usize = v.iter().map(|(_, p, _)| p.0.len()).sum();
        while !v.is_empty()
            && (v.len() >= IFRAME_CSS_PARSE_LRU_CAP
                || total_rules.saturating_add(incoming_rules)
                    > IFRAME_CSS_PARSE_LRU_MAX_TOTAL_RULES)
        {
            let (_, evicted, _) = v.remove(0);
            total_rules = total_rules.saturating_sub(evicted.0.len());
        }
        v.push(entry);
    });
}

fn iframe_parse_css(
    gs: &JsState,
    css: &str,
    vw: f32,
    vh: f32,
) -> (u64, super::super::state::ParsedShadowSheet, bool) {
    use std::hash::{Hash, Hasher};
    let mut h1 = rustc_hash::FxHasher::with_seed(0x6966_7263_7373_3131usize);
    let mut h2 = rustc_hash::FxHasher::with_seed(0x9e37_79b9_7f4a_7c15usize);
    let is_print = matches!(gs.media_type, diting_css::CssMediaType::Print);
    css.hash(&mut h1);
    css.len().hash(&mut h1);
    vw.to_bits().hash(&mut h1);
    vh.to_bits().hash(&mut h1);
    is_print.hash(&mut h1);
    gs.media_overrides.features.hash(&mut h1);
    let k1 = h1.finish();
    // Second independent hash over length + sampled/reversed framing + tail so
    // LRU lookup has 128-bit collision resistance while staying ~6x faster than SipHash.
    css.len().hash(&mut h2);
    vw.to_bits().hash(&mut h2);
    vh.to_bits().hash(&mut h2);
    is_print.hash(&mut h2);
    gs.media_overrides.features.hash(&mut h2);
    css.as_bytes().hash(&mut h2);
    let k2 = h2.finish();
    let lru_key = (k1, k2);
    let key = match k1 ^ k2.rotate_left(29) {
        0 => 1,
        k => k,
    };
    if let Some((hit, has_snap)) = IFRAME_CSS_PARSE_LRU.with(|c| {
        let mut v = c.borrow_mut();
        v.iter().position(|(k, _, _)| *k == lru_key).map(|pos| {
            let entry = v.remove(pos);
            let arc = std::sync::Arc::clone(&entry.1);
            let snap = entry.2;
            v.push(entry);
            (arc, snap)
        })
    }) {
        let already_cached = gs
            .iframe_sheet_parse_cache
            .borrow()
            .as_ref()
            .is_some_and(|(k, _)| *k == key);
        if !already_cached {
            *gs.iframe_sheet_parse_cache.borrow_mut() = Some((key, std::sync::Arc::clone(&hit)));
        }
        return (key, hit, has_snap);
    }
    if let Some(hit) = gs
        .iframe_sheet_parse_cache
        .borrow()
        .as_ref()
        .and_then(|(k, a)| (*k == key).then(|| std::sync::Arc::clone(a)))
    {
        let has_snap = has_scroll_snap_css_fast(css);
        push_iframe_css_parse_lru((lru_key, std::sync::Arc::clone(&hit), has_snap));
        return (key, hit, has_snap);
    }
    *gs.iframe_sheet_parse_cache.borrow_mut() = None;
    let has_snap = has_scroll_snap_css_fast(css);
    let parsed = diting_css::props::with_session_props(None, &[], || {
        let (mut rules, mut keyframes) = diting_css::parse_stylesheet_timed_with(
            css,
            (vw, vh),
            gs.media_type,
            &gs.media_overrides,
        );
        rules.shrink_to_fit();
        keyframes.shrink_to_fit();
        std::sync::Arc::new((rules, keyframes, diting_css::props::registry_snapshot()))
    });
    push_iframe_css_parse_lru((lru_key, std::sync::Arc::clone(&parsed), has_snap));
    *gs.iframe_sheet_parse_cache.borrow_mut() = Some((key, std::sync::Arc::clone(&parsed)));
    (key, parsed, has_snap)
}

fn iframe_media_hash(gs: &JsState) -> u64 {
    if gs.media_overrides.features.is_empty() {
        return u64::from(matches!(gs.media_type, diting_css::CssMediaType::Print));
    }
    use std::hash::{Hash, Hasher};
    let mut h = rustc_hash::FxHasher::default();
    matches!(gs.media_type, diting_css::CssMediaType::Print).hash(&mut h);
    gs.media_overrides.features.hash(&mut h);
    let out = h.finish();
    if out <= 1 { out.wrapping_add(2) } else { out }
}

fn iframe_font_hint_key_from(
    tree_id: u64,
    root: NodeId,
    within_ss_epoch: u64,
    style_text_len: usize,
    ext_fp: (usize, usize, u64),
    doc_url: &str,
) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    tree_id.hash(&mut h);
    root.raw().hash(&mut h);
    within_ss_epoch.hash(&mut h);
    style_text_len.hash(&mut h);
    ext_fp.hash(&mut h);
    doc_url.hash(&mut h);
    h.finish()
}

#[inline]
fn iframe_scoped_ext_fp(
    gs: &JsState,
    dom: &DomTree,
    root: NodeId,
    has_links: bool,
) -> (usize, usize, u64) {
    let ext = gs.ext_sheets.borrow();
    if has_links || dom.has_doc_adopted_sheets(root) {
        return sheet_cache::ext_sheets_fingerprint(&ext);
    }
    if ext.is_empty() {
        return (0, 0, 0);
    }
    if ext.len() <= 16
        && !ext
            .keys()
            .any(|k| k.starts_with("\u{0}style:") || k.starts_with("\u{0}adopted_iframe:"))
    {
        return (0, 0, 0);
    }
    sheet_cache::ext_sheets_fingerprint(&ext)
}

pub(super) fn iframe_font_hint_key(gs: &JsState, dom: &DomTree, root: NodeId) -> u64 {
    let (style_text_len, has_links) = sheet_cache::iframe_style_text_meta(dom, root);
    let ext_fp = if has_links || dom.has_doc_adopted_sheets(root) {
        let ext = gs.ext_sheets.borrow();
        sheet_cache::ext_sheets_fingerprint(&ext)
    } else {
        (0, 0, 0)
    };
    let doc_url = gs.document.url();
    iframe_font_hint_key_from(
        dom.tree_id(),
        root,
        dom.within_stylesheet_epoch(),
        style_text_len,
        ext_fp,
        &doc_url,
    )
}

fn iframe_resolve_sheet_fast(
    gs: &JsState,
    dom: &DomTree,
    root: NodeId,
    vw: f32,
    vh: f32,
) -> (u64, u64, super::super::state::ParsedShadowSheet) {
    let tree_id = dom.tree_id();
    let within_ss_epoch = dom.within_stylesheet_epoch();
    let (style_text_len, has_links) = sheet_cache::iframe_style_text_meta(dom, root);
    let doc_url = gs.document.url();
    let media_hash = iframe_media_hash(gs);
    let ext_fp = iframe_scoped_ext_fp(gs, dom, root, has_links);
    let key = IframeSheetFastKey {
        tree_id,
        root,
        within_ss_epoch,
        style_text_len,
        ext_fp,
        vw_bits: vw.to_bits(),
        vh_bits: vh.to_bits(),
        media_hash,
        doc_url,
    };
    if let Some(hit) = IFRAME_SHEET_FAST_CACHE.with(|c| {
        c.borrow()
            .iter()
            .find(|(k, _)| k == &key)
            .map(|(_, v)| (v.css_key, v.font_hint_key, std::sync::Arc::clone(&v.parsed)))
    }) {
        return hit;
    }
    let font_hint_key = iframe_font_hint_key_from(
        key.tree_id,
        key.root,
        key.within_ss_epoch,
        key.style_text_len,
        if has_links || dom.has_doc_adopted_sheets(root) {
            key.ext_fp
        } else {
            (0, 0, 0)
        },
        &key.doc_url,
    );
    let css = {
        let ext = gs.ext_sheets.borrow();
        sheet_cache::collect_iframe_css(dom, root, &ext)
    };
    let (css_key, parsed, has_scroll_snap_box_css) = iframe_parse_css(gs, &css, vw, vh);
    let val = IframeSheetFastVal {
        css_key,
        font_hint_key,
        has_scroll_snap_box_css,
        parsed: Arc::clone(&parsed),
    };
    IFRAME_SHEET_FAST_CACHE.with(|c| {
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
    (css_key, font_hint_key, parsed)
}

/// O(1) scoped check for `scroll-margin` / `scroll-padding` in an iframe's own
/// stylesheets (reading `IFRAME_SHEET_FAST_CACHE` on hit, or `collect_iframe_css`
/// on miss — never scanning `dom.descendants` or unrelated `ext_sheets`).
pub(crate) fn iframe_has_scroll_snap_box_css(gs: &JsState, dom: &DomTree, root: NodeId) -> bool {
    let root = canonical_iframe_root(dom, root);
    let tree_id = dom.tree_id();
    let within_ss_epoch = dom.within_stylesheet_epoch();
    let (style_text_len, has_links) = sheet_cache::iframe_style_text_meta(dom, root);
    let ext_fp = iframe_scoped_ext_fp(gs, dom, root, has_links);
    if let Some(hit) = IFRAME_SHEET_FAST_CACHE.with(|c| {
        c.borrow()
            .iter()
            .find(|(k, _)| {
                k.tree_id == tree_id
                    && k.root == root
                    && k.within_ss_epoch == within_ss_epoch
                    && k.style_text_len == style_text_len
                    && k.ext_fp == ext_fp
            })
            .map(|(_, v)| v.has_scroll_snap_box_css)
    }) {
        return hit;
    }
    let css = {
        let ext = gs.ext_sheets.borrow();
        sheet_cache::collect_iframe_css(dom, root, &ext)
    };
    has_scroll_snap_css_fast(&css)
}

use super::session_slot::ResolvedIframeShadowGroup;

fn iframe_resolve_shadow_groups(
    gs: &JsState,
    dom: &DomTree,
    root: NodeId,
    vw: f32,
    vh: f32,
) -> (u64, Arc<Vec<ResolvedIframeShadowGroup>>, bool) {
    super::session_slot::iframe_resolve_shadow_groups_cached(
        gs,
        dom,
        root,
        vw,
        vh,
        iframe_media_hash(gs),
    )
}

fn sync_iframe_slot_styles(
    slot: &mut super::session_slot::IncrementalSessionSlot,
    dom: &DomTree,
    parsed: &super::super::state::ParsedShadowSheet,
    shadow_groups: &[ResolvedIframeShadowGroup],
    vp: (f32, f32),
    css_key: u64,
) {
    diting_css::props::with_session_props(Some(&parsed.2), &[], || {
        if shadow_groups.is_empty() {
            slot.session
                .sync_styles(dom, &parsed.0, &parsed.1, None, &[], vp, Some(css_key));
            return;
        }
        let any_kf = shadow_groups.iter().any(|(_, sp, _)| !sp.1.is_empty());
        let merged_kf;
        let kf = if any_kf {
            let mut m = parsed.1.clone();
            for (_, sp, _) in shadow_groups {
                m.extend(sp.1.iter().map(|(k, v)| (k.clone(), v.clone())));
            }
            merged_kf = m;
            &merged_kf
        } else {
            &parsed.1
        };
        let sg: Vec<diting_layout::ShadowStyleGroup<'_>> = shadow_groups
            .iter()
            .map(|(k, sp, roots)| diting_layout::ShadowStyleGroup {
                css_key: *k,
                rules: &sp.0,
                roots,
            })
            .collect();
        slot.session.sync_styles_shadow_scoped(
            dom,
            &parsed.0,
            &sg,
            kf,
            None,
            &[],
            vp,
            Some(css_key),
        );
    });
}

fn compute_iframe_styles_fresh(
    gs: &JsState,
    dom: &DomTree,
    root: NodeId,
    vw: f32,
    vh: f32,
) -> (diting_layout::SharedStyleMap, u64, bool) {
    let (css_key, font_hint_key, parsed) = iframe_resolve_sheet_fast(gs, dom, root, vw, vh);
    let (_, shadow_groups, shadow_has_props) = iframe_resolve_shadow_groups(gs, dom, root, vw, vh);
    let props_empty = parsed.2.is_empty() && !shadow_has_props;
    let merged_props = shadow_has_props.then(|| {
        let snaps: Vec<_> = shadow_groups
            .iter()
            .filter_map(|(_, p, _)| (!p.2.is_empty()).then_some(&p.2))
            .collect();
        diting_css::props::merge_snapshots(&parsed.2, &snaps)
    });
    let eff_props = merged_props.as_ref().unwrap_or(&parsed.2);
    let styles_map = diting_css::props::with_session_props(Some(eff_props), &[], || {
        let mut styles_map = if shadow_groups.is_empty() {
            diting_layout::compute_styles_timed_within_cached_shared(
                dom,
                &parsed.0,
                &parsed.1,
                None,
                root,
                &[],
                (vw, vh),
                Some(css_key),
            )
        } else {
            let (mut rules, mut kf) = (parsed.0.clone(), parsed.1.clone());
            let mut ranges = Vec::with_capacity(shadow_groups.len());
            for (_, sp, roots) in shadow_groups.iter() {
                let start = rules.len();
                rules.extend(sp.0.iter().cloned());
                if start < rules.len() {
                    ranges.push((start, rules.len(), roots.clone()));
                }
                kf.extend(sp.1.iter().map(|(k, v)| (k.clone(), v.clone())));
            }
            diting_layout::compute_styles_shadow_scoped_within_cached_shared(
                dom,
                &rules,
                &kf,
                None,
                root,
                &[],
                &ranges,
                (vw, vh),
                Some(css_key),
            )
        };
        if !props_empty {
            for cs in styles_map.values_mut() {
                let fctx = diting_css::FontCtx {
                    own: cs.font_size.unwrap_or(16.0),
                    root: 16.0,
                    viewport_w: vw,
                    viewport_h: vh,
                };
                let miss = diting_css::props::missing_initials_with_fonts(&cs.custom, &fctx);
                if !miss.is_empty() {
                    std::sync::Arc::make_mut(cs).custom.extend(miss);
                }
            }
        }
        styles_map
    });
    (
        styles_map,
        font_hint_key,
        props_empty && shadow_groups.is_empty(),
    )
}

#[inline]
fn is_empty_layout_marker(run: &LayoutRun) -> bool {
    run.0.is_empty() && run.2.is_empty()
}

/// True when the persistent incremental iframe session already holds a fresh
/// layout for `(epoch, root, vw, vh, no_scroll)` and has not been invalidated
/// via [`JsState::drop_iframe_layout`].
pub(crate) fn has_warm_iframe_layout_shared(
    gs: &JsState,
    dom: &DomTree,
    root: NodeId,
    vw: f32,
    vh: f32,
    no_scroll: bool,
) -> bool {
    let root = canonical_iframe_root(dom, root);
    let epoch = dom.within_epoch();
    let (vwb, vhb) = (if no_scroll { -vw } else { vw }.to_bits(), vh.to_bits());
    let cache_fresh = gs
        .iframe_layout_cache
        .borrow()
        .as_ref()
        .is_some_and(|(e, r, cw, ch, ..)| *e == epoch && *r == root && *cw == vwb && *ch == vhb);
    if !cache_fresh {
        return false;
    }
    gs.incremental_sessions
        .borrow()
        .iframe_slot(root)
        .is_some_and(|s| s.layout_ready && s.last_epoch == epoch && s.last_viewport == (vwb, vhb))
}

#[inline]
fn has_materialized_iframe_layout(
    gs: &JsState,
    epoch: u64,
    root: NodeId,
    vwb: u32,
    vhb: u32,
) -> bool {
    gs.iframe_layout_cache
        .borrow()
        .as_ref()
        .is_some_and(|(e, r, cw, ch, _, _, run, _)| {
            *e == epoch && *r == root && *cw == vwb && *ch == vhb && !is_empty_layout_marker(run)
        })
}

fn ensure_iframe_styles_inc(
    gs: &JsState,
    dom: &DomTree,
    root: NodeId,
    vw: f32,
    vh: f32,
    no_scroll: bool,
) -> bool {
    if has_warm_iframe_layout_shared(gs, dom, root, vw, vh, no_scroll) {
        return true;
    }
    let epoch = dom.within_epoch();
    let (vwb, raw_vwb, vhb) = (
        if no_scroll { -vw } else { vw }.to_bits(),
        vw.to_bits(),
        vh.to_bits(),
    );
    if has_materialized_iframe_layout(gs, epoch, root, vwb, vhb) {
        return false;
    }
    let style_cache_fresh = gs
        .iframe_style_cache
        .borrow()
        .as_ref()
        .is_some_and(|(e, r, cw, ch, _)| *e == epoch && *r == root && *cw == raw_vwb && *ch == vhb);
    if style_cache_fresh
        && gs
            .incremental_sessions
            .borrow()
            .iframe_slot(root)
            .is_some_and(|s| s.style_epoch == epoch && s.style_viewport == (raw_vwb, vhb))
    {
        return true;
    }
    let (css_key, _font_hint_key, parsed) = iframe_resolve_sheet_fast(gs, dom, root, vw, vh);
    if !parsed.2.is_empty() {
        return false;
    }
    let (shadow_groups_key, shadow_groups, shadow_has_props) =
        iframe_resolve_shadow_groups(gs, dom, root, vw, vh);
    if shadow_has_props {
        return false;
    }
    *gs.iframe_style_cache.borrow_mut() = None;
    {
        let mut sessions = gs.incremental_sessions.borrow_mut();
        let slot = sessions.iframe_slot_mut(root);
        slot.ensure_style_env(0);
        sync_iframe_slot_styles(slot, dom, &parsed, &shadow_groups, (vw, vh), css_key);
        slot.style_epoch = epoch;
        slot.style_viewport = (raw_vwb, vhb);
        slot.last_shadow_groups_key = shadow_groups_key;
        if slot.last_epoch != epoch {
            slot.layout_ready = false;
        }
    }
    *gs.iframe_style_cache.borrow_mut() = Some((
        epoch,
        root,
        raw_vwb,
        vhb,
        EMPTY_STYLE_MARKER.with(Rc::clone),
    ));
    true
}

/// Zero-clone access to the iframe's persistent `SharedStyleMap` (plus sparse
/// layout style overrides when layout is fresh for the current epoch).
/// Returns `None` for `@property` iframes or materialized paint runs so callers
/// fall back to [`cached_iframe_layout_run`] / [`iframe_styles_only`].
pub(crate) fn with_iframe_styles_shared<R>(
    gs: &JsState,
    dom: &DomTree,
    root: NodeId,
    vw: f32,
    vh: f32,
    no_scroll: bool,
    f: impl FnOnce(SharedStylesRef<'_>) -> R,
) -> Option<R> {
    let root = canonical_iframe_root(dom, root);
    if !ensure_iframe_styles_inc(gs, dom, root, vw, vh, no_scroll) {
        return None;
    }
    let epoch = dom.within_epoch();
    let sessions = gs.incremental_sessions.borrow();
    let slot = sessions.iframe_slot(root)?;
    Some(f(slot.styles_for_epoch(epoch)))
}

fn ensure_iframe_layout_inc(
    gs: &JsState,
    dom: &DomTree,
    root: NodeId,
    vw: f32,
    vh: f32,
    no_scroll: bool,
) -> bool {
    if has_warm_iframe_layout_shared(gs, dom, root, vw, vh, no_scroll) {
        return true;
    }
    let epoch = dom.within_epoch();
    let (vwb, raw_vwb, vhb) = (
        if no_scroll { -vw } else { vw }.to_bits(),
        vw.to_bits(),
        vh.to_bits(),
    );
    if has_materialized_iframe_layout(gs, epoch, root, vwb, vhb) {
        return false;
    }
    let (css_key, font_hint_key, parsed) = iframe_resolve_sheet_fast(gs, dom, root, vw, vh);
    if !parsed.2.is_empty() {
        return false;
    }
    let (shadow_groups_key, shadow_groups, shadow_has_props) =
        iframe_resolve_shadow_groups(gs, dom, root, vw, vh);
    if shadow_has_props {
        return false;
    }
    *gs.iframe_layout_cache.borrow_mut() = None;
    *gs.iframe_style_cache.borrow_mut() = None;
    let fonts = diting_layout::diting_fonts::font_book();
    let sb_hidden = gs.scrollbars_hidden.get() || no_scroll;
    static TRACE_ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let trace = *TRACE_ON.get_or_init(|| std::env::var_os("DITING_LAYOUT_TRACE").is_some());
    let t0 = trace.then(std::time::Instant::now);
    let ink = super::super::fonts::with_doc_web_fonts_keyed(
        gs,
        dom,
        root.raw(),
        Some(font_hint_key),
        || {
            let web_fonts_key = diting_layout::web_fonts::active_web_fonts_key();
            let mut sessions = gs.incremental_sessions.borrow_mut();
            let slot = sessions.iframe_slot_mut(root);
            slot.ensure_full_env(sb_hidden, web_fonts_key, 0);
            let t_st = trace.then(std::time::Instant::now);
            if slot.style_epoch != epoch
                || slot.style_viewport != (raw_vwb, vhb)
                || slot.session.last_css_key() != Some(css_key)
                || slot.last_shadow_groups_key != shadow_groups_key
            {
                sync_iframe_slot_styles(slot, dom, &parsed, &shadow_groups, (vw, vh), css_key);
                slot.last_shadow_groups_key = shadow_groups_key;
            }
            let d_st = t_st.map(|t| t.elapsed());
            let t_ly = trace.then(std::time::Instant::now);
            diting_layout::with_scrollbars_hidden(sb_hidden, || {
                slot.session.sync_layout_incremental(
                    dom,
                    &fonts,
                    (vw, vh),
                    &gs.image_decode_cache,
                    diting_layout::ImageDecodeMode::DimensionsOnly,
                );
            });
            let d_ly = t_ly.map(|t| t.elapsed());
            let t_pk = trace.then(std::time::Instant::now);
            slot.solve_gen = slot.solve_gen.wrapping_add(1);
            if !slot.session.last_used_incremental_solve()
                || slot.session.last_size_changed()
                || !slot.packed_matches_prev(vwb, vhb)
            {
                slot.invalidate_packed();
            }
            slot.session.sync_style_overrides();
            slot.last_epoch = epoch;
            slot.last_viewport = (vwb, vhb);
            slot.layout_ready = true;
            slot.style_epoch = epoch;
            slot.style_viewport = (raw_vwb, vhb);
            slot.dirty_visual_rects.clear();
            slot.dirty_visual_rects.extend(
                slot.session
                    .output()
                    .dirty_visual_rects
                    .iter()
                    .map(|r| [r.x, r.y, r.width, r.height]),
            );
            let d_pk = t_pk.map(|t| t.elapsed());
            let out = slot.session.output();
            if let Some(t0) = t0 {
                eprintln!(
                    "[layout-trace] iframe root={} vp={}x{} ns={} sb={} wf={:#x} sh={} total={:?} st={:?} ly={:?} pk={:?} inc={} dirty_rects={} rects={} taffy_caches={}",
                    root.raw(),
                    vw,
                    vh,
                    no_scroll,
                    sb_hidden,
                    web_fonts_key,
                    shadow_groups.len(),
                    t0.elapsed(),
                    d_st.unwrap_or_default(),
                    d_ly.unwrap_or_default(),
                    d_pk.unwrap_or_default(),
                    slot.session.last_used_incremental_solve(),
                    slot.dirty_visual_rects.len(),
                    out.rects.len(),
                    slot.session.live_taffy_cache_count(),
                );
            }
            out.text_ink_extent
        },
    );
    *gs.iframe_layout_cache.borrow_mut() = Some((
        epoch,
        root,
        vwb,
        vhb,
        false,
        ink,
        EMPTY_LAYOUT_MARKER.with(Rc::clone),
        String::new(),
    ));
    true
}

/// Zero-clone access to an iframe's persistent [`IncrementalLayoutOutput`] and
/// [`SharedStylesRef`] without materializing `HashMap<NodeId, ComputedStyle>`.
pub(crate) fn with_iframe_layout_shared<R>(
    gs: &JsState,
    dom: &DomTree,
    root: NodeId,
    vw: f32,
    vh: f32,
    no_scroll: bool,
    f: impl FnOnce(&diting_layout::IncrementalLayoutOutput, SharedStylesRef<'_>) -> R,
) -> Option<R> {
    let root = canonical_iframe_root(dom, root);
    if !ensure_iframe_layout_inc(gs, dom, root, vw, vh, no_scroll) {
        return None;
    }
    let sessions = gs.incremental_sessions.borrow();
    let slot = sessions.iframe_slot(root)?;
    Some(f(slot.session.output(), slot.shared_styles()))
}

/// Return a warm materialized iframe layout run if one is already cached for
/// `(epoch, root, vw, vh, no_scroll)` without triggering a fresh solve.
pub(crate) fn cached_iframe_layout_run(
    gs: &JsState,
    dom: &DomTree,
    root: NodeId,
    vw: f32,
    vh: f32,
    no_scroll: bool,
) -> Option<std::rc::Rc<LayoutRun>> {
    let root = canonical_iframe_root(dom, root);
    let epoch = dom.within_epoch();
    let (vwb, vhb) = (if no_scroll { -vw } else { vw }.to_bits(), vh.to_bits());
    gs.iframe_layout_cache
        .borrow()
        .as_ref()
        .and_then(|(e, r, cw, ch, _, _, run, _)| {
            (*e == epoch && *r == root && *cw == vwb && *ch == vhb && !is_empty_layout_marker(run))
                .then(|| std::rc::Rc::clone(run))
        })
}

/// Style-only cascade over an orphan iframe subtree, memoized per `(epoch,
/// root, vw, vh)` in [`JsState::iframe_style_cache`]. Avoids running Taffy
/// layout when callers only read non-layout CSS properties or custom properties.
pub(crate) fn iframe_styles_only(
    gs: &JsState,
    dom: &DomTree,
    root: NodeId,
    vw: f32,
    vh: f32,
) -> std::rc::Rc<diting_layout::SharedStyleMap> {
    let root = canonical_iframe_root(dom, root);
    let epoch = dom.within_epoch();
    let (vwb, vhb) = (vw.to_bits(), vh.to_bits());
    if let Some(hit) = gs
        .iframe_style_cache
        .borrow()
        .as_ref()
        .and_then(|(e, r, cw, ch, styles)| {
            (*e == epoch && *r == root && *cw == vwb && *ch == vhb && !styles.is_empty())
                .then(|| std::rc::Rc::clone(styles))
        })
    {
        return hit;
    }
    let styles_map = if ensure_iframe_styles_inc(gs, dom, root, vw, vh, false) {
        let sessions = gs.incremental_sessions.borrow();
        let slot = sessions.iframe_slot(root).expect("ensured above");
        materialize_shared_styles(slot.session.styles(), None)
    } else {
        *gs.iframe_style_cache.borrow_mut() = None;
        compute_iframe_styles_fresh(gs, dom, root, vw, vh).0
    };
    let styles = std::rc::Rc::new(styles_map);
    *gs.iframe_style_cache.borrow_mut() =
        Some((epoch, root, vwb, vhb, std::rc::Rc::clone(&styles)));
    styles
}

/// Full paint-bearing layout run over an orphan iframe subtree (used for
/// screenshot painting in [`super::super::band`]).
pub(crate) fn iframe_layout_run_paint(
    gs: &JsState,
    dom: &DomTree,
    root: NodeId,
    vw: f32,
    vh: f32,
    base_url: Option<&str>,
) -> std::rc::Rc<LayoutRun> {
    iframe_layout_run_inner(gs, dom, root, vw, vh, false, true, false, base_url).0
}

/// Geometry-only style+layout run over an orphan iframe subtree.
pub(crate) fn iframe_layout_run_opts(
    gs: &JsState,
    dom: &DomTree,
    root: NodeId,
    vw: f32,
    vh: f32,
    no_scroll: bool,
) -> std::rc::Rc<LayoutRun> {
    iframe_layout_run_inner(gs, dom, root, vw, vh, no_scroll, false, false, None).0
}

/// Geometry-only style+layout run over an orphan iframe subtree, lazily
/// upgrading to paint collect when `nid` is an `<svg>` descendant whose
/// bounding box is populated by SVG compilation (mirroring main-document
/// [`super::ensure_paint_layout_run`] in `dom_style.rs`).
pub(crate) fn iframe_layout_run_for_node(
    gs: &JsState,
    dom: &DomTree,
    root: NodeId,
    nid: NodeId,
    vw: f32,
    vh: f32,
    no_scroll: bool,
) -> std::rc::Rc<LayoutRun> {
    let run = iframe_layout_run_opts(gs, dom, root, vw, vh, no_scroll);
    if !run.0.contains_key(&nid) && super::super::dom_style::is_svg_descendant(dom, nid) {
        return iframe_layout_run_inner(gs, dom, root, vw, vh, no_scroll, true, false, None).0;
    }
    run
}

/// One style+layout run over an ORPHAN SUBTREE — a fabricated iframe
/// document (obscura #976 family), memoized per (epoch, root, viewport,
/// paint_ready) in [`JsState::iframe_layout_cache`]. When `need_paint` is
/// `false`, decodes image dimensions only and skips paint-item collection
/// (`layout_collect_geometry`) while still returning `text_ink_extent`.
pub(crate) fn iframe_layout_run_opts_with_ink(
    gs: &JsState,
    dom: &DomTree,
    root: NodeId,
    vw: f32,
    vh: f32,
    no_scroll: bool,
    need_paint: bool,
) -> (std::rc::Rc<LayoutRun>, (f32, f32)) {
    iframe_layout_run_inner(gs, dom, root, vw, vh, no_scroll, need_paint, true, None)
}

#[allow(clippy::too_many_arguments)]
fn iframe_layout_run_inner(
    gs: &JsState,
    dom: &DomTree,
    root: NodeId,
    vw: f32,
    vh: f32,
    no_scroll: bool,
    need_paint: bool,
    need_ink: bool,
    base_url: Option<&str>,
) -> (std::rc::Rc<LayoutRun>, (f32, f32)) {
    let root = canonical_iframe_root(dom, root);
    let epoch = dom.within_epoch();
    let (vwb, vhb) = (if no_scroll { -vw } else { vw }.to_bits(), vh.to_bits());
    let doc_fallback = base_url
        .filter(|u| !u.is_empty())
        .is_none()
        .then(|| gs.document.url());
    let eff_base = base_url
        .filter(|u| !u.is_empty())
        .or(doc_fallback.as_deref());
    let eff_base_key = eff_base.unwrap_or("");
    if let Some(hit) = gs.iframe_layout_cache.borrow().as_ref().and_then(
        |(e, r, cw, ch, has_paint, ink, run, cb)| {
            (*e == epoch
                && *r == root
                && *cw == vwb
                && *ch == vhb
                && !is_empty_layout_marker(run)
                && (!need_paint || *has_paint)
                && (!need_ink || ink.0 >= 0.0)
                && cb.as_str() == eff_base_key)
                .then(|| (std::rc::Rc::clone(run), *ink))
        },
    ) {
        return hit;
    }
    if !need_paint
        && base_url.is_none_or(str::is_empty)
        && ensure_iframe_layout_inc(gs, dom, root, vw, vh, no_scroll)
    {
        let (r, po, st, lg, ink) = gs
            .incremental_sessions
            .borrow_mut()
            .iframe_slot_mut(root)
            .pack_output(epoch, vwb, vhb, false);
        let run = Rc::new((r, po, st, Vec::new(), lg, Vec::new(), Vec::new()));
        *gs.iframe_layout_cache.borrow_mut() = Some((
            epoch,
            root,
            vwb,
            vhb,
            false,
            ink,
            Rc::clone(&run),
            eff_base_key.to_string(),
        ));
        return (run, ink);
    }
    if need_paint
        && base_url.is_none_or(str::is_empty)
        && let Some(hit) = super::svg_geom::try_upgrade_warm_iframe_paint(
            gs,
            dom,
            root,
            epoch,
            vw,
            vwb,
            vhb,
            need_ink,
            eff_base_key,
        )
    {
        return hit;
    }
    // Clear stale iframe layout run before rebuilding to avoid 2x peak.
    *gs.iframe_layout_cache.borrow_mut() = None;
    let raw_vwb = vw.to_bits();
    let reused_styles = {
        let mut sc = gs.iframe_style_cache.borrow_mut();
        if sc.as_ref().is_some_and(|(e, r, cw, ch, styles)| {
            *e == epoch && *r == root && *cw == raw_vwb && *ch == vhb && !styles.is_empty()
        }) {
            sc.take().map(|(_, _, _, _, rc)| {
                std::rc::Rc::try_unwrap(rc).unwrap_or_else(|r| (*r).clone())
            })
        } else {
            None
        }
    };
    let (mut styles_map, font_hint_key, can_use_cached_ident) = match reused_styles {
        Some(styles) => (styles, iframe_font_hint_key(gs, dom, root), false),
        None => compute_iframe_styles_fresh(gs, dom, root, vw, vh),
    };
    let fonts = diting_layout::diting_fonts::font_book();
    let tree_id = dom.tree_id();
    let struct_epoch = dom.within_structure_epoch();
    let sb_hidden = gs.scrollbars_hidden.get() || no_scroll;
    let ident = if can_use_cached_ident {
        diting_layout::last_cascade_layout_identity_within(dom, root)
            .unwrap_or_else(|| super::layout_identity(&styles_map))
    } else {
        super::layout_identity(&styles_map)
    };
    let geom_digest = if !need_paint {
        super::svg_geom::iframe_geom_collect_digest(&styles_map)
    } else {
        0
    };
    let ((rects_packed, items, paint_order, local_packed, sticky_spans, scroller_spans), ink) =
        super::super::fonts::with_doc_web_fonts_keyed(
            gs,
            dom,
            root.raw(),
            Some(font_hint_key),
            || {
                let web_fonts_key = diting_layout::web_fonts::active_web_fonts_key();
                let collect_from =
                    |solved: &diting_layout::SolvedGeometry,
                     styles: &diting_layout::SharedStyleMap| {
                        if need_paint {
                            let canvases = gs.canvas_images.borrow();
                            let (
                                rects,
                                items,
                                paint_order,
                                local_geom,
                                sticky_spans,
                                scroller_spans,
                            ) = diting_layout::layout_collect_with_images(
                                dom,
                                styles,
                                &fonts,
                                solved,
                                vw,
                                Some(&canvases),
                            );
                            drop(canvases);
                            let ink = if need_ink {
                                diting_layout::paint::text_ink_extent(&items)
                            } else {
                                (-1.0, -1.0)
                            };
                            (
                                (
                                    pack_rects_rc(rects),
                                    items,
                                    paint_order,
                                    pack_local_geom_rc(local_geom),
                                    sticky_spans,
                                    scroller_spans,
                                ),
                                ink,
                            )
                        } else {
                            let (rects, paint_order, local_geom, ink) =
                                diting_layout::layout_collect_geometry_opts(
                                    dom, styles, &fonts, solved, vw, need_ink,
                                );
                            let stored_ink = if need_ink { ink } else { (-1.0, -1.0) };
                            (
                                (
                                    pack_rects_rc(rects),
                                    Vec::new(),
                                    paint_order,
                                    pack_local_geom_rc(local_geom),
                                    Vec::new(),
                                    Vec::new(),
                                ),
                                stored_ink,
                            )
                        }
                    };
                let reuse = IFRAME_GEOM_CACHE.with(|cell| {
                    cell.borrow().as_ref().is_some_and(|e| {
                        e.tree_id == tree_id
                            && e.root == root
                            && e.struct_epoch == struct_epoch
                            && e.vwb == vwb
                            && e.vhb == vhb
                            && e.sb_hidden == sb_hidden
                            && e.web_fonts_key == web_fonts_key
                            && e.eff_base == eff_base_key
                            && e.ident == ident
                    })
                });
                if reuse {
                    if need_paint {
                        IFRAME_GEOM_CACHE.with(|c| {
                            super::upgrade_solved_images(
                                gs,
                                &mut c.borrow_mut().as_mut().expect("checked").solved,
                            );
                        });
                    }
                    let fast_hit = (!need_paint)
                        .then(|| {
                            IFRAME_GEOM_CACHE.with(|c| {
                                let guard = c.borrow();
                                let e = guard.as_ref().expect("checked");
                                e.solved.annotate_styles_shared(&mut styles_map);
                                e.cached_geom.as_ref().and_then(|(d, r, po, lg, ci)| {
                                    (*d == geom_digest && (!need_ink || ci.0 >= 0.0)).then(|| {
                                        (
                                            (
                                                Rc::clone(r),
                                                Vec::new(),
                                                po.clone(),
                                                Rc::clone(lg),
                                                Vec::new(),
                                                Vec::new(),
                                            ),
                                            *ci,
                                        )
                                    })
                                })
                            })
                        })
                        .flatten();
                    fast_hit.unwrap_or_else(|| {
                        let out = IFRAME_GEOM_CACHE.with(|c| {
                            let guard = c.borrow();
                            let e = guard.as_ref().expect("checked");
                            if need_paint {
                                e.solved.annotate_styles_shared(&mut styles_map);
                            }
                            collect_from(&e.solved, &styles_map)
                        });
                        if !need_paint {
                            IFRAME_GEOM_CACHE.with(|c| {
                                if let Some(e) = c.borrow_mut().as_mut() {
                                    e.cached_geom = Some((
                                        geom_digest,
                                        Rc::clone(&out.0.0),
                                        out.0.2.clone(),
                                        Rc::clone(&out.0.3),
                                        out.1,
                                    ));
                                }
                            });
                        }
                        out
                    })
                } else {
                    IFRAME_GEOM_CACHE.with(|c| *c.borrow_mut() = None);
                    let decode_mode = if need_paint {
                        diting_layout::ImageDecodeMode::FullRgba
                    } else {
                        diting_layout::ImageDecodeMode::DimensionsOnly
                    };
                    let bytes_map = gs.image_bytes.borrow();
                    let net_bytes = (!bytes_map.is_empty()).then_some(&*bytes_map);
                    let solved = diting_layout::with_scrollbars_hidden(sb_hidden, || {
                        diting_layout::layout_solve_rooted_with_cache(
                            dom,
                            &styles_map,
                            &fonts,
                            vw,
                            vh,
                            net_bytes,
                            eff_base,
                            Some(root),
                            Some(&gs.image_decode_cache),
                            decode_mode,
                        )
                    });
                    drop(bytes_map);
                    solved.annotate_styles_shared(&mut styles_map);
                    let out = collect_from(&solved, &styles_map);
                    let cached_geom = (!need_paint).then(|| {
                        (
                            geom_digest,
                            Rc::clone(&out.0.0),
                            out.0.2.clone(),
                            Rc::clone(&out.0.3),
                            out.1,
                        )
                    });
                    IFRAME_GEOM_CACHE.with(|c| {
                        *c.borrow_mut() = Some(IframeGeomCacheEntry {
                            tree_id,
                            root,
                            struct_epoch,
                            vwb,
                            vhb,
                            sb_hidden,
                            web_fonts_key,
                            eff_base: eff_base_key.to_string(),
                            ident,
                            solved,
                            cached_geom,
                        });
                    });
                    out
                }
            },
        );
    let run = std::rc::Rc::new((
        rects_packed,
        paint_order,
        styles_map,
        items,
        local_packed,
        sticky_spans,
        scroller_spans,
    ));
    *gs.iframe_layout_cache.borrow_mut() = Some((
        epoch,
        root,
        vwb,
        vhb,
        need_paint,
        ink,
        std::rc::Rc::clone(&run),
        eff_base_key.to_string(),
    ));
    (run, ink)
}

#[cfg(all(test, feature = "screenshot"))]
mod tests {
    use super::*;
    use diting_dom::{NodeData, parse_html};
    use diting_html5ever::{LocalName, QualName, ns};

    fn make_el(dom: &DomTree, tag: &str, attrs: &[(&str, &str)]) -> NodeId {
        let id = dom.new_node(NodeData::Element {
            name: QualName::new(None, ns!(html), LocalName::from(tag)),
            attrs: Vec::new(),
            template_contents: None,
            mathml_annotation_xml_integration_point: false,
            live_value: None,
            live_checked: None,
            live_indeterminate: false,
        });
        for &(k, v) in attrs {
            dom.set_attribute_noted(id, k, v);
        }
        id
    }

    #[test]
    fn p1_34_iframe_pack_output_after_shared_solve_has_no_ghost_rects_or_dropped_nodes() {
        let dom = parse_html("<!doctype html><html><body></body></html>");
        let root = make_el(&dom, "html", &[("style", "margin:0;padding:0")]);
        let body = make_el(&dom, "body", &[("style", "margin:0;padding:0")]);
        dom.append_child(root, body);
        let keep = make_el(
            &dom,
            "div",
            &[("style", "width:100px;height:30px;background:#111")],
        );
        let to_remove = make_el(
            &dom,
            "div",
            &[("style", "width:100px;height:40px;background:#222")],
        );
        let leaf = make_el(
            &dom,
            "div",
            &[("style", "width:100px;height:20px;color:#333")],
        );
        dom.append_child(body, keep);
        dom.append_child(body, to_remove);
        dom.append_child(body, leaf);

        let gs = JsState::new();

        // E1: pack_output populates `slot.cached_rects` / `slot.packed_revs`.
        {
            let run1 = iframe_layout_run_opts(&gs, &dom, root, 400.0, 300.0, true);
            assert!(run1.0.contains_key(&keep));
            assert!(run1.0.contains_key(&to_remove));
            assert!(run1.0.contains_key(&leaf));
            assert_eq!(run1.0[&keep][2], 100.0);
        }
        // Drop iframe_layout_cache so `Rc::strong_count` on `slot.cached_rects` returns to 1.
        gs.drop_iframe_layout();

        // E2: mutate DOM (remove `to_remove`, add `added`, resize `keep`) and solve via
        // `with_iframe_layout_shared` (which does NOT call `pack_output`).
        dom.remove_child(to_remove);
        dom.set_attribute_noted(keep, "style", "width:220px;height:55px;background:#111");
        let added = make_el(
            &dom,
            "div",
            &[("style", "width:150px;height:45px;background:#444")],
        );
        dom.append_child(body, added);
        let e2_ok = with_iframe_layout_shared(&gs, &dom, root, 400.0, 300.0, true, |out, _| {
            assert!(!out.rects.contains_key(&to_remove));
            assert!(out.rects.contains_key(&added));
            assert_eq!(out.rects[&keep].width, 220.0);
            true
        });
        assert_eq!(e2_ok, Some(true));
        gs.drop_iframe_layout();

        // E3: single-node non-sizing incremental mutation on `leaf`, then `iframe_layout_run_opts`
        // (`pack_output`). Must repack fresh rather than patching E2->E3 onto stale E1 map!
        dom.set_attribute_noted(leaf, "style", "width:100px;height:20px;color:#999");
        let run3 = iframe_layout_run_opts(&gs, &dom, root, 400.0, 300.0, true);
        assert!(
            !run3.0.contains_key(&to_remove),
            "deleted E2 node must not survive as a ghost rect in E3 packed output"
        );
        assert!(
            run3.0.contains_key(&added),
            "added E2 node must not be missing from E3 packed output"
        );
        assert_eq!(
            run3.0[&added][2..4],
            [150.0, 45.0],
            "added E2 node must carry accurate E2 dimensions"
        );
        assert_eq!(
            run3.0[&keep][2..4],
            [220.0, 55.0],
            "resized E2 node must not revert to stale E1 rect"
        );
    }

    #[test]
    fn p1_35_iframe_none_base_url_does_not_poison_subsequent_some_base_url_render() {
        // Valid 1x1 solid bright-red (#eb1919) PNG.
        const RED_PNG: &[u8] = &[
            137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1,
            8, 2, 0, 0, 0, 144, 119, 83, 222, 0, 0, 0, 12, 73, 68, 65, 84, 120, 156, 99, 120, 45,
            41, 9, 0, 3, 16, 1, 30, 56, 130, 246, 148, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96,
            130,
        ];

        clear_thread_iframe_caches();
        let dom = parse_html("<!doctype html><html><body></body></html>");
        let root = make_el(&dom, "html", &[("style", "margin:0;padding:0")]);
        let body = make_el(
            &dom,
            "body",
            &[("style", "margin:0;padding:0;background:#ffffff")],
        );
        let img = make_el(
            &dom,
            "img",
            &[
                ("src", "/red.png"),
                ("width", "40"),
                ("height", "40"),
                ("style", "display:block"),
            ],
        );
        dom.append_child(root, body);
        dom.append_child(body, img);

        let mut gs = JsState::new();
        gs.document.set_url("http://host.example/index.html");
        gs.dom = Some(dom);
        super::super::super::storage::store_image_bytes(
            &mut gs,
            "http://iframe-cdn.example/red.png".to_string(),
            RED_PNG.to_vec(),
        );
        let dom_ref = gs.dom.as_ref().unwrap();

        // Step 1: query geometry AND paint with `base_url = None` (populates both
        // `IFRAME_GEOM_CACHE` and `gs.iframe_layout_cache` under host fallback base).
        let _geom = iframe_layout_run_opts(&gs, dom_ref, root, 80.0, 80.0, false);
        let _paint_none = iframe_layout_run_paint(&gs, dom_ref, root, 80.0, 80.0, None);
        let frame_none = super::super::super::band::band_frame_subdoc_with_base(
            &gs,
            root.raw(),
            None,
            (80.0, 80.0),
            1.0,
        )
        .expect("subdoc frame with None base");
        let idx_none = (20usize * frame_none.width as usize + 20usize) * 4;
        let px_none = &frame_none.rgba[idx_none..idx_none + 4];
        assert!(
            !(px_none[0] > 210 && px_none[1] < 50 && px_none[2] < 50),
            "None base resolves /red.png against host.example (absent), so it should not be red: {px_none:?}"
        );

        // Step 2: WITHOUT mutating DOM, render with `Some("http://iframe-cdn.example/frame.html")`.
        // Must miss the `None`-keyed caches and decode the real red bitmap!
        let frame_some = super::super::super::band::band_frame_subdoc_with_base(
            &gs,
            root.raw(),
            Some("http://iframe-cdn.example/frame.html"),
            (80.0, 80.0),
            1.0,
        )
        .expect("subdoc frame with iframe doc_url base");
        let idx = (20usize * frame_some.width as usize + 20usize) * 4;
        let px = &frame_some.rgba[idx..idx + 4];
        assert!(
            px[0] > 210 && px[1] < 50 && px[2] < 50,
            "base_url=None cache entry must not poison subsequent Some(iframe_doc_url) paint; got {px:?}"
        );
    }

    #[test]
    fn wave23a_iframe_incremental_shadow_style_and_adopted_sheet_isolation() {
        clear_thread_iframe_caches();
        let dom = parse_html("<!doctype html><html><body></body></html>");
        let root = make_el(&dom, "html", &[]);
        let head = make_el(&dom, "head", &[]);
        let outer_style = make_el(&dom, "style", &[]);
        let outer_txt = dom.new_node(diting_dom::NodeData::Text {
            contents: ".box { width: 300px; color: #ff0000; }".into(),
        });
        dom.append_child(outer_style, outer_txt);
        dom.append_child(head, outer_style);
        let body = make_el(&dom, "body", &[("style", "margin:0;padding:0")]);
        let host = make_el(&dom, "x-widget", &[]);
        dom.append_child(root, head);
        dom.append_child(root, body);
        dom.append_child(body, host);

        let sr = dom
            .attach_shadow_root(host, diting_dom::ShadowRootMode::Open)
            .unwrap();
        let inner = make_el(&dom, "div", &[("class", "box")]);
        dom.append_child(sr, inner);

        let gs = JsState::new();
        let sid = {
            let mut store = gs.dom_core.constructed_sheets.borrow_mut();
            let sid = store.alloc_id();
            store.upsert(
                sid,
                ":host { display: block; } .box { width: 120px; height: 40px; color: #008800; }",
                None,
                false,
            );
            sid
        };
        dom.set_shadow_adopted_sheets(sr, &[sid]);

        // Initial style + layout run must apply adopted shadow sheet & block outer `.box`.
        let ok0 = with_iframe_layout_shared(&gs, &dom, root, 400.0, 300.0, true, |out, st| {
            let cs = st.get(&inner).expect("shadow inner styled");
            assert_eq!(
                cs.color,
                Some(diting_css::Color(0, 136, 0, 255)),
                "outer red must not leak into shadow"
            );
            assert_eq!(out.rects[&inner].width, 120.0);
            assert_eq!(out.rects[&inner].height, 40.0);
            true
        });
        assert_eq!(ok0, Some(true));

        // Add a second sibling inside the shadow root and verify incremental layout stays warm.
        let inner2 = make_el(&dom, "div", &[("class", "box")]);
        dom.append_child(sr, inner2);
        let ok1 = with_iframe_layout_shared(&gs, &dom, root, 400.0, 300.0, true, |out, st| {
            assert_eq!(
                st.get(&inner2).unwrap().color,
                Some(diting_css::Color(0, 136, 0, 255))
            );
            assert_eq!(out.rects[&inner2].width, 120.0);
            assert_eq!(out.rects[&inner2].y, 40.0);
            true
        });
        assert_eq!(ok1, Some(true));
        let inc_used = gs
            .incremental_sessions
            .borrow()
            .iframe_slot(root)
            .is_some_and(|s| s.session.last_used_incremental_solve());
        assert!(
            inc_used,
            "shadow DOM append inside iframe must stay incremental"
        );
    }
}
