//! Native Rust constructor argument-ladder pass & shared WebIDL required-argument
//! check helpers (Phase B3b Batch 1).

use super::convert::throw_type_error;
use super::finalize::{get_own_desc, get_proto, obj_helpers, own_prop_names, ObjHelpers};
use super::finalize_window::{alloc_patch_slot, read_patch_slot};
use super::v8_util::{as_arr, as_fn, as_obj, as_str, idx_fn, idx_i32, istr, webidl_cb};
use v8::{FunctionCallbackArguments, Local, Name, ReturnValue};

crate::webidl::v8_util::ext_refs!(cb_ctor_ladder);

/// Fast inline WebIDL required-argument check matching Chrome 157's
/// error wording. Zero heap or V8 handle allocations on the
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

fn read_slot_string(
    scope: &mut v8::PinScope<'_, '_>,
    data: Local<'_, v8::Array>,
    idx: u32,
) -> String {
    data.get_index(scope, idx)
        .and_then(as_str)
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
    const ILLEGAL_ALL: &[&str] = &["NodeList", "ImageBitmap"];

    let Some(h) = obj_helpers(scope, global) else {
        return;
    };
    let rk = istr(scope, b"Reflect");
    let Some(reflect) = global.get(scope, rk.into()).and_then(as_obj) else {
        return;
    };
    let ok_fn_k = istr(scope, b"ownKeys");
    let Some(own_keys_fn) = reflect.get(scope, ok_fn_k.into()).and_then(as_fn) else {
        return;
    };

    for &(name, min_args) in ARGS {
        wrap_ctor(scope, global, &h, reflect, own_keys_fn, name, 0, min_args);
    }
    for &name in ILLEGAL0 {
        wrap_ctor(scope, global, &h, reflect, own_keys_fn, name, 1, 0);
    }
    for &name in ILLEGAL_ALL {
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
    let k_len = istr(scope, b"length");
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
        if let Some(keys_arr) = as_arr(keys_v) {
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

    let k_val = istr(scope, b"value");
    let k_writ = istr(scope, b"writable");
    let k_enum = istr(scope, b"enumerable");
    let k_conf = istr(scope, b"configurable");
    let v_true: Local<v8::Value> = v8::Boolean::new(scope, true).into();
    let v_false: Local<v8::Value> = v8::Boolean::new(scope, false).into();

    let pk = istr(scope, b"prototype");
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

    let ck = istr(scope, b"constructor");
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
        } else if let Some(sub_obj) = as_obj(v) {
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

webidl_cb!(fn cb_ctor_ladder(scope, args, mut rv) {
    let Some(data) = read_patch_slot(scope, args.data()).and_then(as_arr) else {
        return;
    };
    let Some(orig) = idx_fn(scope, data, 0) else {
        return;
    };
    let mode = idx_i32(scope, data, 1).unwrap_or(0);
    let min_args = idx_i32(scope, data, 2).unwrap_or(0);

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
            let name = read_slot_string(scope, data, 3);
            throw_type_error(
                scope,
                &format!("Failed to construct '{name}': Illegal constructor"),
            );
            return;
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
    let rk = istr(scope, b"Reflect");
    let ck = istr(scope, b"construct");
    let Some(reflect) = global.get(scope, rk.into()).and_then(as_obj) else {
        return;
    };
    let Some(construct_fn) = reflect.get(scope, ck.into()).and_then(as_fn) else {
        return;
    };
    let a = v8::Array::new(scope, argc);
    for i in 0..argc {
        a.set_index(scope, i as u32, args.get(i));
    }
    if let Some(res) = construct_fn.call(scope, reflect.into(), &[orig.into(), a.into(), nt]) {
        rv.set(res);
    }
});
