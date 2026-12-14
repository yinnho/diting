//! Phase D1e-2: `FormData` constructor, prototype methods, and iterator helpers.
//! Split partner of `blob_form_d1e.rs`.

use v8::{self, FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{
    call_global, call_method, collect_iterable, get_prop, make_pair_iterator, set_prop, v8_str,
};
use super::convert::{throw_dom_exception, throw_type_error};
use super::finalize_window::make_native_fn;
use super::form_validation_d1k::fieldset_disabled;
use super::notification_api::call_event_state_trusted;
use super::tail_chrome157::make_ctor;
use super::tail_dom_canvas::define_method_on;
use super::value_families::is_instance_of_global;

pub(super) fn form_data_push_pair(
    scope: &mut v8::PinScope<'_, '_>,
    arr: Local<'_, v8::Array>,
    name: Local<'_, v8::Value>,
    val: Local<'_, v8::Value>,
) {
    let idx = arr.length();
    let pair = v8::Array::new_with_elements(scope, &[name, val]);
    let _ = arr.set_index(scope, idx, pair.into());
}

fn form_data_coerce_val<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    val: Local<'s, v8::Value>,
    filename: Local<'_, v8::Value>,
    has_filename: bool,
    meth: &str,
) -> Option<Local<'s, v8::Value>> {
    let is_blob = val.is_object() && is_instance_of_global(scope, global, val, "Blob");
    if has_filename && !is_blob {
        throw_type_error(
            scope,
            &format!(
                "Failed to execute '{meth}' on 'FormData': parameter 2 is not of type 'Blob'."
            ),
        );
        return None;
    }
    if is_blob {
        let is_file = is_instance_of_global(scope, global, val, "File");
        if !filename.is_undefined() || !is_file {
            let file_ctor_v = get_prop(scope, global, "File")?;
            let file_ctor = Local::<v8::Function>::try_from(file_ctor_v).ok()?;
            let parts = v8::Array::new_with_elements(scope, &[val]);
            let fname_s = if !filename.is_undefined() {
                filename.to_string(scope)?
            } else {
                v8_str(scope, "blob")
            };
            let opts = v8::Object::new(scope);
            if let Ok(v_obj) = Local::<v8::Object>::try_from(val) {
                if let Some(ty) = get_prop(scope, v_obj, "type") {
                    set_prop(scope, opts, "type", ty);
                }
                if is_file {
                    if let Some(lm) = get_prop(scope, v_obj, "lastModified") {
                        set_prop(scope, opts, "lastModified", lm);
                    }
                }
            }
            let f = file_ctor.new_instance(scope, &[parts.into(), fname_s.into(), opts.into()])?;
            return Some(f.into());
        }
        return Some(val);
    }
    Some(val.to_string(scope)?.into())
}

const MAX_FD_ENTRIES: usize = 65_536;
const FD_DENSE_LIMIT: u32 = 4_096;

/// Collect live `[name, value]` entries from FormData's `_d` array without
/// iterating billions of holes or over-allocating if page JS mutated `_d.length`
/// to a giant sparse value.
fn fd_collect_entries<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    d: Local<'_, v8::Array>,
) -> Vec<Local<'s, v8::Value>> {
    let len = d.length();
    if len <= FD_DENSE_LIMIT {
        let mut out = Vec::with_capacity(len as usize);
        for i in 0..len {
            if let Some(v) = d.get_index(scope, i) {
                if !v.is_undefined() {
                    out.push(v);
                }
            }
        }
        return out;
    }
    let Some(keys) = d.get_own_property_names(scope, v8::GetPropertyNamesArgs::default()) else {
        return Vec::new();
    };
    let n = (keys.length() as usize).min(MAX_FD_ENTRIES);
    let mut out = Vec::with_capacity(n.min(4_096));
    for i in 0..n {
        if (i & 1023) == 1023 && scope.is_execution_terminating() {
            break;
        }
        let Some(k) = keys.get_index(scope, i as u32) else {
            continue;
        };
        let ks = k.to_rust_string_lossy(scope);
        let Ok(idx) = ks.parse::<u32>() else {
            continue;
        };
        if idx >= len {
            continue;
        }
        if let Some(v) = d.get_index(scope, idx) {
            if !v.is_undefined() {
                out.push(v);
            }
        }
    }
    out
}

fn clone_fd_pairs<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    src: Local<'_, v8::Array>,
) -> Local<'s, v8::Array> {
    let entries = fd_collect_entries(scope, src);
    let out = v8::Array::new(scope, entries.len() as i32);
    let mut out_i = 0u32;
    for p_v in entries {
        if let Ok(p) = Local::<v8::Object>::try_from(p_v) {
            let k = p
                .get_index(scope, 0)
                .unwrap_or_else(|| v8::undefined(scope).into());
            let v = p
                .get_index(scope, 1)
                .unwrap_or_else(|| v8::undefined(scope).into());
            let pair = v8::Array::new_with_elements(scope, &[k, v]);
            let _ = out.set_index(scope, out_i, pair.into());
            out_i += 1;
        }
    }
    if out_i < out.length() {
        let lk = v8_str(scope, "length");
        let lv = v8::Integer::new_from_unsigned(scope, out_i);
        let _ = out.set(scope, lk.into(), lv.into());
    }
    out
}

pub(super) unsafe extern "C" fn cb_form_data_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    if !args.is_construct_call() {
        throw_type_error(
            scope,
            "Class constructor FormData cannot be invoked without 'new'",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let d = v8::Array::new(scope, 0);
    set_prop(scope, this, "_d", d.into());

    let form_v = args.get(0);
    if form_v.is_undefined() {
        rv.set(this.into());
        return;
    }
    let is_html_form = form_v.is_object()
        && !form_v.is_null()
        && is_instance_of_global(scope, global, form_v, "HTMLFormElement");
    if !is_html_form {
        throw_type_error(
            scope,
            "Failed to construct 'FormData': parameter 1 is not of type 'HTMLFormElement'.",
        );
        return;
    }
    let ck_name = v8_str(scope, "__diting_form_constructing_entry_list");
    let constructing_key = v8::Private::for_api(scope, Some(ck_name));
    if let Ok(form_obj) = Local::<v8::Object>::try_from(form_v) {
        if form_obj
            .get_private(scope, constructing_key)
            .is_some_and(|v| v.boolean_value(scope))
        {
            throw_dom_exception(
                scope,
                "Failed to construct 'FormData': The form is already constructing the entry list.",
                "InvalidStateError",
            );
            return;
        }
    }
    if let Ok(form_obj) = Local::<v8::Object>::try_from(form_v) {
        if let Some(els_v) = get_prop(scope, form_obj, "elements") {
            if let Ok(els) = Local::<v8::Object>::try_from(els_v) {
                let len = get_prop(scope, els, "length")
                    .and_then(|v| v.uint32_value(scope))
                    .unwrap_or(0);
                for i in 0..len {
                    let Some(el_v) = els.get_index(scope, i) else {
                        continue;
                    };
                    let Ok(el) = Local::<v8::Object>::try_from(el_v) else {
                        continue;
                    };
                    if super::face_d1q::is_face(scope, el) {
                        super::face_d1q::face_append_form_data(scope, el, d);
                        continue;
                    }
                    let Some(name_v) = get_prop(scope, el, "name") else {
                        continue;
                    };
                    if !name_v.boolean_value(scope) {
                        continue;
                    }
                    if get_prop(scope, el, "disabled").is_some_and(|v| v.boolean_value(scope))
                        || fieldset_disabled(scope, el)
                    {
                        continue;
                    }
                    // Controls inside <datalist> are barred from form submission.
                    let mut in_datalist = false;
                    let mut anc = get_prop(scope, el, "parentNode")
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
                    let mut steps = 0usize;
                    while let Some(p) = anc {
                        if steps >= 16_384
                            || ((steps & 0x3ff) == 0 && scope.is_execution_terminating())
                        {
                            break;
                        }
                        steps += 1;
                        if get_prop(scope, p, "localName")
                            .is_some_and(|v| v.to_rust_string_lossy(scope) == "datalist")
                        {
                            in_datalist = true;
                            break;
                        }
                        anc = get_prop(scope, p, "parentNode")
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
                    }
                    if in_datalist {
                        continue;
                    }
                    let tag = get_prop(scope, el, "tagName")
                        .filter(|v| v.boolean_value(scope))
                        .and_then(|v| v.to_string(scope))
                        .map(|s| s.to_rust_string_lossy(scope).to_ascii_uppercase())
                        .unwrap_or_default();
                    if tag == "FIELDSET" || tag == "OBJECT" {
                        continue;
                    }
                    let ty = get_prop(scope, el, "type")
                        .filter(|v| v.boolean_value(scope))
                        .and_then(|v| v.to_string(scope))
                        .map(|s| s.to_rust_string_lossy(scope).to_ascii_lowercase())
                        .unwrap_or_default();
                    if matches!(ty.as_str(), "submit" | "button" | "reset" | "image") {
                        continue;
                    }
                    if (ty == "checkbox" || ty == "radio")
                        && !get_prop(scope, el, "checked").is_some_and(|v| v.boolean_value(scope))
                    {
                        continue;
                    }
                    if ty == "file" {
                        let fl = get_prop(scope, el, "files");
                        let fl_len = fl
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                            .and_then(|o| get_prop(scope, o, "length"))
                            .and_then(|v| v.uint32_value(scope))
                            .unwrap_or(0);
                        let mut pushed_files = false;
                        if fl_len > 0 {
                            if let Some(fl_v) = fl {
                                if let Some(files) = collect_iterable(scope, fl_v) {
                                    for f in files {
                                        form_data_push_pair(scope, d, name_v, f);
                                    }
                                    pushed_files = true;
                                }
                            }
                        }
                        if !pushed_files {
                            if let Some(fc) = get_prop(scope, global, "File")
                                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                            {
                                let empty = v8::Array::new(scope, 0);
                                let empty_name = v8_str(scope, "");
                                let opts = v8::Object::new(scope);
                                let oct = v8_str(scope, "application/octet-stream");
                                set_prop(scope, opts, "type", oct.into());
                                if let Some(f) = fc.new_instance(
                                    scope,
                                    &[empty.into(), empty_name.into(), opts.into()],
                                ) {
                                    form_data_push_pair(scope, d, name_v, f.into());
                                }
                            }
                        }
                        continue;
                    }
                    if tag == "SELECT" {
                        if let Some(so_v) = get_prop(scope, el, "selectedOptions") {
                            if so_v.boolean_value(scope) {
                                if let Some(opts) = collect_iterable(scope, so_v) {
                                    if !opts.is_empty() {
                                        for opt in opts {
                                            let ov = Local::<v8::Object>::try_from(opt)
                                                .ok()
                                                .and_then(|o| get_prop(scope, o, "value"))
                                                .filter(|v| !v.is_null_or_undefined())
                                                .and_then(|v| v.to_string(scope))
                                                .unwrap_or_else(|| v8_str(scope, ""));
                                            form_data_push_pair(scope, d, name_v, ov.into());
                                        }
                                        continue;
                                    }
                                }
                            }
                        }
                    }
                    let val_s = get_prop(scope, el, "value")
                        .filter(|v| !v.is_null_or_undefined())
                        .and_then(|v| v.to_string(scope))
                        .unwrap_or_else(|| v8_str(scope, ""));
                    form_data_push_pair(scope, d, name_v, val_s.into());
                }
            }
        }
    }
    let sub_v = args.get(1);
    if let Ok(sub) = Local::<v8::Object>::try_from(sub_v) {
        if let Some(sname) = get_prop(scope, sub, "name") {
            if sname.boolean_value(scope) {
                let sval = get_prop(scope, sub, "value")
                    .filter(|v| !v.is_null_or_undefined())
                    .and_then(|v| v.to_string(scope))
                    .unwrap_or_else(|| v8_str(scope, ""));
                form_data_push_pair(scope, d, sname, sval.into());
            }
        }
    }
    let _ = call_global(scope, global, "__hideOwn", &[this.into()]);
    if let Ok(form_obj) = Local::<v8::Object>::try_from(form_v) {
        let t_val = v8::Boolean::new(scope, true);
        let f_val = v8::Boolean::new(scope, false);
        let _ = form_obj.set_private(scope, constructing_key, t_val.into());

        // HTML spec "construct the entry list": fire a trusted FormDataEvent
        // carrying an independent FormData instance, then copy its entries out.
        let ev_fd_opt = get_prop(scope, global, "FormData")
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            .and_then(|fd_ctor| fd_ctor.new_instance(scope, &[]));
        if let (Some(ev_fd), Some(fde_ctor)) = (
            ev_fd_opt,
            get_prop(scope, global, "FormDataEvent")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
        ) {
            let copied = clone_fd_pairs(scope, d);
            set_prop(scope, ev_fd, "_d", copied.into());
            let _ = call_global(scope, global, "__hideOwn", &[ev_fd.into()]);

            let ev_type = v8_str(scope, "formdata");
            let init = v8::Object::new(scope);
            let bubbles = v8::Boolean::new(scope, true);
            let cancelable = v8::Boolean::new(scope, false);
            set_prop(scope, init, "bubbles", bubbles.into());
            set_prop(scope, init, "cancelable", cancelable.into());
            set_prop(scope, init, "formData", ev_fd.into());
            if let Some(ev) = fde_ctor.new_instance(scope, &[ev_type.into(), init.into()]) {
                call_event_state_trusted(scope, global, ev.into());
                let _ = call_method(scope, form_obj, "dispatchEvent", &[ev.into()]);
            }
            if let Some(ev_d) =
                get_prop(scope, ev_fd, "_d").and_then(|v| Local::<v8::Array>::try_from(v).ok())
            {
                let final_d = clone_fd_pairs(scope, ev_d);
                set_prop(scope, this, "_d", final_d.into());
            }
        }
        let _ = form_obj.set_private(scope, constructing_key, f_val.into());
    }
    rv.set(this.into());
}

fn get_fd_array<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Array>> {
    let dk = v8_str(scope, "_d");
    if this.has_own_property(scope, dk.into()) != Some(true) {
        throw_type_error(scope, "Illegal invocation");
        return None;
    }
    let v = this.get(scope, dk.into())?;
    let Ok(arr) = Local::<v8::Array>::try_from(v) else {
        throw_type_error(scope, "Illegal invocation");
        return None;
    };
    Some(arr)
}

fn require_fd_args(scope: &mut v8::PinScope<'_, '_>, argc: i32, need: i32, meth: &str) -> bool {
    if argc < need {
        let s = if need > 1 { "s" } else { "" };
        throw_type_error(
            scope,
            &format!(
                "Failed to execute '{meth}' on 'FormData': {need} argument{s} required, but only {argc} present."
            ),
        );
        return false;
    }
    true
}

pub(super) unsafe extern "C" fn cb_fd_append(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(d) = get_fd_array(scope, args.this()) else {
        return;
    };
    if !require_fd_args(scope, args.length(), 2, "append") {
        return;
    }
    let Some(k) = args.get(0).to_string(scope) else {
        return;
    };
    let Some(v) = form_data_coerce_val(
        scope,
        global,
        args.get(1),
        args.get(2),
        args.length() >= 3,
        "append",
    ) else {
        return;
    };
    form_data_push_pair(scope, d, k.into(), v);
}

pub(super) unsafe extern "C" fn cb_fd_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let Some(d) = get_fd_array(scope, this) else {
        return;
    };
    if !require_fd_args(scope, args.length(), 2, "set") {
        return;
    }
    let Some(k) = args.get(0).to_string(scope) else {
        return;
    };
    let k_rs = k.to_rust_string_lossy(scope);
    let Some(v) = form_data_coerce_val(
        scope,
        global,
        args.get(1),
        args.get(2),
        args.length() >= 3,
        "set",
    ) else {
        return;
    };
    let entries = fd_collect_entries(scope, d);
    let mut replaced = false;
    let mut kept = Vec::with_capacity(entries.len().min(4_096) + 1);
    for p_v in entries {
        if let Ok(p) = Local::<v8::Object>::try_from(p_v) {
            if let Some(pk) = p.get_index(scope, 0) {
                if pk.to_rust_string_lossy(scope) == k_rs {
                    if !replaced {
                        let pair = v8::Array::new_with_elements(scope, &[k.into(), v]);
                        kept.push(pair.into());
                        replaced = true;
                    }
                    continue;
                }
            }
        }
        kept.push(p_v);
    }
    if !replaced {
        let pair = v8::Array::new_with_elements(scope, &[k.into(), v]);
        kept.push(pair.into());
    }
    let new_len = kept.len() as u32;
    for (i, item) in kept.into_iter().enumerate() {
        let _ = d.set_index(scope, i as u32, item);
    }
    let lk = v8_str(scope, "length");
    let lv = v8::Integer::new_from_unsigned(scope, new_len);
    let _ = d.set(scope, lk.into(), lv.into());
}

pub(super) unsafe extern "C" fn cb_fd_delete(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let Some(d) = get_fd_array(scope, this) else {
        return;
    };
    if !require_fd_args(scope, args.length(), 1, "delete") {
        return;
    }
    let Some(ks) = args.get(0).to_string(scope) else {
        return;
    };
    let k_rs = ks.to_rust_string_lossy(scope);
    let entries = fd_collect_entries(scope, d);
    let mut kept = Vec::with_capacity(entries.len().min(4_096));
    for p_v in entries {
        if let Ok(p) = Local::<v8::Object>::try_from(p_v) {
            if let Some(pk) = p.get_index(scope, 0) {
                if pk.to_rust_string_lossy(scope) != k_rs {
                    kept.push(p_v);
                }
            }
        }
    }
    let new_len = kept.len() as u32;
    for (i, item) in kept.into_iter().enumerate() {
        let _ = d.set_index(scope, i as u32, item);
    }
    let lk = v8_str(scope, "length");
    let lv = v8::Integer::new_from_unsigned(scope, new_len);
    let _ = d.set(scope, lk.into(), lv.into());
}

pub(super) unsafe extern "C" fn cb_fd_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let Some(d) = get_fd_array(scope, args.this()) else {
        return;
    };
    if !require_fd_args(scope, args.length(), 1, "get") {
        return;
    };
    let Some(ks) = args.get(0).to_string(scope) else {
        return;
    };
    let k_rs = ks.to_rust_string_lossy(scope);
    for p_v in fd_collect_entries(scope, d) {
        if let Ok(p) = Local::<v8::Object>::try_from(p_v) {
            if let Some(pk) = p.get_index(scope, 0) {
                if pk.to_rust_string_lossy(scope) == k_rs {
                    if let Some(pv) = p.get_index(scope, 1) {
                        rv.set(pv);
                        return;
                    }
                }
            }
        }
    }
    rv.set_null();
}

pub(super) unsafe extern "C" fn cb_fd_get_all(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let Some(d) = get_fd_array(scope, args.this()) else {
        return;
    };
    if !require_fd_args(scope, args.length(), 1, "getAll") {
        return;
    };
    let Some(ks) = args.get(0).to_string(scope) else {
        return;
    };
    let k_rs = ks.to_rust_string_lossy(scope);
    let mut out = Vec::new();
    for p_v in fd_collect_entries(scope, d) {
        if let Ok(p) = Local::<v8::Object>::try_from(p_v) {
            if let Some(pk) = p.get_index(scope, 0) {
                if pk.to_rust_string_lossy(scope) == k_rs {
                    if let Some(pv) = p.get_index(scope, 1) {
                        out.push(pv);
                    }
                }
            }
        }
    }
    rv.set(v8::Array::new_with_elements(scope, &out).into());
}

pub(super) unsafe extern "C" fn cb_fd_has(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let Some(d) = get_fd_array(scope, args.this()) else {
        return;
    };
    if !require_fd_args(scope, args.length(), 1, "has") {
        return;
    };
    let Some(ks) = args.get(0).to_string(scope) else {
        return;
    };
    let k_rs = ks.to_rust_string_lossy(scope);
    for p_v in fd_collect_entries(scope, d) {
        if let Ok(p) = Local::<v8::Object>::try_from(p_v) {
            if let Some(pk) = p.get_index(scope, 0) {
                if pk.to_rust_string_lossy(scope) == k_rs {
                    rv.set_bool(true);
                    return;
                }
            }
        }
    }
    rv.set_bool(false);
}

pub(super) unsafe extern "C" fn cb_fd_entries(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let Some(d) = get_fd_array(scope, args.this()) else {
        return;
    };
    rv.set(make_pair_iterator(scope, d.into(), 0).into());
}

pub(super) unsafe extern "C" fn cb_fd_keys(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let Some(d) = get_fd_array(scope, args.this()) else {
        return;
    };
    rv.set(make_pair_iterator(scope, d.into(), 1).into());
}

pub(super) unsafe extern "C" fn cb_fd_values(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let Some(d) = get_fd_array(scope, args.this()) else {
        return;
    };
    rv.set(make_pair_iterator(scope, d.into(), 2).into());
}

pub(super) unsafe extern "C" fn cb_call_entries(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    if let Some(res) = call_method(scope, args.this(), "entries", &[]) {
        rv.set(res);
    }
}

pub(super) unsafe extern "C" fn cb_fd_for_each(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let Ok(cb) = Local::<v8::Function>::try_from(args.get(0)) else {
        throw_type_error(scope, "callback is not a function");
        return;
    };
    let this_arg = args.get(1);
    let Some(d) = get_fd_array(scope, this) else {
        return;
    };
    for p_v in fd_collect_entries(scope, d) {
        if let Ok(p) = Local::<v8::Object>::try_from(p_v) {
            let k = p
                .get_index(scope, 0)
                .unwrap_or_else(|| v8::undefined(scope).into());
            let v = p
                .get_index(scope, 1)
                .unwrap_or_else(|| v8::undefined(scope).into());
            if cb.call(scope, this_arg, &[v, k, this.into()]).is_none() {
                return;
            }
        }
    }
}

pub fn install_form_data(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    if get_prop(scope, global, "FormData").is_some_and(|v| v.boolean_value(scope)) {
        return;
    }
    let Some(ctor) = make_ctor(scope, cb_form_data_ctor, "FormData", 2, None) else {
        return;
    };
    let proto = get_prop(scope, ctor.into(), "prototype")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .unwrap();
    define_method_on(scope, proto, "append", cb_fd_append, 3, None);
    define_method_on(scope, proto, "set", cb_fd_set, 3, None);
    define_method_on(scope, proto, "delete", cb_fd_delete, 1, None);
    define_method_on(scope, proto, "get", cb_fd_get, 1, None);
    define_method_on(scope, proto, "getAll", cb_fd_get_all, 1, None);
    define_method_on(scope, proto, "has", cb_fd_has, 1, None);
    define_method_on(scope, proto, "entries", cb_fd_entries, 0, None);
    define_method_on(scope, proto, "keys", cb_fd_keys, 0, None);
    define_method_on(scope, proto, "values", cb_fd_values, 0, None);
    define_method_on(scope, proto, "forEach", cb_fd_for_each, 2, None);

    if let Some(iter_fn) = make_native_fn(scope, cb_call_entries, "[Symbol.iterator]", 0, None) {
        let sym = v8::Symbol::get_iterator(scope);
        let mut desc = v8::PropertyDescriptor::new_from_value_writable(iter_fn.into(), true);
        desc.set_enumerable(false);
        desc.set_configurable(true);
        let _ = proto.define_property(scope, sym.into(), &desc);
    }

    set_prop(scope, global, "FormData", ctor.into());
}

/// Resolve a `<form accept-charset>` attribute to its canonical submission
/// encoding name per HTML §4.10.21.4 (defaults to `"UTF-8"`).
pub(super) fn resolve_form_charset(accept_charset: Option<&str>) -> &'static str {
    let Some(raw) = accept_charset else {
        return "UTF-8";
    };
    for tok in raw.split(|c: char| c.is_ascii_whitespace() || c == ',') {
        let t = tok.trim().to_ascii_lowercase();
        if t.is_empty() {
            continue;
        }
        match t.as_str() {
            "utf-8" | "utf8" | "unicode-1-1-utf-8" => return "UTF-8",
            "windows-1252" | "iso-8859-1" | "latin1" | "l1" | "ascii" | "us-ascii" | "cp1252" => {
                return "windows-1252";
            }
            "x-user-defined" => return "x-user-defined",
            "iso-2022-jp" | "csiso2022jp" => return "ISO-2022-JP",
            _ => {}
        }
    }
    "UTF-8"
}

/// Normalize form field line breaks (`\r\n`, `\r`, `\n`) to CRLF per HTML §4.10.21.7.
pub(super) fn normalize_form_crlf(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\r' {
            out.push_str("\r\n");
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
        } else if c == '\n' {
            out.push_str("\r\n");
        } else {
            out.push(c);
        }
    }
    out
}

fn cp1252_byte(ch: char) -> Option<u8> {
    let cp = ch as u32;
    if cp <= 0x7F || (0xA0..=0xFF).contains(&cp) {
        return Some(cp as u8);
    }
    match ch {
        '\u{20AC}' => Some(0x80),
        '\u{201A}' => Some(0x82),
        '\u{0192}' => Some(0x83),
        '\u{201E}' => Some(0x84),
        '\u{2026}' => Some(0x85),
        '\u{2020}' => Some(0x86),
        '\u{2021}' => Some(0x87),
        '\u{02C6}' => Some(0x88),
        '\u{2030}' => Some(0x89),
        '\u{0160}' => Some(0x8A),
        '\u{2039}' => Some(0x8B),
        '\u{0152}' => Some(0x8C),
        '\u{017D}' => Some(0x8E),
        '\u{2018}' => Some(0x91),
        '\u{2019}' => Some(0x92),
        '\u{201C}' => Some(0x93),
        '\u{201D}' => Some(0x94),
        '\u{2022}' => Some(0x95),
        '\u{2013}' => Some(0x96),
        '\u{2014}' => Some(0x97),
        '\u{02DC}' => Some(0x98),
        '\u{2122}' => Some(0x99),
        '\u{0161}' => Some(0x9A),
        '\u{203A}' => Some(0x9B),
        '\u{0153}' => Some(0x9C),
        '\u{017E}' => Some(0x9E),
        '\u{0178}' => Some(0x9F),
        _ => None,
    }
}

/// Encode a form field name, filename, or value in `charset` using HTML
/// numeric character reference (`&#N;`) replacement for unencodable scalars.
pub(super) fn encode_form_bytes(s: &str, charset: &str) -> Vec<u8> {
    match charset {
        "windows-1252" => {
            let mut out = Vec::with_capacity(s.len());
            for ch in s.chars() {
                if let Some(b) = cp1252_byte(ch) {
                    out.push(b);
                } else {
                    out.extend_from_slice(format!("&#{};", ch as u32).as_bytes());
                }
            }
            out
        }
        "x-user-defined" => {
            let mut out = Vec::with_capacity(s.len());
            for ch in s.chars() {
                let cp = ch as u32;
                if cp <= 0x7F {
                    out.push(cp as u8);
                } else if (0xF780..=0xF7FF).contains(&cp) {
                    out.push((cp - 0xF700) as u8);
                } else {
                    out.extend_from_slice(format!("&#{cp};").as_bytes());
                }
            }
            out
        }
        _ => s.as_bytes().to_vec(),
    }
}

/// Escape `\r`, `\n`, and `"` inside a multipart/form-data Content-Disposition
/// `name` or `filename` parameter after charset encoding (HTML §4.10.21.7).
pub(super) fn esc_mp_bytes(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len());
    for &b in raw {
        match b {
            b'\r' => out.extend_from_slice(b"%0D"),
            b'\n' => out.extend_from_slice(b"%0A"),
            b'"' => out.extend_from_slice(b"%22"),
            _ => out.push(b),
        }
    }
    out
}
