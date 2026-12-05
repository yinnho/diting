//! Native Rust implementation of the `globalThis.__diting_P` WebIDL helper
//! bridge (Phase C3c-4b, retires `platform/core.js`).
//!
//! Currently consumed by `audio.js` (`OfflineAudioContext`,
//! `OfflineAudioCompletionEvent`, `IIRFilterNode`) for WebIDL argument checks,
//! dictionary expansion, and conversions. Also ensures `globalThis.__ditingTOM`
//! exists ahead of `typedom_math.js` and `finalize_surface`.

use super::convert::{dom_string, double, fail, unrestricted_double, unsigned_long, usv_string};
use super::finalize_window::{make_native_fn, RawCb};
use super::value_families::{push_hide_list, require_args};
use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, PropertyAttribute, ReturnValue};

pub(crate) fn prelude_bridge_external_refs() -> [RawCb; 9] {
    [
        cb_p_fail,
        cb_p_args,
        cb_p_dict,
        cb_conv_dom_string,
        cb_conv_usv_string,
        cb_conv_boolean,
        cb_conv_unsigned_long,
        cb_conv_double,
        cb_conv_unrestricted_double,
    ]
}

fn opt_prefix(scope: &mut v8::PinScope<'_, '_>, v: Local<v8::Value>) -> Option<String> {
    if v.is_null_or_undefined() {
        None
    } else {
        Some(v.to_rust_string_lossy(scope))
    }
}

unsafe extern "C" fn cb_p_fail(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let msg = args.get(1).to_rust_string_lossy(scope);
    let pre = opt_prefix(scope, args.get(2));
    fail(scope, &msg, pre.as_deref());
}

unsafe extern "C" fn cb_p_args(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let pre = args.get(0).to_rust_string_lossy(scope);
    let got = args.get(1).int32_value(scope).unwrap_or(0);
    let need = args.get(2).int32_value(scope).unwrap_or(0);
    let _ = require_args(scope, got, need, &pre);
}

unsafe extern "C" fn cb_conv_dom_string(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let pre = args.get(1).to_rust_string_lossy(scope);
    if let Some(s) = dom_string(scope, args.get(0), &pre) {
        ReturnValue::from_function_callback_info(info)
            .set(v8::String::new(scope, &s).unwrap().into());
    }
}

unsafe extern "C" fn cb_conv_usv_string(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let pre = args.get(1).to_rust_string_lossy(scope);
    if let Some(s) = usv_string(scope, args.get(0), &pre) {
        ReturnValue::from_function_callback_info(info)
            .set(v8::String::new(scope, &s).unwrap().into());
    }
}

unsafe extern "C" fn cb_conv_boolean(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let b = args.get(0).boolean_value(scope);
    ReturnValue::from_function_callback_info(info).set(v8::Boolean::new(scope, b).into());
}

unsafe extern "C" fn cb_conv_unsigned_long(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let pre = args.get(1).to_rust_string_lossy(scope);
    if let Some(u) = unsigned_long(scope, args.get(0), &pre) {
        ReturnValue::from_function_callback_info(info).set(v8::Number::new(scope, u).into());
    }
}

unsafe extern "C" fn cb_conv_double(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let pre = args.get(1).to_rust_string_lossy(scope);
    if let Some(n) = double(scope, args.get(0), &pre) {
        ReturnValue::from_function_callback_info(info).set(v8::Number::new(scope, n).into());
    }
}

unsafe extern "C" fn cb_conv_unrestricted_double(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let pre = args.get(1).to_rust_string_lossy(scope);
    if let Some(n) = unrestricted_double(scope, args.get(0), &pre) {
        ReturnValue::from_function_callback_info(info).set(v8::Number::new(scope, n).into());
    }
}

fn seq_double<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    raw: Local<v8::Value>,
    tail: &str,
) -> Option<Local<'s, v8::Value>> {
    if raw.is_null_or_undefined() || !raw.is_object() {
        fail(
            scope,
            "The provided value cannot be converted to a sequence.",
            Some(tail),
        );
        return None;
    }
    let obj = Local::<v8::Object>::try_from(raw).ok()?;
    let iter_sym = v8::Symbol::get_iterator(scope);
    let iter_fn = obj
        .get(scope, iter_sym.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok());
    let Some(iter_fn) = iter_fn else {
        fail(
            scope,
            "The provided value cannot be converted to a sequence.",
            Some(tail),
        );
        return None;
    };
    let iter_v = iter_fn.call(scope, obj.into(), &[])?;
    let Ok(iter) = Local::<v8::Object>::try_from(iter_v) else {
        fail(
            scope,
            "Result of the Symbol.iterator method is not an object",
            Some(tail),
        );
        return None;
    };
    let next_k = v8::String::new(scope, "next").unwrap();
    let done_k = v8::String::new(scope, "done").unwrap();
    let val_k = v8::String::new(scope, "value").unwrap();
    let next_v = iter.get(scope, next_k.into())?;
    let Ok(next_fn) = Local::<v8::Function>::try_from(next_v) else {
        fail(
            scope,
            "The iterator's 'next' property is not callable.",
            Some(tail),
        );
        return None;
    };
    let mut vals = Vec::new();
    loop {
        let step_v = next_fn.call(scope, iter.into(), &[])?;
        let Ok(step) = Local::<v8::Object>::try_from(step_v) else {
            fail(scope, "Iterator result is not an object", Some(tail));
            return None;
        };
        if step
            .get(scope, done_k.into())
            .map(|v| v.boolean_value(scope))
            .unwrap_or(true)
        {
            break;
        }
        let item = step.get(scope, val_k.into())?;
        let n = double(scope, item, tail)?;
        vals.push(n);
    }
    let out = v8::Array::new(scope, vals.len() as i32);
    for (i, n) in vals.into_iter().enumerate() {
        let nv: Local<v8::Value> = v8::Number::new(scope, n).into();
        out.set_index(scope, i as u32, nv);
    }
    Some(out.into())
}

unsafe extern "C" fn cb_p_dict(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let prefix = args.get(0).to_rust_string_lossy(scope);
    let raw_v = args.get(1);
    let dict_name = args.get(2).to_rust_string_lossy(scope);
    let Ok(members) = Local::<v8::Array>::try_from(args.get(3)) else {
        return;
    };
    let fn_arg = args.get(4);

    let o = if raw_v.is_null_or_undefined() {
        v8::Object::new(scope)
    } else if let Ok(obj) = Local::<v8::Object>::try_from(raw_v) {
        obj
    } else {
        fail(
            scope,
            &format!("The provided value is not of type '{dict_name}'."),
            Some(&prefix),
        );
        return;
    };

    let req_k = v8::String::new(scope, "req").unwrap();
    let def_k = v8::String::new(scope, "def").unwrap();
    let out = v8::Object::new(scope);
    let global = scope.get_current_context().global(scope);

    for i in 0..members.length() {
        let Some(m) = members
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        else {
            continue;
        };
        let Some(name_v) = m.get_index(scope, 0) else {
            continue;
        };
        let name = name_v.to_rust_string_lossy(scope);
        let Some(kind_v) = m.get_index(scope, 1) else {
            continue;
        };
        let fl = m
            .get_index(scope, 2)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
        let tail = format!("{prefix}: Failed to read the '{name}' property from '{dict_name}'");
        let Some(raw) = o.get(scope, name_v) else {
            return;
        };
        let val: Local<v8::Value> = if raw.is_undefined() {
            let is_req = fl
                .and_then(|f| f.get(scope, req_k.into()))
                .map(|v| v.boolean_value(scope))
                .unwrap_or(false);
            if is_req {
                fail(
                    scope,
                    &format!("Failed to read the '{name}' property from '{dict_name}': Required member is undefined."),
                    Some(&prefix),
                );
                return;
            }
            if let Some(f) = fl {
                if f.has_own_property(scope, def_k.into()) == Some(true) {
                    f.get(scope, def_k.into())
                        .unwrap_or_else(|| v8::null(scope).into())
                } else {
                    v8::null(scope).into()
                }
            } else {
                v8::null(scope).into()
            }
        } else if let Ok(custom_fn) = Local::<v8::Function>::try_from(kind_v) {
            let tv: Local<v8::Value> = v8::String::new(scope, &tail).unwrap().into();
            let Some(v) = custom_fn.call(scope, global.into(), &[raw, tv, fn_arg]) else {
                return;
            };
            v
        } else {
            let ks = kind_v.to_rust_string_lossy(scope);
            match ks.as_str() {
                "double" => {
                    let Some(n) = double(scope, raw, &tail) else {
                        return;
                    };
                    v8::Number::new(scope, n).into()
                }
                "unrestricted double" => {
                    let Some(n) = unrestricted_double(scope, raw, &tail) else {
                        return;
                    };
                    v8::Number::new(scope, n).into()
                }
                "DOMString" => {
                    let Some(s) = dom_string(scope, raw, &tail) else {
                        return;
                    };
                    v8::String::new(scope, &s).unwrap().into()
                }
                "unsigned long" => {
                    let Some(u) = unsigned_long(scope, raw, &tail) else {
                        return;
                    };
                    v8::Number::new(scope, u).into()
                }
                "boolean" => v8::Boolean::new(scope, raw.boolean_value(scope)).into(),
                "seq:double" => {
                    let Some(arr) = seq_double(scope, raw, &tail) else {
                        return;
                    };
                    arr
                }
                other => {
                    fail(scope, &format!("P.dict: unknown kind {other}"), None);
                    return;
                }
            }
        };
        out.set(scope, name_v, val);
    }
    ReturnValue::from_function_callback_info(info).set(out.into());
}

/// Install `globalThis.__ditingTOM` and `globalThis.__diting_P`.
pub fn install_prelude_bridge(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let tom_k = v8::String::new(scope, "__ditingTOM").unwrap();
    let has_tom = global
        .get(scope, tom_k.into())
        .map(|v| !v.is_undefined() && !v.is_null())
        .unwrap_or(false);
    if !has_tom {
        let wmk = v8::String::new(scope, "WeakMap").unwrap();
        if let Some(ctor) = global
            .get(scope, wmk.into())
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            if let Some(wm) = ctor.new_instance(scope, &[]) {
                global.set(scope, tom_k.into(), wm.into());
            }
        }
    }

    let p = v8::Object::new(scope);
    let conv = v8::Object::new(scope);
    for (name, len, cb) in [
        ("DOMString", 3, cb_conv_dom_string as RawCb),
        ("USVString", 3, cb_conv_usv_string as RawCb),
        ("boolean", 1, cb_conv_boolean as RawCb),
        ("unsignedLong", 3, cb_conv_unsigned_long as RawCb),
        ("double", 3, cb_conv_double as RawCb),
        (
            "unrestrictedDouble",
            3,
            cb_conv_unrestricted_double as RawCb,
        ),
    ] {
        if let Some(f) = make_native_fn(scope, cb, name, len, None) {
            let k = v8::String::new(scope, name).unwrap();
            conv.set(scope, k.into(), f.into());
        }
    }
    let ck = v8::String::new(scope, "conv").unwrap();
    p.set(scope, ck.into(), conv.into());
    for (name, len, cb) in [
        ("fail", 3, cb_p_fail as RawCb),
        ("args", 4, cb_p_args as RawCb),
        ("dict", 5, cb_p_dict as RawCb),
    ] {
        if let Some(f) = make_native_fn(scope, cb, name, len, None) {
            let k = v8::String::new(scope, name).unwrap();
            p.set(scope, k.into(), f.into());
        }
    }
    let pk = v8::String::new(scope, "__diting_P").unwrap();
    let _ = global.define_own_property(scope, pk.into(), p.into(), PropertyAttribute::DONT_ENUM);
    push_hide_list(scope, global, "__diting_P");
}
