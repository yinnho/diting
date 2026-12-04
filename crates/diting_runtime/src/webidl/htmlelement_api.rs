//! Native Rust implementation of the `HTMLElement` / `Element` / `Document` /
//! `DocumentFragment` / `SVGElement` common-member layer (Phase C3c-4a,
//! replaces `platform/htmlelement.impl.js` + `platform/gen/htmlelement.gen.js`).
//!
//! All snapshot-time callbacks pass ONLY Smi indices into `.data(...)` (never
//! heap JS objects), keeping V8 152 snapshot serialization safe.

use super::convert::{dom_string, fail, throw_dom_exception};
use super::finalize::{obj_helpers, ObjHelpers};
use super::finalize_window::{
    alloc_patch_slot, define_accessor, make_native_fn, read_patch_slot, wm_get, wm_set, RawCb,
};
use super::reflect::install_elem_reflector;
use super::stylemap_api::{install_stylemap_api, stylemap_computed_for, stylemap_for_element};
use super::value_families::{define_method_on, is_instance_of_global, require_args};
use v8::{
    FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, PropertyAttribute, ReturnValue,
};

pub(crate) fn htmlelement_external_refs() -> [RawCb; 8] {
    [
        cb_on_get,
        cb_on_set,
        cb_const_get,
        cb_ht_get,
        cb_ht_set,
        cb_ht_call,
        cb_aria_swallow_get,
        cb_aria_swallow_set,
    ]
}

// ---- Shared prototype helpers (reused by domsmall_api, htmlmedia_api, htmlreflect_api)

pub(crate) fn has_own(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<v8::Object>,
    name: &str,
) -> bool {
    let k = v8::String::new(scope, name).unwrap();
    obj.has_own_property(scope, k.into()) == Some(true)
}

pub(super) fn get_own_desc<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    h: &ObjHelpers<'_>,
    obj: Local<v8::Object>,
    name: &str,
) -> Option<Local<'s, v8::Object>> {
    let k = v8::String::new(scope, name).unwrap();
    let v = h
        .gopd
        .call(scope, h.object.into(), &[obj.into(), k.into()])?;
    Local::<v8::Object>::try_from(v).ok()
}

pub(super) fn reseat_proto(
    scope: &mut v8::PinScope<'_, '_>,
    h: &ObjHelpers<'_>,
    proto: Local<v8::Object>,
    order: &[&str],
) {
    let cfg_k = v8::String::new(scope, "configurable").unwrap();
    for &name in order {
        let Some(d) = get_own_desc(scope, h, proto, name) else {
            continue;
        };
        let is_cfg = d
            .get(scope, cfg_k.into())
            .map(|v| v.boolean_value(scope))
            .unwrap_or(false);
        if is_cfg {
            let k = v8::String::new(scope, name).unwrap();
            let _ = proto.delete(scope, k.into());
            let _ = h
                .def
                .call(scope, h.object.into(), &[proto.into(), k.into(), d.into()]);
        }
    }
}

pub(super) fn install_on_handler(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    h: &ObjHelpers<'_>,
    proto: Local<v8::Object>,
    name: &str,
    fallback: bool,
) {
    if has_own(scope, proto, name) {
        return;
    }
    let pair = v8::Array::new(scope, 2);
    let ns = v8::String::new(scope, name).unwrap();
    let fb = v8::Boolean::new(scope, fallback);
    pair.set_index(scope, 0, ns.into());
    pair.set_index(scope, 1, fb.into());
    let slot = alloc_patch_slot(scope, global, pair.into());
    let gname = format!("get {name}");
    let sname = format!("set {name}");
    let (Some(g), Some(s)) = (
        make_native_fn(scope, cb_on_get, &gname, 0, Some(slot)),
        make_native_fn(scope, cb_on_set, &sname, 1, Some(slot)),
    ) else {
        return;
    };
    let k: Local<Name> = ns.into();
    define_accessor(scope, h, proto, k, Some(g), Some(s), true, true);
}

// ---- on* handler callbacks

unsafe extern "C" fn cb_on_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(pair) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(name_v) = pair.get_index(scope, 0) else {
        return;
    };
    let fallback = pair
        .get_index(scope, 1)
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false);
    let this = args.this();
    let sk = v8::String::new(scope, "__onHandlers").unwrap();
    if let Some(store) = this
        .get(scope, sk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Ok(nk) = Local::<v8::Name>::try_from(name_v) {
            if store.has_own_property(scope, nk) == Some(true) {
                if let Some(val) = store.get(scope, name_v) {
                    ReturnValue::from_function_callback_info(info).set(val);
                    return;
                }
            }
        }
    }
    if fallback {
        let ntk = v8::String::new(scope, "nodeType").unwrap();
        let is_el = this
            .get(scope, ntk.into())
            .and_then(|v| v.int32_value(scope))
            == Some(1);
        if is_el {
            let global = scope.get_current_context().global(scope);
            let rk = v8::String::new(scope, "__diting_resolveInlineHandler").unwrap();
            if let Some(rf) = global
                .get(scope, rk.into())
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                if let Some(res) = rf.call(scope, global.into(), &[this.into(), name_v]) {
                    ReturnValue::from_function_callback_info(info).set(res);
                    return;
                }
            }
        }
    }
    ReturnValue::from_function_callback_info(info).set(v8::null(scope).into());
}

unsafe extern "C" fn cb_on_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(pair) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(name_v) = pair.get_index(scope, 0) else {
        return;
    };
    let raw = args.get(0);
    let val: Local<v8::Value> = if raw.is_function() {
        raw
    } else {
        v8::null(scope).into()
    };
    let this = args.this();
    let sk = v8::String::new(scope, "__onHandlers").unwrap();
    let store = match this
        .get(scope, sk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        Some(s) => s,
        None => {
            let s = v8::Object::new(scope);
            this.set(scope, sk.into(), s.into());
            s
        }
    };
    store.set(scope, name_v, val);
}

// Constant getters: 0=null, 1=0, 2=1
unsafe extern "C" fn cb_const_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let tag = args.data().int32_value(scope).unwrap_or(0);
    let v: Local<v8::Value> = match tag {
        1 => v8::Integer::new(scope, 0).into(),
        2 => v8::Integer::new(scope, 1).into(),
        _ => v8::null(scope).into(),
    };
    ReturnValue::from_function_callback_info(info).set(v);
}

unsafe extern "C" fn cb_aria_swallow_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    v8::callback_scope!(unsafe scope, info);
    ReturnValue::from_function_callback_info(info).set(v8::null(scope).into());
}

unsafe extern "C" fn cb_aria_swallow_set(_info: *const FunctionCallbackInfo) {}

// ---- htctx layout:
//   [0] nonce_slots (WeakMap)
//   [1] part_cache (WeakMap)
//   [2] focus_group_cache (WeakMap)
//   [3] aria_actions (WeakMap)
//   [4] stylemap_sctx (Array)
//   [5] native_matches (Function | undefined)

fn ctx_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    htctx: Local<v8::Array>,
    idx: u32,
) -> Option<Local<'s, v8::Object>> {
    htctx
        .get_index(scope, idx)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

fn call_m<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<v8::Object>,
    name: &str,
    argv: &[Local<v8::Value>],
) -> Option<Local<'s, v8::Value>> {
    let k = v8::String::new(scope, name).unwrap();
    let f = Local::<v8::Function>::try_from(obj.get(scope, k.into())?).ok()?;
    f.call(scope, obj.into(), argv)
}

fn get_attr_opt(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<v8::Object>,
    attr: &str,
) -> Option<Option<String>> {
    let ak = v8::String::new(scope, attr).unwrap();
    let v = call_m(scope, el, "getAttribute", &[ak.into()])?;
    if v.is_null_or_undefined() {
        Some(None)
    } else {
        Some(Some(v.to_rust_string_lossy(scope)))
    }
}

fn set_attr_s(scope: &mut v8::PinScope<'_, '_>, el: Local<v8::Object>, attr: &str, val: &str) {
    let ak = v8::String::new(scope, attr).unwrap();
    let vv = v8::String::new(scope, val).unwrap();
    let _ = call_m(scope, el, "setAttribute", &[ak.into(), vv.into()]);
}

fn remove_attr_s(scope: &mut v8::PinScope<'_, '_>, el: Local<v8::Object>, attr: &str) {
    let ak = v8::String::new(scope, attr).unwrap();
    let _ = call_m(scope, el, "removeAttribute", &[ak.into()]);
}

fn freeze_val<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    val: Local<'s, v8::Value>,
) -> Local<'s, v8::Value> {
    let global = scope.get_current_context().global(scope);
    let ok = v8::String::new(scope, "Object").unwrap();
    let fk = v8::String::new(scope, "freeze").unwrap();
    if let Some(oc) = global
        .get(scope, ok.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(ff) = oc
            .get(scope, fk.into())
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            if let Some(res) = ff.call(scope, oc.into(), &[val]) {
                return res;
            }
        }
    }
    val
}

fn rejected_promise<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    err: Local<v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let resolver = v8::PromiseResolver::new(scope)?;
    resolver.reject(scope, err);
    Some(resolver.get_promise(scope).into())
}

fn new_dom_token_list<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    el: Local<v8::Object>,
    attr: &str,
    empty_supported: bool,
) -> Option<Local<'s, v8::Value>> {
    let global = scope.get_current_context().global(scope);
    let dk = v8::String::new(scope, "DOMTokenList").unwrap();
    let ctor = Local::<v8::Function>::try_from(global.get(scope, dk.into())?).ok()?;
    let ak = v8::String::new(scope, attr).unwrap();
    let obj = if empty_supported {
        let arr = v8::Array::new(scope, 0);
        ctor.new_instance(scope, &[el.into(), ak.into(), arr.into()])?
    } else {
        ctor.new_instance(scope, &[el.into(), ak.into()])?
    };
    Some(obj.into())
}

// ht getter tags:
// 0=translate, 1=spellcheck, 2=autocorrect, 3=ariaActionsElements,
// 4=focusGroup, 5=nonce, 6=contentEditable, 7=isContentEditable,
// 8=outerText, 9=editContext, 10=part, 11=attributeStyleMap
unsafe extern "C" fn cb_ht_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(pair) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let tag = pair
        .get_index(scope, 0)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    let Some(htctx) = pair
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let el = args.this();
    let mut rv = ReturnValue::from_function_callback_info(info);
    match tag {
        0 => {
            let Some(a) = get_attr_opt(scope, el, "translate") else {
                return;
            };
            rv.set(v8::Boolean::new(scope, a.as_deref() != Some("no")).into());
        }
        1 => {
            let Some(a) = get_attr_opt(scope, el, "spellcheck") else {
                return;
            };
            let b = match a.as_deref() {
                Some("true") => true,
                Some("false") => false,
                _ => true,
            };
            rv.set(v8::Boolean::new(scope, b).into());
        }
        2 => {
            let Some(a) = get_attr_opt(scope, el, "autocorrect") else {
                return;
            };
            let b = match a {
                None => true,
                Some(s) => s.to_lowercase() != "off",
            };
            rv.set(v8::Boolean::new(scope, b).into());
        }
        3 => {
            let Some(aa_wm) = ctx_obj(scope, htctx, 3) else {
                return;
            };
            let Some(attr) = get_attr_opt(scope, el, "aria-actions") else {
                return;
            };
            if let Some(s) =
                wm_get(scope, aa_wm, el.into()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let mk = v8::String::new(scope, "mode").unwrap();
                let wk = v8::String::new(scope, "written").unwrap();
                let lk = v8::String::new(scope, "list").unwrap();
                let is_exp = s
                    .get(scope, mk.into())
                    .map(|v| v.to_rust_string_lossy(scope) == "explicit")
                    .unwrap_or(false);
                let written = s.get(scope, wk.into()).and_then(|v| {
                    if v.is_null_or_undefined() {
                        None
                    } else {
                        Some(v.to_rust_string_lossy(scope))
                    }
                });
                if is_exp && attr == written {
                    let list_v = s.get(scope, lk.into());
                    match list_v.and_then(|v| Local::<v8::Array>::try_from(v).ok()) {
                        Some(arr) => {
                            let len = arr.length();
                            let copy = v8::Array::new(scope, len as i32);
                            for i in 0..len {
                                if let Some(it) = arr.get_index(scope, i) {
                                    copy.set_index(scope, i, it);
                                }
                            }
                            let fr = freeze_val(scope, copy.into());
                            rv.set(fr);
                        }
                        None => rv.set(v8::null(scope).into()),
                    }
                    return;
                }
            }
            let Some(attr_str) = attr else {
                rv.set(v8::null(scope).into());
                return;
            };
            let global = scope.get_current_context().global(scope);
            let dk = v8::String::new(scope, "document").unwrap();
            let doc = global
                .get(scope, dk.into())
                .and_then(|v| Local::<v8::Object>::try_from(v).ok());
            let root = call_m(scope, el, "getRootNode", &[])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .or(doc);
            let gebi_k = v8::String::new(scope, "getElementById").unwrap();
            let scope_obj = root
                .filter(|r| {
                    r.get(scope, gebi_k.into())
                        .map(|v| v.is_function())
                        .unwrap_or(false)
                })
                .or(doc);
            let mut hits = Vec::new();
            if let Some(so) = scope_obj {
                if let Some(gebi) = so
                    .get(scope, gebi_k.into())
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                {
                    for id in attr_str.split([' ', '\t', '\n', '\x0c', '\r']) {
                        if id.is_empty() {
                            continue;
                        }
                        let idv = v8::String::new(scope, id).unwrap();
                        if let Some(hit) = gebi.call(scope, so.into(), &[idv.into()]) {
                            if !hit.is_null_or_undefined() {
                                hits.push(hit);
                            }
                        }
                    }
                }
            }
            let out = v8::Array::new(scope, hits.len() as i32);
            for (i, h) in hits.into_iter().enumerate() {
                out.set_index(scope, i as u32, h);
            }
            let fr = freeze_val(scope, out.into());
            rv.set(fr);
        }
        4 => {
            let Some(cache) = ctx_obj(scope, htctx, 2) else {
                return;
            };
            if let Some(p) = wm_get(scope, cache, el.into()) {
                if !p.is_undefined() {
                    rv.set(p);
                    return;
                }
            }
            if let Some(p) = new_dom_token_list(scope, el, "focusgroup", true) {
                wm_set(scope, cache, el.into(), p);
                rv.set(p);
            }
        }
        5 => {
            let Some(wm) = ctx_obj(scope, htctx, 0) else {
                return;
            };
            let v = wm_get(scope, wm, el.into())
                .filter(|v| !v.is_undefined() && !v.is_null())
                .unwrap_or_else(|| v8::String::empty(scope).into());
            rv.set(v);
        }
        6 => {
            let Some(a) = get_attr_opt(scope, el, "contenteditable") else {
                return;
            };
            let out = match a {
                None => "inherit",
                Some(s) => match s.to_lowercase().as_str() {
                    "" | "true" => "true",
                    "false" => "false",
                    "plaintext-only" => "plaintext-only",
                    _ => "inherit",
                },
            };
            rv.set(v8::String::new(scope, out).unwrap().into());
        }
        7 => {
            let Some(a) = get_attr_opt(scope, el, "contenteditable") else {
                return;
            };
            let b = match a {
                None => false,
                Some(s) => matches!(s.to_lowercase().as_str(), "" | "true" | "plaintext-only"),
            };
            rv.set(v8::Boolean::new(scope, b).into());
        }
        8 => {
            let ik = v8::String::new(scope, "innerText").unwrap();
            if let Some(v) = el.get(scope, ik.into()) {
                rv.set(v);
            }
        }
        9 => rv.set(v8::null(scope).into()),
        10 => {
            let Some(cache) = ctx_obj(scope, htctx, 1) else {
                return;
            };
            if let Some(p) = wm_get(scope, cache, el.into()) {
                if !p.is_undefined() {
                    rv.set(p);
                    return;
                }
            }
            if let Some(p) = new_dom_token_list(scope, el, "part", false) {
                wm_set(scope, cache, el.into(), p);
                rv.set(p);
            }
        }
        11 => {
            let Some(sctx) = htctx
                .get_index(scope, 4)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            else {
                return;
            };
            if let Some(m) = stylemap_for_element(scope, sctx, el) {
                rv.set(m);
            }
        }
        _ => {}
    }
}

// ht setter tags:
// 0=translate, 1=spellcheck, 2=autocorrect, 3=ariaActionsElements,
// 4=focusGroup, 5=nonce, 6=contentEditable, 8=outerText, 9=editContext,
// 10=part, 12=classList, 13=outerHTML
unsafe extern "C" fn cb_ht_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(pair) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let tag = pair
        .get_index(scope, 0)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    let Some(htctx) = pair
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let el = args.this();
    let v = args.get(0);
    match tag {
        0 => {
            let b = v.boolean_value(scope);
            set_attr_s(scope, el, "translate", if b { "yes" } else { "no" });
        }
        1 => {
            let b = v.boolean_value(scope);
            set_attr_s(scope, el, "spellcheck", if b { "true" } else { "false" });
        }
        2 => {
            let b = v.boolean_value(scope);
            set_attr_s(scope, el, "autocorrect", if b { "on" } else { "off" });
        }
        3 => {
            let Some(aa_wm) = ctx_obj(scope, htctx, 3) else {
                return;
            };
            let pre = "Failed to set the 'ariaActionsElements' property on 'Element'";
            if v.is_null_or_undefined() {
                let s = v8::Object::new(scope);
                let mk = v8::String::new(scope, "mode").unwrap();
                let lk = v8::String::new(scope, "list").unwrap();
                let wk = v8::String::new(scope, "written").unwrap();
                let mv = v8::String::new(scope, "explicit").unwrap();
                let nv = v8::null(scope);
                s.set(scope, mk.into(), mv.into());
                s.set(scope, lk.into(), nv.into());
                s.set(scope, wk.into(), nv.into());
                wm_set(scope, aa_wm, el.into(), s.into());
                remove_attr_s(scope, el, "aria-actions");
                return;
            }
            if v.is_string() {
                fail(
                    scope,
                    "The provided value cannot be converted to a sequence.",
                    Some(pre),
                );
                return;
            }
            let Ok(obj) = Local::<v8::Object>::try_from(v) else {
                fail(
                    scope,
                    "The provided value cannot be converted to a sequence.",
                    Some(pre),
                );
                return;
            };
            let iter_sym = v8::Symbol::get_iterator(scope);
            let Some(iter_fn) = obj
                .get(scope, iter_sym.into())
                .and_then(|f| Local::<v8::Function>::try_from(f).ok())
            else {
                fail(
                    scope,
                    "The provided value cannot be converted to a sequence.",
                    Some(pre),
                );
                return;
            };
            let Some(iter) = iter_fn
                .call(scope, obj.into(), &[])
                .and_then(|r| Local::<v8::Object>::try_from(r).ok())
            else {
                return;
            };
            let next_k = v8::String::new(scope, "next").unwrap();
            let done_k = v8::String::new(scope, "done").unwrap();
            let val_k = v8::String::new(scope, "value").unwrap();
            let Some(next_fn) = iter
                .get(scope, next_k.into())
                .and_then(|f| Local::<v8::Function>::try_from(f).ok())
            else {
                return;
            };
            let global = scope.get_current_context().global(scope);
            let mut items = Vec::new();
            loop {
                let Some(step) = next_fn
                    .call(scope, iter.into(), &[])
                    .and_then(|r| Local::<v8::Object>::try_from(r).ok())
                else {
                    return;
                };
                if step
                    .get(scope, done_k.into())
                    .map(|d| d.boolean_value(scope))
                    .unwrap_or(true)
                {
                    break;
                }
                let Some(item) = step.get(scope, val_k.into()) else {
                    return;
                };
                if !is_instance_of_global(scope, global, item, "Element") {
                    fail(
                        scope,
                        "The provided value cannot be converted to a sequence.",
                        Some(pre),
                    );
                    return;
                }
                items.push(item);
            }
            let list = v8::Array::new(scope, items.len() as i32);
            for (i, it) in items.into_iter().enumerate() {
                list.set_index(scope, i as u32, it);
            }
            set_attr_s(scope, el, "aria-actions", "");
            let s = v8::Object::new(scope);
            let mk = v8::String::new(scope, "mode").unwrap();
            let lk = v8::String::new(scope, "list").unwrap();
            let wk = v8::String::new(scope, "written").unwrap();
            let mv = v8::String::new(scope, "explicit").unwrap();
            let wv = v8::String::empty(scope);
            s.set(scope, mk.into(), mv.into());
            s.set(scope, lk.into(), list.into());
            s.set(scope, wk.into(), wv.into());
            wm_set(scope, aa_wm, el.into(), s.into());
        }
        4 => {
            let Some(s) = v.to_string(scope) else {
                return;
            };
            let rs = s.to_rust_string_lossy(scope);
            set_attr_s(scope, el, "focusgroup", &rs);
        }
        5 => {
            let Some(wm) = ctx_obj(scope, htctx, 0) else {
                return;
            };
            let Some(s) = dom_string(
                scope,
                v,
                "Failed to set the 'nonce' property on 'HTMLElement'",
            ) else {
                return;
            };
            let sv = v8::String::new(scope, &s).unwrap();
            wm_set(scope, wm, el.into(), sv.into());
        }
        6 => {
            let pre = "Failed to set the 'contentEditable' property on 'HTMLElement'";
            let Some(s) = dom_string(scope, v, pre) else {
                return;
            };
            let low = s.to_lowercase();
            match low.as_str() {
                "true" | "false" | "plaintext-only" => set_attr_s(scope, el, "contenteditable", &low),
                "inherit" => remove_attr_s(scope, el, "contenteditable"),
                _ => throw_dom_exception(
                    scope,
                    &format!("{pre}: The value provided ('{s}') is not one of 'true', 'false', 'plaintext-only', or 'inherit'."),
                    "SyntaxError",
                ),
            }
        }
        8 => {
            let pk = v8::String::new(scope, "parentNode").unwrap();
            let parent = el
                .get(scope, pk.into())
                .and_then(|p| Local::<v8::Object>::try_from(p).ok());
            let Some(parent) = parent else {
                throw_dom_exception(
                    scope,
                    "Failed to set the 'outerText' property on 'HTMLElement': The element has no parent.",
                    "NoModificationAllowedError",
                );
                return;
            };
            let text: Local<v8::Value> = if v.is_undefined() {
                v8::String::new(scope, "undefined").unwrap().into()
            } else if v.is_null() {
                v8::String::empty(scope).into()
            } else {
                let Some(s) = v.to_string(scope) else {
                    return;
                };
                s.into()
            };
            let global = scope.get_current_context().global(scope);
            let dk = v8::String::new(scope, "document").unwrap();
            if let Some(doc) = global
                .get(scope, dk.into())
                .and_then(|d| Local::<v8::Object>::try_from(d).ok())
            {
                if let Some(tn) = call_m(scope, doc, "createTextNode", &[text]) {
                    let _ = call_m(scope, parent, "replaceChild", &[tn, el.into()]);
                }
            }
        }
        9 => {}
        10 => {
            let s = if v.is_null_or_undefined() {
                String::new()
            } else {
                let Some(s) = v.to_string(scope) else {
                    return;
                };
                s.to_rust_string_lossy(scope)
            };
            set_attr_s(scope, el, "part", &s);
        }
        12 => {
            let sv: Local<v8::Value> = if v.is_null_or_undefined() {
                v8::String::empty(scope).into()
            } else {
                let Some(s) = v.to_string(scope) else {
                    return;
                };
                s.into()
            };
            let ck = v8::String::new(scope, "className").unwrap();
            el.set(scope, ck.into(), sv);
        }
        13 => {
            let pk = v8::String::new(scope, "parentNode").unwrap();
            let has_parent = el
                .get(scope, pk.into())
                .map(|p| !p.is_null_or_undefined())
                .unwrap_or(false);
            if !has_parent {
                return;
            }
            let Some(sv) = v.to_string(scope) else {
                return;
            };
            let pos = v8::String::new(scope, "beforebegin").unwrap();
            if call_m(scope, el, "insertAdjacentHTML", &[pos.into(), sv.into()]).is_some() {
                let _ = call_m(scope, el, "remove", &[]);
            }
        }
        _ => {}
    }
}

// ht call tags:
// 0=hasAttributeNS(2), 1=scrollIntoViewIfNeeded(0), 2=webkitMatchesSelector(1),
// 3=computedStyleMap(0), 4=moveBefore(Element,2), 5=moveBefore(Document,2),
// 6=moveBefore(DocumentFragment,2), 7=requestFullscreen(0),
// 8=webkitRequestFullScreen(0), 9=webkitRequestFullscreen(0),
// 10=requestPointerLock(0), 11=ariaNotify(1)
unsafe extern "C" fn cb_ht_call(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(pair) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let tag = pair
        .get_index(scope, 0)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    let Some(htctx) = pair
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let el = args.this();
    let mut rv = ReturnValue::from_function_callback_info(info);
    match tag {
        0 => {
            if !require_args(
                scope,
                args.length(),
                2,
                "Failed to execute 'hasAttributeNS' on 'Element'",
            ) {
                return;
            }
            if let Some(res) = call_m(scope, el, "getAttributeNS", &[args.get(0), args.get(1)]) {
                rv.set(v8::Boolean::new(scope, !res.is_null()).into());
            }
        }
        1 => {
            let _ = call_m(scope, el, "scrollIntoView", &[]);
        }
        2 => {
            if !require_args(
                scope,
                args.length(),
                1,
                "Failed to execute 'webkitMatchesSelector' on 'Element'",
            ) {
                return;
            }
            let res = if let Some(nf) = htctx
                .get_index(scope, 5)
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                nf.call(scope, el.into(), &[args.get(0)])
            } else {
                call_m(scope, el, "matches", &[args.get(0)])
            };
            if let Some(r) = res {
                rv.set(r);
            }
        }
        3 => {
            let Some(sctx) = htctx
                .get_index(scope, 4)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            else {
                return;
            };
            if let Some(m) = stylemap_computed_for(scope, sctx, el) {
                rv.set(m);
            }
        }
        4..=6 => {
            let host = match tag {
                5 => "Document",
                6 => "DocumentFragment",
                _ => "Element",
            };
            let ctx = format!("Failed to execute 'moveBefore' on '{host}'");
            if !require_args(scope, args.length(), 2, &ctx) {
                return;
            }
            let node = args.get(0);
            let ntk = v8::String::new(scope, "nodeType").unwrap();
            let valid_node = Local::<v8::Object>::try_from(node)
                .ok()
                .and_then(|o| o.get(scope, ntk.into()))
                .map(|t| t.is_number())
                .unwrap_or(false);
            if !valid_node {
                fail(scope, "parameter 1 is not of type 'Node'.", Some(&ctx));
                return;
            }
            let node_obj = Local::<v8::Object>::try_from(node).unwrap();
            let pk = v8::String::new(scope, "parentNode").unwrap();
            let node_parent = node_obj.get(scope, pk.into());
            let same_parent = node_parent
                .map(|p| p.strict_equals(el.into()))
                .unwrap_or(false);
            if !same_parent {
                throw_dom_exception(
                    scope,
                    &format!("{ctx}: State-preserving atomic move cannot be performed on nodes participating in an invalid hierarchy."),
                    "HierarchyRequestError",
                );
                return;
            }
            let ref_arg = args.get(1);
            if !ref_arg.is_null_or_undefined() {
                let ref_ok = Local::<v8::Object>::try_from(ref_arg)
                    .ok()
                    .and_then(|o| o.get(scope, pk.into()))
                    .map(|p| p.strict_equals(el.into()))
                    .unwrap_or(false);
                if !ref_ok {
                    throw_dom_exception(
                        scope,
                        &format!("{ctx}: The node before which the new node is to be inserted is not a child of this node."),
                        "NotFoundError",
                    );
                    return;
                }
            }
            let ref_val: Local<v8::Value> = if ref_arg.is_undefined() {
                v8::null(scope).into()
            } else {
                ref_arg
            };
            if let Some(res) = call_m(scope, el, "insertBefore", &[node, ref_val]) {
                rv.set(res);
            }
        }
        7 => {
            let msg = v8::String::new(scope, "Permissions check failed").unwrap();
            let err = v8::Exception::type_error(scope, msg);
            if let Some(p) = rejected_promise(scope, err) {
                rv.set(p);
            }
        }
        8 | 9 => {}
        10 => {
            let global = scope.get_current_context().global(scope);
            let dk = v8::String::new(scope, "DOMException").unwrap();
            if let Some(ctor) = global
                .get(scope, dk.into())
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                let m = v8::String::new(
                    scope,
                    "The root document of this element is not valid for pointer lock.",
                )
                .unwrap();
                let n = v8::String::new(scope, "WrongDocumentError").unwrap();
                if let Some(err) = ctor.new_instance(scope, &[m.into(), n.into()]) {
                    if let Some(p) = rejected_promise(scope, err.into()) {
                        rv.set(p);
                    }
                }
            }
        }
        11 => {
            let _ = require_args(
                scope,
                args.length(),
                1,
                "Failed to execute 'ariaNotify' on 'Element'",
            );
        }
        _ => {}
    }
}

fn new_wm<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let k = v8::String::new(scope, "WeakMap").unwrap();
    let ctor = Local::<v8::Function>::try_from(global.get(scope, k.into())?).ok()?;
    ctor.new_instance(scope, &[])
}

fn get_proto<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<v8::Object>,
    name: &str,
) -> Option<Local<'s, v8::Object>> {
    let k = v8::String::new(scope, name).unwrap();
    let ctor = Local::<v8::Object>::try_from(global.get(scope, k.into())?).ok()?;
    let pk = v8::String::new(scope, "prototype").unwrap();
    Local::<v8::Object>::try_from(ctor.get(scope, pk.into())?).ok()
}

fn tag_slot<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<v8::Object>,
    tag: i32,
    htctx: Local<v8::Array>,
) -> Local<'s, v8::Value> {
    let p = v8::Array::new(scope, 2);
    let tv: Local<v8::Value> = v8::Integer::new(scope, tag).into();
    p.set_index(scope, 0, tv);
    p.set_index(scope, 1, htctx.into());
    alloc_patch_slot(scope, global, p.into())
}

#[rustfmt::skip]
const ON_HT: &[&str] = &[
    "onabort", "onbeforeinput", "onbeforematch", "onbeforetoggle", "onblur", "oncancel",
    "oncanplay", "oncanplaythrough", "onchange", "onclick", "onclose", "oncommand",
    "oncontentvisibilityautostatechange", "oncontextlost", "oncontextmenu", "oncontextrestored",
    "oncuechange", "ondblclick", "ondrag", "ondragend", "ondragenter", "ondragleave",
    "ondragover", "ondragstart", "ondrop", "ondurationchange", "onemptied", "onended", "onerror",
    "onfocus", "onformdata", "oninput", "oninvalid", "onkeydown", "onkeypress", "onkeyup",
    "onload", "onloadeddata", "onloadedmetadata", "onloadstart", "onmousedown", "onmouseenter",
    "onmouseleave", "onmousemove", "onmouseout", "onmouseover", "onmouseup", "onmousewheel",
    "onpause", "onplay", "onplaying", "onprogress", "onratechange", "onreset", "onresize",
    "onscroll", "onscrollend", "onsecuritypolicyviolation", "onseeked", "onseeking", "onselect",
    "onslotchange", "onstalled", "onsubmit", "onsuspend", "ontimeupdate", "ontoggle",
    "onvolumechange", "onwaiting", "onwebkitanimationend", "onwebkitanimationiteration",
    "onwebkitanimationstart", "onwebkittransitionend", "onwheel", "onauxclick",
    "ongotpointercapture", "onlostpointercapture", "onpointerdown", "onpointermove",
    "onpointerup", "onpointercancel", "onpointerover", "onpointerout", "onpointerenter",
    "onpointerleave", "onselectstart", "onselectionchange", "onanimationcancel", "onanimationend",
    "onanimationiteration", "onanimationstart", "ontransitionrun", "ontransitionstart",
    "ontransitionend", "ontransitioncancel", "onbeforexrselect", "oncopy", "oncut", "onpaste",
];

#[rustfmt::skip]
const ON_DOC: &[&str] = &[
    "onabort", "onanimationcancel", "onanimationend", "onanimationiteration", "onanimationstart",
    "onauxclick", "onbeforecopy", "onbeforecut", "onbeforeinput", "onbeforematch",
    "onbeforepaste", "onbeforetoggle", "onbeforexrselect", "onblur", "oncancel", "oncanplay",
    "oncanplaythrough", "onchange", "onclick", "onclose", "oncommand",
    "oncontentvisibilityautostatechange", "oncontextlost", "oncontextmenu", "oncontextrestored",
    "oncopy", "oncuechange", "oncut", "ondblclick", "ondrag", "ondragend", "ondragenter",
    "ondragleave", "ondragover", "ondragstart", "ondrop", "ondurationchange", "onemptied",
    "onended", "onerror", "onfocus", "onformdata", "onfullscreenchange", "onfullscreenerror",
    "ongotpointercapture", "oninput", "oninvalid", "onkeydown", "onkeypress", "onkeyup",
    "onload", "onloadeddata", "onloadedmetadata", "onloadstart", "onlostpointercapture",
    "onmousedown", "onmouseenter", "onmouseleave", "onmousemove", "onmouseout", "onmouseover",
    "onmouseup", "onmousewheel", "onpaste", "onpause", "onplay", "onplaying", "onpointercancel",
    "onpointerdown", "onpointerenter", "onpointerleave", "onpointermove", "onpointerout",
    "onpointerover", "onpointerrawupdate", "onpointerup", "onprogress", "onratechange", "onreset",
    "onresize", "onscroll", "onscrollend", "onscrollsnapchange", "onscrollsnapchanging",
    "onsearch", "onsecuritypolicyviolation", "onseeked", "onseeking", "onselect",
    "onselectionchange", "onselectstart", "onslotchange", "onstalled", "onsubmit", "onsuspend",
    "ontimeupdate", "ontoggle", "ontransitioncancel", "ontransitionend", "ontransitionrun",
    "ontransitionstart", "onvolumechange", "onwaiting", "onwebkitanimationend",
    "onwebkitanimationiteration", "onwebkitanimationstart", "onwebkitfullscreenchange",
    "onwebkitfullscreenerror", "onwebkittransitionend", "onwheel",
];

const SVG_SHARE: &[&str] = &["dataset", "style", "tabIndex", "focus", "blur"];

enum HtSeat<'a> {
    Reflect(&'a str),
    Acc(&'a str, i32),
    Getter(&'a str, i32),
    Move(&'a str),
    On(&'a str),
    Ctor,
}

fn seat_on_ht(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    h: &ObjHelpers<'_>,
    ht: Local<v8::Object>,
    el: Local<v8::Object>,
    name: &str,
) {
    if let Some(d) = get_own_desc(scope, h, el, name) {
        let k = v8::String::new(scope, name).unwrap();
        let _ = h
            .def
            .call(scope, h.object.into(), &[ht.into(), k.into(), d.into()]);
        let _ = el.delete(scope, k.into());
    } else {
        install_on_handler(scope, global, h, ht, name, true);
    }
}

fn seat_relocate(
    scope: &mut v8::PinScope<'_, '_>,
    h: &ObjHelpers<'_>,
    ht: Local<v8::Object>,
    el: Local<v8::Object>,
    svg: Option<Local<v8::Object>>,
    name: &str,
) -> bool {
    let Some(d) = get_own_desc(scope, h, el, name) else {
        return false;
    };
    let k = v8::String::new(scope, name).unwrap();
    let _ = h
        .def
        .call(scope, h.object.into(), &[ht.into(), k.into(), d.into()]);
    if let Some(svg_p) = svg {
        if SVG_SHARE.contains(&name) && !has_own(scope, svg_p, name) {
            let _ = h
                .def
                .call(scope, h.object.into(), &[svg_p.into(), k.into(), d.into()]);
        }
    }
    let _ = el.delete(scope, k.into());
    true
}

/// Install `StylePropertyMap*` and the `HTMLElement`/`Element`/`Document`/
/// `DocumentFragment`/`SVGElement` common-member layer.
pub fn install_htmlelement_api(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(sctx) = install_stylemap_api(scope, global) else {
        return;
    };
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };
    let (Some(ht), Some(el), Some(doc)) = (
        get_proto(scope, global, "HTMLElement"),
        get_proto(scope, global, "Element"),
        get_proto(scope, global, "Document"),
    ) else {
        return;
    };
    let frag = get_proto(scope, global, "DocumentFragment");
    let svg = get_proto(scope, global, "SVGElement");

    let (Some(wm_nonce), Some(wm_part), Some(wm_fg), Some(wm_aa)) = (
        new_wm(scope, global),
        new_wm(scope, global),
        new_wm(scope, global),
        new_wm(scope, global),
    ) else {
        return;
    };
    let htctx = v8::Array::new(scope, 6);
    htctx.set_index(scope, 0, wm_nonce.into());
    htctx.set_index(scope, 1, wm_part.into());
    htctx.set_index(scope, 2, wm_fg.into());
    htctx.set_index(scope, 3, wm_aa.into());
    htctx.set_index(scope, 4, sctx.into());
    let mk = v8::String::new(scope, "matches").unwrap();
    let nat_m = el
        .get(scope, mk.into())
        .unwrap_or_else(|| v8::undefined(scope).into());
    htctx.set_index(scope, 5, nat_m);

    // ---- HTMLElement.prototype in Chrome own order (HT.order)
    let mut seq: Vec<HtSeat<'_>> = vec![
        HtSeat::Reflect("title"),
        HtSeat::Reflect("lang"),
        HtSeat::Acc("translate", 0),
        HtSeat::Reflect("dir"),
        HtSeat::Reflect("hidden"),
        HtSeat::Reflect("inert"),
        HtSeat::Reflect("accessKey"),
        HtSeat::Reflect("draggable"),
        HtSeat::Acc("spellcheck", 1),
        HtSeat::Reflect("autocapitalize"),
        HtSeat::Acc("editContext", 9),
        HtSeat::Acc("contentEditable", 6),
        HtSeat::Reflect("enterKeyHint"),
        HtSeat::Getter("isContentEditable", 7),
        HtSeat::Reflect("inputMode"),
        HtSeat::Reflect("virtualKeyboardPolicy"),
        HtSeat::Move("offsetParent"),
        HtSeat::Move("offsetTop"),
        HtSeat::Move("offsetLeft"),
        HtSeat::Move("offsetWidth"),
        HtSeat::Move("offsetHeight"),
        HtSeat::Move("popover"),
        HtSeat::Move("innerText"),
        HtSeat::Acc("outerText", 8),
        HtSeat::Reflect("writingSuggestions"),
    ];
    for &on in ON_HT {
        seq.push(HtSeat::On(on));
    }
    seq.extend([
        HtSeat::Move("dataset"),
        HtSeat::Acc("nonce", 5),
        HtSeat::Reflect("autofocus"),
        HtSeat::Move("tabIndex"),
        HtSeat::Move("style"),
        HtSeat::Getter("attributeStyleMap", 11),
        HtSeat::Move("attachInternals"),
        HtSeat::Move("blur"),
        HtSeat::Move("click"),
        HtSeat::Move("focus"),
        HtSeat::Move("hidePopover"),
        HtSeat::Move("showPopover"),
        HtSeat::Move("togglePopover"),
        HtSeat::Acc("autocorrect", 2),
        HtSeat::On("onscrollsnapchange"),
        HtSeat::On("onscrollsnapchanging"),
        HtSeat::Acc("focusGroup", 4),
        HtSeat::Reflect("focusGroupStart"),
        HtSeat::Ctor,
        HtSeat::On("onpointerrawupdate"),
    ]);

    let ht_ctor_k = v8::String::new(scope, "HTMLElement").unwrap();
    let ht_ctor_v = global.get(scope, ht_ctor_k.into());
    for item in seq {
        match item {
            HtSeat::On(n) => seat_on_ht(scope, global, &h, ht, el, n),
            HtSeat::Move(n) => {
                seat_relocate(scope, &h, ht, el, svg, n);
            }
            HtSeat::Reflect(n) => {
                if !seat_relocate(scope, &h, ht, el, svg, n) && !has_own(scope, ht, n) {
                    install_elem_reflector(scope, &h, ht, "HTMLElement", n);
                }
            }
            HtSeat::Acc(n, tag) => {
                if !seat_relocate(scope, &h, ht, el, svg, n) && !has_own(scope, ht, n) {
                    let slot = tag_slot(scope, global, tag, htctx);
                    let g = make_native_fn(scope, cb_ht_get, &format!("get {n}"), 0, Some(slot));
                    let s = make_native_fn(scope, cb_ht_set, &format!("set {n}"), 1, Some(slot));
                    let k: Local<Name> = v8::String::new(scope, n).unwrap().into();
                    define_accessor(scope, &h, ht, k, g, s, true, true);
                }
            }
            HtSeat::Getter(n, tag) => {
                if !seat_relocate(scope, &h, ht, el, svg, n) && !has_own(scope, ht, n) {
                    let slot = tag_slot(scope, global, tag, htctx);
                    let g = make_native_fn(scope, cb_ht_get, &format!("get {n}"), 0, Some(slot));
                    let k: Local<Name> = v8::String::new(scope, n).unwrap().into();
                    define_accessor(scope, &h, ht, k, g, None, true, true);
                }
            }
            HtSeat::Ctor => {
                if let Some(cv) = ht_ctor_v {
                    let ck = v8::String::new(scope, "constructor").unwrap();
                    let _ = ht.delete(scope, ck.into());
                    let _ =
                        ht.define_own_property(scope, ck.into(), cv, PropertyAttribute::DONT_ENUM);
                }
            }
        }
    }

    // ---- arity alignment for relocated natives
    let lk = v8::String::new(scope, "length").unwrap();
    let vk = v8::String::new(scope, "value").unwrap();
    for name in [
        "attachInternals",
        "blur",
        "click",
        "focus",
        "showPopover",
        "togglePopover",
    ] {
        if let Some(d) = get_own_desc(scope, &h, ht, name) {
            if let Some(f) = d
                .get(scope, vk.into())
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                let cur = f.get(scope, lk.into()).and_then(|v| v.int32_value(scope));
                if cur != Some(0) {
                    let zv: Local<v8::Value> = v8::Integer::new(scope, 0).into();
                    let _ = f.define_own_property(
                        scope,
                        lk.into(),
                        zv,
                        PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
                    );
                }
            }
        }
    }

    // ---- Element.prototype additions
    let add_const = |sc: &mut v8::PinScope<'_, '_>, name: &str, ctag: i32| {
        if !has_own(sc, el, name) {
            let d: Local<v8::Value> = v8::Integer::new(sc, ctag).into();
            let g = make_native_fn(sc, cb_const_get, &format!("get {name}"), 0, Some(d));
            let k: Local<Name> = v8::String::new(sc, name).unwrap().into();
            define_accessor(sc, &h, el, k, g, None, true, true);
        }
    };
    add_const(scope, "prefix", 0);
    if !has_own(scope, el, "part") {
        let slot = tag_slot(scope, global, 10, htctx);
        let g = make_native_fn(scope, cb_ht_get, "get part", 0, Some(slot));
        let s = make_native_fn(scope, cb_ht_set, "set part", 1, Some(slot));
        let k: Local<Name> = v8::String::new(scope, "part").unwrap().into();
        define_accessor(scope, &h, el, k, g, s, true, true);
    }
    add_const(scope, "assignedSlot", 0);
    add_const(scope, "clientTop", 1);
    add_const(scope, "clientLeft", 1);
    for on in ["onbeforecopy", "onbeforecut", "onbeforepaste", "onsearch"] {
        install_on_handler(scope, global, &h, el, on, false);
    }
    if !has_own(scope, el, "elementTiming") {
        install_elem_reflector(scope, &h, el, "Element", "elementTiming");
    }
    for on in [
        "onfullscreenchange",
        "onfullscreenerror",
        "onwebkitfullscreenchange",
        "onwebkitfullscreenerror",
    ] {
        install_on_handler(scope, global, &h, el, on, false);
    }
    for (name, len, tag) in [
        ("computedStyleMap", 0, 3),
        ("hasAttributeNS", 2, 0),
        ("moveBefore", 2, 4),
        ("requestFullscreen", 0, 7),
        ("requestPointerLock", 0, 10),
        ("scrollIntoViewIfNeeded", 0, 1),
        ("webkitMatchesSelector", 1, 2),
        ("webkitRequestFullScreen", 0, 8),
        ("webkitRequestFullscreen", 0, 9),
    ] {
        if !has_own(scope, el, name) {
            let slot = tag_slot(scope, global, tag, htctx);
            define_method_on(scope, el, name, len, cb_ht_call, Some(slot));
        }
    }
    add_const(scope, "currentCSSZoom", 2);
    if !has_own(scope, el, "ariaActionsElements") {
        let slot = tag_slot(scope, global, 3, htctx);
        let g = make_native_fn(scope, cb_ht_get, "get ariaActionsElements", 0, Some(slot));
        let s = make_native_fn(scope, cb_ht_set, "set ariaActionsElements", 1, Some(slot));
        let k: Local<Name> = v8::String::new(scope, "ariaActionsElements")
            .unwrap()
            .into();
        define_accessor(scope, &h, el, k, g, s, true, true);
    }
    for name in [
        "ariaActiveDescendantElement",
        "ariaControlsElements",
        "ariaDescribedByElements",
        "ariaDetailsElements",
        "ariaErrorMessageElements",
        "ariaFlowToElements",
        "ariaLabelledByElements",
    ] {
        if !has_own(scope, el, name) {
            let g = make_native_fn(scope, cb_aria_swallow_get, &format!("get {name}"), 0, None);
            let s = make_native_fn(scope, cb_aria_swallow_set, &format!("set {name}"), 1, None);
            let k: Local<Name> = v8::String::new(scope, name).unwrap().into();
            define_accessor(scope, &h, el, k, g, s, true, true);
        }
    }
    if !has_own(scope, el, "ariaNotify") {
        let slot = tag_slot(scope, global, 11, htctx);
        define_method_on(scope, el, "ariaNotify", 1, cb_ht_call, Some(slot));
    }

    // ---- moveBefore on Document and DocumentFragment
    if !has_own(scope, doc, "moveBefore") {
        let slot = tag_slot(scope, global, 5, htctx);
        define_method_on(scope, doc, "moveBefore", 2, cb_ht_call, Some(slot));
    }
    if let Some(frag_p) = frag {
        if !has_own(scope, frag_p, "moveBefore") {
            let slot = tag_slot(scope, global, 6, htctx);
            define_method_on(scope, frag_p, "moveBefore", 2, cb_ht_call, Some(slot));
        }
    }

    // ---- uprw: classList & outerHTML
    let gk = v8::String::new(scope, "get").unwrap();
    let sk = v8::String::new(scope, "set").unwrap();
    for (name, tag) in [("classList", 12), ("outerHTML", 13)] {
        if let Some(d) = get_own_desc(scope, &h, el, name) {
            let has_val = d.has_own_property(scope, vk.into()) == Some(true);
            let get_f = d
                .get(scope, gk.into())
                .and_then(|v| Local::<v8::Function>::try_from(v).ok());
            let has_set = d
                .get(scope, sk.into())
                .map(|v| !v.is_undefined())
                .unwrap_or(false);
            if !has_val && !has_set {
                if let Some(gf) = get_f {
                    let slot = tag_slot(scope, global, tag, htctx);
                    let sf =
                        make_native_fn(scope, cb_ht_set, &format!("set {name}"), 1, Some(slot));
                    let k: Local<Name> = v8::String::new(scope, name).unwrap().into();
                    define_accessor(scope, &h, el, k, Some(gf), sf, true, true);
                }
            }
        }
    }

    // ---- remove extra on* handlers Chrome 157 owns on no level
    for name in [
        "ondragexit",
        "onfocusin",
        "onfocusout",
        "ontouchcancel",
        "ontouchend",
        "ontouchmove",
        "ontouchstart",
    ] {
        let k = v8::String::new(scope, name).unwrap();
        if el.has_own_property(scope, k.into()) == Some(true) {
            let _ = el.delete(scope, k.into());
        }
        if doc.has_own_property(scope, k.into()) == Some(true) {
            let _ = doc.delete(scope, k.into());
        }
    }

    // ---- Document.prototype: all 110 on* (no inline fallback)
    for &on in ON_DOC {
        install_on_handler(scope, global, &h, doc, on, false);
    }

    // ---- SVGElement.prototype: 102 on* (with inline fallback) + nonce
    if let Some(svg_p) = svg {
        for &on in ON_HT {
            install_on_handler(scope, global, &h, svg_p, on, true);
        }
        for on in [
            "onscrollsnapchange",
            "onscrollsnapchanging",
            "onpointerrawupdate",
        ] {
            install_on_handler(scope, global, &h, svg_p, on, true);
        }
        if !has_own(scope, svg_p, "nonce") {
            let slot = tag_slot(scope, global, 5, htctx);
            let g = make_native_fn(scope, cb_ht_get, "get nonce", 0, Some(slot));
            let s = make_native_fn(scope, cb_ht_set, "set nonce", 1, Some(slot));
            let k: Local<Name> = v8::String::new(scope, "nonce").unwrap().into();
            define_accessor(scope, &h, svg_p, k, g, s, true, true);
        }
    }
}
