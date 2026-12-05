//! Phase D2b: Native `Element` box/scroll geometry (`offset*`, `client*`, `scroll*`,
//! `getBoundingClientRect`, `getClientRects`, `checkVisibility`, `role`,
//! `scrollIntoView`, `scrollTo`, `scroll`, `scrollBy`), `animate`/`getAnimations`,
//! and ParentNode/ChildNode mutators (`remove`, `append`, `prepend`,
//! `replaceChildren`, `before`, `after`, `replaceWith`).

use v8::{
    FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, PropertyDescriptor, ReturnValue,
};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::crypto_keys_d1p::{set_bool, set_str};
use super::domcore_elem_query_d2::{cb_refl_null_get, cb_refl_null_set};
use super::domcore_node_d2::{nid_i32, nid_val, ops_obj};
use super::finalize_window::{alloc_patch_slot, RawCb};
use super::htmlelem_core_d2::def_own_hidden;
use super::svg_values_d1q::{set_num, svg_dacc, svg_dmth, svg_proto};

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

fn is_viewport_root(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> bool {
    get_prop(scope, el, "tagName")
        .and_then(|v| v.to_string(scope))
        .is_some_and(|s| matches!(s.to_rust_string_lossy(scope).as_str(), "HTML" | "BODY"))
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
        if let Some(root) = get_prop(scope, global, "document")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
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

fn el_scroll_extent(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    axis_w: bool,
) -> Option<f64> {
    let ni = nid_i32(scope, el)?;
    v8::tc_scope!(let tc, scope);
    let cmd = v8_str(tc, "scroll_extent");
    let a1 = v8_str(tc, &ni.to_string());
    let emp = v8_str(tc, "");
    let raw = call_global(tc, global, "_domRaw", &[cmd.into(), a1.into(), emp.into()])?;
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

fn el_extent(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    axis_w: bool,
    fallback: f64,
) -> f64 {
    let axis_k = if axis_w { "w" } else { "h" };
    if is_viewport_root(scope, el) {
        if call_global(scope, global, "_ditingIframeDoc", &[el.into()])
            .is_some_and(|v| v.boolean_value(scope))
        {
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
    if call_global(scope, global, "_ditingDisplayNone", &[el.into()])
        .is_some_and(|v| v.boolean_value(scope))
    {
        return 0.0;
    }
    if let Some(fb) = call_global(scope, global, "_ditingFontBox", &[el.into()])
        .filter(|v| v.boolean_value(scope))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(n) = get_prop(scope, fb, axis_k).and_then(|v| v.number_value(scope)) {
            return n;
        }
    }
    if let Some(lb) = call_global(scope, global, "_ditingLayoutBox", &[el.into()])
        .filter(|v| v.boolean_value(scope))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(n) = get_prop(scope, lb, axis_k).and_then(|v| v.number_value(scope)) {
            return n.round();
        }
    }
    let pk = v8_str(scope, if axis_w { "width" } else { "height" });
    let fv = v8::Number::new(scope, fallback);
    call_global(
        scope,
        global,
        "_ditingInlinePx",
        &[el.into(), pk.into(), fv.into()],
    )
    .and_then(|v| v.number_value(scope))
    .unwrap_or(fallback)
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
    v8::tc_scope!(let tc, scope);
    let cmd = v8_str(tc, "is_scroll_container");
    let a1 = v8_str(tc, &ni.to_string());
    let emp = v8_str(tc, "");
    call_global(tc, global, "_domRaw", &[cmd.into(), a1.into(), emp.into()])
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
        return Some((ext - win_dim(scope, global, axis_w)).max(0.0));
    }
    if !is_native_scroll_container(scope, global, el) {
        return None;
    }
    let ext = el_scroll_extent(scope, global, el, axis_w)?;
    let cli = el_extent(scope, global, el, axis_w, 0.0);
    Some((ext - cli).max(0.0))
}

fn fire_scroll(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) {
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
            let k = if args.data().int32_value(scope).unwrap_or(2) == 2 {
                "y"
            } else {
                "x"
            };
            let n = call_global(scope, global, "_ditingLocalBox", &[this.into()])
                .filter(|v| v.boolean_value(scope))
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|b| get_prop(scope, b, k))
                .and_then(|v| v.number_value(scope))
                .map(|v| v.round())
                .unwrap_or(0.0);
            rv.set(v8::Number::new(scope, n).into());
        }
        4 => {
            let v = call_global(scope, global, "_ditingOffsetParent", &[this.into()])
                .unwrap_or_else(|| v8::null(scope).into());
            rv.set(v);
        }
        5 => {
            let n = el_extent(scope, global, this, true, 100.0);
            rv.set(v8::Number::new(scope, n).into());
        }
        6 => {
            let n = el_extent(scope, global, this, false, 20.0);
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
    let is_vp = is_viewport_root(scope, t);
    let ir = v8::Boolean::new(scope, is_vp);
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
    let is_root = is_viewport_root(scope, this);
    if let Some(mx) = scroll_max(scope, global, this, is_root, is_x) {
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
    let ir = v8::Boolean::new(scope, is_root);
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
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    set_prop(scope, global, "__diting_click_target", this.into());

    // 1. Fabricated iframe documents measure in the iframe's own viewport.
    if let Some(nid) = nid_i32(scope, this) {
        if call_global(scope, global, "_ditingIframeDoc", &[this.into()])
            .is_some_and(|v| v.boolean_value(scope))
        {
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
                        .and_then(|raw| {
                            if let Ok(s) = Local::<v8::String>::try_from(raw) {
                                v8::json::parse(tc, s)
                            } else {
                                Some(raw)
                            }
                        })
                        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                        .and_then(|arr| {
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
                        })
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

    if is_viewport_root(scope, this) {
        let ww = win_dim(scope, global, true);
        let wh = win_dim(scope, global, false);
        if let Some(r) = new_dom_rect(scope, global, 0.0, 0.0, ww, wh) {
            rv.set(r.into());
        }
        return;
    }

    // 2. Real layout rect (document-space -> viewport-relative by subtracting root scroll).
    if let Some(nid) = nid_i32(scope, this) {
        let rect_opt = {
            v8::tc_scope!(let tc, scope);
            let cmd = v8_str(tc, "layout_rect");
            let a1 = v8_str(tc, &nid.to_string());
            let emp = v8_str(tc, "");
            call_global(tc, global, "_domRaw", &[cmd.into(), a1.into(), emp.into()])
                .and_then(|raw| {
                    if let Ok(s) = Local::<v8::String>::try_from(raw) {
                        v8::json::parse(tc, s)
                    } else {
                        Some(raw)
                    }
                })
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                .and_then(|arr| {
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
                })
        };
        if let Some((mut x, mut y, w, h)) = rect_opt {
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
    let cell = nid_i32(scope, this).unwrap_or(0);
    const ROWS: u32 = (720 - 10) / 30;
    let col = cell.wrapping_mul(7).rem_euclid(12);
    let row = ((cell.wrapping_mul(13)) as u32 % ROWS) as i32;
    let w = el_extent(scope, global, this, true, 100.0);
    let h = el_extent(scope, global, this, false, 20.0);
    if let Some(r) = new_dom_rect(
        scope,
        global,
        (10 + col * 110) as f64,
        (10 + row * 30) as f64,
        w,
        h,
    ) {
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
    while let Some(node) = cur {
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
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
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
    while let Some(node) = cur {
        if node.strict_equals(root.into()) {
            break;
        }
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
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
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

// ---------- animate / getAnimations -----------------------------------------

unsafe extern "C" fn cb_anim_end_timer(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(arr) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let (Some(el), Some(dur_s)) = (arr.get_index(scope, 0), arr.get_index(scope, 1)) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    if call_global(scope, global, "_nodeInDocument", &[el]).is_some_and(|v| v.boolean_value(scope))
    {
        let ev_n = v8_str(scope, "animationend");
        let emp = v8_str(scope, "");
        let _ = call_global(
            scope,
            global,
            "_dispatchAnimationEvent",
            &[el, ev_n.into(), emp.into(), dur_s],
        );
    }
}

unsafe extern "C" fn cb_anim_timing(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let o = v8::Object::new(scope);
    set_prop(scope, o, "duration", args.data());
    rv.set(o.into());
}

unsafe extern "C" fn cb_anim_noop(_: *const FunctionCallbackInfo) {}

unsafe extern "C" fn cb_el_animate(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let opt = args.get(1);
    let dur_v: Local<v8::Value> = if opt.is_number() {
        opt
    } else {
        Local::<v8::Object>::try_from(opt)
            .ok()
            .and_then(|o| get_prop(scope, o, "duration"))
            .filter(|v| v.boolean_value(scope))
            .unwrap_or_else(|| v8::Integer::new(scope, 0).into())
    };
    let global = scope.get_current_context().global(scope);
    if call_global(scope, global, "_nodeInDocument", &[this.into()])
        .is_some_and(|v| v.boolean_value(scope))
    {
        let dur_ms = dur_v
            .number_value(scope)
            .filter(|n| !n.is_nan())
            .unwrap_or(0.0);
        let dur_sec = (dur_ms / 1000.0).max(0.0);
        let ev_s = v8_str(scope, "animationstart");
        let emp = v8_str(scope, "");
        let z = v8::Integer::new(scope, 0);
        let _ = call_global(
            scope,
            global,
            "_dispatchAnimationEvent",
            &[this.into(), ev_s.into(), emp.into(), z.into()],
        );
        let payload = v8::Array::new(scope, 2);
        payload.set_index(scope, 0, this.into());
        let dsv = v8::Number::new(scope, dur_sec);
        payload.set_index(scope, 1, dsv.into());
        if let Some(cb) = v8::Function::builder_raw(cb_anim_end_timer)
            .data(payload.into())
            .constructor_behavior(v8::ConstructorBehavior::Throw)
            .build(scope)
        {
            let ms_v = v8::Number::new(scope, dur_sec * 1000.0);
            let _ = call_global(scope, global, "setTimeout", &[cb.into(), ms_v.into()]);
        }
    }
    let out = v8::Object::new(scope);
    if let Some(res) = v8::PromiseResolver::new(scope) {
        let u = v8::undefined(scope);
        let _ = res.resolve(scope, u.into());
        let fin_p = res.get_promise(scope);
        set_prop(scope, out, "finished", fin_p.into());
    }
    set_num(scope, out, "currentTime", 0.0);
    set_str(scope, out, "playState", "finished");
    let eff = v8::Object::new(scope);
    if let Some(tfn) = v8::Function::builder_raw(cb_anim_timing)
        .data(dur_v)
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope)
    {
        set_prop(scope, eff, "getComputedTiming", tfn.into());
    }
    set_prop(scope, out, "effect", eff.into());
    for m in [
        "cancel",
        "finish",
        "play",
        "pause",
        "reverse",
        "addEventListener",
        "removeEventListener",
    ] {
        if let Some(nf) = v8::Function::builder_raw(cb_anim_noop)
            .constructor_behavior(v8::ConstructorBehavior::Throw)
            .build(scope)
        {
            set_prop(scope, out, m, nf.into());
        }
    }
    let nl = v8::null(scope);
    set_prop(scope, out, "onfinish", nl.into());
    set_prop(scope, out, "oncancel", nl.into());
    rv.set(out.into());
}

unsafe extern "C" fn cb_el_get_animations(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    rv.set(v8::Array::new(scope, 0).into());
}

// ---------- ParentNode & ChildNode mutators ---------------------------------

fn convert_nodes<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    args: &FunctionCallbackArguments<'s>,
) -> Option<Vec<Local<'s, v8::Object>>> {
    let mut out = Vec::with_capacity(args.length() as usize);
    let doc =
        get_prop(scope, global, "document").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    for i in 0..args.length() {
        let n = args.get(i);
        if let Ok(no) = Local::<v8::Object>::try_from(n) {
            if get_prop(scope, no, "_nid").is_some_and(|v| v.is_number()) {
                out.push(no);
                continue;
            }
        }
        let s = n.to_string(scope)?;
        let tn = call_method(scope, doc, "createTextNode", &[s.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
        out.push(tn);
    }
    Some(out)
}

unsafe extern "C" fn cb_el_remove(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    if let Some(p) =
        get_prop(scope, this, "parentNode").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let _ = call_method(scope, p, "removeChild", &[this.into()]);
    }
}

pub(crate) unsafe extern "C" fn cb_el_append(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(conv) = convert_nodes(scope, global, &args) else {
        return;
    };
    if conv.is_empty() {
        return;
    }
    let this = args.this();
    if !get_prop(scope, global, "__moCount").is_some_and(|v| v.boolean_value(scope)) {
        for n in conv {
            if call_method(scope, this, "appendChild", &[n.into()]).is_none() {
                return;
            }
        }
        return;
    }
    let nl: Local<v8::Value> = v8::null(scope).into();
    let prev_nid = get_prop(scope, this, "lastChild")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .map(|o| nid_val(scope, o))
        .unwrap_or(nl);
    let bt = v8::Boolean::new(scope, true);
    let added = v8::Array::new(scope, conv.len() as i32);
    for (i, n) in conv.iter().enumerate() {
        let nv = nid_val(scope, *n);
        added.set_index(scope, i as u32, nv);
        if call_method(scope, this, "appendChild", &[(*n).into(), bt.into()]).is_none() {
            return;
        }
    }
    let last = conv[conv.len() - 1];
    let next_nid = get_prop(scope, last, "nextSibling")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .map(|o| nid_val(scope, o))
        .unwrap_or(nl);
    let cl = v8_str(scope, "childList");
    let empty = v8::Array::new(scope, 0);
    let pnid = nid_val(scope, this);
    let _ = call_global(
        scope,
        global,
        "__notifyMutation",
        &[
            cl.into(),
            pnid,
            added.into(),
            empty.into(),
            nl,
            nl,
            prev_nid,
            next_nid,
        ],
    );
}

pub(crate) unsafe extern "C" fn cb_el_prepend(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(conv) = convert_nodes(scope, global, &args) else {
        return;
    };
    if conv.is_empty() {
        return;
    }
    let this = args.this();
    let ref_v = get_prop(scope, this, "firstChild").unwrap_or_else(|| v8::null(scope).into());
    let has_ref = ref_v.boolean_value(scope);
    if !get_prop(scope, global, "__moCount").is_some_and(|v| v.boolean_value(scope)) {
        for n in conv {
            let res = if has_ref {
                call_method(scope, this, "insertBefore", &[n.into(), ref_v])
            } else {
                call_method(scope, this, "appendChild", &[n.into()])
            };
            if res.is_none() {
                return;
            }
        }
        return;
    }
    let nl: Local<v8::Value> = v8::null(scope).into();
    let next_nid = Local::<v8::Object>::try_from(ref_v)
        .ok()
        .map(|o| nid_val(scope, o))
        .unwrap_or(nl);
    let bt = v8::Boolean::new(scope, true);
    let added = v8::Array::new(scope, conv.len() as i32);
    for (i, n) in conv.iter().enumerate() {
        let nv = nid_val(scope, *n);
        added.set_index(scope, i as u32, nv);
        let res = if has_ref {
            call_method(
                scope,
                this,
                "insertBefore",
                &[(*n).into(), ref_v, bt.into()],
            )
        } else {
            call_method(scope, this, "appendChild", &[(*n).into(), bt.into()])
        };
        if res.is_none() {
            return;
        }
    }
    let prev_nid = get_prop(scope, conv[0], "previousSibling")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .map(|o| nid_val(scope, o))
        .unwrap_or(nl);
    let cl = v8_str(scope, "childList");
    let empty = v8::Array::new(scope, 0);
    let pnid = nid_val(scope, this);
    let _ = call_global(
        scope,
        global,
        "__notifyMutation",
        &[
            cl.into(),
            pnid,
            added.into(),
            empty.into(),
            nl,
            nl,
            prev_nid,
            next_nid,
        ],
    );
}

pub(crate) unsafe extern "C" fn cb_el_replace_children(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(conv) = convert_nodes(scope, global, &args) else {
        return;
    };
    let this = args.this();
    if !get_prop(scope, global, "__moCount").is_some_and(|v| v.boolean_value(scope)) {
        while let Some(c) = get_prop(scope, this, "firstChild").filter(|v| v.boolean_value(scope)) {
            if call_method(scope, this, "removeChild", &[c]).is_none() {
                return;
            }
        }
        for n in conv {
            if call_method(scope, this, "appendChild", &[n.into()]).is_none() {
                return;
            }
        }
        return;
    }
    let old_nids = v8::Array::new(scope, 0);
    if let Some(cn) =
        get_prop(scope, this, "childNodes").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let clen = get_prop(scope, cn, "length")
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0);
        for i in 0..clen {
            if let Some(no) = cn
                .get_index(scope, i)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let nv = nid_val(scope, no);
                old_nids.set_index(scope, i, nv);
            }
        }
    }
    let bt = v8::Boolean::new(scope, true);
    while let Some(c) = get_prop(scope, this, "firstChild").filter(|v| v.boolean_value(scope)) {
        if call_method(scope, this, "removeChild", &[c, bt.into()]).is_none() {
            return;
        }
    }
    let added = v8::Array::new(scope, conv.len() as i32);
    for (i, n) in conv.iter().enumerate() {
        let nv = nid_val(scope, *n);
        added.set_index(scope, i as u32, nv);
        if call_method(scope, this, "appendChild", &[(*n).into(), bt.into()]).is_none() {
            return;
        }
    }
    let nl: Local<v8::Value> = v8::null(scope).into();
    let cl = v8_str(scope, "childList");
    let pnid = nid_val(scope, this);
    let _ = call_global(
        scope,
        global,
        "__notifyMutation",
        &[
            cl.into(),
            pnid,
            added.into(),
            old_nids.into(),
            nl,
            nl,
            nl,
            nl,
        ],
    );
}

// mode: 0 = before, 1 = after, 2 = replaceWith
unsafe extern "C" fn cb_el_before_after_replace(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mode = args.data().int32_value(scope).unwrap_or(0);
    let this = args.this();
    let Some(parent) =
        get_prop(scope, this, "parentNode").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let Some(conv) = convert_nodes(scope, global, &args) else {
        return;
    };
    let in_conv = |cand: Local<'_, v8::Value>| -> bool {
        conv.iter().any(|n| {
            let nv: Local<v8::Value> = (*n).into();
            nv.strict_equals(cand)
        })
    };
    let mut cur = if mode == 0 {
        Some(this.into())
    } else {
        get_prop(scope, this, "nextSibling")
    };
    while let Some(c) = cur.filter(|v| !v.is_null_or_undefined()) {
        if !in_conv(c) {
            break;
        }
        cur = Local::<v8::Object>::try_from(c)
            .ok()
            .and_then(|co| get_prop(scope, co, "nextSibling"));
    }
    let ref_v = cur
        .filter(|v| !v.is_null_or_undefined())
        .unwrap_or_else(|| v8::null(scope).into());
    if mode == 2 && !in_conv(this.into()) {
        let _ = call_method(scope, parent, "removeChild", &[this.into()]);
    }
    for n in conv {
        if call_method(scope, parent, "insertBefore", &[n.into(), ref_v]).is_none() {
            return;
        }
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
    let i2 = v8::Integer::new(scope, 2);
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
    svg_dmth(scope, ep, "animate", 1, cb_el_animate, None);
    svg_dmth(scope, ep, "getAnimations", 0, cb_el_get_animations, None);
    svg_dmth(scope, ep, "remove", 0, cb_el_remove, None);
    svg_dmth(scope, ep, "append", 0, cb_el_append, None);
    svg_dmth(scope, ep, "prepend", 0, cb_el_prepend, None);
    svg_dmth(
        scope,
        ep,
        "replaceChildren",
        0,
        cb_el_replace_children,
        None,
    );
    svg_dmth(
        scope,
        ep,
        "replaceWith",
        0,
        cb_el_before_after_replace,
        Some(i2.into()),
    );
    svg_dmth(
        scope,
        ep,
        "before",
        0,
        cb_el_before_after_replace,
        Some(i0.into()),
    );
    svg_dmth(
        scope,
        ep,
        "after",
        0,
        cb_el_before_after_replace,
        Some(i1.into()),
    );

    // ChildNode mixin on CharacterData.prototype (exact same Function objects)
    if let Some((_, cdp)) = svg_proto(scope, global, "CharacterData") {
        for m in ["before", "after", "replaceWith", "remove"] {
            if let Some(fv) = get_prop(scope, ep, m) {
                let mut d = PropertyDescriptor::new_from_value_writable(fv, true);
                d.set_enumerable(true);
                d.set_configurable(true);
                let mk: Local<Name> = v8_str(scope, m).into();
                let _ = cdp.define_property(scope, mk, &d);
            }
        }
    }
}
