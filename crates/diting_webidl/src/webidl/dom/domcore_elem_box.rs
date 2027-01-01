//! Native `Element` box/scroll geometry (`offset*`, `client*`, `scroll*`,
//! `getBoundingClientRect`, `getClientRects`, `checkVisibility`, `role`,
//! `scrollIntoView`, `scrollTo`, `scroll`, `scrollBy`).
//! Animation (`animate`/`getAnimations`) and `ParentNode`/`ChildNode` mutators
//! live in `domcore_elem_mut_d2.rs`.

#[path = "domcore_elem_box_fast.rs"]
mod fast;
#[path = "domcore_elem_box_gbcr.rs"]
mod gbcr_fast;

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
    inline_px_rust,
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
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> f64 {
    let Some(nid) = nid_i32(scope, el) else {
        return 1.0;
    };
    let ivp = fast::resolve_iframe_vp_status(scope, global, el, nid).vp();
    fast::query_node_css_zoom_with_ivp(scope, nid, ivp)
}

pub(crate) fn query_current_css_zoom(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> f64 {
    let Some(nid) = nid_i32(scope, el) else {
        return 1.0;
    };
    let ivp = fast::resolve_iframe_vp_status(scope, global, el, nid).vp();
    fast::query_current_css_zoom_with_ivp(scope, global, el, nid, ivp)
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
    // fast-path: known non-html/body packed HTML tags cannot be the viewport root.
    if let Some((_, brand)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(el) {
        let tid = crate::dom_wrapper::dom_brand_tag_id(brand);
        if tid != 0 {
            if tid == 23 {
                tag_is_html = true;
            } else if tid == 22 {
                tag_is_body = true;
            } else {
                return false;
            }
        }
    }
    if !tag_is_html
        && !tag_is_body
        && let Some(nid) = nid_i32(scope, el)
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
    fast::resolve_iframe_vp_status(scope, global, el, nid).vp()
}

pub(crate) fn query_client_offset_geom(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    need_offset_parent: bool,
) -> Option<[f64; 6]> {
    let nid = nid_i32(scope, el)?;
    let status = fast::resolve_iframe_vp_status(scope, global, el, nid);
    fast::query_client_offset_geom_with_ivp(
        scope,
        global,
        el,
        nid,
        status.vp(),
        status.is_fast_connected(),
        need_offset_parent,
    )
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
    let nid_opt = nid_i32(scope, el);
    let ivp = nid_opt.and_then(|nid| fast::resolve_iframe_vp_status(scope, global, el, nid).vp());
    fast::el_extent_with_ivp(scope, global, el, nid_opt, ivp, axis_w, fallback)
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
crate::webidl::core::v8_util::webidl_fast_cb!(fn cb_el_geom_get(
    fast(iso, args, mut rv) {
        gbcr_fast::try_fast_geom_get_zero_tls(iso, &args, &mut rv)
    }
    slow(scope, args, mut rv) {
        if scope.is_execution_terminating() {
            return;
        }
        let this = args.this();
        let mode = args.data().int32_value(scope).unwrap_or(0);
        let Some((nid_opt, tag_id)) = gbcr_fast::check_elem_brand_nid_fast(scope, this, mode <= 4)
        else {
            return;
        };
        if let Some(nid) = nid_opt
            && gbcr_fast::try_fast_geom_get(scope, nid, tag_id, mode, &mut rv)
        {
            if mode <= 3 {
                gbcr_fast::maybe_snapshot_offset_transition(scope, this, nid);
            }
            return;
        }
        let global = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
        match mode {
            0 | 1 => {
                rv.set_double(fast::cb_geom_offset_extent(
                    scope,
                    global,
                    this,
                    nid_opt,
                    mode == 0,
                ));
            }
            2 | 3 => {
                let is_top = mode == 2;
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
                        && get_prop(scope, this, "isConnected")
                            .is_some_and(|v| v.boolean_value(scope))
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
                rv.set_double(fast::cb_geom_client_extent(
                    scope,
                    global,
                    this,
                    nid_opt,
                    mode == 5,
                ));
            }
            7 | 8 => {
                rv.set_double(fast::cb_geom_scroll_extent(
                    scope,
                    global,
                    this,
                    nid_opt,
                    mode == 7,
                ));
            }
            _ => {
                rv.set_double(fast::cb_geom_scroll_extent(
                    scope, global, this, nid_opt, false,
                ));
            }
        }
    }
));

#[inline]
fn new_dom_rect<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
) -> Option<Local<'s, v8::Object>> {
    gbcr_fast::new_dom_rect(scope, global, x, y, w, h)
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
    let Some((nid_opt, tag_id)) = gbcr_fast::check_elem_brand_nid_fast(scope, this, false) else {
        return;
    };
    let global = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
    crate::webidl::core::v8_util::priv_set(scope, global, b"diting#g:clickTarget", this.into());

    // Single-hop fast path for packed connected main-doc & cached-iframe elements:
    // resolves iframe viewport + layout rect in ONE `with_layout_host_ref` borrow
    // (zero `Rc` clone) and runs the transition snapshot probe AFTER layout is warm.
    if let Some(nid) = nid_opt {
        let tag_cls = gbcr_fast::classify_box_tag_fast(scope, nid, tag_id);
        match gbcr_fast::query_fast_gbcr(scope, nid, tag_cls) {
            gbcr_fast::FastGbcr::Rect((x, y, w, h), ivp) => {
                gbcr_fast::maybe_snapshot_gbcr_transition(
                    scope,
                    global,
                    this,
                    Some(nid),
                    ivp,
                    true,
                );
                if ivp.is_none()
                    && w == 0.0
                    && h == 0.0
                    && tag_cls == gbcr_fast::BoxTagClass::Option
                    && let Some((ox, oy, ow, oh)) = listbox_option_rect(scope, global, this)
                {
                    rv_opt(&mut rv, new_dom_rect(scope, global, ox, oy, ow, oh));
                    return;
                }
                rv_opt(&mut rv, new_dom_rect(scope, global, x, y, w, h));
                return;
            }
            gbcr_fast::FastGbcr::IframeMiss((iw, ih, no_scroll)) => {
                gbcr_fast::maybe_snapshot_gbcr_transition(
                    scope,
                    global,
                    this,
                    Some(nid),
                    Some((iw, ih, no_scroll)),
                    true,
                );
                if tag_cls == gbcr_fast::BoxTagClass::HtmlOrBody && is_viewport_root(scope, this) {
                    rv_opt(
                        &mut rv,
                        new_dom_rect(scope, global, 0.0, 0.0, f64::from(iw), f64::from(ih)),
                    );
                    return;
                }
            }
            gbcr_fast::FastGbcr::Fallback => {}
        }
    }

    // 1. Fabricated iframe documents (uncached cold first call).
    if let Some(nid) = nid_opt
        && let Some((iw, ih, no_scroll)) = resolve_iframe_vp_cached(scope, global, this)
    {
        let rect_opt = crate::layout_host::with_layout_host_ref(scope, |h| {
            h.layout_rect(nid, Some((iw, ih, no_scroll)))
        })
        .flatten()
        .map(clean_rect4);
        gbcr_fast::maybe_snapshot_gbcr_transition(
            scope,
            global,
            this,
            Some(nid),
            Some((iw, ih, no_scroll)),
            true,
        );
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
        gbcr_fast::maybe_snapshot_gbcr_transition(scope, global, this, nid_opt, None, false);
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
        if let Some((x, y, w, h)) = crate::layout_host::with_layout_host_ref(scope, |h| {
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
            gbcr_fast::maybe_snapshot_gbcr_transition(scope, global, this, Some(nid), None, false);
            if w == 0.0
                && h == 0.0
                && gbcr_fast::classify_box_tag_fast(scope, nid, tag_id)
                    == gbcr_fast::BoxTagClass::Option
                && let Some((ox, oy, ow, oh)) = listbox_option_rect(scope, global, this)
            {
                rv_opt(&mut rv, new_dom_rect(scope, global, ox, oy, ow, oh));
                return;
            }
            rv_opt(&mut rv, new_dom_rect(scope, global, x, y, w, h));
            return;
        }
        if gbcr_fast::classify_box_tag_fast(scope, nid, tag_id) == gbcr_fast::BoxTagClass::Option
            && let Some((ox, oy, ow, oh)) = listbox_option_rect(scope, global, this)
        {
            rv_opt(&mut rv, new_dom_rect(scope, global, ox, oy, ow, oh));
            return;
        }
    }

    gbcr_fast::maybe_snapshot_gbcr_transition(scope, global, this, nid_opt, None, false);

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
        let status = fast::resolve_iframe_vp_status(scope, global, el, nid);
        let iframe_vp = status.vp();
        let fast_connected = status.is_fast_connected()
            || (iframe_vp.is_some()
                && get_prop(scope, el, "isConnected").is_some_and(|v| v.boolean_value(scope)));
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
    super::domcore_elem_fast_api::install_el_scroll_fast_accessors(
        scope,
        ep,
        cb_el_scroll_pos_get,
        cb_el_scroll_pos_set,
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
    super::domcore_elem_fast_api::install_el_scroll_fast_methods(
        scope,
        ep,
        cb_el_scroll_to,
        cb_el_scroll_by,
    );
    install_element_anim_and_mutators(scope, global, ep);
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use diting_dom::DomTree;
    use diting_runtime::vm::Vm;

    use crate::layout_host::{
        DomFallbackBoxGeom, DomFontCssRule, DomInnerTextStyle, DomIoStyleProps, DomSyncedFontFace,
        IframeVpLookup, LayoutStyleHost, RegisteredPropReply, WritePlacement,
    };

    struct MockBoxHost;
    impl LayoutStyleHost for MockBoxHost {
        fn scroll_pos(&self, _: i32, _: bool) -> (f64, f64) {
            (0.0, 0.0)
        }
        fn set_scroll_axis(&self, _: i32, _: bool, _: bool, _: f64) -> bool {
            false
        }
        fn has_layout_observers(&self) -> bool {
            false
        }
        fn invalidate_layout(&self, _: bool) {}
        fn invalidate_attr_layout(&self, _: i32, _: &str, _: Option<&str>, _: Option<&str>) {}
        fn csp_meta(&self, _: Option<&str>) -> bool {
            false
        }
        fn set_viewport(&self, _: f32, _: f32) {}
        fn set_media_env(&self, _: Vec<(String, String)>, _: bool) {}
        fn document_base_url(&self) -> String {
            "https://example.test/".to_string()
        }
        fn document_write(&self, _: Option<&str>) -> Vec<WritePlacement> {
            Vec::new()
        }
        fn computed_style_prop(&self, _: i32, prop: &str) -> String {
            if prop.starts_with("transition-duration") {
                "0s".to_string()
            } else {
                String::new()
            }
        }
        fn computed_style_entries(&self, _: i32, _: &str) -> Option<Vec<(String, String)>> {
            None
        }
        fn io_style_props(&self, _: i32) -> Option<DomIoStyleProps> {
            None
        }
        fn dom_custom_prop_for(&self, _: i32, _: &str, _: &str) -> String {
            String::new()
        }
        fn dom_custom_props_all_for(&self, _: i32, _: &str) -> Vec<(String, String)> {
            Vec::new()
        }
        fn registered_prop_query(&self, _: Option<&str>) -> RegisteredPropReply {
            RegisteredPropReply::Entries(Vec::new())
        }
        fn css_zoom(&self, _: i32) -> f64 {
            1.0
        }
        fn anim_candidate_selectors(&self) -> Option<(String, String)> {
            None
        }
        fn add_css_transition(&self, _: i32, _: &str, _: &str, _: &str, _: f64, _: f64, _: &str) {}
        fn layout_rect(&self, nid: i32, ivp: Option<(f32, f32, bool)>) -> Option<[f64; 4]> {
            if nid > 0 {
                if let Some((w, h, _)) = ivp {
                    Some([5.0, 6.0, f64::from(w) / 4.0, f64::from(h) / 4.0])
                } else {
                    Some([10.0, 20.0, 120.0, 40.0])
                }
            } else {
                None
            }
        }
        fn cached_iframe_viewport(&self, _nid: i32) -> Option<IframeVpLookup> {
            Some(IframeVpLookup::MainDoc)
        }
        fn fast_elem_box_size(&self, nid: i32, mode: u8) -> Option<f64> {
            if nid <= 0 {
                return None;
            }
            match mode {
                0 => Some(120.0),
                1 => Some(40.0),
                5 => Some(116.0),
                6 => Some(36.0),
                _ => None,
            }
        }
        fn local_geom(&self, _: i32, _: Option<(f32, f32, bool)>) -> Option<[f64; 10]> {
            None
        }
        fn iframe_host_geom(&self, _: i32, _: &str) -> Option<[f64; 15]> {
            None
        }
        fn client_offset_geom(&self, _nid: i32, _arg: &str) -> Option<[f64; 6]> {
            Some([2.0, 2.0, 116.0, 36.0, 20.0, 10.0])
        }
        fn offset_parent_nid(&self, _nid: i32, _: Option<(f32, f32, bool)>) -> Option<Option<i32>> {
            Some(None)
        }
        fn viewport_bars(&self, _: i32, _: &str) -> Option<[f64; 6]> {
            None
        }
        fn scroll_extent(&self, _: i32, _: &str) -> Option<[f64; 2]> {
            Some([240.0, 80.0])
        }
        fn implicit_root_viewport(&self) -> Option<(f64, f64)> {
            Some((1280.0, 720.0))
        }
        fn fallback_box_geom(&self, _: i32, _: bool) -> DomFallbackBoxGeom {
            DomFallbackBoxGeom::default()
        }
        fn is_viewport_fixed(&self, _: i32) -> bool {
            false
        }
        fn is_scroll_container(&self, _: i32, _: &str) -> bool {
            false
        }
        fn scrollbar_hit(&self, _: i32, _: f32, _: f32, _: &str) -> Option<(u8, f64)> {
            None
        }
        fn text_elem_rects(&self, _: bool, _: i32, _: u32, _: u32) -> Option<Vec<[f64; 4]>> {
            None
        }
        fn paint_order(&self) -> Vec<i32> {
            Vec::new()
        }
        fn event_offset(&self, _: i32, _: f32, _: f32) -> Option<[f64; 2]> {
            None
        }
        fn observer_geom_stamp(&self) -> String {
            "0".to_string()
        }
        fn inner_text(&self, _: i32) -> Option<String> {
            None
        }
        fn inner_text_style(&self, _: i32) -> Option<DomInnerTextStyle> {
            None
        }
        fn font_validate(&self, _: u64, _: &str) -> bool {
            false
        }
        fn font_sync(&self, _: u32, _: Vec<DomSyncedFontFace>) {}
        fn font_css_rules(&self, _: u32, _: &str) -> Vec<DomFontCssRule> {
            Vec::new()
        }
    }

    fn boot_box_vm() -> Vm {
        let mut vm = Vm::new();
        let dom = DomTree::new();
        let html = dom
            .new_plain_html_element(diting_dom::diting_html5ever::LocalName::from("html"), false);
        let head = dom
            .new_plain_html_element(diting_dom::diting_html5ever::LocalName::from("head"), false);
        let body = dom
            .new_plain_html_element(diting_dom::diting_html5ever::LocalName::from("body"), false);
        dom.append_child(dom.document(), html);
        dom.append_child(html, head);
        dom.append_child(html, body);
        crate::set_dom_tree(&mut vm, Some(dom));
        crate::set_dom_core(&mut vm, Rc::new(crate::DomCore::new()));
        crate::set_layout_host(&mut vm, Rc::new(MockBoxHost));
        vm.with_scope(|scope| {
            let g = scope.get_current_context().global(scope);
            crate::native::install(scope, g);
            crate::webidl::install_core_bootstrap(scope, g);
            crate::webidl::install_dom_core(scope, g);
            crate::webidl::install_html_core(scope, g);
            crate::webidl::install_streams_and_async(scope, g);
            crate::webidl::install_cssom_and_elements(scope, g);
            crate::webidl::install_fetch_and_forms_early(scope, g);
            crate::webidl::install_persona_and_timers(scope, g);
            crate::webidl::install_canvas_and_media_early(scope, g);
            crate::webidl::install_workers_iframes_storage(scope, g);
            crate::webidl::install_dom_html_apis(scope, g);
            crate::webidl::install_crypto_net_perf(scope, g);
            crate::webidl::apply_surface_stage(scope, g);
            crate::webidl::apply_interface_sweep_stage(scope, g);
            crate::webidl::install_cssom_svg_gaps(scope, g);
            crate::webidl::install_tail_and_security(scope, g);
            crate::webidl::apply_prototype_ladders_and_mixins(scope, g);
            crate::webidl::apply_final_chrome_shape(scope, g);
            crate::webidl::run_diting_init(scope, g, true);
        });
        vm
    }

    #[test]
    fn fast_dom_rect_and_elem_box_geom_gbcr_paths() {
        let mut vm = boot_box_vm();
        let res = vm
            .eval_string(
                r#"
                (() => {
                    const st = document.createElement('style');
                    st.textContent = '.btn { transition: opacity 0.2s; }';
                    document.head.appendChild(st);
                    const div = document.createElement('div');
                    document.body.appendChild(div);

                    // Fast zero-global geometry getters (modes 0..=8).
                    if (div.offsetWidth !== 120 || div.offsetHeight !== 40) throw new Error('offsetWH');
                    if (div.offsetTop !== 20 || div.offsetLeft !== 10) throw new Error('offsetTL');
                    if (div.offsetParent !== null) throw new Error('offsetParent');
                    if (div.clientWidth !== 116 || div.clientHeight !== 36) throw new Error('clientWH');
                    if (div.scrollWidth !== 240 || div.scrollHeight !== 80) throw new Error('scrollWH');

                    // Fast 5-field DOMRect allocator (1st populates cache, 2nd+ hits cache).
                    const r1 = div.getBoundingClientRect();
                    const r2 = div.getBoundingClientRect();
                    for (const r of [r1, r2]) {
                        if (!(r instanceof DOMRect) || !(r instanceof DOMRectReadOnly)) {
                            throw new Error('instanceof DOMRect');
                        }
                        if (Object.getPrototypeOf(r) !== DOMRect.prototype) {
                            throw new Error('proto');
                        }
                        if (r.x !== 10 || r.y !== 20 || r.width !== 120 || r.height !== 40) {
                            throw new Error('xywh');
                        }
                        if (r.top !== 20 || r.right !== 130 || r.bottom !== 60 || r.left !== 10) {
                            throw new Error('trbl');
                        }
                        const j = r.toJSON();
                        if (j.right !== 130 || j.bottom !== 60) throw new Error('toJSON');
                    }
                    r2.x = 99;
                    if (r2.x !== 99 || r2.left !== 99 || r2.right !== 219) {
                        throw new Error('mutable DOMRect');
                    }
                    return 'ok';
                })()
                "#,
            )
            .expect("eval succeeded");
        assert_eq!(res, "ok");
        vm.with_scope(|scope| {
            let g = scope.get_current_context().global(scope);
            assert!(
                crate::webidl::core::v8_util::priv_get_fn(scope, g, b"diting#g:rectAlloc")
                    .is_some(),
                "fast 5-field DOMRect allocator must be cached on global"
            );
        });
    }
}
