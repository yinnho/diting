//! Native mouse/touch form-control, CSS `resize` corner drag, range slider drag,
//! listbox `<select>` selection, and pointer text-selection drag helpers.
//!
//! Split partner of `native_mouse.rs` and `native_touch_wheel.rs`.

use v8::Local;

use super::native_interact::{dispatch_native_event, mark_trusted, set_field_value};
use super::native_mouse::{get_native_ctor, hit_target};
use super::subresource_boot::{
    call_method, el_get_attr, get_bool, get_fn, get_obj, get_prop, get_str_opt, s_val, set_prop,
};

fn dispatch_trusted_form_ev(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    name: &str,
    composed: bool,
) {
    if let Some(ev_ctor) = get_native_ctor(scope, global, "Event") {
        let kv = s_val(scope, name);
        let init = v8::Object::new(scope);
        let tv = v8::Boolean::new(scope, true);
        let cv = v8::Boolean::new(scope, composed);
        set_prop(scope, init, "bubbles", tv.into());
        set_prop(scope, init, "composed", cv.into());
        if let Some(ev) = ev_ctor.new_instance(scope, &[kv.into(), init.into()]) {
            let ev = mark_trusted(scope, global, ev);
            let _ = dispatch_native_event(scope, global, el, ev);
        }
    }
}

fn update_range_value_from_x(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    t: Local<'_, v8::Object>,
    x: f64,
    always_fire_input: bool,
) -> Option<String> {
    v8::tc_scope!(let tc, scope);
    let r = call_method(tc, t, "getBoundingClientRect", &[])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let width = get_prop(tc, r, "width")
        .and_then(|v| v.number_value(tc))
        .unwrap_or(0.0);
    if width <= 0.0 {
        return None;
    }
    let left = get_prop(tc, r, "left")
        .and_then(|v| v.number_value(tc))
        .unwrap_or(0.0);
    let min = get_str_opt(tc, t, "min")
        .and_then(|s| s.trim().parse::<f64>().ok())
        .filter(|v| v.is_finite())
        .unwrap_or(0.0);
    let max = get_str_opt(tc, t, "max")
        .and_then(|s| s.trim().parse::<f64>().ok())
        .filter(|v| v.is_finite() && *v >= min)
        .unwrap_or(min.max(100.0));
    let step = get_str_opt(tc, t, "step")
        .and_then(|s| s.trim().parse::<f64>().ok())
        .filter(|v| v.is_finite() && *v > 0.0)
        .unwrap_or(1.0);
    let thumb = 7.0;
    let span = (width - thumb * 2.0).max(1.0);
    let frac = ((x - left - thumb) / span).clamp(0.0, 1.0);
    let raw = min + frac * (max - min);
    let v = (min + ((raw - min) / step).round() * step).clamp(min, max);
    let old = get_str_opt(tc, t, "value").unwrap_or_default();
    let new_s = v.to_string();
    if always_fire_input || new_s != old {
        let v_str = s_val(tc, &new_s);
        set_field_value(tc, global, t, "value", v_str.into());
        dispatch_trusted_form_ev(tc, global, t, "input", true);
    }
    if tc.has_caught() {
        tc.reset();
    }
    Some(old)
}

pub(super) fn range_mouse_down_ext(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    t: Local<'_, v8::Object>,
    x: f64,
) -> bool {
    if get_str_opt(scope, t, "localName").as_deref() != Some("input")
        || get_bool(scope, t, "disabled")
    {
        return false;
    }
    if !el_get_attr(scope, t, "type")
        .unwrap_or_default()
        .eq_ignore_ascii_case("range")
    {
        return false;
    }
    let Some(old) = update_range_value_from_x(scope, global, t, x, true) else {
        return false;
    };
    let rd = v8::Object::new(scope);
    let old_v = s_val(scope, &old);
    set_prop(scope, rd, "el", t.into());
    set_prop(scope, rd, "old", old_v.into());
    set_prop(scope, global, "__diting_range_down", rd.into());
    true
}

pub(super) fn range_mouse_move(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    buttons: u64,
    x: f64,
) -> bool {
    if (buttons & 1) == 0 {
        return false;
    }
    let Some(rd) = get_obj(scope, global, "__diting_range_down") else {
        return false;
    };
    let Some(el) = get_obj(scope, rd, "el") else {
        return false;
    };
    let _ = update_range_value_from_x(scope, global, el, x, false);
    true
}

/// Handle mousedown on a CSS `resize: both | horizontal | vertical | inline | block`
/// bottom-right corner handle (16×16px). Returns `true` if a resize drag was armed.
pub(super) fn resize_handle_mouse_down(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    x: f64,
    y: f64,
) -> bool {
    let Some((target, ex, ey)) = hit_target(scope, global, x, y) else {
        return false;
    };
    let win = get_obj(scope, target, "ownerDocument")
        .and_then(|d| get_obj(scope, d, "defaultView"))
        .unwrap_or_else(|| Local::new(scope, global));
    let mut cur = Some(target);
    for _ in 0..8 {
        let Some(el) = cur else { break };
        let ln = get_str_opt(scope, el, "localName").unwrap_or_default();
        if ln == "html" || ln == "body" {
            break;
        }
        v8::tc_scope!(let tc, scope);
        let cs = call_method(tc, win, "getComputedStyle", &[el.into()])
            .or_else(|| {
                get_fn(tc, global, "getComputedStyle")
                    .and_then(|f| f.call(tc, global.into(), &[el.into()]))
            })
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
        if tc.has_caught() {
            tc.reset();
        }
        if let Some(cs) = cs {
            let rz = get_str_opt(tc, cs, "resize")
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase();
            let resizable = matches!(
                rz.as_str(),
                "both" | "horizontal" | "vertical" | "inline" | "block"
            );
            if resizable {
                let ov_x = get_str_opt(tc, cs, "overflowX").unwrap_or_default();
                let ov_y = get_str_opt(tc, cs, "overflowY").unwrap_or_default();
                let ov_ok = ln == "textarea"
                    || (ov_x != "visible" && !ov_x.is_empty())
                    || (ov_y != "visible" && !ov_y.is_empty());
                if ov_ok {
                    if let Some(rect) = call_method(tc, el, "getBoundingClientRect", &[])
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        let right = get_prop(tc, rect, "right")
                            .and_then(|v| v.number_value(tc))
                            .unwrap_or(0.0);
                        let bottom = get_prop(tc, rect, "bottom")
                            .and_then(|v| v.number_value(tc))
                            .unwrap_or(0.0);
                        let width = get_prop(tc, rect, "width")
                            .and_then(|v| v.number_value(tc))
                            .unwrap_or(0.0);
                        let height = get_prop(tc, rect, "height")
                            .and_then(|v| v.number_value(tc))
                            .unwrap_or(0.0);
                        if width > 0.0
                            && height > 0.0
                            && ex >= right - 16.0
                            && ex <= right + 1.0
                            && ey >= bottom - 16.0
                            && ey <= bottom + 1.0
                        {
                            let md = v8::Object::new(tc);
                            let tv = v8::Boolean::new(tc, true);
                            let mode_v = s_val(tc, &rz);
                            let sx_v = v8::Number::new(tc, x);
                            let sy_v = v8::Number::new(tc, y);
                            let sw_v = v8::Number::new(tc, width);
                            let sh_v = v8::Number::new(tc, height);
                            let btn_v = v8::Integer::new(tc, 0);
                            set_prop(tc, md, "resize", tv.into());
                            set_prop(tc, md, "el", el.into());
                            set_prop(tc, md, "mode", mode_v.into());
                            set_prop(tc, md, "startX", sx_v.into());
                            set_prop(tc, md, "startY", sy_v.into());
                            set_prop(tc, md, "startW", sw_v.into());
                            set_prop(tc, md, "startH", sh_v.into());
                            set_prop(tc, md, "button", btn_v.into());
                            set_prop(tc, global, "__diting_mouse_down", md.into());
                            return true;
                        }
                    }
                }
            }
        }
        cur = get_obj(tc, el, "parentElement");
    }
    false
}

/// Apply CSS `resize` drag deltas on `mousemove`. Returns `true` if a resize
/// drag consumed the move event.
pub(super) fn resize_handle_mouse_move(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    x: f64,
    y: f64,
) -> bool {
    let Some(md) = get_obj(scope, global, "__diting_mouse_down") else {
        return false;
    };
    if !get_bool(scope, md, "resize") {
        return false;
    }
    let Some(el) = get_obj(scope, md, "el") else {
        return true;
    };
    let Some(style) = get_obj(scope, el, "style") else {
        return true;
    };
    let mode = get_str_opt(scope, md, "mode").unwrap_or_default();
    let sx = get_prop(scope, md, "startX")
        .and_then(|v| v.number_value(scope))
        .unwrap_or(x);
    let sy = get_prop(scope, md, "startY")
        .and_then(|v| v.number_value(scope))
        .unwrap_or(y);
    let sw = get_prop(scope, md, "startW")
        .and_then(|v| v.number_value(scope))
        .unwrap_or(100.0);
    let sh = get_prop(scope, md, "startH")
        .and_then(|v| v.number_value(scope))
        .unwrap_or(100.0);
    if matches!(mode.as_str(), "both" | "horizontal" | "inline") {
        let nw = (sw + (x - sx)).max(16.0);
        let wv = s_val(scope, &format!("{nw}px"));
        set_prop(scope, style, "width", wv.into());
    }
    if matches!(mode.as_str(), "both" | "vertical" | "block") {
        let nh = (sh + (y - sy)).max(16.0);
        let hv = s_val(scope, &format!("{nh}px"));
        set_prop(scope, style, "height", hv.into());
    }
    true
}

fn find_listbox_select<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    target: Local<'_, v8::Object>,
) -> Option<(Local<'s, v8::Object>, Option<Local<'s, v8::Object>>)> {
    let target = Local::new(scope, target);
    let ln = get_str_opt(scope, target, "localName").unwrap_or_default();
    let (sel, opt) = if ln == "select" {
        (target, None)
    } else if ln == "option" {
        let mut cur = get_obj(scope, target, "parentElement");
        let mut found = None;
        for _ in 0..8 {
            let Some(p) = cur else { break };
            if get_str_opt(scope, p, "localName").as_deref() == Some("select") {
                found = Some(p);
                break;
            }
            cur = get_obj(scope, p, "parentElement");
        }
        (found?, Some(target))
    } else {
        return None;
    };
    let mult = el_get_attr(scope, sel, "multiple").is_some();
    let sz = el_get_attr(scope, sel, "size")
        .and_then(|s| s.trim().parse::<u32>().ok())
        .unwrap_or(0);
    if !mult && sz <= 1 {
        return None;
    }
    Some((sel, opt))
}

fn pick_listbox_option_index<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    sel: Local<'_, v8::Object>,
    opt_hint: Option<Local<'_, v8::Object>>,
    client_y: f64,
) -> Option<(Local<'s, v8::Object>, u32)> {
    let opts = get_obj(scope, sel, "options")?;
    let len = get_prop(scope, opts, "length")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    if len == 0 {
        return None;
    }
    if let Some(opt) = opt_hint {
        for i in 0..len {
            if let Some(o) = opts
                .get_index(scope, i)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if o.strict_equals(opt.into()) {
                    return Some((o, i));
                }
            }
        }
    }
    let rect = call_method(scope, sel, "getBoundingClientRect", &[])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let top = get_prop(scope, rect, "top")
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    let height = get_prop(scope, rect, "height")
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    if height <= 0.0 {
        return None;
    }
    let scroll_top = get_prop(scope, sel, "scrollTop")
        .and_then(|v| v.number_value(scope))
        .filter(|v| v.is_finite())
        .unwrap_or(0.0);
    let row_h = 18.0;
    let rel_y = (client_y - (top + 1.0) + scroll_top).max(0.0);
    let idx = (rel_y / row_h).floor() as u32;
    let idx = idx.min(len - 1);
    let opt = opts
        .get_index(scope, idx)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    Some((opt, idx))
}

/// Handle mouse click on a listbox `<select>` (`multiple` or `size > 1`),
/// updating option selection + dirtiness (`_selected`) and firing `input`/`change`.
pub(super) fn listbox_select_mouse_down(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    target: Local<'_, v8::Object>,
    client_y: f64,
    modifiers: u64,
) -> bool {
    let Some((sel, opt_hint)) = find_listbox_select(scope, target) else {
        return false;
    };
    if get_bool(scope, sel, "disabled") {
        return true;
    }
    let Some((opt, idx)) = pick_listbox_option_index(scope, sel, opt_hint, client_y) else {
        return true;
    };
    if get_bool(scope, opt, "disabled") {
        return true;
    }
    let mult = el_get_attr(scope, sel, "multiple").is_some();
    let toggle_mod = (modifiers & 0b0110) != 0; // Ctrl or Meta
    let opts = get_obj(scope, sel, "options");
    let len = opts
        .and_then(|o| get_prop(scope, o, "length"))
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let mut changed = false;
    if mult && toggle_mod {
        let next = !get_bool(scope, opt, "selected");
        let nv = v8::Boolean::new(scope, next);
        set_prop(scope, opt, "selected", nv.into());
        changed = true;
    } else {
        if let Some(opts) = opts {
            let fl = v8::Boolean::new(scope, false);
            for i in 0..len {
                if i == idx {
                    continue;
                }
                if let Some(o) = opts
                    .get_index(scope, i)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    if get_bool(scope, o, "selected") {
                        set_prop(scope, o, "selected", fl.into());
                        changed = true;
                    }
                }
            }
        }
        let was_sel = get_bool(scope, opt, "selected");
        // Always assign `opt.selected = true` so HTML option dirtiness is set
        // even when clicking an already-selected option.
        let tr = v8::Boolean::new(scope, true);
        set_prop(scope, opt, "selected", tr.into());
        if !was_sel {
            changed = true;
        }
    }
    if changed {
        dispatch_trusted_form_ev(scope, global, sel, "input", true);
        dispatch_trusted_form_ev(scope, global, sel, "change", false);
    }
    true
}

/// Handle touch tap on a listbox `<select>` (`multiple` toggles without
/// deselecting other options).
pub(super) fn listbox_select_touch_tap(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    target: Local<'_, v8::Object>,
    client_y: f64,
) -> bool {
    let Some((sel, opt_hint)) = find_listbox_select(scope, target) else {
        return false;
    };
    if get_bool(scope, sel, "disabled") {
        return true;
    }
    let Some((opt, idx)) = pick_listbox_option_index(scope, sel, opt_hint, client_y) else {
        return true;
    };
    if get_bool(scope, opt, "disabled") {
        return true;
    }
    let mult = el_get_attr(scope, sel, "multiple").is_some();
    if mult {
        let next = !get_bool(scope, opt, "selected");
        let nv = v8::Boolean::new(scope, next);
        set_prop(scope, opt, "selected", nv.into());
        dispatch_trusted_form_ev(scope, global, sel, "input", true);
        dispatch_trusted_form_ev(scope, global, sel, "change", false);
    } else {
        let opts = get_obj(scope, sel, "options");
        let len = opts
            .and_then(|o| get_prop(scope, o, "length"))
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0);
        let mut changed = !get_bool(scope, opt, "selected");
        if let Some(opts) = opts {
            let fl = v8::Boolean::new(scope, false);
            for i in 0..len {
                if i == idx {
                    continue;
                }
                if let Some(o) = opts
                    .get_index(scope, i)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    if get_bool(scope, o, "selected") {
                        set_prop(scope, o, "selected", fl.into());
                        changed = true;
                    }
                }
            }
        }
        let tr = v8::Boolean::new(scope, true);
        set_prop(scope, opt, "selected", tr.into());
        if changed {
            dispatch_trusted_form_ev(scope, global, sel, "input", true);
            dispatch_trusted_form_ev(scope, global, sel, "change", false);
        }
    }
    true
}

fn find_selectable_text_caret<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    win: Local<'_, v8::Object>,
    global: Local<'_, v8::Object>,
    target: Local<'_, v8::Object>,
    x: f64,
    _y: f64,
) -> Option<(Local<'s, v8::Object>, i32)> {
    let nt = get_prop(scope, target, "nodeType")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if nt != 1 {
        return None;
    }
    let ln = get_str_opt(scope, target, "localName").unwrap_or_default();
    if matches!(
        ln.as_str(),
        "input" | "textarea" | "select" | "option" | "button" | "iframe" | "html" | "body"
    ) {
        return None;
    }
    {
        v8::tc_scope!(let tc, scope);
        let cs = call_method(tc, win, "getComputedStyle", &[target.into()])
            .or_else(|| {
                get_fn(tc, global, "getComputedStyle")
                    .and_then(|f| f.call(tc, global.into(), &[target.into()]))
            })
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
        if tc.has_caught() {
            tc.reset();
        }
        if let Some(cs) = cs {
            let us = get_str_opt(tc, cs, "userSelect").unwrap_or_default();
            if us.trim().eq_ignore_ascii_case("none") {
                return None;
            }
        }
    }
    let mut stack = vec![Local::new(scope, target)];
    let mut text_node: Option<Local<'s, v8::Object>> = None;
    let mut visited = 0usize;
    while let Some(cur) = stack.pop() {
        visited += 1;
        if visited > 64 {
            break;
        }
        let Some(cn) = get_obj(scope, cur, "childNodes") else {
            continue;
        };
        let len = get_prop(scope, cn, "length")
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0);
        for i in 0..len {
            let Some(child) = cn
                .get_index(scope, i)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                continue;
            };
            let cnt = get_prop(scope, child, "nodeType")
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(0);
            if cnt == 3 {
                let txt = get_str_opt(scope, child, "nodeValue").unwrap_or_default();
                if !txt.trim().is_empty() {
                    text_node = Some(child);
                    break;
                }
            }
        }
        if text_node.is_some() {
            break;
        }
        for i in (0..len).rev() {
            if let Some(child) = cn
                .get_index(scope, i)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let cnt = get_prop(scope, child, "nodeType")
                    .and_then(|v| v.int32_value(scope))
                    .unwrap_or(0);
                if cnt == 1 {
                    let cln = get_str_opt(scope, child, "localName").unwrap_or_default();
                    if !matches!(
                        cln.as_str(),
                        "input" | "textarea" | "select" | "script" | "style"
                    ) {
                        stack.push(child);
                    }
                }
            }
        }
    }
    let tn = text_node?;
    let utf16_len = get_prop(scope, tn, "nodeValue")
        .and_then(|v| v.to_string(scope))
        .map(|s| s.length() as i32)
        .unwrap_or(0);
    if utf16_len <= 0 {
        return None;
    }
    let offset = if let Some(rect) = call_method(scope, target, "getBoundingClientRect", &[])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let left = get_prop(scope, rect, "left")
            .and_then(|v| v.number_value(scope))
            .unwrap_or(0.0);
        let width = get_prop(scope, rect, "width")
            .and_then(|v| v.number_value(scope))
            .unwrap_or(0.0);
        if width > 0.0 {
            let frac = ((x - left) / width).clamp(0.0, 1.0);
            (frac * f64::from(utf16_len)).round() as i32
        } else {
            0
        }
    } else {
        0
    };
    Some((tn, offset.clamp(0, utf16_len)))
}

pub(super) fn text_selection_mouse_down(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    target: Local<'_, v8::Object>,
    ex: f64,
    ey: f64,
) {
    let Some((node, offset)) = find_selectable_text_caret(scope, win, global, target, ex, ey)
    else {
        return;
    };
    let Some(sel) = call_method(scope, win, "getSelection", &[])
        .or_else(|| {
            get_fn(scope, global, "getSelection").and_then(|f| f.call(scope, global.into(), &[]))
        })
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let off_v = v8::Integer::new(scope, offset);
    v8::tc_scope!(let tc, scope);
    let _ = call_method(tc, sel, "collapse", &[node.into(), off_v.into()]);
    if tc.has_caught() {
        tc.reset();
        return;
    }
    if let Some(md) = get_obj(tc, global, "__diting_mouse_down") {
        let drag = v8::Object::new(tc);
        set_prop(tc, drag, "sel", sel.into());
        set_prop(tc, drag, "anchorNode", node.into());
        set_prop(tc, drag, "anchorOffset", off_v.into());
        set_prop(tc, md, "textDrag", drag.into());
    }
}

pub(super) fn text_selection_mouse_move(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    target: Local<'_, v8::Object>,
    buttons: u64,
    ex: f64,
    ey: f64,
) {
    if (buttons & 1) == 0 {
        return;
    }
    let Some(md) = get_obj(scope, global, "__diting_mouse_down") else {
        return;
    };
    let Some(drag) = get_obj(scope, md, "textDrag") else {
        return;
    };
    let Some(sel) = get_obj(scope, drag, "sel") else {
        return;
    };
    let Some((node, offset)) = find_selectable_text_caret(scope, win, global, target, ex, ey)
    else {
        return;
    };
    let off_v = v8::Integer::new(scope, offset);
    v8::tc_scope!(let tc, scope);
    let _ = call_method(tc, sel, "extend", &[node.into(), off_v.into()]);
    if tc.has_caught() {
        tc.reset();
    }
}
