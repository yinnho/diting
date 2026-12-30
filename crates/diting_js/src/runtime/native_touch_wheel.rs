//! Native V8 wheel, touch, scroll-gesture, and tap-gesture synthesis (Wave L3).
//!
//! Replaces `CDP_INPUT_HELPERS` (`__diting_cdpWheel`, `__diting_cdpTouch`) and
//! `emulation_extra.rs` gesture JS with direct V8 C++ API calls.

use std::collections::BTreeMap;
use std::time::Duration;

use v8::Local;

use super::JsRuntime;
use super::native_interact::{dispatch_native_event, frame_scope_of, in_frame_scope, mark_trusted};
use super::native_mouse::{
    focus_text_entry_or_iframe, get_native_ctor, hit_target, is_disabled_form_ctrl,
    map_to_el_frame, press_active, retarget_if_inert,
};
use super::native_mouse_ev::{
    MouseEventCoords, build_pointer_or_mouse_ev, build_touch_obj, compute_screen_xy,
    dispatch_thumb_scroll_ev, make_touch_state_obj, read_active_touches, reproto_if_iframe,
};
use super::native_mouse_forms::listbox_select_touch_tap;
use super::subresource_boot::{
    call_method, get_bool, get_fn, get_obj, get_prop, get_str_opt, s_val, set_prop,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeTouchKind {
    Start,
    Move,
    End,
    Cancel,
}

#[derive(Clone, Copy, Debug)]
pub struct NativeTouchPoint {
    pub id: i64,
    pub x: f64,
    pub y: f64,
    pub radius_x: f64,
    pub radius_y: f64,
    pub rotation_angle: f64,
    pub force: f64,
}

fn is_scrollable_el(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    cur: Local<'_, v8::Object>,
    in_iframe: bool,
) -> bool {
    let nt = get_prop(scope, cur, "nodeType")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if nt != 1 {
        return false;
    }
    let ln = get_str_opt(scope, cur, "localName").unwrap_or_default();
    if ln == "html" || ln == "body" {
        return false;
    }
    if let Some(isc) = diting_webidl::global_priv_get(scope, global, b"diting#g:isScrollContainer")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let mut a2 = String::new();
        if in_iframe && let Some(ivp_fn) = get_fn(scope, global, "_ditingIframeViewport") {
            v8::tc_scope!(let tc, scope);
            if let Some(ivp) = ivp_fn
                .call(tc, global.into(), &[cur.into()])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                && let Some(arg) = get_str_opt(tc, ivp, "arg")
            {
                a2 = arg;
            }
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
            }
        }
        v8::tc_scope!(let tc, scope);
        let a2_v = s_val(tc, &a2);
        let ok = isc
            .call(tc, global.into(), &[cur.into(), a2_v.into()])
            .is_some_and(|v| v.boolean_value(tc));
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
        } else if ok {
            return true;
        }
    }
    if let Some(st) = get_obj(scope, cur, "style") {
        let ov = get_str_opt(scope, st, "overflow")
            .filter(|s| !s.is_empty())
            .or_else(|| get_str_opt(scope, st, "overflowY").filter(|s| !s.is_empty()))
            .or_else(|| get_str_opt(scope, st, "overflowX").filter(|s| !s.is_empty()))
            .unwrap_or_default();
        if ov == "auto" || ov == "scroll" {
            return true;
        }
    }
    if !in_iframe && let Some(gcs) = get_fn(scope, global, "getComputedStyle") {
        v8::tc_scope!(let tc, scope);
        if let Some(cs) = gcs
            .call(tc, global.into(), &[cur.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let oy = get_str_opt(tc, cs, "overflowY").unwrap_or_default();
            let ox = get_str_opt(tc, cs, "overflowX").unwrap_or_default();
            if matches!(oy.as_str(), "auto" | "scroll") || matches!(ox.as_str(), "auto" | "scroll")
            {
                return true;
            }
        }
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
        }
    }
    false
}

pub(super) fn num_prop(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    key: &str,
) -> f64 {
    get_prop(scope, obj, key)
        .and_then(|v| v.number_value(scope))
        .filter(|v| v.is_finite())
        .unwrap_or(0.0)
}

fn delete_prop_str(scope: &mut v8::PinScope<'_, '_>, obj: Local<'_, v8::Object>, key: &str) {
    let k = s_val(scope, key);
    let _ = obj.delete(scope, k.into());
}

pub(super) fn wheel_computed_style_props(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    props: &[&str],
) -> Option<Vec<String>> {
    let win = get_obj(scope, el, "ownerDocument")
        .and_then(|d| get_obj(scope, d, "defaultView"))
        .unwrap_or_else(|| Local::new(scope, global));
    v8::tc_scope!(let tc, scope);
    let cs = call_method(tc, win, "getComputedStyle", &[el.into()])
        .or_else(|| {
            get_fn(tc, global, "getComputedStyle")
                .and_then(|f| f.call(tc, global.into(), &[el.into()]))
        })
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
        return None;
    }
    let cs = cs?;
    Some(
        props
            .iter()
            .map(|p| get_str_opt(tc, cs, p).unwrap_or_default())
            .collect(),
    )
}

pub(super) fn user_wheel_allows_axis(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    axis_x: bool,
) -> bool {
    let prop = if axis_x { "overflowX" } else { "overflowY" };
    if let Some(vals) = wheel_computed_style_props(scope, global, el, &[prop, "overflow"]) {
        let ov = if !vals[0].is_empty() {
            &vals[0]
        } else {
            &vals[1]
        };
        return matches!(ov.as_str(), "auto" | "scroll" | "overlay");
    }
    is_scrollable_el(scope, global, el, false)
}

fn overscroll_blocks_chain(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    axis_x: bool,
) -> bool {
    let prop = if axis_x {
        "overscrollBehaviorX"
    } else {
        "overscrollBehaviorY"
    };
    let Some(vals) = wheel_computed_style_props(scope, global, el, &[prop, "overscrollBehavior"])
    else {
        return false;
    };
    let ob = if !vals[0].is_empty() {
        &vals[0]
    } else {
        &vals[1]
    };
    matches!(ob.as_str(), "contain" | "none")
}

pub(super) fn remaining_room(cur: f64, max: f64, delta: f64) -> bool {
    if delta > 0.0 {
        cur < max - 0.5
    } else if delta < 0.0 {
        cur > 0.5
    } else {
        false
    }
}

pub(super) struct ScrollApplied<'s> {
    pub(super) el: Local<'s, v8::Object>,
    pub(super) is_root: bool,
    pub(super) scroll_left: f64,
    pub(super) scroll_top: f64,
}

/// Direction-aware scroll chaining across elements, shadow DOM hosts,
/// overscroll-behavior boundaries, and iframes into parent/main documents.
///
/// When `continuous_gesture` is `true` (touch drag `Move`), writes are wrapped
/// in `_scrollSuppress` and a synchronous `scroll` event is dispatched so
/// `scrollend` only fires on `End`/`Cancel`. When `false` (wheel /
/// `NativeInputOp::Scroll`), writes update `scrollLeft`/`scrollTop` and
/// `DomTree::scroll_gen` immediately while letting native `scroll` dispatch.
pub(super) fn apply_scroll_chain<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
    start_el: Local<'s, v8::Object>,
    dx: f64,
    dy: f64,
    continuous_gesture: bool,
) -> Option<ScrollApplied<'s>> {
    let mut rem_dx = if dx.is_finite() { dx } else { 0.0 };
    let mut rem_dy = if dy.is_finite() { dy } else { 0.0 };
    if rem_dx == 0.0 && rem_dy == 0.0 {
        return None;
    }
    let mut cur = Some(start_el);
    for _ in 0..512 {
        let Some(c) = cur else { break };
        if rem_dx == 0.0 && rem_dy == 0.0 {
            break;
        }
        let nt = get_prop(scope, c, "nodeType")
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(0);
        if nt == 9 {
            // Reached a Document (iframe or main). Try scrolling its viewport.
            let root = get_obj(scope, c, "scrollingElement")
                .or_else(|| get_obj(scope, c, "documentElement"));
            if let Some(r) = root {
                let is_main_doc = c.strict_equals(doc.into());
                let (can_x, can_y) = {
                    let root_ov = get_obj(scope, c, "documentElement").and_then(|el| {
                        wheel_computed_style_props(scope, global, el, &["overflowX", "overflowY"])
                    });
                    let body_ov = get_obj(scope, c, "body").and_then(|el| {
                        wheel_computed_style_props(
                            scope,
                            global,
                            el,
                            &["overflowX", "overflowY", "display"],
                        )
                    });
                    let use_body = root_ov
                        .as_ref()
                        .is_some_and(|rc| rc[0] == "visible" && rc[1] == "visible")
                        && body_ov
                            .as_ref()
                            .is_some_and(|bc| bc[2] != "none" && bc[2] != "contents");
                    let (ox, oy) = if use_body {
                        let b = body_ov.as_ref().unwrap();
                        (b[0].as_str(), b[1].as_str())
                    } else if let Some(r_ov) = root_ov.as_ref() {
                        (r_ov[0].as_str(), r_ov[1].as_str())
                    } else {
                        ("visible", "visible")
                    };
                    (
                        ox != "hidden" && ox != "clip",
                        oy != "hidden" && oy != "clip",
                    )
                };
                let cur_x = num_prop(scope, r, "scrollLeft");
                let cur_y = num_prop(scope, r, "scrollTop");
                let max_x = (num_prop(scope, r, "scrollWidth") - num_prop(scope, r, "clientWidth"))
                    .max(0.0);
                let max_y = (num_prop(scope, r, "scrollHeight")
                    - num_prop(scope, r, "clientHeight"))
                .max(0.0);
                let do_x = can_x && remaining_room(cur_x, max_x, rem_dx);
                let do_y = can_y && remaining_room(cur_y, max_y, rem_dy);
                if do_x || do_y {
                    if continuous_gesture {
                        let tv = v8::Boolean::new(scope, true);
                        let fv = v8::Boolean::new(scope, false);
                        set_prop(scope, r, "_scrollSuppress", tv.into());
                        if do_x {
                            let nx_v = v8::Number::new(scope, (cur_x + rem_dx).clamp(0.0, max_x));
                            set_prop(scope, r, "scrollLeft", nx_v.into());
                        }
                        if do_y {
                            let ny_v = v8::Number::new(scope, (cur_y + rem_dy).clamp(0.0, max_y));
                            set_prop(scope, r, "scrollTop", ny_v.into());
                        }
                        set_prop(scope, r, "_scrollSuppress", fv.into());
                    } else if is_main_doc {
                        let sx_v = v8::Number::new(scope, if do_x { rem_dx } else { 0.0 });
                        let sy_v = v8::Number::new(scope, if do_y { rem_dy } else { 0.0 });
                        let _ = call_method(scope, global, "scrollBy", &[sx_v.into(), sy_v.into()]);
                    } else {
                        if do_x {
                            let nx_v = v8::Number::new(scope, (cur_x + rem_dx).clamp(0.0, max_x));
                            set_prop(scope, r, "scrollLeft", nx_v.into());
                        }
                        if do_y {
                            let ny_v = v8::Number::new(scope, (cur_y + rem_dy).clamp(0.0, max_y));
                            set_prop(scope, r, "scrollTop", ny_v.into());
                        }
                    }
                    let after_x = num_prop(scope, r, "scrollLeft");
                    let after_y = num_prop(scope, r, "scrollTop");
                    if (after_x - cur_x).abs() > 1e-6 || (after_y - cur_y).abs() > 1e-6 {
                        if continuous_gesture {
                            dispatch_thumb_scroll_ev(scope, global, r, true, "scroll");
                        }
                        return Some(ScrollApplied {
                            el: r,
                            is_root: true,
                            scroll_left: after_x,
                            scroll_top: after_y,
                        });
                    }
                    break;
                }
                if overscroll_blocks_chain(scope, global, r, true) {
                    rem_dx = 0.0;
                }
                if overscroll_blocks_chain(scope, global, r, false) {
                    rem_dy = 0.0;
                }
            }
            // Chain out of an iframe into its enclosing parent element.
            if let Some(ife) =
                diting_webidl::get_iframe_el(scope, c).or_else(|| get_obj(scope, c, "_iframeEl"))
            {
                cur = get_obj(scope, ife, "parentNode");
                continue;
            }
            break;
        }
        if nt == 1 {
            let ln = get_str_opt(scope, c, "localName").unwrap_or_default();
            let is_doc_root =
                ln == "html" || ln == "body" || get_bool(scope, c, "_isIframeDocRoot");
            if !is_doc_root {
                let allow_x = rem_dx != 0.0 && user_wheel_allows_axis(scope, global, c, true);
                let allow_y = rem_dy != 0.0 && user_wheel_allows_axis(scope, global, c, false);
                if allow_x || allow_y {
                    let cur_x = num_prop(scope, c, "scrollLeft");
                    let cur_y = num_prop(scope, c, "scrollTop");
                    let max_x = (num_prop(scope, c, "scrollWidth")
                        - num_prop(scope, c, "clientWidth"))
                    .max(0.0);
                    let max_y = (num_prop(scope, c, "scrollHeight")
                        - num_prop(scope, c, "clientHeight"))
                    .max(0.0);
                    let do_x = allow_x && remaining_room(cur_x, max_x, rem_dx);
                    let do_y = allow_y && remaining_room(cur_y, max_y, rem_dy);
                    if do_x || do_y {
                        if continuous_gesture {
                            let tv = v8::Boolean::new(scope, true);
                            set_prop(scope, c, "_scrollSuppress", tv.into());
                        }
                        if do_x {
                            let nx_v = v8::Number::new(scope, (cur_x + rem_dx).clamp(0.0, max_x));
                            set_prop(scope, c, "scrollLeft", nx_v.into());
                        }
                        if do_y {
                            let ny_v = v8::Number::new(scope, (cur_y + rem_dy).clamp(0.0, max_y));
                            set_prop(scope, c, "scrollTop", ny_v.into());
                        }
                        if continuous_gesture {
                            let fv = v8::Boolean::new(scope, false);
                            set_prop(scope, c, "_scrollSuppress", fv.into());
                        }
                        let after_x = num_prop(scope, c, "scrollLeft");
                        let after_y = num_prop(scope, c, "scrollTop");
                        if (after_x - cur_x).abs() > 1e-6 || (after_y - cur_y).abs() > 1e-6 {
                            if continuous_gesture {
                                dispatch_thumb_scroll_ev(scope, global, c, false, "scroll");
                            }
                            return Some(ScrollApplied {
                                el: c,
                                is_root: false,
                                scroll_left: after_x,
                                scroll_top: after_y,
                            });
                        }
                        break;
                    }
                    if allow_x && overscroll_blocks_chain(scope, global, c, true) {
                        rem_dx = 0.0;
                    }
                    if allow_y && overscroll_blocks_chain(scope, global, c, false) {
                        rem_dy = 0.0;
                    }
                }
            }
            if ln == "html" || get_bool(scope, c, "_isIframeDocRoot") {
                cur = get_obj(scope, c, "ownerDocument");
                continue;
            }
        }
        cur = get_obj(scope, c, "parentNode").or_else(|| get_obj(scope, c, "host"));
    }
    None
}

fn next_touch_pointer_id(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) -> i64 {
    let next = diting_webidl::global_priv_get(scope, global, b"diting#g:nextTouchPtrId")
        .and_then(|v| v.integer_value(scope))
        .unwrap_or(2)
        .max(2);
    let inc = v8::Number::new(scope, (next + 1) as f64);
    diting_webidl::global_priv_set(scope, global, b"diting#g:nextTouchPtrId", inc.into());
    next
}

fn touch_boundary_chain<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    start: Local<'_, v8::Object>,
) -> Vec<Local<'s, v8::Object>> {
    let mut chain = Vec::new();
    let mut cur = Some(Local::new(scope, start));
    for _ in 0..64 {
        let Some(el) = cur else { break };
        let nt = get_prop(scope, el, "nodeType")
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(0);
        if nt != 1 && nt != 9 {
            break;
        }
        chain.push(el);
        if nt == 9 {
            break;
        }
        cur = get_obj(scope, el, "parentNode").or_else(|| get_obj(scope, el, "host"));
    }
    chain
}

fn touch_ptr_id(scope: &mut v8::PinScope<'_, '_>, st: Local<'_, v8::Object>) -> f64 {
    let p = num_prop(scope, st, "ptrId");
    if p >= 2.0 {
        p
    } else {
        num_prop(scope, st, "id")
    }
}

#[inline]
fn set_num(scope: &mut v8::PinScope<'_, '_>, obj: Local<'_, v8::Object>, key: &str, val: f64) {
    let nv = v8::Number::new(scope, val);
    set_prop(scope, obj, key, nv.into());
}

fn sync_touch_client_xy(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Object>,
    rx: f64,
    ry: f64,
) {
    let (cx, cy) = get_obj(scope, st, "target")
        .map(|t| map_to_el_frame(scope, global, t, rx, ry))
        .unwrap_or((rx, ry));
    set_num(scope, st, "cx", cx);
    set_num(scope, st, "cy", cy);
}

fn update_touch_metrics(
    scope: &mut v8::PinScope<'_, '_>,
    st: Local<'_, v8::Object>,
    pt: NativeTouchPoint,
    force: f64,
) {
    if pt.radius_x != 0.0 {
        set_num(scope, st, "rx", pt.radius_x);
    }
    if pt.radius_y != 0.0 {
        set_num(scope, st, "ry", pt.radius_y);
    }
    set_num(scope, st, "rot", pt.rotation_angle);
    set_num(scope, st, "f", force);
}

struct TouchPeSpec<'a> {
    name: &'a str,
    bubbles: bool,
    cancelable: bool,
    composed: bool,
    button: i32,
    buttons: i32,
    pid: f64,
    is_primary: bool,
    pressure: f64,
}

fn dispatch_touch_pointer_ev(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    pe_ctor: Local<'_, v8::Function>,
    pe_target: Local<'_, v8::Object>,
    sc: Local<'_, v8::Object>,
    spec: TouchPeSpec<'_>,
) {
    let kv = s_val(scope, spec.name);
    let init = v8::Object::new(scope);
    let (rx, ry) = (num_prop(scope, sc, "rootX"), num_prop(scope, sc, "rootY"));
    let screen = compute_screen_xy(scope, global, rx, ry);
    for (k, val) in [
        ("bubbles", spec.bubbles),
        ("cancelable", spec.cancelable),
        ("composed", spec.composed),
        ("isPrimary", spec.is_primary),
    ] {
        let bv = v8::Boolean::new(scope, val);
        set_prop(scope, init, k, bv.into());
    }
    set_prop(scope, init, "view", win.into());
    let pt_v = s_val(scope, "touch");
    set_prop(scope, init, "pointerType", pt_v.into());
    let (cx, cy) = (num_prop(scope, sc, "cx"), num_prop(scope, sc, "cy"));
    let (w, h) = (
        num_prop(scope, sc, "rx") * 2.0,
        num_prop(scope, sc, "ry") * 2.0,
    );
    for (k, val) in [
        ("clientX", cx),
        ("clientY", cy),
        ("screenX", screen.0),
        ("screenY", screen.1),
        ("pointerId", spec.pid),
        ("pressure", spec.pressure),
        ("width", w),
        ("height", h),
    ] {
        set_num(scope, init, k, val);
    }
    let btn_v = v8::Integer::new(scope, spec.button);
    let btns_v = v8::Integer::new(scope, spec.buttons);
    set_prop(scope, init, "button", btn_v.into());
    set_prop(scope, init, "buttons", btns_v.into());
    if let Some(ev) = pe_ctor.new_instance(scope, &[kv.into(), init.into()]) {
        let ev = mark_trusted(scope, global, ev);
        reproto_if_iframe(scope, global, win, ev);
        let _ = dispatch_native_event(scope, global, pe_target, ev);
    }
}

fn synthesize_touch_tap_click(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    down_target: Local<'_, v8::Object>,
    st: Local<'_, v8::Object>,
) {
    let rx = num_prop(scope, st, "rootX");
    let ry = num_prop(scope, st, "rootY");
    let pid = touch_ptr_id(scope, st);
    let up_target = hit_target(scope, global, rx, ry)
        .map(|(e, _, _)| retarget_if_inert(scope, global, e))
        .unwrap_or(down_target);
    let mut ct_opt = Some(down_target);
    while let Some(ct) = ct_opt {
        if ct.same_value(up_target.into())
            || call_method(scope, ct, "contains", &[up_target.into()])
                .is_some_and(|v| v.boolean_value(scope))
        {
            break;
        }
        ct_opt = get_obj(scope, ct, "parentElement");
    }
    let click_target = ct_opt.unwrap_or(down_target);
    let (cx, cy) = map_to_el_frame(scope, global, click_target, rx, ry);
    let screen = compute_screen_xy(scope, global, rx, ry);
    let coords = MouseEventCoords::new(cx, cy, screen, (0, 0));
    let fsc = frame_scope_of(scope, global, click_target);
    in_frame_scope(scope, global, fsc, |s, win| {
        if is_disabled_form_ctrl(s, global, click_target) {
            return;
        }
        focus_text_entry_or_iframe(s, global, click_target);
        if let Some(md) = build_pointer_or_mouse_ev(
            s,
            global,
            false,
            "mousedown",
            true,
            true,
            false,
            win,
            coords,
            0,
            1,
            1,
            0,
            None,
        ) {
            let _ = dispatch_native_event(s, global, click_target, md);
        }
        if let Some(mu) = build_pointer_or_mouse_ev(
            s, global, false, "mouseup", true, true, false, win, coords, 0, 0, 1, 0, None,
        ) {
            let _ = dispatch_native_event(s, global, click_target, mu);
        }
        let click_ev = get_native_ctor(s, global, "PointerEvent")
            .or_else(|| get_native_ctor(s, global, "MouseEvent"))
            .and_then(|ctor| {
                let kv = s_val(s, "click");
                let init = v8::Object::new(s);
                let tv = v8::Boolean::new(s, true);
                let zv = v8::Integer::new(s, 0);
                let one = v8::Integer::new(s, 1);
                for k in ["bubbles", "cancelable", "composed", "isPrimary"] {
                    set_prop(s, init, k, tv.into());
                }
                set_prop(s, init, "view", win.into());
                let pt_v = s_val(s, "touch");
                set_prop(s, init, "pointerType", pt_v.into());
                for (k, v) in [
                    ("clientX", cx),
                    ("clientY", cy),
                    ("screenX", screen.0),
                    ("screenY", screen.1),
                    ("pointerId", pid),
                ] {
                    set_num(s, init, k, v);
                }
                set_prop(s, init, "button", zv.into());
                set_prop(s, init, "buttons", zv.into());
                set_prop(s, init, "detail", one.into());
                ctor.new_instance(s, &[kv.into(), init.into()])
            });
        if let Some(click) = click_ev {
            let click = mark_trusted(s, global, click);
            reproto_if_iframe(s, global, win, click);
            if let Some(dt) =
                diting_webidl::global_priv_get(s, global, b"diting#g:dispatchTrustedClick")
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                let fv = v8::Boolean::new(s, false);
                let _ = dt.call(
                    s,
                    global.into(),
                    &[click_target.into(), click.into(), fv.into()],
                );
            } else {
                let _ = dispatch_native_event(s, global, click_target, click);
            }
        }
    });
}

fn handle_pinch_zoom_visual_viewport(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    kind: NativeTouchKind,
    all_list: &[Local<'_, v8::Object>],
) {
    match kind {
        NativeTouchKind::Start | NativeTouchKind::Move if all_list.len() == 2 => {
            let p1 = (
                num_prop(scope, all_list[0], "rootX"),
                num_prop(scope, all_list[0], "rootY"),
            );
            let p2 = (
                num_prop(scope, all_list[1], "rootX"),
                num_prop(scope, all_list[1], "rootY"),
            );
            diting_webidl::update_visual_viewport_pinch(
                scope,
                global,
                matches!(kind, NativeTouchKind::Start),
                p1,
                p2,
            );
        }
        NativeTouchKind::End | NativeTouchKind::Cancel if all_list.len() < 2 => {
            let u = v8::undefined(scope);
            diting_webidl::global_priv_set(scope, global, b"diting#s:pinch_base", u.into());
        }
        _ => {}
    }
}

impl JsRuntime {
    pub fn dispatch_wheel_native(
        &mut self,
        x: f64,
        y: f64,
        dx: f64,
        dy: f64,
        timeout: Duration,
    ) -> Result<(), String> {
        self.heal_before_entry();
        let token = self.arm_watchdog(timeout);
        self.runtime.with_active_scope(|scope| {
            v8::tc_scope!(let tc, scope);
            let global = tc.get_current_context().global(tc);
            let Some(doc) = get_obj(tc, global, "document") else {
                return;
            };
            // Wheel event transaction target latch (WPT wheel-event-transactions-*):
            // consecutive wheel events at the same cursor position within 450ms
            // keep targeting the initial hit element while it remains connected.
            let now_ms = get_obj(tc, global, "performance")
                .and_then(|p| call_method(tc, p, "now", &[]))
                .and_then(|v| v.number_value(tc))
                .unwrap_or(0.0);
            let latched = get_obj(tc, global, "__diting_wheel_txn").and_then(|txn| {
                let ts = get_prop(tc, txn, "ts").and_then(|v| v.number_value(tc))?;
                let ox = get_prop(tc, txn, "x").and_then(|v| v.number_value(tc))?;
                let oy = get_prop(tc, txn, "y").and_then(|v| v.number_value(tc))?;
                let t = get_obj(tc, txn, "target")?;
                if (now_ms - ts) <= 450.0
                    && (x - ox).abs() < 2.0
                    && (y - oy).abs() < 2.0
                    && get_bool(tc, t, "isConnected")
                {
                    // Invalidate transaction latch if the target lost its layout box
                    // (`display: none` / `display: contents`) or was moved in the DOM.
                    if let Some(disp) = wheel_computed_style_props(tc, global, t, &["display"])
                        && matches!(disp[0].as_str(), "none" | "contents")
                    {
                        return None;
                    }
                    let same_val = |a: Option<Local<'_, v8::Value>>,
                                    b: Option<Local<'_, v8::Value>>|
                     -> bool {
                        match (a, b) {
                            (Some(va), Some(vb)) => va.strict_equals(vb),
                            (None, None) => true,
                            _ => false,
                        }
                    };
                    if !same_val(get_prop(tc, txn, "parent"), get_prop(tc, t, "parentNode"))
                        || !same_val(
                            get_prop(tc, txn, "prev"),
                            get_prop(tc, t, "previousSibling"),
                        )
                        || !same_val(get_prop(tc, txn, "next"), get_prop(tc, t, "nextSibling"))
                    {
                        return None;
                    }
                    let (ex, ey) = map_to_el_frame(tc, global, t, x, y);
                    Some((t, ex, ey))
                } else {
                    None
                }
            });
            let (target, ex, ey) = if let Some(l) = latched {
                l
            } else {
                let hit = hit_target(tc, global, x, y);
                let Some(t) = hit
                    .map(|(e, _, _)| e)
                    .or_else(|| get_obj(tc, doc, "body"))
                    .or_else(|| get_obj(tc, doc, "documentElement"))
                else {
                    return;
                };
                let (hx, hy) = hit.map(|(_, hx, hy)| (hx, hy)).unwrap_or((x, y));
                (t, hx, hy)
            };
            let txn = v8::Object::new(tc);
            set_prop(tc, txn, "target", target.into());
            let ts_v = v8::Number::new(tc, now_ms);
            let xv = v8::Number::new(tc, x);
            let yv = v8::Number::new(tc, y);
            set_prop(tc, txn, "ts", ts_v.into());
            set_prop(tc, txn, "x", xv.into());
            set_prop(tc, txn, "y", yv.into());
            if let Some(pv) = get_prop(tc, target, "parentNode") {
                set_prop(tc, txn, "parent", pv);
            }
            if let Some(pv) = get_prop(tc, target, "previousSibling") {
                set_prop(tc, txn, "prev", pv);
            }
            if let Some(nv) = get_prop(tc, target, "nextSibling") {
                set_prop(tc, txn, "next", nv);
            }
            set_prop(tc, global, "__diting_wheel_txn", txn.into());

            let fsc = frame_scope_of(tc, global, target);
            let mut prevented = false;
            in_frame_scope(tc, global, fsc, |s, win| {
                let has_non_passive = |sc: &mut v8::PinScope<'_, '_>, ev_ty: &str| -> bool {
                    let Some(hf) = diting_webidl::global_priv_get(
                        sc,
                        global,
                        b"diting#g:hasNonPassiveListener",
                    )
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok()) else {
                        return true;
                    };
                    let tv = s_val(sc, ev_ty);
                    hf.call(sc, global.into(), &[target.into(), tv.into()])
                        .is_none_or(|v| v.boolean_value(sc))
                };
                if let Some(ctor) = get_native_ctor(s, global, "WheelEvent") {
                    let wheel_cancelable = has_non_passive(s, "wheel");
                    let kv = s_val(s, "wheel");
                    let init = v8::Object::new(s);
                    let tv = v8::Boolean::new(s, true);
                    let wc_v = v8::Boolean::new(s, wheel_cancelable);
                    let ex_v = v8::Number::new(s, ex);
                    let ey_v = v8::Number::new(s, ey);
                    let dx_v = v8::Number::new(s, dx);
                    let dy_v = v8::Number::new(s, dy);
                    set_prop(s, init, "bubbles", tv.into());
                    set_prop(s, init, "cancelable", wc_v.into());
                    set_prop(s, init, "composed", tv.into());
                    set_prop(s, init, "view", win.into());
                    set_prop(s, init, "clientX", ex_v.into());
                    set_prop(s, init, "clientY", ey_v.into());
                    set_prop(s, init, "deltaX", dx_v.into());
                    set_prop(s, init, "deltaY", dy_v.into());
                    if let Some(ev) = ctor.new_instance(s, &[kv.into(), init.into()]) {
                        let ev = mark_trusted(s, global, ev);
                        reproto_if_iframe(s, global, win, ev);
                        if !dispatch_native_event(s, global, target, ev) {
                            prevented = true;
                        }
                    }
                    // Legacy `mousewheel` event (UI Events): fires when `wheel`
                    // was not canceled, with `cancelable` governed by non-passive
                    // `mousewheel` listeners on the propagation path.
                    if !prevented {
                        let mw_cancelable = has_non_passive(s, "mousewheel");
                        let mwk = s_val(s, "mousewheel");
                        let mw_init = v8::Object::new(s);
                        let mwc_v = v8::Boolean::new(s, mw_cancelable);
                        let wd_x = -dx * 120.0;
                        let wd_y = -dy * 120.0;
                        let wd = if wd_y != 0.0 { wd_y } else { wd_x };
                        set_prop(s, mw_init, "bubbles", tv.into());
                        set_prop(s, mw_init, "cancelable", mwc_v.into());
                        set_prop(s, mw_init, "composed", tv.into());
                        set_prop(s, mw_init, "view", win.into());
                        set_prop(s, mw_init, "clientX", ex_v.into());
                        set_prop(s, mw_init, "clientY", ey_v.into());
                        set_prop(s, mw_init, "deltaX", dx_v.into());
                        set_prop(s, mw_init, "deltaY", dy_v.into());
                        if let Some(mwev) = ctor.new_instance(s, &[mwk.into(), mw_init.into()]) {
                            let wdx_v = v8::Number::new(s, wd_x);
                            let wdy_v = v8::Number::new(s, wd_y);
                            let wd_v = v8::Number::new(s, wd);
                            set_prop(s, mwev, "wheelDeltaX", wdx_v.into());
                            set_prop(s, mwev, "wheelDeltaY", wdy_v.into());
                            set_prop(s, mwev, "wheelDelta", wd_v.into());
                            let mwev = mark_trusted(s, global, mwev);
                            reproto_if_iframe(s, global, win, mwev);
                            if !dispatch_native_event(s, global, target, mwev) {
                                prevented = true;
                            }
                        }
                    }
                }
            });
            if prevented {
                return;
            }

            let _ = apply_scroll_chain(tc, global, doc, target, dx, dy, false);
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
            }
        });
        let fired = self.disarm_watchdog(token);
        if fired {
            return Err("wheel event timed out".to_string());
        }
        Ok(())
    }

    pub fn dispatch_touch_native(
        &mut self,
        kind: NativeTouchKind,
        points: &[NativeTouchPoint],
        timeout: Duration,
    ) -> Result<(), String> {
        self.heal_before_entry();
        let token = self.arm_watchdog(timeout);
        self.runtime.with_active_scope(|scope| {
            v8::tc_scope!(let tc, scope);
            let global = tc.get_current_context().global(tc);
            let Some(doc) = get_obj(tc, global, "document") else {
                return;
            };
            let active = match diting_webidl::global_priv_get(tc, global, b"diting#g:touchActive")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                Some(o) => o,
                None => {
                    let o = v8::Object::new(tc);
                    diting_webidl::global_priv_set(tc, global, b"diting#g:touchActive", o.into());
                    o
                }
            };
            let mut active_map = read_active_touches(tc, active);
            let fallback_el =
                get_obj(tc, doc, "body").or_else(|| get_obj(tc, doc, "documentElement"));
            let is_end = matches!(kind, NativeTouchKind::End | NativeTouchKind::Cancel);
            let mut changed: Vec<Local<'_, v8::Object>> = Vec::new();
            let mut remaining: Vec<Local<'_, v8::Object>> = Vec::new();

            match kind {
                NativeTouchKind::Start => {
                    for pt in points {
                        if let Some(&st) = active_map.get(&pt.id) {
                            set_num(tc, st, "rootX", pt.x);
                            set_num(tc, st, "rootY", pt.y);
                            sync_touch_client_xy(tc, global, st, pt.x, pt.y);
                            remaining.push(st);
                        } else {
                            if active_map.len() >= 64 {
                                continue;
                            }
                            let hit = hit_target(tc, global, pt.x, pt.y);
                            let Some(tgt) = hit.map(|(e, _, _)| e).or(fallback_el) else {
                                continue;
                            };
                            let (cx, cy) = map_to_el_frame(tc, global, tgt, pt.x, pt.y);
                            let st = make_touch_state_obj(tc, pt.id, tgt, pt.x, pt.y, cx, cy, *pt);
                            let pid_f = next_touch_pointer_id(tc, global) as f64;
                            set_num(tc, st, "ptrId", pid_f);
                            let is_prim = v8::Boolean::new(tc, active_map.is_empty());
                            set_prop(tc, st, "primary", is_prim.into());
                            set_prop(tc, active, &pt.id.to_string(), st.into());
                            active_map.insert(pt.id, st);
                            changed.push(st);
                        }
                    }
                    if changed.is_empty()
                        && !points.is_empty()
                        && let Some(&st) = active_map.get(&points[0].id)
                    {
                        changed.push(st);
                    }
                }
                NativeTouchKind::Move => {
                    let mut moved_ids = std::collections::HashSet::new();
                    for pt in points {
                        let (mut mid, mut sm) = (pt.id, active_map.get(&pt.id).copied());
                        if sm.is_none()
                            && let Some((&first_id, &first_st)) = active_map.iter().next()
                        {
                            mid = first_id;
                            sm = Some(first_st);
                        }
                        let st = match sm {
                            Some(s) => s,
                            None => {
                                if active_map.len() >= 64 {
                                    continue;
                                }
                                let hit = hit_target(tc, global, pt.x, pt.y);
                                let Some(tgt) = hit.map(|(e, _, _)| e).or(fallback_el) else {
                                    continue;
                                };
                                let s =
                                    make_touch_state_obj(tc, mid, tgt, pt.x, pt.y, pt.x, pt.y, *pt);
                                let pid_f = next_touch_pointer_id(tc, global) as f64;
                                set_num(tc, s, "ptrId", pid_f);
                                let is_prim = v8::Boolean::new(tc, active_map.is_empty());
                                set_prop(tc, s, "primary", is_prim.into());
                                set_prop(tc, active, &mid.to_string(), s.into());
                                active_map.insert(mid, s);
                                s
                            }
                        };
                        let (px, py) = (num_prop(tc, st, "rootX"), num_prop(tc, st, "rootY"));
                        set_num(tc, st, "lastX", px);
                        set_num(tc, st, "lastY", py);
                        set_num(tc, st, "rootX", pt.x);
                        set_num(tc, st, "rootY", pt.y);
                        let dist = (pt.x - num_prop(tc, st, "startX"))
                            .hypot(pt.y - num_prop(tc, st, "startY"));
                        let max_dist = num_prop(tc, st, "maxDist").max(dist);
                        set_num(tc, st, "maxDist", max_dist);
                        if max_dist >= 16.0 {
                            let tv = v8::Boolean::new(tc, true);
                            set_prop(tc, st, "moved", tv.into());
                            press_active(tc, global, None);
                        }
                        sync_touch_client_xy(tc, global, st, pt.x, pt.y);
                        update_touch_metrics(tc, st, *pt, pt.force);
                        moved_ids.insert(mid);
                        changed.push(st);
                    }
                    for (id, st) in &active_map {
                        if !moved_ids.contains(id) {
                            remaining.push(*st);
                        }
                    }
                }
                NativeTouchKind::End | NativeTouchKind::Cancel => {
                    if points.is_empty() {
                        for (id, st) in active_map {
                            let (rx, ry) = (num_prop(tc, st, "rootX"), num_prop(tc, st, "rootY"));
                            sync_touch_client_xy(tc, global, st, rx, ry);
                            set_num(tc, st, "f", 0.0);
                            changed.push(st);
                            delete_prop_str(tc, active, &id.to_string());
                        }
                    } else {
                        let mut listed: BTreeMap<i64, NativeTouchPoint> = BTreeMap::new();
                        for pt in points {
                            listed.insert(pt.id, *pt);
                        }
                        let omitted: Vec<i64> = active_map
                            .keys()
                            .copied()
                            .filter(|id| !listed.contains_key(id))
                            .collect();
                        let to_lift: std::collections::HashSet<i64> = if !omitted.is_empty() {
                            omitted.into_iter().collect()
                        } else {
                            active_map
                                .keys()
                                .copied()
                                .filter(|id| listed.contains_key(id))
                                .collect()
                        };
                        for (id, st) in active_map {
                            let lifted = to_lift.contains(&id);
                            if let Some(lp) = listed.get(&id) {
                                set_num(tc, st, "rootX", lp.x);
                                set_num(tc, st, "rootY", lp.y);
                                let f_val = if !lifted || lp.force > 0.0 {
                                    lp.force
                                } else {
                                    0.0
                                };
                                update_touch_metrics(tc, st, *lp, f_val);
                            } else if lifted {
                                set_num(tc, st, "f", 0.0);
                            }
                            let (rx, ry) = (num_prop(tc, st, "rootX"), num_prop(tc, st, "rootY"));
                            sync_touch_client_xy(tc, global, st, rx, ry);
                            if lifted {
                                changed.push(st);
                                delete_prop_str(tc, active, &id.to_string());
                            } else {
                                remaining.push(st);
                            }
                        }
                    }
                }
            }

            if changed.is_empty() {
                return;
            }
            let Some(raw_target) = get_obj(tc, changed[0], "target").or(fallback_el) else {
                return;
            };
            let target = retarget_if_inert(tc, global, raw_target);
            let target_is_doc =
                get_prop(tc, target, "nodeType").and_then(|v| v.int32_value(tc)) == Some(9);
            match kind {
                NativeTouchKind::Start if !target_is_doc => {
                    press_active(tc, global, Some(target));
                }
                NativeTouchKind::End | NativeTouchKind::Cancel => {
                    press_active(tc, global, None);
                    if matches!(kind, NativeTouchKind::Cancel) {
                        for st in &changed {
                            if get_bool(tc, *st, "scrolled")
                                && let Some(sel) = get_obj(tc, *st, "scrollEl")
                            {
                                let is_root = get_bool(tc, *st, "scrollIsRoot");
                                dispatch_thumb_scroll_ev(tc, global, sel, is_root, "scrollend");
                            }
                        }
                    }
                }
                _ => {}
            }
            let (t_name, ptr_name) = match kind {
                NativeTouchKind::Start => ("touchstart", "pointerdown"),
                NativeTouchKind::Move => ("touchmove", "pointermove"),
                NativeTouchKind::End => ("touchend", "pointerup"),
                NativeTouchKind::Cancel => ("touchcancel", "pointercancel"),
            };
            let all_list: Vec<Local<'_, v8::Object>> = if is_end {
                remaining
            } else {
                let mut v = remaining;
                v.extend_from_slice(&changed);
                v
            };
            let fsc = frame_scope_of(tc, global, target);
            let mut touch_not_canceled = true;
            in_frame_scope(tc, global, fsc, |s, win| {
                if let Some(pe_ctor) = get_native_ctor(s, global, "PointerEvent") {
                    for (idx, sc2) in changed.iter().enumerate() {
                        v8::tc_scope!(let itc, s);
                        let pid = touch_ptr_id(itc, *sc2);
                        let f_raw = num_prop(itc, *sc2, "f");
                        let pid_v = v8::Number::new(itc, pid);
                        let cap_el = if !matches!(kind, NativeTouchKind::Start) {
                            diting_webidl::global_priv_call(
                                itc,
                                global,
                                b"diting#g:pointerCaptureFor",
                                &[pid_v.into()],
                            )
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        } else {
                            None
                        };
                        let pe_target = cap_el.unwrap_or(target);
                        let is_primary = get_prop(itc, *sc2, "primary")
                            .map(|v| v.boolean_value(itc))
                            .unwrap_or(idx == 0);
                        let press = if is_end {
                            0.0
                        } else if f_raw != 0.0 {
                            f_raw
                        } else {
                            0.5
                        };
                        let btns = if is_end { 0 } else { 1 };
                        let btn = if matches!(kind, NativeTouchKind::Move) {
                            -1
                        } else {
                            0
                        };
                        let mk = |name, b, c, comp, button, buttons, pressure| TouchPeSpec {
                            name,
                            bubbles: b,
                            cancelable: c,
                            composed: comp,
                            button,
                            buttons,
                            pid,
                            is_primary,
                            pressure,
                        };
                        if matches!(kind, NativeTouchKind::Start) {
                            let ov = mk("pointerover", true, true, true, -1, btns, press);
                            dispatch_touch_pointer_ev(
                                itc, global, win, pe_ctor, pe_target, *sc2, ov,
                            );
                            for &el in touch_boundary_chain(itc, pe_target).iter().rev() {
                                let en = mk("pointerenter", false, false, false, -1, btns, press);
                                dispatch_touch_pointer_ev(itc, global, win, pe_ctor, el, *sc2, en);
                            }
                        }
                        let main_ev = mk(
                            ptr_name,
                            true,
                            !matches!(kind, NativeTouchKind::Cancel),
                            true,
                            btn,
                            btns,
                            press,
                        );
                        dispatch_touch_pointer_ev(
                            itc, global, win, pe_ctor, pe_target, *sc2, main_ev,
                        );
                        if is_end {
                            let out = mk("pointerout", true, true, true, -1, 0, 0.0);
                            dispatch_touch_pointer_ev(
                                itc, global, win, pe_ctor, pe_target, *sc2, out,
                            );
                            for &el in &touch_boundary_chain(itc, pe_target) {
                                let lv = mk("pointerleave", false, false, false, -1, 0, 0.0);
                                dispatch_touch_pointer_ev(itc, global, win, pe_ctor, el, *sc2, lv);
                            }
                        }
                        if idx == 0 {
                            let rx = num_prop(itc, *sc2, "rootX");
                            let ry = num_prop(itc, *sc2, "rootY");
                            let rxv = v8::Number::new(itc, rx);
                            let ryv = v8::Number::new(itc, ry);
                            match kind {
                                NativeTouchKind::Start => {
                                    let _ = diting_webidl::global_priv_call(
                                        itc,
                                        global,
                                        b"diting#g:lightDismissDown",
                                        &[pe_target.into(), rxv.into(), ryv.into()],
                                    );
                                }
                                NativeTouchKind::End => {
                                    let hc = v8::Boolean::new(itc, cap_el.is_some());
                                    let _ = diting_webidl::global_priv_call(
                                        itc,
                                        global,
                                        b"diting#g:lightDismissUp",
                                        &[pe_target.into(), rxv.into(), ryv.into(), hc.into()],
                                    );
                                }
                                _ => {}
                            }
                        }
                        if is_end && cap_el.is_some() {
                            let _ = diting_webidl::global_priv_call(
                                itc,
                                global,
                                b"diting#g:pointerCaptureRelease",
                                &[pid_v.into()],
                            );
                        }
                        if itc.has_caught() {
                            diting_runtime::tc_reset_safe!(itc);
                        }
                    }
                }
                let touches = v8::Array::new(s, all_list.len() as i32);
                for (i, st) in all_list.iter().enumerate() {
                    let t_obj = build_touch_obj(s, global, win, *st, target);
                    touches.set_index(s, i as u32, t_obj.into());
                }
                let changed_touches = v8::Array::new(s, changed.len() as i32);
                for (i, st) in changed.iter().enumerate() {
                    let t_obj = build_touch_obj(s, global, win, *st, target);
                    changed_touches.set_index(s, i as u32, t_obj.into());
                }
                let touch_cancelable = match kind {
                    NativeTouchKind::Start | NativeTouchKind::Move => {
                        match diting_webidl::global_priv_get(
                            s,
                            global,
                            b"diting#g:hasNonPassiveListener",
                        )
                        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                        {
                            Some(hf) => {
                                let tv = s_val(s, t_name);
                                hf.call(s, global.into(), &[target.into(), tv.into()])
                                    .is_none_or(|v| v.boolean_value(s))
                            }
                            None => true,
                        }
                    }
                    NativeTouchKind::End => true,
                    NativeTouchKind::Cancel => false,
                };
                let ev = {
                    v8::tc_scope!(let itc, s);
                    let built = get_native_ctor(itc, global, "TouchEvent").and_then(|ctor| {
                        let kv = s_val(itc, t_name);
                        let init = v8::Object::new(itc);
                        let tv = v8::Boolean::new(itc, true);
                        let cv = v8::Boolean::new(itc, touch_cancelable);
                        set_prop(itc, init, "bubbles", tv.into());
                        set_prop(itc, init, "cancelable", cv.into());
                        set_prop(itc, init, "composed", tv.into());
                        set_prop(itc, init, "view", win.into());
                        set_prop(itc, init, "touches", touches.into());
                        set_prop(itc, init, "targetTouches", touches.into());
                        set_prop(itc, init, "changedTouches", changed_touches.into());
                        ctor.new_instance(itc, &[kv.into(), init.into()])
                    });
                    if itc.has_caught() {
                        diting_runtime::tc_reset_safe!(itc);
                    }
                    built.or_else(|| {
                        let ctor = get_native_ctor(itc, global, "Event")?;
                        let kv = s_val(itc, t_name);
                        let init = v8::Object::new(itc);
                        let tv = v8::Boolean::new(itc, true);
                        let cv = v8::Boolean::new(itc, touch_cancelable);
                        set_prop(itc, init, "bubbles", tv.into());
                        set_prop(itc, init, "cancelable", cv.into());
                        let ev = ctor.new_instance(itc, &[kv.into(), init.into()])?;
                        let d_t = v8::PropertyDescriptor::new_from_value(touches.into());
                        let d_c = v8::PropertyDescriptor::new_from_value(changed_touches.into());
                        let k1 = s_val(itc, "touches");
                        let k2 = s_val(itc, "targetTouches");
                        let k3 = s_val(itc, "changedTouches");
                        let _ = ev.define_property(itc, k1.into(), &d_t);
                        let _ = ev.define_property(itc, k2.into(), &d_t);
                        let _ = ev.define_property(itc, k3.into(), &d_c);
                        Some(ev)
                    })
                };
                if let Some(ev) = ev {
                    let ev = mark_trusted(s, global, ev);
                    reproto_if_iframe(s, global, win, ev);
                    let not_canceled = dispatch_native_event(s, global, target, ev);
                    touch_not_canceled = not_canceled;
                    if matches!(kind, NativeTouchKind::Start) {
                        let sp_v = v8::Boolean::new(s, !not_canceled);
                        set_prop(s, changed[0], "startPrevented", sp_v.into());
                    }
                    if not_canceled {
                        handle_pinch_zoom_visual_viewport(s, global, kind, &all_list);
                    } else if is_end && all_list.len() < 2 {
                        let u = v8::undefined(s);
                        diting_webidl::global_priv_set(s, global, b"diting#s:pinch_base", u.into());
                    }
                    if not_canceled
                        && matches!(kind, NativeTouchKind::End)
                        && changed.len() == 1
                        && all_list.is_empty()
                    {
                        let st = changed[0];
                        let start_prev = get_bool(s, st, "startPrevented");
                        let moved = get_bool(s, st, "moved");
                        let scrolled = get_bool(s, st, "scrolled");
                        let rx = num_prop(s, st, "rootX");
                        let ry = num_prop(s, st, "rootY");
                        let sx = num_prop(s, st, "startX");
                        let sy = num_prop(s, st, "startY");
                        if !start_prev && !moved && !scrolled && (rx - sx).hypot(ry - sy) < 16.0 {
                            let cy = num_prop(s, st, "cy");
                            let _ = listbox_select_touch_tap(s, global, target, cy);
                        }
                    }
                }
            });
            match kind {
                NativeTouchKind::Move if all_list.len() == 1 => {
                    let st = changed[0];
                    let start_prev = get_bool(tc, st, "startPrevented");
                    let max_dist = num_prop(tc, st, "maxDist");
                    let scrolled = get_bool(tc, st, "scrolled");
                    if !start_prev && touch_not_canceled && (max_dist >= 8.0 || scrolled) {
                        let scroll_dx = num_prop(tc, st, "lastX") - num_prop(tc, st, "rootX");
                        let scroll_dy = num_prop(tc, st, "lastY") - num_prop(tc, st, "rootY");
                        let start_el = get_obj(tc, st, "scrollEl")
                            .or_else(|| get_obj(tc, st, "target"))
                            .unwrap_or(target);
                        if let Some(applied) = apply_scroll_chain(
                            tc, global, doc, start_el, scroll_dx, scroll_dy, true,
                        ) {
                            if let Some(prev_el) = get_obj(tc, st, "scrollEl")
                                && !prev_el.same_value(applied.el.into())
                            {
                                let prev_root = get_bool(tc, st, "scrollIsRoot");
                                dispatch_thumb_scroll_ev(
                                    tc,
                                    global,
                                    prev_el,
                                    prev_root,
                                    "scrollend",
                                );
                            }
                            let tv = v8::Boolean::new(tc, true);
                            let ir = v8::Boolean::new(tc, applied.is_root);
                            set_prop(tc, st, "scrollEl", applied.el.into());
                            set_prop(tc, st, "scrollIsRoot", ir.into());
                            set_prop(tc, st, "scrolled", tv.into());
                            set_prop(tc, st, "moved", tv.into());
                            press_active(tc, global, None);
                        }
                    }
                }
                NativeTouchKind::End => {
                    let st = changed[0];
                    let scrolled = get_bool(tc, st, "scrolled");
                    if scrolled {
                        if let Some(sel) = get_obj(tc, st, "scrollEl") {
                            let is_root = get_bool(tc, st, "scrollIsRoot");
                            dispatch_thumb_scroll_ev(tc, global, sel, is_root, "scrollend");
                        }
                    } else if touch_not_canceled
                        && !get_bool(tc, st, "startPrevented")
                        && !get_bool(tc, st, "moved")
                        && changed.len() == 1
                        && all_list.is_empty()
                    {
                        let rx = num_prop(tc, st, "rootX");
                        let ry = num_prop(tc, st, "rootY");
                        let sx = num_prop(tc, st, "startX");
                        let sy = num_prop(tc, st, "startY");
                        if (rx - sx).hypot(ry - sy) < 16.0 {
                            synthesize_touch_tap_click(tc, global, target, st);
                        }
                    }
                }
                _ => {}
            }
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
            }
        });
        let fired = self.disarm_watchdog(token);
        if fired {
            return Err("touch event timed out".to_string());
        }
        Ok(())
    }

    pub fn synthesize_scroll_gesture_native(
        &mut self,
        scroll_x: f64,
        scroll_y: f64,
        timeout: Duration,
    ) -> Result<(), String> {
        self.heal_before_entry();
        let token = self.arm_watchdog(timeout);
        self.runtime.with_active_scope(|scope| {
            v8::tc_scope!(let tc, scope);
            let global = tc.get_current_context().global(tc);
            if get_fn(tc, global, "scrollBy").is_some() {
                let sx = v8::Number::new(tc, scroll_x);
                let sy = v8::Number::new(tc, scroll_y);
                let _ = call_method(tc, global, "scrollBy", &[sx.into(), sy.into()]);
            } else {
                let cur_x = (num_prop(tc, global, "scrollX") + scroll_x).max(0.0);
                let cur_y = (num_prop(tc, global, "scrollY") + scroll_y).max(0.0);
                let nx = v8::Number::new(tc, cur_x);
                let ny = v8::Number::new(tc, cur_y);
                set_prop(tc, global, "scrollX", nx.into());
                set_prop(tc, global, "scrollY", ny.into());
            }
            if let Some(ctor) = get_native_ctor(tc, global, "Event") {
                let kv = s_val(tc, "scroll");
                if let Some(ev) = ctor.new_instance(tc, &[kv.into()]) {
                    let ev = mark_trusted(tc, global, ev);
                    let _ = dispatch_native_event(tc, global, global, ev);
                }
            }
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
            }
        });
        if self.disarm_watchdog(token) {
            return Err("touch gesture timed out".to_string());
        }
        Ok(())
    }

    pub fn synthesize_tap_gesture_native(
        &mut self,
        x: f64,
        y: f64,
        timeout: Duration,
    ) -> Result<(), String> {
        self.heal_before_entry();
        let token = self.arm_watchdog(timeout);
        self.runtime.with_active_scope(|scope| {
            v8::tc_scope!(let tc, scope);
            let global = tc.get_current_context().global(tc);
            let Some(doc) = get_obj(tc, global, "document") else {
                return;
            };
            let hit = hit_target(tc, global, x, y);
            let target = hit
                .map(|(e, _, _)| e)
                .or_else(|| get_obj(tc, doc, "body"))
                .or_else(|| get_obj(tc, doc, "documentElement"));
            let Some(target) = target else {
                return;
            };
            let (ex, ey) = hit.map(|(_, hx, hy)| (hx, hy)).unwrap_or((x, y));
            if let Some(ctor) = get_native_ctor(tc, global, "MouseEvent") {
                let kv = s_val(tc, "click");
                let init = v8::Object::new(tc);
                let tv = v8::Boolean::new(tc, true);
                let xv = v8::Number::new(tc, ex);
                let yv = v8::Number::new(tc, ey);
                set_prop(tc, init, "bubbles", tv.into());
                set_prop(tc, init, "cancelable", tv.into());
                set_prop(tc, init, "clientX", xv.into());
                set_prop(tc, init, "clientY", yv.into());
                if let Some(ev) = ctor.new_instance(tc, &[kv.into(), init.into()]) {
                    let ev = mark_trusted(tc, global, ev);
                    let _ = dispatch_native_event(tc, global, target, ev);
                }
            }
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
            }
        });
        if self.disarm_watchdog(token) {
            return Err("touch gesture timed out".to_string());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use diting_dom::parse_html;

    fn setup_rt(html: &str) -> JsRuntime {
        let dom = parse_html(html);
        let rt = JsRuntime::new();
        rt.set_dom(dom);
        rt.set_url("https://example.com/test");
        rt.set_title("F1 Test");
        rt
    }

    #[cfg(feature = "screenshot")]
    #[test]
    fn touch_pointer_spec_parity_force_button_monotonic_id_and_boundaries() {
        let mut rt = setup_rt(
            r#"<!doctype html><html><body style="margin:0">
                <div id="wrap" style="position:fixed;left:0;top:0;width:240px;height:240px">
                    <div id="box" style="position:fixed;left:20px;top:20px;width:160px;height:160px">tap</div>
                </div>
            </body></html>"#,
        );
        rt.evaluate(
            r#"
            (() => {
                window.__ev = [];
                window.__wrapBoundary = [];
                const wrap = document.getElementById('wrap');
                const box = document.getElementById('box');
                for (const t of [
                    'pointerover', 'pointerenter', 'pointerdown', 'pointermove',
                    'pointerup', 'pointercancel', 'pointerout', 'pointerleave',
                    'touchstart', 'touchmove', 'touchend', 'touchcancel', 'click'
                ]) {
                    box.addEventListener(t, (e) => {
                        const ct = e.changedTouches && e.changedTouches[0];
                        window.__ev.push({
                            type: e.type,
                            bubbles: e.bubbles,
                            button: typeof e.button === 'number' ? e.button : null,
                            buttons: typeof e.buttons === 'number' ? e.buttons : null,
                            pid: typeof e.pointerId === 'number' ? e.pointerId : null,
                            pressure: typeof e.pressure === 'number' ? e.pressure : null,
                            tid: ct ? ct.identifier : null,
                            force: ct ? ct.force : null,
                            rx: ct ? ct.radiusX : null,
                            ry: ct ? ct.radiusY : null,
                            rot: ct ? ct.rotationAngle : null,
                        });
                    });
                }
                for (const t of ['pointerover', 'pointerenter', 'pointerout', 'pointerleave']) {
                    wrap.addEventListener(t, (e) => {
                        window.__wrapBoundary.push({ type: e.type, targetId: e.target.id, phase: e.eventPhase });
                    });
                }
            })()
            "#,
        )
        .unwrap();

        let timeout = Duration::from_secs(5);
        // Gesture 1: Start -> Move -> End with explicit input id=1
        rt.dispatch_touch_native(
            NativeTouchKind::Start,
            &[NativeTouchPoint {
                id: 1,
                x: 60.0,
                y: 60.0,
                radius_x: 12.0,
                radius_y: 13.0,
                rotation_angle: 3.5,
                force: 0.55,
            }],
            timeout,
        )
        .unwrap();
        rt.dispatch_touch_native(
            NativeTouchKind::Move,
            &[NativeTouchPoint {
                id: 1,
                x: 64.0,
                y: 62.0,
                radius_x: 14.5,
                radius_y: 15.0,
                rotation_angle: 5.0,
                force: 0.85,
            }],
            timeout,
        )
        .unwrap();
        rt.dispatch_touch_native(
            NativeTouchKind::End,
            &[NativeTouchPoint {
                id: 1,
                x: 64.0,
                y: 62.0,
                radius_x: 13.2,
                radius_y: 13.8,
                rotation_angle: 4.2,
                force: 0.0,
            }],
            timeout,
        )
        .unwrap();

        // Gesture 2: Start -> Cancel with input id=0 (must receive next monotonic pointerId)
        rt.dispatch_touch_native(
            NativeTouchKind::Start,
            &[NativeTouchPoint {
                id: 0,
                x: 80.0,
                y: 80.0,
                radius_x: 12.0,
                radius_y: 12.0,
                rotation_angle: 1.0,
                force: 0.6,
            }],
            timeout,
        )
        .unwrap();
        rt.dispatch_touch_native(NativeTouchKind::Cancel, &[], timeout)
            .unwrap();

        let raw = rt
            .evaluate("JSON.stringify({ ev: window.__ev, wrap: window.__wrapBoundary })")
            .unwrap();
        let v: serde_json::Value = serde_json::from_str(raw.as_str().unwrap()).unwrap();
        let evs = v["ev"].as_array().unwrap();
        let types: Vec<&str> = evs.iter().map(|e| e["type"].as_str().unwrap()).collect();
        assert_eq!(
            types,
            vec![
                "pointerover",
                "pointerenter",
                "pointerdown",
                "touchstart",
                "pointermove",
                "touchmove",
                "pointerup",
                "pointerout",
                "pointerleave",
                "touchend",
                "click",
                "pointerover",
                "pointerenter",
                "pointerdown",
                "touchstart",
                "pointercancel",
                "pointerout",
                "pointerleave",
                "touchcancel",
            ],
            "unexpected touch+pointer boundary order: {v}"
        );

        // (a) touchend & touchcancel force === 0.0 and contact metrics updated
        let te = &evs[9];
        assert_eq!(te["force"].as_f64(), Some(0.0), "touchend force: {te}");
        assert_eq!(te["rx"].as_f64(), Some(13.2), "touchend radiusX: {te}");
        assert_eq!(te["ry"].as_f64(), Some(13.8), "touchend radiusY: {te}");
        assert_eq!(
            te["rot"].as_f64(),
            Some(4.2),
            "touchend rotationAngle: {te}"
        );
        assert_eq!(
            te["tid"].as_f64(),
            Some(1.0),
            "Touch.identifier stays input id: {te}"
        );
        let tc = &evs[18];
        assert_eq!(tc["force"].as_f64(), Some(0.0), "touchcancel force: {tc}");
        assert_eq!(
            tc["tid"].as_f64(),
            Some(0.0),
            "Touch.identifier stays 0: {tc}"
        );

        // (b) pointermove.button === -1, buttons === 1; pointerdown/up.button === 0
        assert_eq!(evs[2]["button"], serde_json::json!(0));
        assert_eq!(evs[2]["buttons"], serde_json::json!(1));
        assert_eq!(evs[4]["button"], serde_json::json!(-1));
        assert_eq!(evs[4]["buttons"], serde_json::json!(1));
        assert_eq!(evs[6]["button"], serde_json::json!(0));
        assert_eq!(evs[6]["buttons"], serde_json::json!(0));
        assert_eq!(evs[6]["pressure"].as_f64(), Some(0.0));

        // (c) Monotonic pointerId >= 2 across gestures
        let g1_pid = evs[2]["pid"].as_i64().unwrap();
        assert!(g1_pid >= 2, "touch pointerId must be >= 2, got {g1_pid}");
        for idx in [0, 1, 2, 4, 6, 7, 8, 10] {
            assert_eq!(
                evs[idx]["pid"].as_i64(),
                Some(g1_pid),
                "gesture 1 event {idx} must share pointerId {g1_pid}: {}",
                evs[idx]
            );
        }
        let g2_pid = evs[13]["pid"].as_i64().unwrap();
        assert!(
            g2_pid > g1_pid,
            "gesture 2 pointerId ({g2_pid}) must increment past gesture 1 ({g1_pid})"
        );
        for idx in [11, 12, 13, 15, 16, 17] {
            assert_eq!(evs[idx]["pid"].as_i64(), Some(g2_pid));
        }

        // (d) Boundary bubbles flags: over/out bubble, enter/leave do not bubble
        assert_eq!(evs[0]["bubbles"], serde_json::json!(true));
        assert_eq!(evs[1]["bubbles"], serde_json::json!(false));
        assert_eq!(evs[7]["bubbles"], serde_json::json!(true));
        assert_eq!(evs[8]["bubbles"], serde_json::json!(false));
    }

    #[cfg(feature = "screenshot")]
    #[tokio::test(flavor = "current_thread")]
    async fn xo_iframe_pointer_event_scroll_offset_and_is_trusted_realm_safety() {
        let mut rt = setup_rt(
            r#"<!doctype html><html><body style="margin:0;height:2000px;width:2000px"></body></html>"#,
        );
        rt.evaluate(
            r#"
            (() => {
                window.scrollTo(0, 400);
                const ifr = document.createElement('iframe');
                ifr.id = 'xo';
                ifr.setAttribute('sandbox', 'allow-scripts');
                ifr.style.cssText = 'position:fixed;left:10px;top:10px;width:220px;height:220px;border:0;';
                ifr.srcdoc = `<!doctype html><html><body style="margin:0;width:800px;height:800px">
                    <div id="pad" style="width:800px;height:800px"></div>
                    <script>
                        window.scrollTo(25, 110);
                        const pad = document.getElementById('pad');
                        const checkDesc = (ev) => {
                            const d = Object.getOwnPropertyDescriptor(ev, 'isTrusted');
                            let tamperThrew = false;
                            try {
                                Object.defineProperty(ev, 'isTrusted', { value: !ev.isTrusted });
                            } catch (err) {
                                tamperThrew = err instanceof TypeError;
                            }
                            return {
                                ownFn: Boolean(d && d.get instanceof Function && d.get.constructor === Function),
                                enumerable: Boolean(d && d.enumerable === true),
                                configurable: d ? d.configurable : null,
                                setUndef: Boolean(d && d.set === undefined),
                                trusted: ev.isTrusted,
                                tamperThrew,
                            };
                        };
                        const synPe = new PointerEvent('pointerdown', { clientX: 30, clientY: 40 });
                        const synEv = new Event('ping');
                        parent.postMessage({
                            kind: 'syn',
                            sx: window.scrollX,
                            sy: window.scrollY,
                            pageX: synPe.pageX,
                            pageY: synPe.pageY,
                            peDesc: checkDesc(synPe),
                            evDesc: checkDesc(synEv),
                        }, '*');
                        pad.addEventListener('pointerdown', (e) => {
                            parent.postMessage({
                                kind: 'native_pe',
                                clientX: e.clientX,
                                clientY: e.clientY,
                                pageX: e.pageX,
                                pageY: e.pageY,
                                desc: checkDesc(e),
                            }, '*');
                        });
                        pad.addEventListener('touchstart', (e) => {
                            parent.postMessage({
                                kind: 'native_te',
                                desc: checkDesc(e),
                            }, '*');
                        });
                    <\/script>
                </body></html>`;
                window.__msgs = [];
                window.addEventListener('message', (e) => window.__msgs.push(e.data));
                document.body.appendChild(ifr);
            })()
            "#,
        )
        .unwrap();
        rt.resolve_promises_until(|_| false, 80).await;

        let timeout = Duration::from_secs(5);
        rt.dispatch_touch_native(
            NativeTouchKind::Start,
            &[NativeTouchPoint {
                id: 0,
                x: 60.0,
                y: 70.0,
                radius_x: 12.0,
                radius_y: 12.0,
                rotation_angle: 0.0,
                force: 0.7,
            }],
            timeout,
        )
        .unwrap();
        rt.resolve_promises_until(|_| false, 80).await;

        let raw = rt
            .evaluate("JSON.stringify({ sopNull: document.getElementById('xo').contentDocument === null, msgs: window.__msgs })")
            .unwrap();
        let v: serde_json::Value = serde_json::from_str(raw.as_str().unwrap()).unwrap();
        assert_eq!(v["sopNull"], serde_json::json!(true));
        let msgs = v["msgs"].as_array().unwrap();

        let syn = msgs.iter().find(|m| m["kind"] == "syn").expect("syn msg");
        assert_eq!(syn["sx"].as_f64(), Some(25.0), "iframe scrollX: {syn}");
        assert_eq!(syn["sy"].as_f64(), Some(110.0), "iframe scrollY: {syn}");
        assert_eq!(
            syn["pageX"].as_f64(),
            Some(55.0),
            "syn PointerEvent.pageX: {syn}"
        );
        assert_eq!(
            syn["pageY"].as_f64(),
            Some(150.0),
            "syn PointerEvent.pageY: {syn}"
        );
        for k in ["peDesc", "evDesc"] {
            assert_eq!(
                syn[k]["ownFn"], true,
                "{k} getter must belong to child realm: {syn}"
            );
            assert_eq!(syn[k]["enumerable"], true, "{k} enumerable: {syn}");
            assert_eq!(syn[k]["configurable"], false, "{k} non-configurable: {syn}");
            assert_eq!(syn[k]["setUndef"], true, "{k} setter undefined: {syn}");
            assert_eq!(syn[k]["trusted"], false, "{k} untrusted: {syn}");
            assert_eq!(syn[k]["tamperThrew"], true, "{k} tamper-proof: {syn}");
        }

        let npe = msgs
            .iter()
            .find(|m| m["kind"] == "native_pe")
            .expect("native_pe msg");
        let cx = npe["clientX"].as_f64().unwrap();
        let cy = npe["clientY"].as_f64().unwrap();
        assert_eq!(
            npe["pageX"].as_f64(),
            Some(cx + 25.0),
            "native XO PointerEvent.pageX must use iframe scrollX: {npe}"
        );
        assert_eq!(
            npe["pageY"].as_f64(),
            Some(cy + 110.0),
            "native XO PointerEvent.pageY must use iframe scrollY: {npe}"
        );
        assert_eq!(
            npe["desc"]["ownFn"], true,
            "native_pe isTrusted own realm: {npe}"
        );
        assert_eq!(
            npe["desc"]["configurable"], false,
            "native_pe non-configurable: {npe}"
        );
        assert_eq!(npe["desc"]["trusted"], true, "native_pe trusted: {npe}");
        assert_eq!(
            npe["desc"]["tamperThrew"], true,
            "native_pe tamper-proof: {npe}"
        );

        let nte = msgs
            .iter()
            .find(|m| m["kind"] == "native_te")
            .expect("native_te msg");
        assert_eq!(
            nte["desc"]["ownFn"], true,
            "native_te isTrusted own realm: {nte}"
        );
        assert_eq!(
            nte["desc"]["configurable"], false,
            "native_te non-configurable: {nte}"
        );
        assert_eq!(nte["desc"]["trusted"], true, "native_te trusted: {nte}");
    }

    #[test]
    fn ontouchstart_viewport_and_touch_emulation_accessor_parity() {
        let mut rt = setup_rt("<!doctype html><html><body><div id='d'></div></body></html>");
        // Desktop baseline: absent everywhere including Element.prototype & div
        let desk = rt
            .evaluate(
                r#"
                JSON.stringify({
                    win: 'ontouchstart' in window,
                    doc: 'ontouchstart' in document,
                    htmlProto: 'ontouchstart' in HTMLElement.prototype,
                    elProto: 'ontouchstart' in Element.prototype,
                    div: 'ontouchstart' in document.createElement('div'),
                })
                "#,
            )
            .unwrap();
        let dv: serde_json::Value = serde_json::from_str(desk.as_str().unwrap()).unwrap();
        assert_eq!(
            dv,
            serde_json::json!({
                "win": false,
                "doc": false,
                "htmlProto": false,
                "elProto": false,
                "div": false,
            })
        );

        // Mobile viewport installs real GlobalEventHandlers accessors
        rt.set_viewport_emulation(390.0, 844.0, true, 2.0);
        let mob = rt
            .evaluate(
                r#"
                (() => {
                    const wd = Object.getOwnPropertyDescriptor(window, 'ontouchstart');
                    const dd = Object.getOwnPropertyDescriptor(Document.prototype, 'ontouchstart');
                    const ed = Object.getOwnPropertyDescriptor(Element.prototype, 'ontouchstart');
                    const fired = [];
                    const d = document.getElementById('d');
                    window.ontouchstart = () => fired.push('win');
                    document.ontouchstart = () => fired.push('doc');
                    d.ontouchstart = () => fired.push('div');
                    d.dispatchEvent(new Event('touchstart', { bubbles: true }));
                    return JSON.stringify({
                        winIn: 'ontouchstart' in window,
                        divIn: 'ontouchstart' in d,
                        winGetFn: Boolean(wd && typeof wd.get === 'function' && typeof wd.set === 'function'),
                        docGetFn: Boolean(dd && typeof dd.get === 'function' && typeof dd.set === 'function'),
                        elGetFn: Boolean(ed && typeof ed.get === 'function' && typeof ed.set === 'function'),
                        fired,
                    });
                })()
                "#,
            )
            .unwrap();
        let mv: serde_json::Value = serde_json::from_str(mob.as_str().unwrap()).unwrap();
        assert_eq!(mv["winIn"], true);
        assert_eq!(mv["divIn"], true);
        assert_eq!(mv["winGetFn"], true);
        assert_eq!(mv["docGetFn"], true);
        assert_eq!(mv["elGetFn"], true);
        assert_eq!(mv["fired"], serde_json::json!(["div", "doc", "win"]));

        // Back to desktop removes ontouchstart from all levels including Element.prototype
        rt.set_viewport_emulation(1280.0, 800.0, false, 1.0);
        assert_eq!(
            rt.evaluate(
                "'ontouchstart' in window || 'ontouchstart' in document || 'ontouchstart' in Element.prototype || 'ontouchstart' in document.createElement('div')"
            )
            .unwrap(),
            serde_json::json!(false)
        );

        // setTouch(true) also installs real working accessors; setTouch(false) removes them
        rt.set_touch_emulation(true, 5);
        let st_on = rt
            .evaluate(
                r#"
                (() => {
                    let hit = false;
                    window.ontouchstart = () => { hit = true; };
                    window.dispatchEvent(new Event('touchstart'));
                    const d = Object.getOwnPropertyDescriptor(window, 'ontouchstart');
                    return JSON.stringify({ hit, hasAcc: Boolean(d && typeof d.get === 'function') });
                })()
                "#,
            )
            .unwrap();
        let sv: serde_json::Value = serde_json::from_str(st_on.as_str().unwrap()).unwrap();
        assert_eq!(sv, serde_json::json!({ "hit": true, "hasAcc": true }));

        rt.set_touch_emulation(false, 0);
        assert_eq!(
            rt.evaluate(
                "'ontouchstart' in window || 'ontouchstart' in document.createElement('div')"
            )
            .unwrap(),
            serde_json::json!(false)
        );
    }

    #[test]
    fn chrome_load_times_and_csi_timestamps_are_anchored() {
        let mut rt = setup_rt("<!doctype html><html><body>ok</body></html>");
        let r1 = rt
            .evaluate("JSON.stringify({ lt: chrome.loadTimes(), csi: chrome.csi(), nav: performance.timing.navigationStart })")
            .unwrap();
        std::thread::sleep(Duration::from_millis(35));
        let r2 = rt
            .evaluate("JSON.stringify({ lt: chrome.loadTimes(), csi: chrome.csi() })")
            .unwrap();
        let v1: serde_json::Value = serde_json::from_str(r1.as_str().unwrap()).unwrap();
        let v2: serde_json::Value = serde_json::from_str(r2.as_str().unwrap()).unwrap();

        for k in [
            "requestTime",
            "startLoadTime",
            "commitLoadTime",
            "finishDocumentLoadTime",
            "finishLoadTime",
            "firstPaintTime",
        ] {
            assert_eq!(
                v1["lt"][k], v2["lt"][k],
                "chrome.loadTimes().{k} must stay anchored across calls"
            );
        }
        let nav = v1["nav"].as_f64().unwrap();
        let req_ms = v1["lt"]["requestTime"].as_f64().unwrap() * 1000.0;
        assert!(
            (req_ms - nav).abs() < 2.0,
            "requestTime ({req_ms}) must anchor to navigationStart ({nav})"
        );
        assert_eq!(v1["csi"]["startE"], v2["csi"]["startE"]);
        assert_eq!(v1["csi"]["onloadT"], v2["csi"]["onloadT"]);
        assert!(
            v2["csi"]["pageT"].as_f64().unwrap() > v1["csi"]["pageT"].as_f64().unwrap(),
            "chrome.csi().pageT must advance naturally: {} vs {}",
            v1["csi"]["pageT"],
            v2["csi"]["pageT"]
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn writable_stream_callable_proxy_and_bound_write_sink_no_crash() {
        let mut rt = setup_rt("<!doctype html><html><body></body></html>");
        let raw = rt
            .call_function_on_remote(
                r#"
                async () => {
                    const out = [];
                    const proxyWrite = new Proxy(function write(chunk) { out.push('p:' + chunk); }, {});
                    const ws1 = new WritableStream({ write: proxyWrite });
                    const w1 = ws1.getWriter();
                    await w1.write('a');
                    await w1.close();

                    const boundWrite = (function write(chunk) { out.push('b:' + chunk); }).bind(null);
                    const ws2 = new WritableStream({ write: boundWrite });
                    const w2 = ws2.getWriter();
                    await w2.write('b');
                    await w2.close();
                    return JSON.stringify(out);
                }
                "#,
                None,
                &[],
                true,
                true,
            )
            .await
            .unwrap();
        assert_eq!(
            raw.value.as_ref().and_then(|v| v.as_str()),
            Some(r#"["p:a","b:b"]"#)
        );
    }
}
