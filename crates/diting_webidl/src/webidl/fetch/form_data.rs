//! `FormData` constructor, prototype methods, and iterator helpers.
//! Split partner of `blob_form_d1e.rs`.

use crate::webidl::core::v8_helpers::rv_opt;
use v8::{self, Local};

use super::blob_form::{call_method, collect_iterable, get_prop, set_prop, v8_str};
use crate::arena::{get_arena_handle, set_arena_handle, ArenaHandle};
use crate::realm_state::{ensure_realm_from_scope, realm_from_scope};
use crate::webidl::core::convert::{throw_dom_exception, throw_type_error};
use crate::webidl::core::v8_util::{
    as_arr, as_fn, as_obj, istr, prop_bool, prop_fn, prop_obj, prop_u32, set_prop_str, webidl_cb,
};
use crate::webidl::core::value_families::is_instance_of_global;
use crate::webidl::finalize::finalize_window::make_native_fn;
use crate::webidl::html::form_validation::fieldset_disabled;
use crate::webidl::perf::notification_api::call_event_state_trusted;
use crate::webidl::window::tail_chrome157::make_ctor;
use crate::webidl::window::tail_dom_canvas::define_method_on;

/// One entry value stored in [`FormDataState`]. Strings stay pure Rust;
/// `File`/`Blob` JS objects live in the instance's private `PRIV_FD_OBJS`
/// array so V8 GC traces them with zero Rust reference cycles.
#[derive(Clone, Debug)]
pub(crate) enum FormDataVal {
    Str(String),
    Obj(u32),
}

#[derive(Clone, Debug, Default)]
pub(crate) struct FormDataState {
    pub(crate) entries: Vec<(String, FormDataVal)>,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct FormDataIterState {
    pub(crate) fd: ArenaHandle,
    pub(crate) index: usize,
    pub(crate) kind: u8, // 0=entries, 1=keys, 2=values
    pub(crate) done: bool,
}

#[inline]
fn fd_handle_priv<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k = istr(scope, b"diting:fd_h");
    v8::Private::for_api(scope, Some(k))
}

#[inline]
fn fd_objs_priv<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k = istr(scope, b"diting:fd_objs");
    v8::Private::for_api(scope, Some(k))
}

#[inline]
fn fd_iter_priv<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k = istr(scope, b"diting:fd_iter_h");
    v8::Private::for_api(scope, Some(k))
}

#[inline]
fn fd_iter_owner_priv<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k = istr(scope, b"diting:fd_iter_owner");
    v8::Private::for_api(scope, Some(k))
}

#[inline]
fn fd_handle(scope: &mut v8::PinScope<'_, '_>, obj: Local<'_, v8::Object>) -> Option<ArenaHandle> {
    let pk = fd_handle_priv(scope);
    get_arena_handle(scope, obj, pk)
}

#[inline]
fn fd_handle_checked(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
) -> Option<ArenaHandle> {
    if let Some(h) = fd_handle(scope, obj) {
        return Some(h);
    }
    throw_type_error(scope, "Illegal invocation");
    None
}

fn with_fd<R>(
    scope: &v8::PinScope<'_, '_>,
    h: ArenaHandle,
    f: impl FnOnce(&FormDataState) -> R,
) -> Option<R> {
    let realm = realm_from_scope(scope)?;
    let arena = realm.form_datas.borrow();
    arena.get(h).map(f)
}

fn with_fd_mut<R>(
    scope: &v8::PinScope<'_, '_>,
    h: ArenaHandle,
    f: impl FnOnce(&mut FormDataState) -> R,
) -> Option<R> {
    let realm = realm_from_scope(scope)?;
    let mut arena = realm.form_datas.borrow_mut();
    arena.get_mut(h).map(f)
}

fn fd_store_obj(
    scope: &mut v8::PinScope<'_, '_>,
    fd_obj: Local<'_, v8::Object>,
    val: Local<'_, v8::Value>,
) -> u32 {
    let opk = fd_objs_priv(scope);
    let arr = match fd_obj.get_private(scope, opk).and_then(as_arr) {
        Some(a) => a,
        None => {
            let a = v8::Array::new(scope, 0);
            let _ = fd_obj.set_private(scope, opk, a.into());
            a
        }
    };
    let idx = arr.length();
    let _ = arr.set_index(scope, idx, val);
    idx
}

fn fd_val_to_v8<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    fd_obj: Local<'_, v8::Object>,
    val: &FormDataVal,
) -> Local<'s, v8::Value> {
    match val {
        FormDataVal::Str(s) => v8_str(scope, s).into(),
        FormDataVal::Obj(idx) => {
            let opk = fd_objs_priv(scope);
            fd_obj
                .get_private(scope, opk)
                .and_then(as_arr)
                .and_then(|a| a.get_index(scope, *idx))
                .unwrap_or_else(|| v8::undefined(scope).into())
        }
    }
}

pub(crate) fn form_data_push_val(
    scope: &mut v8::PinScope<'_, '_>,
    fd_obj: Local<'_, v8::Object>,
    h: ArenaHandle,
    name: String,
    val: Local<'_, v8::Value>,
) {
    let fdv = if val.is_object() {
        FormDataVal::Obj(fd_store_obj(scope, fd_obj, val))
    } else {
        let s = val
            .to_string(scope)
            .map(|s| s.to_rust_string_lossy(scope))
            .unwrap_or_default();
        FormDataVal::Str(s)
    };
    let _ = with_fd_mut(scope, h, |st| st.entries.push((name, fdv)));
}

pub(crate) fn form_data_push_str(
    scope: &v8::PinScope<'_, '_>,
    h: ArenaHandle,
    name: String,
    val: String,
) {
    let _ = with_fd_mut(scope, h, |st| {
        st.entries.push((name, FormDataVal::Str(val)))
    });
}

/// Snapshot all live `(name, value)` entries of a `FormData` instance (returns
/// `None` if `obj` is not a `FormData`).
pub(crate) fn form_data_entries_v8<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
) -> Option<Vec<(String, Local<'s, v8::Value>)>> {
    let h = fd_handle(scope, obj)?;
    let entries = with_fd(scope, h, |st| st.entries.clone()).unwrap_or_default();
    let mut out = Vec::with_capacity(entries.len());
    for (k, v) in entries {
        let vv = fd_val_to_v8(scope, obj, &v);
        out.push((k, vv));
    }
    Some(out)
}

fn clone_fd_into(
    scope: &mut v8::PinScope<'_, '_>,
    src_obj: Local<'_, v8::Object>,
    src_h: ArenaHandle,
    dst_obj: Local<'_, v8::Object>,
    dst_h: ArenaHandle,
) {
    let entries = with_fd(scope, src_h, |st| st.entries.clone()).unwrap_or_default();
    let mut cloned = Vec::with_capacity(entries.len());
    for (k, v) in entries {
        let nv = match v {
            FormDataVal::Str(s) => FormDataVal::Str(s),
            FormDataVal::Obj(_) => {
                let ov = fd_val_to_v8(scope, src_obj, &v);
                FormDataVal::Obj(fd_store_obj(scope, dst_obj, ov))
            }
        };
        cloned.push((k, nv));
    }
    let _ = with_fd_mut(scope, dst_h, |st| st.entries = cloned);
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
            let file_ctor = as_fn(file_ctor_v)?;
            let parts = v8::Array::new_with_elements(scope, &[val]);
            let fname_s = if !filename.is_undefined() {
                to_usv_str(scope, filename)?.0
            } else {
                v8_str(scope, "blob")
            };
            let opts = v8::Object::new(scope);
            if let Some(v_obj) = as_obj(val) {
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

webidl_cb!(pub(crate) fn cb_form_data_ctor(scope, args, mut rv) {
    if !args.is_construct_call() {
        throw_type_error(
            scope,
            "Class constructor FormData cannot be invoked without 'new'",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let Some(realm) = ensure_realm_from_scope(scope) else {
        return;
    };
    let h = realm
        .form_datas
        .borrow_mut()
        .alloc(scope, this, FormDataState::default());
    let pk = fd_handle_priv(scope);
    set_arena_handle(scope, this, pk, h);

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
        let Some(sub_obj) = as_obj(sub_v) else {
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
    if let Some(form_obj) = as_obj(form_v) {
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
                          sub: Local<'_, v8::Object>,
                          stag: &str,
                          sty: &str| {
        if prop_bool(sc, sub, "disabled") || fieldset_disabled(sc, sub) || is_in_datalist(sc, sub) {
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
            let (sx, sy) = get_prop(sc, sub, "_ditingLastClickXY")
                .filter(|v| v.is_string())
                .and_then(|v| {
                    let raw = v.to_rust_string_lossy(sc);
                    let (a, b) = raw.split_once(',')?;
                    Some((a.to_string(), b.to_string()))
                })
                .unwrap_or_else(|| ("0".to_string(), "0".to_string()));
            form_data_push_str(sc, h, kx, sx);
            form_data_push_str(sc, h, ky, sy);
            return;
        }
        if !name_s.is_empty() {
            let sval = get_prop(sc, sub, "value")
                .filter(|v| !v.is_null_or_undefined())
                .and_then(|v| to_usv_str(sc, v))
                .map(|(_, s)| s)
                .unwrap_or_default();
            form_data_push_str(sc, h, name_s, sval);
            append_dirname_if_applicable(sc, h, sub, stag, sty);
        }
    };
    let mut sub_emitted = false;
    if let Some(form_obj) = as_obj(form_v) {
        if let Some(els_v) = get_prop(scope, form_obj, "elements") {
            if let Some(els) = as_obj(els_v) {
                let len = prop_u32(scope, els, "length").unwrap_or(0);
                for i in 0..len {
                    let Some(el_v) = els.get_index(scope, i) else {
                        continue;
                    };
                    let Some(el) = as_obj(el_v) else {
                        continue;
                    };
                    if let Some((sub, ref stag, ref sty)) = validated_sub {
                        if !sub_emitted {
                            if el.strict_equals(sub.into()) {
                                emit_submitter(scope, sub, stag, sty);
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
                                    emit_submitter(scope, sub, stag, sty);
                                    sub_emitted = true;
                                }
                            }
                        }
                    }
                    if crate::webidl::window::face::is_face(scope, el) {
                        crate::webidl::window::face::face_append_form_data(scope, el, this, h);
                        continue;
                    }
                    let Some(name_v) = get_prop(scope, el, "name") else {
                        continue;
                    };
                    if !name_v.boolean_value(scope) {
                        continue;
                    }
                    if prop_bool(scope, el, "disabled") || fieldset_disabled(scope, el) {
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
                    if (ty == "checkbox" || ty == "radio") && !prop_bool(scope, el, "checked") {
                        continue;
                    }
                    let (_, name_str) = to_usv_str(scope, name_v)
                        .unwrap_or_else(|| (v8_str(scope, ""), String::new()));
                    if ty == "file" {
                        let fl = get_prop(scope, el, "files");
                        let fl_len = fl
                            .and_then(as_obj)
                            .and_then(|o| get_prop(scope, o, "length"))
                            .and_then(|v| v.uint32_value(scope))
                            .unwrap_or(0);
                        let mut pushed_files = false;
                        if fl_len > 0 {
                            if let Some(fl_v) = fl {
                                if let Some(files) = collect_iterable(scope, fl_v) {
                                    for f in files {
                                        form_data_push_val(scope, this, h, name_str.clone(), f);
                                    }
                                    pushed_files = true;
                                }
                            }
                        }
                        if !pushed_files {
                            if let Some(fc) = prop_fn(scope, global, "File") {
                                let empty = v8::Array::new(scope, 0);
                                let empty_name = v8_str(scope, "");
                                let opts = v8::Object::new(scope);
                                set_prop_str(scope, opts, "type", "application/octet-stream");
                                if let Some(f) = fc.new_instance(
                                    scope,
                                    &[empty.into(), empty_name.into(), opts.into()],
                                ) {
                                    form_data_push_val(scope, this, h, name_str.clone(), f.into());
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
                                            let ov = as_obj(opt)
                                                .and_then(|o| get_prop(scope, o, "value"))
                                                .filter(|v| !v.is_null_or_undefined())
                                                .and_then(|v| to_usv_str(scope, v))
                                                .map(|(_, s)| s)
                                                .unwrap_or_default();
                                            form_data_push_str(scope, h, name_str.clone(), ov);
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
                            String::new()
                        } else {
                            "UTF-8".to_string()
                        }
                    } else {
                        let raw_val = get_prop(scope, el, "value")
                            .filter(|v| !v.is_null_or_undefined())
                            .and_then(|v| to_usv_str(scope, v))
                            .map(|(_, s)| s)
                            .unwrap_or_default();
                        if tag == "TEXTAREA"
                            && crate::webidl::svg::svg_values::el_get_attr(scope, el, "wrap")
                                .is_some_and(|w| w.eq_ignore_ascii_case("hard"))
                        {
                            let cols = crate::webidl::svg::svg_values::el_get_attr(scope, el, "cols")
                                .and_then(|c| c.trim().parse::<usize>().ok())
                                .filter(|&n| n > 0)
                                .unwrap_or(20);
                            crate::webidl::html::html_form_submit::hard_wrap_textarea_value(&raw_val, cols)
                        } else {
                            raw_val
                        }
                    };
                    form_data_push_str(scope, h, name_str, val_s);
                    append_dirname_if_applicable(scope, h, el, &tag, &ty);
                }
            }
        }
    }
    if let Some((sub, ref stag, ref sty)) = validated_sub {
        if !sub_emitted {
            emit_submitter(scope, sub, stag, sty);
        }
    }
    if let Some(form_obj) = as_obj(form_v) {
        let t_val = v8::Boolean::new(scope, true);
        let f_val = v8::Boolean::new(scope, false);
        let _ = form_obj.set_private(scope, constructing_key, t_val.into());

        // HTML spec "construct the entry list": fire a trusted FormDataEvent
        // carrying an independent FormData instance, then copy its entries out.
        let ev_fd_opt =
            prop_fn(scope, global, "FormData").and_then(|fd_ctor| fd_ctor.new_instance(scope, &[]));
        if let (Some(ev_fd), Some(fde_ctor)) = (ev_fd_opt, prop_fn(scope, global, "FormDataEvent"))
        {
            if let Some(ev_h) = fd_handle(scope, ev_fd) {
                clone_fd_into(scope, this, h, ev_fd, ev_h);
            }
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
            if let Some(ev_h) = fd_handle(scope, ev_fd) {
                clone_fd_into(scope, ev_fd, ev_h, this, h);
            }
        }
        let _ = form_obj.set_private(scope, constructing_key, f_val.into());
    }
    rv.set(this.into());
});

webidl_cb!(pub(crate) fn cb_fd_append(scope, args) -> Option<()> {
    if !crate::webidl::finalize::finalize_ladders::check_min_args(scope, args.length(), 2, "FormData", "append") {
        return None;
    }
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let h = fd_handle_checked(scope, this)?;
    let (_, k_rs) = to_usv_str(scope, args.get(0))?;
    let v = (form_data_coerce_val(
        scope,
        global,
        args.get(1),
        args.get(2),
        args.length() >= 3,
        "append",
    ))?;
    form_data_push_val(scope, this, h, k_rs, v);
});

webidl_cb!(pub(crate) fn cb_fd_set(scope, args) -> Option<()> {
    if !crate::webidl::finalize::finalize_ladders::check_min_args(scope, args.length(), 2, "FormData", "set") {
        return None;
    }
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let h = fd_handle_checked(scope, this)?;
    let (_, k_rs) = to_usv_str(scope, args.get(0))?;
    let v = (form_data_coerce_val(
        scope,
        global,
        args.get(1),
        args.get(2),
        args.length() >= 3,
        "set",
    ))?;
    let new_val = if v.is_object() {
        FormDataVal::Obj(fd_store_obj(scope, this, v))
    } else {
        FormDataVal::Str(
            v.to_string(scope)
                .map(|s| s.to_rust_string_lossy(scope))
                .unwrap_or_default(),
        )
    };
    let _ = with_fd_mut(scope, h, |st| {
        let mut replaced = false;
        let mut write_idx = 0usize;
        for read_idx in 0..st.entries.len() {
            if st.entries[read_idx].0 == k_rs {
                if !replaced {
                    st.entries[read_idx].1 = new_val.clone();
                    if write_idx != read_idx {
                        st.entries.swap(write_idx, read_idx);
                    }
                    write_idx += 1;
                    replaced = true;
                }
            } else {
                if write_idx != read_idx {
                    st.entries.swap(write_idx, read_idx);
                }
                write_idx += 1;
            }
        }
        st.entries.truncate(write_idx);
        if !replaced {
            st.entries.push((k_rs, new_val));
        }
    });
});

webidl_cb!(pub(crate) fn cb_fd_delete(scope, args) -> Option<()> {
    if !crate::webidl::finalize::finalize_ladders::check_min_args(scope, args.length(), 1, "FormData", "delete") {
        return None;
    }
    let h = fd_handle_checked(scope, args.this())?;
    let (_, k_rs) = to_usv_str(scope, args.get(0))?;
    let _ = with_fd_mut(scope, h, |st| st.entries.retain(|(k, _)| k != &k_rs));
});

webidl_cb!(pub(crate) fn cb_fd_get(scope, args, mut rv) -> Option<()> {
    if !crate::webidl::finalize::finalize_ladders::check_min_args(scope, args.length(), 1, "FormData", "get") {
        return None;
    }
    let this = args.this();
    let h = fd_handle_checked(scope, this)?;
    let (_, k_rs) = to_usv_str(scope, args.get(0))?;
    let found = with_fd(scope, h, |st| {
        st.entries
            .iter()
            .find(|(k, _)| k == &k_rs)
            .map(|(_, v)| v.clone())
    })
    .flatten();
    match found {
        Some(v) => rv.set(fd_val_to_v8(scope, this, &v)),
        None => rv.set_null(),
    }
});

webidl_cb!(pub(crate) fn cb_fd_get_all(scope, args, mut rv) -> Option<()> {
    if !crate::webidl::finalize::finalize_ladders::check_min_args(scope, args.length(), 1, "FormData", "getAll") {
        return None;
    }
    let this = args.this();
    let h = fd_handle_checked(scope, this)?;
    let (_, k_rs) = to_usv_str(scope, args.get(0))?;
    let matches: Vec<FormDataVal> = with_fd(scope, h, |st| {
        st.entries
            .iter()
            .filter(|(k, _)| k == &k_rs)
            .map(|(_, v)| v.clone())
            .collect()
    })
    .unwrap_or_default();
    let out: Vec<Local<'_, v8::Value>> = matches
        .iter()
        .map(|v| fd_val_to_v8(scope, this, v))
        .collect();
    rv.set(v8::Array::new_with_elements(scope, &out).into());
});

webidl_cb!(pub(crate) fn cb_fd_has(scope, args, mut rv) -> Option<()> {
    if !crate::webidl::finalize::finalize_ladders::check_min_args(scope, args.length(), 1, "FormData", "has") {
        return None;
    }
    let h = fd_handle_checked(scope, args.this())?;
    let (_, k_rs) = to_usv_str(scope, args.get(0))?;
    let found = with_fd(scope, h, |st| st.entries.iter().any(|(k, _)| k == &k_rs)).unwrap_or(false);
    rv.set_bool(found);
});

webidl_cb!(pub(crate) fn cb_fd_iter_next(scope, args, mut rv) {
    let this = args.this();
    let ipk = fd_iter_priv(scope);
    let Some(ih) = get_arena_handle(scope, this, ipk) else {
        throw_type_error(scope, "Illegal invocation");
        return;
    };
    let opk = fd_iter_owner_priv(scope);
    let owner_opt = this.get_private(scope, opk).and_then(as_obj);
    let Some(realm) = realm_from_scope(scope) else {
        return;
    };
    let (done, val_opt): (bool, Option<(u8, String, FormDataVal)>) = {
        let mut iters = realm.form_data_iters.borrow_mut();
        let Some(ist) = iters.get_mut(ih) else {
            throw_type_error(scope, "Illegal invocation");
            return;
        };
        if ist.done {
            (true, None)
        } else {
            let fds = realm.form_datas.borrow();
            match fds.get(ist.fd).and_then(|f| f.entries.get(ist.index)) {
                Some((k, v)) => {
                    ist.index += 1;
                    (false, Some((ist.kind, k.clone(), v.clone())))
                }
                None => {
                    ist.done = true;
                    (true, None)
                }
            }
        }
    };
    let res = v8::Object::new(scope);
    if done {
        let u = v8::undefined(scope);
        let t = v8::Boolean::new(scope, true);
        set_prop(scope, res, "value", u.into());
        set_prop(scope, res, "done", t.into());
    } else if let Some((kind, k_s, v_val)) = val_opt {
        let val_v = match owner_opt {
            Some(owner) => fd_val_to_v8(scope, owner, &v_val),
            None => match &v_val {
                FormDataVal::Str(s) => v8_str(scope, s).into(),
                FormDataVal::Obj(_) => v8::undefined(scope).into(),
            },
        };
        let out_val: Local<'_, v8::Value> = match kind {
            1 => v8_str(scope, &k_s).into(),
            2 => val_v,
            _ => {
                let kv: Local<'_, v8::Value> = v8_str(scope, &k_s).into();
                v8::Array::new_with_elements(scope, &[kv, val_v]).into()
            }
        };
        let f = v8::Boolean::new(scope, false);
        set_prop(scope, res, "value", out_val);
        set_prop(scope, res, "done", f.into());
    }
    rv.set(res.into());
});

fn make_fd_iterator<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    fd_obj: Local<'_, v8::Object>,
    fd_h: ArenaHandle,
    kind: u8,
) -> Local<'s, v8::Object> {
    let iter = v8::Object::new(scope);
    let arr = v8::Array::new(scope, 0);
    let sym = v8::Symbol::get_iterator(scope);
    if let Some(ip) = arr
        .get(scope, sym.into())
        .and_then(as_fn)
        .and_then(|f| f.call(scope, arr.into(), &[]))
        .and_then(as_obj)
        .and_then(|it| it.get_prototype(scope))
        .and_then(as_obj)
        .and_then(|ap| ap.get_prototype(scope))
    {
        let _ = iter.set_prototype(scope, ip);
    }
    if let Some(realm) = ensure_realm_from_scope(scope) {
        let ih = realm.form_data_iters.borrow_mut().alloc(
            scope,
            iter,
            FormDataIterState {
                fd: fd_h,
                index: 0,
                kind,
                done: false,
            },
        );
        let ipk = fd_iter_priv(scope);
        set_arena_handle(scope, iter, ipk, ih);
    }
    let opk = fd_iter_owner_priv(scope);
    let _ = iter.set_private(scope, opk, fd_obj.into());
    if let Some(next_fn) = make_native_fn(scope, cb_fd_iter_next, "next", 0, None) {
        set_prop(scope, iter, "next", next_fn.into());
    }
    iter
}

webidl_cb!(pub(crate) fn cb_fd_entries(scope, args, mut rv) -> Option<()> {
    let this = args.this();
    let h = fd_handle_checked(scope, this)?;
    rv.set(make_fd_iterator(scope, this, h, 0).into());
});

webidl_cb!(pub(crate) fn cb_fd_keys(scope, args, mut rv) -> Option<()> {
    let this = args.this();
    let h = fd_handle_checked(scope, this)?;
    rv.set(make_fd_iterator(scope, this, h, 1).into());
});

webidl_cb!(pub(crate) fn cb_fd_values(scope, args, mut rv) -> Option<()> {
    let this = args.this();
    let h = fd_handle_checked(scope, this)?;
    rv.set(make_fd_iterator(scope, this, h, 2).into());
});

webidl_cb!(pub(crate) fn cb_call_entries(scope, args, mut rv) {
    rv_opt(&mut rv, call_method(scope, args.this(), "entries", &[]));
});

webidl_cb!(pub(crate) fn cb_fd_for_each(scope, args) {
    if !crate::webidl::finalize::finalize_ladders::check_min_args(scope, args.length(), 1, "FormData", "forEach") {
        return;
    }
    let this = args.this();
    let Some(cb) = as_fn(args.get(0)) else {
        throw_type_error(scope, "callback is not a function");
        return;
    };
    let this_arg = args.get(1);
    let Some(h) = fd_handle_checked(scope, this) else {
        return;
    };
    let mut i = 0usize;
    loop {
        let entry_opt = with_fd(scope, h, |st| st.entries.get(i).cloned()).flatten();
        let Some((k_s, v_val)) = entry_opt else {
            break;
        };
        let k = v8_str(scope, &k_s);
        let v = fd_val_to_v8(scope, this, &v_val);
        if cb.call(scope, this_arg, &[v, k.into(), this.into()]).is_none() {
            return;
        }
        i += 1;
    }
});

pub fn install_form_data(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    if prop_bool(scope, global, "FormData") {
        return;
    }
    let Some(ctor) = make_ctor(scope, cb_form_data_ctor, "FormData", 2, None) else {
        return;
    };
    let proto = prop_obj(scope, ctor.into(), "prototype").unwrap();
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
pub(crate) fn resolve_form_charset(accept_charset: Option<&str>) -> &'static str {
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
pub(crate) fn normalize_form_crlf(s: &str) -> String {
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
pub(crate) fn encode_form_bytes(s: &str, charset: &str) -> Vec<u8> {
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
        "ISO-2022-JP" => {
            let mut out = Vec::with_capacity(s.len());
            let mut encoder = encoding_rs::ISO_2022_JP.new_encoder();
            let mut input = s;
            let mut buf = [0u8; 256];
            loop {
                let (result, read, written) =
                    encoder.encode_from_utf8_without_replacement(input, &mut buf, true);
                out.extend_from_slice(&buf[..written]);
                input = &input[read..];
                match result {
                    encoding_rs::EncoderResult::InputEmpty => break,
                    encoding_rs::EncoderResult::OutputFull => continue,
                    encoding_rs::EncoderResult::Unmappable(ch) => {
                        out.extend_from_slice(format!("&#{};", ch as u32).as_bytes());
                    }
                }
            }
            out
        }
        _ => s.as_bytes().to_vec(),
    }
}

/// Escape `\r`, `\n`, and `"` inside a multipart/form-data Content-Disposition
/// `name` or `filename` parameter after charset encoding (HTML §4.10.21.7).
pub(crate) fn esc_mp_bytes(raw: &[u8]) -> Vec<u8> {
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

pub(crate) fn read_control_val(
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
        cur = prop_obj(scope, node, "parentElement").or_else(|| {
            prop_obj(scope, node, "parentNode")
                .and_then(|p| get_prop(scope, p, "host"))
                .and_then(as_obj)
        });
    }
    "ltr"
}

fn is_in_datalist(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> bool {
    let mut anc = prop_obj(scope, el, "parentNode");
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
        anc = prop_obj(scope, p, "parentNode");
    }
    false
}

/// HTML §4.10.18.6 step 5.4/5.10: append `(dirname, directionality)` for
/// applicable controls (`<textarea>` and `<input>` of text/hidden/submit/etc.).
fn append_dirname_if_applicable(
    scope: &mut v8::PinScope<'_, '_>,
    h: ArenaHandle,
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
    form_data_push_str(scope, h, dn, dir.to_string());
}
