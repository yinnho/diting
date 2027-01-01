//! Specialized zero-`args.data()` `Node.prototype` element-fast-path getters
//! backing both megamorphic/unoptimized calls and the slow paths of V8 158
//! Fast API bindings (`FAST_NODE_TYPE_GET`, `FAST_NODE_IS_CONNECTED_GET`).

use v8::{Local, ReturnValue};

use super::RawCb;
use super::hotpath::{
    exec_node_getter_fast, node_parent_node_get_elem_fast, node_rel_get_impl_nid, v8_text_str,
};

use crate::webidl::dom::dom_patches_api::nodelevel::nl_resolve_entry_slow;

#[inline(never)]
fn nl_resolve_entry_val<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<'_, v8::Object>,
    data_v: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    use crate::webidl::core::v8_util::{as_arr, as_map};
    use crate::webidl::finalize::finalize_window::read_patch_slot;
    let data = if !data_v.is_int32() {
        as_arr(Local::new(scope, data_v))
    } else if let Some(idx) = data_v.int32_value(scope).map(|i| i & 0xF_FFFF) {
        let sv = v8::Integer::new(scope, idx);
        read_patch_slot(scope, sv.into()).and_then(as_arr)
    } else {
        None
    }?;
    let target = if this.is_proxy() {
        match crate::webidl::core::dispatch::unwrap_platform_proxy(scope, this) {
            Some(t) => t,
            None => return data.get_index(scope, 0),
        }
    } else {
        Local::new(scope, this)
    };
    match target.get_prototype(scope) {
        Some(proto) if proto.is_object() => {
            let fast_cache = data.get_index(scope, 2).and_then(as_map)?;
            if let Some(hit) = fast_cache.get(scope, proto)
                && !hit.is_undefined()
            {
                return Some(hit);
            }
            nl_resolve_entry_slow(scope, data, fast_cache, proto)
        }
        _ => data.get_index(scope, 0),
    }
}

#[inline(never)]
fn nl_resolve_and_call_getter(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    data_v: Local<'_, v8::Value>,
    rv: &mut ReturnValue<v8::Value>,
) {
    if let Some(host_fn) = crate::webidl::core::v8_util::as_fn(data_v) {
        if let Some(res) = host_fn.call(scope, this.into(), &[]) {
            rv.set(res);
        }
        return;
    }
    let Some(entry) = nl_resolve_entry_val(scope, this, data_v) else {
        return;
    };
    if entry.is_int32() {
        if let Some(tag) = entry.int32_value(scope) {
            let global = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
            exec_node_getter_fast(scope, global, this, tag, rv);
        }
        return;
    }
    if let Some(gf) = crate::webidl::core::v8_util::as_fn(entry)
        && let Some(res) = gf.call(scope, this.into(), &[])
    {
        rv.set(res);
    }
}

// V8 158 pure-native Fast API bindings (`FAST_NODE_TYPE_GET`,
// `FAST_NODE_IS_CONNECTED_GET`) are registered in `dom_fast_api_extra.rs` and
// wired in `nodelevel.rs` / `domcore_node.rs`. The callbacks below handle
// megamorphic ICs (e.g. jQuery `elem.nodeType` across >4 element Maps) and
// unoptimized calls; pure internal-field fast returns bypass both
// `CallbackScope::init` and `guard_ffi_fn` (`catch_unwind` / TLS lookup).

pub(crate) fn nodelevel_fast_external_refs() -> [RawCb; 10] {
    [
        cb_nl_node_type_get,
        cb_nl_first_child_get,
        cb_nl_last_child_get,
        cb_nl_next_sibling_get,
        cb_nl_prev_sibling_get,
        cb_nl_parent_node_get,
        cb_nl_child_nodes_get,
        cb_nl_is_connected_get,
        cb_nl_text_content_get,
        cb_nl_node_value_get,
    ]
}

use crate::webidl::core::v8_util::{webidl_cb, webidl_fast_cb};

/// Zero-`CallbackScope`, zero-TLS fast-null check for `Node.prototype` relational
/// getters (`mode`: 0=firstChild, 1=lastChild, 2=nextSibling, 3=prevSibling, 4=parentNode).
#[inline]
pub(crate) fn try_nl_rel_null_zero_tls_nid(
    iso: &v8::Isolate,
    nid: i32,
    b: i32,
    mode: i32,
    rv: &mut ReturnValue<'_, v8::Value>,
) -> bool {
    let is_tc =
        (b & (crate::dom_wrapper::DOM_BRAND_TEXT | crate::dom_wrapper::DOM_BRAND_COMMENT)) != 0;
    let is_frag = (b & crate::dom_wrapper::DOM_BRAND_FRAGMENT) != 0
        && (b & crate::dom_wrapper::DOM_BRAND_SHADOW_ROOT) == 0;
    let is_elem = (b & crate::dom_wrapper::DOM_BRAND_ELEMENT) != 0;
    if is_tc && (mode == 0 || mode == 1) {
        rv.set_null();
        return true;
    }
    if is_frag && (mode == 2 || mode == 3 || mode == 4) {
        rv.set_null();
        return true;
    }
    if !(is_elem || is_tc || (is_frag && (mode == 0 || mode == 1))) || nid < 0 {
        return false;
    }
    let Some(fp) = crate::dom_wrapper::fast_ptrs_from_iso(iso) else {
        return false;
    };
    let rp = fp.realm_state.get();
    if rp.is_null() {
        return false;
    }
    // SAFETY: `fp.alive && fp.active` guarantees `WebidlRealmState` is live.
    let st = unsafe { &*rp };
    let Ok(dom_g) = st.dom_tree.try_borrow() else {
        return false;
    };
    let Some(dom) = dom_g.as_ref() else {
        return false;
    };
    let view = dom.read_view();
    let Some(node) = view.get(diting_dom::NodeId::new(nid as u32)) else {
        return false;
    };
    let is_null = match mode {
        0 => node.first_child.is_none(),
        1 => node.last_child.is_none(),
        2 => node.next_sibling.is_none(),
        3 => {
            node.prev_sibling.is_none()
                && (!is_elem || fp.foreign_doc_state.get() == 0 || {
                    let w = fp.wrappers.get();
                    !w.is_null() && !unsafe { &*w }.borrow().is_doc_root_nid(nid)
                })
        }
        4 => {
            node.parent.is_none()
                && (fp.foreign_doc_state.get() == 0 || {
                    let w = fp.wrappers.get();
                    !w.is_null() && !unsafe { &*w }.borrow().is_doc_root_nid(nid)
                })
        }
        _ => false,
    };
    if is_null {
        rv.set_null();
        return true;
    }
    false
}

#[inline]
fn try_nl_rel_null_zero_tls(
    iso: &v8::Isolate,
    args: &v8::FunctionCallbackArguments<'_>,
    rv: &mut ReturnValue<'_, v8::Value>,
    mode: i32,
) -> bool {
    // fast-path: non-packed / proxy / non-null receivers fall back to `cb_nl_rel_fast` slow path.
    let Some((nid, b)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(args.this()) else {
        return false;
    };
    try_nl_rel_null_zero_tls_nid(iso, nid, b, mode, rv)
}

#[inline]
pub(crate) fn try_nl_text_empty_zero_tls_nid(
    iso: &v8::Isolate,
    nid: i32,
    b: i32,
    rv: &mut ReturnValue<'_, v8::Value>,
) -> bool {
    let is_elem = (b & crate::dom_wrapper::DOM_BRAND_ELEMENT) != 0;
    let is_tc = (b & (crate::dom_wrapper::DOM_BRAND_TEXT | crate::dom_wrapper::DOM_BRAND_COMMENT))
        != 0
        && (b & crate::dom_wrapper::DOM_BRAND_CDATA) == 0;
    if !(is_elem || is_tc) || nid < 0 {
        return false;
    }
    let Some(fp) = crate::dom_wrapper::fast_ptrs_from_iso(iso) else {
        return false;
    };
    let rp = fp.realm_state.get();
    if rp.is_null() {
        return false;
    }
    // SAFETY: `fp.alive && fp.active` guarantees `WebidlRealmState` is live.
    let st = unsafe { &*rp };
    let Ok(dom_g) = st.dom_tree.try_borrow() else {
        return false;
    };
    let Some(dom) = dom_g.as_ref() else {
        return false;
    };
    let view = dom.read_view();
    let Some(node) = view.get(diting_dom::NodeId::new(nid as u32)) else {
        return false;
    };
    let is_empty = if is_elem {
        node.first_child.is_none()
    } else {
        matches!(
            &node.data,
            diting_dom::NodeData::Text { contents } | diting_dom::NodeData::Comment { contents }
                if contents.is_empty()
        )
    };
    if is_empty {
        rv.set_empty_string();
        return true;
    }
    false
}

#[cold]
#[inline(never)]
fn cb_nl_resolve_slow(info: *const v8::FunctionCallbackInfo) {
    // SAFETY: V8 invokes `FunctionCallback` entries with a valid, non-null
    // `FunctionCallbackInfo` for the duration of the call.
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = v8::FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = v8::ReturnValue::<v8::Value>::from_function_callback_info(info);
    // SAFETY: `info` is the active V8 `FunctionCallbackInfo` on this isolate thread.
    v8::callback_scope!(unsafe cb_scope, info);
    let scope: &mut v8::PinScope<'_, '_> = &mut *cb_scope;
    nl_resolve_and_call_getter(scope, args.this(), args.data(), &mut rv);
}

/// Zero-`CallbackScope`, zero-`catch_unwind` fast path for megamorphic
/// `Node.prototype.nodeType` reads: checks the packed 3-field DOM brand
/// directly and returns immediately without touching TLS or HandleScope.
pub(crate) unsafe extern "C" fn cb_nl_node_type_get(info: *const v8::FunctionCallbackInfo) {
    // SAFETY: V8 passes a valid non-null `FunctionCallbackInfo`; the fast path
    // performs only non-panicking internal-field bit checks and `rv.set_int32`.
    let info_ref = unsafe { &*info };
    let parts = info_ref.get_parts();
    let args = v8::FunctionCallbackArguments::from_function_callback_info_parts(info_ref, &parts);
    if let Some(b) = crate::dom_wrapper::dom_node_brand_fast(args.this()) {
        let nt = crate::dom_wrapper::dom_brand_to_node_type(b);
        if nt != 0 {
            let mut rv = v8::ReturnValue::<v8::Value>::from_function_callback_info(info_ref);
            rv.set_int32(nt);
            return;
        }
    }
    diting_runtime::op_reg::guard_ffi_fn(info, cb_nl_resolve_slow);
}

#[inline]
fn cb_nl_rel_fast(
    scope: &mut v8::PinScope<'_, '_>,
    args: &v8::FunctionCallbackArguments<'_>,
    rv: &mut ReturnValue<'_, v8::Value>,
    mode: i32,
) {
    let this = args.this();
    if let Some((nid, b)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(this) {
        if (b & crate::dom_wrapper::DOM_BRAND_ELEMENT) != 0
            || ((b & crate::dom_wrapper::DOM_BRAND_FRAGMENT) != 0
                && (b & crate::dom_wrapper::DOM_BRAND_SHADOW_ROOT) == 0)
        {
            node_rel_get_impl_nid(scope, nid, mode, rv);
            return;
        }
        if (b & (crate::dom_wrapper::DOM_BRAND_TEXT | crate::dom_wrapper::DOM_BRAND_COMMENT)) != 0 {
            // Text, Comment, and CDATASection nodes never have children.
            if mode == 0 || mode == 1 {
                rv.set_null();
            } else {
                node_rel_get_impl_nid(scope, nid, mode, rv);
            }
            return;
        }
    }
    nl_resolve_and_call_getter(scope, this, args.data(), rv);
}

webidl_fast_cb!(pub(crate) fn cb_nl_first_child_get(
    fast(iso, args, mut rv) {
        try_nl_rel_null_zero_tls(iso, &args, &mut rv, 0)
    }
    slow(scope, args, mut rv) {
        cb_nl_rel_fast(scope, &args, &mut rv, 0);
    }
));

webidl_fast_cb!(pub(crate) fn cb_nl_last_child_get(
    fast(iso, args, mut rv) {
        try_nl_rel_null_zero_tls(iso, &args, &mut rv, 1)
    }
    slow(scope, args, mut rv) {
        cb_nl_rel_fast(scope, &args, &mut rv, 1);
    }
));

webidl_fast_cb!(pub(crate) fn cb_nl_next_sibling_get(
    fast(iso, args, mut rv) {
        try_nl_rel_null_zero_tls(iso, &args, &mut rv, 2)
    }
    slow(scope, args, mut rv) {
        let this = args.this();
        if let Some((nid, b)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(this) {
            if (b
                & (crate::dom_wrapper::DOM_BRAND_ELEMENT
                    | crate::dom_wrapper::DOM_BRAND_TEXT
                    | crate::dom_wrapper::DOM_BRAND_COMMENT))
                != 0
            {
                node_rel_get_impl_nid(scope, nid, 2, &mut rv);
                return;
            }
            if (b & crate::dom_wrapper::DOM_BRAND_FRAGMENT) != 0
                && (b & crate::dom_wrapper::DOM_BRAND_SHADOW_ROOT) == 0
            {
                rv.set_null();
                return;
            }
        }
        nl_resolve_and_call_getter(scope, this, args.data(), &mut rv);
    }
));

webidl_fast_cb!(pub(crate) fn cb_nl_prev_sibling_get(
    fast(iso, args, mut rv) {
        try_nl_rel_null_zero_tls(iso, &args, &mut rv, 3)
    }
    slow(scope, args, mut rv) {
        let this = args.this();
        if let Some((nid, b)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(this) {
            if (b & (crate::dom_wrapper::DOM_BRAND_TEXT | crate::dom_wrapper::DOM_BRAND_COMMENT))
                != 0
            {
                node_rel_get_impl_nid(scope, nid, 3, &mut rv);
                return;
            }
            if (b & crate::dom_wrapper::DOM_BRAND_FRAGMENT) != 0
                && (b & crate::dom_wrapper::DOM_BRAND_SHADOW_ROOT) == 0
            {
                rv.set_null();
                return;
            }
            if (b & crate::dom_wrapper::DOM_BRAND_ELEMENT) != 0 {
                let is_doc_root = if let Some(fp) = crate::dom_wrapper::fast_ptrs_from_iso(scope) {
                    fp.foreign_doc_state.get() != 0 && {
                        let w = fp.wrappers.get();
                        !w.is_null() && unsafe { &*w }.borrow().is_doc_root_nid(nid)
                    }
                } else {
                    !matches!(
                        crate::dom_wrapper::cached_realm_doc_flags(scope),
                        Some((0, _))
                    ) && crate::dom_wrapper::is_doc_root_nid(scope, nid)
                };
                if !is_doc_root {
                    node_rel_get_impl_nid(scope, nid, 3, &mut rv);
                    return;
                }
            }
        }
        if !matches!(
            crate::dom_wrapper::cached_realm_doc_flags(scope),
            Some((0, _))
        ) {
            super::hotpath::node_rel_get_impl_lazy(scope, this, 3, &mut rv);
            return;
        }
        nl_resolve_and_call_getter(scope, this, args.data(), &mut rv);
    }
));

webidl_fast_cb!(pub(crate) fn cb_nl_parent_node_get(
    fast(iso, args, mut rv) {
        try_nl_rel_null_zero_tls(iso, &args, &mut rv, 4)
    }
    slow(scope, args, mut rv) {
        let this = args.this();
        if let Some((nid, b)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(this) {
            if (b
                & (crate::dom_wrapper::DOM_BRAND_ELEMENT
                    | crate::dom_wrapper::DOM_BRAND_TEXT
                    | crate::dom_wrapper::DOM_BRAND_COMMENT))
                != 0
            {
                node_parent_node_get_elem_fast(scope, this, nid, &mut rv);
                return;
            }
            if (b & crate::dom_wrapper::DOM_BRAND_FRAGMENT) != 0
                && (b & crate::dom_wrapper::DOM_BRAND_SHADOW_ROOT) == 0
            {
                rv.set_null();
                return;
            }
        }
        nl_resolve_and_call_getter(scope, this, args.data(), &mut rv);
    }
));

webidl_cb!(pub(crate) fn cb_nl_child_nodes_get(scope, args, mut rv) {
    let this = args.this();
    if let Some((nid, b)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(this)
        && ((b & crate::dom_wrapper::DOM_BRAND_ELEMENT) != 0
            || ((b & crate::dom_wrapper::DOM_BRAND_FRAGMENT) != 0
                && (b & crate::dom_wrapper::DOM_BRAND_SHADOW_ROOT) == 0))
        && let Some(nl) =
            crate::webidl::dom::live_collections::get_or_create_child_nodes_packed3(scope, this, nid)
    {
        rv.set(nl);
        return;
    }
    nl_resolve_and_call_getter(scope, this, args.data(), &mut rv);
});

#[inline]
pub(crate) fn try_is_connected_iso_fast(iso: &v8::Isolate, nid: i32) -> Option<bool> {
    let fp = crate::dom_wrapper::fast_ptrs_from_iso(iso)?;
    let rp = fp.realm_state.get();
    if rp.is_null() {
        return None;
    }
    // SAFETY: `fp.alive` guarantees `WebidlRealmState` is live on this isolate.
    let st = unsafe { &*rp };
    let dom_g = st.dom_tree.try_borrow().ok()?;
    let dom = dom_g.as_ref()?;
    if fp.foreign_doc_state.get() == 0 {
        let h = crate::dom_direct::DirectDom(dom);
        if h.is_connected(nid) {
            return Some(true);
        }
        return (h.parent_node(nid) < 0).then_some(false);
    }
    let (top_nid, top_needs_js) = {
        let view = dom.read_view();
        let doc_nid = view.document().raw() as i32;
        let has_shadow = view.has_shadow_roots();
        let mut cur = diting_dom::NodeId::new(nid as u32);
        let mut top_needs_js = false;
        for _ in 0..256 {
            let raw = cur.raw() as i32;
            if raw == doc_nid {
                return Some(true);
            }
            let Some(node) = view.get(cur) else {
                return Some(false);
            };
            if matches!(node.data, diting_dom::NodeData::Document) {
                return Some(true);
            }
            if let Some(p) = node.parent {
                cur = p;
                continue;
            }
            if has_shadow && let Some(host) = view.shadow_host(cur) {
                cur = host;
                continue;
            }
            top_needs_js = matches!(
                node.data,
                diting_dom::NodeData::DocumentFragment | diting_dom::NodeData::Doctype { .. }
            );
            break;
        }
        (cur.raw() as i32, top_needs_js)
    };
    let t = st.dom_wrappers.try_borrow().ok()?;
    if t.is_iframe_root(top_nid) {
        return Some(true);
    }
    if !top_needs_js && !t.is_doc_root_nid(top_nid) {
        return Some(false);
    }
    None
}

/// Zero-`CallbackScope`, zero-`OWNER`-TLS fast path for `Node.prototype.isConnected`:
/// returns `bool` directly via `parts.isolate` + `IsolateFastPtrs`.
pub(crate) unsafe extern "C" fn cb_nl_is_connected_get(info: *const v8::FunctionCallbackInfo) {
    // SAFETY: V8 invokes `FunctionCallback` entries with a valid non-null `info`.
    let info_ref = unsafe { &*info };
    let mut parts = info_ref.get_parts();
    let args = v8::FunctionCallbackArguments::from_function_callback_info_parts(info_ref, &parts);
    // fast-path: non-packed/proxy/ambiguous receivers fall back via `cb_nl_resolve_slow`.
    if let Some((nid, b)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(args.this())
        && (b
            & (crate::dom_wrapper::DOM_BRAND_ELEMENT
                | crate::dom_wrapper::DOM_BRAND_TEXT
                | crate::dom_wrapper::DOM_BRAND_COMMENT))
            != 0
        && nid >= 0
    {
        // SAFETY: `parts.isolate` is the active V8 isolate for this callback.
        let iso = unsafe { v8::Isolate::ref_from_raw_isolate_ptr_unchecked(&parts.isolate) };
        if let Some(res) = try_is_connected_iso_fast(iso, nid) {
            parts.return_value.set_bool(res);
            return;
        }
    }
    diting_runtime::op_reg::guard_ffi_fn(info, cb_nl_resolve_slow);
}

#[inline]
fn node_text_v8_zero_alloc<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    nid: i32,
    is_elem: bool,
) -> Option<Local<'s, v8::String>> {
    let realm_ptr = crate::dom_wrapper::fast_ptrs_from_iso(scope)?
        .realm_state
        .get();
    if realm_ptr.is_null() {
        return None;
    }
    // SAFETY: `fp.alive` guarantees `WebidlRealmState` is live on this isolate;
    // `DomTree` borrow is held strictly across `v8_text_str` (which never mutates DOM).
    let st = unsafe { &*realm_ptr };
    let dom_g = st.dom_tree.borrow();
    let dom = dom_g.as_ref()?;
    let view = dom.read_view();
    let node = view.get(diting_dom::NodeId::new(nid as u32))?;
    if !is_elem {
        return match &node.data {
            diting_dom::NodeData::Text { contents }
            | diting_dom::NodeData::Comment { contents } => Some(v8_text_str(scope, contents)),
            _ => None,
        };
    }
    let Some(fc) = node.first_child else {
        return Some(v8::String::empty(scope));
    };
    if node.last_child == Some(fc)
        && let Some(child) = view.get(fc)
        && let diting_dom::NodeData::Text { contents } = &child.data
    {
        return Some(v8_text_str(scope, contents));
    }
    None
}

webidl_fast_cb!(pub(crate) fn cb_nl_text_content_get(
    fast(iso, args, mut rv) {
        // fast-path: non-packed / proxy / non-empty receivers fall back to `cb_nl_text_content_get` slow path.
        if let Some((nid, b)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(args.this()) {
            return try_nl_text_empty_zero_tls_nid(iso, nid, b, &mut rv);
        }
        false
    }
    slow(scope, args, mut rv) {
        let this = args.this();
        if let Some((nid, b)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(this)
            && nid >= 0
        {
            let is_elem = (b & crate::dom_wrapper::DOM_BRAND_ELEMENT) != 0;
            let is_tc = (b
                & (crate::dom_wrapper::DOM_BRAND_TEXT | crate::dom_wrapper::DOM_BRAND_COMMENT))
                != 0
                && (b & crate::dom_wrapper::DOM_BRAND_CDATA) == 0;
            if (is_elem || is_tc)
                && let Some(v) = node_text_v8_zero_alloc(scope, nid, is_elem)
            {
                rv.set(v.into());
                return;
            }
            if (b
                & (crate::dom_wrapper::DOM_BRAND_ELEMENT
                    | crate::dom_wrapper::DOM_BRAND_TEXT
                    | crate::dom_wrapper::DOM_BRAND_COMMENT))
                != 0
                && let Some(s) =
                    crate::dom_wrapper::with_fast_dom_tree(scope, |h| h.text_content(nid))
            {
                rv.set(v8_text_str(scope, &s).into());
                return;
            }
        }
        nl_resolve_and_call_getter(scope, this, args.data(), &mut rv);
    }
));

pub(crate) unsafe extern "C" fn cb_nl_node_value_get(info: *const v8::FunctionCallbackInfo) {
    let info_ref = unsafe { &*info };
    let parts = info_ref.get_parts();
    let args = v8::FunctionCallbackArguments::from_function_callback_info_parts(info_ref, &parts);
    if let Some(b) = crate::dom_wrapper::dom_node_brand_fast(args.this())
        && (b
            & (crate::dom_wrapper::DOM_BRAND_ELEMENT
                | crate::dom_wrapper::DOM_BRAND_DOCUMENT
                | crate::dom_wrapper::DOM_BRAND_FRAGMENT
                | crate::dom_wrapper::DOM_BRAND_SHADOW_ROOT
                | crate::dom_wrapper::DOM_BRAND_DOCTYPE))
            != 0
    {
        let mut rv = v8::ReturnValue::<v8::Value>::from_function_callback_info(info_ref);
        rv.set_null();
        return;
    }
    fn inner(info: *const v8::FunctionCallbackInfo) {
        let info = unsafe { &*info };
        let parts = info.get_parts();
        let args = v8::FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
        let mut rv = v8::ReturnValue::<v8::Value>::from_function_callback_info(info);
        v8::callback_scope!(unsafe cb_scope, info);
        let scope: &mut v8::PinScope<'_, '_> = &mut *cb_scope;
        let this = args.this();
        if let Some((nid, b)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(this)
            && (b & (crate::dom_wrapper::DOM_BRAND_TEXT | crate::dom_wrapper::DOM_BRAND_COMMENT))
                != 0
            && (b & crate::dom_wrapper::DOM_BRAND_CDATA) == 0
            && nid >= 0
        {
            if let Some(v) = node_text_v8_zero_alloc(scope, nid, false) {
                rv.set(v.into());
                return;
            }
            if let Some(s) = crate::dom_wrapper::with_fast_dom_tree(scope, |h| h.text_content(nid))
            {
                rv.set(v8_text_str(scope, &s).into());
                return;
            }
        }
        nl_resolve_and_call_getter(scope, this, args.data(), &mut rv);
    }
    diting_runtime::op_reg::guard_ffi_fn(info, inner);
}

pub(crate) fn detach_iframe_doc_child(
    scope: &mut v8::PinScope<'_, '_>,
    doc: Local<'_, v8::Object>,
    child: Local<'_, v8::Object>,
) -> bool {
    let c_v: Local<v8::Value> = child.into();
    let nl: Local<v8::Value> = v8::null(scope).into();
    if crate::webidl::fetch::blob_form::get_prop(scope, doc, "_root")
        .is_some_and(|r| r.strict_equals(c_v))
    {
        crate::dom_wrapper::set_iframe_doc_root_flag(scope, child, false);
        crate::webidl::fetch::blob_form::set_prop(scope, child, "_ownerDoc", nl);
        crate::webidl::fetch::blob_form::set_prop(scope, doc, "_root", nl);
        crate::webidl::fetch::blob_form::set_prop(scope, doc, "_head", nl);
        crate::webidl::fetch::blob_form::set_prop(scope, doc, "_body", nl);
        return true;
    }
    if crate::webidl::fetch::blob_form::get_prop(scope, doc, "_doctype")
        .is_some_and(|d| d.strict_equals(c_v))
    {
        crate::webidl::fetch::blob_form::set_prop(scope, doc, "_doctype", nl);
        return true;
    }
    false
}
