//! Phase D1h: CSSStyleDeclaration native binding.
//!
//! Replaces `css_style_decl.js`.

use v8::{self, FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::convert::throw_type_error;
use super::dom_shims_d1c::install_hidden_val;
use super::dom_wrap_sel_d1h::{def_acc_data, mk_ctor, mk_fn};
use super::finalize_window::{wm_get, wm_set, RawCb};
use super::tail_dom_canvas::{alloc_patch_slot, define_method_on, new_wm, read_patch_slot};

pub(crate) fn css_decl_d1h_external_refs() -> [RawCb; 10] {
    [
        cb_new_css_decl,
        cb_css_decl_ctor,
        cb_css_decl_set_property,
        cb_css_decl_remove_property,
        cb_css_decl_get_property_value,
        cb_css_decl_get_property_priority,
        cb_css_decl_csstext_get,
        cb_css_decl_csstext_set,
        cb_css_decl_length_get,
        cb_css_decl_item,
    ]
}

fn read_slot_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
) -> Option<Local<'s, v8::Object>> {
    read_patch_slot(scope, global, slot).and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

// ============================================================================
// 1. css_style_decl.js
// ============================================================================

/// Pure-Rust implementation of Chrome's comma-space formatting for `rgb()`/`rgba()`
/// inside `color` / `*-color` property values.
fn format_css_color_read_value(name: &str, value: &str) -> String {
    if value.is_empty() || (name != "color" && !name.ends_with("-color")) {
        return value.to_string();
    }
    let bytes = value.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len + 8);
    let mut i = 0;
    while i < len {
        // Case-insensitive check for "rgb(" or "rgba("
        let rem = &value[i..];
        let prefix_len = if rem
            .get(..5)
            .is_some_and(|p| p.eq_ignore_ascii_case("rgba("))
        {
            Some(5)
        } else if rem.get(..4).is_some_and(|p| p.eq_ignore_ascii_case("rgb(")) {
            Some(4)
        } else {
            None
        };
        if let Some(plen) = prefix_len {
            if let Some(close_rel) = rem[plen..].find(')') {
                let inner = &rem[plen..plen + close_rel];
                if inner.contains(',') {
                    out.push_str(&rem[..plen]);
                    let mut first = true;
                    for part in inner.split(',') {
                        if !first {
                            out.push_str(", ");
                        }
                        first = false;
                        out.push_str(part.trim());
                    }
                    out.push(')');
                    i += plen + close_rel + 1;
                    continue;
                }
            }
        }
        let ch = rem.chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn own_string_entries<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    props: Local<'_, v8::Object>,
) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let Some(keys) = props.get_own_property_names(scope, v8::GetPropertyNamesArgs::default())
    else {
        return out;
    };
    let n = keys.length();
    for i in 0..n {
        let Some(kv) = keys.get_index(scope, i) else {
            continue;
        };
        if !kv.is_string() && !kv.is_number() {
            continue;
        }
        let k = kv.to_rust_string_lossy(scope);
        let v = props
            .get(scope, kv)
            .map(|vv| vv.to_rust_string_lossy(scope))
            .unwrap_or_default();
        out.push((k, v));
    }
    out
}

fn serialize_css_props(scope: &mut v8::PinScope<'_, '_>, props: Local<'_, v8::Object>) -> String {
    let entries = own_string_entries(scope, props);
    if entries.is_empty() {
        return String::new();
    }
    let mut out = String::new();
    for (idx, (k, v)) in entries.iter().enumerate() {
        if idx > 0 {
            out.push_str("; ");
        }
        out.push_str(k);
        out.push_str(": ");
        out.push_str(v);
    }
    out.push(';');
    out
}

fn parse_css_into(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    props: Local<'_, v8::Object>,
    text_val: Local<'_, v8::Value>,
) {
    if let Some(keys) = props.get_own_property_names(scope, v8::GetPropertyNamesArgs::default()) {
        for i in 0..keys.length() {
            if let Some(kv) = keys.get_index(scope, i) {
                let _ = props.delete(scope, kv);
            }
        }
    }
    if text_val.is_null_or_undefined() || !text_val.boolean_value(scope) {
        return;
    }
    let text = text_val.to_rust_string_lossy(scope);
    for decl in super::css_rules_parse_d1m::split_css_decls(&text) {
        if let Some(colon) = decl.find(':') {
            if colon > 0 {
                let raw_k = decl[..colon].trim();
                let raw_v = decl[colon + 1..].trim();
                if raw_k.is_empty() || raw_v.is_empty() {
                    continue;
                }
                let rk = v8_str(scope, raw_k);
                let k_val = call_global(scope, global, "_cssCamelToKebab", &[rk.into()]);
                let k_str = k_val
                    .filter(|v| v.is_string())
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                if k_str.is_empty() {
                    continue;
                }
                let kv = v8_str(scope, &k_str);
                let vv = v8_str(scope, raw_v);
                let accepted =
                    call_global(scope, global, "_cssDeclAccepted", &[kv.into(), vv.into()])
                        .map(|v| v.boolean_value(scope))
                        .unwrap_or(false);
                if accepted {
                    let _ = props.set(scope, kv.into(), vv.into());
                }
            }
        }
    }
}

fn decl_slot_state<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'s, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let raw = super::dispatch::unwrap_platform_proxy(scope, this)?;
    let wm = get_prop(scope, global, "__diting_cssDeclWm")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    wm_get(scope, wm, raw.into()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

pub(super) fn css_decl_pull(scope: &mut v8::PinScope<'_, '_>, this: Local<'_, v8::Object>) {
    let Some(raw) = super::dispatch::unwrap_platform_proxy(scope, this) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let Some(st) = decl_slot_state(scope, global, raw) else {
        return;
    };
    let Some(owner) = get_prop(scope, st, "owner")
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let sk = v8_str(scope, "style");
    let Some(attr) = call_method(scope, owner, "getAttribute", &[sk.into()]) else {
        return;
    };
    if let Some(last) = get_prop(scope, st, "last") {
        if attr.strict_equals(last) {
            return;
        }
    }
    if let Some(props) =
        get_prop(scope, raw, "_props").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        parse_css_into(scope, global, props, attr);
    }
    set_prop(scope, st, "last", attr);
}

fn css_decl_push(scope: &mut v8::PinScope<'_, '_>, this: Local<'_, v8::Object>) {
    let Some(raw) = super::dispatch::unwrap_platform_proxy(scope, this) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let Some(st) = decl_slot_state(scope, global, raw) else {
        return;
    };
    let Some(owner) = get_prop(scope, st, "owner")
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        if let Some(rule) = get_prop(scope, raw, "_parentRule")
            .filter(|v| !v.is_null_or_undefined())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if let Some(sheet) = get_prop(scope, rule, "parentStyleSheet")
                .filter(|v| !v.is_null_or_undefined())
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let tr = v8::Boolean::new(scope, true);
                install_hidden_val(scope, sheet, "_cssomEdited", tr.into());
                let _ = call_method(scope, sheet, "_cssomChanged", &[]);
            }
        }
        return;
    };
    let Some(props) =
        get_prop(scope, raw, "_props").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let text = serialize_css_props(scope, props);
    let tv = v8_str(scope, &text);
    set_prop(scope, st, "last", tv.into());
    let sk = v8_str(scope, "style");
    if !text.is_empty() {
        let _ = call_method(scope, owner, "setAttribute", &[sk.into(), tv.into()]);
    } else {
        let _ = call_method(scope, owner, "removeAttribute", &[sk.into()]);
    }
}

unsafe extern "C" fn cb_new_css_decl(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(ctrl) = read_slot_obj(scope, global, slot) else {
        return;
    };
    let Ok(ctor) = get_prop(scope, global, "CSSStyleDeclaration")
        .ok_or(())
        .and_then(|v| Local::<v8::Function>::try_from(v).map_err(|_| ()))
    else {
        return;
    };
    let tr = v8::Boolean::new(scope, true);
    let fl = v8::Boolean::new(scope, false);
    set_prop(scope, ctrl, "mint", tr.into());
    let inst = ctor.new_instance(scope, &[args.get(0)]);
    set_prop(scope, ctrl, "mint", fl.into());
    if let Some(o) = inst {
        ReturnValue::from_function_callback_info(info).set(o.into());
    }
}

unsafe extern "C" fn cb_css_decl_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let minted = read_slot_obj(scope, global, slot)
        .and_then(|c| get_prop(scope, c, "mint"))
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false);
    if !minted {
        throw_type_error(
            scope,
            "Failed to construct 'CSSStyleDeclaration': Illegal constructor",
        );
        return;
    }
    let this = args.this();
    let props = v8::Object::new(scope);
    let pk = v8_str(scope, "_props");
    let mut pd = v8::PropertyDescriptor::new_from_value_writable(props.into(), true);
    pd.set_enumerable(false);
    pd.set_configurable(true);
    let _ = this.define_property(scope, pk.into(), &pd);

    if let Some(wm) = get_prop(scope, global, "__diting_cssDeclWm")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let st = v8::Object::new(scope);
        let owner = args.get(0);
        let owner_v: Local<v8::Value> = if owner.is_null_or_undefined() {
            v8::null(scope).into()
        } else {
            owner
        };
        let null_v = v8::null(scope);
        set_prop(scope, st, "owner", owner_v);
        set_prop(scope, st, "last", null_v.into());
        wm_set(scope, wm, this.into(), st.into());
    }
    let _ = call_global(scope, global, "__hideOwn", &[this.into()]);
}

fn require_css_decl<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let Some(raw) = super::dispatch::unwrap_platform_proxy(scope, this) else {
        super::convert::illegal_invocation(scope);
        return None;
    };
    if decl_slot_state(scope, global, raw).is_none()
        && !super::value_families::is_instance_of_global(
            scope,
            global,
            raw.into(),
            "CSSStyleDeclaration",
        )
    {
        super::convert::illegal_invocation(scope);
        return None;
    }
    Some(raw)
}

unsafe extern "C" fn cb_css_decl_set_property(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let Some(raw) = require_css_decl(scope, global, this) else {
        return;
    };
    css_decl_pull(scope, raw);
    let Some(props) =
        get_prop(scope, raw, "_props").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let name_raw = args.get(0).to_rust_string_lossy(scope);
    let name_s = v8_str(scope, &name_raw);
    let k_str = call_global(scope, global, "_cssCamelToKebab", &[name_s.into()])
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let kv = v8_str(scope, &k_str);
    let val = args.get(1);
    if val.is_null_or_undefined() || (val.is_string() && val.to_rust_string_lossy(scope).is_empty())
    {
        let _ = props.delete(scope, kv.into());
    } else {
        let v_str = val.to_rust_string_lossy(scope);
        let vv = v8_str(scope, &v_str);
        let c_val: Option<Local<v8::Value>> = if k_str == "font-family" {
            call_global(scope, global, "_cssFontFamilyCanon", &[vv.into()])
        } else {
            Some(vv.into())
        };
        if let Some(cv) = c_val {
            if !cv.is_null() {
                let accepted =
                    call_global(scope, global, "_cssDeclAccepted", &[kv.into(), vv.into()])
                        .map(|v| v.boolean_value(scope))
                        .unwrap_or(false);
                if accepted {
                    let _ = props.set(scope, kv.into(), cv);
                }
            }
        }
    }
    css_decl_push(scope, raw);
}

unsafe extern "C" fn cb_css_decl_remove_property(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let Some(raw) = require_css_decl(scope, global, this) else {
        return;
    };
    css_decl_pull(scope, raw);
    let Some(props) =
        get_prop(scope, raw, "_props").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        ReturnValue::from_function_callback_info(info).set(v8_str(scope, "").into());
        return;
    };
    let name_raw = args.get(0).to_rust_string_lossy(scope);
    let name_s = v8_str(scope, &name_raw);
    let k_str = call_global(scope, global, "_cssCamelToKebab", &[name_s.into()])
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let kv = v8_str(scope, &k_str);
    let old = props
        .get(scope, kv.into())
        .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
        .unwrap_or_else(|| v8_str(scope, "").into());
    let _ = props.delete(scope, kv.into());
    css_decl_push(scope, raw);
    ReturnValue::from_function_callback_info(info).set(old);
}

unsafe extern "C" fn cb_css_decl_get_property_value(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let Some(raw_decl) = require_css_decl(scope, global, this) else {
        return;
    };
    css_decl_pull(scope, raw_decl);
    let Some(props) =
        get_prop(scope, raw_decl, "_props").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        if this.is_proxy() {
            if let Some(f) = get_prop(scope, this, "getPropertyValue")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                if let Some(res) = f.call(scope, this.into(), &[args.get(0)]) {
                    ReturnValue::from_function_callback_info(info).set(res);
                    return;
                }
            }
        }
        ReturnValue::from_function_callback_info(info).set(v8_str(scope, "").into());
        return;
    };
    let name_raw = args.get(0).to_rust_string_lossy(scope);
    let name_s = v8_str(scope, &name_raw);
    let k_str = call_global(scope, global, "_cssCamelToKebab", &[name_s.into()])
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let kv = v8_str(scope, &k_str);
    let raw = props
        .get(scope, kv.into())
        .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let formatted = format_css_color_read_value(&k_str, &raw);
    let out = v8_str(scope, &formatted);
    ReturnValue::from_function_callback_info(info).set(out.into());
}

unsafe extern "C" fn cb_css_decl_get_property_priority(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    if require_css_decl(scope, global, args.this()).is_none() {
        return;
    }
    let out = v8_str(scope, "");
    ReturnValue::from_function_callback_info(info).set(out.into());
}

unsafe extern "C" fn cb_css_decl_csstext_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let Some(raw) = require_css_decl(scope, global, this) else {
        return;
    };
    css_decl_pull(scope, raw);
    let text = get_prop(scope, raw, "_props")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .map(|p| serialize_css_props(scope, p))
        .unwrap_or_default();
    let out = v8_str(scope, &text);
    ReturnValue::from_function_callback_info(info).set(out.into());
}

unsafe extern "C" fn cb_css_decl_csstext_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let Some(raw) = require_css_decl(scope, global, this) else {
        return;
    };
    if let Some(props) =
        get_prop(scope, raw, "_props").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        parse_css_into(scope, global, props, args.get(0));
    }
    css_decl_push(scope, raw);
}

unsafe extern "C" fn cb_css_decl_length_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let Some(raw) = require_css_decl(scope, global, this) else {
        return;
    };
    css_decl_pull(scope, raw);
    let len = get_prop(scope, raw, "_props")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|p| p.get_own_property_names(scope, v8::GetPropertyNamesArgs::default()))
        .map(|k| k.length())
        .unwrap_or(0);
    let out = v8::Integer::new_from_unsigned(scope, len);
    ReturnValue::from_function_callback_info(info).set(out.into());
}

unsafe extern "C" fn cb_css_decl_item(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let Some(raw) = require_css_decl(scope, global, this) else {
        return;
    };
    css_decl_pull(scope, raw);
    let idx = args.get(0).uint32_value(scope);
    let out = idx
        .and_then(|i| {
            let props = get_prop(scope, raw, "_props")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
            let keys = props.get_own_property_names(scope, v8::GetPropertyNamesArgs::default())?;
            if i < keys.length() {
                keys.get_index(scope, i).map(|v| {
                    let s = v.to_rust_string_lossy(scope);
                    v8_str(scope, &s).into()
                })
            } else {
                None
            }
        })
        .unwrap_or_else(|| v8_str(scope, "").into());
    ReturnValue::from_function_callback_info(info).set(out);
}

pub fn install_css_style_decl(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(wm) = new_wm(scope, global) else {
        return;
    };
    install_hidden_val(scope, global, "__diting_cssDeclWm", wm.into());

    let ctrl = v8::Object::new(scope);
    let fl = v8::Boolean::new(scope, false);
    set_prop(scope, ctrl, "mint", fl.into());
    let ctrl_slot = alloc_patch_slot(scope, global, ctrl.into());
    let ctrl_v: Local<v8::Value> = v8::Integer::new(scope, ctrl_slot).into();

    let ctor = mk_ctor(scope, cb_css_decl_ctor, "CSSStyleDeclaration", 0, ctrl_v);
    if let Some(proto) = get_prop(scope, ctor.into(), "prototype")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        define_method_on(
            scope,
            proto,
            "setProperty",
            cb_css_decl_set_property,
            2,
            None,
        );
        define_method_on(
            scope,
            proto,
            "removeProperty",
            cb_css_decl_remove_property,
            1,
            None,
        );
        define_method_on(
            scope,
            proto,
            "getPropertyValue",
            cb_css_decl_get_property_value,
            1,
            None,
        );
        define_method_on(
            scope,
            proto,
            "getPropertyPriority",
            cb_css_decl_get_property_priority,
            0,
            None,
        );
        def_acc_data(
            scope,
            proto,
            "cssText",
            cb_css_decl_csstext_get,
            Some(cb_css_decl_csstext_set),
            None,
        );
        def_acc_data(scope, proto, "length", cb_css_decl_length_get, None, None);
        define_method_on(scope, proto, "item", cb_css_decl_item, 1, None);
        let _ = call_global(scope, global, "_markNativeProto", &[proto.into()]);
    }

    let f_new = mk_fn(scope, cb_new_css_decl, "_newCssDecl", 1, ctrl_v);
    let k = v8_str(scope, "__diting_newCssDecl");
    let mut d = v8::PropertyDescriptor::new_from_value_writable(f_new.into(), true);
    d.set_enumerable(false);
    d.set_configurable(true);
    let _ = global.define_property(scope, k.into(), &d);

    set_prop(scope, global, "CSSStyleDeclaration", ctor.into());
    install_hidden_val(scope, global, "_newCssDecl", f_new.into());
}
