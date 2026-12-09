//! Phase D1e: DataTransfer and URLSearchParams.
//!
//! Replaces:
//! - `data_transfer.js`
//! - `url_search_params.js`

use v8::{self, FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{
    call_global, call_method, cb_call_entries, collect_iterable, def_named_accessor,
    define_to_string_tag_getter, form_data_push_pair, get_prop, has_symbol_iterator,
    make_pair_iterator, set_prop, v8_str,
};
use super::convert::throw_type_error;
use super::dom_shims_d1c::install_hidden_val;
use super::finalize_window::{make_native_fn, RawCb};
use super::tail_chrome157::make_ctor;
use super::tail_dom_canvas::define_method_on;
use super::value_families::is_instance_of_global;

pub(crate) fn transfer_usp_d1e_external_refs() -> [RawCb; 28] {
    [
        cb_dt_ctor,
        cb_dt_drop_effect_get,
        cb_dt_drop_effect_set,
        cb_dt_effect_allowed_get,
        cb_dt_effect_allowed_set,
        cb_dt_types_get,
        cb_dt_files_get,
        cb_dt_items_get,
        cb_dt_set_drag_image,
        cb_hexv,
        cb_usp_ctor,
        cb_usp_decode,
        cb_usp_parse_string,
        cb_usp_set_from_string,
        cb_usp_notify,
        cb_usp_append,
        cb_usp_get,
        cb_usp_get_all,
        cb_usp_set,
        cb_usp_delete,
        cb_usp_has,
        cb_usp_sort,
        cb_usp_size_get,
        cb_usp_to_string,
        cb_usp_for_each,
        cb_usp_entries,
        cb_usp_keys,
        cb_usp_values,
    ]
}

// ============================================================================
// 3. data_transfer.js
// ============================================================================

fn make_dt_item_face<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    item: Local<'_, v8::Object>,
) -> Local<'s, v8::Object> {
    let face = v8::Object::new(scope);
    let get_kind = v8::Function::builder(
        |scope: &mut v8::PinScope<'_, '_>,
         args: v8::FunctionCallbackArguments<'_>,
         mut rv: v8::ReturnValue<'_>| {
            if let Ok(it) = Local::<v8::Object>::try_from(args.data()) {
                if let Some(v) = get_prop(scope, it, "kind") {
                    rv.set(v);
                }
            }
        },
    )
    .data(item.into())
    .build(scope)
    .unwrap();
    let get_type = v8::Function::builder(
        |scope: &mut v8::PinScope<'_, '_>,
         args: v8::FunctionCallbackArguments<'_>,
         mut rv: v8::ReturnValue<'_>| {
            if let Ok(it) = Local::<v8::Object>::try_from(args.data()) {
                if let Some(v) = get_prop(scope, it, "type") {
                    rv.set(v);
                }
            }
        },
    )
    .data(item.into())
    .build(scope)
    .unwrap();
    let mut d_kind =
        v8::PropertyDescriptor::new_from_get_set(get_kind.into(), v8::undefined(scope).into());
    d_kind.set_enumerable(true);
    d_kind.set_configurable(true);
    let k_kind = v8_str(scope, "kind");
    let _ = face.define_property(scope, k_kind.into(), &d_kind);

    let mut d_type =
        v8::PropertyDescriptor::new_from_get_set(get_type.into(), v8::undefined(scope).into());
    d_type.set_enumerable(true);
    d_type.set_configurable(true);
    let k_type = v8_str(scope, "type");
    let _ = face.define_property(scope, k_type.into(), &d_type);

    let get_as_file = v8::Function::builder(
        |scope: &mut v8::PinScope<'_, '_>,
         args: v8::FunctionCallbackArguments<'_>,
         mut rv: v8::ReturnValue<'_>| {
            if let Ok(it) = Local::<v8::Object>::try_from(args.data()) {
                let is_file = get_prop(scope, it, "kind")
                    .and_then(|v| v.to_string(scope))
                    .is_some_and(|s| s.to_rust_string_lossy(scope) == "file");
                if is_file {
                    if let Some(f) = get_prop(scope, it, "file") {
                        rv.set(f);
                        return;
                    }
                }
            }
            rv.set_null();
        },
    )
    .data(item.into())
    .build(scope)
    .unwrap();
    set_prop(scope, face, "getAsFile", get_as_file.into());

    let get_as_string = v8::Function::builder(
        |scope: &mut v8::PinScope<'_, '_>,
         args: v8::FunctionCallbackArguments<'_>,
         _rv: v8::ReturnValue<'_>| {
            let Ok(it) = Local::<v8::Object>::try_from(args.data()) else {
                return;
            };
            let is_str = get_prop(scope, it, "kind")
                .and_then(|v| v.to_string(scope))
                .is_some_and(|s| s.to_rust_string_lossy(scope) == "string");
            let cb_v = args.get(0);
            if !is_str || !cb_v.is_function() {
                return;
            }
            let data_v = get_prop(scope, it, "data").unwrap_or_else(|| v8::undefined(scope).into());
            let pair = v8::Array::new_with_elements(scope, &[cb_v, data_v]);
            if let Some(task) = v8::Function::builder(
                |scope: &mut v8::PinScope<'_, '_>,
                 args: v8::FunctionCallbackArguments<'_>,
                 _rv: v8::ReturnValue<'_>| {
                    if let Ok(p) = Local::<v8::Array>::try_from(args.data()) {
                        if let Some(f_v) = p.get_index(scope, 0) {
                            if let Ok(f) = Local::<v8::Function>::try_from(f_v) {
                                if let Some(d_v) = p.get_index(scope, 1) {
                                    let u = v8::undefined(scope);
                                    let _ = f.call(scope, u.into(), &[d_v]);
                                }
                            }
                        }
                    }
                },
            )
            .data(pair.into())
            .build(scope)
            {
                let global = scope.get_current_context().global(scope);
                let _ = call_global(scope, global, "queueMicrotask", &[task.into()]);
            }
        },
    )
    .data(item.into())
    .build(scope)
    .unwrap();
    set_prop(scope, face, "getAsString", get_as_string.into());
    face
}

unsafe extern "C" fn cb_dt_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    if !args.is_construct_call() {
        throw_type_error(
            scope,
            "Class constructor DataTransfer cannot be invoked without 'new'",
        );
        return;
    }
    let this = args.this();
    let arr = v8::Array::new(scope, 0);
    set_prop(scope, this, "_dtItems", arr.into());
    let none_s = v8_str(scope, "none");
    set_prop(scope, this, "_dropEffect", none_s.into());
    set_prop(scope, this, "_effectAllowed", none_s.into());
    rv.set(this.into());
}

unsafe extern "C" fn cb_dt_drop_effect_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    if let Some(v) = get_prop(scope, args.this(), "_dropEffect") {
        rv.set(v);
    }
}

unsafe extern "C" fn cb_dt_drop_effect_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if let Some(s) = args.get(0).to_string(scope) {
        let rs = s.to_rust_string_lossy(scope);
        if matches!(rs.as_str(), "none" | "copy" | "link" | "move") {
            set_prop(scope, args.this(), "_dropEffect", s.into());
        }
    }
}

unsafe extern "C" fn cb_dt_effect_allowed_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    if let Some(v) = get_prop(scope, args.this(), "_effectAllowed") {
        rv.set(v);
    }
}

unsafe extern "C" fn cb_dt_effect_allowed_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if let Some(s) = args.get(0).to_string(scope) {
        let rs = s.to_rust_string_lossy(scope);
        if matches!(
            rs.as_str(),
            "none"
                | "copy"
                | "copyLink"
                | "copyMove"
                | "link"
                | "linkMove"
                | "move"
                | "all"
                | "uninitialized"
        ) {
            set_prop(scope, args.this(), "_effectAllowed", s.into());
        }
    }
}

unsafe extern "C" fn cb_dt_types_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let Some(items_v) = get_prop(scope, args.this(), "_dtItems") else {
        rv.set(v8::Array::new(scope, 0).into());
        return;
    };
    let Ok(items) = Local::<v8::Array>::try_from(items_v) else {
        rv.set(v8::Array::new(scope, 0).into());
        return;
    };
    let mut types: Vec<String> = Vec::new();
    let mut has_file = false;
    for i in 0..items.length() {
        if let Some(it_v) = items.get_index(scope, i) {
            if let Ok(it) = Local::<v8::Object>::try_from(it_v) {
                let kind = get_prop(scope, it, "kind")
                    .and_then(|v| v.to_string(scope))
                    .map(|s| s.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                if kind == "string" {
                    let ty = get_prop(scope, it, "type")
                        .and_then(|v| v.to_string(scope))
                        .map(|s| s.to_rust_string_lossy(scope))
                        .unwrap_or_default();
                    if !types.contains(&ty) {
                        types.push(ty);
                    }
                } else if kind == "file" {
                    has_file = true;
                }
            }
        }
    }
    if has_file && !types.iter().any(|s| s == "Files") {
        types.push("Files".to_string());
    }
    let vals: Vec<Local<'_, v8::Value>> = types.iter().map(|s| v8_str(scope, s).into()).collect();
    rv.set(v8::Array::new_with_elements(scope, &vals).into());
}

unsafe extern "C" fn cb_dt_files_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let global = scope.get_current_context().global(scope);
    let mut files: Vec<Local<'_, v8::Value>> = Vec::new();
    if let Some(items_v) = get_prop(scope, args.this(), "_dtItems") {
        if let Ok(items) = Local::<v8::Array>::try_from(items_v) {
            for i in 0..items.length() {
                if let Some(it_v) = items.get_index(scope, i) {
                    if let Ok(it) = Local::<v8::Object>::try_from(it_v) {
                        if get_prop(scope, it, "kind")
                            .and_then(|v| v.to_string(scope))
                            .is_some_and(|s| s.to_rust_string_lossy(scope) == "file")
                        {
                            if let Some(f) = get_prop(scope, it, "file") {
                                files.push(f);
                            }
                        }
                    }
                }
            }
        }
    }
    let arr = v8::Array::new_with_elements(scope, &files);
    if let Some(fl) = call_global(scope, global, "_makeFileList", &[arr.into()]) {
        rv.set(fl);
    }
}

unsafe extern "C" fn cb_dt_items_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let dt = args.this();
    if let Some(existing) = get_prop(scope, dt, "_dtItemsView") {
        if existing.boolean_value(scope) {
            rv.set(existing);
            return;
        }
    }
    let view = v8::Object::new(scope);
    let len_get = v8::Function::builder(
        |scope: &mut v8::PinScope<'_, '_>,
         args: v8::FunctionCallbackArguments<'_>,
         mut rv: v8::ReturnValue<'_>| {
            if let Ok(dt) = Local::<v8::Object>::try_from(args.data()) {
                if let Some(items_v) = get_prop(scope, dt, "_dtItems") {
                    if let Ok(items) = Local::<v8::Array>::try_from(items_v) {
                        rv.set_uint32(items.length());
                        return;
                    }
                }
            }
            rv.set_uint32(0);
        },
    )
    .data(dt.into())
    .build(scope)
    .unwrap();
    let mut len_desc =
        v8::PropertyDescriptor::new_from_get_set(len_get.into(), v8::undefined(scope).into());
    len_desc.set_enumerable(true);
    len_desc.set_configurable(true);
    let k_len = v8_str(scope, "length");
    let _ = view.define_property(scope, k_len.into(), &len_desc);

    let add_fn = v8::Function::builder(
        |scope: &mut v8::PinScope<'_, '_>,
         args: v8::FunctionCallbackArguments<'_>,
         mut rv: v8::ReturnValue<'_>| {
            let Ok(dt) = Local::<v8::Object>::try_from(args.data()) else {
                rv.set_null();
                return;
            };
            let Some(items_v) = get_prop(scope, dt, "_dtItems") else {
                rv.set_null();
                return;
            };
            let Ok(items) = Local::<v8::Array>::try_from(items_v) else {
                rv.set_null();
                return;
            };
            let global = scope.get_current_context().global(scope);
            let a = args.get(0);
            let b = args.get(1);
            let it = v8::Object::new(scope);
            if b.is_undefined() && is_instance_of_global(scope, global, a, "File") {
                let k_file = v8_str(scope, "file");
                set_prop(scope, it, "kind", k_file.into());
                let ty = Local::<v8::Object>::try_from(a)
                    .ok()
                    .and_then(|o| get_prop(scope, o, "type"))
                    .filter(|v| v.boolean_value(scope))
                    .unwrap_or_else(|| v8_str(scope, "").into());
                set_prop(scope, it, "type", ty);
                set_prop(scope, it, "file", a);
            } else if a.is_string() {
                let k_str = v8_str(scope, "string");
                set_prop(scope, it, "kind", k_str.into());
                let ty = if b.is_undefined() {
                    v8_str(scope, "text/plain").into()
                } else if let Some(bs) = b.to_string(scope) {
                    bs.into()
                } else {
                    return;
                };
                set_prop(scope, it, "type", ty);
                set_prop(scope, it, "data", a);
            } else {
                rv.set_null();
                return;
            }
            let idx = items.length();
            let _ = items.set_index(scope, idx, it.into());
            rv.set(make_dt_item_face(scope, it).into());
        },
    )
    .data(dt.into())
    .build(scope)
    .unwrap();
    set_prop(scope, view, "add", add_fn.into());

    let clear_fn = v8::Function::builder(
        |scope: &mut v8::PinScope<'_, '_>,
         args: v8::FunctionCallbackArguments<'_>,
         _rv: v8::ReturnValue<'_>| {
            if let Ok(dt) = Local::<v8::Object>::try_from(args.data()) {
                if let Some(items_v) = get_prop(scope, dt, "_dtItems") {
                    if let Ok(items) = Local::<v8::Object>::try_from(items_v) {
                        let z = v8::Integer::new(scope, 0);
                        set_prop(scope, items, "length", z.into());
                    }
                }
            }
        },
    )
    .data(dt.into())
    .build(scope)
    .unwrap();
    set_prop(scope, view, "clear", clear_fn.into());

    let remove_fn = v8::Function::builder(
        |scope: &mut v8::PinScope<'_, '_>,
         args: v8::FunctionCallbackArguments<'_>,
         _rv: v8::ReturnValue<'_>| {
            if let Ok(dt) = Local::<v8::Object>::try_from(args.data()) {
                if let Some(items_v) = get_prop(scope, dt, "_dtItems") {
                    if let Ok(items) = Local::<v8::Array>::try_from(items_v) {
                        let idx = args.get(0).int32_value(scope).unwrap_or(-1);
                        let len = items.length() as i32;
                        if idx >= 0 && idx < len {
                            let i_v = v8::Integer::new(scope, idx);
                            let one = v8::Integer::new(scope, 1);
                            let _ = call_method(
                                scope,
                                items.into(),
                                "splice",
                                &[i_v.into(), one.into()],
                            );
                        }
                    }
                }
            }
        },
    )
    .data(dt.into())
    .build(scope)
    .unwrap();
    set_prop(scope, view, "remove", remove_fn.into());

    let sym = v8::Symbol::get_to_string_tag(scope);
    let tag = v8_str(scope, "DataTransferItemList");
    let tag_desc = v8::PropertyDescriptor::new_from_value(tag.into());
    let _ = view.define_property(scope, sym.into(), &tag_desc);

    let handler = v8::Object::new(scope);
    let trap_get = v8::Function::builder(
        |scope: &mut v8::PinScope<'_, '_>,
         args: v8::FunctionCallbackArguments<'_>,
         mut rv: v8::ReturnValue<'_>| {
            let Ok(target) = Local::<v8::Object>::try_from(args.get(0)) else {
                return;
            };
            let key = args.get(1);
            if key.is_string() {
                let ks = key.to_string(scope).unwrap().to_rust_string_lossy(scope);
                if !ks.is_empty() && ks.bytes().all(|b| b.is_ascii_digit()) {
                    if let Ok(idx) = ks.parse::<u32>() {
                        if let Ok(dt) = Local::<v8::Object>::try_from(args.data()) {
                            if let Some(items_v) = get_prop(scope, dt, "_dtItems") {
                                if let Ok(items) = Local::<v8::Array>::try_from(items_v) {
                                    if idx < items.length() {
                                        if let Some(it_v) = items.get_index(scope, idx) {
                                            if let Ok(it) = Local::<v8::Object>::try_from(it_v) {
                                                rv.set(make_dt_item_face(scope, it).into());
                                                return;
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    rv.set_undefined();
                    return;
                }
            }
            if let Some(v) = target.get(scope, key) {
                rv.set(v);
            }
        },
    )
    .data(dt.into())
    .build(scope)
    .unwrap();
    set_prop(scope, handler, "get", trap_get.into());

    if let Some(proxy) = super::dispatch::new_platform_proxy(scope, view, handler) {
        set_prop(scope, dt, "_dtItemsView", proxy.into());
        rv.set(proxy.into());
    }
}

unsafe extern "C" fn cb_dt_set_drag_image(_info: *const FunctionCallbackInfo) {}

pub fn install_data_transfer(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    if get_prop(scope, global, "DataTransfer").is_some_and(|v| v.boolean_value(scope)) {
        return;
    }
    let Some(ctor) = make_ctor(scope, cb_dt_ctor, "DataTransfer", 0, None) else {
        return;
    };
    let proto = get_prop(scope, ctor.into(), "prototype")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .unwrap();
    def_named_accessor(
        scope,
        proto,
        "dropEffect",
        Some(cb_dt_drop_effect_get),
        Some(cb_dt_drop_effect_set),
    );
    def_named_accessor(
        scope,
        proto,
        "effectAllowed",
        Some(cb_dt_effect_allowed_get),
        Some(cb_dt_effect_allowed_set),
    );
    def_named_accessor(scope, proto, "types", Some(cb_dt_types_get), None);
    def_named_accessor(scope, proto, "files", Some(cb_dt_files_get), None);
    def_named_accessor(scope, proto, "items", Some(cb_dt_items_get), None);
    define_method_on(scope, proto, "setDragImage", cb_dt_set_drag_image, 0, None);
    define_to_string_tag_getter(scope, global, proto, "DataTransfer");
    set_prop(scope, global, "DataTransfer", ctor.into());
}

// ============================================================================
// 4. url_search_params.js
// ============================================================================

#[inline]
fn hexv_byte(c: u32) -> i32 {
    if (48..=57).contains(&c) {
        (c - 48) as i32
    } else if (65..=70).contains(&c) {
        (c - 55) as i32
    } else if (97..=102).contains(&c) {
        (c - 87) as i32
    } else {
        -1
    }
}

fn form_encode_str(s: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'*' | b'-' | b'.' | b'_') {
            out.push(b as char);
        } else if b == b' ' {
            out.push('+');
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0F) as usize] as char);
        }
    }
    out
}

fn form_decode_str(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        if c == b'+' {
            out.push(b' ');
            i += 1;
        } else if c == b'%' && i + 2 < bytes.len() {
            let a = hexv_byte(bytes[i + 1] as u32);
            let b = hexv_byte(bytes[i + 2] as u32);
            if a >= 0 && b >= 0 {
                out.push(((a << 4) | b) as u8);
                i += 3;
            } else {
                out.push(c);
                i += 1;
            }
        } else {
            out.push(c);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

unsafe extern "C" fn cb_hexv(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let n = args.get(0).number_value(scope).unwrap_or(-1.0);
    let res = if n.is_finite() && (0.0..=255.0).contains(&n) && n.fract() == 0.0 {
        hexv_byte(n as u32)
    } else {
        -1
    };
    rv.set_int32(res);
}

fn get_usp_pairs<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Array>> {
    let v = get_prop(scope, this, "_p")?;
    Local::<v8::Array>::try_from(v).ok()
}

fn usp_parse_string_into(scope: &mut v8::PinScope<'_, '_>, this: Local<'_, v8::Object>, raw: &str) {
    let Some(p) = get_usp_pairs(scope, this) else {
        return;
    };
    let s = raw.strip_prefix('?').unwrap_or(raw);
    if s.is_empty() {
        return;
    }
    for pair in s.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = match pair.find('=') {
            None => (pair, ""),
            Some(i) => (&pair[..i], &pair[i + 1..]),
        };
        let dk = v8_str(scope, &form_decode_str(k));
        let dv = v8_str(scope, &form_decode_str(v));
        form_data_push_pair(scope, p, dk.into(), dv.into());
    }
}

fn usp_serialize(scope: &mut v8::PinScope<'_, '_>, this: Local<'_, v8::Object>) -> String {
    let Some(p) = get_usp_pairs(scope, this) else {
        return String::new();
    };
    let len = p.length();
    let mut out = String::new();
    for i in 0..len {
        if let Some(pair_v) = p.get_index(scope, i) {
            if let Ok(pair) = Local::<v8::Object>::try_from(pair_v) {
                if i > 0 {
                    out.push('&');
                }
                let k = pair
                    .get_index(scope, 0)
                    .and_then(|v| v.to_string(scope))
                    .map(|s| s.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                let v = pair
                    .get_index(scope, 1)
                    .and_then(|v| v.to_string(scope))
                    .map(|s| s.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                out.push_str(&form_encode_str(&k));
                out.push('=');
                out.push_str(&form_encode_str(&v));
            }
        }
    }
    out
}

fn usp_notify(scope: &mut v8::PinScope<'_, '_>, this: Local<'_, v8::Object>) {
    if let Some(u_v) = get_prop(scope, this, "_url") {
        if let Ok(u) = Local::<v8::Object>::try_from(u_v) {
            let s = usp_serialize(scope, this);
            let sv = v8_str(scope, &s);
            let _ = call_method(scope, u, "_updateSearch", &[sv.into()]);
        }
    }
}

unsafe extern "C" fn cb_usp_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    if !args.is_construct_call() {
        throw_type_error(
            scope,
            "Class constructor URLSearchParams cannot be invoked without 'new'",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let p = v8::Array::new(scope, 0);
    set_prop(scope, this, "_p", p.into());
    let null_v = v8::null(scope);
    set_prop(scope, this, "_url", null_v.into());

    let init = args.get(0);
    if !init.is_undefined() {
        if init.is_object() && is_instance_of_global(scope, global, init, "URLSearchParams") {
            if let Ok(other) = Local::<v8::Object>::try_from(init) {
                if let Some(op) = get_usp_pairs(scope, other) {
                    for i in 0..op.length() {
                        if let Some(pair_v) = op.get_index(scope, i) {
                            if let Ok(pair) = Local::<v8::Object>::try_from(pair_v) {
                                let k = pair
                                    .get_index(scope, 0)
                                    .unwrap_or_else(|| v8_str(scope, "").into());
                                let v = pair
                                    .get_index(scope, 1)
                                    .unwrap_or_else(|| v8_str(scope, "").into());
                                form_data_push_pair(scope, p, k, v);
                            }
                        }
                    }
                }
            }
        } else if !init.is_object() {
            let Some(is) = init.to_string(scope) else {
                return;
            };
            let s = is.to_rust_string_lossy(scope);
            usp_parse_string_into(scope, this, &s);
        } else if init.boolean_value(scope) && has_symbol_iterator(scope, init) {
            let Some(entries) = collect_iterable(scope, init) else {
                return;
            };
            let arr_ctor_v = get_prop(scope, global, "Array");
            let arr_from = arr_ctor_v
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|o| get_prop(scope, o, "from"))
                .and_then(|v| Local::<v8::Function>::try_from(v).ok());
            for entry in entries {
                let Some(af) = arr_from else {
                    return;
                };
                let Some(a_v) = af.call(scope, arr_ctor_v.unwrap(), &[entry]) else {
                    return;
                };
                let Ok(a) = Local::<v8::Array>::try_from(a_v) else {
                    return;
                };
                if a.length() != 2 {
                    throw_type_error(
                        scope,
                        "Failed to construct 'URLSearchParams': Each query pair must be an iterable [name, value] tuple",
                    );
                    return;
                }
                let Some(k) = a.get_index(scope, 0).and_then(|v| v.to_string(scope)) else {
                    return;
                };
                let Some(v) = a.get_index(scope, 1).and_then(|v| v.to_string(scope)) else {
                    return;
                };
                form_data_push_pair(scope, p, k.into(), v.into());
            }
        } else if let Ok(init_obj) = Local::<v8::Object>::try_from(init) {
            if let Some(keys) =
                init_obj.get_own_property_names(scope, v8::GetPropertyNamesArgs::default())
            {
                for i in 0..keys.length() {
                    if let Some(k) = keys.get_index(scope, i) {
                        let Some(v) = init_obj.get(scope, k) else {
                            return;
                        };
                        let Some(ks) = k.to_string(scope) else {
                            return;
                        };
                        let Some(vs) = v.to_string(scope) else {
                            return;
                        };
                        form_data_push_pair(scope, p, ks.into(), vs.into());
                    }
                }
            }
        }
    }
    let _ = call_global(scope, global, "__hideOwn", &[this.into()]);
    rv.set(this.into());
}

unsafe extern "C" fn cb_usp_decode(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let Some(s) = args.get(0).to_string(scope) else {
        return;
    };
    let dec = form_decode_str(&s.to_rust_string_lossy(scope));
    rv.set(v8_str(scope, &dec).into());
}

unsafe extern "C" fn cb_usp_parse_string(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(s) = args.get(0).to_string(scope) else {
        return;
    };
    let raw = s.to_rust_string_lossy(scope);
    usp_parse_string_into(scope, args.this(), &raw);
}

unsafe extern "C" fn cb_usp_set_from_string(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let empty = v8::Array::new(scope, 0);
    set_prop(scope, this, "_p", empty.into());
    let Some(s) = args.get(0).to_string(scope) else {
        return;
    };
    let raw = s.to_rust_string_lossy(scope);
    usp_parse_string_into(scope, this, &raw);
}

unsafe extern "C" fn cb_usp_notify(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    usp_notify(scope, args.this());
}

unsafe extern "C" fn cb_usp_append(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let Some(p) = get_usp_pairs(scope, this) else {
        return;
    };
    let Some(k) = args.get(0).to_string(scope) else {
        return;
    };
    let Some(v) = args.get(1).to_string(scope) else {
        return;
    };
    form_data_push_pair(scope, p, k.into(), v.into());
    usp_notify(scope, this);
}

unsafe extern "C" fn cb_usp_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let Some(p) = get_usp_pairs(scope, args.this()) else {
        rv.set_null();
        return;
    };
    let Some(k) = args.get(0).to_string(scope) else {
        return;
    };
    for i in 0..p.length() {
        if let Some(pair_v) = p.get_index(scope, i) {
            if let Ok(pair) = Local::<v8::Object>::try_from(pair_v) {
                if let Some(pk) = pair.get_index(scope, 0) {
                    if pk.strict_equals(k.into()) {
                        if let Some(pv) = pair.get_index(scope, 1) {
                            rv.set(pv);
                            return;
                        }
                    }
                }
            }
        }
    }
    rv.set_null();
}

unsafe extern "C" fn cb_usp_get_all(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let Some(p) = get_usp_pairs(scope, args.this()) else {
        rv.set(v8::Array::new(scope, 0).into());
        return;
    };
    let Some(k) = args.get(0).to_string(scope) else {
        return;
    };
    let mut out = Vec::new();
    for i in 0..p.length() {
        if let Some(pair_v) = p.get_index(scope, i) {
            if let Ok(pair) = Local::<v8::Object>::try_from(pair_v) {
                if let Some(pk) = pair.get_index(scope, 0) {
                    if pk.strict_equals(k.into()) {
                        if let Some(pv) = pair.get_index(scope, 1) {
                            out.push(pv);
                        }
                    }
                }
            }
        }
    }
    rv.set(v8::Array::new_with_elements(scope, &out).into());
}

unsafe extern "C" fn cb_usp_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let Some(p) = get_usp_pairs(scope, this) else {
        return;
    };
    let Some(k) = args.get(0).to_string(scope) else {
        return;
    };
    let Some(v) = args.get(1).to_string(scope) else {
        return;
    };
    let mut done = false;
    let mut out: Vec<Local<'_, v8::Value>> = Vec::new();
    for i in 0..p.length() {
        if let Some(pair_v) = p.get_index(scope, i) {
            if let Ok(pair) = Local::<v8::Object>::try_from(pair_v) {
                if let Some(pk) = pair.get_index(scope, 0) {
                    if pk.strict_equals(k.into()) {
                        if !done {
                            let np = v8::Array::new_with_elements(scope, &[k.into(), v.into()]);
                            out.push(np.into());
                            done = true;
                        }
                    } else {
                        out.push(pair_v);
                    }
                }
            }
        }
    }
    if !done {
        let np = v8::Array::new_with_elements(scope, &[k.into(), v.into()]);
        out.push(np.into());
    }
    for (i, item) in out.iter().enumerate() {
        let _ = p.set_index(scope, i as u32, *item);
    }
    let len_v = v8::Integer::new_from_unsigned(scope, out.len() as u32);
    set_prop(scope, p.into(), "length", len_v.into());
    usp_notify(scope, this);
}

unsafe extern "C" fn cb_usp_delete(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let Some(p) = get_usp_pairs(scope, this) else {
        return;
    };
    let Some(k) = args.get(0).to_string(scope) else {
        return;
    };
    let v_arg = args.get(1);
    let hv = !v_arg.is_undefined();
    let v_str = if hv {
        let Some(vs) = v_arg.to_string(scope) else {
            return;
        };
        Some(vs)
    } else {
        None
    };
    let mut out: Vec<Local<'_, v8::Value>> = Vec::new();
    for i in 0..p.length() {
        if let Some(pair_v) = p.get_index(scope, i) {
            if let Ok(pair) = Local::<v8::Object>::try_from(pair_v) {
                if let Some(pk) = pair.get_index(scope, 0) {
                    let remove = if let Some(vs) = v_str {
                        pk.strict_equals(k.into())
                            && pair
                                .get_index(scope, 1)
                                .is_some_and(|pv| pv.strict_equals(vs.into()))
                    } else {
                        pk.strict_equals(k.into())
                    };
                    if !remove {
                        out.push(pair_v);
                    }
                }
            }
        }
    }
    for (i, item) in out.iter().enumerate() {
        let _ = p.set_index(scope, i as u32, *item);
    }
    let len_v = v8::Integer::new_from_unsigned(scope, out.len() as u32);
    set_prop(scope, p.into(), "length", len_v.into());
    usp_notify(scope, this);
}

unsafe extern "C" fn cb_usp_has(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let Some(p) = get_usp_pairs(scope, args.this()) else {
        rv.set_bool(false);
        return;
    };
    let Some(k) = args.get(0).to_string(scope) else {
        return;
    };
    let v_arg = args.get(1);
    let hv = !v_arg.is_undefined();
    let v_str = if hv {
        let Some(vs) = v_arg.to_string(scope) else {
            return;
        };
        Some(vs)
    } else {
        None
    };
    for i in 0..p.length() {
        if let Some(pair_v) = p.get_index(scope, i) {
            if let Ok(pair) = Local::<v8::Object>::try_from(pair_v) {
                if let Some(pk) = pair.get_index(scope, 0) {
                    let matched = if let Some(vs) = v_str {
                        pk.strict_equals(k.into())
                            && pair
                                .get_index(scope, 1)
                                .is_some_and(|pv| pv.strict_equals(vs.into()))
                    } else {
                        pk.strict_equals(k.into())
                    };
                    if matched {
                        rv.set_bool(true);
                        return;
                    }
                }
            }
        }
    }
    rv.set_bool(false);
}

unsafe extern "C" fn cb_usp_sort(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let Some(p) = get_usp_pairs(scope, this) else {
        return;
    };
    let len = p.length();
    let mut items: Vec<(Vec<u16>, Local<'_, v8::Value>)> = Vec::with_capacity(len as usize);
    for i in 0..len {
        if let Some(pair_v) = p.get_index(scope, i) {
            if let Ok(pair) = Local::<v8::Object>::try_from(pair_v) {
                let k_u16: Vec<u16> = pair
                    .get_index(scope, 0)
                    .and_then(|v| v.to_string(scope))
                    .map(|s| s.to_rust_string_lossy(scope).encode_utf16().collect())
                    .unwrap_or_default();
                items.push((k_u16, pair_v));
            }
        }
    }
    items.sort_by(|a, b| a.0.cmp(&b.0));
    for (i, (_, pair_v)) in items.into_iter().enumerate() {
        let _ = p.set_index(scope, i as u32, pair_v);
    }
    usp_notify(scope, this);
}

unsafe extern "C" fn cb_usp_size_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let n = get_usp_pairs(scope, args.this())
        .map(|p| p.length())
        .unwrap_or(0);
    rv.set_uint32(n);
}

unsafe extern "C" fn cb_usp_to_string(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let s = usp_serialize(scope, args.this());
    rv.set(v8_str(scope, &s).into());
}

unsafe extern "C" fn cb_usp_for_each(info: *const FunctionCallbackInfo) {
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
    let mut i = 0u32;
    loop {
        let Some(p) = get_usp_pairs(scope, this) else {
            return;
        };
        if i >= p.length() {
            break;
        }
        if let Some(pair_v) = p.get_index(scope, i) {
            if let Ok(pair) = Local::<v8::Object>::try_from(pair_v) {
                let k = pair
                    .get_index(scope, 0)
                    .unwrap_or_else(|| v8::undefined(scope).into());
                let v = pair
                    .get_index(scope, 1)
                    .unwrap_or_else(|| v8::undefined(scope).into());
                if cb.call(scope, this_arg, &[v, k, this.into()]).is_none() {
                    return;
                }
            }
        }
        i += 1;
    }
}

unsafe extern "C" fn cb_usp_entries(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let p = get_prop(scope, args.this(), "_p").unwrap_or_else(|| v8::Array::new(scope, 0).into());
    rv.set(make_pair_iterator(scope, p, 3).into());
}

unsafe extern "C" fn cb_usp_keys(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let p = get_prop(scope, args.this(), "_p").unwrap_or_else(|| v8::Array::new(scope, 0).into());
    rv.set(make_pair_iterator(scope, p, 1).into());
}

unsafe extern "C" fn cb_usp_values(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let p = get_prop(scope, args.this(), "_p").unwrap_or_else(|| v8::Array::new(scope, 0).into());
    rv.set(make_pair_iterator(scope, p, 2).into());
}

pub fn install_url_search_params(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    if let Some(f_hex) = make_native_fn(scope, cb_hexv, "_hexv", 1, None) {
        install_hidden_val(scope, global, "_hexv", f_hex.into());
    }

    if get_prop(scope, global, "URLSearchParams").is_some_and(|v| v.boolean_value(scope)) {
        return;
    }
    let Some(ctor) = make_ctor(scope, cb_usp_ctor, "URLSearchParams", 0, None) else {
        return;
    };
    let proto = get_prop(scope, ctor.into(), "prototype")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .unwrap();
    define_method_on(scope, proto, "_decode", cb_usp_decode, 1, None);
    define_method_on(scope, proto, "_parseString", cb_usp_parse_string, 1, None);
    define_method_on(
        scope,
        proto,
        "_setFromString",
        cb_usp_set_from_string,
        1,
        None,
    );
    define_method_on(scope, proto, "_notify", cb_usp_notify, 0, None);
    define_method_on(scope, proto, "append", cb_usp_append, 2, None);
    define_method_on(scope, proto, "get", cb_usp_get, 1, None);
    define_method_on(scope, proto, "getAll", cb_usp_get_all, 1, None);
    define_method_on(scope, proto, "set", cb_usp_set, 2, None);
    define_method_on(scope, proto, "delete", cb_usp_delete, 2, None);
    define_method_on(scope, proto, "has", cb_usp_has, 2, None);
    define_method_on(scope, proto, "sort", cb_usp_sort, 0, None);
    def_named_accessor(scope, proto, "size", Some(cb_usp_size_get), None);
    define_method_on(scope, proto, "toString", cb_usp_to_string, 0, None);
    define_method_on(scope, proto, "forEach", cb_usp_for_each, 2, None);
    define_method_on(scope, proto, "entries", cb_usp_entries, 0, None);
    define_method_on(scope, proto, "keys", cb_usp_keys, 0, None);
    define_method_on(scope, proto, "values", cb_usp_values, 0, None);

    if let Some(iter_fn) = make_native_fn(scope, cb_call_entries, "[Symbol.iterator]", 0, None) {
        let sym = v8::Symbol::get_iterator(scope);
        let mut desc = v8::PropertyDescriptor::new_from_value_writable(iter_fn.into(), true);
        desc.set_enumerable(false);
        desc.set_configurable(true);
        let _ = proto.define_property(scope, sym.into(), &desc);
    }

    set_prop(scope, global, "URLSearchParams", ctor.into());
}
