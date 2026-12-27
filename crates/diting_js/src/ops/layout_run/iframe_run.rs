//! Style-only and full-layout runs over orphan fabricated `<iframe>` subtrees.
//!
//! Split out of [`super`] so main-document layout orchestration and iframe
//! subdocument caching stay in cohesive modules.

#[cfg(feature = "screenshot")]
use std::collections::HashMap;

#[cfg(feature = "screenshot")]
use diting_dom::{DomTree, NodeId};

#[cfg(feature = "screenshot")]
use super::super::JsState;
#[cfg(feature = "screenshot")]
use super::sheet_cache;
#[cfg(feature = "screenshot")]
use super::{LayoutIdentity, LayoutRun};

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
    parsed: super::super::state::ParsedShadowSheet,
}

#[cfg(feature = "screenshot")]
thread_local! {
    static IFRAME_GEOM_CACHE: std::cell::RefCell<Option<IframeGeomCacheEntry>> =
        const { std::cell::RefCell::new(None) };
    static IFRAME_SHEET_FAST_CACHE: std::cell::RefCell<Vec<(IframeSheetFastKey, IframeSheetFastVal)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(feature = "screenshot")]
pub(super) fn clear_thread_iframe_caches() {
    IFRAME_GEOM_CACHE.with(|c| {
        *c.borrow_mut() = None;
    });
    IFRAME_SHEET_FAST_CACHE.with(|c| {
        c.borrow_mut().clear();
    });
    sheet_cache::clear_iframe_sheet_scan_cache();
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
        .and_then(|(k, arc)| (*k == key).then(|| std::sync::Arc::clone(arc)))
    {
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
fn iframe_font_hint_key(gs: &JsState, dom: &DomTree, root: NodeId) -> u64 {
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
    let (css_key, parsed) = iframe_parse_css(gs, &css, vw, vh);
    IFRAME_SHEET_FAST_CACHE.with(|c| {
        let mut v = c.borrow_mut();
        if let Some(pos) = v.iter().position(|(k, _)| k == &key) {
            v[pos].1 = IframeSheetFastVal {
                css_key,
                font_hint_key,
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
                parsed: std::sync::Arc::clone(&parsed),
            },
        ));
    });
    (css_key, font_hint_key, parsed)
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

/// Return a warm iframe layout run if one is already cached for `(epoch, root,
/// vw, vh, no_scroll)` without triggering a fresh solve.
#[cfg(feature = "screenshot")]
pub(crate) fn cached_iframe_layout_run(
    gs: &JsState,
    dom: &DomTree,
    root: NodeId,
    vw: f32,
    vh: f32,
    no_scroll: bool,
) -> Option<std::rc::Rc<LayoutRun>> {
    let epoch = dom.within_epoch();
    let (vwb, vhb) = (if no_scroll { -vw } else { vw }.to_bits(), vh.to_bits());
    gs.iframe_layout_cache
        .borrow()
        .as_ref()
        .and_then(|(e, r, cw, ch, _, _, run)| {
            (*e == epoch && *r == root && *cw == vwb && *ch == vhb).then(|| std::rc::Rc::clone(run))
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
    let epoch = dom.within_epoch();
    let (vwb, vhb) = (vw.to_bits(), vh.to_bits());
    if let Some(hit) = gs
        .iframe_style_cache
        .borrow()
        .as_ref()
        .and_then(|(e, r, cw, ch, styles)| {
            (*e == epoch && *r == root && *cw == vwb && *ch == vhb)
                .then(|| std::rc::Rc::clone(styles))
        })
    {
        return hit;
    }
    *gs.iframe_style_cache.borrow_mut() = None;
    let styles = std::rc::Rc::new(compute_iframe_styles_fresh(gs, dom, root, vw, vh).0);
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
                    && (!need_paint || *has_paint)
                    && (!need_ink || ink.0 >= 0.0))
                    .then(|| (std::rc::Rc::clone(run), *ink))
            })
    {
        return hit;
    }
    // Clear stale iframe layout run before rebuilding to avoid 2x peak.
    *gs.iframe_layout_cache.borrow_mut() = None;
    let raw_vwb = vw.to_bits();
    let reused_styles = {
        let mut sc = gs.iframe_style_cache.borrow_mut();
        if sc.as_ref().is_some_and(|(e, r, cw, ch, _)| {
            *e == epoch && *r == root && *cw == raw_vwb && *ch == vhb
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
    let ((rects, items, paint_order, local_geom, sticky_spans, scroller_spans), ink) =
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
                            let res = diting_layout::layout_collect_with_images(
                                dom,
                                styles,
                                &fonts,
                                solved,
                                vw,
                                Some(&canvases),
                            );
                            drop(canvases);
                            let ink = if need_ink {
                                diting_layout::paint::text_ink_extent(&res.1)
                            } else {
                                (-1.0, -1.0)
                            };
                            (res, ink)
                        } else {
                            let (rects, paint_order, local_geom, ink) =
                                diting_layout::layout_collect_geometry_opts(
                                    dom, styles, &fonts, solved, vw, need_ink,
                                );
                            let stored_ink = if need_ink { ink } else { (-1.0, -1.0) };
                            (
                                (
                                    rects,
                                    Vec::new(),
                                    paint_order,
                                    local_geom,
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
                    IFRAME_GEOM_CACHE.with(|cell| {
                        let guard = cell.borrow();
                        let entry = guard.as_ref().expect("freshness checked above");
                        entry.solved.annotate_styles(&mut styles_map);
                        collect_from(&entry.solved, &styles_map)
                    })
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
                        });
                    });
                    out
                }
            },
        );
    let mut rects_packed = HashMap::with_capacity(rects.len());
    for (id, r) in rects {
        rects_packed.insert(id, [r.x, r.y, r.width, r.height]);
    }
    let mut local_packed = HashMap::with_capacity(local_geom.len());
    for (id, (r, m)) in local_geom {
        local_packed.insert(id, ([r.x, r.y, r.width, r.height], m));
    }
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
