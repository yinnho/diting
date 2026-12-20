//! Specialized zero-`args.data()` `Node.prototype` element-fast-path getters
//! and V8 152 Fast API (`build_fast`) bindings for `nodeType` and `isConnected`.

use v8::{Local, ReturnValue};

use super::hotpath::{
    exec_node_getter_fast, foreign_doc_state, node_parent_node_get_elem_fast,
    node_rel_get_impl_nid, v8_text_str, FOREIGN_DOC_NONE,
};
use super::{is_foreign_doc_connected_v2, nid_i32, nid_val, RawCb};

#[inline(never)]
fn nl_resolve_entry_slow<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    data: Local<'_, v8::Array>,
    fast_cache: Local<'_, v8::Map>,
    proto: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    use crate::webidl::core::v8_util::{as_map, as_obj};
    const NL_FAST_CACHE_CAP: usize = 256;
    let use_overflow = fast_cache.size() >= NL_FAST_CACHE_CAP;
    if use_overflow {
        if let (Some(po), Some(ks)) = (
            as_obj(proto),
            data.get_index(scope, 4)
                .and_then(|v| Local::<v8::String>::try_from(v).ok()),
        ) {
            let pk = v8::Private::for_api(scope, Some(ks));
            if let Some(hit) = po.get_private(scope, pk) {
                if !hit.is_undefined() {
                    return Some(hit);
                }
            }
        }
    }
    let base_entry = data.get_index(scope, 0)?;
    let table = as_map(data.get_index(scope, 1)?)?;
    let np = data.get_index(scope, 3)?;
    let mut found: Option<Local<v8::Value>> = None;
    let mut cur = Some(proto);
    while let Some(p) = cur {
        if p.is_null() || p.strict_equals(np) {
            break;
        }
        if let Some(entry) = table.get(scope, p) {
            if !entry.is_undefined() {
                found = Some(entry);
                break;
            }
        }
        let Some(po) = as_obj(p) else {
            break;
        };
        cur = po.get_prototype(scope);
    }
    let resolved = found.unwrap_or(base_entry);
    if use_overflow {
        if let (Some(po), Some(ks)) = (
            as_obj(proto),
            data.get_index(scope, 4)
                .and_then(|v| Local::<v8::String>::try_from(v).ok()),
        ) {
            let pk = v8::Private::for_api(scope, Some(ks));
            let _ = po.set_private(scope, pk, resolved);
        }
    } else {
        let _ = fast_cache.set(scope, proto, resolved);
    }
    Some(resolved)
}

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
            if let Some(hit) = fast_cache.get(scope, proto) {
                if !hit.is_undefined() {
                    return Some(hit);
                }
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
    let Some(entry) = nl_resolve_entry_val(scope, this, data_v) else {
        return;
    };
    if entry.is_int32() {
        if let Some(tag) = entry.int32_value(scope) {
            let global = scope.get_current_context().global(scope);
            exec_node_getter_fast(scope, global, this, tag, rv);
        }
        return;
    }
    if let Some(gf) = crate::webidl::core::v8_util::as_fn(entry) {
        if let Some(res) = gf.call(scope, this.into(), &[]) {
            rv.set(res);
        }
    }
}

use crate::webidl::finalize::finalize_window::{SyncCFunction, SyncCFunctionInfo};

pub(crate) fn nodelevel_fast_cfuncs() -> [&'static SyncCFunction; 2] {
    [&FAST_NL_NODE_TYPE_GET, &FAST_NL_IS_CONNECTED_GET]
}

#[inline(never)]
unsafe fn fast_nl_node_type_get_slow(
    recv: Local<v8::Object>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) -> i32 {
    let opts = unsafe { &*options };
    v8::callback_scope!(unsafe scope, opts);
    let Some(entry) = nl_resolve_entry_val(scope, recv, opts.data) else {
        return 0;
    };
    if entry.is_int32() {
        if let Some(brand) = crate::dom_wrapper::dom_node_brand(scope, recv) {
            let nt = crate::dom_wrapper::dom_brand_to_node_type(brand);
            if nt != 0 {
                return nt;
            }
        }
        return nid_i32(scope, recv)
            .and_then(|nid_i| crate::dom_direct::with_dom_tree_ref(scope, |h| h.node_type(nid_i)))
            .unwrap_or(0);
    }
    if let Some(gf) = crate::webidl::core::v8_util::as_fn(entry) {
        if let Some(res) = gf.call(scope, recv.into(), &[]) {
            return res.int32_value(scope).unwrap_or(0);
        }
    }
    0
}

unsafe extern "C" fn fast_nl_node_type_get(
    recv: Local<v8::Object>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) -> i32 {
    if let Some(b) = crate::dom_wrapper::dom_node_brand_fast(recv) {
        if (b & crate::dom_wrapper::DOM_BRAND_ELEMENT) != 0 {
            return 1;
        }
    }
    unsafe { fast_nl_node_type_get_slow(recv, options) }
}

static FAST_NL_NODE_TYPE_GET_INFO: SyncCFunctionInfo =
    SyncCFunctionInfo(v8::fast_api::CFunctionInfo::new(
        v8::fast_api::Type::Int32.as_info(),
        &[
            v8::fast_api::Type::V8Value.as_info(),
            v8::fast_api::Type::CallbackOptions.as_info(),
        ],
        v8::fast_api::Int64Representation::Number,
    ));

pub(crate) static FAST_NL_NODE_TYPE_GET: SyncCFunction = SyncCFunction::new(
    fast_nl_node_type_get as *const std::ffi::c_void,
    &FAST_NL_NODE_TYPE_GET_INFO,
);

#[inline(never)]
unsafe fn fast_nl_is_connected_get_slow(
    recv: Local<v8::Object>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) -> bool {
    let opts = unsafe { &*options };
    v8::callback_scope!(unsafe scope, opts);
    let Some(entry) = nl_resolve_entry_val(scope, recv, opts.data) else {
        return false;
    };
    if entry.is_int32() {
        let global = scope.get_current_context().global(scope);
        let nid = nid_val(scope, recv);
        if !nid.is_number() {
            return false;
        }
        if let Some(nid_i) = nid.int32_value(scope) {
            if let Some((connected, top_is_frag)) =
                crate::dom_direct::with_dom_tree_ref(scope, |h| {
                    if h.is_connected(nid_i) {
                        return (true, false);
                    }
                    let mut cur = nid_i;
                    let mut top_type = h.node_type(cur);
                    for _ in 0..256 {
                        if top_type == 9 {
                            return (true, false);
                        }
                        let next = h.parent_node(cur);
                        if next < 0 {
                            break;
                        }
                        cur = next;
                        top_type = h.node_type(cur);
                    }
                    (false, top_type == 11)
                })
            {
                return connected
                    || ((top_is_frag
                        || foreign_doc_state(scope, global) != Some(FOREIGN_DOC_NONE))
                        && is_foreign_doc_connected_v2(scope, global, recv));
            }
        }
        return foreign_doc_state(scope, global) != Some(FOREIGN_DOC_NONE)
            && is_foreign_doc_connected_v2(scope, global, recv);
    }
    if let Some(gf) = crate::webidl::core::v8_util::as_fn(entry) {
        if let Some(res) = gf.call(scope, recv.into(), &[]) {
            return res.boolean_value(scope);
        }
    }
    false
}

unsafe extern "C" fn fast_nl_is_connected_get(
    recv: Local<v8::Object>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) -> bool {
    if let Some((nid, b)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(recv) {
        if (b & crate::dom_wrapper::DOM_BRAND_ELEMENT) != 0 {
            let addr = unsafe { (&*options).isolate_unchecked() as *const v8::Isolate as usize };
            if crate::dom_wrapper::foreign_doc_state_by_addr(addr) == Some(0) {
                if let Some(res) = crate::dom_direct::with_dom_tree_by_addr(addr, |h| {
                    if h.is_connected(nid) {
                        Some(true)
                    } else if h.parent_node(nid) < 0 {
                        Some(false)
                    } else {
                        None
                    }
                })
                .flatten()
                {
                    return res;
                }
            }
        }
    }
    unsafe { fast_nl_is_connected_get_slow(recv, options) }
}

static FAST_NL_IS_CONNECTED_GET_INFO: SyncCFunctionInfo =
    SyncCFunctionInfo(v8::fast_api::CFunctionInfo::new(
        v8::fast_api::Type::Bool.as_info(),
        &[
            v8::fast_api::Type::V8Value.as_info(),
            v8::fast_api::Type::CallbackOptions.as_info(),
        ],
        v8::fast_api::Int64Representation::Number,
    ));

pub(crate) static FAST_NL_IS_CONNECTED_GET: SyncCFunction = SyncCFunction::new(
    fast_nl_is_connected_get as *const std::ffi::c_void,
    &FAST_NL_IS_CONNECTED_GET_INFO,
);

pub(crate) fn nodelevel_fast_external_refs() -> [RawCb; 9] {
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
    ]
}

pub(crate) unsafe extern "C" fn cb_nl_node_type_get(info: *const v8::FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = v8::FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let this = args.this();
    if let Some(b) = crate::dom_wrapper::dom_node_brand_fast(this) {
        if (b & crate::dom_wrapper::DOM_BRAND_ELEMENT) != 0 {
            let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
            rv.set_int32(1);
            return;
        }
    }
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    nl_resolve_and_call_getter(scope, this, args.data(), &mut rv);
}

#[inline]
unsafe fn cb_nl_rel_fast(info: *const v8::FunctionCallbackInfo, mode: i32) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = v8::FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    let this = args.this();
    if let Some((nid, b)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(this) {
        if (b & crate::dom_wrapper::DOM_BRAND_ELEMENT) != 0 {
            node_rel_get_impl_nid(scope, nid, mode, &mut rv);
            return;
        }
    }
    nl_resolve_and_call_getter(scope, this, args.data(), &mut rv);
}

pub(crate) unsafe extern "C" fn cb_nl_first_child_get(info: *const v8::FunctionCallbackInfo) {
    unsafe { cb_nl_rel_fast(info, 0) }
}

pub(crate) unsafe extern "C" fn cb_nl_last_child_get(info: *const v8::FunctionCallbackInfo) {
    unsafe { cb_nl_rel_fast(info, 1) }
}

pub(crate) unsafe extern "C" fn cb_nl_next_sibling_get(info: *const v8::FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = v8::FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    let this = args.this();
    if let Some((nid, b)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(this) {
        if (b & crate::dom_wrapper::DOM_BRAND_ELEMENT) != 0 {
            let addr = (&*scope as &v8::Isolate) as *const v8::Isolate as usize;
            let rn = crate::dom_direct::with_dom_tree_by_addr(addr, |h| h.next_sibling(nid))
                .or_else(|| crate::dom_direct::with_dom_tree_ref(scope, |h| h.next_sibling(nid)))
                .unwrap_or(-1);
            if rn < 0 {
                rv.set_null();
            } else if let Some(hit) = crate::dom_wrapper::wrapper_get_fast_by_addr(scope, addr, rn)
            {
                rv.set(hit.into());
            } else {
                let global = scope.get_current_context().global(scope);
                rv.set(crate::webidl::dom::dom_wrap_sel::wrap_nid_fast(
                    scope, global, rn,
                ));
            }
            return;
        }
    }
    nl_resolve_and_call_getter(scope, this, args.data(), &mut rv);
}

pub(crate) unsafe extern "C" fn cb_nl_prev_sibling_get(info: *const v8::FunctionCallbackInfo) {
    unsafe { cb_nl_rel_fast(info, 3) }
}

pub(crate) unsafe extern "C" fn cb_nl_parent_node_get(info: *const v8::FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = v8::FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    let this = args.this();
    if let Some((nid, b)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(this) {
        if (b & crate::dom_wrapper::DOM_BRAND_ELEMENT) != 0 {
            node_parent_node_get_elem_fast(scope, this, nid, &mut rv);
            return;
        }
    }
    nl_resolve_and_call_getter(scope, this, args.data(), &mut rv);
}

pub(crate) unsafe extern "C" fn cb_nl_child_nodes_get(info: *const v8::FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = v8::FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    let this = args.this();
    if let Some((nid, b)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(this) {
        if (b & crate::dom_wrapper::DOM_BRAND_ELEMENT) != 0 {
            if let Some(nl) =
                crate::webidl::dom::live_collections::get_or_create_child_nodes_packed3(
                    scope, this, nid,
                )
            {
                rv.set(nl);
                return;
            }
        }
    }
    nl_resolve_and_call_getter(scope, this, args.data(), &mut rv);
}

pub(crate) unsafe extern "C" fn cb_nl_is_connected_get(info: *const v8::FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = v8::FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    let this = args.this();
    if let Some((nid, b)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(this) {
        if (b & crate::dom_wrapper::DOM_BRAND_ELEMENT) != 0
            && matches!(
                crate::dom_wrapper::cached_realm_doc_flags(scope),
                Some((0, _))
            )
        {
            if let Some(res) = crate::dom_direct::with_dom_tree_ref(scope, |h| {
                if h.is_connected(nid) {
                    Some(true)
                } else if h.parent_node(nid) < 0 {
                    Some(false)
                } else {
                    None
                }
            })
            .flatten()
            {
                rv.set_bool(res);
                return;
            }
        }
    }
    nl_resolve_and_call_getter(scope, this, args.data(), &mut rv);
}

pub(crate) unsafe extern "C" fn cb_nl_text_content_get(info: *const v8::FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = v8::FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    let this = args.this();
    if let Some((nid, b)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(this) {
        if (b & crate::dom_wrapper::DOM_BRAND_ELEMENT) != 0 && nid >= 0 {
            if let Some(s) = crate::dom_direct::with_dom_tree_ref(scope, |h| h.text_content(nid)) {
                rv.set(v8_text_str(scope, &s).into());
                return;
            }
        }
    }
    nl_resolve_and_call_getter(scope, this, args.data(), &mut rv);
}
