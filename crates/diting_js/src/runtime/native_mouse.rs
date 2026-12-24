//! Native V8 coordinate mouse-event synthesis for non-CDP `click_xy` and
//! `drag_xy` (Phase F2).
//!
//! Replaces `INPUT_HELPERS` + `mouse_down_js` / `mouse_move_js` / `mouse_up_js`
//! evaluation on every drag waypoint and coordinate click with direct V8 C++
//! API calls — zero JS compilation per mouse step.

use std::time::Duration;
use v8::Local;

use super::native_interact::{
    dispatch_native_event, focus_text_entry, frame_scope_of, in_frame_scope, mark_trusted,
};
use super::native_mouse_ev::{
    build_pointer_or_mouse_ev, compute_screen_xy, resolve_iframe_drag_target, track_movement_xy,
    MouseEventCoords,
};
use super::native_mouse_forms::{
    listbox_select_mouse_down, range_mouse_down_ext, range_mouse_move, resize_handle_mouse_down,
    resize_handle_mouse_move, text_selection_mouse_down, text_selection_mouse_move,
};
use super::subresource_boot::{
    call_method, get_bool, get_fn, get_obj, get_prop, get_str_opt, s_val, set_prop,
};
use super::JsRuntime;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeMouseKind {
    Down,
    Move,
    Up,
}

#[derive(Clone, Copy, Debug)]
pub struct NativeMouseEvent {
    pub kind: NativeMouseKind,
    pub x: f64,
    pub y: f64,
    pub button_code: u8,
    pub buttons: u64,
    pub click_count: u64,
    pub modifiers: u64,
}

fn parse_js_px(s: &str) -> f64 {
    let trimmed = s.trim();
    let end = trimmed
        .find(|c: char| !(c.is_ascii_digit() || matches!(c, '.' | '+' | '-')))
        .unwrap_or(trimmed.len());
    trimmed[..end].parse::<f64>().unwrap_or(0.0)
}

pub(super) fn get_input_natives<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    diting_webidl::global_priv_get(scope, global, b"diting#g:inputNatives")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

pub(super) fn get_native_ctor<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    name: &str,
) -> Option<Local<'s, v8::Function>> {
    get_input_natives(scope, global)
        .and_then(|nat| get_fn(scope, nat, name))
        .or_else(|| get_fn(scope, global, name))
}

pub(super) fn map_into_iframe(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ifr: Local<'_, v8::Object>,
    parent_doc: Local<'_, v8::Object>,
    vx: f64,
    vy: f64,
) -> Option<(f64, f64, f64, f64)> {
    if let Some(ihg) = diting_webidl::global_priv_get(scope, global, b"diting#g:iframeHostGeom")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let mut parent_arg = String::new();
        let (sx, sy) = if diting_webidl::get_iframe_el(scope, parent_doc).is_some() {
            if let Some(ivp_fn) = get_fn(scope, global, "_ditingIframeViewport") {
                v8::tc_scope!(let tc, scope);
                if let Some(ivp) = ivp_fn
                    .call(tc, global.into(), &[ifr.into()])
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    if let Some(a) = get_str_opt(tc, ivp, "arg") {
                        parent_arg = a;
                    }
                }
                if tc.has_caught() {
                    tc.reset();
                }
            }
            if let Some(de) = get_obj(scope, parent_doc, "documentElement") {
                (
                    get_prop(scope, de, "scrollLeft")
                        .and_then(|v| v.number_value(scope))
                        .unwrap_or(0.0),
                    get_prop(scope, de, "scrollTop")
                        .and_then(|v| v.number_value(scope))
                        .unwrap_or(0.0),
                )
            } else {
                (0.0, 0.0)
            }
        } else {
            (
                get_prop(scope, global, "scrollX")
                    .and_then(|v| v.number_value(scope))
                    .unwrap_or(0.0),
                get_prop(scope, global, "scrollY")
                    .and_then(|v| v.number_value(scope))
                    .unwrap_or(0.0),
            )
        };
        v8::tc_scope!(let tc, scope);
        let arg_v = s_val(tc, &parent_arg);
        let g = ihg
            .call(tc, global.into(), &[ifr.into(), arg_v.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
        if tc.has_caught() {
            tc.reset();
        } else if let Some(g) = g {
            let len = get_prop(tc, g, "length")
                .and_then(|v| v.uint32_value(tc))
                .unwrap_or(0);
            if len >= 15 {
                let gn = |tc: &mut v8::PinScope<'_, '_>, idx: u32| -> f64 {
                    g.get_index(tc, idx)
                        .and_then(|v| v.number_value(tc))
                        .unwrap_or(0.0)
                };
                let (bx, by, cw, ch) = (gn(tc, 0), gn(tc, 1), gn(tc, 2), gn(tc, 3));
                let (a, b, c, d, ex, ey) = (
                    gn(tc, 4),
                    gn(tc, 5),
                    gn(tc, 6),
                    gn(tc, 7),
                    gn(tc, 8),
                    gn(tc, 9),
                );
                let (shx, shy, blpl, btpt, fixed) = (
                    gn(tc, 10),
                    gn(tc, 11),
                    gn(tc, 12),
                    gn(tc, 13),
                    gn(tc, 14) != 0.0,
                );
                let px = vx + if fixed { 0.0 } else { sx } - shx;
                let py = vy + if fixed { 0.0 } else { sy } - shy;
                let det = a * d - b * c;
                if det.abs() > 1e-9 {
                    let lx = (d * (px - ex) - c * (py - ey)) / det;
                    let ly = (a * (py - ey) - b * (px - ex)) / det;
                    let mut cx = lx - bx - blpl;
                    let mut cy = ly - by - btpt;
                    if (cx - cx.round()).abs() < 1e-3 {
                        cx = cx.round();
                    }
                    if (cy - cy.round()).abs() < 1e-3 {
                        cy = cy.round();
                    }
                    return Some((cx, cy, cw, ch));
                }
            }
        }
    }
    v8::tc_scope!(let tc, scope);
    let r = call_method(tc, ifr, "getBoundingClientRect", &[])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    if tc.has_caught() {
        tc.reset();
        return None;
    }
    let r = r?;
    let left = get_prop(tc, r, "left")
        .and_then(|v| v.number_value(tc))
        .unwrap_or(0.0);
    let top = get_prop(tc, r, "top")
        .and_then(|v| v.number_value(tc))
        .unwrap_or(0.0);
    let w = get_prop(tc, r, "width")
        .and_then(|v| v.number_value(tc))
        .unwrap_or(0.0);
    let h = get_prop(tc, r, "height")
        .and_then(|v| v.number_value(tc))
        .unwrap_or(0.0);
    Some((vx - left, vy - top, w, h))
}

pub(super) fn ancestor_iframes<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    el: Local<'_, v8::Object>,
) -> Vec<Local<'s, v8::Object>> {
    let mut frames = Vec::new();
    let mut cur = Some(Local::new(scope, el));
    for _ in 0..128 {
        let Some(c) = cur else {
            break;
        };
        if get_bool(scope, c, "_isIframeDocRoot") {
            let Some(ifr) =
                get_obj(scope, c, "_ownerDoc").and_then(|d| diting_webidl::get_iframe_el(scope, d))
            else {
                break;
            };
            frames.push(ifr);
            cur = Some(ifr);
            continue;
        }
        let parent = get_obj(scope, c, "parentNode");
        if parent.is_none() {
            if let Some(ifr) = get_obj(scope, c, "ownerDocument")
                .and_then(|d| diting_webidl::get_iframe_el(scope, d))
            {
                frames.push(ifr);
                cur = Some(ifr);
                continue;
            }
        }
        cur = parent;
    }
    frames.reverse();
    frames
}

pub(super) fn map_to_el_frame(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    rx: f64,
    ry: f64,
) -> (f64, f64) {
    let frames = ancestor_iframes(scope, el);
    let Some(mut doc) = get_obj(scope, global, "document") else {
        return (rx, ry);
    };
    let (mut cx, mut cy) = (rx, ry);
    for ifr in frames {
        let Some((nx, ny, _, _)) = map_into_iframe(scope, global, ifr, doc, cx, cy) else {
            break;
        };
        cx = nx;
        cy = ny;
        if let Some(idoc) = diting_webidl::get_iframe_doc(scope, ifr) {
            doc = idoc;
        }
    }
    (cx, cy)
}

fn pierce_shadow_hit<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    mut hit_el: Local<'s, v8::Object>,
    lxv: Local<'_, v8::Number>,
    lyv: Local<'_, v8::Number>,
) -> Local<'s, v8::Object> {
    for _ in 0..16 {
        let Some(sr) = get_obj(scope, hit_el, "shadowRoot") else {
            break;
        };
        let inner = {
            v8::tc_scope!(let tc, scope);
            let r = call_method(tc, sr, "elementFromPoint", &[lxv.into(), lyv.into()])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok());
            if tc.has_caught() {
                tc.reset();
                None
            } else {
                r
            }
        };
        match inner {
            Some(el) if !el.strict_equals(hit_el.into()) => hit_el = el,
            _ => break,
        }
    }
    hit_el
}

pub(super) fn hit_target<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    x: f64,
    y: f64,
) -> Option<(Local<'s, v8::Object>, f64, f64)> {
    if !x.is_finite() || !y.is_finite() {
        return None;
    }
    let mut doc = get_obj(scope, global, "document")?;
    let mut cx = x;
    let mut cy = y;
    let mut el: Option<Local<'s, v8::Object>> = None;
    let hit_cands_fn = get_fn(scope, global, "__ditingHitCandidates");

    for _ in 0..8 {
        let lxv = v8::Number::new(scope, cx);
        let lyv = v8::Number::new(scope, cy);
        let cand_first = hit_cands_fn.and_then(|f| {
            v8::tc_scope!(let tc, scope);
            let res = f
                .call(tc, doc.into(), &[lxv.into(), lyv.into()])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|arr| {
                    let len = get_prop(tc, arr, "length")
                        .and_then(|v| v.uint32_value(tc))
                        .unwrap_or(0);
                    if len > 0 {
                        arr.get_index(tc, 0)
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    } else {
                        None
                    }
                });
            if tc.has_caught() {
                tc.reset();
                None
            } else {
                res
            }
        });
        el = cand_first.or_else(|| {
            v8::tc_scope!(let tc, scope);
            let r = call_method(tc, doc, "elementFromPoint", &[lxv.into(), lyv.into()])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok());
            if tc.has_caught() {
                tc.reset();
                None
            } else {
                r
            }
        });
        let Some(hit_el) = el.map(|e| pierce_shadow_hit(scope, e, lxv, lyv)) else {
            break;
        };
        el = Some(hit_el);
        if get_str_opt(scope, hit_el, "localName").as_deref() != Some("iframe") {
            break;
        }
        let Some(idoc) = diting_webidl::get_iframe_doc(scope, hit_el) else {
            break;
        };
        if get_fn(scope, idoc, "elementFromPoint").is_none() {
            break;
        }
        let Some((mx, my, cw, ch)) = map_into_iframe(scope, global, hit_el, doc, cx, cy) else {
            break;
        };
        if mx < 0.0 || my < 0.0 || mx >= cw || my >= ch {
            break;
        }
        cx = mx;
        cy = my;
        doc = idoc;
    }
    el.map(|e| (e, cx, cy))
}

pub(super) fn is_focusable_el(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> bool {
    let nt = get_prop(scope, el, "nodeType")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if nt != 1 || get_bool(scope, el, "disabled") {
        return false;
    }
    let ln = get_str_opt(scope, el, "localName").unwrap_or_default();
    if matches!(
        ln.as_str(),
        "button" | "input" | "textarea" | "select" | "a" | "area"
    ) {
        return true;
    }
    let tk = s_val(scope, "tabindex");
    if call_method(scope, el, "hasAttribute", &[tk.into()]).is_some_and(|v| v.boolean_value(scope))
    {
        return true;
    }
    get_bool(scope, el, "isContentEditable")
}

fn focus_text_entry_or_iframe(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    target: Local<'_, v8::Object>,
) {
    let frames = ancestor_iframes(scope, target);
    if frames.is_empty() {
        let nul: Local<v8::Value> = v8::null(scope).into();
        diting_webidl::global_priv_set(scope, global, b"diting#g:tiFocused", nul);
        focus_text_entry(scope, target);
        return;
    }
    let mut f_el = Some(Local::new(scope, target));
    while let Some(cur) = f_el {
        if get_bool(scope, cur, "_isIframeDocRoot") {
            f_el = None;
            break;
        }
        if is_focusable_el(scope, cur) {
            break;
        }
        f_el = get_obj(scope, cur, "parentNode");
    }
    diting_webidl::global_priv_set(scope, global, b"diting#g:focused", frames[0].into());
    if let Some(fe) = f_el {
        diting_webidl::global_priv_set(scope, global, b"diting#g:tiFocused", fe.into());
    } else {
        let nul: Local<v8::Value> = v8::null(scope).into();
        diting_webidl::global_priv_set(scope, global, b"diting#g:tiFocused", nul);
    }
    for (i, ifr) in frames.iter().enumerate() {
        if let Some(doc) = diting_webidl::get_iframe_doc(scope, *ifr) {
            let next: Local<v8::Value> = if i + 1 < frames.len() {
                frames[i + 1].into()
            } else {
                f_el.map(|e| e.into())
                    .unwrap_or_else(|| v8::null(scope).into())
            };
            set_prop(scope, doc, "_activeEl", next);
        }
    }
    if let Some(fe) = f_el {
        let fsc = frame_scope_of(scope, global, fe);
        in_frame_scope(scope, global, fsc, |s, win| {
            for (kind, bubbles) in [("focus", false), ("focusin", true)] {
                v8::tc_scope!(let tc, s);
                let ev = get_native_ctor(tc, global, "FocusEvent")
                    .and_then(|ctor| {
                        let kv = s_val(tc, kind);
                        let init = v8::Object::new(tc);
                        let bv = v8::Boolean::new(tc, bubbles);
                        set_prop(tc, init, "bubbles", bv.into());
                        set_prop(tc, init, "view", win.into());
                        ctor.new_instance(tc, &[kv.into(), init.into()])
                    })
                    .or_else(|| {
                        if tc.has_caught() {
                            tc.reset();
                        }
                        let ctor = get_native_ctor(tc, global, "Event")?;
                        let kv = s_val(tc, kind);
                        let init = v8::Object::new(tc);
                        let bv = v8::Boolean::new(tc, bubbles);
                        set_prop(tc, init, "bubbles", bv.into());
                        ctor.new_instance(tc, &[kv.into(), init.into()])
                    });
                if let Some(ev) = ev {
                    let ev = mark_trusted(tc, global, ev);
                    let _ = dispatch_native_event(tc, global, fe, ev);
                }
                if tc.has_caught() {
                    tc.reset();
                }
            }
        });
        let ln = get_str_opt(scope, fe, "localName").unwrap_or_default();
        if ln == "input" || ln == "textarea" {
            v8::tc_scope!(let tc, scope);
            if let Some(v) = get_prop(tc, fe, "value") {
                if let Ok(vs) = Local::<v8::String>::try_from(v) {
                    let len = v8::Integer::new(tc, vs.length() as i32);
                    let _ = call_method(tc, fe, "setSelectionRange", &[len.into(), len.into()]);
                }
            }
            if tc.has_caught() {
                tc.reset();
            }
        }
    }
}

fn scrollbar_mouse_down(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    x: f64,
    y: f64,
) -> bool {
    if !x.is_finite() || !y.is_finite() {
        return false;
    }
    let Some(hit_fn) = diting_webidl::global_priv_get(scope, global, b"diting#g:scrollbarHit")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return false;
    };
    let Some(mut doc) = get_obj(scope, global, "document") else {
        return false;
    };
    let mut win_ref = Some(Local::new(scope, global));
    let mut lx = x;
    let mut ly = y;
    let mut ivp_arg = String::new();

    let apply_hit = |scope: &mut v8::PinScope<'_, '_>,
                     el: Local<'_, v8::Object>,
                     is_root: bool,
                     win: Option<Local<'_, v8::Object>>,
                     h: Local<'_, v8::Object>|
     -> bool {
        let len = get_prop(scope, h, "length")
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0);
        if len < 2 {
            return false;
        }
        let axis = h
            .get_index(scope, 0)
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(-1);
        let pos = h
            .get_index(scope, 1)
            .and_then(|v| v.number_value(scope))
            .unwrap_or(0.0);
        let pos_v = v8::Number::new(scope, pos);
        if axis == 0 {
            if is_root {
                if let Some(w) = win.filter(|w| get_fn(scope, *w, "scrollTo").is_some()) {
                    let sy = get_prop(scope, w, "scrollY")
                        .and_then(|v| v.number_value(scope))
                        .unwrap_or(0.0);
                    let sy_v = v8::Number::new(scope, sy);
                    let _ = call_method(scope, w, "scrollTo", &[pos_v.into(), sy_v.into()]);
                    return true;
                }
            }
            set_prop(scope, el, "scrollLeft", pos_v.into());
            return true;
        } else if axis == 1 {
            if is_root {
                if let Some(w) = win.filter(|w| get_fn(scope, *w, "scrollTo").is_some()) {
                    let sx = get_prop(scope, w, "scrollX")
                        .and_then(|v| v.number_value(scope))
                        .unwrap_or(0.0);
                    let sx_v = v8::Number::new(scope, sx);
                    let _ = call_method(scope, w, "scrollTo", &[sx_v.into(), pos_v.into()]);
                    return true;
                }
            }
            set_prop(scope, el, "scrollTop", pos_v.into());
            return true;
        }
        if axis == 3 || axis == 4 {
            // Scrollbar thumb hit: arm thumb-drag session on `__diting_mouse_down`.
            let is_horiz = axis == 4;
            let cur_scroll = get_prop(scope, el, if is_horiz { "scrollLeft" } else { "scrollTop" })
                .and_then(|v| v.number_value(scope))
                .filter(|v| v.is_finite())
                .unwrap_or(0.0);
            let md = v8::Object::new(scope);
            let tv = v8::Boolean::new(scope, true);
            let fv = v8::Boolean::new(scope, false);
            set_prop(scope, md, "scrollbar", tv.into());
            set_prop(scope, md, "thumb", tv.into());
            set_prop(scope, md, "el", el.into());
            set_prop(scope, md, "isRoot", v8::Boolean::new(scope, is_root).into());
            set_prop(
                scope,
                md,
                "axis",
                v8::Integer::new(scope, if is_horiz { 0 } else { 1 }).into(),
            );
            set_prop(
                scope,
                md,
                "startCoord",
                v8::Number::new(scope, if is_horiz { x } else { y }).into(),
            );
            set_prop(
                scope,
                md,
                "startScroll",
                v8::Number::new(scope, cur_scroll).into(),
            );
            set_prop(scope, md, "ratio", v8::Number::new(scope, pos).into());
            set_prop(scope, md, "scrolled", fv.into());
            set_prop(scope, md, "button", v8::Integer::new(scope, 0).into());
            set_prop(scope, global, "__diting_mouse_down", md.into());
            return true;
        }
        false
    };

    for _ in 0..8 {
        let lxv = v8::Number::new(scope, lx);
        let lyv = v8::Number::new(scope, ly);
        let ivp_v = s_val(scope, &ivp_arg);
        let de = get_obj(scope, doc, "documentElement");
        if let Some(de_el) = de {
            if let Some(r0) = hit_fn
                .call(
                    scope,
                    global.into(),
                    &[de_el.into(), lxv.into(), lyv.into(), ivp_v.into()],
                )
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if apply_hit(scope, de_el, true, win_ref, r0) {
                    return true;
                }
            }
        }
        let el = call_method(scope, doc, "elementFromPoint", &[lxv.into(), lyv.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
        let mut cur = el;
        while let Some(c) = cur {
            if de.is_some_and(|d| c.same_value(d.into())) {
                break;
            }
            if let Some(r1) = hit_fn
                .call(
                    scope,
                    global.into(),
                    &[c.into(), lxv.into(), lyv.into(), ivp_v.into()],
                )
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if apply_hit(scope, c, false, win_ref, r1) {
                    return true;
                }
            }
            cur = get_obj(scope, c, "parentElement");
        }
        let Some(hit_el) = el.map(|e| pierce_shadow_hit(scope, e, lxv, lyv)) else {
            break;
        };
        if get_str_opt(scope, hit_el, "localName").as_deref() != Some("iframe") {
            break;
        }
        let Some(idoc) = diting_webidl::get_iframe_doc(scope, hit_el) else {
            break;
        };
        let Some(ide) = get_obj(scope, idoc, "documentElement") else {
            break;
        };
        let Some(rect) = call_method(scope, hit_el, "getBoundingClientRect", &[])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            break;
        };
        let cs = get_fn(scope, global, "getComputedStyle")
            .and_then(|f| f.call(scope, global.into(), &[hit_el.into()]))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
        let px_p = |scope: &mut v8::PinScope<'_, '_>, k: &str| {
            cs.and_then(|c| get_str_opt(scope, c, k))
                .map(|s| parse_js_px(&s))
                .unwrap_or(0.0)
        };
        let left = get_prop(scope, rect, "left")
            .and_then(|v| v.number_value(scope))
            .unwrap_or(0.0);
        let top = get_prop(scope, rect, "top")
            .and_then(|v| v.number_value(scope))
            .unwrap_or(0.0);
        let rw = get_prop(scope, rect, "width")
            .and_then(|v| v.number_value(scope))
            .unwrap_or(0.0);
        let rh = get_prop(scope, rect, "height")
            .and_then(|v| v.number_value(scope))
            .unwrap_or(0.0);
        lx -= left + px_p(scope, "borderLeftWidth") + px_p(scope, "paddingLeft");
        ly -= top + px_p(scope, "borderTopWidth") + px_p(scope, "paddingTop");
        ivp_arg = get_fn(scope, global, "_ditingIframeViewport")
            .and_then(|f| f.call(scope, global.into(), &[ide.into()]))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|o| get_str_opt(scope, o, "arg"))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("{}x{}", rw.round() as i64, rh.round() as i64));
        win_ref = diting_webidl::get_iframe_win(scope, hit_el);
        doc = idoc;
    }
    false
}

fn ht_chain<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    el: Local<'_, v8::Object>,
) -> Vec<Local<'s, v8::Object>> {
    let el = Local::new(scope, el);
    let mut chain = Vec::new();
    let mut cur = Some(el);
    while let Some(n) = cur {
        chain.push(n);
        if get_bool(scope, n, "_isIframeDocRoot") {
            return chain;
        }
        cur = get_obj(scope, n, "parentNode");
    }
    let nt = get_prop(scope, el, "nodeType")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if nt != 9 {
        if let Some(doc) = get_obj(scope, el, "ownerDocument") {
            if !chain.last().is_some_and(|l| l.same_value(doc.into())) {
                chain.push(doc);
            }
        }
    }
    chain
}

fn hover_move(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    next_el: Option<Local<'_, v8::Object>>,
    x: f64,
    y: f64,
) {
    let screen = compute_screen_xy(scope, global, x, y);
    let prev = get_obj(scope, global, "__diting_hoverEl");
    let same = match (prev, next_el) {
        (None, None) => true,
        (Some(p), Some(n)) => p.same_value(n.into()),
        _ => false,
    };
    if same {
        return;
    }
    let fireable = prev.filter(|p| {
        get_prop(scope, *p, "isConnected")
            .map(|v| !v.is_false())
            .unwrap_or(true)
    });
    let next_val: Local<v8::Value> = next_el
        .map(|n| n.into())
        .unwrap_or_else(|| v8::null(scope).into());
    set_prop(scope, global, "__diting_hoverEl", next_val);
    let fv: Local<v8::Value> = fireable
        .map(|p| p.into())
        .unwrap_or_else(|| v8::null(scope).into());
    let _ =
        diting_webidl::global_priv_call(scope, global, b"diting#g:setHoverTree", &[fv, next_val]);
    let a_chain = fireable.map(|p| ht_chain(scope, p)).unwrap_or_default();
    let b_chain = next_el.map(|n| ht_chain(scope, n)).unwrap_or_default();
    if a_chain.is_empty() && b_chain.is_empty() {
        return;
    }
    let mut shared = 0;
    while shared < a_chain.len()
        && shared < b_chain.len()
        && a_chain[a_chain.len() - 1 - shared]
            .same_value(b_chain[b_chain.len() - 1 - shared].into())
    {
        shared += 1;
    }
    let leave = &a_chain[..a_chain.len() - shared];
    let enter = &b_chain[..b_chain.len() - shared];
    let same_doc = !a_chain.is_empty()
        && !b_chain.is_empty()
        && a_chain
            .last()
            .unwrap()
            .same_value((*b_chain.last().unwrap()).into());
    let rt_leave = if same_doc { next_el } else { None };
    let rt_enter = if same_doc { fireable } else { None };
    let ac = fireable
        .map(|p| map_to_el_frame(scope, global, p, x, y))
        .unwrap_or((x, y));
    let bc = next_el
        .map(|n| map_to_el_frame(scope, global, n, x, y))
        .unwrap_or((x, y));

    for fam in 0..2 {
        let is_ptr = fam == 0;
        let (out_k, over_k, leave_k, enter_k) = if is_ptr {
            ("pointerout", "pointerover", "pointerleave", "pointerenter")
        } else {
            ("mouseout", "mouseover", "mouseleave", "mouseenter")
        };
        if let Some(p) = fireable {
            let fsc = frame_scope_of(scope, global, p);
            let ac_coords = MouseEventCoords::new(ac.0, ac.1, screen, (0, 0));
            in_frame_scope(scope, global, fsc, |s, win| {
                if let Some(ev) = build_pointer_or_mouse_ev(
                    s, global, is_ptr, out_k, true, true, true, win, ac_coords, 0, 0, 0, 0,
                    rt_leave,
                ) {
                    let _ = dispatch_native_event(s, global, p, ev);
                }
            });
            for &el in leave {
                let fsc = frame_scope_of(scope, global, el);
                in_frame_scope(scope, global, fsc, |s, win| {
                    if let Some(ev) = build_pointer_or_mouse_ev(
                        s, global, is_ptr, leave_k, false, false, true, win, ac_coords, 0, 0, 0, 0,
                        rt_leave,
                    ) {
                        let _ = dispatch_native_event(s, global, el, ev);
                    }
                });
            }
        }
        if let Some(n) = next_el {
            let fsc = frame_scope_of(scope, global, n);
            let bc_coords = MouseEventCoords::new(bc.0, bc.1, screen, (0, 0));
            in_frame_scope(scope, global, fsc, |s, win| {
                if let Some(ev) = build_pointer_or_mouse_ev(
                    s, global, is_ptr, over_k, true, true, true, win, bc_coords, 0, 0, 0, 0,
                    rt_enter,
                ) {
                    let _ = dispatch_native_event(s, global, n, ev);
                }
            });
            for &el in enter.iter().rev() {
                let fsc = frame_scope_of(scope, global, el);
                in_frame_scope(scope, global, fsc, |s, win| {
                    if let Some(ev) = build_pointer_or_mouse_ev(
                        s, global, is_ptr, enter_k, false, false, true, win, bc_coords, 0, 0, 0, 0,
                        rt_enter,
                    ) {
                        let _ = dispatch_native_event(s, global, el, ev);
                    }
                });
            }
        }
    }
}

fn is_disabled_form_ctrl(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> bool {
    get_fn(scope, global, "_isFormControlDisabled")
        .and_then(|f| f.call(scope, global.into(), &[el.into()]))
        .is_some_and(|v| v.boolean_value(scope))
}

fn retarget_if_inert<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'s, v8::Object>,
) -> Local<'s, v8::Object> {
    if let Some(rep) =
        diting_webidl::global_priv_call(scope, global, b"diting#g:hitInertTarget", &[el.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        return rep;
    }
    el
}

fn press_active(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Option<Local<'_, v8::Object>>,
) {
    let prev: Local<v8::Value> = get_obj(scope, global, "__diting_activeEl")
        .map(|o| o.into())
        .unwrap_or_else(|| v8::null(scope).into());
    let next: Local<v8::Value> = el
        .map(|o| o.into())
        .unwrap_or_else(|| v8::null(scope).into());
    set_prop(scope, global, "__diting_activeEl", next);
    let _ =
        diting_webidl::global_priv_call(scope, global, b"diting#g:setActiveTree", &[prev, next]);
}

impl JsRuntime {
    /// Dispatch a coordinate mouse event (`Down` / `Move` / `Up`) natively via
    /// V8 APIs (replaces `INPUT_HELPERS` + `mouse_down_js`/`mouse_move_js`/`mouse_up_js`
    /// for non-CDP `click_xy` and `drag_xy`).
    pub fn dispatch_mouse_event_native(
        &mut self,
        ev: NativeMouseEvent,
        timeout: Duration,
    ) -> Result<(), String> {
        self.heal_before_entry();
        let token = self.arm_watchdog(timeout);
        self.runtime.with_active_scope(|scope| {
            v8::tc_scope!(let tc, scope);
            let global = tc.get_current_context().global(tc);
            let doc = get_obj(tc, global, "document");

            match ev.kind {
                NativeMouseKind::Down => {
                    if ev.button_code == 0 && resize_handle_mouse_down(tc, global, ev.x, ev.y) {
                        return;
                    }
                    if ev.button_code == 0 && scrollbar_mouse_down(tc, global, ev.x, ev.y) {
                        if !get_obj(tc, global, "__diting_mouse_down")
                            .is_some_and(|m| get_bool(tc, m, "thumb"))
                        {
                            let md = v8::Object::new(tc);
                            let tv = v8::Boolean::new(tc, true);
                            let zv = v8::Integer::new(tc, 0);
                            set_prop(tc, md, "scrollbar", tv.into());
                            set_prop(tc, md, "button", zv.into());
                            set_prop(tc, global, "__diting_mouse_down", md.into());
                        }
                        return;
                    }
                    let hit = hit_target(tc, global, ev.x, ev.y);
                    let target = hit
                        .map(|(e, _, _)| e)
                        .or_else(|| {
                            diting_webidl::global_priv_get(tc, global, b"diting#g:clickTarget")
                                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        })
                        .or_else(|| doc.and_then(|d| get_obj(tc, d, "activeElement")))
                        .or_else(|| doc.and_then(|d| get_obj(tc, d, "body")));
                    let Some(raw_target) = target else {
                        return;
                    };
                    let target = retarget_if_inert(tc, global, raw_target);
                    let target_is_doc =
                        get_prop(tc, target, "nodeType").and_then(|v| v.int32_value(tc)) == Some(9);
                    let (ex, ey) = hit.map(|(_, hx, hy)| (hx, hy)).unwrap_or((ev.x, ev.y));
                    let screen = compute_screen_xy(tc, global, ev.x, ev.y);
                    let movement = track_movement_xy(tc, global, ev.x, ev.y, false);
                    let coords = MouseEventCoords::new(ex, ey, screen, movement);
                    hover_move(
                        tc,
                        global,
                        if target_is_doc { None } else { Some(target) },
                        ev.x,
                        ev.y,
                    );
                    if !target_is_doc {
                        press_active(tc, global, Some(target));
                    }
                    diting_webidl::global_priv_set(
                        tc,
                        global,
                        b"diting#g:clickTarget",
                        target.into(),
                    );
                    let md = v8::Object::new(tc);
                    let btn_v = v8::Integer::new(tc, ev.button_code as i32);
                    let cc_v = v8::Integer::new(tc, ev.click_count as i32);
                    set_prop(tc, md, "target", target.into());
                    set_prop(tc, md, "button", btn_v.into());
                    set_prop(tc, md, "clickCount", cc_v.into());
                    set_prop(tc, global, "__diting_mouse_down", md.into());

                    let fsc = frame_scope_of(tc, global, target);
                    in_frame_scope(tc, global, fsc, |s, win| {
                        let pd_ok = build_pointer_or_mouse_ev(
                            s,
                            global,
                            true,
                            "pointerdown",
                            true,
                            true,
                            true,
                            win,
                            coords,
                            ev.button_code,
                            ev.buttons,
                            ev.click_count,
                            ev.modifiers,
                            None,
                        )
                        .is_some_and(|pd| dispatch_native_event(s, global, target, pd));
                        if ev.button_code == 0 {
                            let xv = v8::Number::new(s, ev.x);
                            let yv = v8::Number::new(s, ev.y);
                            let _ = diting_webidl::global_priv_call(
                                s,
                                global,
                                b"diting#g:lightDismissDown",
                                &[target.into(), xv.into(), yv.into()],
                            );
                        }
                        if pd_ok && !is_disabled_form_ctrl(s, global, target) {
                            let md_ok = build_pointer_or_mouse_ev(
                                s,
                                global,
                                false,
                                "mousedown",
                                true,
                                true,
                                false,
                                win,
                                coords,
                                ev.button_code,
                                ev.buttons,
                                ev.click_count,
                                ev.modifiers,
                                None,
                            )
                            .is_some_and(|m| dispatch_native_event(s, global, target, m));
                            if md_ok {
                                if target_is_doc {
                                    if let Some(ae) = get_obj(s, target, "activeElement") {
                                        let ae_ln =
                                            get_str_opt(s, ae, "localName").unwrap_or_default();
                                        if ae_ln != "body" && ae_ln != "html" {
                                            let _ = call_method(s, ae, "blur", &[]);
                                        }
                                    }
                                } else {
                                    focus_text_entry_or_iframe(s, global, target);
                                    if ev.button_code == 0 {
                                        let is_range = range_mouse_down_ext(s, global, target, ex);
                                        let is_listbox = !is_range
                                            && listbox_select_mouse_down(
                                                s,
                                                global,
                                                target,
                                                ey,
                                                ev.modifiers,
                                            );
                                        if !is_range && !is_listbox {
                                            text_selection_mouse_down(
                                                s, global, win, target, ex, ey,
                                            );
                                        }
                                    }
                                }
                            }
                        }
                    });
                }
                NativeMouseKind::Move => {
                    // Pointer movement ends any active wheel-event target transaction.
                    let nv_null = v8::null(tc);
                    set_prop(tc, global, "__diting_wheel_txn", nv_null.into());
                    if resize_handle_mouse_move(tc, global, ev.x, ev.y) {
                        return;
                    }
                    if let Some(md) = get_obj(tc, global, "__diting_mouse_down") {
                        if get_bool(tc, md, "thumb") {
                            if let Some(el) = get_obj(tc, md, "el") {
                                let axis = get_prop(tc, md, "axis")
                                    .and_then(|v| v.int32_value(tc))
                                    .unwrap_or(1);
                                let start_c = get_prop(tc, md, "startCoord")
                                    .and_then(|v| v.number_value(tc))
                                    .unwrap_or(0.0);
                                let start_s = get_prop(tc, md, "startScroll")
                                    .and_then(|v| v.number_value(tc))
                                    .unwrap_or(0.0);
                                let ratio = get_prop(tc, md, "ratio")
                                    .and_then(|v| v.number_value(tc))
                                    .unwrap_or(1.0);
                                let cur_c = if axis == 0 { ev.x } else { ev.y };
                                let next_s = (start_s + (cur_c - start_c) * ratio).max(0.0);
                                let prop = if axis == 0 { "scrollLeft" } else { "scrollTop" };
                                let prev = get_prop(tc, el, prop)
                                    .and_then(|v| v.number_value(tc))
                                    .unwrap_or(0.0);
                                let tv = v8::Boolean::new(tc, true);
                                let nv = v8::Number::new(tc, next_s);
                                let fv = v8::Boolean::new(tc, false);
                                set_prop(tc, el, "_scrollSuppress", tv.into());
                                set_prop(tc, el, prop, nv.into());
                                set_prop(tc, el, "_scrollSuppress", fv.into());
                                let after = get_prop(tc, el, prop)
                                    .and_then(|v| v.number_value(tc))
                                    .unwrap_or(0.0);
                                if (after - prev).abs() > 1e-6 {
                                    let sv = v8::Boolean::new(tc, true);
                                    set_prop(tc, md, "scrolled", sv.into());
                                    let is_root = get_bool(tc, md, "isRoot");
                                    let ev_t = if is_root {
                                        get_obj(tc, el, "ownerDocument").unwrap_or(el)
                                    } else {
                                        el
                                    };
                                    if let Some(ctor) = get_native_ctor(tc, global, "Event") {
                                        let init = v8::Object::new(tc);
                                        let bub = v8::Boolean::new(tc, is_root);
                                        set_prop(tc, init, "bubbles", bub.into());
                                        let sn = s_val(tc, "scroll");
                                        if let Some(e) =
                                            ctor.new_instance(tc, &[sn.into(), init.into()])
                                        {
                                            let _ = dispatch_native_event(tc, global, ev_t, e);
                                        }
                                    }
                                }
                            }
                            return;
                        }
                    }
                    let one = v8::Integer::new(tc, 1);
                    let cap = diting_webidl::global_priv_call(
                        tc,
                        global,
                        b"diting#g:pointerCaptureFor",
                        &[one.into()],
                    )
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok());
                    let hit = match cap {
                        Some(c) => {
                            let (cx, cy) = map_to_el_frame(tc, global, c, ev.x, ev.y);
                            Some((c, cx, cy))
                        }
                        None => {
                            let raw = hit_target(tc, global, ev.x, ev.y);
                            if ev.buttons != 0 {
                                resolve_iframe_drag_target(tc, global, raw, ev.x, ev.y)
                            } else {
                                raw
                            }
                        }
                    };
                    let target = hit
                        .map(|(e, _, _)| e)
                        .or_else(|| doc.and_then(|d| get_obj(tc, d, "body")));
                    let Some(raw_target) = target else {
                        return;
                    };
                    let target = if cap.is_some() {
                        raw_target
                    } else {
                        retarget_if_inert(tc, global, raw_target)
                    };
                    let target_is_doc =
                        get_prop(tc, target, "nodeType").and_then(|v| v.int32_value(tc)) == Some(9);
                    let (ex, ey) = hit.map(|(_, hx, hy)| (hx, hy)).unwrap_or((ev.x, ev.y));
                    let screen = compute_screen_xy(tc, global, ev.x, ev.y);
                    let movement = track_movement_xy(tc, global, ev.x, ev.y, true);
                    let coords = MouseEventCoords::new(ex, ey, screen, movement);
                    hover_move(
                        tc,
                        global,
                        if target_is_doc { None } else { Some(target) },
                        ev.x,
                        ev.y,
                    );
                    if target_is_doc {
                        let fsc = frame_scope_of(tc, global, target);
                        in_frame_scope(tc, global, fsc, |s, win| {
                            if let Some(mo) = build_pointer_or_mouse_ev(
                                s,
                                global,
                                false,
                                "mouseover",
                                true,
                                true,
                                true,
                                win,
                                coords,
                                0,
                                ev.buttons,
                                0,
                                ev.modifiers,
                                None,
                            ) {
                                let _ = dispatch_native_event(s, global, target, mo);
                            }
                        });
                    }
                    let fsc = frame_scope_of(tc, global, target);
                    in_frame_scope(tc, global, fsc, |s, win| {
                        if let Some(pm) = build_pointer_or_mouse_ev(
                            s,
                            global,
                            true,
                            "pointermove",
                            true,
                            true,
                            true,
                            win,
                            coords,
                            0,
                            ev.buttons,
                            0,
                            ev.modifiers,
                            None,
                        ) {
                            let _ = dispatch_native_event(s, global, target, pm);
                        }
                        if let Some(mm) = build_pointer_or_mouse_ev(
                            s,
                            global,
                            false,
                            "mousemove",
                            true,
                            true,
                            false,
                            win,
                            coords,
                            0,
                            ev.buttons,
                            0,
                            ev.modifiers,
                            None,
                        ) {
                            let _ = dispatch_native_event(s, global, target, mm);
                        }
                        if !range_mouse_move(s, global, ev.buttons, ex) {
                            text_selection_mouse_move(s, global, win, target, ev.buttons, ex, ey);
                        }
                    });
                }
                NativeMouseKind::Up => {
                    if let Some(md) = get_obj(tc, global, "__diting_mouse_down") {
                        if get_bool(tc, md, "resize") {
                            let nv_null = v8::null(tc);
                            set_prop(tc, global, "__diting_mouse_down", nv_null.into());
                            return;
                        }
                        if get_bool(tc, md, "thumb") {
                            let scrolled = get_bool(tc, md, "scrolled");
                            let is_root = get_bool(tc, md, "isRoot");
                            let el = get_obj(tc, md, "el");
                            let nv_null = v8::null(tc);
                            set_prop(tc, global, "__diting_mouse_down", nv_null.into());
                            if scrolled {
                                if let Some(el) = el {
                                    let ev_t = if is_root {
                                        get_obj(tc, el, "ownerDocument").unwrap_or(el)
                                    } else {
                                        el
                                    };
                                    if let Some(ctor) = get_native_ctor(tc, global, "Event") {
                                        let init = v8::Object::new(tc);
                                        let bub = v8::Boolean::new(tc, is_root);
                                        set_prop(tc, init, "bubbles", bub.into());
                                        let sn = s_val(tc, "scrollend");
                                        if let Some(e) =
                                            ctor.new_instance(tc, &[sn.into(), init.into()])
                                        {
                                            let _ = dispatch_native_event(tc, global, ev_t, e);
                                        }
                                    }
                                }
                            }
                            return;
                        }
                    }
                    let one = v8::Integer::new(tc, 1);
                    let cap = diting_webidl::global_priv_call(
                        tc,
                        global,
                        b"diting#g:pointerCaptureFor",
                        &[one.into()],
                    )
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok());
                    let hit = match cap {
                        Some(c) => {
                            let (cx, cy) = map_to_el_frame(tc, global, c, ev.x, ev.y);
                            Some((c, cx, cy))
                        }
                        None => {
                            let raw = hit_target(tc, global, ev.x, ev.y);
                            resolve_iframe_drag_target(tc, global, raw, ev.x, ev.y)
                        }
                    };
                    let target = hit
                        .map(|(e, _, _)| e)
                        .or_else(|| {
                            diting_webidl::global_priv_get(tc, global, b"diting#g:clickTarget")
                                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        })
                        .or_else(|| doc.and_then(|d| get_obj(tc, d, "activeElement")))
                        .or_else(|| doc.and_then(|d| get_obj(tc, d, "body")));
                    let Some(raw_target) = target else {
                        return;
                    };
                    let target = if cap.is_some() {
                        raw_target
                    } else {
                        retarget_if_inert(tc, global, raw_target)
                    };
                    let target_is_doc =
                        get_prop(tc, target, "nodeType").and_then(|v| v.int32_value(tc)) == Some(9);
                    let (ex, ey) = hit.map(|(_, hx, hy)| (hx, hy)).unwrap_or((ev.x, ev.y));
                    let screen = compute_screen_xy(tc, global, ev.x, ev.y);
                    let movement = track_movement_xy(tc, global, ev.x, ev.y, false);
                    let coords = MouseEventCoords::new(ex, ey, screen, movement);
                    let down = get_obj(tc, global, "__diting_mouse_down");
                    let null_v = v8::null(tc);
                    set_prop(tc, global, "__diting_mouse_down", null_v.into());
                    if down.is_some_and(|d| get_bool(tc, d, "scrollbar")) {
                        return;
                    }
                    hover_move(
                        tc,
                        global,
                        if target_is_doc { None } else { Some(target) },
                        ev.x,
                        ev.y,
                    );
                    press_active(tc, global, None);
                    let fsc = frame_scope_of(tc, global, target);
                    in_frame_scope(tc, global, fsc, |s, win| {
                        if let Some(pu) = build_pointer_or_mouse_ev(
                            s,
                            global,
                            true,
                            "pointerup",
                            true,
                            true,
                            true,
                            win,
                            coords,
                            ev.button_code,
                            0,
                            ev.click_count,
                            ev.modifiers,
                            None,
                        ) {
                            let _ = dispatch_native_event(s, global, target, pu);
                        }
                        if ev.button_code == 0 {
                            let xv = v8::Number::new(s, ev.x);
                            let yv = v8::Number::new(s, ev.y);
                            let hc = v8::Boolean::new(s, cap.is_some());
                            let _ = diting_webidl::global_priv_call(
                                s,
                                global,
                                b"diting#g:lightDismissUp",
                                &[target.into(), xv.into(), yv.into(), hc.into()],
                            );
                        }
                        if !is_disabled_form_ctrl(s, global, target) {
                            if let Some(mu) = build_pointer_or_mouse_ev(
                                s,
                                global,
                                false,
                                "mouseup",
                                true,
                                true,
                                false,
                                win,
                                coords,
                                ev.button_code,
                                0,
                                ev.click_count,
                                ev.modifiers,
                                None,
                            ) {
                                let _ = dispatch_native_event(s, global, target, mu);
                            }
                        }
                        let rd = get_obj(s, global, "__diting_range_down");
                        let nv = v8::null(s);
                        set_prop(s, global, "__diting_range_down", nv.into());
                        if let Some(rd) = rd {
                            if let Some(rel) = get_obj(s, rd, "el") {
                                let old = get_str_opt(s, rd, "old").unwrap_or_default();
                                let cur = get_str_opt(s, rel, "value").unwrap_or_default();
                                if cur != old {
                                    if let Some(ev_ctor) = get_native_ctor(s, global, "Event") {
                                        let kv = s_val(s, "change");
                                        let init = v8::Object::new(s);
                                        let tv = v8::Boolean::new(s, true);
                                        set_prop(s, init, "bubbles", tv.into());
                                        if let Some(cev) =
                                            ev_ctor.new_instance(s, &[kv.into(), init.into()])
                                        {
                                            let cev = mark_trusted(s, global, cev);
                                            let _ = dispatch_native_event(s, global, rel, cev);
                                        }
                                    }
                                }
                            }
                        }
                        let Some(down) = down else {
                            return;
                        };
                        let down_btn = get_prop(s, down, "button")
                            .and_then(|v| v.int32_value(s))
                            .unwrap_or(-1);
                        if down_btn != ev.button_code as i32 {
                            return;
                        }
                        let mut click_target = get_obj(s, down, "target");
                        while let Some(ct) = click_target {
                            if ct.same_value(target.into())
                                || call_method(s, ct, "contains", &[target.into()])
                                    .is_some_and(|v| v.boolean_value(s))
                            {
                                break;
                            }
                            click_target = get_obj(s, ct, "parentElement");
                        }
                        let Some(click_target) = click_target else {
                            return;
                        };
                        if is_disabled_form_ctrl(s, global, click_target) {
                            return;
                        }
                        if ev.button_code != 0 {
                            if let Some(aux) = build_pointer_or_mouse_ev(
                                s,
                                global,
                                true,
                                "auxclick",
                                true,
                                true,
                                true,
                                win,
                                coords,
                                ev.button_code,
                                0,
                                ev.click_count,
                                ev.modifiers,
                                None,
                            ) {
                                let _ = dispatch_native_event(s, global, click_target, aux);
                            }
                            return;
                        }
                        if let Some(click) = build_pointer_or_mouse_ev(
                            s,
                            global,
                            true,
                            "click",
                            true,
                            true,
                            true,
                            win,
                            coords,
                            0,
                            0,
                            ev.click_count,
                            ev.modifiers,
                            None,
                        ) {
                            if let Some(dt) = diting_webidl::global_priv_get(
                                s,
                                global,
                                b"diting#g:dispatchTrustedClick",
                            )
                            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                            {
                                let multi = v8::Boolean::new(s, ev.click_count >= 3);
                                let _ = dt.call(
                                    s,
                                    global.into(),
                                    &[click_target.into(), click.into(), multi.into()],
                                );
                            } else {
                                let _ = dispatch_native_event(s, global, click_target, click);
                            }
                        }
                        if ev.click_count == 2 {
                            if let Some(dbl) = build_pointer_or_mouse_ev(
                                s,
                                global,
                                false,
                                "dblclick",
                                true,
                                true,
                                false,
                                win,
                                coords,
                                0,
                                0,
                                2,
                                ev.modifiers,
                                None,
                            ) {
                                let _ = dispatch_native_event(s, global, click_target, dbl);
                            }
                        }
                    });
                    if cap.is_some() {
                        let one = v8::Integer::new(tc, 1);
                        let _ = diting_webidl::global_priv_call(
                            tc,
                            global,
                            b"diting#g:pointerCaptureRelease",
                            &[one.into()],
                        );
                    }
                }
            }
            if tc.has_caught() {
                tc.reset();
            }
        });
        let fired = self.disarm_watchdog(token);
        if fired {
            return Err("mouse event timed out".to_string());
        }
        Ok(())
    }
}
