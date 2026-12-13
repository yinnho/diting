//! Phase D2b: Native `Element` box/scroll geometry (`offset*`, `client*`, `scroll*`,
//! `getBoundingClientRect`, `getClientRects`, `checkVisibility`, `role`,
//! `scrollIntoView`, `scrollTo`, `scroll`, `scrollBy`).
//! Animation (`animate`/`getAnimations`) and `ParentNode`/`ChildNode` mutators
//! live in `domcore_elem_mut_d2.rs`.

use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::crypto_keys_d1p::set_bool;
use super::domcore_elem_mut_d2::{
    cb_anim_end_timer, cb_anim_noop, cb_anim_timing, cb_el_animate, cb_el_before_after_replace,
    cb_el_get_animations, cb_el_remove, install_element_anim_and_mutators,
};
pub(crate) use super::domcore_elem_mut_d2::{cb_el_append, cb_el_prepend, cb_el_replace_children};
use super::domcore_elem_query_d2::{cb_refl_null_get, cb_refl_null_set};
use super::domcore_node_d2::{nid_i32, nid_val, ops_obj};
use super::finalize_window::{alloc_patch_slot, RawCb};
use super::font_presence_d1l::{
    display_none_rust, font_box_wh, has_element_child_fast, inline_px_rust, is_iframe_doc_fast,
    parse_rect4_str,
};
use super::htmlelem_core_d2::def_own_hidden;
use super::svg_values_d1q::{set_num, svg_dacc, svg_dmth};

pub(crate) fn domcore_elem_box_external_refs() -> [RawCb; 20] {
    [
        cb_el_geom_get,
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
    ]
}

// ---------- Box & scroll geometry -------------------------------------------

pub(super) fn is_viewport_root(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
) -> bool {
    get_prop(scope, el, "tagName")
        .and_then(|v| v.to_string(scope))
        .is_some_and(|s| matches!(s.to_rust_string_lossy(scope).as_str(), "HTML" | "BODY"))
}

pub(super) fn is_node_viewport_fixed(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    nid: i32,
) -> bool {
    v8::tc_scope!(let tc, scope);
    let cmd = v8_str(tc, "is_viewport_fixed");
    let a1 = v8_str(tc, &nid.to_string());
    let emp = v8_str(tc, "");
    call_global(tc, global, "_domRaw", &[cmd.into(), a1.into(), emp.into()])
        .and_then(|v| v.to_string(tc))
        .is_some_and(|s| s.to_rust_string_lossy(tc) == "1")
}

fn root_scroll_xy(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) -> (f64, f64) {
    let rnid = get_prop(scope, global, "document")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|doc| get_prop(scope, doc, "documentElement"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|root| get_prop(scope, root, "_nid"))
        .filter(|v| !v.is_null_or_undefined())
        .unwrap_or_else(|| v8::Integer::new(scope, 0).into());
    if let Some(ops) = ops_obj(scope, global) {
        let bt = v8::Boolean::new(scope, true);
        let sx = call_method(scope, ops, "op_get_scroll_x", &[rnid, bt.into()])
            .and_then(|v| v.number_value(scope))
            .filter(|n| !n.is_nan())
            .unwrap_or(0.0);
        let sy = call_method(scope, ops, "op_get_scroll_y", &[rnid, bt.into()])
            .and_then(|v| v.number_value(scope))
            .filter(|n| !n.is_nan())
            .unwrap_or(0.0);
        (sx, sy)
    } else {
        (0.0, 0.0)
    }
}

pub(super) fn query_client_offset_geom(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    need_offset_parent: bool,
) -> Option<[f64; 6]> {
    let nid = nid_i32(scope, el)?;
    let mut op_arg = if need_offset_parent {
        call_global(scope, global, "_ditingOffsetParent", &[el.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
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
    v8::tc_scope!(let tc, scope);
    let cmd = v8_str(tc, "client_offset_geom");
    let a1 = v8_str(tc, &nid.to_string());
    let a2 = v8_str(tc, &op_arg);
    let raw = call_global(tc, global, "_domRaw", &[cmd.into(), a1.into(), a2.into()])?;
    let arr_v = if let Ok(s) = Local::<v8::String>::try_from(raw) {
        v8::json::parse(tc, s)?
    } else {
        raw
    };
    let arr = Local::<v8::Array>::try_from(arr_v).ok()?;
    if arr.length() != 6 {
        return None;
    }
    let mut out = [0.0f64; 6];
    for (i, dst) in out.iter_mut().enumerate() {
        let v = arr.get_index(tc, i as u32)?.number_value(tc)?;
        if !v.is_finite() {
            return None;
        }
        *dst = v;
    }
    Some(out)
}

fn root_scroller<'s>(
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
    let a2 = iframe_vp_arg(scope, global, el);
    v8::tc_scope!(let tc, scope);
    let cmd = v8_str(tc, "viewport_bars");
    let a1 = v8_str(tc, &ni.to_string());
    let raw = call_global(tc, global, "_domRaw", &[cmd.into(), a1.into(), a2]);
    if tc.has_terminated() || !tc.can_continue() {
        tc.rethrow();
        return None;
    }
    let raw = raw.filter(|v| v.is_string())?;
    let rs = raw.to_string(tc)?;
    let arr = Local::<v8::Array>::try_from(v8::json::parse(tc, rs)?).ok()?;
    let mut out = [0.0; 6];
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = arr
            .get_index(tc, i as u32)?
            .number_value(tc)
            .filter(|v| v.is_finite())?;
    }
    Some(out)
}

/// Classic scrollbar thickness (px) the viewport shows along an axis, for
/// the `html` root only (the engine's other root-like element keeps its
/// window-sized client box).
fn viewport_bar(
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

fn el_scroll_extent(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    axis_w: bool,
) -> Option<f64> {
    let ni = nid_i32(scope, el)?;
    let a2 = iframe_vp_arg(scope, global, el);
    v8::tc_scope!(let tc, scope);
    let cmd = v8_str(tc, "scroll_extent");
    let a1 = v8_str(tc, &ni.to_string());
    let raw = call_global(tc, global, "_domRaw", &[cmd.into(), a1.into(), a2]);
    if tc.has_terminated() || !tc.can_continue() {
        tc.rethrow();
        return None;
    }
    let raw = raw?;
    let arr_v = if raw.is_string() {
        let rs = raw.to_string(tc)?;
        v8::json::parse(tc, rs)?
    } else {
        raw
    };
    let arr = Local::<v8::Array>::try_from(arr_v).ok()?;
    if arr.length() != 2 {
        return None;
    }
    let v0 = arr.get_index(tc, 0)?.number_value(tc)?;
    if !v0.is_finite() {
        return None;
    }
    let chosen = if axis_w {
        v0
    } else {
        arr.get_index(tc, 1)?.number_value(tc)?
    };
    Some(chosen.round().max(0.0))
}

fn win_dim(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>, axis_w: bool) -> f64 {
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
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> Option<f64> {
    let nid = nid_i32(scope, el)?;
    v8::tc_scope!(let tc, scope);
    let cmd = v8_str(tc, "mock_offset_top");
    let a1 = v8_str(tc, &nid.to_string());
    let emp = v8_str(tc, "");
    let raw = call_global(tc, global, "_domRaw", &[cmd.into(), a1.into(), emp.into()])
        .and_then(|v| v.to_string(tc))
        .map(|s| s.to_rust_string_lossy(tc));
    if tc.has_terminated() || !tc.can_continue() {
        tc.rethrow();
        return None;
    }
    raw.as_deref()?
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite())
        .map(|v| v.round())
}

fn query_mock_box_info(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> MockBoxInfo {
    let unknown = MockBoxInfo {
        width: MockBoxWidth::Unknown,
        float_align: MockFloatAlign::None,
    };
    let Some(nid) = nid_i32(scope, el) else {
        return unknown;
    };
    v8::tc_scope!(let tc, scope);
    let cmd = v8_str(tc, "mock_box_width");
    let a1 = v8_str(tc, &nid.to_string());
    let emp = v8_str(tc, "");
    let raw = call_global(tc, global, "_domRaw", &[cmd.into(), a1.into(), emp.into()])
        .and_then(|v| v.to_string(tc))
        .map(|s| s.to_rust_string_lossy(tc));
    if tc.has_terminated() || !tc.can_continue() {
        tc.rethrow();
        return unknown;
    }
    let Some(raw_s) = raw.as_deref() else {
        return unknown;
    };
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
    global: Local<'_, v8::Object>,
    nid: i32,
) -> Option<(f64, f64, f64, f64)> {
    v8::tc_scope!(let tc, scope);
    let cmd = v8_str(tc, "layout_rect");
    let a1 = v8_str(tc, &nid.to_string());
    let emp = v8_str(tc, "");
    let raw = call_global(tc, global, "_domRaw", &[cmd.into(), a1.into(), emp.into()]);
    if tc.has_terminated() || !tc.can_continue() {
        tc.rethrow();
        return None;
    }
    let raw = raw?;
    if let Ok(s) = Local::<v8::String>::try_from(raw) {
        return parse_rect4_str(&s.to_rust_string_lossy(tc));
    }
    let arr = Local::<v8::Array>::try_from(raw).ok()?;
    if arr.length() != 4 {
        return None;
    }
    let x = arr.get_index(tc, 0)?.number_value(tc)?;
    if !x.is_finite() {
        return None;
    }
    let y = arr.get_index(tc, 1)?.number_value(tc)?;
    let w = arr.get_index(tc, 2)?.number_value(tc)?;
    let h = arr.get_index(tc, 3)?.number_value(tc)?;
    Some((x, y, w, h))
}

fn query_local_rect_fast(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    nid: i32,
) -> Option<(f64, f64, f64, f64)> {
    v8::tc_scope!(let tc, scope);
    let cmd = v8_str(tc, "local_geom");
    let a1 = v8_str(tc, &nid.to_string());
    let emp = v8_str(tc, "");
    let raw = call_global(tc, global, "_domRaw", &[cmd.into(), a1.into(), emp.into()]);
    if tc.has_terminated() || !tc.can_continue() {
        tc.rethrow();
        return None;
    }
    let raw = raw?;
    let val = if let Ok(s) = Local::<v8::String>::try_from(raw) {
        v8::json::parse(tc, s)?
    } else {
        raw
    };
    let arr = Local::<v8::Array>::try_from(val).ok()?;
    if arr.length() < 4 {
        return None;
    }
    let x = arr.get_index(tc, 0)?.number_value(tc)?;
    if !x.is_finite() {
        return None;
    }
    let y = arr.get_index(tc, 1)?.number_value(tc)?;
    let w = arr.get_index(tc, 2)?.number_value(tc)?;
    let h = arr.get_index(tc, 3)?.number_value(tc)?;
    Some((x, y, w, h))
}

fn el_extent(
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
                    return n.round();
                }
            }
        }
    } else if let Some(nid) = nid_i32(scope, el) {
        if let Some((_, _, w, h)) = query_local_rect_fast(scope, global, nid)
            .or_else(|| query_layout_rect_fast(scope, global, nid))
        {
            return (if axis_w { w } else { h }).round();
        }
    }
    let eff_fallback = if axis_w
        && fallback == 100.0
        && is_mock_block_container_tag_checked(scope, global, el, false)
    {
        match query_mock_box_info(scope, global, el).width {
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

fn is_native_scroll_container(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> bool {
    let Some(ni) = nid_i32(scope, el) else {
        return false;
    };
    let a2 = iframe_vp_arg(scope, global, el);
    v8::tc_scope!(let tc, scope);
    let cmd = v8_str(tc, "is_scroll_container");
    let a1 = v8_str(tc, &ni.to_string());
    call_global(tc, global, "_domRaw", &[cmd.into(), a1.into(), a2])
        .and_then(|v| v.to_string(tc))
        .is_some_and(|s| s.to_rust_string_lossy(tc) == "1")
}

fn scroll_max<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'s, v8::Object>,
    is_root: bool,
    axis_w: bool,
) -> Option<f64> {
    if is_root {
        let sc = root_scroller(scope, global, el);
        let ext = el_scroll_extent(scope, global, sc, axis_w)?;
        let base = if is_iframe_doc_fast(scope, global, sc) {
            el_extent(scope, global, sc, axis_w, 0.0)
        } else {
            win_dim(scope, global, axis_w)
        };
        let cli = (base - viewport_bar(scope, global, sc, axis_w)).max(0.0);
        return Some((ext - cli).max(0.0));
    }
    if !is_native_scroll_container(scope, global, el) {
        return None;
    }
    let ext = el_scroll_extent(scope, global, el, axis_w)?;
    let cli = query_client_offset_geom(scope, global, el, false)
        .map(|g| if axis_w { g[2] } else { g[3] })
        .unwrap_or_else(|| el_extent(scope, global, el, axis_w, 0.0));
    Some((ext - cli).max(0.0))
}

fn fire_scroll(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) {
    super::intersection_api::schedule_intersection_recheck(scope, global);
    if let Some(cb) = v8::Function::builder_raw(cb_fire_scroll_timer)
        .data(el.into())
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope)
    {
        let z = v8::Integer::new(scope, 0);
        let _ = call_global(scope, global, "setTimeout", &[cb.into(), z.into()]);
    }
}

unsafe extern "C" fn cb_fire_scroll_timer(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(el) = Local::<v8::Object>::try_from(args.data()) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let Some(ev_ctor) =
        get_prop(scope, global, "Event").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    {
        v8::tc_scope!(let tc, scope);
        let i1 = v8::Object::new(tc);
        set_bool(tc, i1, "bubbles", false);
        let s1 = v8_str(tc, "scroll");
        if let Some(ev) = ev_ctor.new_instance(tc, &[s1.into(), i1.into()]) {
            let _ = call_method(tc, el, "dispatchEvent", &[ev.into()]);
        }
    }
    {
        v8::tc_scope!(let tc, scope);
        let i2 = v8::Object::new(tc);
        set_bool(tc, i2, "bubbles", true);
        let s2 = v8_str(tc, "scrollend");
        if let Some(ev) = ev_ctor.new_instance(tc, &[s2.into(), i2.into()]) {
            let _ = call_method(tc, el, "dispatchEvent", &[ev.into()]);
        }
    }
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
                    query_mock_offset_top(scope, global, this).unwrap_or(0.0)
                } else if !is_top
                    && !display_none_rust(scope, global, this)
                    && is_mock_block_container_tag_checked(scope, global, this, false)
                {
                    match query_mock_box_info(scope, global, this).float_align {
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
            let v = call_global(scope, global, "_ditingOffsetParent", &[this.into()])
                .unwrap_or_else(|| v8::null(scope).into());
            rv.set(v);
        }
        5 | 6 => {
            let axis_w = args.data().int32_value(scope).unwrap_or(5) == 5;
            let n = if !is_viewport_root(scope, this) {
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

// mode: 0 = scrollTop (y), 1 = scrollLeft (x)
unsafe extern "C" fn cb_el_scroll_pos_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let t = root_scroller(scope, global, args.this());
    let nid = nid_val(scope, t);
    if nid.is_null_or_undefined() {
        rv.set(v8::Integer::new(scope, 0).into());
        return;
    }
    let op = if args.data().int32_value(scope).unwrap_or(0) == 0 {
        "op_get_scroll_y"
    } else {
        "op_get_scroll_x"
    };
    let is_main_vp = is_viewport_root(scope, t) && !is_iframe_doc_fast(scope, global, t);
    let ir = v8::Boolean::new(scope, is_main_vp);
    if let Some(ops) = ops_obj(scope, global) {
        if let Some(v) = call_method(scope, ops, op, &[nid, ir.into()]) {
            rv.set(v);
            return;
        }
    }
    rv.set(v8::Integer::new(scope, 0).into());
}

unsafe extern "C" fn cb_el_scroll_pos_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let is_x = args.data().int32_value(scope).unwrap_or(0) != 0;
    let Some(v) = args.get(0).number_value(scope) else {
        return;
    };
    let mut nv = if v.is_finite() && v > 0.0 { v } else { 0.0 };
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    let target = root_scroller(scope, global, this);
    if !target.strict_equals(this.into()) {
        let nv_js = v8::Number::new(scope, nv);
        set_prop(
            scope,
            target,
            if is_x { "scrollLeft" } else { "scrollTop" },
            nv_js.into(),
        );
        return;
    }
    let is_vp = is_viewport_root(scope, this);
    if let Some(mx) = scroll_max(scope, global, this, is_vp, is_x) {
        nv = nv.min(mx);
    }
    let nid = nid_val(scope, this);
    if nid.is_null_or_undefined() {
        return;
    }
    let op = if is_x {
        "op_set_scroll_x"
    } else {
        "op_set_scroll_y"
    };
    let is_main_vp = is_vp && !is_iframe_doc_fast(scope, global, this);
    let ir = v8::Boolean::new(scope, is_main_vp);
    let nv_js = v8::Number::new(scope, nv);
    let changed = ops_obj(scope, global)
        .and_then(|ops| call_method(scope, ops, op, &[nid, ir.into(), nv_js.into()]))
        .is_some_and(|r| r.boolean_value(scope));
    let suppress = get_prop(scope, this, "_scrollSuppress").is_some_and(|x| x.boolean_value(scope));
    if changed && !suppress {
        fire_scroll(scope, global, this);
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
                let ivp_arg =
                    get_prop(scope, ivp, "arg").unwrap_or_else(|| v8_str(scope, "").into());
                let rect_opt = {
                    v8::tc_scope!(let tc, scope);
                    let cmd = v8_str(tc, "iframe_layout_rect");
                    let a1 = v8_str(tc, &nid.to_string());
                    call_global(tc, global, "_domRaw", &[cmd.into(), a1.into(), ivp_arg])
                        .and_then(|raw| Local::<v8::String>::try_from(raw).ok())
                        .and_then(|s| parse_rect4_str(&s.to_rust_string_lossy(tc)))
                };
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
    let reserved = is_viewport_root(scope, this)
        && viewport_reserve(scope, global, this).is_some_and(|r| r[2..].iter().any(|v| *v > 0.0));
    if is_viewport_root(scope, this) && !reserved {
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
        if let Some((mut x, mut y, w, h)) = query_layout_rect_fast(scope, global, nid) {
            if !is_node_viewport_fixed(scope, global, nid) {
                let (sx, sy) = root_scroll_xy(scope, global);
                x -= sx;
                y -= sy;
            }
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
                query_mock_box_info(scope, global, this)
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
                query_mock_box_info(scope, global, this)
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
    let mut opacity = 1.0f64;
    let mut cur = Some(this);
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
        let gpv = |scope: &mut v8::PinScope<'_, '_>, prop: &str| -> String {
            let pk = v8_str(scope, prop);
            call_method(scope, cs, "getPropertyValue", &[pk.into()])
                .and_then(|v| v.to_string(scope))
                .map(|s| s.to_rust_string_lossy(scope))
                .unwrap_or_default()
        };
        if gpv(scope, "display") == "none" {
            rv.set_bool(false);
            return;
        }
        if vis_on && gpv(scope, "visibility") != "visible" {
            rv.set_bool(false);
            return;
        }
        if cv_on && gpv(scope, "content-visibility") == "hidden" {
            rv.set_bool(false);
            return;
        }
        if let Ok(op) = gpv(scope, "opacity").trim().parse::<f64>() {
            if op.is_finite() {
                opacity *= op;
            }
        }
        cur = get_prop(scope, node, "parentElement")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .filter(|next| !next.strict_equals(node.into()));
    }
    rv.set_bool(!(op_on && opacity == 0.0));
}

fn align_delta(e_start: f64, e_size: f64, c_start: f64, c_size: f64, align: &str) -> f64 {
    let e_end = e_start + e_size;
    let c_end = c_start + c_size;
    match align {
        "center" => e_start + e_size / 2.0 - (c_start + c_size / 2.0),
        "end" => e_end - c_end,
        "nearest" => {
            if e_start < c_start {
                e_start - c_start
            } else if e_end > c_end {
                e_end - c_end
            } else {
                0.0
            }
        }
        _ => e_start - c_start,
    }
}

fn rect_quad(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
) -> Option<(f64, f64, f64, f64)> {
    let r = call_method(scope, el, "getBoundingClientRect", &[])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let top = get_prop(scope, r, "top")?.number_value(scope)?;
    let left = get_prop(scope, r, "left")?.number_value(scope)?;
    let w = get_prop(scope, r, "width")?.number_value(scope)?;
    let h = get_prop(scope, r, "height")?.number_value(scope)?;
    Some((top, left, w, h))
}

unsafe extern "C" fn cb_el_scroll_into_view(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if scope.is_execution_terminating() {
        return;
    }
    let this = args.this();
    let arg = args.get(0);
    let global = scope.get_current_context().global(scope);
    set_prop(scope, global, "__diting_click_target", this.into());
    let opts = Local::<v8::Object>::try_from(arg).ok();
    let block = opts
        .and_then(|o| get_prop(scope, o, "block"))
        .filter(|v| v.boolean_value(scope))
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_else(|| {
            if arg.is_false() {
                "end".to_string()
            } else {
                "start".to_string()
            }
        });
    let inline = opts
        .and_then(|o| get_prop(scope, o, "inline"))
        .filter(|v| v.boolean_value(scope))
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_else(|| "nearest".to_string());
    let Some(root) = get_prop(scope, global, "document")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|d| get_prop(scope, d, "documentElement"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };

    let mut cur =
        get_prop(scope, this, "parentElement").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let mut steps = 0usize;
    while let Some(node) = cur {
        if node.strict_equals(root.into())
            || steps >= 16_384
            || ((steps & 0x3ff) == 0 && scope.is_execution_terminating())
        {
            break;
        }
        steps += 1;
        if is_native_scroll_container(scope, global, node) {
            if let Some((ct, cl, cw, ch)) = rect_quad(scope, node) {
                if cw > 0.0 || ch > 0.0 {
                    if let Some((et, el_l, ew, eh)) = rect_quad(scope, this) {
                        let dt = align_delta(et, eh, ct, ch, &block);
                        if dt != 0.0 {
                            let cur_st = get_prop(scope, node, "scrollTop")
                                .and_then(|v| v.number_value(scope))
                                .filter(|n| !n.is_nan())
                                .unwrap_or(0.0);
                            set_num(scope, node, "scrollTop", cur_st + dt);
                        }
                        let dl = align_delta(el_l, ew, cl, cw, &inline);
                        if dl != 0.0 {
                            let cur_sl = get_prop(scope, node, "scrollLeft")
                                .and_then(|v| v.number_value(scope))
                                .filter(|n| !n.is_nan())
                                .unwrap_or(0.0);
                            set_num(scope, node, "scrollLeft", cur_sl + dl);
                        }
                    }
                }
            }
        }
        cur = get_prop(scope, node, "parentElement")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .filter(|next| !next.strict_equals(node.into()));
    }
    let Some((et2, el2, ew2, eh2)) = rect_quad(scope, this) else {
        return;
    };
    if ew2 <= 0.0 && eh2 <= 0.0 {
        return;
    }
    let vw = get_prop(scope, global, "innerWidth")
        .and_then(|v| v.number_value(scope))
        .filter(|n| !n.is_nan())
        .unwrap_or(0.0);
    let vh = get_prop(scope, global, "innerHeight")
        .and_then(|v| v.number_value(scope))
        .filter(|n| !n.is_nan())
        .unwrap_or(0.0);
    let dt2 = align_delta(et2, eh2, 0.0, vh, &block);
    if dt2 != 0.0 {
        let cur_st = get_prop(scope, root, "scrollTop")
            .and_then(|v| v.number_value(scope))
            .filter(|n| !n.is_nan())
            .unwrap_or(0.0);
        set_num(scope, root, "scrollTop", cur_st + dt2);
    }
    let dl2 = align_delta(el2, ew2, 0.0, vw, &inline);
    if dl2 != 0.0 {
        let cur_sl = get_prop(scope, root, "scrollLeft")
            .and_then(|v| v.number_value(scope))
            .filter(|n| !n.is_nan())
            .unwrap_or(0.0);
        set_num(scope, root, "scrollLeft", cur_sl + dl2);
    }
}

unsafe extern "C" fn cb_el_scroll_to(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if scope.is_execution_terminating() {
        return;
    }
    let this = args.this();
    let x = args.get(0);
    let (left, top) = if !x.is_null() && x.is_object() {
        let xo = Local::<v8::Object>::try_from(x).unwrap();
        (
            get_prop(scope, xo, "left").unwrap_or_else(|| v8::undefined(scope).into()),
            get_prop(scope, xo, "top").unwrap_or_else(|| v8::undefined(scope).into()),
        )
    } else {
        (x, args.get(1))
    };
    let global = scope.get_current_context().global(scope);
    let root = root_scroller(scope, global, this);
    let bl = get_prop(scope, root, "scrollLeft")
        .and_then(|v| v.number_value(scope))
        .filter(|n| !n.is_nan())
        .unwrap_or(0.0);
    let bt = get_prop(scope, root, "scrollTop")
        .and_then(|v| v.number_value(scope))
        .filter(|n| !n.is_nan())
        .unwrap_or(0.0);
    let t_bool = v8::Boolean::new(scope, true);
    def_own_hidden(scope, this, "_scrollSuppress", t_bool.into());
    if !left.is_undefined() {
        let lv = left
            .number_value(scope)
            .filter(|n| !n.is_nan())
            .unwrap_or(0.0);
        set_num(scope, this, "scrollLeft", lv);
    }
    if !top.is_undefined() {
        let tv = top
            .number_value(scope)
            .filter(|n| !n.is_nan())
            .unwrap_or(0.0);
        set_num(scope, this, "scrollTop", tv);
    }
    set_bool(scope, this, "_scrollSuppress", false);
    let al = get_prop(scope, root, "scrollLeft")
        .and_then(|v| v.number_value(scope))
        .filter(|n| !n.is_nan())
        .unwrap_or(0.0);
    let at = get_prop(scope, root, "scrollTop")
        .and_then(|v| v.number_value(scope))
        .filter(|n| !n.is_nan())
        .unwrap_or(0.0);
    if al != bl || at != bt {
        fire_scroll(scope, global, this);
    }
}

unsafe extern "C" fn cb_el_scroll_by(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if scope.is_execution_terminating() {
        return;
    }
    let this = args.this();
    let x = args.get(0);
    let (dl_v, dt_v) = if !x.is_null() && x.is_object() {
        let xo = Local::<v8::Object>::try_from(x).unwrap();
        (
            get_prop(scope, xo, "left").unwrap_or_else(|| v8::undefined(scope).into()),
            get_prop(scope, xo, "top").unwrap_or_else(|| v8::undefined(scope).into()),
        )
    } else {
        (x, args.get(1))
    };
    let dl = dl_v
        .number_value(scope)
        .filter(|n| !n.is_nan())
        .unwrap_or(0.0);
    let dt = dt_v
        .number_value(scope)
        .filter(|n| !n.is_nan())
        .unwrap_or(0.0);
    let global = scope.get_current_context().global(scope);
    let root = root_scroller(scope, global, this);
    let bl = get_prop(scope, root, "scrollLeft")
        .and_then(|v| v.number_value(scope))
        .filter(|n| !n.is_nan())
        .unwrap_or(0.0);
    let bt = get_prop(scope, root, "scrollTop")
        .and_then(|v| v.number_value(scope))
        .filter(|n| !n.is_nan())
        .unwrap_or(0.0);
    let t_bool = v8::Boolean::new(scope, true);
    def_own_hidden(scope, this, "_scrollSuppress", t_bool.into());
    let cur_l = get_prop(scope, this, "scrollLeft")
        .and_then(|v| v.number_value(scope))
        .filter(|n| !n.is_nan())
        .unwrap_or(0.0);
    let cur_t = get_prop(scope, this, "scrollTop")
        .and_then(|v| v.number_value(scope))
        .filter(|n| !n.is_nan())
        .unwrap_or(0.0);
    set_num(scope, this, "scrollLeft", cur_l + dl);
    set_num(scope, this, "scrollTop", cur_t + dt);
    set_bool(scope, this, "_scrollSuppress", false);
    let al = get_prop(scope, root, "scrollLeft")
        .and_then(|v| v.number_value(scope))
        .filter(|n| !n.is_nan())
        .unwrap_or(0.0);
    let at = get_prop(scope, root, "scrollTop")
        .and_then(|v| v.number_value(scope))
        .filter(|n| !n.is_nan())
        .unwrap_or(0.0);
    if al != bl || at != bt {
        fire_scroll(scope, global, this);
    }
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

    svg_dmth(scope, ep, "scrollIntoView", 0, cb_el_scroll_into_view, None);
    svg_dmth(scope, ep, "scrollTo", 0, cb_el_scroll_to, None);
    svg_dmth(scope, ep, "scroll", 0, cb_el_scroll_to, None);
    svg_dmth(scope, ep, "scrollBy", 0, cb_el_scroll_by, None);
    install_element_anim_and_mutators(scope, global, ep);
}
