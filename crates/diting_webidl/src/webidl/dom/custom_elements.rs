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
    as_arr, as_fn, as_map, as_obj, idx_bool, idx_i32, idx_obj, istr, priv_call, priv_get_arr,
    priv_get_fn, priv_set, priv_set_bool, prop_arr, prop_bool, prop_fn, prop_i32, prop_obj,
    prop_str_lossy, prop_u32, webidl_cb,
};
use crate::webidl::core::value_families::{build_iface, seal_iface};
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::make_native_fn;
use v8::Local;

use super::custom_elements_core::{
    PRIV_CER_HAS_DEFS, PRIV_CER_HAS_EXTENDS, PRIV_CLS_NOT_FACE, ST_BINDS_EVER, ST_ORIG_CREATE,
    ST_ORIG_NS, ST_ORIG_SHADOW, ST_REG_OBJECTS, ST_UPGRADE_TARGET, alloc_slot, ce_bind,
    ce_binds_active_fast, ce_collect_candidate_nids_in_dom, ce_collect_connected_nids_in_dom,
    ce_ever, ce_extends_ever, ce_get_binding, ce_manual_target_set, ce_name_registered, ce_option,
    ce_process_el, ce_process_nid_fast_with_foreign, ce_registry_id, ce_set_upgraded_fast,
    ce_set_upgraded_with_rid, ce_upgrade_from, ce_upgrade_from_with_state,
    ce_upgrade_target_definitely_null, cer_has_defs, fast_nid, fast_prop, fire_disconnected,
    fire_disconnected_nid, get_state, iframe_doc_has_no_ce_definitions, is_constructor_ce,
    is_instance_of, is_valid_ce_name, mk_fn, pack_data, unpack_op, unpack_slot, upgrade_element,
    upgrade_element_with_state,
};

crate::webidl::core::v8_util::ext_refs!(=>
    cb_cer_ctor, cb_cer_method, cb_ce_helper, cb_ce_target_acc, cb_ce_reg_getter, cb_doc_wrap,
    cb_when_defined_exec,
);

webidl_cb!(fn cb_cer_ctor(scope, global, args, mut rv) -> Option<()> {
    let this = args.this();
    let map_ctor = prop_fn(scope, global, "Map")?;
    if let (Some(m1), Some(m2), Some(m3), Some(m4)) = (
        map_ctor.new_instance(scope, &[]),
        map_ctor.new_instance(scope, &[]),
        map_ctor.new_instance(scope, &[]),
        map_ctor.new_instance(scope, &[]),
    ) {
        let f = v8::Boolean::new(scope, false);
        set_prop(scope, this, "_registry", m1.into());
        set_prop(scope, this, "_byCtor", m2.into());
        set_prop(scope, this, "_whenDefinedResolvers", m3.into());
        set_prop(scope, this, "_extendsByCtor", m4.into());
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
            let Some(reg) = fast_prop(scope, this, b"_registry").and_then(as_map) else {
                return;
            };
            let Some(by_ctor) = fast_prop(scope, this, b"_byCtor").and_then(as_map) else {
                return;
            };
            if reg.has(scope, name_v).unwrap_or(false) {
                throw_dom_exception(
                    scope,
                    &format!(
                        "Failed to execute 'define' on 'CustomElementRegistry': the name \"{name}\" has already been used with this registry"
                    ),
                    "NotSupportedError",
                );
                return;
            }
            if by_ctor.has(scope, cls).unwrap_or(false) {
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
                        diting_runtime::tc_reset_safe!(tc);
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
                let _ = by_ctor.set(tc, cls, name_v);
                if let Some(opts_o) = as_obj(opts)
                    && let Some(ext_v) = fast_prop(tc, opts_o, b"extends")
                    && !ext_v.is_null_or_undefined()
                    && let Some(ext_s) = ext_v.to_string(tc)
                    && let Some(ext_map) = fast_prop(tc, this, b"_extendsByCtor").and_then(as_map)
                {
                    let _ = ext_map.set(tc, cls, ext_s.into());
                    priv_set_bool(tc, this, PRIV_CER_HAS_EXTENDS, true);
                    priv_set_bool(tc, global, b"diting#g:ceExtendsEver", true);
                }
                if let Some(cls_obj) = as_obj(cls)
                    && !prop_bool(tc, cls_obj, "formAssociated")
                {
                    priv_set_bool(tc, cls_obj, PRIV_CLS_NOT_FACE, true);
                }
                priv_set_bool(tc, this, PRIV_CER_HAS_DEFS, true);
                let bt = v8::Boolean::new(tc, true);
                priv_set(tc, global, b"diting#g:ceEver", bt.into());
                let _ = call_method(tc, this, "_defineInner", &[name_v, cls, opts]);
                if tc.has_caught() {
                    let ex = tc.exception();
                    diting_runtime::tc_reset_safe!(tc);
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
            priv_set_bool(scope, this, PRIV_CER_HAS_DEFS, true);
            if let Some(reg) = fast_prop(scope, this, b"_registry").and_then(as_map) {
                let _ = reg.set(scope, name_v, cls);
            }
            {
                v8::tc_scope!(let tc, scope);
                let scan_root_nid = fast_prop(tc, this, b"_ownerDoc")
                    .and_then(as_obj)
                    .and_then(|od| fast_prop(tc, od, b"_root"))
                    .and_then(as_obj)
                    .and_then(|r| fast_nid(tc, r))
                    .or_else(|| {
                        fast_prop(tc, global, b"document")
                            .and_then(as_obj)
                            .and_then(|doc| fast_nid(tc, doc))
                    });
                if let Some(doc_nid_i) = scan_root_nid {
                    let nids = crate::dom_wrapper::with_fast_dom_tree(tc, |d| {
                        d.shadow_including_elements(doc_nid_i, &want_name)
                    })
                    .unwrap_or_default();
                    let st_opt = (!nids.is_empty()).then(|| get_state(tc, slot)).flatten();
                    for nid_i in nids {
                        let el_v =
                            crate::webidl::dom::dom_wrap_sel::wrap_nid_fast(tc, global, nid_i);
                        let Some(el) = as_obj(el_v) else {
                            continue;
                        };
                        let ns_ok = fast_prop(tc, el, b"namespaceURI")
                            .map(|v| {
                                v.to_rust_string_lossy(tc) == "http://www.w3.org/1999/xhtml"
                            })
                            .unwrap_or(false);
                        if !ns_ok {
                            continue;
                        }
                        let ln_ok = fast_prop(tc, el, b"localName")
                            .map(|v| v.to_rust_string_lossy(tc) == want_name)
                            .unwrap_or(false);
                        if !ln_ok {
                            continue;
                        }
                        let reg_ok = fast_prop(tc, el, b"customElementRegistry")
                            .map(|v| v.strict_equals(this.into()))
                            .unwrap_or(true);
                        if reg_ok {
                            upgrade_element_with_state(tc, global, st_opt, slot, this, el, cls);
                        }
                    }
                }
                if tc.has_caught() {
                    diting_runtime::tc_reset_safe!(tc);
                }
            }
            if let Some(wdr) = fast_prop(scope, this, b"_whenDefinedResolvers").and_then(as_map)
                && let Some(list_v) = wdr.get(scope, name_v)
                && let Some(list) = as_arr(list_v)
            {
                for i in 0..list.length() {
                    if let Some(rfn) = list.get_index(scope, i).and_then(as_fn) {
                        let _ = rfn.call(scope, global.into(), &[cls]);
                    }
                }
                let _ = wdr.delete(scope, name_v);
            }
        }
        2 => {
            if let Some(el) = as_obj(args.get(0)) {
                upgrade_element(scope, global, slot, this, el, args.get(1));
            }
        }
        3 => {
            if let Some(reg) = fast_prop(scope, this, b"_registry").and_then(as_map) {
                rv_opt(&mut rv, reg.get(scope, args.get(0)));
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
            if let Some(bc) = fast_prop(scope, this, b"_byCtor").and_then(as_map)
                && bc.has(scope, cls).unwrap_or(false)
                && let Some(v) = bc.get(scope, cls)
            {
                rv.set(v);
                return;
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
            if let Some(reg) = fast_prop(scope, this, b"_registry").and_then(as_map)
                && let Some(cls) = reg.get(scope, name_v)
                && cls.boolean_value(scope)
            {
                rv_opt(&mut rv, call_method(scope, pc, "resolve", &[cls]));
                return;
            }
            let ctx = v8::Array::new(scope, 2);
            ctx.set_index(scope, 0, this.into());
            ctx.set_index(scope, 1, name_v);
            if let Some(exec) = make_native_fn(scope, cb_when_defined_exec, "", 1, Some(ctx.into()))
                && let Some(pfn) = as_fn(Local::<v8::Value>::from(pc)) {
                    rv_opt(&mut rv, pfn.new_instance(scope, &[exec.into()]));
                }
        }
        6 => {
            let root_v = args.get(0);
            let root_obj = as_obj(root_v)
                .filter(|o| fast_prop(scope, *o, b"nodeType").is_some_and(|v| v.is_number()));
            let Some(root) = root_obj else {
                throw_type_error(
                    scope,
                    "Failed to execute 'upgrade' on 'CustomElementRegistry': parameter 1 is not of type 'Node'.",
                );
                return;
            };
            let Some(reg) = fast_prop(scope, this, b"_registry").and_then(as_map) else {
                return;
            };
            let Some(root_nid_i) = fast_nid(scope, root) else {
                return;
            };
            let check_is = ce_extends_ever(scope, global);
            let nids = crate::dom_wrapper::with_fast_dom_core_tree(scope, |c, dom, _| {
                ce_collect_candidate_nids_in_dom(
                    dom,
                    c,
                    diting_dom::NodeId::new(root_nid_i as u32),
                    true,
                    check_is,
                    false,
                )
            })
            .unwrap_or_default();
            let st_opt = (!nids.is_empty()).then(|| get_state(scope, slot)).flatten();
            for nid_i in nids {
                let el_v = crate::webidl::dom::dom_wrap_sel::wrap_nid_fast(scope, global, nid_i);
                let Some(el) = as_obj(el_v) else {
                    continue;
                };
                let ns_ok = fast_prop(scope, el, b"namespaceURI")
                    .map(|v| v.to_rust_string_lossy(scope) == "http://www.w3.org/1999/xhtml")
                    .unwrap_or(false);
                if !ns_ok {
                    continue;
                }
                let Some(ln_v) = fast_prop(scope, el, b"localName").filter(|v| v.is_string()) else {
                    continue;
                };
                let Some(cls) = reg
                    .get(scope, ln_v)
                    .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
                else {
                    continue;
                };
                let reg_ok = fast_prop(scope, el, b"customElementRegistry")
                    .map(|v| v.strict_equals(this.into()))
                    .unwrap_or(true);
                if reg_ok {
                    upgrade_element_with_state(scope, global, st_opt, slot, this, el, cls);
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
                if let Some(list_v) = call_method(scope, root, "querySelectorAll", &[star.into()])
                    && let Some(list) = as_obj(list_v) {
                        let len = prop_u32(scope, list, "length").unwrap_or(0);
                        for i in 0..len {
                            if let Some(el) = idx_obj(scope, list, i) {
                                fill_one(scope, el);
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
    let op = unpack_op(packed);

    // Hot-path `_ceUpgraded(el)` (called on every observed `setAttribute`):
    // zero `global` lookup, zero `v8::Integer` alloc, direct `Isolate::get_data(0)`.
    if op == 5 {
        let up = as_obj(args.get(0))
            .and_then(|el| fast_nid(scope, el))
            .and_then(|nid_i| {
                crate::dom_wrapper::with_fast_realm(scope, |st| {
                    st.dom_core.borrow().ce_query(nid_i).0
                })
            })
            .unwrap_or(false);
        rv.set_bool(up);
        return None;
    }

    if op == 4 {
        if let Some(el) = as_obj(args.get(0)) {
            let reg = as_obj(args.get(1));
            let nid_i = fast_nid(scope, el).unwrap_or(0);
            if let Some(r) = reg
                && let Some(rid_i) = fast_prop(scope, r, b"_ceRid")
                    .and_then(|v| v.int32_value(scope))
                    .filter(|&n| n > 0)
            {
                ce_set_upgraded_with_rid(scope, nid_i, Some(rid_i as u32));
                return None;
            }
            let slot = unpack_slot(packed);
            let global = scope.get_current_context().global(scope);
            let st_opt = get_state(scope, slot);
            ce_set_upgraded_fast(scope, global, st_opt, slot, nid_i, reg);
        }
        return None;
    }

    let slot = unpack_slot(packed);
    let global = scope.get_current_context().global(scope);

    match op {
        0 => {
            if !ce_ever(scope, global) {
                return None;
            }
            let root = as_obj(args.get(0))?;
            let include_root = args.get(1).boolean_value(scope);
            let scan_v = args.get(2);
            let st_opt = get_state(scope, slot);

            let scan_reactions = as_obj(scan_v)
                .and_then(|s| fast_prop(scope, s, b"ce"))
                .and_then(as_arr);
            if let Some(reactions) = scan_reactions {
                let root_nid = fast_nid(scope, root).unwrap_or(-1);
                let len = reactions.length();
                let has_foreign = super::domcore_node::foreign_doc_state(scope, global)
                    != Some(super::domcore_node::FOREIGN_DOC_NONE);
                for i in 0..len {
                    let Some(r) = reactions.get_index(scope, i) else {
                        continue;
                    };
                    let (nid_i, kind_is_c) = if let Some(ra) = as_arr(r) {
                        let n = idx_i32(scope, ra, 0).unwrap_or(0);
                        let is_c = ra.get_index(scope, 1).is_some_and(|kv| {
                            Local::<v8::String>::try_from(kv).ok().is_some_and(|ks| {
                                let mut buf = [0u8; 4];
                                crate::dom_wrapper::v8_str_ascii_fast(scope, ks, &mut buf)
                                    == Some("c")
                            })
                        });
                        (n, is_c)
                    } else {
                        (r.int32_value(scope).unwrap_or(0), false)
                    };
                    if (!include_root && nid_i == root_nid) || nid_i < 0 {
                        continue;
                    }
                    if !ce_process_nid_fast_with_foreign(
                        scope,
                        global,
                        st_opt,
                        slot,
                        nid_i,
                        kind_is_c,
                        has_foreign,
                    ) {
                        return None;
                    }
                }
                return None;
            }

            if let Some(root_nid_i) = fast_nid(scope, root) {
                let check_is = ce_extends_ever(scope, global);
                let nids_opt = crate::dom_wrapper::with_fast_dom_core_tree(scope, |c, dom, _| {
                    ce_collect_candidate_nids_in_dom(
                        dom,
                        c,
                        diting_dom::NodeId::new(root_nid_i as u32),
                        include_root,
                        check_is,
                        false,
                    )
                });
                if let Some(nids) = nids_opt {
                    let has_foreign = (!nids.is_empty()).then(|| {
                        super::domcore_node::foreign_doc_state(scope, global)
                            != Some(super::domcore_node::FOREIGN_DOC_NONE)
                    });
                    for nid_i in nids {
                        if !ce_process_nid_fast_with_foreign(
                            scope,
                            global,
                            st_opt,
                            slot,
                            nid_i,
                            false,
                            has_foreign.unwrap_or(true),
                        ) {
                            return None;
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
                if (nt == 1 || nt == 11)
                    && let Some(kids) = prop_obj(scope, root, "childNodes")
                {
                    let len = prop_u32(scope, kids, "length")
                        .unwrap_or(0)
                        .min(MAX_CE_BFS_NODES as u32);
                    for i in 0..len {
                        if queue.len() >= MAX_CE_BFS_NODES || scope.is_execution_terminating() {
                            break;
                        }
                        if let Some(k) = idx_obj(scope, kids, i)
                            && !visited.has(scope, k.into()).unwrap_or(false)
                        {
                            let _ = visited.add(scope, k.into());
                            queue.push(k);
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
                if queue.len() < MAX_CE_BFS_NODES
                    && let Some(kids) = prop_obj(scope, el, "childNodes")
                {
                    let len = prop_u32(scope, kids, "length")
                        .unwrap_or(0)
                        .min(MAX_CE_BFS_NODES as u32);
                    for j in 0..len {
                        if queue.len() >= MAX_CE_BFS_NODES || scope.is_execution_terminating() {
                            break;
                        }
                        if let Some(k) = idx_obj(scope, kids, j)
                            && !visited.has(scope, k.into()).unwrap_or(false)
                        {
                            let _ = visited.add(scope, k.into());
                            queue.push(k);
                        }
                    }
                }
                let nt = prop_i32(scope, el, "nodeType").unwrap_or(0);
                if nt != 1 {
                    continue;
                }
                let nid = fast_nid(scope, el).map(i64::from).unwrap_or(0);
                if !ce_process_el(scope, global, slot, el, nid, None) {
                    return None;
                }
            }
        }
        1 => {
            let scan = as_obj(args.get(0))?;
            if !fast_prop(scope, scan, b"mc").is_some_and(|v| v.boolean_value(scope)) {
                return None;
            }
            let reactions = fast_prop(scope, scan, b"dce")
                .and_then(as_arr)
                .or_else(|| prop_arr(scope, scan, "e"))?;
            if !ce_ever(scope, global) {
                return None;
            }
            for i in 0..reactions.length() {
                let Some(r) = reactions.get_index(scope, i) else {
                    continue;
                };
                let nid_i = if let Some(ra) = as_arr(r) {
                    idx_i32(scope, ra, 0).unwrap_or(-1)
                } else {
                    r.int32_value(scope).unwrap_or(-1)
                };
                if nid_i >= 0 {
                    fire_disconnected_nid(scope, global, nid_i);
                }
            }
        }
        2 => {
            if !ce_ever(scope, global) {
                return None;
            }
            let root = as_obj(args.get(0))?;
            let scan_reactions = as_obj(args.get(1))
                .and_then(|s| fast_prop(scope, s, b"ce"))
                .and_then(as_arr);
            if let Some(reactions) = scan_reactions {
                for i in 0..reactions.length() {
                    let Some(r) = reactions.get_index(scope, i) else {
                        continue;
                    };
                    let nid_i = if let Some(ra) = as_arr(r) {
                        idx_i32(scope, ra, 0).unwrap_or(-1)
                    } else {
                        r.int32_value(scope).unwrap_or(-1)
                    };
                    if nid_i >= 0 {
                        fire_disconnected_nid(scope, global, nid_i);
                    }
                }
                return None;
            }
            if let Some(root_nid_i) = fast_nid(scope, root) {
                let nids_opt = crate::dom_wrapper::with_fast_dom_core_tree(scope, |c, dom, _| {
                    ce_collect_connected_nids_in_dom(
                        dom,
                        c,
                        diting_dom::NodeId::new(root_nid_i as u32),
                    )
                });
                if let Some(nids) = nids_opt {
                    for nid_i in nids {
                        fire_disconnected_nid(scope, global, nid_i);
                    }
                    return None;
                }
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
                if nt == 1 && ce_name_registered(scope, global, slot, el) {
                    fire_disconnected(scope, global, el);
                }
            }
        }
        3 => ce_bind(scope, global, slot, args.get(0), args.get(1)),
        _ => {}
    }
});

webidl_cb!(fn cb_ce_target_acc(scope, args, mut rv) -> Option<()> {
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let op = unpack_op(packed);
    if op == 0 && ce_upgrade_target_definitely_null() {
        rv.set_null();
        return None;
    }
    let slot = unpack_slot(packed);
    let st = get_state(scope, slot)?;
    if op == 0 {
        rv_opt(&mut rv, st.get_index(scope, ST_UPGRADE_TARGET));
    } else {
        let v = args.get(0);
        ce_manual_target_set(!v.is_null_or_undefined());
        st.set_index(scope, ST_UPGRADE_TARGET, v);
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
        if len <= 32 && (s.is_onebyte() || s.contains_only_onebyte()) {
            let mut buf = [0u8; 32];
            s.write_one_byte_v2(scope, 0, &mut buf[..len], v8::WriteFlags::empty());
            return buf[..len].contains(&b'-');
        }
    }
    true
}

/// Direct native `Element.prototype.attachShadow(opts)` fast path inside
/// `cb_doc_wrap` op 2: eliminates `get_state` + `ST_ORIG_SHADOW.call()` V8 FFI
/// round-trip, String allocation for `"open"`/`"closed"`, and redundant
/// `ownerDocument` getter calls on detached main-document custom elements.
fn attach_shadow_direct<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<'s, v8::Object>,
    opts_v: Local<'s, v8::Value>,
    slot: i32,
    rv: &mut v8::ReturnValue<'_, v8::Value>,
) -> Option<()> {
    let global = scope.get_current_context().global(scope);
    let chosen = if opts_v.is_null_or_undefined() {
        None
    } else if let Some(opts_obj) = as_obj(opts_v) {
        let cer_k = istr(scope, b"customElementRegistry");
        if opts_obj
            .get(scope, cer_k.into())
            .is_some_and(|v| !v.is_undefined())
        {
            ce_option(
                scope,
                global,
                opts_v,
                "attachShadow",
                "Element",
                "ShadowRootInit",
            )?
        } else {
            None
        }
    } else {
        ce_option(
            scope,
            global,
            opts_v,
            "attachShadow",
            "Element",
            "ShadowRootInit",
        )?;
        None
    };

    let opts_obj = as_obj(opts_v);
    let mode_k = istr(scope, b"mode");
    let mut mode_buf = [0u8; 8];
    let mode_is_closed = match opts_obj
        .and_then(|o| o.get(scope, mode_k.into()))
        .and_then(|v| Local::<v8::String>::try_from(v).ok())
    {
        Some(ms) => {
            if let Some(s) = crate::dom_wrapper::v8_str_ascii_fast(scope, ms, &mut mode_buf) {
                match s {
                    "open" => false,
                    "closed" => true,
                    _ => {
                        throw_type_error(
                            scope,
                            "Failed to execute attachShadow on Element: the mode value is not a valid ShadowRootMode.",
                        );
                        return None;
                    }
                }
            } else {
                let s = ms.to_rust_string_lossy(scope);
                match s.as_str() {
                    "open" => false,
                    "closed" => true,
                    _ => {
                        throw_type_error(
                            scope,
                            "Failed to execute attachShadow on Element: the mode value is not a valid ShadowRootMode.",
                        );
                        return None;
                    }
                }
            }
        }
        None => {
            throw_type_error(
                scope,
                "Failed to execute attachShadow on Element: the mode value is not a valid ShadowRootMode.",
            );
            return None;
        }
    };
    let mode_str = if mode_is_closed { "closed" } else { "open" };

    let Some(nid_i) = fast_nid(scope, this) else {
        throw_dom_exception(
            scope,
            "Failed to execute attachShadow on Element: this element does not support attachShadow",
            "NotSupportedError",
        );
        return None;
    };
    let (rn, had_sr, host_connected, has_parent) =
        crate::dom_wrapper::with_fast_dom_tree(scope, |d| {
            let host_id = diting_dom::NodeId::new(nid_i as u32);
            if !d.0.is_valid_shadow_host_element(host_id) {
                return (-3, false, false, false);
            }
            let had = d.0.has_shadow_roots();
            let root_nid = d.shadow_attach(nid_i as u32, mode_str);
            let conn = root_nid >= 0 && d.is_connected(nid_i);
            let hp = !conn
                && d.0
                    .with_node(host_id, |n| n.parent.is_some())
                    .unwrap_or(true);
            (root_nid, had, conn, hp)
        })
        .unwrap_or((-1, false, false, true));
    if rn == -2 {
        throw_dom_exception(
            scope,
            "Failed to execute attachShadow on Element: the element already hosts a shadow tree.",
            "NotSupportedError",
        );
        return None;
    }
    if rn < 0 {
        throw_dom_exception(
            scope,
            "Failed to execute attachShadow on Element: this element does not support attachShadow",
            "NotSupportedError",
        );
        return None;
    }
    let del_f = opts_obj
        .and_then(|o| fast_prop(scope, o, b"delegatesFocus"))
        .is_some_and(|v| !v.is_undefined() && v.boolean_value(scope));
    let clon = opts_obj
        .and_then(|o| fast_prop(scope, o, b"clonable"))
        .is_some_and(|v| !v.is_undefined() && v.boolean_value(scope));
    let ser = opts_obj
        .and_then(|o| fast_prop(scope, o, b"serializable"))
        .is_some_and(|v| !v.is_undefined() && v.boolean_value(scope));
    let man = opts_obj
        .and_then(|o| fast_prop(scope, o, b"slotAssignment"))
        .and_then(|v| Local::<v8::String>::try_from(v).ok())
        .is_some_and(|s| {
            let mut sb = [0u8; 8];
            crate::dom_wrapper::v8_str_ascii_fast(scope, s, &mut sb) == Some("manual")
                || s.to_rust_string_lossy(scope) == "manual"
        });
    let shadow = super::dom_wrap_sel::mint_shadow_root(
        scope,
        global,
        rn,
        this.into(),
        mode_is_closed,
        man,
        del_f,
        clon,
        ser,
    )?;
    if del_f || clon || ser || man {
        let _ = crate::dom_wrapper::with_fast_dom_tree(scope, |d| {
            d.set_shadow_flags(rn as u32, del_f, clon, ser, man);
        });
    }
    crate::dom_wrapper::wrapper_birth(scope, rn, shadow);
    let direct_host_doc = (!host_connected)
        .then(|| {
            crate::webidl::core::v8_util::owner_doc_get(scope, this.into())
                .filter(|v| v.is_object() && !v.is_null())
        })
        .flatten();
    if !host_connected
        && (direct_host_doc.is_some() || has_parent || crate::dom_wrapper::has_child_iframes(scope))
    {
        let main_doc = super::dom_wrap_sel::cached_main_document(scope, global)
            .or_else(|| fast_prop(scope, global, b"document"));
        let host_doc_opt = direct_host_doc.or_else(|| {
            fast_prop(scope, this, b"ownerDocument").filter(|v| v.is_object() && !v.is_null())
        });
        if let Some(host_doc) =
            host_doc_opt.filter(|v| !main_doc.is_some_and(|md| v.strict_equals(md)))
        {
            crate::webidl::core::v8_util::owner_doc_set(scope, global, shadow.into(), host_doc);
        }
    }
    let sr_k = istr(scope, b"_shadowRoot");
    let _ = this.define_own_property(
        scope,
        sr_k.into(),
        shadow.into(),
        v8::PropertyAttribute::DONT_ENUM,
    );
    if !had_sr {
        let tv = v8::Boolean::new(scope, true);
        priv_set(scope, global, b"diting#g:shadowEver", tv.into());
    }
    if let Some(reg) = chosen {
        ce_bind(scope, global, slot, shadow.into(), reg);
    }
    rv.set(shadow.into());
    Some(())
}

// Document / Element scoped-registry wrappers:
// 0: Document.prototype.createElement(t, options)
// 1: Document.prototype.createElementNS(ns, t, options)
// 2: Element.prototype.attachShadow(opts)
webidl_cb!(fn cb_doc_wrap(scope, args, mut rv) -> Option<()> {
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let op = unpack_op(packed);
    let this = args.this();

    // Hot-path bypass for `document.createElement('div')` and hyphenated tags:
    // skip `global`, `get_state`, and JS FFI round-trips when no scoped CE
    // bindings exist and `options` is null/undefined.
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
        if options.is_null_or_undefined()
            && !ce_binds_active_fast(scope)
            && let Ok(ts) = Local::<v8::String>::try_from(t)
        {
            let len = ts.length();
            if len <= 32 && (ts.is_onebyte() || ts.contains_only_onebyte()) {
                let mut buf = [0u8; 32];
                ts.write_one_byte_v2(scope, 0, &mut buf[..len], v8::WriteFlags::empty());
                if let Ok(raw) = std::str::from_utf8(&buf[..len]) {
                    let el_v = super::domcore_doc::doc_create_elem_with_str(scope, this, ts, raw)?;
                    if buf[..len].contains(&b'-')
                        && let Some(el) = as_obj(el_v)
                    {
                        let global = scope.get_current_context().global(scope);
                        let reg_v = if super::dom_wrap_sel::is_main_document_fast(scope, global, this) {
                            fast_prop(scope, global, b"customElements")
                                .unwrap_or_else(|| v8::undefined(scope).into())
                        } else {
                            fast_prop(scope, this, b"_customElementRegistry")
                                .filter(|v| v.is_null() || v.is_object())
                                .unwrap_or_else(|| {
                                    fast_prop(scope, global, b"customElements")
                                        .unwrap_or_else(|| v8::undefined(scope).into())
                                })
                        };
                        let slot = unpack_slot(packed);
                        ce_upgrade_from_with_state(scope, global, None, slot, el, reg_v, raw);
                    }
                    rv.set(el_v);
                    return None;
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
        if options.is_null_or_undefined()
            && (ns.is_null_or_undefined() || ns.is_string())
            && !ce_binds_active_fast(scope)
            && !maybe_has_hyphen(scope, t)
        {
            rv_opt(&mut rv, super::domcore_doc::doc_create_elem_ns_direct(scope, this, ns, t));
            return None;
        }
    } else if op == 2 {
        if !crate::webidl::finalize::finalize_ladders::check_min_args(
            scope,
            args.length(),
            1,
            "Element",
            "attachShadow",
        ) {
            return None;
        }
        let slot = unpack_slot(packed);
        attach_shadow_direct(scope, this, args.get(0), slot, &mut rv);
        return None;
    }

    let slot = unpack_slot(packed);
    let global = scope.get_current_context().global(scope);
    let st = get_state(scope, slot)?;

    match op {
        0 => {
            let t = args.get(0);
            let options = args.get(1);
            let chosen = if options.is_null_or_undefined() {
                None
            } else {
                ce_option(
                    scope,
                    global,
                    options,
                    "createElement",
                    "Document",
                    "ElementCreationOptions",
                )?
            };
            let el_v = super::domcore_doc::doc_create_elem_direct(scope, this, t)?;
            if chosen.is_none() && iframe_doc_has_no_ce_definitions(scope, this) {
                rv.set(el_v);
                return None;
            }
            let has_hyphen = maybe_has_hyphen(scope, t);
            let binds_ever = idx_bool(scope, st, ST_BINDS_EVER);
            if options.is_null_or_undefined() && !binds_ever && !has_hyphen {
                rv.set(el_v);
                return None;
            }
            let inherited =
                chosen.unwrap_or_else(|| ce_get_binding(scope, global, slot, this.into()));
            let win_ce = fast_prop(scope, global, b"customElements")
                .unwrap_or_else(|| v8::undefined(scope).into());
            // Nodes minted for an `_IframeDocument` inherit its own non-null
            // `_customElementRegistry` via `ownerDocument._customElementRegistry`,
            // so skip per-element `ce_bind` unless an explicit scoped/null registry
            // applies (`chosen.is_some()` or detached `new Document()`).
            let inherited_from_doc_cer = chosen.is_none()
                && fast_prop(scope, this, b"_customElementRegistry")
                    .and_then(as_obj)
                    .is_some_and(|cer| inherited.strict_equals(cer.into()));
            if chosen.is_some() || (!inherited_from_doc_cer && !inherited.same_value(win_ce)) {
                ce_bind(scope, global, slot, el_v, inherited);
            }
            if (!options.is_null_or_undefined() || has_hyphen)
                && let Some(reg_o) = as_obj(inherited)
                && cer_has_defs(scope, reg_o)
                && let Some(el) = as_obj(el_v)
            {
                let ts = t.to_rust_string_lossy(scope);
                ce_upgrade_from_with_state(scope, global, Some(st), slot, el, inherited, &ts);
            }
            rv.set(el_v);
        }
        1 => {
            let ns = args.get(0);
            let t = args.get(1);
            let options = args.get(2);
            let chosen = if options.is_null_or_undefined() {
                None
            } else {
                ce_option(
                    scope,
                    global,
                    options,
                    "createElementNS",
                    "Document",
                    "ElementCreationOptions",
                )?
            };
            let el_v = super::domcore_doc::doc_create_elem_ns_direct(scope, this, ns, t)?;
            if chosen.is_none() && iframe_doc_has_no_ce_definitions(scope, this) {
                rv.set(el_v);
                return None;
            }
            let has_hyphen = maybe_has_hyphen(scope, t);
            let binds_ever = idx_bool(scope, st, ST_BINDS_EVER);
            if options.is_null_or_undefined() && !binds_ever && !has_hyphen {
                rv.set(el_v);
                return None;
            }
            let inherited =
                chosen.unwrap_or_else(|| ce_get_binding(scope, global, slot, this.into()));
            let win_ce = fast_prop(scope, global, b"customElements")
                .unwrap_or_else(|| v8::undefined(scope).into());
            let inherited_from_doc_cer = chosen.is_none()
                && fast_prop(scope, this, b"_customElementRegistry")
                    .and_then(as_obj)
                    .is_some_and(|cer| inherited.strict_equals(cer.into()));
            if chosen.is_some() || (!inherited_from_doc_cer && !inherited.same_value(win_ce)) {
                ce_bind(scope, global, slot, el_v, inherited);
            }
            if (!options.is_null_or_undefined() || has_hyphen)
                && let Some(reg_o) = as_obj(inherited)
                && cer_has_defs(scope, reg_o)
            {
                let ns_s = if ns.is_null_or_undefined() {
                    String::new()
                } else {
                    ns.to_rust_string_lossy(scope)
                };
                if ns_s == "http://www.w3.org/1999/xhtml"
                    && let Some(el) = as_obj(el_v)
                {
                    let ts = t.to_rust_string_lossy(scope);
                    ce_upgrade_from_with_state(scope, global, Some(st), slot, el, inherited, &ts);
                }
            }
            rv.set(el_v);
        }
        _ => {}
    }
});

pub fn install_custom_elements(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let st = v8::Array::new(scope, 6);
    let null_v = v8::null(scope);
    let false_v = v8::Boolean::new(scope, false);
    st.set_index(scope, ST_UPGRADE_TARGET, null_v.into());
    if let Some(mc) = prop_fn(scope, global, "Map")
        && let Some(m) = mc.new_instance(scope, &[])
    {
        st.set_index(scope, ST_REG_OBJECTS, m.into());
    }
    st.set_index(scope, ST_BINDS_EVER, false_v.into());
    priv_set(scope, global, b"diting#g:ceState", st.into());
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
        if let Some(cer_ctor) = as_fn(cer_ctor_obj)
            && let Some(inst) = cer_ctor.new_instance(scope, &[])
        {
            set_prop(scope, global, "customElements", inst.into());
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
            && !proto.has_own_property(scope, rk.into()).unwrap_or(false)
        {
            let mut desc = v8::PropertyDescriptor::new_from_get_set(
                reg_get.into(),
                v8::undefined(scope).into(),
            );
            desc.set_enumerable(true);
            desc.set_configurable(true);
            let _ = proto.define_property(scope, rk.into(), &desc);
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
        && let Some(orig) = get_prop(scope, el_proto, "attachShadow")
    {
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

pub(crate) fn is_text_entry_element(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
) -> bool {
    let tag = get_prop(scope, el, "tagName")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope).to_ascii_lowercase())
        .unwrap_or_default();
    if tag == "textarea" {
        return true;
    }
    let attr = |scope: &mut v8::PinScope<'_, '_>, name: &[u8]| {
        let k = istr(scope, name);
        call_method(scope, el, "getAttribute", &[k.into()])
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope).to_ascii_lowercase())
    };
    const NON_TEXT: &[&str] = &[
        "button", "submit", "reset", "image", "checkbox", "radio", "range", "color", "file",
        "hidden",
    ];
    if tag == "input" {
        return !NON_TEXT.contains(&attr(scope, b"type").as_deref().unwrap_or("text"));
    }
    attr(scope, b"contenteditable")
        .is_some_and(|v| matches!(v.trim(), "" | "true" | "plaintext-only"))
}

webidl_cb!(pub(crate) fn cb_elem_focus_hook(scope, global, args) -> Option<()> {
    let orig = crate::webidl::window::tail_dom_canvas::read_patch_slot(
        scope,
        global,
        args.data().int32_value(scope).unwrap_or(-1),
    )
    .and_then(as_fn)?;
    let _ = crate::webidl::finalize::finalize_ladders::call_forwarded(
        scope,
        orig,
        args.this().into(),
        &args,
    );
});

webidl_cb!(pub(crate) fn cb_elem_blur_hook(scope, global, args) -> Option<()> {
    let this = args.this();
    let orig = crate::webidl::window::tail_dom_canvas::read_patch_slot(
        scope,
        global,
        args.data().int32_value(scope).unwrap_or(-1),
    )
    .and_then(as_fn)?;
    orig.call(scope, this.into(), &[])?;
    let still_active = prop_obj(scope, global, "document")
        .and_then(|d| get_prop(scope, d, "activeElement"))
        .is_some_and(|ae| ae.strict_equals(this.into()));
    if !still_active {
        crate::dom_direct::mutate_dom_and_invalidate_epoch(scope, |d| {
            d.set_focus_visible(-1, false, false, -1)
        });
    }
});

pub(crate) fn dedup_rev_join<'a>(rev_lines: impl Iterator<Item = &'a str>) -> String {
    let mut seen: std::collections::HashSet<&'a str> = std::collections::HashSet::new();
    let mut out: Vec<&'a str> = Vec::new();
    for line in rev_lines {
        if seen.insert(line) {
            out.push(line);
        }
    }
    if out.is_empty() {
        return String::new();
    }
    out.reverse();
    format!("{}\n", out.join("\n"))
}

webidl_cb!(
    /// `ShadowRoot.prototype.styleSheets` (excludes `adoptedStyleSheets`).
    pub(crate) fn cb_shadow_stylesheets_get(scope, global, args, mut rv) {
        let sheets = v8::Array::new(scope, 0);
        let mut idx = 0u32;
        let qsel = v8_str(scope, "style, link");
        if let Some(list) = call_method(scope, args.this(), "querySelectorAll", &[qsel.into()]).and_then(as_obj) {
            for i in 0..prop_u32(scope, list, "length").unwrap_or(0) {
                if let Some(el) = list.get_index(scope, i)
                    && let Some(sh) = call_global(scope, global, "_elementSheet", &[el]).filter(|v| v.is_object() && !v.is_null())
                {
                    let _ = sheets.set_index(scope, idx, sh);
                    idx += 1;
                }
            }
        }
        rv.set(call_global(scope, global, "_sheetList", &[sheets.into()]).unwrap_or_else(|| sheets.into()));
    }
);
