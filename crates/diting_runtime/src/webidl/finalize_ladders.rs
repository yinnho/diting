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

const SELF_ARITY_MAP_KEY: &str = "diting:selfArityMap";

fn self_arity_map_key<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k = v8::String::new_from_one_byte(
        scope,
        SELF_ARITY_MAP_KEY.as_bytes(),
        v8::NewStringType::Internalized,
    )
    .unwrap();
    v8::Private::for_api(scope, Some(k))
}

fn self_arity_tag(iface: &str, method: &str, min_args: u8, is_promise: bool) -> String {
    format!("{iface}:{method}:{min_args}:{}", u8::from(is_promise))
}

/// Fast inline WebIDL required-argument check matching Chrome 157's
/// `cb_method_ladder` error wording. Zero heap or V8 handle allocations on the
/// happy path (`argc >= min_args`). Returns `true` when enough arguments were
/// supplied; otherwise throws a `TypeError` on `scope` and returns `false`.
#[inline(always)]
pub(crate) fn check_min_args(
    scope: &mut v8::PinScope<'_, '_>,
    argc: i32,
    min_args: i32,
    iface: &str,
    method: &str,
) -> bool {
    if argc >= min_args {
        return true;
    }
    throw_min_args_error(scope, argc, min_args, iface, method);
    false
}

#[cold]
#[inline(never)]
fn throw_min_args_error(
    scope: &mut v8::PinScope<'_, '_>,
    argc: i32,
    min_args: i32,
    iface: &str,
    method: &str,
) {
    let plural = if min_args > 1 { "s" } else { "" };
    throw_type_error(
        scope,
        &format!(
            "Failed to execute '{method}' on '{iface}': {min_args} argument{plural} required, but only {argc} present."
        ),
    );
}

/// Promise-returning variant of [`check_min_args`]: rejects with a Chrome 157
/// `TypeError` promise in `rv` and returns `false` when `argc < min_args`.
#[inline(always)]
pub(crate) fn check_min_args_promise(
    scope: &mut v8::PinScope<'_, '_>,
    rv: &mut ReturnValue<'_>,
    argc: i32,
    min_args: i32,
    iface: &str,
    method: &str,
) -> bool {
    if argc >= min_args {
        return true;
    }
    reject_min_args_error(scope, rv, argc, min_args, iface, method);
    false
}

#[cold]
#[inline(never)]
fn reject_min_args_error(
    scope: &mut v8::PinScope<'_, '_>,
    rv: &mut ReturnValue<'_>,
    argc: i32,
    min_args: i32,
    iface: &str,
    method: &str,
) {
    let plural = if min_args > 1 { "s" } else { "" };
    let msg = v8::String::new(
        scope,
        &format!(
            "Failed to execute '{method}' on '{iface}': {min_args} argument{plural} required, but only {argc} present."
        ),
    )
    .unwrap();
    let err = v8::Exception::type_error(scope, msg);
    if let Some(resolver) = v8::PromiseResolver::new(scope) {
        let _ = resolver.reject(scope, err);
        rv.set(resolver.get_promise(scope).into());
    }
}

/// Mark a native function as enforcing its own Chrome 157 required-argument
/// check for `(iface, method, min_args, is_promise)` so `apply_method_ladders`
/// skips installing a `cb_method_ladder` double-trampoline around it.
///
/// The marker map lives in a bake-only `v8::Private` on `global` and is deleted
/// at the end of `apply_method_ladders`. If a later pass replaces the property
/// with a different `v8::Function`, the map lookup misses and
/// `apply_method_ladders` safely wraps the replacement.
pub(crate) fn mark_self_arity(
    scope: &mut v8::PinScope<'_, '_>,
    func: Local<'_, v8::Function>,
    iface: &str,
    method: &str,
    min_args: u8,
    is_promise: bool,
) {
    let global = scope.get_current_context().global(scope);
    let pk = self_arity_map_key(scope);
    let map = match global
        .get_private(scope, pk)
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
    {
        Some(m) => m,
        None => {
            let m = v8::Map::new(scope);
            let _ = global.set_private(scope, pk, m.into());
            m
        }
    };
    let tag = self_arity_tag(iface, method, min_args, is_promise);
    if let Some(existing) = map.get(scope, func.into()) {
        if !existing.is_undefined() {
            let matches_existing = Local::<v8::String>::try_from(existing)
                .ok()
                .is_some_and(|s| s.to_rust_string_lossy(scope) == tag);
            if !matches_existing {
                // Conflicting tags on a shared function object: poison entry so
                // apply_method_ladders safely wraps both sites.
                let _ = map.set(scope, func.into(), v8::null(scope).into());
            }
            return;
        }
    }
    let tag_v = v8::String::new(scope, &tag).unwrap();
    let _ = map.set(scope, func.into(), tag_v.into());
}

/// Mark an own method property on `obj` as enforcing its own Chrome 157 arity check.
pub(crate) fn mark_proto_self_arity(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    iface: &str,
    method: &str,
    min_args: u8,
    is_promise: bool,
) {
    let k = v8::String::new(scope, method).unwrap();
    if !obj.has_own_property(scope, k.into()).unwrap_or(false) {
        return;
    }
    if let Some(func) = obj
        .get(scope, k.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        mark_self_arity(scope, func, iface, method, min_args, is_promise);
    }
}

/// Batch helper for [`mark_proto_self_arity`] over `(method, min_args, is_promise)` entries.
pub(crate) fn mark_proto_self_arity_batch(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    iface: &str,
    methods: &[(&str, u8, bool)],
) {
    for &(method, min_args, is_promise) in methods {
        mark_proto_self_arity(scope, obj, iface, method, min_args, is_promise);
    }
}

fn read_slot_string(
    scope: &mut v8::PinScope<'_, '_>,
    data: Local<'_, v8::Array>,
    idx: u32,
) -> String {
    data.get_index(scope, idx)
        .and_then(|v| Local::<v8::String>::try_from(v).ok())
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default()
}

pub(crate) fn call_forwarded<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    func: Local<'_, v8::Function>,
    recv: Local<'_, v8::Value>,
    args: &FunctionCallbackArguments<'s>,
) -> Option<Local<'s, v8::Value>> {
    let argc = args.length().max(0) as usize;
    if argc == 0 {
        return func.call(scope, recv, &[]);
    }
    if argc <= 8 {
        let undef: Local<v8::Value> = v8::undefined(scope).into();
        let mut stack = [undef; 8];
        for (i, slot) in stack.iter_mut().take(argc).enumerate() {
            *slot = args.get(i as i32);
        }
        return func.call(scope, recv, &stack[..argc]);
    }
    let mut argv: Vec<Local<v8::Value>> = Vec::with_capacity(argc);
    for i in 0..argc {
        argv.push(args.get(i as i32));
    }
    func.call(scope, recv, &argv)
}

fn new_instance_forwarded<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ctor: Local<'_, v8::Function>,
    args: &FunctionCallbackArguments<'s>,
) -> Option<Local<'s, v8::Object>> {
    let argc = args.length().max(0) as usize;
    if argc == 0 {
        return ctor.new_instance(scope, &[]);
    }
    if argc <= 8 {
        let undef: Local<v8::Value> = v8::undefined(scope).into();
        let mut stack = [undef; 8];
        for (i, slot) in stack.iter_mut().take(argc).enumerate() {
            *slot = args.get(i as i32);
        }
        return ctor.new_instance(scope, &stack[..argc]);
    }
    let mut argv: Vec<Local<v8::Value>> = Vec::with_capacity(argc);
    for i in 0..argc {
        argv.push(args.get(i as i32));
    }
    ctor.new_instance(scope, &argv)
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

    let argc = args.length();
    if !args.is_construct_call() {
        let name = read_slot_string(scope, data, 3);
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
                let name = read_slot_string(scope, data, 3);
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
                let name = read_slot_string(scope, data, 3);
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
                let name = read_slot_string(scope, data, 3);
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
        if let Some(res) = new_instance_forwarded(scope, orig, &args) {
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
    let k_proto = v8::String::new(scope, "prototype").unwrap();
    let k_writ = v8::String::new(scope, "writable").unwrap();
    let k_enum = v8::String::new(scope, "enumerable").unwrap();
    let k_conf = v8::String::new(scope, "configurable").unwrap();
    let v_true: Local<v8::Value> = v8::Boolean::new(scope, true).into();
    let v_false: Local<v8::Value> = v8::Boolean::new(scope, false).into();
    let map_pk = self_arity_map_key(scope);
    let self_arity_map = global
        .get_private(scope, map_pk)
        .and_then(|v| Local::<v8::Map>::try_from(v).ok());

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
        if let Some(map) = self_arity_map {
            let want_tag = self_arity_tag(spec.iface, spec.method, spec.min_args, spec.is_promise);
            let marked = map
                .get(scope, orig_fn.into())
                .and_then(|v| Local::<v8::String>::try_from(v).ok())
                .is_some_and(|s| s.to_rust_string_lossy(scope) == want_tag);
            if marked
                && !orig_fn
                    .has_own_property(scope, k_proto.into())
                    .unwrap_or(true)
            {
                continue;
            }
        }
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
    if self_arity_map.is_some() {
        let _ = global.delete_private(scope, map_pk);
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
    let min_args = data
        .get_index(scope, 1)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);

    let argc = args.length();
    if argc < min_args {
        let is_promise = data
            .get_index(scope, 2)
            .map(|v| v.boolean_value(scope))
            .unwrap_or(false);
        let iface = read_slot_string(scope, data, 3);
        let method = read_slot_string(scope, data, 4);
        if is_promise {
            reject_min_args_error(scope, &mut rv, argc, min_args, &iface, &method);
        } else {
            throw_min_args_error(scope, argc, min_args, &iface, &method);
        }
        return;
    }

    let Some(orig) = data
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    if let Some(res) = call_forwarded(scope, orig, args.this().into(), &args) {
        rv.set(res);
    }
}
