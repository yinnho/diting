//! Phase D1e: Blob, File, and FormData (+ shared collection/iterable helpers).
//!
//! Replaces:
//! - `blob_file.js`
//! - `form_data.js`

use v8::{self, FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, ReturnValue};

use super::convert::throw_type_error;
use super::dom_shims_d1c::install_hidden_val;
use super::finalize_window::{make_native_fn, RawCb};
pub use super::form_data_d1e::install_form_data;
pub(super) use super::form_data_d1e::{cb_call_entries, form_data_push_pair};
use super::form_data_d1e::{
    cb_fd_append, cb_fd_delete, cb_fd_entries, cb_fd_for_each, cb_fd_get, cb_fd_get_all, cb_fd_has,
    cb_fd_keys, cb_fd_set, cb_fd_values, cb_form_data_ctor,
};
use super::tail_chrome157::make_ctor;
use super::tail_dom_canvas::{
    alloc_patch_slot, define_accessor, define_method_on, read_patch_slot,
};
use super::value_families::is_instance_of_global;

pub(crate) fn blob_form_d1e_external_refs() -> [RawCb; 20] {
    [
        cb_const_tag_get,
        cb_bytes_to_binary_string,
        cb_blob_ctor,
        cb_blob_slice,
        cb_blob_text,
        cb_blob_array_buffer,
        cb_blob_bytes,
        cb_file_ctor,
        cb_form_data_ctor,
        cb_fd_append,
        cb_fd_set,
        cb_fd_delete,
        cb_fd_get,
        cb_fd_get_all,
        cb_fd_has,
        cb_fd_entries,
        cb_fd_keys,
        cb_fd_values,
        cb_call_entries,
        cb_fd_for_each,
    ]
}

// ============================================================================
// Shared local helpers
// ============================================================================

#[inline]
pub(crate) fn v8_str<'s>(scope: &mut v8::PinScope<'s, '_>, s: &str) -> Local<'s, v8::String> {
    if s.len() <= 32 && s.is_ascii() {
        v8::String::new_from_one_byte(scope, s.as_bytes(), v8::NewStringType::Internalized).unwrap()
    } else if let Some(st) = v8::String::new(scope, s) {
        st
    } else {
        let msg = v8::String::new(scope, "Invalid string length").unwrap();
        let err = v8::Exception::range_error(scope, msg);
        scope.throw_exception(err);
        v8::String::empty(scope)
    }
}

#[inline]
pub(crate) fn get_prop<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
    name: &str,
) -> Option<Local<'s, v8::Value>> {
    let k = v8_str(scope, name);
    obj.get(scope, k.into())
}

#[inline]
pub(crate) fn set_prop(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    name: &str,
    val: Local<'_, v8::Value>,
) {
    let k = v8_str(scope, name);
    let _ = obj.set(scope, k.into(), val);
}

#[inline]
pub(crate) fn call_method<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    recv: Local<'_, v8::Object>,
    name: &str,
    args: &[Local<'_, v8::Value>],
) -> Option<Local<'s, v8::Value>> {
    let f = get_prop(scope, recv, name)?;
    let func = Local::<v8::Function>::try_from(f).ok()?;
    func.call(scope, recv.into(), args)
}

#[inline]
pub(super) fn call_global<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    name: &str,
    args: &[Local<'_, v8::Value>],
) -> Option<Local<'s, v8::Value>> {
    let f = get_prop(scope, global, name)?;
    let func = Local::<v8::Function>::try_from(f).ok()?;
    func.call(scope, global.into(), args)
}

#[inline]
fn promise_resolve<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    val: Local<'_, v8::Value>,
) -> Local<'s, v8::Value> {
    let resolver = v8::PromiseResolver::new(scope).unwrap();
    let _ = resolver.resolve(scope, val);
    resolver.get_promise(scope).into()
}

#[inline]
fn promise_reject_illegal<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Value> {
    let msg = v8_str(scope, "Illegal invocation");
    let err = v8::Exception::type_error(scope, msg);
    let resolver = v8::PromiseResolver::new(scope).unwrap();
    let _ = resolver.reject(scope, err);
    resolver.get_promise(scope).into()
}

#[inline]
fn is_blob_this(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
) -> bool {
    if !is_instance_of_global(scope, global, this.into(), "Blob") {
        return false;
    }
    let bk = v8_str(scope, "_bytes");
    this.has_own_property(scope, bk.into()) == Some(true)
}

pub(super) fn def_named_accessor(
    scope: &mut v8::PinScope<'_, '_>,
    proto: Local<v8::Object>,
    name: &str,
    getter: Option<RawCb>,
    setter: Option<RawCb>,
) {
    let g = getter.and_then(|cb| {
        let gn = format!("get {name}");
        make_native_fn(scope, cb, &gn, 0, None)
    });
    let s = setter.and_then(|cb| {
        let sn = format!("set {name}");
        make_native_fn(scope, cb, &sn, 1, None)
    });
    let k: Local<Name> = v8_str(scope, name).into();
    define_accessor(scope, proto, k, g, s);
}

pub(super) fn define_to_string_tag_getter(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    proto: Local<v8::Object>,
    tag: &'static str,
) {
    let sym: Local<Name> = v8::Symbol::get_to_string_tag(scope).into();
    let tag_v = v8_str(scope, tag);
    let slot = alloc_patch_slot(scope, global, tag_v.into());
    let slot_v = v8::Integer::new(scope, slot);
    if let Some(getter) = make_native_fn(
        scope,
        cb_const_tag_get,
        "get [Symbol.toStringTag]",
        0,
        Some(slot_v.into()),
    ) {
        let mut desc =
            v8::PropertyDescriptor::new_from_get_set(getter.into(), v8::undefined(scope).into());
        desc.set_enumerable(false);
        desc.set_configurable(true);
        let _ = proto.define_property(scope, sym, &desc);
    }
}

unsafe extern "C" fn cb_const_tag_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let global = scope.get_current_context().global(scope);
    let idx = args.data().int32_value(scope).unwrap_or(-1);
    if let Some(v) = read_patch_slot(scope, global, idx) {
        rv.set(v);
    }
}

/// Collect all values from a JS iterable (`val[Symbol.iterator]()`), capped at
/// `max_items` items (throwing `RangeError` if exceeded). Returns `None` if an
/// exception was thrown during iteration.
pub(super) fn collect_iterable_capped<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    val: Local<'_, v8::Value>,
    max_items: usize,
) -> Option<Vec<Local<'s, v8::Value>>> {
    let obj = val.to_object(scope)?;
    let sym = v8::Symbol::get_iterator(scope);
    let iter_fn_v = obj.get(scope, sym.into())?;
    let Ok(iter_fn) = Local::<v8::Function>::try_from(iter_fn_v) else {
        throw_type_error(scope, "The provided value is not iterable");
        return None;
    };
    let iter_v = iter_fn.call(scope, val, &[])?;
    let Ok(iter_obj) = Local::<v8::Object>::try_from(iter_v) else {
        throw_type_error(
            scope,
            "Result of the Symbol.iterator method is not an object",
        );
        return None;
    };
    let next_v = get_prop(scope, iter_obj, "next")?;
    let Ok(next_fn) = Local::<v8::Function>::try_from(next_v) else {
        throw_type_error(scope, "The iterator's 'next' property is not callable.");
        return None;
    };
    let mut items = Vec::new();
    loop {
        if (items.len() & 0x3ff) == 0 && scope.is_execution_terminating() {
            return None;
        }
        if items.len() >= max_items {
            super::convert::throw_range_error(
                scope,
                "Sequence length exceeds maximum supported limit.",
            );
            return None;
        }
        let step_v = next_fn.call(scope, iter_obj.into(), &[])?;
        let Ok(step) = Local::<v8::Object>::try_from(step_v) else {
            throw_type_error(scope, "Iterator result is not an object");
            return None;
        };
        let done = get_prop(scope, step, "done")?.boolean_value(scope);
        if done {
            break;
        }
        let item = get_prop(scope, step, "value")?;
        items.push(item);
    }
    Some(items)
}

/// Collect all values from a JS iterable (`val[Symbol.iterator]()`).
/// Returns `None` if an exception was thrown during iteration.
pub(super) fn collect_iterable<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    val: Local<'_, v8::Value>,
) -> Option<Vec<Local<'s, v8::Value>>> {
    collect_iterable_capped(scope, val, 65_536)
}

pub(super) fn has_symbol_iterator(
    scope: &mut v8::PinScope<'_, '_>,
    val: Local<'_, v8::Value>,
) -> bool {
    if val.is_null_or_undefined() {
        return false;
    }
    let Some(obj) = val.to_object(scope) else {
        return false;
    };
    let sym = v8::Symbol::get_iterator(scope);
    obj.get(scope, sym.into()).is_some_and(|v| v.is_function())
}

fn uint8_array_from_slice<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    data: &[u8],
) -> Local<'s, v8::Uint8Array> {
    super::v8_util::uint8_array_from_slice(scope, data)
}

pub(crate) fn copy_uint8_view_bytes(view: Local<'_, v8::ArrayBufferView>) -> Vec<u8> {
    super::v8_util::bytes_from_buffer_source(view.into()).unwrap_or_default()
}

pub(crate) fn copy_array_buffer_bytes(ab: Local<'_, v8::ArrayBuffer>) -> Vec<u8> {
    super::v8_util::bytes_from_buffer_source(ab.into()).unwrap_or_default()
}

fn read_blob_bytes(scope: &mut v8::PinScope<'_, '_>, obj: Local<'_, v8::Object>) -> Vec<u8> {
    if let Some(bv) = get_prop(scope, obj, "_bytes") {
        if let Ok(view) = Local::<v8::ArrayBufferView>::try_from(bv) {
            return copy_uint8_view_bytes(view);
        }
    }
    Vec::new()
}

fn get_iterator_proto<'s>(scope: &mut v8::PinScope<'s, '_>) -> Option<Local<'s, v8::Value>> {
    let arr = v8::Array::new(scope, 0);
    let sym = v8::Symbol::get_iterator(scope);
    let f = arr.get(scope, sym.into())?;
    let func = Local::<v8::Function>::try_from(f).ok()?;
    let it = func.call(scope, arr.into(), &[])?;
    let it_obj = Local::<v8::Object>::try_from(it).ok()?;
    let arr_iter_proto = it_obj.get_prototype(scope)?;
    let arr_iter_obj = Local::<v8::Object>::try_from(arr_iter_proto).ok()?;
    arr_iter_obj.get_prototype(scope)
}

/// Build a JS iterator object over a backing JS Array of `[k, v]` pairs (`_d` or `_p`).
/// `mode`: 0 = entries (live pair), 1 = keys, 2 = values, 3 = entries (cloned `[k, v]`).
pub(super) fn make_pair_iterator<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    pairs: Local<'_, v8::Value>,
    mode: i32,
) -> Local<'s, v8::Object> {
    let iter = v8::Object::new(scope);
    if let Some(ip) = get_iterator_proto(scope) {
        let _ = iter.set_prototype(scope, ip);
    }
    let state = v8::Object::new(scope);
    set_prop(scope, state, "a", pairs);
    let z = v8::Integer::new(scope, 0);
    set_prop(scope, state, "i", z.into());
    let m = v8::Integer::new(scope, mode);
    set_prop(scope, state, "m", m.into());

    let next_fn = v8::Function::builder(
        |scope: &mut v8::PinScope<'_, '_>,
         args: v8::FunctionCallbackArguments<'_>,
         mut rv: v8::ReturnValue<'_>| {
            let Ok(st) = Local::<v8::Object>::try_from(args.data()) else {
                return;
            };
            let Some(arr_v) = get_prop(scope, st, "a") else {
                return;
            };
            let idx = get_prop(scope, st, "i")
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            let mode = get_prop(scope, st, "m")
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(0);
            let len = Local::<v8::Object>::try_from(arr_v)
                .ok()
                .and_then(|o| get_prop(scope, o, "length"))
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);

            let res = v8::Object::new(scope);
            if idx >= len {
                let u = v8::undefined(scope);
                let t = v8::Boolean::new(scope, true);
                set_prop(scope, res, "value", u.into());
                set_prop(scope, res, "done", t.into());
                rv.set(res.into());
                return;
            }
            let next_i = v8::Integer::new_from_unsigned(scope, idx + 1);
            set_prop(scope, st, "i", next_i.into());
            let pair_v = Local::<v8::Object>::try_from(arr_v)
                .ok()
                .and_then(|o| o.get_index(scope, idx))
                .unwrap_or_else(|| v8::undefined(scope).into());

            let out_val: Local<'_, v8::Value> = match mode {
                0 => pair_v,
                1 => Local::<v8::Object>::try_from(pair_v)
                    .ok()
                    .and_then(|p| p.get_index(scope, 0))
                    .unwrap_or_else(|| v8::undefined(scope).into()),
                2 => Local::<v8::Object>::try_from(pair_v)
                    .ok()
                    .and_then(|p| p.get_index(scope, 1))
                    .unwrap_or_else(|| v8::undefined(scope).into()),
                _ => {
                    if let Ok(p) = Local::<v8::Object>::try_from(pair_v) {
                        let k = p
                            .get_index(scope, 0)
                            .unwrap_or_else(|| v8::undefined(scope).into());
                        let v = p
                            .get_index(scope, 1)
                            .unwrap_or_else(|| v8::undefined(scope).into());
                        v8::Array::new_with_elements(scope, &[k, v]).into()
                    } else {
                        pair_v
                    }
                }
            };
            let f = v8::Boolean::new(scope, false);
            set_prop(scope, res, "value", out_val);
            set_prop(scope, res, "done", f.into());
            rv.set(res.into());
        },
    )
    .data(state.into())
    .build(scope)
    .unwrap();
    set_prop(scope, iter, "next", next_fn.into());
    iter
}

// ============================================================================
// 1. blob_file.js
// ============================================================================

enum BlobPart {
    Bytes(Vec<u8>),
    Str(String),
}

fn convert_blob_part(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    p: Local<'_, v8::Value>,
) -> Option<BlobPart> {
    if p.is_object() && is_instance_of_global(scope, global, p, "Blob") {
        let obj = Local::<v8::Object>::try_from(p).unwrap();
        return Some(BlobPart::Bytes(read_blob_bytes(scope, obj)));
    }
    if let Ok(ab) = Local::<v8::ArrayBuffer>::try_from(p) {
        return Some(BlobPart::Bytes(copy_array_buffer_bytes(ab)));
    }
    if let Ok(view) = Local::<v8::ArrayBufferView>::try_from(p) {
        return Some(BlobPart::Bytes(copy_uint8_view_bytes(view)));
    }
    let s = p.to_string(scope)?;
    Some(BlobPart::Str(s.to_rust_string_lossy(scope)))
}

fn normalize_native_endings(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            out.push('\n');
        } else {
            out.push(c);
        }
    }
    out
}

fn init_blob_instance(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    parts_val: Local<'_, v8::Value>,
    opts_val: Local<'_, v8::Value>,
    parts_required: bool,
) -> bool {
    let opts_obj = if opts_val.is_null_or_undefined() {
        v8::Object::new(scope)
    } else if let Ok(o) = Local::<v8::Object>::try_from(opts_val) {
        o
    } else {
        throw_type_error(
            scope,
            "Failed to construct 'Blob': parameter 2 ('options') is not an object.",
        );
        return false;
    };

    // Spec left-to-right conversion: parts first (ToString side effects),
    // then opts.endings (read once), then opts.type (read once).
    let mut conv: Vec<BlobPart> = Vec::new();
    if !parts_val.is_undefined() || parts_required {
        if !parts_val.is_object() {
            throw_type_error(
                scope,
                "Failed to construct 'Blob': The provided value cannot be converted to a sequence.",
            );
            return false;
        }
        let parts_obj = Local::<v8::Object>::try_from(parts_val).unwrap();
        let iter_sym = v8::Symbol::get_iterator(scope);
        let Some(iter_fn_v) = parts_obj.get(scope, iter_sym.into()) else {
            return false;
        };
        let Ok(iter_fn) = Local::<v8::Function>::try_from(iter_fn_v) else {
            throw_type_error(
                scope,
                "Failed to construct 'Blob': The provided value cannot be converted to a sequence.",
            );
            return false;
        };
        let Some(iter_v) = iter_fn.call(scope, parts_val, &[]) else {
            return false;
        };
        let Ok(iter_obj) = Local::<v8::Object>::try_from(iter_v) else {
            throw_type_error(
                scope,
                "Failed to construct 'Blob': Iterator result is not an object.",
            );
            return false;
        };
        let Some(next_v) = get_prop(scope, iter_obj, "next") else {
            return false;
        };
        let Ok(next_fn) = Local::<v8::Function>::try_from(next_v) else {
            throw_type_error(
                scope,
                "Failed to construct 'Blob': Iterator 'next' is not callable.",
            );
            return false;
        };
        const MAX_BLOB_PARTS: usize = 65_536;
        const MAX_BLOB_BYTES: usize = 256 * 1024 * 1024;
        let mut approx_bytes = 0usize;
        loop {
            if (conv.len() & 0x3ff) == 0 && scope.is_execution_terminating() {
                return false;
            }
            if conv.len() >= MAX_BLOB_PARTS {
                super::convert::throw_range_error(
                    scope,
                    "Failed to construct 'Blob': Sequence length exceeds maximum supported limit.",
                );
                return false;
            }
            let Some(step_v) = next_fn.call(scope, iter_obj.into(), &[]) else {
                return false;
            };
            let Ok(step_obj) = Local::<v8::Object>::try_from(step_v) else {
                throw_type_error(
                    scope,
                    "Failed to construct 'Blob': Iterator result is not an object.",
                );
                return false;
            };
            let Some(done_v) = get_prop(scope, step_obj, "done") else {
                return false;
            };
            if done_v.boolean_value(scope) {
                break;
            }
            let Some(val) = get_prop(scope, step_obj, "value") else {
                return false;
            };
            let Some(cp) = convert_blob_part(scope, global, val) else {
                return false;
            };
            let part_len = match &cp {
                BlobPart::Bytes(b) => b.len(),
                BlobPart::Str(s) => s.len(),
            };
            approx_bytes = approx_bytes.saturating_add(part_len);
            if approx_bytes > MAX_BLOB_BYTES {
                super::convert::throw_range_error(
                    scope,
                    "Failed to construct 'Blob': Blob size exceeds maximum supported limit.",
                );
                return false;
            }
            conv.push(cp);
        }
    }

    let Some(endings_raw) = get_prop(scope, opts_obj, "endings") else {
        return false;
    };
    let endings = if endings_raw.is_undefined() {
        "transparent".to_string()
    } else {
        let Some(s) = endings_raw.to_string(scope) else {
            return false;
        };
        s.to_rust_string_lossy(scope)
    };
    if endings != "transparent" && endings != "native" {
        let msg = format!(
            "Failed to construct 'Blob': The provided value '{endings}' is not a valid enum value of type EndingType."
        );
        throw_type_error(scope, &msg);
        return false;
    }
    let native = endings == "native";

    let mut combined: Vec<u8> = Vec::new();
    for part in conv {
        match part {
            BlobPart::Bytes(b) => combined.extend_from_slice(&b),
            BlobPart::Str(s) => {
                if native {
                    combined.extend_from_slice(normalize_native_endings(&s).as_bytes());
                } else {
                    combined.extend_from_slice(s.as_bytes());
                }
            }
        }
    }
    let total = combined.len();
    let u8_arr = uint8_array_from_slice(scope, &combined);
    set_prop(scope, this, "_bytes", u8_arr.into());

    if let Some(slot_v) = call_global(scope, global, "__diting_liftSlot", &[this.into()]) {
        if let Ok(slot) = Local::<v8::Object>::try_from(slot_v) {
            let sz = v8::Number::new(scope, total as f64);
            set_prop(scope, slot, "size", sz.into());
            let Some(type_raw) = get_prop(scope, opts_obj, "type") else {
                return false;
            };
            let t_str = if type_raw.is_undefined() {
                String::new()
            } else {
                let Some(s) = type_raw.to_string(scope) else {
                    return false;
                };
                s.to_rust_string_lossy(scope)
            };
            let clean_type = if t_str.bytes().all(|b| (0x20..=0x7E).contains(&b)) {
                t_str.to_ascii_lowercase()
            } else {
                String::new()
            };
            let tv = v8_str(scope, &clean_type);
            set_prop(scope, slot, "type", tv.into());
        }
    }
    let _ = call_global(scope, global, "__hideOwn", &[this.into()]);
    true
}

unsafe extern "C" fn cb_bytes_to_binary_string(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);

    let val = args.get(0);
    if let Ok(view) = Local::<v8::ArrayBufferView>::try_from(val) {
        let bytes = copy_uint8_view_bytes(view);
        let s = v8::String::new_from_one_byte(scope, &bytes, v8::NewStringType::Normal)
            .unwrap_or_else(|| v8_str(scope, ""));
        rv.set(s.into());
        return;
    }
    if let Ok(obj) = Local::<v8::Object>::try_from(val) {
        let len = get_prop(scope, obj, "length")
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0)
            .min(64 * 1024 * 1024);
        let mut units: Vec<u16> = Vec::with_capacity((len as usize).min(65_536));
        for i in 0..len {
            if (i & 1023) == 1023 && scope.is_execution_terminating() {
                break;
            }
            let b = obj
                .get_index(scope, i)
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0) as u16;
            units.push(b);
        }
        let s = v8::String::new_from_two_byte(scope, &units, v8::NewStringType::Normal)
            .unwrap_or_else(|| v8_str(scope, ""));
        rv.set(s.into());
        return;
    }
    rv.set(v8_str(scope, "").into());
}

unsafe extern "C" fn cb_blob_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    if !args.is_construct_call() {
        throw_type_error(
            scope,
            "Class constructor Blob cannot be invoked without 'new'",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    if init_blob_instance(scope, global, this, args.get(0), args.get(1), false) {
        rv.set(this.into());
    }
}

unsafe extern "C" fn cb_blob_slice(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    if !is_blob_this(scope, global, this) {
        throw_type_error(scope, "Illegal invocation");
        return;
    }

    let len = get_prop(scope, this, "size")
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    let start_v = args.get(0);
    let s = if start_v.is_undefined() {
        0.0
    } else {
        let Some(mut sn) = start_v.number_value(scope) else {
            return;
        };
        if sn.is_nan() {
            sn = 0.0;
        } else if sn.is_finite() {
            sn = sn.round_ties_even();
        }
        if sn < 0.0 {
            (len + sn).max(0.0)
        } else {
            sn.min(len)
        }
    };
    let end_v = args.get(1);
    let mut e = if end_v.is_undefined() {
        len
    } else {
        let Some(mut en) = end_v.number_value(scope) else {
            return;
        };
        if en.is_nan() {
            en = 0.0;
        } else if en.is_finite() {
            en = en.round_ties_even();
        }
        if en < 0.0 {
            (len + en).max(0.0)
        } else {
            en.min(len)
        }
    };
    if e < s {
        e = s;
    }
    let ct = args.get(2);
    let clean_ct = if ct.is_undefined() {
        String::new()
    } else {
        let Some(cs) = ct.to_string(scope) else {
            return;
        };
        let raw_ct = cs.to_rust_string_lossy(scope);
        if raw_ct.bytes().all(|b| (0x20..=0x7E).contains(&b)) {
            raw_ct.to_ascii_lowercase()
        } else {
            String::new()
        }
    };
    let bytes = read_blob_bytes(scope, this);
    let si = (s.max(0.0) as usize).min(bytes.len());
    let ei = (e.max(0.0) as usize).min(bytes.len());
    let sliced = if si <= ei { &bytes[si..ei] } else { &[] };

    let blob_ctor_slot = args.data().int32_value(scope).unwrap_or(-1);
    let blob_ctor_v =
        read_patch_slot(scope, global, blob_ctor_slot).or_else(|| get_prop(scope, global, "Blob"));
    let Some(blob_ctor_v) = blob_ctor_v else {
        return;
    };
    let Ok(blob_ctor) = Local::<v8::Function>::try_from(blob_ctor_v) else {
        return;
    };
    let empty_arr = v8::Array::new(scope, 0);
    let opts = v8::Object::new(scope);
    let ct_v8 = v8_str(scope, &clean_ct);
    set_prop(scope, opts, "type", ct_v8.into());
    let Some(out_obj) = blob_ctor.new_instance(scope, &[empty_arr.into(), opts.into()]) else {
        return;
    };
    let sliced_u8 = uint8_array_from_slice(scope, sliced);
    set_prop(scope, out_obj, "_bytes", sliced_u8.into());
    if let Some(slot_v) = call_global(scope, global, "__diting_liftSlot", &[out_obj.into()]) {
        if let Ok(slot) = Local::<v8::Object>::try_from(slot_v) {
            let sz = v8::Number::new(scope, sliced.len() as f64);
            set_prop(scope, slot, "size", sz.into());
        }
    }
    rv.set(out_obj.into());
}

unsafe extern "C" fn cb_blob_text(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    if !is_blob_this(scope, global, this) {
        rv.set(promise_reject_illegal(scope));
        return;
    }
    let bytes = read_blob_bytes(scope, this);
    let slice = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&bytes);
    let decoded = String::from_utf8_lossy(slice);
    let s = v8_str(scope, &decoded);
    rv.set(promise_resolve(scope, s.into()));
}

unsafe extern "C" fn cb_blob_array_buffer(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    if !is_blob_this(scope, global, this) {
        rv.set(promise_reject_illegal(scope));
        return;
    }
    let bytes_v = get_prop(scope, this, "_bytes")
        .unwrap_or_else(|| uint8_array_from_slice(scope, &[]).into());
    let ab = call_global(scope, global, "_arrayBufferFromBytes", &[bytes_v]).unwrap_or_else(|| {
        let bytes = read_blob_bytes(scope, this);
        let ab = v8::ArrayBuffer::new(scope, bytes.len());
        let bs = ab.get_backing_store();
        for (i, &b) in bytes.iter().enumerate() {
            bs[i].set(b);
        }
        ab.into()
    });
    rv.set(promise_resolve(scope, ab));
}

unsafe extern "C" fn cb_blob_bytes(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    if !is_blob_this(scope, global, this) {
        rv.set(promise_reject_illegal(scope));
        return;
    }
    let bytes = read_blob_bytes(scope, this);
    let u8_copy = uint8_array_from_slice(scope, &bytes);
    rv.set(promise_resolve(scope, u8_copy.into()));
}

unsafe extern "C" fn cb_file_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    if !args.is_construct_call() {
        throw_type_error(
            scope,
            "Class constructor File cannot be invoked without 'new'",
        );
        return;
    }
    if args.length() < 2 {
        let msg = format!(
            "Failed to construct 'File': 2 arguments required, but only {} present.",
            args.length()
        );
        throw_type_error(scope, &msg);
        return;
    }
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let opts_v = args.get(2);
    let opts_obj = if opts_v.is_null_or_undefined() {
        v8::Object::new(scope)
    } else if let Ok(o) = Local::<v8::Object>::try_from(opts_v) {
        o
    } else {
        throw_type_error(
            scope,
            "Failed to construct 'File': parameter 3 ('options') is not an object.",
        );
        return;
    };
    if !init_blob_instance(scope, global, this, args.get(0), opts_obj.into(), true) {
        return;
    }
    if let Some(slot_v) = call_global(scope, global, "__diting_liftSlot", &[this.into()]) {
        if let Ok(slot) = Local::<v8::Object>::try_from(slot_v) {
            let Some(name_s) = args.get(1).to_string(scope) else {
                return;
            };
            set_prop(scope, slot, "name", name_s.into());
            let Some(lm_raw) = get_prop(scope, opts_obj, "lastModified") else {
                return;
            };
            let lm_val: Local<'_, v8::Value> = if !lm_raw.is_undefined() {
                let Some(n) = lm_raw.number_value(scope) else {
                    return;
                };
                let clamped = if n.is_nan() { 0.0 } else { n.trunc() };
                v8::Number::new(scope, clamped).into()
            } else {
                get_prop(scope, global, "Date")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .and_then(|d| call_method(scope, d, "now", &[]))
                    .unwrap_or_else(|| v8::Number::new(scope, 0.0).into())
            };
            set_prop(scope, slot, "lastModified", lm_val);
        }
    }
    rv.set(this.into());
}

pub fn install_blob_file(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    if let Some(f_bin) = make_native_fn(
        scope,
        cb_bytes_to_binary_string,
        "_bytesToBinaryString",
        1,
        None,
    ) {
        install_hidden_val(scope, global, "_bytesToBinaryString", f_bin.into());
    }

    if !get_prop(scope, global, "Blob").is_some_and(|v| v.boolean_value(scope)) {
        if let Some(blob_ctor) = make_ctor(scope, cb_blob_ctor, "Blob", 2, None) {
            let blob_slot = alloc_patch_slot(scope, global, blob_ctor.into());
            let blob_slot_v = v8::Integer::new(scope, blob_slot);
            let blob_proto = get_prop(scope, blob_ctor.into(), "prototype")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .unwrap();
            define_to_string_tag_getter(scope, global, blob_proto, "Blob");
            define_method_on(
                scope,
                blob_proto,
                "slice",
                cb_blob_slice,
                3,
                Some(blob_slot_v.into()),
            );
            define_method_on(scope, blob_proto, "text", cb_blob_text, 0, None);
            define_method_on(
                scope,
                blob_proto,
                "arrayBuffer",
                cb_blob_array_buffer,
                0,
                None,
            );
            define_method_on(scope, blob_proto, "bytes", cb_blob_bytes, 0, None);
            set_prop(scope, global, "Blob", blob_ctor.into());
        }
    }

    if !get_prop(scope, global, "File").is_some_and(|v| v.boolean_value(scope)) {
        if let Some(file_ctor) = make_ctor(scope, cb_file_ctor, "File", 3, None) {
            let file_proto = get_prop(scope, file_ctor.into(), "prototype")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .unwrap();
            if let Some(blob_ctor_v) = get_prop(scope, global, "Blob") {
                if let Ok(blob_ctor_obj) = Local::<v8::Object>::try_from(blob_ctor_v) {
                    let _ = file_ctor.set_prototype(scope, blob_ctor_v);
                    if let Some(blob_proto) = get_prop(scope, blob_ctor_obj, "prototype") {
                        let _ = file_proto.set_prototype(scope, blob_proto);
                    }
                }
            }
            define_to_string_tag_getter(scope, global, file_proto, "File");
            set_prop(scope, global, "File", file_ctor.into());
        }
    }
}
