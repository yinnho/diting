//! Style-only and full-layout runs over orphan fabricated `<iframe>` subtrees.
//!
//! Split out of [`super`] so main-document layout orchestration and iframe
//! subdocument caching stay in cohesive modules.

#[cfg(feature = "screenshot")]
use std::collections::HashMap;
#[cfg(feature = "screenshot")]
use std::rc::Rc;

#[cfg(feature = "screenshot")]
use diting_css::Display;
#[cfg(feature = "screenshot")]
use diting_dom::{DomTree, NodeId};
#[cfg(feature = "screenshot")]
use diting_webidl::layout_host::IframeVpLookup;

#[cfg(feature = "screenshot")]
use super::super::JsState;
#[cfg(feature = "screenshot")]
use super::super::dom_style::{
    SharedStylesRef, materialize_shared_styles, pack_local_geom_rc, pack_rects_rc,
};
#[cfg(feature = "screenshot")]
use super::incremental::subtree_doc_root;
#[cfg(feature = "screenshot")]
use super::sheet_cache;
#[cfg(feature = "screenshot")]
use super::{LayoutIdentity, LayoutRun};

/// Maximum number of cached iframe viewports kept per realm.
#[cfg(feature = "screenshot")]
const MAX_IFRAME_VP_CACHE: usize = 16;

/// Resolve any ShadowRoot or nested node inside an iframe to its owning iframe
/// root (`<html>`) so iframe caches and `within_match_cache` never thrash per ShadowRoot.
#[cfg(feature = "screenshot")]
#[inline]
fn canonical_iframe_root(dom: &DomTree, root: NodeId) -> NodeId {
    if dom.shadow_host(root).is_some() || dom.with_node(root, |n| n.parent).flatten().is_some() {
        subtree_doc_root(dom, root)
    } else {
        root
    }
}

/// Update `gs.css_extent` and clear focus when the focused node or a flat-tree
/// ancestor became `display: none` during an incremental main-doc cascade.
#[cfg(feature = "screenshot")]
fn apply_main_extent_and_focus(
    gs: &JsState,
    dom: &DomTree,
    styles: &diting_layout::SharedStyleMap,
) {
    let mut css_extent = 0.0f64;
    let mut endless_cycle = 0.0f64;
    for cs in styles.values() {
        if let Some(a) = cs.animation.as_ref() {
            if a.iterations.is_finite() {
                css_extent = css_extent.max((a.delay + a.duration * a.iterations) as f64);
            } else {
                endless_cycle = endless_cycle.max((a.delay + a.duration) as f64);
            }
        }
    }
    for tr in gs.css_transitions.borrow().iter() {
        css_extent = css_extent.max(tr.start + (tr.delay + tr.duration) as f64);
    }
    if css_extent <= 0.0 {
        css_extent = endless_cycle;
    }
    gs.css_extent.set(css_extent);
    if let Some(focused) = dom.focused_node() {
        let mut cur = Some(focused);
        let mut hidden = false;
        while let Some(id) = cur {
            if styles
                .get(&id)
                .is_some_and(|st| st.display == Some(Display::None))
            {
                hidden = true;
                break;
            }
            cur = super::flat_parent(dom, id);
        }
        if hidden {
            dom.set_focus_visible(None, false, None);
        }
    }
}

/// Run main-document `PersistentLayoutSession::sync_styles` (for either
/// `StyleOnly` or the style phase of `GeometryOnly`).
#[cfg(feature = "screenshot")]
#[allow(clippy::too_many_arguments)]
pub(super) fn run_main_inc_styles(
    gs: &JsState,
    dom: &DomTree,
    rules: &[diting_css::ParsedRule],
    keyframes: &diting_css::KeyframesMap,
    viewport: (f32, f32),
    css_key: u64,
    doc_base_str: Option<&str>,
    anim_custom_ov: Option<std::sync::Arc<diting_layout::AnimCustomOverrides>>,
    layout_env: Option<(bool, u64)>,
    materialize: bool,
) -> Option<HashMap<NodeId, diting_css::ComputedStyle>> {
    let base_url_hash = {
        use std::hash::{Hash, Hasher};
        let mut h = rustc_hash::FxHasher::default();
        doc_base_str.hash(&mut h);
        h.finish()
    };
    let mut sessions = gs.incremental_sessions.borrow_mut();
    let slot = sessions.main_slot_mut();
    match layout_env {
        Some((sb_hidden, web_fonts_key)) => {
            slot.ensure_full_env(sb_hidden, web_fonts_key, base_url_hash)
        }
        None => slot.ensure_style_env(base_url_hash),
    }
    diting_css::with_doc_base_url(doc_base_str, || {
        diting_layout::with_anim_custom_overrides(anim_custom_ov, || {
            slot.session.sync_styles(
                dom,
                rules,
                keyframes,
                gs.effective_css_time(),
                &gs.css_transitions.borrow(),
                viewport,
                Some(css_key),
            );
        })
    });
    apply_main_extent_and_focus(gs, dom, slot.session.styles());
    materialize.then(|| materialize_shared_styles(slot.session.styles(), None))
}

/// Run main-document `PersistentLayoutSession::sync_layout_incremental_with_network`
/// after `run_main_inc_styles`, update `gs.solves`, and pack output.
#[cfg(feature = "screenshot")]
pub(super) fn run_main_inc_solve(
    gs: &JsState,
    dom: &DomTree,
    viewport: (f32, f32),
    sb_hidden: bool,
    doc_base_str: Option<&str>,
) -> (
    super::incremental::PackedIncrementalOutput,
    &'static str,
    usize,
    usize,
) {
    let fonts = diting_layout::diting_fonts::font_book();
    let mut sessions = gs.incremental_sessions.borrow_mut();
    let slot = sessions.main_slot_mut();
    let had_solved = slot.session.solved_geometry().is_some();
    let prev_lrev = slot.last_solved_layout_rev;
    let dom_layout_dirty =
        dom.has_dirty_in_subtree(dom.document(), diting_dom::tree::DIRTY_LAYOUT_MASK);
    diting_layout::with_scrollbars_hidden(sb_hidden, || {
        slot.session.sync_layout_incremental_with_network(
            dom,
            &fonts,
            viewport,
            &gs.image_decode_cache,
            diting_layout::ImageDecodeMode::DimensionsOnly,
            None,
            doc_base_str,
        );
    });
    let inc_used = slot.session.last_used_incremental_solve();
    let cur_lrev = slot.session.style_tree().layout_revision;
    let ran_taffy = !had_solved || !inc_used || dom_layout_dirty || prev_lrev != Some(cur_lrev);
    if ran_taffy {
        gs.solves.set(gs.solves.get() + 1);
    }
    let solve_src = if !ran_taffy {
        "inc-paint"
    } else if inc_used {
        "inc-layout"
    } else {
        "inc-cold"
    };
    let output_unchanged = had_solved && !ran_taffy && !dom_layout_dirty;
    let packed = slot.pack_output(
        dom.main_doc_layout_epoch(),
        viewport.0.to_bits(),
        viewport.1.to_bits(),
        output_unchanged,
    );
    let dirty_cnt = slot.dirty_visual_rects.len();
    let cache_cnt = slot.session.live_taffy_cache_count();
    (packed, solve_src, dirty_cnt, cache_cnt)
}

/// Lazily collect paint items for a fresh main-doc geometry-only layout run
/// against either `gs.geometry_cache` or `gs.incremental_sessions.main`.
#[cfg(feature = "screenshot")]
pub(super) fn lazy_upgrade_main_paint(
    gs: &JsState,
    dom: &DomTree,
    epoch: u64,
    geom_fresh: bool,
) -> Option<u64> {
    let (vw, vh) = gs.viewport;
    let inc_geom_fresh = !geom_fresh
        && gs
            .incremental_sessions
            .borrow()
            .main
            .as_ref()
            .is_some_and(|slot| {
                slot.last_epoch == epoch
                    && slot.last_viewport == (vw.to_bits(), vh.to_bits())
                    && slot
                        .session
                        .solved_geometry()
                        .is_some_and(|s| !s.needs_paint_images())
            });
    if !geom_fresh && !inc_geom_fresh {
        return None;
    }
    let (e, (_, _, styles_map, _, _, _, _)) = gs.layout_cache.borrow_mut().take()?;
    let fonts = diting_layout::diting_fonts::font_book();
    let font_hint = gs
        .web_fonts
        .borrow()
        .doc0_hint_for(epoch, gs.layout_rev.get());
    let (rects, items, paint_order, local_geom, sticky_spans, scroller_spans) =
        super::super::fonts::with_doc_web_fonts_keyed(gs, dom, 0, font_hint, || {
            let collect = |solved: &diting_layout::SolvedGeometry| {
                let canvases = gs.canvas_images.borrow();
                diting_layout::layout_collect_with_images(
                    dom,
                    &styles_map,
                    &fonts,
                    solved,
                    vw,
                    Some(&canvases),
                )
            };
            if geom_fresh {
                {
                    let mut guard = gs.geometry_cache.borrow_mut();
                    let (_, solved, _) = guard.as_mut().expect("freshness checked above");
                    super::upgrade_solved_images(gs, solved);
                }
                let guard = gs.geometry_cache.borrow();
                collect(&guard.as_ref().expect("freshness checked above").1)
            } else {
                let guard = gs.incremental_sessions.borrow();
                let solved = guard
                    .main
                    .as_ref()
                    .and_then(|slot| slot.session.solved_geometry())
                    .expect("freshness checked above");
                collect(solved)
            }
        });
    let ink = diting_layout::paint::text_ink_extent(&items);
    let upgraded = (
        pack_rects_rc(rects),
        paint_order,
        styles_map,
        items,
        pack_local_geom_rc(local_geom),
        sticky_spans,
        scroller_spans,
    );
    *gs.layout_cache.borrow_mut() = Some((e, upgraded));
    gs.layout_paint_ready.set(true);
    gs.layout_text_ink_extent.set(ink);
    Some(e)
}

/// Pure-Rust iframe viewport lookup keyed on `(iframe_root, host_layout_epoch,
/// host_layout_rev, host_viewport)`.
#[cfg(feature = "screenshot")]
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
        let host_rev = gs.layout_rev.get();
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
#[cfg(feature = "screenshot")]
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
    let host_epoch = dom.main_doc_layout_epoch();
    let host_rev = gs.layout_rev.get();
    let (vwb, vhb) = (gs.viewport.0.to_bits(), gs.viewport.1.to_bits());
    let mut cache = gs.iframe_vp_cache.borrow_mut();
    if cache.len() >= MAX_IFRAME_VP_CACHE && !cache.contains_key(&root) {
        cache.clear();
    }
    cache.insert(root, (w, h, no_scroll, host_epoch, host_rev, vwb, vhb));
}

/// Synchronously purge all layout, style, viewport, sheet-parse, and thread-local
/// geometry caches owned by an unloaded or navigated iframe rooted at `old_root`.
#[cfg(feature = "screenshot")]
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
    }
    if gs.image_decode_cache.rgba_cached_bytes() > 0 {
        gs.image_decode_cache.clear_rgba();
    }
    super::super::storage::trim_image_bytes_on_iframe_unload(gs);
    gs.web_fonts.borrow_mut().purge_iframe_doc(old_root.raw());
    diting_layout::text::trim_thread_text_caches();
}

#[cfg(feature = "screenshot")]
type CachedIframePackedGeom = (
    u64,
    Rc<HashMap<NodeId, [f32; 4]>>,
    Vec<NodeId>,
    Rc<HashMap<NodeId, ([f32; 4], [f32; 6])>>,
    (f32, f32),
);

#[cfg(feature = "screenshot")]
struct IframeGeomCacheEntry {
    tree_id: u64,
    root: NodeId,
    struct_epoch: u64,
    vwb: u32,
    vhb: u32,
    sb_hidden: bool,
    web_fonts_key: u64,
    ident: LayoutIdentity,
    solved: diting_layout::SolvedGeometry,
    cached_geom: Option<CachedIframePackedGeom>,
}

/// Order-independent digest over paint-only properties that can still affect
/// geometry-collect output (`rects`, `local_geom`, `paint_order`): transforms,
/// stacking-context opacity, filters, and z-index.
#[cfg(feature = "screenshot")]
fn iframe_geom_collect_digest(styles: &HashMap<NodeId, diting_css::ComputedStyle>) -> u64 {
    use std::hash::{Hash, Hasher};
    let hash_len = |l: diting_css::Length, h: &mut rustc_hash::FxHasher| match l {
        diting_css::Length::Px(v) => (1u8, v.to_bits()).hash(h),
        diting_css::Length::Percent(v) => (2u8, v.to_bits()).hash(h),
        diting_css::Length::Calc { percent, px } => (3u8, percent.to_bits(), px.to_bits()).hash(h),
        _ => 0u8.hash(h),
    };
    let (mut sum, mut xor) = (0u64, 0u64);
    for (&id, st) in styles {
        let (tf, has_3d, low_op, has_filter) = (
            st.effective_transform(),
            st.transform_3d.is_some(),
            st.opacity.is_some_and(|o| o < 1.0),
            st.filter.is_some(),
        );
        if tf.is_none() && !has_3d && !low_op && !has_filter && st.z_index.is_none() {
            continue;
        }
        let mut h = rustc_hash::FxHasher::default();
        id.raw().hash(&mut h);
        if let Some(m) = tf {
            (m.a.to_bits(), m.b.to_bits(), m.c.to_bits(), m.d.to_bits()).hash(&mut h);
            hash_len(m.tx, &mut h);
            hash_len(m.ty, &mut h);
        }
        if let Some(ref m3) = st.transform_3d {
            m3.iter().for_each(|v| v.to_bits().hash(&mut h));
        }
        (low_op, has_filter, st.z_index).hash(&mut h);
        let v = h.finish();
        sum = sum.wrapping_add(v);
        xor ^= v.rotate_left(17);
    }
    sum ^ xor.rotate_left(31)
}

#[cfg(feature = "screenshot")]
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

#[cfg(feature = "screenshot")]
struct IframeSheetFastVal {
    css_key: u64,
    font_hint_key: u64,
    has_scroll_snap_box_css: bool,
    parsed: super::super::state::ParsedShadowSheet,
}

#[cfg(feature = "screenshot")]
thread_local! {
    static IFRAME_GEOM_CACHE: std::cell::RefCell<Option<IframeGeomCacheEntry>> =
        const { std::cell::RefCell::new(None) };
    static IFRAME_SHEET_FAST_CACHE: std::cell::RefCell<Vec<(IframeSheetFastKey, IframeSheetFastVal)>> =
        const { std::cell::RefCell::new(Vec::new()) };
    static IFRAME_CSS_PARSE_LRU: std::cell::RefCell<Vec<(u64, super::super::state::ParsedShadowSheet)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(feature = "screenshot")]
pub(super) fn clear_thread_iframe_caches() {
    IFRAME_GEOM_CACHE.with(|c| *c.borrow_mut() = None);
    IFRAME_SHEET_FAST_CACHE.with(|c| c.borrow_mut().clear());
    IFRAME_CSS_PARSE_LRU.with(|c| c.borrow_mut().clear());
    sheet_cache::clear_iframe_sheet_scan_cache();
    super::svg_geom::clear_thread_svg_geom_cache();
}

/// Synchronously purge thread-local iframe geometry and stylesheet caches
/// belonging to an unloaded or navigated iframe rooted at `old_root`.
#[cfg(feature = "screenshot")]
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
    sheet_cache::clear_iframe_sheet_scan_cache();
    super::svg_geom::purge_thread_svg_geom_cache_for_root(old_root);
}

/// Parse the `"w,h[,noscroll]"` viewport the JS side measured for the iframe
/// element on the host page (arg2 of the iframe layout ops). Anything
/// unparseable or non-positive falls back to the CSS default replaced box
/// `300x150` — the same box the fabricated `_IframeWindow` publishes before
/// layout exists.
#[cfg(feature = "screenshot")]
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

#[cfg(feature = "screenshot")]
fn iframe_parse_css(
    gs: &JsState,
    css: &str,
    vw: f32,
    vh: f32,
) -> (u64, super::super::state::ParsedShadowSheet) {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    css.hash(&mut h);
    css.len().hash(&mut h);
    vw.to_bits().hash(&mut h);
    vh.to_bits().hash(&mut h);
    matches!(gs.media_type, diting_css::CssMediaType::Print).hash(&mut h);
    gs.media_overrides.features.hash(&mut h);
    let key = h.finish();
    if let Some(hit) = gs
        .iframe_sheet_parse_cache
        .borrow()
        .as_ref()
        .and_then(|(k, a)| (*k == key).then(|| std::sync::Arc::clone(a)))
    {
        return (key, hit);
    }
    if let Some(hit) = IFRAME_CSS_PARSE_LRU.with(|c| {
        let mut v = c.borrow_mut();
        v.iter().position(|(k, _)| *k == key).map(|pos| {
            let entry = v.remove(pos);
            let arc = std::sync::Arc::clone(&entry.1);
            v.push(entry);
            arc
        })
    }) {
        *gs.iframe_sheet_parse_cache.borrow_mut() = Some((key, std::sync::Arc::clone(&hit)));
        return (key, hit);
    }
    *gs.iframe_sheet_parse_cache.borrow_mut() = None;
    let parsed = diting_css::props::with_session_props(None, &[], || {
        let (rules, keyframes) = diting_css::parse_stylesheet_timed_with(
            css,
            (vw, vh),
            gs.media_type,
            &gs.media_overrides,
        );
        std::sync::Arc::new((rules, keyframes, diting_css::props::registry_snapshot()))
    });
    IFRAME_CSS_PARSE_LRU.with(|c| {
        let mut v = c.borrow_mut();
        if v.len() >= 8 {
            v.remove(0);
        }
        v.push((key, std::sync::Arc::clone(&parsed)));
    });
    *gs.iframe_sheet_parse_cache.borrow_mut() = Some((key, std::sync::Arc::clone(&parsed)));
    (key, parsed)
}

#[cfg(feature = "screenshot")]
fn iframe_media_hash(gs: &JsState) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = rustc_hash::FxHasher::default();
    matches!(gs.media_type, diting_css::CssMediaType::Print).hash(&mut h);
    gs.media_overrides.features.hash(&mut h);
    h.finish()
}

#[cfg(feature = "screenshot")]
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

#[cfg(feature = "screenshot")]
pub(super) fn iframe_font_hint_key(gs: &JsState, dom: &DomTree, root: NodeId) -> u64 {
    let ext = gs.ext_sheets.borrow();
    let ext_fp = sheet_cache::ext_sheets_fingerprint(&ext);
    drop(ext);
    let style_text_len = sheet_cache::iframe_style_text_len(dom, root);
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

#[cfg(feature = "screenshot")]
fn iframe_resolve_sheet_fast(
    gs: &JsState,
    dom: &DomTree,
    root: NodeId,
    vw: f32,
    vh: f32,
) -> (u64, u64, super::super::state::ParsedShadowSheet) {
    let tree_id = dom.tree_id();
    let within_ss_epoch = dom.within_stylesheet_epoch();
    let style_text_len = sheet_cache::iframe_style_text_len(dom, root);
    let doc_url = gs.document.url();
    let media_hash = iframe_media_hash(gs);
    let ext_fp = {
        let ext = gs.ext_sheets.borrow();
        sheet_cache::ext_sheets_fingerprint(&ext)
    };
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
        key.ext_fp,
        &key.doc_url,
    );
    let css = {
        let ext = gs.ext_sheets.borrow();
        sheet_cache::collect_iframe_css(dom, root, &ext)
    };
    let has_scroll_snap_box_css = super::incremental::contains_ascii_ci(&css, "scroll-margin")
        || super::incremental::contains_ascii_ci(&css, "scroll-padding");
    let (css_key, parsed) = iframe_parse_css(gs, &css, vw, vh);
    IFRAME_SHEET_FAST_CACHE.with(|c| {
        let mut v = c.borrow_mut();
        if let Some(pos) = v.iter().position(|(k, _)| k == &key) {
            v[pos].1 = IframeSheetFastVal {
                css_key,
                font_hint_key,
                has_scroll_snap_box_css,
                parsed: std::sync::Arc::clone(&parsed),
            };
            return;
        }
        if v.len() >= 4 {
            v.remove(0);
        }
        v.push((
            key,
            IframeSheetFastVal {
                css_key,
                font_hint_key,
                has_scroll_snap_box_css,
                parsed: std::sync::Arc::clone(&parsed),
            },
        ));
    });
    (css_key, font_hint_key, parsed)
}

/// O(1) scoped check for `scroll-margin` / `scroll-padding` in an iframe's own
/// stylesheets (reading `IFRAME_SHEET_FAST_CACHE` on hit, or `collect_iframe_css`
/// on miss — never scanning `dom.descendants` or unrelated `ext_sheets`).
#[cfg(feature = "screenshot")]
pub(crate) fn iframe_has_scroll_snap_box_css(gs: &JsState, dom: &DomTree, root: NodeId) -> bool {
    let root = canonical_iframe_root(dom, root);
    let tree_id = dom.tree_id();
    let within_ss_epoch = dom.within_stylesheet_epoch();
    let style_text_len = sheet_cache::iframe_style_text_len(dom, root);
    let ext_fp = {
        let ext = gs.ext_sheets.borrow();
        sheet_cache::ext_sheets_fingerprint(&ext)
    };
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
    super::incremental::contains_ascii_ci(&css, "scroll-margin")
        || super::incremental::contains_ascii_ci(&css, "scroll-padding")
}

#[cfg(feature = "screenshot")]
fn compute_iframe_styles_fresh(
    gs: &JsState,
    dom: &DomTree,
    root: NodeId,
    vw: f32,
    vh: f32,
) -> (HashMap<NodeId, diting_css::ComputedStyle>, u64, bool) {
    let (css_key, font_hint_key, parsed) = iframe_resolve_sheet_fast(gs, dom, root, vw, vh);
    let props_empty = parsed.2.is_empty();
    let styles_map = diting_css::props::with_session_props(Some(&parsed.2), &[], || {
        let mut styles_map = diting_layout::compute_styles_timed_within_cached(
            dom,
            &parsed.0,
            &parsed.1,
            None,
            root,
            // Transitions are registered against main-document node ids; the
            // subtree id space here is separate, so the empty slice stands.
            &[],
            (vw, vh),
            Some(css_key),
        );
        // Resolve iframe `@property` initial values against the iframe viewport
        // before restoring the main document's property registry.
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
                    cs.custom.extend(miss);
                }
            }
        }
        styles_map
    });
    (styles_map, font_hint_key, props_empty)
}

#[cfg(feature = "screenshot")]
#[inline]
fn is_empty_layout_marker(run: &LayoutRun) -> bool {
    run.0.is_empty() && run.2.is_empty()
}

/// True when the persistent incremental iframe session already holds a fresh
/// layout for `(epoch, root, vw, vh, no_scroll)` and has not been invalidated
/// via [`JsState::drop_iframe_layout`].
#[cfg(feature = "screenshot")]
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
    let cache_fresh =
        gs.iframe_layout_cache
            .borrow()
            .as_ref()
            .is_some_and(|(e, r, cw, ch, _, _, _)| {
                *e == epoch && *r == root && *cw == vwb && *ch == vhb
            });
    if !cache_fresh {
        return false;
    }
    gs.incremental_sessions
        .borrow()
        .iframe_slot(root)
        .is_some_and(|s| s.layout_ready && s.last_epoch == epoch && s.last_viewport == (vwb, vhb))
}

#[cfg(feature = "screenshot")]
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
    // If a materialized layout run is already warm (e.g. `@property` or paint
    // run), let the caller read that run instead of re-cascading.
    if gs
        .iframe_layout_cache
        .borrow()
        .as_ref()
        .is_some_and(|(e, r, cw, ch, _, _, run)| {
            *e == epoch && *r == root && *cw == vwb && *ch == vhb && !is_empty_layout_marker(run)
        })
    {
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
    *gs.iframe_style_cache.borrow_mut() = None;
    {
        let mut sessions = gs.incremental_sessions.borrow_mut();
        let slot = sessions.iframe_slot_mut(root);
        slot.ensure_style_env(0);
        diting_css::props::with_session_props(Some(&parsed.2), &[], || {
            slot.session.sync_styles(
                dom,
                &parsed.0,
                &parsed.1,
                None,
                &[],
                (vw, vh),
                Some(css_key),
            );
        });
        slot.style_epoch = epoch;
        slot.style_viewport = (raw_vwb, vhb);
        if slot.last_epoch != epoch {
            slot.layout_ready = false;
        }
    }
    *gs.iframe_style_cache.borrow_mut() =
        Some((epoch, root, raw_vwb, vhb, Rc::new(HashMap::new())));
    true
}

/// Zero-clone access to the iframe's persistent `SharedStyleMap` (plus sparse
/// layout style overrides when layout is fresh for the current epoch).
/// Returns `None` for `@property` iframes or materialized paint runs so callers
/// fall back to [`cached_iframe_layout_run`] / [`iframe_styles_only`].
#[cfg(feature = "screenshot")]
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

#[cfg(feature = "screenshot")]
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
    // Preserve an already-materialized paint/legacy run on the same epoch.
    if gs
        .iframe_layout_cache
        .borrow()
        .as_ref()
        .is_some_and(|(e, r, cw, ch, _, _, run)| {
            *e == epoch && *r == root && *cw == vwb && *ch == vhb && !is_empty_layout_marker(run)
        })
    {
        return false;
    }
    let (css_key, font_hint_key, parsed) = iframe_resolve_sheet_fast(gs, dom, root, vw, vh);
    if !parsed.2.is_empty() {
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
            {
                diting_css::props::with_session_props(Some(&parsed.2), &[], || {
                    slot.session.sync_styles(
                        dom,
                        &parsed.0,
                        &parsed.1,
                        None,
                        &[],
                        (vw, vh),
                        Some(css_key),
                    );
                });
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
                let _ = std::io::Write::write_fmt(
                    &mut std::io::stderr(),
                    format_args!(
                        "[layout-trace] iframe root={} total={:?} st={:?} ly={:?} pk={:?} inc={} dirty_rects={} rects={} taffy_caches={}\n",
                        root.raw(),
                        t0.elapsed(),
                        d_st.unwrap_or_default(),
                        d_ly.unwrap_or_default(),
                        d_pk.unwrap_or_default(),
                        slot.session.last_used_incremental_solve(),
                        slot.dirty_visual_rects.len(),
                        out.rects.len(),
                        slot.session.live_taffy_cache_count(),
                    ),
                );
            }
            out.text_ink_extent
        },
    );
    let marker: Rc<LayoutRun> = Rc::new((
        Rc::new(HashMap::new()),
        Vec::new(),
        HashMap::new(),
        Vec::new(),
        Rc::new(HashMap::new()),
        Vec::new(),
        Vec::new(),
    ));
    *gs.iframe_layout_cache.borrow_mut() = Some((epoch, root, vwb, vhb, false, ink, marker));
    true
}

/// Zero-clone access to an iframe's persistent [`IncrementalLayoutOutput`] and
/// [`SharedStylesRef`] without materializing `HashMap<NodeId, ComputedStyle>`.
#[cfg(feature = "screenshot")]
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
#[cfg(feature = "screenshot")]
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
        .and_then(|(e, r, cw, ch, _, _, run)| {
            (*e == epoch && *r == root && *cw == vwb && *ch == vhb && !is_empty_layout_marker(run))
                .then(|| std::rc::Rc::clone(run))
        })
}

/// Style-only cascade over an orphan iframe subtree, memoized per `(epoch,
/// root, vw, vh)` in [`JsState::iframe_style_cache`]. Avoids running Taffy
/// layout when callers only read non-layout CSS properties or custom properties.
#[cfg(feature = "screenshot")]
pub(crate) fn iframe_styles_only(
    gs: &JsState,
    dom: &DomTree,
    root: NodeId,
    vw: f32,
    vh: f32,
) -> std::rc::Rc<HashMap<NodeId, diting_css::ComputedStyle>> {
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
#[cfg(feature = "screenshot")]
pub(crate) fn iframe_layout_run_paint(
    gs: &JsState,
    dom: &DomTree,
    root: NodeId,
    vw: f32,
    vh: f32,
) -> std::rc::Rc<LayoutRun> {
    iframe_layout_run_inner(gs, dom, root, vw, vh, false, true, false).0
}

/// Geometry-only style+layout run over an orphan iframe subtree.
#[cfg(feature = "screenshot")]
pub(crate) fn iframe_layout_run_opts(
    gs: &JsState,
    dom: &DomTree,
    root: NodeId,
    vw: f32,
    vh: f32,
    no_scroll: bool,
) -> std::rc::Rc<LayoutRun> {
    iframe_layout_run_inner(gs, dom, root, vw, vh, no_scroll, false, false).0
}

/// Geometry-only style+layout run over an orphan iframe subtree, lazily
/// upgrading to paint collect when `nid` is an `<svg>` descendant whose
/// bounding box is populated by SVG compilation (mirroring main-document
/// [`super::ensure_paint_layout_run`] in `dom_style.rs`).
#[cfg(feature = "screenshot")]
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
        return iframe_layout_run_inner(gs, dom, root, vw, vh, no_scroll, true, false).0;
    }
    run
}

/// One style+layout run over an ORPHAN SUBTREE — a fabricated iframe
/// document (obscura #976 family), memoized per (epoch, root, viewport,
/// paint_ready) in [`JsState::iframe_layout_cache`]. When `need_paint` is
/// `false`, decodes image dimensions only and skips paint-item collection
/// (`layout_collect_geometry`) while still returning `text_ink_extent`.
#[cfg(feature = "screenshot")]
pub(crate) fn iframe_layout_run_opts_with_ink(
    gs: &JsState,
    dom: &DomTree,
    root: NodeId,
    vw: f32,
    vh: f32,
    no_scroll: bool,
    need_paint: bool,
) -> (std::rc::Rc<LayoutRun>, (f32, f32)) {
    iframe_layout_run_inner(gs, dom, root, vw, vh, no_scroll, need_paint, true)
}

#[cfg(feature = "screenshot")]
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
) -> (std::rc::Rc<LayoutRun>, (f32, f32)) {
    let root = canonical_iframe_root(dom, root);
    let epoch = dom.within_epoch();
    let (vwb, vhb) = (if no_scroll { -vw } else { vw }.to_bits(), vh.to_bits());
    if let Some(hit) =
        gs.iframe_layout_cache
            .borrow()
            .as_ref()
            .and_then(|(e, r, cw, ch, has_paint, ink, run)| {
                (*e == epoch
                    && *r == root
                    && *cw == vwb
                    && *ch == vhb
                    && !is_empty_layout_marker(run)
                    && (!need_paint || *has_paint)
                    && (!need_ink || ink.0 >= 0.0))
                    .then(|| (std::rc::Rc::clone(run), *ink))
            })
    {
        return hit;
    }
    if !need_paint && ensure_iframe_layout_inc(gs, dom, root, vw, vh, no_scroll) {
        let (rects_packed, paint_order, styles_map, local_packed, ink) = {
            let mut sessions = gs.incremental_sessions.borrow_mut();
            let slot = sessions.iframe_slot_mut(root);
            slot.pack_output(epoch, vwb, vhb, false)
        };
        let run = std::rc::Rc::new((
            rects_packed,
            paint_order,
            styles_map,
            Vec::new(),
            local_packed,
            Vec::new(),
            Vec::new(),
        ));
        *gs.iframe_layout_cache.borrow_mut() =
            Some((epoch, root, vwb, vhb, false, ink, std::rc::Rc::clone(&run)));
        return (run, ink);
    }
    if need_paint
        && let Some(hit) = super::svg_geom::try_upgrade_warm_iframe_paint(
            gs, dom, root, epoch, vw, vwb, vhb, need_ink,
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
        iframe_geom_collect_digest(&styles_map)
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
                     styles: &HashMap<NodeId, diting_css::ComputedStyle>| {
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
                            && e.ident == ident
                    })
                });
                if reuse {
                    if need_paint {
                        IFRAME_GEOM_CACHE.with(|cell| {
                            let mut guard = cell.borrow_mut();
                            let entry = guard.as_mut().expect("freshness checked above");
                            super::upgrade_solved_images(gs, &mut entry.solved);
                        });
                    }
                    let fast_repacked = if !need_paint {
                        IFRAME_GEOM_CACHE.with(|cell| {
                            let guard = cell.borrow();
                            let entry = guard.as_ref().expect("freshness checked above");
                            entry.solved.annotate_styles(&mut styles_map);
                            entry
                                .cached_geom
                                .as_ref()
                                .and_then(|(d, r, po, lg, c_ink)| {
                                    (*d == geom_digest && (!need_ink || c_ink.0 >= 0.0)).then(
                                        || {
                                            (
                                                (
                                                    Rc::clone(r),
                                                    Vec::new(),
                                                    po.clone(),
                                                    Rc::clone(lg),
                                                    Vec::new(),
                                                    Vec::new(),
                                                ),
                                                *c_ink,
                                            )
                                        },
                                    )
                                })
                        })
                    } else {
                        None
                    };
                    if let Some(hit) = fast_repacked {
                        hit
                    } else {
                        let out = IFRAME_GEOM_CACHE.with(|cell| {
                            let guard = cell.borrow();
                            let entry = guard.as_ref().expect("freshness checked above");
                            if need_paint {
                                entry.solved.annotate_styles(&mut styles_map);
                            }
                            collect_from(&entry.solved, &styles_map)
                        });
                        if !need_paint {
                            IFRAME_GEOM_CACHE.with(|cell| {
                                if let Some(entry) = cell.borrow_mut().as_mut() {
                                    entry.cached_geom = Some((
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
                    }
                } else {
                    // Drop stale cached geometry before rebuilding to avoid 2x peak.
                    IFRAME_GEOM_CACHE.with(|cell| {
                        *cell.borrow_mut() = None;
                    });
                    let decode_mode = if need_paint {
                        diting_layout::ImageDecodeMode::FullRgba
                    } else {
                        diting_layout::ImageDecodeMode::DimensionsOnly
                    };
                    let solved = diting_layout::with_scrollbars_hidden(sb_hidden, || {
                        diting_layout::layout_solve_rooted_with_cache(
                            dom,
                            &styles_map,
                            &fonts,
                            vw,
                            vh,
                            None,
                            None,
                            Some(root),
                            Some(&gs.image_decode_cache),
                            decode_mode,
                        )
                    });
                    solved.annotate_styles(&mut styles_map);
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
                    IFRAME_GEOM_CACHE.with(|cell| {
                        *cell.borrow_mut() = Some(IframeGeomCacheEntry {
                            tree_id,
                            root,
                            struct_epoch,
                            vwb,
                            vhb,
                            sb_hidden,
                            web_fonts_key,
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
    ));
    (run, ink)
}
