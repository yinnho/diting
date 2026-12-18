//! Native WebIDL `custom_elements` implementation (Phase D1n-1).
//! Replaces `crates/diting_js/js/custom_elements.js`.
//!
//! Covers:
//! - `CustomElementRegistry` (`define`, `get`, `getName`, `whenDefined`, `upgrade`, `initialize`,
//!   `_defineInner`, `_upgradeElement`) and `globalThis.customElements`
//! - Dynamic upgrade/disconnect walks (`__upgradeCustomElementsIn`, `__disconnectMovedElements`,
//!   `__disconnectCustomElementsIn`)
//! - Rust-keyed CE state bridge (`_ceUpgraded`, `_ceSetUpgraded`, `__diting_ceBind`,
//!   `__ceUpgradeTarget` live accessor)
//! - `Document`/`Element`/`ShadowRoot.prototype.customElementRegistry` getter
//! - Scoped-registry wraps on `Document.prototype.{createElement,createElementNS}` and
//!   `Element.prototype.attachShadow`

use super::blob_form_d1e::{call_global, get_prop, set_prop, v8_str};
use super::convert::{new_dom_exception, throw_dom_exception, throw_type_error};
use super::dom_shims_d1c::install_hidden_val;
use super::finalize_window::{make_native_fn, RawCb};
use super::value_families::{build_iface, seal_iface};
use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::custom_elements_core_d1n::{
    alloc_slot, call_method, ce_bind, ce_get, ce_get_binding, ce_name_registered, ce_option,
    ce_registry_id, ce_set, ce_set_upgraded, ce_upgrade_from, custom_registry_map,
    fire_disconnected, get_state, is_constructor_ce, is_instance_of, is_valid_ce_name, mk_fn,
    pack_data, unpack_op, unpack_slot, upgrade_element, ST_BINDS_EVER, ST_ORIG_CREATE, ST_ORIG_NS,
    ST_ORIG_SHADOW, ST_REG_OBJECTS, ST_UPGRADE_TARGET,
};

pub(crate) fn custom_elements_d1n_external_refs() -> [RawCb; 7] {
    [
        cb_cer_ctor,
        cb_cer_method,
        cb_ce_helper,
        cb_ce_target_acc,
        cb_ce_reg_getter,
        cb_doc_wrap,
        cb_when_defined_exec,
    ]
}

unsafe extern "C" fn cb_cer_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let Some(map_ctor) =
        get_prop(scope, global, "Map").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    if let (Some(m1), Some(m2), Some(m3)) = (
        map_ctor.new_instance(scope, &[]),
        map_ctor.new_instance(scope, &[]),
        map_ctor.new_instance(scope, &[]),
    ) {
        let f = v8::Boolean::new(scope, false);
        set_prop(scope, this, "_registry", m1.into());
        set_prop(scope, this, "_byCtor", m2.into());
        set_prop(scope, this, "_whenDefinedResolvers", m3.into());
        set_prop(scope, this, "_defining", f.into());
    }
    let _ = call_global(scope, global, "__hideOwn", &[this.into()]);
    rv.set(this.into());
}

// CustomElementRegistry.prototype methods:
// 0: define(name, cls, opts)
// 1: _defineInner(name, cls, opts)
// 2: _upgradeElement(el, cls)
// 3: get(name)
// 4: getName(cls)
// 5: whenDefined(name)
// 6: upgrade(root)
// 7: initialize(root)
unsafe extern "C" fn cb_cer_method(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let slot = unpack_slot(packed);
    let op = unpack_op(packed);
    let global = scope.get_current_context().global(scope);
    let this = args.this();

    match op {
        0 => {
            let name_v = args.get(0);
            let cls = args.get(1);
            let opts = args.get(2);
            if !is_constructor_ce(scope, global, cls) {
                throw_type_error(
                    scope,
                    "Failed to execute 'define' on 'CustomElementRegistry': parameter 2 is not a constructor.",
                );
                return;
            }
            let name = name_v.to_rust_string_lossy(scope);
            if !name_v.is_string() || !is_valid_ce_name(&name) {
                throw_dom_exception(
                    scope,
                    &format!(
                        "Failed to execute 'define' on 'CustomElementRegistry': \"{name}\" is not a valid custom element name"
                    ),
                    "SyntaxError",
                );
                return;
            }
            if get_prop(scope, this, "_defining")
                .map(|v| v.boolean_value(scope))
                .unwrap_or(false)
            {
                throw_dom_exception(
                    scope,
                    "Failed to execute 'define' on 'CustomElementRegistry': operation is not supported while a definition is in progress",
                    "NotSupportedError",
                );
                return;
            }
            let Some(reg) = get_prop(scope, this, "_registry")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                return;
            };
            let Some(by_ctor) = get_prop(scope, this, "_byCtor")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                return;
            };
            if call_method(scope, reg, "has", &[name_v])
                .map(|v| v.boolean_value(scope))
                .unwrap_or(false)
            {
                throw_dom_exception(
                    scope,
                    &format!(
                        "Failed to execute 'define' on 'CustomElementRegistry': the name \"{name}\" has already been used with this registry"
                    ),
                    "NotSupportedError",
                );
                return;
            }
            if call_method(scope, by_ctor, "has", &[cls])
                .map(|v| v.boolean_value(scope))
                .unwrap_or(false)
            {
                throw_dom_exception(
                    scope,
                    "Failed to execute 'define' on 'CustomElementRegistry': the constructor has already been used with this registry",
                    "NotSupportedError",
                );
                return;
            }
            let t = v8::Boolean::new(scope, true);
            let f = v8::Boolean::new(scope, false);
            set_prop(scope, this, "_defining", t.into());
            let mut obs_vec = Vec::new();
            let caught_exc = if get_prop(scope, global, "__diting_ceCapture")
                .map(|v| v.is_function())
                .unwrap_or(false)
            {
                v8::tc_scope!(let tc, scope);
                match call_global(tc, global, "__diting_ceCapture", &[cls]) {
                    Some(arr_v) if !tc.has_caught() => {
                        if let Ok(arr) = Local::<v8::Array>::try_from(arr_v) {
                            for i in 0..arr.length() {
                                if let Some(v) = arr.get_index(tc, i) {
                                    obs_vec.push(v.to_rust_string_lossy(tc));
                                }
                            }
                        }
                        None
                    }
                    _ => {
                        let ex = tc.exception().unwrap_or_else(|| v8::undefined(tc).into());
                        tc.reset();
                        Some(ex)
                    }
                }
            } else {
                None
            };
            if let Some(ex) = caught_exc {
                set_prop(scope, this, "_defining", f.into());
                scope.throw_exception(ex);
                return;
            }
            let inner_exc = {
                v8::tc_scope!(let tc, scope);
                let rid = ce_registry_id(tc, global, slot, this);
                let cmd = v8_str(tc, "ce_define_observed");
                let rv_id = v8::Number::new(tc, rid as f64);
                let payload = v8_str(tc, &format!("{name}\0{}", obs_vec.join("\0")));
                let _ = call_global(
                    tc,
                    global,
                    "_dom",
                    &[cmd.into(), rv_id.into(), payload.into()],
                );
                let _ = call_method(tc, by_ctor, "set", &[cls, name_v]);
                let bt = v8::Boolean::new(tc, true);
                super::htmlelem_core_d2::def_own_hidden(tc, global, "__diting_ceEver", bt.into());
                let _ = call_method(tc, this, "_defineInner", &[name_v, cls, opts]);
                if tc.has_caught() {
                    let ex = tc.exception();
                    tc.reset();
                    ex
                } else {
                    None
                }
            };
            set_prop(scope, this, "_defining", f.into());
            if let Some(ex) = inner_exc {
                scope.throw_exception(ex);
            }
        }
        1 => {
            let name_v = args.get(0);
            let want_name = name_v.to_rust_string_lossy(scope);
            let cls = args.get(1);
            if let Some(reg) = get_prop(scope, this, "_registry")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let _ = call_method(scope, reg, "set", &[name_v, cls]);
            }
            {
                v8::tc_scope!(let tc, scope);
                let scan_root_nid = get_prop(tc, this, "_ownerDoc")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .and_then(|od| get_prop(tc, od, "_root"))
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .and_then(|r| get_prop(tc, r, "_nid"))
                    .or_else(|| {
                        get_prop(tc, global, "document")
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                            .and_then(|doc| get_prop(tc, doc, "_nid"))
                    });
                if let Some(doc_nid) = scan_root_nid {
                    let cmd = v8_str(tc, "shadow_including_elements");
                    if let Some(nids_arr) =
                        call_global(tc, global, "_domParse", &[cmd.into(), doc_nid, name_v])
                            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                    {
                        for i in 0..nids_arr.length() {
                            let Some(nv) = nids_arr.get_index(tc, i) else {
                                continue;
                            };
                            let Some(el) = call_global(tc, global, "_wrapEl", &[nv])
                                .filter(|v| !v.is_null_or_undefined() && v.boolean_value(tc))
                                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                            else {
                                continue;
                            };
                            let ns_ok = get_prop(tc, el, "namespaceURI")
                                .map(|v| {
                                    v.to_rust_string_lossy(tc) == "http://www.w3.org/1999/xhtml"
                                })
                                .unwrap_or(false);
                            if !ns_ok {
                                continue;
                            }
                            let ln_ok = get_prop(tc, el, "localName")
                                .map(|v| v.to_rust_string_lossy(tc) == want_name)
                                .unwrap_or(false);
                            if !ln_ok {
                                continue;
                            }
                            let reg_ok = get_prop(tc, el, "customElementRegistry")
                                .map(|v| v.strict_equals(this.into()))
                                .unwrap_or(true);
                            if reg_ok {
                                let _ = call_method(tc, this, "_upgradeElement", &[el.into(), cls]);
                            }
                        }
                    }
                }
                if tc.has_caught() {
                    tc.reset();
                }
            }
            if let Some(wdr) = get_prop(scope, this, "_whenDefinedResolvers")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if let Some(list_v) = call_method(scope, wdr, "get", &[name_v]) {
                    if let Ok(list) = Local::<v8::Array>::try_from(list_v) {
                        for i in 0..list.length() {
                            if let Some(rfn) = list
                                .get_index(scope, i)
                                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                            {
                                let _ = rfn.call(scope, global.into(), &[cls]);
                            }
                        }
                        let _ = call_method(scope, wdr, "delete", &[name_v]);
                    }
                }
            }
        }
        2 => {
            if let Ok(el) = Local::<v8::Object>::try_from(args.get(0)) {
                upgrade_element(scope, global, slot, this, el, args.get(1));
            }
        }
        3 => {
            if let Some(reg) = get_prop(scope, this, "_registry")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if let Some(v) = call_method(scope, reg, "get", &[args.get(0)]) {
                    rv.set(v);
                }
            }
        }
        4 => {
            let cls = args.get(0);
            if !is_constructor_ce(scope, global, cls) {
                throw_type_error(
                    scope,
                    "Failed to execute 'getName' on 'CustomElementRegistry': parameter 1 is not a constructor.",
                );
                return;
            }
            if let Some(bc) =
                get_prop(scope, this, "_byCtor").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let has = call_method(scope, bc, "has", &[cls])
                    .map(|v| v.boolean_value(scope))
                    .unwrap_or(false);
                if has {
                    if let Some(v) = call_method(scope, bc, "get", &[cls]) {
                        rv.set(v);
                        return;
                    }
                }
            }
            rv.set(v8::null(scope).into());
        }
        5 => {
            let name_v = args.get(0);
            let name = name_v.to_rust_string_lossy(scope);
            let Some(pc) = get_prop(scope, global, "Promise")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                return;
            };
            if !name_v.is_string() || !is_valid_ce_name(&name) {
                let err = new_dom_exception(
                    scope,
                    &format!(
                        "Failed to execute 'whenDefined' on 'CustomElementRegistry': \"{name}\" is not a valid custom element name"
                    ),
                    "SyntaxError",
                );
                if let Some(p) = call_method(scope, pc, "reject", &[err]) {
                    rv.set(p);
                }
                return;
            }
            if let Some(reg) = get_prop(scope, this, "_registry")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if let Some(cls) = call_method(scope, reg, "get", &[name_v]) {
                    if cls.boolean_value(scope) {
                        if let Some(p) = call_method(scope, pc, "resolve", &[cls]) {
                            rv.set(p);
                        }
                        return;
                    }
                }
            }
            let ctx = v8::Array::new(scope, 2);
            ctx.set_index(scope, 0, this.into());
            ctx.set_index(scope, 1, name_v);
            if let Some(exec) = make_native_fn(scope, cb_when_defined_exec, "", 1, Some(ctx.into()))
            {
                if let Ok(pfn) = Local::<v8::Function>::try_from(Local::<v8::Value>::from(pc)) {
                    if let Some(p) = pfn.new_instance(scope, &[exec.into()]) {
                        rv.set(p.into());
                    }
                }
            }
        }
        6 => {
            let root_v = args.get(0);
            let root_obj = Local::<v8::Object>::try_from(root_v)
                .ok()
                .filter(|o| get_prop(scope, *o, "nodeType").is_some_and(|v| v.is_number()));
            let Some(root) = root_obj else {
                throw_type_error(
                    scope,
                    "Failed to execute 'upgrade' on 'CustomElementRegistry': parameter 1 is not of type 'Node'.",
                );
                return;
            };
            let Some(reg) = get_prop(scope, this, "_registry")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                return;
            };
            let Some(root_nid) = get_prop(scope, root, "_nid").filter(|v| v.is_number()) else {
                return;
            };
            let cmd = v8_str(scope, "shadow_including_elements");
            let star = v8_str(scope, "*");
            let Some(nids_arr) = call_global(
                scope,
                global,
                "_domParse",
                &[cmd.into(), root_nid, star.into()],
            )
            .and_then(|v| Local::<v8::Array>::try_from(v).ok()) else {
                return;
            };
            for i in 0..nids_arr.length() {
                let Some(nv) = nids_arr.get_index(scope, i) else {
                    continue;
                };
                let Some(el) = call_global(scope, global, "_wrapEl", &[nv])
                    .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                else {
                    continue;
                };
                let ns_ok = get_prop(scope, el, "namespaceURI")
                    .map(|v| v.to_rust_string_lossy(scope) == "http://www.w3.org/1999/xhtml")
                    .unwrap_or(false);
                if !ns_ok {
                    continue;
                }
                let Some(ln_v) = get_prop(scope, el, "localName").filter(|v| v.is_string()) else {
                    continue;
                };
                let Some(cls) = call_method(scope, reg, "get", &[ln_v])
                    .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
                else {
                    continue;
                };
                let reg_ok = get_prop(scope, el, "customElementRegistry")
                    .map(|v| v.strict_equals(this.into()))
                    .unwrap_or(true);
                if reg_ok {
                    let _ = call_method(scope, this, "_upgradeElement", &[el.into(), cls]);
                }
            }
        }
        7 => {
            let root_v = args.get(0);
            let valid = Local::<v8::Object>::try_from(root_v)
                .ok()
                .and_then(|o| get_prop(scope, o, "nodeType"))
                .map(|v| v.is_number())
                .unwrap_or(false);
            if !valid {
                throw_type_error(
                    scope,
                    "Failed to execute 'initialize' on 'CustomElementRegistry': parameter 1 is not of type 'Node'.",
                );
                return;
            }
            let root = Local::<v8::Object>::try_from(root_v).unwrap();
            let fill_one = |sc: &mut v8::PinScope<'_, '_>, node: Local<v8::Object>| {
                let nt = get_prop(sc, node, "nodeType")
                    .and_then(|v| v.int32_value(sc))
                    .unwrap_or(0);
                let is_doc = nt == 9;
                let is_shadow = is_instance_of(sc, global, node.into(), "ShadowRoot");
                let is_el = nt == 1;
                if is_doc || is_shadow || is_el {
                    let nid =
                        get_prop(sc, node, "_nid").unwrap_or_else(|| v8::undefined(sc).into());
                    let cmd = v8_str(sc, "ce_bind_query");
                    let cur = call_global(sc, global, "_dom", &[cmd.into(), nid])
                        .and_then(|v| v.number_value(sc))
                        .unwrap_or(-1.0) as i64;
                    if cur == 0 {
                        ce_bind(sc, global, slot, node.into(), this.into());
                        if is_el {
                            let ln = get_prop(sc, node, "localName")
                                .map(|v| v.to_rust_string_lossy(sc))
                                .unwrap_or_default();
                            ce_upgrade_from(sc, global, node, this.into(), &ln);
                        }
                    }
                }
            };
            fill_one(scope, root);
            if get_prop(scope, root, "querySelectorAll")
                .map(|v| v.is_function())
                .unwrap_or(false)
            {
                let star = v8_str(scope, "*");
                if let Some(list_v) = call_method(scope, root, "querySelectorAll", &[star.into()]) {
                    if let Ok(list) = Local::<v8::Object>::try_from(list_v) {
                        let len = get_prop(scope, list, "length")
                            .and_then(|v| v.uint32_value(scope))
                            .unwrap_or(0);
                        for i in 0..len {
                            if let Some(el) = list
                                .get_index(scope, i)
                                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                            {
                                fill_one(scope, el);
                            }
                        }
                    }
                }
            }
        }
        _ => {}
    }
}

unsafe extern "C" fn cb_when_defined_exec(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let (Some(reg_obj), Some(name_v)) = (
        ctx.get_index(scope, 0)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        ctx.get_index(scope, 1),
    ) else {
        return;
    };
    let Some(wdr) = get_prop(scope, reg_obj, "_whenDefinedResolvers")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let list = call_method(scope, wdr, "get", &[name_v])
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        .unwrap_or_else(|| v8::Array::new(scope, 0));
    let len = list.length();
    list.set_index(scope, len, args.get(0));
    let _ = call_method(scope, wdr, "set", &[name_v, list.into()]);
}

// Exported global helpers:
// 0: __upgradeCustomElementsIn(root, includeRoot, scan)
// 1: __disconnectMovedElements(scan)
// 2: __disconnectCustomElementsIn(root, scanOk)
// 3: __diting_ceBind(node, reg)
// 4: _ceSetUpgraded(el, reg)
// 5: _ceUpgraded(el)
unsafe extern "C" fn cb_ce_helper(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let slot = unpack_slot(packed);
    let op = unpack_op(packed);
    let global = scope.get_current_context().global(scope);

    match op {
        0 => {
            let Some(reg) = custom_registry_map(scope, global) else {
                return;
            };
            let Ok(root) = Local::<v8::Object>::try_from(args.get(0)) else {
                return;
            };
            let include_root = args.get(1).boolean_value(scope);
            let scan_v = args.get(2);
            let ce_obj = get_prop(scope, global, "customElements")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok());

            let scan_reactions = Local::<v8::Object>::try_from(scan_v)
                .ok()
                .and_then(|s| get_prop(scope, s, "ce"))
                .and_then(|v| Local::<v8::Array>::try_from(v).ok());
            if let Some(reactions) = scan_reactions {
                let root_nid = get_prop(scope, root, "_nid")
                    .and_then(|v| v.number_value(scope))
                    .unwrap_or(-1.0) as i64;
                for i in 0..reactions.length() {
                    let Some(r) = reactions.get_index(scope, i) else {
                        continue;
                    };
                    let (nid, kind) = if let Ok(ra) = Local::<v8::Array>::try_from(r) {
                        let n = ra
                            .get_index(scope, 0)
                            .and_then(|v| v.number_value(scope))
                            .unwrap_or(0.0) as i64;
                        let k = ra
                            .get_index(scope, 1)
                            .filter(|v| v.is_string())
                            .map(|v| v.to_rust_string_lossy(scope));
                        (n, k)
                    } else {
                        (r.number_value(scope).unwrap_or(0.0) as i64, None)
                    };
                    if !include_root && nid == root_nid {
                        continue;
                    }
                    let nv = v8::Number::new(scope, nid as f64);
                    let Some(el) = call_global(scope, global, "_wrapEl", &[nv.into()])
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    else {
                        continue;
                    };
                    let Some(ln) = get_prop(scope, el, "localName") else {
                        continue;
                    };
                    let Some(cls) = call_method(scope, reg, "get", &[ln]) else {
                        continue;
                    };
                    if !cls.boolean_value(scope) {
                        continue;
                    }
                    let (up, conn) = ce_get(scope, global, nid);
                    if !up && kind.as_deref() != Some("c") {
                        if let Some(ce) = ce_obj {
                            let _ = call_method(scope, ce, "_upgradeElement", &[el.into(), cls]);
                        }
                    } else if up
                        && !conn
                        && get_prop(scope, el, "isConnected")
                            .map(|v| v.boolean_value(scope))
                            .unwrap_or(false)
                    {
                        ce_set(scope, global, nid, true, true, None);
                        if get_prop(scope, el, "connectedCallback")
                            .map(|v| v.is_function())
                            .unwrap_or(false)
                        {
                            v8::tc_scope!(let tc, scope);
                            let _ = call_method(tc, el, "connectedCallback", &[]);
                            if tc.has_caught() {
                                tc.reset();
                            }
                        }
                    }
                }
                return;
            }

            if let Some(root_nid_v) = get_prop(scope, root, "_nid").filter(|v| v.is_number()) {
                let root_nid = root_nid_v.number_value(scope).unwrap_or(-1.0) as i64;
                let cmd = v8_str(scope, "shadow_including_elements");
                let star = v8_str(scope, "*");
                if let Some(nids_arr) = call_global(
                    scope,
                    global,
                    "_domParse",
                    &[cmd.into(), root_nid_v, star.into()],
                )
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                {
                    for i in 0..nids_arr.length() {
                        let Some(nv) = nids_arr.get_index(scope, i) else {
                            continue;
                        };
                        let nid = nv.number_value(scope).unwrap_or(0.0) as i64;
                        if !include_root && nid == root_nid {
                            continue;
                        }
                        let Some(el) = call_global(scope, global, "_wrapEl", &[nv])
                            .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        else {
                            continue;
                        };
                        let Some(ln) = get_prop(scope, el, "localName") else {
                            continue;
                        };
                        let Some(cls) = call_method(scope, reg, "get", &[ln]) else {
                            continue;
                        };
                        if !cls.boolean_value(scope) {
                            continue;
                        }
                        let (up, conn) = ce_get(scope, global, nid);
                        if !up {
                            if let Some(ce) = ce_obj {
                                let _ =
                                    call_method(scope, ce, "_upgradeElement", &[el.into(), cls]);
                            }
                        } else if !conn
                            && get_prop(scope, el, "isConnected")
                                .map(|v| v.boolean_value(scope))
                                .unwrap_or(false)
                        {
                            ce_set(scope, global, nid, true, true, None);
                            if get_prop(scope, el, "connectedCallback")
                                .map(|v| v.is_function())
                                .unwrap_or(false)
                            {
                                v8::tc_scope!(let tc, scope);
                                let _ = call_method(tc, el, "connectedCallback", &[]);
                                if tc.has_caught() {
                                    tc.reset();
                                }
                            }
                        }
                    }
                    return;
                }
            }

            let mut queue: Vec<Local<v8::Object>> = Vec::new();
            if include_root {
                queue.push(root);
            } else {
                let nt = get_prop(scope, root, "nodeType")
                    .and_then(|v| v.int32_value(scope))
                    .unwrap_or(0);
                if nt == 1 || nt == 11 {
                    if let Some(kids) = get_prop(scope, root, "childNodes")
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        let len = get_prop(scope, kids, "length")
                            .and_then(|v| v.uint32_value(scope))
                            .unwrap_or(0);
                        for i in 0..len {
                            if let Some(k) = kids
                                .get_index(scope, i)
                                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                            {
                                queue.push(k);
                            }
                        }
                    }
                }
            }
            let mut idx = 0;
            while idx < queue.len() {
                let el = queue[idx];
                idx += 1;
                if let Some(kids) = get_prop(scope, el, "childNodes")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let len = get_prop(scope, kids, "length")
                        .and_then(|v| v.uint32_value(scope))
                        .unwrap_or(0);
                    for j in 0..len {
                        if let Some(k) = kids
                            .get_index(scope, j)
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        {
                            queue.push(k);
                        }
                    }
                }
                let nt = get_prop(scope, el, "nodeType")
                    .and_then(|v| v.int32_value(scope))
                    .unwrap_or(0);
                if nt != 1 {
                    continue;
                }
                let Some(ln) = get_prop(scope, el, "localName") else {
                    continue;
                };
                let Some(cls) = call_method(scope, reg, "get", &[ln]) else {
                    continue;
                };
                if !cls.boolean_value(scope) {
                    continue;
                }
                let nid = get_prop(scope, el, "_nid")
                    .and_then(|v| v.number_value(scope))
                    .unwrap_or(0.0) as i64;
                let (up, conn) = ce_get(scope, global, nid);
                if !up {
                    if let Some(ce) = ce_obj {
                        let _ = call_method(scope, ce, "_upgradeElement", &[el.into(), cls]);
                    }
                } else if !conn
                    && get_prop(scope, el, "isConnected")
                        .map(|v| v.boolean_value(scope))
                        .unwrap_or(false)
                {
                    ce_set(scope, global, nid, true, true, None);
                    if get_prop(scope, el, "connectedCallback")
                        .map(|v| v.is_function())
                        .unwrap_or(false)
                    {
                        v8::tc_scope!(let tc, scope);
                        let _ = call_method(tc, el, "connectedCallback", &[]);
                        if tc.has_caught() {
                            tc.reset();
                        }
                    }
                }
            }
        }
        1 => {
            let Ok(scan) = Local::<v8::Object>::try_from(args.get(0)) else {
                return;
            };
            if !get_prop(scope, scan, "mc")
                .map(|v| v.boolean_value(scope))
                .unwrap_or(false)
            {
                return;
            }
            let reactions = get_prop(scope, scan, "dce")
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                .or_else(|| {
                    get_prop(scope, scan, "e").and_then(|v| Local::<v8::Array>::try_from(v).ok())
                });
            let Some(reactions) = reactions else {
                return;
            };
            if custom_registry_map(scope, global).is_none() {
                return;
            }
            for i in 0..reactions.length() {
                let Some(r) = reactions.get_index(scope, i) else {
                    continue;
                };
                let nid = if let Ok(ra) = Local::<v8::Array>::try_from(r) {
                    ra.get_index(scope, 0)
                        .and_then(|v| v.number_value(scope))
                        .unwrap_or(0.0)
                } else {
                    r.number_value(scope).unwrap_or(0.0)
                };
                let nv = v8::Number::new(scope, nid);
                if let Some(el) = call_global(scope, global, "_wrapEl", &[nv.into()])
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    if ce_name_registered(scope, global, el) {
                        fire_disconnected(scope, global, el);
                    }
                }
            }
        }
        2 => {
            if custom_registry_map(scope, global).is_none() {
                return;
            }
            let Ok(root) = Local::<v8::Object>::try_from(args.get(0)) else {
                return;
            };
            let scan_reactions = Local::<v8::Object>::try_from(args.get(1))
                .ok()
                .and_then(|s| get_prop(scope, s, "ce"))
                .and_then(|v| Local::<v8::Array>::try_from(v).ok());
            if let Some(reactions) = scan_reactions {
                for i in 0..reactions.length() {
                    let Some(r) = reactions.get_index(scope, i) else {
                        continue;
                    };
                    let nid = if let Ok(ra) = Local::<v8::Array>::try_from(r) {
                        ra.get_index(scope, 0)
                            .and_then(|v| v.number_value(scope))
                            .unwrap_or(0.0)
                    } else {
                        r.number_value(scope).unwrap_or(0.0)
                    };
                    let nv = v8::Number::new(scope, nid);
                    if let Some(el) = call_global(scope, global, "_wrapEl", &[nv.into()])
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        let nt = get_prop(scope, el, "nodeType")
                            .and_then(|v| v.int32_value(scope))
                            .unwrap_or(0);
                        if nt == 1 && ce_name_registered(scope, global, el) {
                            fire_disconnected(scope, global, el);
                        }
                    }
                }
                return;
            }
            let mut queue = vec![root];
            let mut idx = 0;
            while idx < queue.len() {
                let el = queue[idx];
                idx += 1;
                if let Some(kids) = get_prop(scope, el, "childNodes")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let len = get_prop(scope, kids, "length")
                        .and_then(|v| v.uint32_value(scope))
                        .unwrap_or(0);
                    for j in 0..len {
                        if let Some(k) = kids
                            .get_index(scope, j)
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        {
                            queue.push(k);
                        }
                    }
                }
                let nt = get_prop(scope, el, "nodeType")
                    .and_then(|v| v.int32_value(scope))
                    .unwrap_or(0);
                if nt == 1 && ce_name_registered(scope, global, el) {
                    fire_disconnected(scope, global, el);
                }
            }
        }
        3 => ce_bind(scope, global, slot, args.get(0), args.get(1)),
        4 => {
            if let Ok(el) = Local::<v8::Object>::try_from(args.get(0)) {
                let reg = Local::<v8::Object>::try_from(args.get(1)).ok();
                ce_set_upgraded(scope, global, slot, el, reg);
            }
        }
        5 => {
            let up = Local::<v8::Object>::try_from(args.get(0))
                .ok()
                .and_then(|el| get_prop(scope, el, "_nid"))
                .and_then(|v| v.number_value(scope))
                .map(|n| ce_get(scope, global, n as i64).0)
                .unwrap_or(false);
            rv.set(v8::Boolean::new(scope, up).into());
        }
        _ => {}
    }
}

unsafe extern "C" fn cb_ce_target_acc(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let slot = unpack_slot(packed);
    let op = unpack_op(packed);
    let Some(st) = get_state(scope, slot) else {
        return;
    };
    if op == 0 {
        if let Some(v) = st.get_index(scope, ST_UPGRADE_TARGET) {
            rv.set(v);
        }
    } else {
        st.set_index(scope, ST_UPGRADE_TARGET, args.get(0));
    }
}

unsafe extern "C" fn cb_ce_reg_getter(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let slot = args.data().int32_value(scope).unwrap_or(0);
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    let v = ce_get_binding(scope, global, slot, this.into());
    rv.set(v);
}

#[inline]
fn maybe_has_hyphen(scope: &mut v8::PinScope<'_, '_>, val: Local<'_, v8::Value>) -> bool {
    if let Ok(s) = Local::<v8::String>::try_from(val) {
        let len = s.length();
        if len < 3 {
            return false;
        }
        if len <= 32 && s.contains_only_onebyte() {
            let mut buf = [0u8; 32];
            s.write_one_byte_v2(scope, 0, &mut buf[..len], v8::WriteFlags::empty());
            return buf[..len].contains(&b'-');
        }
    }
    true
}

// Document / Element scoped-registry wrappers:
// 0: Document.prototype.createElement(t, options)
// 1: Document.prototype.createElementNS(ns, t, options)
// 2: Element.prototype.attachShadow(opts)
unsafe extern "C" fn cb_doc_wrap(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let slot = unpack_slot(packed);
    let op = unpack_op(packed);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let Some(st) = get_state(scope, slot) else {
        return;
    };

    match op {
        0 => {
            if !super::finalize_ladders::check_min_args(
                scope,
                args.length(),
                1,
                "Document",
                "createElement",
            ) {
                return;
            }
            let t = args.get(0);
            let options = args.get(1);
            let chosen = if options.is_undefined() {
                None
            } else {
                let Some(c) = ce_option(
                    scope,
                    global,
                    options,
                    "createElement",
                    "Document",
                    "ElementCreationOptions",
                ) else {
                    return;
                };
                c
            };
            let Some(orig) = st
                .get_index(scope, ST_ORIG_CREATE)
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            else {
                return;
            };
            let Some(el_v) = orig.call(scope, this.into(), &[t]) else {
                return;
            };
            let binds_ever = st
                .get_index(scope, ST_BINDS_EVER)
                .is_some_and(|v| v.boolean_value(scope));
            if options.is_undefined() && !binds_ever && !maybe_has_hyphen(scope, t) {
                rv.set(el_v);
                return;
            }
            let inherited =
                chosen.unwrap_or_else(|| ce_get_binding(scope, global, slot, this.into()));
            let win_ce = get_prop(scope, global, "customElements")
                .unwrap_or_else(|| v8::undefined(scope).into());
            if chosen.is_some() || !inherited.same_value(win_ce) {
                ce_bind(scope, global, slot, el_v, inherited);
            }
            if inherited.boolean_value(scope) {
                if let Ok(el) = Local::<v8::Object>::try_from(el_v) {
                    let ts = t.to_rust_string_lossy(scope);
                    ce_upgrade_from(scope, global, el, inherited, &ts);
                }
            }
            rv.set(el_v);
        }
        1 => {
            if !super::finalize_ladders::check_min_args(
                scope,
                args.length(),
                2,
                "Document",
                "createElementNS",
            ) {
                return;
            }
            let ns = args.get(0);
            let t = args.get(1);
            let options = args.get(2);
            let chosen = if options.is_undefined() {
                None
            } else {
                let Some(c) = ce_option(
                    scope,
                    global,
                    options,
                    "createElementNS",
                    "Document",
                    "ElementCreationOptions",
                ) else {
                    return;
                };
                c
            };
            let Some(orig) = st
                .get_index(scope, ST_ORIG_NS)
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            else {
                return;
            };
            let Some(el_v) = orig.call(scope, this.into(), &[ns, t]) else {
                return;
            };
            let binds_ever = st
                .get_index(scope, ST_BINDS_EVER)
                .is_some_and(|v| v.boolean_value(scope));
            if options.is_undefined() && !binds_ever && !maybe_has_hyphen(scope, t) {
                rv.set(el_v);
                return;
            }
            let inherited =
                chosen.unwrap_or_else(|| ce_get_binding(scope, global, slot, this.into()));
            let win_ce = get_prop(scope, global, "customElements")
                .unwrap_or_else(|| v8::undefined(scope).into());
            if chosen.is_some() || !inherited.same_value(win_ce) {
                ce_bind(scope, global, slot, el_v, inherited);
            }
            let ns_s = if ns.is_null_or_undefined() {
                String::new()
            } else {
                ns.to_rust_string_lossy(scope)
            };
            if inherited.boolean_value(scope) && ns_s == "http://www.w3.org/1999/xhtml" {
                if let Ok(el) = Local::<v8::Object>::try_from(el_v) {
                    let ts = t.to_rust_string_lossy(scope);
                    ce_upgrade_from(scope, global, el, inherited, &ts);
                }
            }
            rv.set(el_v);
        }
        2 => {
            if !super::finalize_ladders::check_min_args(
                scope,
                args.length(),
                1,
                "Element",
                "attachShadow",
            ) {
                return;
            }
            let opts = args.get(0);
            let Some(chosen) = ce_option(
                scope,
                global,
                opts,
                "attachShadow",
                "Element",
                "ShadowRootInit",
            ) else {
                return;
            };
            let Some(orig) = st
                .get_index(scope, ST_ORIG_SHADOW)
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            else {
                return;
            };
            let Some(sr_v) = orig.call(scope, this.into(), &[opts]) else {
                return;
            };
            if let Some(reg) = chosen {
                ce_bind(scope, global, slot, sr_v, reg);
            }
            rv.set(sr_v);
        }
        _ => {}
    }
}

pub fn install_custom_elements(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let st = v8::Array::new(scope, 6);
    let null_v = v8::null(scope);
    let false_v = v8::Boolean::new(scope, false);
    st.set_index(scope, ST_UPGRADE_TARGET, null_v.into());
    if let Some(mc) =
        get_prop(scope, global, "Map").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        if let Some(m) = mc.new_instance(scope, &[]) {
            st.set_index(scope, ST_REG_OBJECTS, m.into());
        }
    }
    st.set_index(scope, ST_BINDS_EVER, false_v.into());
    let slot = alloc_slot(scope, global, st.into());

    // 1. CustomElementRegistry class + singleton
    if let Some((cer_ctor_obj, proto)) =
        build_iface(scope, global, "CustomElementRegistry", 0, cb_cer_ctor, None)
    {
        let methods: &[(&str, i32, i32, bool)] = &[
            ("define", 2, 0, false),
            ("_defineInner", 3, 1, false),
            ("_upgradeElement", 2, 2, false),
            ("get", 1, 3, false),
            ("getName", 1, 4, false),
            ("whenDefined", 1, 5, false),
            ("upgrade", 1, 6, false),
            ("initialize", 1, 7, true),
        ];
        for &(name, arity, op, enum_flag) in methods {
            let f = mk_fn(scope, cb_cer_method, name, arity, pack_data(slot, op));
            let k = v8_str(scope, name);
            let mut desc = v8::PropertyDescriptor::new_from_value_writable(f.into(), true);
            desc.set_configurable(true);
            desc.set_enumerable(enum_flag);
            let _ = proto.define_property(scope, k.into(), &desc);
        }
        seal_iface(scope, cer_ctor_obj, proto);
        if let Ok(cer_ctor) = Local::<v8::Function>::try_from(cer_ctor_obj) {
            if let Some(inst) = cer_ctor.new_instance(scope, &[]) {
                set_prop(scope, global, "customElements", inst.into());
            }
        }
    }

    // 2. customElementRegistry getter on Document, Element, ShadowRoot
    let reg_get = mk_fn(
        scope,
        cb_ce_reg_getter,
        "get customElementRegistry",
        0,
        slot,
    );
    let _ = call_global(scope, global, "__diting_markNative", &[reg_get.into()]);
    let rk = v8_str(scope, "customElementRegistry");
    for cls in ["Document", "Element", "ShadowRoot"] {
        if let Some(proto) = get_prop(scope, global, cls)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|c| get_prop(scope, c, "prototype"))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if !proto.has_own_property(scope, rk.into()).unwrap_or(false) {
                let mut desc = v8::PropertyDescriptor::new_from_get_set(
                    reg_get.into(),
                    v8::undefined(scope).into(),
                );
                desc.set_enumerable(true);
                desc.set_configurable(true);
                let _ = proto.define_property(scope, rk.into(), &desc);
            }
        }
    }

    // 3. Wrap Document.prototype.{createElement, createElementNS} & Element.prototype.attachShadow
    if let Some(doc_proto) = get_prop(scope, global, "Document")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(orig) = get_prop(scope, doc_proto, "createElement") {
            st.set_index(scope, ST_ORIG_CREATE, orig);
            let f = mk_fn(scope, cb_doc_wrap, "createElement", 1, pack_data(slot, 0));
            set_prop(scope, doc_proto, "createElement", f.into());
            let _ = call_global(scope, global, "__diting_markNative", &[f.into()]);
            super::finalize_ladders::mark_self_arity(
                scope,
                f,
                "Document",
                "createElement",
                1,
                false,
            );
        }
        if let Some(orig) = get_prop(scope, doc_proto, "createElementNS") {
            st.set_index(scope, ST_ORIG_NS, orig);
            let f = mk_fn(scope, cb_doc_wrap, "createElementNS", 2, pack_data(slot, 1));
            set_prop(scope, doc_proto, "createElementNS", f.into());
            let _ = call_global(scope, global, "__diting_markNative", &[f.into()]);
            super::finalize_ladders::mark_self_arity(
                scope,
                f,
                "Document",
                "createElementNS",
                2,
                false,
            );
        }
    }
    if let Some(el_proto) = get_prop(scope, global, "Element")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(orig) = get_prop(scope, el_proto, "attachShadow") {
            st.set_index(scope, ST_ORIG_SHADOW, orig);
            let f = mk_fn(scope, cb_doc_wrap, "attachShadow", 1, pack_data(slot, 2));
            set_prop(scope, el_proto, "attachShadow", f.into());
            let _ = call_global(scope, global, "__diting_markNative", &[f.into()]);
            super::finalize_ladders::mark_self_arity(scope, f, "Element", "attachShadow", 1, false);
        }
    }

    // 4. Hidden exports (including live __ceUpgradeTarget accessor)
    let tk = v8_str(scope, "__ceUpgradeTarget");
    if !global.has_own_property(scope, tk.into()).unwrap_or(false) {
        let g = mk_fn(scope, cb_ce_target_acc, "", 0, pack_data(slot, 0));
        let s = mk_fn(scope, cb_ce_target_acc, "", 1, pack_data(slot, 1));
        let mut desc = v8::PropertyDescriptor::new_from_get_set(g.into(), s.into());
        desc.set_enumerable(false);
        desc.set_configurable(true);
        let _ = global.define_property(scope, tk.into(), &desc);
        if let Some(hide) = get_prop(scope, global, "__diting_hide_list")
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        {
            let len = hide.length();
            hide.set_index(scope, len, tk.into());
        }
    }

    let exports: &[(&str, i32, i32)] = &[
        ("__upgradeCustomElementsIn", 3, 0),
        ("__disconnectMovedElements", 1, 1),
        ("__disconnectCustomElementsIn", 2, 2),
        ("__diting_ceBind", 2, 3),
        ("_ceSetUpgraded", 2, 4),
        ("_ceUpgraded", 1, 5),
    ];
    for &(name, arity, op) in exports {
        let f = mk_fn(scope, cb_ce_helper, name, arity, pack_data(slot, op));
        install_hidden_val(scope, global, name, f.into());
    }
}
