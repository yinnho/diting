//! WHATWG HTML §6.11.6 mouse-initiated in-page HTML5 Drag-and-Drop.
//!
//! Hooks into `native_mouse.rs` (`Down` / `Move` / `Up`) so real-time mouse
//! drags on `draggable="true"`, `<img>`, and `<a href>` elements synthesize
//! `dragstart` -> `drag` -> `dragenter` -> `dragover` -> `dragleave` -> `drop`
//! -> `dragend` with a live `DataTransfer` across both top-level and child
//! `<iframe>` realms.

use v8::Local;

use super::native_drag::{
    apply_drop_text_control_default, get_content_editable_host, is_drop_text_control,
    make_drag_event_in_frame, run_content_editable_drop,
};
use super::native_interact::{dispatch_native_event, frame_scope_of, in_frame_scope};
use super::native_mouse::{
    NativeMouseEvent, get_native_ctor, hit_target, map_to_el_frame, press_active, retarget_if_inert,
};
use super::native_mouse_ev::{compute_screen_xy, reproto_if_iframe, track_movement_xy};
use super::subresource_boot::{
    call_method, el_get_attr, el_has_attr, get_bool, get_obj, get_prop, get_str_opt, s_val,
    set_prop,
};

const MDRAG_SLOT: &[u8] = b"diting#s:mdrag";
const DRAG_THRESHOLD_PX: f64 = 4.0;

struct DragEvOutcome {
    default_prevented: bool,
    drop_effect: String,
}

fn get_mouse_drag<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    diting_webidl::global_priv_get(scope, global, MDRAG_SLOT)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

pub(super) fn clear_mouse_drag(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let nul: Local<v8::Value> = v8::null(scope).into();
    diting_webidl::global_priv_set(scope, global, MDRAG_SLOT, nul);
}

fn has_pointer_capture(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) -> bool {
    let one = v8::Integer::new(scope, 1);
    diting_webidl::global_priv_call(scope, global, b"diting#g:pointerCaptureFor", &[one.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .is_some()
}

fn find_draggable_source<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    start: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let mut cur = Some(Local::new(scope, start));
    for _ in 0..256 {
        let Some(el) = cur else {
            break;
        };
        if get_bool(scope, el, "_isIframeDocRoot") {
            break;
        }
        let nt = get_prop(scope, el, "nodeType")
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(0);
        if nt == 11 {
            cur = get_obj(scope, el, "host");
            continue;
        }
        if nt != 1 {
            break;
        }
        if let Some(attr) = el_get_attr(scope, el, "draggable") {
            if attr.eq_ignore_ascii_case("true") {
                return Some(el);
            }
            if attr.eq_ignore_ascii_case("false") {
                return None;
            }
        }
        let ln = get_str_opt(scope, el, "localName").unwrap_or_default();
        if ln == "img" || (ln == "a" && el_has_attr(scope, el, "href")) {
            return Some(el);
        }
        cur = get_obj(scope, el, "parentNode");
    }
    None
}

fn effect_allowed_to_mask(ea: &str) -> u32 {
    match ea {
        "none" => 0,
        "copy" => 1,
        "link" => 2,
        "move" => 16,
        "copyLink" => 1 | 2,
        "copyMove" => 1 | 16,
        "linkMove" => 2 | 16,
        _ => 1 | 2 | 16,
    }
}

fn initial_drop_effect_for_ea(ea: &str) -> &'static str {
    match ea {
        "none" => "none",
        "move" => "move",
        "link" | "linkMove" => "link",
        _ => "copy",
    }
}

fn is_drop_effect_allowed(ea: &str, de: &str) -> bool {
    let mask = effect_allowed_to_mask(ea);
    match de {
        "copy" => (mask & 1) != 0,
        "link" => (mask & 2) != 0,
        "move" => (mask & 16) != 0,
        _ => false,
    }
}

fn seed_string_item(
    scope: &mut v8::PinScope<'_, '_>,
    store: Local<'_, v8::Array>,
    mime: &str,
    data: &str,
) {
    let o = v8::Object::new(scope);
    let kv = s_val(scope, "string");
    let tv = s_val(scope, mime);
    let dv = s_val(scope, data);
    set_prop(scope, o, "kind", kv.into());
    set_prop(scope, o, "type", tv.into());
    set_prop(scope, o, "data", dv.into());
    let idx = store.length();
    store.set_index(scope, idx, o.into());
}

fn store_has_text_data(scope: &mut v8::PinScope<'_, '_>, store: Local<'_, v8::Object>) -> bool {
    let Ok(arr) = Local::<v8::Array>::try_from(store) else {
        return false;
    };
    for i in 0..arr.length() {
        if let Some(o) = arr
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            && get_str_opt(scope, o, "kind").as_deref() == Some("string")
            && matches!(
                get_str_opt(scope, o, "type").as_deref(),
                Some("text/plain" | "text/html")
            )
        {
            return true;
        }
    }
    false
}

fn create_live_data_transfer<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    source_el: Local<'_, v8::Object>,
) -> Option<(Local<'s, v8::Object>, Local<'s, v8::Object>)> {
    let dt_ctor = get_native_ctor(scope, global, "DataTransfer")?;
    let dt = dt_ctor.new_instance(scope, &[])?;
    reproto_if_iframe(scope, global, win, dt);
    let rw = s_val(scope, "readwrite");
    let ea = s_val(scope, "uninitialized");
    let de = s_val(scope, "none");
    set_prop(scope, dt, "_dtMode", rw.into());
    set_prop(scope, dt, "_effectAllowed", ea.into());
    set_prop(scope, dt, "_dropEffect", de.into());
    let store = get_obj(scope, dt, "_dtItems")?;
    if let Ok(arr) = Local::<v8::Array>::try_from(store) {
        let ln = get_str_opt(scope, source_el, "localName").unwrap_or_default();
        let seed_url = if ln == "img" && el_has_attr(scope, source_el, "src") {
            get_str_opt(scope, source_el, "src")
                .filter(|s| !s.is_empty())
                .or_else(|| el_get_attr(scope, source_el, "src").filter(|s| !s.is_empty()))
        } else if ln == "a" && el_has_attr(scope, source_el, "href") {
            get_str_opt(scope, source_el, "href")
                .filter(|s| !s.is_empty())
                .or_else(|| el_get_attr(scope, source_el, "href").filter(|s| !s.is_empty()))
        } else {
            None
        };
        if let Some(url) = seed_url {
            seed_string_item(scope, arr, "text/uri-list", &url);
            seed_string_item(scope, arr, "text/plain", &url);
        }
    }
    Some((dt, store))
}

fn dt_for_frame<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    mdrag: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    mode: &str,
    drop_effect: &str,
    effect_allowed: &str,
) -> Option<(Local<'s, v8::Object>, bool)> {
    let same_win = get_obj(scope, mdrag, "frameWin").is_some_and(|fw| fw.same_value(win.into()));
    let (dt, is_temp) = if same_win && let Some(dt) = get_obj(scope, mdrag, "dt") {
        (dt, false)
    } else {
        let dt_ctor = get_native_ctor(scope, global, "DataTransfer")?;
        let view = dt_ctor.new_instance(scope, &[])?;
        reproto_if_iframe(scope, global, win, view);
        if let Some(store) = get_obj(scope, mdrag, "store") {
            set_prop(scope, view, "_dtItems", store.into());
        }
        (view, true)
    };
    let mode_v = s_val(scope, mode);
    let de_v = s_val(scope, drop_effect);
    let ea_v = s_val(scope, effect_allowed);
    set_prop(scope, dt, "_dtMode", mode_v.into());
    set_prop(scope, dt, "_dropEffect", de_v.into());
    set_prop(scope, dt, "_effectAllowed", ea_v.into());
    Some((dt, is_temp))
}

fn doc_of_node<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    n: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    if get_prop(scope, n, "nodeType").and_then(|v| v.int32_value(scope)) == Some(9) {
        Some(Local::new(scope, n))
    } else {
        get_obj(scope, n, "ownerDocument")
    }
}

fn same_owner_doc(
    scope: &mut v8::PinScope<'_, '_>,
    a: Local<'_, v8::Object>,
    b: Local<'_, v8::Object>,
) -> bool {
    match (doc_of_node(scope, a), doc_of_node(scope, b)) {
        (Some(da), Some(db)) => da.same_value(db.into()),
        _ => false,
    }
}

fn hit_drag_target<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    x: f64,
    y: f64,
) -> Option<(Local<'s, v8::Object>, f64, f64)> {
    if let Some((raw, hx, hy)) = hit_target(scope, global, x, y) {
        let target = retarget_if_inert(scope, global, raw);
        let (tx, ty) = if target.same_value(raw.into()) {
            (hx, hy)
        } else {
            map_to_el_frame(scope, global, target, x, y)
        };
        return Some((target, tx, ty));
    }
    let doc = get_obj(scope, global, "document")?;
    let fallback =
        get_obj(scope, doc, "body").or_else(|| get_obj(scope, doc, "documentElement"))?;
    Some((fallback, x, y))
}

#[allow(clippy::too_many_arguments)]
fn dispatch_drag_ev(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    mdrag: Local<'_, v8::Object>,
    target: Local<'_, v8::Object>,
    ev_type: &str,
    client_xy: (f64, f64),
    screen_xy: (f64, f64),
    buttons: u64,
    modifiers: i64,
    mode: &str,
    drop_effect: &str,
    effect_allowed: &str,
    cancelable: bool,
    related: Option<Local<'_, v8::Object>>,
) -> Option<DragEvOutcome> {
    let fsc = frame_scope_of(scope, global, target);
    in_frame_scope(scope, global, fsc, |s, win| {
        let (dt, is_temp) = dt_for_frame(s, global, mdrag, win, mode, drop_effect, effect_allowed)?;
        let drag_ev = make_drag_event_in_frame(
            s,
            global,
            Some(win),
            ev_type,
            client_xy.0,
            client_xy.1,
            Some(screen_xy),
            Some(buttons),
            modifiers,
            dt,
            cancelable,
            related,
        )?;
        let not_canceled = dispatch_native_event(s, global, target, drag_ev);
        let default_prevented = !not_canceled || get_bool(s, drag_ev, "defaultPrevented");
        let post_de = get_str_opt(s, dt, "_dropEffect").unwrap_or_else(|| "none".to_string());
        if is_temp {
            let dis = s_val(s, "disabled");
            set_prop(s, dt, "_dtMode", dis.into());
        }
        Some(DragEvOutcome {
            default_prevented,
            drop_effect: post_de,
        })
    })
}

fn update_drag_target_and_over(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    mdrag: Local<'_, v8::Object>,
    ev: NativeMouseEvent,
    target: Local<'_, v8::Object>,
    target_xy: (f64, f64),
    ea: &str,
) {
    let screen = compute_screen_xy(scope, global, ev.x, ev.y);
    let mods = ev.modifiers as i64;
    let init_de = initial_drop_effect_for_ea(ea);
    let old_target = get_obj(scope, mdrag, "currentTarget");
    let changed = !old_target.is_some_and(|old| old.same_value(target.into()));
    if changed {
        let rt_enter = old_target.filter(|old| same_owner_doc(scope, *old, target));
        let _ = dispatch_drag_ev(
            scope,
            global,
            mdrag,
            target,
            "dragenter",
            target_xy,
            screen,
            ev.buttons,
            mods,
            "protected",
            init_de,
            ea,
            true,
            rt_enter,
        );
        if let Some(old) = old_target {
            let (ox, oy) = map_to_el_frame(scope, global, old, ev.x, ev.y);
            let rt_leave = same_owner_doc(scope, old, target).then_some(target);
            let _ = dispatch_drag_ev(
                scope,
                global,
                mdrag,
                old,
                "dragleave",
                (ox, oy),
                screen,
                ev.buttons,
                mods,
                "protected",
                "none",
                ea,
                false,
                rt_leave,
            );
        }
        set_prop(scope, mdrag, "currentTarget", target.into());
    }

    let over_res = dispatch_drag_ev(
        scope,
        global,
        mdrag,
        target,
        "dragover",
        target_xy,
        screen,
        ev.buttons,
        mods,
        "protected",
        init_de,
        ea,
        true,
        None,
    );
    let (accepted, chosen_de) = if let Some(res) = over_res {
        if res.default_prevented {
            if res.drop_effect != "none" && is_drop_effect_allowed(ea, &res.drop_effect) {
                (true, res.drop_effect)
            } else {
                (false, "none".to_string())
            }
        } else if (is_drop_text_control(scope, target)
            || get_content_editable_host(scope, target).is_some())
            && get_obj(scope, mdrag, "store").is_some_and(|st| store_has_text_data(scope, st))
            && is_drop_effect_allowed(ea, "copy")
        {
            (true, "copy".to_string())
        } else {
            (false, "none".to_string())
        }
    } else {
        (false, "none".to_string())
    };
    let acc_v = v8::Boolean::new(scope, accepted);
    let de_v = s_val(scope, &chosen_de);
    set_prop(scope, mdrag, "lastAccepted", acc_v.into());
    set_prop(scope, mdrag, "lastDropEffect", de_v.into());
}

fn step_active_drag_move(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    mdrag: Local<'_, v8::Object>,
    ev: NativeMouseEvent,
) {
    let ea = get_str_opt(scope, mdrag, "effectAllowed").unwrap_or_else(|| "all".to_string());
    let screen = compute_screen_xy(scope, global, ev.x, ev.y);
    if let Some(source_el) = get_obj(scope, mdrag, "sourceEl") {
        let (sx, sy) = map_to_el_frame(scope, global, source_el, ev.x, ev.y);
        let _ = dispatch_drag_ev(
            scope,
            global,
            mdrag,
            source_el,
            "drag",
            (sx, sy),
            screen,
            ev.buttons,
            ev.modifiers as i64,
            "protected",
            "none",
            &ea,
            true,
            None,
        );
    }
    if let Some((target, tx, ty)) = hit_drag_target(scope, global, ev.x, ev.y) {
        update_drag_target_and_over(scope, global, mdrag, ev, target, (tx, ty), &ea);
    }
}

fn cancel_active_drag(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    mdrag: Local<'_, v8::Object>,
    ev: NativeMouseEvent,
) {
    clear_mouse_drag(scope, global);
    let null_v = v8::null(scope);
    set_prop(scope, global, "__diting_mouse_down", null_v.into());
    set_prop(scope, global, "__diting_range_down", null_v.into());
    press_active(scope, global, None);
    let ea = get_str_opt(scope, mdrag, "effectAllowed").unwrap_or_else(|| "all".to_string());
    let screen = compute_screen_xy(scope, global, ev.x, ev.y);
    let mods = ev.modifiers as i64;
    if let Some(cur) = get_obj(scope, mdrag, "currentTarget") {
        let (cx, cy) = map_to_el_frame(scope, global, cur, ev.x, ev.y);
        let _ = dispatch_drag_ev(
            scope,
            global,
            mdrag,
            cur,
            "dragleave",
            (cx, cy),
            screen,
            ev.buttons,
            mods,
            "protected",
            "none",
            &ea,
            false,
            None,
        );
    }
    if let Some(source_el) = get_obj(scope, mdrag, "sourceEl") {
        let (sx, sy) = map_to_el_frame(scope, global, source_el, ev.x, ev.y);
        let _ = dispatch_drag_ev(
            scope,
            global,
            mdrag,
            source_el,
            "dragend",
            (sx, sy),
            screen,
            ev.buttons,
            mods,
            "disabled",
            "none",
            &ea,
            false,
            None,
        );
    } else if let Some(dt) = get_obj(scope, mdrag, "dt") {
        let dis = s_val(scope, "disabled");
        set_prop(scope, dt, "_dtMode", dis.into());
    }
}

/// Arm a mouse-initiated HTML5 drag candidate after left-button `pointerdown`
/// and uncanceled `mousedown` on `target`. Returns `true` if a draggable source
/// was armed (caller should skip starting text selection).
pub(super) fn arm_mouse_drag(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    target: Local<'_, v8::Object>,
    down_x: f64,
    down_y: f64,
) -> bool {
    if !down_x.is_finite() || !down_y.is_finite() || has_pointer_capture(scope, global) {
        return false;
    }
    let Some(source_el) = find_draggable_source(scope, target) else {
        return false;
    };
    let state = v8::Object::new(scope);
    let dx = v8::Number::new(scope, down_x);
    let dy = v8::Number::new(scope, down_y);
    let fv = v8::Boolean::new(scope, false);
    let nul = v8::null(scope);
    let none_s = s_val(scope, "none");
    let all_s = s_val(scope, "all");
    set_prop(scope, state, "downX", dx.into());
    set_prop(scope, state, "downY", dy.into());
    set_prop(scope, state, "sourceEl", source_el.into());
    set_prop(scope, state, "frameWin", win.into());
    set_prop(scope, state, "active", fv.into());
    set_prop(scope, state, "dt", nul.into());
    set_prop(scope, state, "store", nul.into());
    set_prop(scope, state, "effectAllowed", all_s.into());
    set_prop(scope, state, "currentTarget", nul.into());
    set_prop(scope, state, "lastAccepted", fv.into());
    set_prop(scope, state, "lastDropEffect", none_s.into());
    diting_webidl::global_priv_set(scope, global, MDRAG_SLOT, state.into());
    true
}

/// Handle `NativeMouseKind::Move` for mouse-initiated HTML5 Drag-and-Drop.
/// Returns `true` when HTML5 drag is active and normal `pointermove`/`mousemove`
/// must be suppressed.
pub(super) fn mouse_drag_move(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ev: NativeMouseEvent,
) -> bool {
    let Some(mdrag) = get_mouse_drag(scope, global) else {
        return false;
    };
    let active = get_bool(scope, mdrag, "active");
    if (ev.buttons & 1) == 0 {
        if active {
            cancel_active_drag(scope, global, mdrag, ev);
        } else {
            clear_mouse_drag(scope, global);
        }
        return false;
    }
    if !ev.x.is_finite() || !ev.y.is_finite() {
        return active;
    }
    if !active {
        if has_pointer_capture(scope, global) {
            clear_mouse_drag(scope, global);
            return false;
        }
        let down_x = get_prop(scope, mdrag, "downX")
            .and_then(|v| v.number_value(scope))
            .unwrap_or(ev.x);
        let down_y = get_prop(scope, mdrag, "downY")
            .and_then(|v| v.number_value(scope))
            .unwrap_or(ev.y);
        if (ev.x - down_x).hypot(ev.y - down_y) < DRAG_THRESHOLD_PX {
            return false;
        }
        let Some(source_el) = get_obj(scope, mdrag, "sourceEl") else {
            clear_mouse_drag(scope, global);
            return false;
        };
        let src_fsc = frame_scope_of(scope, global, source_el);
        let (sx, sy) = map_to_el_frame(scope, global, source_el, down_x, down_y);
        let screen = compute_screen_xy(scope, global, down_x, down_y);
        let started = in_frame_scope(scope, global, src_fsc, |s, win| {
            let (dt, store) = create_live_data_transfer(s, global, win, source_el)?;
            let dragstart = make_drag_event_in_frame(
                s,
                global,
                Some(win),
                "dragstart",
                sx,
                sy,
                Some(screen),
                Some(ev.buttons),
                ev.modifiers as i64,
                dt,
                true,
                None,
            )?;
            let not_canceled = dispatch_native_event(s, global, source_el, dragstart);
            let default_prevented = !not_canceled || get_bool(s, dragstart, "defaultPrevented");
            if default_prevented {
                let dis = s_val(s, "disabled");
                set_prop(s, dt, "_dtMode", dis.into());
                return None;
            }
            let raw_ea =
                get_str_opt(s, dt, "_effectAllowed").unwrap_or_else(|| "uninitialized".to_string());
            let ea = if raw_ea == "uninitialized" {
                "all".to_string()
            } else {
                raw_ea
            };
            let prot = s_val(s, "protected");
            let ea_v = s_val(s, &ea);
            set_prop(s, dt, "_dtMode", prot.into());
            set_prop(s, dt, "_effectAllowed", ea_v.into());
            let tv = v8::Boolean::new(s, true);
            set_prop(s, mdrag, "active", tv.into());
            set_prop(s, mdrag, "frameWin", win.into());
            set_prop(s, mdrag, "dt", dt.into());
            set_prop(s, mdrag, "store", store.into());
            set_prop(s, mdrag, "effectAllowed", ea_v.into());
            Some(())
        });
        if started.is_none() {
            clear_mouse_drag(scope, global);
            return false;
        }
    }

    step_active_drag_move(scope, global, mdrag, ev);
    let _ = track_movement_xy(scope, global, ev.x, ev.y, false);
    true
}

/// Handle `NativeMouseKind::Up` for mouse-initiated HTML5 Drag-and-Drop.
/// Returns `true` when an active HTML5 drag finished (`drop` + `dragend` fired)
/// and normal `pointerup`/`mouseup`/`click` must be suppressed.
pub(super) fn mouse_drag_up(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ev: NativeMouseEvent,
) -> bool {
    let Some(mdrag) = get_mouse_drag(scope, global) else {
        return false;
    };
    if !get_bool(scope, mdrag, "active") {
        clear_mouse_drag(scope, global);
        return false;
    }
    if ev.button_code != 0 && (ev.buttons & 1) != 0 {
        return true;
    }

    clear_mouse_drag(scope, global);
    let null_v = v8::null(scope);
    set_prop(scope, global, "__diting_mouse_down", null_v.into());
    set_prop(scope, global, "__diting_range_down", null_v.into());
    press_active(scope, global, None);
    let _ = track_movement_xy(scope, global, ev.x, ev.y, false);

    let ea = get_str_opt(scope, mdrag, "effectAllowed").unwrap_or_else(|| "all".to_string());
    let screen = compute_screen_xy(scope, global, ev.x, ev.y);
    let mods = ev.modifiers as i64;
    let mut final_drop_effect = "none".to_string();

    if let Some((target, tx, ty)) = hit_drag_target(scope, global, ev.x, ev.y) {
        let cur_target = get_obj(scope, mdrag, "currentTarget");
        if !cur_target.is_some_and(|cur| cur.same_value(target.into())) {
            update_drag_target_and_over(scope, global, mdrag, ev, target, (tx, ty), &ea);
        }
        let accepted = get_bool(scope, mdrag, "lastAccepted");
        let last_de =
            get_str_opt(scope, mdrag, "lastDropEffect").unwrap_or_else(|| "none".to_string());
        if accepted && is_drop_effect_allowed(&ea, &last_de) {
            let tgt_fsc = frame_scope_of(scope, global, target);
            let drop_de = in_frame_scope(scope, global, tgt_fsc, |s, win| {
                let (dt, is_temp) = dt_for_frame(s, global, mdrag, win, "readonly", &last_de, &ea)?;
                let drop_ev = make_drag_event_in_frame(
                    s,
                    global,
                    Some(win),
                    "drop",
                    tx,
                    ty,
                    Some(screen),
                    Some(ev.buttons),
                    mods,
                    dt,
                    true,
                    None,
                )?;
                let not_canceled = dispatch_native_event(s, global, target, drop_ev);
                let default_prevented = !not_canceled || get_bool(s, drop_ev, "defaultPrevented");
                if !default_prevented {
                    if is_drop_text_control(s, target) {
                        apply_drop_text_control_default(s, global, target, dt);
                    } else if let Some(ce_host) = get_content_editable_host(s, target)
                        && let Some(doc) = get_obj(s, target, "ownerDocument")
                            .or_else(|| get_obj(s, global, "document"))
                    {
                        let tp = s_val(s, "text/plain");
                        let th = s_val(s, "text/html");
                        let plain = call_method(s, dt, "getData", &[tp.into()])
                            .and_then(|v| v.to_string(s))
                            .map(|st| st.to_rust_string_lossy(s))
                            .unwrap_or_default();
                        let html = call_method(s, dt, "getData", &[th.into()])
                            .and_then(|v| v.to_string(s))
                            .map(|st| st.to_rust_string_lossy(s))
                            .unwrap_or_default();
                        run_content_editable_drop(s, global, doc, ce_host, &plain, &html);
                    }
                }
                let post_de =
                    get_str_opt(s, dt, "_dropEffect").unwrap_or_else(|| "none".to_string());
                if is_temp {
                    let dis = s_val(s, "disabled");
                    set_prop(s, dt, "_dtMode", dis.into());
                }
                Some(post_de)
            });
            if let Some(de) = drop_de
                && de != "none"
                && is_drop_effect_allowed(&ea, &de)
            {
                final_drop_effect = de;
            }
        } else if let Some(leave_t) = get_obj(scope, mdrag, "currentTarget") {
            let (lx, ly) = map_to_el_frame(scope, global, leave_t, ev.x, ev.y);
            let _ = dispatch_drag_ev(
                scope,
                global,
                mdrag,
                leave_t,
                "dragleave",
                (lx, ly),
                screen,
                ev.buttons,
                mods,
                "protected",
                "none",
                &ea,
                false,
                None,
            );
        }
    } else if let Some(leave_t) = get_obj(scope, mdrag, "currentTarget") {
        let (lx, ly) = map_to_el_frame(scope, global, leave_t, ev.x, ev.y);
        let _ = dispatch_drag_ev(
            scope,
            global,
            mdrag,
            leave_t,
            "dragleave",
            (lx, ly),
            screen,
            ev.buttons,
            mods,
            "protected",
            "none",
            &ea,
            false,
            None,
        );
    }

    if let Some(source_el) = get_obj(scope, mdrag, "sourceEl") {
        let (sx, sy) = map_to_el_frame(scope, global, source_el, ev.x, ev.y);
        let _ = dispatch_drag_ev(
            scope,
            global,
            mdrag,
            source_el,
            "dragend",
            (sx, sy),
            screen,
            ev.buttons,
            mods,
            "disabled",
            &final_drop_effect,
            &ea,
            false,
            None,
        );
    } else if let Some(dt) = get_obj(scope, mdrag, "dt") {
        let dis = s_val(scope, "disabled");
        set_prop(scope, dt, "_dtMode", dis.into());
    }

    true
}
