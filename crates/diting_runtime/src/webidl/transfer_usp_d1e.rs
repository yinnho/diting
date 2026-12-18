//! Phase D1e: DataTransfer and URLSearchParams.
//!
//! Replaces:
//! - `data_transfer.js`
//! - `url_search_params.js`

use v8::{self, FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{
    call_global, call_method, def_named_accessor, define_to_string_tag_getter, form_data_push_pair,
    get_prop, make_pair_iterator, set_prop, v8_str,
};
use super::convert::{throw_type_error, usv_string};
use super::dom_shims_d1c::install_hidden_val;
use super::finalize_window::{make_native_fn, RawCb};
use super::tail_chrome157::make_ctor;
use super::tail_dom_canvas::define_method_on;
use std::collections::HashMap;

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
    if super::datatransfer_fs::dt_mode(scope, args.this()) == "disabled" {
        rv.set(v8::Array::new(scope, 0).into());
        return;
    }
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
    let mode = super::datatransfer_fs::dt_mode(scope, args.this());
    if mode != "disabled" && mode != "protected" {
        if let Some(items_v) = get_prop(scope, args.this(), "_dtItems") {
            if let Ok(items) = Local::<v8::Array>::try_from(items_v) {
                for i in 0..items.length() {
                    if let Some(it_v) = items.get_index(scope, i) {
                        if let Ok(it) = Local::<v8::Object>::try_from(it_v) {
                            let is_file = get_prop(scope, it, "kind")
                                .and_then(|v| v.to_string(scope))
                                .is_some_and(|s| s.to_rust_string_lossy(scope) == "file");
                            let is_dir = get_prop(scope, it, "isDirectory")
                                .is_some_and(|v| v.boolean_value(scope));
                            if is_file && !is_dir {
                                if let Some(f) = get_prop(scope, it, "file") {
                                    if !f.is_null_or_undefined() {
                                        files.push(f);
                                    }
                                }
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
    let global = scope.get_current_context().global(scope);
    if let Some(proxy) = super::datatransfer_fs::make_dt_items_view(scope, global, dt) {
        set_prop(scope, dt, "_dtItemsView", proxy.into());
        rv.set(proxy.into());
    }
}

unsafe extern "C" fn cb_dt_set_drag_image(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let _ = super::finalize_ladders::check_min_args(
        scope,
        args.length(),
        3,
        "DataTransfer",
        "setDragImage",
    );
}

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
    super::finalize_ladders::mark_proto_self_arity(
        scope,
        proto,
        "DataTransfer",
        "setDragImage",
        3,
        false,
    );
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
    let pk = v8_str(scope, "_p");
    if this.has_own_property(scope, pk.into()) != Some(true) {
        return None;
    }
    let v = this.get(scope, pk.into())?;
    Local::<v8::Array>::try_from(v).ok()
}

fn get_usp_pairs_checked<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Array>> {
    if let Some(p) = get_usp_pairs(scope, this) {
        return Some(p);
    }
    throw_type_error(scope, "Illegal invocation");
    None
}

fn usp_init_from_iterable(
    scope: &mut v8::PinScope<'_, '_>,
    p: Local<'_, v8::Array>,
    init: Local<'_, v8::Value>,
    iter_fn_v: Local<'_, v8::Value>,
) -> bool {
    let Ok(iter_fn) = Local::<v8::Function>::try_from(iter_fn_v) else {
        throw_type_error(
            scope,
            "Failed to construct 'URLSearchParams': The object must have a callable @@iterator property.",
        );
        return false;
    };
    let Some(iter_v) = iter_fn.call(scope, init, &[]) else {
        return false;
    };
    let Ok(iter_obj) = Local::<v8::Object>::try_from(iter_v) else {
        throw_type_error(
            scope,
            "Result of the Symbol.iterator method is not an object",
        );
        return false;
    };
    let Some(next_v) = get_prop(scope, iter_obj, "next") else {
        return false;
    };
    let Ok(next_fn) = Local::<v8::Function>::try_from(next_v) else {
        throw_type_error(scope, "The iterator's 'next' property is not callable.");
        return false;
    };
    const MAX_USP_PAIRS: usize = 65_536;
    let pre = "Failed to construct 'URLSearchParams'";
    let mut count = 0usize;
    loop {
        if (count & 0x3ff) == 0 && scope.is_execution_terminating() {
            return false;
        }
        if count >= MAX_USP_PAIRS {
            super::convert::throw_range_error(
                scope,
                "Failed to construct 'URLSearchParams': Sequence length exceeds maximum supported limit.",
            );
            return false;
        }
        count += 1;
        let Some(step_v) = next_fn.call(scope, iter_obj.into(), &[]) else {
            return false;
        };
        let Ok(step) = Local::<v8::Object>::try_from(step_v) else {
            throw_type_error(scope, "Iterator result is not an object");
            return false;
        };
        let Some(done_v) = get_prop(scope, step, "done") else {
            return false;
        };
        if done_v.boolean_value(scope) {
            return true;
        }
        let Some(entry) = get_prop(scope, step, "value") else {
            return false;
        };
        let Some(pair_items) = super::convert::sequence(scope, entry, pre) else {
            return false;
        };
        if pair_items.len() != 2 {
            throw_type_error(
                scope,
                "Failed to construct 'URLSearchParams': Each query pair must be an iterable [name, value] tuple",
            );
            return false;
        }
        let Some(k_s) = usv_string(scope, pair_items[0], pre) else {
            return false;
        };
        let Some(v_s) = usv_string(scope, pair_items[1], pre) else {
            return false;
        };
        let k_v = v8_str(scope, &k_s);
        let v_v = v8_str(scope, &v_s);
        form_data_push_pair(scope, p, k_v.into(), v_v.into());
    }
}

fn usp_init_from_record(
    scope: &mut v8::PinScope<'_, '_>,
    p: Local<'_, v8::Array>,
    init_obj: Local<'_, v8::Object>,
) -> bool {
    let Some(keys) = init_obj.get_own_property_names(scope, v8::GetPropertyNamesArgs::default())
    else {
        return false;
    };
    let pre = "Failed to construct 'URLSearchParams'";
    let mut pairs: Vec<(String, String)> = Vec::with_capacity(keys.length() as usize);
    let mut index_by_key: HashMap<String, usize> = HashMap::new();
    for i in 0..keys.length() {
        if let Some(k) = keys.get_index(scope, i) {
            let Some(k_s) = usv_string(scope, k, pre) else {
                return false;
            };
            let Some(v) = init_obj.get(scope, k) else {
                return false;
            };
            let Some(v_s) = usv_string(scope, v, pre) else {
                return false;
            };
            if let Some(&idx) = index_by_key.get(&k_s) {
                pairs[idx].1 = v_s;
            } else {
                index_by_key.insert(k_s.clone(), pairs.len());
                pairs.push((k_s, v_s));
            }
        }
    }
    for (k_s, v_s) in pairs {
        let k_v = v8_str(scope, &k_s);
        let v_v = v8_str(scope, &v_s);
        form_data_push_pair(scope, p, k_v.into(), v_v.into());
    }
    true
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
        if let Ok(init_obj) = Local::<v8::Object>::try_from(init) {
            let sym = v8::Symbol::get_iterator(scope);
            let Some(iter_prop) = init_obj.get(scope, sym.into()) else {
                return;
            };
            if !iter_prop.is_null_or_undefined() {
                if !usp_init_from_iterable(scope, p, init, iter_prop) {
                    return;
                }
            } else if !usp_init_from_record(scope, p, init_obj) {
                return;
            }
        } else {
            let Some(s) = usv_string(scope, init, "Failed to construct 'URLSearchParams'") else {
                return;
            };
            usp_parse_string_into(scope, this, &s);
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
    let Some(p) = get_usp_pairs(scope, this) else {
        return;
    };
    let z = v8::Integer::new(scope, 0);
    set_prop(scope, p.into(), "length", z.into());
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
    if !super::finalize_ladders::check_min_args(
        scope,
        args.length(),
        2,
        "URLSearchParams",
        "append",
    ) {
        return;
    }
    let this = args.this();
    let Some(p) = get_usp_pairs_checked(scope, this) else {
        return;
    };
    let pre = "Failed to execute 'append' on 'URLSearchParams'";
    let Some(ks) = usv_string(scope, args.get(0), pre) else {
        return;
    };
    let Some(vs) = usv_string(scope, args.get(1), pre) else {
        return;
    };
    let k = v8_str(scope, &ks);
    let v = v8_str(scope, &vs);
    form_data_push_pair(scope, p, k.into(), v.into());
    usp_notify(scope, this);
}

unsafe extern "C" fn cb_usp_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    if !super::finalize_ladders::check_min_args(scope, args.length(), 1, "URLSearchParams", "get") {
        return;
    }
    let Some(p) = get_usp_pairs_checked(scope, args.this()) else {
        return;
    };
    let Some(ks) = usv_string(
        scope,
        args.get(0),
        "Failed to execute 'get' on 'URLSearchParams'",
    ) else {
        return;
    };
    let k = v8_str(scope, &ks);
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
    if !super::finalize_ladders::check_min_args(
        scope,
        args.length(),
        1,
        "URLSearchParams",
        "getAll",
    ) {
        return;
    }
    let Some(p) = get_usp_pairs_checked(scope, args.this()) else {
        return;
    };
    let Some(ks) = usv_string(
        scope,
        args.get(0),
        "Failed to execute 'getAll' on 'URLSearchParams'",
    ) else {
        return;
    };
    let k = v8_str(scope, &ks);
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
    if !super::finalize_ladders::check_min_args(scope, args.length(), 2, "URLSearchParams", "set") {
        return;
    }
    let this = args.this();
    let Some(p) = get_usp_pairs_checked(scope, this) else {
        return;
    };
    let pre = "Failed to execute 'set' on 'URLSearchParams'";
    let Some(ks) = usv_string(scope, args.get(0), pre) else {
        return;
    };
    let Some(vs) = usv_string(scope, args.get(1), pre) else {
        return;
    };
    let k = v8_str(scope, &ks);
    let v = v8_str(scope, &vs);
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
    if !super::finalize_ladders::check_min_args(
        scope,
        args.length(),
        1,
        "URLSearchParams",
        "delete",
    ) {
        return;
    }
    let this = args.this();
    let Some(p) = get_usp_pairs_checked(scope, this) else {
        return;
    };
    let pre = "Failed to execute 'delete' on 'URLSearchParams'";
    let Some(ks) = usv_string(scope, args.get(0), pre) else {
        return;
    };
    let k = v8_str(scope, &ks);
    let v_arg = args.get(1);
    let hv = !v_arg.is_undefined();
    let v_str = if hv {
        let Some(vs) = usv_string(scope, v_arg, pre) else {
            return;
        };
        Some(v8_str(scope, &vs))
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
    if !super::finalize_ladders::check_min_args(scope, args.length(), 1, "URLSearchParams", "has") {
        return;
    }
    let Some(p) = get_usp_pairs_checked(scope, args.this()) else {
        return;
    };
    let pre = "Failed to execute 'has' on 'URLSearchParams'";
    let Some(ks) = usv_string(scope, args.get(0), pre) else {
        return;
    };
    let k = v8_str(scope, &ks);
    let v_arg = args.get(1);
    let hv = !v_arg.is_undefined();
    let v_str = if hv {
        let Some(vs) = usv_string(scope, v_arg, pre) else {
            return;
        };
        Some(v8_str(scope, &vs))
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
    let Some(p) = get_usp_pairs_checked(scope, this) else {
        return;
    };
    let len = p.length();
    let mut items: Vec<(Vec<u16>, Local<'_, v8::Value>)> =
        Vec::with_capacity((len as usize).min(4_096));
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
    let Some(p) = get_usp_pairs_checked(scope, args.this()) else {
        return;
    };
    rv.set_uint32(p.length());
}

unsafe extern "C" fn cb_usp_to_string(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    if get_usp_pairs_checked(scope, args.this()).is_none() {
        return;
    }
    let s = usp_serialize(scope, args.this());
    rv.set(v8_str(scope, &s).into());
}

unsafe extern "C" fn cb_usp_for_each(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if !super::finalize_ladders::check_min_args(
        scope,
        args.length(),
        1,
        "URLSearchParams",
        "forEach",
    ) {
        return;
    }
    let this = args.this();
    if get_usp_pairs_checked(scope, this).is_none() {
        return;
    }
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
    let Some(p) = get_usp_pairs_checked(scope, args.this()) else {
        return;
    };
    rv.set(make_pair_iterator(scope, p.into(), 3).into());
}

unsafe extern "C" fn cb_usp_keys(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let Some(p) = get_usp_pairs_checked(scope, args.this()) else {
        return;
    };
    rv.set(make_pair_iterator(scope, p.into(), 1).into());
}

unsafe extern "C" fn cb_usp_values(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let Some(p) = get_usp_pairs_checked(scope, args.this()) else {
        return;
    };
    rv.set(make_pair_iterator(scope, p.into(), 2).into());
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
    super::finalize_ladders::mark_proto_self_arity_batch(
        scope,
        proto,
        "URLSearchParams",
        &[
            ("append", 2, false),
            ("get", 1, false),
            ("getAll", 1, false),
            ("set", 2, false),
            ("delete", 1, false),
            ("has", 1, false),
            ("forEach", 1, false),
        ],
    );

    if let Some(entries_fn) = get_prop(scope, proto, "entries") {
        let sym = v8::Symbol::get_iterator(scope);
        let mut desc = v8::PropertyDescriptor::new_from_value_writable(entries_fn, true);
        desc.set_enumerable(false);
        desc.set_configurable(true);
        let _ = proto.define_property(scope, sym.into(), &desc);
    }

    {
        let pk = v8_str(scope, "prototype");
        let _ = ctor.define_own_property(
            scope,
            pk.into(),
            proto.into(),
            v8::PropertyAttribute::READ_ONLY
                | v8::PropertyAttribute::DONT_ENUM
                | v8::PropertyAttribute::DONT_DELETE,
        );
    }
    set_prop(scope, global, "URLSearchParams", ctor.into());
}
