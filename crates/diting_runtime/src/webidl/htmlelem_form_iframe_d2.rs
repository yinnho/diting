//! Phase D2a: Native `HTMLFormElement` (`_navigateFormSubmit`, `submit`,
//! `requestSubmit`, `reset`, `_formNamedProxy`) and `HTMLIFrameElement`
//! (`_loadIframeSrc` / `__diting_loadIframeSrc`, `src`, `srcdoc`,
//! `contentDocument`, `contentWindow`).
//!
//! Replaces lines 242–592 of `htmlelem.js`.

pub(crate) mod extra;

use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::crypto_keys_d1p::{set_bool, set_str};
use super::dom_shims_d1c::install_hidden_val;
use super::finalize_window::{alloc_patch_slot, make_native_fn, read_patch_slot, RawCb};
use super::html_form_submit_d2::{cb_form_planned_nav, cb_form_request_submit, cb_form_submit};
use super::htmlelem_core_d2::{build_elem_sub_ctor, push_hide_list, reflect_construct_val};
use super::htmlelem_iframe_d2::{
    cb_iframe_content_doc_get, cb_iframe_content_win_get, cb_iframe_fetch_err, cb_iframe_fetch_ok,
    cb_iframe_fetch_start, cb_iframe_src_set, cb_iframe_srcdoc_get, cb_iframe_srcdoc_set,
    cb_iframe_unused, cb_load_iframe_src_fn, install_iframe,
};
use super::svg_lists_d1q::reflect_get;
use super::svg_values_d1q::{
    el_get_attr, el_has_attr, svg_dacc, svg_dmth, svg_proto, svg_throw_type,
};

pub(crate) fn htmlelem_form_iframe_external_refs() -> Vec<RawCb> {
    let mut refs = vec![
        cb_htmlform_ctor,
        cb_form_elements_get,
        cb_form_length_get,
        cb_form_action_get,
        cb_form_action_set,
        cb_form_submit,
        cb_form_request_submit,
        cb_form_reset,
        cb_form_px_get,
        cb_form_px_has,
        cb_form_px_gopd,
        cb_form_px_del,
        cb_form_px_set,
        cb_form_px_def,
        cb_load_iframe_src_fn,
        cb_iframe_fetch_start,
        cb_iframe_fetch_ok,
        cb_iframe_fetch_err,
        cb_iframe_src_set,
        cb_iframe_srcdoc_get,
        cb_iframe_srcdoc_set,
        cb_iframe_content_doc_get,
        cb_iframe_content_win_get,
        cb_iframe_unused,
        cb_form_planned_nav,
        cb_form_px_ownkeys,
    ];
    refs.extend_from_slice(&extra::extra_external_refs());
    refs
}

pub(crate) fn collect_form_associated_controls<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    form: Local<'_, v8::Object>,
    selector: &str,
) -> Local<'s, v8::Array> {
    let form = super::dispatch::unwrap_platform_proxy(scope, form).unwrap_or(form);
    let form_nid = get_prop(scope, form, "_nid").and_then(|v| v.int32_value(scope));
    // Guard against re-entrant `_formNamedProxy` lookups on this form while
    // collecting its associated controls (e.g. `ShadowRoot.getElementById` or
    // custom element getters touching the form wrapper during traversal).
    let _px_guard = FormPxGuard::enter(form_nid);
    let root = call_method(scope, form, "getRootNode", &[])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .map(|r| super::dispatch::unwrap_platform_proxy(scope, r).unwrap_or(r))
        .filter(|r| get_prop(scope, *r, "querySelectorAll").is_some_and(|v| v.is_function()))
        .unwrap_or(form);
    let has_face =
        get_prop(scope, global, "__diting_faceEver").is_some_and(|v| v.boolean_value(scope));
    let qsel = v8_str(scope, if has_face { "*" } else { selector });
    let match_sel = has_face.then(|| v8_str(scope, selector));
    let out = v8::Array::new(scope, 0);
    let Some(cands) = call_method(scope, root, "querySelectorAll", &[qsel.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return out;
    };
    let len = get_prop(scope, cands, "length")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let mut out_i = 0u32;
    for i in 0..len {
        let Some(ctrl) = cands
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        if let Some(ms) = match_sel {
            let is_fa = super::face_d1q::is_face(scope, ctrl);
            if !is_fa
                && !call_method(scope, ctrl, "matches", &[ms.into()])
                    .is_some_and(|v| v.boolean_value(scope))
            {
                continue;
            }
        }
        // HTML §4.10.3: <input type=image> is excluded from form.elements.
        if get_prop(scope, ctrl, "localName")
            .map(|v| v.to_rust_string_lossy(scope))
            .as_deref()
            == Some("input")
            && el_get_attr(scope, ctrl, "type").is_some_and(|t| t.eq_ignore_ascii_case("image"))
        {
            continue;
        }
        let owner = super::html_input_sanitize_d1n::resolve_control_form_owner(scope, global, ctrl);
        let matches_form = if owner.strict_equals(form.into()) {
            true
        } else if let (Some(fnid), Ok(owner_obj)) = (form_nid, Local::<v8::Object>::try_from(owner))
        {
            get_prop(scope, owner_obj, "_nid").and_then(|v| v.int32_value(scope)) == Some(fnid)
        } else {
            false
        };
        if matches_form {
            out.set_index(scope, out_i, ctrl.into());
            out_i += 1;
        }
    }
    out
}

pub(super) fn resolve_url_against(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    rel: &str,
    base: &str,
) -> Option<String> {
    v8::tc_scope!(let tc, scope);
    let url_ctor =
        get_prop(tc, global, "URL").and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
    let rv = v8_str(tc, rel);
    let bv = v8_str(tc, base);
    let uo = url_ctor.new_instance(tc, &[rv.into(), bv.into()])?;
    get_prop(tc, uo, "href")
        .and_then(|v| v.to_string(tc))
        .map(|s| s.to_rust_string_lossy(tc))
}

/// Finds the `<iframe name=...>` element registered on this window whose
/// `name` matches a form `target` (the browsing-context name lookup).
pub(super) fn find_named_iframe_element<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    want: &str,
) -> Option<Local<'s, v8::Object>> {
    let doc =
        get_prop(scope, global, "document").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let sel = v8_str(scope, "iframe");
    let frames = call_method(scope, doc, "querySelectorAll", &[sel.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let n = get_prop(scope, frames, "length")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    for i in 0..n {
        let Some(el) = frames
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        if el_get_attr(scope, el, "name").as_deref() == Some(want) {
            return Some(el);
        }
    }
    None
}

// ---------- HTMLFormElement -------------------------------------------------

unsafe extern "C" fn cb_htmlform_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if !args.is_construct_call() {
        svg_throw_type(
            scope,
            "Failed to construct 'HTMLFormElement': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let mint = get_prop(scope, global, "__diting_ctorMint");
    if args.length() >= 2
        && mint.is_some_and(|m| args.get(0).strict_equals(m))
        && args.get(1).is_number()
    {
        let this = args.this();
        super::htmlelem_core_d2::def_own_hidden(scope, this, "_nid", args.get(1));
        return;
    }
    let he_opt =
        read_patch_slot(scope, args.data()).or_else(|| get_prop(scope, global, "HTMLElement"));
    if let Some(he) = he_opt {
        let mut argv = Vec::with_capacity(args.length() as usize);
        for i in 0..args.length() {
            argv.push(args.get(i));
        }
        if let Some(inst) = reflect_construct_val(scope, global, he, &argv, args.new_target()) {
            rv.set(inst);
        }
    }
}

unsafe extern "C" fn cb_form_elements_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let raw_this = super::dispatch::unwrap_platform_proxy(scope, this).unwrap_or(this);
    if let Some(cached) = get_prop(scope, raw_this, "_elementsCol").filter(|v| v.is_object()) {
        rv.set(cached);
        return;
    }
    let global = scope.get_current_context().global(scope);
    let empty = v8::Array::new(scope, 0);
    let kind = v8_str(scope, "controls");
    let spec = v8::Object::new(scope);
    let sk = v8_str(scope, "formElements");
    set_prop(scope, spec, "kind", sk.into());
    if let Some(col) = call_global(
        scope,
        global,
        "__diting_mkCollection",
        &[empty.into(), kind.into(), raw_this.into(), spec.into()],
    ) {
        super::htmlelem_core_d2::def_own_hidden(scope, raw_this, "_elementsCol", col);
        rv.set(col);
    }
}

unsafe extern "C" fn cb_form_length_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if let Some(els) =
        get_prop(scope, args.this(), "elements").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(l) = get_prop(scope, els, "length") {
            rv.set(l);
        }
    }
}

unsafe extern "C" fn cb_form_action_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let action_attr = el_get_attr(scope, args.this(), "action").unwrap_or_default();
    if action_attr.is_empty() {
        let doc_url = get_prop(scope, args.this(), "ownerDocument")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .or_else(|| {
                get_prop(scope, global, "document")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            })
            .and_then(|d| get_prop(scope, d, "URL"))
            .filter(|v| v.is_string() && v.boolean_value(scope))
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        rv.set(v8_str(scope, &doc_url).into());
        return;
    }
    let doc_base = call_global(scope, global, "_docBase", &[])
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let resolved =
        resolve_url_against(scope, global, &action_attr, &doc_base).unwrap_or(action_attr);
    rv.set(v8_str(scope, &resolved).into());
}

unsafe extern "C" fn cb_form_action_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let ak = v8_str(scope, "action");
    let _ = call_method(
        scope,
        args.this(),
        "setAttribute",
        &[ak.into(), args.get(0)],
    );
}

unsafe extern "C" fn cb_form_reset(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    let Some(ev_ctor) =
        get_prop(scope, global, "Event").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let init = v8::Object::new(scope);
    set_bool(scope, init, "bubbles", true);
    set_bool(scope, init, "cancelable", true);
    let tv = v8_str(scope, "reset");
    let Some(ev) = ev_ctor.new_instance(scope, &[tv.into(), init.into()]) else {
        return;
    };
    if let Some(st) = crate::native::event::state_of(scope, ev) {
        let tr = v8::Boolean::new(scope, true);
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
    let vk = v8_str(scope, "value");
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
                        let hs = el_has_attr(scope, o, "selected");
                        set_bool(scope, o, "_selected", hs);
                    }
                }
            }
            let _ = call_global(scope, global, "_mirrorSelectLabel", &[f.into()]);
            continue;
        }
        if tag == "input" {
            let ftype = el_get_attr(scope, f, "type")
                .unwrap_or_default()
                .to_ascii_lowercase();
            if ftype == "checkbox" || ftype == "radio" {
                let hc = el_has_attr(scope, f, "checked");
                set_bool(scope, f, "checked", hc);
                continue;
            }
        }
        if tag == "output" {
            let dv = get_prop(scope, f, "defaultValue")
                .filter(|v| !v.is_null_or_undefined())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            set_bool(scope, f, "_resetOutput", true);
            set_str(scope, f, "defaultValue", &dv);
            continue;
        }
        if f.has(scope, vk.into()).unwrap_or(false) {
            let def_val = if tag == "textarea" {
                get_prop(scope, f, "textContent")
                    .filter(|v| !v.is_null_or_undefined())
                    .and_then(|v| v.to_string(scope))
                    .map(|s| s.to_rust_string_lossy(scope))
                    .unwrap_or_default()
            } else {
                el_get_attr(scope, f, "value").unwrap_or_default()
            };
            set_str(scope, f, "value", &def_val);
        }
    }
}

thread_local! {
    static FORM_PX_ACTIVE: std::cell::RefCell<Vec<i32>> = const { std::cell::RefCell::new(Vec::new()) };
}

struct FormPxGuard(Option<i32>);

impl FormPxGuard {
    fn enter(nid: Option<i32>) -> Option<Self> {
        let id = nid.unwrap_or(-1);
        let already = FORM_PX_ACTIVE.with(|c| {
            let mut v = c.borrow_mut();
            if v.contains(&id) {
                true
            } else {
                v.push(id);
                false
            }
        });
        (!already).then_some(Self(Some(id)))
    }
}

impl Drop for FormPxGuard {
    fn drop(&mut self) {
        if let Some(id) = self.0 {
            FORM_PX_ACTIVE.with(|c| {
                c.borrow_mut().retain(|&x| x != id);
            });
        }
    }
}

use super::v8_util::parse_array_index as parse_form_idx;

fn form_named_lookup<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    target: Local<'_, v8::Object>,
    prop: Local<'_, v8::Value>,
    record_past: bool,
) -> Option<Local<'s, v8::Value>> {
    if let Some(els) =
        get_prop(scope, target, "elements").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(ni) = call_method(scope, els, "namedItem", &[prop])
            .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
        {
            if record_past {
                let map = get_prop(scope, target, "_pastNamesMap")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .unwrap_or_else(|| {
                        let m = v8::Object::new(scope);
                        super::htmlelem_core_d2::def_own_hidden(
                            scope,
                            target,
                            "_pastNamesMap",
                            m.into(),
                        );
                        m
                    });
                let _ = map.set(scope, prop, ni);
            }
            return Some(ni);
        }
    }
    // Check past names map (HTML §4.10.3: if element is still associated with this form).
    if let Some(map) =
        get_prop(scope, target, "_pastNamesMap").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let has_past = prop
            .to_string(scope)
            .and_then(|k| map.has_own_property(scope, k.into()))
            .unwrap_or(false);
        if has_past {
            if let Some(past) = map
                .get(scope, prop)
                .filter(|v| !v.is_null_or_undefined() && v.is_object())
            {
                if let Ok(po) = Local::<v8::Object>::try_from(past) {
                    let fnid = get_prop(scope, target, "_nid").and_then(|x| x.int32_value(scope));
                    let pf = get_prop(scope, po, "form")
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
                    let same = pf.is_some_and(|f| {
                        f.strict_equals(target.into())
                            || (fnid.is_some()
                                && get_prop(scope, f, "_nid").and_then(|x| x.int32_value(scope))
                                    == fnid)
                    });
                    if same {
                        return Some(past);
                    }
                }
            }
        }
    }
    None
}

unsafe extern "C" fn cb_form_px_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Ok(target) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let prop = args.get(1);
    let receiver = args.get(2);
    let global = scope.get_current_context().global(scope);
    if prop.is_string() {
        let ks = prop.to_rust_string_lossy(scope);
        if let Some(idx) = parse_form_idx(&ks) {
            let fnid = get_prop(scope, target, "_nid").and_then(|x| x.int32_value(scope));
            if let Some(_guard) = FormPxGuard::enter(fnid) {
                if let Some(els) = get_prop(scope, target, "elements")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let len = get_prop(scope, els, "length")
                        .and_then(|v| v.uint32_value(scope))
                        .unwrap_or(0);
                    if idx < len {
                        if let Some(el) = els.get_index(scope, idx) {
                            rv.set(el);
                            return;
                        }
                    }
                }
            }
        }
        let has_own = prop
            .to_string(scope)
            .and_then(|k| target.has_own_property(scope, k.into()))
            .unwrap_or(false);
        if !has_own && !ks.starts_with('_') {
            let fnid = get_prop(scope, target, "_nid").and_then(|x| x.int32_value(scope));
            if let Some(_guard) = FormPxGuard::enter(fnid) {
                if let Some(ni) = form_named_lookup(scope, target, prop, true) {
                    rv.set(ni);
                    return;
                }
            }
        }
    }
    if let Some(v) = reflect_get(scope, global, target, prop, receiver) {
        rv.set(v);
        return;
    }
    rv.set_undefined();
}

unsafe extern "C" fn cb_form_px_has(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Ok(target) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let prop = args.get(1);
    if target.has(scope, prop).unwrap_or(false) {
        rv.set_bool(true);
        return;
    }
    if !prop.is_string() {
        rv.set_bool(false);
        return;
    }
    let ks = prop.to_rust_string_lossy(scope);
    let fnid = get_prop(scope, target, "_nid").and_then(|x| x.int32_value(scope));
    let Some(_guard) = FormPxGuard::enter(fnid) else {
        rv.set_bool(false);
        return;
    };
    if let Some(idx) = parse_form_idx(&ks) {
        let len = get_prop(scope, target, "elements")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|els| get_prop(scope, els, "length"))
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0);
        if idx < len {
            rv.set_bool(true);
            return;
        }
    }
    let hit = form_named_lookup(scope, target, prop, false).is_some();
    rv.set_bool(hit);
}

unsafe extern "C" fn cb_form_px_gopd(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Ok(target) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let prop = args.get(1);
    let global = scope.get_current_context().global(scope);
    if prop.is_string() {
        let ks = prop.to_rust_string_lossy(scope);
        let fnid = get_prop(scope, target, "_nid").and_then(|x| x.int32_value(scope));
        if let Some(idx) = parse_form_idx(&ks) {
            if let Some(_guard) = FormPxGuard::enter(fnid) {
                if let Some(els) = get_prop(scope, target, "elements")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let len = get_prop(scope, els, "length")
                        .and_then(|v| v.uint32_value(scope))
                        .unwrap_or(0);
                    if idx < len {
                        if let Some(val) = els.get_index(scope, idx) {
                            let d = v8::Object::new(scope);
                            set_prop(scope, d, "value", val);
                            set_bool(scope, d, "writable", false);
                            set_bool(scope, d, "enumerable", true);
                            set_bool(scope, d, "configurable", true);
                            rv.set(d.into());
                            return;
                        }
                    }
                }
            }
        }
        if let Some(refl) =
            get_prop(scope, global, "Reflect").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if let Some(own) = call_method(
                scope,
                refl,
                "getOwnPropertyDescriptor",
                &[target.into(), prop],
            ) {
                if !own.is_undefined() {
                    rv.set(own);
                    return;
                }
            }
        }
        if !ks.starts_with('_') {
            if let Some(_guard) = FormPxGuard::enter(fnid) {
                if let Some(val) = form_named_lookup(scope, target, prop, false) {
                    let d = v8::Object::new(scope);
                    set_prop(scope, d, "value", val);
                    set_bool(scope, d, "writable", false);
                    set_bool(scope, d, "enumerable", false);
                    set_bool(scope, d, "configurable", true);
                    rv.set(d.into());
                    return;
                }
            }
        }
        rv.set_undefined();
        return;
    }
    if let Some(refl) =
        get_prop(scope, global, "Reflect").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(own) = call_method(
            scope,
            refl,
            "getOwnPropertyDescriptor",
            &[target.into(), prop],
        ) {
            rv.set(own);
        }
    }
}

fn form_is_supported_prop(
    scope: &mut v8::PinScope<'_, '_>,
    target: Local<'_, v8::Object>,
    prop: Local<'_, v8::Value>,
) -> bool {
    if !prop.is_string() {
        return false;
    }
    if prop
        .to_string(scope)
        .and_then(|k| target.has_own_property(scope, k.into()))
        .unwrap_or(false)
    {
        return false;
    }
    let ks = prop.to_rust_string_lossy(scope);
    let fnid = get_prop(scope, target, "_nid").and_then(|x| x.int32_value(scope));
    if let Some(idx) = parse_form_idx(&ks) {
        let len = FormPxGuard::enter(fnid)
            .and_then(|_| get_prop(scope, target, "elements"))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|els| get_prop(scope, els, "length"))
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0);
        return idx < len;
    }
    if !ks.starts_with('_') {
        if let Some(_guard) = FormPxGuard::enter(fnid) {
            return form_named_lookup(scope, target, prop, false).is_some();
        }
    }
    false
}

unsafe extern "C" fn cb_form_px_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Ok(target) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let prop = args.get(1);
    if form_is_supported_prop(scope, target, prop) {
        rv.set_bool(false);
        return;
    }
    let global = scope.get_current_context().global(scope);
    if let Some(refl) =
        get_prop(scope, global, "Reflect").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(r) = call_method(
            scope,
            refl,
            "set",
            &[target.into(), prop, args.get(2), args.get(3)],
        ) {
            rv.set(r);
        }
    }
}

unsafe extern "C" fn cb_form_px_def(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Ok(target) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let prop = args.get(1);
    if form_is_supported_prop(scope, target, prop) {
        rv.set_bool(false);
        return;
    }
    let global = scope.get_current_context().global(scope);
    if let Some(refl) =
        get_prop(scope, global, "Reflect").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(r) = call_method(
            scope,
            refl,
            "defineProperty",
            &[target.into(), prop, args.get(2)],
        ) {
            rv.set(r);
        }
    }
}

unsafe extern "C" fn cb_form_px_del(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Ok(target) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let prop = args.get(1);
    if form_is_supported_prop(scope, target, prop) {
        rv.set_bool(false);
        return;
    }
    let global = scope.get_current_context().global(scope);
    if let Some(refl) =
        get_prop(scope, global, "Reflect").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(r) = call_method(scope, refl, "deleteProperty", &[target.into(), prop]) {
            rv.set(r);
        }
    }
}

fn is_internal_form_own_key(k: &str) -> bool {
    k.starts_with("__diting_")
        || matches!(
            k,
            "_nid"
                | "_elementsCol"
                | "_pastNamesMap"
                | "_classList"
                | "_style"
                | "_styleObj"
                | "_dataset"
                | "_evListeners"
                | "_listeners"
                | "_ownerDoc"
                | "_ownerDocument"
                | "_shadowRoot"
        )
}

unsafe extern "C" fn cb_form_px_ownkeys(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Ok(target) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let out = v8::Array::new(scope, 0);
    let mut n = 0u32;
    let mut seen = std::collections::HashSet::<String>::new();
    let fnid = get_prop(scope, target, "_nid").and_then(|x| x.int32_value(scope));
    if let Some(_guard) = FormPxGuard::enter(fnid) {
        if let Some(els) =
            get_prop(scope, target, "elements").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let len = get_prop(scope, els, "length")
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            for i in 0..len {
                let s = i.to_string();
                if seen.insert(s.clone()) {
                    let sv = v8_str(scope, &s);
                    out.set_index(scope, n, sv.into());
                    n += 1;
                }
            }
            for i in 0..len {
                let Some(el) = els
                    .get_index(scope, i)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                else {
                    continue;
                };
                for attr in ["id", "name"] {
                    if let Some(val) = el_get_attr(scope, el, attr).filter(|s| !s.is_empty()) {
                        if !val.starts_with('_') && seen.insert(val.clone()) {
                            let sv = v8_str(scope, &val);
                            out.set_index(scope, n, sv.into());
                            n += 1;
                        }
                    }
                }
            }
        }
        if let Some(map) = get_prop(scope, target, "_pastNamesMap")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if let Some(mkeys) = map.get_own_property_names(scope, Default::default()) {
                for i in 0..mkeys.length() {
                    let Some(k) = mkeys.get_index(scope, i) else {
                        continue;
                    };
                    let ks = k.to_rust_string_lossy(scope);
                    if ks.is_empty() || ks.starts_with('_') || seen.contains(&ks) {
                        continue;
                    }
                    if form_named_lookup(scope, target, k, false).is_some() && seen.insert(ks) {
                        out.set_index(scope, n, k);
                        n += 1;
                    }
                }
            }
        }
    }
    let extensible = get_prop(scope, global, "Object")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|obj| call_method(scope, obj, "isExtensible", &[target.into()]))
        .map(|v| v.boolean_value(scope))
        .unwrap_or(true);
    if let Some(refl) =
        get_prop(scope, global, "Reflect").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(own) = call_method(scope, refl, "ownKeys", &[target.into()])
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        {
            for i in 0..own.length() {
                let Some(k) = own.get_index(scope, i) else {
                    continue;
                };
                if k.is_string() {
                    let ks = k.to_rust_string_lossy(scope);
                    if extensible && is_internal_form_own_key(&ks) {
                        let is_cfg = call_method(
                            scope,
                            refl,
                            "getOwnPropertyDescriptor",
                            &[target.into(), k],
                        )
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        .and_then(|d| get_prop(scope, d, "configurable"))
                        .map(|v| v.boolean_value(scope))
                        .unwrap_or(false);
                        if is_cfg {
                            continue;
                        }
                    }
                    if !seen.insert(ks) {
                        continue;
                    }
                }
                out.set_index(scope, n, k);
                n += 1;
            }
        }
    }
    rv.set(out.into());
}

// ---------- Installer -------------------------------------------------------

pub(crate) fn install_form_and_iframe(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    if let Some((he_ctor, _he_proto)) = svg_proto(scope, global, "HTMLElement") {
        let he_slot = alloc_patch_slot(scope, global, he_ctor.into());
        if let Some((fc, fp)) = build_elem_sub_ctor(
            scope,
            global,
            "HTMLFormElement",
            he_ctor,
            cb_htmlform_ctor,
            Some(he_slot),
        ) {
            set_prop(scope, global, "HTMLFormElement", fc.into());
            svg_dacc(scope, fp, "elements", cb_form_elements_get, None, None);
            svg_dacc(scope, fp, "length", cb_form_length_get, None, None);
            svg_dacc(
                scope,
                fp,
                "action",
                cb_form_action_get,
                Some(cb_form_action_set),
                None,
            );
            svg_dmth(scope, fp, "submit", 0, cb_form_submit, None);
            svg_dmth(scope, fp, "requestSubmit", 0, cb_form_request_submit, None);
            svg_dmth(scope, fp, "reset", 0, cb_form_reset, None);
        }
    }

    let form_px = v8::Object::new(scope);
    if let Some(gf) = make_native_fn(scope, cb_form_px_get, "get", 3, None) {
        set_prop(scope, form_px, "get", gf.into());
    }
    if let Some(hf) = make_native_fn(scope, cb_form_px_has, "has", 2, None) {
        set_prop(scope, form_px, "has", hf.into());
    }
    if let Some(df) = make_native_fn(scope, cb_form_px_gopd, "getOwnPropertyDescriptor", 2, None) {
        set_prop(scope, form_px, "getOwnPropertyDescriptor", df.into());
    }
    if let Some(dlf) = make_native_fn(scope, cb_form_px_del, "deleteProperty", 2, None) {
        set_prop(scope, form_px, "deleteProperty", dlf.into());
    }
    if let Some(sf) = make_native_fn(scope, cb_form_px_set, "set", 4, None) {
        set_prop(scope, form_px, "set", sf.into());
    }
    if let Some(dpf) = make_native_fn(scope, cb_form_px_def, "defineProperty", 3, None) {
        set_prop(scope, form_px, "defineProperty", dpf.into());
    }
    if let Some(okf) = make_native_fn(scope, cb_form_px_ownkeys, "ownKeys", 1, None) {
        set_prop(scope, form_px, "ownKeys", okf.into());
    }
    super::dispatch::mark_platform_proxy_handler(scope, form_px);
    install_hidden_val(scope, global, "_formNamedProxy", form_px.into());
    push_hide_list(scope, global, "_formNamedProxy");

    install_iframe(scope, global);
}
