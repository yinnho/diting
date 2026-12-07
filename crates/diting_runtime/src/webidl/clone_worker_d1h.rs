//! Phase D1h: structuredClone and SharedWorker.
//!
//! Replaces `structured_clone.js` and `sharedworker.js`.

use v8::{self, FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::convert::throw_dom_exception;
use super::dom_wrap_sel_d1h::{mk_ctor, mk_fn};
use super::finalize_window::RawCb;

pub(crate) fn clone_worker_d1h_external_refs() -> [RawCb; 8] {
    [
        cb_structured_clone,
        cb_sw_ctor,
        cb_sw_then_preload,
        cb_sw_then_return_code,
        cb_sw_then_run,
        cb_sw_scope_add,
        cb_sw_scope_remove,
        cb_sw_scope_close,
    ]
}

// ============================================================================
// 1. structured_clone.js
// ============================================================================

fn clone_array_buffer<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    buf: Local<'s, v8::ArrayBuffer>,
    seen: Local<'_, v8::Map>,
) -> Option<Local<'s, v8::Value>> {
    let bv: Local<v8::Value> = buf.into();
    if seen.has(scope, bv).unwrap_or(false) {
        return seen.get(scope, bv);
    }
    if buf.was_detached() {
        throw_dom_exception(
            scope,
            "Failed to execute 'structuredClone': An ArrayBuffer is detached and could not be cloned.",
            "DataCloneError",
        );
        return None;
    }
    let zero = v8::Integer::new(scope, 0);
    let copy = call_method(scope, buf.into(), "slice", &[zero.into()])?;
    let _ = seen.set(scope, bv, copy);
    Some(copy)
}

pub(crate) fn structured_clone_value<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    value: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    structured_clone_with_transfer(scope, global, value, None, false)
}

#[derive(Default)]
struct TransferSet<'s> {
    abs: Vec<Local<'s, v8::ArrayBuffer>>,
    ports: Vec<Local<'s, v8::Object>>,
}

fn collect_transfer_list<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    raw_opt: Option<Local<'s, v8::Value>>,
    allow_seq: bool,
) -> Option<TransferSet<'s>> {
    let Some(raw) = raw_opt.filter(|v| !v.is_undefined()) else {
        return Some(TransferSet::default());
    };
    if raw.is_null() && !allow_seq {
        return Some(TransferSet::default());
    }
    let Ok(obj) = Local::<v8::Object>::try_from(raw) else {
        super::convert::throw_type_error(
            scope,
            "Failed to execute 'structuredClone': Second argument is not an object.",
        );
        return None;
    };
    let iter_sym = v8::Symbol::get_iterator(scope);
    let seq_val: Local<v8::Value> = if allow_seq
        && obj
            .get(scope, iter_sym.into())
            .is_some_and(|m| m.is_function())
    {
        obj.into()
    } else {
        let tk = v8_str(scope, "transfer");
        let tv = obj.get(scope, tk.into())?;
        if tv.is_undefined() {
            return Some(TransferSet::default());
        }
        tv
    };
    let Ok(seq_obj) = Local::<v8::Object>::try_from(seq_val) else {
        super::convert::throw_type_error(
            scope,
            "Failed to execute 'structuredClone': transfer list is not iterable.",
        );
        return None;
    };
    let Some(iter_fn) = seq_obj
        .get(scope, iter_sym.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        super::convert::throw_type_error(
            scope,
            "Failed to execute 'structuredClone': transfer list is not iterable.",
        );
        return None;
    };
    let iter_obj = iter_fn
        .call(scope, seq_obj.into(), &[])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let mp_ctor = get_prop(scope, global, "MessagePort")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok());
    let seen_tx = v8::Set::new(scope);
    let mut abs = Vec::new();
    let mut ports = Vec::new();
    loop {
        let step = call_method(scope, iter_obj, "next", &[])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
        if get_prop(scope, step, "done").is_some_and(|v| v.boolean_value(scope)) {
            break;
        }
        let item = get_prop(scope, step, "value")?;
        if seen_tx.has(scope, item).unwrap_or(false) {
            throw_dom_exception(
                scope,
                "Failed to execute 'structuredClone': Transfer list contains duplicate transferable.",
                "DataCloneError",
            );
            return None;
        }
        let _ = seen_tx.add(scope, item);
        if !item.is_shared_array_buffer() {
            if let Ok(ab) = Local::<v8::ArrayBuffer>::try_from(item) {
                if ab.was_detached() {
                    throw_dom_exception(
                        scope,
                        "Failed to execute 'structuredClone': ArrayBuffer in transfer list is already detached.",
                        "DataCloneError",
                    );
                    return None;
                }
                abs.push(ab);
                continue;
            }
        }
        if let Some(mpc) = mp_ctor {
            if item.instance_of(scope, mpc.into()).unwrap_or(false) {
                if let Ok(po) = Local::<v8::Object>::try_from(item) {
                    ports.push(po);
                    continue;
                }
            }
        }
        throw_dom_exception(
            scope,
            "Failed to execute 'structuredClone': Value in transfer list is not transferable.",
            "DataCloneError",
        );
        return None;
    }
    Some(TransferSet { abs, ports })
}

pub(crate) fn structured_clone_with_transfer<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    value: Local<'s, v8::Value>,
    transfer_or_opts: Option<Local<'s, v8::Value>>,
    allow_seq: bool,
) -> Option<Local<'s, v8::Value>> {
    let tx = collect_transfer_list(scope, global, transfer_or_opts, allow_seq)?;
    let seen = v8::Map::new(scope);
    for port in &tx.ports {
        let pv: Local<v8::Value> = (*port).into();
        let _ = seen.set(scope, pv, pv);
    }
    let cloned = structured_clone_rec(scope, global, value, seen)?;
    for ab in tx.abs {
        let _ = ab.detach(None);
    }
    Some(cloned)
}

fn structured_clone_rec<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    value: Local<'s, v8::Value>,
    seen: Local<'_, v8::Map>,
) -> Option<Local<'s, v8::Value>> {
    if value.is_function()
        || value.is_symbol()
        || value.is_proxy()
        || value.is_promise()
        || value.is_weak_map()
        || value.is_weak_set()
    {
        throw_dom_exception(
            scope,
            "Failed to execute 'structuredClone': value could not be cloned.",
            "DataCloneError",
        );
        return None;
    }
    if value.is_null() || !value.is_object() {
        return Some(value);
    }
    if seen.has(scope, value).unwrap_or(false) {
        return seen.get(scope, value);
    }
    let obj = Local::<v8::Object>::try_from(value).ok()?;

    // ArrayBufferView (DataView / TypedArray)
    if let Ok(view) = Local::<v8::ArrayBufferView>::try_from(value) {
        let off = view.byte_offset();
        let blen = view.byte_length();
        let cloned_buf: Local<v8::Value> = if let Some(ab) = view.buffer(scope) {
            clone_array_buffer(scope, ab, seen)?
        } else {
            get_prop(scope, obj, "buffer").filter(|v| v.is_shared_array_buffer())?
        };
        let off_v = v8::Number::new(scope, off as f64);
        if value.is_data_view() {
            let len_v = v8::Number::new(scope, blen as f64);
            let dv_ctor = get_prop(scope, global, "DataView")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
            let copy = dv_ctor.new_instance(scope, &[cloned_buf, off_v.into(), len_v.into()])?;
            let _ = seen.set(scope, value, copy.into());
            return Some(copy.into());
        }
        let ctor = get_prop(scope, obj, "constructor")
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
        let bpe = get_prop(scope, ctor.into(), "BYTES_PER_ELEMENT")
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(1)
            .max(1) as usize;
        let elem_len = v8::Number::new(scope, (blen / bpe) as f64);
        let copy = ctor.new_instance(scope, &[cloned_buf, off_v.into(), elem_len.into()])?;
        let _ = seen.set(scope, value, copy.into());
        return Some(copy.into());
    }

    // ArrayBuffer
    if let Ok(ab) = Local::<v8::ArrayBuffer>::try_from(value) {
        return clone_array_buffer(scope, ab, seen);
    }

    // File
    if let Some(file_ctor) =
        get_prop(scope, global, "File").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        if value.instance_of(scope, file_ctor.into()).unwrap_or(false) {
            let bytes = get_prop(scope, obj, "_bytes")
                .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
                .unwrap_or_else(|| {
                    let ab = v8::ArrayBuffer::new(scope, 0);
                    v8::Uint8Array::new(scope, ab, 0, 0).unwrap().into()
                });
            let parts = v8::Array::new(scope, 1);
            parts.set_index(scope, 0, bytes);
            let nm = get_prop(scope, obj, "name")
                .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
                .unwrap_or_else(|| v8_str(scope, "").into());
            let opts = v8::Object::new(scope);
            let tp = get_prop(scope, obj, "type")
                .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
                .unwrap_or_else(|| v8_str(scope, "").into());
            set_prop(scope, opts, "type", tp);
            if let Some(lm) = get_prop(scope, obj, "lastModified") {
                set_prop(scope, opts, "lastModified", lm);
            }
            let copy = file_ctor.new_instance(scope, &[parts.into(), nm, opts.into()])?;
            let _ = seen.set(scope, value, copy.into());
            return Some(copy.into());
        }
    }

    // Blob
    if let Some(blob_ctor) =
        get_prop(scope, global, "Blob").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        if value.instance_of(scope, blob_ctor.into()).unwrap_or(false) {
            let bytes = get_prop(scope, obj, "_bytes")
                .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
                .unwrap_or_else(|| {
                    let ab = v8::ArrayBuffer::new(scope, 0);
                    v8::Uint8Array::new(scope, ab, 0, 0).unwrap().into()
                });
            let parts = v8::Array::new(scope, 1);
            parts.set_index(scope, 0, bytes);
            let opts = v8::Object::new(scope);
            let tp = get_prop(scope, obj, "type")
                .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
                .unwrap_or_else(|| v8_str(scope, "").into());
            set_prop(scope, opts, "type", tp);
            let copy = blob_ctor.new_instance(scope, &[parts.into(), opts.into()])?;
            let _ = seen.set(scope, value, copy.into());
            return Some(copy.into());
        }
    }

    // SharedArrayBuffer
    if value.is_shared_array_buffer() {
        return Some(value);
    }

    // Date
    if let Ok(dt) = Local::<v8::Date>::try_from(value) {
        let ms = dt.value_of();
        let copy = v8::Date::new(scope, ms)?;
        let _ = seen.set(scope, value, copy.into());
        return Some(copy.into());
    }

    // RegExp
    if value.is_reg_exp() {
        let re_ctor = get_prop(scope, global, "RegExp")
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
        let src = get_prop(scope, obj, "source").unwrap_or_else(|| v8_str(scope, "").into());
        let fl = get_prop(scope, obj, "flags").unwrap_or_else(|| v8_str(scope, "").into());
        let copy = re_ctor.new_instance(scope, &[src, fl])?;
        let _ = seen.set(scope, value, copy.into());
        return Some(copy.into());
    }

    // Reject DOM Nodes, Window objects, and un-transferred MessagePorts per HTML StructuredSerialize
    if obj.strict_equals(global.into())
        || get_prop(scope, obj, "_isIframeWin").is_some_and(|v| v.boolean_value(scope))
        || get_prop(scope, global, "Node")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .is_some_and(|nc| value.instance_of(scope, nc).unwrap_or(false))
        || get_prop(scope, global, "MessagePort")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .is_some_and(|mc| value.instance_of(scope, mc).unwrap_or(false))
    {
        throw_dom_exception(
            scope,
            "Failed to execute 'structuredClone': object could not be cloned.",
            "DataCloneError",
        );
        return None;
    }

    // Map
    if let Ok(src_map) = Local::<v8::Map>::try_from(value) {
        let m = v8::Map::new(scope);
        let _ = seen.set(scope, value, m.into());
        let pairs = src_map.as_array(scope);
        let len = pairs.length();
        let mut i = 0;
        while i + 1 < len {
            let k = pairs.get_index(scope, i)?;
            let v = pairs.get_index(scope, i + 1)?;
            let ck = structured_clone_rec(scope, global, k, seen)?;
            let cv = structured_clone_rec(scope, global, v, seen)?;
            let _ = m.set(scope, ck, cv);
            i += 2;
        }
        return Some(m.into());
    }

    // Set
    if let Ok(src_set) = Local::<v8::Set>::try_from(value) {
        let s = v8::Set::new(scope);
        let _ = seen.set(scope, value, s.into());
        let items = src_set.as_array(scope);
        for i in 0..items.length() {
            let v = items.get_index(scope, i)?;
            let cv = structured_clone_rec(scope, global, v, seen)?;
            let _ = s.add(scope, cv);
        }
        return Some(s.into());
    }

    // Platform clone hooks (before Error so native DOMException hits its hook!)
    let sym_tag = v8::Symbol::get_to_string_tag(scope);
    if let Some(tag_v) = obj.get(scope, sym_tag.into()) {
        if tag_v.is_string() {
            if let Some(hooks) = get_prop(scope, global, "__diting_clone_hooks")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if let Some(hook) = hooks
                    .get(scope, tag_v)
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                {
                    return hook.call(scope, hooks.into(), &[value, seen.into()]);
                }
            }
        }
    }

    // Error
    if let Some(err_ctor_g) =
        get_prop(scope, global, "Error").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        if value.instance_of(scope, err_ctor_g.into()).unwrap_or(false) {
            let ctor = get_prop(scope, obj, "constructor")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                .unwrap_or(err_ctor_g);
            let msg =
                get_prop(scope, obj, "message").unwrap_or_else(|| v8::undefined(scope).into());
            let e = ctor.new_instance(scope, &[msg])?;
            let _ = seen.set(scope, value, e.into());
            if let Some(nm) = get_prop(scope, obj, "name") {
                if nm.boolean_value(scope) {
                    set_prop(scope, e, "name", nm);
                }
            }
            if let Some(st) = get_prop(scope, obj, "stack") {
                if st.boolean_value(scope) {
                    set_prop(scope, e, "stack", st);
                }
            }
            if let Some(cause) = get_prop(scope, obj, "cause") {
                if !cause.is_undefined() {
                    let cc = structured_clone_rec(scope, global, cause, seen)?;
                    set_prop(scope, e, "cause", cc);
                }
            }
            return Some(e.into());
        }
    }

    // Plain object or Array
    let out: Local<v8::Object> = if value.is_array() {
        v8::Array::new(scope, 0).into()
    } else {
        v8::Object::new(scope)
    };
    let _ = seen.set(scope, value, out.into());

    let args = v8::GetPropertyNamesArgsBuilder::new()
        .mode(v8::KeyCollectionMode::OwnOnly)
        .property_filter(v8::PropertyFilter::ONLY_ENUMERABLE)
        .build();
    if let Some(keys) = obj.get_own_property_names(scope, args) {
        for i in 0..keys.length() {
            let Some(kv) = keys.get_index(scope, i) else {
                continue;
            };
            if kv.is_symbol() {
                continue;
            }
            let val = obj.get(scope, kv)?;
            let cloned = structured_clone_rec(scope, global, val, seen)?;
            let ks = kv.to_rust_string_lossy(scope);
            if ks == "__proto__" {
                let k_name = v8_str(scope, "__proto__");
                let mut d = v8::PropertyDescriptor::new_from_value_writable(cloned, true);
                d.set_enumerable(true);
                d.set_configurable(true);
                let _ = out.define_property(scope, k_name.into(), &d);
            } else {
                let _ = out.set(scope, kv, cloned);
            }
        }
    }

    Some(out.into())
}

unsafe extern "C" fn cb_structured_clone(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if args.length() < 1 {
        super::convert::throw_type_error(
            scope,
            "Failed to execute 'structuredClone': 1 argument required, but only 0 present.",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let opts = (args.length() >= 2).then(|| args.get(1));
    if let Some(res) = structured_clone_with_transfer(scope, global, args.get(0), opts, false) {
        ReturnValue::from_function_callback_info(info).set(res);
    }
}

pub fn install_structured_clone(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    if let Some(existing) = get_prop(scope, global, "structuredClone") {
        if existing.boolean_value(scope) {
            return;
        }
    }
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    let f = mk_fn(scope, cb_structured_clone, "structuredClone", 1, undef);
    set_prop(scope, global, "structuredClone", f.into());
}

// ============================================================================
// 2. sharedworker.js
// ============================================================================

fn sw_key(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    url_val: Local<'_, v8::Value>,
    name_val: Local<'_, v8::Value>,
) -> String {
    let raw = if url_val.is_null_or_undefined() {
        String::new()
    } else {
        url_val.to_rust_string_lossy(scope)
    };
    let abs = {
        v8::tc_scope!(let tc, scope);
        let base = get_prop(tc, global, "location")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|l| get_prop(tc, l, "href"))
            .filter(|v| !v.is_null_or_undefined() && v.boolean_value(tc))
            .unwrap_or_else(|| v8_str(tc, "https://example.com/").into());
        let raw_v = v8_str(tc, &raw);
        let res = get_prop(tc, global, "URL")
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            .and_then(|c| c.new_instance(tc, &[raw_v.into(), base]))
            .and_then(|u| get_prop(tc, u, "href"))
            .map(|v| v.to_rust_string_lossy(tc));
        if tc.has_caught() {
            tc.reset();
            raw
        } else {
            res.unwrap_or(raw)
        }
    };
    let nm = if name_val.is_null_or_undefined() {
        String::new()
    } else {
        name_val.to_rust_string_lossy(scope)
    };
    format!("{abs}\0{nm}")
}

unsafe extern "C" fn cb_sw_scope_add(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if let Ok(wscope) = Local::<v8::Object>::try_from(args.data()) {
        let ty = args.get(0).to_rust_string_lossy(scope);
        set_prop(scope, wscope, &format!("on{ty}"), args.get(1));
    }
}

unsafe extern "C" fn cb_sw_scope_remove(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if let Ok(wscope) = Local::<v8::Object>::try_from(args.data()) {
        let key = format!("on{}", args.get(0).to_rust_string_lossy(scope));
        if let Some(cur) = get_prop(scope, wscope, &key) {
            if cur.strict_equals(args.get(1)) {
                let null_v = v8::null(scope);
                set_prop(scope, wscope, &key, null_v.into());
            }
        }
    }
}

unsafe extern "C" fn cb_sw_scope_close(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if let Ok(shim) = Local::<v8::Object>::try_from(args.data()) {
        let tr = v8::Boolean::new(scope, true);
        set_prop(scope, shim, "_closed", tr.into());
    }
}

fn sw_make_scope<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    shim: Local<'s, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let imp = call_global(scope, global, "_workerImportScripts", &[shim.into()])?;
    let wscope = call_global(scope, global, "_workerSurfaceCommon", &[imp])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let null_v = v8::null(scope);
    set_prop(scope, wscope, "onconnect", null_v.into());
    set_prop(scope, wscope, "onmessage", null_v.into());
    let f_add = mk_fn(scope, cb_sw_scope_add, "addEventListener", 2, wscope.into());
    let f_rem = mk_fn(
        scope,
        cb_sw_scope_remove,
        "removeEventListener",
        2,
        wscope.into(),
    );
    let f_close = mk_fn(scope, cb_sw_scope_close, "close", 0, shim.into());
    set_prop(scope, wscope, "addEventListener", f_add.into());
    set_prop(scope, wscope, "removeEventListener", f_rem.into());
    set_prop(scope, wscope, "close", f_close.into());
    set_prop(scope, wscope, "self", wscope.into());
    Some(wscope)
}

fn sw_log_error(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    err: Local<'_, v8::Value>,
) {
    let Some(cons) =
        get_prop(scope, global, "console").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let pfx = v8_str(scope, "SharedWorker error:");
    let err_obj = Local::<v8::Object>::try_from(err).ok();
    let msg = err_obj
        .and_then(|o| get_prop(scope, o, "message"))
        .unwrap_or_else(|| v8::undefined(scope).into());
    let stk = err_obj
        .and_then(|o| get_prop(scope, o, "stack"))
        .unwrap_or_else(|| v8::undefined(scope).into());
    let _ = call_method(scope, cons, "error", &[pfx.into(), msg, stk]);
}

fn sw_connect_port(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    inst: Local<'_, v8::Object>,
    worker_end: Local<'_, v8::Value>,
) {
    let Some(wscope) =
        get_prop(scope, inst, "scope").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let evt = v8::Object::new(scope);
    let ty = v8_str(scope, "connect");
    let ports = v8::Array::new(scope, 1);
    ports.set_index(scope, 0, worker_end);
    set_prop(scope, evt, "type", ty.into());
    set_prop(scope, evt, "ports", ports.into());
    set_prop(scope, evt, "target", wscope.into());
    set_prop(scope, evt, "currentTarget", wscope.into());

    let restore = call_global(scope, global, "_maskMainThreadGlobals", &[])
        .and_then(|v| Local::<v8::Function>::try_from(v).ok());
    let caught: Option<Local<v8::Value>> = {
        v8::tc_scope!(let tc, scope);
        let handler = get_prop(tc, wscope, "onconnect")
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            .or_else(|| {
                get_prop(tc, wscope, "onmessage")
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            });
        if let Some(h) = handler {
            let _ = h.call(tc, wscope.into(), &[evt.into()]);
        }
        if tc.has_caught() {
            let ex = tc.exception();
            tc.reset();
            ex
        } else {
            None
        }
    };
    if let Some(ex) = caught {
        sw_log_error(scope, global, ex);
        if let Some(onerr) =
            get_prop(scope, inst, "onerror").and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            v8::tc_scope!(let tc, scope);
            let eobj = v8::Object::new(tc);
            let emsg = Local::<v8::Object>::try_from(ex)
                .ok()
                .and_then(|o| get_prop(tc, o, "message"))
                .filter(|v| !v.is_null_or_undefined() && v.boolean_value(tc))
                .unwrap_or(ex);
            let ms_str = emsg.to_rust_string_lossy(tc);
            let ms = v8_str(tc, &ms_str);
            set_prop(tc, eobj, "message", ms.into());
            set_prop(tc, eobj, "error", ex);
            let _ = onerr.call(tc, inst.into(), &[eobj.into()]);
            if tc.has_caught() {
                tc.reset();
            }
        }
    }
    if let Some(r) = restore {
        let _ = r.call(scope, global.into(), &[]);
    }
}

unsafe extern "C" fn cb_sw_then_return_code(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    ReturnValue::from_function_callback_info(info).set(args.data());
}

unsafe extern "C" fn cb_sw_then_preload(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Ok(inst) = Local::<v8::Object>::try_from(args.data()) else {
        return;
    };
    let Ok(res) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let Some(shim) =
        get_prop(scope, inst, "shim").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    if let Some(fu) = get_prop(scope, res, "fetchUrl") {
        set_prop(scope, shim, "_url", fu);
    }
    let code = get_prop(scope, res, "code").unwrap_or_else(|| v8::undefined(scope).into());
    if let Some(p) = call_global(scope, global, "_preloadWorkerImports", &[shim.into(), code])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let cb = mk_fn(scope, cb_sw_then_return_code, "", 0, code);
        if let Some(chained) = call_method(scope, p, "then", &[cb.into()]) {
            ReturnValue::from_function_callback_info(info).set(chained);
        }
    }
}

unsafe extern "C" fn cb_sw_then_run(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Ok(inst) = Local::<v8::Object>::try_from(args.data()) else {
        return;
    };
    let code = args.get(0);
    set_prop(scope, inst, "code", code);
    if code.is_string() {
        let code_str = code.to_rust_string_lossy(scope);
        let caught: Option<Local<v8::Value>> = {
            v8::tc_scope!(let tc, scope);
            if let Some(shim) =
                get_prop(tc, inst, "shim").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if let Some(wscope) = sw_make_scope(tc, global, shim) {
                    set_prop(tc, inst, "scope", wscope.into());
                    if let Some(fn_ctor) = get_prop(tc, global, "Function")
                        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                    {
                        let body = format!("with (self) {{\n{code_str}\n}}");
                        let f_args: [Local<v8::Value>; 7] = [
                            v8_str(tc, "self").into(),
                            v8_str(tc, "window").into(),
                            v8_str(tc, "document").into(),
                            v8_str(tc, "navigator").into(),
                            v8_str(tc, "location").into(),
                            v8_str(tc, "importScripts").into(),
                            v8_str(tc, &body).into(),
                        ];
                        if let Some(fn_obj) = fn_ctor.new_instance(tc, &f_args).and_then(|v| {
                            Local::<v8::Function>::try_from(Local::<v8::Value>::from(v)).ok()
                        }) {
                            let restore = call_global(tc, global, "_maskMainThreadGlobals", &[])
                                .and_then(|v| Local::<v8::Function>::try_from(v).ok());
                            let chain =
                                call_global(tc, global, "_workerScopeChain", &[wscope.into()])
                                    .unwrap_or(wscope.into());
                            let undef = v8::undefined(tc);
                            let nav =
                                get_prop(tc, wscope, "navigator").unwrap_or_else(|| undef.into());
                            let loc =
                                get_prop(tc, wscope, "location").unwrap_or_else(|| undef.into());
                            let imp = get_prop(tc, wscope, "importScripts")
                                .unwrap_or_else(|| undef.into());
                            let _ = fn_obj.call(
                                tc,
                                global.into(),
                                &[chain, undef.into(), undef.into(), nav, loc, imp],
                            );
                            if let Some(r) = restore {
                                let _ = r.call(tc, global.into(), &[]);
                            }
                        }
                    }
                }
            }
            if tc.has_caught() {
                let ex = tc.exception();
                tc.reset();
                ex
            } else {
                None
            }
        };
        if let Some(ex) = caught {
            sw_log_error(scope, global, ex);
            set_prop(scope, inst, "error", ex);
        }
    }
    let tr = v8::Boolean::new(scope, true);
    set_prop(scope, inst, "ready", tr.into());
    let pending =
        get_prop(scope, inst, "pendingPorts").and_then(|v| Local::<v8::Array>::try_from(v).ok());
    let empty_arr = v8::Array::new(scope, 0);
    set_prop(scope, inst, "pendingPorts", empty_arr.into());
    if let Some(ports) = pending {
        for i in 0..ports.length() {
            if let Some(p) = ports.get_index(scope, i) {
                sw_connect_port(scope, global, inst, p);
            }
        }
    }
}

unsafe extern "C" fn cb_sw_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let null_v = v8::null(scope);
    set_prop(scope, this, "onerror", null_v.into());
    let _ = call_global(scope, global, "__hideOwn", &[this.into()]);

    let url = args.get(0);
    let name = args.get(1);
    let key = sw_key(scope, global, url, name);
    let key_v = v8_str(scope, &key);

    let Some(map) = get_prop(scope, global, "__sharedWorkerInstances")
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
    else {
        return;
    };
    let inst = if let Some(existing) = map
        .get(scope, key_v.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        existing
    } else {
        let inst = v8::Object::new(scope);
        let fl = v8::Boolean::new(scope, false);
        let shim = v8::Object::new(scope);
        let imported = v8::Object::new(scope);
        set_prop(scope, shim, "_url", null_v.into());
        set_prop(scope, shim, "_imported", imported.into());
        let pending = v8::Array::new(scope, 0);
        set_prop(scope, inst, "code", null_v.into());
        set_prop(scope, inst, "scope", null_v.into());
        set_prop(scope, inst, "ready", fl.into());
        set_prop(scope, inst, "onerror", null_v.into());
        set_prop(scope, inst, "shim", shim.into());
        set_prop(scope, inst, "pendingPorts", pending.into());
        let _ = map.set(scope, key_v.into(), inst.into());

        if let Some(p1) = call_global(scope, global, "_workerSourceFor", &[url])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let f1 = mk_fn(scope, cb_sw_then_preload, "", 1, inst.into());
            if let Some(p2) = call_method(scope, p1, "then", &[f1.into()])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let f2 = mk_fn(scope, cb_sw_then_run, "", 1, inst.into());
                let _ = call_method(scope, p2, "then", &[f2.into()]);
            }
        }
        inst
    };

    if let Some(pair) = call_global(scope, global, "_newPortPair", &[])
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        let page_end = pair
            .get_index(scope, 0)
            .unwrap_or_else(|| v8::undefined(scope).into());
        let worker_end = pair
            .get_index(scope, 1)
            .unwrap_or_else(|| v8::undefined(scope).into());
        let ready = get_prop(scope, inst, "ready")
            .map(|v| v.boolean_value(scope))
            .unwrap_or(false);
        let has_scope = get_prop(scope, inst, "scope")
            .map(|v| v.boolean_value(scope))
            .unwrap_or(false);
        if ready && has_scope {
            sw_connect_port(scope, global, inst, worker_end);
        } else if let Some(pending) =
            get_prop(scope, inst, "pendingPorts").and_then(|v| Local::<v8::Array>::try_from(v).ok())
        {
            let idx = pending.length();
            pending.set_index(scope, idx, worker_end);
        }
        if let Some(slot) = call_global(scope, global, "__diting_liftSlot", &[this.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            set_prop(scope, slot, "port", page_end);
        }
    }
}

pub fn install_sharedworker(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    if let Some(existing) = get_prop(scope, global, "SharedWorker") {
        if !existing.is_undefined() {
            return;
        }
    }
    let has_map = get_prop(scope, global, "__sharedWorkerInstances")
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false);
    if !has_map {
        let m = v8::Map::new(scope);
        set_prop(scope, global, "__sharedWorkerInstances", m.into());
    }
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    let ctor = mk_ctor(scope, cb_sw_ctor, "SharedWorker", 2, undef);
    set_prop(scope, global, "SharedWorker", ctor.into());
    let _ = call_global(scope, global, "__diting_markNative", &[ctor.into()]);
}
