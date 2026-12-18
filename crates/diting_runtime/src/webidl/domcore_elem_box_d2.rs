//! Phase D2b: Native `Element` box/scroll geometry (`offset*`, `client*`, `scroll*`,
//! `getBoundingClientRect`, `getClientRects`, `checkVisibility`, `role`,
//! `scrollIntoView`, `scrollTo`, `scroll`, `scrollBy`).
//! Animation (`animate`/`getAnimations`) and `ParentNode`/`ChildNode` mutators
//! live in `domcore_elem_mut_d2.rs`.

use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::domcore_elem_mut_d2::{
    cb_anim_end_timer, cb_anim_noop, cb_anim_timing, cb_el_animate, cb_el_before_after_replace,
    cb_el_get_animations, cb_el_remove, install_element_anim_and_mutators,
};
pub(crate) use super::domcore_elem_mut_d2::{cb_el_append, cb_el_prepend, cb_el_replace_children};
use super::domcore_elem_query_d2::{cb_refl_null_get, cb_refl_null_set};
use super::domcore_elem_scroll_d2::{
    cb_el_scroll_by, cb_el_scroll_into_view, cb_el_scroll_pos_get, cb_el_scroll_pos_set,
    cb_el_scroll_to, cb_fire_scroll_timer, cb_smooth_scroll_tick,
};
use super::domcore_node_d2::nid_i32;
use super::finalize_window::{alloc_patch_slot, RawCb};
use super::font_presence_d1l::{
    clean_f32_coord, clean_rect4, display_none_rust, font_box_wh, has_element_child_fast,
    inline_px_rust, is_iframe_doc_fast, parse_f64_array_str, parse_rect4_str,
};
use super::svg_values_d1q::{svg_dacc, svg_dmth};

pub(crate) fn domcore_elem_box_external_refs() -> [RawCb; 22] {
    [
        cb_el_geom_get,
        cb_el_current_css_zoom_get,
        cb_el_scroll_pos_get,
        cb_el_scroll_pos_set,
        cb_fire_scroll_timer,
        cb_el_gbcr,
        cb_el_gcr,
        cb_el_check_visibility,
        cb_el_scroll_into_view,
        cb_el_scroll_to,
        cb_el_scroll_by,
        cb_el_animate,
        cb_anim_end_timer,
        cb_anim_timing,
        cb_anim_noop,
        cb_el_get_animations,
        cb_el_remove,
        cb_el_append,
        cb_el_prepend,
        cb_el_replace_children,
        cb_el_before_after_replace,
        cb_smooth_scroll_tick,
    ]
}

pub(super) fn query_node_css_zoom(
    scope: &mut v8::PinScope<'_, '_>,
    _global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> f64 {
    let Some(nid) = nid_i32(scope, el) else {
        return 1.0;
    };
    match crate::dom_host::with_dom_host(scope, |h| h.css_zoom(nid)) {
        Some(z) if z.is_finite() && z > 0.0 => clean_f32_coord(z),
        _ => 1.0,
    }
}

pub(super) fn query_current_css_zoom(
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

unsafe extern "C" fn cb_el_current_css_zoom_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if scope.is_execution_terminating() {
        return;
    }
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    let z = query_current_css_zoom(scope, global, this);
    rv.set(v8::Number::new(scope, z).into());
}

// ---------- Box & scroll geometry -------------------------------------------

pub(super) fn is_viewport_root(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
) -> bool {
    if let Some(nid) = nid_i32(scope, el) {
        if let Some(is_candidate) = crate::dom_host::with_dom_host(scope, |h| {
            let tag = h.raw_tag_name(nid);
            tag.eq_ignore_ascii_case("html") || tag.eq_ignore_ascii_case("body")
        }) {
            if !is_candidate {
                return false;
            }
        }
    }
    get_prop(scope, el, "tagName")
        .and_then(|v| v.to_string(scope))
        .is_some_and(|s| matches!(s.to_rust_string_lossy(scope).as_str(), "HTML" | "BODY"))
}

pub(super) fn is_node_viewport_fixed(
    scope: &mut v8::PinScope<'_, '_>,
    _global: Local<'_, v8::Object>,
    nid: i32,
) -> bool {
    crate::dom_host::with_dom_host(scope, |h| {
        h.dom_raw("is_viewport_fixed", &nid.to_string(), "") == "1"
    })
    .unwrap_or(false)
}

pub(super) fn root_scroll_xy(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> (f64, f64) {
    let rnid_i = get_prop(scope, global, "document")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|doc| get_prop(scope, doc, "documentElement"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|root| get_prop(scope, root, "_nid"))
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    crate::dom_host::with_dom_host(scope, |h| {
        let x = h.scroll_x(rnid_i, true);
        let y = h.scroll_y(rnid_i, true);
        (
            if x.is_nan() { 0.0 } else { x },
            if y.is_nan() { 0.0 } else { y },
        )
    })
    .unwrap_or((0.0, 0.0))
}

pub(super) fn query_client_offset_geom(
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
    if is_iframe_doc_fast(scope, global, el) {
        let ivp_s = call_global(scope, global, "_ditingIframeViewport", &[el.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|ivp| get_prop(scope, ivp, "arg"))
            .and_then(|v| v.to_string(scope))
            .map(|s| s.to_rust_string_lossy(scope))?;
        if ivp_s.is_empty() {
            return None;
        }
        op_arg.push('@');
        op_arg.push_str(&ivp_s);
    }
    crate::dom_host::with_dom_host(scope, |h| h.client_offset_geom(nid, &op_arg)).flatten()
}

pub(super) fn root_scroller<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'s, v8::Object>,
) -> Local<'s, v8::Object> {
    let is_body = get_prop(scope, el, "tagName")
        .and_then(|v| v.to_string(scope))
        .is_some_and(|s| s.to_rust_string_lossy(scope) == "BODY");
    if is_body {
        let doc = get_prop(scope, el, "ownerDocument")
            .filter(|v| v.is_object() && !v.is_null())
            .or_else(|| get_prop(scope, global, "document"))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
        if let Some(root) = doc
            .and_then(|d| get_prop(scope, d, "documentElement"))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if !root.strict_equals(el.into()) {
                return root;
            }
        }
    }
    el
}

fn iframe_vp_arg<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> Local<'s, v8::Value> {
    if is_iframe_doc_fast(scope, global, el) {
        if let Some(arg) = call_global(scope, global, "_ditingIframeViewport", &[el.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|ivp| get_prop(scope, ivp, "arg"))
        {
            return arg;
        }
    }
    v8_str(scope, "").into()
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
    let a2_str = if is_iframe_doc_fast(scope, global, el) {
        iframe_vp_arg(scope, global, el).to_rust_string_lossy(scope)
    } else {
        String::new()
    };
    crate::dom_host::with_dom_host(scope, |h| h.viewport_bars(ni, &a2_str)).flatten()
}

/// Classic scrollbar thickness (px) the viewport shows along an axis, for
/// the `html` root only (the engine's other root-like element keeps its
/// window-sized client box).
pub(super) fn viewport_bar(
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

pub(super) fn el_scroll_extent(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    axis_w: bool,
) -> Option<f64> {
    let ni = nid_i32(scope, el)?;
    let a2_str = if is_iframe_doc_fast(scope, global, el) {
        iframe_vp_arg(scope, global, el).to_rust_string_lossy(scope)
    } else {
        String::new()
    };
    let pair = crate::dom_host::with_dom_host(scope, |h| h.scroll_extent(ni, &a2_str)).flatten()?;
    let chosen = if axis_w { pair[0] } else { pair[1] };
    let z = query_current_css_zoom(scope, global, el);
    let unzoomed = if (z - 1.0).abs() > 1e-6 {
        chosen / z
    } else {
        chosen
    };
    Some(unzoomed.round().max(0.0))
}

pub(super) fn win_dim(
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

enum MockBoxWidth {
    Explicit(f64),
    Shrink,
    Block,
    Unknown,
}

#[derive(Clone, Copy, PartialEq)]
enum MockFloatAlign {
    None,
    Left(f64),
    Right(f64),
}

struct MockBoxInfo {
    width: MockBoxWidth,
    float_align: MockFloatAlign,
}

fn query_mock_offset_top(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
) -> Option<f64> {
    let nid = nid_i32(scope, el)?;
    let raw = crate::dom_host::with_dom_host(scope, |h| {
        h.dom_raw("mock_offset_top", &nid.to_string(), "")
    })?;
    raw.trim()
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite())
        .map(|v| v.round())
}

fn query_mock_box_info(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> MockBoxInfo {
    let unknown = MockBoxInfo {
        width: MockBoxWidth::Unknown,
        float_align: MockFloatAlign::None,
    };
    let Some(nid) = nid_i32(scope, el) else {
        return unknown;
    };
    let Some(raw) = crate::dom_host::with_dom_host(scope, |h| {
        h.dom_raw("mock_box_width", &nid.to_string(), "")
    }) else {
        return unknown;
    };
    let raw_s = raw.as_str();
    let (base, float_align) = if let Some((b, rest)) = raw_s.rsplit_once(":fl") {
        let off = rest
            .strip_prefix('+')
            .and_then(|n| n.parse::<f64>().ok())
            .filter(|v| v.is_finite() && *v >= 0.0)
            .unwrap_or(0.0);
        (b, MockFloatAlign::Left(off))
    } else if let Some((b, rest)) = raw_s.rsplit_once(":fr") {
        let off = rest
            .strip_prefix('+')
            .and_then(|n| n.parse::<f64>().ok())
            .filter(|v| v.is_finite() && *v >= 0.0)
            .unwrap_or(0.0);
        (b, MockFloatAlign::Right(off))
    } else {
        (raw_s, MockFloatAlign::None)
    };
    let width = match base {
        "shrink" => MockBoxWidth::Shrink,
        "block" => MockBoxWidth::Block,
        "null" => MockBoxWidth::Unknown,
        num => match num.parse::<f64>() {
            Ok(px) if px >= 0.0 && px.is_finite() => MockBoxWidth::Explicit(px),
            _ => MockBoxWidth::Unknown,
        },
    };
    MockBoxInfo { width, float_align }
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
    crate::dom_host::with_dom_host(scope, |h| h.layout_rect(nid))
        .flatten()
        .map(clean_rect4)
}

fn query_local_rect_fast(
    scope: &mut v8::PinScope<'_, '_>,
    nid: i32,
) -> Option<(f64, f64, f64, f64)> {
    let raw =
        crate::dom_host::with_dom_host(scope, |h| h.dom_raw("local_geom", &nid.to_string(), ""))?;
    let a = parse_f64_array_str::<4>(&raw, false)?;
    Some((a[0], a[1], a[2], a[3]))
}

pub(super) fn el_extent(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    axis_w: bool,
    fallback: f64,
) -> f64 {
    let axis_k = if axis_w { "w" } else { "h" };
    if is_viewport_root(scope, el) {
        if is_iframe_doc_fast(scope, global, el) {
            if let Some(ivp) = call_global(scope, global, "_ditingIframeViewport", &[el.into()])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                return get_prop(scope, ivp, axis_k)
                    .and_then(|v| v.number_value(scope))
                    .unwrap_or(fallback);
            }
        }
        return win_dim(scope, global, axis_w);
    }
    if display_none_rust(scope, global, el) {
        return 0.0;
    }
    if let Some((fw, fh)) = font_box_wh(scope, global, el) {
        return if axis_w { fw } else { fh };
    }
    if is_iframe_doc_fast(scope, global, el) {
        for helper in ["_ditingLocalBox", "_ditingLayoutBox"] {
            if let Some(lb) = call_global(scope, global, helper, &[el.into()])
                .filter(|v| v.boolean_value(scope))
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if let Some(n) = get_prop(scope, lb, axis_k).and_then(|v| v.number_value(scope)) {
                    let z = query_current_css_zoom(scope, global, el);
                    let unzoomed = if (z - 1.0).abs() > 1e-6 { n / z } else { n };
                    return unzoomed.round();
                }
            }
        }
    } else if let Some(nid) = nid_i32(scope, el) {
        if let Some((_, _, w, h)) =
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

pub(super) fn is_native_scroll_container(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> bool {
    let Some(ni) = nid_i32(scope, el) else {
        return false;
    };
    let a2_s = iframe_vp_arg(scope, global, el).to_rust_string_lossy(scope);
    crate::dom_host::with_dom_host(scope, |h| {
        h.dom_raw("is_scroll_container", &ni.to_string(), &a2_s) == "1"
    })
    .unwrap_or(false)
}

// mode: 0=offsetWidth, 1=offsetHeight, 2=offsetTop, 3=offsetLeft, 4=offsetParent,
// 5=clientWidth, 6=clientHeight, 7=scrollWidth, 8=scrollHeight
unsafe extern "C" fn cb_el_geom_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if scope.is_execution_terminating() {
        return;
    }
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    match args.data().int32_value(scope).unwrap_or(0) {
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
            rv.set(v8::Number::new(scope, n).into());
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
            rv.set(v8::Number::new(scope, n).into());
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
                        crate::dom_host::with_dom_host(scope, |h| {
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
            rv.set(v8::Number::new(scope, n).into());
        }
        7 => {
            let n = el_scroll_extent(scope, global, this, true)
                .unwrap_or_else(|| el_extent(scope, global, this, true, 100.0));
            rv.set(v8::Number::new(scope, n).into());
        }
        _ => {
            let n = el_scroll_extent(scope, global, this, false)
                .unwrap_or_else(|| el_extent(scope, global, this, false, 20.0));
            rv.set(v8::Number::new(scope, n).into());
        }
    }
}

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

unsafe extern "C" fn cb_el_gbcr(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if scope.is_execution_terminating() {
        return;
    }
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    set_prop(scope, global, "__diting_click_target", this.into());

    // 1. Fabricated iframe documents measure in the iframe's own viewport.
    let nid_opt = nid_i32(scope, this);
    let is_iframe = nid_opt.is_some() && is_iframe_doc_fast(scope, global, this);
    if is_iframe {
        if let Some(nid) = nid_opt {
            if let Some(ivp) = call_global(scope, global, "_ditingIframeViewport", &[this.into()])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if is_viewport_root(scope, this) {
                    let iw = get_prop(scope, ivp, "w")
                        .and_then(|v| v.number_value(scope))
                        .unwrap_or(0.0);
                    let ih = get_prop(scope, ivp, "h")
                        .and_then(|v| v.number_value(scope))
                        .unwrap_or(0.0);
                    if let Some(r) = new_dom_rect(scope, global, 0.0, 0.0, iw, ih) {
                        rv.set(r.into());
                    }
                    return;
                }
                let ivp_arg_s = get_prop(scope, ivp, "arg")
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                let rect_opt = crate::dom_host::with_dom_host(scope, |h| {
                    h.dom_raw("iframe_layout_rect", &nid.to_string(), &ivp_arg_s)
                })
                .and_then(|s| parse_rect4_str(&s));
                if let Some((x, y, w, h)) = rect_opt {
                    if let Some(r) = new_dom_rect(scope, global, x, y, w, h) {
                        rv.set(r.into());
                    }
                    return;
                }
            }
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
        if let Some(r) = new_dom_rect(scope, global, ox, oy, ww, wh) {
            rv.set(r.into());
        }
        return;
    }

    // 2. Real layout rect (document-space -> viewport-relative by subtracting root scroll,
    // except for viewport-fixed subtrees which remain anchored to the viewport).
    if let Some(nid) = nid_opt {
        if let Some((x, y, w, h)) = crate::dom_host::with_dom_host(scope, |h| {
            let (mut x, mut y, w, bh) = clean_rect4(h.layout_rect(nid)?);
            let (sx, sy) = (h.scroll_x(0, true), h.scroll_y(0, true));
            let (sx, sy) = (
                if sx.is_nan() { 0.0 } else { sx },
                if sy.is_nan() { 0.0 } else { sy },
            );
            if (sx != 0.0 || sy != 0.0)
                && h.dom_raw("is_viewport_fixed", &nid.to_string(), "") != "1"
            {
                x -= sx;
                y -= sy;
            }
            Some((x, y, w, bh))
        })
        .flatten()
        {
            if let Some(r) = new_dom_rect(scope, global, x, y, w, h) {
                rv.set(r.into());
            }
            return;
        }
    }

    // 3. Synthetic deterministic cell fallback when layout data is unavailable.
    // CSSOM View §5: disconnected or display:none elements yield an all-zero DOMRect.
    // Reuse the single `layout_rect`, `display_none`, `font_box_wh`, and
    // `mock_box_width` probes instead of re-entering `el_extent` twice.
    let connected = get_prop(scope, this, "isConnected").is_some_and(|v| v.boolean_value(scope));
    if !connected || display_none_rust(scope, global, this) {
        if let Some(r) = new_dom_rect(scope, global, 0.0, 0.0, 0.0, 0.0) {
            rv.set(r.into());
        }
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
    if let Some(r) = new_dom_rect(scope, global, x, (10 + row * 30) as f64, w, h) {
        rv.set(r.into());
    }
}

unsafe extern "C" fn cb_el_gcr(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let out = v8::Array::new(scope, 1);
    if let Some(r) = call_method(scope, args.this(), "getBoundingClientRect", &[]) {
        out.set_index(scope, 0, r);
    }
    rv.set(out.into());
}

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
            let is_fixed_cb = super::domcore_elem_scroll_d2::promises::establishes_fixed_cb_full(
                scope, global, anc, cs_opt,
            );
            if el_is_fixed {
                if is_fixed_cb {
                    return Some(anc);
                }
            } else {
                if doc_body.is_some_and(|b| b.strict_equals(anc.into())) {
                    return Some(anc);
                }
                let anc_pos = cs_opt
                    .map(|cs| cs_prop(scope, cs, "position"))
                    .unwrap_or_else(|| "static".to_string());
                if (!anc_pos.is_empty() && anc_pos != "static") || is_fixed_cb {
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
    {
        if let Some(host) =
            get_prop(scope, pn, "host").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            return Some(Some(host));
        }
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

unsafe extern "C" fn cb_el_check_visibility(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if scope.is_execution_terminating() {
        return;
    }
    let this = args.this();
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
            if cv_on && cv == "auto" {
                if let Some(r) = call_method(scope, node, "getBoundingClientRect", &[])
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
        }
        if let Ok(op) = cs_prop(scope, cs, "opacity").parse::<f64>() {
            if op.is_finite() {
                opacity *= op;
            }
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
}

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
        let rs = v8_str(scope, "role");
        let rslot = alloc_patch_slot(scope, global, rs.into());
        svg_dacc(
            scope,
            ep,
            "role",
            cb_refl_null_get,
            Some(cb_refl_null_set),
            Some(rslot),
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
