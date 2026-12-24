//! Single-activation click dispatch engine & active dispatch event stack.
//!
//! Split from `event_subclasses.rs` so click pre-/post-activation behavior
//! (`<input>`, `<button>`, `<a>`, `<summary>`, `<label>`, `commandfor`) stays
//! modular and under the god-file cap.

use crate::webidl::core::v8_util::{as_arr, as_fn, as_obj, idx_obj, istr, webidl_cb};
use crate::webidl::finalize::finalize_window::make_native_fn;
use v8::{Local, PropertyAttribute};

fn orig_post_click_priv<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k = v8::String::new_from_one_byte(
        scope,
        b"diting:orig_post_click",
        v8::NewStringType::Internalized,
    )
    .unwrap();
    v8::Private::for_api(scope, Some(k))
}

fn ev_dispatch_stack_priv<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k = v8::String::new_from_one_byte(
        scope,
        b"diting:ev_dispatch_stack",
        v8::NewStringType::Internalized,
    )
    .unwrap();
    v8::Private::for_api(scope, Some(k))
}

pub(crate) fn push_active_dispatch_ev(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ev: Local<'_, v8::Object>,
) {
    let pk = ev_dispatch_stack_priv(scope);
    let arr = match global.get_private(scope, pk).and_then(as_arr) {
        Some(a) => a,
        None => {
            let a = v8::Array::new(scope, 0);
            let _ = global.set_private(scope, pk, a.into());
            a
        }
    };
    let len = arr.length();
    arr.set_index(scope, len, ev.into());
}

pub(crate) fn pop_active_dispatch_ev(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    let pk = ev_dispatch_stack_priv(scope);
    if let Some(arr) = global.get_private(scope, pk).and_then(as_arr) {
        if arr.length() > 0 {
            let _ = crate::webidl::fetch::blob_form::call_method(scope, arr.into(), "pop", &[]);
        }
    }
}

pub(crate) fn peek_active_dispatch_ev<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let pk = ev_dispatch_stack_priv(scope);
    let arr = global.get_private(scope, pk).and_then(as_arr)?;
    let len = arr.length();
    if len == 0 {
        return None;
    }
    idx_obj(scope, arr, len - 1)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ActKind {
    Checkbox,
    Radio,
    Submit,
    Reset,
    Command,
    Link,
    Summary,
    Label,
}

impl ActKind {
    fn as_str(self) -> &'static str {
        match self {
            ActKind::Checkbox => "checkbox",
            ActKind::Radio => "radio",
            ActKind::Submit => "submit",
            ActKind::Reset => "reset",
            ActKind::Command => "command",
            ActKind::Link => "link",
            ActKind::Summary => "summary",
            ActKind::Label => "label",
        }
    }
    fn from_str(s: &str) -> Option<Self> {
        match s {
            "checkbox" => Some(ActKind::Checkbox),
            "radio" => Some(ActKind::Radio),
            "submit" => Some(ActKind::Submit),
            "reset" => Some(ActKind::Reset),
            "command" => Some(ActKind::Command),
            "link" => Some(ActKind::Link),
            "summary" => Some(ActKind::Summary),
            "label" => Some(ActKind::Label),
            _ => None,
        }
    }
}

fn el_tag_upper(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> String {
    crate::webidl::fetch::blob_form::get_prop(scope, el, "tagName")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope).to_ascii_uppercase())
        .unwrap_or_default()
}

fn el_attr_str(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    name: &str,
) -> Option<String> {
    let k = crate::webidl::fetch::blob_form::v8_str(scope, name);
    crate::webidl::fetch::blob_form::call_method(scope, el, "getAttribute", &[k.into()])
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
}

fn el_has_attr(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>, name: &str) -> bool {
    let k = crate::webidl::fetch::blob_form::v8_str(scope, name);
    crate::webidl::fetch::blob_form::call_method(scope, el, "hasAttribute", &[k.into()])
        .is_some_and(|v| v.boolean_value(scope))
}

fn el_is_disabled(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> bool {
    if el_has_attr(scope, el, "disabled") {
        return true;
    }
    crate::webidl::fetch::blob_form::get_prop(scope, el, "disabled")
        .is_some_and(|v| v.boolean_value(scope))
}

fn is_first_summary_of_details(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
) -> bool {
    let Some(par) =
        crate::webidl::fetch::blob_form::get_prop(scope, el, "parentElement").and_then(as_obj)
    else {
        return false;
    };
    if el_tag_upper(scope, par) != "DETAILS" {
        return false;
    }
    if let Some(kids) =
        crate::webidl::fetch::blob_form::get_prop(scope, par, "children").and_then(as_obj)
    {
        let len = crate::webidl::fetch::blob_form::get_prop(scope, kids, "length")
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0);
        for i in 0..len {
            if let Some(k) = idx_obj(scope, kids, i) {
                if el_tag_upper(scope, k) == "SUMMARY" {
                    return k.strict_equals(el.into());
                }
            }
        }
    }
    false
}

fn details_has_direct_summary(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> bool {
    if let Some(kids) =
        crate::webidl::fetch::blob_form::get_prop(scope, el, "children").and_then(as_obj)
    {
        let len = crate::webidl::fetch::blob_form::get_prop(scope, kids, "length")
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0);
        for i in 0..len {
            if let Some(k) = idx_obj(scope, kids, i) {
                if el_tag_upper(scope, k) == "SUMMARY" {
                    return true;
                }
            }
        }
    }
    false
}

fn is_html_el(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> bool {
    crate::webidl::fetch::blob_form::get_prop(scope, el, "namespaceURI")
        .filter(|v| v.is_string())
        .is_none_or(|v| v.to_rust_string_lossy(scope) == "http://www.w3.org/1999/xhtml")
}

fn classify_activation_el(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
) -> Option<ActKind> {
    if crate::webidl::fetch::blob_form::get_prop(scope, el, "nodeType")
        .and_then(|v| v.int32_value(scope))
        != Some(1)
    {
        return None;
    }
    let tag = el_tag_upper(scope, el);
    if !is_html_el(scope, el) {
        if tag == "A" && el_has_attr(scope, el, "href") {
            return Some(ActKind::Link);
        }
        return None;
    }
    match tag.as_str() {
        "INPUT" => {
            let ty = el_attr_str(scope, el, "type")
                .unwrap_or_default()
                .to_ascii_lowercase();
            match ty.as_str() {
                "checkbox" => Some(ActKind::Checkbox),
                "radio" => Some(ActKind::Radio),
                "submit" | "image" => Some(ActKind::Submit),
                "reset" => Some(ActKind::Reset),
                _ => None,
            }
        }
        "BUTTON" => {
            let ty = el_attr_str(scope, el, "type")
                .unwrap_or_default()
                .to_ascii_lowercase();
            match ty.as_str() {
                "reset" => Some(ActKind::Reset),
                "submit" => Some(ActKind::Submit),
                "button" => {
                    if el_has_attr(scope, el, "commandfor") || el_has_attr(scope, el, "command") {
                        Some(ActKind::Command)
                    } else {
                        None
                    }
                }
                _ => {
                    if el_has_attr(scope, el, "commandfor") || el_has_attr(scope, el, "command") {
                        Some(ActKind::Command)
                    } else {
                        Some(ActKind::Submit)
                    }
                }
            }
        }
        "A" | "AREA" if el_has_attr(scope, el, "href") => Some(ActKind::Link),
        "SUMMARY" if is_first_summary_of_details(scope, el) => Some(ActKind::Summary),
        "LABEL" => Some(ActKind::Label),
        _ => None,
    }
}

fn find_single_activation_target<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    target: Local<'s, v8::Object>,
    bubbles: bool,
    composed: bool,
) -> Option<(Local<'s, v8::Object>, ActKind)> {
    let mut cur: Option<Local<v8::Object>> = Some(target);
    let max_steps = if bubbles { 256 } else { 1 };
    for step in 0..max_steps {
        let Some(n) = cur else {
            break;
        };
        if let Some(kind) = classify_activation_el(scope, n) {
            return Some((n, kind));
        }
        if step == 0
            && is_html_el(scope, n)
            && el_tag_upper(scope, n) == "DETAILS"
            && !details_has_direct_summary(scope, n)
        {
            return Some((n, ActKind::Summary));
        }
        if !bubbles {
            break;
        }
        let next = crate::webidl::fetch::blob_form::get_prop(scope, n, "parentNode")
            .filter(|v| v.is_object() && !v.is_null())
            .or_else(|| {
                if composed {
                    crate::webidl::fetch::blob_form::get_prop(scope, n, "host")
                        .filter(|v| v.is_object() && !v.is_null())
                } else {
                    None
                }
            })
            .and_then(as_obj);
        cur = next.filter(|p| !p.strict_equals(n.into()));
    }
    None
}

fn pre_click_flip_allowing_disabled<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    kind: ActKind,
) -> Option<Local<'s, v8::Value>> {
    if let Some(res) =
        crate::webidl::fetch::blob_form::call_global(scope, global, "_preClickFlip", &[el.into()])
    {
        if !res.is_null_or_undefined() {
            return Some(res);
        }
    }
    if !matches!(kind, ActKind::Checkbox | ActKind::Radio) || !el_is_disabled(scope, el) {
        return None;
    }
    let old_checked = crate::webidl::fetch::blob_form::get_prop(scope, el, "checked")
        .is_some_and(|v| v.boolean_value(scope));
    let old_ind = crate::webidl::fetch::blob_form::get_prop(scope, el, "indeterminate")
        .is_some_and(|v| v.boolean_value(scope));
    let nid = crate::dom_wrapper::dom_node_nid(scope, el)?;
    let next_checked = if kind == ActKind::Radio {
        true
    } else {
        !old_checked
    };
    crate::dom_direct::mutate_dom_and_invalidate(scope, |d| d.set_live_checked(nid, next_checked));
    let st = v8::Object::new(scope);
    let ty_s = crate::webidl::fetch::blob_form::v8_str(scope, kind.as_str());
    let oc_v = v8::Boolean::new(scope, old_checked);
    let oi_v = v8::Boolean::new(scope, old_ind);
    let tr = v8::Boolean::new(scope, true);
    let nl = v8::null(scope);
    crate::webidl::fetch::blob_form::set_prop(scope, st, "el", el.into());
    crate::webidl::fetch::blob_form::set_prop(scope, st, "type", ty_s.into());
    crate::webidl::fetch::blob_form::set_prop(scope, st, "oldChecked", oc_v.into());
    crate::webidl::fetch::blob_form::set_prop(scope, st, "oldIndeterminate", oi_v.into());
    crate::webidl::fetch::blob_form::set_prop(scope, st, "radioStates", nl.into());
    crate::webidl::fetch::blob_form::set_prop(scope, st, "disabledPre", tr.into());
    Some(st.into())
}

pub(crate) fn act_pre_click<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    target: Local<'s, v8::Object>,
) -> Option<Local<'s, v8::Value>> {
    let ev = peek_active_dispatch_ev(scope, global)?;
    if !crate::webidl::core::value_families::is_instance_of_global(
        scope,
        global,
        ev.into(),
        "MouseEvent",
    ) {
        return None;
    }
    let bubbles = crate::webidl::fetch::blob_form::get_prop(scope, ev, "bubbles")
        .is_some_and(|v| v.boolean_value(scope));
    let composed = crate::webidl::fetch::blob_form::get_prop(scope, ev, "composed")
        .is_some_and(|v| v.boolean_value(scope));
    let (act_el, kind) = find_single_activation_target(scope, target, bubbles, composed)?;
    let flip = if matches!(kind, ActKind::Checkbox | ActKind::Radio) {
        pre_click_flip_allowing_disabled(scope, global, act_el, kind)
    } else {
        None
    };
    let tok = v8::Object::new(scope);
    let ks = crate::webidl::fetch::blob_form::v8_str(scope, kind.as_str());
    crate::webidl::fetch::blob_form::set_prop(scope, tok, "actEl", act_el.into());
    crate::webidl::fetch::blob_form::set_prop(scope, tok, "kind", ks.into());
    crate::webidl::fetch::blob_form::set_prop(scope, tok, "target", target.into());
    if let Some(f) = flip {
        crate::webidl::fetch::blob_form::set_prop(scope, tok, "flip", f);
    }
    Some(tok.into())
}

fn run_single_activation_behavior(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    act_el: Local<'_, v8::Object>,
    kind: ActKind,
    orig_target: Local<'_, v8::Object>,
    ev_opt: Option<Local<'_, v8::Object>>,
) {
    match kind {
        ActKind::Checkbox | ActKind::Radio => {}
        ActKind::Submit => {
            if el_is_disabled(scope, act_el)
                || !crate::webidl::fetch::blob_form::get_prop(scope, act_el, "isConnected")
                    .is_some_and(|v| v.boolean_value(scope))
            {
                return;
            }
            if !matches!(classify_activation_el(scope, act_el), Some(ActKind::Submit)) {
                return;
            }
            if let Some(form) =
                crate::webidl::fetch::blob_form::get_prop(scope, act_el, "form").and_then(as_obj)
            {
                if crate::webidl::fetch::blob_form::get_prop(scope, form, "isConnected")
                    .is_some_and(|v| v.boolean_value(scope))
                {
                    let is_img_input = el_tag_upper(scope, act_el) == "INPUT"
                        && el_attr_str(scope, act_el, "type")
                            .is_some_and(|t| t.eq_ignore_ascii_case("image"));
                    if is_img_input {
                        if let Some(ev) = ev_opt {
                            let from_el_click = {
                                let fk = v8::String::new_from_one_byte(
                                    scope,
                                    b"diting:from_el_click",
                                    v8::NewStringType::Internalized,
                                )
                                .unwrap();
                                let pk = v8::Private::for_api(scope, Some(fk));
                                ev.get_private(scope, pk)
                                    .is_some_and(|v| v.boolean_value(scope))
                            };
                            let is_mouse_ev =
                                crate::webidl::core::value_families::is_instance_of_global(
                                    scope,
                                    global,
                                    ev.into(),
                                    "MouseEvent",
                                );
                            if is_mouse_ev && !from_el_click {
                                let cx =
                                    crate::webidl::fetch::blob_form::get_prop(scope, ev, "clientX")
                                        .and_then(|v| v.number_value(scope))
                                        .filter(|n| n.is_finite())
                                        .unwrap_or(0.0);
                                let cy =
                                    crate::webidl::fetch::blob_form::get_prop(scope, ev, "clientY")
                                        .and_then(|v| v.number_value(scope))
                                        .filter(|n| n.is_finite())
                                        .unwrap_or(0.0);
                                let (left, top) = {
                                    v8::tc_scope!(let tc, scope);
                                    let rect = crate::webidl::fetch::blob_form::call_method(
                                        tc,
                                        act_el,
                                        "getBoundingClientRect",
                                        &[],
                                    )
                                    .and_then(as_obj);
                                    if tc.has_caught() {
                                        tc.reset();
                                    }
                                    rect.map(|r| {
                                        let l = crate::webidl::fetch::blob_form::get_prop(
                                            tc, r, "left",
                                        )
                                        .and_then(|v| v.number_value(tc))
                                        .filter(|n| n.is_finite())
                                        .unwrap_or(0.0);
                                        let t =
                                            crate::webidl::fetch::blob_form::get_prop(tc, r, "top")
                                                .and_then(|v| v.number_value(tc))
                                                .filter(|n| n.is_finite())
                                                .unwrap_or(0.0);
                                        (l, t)
                                    })
                                    .unwrap_or((0.0, 0.0))
                                };
                                let xy_s = format!(
                                    "{},{}",
                                    (cx - left).floor() as i64,
                                    (cy - top).floor() as i64
                                );
                                let xyv = crate::webidl::fetch::blob_form::v8_str(scope, &xy_s);
                                crate::webidl::fetch::blob_form::set_prop(
                                    scope,
                                    act_el,
                                    "_ditingLastClickXY",
                                    xyv.into(),
                                );
                            }
                        }
                    }
                    v8::tc_scope!(let tc, scope);
                    let _ = crate::webidl::fetch::blob_form::call_method(
                        tc,
                        form,
                        "requestSubmit",
                        &[act_el.into()],
                    );
                    if tc.has_caught() {
                        tc.reset();
                    }
                    if is_img_input {
                        let undef = v8::undefined(tc);
                        crate::webidl::fetch::blob_form::set_prop(
                            tc,
                            act_el,
                            "_ditingLastClickXY",
                            undef.into(),
                        );
                    }
                }
            }
        }
        ActKind::Reset => {
            if el_is_disabled(scope, act_el) {
                return;
            }
            if let Some(form) =
                crate::webidl::fetch::blob_form::get_prop(scope, act_el, "form").and_then(as_obj)
            {
                let _ = crate::webidl::fetch::blob_form::call_method(scope, form, "reset", &[]);
            }
        }
        ActKind::Command => {
            if el_is_disabled(scope, act_el) {
                return;
            }
            let target =
                crate::webidl::fetch::blob_form::get_prop(scope, act_el, "commandForElement")
                    .and_then(as_obj)
                    .or_else(|| {
                        let id = el_attr_str(scope, act_el, "commandfor")?;
                        if id.is_empty() {
                            return None;
                        }
                        let root = crate::webidl::fetch::blob_form::call_method(
                            scope,
                            act_el,
                            "getRootNode",
                            &[],
                        )
                        .and_then(as_obj)
                        .or_else(|| {
                            crate::webidl::fetch::blob_form::get_prop(
                                scope,
                                act_el,
                                "ownerDocument",
                            )
                            .and_then(as_obj)
                        })?;
                        let id_v = crate::webidl::fetch::blob_form::v8_str(scope, &id);
                        crate::webidl::fetch::blob_form::call_method(
                            scope,
                            root,
                            "getElementById",
                            &[id_v.into()],
                        )
                        .and_then(as_obj)
                    });
            let Some(target) = target else {
                return;
            };
            let cmd = crate::webidl::fetch::blob_form::get_prop(scope, act_el, "command")
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .filter(|s| !s.is_empty())
                .or_else(|| el_attr_str(scope, act_el, "command").map(|s| s.to_ascii_lowercase()))
                .unwrap_or_default();
            if cmd.is_empty() {
                return;
            }
            let mut allow_default = true;
            if let Some(ce_ctor) =
                crate::webidl::fetch::blob_form::get_prop(scope, global, "CommandEvent")
                    .or_else(|| crate::webidl::fetch::blob_form::get_prop(scope, global, "Event"))
                    .and_then(as_fn)
            {
                let init = v8::Object::new(scope);
                let tr = v8::Boolean::new(scope, true);
                let cv = crate::webidl::fetch::blob_form::v8_str(scope, &cmd);
                crate::webidl::fetch::blob_form::set_prop(scope, init, "cancelable", tr.into());
                crate::webidl::fetch::blob_form::set_prop(scope, init, "source", act_el.into());
                crate::webidl::fetch::blob_form::set_prop(scope, init, "command", cv.into());
                let ty = crate::webidl::fetch::blob_form::v8_str(scope, "command");
                v8::tc_scope!(let tc, scope);
                if let Some(cev) = ce_ctor.new_instance(tc, &[ty.into(), init.into()]) {
                    if let Some(st) = crate::native::event::state_of(tc, cev) {
                        let t2 = v8::Boolean::new(tc, true);
                        st.set_index(tc, crate::native::event::S_TRUSTED, t2.into());
                    }
                    if let Some(r) = crate::webidl::fetch::blob_form::call_method(
                        tc,
                        target,
                        "dispatchEvent",
                        &[cev.into()],
                    ) {
                        allow_default = r.boolean_value(tc);
                    }
                }
                if tc.has_caught() {
                    tc.reset();
                }
            }
            if !allow_default {
                return;
            }
            let target_tag = el_tag_upper(scope, target);
            if target_tag == "DIALOG"
                && matches!(cmd.as_str(), "show-modal" | "close" | "request-close")
            {
                crate::webidl::html::html_dialog::dialog_invoke_command(
                    scope, global, target, &cmd, act_el,
                );
            } else if matches!(
                cmd.as_str(),
                "toggle-popover" | "show-popover" | "hide-popover"
            ) {
                let opts = v8::Object::new(scope);
                crate::webidl::fetch::blob_form::set_prop(scope, opts, "source", act_el.into());
                let mth = match cmd.as_str() {
                    "toggle-popover" => "togglePopover",
                    "show-popover" => "showPopover",
                    _ => "hidePopover",
                };
                v8::tc_scope!(let tc, scope);
                let _ =
                    crate::webidl::fetch::blob_form::call_method(tc, target, mth, &[opts.into()]);
                if tc.has_caught() {
                    tc.reset();
                }
            }
        }
        ActKind::Link => {
            let Some(href) = el_attr_str(scope, act_el, "href") else {
                return;
            };
            let trimmed = href.trim();
            if trimmed.is_empty() {
                return;
            }
            // Delegate `<a href>` and `<area href>` (including `javascript:` URLs)
            // to the wrapped `_postClickActivation` so CSP `'unsafe-hashes'`,
            // TrustedTypes, `target`, and `rel="opener"` semantics stay intact.
            let pk = orig_post_click_priv(scope);
            if let Some(orig_fn) = global.get_private(scope, pk).and_then(as_fn) {
                let _ = orig_fn.call(scope, global.into(), &[act_el.into()]);
            }
        }
        ActKind::Summary => {
            if el_tag_upper(scope, act_el) == "DETAILS" {
                let cur_open = crate::webidl::fetch::blob_form::get_prop(scope, act_el, "open")
                    .is_some_and(|v| v.boolean_value(scope));
                let next_open = v8::Boolean::new(scope, !cur_open);
                crate::webidl::fetch::blob_form::set_prop(scope, act_el, "open", next_open.into());
            } else {
                let _ = crate::webidl::fetch::blob_form::call_global(
                    scope,
                    global,
                    "__summaryActivation",
                    &[act_el.into()],
                );
            }
        }
        ActKind::Label => {
            const INTERACTIVE_SEL: &str = "a[href],area[href],audio[controls],button,details,embed,iframe,img[usemap],input:not([type=hidden]),label,select,textarea,video[controls]";
            let sel_v = crate::webidl::fetch::blob_form::v8_str(scope, INTERACTIVE_SEL);
            let mut cur: Option<Local<v8::Object>> = Some(orig_target);
            let mut blocked = false;
            for _ in 0..256 {
                let Some(n) = cur else {
                    break;
                };
                if n.strict_equals(act_el.into()) {
                    break;
                }
                if crate::webidl::fetch::blob_form::get_prop(scope, n, "nodeType")
                    .and_then(|v| v.int32_value(scope))
                    == Some(1)
                    && is_html_el(scope, n)
                    && crate::webidl::fetch::blob_form::call_method(
                        scope,
                        n,
                        "matches",
                        &[sel_v.into()],
                    )
                    .is_some_and(|v| v.boolean_value(scope))
                {
                    blocked = true;
                    break;
                }
                cur = crate::webidl::fetch::blob_form::get_prop(scope, n, "parentNode")
                    .and_then(as_obj);
            }
            if !blocked {
                if let Some(ctrl) =
                    crate::webidl::fetch::blob_form::get_prop(scope, act_el, "control")
                        .and_then(as_obj)
                {
                    if !ctrl.strict_equals(orig_target.into()) && !el_is_disabled(scope, ctrl) {
                        if let Some(orig_ev) = ev_opt {
                            let is_trusted = crate::webidl::fetch::blob_form::get_prop(
                                scope,
                                orig_ev,
                                "isTrusted",
                            )
                            .is_some_and(|v| v.boolean_value(scope));
                            let is_ptr = crate::webidl::core::value_families::is_instance_of_global(
                                scope,
                                global,
                                orig_ev.into(),
                                "PointerEvent",
                            );
                            let ctor_name = if is_ptr { "PointerEvent" } else { "MouseEvent" };
                            if let Some(ctor) =
                                crate::webidl::fetch::blob_form::get_prop(scope, global, ctor_name)
                                    .and_then(as_fn)
                            {
                                let init = v8::Object::new(scope);
                                let tr = v8::Boolean::new(scope, true);
                                crate::webidl::fetch::blob_form::set_prop(
                                    scope,
                                    init,
                                    "bubbles",
                                    tr.into(),
                                );
                                crate::webidl::fetch::blob_form::set_prop(
                                    scope,
                                    init,
                                    "cancelable",
                                    tr.into(),
                                );
                                crate::webidl::fetch::blob_form::set_prop(
                                    scope,
                                    init,
                                    "composed",
                                    tr.into(),
                                );
                                for k in [
                                    "view",
                                    "detail",
                                    "screenX",
                                    "screenY",
                                    "clientX",
                                    "clientY",
                                    "ctrlKey",
                                    "shiftKey",
                                    "altKey",
                                    "metaKey",
                                    "button",
                                    "buttons",
                                    "pointerId",
                                    "pointerType",
                                    "isPrimary",
                                    "width",
                                    "height",
                                    "pressure",
                                ] {
                                    if let Some(v) =
                                        crate::webidl::fetch::blob_form::get_prop(scope, orig_ev, k)
                                    {
                                        if !v.is_undefined() {
                                            crate::webidl::fetch::blob_form::set_prop(
                                                scope, init, k, v,
                                            );
                                        }
                                    }
                                }
                                let ck = crate::webidl::fetch::blob_form::v8_str(scope, "click");
                                if let Some(fwd) =
                                    ctor.new_instance(scope, &[ck.into(), init.into()])
                                {
                                    if is_trusted {
                                        if let Some(st) = crate::native::event::state_of(scope, fwd)
                                        {
                                            st.set_index(
                                                scope,
                                                crate::native::event::S_TRUSTED,
                                                tr.into(),
                                            );
                                        }
                                    }
                                    let _ = crate::webidl::fetch::blob_form::call_method(
                                        scope,
                                        ctrl,
                                        "dispatchEvent",
                                        &[fwd.into()],
                                    );
                                    return;
                                }
                            }
                        }
                        let _ =
                            crate::webidl::fetch::blob_form::call_method(scope, ctrl, "click", &[]);
                    }
                }
            }
        }
    }
}

fn maybe_consume_picker_activation(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) {
    if el_tag_upper(scope, el) != "INPUT" || el_is_disabled(scope, el) {
        return;
    }
    let ty = el_attr_str(scope, el, "type")
        .unwrap_or_default()
        .to_ascii_lowercase();
    if !matches!(
        ty.as_str(),
        "color" | "date" | "datetime-local" | "file" | "month" | "time" | "week"
    ) {
        return;
    }
    let fl = v8::Boolean::new(scope, false);
    if let Some(ua) = crate::webidl::fetch::blob_form::get_prop(scope, el, "ownerDocument")
        .and_then(as_obj)
        .and_then(|d| crate::webidl::fetch::blob_form::get_prop(scope, d, "defaultView"))
        .and_then(as_obj)
        .and_then(|w| crate::webidl::fetch::blob_form::get_prop(scope, w, "navigator"))
        .and_then(as_obj)
        .and_then(|n| crate::webidl::fetch::blob_form::get_prop(scope, n, "userActivation"))
        .and_then(as_obj)
    {
        crate::webidl::fetch::blob_form::set_prop(scope, ua, "_isActive", fl.into());
    }
    if let Some(ua) = crate::webidl::fetch::blob_form::get_prop(scope, global, "navigator")
        .and_then(as_obj)
        .and_then(|n| crate::webidl::fetch::blob_form::get_prop(scope, n, "userActivation"))
        .and_then(as_obj)
    {
        crate::webidl::fetch::blob_form::set_prop(scope, ua, "_isActive", fl.into());
    }
    if let Some(ua) =
        crate::webidl::core::v8_util::priv_get_obj(scope, global, b"diting#g:userActivation")
    {
        crate::webidl::fetch::blob_form::set_prop(scope, ua, "_isActive", fl.into());
    }
}

pub(crate) fn act_post_click(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ev: Local<'_, v8::Object>,
    tok_v: Local<'_, v8::Value>,
) -> Option<bool> {
    let dp = crate::webidl::fetch::blob_form::get_prop(scope, ev, "defaultPrevented")
        .is_some_and(|v| v.boolean_value(scope));
    let Some(tok) = as_obj(tok_v) else {
        if !dp {
            if let Some(ev_target) =
                crate::webidl::fetch::blob_form::get_prop(scope, ev, "target").and_then(as_obj)
            {
                let ev_tag = el_tag_upper(scope, ev_target);
                if matches!(ev_tag.as_str(), "INPUT" | "BUTTON") {
                    maybe_consume_picker_activation(scope, global, ev_target);
                    if let Some(new_kind @ (ActKind::Submit | ActKind::Reset)) =
                        classify_activation_el(scope, ev_target)
                    {
                        run_single_activation_behavior(
                            scope,
                            global,
                            ev_target,
                            new_kind,
                            ev_target,
                            Some(ev),
                        );
                    }
                }
            }
        }
        return None;
    };
    let act_el = crate::webidl::fetch::blob_form::get_prop(scope, tok, "actEl").and_then(as_obj)?;
    let kind_s = crate::webidl::fetch::blob_form::get_prop(scope, tok, "kind")
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let kind = ActKind::from_str(&kind_s)?;
    let orig_target = crate::webidl::fetch::blob_form::get_prop(scope, tok, "target")
        .and_then(as_obj)
        .unwrap_or(act_el);
    if let Some(flip) = crate::webidl::fetch::blob_form::get_prop(scope, tok, "flip")
        .filter(|v| v.boolean_value(scope))
    {
        if dp {
            if let Some(fo) = as_obj(flip) {
                if crate::webidl::fetch::blob_form::get_prop(scope, fo, "disabledPre")
                    .is_some_and(|v| v.boolean_value(scope))
                {
                    if let Some(nid) = crate::dom_wrapper::dom_node_nid(scope, act_el) {
                        let oc = crate::webidl::fetch::blob_form::get_prop(scope, fo, "oldChecked")
                            .is_some_and(|v| v.boolean_value(scope));
                        crate::dom_direct::mutate_dom_and_invalidate(scope, |d| {
                            d.set_live_checked(nid, oc)
                        });
                    }
                    return None;
                }
            }
            let _ = crate::webidl::fetch::blob_form::call_global(
                scope,
                global,
                "_cancelPreClickFlip",
                &[flip],
            );
            return None;
        }
        // Only commit checkbox/radio if element is still checkbox/radio; if an
        // `<input>` morphed to `submit`/`reset` inside `onclick`, execute its
        // new activation behavior per HTML §4.10.5.
        match classify_activation_el(scope, act_el) {
            Some(ActKind::Checkbox | ActKind::Radio) => {
                let _ = crate::webidl::fetch::blob_form::call_global(
                    scope,
                    global,
                    "_commitPreClickFlip",
                    &[flip],
                );
                if let Some(fo) = as_obj(flip) {
                    let el_checked =
                        crate::webidl::fetch::blob_form::get_prop(scope, act_el, "checked")
                            .is_some_and(|v| v.boolean_value(scope));
                    let old_checked =
                        crate::webidl::fetch::blob_form::get_prop(scope, fo, "oldChecked")
                            .is_some_and(|v| v.boolean_value(scope));
                    if el_checked != old_checked {
                        let dp2 = crate::webidl::fetch::blob_form::get_prop(
                            scope,
                            ev,
                            "defaultPrevented",
                        )
                        .is_some_and(|v| v.boolean_value(scope));
                        return Some(!dp2);
                    }
                }
            }
            Some(new_kind @ (ActKind::Submit | ActKind::Reset)) => {
                run_single_activation_behavior(
                    scope,
                    global,
                    act_el,
                    new_kind,
                    orig_target,
                    Some(ev),
                );
            }
            _ => {
                maybe_consume_picker_activation(scope, global, act_el);
            }
        }
        return None;
    }
    if dp {
        return None;
    }
    let eff_kind = if el_tag_upper(scope, act_el) == "INPUT" {
        maybe_consume_picker_activation(scope, global, act_el);
        classify_activation_el(scope, act_el).unwrap_or(kind)
    } else {
        kind
    };
    run_single_activation_behavior(scope, global, act_el, eff_kind, orig_target, Some(ev));
    None
}

webidl_cb!(pub(crate) fn cb_post_click_activation_v2(scope, global, args) -> Option<()> {
    let target = as_obj(args.get(0))?;
    let ev_opt = as_obj(args.get(1));
    if let Some((act_el, kind)) = find_single_activation_target(scope, target, true, true) {
        if !matches!(kind, ActKind::Checkbox | ActKind::Radio) {
            run_single_activation_behavior(scope, global, act_el, kind, target, ev_opt);
        }
    }
});

pub(crate) fn install_click_activation_override(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    if let Some(orig) =
        crate::webidl::fetch::blob_form::get_prop(scope, global, "_postClickActivation")
            .filter(|v| v.is_function())
    {
        let priv_k = orig_post_click_priv(scope);
        let _ = global.set_private(scope, priv_k, orig);
        if let Some(f) = make_native_fn(
            scope,
            cb_post_click_activation_v2,
            "_postClickActivation",
            1,
            None,
        ) {
            let pk = istr(scope, b"_postClickActivation");
            let _ = global.define_own_property(
                scope,
                pk.into(),
                f.into(),
                PropertyAttribute::DONT_ENUM,
            );
        }
    }
}
