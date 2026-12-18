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

/// Convert a JS value to a WebIDL `USVString` (replacing lone UTF-16 surrogates
/// with U+FFFD).
fn to_usv_str<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    val: Local<'_, v8::Value>,
) -> Option<(Local<'s, v8::String>, String)> {
    let raw = val.to_string(scope)?;
    let s = raw.to_rust_string_lossy(scope);
    Some((v8_str(scope, &s), s))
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
                to_usv_str(scope, filename)?.0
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
    Some(to_usv_str(scope, val)?.0.into())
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
    // Validate optional `submitter` (arg 1) per WHATWG XHR §5.1 / HTML §4.10.21.4.
    let sub_v = args.get(1);
    let mut validated_sub: Option<(Local<v8::Object>, String, String)> = None;
    if !sub_v.is_null_or_undefined() {
        let is_html_el =
            sub_v.is_object() && is_instance_of_global(scope, global, sub_v, "HTMLElement");
        if !is_html_el {
            throw_type_error(
                scope,
                "Failed to construct 'FormData': parameter 2 is not of type 'HTMLElement'.",
            );
            return;
        }
        let Ok(sub_obj) = Local::<v8::Object>::try_from(sub_v) else {
            return;
        };
        let stag = get_prop(scope, sub_obj, "tagName")
            .filter(|v| v.boolean_value(scope))
            .and_then(|v| v.to_string(scope))
            .map(|s| s.to_rust_string_lossy(scope).to_ascii_uppercase())
            .unwrap_or_default();
        let sty = get_prop(scope, sub_obj, "type")
            .filter(|v| v.boolean_value(scope))
            .and_then(|v| v.to_string(scope))
            .map(|s| s.to_rust_string_lossy(scope).to_ascii_lowercase())
            .unwrap_or_default();
        let is_submit_btn = (stag == "BUTTON" && (sty.is_empty() || sty == "submit"))
            || (stag == "INPUT" && (sty == "submit" || sty == "image"));
        if !is_submit_btn {
            throw_type_error(
                scope,
                "Failed to construct 'FormData': The specified element is not a submit button.",
            );
            return;
        }
        let owned = get_prop(scope, sub_obj, "form").is_some_and(|fv| fv.strict_equals(form_v));
        if !owned {
            throw_dom_exception(
                scope,
                "Failed to construct 'FormData': The specified element is not owned by this form element.",
                "NotFoundError",
            );
            return;
        }
        validated_sub = Some((sub_obj, stag, sty));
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
    let emit_submitter = |sc: &mut v8::PinScope<'_, '_>,
                          d_arr: Local<'_, v8::Array>,
                          sub: Local<'_, v8::Object>,
                          stag: &str,
                          sty: &str| {
        if get_prop(sc, sub, "disabled").is_some_and(|v| v.boolean_value(sc))
            || fieldset_disabled(sc, sub)
            || is_in_datalist(sc, sub)
        {
            return;
        }
        let name_s = get_prop(sc, sub, "name")
            .filter(|v| !v.is_null_or_undefined())
            .and_then(|v| to_usv_str(sc, v))
            .map(|(_, s)| s)
            .unwrap_or_default();
        if stag == "INPUT" && sty == "image" {
            let (kx, ky) = if name_s.is_empty() {
                ("x".to_string(), "y".to_string())
            } else {
                (format!("{name_s}.x"), format!("{name_s}.y"))
            };
            let zero_s = v8_str(sc, "0");
            let kx_v = v8_str(sc, &kx);
            let ky_v = v8_str(sc, &ky);
            form_data_push_pair(sc, d_arr, kx_v.into(), zero_s.into());
            form_data_push_pair(sc, d_arr, ky_v.into(), zero_s.into());
            return;
        }
        if !name_s.is_empty() {
            let sname_v = v8_str(sc, &name_s);
            let sval_v = get_prop(sc, sub, "value")
                .filter(|v| !v.is_null_or_undefined())
                .and_then(|v| to_usv_str(sc, v))
                .map(|(js, _)| js)
                .unwrap_or_else(|| v8_str(sc, ""));
            form_data_push_pair(sc, d_arr, sname_v.into(), sval_v.into());
            append_dirname_if_applicable(sc, d_arr, sub, stag, sty);
        }
    };
    let mut sub_emitted = false;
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
                    if let Some((sub, ref stag, ref sty)) = validated_sub {
                        if !sub_emitted {
                            if el.strict_equals(sub.into()) {
                                emit_submitter(scope, d, sub, stag, sty);
                                sub_emitted = true;
                                continue;
                            }
                            if stag == "INPUT" && sty == "image" {
                                let pos = call_method(
                                    scope,
                                    sub,
                                    "compareDocumentPosition",
                                    &[el.into()],
                                )
                                .and_then(|v| v.uint32_value(scope))
                                .unwrap_or(0);
                                if (pos & 4) != 0 {
                                    emit_submitter(scope, d, sub, stag, sty);
                                    sub_emitted = true;
                                }
                            }
                        }
                    }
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
                    if is_in_datalist(scope, el) {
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
                    let (name_usv, name_str) = to_usv_str(scope, name_v)
                        .unwrap_or_else(|| (v8_str(scope, ""), String::new()));
                    let name_v: Local<v8::Value> = name_usv.into();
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
                                                .and_then(|v| to_usv_str(scope, v))
                                                .map(|(js, _)| js)
                                                .unwrap_or_else(|| v8_str(scope, ""));
                                            form_data_push_pair(scope, d, name_v, ov.into());
                                        }
                                        continue;
                                    }
                                }
                            }
                        }
                    }
                    let val_s = if tag == "INPUT"
                        && ty == "hidden"
                        && name_str.eq_ignore_ascii_case("_charset_")
                    {
                        let sk_name = v8_str(scope, "__diting_form_submitting");
                        let sub_key = v8::Private::for_api(scope, Some(sk_name));
                        let is_submitting = form_obj
                            .get_private(scope, sub_key)
                            .is_some_and(|v| v.boolean_value(scope));
                        if is_submitting {
                            v8_str(scope, "")
                        } else {
                            v8_str(scope, "UTF-8")
                        }
                    } else {
                        let raw_val = get_prop(scope, el, "value")
                            .filter(|v| !v.is_null_or_undefined())
                            .and_then(|v| to_usv_str(scope, v));
                        if tag == "TEXTAREA"
                            && super::svg_values_d1q::el_get_attr(scope, el, "wrap")
                                .is_some_and(|w| w.eq_ignore_ascii_case("hard"))
                        {
                            let s = raw_val.map(|(_, s)| s).unwrap_or_default();
                            let cols = super::svg_values_d1q::el_get_attr(scope, el, "cols")
                                .and_then(|c| c.trim().parse::<usize>().ok())
                                .filter(|&n| n > 0)
                                .unwrap_or(20);
                            let wrapped =
                                super::html_form_submit_d2::hard_wrap_textarea_value(&s, cols);
                            v8_str(scope, &wrapped)
                        } else {
                            raw_val
                                .map(|(js, _)| js)
                                .unwrap_or_else(|| v8_str(scope, ""))
                        }
                    };
                    form_data_push_pair(scope, d, name_v, val_s.into());
                    append_dirname_if_applicable(scope, d, el, &tag, &ty);
                }
            }
        }
    }
    if let Some((sub, ref stag, ref sty)) = validated_sub {
        if !sub_emitted {
            emit_submitter(scope, d, sub, stag, sty);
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

pub(super) unsafe extern "C" fn cb_fd_append(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if !super::finalize_ladders::check_min_args(scope, args.length(), 2, "FormData", "append") {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let Some(d) = get_fd_array(scope, args.this()) else {
        return;
    };
    let Some((k, _)) = to_usv_str(scope, args.get(0)) else {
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
    if !super::finalize_ladders::check_min_args(scope, args.length(), 2, "FormData", "set") {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let Some(d) = get_fd_array(scope, this) else {
        return;
    };
    let Some((k, k_rs)) = to_usv_str(scope, args.get(0)) else {
        return;
    };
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
    if !super::finalize_ladders::check_min_args(scope, args.length(), 1, "FormData", "delete") {
        return;
    }
    let this = args.this();
    let Some(d) = get_fd_array(scope, this) else {
        return;
    };
    let Some((_, k_rs)) = to_usv_str(scope, args.get(0)) else {
        return;
    };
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
    if !super::finalize_ladders::check_min_args(scope, args.length(), 1, "FormData", "get") {
        return;
    }
    let Some(d) = get_fd_array(scope, args.this()) else {
        return;
    };
    let Some((_, k_rs)) = to_usv_str(scope, args.get(0)) else {
        return;
    };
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
    if !super::finalize_ladders::check_min_args(scope, args.length(), 1, "FormData", "getAll") {
        return;
    }
    let Some(d) = get_fd_array(scope, args.this()) else {
        return;
    };
    let Some((_, k_rs)) = to_usv_str(scope, args.get(0)) else {
        return;
    };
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
    if !super::finalize_ladders::check_min_args(scope, args.length(), 1, "FormData", "has") {
        return;
    }
    let Some(d) = get_fd_array(scope, args.this()) else {
        return;
    };
    let Some((_, k_rs)) = to_usv_str(scope, args.get(0)) else {
        return;
    };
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
    if !super::finalize_ladders::check_min_args(scope, args.length(), 1, "FormData", "forEach") {
        return;
    }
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
    super::finalize_ladders::mark_proto_self_arity_batch(
        scope,
        proto,
        "FormData",
        &[
            ("append", 2, false),
            ("set", 2, false),
            ("delete", 1, false),
            ("get", 1, false),
            ("getAll", 1, false),
            ("has", 1, false),
            ("forEach", 1, false),
        ],
    );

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

pub(super) fn read_control_val(
    scope: &mut v8::PinScope<'_, '_>,
    f: Local<'_, v8::Object>,
    tag: &str,
) -> String {
    if tag == "select" {
        if let Some(v) = get_prop(scope, f, "value")
            .filter(|x| !x.is_null_or_undefined())
            .and_then(|x| x.to_string(scope))
        {
            return v.to_rust_string_lossy(scope);
        }
        return String::new();
    }
    if tag == "textarea" {
        if let Some(v) = get_prop(scope, f, "value")
            .filter(|x| !x.is_null_or_undefined())
            .and_then(|x| x.to_string(scope))
        {
            return v.to_rust_string_lossy(scope);
        }
        return get_prop(scope, f, "textContent")
            .filter(|x| !x.is_null_or_undefined())
            .and_then(|x| x.to_string(scope))
            .map(|s| s.to_rust_string_lossy(scope))
            .unwrap_or_default();
    }
    if let Some(v) = get_prop(scope, f, "value").filter(|x| !x.is_undefined()) {
        return v
            .to_string(scope)
            .map(|s| s.to_rust_string_lossy(scope))
            .unwrap_or_default();
    }
    let vk = v8_str(scope, "value");
    call_method(scope, f, "getAttribute", &[vk.into()])
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default()
}

/// Unicode Bidi strong directionality check (R / AL vs L) for `dir="auto"`.
fn first_strong_dir(s: &str) -> Option<&'static str> {
    for ch in s.chars() {
        let cp = ch as u32;
        // R / AL (Hebrew, Arabic, Syriac, Thaana, NKo, Samaritan, Mandaic, Presentation Forms)
        let is_rtl = (0x0590..=0x08FF).contains(&cp)
            || (0xFB1D..=0xFDFF).contains(&cp)
            || (0xFE70..=0xFEFC).contains(&cp)
            || (0x10800..=0x10FFF).contains(&cp)
            || (0x1E800..=0x1EFFF).contains(&cp);
        if is_rtl {
            return Some("rtl");
        }
        // Strong L: ASCII letters or other non-RTL alphabetic characters.
        if ch.is_ascii_alphabetic() || (ch.is_alphabetic() && !is_rtl) {
            return Some("ltr");
        }
    }
    None
}

fn elem_attr_str(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    name: &str,
) -> Option<String> {
    let k = v8_str(scope, name);
    call_method(scope, el, "getAttribute", &[k.into()])
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
}

/// HTML §3.2.6.4 element directionality (`"ltr"` or `"rtl"`).
fn resolve_elem_directionality(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
) -> &'static str {
    let mut cur = Some(el);
    let mut is_self = true;
    let mut depth = 0u32;
    while let Some(node) = cur {
        if let Some(d) = elem_attr_str(scope, node, "dir") {
            let dl = d.to_ascii_lowercase();
            if dl == "rtl" {
                return "rtl";
            }
            if dl == "ltr" {
                return "ltr";
            }
            if dl == "auto" {
                let text = if is_self {
                    get_prop(scope, node, "value")
                        .filter(|v| !v.is_null_or_undefined())
                        .and_then(|v| v.to_string(scope))
                        .map(|s| s.to_rust_string_lossy(scope))
                        .unwrap_or_default()
                } else {
                    get_prop(scope, node, "textContent")
                        .filter(|v| !v.is_null_or_undefined())
                        .and_then(|v| v.to_string(scope))
                        .map(|s| s.to_rust_string_lossy(scope))
                        .unwrap_or_default()
                };
                if let Some(dir) = first_strong_dir(&text) {
                    return dir;
                }
                return "ltr";
            }
        }
        is_self = false;
        depth += 1;
        if depth > 512 {
            break;
        }
        cur = get_prop(scope, node, "parentElement")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .or_else(|| {
                get_prop(scope, node, "parentNode")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .and_then(|p| get_prop(scope, p, "host"))
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            });
    }
    "ltr"
}

fn is_in_datalist(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> bool {
    let mut anc =
        get_prop(scope, el, "parentNode").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let mut steps = 0usize;
    while let Some(p) = anc {
        if steps >= 16_384 || ((steps & 0x3ff) == 0 && scope.is_execution_terminating()) {
            break;
        }
        steps += 1;
        if get_prop(scope, p, "localName")
            .is_some_and(|v| v.to_rust_string_lossy(scope) == "datalist")
        {
            return true;
        }
        anc = get_prop(scope, p, "parentNode").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    }
    false
}

/// HTML §4.10.18.6 step 5.4/5.10: append `(dirname, directionality)` for
/// applicable controls (`<textarea>` and `<input>` of text/hidden/submit/etc.).
fn append_dirname_if_applicable(
    scope: &mut v8::PinScope<'_, '_>,
    d: Local<'_, v8::Array>,
    el: Local<'_, v8::Object>,
    tag: &str,
    ty: &str,
) {
    let applies = tag == "TEXTAREA"
        || (tag == "INPUT"
            && matches!(
                ty,
                "hidden"
                    | "text"
                    | "search"
                    | "tel"
                    | "url"
                    | "email"
                    | "password"
                    | "submit"
                    | "reset"
                    | "button"
            ));
    if !applies {
        return;
    }
    let Some(dn) = elem_attr_str(scope, el, "dirname").filter(|s| !s.is_empty()) else {
        return;
    };
    let dir = resolve_elem_directionality(scope, el);
    let dn_v = v8_str(scope, &dn);
    let dir_v = v8_str(scope, dir);
    form_data_push_pair(scope, d, dn_v.into(), dir_v.into());
}
