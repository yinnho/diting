//! Core helpers, Rust CE state bridge, and upgrade/disconnect walks for `custom_elements`.

use super::custom_elements::ce_registry_store::{self, CeCallbackLookup, CeDef, CeDisconnectStep};
use crate::webidl::core::convert::throw_type_error;
use crate::webidl::core::v8_util::{
    as_arr, as_fn, as_map, as_obj, idx_obj, istr, priv_get_arr, priv_get_bool, priv_set_bool,
    prop_bool, prop_obj,
};
pub(crate) use crate::webidl::core::v8_util::{pack_data, unpack_op, unpack_slot};
use crate::webidl::fetch::blob_form::get_prop;
use std::rc::Rc;
use v8::Local;

pub(crate) const PRIV_CER_HAS_DEFS: &[u8] = b"diting#cerHasDefs";
pub(crate) const PRIV_CER_HAS_EXTENDS: &[u8] = b"diting#cerHasExtends";
pub(crate) const PRIV_CLS_NOT_FACE: &[u8] = b"diting#clsNotFace";

use std::cell::Cell;
use std::sync::atomic::{AtomicUsize, Ordering};

static ACTIVE_CE_UPGRADE_OR_MANUAL: AtomicUsize = AtomicUsize::new(0);
struct CeUpgradeTls(Cell<u32>, Cell<bool>);
impl Drop for CeUpgradeTls {
    fn drop(&mut self) {
        if self.1.get() {
            ACTIVE_CE_UPGRADE_OR_MANUAL.fetch_sub(1, Ordering::Relaxed);
        }
    }
}
thread_local! { static CE_UPGRADE_TLS: CeUpgradeTls = const { CeUpgradeTls(Cell::new(0), Cell::new(false)) }; }

#[inline(always)]
pub(crate) fn ce_upgrade_target_definitely_null() -> bool {
    ACTIVE_CE_UPGRADE_OR_MANUAL.load(Ordering::Relaxed) == 0
        || CE_UPGRADE_TLS.with(|s| s.0.get() == 0 && !s.1.get())
}

#[inline(always)]
pub(crate) fn ce_manual_target_set(non_null: bool) {
    CE_UPGRADE_TLS.with(|s| {
        if s.1.replace(non_null) != non_null {
            if non_null {
                ACTIVE_CE_UPGRADE_OR_MANUAL.fetch_add(1, Ordering::Relaxed);
            } else {
                ACTIVE_CE_UPGRADE_OR_MANUAL.fetch_sub(1, Ordering::Relaxed);
            }
        }
    });
}

struct CeUpgradeGuard;
impl CeUpgradeGuard {
    #[inline(always)]
    fn enter() -> Self {
        ACTIVE_CE_UPGRADE_OR_MANUAL.fetch_add(1, Ordering::Relaxed);
        CE_UPGRADE_TLS.with(|s| s.0.set(s.0.get().saturating_add(1)));
        Self
    }
}
impl Drop for CeUpgradeGuard {
    #[inline(always)]
    fn drop(&mut self) {
        CE_UPGRADE_TLS.with(|s| s.0.set(s.0.get().saturating_sub(1)));
        ACTIVE_CE_UPGRADE_OR_MANUAL.fetch_sub(1, Ordering::Relaxed);
    }
}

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

pub(crate) use crate::webidl::core::v8_util::{alloc_slot, get_slot, mk_i32_fn as mk_fn};
pub(crate) use crate::webidl::fetch::blob_form::call_method;

#[inline]
pub(crate) fn fast_prop<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
    name: &[u8],
) -> Option<Local<'s, v8::Value>> {
    let k = istr(scope, name);
    obj.get(scope, k.into())
}

#[inline]
pub(crate) fn fast_nid(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
) -> Option<i32> {
    crate::dom_wrapper::dom_node_nid_and_brand_fast(obj)
        .map(|(n, _)| n)
        .or_else(|| crate::dom_wrapper::dom_node_nid(scope, obj))
        .filter(|&n| n >= 0)
}

#[inline]
fn get_ce_state_arr<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    st_opt: Option<Local<'s, v8::Array>>,
    slot: i32,
) -> Option<Local<'s, v8::Array>> {
    st_opt
        .or_else(|| {
            (slot >= 0)
                .then(|| get_slot(scope, global, slot).and_then(as_arr))
                .flatten()
        })
        .or_else(|| priv_get_arr(scope, global, b"diting#g:ceState"))
}

pub(crate) fn get_state<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    slot: i32,
) -> Option<Local<'s, v8::Array>> {
    let global = scope.get_current_context().global(scope);
    get_slot(scope, global, slot).and_then(as_arr)
}

pub(crate) fn is_valid_ce_name(name: &str) -> bool {
    let mut chars = name.chars();
    if !chars.next().is_some_and(|c| c.is_ascii_lowercase()) {
        return false;
    }
    let mut saw_hyphen = false;
    for c in chars {
        if c.is_ascii_uppercase()
            || matches!(c, '\0' | '\t' | '\n' | '\u{000C}' | '\r' | ' ' | '/' | '>')
        {
            return false;
        }
        saw_hyphen |= c == '-';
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
    crate::dom_wrapper::with_fast_realm(scope, |st| {
        let (up, conn, _) = st.dom_core.borrow().ce_query(nid_i);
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
    if crate::dom_wrapper::with_fast_dom_core_tree(scope, |c, dom, _| {
        c.ce_mark(dom, nid_i, up, conn, rid_u);
    })
    .is_none()
    {
        let _ = crate::dom_core::with_dom_core_and_tree(scope, |c, dom| {
            c.ce_mark(dom, nid_i, up, conn, rid_u);
        });
    }
}

pub(crate) fn ce_set_upgraded_with_rid_and_el(
    scope: &mut v8::PinScope<'_, '_>,
    nid_i: i32,
    rid_u: Option<u32>,
    el_opt: Option<Local<'_, v8::Object>>,
) {
    let marked = crate::dom_wrapper::with_fast_dom_core_tree(scope, |c, dom, _| {
        let (_, conn, _) = c.ce_query(nid_i);
        c.ce_mark(dom, nid_i, true, conn, rid_u);
    });
    if marked.is_none() {
        let _ = crate::dom_core::with_dom_core_and_tree(scope, |c, dom| {
            let (_, conn, _) = c.ce_query(nid_i);
            c.ce_mark(dom, nid_i, true, conn, rid_u);
        });
    }
    if let Some(rid) = rid_u {
        ce_registry_store::ce_bind_node_def_auto(scope, nid_i, rid, el_opt);
    }
}

pub(crate) fn ce_set_upgraded_with_rid(
    scope: &mut v8::PinScope<'_, '_>,
    nid_i: i32,
    rid_u: Option<u32>,
) {
    ce_set_upgraded_with_rid_and_el(scope, nid_i, rid_u, None);
}

pub(crate) fn ce_set_upgraded_fast<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    _global: Local<'_, v8::Object>,
    _st_opt: Option<Local<'s, v8::Array>>,
    _slot: i32,
    nid_i: i32,
    reg: Option<Local<'_, v8::Object>>,
) {
    let rid_u = reg
        .map(|r| ce_registry_store::ensure_ce_registry_id(scope, r))
        .filter(|&r| r != 0);
    ce_set_upgraded_with_rid_and_el(scope, nid_i, rid_u, None);
}

pub(crate) fn ce_ever(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) -> bool {
    super::domcore_scan::ce_ever_fast(scope, global)
}

#[inline]
pub(crate) fn cer_has_defs(scope: &mut v8::PinScope<'_, '_>, cer: Local<'_, v8::Object>) -> bool {
    if !ce_registry_store::ce_store_has_any_defs(scope) {
        return false;
    }
    ce_registry_store::ce_registry_has_defs(scope, cer)
        || priv_get_bool(scope, cer, PRIV_CER_HAS_DEFS)
}

#[inline]
pub(crate) fn cer_has_extends(
    scope: &mut v8::PinScope<'_, '_>,
    cer: Local<'_, v8::Object>,
) -> bool {
    if !ce_registry_store::ce_store_has_any_extends(scope) {
        return false;
    }
    ce_registry_store::ce_registry_has_extends(scope, cer)
        || priv_get_bool(scope, cer, PRIV_CER_HAS_EXTENDS)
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

#[inline]
pub(crate) fn ce_extends_ever(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> bool {
    priv_get_bool(scope, global, b"diting#g:ceExtendsEver")
}

pub(crate) use super::custom_elements::fast::{
    ce_collect_candidate_nids_in_dom, upgrade_ce_nids_direct,
};

pub(crate) fn ce_registry_for_el_fast<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    st_opt: Option<Local<'s, v8::Array>>,
    slot: i32,
    el: Local<'_, v8::Object>,
    known_main_connected: bool,
) -> Option<(Local<'s, v8::Object>, u32)> {
    if !ce_registry_store::ce_store_has_any_defs(scope) {
        return None;
    }
    let ce_obj = if known_main_connected && !ce_binds_active_fast(scope) {
        fast_prop(scope, global, b"customElements").and_then(as_obj)?
    } else {
        let mut ce_val = ce_get_binding_with_state(scope, global, st_opt, slot, el.into());
        if ce_val.is_null()
            && prop_bool(scope, el, "isConnected")
            && let Some(root) = call_method(scope, el, "getRootNode", &[]).filter(|v| v.is_object())
        {
            let root_ce = ce_get_binding_with_state(scope, global, st_opt, slot, root);
            if root_ce.is_object() && !root_ce.is_null() {
                ce_bind_with_state(scope, global, st_opt, slot, el.into(), root_ce);
                ce_val = root_ce;
            }
        }
        as_obj(ce_val)?
    };
    let rid = ce_registry_store::ce_registry_id_existing(scope, ce_obj)?;
    ce_registry_store::ce_registry_has_defs(scope, ce_obj).then_some((ce_obj, rid))
}

pub(crate) fn ce_name_registered(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    slot: i32,
    el: Local<v8::Object>,
) -> bool {
    let Some((_, rid)) = ce_registry_for_el_fast(scope, global, None, slot, el, false) else {
        return false;
    };
    let Some(ln) = fast_prop(scope, el, b"localName") else {
        return false;
    };
    ce_registry_store::ce_get_ctor_by_v8_name(scope, rid, ln).is_some()
}

#[inline]
pub(crate) fn invoke_connected_fn(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    cb: Local<'_, v8::Function>,
) -> bool {
    v8::tc_scope!(let tc, scope);
    let _ = cb.call(tc, el.into(), &[]);
    if tc.has_caught() {
        if tc.has_terminated() {
            return false;
        }
        tc.reset();
    }
    true
}

#[inline]
pub(crate) fn invoke_connected_cb_for_nid(
    scope: &mut v8::PinScope<'_, '_>,
    nid_i: i32,
    el: Local<'_, v8::Object>,
) -> bool {
    match ce_registry_store::ce_lookup_connected_cb(scope, nid_i, Some(el)) {
        CeCallbackLookup::Defined(Some(cb)) => invoke_connected_fn(scope, el, cb),
        CeCallbackLookup::Defined(None) => true,
        CeCallbackLookup::UnknownDef => {
            let Some(cb) = fast_prop(scope, el, b"connectedCallback").and_then(as_fn) else {
                return true;
            };
            invoke_connected_fn(scope, el, cb)
        }
    }
}

/// Fast single-borrow CE upgrade / connect processor by `nid`.
/// Already-upgraded elements (e.g. `new TodoItem()` appended into DOM) skip
/// registry lookup, `localName`, `Map.get`, `LookupIterator`, and `isConnected`.
pub(crate) fn ce_process_nid_fast_with_foreign<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    st_opt: Option<Local<'s, v8::Array>>,
    slot: i32,
    nid_i: i32,
    kind_is_c: bool,
    has_foreign: bool,
) -> bool {
    enum Step {
        Done,
        FireConnected,
        CheckForeignConnected,
        TryUpgrade(Option<String>, bool),
    }
    let step = crate::dom_wrapper::with_fast_dom_core_tree(scope, |c, dom, _| {
        let (up, conn, _) = c.ce_query(nid_i);
        let id = diting_dom::NodeId::new(nid_i as u32);
        if up {
            if conn {
                return Step::Done;
            }
            if dom.is_connected(id) {
                c.ce_mark(dom, nid_i, true, true, None);
                return Step::FireConnected;
            }
            if !has_foreign {
                return Step::Done;
            }
            let view = dom.read_view();
            let mut cur = id;
            let mut has_parent = false;
            for _ in 0..256 {
                let next = view
                    .get(cur)
                    .and_then(|n| n.parent)
                    .or_else(|| view.shadow_host(cur));
                match next {
                    Some(p) if p != cur => {
                        has_parent = true;
                        cur = p;
                    }
                    _ => break,
                }
            }
            let in_frag = view
                .get(cur)
                .is_some_and(|n| matches!(n.data, diting_dom::NodeData::DocumentFragment));
            return if has_parent && !in_frag {
                Step::CheckForeignConnected
            } else {
                Step::Done
            };
        }
        if kind_is_c {
            return Step::Done;
        }
        let dom_conn = dom.is_connected(id);
        let ln_opt = dom
            .with_node(id, |n| {
                if let diting_dom::NodeData::Element { name, .. } = &n.data
                    && name.ns == diting_dom::diting_html5ever::ns!(html)
                {
                    Some(name.local.as_str().to_string())
                } else {
                    None
                }
            })
            .flatten();
        Step::TryUpgrade(ln_opt, dom_conn)
    });
    match step {
        Some(Step::Done) => true,
        Some(Step::FireConnected) => {
            match ce_registry_store::ce_lookup_connected_cb(scope, nid_i, None) {
                CeCallbackLookup::Defined(None) => true,
                CeCallbackLookup::Defined(Some(cb)) => {
                    let el_opt = crate::dom_wrapper::wrapper_get_fast(scope, nid_i).or_else(|| {
                        as_obj(super::dom_wrap_sel::wrap_nid_fast(scope, global, nid_i))
                    });
                    el_opt.is_none_or(|el| invoke_connected_fn(scope, el, cb))
                }
                CeCallbackLookup::UnknownDef => {
                    let el_opt = crate::dom_wrapper::wrapper_get_fast(scope, nid_i).or_else(|| {
                        as_obj(super::dom_wrap_sel::wrap_nid_fast(scope, global, nid_i))
                    });
                    el_opt.is_none_or(|el| invoke_connected_cb_for_nid(scope, nid_i, el))
                }
            }
        }
        Some(Step::CheckForeignConnected) => {
            let Some(el) = crate::dom_wrapper::wrapper_get_fast(scope, nid_i)
                .or_else(|| as_obj(super::dom_wrap_sel::wrap_nid_fast(scope, global, nid_i)))
            else {
                return true;
            };
            if prop_bool(scope, el, "isConnected") {
                ce_set(scope, global, i64::from(nid_i), true, true, None);
                return invoke_connected_cb_for_nid(scope, nid_i, el);
            }
            true
        }
        Some(Step::TryUpgrade(ln_opt, dom_conn)) => {
            let Some(el) = crate::dom_wrapper::wrapper_get_fast(scope, nid_i)
                .or_else(|| as_obj(super::dom_wrap_sel::wrap_nid_fast(scope, global, nid_i)))
            else {
                return true;
            };
            let Some((ce_obj, rid)) =
                ce_registry_for_el_fast(scope, global, st_opt, slot, el, dom_conn)
            else {
                return true;
            };
            let def_opt = match ln_opt.as_deref() {
                Some(s) => ce_registry_store::ce_get_def_by_name(scope, rid, s),
                None => fast_prop(scope, el, b"localName")
                    .map(|v| v.to_rust_string_lossy(scope))
                    .and_then(|s| ce_registry_store::ce_get_def_by_name(scope, rid, &s)),
            };
            if let Some(def) = def_opt {
                upgrade_element_with_def(
                    scope, global, st_opt, slot, ce_obj, el, nid_i, rid, &def, false,
                );
            }
            true
        }
        None => {
            let el_v = super::dom_wrap_sel::wrap_nid_fast(scope, global, nid_i);
            let Some(el) = as_obj(el_v) else {
                return true;
            };
            ce_process_el(
                scope,
                global,
                slot,
                el,
                i64::from(nid_i),
                kind_is_c.then_some("c"),
            )
        }
    }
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
    let (up, conn) = ce_get(scope, global, nid);
    if up {
        if !conn && prop_bool(scope, el, "isConnected") {
            ce_set(scope, global, nid, true, true, None);
            return invoke_connected_cb_for_nid(scope, nid as i32, el);
        }
        return true;
    }
    if kind == Some("c") {
        return true;
    }
    let Some((ce_obj, rid)) = ce_registry_for_el_fast(scope, global, None, slot, el, false) else {
        return true;
    };
    let Some(ln_v) = fast_prop(scope, el, b"localName") else {
        return true;
    };
    let ln = ln_v.to_rust_string_lossy(scope);
    if let Some(def) = ce_registry_store::ce_get_def_by_name(scope, rid, &ln) {
        upgrade_element_with_def(
            scope, global, None, slot, ce_obj, el, nid as i32, rid, &def, false,
        );
    }
    true
}

pub(crate) fn ce_get_binding_with_state<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    st_opt: Option<Local<'s, v8::Array>>,
    slot: i32,
    node: Local<'_, v8::Value>,
) -> Local<'s, v8::Value> {
    let win_ce =
        fast_prop(scope, global, b"customElements").unwrap_or_else(|| v8::undefined(scope).into());
    let Some(nobj) = as_obj(node) else {
        return win_ce;
    };
    let fallback_ce = if let Some(doc_cer) =
        fast_prop(scope, nobj, b"_customElementRegistry").filter(|v| v.is_null() || v.is_object())
    {
        if !doc_cer.is_null() {
            return doc_cer;
        }
        doc_cer
    } else {
        fast_prop(scope, nobj, b"ownerDocument")
            .and_then(as_obj)
            .and_then(|od| fast_prop(scope, od, b"_customElementRegistry"))
            .filter(|v| v.is_null() || v.is_object())
            .unwrap_or(win_ce)
    };
    if !ce_binds_active_fast(scope) {
        return fallback_ce;
    }
    let Some(ni) = fast_nid(scope, nobj) else {
        return fallback_ce;
    };
    let r = crate::dom_wrapper::with_fast_realm(scope, |st| st.dom_core.borrow().ce_bind_query(ni))
        .unwrap_or(-1);
    if r < 0 {
        return fallback_ce;
    }
    if r == 0 {
        return v8::null(scope).into();
    }
    if let Some(reg_obj) = ce_registry_store::ce_get_reg_local(scope, r as u32) {
        return reg_obj.into();
    }
    if let Some(st) = get_ce_state_arr(scope, global, st_opt, slot)
        && let Some(map) = idx_obj(scope, st, ST_REG_OBJECTS).and_then(as_map)
    {
        let rv = v8::Number::new(scope, r as f64);
        if let Some(found) = map.get(scope, rv.into())
            && !found.is_undefined()
        {
            return found;
        }
    }
    v8::null(scope).into()
}

pub(crate) fn ce_get_binding<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
    node: Local<'_, v8::Value>,
) -> Local<'s, v8::Value> {
    ce_get_binding_with_state(scope, global, None, slot, node)
}

pub(crate) fn ce_bind_with_state<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    st_opt: Option<Local<'s, v8::Array>>,
    slot: i32,
    node: Local<'_, v8::Value>,
    reg: Local<'_, v8::Value>,
) {
    let Some(nobj) = as_obj(node) else {
        return;
    };
    let Some(nid_i) = fast_nid(scope, nobj) else {
        return;
    };
    if let Some(st) = get_ce_state_arr(scope, global, st_opt, slot) {
        let t = v8::Boolean::new(scope, true);
        st.set_index(scope, ST_BINDS_EVER, t.into());
    }
    crate::dom_wrapper::set_cached_ce_binds_ever(scope);
    let rid_u32 = if reg.is_null_or_undefined() {
        0u32
    } else if let Some(robj) = as_obj(reg) {
        let rid = ce_registry_store::ensure_ce_registry_id(scope, robj);
        if rid != 0 {
            ce_registry_store::ce_mark_reg_bound_strong(scope, rid, robj);
        }
        rid
    } else {
        0u32
    };
    let _ = crate::dom_wrapper::with_fast_realm(scope, |st| {
        st.dom_core.borrow().ce_bind(nid_i, rid_u32)
    });
}

pub(crate) fn ce_bind(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    slot: i32,
    node: Local<v8::Value>,
    reg: Local<v8::Value>,
) {
    ce_bind_with_state(scope, global, None, slot, node, reg);
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn upgrade_element_with_def<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    st_opt: Option<Local<'s, v8::Array>>,
    slot: i32,
    _reg: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    nid_i: i32,
    rid: u32,
    def: &Rc<CeDef>,
    known_fresh: bool,
) {
    let nid = i64::from(nid_i.max(0));
    if !known_fresh {
        if nid_i >= 0
            && crate::dom_wrapper::with_fast_realm(scope, |st| {
                st.dom_core.borrow().ce_query(nid_i).0
            })
            .unwrap_or(false)
        {
            return;
        }
        let fail_k = istr(scope, b"_ceFailed");
        if el.has_own_property(scope, fail_k.into()) == Some(true)
            && el
                .get(scope, fail_k.into())
                .is_some_and(|v| v.boolean_value(scope))
        {
            return;
        }
    }
    let marked = crate::dom_wrapper::with_fast_dom_core_tree(scope, |c, dom, _| {
        let (_, conn, _) = c.ce_query(nid_i.max(0));
        c.ce_mark(dom, nid_i.max(0), true, conn, Some(rid));
    });
    if marked.is_none() {
        let _ = crate::dom_core::with_dom_core_and_tree(scope, |c, dom| {
            let (_, conn, _) = c.ce_query(nid_i.max(0));
            c.ce_mark(dom, nid_i.max(0), true, conn, Some(rid));
        });
    }
    ce_registry_store::ce_bind_node_def(scope, nid_i, rid, def.def_id);

    v8::tc_scope!(let tc, scope);
    let orig_proto = el.get_prototype(tc);
    let proto_l = Local::new(tc, &def.proto);
    let _ = el.set_prototype(tc, proto_l.into());
    let cls_fn = Local::new(tc, &def.ctor);
    if def.form_associated {
        crate::webidl::window::face::face_mark_if_needed(tc, global, el, cls_fn.into());
    }
    let st = get_ce_state_arr(tc, global, st_opt, slot);
    let prev = st
        .and_then(|s| s.get_index(tc, ST_UPGRADE_TARGET))
        .unwrap_or_else(|| v8::null(tc).into());
    if let Some(s) = st {
        s.set_index(tc, ST_UPGRADE_TARGET, el.into());
    }
    let mut ctor_err: Option<Local<v8::Value>> = None;
    {
        let _guard = CeUpgradeGuard::enter();
        v8::tc_scope!(let inner_tc, tc);
        let _ = cls_fn.new_instance(inner_tc, &[]);
        if inner_tc.has_caught() {
            ctor_err = inner_tc.exception();
            diting_runtime::tc_reset_safe!(inner_tc);
        }
    }
    if let Some(s) = st {
        s.set_index(tc, ST_UPGRADE_TARGET, prev);
    }
    if let Some(ex) = ctor_err {
        ce_set(tc, global, nid, false, false, None);
        ce_registry_store::ce_unbind_node_def(tc, nid_i);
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
    let mut dom_connected_and_marked = false;
    let mut dom_connected_known: Option<bool> = None;
    let has_attr_cb = def.attr_changed_cb.is_some() && !def.observed_attrs.is_empty();
    if nid_i >= 0 {
        let has_iframes = crate::dom_wrapper::has_child_iframes(tc);
        let (attrs, pending_nonce, conn_opt, marked_conn) =
            crate::dom_wrapper::with_fast_dom_core_tree(tc, |c, dom, _| {
                let attrs = if has_attr_cb {
                    c.ce_upgrade_attrs(dom, nid_i)
                } else {
                    Vec::new()
                };
                let id = diting_dom::NodeId::new(nid_i as u32);
                let pn = if has_attr_cb {
                    dom.take_ce_pending_nonce_hide(id)
                } else {
                    None
                };
                if attrs.is_empty() {
                    if dom.is_connected(id) {
                        c.ce_mark(dom, nid_i, true, true, None);
                        (attrs, pn, Some(true), true)
                    } else if !has_iframes {
                        (attrs, pn, Some(false), false)
                    } else {
                        let view = dom.read_view();
                        let mut cur = id;
                        for _ in 0..256 {
                            let next = view
                                .get(cur)
                                .and_then(|n| n.parent)
                                .or_else(|| view.shadow_host(cur));
                            match next {
                                Some(p) if p != cur => cur = p,
                                _ => break,
                            }
                        }
                        let provably_detached = cur == id
                            || view.get(cur).is_some_and(|n| {
                                matches!(n.data, diting_dom::NodeData::DocumentFragment)
                            });
                        (attrs, pn, provably_detached.then_some(false), false)
                    }
                } else {
                    (attrs, pn, None, false)
                }
            })
            .unwrap_or_default();
        if attrs.is_empty() {
            dom_connected_known = conn_opt;
            dom_connected_and_marked = marked_conn;
        } else if let Some(acc_g) = &def.attr_changed_cb {
            let acc = Local::new(tc, acc_g);
            for (local, mut val, ns) in attrs {
                if local == "nonce"
                    && ns.is_none()
                    && val.is_empty()
                    && let Some(ref orig) = pending_nonce
                {
                    val = orig.clone();
                    deferred_nonce_hide = Some(orig.clone());
                }
                super::dom_patches_api::call_ce_attr_cb_direct(
                    tc,
                    el,
                    acc,
                    &local,
                    None,
                    Some(&val),
                    ns.as_deref(),
                );
            }
        }
    }
    let connected = match dom_connected_known {
        Some(v) => v,
        None => prop_bool(tc, el, "isConnected"),
    };
    if connected {
        if !dom_connected_and_marked {
            ce_set(tc, global, nid, true, true, None);
        }
        if let Some(cb_g) = &def.connected_cb {
            let cb = Local::new(tc, cb_g);
            let _ = invoke_connected_fn(tc, el, cb);
        }
        if let Some(orig) = deferred_nonce_hide
            && let Some(acc_g) = &def.attr_changed_cb
        {
            let acc = Local::new(tc, acc_g);
            super::dom_patches_api::call_ce_attr_cb_direct(
                tc,
                el,
                acc,
                "nonce",
                Some(&orig),
                Some(""),
                None,
            );
        }
    }
    if priv_get_bool(tc, global, b"diting#g:faceEver") {
        crate::webidl::window::face::sync_face_form_one(tc, global, el);
        crate::webidl::window::face::sync_face_disabled_one(tc, el);
    }
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn upgrade_element_inner<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    st_opt: Option<Local<'s, v8::Array>>,
    slot: i32,
    reg: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    cls: Local<'_, v8::Value>,
    known_fresh: bool,
    known_rid: Option<u32>,
) {
    let nid_i = fast_nid(scope, el).unwrap_or(-1);
    let rid = known_rid
        .filter(|&r| r != 0)
        .or_else(|| ce_registry_store::ce_registry_id_existing(scope, reg));
    if let Some(rid_u) = rid
        && let Some(def) = ce_registry_store::ce_get_def_by_ctor(scope, rid_u, cls)
    {
        upgrade_element_with_def(
            scope,
            global,
            st_opt,
            slot,
            reg,
            el,
            nid_i,
            rid_u,
            &def,
            known_fresh,
        );
        return;
    }
    // Defensive fallback when `_upgradeElement(el, cls)` is invoked directly with
    // an unregistered constructor.
    let nid = i64::from(nid_i.max(0));
    if !known_fresh
        && nid_i >= 0
        && crate::dom_wrapper::with_fast_realm(scope, |st| st.dom_core.borrow().ce_query(nid_i).0)
            .unwrap_or(false)
    {
        return;
    }
    ce_set_upgraded_fast(scope, global, st_opt, slot, nid_i.max(0), Some(reg));
    v8::tc_scope!(let tc, scope);
    let orig_proto = el.get_prototype(tc);
    if let Some(cls_obj) = as_obj(cls)
        && let Some(proto) = fast_prop(tc, cls_obj, b"prototype")
    {
        let _ = el.set_prototype(tc, proto);
    }
    let st = get_ce_state_arr(tc, global, st_opt, slot);
    let prev = st
        .and_then(|s| s.get_index(tc, ST_UPGRADE_TARGET))
        .unwrap_or_else(|| v8::null(tc).into());
    if let Some(s) = st {
        s.set_index(tc, ST_UPGRADE_TARGET, el.into());
    }
    let mut ctor_err: Option<Local<v8::Value>> = None;
    {
        let _guard = CeUpgradeGuard::enter();
        v8::tc_scope!(let inner_tc, tc);
        if let Some(cls_fn) = as_fn(cls) {
            let _ = cls_fn.new_instance(inner_tc, &[]);
        } else if let Some(refl) = prop_obj(inner_tc, global, "Reflect") {
            let empty = v8::Array::new(inner_tc, 0);
            let _ = call_method(inner_tc, refl, "construct", &[cls, empty.into()]);
        }
        if inner_tc.has_caught() {
            ctor_err = inner_tc.exception();
            diting_runtime::tc_reset_safe!(inner_tc);
        }
    }
    if let Some(s) = st {
        s.set_index(tc, ST_UPGRADE_TARGET, prev);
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
    if prop_bool(tc, el, "isConnected") {
        ce_set(tc, global, nid, true, true, None);
        let _ = invoke_connected_cb_for_nid(tc, nid_i, el);
    }
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
    }
}

pub(crate) fn upgrade_element_with_state<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    st_opt: Option<Local<'s, v8::Array>>,
    slot: i32,
    reg: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    cls: Local<'_, v8::Value>,
) {
    upgrade_element_inner(scope, global, st_opt, slot, reg, el, cls, false, None);
}

pub(crate) fn upgrade_element(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    slot: i32,
    reg: Local<v8::Object>,
    el: Local<v8::Object>,
    cls: Local<v8::Value>,
) {
    upgrade_element_with_state(scope, global, None, slot, reg, el, cls);
}

pub(crate) fn ce_upgrade_from_with_state<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    st_opt: Option<Local<'s, v8::Array>>,
    slot: i32,
    el: Local<'_, v8::Object>,
    reg_v: Local<'_, v8::Value>,
    name: &str,
) {
    if !ce_registry_store::ce_store_has_any_defs(scope) {
        return;
    }
    let Some(reg) = as_obj(reg_v) else {
        return;
    };
    let Some(rid) = ce_registry_store::ce_registry_id_existing(scope, reg) else {
        return;
    };
    let def_opt = if !name.bytes().any(|b| b.is_ascii_uppercase()) {
        ce_registry_store::ce_get_def_by_name(scope, rid, name)
    } else if name.len() <= 64 && name.is_ascii() {
        let mut buf = [0u8; 64];
        for (d, &s) in buf[..name.len()].iter_mut().zip(name.as_bytes()) {
            *d = s.to_ascii_lowercase();
        }
        let low = std::str::from_utf8(&buf[..name.len()]).unwrap_or(name);
        ce_registry_store::ce_get_def_by_name(scope, rid, low)
    } else {
        let low = name.to_ascii_lowercase();
        ce_registry_store::ce_get_def_by_name(scope, rid, &low)
    };
    let Some(def) = def_opt else {
        return;
    };
    let nid_i = fast_nid(scope, el).unwrap_or(-1);
    let already = (nid_i >= 0)
        && crate::dom_wrapper::with_fast_realm(scope, |st| st.dom_core.borrow().ce_query(nid_i).0)
            .unwrap_or(false);
    if !already {
        upgrade_element_with_def(
            scope, global, st_opt, slot, reg, el, nid_i, rid, &def, false,
        );
    }
}

pub(crate) fn ce_upgrade_from(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    el: Local<v8::Object>,
    reg_v: Local<v8::Value>,
    name: &str,
) {
    ce_upgrade_from_with_state(scope, global, None, -1, el, reg_v, name);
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
    let key = istr(scope, b"customElementRegistry");
    if !opt_obj.has_own_property(scope, key.into()).unwrap_or(false) {
        return Some(None);
    }
    let v = opt_obj
        .get(scope, key.into())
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

#[inline]
fn invoke_disconnected_fn(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    cb: Local<'_, v8::Function>,
) {
    v8::tc_scope!(let tc, scope);
    let _ = cb.call(tc, el.into(), &[]);
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
    }
}

#[inline]
fn invoke_disconnected_cb(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) {
    if let Some(nid_i) = fast_nid(scope, el) {
        match ce_registry_store::ce_lookup_disconnected_cb(scope, nid_i, Some(el)) {
            CeCallbackLookup::Defined(Some(cb)) => invoke_disconnected_fn(scope, el, cb),
            CeCallbackLookup::Defined(None) => {}
            CeCallbackLookup::UnknownDef => {
                if let Some(cb) = fast_prop(scope, el, b"disconnectedCallback").and_then(as_fn) {
                    invoke_disconnected_fn(scope, el, cb);
                }
            }
        }
        return;
    }
    if let Some(cb) = fast_prop(scope, el, b"disconnectedCallback").and_then(as_fn) {
        invoke_disconnected_fn(scope, el, cb);
    }
}

/// Fast single-borrow disconnect callback trigger by `nid`.
/// Skips wrapper resolution, `nodeType`, `LookupIterator`, and
/// `ce_name_registered` when `nid` is not connected or has no `disconnectedCallback`.
pub(crate) fn fire_disconnected_nid(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    nid_i: i32,
) {
    match ce_registry_store::ce_mark_disconnected_and_lookup_cb(scope, nid_i) {
        CeDisconnectStep::NotConnected | CeDisconnectStep::DisconnectedNoCb => {}
        CeDisconnectStep::DisconnectedCall(cb) => {
            if let Some(el) = crate::dom_wrapper::wrapper_get_fast(scope, nid_i)
                .or_else(|| as_obj(super::dom_wrap_sel::wrap_nid_fast(scope, global, nid_i)))
            {
                invoke_disconnected_fn(scope, el, cb);
            }
        }
        CeDisconnectStep::DisconnectedUnknownDef => {
            if let Some(el) = crate::dom_wrapper::wrapper_get_fast(scope, nid_i)
                .or_else(|| as_obj(super::dom_wrap_sel::wrap_nid_fast(scope, global, nid_i)))
            {
                invoke_disconnected_cb(scope, el);
            }
        }
    }
}

pub(crate) fn fire_disconnected(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    el: Local<v8::Object>,
) {
    if let Some(nid_i) = fast_nid(scope, el) {
        match ce_registry_store::ce_mark_disconnected_and_lookup_cb(scope, nid_i) {
            CeDisconnectStep::NotConnected | CeDisconnectStep::DisconnectedNoCb => {}
            CeDisconnectStep::DisconnectedCall(cb) => invoke_disconnected_fn(scope, el, cb),
            CeDisconnectStep::DisconnectedUnknownDef => invoke_disconnected_cb(scope, el),
        }
        return;
    }
    let nid = crate::dom_wrapper::dom_node_nid(scope, el)
        .map(f64::from)
        .unwrap_or(0.0) as i64;
    let (up, conn) = ce_get(scope, global, nid);
    if !conn {
        return;
    }
    ce_set(scope, global, nid, up, false, None);
    invoke_disconnected_cb(scope, el);
}

#[inline]
fn tw_prop_node<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
    name: &str,
) -> Option<Local<'s, v8::Object>> {
    let k = v8::String::new(scope, name)?;
    obj.get(scope, k.into()).and_then(as_obj)
}

pub(crate) fn node_is_inclusive_ancestor(
    scope: &mut v8::PinScope<'_, '_>,
    anc: Local<'_, v8::Object>,
    node: Local<'_, v8::Object>,
) -> bool {
    anc.strict_equals(node.into())
        || anc
            .get(scope, istr(scope, b"contains").into())
            .and_then(as_fn)
            .and_then(|f| f.call(scope, anc.into(), &[node.into()]))
            .is_some_and(|v| v.boolean_value(scope))
}

pub(crate) fn adjust_iter_pair(
    scope: &mut v8::PinScope<'_, '_>,
    st: Local<'_, v8::Object>,
    root: Local<'_, v8::Object>,
    removed: Local<'_, v8::Object>,
    node_key: &str,
    before_key: &str,
) {
    let Some(ref_node) = tw_prop_node(scope, st, node_key) else {
        return;
    };
    if !node_is_inclusive_ancestor(scope, removed, ref_node) {
        return;
    }
    let (rk, bk) = (
        v8::String::new(scope, node_key).unwrap(),
        v8::String::new(scope, before_key).unwrap(),
    );
    if st
        .get(scope, bk.into())
        .map(|v| v.boolean_value(scope))
        .unwrap_or(true)
    {
        let (mut cur, mut next_opt) = (removed, None);
        for _ in 0..4096 {
            if let Some(sib) = tw_prop_node(scope, cur, "nextSibling") {
                next_opt = Some(sib);
                break;
            }
            let Some(p) = tw_prop_node(scope, cur, "parentNode") else {
                break;
            };
            if p.strict_equals(root.into()) {
                break;
            }
            cur = p;
        }
        if let Some(next) = next_opt {
            let _ = st.set(scope, rk.into(), next.into());
            return;
        }
        let _ = st.set(scope, bk.into(), v8::Boolean::new(scope, false).into());
    }
    let new_ref = if let Some(mut prev) = tw_prop_node(scope, removed, "previousSibling") {
        for _ in 0..4096 {
            let Some(lc) = tw_prop_node(scope, prev, "lastChild") else {
                break;
            };
            prev = lc;
        }
        Some(prev)
    } else {
        tw_prop_node(scope, removed, "parentNode")
    };
    if let Some(nr) = new_ref {
        let _ = st.set(scope, rk.into(), nr.into());
    }
}
