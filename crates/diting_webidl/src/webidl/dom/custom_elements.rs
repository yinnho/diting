//! Native WebIDL `custom_elements` implementation.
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

use super::dom_shims_core::install_hidden_val;
use crate::webidl::core::convert::{new_dom_exception, throw_dom_exception, throw_type_error};
use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{
    as_arr, as_fn, as_obj, idx_bool, idx_f64, idx_fn, idx_obj, idx_str, priv_call, priv_get_arr,
    priv_get_fn, priv_set, prop_arr, prop_bool, prop_fn, prop_i32, prop_obj, prop_str_lossy,
    prop_u32, webidl_cb,
};
use crate::webidl::core::value_families::{build_iface, seal_iface};
use crate::webidl::fetch::blob_form::{call_global, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::make_native_fn;
use v8::Local;

use super::custom_elements_core::{
    alloc_slot, call_method, ce_bind, ce_get, ce_get_binding, ce_name_registered, ce_option,
    ce_registry_id, ce_set, ce_set_upgraded, ce_upgrade_from, custom_registry_map,
    fire_disconnected, get_state, is_constructor_ce, is_instance_of, is_valid_ce_name, mk_fn,
    pack_data, unpack_op, unpack_slot, upgrade_element, ST_BINDS_EVER, ST_ORIG_CREATE, ST_ORIG_NS,
    ST_ORIG_SHADOW, ST_REG_OBJECTS, ST_UPGRADE_TARGET,
};

crate::webidl::core::v8_util::ext_refs!(=>
    cb_cer_ctor, cb_cer_method, cb_ce_helper, cb_ce_target_acc, cb_ce_reg_getter, cb_doc_wrap,
    cb_when_defined_exec,
);

webidl_cb!(fn cb_cer_ctor(scope, global, args, mut rv) -> Option<()> {
    let this = args.this();
    let map_ctor = prop_fn(scope, global, "Map")?;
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
});

// CustomElementRegistry.prototype methods:
// 0: define(name, cls, opts)
// 1: _defineInner(name, cls, opts)
// 2: _upgradeElement(el, cls)
// 3: get(name)
// 4: getName(cls)
// 5: whenDefined(name)
// 6: upgrade(root)
// 7: initialize(root)
webidl_cb!(fn cb_cer_method(scope, args, mut rv) {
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
            if prop_bool(scope, this, "_defining") {
                throw_dom_exception(
                    scope,
                    "Failed to execute 'define' on 'CustomElementRegistry': operation is not supported while a definition is in progress",
                    "NotSupportedError",
                );
                return;
            }
            let Some(reg) = prop_obj(scope, this, "_registry") else {
                return;
            };
            let Some(by_ctor) = prop_obj(scope, this, "_byCtor") else {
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
            let caught_exc = if priv_get_fn(scope, global, b"diting#g:ceCapture")
                .is_some()
            {
                v8::tc_scope!(let tc, scope);
                match priv_call(tc, global, b"diting#g:ceCapture", &[cls]) {
                    Some(arr_v) if !tc.has_caught() => {
                        if let Some(arr) = as_arr(arr_v) {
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
                if let Ok(rid_u) = u32::try_from(rid) {
                    let _ = crate::dom_core::with_dom_core_ref(tc, |c| {
                        c.ce_define_observed(rid_u, &name, &obs_vec)
                    });
                }
                let _ = call_method(tc, by_ctor, "set", &[cls, name_v]);
                let bt = v8::Boolean::new(tc, true);
                priv_set(tc, global, b"diting#g:ceEver", bt.into());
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
            if let Some(reg) = prop_obj(scope, this, "_registry") {
                let _ = call_method(scope, reg, "set", &[name_v, cls]);
            }
            {
                v8::tc_scope!(let tc, scope);
                let scan_root_nid = prop_obj(tc, this, "_ownerDoc")
                    .and_then(|od| get_prop(tc, od, "_root"))
                    .and_then(as_obj)
                    .and_then(|r| crate::dom_wrapper::dom_node_nid_opt(tc, r))
                    .or_else(|| {
                        prop_obj(tc, global, "document").and_then(|doc| crate::dom_wrapper::dom_node_nid_opt(tc, doc))
                    });
                if let Some(doc_nid) = scan_root_nid {
                    let doc_nid_i = doc_nid.int32_value(tc).unwrap_or(-1);
                    let nids = crate::dom_direct::with_dom_tree_ref(tc, |d| {
                        d.shadow_including_elements(doc_nid_i, &want_name)
                    })
                    .unwrap_or_default();
                    for nid_i in nids {
                        let nv: Local<v8::Value> = v8::Integer::new(tc, nid_i).into();
                        let Some(el) = crate::webidl::dom::dom_wrap_sel::wrap_el_val_fast(tc, global, nv).map::<Local<v8::Value>, _>(Into::into)
                            .filter(|v| !v.is_null_or_undefined() && v.boolean_value(tc))
                            .and_then(as_obj)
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
                if tc.has_caught() {
                    tc.reset();
                }
            }
            if let Some(wdr) = prop_obj(scope, this, "_whenDefinedResolvers") {
                if let Some(list_v) = call_method(scope, wdr, "get", &[name_v]) {
                    if let Some(list) = as_arr(list_v) {
                        for i in 0..list.length() {
                            if let Some(rfn) = idx_fn(scope, list, i) {
                                let _ = rfn.call(scope, global.into(), &[cls]);
                            }
                        }
                        let _ = call_method(scope, wdr, "delete", &[name_v]);
                    }
                }
            }
        }
        2 => {
            if let Some(el) = as_obj(args.get(0)) {
                upgrade_element(scope, global, slot, this, el, args.get(1));
            }
        }
        3 => {
            if let Some(reg) = prop_obj(scope, this, "_registry") {
                rv_opt(&mut rv, call_method(scope, reg, "get", &[args.get(0)]));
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
            if let Some(bc) = prop_obj(scope, this, "_byCtor") {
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
            rv.set_null();
        }
        5 => {
            let name_v = args.get(0);
            let name = name_v.to_rust_string_lossy(scope);
            let Some(pc) = prop_obj(scope, global, "Promise") else {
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
                rv_opt(&mut rv, call_method(scope, pc, "reject", &[err]));
                return;
            }
            if let Some(reg) = prop_obj(scope, this, "_registry") {
                if let Some(cls) = call_method(scope, reg, "get", &[name_v]) {
                    if cls.boolean_value(scope) {
                        rv_opt(&mut rv, call_method(scope, pc, "resolve", &[cls]));
                        return;
                    }
                }
            }
            let ctx = v8::Array::new(scope, 2);
            ctx.set_index(scope, 0, this.into());
            ctx.set_index(scope, 1, name_v);
            if let Some(exec) = make_native_fn(scope, cb_when_defined_exec, "", 1, Some(ctx.into()))
            {
                if let Some(pfn) = as_fn(Local::<v8::Value>::from(pc)) {
                    rv_opt(&mut rv, pfn.new_instance(scope, &[exec.into()]));
                }
            }
        }
        6 => {
            let root_v = args.get(0);
            let root_obj = as_obj(root_v)
                .filter(|o| get_prop(scope, *o, "nodeType").is_some_and(|v| v.is_number()));
            let Some(root) = root_obj else {
                throw_type_error(
                    scope,
                    "Failed to execute 'upgrade' on 'CustomElementRegistry': parameter 1 is not of type 'Node'.",
                );
                return;
            };
            let Some(reg) = prop_obj(scope, this, "_registry") else {
                return;
            };
            let Some(root_nid_i) = crate::dom_wrapper::dom_node_nid_opt(scope, root)
                .and_then(|v| v.int32_value(scope))
            else {
                return;
            };
            let nids = crate::dom_direct::with_dom_tree_ref(scope, |d| {
                d.shadow_including_elements(root_nid_i, "*")
            })
            .unwrap_or_default();
            for nid_i in nids {
                let nv: Local<v8::Value> = v8::Integer::new(scope, nid_i).into();
                let Some(el) = crate::webidl::dom::dom_wrap_sel::wrap_el_val_fast(scope, global, nv).map::<Local<v8::Value>, _>(Into::into)
                    .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
                    .and_then(as_obj)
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
            let valid = as_obj(root_v)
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
                let nt = prop_i32(sc, node, "nodeType").unwrap_or(0);
                let is_doc = nt == 9;
                let is_shadow = is_instance_of(sc, global, node.into(), "ShadowRoot");
                let is_el = nt == 1;
                if is_doc || is_shadow || is_el {
                    let cur = crate::dom_wrapper::dom_node_nid_opt(sc, node)
                        .and_then(|v| v.int32_value(sc))
                        .and_then(|ni| {
                            crate::dom_core::with_dom_core_ref(sc, |c| c.ce_bind_query(ni))
                        })
                        .unwrap_or(-1);
                    if cur == 0 {
                        ce_bind(sc, global, slot, node.into(), this.into());
                        if is_el {
                            let ln = prop_str_lossy(sc, node, "localName").unwrap_or_default();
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
                    if let Some(list) = as_obj(list_v) {
                        let len = prop_u32(scope, list, "length").unwrap_or(0);
                        for i in 0..len {
                            if let Some(el) = idx_obj(scope, list, i) {
                                fill_one(scope, el);
                            }
                        }
                    }
                }
            }
        }
        _ => {}
    }
});

webidl_cb!(fn cb_when_defined_exec(scope, args) -> Option<()> {
    let ctx = as_arr(args.data())?;
    let (Some(reg_obj), Some(name_v)) = (idx_obj(scope, ctx, 0), ctx.get_index(scope, 1)) else {
        return None;
    };
    let wdr = prop_obj(scope, reg_obj, "_whenDefinedResolvers")?;
    let list = call_method(scope, wdr, "get", &[name_v])
        .and_then(as_arr)
        .unwrap_or_else(|| v8::Array::new(scope, 0));
    let len = list.length();
    list.set_index(scope, len, args.get(0));
    let _ = call_method(scope, wdr, "set", &[name_v, list.into()]);
});

// Exported global helpers:
// 0: __upgradeCustomElementsIn(root, includeRoot, scan)
// 1: __disconnectMovedElements(scan)
// 2: __disconnectCustomElementsIn(root, scanOk)
// 3: __diting_ceBind(node, reg)
// 4: _ceSetUpgraded(el, reg)
// 5: _ceUpgraded(el)
webidl_cb!(fn cb_ce_helper(scope, args, mut rv) -> Option<()> {
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let slot = unpack_slot(packed);
    let op = unpack_op(packed);
    let global = scope.get_current_context().global(scope);

    match op {
        0 => {
            let reg = custom_registry_map(scope, global)?;
            let root = as_obj(args.get(0))?;
            let include_root = args.get(1).boolean_value(scope);
            let scan_v = args.get(2);
            let ce_obj = prop_obj(scope, global, "customElements");

            let scan_reactions = as_obj(scan_v)
                .and_then(|s| get_prop(scope, s, "ce"))
                .and_then(as_arr);
            if let Some(reactions) = scan_reactions {
                let root_nid = crate::dom_wrapper::dom_node_nid(scope, root).map(f64::from).unwrap_or(-1.0) as i64;
                for i in 0..reactions.length() {
                    let Some(r) = reactions.get_index(scope, i) else {
                        continue;
                    };
                    let (nid, kind) = if let Some(ra) = as_arr(r) {
                        let n = idx_f64(scope, ra, 0).unwrap_or(0.0) as i64;
                        let k = idx_str(scope, ra, 1);
                        (n, k)
                    } else {
                        (r.number_value(scope).unwrap_or(0.0) as i64, None)
                    };
                    if !include_root && nid == root_nid {
                        continue;
                    }
                    let nv = v8::Number::new(scope, nid as f64);
                    let Some(el) =
                        crate::webidl::dom::dom_wrap_sel::wrap_el_val_fast(scope, global, nv.into())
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
                    } else if up && !conn && prop_bool(scope, el, "isConnected") {
                        ce_set(scope, global, nid, true, true, None);
                        if get_prop(scope, el, "connectedCallback")
                            .map(|v| v.is_function())
                            .unwrap_or(false)
                        {
                            v8::tc_scope!(let tc, scope);
                            let _ = call_method(tc, el, "connectedCallback", &[]);
                            if tc.has_caught() {
                                if tc.has_terminated() {
                                    return None;
                                }
                                tc.reset();
                            }
                        }
                    }
                }
                return None;
            }

            if let Some(root_nid_i) = crate::dom_wrapper::dom_node_nid_opt(scope, root)
                .and_then(|v| v.int32_value(scope))
            {
                let root_nid = i64::from(root_nid_i);
                if let Some(nids) = crate::dom_direct::with_dom_tree_ref(scope, |d| {
                    d.shadow_including_elements(root_nid_i, "*")
                }) {
                    for nid_i in nids {
                        let nid = i64::from(nid_i);
                        if !include_root && nid == root_nid {
                            continue;
                        }
                        let nv: Local<v8::Value> = v8::Integer::new(scope, nid_i).into();
                        let Some(el) = crate::webidl::dom::dom_wrap_sel::wrap_el_val_fast(scope, global, nv).map::<Local<v8::Value>, _>(Into::into)
                            .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
                            .and_then(as_obj)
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
                        } else if !conn && prop_bool(scope, el, "isConnected") {
                            ce_set(scope, global, nid, true, true, None);
                            if get_prop(scope, el, "connectedCallback")
                                .map(|v| v.is_function())
                                .unwrap_or(false)
                            {
                                v8::tc_scope!(let tc, scope);
                                let _ = call_method(tc, el, "connectedCallback", &[]);
                                if tc.has_caught() {
                                    if tc.has_terminated() {
                                        return None;
                                    }
                                    tc.reset();
                                }
                            }
                        }
                    }
                    return None;
                }
            }

            const MAX_CE_BFS_NODES: usize = 100_000;
            let visited = v8::Set::new(scope);
            let mut queue: Vec<Local<v8::Object>> = Vec::new();
            if include_root {
                let _ = visited.add(scope, root.into());
                queue.push(root);
            } else {
                let nt = prop_i32(scope, root, "nodeType").unwrap_or(0);
                if nt == 1 || nt == 11 {
                    if let Some(kids) = prop_obj(scope, root, "childNodes") {
                        let len = prop_u32(scope, kids, "length")
                            .unwrap_or(0)
                            .min(MAX_CE_BFS_NODES as u32);
                        for i in 0..len {
                            if queue.len() >= MAX_CE_BFS_NODES || scope.is_execution_terminating() {
                                break;
                            }
                            if let Some(k) = idx_obj(scope, kids, i) {
                                if !visited.has(scope, k.into()).unwrap_or(false) {
                                    let _ = visited.add(scope, k.into());
                                    queue.push(k);
                                }
                            }
                        }
                    }
                }
            }
            let mut idx = 0;
            while idx < queue.len() {
                if scope.is_execution_terminating() {
                    return None;
                }
                let el = queue[idx];
                idx += 1;
                if queue.len() < MAX_CE_BFS_NODES {
                    if let Some(kids) = prop_obj(scope, el, "childNodes") {
                        let len = prop_u32(scope, kids, "length")
                            .unwrap_or(0)
                            .min(MAX_CE_BFS_NODES as u32);
                        for j in 0..len {
                            if queue.len() >= MAX_CE_BFS_NODES || scope.is_execution_terminating() {
                                break;
                            }
                            if let Some(k) = idx_obj(scope, kids, j) {
                                if !visited.has(scope, k.into()).unwrap_or(false) {
                                    let _ = visited.add(scope, k.into());
                                    queue.push(k);
                                }
                            }
                        }
                    }
                }
                let nt = prop_i32(scope, el, "nodeType").unwrap_or(0);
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
                let nid = crate::dom_wrapper::dom_node_nid(scope, el).map(f64::from).unwrap_or(0.0) as i64;
                let (up, conn) = ce_get(scope, global, nid);
                if !up {
                    if let Some(ce) = ce_obj {
                        let _ = call_method(scope, ce, "_upgradeElement", &[el.into(), cls]);
                    }
                } else if !conn && prop_bool(scope, el, "isConnected") {
                    ce_set(scope, global, nid, true, true, None);
                    if get_prop(scope, el, "connectedCallback")
                        .map(|v| v.is_function())
                        .unwrap_or(false)
                    {
                        v8::tc_scope!(let tc, scope);
                        let _ = call_method(tc, el, "connectedCallback", &[]);
                        if tc.has_caught() {
                            if tc.has_terminated() {
                                return None;
                            }
                            tc.reset();
                        }
                    }
                }
            }
        }
        1 => {
            let scan = as_obj(args.get(0))?;
            if !prop_bool(scope, scan, "mc") {
                return None;
            }
            let reactions = prop_arr(scope, scan, "dce").or_else(|| prop_arr(scope, scan, "e"));
            let reactions = reactions?;
            custom_registry_map(scope, global)?;
            for i in 0..reactions.length() {
                let Some(r) = reactions.get_index(scope, i) else {
                    continue;
                };
                let nid = if let Some(ra) = as_arr(r) {
                    idx_f64(scope, ra, 0).unwrap_or(0.0)
                } else {
                    r.number_value(scope).unwrap_or(0.0)
                };
                let nv = v8::Number::new(scope, nid);
                if let Some(el) =
                    crate::webidl::dom::dom_wrap_sel::wrap_el_val_fast(scope, global, nv.into())
                {
                    if ce_name_registered(scope, global, el) {
                        fire_disconnected(scope, global, el);
                    }
                }
            }
        }
        2 => {
            custom_registry_map(scope, global)?;
            let root = as_obj(args.get(0))?;
            let scan_reactions = as_obj(args.get(1))
                .and_then(|s| get_prop(scope, s, "ce"))
                .and_then(as_arr);
            if let Some(reactions) = scan_reactions {
                for i in 0..reactions.length() {
                    let Some(r) = reactions.get_index(scope, i) else {
                        continue;
                    };
                    let nid = if let Some(ra) = as_arr(r) {
                        idx_f64(scope, ra, 0).unwrap_or(0.0)
                    } else {
                        r.number_value(scope).unwrap_or(0.0)
                    };
                    let nv = v8::Number::new(scope, nid);
                    if let Some(el) =
                        crate::webidl::dom::dom_wrap_sel::wrap_el_val_fast(scope, global, nv.into())
                    {
                        let nt = prop_i32(scope, el, "nodeType").unwrap_or(0);
                        if nt == 1 && ce_name_registered(scope, global, el) {
                            fire_disconnected(scope, global, el);
                        }
                    }
                }
                return None;
            }
            let mut queue = vec![root];
            let mut idx = 0;
            while idx < queue.len() {
                let el = queue[idx];
                idx += 1;
                if let Some(kids) = prop_obj(scope, el, "childNodes") {
                    let len = prop_u32(scope, kids, "length").unwrap_or(0);
                    for j in 0..len {
                        if let Some(k) = idx_obj(scope, kids, j) {
                            queue.push(k);
                        }
                    }
                }
                let nt = prop_i32(scope, el, "nodeType").unwrap_or(0);
                if nt == 1 && ce_name_registered(scope, global, el) {
                    fire_disconnected(scope, global, el);
                }
            }
        }
        3 => ce_bind(scope, global, slot, args.get(0), args.get(1)),
        4 => {
            if let Some(el) = as_obj(args.get(0)) {
                let reg = as_obj(args.get(1));
                ce_set_upgraded(scope, global, slot, el, reg);
            }
        }
        5 => {
            let up = as_obj(args.get(0))
                .and_then(|el| crate::dom_wrapper::dom_node_nid_opt(scope, el))
                .and_then(|v| v.number_value(scope))
                .map(|n| ce_get(scope, global, n as i64).0)
                .unwrap_or(false);
            rv.set_bool(up);
        }
        _ => {}
    }
});

webidl_cb!(fn cb_ce_target_acc(scope, args, mut rv) -> Option<()> {
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let slot = unpack_slot(packed);
    let op = unpack_op(packed);
    let st = get_state(scope, slot)?;
    if op == 0 {
        rv_opt(&mut rv, st.get_index(scope, ST_UPGRADE_TARGET));
    } else {
        st.set_index(scope, ST_UPGRADE_TARGET, args.get(0));
    }
});

webidl_cb!(fn cb_ce_reg_getter(scope, args, mut rv) {
    let slot = args.data().int32_value(scope).unwrap_or(0);
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    let v = ce_get_binding(scope, global, slot, this.into());
    rv.set(v);
});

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
webidl_cb!(fn cb_doc_wrap(scope, args, mut rv) -> Option<()> {
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let op = unpack_op(packed);
    let this = args.this();

    // Hot-path bypass for `document.createElement('div')`: skip `global`,
    // `get_state`, and the `orig.call()` V8 FFI round-trip when no scoped CE
    // bindings exist, `options` is undefined, and the ASCII tag has no hyphen.
    if op == 0 {
        if args.length() < 1 {
            crate::webidl::finalize::finalize_ladders::check_min_args(
                scope,
                args.length(),
                1,
                "Document",
                "createElement",
            );
            return None;
        }
        let t = args.get(0);
        let options = args.get(1);
        if options.is_undefined()
            && crate::dom_wrapper::cached_ce_binds_ever_fast(scope) == Some(false)
        {
            if let Ok(ts) = Local::<v8::String>::try_from(t) {
                let len = ts.length();
                if len <= 32 && ts.contains_only_onebyte() {
                    let mut buf = [0u8; 32];
                    ts.write_one_byte_v2(scope, 0, &mut buf[..len], v8::WriteFlags::empty());
                    if !buf[..len].contains(&b'-') {
                        if let Ok(raw) = std::str::from_utf8(&buf[..len]) {
                            rv_opt(&mut rv, super::domcore_doc::doc_create_elem_with_str(scope, this, ts, raw));
                            return None;
                        }
                    }
                }
            }
        }
    } else if op == 1 {
        if args.length() < 2 {
            crate::webidl::finalize::finalize_ladders::check_min_args(
                scope,
                args.length(),
                2,
                "Document",
                "createElementNS",
            );
            return None;
        }
        let ns = args.get(0);
        let t = args.get(1);
        let options = args.get(2);
        if options.is_undefined()
            && (ns.is_null_or_undefined() || ns.is_string())
            && crate::dom_wrapper::cached_ce_binds_ever_fast(scope) == Some(false)
            && !maybe_has_hyphen(scope, t)
        {
            rv_opt(&mut rv, super::domcore_doc::doc_create_elem_ns_direct(scope, this, ns, t));
            return None;
        }
    }

    let slot = unpack_slot(packed);
    let global = scope.get_current_context().global(scope);
    let st = get_state(scope, slot)?;

    match op {
        0 => {
            let t = args.get(0);
            let options = args.get(1);
            let chosen = if options.is_undefined() {
                None
            } else {
                let c = ce_option(
                    scope,
                    global,
                    options,
                    "createElement",
                    "Document",
                    "ElementCreationOptions",
                )?;
                c
            };
            let el_v = super::domcore_doc::doc_create_elem_direct(scope, this, t)?;
            let binds_ever = idx_bool(scope, st, ST_BINDS_EVER);
            if options.is_undefined() && !binds_ever && !maybe_has_hyphen(scope, t) {
                rv.set(el_v);
                return None;
            }
            let inherited =
                chosen.unwrap_or_else(|| ce_get_binding(scope, global, slot, this.into()));
            let win_ce = get_prop(scope, global, "customElements")
                .unwrap_or_else(|| v8::undefined(scope).into());
            if chosen.is_some() || !inherited.same_value(win_ce) {
                ce_bind(scope, global, slot, el_v, inherited);
            }
            if inherited.boolean_value(scope) {
                if let Some(el) = as_obj(el_v) {
                    let ts = t.to_rust_string_lossy(scope);
                    ce_upgrade_from(scope, global, el, inherited, &ts);
                }
            }
            rv.set(el_v);
        }
        1 => {
            let ns = args.get(0);
            let t = args.get(1);
            let options = args.get(2);
            let chosen = if options.is_undefined() {
                None
            } else {
                let c = ce_option(
                    scope,
                    global,
                    options,
                    "createElementNS",
                    "Document",
                    "ElementCreationOptions",
                )?;
                c
            };
            let el_v = super::domcore_doc::doc_create_elem_ns_direct(scope, this, ns, t)?;
            let binds_ever = idx_bool(scope, st, ST_BINDS_EVER);
            if options.is_undefined() && !binds_ever && !maybe_has_hyphen(scope, t) {
                rv.set(el_v);
                return None;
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
                if let Some(el) = as_obj(el_v) {
                    let ts = t.to_rust_string_lossy(scope);
                    ce_upgrade_from(scope, global, el, inherited, &ts);
                }
            }
            rv.set(el_v);
        }
        2 => {
            if !crate::webidl::finalize::finalize_ladders::check_min_args(
                scope,
                args.length(),
                1,
                "Element",
                "attachShadow",
            ) {
                return None;
            }
            let opts = args.get(0);
            let chosen = ce_option(
                scope,
                global,
                opts,
                "attachShadow",
                "Element",
                "ShadowRootInit",
            )?;
            let orig = idx_fn(scope, st, ST_ORIG_SHADOW)?;
            let sr_v = orig.call(scope, this.into(), &[opts])?;
            if let Some(reg) = chosen {
                ce_bind(scope, global, slot, sr_v, reg);
            }
            rv.set(sr_v);
        }
        _ => {}
    }
});

pub fn install_custom_elements(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let st = v8::Array::new(scope, 6);
    let null_v = v8::null(scope);
    let false_v = v8::Boolean::new(scope, false);
    st.set_index(scope, ST_UPGRADE_TARGET, null_v.into());
    if let Some(mc) = prop_fn(scope, global, "Map") {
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
        if let Some(cer_ctor) = as_fn(cer_ctor_obj) {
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
    let _ = crate::webidl::core::v8_util::priv_call(
        scope,
        global,
        b"diting#g:markNative",
        &[reg_get.into()],
    );
    let rk = v8_str(scope, "customElementRegistry");
    for cls in ["Document", "Element", "ShadowRoot"] {
        if let Some(proto) = prop_obj(scope, global, cls)
            .and_then(|c| get_prop(scope, c, "prototype"))
            .and_then(as_obj)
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
    if let Some(doc_proto) = prop_obj(scope, global, "Document")
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(as_obj)
    {
        if let Some(orig) = get_prop(scope, doc_proto, "createElement") {
            st.set_index(scope, ST_ORIG_CREATE, orig);
            let f = mk_fn(scope, cb_doc_wrap, "createElement", 1, pack_data(slot, 0));
            set_prop(scope, doc_proto, "createElement", f.into());
            let _ = crate::webidl::core::v8_util::priv_call(
                scope,
                global,
                b"diting#g:markNative",
                &[f.into()],
            );
        }
        if let Some(orig) = get_prop(scope, doc_proto, "createElementNS") {
            st.set_index(scope, ST_ORIG_NS, orig);
            let f = mk_fn(scope, cb_doc_wrap, "createElementNS", 2, pack_data(slot, 1));
            set_prop(scope, doc_proto, "createElementNS", f.into());
            let _ = crate::webidl::core::v8_util::priv_call(
                scope,
                global,
                b"diting#g:markNative",
                &[f.into()],
            );
        }
    }
    if let Some(el_proto) = prop_obj(scope, global, "Element")
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(as_obj)
    {
        if let Some(orig) = get_prop(scope, el_proto, "attachShadow") {
            st.set_index(scope, ST_ORIG_SHADOW, orig);
            let f = mk_fn(scope, cb_doc_wrap, "attachShadow", 1, pack_data(slot, 2));
            set_prop(scope, el_proto, "attachShadow", f.into());
            let _ = crate::webidl::core::v8_util::priv_call(
                scope,
                global,
                b"diting#g:markNative",
                &[f.into()],
            );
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
        if let Some(hide) = priv_get_arr(scope, global, b"diting#g:hide_list") {
            let len = hide.length();
            hide.set_index(scope, len, tk.into());
        }
    }

    let exports: &[(&str, i32, i32)] = &[
        ("__upgradeCustomElementsIn", 3, 0),
        ("__disconnectMovedElements", 1, 1),
        ("__disconnectCustomElementsIn", 2, 2),
        ("_ceSetUpgraded", 2, 4),
        ("_ceUpgraded", 1, 5),
    ];
    for &(name, arity, op) in exports {
        let f = mk_fn(scope, cb_ce_helper, name, arity, pack_data(slot, op));
        install_hidden_val(scope, global, name, f.into());
    }
    let ce_bind = mk_fn(scope, cb_ce_helper, "ceBind", 2, pack_data(slot, 3));
    priv_set(scope, global, b"diting#g:ceBind", ce_bind.into());
}
