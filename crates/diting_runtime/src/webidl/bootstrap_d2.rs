//! Phase D2b: Native V8 bootstrap root (`install_bootstrap`), replacing `bootstrap.js`.
//!
//! Establishes:
//! - `_OPS` (captured `Deno.core.ops`), `_ditingMutationEpoch`, `_ditingEpochNow`,
//!   `_domRaw` / `__diting_domRaw`, `_dom`
//! - Tamper-proof `Function.prototype.toString` (`_markNative` / `__diting_markNative` /
//!   `_markNativeProto`) backed by snapshot-captured `WeakSet` & `WeakMap` methods
//! - `__def`, `__hideOwn` (using unpatched `Object.getOwnPropertyNames`),
//!   `__acc`, `__accRo`, `__diting_accPrivs`, `_domDeferred` / `__diting_domDeferred`
//! - `Window` + `Window[Symbol.hasInstance]`, `reportError`, `__ditingReorderProto`,
//!   and initial `__diting_hide_list` pre-computation.

use v8::{
    FunctionCallbackArguments, FunctionCallbackInfo, GetPropertyNamesArgs, IndexFilter,
    KeyCollectionMode, Local, Name, PropertyDescriptor, PropertyFilter, ReturnValue,
};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::dom_shims_d1c::install_hidden_val;
use super::finalize_window::{alloc_patch_slot, make_native_fn, read_patch_slot, RawCb};
use super::svg_values_d1q::svg_throw_type;

pub(crate) fn bootstrap_external_refs() -> [RawCb; 19] {
    [
        cb_epoch_now,
        cb_epoch_get,
        cb_epoch_set,
        cb_dom_raw,
        cb_dom_checked,
        cb_fn_to_string,
        cb_mark_native,
        cb_mark_native_proto,
        cb_def_fn,
        cb_hide_own_fn,
        cb_acc_fn,
        cb_acc_get,
        cb_acc_set,
        cb_acc_ro_fn,
        cb_acc_ro_get,
        cb_dom_deferred_fn,
        cb_window_ctor,
        cb_window_has_instance,
        cb_report_error_or_reorder,
    ]
}

// `bs_state` Array layout in `__diting_patch_slots`:
// 0: _OPS (Object)
// 1: _ditingMutationEpoch (Number)
// 2: _nativeFns (WeakSet)
// 3: WeakSet.prototype.has (Function)
// 4: WeakSet.prototype.add (Function)
// 5: _nativeAliases (WeakMap)
// 6: WeakMap.prototype.has (Function)
// 7: WeakMap.prototype.get (Function)
// 8: WeakMap.prototype.set (Function)
// 9: _origToString (Function.prototype.toString)
// 10: _getProto (Object.getPrototypeOf)
// 11: _functionToString (our installed Function.prototype.toString)
// 12: __gopnRaw (unpatched Object.getOwnPropertyNames)
// 13: __accPrivs (Set)

const BS_SLOT_KEY: &str = "__diting_bs_slot";

fn get_bs_state<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Array>> {
    let slot_v = get_prop(scope, global, BS_SLOT_KEY)?;
    read_patch_slot(scope, slot_v).and_then(|v| Local::<v8::Array>::try_from(v).ok())
}

pub(crate) fn current_mutation_epoch(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> f64 {
    let host_ep =
        crate::dom_host::with_dom_host_ref(scope, |h| h.mutation_epoch()).unwrap_or(0) as f64;
    if let Some(st) = get_bs_state(scope, global) {
        if let Some(n) = st
            .get_index(scope, 1)
            .and_then(|v| v.number_value(scope))
            .filter(|n| !n.is_nan())
        {
            return n + host_ep;
        }
    }
    let fallback = get_prop(scope, global, "_ditingMutationEpoch")
        .and_then(|v| v.number_value(scope))
        .filter(|n| !n.is_nan())
        .unwrap_or(0.0);
    fallback
}

pub(crate) fn bump_mutation_epoch(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    if crate::dom_host::with_dom_host_ref(scope, |h| h.bump_mutation_epoch()).is_some() {
        return;
    }
    if let Some(st) = get_bs_state(scope, global) {
        let cur = st
            .get_index(scope, 1)
            .and_then(|v| v.number_value(scope))
            .filter(|n| !n.is_nan())
            .unwrap_or(0.0);
        let nv = v8::Number::new(scope, cur + 1.0);
        st.set_index(scope, 1, nv.into());
    } else if let Some(cur_v) = get_prop(scope, global, "_ditingMutationEpoch") {
        let cur = cur_v
            .number_value(scope)
            .filter(|n| !n.is_nan())
            .unwrap_or(0.0);
        let nv = v8::Number::new(scope, cur + 1.0);
        set_prop(scope, global, "_ditingMutationEpoch", nv.into());
    }
}

unsafe extern "C" fn cb_epoch_now(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let host_ep = crate::dom_host::with_dom_host_ref(scope, |h| h.mutation_epoch());
    if let Some(st) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        if let Some(ev) = st.get_index(scope, 1) {
            if let (Some(h), Some(base)) = (host_ep, ev.number_value(scope).filter(|n| !n.is_nan()))
            {
                rv.set(v8::Number::new(scope, base + h as f64).into());
                return;
            }
            rv.set(ev);
            return;
        }
    }
    rv.set(v8::Number::new(scope, host_ep.unwrap_or(0) as f64).into());
}

unsafe extern "C" fn cb_epoch_get(info: *const FunctionCallbackInfo) {
    cb_epoch_now(info);
}

unsafe extern "C" fn cb_epoch_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if let Some(st) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        let val = args.get(0);
        if val.is_number() {
            if let (Some(h), Some(want)) = (
                crate::dom_host::with_dom_host_ref(scope, |h| h.mutation_epoch()),
                val.number_value(scope),
            ) {
                let adj = v8::Number::new(scope, want - h as f64);
                st.set_index(scope, 1, adj.into());
                return;
            }
        }
        st.set_index(scope, 1, val);
    }
}

fn is_dom_mutation_cmd(cmd: &str) -> bool {
    matches!(
        cmd,
        "set_inner_html"
            | "set_html_unsafe"
            | "set_contextual_fragment"
            | "document_write_reset"
            | "ext_sheet_put"
            | "set_media_env"
            | "set_viewport"
            | "set_focused"
            | "set_hover"
            | "set_active"
            | "set_css_target"
    )
}

/// Direct Rust-to-Rust `DomHost::dom_raw` entry point for cold `op_dom`
/// sub-commands, bumping the mutation epoch when `cmd` mutates layout/DOM
/// state — zero V8 `global._domRaw` lookup or `Function::call`.
pub(crate) fn dom_raw_direct(
    scope: &mut v8::PinScope<'_, '_>,
    cmd: &str,
    a1: &str,
    a2: &str,
) -> Option<String> {
    let mut_cmd = is_dom_mutation_cmd(cmd);
    crate::dom_host::with_dom_host_ref(scope, |h| {
        if mut_cmd {
            h.bump_mutation_epoch();
        }
        h.dom_raw(cmd, a1, a2)
    })
}

/// Direct Rust-to-Rust JSON-parsed `DomHost::dom_raw` helper — replaces
/// `call_global(..., "_domParse", ...)` for any remaining cold JSON commands.
#[allow(dead_code)]
pub(crate) fn dom_parse_direct<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    cmd: &str,
    a1: &str,
    a2: &str,
) -> Option<Local<'s, v8::Value>> {
    let raw = dom_raw_direct(scope, cmd, a1, a2)?;
    let s = v8_str(scope, &raw);
    v8::tc_scope!(let tc, scope);
    match v8::json::parse(tc, s) {
        Some(v) => Some(v),
        None => {
            tc.reset();
            None
        }
    }
}

fn dom_raw_exec<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Array>,
    cmd: Local<'s, v8::Value>,
    a1: Local<'s, v8::Value>,
    a2: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    if let Some(mut_set) = get_prop(scope, global, "_DOM_MUTATION_COMMANDS")
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
    {
        if mut_set.has(scope, cmd).unwrap_or(false)
            && crate::dom_host::with_dom_host_ref(scope, |h| h.bump_mutation_epoch()).is_none()
        {
            let cur = st
                .get_index(scope, 1)
                .and_then(|v| v.number_value(scope))
                .filter(|n| !n.is_nan())
                .unwrap_or(0.0);
            let nv = v8::Number::new(scope, cur + 1.0);
            st.set_index(scope, 1, nv.into());
        }
    }
    let s1 = if a1.is_null_or_undefined() {
        String::new()
    } else {
        a1.to_string(scope)?.to_rust_string_lossy(scope)
    };
    let s2 = if a2.is_null_or_undefined() {
        String::new()
    } else {
        a2.to_string(scope)?.to_rust_string_lossy(scope)
    };
    let cmd_s = cmd.to_string(scope)?.to_rust_string_lossy(scope);
    let out = crate::dom_host::with_dom_host_ref(scope, |h| h.dom_raw(&cmd_s, &s1, &s2))?;
    Some(v8_str(scope, &out).into())
}

unsafe extern "C" fn cb_dom_raw(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Some(st) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    if let Some(res) = dom_raw_exec(scope, global, st, args.get(0), args.get(1), args.get(2)) {
        rv.set(res);
    }
}

pub(crate) fn check_dom_numeric_arg_val(
    scope: &mut v8::PinScope<'_, '_>,
    v: Local<'_, v8::Value>,
) -> bool {
    let empty_s = v8::String::empty(scope);
    check_dom_numeric_arg(scope, v, empty_s)
}

fn check_dom_numeric_arg(
    scope: &mut v8::PinScope<'_, '_>,
    v: Local<'_, v8::Value>,
    empty_s: Local<'_, v8::String>,
) -> bool {
    if v.is_null_or_undefined() || v.strict_equals(empty_s.into()) {
        svg_throw_type(scope, "Illegal invocation");
        return false;
    }
    let Some(n) = v.number_value(scope) else {
        // Pending JS exception (e.g. Symbol -> ToNumber TypeError)
        return false;
    };
    if n.is_nan() {
        svg_throw_type(scope, "Illegal invocation");
        return false;
    }
    true
}

unsafe extern "C" fn cb_dom_checked(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Some(st) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let cmd = args.get(0);
    let a1 = args.get(1);
    let a2 = args.get(2);
    let empty_s = v8_str(scope, "");

    let is_str_a1 = get_prop(scope, global, "_domStrA1")
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
        .and_then(|s| s.has(scope, cmd))
        .unwrap_or(false);
    if !is_str_a1 && !check_dom_numeric_arg(scope, a1, empty_s) {
        return;
    }

    let is_num_a2 = get_prop(scope, global, "_domNumA2")
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
        .and_then(|s| s.has(scope, cmd))
        .unwrap_or(false);
    if is_num_a2 && !check_dom_numeric_arg(scope, a2, empty_s) {
        return;
    }

    if let Some(res) = dom_raw_exec(scope, global, st, cmd, a1, a2) {
        rv.set(res);
    }
}

unsafe extern "C" fn cb_fn_to_string(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Some(st) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let this: Local<v8::Value> = args.this().into();

    // 1. _nativeAliasHas(this) -> _origToString.call(_nativeAliasGet(this))
    if let (Some(wm), Some(wm_has), Some(wm_get), Some(orig_ts)) = (
        st.get_index(scope, 5),
        st.get_index(scope, 6)
            .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
        st.get_index(scope, 7)
            .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
        st.get_index(scope, 9)
            .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
    ) {
        if wm_has
            .call(scope, wm, &[this])
            .is_some_and(|v| v.boolean_value(scope))
        {
            if let Some(target) = wm_get.call(scope, wm, &[this]) {
                if let Some(s) = orig_ts.call(scope, target, &[]) {
                    rv.set(s);
                }
            }
            return;
        }
    }

    // 2. _nativeFnHas(this) -> `function ${this.name || ''}() { [native code] }`
    if let (Some(ws), Some(ws_has)) = (
        st.get_index(scope, 2),
        st.get_index(scope, 3)
            .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
    ) {
        if ws_has
            .call(scope, ws, &[this])
            .is_some_and(|v| v.boolean_value(scope))
        {
            let fname = Local::<v8::Object>::try_from(this)
                .ok()
                .and_then(|o| get_prop(scope, o, "name"))
                .filter(|v| v.boolean_value(scope))
                .and_then(|v| v.to_string(scope))
                .map(|s| s.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let out = format!("function {fname}() {{ [native code] }}");
            rv.set(v8_str(scope, &out).into());
            return;
        }
    }

    // 3. _origToString.call(this) with stack-frame normalization on throw
    let Some(orig_ts) = st
        .get_index(scope, 9)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let caught = {
        v8::tc_scope!(let tc, scope);
        if let Some(res) = orig_ts.call(tc, this, &[]) {
            rv.set(res);
            return;
        }
        let ex = tc.exception();
        tc.reset();
        ex
    };
    if let Some(ex) = caught {
        if let Ok(eo) = Local::<v8::Object>::try_from(ex) {
            v8::tc_scope!(let tc, scope);
            if let Some(stack_s) = get_prop(tc, eo, "stack")
                .filter(|v| v.is_string())
                .and_then(|v| v.to_string(tc))
                .map(|s| s.to_rust_string_lossy(tc))
            {
                let mut lines: Vec<String> = stack_s.split('\n').map(|s| s.to_string()).collect();
                if lines.len() > 2
                    && (lines[2].contains("at Function.toString ")
                        || lines[2].contains("at Object.toString ")
                        || lines[2].contains("at toString "))
                {
                    lines.remove(2);
                }
                if lines.len() > 1 && (this.is_object() || this.is_function()) && !this.is_null() {
                    if let (Some(gp), Some(self_ts)) = (
                        st.get_index(tc, 10)
                            .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
                        st.get_index(tc, 11),
                    ) {
                        let undef = v8::undefined(tc);
                        if gp
                            .call(tc, undef.into(), &[this])
                            .is_some_and(|p| p.strict_equals(self_ts))
                        {
                            lines[1] =
                                lines[1].replacen("at Object.toString", "at Function.toString", 1);
                        }
                    }
                }
                let joined = v8_str(tc, &lines.join("\n"));
                set_prop(tc, eo, "stack", joined.into());
            }
        }
        scope.throw_exception(ex);
    }
}

unsafe extern "C" fn cb_mark_native(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let fn_v = args.get(0);
    let orig_v = args.get(1);
    if fn_v.is_function() {
        if let Some(st) =
            read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
        {
            if orig_v.is_function() {
                if let (Some(wm), Some(wm_set)) = (
                    st.get_index(scope, 5),
                    st.get_index(scope, 8)
                        .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
                ) {
                    let _ = wm_set.call(scope, wm, &[fn_v, orig_v]);
                }
            } else if let (Some(ws), Some(ws_add)) = (
                st.get_index(scope, 2),
                st.get_index(scope, 4)
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
            ) {
                let _ = ws_add.call(scope, ws, &[fn_v]);
            }
        }
    }
    rv.set(fn_v);
}

unsafe extern "C" fn cb_mark_native_proto(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let p_v = args.get(0);
    if !p_v.boolean_value(scope) {
        return;
    }
    let Ok(proto) = Local::<v8::Object>::try_from(p_v) else {
        return;
    };
    let Some(st) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let (Some(ws), Some(ws_add), Some(gopn)) = (
        st.get_index(scope, 2),
        st.get_index(scope, 4)
            .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
        st.get_index(scope, 12)
            .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
    ) else {
        return;
    };
    let undef = v8::undefined(scope);
    let Some(names) = gopn
        .call(scope, undef.into(), &[proto.into()])
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    for i in 0..names.length() {
        let Some(kv) = names.get_index(scope, i) else {
            continue;
        };
        if kv
            .to_string(scope)
            .is_some_and(|s| s.to_rust_string_lossy(scope) == "constructor")
        {
            continue;
        }
        let Ok(kn) = Local::<Name>::try_from(kv) else {
            continue;
        };
        let Some(d) = proto
            .get_own_property_descriptor(scope, kn)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        for field in ["value", "get", "set"] {
            if let Some(fv) = get_prop(scope, d, field).filter(|v| v.is_function()) {
                let _ = ws_add.call(scope, ws, &[fv]);
            }
        }
    }
}

unsafe extern "C" fn cb_def_fn(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let val = args.get(2);
    if let Ok(obj) = Local::<v8::Object>::try_from(args.get(0)) {
        let key_opt: Option<Local<Name>> = Local::<Name>::try_from(args.get(1))
            .ok()
            .or_else(|| args.get(1).to_string(scope).map(Into::into));
        if let Some(kn) = key_opt {
            let mut d = PropertyDescriptor::new_from_value_writable(val, true);
            d.set_enumerable(false);
            d.set_configurable(true);
            let _ = obj.define_property(scope, kn, &d);
        }
    }
    rv.set(val);
}

pub(crate) fn hide_own_underscore_props(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
) {
    let names_opt = obj.get_own_property_names(
        scope,
        GetPropertyNamesArgs {
            mode: KeyCollectionMode::OwnOnly,
            property_filter: PropertyFilter::ONLY_ENUMERABLE,
            index_filter: IndexFilter::SkipIndices,
            ..Default::default()
        },
    );
    let Some(names) = names_opt else {
        return;
    };
    for i in 0..names.length() {
        let Some(kv) = names.get_index(scope, i) else {
            continue;
        };
        let Some(ks) = kv.to_string(scope) else {
            continue;
        };
        if !ks.to_rust_string_lossy(scope).starts_with('_') {
            continue;
        }
        let kn: Local<Name> = ks.into();
        let mut d = PropertyDescriptor::new();
        d.set_enumerable(false);
        let _ = obj.define_property(scope, kn, &d);
    }
}

unsafe extern "C" fn cb_hide_own_fn(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let o_v = args.get(0);
    if let Ok(obj) = Local::<v8::Object>::try_from(o_v) {
        hide_own_underscore_props(scope, obj);
    }
    rv.set(o_v);
}

unsafe extern "C" fn cb_acc_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Some(priv_k) = read_patch_slot(scope, args.data()) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    if let Some(wm) = get_prop(scope, global, "__diting_liftSlots")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(slot_o) = call_method(scope, wm, "get", &[args.this().into()])
            .filter(|v| !v.is_undefined())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if let Some(val) = slot_o.get(scope, priv_k) {
                rv.set(val);
            }
        }
    }
}

unsafe extern "C" fn cb_acc_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(priv_k) = read_patch_slot(scope, args.data()) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let val = args.get(0);
    let ks = priv_k.to_rust_string_lossy(scope);
    let ev_name = ks.strip_prefix("_on").filter(|n| !n.is_empty());
    let stored: Local<v8::Value> = if ev_name.is_some() && !val.is_object() {
        v8::null(scope).into()
    } else {
        val
    };
    if let Some(slot_o) = call_global(scope, global, "__diting_liftSlot", &[this.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let _ = slot_o.set(scope, priv_k, stored);
    }
    if let Some(ev_name) = ev_name {
        crate::native::event_target::sync_on_handler_listener(scope, this, ev_name, stored);
    }
}

unsafe extern "C" fn cb_acc_fn(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(ctor_o) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let Some(proto) =
        get_prop(scope, ctor_o, "prototype").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Ok(names) = Local::<v8::Array>::try_from(args.get(1)) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let privs_set = get_prop(scope, global, "__diting_accPrivs")
        .and_then(|v| Local::<v8::Set>::try_from(v).ok());
    for i in 0..names.length() {
        let Some(ks) = names.get_index(scope, i).and_then(|v| v.to_string(scope)) else {
            continue;
        };
        let k_rust = ks.to_rust_string_lossy(scope);
        let priv_s = v8_str(scope, &format!("_{k_rust}"));
        if let Some(ps) = privs_set {
            let _ = ps.add(scope, priv_s.into());
        }
        let pslot = alloc_patch_slot(scope, global, priv_s.into());
        let (Some(gf), Some(sf)) = (
            make_native_fn(scope, cb_acc_get, "get", 0, Some(pslot)),
            make_native_fn(scope, cb_acc_set, "set", 1, Some(pslot)),
        ) else {
            continue;
        };
        let mut d = PropertyDescriptor::new_from_get_set(gf.into(), sf.into());
        d.set_enumerable(true);
        d.set_configurable(true);
        let kn: Local<Name> = ks.into();
        let _ = proto.define_property(scope, kn, &d);
    }
}

unsafe extern "C" fn cb_acc_ro_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Some(priv_k) = read_patch_slot(scope, args.data()) else {
        return;
    };
    if let Some(val) = args.this().get(scope, priv_k) {
        rv.set(val);
    }
}

unsafe extern "C" fn cb_acc_ro_fn(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(ctor_o) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let Some(proto) =
        get_prop(scope, ctor_o, "prototype").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Ok(names) = Local::<v8::Array>::try_from(args.get(1)) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let privs_set = get_prop(scope, global, "__diting_accPrivs")
        .and_then(|v| Local::<v8::Set>::try_from(v).ok());
    for i in 0..names.length() {
        let Some(ks) = names.get_index(scope, i).and_then(|v| v.to_string(scope)) else {
            continue;
        };
        let k_rust = ks.to_rust_string_lossy(scope);
        let priv_s = v8_str(scope, &format!("_{k_rust}"));
        if let Some(ps) = privs_set {
            let _ = ps.add(scope, priv_s.into());
        }
        let pslot = alloc_patch_slot(scope, global, priv_s.into());
        let Some(gf) = make_native_fn(scope, cb_acc_ro_get, "get", 0, Some(pslot)) else {
            continue;
        };
        let undef = v8::undefined(scope);
        let mut d = PropertyDescriptor::new_from_get_set(gf.into(), undef.into());
        d.set_enumerable(true);
        d.set_configurable(true);
        let kn: Local<Name> = ks.into();
        let _ = proto.define_property(scope, kn, &d);
    }
}

unsafe extern "C" fn cb_dom_deferred_fn(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let q = get_prop(scope, global, "__diting_dom_deferred")
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        .unwrap_or_else(|| {
            let a = v8::Array::new(scope, 0);
            install_hidden_val(scope, global, "__diting_dom_deferred", a.into());
            a
        });
    let len = q.length();
    q.set_index(scope, len, args.get(0));
}

unsafe extern "C" fn cb_window_ctor(_: *const FunctionCallbackInfo) {}

unsafe extern "C" fn cb_window_has_instance(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let obj = args.get(0);
    if obj.strict_equals(global.into()) {
        rv.set_bool(true);
        return;
    }
    if let Ok(oo) = Local::<v8::Object>::try_from(obj) {
        if get_prop(scope, oo, "window").is_some_and(|w| w.strict_equals(obj)) {
            rv.set_bool(true);
            return;
        }
    }
    rv.set_bool(false);
}

// mode in data: 0 = reportError(e), 1 = __ditingReorderProto(proto, order)
unsafe extern "C" fn cb_report_error_or_reorder(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mode = args.data().int32_value(scope).unwrap_or(0);
    let global = scope.get_current_context().global(scope);
    if mode == 0 {
        if !super::finalize_ladders::check_min_args(
            scope,
            args.length(),
            1,
            "Window",
            "reportError",
        ) {
            return;
        }
        if let Some(con) =
            get_prop(scope, global, "console").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let _ = call_method(scope, con, "error", &[args.get(0)]);
        }
        return;
    }
    let Ok(proto) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let Ok(order) = Local::<v8::Array>::try_from(args.get(1)) else {
        return;
    };
    let Some(names) = proto.get_own_property_names(
        scope,
        GetPropertyNamesArgs {
            mode: KeyCollectionMode::OwnOnly,
            property_filter: PropertyFilter::ALL_PROPERTIES,
            index_filter: IndexFilter::IncludeIndices,
            ..Default::default()
        },
    ) else {
        return;
    };
    let mut saved: Vec<(String, Local<Name>, Local<v8::Object>)> = Vec::new();
    for i in 0..names.length() {
        let Some(kv) = names.get_index(scope, i).and_then(|v| v.to_string(scope)) else {
            continue;
        };
        let ks = kv.to_rust_string_lossy(scope);
        let kn: Local<Name> = kv.into();
        if let Some(d) = proto
            .get_own_property_descriptor(scope, kn)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            saved.push((ks, kn, d));
        }
    }
    for (_, kn, _) in &saved {
        v8::tc_scope!(let tc, scope);
        let _ = proto.delete(tc, (*kn).into());
    }
    let Some(obj_ctor) =
        get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let mut done = std::collections::HashSet::new();
    for i in 0..order.length() {
        let Some(os) = order
            .get_index(scope, i)
            .and_then(|v| v.to_string(scope))
            .map(|s| s.to_rust_string_lossy(scope))
        else {
            continue;
        };
        if done.contains(&os) {
            continue;
        }
        if let Some((_, kn, d)) = saved.iter().find(|(s, _, _)| s == &os) {
            v8::tc_scope!(let tc, scope);
            if call_method(
                tc,
                obj_ctor,
                "defineProperty",
                &[proto.into(), (*kn).into(), (*d).into()],
            )
            .is_some()
            {
                done.insert(os);
            }
        }
    }
    for (ks, kn, d) in &saved {
        if !done.contains(ks) {
            v8::tc_scope!(let tc, scope);
            let _ = call_method(
                tc,
                obj_ctor,
                "defineProperty",
                &[proto.into(), (*kn).into(), (*d).into()],
            );
        }
    }
}

pub fn install_bootstrap(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let ops = get_prop(scope, global, "Deno")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|d| get_prop(scope, d, "core"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "ops"))
        .unwrap_or_else(|| v8::Object::new(scope).into());

    let ws_ctor = get_prop(scope, global, "WeakSet")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        .unwrap();
    let ws = ws_ctor.new_instance(scope, &[]).unwrap();
    let ws_proto = get_prop(scope, ws_ctor.into(), "prototype")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .unwrap();
    let ws_has = get_prop(scope, ws_proto, "has").unwrap();
    let ws_add = get_prop(scope, ws_proto, "add").unwrap();

    let wm_ctor = get_prop(scope, global, "WeakMap")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        .unwrap();
    let wm = wm_ctor.new_instance(scope, &[]).unwrap();
    let wm_proto = get_prop(scope, wm_ctor.into(), "prototype")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .unwrap();
    let wm_has = get_prop(scope, wm_proto, "has").unwrap();
    let wm_get = get_prop(scope, wm_proto, "get").unwrap();
    let wm_set = get_prop(scope, wm_proto, "set").unwrap();

    let fn_ctor = get_prop(scope, global, "Function")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .unwrap();
    let fn_proto = get_prop(scope, fn_ctor, "prototype")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .unwrap();
    let orig_ts = get_prop(scope, fn_proto, "toString").unwrap();

    let obj_ctor = get_prop(scope, global, "Object")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .unwrap();
    let get_proto_fn = get_prop(scope, obj_ctor, "getPrototypeOf").unwrap();
    let gopn_raw = get_prop(scope, obj_ctor, "getOwnPropertyNames").unwrap();

    let acc_privs = v8::Set::new(scope);

    let st = v8::Array::new(scope, 14);
    st.set_index(scope, 0, ops);
    let z = v8::Integer::new(scope, 0);
    st.set_index(scope, 1, z.into());
    st.set_index(scope, 2, ws.into());
    st.set_index(scope, 3, ws_has);
    st.set_index(scope, 4, ws_add);
    st.set_index(scope, 5, wm.into());
    st.set_index(scope, 6, wm_has);
    st.set_index(scope, 7, wm_get);
    st.set_index(scope, 8, wm_set);
    st.set_index(scope, 9, orig_ts);
    st.set_index(scope, 10, get_proto_fn);
    st.set_index(scope, 12, gopn_raw);
    st.set_index(scope, 13, acc_privs.into());

    let slot = alloc_patch_slot(scope, global, st.into());
    install_hidden_val(scope, global, BS_SLOT_KEY, slot);

    // Function.prototype.toString (non-constructible, length 0, name "toString", no prototype)
    if let Some(ts_fn) = v8::Function::builder_raw(cb_fn_to_string)
        .data(slot)
        .length(0)
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope)
    {
        let ts_name = v8_str(scope, "toString");
        ts_fn.set_name(ts_name);
        st.set_index(scope, 11, ts_fn.into());
        if let Ok(ws_add_fn) = Local::<v8::Function>::try_from(ws_add) {
            let _ = ws_add_fn.call(scope, ws.into(), &[ts_fn.into()]);
        }
        let mut tsd = PropertyDescriptor::new_from_value_writable(ts_fn.into(), true);
        tsd.set_enumerable(false);
        tsd.set_configurable(true);
        let tsk: Local<Name> = ts_name.into();
        let _ = fn_proto.define_property(scope, tsk, &tsd);
    }

    // _markNative / __diting_markNative & _markNativeProto
    if let Some(mn) = v8::Function::builder_raw(cb_mark_native)
        .data(slot)
        .length(2)
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope)
    {
        let nm = v8_str(scope, "_markNative");
        mn.set_name(nm);
        install_hidden_val(scope, global, "__diting_markNative", mn.into());
    }
    if let Some(mnp) = make_native_fn(
        scope,
        cb_mark_native_proto,
        "_markNativeProto",
        1,
        Some(slot),
    ) {
        install_hidden_val(scope, global, "_markNativeProto", mnp.into());
    }

    // _OPS, _ditingEpochNow, _ditingMutationEpoch, _domRaw, __diting_domRaw, _dom
    install_hidden_val(scope, global, "_OPS", ops);
    if let Some(en) = make_native_fn(scope, cb_epoch_now, "_ditingEpochNow", 0, Some(slot)) {
        install_hidden_val(scope, global, "_ditingEpochNow", en.into());
    }
    if let (Some(eg), Some(es)) = (
        make_native_fn(
            scope,
            cb_epoch_get,
            "get _ditingMutationEpoch",
            0,
            Some(slot),
        ),
        make_native_fn(
            scope,
            cb_epoch_set,
            "set _ditingMutationEpoch",
            1,
            Some(slot),
        ),
    ) {
        let mut ed = PropertyDescriptor::new_from_get_set(eg.into(), es.into());
        ed.set_enumerable(false);
        ed.set_configurable(true);
        let ek: Local<Name> = v8_str(scope, "_ditingMutationEpoch").into();
        let _ = global.define_property(scope, ek, &ed);
    }
    if let Some(dr) = make_native_fn(scope, cb_dom_raw, "_domRaw", 3, Some(slot)) {
        set_prop(scope, global, "__diting_domRaw", dr.into());
        install_hidden_val(scope, global, "_domRaw", dr.into());
    }
    if let Some(dc) = make_native_fn(scope, cb_dom_checked, "_dom", 3, Some(slot)) {
        install_hidden_val(scope, global, "_dom", dc.into());
    }

    // __def, __hideOwn, __accPrivs, __acc, __accRo, _domDeferred, __ditingReorderProto
    if let Some(df) = make_native_fn(scope, cb_def_fn, "__def", 3, None) {
        install_hidden_val(scope, global, "__def", df.into());
    }
    if let Some(ho) = make_native_fn(scope, cb_hide_own_fn, "__hideOwn", 1, None) {
        install_hidden_val(scope, global, "__hideOwn", ho.into());
    }
    install_hidden_val(scope, global, "__diting_accPrivs", acc_privs.into());
    if let Some(af) = make_native_fn(scope, cb_acc_fn, "__acc", 2, None) {
        install_hidden_val(scope, global, "__acc", af.into());
    }
    if let Some(arf) = make_native_fn(scope, cb_acc_ro_fn, "__accRo", 2, None) {
        install_hidden_val(scope, global, "__accRo", arf.into());
    }
    if let Some(dd) = make_native_fn(scope, cb_dom_deferred_fn, "_domDeferred", 1, None) {
        install_hidden_val(scope, global, "__diting_domDeferred", dd.into());
    }
    let m1 = v8::Integer::new(scope, 1);
    if let Some(rp) = make_native_fn(
        scope,
        cb_report_error_or_reorder,
        "__ditingReorderProto",
        2,
        Some(m1.into()),
    ) {
        install_hidden_val(scope, global, "__ditingReorderProto", rp.into());
    }

    // Window & Window[Symbol.hasInstance]
    let win_ctor = get_prop(scope, global, "Window")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        .or_else(|| {
            let tmpl = v8::FunctionTemplate::builder_raw(cb_window_ctor).build(scope);
            let wn = v8_str(scope, "Window");
            tmpl.set_class_name(wn);
            let wf = tmpl.get_function(scope)?;
            wf.set_name(wn);
            set_prop(scope, global, "Window", wf.into());
            Some(wf)
        });
    if let Some(wc) = win_ctor {
        if let Some(hi_fn) = make_native_fn(
            scope,
            cb_window_has_instance,
            "[Symbol.hasInstance]",
            1,
            None,
        ) {
            let sym: Local<Name> = v8::Symbol::get_has_instance(scope).into();
            let mut hd = PropertyDescriptor::new_from_value_writable(hi_fn.into(), false);
            hd.set_enumerable(false);
            hd.set_configurable(true);
            let wco: Local<v8::Object> = wc.into();
            let _ = wco.define_property(scope, sym, &hd);
        }
    }

    // reportError & mark structuredClone / reportError native
    if get_prop(scope, global, "reportError")
        .filter(|v| v.boolean_value(scope))
        .is_none()
    {
        let m0 = v8::Integer::new(scope, 0);
        if let Some(re_fn) = make_native_fn(
            scope,
            cb_report_error_or_reorder,
            "reportError",
            1,
            Some(m0.into()),
        ) {
            set_prop(scope, global, "reportError", re_fn.into());
            super::finalize_ladders::mark_self_arity(
                scope,
                re_fn,
                "Window",
                "reportError",
                1,
                false,
            );
        }
    }
    if let Ok(ws_add_fn) = Local::<v8::Function>::try_from(ws_add) {
        for fn_name in ["structuredClone", "reportError"] {
            if let Some(f) = get_prop(scope, global, fn_name).filter(|v| v.is_function()) {
                let _ = ws_add_fn.call(scope, ws.into(), &[f]);
            }
        }
    }

    // Snapshot-time pre-computation of `__diting_hide_list`
    let hide_arr = v8::Array::new(scope, 0);
    if let Some(gnames) = global.get_own_property_names(
        scope,
        GetPropertyNamesArgs {
            mode: KeyCollectionMode::OwnOnly,
            property_filter: PropertyFilter::ALL_PROPERTIES,
            index_filter: IndexFilter::IncludeIndices,
            ..Default::default()
        },
    ) {
        let mut out_idx = 0u32;
        for i in 0..gnames.length() {
            let Some(kv) = gnames.get_index(scope, i).and_then(|v| v.to_string(scope)) else {
                continue;
            };
            let ks = kv.to_rust_string_lossy(scope);
            if ks.starts_with('_') || ks.contains("diting") || ks.contains("Diting") {
                hide_arr.set_index(scope, out_idx, kv.into());
                out_idx += 1;
            }
        }
    }
    set_prop(scope, global, "__diting_hide_list", hide_arr.into());
}
