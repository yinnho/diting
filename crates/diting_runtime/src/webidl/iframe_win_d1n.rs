//! Native WebIDL `_IframeWindow`, prototype links, and `__iframeBlankLoad` (Phase D1n-2).
//! Replaces `crates/diting_js/js/iframe_realm.js` (together with `iframe_doc_d1n.rs`).

use super::blob_form_d1e::{call_global, get_prop, set_prop, v8_str};
use super::dom_shims_d1c::install_hidden_val;
use super::finalize_window::{
    alloc_patch_slot, make_native_fn, new_weak_map, read_patch_slot, wm_get, wm_set, RawCb,
};
use super::iframe_doc_d1n::install_iframe_doc_and_xo;
use super::iframe_nav_d1n::{make_frame_history, make_frame_location};
use super::value_families::{build_iface, call_method, seal_iface};
use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, PropertyAttribute, ReturnValue};

pub(crate) fn iframe_win_d1n_external_refs() -> [RawCb; 12] {
    [
        cb_iframe_win_ctor,
        cb_iframe_win_vp,
        cb_iframe_win_eval,
        cb_iframe_win_function,
        cb_iframe_win_forced_get,
        cb_iframe_win_on_get,
        cb_iframe_win_on_set,
        cb_iframe_win_method,
        cb_post_msg_microtask,
        cb_aria_qs,
        cb_iframe_blank_load,
        cb_iframe_blank_reset,
    ]
}

unsafe extern "C" fn cb_iframe_win_vp(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(cfg) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(doc) = cfg
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let is_w = cfg
        .get_index(scope, 1)
        .map(|v| v.boolean_value(scope))
        .unwrap_or(true);
    if let Some(de) = get_prop(scope, doc, "documentElement") {
        if let Some(ivp) = call_global(scope, global, "_ditingIframeViewport", &[de])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if let Some(val) = get_prop(scope, ivp, if is_w { "w" } else { "h" }) {
                rv.set(val);
            }
        }
    }
}

fn get_or_create_iframe_fn_wrapper<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Function>> {
    if let Some(f) = get_prop(scope, global, "__diting_wrapIframeFn")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        return Some(f);
    }
    let fc = get_prop(scope, global, "Function")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
    let src = r#"
        const hasOwn = Object.prototype.hasOwnProperty;
        const getDesc = Object.getOwnPropertyDescriptor;
        const defProp = Object.defineProperty;
        const setProto = Object.setPrototypeOf;
        const ownKeys = Reflect.ownKeys;
        const hasProto = hasOwn.call(hostFn, 'prototype');
        const isProxyCtor = hostFn === hostGlobal.Proxy;
        let shadow;
        if (hasProto) {
            shadow = function() {};
            const pd = getDesc(hostFn, 'prototype');
            if (pd && 'value' in pd) {
                try {
                    defProp(shadow, 'prototype', {
                        value: pd.value,
                        writable: !!pd.writable,
                        enumerable: false,
                        configurable: false,
                    });
                } catch (_) {
                    shadow.prototype = pd.value;
                }
            }
        } else if (isProxyCtor) {
            shadow = (function() {}).bind();
        } else {
            shadow = () => {};
        }
        const nd = getDesc(hostFn, 'name');
        if (nd && 'value' in nd) {
            try { defProp(shadow, 'name', { value: nd.value, writable: false, enumerable: false, configurable: true }); } catch (_) {}
        }
        const ld = getDesc(hostFn, 'length');
        if (ld && 'value' in ld) {
            try { defProp(shadow, 'length', { value: ld.value, writable: false, enumerable: false, configurable: true }); } catch (_) {}
        }
        // Mirror own static properties (e.g. Symbol.iterator / Symbol.toStringTag,
        // Array.isArray, Object.defineProperty) onto `shadow` so own-property
        // checks like core-js `hasOwn(Symbol, 'iterator')` succeed instead of
        // minting a synthetic well-known symbol and mutating the shared parent
        // `%MapIteratorPrototype%` / `%ArrayIteratorPrototype%`.
        const keys = ownKeys(hostFn);
        for (let i = 0; i < keys.length; i++) {
            const k = keys[i];
            if (k === 'prototype' || k === 'name' || k === 'length' || k === 'arguments' || k === 'caller') continue;
            const d = getDesc(hostFn, k);
            if (d) {
                try { defProp(shadow, k, d); } catch (_) {}
            }
        }
        setProto(shadow, hostFn);
        let p;
        const traps = {
            apply(t, thisArg, argList) {
                return Reflect.apply(hostFn, thisArg === win ? hostGlobal : thisArg, argList);
            },
        };
        if (hasProto || isProxyCtor) {
            traps.construct = function(t, argList, newTarget) {
                return Reflect.construct(hostFn, argList, newTarget === p ? hostFn : newTarget);
            };
        }
        p = new Proxy(shadow, traps);
        return p;
    "#;
    let params: [Local<v8::Value>; 4] = [
        v8_str(scope, "hostFn").into(),
        v8_str(scope, "win").into(),
        v8_str(scope, "hostGlobal").into(),
        v8_str(scope, src).into(),
    ];
    let f = fc
        .new_instance(scope, &params)
        .and_then(|o| Local::<v8::Function>::try_from(Local::<v8::Value>::from(o)).ok())?;
    install_hidden_val(scope, global, "__diting_wrapIframeFn", f.into());
    Some(f)
}

fn get_or_create_iframe_globals_installer<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Function>> {
    if let Some(f) = get_prop(scope, global, "__diting_installIframeGlobals")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        return Some(f);
    }
    let fc = get_prop(scope, global, "Function")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
    let src = r#"
        const defProp = Object.defineProperty;
        const hostTpl = hostGlobal.HTMLTemplateElement;
        const hostHtmlEl = hostGlobal.HTMLElement;
        if (hostTpl && hostTpl.prototype && hostHtmlEl && hostHtmlEl.prototype) {
            const childProto = Object.create(hostHtmlEl.prototype);
            const tkeys = Reflect.ownKeys(hostTpl.prototype);
            for (let i = 0; i < tkeys.length; i++) {
                const tk = tkeys[i];
                if (tk === 'constructor') continue;
                const td = Object.getOwnPropertyDescriptor(hostTpl.prototype, tk);
                if (td) { try { defProp(childProto, tk, td); } catch (_) {} }
            }
            const childCtor = function HTMLTemplateElement() {
                throw new TypeError('Illegal constructor');
            };
            try {
                defProp(childCtor, '_isChildRealmCtor', { value: true, writable: false, enumerable: false, configurable: false });
                defProp(childProto, 'constructor', { value: childCtor, writable: true, enumerable: false, configurable: true });
                defProp(childCtor, 'prototype', { value: childProto, writable: false, enumerable: false, configurable: false });
                defProp(win, 'HTMLTemplateElement', { value: childCtor, writable: true, enumerable: false, configurable: true });
            } catch (_) {}
            const doc = win.document;
            if (doc && doc._root && typeof doc._root.querySelectorAll === 'function') {
                const tpls = doc._root.querySelectorAll('template');
                for (let i = 0; i < tpls.length; i++) {
                    try { Object.setPrototypeOf(tpls[i], childProto); } catch (_) {}
                }
            }
        }
        const hostDomEx = hostGlobal.DOMException;
        if (hostDomEx && hostDomEx.prototype) {
            const childDomExProto = Object.create(Object.getPrototypeOf(hostDomEx.prototype));
            const pkeys = Reflect.ownKeys(hostDomEx.prototype);
            for (let i = 0; i < pkeys.length; i++) {
                const pk = pkeys[i];
                if (pk === 'constructor') continue;
                const pd = Object.getOwnPropertyDescriptor(hostDomEx.prototype, pk);
                if (pd) { try { defProp(childDomExProto, pk, pd); } catch (_) {} }
            }
            const childDomExCtor = function DOMException() {
                if (!new.target) {
                    throw new TypeError("Failed to construct 'DOMException': Please use the 'new' operator, this DOM object constructor cannot be called as a function.");
                }
                const inst = Reflect.construct(hostDomEx, arguments);
                const p = new.target === childDomExCtor
                    ? childDomExProto
                    : ((new.target && new.target.prototype) || childDomExProto);
                Object.setPrototypeOf(inst, p);
                return inst;
            };
            const ckeys = Reflect.ownKeys(hostDomEx);
            for (let i = 0; i < ckeys.length; i++) {
                const ck = ckeys[i];
                if (ck === 'prototype' || ck === 'name' || ck === 'length' || ck === 'arguments' || ck === 'caller') continue;
                const cd = Object.getOwnPropertyDescriptor(hostDomEx, ck);
                if (cd) { try { defProp(childDomExCtor, ck, cd); } catch (_) {} }
            }
            try {
                defProp(childDomExCtor, 'length', { value: 0, writable: false, enumerable: false, configurable: true });
                defProp(childDomExCtor, 'name', { value: 'DOMException', writable: false, enumerable: false, configurable: true });
                defProp(childDomExCtor, '_isChildRealmCtor', { value: true, writable: false, enumerable: false, configurable: false });
                defProp(childDomExProto, 'constructor', { value: childDomExCtor, writable: true, enumerable: false, configurable: true });
                defProp(childDomExCtor, 'prototype', { value: childDomExProto, writable: false, enumerable: false, configurable: false });
                defProp(win, 'DOMException', { value: childDomExCtor, writable: true, enumerable: false, configurable: true });
            } catch (_) {}
        }
        for (let i = 0; i < fg.length; i++) {
            const entry = fg[i];
            const k = entry[0];
            if (k in win) continue;
            const d = entry[1];
            if (d && typeof d.value === 'function') {
                const wrapped = wrapFn(d.value, win, hostGlobal);
                try {
                    defProp(win, k, {
                        value: wrapped,
                        writable: !!d.writable,
                        enumerable: !!d.enumerable,
                        configurable: !!d.configurable,
                    });
                } catch (_) {}
            } else if (d) {
                try { defProp(win, k, d); } catch (_) {}
            }
        }
    "#;
    let params: [Local<v8::Value>; 5] = [
        v8_str(scope, "win").into(),
        v8_str(scope, "hostGlobal").into(),
        v8_str(scope, "fg").into(),
        v8_str(scope, "wrapFn").into(),
        v8_str(scope, src).into(),
    ];
    let f = fc
        .new_instance(scope, &params)
        .and_then(|o| Local::<v8::Function>::try_from(Local::<v8::Value>::from(o)).ok())?;
    install_hidden_val(scope, global, "__diting_installIframeGlobals", f.into());
    Some(f)
}

pub(super) fn get_or_create_iframe_scope_proxy<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let wm = match get_prop(scope, global, "__diting_iframeScopeWm")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        Some(m) => m,
        None => {
            let m = new_weak_map(scope, global)?;
            install_hidden_val(scope, global, "__diting_iframeScopeWm", m.into());
            m
        }
    };
    if let Some(existing) =
        wm_get(scope, wm, win.into()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        return Some(existing);
    }
    let factory = match get_prop(scope, global, "__diting_mkIframeScopeProxy")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        Some(f) => f,
        None => {
            let fc = get_prop(scope, global, "Function")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
            let src = r#"
                const objProto = Object.prototype;
                const getOwnDesc = Object.getOwnPropertyDescriptor;
                const proto = Object.getPrototypeOf(win);
                return new Proxy(win, {
                    has(t, k) {
                        const d = getOwnDesc(t, k);
                        if (d && !d.configurable) return true;
                        if (k === 'eval') return false;
                        if (typeof k === 'symbol' || k in objProto) {
                            return d !== undefined;
                        }
                        if (!Reflect.has(t, k)) return false;
                        if (k === 'addEventListener' || k === 'removeEventListener' || k === 'dispatchEvent' || k === 'localStorage' || k === 'sessionStorage') {
                            return true;
                        }
                        return !(k in host) || Reflect.get(t, k, t) !== host[k];
                    },
                    get(t, k) {
                        if (k === 'window' || k === 'self' || k === 'frames' || k === 'globalThis') {
                            return et;
                        }
                        const v = Reflect.get(t, k, t);
                        if (typeof v === 'function' && proto && (k in proto) && !(k in objProto)) {
                            if (k === 'addEventListener' || k === 'removeEventListener' || k === 'dispatchEvent') {
                                return v.bind(et);
                            }
                            return v.bind(t);
                        }
                        return v;
                    },
                    set(t, k, v) {
                        return Reflect.set(t, k, v, t);
                    }
                });
            "#;
            let params: [Local<v8::Value>; 4] = [
                v8_str(scope, "win").into(),
                v8_str(scope, "host").into(),
                v8_str(scope, "et").into(),
                v8_str(scope, src).into(),
            ];
            let f = fc
                .new_instance(scope, &params)
                .and_then(|o| Local::<v8::Function>::try_from(Local::<v8::Value>::from(o)).ok())?;
            install_hidden_val(scope, global, "__diting_mkIframeScopeProxy", f.into());
            f
        }
    };
    let win_et = super::iframe_proxy_d1n::event_target_for_iframe_win(scope, global, win);
    let proxy = factory
        .call(
            scope,
            global.into(),
            &[win.into(), global.into(), win_et.into()],
        )
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    wm_set(scope, wm, win.into(), proxy.into());
    Some(proxy)
}

pub(super) fn eval_code_in_iframe_window<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    w: Local<'_, v8::Object>,
    code: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let helper = match get_prop(scope, global, "__diting_iframeEvalHelper")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        Some(h) => h,
        None => {
            // Compile lazily in the live isolate (never during SnapshotCreator):
            // V8 snapshot-serialized direct-eval functions leave a dangling weak
            // eval_scope_info slot that aborts at runtime.
            let fc = get_prop(scope, global, "Function")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
            let params: [Local<v8::Value>; 13] = [
                v8_str(scope, "window").into(),
                v8_str(scope, "document").into(),
                v8_str(scope, "self").into(),
                v8_str(scope, "location").into(),
                v8_str(scope, "frames").into(),
                v8_str(scope, "parent").into(),
                v8_str(scope, "top").into(),
                v8_str(scope, "frameElement").into(),
                v8_str(scope, "globalThis").into(),
                v8_str(scope, "history").into(),
                v8_str(scope, "__scope").into(),
                v8_str(scope, "code").into(),
                v8_str(scope, "with (__scope) { return eval(code); }").into(),
            ];
            let h = fc
                .new_instance(scope, &params)
                .and_then(|o| Local::<v8::Function>::try_from(Local::<v8::Value>::from(o)).ok())?;
            install_hidden_val(scope, global, "__diting_iframeEvalHelper", h.into());
            h
        }
    };
    let scope_arg: Local<v8::Value> = get_or_create_iframe_scope_proxy(scope, global, w)
        .map(Into::into)
        .unwrap_or_else(|| w.into());
    let d = get_prop(scope, w, "document").unwrap_or_else(|| v8::undefined(scope).into());
    let loc = get_prop(scope, w, "location").unwrap_or_else(|| v8::undefined(scope).into());
    let par = get_prop(scope, w, "parent")
        .filter(|v| v.boolean_value(scope))
        .unwrap_or_else(|| global.into());
    let fe = get_prop(scope, w, "frameElement").unwrap_or_else(|| v8::null(scope).into());
    let hist = get_prop(scope, w, "history")
        .filter(|v| v.boolean_value(scope))
        .or_else(|| get_prop(scope, global, "history"))
        .unwrap_or_else(|| v8::undefined(scope).into());
    let win_view = super::iframe_proxy_d1n::event_target_for_iframe_win(scope, global, w);
    let argv = [
        win_view.into(),
        d,
        win_view.into(),
        loc,
        win_view.into(),
        par,
        global.into(),
        fe,
        win_view.into(),
        hist,
        scope_arg,
        code,
    ];
    helper.call(scope, win_view.into(), &argv)
}

// data: win
unsafe extern "C" fn cb_iframe_win_eval(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let code = args.get(0);
    if !code.is_string() {
        rv.set(code);
        return;
    }
    let Some(w) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    if let Some(res) = eval_code_in_iframe_window(scope, global, w, code) {
        rv.set(res);
    }
}

// data: win — `new iframeWindow.Function(p1, ..., body)` evaluated in the
// iframe window scope so `window`, `document`, `frameElement`, etc. resolve to
// the iframe realm rather than the host realm.
unsafe extern "C" fn cb_iframe_win_function(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(w) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let n = args.length();
    let src = if n <= 0 {
        "(function anonymous(\n) {\n\n})".to_string()
    } else if n == 1 {
        let Some(body) = args.get(0).to_string(scope) else {
            return;
        };
        format!(
            "(function anonymous(\n) {{\n{}\n}})",
            body.to_rust_string_lossy(scope)
        )
    } else {
        let mut params = String::new();
        for i in 0..(n - 1) {
            if i > 0 {
                params.push(',');
            }
            let Some(p) = args.get(i).to_string(scope) else {
                return;
            };
            params.push_str(&p.to_rust_string_lossy(scope));
        }
        let Some(body) = args.get(n - 1).to_string(scope) else {
            return;
        };
        format!(
            "(function anonymous({params}\n) {{\n{}\n}})",
            body.to_rust_string_lossy(scope)
        )
    };
    let code = v8_str(scope, &src);
    if let Some(res) = eval_code_in_iframe_window(scope, global, w, code.into()) {
        if let Ok(fn_obj) = Local::<v8::Object>::try_from(res) {
            super::htmlelem_core_d2::def_own_hidden(
                scope,
                fn_obj,
                "__diting_realmGlobal",
                w.into(),
            );
        }
        rv.set(res);
    }
}

// data: [orig_getter_fn_or_null, is_secure_bool]
unsafe extern "C" fn cb_iframe_win_forced_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(cfg) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let is_sec = cfg
        .get_index(scope, 1)
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false);
    if is_sec {
        if let Some(gf) = cfg
            .get_index(scope, 0)
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            if let Some(r) = gf.call(scope, global.into(), &[]) {
                rv.set(r);
                return;
            }
        }
    }
    rv.set(v8::Integer::new(scope, 0).into());
}

// data: [frame_on_wm, prop_name]
unsafe extern "C" fn cb_iframe_win_on_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Some(cfg) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(wm) = cfg
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        rv.set(v8::null(scope).into());
        return;
    };
    let k = cfg
        .get_index(scope, 1)
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if let Some(m) =
        wm_get(scope, wm, args.this().into()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(v) = get_prop(scope, m, &k) {
            if !v.is_undefined() {
                rv.set(v);
                return;
            }
        }
    }
    rv.set(v8::null(scope).into());
}

unsafe extern "C" fn cb_iframe_win_on_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(cfg) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(wm) = cfg
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let k = cfg
        .get_index(scope, 1)
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let m = match wm_get(scope, wm, args.this().into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        Some(obj) => obj,
        None => {
            let obj = v8::Object::new(scope);
            wm_set(scope, wm, args.this().into(), obj.into());
            obj
        }
    };
    let v = args.get(0);
    let stored: Local<v8::Value> = if v.is_function() || (!v.is_null() && v.is_object()) {
        if v.is_function() {
            crate::native::event_target::stamp_incumbent_on_handler(scope, v);
        }
        v
    } else {
        v8::null(scope).into()
    };
    set_prop(scope, m, &k, stored);
}

// cb_iframe_win_ctor data: [frame_on_wm, eval_helper_fn]
unsafe extern "C" fn cb_iframe_win_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let Some(state) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let frame_on_wm = state
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());

    let doc = args.get(0);
    let url = args.get(1);
    let iframe_el_arg = args.get(2);
    let owner_el: Local<v8::Value> = if iframe_el_arg.boolean_value(scope) {
        iframe_el_arg
    } else if let Ok(dobj) = Local::<v8::Object>::try_from(doc) {
        get_prop(scope, dobj, "_iframeEl")
            .filter(|v| v.boolean_value(scope))
            .unwrap_or_else(|| v8::null(scope).into())
    } else {
        v8::null(scope).into()
    };

    set_prop(scope, this, "document", doc);
    if let Ok(dobj) = Local::<v8::Object>::try_from(doc) {
        set_prop(scope, dobj, "_win", this.into());
    }
    set_prop(scope, this, "_url", url);
    set_prop(scope, this, "self", this.into());
    set_prop(scope, this, "top", global.into());
    let parent_win: Local<v8::Value> = Local::<v8::Object>::try_from(owner_el)
        .ok()
        .and_then(|o| get_prop(scope, o, "_parentWin"))
        .filter(|v| v.boolean_value(scope))
        .unwrap_or_else(|| global.into());
    set_prop(scope, this, "parent", parent_win);
    set_prop(scope, this, "window", this.into());
    set_prop(scope, this, "frames", this.into());
    set_prop(scope, this, "_frameEl", owner_el);
    let is_sb_opaque = Local::<v8::Object>::try_from(owner_el)
        .ok()
        .is_some_and(|o| super::iframe_nav_d1n::is_sandboxed_opaque(scope, o));
    if is_sb_opaque {
        let nl = v8::null(scope);
        set_prop(scope, this, "frameElement", nl.into());
    } else {
        set_prop(scope, this, "frameElement", owner_el);
    }
    let z = v8::Integer::new(scope, 0);
    set_prop(scope, this, "length", z.into());
    let name_val: Local<v8::Value> = Local::<v8::Object>::try_from(owner_el)
        .ok()
        .filter(|o| {
            get_prop(scope, *o, "getAttribute")
                .map(|v| v.is_function())
                .unwrap_or(false)
        })
        .and_then(|o| {
            let nk = v8_str(scope, "name");
            call_method(scope, o, "getAttribute", &[nk.into()])
        })
        .filter(|v| v.boolean_value(scope))
        .unwrap_or_else(|| v8_str(scope, "").into());
    set_prop(scope, this, "name", name_val);
    let fls = v8::Boolean::new(scope, false);
    set_prop(scope, this, "closed", fls.into());

    for k in [
        "navigator",
        "screen",
        "devicePixelRatio",
        "crypto",
        "console",
        "chrome",
    ] {
        if let Some(v) = get_prop(scope, global, k) {
            set_prop(scope, this, k, v);
        }
    }
    if let Some(perf) = super::perf_api_d1n::create_iframe_performance(scope, global)
        .map(Into::into)
        .or_else(|| get_prop(scope, global, "performance"))
    {
        set_prop(scope, this, "performance", perf);
    }

    let obj_ctor =
        get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    if let Some(oc) = obj_ctor {
        for (prop, is_w) in [
            ("innerWidth", true),
            ("innerHeight", false),
            ("outerWidth", true),
            ("outerHeight", false),
        ] {
            let cfg = v8::Array::new(scope, 2);
            cfg.set_index(scope, 0, doc);
            let bw = v8::Boolean::new(scope, is_w);
            cfg.set_index(scope, 1, bw.into());
            if let Some(gf) = make_native_fn(scope, cb_iframe_win_vp, "", 0, Some(cfg.into())) {
                let desc = v8::Object::new(scope);
                let tr = v8::Boolean::new(scope, true);
                set_prop(scope, desc, "get", gf.into());
                set_prop(scope, desc, "configurable", tr.into());
                let pk = v8_str(scope, prop);
                let _ = call_method(
                    scope,
                    oc,
                    "defineProperty",
                    &[this.into(), pk.into(), desc.into()],
                );
            }
        }
    }

    let loc = make_frame_location(scope, global, this, owner_el);
    set_prop(scope, this, "location", loc.into());
    let origin_s = super::iframe_nav_d1n::window_origin(scope, global, Some(this), "null");
    let origin_v = v8_str(scope, &origin_s);
    set_prop(scope, this, "origin", origin_v.into());
    if let Some(cer_ctor) = get_prop(scope, global, "CustomElementRegistry")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        if let Some(fresh_cer) = cer_ctor.new_instance(scope, &[]) {
            set_prop(scope, fresh_cer, "_ownerDoc", doc);
            set_prop(scope, this, "customElements", fresh_cer.into());
            if let Ok(dobj) = Local::<v8::Object>::try_from(doc) {
                set_prop(scope, dobj, "_customElementRegistry", fresh_cer.into());
            }
        }
    }
    super::storage_api::install_window_storage_accessors(scope, global, this);
    let hist = make_frame_history(scope, global, this);
    set_prop(scope, this, "history", hist.into());
    let fnav = super::iframe_nav_api::make_frame_navigation(scope, global, this, hist, owner_el);
    set_prop(scope, this, "navigation", fnav.into());

    if let Some(ef) = make_native_fn(scope, cb_iframe_win_eval, "eval", 1, Some(this.into())) {
        set_prop(scope, this, "eval", ef.into());
    }
    if let Some(ff) = v8::Function::builder_raw(cb_iframe_win_function)
        .length(1)
        .data(this.into())
        .build(scope)
    {
        let fname = v8_str(scope, "Function");
        ff.set_name(fname);
        if let Some(fp) = get_prop(scope, global, "Function")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|f| get_prop(scope, f, "prototype"))
        {
            set_prop(scope, ff.into(), "prototype", fp);
        }
        set_prop(scope, this, "Function", ff.into());
    }

    if let Some(oc) = obj_ctor {
        let wrap_fn = get_or_create_iframe_fn_wrapper(scope, global);
        // Copy snapshot frame globals with per-iframe function/constructor
        // isolation so iframe realm patches (e.g. Symbol.hasInstance on
        // HTMLIFrameElement / Array) never mutate or recurse into host globals.
        if let Some(fg) = get_prop(scope, global, "__diting_frame_globals")
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        {
            if let (Some(installer), Some(wf)) = (
                get_or_create_iframe_globals_installer(scope, global),
                wrap_fn,
            ) {
                let _ = installer.call(
                    scope,
                    global.into(),
                    &[this.into(), global.into(), fg.into(), wf.into()],
                );
            } else {
                for i in 0..fg.length() {
                    if let Some(entry) = fg
                        .get_index(scope, i)
                        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                    {
                        if let (Some(k), Some(d)) =
                            (entry.get_index(scope, 0), entry.get_index(scope, 1))
                        {
                            if !this.has(scope, k).unwrap_or(true) {
                                let _ =
                                    call_method(scope, oc, "defineProperty", &[this.into(), k, d]);
                            }
                        }
                    }
                }
            }
        }

        // Forced own properties
        let own_forced = [
            "isSecureContext",
            "scrollX",
            "scrollY",
            "pageXOffset",
            "pageYOffset",
        ];
        for k in own_forced {
            let ks = v8_str(scope, k);
            if this.has_own_property(scope, ks.into()).unwrap_or(false) {
                continue;
            }
            let Some(d) = call_method(
                scope,
                oc,
                "getOwnPropertyDescriptor",
                &[global.into(), ks.into()],
            )
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()) else {
                continue;
            };
            let vk = v8_str(scope, "value");
            if d.has(scope, vk.into()).unwrap_or(false) {
                v8::tc_scope!(let tc, scope);
                let _ = call_method(
                    tc,
                    oc,
                    "defineProperty",
                    &[this.into(), ks.into(), d.into()],
                );
                if tc.has_caught() {
                    tc.reset();
                }
            } else {
                let is_sec = k == "isSecureContext";
                let cfg = v8::Array::new(scope, 2);
                let orig_g = get_prop(scope, d, "get").unwrap_or_else(|| v8::null(scope).into());
                let bs = v8::Boolean::new(scope, is_sec);
                cfg.set_index(scope, 0, orig_g);
                cfg.set_index(scope, 1, bs.into());
                let gn = format!("get {k}");
                if let Some(gf) =
                    make_native_fn(scope, cb_iframe_win_forced_get, &gn, 0, Some(cfg.into()))
                {
                    let _ = call_global(scope, global, "_markNative", &[gf.into()]);
                    let nd = v8::Object::new(scope);
                    set_prop(scope, nd, "get", gf.into());
                    if let Some(s) = get_prop(scope, d, "set") {
                        set_prop(scope, nd, "set", s);
                    }
                    if let Some(en) = get_prop(scope, d, "enumerable") {
                        set_prop(scope, nd, "enumerable", en);
                    }
                    if let Some(cf) = get_prop(scope, d, "configurable") {
                        set_prop(scope, nd, "configurable", cf);
                    }
                    v8::tc_scope!(let tc, scope);
                    let _ = call_method(
                        tc,
                        oc,
                        "defineProperty",
                        &[this.into(), ks.into(), nd.into()],
                    );
                    if tc.has_caught() {
                        tc.reset();
                    }
                }
            }
        }

        // Census parity with main window's bootstrap own names
        let main_names = get_prop(scope, global, "__diting_frame_own_names")
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            .or_else(|| {
                call_method(scope, oc, "getOwnPropertyNames", &[global.into()])
                    .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            });
        if let Some(names) = main_names {
            for i in 0..names.length() {
                let Some(kv) = names.get_index(scope, i) else {
                    continue;
                };
                let ks = kv.to_rust_string_lossy(scope);
                if ks == "constructor"
                    || ks.starts_with('_')
                    || ks.contains("diting")
                    || ks.contains("Diting")
                {
                    continue;
                }
                let kname: Local<v8::Name> = v8_str(scope, &ks).into();
                if this.has_own_property(scope, kname).unwrap_or(false) {
                    continue;
                }
                let mut desc_opt: Option<Local<v8::Object>> = None;
                let mut cur = this.get_prototype(scope);
                for _ in 0..64 {
                    let Some(pv) = cur else {
                        break;
                    };
                    let Ok(po) = Local::<v8::Object>::try_from(pv) else {
                        break;
                    };
                    if let Some(d) =
                        call_method(scope, oc, "getOwnPropertyDescriptor", &[po.into(), kv])
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        desc_opt = Some(d);
                        break;
                    }
                    cur = po.get_prototype(scope);
                }
                if desc_opt.is_none() {
                    let Some(md) =
                        call_method(scope, oc, "getOwnPropertyDescriptor", &[global.into(), kv])
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    else {
                        continue;
                    };
                    let vk = v8_str(scope, "value");
                    if ks.starts_with("on") && !md.has(scope, vk.into()).unwrap_or(false) {
                        if let Some(wm) = frame_on_wm {
                            let ocfg = v8::Array::new(scope, 2);
                            ocfg.set_index(scope, 0, wm.into());
                            ocfg.set_index(scope, 1, kv);
                            let gn = format!("get {ks}");
                            let sn = format!("set {ks}");
                            if let (Some(gf), Some(sf)) = (
                                make_native_fn(
                                    scope,
                                    cb_iframe_win_on_get,
                                    &gn,
                                    0,
                                    Some(ocfg.into()),
                                ),
                                make_native_fn(
                                    scope,
                                    cb_iframe_win_on_set,
                                    &sn,
                                    1,
                                    Some(ocfg.into()),
                                ),
                            ) {
                                let _ = call_global(scope, global, "_markNative", &[gf.into()]);
                                let _ = call_global(scope, global, "_markNative", &[sf.into()]);
                                let nd = v8::Object::new(scope);
                                set_prop(scope, nd, "get", gf.into());
                                set_prop(scope, nd, "set", sf.into());
                                if let Some(en) = get_prop(scope, md, "enumerable") {
                                    set_prop(scope, nd, "enumerable", en);
                                }
                                if let Some(cf) = get_prop(scope, md, "configurable") {
                                    set_prop(scope, nd, "configurable", cf);
                                }
                                desc_opt = Some(nd);
                            }
                        }
                    } else if let (Some(wf), Some(val)) = (
                        wrap_fn,
                        get_prop(scope, md, "value").filter(|v| v.is_function()),
                    ) {
                        if let Some(wrapped) =
                            wf.call(scope, global.into(), &[val, this.into(), global.into()])
                        {
                            let nd = v8::Object::new(scope);
                            set_prop(scope, nd, "value", wrapped);
                            for attr in ["writable", "enumerable", "configurable"] {
                                if let Some(av) = get_prop(scope, md, attr) {
                                    set_prop(scope, nd, attr, av);
                                }
                            }
                            desc_opt = Some(nd);
                        } else {
                            desc_opt = Some(md);
                        }
                    } else {
                        desc_opt = Some(md);
                    }
                }
                if let Some(d) = desc_opt {
                    v8::tc_scope!(let tc, scope);
                    let _ = call_method(tc, oc, "defineProperty", &[this.into(), kv, d.into()]);
                    if tc.has_caught() {
                        tc.reset();
                    }
                }
            }
        }
    }

    if let (Some(fc), Some(od)) = (
        get_prop(scope, global, "Function").and_then(|v| Local::<v8::Function>::try_from(v).ok()),
        get_prop(scope, global, "__diting_ownerDocs"),
    ) {
        let wrap_doc_ctor = get_prop(scope, global, "__diting_mkIframeDocCtor")
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            .or_else(|| {
                let p_c = v8_str(scope, "C");
                let p_w = v8_str(scope, "w");
                let p_od = v8_str(scope, "od");
                let body = v8_str(
                    scope,
                    "const p = new Proxy(C, { construct(t, a, nt) { const n = Reflect.construct(t, a, nt === p ? t : nt); od.set(n, w.document); return n; } }); return p;",
                );
                let f = fc
                    .new_instance(scope, &[p_c.into(), p_w.into(), p_od.into(), body.into()])
                    .and_then(|o| Local::<v8::Function>::try_from(Local::<v8::Value>::from(o)).ok())?;
                install_hidden_val(scope, global, "__diting_mkIframeDocCtor", f.into());
                Some(f)
            });
        if let Some(wf) = wrap_doc_ctor {
            for cname in ["Text", "Comment"] {
                if let Some(base_c) = get_prop(scope, global, cname) {
                    if let Some(proxied) = wf.call(scope, global.into(), &[base_c, this.into(), od])
                    {
                        set_prop(scope, this, cname, proxied);
                    }
                }
            }
        }
    }

    let _ = call_global(scope, global, "__hideOwn", &[this.into()]);
    rv.set(this.into());
}

fn is_iframe_win_live(scope: &mut v8::PinScope<'_, '_>, win: Local<'_, v8::Object>) -> bool {
    if get_prop(scope, win, "closed").is_some_and(|v| v.boolean_value(scope)) {
        return false;
    }
    let Some(fe) = get_prop(scope, win, "frameElement")
        .filter(|v| v.is_object() && !v.is_null())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return true;
    };
    if get_prop(scope, fe, "isConnected").is_some_and(|v| v.boolean_value(scope)) {
        return true;
    }
    let mut cur = get_prop(scope, fe, "parentNode");
    for _ in 0..512 {
        let Some(cv) = cur.filter(|v| v.is_object() && !v.is_null()) else {
            break;
        };
        let Ok(co) = Local::<v8::Object>::try_from(cv) else {
            break;
        };
        if get_prop(scope, co, "_isIframeDocRoot").is_some_and(|v| v.boolean_value(scope)) {
            return true;
        }
        cur = get_prop(scope, co, "parentNode");
    }
    false
}

unsafe extern "C" fn cb_post_msg_microtask(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(cfg) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let tag = cfg
        .get_index(scope, 0)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    let Some(target_win) = cfg
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    if !is_iframe_win_live(scope, target_win) {
        return;
    }
    let saved = super::iframe_nav_d1n::swap_incumbent_window(scope, global, target_win.into());
    match tag {
        0 => {
            if let Some(ev) = cfg.get_index(scope, 2) {
                let et =
                    super::iframe_proxy_d1n::event_target_for_iframe_win(scope, global, target_win);
                let _ = call_method(scope, et, "dispatchEvent", &[ev]);
            }
        }
        1 => {
            if let Some(cb) = cfg
                .get_index(scope, 2)
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                let argc = args.length().max(0) as usize;
                let mut call_args = Vec::with_capacity(argc);
                for i in 0..argc {
                    call_args.push(args.get(i as i32));
                }
                if let Some(res) = cb.call(scope, target_win.into(), &call_args) {
                    rv.set(res);
                }
            }
        }
        _ => {}
    }
    super::iframe_nav_d1n::restore_incumbent_window(scope, global, saved);
}

fn wrap_iframe_timer_cb<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    win: Local<'_, v8::Object>,
    cb: Local<'s, v8::Value>,
) -> Local<'s, v8::Value> {
    if !cb.is_function() {
        return cb;
    }
    let cfg = v8::Array::new(scope, 3);
    let k1 = v8::Integer::new(scope, 1);
    cfg.set_index(scope, 0, k1.into());
    cfg.set_index(scope, 1, win.into());
    cfg.set_index(scope, 2, cb);
    make_native_fn(scope, cb_post_msg_microtask, "", 0, Some(cfg.into()))
        .map(|f| {
            if let Ok(cbo) = Local::<v8::Object>::try_from(cb) {
                if let Some(rg) =
                    get_prop(scope, cbo, "__diting_realmGlobal").filter(|v| v.is_object())
                {
                    super::htmlelem_core_d2::def_own_hidden(
                        scope,
                        f.into(),
                        "__diting_realmGlobal",
                        rg,
                    );
                }
            }
            f.into()
        })
        .unwrap_or(cb)
}

// _IframeWindow prototype methods:
// 0: postMessage, 1: setTimeout, 2: clearTimeout, 3: setInterval, 4: clearInterval,
// 5: requestAnimationFrame, 6: getComputedStyle, 7: matchMedia, 8: getSelection,
// 9: fetch, 10: close, 11: focus/blur
unsafe extern "C" fn cb_iframe_win_method(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let op = args.data().int32_value(scope).unwrap_or(-1);

    match op {
        0 => {
            // postMessage(data, targetOriginOrOptions, transfer)
            let data = args.get(0);
            let opt_or_origin = args.get(1);
            let Some(t_str) = super::iframe_nav_d1n::parse_target_origin_arg(scope, opt_or_origin)
            else {
                return;
            };
            let transfer_arg = if args.length() >= 3 && !args.get(2).is_undefined() {
                args.get(2)
            } else if opt_or_origin.is_object() && !opt_or_origin.is_null() {
                Local::<v8::Object>::try_from(opt_or_origin)
                    .ok()
                    .and_then(|o| get_prop(scope, o, "transfer"))
                    .unwrap_or_else(|| v8::undefined(scope).into())
            } else {
                v8::undefined(scope).into()
            };
            let (cloned_data, ports_arr) = if !transfer_arg.is_null_or_undefined() {
                let Some(pair) = super::clone_worker_d1h::structured_clone_with_transfer_ports(
                    scope,
                    global,
                    data,
                    Some(transfer_arg),
                    true,
                ) else {
                    return;
                };
                pair
            } else {
                let cloned = super::clone_worker_d1h::structured_clone_value(scope, global, data)
                    .unwrap_or(data);
                (cloned, v8::Array::new(scope, 0))
            };
            if !is_iframe_win_live(scope, this) {
                return;
            }
            let sender_win = super::iframe_nav_d1n::active_incumbent_window(scope, global);
            let sender_origin =
                super::iframe_nav_d1n::window_origin(scope, global, sender_win, "null");
            let target_origin = super::iframe_nav_d1n::window_origin(scope, global, Some(this), "");
            if t_str != "*" {
                if t_str == "/" {
                    if target_origin.is_empty() || target_origin != sender_origin {
                        return;
                    }
                } else {
                    let req_origin = match url::Url::parse(&t_str) {
                        Ok(u) => u.origin().ascii_serialization(),
                        Err(_) => {
                            let msg = format!(
                                "Failed to execute 'postMessage' on 'DOMWindow': Invalid target origin '{t_str}' in a call to 'postMessage'."
                            );
                            let exc = super::convert::new_dom_exception(scope, &msg, "SyntaxError");
                            scope.throw_exception(exc);
                            return;
                        }
                    };
                    if req_origin.is_empty() || req_origin != target_origin {
                        return;
                    }
                }
            }
            if let Some(me_ctor) = get_prop(scope, global, "MessageEvent")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                let init = v8::Object::new(scope);
                let os = v8_str(scope, &sender_origin);
                let src_proxy = super::iframe_nav_d1n::window_proxy_for_receiver(
                    scope,
                    global,
                    sender_win,
                    Some(this),
                );
                set_prop(scope, init, "data", cloned_data);
                set_prop(scope, init, "origin", os.into());
                set_prop(scope, init, "source", src_proxy);
                set_prop(scope, init, "ports", ports_arr.into());
                let mt = v8_str(scope, "message");
                if let Some(ev) = me_ctor.new_instance(scope, &[mt.into(), init.into()]) {
                    let task_cfg = v8::Array::new(scope, 3);
                    let z = v8::Integer::new(scope, 0);
                    task_cfg.set_index(scope, 0, z.into());
                    task_cfg.set_index(scope, 1, this.into());
                    task_cfg.set_index(scope, 2, ev.into());
                    if let Some(cb) =
                        make_native_fn(scope, cb_post_msg_microtask, "", 0, Some(task_cfg.into()))
                    {
                        if let Some(res_p) = v8::PromiseResolver::new(scope) {
                            let p = res_p.get_promise(scope);
                            let u = v8::undefined(scope);
                            let _ = res_p.resolve(scope, u.into());
                            let _ = p.then(scope, cb);
                        }
                    }
                }
            }
        }
        1 | 3 => {
            let fn_name = if op == 1 { "setTimeout" } else { "setInterval" };
            let wrapped = wrap_iframe_timer_cb(scope, this, args.get(0));
            let argc = args.length().max(1) as usize;
            let mut fargs = Vec::with_capacity(argc.max(2));
            fargs.push(wrapped);
            if argc >= 2 {
                for i in 1..argc {
                    fargs.push(args.get(i as i32));
                }
            } else {
                fargs.push(args.get(1));
            }
            if let Some(r) = call_global(scope, global, fn_name, &fargs) {
                rv.set(r);
            }
        }
        2 => {
            let _ = call_global(scope, global, "clearTimeout", &[args.get(0)]);
        }
        4 => {
            let _ = call_global(scope, global, "clearInterval", &[args.get(0)]);
        }
        5 => {
            let wrapped = wrap_iframe_timer_cb(scope, this, args.get(0));
            if let Some(r) = call_global(scope, global, "requestAnimationFrame", &[wrapped]) {
                rv.set(r);
            }
        }
        6 => {
            if let Some(r) = call_global(scope, global, "getComputedStyle", &[args.get(0)]) {
                rv.set(r);
            }
        }
        7 => {
            if let Some(r) =
                super::iframe_registry_d1l::iframe_match_media(scope, global, this, args.get(0))
            {
                rv.set(r);
            }
        }
        8 => {
            if let Some(r) = call_global(scope, global, "getSelection", &[]) {
                rv.set(r);
            }
        }
        9 => {
            let saved = super::iframe_nav_d1n::swap_incumbent_window(scope, global, this.into());
            let r = call_global(scope, global, "fetch", &[args.get(0), args.get(1)]);
            super::iframe_nav_d1n::restore_incumbent_window(scope, global, saved);
            if let Some(r) = r {
                rv.set(r);
            }
        }
        10 => {
            let tr = v8::Boolean::new(scope, true);
            set_prop(scope, this, "closed", tr.into());
        }
        11 => {}
        _ => {}
    }
}

unsafe extern "C" fn cb_aria_qs(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    rv.set(v8::null(scope).into());
}

unsafe extern "C" fn cb_iframe_blank_reset(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if let Some(f) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let nl = v8::null(scope);
        super::htmlelem_core_d2::def_own_hidden(scope, f, "_blankLoadedIn", nl.into());
    }
}

unsafe extern "C" fn cb_iframe_blank_load(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Ok(f) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let parent = get_prop(scope, f, "parentNode").unwrap_or_else(|| v8::undefined(scope).into());
    if let Some(prev) = get_prop(scope, f, "_blankLoadedIn") {
        if prev.strict_equals(parent) {
            return;
        }
    }
    let bk = v8_str(scope, "_blankLoadedIn");
    let _ = call_global(scope, global, "__def", &[f.into(), bk.into(), parent]);
    if let Some(cb) = make_native_fn(scope, cb_iframe_blank_reset, "", 0, Some(f.into())) {
        let _ = call_global(scope, global, "queueMicrotask", &[cb.into()]);
    }
    let caught = {
        v8::tc_scope!(let tc, scope);
        if let Some(ev_ctor) =
            get_prop(tc, global, "Event").and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            let ls = v8_str(tc, "load");
            if let Some(ev) = ev_ctor.new_instance(tc, &[ls.into()]) {
                let _ = call_method(tc, f, "dispatchEvent", &[ev.into()]);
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
        if get_prop(scope, global, "__diting_reportUncaughtError")
            .map(|v| v.is_function())
            .unwrap_or(false)
        {
            let _ = call_global(scope, global, "__diting_reportUncaughtError", &[ex]);
        }
    }
}

pub fn install_iframe_realm(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some((doc_ctor, doc_proto)) = install_iframe_doc_and_xo(scope, global) else {
        return;
    };
    let Some(frame_on_wm) = new_weak_map(scope, global) else {
        return;
    };

    let state = v8::Array::new(scope, 1);
    state.set_index(scope, 0, frame_on_wm.into());
    let slot = alloc_patch_slot(scope, global, state.into());

    if let Some((win_ctor, win_proto)) = build_iface(
        scope,
        global,
        "_IframeWindow",
        3,
        cb_iframe_win_ctor,
        Some(slot),
    ) {
        let wname = v8_str(scope, "_IframeWindow");
        let _ = global.delete(scope, wname.into());

        let methods: [(&str, i32, i32); 13] = [
            ("postMessage", 2, 0),
            ("setTimeout", 2, 1),
            ("clearTimeout", 1, 2),
            ("setInterval", 2, 3),
            ("clearInterval", 1, 4),
            ("requestAnimationFrame", 1, 5),
            ("getComputedStyle", 1, 6),
            ("matchMedia", 1, 7),
            ("getSelection", 0, 8),
            ("fetch", 2, 9),
            ("close", 0, 10),
            ("focus", 0, 11),
            ("blur", 0, 11),
        ];
        for (name, len, op) in methods {
            let dv = v8::Integer::new(scope, op);
            if let Some(f) = make_native_fn(scope, cb_iframe_win_method, name, len, Some(dv.into()))
            {
                let k = v8_str(scope, name);
                let _ = win_proto.define_own_property(
                    scope,
                    k.into(),
                    f.into(),
                    PropertyAttribute::NONE,
                );
            }
        }
        seal_iface(scope, win_ctor, win_proto);

        // Prototype chains: _IframeDocument -> Document, Window -> EventTarget, _IframeWindow -> Window
        if let Some(dp) = get_prop(scope, global, "Document")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|c| get_prop(scope, c, "prototype"))
        {
            let _ = doc_proto.set_prototype(scope, dp);
        }
        if let Some(wp) = get_prop(scope, global, "Window")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|c| get_prop(scope, c, "prototype"))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if let Some(etp) = get_prop(scope, global, "EventTarget")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|c| get_prop(scope, c, "prototype"))
            {
                let _ = wp.set_prototype(scope, etp);
            }
            let _ = win_proto.set_prototype(scope, wp.into());
        }

        install_hidden_val(scope, global, "_IframeDocument", doc_ctor.into());
        install_hidden_val(scope, global, "_IframeWindow", win_ctor.into());
    }

    if let Some(aqs) = make_native_fn(scope, cb_aria_qs, "", 2, None) {
        set_prop(scope, global, "__ariaQuerySelector", aqs.into());
    }
    if let Some(fc) =
        get_prop(scope, global, "Function").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let body = v8_str(scope, "return async function*(root, selector) {};");
        if let Some(maker) = fc
            .new_instance(scope, &[body.into()])
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            if let Some(gen_fn) = maker.call(scope, global.into(), &[]) {
                set_prop(scope, global, "__ariaQuerySelectorAll", gen_fn);
            }
        }
    }

    if let Some(bl) = make_native_fn(scope, cb_iframe_blank_load, "__iframeBlankLoad", 1, None) {
        install_hidden_val(scope, global, "__iframeBlankLoad", bl.into());
    }
    super::iframe_registry_d1l::install_iframe_viewport_overrides(scope, global);
}
