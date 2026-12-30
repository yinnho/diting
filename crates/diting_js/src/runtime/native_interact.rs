//! Native V8 DOM interaction executors for non-CDP session actions (Phase F2).
//!
//! Replaces `CLICK_RECHECK_SCRIPT`, `input_by_index`, `set_files_by_selector`,
//! and `wait(selector)` JS blobs in `diting-browser/src/session/interact_actions.rs`
//! with direct V8 C++ API calls bounded by the isolate watchdog — zero JS
//! script compilation and zero `JSON.stringify` round-trips.

use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde_json::{Value, json};
use v8::Local;

use super::JsRuntime;
use super::subresource_boot::{
    call_method, el_get_attr, el_has_attr, get_bool, get_fn, get_obj, get_prop, get_str_opt, s_val,
    set_prop,
};

pub(super) fn mark_trusted<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    ev: Local<'s, v8::Object>,
) -> Local<'s, v8::Object> {
    if let Some(f) = diting_webidl::global_priv_get(scope, global, b"diting#g:markTrusted")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        v8::tc_scope!(let tc, scope);
        if let Some(res) = f
            .call(tc, global.into(), &[ev.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            return Local::new(tc, res);
        }
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
        }
    }
    ev
}

/// Dispatch `ev` on `target` via the pristine `EventTarget.prototype.dispatchEvent`
/// captured at realm bootstrap in `diting#g:inputNatives` (checking the target's
/// owning iframe window first, then `global`), preventing author poisoning of
/// `el.dispatchEvent` or `EventTarget.prototype.dispatchEvent`.
pub(super) fn dispatch_native_event(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    target: Local<'_, v8::Object>,
    ev: Local<'_, v8::Object>,
) -> bool {
    let owner_win =
        get_obj(scope, target, "ownerDocument").and_then(|d| get_obj(scope, d, "defaultView"));
    let disp_fn = owner_win
        .and_then(|w| diting_webidl::global_priv_get(scope, w, b"diting#g:inputNatives"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|nat| get_fn(scope, nat, "dispatchEvent"))
        .or_else(|| {
            diting_webidl::global_priv_get(scope, global, b"diting#g:inputNatives")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|nat| get_fn(scope, nat, "dispatchEvent"))
        })
        .or_else(|| {
            get_obj(scope, global, "EventTarget")
                .and_then(|et| get_obj(scope, et, "prototype"))
                .and_then(|p| get_fn(scope, p, "dispatchEvent"))
        });
    v8::tc_scope!(let tc, scope);
    let res = if let Some(df) = disp_fn {
        df.call(tc, target.into(), &[ev.into()])
            .is_none_or(|v| v.boolean_value(tc))
    } else {
        call_method(tc, target, "dispatchEvent", &[ev.into()]).is_none_or(|v| v.boolean_value(tc))
    };
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
        return true;
    }
    res
}

pub(super) fn frame_scope_of<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> Option<(Local<'s, v8::Object>, Local<'s, v8::Object>)> {
    let mut cur = Some(Local::new(scope, el));
    for _ in 0..256 {
        let Some(n) = cur else {
            break;
        };
        if get_bool(scope, n, "_isIframeDocRoot") {
            let doc = get_obj(scope, n, "_ownerDoc")?;
            let ifr = diting_webidl::get_iframe_el(scope, doc)?;
            let win = diting_webidl::get_iframe_win(scope, ifr)
                .or_else(|| get_obj(scope, ifr, "contentWindow"))?;
            return Some((doc, win));
        }
        cur = get_obj(scope, n, "parentNode");
    }
    let main_doc = get_obj(scope, global, "document");
    if let Some(od) = get_obj(scope, el, "ownerDocument") {
        let is_main = main_doc.is_some_and(|md| od.same_value(md.into()));
        if !is_main {
            let ifr = diting_webidl::get_iframe_el(scope, od);
            let win = get_obj(scope, od, "defaultView").or_else(|| {
                ifr.and_then(|f| {
                    diting_webidl::get_iframe_win(scope, f)
                        .or_else(|| get_obj(scope, f, "contentWindow"))
                })
            });
            if let Some(w) = win {
                return Some((od, w));
            }
        }
    }
    None
}

pub(super) fn in_frame_scope<R>(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    frame: Option<(Local<'_, v8::Object>, Local<'_, v8::Object>)>,
    f: impl FnOnce(&mut v8::PinScope<'_, '_>, Local<'_, v8::Object>) -> R,
) -> R {
    let Some((fdoc, fwin)) = frame else {
        return f(scope, global);
    };
    // For cross-origin/sandboxed iframes, enter the isolated child `v8::Context`
    // directly so constructed events, prototype setters, focus, and click
    // handlers execute in the iframe's own realm without mutating `top_global`
    // or leaking top-realm objects across origins. Same-origin iframes keep
    // the `__ditingWinSlot` swap below so top-realm listeners attached to
    // same-origin child nodes still observe `document === f.contentDocument`.
    let mut f_opt = Some(f);
    if let Some(res) = diting_webidl::with_iframe_win_context(scope, global, fwin, true, |cscope| {
        let child_global = cscope.get_current_context().global(cscope);
        let func = f_opt.take().expect("in_frame_scope closure runs once");
        func(cscope, child_global)
    }) {
        return res;
    }
    let f = f_opt.expect("in_frame_scope closure unconsumed on None");
    let sl = get_obj(scope, global, "__ditingWinSlot");
    let saved_slot = sl.map(|s| {
        (
            get_prop(scope, s, "document"),
            get_prop(scope, s, "window"),
            get_prop(scope, s, "self"),
            get_prop(scope, s, "frames"),
        )
    });
    let saved_g = (
        get_prop(scope, global, "document"),
        get_prop(scope, global, "window"),
        get_prop(scope, global, "self"),
        get_prop(scope, global, "frames"),
    );
    if let Some(s) = sl {
        diting_webidl::dom_wrapper::mark_win_self_override(scope);
        set_prop(scope, s, "document", fdoc.into());
        set_prop(scope, s, "window", fwin.into());
        set_prop(scope, s, "self", fwin.into());
        set_prop(scope, s, "frames", fwin.into());
    }
    set_prop(scope, global, "document", fdoc.into());
    set_prop(scope, global, "window", fwin.into());
    set_prop(scope, global, "self", fwin.into());
    set_prop(scope, global, "frames", fwin.into());

    let out = f(scope, fwin);

    if let (Some(s), Some((d, w, sf, fr))) = (sl, saved_slot) {
        if let Some(v) = d {
            set_prop(scope, s, "document", v);
        }
        if let Some(v) = w {
            set_prop(scope, s, "window", v);
        }
        if let Some(v) = sf {
            set_prop(scope, s, "self", v);
        }
        if let Some(v) = fr {
            set_prop(scope, s, "frames", v);
        }
    }
    if let Some(v) = saved_g.0 {
        set_prop(scope, global, "document", v);
    }
    if let Some(v) = saved_g.1 {
        set_prop(scope, global, "window", v);
    }
    if let Some(v) = saved_g.2 {
        set_prop(scope, global, "self", v);
    }
    if let Some(v) = saved_g.3 {
        set_prop(scope, global, "frames", v);
    }
    out
}

fn is_text_entry_input_type(ty: &str) -> bool {
    !matches!(
        ty,
        "button"
            | "submit"
            | "reset"
            | "image"
            | "checkbox"
            | "radio"
            | "file"
            | "hidden"
            | "range"
            | "color"
    )
}

fn is_mousedown_focusable(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> bool {
    if get_prop(scope, el, "nodeType").and_then(|v| v.int32_value(scope)) != Some(1) {
        return false;
    }
    let dk = s_val(scope, "disabled");
    if call_method(scope, el, "hasAttribute", &[dk.into()]).is_some_and(|v| v.boolean_value(scope))
        || get_bool(scope, el, "disabled")
    {
        return false;
    }
    let ln = get_str_opt(scope, el, "localName").unwrap_or_default();
    if ln == "input"
        && el_get_attr(scope, el, "type").is_some_and(|t| t.trim().eq_ignore_ascii_case("hidden"))
    {
        return false;
    }
    if let Some(ti) = el_get_attr(scope, el, "tabindex") {
        let trimmed = ti.trim_matches(['\t', '\n', '\x0c', '\r', ' ']);
        if trimmed.parse::<i32>().is_ok() {
            return true;
        }
    }
    match ln.as_str() {
        "button" | "input" | "select" | "textarea" | "iframe" | "summary" | "embed" | "object" => {
            true
        }
        "a" | "area" => {
            let hk = s_val(scope, "href");
            call_method(scope, el, "hasAttribute", &[hk.into()])
                .is_some_and(|v| v.boolean_value(scope))
        }
        "audio" | "video" => {
            let ck = s_val(scope, "controls");
            call_method(scope, el, "hasAttribute", &[ck.into()])
                .is_some_and(|v| v.boolean_value(scope))
        }
        _ => get_bool(scope, el, "isContentEditable"),
    }
}

fn has_inert_ancestor(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> bool {
    let ik = s_val(scope, "inert");
    let mut cur = Some(el);
    for _ in 0..256 {
        let Some(node) = cur else {
            break;
        };
        if get_prop(scope, node, "nodeType").and_then(|v| v.int32_value(scope)) == Some(1)
            && call_method(scope, node, "hasAttribute", &[ik.into()])
                .is_some_and(|v| v.boolean_value(scope))
        {
            return true;
        }
        cur = get_obj(scope, node, "parentNode");
    }
    false
}

pub(super) fn focus_text_entry(scope: &mut v8::PinScope<'_, '_>, target: Local<'_, v8::Object>) {
    v8::tc_scope!(let tc, scope);
    let global = tc.get_current_context().global(tc);
    let target_ln = get_str_opt(tc, target, "localName").unwrap_or_default();
    if target_ln != "input"
        && target_ln != "textarea"
        && super::native_keyboard_edit::focus_and_place_caret_in_editable(tc, global, target)
    {
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
        }
        return;
    }

    // HTML §6.6.3: walk up from the pointer hit target to the nearest
    // focusable ancestor (forwarding non-focusable <label> to label.control).
    let mut focus_target: Option<Local<v8::Object>> = None;
    let mut cur = Some(target);
    for _ in 0..256 {
        let Some(el) = cur else {
            break;
        };
        if get_prop(tc, el, "nodeType").and_then(|v| v.int32_value(tc)) != Some(1) {
            break;
        }
        if is_mousedown_focusable(tc, el) && !has_inert_ancestor(tc, el) {
            focus_target = Some(el);
            break;
        }
        if get_str_opt(tc, el, "localName").as_deref() == Some("label")
            && let Some(ctrl) = get_obj(tc, el, "control")
            && is_mousedown_focusable(tc, ctrl)
            && !has_inert_ancestor(tc, ctrl)
        {
            focus_target = Some(ctrl);
            break;
        }
        cur = get_obj(tc, el, "parentNode");
    }

    let Some(ft) = focus_target else {
        // Clicking a non-focusable area clears focus from any previously
        // focused control.
        if let Some(doc) =
            get_obj(tc, target, "ownerDocument").or_else(|| get_obj(tc, global, "document"))
            && let Some(ae) = get_obj(tc, doc, "activeElement")
        {
            let ae_ln = get_str_opt(tc, ae, "localName").unwrap_or_default();
            if ae_ln != "body" && ae_ln != "html" && !ae.same_value(target.into()) {
                let _ = call_method(tc, ae, "blur", &[]);
            }
        }
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
        }
        return;
    };

    let _ = call_method(tc, ft, "focus", &[]);
    let ft_ln = get_str_opt(tc, ft, "localName").unwrap_or_default();
    let is_text_entry = ft_ln == "textarea"
        || (ft_ln == "input"
            && is_text_entry_input_type(
                &el_get_attr(tc, ft, "type")
                    .unwrap_or_else(|| "text".to_string())
                    .to_ascii_lowercase(),
            ));
    if is_text_entry
        && let Some(v) = get_prop(tc, ft, "value")
        && let Ok(vs) = Local::<v8::String>::try_from(v)
    {
        let len = v8::Integer::new(tc, vs.length() as i32);
        let _ = call_method(tc, ft, "setSelectionRange", &[len.into(), len.into()]);
    }
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
    }
}

pub(super) fn set_field_value(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    field: &str,
    value: Local<'_, v8::Value>,
) {
    v8::tc_scope!(let tc, scope);
    if let Some(obj_ctor) = get_obj(tc, global, "Object") {
        let fk = s_val(tc, field);
        let mut proto = el
            .get_prototype(tc)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
        for _ in 0..32 {
            let Some(p) = proto else {
                break;
            };
            if let Some(desc) = call_method(
                tc,
                obj_ctor,
                "getOwnPropertyDescriptor",
                &[p.into(), fk.into()],
            )
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                && let Some(setter) = get_fn(tc, desc, "set")
            {
                let _ = setter.call(tc, el.into(), &[value]);
                if tc.has_caught() {
                    diting_runtime::tc_reset_safe!(tc);
                }
                return;
            }
            proto = p
                .get_prototype(tc)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok());
        }
    }
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
    }
    set_prop(tc, el, field, value);
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
    }
}

fn dispatch_bubbles_event(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    kind: &str,
) {
    v8::tc_scope!(let tc, scope);
    if let Some(ev_ctor) = get_fn(tc, global, "Event") {
        let kv = s_val(tc, kind);
        let init = v8::Object::new(tc);
        let tv = v8::Boolean::new(tc, true);
        set_prop(tc, init, "bubbles", tv.into());
        if let Some(ev) = ev_ctor.new_instance(tc, &[kv.into(), init.into()]) {
            let _ = dispatch_native_event(tc, global, el, ev);
        }
    }
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
    }
}

fn enter_default(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) {
    v8::tc_scope!(let tc, scope);
    let ln = get_str_opt(tc, el, "localName").unwrap_or_default();
    if ln.is_empty() || ln == "textarea" {
        return;
    }
    let ty = if ln == "input" {
        get_str_opt(tc, el, "type")
            .unwrap_or_else(|| "text".to_string())
            .to_ascii_lowercase()
    } else {
        String::new()
    };
    let activatable = matches!(ln.as_str(), "button" | "a" | "area")
        || (ln == "input"
            && matches!(
                ty.as_str(),
                "button" | "submit" | "reset" | "image" | "checkbox" | "radio" | "file"
            ));
    if activatable {
        let _ = call_method(tc, el, "click", &[]);
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
        }
        return;
    }
    let form = get_obj(tc, el, "form").or_else(|| {
        let fv = s_val(tc, "form");
        call_method(tc, el, "closest", &[fv.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    });
    if let Some(form) = form {
        if get_fn(tc, form, "requestSubmit").is_some() {
            let _ = call_method(tc, form, "requestSubmit", &[]);
        } else {
            let _ = call_method(tc, form, "submit", &[]);
        }
    }
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
    }
}

fn wrap_nid<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    nid: u64,
) -> Option<Local<'s, v8::Object>> {
    let nid_i = i32::try_from(nid).ok()?;
    Local::<v8::Object>::try_from(diting_webidl::wrap_nid_value(scope, global, nid_i)).ok()
}

fn composed_disabled_or_inert(
    scope: &mut v8::PinScope<'_, '_>,
    node: Local<'_, v8::Object>,
    check_disabled: bool,
) -> bool {
    if check_disabled {
        if get_bool(scope, node, "disabled") {
            return true;
        }
        let dsel = s_val(scope, ":disabled");
        v8::tc_scope!(let tc, scope);
        let m =
            call_method(tc, node, "matches", &[dsel.into()]).is_some_and(|v| v.boolean_value(tc));
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
        } else if m {
            return true;
        }
    }
    let mut cur = Some(Local::new(scope, node));
    for _ in 0..64 {
        let Some(c) = cur else {
            break;
        };
        let nt = get_prop(scope, c, "nodeType")
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(0);
        if nt == 1 {
            if el_has_attr(scope, c, "inert") {
                return true;
            }
            if check_disabled && el_get_attr(scope, c, "aria-disabled").as_deref() == Some("true") {
                return true;
            }
        }
        if let Some(pe) = get_obj(scope, c, "parentElement") {
            cur = Some(pe);
        } else if let Some(rn) = call_method(scope, c, "getRootNode", &[])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if let Some(host) = get_obj(scope, rn, "host") {
                cur = Some(host);
            } else if let Some(ifr) = diting_webidl::get_iframe_el(scope, rn) {
                cur = Some(ifr);
            } else if let Some(ifr) = get_obj(scope, c, "_ownerDoc")
                .and_then(|od| diting_webidl::get_iframe_el(scope, od))
            {
                cur = Some(ifr);
            } else {
                break;
            }
        } else {
            break;
        }
    }
    false
}

fn composed_contains(
    scope: &mut v8::PinScope<'_, '_>,
    anc: Local<'_, v8::Object>,
    node: Local<'_, v8::Object>,
) -> bool {
    if anc.same_value(node.into()) {
        return true;
    }
    if call_method(scope, anc, "contains", &[node.into()]).is_some_and(|v| v.boolean_value(scope)) {
        return true;
    }
    let mut cur = Some(Local::new(scope, node));
    for _ in 0..64 {
        let Some(c) = cur else {
            break;
        };
        if c.same_value(anc.into()) {
            return true;
        }
        cur = get_obj(scope, c, "parentNode").or_else(|| get_obj(scope, c, "host"));
    }
    false
}

fn desc_element(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> String {
    let Some(tag) = get_str_opt(scope, el, "tagName").filter(|s| !s.is_empty()) else {
        return "unknown".to_string();
    };
    let mut s = format!("<{}", tag.to_ascii_lowercase());
    if let Some(id) = get_str_opt(scope, el, "id").filter(|x| !x.is_empty()) {
        s.push_str(&format!(" id=\"{id}\""));
    }
    if let Some(cls) = get_str_opt(scope, el, "className").filter(|x| !x.is_empty()) {
        let short: String = cls.chars().take(60).collect();
        s.push_str(&format!(" class=\"{short}\""));
    }
    s.push('>');
    s
}

fn set_input_value_with_tracker(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    tag_upper: &str,
    new_val: &str,
) {
    if let Some(tracker) = get_obj(scope, el, "_valueTracker") {
        let empty = s_val(scope, "");
        let _ = call_method(scope, tracker, "setValue", &[empty.into()]);
    }
    let proto_name = if tag_upper == "TEXTAREA" {
        "HTMLTextAreaElement"
    } else {
        "HTMLInputElement"
    };
    let val_v = s_val(scope, new_val);
    let setter = get_obj(scope, global, proto_name)
        .and_then(|c| get_obj(scope, c, "prototype"))
        .and_then(|proto| {
            let obj_ctor = get_obj(scope, global, "Object")?;
            let vk = s_val(scope, "value");
            call_method(
                scope,
                obj_ctor,
                "getOwnPropertyDescriptor",
                &[proto.into(), vk.into()],
            )
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|d| get_fn(scope, d, "set"))
        });
    if let Some(setter) = setter {
        let _ = setter.call(scope, el.into(), &[val_v.into()]);
    } else {
        set_prop(scope, el, "value", val_v.into());
    }
}

const MAX_DEEP_SELECTOR_DEPTH: usize = 8;

/// Query `selector` inside `root` (`Document` or `ShadowRoot`), falling back to
/// open shadow roots and same-origin/cross-origin `<iframe>` subdocuments via
/// the engine-private `diting#iframeDoc` handle.
fn find_selector_deep<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    root: Local<'_, v8::Object>,
    selector: Local<'_, v8::String>,
    depth: usize,
) -> Option<Local<'s, v8::Object>> {
    if depth > MAX_DEEP_SELECTOR_DEPTH {
        return None;
    }
    {
        v8::tc_scope!(let tc, scope);
        let direct = call_method(tc, root, "querySelector", &[selector.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
        } else if let Some(el) = direct {
            return Some(Local::new(tc, el));
        }
    }
    if depth >= MAX_DEEP_SELECTOR_DEPTH {
        return None;
    }
    let ifr_sel = s_val(scope, "iframe, frame");
    let frames = {
        v8::tc_scope!(let tc, scope);
        let r = call_method(tc, root, "querySelectorAll", &[ifr_sel.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
            None
        } else {
            r
        }
    };
    if let Some(frames) = frames {
        let len = get_prop(scope, frames, "length")
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0)
            .min(32);
        for i in 0..len {
            let Some(f) = frames
                .get_index(scope, i)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                continue;
            };
            let idoc = diting_webidl::get_iframe_doc(scope, f)
                .or_else(|| get_obj(scope, f, "contentDocument"));
            if let Some(idoc) = idoc
                && let Some(hit) = find_selector_deep(scope, idoc, selector, depth + 1)
            {
                return Some(hit);
            }
        }
    }
    let star = s_val(scope, "*");
    let all = {
        v8::tc_scope!(let tc, scope);
        let r = call_method(tc, root, "querySelectorAll", &[star.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
            None
        } else {
            r
        }
    };
    if let Some(all) = all {
        let len = get_prop(scope, all, "length")
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0)
            .min(2048);
        for i in 0..len {
            let Some(el) = all
                .get_index(scope, i)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                continue;
            };
            let sr = get_obj(scope, el, "shadowRoot");
            if let Some(sr) = sr
                && let Some(hit) = find_selector_deep(scope, sr, selector, depth + 1)
            {
                return Some(hit);
            }
        }
    }
    None
}

fn read_chooser_on_win<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    win: Local<'_, v8::Object>,
) -> Option<(Local<'s, v8::Object>, f64)> {
    let rec = get_obj(scope, win, "__ditingFileChooser")?;
    let el = get_obj(scope, rec, "el")?;
    let at_ms = get_prop(scope, rec, "at")
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    Some((el, at_ms))
}

fn find_latest_file_chooser_in_doc<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    top_global: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
    depth: usize,
    best: &mut Option<(Local<'s, v8::Object>, f64)>,
) {
    if depth >= MAX_DEEP_SELECTOR_DEPTH {
        return;
    }
    let ifr_sel = s_val(scope, "iframe, frame");
    let frames = {
        v8::tc_scope!(let tc, scope);
        let r = call_method(tc, doc, "querySelectorAll", &[ifr_sel.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
            None
        } else {
            r
        }
    };
    let Some(frames) = frames else {
        return;
    };
    let len = get_prop(scope, frames, "length")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0)
        .min(32);
    for i in 0..len {
        let Some(f) = frames
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        if let Some(fwin) = diting_webidl::get_iframe_win(scope, f) {
            if let Some(cand) = read_chooser_on_win(scope, fwin)
                && best.as_ref().is_none_or(|(_, bt)| cand.1 >= *bt)
            {
                *best = Some(cand);
            }
            let mut nested_cand: Option<(v8::Global<v8::Object>, f64)> = None;
            let _ = diting_webidl::with_iframe_win_context(scope, top_global, fwin, true, |cs| {
                let cg = cs.get_current_context().global(cs);
                if let Some((el, at)) = read_chooser_on_win(cs, cg) {
                    nested_cand = Some((v8::Global::new(cs, el), at));
                }
            });
            if let Some((el_g, at)) = nested_cand
                && best.as_ref().is_none_or(|(_, bt)| at >= *bt)
            {
                *best = Some((Local::new(scope, &el_g), at));
            }
        }
        if let Some(idoc) = diting_webidl::get_iframe_doc(scope, f) {
            find_latest_file_chooser_in_doc(scope, top_global, idoc, depth + 1, best);
        }
    }
}

fn find_latest_file_chooser<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    top_global: Local<'_, v8::Object>,
    top_doc: Local<'_, v8::Object>,
) -> Option<(Local<'s, v8::Object>, f64)> {
    let mut best = read_chooser_on_win(scope, top_global);
    find_latest_file_chooser_in_doc(scope, top_global, top_doc, 0, &mut best);
    best
}

impl JsRuntime {
    /// Direct scroll-into-view + `el.click()` on a DOM element by nid natively
    /// via V8 APIs (replaces `Page::click_element`'s `globalThis._wrap` evals).
    pub fn click_element_direct_by_nid(&mut self, nid: u64, timeout: Duration) -> bool {
        self.heal_before_entry();
        let token = self.arm_watchdog(timeout);
        let clicked = self.runtime.with_active_scope(|scope| {
            v8::tc_scope!(let tc, scope);
            let global = tc.get_current_context().global(tc);
            let Some(el) = wrap_nid(tc, global, nid) else {
                return false;
            };
            let frame_scope = frame_scope_of(tc, global, el);
            let opts = v8::Object::new(tc);
            let cv = s_val(tc, "center");
            set_prop(tc, opts, "block", cv.into());
            let _ = call_method(tc, el, "scrollIntoView", &[opts.into()]);
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
            }
            in_frame_scope(tc, global, frame_scope, |tc, _| {
                let _ = call_method(tc, el, "click", &[]);
            });
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
            }
            true
        });
        self.disarm_watchdog(token);
        clicked
    }

    /// Re-verify visibility, disabled/inert state, hit-test occlusion, scroll
    /// into view, focus text entry, and dispatch `el.click()` inside `el`'s
    /// frame scope natively via V8 APIs (replaces `CLICK_RECHECK_SCRIPT`).
    pub fn click_element_by_nid(
        &mut self,
        nid: u64,
        ref_label: &str,
        expected_tag: &str,
        timeout: Duration,
    ) -> Value {
        self.heal_before_entry();
        let token = self.arm_watchdog(timeout);
        let verdict = self.runtime.with_active_scope(|scope| {
            v8::tc_scope!(let tc, scope);
            let global = tc.get_current_context().global(tc);
            let Some(el) = wrap_nid(tc, global, nid) else {
                return json!({
                    "clicked": false,
                    "reason": "gone",
                    "detail": format!("stale ref {ref_label} is no longer in the DOM — re-run /snapshot")
                });
            };
            let Some(tag_raw) = get_str_opt(tc, el, "tagName").filter(|s| !s.is_empty()) else {
                return json!({
                    "clicked": false,
                    "reason": "gone",
                    "detail": format!("stale ref {ref_label} is no longer in the DOM — re-run /snapshot")
                });
            };
            if !get_bool(tc, el, "isConnected") {
                return json!({
                    "clicked": false,
                    "reason": "detached",
                    "detail": format!("stale ref {ref_label} was detached from the DOM — re-run /snapshot")
                });
            }
            let actual_tag = tag_raw.to_ascii_lowercase();
            if !expected_tag.is_empty() && actual_tag != expected_tag {
                return json!({
                    "clicked": false,
                    "reason": "stale_ref",
                    "detail": format!("stale ref {ref_label} expected <{expected_tag}> but resolved to <{actual_tag}> — re-run /snapshot")
                });
            }
            if composed_disabled_or_inert(tc, el, true) {
                return json!({"clicked": false, "reason": "disabled"});
            }
            let frame_scope = frame_scope_of(tc, global, el);
            let main_doc = get_obj(tc, global, "document");
            let owner_doc = frame_scope
                .map(|(d, _)| d)
                .or_else(|| get_obj(tc, el, "ownerDocument"))
                .or(main_doc);
            let (gcs, gcs_recv) = frame_scope
                .and_then(|(_, w)| get_fn(tc, w, "getComputedStyle").map(|f| (f, w)))
                .or_else(|| {
                    owner_doc
                        .and_then(|d| get_obj(tc, d, "defaultView"))
                        .and_then(|w| get_fn(tc, w, "getComputedStyle").map(|f| (f, w)))
                })
                .or_else(|| get_fn(tc, global, "getComputedStyle").map(|f| (f, global)))
                .map_or((None, global), |(f, r)| (Some(f), r));
            if let Some(f) = gcs {
                if let Some(cs) = f
                    .call(tc, gcs_recv.into(), &[el.into()])
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let disp = get_str_opt(tc, cs, "display").unwrap_or_default();
                    let vis = get_str_opt(tc, cs, "visibility").unwrap_or_default();
                    if disp == "none" || vis == "hidden" || vis == "collapse" {
                        return json!({"clicked": false, "reason": "not_visible"});
                    }
                }
                if tc.has_caught() {
                    diting_runtime::tc_reset_safe!(tc);
                }
            }
            if get_fn(tc, el, "checkVisibility").is_some() {
                let opts = v8::Object::new(tc);
                let tv = v8::Boolean::new(tc, true);
                set_prop(tc, opts, "checkVisibilityCSS", tv.into());
                let vis_ok = call_method(tc, el, "checkVisibility", &[opts.into()])
                    .is_none_or(|v| v.boolean_value(tc));
                if tc.has_caught() {
                    diting_runtime::tc_reset_safe!(tc);
                } else if !vis_ok {
                    return json!({"clicked": false, "reason": "not_visible"});
                }
            }
            {
                let opts = v8::Object::new(tc);
                let cv = s_val(tc, "center");
                set_prop(tc, opts, "block", cv.into());
                let _ = call_method(tc, el, "scrollIntoView", &[opts.into()]);
                if tc.has_caught() {
                    diting_runtime::tc_reset_safe!(tc);
                }
            }
            let (left, top, width, height) = call_method(tc, el, "getBoundingClientRect", &[])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .map(|r| {
                    let g = |tc: &mut v8::PinScope<'_, '_>, k: &str| {
                        get_prop(tc, r, k)
                            .and_then(|v| v.number_value(tc))
                            .unwrap_or(0.0)
                    };
                    (
                        g(tc, "left"),
                        g(tc, "top"),
                        g(tc, "width"),
                        g(tc, "height"),
                    )
                })
                .unwrap_or((0.0, 0.0, 0.0, 0.0));
            if width <= 0.0 && height <= 0.0 {
                return json!({"clicked": false, "reason": "not_visible"});
            }
            let cx = left + width / 2.0;
            let cy = top + height / 2.0;
            let cx_v = v8::Number::new(tc, cx);
            let cy_v = v8::Number::new(tc, cy);
            let mut hit = owner_doc.and_then(|od| {
                call_method(tc, od, "elementFromPoint", &[cx_v.into(), cy_v.into()])
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            });
            for _ in 0..16 {
                let Some(h) = hit else {
                    break;
                };
                if h.same_value(el.into()) {
                    break;
                }
                let Some(sr) = get_obj(tc, h, "shadowRoot") else {
                    break;
                };
                let Some(inner) =
                    call_method(tc, sr, "elementFromPoint", &[cx_v.into(), cy_v.into()])
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                else {
                    break;
                };
                if inner.same_value(h.into()) {
                    break;
                }
                hit = Some(inner);
            }
            let hit_ok = hit.is_some_and(|h| {
                composed_contains(tc, el, h) || composed_contains(tc, h, el)
            });
            if !hit_ok {
                let covered_by = match hit {
                    Some(h) => desc_element(tc, h),
                    None => "nothing (center point outside the viewport)".to_string(),
                };
                return json!({
                    "clicked": false,
                    "reason": "covered_by",
                    "covered_by": covered_by
                });
            }
            {
                let st = self.state.borrow();
                if let Some(dom) = st.dom.as_ref() {
                    dom.set_last_input_was_keyboard(false);
                }
            }
            in_frame_scope(tc, global, frame_scope, |tc, _| {
                focus_text_entry(tc, el);
                let _ = call_method(tc, el, "click", &[]);
            });
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
            }
            json!({"clicked": true})
        });
        let fired = self.disarm_watchdog(token);
        if fired {
            return json!({"clicked": false, "reason": "timeout"});
        }
        verdict
    }

    /// Fill an `<input>`, `<textarea>`, or `<select>` element by DOM nid natively
    /// via V8 APIs (replaces `input_by_index` JS blobs).
    pub fn input_element_by_nid(
        &mut self,
        nid: u64,
        ref_label: &str,
        expected_tag: &str,
        text: &str,
        full_events: bool,
        timeout: Duration,
    ) -> Value {
        self.heal_before_entry();
        let token = self.arm_watchdog(timeout);
        let verdict = self.runtime.with_active_scope(|scope| {
            v8::tc_scope!(let tc, scope);
            let global = tc.get_current_context().global(tc);
            let Some(el) = wrap_nid(tc, global, nid) else {
                return json!({
                    "filled": false,
                    "reason": "no-element",
                    "detail": format!("stale ref {ref_label} is no longer in the DOM — re-run /snapshot")
                });
            };
            let Some(tag_raw) = get_str_opt(tc, el, "tagName").filter(|s| !s.is_empty()) else {
                return json!({
                    "filled": false,
                    "reason": "no-element",
                    "detail": format!("stale ref {ref_label} is no longer in the DOM — re-run /snapshot")
                });
            };
            if !get_bool(tc, el, "isConnected") {
                return json!({
                    "filled": false,
                    "reason": "detached",
                    "detail": format!("stale ref {ref_label} was detached from the DOM — re-run /snapshot")
                });
            }
            let tag_low = tag_raw.to_ascii_lowercase();
            if !expected_tag.is_empty() && tag_low != expected_tag {
                return json!({
                    "filled": false,
                    "reason": "stale_ref",
                    "detail": format!("stale ref {ref_label} expected <{expected_tag}> — re-run /snapshot")
                });
            }
            if composed_disabled_or_inert(tc, el, false) {
                return json!({"filled": false, "reason": "disabled"});
            }
            let frame_scope = frame_scope_of(tc, global, el);
            let out = in_frame_scope(tc, global, frame_scope, |tc, frame_win| {
                if tag_raw == "SELECT" {
                    if get_bool(tc, el, "disabled") {
                        return json!({"filled": false, "reason": "disabled"});
                    }
                    let want_trim = text.trim();
                    let want_low = want_trim.to_ascii_lowercase();
                    let mut opts: Vec<(Local<'_, v8::Object>, String, String)> = Vec::new();
                    if let Some(opt_col) = get_obj(tc, el, "options") {
                        let len = get_prop(tc, opt_col, "length")
                            .and_then(|v| v.uint32_value(tc))
                            .unwrap_or(0);
                        for i in 0..len {
                            if let Some(o) = opt_col
                                .get_index(tc, i)
                                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                            {
                                if get_bool(tc, o, "disabled") {
                                    continue;
                                }
                                let ov = get_str_opt(tc, o, "value").unwrap_or_default();
                                let ot = get_str_opt(tc, o, "text").unwrap_or_default();
                                opts.push((o, ov, ot));
                            }
                        }
                    }
                    let hit = opts
                        .iter()
                        .find(|(_, ov, _)| ov == text)
                        .or_else(|| opts.iter().find(|(_, _, ot)| ot.trim() == want_trim))
                        .or_else(|| {
                            opts.iter().find(|(_, ov, ot)| {
                                ov.to_ascii_lowercase() == want_low
                                    || ot.trim().to_ascii_lowercase() == want_low
                            })
                        });
                    let Some((opt_el, opt_val, _)) = hit else {
                        return json!({"filled": false, "reason": "option-not-found"});
                    };
                    let _ = call_method(tc, el, "focus", &[]);
                    let tv = v8::Boolean::new(tc, true);
                    set_prop(tc, *opt_el, "selected", tv.into());
                    let ov_v = s_val(tc, opt_val);
                    set_prop(tc, el, "value", ov_v.into());
                    dispatch_bubbles_event(tc, frame_win, el, "input");
                    dispatch_bubbles_event(tc, frame_win, el, "change");
                    return json!({
                        "filled": true,
                        "tag": "select",
                        "id": get_str_opt(tc, el, "id").unwrap_or_default(),
                        "name": el_get_attr(tc, el, "name").unwrap_or_default(),
                        "value": get_str_opt(tc, el, "value").unwrap_or_default(),
                    });
                }

                if tag_raw != "INPUT" && tag_raw != "TEXTAREA" {
                    return json!({"filled": false, "reason": "wrong-tag"});
                }
                if get_bool(tc, el, "disabled") {
                    return json!({"filled": false, "reason": "disabled"});
                }
                let aria_ro = {
                    let qv = s_val(tc, r#"[aria-readonly="true"]"#);
                    call_method(tc, el, "closest", &[qv.into()])
                        .is_some_and(|v| v.boolean_value(tc))
                };
                if get_bool(tc, el, "readOnly") || aria_ro {
                    return json!({"filled": false, "reason": "readonly"});
                }
                let _ = call_method(tc, el, "focus", &[]);
                if full_events {
                    let ke_ctor = get_fn(tc, frame_win, "KeyboardEvent");
                    let mut cur = String::new();
                    for ch in text.chars() {
                        if ch == '\r' {
                            continue;
                        }
                        let enter = ch == '\n';
                        let key_str = if enter {
                            "Enter".to_string()
                        } else {
                            ch.to_string()
                        };
                        let kc = if enter { 13u32 } else { ch as u32 };
                        let dispatch_ke = |tc: &mut v8::PinScope<'_, '_>, kind: &str| -> bool {
                            let Some(ctor) = ke_ctor else {
                                return true;
                            };
                            let kv = s_val(tc, kind);
                            let init = v8::Object::new(tc);
                            let key_v = s_val(tc, &key_str);
                            let kc_v = v8::Integer::new_from_unsigned(tc, kc);
                            let tv = v8::Boolean::new(tc, true);
                            set_prop(tc, init, "key", key_v.into());
                            set_prop(tc, init, "keyCode", kc_v.into());
                            set_prop(tc, init, "which", kc_v.into());
                            set_prop(tc, init, "bubbles", tv.into());
                            set_prop(tc, init, "cancelable", tv.into());
                            if let Some(ev) = ctor.new_instance(tc, &[kv.into(), init.into()]) {
                                dispatch_native_event(tc, frame_win, el, ev)
                            } else {
                                true
                            }
                        };
                        let kd = dispatch_ke(tc, "keydown");
                        if !enter || tag_raw == "TEXTAREA" {
                            cur.push(ch);
                            set_input_value_with_tracker(tc, frame_win, el, &tag_raw, &cur);
                            dispatch_bubbles_event(tc, frame_win, el, "input");
                        }
                        let kp = dispatch_ke(tc, "keypress");
                        if enter && tag_raw != "TEXTAREA" && kd && kp {
                            enter_default(tc, el);
                        }
                        let _ = dispatch_ke(tc, "keyup");
                    }
                    dispatch_bubbles_event(tc, frame_win, el, "change");
                    let _ = call_method(tc, el, "blur", &[]);
                } else {
                    set_input_value_with_tracker(tc, frame_win, el, &tag_raw, text);
                    dispatch_bubbles_event(tc, frame_win, el, "input");
                    dispatch_bubbles_event(tc, frame_win, el, "change");
                }
                json!({
                    "filled": true,
                    "tag": tag_low,
                    "id": get_str_opt(tc, el, "id").unwrap_or_default(),
                    "name": el_get_attr(tc, el, "name").unwrap_or_default(),
                    "value": get_str_opt(tc, el, "value").unwrap_or_default(),
                })
            });
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
            }
            out
        });
        let fired = self.disarm_watchdog(token);
        if fired {
            return json!({"filled": false, "reason": "timeout"});
        }
        verdict
    }

    /// Assign real `File` objects to an `<input type="file">` (by CSS selector
    /// or armed `__ditingFileChooser`) natively via V8 APIs with zero JS.
    pub fn set_files_by_selector(
        &mut self,
        selector: &str,
        files: &[Value],
        timeout: Duration,
    ) -> Value {
        self.heal_before_entry();
        let token = self.arm_watchdog(timeout);
        let verdict = self.runtime.with_active_scope(|scope| {
            v8::tc_scope!(let tc, scope);
            let global = tc.get_current_context().global(tc);
            let Some(doc) = get_obj(tc, global, "document") else {
                return json!({"set": false, "error": "no document"});
            };
            let (el, mode, armed_ago_ms) = if !selector.is_empty() {
                let sv = s_val(tc, selector);
                let Some(el) = find_selector_deep(tc, doc, sv, 0) else {
                    return json!({"set": false, "error": "selector matched no element"});
                };
                (el, "selector", None)
            } else {
                let Some((el, at_ms)) = find_latest_file_chooser(tc, global, doc) else {
                    return json!({"set": false, "error": "no pending file chooser — a page-side INPUT[type=file].click() arms it (upload widgets do this inside their own click handler)"});
                };
                let now_ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis() as f64)
                    .unwrap_or(0.0);
                (el, "chooser", Some((now_ms - at_ms).max(0.0) as i64))
            };
            let tag = get_str_opt(tc, el, "tagName").unwrap_or_default();
            let ty = el_get_attr(tc, el, "type")
                .unwrap_or_default()
                .to_ascii_lowercase();
            if tag != "INPUT" || ty != "file" {
                return json!({"set": false, "error": "not a file input"});
            }
            let frame_scope = frame_scope_of(tc, global, el);
            let make_fl_top = get_fn(tc, global, "_makeFileList");
            let resp = in_frame_scope(tc, global, frame_scope, |tc, frame_win| {
                let Some(file_ctor) =
                    get_fn(tc, frame_win, "File").or_else(|| get_fn(tc, global, "File"))
                else {
                    return json!({"set": false, "error": "File constructor unavailable"});
                };
                let out_arr = v8::Array::new(tc, files.len() as i32);
                let mut meta_out: Vec<Value> = Vec::with_capacity(files.len());
                for (i, spec) in files.iter().enumerate() {
                    let b64 = spec
                        .get("content_base64")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let name = spec.get("name").and_then(Value::as_str).unwrap_or("blob");
                    let Ok(bytes) = BASE64.decode(b64) else {
                        let err_name = spec
                            .get("name")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string)
                            .unwrap_or_else(|| format!("file {i}"));
                        return json!({"set": false, "error": format!("invalid base64 for {err_name}")});
                    };
                    let mime = spec
                        .get("mime_type")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| diting_env::mime::from_filename(name));
                    let len = bytes.len();
                    let store = v8::ArrayBuffer::new_backing_store_from_vec(bytes).make_shared();
                    let ab = v8::ArrayBuffer::with_backing_store(tc, &store);
                    let Some(u8a) = v8::Uint8Array::new(tc, ab, 0, len) else {
                        return json!({"set": false, "error": "failed to build Uint8Array"});
                    };
                    let parts = v8::Array::new(tc, 1);
                    parts.set_index(tc, 0, u8a.into());
                    let name_v = s_val(tc, name);
                    let opts = v8::Object::new(tc);
                    let mv = s_val(tc, mime);
                    set_prop(tc, opts, "type", mv.into());
                    if let Some(lm) = spec.get("last_modified").and_then(Value::as_f64) {
                        let lmv = v8::Number::new(tc, lm);
                        set_prop(tc, opts, "lastModified", lmv.into());
                    }
                    let Some(file_obj) =
                        file_ctor.new_instance(tc, &[parts.into(), name_v.into(), opts.into()])
                    else {
                        return json!({"set": false, "error": "File constructor threw"});
                    };
                    out_arr.set_index(tc, i as u32, file_obj.into());
                    meta_out.push(json!({
                        "name": get_str_opt(tc, file_obj, "name").unwrap_or_else(|| name.to_string()),
                        "size": get_prop(tc, file_obj, "size").and_then(|v| v.uint32_value(tc)).unwrap_or(len as u32),
                        "type": get_str_opt(tc, file_obj, "type").unwrap_or_else(|| mime.to_string()),
                    }));
                }
                let file_list = get_fn(tc, frame_win, "_makeFileList")
                    .and_then(|f| f.call(tc, frame_win.into(), &[out_arr.into()]))
                    .or_else(|| {
                        make_fl_top.and_then(|f| {
                            let fl = f.call(tc, global.into(), &[out_arr.into()])?;
                            if let Some((_, fwin)) = frame_scope
                                && let Ok(fl_obj) = Local::<v8::Object>::try_from(fl)
                            {
                                diting_webidl::reproto_host_obj_to_iframe(tc, global, fwin, fl_obj);
                            }
                            Some(fl)
                        })
                    })
                    .unwrap_or_else(|| out_arr.into());
                set_prop(tc, el, "files", file_list);
                dispatch_bubbles_event(tc, frame_win, el, "input");
                dispatch_bubbles_event(tc, frame_win, el, "change");
                let mut resp = serde_json::Map::new();
                resp.insert("set".into(), Value::Bool(true));
                resp.insert("mode".into(), Value::String(mode.into()));
                resp.insert("count".into(), Value::from(meta_out.len() as u64));
                resp.insert(
                    "value".into(),
                    Value::String(get_str_opt(tc, el, "value").unwrap_or_default()),
                );
                resp.insert("files".into(), Value::Array(meta_out));
                if mode == "selector" {
                    resp.insert("selector".into(), Value::String(selector.to_string()));
                }
                if let Some(ago) = armed_ago_ms {
                    resp.insert("armed_ms_ago".into(), Value::from(ago));
                }
                Value::Object(resp)
            });
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
            }
            resp
        });
        let fired = self.disarm_watchdog(token);
        if fired {
            return json!({"set": false, "error": "file assignment timed out"});
        }
        verdict
    }

    /// Probe `document.querySelector(selector)` natively for `wait(selector)`
    /// loops, returning `Some({ tag, text })` on match or `None` when absent.
    pub fn probe_selector(&mut self, selector: &str, timeout: Duration) -> Option<Value> {
        self.heal_before_entry();
        let token = self.arm_watchdog(timeout);
        let found = self.runtime.with_active_scope(|scope| {
            v8::tc_scope!(let tc, scope);
            let global = tc.get_current_context().global(tc);
            let doc = get_obj(tc, global, "document")?;
            let sv = s_val(tc, selector);
            let el = call_method(tc, doc, "querySelector", &[sv.into()])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok());
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
                return None;
            }
            let el = el?;
            let tag = get_str_opt(tc, el, "tagName").unwrap_or_default();
            let text: String = get_str_opt(tc, el, "textContent")
                .unwrap_or_default()
                .trim()
                .chars()
                .take(200)
                .collect();
            Some(json!({ "tag": tag, "text": text }))
        });
        let fired = self.disarm_watchdog(token);
        if fired {
            return None;
        }
        found
    }
}
