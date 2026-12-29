//! Pointer/mouse event construction and iframe-aware drag target resolution,
//! split from `native_mouse.rs` to keep the mouse dispatcher concise.

use v8::Local;

use super::native_interact::{dispatch_native_event, frame_scope_of, mark_trusted};
use super::native_mouse::{ancestor_iframes, get_native_ctor, map_to_el_frame};
use super::subresource_boot::{get_obj, get_prop, s_val, set_prop};

/// Screen-space coordinates and per-move deltas shared by `PointerEvent` and
/// `MouseEvent` instances dispatched for a single pointer action.
#[derive(Clone, Copy, Debug)]
pub(super) struct MouseEventCoords {
    pub(super) client_x: f64,
    pub(super) client_y: f64,
    pub(super) screen_x: f64,
    pub(super) screen_y: f64,
    pub(super) movement_x: i32,
    pub(super) movement_y: i32,
}

impl MouseEventCoords {
    pub(super) fn new(
        client_x: f64,
        client_y: f64,
        screen: (f64, f64),
        movement: (i32, i32),
    ) -> Self {
        Self {
            client_x,
            client_y,
            screen_x: screen.0,
            screen_y: screen.1,
            movement_x: movement.0,
            movement_y: movement.1,
        }
    }
}

/// Derive `screenX` / `screenY` from top-level viewport coordinates `(top_x, top_y)`
/// plus the top window's screen origin and chrome height (`outerHeight - innerHeight`).
pub(super) fn compute_screen_xy(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    top_x: f64,
    top_y: f64,
) -> (f64, f64) {
    let win_sx = get_prop(scope, global, "screenX")
        .and_then(|v| v.number_value(scope))
        .filter(|v| v.is_finite())
        .unwrap_or(0.0);
    let win_sy = get_prop(scope, global, "screenY")
        .and_then(|v| v.number_value(scope))
        .filter(|v| v.is_finite())
        .unwrap_or(0.0);
    let inner_h = get_prop(scope, global, "innerHeight")
        .and_then(|v| v.number_value(scope))
        .filter(|v| v.is_finite())
        .unwrap_or(0.0);
    let outer_h = get_prop(scope, global, "outerHeight")
        .and_then(|v| v.number_value(scope))
        .filter(|v| v.is_finite())
        .unwrap_or(inner_h);
    let chrome_y = (outer_h - inner_h).max(0.0);
    (win_sx + top_x, win_sy + chrome_y + top_y)
}

/// Update top-level pointer position and return `(movementX, movementY)`.
/// Only `mousemove` / `pointermove` carries a non-zero delta per UI Events spec.
pub(super) fn track_movement_xy(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    top_x: f64,
    top_y: f64,
    is_move: bool,
) -> (i32, i32) {
    let delta = if is_move {
        diting_webidl::global_priv_get(scope, global, b"diting#g:lastMouseXY")
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            .map(|arr| {
                let px = arr
                    .get_index(scope, 0)
                    .and_then(|v| v.number_value(scope))
                    .filter(|v| v.is_finite())
                    .unwrap_or(top_x);
                let py = arr
                    .get_index(scope, 1)
                    .and_then(|v| v.number_value(scope))
                    .filter(|v| v.is_finite())
                    .unwrap_or(top_y);
                (
                    (top_x.round() as i32).saturating_sub(px.round() as i32),
                    (top_y.round() as i32).saturating_sub(py.round() as i32),
                )
            })
            .unwrap_or((0, 0))
    } else {
        (0, 0)
    };
    let next = v8::Array::new(scope, 2);
    let nx = v8::Number::new(scope, top_x);
    let ny = v8::Number::new(scope, top_y);
    next.set_index(scope, 0, nx.into());
    next.set_index(scope, 1, ny.into());
    diting_webidl::global_priv_set(scope, global, b"diting#g:lastMouseXY", next.into());
    delta
}

/// Keep active drags that began inside an `<iframe>` routed to that iframe's
/// document even when the pointer drifts outside the iframe's bounding box
/// (matching Chromium's implicit iframe mouse capture while buttons are held).
pub(super) fn resolve_iframe_drag_target<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    hit: Option<(Local<'s, v8::Object>, f64, f64)>,
    top_x: f64,
    top_y: f64,
) -> Option<(Local<'s, v8::Object>, f64, f64)> {
    let md = get_obj(scope, global, "__diting_mouse_down")?;
    let down_target = get_obj(scope, md, "target")?;
    if !get_prop(scope, down_target, "isConnected").is_some_and(|v| !v.is_false()) {
        return hit;
    }
    if ancestor_iframes(scope, down_target).is_empty() {
        return hit;
    }
    let down_doc = get_obj(scope, down_target, "ownerDocument");
    let hit_same_doc = match (&hit, &down_doc) {
        (Some((he, _, _)), Some(dd)) => {
            he.same_value((*dd).into())
                || get_obj(scope, *he, "ownerDocument")
                    .is_some_and(|hd| hd.same_value((*dd).into()))
        }
        _ => false,
    };
    if hit_same_doc {
        return hit;
    }
    let (ix, iy) = map_to_el_frame(scope, global, down_target, top_x, top_y);
    Some((down_target, ix, iy))
}

/// Re-prototype a freshly created event object onto `win`'s realm-local mirror
/// prototype when `win` is an iframe window (`!win.same_value(global)`).
#[inline]
pub(super) fn reproto_if_iframe(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    ev: Local<'_, v8::Object>,
) {
    if !win.same_value(global.into()) {
        diting_webidl::reproto_host_obj_to_iframe(scope, global, win, ev);
        diting_webidl::sync_iframe_event_timestamp(scope, global, win, ev);
    }
}

/// Dispatch a scrollbar-thumb `scroll` or `scrollend` `Event`, re-prototyping
/// into the owning iframe realm when `el` belongs to a nested browsing context.
pub(super) fn dispatch_thumb_scroll_ev(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    is_root: bool,
    kind: &str,
) {
    let ev_t = if is_root {
        get_obj(scope, el, "ownerDocument").unwrap_or_else(|| Local::new(scope, el))
    } else {
        Local::new(scope, el)
    };
    if let Some(ctor) = get_native_ctor(scope, global, "Event") {
        let init = v8::Object::new(scope);
        let bub = v8::Boolean::new(scope, is_root);
        set_prop(scope, init, "bubbles", bub.into());
        let sn = s_val(scope, kind);
        if let Some(e) = ctor.new_instance(scope, &[sn.into(), init.into()]) {
            if let Some((_, win)) = frame_scope_of(scope, global, el) {
                reproto_if_iframe(scope, global, win, e);
            }
            let _ = dispatch_native_event(scope, global, ev_t, e);
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_pointer_or_mouse_ev<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    is_pointer: bool,
    kind: &str,
    bubbles: bool,
    cancelable: bool,
    composed: bool,
    win: Local<'_, v8::Object>,
    coords: MouseEventCoords,
    button: i16,
    buttons: u64,
    detail: u64,
    modifiers: u64,
    related: Option<Local<'_, v8::Object>>,
) -> Option<Local<'s, v8::Object>> {
    let ctor = get_native_ctor(
        scope,
        global,
        if is_pointer {
            "PointerEvent"
        } else {
            "MouseEvent"
        },
    )?;
    let init = v8::Object::new(scope);
    let b_v = v8::Boolean::new(scope, bubbles);
    let c_v = v8::Boolean::new(scope, cancelable);
    set_prop(scope, init, "bubbles", b_v.into());
    set_prop(scope, init, "cancelable", c_v.into());
    if composed {
        let comp_v = v8::Boolean::new(scope, true);
        set_prop(scope, init, "composed", comp_v.into());
    }
    set_prop(scope, init, "view", win.into());
    let xv = v8::Number::new(scope, coords.client_x);
    let yv = v8::Number::new(scope, coords.client_y);
    let sxv = v8::Number::new(scope, coords.screen_x);
    let syv = v8::Number::new(scope, coords.screen_y);
    let mxv = v8::Integer::new(scope, coords.movement_x);
    let myv = v8::Integer::new(scope, coords.movement_y);
    let btn_v = v8::Integer::new(scope, button as i32);
    let btns_v = v8::Integer::new(scope, buttons as i32);
    set_prop(scope, init, "clientX", xv.into());
    set_prop(scope, init, "clientY", yv.into());
    set_prop(scope, init, "screenX", sxv.into());
    set_prop(scope, init, "screenY", syv.into());
    set_prop(scope, init, "movementX", mxv.into());
    set_prop(scope, init, "movementY", myv.into());
    set_prop(scope, init, "button", btn_v.into());
    set_prop(scope, init, "buttons", btns_v.into());
    let alt_v = v8::Boolean::new(scope, modifiers & 1 != 0);
    let ctrl_v = v8::Boolean::new(scope, modifiers & 2 != 0);
    let meta_v = v8::Boolean::new(scope, modifiers & 4 != 0);
    let shift_v = v8::Boolean::new(scope, modifiers & 8 != 0);
    set_prop(scope, init, "altKey", alt_v.into());
    set_prop(scope, init, "ctrlKey", ctrl_v.into());
    set_prop(scope, init, "metaKey", meta_v.into());
    set_prop(scope, init, "shiftKey", shift_v.into());
    if is_pointer {
        let pid_v = v8::Integer::new(scope, 1);
        let ptype_v = s_val(scope, "mouse");
        let prim_v = v8::Boolean::new(scope, true);
        let press_v = v8::Number::new(scope, if buttons != 0 { 0.5 } else { 0.0 });
        let one_v = v8::Integer::new(scope, 1);
        set_prop(scope, init, "pointerId", pid_v.into());
        set_prop(scope, init, "pointerType", ptype_v.into());
        set_prop(scope, init, "isPrimary", prim_v.into());
        set_prop(scope, init, "pressure", press_v.into());
        set_prop(scope, init, "width", one_v.into());
        set_prop(scope, init, "height", one_v.into());
        if detail > 0 || matches!(kind, "click" | "auxclick" | "dblclick") {
            let det_v = v8::Integer::new(scope, detail as i32);
            set_prop(scope, init, "detail", det_v.into());
        }
    } else {
        let det_v = v8::Integer::new(scope, detail as i32);
        set_prop(scope, init, "detail", det_v.into());
    }
    if let Some(rt) = related {
        set_prop(scope, init, "relatedTarget", rt.into());
    }
    let kv = s_val(scope, kind);
    let ev = ctor.new_instance(scope, &[kv.into(), init.into()])?;
    let ev = mark_trusted(scope, global, ev);
    reproto_if_iframe(scope, global, win, ev);
    Some(ev)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn make_touch_state_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    id: i64,
    target: Local<'_, v8::Object>,
    rx: f64,
    ry: f64,
    cx: f64,
    cy: f64,
    pt: super::native_touch_wheel::NativeTouchPoint,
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

pub(super) fn read_active_touches<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    active: Local<'_, v8::Object>,
) -> std::collections::BTreeMap<i64, Local<'s, v8::Object>> {
    let mut map = std::collections::BTreeMap::new();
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

pub(super) fn build_touch_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    st: Local<'_, v8::Object>,
    fallback_target: Local<'_, v8::Object>,
) -> Local<'s, v8::Object> {
    use super::native_touch_wheel::num_prop;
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
