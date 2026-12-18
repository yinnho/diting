//! Phase D2b split partner of `domcore_elem_box_d2.rs`:
//! `scrollTop` / `scrollLeft` accessors, `scrollIntoView`, `scrollTo`, `scroll`,
//! `scrollBy`, writing-mode/RTL logical-axis mapping, `scroll-margin`,
//! `scroll-padding`, flat-tree traversal, and `scroll`/`scrollend` event dispatch.

pub(crate) mod promises;

use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::crypto_keys_d1p::set_bool;
use super::domcore_elem_box_d2::{
    el_extent, el_scroll_extent, is_native_scroll_container, is_viewport_root,
    query_client_offset_geom, root_scroller, viewport_bar, win_dim,
};
use super::domcore_node_d2::{nid_val, ops_obj};
use super::font_presence_d1l::is_iframe_doc_fast;
use super::htmlelem_core_d2::def_own_hidden;
use super::intersection_geom::{
    cs_str, flat_tree_parent, has_display_none_in_chain, implicit_root_viewport,
};
use super::svg_values_d1q::set_num;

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

fn writing_mode_and_rtl(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> (String, bool) {
    let Some(cs) = call_global(scope, global, "getComputedStyle", &[el.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return ("horizontal-tb".to_string(), false);
    };
    let wm = cs_str(scope, cs, "writingMode");
    let dir = cs_str(scope, cs, "direction");
    let wm = if wm.is_empty() {
        "horizontal-tb".to_string()
    } else {
        wm
    };
    (wm, dir == "rtl")
}

/// True iff the CSSOM scroll coordinate on `axis_x` runs in `[-max, 0]` rather
/// than `[0, max]` (RTL horizontal-tb, vertical-rl/sideways-rl X, sideways-lr Y,
/// or vertical/sideways-rl RTL Y).
fn is_negative_scroll_axis(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    axis_x: bool,
) -> bool {
    let Some(cs) = call_global(scope, global, "getComputedStyle", &[el.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return false;
    };
    let wm = cs_str(scope, cs, "writingMode");
    if axis_x {
        if matches!(wm.as_str(), "vertical-rl" | "sideways-rl") {
            return true;
        }
        if wm.is_empty() || wm == "horizontal-tb" {
            return cs_str(scope, cs, "direction") == "rtl";
        }
        false
    } else {
        match wm.as_str() {
            "vertical-rl" | "vertical-lr" | "sideways-rl" => {
                cs_str(scope, cs, "direction") == "rtl"
            }
            "sideways-lr" => cs_str(scope, cs, "direction") != "rtl",
            _ => false,
        }
    }
}

fn neg_scroll_key<'s>(scope: &mut v8::PinScope<'s, '_>, axis_x: bool) -> Local<'s, v8::Private> {
    let k = v8_str(
        scope,
        if axis_x {
            "__diting_neg_scroll_x"
        } else {
            "__diting_neg_scroll_y"
        },
    );
    v8::Private::for_api(scope, Some(k))
}

fn has_no_layout_box(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> bool {
    let conn = get_prop(scope, el, "isConnected").is_some_and(|v| v.boolean_value(scope));
    !conn || has_display_none_in_chain(scope, global, el)
}

fn is_explicitly_unscrollable_box(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> bool {
    if is_viewport_root(scope, el) || is_native_scroll_container(scope, global, el) {
        return false;
    }
    // Respect explicit inline `overflow: visible/clip`, and non-empty laid-out
    // boxes that are not scroll containers (CSSOM View `dom-element-scroll.html`),
    // while keeping bare empty synthetic `<div>` elements backwards-compatible
    // with legacy event-coalescing tests.
    let has_explicit_overflow = get_prop(scope, el, "style")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .map(|st| {
            let o = cs_str(scope, st, "overflow");
            let ox = cs_str(scope, st, "overflowX");
            let oy = cs_str(scope, st, "overflowY");
            matches!(o.as_str(), "visible" | "clip")
                || matches!(ox.as_str(), "visible" | "clip")
                || matches!(oy.as_str(), "visible" | "clip")
        })
        .unwrap_or(false);
    if has_explicit_overflow {
        return true;
    }
    get_prop(scope, el, "firstChild").is_some_and(|v| !v.is_null_or_undefined())
}

pub(super) fn fire_scroll(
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

pub(super) unsafe extern "C" fn cb_fire_scroll_timer(info: *const FunctionCallbackInfo) {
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
    let is_root = is_viewport_root(scope, el);
    let target = if is_root {
        get_prop(scope, el, "ownerDocument")
            .filter(|v| v.is_object() && !v.is_null())
            .or_else(|| get_prop(scope, global, "document"))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .unwrap_or(el)
    } else {
        el
    };
    let bubbles = is_root;
    {
        v8::tc_scope!(let tc, scope);
        let i1 = v8::Object::new(tc);
        set_bool(tc, i1, "bubbles", bubbles);
        let s1 = v8_str(tc, "scroll");
        if let Some(ev) = ev_ctor.new_instance(tc, &[s1.into(), i1.into()]) {
            let _ = call_method(tc, target, "dispatchEvent", &[ev.into()]);
        }
    }
    {
        v8::tc_scope!(let tc, scope);
        let i2 = v8::Object::new(tc);
        set_bool(tc, i2, "bubbles", bubbles);
        let s2 = v8_str(tc, "scrollend");
        if let Some(ev) = ev_ctor.new_instance(tc, &[s2.into(), i2.into()]) {
            let _ = call_method(tc, target, "dispatchEvent", &[ev.into()]);
        }
    }
}

fn resolve_scroll_target_and_vp<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'s, v8::Object>,
) -> (Local<'s, v8::Object>, bool, Local<'s, v8::Value>) {
    let nid = nid_val(scope, el);
    if nid.is_number() {
        let raw_opt = nid
            .int32_value(scope)
            .and_then(|ni| crate::dom_host::with_dom_host(scope, |h| h.raw_tag_name(ni)))
            .or_else(|| {
                ops_obj(scope, global)
                    .and_then(|o| call_method(scope, o, "op_raw_tag_name", &[nid]))
                    .filter(|v| v.is_string())
                    .map(|v| v.to_rust_string_lossy(scope))
            });
        if let Some(raw) = raw_opt {
            if !raw.eq_ignore_ascii_case("body") {
                let is_vp = raw.eq_ignore_ascii_case("html") && is_viewport_root(scope, el);
                return (el, is_vp, nid);
            }
        }
    }
    let t = root_scroller(scope, global, el);
    let is_vp = is_viewport_root(scope, t);
    let t_nid = if t.strict_equals(el.into()) {
        nid
    } else {
        nid_val(scope, t)
    };
    (t, is_vp, t_nid)
}

// mode: 0 = scrollTop (y), 1 = scrollLeft (x)
pub(super) unsafe extern "C" fn cb_el_scroll_pos_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let is_x = args.data().int32_value(scope).unwrap_or(0) != 0;
    let (t, is_vp, nid) = resolve_scroll_target_and_vp(scope, global, args.this());
    let pk = neg_scroll_key(scope, is_x);
    let neg_v = t
        .get_private(scope, pk)
        .and_then(|v| v.number_value(scope))
        .filter(|n| n.is_finite())
        .unwrap_or(0.0);
    let (pos_val_opt, pos_v) = if nid.is_null_or_undefined() {
        (None, 0.0)
    } else {
        let is_main_vp = is_vp && !is_iframe_doc_fast(scope, global, t);
        if let Some(n) = nid.int32_value(scope).and_then(|ni| {
            crate::dom_host::with_dom_host(scope, |h| {
                if is_x {
                    h.scroll_x(ni, is_main_vp)
                } else {
                    h.scroll_y(ni, is_main_vp)
                }
            })
        }) {
            (None, if n.is_finite() { n } else { 0.0 })
        } else {
            let op = if is_x {
                "op_get_scroll_x"
            } else {
                "op_get_scroll_y"
            };
            let ir = v8::Boolean::new(scope, is_main_vp);
            let raw =
                ops_obj(scope, global).and_then(|o| call_method(scope, o, op, &[nid, ir.into()]));
            let num = raw
                .and_then(|v| v.number_value(scope))
                .filter(|n| n.is_finite())
                .unwrap_or(0.0);
            (raw, num)
        }
    };
    // Unscrolled element on both positive and negative tracks always yields 0,
    // regardless of display:none, disconnected state, or RTL/writing-mode.
    if neg_v == 0.0 && pos_v == 0.0 {
        rv.set_int32(0);
        return;
    }
    if !is_vp && has_no_layout_box(scope, global, t) {
        rv.set_int32(0);
        return;
    }
    if is_negative_scroll_axis(scope, global, t, is_x) {
        rv.set_double(neg_v);
        return;
    }
    if let Some(v) = pos_val_opt {
        rv.set(v);
    } else {
        rv.set_double(pos_v);
    }
}

pub(super) unsafe extern "C" fn cb_el_scroll_pos_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let is_x = args.data().int32_value(scope).unwrap_or(0) != 0;
    let Some(v) = args.get(0).number_value(scope) else {
        return;
    };
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    let target = root_scroller(scope, global, this);
    if !target.strict_equals(this.into()) {
        let suppressed =
            get_prop(scope, this, "_scrollSuppress").is_some_and(|x| x.boolean_value(scope));
        let prev_sup = if suppressed {
            let prev =
                get_prop(scope, target, "_scrollSuppress").is_some_and(|x| x.boolean_value(scope));
            let tv = v8::Boolean::new(scope, true);
            set_prop(scope, target, "_scrollSuppress", tv.into());
            Some(prev)
        } else {
            None
        };
        let nv_js = v8::Number::new(scope, if v.is_finite() { v } else { 0.0 });
        set_prop(
            scope,
            target,
            if is_x { "scrollLeft" } else { "scrollTop" },
            nv_js.into(),
        );
        if let Some(prev) = prev_sup {
            let pv = v8::Boolean::new(scope, prev);
            set_prop(scope, target, "_scrollSuppress", pv.into());
        }
        return;
    }
    let is_vp = is_viewport_root(scope, this);
    if !is_vp
        && (has_no_layout_box(scope, global, this)
            || is_explicitly_unscrollable_box(scope, global, this))
    {
        return;
    }
    let pre_suppress =
        get_prop(scope, this, "_scrollSuppress").is_some_and(|x| x.boolean_value(scope));
    if !pre_suppress && should_smooth_scroll(scope, global, this, "auto") {
        let _ = perform_scroll_to_coords(
            scope,
            global,
            this,
            if is_x { Some(v) } else { None },
            if is_x { None } else { Some(v) },
            "auto",
        );
        return;
    }
    if is_negative_scroll_axis(scope, global, this, is_x) {
        let mx = scroll_max(scope, global, this, is_vp, is_x).unwrap_or(0.0);
        let nv = if v.is_finite() && v < 0.0 {
            v.max(-mx)
        } else {
            0.0
        };
        let pk = neg_scroll_key(scope, is_x);
        let prev = this
            .get_private(scope, pk)
            .and_then(|x| x.number_value(scope))
            .filter(|n| n.is_finite())
            .unwrap_or(0.0);
        let _ = this.set_private(scope, pk, v8::Number::new(scope, nv).into());
        let suppress =
            get_prop(scope, this, "_scrollSuppress").is_some_and(|x| x.boolean_value(scope));
        if (nv - prev).abs() > 1e-9 && !suppress {
            fire_scroll(scope, global, this);
        }
        return;
    }
    let mut nv = if v.is_finite() && v > 0.0 { v } else { 0.0 };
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
    if !suppress {
        cancel_smooth_scroll(scope, this);
    }
    if changed && !suppress {
        fire_scroll(scope, global, this);
    }
}

fn smooth_gen_key<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k = v8_str(scope, "__diting_smooth_gen");
    v8::Private::for_api(scope, Some(k))
}

fn bump_smooth_gen(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> i32 {
    let pk = smooth_gen_key(scope);
    let cur = el
        .get_private(scope, pk)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let next = cur.wrapping_add(1);
    let nv = v8::Integer::new(scope, next);
    let _ = el.set_private(scope, pk, nv.into());
    next
}

fn smooth_active_key<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k = v8_str(scope, "__diting_smooth_active");
    v8::Private::for_api(scope, Some(k))
}

fn is_smooth_active(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> bool {
    let ak = smooth_active_key(scope);
    el.get_private(scope, ak)
        .is_some_and(|v| v.boolean_value(scope))
}

fn set_smooth_active(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>, on: bool) {
    let ak = smooth_active_key(scope);
    let bv = v8::Boolean::new(scope, on);
    let _ = el.set_private(scope, ak, bv.into());
}

pub(crate) fn cancel_smooth_scroll(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) {
    let pk = smooth_gen_key(scope);
    if el
        .get_private(scope, pk)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0)
        != 0
    {
        let _ = bump_smooth_gen(scope, el);
    }
    set_smooth_active(scope, el, false);
    promises::clear_smooth_target(scope, el);
    promises::settle_smooth_resolvers(scope, el, true);
}

pub(super) fn should_smooth_scroll(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    scroller: Local<'_, v8::Object>,
    behavior: &str,
) -> bool {
    match behavior {
        "smooth" => true,
        "instant" => false,
        _ => {
            // CSSOM View: viewport `scroll-behavior` comes ONLY from the root
            // `<html>` element (never propagated from `<body>`).
            let styled_el = if is_viewport_root(scope, scroller) {
                get_prop(scope, scroller, "ownerDocument")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .or_else(|| {
                        get_prop(scope, global, "document")
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    })
                    .and_then(|d| get_prop(scope, d, "documentElement"))
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .unwrap_or(scroller)
            } else {
                scroller
            };
            promises::has_smooth_scroll_behavior_elem(scope, global, styled_el)
        }
    }
}

fn clamp_scroll_target<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    scroller: Local<'s, v8::Object>,
    is_vp: bool,
    axis_x: bool,
    raw: f64,
) -> f64 {
    if is_negative_scroll_axis(scope, global, scroller, axis_x) {
        let mx = scroll_max(scope, global, scroller, is_vp, axis_x).unwrap_or(0.0);
        if raw.is_finite() && raw < 0.0 {
            raw.max(-mx)
        } else {
            0.0
        }
    } else {
        let mut nv = if raw.is_finite() && raw > 0.0 {
            raw
        } else {
            0.0
        };
        if let Some(mx) = scroll_max(scope, global, scroller, is_vp, axis_x) {
            nv = nv.min(mx);
        }
        nv
    }
}

fn dispatch_scroll_event_only(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    ev_name: &str,
) {
    let Some(ev_ctor) =
        get_prop(scope, global, "Event").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let is_root = is_viewport_root(scope, el);
    let target = if is_root {
        get_prop(scope, el, "ownerDocument")
            .filter(|v| v.is_object() && !v.is_null())
            .or_else(|| get_prop(scope, global, "document"))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .unwrap_or(el)
    } else {
        el
    };
    v8::tc_scope!(let tc, scope);
    let init = v8::Object::new(tc);
    set_bool(tc, init, "bubbles", is_root);
    let nm = v8_str(tc, ev_name);
    if let Some(ev) = ev_ctor.new_instance(tc, &[nm.into(), init.into()]) {
        let _ = call_method(tc, target, "dispatchEvent", &[ev.into()]);
    }
}

#[allow(clippy::too_many_arguments)]
fn schedule_smooth_scroll(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    scroller: Local<'_, v8::Object>,
    sx: f64,
    sy: f64,
    tx: f64,
    ty: f64,
    step: u32,
    gen_id: i32,
) {
    let st = v8::Array::new(scope, 7);
    st.set_index(scope, 0, scroller.into());
    st.set_index(scope, 1, v8::Number::new(scope, sx).into());
    st.set_index(scope, 2, v8::Number::new(scope, sy).into());
    st.set_index(scope, 3, v8::Number::new(scope, tx).into());
    st.set_index(scope, 4, v8::Number::new(scope, ty).into());
    st.set_index(scope, 5, v8::Integer::new_from_unsigned(scope, step).into());
    st.set_index(scope, 6, v8::Integer::new(scope, gen_id).into());
    if let Some(cb) = v8::Function::builder_raw(cb_smooth_scroll_tick)
        .data(st.into())
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope)
    {
        if call_global(scope, global, "requestAnimationFrame", &[cb.into()]).is_none() {
            let ms = v8::Integer::new(scope, 16);
            let _ = call_global(scope, global, "setTimeout", &[cb.into(), ms.into()]);
        }
    }
}

pub(super) unsafe extern "C" fn cb_smooth_scroll_tick(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(st) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let Some(scroller) = st
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let gen_id = st
        .get_index(scope, 6)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let pk = smooth_gen_key(scope);
    let cur_gen = scroller
        .get_private(scope, pk)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if cur_gen != gen_id {
        return;
    }
    if promises::is_scroller_detached(scope, scroller) {
        set_smooth_active(scope, scroller, false);
        promises::clear_smooth_target(scope, scroller);
        promises::settle_smooth_resolvers(scope, scroller, true);
        return;
    }
    let sx = st
        .get_index(scope, 1)
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    let sy = st
        .get_index(scope, 2)
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    let tx = st
        .get_index(scope, 3)
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    let ty = st
        .get_index(scope, 4)
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    let step = st
        .get_index(scope, 5)
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    const FRACS: [f64; 3] = [0.35, 0.75, 1.0];
    let frac = FRACS.get(step as usize).copied().unwrap_or(1.0);
    let nx = if frac >= 1.0 {
        tx
    } else {
        sx + (tx - sx) * frac
    };
    let ny = if frac >= 1.0 {
        ty
    } else {
        sy + (ty - sy) * frac
    };
    let global = scope.get_current_context().global(scope);
    let t_bool = v8::Boolean::new(scope, true);
    def_own_hidden(scope, scroller, "_scrollSuppress", t_bool.into());
    set_num(scope, scroller, "scrollLeft", nx);
    set_num(scope, scroller, "scrollTop", ny);
    set_bool(scope, scroller, "_scrollSuppress", false);
    super::intersection_api::schedule_intersection_recheck(scope, global);
    dispatch_scroll_event_only(scope, global, scroller, "scroll");
    let post_gen = scroller
        .get_private(scope, pk)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if post_gen != gen_id {
        return;
    }
    if (step as usize) + 1 < FRACS.len() {
        schedule_smooth_scroll(scope, global, scroller, sx, sy, tx, ty, step + 1, gen_id);
    } else {
        set_smooth_active(scope, scroller, false);
        promises::clear_smooth_target(scope, scroller);
        dispatch_scroll_event_only(scope, global, scroller, "scrollend");
        promises::settle_smooth_resolvers(scope, scroller, false);
    }
}

fn snap_near_int(v: f64) -> f64 {
    let r = v.round();
    if (v - r).abs() <= 1e-3 {
        r
    } else {
        v
    }
}

pub(crate) fn perform_scroll_to_coords_ex<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'s, v8::Object>,
    left_num: Option<f64>,
    top_num: Option<f64>,
    behavior: &str,
    group_entry: Option<Local<'s, v8::Value>>,
) -> (Option<Local<'s, v8::Promise>>, (f64, f64), bool) {
    if left_num.is_none() && top_num.is_none() {
        // CSSOM View: a no-op scrollTo({}) / scrollBy({}) with neither axis
        // specified must not interrupt an ongoing smooth scroll.
        let p = if group_entry.is_none() {
            promises::make_resolved_scroll_promise(scope, false)
        } else {
            None
        };
        return (p, (0.0, 0.0), false);
    }
    let root = root_scroller(scope, global, this);
    let is_vp = is_viewport_root(scope, root);
    if !is_vp
        && (has_no_layout_box(scope, global, root)
            || is_explicitly_unscrollable_box(scope, global, root))
    {
        let p = if group_entry.is_none() {
            promises::make_resolved_scroll_promise(scope, false)
        } else {
            None
        };
        return (p, (0.0, 0.0), false);
    }
    let bl = get_prop(scope, root, "scrollLeft")
        .and_then(|v| v.number_value(scope))
        .filter(|n| !n.is_nan())
        .unwrap_or(0.0);
    let bt = get_prop(scope, root, "scrollTop")
        .and_then(|v| v.number_value(scope))
        .filter(|n| !n.is_nan())
        .unwrap_or(0.0);
    if should_smooth_scroll(scope, global, root, behavior) {
        let tx = snap_near_int(
            left_num
                .map(|lv| clamp_scroll_target(scope, global, root, is_vp, true, lv))
                .unwrap_or(bl),
        );
        let ty = snap_near_int(
            top_num
                .map(|tv| clamp_scroll_target(scope, global, root, is_vp, false, tv))
                .unwrap_or(bt),
        );
        if (tx - bl).abs() > 1e-6 || (ty - bt).abs() > 1e-6 {
            let same_ongoing = is_smooth_active(scope, root)
                && promises::matches_active_smooth_target(scope, root, tx, ty);
            if !same_ongoing {
                if is_smooth_active(scope, root) {
                    promises::settle_smooth_resolvers(scope, root, true);
                }
                let gen_id = bump_smooth_gen(scope, root);
                set_smooth_active(scope, root, true);
                promises::set_smooth_target(scope, root, tx, ty);
                schedule_smooth_scroll(scope, global, root, bl, bt, tx, ty, 0, gen_id);
            }
            if let Some(ge) = group_entry {
                promises::push_smooth_entry(scope, root, ge);
                return (None, (tx - bl, ty - bt), true);
            }
            if let Some((promise, res_fn)) = promises::new_deferred_promise(scope, global) {
                promises::push_smooth_entry(scope, root, res_fn.into());
                return (Some(promise), (tx - bl, ty - bt), true);
            }
            return (None, (tx - bl, ty - bt), true);
        } else if is_smooth_active(scope, root) {
            cancel_smooth_scroll(scope, root);
            let t_bool = v8::Boolean::new(scope, true);
            def_own_hidden(scope, root, "_scrollSuppress", t_bool.into());
            set_num(scope, root, "scrollLeft", tx);
            set_num(scope, root, "scrollTop", ty);
            set_bool(scope, root, "_scrollSuppress", false);
            dispatch_scroll_event_only(scope, global, root, "scrollend");
        }
        let p = if group_entry.is_none() {
            promises::make_resolved_scroll_promise(scope, false)
        } else {
            None
        };
        return (p, (0.0, 0.0), false);
    }
    let was_smooth = is_smooth_active(scope, root);
    cancel_smooth_scroll(scope, root);
    let t_bool = v8::Boolean::new(scope, true);
    def_own_hidden(scope, this, "_scrollSuppress", t_bool.into());
    if let Some(lv) = left_num {
        set_num(scope, this, "scrollLeft", snap_near_int(lv));
    }
    if let Some(tv) = top_num {
        set_num(scope, this, "scrollTop", snap_near_int(tv));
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
    } else if was_smooth {
        dispatch_scroll_event_only(scope, global, root, "scrollend");
    }
    let p = if group_entry.is_none() {
        promises::make_resolved_scroll_promise(scope, false)
    } else {
        None
    };
    (p, (0.0, 0.0), false)
}

pub(crate) fn perform_scroll_to_coords<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'s, v8::Object>,
    left_num: Option<f64>,
    top_num: Option<f64>,
    behavior: &str,
) -> Option<Local<'s, v8::Promise>> {
    perform_scroll_to_coords_ex(scope, global, this, left_num, top_num, behavior, None).0
}

/// CSSOM View §6.2 "Determine the scroll-into-view position" for one physical axis
/// (including oversized-element `nearest` alignment).
fn align_delta(e_start: f64, e_size: f64, c_start: f64, c_size: f64, align: &str) -> f64 {
    let e_end = e_start + e_size;
    let c_end = c_start + c_size;
    match align {
        "center" => e_start + e_size / 2.0 - (c_start + c_size / 2.0),
        "end" => e_end - c_end,
        "nearest" => {
            if (e_start <= c_start && e_end >= c_end) || (e_start >= c_start && e_end <= c_end) {
                0.0
            } else if (e_start < c_start && e_end < c_end && e_size > c_size)
                || (e_start > c_start && e_end > c_end && e_size <= c_size)
            {
                e_end - c_end
            } else {
                e_start - c_start
            }
        }
        _ => e_start - c_start,
    }
}

fn flip_align(a: &str) -> &str {
    match a {
        "start" => "end",
        "end" => "start",
        other => other,
    }
}

fn map_logical_to_physical<'a>(
    wm: &str,
    is_rtl: bool,
    block: &'a str,
    inline: &'a str,
) -> (&'a str, &'a str) {
    match wm {
        "vertical-rl" | "sideways-rl" => (
            flip_align(block),
            if is_rtl { flip_align(inline) } else { inline },
        ),
        "vertical-lr" => (block, if is_rtl { flip_align(inline) } else { inline }),
        "sideways-lr" => (block, if is_rtl { inline } else { flip_align(inline) }),
        _ => (if is_rtl { flip_align(inline) } else { inline }, block),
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

fn scroll_padding_len(raw: &str, basis: f64) -> f64 {
    let t = raw.trim();
    if t.is_empty() || t == "auto" {
        return 0.0;
    }
    if let Some(p) = t.strip_suffix('%') {
        return p
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|n| n.is_finite())
            .map(|n| (basis * n / 100.0).max(0.0))
            .unwrap_or(0.0);
    }
    super::intersection_geom::css_parse_px(t).max(0.0)
}

fn expand_4_sides(raw: &str) -> Option<[String; 4]> {
    let parts: Vec<&str> = raw.split_whitespace().collect();
    match parts.as_slice() {
        [a] => Some([
            (*a).to_string(),
            (*a).to_string(),
            (*a).to_string(),
            (*a).to_string(),
        ]),
        [tb, lr] => Some([
            (*tb).to_string(),
            (*lr).to_string(),
            (*tb).to_string(),
            (*lr).to_string(),
        ]),
        [t, lr, b] => Some([
            (*t).to_string(),
            (*lr).to_string(),
            (*b).to_string(),
            (*lr).to_string(),
        ]),
        [t, r, b, l] => Some([
            (*t).to_string(),
            (*r).to_string(),
            (*b).to_string(),
            (*l).to_string(),
        ]),
        _ => None,
    }
}

/// Reads `scroll-margin-*` / `scroll-padding-*` from `getComputedStyle`, falling
/// back to matching `document.styleSheets` rules when the cascade hasn't populated
/// scroll-snap box properties from stylesheet rules yet.
fn resolve_scroll_box_sides(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    base: &str,
    camel_sides: [&str; 4],
    kebab_sides: [&str; 4],
) -> [String; 4] {
    let mut vals: [String; 4] = Default::default();
    let mut any_non_default = false;
    if let Some(cs) = call_global(scope, global, "getComputedStyle", &[el.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        for i in 0..4 {
            let v = cs_str(scope, cs, camel_sides[i]);
            if !v.is_empty() && v != "0px" && v != "auto" {
                any_non_default = true;
            }
            vals[i] = v;
        }
    }
    if any_non_default {
        return vals;
    }
    // Fallback: scan matching CSSStyleRule declarations in document.styleSheets,
    // then inline style (higher precedence).
    let read_decl =
        |sc: &mut v8::PinScope<'_, '_>, decl: Local<'_, v8::Object>, out: &mut [String; 4]| {
            let gpv = |sc: &mut v8::PinScope<'_, '_>, k: &str| -> String {
                let ks = v8_str(sc, k);
                call_method(sc, decl, "getPropertyValue", &[ks.into()])
                    .map(|v| v.to_rust_string_lossy(sc).trim().to_string())
                    .unwrap_or_default()
            };
            let sh = gpv(sc, base);
            if !sh.is_empty() {
                if let Some(s4) = expand_4_sides(&sh) {
                    *out = s4;
                }
            }
            for i in 0..4 {
                let v = gpv(sc, kebab_sides[i]);
                if !v.is_empty() {
                    out[i] = v;
                }
            }
        };
    if let Some(sheets) = get_prop(scope, global, "document")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|d| get_prop(scope, d, "styleSheets"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let slen = get_prop(scope, sheets, "length")
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0)
            .min(64);
        for si in 0..slen {
            let Some(rules) = sheets
                .get_index(scope, si)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|sh| get_prop(scope, sh, "cssRules"))
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                continue;
            };
            let rlen = get_prop(scope, rules, "length")
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0)
                .min(256);
            for ri in 0..rlen {
                let Some(rule) = rules
                    .get_index(scope, ri)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                else {
                    continue;
                };
                let Some(sel) = get_prop(scope, rule, "selectorText").filter(|v| v.is_string())
                else {
                    continue;
                };
                let matched = {
                    v8::tc_scope!(let tc, scope);
                    call_method(tc, el, "matches", &[sel]).is_some_and(|v| v.boolean_value(tc))
                };
                if matched {
                    if let Some(st) = get_prop(scope, rule, "style")
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        read_decl(scope, st, &mut vals);
                    }
                }
            }
        }
    }
    if let Some(st) =
        get_prop(scope, el, "style").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        read_decl(scope, st, &mut vals);
    }
    vals
}

fn scroll_margin_sides(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> (f64, f64, f64, f64) {
    let s = resolve_scroll_box_sides(
        scope,
        global,
        el,
        "scroll-margin",
        [
            "scrollMarginTop",
            "scrollMarginRight",
            "scrollMarginBottom",
            "scrollMarginLeft",
        ],
        [
            "scroll-margin-top",
            "scroll-margin-right",
            "scroll-margin-bottom",
            "scroll-margin-left",
        ],
    );
    (
        super::intersection_geom::css_parse_px(&s[0]),
        super::intersection_geom::css_parse_px(&s[1]),
        super::intersection_geom::css_parse_px(&s[2]),
        super::intersection_geom::css_parse_px(&s[3]),
    )
}

fn scroll_padding_sides(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    cw: f64,
    ch: f64,
) -> (f64, f64, f64, f64) {
    let s = resolve_scroll_box_sides(
        scope,
        global,
        el,
        "scroll-padding",
        [
            "scrollPaddingTop",
            "scrollPaddingRight",
            "scrollPaddingBottom",
            "scrollPaddingLeft",
        ],
        [
            "scroll-padding-top",
            "scroll-padding-right",
            "scroll-padding-bottom",
            "scroll-padding-left",
        ],
    );
    (
        scroll_padding_len(&s[0], ch),
        scroll_padding_len(&s[1], cw),
        scroll_padding_len(&s[2], ch),
        scroll_padding_len(&s[3], cw),
    )
}

struct ScrollAlignCfg<'a> {
    is_root: bool,
    scrollport: (f64, f64, f64, f64),
    sm: (f64, f64, f64, f64),
    pending_shift: (f64, f64),
    block: &'a str,
    inline: &'a str,
    behavior: &'a str,
}

fn scroll_container_to_target<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    scroller: Local<'s, v8::Object>,
    target: Local<'_, v8::Object>,
    cfg: &ScrollAlignCfg<'_>,
    group_entry: Option<Local<'s, v8::Value>>,
) -> ((f64, f64), bool) {
    let ScrollAlignCfg {
        is_root,
        scrollport,
        sm,
        pending_shift,
        block,
        inline,
        behavior,
    } = *cfg;
    let Some((et_raw, el_raw, ew_raw, eh_raw)) = rect_quad(scope, target) else {
        return ((0.0, 0.0), false);
    };
    let et = et_raw - pending_shift.1 - sm.0;
    let el_l = el_raw - pending_shift.0 - sm.3;
    let ew = (ew_raw + sm.3 + sm.1).max(0.0);
    let eh = (eh_raw + sm.0 + sm.2).max(0.0);

    let (mut ct, mut cl, mut cw, mut ch) = scrollport;
    let (spt, spr, spb, spl) = scroll_padding_sides(scope, global, scroller, cw, ch);
    ct += spt;
    cl += spl;
    cw = (cw - spl - spr).max(0.0);
    ch = (ch - spt - spb).max(0.0);

    let (wm, is_rtl) = writing_mode_and_rtl(scope, global, scroller);
    let (horiz_align, vert_align) = map_logical_to_physical(&wm, is_rtl, block, inline);

    let cur_st = get_prop(scope, scroller, "scrollTop")
        .and_then(|v| v.number_value(scope))
        .filter(|n| n.is_finite())
        .unwrap_or(0.0);
    let next_st = if is_negative_scroll_axis(scope, global, scroller, false) {
        let max_y = scroll_max(scope, global, scroller, is_root, false).unwrap_or(0.0);
        let cur_phys = max_y + cur_st;
        let t0 = et - ct;
        let dt = align_delta(t0, eh, cur_phys, ch, vert_align);
        (dt != 0.0).then(|| (cur_st + dt).clamp(-max_y, 0.0))
    } else {
        let dt = align_delta(et, eh, ct, ch, vert_align);
        (dt != 0.0).then_some(cur_st + dt)
    };

    let cur_sl = get_prop(scope, scroller, "scrollLeft")
        .and_then(|v| v.number_value(scope))
        .filter(|n| n.is_finite())
        .unwrap_or(0.0);
    let next_sl = if is_negative_scroll_axis(scope, global, scroller, true) {
        let max_x = scroll_max(scope, global, scroller, is_root, true).unwrap_or(0.0);
        let cur_phys = max_x + cur_sl;
        let t0 = el_l - cl;
        let dl = align_delta(t0, ew, cur_phys, cw, horiz_align);
        (dl != 0.0).then(|| (cur_sl + dl).clamp(-max_x, 0.0))
    } else {
        let dl = align_delta(el_l, ew, cl, cw, horiz_align);
        (dl != 0.0).then_some(cur_sl + dl)
    };

    if next_sl.is_some() || next_st.is_some() {
        let (_, delta, started_smooth) = perform_scroll_to_coords_ex(
            scope,
            global,
            scroller,
            next_sl,
            next_st,
            behavior,
            group_entry,
        );
        return (delta, started_smooth);
    }
    ((0.0, 0.0), false)
}

pub(super) unsafe extern "C" fn cb_el_scroll_into_view(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if scope.is_execution_terminating() {
        return;
    }
    let this = args.this();
    let arg = args.get(0);
    let global = scope.get_current_context().global(scope);
    set_prop(scope, global, "__diting_click_target", this.into());

    let opts = (!arg.is_null() && arg.is_object())
        .then(|| Local::<v8::Object>::try_from(arg).ok())
        .flatten();
    let mut block = if arg.is_false() {
        "end".to_string()
    } else {
        "start".to_string()
    };
    let mut inline = "nearest".to_string();
    let mut container = "all".to_string();
    let mut behavior = "auto".to_string();
    if let Some(o) = opts {
        const PRE: &str = "Failed to execute 'scrollIntoView' on 'Element'";
        v8::tc_scope!(let tc, scope);
        for (prop, allowed, dst) in [
            (
                "behavior",
                &["auto", "instant", "smooth"][..],
                &mut behavior,
            ),
            (
                "block",
                &["start", "center", "end", "nearest"][..],
                &mut block,
            ),
            (
                "inline",
                &["start", "center", "end", "nearest"][..],
                &mut inline,
            ),
            ("container", &["all", "nearest"][..], &mut container),
        ] {
            let pk = v8_str(tc, prop);
            let Some(v) = o.get(tc, pk.into()) else {
                if let Some(exc) = tc.exception() {
                    tc.reset();
                    if let Some(p) = promises::make_rejected_promise(tc, exc) {
                        rv.set(p.into());
                    }
                }
                return;
            };
            if !v.is_undefined() {
                let Some(s) = v.to_string(tc) else {
                    if let Some(exc) = tc.exception() {
                        tc.reset();
                        if let Some(p) = promises::make_rejected_promise(tc, exc) {
                            rv.set(p.into());
                        }
                    }
                    return;
                };
                let val = s.to_rust_string_lossy(tc);
                if !allowed.contains(&val.as_str()) {
                    let msg = format!("{PRE}: Failed to read the '{prop}' property from 'ScrollIntoViewOptions': The provided value '{val}' is not a valid enum value.");
                    if let Some(p) = promises::make_type_error_rejected_promise(tc, &msg) {
                        rv.set(p.into());
                    }
                    return;
                }
                *dst = val;
            }
        }
    }

    if has_no_layout_box(scope, global, this) {
        if let Some(p) = promises::make_resolved_scroll_promise(scope, false) {
            rv.set(p.into());
        }
        return;
    }
    let owner_doc = get_prop(scope, this, "ownerDocument")
        .filter(|v| v.is_object() && !v.is_null())
        .or_else(|| get_prop(scope, global, "document"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let doc_root = owner_doc
        .and_then(|d| get_prop(scope, d, "documentElement"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let Some(root) = owner_doc
        .and_then(|d| {
            get_prop(scope, d, "scrollingElement")
                .filter(|v| v.is_object() && !v.is_null())
                .or_else(|| get_prop(scope, d, "documentElement"))
        })
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        if let Some(p) = promises::make_resolved_scroll_promise(scope, false) {
            rv.set(p.into());
        }
        return;
    };

    let Some((outer_promise, outer_res_fn)) = promises::new_deferred_promise(scope, global) else {
        return;
    };
    let grp_state = v8::Array::new(scope, 2);
    let z0 = v8::Integer::new(scope, 0);
    let fl0 = v8::Boolean::new(scope, false);
    grp_state.set_index(scope, 0, z0.into());
    grp_state.set_index(scope, 1, fl0.into());
    let grp_pair = v8::Array::new(scope, 2);
    grp_pair.set_index(scope, 0, outer_res_fn.into());
    grp_pair.set_index(scope, 1, grp_state.into());
    let mut smooth_count: i32 = 0;

    let sm = scroll_margin_sides(scope, global, this);
    let mut hit_fixed = false;
    let mut scrolled_nearest = false;
    let mut pending_shift = (0.0f64, 0.0f64);
    let mut cur = this;
    let mut steps = 0usize;
    loop {
        if steps >= 16_384 || ((steps & 0x3ff) == 0 && scope.is_execution_terminating()) {
            break;
        }
        steps += 1;
        let next_cb =
            promises::containing_block_step(scope, global, cur, doc_root, flat_tree_parent);
        let node = match next_cb {
            promises::ContainingBlock::Viewport => {
                hit_fixed = true;
                break;
            }
            promises::ContainingBlock::Root => break,
            promises::ContainingBlock::Element(anc) => anc,
        };
        if node.strict_equals(root.into()) {
            break;
        }
        if is_native_scroll_container(scope, global, node) && !is_viewport_root(scope, node) {
            if let Some((bt, bl, bw, bh)) = rect_quad(scope, node) {
                let (ct, cl, cw, ch) =
                    if let Some(g) = query_client_offset_geom(scope, global, node, false) {
                        (bt + g[0], bl + g[1], g[2], g[3])
                    } else {
                        (bt, bl, bw, bh)
                    };
                if cw > 0.0 || ch > 0.0 {
                    let cfg = ScrollAlignCfg {
                        is_root: false,
                        scrollport: (ct, cl, cw, ch),
                        sm,
                        pending_shift,
                        block: &block,
                        inline: &inline,
                        behavior: &behavior,
                    };
                    let (delta, started) = scroll_container_to_target(
                        scope,
                        global,
                        node,
                        this,
                        &cfg,
                        Some(grp_pair.into()),
                    );
                    if started {
                        smooth_count += 1;
                        pending_shift.0 += delta.0;
                        pending_shift.1 += delta.1;
                    }
                }
            }
            if container == "nearest" {
                scrolled_nearest = true;
                break;
            }
        }
        cur = node;
    }

    if !hit_fixed && !scrolled_nearest {
        let (vw, vh) = if is_iframe_doc_fast(scope, global, root) {
            if let Some(ivp) = call_global(scope, global, "_ditingIframeViewport", &[root.into()])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let iw = get_prop(scope, ivp, "w")
                    .and_then(|v| v.number_value(scope))
                    .filter(|v| v.is_finite() && *v > 0.0)
                    .unwrap_or(300.0);
                let ih = get_prop(scope, ivp, "h")
                    .and_then(|v| v.number_value(scope))
                    .filter(|v| v.is_finite() && *v > 0.0)
                    .unwrap_or(150.0);
                (iw, ih)
            } else {
                implicit_root_viewport(scope, global)
            }
        } else {
            implicit_root_viewport(scope, global)
        };
        let root_cfg = ScrollAlignCfg {
            is_root: true,
            scrollport: (0.0, 0.0, vw, vh),
            sm,
            pending_shift,
            block: &block,
            inline: &inline,
            behavior: &behavior,
        };
        let (_, started) =
            scroll_container_to_target(scope, global, root, this, &root_cfg, Some(grp_pair.into()));
        if started {
            smooth_count += 1;
        }
    }

    if smooth_count == 0 {
        promises::resolve_scroll_fn(scope, outer_res_fn, false);
    } else {
        let sc_v = v8::Integer::new(scope, smooth_count);
        grp_state.set_index(scope, 0, sc_v.into());
    }
    rv.set(outer_promise.into());
}

pub(super) unsafe extern "C" fn cb_el_scroll_to(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if scope.is_execution_terminating() {
        return;
    }
    let this = args.this();
    let (left_num, top_num, behavior) =
        match promises::eval_scroll_coords(scope, &args, "Element", "scrollTo") {
            Ok(v) => v,
            Err(exc) => {
                if let Some(e) = exc {
                    scope.throw_exception(e);
                }
                return;
            }
        };
    let global = scope.get_current_context().global(scope);
    if let Some(p) = perform_scroll_to_coords(scope, global, this, left_num, top_num, &behavior) {
        rv.set(p.into());
    }
}

pub(super) unsafe extern "C" fn cb_el_scroll_by(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if scope.is_execution_terminating() {
        return;
    }
    let this = args.this();
    let (dl, dt, behavior) = match promises::eval_scroll_coords(scope, &args, "Element", "scrollBy")
    {
        Ok(v) => v,
        Err(exc) => {
            if let Some(e) = exc {
                scope.throw_exception(e);
            }
            return;
        }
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
    let left_num = dl.map(|d| bl + d);
    let top_num = dt.map(|d| bt + d);
    if let Some(p) = perform_scroll_to_coords(scope, global, this, left_num, top_num, &behavior) {
        rv.set(p.into());
    }
}
