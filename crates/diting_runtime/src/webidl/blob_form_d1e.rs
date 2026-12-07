//! Phase D1e: Blob, File, and FormData (+ shared collection/iterable helpers).
//!
//! Replaces:
//! - `blob_file.js`
//! - `form_data.js`

use v8::{self, FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, ReturnValue};

use super::convert::throw_type_error;
use super::dom_shims_d1c::install_hidden_val;
use super::finalize_window::{make_native_fn, RawCb};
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
pub(super) fn v8_str<'s>(scope: &mut v8::PinScope<'s, '_>, s: &str) -> Local<'s, v8::String> {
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
pub(super) fn get_prop<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
    name: &str,
) -> Option<Local<'s, v8::Value>> {
    let k = v8_str(scope, name);
    obj.get(scope, k.into())
}

#[inline]
pub(super) fn set_prop(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    name: &str,
    val: Local<'_, v8::Value>,
) {
    let k = v8_str(scope, name);
    let _ = obj.set(scope, k.into(), val);
}

#[inline]
pub(super) fn call_method<'s>(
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

/// Collect all values from a JS iterable (`val[Symbol.iterator]()`).
/// Returns `None` if an exception was thrown during iteration.
pub(super) fn collect_iterable<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    val: Local<'_, v8::Value>,
) -> Option<Vec<Local<'s, v8::Value>>> {
    let obj = val.to_object(scope)?;
    let sym = v8::Symbol::get_iterator(scope);
    let iter_fn_v = obj.get(scope, sym.into())?;
    let iter_fn = Local::<v8::Function>::try_from(iter_fn_v).ok()?;
    let iter_v = iter_fn.call(scope, val, &[])?;
    let iter_obj = Local::<v8::Object>::try_from(iter_v).ok()?;
    let next_v = get_prop(scope, iter_obj, "next")?;
    let next_fn = Local::<v8::Function>::try_from(next_v).ok()?;
    let mut items = Vec::new();
    loop {
        let step_v = next_fn.call(scope, iter_obj.into(), &[])?;
        let step = Local::<v8::Object>::try_from(step_v).ok()?;
        let done = get_prop(scope, step, "done")?.boolean_value(scope);
        if done {
            break;
        }
        let item = get_prop(scope, step, "value").unwrap_or_else(|| v8::undefined(scope).into());
        items.push(item);
    }
    Some(items)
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
    let ab = v8::ArrayBuffer::new(scope, data.len());
    if !data.is_empty() {
        let bs = ab.get_backing_store();
        for (i, &b) in data.iter().enumerate() {
            bs[i].set(b);
        }
    }
    v8::Uint8Array::new(scope, ab, 0, data.len()).unwrap()
}

fn copy_uint8_view_bytes(view: Local<'_, v8::ArrayBufferView>) -> Vec<u8> {
    let len = view.byte_length();
    let mut out = vec![0u8; len];
    if len > 0 {
        view.copy_contents(&mut out);
    }
    out
}

fn copy_array_buffer_bytes(ab: Local<'_, v8::ArrayBuffer>) -> Vec<u8> {
    let len = ab.byte_length();
    let bs = ab.get_backing_store();
    let mut out = Vec::with_capacity(len);
    for i in 0..len {
        out.push(bs[i].get());
    }
    out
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
    if p.is_null_or_undefined() {
        return Some(BlobPart::Bytes(Vec::new()));
    }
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
    if !parts_val.is_null_or_undefined() {
        if parts_val.is_string() || !has_symbol_iterator(scope, parts_val) {
            throw_type_error(
                scope,
                "Failed to construct 'Blob': The provided value cannot be converted to a sequence.",
            );
            return false;
        }
        let Some(items) = collect_iterable(scope, parts_val) else {
            return false;
        };
        for p in items {
            let Some(cp) = convert_blob_part(scope, global, p) else {
                return false;
            };
            conv.push(cp);
        }
    }

    let Some(endings_raw) = get_prop(scope, opts_obj, "endings") else {
        return false;
    };
    let endings = if endings_raw.is_null_or_undefined() {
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
            let t_str = if type_raw.is_null_or_undefined() {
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
            .unwrap_or(0);
        let mut units: Vec<u16> = Vec::with_capacity(len as usize);
        for i in 0..len {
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
    if init_blob_instance(scope, global, this, args.get(0), args.get(1)) {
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
            sn = sn.trunc();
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
            en = en.trunc();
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
    let decoded = String::from_utf8_lossy(&bytes);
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
    if !init_blob_instance(scope, global, this, args.get(0), opts_obj.into()) {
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

// ============================================================================
// 2. form_data.js
// ============================================================================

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
) -> Option<Local<'s, v8::Value>> {
    if val.is_object() && is_instance_of_global(scope, global, val, "Blob") {
        if !filename.is_undefined() {
            let file_ctor_v = get_prop(scope, global, "File")?;
            let file_ctor = Local::<v8::Function>::try_from(file_ctor_v).ok()?;
            let parts = v8::Array::new_with_elements(scope, &[val]);
            let fname_s = filename.to_string(scope)?;
            let opts = v8::Object::new(scope);
            if let Ok(v_obj) = Local::<v8::Object>::try_from(val) {
                if let Some(ty) = get_prop(scope, v_obj, "type") {
                    set_prop(scope, opts, "type", ty);
                }
            }
            let f = file_ctor.new_instance(scope, &[parts.into(), fname_s.into(), opts.into()])?;
            return Some(f.into());
        }
        return Some(val);
    }
    Some(val.to_string(scope)?.into())
}

unsafe extern "C" fn cb_form_data_ctor(info: *const FunctionCallbackInfo) {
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
    if !form_v.boolean_value(scope) {
        rv.set(this.into());
        return;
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
                    let Some(name_v) = get_prop(scope, el, "name") else {
                        continue;
                    };
                    if !name_v.boolean_value(scope) {
                        continue;
                    }
                    if get_prop(scope, el, "disabled").is_some_and(|v| v.boolean_value(scope)) {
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

unsafe extern "C" fn cb_fd_append(info: *const FunctionCallbackInfo) {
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
    let Some(v) = form_data_coerce_val(scope, global, args.get(1), args.get(2)) else {
        return;
    };
    form_data_push_pair(scope, d, k.into(), v);
}

unsafe extern "C" fn cb_fd_set(info: *const FunctionCallbackInfo) {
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
    let Some(v) = form_data_coerce_val(scope, global, args.get(1), args.get(2)) else {
        return;
    };
    let len = d.length();
    let mut replaced = false;
    let mut kept = Vec::with_capacity(len as usize + 1);
    for i in 0..len {
        if let Some(p_v) = d.get_index(scope, i) {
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
    }
    if !replaced {
        let pair = v8::Array::new_with_elements(scope, &[k.into(), v]);
        kept.push(pair.into());
    }
    let next = v8::Array::new_with_elements(scope, &kept);
    set_prop(scope, this, "_d", next.into());
}

unsafe extern "C" fn cb_fd_delete(info: *const FunctionCallbackInfo) {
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
    let len = d.length();
    let mut kept = Vec::new();
    for i in 0..len {
        if let Some(p_v) = d.get_index(scope, i) {
            if let Ok(p) = Local::<v8::Object>::try_from(p_v) {
                if let Some(pk) = p.get_index(scope, 0) {
                    if pk.to_rust_string_lossy(scope) != k_rs {
                        kept.push(p_v);
                    }
                }
            }
        }
    }
    let next = v8::Array::new_with_elements(scope, &kept);
    set_prop(scope, this, "_d", next.into());
}

unsafe extern "C" fn cb_fd_get(info: *const FunctionCallbackInfo) {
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
    for i in 0..d.length() {
        if let Some(p_v) = d.get_index(scope, i) {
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
    }
    rv.set_null();
}

unsafe extern "C" fn cb_fd_get_all(info: *const FunctionCallbackInfo) {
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
    for i in 0..d.length() {
        if let Some(p_v) = d.get_index(scope, i) {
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
    }
    rv.set(v8::Array::new_with_elements(scope, &out).into());
}

unsafe extern "C" fn cb_fd_has(info: *const FunctionCallbackInfo) {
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
    for i in 0..d.length() {
        if let Some(p_v) = d.get_index(scope, i) {
            if let Ok(p) = Local::<v8::Object>::try_from(p_v) {
                if let Some(pk) = p.get_index(scope, 0) {
                    if pk.to_rust_string_lossy(scope) == k_rs {
                        rv.set_bool(true);
                        return;
                    }
                }
            }
        }
    }
    rv.set_bool(false);
}

unsafe extern "C" fn cb_fd_entries(info: *const FunctionCallbackInfo) {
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

unsafe extern "C" fn cb_fd_keys(info: *const FunctionCallbackInfo) {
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

unsafe extern "C" fn cb_fd_values(info: *const FunctionCallbackInfo) {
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

unsafe extern "C" fn cb_fd_for_each(info: *const FunctionCallbackInfo) {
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
    let len = d.length();
    for i in 0..len {
        if let Some(p_v) = d.get_index(scope, i) {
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
