//! Native V8 keyboard & text-insertion pipeline (Wave L3).
//!
//! Replaces `cdp/text_input.rs` (`TEXT_INPUT_NATIVES_JS`, `TI_HELPERS`,
//! `insert_text_script`, `key_event_script`) with direct V8 C++ API calls
//! backed by pristine constructors captured at realm bootstrap in
//! `diting#g:inputNatives`.

use std::time::Duration;

use v8::Local;

use super::native_interact::{dispatch_native_event, mark_trusted};
use super::native_keyboard_edit::{
    dispatch_synthetic_activation_click, handle_contenteditable_caret_key,
    handle_contenteditable_delete, handle_text_control_caret_key, is_enter_activatable,
    is_space_activatable,
};
use super::native_mouse::{get_input_natives, get_native_ctor};
use super::subresource_boot::{
    call_method, el_get_attr, get_bool, get_fn, get_obj, get_prop, get_str_opt, s_val, set_prop,
};
use super::JsRuntime;

/// Map a canonical or shorthand DOM key name to its `(KeyboardEvent.code, keyCode)` pair.
pub fn dom_key_code(key: &str) -> (String, u32) {
    match key.to_ascii_lowercase().as_str() {
        "enter" => ("Enter".into(), 13),
        "escape" | "esc" => ("Escape".into(), 27),
        "backspace" => ("Backspace".into(), 8),
        "tab" => ("Tab".into(), 9),
        "arrowup" => ("ArrowUp".into(), 38),
        "arrowdown" => ("ArrowDown".into(), 40),
        "arrowleft" => ("ArrowLeft".into(), 37),
        "arrowright" => ("ArrowRight".into(), 39),
        "space" => ("Space".into(), 32),
        "delete" => ("Delete".into(), 46),
        other => (other.to_string(), 0),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeKeyKind {
    KeyDown,
    RawKeyDown,
    KeyUp,
    Char,
}

#[derive(Clone, Debug)]
pub struct NativeKeyEvent {
    pub kind: NativeKeyKind,
    pub key: String,
    pub code: String,
    pub text: String,
    pub modifiers: i64,
    pub vk: i64,
    pub commands: Vec<String>,
}

struct ActiveCtx<'s> {
    el: Option<Local<'s, v8::Object>>,
    doc: Local<'s, v8::Object>,
    win: Local<'s, v8::Object>,
    frame: Option<Local<'s, v8::Object>>,
}

fn resolve_active<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<ActiveCtx<'s>> {
    let global = Local::new(scope, global);
    let main_doc = get_obj(scope, global, "document")?;
    let mut doc = main_doc;
    let mut frame: Option<Local<'s, v8::Object>> = None;
    let mut el = get_obj(scope, doc, "activeElement");

    for _ in 0..64 {
        let Some(cur) = el else {
            break;
        };
        if let Some(sr_ae) =
            get_obj(scope, cur, "shadowRoot").and_then(|sr| get_obj(scope, sr, "activeElement"))
        {
            el = Some(sr_ae);
            continue;
        }
        if get_str_opt(scope, cur, "tagName").as_deref() == Some("IFRAME") {
            let idoc = get_obj(scope, cur, "contentDocument")
                .or_else(|| diting_webidl::get_iframe_doc(scope, cur));
            let Some(idoc) = idoc else {
                break;
            };
            frame = Some(cur);
            doc = idoc;
            el = get_obj(scope, doc, "activeElement");
            continue;
        }
        break;
    }

    if let Some(tracked) = diting_webidl::global_priv_get(scope, global, b"diting#g:tiFocused")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if get_bool(scope, tracked, "isConnected") {
            if let Some(od) = get_obj(scope, tracked, "ownerDocument") {
                if !od.same_value(main_doc.into()) {
                    let sel = s_val(scope, "iframe");
                    if let Some(iframes) =
                        call_method(scope, main_doc, "querySelectorAll", &[sel.into()])
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        let len = get_prop(scope, iframes, "length")
                            .and_then(|v| v.uint32_value(scope))
                            .unwrap_or(0);
                        for i in 0..len {
                            let Some(ifr) = iframes
                                .get_index(scope, i)
                                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                            else {
                                continue;
                            };
                            let idoc = get_obj(scope, ifr, "contentDocument")
                                .or_else(|| diting_webidl::get_iframe_doc(scope, ifr));
                            if let Some(idoc) = idoc {
                                if idoc.same_value(od.into()) {
                                    let iwin = get_obj(scope, idoc, "defaultView")
                                        .or_else(|| get_obj(scope, ifr, "contentWindow"))
                                        .or_else(|| diting_webidl::get_iframe_win(scope, ifr))
                                        .unwrap_or(global);
                                    return Some(ActiveCtx {
                                        el: Some(tracked),
                                        doc: idoc,
                                        win: iwin,
                                        frame: Some(ifr),
                                    });
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    let body = get_obj(scope, main_doc, "body");
    let de = get_obj(scope, main_doc, "documentElement");
    let el_is_root = el.is_none()
        || el.is_some_and(|e| {
            body.is_some_and(|b| e.same_value(b.into()))
                || de.is_some_and(|d| e.same_value(d.into()))
        });
    if frame.is_none() && el_is_root {
        let sel = s_val(scope, "iframe");
        if let Some(iframes) = call_method(scope, main_doc, "querySelectorAll", &[sel.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let len = get_prop(scope, iframes, "length")
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            for i in 0..len {
                let Some(ifr) = iframes
                    .get_index(scope, i)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                else {
                    continue;
                };
                let Some(idoc) = get_obj(scope, ifr, "contentDocument")
                    .or_else(|| diting_webidl::get_iframe_doc(scope, ifr))
                else {
                    continue;
                };
                if let Some(iae) = get_obj(scope, idoc, "activeElement") {
                    let ib = get_obj(scope, idoc, "body");
                    let ide = get_obj(scope, idoc, "documentElement");
                    let is_iroot = ib.is_some_and(|b| iae.same_value(b.into()))
                        || ide.is_some_and(|d| iae.same_value(d.into()));
                    if !is_iroot {
                        frame = Some(ifr);
                        doc = idoc;
                        let mut cur = iae;
                        for _ in 0..64 {
                            let Some(sr_ae) = get_obj(scope, cur, "shadowRoot")
                                .and_then(|sr| get_obj(scope, sr, "activeElement"))
                            else {
                                break;
                            };
                            cur = sr_ae;
                        }
                        el = Some(cur);
                        break;
                    }
                }
            }
        }
    }

    let win = get_obj(scope, doc, "defaultView")
        .or_else(|| {
            frame.and_then(|f| {
                get_obj(scope, f, "contentWindow")
                    .or_else(|| diting_webidl::get_iframe_win(scope, f))
            })
        })
        .unwrap_or(global);

    Some(ActiveCtx {
        el,
        doc,
        win,
        frame,
    })
}

fn get_ctor_in_realm<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    win: Local<'_, v8::Object>,
    global: Local<'_, v8::Object>,
    name: &str,
) -> Option<Local<'s, v8::Function>> {
    if !win.same_value(global.into()) {
        if let Some(c) = get_native_ctor(scope, win, name) {
            return Some(c);
        }
    }
    get_native_ctor(scope, global, name)
}

fn dispatch_native(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    target: Local<'_, v8::Object>,
    ev: Local<'_, v8::Object>,
) -> bool {
    let ev = Local::new(scope, ev);
    let ev = mark_trusted(scope, global, ev);
    if let Some(w) =
        get_obj(scope, target, "ownerDocument").and_then(|d| get_obj(scope, d, "defaultView"))
    {
        if !w.same_value(global.into()) {
            let _ = mark_trusted(scope, w, ev);
        }
    }
    dispatch_native_event(scope, global, target, ev)
}

fn make_text_event<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    data: &str,
) -> Option<Local<'s, v8::Object>> {
    let uie_ctor = get_ctor_in_realm(scope, win, global, "UIEvent")?;
    let kv = s_val(scope, "textInput");
    let init = v8::Object::new(scope);
    let tv = v8::Boolean::new(scope, true);
    let zv = v8::Integer::new(scope, 0);
    set_prop(scope, init, "bubbles", tv.into());
    set_prop(scope, init, "cancelable", tv.into());
    set_prop(scope, init, "composed", tv.into());
    set_prop(scope, init, "view", win.into());
    set_prop(scope, init, "detail", zv.into());
    let ev = uie_ctor.new_instance(scope, &[kv.into(), init.into()])?;

    if let Some(te_proto) = get_input_natives(scope, win)
        .and_then(|nat| get_prop(scope, nat, "TextEventProto"))
        .filter(|v| v.is_object())
        .or_else(|| {
            get_input_natives(scope, global)
                .and_then(|nat| get_prop(scope, nat, "TextEventProto"))
                .filter(|v| v.is_object())
        })
        .or_else(|| {
            get_obj(scope, win, "TextEvent")
                .and_then(|c| get_prop(scope, c, "prototype"))
                .or_else(|| {
                    get_obj(scope, global, "TextEvent")
                        .and_then(|c| get_prop(scope, c, "prototype"))
                })
        })
    {
        v8::tc_scope!(let tc, scope);
        let _ = ev.set_prototype(tc, te_proto);
        if tc.has_caught() {
            tc.reset();
        }
    }
    let dv = s_val(scope, data);
    let mut dd = v8::PropertyDescriptor::new_from_value(dv.into());
    dd.set_configurable(true);
    let dk = s_val(scope, "data");
    let _ = ev.define_property(scope, dk.into(), &dd);

    let mut vd = v8::PropertyDescriptor::new_from_value(win.into());
    vd.set_configurable(true);
    let vk = s_val(scope, "view");
    let _ = ev.define_property(scope, vk.into(), &vd);

    let mut det_d = v8::PropertyDescriptor::new_from_value(zv.into());
    det_d.set_configurable(true);
    let det_k = s_val(scope, "detail");
    let _ = ev.define_property(scope, det_k.into(), &det_d);
    Some(ev)
}

fn make_input_event<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    win: Local<'_, v8::Object>,
    global: Local<'_, v8::Object>,
    ev_type: &str,
    input_type: &str,
    data: Option<&str>,
    cancelable: bool,
) -> Option<Local<'s, v8::Object>> {
    v8::tc_scope!(let tc, scope);
    let built = get_ctor_in_realm(tc, win, global, "InputEvent").and_then(|ctor| {
        let kv = s_val(tc, ev_type);
        let init = v8::Object::new(tc);
        let tv = v8::Boolean::new(tc, true);
        let cv = v8::Boolean::new(tc, cancelable);
        let it_v = s_val(tc, input_type);
        let data_v: Local<v8::Value> = match data {
            Some(s) => s_val(tc, s).into(),
            None => v8::null(tc).into(),
        };
        set_prop(tc, init, "bubbles", tv.into());
        set_prop(tc, init, "cancelable", cv.into());
        set_prop(tc, init, "composed", tv.into());
        set_prop(tc, init, "inputType", it_v.into());
        set_prop(tc, init, "data", data_v);
        ctor.new_instance(tc, &[kv.into(), init.into()])
    });
    if tc.has_caught() {
        tc.reset();
    }
    if let Some(ev) = built {
        return Some(Local::new(tc, ev));
    }
    let ctor = get_ctor_in_realm(tc, win, global, "Event")?;
    let kv = s_val(tc, ev_type);
    let init = v8::Object::new(tc);
    let tv = v8::Boolean::new(tc, true);
    let cv = v8::Boolean::new(tc, cancelable);
    set_prop(tc, init, "bubbles", tv.into());
    set_prop(tc, init, "cancelable", cv.into());
    set_prop(tc, init, "composed", tv.into());
    let ev = ctor.new_instance(tc, &[kv.into(), init.into()])?;
    let it_v = s_val(tc, input_type);
    let mut itd = v8::PropertyDescriptor::new_from_value(it_v.into());
    itd.set_configurable(true);
    let itk = s_val(tc, "inputType");
    let _ = ev.define_property(tc, itk.into(), &itd);
    let data_v: Local<v8::Value> = match data {
        Some(s) => s_val(tc, s).into(),
        None => v8::null(tc).into(),
    };
    let mut dd = v8::PropertyDescriptor::new_from_value(data_v);
    dd.set_configurable(true);
    let dk = s_val(tc, "data");
    let _ = ev.define_property(tc, dk.into(), &dd);
    Some(Local::new(tc, ev))
}

fn is_text_control(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> bool {
    let nt = get_prop(scope, el, "nodeType")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if nt != 1 {
        return false;
    }
    let tag = get_str_opt(scope, el, "tagName").unwrap_or_default();
    if tag == "TEXTAREA" {
        return true;
    }
    if tag == "INPUT" {
        let ty = el_get_attr(scope, el, "type")
            .unwrap_or_else(|| "text".to_string())
            .to_ascii_lowercase();
        return !matches!(
            ty.as_str(),
            "button"
                | "checkbox"
                | "radio"
                | "submit"
                | "reset"
                | "file"
                | "image"
                | "hidden"
                | "range"
                | "color"
        );
    }
    false
}

fn is_editable_target(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> bool {
    is_text_control(scope, el) || get_bool(scope, el, "isContentEditable")
}

fn still_live(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    orig_doc: Local<'_, v8::Object>,
    frame: Option<Local<'_, v8::Object>>,
) -> bool {
    if !get_bool(scope, el, "isConnected") {
        return false;
    }
    if !get_obj(scope, el, "ownerDocument").is_some_and(|d| d.same_value(orig_doc.into())) {
        return false;
    }
    if let Some(f) = frame {
        if !get_bool(scope, f, "isConnected") {
            return false;
        }
    }
    if is_text_control(scope, el) {
        !get_bool(scope, el, "disabled") && !get_bool(scope, el, "readOnly")
    } else {
        get_bool(scope, el, "isContentEditable")
    }
}

pub(super) fn set_control_val_native(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    next: &str,
) {
    let tag = get_str_opt(scope, el, "tagName").unwrap_or_default();
    let slot = if tag == "TEXTAREA" {
        "textareaValSet"
    } else {
        "inputValSet"
    };
    let val_v = s_val(scope, next);
    let owner_win =
        get_obj(scope, el, "ownerDocument").and_then(|d| get_obj(scope, d, "defaultView"));
    let setter = owner_win
        .and_then(|w| get_input_natives(scope, w))
        .and_then(|nat| get_fn(scope, nat, slot))
        .or_else(|| get_input_natives(scope, global).and_then(|nat| get_fn(scope, nat, slot)));
    if let Some(setter) = setter {
        v8::tc_scope!(let tc, scope);
        let _ = setter.call(tc, el.into(), &[val_v.into()]);
        if !tc.has_caught() {
            return;
        }
        tc.reset();
    }
    set_prop(scope, el, "value", val_v.into());
}

fn mark_user_edit(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    next: &str,
) {
    let next_v = s_val(scope, next);
    let _ = diting_webidl::global_priv_call(
        scope,
        global,
        b"diting#g:markUserEdit",
        &[el.into(), next_v.into()],
    );
}

fn get_utf16_val(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> Vec<u16> {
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

fn sel_bounds(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    len: usize,
) -> (usize, usize) {
    let s = get_prop(scope, el, "selectionStart")
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| v.int32_value(scope))
        .map(|n| (n.max(0) as usize).min(len))
        .unwrap_or(len);
    let e = get_prop(scope, el, "selectionEnd")
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| v.int32_value(scope))
        .map(|n| (n.max(0) as usize).min(len))
        .unwrap_or(s);
    (s, e.max(s))
}

fn set_sel_caret(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>, pos: usize) {
    v8::tc_scope!(let tc, scope);
    let p = v8::Integer::new(tc, pos as i32);
    let _ = call_method(tc, el, "setSelectionRange", &[p.into(), p.into()]);
    if tc.has_caught() {
        tc.reset();
    }
}

fn splice_utf16(cur: &[u16], start: usize, end: usize, ins: &[u16]) -> String {
    let mut out = Vec::with_capacity(cur.len().saturating_sub(end - start) + ins.len());
    out.extend_from_slice(&cur[..start.min(cur.len())]);
    out.extend_from_slice(ins);
    if end < cur.len() {
        out.extend_from_slice(&cur[end..]);
    }
    String::from_utf16_lossy(&out)
}

fn run_text_insert(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    raw_text: &str,
    from_insert_text: bool,
    is_enter: bool,
) {
    let Some(mut ctx) = resolve_active(scope, global) else {
        return;
    };
    let Some(mut el) = ctx.el else {
        return;
    };
    let body = get_obj(scope, ctx.doc, "body");
    let de = get_obj(scope, ctx.doc, "documentElement");
    if body.is_some_and(|b| el.same_value(b.into())) || de.is_some_and(|d| el.same_value(d.into()))
    {
        return;
    }
    if !is_editable_target(scope, el) {
        return;
    }
    let mut is_ctrl = is_text_control(scope, el);
    let tag = get_str_opt(scope, el, "tagName").unwrap_or_default();

    if is_enter {
        if tag == "INPUT" {
            return;
        }
        let enter_type = if tag == "TEXTAREA" {
            "insertLineBreak"
        } else {
            "insertParagraph"
        };
        if let Some(bi) = make_input_event(
            scope,
            ctx.win,
            global,
            "beforeinput",
            enter_type,
            None,
            true,
        ) {
            if !dispatch_native(scope, global, el, bi) {
                return;
            }
        }
        if !still_live(scope, el, ctx.doc, ctx.frame) {
            return;
        }
        if let Some(ti) = make_text_event(scope, global, ctx.win, "\n") {
            if !dispatch_native(scope, global, el, ti) {
                return;
            }
        }
        if !still_live(scope, el, ctx.doc, ctx.frame) {
            return;
        }
        if tag == "TEXTAREA" {
            let cur = get_utf16_val(scope, el);
            let (s0, e0) = sel_bounds(scope, el, cur.len());
            let next0 = splice_utf16(&cur, s0, e0, &[b'\n' as u16]);
            set_control_val_native(scope, global, el, &next0);
            mark_user_edit(scope, global, el, &next0);
            set_sel_caret(scope, el, s0 + 1);
            let _ = diting_webidl::global_priv_call(
                scope,
                global,
                b"diting#g:queueTextSelChange",
                &[el.into()],
            );
        } else {
            v8::tc_scope!(let tc, scope);
            let cmd = s_val(tc, "insertParagraph");
            let fv = v8::Boolean::new(tc, false);
            let nv = v8::null(tc);
            let ok = call_method(
                tc,
                ctx.doc,
                "execCommand",
                &[cmd.into(), fv.into(), nv.into()],
            )
            .is_some();
            if tc.has_caught() || !ok {
                if tc.has_caught() {
                    tc.reset();
                }
                let mut tc_str = get_str_opt(tc, el, "textContent").unwrap_or_default();
                tc_str.push('\n');
                let v = s_val(tc, &tc_str);
                set_prop(tc, el, "textContent", v.into());
            }
        }
        if let Some(in_ev) =
            make_input_event(scope, ctx.win, global, "input", enter_type, None, false)
        {
            dispatch_native(scope, global, el, in_ev);
        }
        return;
    }

    let text: String = if tag == "INPUT" {
        raw_text
            .chars()
            .filter(|&c| c != '\r' && c != '\n')
            .collect()
    } else if tag == "TEXTAREA" {
        let mut out = String::with_capacity(raw_text.len());
        let mut chars = raw_text.chars().peekable();
        while let Some(c) = chars.next() {
            if c == '\r' {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push('\n');
            } else {
                out.push(c);
            }
        }
        out
    } else {
        raw_text.to_string()
    };
    if text.is_empty() {
        return;
    }
    let mut was_readonly = is_ctrl && get_bool(scope, el, "readOnly");
    if let Some(bi) = make_input_event(
        scope,
        ctx.win,
        global,
        "beforeinput",
        "insertText",
        Some(&text),
        true,
    ) {
        if !dispatch_native(scope, global, el, bi) {
            return;
        }
    }
    if from_insert_text {
        if let Some(post_bi) = resolve_active(scope, global) {
            if let Some(pel) = post_bi.el {
                if !pel.same_value(el.into()) && is_editable_target(scope, pel) {
                    el = pel;
                    ctx.doc = post_bi.doc;
                    ctx.win = post_bi.win;
                    ctx.frame = post_bi.frame;
                    is_ctrl = is_text_control(scope, el);
                    was_readonly = is_ctrl && get_bool(scope, el, "readOnly");
                }
            }
        }
    }
    if !was_readonly && !still_live(scope, el, ctx.doc, ctx.frame) {
        return;
    }
    if was_readonly
        && (!get_bool(scope, el, "isConnected")
            || !get_obj(scope, el, "ownerDocument").is_some_and(|d| d.same_value(ctx.doc.into()))
            || ctx
                .frame
                .is_some_and(|f| !get_bool(scope, f, "isConnected")))
    {
        return;
    }

    let pre_val = if is_ctrl {
        get_utf16_val(scope, el)
    } else {
        Vec::new()
    };
    let (pre_start, pre_end) = if is_ctrl {
        sel_bounds(scope, el, pre_val.len())
    } else {
        (0, 0)
    };
    if let Some(ti) = make_text_event(scope, global, ctx.win, &text) {
        if !dispatch_native(scope, global, el, ti) {
            return;
        }
    }
    if was_readonly {
        return;
    }

    let mut edit_el = el;
    let mut edit_doc = ctx.doc;
    let mut edit_win = ctx.win;
    let mut edit_frame = ctx.frame;
    if !is_ctrl {
        if let Some(post_ti) = resolve_active(scope, global) {
            if let Some(pel) = post_ti.el {
                if !pel.same_value(el.into()) && is_editable_target(scope, pel) {
                    edit_el = pel;
                    edit_doc = post_ti.doc;
                    edit_win = post_ti.win;
                    edit_frame = post_ti.frame;
                }
            }
        }
    }
    if !still_live(scope, edit_el, edit_doc, edit_frame) {
        return;
    }

    if is_text_control(scope, edit_el) {
        let cur_val = get_utf16_val(scope, edit_el);
        let (s, e) = sel_bounds(scope, edit_el, cur_val.len());
        let sel_changed =
            edit_el.same_value(el.into()) && (cur_val != pre_val || s != pre_start || e != pre_end);
        let mut ins_u16: Vec<u16> = text.encode_utf16().collect();
        if let Some(max_len) = get_prop(scope, edit_el, "maxLength")
            .and_then(|v| v.int32_value(scope))
            .filter(|&m| m >= 0)
        {
            let kept = cur_val.len().saturating_sub(e.saturating_sub(s));
            let mut avail = (max_len as usize).saturating_sub(kept);
            if avail < ins_u16.len() && avail > 0 {
                let hi = ins_u16[avail - 1];
                let lo = ins_u16[avail];
                if (0xD800..=0xDBFF).contains(&hi) && (0xDC00..=0xDFFF).contains(&lo) {
                    avail -= 1;
                }
            }
            ins_u16.truncate(avail);
        }
        let ins_str = String::from_utf16_lossy(&ins_u16);
        let next = splice_utf16(&cur_val, s, e, &ins_u16);
        set_control_val_native(scope, global, edit_el, &next);
        mark_user_edit(scope, global, edit_el, &next);
        let caret = if from_insert_text && sel_changed {
            s
        } else {
            s + ins_u16.len()
        };
        set_sel_caret(scope, edit_el, caret);
        let _ = diting_webidl::global_priv_call(
            scope,
            global,
            b"diting#g:queueTextSelChange",
            &[edit_el.into()],
        );
        if edit_el.same_value(el.into())
            && !get_obj(scope, edit_doc, "activeElement")
                .is_some_and(|ae| ae.same_value(edit_el.into()))
        {
            v8::tc_scope!(let tc, scope);
            let _ = call_method(tc, edit_el, "focus", &[]);
            if tc.has_caught() {
                tc.reset();
            }
        }
        if let Some(in_ev) = make_input_event(
            scope,
            edit_win,
            global,
            "input",
            "insertText",
            Some(&ins_str),
            false,
        ) {
            dispatch_native(scope, global, edit_el, in_ev);
        }
    } else if get_bool(scope, edit_el, "isContentEditable") {
        let mut inserted = false;
        {
            v8::tc_scope!(let tc, scope);
            if let Some(sel) = call_method(tc, edit_win, "getSelection", &[])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let rc = get_prop(tc, sel, "rangeCount")
                    .and_then(|v| v.int32_value(tc))
                    .unwrap_or(0);
                let anchor_ok = rc > 0
                    && get_obj(tc, sel, "anchorNode").is_some_and(|an| {
                        call_method(tc, edit_el, "contains", &[an.into()])
                            .is_some_and(|v| v.boolean_value(tc))
                    });
                if anchor_ok {
                    let zv = v8::Integer::new(tc, 0);
                    if let Some(r) = call_method(tc, sel, "getRangeAt", &[zv.into()])
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        let _ = call_method(tc, r, "deleteContents", &[]);
                        let tv = s_val(tc, &text);
                        if let Some(tn) = call_method(tc, edit_doc, "createTextNode", &[tv.into()])
                        {
                            let _ = call_method(tc, r, "insertNode", &[tn]);
                            let _ = call_method(tc, r, "setStartAfter", &[tn]);
                            let bv = v8::Boolean::new(tc, true);
                            let _ = call_method(tc, r, "collapse", &[bv.into()]);
                            let _ = call_method(tc, sel, "removeAllRanges", &[]);
                            let _ = call_method(tc, sel, "addRange", &[r.into()]);
                            inserted = true;
                        }
                    }
                }
            }
            if tc.has_caught() {
                tc.reset();
                inserted = false;
            }
        }
        if !inserted {
            let mut tc_str = get_str_opt(scope, edit_el, "textContent").unwrap_or_default();
            tc_str.push_str(&text);
            let v = s_val(scope, &tc_str);
            set_prop(scope, edit_el, "textContent", v.into());
        }
        if let Some(in_ce) = make_input_event(
            scope,
            edit_win,
            global,
            "input",
            "insertText",
            Some(&text),
            false,
        ) {
            dispatch_native(scope, global, edit_el, in_ce);
        }
    }
}

#[allow(clippy::too_many_arguments)] // internal KeyboardEvent init fields
fn dispatch_key_ev(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ev_type: &str,
    key: &str,
    code: &str,
    modifiers: i64,
    key_code: i64,
    char_code: i64,
    which: i64,
) -> bool {
    let Some(ctx) = resolve_active(scope, global) else {
        return true;
    };
    let target = ctx
        .el
        .or_else(|| get_obj(scope, ctx.doc, "body"))
        .or_else(|| get_obj(scope, ctx.doc, "documentElement"));
    let Some(target) = target else {
        return true;
    };
    let Some(ctor) = get_ctor_in_realm(scope, ctx.win, global, "KeyboardEvent") else {
        return true;
    };
    let kv = s_val(scope, ev_type);
    let init = v8::Object::new(scope);
    let key_v = s_val(scope, key);
    let code_v = s_val(scope, code);
    let tv = v8::Boolean::new(scope, true);
    let alt_v = v8::Boolean::new(scope, modifiers & 1 != 0);
    let ctrl_v = v8::Boolean::new(scope, modifiers & 2 != 0);
    let meta_v = v8::Boolean::new(scope, modifiers & 4 != 0);
    let shift_v = v8::Boolean::new(scope, modifiers & 8 != 0);
    let kc_v = v8::Number::new(scope, key_code as f64);
    let cc_v = v8::Number::new(scope, char_code as f64);
    let wh_v = v8::Number::new(scope, which as f64);
    set_prop(scope, init, "key", key_v.into());
    set_prop(scope, init, "code", code_v.into());
    set_prop(scope, init, "bubbles", tv.into());
    set_prop(scope, init, "cancelable", tv.into());
    set_prop(scope, init, "composed", tv.into());
    set_prop(scope, init, "view", ctx.win.into());
    set_prop(scope, init, "altKey", alt_v.into());
    set_prop(scope, init, "ctrlKey", ctrl_v.into());
    set_prop(scope, init, "metaKey", meta_v.into());
    set_prop(scope, init, "shiftKey", shift_v.into());
    set_prop(scope, init, "keyCode", kc_v.into());
    set_prop(scope, init, "charCode", cc_v.into());
    set_prop(scope, init, "which", wh_v.into());
    let Some(ev) = ctor.new_instance(scope, &[kv.into(), init.into()]) else {
        return true;
    };
    dispatch_native(scope, global, target, ev)
}

fn do_select_all(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let Some(ctx) = resolve_active(scope, global) else {
        return;
    };
    let Some(el) = ctx.el else {
        return;
    };
    let tag = get_str_opt(scope, el, "tagName").unwrap_or_default();
    if tag == "INPUT" || tag == "TEXTAREA" {
        let len = get_utf16_val(scope, el).len();
        v8::tc_scope!(let tc, scope);
        let zv = v8::Integer::new(tc, 0);
        let lv = v8::Integer::new(tc, len as i32);
        let _ = call_method(tc, el, "setSelectionRange", &[zv.into(), lv.into()]);
        if tc.has_caught() {
            tc.reset();
        }
    } else if get_bool(scope, el, "isContentEditable") {
        v8::tc_scope!(let tc, scope);
        if let Some(r) = call_method(tc, ctx.doc, "createRange", &[])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let _ = call_method(tc, r, "selectNodeContents", &[el.into()]);
            if let Some(s) = call_method(tc, ctx.win, "getSelection", &[])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let _ = call_method(tc, s, "removeAllRanges", &[]);
                let _ = call_method(tc, s, "addRange", &[r.into()]);
            }
        }
        if tc.has_caught() {
            tc.reset();
        }
    }
}

fn do_delete(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>, forward: bool) {
    let Some(ctx) = resolve_active(scope, global) else {
        return;
    };
    let Some(el) = ctx.el else {
        return;
    };
    let tag = get_str_opt(scope, el, "tagName").unwrap_or_default();
    if tag != "INPUT" && tag != "TEXTAREA" {
        if get_bool(scope, el, "isContentEditable") {
            let _ = handle_contenteditable_delete(scope, global, ctx.win, el, forward);
        }
        return;
    }
    if get_bool(scope, el, "readOnly") || get_bool(scope, el, "disabled") {
        return;
    }
    let cur = get_utf16_val(scope, el);
    let (mut s, mut e) = sel_bounds(scope, el, cur.len());
    if !forward {
        if s == e && s > 0 {
            s -= 1;
            if s > 0
                && (0xDC00..=0xDFFF).contains(&cur[s])
                && (0xD800..=0xDBFF).contains(&cur[s - 1])
            {
                s -= 1;
            }
        }
    } else if s == e && e < cur.len() {
        e += 1;
        if e < cur.len()
            && (0xD800..=0xDBFF).contains(&cur[e - 1])
            && (0xDC00..=0xDFFF).contains(&cur[e])
        {
            e += 1;
        }
    }
    if s == e {
        return;
    }
    let input_type = if forward {
        "deleteContentForward"
    } else {
        "deleteContentBackward"
    };
    if let Some(bi) = make_input_event(
        scope,
        ctx.win,
        global,
        "beforeinput",
        input_type,
        None,
        true,
    ) {
        if !dispatch_native(scope, global, el, bi) {
            return;
        }
    }
    let next = splice_utf16(&cur, s, e, &[]);
    set_control_val_native(scope, global, el, &next);
    mark_user_edit(scope, global, el, &next);
    set_sel_caret(scope, el, s);
    let _ = diting_webidl::global_priv_call(
        scope,
        global,
        b"diting#g:queueTextSelChange",
        &[el.into()],
    );
    if let Some(in_ev) = make_input_event(scope, ctx.win, global, "input", input_type, None, false)
    {
        dispatch_native(scope, global, el, in_ev);
    }
}

fn do_submit_form(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let Some(ctx) = resolve_active(scope, global) else {
        return;
    };
    let Some(el) = ctx.el else {
        return;
    };
    if get_str_opt(scope, el, "tagName").as_deref() == Some("INPUT") {
        if let Some(form) = get_obj(scope, el, "form") {
            let ty = el_get_attr(scope, el, "type")
                .unwrap_or_else(|| "text".to_string())
                .to_ascii_lowercase();
            if ty != "button" && ty != "reset" {
                v8::tc_scope!(let tc, scope);
                let _ = call_method(tc, form, "requestSubmit", &[]);
                if tc.has_caught() {
                    tc.reset();
                }
            }
        }
    }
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

fn handle_scroll_or_caret_key(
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

fn flush_key_scrollend_on_keyup(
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

impl JsRuntime {
    pub fn insert_text_native(&mut self, text: &str, timeout: Duration) -> Result<(), String> {
        if text.is_empty() {
            return Ok(());
        }
        self.heal_before_entry();
        let token = self.arm_watchdog(timeout);
        self.runtime.with_active_scope(|scope| {
            v8::tc_scope!(let tc, scope);
            let global = tc.get_current_context().global(tc);
            run_text_insert(tc, global, text, true, false);
            if tc.has_caught() {
                tc.reset();
            }
        });
        let fired = self.disarm_watchdog(token);
        if fired {
            return Err("insertText timed out".to_string());
        }
        Ok(())
    }

    pub fn dispatch_key_event_native(
        &mut self,
        ev: &NativeKeyEvent,
        timeout: Duration,
    ) -> Result<(), String> {
        self.heal_before_entry();
        let token = self.arm_watchdog(timeout);
        self.runtime.with_active_scope(|scope| {
            v8::tc_scope!(let tc, scope);
            let global = tc.get_current_context().global(tc);
            let key = if ev.key == "\r" {
                "Enter"
            } else {
                ev.key.as_str()
            };
            let press_code = if key == "Enter" || ev.text == "\r" || ev.text == "\n" {
                13
            } else {
                ev.text
                    .chars()
                    .next()
                    .map(|c| c as i64)
                    .or_else(|| {
                        (key.chars().count() == 1).then(|| key.chars().next().unwrap() as i64)
                    })
                    .unwrap_or(ev.vk)
            };
            let is_enter = key == "Enter" || ev.text == "\r" || ev.text == "\n";
            let has_cmd = |c: &str| ev.commands.iter().any(|x| x == c);

            match ev.kind {
                NativeKeyKind::KeyUp => {
                    let up_ok = dispatch_key_ev(
                        tc,
                        global,
                        "keyup",
                        key,
                        &ev.code,
                        ev.modifiers,
                        ev.vk,
                        0,
                        ev.vk,
                    );
                    flush_key_scrollend_on_keyup(tc, global, key);
                    if up_ok && key == " " && (ev.modifiers & 0b0111) == 0 {
                        if let Some(el) = resolve_active(tc, global).and_then(|c| c.el) {
                            if is_space_activatable(tc, el) && !is_text_control(tc, el) {
                                dispatch_synthetic_activation_click(tc, global, el);
                            }
                        }
                    }
                }
                NativeKeyKind::RawKeyDown => {
                    if dispatch_key_ev(
                        tc,
                        global,
                        "keydown",
                        key,
                        &ev.code,
                        ev.modifiers,
                        ev.vk,
                        0,
                        ev.vk,
                    ) {
                        if (ev.modifiers & 0b110 != 0 && key.eq_ignore_ascii_case("a"))
                            || has_cmd("selectAll")
                        {
                            do_select_all(tc, global);
                        } else if (key == "Backspace" && ev.modifiers & 0b111 == 0)
                            || has_cmd("deleteBackward")
                        {
                            do_delete(tc, global, false);
                        } else if (key == "Delete" && ev.modifiers & 0b111 == 0)
                            || has_cmd("deleteForward")
                        {
                            do_delete(tc, global, true);
                        } else if key == "Escape" && ev.modifiers & 0b1111 == 0 {
                            let _ = diting_webidl::global_priv_call(
                                tc,
                                global,
                                b"diting#g:handleCloseRequest",
                                &[],
                            );
                        } else {
                            handle_scroll_or_caret_key(tc, global, key, ev.modifiers);
                        }
                    }
                }
                NativeKeyKind::KeyDown => {
                    if dispatch_key_ev(
                        tc,
                        global,
                        "keydown",
                        key,
                        &ev.code,
                        ev.modifiers,
                        ev.vk,
                        0,
                        ev.vk,
                    ) {
                        if (ev.modifiers & 0b110 != 0 && key.eq_ignore_ascii_case("a"))
                            || has_cmd("selectAll")
                        {
                            do_select_all(tc, global);
                        } else if (key == "Backspace" && ev.modifiers & 0b111 == 0)
                            || has_cmd("deleteBackward")
                        {
                            do_delete(tc, global, false);
                        } else if (key == "Delete" && ev.modifiers & 0b111 == 0)
                            || has_cmd("deleteForward")
                        {
                            do_delete(tc, global, true);
                        } else if key == "Escape" && ev.modifiers & 0b1111 == 0 {
                            let _ = diting_webidl::global_priv_call(
                                tc,
                                global,
                                b"diting#g:handleCloseRequest",
                                &[],
                            );
                        } else if is_enter {
                            if dispatch_key_ev(
                                tc,
                                global,
                                "keypress",
                                key,
                                &ev.code,
                                ev.modifiers,
                                press_code,
                                press_code,
                                press_code,
                            ) {
                                if let Some(el) = resolve_active(tc, global).and_then(|c| c.el) {
                                    if is_enter_activatable(tc, el) {
                                        dispatch_synthetic_activation_click(tc, global, el);
                                    } else {
                                        run_text_insert(tc, global, "\n", false, true);
                                        do_submit_form(tc, global);
                                    }
                                } else {
                                    run_text_insert(tc, global, "\n", false, true);
                                    do_submit_form(tc, global);
                                }
                            }
                        } else if !ev.text.is_empty()
                            && dispatch_key_ev(
                                tc,
                                global,
                                "keypress",
                                key,
                                &ev.code,
                                ev.modifiers,
                                press_code,
                                press_code,
                                press_code,
                            )
                        {
                            if key == " " {
                                handle_scroll_or_caret_key(tc, global, key, ev.modifiers);
                            }
                            run_text_insert(tc, global, &ev.text, false, false);
                        } else {
                            handle_scroll_or_caret_key(tc, global, key, ev.modifiers);
                        }
                    }
                }
                NativeKeyKind::Char => {
                    if dispatch_key_ev(
                        tc,
                        global,
                        "keypress",
                        key,
                        &ev.code,
                        ev.modifiers,
                        press_code,
                        press_code,
                        press_code,
                    ) {
                        if is_enter {
                            run_text_insert(tc, global, "\n", false, true);
                            do_submit_form(tc, global);
                        } else if !ev.text.is_empty() {
                            run_text_insert(tc, global, &ev.text, false, false);
                        }
                    }
                }
            }
            if tc.has_caught() {
                tc.reset();
            }
        });
        let fired = self.disarm_watchdog(token);
        if fired {
            return Err("key event timed out".to_string());
        }
        Ok(())
    }
}
