//! `IntersectionObserver` root context (`RootKind`, `RootClipContext`, `TargetGeom`),
//! cross-origin-domain security checks (W3C IO §3.2.8 & #431), and CSS Overflow 3 §3.3
//! `<body>` overflow-propagation detection.

use crate::webidl::core::v8_util::{as_obj, istr, prop_f64, prop_i32, prop_obj, prop_str};
use crate::webidl::core::value_families::is_instance_of_global;
use crate::webidl::fetch::blob_form::{call_global, get_prop};
use v8::Local;

use super::intersection_geom::{
    cs_px, cs_str, elem_overflow_clip_box_from_cs, flat_tree_parent, is_target_in_active_document,
    parse_margin_px, rect_nums, snap_margin_collapse,
};
use crate::webidl::core::value_families::call_method;

fn elem_establishes_fixed_cb(scope: &mut v8::PinScope<'_, '_>, cs: Local<'_, v8::Object>) -> bool {
    for prop in ["transform", "perspective", "filter", "backdropFilter"] {
        if let Some(v) = prop_str(scope, cs, prop) {
            let t = v.trim();
            if !t.is_empty() && !t.eq_ignore_ascii_case("none") {
                return true;
            }
        }
    }
    if let Some(c) = prop_str(scope, cs, "contain") {
        let low = c.to_ascii_lowercase();
        if low
            .split_ascii_whitespace()
            .any(|t| matches!(t, "paint" | "layout" | "strict" | "content"))
        {
            return true;
        }
    }
    if let Some(wc) = prop_str(scope, cs, "willChange") {
        let low = wc.to_ascii_lowercase();
        if low.split(',').any(|t| {
            matches!(
                t.trim(),
                "transform" | "perspective" | "filter" | "backdrop-filter"
            )
        }) {
            return true;
        }
    }
    false
}

pub(crate) fn containing_block_parent_positioned<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    is_abs: bool,
) -> Option<Local<'s, v8::Object>> {
    let mut cur = flat_tree_parent(scope, el);
    for _ in 0..4096 {
        let anc = cur?;
        if let Some(cs) =
            call_global(scope, global, "getComputedStyle", &[anc.into()]).and_then(as_obj)
        {
            if elem_establishes_fixed_cb(scope, cs) {
                return Some(anc);
            }
            if is_abs {
                let apos = prop_str(scope, cs, "position").unwrap_or_default();
                if !apos.is_empty() && apos != "static" {
                    return Some(anc);
                }
            }
        }
        cur = flat_tree_parent(scope, anc);
    }
    None
}

/// Step one link up the CSS containing-block chain for `el` (CSS 2.1 §10.1 /
/// CSS Positioned Layout 3 §2.1):
/// - `static` / `relative` / `sticky`: flat-tree parent
/// - `absolute`: nearest flat-tree ancestor with `position != static` or fixed-CB property
/// - `fixed`: nearest flat-tree ancestor with a fixed-CB property (else `None` = viewport)
pub(crate) fn containing_block_parent<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let pos = call_global(scope, global, "getComputedStyle", &[el.into()])
        .and_then(as_obj)
        .and_then(|cs| prop_str(scope, cs, "position"))
        .unwrap_or_default();
    let is_abs = pos == "absolute";
    let is_fix = pos == "fixed";
    if !is_abs && !is_fix {
        return flat_tree_parent(scope, el);
    }
    containing_block_parent_positioned(scope, global, el, is_abs)
}

/// True iff `ancestor` is in the strict CSS containing-block chain of `target`
/// (W3C IntersectionObserver §3.2.8).
pub(crate) fn is_in_containing_block_chain(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    target: Local<'_, v8::Object>,
    ancestor: Local<'_, v8::Object>,
) -> bool {
    if target.strict_equals(ancestor.into()) {
        return false;
    }
    let mut cur = containing_block_parent(scope, global, target);
    for _ in 0..4096 {
        let Some(cb) = cur else {
            return false;
        };
        if cb.strict_equals(ancestor.into()) {
            return true;
        }
        cur = containing_block_parent(scope, global, cb);
    }
    false
}

pub(crate) enum RootKind<'s> {
    Implicit,
    Document(Local<'s, v8::Object>),
    Element(Local<'s, v8::Object>),
}

use super::intersection_api::observer_cache::FxMap;
use std::rc::Rc;

pub(crate) struct RootClipContext<'s> {
    pub root_kind: RootKind<'s>,
    pub root_el: Option<Local<'s, v8::Object>>,
    pub root_doc: Option<Local<'s, v8::Object>>,
    pub root_has_box: bool,
    /// Raw root rect before `rootMargin` / `scrollMargin` (used when an implicit
    /// cross-origin observation suppresses `rootMargin` and/or `scrollMargin`).
    pub raw_x0: f64,
    pub raw_y0: f64,
    pub raw_x1: f64,
    pub raw_y1: f64,
    /// `rootBounds` after `rootMargin` (reported on `IntersectionObserverEntry.rootBounds`).
    pub rb_x0: f64,
    pub rb_y0: f64,
    pub rb_x1: f64,
    pub rb_y1: f64,
    /// Intersection clip rect after `rootMargin` + root `scrollMargin` (used for clipping).
    pub clip_x0: f64,
    pub clip_y0: f64,
    pub clip_x1: f64,
    pub clip_y1: f64,
    pub scroll_margin: String,
    /// Pre-evaluated pure-Rust batch target geometries (D.2) keyed by target `NodeId`.
    /// Omitted targets (detached/SVG/3D/cross-frame edge cases) fall through to JS.
    pub batch_results: Option<Rc<FxMap<i32, TargetGeom>>>,
}

/// Canonical batch-coalescing key shared by observers with identical root
/// space, root bounds/clip, and scroll margin in a single frame.
#[derive(Clone, PartialEq, Eq, Hash)]
pub(crate) struct IoBatchGroupKey {
    space_key: IoBatchSpaceKey,
    root_el_nid: Option<i32>,
    raw_root_bits: [u64; 4],
    root_bounds_bits: [u64; 4],
    root_clip_bits: [u64; 4],
    scroll_margin: String,
    force_used_iframe: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum IoBatchSpaceKey {
    MainDoc,
    SameIframe(i32, u32, u32, bool),
    SingleIframeToMain(i32, u32, u32, bool, i32, bool, bool),
}

pub(crate) struct IoBatchPlan {
    pub key: IoBatchGroupKey,
    pub space: crate::layout_host::IoBatchTargetSpace,
    pub raw_root: [f64; 4],
    pub root_bounds: [f64; 4],
    pub root_clip: [f64; 4],
    pub target_nids: Vec<i32>,
}

#[derive(Clone, Copy)]
pub(crate) struct TargetGeom {
    pub active: bool,
    pub rx: f64,
    pub ry: f64,
    pub rw: f64,
    pub rh: f64,
    pub ix0: f64,
    pub iy0: f64,
    pub iw: f64,
    pub ih: f64,
    pub overlaps: bool,
    pub ratio: f64,
    pub zero_root_bounds: bool,
    pub null_root_bounds: bool,
    pub used_iframe: bool,
}

pub(crate) fn doc_of_node<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    node: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let nt = prop_i32(scope, node, "nodeType").unwrap_or(0);
    if nt == 9 {
        return Some(Local::new(scope, node));
    }
    get_prop(scope, node, "ownerDocument")
        .filter(|v| v.is_object() && !v.is_null())
        .and_then(as_obj)
}

/// Resolve `(origin_serialization, is_opaque)` for `doc` without ever crossing
/// a cross-origin `WindowProxy` security membrane (reads internal `_iframeEl` /
/// `_iframeWin` slots and `doc.URL` under a `TryCatch`).
fn doc_origin_tuple(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
) -> (String, bool) {
    v8::tc_scope!(let tc, scope);
    let top_doc = prop_obj(tc, global, "document");
    let mut cur_doc = Local::new(tc, doc);
    for _ in 0..16 {
        if top_doc.is_some_and(|td| cur_doc.strict_equals(td.into())) {
            let orig = crate::webidl::iframe::iframe_nav::window_origin(tc, global, None, "null");
            let opaque = orig.is_empty() || orig == "null";
            return (orig, opaque);
        }
        let fe_opt = get_prop(tc, cur_doc, "_iframeEl")
            .filter(|v| v.is_object() && !v.is_null())
            .and_then(as_obj);
        if let Some(fe) = fe_opt {
            if crate::webidl::iframe::iframe_nav::is_sandboxed_opaque(tc, fe) {
                return ("null".to_string(), true);
            }
            let raw_w = get_prop(tc, fe, "_iframeWin").and_then(as_obj);
            let url_s = raw_w
                .and_then(|w| prop_str(tc, w, "_url"))
                .filter(|s| !s.is_empty())
                .or_else(|| prop_str(tc, cur_doc, "URL").filter(|s| !s.is_empty()))
                .or_else(|| prop_str(tc, fe, "src").filter(|s| !s.is_empty()))
                .unwrap_or_default();
            if url_s
                .as_bytes()
                .get(..5)
                .is_some_and(|b| b.eq_ignore_ascii_case(b"data:"))
            {
                return ("null".to_string(), true);
            }
            if crate::webidl::iframe::iframe_nav::url_inherits_parent_origin(&url_s) {
                if let Some(parent_doc) = doc_of_node(tc, fe)
                    && !parent_doc.strict_equals(cur_doc.into())
                {
                    cur_doc = parent_doc;
                    continue;
                }
                let orig =
                    crate::webidl::iframe::iframe_nav::window_origin(tc, global, None, "null");
                let opaque = orig.is_empty() || orig == "null";
                return (orig, opaque);
            }
            if let Ok(u) = url::Url::parse(&url_s) {
                let o = u.origin().ascii_serialization();
                let opaque = o == "null";
                return (o, opaque);
            }
            if let Some(rw) = raw_w {
                let orig =
                    crate::webidl::iframe::iframe_nav::window_origin(tc, global, Some(rw), "null");
                let opaque = orig.is_empty() || orig == "null";
                return (orig, opaque);
            }
        }
        if let Some(u) = prop_str(tc, cur_doc, "URL")
            .or_else(|| prop_str(tc, cur_doc, "documentURI"))
            .and_then(|s| url::Url::parse(&s).ok())
        {
            let o = u.origin().ascii_serialization();
            let opaque = o == "null";
            return (o, opaque);
        }
        break;
    }
    (String::new(), true)
}

/// HTML same-origin-domain check between two `Document` objects.
pub(crate) fn is_same_origin_domain(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    doc_a: Local<'_, v8::Object>,
    doc_b: Local<'_, v8::Object>,
) -> bool {
    if doc_a.strict_equals(doc_b.into()) {
        return true;
    }
    let (oa, opa) = doc_origin_tuple(scope, global, doc_a);
    let (ob, opb) = doc_origin_tuple(scope, global, doc_b);
    !opa && !opb && !oa.is_empty() && oa == ob
}

/// CSS Overflow 3 §3.3: true when `el` is `doc.body` and `doc.documentElement`
/// has `overflow-x: visible` and `overflow-y: visible`, so `body`'s `overflow`
/// propagates to the viewport rather than clipping `body` itself.
pub(crate) fn body_propagates_overflow_to_viewport(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> bool {
    let Some(tag) = prop_str(scope, el, "tagName") else {
        return false;
    };
    if !tag.eq_ignore_ascii_case("BODY") {
        return false;
    }
    let Some(doc) = doc_of_node(scope, el) else {
        return false;
    };
    if !prop_obj(scope, doc, "body").is_some_and(|b| b.strict_equals(el.into())) {
        return false;
    }
    let Some(de) = prop_obj(scope, doc, "documentElement") else {
        return false;
    };
    let Some(cs) = call_global(scope, global, "getComputedStyle", &[de.into()]).and_then(as_obj)
    else {
        return false;
    };
    let ox = prop_str(scope, cs, "overflowX").unwrap_or_default();
    let oy = prop_str(scope, cs, "overflowY").unwrap_or_default();
    (ox.is_empty() || ox.eq_ignore_ascii_case("visible"))
        && (oy.is_empty() || oy.eq_ignore_ascii_case("visible"))
}

fn doc_viewport_wh(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
    cache: &mut super::intersection_api::IoPassCache,
) -> (f64, f64) {
    let top_doc = prop_obj(scope, global, "document");
    if top_doc.is_some_and(|td| doc.strict_equals(td.into())) {
        return cache.viewport(scope, global);
    }
    if let Some(de) = prop_obj(scope, doc, "documentElement") {
        let cw = prop_f64(scope, de, "clientWidth").filter(|n| n.is_finite() && *n > 0.0);
        let ch = prop_f64(scope, de, "clientHeight").filter(|n| n.is_finite() && *n > 0.0);
        if let (Some(w), Some(h)) = (cw, ch) {
            return (w, h);
        }
        if let Some((w, h, _)) =
            super::domcore_elem_box::resolve_iframe_vp_cached(scope, global, de)
        {
            return (f64::from(w), f64::from(h));
        }
    }
    cache.viewport(scope, global)
}

fn is_doc_active(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
) -> bool {
    if prop_obj(scope, global, "document").is_some_and(|td| doc.strict_equals(td.into())) {
        return true;
    }
    if let Some(fe) = get_prop(scope, doc, "_iframeEl")
        .filter(|v| v.is_object() && !v.is_null())
        .and_then(as_obj)
    {
        return get_prop(scope, fe, "isConnected").is_some_and(|v| v.boolean_value(scope));
    }
    prop_obj(scope, doc, "defaultView").is_some()
}

pub(crate) fn build_root_clip_context_header<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Object>,
    cache: &mut super::intersection_api::IoPassCache,
) -> RootClipContext<'s> {
    let (vw, vh) = cache.viewport(scope, global);
    let root_k = istr(scope, b"root");
    let root_obj = st
        .get(scope, root_k.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let root_kind = match root_obj {
        Some(o) if is_instance_of_global(scope, global, o.into(), "Element") => {
            RootKind::Element(o)
        }
        Some(o) if prop_i32(scope, o, "nodeType") == Some(9) => RootKind::Document(o),
        _ => RootKind::Implicit,
    };
    let root_el = match root_kind {
        RootKind::Element(e) => Some(e),
        _ => None,
    };
    let root_doc = match root_kind {
        RootKind::Document(d) => Some(d),
        _ => None,
    };
    let root_has_box = match root_kind {
        RootKind::Implicit => true,
        RootKind::Document(d) => is_doc_active(scope, global, d),
        RootKind::Element(el) => {
            is_target_in_active_document(scope, el)
                && !cache.has_display_none_chain(scope, global, el)
        }
    };
    if !root_has_box {
        return RootClipContext {
            root_kind,
            root_el,
            root_doc,
            root_has_box: false,
            raw_x0: 0.0,
            raw_y0: 0.0,
            raw_x1: 0.0,
            raw_y1: 0.0,
            rb_x0: 0.0,
            rb_y0: 0.0,
            rb_x1: 0.0,
            rb_y1: 0.0,
            clip_x0: 0.0,
            clip_y0: 0.0,
            clip_x1: 0.0,
            clip_y1: 0.0,
            scroll_margin: String::new(),
            batch_results: None,
        };
    }

    let root_cs = root_el.and_then(|el| {
        call_global(scope, global, "getComputedStyle", &[el.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    });
    let root_cb = root_el
        .zip(root_cs)
        .and_then(|(el, cs)| elem_overflow_clip_box_from_cs(scope, global, el, cs));
    let (rb_x, rb_y, rb_w, rb_h) = match root_kind {
        RootKind::Element(_) => root_cb
            .map(|cb| (cb.x, cb.y, cb.w, cb.h))
            .unwrap_or((0.0, 0.0, vw, vh)),
        RootKind::Document(d) => {
            let (dw, dh) = doc_viewport_wh(scope, global, d, cache);
            (0.0, 0.0, dw, dh)
        }
        RootKind::Implicit => (0.0, 0.0, vw, vh),
    };
    let (raw_x0, raw_y0, raw_x1, raw_y1) = (rb_x, rb_y, rb_x + rb_w, rb_y + rb_h);
    let rmk = istr(scope, b"rootMargin");
    let rm_str = st
        .get(scope, rmk.into())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let (mt, mr, mb, ml) = parse_margin_px(&rm_str, rb_w, rb_h);
    let (mut rb_x0, mut rb_x1) = snap_margin_collapse(rb_x - ml, rb_x + rb_w + mr);
    let (mut rb_y0, mut rb_y1) = snap_margin_collapse(rb_y - mt, rb_y + rb_h + mb);
    if let Some(cs) = root_cs
        && let Some((px0, py0, px1, py1)) =
            super::intersection_proj::elem_clip_path_bbox_from_cs(scope, cs, rb_x, rb_y, rb_w, rb_h)
    {
        rb_x0 = rb_x0.max(px0 - ml);
        rb_x1 = rb_x1.min(px1 + mr);
        rb_y0 = rb_y0.max(py0 - mt);
        rb_y1 = rb_y1.min(py1 + mb);
    }

    let smk = istr(scope, b"scrollMargin");
    let sm_str = st
        .get(scope, smk.into())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let root_is_scroller = root_el.is_none() || root_cb.is_some_and(|cb| cb.is_scroll_container);
    let (clip_x0, clip_x1, clip_y0, clip_y1) = if root_is_scroller {
        let (smt, smr, smb, sml) = parse_margin_px(&sm_str, rb_w, rb_h);
        let (cx0, cx1) = snap_margin_collapse(rb_x0 - sml, rb_x1 + smr);
        let (cy0, cy1) = snap_margin_collapse(rb_y0 - smt, rb_y1 + smb);
        (cx0, cx1, cy0, cy1)
    } else {
        (rb_x0, rb_x1, rb_y0, rb_y1)
    };
    RootClipContext {
        root_kind,
        root_el,
        root_doc,
        root_has_box: true,
        raw_x0,
        raw_y0,
        raw_x1,
        raw_y1,
        rb_x0,
        rb_y0,
        rb_x1,
        rb_y1,
        clip_x0,
        clip_y0,
        clip_x1,
        clip_y1,
        scroll_margin: sm_str,
        batch_results: None,
    }
}

pub(crate) fn build_root_clip_context<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Object>,
    targets: &[Local<'_, v8::Value>],
    cache: &mut super::intersection_api::IoPassCache,
) -> RootClipContext<'s> {
    let mut ctx = build_root_clip_context_header(scope, global, st, cache);
    if ctx.root_has_box
        && let Some(plan) = plan_intersection_batch(scope, global, &ctx, targets, cache)
    {
        ctx.batch_results = run_intersection_batch_plan(scope, &plan, &plan.target_nids);
    }
    ctx
}

pub(crate) fn plan_intersection_batch(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ctx: &RootClipContext<'_>,
    targets: &[Local<'_, v8::Value>],
    cache: &mut super::intersection_api::IoPassCache,
) -> Option<IoBatchPlan> {
    if !ctx.root_has_box
        || super::intersection_api::observer_cache::has_live_waapi_animations(scope, global)
        || crate::document::has_active_css_animations(scope)
        || targets.is_empty()
    {
        return None;
    }

    let mut target_nids: Vec<i32> = Vec::with_capacity(targets.len());
    let mut preferred_active_target: Option<Local<v8::Object>> = None;
    for &tv in targets {
        let Some(to) = as_obj(tv) else {
            continue;
        };
        if let Some(nid) = super::domcore_node::nid_i32(scope, to)
            && nid >= 0
        {
            if preferred_active_target.is_none()
                && (crate::dom_direct::with_dom_tree(scope, |h| h.is_connected(nid)) == Some(true)
                    || crate::webidl::cssom::font_presence::is_iframe_doc_fast(scope, global, to))
            {
                preferred_active_target = Some(to);
            }
            target_nids.push(nid);
        }
    }
    // If every target is detached/inactive, skip the batch layout sync so
    // `evaluate_target_intersection` handles them with zero layout cost.
    let t0 = preferred_active_target?;
    let top_doc = crate::dom_wrapper::cached_main_doc_fast(scope)
        .or_else(|| prop_obj(scope, global, "document"))?;
    let t0_doc = doc_of_node(scope, t0)?;

    let root_el_nid = ctx
        .root_el
        .and_then(|re| super::domcore_node::nid_i32(scope, re));
    let (space, space_key) = if t0_doc.strict_equals(top_doc.into()) {
        if let Some(rd) = ctx.root_doc
            && !rd.strict_equals(top_doc.into())
        {
            return None;
        }
        if let Some(re) = ctx.root_el
            && !doc_of_node(scope, re).is_some_and(|d| d.strict_equals(top_doc.into()))
        {
            return None;
        }
        (
            crate::layout_host::IoBatchTargetSpace::SameDoc {
                iframe_root_and_vp: None,
            },
            IoBatchSpaceKey::MainDoc,
        )
    } else {
        if !is_doc_active(scope, global, t0_doc) {
            return None;
        }
        let de = prop_obj(scope, t0_doc, "documentElement")?;
        let iframe_root_nid = super::domcore_node::nid_i32(scope, de)?;
        let iframe_vp = super::domcore_elem_box::resolve_iframe_vp_cached(scope, global, de)?;
        let root_in_same_iframe = ctx
            .root_doc
            .is_some_and(|rd| rd.strict_equals(t0_doc.into()))
            || ctx.root_el.is_some_and(|re| {
                doc_of_node(scope, re).is_some_and(|d| d.strict_equals(t0_doc.into()))
            });
        if root_in_same_iframe {
            (
                crate::layout_host::IoBatchTargetSpace::SameDoc {
                    iframe_root_and_vp: Some((iframe_root_nid, iframe_vp)),
                },
                IoBatchSpaceKey::SameIframe(
                    iframe_root_nid,
                    iframe_vp.0.to_bits(),
                    iframe_vp.1.to_bits(),
                    iframe_vp.2,
                ),
            )
        } else if matches!(ctx.root_kind, RootKind::Implicit)
            || ctx.root_el.is_some_and(|re| {
                doc_of_node(scope, re).is_some_and(|d| d.strict_equals(top_doc.into()))
            })
        {
            let frame_el = get_prop(scope, t0_doc, "_iframeEl")
                .filter(|v| v.is_object() && !v.is_null())
                .and_then(as_obj)?;
            if crate::webidl::core::v8_util::prop_bool(scope, frame_el, "_isAuxPopup") {
                return None;
            }
            let frame_el_nid = super::domcore_node::nid_i32(scope, frame_el)?;
            if crate::dom_direct::with_dom_tree(scope, |h| h.is_connected(frame_el_nid))
                != Some(true)
            {
                return None;
            }
            let same_origin_with_top = cache.same_origin_domain(scope, global, t0_doc, top_doc);
            let implicit_cross_origin =
                matches!(ctx.root_kind, RootKind::Implicit) && !same_origin_with_top;
            (
                crate::layout_host::IoBatchTargetSpace::SingleIframeToMain {
                    iframe_root_nid,
                    iframe_vp,
                    frame_el_nid,
                    implicit_cross_origin,
                    same_origin_with_top,
                },
                IoBatchSpaceKey::SingleIframeToMain(
                    iframe_root_nid,
                    iframe_vp.0.to_bits(),
                    iframe_vp.1.to_bits(),
                    iframe_vp.2,
                    frame_el_nid,
                    implicit_cross_origin,
                    same_origin_with_top,
                ),
            )
        } else {
            return None;
        }
    };

    let raw_root = [ctx.raw_x0, ctx.raw_y0, ctx.raw_x1, ctx.raw_y1];
    let root_bounds = [ctx.rb_x0, ctx.rb_y0, ctx.rb_x1, ctx.rb_y1];
    let root_clip = [ctx.clip_x0, ctx.clip_y0, ctx.clip_x1, ctx.clip_y1];
    let force_used_iframe = ctx.root_doc.is_some();
    let key = IoBatchGroupKey {
        space_key,
        root_el_nid,
        raw_root_bits: raw_root.map(f64::to_bits),
        root_bounds_bits: root_bounds.map(f64::to_bits),
        root_clip_bits: root_clip.map(f64::to_bits),
        scroll_margin: ctx.scroll_margin.clone(),
        force_used_iframe,
    };
    Some(IoBatchPlan {
        key,
        space,
        raw_root,
        root_bounds,
        root_clip,
        target_nids,
    })
}

pub(crate) fn run_intersection_batch_plan(
    scope: &mut v8::PinScope<'_, '_>,
    plan: &IoBatchPlan,
    target_nids: &[i32],
) -> Option<Rc<FxMap<i32, TargetGeom>>> {
    let req = crate::layout_host::IoBatchRequest {
        space: plan.space,
        root_el_nid: plan.key.root_el_nid,
        raw_root: plan.raw_root,
        root_bounds: plan.root_bounds,
        root_clip: plan.root_clip,
        scroll_margin: &plan.key.scroll_margin,
        target_nids,
    };
    let results =
        crate::layout_host::with_layout_host_ref(scope, |h| h.compute_intersection_batch(&req))?;
    if results.is_empty() {
        return None;
    }
    let force_used_iframe = plan.key.force_used_iframe;
    let mut map: FxMap<i32, TargetGeom> =
        FxMap::with_capacity_and_hasher(results.len(), Default::default());
    for r in results {
        map.insert(
            r.nid,
            TargetGeom {
                active: r.active,
                rx: r.rx,
                ry: r.ry,
                rw: r.rw,
                rh: r.rh,
                ix0: r.ix0,
                iy0: r.iy0,
                iw: r.iw,
                ih: r.ih,
                overlaps: r.overlaps,
                ratio: r.ratio,
                zero_root_bounds: r.zero_root_bounds,
                null_root_bounds: r.null_root_bounds,
                used_iframe: r.used_iframe || force_used_iframe,
            },
        );
    }
    Some(Rc::new(map))
}

/// CSS Overflow 3 §4.2: adjust an element's overflow clip box according to
/// `overflow-clip-margin` (`content-box` / `padding-box` / `border-box` + optional
/// non-negative `<length>` expansion on `overflow: clip` axes).
#[allow(clippy::too_many_arguments)] // Overflow-clip-margin expansion takes V8 scope, element, rect bounds, and style flags
pub(crate) fn apply_overflow_clip_margin(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    el: Local<v8::Object>,
    cs_opt: Option<Local<v8::Object>>,
    bx: f64,
    by: f64,
    bw: f64,
    bh: f64,
    pad_box: (f64, f64, f64, f64),
    ox: &str,
    oy: &str,
    ocm_raw: &str,
) -> (f64, f64, f64, f64) {
    let low = ocm_raw.trim().to_ascii_lowercase();
    let is_svg = get_prop(scope, el, "localName")
        .is_some_and(|v| v.to_rust_string_lossy(scope).eq_ignore_ascii_case("svg"));
    let mut visual_box: Option<&str> = None;
    let mut margin_px = 0.0f64;
    for tok in low.split_whitespace() {
        match tok {
            "content-box" | "padding-box" | "border-box" => visual_box = Some(tok),
            _ => {
                if let Some(n) = tok.strip_suffix("px").and_then(|s| s.parse::<f64>().ok())
                    && n.is_finite()
                    && n > 0.0
                {
                    margin_px = n;
                }
            }
        }
    }
    let eff_box = visual_box.unwrap_or(if is_svg { "content-box" } else { "padding-box" });
    let (mut x, mut y, mut w, mut h) = match eff_box {
        "border-box" => (bx, by, bw, bh),
        "content-box" => {
            let cs = cs_opt.or_else(|| {
                call_global(scope, global, "getComputedStyle", &[el.into()])
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            });
            if let Some(c) = cs {
                let z = super::domcore_elem_box::query_node_css_zoom(scope, global, el);
                let bl = cs_px(scope, c, "borderLeftWidth") * z;
                let br = cs_px(scope, c, "borderRightWidth") * z;
                let bt = cs_px(scope, c, "borderTopWidth") * z;
                let bb = cs_px(scope, c, "borderBottomWidth") * z;
                let pl = cs_px(scope, c, "paddingLeft") * z;
                let pr = cs_px(scope, c, "paddingRight") * z;
                let pt = cs_px(scope, c, "paddingTop") * z;
                let pb = cs_px(scope, c, "paddingBottom") * z;
                (
                    bx + bl + pl,
                    by + bt + pt,
                    (bw - bl - br - pl - pr).max(0.0),
                    (bh - bt - bb - pt - pb).max(0.0),
                )
            } else {
                pad_box
            }
        }
        _ => pad_box,
    };
    if margin_px > 0.0 {
        let z = super::domcore_elem_box::query_node_css_zoom(scope, global, el);
        let m = margin_px * z;
        if ox == "clip" {
            x -= m;
            w += 2.0 * m;
        }
        if oy == "clip" {
            y -= m;
            h += 2.0 * m;
        }
    }
    (x, y, w, h)
}

/// W3C IntersectionObserver §3.2.8: SVG graphic targets use their paint/visual
/// bounding box (fill bbox expanded by half `stroke-width` when `stroke` paints).
pub(crate) fn expand_svg_stroke_rect(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    to: Local<v8::Object>,
    rx: f64,
    ry: f64,
    rw: f64,
    rh: f64,
) -> (f64, f64, f64, f64) {
    let ns = get_prop(scope, to, "namespaceURI")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if ns != "http://www.w3.org/2000/svg" {
        return (rx, ry, rw, rh);
    }
    let tag = get_prop(scope, to, "localName")
        .map(|v| v.to_rust_string_lossy(scope).to_ascii_lowercase())
        .unwrap_or_default();
    if !matches!(
        tag.as_str(),
        "rect" | "circle" | "ellipse" | "line" | "polyline" | "polygon" | "path"
    ) {
        return (rx, ry, rw, rh);
    }
    let attr_str = |scope: &mut v8::PinScope<'_, '_>, node: Local<'_, v8::Object>, name: &str| {
        let k = v8::String::new(scope, name)?;
        call_method(scope, node, "getAttribute", &[k.into()])
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
    };
    let cs = call_global(scope, global, "getComputedStyle", &[to.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let stroke_val = cs
        .map(|c| cs_str(scope, c, "stroke"))
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("none"))
        .or_else(|| {
            let mut cur = Some(Local::new(scope, to));
            for _ in 0..32 {
                let node = cur?;
                if let Some(a) = attr_str(scope, node, "stroke") {
                    let t = a.trim();
                    if !t.is_empty() {
                        return Some(t.to_string());
                    }
                }
                cur = flat_tree_parent(scope, node);
            }
            None
        })
        .unwrap_or_default();
    if stroke_val.is_empty()
        || stroke_val.eq_ignore_ascii_case("none")
        || stroke_val.eq_ignore_ascii_case("transparent")
    {
        return (rx, ry, rw, rh);
    }
    let parse_sw = |s: &str| -> Option<f64> {
        let t = s.trim().trim_end_matches("px").trim();
        t.parse::<f64>().ok().filter(|n| n.is_finite() && *n >= 0.0)
    };
    let sw_attr = attr_str(scope, to, "stroke-width").and_then(|s| parse_sw(&s));
    let sw = sw_attr
        .or_else(|| cs.and_then(|c| parse_sw(&cs_str(scope, c, "strokeWidth"))))
        .unwrap_or(1.0);
    if sw <= 0.0 {
        return (rx, ry, rw, rh);
    }
    let mut scale = 1.0f64;
    let mut cur = flat_tree_parent(scope, to);
    for _ in 0..32 {
        let Some(node) = cur else {
            break;
        };
        if get_prop(scope, node, "localName")
            .is_some_and(|v| v.to_rust_string_lossy(scope).eq_ignore_ascii_case("svg"))
        {
            if let Some(vb) = attr_str(scope, node, "viewBox") {
                let nums: Vec<f64> = vb
                    .split(|c: char| c == ',' || c.is_whitespace())
                    .filter_map(|t| t.parse::<f64>().ok().filter(|n| n.is_finite()))
                    .collect();
                if nums.len() == 4
                    && nums[2] > 0.0
                    && nums[3] > 0.0
                    && let Some(sr) = call_method(scope, node, "getBoundingClientRect", &[])
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let (_, _, sw_px, sh_px) = rect_nums(scope, sr);
                    scale = (sw_px / nums[2]).min(sh_px / nums[3]);
                }
            }
            break;
        }
        cur = flat_tree_parent(scope, node);
    }
    let half = sw * scale * 0.5;
    (rx - half, ry - half, rw + 2.0 * half, rh + 2.0 * half)
}
