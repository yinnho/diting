//! Native V8 wheel, touch, scroll-gesture, and tap-gesture synthesis (Wave L3).
//!
//! Replaces `CDP_INPUT_HELPERS` (`__diting_cdpWheel`, `__diting_cdpTouch`) and
//! `emulation_extra.rs` gesture JS with direct V8 C++ API calls.

use std::collections::BTreeMap;
use std::time::Duration;

use v8::Local;

use super::native_interact::{frame_scope_of, in_frame_scope, mark_trusted};
use super::native_mouse::{get_native_ctor, hit_target, map_to_el_frame};
use super::subresource_boot::{
    call_method, get_bool, get_fn, get_obj, get_prop, get_str_opt, s_val, set_prop,
};
use super::JsRuntime;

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
        if in_iframe {
            if let Some(ivp_fn) = get_fn(scope, global, "_ditingIframeViewport") {
                v8::tc_scope!(let tc, scope);
                if let Some(ivp) = ivp_fn
                    .call(tc, global.into(), &[cur.into()])
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    if let Some(arg) = get_str_opt(tc, ivp, "arg") {
                        a2 = arg;
                    }
                }
                if tc.has_caught() {
                    tc.reset();
                }
            }
        }
        v8::tc_scope!(let tc, scope);
        let a2_v = s_val(tc, &a2);
        let ok = isc
            .call(tc, global.into(), &[cur.into(), a2_v.into()])
            .is_some_and(|v| v.boolean_value(tc));
        if tc.has_caught() {
            tc.reset();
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
    if !in_iframe {
        if let Some(gcs) = get_fn(scope, global, "getComputedStyle") {
            v8::tc_scope!(let tc, scope);
            if let Some(cs) = gcs
                .call(tc, global.into(), &[cur.into()])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let oy = get_str_opt(tc, cs, "overflowY").unwrap_or_default();
                let ox = get_str_opt(tc, cs, "overflowX").unwrap_or_default();
                if matches!(oy.as_str(), "auto" | "scroll")
                    || matches!(ox.as_str(), "auto" | "scroll")
                {
                    return true;
                }
            }
            if tc.has_caught() {
                tc.reset();
            }
        }
    }
    false
}

fn num_prop(scope: &mut v8::PinScope<'_, '_>, obj: Local<'_, v8::Object>, key: &str) -> f64 {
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
    st: Local<'_, v8::Object>,
    fallback_target: Local<'_, v8::Object>,
) -> Local<'s, v8::Object> {
    let t = get_obj(scope, st, "target").unwrap_or_else(|| Local::new(scope, fallback_target));
    let id = num_prop(scope, st, "id");
    let cx = num_prop(scope, st, "cx");
    let cy = num_prop(scope, st, "cy");
    let root_x = num_prop(scope, st, "rootX");
    let root_y = num_prop(scope, st, "rootY");
    let rx = num_prop(scope, st, "rx");
    let ry = num_prop(scope, st, "ry");
    let rot = num_prop(scope, st, "rot");
    let force = num_prop(scope, st, "f");

    let init = v8::Object::new(scope);
    let id_v = v8::Number::new(scope, id);
    let cx_v = v8::Number::new(scope, cx);
    let cy_v = v8::Number::new(scope, cy);
    let root_x_v = v8::Number::new(scope, root_x);
    let root_y_v = v8::Number::new(scope, root_y);
    let rx_v = v8::Number::new(scope, rx);
    let ry_v = v8::Number::new(scope, ry);
    let rot_v = v8::Number::new(scope, rot);
    let f_v = v8::Number::new(scope, force);
    set_prop(scope, init, "identifier", id_v.into());
    set_prop(scope, init, "target", t.into());
    set_prop(scope, init, "clientX", cx_v.into());
    set_prop(scope, init, "clientY", cy_v.into());
    set_prop(scope, init, "pageX", cx_v.into());
    set_prop(scope, init, "pageY", cy_v.into());
    set_prop(scope, init, "screenX", root_x_v.into());
    set_prop(scope, init, "screenY", root_y_v.into());
    set_prop(scope, init, "radiusX", rx_v.into());
    set_prop(scope, init, "radiusY", ry_v.into());
    set_prop(scope, init, "rotationAngle", rot_v.into());
    set_prop(scope, init, "force", f_v.into());

    if let Some(ctor) = get_native_ctor(scope, global, "Touch") {
        v8::tc_scope!(let tc, scope);
        if let Some(inst) = ctor.new_instance(tc, &[init.into()]) {
            return Local::new(tc, inst);
        }
        if tc.has_caught() {
            tc.reset();
        }
    }
    init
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
            let hit = hit_target(tc, global, x, y);
            let target = hit
                .map(|(e, _, _)| e)
                .or_else(|| get_obj(tc, doc, "body"))
                .or_else(|| get_obj(tc, doc, "documentElement"));
            let Some(target) = target else {
                return;
            };
            let (ex, ey) = hit.map(|(_, hx, hy)| (hx, hy)).unwrap_or((x, y));
            let fsc = frame_scope_of(tc, global, target);
            let in_iframe = fsc.is_some();

            let mut scroller: Option<Local<'_, v8::Object>> = None;
            let mut cur = Some(target);
            while let Some(c) = cur {
                let nt = get_prop(tc, c, "nodeType")
                    .and_then(|v| v.int32_value(tc))
                    .unwrap_or(0);
                if nt != 1 || get_bool(tc, c, "_isIframeDocRoot") {
                    break;
                }
                if is_scrollable_el(tc, global, c, in_iframe) {
                    let mx =
                        (num_prop(tc, c, "scrollWidth") - num_prop(tc, c, "clientWidth")).max(0.0);
                    let my = (num_prop(tc, c, "scrollHeight") - num_prop(tc, c, "clientHeight"))
                        .max(0.0);
                    if (dx != 0.0 && mx > 0.0) || (dy != 0.0 && my > 0.0) {
                        scroller = Some(c);
                        break;
                    }
                }
                cur = get_obj(tc, c, "parentNode");
            }
            let prev_sx = scroller
                .map(|s| num_prop(tc, s, "scrollLeft"))
                .unwrap_or(0.0);
            let prev_sy = scroller
                .map(|s| num_prop(tc, s, "scrollTop"))
                .unwrap_or(0.0);
            let prev_wx = num_prop(tc, global, "scrollX");
            let prev_wy = num_prop(tc, global, "scrollY");

            let mut prevented = false;
            in_frame_scope(tc, global, fsc, |s, win| {
                if let Some(ctor) = get_native_ctor(s, global, "WheelEvent") {
                    let kv = s_val(s, "wheel");
                    let init = v8::Object::new(s);
                    let tv = v8::Boolean::new(s, true);
                    let ex_v = v8::Number::new(s, ex);
                    let ey_v = v8::Number::new(s, ey);
                    let dx_v = v8::Number::new(s, dx);
                    let dy_v = v8::Number::new(s, dy);
                    set_prop(s, init, "bubbles", tv.into());
                    set_prop(s, init, "cancelable", tv.into());
                    set_prop(s, init, "view", win.into());
                    set_prop(s, init, "clientX", ex_v.into());
                    set_prop(s, init, "clientY", ey_v.into());
                    set_prop(s, init, "deltaX", dx_v.into());
                    set_prop(s, init, "deltaY", dy_v.into());
                    if let Some(ev) = ctor.new_instance(s, &[kv.into(), init.into()]) {
                        let ev = mark_trusted(s, global, ev);
                        if !call_method(s, target, "dispatchEvent", &[ev.into()])
                            .is_none_or(|v| v.boolean_value(s))
                        {
                            prevented = true;
                        }
                    }
                }
            });
            if prevented {
                return;
            }
            if let Some(sc) = scroller {
                if num_prop(tc, sc, "scrollLeft") == prev_sx
                    && num_prop(tc, sc, "scrollTop") == prev_sy
                {
                    let max_x = (num_prop(tc, sc, "scrollWidth") - num_prop(tc, sc, "clientWidth"))
                        .max(0.0);
                    let max_y = (num_prop(tc, sc, "scrollHeight")
                        - num_prop(tc, sc, "clientHeight"))
                    .max(0.0);
                    if dx != 0.0 && max_x > 0.0 {
                        let nx = v8::Number::new(tc, (prev_sx + dx).clamp(0.0, max_x));
                        set_prop(tc, sc, "scrollLeft", nx.into());
                    }
                    if dy != 0.0 && max_y > 0.0 {
                        let ny = v8::Number::new(tc, (prev_sy + dy).clamp(0.0, max_y));
                        set_prop(tc, sc, "scrollTop", ny.into());
                    }
                }
                return;
            }
            if !in_iframe
                && num_prop(tc, global, "scrollX") == prev_wx
                && num_prop(tc, global, "scrollY") == prev_wy
            {
                let gcs = get_fn(tc, global, "getComputedStyle");
                let root_cs = get_obj(tc, doc, "documentElement").and_then(|el| {
                    gcs.and_then(|f| f.call(tc, global.into(), &[el.into()]))
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                });
                let body_cs = get_obj(tc, doc, "body").and_then(|el| {
                    gcs.and_then(|f| f.call(tc, global.into(), &[el.into()]))
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                });
                let use_body = root_cs.is_some_and(|rc| {
                    get_str_opt(tc, rc, "overflowX").as_deref() == Some("visible")
                        && get_str_opt(tc, rc, "overflowY").as_deref() == Some("visible")
                }) && body_cs.is_some_and(|bc| {
                    let disp = get_str_opt(tc, bc, "display").unwrap_or_default();
                    disp != "none" && disp != "contents"
                });
                let src_cs = if use_body { body_cs } else { root_cs };
                let vp_ox = src_cs
                    .and_then(|c| get_str_opt(tc, c, "overflowX"))
                    .unwrap_or_else(|| "visible".to_string());
                let vp_oy = src_cs
                    .and_then(|c| get_str_opt(tc, c, "overflowY"))
                    .unwrap_or_else(|| "visible".to_string());
                let can_x = vp_ox != "hidden" && vp_ox != "clip";
                let can_y = vp_oy != "hidden" && vp_oy != "clip";
                if (can_x && dx != 0.0) || (can_y && dy != 0.0) {
                    let sx_v = v8::Number::new(tc, if can_x { dx } else { 0.0 });
                    let sy_v = v8::Number::new(tc, if can_y { dy } else { 0.0 });
                    let _ = call_method(tc, global, "scrollBy", &[sx_v.into(), sy_v.into()]);
                }
            }
            if tc.has_caught() {
                tc.reset();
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
                    if changed.is_empty() && !points.is_empty() {
                        if let Some(&st) = active_map.get(&points[0].id) {
                            changed.push(st);
                        }
                    }
                }
                NativeTouchKind::Move => {
                    let mut moved_ids = std::collections::HashSet::new();
                    for pt in points {
                        let (mut mid, mut sm) = (pt.id, active_map.get(&pt.id).copied());
                        if sm.is_none() {
                            if let Some((&first_id, &first_st)) = active_map.iter().next() {
                                mid = first_id;
                                sm = Some(first_st);
                            }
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
            let Some(target) = get_obj(tc, changed[0], "target").or(fallback_el) else {
                return;
            };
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
                        set_prop(itc, init, "bubbles", tv.into());
                        set_prop(itc, init, "cancelable", tv.into());
                        set_prop(itc, init, "composed", tv.into());
                        set_prop(itc, init, "view", win.into());
                        set_prop(itc, init, "clientX", cx_v.into());
                        set_prop(itc, init, "clientY", cy_v.into());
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
                            let _ = call_method(itc, target, "dispatchEvent", &[ev.into()]);
                        }
                        if itc.has_caught() {
                            itc.reset();
                        }
                    }
                }
                let touches = v8::Array::new(s, all_list.len() as i32);
                for (i, st) in all_list.iter().enumerate() {
                    let t_obj = build_touch_obj(s, global, *st, target);
                    touches.set_index(s, i as u32, t_obj.into());
                }
                let changed_touches = v8::Array::new(s, changed.len() as i32);
                for (i, st) in changed.iter().enumerate() {
                    let t_obj = build_touch_obj(s, global, *st, target);
                    changed_touches.set_index(s, i as u32, t_obj.into());
                }
                let ev = {
                    v8::tc_scope!(let itc, s);
                    let built = get_native_ctor(itc, global, "TouchEvent").and_then(|ctor| {
                        let kv = s_val(itc, t_name);
                        let init = v8::Object::new(itc);
                        let tv = v8::Boolean::new(itc, true);
                        set_prop(itc, init, "bubbles", tv.into());
                        set_prop(itc, init, "cancelable", tv.into());
                        set_prop(itc, init, "composed", tv.into());
                        set_prop(itc, init, "view", win.into());
                        set_prop(itc, init, "touches", touches.into());
                        set_prop(itc, init, "targetTouches", touches.into());
                        set_prop(itc, init, "changedTouches", changed_touches.into());
                        ctor.new_instance(itc, &[kv.into(), init.into()])
                    });
                    if itc.has_caught() {
                        itc.reset();
                    }
                    built.or_else(|| {
                        let ctor = get_native_ctor(itc, global, "Event")?;
                        let kv = s_val(itc, t_name);
                        let init = v8::Object::new(itc);
                        let tv = v8::Boolean::new(itc, true);
                        set_prop(itc, init, "bubbles", tv.into());
                        set_prop(itc, init, "cancelable", tv.into());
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
                    let _ = call_method(s, target, "dispatchEvent", &[ev.into()]);
                }
            });
            if tc.has_caught() {
                tc.reset();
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
    ) {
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
                    let _ = call_method(tc, global, "dispatchEvent", &[ev.into()]);
                }
            }
            if tc.has_caught() {
                tc.reset();
            }
        });
        self.disarm_watchdog(token);
    }

    pub fn synthesize_tap_gesture_native(&mut self, x: f64, y: f64, timeout: Duration) {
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
                    let _ = call_method(tc, target, "dispatchEvent", &[ev.into()]);
                }
            }
            if tc.has_caught() {
                tc.reset();
            }
        });
        self.disarm_watchdog(token);
    }
}
