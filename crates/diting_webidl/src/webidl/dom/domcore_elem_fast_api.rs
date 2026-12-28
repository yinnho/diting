//! V8 158 `Type::Void` Fast API callbacks for hot DOM mutators:
//! - `Element.prototype.className` setter (`FAST_EL_CLASS_NAME_SET`)
//! - `Element.prototype.id` setter (`FAST_EL_ID_SET`)
//! - `Element.prototype.removeAttribute` (`FAST_EL_RM_ATTR`)
//! - `Node.prototype.nodeValue` setter (`FAST_NODE_VALUE_SET`)
//! - `DOMTokenList.prototype.add(token)` / `remove(token)` (`FAST_DTL_ADD` / `FAST_DTL_REMOVE`)
//!
//! Safety contract (Blueprint §3.2):
//! - Every `SyncCFunctionInfo` returns `Type::Void` (100% lazy-deopt safe in V8 158).
//! - Every `SeqOneByteString` slice is copied off the V8 GC heap before any V8 allocation.
//! - Every `dom_node_nid_and_brand_fast` falls back to `*_slow` within 50 lines (`R-FAST-FALLBACK`).
//! - All 3 external references per `SyncCFunction` are registered via `push_dom_fast_api_refs`.

use v8::{Local, Name};

use crate::dom_wrapper::{
    DOM_BRAND_CDATA, DOM_BRAND_COMMENT, DOM_BRAND_DOCTYPE, DOM_BRAND_DOCUMENT, DOM_BRAND_ELEMENT,
    DOM_BRAND_FRAGMENT, DOM_BRAND_SHADOW_ROOT, DOM_BRAND_TEXT, dom_brand_tag_id,
    dom_node_nid_and_brand_fast, fast_ptrs_from_iso, html_tag_pair, v8_str_ascii_fast,
    with_fast_dom_core_tree,
};
use crate::webidl::core::v8_util::istr;
use crate::webidl::fetch::blob_form::{call_global, call_method, v8_str};
use crate::webidl::finalize::finalize_window::{
    RawCb, SyncCFunction, SyncCFunctionInfo, make_native_fn, make_native_fn_fast,
    push_fast_cfunc_refs,
};

#[inline]
fn copy_one_byte_off_heap<'a>(
    bytes: &[u8],
    stack: &'a mut [u8; 256],
    heap: &'a mut Vec<u8>,
) -> &'a [u8] {
    if bytes.len() <= stack.len() {
        stack[..bytes.len()].copy_from_slice(bytes);
        &stack[..bytes.len()]
    } else {
        heap.clear();
        heap.extend_from_slice(bytes);
        heap.as_slice()
    }
}

#[inline]
fn fast_has_surrogate_or_creation_realms(isolate: &v8::Isolate, nid: i32) -> bool {
    if let Some(fp) = fast_ptrs_from_iso(isolate) {
        let w = fp.wrappers.get();
        if !w.is_null() {
            // SAFETY: `alive == true` guarantees `DomWrapperTable` is live.
            return unsafe { &*w }.borrow().has_surrogate_or_creation_realm(nid);
        }
    }
    let addr = diting_runtime::isolate_identity(isolate);
    crate::dom_wrapper::has_surrogate_attrs_by_addr(addr)
        || crate::dom_wrapper::needs_attr_realm_slow_path_by_addr(addr, nid)
}

// ---------------------------------------------------------------------------
// 1. Element.prototype.className setter (`FAST_EL_CLASS_NAME_SET`)
// ---------------------------------------------------------------------------

#[inline(never)]
fn fast_el_class_name_set_slow(
    recv: Local<v8::Object>,
    val_arg: Local<v8::Value>,
    opts: &v8::fast_api::FastApiCallbackOptions,
) {
    // SAFETY: `opts` originates from an active V8 Fast API callback on this thread.
    v8::callback_scope!(unsafe scope, opts);
    super::domcore_elem::el_class_name_set_impl(scope, recv, val_arg);
}

// SAFETY: V8 TurboFan invokes Fast API callbacks with valid `Local` handles and
// a non-null `FastApiCallbackOptions` pointer for the duration of the call.
unsafe extern "C" fn fast_el_class_name_set(
    recv: Local<v8::Object>,
    val: Local<v8::Value>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    diting_runtime::op_reg::guard_v8_boundary((), || {
        // SAFETY: `options` is guaranteed non-null and valid for this Fast API call.
        let opts = unsafe { &*options };
        if let Some((nid, brand)) = dom_node_nid_and_brand_fast(recv)
            && (brand & DOM_BRAND_ELEMENT) != 0
            && nid >= 0
            && let Ok(s) = Local::<v8::String>::try_from(val)
        {
            // SAFETY: `opts` belongs to the currently entered isolate on this thread.
            let isolate = unsafe { opts.isolate_unchecked() };
            let mut buf = [0u8; 256];
            if let Some(val_str) = v8_str_ascii_fast(isolate, s, &mut buf)
                && !fast_has_surrogate_or_creation_realms(isolate, nid)
                && let Some(w) = with_fast_dom_core_tree(isolate, |c, dom, h| {
                    c.set_attribute(dom, Some(h), nid, "class", val_str, "")
                })
            {
                if !w.has_reactions() && !w.conn && !w.sh {
                    return;
                }
                // SAFETY: `opts` originates from this active Fast API callback.
                v8::callback_scope!(unsafe scope, opts);
                super::domcore_elem_attr::finish_class_name_write(scope, recv, &w);
                return;
            }
        }
        fast_el_class_name_set_slow(recv, val, opts);
    });
}

static FAST_EL_CLASS_NAME_SET_INFO: SyncCFunctionInfo =
    SyncCFunctionInfo(v8::fast_api::CFunctionInfo::new(
        v8::fast_api::Type::Void.as_info(),
        &[
            v8::fast_api::Type::V8Value.as_info(),
            v8::fast_api::Type::V8Value.as_info(),
            v8::fast_api::Type::CallbackOptions.as_info(),
        ],
        v8::fast_api::Int64Representation::Number,
    ));

pub(crate) static FAST_EL_CLASS_NAME_SET: SyncCFunction = SyncCFunction::new(
    fast_el_class_name_set as *const std::ffi::c_void,
    &FAST_EL_CLASS_NAME_SET_INFO,
);

// ---------------------------------------------------------------------------
// 2. Element.prototype.id setter (`FAST_EL_ID_SET`)
// ---------------------------------------------------------------------------

#[inline(never)]
fn fast_el_id_set_slow(
    recv: Local<v8::Object>,
    val_arg: Local<v8::Value>,
    opts: &v8::fast_api::FastApiCallbackOptions,
) {
    v8::callback_scope!(unsafe scope, opts);
    let ak = istr(scope, b"id");
    let global = scope.get_current_context().global(scope);
    super::domcore_elem_attr::set_element_attr_native(scope, global, recv, ak.into(), val_arg);
}

#[inline]
fn is_doc_named_tag_id(tag_id: u8) -> bool {
    matches!(
        html_tag_pair(tag_id).map(|(l, _)| l),
        None | Some("embed" | "form" | "iframe" | "img" | "object")
    )
}

unsafe extern "C" fn fast_el_id_set(
    recv: Local<v8::Object>,
    val: Local<v8::Value>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    diting_runtime::op_reg::guard_v8_boundary((), || {
        let opts = unsafe { &*options };
        if let Some((nid, brand)) = dom_node_nid_and_brand_fast(recv)
            && (brand & DOM_BRAND_ELEMENT) != 0
            && nid >= 0
            && !is_doc_named_tag_id(dom_brand_tag_id(brand))
            && let Ok(s) = Local::<v8::String>::try_from(val)
        {
            let isolate = unsafe { opts.isolate_unchecked() };
            let mut buf = [0u8; 256];
            if let Some(val_str) = v8_str_ascii_fast(isolate, s, &mut buf)
                && !fast_has_surrogate_or_creation_realms(isolate, nid)
                && let Some(w) = with_fast_dom_core_tree(isolate, |c, dom, h| {
                    c.set_attribute(dom, Some(h), nid, "id", val_str, "")
                })
            {
                if !w.has_reactions() && !w.sh {
                    return;
                }
                v8::callback_scope!(unsafe scope, opts);
                let global = scope.get_current_context().global(scope);
                if w.has_reactions() {
                    super::domcore_elem_attr::handle_dom_attr_write(scope, global, recv, &w, true);
                }
                return;
            }
        }
        fast_el_id_set_slow(recv, val, opts);
    });
}

static FAST_EL_ID_SET_INFO: SyncCFunctionInfo =
    SyncCFunctionInfo(v8::fast_api::CFunctionInfo::new(
        v8::fast_api::Type::Void.as_info(),
        &[
            v8::fast_api::Type::V8Value.as_info(),
            v8::fast_api::Type::V8Value.as_info(),
            v8::fast_api::Type::CallbackOptions.as_info(),
        ],
        v8::fast_api::Int64Representation::Number,
    ));

pub(crate) static FAST_EL_ID_SET: SyncCFunction = SyncCFunction::new(
    fast_el_id_set as *const std::ffi::c_void,
    &FAST_EL_ID_SET_INFO,
);

// ---------------------------------------------------------------------------
// 3. Element.prototype.removeAttribute (`FAST_EL_RM_ATTR`)
// ---------------------------------------------------------------------------

#[inline]
fn is_special_rm_attr(n: &str) -> bool {
    n.starts_with("on")
        || n.starts_with("aria-")
        || matches!(
            n,
            "id" | "name"
                | "class"
                | "style"
                | "open"
                | "popover"
                | "type"
                | "selected"
                | "disabled"
                | "value"
                | "checked"
                | "slot"
                | "href"
                | "src"
                | "srcdoc"
                | "form"
                | "list"
                | "usemap"
                | "ismap"
                | "tabindex"
                | "contenteditable"
                | "inert"
                | "hidden"
                | "readonly"
                | "required"
                | "min"
                | "max"
                | "minlength"
                | "maxlength"
                | "pattern"
                | "step"
                | "multiple"
                | "rel"
                | "media"
                | "crossorigin"
                | "integrity"
                | "referrerpolicy"
                | "sandbox"
                | "allow"
        )
}

#[inline(never)]
fn fast_el_rm_attr_slow(
    recv: Local<v8::Object>,
    bytes: &[u8],
    opts: &v8::fast_api::FastApiCallbackOptions,
) {
    let mut stack = [0u8; 256];
    let mut heap = Vec::new();
    let stable = copy_one_byte_off_heap(bytes, &mut stack, &mut heap);
    v8::callback_scope!(unsafe scope, opts);
    let Some(name_s) = v8::String::new_from_one_byte(scope, stable, v8::NewStringType::Normal)
    else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    super::domcore_elem_attr::remove_element_attr_native(scope, global, recv, name_s.into());
}

unsafe extern "C" fn fast_el_rm_attr(
    recv: Local<v8::Object>,
    name: *const v8::fast_api::FastApiOneByteString,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    diting_runtime::op_reg::guard_v8_boundary((), || {
        let (bytes, opts) = unsafe { ((&*name).as_bytes(), &*options) };
        if let Ok(n_s) = std::str::from_utf8(bytes)
            && !n_s.is_empty()
            && n_s.is_ascii()
            && !n_s.bytes().any(|b| b.is_ascii_uppercase())
            && !is_special_rm_attr(n_s)
            && let Some((nid, brand)) = dom_node_nid_and_brand_fast(recv)
            && (brand & DOM_BRAND_ELEMENT) != 0
            && nid >= 0
        {
            let isolate = unsafe { opts.isolate_unchecked() };
            if !fast_has_surrogate_or_creation_realms(isolate, nid)
                && let Some(w) = with_fast_dom_core_tree(isolate, |c, dom, h| {
                    c.remove_attribute(dom, Some(h), nid, n_s, false, "")
                })
            {
                if !w.has_reactions() {
                    return;
                }
                v8::callback_scope!(unsafe scope, opts);
                let global = scope.get_current_context().global(scope);
                super::domcore_elem_attr::handle_dom_attr_write(scope, global, recv, &w, true);
                return;
            }
        }
        fast_el_rm_attr_slow(recv, bytes, opts);
    });
}

static FAST_EL_RM_ATTR_INFO: SyncCFunctionInfo =
    SyncCFunctionInfo(v8::fast_api::CFunctionInfo::new(
        v8::fast_api::Type::Void.as_info(),
        &[
            v8::fast_api::Type::V8Value.as_info(),
            v8::fast_api::Type::SeqOneByteString.as_info(),
            v8::fast_api::Type::CallbackOptions.as_info(),
        ],
        v8::fast_api::Int64Representation::Number,
    ));

pub(crate) static FAST_EL_RM_ATTR: SyncCFunction = SyncCFunction::new(
    fast_el_rm_attr as *const std::ffi::c_void,
    &FAST_EL_RM_ATTR_INFO,
);

// ---------------------------------------------------------------------------
// 4. Node.prototype.nodeValue setter (`FAST_NODE_VALUE_SET`)
// ---------------------------------------------------------------------------

#[inline(never)]
fn fast_node_value_set_slow(
    recv: Local<v8::Object>,
    val: Local<v8::Value>,
    opts: &v8::fast_api::FastApiCallbackOptions,
) {
    v8::callback_scope!(unsafe scope, opts);
    super::dom_patches_api::nodelevel::nodelevel_set_from_data(scope, recv, opts.data, val);
}

#[inline]
fn try_fast_text_node_value_set(
    recv: Local<v8::Object>,
    nid: i32,
    val: Local<v8::Value>,
    opts: &v8::fast_api::FastApiCallbackOptions,
) -> bool {
    let isolate = unsafe { opts.isolate_unchecked() };
    let mut buf = [0u8; 256];
    let ascii_opt: Option<&str> = if val.is_null_or_undefined() {
        Some("")
    } else if let Ok(s) = Local::<v8::String>::try_from(val) {
        v8_str_ascii_fast(isolate, s, &mut buf)
    } else {
        None
    };
    let Some(new_str) = ascii_opt else {
        return false;
    };
    let parent_is_script = crate::dom_wrapper::with_fast_dom_tree_iso(isolate, |h| {
        let p = h.parent_node(nid);
        p >= 0
            && h.0
                .with_node(diting_dom::NodeId::new(p as u32), |n| {
                    matches!(&n.data, diting_dom::NodeData::Element { name, .. } if name.local.as_str() == "script")
                })
                .unwrap_or(false)
    })
    .unwrap_or(true);
    if parent_is_script {
        return false;
    }
    v8::callback_scope!(unsafe scope, opts);
    let global = scope.get_current_context().global(scope);
    let top_g = if crate::dom_wrapper::has_child_iframes(scope) {
        crate::webidl::iframe::iframe_context::top_global_for_child_global(scope, global)
            .unwrap_or(global)
    } else {
        global
    };
    let has_ranges = super::domcore_node::sr_slot_arr(scope, top_g)
        .and_then(|arr| arr.get_index(scope, 6))
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
        .is_none_or(|m| m.size() > 0);
    let pk_u16 = {
        let k = istr(scope, b"diting#cd-u16");
        v8::Private::for_api(scope, Some(k))
    };
    let has_u16 = recv
        .get_private(scope, pk_u16)
        .is_some_and(|v| !v.is_undefined());
    if has_ranges || has_u16 {
        return false;
    }
    crate::webidl::core::bootstrap::bump_mutation_epoch(scope, top_g);
    if let Some(mo_armed) = with_fast_dom_core_tree(scope, |c, dom, h| {
        c.set_text_content(dom, Some(h), nid, new_str)
    }) {
        if mo_armed {
            let _ = call_global(scope, top_g, "__moArm", &[]);
        }
        return true;
    }
    false
}

unsafe extern "C" fn fast_node_value_set(
    recv: Local<v8::Object>,
    val: Local<v8::Value>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    diting_runtime::op_reg::guard_v8_boundary((), || {
        let opts = unsafe { &*options };
        if let Some((nid, brand)) = dom_node_nid_and_brand_fast(recv) {
            if (brand
                & (DOM_BRAND_ELEMENT
                    | DOM_BRAND_DOCUMENT
                    | DOM_BRAND_FRAGMENT
                    | DOM_BRAND_SHADOW_ROOT
                    | DOM_BRAND_DOCTYPE))
                != 0
            {
                return;
            }
            if (brand & (DOM_BRAND_TEXT | DOM_BRAND_COMMENT)) != 0
                && (brand & DOM_BRAND_CDATA) == 0
                && nid >= 0
                && try_fast_text_node_value_set(recv, nid, val, opts)
            {
                return;
            }
        }
        fast_node_value_set_slow(recv, val, opts);
    });
}

static FAST_NODE_VALUE_SET_INFO: SyncCFunctionInfo =
    SyncCFunctionInfo(v8::fast_api::CFunctionInfo::new(
        v8::fast_api::Type::Void.as_info(),
        &[
            v8::fast_api::Type::V8Value.as_info(),
            v8::fast_api::Type::V8Value.as_info(),
            v8::fast_api::Type::CallbackOptions.as_info(),
        ],
        v8::fast_api::Int64Representation::Number,
    ));

pub(crate) static FAST_NODE_VALUE_SET: SyncCFunction = SyncCFunction::new(
    fast_node_value_set as *const std::ffi::c_void,
    &FAST_NODE_VALUE_SET_INFO,
);

// ---------------------------------------------------------------------------
// 5. DOMTokenList.prototype.add(tok) / remove(tok) (`FAST_DTL_ADD` / `FAST_DTL_REMOVE`)
// ---------------------------------------------------------------------------

#[inline]
fn dtl_single_token_op(
    scope: &mut v8::PinScope<'_, '_>,
    recv: Local<v8::Object>,
    tok: &str,
    is_add: bool,
) {
    let Some((h, el)) = super::dom_tokens_life::dtl_resolve(scope, recv) else {
        crate::webidl::core::convert::illegal_invocation(scope);
        return;
    };
    let Some(attr) = super::dom_tokens_life::with_dtl(scope, h, |s| s.attr.clone()) else {
        crate::webidl::core::convert::illegal_invocation(scope);
        return;
    };
    if !super::dom_tokens_life::validate_token(scope, tok) {
        return;
    }
    if is_add {
        let mut toks = super::dom_tokens_life::dtl_read_tokens(scope, el, &attr);
        if !toks.iter().any(|t| t == tok) {
            toks.push(tok.to_string());
        }
        super::dom_tokens_life::dtl_write_tokens(scope, el, &attr, &toks);
    } else {
        let mut toks = super::dom_tokens_life::dtl_read_tokens(scope, el, &attr);
        toks.retain(|x| x != tok);
        let has_attr = if let Some(nid) = super::dom_tokens_life::dtl_elem_nid(scope, el) {
            crate::dom_wrapper::with_fast_dom_tree(scope, |d| d.has_attribute(nid, &attr))
                .unwrap_or(true)
        } else {
            let ak = v8_str(scope, &attr);
            call_method(scope, el, "hasAttribute", &[ak.into()])
                .is_none_or(|v| v.boolean_value(scope))
        };
        if !has_attr {
            return;
        }
        super::dom_tokens_life::dtl_write_tokens(scope, el, &attr, &toks);
    }
}

unsafe extern "C" fn fast_dtl_add(
    recv: Local<v8::Object>,
    tok: *const v8::fast_api::FastApiOneByteString,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    diting_runtime::op_reg::guard_v8_boundary((), || {
        let (bytes, opts) = unsafe { ((&*tok).as_bytes(), &*options) };
        let mut stack = [0u8; 256];
        let mut heap = Vec::new();
        let stable = copy_one_byte_off_heap(bytes, &mut stack, &mut heap);
        v8::callback_scope!(unsafe scope, opts);
        if let Ok(s) = std::str::from_utf8(stable) {
            dtl_single_token_op(scope, recv, s, true);
        } else if let Some(vs) =
            v8::String::new_from_one_byte(scope, stable, v8::NewStringType::Normal)
        {
            let s = vs.to_rust_string_lossy(scope);
            dtl_single_token_op(scope, recv, &s, true);
        }
    });
}

unsafe extern "C" fn fast_dtl_remove(
    recv: Local<v8::Object>,
    tok: *const v8::fast_api::FastApiOneByteString,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    diting_runtime::op_reg::guard_v8_boundary((), || {
        let (bytes, opts) = unsafe { ((&*tok).as_bytes(), &*options) };
        let mut stack = [0u8; 256];
        let mut heap = Vec::new();
        let stable = copy_one_byte_off_heap(bytes, &mut stack, &mut heap);
        v8::callback_scope!(unsafe scope, opts);
        if let Ok(s) = std::str::from_utf8(stable) {
            dtl_single_token_op(scope, recv, s, false);
        } else if let Some(vs) =
            v8::String::new_from_one_byte(scope, stable, v8::NewStringType::Normal)
        {
            let s = vs.to_rust_string_lossy(scope);
            dtl_single_token_op(scope, recv, &s, false);
        }
    });
}

static FAST_DTL_1STR_INFO: SyncCFunctionInfo = SyncCFunctionInfo(v8::fast_api::CFunctionInfo::new(
    v8::fast_api::Type::Void.as_info(),
    &[
        v8::fast_api::Type::V8Value.as_info(),
        v8::fast_api::Type::SeqOneByteString.as_info(),
        v8::fast_api::Type::CallbackOptions.as_info(),
    ],
    v8::fast_api::Int64Representation::Number,
));

pub(crate) static FAST_DTL_ADD: SyncCFunction =
    SyncCFunction::new(fast_dtl_add as *const std::ffi::c_void, &FAST_DTL_1STR_INFO);

pub(crate) static FAST_DTL_REMOVE: SyncCFunction = SyncCFunction::new(
    fast_dtl_remove as *const std::ffi::c_void,
    &FAST_DTL_1STR_INFO,
);

// ---------------------------------------------------------------------------
// Installers & external-reference registration
// ---------------------------------------------------------------------------

pub(crate) fn install_el_fast_id(
    scope: &mut v8::PinScope<'_, '_>,
    ep: Local<'_, v8::Object>,
    cb_id_get: RawCb,
    cb_id_set: RawCb,
) {
    if let (Some(gfn), Some(sfn)) = (
        make_native_fn(scope, cb_id_get, "get id", 0, None),
        make_native_fn_fast(
            scope,
            cb_id_set,
            FAST_EL_ID_SET.as_slice(),
            "set id",
            1,
            None,
        ),
    ) {
        let mut desc = v8::PropertyDescriptor::new_from_get_set(gfn.into(), sfn.into());
        desc.set_enumerable(true);
        desc.set_configurable(true);
        let k: Local<Name> = v8_str(scope, "id").into();
        let _ = ep.define_property(scope, k, &desc);
    }
}

pub(crate) fn install_el_fast_rm_attr(scope: &mut v8::PinScope<'_, '_>, ep: Local<'_, v8::Object>) {
    if let Some(f) = make_native_fn_fast(
        scope,
        super::domcore_elem_attr::cb_el_rm_attr,
        FAST_EL_RM_ATTR.as_slice(),
        "removeAttribute",
        1,
        None,
    ) {
        let mut desc = v8::PropertyDescriptor::new_from_value_writable(f.into(), true);
        desc.set_enumerable(true);
        desc.set_configurable(true);
        let k: Local<Name> = v8_str(scope, "removeAttribute").into();
        let _ = ep.define_property(scope, k, &desc);
    }
}

pub(crate) fn install_dtl_fast_add_remove(
    scope: &mut v8::PinScope<'_, '_>,
    proto: Local<'_, v8::Object>,
    cb_add: RawCb,
    cb_remove: RawCb,
) {
    for (name, slow, fast) in [
        ("add", cb_add, &FAST_DTL_ADD),
        ("remove", cb_remove, &FAST_DTL_REMOVE),
    ] {
        if let Some(f) = make_native_fn_fast(scope, slow, fast.as_slice(), name, 0, None) {
            let mut desc = v8::PropertyDescriptor::new_from_value_writable(f.into(), true);
            desc.set_enumerable(true);
            desc.set_configurable(true);
            let k: Local<Name> = v8_str(scope, name).into();
            let _ = proto.define_property(scope, k, &desc);
        }
    }
}

pub(crate) fn push_dom_fast_api_refs(refs: &mut Vec<RawCb>) {
    push_fast_cfunc_refs(refs, &FAST_EL_CLASS_NAME_SET);
    push_fast_cfunc_refs(refs, &FAST_EL_ID_SET);
    push_fast_cfunc_refs(refs, &FAST_EL_RM_ATTR);
    push_fast_cfunc_refs(refs, &FAST_NODE_VALUE_SET);
    push_fast_cfunc_refs(refs, &FAST_DTL_ADD);
    push_fast_cfunc_refs(refs, &FAST_DTL_REMOVE);
}
