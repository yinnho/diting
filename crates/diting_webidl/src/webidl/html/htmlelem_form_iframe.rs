//! Native `HTMLFormElement` (`_navigateFormSubmit`, `submit`,
//! `requestSubmit`, `reset`, `_formNamedProxy`) and `HTMLIFrameElement`
//! (`_loadIframeSrc` / `__diting_loadIframeSrc`, `src`, `srcdoc`,
//! `contentDocument`, `contentWindow`).
//!
//! Replaces lines 242–592 of `htmlelem.js`.

pub(crate) mod extra;

use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{priv_call, priv_get_bool};
use v8::Local;

use super::html_form_submit::{cb_form_planned_nav, cb_form_request_submit, cb_form_submit};
use super::htmlelem_core::{build_elem_sub_ctor, push_hide_list, reflect_construct_val};
use super::htmlelem_iframe::{
    cb_iframe_content_doc_get, cb_iframe_content_win_get, cb_iframe_fetch_err, cb_iframe_fetch_ok,
    cb_iframe_fetch_start, cb_iframe_src_set, cb_iframe_srcdoc_get, cb_iframe_srcdoc_set,
    cb_load_iframe_src_fn, install_iframe,
};
use crate::webidl::crypto::crypto_keys::{set_bool, set_str};
use crate::webidl::dom::dom_shims_core::install_hidden_val;
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::{alloc_patch_slot, make_native_fn, read_patch_slot};
use crate::webidl::svg::svg_lists::reflect_get;
use crate::webidl::svg::svg_values::{
    el_get_attr, el_has_attr, svg_dacc, svg_dmth, svg_proto, svg_throw_type,
};

crate::webidl::core::v8_util::ext_refs!(=>
    cb_htmlform_ctor, cb_form_elements_get, cb_form_length_get, cb_form_action_get,
    cb_form_action_set, cb_form_submit, cb_form_request_submit, cb_form_reset, cb_form_px_get,
    cb_form_px_has, cb_form_px_gopd, cb_form_px_del, cb_form_px_set, cb_form_px_def,
    cb_load_iframe_src_fn, cb_iframe_fetch_start, cb_iframe_fetch_ok, cb_iframe_fetch_err,
    cb_iframe_src_set, cb_iframe_srcdoc_get, cb_iframe_srcdoc_set, cb_iframe_content_doc_get,
    cb_iframe_content_win_get, cb_form_planned_nav, cb_form_px_ownkeys,
);
pub(crate) const EXTRA_REFS: &[crate::webidl::finalize::finalize_window::RawCb] =
    extra::EXTERNAL_REFS;

pub(crate) fn in_iframe_doc(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> bool {
    let mut cur: Option<Local<v8::Value>> = Some(el.into());
    for _ in 0..512 {
        let Some(cv) = cur.filter(|v| !v.is_null_or_undefined()) else {
            return false;
        };
        let Some(co) = crate::webidl::core::v8_util::as_obj(cv) else {
            return false;
        };
        if crate::webidl::core::v8_util::prop_bool(scope, co, "_isIframeDocRoot") {
            return true;
        }
        cur = get_prop(scope, co, "parentNode");
    }
    false
}

pub(crate) fn collect_form_associated_controls<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    form: Local<'_, v8::Object>,
    selector: &str,
) -> Local<'s, v8::Array> {
    let form = crate::webidl::core::dispatch::unwrap_platform_proxy(scope, form).unwrap_or(form);
    let form_nid = crate::dom_wrapper::dom_node_nid(scope, form);
    // Guard against re-entrant `_formNamedProxy` lookups on this form while
    // collecting its associated controls (e.g. `ShadowRoot.getElementById` or
    // custom element getters touching the form wrapper during traversal).
    let _px_guard = FormPxGuard::enter(form_nid);
    let root = call_method(scope, form, "getRootNode", &[])
        .and_then(as_obj)
        .map(|r| crate::webidl::core::dispatch::unwrap_platform_proxy(scope, r).unwrap_or(r))
        .filter(|r| get_prop(scope, *r, "querySelectorAll").is_some_and(|v| v.is_function()))
        .unwrap_or(form);
    let has_face = selector != "img" && priv_get_bool(scope, global, b"diting#g:faceEver");
    let qsel = v8_str(scope, if has_face { "*" } else { selector });
    let match_sel = has_face.then(|| v8_str(scope, selector));
    let out = v8::Array::new(scope, 0);
    let Some(cands) = call_method(scope, root, "querySelectorAll", &[qsel.into()]).and_then(as_obj)
    else {
        return out;
    };
    let len = prop_u32(scope, cands, "length").unwrap_or(0);
    let mut out_i = 0u32;
    for i in 0..len {
        let Some(ctrl) = idx_obj(scope, cands, i) else {
            continue;
        };
        if let Some(ms) = match_sel {
            let is_fa = crate::webidl::window::face::is_face(scope, ctrl);
            if !is_fa
                && !call_method(scope, ctrl, "matches", &[ms.into()])
                    .is_some_and(|v| v.boolean_value(scope))
            {
                continue;
            }
        }
        // HTML §4.10.3: <input type=image> is excluded from form.elements.
        if prop_str_lossy(scope, ctrl, "localName").as_deref() == Some("input")
            && el_get_attr(scope, ctrl, "type").is_some_and(|t| t.eq_ignore_ascii_case("image"))
        {
            continue;
        }
        let owner = super::html_input_sanitize::resolve_control_form_owner(scope, global, ctrl);
        let matches_form = if owner.strict_equals(form.into()) {
            true
        } else if let (Some(fnid), Ok(owner_obj)) = (form_nid, Local::<v8::Object>::try_from(owner))
        {
            crate::dom_wrapper::dom_node_nid(scope, owner_obj) == Some(fnid)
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

pub(crate) fn resolve_url_against(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    rel: &str,
    base: &str,
) -> Option<String> {
    v8::tc_scope!(let tc, scope);
    let url_ctor = prop_fn(tc, global, "URL")?;
    let rv = v8_str(tc, rel);
    let bv = v8_str(tc, base);
    let uo = url_ctor.new_instance(tc, &[rv.into(), bv.into()])?;
    prop_to_str(tc, uo, "href")
}

/// Finds the `<iframe name=...>` element registered on this window whose
/// `name` matches a form `target` (the browsing-context name lookup).
pub(crate) fn find_named_iframe_element<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    want: &str,
) -> Option<Local<'s, v8::Object>> {
    let doc = prop_obj(scope, global, "document")?;
    let sel = v8_str(scope, "iframe");
    let frames = call_method(scope, doc, "querySelectorAll", &[sel.into()]).and_then(as_obj)?;
    let n = prop_u32(scope, frames, "length").unwrap_or(0);
    for i in 0..n {
        let Some(el) = idx_obj(scope, frames, i) else {
            continue;
        };
        if el_get_attr(scope, el, "name").as_deref() == Some(want) {
            return Some(el);
        }
    }
    None
}

// ---------- HTMLFormElement -------------------------------------------------

webidl_cb!(fn cb_htmlform_ctor(scope, args, mut rv) {
    if !args.is_construct_call() {
        svg_throw_type(
            scope,
            "Failed to construct 'HTMLFormElement': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let he_opt =
        read_patch_slot(scope, args.data()).or_else(|| get_prop(scope, global, "HTMLElement"));
    if let Some(he) = he_opt {
        let mut argv = Vec::with_capacity(args.length() as usize);
        for i in 0..args.length() {
            argv.push(args.get(i));
        }
        rv_opt(&mut rv, reflect_construct_val(scope, global, he, &argv, args.new_target()));
    }
});

webidl_cb!(fn cb_form_elements_get(scope, args, mut rv) {
    let this = args.this();
    let raw_this = crate::webidl::core::dispatch::unwrap_platform_proxy(scope, this).unwrap_or(this);
    if let Some(cached) = get_prop(scope, raw_this, "_elementsCol").filter(|v| v.is_object()) {
        rv.set(cached);
        return;
    }
    let global = scope.get_current_context().global(scope);
    let empty = v8::Array::new(scope, 0);
    let kind = v8_str(scope, "controls");
    let spec = v8::Object::new(scope);
    set_prop_str(scope, spec, "kind", "formElements");
    if let Some(col) = priv_call(
        scope,
        global,
        b"diting#g:mkCollection",
        &[empty.into(), kind.into(), raw_this.into(), spec.into()],
    ) {
        super::htmlelem_core::def_own_hidden(scope, raw_this, "_elementsCol", col);
        rv.set(col);
    }
});

webidl_cb!(fn cb_form_length_get(scope, args, mut rv) {
    if let Some(els) = prop_obj(scope, args.this(), "elements") {
        rv_opt(&mut rv, get_prop(scope, els, "length"));
    }
});

webidl_cb!(fn cb_form_action_get(scope, global, args, mut rv) {
    let action_attr = el_get_attr(scope, args.this(), "action").unwrap_or_default();
    if action_attr.is_empty() {
        let doc_url = prop_obj(scope, args.this(), "ownerDocument")
            .or_else(|| prop_obj(scope, global, "document"))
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
});

webidl_cb!(fn cb_form_action_set(scope, args) {
    let ak = v8_str(scope, "action");
    let _ = call_method(
        scope,
        args.this(),
        "setAttribute",
        &[ak.into(), args.get(0)],
    );
});

webidl_cb!(fn cb_form_reset(scope, args) -> Option<()> {
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    let ev_ctor = prop_fn(scope, global, "Event")?;
    let init = v8::Object::new(scope);
    set_bool(scope, init, "bubbles", true);
    set_bool(scope, init, "cancelable", true);
    let tv = v8_str(scope, "reset");
    let ev = ev_ctor.new_instance(scope, &[tv.into(), init.into()])?;
    if let Some(st) = crate::native::event::state_of(scope, ev) {
        let tr = v8::Boolean::new(scope, true);
        st.set_index(scope, crate::native::event::S_TRUSTED, tr.into());
    }
    let ok = call_method(scope, this, "dispatchEvent", &[ev.into()])
        .map(|v| v.boolean_value(scope))
        .unwrap_or(true);
    if !ok {
        return None;
    }
    let els = prop_obj(scope, this, "elements")?;
    let len = prop_u32(scope, els, "length").unwrap_or(0);
    let vk = v8_str(scope, "value");
    for i in 0..len {
        let Some(f) = idx_obj(scope, els, i) else {
            continue;
        };
        if crate::webidl::window::face::is_face(scope, f) {
            if get_prop(scope, f, "formResetCallback").is_some_and(|v| v.is_function()) {
                v8::tc_scope!(let tc, scope);
                let _ = call_method(tc, f, "formResetCallback", &[]);
                if tc.has_caught() {
                    tc.reset();
                }
            }
            continue;
        }
        let tag = prop_to_str(scope, f, "localName").unwrap_or_default();
        if tag == "select" {
            if let Some(opts) = prop_obj(scope, f, "options") {
                let olen = prop_u32(scope, opts, "length").unwrap_or(0);
                for j in 0..olen {
                    if let Some(o) = idx_obj(scope, opts, j) {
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
});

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

use crate::webidl::core::v8_util::{
    as_arr, as_obj, idx_obj, parse_array_index as parse_form_idx, prop_fn, prop_obj,
    prop_str_lossy, prop_to_str, prop_u32, set_prop_str, webidl_cb,
};

fn form_named_lookup<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    target: Local<'_, v8::Object>,
    prop: Local<'_, v8::Value>,
    record_past: bool,
) -> Option<Local<'s, v8::Value>> {
    if let Some(els) = prop_obj(scope, target, "elements") {
        if let Some(ni) = call_method(scope, els, "namedItem", &[prop])
            .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
        {
            if record_past {
                let map = prop_obj(scope, target, "_pastNamesMap").unwrap_or_else(|| {
                    let m = v8::Object::new(scope);
                    super::htmlelem_core::def_own_hidden(scope, target, "_pastNamesMap", m.into());
                    m
                });
                let _ = map.set(scope, prop, ni);
            }
            return Some(ni);
        }
    }
    // HTML §4.10.3: `<img>` elements associated with the form are also exposed
    // by `id` or `name` via the form's named property getter.
    if let Some(ks) = prop
        .is_string()
        .then(|| prop.to_rust_string_lossy(scope))
        .filter(|s| !s.is_empty())
    {
        let global = scope.get_current_context().global(scope);
        let imgs: Local<v8::Object> =
            collect_form_associated_controls(scope, global, target, "img").into();
        let ilen = prop_u32(scope, imgs, "length").unwrap_or(0);
        for i in 0..ilen {
            if let Some(img) = idx_obj(scope, imgs, i) {
                let matched = el_get_attr(scope, img, "id").as_deref() == Some(ks.as_str())
                    || el_get_attr(scope, img, "name").as_deref() == Some(ks.as_str());
                if matched {
                    if record_past {
                        let map = prop_obj(scope, target, "_pastNamesMap").unwrap_or_else(|| {
                            let m = v8::Object::new(scope);
                            super::htmlelem_core::def_own_hidden(
                                scope,
                                target,
                                "_pastNamesMap",
                                m.into(),
                            );
                            m
                        });
                        let _ = map.set(scope, prop, img.into());
                    }
                    return Some(img.into());
                }
            }
        }
    }
    // Check past names map (HTML §4.10.3: if element is still associated with this form).
    if let Some(map) = prop_obj(scope, target, "_pastNamesMap") {
        let has_past = prop
            .to_string(scope)
            .and_then(|k| map.has_own_property(scope, k.into()))
            .unwrap_or(false);
        if has_past {
            if let Some(past) = map
                .get(scope, prop)
                .filter(|v| !v.is_null_or_undefined() && v.is_object())
            {
                if let Some(po) = as_obj(past) {
                    let fnid = crate::dom_wrapper::dom_node_nid(scope, target);
                    let pf = prop_obj(scope, po, "form");
                    let same = pf.is_some_and(|f| {
                        f.strict_equals(target.into())
                            || (fnid.is_some()
                                && crate::dom_wrapper::dom_node_nid(scope, f) == fnid)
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

webidl_cb!(fn cb_form_px_get(scope, args, mut rv) -> Option<()> {
    let target = as_obj(args.get(0))?;
    let prop = args.get(1);
    let receiver = args.get(2);
    let global = scope.get_current_context().global(scope);
    if prop.is_string() {
        let ks = prop.to_rust_string_lossy(scope);
        if let Some(idx) = parse_form_idx(&ks) {
            let fnid = crate::dom_wrapper::dom_node_nid(scope, target);
            if let Some(_guard) = FormPxGuard::enter(fnid) {
                if let Some(els) = prop_obj(scope, target, "elements") {
                    let len = prop_u32(scope, els, "length").unwrap_or(0);
                    if idx < len {
                        if let Some(el) = els.get_index(scope, idx) {
                            rv.set(el);
                            return None;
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
            let fnid = crate::dom_wrapper::dom_node_nid(scope, target);
            if let Some(_guard) = FormPxGuard::enter(fnid) {
                if let Some(ni) = form_named_lookup(scope, target, prop, true) {
                    rv.set(ni);
                    return None;
                }
            }
        }
    }
    if let Some(v) = reflect_get(scope, global, target, prop, receiver) {
        rv.set(v);
        return None;
    }
    rv.set_undefined();
});

webidl_cb!(fn cb_form_px_has(scope, args, mut rv) -> Option<()> {
    let target = as_obj(args.get(0))?;
    let prop = args.get(1);
    if target.has(scope, prop).unwrap_or(false) {
        rv.set_bool(true);
        return None;
    }
    if !prop.is_string() {
        rv.set_bool(false);
        return None;
    }
    let ks = prop.to_rust_string_lossy(scope);
    let fnid = crate::dom_wrapper::dom_node_nid(scope, target);
    let Some(_guard) = FormPxGuard::enter(fnid) else {
        rv.set_bool(false);
        return None;
    };
    if let Some(idx) = parse_form_idx(&ks) {
        let len = prop_obj(scope, target, "elements")
            .and_then(|els| get_prop(scope, els, "length"))
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0);
        if idx < len {
            rv.set_bool(true);
            return None;
        }
    }
    let hit = form_named_lookup(scope, target, prop, false).is_some();
    rv.set_bool(hit);
});

webidl_cb!(fn cb_form_px_gopd(scope, args, mut rv) -> Option<()> {
    let target = as_obj(args.get(0))?;
    let prop = args.get(1);
    let global = scope.get_current_context().global(scope);
    if prop.is_string() {
        let ks = prop.to_rust_string_lossy(scope);
        let fnid = crate::dom_wrapper::dom_node_nid(scope, target);
        if let Some(idx) = parse_form_idx(&ks) {
            if let Some(_guard) = FormPxGuard::enter(fnid) {
                if let Some(els) = prop_obj(scope, target, "elements") {
                    let len = prop_u32(scope, els, "length").unwrap_or(0);
                    if idx < len {
                        if let Some(val) = els.get_index(scope, idx) {
                            let d = v8::Object::new(scope);
                            set_prop(scope, d, "value", val);
                            set_bool(scope, d, "writable", false);
                            set_bool(scope, d, "enumerable", true);
                            set_bool(scope, d, "configurable", true);
                            rv.set(d.into());
                            return None;
                        }
                    }
                }
            }
        }
        if let Some(refl) = prop_obj(scope, global, "Reflect") {
            if let Some(own) = call_method(
                scope,
                refl,
                "getOwnPropertyDescriptor",
                &[target.into(), prop],
            ) {
                if !own.is_undefined() {
                    rv.set(own);
                    return None;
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
                    return None;
                }
            }
        }
        rv.set_undefined();
        return None;
    }
    if let Some(refl) = prop_obj(scope, global, "Reflect") {
        if let Some(own) = call_method(
            scope,
            refl,
            "getOwnPropertyDescriptor",
            &[target.into(), prop],
        ) {
            rv.set(own);
        }
    }
});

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
    let fnid = crate::dom_wrapper::dom_node_nid(scope, target);
    if let Some(idx) = parse_form_idx(&ks) {
        let len = FormPxGuard::enter(fnid)
            .and_then(|_| get_prop(scope, target, "elements"))
            .and_then(as_obj)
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

webidl_cb!(fn cb_form_px_set(scope, args, mut rv) -> Option<()> {
    let target = as_obj(args.get(0))?;
    let prop = args.get(1);
    if form_is_supported_prop(scope, target, prop) {
        rv.set_bool(false);
        return None;
    }
    let global = scope.get_current_context().global(scope);
    if let Some(refl) = prop_obj(scope, global, "Reflect") {
        if let Some(r) = call_method(
            scope,
            refl,
            "set",
            &[target.into(), prop, args.get(2), args.get(3)],
        ) {
            rv.set(r);
        }
    }
});

webidl_cb!(fn cb_form_px_def(scope, args, mut rv) -> Option<()> {
    let target = as_obj(args.get(0))?;
    let prop = args.get(1);
    if form_is_supported_prop(scope, target, prop) {
        rv.set_bool(false);
        return None;
    }
    let global = scope.get_current_context().global(scope);
    if let Some(refl) = prop_obj(scope, global, "Reflect") {
        if let Some(r) = call_method(
            scope,
            refl,
            "defineProperty",
            &[target.into(), prop, args.get(2)],
        ) {
            rv.set(r);
        }
    }
});

webidl_cb!(fn cb_form_px_del(scope, args, mut rv) -> Option<()> {
    let target = as_obj(args.get(0))?;
    let prop = args.get(1);
    if form_is_supported_prop(scope, target, prop) {
        rv.set_bool(false);
        return None;
    }
    let global = scope.get_current_context().global(scope);
    if let Some(refl) = prop_obj(scope, global, "Reflect") {
        rv_opt(&mut rv, call_method(scope, refl, "deleteProperty", &[target.into(), prop]));
    }
});

fn is_internal_form_own_key(k: &str) -> bool {
    k.starts_with("__diting_")
        || matches!(
            k,
            "_elementsCol"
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

webidl_cb!(fn cb_form_px_ownkeys(scope, args, mut rv) -> Option<()> {
    let target = as_obj(args.get(0))?;
    let global = scope.get_current_context().global(scope);
    let out = v8::Array::new(scope, 0);
    let mut n = 0u32;
    let mut seen = std::collections::HashSet::<String>::new();
    let fnid = crate::dom_wrapper::dom_node_nid(scope, target);
    if let Some(_guard) = FormPxGuard::enter(fnid) {
        if let Some(els) = prop_obj(scope, target, "elements") {
            let len = prop_u32(scope, els, "length").unwrap_or(0);
            for i in 0..len {
                let s = i.to_string();
                if seen.insert(s.clone()) {
                    let sv = v8_str(scope, &s);
                    out.set_index(scope, n, sv.into());
                    n += 1;
                }
            }
            for i in 0..len {
                let Some(el) = idx_obj(scope, els, i) else {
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
        if let Some(map) = prop_obj(scope, target, "_pastNamesMap") {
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
    let extensible = prop_obj(scope, global, "Object")
        .and_then(|obj| call_method(scope, obj, "isExtensible", &[target.into()]))
        .map(|v| v.boolean_value(scope))
        .unwrap_or(true);
    if let Some(refl) = prop_obj(scope, global, "Reflect") {
        if let Some(own) = call_method(scope, refl, "ownKeys", &[target.into()]).and_then(as_arr) {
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
                        .and_then(as_obj)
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
});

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
    crate::webidl::core::dispatch::mark_platform_proxy_handler(scope, form_px);
    install_hidden_val(scope, global, "_formNamedProxy", form_px.into());
    push_hide_list(scope, global, "_formNamedProxy");

    install_iframe(scope, global);
}
