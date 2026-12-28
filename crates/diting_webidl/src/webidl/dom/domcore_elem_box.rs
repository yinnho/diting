//! Native `Element` box/scroll geometry (`offset*`, `client*`, `scroll*`,
//! `getBoundingClientRect`, `getClientRects`, `checkVisibility`, `role`,
//! `scrollIntoView`, `scrollTo`, `scroll`, `scrollBy`).
//! Animation (`animate`/`getAnimations`) and `ParentNode`/`ChildNode` mutators
//! live in `domcore_elem_mut_d2.rs`.

use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::webidl_cb;
use v8::Local;

use super::domcore_elem_mut::{
    cb_anim_end_timer, cb_anim_timing, cb_el_animate, cb_el_before_after_replace, cb_el_remove,
    install_element_anim_and_mutators,
};
pub(crate) use super::domcore_elem_mut::{cb_el_append, cb_el_prepend, cb_el_replace_children};
use super::domcore_elem_query::{cb_refl_null_get, cb_refl_null_set};
use super::domcore_elem_scroll::{
    cb_el_scroll_by, cb_el_scroll_into_view, cb_el_scroll_pos_get, cb_el_scroll_pos_set,
    cb_el_scroll_to, cb_fire_scroll_timer, cb_smooth_scroll_tick,
};
use super::domcore_node::nid_i32;
use crate::webidl::cssom::font_presence::{
    clean_f32_coord, clean_rect4, display_none_rust, font_box_wh, has_element_child_fast,
    inline_px_rust, is_iframe_doc_fast,
};
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, v8_str};
use crate::webidl::svg::svg_values::{svg_dacc, svg_dmth};

crate::webidl::core::v8_util::ext_refs!(=>
    cb_el_geom_get, cb_el_current_css_zoom_get, cb_el_scroll_pos_get, cb_el_scroll_pos_set,
    cb_fire_scroll_timer, cb_el_gbcr, cb_el_gcr, cb_el_check_visibility, cb_el_scroll_into_view,
    cb_el_scroll_to, cb_el_scroll_by, cb_el_animate, cb_anim_end_timer, cb_anim_timing,
    cb_el_remove, cb_el_append, cb_el_prepend, cb_el_replace_children,
    cb_el_before_after_replace, cb_smooth_scroll_tick,
);

pub(crate) fn query_node_css_zoom(
    scope: &mut v8::PinScope<'_, '_>,
    _global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> f64 {
    let Some(nid) = nid_i32(scope, el) else {
        return 1.0;
    };
    match crate::layout_host::with_layout_host(scope, |h| h.css_zoom(nid)) {
        Some(z) if z.is_finite() && z > 0.0 => clean_f32_coord(z),
        _ => 1.0,
    }
}

pub(crate) fn query_current_css_zoom(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> f64 {
    let conn = get_prop(scope, el, "isConnected").is_some_and(|v| v.boolean_value(scope));
    if !conn || super::intersection_geom::has_display_none_in_chain(scope, global, el) {
        return 1.0;
    }
    query_node_css_zoom(scope, global, el)
}

fn check_elem_brand(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    require_html: bool,
) -> bool {
    let want = if require_html {
        crate::dom_wrapper::DOM_BRAND_HTML
    } else {
        crate::dom_wrapper::DOM_BRAND_ELEMENT
    };
    if crate::dom_wrapper::dom_node_nid_and_brand(scope, this).is_some_and(|(_, b)| (b & want) != 0)
    {
        return true;
    }
    crate::webidl::core::convert::illegal_invocation(scope);
    false
}

webidl_cb!(fn cb_el_current_css_zoom_get(scope, args, mut rv) {
    if scope.is_execution_terminating() {
        return;
    }
    let this = args.this();
    if !check_elem_brand(scope, this, false) {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let z = query_current_css_zoom(scope, global, this);
    rv.set_double(z);
});

// ---------- Box & scroll geometry -------------------------------------------

pub(crate) fn is_viewport_root(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
) -> bool {
    let mut tag_is_html = false;
    let mut tag_is_body = false;
    if let Some(nid) = nid_i32(scope, el)
        && let Some((h, b)) = crate::dom_direct::with_dom_tree(scope, |h| {
            let tag = h.raw_tag_name(nid);
            (
                tag.eq_ignore_ascii_case("html"),
                tag.eq_ignore_ascii_case("body"),
            )
        })
    {
        if !h && !b {
            return false;
        }
        tag_is_html = h;
        tag_is_body = b;
    }
    if !tag_is_html && !tag_is_body {
        match get_prop(scope, el, "tagName")
            .and_then(|v| v.to_string(scope))
            .map(|s| s.to_rust_string_lossy(scope))
            .as_deref()
        {
            Some("HTML") => tag_is_html = true,
            Some("BODY") => tag_is_body = true,
            _ => return false,
        }
    }
    let Some(doc) = get_prop(scope, el, "ownerDocument")
        .filter(|v| v.is_object() && !v.is_null())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return tag_is_html;
    };
    let is_quirks = get_prop(scope, doc, "compatMode")
        .is_some_and(|v| v.to_rust_string_lossy(scope) == "BackCompat");
    if !is_quirks {
        return tag_is_html
            && get_prop(scope, doc, "documentElement").is_some_and(|r| r.strict_equals(el.into()));
    }
    tag_is_body
        && get_prop(scope, doc, "scrollingElement")
            .is_some_and(|se| !se.is_null_or_undefined() && se.strict_equals(el.into()))
}

/// Returns the document's root `<html>` element when `el` is the viewport
/// scrolling element (so viewport scroll extent and iframe viewport scroll
/// offsets share one canonical storage node even in Quirks Mode where
/// `document.scrollingElement === document.body`).
pub(crate) fn viewport_storage_el<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'s, v8::Object>,
) -> Local<'s, v8::Object> {
    if is_viewport_root(scope, el) {
        let doc = get_prop(scope, el, "ownerDocument")
            .filter(|v| v.is_object() && !v.is_null())
            .or_else(|| get_prop(scope, global, "document"))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
        if let Some(root) = doc
            .and_then(|d| get_prop(scope, d, "documentElement"))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            return root;
        }
    }
    el
}

pub(crate) fn is_node_viewport_fixed(
    scope: &mut v8::PinScope<'_, '_>,
    _global: Local<'_, v8::Object>,
    nid: i32,
) -> bool {
    crate::layout_host::with_layout_host_ref(scope, |h| h.is_viewport_fixed(nid)).unwrap_or(false)
}

pub(crate) fn root_scroll_xy(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> (f64, f64) {
    let rnid_i = get_prop(scope, global, "document")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|doc| get_prop(scope, doc, "documentElement"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|root| crate::dom_wrapper::dom_node_nid_opt(scope, root))
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    crate::layout_host::with_layout_host(scope, |h| {
        let (x, y) = h.scroll_pos(rnid_i, true);
        (
            if x.is_nan() { 0.0 } else { x },
            if y.is_nan() { 0.0 } else { y },
        )
    })
    .unwrap_or((0.0, 0.0))
}

pub(crate) fn format_iframe_vp_arg(w: f32, h: f32, no_scroll: bool) -> String {
    if no_scroll {
        format!("{w},{h},noscroll")
    } else {
        format!("{w},{h}")
    }
}

/// Resolve an element's enclosing iframe viewport `(w, h, no_scroll)` using the
/// pure-Rust host cache keyed by `(iframe_root, host_layout_epoch,
/// host_layout_rev, host_viewport)`. Returns `None` for main-document or
/// non-iframe elements without touching JS `_ditingIframeViewport`.
pub(crate) fn resolve_iframe_vp_cached(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> Option<(f32, f32, bool)> {
    let nid = nid_i32(scope, el)?;
    match crate::layout_host::with_layout_host_ref(scope, |h| h.cached_iframe_viewport(nid))
        .flatten()
    {
        Some(crate::layout_host::IframeVpLookup::MainDoc) => return None,
        Some(crate::layout_host::IframeVpLookup::CachedIframe {
            w, h, no_scroll, ..
        }) => return Some((w, h, no_scroll)),
        Some(crate::layout_host::IframeVpLookup::UncachedSubtree { root_nid }) => {
            if !is_iframe_doc_fast(scope, global, el) {
                return None;
            }
            let ivp = call_global(scope, global, "_ditingIframeViewport", &[el.into()])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
            let iw = get_prop(scope, ivp, "w")
                .and_then(|v| v.number_value(scope))
                .filter(|v| v.is_finite() && *v > 0.0)
                .unwrap_or(300.0) as f32;
            let ih = get_prop(scope, ivp, "h")
                .and_then(|v| v.number_value(scope))
                .filter(|v| v.is_finite() && *v > 0.0)
                .unwrap_or(150.0) as f32;
            let no_scroll = crate::webidl::core::v8_util::prop_bool(scope, ivp, "noScroll");
            let host_is_main_connected = get_prop(scope, el, "ownerDocument")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|d| get_prop(scope, d, "_iframeEl"))
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|fe| nid_i32(scope, fe))
                .and_then(|fnid| crate::dom_direct::with_dom_tree(scope, |h| h.is_connected(fnid)))
                == Some(true);
            if host_is_main_connected {
                crate::layout_host::with_layout_host_ref(scope, |h| {
                    h.store_iframe_viewport(root_nid, iw, ih, no_scroll);
                });
            }
            return Some((iw, ih, no_scroll));
        }
        None => {}
    }
    if !is_iframe_doc_fast(scope, global, el) {
        return None;
    }
    let ivp = call_global(scope, global, "_ditingIframeViewport", &[el.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let iw = get_prop(scope, ivp, "w")
        .and_then(|v| v.number_value(scope))
        .filter(|v| v.is_finite() && *v > 0.0)
        .unwrap_or(300.0) as f32;
    let ih = get_prop(scope, ivp, "h")
        .and_then(|v| v.number_value(scope))
        .filter(|v| v.is_finite() && *v > 0.0)
        .unwrap_or(150.0) as f32;
    let no_scroll = crate::webidl::core::v8_util::prop_bool(scope, ivp, "noScroll");
    Some((iw, ih, no_scroll))
}

pub(crate) fn query_client_offset_geom(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    need_offset_parent: bool,
) -> Option<[f64; 6]> {
    let nid = nid_i32(scope, el)?;
    let mut op_arg = if need_offset_parent {
        offset_parent_native(scope, global, el)
            .and_then(|o| nid_i32(scope, o))
            .map(|i| i.to_string())
            .unwrap_or_default()
    } else {
        String::new()
    };
    if let Some((iw, ih, no_scroll)) = resolve_iframe_vp_cached(scope, global, el) {
        op_arg.push('@');
        op_arg.push_str(&format_iframe_vp_arg(iw, ih, no_scroll));
    }
    crate::layout_host::with_layout_host(scope, |h| h.client_offset_geom(nid, &op_arg)).flatten()
}

pub(crate) fn root_scroller<'s>(
    _scope: &mut v8::PinScope<'s, '_>,
    _global: Local<'_, v8::Object>,
    el: Local<'s, v8::Object>,
) -> Local<'s, v8::Object> {
    el
}

fn iframe_vp_arg_str(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> String {
    resolve_iframe_vp_cached(scope, global, el)
        .map(|(w, h, no_scroll)| format_iframe_vp_arg(w, h, no_scroll))
        .unwrap_or_default()
}

/// What the viewport reserves for classic scrollbars: `[vbar, hbar, left,
/// right, top, bottom]` px (see the `viewport_bars` op). `None` off the
/// html/body roots or without a layout verdict.
fn viewport_reserve(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> Option<[f64; 6]> {
    let ni = nid_i32(scope, el)?;
    let a2_str = iframe_vp_arg_str(scope, global, el);
    crate::layout_host::with_layout_host(scope, |h| h.viewport_bars(ni, &a2_str)).flatten()
}

/// Classic scrollbar thickness (px) the viewport shows along an axis, for
/// the `html` root only (the engine's other root-like element keeps its
/// window-sized client box).
pub(crate) fn viewport_bar(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    axis_w: bool,
) -> f64 {
    let is_html = get_prop(scope, el, "tagName")
        .and_then(|v| v.to_string(scope))
        .is_some_and(|s| s.to_rust_string_lossy(scope) == "HTML");
    if !is_html {
        return 0.0;
    }
    viewport_reserve(scope, global, el).map_or(0.0, |r| if axis_w { r[0] } else { r[1] })
}

pub(crate) fn el_scroll_extent(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    axis_w: bool,
) -> Option<f64> {
    let ni = nid_i32(scope, el)?;
    let a2_str = iframe_vp_arg_str(scope, global, el);
    let pair =
        crate::layout_host::with_layout_host(scope, |h| h.scroll_extent(ni, &a2_str)).flatten()?;
    let chosen = if axis_w { pair[0] } else { pair[1] };
    let z = query_current_css_zoom(scope, global, el);
    let unzoomed = if (z - 1.0).abs() > 1e-6 {
        chosen / z
    } else {
        chosen
    };
    Some(unzoomed.round().max(0.0))
}

pub(crate) fn win_dim(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    axis_w: bool,
) -> f64 {
    let k = if axis_w { "innerWidth" } else { "innerHeight" };
    let def = if axis_w { 1280.0 } else { 720.0 };
    get_prop(scope, global, k)
        .filter(|v| v.boolean_value(scope))
        .and_then(|v| v.number_value(scope))
        .filter(|n| n.is_finite())
        .unwrap_or(def)
}

use crate::layout_host::{DomFallbackFloat as MockFloatAlign, DomFallbackWidth as MockBoxWidth};

struct MockBoxInfo {
    width: MockBoxWidth,
    float_align: MockFloatAlign,
}

fn query_mock_offset_top(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
) -> Option<f64> {
    let nid = nid_i32(scope, el)?;
    crate::layout_host::with_layout_host_ref(scope, |h| h.fallback_box_geom(nid, true).offset_top)
        .flatten()
}

fn query_mock_box_info(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> MockBoxInfo {
    let unknown = MockBoxInfo {
        width: MockBoxWidth::Unknown,
        float_align: MockFloatAlign::None,
    };
    let Some(nid) = nid_i32(scope, el) else {
        return unknown;
    };
    let Some(geom) =
        crate::layout_host::with_layout_host_ref(scope, |h| h.fallback_box_geom(nid, false))
    else {
        return unknown;
    };
    MockBoxInfo {
        width: geom.width,
        float_align: geom.float_align,
    }
}

fn is_mock_block_container_tag_checked(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    already_connected: bool,
) -> bool {
    if !already_connected
        && !get_prop(scope, el, "isConnected").is_some_and(|v| v.boolean_value(scope))
    {
        return false;
    }
    let tag = get_prop(scope, el, "tagName")
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if matches!(
        tag.as_str(),
        "A" | "ABBR"
            | "B"
            | "BDI"
            | "BDO"
            | "BR"
            | "BUTTON"
            | "CITE"
            | "CODE"
            | "DATA"
            | "DFN"
            | "EM"
            | "I"
            | "IMG"
            | "INPUT"
            | "KBD"
            | "LABEL"
            | "LI"
            | "MARK"
            | "METER"
            | "OUTPUT"
            | "PROGRESS"
            | "Q"
            | "S"
            | "SAMP"
            | "SELECT"
            | "SMALL"
            | "SPAN"
            | "STRONG"
            | "SUB"
            | "SUP"
            | "SVG"
            | "TD"
            | "TEXTAREA"
            | "TH"
            | "TIME"
            | "U"
            | "VAR"
            | "WBR"
    ) {
        return false;
    }
    has_element_child_fast(scope, global, el)
}

fn query_layout_rect_fast(
    scope: &mut v8::PinScope<'_, '_>,
    nid: i32,
) -> Option<(f64, f64, f64, f64)> {
    crate::layout_host::with_layout_host(scope, |h| h.layout_rect(nid, None))
        .flatten()
        .map(clean_rect4)
}

fn query_local_rect_fast(
    scope: &mut v8::PinScope<'_, '_>,
    nid: i32,
) -> Option<(f64, f64, f64, f64)> {
    let g =
        crate::layout_host::with_layout_host_ref(scope, |h| h.local_geom(nid, None)).flatten()?;
    Some((g[0], g[1], g[2], g[3]))
}

pub(crate) fn el_extent(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    axis_w: bool,
    fallback: f64,
) -> f64 {
    let axis_k = if axis_w { "w" } else { "h" };
    if is_viewport_root(scope, el) {
        if let Some((iw, ih, _)) = resolve_iframe_vp_cached(scope, global, el) {
            return if axis_w { f64::from(iw) } else { f64::from(ih) };
        }
        return win_dim(scope, global, axis_w);
    }
    if display_none_rust(scope, global, el) {
        return 0.0;
    }
    if let Some((fw, fh)) = font_box_wh(scope, global, el) {
        return if axis_w { fw } else { fh };
    }
    if let Some(nid) = nid_i32(scope, el) {
        if let Some(ivp) = resolve_iframe_vp_cached(scope, global, el) {
            let box_opt = crate::layout_host::with_layout_host_ref(scope, |h| {
                h.local_geom(nid, Some(ivp))
                    .map(|g| (g[2], g[3]))
                    .or_else(|| h.layout_rect(nid, Some(ivp)).map(|r| (r[2], r[3])))
            })
            .flatten();
            if let Some((w, h)) = box_opt {
                let n = if axis_w { w } else { h };
                if n.is_finite() {
                    let z = query_current_css_zoom(scope, global, el);
                    let unzoomed = if (z - 1.0).abs() > 1e-6 { n / z } else { n };
                    return unzoomed.round();
                }
            }
            for helper in ["_ditingLocalBox", "_ditingLayoutBox"] {
                if let Some(lb) = call_global(scope, global, helper, &[el.into()])
                    .filter(|v| v.boolean_value(scope))
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    && let Some(n) = get_prop(scope, lb, axis_k).and_then(|v| v.number_value(scope))
                {
                    let z = query_current_css_zoom(scope, global, el);
                    let unzoomed = if (z - 1.0).abs() > 1e-6 { n / z } else { n };
                    return unzoomed.round();
                }
            }
        } else if let Some((_, _, w, h)) =
            query_local_rect_fast(scope, nid).or_else(|| query_layout_rect_fast(scope, nid))
        {
            let raw = if axis_w { w } else { h };
            let z = query_current_css_zoom(scope, global, el);
            let unzoomed = if (z - 1.0).abs() > 1e-6 { raw / z } else { raw };
            return unzoomed.round();
        }
    }
    let eff_fallback = if axis_w
        && fallback == 100.0
        && is_mock_block_container_tag_checked(scope, global, el, false)
    {
        match query_mock_box_info(scope, el).width {
            MockBoxWidth::Explicit(px) => px,
            MockBoxWidth::Shrink => fallback,
            MockBoxWidth::Block | MockBoxWidth::Unknown => {
                (win_dim(scope, global, true) - 20.0).max(100.0)
            }
        }
    } else {
        fallback
    };
    inline_px_rust(
        scope,
        global,
        el,
        if axis_w { "width" } else { "height" },
        eff_fallback,
    )
    .round()
}

pub(crate) fn is_native_scroll_container(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> bool {
    let Some(ni) = nid_i32(scope, el) else {
        return false;
    };
    let a2_s = iframe_vp_arg_str(scope, global, el);
    crate::layout_host::with_layout_host_ref(scope, |h| h.is_scroll_container(ni, &a2_s))
        .unwrap_or(false)
}

// mode: 0=offsetWidth, 1=offsetHeight, 2=offsetTop, 3=offsetLeft, 4=offsetParent,
// 5=clientWidth, 6=clientHeight, 7=scrollWidth, 8=scrollHeight
webidl_cb!(fn cb_el_geom_get(scope, args, mut rv) {
    if scope.is_execution_terminating() {
        return;
    }
    let this = args.this();
    let mode = args.data().int32_value(scope).unwrap_or(0);
    if !check_elem_brand(scope, this, mode <= 4) {
        return;
    }
    let global = scope.get_current_context().global(scope);
    match mode {
        0 | 1 => {
            let axis_w = args.data().int32_value(scope).unwrap_or(0) == 0;
            let conn = get_prop(scope, this, "isConnected").is_some_and(|v| v.boolean_value(scope))
                || call_global(scope, global, "_ditingIframeDoc", &[this.into()])
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .and_then(|d| get_prop(scope, d, "_iframeEl"))
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .and_then(|ie| get_prop(scope, ie, "isConnected"))
                    .is_some_and(|v| v.boolean_value(scope));
            let n = if conn {
                el_extent(
                    scope,
                    global,
                    this,
                    axis_w,
                    if axis_w { 100.0 } else { 20.0 },
                )
            } else {
                0.0
            };
            rv.set_double(n);
        }
        2 | 3 => {
            let is_top = args.data().int32_value(scope).unwrap_or(2) == 2;
            let n = if let Some(g) = query_client_offset_geom(scope, global, this, true) {
                if is_top {
                    g[4]
                } else {
                    g[5]
                }
            } else {
                let k = if is_top { "y" } else { "x" };
                let local_v = call_global(scope, global, "_ditingLocalBox", &[this.into()])
                    .filter(|v| v.boolean_value(scope))
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .and_then(|b| get_prop(scope, b, k))
                    .and_then(|v| v.number_value(scope))
                    .map(|v| v.round());
                if let Some(v) = local_v {
                    v
                } else if is_top
                    && get_prop(scope, this, "isConnected").is_some_and(|v| v.boolean_value(scope))
                    && !display_none_rust(scope, global, this)
                {
                    query_mock_offset_top(scope, this).unwrap_or(0.0)
                } else if !is_top
                    && !display_none_rust(scope, global, this)
                    && is_mock_block_container_tag_checked(scope, global, this, false)
                {
                    match query_mock_box_info(scope, this).float_align {
                        MockFloatAlign::Left(off) if off > 0.0 => off.round(),
                        MockFloatAlign::Right(off) => {
                            let vw = win_dim(scope, global, true);
                            let w = el_extent(scope, global, this, true, 100.0);
                            (vw - w - off - 20.0).max(0.0).round()
                        }
                        _ => 0.0,
                    }
                } else {
                    0.0
                }
            };
            rv.set_double(n);
        }
        4 => {
            let v: Local<v8::Value> = offset_parent_native(scope, global, this)
                .map(Into::into)
                .unwrap_or_else(|| v8::null(scope).into());
            rv.set(v);
        }
        5 | 6 => {
            let axis_w = args.data().int32_value(scope).unwrap_or(5) == 5;
            let is_non_replaced_inline = !is_viewport_root(scope, this)
                && get_prop(scope, this, "localName")
                    .filter(|v| v.is_string())
                    .is_some_and(|v| {
                        let ln = v.to_rust_string_lossy(scope).to_ascii_lowercase();
                        !matches!(
                            ln.as_str(),
                            "img"
                                | "iframe"
                                | "input"
                                | "textarea"
                                | "select"
                                | "button"
                                | "canvas"
                                | "video"
                                | "audio"
                                | "svg"
                                | "object"
                                | "embed"
                        )
                    })
                && nid_i32(scope, this)
                    .and_then(|nid| {
                        crate::layout_host::with_layout_host(scope, |h| {
                            h.computed_style_prop(nid, "display|style_only")
                        })
                    })
                    .filter(|d| !d.is_empty())
                    .or_else(|| {
                        call_global(scope, global, "getComputedStyle", &[this.into()])
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                            .and_then(|cs| get_prop(scope, cs, "display"))
                            .filter(|v| v.is_string())
                            .map(|v| v.to_rust_string_lossy(scope))
                    })
                    .is_some_and(|d| d == "inline" || d == "inline list-item");
            let n = if is_non_replaced_inline {
                0.0
            } else if !is_viewport_root(scope, this) {
                if let Some(g) = query_client_offset_geom(scope, global, this, false) {
                    let val = if axis_w { g[2] } else { g[3] };
                    if val > 0.0 {
                        font_box_wh(scope, global, this)
                            .map(|(fw, fh)| if axis_w { fw } else { fh })
                            .unwrap_or(val)
                    } else {
                        0.0
                    }
                } else {
                    el_extent(
                        scope,
                        global,
                        this,
                        axis_w,
                        if axis_w { 100.0 } else { 20.0 },
                    )
                }
            } else {
                let base = el_extent(
                    scope,
                    global,
                    this,
                    axis_w,
                    if axis_w { 100.0 } else { 20.0 },
                );
                (base - viewport_bar(scope, global, this, axis_w)).max(0.0)
            };
            rv.set_double(n);
        }
        7 => {
            let extent_el = viewport_storage_el(scope, global, this);
            let n = el_scroll_extent(scope, global, extent_el, true)
                .unwrap_or_else(|| el_extent(scope, global, this, true, 100.0));
            rv.set_double(n);
        }
        _ => {
            let extent_el = viewport_storage_el(scope, global, this);
            let n = el_scroll_extent(scope, global, extent_el, false)
                .unwrap_or_else(|| el_extent(scope, global, this, false, 20.0));
            rv.set_double(n);
        }
    }
});

fn new_dom_rect<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
) -> Option<Local<'s, v8::Object>> {
    let dr =
        get_prop(scope, global, "DOMRect").and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
    let xv = v8::Number::new(scope, x);
    let yv = v8::Number::new(scope, y);
    let wv = v8::Number::new(scope, w);
    let hv = v8::Number::new(scope, h);
    dr.new_instance(scope, &[xv.into(), yv.into(), wv.into(), hv.into()])
}

/// Compute a synthetic row rect for an `<option>` inside a rendered listbox
/// `<select>` (`multiple` or `size > 1`), since `<select>` is an atomic
/// replaced box in Taffy and its `<option>` children have no standalone layout
/// boxes.
fn listbox_option_rect(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    opt: Local<'_, v8::Object>,
) -> Option<(f64, f64, f64, f64)> {
    let ln = get_prop(scope, opt, "localName")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))?;
    if ln != "option" {
        return None;
    }
    if display_none_rust(scope, global, opt) {
        return None;
    }
    let mut cur =
        get_prop(scope, opt, "parentElement").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let mut sel = None;
    for _ in 0..8 {
        let Some(p) = cur else { break };
        let pln = get_prop(scope, p, "localName")
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        if pln == "select" {
            sel = Some(p);
            break;
        }
        cur =
            get_prop(scope, p, "parentElement").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    }
    let sel = sel?;
    let mk = v8_str(scope, "multiple");
    let mult = call_method(scope, sel, "hasAttribute", &[mk.into()])
        .is_some_and(|v| v.boolean_value(scope));
    let sk = v8_str(scope, "size");
    let sz = call_method(scope, sel, "getAttribute", &[sk.into()])
        .filter(|v| v.is_string())
        .and_then(|v| v.to_rust_string_lossy(scope).trim().parse::<u32>().ok())
        .unwrap_or(0);
    if !mult && sz <= 1 {
        return None;
    }
    let sel_nid = nid_i32(scope, sel)?;
    let (mut sx, mut sy, sw, sh) = crate::layout_host::with_layout_host(scope, |h| {
        let (mut x, mut y, w, bh) = clean_rect4(h.layout_rect(sel_nid, None)?);
        let (rsx, rsy) = h.scroll_pos(0, true);
        let (rsx, rsy) = (
            if rsx.is_nan() {
                0.0
            } else {
                clean_f32_coord(rsx)
            },
            if rsy.is_nan() {
                0.0
            } else {
                clean_f32_coord(rsy)
            },
        );
        if (rsx != 0.0 || rsy != 0.0) && !h.is_viewport_fixed(sel_nid) {
            x -= rsx;
            y -= rsy;
        }
        Some((x, y, w, bh))
    })
    .flatten()?;
    if sw <= 0.0 || sh <= 0.0 {
        return None;
    }
    let opts = crate::webidl::html::html_controls_sel::eval_select_options(scope, sel);
    let idx = opts.iter().position(|o| o.strict_equals(opt.into()))?;
    let scroll_top = get_prop(scope, sel, "scrollTop")
        .and_then(|v| v.number_value(scope))
        .filter(|v| v.is_finite())
        .unwrap_or(0.0);
    let row_h = 18.0;
    sx += 1.0;
    sy += 1.0 + (idx as f64) * row_h - scroll_top;
    Some((sx, sy, (sw - 2.0).max(1.0), row_h))
}

webidl_cb!(fn cb_el_gbcr(scope, args, mut rv) {
    if scope.is_execution_terminating() {
        return;
    }
    let this = args.this();
    let Some((nid_raw, brand)) = crate::dom_wrapper::dom_node_nid_and_brand(scope, this) else {
        crate::webidl::core::convert::illegal_invocation(scope);
        return;
    };
    if (brand & crate::dom_wrapper::DOM_BRAND_ELEMENT) == 0 {
        crate::webidl::core::convert::illegal_invocation(scope);
        return;
    }
    let nid_opt = (nid_raw >= 0).then_some(nid_raw);
    let global = scope.get_current_context().global(scope);
    crate::webidl::core::v8_util::priv_set(scope, global, b"diting#g:clickTarget", this.into());
    if crate::webidl::anim::anim_transition::has_any_anim_or_transition_source(scope, global) {
        crate::webidl::anim::anim_transition::ensure_before_change_snapshot(
            scope, global, this, true,
        );
    }

    // 1. Fabricated iframe documents measure in the iframe's own viewport (cached in Rust).
    if let Some(nid) = nid_opt
        && let Some((iw, ih, no_scroll)) = resolve_iframe_vp_cached(scope, global, this)
    {
        let rect_opt = crate::layout_host::with_layout_host_ref(scope, |h| {
            h.layout_rect(nid, Some((iw, ih, no_scroll)))
        })
        .flatten()
        .map(clean_rect4);
        if let Some((x, y, w, h)) = rect_opt {
            rv_opt(&mut rv, new_dom_rect(scope, global, x, y, w, h));
            return;
        }
        if is_viewport_root(scope, this) {
            rv_opt(
                &mut rv,
                new_dom_rect(scope, global, 0.0, 0.0, f64::from(iw), f64::from(ih)),
            );
            return;
        }
    }

    // html/body report the window rect — unless the viewport reserves
    // classic scrollbar/gutter room, which shrinks (and offsets) their boxes.
    let is_vp_root = is_viewport_root(scope, this);
    let reserved = is_vp_root
        && viewport_reserve(scope, global, this).is_some_and(|r| r[2..].iter().any(|v| *v > 0.0));
    if is_vp_root && !reserved {
        let ww = win_dim(scope, global, true);
        let wh = win_dim(scope, global, false);
        let (sx, sy) = root_scroll_xy(scope, global);
        let ox = if sx != 0.0 { -sx } else { 0.0 };
        let oy = if sy != 0.0 { -sy } else { 0.0 };
        rv_opt(&mut rv, new_dom_rect(scope, global, ox, oy, ww, wh));
        return;
    }

    // 2. Real layout rect (document-space -> viewport-relative by subtracting root scroll,
    // except for viewport-fixed subtrees which remain anchored to the viewport).
    if let Some(nid) = nid_opt {
        if let Some((x, y, w, h)) = crate::layout_host::with_layout_host(scope, |h| {
            let (mut x, mut y, w, bh) = clean_rect4(h.layout_rect(nid, None)?);
            let (sx, sy) = h.scroll_pos(0, true);
            let (sx, sy) = (
                if sx.is_nan() { 0.0 } else { clean_f32_coord(sx) },
                if sy.is_nan() { 0.0 } else { clean_f32_coord(sy) },
            );
            if (sx != 0.0 || sy != 0.0) && !h.is_viewport_fixed(nid) {
                x -= sx;
                y -= sy;
            }
            Some((x, y, w, bh))
        })
        .flatten()
        {
            if w == 0.0 && h == 0.0
                && let Some((ox, oy, ow, oh)) = listbox_option_rect(scope, global, this) {
                    rv_opt(&mut rv, new_dom_rect(scope, global, ox, oy, ow, oh));
                    return;
                }
            rv_opt(&mut rv, new_dom_rect(scope, global, x, y, w, h));
            return;
        }
        if let Some((ox, oy, ow, oh)) = listbox_option_rect(scope, global, this) {
            rv_opt(&mut rv, new_dom_rect(scope, global, ox, oy, ow, oh));
            return;
        }
    }

    // 3. Synthetic deterministic cell fallback when layout data is unavailable.
    // CSSOM View §5: disconnected or display:none elements yield an all-zero DOMRect.
    // Reuse the single `layout_rect`, `display_none`, `font_box_wh`, and
    // `mock_box_width` probes instead of re-entering `el_extent` twice.
    let connected = get_prop(scope, this, "isConnected").is_some_and(|v| v.boolean_value(scope));
    if !connected || display_none_rust(scope, global, this) {
        rv_opt(&mut rv, new_dom_rect(scope, global, 0.0, 0.0, 0.0, 0.0));
        return;
    }
    let cell = nid_opt.unwrap_or(0);
    let vw = win_dim(scope, global, true);
    let container_w = (vw - 20.0).max(100.0);
    let max_cols = (((vw - 20.0) / 110.0).floor() as i32).clamp(1, 12);
    const ROWS: u32 = (720 - 10) / 30;
    let col = cell.wrapping_mul(7).rem_euclid(max_cols);
    let row = ((cell.wrapping_mul(13)) as u32 % ROWS) as i32;
    let (w, h, is_block, is_explicit_container, float_align) =
        if let Some((fw, fh)) = font_box_wh(scope, global, this) {
            let block_tag = is_mock_block_container_tag_checked(scope, global, this, true);
            let mock_info = if block_tag {
                query_mock_box_info(scope, this)
            } else {
                MockBoxInfo {
                    width: MockBoxWidth::Shrink,
                    float_align: MockFloatAlign::None,
                }
            };
            let blk = fw >= container_w - 1.0
                && block_tag
                && matches!(mock_info.width, MockBoxWidth::Block | MockBoxWidth::Unknown);
            let exp = block_tag && matches!(mock_info.width, MockBoxWidth::Explicit(_));
            (fw, fh, blk, exp, mock_info.float_align)
        } else {
            let block_tag = is_mock_block_container_tag_checked(scope, global, this, true);
            let mock_info = if block_tag {
                query_mock_box_info(scope, this)
            } else {
                MockBoxInfo {
                    width: MockBoxWidth::Shrink,
                    float_align: MockFloatAlign::None,
                }
            };
            let eff_w_fallback = if block_tag {
                match mock_info.width {
                    MockBoxWidth::Explicit(px) => px,
                    MockBoxWidth::Shrink => 100.0,
                    MockBoxWidth::Block | MockBoxWidth::Unknown => container_w,
                }
            } else {
                100.0
            };
            let w = inline_px_rust(scope, global, this, "width", eff_w_fallback).round();
            let h = inline_px_rust(scope, global, this, "height", 20.0).round();
            let blk =
                block_tag && matches!(mock_info.width, MockBoxWidth::Block | MockBoxWidth::Unknown);
            let exp = block_tag && matches!(mock_info.width, MockBoxWidth::Explicit(_));
            (w, h, blk, exp, mock_info.float_align)
        };
    // CSS 2.1 §9.5.1: floated boxes align to the left/right content edge of the
    // containing block and sit beside preceding same-side floated siblings
    // rather than overlapping at `x = 10` or landing in an arbitrary hash cell.
    let x = match float_align {
        MockFloatAlign::Left(off) => (10.0 + off).min((vw - w - 10.0).max(10.0)),
        MockFloatAlign::Right(off) => (vw - w - off - 10.0).max(10.0),
        MockFloatAlign::None => {
            if (w >= container_w - 1.0 && is_block) || is_explicit_container {
                10.0
            } else {
                ((10 + col * 110) as f64).min((vw - w - 10.0).max(10.0))
            }
        }
    };
    rv_opt(&mut rv, new_dom_rect(scope, global, x, (10 + row * 30) as f64, w, h));
});

webidl_cb!(fn cb_el_gcr(scope, args, mut rv) {
    let this = args.this();
    if !check_elem_brand(scope, this, false) {
        return;
    }
    let out = v8::Array::new(scope, 1);
    if let Some(r) = call_method(scope, this, "getBoundingClientRect", &[]) {
        out.set_index(scope, 0, r);
    }
    rv.set(out.into());
});

fn cs_prop(scope: &mut v8::PinScope<'_, '_>, cs: Local<'_, v8::Object>, prop: &str) -> String {
    let pk = v8_str(scope, prop);
    call_method(scope, cs, "getPropertyValue", &[pk.into()])
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope).trim().to_string())
        .unwrap_or_default()
}

fn flat_parent_elem<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    node: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    get_prop(scope, node, "assignedSlot")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .or_else(|| {
            get_prop(scope, node, "parentElement")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        })
        .or_else(|| {
            get_prop(scope, node, "parentNode")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|p| get_prop(scope, p, "host"))
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        })
}

fn offset_parent_native<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    if let Some(nid) = nid_i32(scope, el) {
        let iframe_vp = resolve_iframe_vp_cached(scope, global, el);
        let fast_connected = if iframe_vp.is_some() {
            get_prop(scope, el, "isConnected").is_some_and(|v| v.boolean_value(scope))
        } else {
            crate::dom_direct::with_dom_tree(scope, |h| h.is_connected(nid)) == Some(true)
        };
        if !fast_connected {
            if iframe_vp.is_some()
                || !get_prop(scope, el, "isConnected").is_some_and(|v| v.boolean_value(scope))
            {
                return None;
            }
        } else if let Some(res) =
            crate::layout_host::with_layout_host_ref(scope, |h| h.offset_parent_nid(nid, iframe_vp))
                .flatten()
        {
            let pnid = res?;
            if iframe_vp.is_some() {
                if let Some(hit) = crate::dom_wrapper::wrapper_get_fast(scope, pnid) {
                    return Some(hit);
                }
            } else if let Some(obj) = super::dom_wrap_sel::wrap_el_nid_fast(scope, global, pnid) {
                return Some(obj);
            }
        }
    }
    if !get_prop(scope, el, "isConnected").is_some_and(|v| v.boolean_value(scope)) {
        return None;
    }
    if display_none_rust(scope, global, el) {
        return None;
    }
    let mut anc_chk = flat_parent_elem(scope, el);
    for _ in 0..512 {
        let Some(a) = anc_chk else {
            break;
        };
        if display_none_rust(scope, global, a) {
            return None;
        }
        anc_chk = flat_parent_elem(scope, a).filter(|n| !n.strict_equals(a.into()));
    }
    let doc = get_prop(scope, el, "ownerDocument")
        .filter(|v| v.is_object() && !v.is_null())
        .or_else(|| get_prop(scope, global, "document"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let doc_root = doc
        .and_then(|d| get_prop(scope, d, "documentElement"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let doc_body = doc
        .and_then(|d| get_prop(scope, d, "body"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    if doc_root.is_some_and(|r| r.strict_equals(el.into())) {
        return None;
    }
    let tag = get_prop(scope, el, "tagName")
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if tag.eq_ignore_ascii_case("BODY") {
        return None;
    }
    let el_cs = {
        v8::tc_scope!(let tc, scope);
        call_global(tc, global, "getComputedStyle", &[el.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    };
    let el_pos = el_cs
        .map(|cs| cs_prop(scope, cs, "position"))
        .unwrap_or_else(|| "static".to_string());
    let el_is_fixed = el_pos == "fixed";
    let el_is_static = el_pos.is_empty() || el_pos == "static";
    let mut cur = flat_parent_elem(scope, el);
    for _ in 0..512 {
        let Some(anc) = cur else {
            break;
        };
        let cs_opt = {
            v8::tc_scope!(let tc, scope);
            call_global(tc, global, "getComputedStyle", &[anc.into()])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        };
        let disp = cs_opt
            .map(|cs| cs_prop(scope, cs, "display"))
            .unwrap_or_default();
        if disp != "contents" {
            if el_is_fixed {
                if super::domcore_elem_scroll::promises::establishes_fixed_cb_full(
                    scope, global, anc, cs_opt,
                ) {
                    return Some(anc);
                }
            } else {
                if doc_body.is_some_and(|b| b.strict_equals(anc.into())) {
                    return Some(anc);
                }
                let anc_pos = cs_opt
                    .map(|cs| cs_prop(scope, cs, "position"))
                    .unwrap_or_else(|| "static".to_string());
                if !anc_pos.is_empty() && anc_pos != "static" {
                    return Some(anc);
                }
                if super::domcore_elem_scroll::promises::establishes_fixed_cb_full(
                    scope, global, anc, cs_opt,
                ) {
                    return Some(anc);
                }
                if el_is_static {
                    let atag = get_prop(scope, anc, "tagName")
                        .and_then(|v| v.to_string(scope))
                        .map(|s| s.to_rust_string_lossy(scope))
                        .unwrap_or_default();
                    if matches!(atag.as_str(), "TD" | "TH" | "TABLE") {
                        return Some(anc);
                    }
                }
            }
        }
        cur = flat_parent_elem(scope, anc).filter(|n| !n.strict_equals(anc.into()));
    }
    None
}

fn check_vis_flat_parent<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    node: Local<'_, v8::Object>,
) -> Option<Option<Local<'s, v8::Object>>> {
    // Returns `None` if `node` is unslotted light-DOM under a shadow host (not rendered),
    // `Some(None)` at the document root, or `Some(Some(parent_elem))`.
    if let Some(slot) =
        get_prop(scope, node, "assignedSlot").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        return Some(Some(slot));
    }
    if let Some(pe) =
        get_prop(scope, node, "parentElement").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if get_prop(scope, pe, "_shadowRoot")
            .or_else(|| get_prop(scope, pe, "shadowRoot"))
            .is_some_and(|v| v.is_object() && !v.is_null())
        {
            return None;
        }
        return Some(Some(pe));
    }
    if let Some(pn) =
        get_prop(scope, node, "parentNode").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        && let Some(host) =
            get_prop(scope, pn, "host").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        return Some(Some(host));
    }
    Some(None)
}

fn is_hidden_in_closed_details(
    scope: &mut v8::PinScope<'_, '_>,
    child: Local<'_, v8::Object>,
    parent: Local<'_, v8::Object>,
) -> bool {
    let pln = get_prop(scope, parent, "localName")
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if pln != "details" {
        return false;
    }
    let ok = v8_str(scope, "open");
    if call_method(scope, parent, "hasAttribute", &[ok.into()])
        .is_some_and(|v| v.boolean_value(scope))
    {
        return false;
    }
    // In a closed `<details>`, only its first direct `<summary>` child renders.
    if let Some(kids) =
        get_prop(scope, parent, "children").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let len = get_prop(scope, kids, "length")
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0);
        for i in 0..len {
            if let Some(k) = kids
                .get_index(scope, i)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let kln = get_prop(scope, k, "localName")
                    .and_then(|v| v.to_string(scope))
                    .map(|s| s.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                if kln == "summary" {
                    return !k.strict_equals(child.into());
                }
            }
        }
    }
    true
}

webidl_cb!(fn cb_el_check_visibility(scope, args, mut rv) {
    if scope.is_execution_terminating() {
        return;
    }
    let this = args.this();
    if !check_elem_brand(scope, this, false) {
        return;
    }
    if !get_prop(scope, this, "isConnected").is_some_and(|v| v.boolean_value(scope)) {
        rv.set_bool(false);
        return;
    }
    let opts = Local::<v8::Object>::try_from(args.get(0)).ok();
    let vis_on = opts.is_some_and(|o| {
        get_prop(scope, o, "checkVisibilityCSS").is_some_and(|v| v.boolean_value(scope))
            || get_prop(scope, o, "visibilityProperty").is_some_and(|v| v.boolean_value(scope))
    });
    let op_on = opts.is_some_and(|o| {
        get_prop(scope, o, "checkOpacity").is_some_and(|v| v.boolean_value(scope))
            || get_prop(scope, o, "opacityProperty").is_some_and(|v| v.boolean_value(scope))
    });
    let cv_on = opts.is_some_and(|o| {
        get_prop(scope, o, "contentVisibilityAuto").is_some_and(|v| v.boolean_value(scope))
    });
    let global = scope.get_current_context().global(scope);
    let vw = win_dim(scope, global, true);
    let vh = win_dim(scope, global, false);
    let mut opacity = 1.0f64;
    let mut cur = Some(this);
    let mut is_self = true;
    let mut steps = 0usize;
    while let Some(node) = cur {
        if steps >= 16_384 || ((steps & 0x3ff) == 0 && scope.is_execution_terminating()) {
            break;
        }
        steps += 1;
        if get_prop(scope, node, "nodeType").and_then(|v| v.int32_value(scope)) != Some(1) {
            break;
        }
        let cs_opt = {
            v8::tc_scope!(let tc, scope);
            call_global(tc, global, "getComputedStyle", &[node.into()])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        };
        let Some(cs) = cs_opt else {
            rv.set_bool(false);
            return;
        };
        let disp = cs_prop(scope, cs, "display");
        if disp == "none" || (is_self && disp == "contents") {
            rv.set_bool(false);
            return;
        }
        if is_self && vis_on && cs_prop(scope, cs, "visibility") != "visible" {
            rv.set_bool(false);
            return;
        }
        if !is_self {
            let cv = cs_prop(scope, cs, "content-visibility");
            if cv == "hidden" {
                rv.set_bool(false);
                return;
            }
            if cv_on && cv == "auto"
                && let Some(r) = call_method(scope, node, "getBoundingClientRect", &[])
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let top = get_prop(scope, r, "top")
                        .and_then(|v| v.number_value(scope))
                        .unwrap_or(0.0);
                    let bottom = get_prop(scope, r, "bottom")
                        .and_then(|v| v.number_value(scope))
                        .unwrap_or(0.0);
                    let left = get_prop(scope, r, "left")
                        .and_then(|v| v.number_value(scope))
                        .unwrap_or(0.0);
                    let right = get_prop(scope, r, "right")
                        .and_then(|v| v.number_value(scope))
                        .unwrap_or(0.0);
                    let offscreen = bottom < 0.0 || top >= vh || right < 0.0 || left >= vw;
                    if offscreen {
                        rv.set_bool(false);
                        return;
                    }
                }
        }
        if let Ok(op) = cs_prop(scope, cs, "opacity").parse::<f64>()
            && op.is_finite() {
                opacity *= op;
            }
        let Some(next_opt) = check_vis_flat_parent(scope, node) else {
            rv.set_bool(false);
            return;
        };
        if let Some(parent) = next_opt {
            if is_hidden_in_closed_details(scope, node, parent) {
                rv.set_bool(false);
                return;
            }
            if parent.strict_equals(node.into()) {
                break;
            }
            cur = Some(parent);
        } else {
            cur = None;
        }
        is_self = false;
    }
    rv.set_bool(!(op_on && opacity == 0.0));
});

pub(crate) fn install_element_box_and_mutators(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ep: Local<'_, v8::Object>,
) {
    for (i, prop) in [
        "offsetWidth",
        "offsetHeight",
        "offsetTop",
        "offsetLeft",
        "offsetParent",
        "clientWidth",
        "clientHeight",
        "scrollWidth",
        "scrollHeight",
    ]
    .iter()
    .enumerate()
    {
        let iv = v8::Integer::new(scope, i as i32);
        svg_dacc(scope, ep, prop, cb_el_geom_get, None, Some(iv.into()));
    }
    let i0 = v8::Integer::new(scope, 0);
    let i1 = v8::Integer::new(scope, 1);
    svg_dacc(
        scope,
        ep,
        "scrollTop",
        cb_el_scroll_pos_get,
        Some(cb_el_scroll_pos_set),
        Some(i0.into()),
    );
    svg_dacc(
        scope,
        ep,
        "scrollLeft",
        cb_el_scroll_pos_get,
        Some(cb_el_scroll_pos_set),
        Some(i1.into()),
    );
    svg_dmth(scope, ep, "getBoundingClientRect", 0, cb_el_gbcr, None);
    svg_dmth(scope, ep, "getClientRects", 0, cb_el_gcr, None);
    svg_dmth(
        scope,
        ep,
        "checkVisibility",
        0,
        cb_el_check_visibility,
        None,
    );

    // role (at its original position before scrollIntoView)
    {
        let rs: Local<v8::Value> = v8_str(scope, "role").into();
        svg_dacc(
            scope,
            ep,
            "role",
            cb_refl_null_get,
            Some(cb_refl_null_set),
            Some(rs),
        );
    }

    svg_dacc(
        scope,
        ep,
        "currentCSSZoom",
        cb_el_current_css_zoom_get,
        None,
        None,
    );
    svg_dmth(scope, ep, "scrollIntoView", 0, cb_el_scroll_into_view, None);
    svg_dmth(scope, ep, "scrollTo", 0, cb_el_scroll_to, None);
    svg_dmth(scope, ep, "scroll", 0, cb_el_scroll_to, None);
    svg_dmth(scope, ep, "scrollBy", 0, cb_el_scroll_by, None);
    install_element_anim_and_mutators(scope, global, ep);
}
