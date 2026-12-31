//! Core helpers, Rust CE state bridge, and upgrade/disconnect walks for `custom_elements`.

use crate::webidl::core::convert::throw_type_error;
use crate::webidl::core::v8_util::{
    as_arr, as_fn, as_map, as_obj, idx_obj, istr, priv_get_arr, priv_get_bool, priv_set_bool,
    prop_bool, prop_obj,
};
pub(crate) use crate::webidl::core::v8_util::{pack_data, unpack_op, unpack_slot};
use crate::webidl::fetch::blob_form::{call_global, get_prop, v8_str};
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
pub(crate) fn ascii_or_v8_str<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    s: &str,
) -> Local<'s, v8::String> {
    if s.len() <= 32 && s.is_ascii() {
        istr(scope, s.as_bytes())
    } else {
        v8_str(scope, s)
    }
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

pub(crate) fn ce_registry_id_with_state<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    st_opt: Option<Local<'s, v8::Array>>,
    slot: i32,
    reg: Local<'_, v8::Object>,
) -> i64 {
    if let Some(existing) = fast_prop(scope, reg, b"_ceRid")
        && let Some(n) = existing.int32_value(scope).filter(|&v| v > 0)
    {
        return i64::from(n);
    }
    if let Some(existing) = fast_prop(scope, reg, b"_ceRid")
        && existing.boolean_value(scope)
    {
        return existing.number_value(scope).unwrap_or(0.0) as i64;
    }
    let rid = crate::dom_wrapper::with_fast_realm(scope, |st| {
        i64::from(st.dom_core.borrow().ce_registry_alloc())
    })
    .unwrap_or(0);
    let rv = v8::Number::new(scope, rid as f64);
    let key = istr(scope, b"_ceRid");
    let _ = call_global(scope, global, "__def", &[reg.into(), key.into(), rv.into()]);
    if let Some(st) = get_ce_state_arr(scope, global, st_opt, slot)
        && let Some(map) = idx_obj(scope, st, ST_REG_OBJECTS).and_then(as_map)
    {
        let _ = map.set(scope, rv.into(), reg.into());
    }
    rid
}

pub(crate) fn ce_registry_id(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    slot: i32,
    reg: Local<v8::Object>,
) -> i64 {
    ce_registry_id_with_state(scope, global, None, slot, reg)
}

pub(crate) fn ce_set_upgraded_with_rid(
    scope: &mut v8::PinScope<'_, '_>,
    nid_i: i32,
    rid_u: Option<u32>,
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
}

pub(crate) fn ce_set_upgraded_fast<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    st_opt: Option<Local<'s, v8::Array>>,
    slot: i32,
    nid_i: i32,
    reg: Option<Local<'_, v8::Object>>,
) {
    let rid_u = reg
        .map(|r| ce_registry_id_with_state(scope, global, st_opt, slot, r))
        .and_then(|r| u32::try_from(r).ok())
        .filter(|&r| r != 0);
    ce_set_upgraded_with_rid(scope, nid_i, rid_u);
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

#[inline]
pub(crate) fn ce_extends_ever(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> bool {
    priv_get_bool(scope, global, b"diting#g:ceExtendsEver")
}

/// Collect shadow-including preorder `NodeId`s rooted at `root` that are
/// custom-element candidates (either already upgraded & disconnected in
/// `core.ce_state`, or HTML elements with a hyphenated tag name or `is` attr).
/// Skips all plain HTML elements (`div`, `li`, `input`, `span`, etc.) so
/// callers never mint V8 wrappers for non-custom descendants.
pub(crate) fn ce_collect_candidate_nids_in_dom(
    dom: &diting_dom::DomTree,
    core: &crate::dom_core::DomCore,
    root: diting_dom::NodeId,
    include_root: bool,
    check_is_attr: bool,
    fresh_clone: bool,
) -> Vec<i32> {
    let view = dom.read_view();
    let has_shadow = view.has_shadow_roots();
    let ce_state = (!fresh_clone && core.has_ce.get()).then(|| core.ce_state.borrow());
    let mut out = Vec::new();
    let mut inline_stack = [root; 32];
    let mut inline_len = 1usize;
    let mut overflow: Vec<diting_dom::NodeId> = Vec::new();
    let mut steps = 0usize;
    loop {
        let id = if let Some(v) = overflow.pop() {
            v
        } else if inline_len > 0 {
            inline_len -= 1;
            inline_stack[inline_len]
        } else {
            break;
        };
        steps += 1;
        if steps > 100_000 {
            break;
        }
        let Some(node) = view.get(id) else {
            continue;
        };
        if (include_root || id != root)
            && let diting_dom::NodeData::Element { name, attrs, .. } = &node.data
        {
            let already_unconn = ce_state
                .as_ref()
                .and_then(|m| m.get(&id))
                .is_some_and(|st| st.upgraded && !st.connected);
            let is_cand = already_unconn
                || (name.ns == diting_dom::diting_html5ever::ns!(html)
                    && (name.local.as_bytes().contains(&b'-')
                        || (check_is_attr && attrs.iter().any(|a| a.name.local.as_str() == "is"))));
            if is_cand {
                out.push(id.raw() as i32);
            }
        }
        let mut child = node.last_child;
        while let Some(cid) = child {
            if cid == id {
                break;
            }
            if overflow.is_empty() && inline_len < inline_stack.len() {
                inline_stack[inline_len] = cid;
                inline_len += 1;
            } else {
                overflow.push(cid);
            }
            child = view.get(cid).and_then(|n| n.prev_sibling);
        }
        if has_shadow && let Some(sr) = view.shadow_root(id) {
            if overflow.is_empty() && inline_len < inline_stack.len() {
                inline_stack[inline_len] = sr;
                inline_len += 1;
            } else {
                overflow.push(sr);
            }
        }
    }
    out
}

/// Collect shadow-including preorder `NodeId`s rooted at `root` that currently
/// have `connected == true` in `core.ce_state`. Zero V8 allocations for trees
/// with no connected custom elements.
pub(crate) fn ce_collect_connected_nids_in_dom(
    dom: &diting_dom::DomTree,
    core: &crate::dom_core::DomCore,
    root: diting_dom::NodeId,
) -> Vec<i32> {
    if !core.has_ce.get() {
        return Vec::new();
    }
    let ce_state = core.ce_state.borrow();
    if ce_state.is_empty() {
        return Vec::new();
    }
    let view = dom.read_view();
    let has_shadow = view.has_shadow_roots();
    let mut out = Vec::new();
    let mut stack = Vec::with_capacity(16);
    stack.push(root);
    let mut steps = 0usize;
    while let Some(id) = stack.pop() {
        steps += 1;
        if steps > 100_000 {
            break;
        }
        if ce_state.get(&id).is_some_and(|st| st.connected) {
            out.push(id.raw() as i32);
        }
        let Some(node) = view.get(id) else {
            continue;
        };
        let mut child = node.last_child;
        while let Some(cid) = child {
            if cid == id {
                break;
            }
            stack.push(cid);
            child = view.get(cid).and_then(|n| n.prev_sibling);
        }
        if has_shadow && let Some(sr) = view.shadow_root(id) {
            stack.push(sr);
        }
    }
    out
}

pub(crate) fn ce_registry_for_el_fast<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    st_opt: Option<Local<'s, v8::Array>>,
    slot: i32,
    el: Local<'_, v8::Object>,
    known_main_connected: bool,
) -> Option<(Local<'s, v8::Object>, Local<'s, v8::Map>)> {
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
    if !cer_has_defs(scope, ce_obj) {
        return None;
    }
    let reg = fast_prop(scope, ce_obj, b"_registry").and_then(as_map)?;
    (reg.size() > 0).then_some((ce_obj, reg))
}

pub(crate) fn ce_name_registered(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    slot: i32,
    el: Local<v8::Object>,
) -> bool {
    let Some((_, reg)) = ce_registry_for_el_fast(scope, global, None, slot, el, false) else {
        return false;
    };
    let Some(ln) = fast_prop(scope, el, b"localName") else {
        return false;
    };
    reg.has(scope, ln).unwrap_or(false)
}

#[inline]
pub(crate) fn invoke_connected_cb(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
) -> bool {
    let Some(cb) = fast_prop(scope, el, b"connectedCallback").and_then(as_fn) else {
        return true;
    };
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

/// Fast single-borrow CE upgrade / connect processor by `nid`.
/// Already-upgraded elements (e.g. `new TodoItem()` appended into DOM) skip
/// registry lookup, `localName`, `Map.get`, and `isConnected` getter completely.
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
            // Only probe foreign document connectivity when attached under a
            // non-DocumentFragment root (e.g. iframe doc or `createHTMLDocument()`).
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
            let el_opt = crate::dom_wrapper::wrapper_get_fast(scope, nid_i).or_else(|| {
                let v = super::dom_wrap_sel::wrap_nid_fast(scope, global, nid_i);
                as_obj(v)
            });
            el_opt.is_none_or(|el| invoke_connected_cb(scope, el))
        }
        Some(Step::CheckForeignConnected) => {
            let Some(el) = crate::dom_wrapper::wrapper_get_fast(scope, nid_i).or_else(|| {
                let v = super::dom_wrap_sel::wrap_nid_fast(scope, global, nid_i);
                as_obj(v)
            }) else {
                return true;
            };
            if prop_bool(scope, el, "isConnected") {
                ce_set(scope, global, i64::from(nid_i), true, true, None);
                return invoke_connected_cb(scope, el);
            }
            true
        }
        Some(Step::TryUpgrade(ln_opt, dom_conn)) => {
            let Some(el) = crate::dom_wrapper::wrapper_get_fast(scope, nid_i).or_else(|| {
                let v = super::dom_wrap_sel::wrap_nid_fast(scope, global, nid_i);
                as_obj(v)
            }) else {
                return true;
            };
            let Some((ce_obj, reg)) =
                ce_registry_for_el_fast(scope, global, st_opt, slot, el, dom_conn)
            else {
                return true;
            };
            let ln_v: Local<v8::Value> = match ln_opt.as_deref() {
                Some(s) => ascii_or_v8_str(scope, s).into(),
                None => {
                    let Some(v) = fast_prop(scope, el, b"localName") else {
                        return true;
                    };
                    v
                }
            };
            let Some(cls) = reg.get(scope, ln_v) else {
                return true;
            };
            if cls.boolean_value(scope) {
                upgrade_element_with_state(scope, global, st_opt, slot, ce_obj, el, cls);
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

/// Direct Rust custom-element upgrade loop for freshly cloned subtrees
/// (`Document.importNode`, `DocumentFragment.cloneNode`), bypassing
/// `call_global("__upgradeCustomElementsIn")` and non-CE wrapper minting.
/// Works for BOTH main-document and iframe `CustomElementRegistry` instances.
pub(crate) fn upgrade_ce_nids_direct(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    nids: &[i32],
    explicit_reg: Option<Local<'_, v8::Object>>,
    owner_doc_for_stamp: Option<Local<'_, v8::Value>>,
    known_fresh: bool,
) {
    if nids.is_empty() {
        return;
    }
    let st_opt = priv_get_arr(scope, global, b"diting#g:ceState");
    if let Some(ce_obj) = explicit_reg
        && !ce_binds_active_fast(scope)
    {
        if !cer_has_defs(scope, ce_obj) {
            return;
        }
        let Some(reg) = fast_prop(scope, ce_obj, b"_registry").and_then(as_map) else {
            return;
        };
        if reg.size() == 0 {
            return;
        }
        let rid_u = u32::try_from(ce_registry_id_with_state(scope, global, st_opt, -1, ce_obj))
            .ok()
            .filter(|&r| r != 0);
        enum LocalNameBuf {
            Inline([u8; 32], usize),
            Heap(String),
        }
        for &nid_i in nids {
            let ln_opt = crate::dom_wrapper::with_fast_dom_core_tree(scope, |c, dom, _| {
                if !known_fresh && c.ce_query(nid_i).0 {
                    return None;
                }
                dom.with_node(diting_dom::NodeId::new(nid_i as u32), |n| {
                    if let diting_dom::NodeData::Element { name, .. } = &n.data
                        && name.ns == diting_dom::diting_html5ever::ns!(html)
                    {
                        let s = name.local.as_str();
                        let bytes = s.as_bytes();
                        if bytes.len() <= 32 && bytes.is_ascii() {
                            let mut buf = [0u8; 32];
                            buf[..bytes.len()].copy_from_slice(bytes);
                            Some(LocalNameBuf::Inline(buf, bytes.len()))
                        } else {
                            Some(LocalNameBuf::Heap(s.to_string()))
                        }
                    } else {
                        None
                    }
                })
                .flatten()
            })
            .flatten();
            let Some(ln_buf) = ln_opt else {
                continue;
            };
            let ln_v: Local<v8::Value> = match &ln_buf {
                LocalNameBuf::Inline(buf, len) => istr(scope, &buf[..*len]).into(),
                LocalNameBuf::Heap(s) => ascii_or_v8_str(scope, s).into(),
            };
            let Some(cls) = reg.get(scope, ln_v).filter(|v| v.boolean_value(scope)) else {
                continue;
            };
            let el_v = super::dom_wrap_sel::wrap_nid_fast(scope, global, nid_i);
            if let Some(el) = as_obj(el_v) {
                if let Some(od) = owner_doc_for_stamp {
                    crate::webidl::core::v8_util::owner_doc_set(scope, global, el.into(), od);
                }
                upgrade_element_inner(
                    scope,
                    global,
                    st_opt,
                    -1,
                    ce_obj,
                    el,
                    cls,
                    known_fresh,
                    rid_u,
                );
            }
        }
        return;
    }
    let has_foreign = super::domcore_node::foreign_doc_state(scope, global)
        != Some(super::domcore_node::FOREIGN_DOC_NONE);
    for &nid_i in nids {
        if !ce_process_nid_fast_with_foreign(scope, global, st_opt, -1, nid_i, false, has_foreign) {
            return;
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
            return invoke_connected_cb(scope, el);
        }
        return true;
    }
    if kind == Some("c") {
        return true;
    }
    let Some((ce_obj, reg)) = ce_registry_for_el_fast(scope, global, None, slot, el, false) else {
        return true;
    };
    let Some(ln) = fast_prop(scope, el, b"localName") else {
        return true;
    };
    let Some(cls) = reg.get(scope, ln) else {
        return true;
    };
    if cls.boolean_value(scope) {
        upgrade_element_with_state(scope, global, None, slot, ce_obj, el, cls);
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
        u32::try_from(ce_registry_id_with_state(scope, global, st_opt, slot, robj)).unwrap_or(0)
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
    if known_rid.is_some() {
        ce_set_upgraded_with_rid(scope, nid_i.max(0), known_rid);
    } else {
        ce_set_upgraded_fast(scope, global, st_opt, slot, nid_i.max(0), Some(reg));
    }
    v8::tc_scope!(let tc, scope);
    let orig_proto = el.get_prototype(tc);
    if let Some(cls_obj) = as_obj(cls) {
        if let Some(proto) = fast_prop(tc, cls_obj, b"prototype") {
            let _ = el.set_prototype(tc, proto);
        }
        if !priv_get_bool(tc, cls_obj, PRIV_CLS_NOT_FACE) {
            crate::webidl::window::face::face_mark_if_needed(tc, global, el, cls_obj);
        }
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

    let mut deferred_nonce_hide: Option<String> = None;
    let mut dom_connected_and_marked = false;
    let mut dom_connected_known: Option<bool> = None;
    if nid_i >= 0 {
        let has_iframes = crate::dom_wrapper::has_child_iframes(tc);
        let (attrs, pending_nonce, conn_opt, marked_conn) =
            crate::dom_wrapper::with_fast_dom_core_tree(tc, |c, dom, _| {
                let attrs = c.ce_upgrade_attrs(dom, nid_i);
                let id = diting_dom::NodeId::new(nid_i as u32);
                let pn = dom.take_ce_pending_nonce_hide(id);
                if attrs.is_empty() {
                    if dom.is_connected(id) {
                        c.ce_mark(dom, nid_i, true, true, None);
                        (attrs, pn, Some(true), true)
                    } else if !has_iframes {
                        (attrs, pn, Some(false), false)
                    } else {
                        // Even with child iframes (e.g. Speedometer), a node whose root is itself
                        // (createElement) or a DocumentFragment (importNode(template.content)) is
                        // provably disconnected in Rust without invoking JS `isConnected`.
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
        } else {
            for (local, mut val, ns) in attrs {
                if local == "nonce"
                    && ns.is_none()
                    && val.is_empty()
                    && let Some(ref orig) = pending_nonce
                {
                    val = orig.clone();
                    deferred_nonce_hide = Some(orig.clone());
                }
                super::dom_patches_api::invoke_ce_attr_changed_direct(
                    tc,
                    Some(global),
                    el,
                    &local,
                    None,
                    Some(&val),
                    ns.as_deref(),
                    true,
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
        let _ = invoke_connected_cb(tc, el);
        if let Some(orig) = deferred_nonce_hide {
            super::dom_patches_api::invoke_ce_attr_changed_direct(
                tc,
                Some(global),
                el,
                "nonce",
                Some(&orig),
                Some(""),
                None,
                true,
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
    let Some(reg) = as_obj(reg_v) else {
        return;
    };
    if !cer_has_defs(scope, reg) {
        return;
    }
    let Some(map) = fast_prop(scope, reg, b"_registry").and_then(as_map) else {
        return;
    };
    let low_v: Local<v8::Value> = if name.bytes().all(|b| !b.is_ascii_uppercase()) {
        ascii_or_v8_str(scope, name).into()
    } else {
        let low = name.to_ascii_lowercase();
        ascii_or_v8_str(scope, &low).into()
    };
    let Some(cls) = map.get(scope, low_v) else {
        return;
    };
    if cls.boolean_value(scope) {
        let already = fast_nid(scope, el)
            .and_then(|nid_i| {
                crate::dom_wrapper::with_fast_realm(scope, |st| {
                    st.dom_core.borrow().ce_query(nid_i).0
                })
            })
            .unwrap_or(false);
        if !already {
            upgrade_element_with_state(scope, global, st_opt, slot, reg, el, cls);
        }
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
fn invoke_disconnected_cb(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) {
    let Some(cb) = fast_prop(scope, el, b"disconnectedCallback").and_then(as_fn) else {
        return;
    };
    v8::tc_scope!(let tc, scope);
    let _ = cb.call(tc, el.into(), &[]);
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
    }
}

/// Fast single-borrow disconnect callback trigger by `nid`.
/// Skips wrapper resolution, `nodeType`, and `ce_name_registered` completely
/// when `nid` is not a connected custom element.
pub(crate) fn fire_disconnected_nid(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    nid_i: i32,
) {
    let was_conn = crate::dom_wrapper::with_fast_dom_core_tree(scope, |c, dom, _| {
        let (up, conn, _) = c.ce_query(nid_i);
        if !conn {
            return false;
        }
        c.ce_mark(dom, nid_i, up, false, None);
        true
    })
    .unwrap_or(false);
    if !was_conn {
        return;
    }
    let Some(el) = crate::dom_wrapper::wrapper_get_fast(scope, nid_i).or_else(|| {
        let v = super::dom_wrap_sel::wrap_nid_fast(scope, global, nid_i);
        as_obj(v)
    }) else {
        return;
    };
    invoke_disconnected_cb(scope, el);
}

pub(crate) fn fire_disconnected(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    el: Local<v8::Object>,
) {
    if let Some(nid_i) = fast_nid(scope, el) {
        let was_conn = crate::dom_wrapper::with_fast_dom_core_tree(scope, |c, dom, _| {
            let (up, conn, _) = c.ce_query(nid_i);
            if !conn {
                return false;
            }
            c.ce_mark(dom, nid_i, up, false, None);
            true
        })
        .unwrap_or(false);
        if was_conn {
            invoke_disconnected_cb(scope, el);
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
