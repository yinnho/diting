//! Native Rust constructor & method argument-ladder passes (Phase B3b Batch 1),
//! replacing `ctor_ladders.js` and `method_ladders.js` (+ `gen_method_ladders.py`).

use super::convert::throw_type_error;
use super::finalize::{
    get_own_desc, get_proto, is_configurable, obj_helpers, own_prop_names, ObjHelpers,
};
use super::finalize_window::{alloc_patch_slot, make_native_fn, read_patch_slot, RawCb};
use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, ReturnValue};

#[derive(Clone, Copy)]
pub struct MethodLadderSpec {
    pub iface: &'static str,
    pub method: &'static str,
    pub min_args: u8,
    pub is_promise: bool,
}

pub(crate) fn ladder_external_refs() -> [RawCb; 2] {
    [cb_ctor_ladder, cb_method_ladder]
}

/// Replaces `ctor_ladders.js`: wraps constructors with WebIDL argument/Illegal constructor checks.
pub fn apply_ctor_ladders(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    const ARGS: &[(&str, i32)] = &[
        ("AudioBuffer", 1),
        ("BroadcastChannel", 1),
        ("CloseEvent", 1),
        ("ContentVisibilityAutoStateChangeEvent", 1),
        ("ErrorEvent", 1),
        ("EventSource", 1),
        ("ImageData", 2),
        ("MessageEvent", 1),
        ("MutationObserver", 1),
        ("OffscreenCanvas", 2),
        ("PerformanceMark", 1),
        ("ProgressEvent", 1),
        ("RTCError", 1),
        ("ResizeObserver", 1),
        ("SharedWorker", 1),
        ("ToggleEvent", 1),
        ("Touch", 1),
        ("TouchEvent", 1),
        ("Worker", 1),
    ];
    const ILLEGAL0: &[&str] = &[
        "Node",
        "Element",
        "CharacterData",
        "CDATASection",
        "DocumentType",
        "ProcessingInstruction",
        "XMLDocument",
        "BaseAudioContext",
        "DOMTokenList",
        "ElementInternals",
        "GPU",
        "GPUAdapter",
        "MediaQueryList",
        "MessagePort",
        "MimeType",
        "MimeTypeArray",
        "PerformanceEntry",
        "PerformanceObserverEntryList",
        "Plugin",
        "PluginArray",
        "Selection",
        "ServiceWorkerContainer",
        "SourceBuffer",
        "XMLHttpRequestEventTarget",
    ];
    const MINT: &[&str] = &["NodeList", "ImageBitmap"];

    let Some(h) = obj_helpers(scope, global) else {
        return;
    };
    let rk = v8::String::new(scope, "Reflect").unwrap();
    let Some(reflect) = global
        .get(scope, rk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let ok_fn_k = v8::String::new(scope, "ownKeys").unwrap();
    let Some(own_keys_fn) = reflect
        .get(scope, ok_fn_k.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };

    for &(name, min_args) in ARGS {
        wrap_ctor(scope, global, &h, reflect, own_keys_fn, name, 0, min_args);
    }
    for &name in ILLEGAL0 {
        wrap_ctor(scope, global, &h, reflect, own_keys_fn, name, 1, 0);
    }
    for &name in MINT {
        wrap_ctor(scope, global, &h, reflect, own_keys_fn, name, 2, 0);
    }
}

#[allow(clippy::too_many_arguments)]
fn wrap_ctor(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    h: &ObjHelpers<'_>,
    reflect: Local<'_, v8::Object>,
    own_keys_fn: Local<'_, v8::Function>,
    name: &str,
    mode: i32,
    min_args: i32,
) {
    let Some((orig_obj, orig_proto)) = get_proto(scope, global, name) else {
        return;
    };
    let k_len = v8::String::new(scope, "length").unwrap();
    let orig_len = orig_obj
        .get(scope, k_len.into())
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let name_s = v8::String::new(scope, name).unwrap();
    let data = v8::Array::new(scope, 5);
    data.set_index(scope, 0, orig_obj.into());
    data.set_index(scope, 1, v8::Integer::new(scope, mode).into());
    data.set_index(scope, 2, v8::Integer::new(scope, min_args).into());
    data.set_index(scope, 3, name_s.into());

    // Leave prototype writable on the template so we can bind Orig.prototype and seal it non-writable.
    let slot_idx = alloc_patch_slot(scope, global, data.into());
    let tmpl = v8::FunctionTemplate::builder_raw(cb_ctor_ladder)
        .data(slot_idx)
        .length(orig_len)
        .build(scope);
    tmpl.set_class_name(name_s);
    let Some(w_fn) = tmpl.get_function(scope) else {
        return;
    };
    data.set_index(scope, 4, w_fn.into());
    w_fn.set_name(name_s);
    let w_obj: Local<v8::Object> = w_fn.into();

    if let Some(keys_v) = own_keys_fn.call(scope, reflect.into(), &[orig_obj.into()]) {
        if let Ok(keys_arr) = Local::<v8::Array>::try_from(keys_v) {
            for i in 0..keys_arr.length() {
                let Some(kv) = keys_arr.get_index(scope, i) else {
                    continue;
                };
                if let Ok(ks) = Local::<v8::String>::try_from(kv) {
                    let s = ks.to_rust_string_lossy(scope);
                    if matches!(s.as_str(), "length" | "name" | "prototype") {
                        continue;
                    }
                }
                let Ok(kn) = Local::<Name>::try_from(kv) else {
                    continue;
                };
                if let Some(d) = get_own_desc(scope, h, orig_obj, kn) {
                    v8::tc_scope!(let tc, scope);
                    let _ = h
                        .def
                        .call(tc, h.object.into(), &[w_obj.into(), kn.into(), d.into()]);
                }
            }
        }
    }

    let k_val = v8::String::new(scope, "value").unwrap();
    let k_writ = v8::String::new(scope, "writable").unwrap();
    let k_enum = v8::String::new(scope, "enumerable").unwrap();
    let k_conf = v8::String::new(scope, "configurable").unwrap();
    let v_true: Local<v8::Value> = v8::Boolean::new(scope, true).into();
    let v_false: Local<v8::Value> = v8::Boolean::new(scope, false).into();

    let pk = v8::String::new(scope, "prototype").unwrap();
    let pdesc = v8::Object::new(scope);
    pdesc.set(scope, k_val.into(), orig_proto.into());
    pdesc.set(scope, k_writ.into(), v_false);
    pdesc.set(scope, k_enum.into(), v_false);
    pdesc.set(scope, k_conf.into(), v_false);
    {
        v8::tc_scope!(let tc, scope);
        let _ = h.def.call(
            tc,
            h.object.into(),
            &[w_obj.into(), pk.into(), pdesc.into()],
        );
    }

    if let Some(op) = orig_obj.get_prototype(scope) {
        v8::tc_scope!(let tc, scope);
        let _ = w_obj.set_prototype(tc, op);
    }

    let ck = v8::String::new(scope, "constructor").unwrap();
    let cdesc = v8::Object::new(scope);
    cdesc.set(scope, k_val.into(), w_obj.into());
    cdesc.set(scope, k_writ.into(), v_true);
    cdesc.set(scope, k_enum.into(), v_false);
    cdesc.set(scope, k_conf.into(), v_true);
    {
        v8::tc_scope!(let tc, scope);
        let _ = h.def.call(
            tc,
            h.object.into(),
            &[orig_proto.into(), ck.into(), cdesc.into()],
        );
    }

    let gnames = own_prop_names(scope, h, global);
    for gn in gnames {
        if gn == name || gn.starts_with('_') {
            continue;
        }
        let gk: Local<Name> = v8::String::new(scope, &gn).unwrap().into();
        let Some(ad) = get_own_desc(scope, h, global, gk) else {
            continue;
        };
        if !ad.has_own_property(scope, k_val.into()).unwrap_or(false) {
            continue;
        }
        let Some(v) = ad.get(scope, k_val.into()) else {
            continue;
        };
        if gn.starts_with("WebKit") && v.strict_equals(orig_obj.into()) {
            let nd = v8::Object::new(scope);
            nd.set(scope, k_val.into(), w_obj.into());
            let wr = ad
                .get(scope, k_writ.into())
                .map(|x| x.boolean_value(scope))
                .unwrap_or(true);
            let en = ad
                .get(scope, k_enum.into())
                .map(|x| x.boolean_value(scope))
                .unwrap_or(false);
            nd.set(scope, k_writ.into(), if wr { v_true } else { v_false });
            nd.set(scope, k_enum.into(), if en { v_true } else { v_false });
            nd.set(scope, k_conf.into(), v_true);
            v8::tc_scope!(let tc, scope);
            let _ = h
                .def
                .call(tc, h.object.into(), &[global.into(), gk.into(), nd.into()]);
        } else if let Ok(sub_obj) = Local::<v8::Object>::try_from(v) {
            if sub_obj
                .get_prototype(scope)
                .is_some_and(|p| p.strict_equals(orig_obj.into()))
            {
                v8::tc_scope!(let tc, scope);
                let _ = sub_obj.set_prototype(tc, w_obj.into());
            }
        }
    }

    let nk: Local<Name> = name_s.into();
    let old_d = get_own_desc(scope, h, global, nk);
    let wr = old_d
        .and_then(|d| d.get(scope, k_writ.into()))
        .map(|x| x.boolean_value(scope))
        .unwrap_or(true);
    let en = old_d
        .and_then(|d| d.get(scope, k_enum.into()))
        .map(|x| x.boolean_value(scope))
        .unwrap_or(false);
    let gdesc = v8::Object::new(scope);
    gdesc.set(scope, k_val.into(), w_obj.into());
    gdesc.set(scope, k_writ.into(), if wr { v_true } else { v_false });
    gdesc.set(scope, k_enum.into(), if en { v_true } else { v_false });
    gdesc.set(scope, k_conf.into(), v_true);
    v8::tc_scope!(let tc, scope);
    let _ = h.def.call(
        tc,
        h.object.into(),
        &[global.into(), nk.into(), gdesc.into()],
    );
}

unsafe extern "C" fn cb_ctor_ladder(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Some(data) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(orig) = data
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let mode = data
        .get_index(scope, 1)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let min_args = data
        .get_index(scope, 2)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let name = data
        .get_index(scope, 3)
        .and_then(|v| Local::<v8::String>::try_from(v).ok())
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();

    let argc = args.length();
    if !args.is_construct_call() {
        throw_type_error(
            scope,
            &format!(
                "Failed to construct '{name}': Please use the 'new' operator, this DOM object constructor cannot be called as a function."
            ),
        );
        return;
    }

    match mode {
        0 => {
            if argc < min_args {
                let plural = if min_args > 1 { "s" } else { "" };
                throw_type_error(
                    scope,
                    &format!(
                        "Failed to construct '{name}': {min_args} argument{plural} required, but only {argc} present."
                    ),
                );
                return;
            }
        }
        1 => {
            if argc == 0 {
                throw_type_error(
                    scope,
                    &format!("Failed to construct '{name}': Illegal constructor"),
                );
                return;
            }
        }
        2 => {
            let global = scope.get_current_context().global(scope);
            let mk = v8::String::new(scope, "__diting_ctorMint").unwrap();
            let mint = global.get(scope, mk.into());
            let ok = argc > 0 && mint.map(|m| args.get(0).strict_equals(m)).unwrap_or(false);
            if !ok {
                throw_type_error(
                    scope,
                    &format!("Failed to construct '{name}': Illegal constructor"),
                );
                return;
            }
        }
        _ => {}
    }

    // Fast path for direct construction (`new Wrapper(...)`, not subclassed):
    // `w_fn.prototype === orig.prototype` and `orig.prototype.constructor === w_fn`.
    // Calling `orig.new_instance` directly reuses `orig`'s cached initial_map in O(1),
    // avoiding V8's `Reflect.construct(orig, args, FunctionTemplate)` derived-map
    // `WeakFixedArray` growth that degrades repeated constructions (NodeList,
    // MessageEvent, MutationObserver, ResizeObserver, etc.) to O(N^2).
    let nt = args.new_target();
    if data
        .get_index(scope, 4)
        .is_some_and(|w| nt.strict_equals(w))
    {
        let mut argv: Vec<Local<v8::Value>> = Vec::with_capacity(argc as usize);
        for i in 0..argc {
            argv.push(args.get(i));
        }
        if let Some(res) = orig.new_instance(scope, &argv) {
            rv.set(res.into());
        }
        return;
    }

    let global = scope.get_current_context().global(scope);
    let rk = v8::String::new(scope, "Reflect").unwrap();
    let ck = v8::String::new(scope, "construct").unwrap();
    let Some(reflect) = global
        .get(scope, rk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(construct_fn) = reflect
        .get(scope, ck.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let a = v8::Array::new(scope, argc);
    for i in 0..argc {
        a.set_index(scope, i as u32, args.get(i));
    }
    if let Some(res) = construct_fn.call(scope, reflect.into(), &[orig.into(), a.into(), nt]) {
        rv.set(res);
    }
}

/// Replaces `method_ladders.js`: wraps methods with Chrome 157 required-argument ladders.
pub fn apply_method_ladders(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    specs: &[MethodLadderSpec],
) {
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };
    let loc_k = v8::String::new(scope, "location").unwrap();
    let location_obj = global
        .get(scope, loc_k.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());

    let k_val = v8::String::new(scope, "value").unwrap();
    let k_len = v8::String::new(scope, "length").unwrap();
    let k_writ = v8::String::new(scope, "writable").unwrap();
    let k_enum = v8::String::new(scope, "enumerable").unwrap();
    let k_conf = v8::String::new(scope, "configurable").unwrap();
    let v_true: Local<v8::Value> = v8::Boolean::new(scope, true).into();
    let v_false: Local<v8::Value> = v8::Boolean::new(scope, false).into();

    for spec in specs {
        let obj = match spec.iface {
            "Window" => Some(global),
            "Location" => location_obj,
            other => get_proto(scope, global, other).map(|(_, p)| p),
        };
        let Some(obj) = obj else {
            continue;
        };
        let m_str = v8::String::new(scope, spec.method).unwrap();
        let mk: Local<Name> = m_str.into();
        let Some(d) = get_own_desc(scope, &h, obj, mk) else {
            continue;
        };
        if !is_configurable(scope, d) {
            continue;
        }
        let Some(orig_v) = d.get(scope, k_val.into()) else {
            continue;
        };
        let Ok(orig_fn) = Local::<v8::Function>::try_from(orig_v) else {
            continue;
        };
        let orig_len = orig_fn
            .get(scope, k_len.into())
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(0);

        let data = v8::Array::new(scope, 5);
        data.set_index(scope, 0, orig_fn.into());
        data.set_index(
            scope,
            1,
            v8::Integer::new(scope, i32::from(spec.min_args)).into(),
        );
        data.set_index(scope, 2, v8::Boolean::new(scope, spec.is_promise).into());
        data.set_index(scope, 3, v8::String::new(scope, spec.iface).unwrap().into());
        data.set_index(scope, 4, m_str.into());

        let slot_idx = alloc_patch_slot(scope, global, data.into());
        let Some(w) = make_native_fn(
            scope,
            cb_method_ladder,
            spec.method,
            orig_len,
            Some(slot_idx),
        ) else {
            continue;
        };
        let wr = d
            .get(scope, k_writ.into())
            .map(|v| v.boolean_value(scope))
            .unwrap_or(true);
        let en = d
            .get(scope, k_enum.into())
            .map(|v| v.boolean_value(scope))
            .unwrap_or(true);
        let nd = v8::Object::new(scope);
        nd.set(scope, k_val.into(), w.into());
        nd.set(scope, k_writ.into(), if wr { v_true } else { v_false });
        nd.set(scope, k_enum.into(), if en { v_true } else { v_false });
        nd.set(scope, k_conf.into(), v_true);
        v8::tc_scope!(let tc, scope);
        let _ = h
            .def
            .call(tc, h.object.into(), &[obj.into(), mk.into(), nd.into()]);
    }
}

unsafe extern "C" fn cb_method_ladder(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Some(data) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(orig) = data
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let min_args = data
        .get_index(scope, 1)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let is_promise = data
        .get_index(scope, 2)
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false);

    let argc = args.length();
    if argc < min_args {
        let iface = data
            .get_index(scope, 3)
            .and_then(|v| Local::<v8::String>::try_from(v).ok())
            .map(|s| s.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let method = data
            .get_index(scope, 4)
            .and_then(|v| Local::<v8::String>::try_from(v).ok())
            .map(|s| s.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let plural = if min_args > 1 { "s" } else { "" };
        let msg = v8::String::new(
            scope,
            &format!(
                "Failed to execute '{method}' on '{iface}': {min_args} argument{plural} required, but only {argc} present."
            ),
        )
        .unwrap();
        let err = v8::Exception::type_error(scope, msg);
        if is_promise {
            if let Some(resolver) = v8::PromiseResolver::new(scope) {
                let _ = resolver.reject(scope, err);
                rv.set(resolver.get_promise(scope).into());
            }
        } else {
            scope.throw_exception(err);
        }
        return;
    }

    let mut argv: Vec<Local<v8::Value>> = Vec::with_capacity(argc as usize);
    for i in 0..argc {
        argv.push(args.get(i));
    }
    if let Some(res) = orig.call(scope, args.this().into(), &argv) {
        rv.set(res);
    }
}
