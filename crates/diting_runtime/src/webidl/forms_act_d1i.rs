//! Phase D1i: Form control semantics and pre/post click activation machinery.
//!
//! Replaces:
//! - `form_controls.js`
//! - `form_activation.js`

use v8::{self, FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::dom_shims_d1c::install_hidden_val;
use super::dom_wrap_sel_d1h::mk_fn;
use super::finalize_window::RawCb;
use super::tail_dom_canvas::alloc_patch_slot;

pub(crate) fn forms_act_d1i_external_refs() -> [RawCb; 9] {
    [
        cb_is_submit_button,
        cb_labeled_control,
        cb_dispatch_trusted_click,
        cb_is_form_control_disabled,
        cb_fire_blur_family,
        cb_pre_click_flip,
        cb_cancel_pre_click_flip,
        cb_commit_pre_click_flip,
        cb_post_click_activation,
    ]
}

pub(crate) fn forms_act_reset_external_refs() -> [RawCb; 1] {
    [cb_form_reset_v2]
}

const LABELABLE_SELECTOR: &str =
    "button,input:not([type=hidden]),meter,output,progress,select,textarea";

use super::v8_util::read_slot_obj;

pub(crate) fn elem_attr(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    name: &str,
) -> Option<String> {
    let k = v8_str(scope, name);
    call_method(scope, el, "getAttribute", &[k.into()])
        .filter(|v| !v.is_null_or_undefined())
        .map(|v| v.to_rust_string_lossy(scope))
}

pub(crate) fn elem_has_attr(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    name: &str,
) -> bool {
    let k = v8_str(scope, name);
    call_method(scope, el, "hasAttribute", &[k.into()]).is_some_and(|v| v.boolean_value(scope))
}

fn elem_tag(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> String {
    get_prop(scope, el, "tagName")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default()
}

// ============================================================================
// 1. form_controls.js
// ============================================================================

fn is_submit_button_impl(scope: &mut v8::PinScope<'_, '_>, v: Local<'_, v8::Value>) -> bool {
    let Ok(el) = Local::<v8::Object>::try_from(v) else {
        return false;
    };
    let Some(ln_v) = get_prop(scope, el, "localName").filter(|v| v.is_string()) else {
        return false;
    };
    let ln = ln_v.to_rust_string_lossy(scope);
    let ty = elem_attr(scope, el, "type")
        .unwrap_or_default()
        .to_ascii_lowercase();
    if ln == "button" {
        if ty == "submit" {
            return true;
        }
        if ty == "reset" || ty == "button" {
            return false;
        }
        if elem_has_attr(scope, el, "command") || elem_has_attr(scope, el, "commandfor") {
            return false;
        }
        let parent_is_select = get_prop(scope, el, "parentElement")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|p| get_prop(scope, p, "localName"))
            .is_some_and(|v| v.to_rust_string_lossy(scope) == "select");
        return !parent_is_select;
    }
    if ln == "input" {
        return ty == "submit" || ty == "image";
    }
    false
}

fn is_reset_button_impl(scope: &mut v8::PinScope<'_, '_>, v: Local<'_, v8::Value>) -> bool {
    let Ok(el) = Local::<v8::Object>::try_from(v) else {
        return false;
    };
    if is_form_control_disabled_impl(scope, el) {
        return false;
    }
    let Some(ln_v) = get_prop(scope, el, "localName").filter(|v| v.is_string()) else {
        return false;
    };
    let ln = ln_v.to_rust_string_lossy(scope);
    let ty = elem_attr(scope, el, "type")
        .unwrap_or_default()
        .to_ascii_lowercase();
    (ln == "button" || ln == "input") && ty == "reset"
}

fn labeled_control_impl<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    v: Local<'s, v8::Value>,
) -> Local<'s, v8::Value> {
    let Ok(label) = Local::<v8::Object>::try_from(v) else {
        return v8::null(scope).into();
    };
    if elem_tag(scope, label) != "LABEL" {
        return v8::null(scope).into();
    }
    if let Some(for_id) = elem_attr(scope, label, "for") {
        if for_id.is_empty() {
            return v8::null(scope).into();
        }
        // HTML §4.10.4: search the label's root (tree order), NOT ownerDocument,
        // so disconnected labels don't match document elements and ShadowRoot
        // labels find controls inside their shadow tree.
        let root_opt = call_method(scope, label, "getRootNode", &[])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
        let fk = v8_str(scope, &for_id);
        let el = root_opt.and_then(|root| {
            if get_prop(scope, root, "getElementById").is_some_and(|v| v.is_function()) {
                call_method(scope, root, "getElementById", &[fk.into()])
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            } else {
                let mut stack = vec![root];
                let mut steps = 0usize;
                while let Some(cur) = stack.pop() {
                    steps += 1;
                    if steps > 16_384 {
                        break;
                    }
                    if get_prop(scope, cur, "nodeType").and_then(|v| v.int32_value(scope))
                        == Some(1)
                        && elem_attr(scope, cur, "id").as_deref() == Some(for_id.as_str())
                    {
                        return Some(cur);
                    }
                    if let Some(kids) = get_prop(scope, cur, "children")
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        let len = get_prop(scope, kids, "length")
                            .and_then(|v| v.uint32_value(scope))
                            .unwrap_or(0);
                        for i in (0..len).rev() {
                            if let Some(k) = kids
                                .get_index(scope, i)
                                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                            {
                                stack.push(k);
                            }
                        }
                    }
                }
                None
            }
        });
        if let Some(target) = el {
            let sel = v8_str(scope, LABELABLE_SELECTOR);
            let ok = super::face_d1q::is_face(scope, target)
                || call_method(scope, target, "matches", &[sel.into()])
                    .map(|v| v.boolean_value(scope))
                    .unwrap_or(false);
            if ok {
                return target.into();
            }
        }
        return v8::null(scope).into();
    }
    let sel = v8_str(scope, LABELABLE_SELECTOR);
    if get_prop(scope, global, "__diting_faceEver").is_some_and(|v| v.boolean_value(scope)) {
        let star = v8_str(scope, "*");
        if let Some(all) = call_method(scope, label, "querySelectorAll", &[star.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let len = get_prop(scope, all, "length")
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            for i in 0..len {
                if let Some(cand) = all
                    .get_index(scope, i)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    if super::face_d1q::is_face(scope, cand)
                        || call_method(scope, cand, "matches", &[sel.into()])
                            .is_some_and(|v| v.boolean_value(scope))
                    {
                        return cand.into();
                    }
                }
            }
        }
        return v8::null(scope).into();
    }
    call_method(scope, label, "querySelector", &[sel.into()])
        .unwrap_or_else(|| v8::null(scope).into())
}

fn first_legend<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    fieldset: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let kids = get_prop(scope, fieldset, "children")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let len = get_prop(scope, kids, "length")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    for i in 0..len {
        if let Some(k) = kids
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if elem_tag(scope, k).eq_ignore_ascii_case("LEGEND") {
                return Some(k);
            }
        }
    }
    None
}

pub(crate) fn fieldset_disabled(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
) -> bool {
    let mut cur = el;
    for _ in 0..256 {
        let Some(p) =
            get_prop(scope, cur, "parentNode").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            break;
        };
        let ptag = elem_tag(scope, p);
        if ptag.is_empty() {
            break;
        }
        if ptag.eq_ignore_ascii_case("FIELDSET") && elem_has_attr(scope, p, "disabled") {
            let is_first_legend = elem_tag(scope, cur).eq_ignore_ascii_case("LEGEND")
                && first_legend(scope, p)
                    .map(|fl| fl.strict_equals(cur.into()))
                    .unwrap_or(false);
            if !is_first_legend {
                return true;
            }
        }
        cur = p;
    }
    false
}

fn is_form_control_disabled_impl(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
) -> bool {
    let t = elem_tag(scope, el);
    if !matches!(t.as_str(), "INPUT" | "BUTTON" | "SELECT" | "TEXTAREA") {
        return false;
    }
    if elem_has_attr(scope, el, "disabled")
        || get_prop(scope, el, "disabled")
            .map(|v| v.boolean_value(scope))
            .unwrap_or(false)
    {
        return true;
    }
    fieldset_disabled(scope, el)
}

pub(crate) fn enforce_radio_group_exclusivity(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
) {
    if !elem_tag(scope, el).eq_ignore_ascii_case("INPUT") {
        return;
    }
    let is_radio =
        elem_attr(scope, el, "type").is_some_and(|t| t.trim().eq_ignore_ascii_case("radio"));
    if !is_radio || !get_prop(scope, el, "checked").is_some_and(|v| v.boolean_value(scope)) {
        return;
    }
    let name = elem_attr(scope, el, "name").unwrap_or_default();
    if name.is_empty() {
        return;
    }
    let el_form = get_prop(scope, el, "form").unwrap_or_else(|| v8::null(scope).into());
    let search_root = if let Ok(fo) = Local::<v8::Object>::try_from(el_form) {
        call_method(scope, fo, "getRootNode", &[])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    } else {
        call_method(scope, el, "getRootNode", &[])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    };
    let Some(root) = search_root
        .filter(|r| get_prop(scope, *r, "querySelectorAll").is_some_and(|v| v.is_function()))
    else {
        return;
    };
    let fl = v8::Boolean::new(scope, false);
    if !root.strict_equals(el.into()) && elem_tag(scope, root).eq_ignore_ascii_case("INPUT") {
        let r_radio =
            elem_attr(scope, root, "type").is_some_and(|t| t.trim().eq_ignore_ascii_case("radio"));
        if r_radio && elem_attr(scope, root, "name").as_deref() == Some(name.as_str()) {
            let r_form = get_prop(scope, root, "form").unwrap_or_else(|| v8::null(scope).into());
            let same_form = if el_form.is_null_or_undefined() && r_form.is_null_or_undefined() {
                true
            } else {
                el_form.strict_equals(r_form)
            };
            if same_form && get_prop(scope, root, "checked").is_some_and(|v| v.boolean_value(scope))
            {
                set_prop(scope, root, "checked", fl.into());
            }
        }
    }
    let sel = v8_str(scope, "input");
    let Some(all) = call_method(scope, root, "querySelectorAll", &[sel.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let len = get_prop(scope, all, "length")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    for i in 0..len {
        let Some(r) = all
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        if r.strict_equals(el.into()) {
            continue;
        }
        let r_radio =
            elem_attr(scope, r, "type").is_some_and(|t| t.trim().eq_ignore_ascii_case("radio"));
        if !r_radio || elem_attr(scope, r, "name").as_deref() != Some(name.as_str()) {
            continue;
        }
        let r_form = get_prop(scope, r, "form").unwrap_or_else(|| v8::null(scope).into());
        let same_form = if el_form.is_null_or_undefined() && r_form.is_null_or_undefined() {
            true
        } else {
            el_form.strict_equals(r_form)
        };
        if same_form && get_prop(scope, r, "checked").is_some_and(|v| v.boolean_value(scope)) {
            set_prop(scope, r, "checked", fl.into());
        }
    }
}

unsafe extern "C" fn cb_is_submit_button(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let ok = is_submit_button_impl(scope, args.get(0));
    ReturnValue::from_function_callback_info(info).set(v8::Boolean::new(scope, ok).into());
}

unsafe extern "C" fn cb_labeled_control(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let res = labeled_control_impl(scope, global, args.get(0));
    ReturnValue::from_function_callback_info(info).set(res);
}

unsafe extern "C" fn cb_is_form_control_disabled(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let ok = Local::<v8::Object>::try_from(args.get(0))
        .map(|el| is_form_control_disabled_impl(scope, el))
        .unwrap_or(false);
    ReturnValue::from_function_callback_info(info).set(v8::Boolean::new(scope, ok).into());
}

unsafe extern "C" fn cb_fire_blur_family(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let null_v = v8::null(scope);
    set_prop(scope, global, "__diting_focused", null_v.into());
    let Ok(el) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    if let Some(nid) = get_prop(scope, el, "_nid").filter(|v| !v.is_undefined()) {
        let cmd = v8_str(scope, "set_focused");
        let ns_s = nid.to_rust_string_lossy(scope);
        let ns = v8_str(scope, &ns_s);
        let z = v8_str(scope, "0");
        let _ = call_global(scope, global, "_domRaw", &[cmd.into(), ns.into(), z.into()]);
    }
    let rel: Local<v8::Value> = if args.length() >= 2 && !args.get(1).is_undefined() {
        args.get(1)
    } else {
        v8::null(scope).into()
    };
    if let Some(fe_ctor) =
        get_prop(scope, global, "FocusEvent").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let tr = v8::Boolean::new(scope, true);
        let fl = v8::Boolean::new(scope, false);
        let bk = v8_str(scope, "blur");
        let init1 = v8::Object::new(scope);
        set_prop(scope, init1, "bubbles", fl.into());
        set_prop(scope, init1, "composed", tr.into());
        set_prop(scope, init1, "relatedTarget", rel);
        if let Some(ev1) = fe_ctor.new_instance(scope, &[bk.into(), init1.into()]) {
            let _ = call_method(scope, el, "dispatchEvent", &[ev1.into()]);
        }
        let fk = v8_str(scope, "focusout");
        let init = v8::Object::new(scope);
        set_prop(scope, init, "bubbles", tr.into());
        set_prop(scope, init, "composed", tr.into());
        set_prop(scope, init, "relatedTarget", rel);
        if let Some(ev2) = fe_ctor.new_instance(scope, &[fk.into(), init.into()]) {
            let _ = call_method(scope, el, "dispatchEvent", &[ev2.into()]);
        }
    }
}

unsafe extern "C" fn cb_dispatch_trusted_click(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Ok(target) = Local::<v8::Object>::try_from(args.get(0)) else {
        ReturnValue::from_function_callback_info(info).set(v8::Boolean::new(scope, false).into());
        return;
    };
    if get_prop(scope, target, "_ditingClickInProgress")
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false)
    {
        ReturnValue::from_function_callback_info(info).set(v8::Boolean::new(scope, true).into());
        return;
    }
    let tr = v8::Boolean::new(scope, true);
    let fl = v8::Boolean::new(scope, false);
    set_prop(scope, target, "_ditingClickInProgress", tr.into());

    let event = args.get(1);
    if elem_tag(scope, target) == "INPUT"
        && elem_attr(scope, target, "type").is_some_and(|t| t.eq_ignore_ascii_case("image"))
    {
        if let Ok(ev_o) = Local::<v8::Object>::try_from(event) {
            let ox = get_prop(scope, ev_o, "offsetX")
                .and_then(|v| v.number_value(scope))
                .filter(|v| v.is_finite())
                .unwrap_or(0.0)
                .trunc() as i64;
            let oy = get_prop(scope, ev_o, "offsetY")
                .and_then(|v| v.number_value(scope))
                .filter(|v| v.is_finite())
                .unwrap_or(0.0)
                .trunc() as i64;
            let xy = v8_str(scope, &format!("{ox},{oy}"));
            set_prop(scope, target, "_ditingLastClickXY", xy.into());
        }
    }
    let triple = args.get(2).boolean_value(scope);
    let mut result = false;
    let mut threw: Option<Local<v8::Value>> = None;
    {
        v8::tc_scope!(let tc, scope);
        let flip = call_global(tc, global, "_preClickFlip", &[target.into()]);
        if !tc.has_caught() {
            let not_cancelled = call_method(tc, target, "dispatchEvent", &[event])
                .map(|v| v.boolean_value(tc))
                .unwrap_or(false);
            if !tc.has_caught() {
                if !not_cancelled {
                    if let Some(fv) = flip {
                        let _ = call_global(tc, global, "_cancelPreClickFlip", &[fv]);
                    }
                    result = false;
                } else {
                    let flip_changed = flip
                        .and_then(|fv| Local::<v8::Object>::try_from(fv).ok())
                        .and_then(|fo| {
                            let fel = get_prop(tc, fo, "el")
                                .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
                            let cur = get_prop(tc, fel, "checked")
                                .map(|v| v.boolean_value(tc))
                                .unwrap_or(false);
                            let old = get_prop(tc, fo, "oldChecked")
                                .map(|v| v.boolean_value(tc))
                                .unwrap_or(false);
                            if cur != old {
                                Some(fel)
                            } else {
                                None
                            }
                        });
                    if let Some(fel) = flip_changed {
                        let connected =
                            get_prop(tc, fel, "isConnected").is_some_and(|v| v.boolean_value(tc));
                        if connected {
                            let mk = get_prop(tc, global, "__diting_markTrusted")
                                .and_then(|v| Local::<v8::Function>::try_from(v).ok());
                            if let Some(ev_ctor) = get_prop(tc, global, "Event")
                                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                            {
                                for ename in ["input", "change"] {
                                    v8::tc_scope!(let tc2, tc);
                                    let ek = v8_str(tc2, ename);
                                    let init = v8::Object::new(tc2);
                                    let t2 = v8::Boolean::new(tc2, true);
                                    set_prop(tc2, init, "bubbles", t2.into());
                                    if ename == "input" {
                                        set_prop(tc2, init, "composed", t2.into());
                                    }
                                    if let Some(ev) =
                                        ev_ctor.new_instance(tc2, &[ek.into(), init.into()])
                                    {
                                        let ev_v: Local<v8::Value> = match mk {
                                            Some(m) => m
                                                .call(tc2, global.into(), &[ev.into()])
                                                .unwrap_or(ev.into()),
                                            None => ev.into(),
                                        };
                                        let _ = call_method(tc2, fel, "dispatchEvent", &[ev_v]);
                                    }
                                    if tc2.has_caught() {
                                        tc2.reset();
                                    }
                                }
                            }
                        }
                        result = true;
                    } else {
                        let activated =
                            call_global(tc, global, "_postClickActivation", &[target.into()])
                                .map(|v| v.boolean_value(tc))
                                .unwrap_or(false);
                        if !tc.has_caught() && !activated && triple {
                            let tag = elem_tag(tc, target);
                            if tag == "INPUT" || tag == "TEXTAREA" {
                                let len = get_prop(tc, target, "value")
                                    .filter(|v| v.is_string())
                                    .and_then(|v| Local::<v8::String>::try_from(v).ok())
                                    .map(|s| s.length() as i32)
                                    .unwrap_or(0);
                                let z = v8::Integer::new(tc, 0);
                                let lv = v8::Integer::new(tc, len);
                                if get_prop(tc, target, "setSelectionRange")
                                    .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                                    .is_some()
                                {
                                    let _ = call_method(
                                        tc,
                                        target,
                                        "setSelectionRange",
                                        &[z.into(), lv.into()],
                                    );
                                } else {
                                    set_prop(tc, target, "selectionStart", z.into());
                                    set_prop(tc, target, "selectionEnd", lv.into());
                                }
                            }
                        }
                        result = true;
                    }
                }
            }
        }
        if tc.has_caught() {
            threw = tc.exception();
            tc.reset();
        }
    }
    set_prop(scope, target, "_ditingClickInProgress", fl.into());
    if let Some(ex) = threw {
        scope.throw_exception(ex);
        return;
    }
    ReturnValue::from_function_callback_info(info).set(v8::Boolean::new(scope, result).into());
}

// ============================================================================
// 2. form_activation.js
// ============================================================================

fn activation_native_set(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    cache: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    prop: &str,
    value: bool,
) {
    let val_v = v8::Boolean::new(scope, value);
    let cached = get_prop(scope, cache, prop);
    let setter_opt: Option<Local<v8::Function>> = match cached {
        Some(v) if !v.is_undefined() => Local::<v8::Function>::try_from(v).ok(),
        _ => {
            let pk = v8_str(scope, prop);
            let obj_ctor = get_prop(scope, global, "Object")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok());
            let mut found: Option<Local<v8::Function>> = None;
            if let Some(oc) = obj_ctor {
                let c_proto = get_prop(scope, el, "constructor")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .and_then(|c| get_prop(scope, c, "prototype"));
                let hi_proto = get_prop(scope, global, "HTMLInputElement")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .and_then(|c| get_prop(scope, c, "prototype"));
                for p in [c_proto, hi_proto].into_iter().flatten() {
                    if let Some(s) =
                        call_method(scope, oc, "getOwnPropertyDescriptor", &[p, pk.into()])
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                            .and_then(|d| get_prop(scope, d, "set"))
                            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                    {
                        found = Some(s);
                        break;
                    }
                }
            }
            let store_v: Local<v8::Value> = match found {
                Some(f) => f.into(),
                None => v8::Boolean::new(scope, false).into(),
            };
            set_prop(scope, cache, prop, store_v);
            found
        }
    };
    if let Some(setter) = setter_opt {
        let _ = setter.call(scope, el.into(), &[val_v.into()]);
    } else {
        set_prop(scope, el, prop, val_v.into());
    }
}

unsafe extern "C" fn cb_pre_click_flip(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(cache) = read_slot_obj(scope, global, slot) else {
        ReturnValue::from_function_callback_info(info).set(v8::null(scope).into());
        return;
    };
    let Ok(el) = Local::<v8::Object>::try_from(args.get(0)) else {
        ReturnValue::from_function_callback_info(info).set(v8::null(scope).into());
        return;
    };
    if elem_tag(scope, el) != "INPUT" || is_form_control_disabled_impl(scope, el) {
        ReturnValue::from_function_callback_info(info).set(v8::null(scope).into());
        return;
    }
    let ty = elem_attr(scope, el, "type")
        .unwrap_or_default()
        .to_ascii_lowercase();
    if ty != "checkbox" && ty != "radio" {
        ReturnValue::from_function_callback_info(info).set(v8::null(scope).into());
        return;
    }
    let old_checked = get_prop(scope, el, "checked")
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false);
    let st = v8::Object::new(scope);
    let ty_v = v8_str(scope, &ty);
    let oc_v = v8::Boolean::new(scope, old_checked);
    let fl = v8::Boolean::new(scope, false);
    let nl = v8::null(scope);
    set_prop(scope, st, "el", el.into());
    set_prop(scope, st, "type", ty_v.into());
    set_prop(scope, st, "oldChecked", oc_v.into());
    set_prop(scope, st, "oldIndeterminate", fl.into());
    set_prop(scope, st, "radioStates", nl.into());

    if ty == "radio" {
        let name = elem_attr(scope, el, "name").unwrap_or_default();
        if !name.is_empty() {
            let states = v8::Array::new(scope, 0);
            let mut s_idx = 0u32;
            let el_form =
                get_prop(scope, el, "form").unwrap_or_else(|| v8::undefined(scope).into());
            let search_root = if let Ok(fo) = Local::<v8::Object>::try_from(el_form) {
                call_method(scope, fo, "getRootNode", &[])
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            } else {
                call_method(scope, el, "getRootNode", &[])
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            };
            let inp_sel = v8_str(scope, "input");
            if let Some(all) = search_root
                .filter(|r| {
                    get_prop(scope, *r, "querySelectorAll").is_some_and(|v| v.is_function())
                })
                .and_then(|d| call_method(scope, d, "querySelectorAll", &[inp_sel.into()]))
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let len = get_prop(scope, all, "length")
                    .and_then(|v| v.uint32_value(scope))
                    .unwrap_or(0);
                for i in 0..len {
                    let Some(r) = all
                        .get_index(scope, i)
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    else {
                        continue;
                    };
                    if !elem_attr(scope, r, "type")
                        .unwrap_or_default()
                        .eq_ignore_ascii_case("radio")
                    {
                        continue;
                    }
                    let r_name = elem_attr(scope, r, "name").unwrap_or_default();
                    let r_form =
                        get_prop(scope, r, "form").unwrap_or_else(|| v8::undefined(scope).into());
                    if r_name != name || !r_form.strict_equals(el_form) {
                        continue;
                    }
                    let rc = get_prop(scope, r, "checked")
                        .map(|v| v.boolean_value(scope))
                        .unwrap_or(false);
                    let pair = v8::Array::new(scope, 2);
                    let rcv = v8::Boolean::new(scope, rc);
                    pair.set_index(scope, 0, r.into());
                    pair.set_index(scope, 1, rcv.into());
                    states.set_index(scope, s_idx, pair.into());
                    s_idx += 1;
                    if !r.strict_equals(el.into()) {
                        activation_native_set(scope, global, cache, r, "checked", false);
                    }
                }
            }
            set_prop(scope, st, "radioStates", states.into());
        }
        activation_native_set(scope, global, cache, el, "checked", true);
    } else {
        activation_native_set(scope, global, cache, el, "checked", !old_checked);
        let old_ind = get_prop(scope, el, "indeterminate")
            .map(|v| v.boolean_value(scope))
            .unwrap_or(false);
        let oiv = v8::Boolean::new(scope, old_ind);
        set_prop(scope, st, "oldIndeterminate", oiv.into());
        activation_native_set(scope, global, cache, el, "indeterminate", false);
    }
    ReturnValue::from_function_callback_info(info).set(st.into());
}

unsafe extern "C" fn cb_cancel_pre_click_flip(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(cache) = read_slot_obj(scope, global, slot) else {
        return;
    };
    let Ok(st) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    if let Some(states) =
        get_prop(scope, st, "radioStates").and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        for i in 0..states.length() {
            if let Some(pair) = states
                .get_index(scope, i)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            {
                if let Some(r) = pair
                    .get_index(scope, 0)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let was = pair
                        .get_index(scope, 1)
                        .map(|v| v.boolean_value(scope))
                        .unwrap_or(false);
                    activation_native_set(scope, global, cache, r, "checked", was);
                }
            }
        }
    } else if let Some(el) =
        get_prop(scope, st, "el").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let oc = get_prop(scope, st, "oldChecked")
            .map(|v| v.boolean_value(scope))
            .unwrap_or(false);
        activation_native_set(scope, global, cache, el, "checked", oc);
        let is_cb = get_prop(scope, st, "type")
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope) == "checkbox")
            .unwrap_or(false);
        if is_cb {
            let oi = get_prop(scope, st, "oldIndeterminate")
                .map(|v| v.boolean_value(scope))
                .unwrap_or(false);
            activation_native_set(scope, global, cache, el, "indeterminate", oi);
        }
    }
}

unsafe extern "C" fn cb_commit_pre_click_flip(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Ok(st) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let Some(el) = get_prop(scope, st, "el").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let cur = get_prop(scope, el, "checked")
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false);
    let old = get_prop(scope, st, "oldChecked")
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false);
    if cur == old {
        return;
    }
    if !get_prop(scope, el, "isConnected").is_some_and(|v| v.boolean_value(scope)) {
        return;
    }
    if let Some(ev_ctor) =
        get_prop(scope, global, "Event").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        for ename in ["input", "change"] {
            v8::tc_scope!(let tc, scope);
            let ek = v8_str(tc, ename);
            let init = v8::Object::new(tc);
            let tr = v8::Boolean::new(tc, true);
            set_prop(tc, init, "bubbles", tr.into());
            if ename == "input" {
                set_prop(tc, init, "composed", tr.into());
            }
            if let Some(ev) = ev_ctor.new_instance(tc, &[ek.into(), init.into()]) {
                if let Some(st) = crate::native::event::state_of(tc, ev) {
                    let t_tr = v8::Boolean::new(tc, true);
                    st.set_index(tc, crate::native::event::S_TRUSTED, t_tr.into());
                }
                let _ = call_method(tc, el, "dispatchEvent", &[ev.into()]);
            }
            if tc.has_caught() {
                tc.reset();
            }
        }
    }
}

unsafe extern "C" fn cb_post_click_activation(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Ok(el) = Local::<v8::Object>::try_from(args.get(0)) else {
        ReturnValue::from_function_callback_info(info).set(v8::null(scope).into());
        return;
    };
    if call_global(scope, global, "__summaryActivation", &[el.into()])
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false)
    {
        let s = v8_str(scope, "summary");
        ReturnValue::from_function_callback_info(info).set(s.into());
        return;
    }
    let tag = elem_tag(scope, el);
    // HTML §4.11.1: a `<details>` element with no direct `<summary>` child uses
    // an implicit UA-generated summary; clicking the `<details>` toggles `open`.
    if tag == "DETAILS" {
        let mut has_direct_summary = false;
        if let Some(kids) =
            get_prop(scope, el, "children").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let len = get_prop(scope, kids, "length")
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            for i in 0..len {
                if let Some(k) = kids
                    .get_index(scope, i)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    if elem_tag(scope, k) == "SUMMARY" {
                        has_direct_summary = true;
                        break;
                    }
                }
            }
        }
        if !has_direct_summary {
            let cur_open = get_prop(scope, el, "open").is_some_and(|v| v.boolean_value(scope));
            let next_open = v8::Boolean::new(scope, !cur_open);
            set_prop(scope, el, "open", next_open.into());
            let s = v8_str(scope, "summary");
            ReturnValue::from_function_callback_info(info).set(s.into());
            return;
        }
    }
    // HTML §4.10.4: walk from target up to nearest <label>; if any element
    // on the path (including target, excluding the <label> itself) is interactive
    // content, do not activate the <label>'s control.
    const INTERACTIVE_SEL: &str = "a[href],audio[controls],button,details,embed,iframe,img[usemap],input:not([type=hidden]),label,select,textarea,video[controls]";
    let inter_sel_v = v8_str(scope, INTERACTIVE_SEL);
    let label_host = if tag == "LABEL" {
        Some(el)
    } else {
        let mut found_label: Option<Local<v8::Object>> = None;
        let mut blocked = false;
        let mut cur = Some(el);
        for _ in 0..256 {
            let Some(node) = cur else {
                break;
            };
            if elem_tag(scope, node) == "LABEL" {
                found_label = Some(node);
                break;
            }
            let is_html_ns = get_prop(scope, node, "namespaceURI")
                .filter(|v| v.is_string())
                .is_none_or(|v| v.to_rust_string_lossy(scope) == "http://www.w3.org/1999/xhtml");
            if is_html_ns
                && call_method(scope, node, "matches", &[inter_sel_v.into()])
                    .is_some_and(|v| v.boolean_value(scope))
            {
                blocked = true;
                break;
            }
            cur = get_prop(scope, node, "parentElement")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok());
        }
        if blocked {
            None
        } else {
            found_label
        }
    };
    if let Some(lh) = label_host {
        let ctrl_v = labeled_control_impl(scope, global, lh.into());
        if let Ok(ctrl) = Local::<v8::Object>::try_from(ctrl_v) {
            if !ctrl.strict_equals(el.into()) && !is_form_control_disabled_impl(scope, ctrl) {
                let _ = call_method(scope, ctrl, "click", &[]);
                let s = v8_str(scope, "label");
                ReturnValue::from_function_callback_info(info).set(s.into());
                return;
            }
        }
    }
    let link = if tag == "A" {
        Some(el)
    } else {
        let ak = v8_str(scope, "a[href]");
        call_method(scope, el, "closest", &[ak.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    };
    if let Some(a) = link {
        if let Some(href) = elem_attr(scope, a, "href") {
            if !href.is_empty() && !href.starts_with("javascript:") {
                let hv = v8_str(scope, &href);
                if elem_has_attr(scope, a, "download") {
                    let resolved = {
                        v8::tc_scope!(let tc, scope);
                        let base = get_prop(tc, global, "location")
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                            .and_then(|l| get_prop(tc, l, "href"))
                            .filter(|v| !v.is_null_or_undefined() && v.boolean_value(tc))
                            .unwrap_or_else(|| v8_str(tc, "about:blank").into());
                        let res = get_prop(tc, global, "URL")
                            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                            .and_then(|c| c.new_instance(tc, &[hv.into(), base]))
                            .and_then(|u| get_prop(tc, u, "href"))
                            .map(|v| v.to_rust_string_lossy(tc));
                        if tc.has_caught() {
                            tc.reset();
                            href.clone()
                        } else {
                            res.unwrap_or_else(|| href.clone())
                        }
                    };
                    let dl = elem_attr(scope, a, "download").unwrap_or_default();
                    if let Some(ops) = get_prop(scope, global, "_OPS")
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        let rv = v8_str(scope, &resolved);
                        let dv = v8_str(scope, &format!("DOWNLOAD:{dl}"));
                        let empty = v8_str(scope, "");
                        let _ = call_method(
                            scope,
                            ops,
                            "op_navigate",
                            &[rv.into(), dv.into(), empty.into()],
                        );
                    }
                } else {
                    let target_attr = elem_attr(scope, a, "target").unwrap_or_default();
                    let target_trim = target_attr.trim();
                    let mut iframe_target: Option<Local<v8::Object>> = None;
                    if !target_trim.is_empty() {
                        let tl = target_trim.to_ascii_lowercase();
                        if !matches!(tl.as_str(), "_self" | "_top" | "_parent") {
                            iframe_target =
                                super::htmlelem_form_iframe_d2::find_named_iframe_element(
                                    scope,
                                    global,
                                    target_trim,
                                );
                        }
                    }
                    if iframe_target.is_none()
                        && (target_trim.is_empty() || target_trim.eq_ignore_ascii_case("_self"))
                    {
                        iframe_target = get_prop(scope, a, "ownerDocument")
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                            .and_then(|d| get_prop(scope, d, "defaultView"))
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                            .and_then(|w| get_prop(scope, w, "frameElement"))
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
                    }
                    if let Some(iframe_el) = iframe_target {
                        let resolved = {
                            v8::tc_scope!(let tc, scope);
                            let base = get_prop(tc, global, "document")
                                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                                .and_then(|d| get_prop(tc, d, "baseURI"))
                                .filter(|v| v.is_string() && v.boolean_value(tc))
                                .unwrap_or_else(|| {
                                    get_prop(tc, global, "location")
                                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                                        .and_then(|l| get_prop(tc, l, "href"))
                                        .unwrap_or_else(|| v8_str(tc, "about:blank").into())
                                });
                            let res = get_prop(tc, global, "URL")
                                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                                .and_then(|c| c.new_instance(tc, &[hv.into(), base]))
                                .and_then(|u| get_prop(tc, u, "href"))
                                .map(|v| v.to_rust_string_lossy(tc));
                            if tc.has_caught() {
                                tc.reset();
                                href.clone()
                            } else {
                                res.unwrap_or_else(|| href.clone())
                            }
                        };
                        let rv = v8_str(scope, &resolved);
                        let tr = v8::Boolean::new(scope, true);
                        let _ = call_global(
                            scope,
                            global,
                            "__diting_loadIframeSrc",
                            &[iframe_el.into(), rv.into(), tr.into()],
                        );
                    } else if get_prop(scope, global, "__diting_locNav")
                        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                        .is_some()
                    {
                        let fl = v8::Boolean::new(scope, false);
                        let tr = v8::Boolean::new(scope, true);
                        let _ = call_global(
                            scope,
                            global,
                            "__diting_locNav",
                            &[hv.into(), fl.into(), tr.into()],
                        );
                    } else if let Some(loc) = get_prop(scope, global, "location")
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        let _ = call_method(scope, loc, "assign", &[hv.into()]);
                    }
                }
                let s = v8_str(scope, "link");
                ReturnValue::from_function_callback_info(info).set(s.into());
                return;
            }
        }
    }
    if is_submit_button_impl(scope, el.into()) {
        let fk = v8_str(scope, "form");
        let owner_form = get_prop(scope, el, "form")
            .filter(|v| v.is_object() && !v.is_null())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .or_else(|| {
                call_method(scope, el, "closest", &[fk.into()])
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            });
        if let Some(form) = owner_form {
            if get_prop(scope, form, "requestSubmit")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                .is_some()
            {
                let _ = call_method(scope, form, "requestSubmit", &[el.into()]);
            } else if get_prop(scope, form, "submit")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                .is_some()
            {
                let _ = call_method(scope, form, "submit", &[]);
            }
            let s = v8_str(scope, "submit");
            ReturnValue::from_function_callback_info(info).set(s.into());
            return;
        }
    }
    if is_reset_button_impl(scope, el.into()) {
        let owner_form = get_prop(scope, el, "form")
            .filter(|v| v.is_object() && !v.is_null())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
        if let Some(form) = owner_form {
            if get_prop(scope, form, "reset").is_some_and(|v| v.is_function()) {
                let _ = call_method(scope, form, "reset", &[]);
            }
            let s = v8_str(scope, "reset");
            ReturnValue::from_function_callback_info(info).set(s.into());
            return;
        }
    }
    ReturnValue::from_function_callback_info(info).set(v8::null(scope).into());
}

/// HTML §4.10.18.7 `HTMLFormElement.prototype.reset()`: fires a cancelable
/// trusted `reset` event and resets every associated control's dirty value,
/// dirty checkedness, and `<select>` option selectedness flags cleanly.
pub(crate) unsafe extern "C" fn cb_form_reset_v2(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    if elem_tag(scope, this) != "FORM" {
        super::convert::illegal_invocation(scope);
        return;
    }
    let global = scope.get_current_context().global(scope);
    let Some(ev_ctor) =
        get_prop(scope, global, "Event").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let init = v8::Object::new(scope);
    let tr = v8::Boolean::new(scope, true);
    set_prop(scope, init, "bubbles", tr.into());
    set_prop(scope, init, "cancelable", tr.into());
    let tv = v8_str(scope, "reset");
    let Some(ev) = ev_ctor.new_instance(scope, &[tv.into(), init.into()]) else {
        return;
    };
    if let Some(st) = crate::native::event::state_of(scope, ev) {
        st.set_index(scope, crate::native::event::S_TRUSTED, tr.into());
    }
    let ok = call_method(scope, this, "dispatchEvent", &[ev.into()])
        .map(|v| v.boolean_value(scope))
        .unwrap_or(true);
    if !ok {
        return;
    }
    let Some(els) =
        get_prop(scope, this, "elements").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let len = get_prop(scope, els, "length")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let ops = get_prop(scope, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let clear_live = |sc: &mut v8::PinScope<'_, '_>, obj: Local<'_, v8::Object>| {
        if let (Some(o), Some(nid)) = (ops, get_prop(sc, obj, "_nid")) {
            if nid.is_number() {
                let _ = call_method(sc, o, "op_clear_live_state", &[nid]);
            }
        }
    };
    let sel_k = v8_str(scope, "_selected");
    let init_sel_k = v8_str(scope, "_initSelected");
    for i in 0..len {
        let Some(f) = els
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        if super::face_d1q::is_face(scope, f) {
            if get_prop(scope, f, "formResetCallback").is_some_and(|v| v.is_function()) {
                v8::tc_scope!(let tc, scope);
                let _ = call_method(tc, f, "formResetCallback", &[]);
                if tc.has_caught() {
                    tc.reset();
                }
            }
            continue;
        }
        let tag = get_prop(scope, f, "localName")
            .and_then(|v| v.to_string(scope))
            .map(|s| s.to_rust_string_lossy(scope))
            .unwrap_or_default();
        if tag == "select" {
            if let Some(opts) =
                get_prop(scope, f, "options").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let olen = get_prop(scope, opts, "length")
                    .and_then(|v| v.uint32_value(scope))
                    .unwrap_or(0);
                for j in 0..olen {
                    if let Some(o) = opts
                        .get_index(scope, j)
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        let _ = o.delete(scope, sel_k.into());
                        let _ = o.delete(scope, init_sel_k.into());
                        clear_live(scope, o);
                    }
                }
            }
            super::html_controls_sel_d1n::select_ask_for_reset(scope, global, f);
            continue;
        }
        if tag == "input" {
            super::html_input_sanitize_d1n::clear_user_edit(scope, global, f);
            if let Some(dd) = get_prop(scope, global, "_ns_dateDraft")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let _ = call_method(scope, dd, "delete", &[f.into()]);
            }
            let ftype = elem_attr(scope, f, "type")
                .unwrap_or_default()
                .to_ascii_lowercase();
            if ftype == "file" {
                if let (Some(fi), Some(nid)) = (
                    get_prop(scope, global, "_fileInputs")
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                    get_prop(scope, f, "_nid"),
                ) {
                    let _ = fi.delete(scope, nid);
                }
                super::html_input_sanitize_d1n::clear_cached_file_list(scope, global, f);
                if let Some(swm) = get_prop(scope, global, "__diting_sharedFileList")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let _ = call_method(scope, swm, "delete", &[f.into()]);
                }
            }
            clear_live(scope, f);
            if matches!(ftype.as_str(), "checkbox" | "radio") {
                let ck = v8_str(scope, "checked");
                let def_checked = call_method(scope, f, "hasAttribute", &[ck.into()])
                    .is_some_and(|v| v.boolean_value(scope));
                if let (Some(o), Some(nid)) = (ops, get_prop(scope, f, "_nid")) {
                    if nid.is_number() {
                        let bv = v8::Boolean::new(scope, def_checked);
                        let _ = call_method(scope, o, "op_set_live_checked", &[nid, bv.into()]);
                    }
                }
                super::html_input_sanitize_d1n::set_checked_clean_after_reset(scope, f, true);
            }
            continue;
        }
        if tag == "textarea" {
            super::html_input_sanitize_d1n::clear_user_edit(scope, global, f);
            clear_live(scope, f);
            continue;
        }
        if tag == "output" {
            let dv = get_prop(scope, f, "defaultValue")
                .filter(|v| !v.is_null_or_undefined())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            set_prop(scope, f, "_resetOutput", tr.into());
            let dvs = v8_str(scope, &dv);
            set_prop(scope, f, "defaultValue", dvs.into());
        }
    }
    let cur_ep = get_prop(scope, global, "_ditingMutationEpoch")
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    let next_ep = v8::Number::new(scope, cur_ep + 1.0);
    set_prop(scope, global, "_ditingMutationEpoch", next_ep.into());
}

pub fn install_form_controls(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    let f_sub = mk_fn(scope, cb_is_submit_button, "_isSubmitButton", 1, undef);
    let f_lbl = mk_fn(scope, cb_labeled_control, "_labeledControl", 1, undef);
    let f_click = mk_fn(
        scope,
        cb_dispatch_trusted_click,
        "__diting_dispatchTrustedClick",
        3,
        undef,
    );
    let f_dis = mk_fn(
        scope,
        cb_is_form_control_disabled,
        "_isFormControlDisabled",
        1,
        undef,
    );
    let f_blur = mk_fn(scope, cb_fire_blur_family, "_fireBlurFamily", 1, undef);
    let lbl_sel = v8_str(scope, LABELABLE_SELECTOR);

    set_prop(
        scope,
        global,
        "__diting_dispatchTrustedClick",
        f_click.into(),
    );
    install_hidden_val(scope, global, "_LABELABLE", lbl_sel.into());
    install_hidden_val(scope, global, "_fireBlurFamily", f_blur.into());
    install_hidden_val(scope, global, "_isFormControlDisabled", f_dis.into());
    install_hidden_val(scope, global, "_isSubmitButton", f_sub.into());
    install_hidden_val(scope, global, "_labeledControl", f_lbl.into());
}

pub fn install_form_activation(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let cache = v8::Object::new(scope);
    let slot = alloc_patch_slot(scope, global, cache.into());
    let slot_v: Local<v8::Value> = v8::Integer::new(scope, slot).into();
    let undef: Local<v8::Value> = v8::undefined(scope).into();

    let f_pre = mk_fn(scope, cb_pre_click_flip, "_preClickFlip", 1, slot_v);
    let f_can = mk_fn(
        scope,
        cb_cancel_pre_click_flip,
        "_cancelPreClickFlip",
        1,
        slot_v,
    );
    let f_com = mk_fn(
        scope,
        cb_commit_pre_click_flip,
        "_commitPreClickFlip",
        1,
        undef,
    );
    let f_post = mk_fn(
        scope,
        cb_post_click_activation,
        "_postClickActivation",
        1,
        undef,
    );

    install_hidden_val(scope, global, "_cancelPreClickFlip", f_can.into());
    install_hidden_val(scope, global, "_commitPreClickFlip", f_com.into());
    install_hidden_val(scope, global, "_postClickActivation", f_post.into());
    install_hidden_val(scope, global, "_preClickFlip", f_pre.into());
}
