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
    MouseEventCoords, build_pointer_or_mouse_ev, compute_screen_xy, dispatch_thumb_scroll_ev,
    reproto_if_iframe,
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

#[allow(clippy::too_many_arguments)] // internal touch point geometry fields
fn make_touch_state_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    id: i64,
    target: Local<'_, v8::Object>,
    rx: f64,
    ry: f64,
    cx: f64,
    cy: f64,
    pt: NativeTouchPoint,
) -> Local<'s, v8::Object> {
    let o = v8::Object::new(scope);
    let id_v = v8::Number::new(scope, id as f64);
    let rx_v = v8::Number::new(scope, rx);
    let ry_v = v8::Number::new(scope, ry);
    let cx_v = v8::Number::new(scope, cx);
    let cy_v = v8::Number::new(scope, cy);
    let rad_x = v8::Number::new(scope, if pt.radius_x != 0.0 { pt.radius_x } else { 1.0 });
    let rad_y = v8::Number::new(scope, if pt.radius_y != 0.0 { pt.radius_y } else { 1.0 });
    let rot_v = v8::Number::new(scope, pt.rotation_angle);
    let f_v = v8::Number::new(scope, pt.force);
    set_prop(scope, o, "id", id_v.into());
    set_prop(scope, o, "target", target.into());
    set_prop(scope, o, "rootX", rx_v.into());
    set_prop(scope, o, "rootY", ry_v.into());
    set_prop(scope, o, "startX", rx_v.into());
    set_prop(scope, o, "startY", ry_v.into());
    set_prop(scope, o, "lastX", rx_v.into());
    set_prop(scope, o, "lastY", ry_v.into());
    let zero_v = v8::Number::new(scope, 0.0);
    let false_v = v8::Boolean::new(scope, false);
    let null_v = v8::null(scope);
    set_prop(scope, o, "maxDist", zero_v.into());
    set_prop(scope, o, "moved", false_v.into());
    set_prop(scope, o, "scrolled", false_v.into());
    set_prop(scope, o, "startPrevented", false_v.into());
    set_prop(scope, o, "scrollEl", null_v.into());
    set_prop(scope, o, "scrollIsRoot", false_v.into());
    set_prop(scope, o, "cx", cx_v.into());
    set_prop(scope, o, "cy", cy_v.into());
    set_prop(scope, o, "rx", rad_x.into());
    set_prop(scope, o, "ry", rad_y.into());
    set_prop(scope, o, "rot", rot_v.into());
    set_prop(scope, o, "f", f_v.into());
    o
}

fn read_active_touches<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    active: Local<'_, v8::Object>,
) -> BTreeMap<i64, Local<'s, v8::Object>> {
    let mut map = BTreeMap::new();
    let Some(keys) = active.get_own_property_names(scope, v8::GetPropertyNamesArgs::default())
    else {
        return map;
    };
    for i in 0..keys.length() {
        let Some(k) = keys.get_index(scope, i) else {
            continue;
        };
        let ks = k.to_rust_string_lossy(scope);
        let Ok(id) = ks.parse::<i64>() else {
            continue;
        };
        if let Some(v) = active
            .get(scope, k)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            map.insert(id, v);
        }
    }
    map
}

fn delete_prop_str(scope: &mut v8::PinScope<'_, '_>, obj: Local<'_, v8::Object>, key: &str) {
    let k = s_val(scope, key);
    let _ = obj.delete(scope, k.into());
}

fn build_touch_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    st: Local<'_, v8::Object>,
    fallback_target: Local<'_, v8::Object>,
) -> Local<'s, v8::Object> {
    let t = get_obj(scope, st, "target").unwrap_or_else(|| Local::new(scope, fallback_target));
    let id = num_prop(scope, st, "id");
    let cx = num_prop(scope, st, "cx");
    let cy = num_prop(scope, st, "cy");
    let root_x = num_prop(scope, st, "rootX");
    let root_y = num_prop(scope, st, "rootY");
    let scroll_x = num_prop(scope, win, "scrollX");
    let scroll_y = num_prop(scope, win, "scrollY");
    let screen = compute_screen_xy(scope, global, root_x, root_y);
    let rx = num_prop(scope, st, "rx");
    let ry = num_prop(scope, st, "ry");
    let rot = num_prop(scope, st, "rot");
    let force = num_prop(scope, st, "f");

    let init = v8::Object::new(scope);
    let id_v = v8::Number::new(scope, id);
    let cx_v = v8::Number::new(scope, cx);
    let cy_v = v8::Number::new(scope, cy);
    let px_v = v8::Number::new(scope, cx + scroll_x);
    let py_v = v8::Number::new(scope, cy + scroll_y);
    let sx_v = v8::Number::new(scope, screen.0);
    let sy_v = v8::Number::new(scope, screen.1);
    let rx_v = v8::Number::new(scope, rx);
    let ry_v = v8::Number::new(scope, ry);
    let rot_v = v8::Number::new(scope, rot);
    let f_v = v8::Number::new(scope, force);
    set_prop(scope, init, "identifier", id_v.into());
    set_prop(scope, init, "target", t.into());
    set_prop(scope, init, "clientX", cx_v.into());
    set_prop(scope, init, "clientY", cy_v.into());
    set_prop(scope, init, "pageX", px_v.into());
    set_prop(scope, init, "pageY", py_v.into());
    set_prop(scope, init, "screenX", sx_v.into());
    set_prop(scope, init, "screenY", sy_v.into());
    set_prop(scope, init, "radiusX", rx_v.into());
    set_prop(scope, init, "radiusY", ry_v.into());
    set_prop(scope, init, "rotationAngle", rot_v.into());
    set_prop(scope, init, "force", f_v.into());

    if let Some(ctor) = get_native_ctor(scope, global, "Touch") {
        v8::tc_scope!(let tc, scope);
        if let Some(inst) = ctor.new_instance(tc, &[init.into()]) {
            reproto_if_iframe(tc, global, win, inst);
            return Local::new(tc, inst);
        }
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
        }
    }
    init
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

fn synthesize_touch_tap_click(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    down_target: Local<'_, v8::Object>,
    st: Local<'_, v8::Object>,
) {
    let rx = num_prop(scope, st, "rootX");
    let ry = num_prop(scope, st, "rootY");
    let pid = num_prop(scope, st, "id");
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
                let cx_v = v8::Number::new(s, cx);
                let cy_v = v8::Number::new(s, cy);
                let sx_v = v8::Number::new(s, screen.0);
                let sy_v = v8::Number::new(s, screen.1);
                let pid_v = v8::Number::new(s, pid);
                let pt_v = s_val(s, "touch");
                set_prop(s, init, "bubbles", tv.into());
                set_prop(s, init, "cancelable", tv.into());
                set_prop(s, init, "composed", tv.into());
                set_prop(s, init, "view", win.into());
                set_prop(s, init, "clientX", cx_v.into());
                set_prop(s, init, "clientY", cy_v.into());
                set_prop(s, init, "screenX", sx_v.into());
                set_prop(s, init, "screenY", sy_v.into());
                set_prop(s, init, "button", zv.into());
                set_prop(s, init, "buttons", zv.into());
                set_prop(s, init, "detail", one.into());
                set_prop(s, init, "pointerId", pid_v.into());
                set_prop(s, init, "pointerType", pt_v.into());
                set_prop(s, init, "isPrimary", tv.into());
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
                            let rx_v = v8::Number::new(tc, pt.x);
                            let ry_v = v8::Number::new(tc, pt.y);
                            set_prop(tc, st, "rootX", rx_v.into());
                            set_prop(tc, st, "rootY", ry_v.into());
                            let (cx, cy) = get_obj(tc, st, "target")
                                .map(|t| map_to_el_frame(tc, global, t, pt.x, pt.y))
                                .unwrap_or((pt.x, pt.y));
                            let cx_v = v8::Number::new(tc, cx);
                            let cy_v = v8::Number::new(tc, cy);
                            set_prop(tc, st, "cx", cx_v.into());
                            set_prop(tc, st, "cy", cy_v.into());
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
                                set_prop(tc, active, &mid.to_string(), s.into());
                                active_map.insert(mid, s);
                                s
                            }
                        };
                        let prev_x = num_prop(tc, st, "rootX");
                        let prev_y = num_prop(tc, st, "rootY");
                        let lx_v = v8::Number::new(tc, prev_x);
                        let ly_v = v8::Number::new(tc, prev_y);
                        set_prop(tc, st, "lastX", lx_v.into());
                        set_prop(tc, st, "lastY", ly_v.into());
                        let rx_v = v8::Number::new(tc, pt.x);
                        let ry_v = v8::Number::new(tc, pt.y);
                        set_prop(tc, st, "rootX", rx_v.into());
                        set_prop(tc, st, "rootY", ry_v.into());
                        let start_x = num_prop(tc, st, "startX");
                        let start_y = num_prop(tc, st, "startY");
                        let dist = (pt.x - start_x).hypot(pt.y - start_y);
                        let max_dist = num_prop(tc, st, "maxDist").max(dist);
                        let md_v = v8::Number::new(tc, max_dist);
                        set_prop(tc, st, "maxDist", md_v.into());
                        if max_dist >= 16.0 {
                            let tv = v8::Boolean::new(tc, true);
                            set_prop(tc, st, "moved", tv.into());
                            press_active(tc, global, None);
                        }
                        let (cx, cy) = get_obj(tc, st, "target")
                            .map(|t| map_to_el_frame(tc, global, t, pt.x, pt.y))
                            .unwrap_or((pt.x, pt.y));
                        let cx_v = v8::Number::new(tc, cx);
                        let cy_v = v8::Number::new(tc, cy);
                        set_prop(tc, st, "cx", cx_v.into());
                        set_prop(tc, st, "cy", cy_v.into());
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
                            let rx = num_prop(tc, st, "rootX");
                            let ry = num_prop(tc, st, "rootY");
                            let (cx, cy) = get_obj(tc, st, "target")
                                .map(|t| map_to_el_frame(tc, global, t, rx, ry))
                                .unwrap_or((rx, ry));
                            let cx_v = v8::Number::new(tc, cx);
                            let cy_v = v8::Number::new(tc, cy);
                            set_prop(tc, st, "cx", cx_v.into());
                            set_prop(tc, st, "cy", cy_v.into());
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
                            if let Some(lp) = listed.get(&id) {
                                let rx_v = v8::Number::new(tc, lp.x);
                                let ry_v = v8::Number::new(tc, lp.y);
                                set_prop(tc, st, "rootX", rx_v.into());
                                set_prop(tc, st, "rootY", ry_v.into());
                            }
                            let rx = num_prop(tc, st, "rootX");
                            let ry = num_prop(tc, st, "rootY");
                            let (cx, cy) = get_obj(tc, st, "target")
                                .map(|t| map_to_el_frame(tc, global, t, rx, ry))
                                .unwrap_or((rx, ry));
                            let cx_v = v8::Number::new(tc, cx);
                            let cy_v = v8::Number::new(tc, cy);
                            set_prop(tc, st, "cx", cx_v.into());
                            set_prop(tc, st, "cy", cy_v.into());
                            if to_lift.contains(&id) {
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
                        let kv = s_val(itc, ptr_name);
                        let init = v8::Object::new(itc);
                        let tv = v8::Boolean::new(itc, true);
                        let cx = num_prop(itc, *sc2, "cx");
                        let cy = num_prop(itc, *sc2, "cy");
                        let pid = num_prop(itc, *sc2, "id");
                        let f_raw = num_prop(itc, *sc2, "f");
                        let rx2 = num_prop(itc, *sc2, "rx") * 2.0;
                        let ry2 = num_prop(itc, *sc2, "ry") * 2.0;
                        let cx_v = v8::Number::new(itc, cx);
                        let cy_v = v8::Number::new(itc, cy);
                        let zero_v = v8::Integer::new(itc, 0);
                        let btns_v = v8::Integer::new(itc, if is_end { 0 } else { 1 });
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
                        let pt_v = s_val(itc, "touch");
                        let prim_v = v8::Boolean::new(itc, idx == 0);
                        let press_v = v8::Number::new(
                            itc,
                            if is_end {
                                0.0
                            } else if f_raw != 0.0 {
                                f_raw
                            } else {
                                0.5
                            },
                        );
                        let w_v = v8::Number::new(itc, rx2);
                        let h_v = v8::Number::new(itc, ry2);
                        let root_x = num_prop(itc, *sc2, "rootX");
                        let root_y = num_prop(itc, *sc2, "rootY");
                        let screen = compute_screen_xy(itc, global, root_x, root_y);
                        let sx_v = v8::Number::new(itc, screen.0);
                        let sy_v = v8::Number::new(itc, screen.1);
                        set_prop(itc, init, "bubbles", tv.into());
                        set_prop(itc, init, "cancelable", tv.into());
                        set_prop(itc, init, "composed", tv.into());
                        set_prop(itc, init, "view", win.into());
                        set_prop(itc, init, "clientX", cx_v.into());
                        set_prop(itc, init, "clientY", cy_v.into());
                        set_prop(itc, init, "screenX", sx_v.into());
                        set_prop(itc, init, "screenY", sy_v.into());
                        set_prop(itc, init, "button", zero_v.into());
                        set_prop(itc, init, "buttons", btns_v.into());
                        set_prop(itc, init, "pointerId", pid_v.into());
                        set_prop(itc, init, "pointerType", pt_v.into());
                        set_prop(itc, init, "isPrimary", prim_v.into());
                        set_prop(itc, init, "pressure", press_v.into());
                        set_prop(itc, init, "width", w_v.into());
                        set_prop(itc, init, "height", h_v.into());
                        if let Some(ev) = pe_ctor.new_instance(itc, &[kv.into(), init.into()]) {
                            let ev = mark_trusted(itc, global, ev);
                            reproto_if_iframe(itc, global, win, ev);
                            let _ = dispatch_native_event(itc, global, pe_target, ev);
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
