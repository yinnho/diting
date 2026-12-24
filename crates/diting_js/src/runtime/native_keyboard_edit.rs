//! Native keyboard editing helpers: word-boundary caret motion, contenteditable
//! backspace/delete/arrow handling, caret placement on click, and Space/Enter
//! keyboard activation for `<summary>` / `<button>`.
//!
//! Split partner of `native_keyboard.rs`.

use v8::Local;

use super::native_interact::{dispatch_native_event, mark_trusted};
use super::native_mouse::get_native_ctor;
use super::subresource_boot::{
    call_method, el_get_attr, get_bool, get_fn, get_obj, get_prop, get_str_opt, s_val, set_prop,
};

fn word_class(u: u16) -> u8 {
    // 0: whitespace / punctuation / symbol, 1: Hangul, 2: other alphanumeric or '_'
    let Some(c) = char::from_u32(u as u32) else {
        return 0;
    };
    if matches!(u, 0xAC00..=0xD7A3 | 0x1100..=0x11FF | 0x3130..=0x318F) {
        1
    } else if c.is_alphanumeric() || c == '_' {
        2
    } else {
        0
    }
}

pub(super) fn word_step_utf16(units: &[u16], pos: usize, forward: bool) -> usize {
    let len = units.len();
    let mut i = pos.min(len);
    if forward {
        while i < len && word_class(units[i]) == 0 {
            i += 1;
        }
        if i < len {
            let cls = word_class(units[i]);
            while i < len && word_class(units[i]) == cls {
                i += 1;
            }
        }
    } else {
        while i > 0 && word_class(units[i - 1]) == 0 {
            i -= 1;
        }
        if i > 0 {
            let cls = word_class(units[i - 1]);
            while i > 0 && word_class(units[i - 1]) == cls {
                i -= 1;
            }
        }
    }
    i
}

pub(super) fn is_space_activatable(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
) -> bool {
    let ln = get_str_opt(scope, el, "localName").unwrap_or_default();
    match ln.as_str() {
        "summary" | "button" | "select" => true,
        "input" => {
            let ty = el_get_attr(scope, el, "type")
                .unwrap_or_else(|| "text".to_string())
                .to_ascii_lowercase();
            matches!(
                ty.as_str(),
                "button" | "submit" | "reset" | "checkbox" | "radio" | "image"
            )
        }
        _ => false,
    }
}

pub(super) fn is_enter_activatable(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
) -> bool {
    let ln = get_str_opt(scope, el, "localName").unwrap_or_default();
    match ln.as_str() {
        "summary" | "button" => true,
        "a" | "area" => el_get_attr(scope, el, "href").is_some(),
        _ => false,
    }
}

pub(super) fn dispatch_synthetic_activation_click(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) {
    v8::tc_scope!(let tc, scope);
    let win = get_obj(tc, el, "ownerDocument")
        .and_then(|d| get_obj(tc, d, "defaultView"))
        .unwrap_or(global);
    let Some(ctor) = get_native_ctor(tc, global, "MouseEvent") else {
        return;
    };
    let kv = s_val(tc, "click");
    let init = v8::Object::new(tc);
    let tv = v8::Boolean::new(tc, true);
    let zv = v8::Integer::new(tc, 0);
    set_prop(tc, init, "bubbles", tv.into());
    set_prop(tc, init, "cancelable", tv.into());
    set_prop(tc, init, "composed", tv.into());
    set_prop(tc, init, "view", win.into());
    set_prop(tc, init, "detail", zv.into());
    let Some(ev) = ctor.new_instance(tc, &[kv.into(), init.into()]) else {
        if tc.has_caught() {
            tc.reset();
        }
        return;
    };
    let ev = mark_trusted(tc, global, ev);
    if let Some(dt) = diting_webidl::global_priv_get(tc, global, b"diting#g:dispatchTrustedClick")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let fv = v8::Boolean::new(tc, false);
        let _ = dt.call(tc, global.into(), &[el.into(), ev.into(), fv.into()]);
    } else {
        let _ = dispatch_native_event(tc, global, el, ev);
    }
    if tc.has_caught() {
        tc.reset();
    }
}

fn num_p(scope: &mut v8::PinScope<'_, '_>, o: Local<'_, v8::Object>, k: &str) -> f64 {
    get_prop(scope, o, k)
        .and_then(|v| v.number_value(scope))
        .filter(|v| v.is_finite())
        .unwrap_or(0.0)
}

pub(super) fn handle_text_control_caret_key(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    active: Local<'_, v8::Object>,
    key: &str,
    modifiers: i64,
) {
    if key == " " {
        return;
    }
    let val = get_str_opt(scope, active, "value").unwrap_or_default();
    let units: Vec<u16> = val.encode_utf16().collect();
    let vlen = units.len();
    let start = get_prop(scope, active, "selectionStart")
        .and_then(|v| v.int32_value(scope))
        .map(|n| (n.max(0) as usize).min(vlen))
        .unwrap_or(0);
    let end = get_prop(scope, active, "selectionEnd")
        .and_then(|v| v.int32_value(scope))
        .map(|n| (n.max(0) as usize).min(vlen))
        .unwrap_or(start)
        .max(start);
    let dir = get_str_opt(scope, active, "selectionDirection").unwrap_or_default();
    let (anchor, focus) = if dir == "backward" {
        (end, start)
    } else {
        (start, end)
    };
    let shift = (modifiers & 8) != 0;
    let word = (modifiers & 0b011) != 0;

    let next_pos = match key {
        "ArrowRight" => {
            if !shift && !word && start != end {
                end
            } else if word {
                word_step_utf16(&units, focus, true)
            } else {
                (focus + 1).min(vlen)
            }
        }
        "ArrowLeft" => {
            if !shift && !word && start != end {
                start
            } else if word {
                word_step_utf16(&units, focus, false)
            } else {
                focus.saturating_sub(1)
            }
        }
        "Home" | "ArrowUp" | "PageUp" => 0,
        "End" | "ArrowDown" | "PageDown" => vlen,
        _ => focus,
    };

    {
        v8::tc_scope!(let tc, scope);
        if shift {
            let (ns, ne, nd) = if next_pos < anchor {
                (next_pos, anchor, "backward")
            } else {
                (anchor, next_pos, "forward")
            };
            let sv = v8::Integer::new(tc, ns as i32);
            let ev = v8::Integer::new(tc, ne as i32);
            let dv = s_val(tc, nd);
            let _ = call_method(
                tc,
                active,
                "setSelectionRange",
                &[sv.into(), ev.into(), dv.into()],
            );
        } else {
            let pv = v8::Integer::new(tc, next_pos as i32);
            let _ = call_method(tc, active, "setSelectionRange", &[pv.into(), pv.into()]);
        }
        if tc.has_caught() {
            tc.reset();
        }
    }

    let cw = num_p(scope, active, "clientWidth");
    let sw = num_p(scope, active, "scrollWidth");
    let max_x = (sw - cw).max(0.0);
    let char_w = if vlen > 0 && sw > 0.0 {
        (sw / vlen as f64).max(8.0)
    } else {
        8.0
    };
    let caret_x = next_pos as f64 * char_w;
    let sl = num_p(scope, active, "scrollLeft");
    let want_sl = if caret_x > sl + cw {
        Some((caret_x - cw + char_w).min(if max_x > 0.0 { max_x } else { caret_x }))
    } else if caret_x < sl {
        Some(caret_x.max(0.0))
    } else {
        None
    };
    if let Some(nsl) = want_sl {
        if (nsl - sl).abs() > 0.5 {
            let nsl_v = v8::Number::new(scope, nsl);
            set_prop(scope, active, "scrollLeft", nsl_v.into());
            if num_p(scope, active, "scrollLeft") == sl {
                if let Some(ctor) = get_fn(scope, global, "Event") {
                    let init = v8::Object::new(scope);
                    let fv = v8::Boolean::new(scope, false);
                    set_prop(scope, init, "bubbles", fv.into());
                    let sn = s_val(scope, "scroll");
                    if let Some(ev) = ctor.new_instance(scope, &[sn.into(), init.into()]) {
                        let ev = mark_trusted(scope, global, ev);
                        let _ = dispatch_native_event(scope, global, active, ev);
                    }
                }
            }
        }
    }
}

pub(super) fn handle_contenteditable_caret_key(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    key: &str,
    modifiers: i64,
) {
    let shift = (modifiers & 8) != 0;
    let word = (modifiers & 0b011) != 0;
    let alter = if shift { "extend" } else { "move" };
    let (dir, gran) = match key {
        "ArrowLeft" => ("backward", if word { "word" } else { "character" }),
        "ArrowRight" => ("forward", if word { "word" } else { "character" }),
        "ArrowUp" => ("backward", "line"),
        "ArrowDown" => ("forward", "line"),
        "Home" => ("backward", "lineboundary"),
        "End" => ("forward", "lineboundary"),
        "PageUp" => ("backward", "documentboundary"),
        "PageDown" => ("forward", "documentboundary"),
        _ => return,
    };
    v8::tc_scope!(let tc, scope);
    if let Some(sel) = call_method(tc, win, "getSelection", &[])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let rc = get_prop(tc, sel, "rangeCount")
            .and_then(|v| v.int32_value(tc))
            .unwrap_or(0);
        if rc > 0 {
            if shift && get_bool(tc, sel, "isCollapsed") {
                let focus_node =
                    get_obj(tc, sel, "focusNode").or_else(|| get_obj(tc, sel, "anchorNode"));
                let focus_off = get_prop(tc, sel, "focusOffset")
                    .and_then(|v| v.uint32_value(tc))
                    .unwrap_or(0);
                let at_edge = focus_node.is_some_and(|fn_o| {
                    let start_el = if get_prop(tc, fn_o, "nodeType").and_then(|v| v.int32_value(tc))
                        == Some(1)
                    {
                        Some(fn_o)
                    } else {
                        get_obj(tc, fn_o, "parentElement")
                    };
                    let Some(host) = start_el.map(|e| find_editing_host(tc, e)) else {
                        return false;
                    };
                    let mut texts = Vec::new();
                    collect_editable_texts(tc, host, &mut texts, 0);
                    if texts.is_empty() {
                        return true;
                    }
                    if dir == "backward" {
                        focus_off == 0 && texts[0].same_value(fn_o.into())
                    } else {
                        let last = *texts.last().unwrap();
                        let last_len = get_str_opt(tc, last, "data")
                            .map(|s| s.encode_utf16().count() as u32)
                            .unwrap_or(0);
                        focus_off >= last_len && last.same_value(fn_o.into())
                    }
                });
                if at_edge {
                    return;
                }
                let ss_target = focus_node.or_else(|| get_obj(tc, win, "document"));
                if let (Some(st), Some(ctor)) = (ss_target, get_native_ctor(tc, global, "Event")) {
                    let kv = s_val(tc, "selectstart");
                    let init = v8::Object::new(tc);
                    let tv = v8::Boolean::new(tc, true);
                    set_prop(tc, init, "bubbles", tv.into());
                    set_prop(tc, init, "cancelable", tv.into());
                    if let Some(ev) = ctor.new_instance(tc, &[kv.into(), init.into()]) {
                        let ev = mark_trusted(tc, global, ev);
                        if !dispatch_native_event(tc, global, st, ev) {
                            if tc.has_caught() {
                                tc.reset();
                            }
                            return;
                        }
                    }
                }
            }
            let av = s_val(tc, alter);
            let dv = s_val(tc, dir);
            let gv = s_val(tc, gran);
            let _ = call_method(tc, sel, "modify", &[av.into(), dv.into(), gv.into()]);
        }
    }
    if tc.has_caught() {
        tc.reset();
    }
}

fn find_editing_host<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    start: Local<'s, v8::Object>,
) -> Local<'s, v8::Object> {
    let mut cur = start;
    let ce_attr = s_val(scope, "contenteditable");
    for _ in 0..64 {
        let has_explicit = call_method(scope, cur, "hasAttribute", &[ce_attr.into()])
            .is_some_and(|v| v.boolean_value(scope));
        if has_explicit {
            return cur;
        }
        let Some(par) = get_obj(scope, cur, "parentElement") else {
            return cur;
        };
        if !get_bool(scope, par, "isContentEditable") {
            return cur;
        }
        cur = par;
    }
    cur
}

fn collect_editable_texts<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    node: Local<'s, v8::Object>,
    out: &mut Vec<Local<'s, v8::Object>>,
    depth: u32,
) {
    if depth > 64 {
        return;
    }
    let nt = get_prop(scope, node, "nodeType")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if nt == 3 || nt == 4 {
        out.push(node);
        return;
    }
    if let Some(kids) = get_obj(scope, node, "childNodes") {
        let len = get_prop(scope, kids, "length")
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0)
            .min(2048);
        for i in 0..len {
            if let Some(ch) = kids
                .get_index(scope, i)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                collect_editable_texts(scope, ch, out, depth + 1);
            }
        }
    }
}

pub(super) fn focus_and_place_caret_in_editable(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    target: Local<'_, v8::Object>,
) -> bool {
    let ln = get_str_opt(scope, target, "localName").unwrap_or_default();
    if ln == "input" || ln == "textarea" {
        return false;
    }
    if !get_bool(scope, target, "isContentEditable") {
        return false;
    }
    v8::tc_scope!(let tc, scope);
    let target_loc = Local::new(tc, target);
    let host = find_editing_host(tc, target_loc);
    let _ = call_method(tc, host, "focus", &[]);
    let win = get_obj(tc, host, "ownerDocument")
        .and_then(|d| get_obj(tc, d, "defaultView"))
        .unwrap_or(global);
    if let Some(sel) = call_method(tc, win, "getSelection", &[])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let mut texts = Vec::new();
        collect_editable_texts(tc, target_loc, &mut texts, 0);
        let caret_node = texts.first().copied().unwrap_or(target_loc);
        let zv = v8::Integer::new(tc, 0);
        let _ = call_method(tc, sel, "collapse", &[caret_node.into(), zv.into()]);
    }
    if tc.has_caught() {
        tc.reset();
    }
    true
}

pub(super) fn handle_contenteditable_delete(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    forward: bool,
) -> bool {
    let input_type = if forward {
        "deleteContentForward"
    } else {
        "deleteContentBackward"
    };
    let Some(sel) = call_method(scope, win, "getSelection", &[])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return false;
    };
    let rc = get_prop(scope, sel, "rangeCount")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if rc <= 0 {
        return false;
    }
    let zv = v8::Integer::new(scope, 0);
    let Some(range) = call_method(scope, sel, "getRangeAt", &[zv.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return false;
    };
    if let Some(bi_ctor) = get_native_ctor(scope, global, "InputEvent")
        .or_else(|| get_native_ctor(scope, global, "Event"))
    {
        let kv = s_val(scope, "beforeinput");
        let init = v8::Object::new(scope);
        let tv = v8::Boolean::new(scope, true);
        let itv = s_val(scope, input_type);
        set_prop(scope, init, "bubbles", tv.into());
        set_prop(scope, init, "cancelable", tv.into());
        set_prop(scope, init, "composed", tv.into());
        set_prop(scope, init, "inputType", itv.into());
        if let Some(bi) = bi_ctor.new_instance(scope, &[kv.into(), init.into()]) {
            let bi = mark_trusted(scope, global, bi);
            if !dispatch_native_event(scope, global, el, bi) {
                return false;
            }
        }
    }

    let mut mutated = false;
    let collapsed = get_bool(scope, range, "collapsed");
    if !collapsed {
        v8::tc_scope!(let tc, scope);
        let _ = call_method(tc, range, "deleteContents", &[]);
        let tv = v8::Boolean::new(tc, true);
        let _ = call_method(tc, range, "collapse", &[tv.into()]);
        let _ = call_method(tc, sel, "removeAllRanges", &[]);
        let _ = call_method(tc, sel, "addRange", &[range.into()]);
        mutated = !tc.has_caught();
        if tc.has_caught() {
            tc.reset();
        }
    } else if let Some(sc) = get_obj(scope, range, "startContainer") {
        let so = get_prop(scope, range, "startOffset")
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0);
        let el_loc = Local::new(scope, el);
        let host = find_editing_host(scope, el_loc);
        let mut texts = Vec::new();
        collect_editable_texts(scope, host, &mut texts, 0);
        let nt = get_prop(scope, sc, "nodeType")
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(0);

        let mut target_del: Option<(Local<'_, v8::Object>, u32, u32)> = None;
        if nt == 3 || nt == 4 {
            let tlen = get_str_opt(scope, sc, "data")
                .map(|s| s.encode_utf16().count() as u32)
                .unwrap_or(0);
            if !forward {
                if so > 0 {
                    target_del = Some((sc, so - 1, so));
                } else if let Some(idx) = texts.iter().position(|t| t.same_value(sc.into())) {
                    for prev in texts[..idx].iter().rev() {
                        let plen = get_str_opt(scope, *prev, "data")
                            .map(|s| s.encode_utf16().count() as u32)
                            .unwrap_or(0);
                        if plen > 0 {
                            target_del = Some((*prev, plen - 1, plen));
                            break;
                        }
                    }
                }
            } else if so < tlen {
                target_del = Some((sc, so, so + 1));
            } else if let Some(idx) = texts.iter().position(|t| t.same_value(sc.into())) {
                for nxt in &texts[(idx + 1)..] {
                    let nlen = get_str_opt(scope, *nxt, "data")
                        .map(|s| s.encode_utf16().count() as u32)
                        .unwrap_or(0);
                    if nlen > 0 {
                        target_del = Some((*nxt, 0, 1));
                        break;
                    }
                }
            }
        } else if !forward && !texts.is_empty() {
            for prev in texts.iter().rev() {
                let plen = get_str_opt(scope, *prev, "data")
                    .map(|s| s.encode_utf16().count() as u32)
                    .unwrap_or(0);
                if plen > 0 {
                    target_del = Some((*prev, plen - 1, plen));
                    break;
                }
            }
        } else if forward && !texts.is_empty() {
            for nxt in &texts {
                let nlen = get_str_opt(scope, *nxt, "data")
                    .map(|s| s.encode_utf16().count() as u32)
                    .unwrap_or(0);
                if nlen > 0 {
                    target_del = Some((*nxt, 0, 1));
                    break;
                }
            }
        }

        if let Some((tn, ds, de)) = target_del {
            v8::tc_scope!(let tc, scope);
            let sv = v8::Integer::new_from_unsigned(tc, ds);
            let ev = v8::Integer::new_from_unsigned(tc, de);
            let _ = call_method(tc, range, "setStart", &[tn.into(), sv.into()]);
            let _ = call_method(tc, range, "setEnd", &[tn.into(), ev.into()]);
            let _ = call_method(tc, range, "deleteContents", &[]);
            let tv = v8::Boolean::new(tc, true);
            let _ = call_method(tc, range, "collapse", &[tv.into()]);
            let _ = call_method(tc, sel, "removeAllRanges", &[]);
            let _ = call_method(tc, sel, "addRange", &[range.into()]);
            mutated = !tc.has_caught();
            if tc.has_caught() {
                tc.reset();
            }
        }
    }

    if mutated {
        if let Some(in_ctor) = get_native_ctor(scope, global, "InputEvent")
            .or_else(|| get_native_ctor(scope, global, "Event"))
        {
            let kv = s_val(scope, "input");
            let init = v8::Object::new(scope);
            let tv = v8::Boolean::new(scope, true);
            let fv = v8::Boolean::new(scope, false);
            let itv = s_val(scope, input_type);
            set_prop(scope, init, "bubbles", tv.into());
            set_prop(scope, init, "cancelable", fv.into());
            set_prop(scope, init, "composed", tv.into());
            set_prop(scope, init, "inputType", itv.into());
            if let Some(ev) = in_ctor.new_instance(scope, &[kv.into(), init.into()]) {
                let ev = mark_trusted(scope, global, ev);
                let _ = dispatch_native_event(scope, global, el, ev);
            }
        }
    }
    mutated
}
