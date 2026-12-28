//! Core helpers, Rust CE state bridge, and upgrade/disconnect walks for `custom_elements`.

use crate::webidl::core::convert::throw_type_error;
pub(crate) use crate::webidl::core::v8_util::{pack_data, unpack_op, unpack_slot};
use crate::webidl::core::v8_util::{
    priv_call, priv_get_arr, priv_get_bool, priv_get_fn, priv_set_bool,
};
use crate::webidl::fetch::blob_form::{call_global, get_prop, v8_str};
use v8::Local;

pub(crate) const PRIV_CER_HAS_DEFS: &[u8] = b"diting#cerHasDefs";
pub(crate) const PRIV_CER_HAS_EXTENDS: &[u8] = b"diting#cerHasExtends";

pub(crate) const CE_RESERVED: &[&str] = &[
    "annotation-xml",
    "color-profile",
    "font-face",
    "font-face-src",
    "font-face-uri",
    "font-face-format",
    "font-face-name",
    "missing-glyph",
];

// State array inside slot:
// 0: __ceUpgradeTarget (Value, initially null)
// 1: _ceRegObjects (Map: rid -> registry)
// 2: __ceBindsEver (bool)
// 3: origCreate (Document.prototype.createElement)
// 4: origNS (Document.prototype.createElementNS)
// 5: origShadow (Element.prototype.attachShadow)
pub(crate) const ST_UPGRADE_TARGET: u32 = 0;
pub(crate) const ST_REG_OBJECTS: u32 = 1;
pub(crate) const ST_BINDS_EVER: u32 = 2;
pub(crate) const ST_ORIG_CREATE: u32 = 3;
pub(crate) const ST_ORIG_NS: u32 = 4;
pub(crate) const ST_ORIG_SHADOW: u32 = 5;

pub(crate) use crate::webidl::core::v8_util::alloc_slot;

pub(crate) use crate::webidl::core::v8_util::get_slot;

pub(crate) use crate::webidl::core::v8_util::mk_i32_fn as mk_fn;

use crate::webidl::core::v8_util::{as_arr, as_obj, idx_obj, prop_bool, prop_i32, prop_obj};
pub(crate) use crate::webidl::fetch::blob_form::call_method;

pub(crate) fn get_state<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    slot: i32,
) -> Option<Local<'s, v8::Array>> {
    let global = scope.get_current_context().global(scope);
    get_slot(scope, global, slot).and_then(as_arr)
}

pub(crate) fn is_valid_ce_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_lowercase() {
        return false;
    }
    let mut saw_hyphen = false;
    for c in chars {
        if c.is_ascii_uppercase() {
            return false;
        }
        if matches!(c, '\0' | '\t' | '\n' | '\u{000C}' | '\r' | ' ' | '/' | '>') {
            return false;
        }
        if c == '-' {
            saw_hyphen = true;
        }
    }
    saw_hyphen && !CE_RESERVED.contains(&name)
}

pub(crate) fn is_constructor_ce(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    val: Local<v8::Value>,
) -> bool {
    if !val.is_function() {
        return false;
    }
    v8::tc_scope!(let tc, scope);
    let Some(refl) = prop_obj(tc, global, "Reflect") else {
        return false;
    };
    let Some(obj_ctor) = get_prop(tc, global, "Object") else {
        return false;
    };
    let empty = v8::Array::new(tc, 0);
    let ok = call_method(tc, refl, "construct", &[obj_ctor, empty.into(), val]).is_some();
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
        return false;
    }
    ok
}

pub(crate) fn is_instance_of(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    val: Local<v8::Value>,
    ctor_name: &str,
) -> bool {
    let Some(raw_obj) = as_obj(val) else {
        return false;
    };
    let Some(obj) = crate::webidl::core::dispatch::unwrap_platform_proxy(scope, raw_obj) else {
        return false;
    };
    let Some(proto) = prop_obj(scope, global, ctor_name)
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(as_obj)
    else {
        return false;
    };
    let mut cur = obj.get_prototype(scope);
    while let Some(p) = cur {
        if p.is_null() {
            break;
        }
        if crate::webidl::iframe::iframe_proto::proto_matches(scope, p, proto.into()) {
            return true;
        }
        cur = as_obj(p).and_then(|o| o.get_prototype(scope));
    }
    false
}

pub(crate) fn ce_get(
    scope: &mut v8::PinScope<'_, '_>,
    _global: Local<v8::Object>,
    nid: i64,
) -> (bool, bool) {
    let Ok(nid_i) = i32::try_from(nid) else {
        return (false, false);
    };
    crate::dom_core::with_dom_core_ref(scope, |c| {
        let (up, conn, _) = c.ce_query(nid_i);
        (up, conn)
    })
    .unwrap_or((false, false))
}

pub(crate) fn ce_set(
    scope: &mut v8::PinScope<'_, '_>,
    _global: Local<v8::Object>,
    nid: i64,
    up: bool,
    conn: bool,
    rid: Option<i64>,
) {
    let Ok(nid_i) = i32::try_from(nid) else {
        return;
    };
    let rid_u = rid.and_then(|r| u32::try_from(r).ok()).filter(|&r| r != 0);
    let _ = crate::dom_core::with_dom_core_and_tree(scope, |c, dom| {
        c.ce_mark(dom, nid_i, up, conn, rid_u)
    });
}

pub(crate) fn ce_registry_id(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    slot: i32,
    reg: Local<v8::Object>,
) -> i64 {
    if let Some(existing) = get_prop(scope, reg, "_ceRid")
        && existing.boolean_value(scope)
    {
        return existing.number_value(scope).unwrap_or(0.0) as i64;
    }
    let rid = crate::dom_core::with_dom_core_ref(scope, |c| i64::from(c.ce_registry_alloc()))
        .unwrap_or(0);
    let rv = v8::Number::new(scope, rid as f64);
    let key = v8_str(scope, "_ceRid");
    let _ = call_global(scope, global, "__def", &[reg.into(), key.into(), rv.into()]);
    if let Some(st) = get_state(scope, slot)
        && let Some(map) = idx_obj(scope, st, ST_REG_OBJECTS)
    {
        let _ = call_method(scope, map, "set", &[rv.into(), reg.into()]);
    }
    rid
}

pub(crate) fn ce_set_upgraded(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    slot: i32,
    el: Local<v8::Object>,
    reg: Option<Local<v8::Object>>,
) {
    let nid = crate::dom_wrapper::dom_node_nid(scope, el)
        .map(f64::from)
        .unwrap_or(0.0) as i64;
    let (_, conn) = ce_get(scope, global, nid);
    let rid = reg.map(|r| ce_registry_id(scope, global, slot, r));
    ce_set(scope, global, nid, true, conn, rid);
}

pub(crate) fn ce_ever(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) -> bool {
    super::domcore_scan::ce_ever_fast(scope, global)
}

#[inline]
pub(crate) fn cer_has_defs(scope: &mut v8::PinScope<'_, '_>, cer: Local<'_, v8::Object>) -> bool {
    priv_get_bool(scope, cer, PRIV_CER_HAS_DEFS)
}

#[inline]
pub(crate) fn cer_has_extends(
    scope: &mut v8::PinScope<'_, '_>,
    cer: Local<'_, v8::Object>,
) -> bool {
    priv_get_bool(scope, cer, PRIV_CER_HAS_EXTENDS)
}

/// Fast check for whether any node in the realm currently holds an explicit
/// `ce_node_reg` custom-element registry binding. Falls back to `DomCore`
/// after `ce_binds_ever` has latched so iframe teardowns recover the hot path.
#[inline]
pub(crate) fn ce_binds_active_fast(scope: &v8::PinScope<'_, '_>) -> bool {
    if crate::dom_wrapper::cached_ce_binds_ever_fast(scope) == Some(false) {
        return false;
    }
    crate::dom_core::with_dom_core_ref(scope, |c| !c.ce_node_reg.borrow().is_empty())
        .unwrap_or(true)
}

/// True when `doc` carries an own non-null `CustomElementRegistry` with zero
/// defined custom elements.
#[inline]
pub(crate) fn iframe_doc_has_no_ce_definitions(
    scope: &mut v8::PinScope<'_, '_>,
    doc: Local<'_, v8::Object>,
) -> bool {
    prop_obj(scope, doc, "_customElementRegistry").is_some_and(|cer| !cer_has_defs(scope, cer))
}

/// True when an `_IframeDocument` can safely skip `ce_bind` and `ce_upgrade_from`
/// for a known non-hyphenated HTML/SVG tag created with `options === undefined`:
/// `doc._customElementRegistry` is a non-null registry object (so newly minted
/// nodes inherit it via `ownerDocument._customElementRegistry`) and that registry
/// has no customized built-ins (`{ extends: ... }`).
#[inline]
pub(crate) fn iframe_doc_can_skip_ce_for_known_tag(
    scope: &mut v8::PinScope<'_, '_>,
    doc: Local<'_, v8::Object>,
) -> bool {
    prop_obj(scope, doc, "_customElementRegistry").is_some_and(|cer| !cer_has_extends(scope, cer))
}

/// Reset sticky custom-element / FACE realm latches (`ST_BINDS_EVER`,
/// `diting#g:ceEver`, and `diting#g:faceEver`) when an iframe tears down and
/// no corresponding live entries remain in `DomCore` / `DomTree`.
pub(crate) fn reset_ce_binds_ever_if_empty(
    scope: &mut v8::PinScope<'_, '_>,
    top_global: Local<'_, v8::Object>,
) {
    let had_face_ever = priv_get_bool(scope, top_global, b"diting#g:faceEver");
    let Some((node_reg_empty, state_empty, obs_empty, remaining_ce_nids)) =
        crate::dom_core::with_dom_core_ref(scope, |c| {
            let nr_empty = c.ce_node_reg.borrow().is_empty();
            let cs = c.ce_state.borrow();
            let st_empty = cs.is_empty();
            let ob_empty = c.ce_observed.borrow().values().all(|m| m.is_empty());
            let rem_nids: Vec<diting_dom::NodeId> = if !st_empty && had_face_ever {
                cs.keys().copied().collect()
            } else {
                Vec::new()
            };
            (nr_empty, st_empty, ob_empty, rem_nids)
        })
    else {
        return;
    };
    if node_reg_empty {
        if let Some(st) = priv_get_arr(scope, top_global, b"diting#g:ceState") {
            let fv = v8::Boolean::new(scope, false);
            st.set_index(scope, ST_BINDS_EVER, fv.into());
        }
        crate::dom_wrapper::reset_ce_binds_ever(scope);
    }
    if state_empty
        && obs_empty
        && prop_obj(scope, top_global, "customElements").is_none_or(|mc| !cer_has_defs(scope, mc))
    {
        priv_set_bool(scope, top_global, b"diting#g:ceEver", false);
    }
    if had_face_ever {
        let any_face = !remaining_ce_nids.is_empty()
            && crate::dom_direct::with_dom_tree_ref(scope, |dom| {
                remaining_ce_nids
                    .iter()
                    .any(|&nid| dom.0.is_form_associated(nid))
            })
            .unwrap_or(true);
        if !any_face {
            priv_set_bool(scope, top_global, b"diting#g:faceEver", false);
        }
    }
}

/// Pure-Rust single-borrow pre-scan returning `true` only if the shadow-including
/// subtree rooted at `root_nid` contains at least one custom-element candidate
/// (a hyphenated tag name or an `is` attribute). Lets callers such as
/// `Document.importNode` and `DocumentFragment.cloneNode` skip JS
/// `__upgradeCustomElementsIn` completely for plain HTML `<template>` fragments.
pub(crate) fn subtree_may_have_custom_elements(
    scope: &v8::PinScope<'_, '_>,
    root_nid: i32,
    include_root: bool,
) -> bool {
    if root_nid < 0 {
        return true;
    }
    crate::dom_direct::with_dom_tree_ref(scope, |d| {
        d.0.subtree_has_custom_element_candidate(
            diting_dom::NodeId::new(root_nid as u32),
            include_root,
        )
    })
    .unwrap_or(true)
}

pub(crate) fn ce_registry_for_el<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
    el: Local<'_, v8::Object>,
) -> Option<(Local<'s, v8::Object>, Local<'s, v8::Object>)> {
    let mut ce_val = ce_get_binding(scope, global, slot, el.into());
    if ce_val.is_null()
        && prop_bool(scope, el, "isConnected")
        && let Some(root) = call_method(scope, el, "getRootNode", &[]).filter(|v| v.is_object())
    {
        let root_ce = ce_get_binding(scope, global, slot, root);
        if root_ce.is_object() && !root_ce.is_null() {
            ce_bind(scope, global, slot, el.into(), root_ce);
            ce_val = root_ce;
        }
    }
    let ce_obj = as_obj(ce_val)?;
    let reg = prop_obj(scope, ce_obj, "_registry")?;
    let size = prop_i32(scope, reg, "size").unwrap_or(0);
    if size > 0 { Some((ce_obj, reg)) } else { None }
}

pub(crate) fn ce_name_registered(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    slot: i32,
    el: Local<v8::Object>,
) -> bool {
    let Some((_, reg)) = ce_registry_for_el(scope, global, slot, el) else {
        return false;
    };
    let Some(ln) = get_prop(scope, el, "localName") else {
        return false;
    };
    call_method(scope, reg, "has", &[ln])
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false)
}

/// Upgrade an un-upgraded custom element or fire `connectedCallback` on an
/// already-upgraded connected custom element using the element's own
/// `CustomElementRegistry` (main window, iframe window, or scoped registry).
/// Returns `false` only if execution is terminating.
pub(crate) fn ce_process_el(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
    el: Local<'_, v8::Object>,
    nid: i64,
    kind: Option<&str>,
) -> bool {
    let Some((ce_obj, reg)) = ce_registry_for_el(scope, global, slot, el) else {
        return true;
    };
    let Some(ln) = get_prop(scope, el, "localName") else {
        return true;
    };
    let Some(cls) = call_method(scope, reg, "get", &[ln]) else {
        return true;
    };
    if !cls.boolean_value(scope) {
        return true;
    }
    let (up, conn) = ce_get(scope, global, nid);
    if !up && kind != Some("c") {
        let _ = call_method(scope, ce_obj, "_upgradeElement", &[el.into(), cls]);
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
                    return false;
                }
                tc.reset();
            }
        }
    }
    true
}

pub(crate) fn ce_get_binding<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
    node: Local<'_, v8::Value>,
) -> Local<'s, v8::Value> {
    let win_ce =
        get_prop(scope, global, "customElements").unwrap_or_else(|| v8::undefined(scope).into());
    let Some(nobj) = as_obj(node) else {
        return win_ce;
    };
    let fallback_ce = if let Some(doc_cer) =
        get_prop(scope, nobj, "_customElementRegistry").filter(|v| v.is_null() || v.is_object())
    {
        if !doc_cer.is_null() {
            return doc_cer;
        }
        doc_cer
    } else {
        prop_obj(scope, nobj, "ownerDocument")
            .and_then(|od| get_prop(scope, od, "_customElementRegistry"))
            .filter(|v| v.is_null() || v.is_object())
            .unwrap_or(win_ce)
    };
    let Some(nid_v) = crate::dom_wrapper::dom_node_nid_opt(scope, nobj) else {
        return fallback_ce;
    };
    let binds_ever = get_state(scope, slot)
        .and_then(|st| st.get_index(scope, ST_BINDS_EVER))
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false);
    if !binds_ever {
        return fallback_ce;
    }
    let r = nid_v
        .int32_value(scope)
        .and_then(|ni| crate::dom_core::with_dom_core_ref(scope, |c| c.ce_bind_query(ni)))
        .unwrap_or(-1);
    if r < 0 {
        return fallback_ce;
    }
    if r == 0 {
        return v8::null(scope).into();
    }
    if let Some(st) = get_state(scope, slot)
        && let Some(map) = idx_obj(scope, st, ST_REG_OBJECTS)
    {
        let rv = v8::Number::new(scope, r as f64);
        if let Some(found) = call_method(scope, map, "get", &[rv.into()])
            && !found.is_undefined()
        {
            return found;
        }
    }
    v8::null(scope).into()
}

pub(crate) fn ce_bind(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    slot: i32,
    node: Local<v8::Value>,
    reg: Local<v8::Value>,
) {
    let Some(nobj) = as_obj(node) else {
        return;
    };
    let Some(nid_v) = crate::dom_wrapper::dom_node_nid_opt(scope, nobj) else {
        return;
    };
    if let Some(st) = get_state(scope, slot) {
        let t = v8::Boolean::new(scope, true);
        st.set_index(scope, ST_BINDS_EVER, t.into());
    }
    crate::dom_wrapper::set_cached_ce_binds_ever(scope);
    let rid_u32 = if reg.is_null_or_undefined() {
        0u32
    } else if let Some(robj) = as_obj(reg) {
        u32::try_from(ce_registry_id(scope, global, slot, robj)).unwrap_or(0)
    } else {
        0u32
    };
    if let Some(nid_i) = nid_v.int32_value(scope) {
        let _ = crate::dom_core::with_dom_core_ref(scope, |c| c.ce_bind(nid_i, rid_u32));
    }
}

pub(crate) fn upgrade_element(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    slot: i32,
    reg: Local<v8::Object>,
    el: Local<v8::Object>,
    cls: Local<v8::Value>,
) {
    let nid = crate::dom_wrapper::dom_node_nid(scope, el)
        .map(f64::from)
        .unwrap_or(0.0) as i64;
    if ce_get(scope, global, nid).0 || prop_bool(scope, el, "_ceFailed") {
        return;
    }
    ce_set_upgraded(scope, global, slot, el, Some(reg));
    v8::tc_scope!(let tc, scope);
    let orig_proto = el.get_prototype(tc);
    if let Some(cls_obj) = as_obj(cls) {
        if let Some(proto) = get_prop(tc, cls_obj, "prototype") {
            let _ = el.set_prototype(tc, proto);
        }
        crate::webidl::window::face::face_mark_if_needed(tc, global, el, cls_obj);
    }
    let prev = get_state(tc, slot)
        .and_then(|st| st.get_index(tc, ST_UPGRADE_TARGET))
        .unwrap_or_else(|| v8::null(tc).into());
    if let Some(st) = get_state(tc, slot) {
        st.set_index(tc, ST_UPGRADE_TARGET, el.into());
    }
    let mut ctor_err: Option<Local<v8::Value>> = None;
    {
        v8::tc_scope!(let inner_tc, tc);
        if let Some(refl) = prop_obj(inner_tc, global, "Reflect") {
            let empty = v8::Array::new(inner_tc, 0);
            let _ = call_method(inner_tc, refl, "construct", &[cls, empty.into()]);
        }
        if inner_tc.has_caught() {
            ctor_err = inner_tc.exception();
            diting_runtime::tc_reset_safe!(inner_tc);
        }
    }
    if let Some(st) = get_state(tc, slot) {
        st.set_index(tc, ST_UPGRADE_TARGET, prev);
    }
    if let Some(ex) = ctor_err {
        ce_set(tc, global, nid, false, false, None);
        if let Some(op) = orig_proto {
            let _ = el.set_prototype(tc, op);
        }
        let bt = v8::Boolean::new(tc, true);
        crate::webidl::html::htmlelem_core::def_own_hidden(tc, el, "_ceFailed", bt.into());
        let _ = crate::webidl::core::v8_util::priv_call(
            tc,
            global,
            b"diting#g:reportUncaughtError",
            &[ex],
        );
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
        }
        return;
    }

    let mut deferred_nonce_hide: Option<String> = None;
    if let Ok(nid_i) = i32::try_from(nid) {
        let (attrs, pending_nonce) = crate::dom_core::with_dom_core_and_tree(tc, |c, dom| {
            (
                c.ce_upgrade_attrs(dom, nid_i),
                dom.take_ce_pending_nonce_hide(diting_dom::NodeId::new(nid_i as u32)),
            )
        })
        .unwrap_or_default();
        if !attrs.is_empty() && priv_get_fn(tc, global, b"diting#g:ceAttrInvoke").is_some() {
            let nl: Local<v8::Value> = v8::null(tc).into();
            for (local, mut val, ns) in attrs {
                if local == "nonce"
                    && ns.is_none()
                    && val.is_empty()
                    && let Some(ref orig) = pending_nonce
                {
                    val = orig.clone();
                    deferred_nonce_hide = Some(orig.clone());
                }
                let a0: Local<v8::Value> = v8_str(tc, &local).into();
                let a2: Local<v8::Value> = v8_str(tc, &val).into();
                let a3: Local<v8::Value> =
                    ns.as_deref().map(|s| v8_str(tc, s).into()).unwrap_or(nl);
                let _ = priv_call(
                    tc,
                    global,
                    b"diting#g:ceAttrInvoke",
                    &[el.into(), a0, nl, a2, a3],
                );
            }
        }
    }
    let connected = prop_bool(tc, el, "isConnected");
    if connected {
        ce_set(tc, global, nid, true, true, None);
        if get_prop(tc, el, "connectedCallback")
            .map(|v| v.is_function())
            .unwrap_or(false)
        {
            v8::tc_scope!(let cb_tc, tc);
            let _ = call_method(cb_tc, el, "connectedCallback", &[]);
            if cb_tc.has_caught() {
                diting_runtime::tc_reset_safe!(cb_tc);
            }
        }
        if let Some(orig) = deferred_nonce_hide {
            let nl: Local<v8::Value> = v8::null(tc).into();
            let a0: Local<v8::Value> = v8_str(tc, "nonce").into();
            let a1: Local<v8::Value> = v8_str(tc, &orig).into();
            let a2: Local<v8::Value> = v8_str(tc, "").into();
            let _ = priv_call(
                tc,
                global,
                b"diting#g:ceAttrInvoke",
                &[el.into(), a0, a1, a2, nl],
            );
        }
    } else {
        ce_set_upgraded(tc, global, slot, el, Some(reg));
    }
    crate::webidl::window::face::sync_face_form_one(tc, global, el);
    crate::webidl::window::face::sync_face_disabled_one(tc, el);
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
    }
}

pub(crate) fn ce_upgrade_from(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    el: Local<v8::Object>,
    reg_v: Local<v8::Value>,
    name: &str,
) {
    let Some(reg) = as_obj(reg_v) else {
        return;
    };
    if !cer_has_defs(scope, reg) {
        return;
    }
    let Some(map) = prop_obj(scope, reg, "_registry") else {
        return;
    };
    let low = v8_str(scope, &name.to_ascii_lowercase());
    let Some(cls) = call_method(scope, map, "get", &[low.into()]) else {
        return;
    };
    if cls.boolean_value(scope) {
        let nid = crate::dom_wrapper::dom_node_nid(scope, el)
            .map(f64::from)
            .unwrap_or(0.0) as i64;
        if !ce_get(scope, global, nid).0 {
            let _ = call_method(scope, reg, "_upgradeElement", &[el.into(), cls]);
        }
    }
}

pub(crate) fn ce_option<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    options: Local<'s, v8::Value>,
    fn_name: &str,
    iface: &str,
    dict: &str,
) -> Option<Option<Local<'s, v8::Value>>> {
    if options.is_null_or_undefined() {
        return Some(None);
    }
    let Some(opt_obj) = as_obj(options) else {
        throw_type_error(
            scope,
            &format!(
                "Failed to execute '{fn_name}' on '{iface}': The provided value is not of type '{dict}'."
            ),
        );
        return None;
    };
    let key = v8_str(scope, "customElementRegistry");
    if !opt_obj.has_own_property(scope, key.into()).unwrap_or(false) {
        return Some(None);
    }
    let v = get_prop(scope, opt_obj, "customElementRegistry")
        .unwrap_or_else(|| v8::undefined(scope).into());
    if v.is_null() || is_instance_of(scope, global, v, "CustomElementRegistry") {
        return Some(Some(v));
    }
    throw_type_error(
        scope,
        &format!(
            "Failed to execute '{fn_name}' on '{iface}': Failed to read the 'customElementRegistry' property from '{dict}': Failed to convert value to 'CustomElementRegistry'."
        ),
    );
    None
}

pub(crate) fn fire_disconnected(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    el: Local<v8::Object>,
) {
    let nid = crate::dom_wrapper::dom_node_nid(scope, el)
        .map(f64::from)
        .unwrap_or(0.0) as i64;
    let (up, conn) = ce_get(scope, global, nid);
    if !conn {
        return;
    }
    ce_set(scope, global, nid, up, false, None);
    if get_prop(scope, el, "disconnectedCallback")
        .map(|v| v.is_function())
        .unwrap_or(false)
    {
        v8::tc_scope!(let tc, scope);
        let _ = call_method(tc, el, "disconnectedCallback", &[]);
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
        }
    }
}
