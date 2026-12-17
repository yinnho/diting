//! Extended W3C Trusted Types sink wrappers: `HTMLScriptElement` vs `Node`/
//! `HTMLElement` trustworthiness drop, `Window.trustedTypes` brand check,
//! `NamedNodeMap` owner WeakMap, `setAttributeNS` case sensitivity,
//! `TrustedTypePolicy` `DOMString` coercion, `Document.{open,write,writeln}`,
//! and dynamic `<meta http-equiv="Content-Security-Policy">` enforcement.

use super::{get_proto_obj, wrap_accessor_getter, wrap_accessor_setter, wrap_method};
use crate::webidl::blob_form_d1e::{call_global, get_prop, set_prop, v8_str};
use crate::webidl::convert::{illegal_invocation, new_dom_exception, throw_type_error};
use crate::webidl::csp_report_d2::{check_element_csp, flush_csp_violations_with_target};
use crate::webidl::domcore_node_d2::ops_obj;
use crate::webidl::finalize_window::{
    alloc_patch_slot, make_native_fn, new_weak_map, read_patch_slot, wm_get, wm_set, RawCb,
};
use crate::webidl::html_insert_d1l::{read_tt_kind, read_tt_val_v8_str};
use crate::webidl::trusted_types_d2::{
    capture_js_callsite, check_script_text_on_prepare, eval_iframe_csp_action,
    find_owner_iframe_csp, get_trusted_type_compliant_string, is_script_element,
    is_skip_attr_tt_check, priv_key, queue_iframe_csp_violations, seed_parser_svg_scripts_once,
    tt_sink_flags, with_skip_attr_tt_check, with_skip_doc_tt_policy_check, PRIV_SCRIPT_TAINTED,
    PRIV_SCRIPT_TEXT,
};
use crate::webidl::worker_d1m::call_method;
use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

const PRIV_NNM_OWNER_WM: &str = "diting#tt_nnm_owner_wm";
const PRIV_META_CSP_APPLIED: &str = "diting#meta_csp_applied";
const PRIV_CACHED_HEAD: &str = "diting#tt_cached_head";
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
    let pk = priv_key(scope, PRIV_CACHED_HEAD);
    if global.has_private(scope, pk) == Some(true) {
        if let Some(h) = global.get_private(scope, pk).filter(|v| v.is_object()) {
            return el.strict_equals(h);
        }
    }
    let Some(head) = get_prop(scope, global, "document")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|d| get_prop(scope, d, "head"))
        .filter(|v| v.is_object())
    else {
        return false;
    };
    let _ = global.set_private(scope, pk, head);
    el.strict_equals(head)
}

pub(super) fn scan_head_meta_csp(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    head: Local<'_, v8::Object>,
) {
    let Some(ops) = ops_obj(scope, global) else {
        return;
    };
    let sel = v8_str(scope, "meta[http-equiv]");
    let Some(metas) = call_method(scope, head, "querySelectorAll", &[sel.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let len = get_prop(scope, metas, "length")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    if len == 0 {
        return;
    }
    let applied_pk = priv_key(scope, PRIV_META_CSP_APPLIED);
    let he_k = v8_str(scope, "http-equiv");
    let ct_k = v8_str(scope, "content");
    let tv = v8::Boolean::new(scope, true);
    for i in 0..len {
        let Some(m) = metas
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        if m.has_private(scope, applied_pk) == Some(true) {
            continue;
        }
        let he = call_method(scope, m, "getAttribute", &[he_k.into()])
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        if !he.trim().eq_ignore_ascii_case("content-security-policy") {
            continue;
        }
        let content = call_method(scope, m, "getAttribute", &[ct_k.into()])
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let _ = m.set_private(scope, applied_pk, tv.into());
        if !content.trim().is_empty() {
            let cv = v8_str(scope, &content);
            let _ = call_method(scope, ops, "op_csp_add_meta", &[cv.into()]);
        }
    }
}

pub(super) fn ensure_nnm_owner_wm<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let pk = priv_key(scope, PRIV_NNM_OWNER_WM);
    if global.has_private(scope, pk) == Some(true) {
        if let Some(wm) = global
            .get_private(scope, pk)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            return Some(wm);
        }
    }
    let wm = new_weak_map(scope, global)?;
    let _ = global.set_private(scope, pk, wm.into());
    Some(wm)
}

pub(super) fn lookup_nnm_owner<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    nnm: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    ensure_nnm_owner_wm(scope, global)
        .and_then(|wm| wm_get(scope, wm, nnm.into()))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

/// Ensure `HTMLScriptElement.prototype` owns `textContent` and `innerText`
/// accessors (Chrome 157 WebIDL overrides) before `cb_tt_setter_wrap` wraps
/// them, so `Node.prototype.textContent` / `HTMLElement.prototype.innerText`
/// stay non-sink setters that drop script trustworthiness.
pub(super) fn ensure_html_script_text_accessors(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    let Some(oc) =
        get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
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
        .and_then(|v| Local::<v8::Object>::try_from(v).ok()) else {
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

/// `Node.prototype.textContent` and `HTMLElement.prototype.innerText` are NOT
/// TrustedScript sinks; calling them directly on a `<script>` drops its
/// `[[ScriptText]]` trustworthiness so prepare-a-script enforces TT.
unsafe extern "C" fn cb_tt_drop_script_trust_wrap(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(orig) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let this = args.this();
    let drop_trust = !is_skip_attr_tt_check() && is_script_element(scope, this);
    if drop_trust {
        let global = scope.get_current_context().global(scope);
        let _ = tt_sink_flags(scope, global);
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
            let _ = orig.call(scope, this.into(), &[args.get(0)]);
        });
        let _ = this.delete_private(scope, pk);
        let _ = this.set_private(scope, tpk, tv.into());
        return;
    }
    let _ = orig.call(scope, this.into(), &[args.get(0)]);
}

unsafe extern "C" fn cb_tt_window_getter(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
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
        if this.has_private(scope, pk) == Some(true) {
            if let Some(existing) = this.get_private(scope, pk).filter(|v| v.is_object()) {
                rv.set(existing);
                return;
            }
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
}

unsafe extern "C" fn cb_tt_attrs_get_wrap(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Some(orig) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let this = args.this();
    let Some(nnm) = orig.call(scope, this.into(), &[]) else {
        return;
    };
    if nnm.is_object() {
        let global = scope.get_current_context().global(scope);
        if let Some(wm) = ensure_nnm_owner_wm(scope, global) {
            wm_set(scope, wm, nnm, this.into());
        }
    }
    rv.set(nnm);
}

/// W3C Trusted Types §4.1.1: `setAttributeNS` compares exact `localName`
/// without ASCII lowercasing, so non-lowercase names (`SRCDOC`, `SRC`, `HREF`)
/// are not Trusted Types sinks.
unsafe extern "C" fn cb_tt_set_attr_ns_wrap(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Some(orig) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let fwd: Vec<Local<v8::Value>> = (0..args.length()).map(|i| args.get(i)).collect();
    let has_upper_local = args.length() >= 3
        && args.get(1).to_string(scope).is_some_and(|s| {
            let qn = s.to_rust_string_lossy(scope);
            let local = qn.split_once(':').map(|(_, l)| l).unwrap_or(&qn);
            local.bytes().any(|b| b.is_ascii_uppercase())
        });
    let res = if has_upper_local {
        with_skip_attr_tt_check(|| orig.call(scope, args.this().into(), &fwd))
    } else {
        orig.call(scope, args.this().into(), &fwd)
    };
    if let Some(v) = res {
        rv.set(v);
    }
}

/// WebIDL `DOMString` input coercion for `TrustedTypePolicy.prototype.create*`:
/// `null` -> `"null"` and `undefined` -> `"undefined"` (not empty string).
unsafe extern "C" fn cb_tt_policy_create_wrap(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Some(orig) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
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

unsafe extern "C" fn cb_tt_doc_open_wrap(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Some(orig) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let fwd: Vec<Local<v8::Value>> = (0..args.length()).map(|i| args.get(i)).collect();
    if let Some(res) = with_skip_attr_tt_check(|| orig.call(scope, args.this().into(), &fwd)) {
        rv.set(res);
    }
}

/// HTML §8.4.3 / Trusted Types `document.write` & `document.writeln`:
/// 1. Concatenate all arguments (bypassing default policy if every arg is `TrustedHTML`).
/// 2. Run `Get Trusted Type compliant string(TrustedHTML, ..., combined, sink)` ONCE.
/// 3. Append `\n` for `writeln` AFTER sanitization.
/// 4. Throw `InvalidStateError` for XML documents AFTER the Trusted Types check.
/// 5. For secondary documents (e.g. `DOMParser` / `createHTMLDocument`), write into
///    `this.body` rather than the main document's active parser script anchor.
unsafe extern "C" fn cb_tt_doc_write_wrap(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(cfg) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(orig_write) = cfg
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let is_writeln = cfg
        .get_index(scope, 1)
        .is_some_and(|v| v.boolean_value(scope));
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
        if let Ok(obj) = Local::<v8::Object>::try_from(a) {
            if read_tt_kind(scope, obj) == Some(0) {
                combined.push_str(&read_tt_val_v8_str(scope, obj).to_rust_string_lossy(scope));
                continue;
            }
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
    let ct = get_prop(scope, this, "contentType")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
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
        with_skip_attr_tt_check(|| {
            if !get_prop(scope, this, "_writeStreamOpen").is_some_and(|v| v.boolean_value(scope)) {
                let _ = call_method(scope, this, "open", &[]);
            }
            if !sanitized.is_empty() {
                if let Some(body) = get_prop(scope, this, "body")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let pos = v8_str(scope, "beforeend");
                    let hv = v8_str(scope, &sanitized);
                    let _ =
                        call_method(scope, body, "insertAdjacentHTML", &[pos.into(), hv.into()]);
                }
            }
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
        get_prop(scope, this, "body")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|b| get_prop(scope, b, "childNodes"))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|cn| get_prop(scope, cn, "length"))
            .and_then(|v| v.uint32_value(scope))
    };
    if get_prop(scope, this, "_writeHadBodyChild").is_some_and(|v| v.boolean_value(scope))
        && (get_prop(scope, this, "_writeAnchorNid").is_some_and(|v| v.boolean_value(scope))
            || get_prop(scope, this, "_writeStreamOpen").is_some_and(|v| v.boolean_value(scope)))
        && body_child_count(scope) == Some(0)
    {
        let cmd = v8_str(scope, "document_write_reset");
        let emp = v8_str(scope, "");
        let _ = call_global(
            scope,
            global,
            "_domParse",
            &[cmd.into(), emp.into(), emp.into()],
        );
    }

    let hv = v8_str(scope, &sanitized);
    with_skip_attr_tt_check(|| {
        let _ = orig_write.call(scope, this.into(), &[hv.into()]);
    });
    let has_children = body_child_count(scope).unwrap_or(0) > 0;
    let had_child = v8::Boolean::new(scope, has_children);
    set_prop(scope, this, "_writeHadBodyChild", had_child.into());
}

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
    global: Local<'_, v8::Object>,
    script: Local<'_, v8::Object>,
) {
    let tv = v8::Boolean::new(scope, true);
    set_prop(scope, script, "_ditingScriptStarted", tv.into());
    if let (Some(ops), Some(nid)) = (
        ops_obj(scope, global),
        get_prop(scope, script, "_nid").filter(|v| v.is_number()),
    ) {
        let _ = call_method(scope, ops, "op_script_mark_started", &[nid]);
    }
}

fn pre_prepare_single_script_tt(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    script: Local<'_, v8::Object>,
) {
    if get_prop(scope, script, "_ditingScriptStarted").is_some_and(|v| v.boolean_value(scope)) {
        return;
    }
    let elem_ns = get_prop(scope, script, "namespaceURI")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope));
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
    if out_str != cur_str {
        with_skip_attr_tt_check(|| {
            set_prop(scope, script, "textContent", out_v8);
        });
    }
    let _ = script.set_private(scope, st_pk, out_v8);
    let _ = script.delete_private(scope, taint_pk);
    if ty_lower == "importmap" {
        let nonce_s = get_prop(scope, script, "nonce")
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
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
    let is_parent_connected = get_prop(scope, parent, "isConnected")
        .is_some_and(|v| v.boolean_value(scope))
        || get_prop(scope, global, "document").is_some_and(|d| d.strict_equals(parent.into()));
    if !is_parent_connected || find_owner_iframe_csp(scope, global, parent).is_some() {
        return;
    }
    if is_script_element(scope, item) {
        pre_prepare_single_script_tt(scope, global, item);
        return;
    }
    let sel = v8_str(scope, "script");
    if let Some(list) = call_method(scope, item, "querySelectorAll", &[sel.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let len = get_prop(scope, list, "length")
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0);
        for i in 0..len {
            if let Some(sc) = list
                .get_index(scope, i)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                pre_prepare_single_script_tt(scope, global, sc);
            }
        }
    }
}

/// Fast-path `<head>` insertion hook for dynamic `<meta http-equiv="Content-Security-Policy">`
/// and `<script>` trustworthiness invalidation on child mutations.
unsafe extern "C" fn cb_tt_head_insert_wrap(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Some(cfg) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(orig) = cfg
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let this = args.this();
    let taint_on_script = cfg
        .get_index(scope, 3)
        .is_some_and(|v| v.boolean_value(scope));
    if taint_on_script && args.length() > 0 {
        if let Some(proto) = this.get_prototype(scope) {
            let is_script = cfg
                .get_index(scope, 1)
                .is_some_and(|p| p.is_object() && proto.strict_equals(p))
                || cfg
                    .get_index(scope, 2)
                    .is_some_and(|p| p.is_object() && proto.strict_equals(p));
            if is_script {
                // Mark as tainted so late `seed_parser_svg_scripts_once` cannot
                // stamp mutated child text as parser-trusted, without clearing
                // an existing `PRIV_SCRIPT_TEXT` (which preserves
                // `Text.prototype.splitText()`, whose concat text is unchanged).
                let tpk = priv_key(scope, PRIV_SCRIPT_TAINTED);
                let tv = v8::Boolean::new(scope, true);
                let _ = this.set_private(scope, tpk, tv.into());
            }
        }
    }
    let global = scope.get_current_context().global(scope);
    let nargs = args.length();
    let check_subresource = |scope: &mut v8::PinScope<'_, '_>, item: Local<'_, v8::Value>| {
        let Ok(item_obj) = Local::<v8::Object>::try_from(item) else {
            return;
        };
        let Some(ip) = item_obj.get_prototype(scope) else {
            return;
        };
        let is_sub = cfg
            .get_index(scope, 1)
            .is_some_and(|p| p.is_object() && ip.strict_equals(p))
            || cfg
                .get_index(scope, 2)
                .is_some_and(|p| p.is_object() && ip.strict_equals(p))
            || cfg
                .get_index(scope, 4)
                .is_some_and(|p| p.is_object() && ip.strict_equals(p))
            || cfg
                .get_index(scope, 5)
                .is_some_and(|p| p.is_object() && ip.strict_equals(p));
        if is_sub {
            crate::webidl::csp_report_d2::record_inserted_subresource_meta(scope, global, item);
        }
    };
    let res = if nargs == 1 {
        let a0 = args.get(0);
        check_subresource(scope, a0);
        orig.call(scope, this.into(), &[a0])
    } else if nargs == 2 {
        let a0 = args.get(0);
        let a1 = args.get(1);
        check_subresource(scope, a0);
        check_subresource(scope, a1);
        orig.call(scope, this.into(), &[a0, a1])
    } else {
        let fwd: Vec<Local<v8::Value>> = (0..nargs).map(|i| args.get(i)).collect();
        for &item in &fwd {
            check_subresource(scope, item);
        }
        orig.call(scope, this.into(), &fwd)
    };
    let Some(res) = res else {
        return;
    };
    if is_doc_head(scope, global, this) {
        scan_head_meta_csp(scope, global, this);
    }
    rv.set(res);
}

/// WICG Sanitizer API: `Element.prototype.setHTML` uses the default safe
/// sanitizer, which strips `<script>` context content (preventing script
/// source injection via `script.setHTML(...)`).
unsafe extern "C" fn cb_tt_set_html_wrap(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(orig) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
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

pub(super) fn install_trusted_types_sinks_ext(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    for (iface, prop) in [("Node", "textContent"), ("HTMLElement", "innerText")] {
        if let Some(proto) = get_proto_obj(scope, global, iface) {
            wrap_accessor_setter(
                scope,
                global,
                proto,
                prop,
                cb_tt_drop_script_trust_wrap,
                |_, o| o.into(),
            );
        }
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
        wrap_method(
            scope,
            global,
            el_p,
            "setAttributeNS",
            cb_tt_set_attr_ns_wrap,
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
        for m in ["append", "prepend"] {
            wrap_method(scope, global, el_p, m, cb_tt_head_insert_wrap, |s, o| {
                let a = v8::Array::new(s, 6);
                let tv = v8::Boolean::new(s, true);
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

    if let Some(node_p) = get_proto_obj(scope, global, "Node") {
        for (m, taint) in [("appendChild", true), ("insertBefore", false)] {
            wrap_method(scope, global, node_p, m, cb_tt_head_insert_wrap, |s, o| {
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
        let orig_write =
            get_prop(scope, doc_p, "write").and_then(|v| Local::<v8::Function>::try_from(v).ok());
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
    if let Some(sw_obj) = get_prop(scope, global, "navigator")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|n| get_prop(scope, n, "serviceWorker"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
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
    if let Some(tt_val) = get_prop(scope, global, "trustedTypes").filter(|v| v.is_object()) {
        if let Some(oc) =
            get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok())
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
}

unsafe extern "C" fn cb_tt_create_policy_wrap(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Some(orig) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    let fwd: Vec<Local<v8::Value>> = (0..args.length()).map(|i| args.get(i)).collect();
    let Some(sw_meta) = get_prop(scope, this, "__diting_swCspMeta")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        if let Some(iframe_csp) = get_prop(scope, this, "__diting_iframeCsp")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if args.length() < 1 {
                if let Some(res) = orig.call(scope, this.into(), &fwd) {
                    rv.set(res);
                }
                return;
            }
            let Some(name_s) = args.get(0).to_string(scope) else {
                return;
            };
            let name_rust = name_s.to_rust_string_lossy(scope);
            let names_priv = priv_key(scope, "diting.tt.createdNames");
            let is_dup = this
                .get_private(scope, names_priv)
                .and_then(|v| Local::<v8::Set>::try_from(v).ok())
                .is_some_and(|set| set.has(scope, name_s.into()).unwrap_or(false));
            let (file, line, col) = capture_js_callsite(scope);
            let doc = get_prop(scope, this, "__diting_iframeDoc")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .unwrap_or(global);
            let win = get_prop(scope, this, "__diting_iframeWin")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .unwrap_or(global);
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
                if get_prop(scope, res_obj, "blocked").is_some_and(|v| v.boolean_value(scope)) {
                    throw_type_error(
                        scope,
                        &format!(
                            "Failed to execute 'createPolicy' on 'TrustedTypePolicyFactory': Policy \"{name_rust}\" disallowed."
                        ),
                    );
                    return;
                }
            }
            let res = with_skip_doc_tt_policy_check(|| orig.call(scope, this.into(), &fwd));
            if let Some(v) = res {
                rv.set(v);
            }
            return;
        }
        seed_parser_svg_scripts_once(scope, global);
        if let Some(res) = orig.call(scope, this.into(), &fwd) {
            rv.set(res);
        }
        return;
    };
    if args.length() < 1 {
        if let Some(res) = orig.call(scope, this.into(), &fwd) {
            rv.set(res);
        }
        return;
    }
    let Some(name_s) = args.get(0).to_string(scope) else {
        return;
    };
    let name_rust = name_s.to_rust_string_lossy(scope);
    let names_priv = priv_key(scope, "diting.tt.createdNames");
    let is_dup = this
        .get_private(scope, names_priv)
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
        .is_some_and(|set| set.has(scope, name_s.into()).unwrap_or(false));
    let (file, line, col) = capture_js_callsite(scope);
    let dv = v8::Boolean::new(scope, is_dup);
    let fv = v8_str(scope, &file);
    let lv = v8::Integer::new_from_unsigned(scope, line);
    let cv = v8::Integer::new_from_unsigned(scope, col);
    let allowed = call_method(
        scope,
        sw_meta,
        "checkPolicyCreate",
        &[name_s.into(), dv.into(), fv.into(), lv.into(), cv.into()],
    )
    .is_none_or(|v| v.boolean_value(scope));
    if !allowed {
        throw_type_error(
            scope,
            &format!(
                "Failed to execute 'createPolicy' on 'TrustedTypePolicyFactory': Policy \"{name_rust}\" disallowed."
            ),
        );
        return;
    }
    let res = with_skip_doc_tt_policy_check(|| orig.call(scope, this.into(), &fwd));
    if let Some(v) = res {
        rv.set(v);
    }
}

fn reject_promise<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    reason: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let p_ctor =
        get_prop(scope, global, "Promise").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    call_method(scope, p_ctor, "reject", &[reason])
}

unsafe extern "C" fn cb_tt_sw_register_wrap(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(orig) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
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
                return;
            }
            Ok(Some(s)) => s,
            Ok(None) => return,
        };
        let uv = v8_str(scope, &url_str);
        fwd[0] = uv.into();
        let resolved = call_global(scope, global, "_resolveUrl", &[uv.into()])
            .and_then(|v| v.to_string(scope))
            .map(|s| s.to_rust_string_lossy(scope))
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
            return;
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
}
