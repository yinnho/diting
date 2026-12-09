//! Phase D1f: ElementInternals (incl. 52-member ARIAMixin) and media late patches.
//!
//! Replaces:
//! - `element_internals.js`
//! - `media_late.js`

use v8::{self, FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, ReturnValue};

use super::blob_form_d1e::{
    call_global, call_method, def_named_accessor, get_prop, has_symbol_iterator, set_prop, v8_str,
};
use super::convert::{new_dom_exception, throw_type_error};
use super::finalize::obj_helpers;
use super::finalize_window::{make_native_fn, wm_get, wm_set, RawCb};
use super::htmlelement_api::get_own_desc;
use super::tail_chrome157::make_ctor;
use super::tail_dom_canvas::{
    alloc_patch_slot, define_accessor, define_method_on, new_wm, proto_of, read_patch_slot,
};

pub(crate) fn elem_media_d1f_external_refs() -> [RawCb; 25] {
    [
        cb_ei_ctor,
        cb_ei_set_form_value,
        cb_ei_set_validity,
        cb_ei_check_validity,
        cb_ei_validity_get,
        cb_ei_validation_message_get,
        cb_ei_will_validate_get,
        cb_ei_form_get,
        cb_ei_labels_get,
        cb_ei_shadow_root_get,
        cb_ei_states_get,
        cb_ei_aria_str_get,
        cb_ei_aria_str_set,
        cb_ei_aria_ref_get,
        cb_ei_aria_ref_set,
        cb_mr_is_type_supported,
        cb_doc_pip_enabled_get,
        cb_doc_pip_elem_get,
        cb_doc_exit_pip,
        cb_media_src_set,
        cb_media_loading_get,
        cb_media_loading_set,
        cb_em_d1f_u1,
        cb_em_d1f_u2,
        cb_em_d1f_u3,
    ]
}

unsafe extern "C" fn cb_em_d1f_u1(_info: *const FunctionCallbackInfo) {}
unsafe extern "C" fn cb_em_d1f_u2(_info: *const FunctionCallbackInfo) {}
unsafe extern "C" fn cb_em_d1f_u3(_info: *const FunctionCallbackInfo) {}

fn mark_native(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    val: Local<'_, v8::Value>,
) {
    let _ = call_global(scope, global, "__diting_markNative", &[val]);
}

// ============================================================================
// 1. element_internals.js
// ============================================================================

const ARIA_STR_NAMES: &[&str] = &[
    "role",
    "ariaAtomic",
    "ariaAutoComplete",
    "ariaBrailleLabel",
    "ariaBrailleRoleDescription",
    "ariaBusy",
    "ariaChecked",
    "ariaColCount",
    "ariaColIndex",
    "ariaColIndexText",
    "ariaColSpan",
    "ariaCurrent",
    "ariaDescription",
    "ariaDisabled",
    "ariaExpanded",
    "ariaHasPopup",
    "ariaHidden",
    "ariaInvalid",
    "ariaKeyShortcuts",
    "ariaLabel",
    "ariaLevel",
    "ariaLive",
    "ariaModal",
    "ariaMultiLine",
    "ariaMultiSelectable",
    "ariaOrientation",
    "ariaPlaceholder",
    "ariaPosInSet",
    "ariaPressed",
    "ariaReadOnly",
    "ariaRelevant",
    "ariaRequired",
    "ariaRoleDescription",
    "ariaRowCount",
    "ariaRowIndex",
    "ariaRowIndexText",
    "ariaRowSpan",
    "ariaSelected",
    "ariaSetSize",
    "ariaSort",
    "ariaValueMax",
    "ariaValueMin",
    "ariaValueNow",
    "ariaValueText",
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
    global: Local<'_, v8::Object>,
    wm_slot: i32,
    this: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let wm = read_patch_slot(scope, global, wm_slot)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let v = wm_get(scope, wm, this.into())?;
    Local::<v8::Object>::try_from(v).ok()
}

unsafe extern "C" fn cb_ei_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    if !args.is_construct_call() {
        throw_type_error(
            scope,
            "Class constructor ElementInternals cannot be invoked without 'new'",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    let st = v8::Object::new(scope);
    let tv = v8::Boolean::new(scope, true);
    let flags = v8::Object::new(scope);
    let empty = v8_str(scope, "");
    let nv = v8::null(scope);
    let states_set = v8::Set::new(scope);
    let states: Local<v8::Value> = get_prop(scope, global, "CustomStateSet")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .map(|proto| {
            let o = v8::Object::with_prototype_and_properties(scope, proto.into(), &[], &[]);
            super::htmlelem_core_d2::def_own_hidden(scope, o, "_set", states_set.into());
            super::htmlelem_core_d2::def_own_hidden(scope, o, "_el", args.get(0));
            o.into()
        })
        .unwrap_or_else(|| states_set.into());
    set_prop(scope, st, "_el", args.get(0));
    set_prop(scope, st, "_valid", tv.into());
    set_prop(scope, st, "_flags", flags.into());
    set_prop(scope, st, "_message", empty.into());
    set_prop(scope, st, "_value", nv.into());
    set_prop(scope, st, "_states", states);
    if let Ok(el) = Local::<v8::Object>::try_from(args.get(0)) {
        super::htmlelem_core_d2::def_own_hidden(scope, el, "_internals", this.into());
    }
    if let Some(wm) =
        read_patch_slot(scope, global, wm_slot).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        wm_set(scope, wm, this.into(), st.into());
    }
    rv.set(this.into());
}

unsafe extern "C" fn cb_ei_set_form_value(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    if let Some(st) = ei_state(scope, global, wm_slot, args.this()) {
        let val = args.get(0);
        set_prop(scope, st, "_value", val);
        if let Some(el) =
            get_prop(scope, st, "_el").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let nul = v8::null(scope);
            let is_fd = Local::<v8::Object>::try_from(val).ok().and_then(|o| {
                let dk = v8_str(scope, "_d");
                if o.has_own_property(scope, dk.into()) == Some(true) {
                    get_prop(scope, o, "_d").and_then(|d| Local::<v8::Array>::try_from(d).ok())
                } else {
                    None
                }
            });
            if let Some(d_arr) = is_fd {
                let snap = v8::Array::new(scope, d_arr.length() as i32);
                for i in 0..d_arr.length() {
                    if let Some(p) = d_arr
                        .get_index(scope, i)
                        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                    {
                        let pair = v8::Array::new(scope, 2);
                        if let Some(k) = p.get_index(scope, 0) {
                            pair.set_index(scope, 0, k);
                        }
                        if let Some(v) = p.get_index(scope, 1) {
                            pair.set_index(scope, 1, v);
                        }
                        snap.set_index(scope, i, pair.into());
                    }
                }
                super::htmlelem_core_d2::def_own_hidden(scope, el, "_faceFdEntries", snap.into());
                super::htmlelem_core_d2::def_own_hidden(scope, el, "_faceVal", nul.into());
            } else {
                super::htmlelem_core_d2::def_own_hidden(scope, el, "_faceFdEntries", nul.into());
                let store_v: Local<v8::Value> = if val.is_null_or_undefined() {
                    nul.into()
                } else {
                    val
                };
                super::htmlelem_core_d2::def_own_hidden(scope, el, "_faceVal", store_v);
            }
        }
    }
}

unsafe extern "C" fn cb_ei_set_validity(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(st) = ei_state(scope, global, wm_slot, args.this()) else {
        return;
    };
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
        return;
    }
    set_prop(scope, st, "_flags", flags.into());
    let valid = v8::Boolean::new(scope, !bad);
    set_prop(scope, st, "_valid", valid.into());
    let msg_v: Local<'_, v8::Value> = if bad {
        match msg_arg.to_string(scope) {
            Some(s) => s.into(),
            None => return,
        }
    } else {
        v8_str(scope, "").into()
    };
    set_prop(scope, st, "_message", msg_v);
    if let Some(el) = get_prop(scope, st, "_el").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let inv = v8::Boolean::new(scope, bad);
        super::htmlelem_core_d2::def_own_hidden(scope, el, "_faceInvalid", inv.into());
        super::face_d1q::dom_cmd_nid(
            scope,
            global,
            el,
            "ce_validity_mark",
            if bad { "1" } else { "0" },
        );
    }
}

unsafe extern "C" fn cb_ei_check_validity(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let global = scope.get_current_context().global(scope);
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(st) = ei_state(scope, global, wm_slot, args.this()) else {
        rv.set_bool(true);
        return;
    };
    let valid = get_prop(scope, st, "_valid").is_none_or(|v| v.boolean_value(scope));
    if let Some(el) = get_prop(scope, st, "_el").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if !super::face_d1q::face_will_validate(scope, el) || valid {
            rv.set_bool(true);
            return;
        }
        if let Some(ev_ctor) =
            get_prop(scope, global, "Event").and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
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
}

unsafe extern "C" fn cb_ei_validity_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let global = scope.get_current_context().global(scope);
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    let st = ei_state(scope, global, wm_slot, args.this());
    let f_obj = st
        .and_then(|s| get_prop(scope, s, "_flags"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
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
        let bv = v8::Boolean::new(scope, b);
        set_prop(scope, out, key, bv.into());
    }
    rv.set(out.into());
}

unsafe extern "C" fn cb_ei_validation_message_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let global = scope.get_current_context().global(scope);
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    let v = ei_state(scope, global, wm_slot, args.this())
        .and_then(|st| get_prop(scope, st, "_message"))
        .filter(|x| x.boolean_value(scope))
        .unwrap_or_else(|| v8_str(scope, "").into());
    rv.set(v);
}

unsafe extern "C" fn cb_ei_will_validate_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    let ok = ei_state(scope, global, wm_slot, args.this())
        .and_then(|st| get_prop(scope, st, "_el"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .is_some_and(|el| super::face_d1q::face_will_validate(scope, el));
    ReturnValue::from_function_callback_info(info).set_bool(ok);
}

unsafe extern "C" fn cb_ei_form_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let global = scope.get_current_context().global(scope);
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    if let Some(el) = ei_state(scope, global, wm_slot, args.this())
        .and_then(|st| get_prop(scope, st, "_el"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        rv.set(super::face_d1q::face_form_owner(scope, global, el));
        return;
    }
    rv.set_null();
}

unsafe extern "C" fn cb_ei_labels_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let global = scope.get_current_context().global(scope);
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    if let Some(el) = ei_state(scope, global, wm_slot, args.this())
        .and_then(|st| get_prop(scope, st, "_el"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(nl) = super::face_d1q::face_labels(scope, global, el) {
            rv.set(nl);
            return;
        }
    }
    let empty = v8::Array::new(scope, 0);
    if let Some(nl) = call_global(scope, global, "_nodeList", &[empty.into()]) {
        rv.set(nl);
    }
}

unsafe extern "C" fn cb_ei_shadow_root_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let global = scope.get_current_context().global(scope);
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    let val = ei_state(scope, global, wm_slot, args.this())
        .and_then(|st| get_prop(scope, st, "_el"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|el| get_prop(scope, el, "_shadowRoot"))
        .filter(|v| v.boolean_value(scope))
        .unwrap_or_else(|| v8::null(scope).into());
    rv.set(val);
}

unsafe extern "C" fn cb_ei_states_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let global = scope.get_current_context().global(scope);
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    if let Some(v) =
        ei_state(scope, global, wm_slot, args.this()).and_then(|st| get_prop(scope, st, "_states"))
    {
        rv.set(v);
    }
}

unsafe extern "C" fn cb_ei_aria_str_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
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
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(val) = get_prop(scope, s, name) {
            if !val.is_undefined() {
                rv.set(val);
                return;
            }
        }
    }
    rv.set_null();
}

unsafe extern "C" fn cb_ei_aria_str_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let packed = args.data().int32_value(scope).unwrap_or(-1);
    let idx = (packed & 0xFF) as usize;
    let wm_slot = packed >> 8;
    let Some(&name) = ARIA_STR_NAMES.get(idx) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let Some(st) = ei_state(scope, global, wm_slot, args.this()) else {
        return;
    };
    let store =
        match get_prop(scope, st, "_aria").and_then(|v| Local::<v8::Object>::try_from(v).ok()) {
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
        match v.to_string(scope) {
            Some(s) => s.into(),
            None => return,
        }
    };
    set_prop(scope, store, name, stored);
}

unsafe extern "C" fn cb_ei_aria_ref_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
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
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|s| get_prop(scope, s, name))
        .filter(|v| !v.is_undefined())
        .unwrap_or_else(|| v8::null(scope).into());
    if name == "ariaActionsElements" {
        if !val.boolean_value(scope) {
            rv.set_null();
            return;
        }
        if let Ok(obj) = Local::<v8::Object>::try_from(val) {
            if let Some(sliced) = call_method(scope, obj, "slice", &[]) {
                if let Some(oc) = get_prop(scope, global, "Object")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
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
}

unsafe extern "C" fn cb_ei_aria_ref_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let packed = args.data().int32_value(scope).unwrap_or(-1);
    let idx = (packed & 0xFF) as usize;
    let wm_slot = packed >> 8;
    let Some(&name) = ARIA_REF_NAMES.get(idx) else {
        return;
    };
    let v = args.get(0);
    let is_actions = name == "ariaActionsElements";
    if is_actions && !v.is_null_or_undefined() && (v.is_string() || !has_symbol_iterator(scope, v))
    {
        throw_type_error(
            scope,
            "Failed to set the 'ariaActionsElements' property on 'ElementInternals': The provided value cannot be converted to a sequence.",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let Some(st) = ei_state(scope, global, wm_slot, args.this()) else {
        return;
    };
    let store =
        match get_prop(scope, st, "_refs").and_then(|x| Local::<v8::Object>::try_from(x).ok()) {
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
        let arr_from = get_prop(scope, global, "Array")
            .and_then(|a| Local::<v8::Object>::try_from(a).ok())
            .and_then(|a| call_method(scope, a, "from", &[v]));
        match arr_from {
            Some(a) => a,
            None => return,
        }
    } else {
        v8::null(scope).into()
    };
    set_prop(scope, store, name, stored);
}

pub fn install_element_internals(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(wm) = new_wm(scope, global) else {
        return;
    };
    let wm_slot = alloc_patch_slot(scope, global, wm.into());
    let wm_smi = v8::Integer::new(scope, wm_slot);

    let Some(ctor) = make_ctor(
        scope,
        cb_ei_ctor,
        "ElementInternals",
        1,
        Some(wm_smi.into()),
    ) else {
        return;
    };
    let proto = get_prop(scope, ctor.into(), "prototype")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .unwrap();
    define_method_on(
        scope,
        proto,
        "setFormValue",
        cb_ei_set_form_value,
        2,
        Some(wm_smi.into()),
    );
    define_method_on(
        scope,
        proto,
        "setValidity",
        cb_ei_set_validity,
        3,
        Some(wm_smi.into()),
    );
    define_method_on(
        scope,
        proto,
        "checkValidity",
        cb_ei_check_validity,
        0,
        Some(wm_smi.into()),
    );
    define_method_on(
        scope,
        proto,
        "reportValidity",
        cb_ei_check_validity,
        0,
        Some(wm_smi.into()),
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
        let g = make_native_fn(scope, cb, &gn, 0, Some(wm_smi.into()));
        let k: Local<Name> = v8_str(scope, name).into();
        define_accessor(scope, proto, k, g, None);
    }

    for (idx, &name) in ARIA_STR_NAMES.iter().enumerate() {
        let packed = (wm_slot << 8) | (idx as i32);
        let d = v8::Integer::new(scope, packed);
        let gn = format!("get {name}");
        let sn = format!("set {name}");
        let g = make_native_fn(scope, cb_ei_aria_str_get, &gn, 0, Some(d.into()));
        let s = make_native_fn(scope, cb_ei_aria_str_set, &sn, 1, Some(d.into()));
        let k: Local<Name> = v8_str(scope, name).into();
        define_accessor(scope, proto, k, g, s);
    }
    for (idx, &name) in ARIA_REF_NAMES.iter().enumerate() {
        let packed = (wm_slot << 8) | (idx as i32);
        let d = v8::Integer::new(scope, packed);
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

unsafe extern "C" fn cb_mr_is_type_supported(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    if args.length() == 0 {
        throw_type_error(
            scope,
            "Failed to execute 'isTypeSupported' on 'MediaRecorder': 1 argument required, but only 0 present.",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let type_arg = args.get(0);
    let Some(parsed_v) = call_global(scope, global, "_parseMediaType", &[type_arg]) else {
        return;
    };
    let Some(ts) = type_arg.to_string(scope) else {
        return;
    };
    if ts.length() == 0 {
        rv.set_bool(true);
        return;
    }
    let Ok(parsed) = Local::<v8::Object>::try_from(parsed_v) else {
        rv.set_bool(false);
        return;
    };
    let mime = get_prop(scope, parsed, "mime")
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let Some(list) = mr_supported_codecs(&mime) else {
        rv.set_bool(false);
        return;
    };
    let codecs_v = get_prop(scope, parsed, "codecs");
    let Some(codecs_obj) = codecs_v.and_then(|v| Local::<v8::Object>::try_from(v).ok()) else {
        rv.set_bool(true);
        return;
    };
    let len = get_prop(scope, codecs_obj, "length")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    if len == 0 {
        rv.set_bool(true);
        return;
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
            return;
        }
    }
    rv.set_bool(true);
}

unsafe extern "C" fn cb_doc_pip_enabled_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    v8::callback_scope!(unsafe scope, info);
    ReturnValue::from_function_callback_info(info).set_bool(true);
}

unsafe extern "C" fn cb_doc_pip_elem_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    v8::callback_scope!(unsafe scope, info);
    ReturnValue::from_function_callback_info(info).set_null();
}

unsafe extern "C" fn cb_doc_exit_pip(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    if let Some(resolver) = v8::PromiseResolver::new(scope) {
        let exc = new_dom_exception(
            scope,
            "No Picture-in-Picture element is active.",
            "InvalidStateError",
        );
        let _ = resolver.reject(scope, exc);
        rv.set(resolver.get_promise(scope).into());
    }
}

unsafe extern "C" fn cb_media_src_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let v = args.get(0);
    let orig_slot = args.data().int32_value(scope).unwrap_or(-1);
    if let Some(orig_set) = read_patch_slot(scope, global, orig_slot)
        .and_then(|f| Local::<v8::Function>::try_from(f).ok())
    {
        if orig_set.call(scope, this.into(), &[v]).is_none() {
            return;
        }
    }
    if get_prop(scope, global, "__ditingMediaMetaLoad").is_some_and(|f| f.is_function()) {
        if let Some(vs) = v.to_string(scope) {
            let _ = call_global(
                scope,
                global,
                "__ditingMediaMetaLoad",
                &[this.into(), vs.into()],
            );
        }
    }
}

unsafe extern "C" fn cb_media_loading_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let lk = v8_str(scope, "loading");
    let raw = call_method(scope, args.this(), "getAttribute", &[lk.into()]);
    let is_lazy = raw
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| v.to_string(scope))
        .is_some_and(|s| s.to_rust_string_lossy(scope).eq_ignore_ascii_case("lazy"));
    rv.set(v8_str(scope, if is_lazy { "lazy" } else { "eager" }).into());
}

unsafe extern "C" fn cb_media_loading_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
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
}

pub fn install_media_late(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    // 1. MediaRecorder.isTypeSupported
    if let Some(mr_v) = get_prop(scope, global, "MediaRecorder") {
        if mr_v.is_function() {
            if let Ok(mr_obj) = Local::<v8::Object>::try_from(mr_v) {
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
                Some(cb_doc_pip_enabled_get),
                None,
            );
            def_named_accessor(
                scope,
                doc_proto,
                "pictureInPictureElement",
                Some(cb_doc_pip_elem_get),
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
            let orig_get =
                get_prop(scope, d_obj, "get").and_then(|v| Local::<v8::Function>::try_from(v).ok());
            let orig_set =
                get_prop(scope, d_obj, "set").and_then(|v| Local::<v8::Function>::try_from(v).ok());
            if let (Some(og), Some(os)) = (orig_get, orig_set) {
                let enum_b =
                    get_prop(scope, d_obj, "enumerable").is_some_and(|v| v.boolean_value(scope));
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
                        if let Some(obj_ctor) = get_prop(scope, global, "Object")
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        {
                            let mut saved: Vec<(String, Local<'_, v8::Object>)> = Vec::new();
                            for n in &tail {
                                if let Some(desc_obj) = get_own_desc(scope, &h, med_proto, n) {
                                    if get_prop(scope, desc_obj, "configurable")
                                        .is_some_and(|v| v.boolean_value(scope))
                                    {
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
}
