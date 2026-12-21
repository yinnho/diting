//! ElementInternals (incl. 52-member ARIAMixin) and media late patches.
//!
//! Replaces:
//! - `element_internals.js`
//! - `media_late.js`

use crate::webidl::core::v8_helpers::rv_opt;
use v8::{self, Local, Name};

use crate::webidl::core::convert::{new_dom_exception, throw_type_error};
use crate::webidl::fetch::blob_form::{
    call_global, call_method, def_named_accessor, get_prop, has_symbol_iterator, set_prop, v8_str,
};
use crate::webidl::finalize::finalize_core::obj_helpers;
use crate::webidl::finalize::finalize_window::{make_native_fn, RawCb};
use crate::webidl::html::htmlelement_api::get_own_desc;
use crate::webidl::window::tail_chrome157::make_ctor;
use crate::webidl::window::tail_dom_canvas::{
    alloc_patch_slot, define_accessor, define_method_on, proto_of, read_patch_slot,
};

crate::webidl::core::v8_util::ext_refs!(=>
    cb_ei_ctor, cb_ei_set_form_value, cb_ei_set_validity, cb_ei_check_validity,
    cb_ei_validity_get, cb_ei_validation_message_get, cb_ei_will_validate_get, cb_ei_form_get,
    cb_ei_labels_get, cb_ei_shadow_root_get, cb_ei_states_get, cb_ei_aria_str_get,
    cb_ei_aria_str_set, cb_ei_aria_ref_get, cb_ei_aria_ref_set, cb_mr_is_type_supported,
    cb_doc_exit_pip, cb_media_src_set, cb_media_loading_get, cb_media_loading_set,
);

use crate::webidl::core::v8_util::{
    as_fn, as_obj, mark_native_val as mark_native, priv_get_obj, priv_set, prop_bool, prop_fn,
    prop_obj, prop_to_str, prop_u32, set_prop_bool, webidl_cb,
};

const PRIV_ELEM_INTERNALS: &[u8] = b"diting#elem_internals";

// ============================================================================
// 1. element_internals.js
// ============================================================================

#[rustfmt::skip]
const ARIA_STR_NAMES: &[&str] = &[
    "role", "ariaAtomic", "ariaAutoComplete", "ariaBrailleLabel", "ariaBrailleRoleDescription",
    "ariaBusy", "ariaChecked", "ariaColCount", "ariaColIndex", "ariaColIndexText",
    "ariaColSpan", "ariaCurrent", "ariaDescription", "ariaDisabled", "ariaExpanded",
    "ariaHasPopup", "ariaHidden", "ariaInvalid", "ariaKeyShortcuts", "ariaLabel", "ariaLevel",
    "ariaLive", "ariaModal", "ariaMultiLine", "ariaMultiSelectable", "ariaOrientation",
    "ariaPlaceholder", "ariaPosInSet", "ariaPressed", "ariaReadOnly", "ariaRelevant",
    "ariaRequired", "ariaRoleDescription", "ariaRowCount", "ariaRowIndex", "ariaRowIndexText",
    "ariaRowSpan", "ariaSelected", "ariaSetSize", "ariaSort", "ariaValueMax", "ariaValueMin",
    "ariaValueNow", "ariaValueText",
];

const ARIA_REF_NAMES: &[&str] = &[
    "ariaActiveDescendantElement",
    "ariaControlsElements",
    "ariaDescribedByElements",
    "ariaDetailsElements",
    "ariaErrorMessageElements",
    "ariaFlowToElements",
    "ariaLabelledByElements",
    "ariaActionsElements",
];

fn ei_state<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    _global: Local<'_, v8::Object>,
    _wm_slot: i32,
    this: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    priv_get_obj(scope, this, PRIV_ELEM_INTERNALS)
}

webidl_cb!(fn cb_ei_ctor(scope, args, mut rv) {
    if !args.is_construct_call() {
        throw_type_error(
            scope,
            "Class constructor ElementInternals cannot be invoked without 'new'",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let st = v8::Object::new(scope);
    let tv = v8::Boolean::new(scope, true);
    let flags = v8::Object::new(scope);
    let empty = v8_str(scope, "");
    let nv = v8::null(scope);
    let states_set = v8::Set::new(scope);
    let states: Local<v8::Value> = prop_obj(scope, global, "CustomStateSet")
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(as_obj)
        .map(|proto| {
            let o = v8::Object::with_prototype_and_properties(scope, proto.into(), &[], &[]);
            crate::webidl::html::htmlelem_core::def_own_hidden(scope, o, "_set", states_set.into());
            crate::webidl::html::htmlelem_core::def_own_hidden(scope, o, "_el", args.get(0));
            o.into()
        })
        .unwrap_or_else(|| states_set.into());
    set_prop(scope, st, "_el", args.get(0));
    set_prop(scope, st, "_valid", tv.into());
    set_prop(scope, st, "_flags", flags.into());
    set_prop(scope, st, "_message", empty.into());
    set_prop(scope, st, "_value", nv.into());
    set_prop(scope, st, "_states", states);
    if let Some(el) = as_obj(args.get(0)) {
        crate::webidl::html::htmlelem_core::def_own_hidden(scope, el, "_internals", this.into());
    }
    priv_set(scope, this, PRIV_ELEM_INTERNALS, st.into());
    rv.set(this.into());
});

webidl_cb!(fn cb_ei_set_form_value(scope, global, args) {
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    if let Some(st) = ei_state(scope, global, wm_slot, args.this()) {
        let val = args.get(0);
        set_prop(scope, st, "_value", val);
        if let Some(el) = prop_obj(scope, st, "_el") {
            let nul = v8::null(scope);
            let fd_entries =
                as_obj(val).and_then(|o| crate::webidl::fetch::form_data::form_data_entries_v8(scope, o));
            if let Some(entries) = fd_entries {
                let snap = v8::Array::new(scope, entries.len() as i32);
                for (i, (k_s, v_val)) in entries.into_iter().enumerate() {
                    let k_v: Local<v8::Value> = v8_str(scope, &k_s).into();
                    let pair = v8::Array::new_with_elements(scope, &[k_v, v_val]);
                    snap.set_index(scope, i as u32, pair.into());
                }
                crate::webidl::html::htmlelem_core::def_own_hidden(scope, el, "_faceFdEntries", snap.into());
                crate::webidl::html::htmlelem_core::def_own_hidden(scope, el, "_faceVal", nul.into());
            } else {
                crate::webidl::html::htmlelem_core::def_own_hidden(scope, el, "_faceFdEntries", nul.into());
                let store_v: Local<v8::Value> = if val.is_null_or_undefined() {
                    nul.into()
                } else {
                    val
                };
                crate::webidl::html::htmlelem_core::def_own_hidden(scope, el, "_faceVal", store_v);
            }
        }
    }
});

webidl_cb!(fn cb_ei_set_validity(scope, global, args) -> Option<()> {
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    let st = ei_state(scope, global, wm_slot, args.this())?;
    let flags_arg = args.get(0);
    let flags = if flags_arg.boolean_value(scope) {
        flags_arg
            .to_object(scope)
            .unwrap_or_else(|| v8::Object::new(scope))
    } else {
        v8::Object::new(scope)
    };
    let mut bad = false;
    if let Some(keys) = flags.get_own_property_names(scope, v8::GetPropertyNamesArgs::default()) {
        for i in 0..keys.length() {
            if let Some(k) = keys.get_index(scope, i) {
                let ks = k
                    .to_string(scope)
                    .map(|s| s.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                if ks != "valid" {
                    if let Some(v) = flags.get(scope, k) {
                        if v.boolean_value(scope) {
                            bad = true;
                            break;
                        }
                    }
                }
            }
        }
    }
    let msg_arg = args.get(1);
    let msg_empty = msg_arg.is_null_or_undefined()
        || (msg_arg.is_string() && msg_arg.to_string(scope).is_some_and(|s| s.length() == 0));
    if bad && msg_empty {
        throw_type_error(
            scope,
            "Failed to execute 'setValidity' on 'ElementInternals': The second argument should not be empty if one or more flags in the first argument are true.",
        );
        return None;
    }
    set_prop(scope, st, "_flags", flags.into());
    set_prop_bool(scope, st, "_valid", !bad);
    let msg_v: Local<'_, v8::Value> = if bad {
        {
            let s = msg_arg.to_string(scope)?;
            s.into()
        }
    } else {
        v8_str(scope, "").into()
    };
    set_prop(scope, st, "_message", msg_v);
    if let Some(el) = prop_obj(scope, st, "_el") {
        let inv = v8::Boolean::new(scope, bad);
        crate::webidl::html::htmlelem_core::def_own_hidden(scope, el, "_faceInvalid", inv.into());
        crate::webidl::window::face::dom_cmd_nid(
            scope,
            global,
            el,
            "ce_validity_mark",
            if bad { "1" } else { "0" },
        );
    }
});

webidl_cb!(fn cb_ei_check_validity(scope, global, args, mut rv) {
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(st) = ei_state(scope, global, wm_slot, args.this()) else {
        rv.set_bool(true);
        return;
    };
    let valid = get_prop(scope, st, "_valid").is_none_or(|v| v.boolean_value(scope));
    if let Some(el) = prop_obj(scope, st, "_el") {
        if !crate::webidl::window::face::face_will_validate(scope, el) || valid {
            rv.set_bool(true);
            return;
        }
        if let Some(ev_ctor) = prop_fn(scope, global, "Event") {
            let ty = v8_str(scope, "invalid");
            let init = v8::Object::new(scope);
            let fl = v8::Boolean::new(scope, false);
            let tr = v8::Boolean::new(scope, true);
            set_prop(scope, init, "bubbles", fl.into());
            set_prop(scope, init, "cancelable", tr.into());
            if let Some(ev) = ev_ctor.new_instance(scope, &[ty.into(), init.into()]) {
                let _ = call_method(scope, el, "dispatchEvent", &[ev.into()]);
            }
        }
        rv.set_bool(false);
        return;
    }
    rv.set_bool(valid);
});

webidl_cb!(fn cb_ei_validity_get(scope, global, args, mut rv) {
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    let st = ei_state(scope, global, wm_slot, args.this());
    let f_obj = st
        .and_then(|s| get_prop(scope, s, "_flags"))
        .and_then(as_obj);
    let out = v8::Object::new(scope);
    let valid = st
        .and_then(|s| get_prop(scope, s, "_valid"))
        .unwrap_or_else(|| v8::Boolean::new(scope, true).into());
    set_prop(scope, out, "valid", valid);
    for key in [
        "valueMissing",
        "typeMismatch",
        "patternMismatch",
        "tooLong",
        "tooShort",
        "rangeUnderflow",
        "rangeOverflow",
        "stepMismatch",
        "badInput",
        "customError",
    ] {
        let b = f_obj
            .and_then(|f| get_prop(scope, f, key))
            .is_some_and(|v| v.boolean_value(scope));
        set_prop_bool(scope, out, key, b);
    }
    rv.set(out.into());
});

webidl_cb!(fn cb_ei_validation_message_get(scope, global, args, mut rv) {
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    let v = ei_state(scope, global, wm_slot, args.this())
        .and_then(|st| get_prop(scope, st, "_message"))
        .filter(|x| x.boolean_value(scope))
        .unwrap_or_else(|| v8_str(scope, "").into());
    rv.set(v);
});

webidl_cb!(fn cb_ei_will_validate_get(scope, global, args, mut rv) {
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    let ok = ei_state(scope, global, wm_slot, args.this())
        .and_then(|st| get_prop(scope, st, "_el"))
        .and_then(as_obj)
        .is_some_and(|el| crate::webidl::window::face::face_will_validate(scope, el));
    rv.set_bool(ok);
});

webidl_cb!(fn cb_ei_form_get(scope, global, args, mut rv) {
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    if let Some(el) = ei_state(scope, global, wm_slot, args.this())
        .and_then(|st| get_prop(scope, st, "_el"))
        .and_then(as_obj)
    {
        rv.set(crate::webidl::window::face::face_form_owner(scope, global, el));
        return;
    }
    rv.set_null();
});

webidl_cb!(fn cb_ei_labels_get(scope, global, args, mut rv) {
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    if let Some(el) = ei_state(scope, global, wm_slot, args.this())
        .and_then(|st| get_prop(scope, st, "_el"))
        .and_then(as_obj)
    {
        if let Some(nl) = crate::webidl::window::face::face_labels(scope, global, el) {
            rv.set(nl);
            return;
        }
    }
    let empty = v8::Array::new(scope, 0);
    rv_opt(&mut rv, call_global(scope, global, "_nodeList", &[empty.into()]));
});

webidl_cb!(fn cb_ei_shadow_root_get(scope, global, args, mut rv) {
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    let val = ei_state(scope, global, wm_slot, args.this())
        .and_then(|st| get_prop(scope, st, "_el"))
        .and_then(as_obj)
        .and_then(|el| get_prop(scope, el, "_shadowRoot"))
        .filter(|v| v.boolean_value(scope))
        .unwrap_or_else(|| v8::null(scope).into());
    rv.set(val);
});

webidl_cb!(fn cb_ei_states_get(scope, global, args, mut rv) {
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    rv_opt(&mut rv, ei_state(scope, global, wm_slot, args.this()).and_then(|st| get_prop(scope, st, "_states")));
});

webidl_cb!(fn cb_ei_aria_str_get(scope, args, mut rv) {
    let packed = args.data().int32_value(scope).unwrap_or(-1);
    let idx = (packed & 0xFF) as usize;
    let wm_slot = packed >> 8;
    let Some(&name) = ARIA_STR_NAMES.get(idx) else {
        rv.set_null();
        return;
    };
    let global = scope.get_current_context().global(scope);
    if let Some(s) = ei_state(scope, global, wm_slot, args.this())
        .and_then(|st| get_prop(scope, st, "_aria"))
        .and_then(as_obj)
    {
        if let Some(val) = get_prop(scope, s, name) {
            if !val.is_undefined() {
                rv.set(val);
                return;
            }
        }
    }
    rv.set_null();
});

webidl_cb!(fn cb_ei_aria_str_set(scope, args) -> Option<()> {
    let packed = args.data().int32_value(scope).unwrap_or(-1);
    let idx = (packed & 0xFF) as usize;
    let wm_slot = packed >> 8;
    let &name = ARIA_STR_NAMES.get(idx)?;
    let global = scope.get_current_context().global(scope);
    let st = ei_state(scope, global, wm_slot, args.this())?;
    let store = match prop_obj(scope, st, "_aria") {
        Some(s) => s,
        None => {
            let s = v8::Object::new(scope);
            set_prop(scope, st, "_aria", s.into());
            s
        }
    };
    let v = args.get(0);
    let stored: Local<'_, v8::Value> = if v.is_null_or_undefined() {
        v8::undefined(scope).into()
    } else {
        {
            let s = v.to_string(scope)?;
            s.into()
        }
    };
    set_prop(scope, store, name, stored);
});

webidl_cb!(fn cb_ei_aria_ref_get(scope, args, mut rv) {
    let packed = args.data().int32_value(scope).unwrap_or(-1);
    let idx = (packed & 0xFF) as usize;
    let wm_slot = packed >> 8;
    let Some(&name) = ARIA_REF_NAMES.get(idx) else {
        rv.set_null();
        return;
    };
    let global = scope.get_current_context().global(scope);
    let val = ei_state(scope, global, wm_slot, args.this())
        .and_then(|st| get_prop(scope, st, "_refs"))
        .and_then(as_obj)
        .and_then(|s| get_prop(scope, s, name))
        .filter(|v| !v.is_undefined())
        .unwrap_or_else(|| v8::null(scope).into());
    if name == "ariaActionsElements" {
        if !val.boolean_value(scope) {
            rv.set_null();
            return;
        }
        if let Some(obj) = as_obj(val) {
            if let Some(sliced) = call_method(scope, obj, "slice", &[]) {
                if let Some(oc) = prop_obj(scope, global, "Object") {
                    if let Some(frozen) = call_method(scope, oc, "freeze", &[sliced]) {
                        rv.set(frozen);
                        return;
                    }
                }
                rv.set(sliced);
                return;
            }
        }
        rv.set_null();
        return;
    }
    rv.set(val);
});

webidl_cb!(fn cb_ei_aria_ref_set(scope, args) -> Option<()> {
    let packed = args.data().int32_value(scope).unwrap_or(-1);
    let idx = (packed & 0xFF) as usize;
    let wm_slot = packed >> 8;
    let &name = ARIA_REF_NAMES.get(idx)?;
    let v = args.get(0);
    let is_actions = name == "ariaActionsElements";
    if is_actions && !v.is_null_or_undefined() && (v.is_string() || !has_symbol_iterator(scope, v))
    {
        throw_type_error(
            scope,
            "Failed to set the 'ariaActionsElements' property on 'ElementInternals': The provided value cannot be converted to a sequence.",
        );
        return None;
    }
    let global = scope.get_current_context().global(scope);
    let st = ei_state(scope, global, wm_slot, args.this())?;
    let store = match prop_obj(scope, st, "_refs") {
        Some(s) => s,
        None => {
            let s = v8::Object::new(scope);
            set_prop(scope, st, "_refs", s.into());
            s
        }
    };
    let should_copy = v.is_array()
        || (is_actions
            && !v.is_null_or_undefined()
            && !v.is_string()
            && has_symbol_iterator(scope, v));
    let stored: Local<'_, v8::Value> = if should_copy {
        let items = crate::webidl::fetch::blob_form::collect_iterable(scope, v)?;
        let arr = v8::Array::new(scope, items.len() as i32);
        for (i, item) in items.into_iter().enumerate() {
            arr.set_index(scope, i as u32, item);
        }
        arr.into()
    } else {
        v8::null(scope).into()
    };
    set_prop(scope, store, name, stored);
});

pub fn install_element_internals(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(ctor) = make_ctor(scope, cb_ei_ctor, "ElementInternals", 1, None) else {
        return;
    };
    let proto = prop_obj(scope, ctor.into(), "prototype").unwrap();
    define_method_on(scope, proto, "setFormValue", cb_ei_set_form_value, 2, None);
    define_method_on(scope, proto, "setValidity", cb_ei_set_validity, 3, None);
    define_method_on(scope, proto, "checkValidity", cb_ei_check_validity, 0, None);
    define_method_on(
        scope,
        proto,
        "reportValidity",
        cb_ei_check_validity,
        0,
        None,
    );
    for (name, cb) in [
        ("validity", cb_ei_validity_get as RawCb),
        ("validationMessage", cb_ei_validation_message_get as RawCb),
        ("willValidate", cb_ei_will_validate_get as RawCb),
        ("form", cb_ei_form_get as RawCb),
        ("labels", cb_ei_labels_get as RawCb),
        ("shadowRoot", cb_ei_shadow_root_get as RawCb),
        ("states", cb_ei_states_get as RawCb),
    ] {
        let gn = format!("get {name}");
        let g = make_native_fn(scope, cb, &gn, 0, None);
        let k: Local<Name> = v8_str(scope, name).into();
        define_accessor(scope, proto, k, g, None);
    }

    for (idx, &name) in ARIA_STR_NAMES.iter().enumerate() {
        let d = v8::Integer::new(scope, idx as i32);
        let gn = format!("get {name}");
        let sn = format!("set {name}");
        let g = make_native_fn(scope, cb_ei_aria_str_get, &gn, 0, Some(d.into()));
        let s = make_native_fn(scope, cb_ei_aria_str_set, &sn, 1, Some(d.into()));
        let k: Local<Name> = v8_str(scope, name).into();
        define_accessor(scope, proto, k, g, s);
    }
    for (idx, &name) in ARIA_REF_NAMES.iter().enumerate() {
        let d = v8::Integer::new(scope, idx as i32);
        let gn = format!("get {name}");
        let sn = format!("set {name}");
        let g = make_native_fn(scope, cb_ei_aria_ref_get, &gn, 0, Some(d.into()));
        let s = make_native_fn(scope, cb_ei_aria_ref_set, &sn, 1, Some(d.into()));
        let k: Local<Name> = v8_str(scope, name).into();
        define_accessor(scope, proto, k, g, s);
    }

    set_prop(scope, global, "ElementInternals", ctor.into());
}

// ============================================================================
// 2. media_late.js
// ============================================================================

fn mr_supported_codecs(mime: &str) -> Option<&'static [&'static str]> {
    match mime {
        "video/webm" => Some(&["vp8", "vp9", "av1", "avc1", "h264", "opus", "pcm"]),
        "video/mp4" => Some(&["avc1", "av01", "vp9", "mp4a.40.2", "opus"]),
        "audio/webm" => Some(&["opus", "pcm"]),
        "audio/mp4" => Some(&["mp4a.40.2", "opus"]),
        "video/x-matroska" => Some(&["avc1", "vp8", "vp9", "av1", "opus"]),
        _ => None,
    }
}

webidl_cb!(fn cb_mr_is_type_supported(scope, args, mut rv) -> Option<()> {
    if args.length() == 0 {
        throw_type_error(
            scope,
            "Failed to execute 'isTypeSupported' on 'MediaRecorder': 1 argument required, but only 0 present.",
        );
        return None;
    }
    let global = scope.get_current_context().global(scope);
    let type_arg = args.get(0);
    let parsed_v = call_global(scope, global, "_parseMediaType", &[type_arg])?;
    let ts = type_arg.to_string(scope)?;
    if ts.length() == 0 {
        rv.set_bool(true);
        return None;
    }
    let Some(parsed) = as_obj(parsed_v) else {
        rv.set_bool(false);
        return None;
    };
    let mime = prop_to_str(scope, parsed, "mime").unwrap_or_default();
    let Some(list) = mr_supported_codecs(&mime) else {
        rv.set_bool(false);
        return None;
    };
    let codecs_v = get_prop(scope, parsed, "codecs");
    let Some(codecs_obj) = codecs_v.and_then(as_obj) else {
        rv.set_bool(true);
        return None;
    };
    let len = prop_u32(scope, codecs_obj, "length").unwrap_or(0);
    if len == 0 {
        rv.set_bool(true);
        return None;
    }
    for i in 0..len {
        let c = codecs_obj
            .get_index(scope, i)
            .and_then(|v| v.to_string(scope))
            .map(|s| s.to_rust_string_lossy(scope).to_ascii_lowercase())
            .unwrap_or_default();
        let ok = list
            .iter()
            .any(|&f| c == f || (c.starts_with(f) && c.as_bytes().get(f.len()) == Some(&b'.')));
        if !ok {
            rv.set_bool(false);
            return None;
        }
    }
    rv.set_bool(true);
});

webidl_cb!(fn cb_doc_exit_pip(scope, mut rv) {
    if let Some(resolver) = v8::PromiseResolver::new(scope) {
        let exc = new_dom_exception(
            scope,
            "No Picture-in-Picture element is active.",
            "InvalidStateError",
        );
        let _ = resolver.reject(scope, exc);
        rv.set(resolver.get_promise(scope).into());
    }
});

webidl_cb!(fn cb_media_src_set(scope, global, args) {
    let this = args.this();
    let v = args.get(0);
    let _ = super::media_load::next_media_gen(scope, this);
    let orig_slot = args.data().int32_value(scope).unwrap_or(-1);
    if let Some(orig_set) = read_patch_slot(scope, global, orig_slot).and_then(as_fn) {
        let _ = orig_set.call(scope, this.into(), &[v]);
    }
    super::media_load::start_media_load(scope, global, this, false);
});

webidl_cb!(fn cb_media_loading_get(scope, args, mut rv) {
    let lk = v8_str(scope, "loading");
    let raw = call_method(scope, args.this(), "getAttribute", &[lk.into()]);
    let is_lazy = raw
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| v.to_string(scope))
        .is_some_and(|s| s.to_rust_string_lossy(scope).eq_ignore_ascii_case("lazy"));
    rv.set(v8_str(scope, if is_lazy { "lazy" } else { "eager" }).into());
});

webidl_cb!(fn cb_media_loading_set(scope, args) {
    let v = args.get(0);
    let vs = if v.is_null() {
        v8_str(scope, "null")
    } else {
        match v.to_string(scope) {
            Some(s) => s,
            None => return,
        }
    };
    let lk = v8_str(scope, "loading");
    let _ = call_method(scope, args.this(), "setAttribute", &[lk.into(), vs.into()]);
});

pub fn install_media_late(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    // 1. MediaRecorder.isTypeSupported
    if let Some(mr_v) = get_prop(scope, global, "MediaRecorder") {
        if mr_v.is_function() {
            if let Some(mr_obj) = as_obj(mr_v) {
                let k = v8_str(scope, "isTypeSupported");
                if mr_obj.has_own_property(scope, k.into()) != Some(true) {
                    if let Some(f) =
                        make_native_fn(scope, cb_mr_is_type_supported, "isTypeSupported", 1, None)
                    {
                        let mut desc =
                            v8::PropertyDescriptor::new_from_value_writable(f.into(), true);
                        desc.set_enumerable(true);
                        desc.set_configurable(true);
                        let _ = mr_obj.define_property(scope, k.into(), &desc);
                        mark_native(scope, global, f.into());
                    }
                }
            }
        }
    }

    // 2. Document PiP members
    if let Some(doc_proto) = proto_of(scope, global, "Document") {
        let k = v8_str(scope, "pictureInPictureEnabled");
        if doc_proto.has(scope, k.into()) != Some(true) {
            def_named_accessor(
                scope,
                doc_proto,
                "pictureInPictureEnabled",
                Some(crate::webidl::core::v8_util::cb_ret_true),
                None,
            );
            def_named_accessor(
                scope,
                doc_proto,
                "pictureInPictureElement",
                Some(crate::webidl::core::v8_util::cb_ret_null),
                None,
            );
            if let Some(f) = make_native_fn(scope, cb_doc_exit_pip, "exitPictureInPicture", 0, None)
            {
                set_prop(scope, doc_proto, "exitPictureInPicture", f.into());
                mark_native(scope, global, f.into());
            }
        }
    }

    // 3. HTMLMediaElement.prototype.src wrapper
    if let Some(med_proto) = proto_of(scope, global, "HTMLMediaElement") {
        let Some(h) = obj_helpers(scope, global) else {
            return;
        };
        let d = get_own_desc(scope, &h, med_proto, "src").or_else(|| {
            proto_of(scope, global, "Element").and_then(|ep| get_own_desc(scope, &h, ep, "src"))
        });
        if let Some(d_obj) = d {
            let orig_get = prop_fn(scope, d_obj, "get");
            let orig_set = prop_fn(scope, d_obj, "set");
            if let (Some(og), Some(os)) = (orig_get, orig_set) {
                let enum_b = prop_bool(scope, d_obj, "enumerable");
                let slot = alloc_patch_slot(scope, global, os.into());
                let smi = v8::Integer::new(scope, slot);
                if let Some(wrapped_set) =
                    make_native_fn(scope, cb_media_src_set, "set src", 1, Some(smi.into()))
                {
                    let mut desc =
                        v8::PropertyDescriptor::new_from_get_set(og.into(), wrapped_set.into());
                    desc.set_enumerable(enum_b);
                    desc.set_configurable(true);
                    let k = v8_str(scope, "src");
                    let _ = med_proto.define_property(scope, k.into(), &desc);
                }
            }
        }

        // 4. HTMLMediaElement.prototype.loading (Chrome 157, ordered right after `play`)
        let lk = v8_str(scope, "loading");
        if med_proto.has_own_property(scope, lk.into()) != Some(true) {
            let g = make_native_fn(scope, cb_media_loading_get, "get loading", 0, None);
            let s = make_native_fn(scope, cb_media_loading_set, "set loading", 1, None);
            if let (Some(gf), Some(sf)) = (g, s) {
                mark_native(scope, global, gf.into());
                mark_native(scope, global, sf.into());
                let k: Local<Name> = lk.into();
                define_accessor(scope, med_proto, k, Some(gf), Some(sf));

                // Reorder `loading` right after `play`
                if let Some(names) = med_proto.get_own_property_names(
                    scope,
                    v8::GetPropertyNamesArgs {
                        property_filter: v8::PropertyFilter::ALL_PROPERTIES,
                        ..Default::default()
                    },
                ) {
                    let mut all_names: Vec<String> = Vec::with_capacity(names.length() as usize);
                    for i in 0..names.length() {
                        if let Some(nv) = names.get_index(scope, i) {
                            if let Some(ns) = nv.to_string(scope) {
                                all_names.push(ns.to_rust_string_lossy(scope));
                            }
                        }
                    }
                    if let Some(at) = all_names.iter().position(|n| n == "play") {
                        let tail: Vec<String> = all_names[at + 1..]
                            .iter()
                            .filter(|n| n.as_str() != "loading")
                            .cloned()
                            .collect();
                        if let Some(obj_ctor) = prop_obj(scope, global, "Object") {
                            let mut saved: Vec<(String, Local<'_, v8::Object>)> = Vec::new();
                            for n in &tail {
                                if let Some(desc_obj) = get_own_desc(scope, &h, med_proto, n) {
                                    if prop_bool(scope, desc_obj, "configurable") {
                                        saved.push((n.clone(), desc_obj));
                                    }
                                }
                            }
                            for (n, _) in &saved {
                                let nk = v8_str(scope, n);
                                let _ = med_proto.delete(scope, nk.into());
                            }
                            if let Some(ld) = get_own_desc(scope, &h, med_proto, "loading") {
                                let _ = med_proto.delete(scope, lk.into());
                                let _ = call_method(
                                    scope,
                                    obj_ctor,
                                    "defineProperty",
                                    &[med_proto.into(), lk.into(), ld.into()],
                                );
                            }
                            for (n, desc_obj) in saved {
                                let nk = v8_str(scope, &n);
                                let _ = call_method(
                                    scope,
                                    obj_ctor,
                                    "defineProperty",
                                    &[med_proto.into(), nk.into(), desc_obj.into()],
                                );
                            }
                        }
                    }
                }
            }
        }
    }
    super::media_load::install_media_load(scope, global);
}
