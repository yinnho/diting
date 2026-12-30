//! Per-`<iframe>` WebIDL prototype chain isolation.
//!
//! Each `_IframeWindow` lazily materializes its own realm-local copies of host
//! WebIDL prototypes (`EventTarget.prototype`, `Node.prototype`,
//! `Element.prototype`, `HTMLElement.prototype`, `HTML*Element.prototype`,
//! `Document.prototype`, `Window.prototype`, `Event.prototype`,
//! `CSSStyleDeclaration.prototype`, `XMLHttpRequest.prototype`, etc.) whose
//! `[[Prototype]]` chain terminates in the iframe's own `Object.prototype`
//! (never in any top-window WebIDL prototype).
//!
//! Because own descriptors are copied onto each child prototype while keeping
//! the underlying native callback references, prototype-patching libraries such
//! as Angular's `zone.js` mutate only the iframe's own prototypes — never the
//! parent window's — while internal WebIDL brand checks recognize both host
//! prototypes and child-realm mirrors via [`PRIV_HOST_PROTO`].

use crate::dom_wrapper::{
    ReprotoFastOutcome, iframe_fast_doc_realm_id, iframe_fast_doc_win,
    iframe_fast_finish_host_proto_set, iframe_fast_get_mirror_by_win,
    iframe_fast_has_win_free_ctor_proto, iframe_fast_host_proto_of, iframe_fast_is_clean_host_fn,
    iframe_fast_is_host_proto, iframe_fast_mark_doc_unloaded, iframe_fast_mark_realm_disposed,
    iframe_fast_mark_win_free_ctor_proto, iframe_fast_proto_map_for_win, iframe_fast_proto_matches,
    iframe_fast_record_clean_host_fn, iframe_fast_register_host_proto, iframe_fast_register_realm,
    iframe_fast_reproto_for_rid, iframe_fast_reproto_for_win, iframe_fast_set_doc_realm,
    iframe_fast_set_doc_root_nid, iframe_fast_set_doc_win, iframe_fast_store_mirror,
    iframe_fast_win_realm_id,
};
use crate::webidl::core::v8_util::{
    as_arr, as_fn, as_map, as_obj, idx_arr, idx_obj, istr, priv_get, priv_get_arr, priv_get_obj,
    priv_key_bytes, priv_set, prop_fn, prop_obj,
};
use crate::webidl::fetch::blob_form::{get_prop, v8_str};
use v8::{Local, PropertyAttribute};

/// Private slot stamped on every child-realm mirror prototype pointing back to
/// its canonical host-realm WebIDL prototype (used by internal brand checks).
pub(crate) const PRIV_HOST_PROTO: &[u8] = b"diting#hostProto";
/// Private `v8::Map` on each `_IframeWindow` mapping `host_proto -> child_proto`.
const PRIV_CHILD_PROTO_MAP: &[u8] = b"diting#childProtoMap";
/// Private `v8::Array` on each `_IframeWindow` tracking every lazy `"constructor"`
/// callback `pack` array installed on child prototypes so `clear_child_proto_map`
/// can null `pack[0]`/`pack[2]`/`pack[3]` on disposal.
const PRIV_CHILD_PROTO_PACKS: &[u8] = b"diting#childProtoPacks";
/// Private `v8::Set` on `top_global` containing canonical host WebIDL prototypes
/// (used to distinguish built-in host prototypes from author subclass prototypes).
const PRIV_HOST_PROTO_SET: &[u8] = b"diting#g:hostProtoSet";
/// Private slot cached on an iframe document's root `<html>` element pointing
/// directly to its owning `_IframeWindow`.
pub(crate) const PRIV_IFRAME_ROOT_WIN: &[u8] = b"diting#iframeRootWin";
/// Re-entrancy guard while a child prototype's lazy `"constructor"` getter is
/// materializing `win[CtorName]`.
pub(crate) const PRIV_CTOR_LAZY_BUSY: &[u8] = b"diting#ctorLazyBusy";
/// Private `u32` creation-realm ID stamped on each `_IframeWindow`.
pub(crate) const PRIV_IFRAME_REALM_ID: &[u8] = b"diting#iframeRealmId";
/// Private `u32` creation-realm ID stamped on each `_IframeDocument` and
/// frameless `Document` created from an iframe's `DOMImplementation`.
pub(crate) const PRIV_DOC_REALM_ID: &[u8] = b"diting#docRealmId";
/// Private marker stamped on `win`-free child constructors (`DOMException`,
/// `MessageEvent`, `Blob`, `CSSStyleDeclaration`, `CSSRule`, `CSSStyleRule`)
/// that retain no reference to `win`, `doc`, or `child_ctx`.
pub(crate) const PRIV_WIN_FREE_CTOR: &[u8] = b"diting#winFreeCtor";
/// Private marker stamped on a child prototype whose `.constructor` was
/// populated with a `PRIV_WIN_FREE_CTOR` so `clear_child_proto_map` never
/// invokes lazy `"constructor"` getters on other prototypes.
const PRIV_PROTO_HAS_WIN_FREE_CTOR: &[u8] = b"diting#protoWinFreeCtor";

/// Tag a `win`-free child constructor and its paired child prototype so
/// `clear_child_proto_map` preserves `child_proto.constructor` after disposal.
pub(crate) fn mark_win_free_ctor(
    scope: &mut v8::PinScope<'_, '_>,
    ctor: Local<'_, v8::Object>,
    child_proto: Local<'_, v8::Object>,
) {
    let tr = v8::Boolean::new(scope, true);
    priv_set(scope, ctor, PRIV_WIN_FREE_CTOR, tr.into());
    priv_set(scope, child_proto, PRIV_PROTO_HAS_WIN_FREE_CTOR, tr.into());
    iframe_fast_mark_win_free_ctor_proto(scope, child_proto);
}

/// Return the nonzero creation-realm ID assigned to `_IframeWindow` `win`, or `0`.
pub(crate) fn win_realm_id(scope: &mut v8::PinScope<'_, '_>, win: Local<'_, v8::Object>) -> u32 {
    if !crate::dom_wrapper::has_creation_realms(scope) {
        return 0;
    }
    if let Some(rid) = iframe_fast_win_realm_id(scope, win) {
        return rid;
    }
    let win = super::iframe_context::unwrap_iframe_win(scope, Local::new(scope, win));
    priv_get(scope, win, PRIV_IFRAME_REALM_ID)
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0)
}

/// Ensure `_IframeWindow` `win` has a registered creation-realm ID and
/// `PRIV_CHILD_PROTO_MAP`, returning its nonzero `realm_id`.
pub(crate) fn ensure_win_realm_id(
    scope: &mut v8::PinScope<'_, '_>,
    win: Local<'_, v8::Object>,
) -> u32 {
    if let Some(rid) = iframe_fast_win_realm_id(scope, win) {
        return rid;
    }
    let win = super::iframe_context::unwrap_iframe_win(scope, Local::new(scope, win));
    let existing = priv_get(scope, win, PRIV_IFRAME_REALM_ID)
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    if existing != 0 {
        return existing;
    }
    let _ = ensure_child_proto_map(scope, win);
    if let Some(rid) = iframe_fast_win_realm_id(scope, win) {
        return rid;
    }
    priv_get(scope, win, PRIV_IFRAME_REALM_ID)
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0)
}

/// Stamp creation-realm ID `rid` onto a `Document` (`_IframeDocument` or
/// frameless `Document`).
pub(crate) fn set_doc_realm_id(
    scope: &mut v8::PinScope<'_, '_>,
    doc: Local<'_, v8::Object>,
    rid: u32,
) {
    if rid == 0 {
        return;
    }
    let rv = v8::Integer::new_from_unsigned(scope, rid);
    priv_set(scope, doc, PRIV_DOC_REALM_ID, rv.into());
    iframe_fast_set_doc_realm(scope, doc, rid);
}

/// Resolve the creation-realm ID of a `Document` (`0` = main/top realm).
pub(crate) fn doc_realm_id(scope: &mut v8::PinScope<'_, '_>, doc: Local<'_, v8::Object>) -> u32 {
    if !crate::dom_wrapper::has_creation_realms(scope) {
        return 0;
    }
    if let Some(rid) = iframe_fast_doc_realm_id(scope, doc) {
        return rid;
    }
    let mut cur = Local::new(scope, doc);
    for _ in 0..8 {
        if let Some(rid) = priv_get(scope, cur, PRIV_DOC_REALM_ID)
            .and_then(|v| v.uint32_value(scope))
            .filter(|&r| r != 0)
        {
            iframe_fast_set_doc_realm(scope, doc, rid);
            return rid;
        }
        if let Some(win) = prop_obj(scope, cur, "_win") {
            let rid = win_realm_id(scope, win);
            if rid != 0 {
                set_doc_realm_id(scope, cur, rid);
                if !cur.strict_equals(doc.into()) {
                    iframe_fast_set_doc_realm(scope, doc, rid);
                }
                return rid;
            }
        }
        if let Some(next) = prop_obj(scope, cur, "_creatorDoc")
            .or_else(|| prop_obj(scope, cur, "_templateParentDoc"))
            .filter(|n| !n.strict_equals(cur.into()))
        {
            cur = next;
            continue;
        }
        break;
    }
    0
}

/// Resolve the creation-realm ID of `node`'s CURRENT node document
/// (`0` = main/top realm). Used when creating new child nodes (`innerHTML`,
/// `insertAdjacentHTML`) or new attributes (`setAttribute*`) on `node`.
pub(crate) fn node_doc_realm_id(
    scope: &mut v8::PinScope<'_, '_>,
    node: Local<'_, v8::Object>,
) -> u32 {
    if !crate::dom_wrapper::has_creation_realms(scope) {
        return 0;
    }
    let node = crate::webidl::core::dispatch::unwrap_platform_proxy(scope, node)
        .unwrap_or_else(|| Local::new(scope, node));
    let direct = doc_realm_id(scope, node);
    if direct != 0 {
        return direct;
    }
    let nid_opt = crate::dom_wrapper::dom_node_nid(scope, node).filter(|&n| n >= 0);
    if let Some(nid) = nid_opt
        && crate::dom_direct::with_dom_tree_ref(scope, |dom| dom.is_connected(nid)) == Some(true)
    {
        return 0;
    }
    if let Some(od) = crate::webidl::core::v8_util::owner_doc_get(scope, node.into())
        .and_then(as_obj)
        .or_else(|| prop_obj(scope, node, "_ownerDoc"))
    {
        return doc_realm_id(scope, od);
    }
    if let Some(mut cur) = nid_opt {
        for _ in 0..512 {
            let next = crate::dom_direct::with_dom_tree_ref(scope, |dom| {
                let p = dom.parent_node(cur);
                if p >= 0 {
                    return p;
                }
                let sh = dom.shadow_host_nid(cur);
                if sh >= 0 {
                    return sh;
                }
                dom.template_host_nid(cur)
            })
            .unwrap_or(-1);
            if next < 0 {
                break;
            }
            cur = next;
            if let Some(anc) = crate::dom_wrapper::wrapper_get_fast(scope, cur) {
                let d_rid = doc_realm_id(scope, anc);
                if d_rid != 0 {
                    return d_rid;
                }
                if let Some(od) = crate::webidl::core::v8_util::owner_doc_get(scope, anc.into())
                    .and_then(as_obj)
                    .or_else(|| prop_obj(scope, anc, "_ownerDoc"))
                {
                    return doc_realm_id(scope, od);
                }
            }
        }
    }
    0
}

/// Resolve the relevant realm ID for a DOM receiver (`Document`, `Element`,
/// `DocumentFragment`) when minting returned objects like static `NodeList`s.
pub(crate) fn receiver_realm_id(
    scope: &mut v8::PinScope<'_, '_>,
    receiver: Local<'_, v8::Object>,
) -> u32 {
    if !crate::dom_wrapper::has_creation_realms(scope) {
        return 0;
    }
    let direct = doc_realm_id(scope, receiver);
    if direct != 0 {
        return direct;
    }
    if let Some(nid) = crate::dom_wrapper::dom_node_nid(scope, receiver).filter(|&n| n >= 0) {
        let rid = crate::dom_wrapper::node_creation_realm(scope, nid);
        if rid != 0 {
            return rid;
        }
    }
    node_doc_realm_id(scope, receiver)
}

/// Return the canonical host WebIDL prototype behind `proto_val` if `proto_val`
/// is an iframe child-realm mirror prototype; otherwise `None`.
#[inline]
pub(crate) fn host_proto_of<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    proto_val: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    if !crate::dom_wrapper::has_child_iframes(scope) {
        return None;
    }
    let po = as_obj(proto_val)?;
    if !po.is_proxy()
        && let Some(hit) = iframe_fast_host_proto_of(scope, po)
    {
        return hit;
    }
    priv_get_obj(scope, po, PRIV_HOST_PROTO)
}

/// True when `candidate` is either identical to `target_host_proto` or is a
/// child-iframe mirror of `target_host_proto`.
#[inline]
pub(crate) fn proto_matches(
    scope: &mut v8::PinScope<'_, '_>,
    candidate: Local<'_, v8::Value>,
    target_host_proto: Local<'_, v8::Value>,
) -> bool {
    if candidate.strict_equals(target_host_proto) {
        return true;
    }
    if !crate::dom_wrapper::has_child_iframes(scope) {
        return false;
    }
    let Some(po) = as_obj(candidate) else {
        return false;
    };
    if !po.is_proxy()
        && let Some(target_obj) = as_obj(target_host_proto)
        && let Some(matched) = iframe_fast_proto_matches(scope, po, target_obj)
    {
        return matched;
    }
    priv_get(scope, po, PRIV_HOST_PROTO).is_some_and(|hp| hp.strict_equals(target_host_proto))
}

pub(super) fn ensure_host_proto_set<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    top_global: Local<'_, v8::Object>,
) -> Local<'s, v8::Set> {
    if let Some(s) = priv_get(scope, top_global, PRIV_HOST_PROTO_SET)
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
    {
        if iframe_fast_is_host_proto(scope, top_global).is_none() {
            let arr = s.as_array(scope);
            for i in 0..arr.length() {
                if let Some(po) = idx_obj(scope, arr, i) {
                    iframe_fast_register_host_proto(scope, top_global, po);
                }
            }
            iframe_fast_finish_host_proto_set(scope);
        }
        return s;
    }
    let set = v8::Set::new(scope);
    let obj_proto =
        prop_obj(scope, top_global, "Object").and_then(|c| get_prop(scope, c, "prototype"));
    let err_proto =
        prop_obj(scope, top_global, "Error").and_then(|c| get_prop(scope, c, "prototype"));

    let add_chain = |scope: &mut v8::PinScope<'_, '_>, start: Local<'_, v8::Object>| {
        let mut cur: Option<Local<v8::Value>> = Some(start.into());
        for _ in 0..24 {
            let Some(pv) = cur else { break };
            if pv.is_null_or_undefined() {
                break;
            }
            if obj_proto.is_some_and(|op| pv.strict_equals(op))
                || err_proto.is_some_and(|ep| pv.strict_equals(ep))
            {
                break;
            }
            if set.has(scope, pv) == Some(true) {
                break;
            }
            let _ = set.add(scope, pv);
            if let Some(po) = as_obj(pv) {
                iframe_fast_register_host_proto(scope, top_global, po);
                cur = po.get_prototype(scope);
            } else {
                cur = None;
            }
        }
    };

    if let Some(fg) = priv_get_arr(scope, top_global, b"diting#g:frame_globals") {
        for i in 0..fg.length() {
            if let Some(entry) = idx_arr(scope, fg, i)
                && let Some(d) = entry.get_index(scope, 1).and_then(as_obj)
                && let Some(ctor) = get_prop(scope, d, "value").and_then(as_obj)
                && let Some(proto) = get_prop(scope, ctor, "prototype").and_then(as_obj)
            {
                add_chain(scope, proto);
            }
        }
    }
    for name in [
        "_IframeWindow",
        "_IframeDocument",
        "Window",
        "EventTarget",
        "Observable",
        "Subscriber",
        "DOMParser",
        "CSSStyleSheet",
        "CSSStyleDeclaration",
        "CSSRule",
        "CSSStyleRule",
        "Document",
        "HTMLDocument",
        "XMLDocument",
        "Node",
        "Element",
        "HTMLElement",
        "SVGElement",
        "MathMLElement",
        "CharacterData",
        "Text",
        "Comment",
        "CDATASection",
        "ProcessingInstruction",
        "DocumentFragment",
        "ShadowRoot",
        "DocumentType",
        "Attr",
        "Range",
        "NodeList",
        "Selection",
        "MediaQueryList",
        "MediaQueryListEvent",
        "Event",
        "CustomEvent",
        "MessageEvent",
        "Blob",
        "DOMException",
        "CustomElementRegistry",
        "History",
        "Location",
        "Navigation",
        "IDBFactory",
        "TrustedTypePolicyFactory",
    ] {
        if let Some(proto) = prop_obj(scope, top_global, name)
            .and_then(|c| get_prop(scope, c, "prototype"))
            .and_then(as_obj)
        {
            add_chain(scope, proto);
        }
    }
    priv_set(scope, top_global, PRIV_HOST_PROTO_SET, set.into());
    iframe_fast_finish_host_proto_set(scope);
    set
}

/// True when `proto` is a canonical built-in host WebIDL prototype (not a user
/// subclass prototype and not already a child-realm mirror).
pub(crate) fn is_host_webidl_proto(
    scope: &mut v8::PinScope<'_, '_>,
    top_global: Local<'_, v8::Object>,
    proto: Local<'_, v8::Object>,
) -> bool {
    if let Some(hit) = iframe_fast_is_host_proto(scope, proto) {
        return hit;
    }
    if host_proto_of(scope, proto.into()).is_some() {
        return false;
    }
    let set = ensure_host_proto_set(scope, top_global);
    set.has(scope, proto.into()) == Some(true)
}

fn ensure_child_proto_map<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    win: Local<'_, v8::Object>,
) -> Local<'s, v8::Map> {
    if let Some(m) = iframe_fast_proto_map_for_win(scope, win) {
        return m;
    }
    let cur_g = scope.get_current_context().global(scope);
    let top_global =
        super::iframe_context::top_global_for_child_global(scope, cur_g).unwrap_or(cur_g);
    if let Some(m) = priv_get(scope, win, PRIV_CHILD_PROTO_MAP).and_then(as_map) {
        let rid = priv_get(scope, win, PRIV_IFRAME_REALM_ID)
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0);
        iframe_fast_register_realm(scope, top_global, rid, win, m);
        return m;
    }
    // Always allocate the refcounted `proto_map` in `top_ctx` (never `child_ctx`)
    // so its V8 hidden class / NativeContext pointer never pins a disposed iframe.
    let m = if !cur_g.strict_equals(top_global.into())
        && let Some(top_ctx) = top_global.get_creation_context(scope)
    {
        let top_scope = &mut v8::ContextScope::new(scope, top_ctx);
        v8::Map::new(top_scope)
    } else {
        v8::Map::new(scope)
    };
    priv_set(scope, win, PRIV_CHILD_PROTO_MAP, m.into());
    let mut rid = priv_get(scope, win, PRIV_IFRAME_REALM_ID)
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    if rid == 0 {
        rid = crate::dom_wrapper::register_creation_realm(scope, win, m);
        if rid != 0 {
            let rv = v8::Integer::new_from_unsigned(scope, rid);
            priv_set(scope, win, PRIV_IFRAME_REALM_ID, rv.into());
        }
    }
    iframe_fast_register_realm(scope, top_global, rid, win, m);
    m
}

fn cb_child_proto_ctor_lazy(
    scope: &mut v8::PinScope<'_, '_>,
    _key: Local<v8::Name>,
    args: v8::PropertyCallbackArguments<'_>,
    mut rv: v8::ReturnValue<v8::Value>,
) {
    let Some(pack) = as_arr(args.data()) else {
        return;
    };
    let Some(win) = idx_obj(scope, pack, 0) else {
        return;
    };
    let Some(cname) = pack.get_index(scope, 1) else {
        return;
    };
    let fallback = pack.get_index(scope, 2);
    let Some(host_global) = idx_obj(scope, pack, 3) else {
        return;
    };
    let Some(host_ctx) = host_global.get_creation_context(scope) else {
        return;
    };
    let holder = args.holder();
    let cscope = &mut v8::ContextScope::new(scope, host_ctx);
    let tr = v8::Boolean::new(cscope, true);
    let fl = v8::Boolean::new(cscope, false);
    priv_set(cscope, holder, PRIV_CTOR_LAZY_BUSY, tr.into());
    if let Some(v) = super::iframe_xo_wrap::resolve_xo_lazy_ctor(cscope, win, cname) {
        priv_set(cscope, holder, PRIV_CTOR_LAZY_BUSY, fl.into());
        rv.set(v);
        return;
    }
    let resolved = win.get(cscope, cname);
    priv_set(cscope, holder, PRIV_CTOR_LAZY_BUSY, fl.into());
    if let Some(v) = resolved
        && !v.is_undefined()
    {
        rv.set(v);
        return;
    }
    if let Some(fb) = fallback {
        rv.set(fb);
    }
}

struct ProtoCopyCtx<'s> {
    top_obj_proto: Option<Local<'s, v8::Value>>,
    top_err_proto: Option<Local<'s, v8::Value>>,
    child_obj_proto: Option<Local<'s, v8::Value>>,
    child_err_proto: Option<Local<'s, v8::Value>>,
    obj_ctor: Option<Local<'s, v8::Object>>,
    define_prop: Option<Local<'s, v8::Function>>,
    k_ctor: Local<'s, v8::String>,
    k_value: Local<'s, v8::String>,
}

fn build_proto_copy_ctx<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    top_global: Local<'_, v8::Object>,
    child_g: Option<Local<'_, v8::Object>>,
) -> ProtoCopyCtx<'s> {
    let obj_ctor = prop_obj(scope, top_global, "Object");
    let top_obj_proto = obj_ctor.and_then(|c| get_prop(scope, c, "prototype"));
    let define_prop = obj_ctor.and_then(|c| prop_fn(scope, c, "defineProperty"));
    let top_err_proto =
        prop_obj(scope, top_global, "Error").and_then(|c| get_prop(scope, c, "prototype"));
    let child_obj_proto = child_g
        .and_then(|cg| prop_obj(scope, cg, "Object"))
        .and_then(|c| get_prop(scope, c, "prototype"));
    let child_err_proto = child_g
        .and_then(|cg| prop_obj(scope, cg, "Error"))
        .and_then(|c| get_prop(scope, c, "prototype"));
    ProtoCopyCtx {
        top_obj_proto,
        top_err_proto,
        child_obj_proto,
        child_err_proto,
        obj_ctor,
        define_prop,
        k_ctor: istr(scope, b"constructor"),
        k_value: istr(scope, b"value"),
    }
}

/// Return (or lazily create) the realm-local mirror of `host_proto` owned by
/// `_IframeWindow` `win`, copying all own descriptors onto the mirror and
/// linking its `[[Prototype]]` chain purely through `win`'s own mirror chain
/// down to `win`'s `Object.prototype` (or `Error.prototype`).
pub(crate) fn win_child_proto<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    top_global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    host_proto: Local<'_, v8::Object>,
) -> Local<'s, v8::Object> {
    if let Some(hit) = iframe_fast_get_mirror_by_win(scope, win, host_proto) {
        return hit;
    }
    // Always materialize mirror prototypes and helper arrays in `top_ctx` so
    // their V8 `Map` / `NativeContext` never retains a disposed `child_ctx`
    // while `proto_map` lives in `CreationRealmRegistry`.
    let cur_g = scope.get_current_context().global(scope);
    if !cur_g.strict_equals(top_global.into())
        && let Some(top_ctx) = top_global.get_creation_context(scope)
    {
        let top_scope = &mut v8::ContextScope::new(scope, top_ctx);
        let win_l = Local::new(top_scope, win);
        let win = super::iframe_context::unwrap_iframe_win(top_scope, win_l);
        let canonical = host_proto_of(top_scope, host_proto.into())
            .unwrap_or_else(|| Local::new(top_scope, host_proto));
        return win_child_proto_inner(top_scope, top_global, win, canonical, None, 0);
    }
    let win = super::iframe_context::unwrap_iframe_win(scope, Local::new(scope, win));
    let canonical =
        host_proto_of(scope, host_proto.into()).unwrap_or_else(|| Local::new(scope, host_proto));
    win_child_proto_inner(scope, top_global, win, canonical, None, 0)
}

fn win_child_proto_inner<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    top_global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    host_proto: Local<'_, v8::Object>,
    copy_ctx: Option<&ProtoCopyCtx<'s>>,
    depth: u8,
) -> Local<'s, v8::Object> {
    if let Some(hit) = iframe_fast_get_mirror_by_win(scope, win, host_proto) {
        return hit;
    }
    let map = ensure_child_proto_map(scope, win);
    let rid = win_realm_id(scope, win);
    if let Some(hit) = map.get(scope, host_proto.into()).and_then(as_obj) {
        iframe_fast_store_mirror(scope, rid, host_proto, hit);
        return hit;
    }
    if iframe_fast_is_host_proto(scope, host_proto).is_none() {
        let _ = ensure_host_proto_set(scope, top_global);
    }
    let owned_ctx;
    let ctx = match copy_ctx {
        Some(c) => c,
        None => {
            let child_g = super::iframe_context::existing_child_global_for_win(scope, win);
            owned_ctx = build_proto_copy_ctx(scope, top_global, child_g);
            &owned_ctx
        }
    };

    let child_parent: Local<v8::Value> = if depth >= 20 {
        v8::null(scope).into()
    } else {
        match host_proto.get_prototype(scope) {
            None => v8::null(scope).into(),
            Some(pv) if pv.is_null_or_undefined() => v8::null(scope).into(),
            Some(pv) if ctx.top_obj_proto.is_some_and(|op| pv.strict_equals(op)) => {
                ctx.child_obj_proto.unwrap_or(pv)
            }
            Some(pv) if ctx.top_err_proto.is_some_and(|ep| pv.strict_equals(ep)) => {
                ctx.child_err_proto.unwrap_or(pv)
            }
            Some(pv) => {
                if let Some(po) = as_obj(pv) {
                    let canon_po = host_proto_of(scope, po.into()).unwrap_or(po);
                    win_child_proto_inner(scope, top_global, win, canon_po, Some(ctx), depth + 1)
                        .into()
                } else {
                    v8::null(scope).into()
                }
            }
        }
    };

    let cp = v8::Object::with_prototype_and_properties(scope, child_parent, &[], &[]);
    priv_set(scope, cp, PRIV_HOST_PROTO, host_proto.into());
    let _ = map.set(scope, host_proto.into(), cp.into());
    iframe_fast_store_mirror(scope, rid, host_proto, cp);

    if let (Some(obj_ctor), Some(def_fn)) = (ctx.obj_ctor, ctx.define_prop)
        && let Some(keys) = host_proto.get_own_property_names(
            scope,
            v8::GetPropertyNamesArgs {
                property_filter: v8::PropertyFilter::ALL_PROPERTIES,
                ..Default::default()
            },
        )
    {
        let mut packs_opt: Option<Local<v8::Array>> = None;
        for i in 0..keys.length() {
            let Some(k) = keys.get_index(scope, i) else {
                continue;
            };
            let Ok(k_name) = Local::<v8::Name>::try_from(k) else {
                continue;
            };
            let is_ctor_key = k.strict_equals(ctx.k_ctor.into());
            let Some(desc) = host_proto
                .get_own_property_descriptor(scope, k_name)
                .and_then(as_obj)
            else {
                continue;
            };
            if is_ctor_key
                && let Some(ctor_fn) = desc.get(scope, ctx.k_value.into()).and_then(as_fn)
            {
                let cname_v = super::iframe_xo_wrap::safe_fn_name(scope, ctor_fn);
                let cname_s = cname_v.to_rust_string_lossy(scope);
                // Internal `_IframeWindow` / `_IframeDocument` wrappers inherit
                // `.constructor` from `Window.prototype` / `HTMLDocument.prototype`.
                if cname_s == "_IframeWindow" || cname_s == "_IframeDocument" {
                    continue;
                }
                let cname_name: Local<v8::Name> = cname_v.into();
                if !cname_s.is_empty()
                    && top_global
                        .has_own_property(scope, cname_name)
                        .unwrap_or(false)
                {
                    let pack = v8::Array::new(scope, 4);
                    let _ = pack.set_index(scope, 0, win.into());
                    let _ = pack.set_index(scope, 1, cname_v.into());
                    let _ = pack.set_index(scope, 2, ctor_fn.into());
                    let _ = pack.set_index(scope, 3, top_global.into());
                    let _ = cp.set_lazy_data_property_with_data(
                        scope,
                        ctx.k_ctor.into(),
                        cb_child_proto_ctor_lazy,
                        pack.into(),
                        PropertyAttribute::DONT_ENUM,
                        v8::SideEffectType::HasNoSideEffect,
                        v8::SideEffectType::HasSideEffect,
                    );
                    let packs = match packs_opt {
                        Some(a) => a,
                        None => {
                            let a = match priv_get_arr(scope, win, PRIV_CHILD_PROTO_PACKS) {
                                Some(a) => a,
                                None => {
                                    let a = v8::Array::new(scope, 0);
                                    priv_set(scope, win, PRIV_CHILD_PROTO_PACKS, a.into());
                                    a
                                }
                            };
                            packs_opt = Some(a);
                            a
                        }
                    };
                    let idx = packs.length();
                    let _ = packs.set_index(scope, idx, pack.into());
                    continue;
                }
            }
            v8::tc_scope!(let tc, scope);
            let _ = def_fn.call(tc, obj_ctor.into(), &[cp.into(), k, desc.into()]);
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
            }
        }
    }

    super::iframe_xo_wrap::wrap_single_xo_child_proto(scope, win, cp);
    cp
}

/// Define `child_proto.constructor = ctor` unless `child_proto`'s lazy
/// `"constructor"` getter is currently executing on this same prototype.
pub(crate) fn set_child_proto_ctor_if_not_busy(
    scope: &mut v8::PinScope<'_, '_>,
    child_proto: Local<'_, v8::Object>,
    ctor: Local<'_, v8::Value>,
) {
    if priv_get(scope, child_proto, PRIV_CTOR_LAZY_BUSY).is_some_and(|v| v.boolean_value(scope)) {
        return;
    }
    priv_set(
        scope,
        child_proto,
        super::iframe_xo_wrap::PRIV_PROTO_CTOR_EAGER,
        v8::Boolean::new(scope, true).into(),
    );
    let ck = v8_str(scope, "constructor");
    // Delete any pending lazy `"constructor"` data property first so
    // `define_own_property` does not invoke `cb_child_proto_ctor_lazy`
    // re-entrantly while the constructor itself is being materialized.
    let _ = child_proto.delete(scope, ck.into());
    let _ = child_proto.define_own_property(scope, ck.into(), ctor, PropertyAttribute::DONT_ENUM);
}

/// Re-parent any already-created root child prototypes on `win` whose
/// `[[Prototype]]` pointed at `top_global.Object.prototype` / `Error.prototype`
/// before `child_ctx` was initialized, so they now inherit from `child_ctx`'s
/// own `Object.prototype` / `Error.prototype`.
pub(crate) fn reparent_child_root_protos(
    scope: &mut v8::PinScope<'_, '_>,
    top_global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    child_obj_proto: Option<Local<'_, v8::Value>>,
    child_err_proto: Option<Local<'_, v8::Value>>,
) {
    let win = super::iframe_context::unwrap_iframe_win(scope, Local::new(scope, win));
    let Some(map) = iframe_fast_proto_map_for_win(scope, win)
        .or_else(|| priv_get(scope, win, PRIV_CHILD_PROTO_MAP).and_then(as_map))
    else {
        return;
    };
    if map.size() == 0 {
        return;
    }
    let top_obj_proto =
        prop_obj(scope, top_global, "Object").and_then(|c| get_prop(scope, c, "prototype"));
    let top_err_proto =
        prop_obj(scope, top_global, "Error").and_then(|c| get_prop(scope, c, "prototype"));
    let kv = map.as_array(scope);
    let mut i = 1u32;
    while i < kv.length() {
        if let Some(cp) = idx_obj(scope, kv, i)
            && let Some(cur_p) = cp.get_prototype(scope)
        {
            if let Some(cop) = child_obj_proto
                && top_obj_proto.is_some_and(|top_p| cur_p.strict_equals(top_p))
            {
                let _ = cp.set_prototype(scope, cop);
            } else if let Some(cep) = child_err_proto
                && top_err_proto.is_some_and(|top_e| cur_p.strict_equals(top_e))
            {
                let _ = cp.set_prototype(scope, cep);
            }
        }
        i += 2;
    }
}

/// Lazily materialize (or look up) the mirror of `host_proto` inside a disposed
/// realm's refcounted `proto_map` without needing `win` or `child_ctx`.
/// Intermediate `cp -> cp_super` links reuse existing entries in `map` while
/// root prototypes inherit from `top_global.Object.prototype` / `Error.prototype`.
fn proto_map_child_proto_inner<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    top_global: Local<'_, v8::Object>,
    map: Local<'_, v8::Map>,
    host_proto: Local<'_, v8::Object>,
    copy_ctx: Option<&ProtoCopyCtx<'_>>,
    depth: u8,
) -> Local<'s, v8::Object> {
    if let Some(hit) = map.get(scope, host_proto.into()).and_then(as_obj) {
        return hit;
    }
    let owned_ctx;
    let ctx = match copy_ctx {
        Some(c) => c,
        None => {
            owned_ctx = build_proto_copy_ctx(scope, top_global, None);
            &owned_ctx
        }
    };
    let child_parent: Local<v8::Value> = if depth >= 20 {
        v8::null(scope).into()
    } else {
        match host_proto.get_prototype(scope) {
            None => v8::null(scope).into(),
            Some(pv) if pv.is_null_or_undefined() => v8::null(scope).into(),
            Some(pv) if ctx.top_obj_proto.is_some_and(|op| pv.strict_equals(op)) => pv,
            Some(pv) if ctx.top_err_proto.is_some_and(|ep| pv.strict_equals(ep)) => pv,
            Some(pv) => {
                if let Some(po) = as_obj(pv) {
                    let canon_po = host_proto_of(scope, po.into()).unwrap_or(po);
                    proto_map_child_proto_inner(
                        scope,
                        top_global,
                        map,
                        canon_po,
                        Some(ctx),
                        depth + 1,
                    )
                    .into()
                } else {
                    v8::null(scope).into()
                }
            }
        }
    };
    let cp = v8::Object::with_prototype_and_properties(scope, child_parent, &[], &[]);
    priv_set(scope, cp, PRIV_HOST_PROTO, host_proto.into());
    let _ = map.set(scope, host_proto.into(), cp.into());
    iframe_fast_store_mirror(scope, 0, host_proto, cp);
    if let (Some(obj_ctor), Some(def_fn)) = (ctx.obj_ctor, ctx.define_prop)
        && let Some(keys) = host_proto.get_own_property_names(
            scope,
            v8::GetPropertyNamesArgs {
                property_filter: v8::PropertyFilter::ALL_PROPERTIES,
                ..Default::default()
            },
        )
    {
        for i in 0..keys.length() {
            let Some(k) = keys.get_index(scope, i) else {
                continue;
            };
            if k.strict_equals(ctx.k_ctor.into()) {
                continue;
            }
            let Ok(k_name) = Local::<v8::Name>::try_from(k) else {
                continue;
            };
            let Some(desc) = host_proto
                .get_own_property_descriptor(scope, k_name)
                .and_then(as_obj)
            else {
                continue;
            };
            v8::tc_scope!(let tc, scope);
            let _ = def_fn.call(tc, obj_ctor.into(), &[cp.into(), k, desc.into()]);
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
            }
        }
    }
    cp
}

/// Re-prototype a freshly created/wrapped host WebIDL instance `obj` onto
/// creation realm `rid`'s mirror prototype chain. Delegates to
/// [`reproto_host_obj_to_iframe`] while the realm's `_IframeWindow` is live,
/// and uses the refcounted `proto_map` directly after disposal so never-wrapped
/// nodes adopted after frame removal retain their creation-realm prototype chain.
pub(crate) fn reproto_host_obj_to_realm(
    scope: &mut v8::PinScope<'_, '_>,
    top_global: Local<'_, v8::Object>,
    rid: u32,
    obj: Local<'_, v8::Object>,
) {
    if rid == 0 {
        return;
    }
    let target = crate::webidl::core::dispatch::unwrap_platform_proxy(scope, obj)
        .unwrap_or_else(|| Local::new(scope, obj));
    let Some(cur_p) = target.get_prototype(scope).and_then(as_obj) else {
        return;
    };
    match iframe_fast_reproto_for_rid(scope, rid, cur_p) {
        ReprotoFastOutcome::SetProto(cp) => {
            let _ = target.set_prototype(scope, cp.into());
            return;
        }
        ReprotoFastOutcome::SkipNotHostProto => return,
        ReprotoFastOutcome::WinDisposed(_) | ReprotoFastOutcome::Fallback => {}
    }
    let Some((proto_map, live_win)) = crate::dom_wrapper::lookup_creation_realm(scope, rid) else {
        return;
    };
    if let Some(win) = live_win
        && !priv_get(scope, win, super::iframe_context::PRIV_IFRAME_DISPOSED)
            .is_some_and(|v| v.boolean_value(scope))
    {
        reproto_host_obj_to_iframe(scope, top_global, win, target);
        return;
    }
    if !is_host_webidl_proto(scope, top_global, cur_p) {
        return;
    }
    let cur_g = scope.get_current_context().global(scope);
    let cp = if !cur_g.strict_equals(top_global.into())
        && let Some(top_ctx) = top_global.get_creation_context(scope)
    {
        let top_scope = &mut v8::ContextScope::new(scope, top_ctx);
        proto_map_child_proto_inner(top_scope, top_global, proto_map, cur_p, None, 0)
    } else {
        proto_map_child_proto_inner(scope, top_global, proto_map, cur_p, None, 0)
    };
    let _ = target.set_prototype(scope, cp.into());
}

/// Convenience wrapper for [`reproto_host_obj_to_realm`] that resolves
/// `top_global` from `scope`.
pub(crate) fn reproto_host_obj_to_realm_cur(
    scope: &mut v8::PinScope<'_, '_>,
    rid: u32,
    obj: Local<'_, v8::Object>,
) {
    if rid == 0 {
        return;
    }
    let target = crate::webidl::core::dispatch::unwrap_platform_proxy(scope, obj)
        .unwrap_or_else(|| Local::new(scope, obj));
    let Some(cur_p) = target.get_prototype(scope).and_then(as_obj) else {
        return;
    };
    match iframe_fast_reproto_for_rid(scope, rid, cur_p) {
        ReprotoFastOutcome::SetProto(cp) => {
            let _ = target.set_prototype(scope, cp.into());
            return;
        }
        ReprotoFastOutcome::SkipNotHostProto => return,
        ReprotoFastOutcome::WinDisposed(_) | ReprotoFastOutcome::Fallback => {}
    }
    let cur_g = scope.get_current_context().global(scope);
    let top_global =
        super::iframe_context::top_global_for_child_global(scope, cur_g).unwrap_or(cur_g);
    reproto_host_obj_to_realm(scope, top_global, rid, target);
}

/// Re-prototype a freshly created/wrapped host WebIDL instance `obj` onto
/// `win`'s realm-local mirror of its current prototype. Leaves user subclass
/// prototypes (such as upgraded custom elements) and already-mirrored objects
/// untouched.
pub(crate) fn reproto_host_obj_to_iframe(
    scope: &mut v8::PinScope<'_, '_>,
    top_global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    obj: Local<'_, v8::Object>,
) {
    let target = crate::webidl::core::dispatch::unwrap_platform_proxy(scope, obj)
        .unwrap_or_else(|| Local::new(scope, obj));
    let Some(cur_p) = target.get_prototype(scope).and_then(as_obj) else {
        return;
    };
    match iframe_fast_reproto_for_win(scope, win, cur_p) {
        ReprotoFastOutcome::SetProto(cp) => {
            let _ = target.set_prototype(scope, cp.into());
            return;
        }
        ReprotoFastOutcome::SkipNotHostProto => return,
        ReprotoFastOutcome::WinDisposed(rid) => {
            if rid != 0 {
                reproto_host_obj_to_realm(scope, top_global, rid, target);
            }
            return;
        }
        ReprotoFastOutcome::Fallback => {}
    }
    let win = super::iframe_context::unwrap_iframe_win(scope, Local::new(scope, win));
    if priv_get(scope, win, super::iframe_context::PRIV_IFRAME_DISPOSED)
        .is_some_and(|v| v.boolean_value(scope))
    {
        let rid = win_realm_id(scope, win);
        if rid != 0 {
            reproto_host_obj_to_realm(scope, top_global, rid, target);
        }
        return;
    }
    if !is_host_webidl_proto(scope, top_global, cur_p) {
        return;
    }
    let cp = win_child_proto(scope, top_global, win, cur_p);
    let _ = target.set_prototype(scope, cp.into());
}

/// Re-prototype a freshly born DOM wrapper `obj` whose DOM subtree root is
/// `root_el` (`_isIframeDocRoot = true`).
pub(crate) fn reproto_from_iframe_root(
    scope: &mut v8::PinScope<'_, '_>,
    root_el: Local<'_, v8::Object>,
    obj: Local<'_, v8::Object>,
) {
    let win = priv_get_obj(scope, root_el, PRIV_IFRAME_ROOT_WIN).or_else(|| {
        let w = prop_obj(scope, root_el, "_ownerDoc").and_then(|d| prop_obj(scope, d, "_win"))?;
        priv_set(scope, root_el, PRIV_IFRAME_ROOT_WIN, w.into());
        Some(w)
    });
    let Some(win) = win else {
        return;
    };
    let cur_g = scope.get_current_context().global(scope);
    let top_global =
        super::iframe_context::top_global_for_child_global(scope, cur_g).unwrap_or(cur_g);
    reproto_host_obj_to_iframe(scope, top_global, win, obj);
}

/// Bind `win` onto `doc`'s `_root`, stamp creation-realm IDs onto all initial
/// DOM nodes & attributes, and re-prototype any wrappers already minted in `doc`
/// before `_IframeWindow` construction finished (`_doctype`, `_root`, `_head`,
/// `_body`, and any wrapped descendants).
pub(crate) fn reproto_iframe_doc_initial_nodes(
    scope: &mut v8::PinScope<'_, '_>,
    top_global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
) {
    let rid = ensure_win_realm_id(scope, win);
    if rid != 0 {
        set_doc_realm_id(scope, doc, rid);
    }
    iframe_fast_set_doc_win(scope, doc, win, rid);
    if let Some(dt) = prop_obj(scope, doc, "_doctype") {
        if rid != 0
            && let Some(dt_nid) = crate::dom_wrapper::dom_node_nid(scope, dt).filter(|&n| n >= 0)
        {
            crate::dom_wrapper::record_node_creation_realm(scope, dt_nid, rid);
        }
        reproto_host_obj_to_iframe(scope, top_global, win, dt);
    }
    if let Some(root) = prop_obj(scope, doc, "_root") {
        priv_set(scope, root, PRIV_IFRAME_ROOT_WIN, win.into());
        reproto_host_obj_to_iframe(scope, top_global, win, root);
        if let Some(root_nid) = crate::dom_wrapper::dom_node_nid(scope, root) {
            iframe_fast_set_doc_root_nid(scope, doc, root_nid);
            if rid != 0 {
                crate::dom_wrapper::stamp_subtree_creation_realm(scope, root_nid, rid, true);
            }
            let live = crate::dom_wrapper::collect_live_subtree_wrappers(scope, root_nid);
            for w in live {
                reproto_host_obj_to_iframe(scope, top_global, win, w);
            }
        }
    }
    if let Some(head) = prop_obj(scope, doc, "_head") {
        reproto_host_obj_to_iframe(scope, top_global, win, head);
    }
    if let Some(body) = prop_obj(scope, doc, "_body") {
        reproto_host_obj_to_iframe(scope, top_global, win, body);
    }
}

/// Scrub framework/script prototype patches (such as Angular `zone.js` wrapping
/// `EventTarget.prototype.addEventListener` or defining `__zone_symbol__*`)
/// whose data value or getter/setter belongs to the dying iframe. Restores
/// `host_proto`'s canonical descriptor for overridden built-in keys and deletes
/// expando keys, breaking unbreakable `proto_map -> cp -> closure -> child_ctx`
/// GC cycles while preserving untouched host descriptors and primitive expandos.
struct ScrubCtx<'s> {
    obj_ctor: Local<'s, v8::Object>,
    define_prop: Option<Local<'s, v8::Function>>,
    top_ctx_opt: Option<Local<'s, v8::Context>>,
    k_ctor: Local<'s, v8::String>,
    k_value: Local<'s, v8::String>,
    k_get: Local<'s, v8::String>,
    k_set: Local<'s, v8::String>,
    pk_fn_realm_win: Local<'s, v8::Private>,
    pk_disposed: Local<'s, v8::Private>,
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn desc_val_retains_dying_iframe(
    scope: &mut v8::PinScope<'_, '_>,
    top_global: Local<'_, v8::Object>,
    sc: &ScrubCtx<'_>,
    fv: Local<'_, v8::Value>,
    win: Local<'_, v8::Object>,
    child_ctx_opt: Option<Local<'_, v8::Context>>,
    old_doc_opt: Option<Local<'_, v8::Object>>,
    rid: u32,
) -> bool {
    let Some(fv_obj) = as_obj(fv) else {
        return false;
    };
    if iframe_fast_is_clean_host_fn(scope, fv_obj) {
        return false;
    }
    if fv_obj.is_function() && !fv_obj.is_proxy() {
        let cctx = fv_obj.get_creation_context(scope);
        if child_ctx_opt.is_some_and(|cc| cctx.is_some_and(|c| c == cc)) {
            return true;
        }
        if sc
            .top_ctx_opt
            .is_some_and(|tcx| cctx.is_some_and(|c| c == tcx))
        {
            let Some(rw_obj) = fv_obj
                .get_private(scope, sc.pk_fn_realm_win)
                .filter(|v| !v.is_undefined())
                .and_then(as_obj)
            else {
                iframe_fast_record_clean_host_fn(scope, fv_obj);
                return false;
            };
            return rw_obj.strict_equals(win.into())
                || rw_obj
                    .get_private(scope, sc.pk_disposed)
                    .is_some_and(|v| !v.is_undefined() && v.boolean_value(scope));
        }
    }
    super::iframe_cleanup::is_val_from_iframe(scope, top_global, fv, Some(win), child_ctx_opt)
        || old_doc_opt.is_some_and(|d| fv_obj.strict_equals(d.into()))
        || (rid != 0
            && crate::dom_wrapper::dom_node_nid(scope, fv_obj)
                .filter(|&n| n >= 0)
                .is_some_and(|nid| crate::dom_wrapper::node_creation_realm(scope, nid) == rid))
}

#[allow(clippy::too_many_arguments)]
fn scrub_child_proto_iframe_props(
    scope: &mut v8::PinScope<'_, '_>,
    top_global: Local<'_, v8::Object>,
    sc: &ScrubCtx<'_>,
    cp: Local<'_, v8::Object>,
    host_proto_opt: Option<Local<'_, v8::Object>>,
    win: Local<'_, v8::Object>,
    child_ctx_opt: Option<Local<'_, v8::Context>>,
    old_doc_opt: Option<Local<'_, v8::Object>>,
    rid: u32,
) {
    let Some(keys) = cp.get_own_property_names(
        scope,
        v8::GetPropertyNamesArgs {
            property_filter: v8::PropertyFilter::ALL_PROPERTIES,
            ..Default::default()
        },
    ) else {
        return;
    };
    let n = keys.length();
    if n == 0 {
        return;
    }
    let check = |tc: &mut v8::PinScope<'_, '_>, v: Local<'_, v8::Value>| -> bool {
        v.is_object()
            && desc_val_retains_dying_iframe(
                tc,
                top_global,
                sc,
                v,
                win,
                child_ctx_opt,
                old_doc_opt,
                rid,
            )
    };
    v8::tc_scope!(let tc, scope);
    for idx in 0..n {
        let Some(k) = keys.get_index(tc, idx) else {
            continue;
        };
        if k.strict_equals(sc.k_ctor.into()) {
            continue;
        }
        let Ok(k_name) = Local::<v8::Name>::try_from(k) else {
            continue;
        };
        let desc_opt = cp.get_own_property_descriptor(tc, k_name).and_then(as_obj);
        if tc.has_caught() {
            crate::webidl::core::v8_util::tc_reset_safe!(tc);
            continue;
        }
        let Some(desc) = desc_opt else {
            continue;
        };
        // Accessor descriptors ({get, set}) dominate WebIDL prototypes; check
        // `get` first so accessors skip `value` (avoiding prototype-chain
        // LookupIterator misses) and data descriptors skip `set`.
        let retains = if let Some(gv) = desc.get(tc, sc.k_get.into())
            && !gv.is_undefined()
        {
            check(tc, gv)
                || desc
                    .get(tc, sc.k_set.into())
                    .is_some_and(|sv| check(tc, sv))
        } else if let Some(vv) = desc.get(tc, sc.k_value.into())
            && !vv.is_undefined()
        {
            check(tc, vv)
        } else {
            desc.get(tc, sc.k_set.into())
                .is_some_and(|sv| check(tc, sv))
        };
        if tc.has_caught() {
            crate::webidl::core::v8_util::tc_reset_safe!(tc);
        }
        if !retains {
            continue;
        }
        let host_desc_opt = host_proto_opt.and_then(|hp| {
            let d = hp.get_own_property_descriptor(tc, k_name).and_then(as_obj);
            if tc.has_caught() {
                crate::webidl::core::v8_util::tc_reset_safe!(tc);
                None
            } else {
                d
            }
        });
        if let (Some(hdesc), Some(def_fn)) = (host_desc_opt, sc.define_prop) {
            let _ = def_fn.call(tc, sc.obj_ctor.into(), &[cp.into(), k, hdesc.into()]);
        } else {
            let _ = cp.delete(tc, k);
        }
        if tc.has_caught() {
            crate::webidl::core::v8_util::tc_reset_safe!(tc);
        }
    }
}

/// Sever `child_ctx` and `win` retention from an unloaded `_IframeWindow`'s
/// child prototype mirror table while keeping intermediate `cp -> cp_super`
/// links and tagged `win`-free constructors intact. The `proto_map` itself is
/// detached from `win` and managed refcounted in `CreationRealmRegistry` so
/// never-wrapped nodes adopted after frame removal keep their creation-realm
/// prototype chain until freed by GC.
pub(crate) fn clear_child_proto_map(scope: &mut v8::PinScope<'_, '_>, win: Local<'_, v8::Object>) {
    let cur_g = scope.get_current_context().global(scope);
    let top_global =
        super::iframe_context::top_global_for_child_global(scope, cur_g).unwrap_or(cur_g);
    if !cur_g.strict_equals(top_global.into())
        && let Some(top_ctx) = top_global.get_creation_context(scope)
    {
        let top_scope = &mut v8::ContextScope::new(scope, top_ctx);
        clear_child_proto_map_in_top(top_scope, top_global, win);
        return;
    }
    clear_child_proto_map_in_top(scope, top_global, win);
}

fn clear_child_proto_map_in_top(
    scope: &mut v8::PinScope<'_, '_>,
    top_global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
) {
    let rid = win_realm_id(scope, win);
    let map_opt = iframe_fast_proto_map_for_win(scope, win)
        .or_else(|| priv_get(scope, win, PRIV_CHILD_PROTO_MAP).and_then(as_map));
    let nl: Local<v8::Value> = v8::null(scope).into();
    if let Some(map) = map_opt
        && map.size() > 0
    {
        let obj_ctor = prop_obj(scope, top_global, "Object");
        let top_obj_proto = obj_ctor.and_then(|c| get_prop(scope, c, "prototype"));
        let top_err_proto =
            prop_obj(scope, top_global, "Error").and_then(|c| get_prop(scope, c, "prototype"));
        let child_ctx_opt = super::iframe_context::existing_child_context_for_win(scope, win);
        let old_doc_opt = prop_obj(scope, win, "document");
        let ck = istr(scope, b"constructor");
        let scrub_ctx = obj_ctor.map(|oc| ScrubCtx {
            obj_ctor: oc,
            define_prop: prop_fn(scope, oc, "defineProperty"),
            top_ctx_opt: top_global.get_creation_context(scope),
            k_ctor: ck,
            k_value: istr(scope, b"value"),
            k_get: istr(scope, b"get"),
            k_set: istr(scope, b"set"),
            pk_fn_realm_win: priv_key_bytes(scope, super::iframe_win_native::PRIV_FN_REALM_WIN),
            pk_disposed: priv_key_bytes(scope, super::iframe_context::PRIV_IFRAME_DISPOSED),
        });
        let kv = map.as_array(scope);
        v8::tc_scope!(let tc, scope);
        let mut i = 0u32;
        while i + 1 < kv.length() {
            let host_v = kv.get_index(tc, i);
            let cp_opt = idx_obj(tc, kv, i + 1);
            i += 2;
            let Some(cp) = cp_opt else {
                continue;
            };
            let host_proto_opt = host_v.and_then(as_obj);
            if let Some(cur_p) = cp.get_prototype(tc)
                && !cur_p.is_null_or_undefined()
                && !top_obj_proto.is_some_and(|op| cur_p.strict_equals(op))
                && !top_err_proto.is_some_and(|ep| cur_p.strict_equals(ep))
            {
                let parent_in_map = host_proto_of(tc, cur_p)
                    .and_then(|hp| map.get(tc, hp.into()))
                    .is_some_and(|mapped| mapped.strict_equals(cur_p));
                if !parent_in_map {
                    let is_err_root = host_proto_opt
                        .and_then(|ho| ho.get_prototype(tc))
                        .is_some_and(|hp| top_err_proto.is_some_and(|ep| hp.strict_equals(ep)));
                    let target_proto = if is_err_root {
                        top_err_proto.or(top_obj_proto).unwrap_or(nl)
                    } else {
                        top_obj_proto.unwrap_or(nl)
                    };
                    if !cur_p.strict_equals(target_proto) {
                        let _ = cp.set_prototype(tc, target_proto);
                        if tc.has_caught() {
                            crate::webidl::core::v8_util::tc_reset_safe!(tc);
                        }
                    }
                }
            }
            let has_wf_marker = iframe_fast_has_win_free_ctor_proto(tc, cp).unwrap_or_else(|| {
                priv_get(tc, cp, PRIV_PROTO_HAS_WIN_FREE_CTOR).is_some_and(|v| v.boolean_value(tc))
            });
            let keep_ctor = has_wf_marker && {
                let ok = cp
                    .get(tc, ck.into())
                    .and_then(as_obj)
                    .is_some_and(|co| priv_get(tc, co, PRIV_WIN_FREE_CTOR).is_some());
                if tc.has_caught() {
                    crate::webidl::core::v8_util::tc_reset_safe!(tc);
                    false
                } else {
                    ok
                }
            };
            if !keep_ctor {
                let _ = cp.delete(tc, ck.into());
                if tc.has_caught() {
                    crate::webidl::core::v8_util::tc_reset_safe!(tc);
                }
            }
            if let Some(ref sc) = scrub_ctx {
                scrub_child_proto_iframe_props(
                    tc,
                    top_global,
                    sc,
                    cp,
                    host_proto_opt,
                    win,
                    child_ctx_opt,
                    old_doc_opt,
                    rid,
                );
            }
        }
    }
    if let Some(packs) = priv_get_arr(scope, win, PRIV_CHILD_PROTO_PACKS) {
        for i in 0..packs.length() {
            if let Some(pack) = idx_arr(scope, packs, i) {
                let _ = pack.set_index(scope, 0, nl);
                let _ = pack.set_index(scope, 1, nl);
                let _ = pack.set_index(scope, 2, nl);
                let _ = pack.set_index(scope, 3, nl);
            }
        }
        let ppk = priv_key_bytes(scope, PRIV_CHILD_PROTO_PACKS);
        let _ = win.delete_private(scope, ppk);
    }
    if map_opt.is_some() {
        let pk = priv_key_bytes(scope, PRIV_CHILD_PROTO_MAP);
        let _ = win.delete_private(scope, pk);
    }
    if rid != 0 {
        iframe_fast_mark_realm_disposed(scope, rid);
        crate::dom_wrapper::mark_creation_realm_disposed(scope, rid);
    }
}

/// Demote an unloaded `_IframeDocument`'s orphan DOM subtree root so its
/// wrappers drop from strong `v8::Global` roots to weak handles and become
/// eligible for V8 GC + `DomTree::free_subtree`, and remove any per-iframe
/// `ext_sheets` metadata (`\0iframe_base:{nid}`, `\0adopted_iframe:{nid}`).
pub(crate) fn cleanup_unloaded_iframe_doc(
    scope: &mut v8::PinScope<'_, '_>,
    old_doc: Local<'_, v8::Object>,
) {
    let cur_g = scope.get_current_context().global(scope);
    let top_global =
        super::iframe_context::top_global_for_child_global(scope, cur_g).unwrap_or(cur_g);
    let nl: Local<v8::Value> = v8::null(scope).into();
    let old_root_opt = prop_obj(scope, old_doc, "_root");
    let win_opt = iframe_fast_doc_win(scope, old_doc)
        .or_else(|| prop_obj(scope, old_doc, "_win"))
        .or_else(|| old_root_opt.and_then(|r| priv_get_obj(scope, r, PRIV_IFRAME_ROOT_WIN)));
    let doc_rid = win_opt
        .map(|w| win_realm_id(scope, w))
        .filter(|&r| r != 0)
        .unwrap_or_else(|| doc_realm_id(scope, old_doc));
    iframe_fast_mark_doc_unloaded(scope, old_doc);
    for slot in [
        b"diting#g:focused" as &[u8],
        b"diting#g:tiFocused",
        b"diting#g:clickTarget",
        b"diting#g:spaceActiveEl",
        b"diting#g:nextSpvTarget",
    ] {
        if let Some(el) = priv_get_obj(scope, top_global, slot) {
            let matches_doc = prop_obj(scope, el, "_ownerDoc")
                .or_else(|| prop_obj(scope, el, "ownerDocument"))
                .is_some_and(|d| d.strict_equals(old_doc.into()));
            let matches_rid = doc_rid != 0
                && crate::dom_wrapper::dom_node_nid(scope, el)
                    .filter(|&n| n >= 0)
                    .is_some_and(|n| crate::dom_wrapper::node_creation_realm(scope, n) == doc_rid);
            if matches_doc || matches_rid {
                priv_set(scope, top_global, slot, nl);
            }
        }
    }
    if let Some(w) = win_opt
        && let Some(inc) = priv_get_obj(scope, top_global, b"diting#g:incumbentWindow")
    {
        let unwrapped = super::iframe_context::unwrap_iframe_win(scope, inc);
        let matches_proxy = super::iframe_nav::frame_el_of_win(scope, w)
            .and_then(|fe| {
                priv_get_obj(scope, fe, b"diting#iframeWinProxy")
                    .or_else(|| prop_obj(scope, fe, "_iframeWinProxy"))
            })
            .is_some_and(|p| p.strict_equals(inc.into()));
        if inc.strict_equals(w.into()) || unwrapped.strict_equals(w.into()) || matches_proxy {
            priv_set(scope, top_global, b"diting#g:incumbentWindow", nl);
        }
    }
    crate::webidl::dom::events_handlers::release_pointer_capture_for_doc(
        scope, top_global, old_doc,
    );
    let disposed_nodes = super::iframe_cleanup::cleanup_iframe_runtime(
        scope,
        top_global,
        win_opt,
        Some(old_doc),
        old_root_opt,
    );
    if disposed_nodes > 0 {
        super::iframe_context::note_disposed_iframe_dom_nodes(scope, disposed_nodes);
    }
    if let Some(inert_doc) = prop_obj(scope, old_doc, "_inertTemplateDoc")
        && let Some(inid) = crate::dom_wrapper::dom_node_nid(scope, inert_doc)
        && inid >= 0
    {
        crate::dom_wrapper::wrapper_demote_nids(scope, &[inid]);
    }
    let Some(old_root) = old_root_opt else {
        return;
    };
    crate::dom_wrapper::set_iframe_doc_root_flag(scope, old_root, false);
    let pk = priv_key_bytes(scope, PRIV_IFRAME_ROOT_WIN);
    let _ = old_root.delete_private(scope, pk);
    if let Some(rnid) = crate::dom_wrapper::dom_node_nid(scope, old_root)
        && rnid >= 0
    {
        let _ = crate::dom_direct::with_dom_tree_ref(scope, |dom| {
            dom.0
                .invalidate_iframe_subtree_caches(diting_dom::NodeId::new(rnid as u32));
        });
        crate::document::ext_sheet_put(scope, &format!("\u{0}iframe_base:{rnid}"), "");
        crate::document::ext_sheet_put(scope, &format!("\u{0}adopted_iframe:{rnid}"), "");
        let _ = crate::layout_host::with_layout_host_ref(scope, |h| {
            h.purge_iframe_layout_caches(rnid);
        });
        crate::dom_wrapper::prune_dead_doc_root_nids_and_drain(scope, rnid);
    }
}
