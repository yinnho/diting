//! Native keyboard form-control helpers:
//! - Sequential `Tab` / `Shift+Tab` focus traversal with radio-group Tab-stop collapsing
//! - Radio group `Arrow*` cycling in document tree order with `scrollIntoView`
//! - `<select>` `ArrowDown`/`ArrowUp` and prefix type-ahead
//! - HTML §4.10.21.2 implicit form submission on `Enter`
//! - Raw edit buffer & caret helpers for `<input type="number"|"email">`
//! - Spacebar `:active` tracking and guarded `keyup` activation
//!
//! Split partner of `native_keyboard.rs`.

use v8::Local;

use super::native_interact::{dispatch_native_event, mark_trusted};
use super::native_keyboard::{dispatch_native, resolve_active};
use super::native_keyboard_edit::{
    dispatch_synthetic_activation_click, handle_contenteditable_caret_key,
    handle_text_control_caret_key, is_space_activatable,
};
use super::native_mouse::get_native_ctor;
use super::subresource_boot::{
    call_method, el_get_attr, get_bool, get_fn, get_obj, get_prop, get_str_opt, s_val, set_prop,
};

fn elem_priv_get<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    el: Local<'_, v8::Object>,
    key: &[u8],
) -> Option<Local<'s, v8::Value>> {
    let ks = v8::String::new_from_one_byte(scope, key, v8::NewStringType::Internalized)?;
    let pk = v8::Private::for_api(scope, Some(ks));
    el.get_private(scope, pk)
        .filter(|v| !v.is_undefined() && !v.is_null())
}

fn elem_priv_set(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    key: &[u8],
    val: Local<'_, v8::Value>,
) {
    if let Some(ks) = v8::String::new_from_one_byte(scope, key, v8::NewStringType::Internalized) {
        let pk = v8::Private::for_api(scope, Some(ks));
        let _ = el.set_private(scope, pk, val);
    }
}

pub(super) fn is_raw_edit_input(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
) -> bool {
    if get_str_opt(scope, el, "localName").as_deref() != Some("input") {
        return false;
    }
    let ty = el_get_attr(scope, el, "type")
        .unwrap_or_else(|| "text".to_string())
        .to_ascii_lowercase();
    matches!(ty.as_str(), "number" | "email")
}

pub(super) fn get_edit_utf16_val(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
) -> Vec<u16> {
    if is_raw_edit_input(scope, el) {
        if let Some(rv) = elem_priv_get(scope, el, b"diting#rawEditVal").filter(|v| v.is_string()) {
            if let Some(s) = rv.to_string(scope) {
                let mut buf = vec![0u16; s.length()];
                s.write_v2(scope, 0, &mut buf, v8::WriteFlags::empty());
                return buf;
            }
        }
    }
    let Some(v) = get_prop(scope, el, "value").filter(|v| !v.is_null_or_undefined()) else {
        return Vec::new();
    };
    let Some(s) = v.to_string(scope) else {
        return Vec::new();
    };
    let mut buf = vec![0u16; s.length()];
    s.write_v2(scope, 0, &mut buf, v8::WriteFlags::empty());
    buf
}

pub(super) fn edit_sel_bounds(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    len: usize,
) -> (usize, usize) {
    let ss = get_prop(scope, el, "selectionStart")
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| v.int32_value(scope));
    let se = get_prop(scope, el, "selectionEnd")
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| v.int32_value(scope));
    if let (Some(s), Some(e)) = (ss, se) {
        let su = (s.max(0) as usize).min(len);
        let eu = (e.max(0) as usize).min(len).max(su);
        return (su, eu);
    }
    if let Some(c) = elem_priv_get(scope, el, b"diting#editCaret")
        .and_then(|v| v.int32_value(scope))
        .map(|n| (n.max(0) as usize).min(len))
    {
        return (c, c);
    }
    (len, len)
}

pub(super) fn set_edit_sel_caret(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    pos: usize,
) {
    let pv = v8::Integer::new(scope, pos as i32);
    elem_priv_set(scope, el, b"diting#editCaret", pv.into());
    v8::tc_scope!(let tc, scope);
    let p = v8::Integer::new(tc, pos as i32);
    let _ = call_method(tc, el, "setSelectionRange", &[p.into(), p.into()]);
    if tc.has_caught() {
        tc.reset();
    }
}

/// Filter invalid scientific-notation edits on `<input type="number">`:
/// rejects non-numeric characters, multiple `e`/`E`, adjacent signs (`1e-+1`,
/// `1e++1`), or signs outside position 0 / immediately after `e`/`E`, while
/// permitting leading `+`/`-` (`+1e+1`, `-1e+1`), trailing `.` (`1.`), and
/// incomplete exponents (`123e`, `1.e`) so `badInput` validation triggers.
pub(super) fn validate_number_key_edit(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    cur_u16: &[u16],
    s: usize,
    e: usize,
    ins_str: &str,
) -> bool {
    if get_str_opt(scope, el, "localName").as_deref() != Some("input") {
        return true;
    }
    let ty = el_get_attr(scope, el, "type")
        .unwrap_or_else(|| "text".to_string())
        .to_ascii_lowercase();
    if ty != "number" {
        return true;
    }
    if ins_str.is_empty() {
        return true;
    }
    if !ins_str
        .chars()
        .all(|c| c.is_ascii_digit() || matches!(c, '.' | 'e' | 'E' | '+' | '-'))
    {
        return false;
    }
    let ins_u16: Vec<u16> = ins_str.encode_utf16().collect();
    let mut cand_u16 = Vec::with_capacity(cur_u16.len().saturating_sub(e - s) + ins_u16.len());
    cand_u16.extend_from_slice(&cur_u16[..s.min(cur_u16.len())]);
    cand_u16.extend_from_slice(&ins_u16);
    if e < cur_u16.len() {
        cand_u16.extend_from_slice(&cur_u16[e..]);
    }
    let cand = String::from_utf16_lossy(&cand_u16);
    let bytes = cand.as_bytes();
    let mut e_count = 0usize;
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'e' || b == b'E' {
            e_count += 1;
            if e_count > 1 {
                return false;
            }
        } else if b == b'+' || b == b'-' {
            let valid_pos = i == 0 || matches!(bytes[i - 1], b'e' | b'E');
            if !valid_pos {
                return false;
            }
            if bytes.get(i + 1).is_some_and(|&n| n == b'+' || n == b'-') {
                return false;
            }
        }
    }
    true
}

fn dispatch_trusted_ev(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    ev_name: &str,
    composed: bool,
) {
    let Some(ctor) = get_native_ctor(scope, global, "Event") else {
        return;
    };
    let kv = s_val(scope, ev_name);
    let init = v8::Object::new(scope);
    let tv = v8::Boolean::new(scope, true);
    let fv = v8::Boolean::new(scope, false);
    let cv = v8::Boolean::new(scope, composed);
    set_prop(scope, init, "bubbles", tv.into());
    set_prop(scope, init, "cancelable", fv.into());
    set_prop(scope, init, "composed", cv.into());
    if let Some(ev) = ctor.new_instance(scope, &[kv.into(), init.into()]) {
        let ev = mark_trusted(scope, global, ev);
        let _ = dispatch_native_event(scope, global, el, ev);
    }
}

/// HTML §4.10.21.2 Implicit submission on Enter.
pub(super) fn do_implicit_submit_form(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) {
    if get_str_opt(scope, el, "tagName").as_deref() != Some("INPUT") {
        return;
    }
    let Some(form) = get_obj(scope, el, "form") else {
        return;
    };
    let ty = el_get_attr(scope, el, "type")
        .unwrap_or_else(|| "text".to_string())
        .to_ascii_lowercase();
    if matches!(
        ty.as_str(),
        "button" | "reset" | "submit" | "image" | "file" | "range" | "color" | "hidden"
    ) {
        return;
    }
    let is_sub_fn = get_fn(scope, global, "_isSubmitButton");
    let is_dis_fn = get_fn(scope, global, "_isFormControlDisabled");
    let mut default_btn: Option<Local<'_, v8::Object>> = None;
    let mut blocking_count = 0usize;
    if let Some(elems) = get_obj(scope, form, "elements") {
        let len = get_prop(scope, elems, "length")
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0);
        for i in 0..len {
            let Some(c) = elems
                .get_index(scope, i)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                continue;
            };
            if default_btn.is_none()
                && is_sub_fn
                    .and_then(|f| f.call(scope, global.into(), &[c.into()]))
                    .is_some_and(|v| v.boolean_value(scope))
            {
                default_btn = Some(c);
            }
            if get_str_opt(scope, c, "tagName").as_deref() == Some("INPUT") {
                let ct = el_get_attr(scope, c, "type")
                    .unwrap_or_else(|| "text".to_string())
                    .to_ascii_lowercase();
                let is_blocking = matches!(
                    ct.as_str(),
                    "text" | "search" | "url" | "tel" | "email" | "password" | "number"
                ) || !matches!(
                    ct.as_str(),
                    "hidden"
                        | "date"
                        | "month"
                        | "week"
                        | "time"
                        | "datetime-local"
                        | "range"
                        | "color"
                        | "checkbox"
                        | "radio"
                        | "file"
                        | "submit"
                        | "image"
                        | "reset"
                        | "button"
                );
                if is_blocking {
                    blocking_count += 1;
                }
            }
        }
    }
    if let Some(btn) = default_btn {
        let disabled = is_dis_fn
            .and_then(|f| f.call(scope, global.into(), &[btn.into()]))
            .is_some_and(|v| v.boolean_value(scope));
        if disabled {
            return;
        }
        v8::tc_scope!(let tc, scope);
        let _ = call_method(tc, form, "requestSubmit", &[btn.into()]);
        if tc.has_caught() {
            tc.reset();
        }
        return;
    }
    if matches!(
        ty.as_str(),
        "date" | "month" | "week" | "time" | "datetime-local" | "checkbox" | "radio"
    ) {
        return;
    }
    if blocking_count <= 1 {
        v8::tc_scope!(let tc, scope);
        let _ = call_method(tc, form, "requestSubmit", &[]);
        if tc.has_caught() {
            tc.reset();
        }
    }
}

pub(super) fn handle_space_keydown_active(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) {
    if !is_space_activatable(scope, el) {
        return;
    }
    let ln = get_str_opt(scope, el, "localName").unwrap_or_default();
    if ln == "select" {
        return;
    }
    diting_webidl::global_priv_set(scope, global, b"diting#g:spaceActiveEl", el.into());
    let nl = v8::null(scope);
    let tv = v8::Boolean::new(scope, true);
    let _ = diting_webidl::global_priv_call(
        scope,
        global,
        b"diting#g:setActiveTree",
        &[nl.into(), el.into(), tv.into()],
    );
}

pub(super) fn handle_space_keyup_activate(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    active_opt: Option<Local<'_, v8::Object>>,
    up_ok: bool,
) {
    let armed = diting_webidl::global_priv_get(scope, global, b"diting#g:spaceActiveEl")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let nl = v8::null(scope);
    diting_webidl::global_priv_set(scope, global, b"diting#g:spaceActiveEl", nl.into());
    let Some(armed_el) = armed else {
        return;
    };
    let _ = diting_webidl::global_priv_call(
        scope,
        global,
        b"diting#g:setActiveTree",
        &[armed_el.into(), nl.into()],
    );
    if up_ok && active_opt.is_some_and(|cur| cur.same_value(armed_el.into())) {
        dispatch_synthetic_activation_click(scope, global, armed_el);
    }
}

fn is_radio_input(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> bool {
    get_str_opt(scope, el, "localName").as_deref() == Some("input")
        && el_get_attr(scope, el, "type").is_some_and(|t| t.trim().eq_ignore_ascii_case("radio"))
}

fn same_form_owner(a: Option<Local<'_, v8::Object>>, b: Option<Local<'_, v8::Object>>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => x.same_value(y.into()),
        _ => false,
    }
}

fn is_el_disabled(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> bool {
    get_fn(scope, global, "_isFormControlDisabled")
        .and_then(|f| f.call(scope, global.into(), &[el.into()]))
        .is_some_and(|v| v.boolean_value(scope))
}

fn is_el_inert(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> bool {
    diting_webidl::global_priv_call(scope, global, b"diting#g:hitInertTarget", &[el.into()])
        .is_some_and(|v| !v.is_null_or_undefined())
}

fn is_tab_focusable(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> bool {
    if is_el_disabled(scope, global, el) || is_el_inert(scope, global, el) {
        return false;
    }
    if let Some(ti_s) = el_get_attr(scope, el, "tabindex") {
        let t = ti_s.trim();
        if let Ok(n) = t.parse::<i32>() {
            return n >= 0;
        }
    }
    let ln = get_str_opt(scope, el, "localName").unwrap_or_default();
    match ln.as_str() {
        "input" => {
            !el_get_attr(scope, el, "type").is_some_and(|t| t.trim().eq_ignore_ascii_case("hidden"))
        }
        "button" | "select" | "textarea" | "summary" => true,
        "a" | "area" => el_get_attr(scope, el, "href").is_some(),
        _ => get_bool(scope, el, "isContentEditable"),
    }
}

/// Sequential `Tab` / `Shift+Tab` focus traversal with HTML radio-group Tab-stop
/// collapsing (one Tab stop per named `(form, name)` radio group: the checked
/// enabled member if present, else the first enabled member).
pub(super) fn handle_tab_key(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
    cur_opt: Option<Local<'_, v8::Object>>,
    shift: bool,
) {
    let q = s_val(scope, "*");
    let Some(all) = call_method(scope, doc, "querySelectorAll", &[q.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let len = get_prop(scope, all, "length")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let mut tree_els: Vec<Local<'_, v8::Object>> = Vec::new();
    let mut focusable_indices: Vec<usize> = Vec::new();
    let mut cur_tree_pos: Option<usize> = None;

    for i in 0..len {
        let Some(el) = all
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        let pos = tree_els.len();
        tree_els.push(el);
        if cur_opt.is_some_and(|c| c.same_value(el.into())) {
            cur_tree_pos = Some(pos);
        }
        if is_tab_focusable(scope, global, el) {
            focusable_indices.push(pos);
        }
    }
    if focusable_indices.is_empty() {
        return;
    }

    // Determine the single representative Tab-stop for each named radio group.
    let mut radio_groups: Vec<(Option<Local<'_, v8::Object>>, String, Vec<usize>)> = Vec::new();
    for &pos in &focusable_indices {
        let el = tree_els[pos];
        if !is_radio_input(scope, el) {
            continue;
        }
        let name = el_get_attr(scope, el, "name").unwrap_or_default();
        if name.is_empty() {
            continue;
        }
        let form = get_obj(scope, el, "form");
        if let Some(g) = radio_groups
            .iter_mut()
            .find(|(gf, gn, _)| *gn == name && same_form_owner(*gf, form))
        {
            g.2.push(pos);
        } else {
            radio_groups.push((form, name, vec![pos]));
        }
    }
    let mut skipped_radios: Vec<usize> = Vec::new();
    for (_, _, members) in &radio_groups {
        let rep = members
            .iter()
            .copied()
            .find(|&p| get_bool(scope, tree_els[p], "checked"))
            .unwrap_or(members[0]);
        for &p in members {
            if p != rep {
                skipped_radios.push(p);
            }
        }
    }
    let raw_stops: Vec<usize> = focusable_indices
        .into_iter()
        .filter(|p| !skipped_radios.contains(p))
        .collect();
    if raw_stops.is_empty() {
        return;
    }

    // HTML §6.6.3 sequential focus navigation order: positive tabindex values
    // sorted ascending first (tie-broken by tree order), then 0 / implicit stops.
    let tabindex_of = |sc: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>| -> i32 {
        el_get_attr(sc, el, "tabindex")
            .and_then(|s| {
                s.trim_matches(['\t', '\n', '\x0c', '\r', ' '])
                    .parse::<i32>()
                    .ok()
            })
            .filter(|&n| n > 0)
            .unwrap_or(0)
    };
    let mut tab_stops: Vec<(usize, i32)> = raw_stops
        .into_iter()
        .map(|p| (p, tabindex_of(scope, tree_els[p])))
        .collect();
    tab_stops.sort_by_key(|&(pos, ti)| (if ti > 0 { 0u8 } else { 1u8 }, ti, pos));

    let cur_stop_idx = cur_tree_pos.and_then(|cpos| tab_stops.iter().position(|&(p, _)| p == cpos));

    let next_idx = if let Some(ci) = cur_stop_idx {
        if shift {
            if ci == 0 {
                tab_stops.len() - 1
            } else {
                ci - 1
            }
        } else {
            (ci + 1) % tab_stops.len()
        }
    } else {
        // HTML §6.6.3 sequential focus navigation starting point: if the last
        // sequentially focused element was removed from the DOM (causing
        // `document.activeElement` to fall back to `document.body`), continue
        // from its saved (tabindex, parent/tree) position instead of restarting.
        let hint_idx = diting_webidl::global_priv_get(scope, global, b"diting#g:seqFocusHint")
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            .and_then(|arr| {
                let prev_el = arr
                    .get_index(scope, 0)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
                if get_bool(scope, prev_el, "isConnected") {
                    return None;
                }
                let prev_ti = arr
                    .get_index(scope, 1)
                    .and_then(|v| v.int32_value(scope))
                    .unwrap_or(0);
                let prev_anc = arr
                    .get_index(scope, 2)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok());
                let anc_pos = prev_anc
                    .and_then(|a| tree_els.iter().position(|e| e.same_value(a.into())))
                    .unwrap_or(0);
                let prev_key = (if prev_ti > 0 { 0u8 } else { 1u8 }, prev_ti, anc_pos);
                if shift {
                    tab_stops
                        .iter()
                        .rposition(|&(p, ti)| (if ti > 0 { 0u8 } else { 1u8 }, ti, p) < prev_key)
                } else {
                    tab_stops
                        .iter()
                        .position(|&(p, ti)| (if ti > 0 { 0u8 } else { 1u8 }, ti, p) > prev_key)
                }
            });
        if let Some(hi) = hint_idx {
            hi
        } else if let Some(cpos) = cur_tree_pos {
            // Current element is connected but not a tab stop (e.g. tabindex=-1).
            if shift {
                tab_stops
                    .iter()
                    .rposition(|&(p, ti)| ti == 0 && p < cpos)
                    .unwrap_or(tab_stops.len() - 1)
            } else {
                tab_stops
                    .iter()
                    .position(|&(p, ti)| ti == 0 && p > cpos)
                    .unwrap_or(0)
            }
        } else if shift {
            tab_stops.len() - 1
        } else {
            0
        }
    };
    let (next_pos, next_ti) = tab_stops[next_idx];
    let next_el = tree_els[next_pos];
    let hint = v8::Array::new(scope, 3);
    hint.set_index(scope, 0, next_el.into());
    hint.set_index(scope, 1, v8::Integer::new(scope, next_ti).into());
    let parent_v: Local<v8::Value> = get_obj(scope, next_el, "parentElement")
        .map(Into::into)
        .unwrap_or_else(|| v8::null(scope).into());
    hint.set_index(scope, 2, parent_v);
    diting_webidl::global_priv_set(scope, global, b"diting#g:seqFocusHint", hint.into());
    let nl = v8::null(scope);
    diting_webidl::global_priv_set(scope, global, b"diting#g:spaceActiveEl", nl.into());
    let _ = diting_webidl::global_priv_call(
        scope,
        global,
        b"diting#g:setActiveTree",
        &[nl.into(), nl.into()],
    );
    v8::tc_scope!(let tc, scope);
    let _ = call_method(tc, next_el, "focus", &[]);
    if tc.has_caught() {
        tc.reset();
    }
}

pub(super) fn handle_radio_arrow_key(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    key: &str,
) -> bool {
    if !is_radio_input(scope, el) {
        return false;
    }
    let delta: isize = match key {
        "ArrowRight" | "ArrowDown" => 1,
        "ArrowLeft" | "ArrowUp" => -1,
        _ => return false,
    };
    let name = el_get_attr(scope, el, "name").unwrap_or_default();
    if name.is_empty() {
        return true;
    }
    let form = get_obj(scope, el, "form");
    let Some(root) = call_method(scope, el, "getRootNode", &[])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .or_else(|| get_obj(scope, el, "ownerDocument"))
    else {
        return true;
    };
    let q = s_val(scope, "input[type=radio]");
    let Some(list) = call_method(scope, root, "querySelectorAll", &[q.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return true;
    };
    let len = get_prop(scope, list, "length")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let mut members: Vec<Local<'_, v8::Object>> = Vec::new();
    for i in 0..len {
        let Some(r) = list
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        if el_get_attr(scope, r, "name").as_deref() != Some(name.as_str()) {
            continue;
        }
        if !same_form_owner(form, get_obj(scope, r, "form")) {
            continue;
        }
        if is_el_disabled(scope, global, r) || is_el_inert(scope, global, r) {
            continue;
        }
        members.push(r);
    }
    let Some(cur_idx) = members.iter().position(|r| r.same_value(el.into())) else {
        return true;
    };
    if members.len() <= 1 {
        return true;
    }
    let mlen = members.len() as isize;
    let next_idx = ((cur_idx as isize + delta).rem_euclid(mlen)) as usize;
    let next = members[next_idx];
    {
        v8::tc_scope!(let tc, scope);
        let _ = call_method(tc, next, "focus", &[]);
        let tv = v8::Boolean::new(tc, true);
        set_prop(tc, next, "checked", tv.into());
        let opts = v8::Object::new(tc);
        let nearest = s_val(tc, "nearest");
        set_prop(tc, opts, "block", nearest.into());
        set_prop(tc, opts, "inline", nearest.into());
        let _ = call_method(tc, next, "scrollIntoView", &[opts.into()]);
        if tc.has_caught() {
            tc.reset();
        }
    }
    dispatch_trusted_ev(scope, global, next, "input", true);
    dispatch_trusted_ev(scope, global, next, "change", false);
    true
}

pub(super) fn handle_select_arrow_key(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    key: &str,
) -> bool {
    if get_str_opt(scope, el, "localName").as_deref() != Some("select") {
        return false;
    }
    let delta: isize = match key {
        "ArrowDown" | "ArrowRight" => 1,
        "ArrowUp" | "ArrowLeft" => -1,
        _ => return false,
    };
    if is_el_disabled(scope, global, el) {
        return true;
    }
    let Some(opts) = get_obj(scope, el, "options") else {
        return true;
    };
    let len = get_prop(scope, opts, "length")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0) as isize;
    if len == 0 {
        return true;
    }
    let cur = get_prop(scope, el, "selectedIndex")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1) as isize;
    let mut cand = cur + delta;
    while (0..len).contains(&cand) {
        let disabled = opts
            .get_index(scope, cand as u32)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .is_some_and(|o| get_bool(scope, o, "disabled"));
        if !disabled {
            let iv = v8::Integer::new(scope, cand as i32);
            set_prop(scope, el, "selectedIndex", iv.into());
            dispatch_trusted_ev(scope, global, el, "input", true);
            dispatch_trusted_ev(scope, global, el, "change", false);
            return true;
        }
        cand += delta;
    }
    true
}

pub(super) fn handle_select_typeahead(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    text: &str,
) -> bool {
    if get_str_opt(scope, el, "localName").as_deref() != Some("select") {
        return false;
    }
    if text.is_empty() || text == "\r" || text == "\n" || is_el_disabled(scope, global, el) {
        return true;
    }
    let Some(opts) = get_obj(scope, el, "options") else {
        return true;
    };
    let len = get_prop(scope, opts, "length")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    if len == 0 {
        return true;
    }
    let now = get_obj(scope, global, "Date")
        .and_then(|d| call_method(scope, d, "now", &[]))
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    let prev_ts = elem_priv_get(scope, el, b"diting#selTypeTs")
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    let prev_buf = if (now - prev_ts).abs() <= 1000.0 {
        elem_priv_get(scope, el, b"diting#selTypeBuf")
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default()
    } else {
        String::new()
    };
    let needle = format!("{prev_buf}{text}").to_ascii_lowercase();
    let nv = s_val(scope, &needle);
    let tv = v8::Number::new(scope, now);
    elem_priv_set(scope, el, b"diting#selTypeBuf", nv.into());
    elem_priv_set(scope, el, b"diting#selTypeTs", tv.into());

    let cur = get_prop(scope, el, "selectedIndex")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    let mut found: Option<u32> = None;
    for i in 0..len {
        let Some(o) = opts
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        if get_bool(scope, o, "disabled") {
            continue;
        }
        let label = get_str_opt(scope, o, "text")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        if label.starts_with(&needle) {
            found = Some(i);
            break;
        }
    }
    if let Some(idx) = found {
        if idx as i32 != cur {
            let iv = v8::Integer::new(scope, idx as i32);
            set_prop(scope, el, "selectedIndex", iv.into());
            dispatch_trusted_ev(scope, global, el, "input", true);
            dispatch_trusted_ev(scope, global, el, "change", false);
        }
    }
    true
}

fn num_p(scope: &mut v8::PinScope<'_, '_>, o: Local<'_, v8::Object>, k: &str) -> f64 {
    get_prop(scope, o, k)
        .and_then(|v| v.number_value(scope))
        .filter(|v| v.is_finite())
        .unwrap_or(0.0)
}

fn interrupt_smooth_on(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) {
    let opts = v8::Object::new(scope);
    let inst = s_val(scope, "instant");
    set_prop(scope, opts, "behavior", inst.into());
    let sl = num_p(scope, el, "scrollLeft");
    let st = num_p(scope, el, "scrollTop");
    let sl_v = v8::Number::new(scope, sl);
    let st_v = v8::Number::new(scope, st);
    set_prop(scope, opts, "left", sl_v.into());
    set_prop(scope, opts, "top", st_v.into());
    let _ = call_method(scope, el, "scrollTo", &[opts.into()]);
}

fn dispatch_scroll_only_ev(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    is_root: bool,
    ev_name: &str,
) {
    let ev_t = if is_root {
        get_obj(scope, el, "ownerDocument").unwrap_or(el)
    } else {
        el
    };
    if let Some(ctor) = get_fn(scope, global, "Event") {
        let init = v8::Object::new(scope);
        let bub = v8::Boolean::new(scope, is_root);
        set_prop(scope, init, "bubbles", bub.into());
        let nm = s_val(scope, ev_name);
        if let Some(ev) = ctor.new_instance(scope, &[nm.into(), init.into()]) {
            let _ = dispatch_native(scope, global, ev_t, ev);
        }
    }
}

pub(super) fn handle_scroll_or_caret_key(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    key: &str,
    modifiers: i64,
) {
    let is_scroll_key = matches!(
        key,
        "ArrowDown"
            | "ArrowUp"
            | "ArrowLeft"
            | "ArrowRight"
            | "PageDown"
            | "PageUp"
            | "Home"
            | "End"
            | " "
    );
    if !is_scroll_key {
        return;
    }
    let Some(ctx) = resolve_active(scope, global) else {
        return;
    };
    let doc = ctx.doc;
    let active = ctx
        .el
        .or_else(|| get_obj(scope, doc, "body"))
        .or_else(|| get_obj(scope, doc, "documentElement"));
    let Some(active) = active else {
        return;
    };
    let tag = get_str_opt(scope, active, "localName").unwrap_or_default();
    if tag == "input" || tag == "textarea" {
        handle_text_control_caret_key(scope, global, active, key, modifiers);
        return;
    }
    if tag == "select" && handle_select_arrow_key(scope, global, active, key) {
        return;
    }
    if key == " " && is_space_activatable(scope, active) {
        return;
    }
    if get_bool(scope, active, "isContentEditable") {
        if key != " " {
            handle_contenteditable_caret_key(scope, global, ctx.win, key, modifiers);
        }
        return;
    }
    // Interrupt any active smooth scroll on ancestor scrollers and viewport root.
    let root =
        get_obj(scope, doc, "scrollingElement").or_else(|| get_obj(scope, doc, "documentElement"));
    if let Some(r) = root {
        interrupt_smooth_on(scope, r);
    }
    let mut cur_int = Some(active);
    for _ in 0..64 {
        let Some(c) = cur_int else { break };
        interrupt_smooth_on(scope, c);
        cur_int = get_obj(scope, c, "parentElement");
    }

    let shift = (modifiers & 8) != 0;
    let is_horiz = matches!(key, "ArrowLeft" | "ArrowRight");
    let sign = match key {
        "ArrowDown" | "ArrowRight" | "PageDown" | "End" => 1.0,
        "ArrowUp" | "ArrowLeft" | "PageUp" | "Home" => -1.0,
        " " => {
            if shift {
                -1.0
            } else {
                1.0
            }
        }
        _ => 0.0,
    };

    // Find nearest scrollable container (starting at activeElement up to document root).
    let mut chosen: Option<(Local<'_, v8::Object>, bool)> = None;
    let mut cur = Some(active);
    for _ in 0..128 {
        let Some(c) = cur else { break };
        let ln = get_str_opt(scope, c, "localName").unwrap_or_default();
        if ln == "html" || ln == "body" {
            break;
        }
        let cs = call_method(scope, ctx.win, "getComputedStyle", &[c.into()])
            .or_else(|| {
                get_fn(scope, global, "getComputedStyle")
                    .and_then(|f| f.call(scope, global.into(), &[c.into()]))
            })
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
        let ov = cs
            .and_then(|s| get_str_opt(scope, s, if is_horiz { "overflowX" } else { "overflowY" }))
            .unwrap_or_default();
        if matches!(ov.as_str(), "auto" | "scroll" | "overlay") {
            let (cur_v, max_v) = if is_horiz {
                (
                    num_p(scope, c, "scrollLeft"),
                    (num_p(scope, c, "scrollWidth") - num_p(scope, c, "clientWidth")).max(0.0),
                )
            } else {
                (
                    num_p(scope, c, "scrollTop"),
                    (num_p(scope, c, "scrollHeight") - num_p(scope, c, "clientHeight")).max(0.0),
                )
            };
            let has_room = if sign > 0.0 {
                cur_v < max_v - 0.5
            } else {
                cur_v > 0.5
            };
            if has_room {
                chosen = Some((c, false));
                break;
            }
        }
        cur = get_obj(scope, c, "parentElement");
    }
    if chosen.is_none() {
        if let Some(r) = root {
            chosen = Some((r, true));
        }
    }
    let Some((sc, is_root)) = chosen else {
        return;
    };
    let (prop, cur_v, cli_v, max_v) = if is_horiz {
        let cw = num_p(scope, sc, "clientWidth").max(40.0);
        (
            "scrollLeft",
            num_p(scope, sc, "scrollLeft"),
            cw,
            (num_p(scope, sc, "scrollWidth") - cw).max(0.0),
        )
    } else {
        let ch = num_p(scope, sc, "clientHeight").max(40.0);
        (
            "scrollTop",
            num_p(scope, sc, "scrollTop"),
            ch,
            (num_p(scope, sc, "scrollHeight") - ch).max(0.0),
        )
    };
    let step = match key {
        "ArrowDown" | "ArrowUp" | "ArrowLeft" | "ArrowRight" => 40.0 * sign,
        "PageDown" | "PageUp" | " " => (cli_v * 0.875).max(40.0) * sign,
        "Home" => -max_v,
        "End" => max_v,
        _ => 0.0,
    };
    let next_v = (cur_v + step).clamp(0.0, max_v);
    if (next_v - cur_v).abs() <= 0.5 {
        return;
    }
    let t_v = v8::Boolean::new(scope, true);
    let nv = v8::Number::new(scope, next_v);
    let f_v = v8::Boolean::new(scope, false);
    set_prop(scope, sc, "_scrollSuppress", t_v.into());
    set_prop(scope, sc, prop, nv.into());
    set_prop(scope, sc, "_scrollSuppress", f_v.into());
    let after_v = num_p(scope, sc, prop);
    if (after_v - cur_v).abs() > 0.5 {
        dispatch_scroll_only_ev(scope, global, sc, is_root, "scroll");
        let pend = v8::Object::new(scope);
        let ir_v = v8::Boolean::new(scope, is_root);
        let kv = s_val(scope, key);
        set_prop(scope, pend, "target", sc.into());
        set_prop(scope, pend, "isRoot", ir_v.into());
        set_prop(scope, pend, "key", kv.into());
        set_prop(scope, global, "__diting_key_scroll_pending", pend.into());
    }
}

pub(super) fn flush_key_scrollend_on_keyup(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    key: &str,
) {
    let Some(pend) = get_obj(scope, global, "__diting_key_scroll_pending") else {
        return;
    };
    let pkey = get_str_opt(scope, pend, "key").unwrap_or_default();
    if pkey != key {
        return;
    }
    let nv = v8::null(scope);
    set_prop(scope, global, "__diting_key_scroll_pending", nv.into());
    if let Some(sc) = get_obj(scope, pend, "target") {
        let is_root = get_bool(scope, pend, "isRoot");
        dispatch_scroll_only_ev(scope, global, sc, is_root, "scrollend");
    }
}
