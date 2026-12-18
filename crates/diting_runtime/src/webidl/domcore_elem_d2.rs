//! Phase D2b: Native `Element` constructor, core attributes, HTML/text
//! serialization (`innerHTML`/`outerHTML`/`innerText`), children/sibling walkers,
//! `classList`/`style`, and attribute operations (`*Attribute*`, `toggleAttribute`).

use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::crypto_keys_d1p::set_bool;
use super::domcore_elem_attr_d2::{
    cb_el_get_attr, cb_el_get_attr_names, cb_el_has_attr, cb_el_has_attrs, cb_el_rm_attr,
    cb_el_rm_attr_ns, cb_el_set_attr, cb_el_set_attr_ns, cb_el_toggle_attr, install_element_attrs,
};
pub(crate) use super::domcore_elem_attr_d2::{
    get_element_attr_native, has_element_attr_native, remove_element_attr_native,
    set_element_attr_native,
};
use super::domcore_elem_ext_d2::install_element_ext;
use super::domcore_elem_query_d2::install_element_queries_and_aria;
use super::domcore_node_d2::{
    cache_element_proto, cb_dom_nid_ctor, elem_tag_name_fast, istr, nid_i32, nid_val, ops_obj,
    v8_text_str, wrap_elem_fast_i32,
};
use super::finalize_window::{alloc_patch_slot, RawCb};
use super::htmlelem_core_d2::{build_elem_sub_ctor, def_own_hidden};
use super::svg_values_d1q::svg_dacc;

pub(crate) fn domcore_elem_external_refs() -> [RawCb; 28] {
    [
        cb_el_tag_name_get,
        cb_el_local_name_get,
        cb_el_id_get,
        cb_el_id_set,
        cb_el_class_name_get,
        cb_el_class_name_set,
        cb_el_ns_uri_get,
        cb_el_inner_html_get,
        cb_el_inner_html_set,
        cb_el_outer_html_get,
        cb_el_inner_text_get,
        cb_el_inner_text_set,
        cb_el_children_get,
        cb_el_child_elem_count_get,
        cb_el_first_last_elem_get,
        cb_el_sib_elem_get,
        cb_el_class_list_get,
        cb_el_style_get,
        cb_el_style_set,
        cb_el_get_attr,
        cb_el_set_attr,
        cb_el_set_attr_ns,
        cb_el_rm_attr,
        cb_el_rm_attr_ns,
        cb_el_get_attr_names,
        cb_el_has_attr,
        cb_el_has_attrs,
        cb_el_toggle_attr,
    ]
}

unsafe extern "C" fn cb_el_tag_name_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    if let Some(tag) = elem_tag_name_fast(scope, global, this) {
        rv.set(if tag.is_empty() {
            v8::String::empty(scope).into()
        } else {
            v8_str(scope, &tag).into()
        });
        return;
    }
    let nid = nid_val(scope, this);
    let Some(ops) = ops_obj(scope, global) else {
        return;
    };
    let raw_s = call_method(scope, ops, "op_raw_tag_name", &[nid])
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if raw_s.is_empty() {
        rv.set(v8::String::empty(scope).into());
        return;
    }
    let ns_is_html = get_prop(scope, this, "namespaceURI")
        .filter(|v| v.is_string())
        .is_some_and(|v| v.to_rust_string_lossy(scope) == "http://www.w3.org/1999/xhtml");
    let doc_is_html = get_prop(scope, this, "ownerDocument")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .map(|d| super::live_collections::is_html_document(scope, d))
        .unwrap_or(true);
    let out = if ns_is_html && doc_is_html {
        raw_s.to_ascii_uppercase()
    } else {
        raw_s
    };
    rv.set(v8_str(scope, &out).into());
}

unsafe extern "C" fn cb_el_local_name_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let lk_s = istr(scope, b"diting::elLname");
    let ln_pk = v8::Private::for_api(scope, Some(lk_s));
    if let Some(cached) = this
        .get_private(scope, ln_pk)
        .filter(|v| v.is_string())
        .or_else(|| {
            let k = istr(scope, b"_lname");
            this.get(scope, k.into()).filter(|v| v.is_string())
        })
    {
        rv.set(cached);
        return;
    }
    let raw = nid_i32(scope, this)
        .and_then(|nid| crate::dom_host::with_dom_host(scope, |h| h.raw_tag_name(nid)))
        .unwrap_or_else(|| {
            let global = scope.get_current_context().global(scope);
            let nid = nid_val(scope, this);
            ops_obj(scope, global)
                .and_then(|ops| call_method(scope, ops, "op_raw_tag_name", &[nid]))
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default()
        });
    let ln = match raw.split_once(':') {
        Some((_, right)) => right,
        None => raw.as_str(),
    };
    let lnv = if ln.is_empty() {
        v8::String::empty(scope)
    } else {
        v8_str(scope, ln)
    };
    if !ln.is_empty() {
        let _ = this.set_private(scope, ln_pk, lnv.into());
    }
    rv.set(lnv.into());
}

unsafe extern "C" fn cb_el_id_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    if let Some(nid) = nid_i32(scope, this) {
        if let Some(attr) = crate::dom_host::with_dom_host(scope, |h| h.get_attribute(nid, "id")) {
            rv.set(match attr {
                Some(s) => v8_text_str(scope, &s).into(),
                None => v8::String::empty(scope).into(),
            });
            return;
        }
    }
    let ak = istr(scope, b"id");
    let v = call_method(scope, this, "getAttribute", &[ak.into()])
        .filter(|x| x.boolean_value(scope))
        .unwrap_or_else(|| v8::String::empty(scope).into());
    rv.set(v);
}

unsafe extern "C" fn cb_el_id_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let ak = istr(scope, b"id");
    let global = scope.get_current_context().global(scope);
    super::domcore_elem_attr_d2::set_element_attr_native(
        scope,
        global,
        args.this(),
        ak.into(),
        args.get(0),
    );
}

unsafe extern "C" fn cb_el_class_name_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    if let Some(nid) = nid_i32(scope, this) {
        if let Some(attr) = crate::dom_host::with_dom_host(scope, |h| h.get_attribute(nid, "class"))
        {
            rv.set(match attr {
                Some(s) => v8_text_str(scope, &s).into(),
                None => v8::String::empty(scope).into(),
            });
            return;
        }
    }
    let ak = istr(scope, b"class");
    let v = call_method(scope, this, "getAttribute", &[ak.into()])
        .filter(|x| x.boolean_value(scope))
        .unwrap_or_else(|| v8::String::empty(scope).into());
    rv.set(v);
}

unsafe extern "C" fn cb_el_class_name_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let ak = istr(scope, b"class");
    let global = scope.get_current_context().global(scope);
    super::domcore_elem_attr_d2::set_element_attr_native(
        scope,
        global,
        args.this(),
        ak.into(),
        args.get(0),
    );
}

unsafe extern "C" fn cb_el_ns_uri_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let ns_k = istr(scope, b"_ns");
    if let Some(ns_own) = this.get(scope, ns_k.into()).filter(|v| !v.is_undefined()) {
        if ns_own.is_string()
            && Local::<v8::String>::try_from(ns_own).is_ok_and(|s| s.length() == 0)
        {
            rv.set_null();
        } else {
            rv.set(ns_own);
        }
        return;
    }
    if let Some(nid) = nid_i32(scope, this) {
        if let Some(ns_opt) = crate::dom_host::with_dom_host(scope, |h| h.namespace_uri(nid)) {
            match ns_opt {
                Some(s) if s.is_empty() => rv.set_null(),
                Some(s) => rv.set(v8_str(scope, &s).into()),
                None => rv.set(istr(scope, b"http://www.w3.org/1999/xhtml").into()),
            }
            return;
        }
    }
    let global = scope.get_current_context().global(scope);
    let nid = nid_val(scope, this);
    if let Some(ns_v) = ops_obj(scope, global)
        .and_then(|ops| call_method(scope, ops, "op_namespace_uri", &[nid]))
        .filter(|v| v.is_string())
    {
        if Local::<v8::String>::try_from(ns_v).is_ok_and(|s| s.length() == 0) {
            rv.set_null();
        } else {
            rv.set(ns_v);
        }
        return;
    }
    rv.set(istr(scope, b"http://www.w3.org/1999/xhtml").into());
}

pub(crate) fn get_element_inner_html_native<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Value>> {
    let nid = nid_val(scope, this);
    if !nid.is_number() {
        super::convert::illegal_invocation(scope);
        return None;
    }
    let cmd = v8_str(scope, "inner_html");
    let res = call_global(scope, global, "_domParse", &[cmd.into(), nid])?;
    if res.is_null_or_undefined() {
        Some(v8_str(scope, "").into())
    } else {
        Some(res)
    }
}

pub(crate) fn get_node_html_with_options_native<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    opts_val: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let nid = nid_val(scope, this);
    if !nid.is_number() {
        super::convert::illegal_invocation(scope);
        return None;
    }
    let mut serializable = false;
    let mut explicit_nids = Vec::new();
    if !opts_val.is_null_or_undefined() {
        let Ok(opts_obj) = Local::<v8::Object>::try_from(opts_val) else {
            super::convert::throw_type_error(
                scope,
                "Failed to execute 'getHTML': parameter 1 is not of type 'GetHTMLOptions'.",
            );
            return None;
        };
        serializable = get_prop(scope, opts_obj, "serializableShadowRoots")
            .is_some_and(|v| v.boolean_value(scope));
        if let Some(sr_list_v) =
            get_prop(scope, opts_obj, "shadowRoots").filter(|v| !v.is_null_or_undefined())
        {
            let Ok(sr_arr) = Local::<v8::Array>::try_from(sr_list_v) else {
                super::convert::throw_type_error(
                    scope,
                    "Failed to execute 'getHTML': 'shadowRoots' must be a sequence of ShadowRoot objects.",
                );
                return None;
            };
            let sr_ctor = get_prop(scope, global, "ShadowRoot")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok());
            for i in 0..sr_arr.length() {
                let Some(item) = sr_arr.get_index(scope, i) else {
                    continue;
                };
                let is_sr = sr_ctor
                    .is_some_and(|c| super::event_hooks_d1j::is_instance_of_ctor(scope, item, c))
                    || Local::<v8::Object>::try_from(item)
                        .ok()
                        .and_then(|o| get_prop(scope, o, "_host"))
                        .is_some_and(|v| !v.is_null_or_undefined());
                if !is_sr {
                    super::convert::throw_type_error(
                        scope,
                        "Failed to execute 'getHTML': 'shadowRoots' member is not a ShadowRoot.",
                    );
                    return None;
                }
                if let Some(rn) = Local::<v8::Object>::try_from(item)
                    .ok()
                    .and_then(|o| crate::dom_wrapper::dom_node_nid(scope, o))
                    .and_then(|n| u32::try_from(n).ok())
                {
                    explicit_nids.push(rn.to_string());
                }
            }
        }
    }
    let cmd = v8_str(scope, "get_html");
    let arg2 = v8_str(
        scope,
        &format!("{}|{}", u8::from(serializable), explicit_nids.join(",")),
    );
    let res = call_global(scope, global, "_domParse", &[cmd.into(), nid, arg2.into()])?;
    if res.is_null_or_undefined() {
        Some(v8_str(scope, "").into())
    } else {
        Some(res)
    }
}

unsafe extern "C" fn cb_el_inner_html_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    if let Some(res) = get_element_inner_html_native(scope, global, args.this()) {
        rv.set(res);
    }
}

pub(crate) fn set_element_inner_html_native(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    html_s: Local<'_, v8::String>,
) {
    set_element_html_native_with_cmd(scope, global, this, html_s, "set_inner_html");
}

pub(crate) fn set_element_html_native_with_cmd(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    html_s: Local<'_, v8::String>,
    cmd_name: &str,
) {
    let nid = nid_val(scope, this);
    if !nid.is_number() {
        super::convert::illegal_invocation(scope);
        return;
    }
    let Some(ops) = ops_obj(scope, global) else {
        return;
    };
    let is_tpl = nid
        .int32_value(scope)
        .and_then(|ni| {
            crate::dom_host::with_dom_host(scope, |h| h.tag_name_for_doc(ni, true) == "TEMPLATE")
        })
        .unwrap_or_else(|| {
            call_method(scope, ops, "op_tag_name", &[nid])
                .and_then(|v| v.to_string(scope))
                .is_some_and(|s| s.to_rust_string_lossy(scope) == "TEMPLATE")
        });
    if is_tpl {
        if let Some(cnt) =
            get_prop(scope, this, "content").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let cnid = nid_val(scope, cnt);
            let cmd = v8_str(scope, cmd_name);
            let _ = call_global(scope, global, "_dom", &[cmd.into(), cnid, html_s.into()]);
        }
        return;
    }
    let has_mo = get_prop(scope, global, "__moCount").is_some_and(|v| v.boolean_value(scope));
    let old_children = if has_mo {
        call_method(scope, ops, "op_child_nodes", &[nid])
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            .unwrap_or_else(|| v8::Array::new(scope, 0))
    } else {
        v8::Array::new(scope, 0)
    };
    let had_frames = get_prop(scope, global, "length")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0)
        > 0
        || get_prop(scope, global, "__diting_iframeDocCount")
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(0)
            > 0;
    let pre_scan = if had_frames {
        call_global(scope, global, "_scanSubtree", &[nid])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    } else {
        None
    };

    let cmd = v8_str(scope, cmd_name);
    let Some(ndr_v) = call_global(
        scope,
        global,
        "_domParse",
        &[cmd.into(), nid, html_s.into()],
    ) else {
        return;
    };
    if let Ok(ndr) = Local::<v8::Object>::try_from(ndr_v) {
        if let Some(nd) = get_prop(scope, ndr, "nd").filter(|v| v.is_array()) {
            let _ = call_global(scope, global, "_namedDelta", &[nd]);
        }
        if let Some(sc) = get_prop(scope, ndr, "sc").filter(|v| v.is_array()) {
            super::domcore_sub_d2::enqueue_slotchange_nids(scope, global, sc);
        }
    }
    if let Some(ps) = pre_scan {
        if let Some(e_arr) =
            get_prop(scope, ps, "e").and_then(|v| Local::<v8::Array>::try_from(v).ok())
        {
            if e_arr.length() > 1 {
                let sliced = v8::Array::new(scope, (e_arr.length() - 1) as i32);
                for i in 1..e_arr.length() {
                    if let Some(ev) = e_arr.get_index(scope, i) {
                        sliced.set_index(scope, i - 1, ev);
                    }
                }
                let payload = v8::Object::new(scope);
                set_prop(scope, payload, "e", sliced.into());
                let _ = call_global(
                    scope,
                    global,
                    "__diting_pruneRemovedFrames",
                    &[payload.into()],
                );
            }
        }
    }

    let scan_ok = call_global(scope, global, "_scanSubtree", &[nid])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .filter(|o| get_prop(scope, *o, "s").is_some_and(|v| v.is_array()));
    let sc_arg: Local<v8::Value> = scan_ok
        .map(|s| s.into())
        .unwrap_or_else(|| v8::null(scope).into());
    let in_doc = call_global(scope, global, "_nodeInDocument", &[this.into()])
        .is_some_and(|v| v.boolean_value(scope));
    let bf = v8::Boolean::new(scope, false);
    let bt = v8::Boolean::new(scope, true);
    if !in_doc {
        if let Some(sc) = scan_ok {
            if get_prop(scope, sc, "f")
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                .is_some_and(|a| a.length() > 0)
            {
                super::domcore_scan_d2::register_iframes_in_host(
                    scope,
                    global,
                    this.into(),
                    sc.into(),
                );
            }
            if super::domcore_scan_d2::in_iframe_doc_root(scope, this.into()) {
                let l_arg = get_prop(scope, sc, "l").unwrap_or_else(|| v8::undefined(scope).into());
                let y_arg = get_prop(scope, sc, "y").unwrap_or_else(|| v8::undefined(scope).into());
                let _ = call_global(
                    scope,
                    global,
                    "__prepareInsertedStylesheetLinksIn",
                    &[this.into(), bt.into(), l_arg],
                );
                let _ = call_global(
                    scope,
                    global,
                    "__prepareInsertedStylesIn",
                    &[this.into(), bt.into(), y_arg],
                );
            }
        }
        let _ = call_global(
            scope,
            global,
            "__upgradeCustomElementsIn",
            &[this.into(), bf.into(), sc_arg],
        );
    } else {
        super::domcore_scan_d2::register_iframes_in_host(scope, global, this.into(), sc_arg);
        let _ = call_global(
            scope,
            global,
            "__upgradeCustomElementsIn",
            &[this.into(), bf.into(), sc_arg],
        );
        let l_arg = scan_ok
            .and_then(|s| get_prop(scope, s, "l"))
            .unwrap_or_else(|| v8::undefined(scope).into());
        let y_arg = scan_ok
            .and_then(|s| get_prop(scope, s, "y"))
            .unwrap_or_else(|| v8::undefined(scope).into());
        let _ = call_global(
            scope,
            global,
            "__prepareInsertedStylesheetLinksIn",
            &[this.into(), bt.into(), l_arg],
        );
        let _ = call_global(
            scope,
            global,
            "__prepareInsertedStylesIn",
            &[this.into(), bt.into(), y_arg],
        );
        let _ = call_global(
            scope,
            global,
            "_scheduleAnimationCheck",
            &[this.into(), bt.into()],
        );
    }
    if get_prop(scope, global, "__moCount").is_some_and(|v| v.boolean_value(scope)) {
        let new_children = call_method(scope, ops, "op_child_nodes", &[nid])
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            .unwrap_or_else(|| v8::Array::new(scope, 0));
        let cl = v8_str(scope, "childList");
        let _ = call_global(
            scope,
            global,
            "__notifyMutation",
            &[cl.into(), nid, new_children.into(), old_children.into()],
        );
    }
    super::dom_shims_d1d::on_details_inserted_subtree(scope, global, this, true);
}

unsafe extern "C" fn cb_el_inner_html_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let val = args.get(0);
    let html_s = if val.is_null() {
        v8_str(scope, "")
    } else {
        let Some(s) = val.to_string(scope) else {
            return;
        };
        s
    };
    let global = scope.get_current_context().global(scope);
    super::domcore_node_d2::maybe_mark_parser_script_started_before_mutation(
        scope,
        global,
        args.this(),
    );
    set_element_inner_html_native(scope, global, args.this(), html_s);
}

unsafe extern "C" fn cb_el_outer_html_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let cmd = v8_str(scope, "outer_html");
    let nid = nid_val(scope, args.this());
    let Some(res) = call_global(scope, global, "_domParse", &[cmd.into(), nid]) else {
        return;
    };
    if res.is_null_or_undefined() {
        rv.set(v8_str(scope, "").into());
    } else {
        rv.set(res);
    }
}

unsafe extern "C" fn cb_el_inner_text_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    let ok = {
        v8::tc_scope!(let tc, scope);
        let res = (|| -> Option<Local<v8::Value>> {
            let nid = nid_val(tc, this);
            if !nid.is_null_or_undefined() {
                let ni = nid.int32_value(tc).unwrap_or(0);
                let ni_s = ni.to_string();
                let nat_opt = match crate::dom_host::with_dom_host(tc, |h| {
                    h.dom_raw("inner_text", &ni_s, "")
                }) {
                    Some(ns) => (!ns.is_empty() && ns != "null").then(|| v8_text_str(tc, &ns)),
                    None => {
                        let cmd = v8_str(tc, "inner_text");
                        let a1 = v8_str(tc, &ni_s);
                        let a2 = v8::String::empty(tc);
                        call_global(tc, global, "_domRaw", &[cmd.into(), a1.into(), a2.into()])
                            .filter(|v| v.boolean_value(tc))
                            .and_then(|v| v.to_string(tc))
                            .filter(|s| {
                                let ns = s.to_rust_string_lossy(tc);
                                !ns.is_empty() && ns != "null"
                            })
                    }
                };
                if let Some(nat) = nat_opt {
                    if let Some(parsed) = v8::json::parse(tc, nat) {
                        return Some(parsed);
                    }
                }
            }
            if call_global(tc, global, "_innerTextDisplay", &[this.into()])
                .and_then(|v| v.to_string(tc))
                .is_some_and(|s| s.to_rust_string_lossy(tc) == "none")
            {
                return get_prop(tc, this, "textContent");
            }
            if !call_global(tc, global, "_nodeInDocument", &[this.into()])
                .is_some_and(|v| v.boolean_value(tc))
            {
                return get_prop(tc, this, "textContent");
            }
            let cs = call_global(tc, global, "_itCascade", &[this.into()])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok());
            let style_o =
                get_prop(tc, this, "style").and_then(|v| Local::<v8::Object>::try_from(v).ok());
            let tt0 = cs
                .and_then(|c| get_prop(tc, c, "text-transform"))
                .filter(|v| v.is_string())
                .or_else(|| {
                    style_o
                        .and_then(|s| get_prop(tc, s, "textTransform"))
                        .filter(|v| v.boolean_value(tc))
                });
            let ws_s = cs
                .and_then(|c| get_prop(tc, c, "white-space"))
                .filter(|v| v.is_string() && v.boolean_value(tc))
                .or_else(|| {
                    style_o
                        .and_then(|s| get_prop(tc, s, "whiteSpace"))
                        .filter(|v| v.boolean_value(tc))
                })
                .and_then(|v| v.to_string(tc))
                .map(|s| s.to_rust_string_lossy(tc))
                .unwrap_or_default();
            let st = v8::Object::new(tc);
            set_bool(tc, st, "hidden", false);
            let ln_v = get_prop(tc, this, "localName").unwrap_or_else(|| v8_str(tc, "").into());
            let in_pre_tags = get_prop(tc, global, "_IT_PRE_TAGS")
                .and_then(|v| Local::<v8::Set>::try_from(v).ok())
                .and_then(|set| set.has(tc, ln_v))
                .unwrap_or(false);
            let is_pre_nl = if !ws_s.is_empty() {
                matches!(
                    ws_s.as_str(),
                    "pre" | "pre-wrap" | "pre-line" | "break-spaces"
                )
            } else {
                in_pre_tags
            };
            let is_pre_sp = if !ws_s.is_empty() {
                matches!(ws_s.as_str(), "pre" | "pre-wrap" | "break-spaces")
            } else {
                in_pre_tags
            };
            set_bool(tc, st, "pre", is_pre_sp);
            set_bool(tc, st, "preNl", is_pre_nl);
            if let Some(tt) = tt0 {
                set_prop(tc, st, "tt", tt);
            }
            let out = v8::Array::new(tc, 0);
            if let Some(kids) =
                get_prop(tc, this, "childNodes").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let klen = get_prop(tc, kids, "length")
                    .and_then(|v| v.uint32_value(tc))
                    .unwrap_or(0);
                for i in 0..klen {
                    if let Some(kv) = kids.get_index(tc, i) {
                        let _ = call_global(
                            tc,
                            global,
                            "_innerTextCollect",
                            &[kv, out.into(), st.into()],
                        );
                    }
                }
            }
            let olen = out.length();
            if olen == 0 {
                return Some(v8_str(tc, "").into());
            }
            let mut pieces: Vec<(String, bool, bool, bool)> = Vec::with_capacity(olen as usize);
            for i in 0..olen {
                if let Some(po) = out
                    .get_index(tc, i)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let p_pre = get_prop(tc, po, "pre").is_some_and(|v| v.boolean_value(tc));
                    let p_nl = get_prop(tc, po, "preNl").is_some_and(|v| v.boolean_value(tc));
                    let p_sep = get_prop(tc, po, "sep").is_some_and(|v| v.boolean_value(tc));
                    if let Some(ps) = get_prop(tc, po, "s").and_then(|v| v.to_string(tc)) {
                        pieces.push((ps.to_rust_string_lossy(tc), p_pre, p_nl, p_sep));
                    }
                }
            }
            while let Some(first) = pieces.first_mut() {
                if first.3 {
                    pieces.remove(0);
                    continue;
                }
                if !first.1 && !first.2 {
                    let t = first.0.trim_start_matches([' ', '\t']).to_string();
                    if t.is_empty() {
                        pieces.remove(0);
                        continue;
                    }
                    first.0 = t;
                }
                break;
            }
            while let Some(last) = pieces.last_mut() {
                if last.3 {
                    pieces.pop();
                    continue;
                }
                if !last.1 && !last.2 {
                    let t = last.0.trim_end_matches([' ', '\t']).to_string();
                    if t.is_empty() {
                        pieces.pop();
                        continue;
                    }
                    last.0 = t;
                }
                break;
            }
            let mut acc = String::new();
            for (s, _, _, _) in pieces {
                acc.push_str(&s);
            }
            Some(v8_str(tc, &acc).into())
        })();
        if tc.has_caught() {
            tc.reset();
            None
        } else {
            res
        }
    };
    if let Some(v) = ok.or_else(|| get_prop(scope, this, "textContent")) {
        rv.set(v);
    }
}

unsafe extern "C" fn cb_el_inner_text_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let val = args.get(0);
    let raw_s = if val.is_undefined() {
        "undefined".to_string()
    } else if val.is_null() {
        String::new()
    } else {
        let Some(s) = val.to_string(scope) else {
            return;
        };
        s.to_rust_string_lossy(scope)
    };
    if !raw_s.contains('\n') && !raw_s.contains('\r') {
        let sv = v8_str(scope, &raw_s);
        set_prop(scope, this, "textContent", sv.into());
        return;
    }
    let global = scope.get_current_context().global(scope);
    let doc = get_prop(scope, this, "ownerDocument")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .or_else(|| {
            get_prop(scope, global, "document").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        });
    let Some(doc) = doc else {
        let sv = v8_str(scope, &raw_s);
        set_prop(scope, this, "textContent", sv.into());
        return;
    };
    let Some(frag) = super::inner_text_d1i::build_rendered_text_fragment(scope, doc, &raw_s) else {
        return;
    };
    let emp = v8_str(scope, "");
    set_prop(scope, this, "textContent", emp.into());
    let _ = call_method(scope, this, "appendChild", &[frag.into()]);
}

unsafe extern "C" fn cb_el_children_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    if let Some(col) =
        super::live_collections::get_or_create_live_children(scope, global, args.this())
    {
        rv.set(col);
    }
}

pub(crate) fn elem_nav_op(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    mode: i32,
) -> Option<i32> {
    let nid = nid_val(scope, el);
    if nid.is_null_or_undefined() {
        return None;
    }
    if let Some(nid_i) = nid.is_number().then(|| nid.int32_value(scope)).flatten() {
        if let Some(res) = crate::dom_host::with_dom_host(scope, |h| {
            let default = if matches!(mode, 0 | 3) { 0 } else { -1 };
            if nid_i < 0 {
                return default;
            }
            const CAP: usize = 1_000_000;
            match mode {
                0 => {
                    let mut cnt = 0i32;
                    let mut c = h.first_child(nid_i);
                    for _ in 0..CAP {
                        if c < 0 {
                            break;
                        }
                        if h.node_type(c) == 1 {
                            cnt += 1;
                        }
                        c = h.next_sibling(c);
                    }
                    cnt
                }
                1 | 3 => {
                    let mut c = h.first_child(nid_i);
                    for _ in 0..CAP {
                        if c < 0 {
                            break;
                        }
                        if h.node_type(c) == 1 {
                            return if mode == 3 { 1 } else { c };
                        }
                        c = h.next_sibling(c);
                    }
                    default
                }
                2 => {
                    let mut c = h.last_child(nid_i);
                    for _ in 0..CAP {
                        if c < 0 {
                            break;
                        }
                        if h.node_type(c) == 1 {
                            return c;
                        }
                        c = h.prev_sibling(c);
                    }
                    -1
                }
                4 => {
                    let mut c = h.next_sibling(nid_i);
                    for _ in 0..CAP {
                        if c < 0 {
                            break;
                        }
                        if h.node_type(c) == 1 {
                            return c;
                        }
                        c = h.next_sibling(c);
                    }
                    -1
                }
                5 => {
                    let mut c = h.prev_sibling(nid_i);
                    for _ in 0..CAP {
                        if c < 0 {
                            break;
                        }
                        if h.node_type(c) == 1 {
                            return c;
                        }
                        c = h.prev_sibling(c);
                    }
                    -1
                }
                _ => default,
            }
        }) {
            return Some(res);
        }
    }
    let ops = ops_obj(scope, global)?;
    let mv = v8::Integer::new(scope, mode);
    call_method(scope, ops, "op_element_nav", &[nid, mv.into()])?.int32_value(scope)
}

unsafe extern "C" fn cb_el_child_elem_count_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    if let Some(count) = elem_nav_op(scope, global, args.this(), 0) {
        rv.set(v8::Integer::new(scope, count.max(0)).into());
        return;
    }
    if let Some(ch) =
        get_prop(scope, args.this(), "children").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(l) = get_prop(scope, ch, "length") {
            rv.set(l);
            return;
        }
    }
    rv.set(v8::Integer::new(scope, 0).into());
}

// data: 0 = firstElementChild, 1 = lastElementChild
pub(crate) unsafe extern "C" fn cb_el_first_last_elem_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let last = args.data().int32_value(scope).unwrap_or(0) != 0;
    let global = scope.get_current_context().global(scope);
    let mode = if last { 2 } else { 1 };
    if let Some(child_id) = elem_nav_op(scope, global, args.this(), mode) {
        if child_id >= 0 {
            let w = wrap_elem_fast_i32(scope, global, child_id);
            if w.boolean_value(scope) {
                rv.set(w);
                return;
            }
        }
        rv.set_null();
        return;
    }
    let Some(ch) = get_prop(scope, args.this(), "children")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        rv.set_null();
        return;
    };
    let hit = if !last {
        ch.get_index(scope, 0).filter(|v| v.boolean_value(scope))
    } else {
        let len = get_prop(scope, ch, "length")
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0);
        if len > 0 {
            ch.get_index(scope, len - 1)
                .filter(|v| v.boolean_value(scope))
        } else {
            None
        }
    };
    if let Some(h) = hit {
        rv.set(h);
    } else {
        rv.set_null();
    }
}

// data: 0 = nextElementSibling, 1 = previousElementSibling
unsafe extern "C" fn cb_el_sib_elem_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let prev = args.data().int32_value(scope).unwrap_or(0) != 0;
    let global = scope.get_current_context().global(scope);
    let mode = if prev { 5 } else { 4 };
    if let Some(sib_id) = elem_nav_op(scope, global, args.this(), mode) {
        if sib_id >= 0 {
            let w = wrap_elem_fast_i32(scope, global, sib_id);
            if w.boolean_value(scope) {
                rv.set(w);
                return;
            }
        }
        rv.set_null();
        return;
    }
    let step = if !prev {
        "nextSibling"
    } else {
        "previousSibling"
    };
    let mut cur =
        get_prop(scope, args.this(), step).and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let mut steps = 0usize;
    while let Some(s) = cur {
        if steps >= 262_144 || ((steps & 0x3ff) == 0 && scope.is_execution_terminating()) {
            break;
        }
        steps += 1;
        if get_prop(scope, s, "nodeType").and_then(|v| v.int32_value(scope)) == Some(1) {
            rv.set(s.into());
            return;
        }
        cur = get_prop(scope, s, step)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .filter(|next| !next.strict_equals(s.into()));
    }
    rv.set_null();
}

unsafe extern "C" fn cb_el_class_list_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    if let Some(cl) = get_prop(scope, this, "_classList").filter(|v| v.boolean_value(scope)) {
        rv.set(cl);
        return;
    }
    let global = scope.get_current_context().global(scope);
    if let Some(dtl) = get_prop(scope, global, "DOMTokenList")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let ck = v8_str(scope, "class");
        if let Some(inst) = dtl.new_instance(scope, &[this.into(), ck.into()]) {
            def_own_hidden(scope, this, "_classList", inst.into());
            rv.set(inst.into());
        }
    }
}

unsafe extern "C" fn cb_el_style_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    if let Some(s) = get_prop(scope, this, "_style").filter(|v| !v.is_undefined()) {
        rv.set(s);
        return;
    }
    let global = scope.get_current_context().global(scope);
    if let Some(decl) = call_global(scope, global, "_newCssDecl", &[this.into()]) {
        if let Some(prox) = call_global(scope, global, "_styleProxy", &[decl]) {
            def_own_hidden(scope, this, "_style", prox);
            rv.set(prox);
        }
    }
}

unsafe extern "C" fn cb_el_style_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let val = args.get(0);
    let css_s = if val.is_null_or_undefined() {
        v8_str(scope, "")
    } else {
        let Some(s) = val.to_string(scope) else {
            return;
        };
        s
    };
    if let Some(st) =
        get_prop(scope, this, "style").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        set_prop(scope, st, "cssText", css_s.into());
    }
    let sk = v8_str(scope, "style");
    if call_method(scope, this, "getAttribute", &[sk.into()]).is_some_and(|v| v.is_null()) {
        let emp = v8_str(scope, "");
        let _ = call_method(scope, this, "setAttribute", &[sk.into(), emp.into()]);
    }
}

// ---------- Installer -------------------------------------------------------

pub(crate) fn install_element<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    node_ctor: Local<'_, v8::Function>,
) -> Option<(Local<'s, v8::Function>, Local<'s, v8::Object>)> {
    let el_ns = v8_str(scope, "Element");
    let elslot = alloc_patch_slot(scope, global, el_ns.into());
    let (el_ctor, ep) = build_elem_sub_ctor(
        scope,
        global,
        "Element",
        node_ctor,
        cb_dom_nid_ctor,
        Some(elslot),
    )?;

    svg_dacc(scope, ep, "tagName", cb_el_tag_name_get, None, None);
    svg_dacc(scope, ep, "localName", cb_el_local_name_get, None, None);
    svg_dacc(scope, ep, "id", cb_el_id_get, Some(cb_el_id_set), None);
    svg_dacc(
        scope,
        ep,
        "className",
        cb_el_class_name_get,
        Some(cb_el_class_name_set),
        None,
    );
    svg_dacc(scope, ep, "namespaceURI", cb_el_ns_uri_get, None, None);
    svg_dacc(
        scope,
        ep,
        "innerHTML",
        cb_el_inner_html_get,
        Some(cb_el_inner_html_set),
        None,
    );
    svg_dacc(scope, ep, "outerHTML", cb_el_outer_html_get, None, None);
    svg_dacc(
        scope,
        ep,
        "innerText",
        cb_el_inner_text_get,
        Some(cb_el_inner_text_set),
        None,
    );
    svg_dacc(scope, ep, "children", cb_el_children_get, None, None);
    svg_dacc(
        scope,
        ep,
        "childElementCount",
        cb_el_child_elem_count_get,
        None,
        None,
    );
    let i0 = v8::Integer::new(scope, 0);
    let i1 = v8::Integer::new(scope, 1);
    svg_dacc(
        scope,
        ep,
        "firstElementChild",
        cb_el_first_last_elem_get,
        None,
        Some(i0.into()),
    );
    svg_dacc(
        scope,
        ep,
        "lastElementChild",
        cb_el_first_last_elem_get,
        None,
        Some(i1.into()),
    );
    svg_dacc(
        scope,
        ep,
        "nextElementSibling",
        cb_el_sib_elem_get,
        None,
        Some(i0.into()),
    );
    svg_dacc(
        scope,
        ep,
        "previousElementSibling",
        cb_el_sib_elem_get,
        None,
        Some(i1.into()),
    );
    svg_dacc(scope, ep, "classList", cb_el_class_list_get, None, None);
    svg_dacc(
        scope,
        ep,
        "style",
        cb_el_style_get,
        Some(cb_el_style_set),
        None,
    );

    install_element_attrs(scope, ep);
    install_element_queries_and_aria(scope, global, ep);
    cache_element_proto(scope, global, ep);
    set_prop(scope, global, "Element", el_ctor.into());
    install_element_ext(scope, global, ep);
    Some((el_ctor, ep))
}
