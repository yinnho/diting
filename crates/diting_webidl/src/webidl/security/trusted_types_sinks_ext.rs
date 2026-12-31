//! Extended W3C Trusted Types sink wrappers: `HTMLScriptElement` vs `Node`/
//! `HTMLElement` trustworthiness drop, `Window.trustedTypes` brand check,
//! `NamedNodeMap` owner private slot, `setAttributeNS` case sensitivity,
//! `TrustedTypePolicy` `DOMString` coercion, `Document.{open,write,writeln}`,
//! and dynamic `<meta http-equiv="Content-Security-Policy">` enforcement.

#[path = "trusted_types_sinks_fast.rs"]
mod fast;

use super::{get_proto_obj, wrap_accessor_getter, wrap_accessor_setter, wrap_method};
use fast::{
    is_clean_tt_insert_arg, is_clean_tt_insert_parent, is_non_script_zero_tid_elem,
    scan_iframe_head_meta_csp, try_fast_tt_el_append_prepend, try_fast_tt_node_append_child,
    try_fast_tt_node_insert_before, tt_slow_item_may_be_subresource, tt_slow_parent_may_be_head,
};
pub(super) use fast::{
    is_tt_el_inner_html_unrestricted, scan_head_meta_csp, tt_zero_tid_pair_clean,
};
pub(crate) use fast::{same_iframe_realm_no_cross_doc, try_fast_single_append_node};
use std::cell::Cell;
use std::sync::atomic::{AtomicUsize, Ordering};

static ACTIVE_SCRIPT_TT_REWRITE: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    static IN_SCRIPT_TT_REWRITE: Cell<bool> = const { Cell::new(false) };
}

#[inline(always)]
pub(crate) fn is_in_script_tt_rewrite() -> bool {
    ACTIVE_SCRIPT_TT_REWRITE.load(Ordering::Relaxed) != 0 && IN_SCRIPT_TT_REWRITE.with(Cell::get)
}

struct ScriptTtRewriteGuard(bool);

impl Drop for ScriptTtRewriteGuard {
    fn drop(&mut self) {
        IN_SCRIPT_TT_REWRITE.with(|c| c.set(self.0));
        ACTIVE_SCRIPT_TT_REWRITE.fetch_sub(1, Ordering::Relaxed);
    }
}

fn with_script_tt_rewrite<R>(f: impl FnOnce() -> R) -> R {
    ACTIVE_SCRIPT_TT_REWRITE.fetch_add(1, Ordering::Relaxed);
    let prev = IN_SCRIPT_TT_REWRITE.with(|c| c.replace(true));
    let _guard = ScriptTtRewriteGuard(prev);
    f()
}
use crate::dom_wrapper::{DOM_BRAND_ELEMENT, HTML_TAG_SCRIPT, dom_brand_tag_id};
use crate::webidl::core::convert::{illegal_invocation, new_dom_exception};
use crate::webidl::core::v8_util::{
    as_arr, as_fn, as_obj, as_set, idx_bool, idx_fn, idx_obj, priv_get_obj, priv_key_bytes,
    priv_set, promise_reject as reject_promise, prop_bool, prop_fn, prop_obj, prop_str, prop_u32,
    set_prop_bool, webidl_cb,
};
use crate::webidl::dom::domcore_node::ops_obj;
use crate::webidl::fetch::blob_form::{call_global, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::{
    RawCb, SyncCFunction, SyncCFunctionInfo, alloc_patch_slot, make_native_fn, read_patch_slot,
};
use crate::webidl::html::html_insert::{read_tt_kind, read_tt_val_v8_str};
use crate::webidl::security::csp_report::{check_element_csp, flush_csp_violations_with_target};
use crate::webidl::security::trusted_types::{
    PRIV_SCRIPT_TAINTED, PRIV_SCRIPT_TEXT, capture_js_callsite, check_script_text_on_prepare,
    eval_iframe_csp_action, find_owner_iframe_csp, get_trusted_type_compliant_string,
    is_script_element, is_skip_attr_tt_check, priv_key, queue_iframe_csp_violations,
    seed_parser_svg_scripts_once, tt_sink_flags, with_skip_attr_tt_check,
    with_skip_doc_tt_policy_check,
};
use crate::webidl::worker::worker_core::call_method;
use v8::Local;

const PRIV_NNM_OWNER: &[u8] = b"diting#tt_nnm_owner";
const PRIV_CACHED_HEAD: &[u8] = b"diting#tt_cached_head";
const PRIV_IFRAME_TT_FACTORY: &str = "diting#iframe_tt_factory";

pub(super) const EXT_REFS: [RawCb; 11] = [
    cb_tt_drop_script_trust_wrap,
    cb_tt_window_getter,
    cb_tt_attrs_get_wrap,
    cb_tt_set_attr_ns_wrap,
    cb_tt_policy_create_wrap,
    cb_tt_doc_write_wrap,
    cb_tt_doc_open_wrap,
    cb_tt_head_insert_wrap,
    cb_tt_create_policy_wrap,
    cb_tt_sw_register_wrap,
    cb_tt_set_html_wrap,
];

pub(super) fn is_doc_head(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> bool {
    let pk = priv_key_bytes(scope, PRIV_CACHED_HEAD);
    if global.has_private(scope, pk) == Some(true)
        && let Some(h) = global.get_private(scope, pk).filter(|v| v.is_object())
    {
        return el.strict_equals(h);
    }
    let Some(head) = prop_obj(scope, global, "document")
        .and_then(|d| get_prop(scope, d, "head"))
        .filter(|v| v.is_object())
    else {
        return false;
    };
    let _ = global.set_private(scope, pk, head);
    el.strict_equals(head)
}

pub(super) fn lookup_nnm_owner<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    _global: Local<'_, v8::Object>,
    nnm: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let target = Local::<v8::Proxy>::try_from(nnm)
        .ok()
        .and_then(|p| as_obj(p.get_target(scope)))
        .unwrap_or(nnm);
    priv_get_obj(scope, target, PRIV_NNM_OWNER)
}

/// Ensure `HTMLScriptElement.prototype` owns `textContent` and `innerText`
/// accessors (Chrome 157 WebIDL overrides) before `cb_tt_setter_wrap` wraps
/// them, so `Node.prototype.textContent` / `HTMLElement.prototype.innerText`
/// stay non-sink setters that drop script trustworthiness.
pub(super) fn ensure_html_script_text_accessors(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    let Some(oc) = prop_obj(scope, global, "Object") else {
        return;
    };
    let Some(sp) = get_proto_obj(scope, global, "HTMLScriptElement") else {
        return;
    };
    for (src_iface, prop) in [("Node", "textContent"), ("HTMLElement", "innerText")] {
        let pk = v8_str(scope, prop);
        let has_own = call_method(
            scope,
            oc,
            "getOwnPropertyDescriptor",
            &[sp.into(), pk.into()],
        )
        .is_some_and(|v| v.is_object());
        if has_own {
            continue;
        }
        let Some(src_p) = get_proto_obj(scope, global, src_iface) else {
            continue;
        };
        let Some(desc) = call_method(
            scope,
            oc,
            "getOwnPropertyDescriptor",
            &[src_p.into(), pk.into()],
        )
        .and_then(as_obj) else {
            continue;
        };
        let _ = call_method(
            scope,
            oc,
            "defineProperty",
            &[sp.into(), pk.into(), desc.into()],
        );
    }
}

#[inline]
fn unpack_tt_slot<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    data_v: Local<'_, v8::Value>,
) -> Local<'s, v8::Value> {
    let packed = data_v.int32_value(scope).unwrap_or(0);
    v8::Integer::new(scope, packed & 0xF_FFFF).into()
}

fn wrap_accessor_setter_tagged(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    obj: Local<'_, v8::Object>,
    prop_name: &str,
    cb: RawCb,
    fast_cf: Option<&'static SyncCFunction>,
    tag: i32,
) {
    super::wrap_own_desc_fn(
        scope,
        global,
        obj,
        prop_name,
        "set",
        &["get", "enumerable", "configurable"],
        &format!("set {prop_name}"),
        Some(1),
        cb,
        fast_cf,
        Some(tag),
        |_, orig| orig.into(),
    );
}

fn wrap_method_tagged<'s, 'i>(
    scope: &mut v8::PinScope<'s, 'i>,
    global: Local<'_, v8::Object>,
    obj: Local<'_, v8::Object>,
    method_name: &str,
    cb: RawCb,
    tag: i32,
    build_data: impl FnOnce(&mut v8::PinScope<'s, 'i>, Local<'s, v8::Function>) -> Local<'s, v8::Value>,
) {
    super::wrap_own_desc_fn(
        scope,
        global,
        obj,
        method_name,
        "value",
        &["writable", "enumerable", "configurable"],
        method_name,
        None,
        cb,
        None,
        Some(tag),
        build_data,
    );
}

#[inline(never)]
fn tt_drop_script_trust_slow(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    data_v: Local<'_, v8::Value>,
    val: Local<'_, v8::Value>,
) {
    if let Some(host_fn) = as_fn(data_v) {
        let _ = host_fn.call(scope, this.into(), &[val]);
        return;
    }
    let slot_v = unpack_tt_slot(scope, data_v);
    let cur_g = scope.get_current_context().global(scope);
    let top_g = if crate::dom_wrapper::has_child_iframes(scope) {
        crate::webidl::iframe::iframe_context::top_global_for_child_global(scope, cur_g)
            .unwrap_or(cur_g)
    } else {
        cur_g
    };
    let orig = if cur_g.strict_equals(top_g.into()) {
        read_patch_slot(scope, slot_v).and_then(as_fn)
    } else if let Some(top_ctx) = top_g.get_creation_context(scope) {
        let tscope = &mut v8::ContextScope::new(scope, top_ctx);
        read_patch_slot(tscope, slot_v).and_then(as_fn)
    } else {
        None
    };
    let Some(orig) = orig else {
        return;
    };
    let drop_trust = !is_skip_attr_tt_check() && is_script_element(scope, this);
    if drop_trust {
        let _ = tt_sink_flags(scope, top_g);
        let pk = priv_key(scope, PRIV_SCRIPT_TEXT);
        let _ = this.delete_private(scope, pk);
        let tpk = priv_key(scope, PRIV_SCRIPT_TAINTED);
        let tv = v8::Boolean::new(scope, true);
        let _ = this.set_private(scope, tpk, tv.into());
        // `HTMLElement.prototype.innerText` internally delegates to
        // `this.textContent = ...`; skip nested `HTMLScriptElement.textContent`
        // TT enforcement so calling `HTMLElement.prototype.innerText` directly
        // drops trustworthiness instead of throwing TypeError.
        with_skip_attr_tt_check(|| {
            let _ = orig.call(scope, this.into(), &[val]);
        });
        let _ = this.delete_private(scope, pk);
        let _ = this.set_private(scope, tpk, tv.into());
        return;
    }
    let _ = orig.call(scope, this.into(), &[val]);
}

#[inline(never)]
fn fast_tt_node_text_content_set_slow(
    recv: Local<v8::Object>,
    val: Local<v8::Value>,
    opts: &v8::fast_api::FastApiCallbackOptions,
) {
    // SAFETY: `opts` originates from an active V8 Fast API callback on this thread.
    v8::callback_scope!(unsafe scope, opts);
    if let Some((nid, brand)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(recv)
        && (brand & DOM_BRAND_ELEMENT) != 0
    {
        let tid = dom_brand_tag_id(brand);
        if (tid != 0 && tid != HTML_TAG_SCRIPT)
            || (tid == 0 && is_non_script_zero_tid_elem(scope, nid))
        {
            crate::webidl::dom::domcore_node::node_text_content_set_elem_packed(
                scope, recv, nid, tid, val,
            );
            return;
        }
    }
    tt_drop_script_trust_slow(scope, recv, opts.data, val);
}

#[cfg(test)]
pub(crate) static TT_TC_FAST_HITS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);
#[cfg(test)]
pub(crate) static TT_TC_FAST_FALLBACKS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);
#[cfg(test)]
pub(crate) static TT_TC_SLOW_HITS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

// SAFETY: V8 TurboFan invokes Fast API callbacks with valid handles and a
// non-null `FastApiCallbackOptions` pointer for the duration of the call.
unsafe extern "C" fn fast_tt_node_text_content_set(
    recv: Local<v8::Object>,
    val: Local<v8::Value>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    #[cfg(test)]
    TT_TC_FAST_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    diting_runtime::op_reg::guard_v8_boundary((), || {
        // SAFETY: `options` is guaranteed non-null and valid for this Fast API call.
        let opts = unsafe { &*options };
        // fast-path: non-element / script / style / non-ASCII falls back to fast_tt_node_text_content_set_slow.
        if let Some((nid, brand)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(recv)
            && (brand & DOM_BRAND_ELEMENT) != 0
            && nid >= 0
        {
            let tid = dom_brand_tag_id(brand);
            if tid != HTML_TAG_SCRIPT
                && tid != crate::dom_wrapper::HTML_TAG_STYLE
                && tid != crate::dom_wrapper::HTML_TAG_TEXTAREA
            {
                // SAFETY: `opts` belongs to the currently entered isolate on this thread.
                let isolate = unsafe { opts.isolate_unchecked() };
                let mut buf = [0u8; 256];
                let mut ibuf = [0u8; 16];
                let text_opt: Option<&str> = if val.is_null_or_undefined() {
                    Some("")
                } else if let Ok(s) = Local::<v8::String>::try_from(val) {
                    crate::dom_wrapper::v8_str_ascii_fast(isolate, s, &mut buf)
                } else if let Ok(iv) = Local::<v8::Int32>::try_from(val) {
                    Some(crate::dom_core::mutate::fmt_i32_ascii(
                        iv.value(),
                        &mut ibuf,
                    ))
                } else {
                    None
                };
                if let Some(text_str) = text_opt {
                    let mut detached_text = Vec::new();
                    let run_fast_text = |c: &crate::dom_core::DomCore,
                                         dom: &diting_dom::DomTree,
                                         h: Option<&dyn crate::layout_host::LayoutStyleHost>,
                                         is_live: &dyn Fn(i32) -> bool,
                                         detached_text: &mut Vec<i32>|
                     -> bool {
                        if tid == 0
                            && dom.with_node(diting_dom::NodeId::new(nid as u32), |n| {
                                matches!(
                                    &n.data,
                                    diting_dom::NodeData::Element { name, .. }
                                        if !name.local.as_str().eq_ignore_ascii_case("script")
                                            && !name.local.as_str().eq_ignore_ascii_case("style")
                                            && !name.local.as_str().eq_ignore_ascii_case("textarea")
                                )
                            }) != Some(true)
                        {
                            return false;
                        }
                        crate::webidl::dom::domcore_node::try_set_element_text_or_noop(
                            c,
                            dom,
                            h,
                            nid,
                            tid,
                            text_str,
                            is_live,
                            false,
                            detached_text,
                        )
                        .0
                    };
                    let ok = if let Some(fp) = crate::dom_wrapper::fast_ptrs_from_iso(isolate)
                        && !fp.realm_state.get().is_null()
                    {
                        let st = unsafe { &*fp.realm_state.get() };
                        let dom_g = st.dom_tree.borrow();
                        if let Some(dom) = dom_g.as_ref() {
                            let core_g = st.dom_core.borrow();
                            let host_g = st.layout_host.borrow();
                            let wrappers_g = st.dom_wrappers.borrow();
                            Some(run_fast_text(
                                core_g.as_ref(),
                                dom,
                                host_g.as_deref(),
                                &|cid| wrappers_g.is_live_ref(cid),
                                &mut detached_text,
                            ))
                        } else {
                            None
                        }
                    } else {
                        let addr = diting_runtime::isolate_identity(isolate);
                        crate::dom_core::with_dom_core_tree_host_by_addr(addr, |c, dom, h| {
                            run_fast_text(
                                c,
                                dom,
                                h,
                                &|cid| crate::dom_wrapper::wrapper_is_live_by_addr(addr, cid),
                                &mut detached_text,
                            )
                        })
                    };
                    if ok == Some(true) {
                        if !detached_text.is_empty() {
                            crate::dom_wrapper::queue_pending_gc_by_addr(
                                diting_runtime::isolate_identity(isolate),
                                &detached_text,
                            );
                        }
                        return;
                    }
                }
            }
        }
        #[cfg(test)]
        TT_TC_FAST_FALLBACKS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        fast_tt_node_text_content_set_slow(recv, val, opts);
    });
}

static FAST_TT_NODE_TEXT_CONTENT_SET_INFO: SyncCFunctionInfo =
    SyncCFunctionInfo(v8::fast_api::CFunctionInfo::new(
        v8::fast_api::Type::Void.as_info(),
        &[
            v8::fast_api::Type::V8Value.as_info(),
            v8::fast_api::Type::V8Value.as_info(),
            v8::fast_api::Type::CallbackOptions.as_info(),
        ],
        v8::fast_api::Int64Representation::Number,
    ));

pub(crate) static FAST_TT_NODE_TEXT_CONTENT_SET: SyncCFunction = SyncCFunction::new(
    fast_tt_node_text_content_set as *const std::ffi::c_void,
    &FAST_TT_NODE_TEXT_CONTENT_SET_INFO,
);

webidl_cb!(
    /// Dedicated fast setter for `Node.prototype.textContent`: unpacks
    /// `(nid, brand)` ONCE via 2-FFI `dom_node_nid_and_brand_fast` and writes
    /// directly via `node_text_content_set_elem_packed` (zero `args.data()`,
    /// zero double wrapper unpack).
    pub(crate) fn cb_tt_node_text_content_set(scope, args) {
        #[cfg(test)]
        TT_TC_SLOW_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let this = args.this();
        if crate::dom_wrapper::has_child_iframes(scope) && !args.data().is_function() {
            crate::webidl::dom::domcore_elem_mut::maybe_install_child_node_tc_fast(
                scope,
                this,
                args.data(),
                cb_tt_node_text_content_set,
                &FAST_TT_NODE_TEXT_CONTENT_SET,
            );
        }
        if let Some((nid, brand)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(this)
            .or_else(|| crate::dom_wrapper::dom_node_nid_and_brand(scope, this))
            && (brand & DOM_BRAND_ELEMENT) != 0
        {
            let tid = dom_brand_tag_id(brand);
            if (tid != 0 && tid != HTML_TAG_SCRIPT)
                || (tid == 0 && is_non_script_zero_tid_elem(scope, nid))
            {
                crate::webidl::dom::domcore_node::node_text_content_set_elem_packed(
                    scope,
                    this,
                    nid,
                    tid,
                    args.get(0),
                );
                return;
            }
        }
        tt_drop_script_trust_slow(scope, this, args.data(), args.get(0));
    }
);

webidl_cb!(
    /// `Node.prototype.textContent` and `HTMLElement.prototype.innerText` are NOT
    /// TrustedScript sinks; calling them directly on a `<script>` drops its
    /// `[[ScriptText]]` trustworthiness so prepare-a-script enforces TT.
    fn cb_tt_drop_script_trust_wrap(scope, args) {
        let this = args.this();
        let data_v = args.data();
        let tag = data_v.int32_value(scope).unwrap_or(0) >> 20;
        if tag == 1
            && let Some((nid, brand)) = crate::dom_wrapper::dom_node_nid_and_brand(scope, this)
                && (brand & DOM_BRAND_ELEMENT) != 0 {
                    let tid = dom_brand_tag_id(brand);
                    if tid != 0 && tid != HTML_TAG_SCRIPT {
                        crate::webidl::dom::domcore_node::node_text_content_set_elem_packed(
                            scope,
                            this,
                            nid,
                            tid,
                            args.get(0),
                        );
                        return;
                    }
                }
        tt_drop_script_trust_slow(scope, this, data_v, args.get(0));
    }
);

webidl_cb!(fn cb_tt_window_getter(scope, global, args, mut rv) {
    let this = args.this();
    if this.strict_equals(global.into()) {
        if let Some(tt_val) = read_patch_slot(scope, args.data()) {
            rv.set(tt_val);
        }
        return;
    }
    // Allow iframe `Window` / `WindowProxy` receivers and give each iframe its
    // own isolated `TrustedTypePolicyFactory` so its `defaultPolicy` does not
    // collide with the parent Window's.
    let is_iframe_win = get_prop(scope, this, "_iframeDoc").is_some_and(|v| v.is_object())
        || (get_prop(scope, this, "window").is_some_and(|w| w.strict_equals(this.into()))
            && get_prop(scope, this, "document").is_some_and(|d| d.is_object()));
    if is_iframe_win {
        let pk = priv_key(scope, PRIV_IFRAME_TT_FACTORY);
        if this.has_private(scope, pk) == Some(true)
            && let Some(existing) = this.get_private(scope, pk).filter(|v| v.is_object()) {
                rv.set(existing);
                return;
            }
        if let Some(tt_proto) = get_proto_obj(scope, global, "TrustedTypePolicyFactory") {
            let isolated =
                v8::Object::with_prototype_and_properties(scope, tt_proto.into(), &[], &[]);
            let _ = this.set_private(scope, pk, isolated.into());
            rv.set(isolated.into());
            return;
        }
    }
    illegal_invocation(scope);
});

webidl_cb!(fn cb_tt_attrs_get_wrap(scope, args, mut rv) -> Option<()> {
    let orig = read_patch_slot(scope, args.data()).and_then(as_fn)?;
    let this = args.this();
    let nnm = orig.call(scope, this.into(), &[])?;
    if let Some(nnm_obj) = as_obj(nnm) {
        let target = Local::<v8::Proxy>::try_from(nnm_obj)
            .ok()
            .and_then(|p| as_obj(p.get_target(scope)))
            .unwrap_or(nnm_obj);
        priv_set(scope, target, PRIV_NNM_OWNER, this.into());
    }
    rv.set(nnm);
});

webidl_cb!(
    /// W3C Trusted Types §4.1.1: `setAttributeNS` compares exact `localName`
    /// without ASCII lowercasing, so non-lowercase names (`SRCDOC`, `SRC`, `HREF`)
    /// are not Trusted Types sinks.
    pub(crate) fn cb_tt_set_attr_ns_wrap(scope, args, mut rv) {
        let this = args.this();
        let nargs = args.length();
        // fast-path: non-packed / proxy / < 3 args falls through to `orig.call` below.
        if nargs >= 3
            && let Some((nid, brand)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(this)
            && nid >= 0
            && (brand & DOM_BRAND_ELEMENT) != 0
        {
            crate::webidl::dom::domcore_elem_attr::set_element_attr_ns_direct(
                scope,
                &args,
                Some((nid, brand)),
                true,
            );
            return;
        }
        if let Some(host_fn) = as_fn(args.data()) {
            let fwd: Vec<Local<v8::Value>> = (0..nargs).map(|i| args.get(i)).collect();
            if let Some(v) = host_fn.call(scope, this.into(), &fwd) {
                rv.set(v);
            }
            return;
        }
        let Some(orig) = read_patch_slot(scope, args.data()).and_then(as_fn) else {
            return;
        };
        let has_upper_local = nargs >= 3
            && args.get(1).to_string(scope).is_some_and(|s| {
                let mut buf = [0u8; 64];
                if let Some(qn) = crate::dom_wrapper::v8_str_ascii_fast(scope, s, &mut buf) {
                    let local = qn.split_once(':').map(|(_, l)| l).unwrap_or(qn);
                    local.bytes().any(|b| b.is_ascii_uppercase())
                } else {
                    let qn = s.to_rust_string_lossy(scope);
                    let local = qn.split_once(':').map(|(_, l)| l).unwrap_or(&qn);
                    local.bytes().any(|b| b.is_ascii_uppercase())
                }
            });
        let undef: Local<v8::Value> = v8::undefined(scope).into();
        let mut stack = [undef; 3];
        let heap: Vec<Local<v8::Value>>;
        let fwd: &[Local<v8::Value>] = if nargs <= 3 {
            for (i, slot) in stack.iter_mut().take(nargs as usize).enumerate() {
                *slot = args.get(i as i32);
            }
            &stack[..nargs as usize]
        } else {
            heap = (0..nargs).map(|i| args.get(i)).collect();
            &heap
        };
        let res = if has_upper_local {
            with_skip_attr_tt_check(|| orig.call(scope, this.into(), fwd))
        } else {
            orig.call(scope, this.into(), fwd)
        };
        if let Some(v) = res {
            rv.set(v);
        }
    }
);

webidl_cb!(
    /// WebIDL `DOMString` input coercion for `TrustedTypePolicy.prototype.create*`:
    /// `null` -> `"null"` and `undefined` -> `"undefined"` (not empty string).
    fn cb_tt_policy_create_wrap(scope, args, mut rv) {
        let Some(orig) = read_patch_slot(scope, args.data()).and_then(as_fn) else {
            return;
        };
        let mut fwd: Vec<Local<v8::Value>> = (0..args.length()).map(|i| args.get(i)).collect();
        if !fwd.is_empty() && fwd[0].is_null_or_undefined() {
            let coerced = if fwd[0].is_null() {
                v8_str(scope, "null")
            } else {
                v8_str(scope, "undefined")
            };
            fwd[0] = coerced.into();
        }
        if let Some(v) = orig.call(scope, args.this().into(), &fwd) {
            rv.set(v);
        }
    }
);

webidl_cb!(fn cb_tt_doc_open_wrap(scope, args, mut rv) -> Option<()> {
    let orig = read_patch_slot(scope, args.data()).and_then(as_fn)?;
    let fwd: Vec<Local<v8::Value>> = (0..args.length()).map(|i| args.get(i)).collect();
    if let Some(res) = with_skip_attr_tt_check(|| orig.call(scope, args.this().into(), &fwd)) {
        rv.set(res);
    }
});

webidl_cb!(
    /// HTML §8.4.3 / Trusted Types `document.write` & `document.writeln`:
    /// 1. Concatenate all arguments (bypassing default policy if every arg is `TrustedHTML`).
    /// 2. Run `Get Trusted Type compliant string(TrustedHTML, ..., combined, sink)` ONCE.
    /// 3. Append `\n` for `writeln` AFTER sanitization.
    /// 4. Throw `InvalidStateError` for XML documents AFTER the Trusted Types check.
    /// 5. For secondary documents (e.g. `DOMParser` / `createHTMLDocument`), write into
    ///    `this.body` rather than the main document's active parser script anchor.
    fn cb_tt_doc_write_wrap(scope, global, args) {
        let Some(cfg) = read_patch_slot(scope, args.data()).and_then(as_arr) else {
            return;
        };
        let Some(orig_write) = idx_fn(scope, cfg, 0) else {
            return;
        };
        let is_writeln = idx_bool(scope, cfg, 1);
        let sink = if is_writeln {
            "Document writeln"
        } else {
            "Document write"
        };

        let argc = args.length();
        let mut all_trusted = true;
        let mut combined = String::new();
        for i in 0..argc {
            let a = args.get(i);
            if let Some(obj) = as_obj(a)
                && read_tt_kind(scope, obj) == Some(0) {
                    combined.push_str(&read_tt_val_v8_str(scope, obj).to_rust_string_lossy(scope));
                    continue;
                }
            all_trusted = false;
            let Some(s) = a.to_string(scope) else {
                return;
            };
            combined.push_str(&s.to_rust_string_lossy(scope));
        }

        let mut sanitized = if all_trusted || is_skip_attr_tt_check() {
            combined
        } else {
            let comb_v = v8_str(scope, &combined);
            let Some((compliant, _)) =
                get_trusted_type_compliant_string(scope, global, 0, comb_v.into(), sink)
            else {
                return;
            };
            compliant.to_rust_string_lossy(scope)
        };
        if is_writeln {
            sanitized.push('\n');
        }

        let this = args.this();
        let ct = prop_str(scope, this, "contentType").unwrap_or_default();
        if !ct.is_empty() && !ct.eq_ignore_ascii_case("text/html") {
            let exc = new_dom_exception(
                scope,
                "Failed to execute 'write' on 'Document': Only HTML documents support write().",
                "InvalidStateError",
            );
            scope.throw_exception(exc);
            return;
        }

        let is_main_doc = get_prop(scope, global, "document").is_some_and(|d| this.strict_equals(d));
        if !is_main_doc {
            let hv = v8_str(scope, &sanitized);
            with_skip_attr_tt_check(|| {
                let _ = orig_write.call(scope, this.into(), &[hv.into()]);
            });
            return;
        }

        // If `document.body` was emptied (e.g., `document.body.innerText = ''`)
        // after a previous `document.write()` actually populated `body`, reset the
        // stale write-stream parser whose open node was detached from the DOM tree.
        // Guard on `_writeHadBodyChild` so split-tag writes like `write('<di');
        // write('v>x</div>')` — where `body` still has 0 children mid-token — are
        // never wiped between chunks.
        let body_child_count = |scope: &mut v8::PinScope<'_, '_>| -> Option<u32> {
            prop_obj(scope, this, "body")
                .and_then(|b| get_prop(scope, b, "childNodes"))
                .and_then(as_obj)
                .and_then(|cn| get_prop(scope, cn, "length"))
                .and_then(|v| v.uint32_value(scope))
        };
        if prop_bool(scope, this, "_writeHadBodyChild")
            && (prop_bool(scope, this, "_writeAnchorNid") || prop_bool(scope, this, "_writeStreamOpen"))
            && body_child_count(scope) == Some(0)
        {
            let _ = crate::layout_host::with_layout_host_ref(scope, |h| h.document_write(None));
        }

        let hv = v8_str(scope, &sanitized);
        with_skip_attr_tt_check(|| {
            let _ = orig_write.call(scope, this.into(), &[hv.into()]);
        });
        let has_children = body_child_count(scope).unwrap_or(0) > 0;
        set_prop_bool(scope, this, "_writeHadBodyChild", has_children);
    }
);

fn is_tt_preparable_script_type(ty_lower: &str) -> bool {
    matches!(
        ty_lower,
        "" | "module"
            | "importmap"
            | "text/javascript"
            | "application/javascript"
            | "application/ecmascript"
            | "text/ecmascript"
            | "application/x-ecmascript"
            | "application/x-javascript"
            | "text/javascript1.0"
            | "text/javascript1.1"
            | "text/javascript1.2"
            | "text/javascript1.3"
            | "text/javascript1.4"
            | "text/javascript1.5"
            | "text/jscript"
            | "text/livescript"
            | "text/x-ecmascript"
            | "text/x-javascript"
    )
}

fn mark_script_blocked(
    scope: &mut v8::PinScope<'_, '_>,
    _global: Local<'_, v8::Object>,
    script: Local<'_, v8::Object>,
) {
    set_prop_bool(scope, script, "_ditingScriptStarted", true);
    if let Some(nid_i) = crate::dom_wrapper::dom_node_nid_unwrapped(scope, script).or_else(|| {
        crate::dom_wrapper::dom_node_nid_opt(scope, script).and_then(|v| v.int32_value(scope))
    }) {
        let _ = crate::dom_core::with_dom_core_and_tree(scope, |c, dom| {
            c.mark_script_started(dom, nid_i)
        });
    }
}

fn pre_prepare_single_script_tt(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    script: Local<'_, v8::Object>,
) {
    if prop_bool(scope, script, "_ditingScriptStarted") {
        return;
    }
    let elem_ns = prop_str(scope, script, "namespaceURI");
    let is_svg = elem_ns.as_deref() == Some("http://www.w3.org/2000/svg");
    let has_attr = |scope: &mut v8::PinScope<'_, '_>, name: &str| -> bool {
        let k = v8_str(scope, name);
        call_method(scope, script, "hasAttribute", &[k.into()])
            .is_some_and(|v| v.boolean_value(scope))
    };
    if is_svg {
        let xns = v8_str(scope, "http://www.w3.org/1999/xlink");
        let hk = v8_str(scope, "href");
        let has_xlink = call_method(scope, script, "hasAttributeNS", &[xns.into(), hk.into()])
            .is_some_and(|v| v.boolean_value(scope));
        if has_attr(scope, "href") || has_xlink {
            return;
        }
    } else if has_attr(scope, "src") {
        return;
    }
    let ty_k = v8_str(scope, "type");
    let ty_raw = call_method(scope, script, "getAttribute", &[ty_k.into()])
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let ty_lower = ty_raw.trim().to_ascii_lowercase();
    if !is_tt_preparable_script_type(&ty_lower) {
        return;
    }
    let cur_v8 = get_prop(scope, script, "textContent")
        .filter(|v| v.is_string())
        .unwrap_or_else(|| v8_str(scope, "").into());
    let cur_str = cur_v8.to_rust_string_lossy(scope);
    let st_pk = priv_key(scope, PRIV_SCRIPT_TEXT);
    let taint_pk = priv_key(scope, PRIV_SCRIPT_TAINTED);
    let saved_opt = (script.has_private(scope, st_pk) == Some(true))
        .then(|| {
            script
                .get_private(scope, st_pk)
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
        })
        .flatten();
    if saved_opt.as_deref() == Some(cur_str.as_str()) {
        return;
    }
    let is_tainted = script.has_private(scope, taint_pk) == Some(true);
    if cur_str.is_empty() && !is_tainted && saved_opt.as_deref().is_none_or(str::is_empty) {
        return;
    }
    let Some(out_v8) = check_script_text_on_prepare(scope, global, script, cur_v8) else {
        mark_script_blocked(scope, global, script);
        return;
    };
    let out_str = out_v8.to_rust_string_lossy(scope);
    let _ = script.set_private(scope, st_pk, out_v8);
    let _ = script.delete_private(scope, taint_pk);
    if out_str != cur_str {
        with_script_tt_rewrite(|| {
            with_skip_attr_tt_check(|| {
                set_prop(scope, script, "textContent", out_v8);
            });
        });
    }
    if ty_lower == "importmap" {
        let nonce_s = prop_str(scope, script, "nonce")
            .filter(|s| !s.is_empty())
            .or_else(|| {
                let nk = v8_str(scope, "nonce");
                call_method(scope, script, "getAttribute", &[nk.into()])
                    .filter(|v| v.is_string())
                    .map(|v| v.to_rust_string_lossy(scope))
            })
            .unwrap_or_default();
        if let Some(ops) = ops_obj(scope, global) {
            let kv = v8_str(scope, "script");
            let nv = v8_str(scope, &nonce_s);
            let allowed = call_method(
                scope,
                ops,
                "op_csp_allows_inline",
                &[kv.into(), nv.into(), out_v8],
            )
            .is_none_or(|v| v.boolean_value(scope));
            flush_csp_violations_with_target(scope, global, Some(script));
            if !allowed {
                mark_script_blocked(scope, global, script);
            }
        }
    }
}

pub(crate) fn pre_prepare_inserted_script_tt(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    parent: Local<'_, v8::Object>,
    item: Local<'_, v8::Object>,
) {
    if tt_sink_flags(scope, global) == 0 {
        return;
    }
    let is_parent_connected = prop_bool(scope, parent, "isConnected")
        || get_prop(scope, global, "document").is_some_and(|d| d.strict_equals(parent.into()));
    if !is_parent_connected || find_owner_iframe_csp(scope, global, parent).is_some() {
        return;
    }
    if is_script_element(scope, item) {
        pre_prepare_single_script_tt(scope, global, item);
        return;
    }
    let sel = v8_str(scope, "script");
    if let Some(list) = call_method(scope, item, "querySelectorAll", &[sel.into()]).and_then(as_obj)
    {
        let len = prop_u32(scope, list, "length").unwrap_or(0);
        for i in 0..len {
            if let Some(sc) = idx_obj(scope, list, i) {
                pre_prepare_single_script_tt(scope, global, sc);
            }
        }
    }
}

#[inline(never)]
fn tt_head_insert_slow_slice<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    data: Local<'_, v8::Value>,
    this: Local<'_, v8::Object>,
    fwd: &[Local<'_, v8::Value>],
) -> Option<Local<'s, v8::Value>> {
    let slot_v = unpack_tt_slot(scope, data);
    let cfg = crate::webidl::iframe::iframe_fast_apis::read_top_patch_slot(scope, slot_v)
        .and_then(as_arr)?;
    let orig = idx_fn(scope, cfg, 0)?;
    if idx_bool(scope, cfg, 3)
        && !fwd.is_empty()
        && let Some(proto) = this.get_prototype(scope)
        && (cfg.get_index(scope, 1).is_some_and(|p| {
            p.is_object() && crate::webidl::iframe::iframe_proto::proto_matches(scope, proto, p)
        }) || cfg.get_index(scope, 2).is_some_and(|p| {
            p.is_object() && crate::webidl::iframe::iframe_proto::proto_matches(scope, proto, p)
        }))
    {
        let tpk = priv_key(scope, PRIV_SCRIPT_TAINTED);
        let tv = v8::Boolean::new(scope, true);
        let _ = this.set_private(scope, tpk, tv.into());
    }
    let global = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
    for &item in fwd {
        let Some(item_obj) = as_obj(item) else {
            continue;
        };
        if !tt_slow_item_may_be_subresource(scope, item_obj) {
            continue;
        }
        let Some(ip) = item_obj.get_prototype(scope) else {
            continue;
        };
        let is_sub = [1u32, 2, 4, 5].iter().any(|&idx| {
            cfg.get_index(scope, idx).is_some_and(|p| {
                p.is_object() && crate::webidl::iframe::iframe_proto::proto_matches(scope, ip, p)
            })
        });
        if is_sub {
            crate::webidl::security::csp_report::record_inserted_subresource_meta(
                scope, global, item,
            );
        }
    }
    let res = orig.call(scope, this.into(), fwd)?;
    if tt_slow_parent_may_be_head(scope, this) {
        if is_doc_head(scope, global, this) {
            scan_head_meta_csp(scope, global, this);
        } else if prop_str(scope, this, "tagName").is_some_and(|t| t.eq_ignore_ascii_case("head"))
            && let Some(od) = prop_obj(scope, this, "ownerDocument")
                .filter(|d| prop_obj(scope, *d, "_iframeEl").is_some())
        {
            scan_iframe_head_meta_csp(scope, global, od, this);
        }
    }
    Some(res)
}

pub(crate) fn tt_head_insert_slow_one(
    scope: &mut v8::PinScope<'_, '_>,
    data: Local<'_, v8::Value>,
    this: Local<'_, v8::Object>,
    arg0: Local<'_, v8::Value>,
) -> bool {
    tt_head_insert_slow_slice(scope, data, this, &[arg0]).is_some()
}

#[inline(never)]
fn tt_head_insert_slow(
    scope: &mut v8::PinScope<'_, '_>,
    args: &v8::FunctionCallbackArguments<'_>,
    rv: &mut v8::ReturnValue<'_, v8::Value>,
) {
    let this = args.this();
    let nargs = args.length();
    let res = if nargs == 0 {
        tt_head_insert_slow_slice(scope, args.data(), this, &[])
    } else if nargs == 1 {
        tt_head_insert_slow_slice(scope, args.data(), this, &[args.get(0)])
    } else if nargs == 2 {
        tt_head_insert_slow_slice(scope, args.data(), this, &[args.get(0), args.get(1)])
    } else {
        let fwd: Vec<Local<v8::Value>> = (0..nargs).map(|i| args.get(i)).collect();
        tt_head_insert_slow_slice(scope, args.data(), this, &fwd)
    };
    if let Some(res) = res {
        rv.set(res);
    }
}

webidl_cb!(
    /// Dedicated flattened fast path for `Node.prototype.appendChild`: unpacks
    /// `(pnid, pbrand)` and `(cnid, cbrand)` ONCE via 2-FFI aligned pointers,
    /// completing detached `frag.appendChild(div)` inline with zero re-unpack.
    pub(crate) fn cb_tt_node_append_child(scope, args, mut rv) {
        if try_fast_tt_node_append_child(scope, &args, &mut rv) {
            return;
        }
        tt_head_insert_slow(scope, &args, &mut rv);
    }
);

webidl_cb!(
    /// Fast-path `<head>` insertion hook for dynamic `<meta http-equiv="Content-Security-Policy">`
    /// and `<script>` trustworthiness invalidation on child mutations.
    pub(crate) fn cb_tt_head_insert_wrap(scope, args, mut rv) {
        let this = args.this();
        let data_v = args.data();
        if let Some(host_fn) = as_fn(data_v) {
            let fwd: Vec<Local<v8::Value>> = (0..args.length()).map(|i| args.get(i)).collect();
            if let Some(v) = host_fn.call(scope, this.into(), &fwd) {
                rv.set(v);
            }
            return;
        }
        let tag = data_v.int32_value(scope).unwrap_or(0) >> 20;
        let nargs = args.length();
        if tag == 1
            && (nargs == 1 || (nargs == 2 && !args.get(1).is_object()))
            && is_clean_tt_insert_parent(scope, this)
            && is_clean_tt_insert_arg(scope, args.get(0))
        {
            crate::webidl::dom::domcore_node_tree::node_append_child_direct(scope, &args, &mut rv);
            return;
        }
        if tag == 2 && try_fast_tt_node_insert_before(scope, &args, &mut rv) {
            return;
        }
        if (tag == 3 || tag == 4)
            && try_fast_tt_el_append_prepend(scope, &args, &mut rv, tag == 4)
        {
            return;
        }
        tt_head_insert_slow(scope, &args, &mut rv);
    }
);

webidl_cb!(
    /// WICG Sanitizer API: `Element.prototype.setHTML` uses the default safe
    /// sanitizer, which strips `<script>` context content (preventing script
    /// source injection via `script.setHTML(...)`).
    fn cb_tt_set_html_wrap(scope, args) {
        let Some(orig) = read_patch_slot(scope, args.data()).and_then(as_fn) else {
            return;
        };
        let this = args.this();
        let has_custom_cfg = args.length() >= 2 && !args.get(1).is_null_or_undefined();
        if !has_custom_cfg && is_script_element(scope, this) {
            let pk = priv_key(scope, PRIV_SCRIPT_TEXT);
            let _ = this.delete_private(scope, pk);
            let tpk = priv_key(scope, PRIV_SCRIPT_TAINTED);
            let tv = v8::Boolean::new(scope, true);
            let _ = this.set_private(scope, tpk, tv.into());
            let emp = v8_str(scope, "");
            with_skip_attr_tt_check(|| {
                let _ = orig.call(scope, this.into(), &[emp.into()]);
            });
            return;
        }
        let fwd: Vec<Local<v8::Value>> = (0..args.length()).map(|i| args.get(i)).collect();
        let _ = orig.call(scope, this.into(), &fwd);
    }
);

pub(super) fn install_trusted_types_sinks_ext(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    if let Some(proto) = get_proto_obj(scope, global, "Node") {
        wrap_accessor_setter_tagged(
            scope,
            global,
            proto,
            "textContent",
            cb_tt_node_text_content_set,
            Some(&FAST_TT_NODE_TEXT_CONTENT_SET),
            1,
        );
    }
    if let Some(proto) = get_proto_obj(scope, global, "HTMLElement") {
        wrap_accessor_setter(
            scope,
            global,
            proto,
            "innerText",
            cb_tt_drop_script_trust_wrap,
            |_, o| o.into(),
        );
    }

    let html_sp: Local<v8::Value> = get_proto_obj(scope, global, "HTMLScriptElement")
        .map(Into::into)
        .unwrap_or_else(|| v8::undefined(scope).into());
    let svg_sp: Local<v8::Value> = get_proto_obj(scope, global, "SVGScriptElement")
        .map(Into::into)
        .unwrap_or_else(|| v8::undefined(scope).into());
    let html_iframe_p: Local<v8::Value> = get_proto_obj(scope, global, "HTMLIFrameElement")
        .map(Into::into)
        .unwrap_or_else(|| v8::undefined(scope).into());
    let html_link_p: Local<v8::Value> = get_proto_obj(scope, global, "HTMLLinkElement")
        .map(Into::into)
        .unwrap_or_else(|| v8::undefined(scope).into());

    if let Some(el_p) = get_proto_obj(scope, global, "Element") {
        wrap_accessor_getter(scope, global, el_p, "attributes", cb_tt_attrs_get_wrap);
        super::wrap_own_desc_fn(
            scope,
            global,
            el_p,
            "setAttributeNS",
            "value",
            &["writable", "enumerable", "configurable"],
            "setAttributeNS",
            None,
            cb_tt_set_attr_ns_wrap,
            Some(&crate::webidl::dom::domcore_elem_fast_api::FAST_EL_SET_ATTR_NS),
            None,
            |_, o| o.into(),
        );
        wrap_method(
            scope,
            global,
            el_p,
            "setHTML",
            cb_tt_set_html_wrap,
            |_, o| o.into(),
        );
        for (m, tag, fast_cf) in [
            (
                "append",
                3,
                &crate::webidl::dom::domcore_elem_fast_api::FAST_EL_APPEND_1,
            ),
            (
                "prepend",
                4,
                &crate::webidl::dom::domcore_elem_fast_api::FAST_EL_PREPEND_1,
            ),
        ] {
            super::wrap_own_desc_fn(
                scope,
                global,
                el_p,
                m,
                "value",
                &["writable", "enumerable", "configurable"],
                m,
                None,
                cb_tt_head_insert_wrap,
                Some(fast_cf),
                Some(tag),
                |s, o| {
                    let a = v8::Array::new(s, 6);
                    let tv = v8::Boolean::new(s, true);
                    a.set_index(s, 0, o.into());
                    a.set_index(s, 1, html_sp);
                    a.set_index(s, 2, svg_sp);
                    a.set_index(s, 3, tv.into());
                    a.set_index(s, 4, html_iframe_p);
                    a.set_index(s, 5, html_link_p);
                    a.into()
                },
            );
        }
    }

    if let Some(node_p) = get_proto_obj(scope, global, "Node") {
        for (m, taint, tag, cb) in [
            ("appendChild", true, 1, cb_tt_node_append_child as RawCb),
            ("insertBefore", false, 2, cb_tt_head_insert_wrap as RawCb),
        ] {
            wrap_method_tagged(scope, global, node_p, m, cb, tag, |s, o| {
                let a = v8::Array::new(s, 6);
                let tv = v8::Boolean::new(s, taint);
                a.set_index(s, 0, o.into());
                a.set_index(s, 1, html_sp);
                a.set_index(s, 2, svg_sp);
                a.set_index(s, 3, tv.into());
                a.set_index(s, 4, html_iframe_p);
                a.set_index(s, 5, html_link_p);
                a.into()
            });
        }
    }

    if let Some(pol_p) = get_proto_obj(scope, global, "TrustedTypePolicy") {
        for m in ["createHTML", "createScript", "createScriptURL"] {
            wrap_method(scope, global, pol_p, m, cb_tt_policy_create_wrap, |_, o| {
                o.into()
            });
        }
    }

    if let Some(doc_p) = get_proto_obj(scope, global, "Document") {
        wrap_method(scope, global, doc_p, "open", cb_tt_doc_open_wrap, |_, o| {
            o.into()
        });
        let orig_write = prop_fn(scope, doc_p, "write");
        if let Some(ow) = orig_write {
            for (m, is_ln) in [("write", false), ("writeln", true)] {
                wrap_method(scope, global, doc_p, m, cb_tt_doc_write_wrap, |s, _| {
                    let a = v8::Array::new(s, 2);
                    let bv = v8::Boolean::new(s, is_ln);
                    a.set_index(s, 0, ow.into());
                    a.set_index(s, 1, bv.into());
                    a.into()
                });
            }
        }
    }

    // Wrap `TrustedTypePolicyFactory.prototype.createPolicy` so SharedWorker's
    // isolated `self.trustedTypes` enforces its own `_respCsp` instead of Window's.
    if let Some(ttf_p) = get_proto_obj(scope, global, "TrustedTypePolicyFactory") {
        wrap_method(
            scope,
            global,
            ttf_p,
            "createPolicy",
            cb_tt_create_policy_wrap,
            |_, o| o.into(),
        );
    }

    // Wrap `ServiceWorkerContainer.prototype.register` (and own `navigator.serviceWorker.register`
    // if present) for Trusted Types (`TrustedScriptURL`) and CSP `worker-src`.
    if let Some(swc_p) = get_proto_obj(scope, global, "ServiceWorkerContainer") {
        wrap_method(
            scope,
            global,
            swc_p,
            "register",
            cb_tt_sw_register_wrap,
            |_, o| o.into(),
        );
    }
    if let Some(sw_obj) = prop_obj(scope, global, "navigator")
        .and_then(|n| get_prop(scope, n, "serviceWorker"))
        .and_then(as_obj)
    {
        let rk = v8_str(scope, "register");
        if sw_obj.has_own_property(scope, rk.into()) == Some(true) {
            wrap_method(
                scope,
                global,
                sw_obj,
                "register",
                cb_tt_sw_register_wrap,
                |_, o| o.into(),
            );
        }
    }

    // Install brand-checked `Window.trustedTypes` getter on `global` before
    // `install_and_run_window_accessors` normalizes Window accessors.
    if let Some(tt_val) = get_prop(scope, global, "trustedTypes").filter(|v| v.is_object())
        && let Some(oc) = prop_obj(scope, global, "Object")
    {
        let slot = alloc_patch_slot(scope, global, tt_val);
        if let Some(gf) = make_native_fn(
            scope,
            cb_tt_window_getter,
            "get trustedTypes",
            0,
            Some(slot),
        ) {
            let desc = v8::Object::new(scope);
            let tv = v8::Boolean::new(scope, true);
            set_prop(scope, desc, "get", gf.into());
            set_prop(scope, desc, "enumerable", tv.into());
            set_prop(scope, desc, "configurable", tv.into());
            let tk = v8_str(scope, "trustedTypes");
            let _ = call_method(
                scope,
                oc,
                "defineProperty",
                &[global.into(), tk.into(), desc.into()],
            );
        }
    }
}

webidl_cb!(fn cb_tt_create_policy_wrap(scope, args, mut rv) -> Option<()> {
    let orig = read_patch_slot(scope, args.data()).and_then(as_fn)?;
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    let fwd: Vec<Local<v8::Value>> = (0..args.length()).map(|i| args.get(i)).collect();
    let Some(sw_meta) =
        crate::webidl::core::v8_util::priv_get(scope, this, b"diting#swCspMeta").and_then(as_arr)
    else {
        if let Some(iframe_csp) = prop_obj(scope, this, "__diting_iframeCsp") {
            if args.length() < 1 {
                if let Some(res) = orig.call(scope, this.into(), &fwd) {
                    rv.set(res);
                }
                return None;
            }
            let name_s = args.get(0).to_string(scope)?;
            let name_rust = name_s.to_rust_string_lossy(scope);
            let names_priv = priv_key(scope, "diting.tt.createdNames");
            let is_dup = this
                .get_private(scope, names_priv)
                .and_then(as_set)
                .is_some_and(|set| set.has(scope, name_s.into()).unwrap_or(false));
            let (file, line, col) = capture_js_callsite(scope);
            let doc = prop_obj(scope, this, "__diting_iframeDoc").unwrap_or(global);
            let win = prop_obj(scope, this, "__diting_iframeWin").unwrap_or(global);
            let opts = v8::Object::new(scope);
            let kv = v8_str(scope, "tt-policy");
            let dv = v8::Boolean::new(scope, is_dup);
            let fv = v8_str(scope, &file);
            let lv = v8::Integer::new_from_unsigned(scope, line);
            let cv = v8::Integer::new_from_unsigned(scope, col);
            set_prop(scope, opts, "kind", kv.into());
            set_prop(scope, opts, "policyName", name_s.into());
            set_prop(scope, opts, "isDuplicate", dv.into());
            set_prop(scope, opts, "sourceFile", fv.into());
            set_prop(scope, opts, "lineNumber", lv.into());
            set_prop(scope, opts, "columnNumber", cv.into());
            if let Some(res_obj) =
                eval_iframe_csp_action(scope, global, iframe_csp, doc, win, doc, opts)
            {
                queue_iframe_csp_violations(scope, global, doc, win, doc, res_obj);
                if prop_bool(scope, res_obj, "blocked") {
                    crate::webidl::core::convert::throw_type_error_in_caller_realm(
                        scope,
                        &format!(
                            "Failed to execute 'createPolicy' on 'TrustedTypePolicyFactory': Policy \"{name_rust}\" disallowed."
                        ),
                    );
                    return None;
                }
            }
            let res = with_skip_doc_tt_policy_check(|| orig.call(scope, this.into(), &fwd));
            if let Some(v) = res {
                rv.set(v);
            }
            return None;
        }
        seed_parser_svg_scripts_once(scope, global);
        if let Some(res) = orig.call(scope, this.into(), &fwd) {
            rv.set(res);
        }
        return None;
    };
    if args.length() < 1 {
        if let Some(res) = orig.call(scope, this.into(), &fwd) {
            rv.set(res);
        }
        return None;
    }
    let name_s = args.get(0).to_string(scope)?;
    let name_rust = name_s.to_rust_string_lossy(scope);
    let names_priv = priv_key(scope, "diting.tt.createdNames");
    let is_dup = this
        .get_private(scope, names_priv)
        .and_then(as_set)
        .is_some_and(|set| set.has(scope, name_s.into()).unwrap_or(false));
    let (file, line, col) = capture_js_callsite(scope);
    let dv = v8::Boolean::new(scope, is_dup);
    let fv = v8_str(scope, &file);
    let lv = v8::Integer::new_from_unsigned(scope, line);
    let cv = v8::Integer::new_from_unsigned(scope, col);
    let allowed = sw_meta
        .get_index(scope, 6)
        .and_then(as_fn)
        .and_then(|f| {
            f.call(
                scope,
                sw_meta.into(),
                &[name_s.into(), dv.into(), fv.into(), lv.into(), cv.into()],
            )
        })
        .is_some_and(|v| v.boolean_value(scope));
    if !allowed {
        crate::webidl::core::convert::throw_type_error_in_caller_realm(
            scope,
            &format!(
                "Failed to execute 'createPolicy' on 'TrustedTypePolicyFactory': Policy \"{name_rust}\" disallowed."
            ),
        );
        return None;
    }
    let res = with_skip_doc_tt_policy_check(|| orig.call(scope, this.into(), &fwd));
    if let Some(v) = res {
        rv.set(v);
    }
});

webidl_cb!(fn cb_tt_sw_register_wrap(scope, global, args, mut rv) -> Option<()> {
    let orig = read_patch_slot(scope, args.data()).and_then(as_fn)?;
    let this = args.this();
    let mut fwd: Vec<Local<v8::Value>> = (0..args.length()).map(|i| args.get(i)).collect();
    if args.length() >= 1 {
        let compliant_res = {
            v8::tc_scope!(let tc, scope);
            let out = get_trusted_type_compliant_string(
                tc,
                global,
                2,
                args.get(0),
                "ServiceWorkerContainer register",
            );
            if tc.has_caught() {
                if tc.has_terminated() || tc.is_execution_terminating() {
                    return None;
                }
                let ex = tc.exception().unwrap_or_else(|| v8::undefined(tc).into());
                tc.reset();
                Err(ex)
            } else {
                Ok(out.map(|(s, _)| s.to_rust_string_lossy(tc)))
            }
        };
        let url_str = match compliant_res {
            Err(ex) => {
                if let Some(p) = reject_promise(scope, global, ex) {
                    rv.set(p);
                }
                return None;
            }
            Ok(Some(s)) => s,
            Ok(None) => return None,
        };
        let uv = v8_str(scope, &url_str);
        fwd[0] = uv.into();
        let resolved = call_global(scope, global, "_resolveUrl", &[uv.into()])
            .and_then(|v| v.to_string(scope))
            .map(|s| s.to_rust_string_lossy(scope))
            .filter(|s| s.starts_with("http://") || s.starts_with("https://"))
            .or_else(|| {
                let loc_href = prop_obj(scope, global, "location")
                    .and_then(|l| get_prop(scope, l, "href"))
                    .filter(|v| v.is_string())
                    .map(|v| v.to_rust_string_lossy(scope))?;
                crate::webidl::worker::worker_csp::resolve_url_against(&url_str, &loc_href)
            })
            .unwrap_or_else(|| url_str.clone());
        if !check_element_csp(scope, global, "worker", &resolved, "") {
            let exc = new_dom_exception(
                scope,
                &format!(
                    "Failed to register a ServiceWorker: Refused to load the script '{resolved}' because it violates Content Security Policy."
                ),
                "SecurityError",
            );
            if let Some(p) = reject_promise(scope, global, exc) {
                rv.set(p);
            }
            return None;
        }
    }
    let ops = ops_obj(scope, global);
    if let Some(o) = ops {
        let emp = v8_str(scope, "");
        let k = v8_str(scope, "__skip_connect_push__");
        let _ = call_method(
            scope,
            o,
            "op_csp_check_policy",
            &[emp.into(), emp.into(), k.into(), emp.into()],
        );
    }
    let res = orig.call(scope, this.into(), &fwd);
    if let Some(o) = ops {
        let emp = v8_str(scope, "");
        let k = v8_str(scope, "__skip_connect_pop__");
        let _ = call_method(
            scope,
            o,
            "op_csp_check_policy",
            &[emp.into(), emp.into(), k.into(), emp.into()],
        );
    }
    if let Some(v) = res {
        rv.set(v);
    }
});

#[cfg(test)]
mod tests {
    use super::{is_in_script_tt_rewrite, with_script_tt_rewrite};

    #[test]
    fn with_script_tt_rewrite_restores_flag_after_panic() {
        assert!(!is_in_script_tt_rewrite());
        let res = std::panic::catch_unwind(|| {
            with_script_tt_rewrite(|| {
                assert!(is_in_script_tt_rewrite());
                panic!("simulated panic during script TT rewrite");
            });
        });
        assert!(res.is_err());
        assert!(
            !is_in_script_tt_rewrite(),
            "RAII guard must reset IN_SCRIPT_TT_REWRITE even when inner closure panics"
        );
    }
}
