//! Phase D2b: Native `Element` constructor, core attributes, HTML/text
//! serialization (`innerHTML`/`outerHTML`/`innerText`), children/sibling walkers,
//! `classList`/`style`, and attribute operations (`*Attribute*`, `toggleAttribute`).

use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::bootstrap_d2::bump_mutation_epoch;
use super::crypto_keys_d1p::set_bool;
use super::domcore_elem_ext_d2::{install_element_ext, popover_type_maybe_changed};
use super::domcore_elem_query_d2::install_element_queries_and_aria;
use super::domcore_node_d2::{cache_element_proto, cb_dom_nid_ctor, nid_val, ops_obj, wrap_elem};
use super::finalize_window::{alloc_patch_slot, RawCb};
use super::htmlelem_core_d2::{build_elem_sub_ctor, def_own_hidden};
use super::svg_values_d1q::{svg_dacc, svg_dmth};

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
    let global = scope.get_current_context().global(scope);
    let nid = nid_val(scope, args.this());
    let Some(ops) = ops_obj(scope, global) else {
        return;
    };
    let Some(raw) = call_method(scope, ops, "op_tag_name", &[nid]) else {
        return;
    };
    let v = if raw.boolean_value(scope) {
        raw
    } else {
        v8_str(scope, "").into()
    };
    rv.set(v);
}

unsafe extern "C" fn cb_el_local_name_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    if let Some(cached) = get_prop(scope, this, "_lname").filter(|v| !v.is_undefined()) {
        rv.set(cached);
        return;
    }
    let Some(tv) = get_prop(scope, this, "tagName") else {
        return;
    };
    let tag = if tv.boolean_value(scope) {
        tv.to_string(scope)
            .map(|s| s.to_rust_string_lossy(scope))
            .unwrap_or_default()
    } else {
        String::new()
    };
    let ln = if let Some(first) = tag.chars().next() {
        if first.to_lowercase().to_string() == first.to_string() {
            tag
        } else {
            tag.to_lowercase()
        }
    } else {
        String::new()
    };
    let lnv = v8_str(scope, &ln);
    if !ln.is_empty() {
        def_own_hidden(scope, this, "_lname", lnv.into());
    }
    rv.set(lnv.into());
}

unsafe extern "C" fn cb_el_id_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let ak = v8_str(scope, "id");
    let v = call_method(scope, args.this(), "getAttribute", &[ak.into()])
        .filter(|x| x.boolean_value(scope))
        .unwrap_or_else(|| v8_str(scope, "").into());
    rv.set(v);
}

unsafe extern "C" fn cb_el_id_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let ak = v8_str(scope, "id");
    let _ = call_method(
        scope,
        args.this(),
        "setAttribute",
        &[ak.into(), args.get(0)],
    );
}

unsafe extern "C" fn cb_el_class_name_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let ak = v8_str(scope, "class");
    let v = call_method(scope, args.this(), "getAttribute", &[ak.into()])
        .filter(|x| x.boolean_value(scope))
        .unwrap_or_else(|| v8_str(scope, "").into());
    rv.set(v);
}

unsafe extern "C" fn cb_el_class_name_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let ak = v8_str(scope, "class");
    let _ = call_method(
        scope,
        args.this(),
        "setAttribute",
        &[ak.into(), args.get(0)],
    );
}

unsafe extern "C" fn cb_el_ns_uri_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let empty_s = v8_str(scope, "");
    if let Some(ns_own) = get_prop(scope, this, "_ns").filter(|v| !v.is_undefined()) {
        if ns_own.strict_equals(empty_s.into()) {
            rv.set_null();
        } else {
            rv.set(ns_own);
        }
        return;
    }
    let global = scope.get_current_context().global(scope);
    let nid = nid_val(scope, this);
    if let Some(ns_v) = ops_obj(scope, global)
        .and_then(|ops| call_method(scope, ops, "op_namespace_uri", &[nid]))
        .filter(|v| v.is_string())
    {
        if ns_v.strict_equals(empty_s.into()) {
            rv.set_null();
        } else {
            rv.set(ns_v);
        }
        return;
    }
    rv.set(v8_str(scope, "http://www.w3.org/1999/xhtml").into());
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
                    .and_then(|o| get_prop(scope, o, "_nid"))
                    .and_then(|v| v.uint32_value(scope))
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
    let is_tpl = call_method(scope, ops, "op_tag_name", &[nid])
        .and_then(|v| v.to_string(scope))
        .is_some_and(|s| s.to_rust_string_lossy(scope) == "TEMPLATE");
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
                let _ = call_global(
                    scope,
                    global,
                    "_registerIframesIn",
                    &[this.into(), sc.into()],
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
        let _ = call_global(scope, global, "_registerIframesIn", &[this.into(), sc_arg]);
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
}

unsafe extern "C" fn cb_el_inner_html_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let val = args.get(0);
    let html_s = if val.is_null_or_undefined() {
        v8_str(scope, "")
    } else {
        let Some(s) = val.to_string(scope) else {
            return;
        };
        s
    };
    let global = scope.get_current_context().global(scope);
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
                let cmd = v8_str(tc, "inner_text");
                let a1 = v8_str(tc, &ni.to_string());
                let a2 = v8_str(tc, "");
                if let Some(nat) =
                    call_global(tc, global, "_domRaw", &[cmd.into(), a1.into(), a2.into()])
                        .filter(|v| v.boolean_value(tc))
                        .and_then(|v| v.to_string(tc))
                {
                    let ns = nat.to_rust_string_lossy(tc);
                    if !ns.is_empty() && ns != "null" {
                        if let Some(parsed) = v8::json::parse(tc, nat) {
                            return Some(parsed);
                        }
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
            let is_pre = in_pre_tags || ws_s.starts_with("pre") || ws_s == "break-spaces";
            set_bool(tc, st, "pre", is_pre);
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
            let mut acc = String::new();
            let mut first_pre = false;
            let mut last_pre = false;
            for i in 0..olen {
                if let Some(po) = out
                    .get_index(tc, i)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let p_pre = get_prop(tc, po, "pre").is_some_and(|v| v.boolean_value(tc));
                    if i == 0 {
                        first_pre = p_pre;
                    }
                    if i + 1 == olen {
                        last_pre = p_pre;
                    }
                    if let Some(ps) = get_prop(tc, po, "s").and_then(|v| v.to_string(tc)) {
                        acc.push_str(&ps.to_rust_string_lossy(tc));
                    }
                }
            }
            let trim_chars = [' ', '\t', '\r', '\n'];
            let mut slice: &str = &acc;
            if !first_pre {
                slice = slice.trim_start_matches(trim_chars);
            }
            if !last_pre {
                slice = slice.trim_end_matches(trim_chars);
            }
            Some(v8_str(tc, slice).into())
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
    let val = args.get(0);
    let sv = if val.is_undefined() {
        v8_str(scope, "undefined")
    } else if val.is_null() {
        v8_str(scope, "")
    } else {
        let Some(s) = val.to_string(scope) else {
            return;
        };
        s
    };
    set_prop(scope, args.this(), "textContent", sv.into());
}

unsafe extern "C" fn cb_el_children_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let nid = nid_val(scope, args.this());
    let arr = v8::Array::new(scope, 0);
    if let Some(ids) = ops_obj(scope, global)
        .and_then(|ops| call_method(scope, ops, "op_element_children", &[nid]))
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        let mut out_i = 0u32;
        for i in 0..ids.length() {
            if let Some(id_v) = ids.get_index(scope, i) {
                let w = wrap_elem(scope, global, id_v);
                if w.boolean_value(scope) {
                    arr.set_index(scope, out_i, w);
                    out_i += 1;
                }
            }
        }
    }
    if let Some(col) = call_global(scope, global, "__diting_mkCollection", &[arr.into()]) {
        rv.set(col);
    }
}

unsafe extern "C" fn cb_el_child_elem_count_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if let Some(ch) =
        get_prop(scope, args.this(), "children").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(l) = get_prop(scope, ch, "length") {
            rv.set(l);
        }
    }
}

// data: 0 = firstElementChild, 1 = lastElementChild
pub(crate) unsafe extern "C" fn cb_el_first_last_elem_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let last = args.data().int32_value(scope).unwrap_or(0) != 0;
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
    let step = if args.data().int32_value(scope).unwrap_or(0) == 0 {
        "nextSibling"
    } else {
        "previousSibling"
    };
    let mut cur =
        get_prop(scope, args.this(), step).and_then(|v| Local::<v8::Object>::try_from(v).ok());
    while let Some(s) = cur {
        if get_prop(scope, s, "nodeType").and_then(|v| v.int32_value(scope)) == Some(1) {
            rv.set(s.into());
            return;
        }
        cur = get_prop(scope, s, step).and_then(|v| Local::<v8::Object>::try_from(v).ok());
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

// ---------- Attribute methods -----------------------------------------------

#[inline]
fn resolve_elem_global<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
) -> Local<'s, v8::Object> {
    if ops_obj(scope, global)
        .and_then(|ops| get_prop(scope, ops, "op_get_attribute"))
        .is_some_and(|v| v.is_function())
    {
        return v8::Local::new(scope, global);
    }
    this.get_creation_context(scope)
        .map(|ctx| ctx.global(scope))
        .unwrap_or_else(|| v8::Local::new(scope, global))
}

pub(crate) fn get_element_attr_native<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    n_arg: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let global = resolve_elem_global(scope, global, this);
    let ops = ops_obj(scope, global)?;
    let nid = nid_val(scope, this);
    let v = call_method(scope, ops, "op_get_attribute", &[nid, n_arg])?;
    if v.is_null() {
        if let Some(ln) = call_global(scope, global, "_htmlAttrName", &[this.into(), n_arg])
            .filter(|x| !x.strict_equals(n_arg))
        {
            if let Some(v2) = call_method(scope, ops, "op_get_attribute", &[nid, ln]) {
                return Some(v2);
            }
        }
    }
    Some(v)
}

pub(crate) fn has_element_attr_native(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    n_arg: Local<'_, v8::Value>,
) -> bool {
    get_element_attr_native(scope, global, this, n_arg).is_some_and(|v| !v.is_null_or_undefined())
}

unsafe extern "C" fn cb_el_get_attr(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let n_arg = args.get(0);
    let global = scope.get_current_context().global(scope);
    match get_element_attr_native(scope, global, this, n_arg) {
        Some(v) => rv.set(v),
        None => rv.set_null(),
    }
}

fn handle_attr_op_result(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    ar_v: Local<'_, v8::Value>,
    check_nd: bool,
) -> Option<Local<'static, v8::Object>> {
    let Ok(ar) = Local::<v8::Object>::try_from(ar_v) else {
        return None;
    };
    if check_nd {
        if let Some(nd) = get_prop(scope, ar, "nd").filter(|v| v.is_array()) {
            let _ = call_global(scope, global, "_namedDelta", &[nd]);
        }
    }
    if let Some(ce) = get_prop(scope, ar, "ce").and_then(|v| Local::<v8::Array>::try_from(v).ok()) {
        let u = v8::undefined(scope);
        let a1 = ce.get_index(scope, 1).unwrap_or_else(|| u.into());
        let a2 = ce.get_index(scope, 2).unwrap_or_else(|| u.into());
        let a3 = ce.get_index(scope, 3).unwrap_or_else(|| u.into());
        let a4 = ce.get_index(scope, 4).unwrap_or_else(|| u.into());
        let _ = call_global(
            scope,
            global,
            "__diting_ceAttrInvoke",
            &[this.into(), a1, a2, a3, a4],
        );
    }
    if get_prop(scope, ar, "mo").is_some_and(|v| v.boolean_value(scope)) {
        let _ = call_global(scope, global, "__moArm", &[]);
    }
    if let Some(sc) = get_prop(scope, ar, "sc").filter(|v| v.is_array()) {
        super::domcore_sub_d2::enqueue_slotchange_nids(scope, global, sc);
    }
    None
}

pub(crate) fn set_element_attr_native(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    name_arg: Local<'_, v8::Value>,
    val_arg: Local<'_, v8::Value>,
) {
    let global = resolve_elem_global(scope, global, this);
    let Some(n_v) = call_global(scope, global, "_htmlAttrName", &[this.into(), name_arg])
        .and_then(|v| v.to_string(scope))
    else {
        return;
    };
    let Some(val_s) = val_arg.to_string(scope) else {
        return;
    };
    let n_str = n_v.to_rust_string_lossy(scope);
    let popover_prev = if n_str == "popover" {
        get_prop(scope, this, "popover")
    } else {
        None
    };
    if n_str == "open" {
        let _ = call_global(scope, global, "__detailsAttr", &[this.into()]);
    }
    bump_mutation_epoch(scope, global);
    let Some(ops) = ops_obj(scope, global) else {
        return;
    };
    let nid = nid_val(scope, this);
    let emp = v8_str(scope, "");
    let Some(ar_v) = call_method(
        scope,
        ops,
        "op_set_attribute",
        &[nid, n_v.into(), val_s.into(), emp.into()],
    ) else {
        return;
    };
    handle_attr_op_result(scope, global, this, ar_v, true);
    if let Some(prev) = popover_prev {
        popover_type_maybe_changed(scope, global, this, prev);
    }
    if let Ok(ar) = Local::<v8::Object>::try_from(ar_v) {
        if get_prop(scope, ar, "sh").is_some_and(|v| v.boolean_value(scope)) {
            let _ = call_global(
                scope,
                global,
                "__prepareInsertedStylesheetLink",
                &[this.into()],
            );
        }
    }
    if n_str == "src" || n_str == "srcdoc" {
        let is_frame_el = get_prop(scope, this, "tagName")
            .and_then(|v| v.to_string(scope))
            .is_some_and(|s| {
                let tag = s.to_rust_string_lossy(scope);
                tag.eq_ignore_ascii_case("IFRAME") || tag.eq_ignore_ascii_case("FRAME")
            });
        let is_live_frame = is_frame_el
            && (get_prop(scope, this, "isConnected").is_some_and(|v| v.boolean_value(scope))
                || super::domcore_scan_d2::in_iframe_doc_root(scope, this.into()));
        if is_live_frame {
            if n_str == "src" {
                let vs = val_s.to_rust_string_lossy(scope);
                if !vs.is_empty() && vs != "about:blank" {
                    let _ = call_global(
                        scope,
                        global,
                        "__diting_loadIframeSrc",
                        &[this.into(), val_s.into()],
                    );
                }
            } else if get_prop(scope, this, "tagName")
                .and_then(|v| v.to_string(scope))
                .is_some_and(|s| s.to_rust_string_lossy(scope).eq_ignore_ascii_case("IFRAME"))
            {
                let nl = v8::null(scope);
                super::htmlelem_core_d2::def_own_hidden(scope, this, "_iframeLoadUrl", nl.into());
                let sd = v8_str(scope, "about:srcdoc");
                let _ = call_global(
                    scope,
                    global,
                    "__diting_loadIframeSrc",
                    &[this.into(), sd.into()],
                );
            }
        }
    }
    if n_str == "class" || n_str == "style" {
        let _ = call_global(scope, global, "_scheduleAnimationCheck", &[this.into()]);
        let _ = call_global(scope, global, "_scheduleTransitionCheck", &[this.into()]);
    }
}

unsafe extern "C" fn cb_el_set_attr(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    set_element_attr_native(scope, global, args.this(), args.get(0), args.get(1));
}

unsafe extern "C" fn cb_el_set_attr_ns(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let ns_arg = args.get(0);
    let ns_s = if ns_arg.is_null_or_undefined() {
        v8_str(scope, "")
    } else {
        let Some(s) = ns_arg.to_string(scope) else {
            return;
        };
        s
    };
    let Some(n_s) = args.get(1).to_string(scope) else {
        return;
    };
    let Some(v_s) = args.get(2).to_string(scope) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    bump_mutation_epoch(scope, global);
    let Some(ops) = ops_obj(scope, global) else {
        return;
    };
    let nid = nid_val(scope, this);
    let Some(ar_v) = call_method(
        scope,
        ops,
        "op_set_attribute",
        &[nid, n_s.into(), v_s.into(), ns_s.into()],
    ) else {
        return;
    };
    handle_attr_op_result(scope, global, this, ar_v, false);
    let ln = n_s.to_rust_string_lossy(scope).to_ascii_lowercase();
    if ln == "class" || ln == "style" {
        let _ = call_global(scope, global, "_scheduleAnimationCheck", &[this.into()]);
        let _ = call_global(scope, global, "_scheduleTransitionCheck", &[this.into()]);
    }
}

pub(crate) fn remove_element_attr_native(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    name_arg: Local<'_, v8::Value>,
) {
    let global = resolve_elem_global(scope, global, this);
    let Some(n_v) = call_global(scope, global, "_htmlAttrName", &[this.into(), name_arg])
        .and_then(|v| v.to_string(scope))
    else {
        return;
    };
    let n_str = n_v.to_rust_string_lossy(scope);
    let popover_prev = if n_str == "popover" {
        get_prop(scope, this, "popover")
    } else {
        None
    };
    if n_str == "open" {
        let _ = call_global(scope, global, "__detailsAttr", &[this.into()]);
    }
    bump_mutation_epoch(scope, global);
    let Some(ops) = ops_obj(scope, global) else {
        return;
    };
    let nid = nid_val(scope, this);
    let bf = v8::Boolean::new(scope, false);
    let emp = v8_str(scope, "");
    let Some(ar_v) = call_method(
        scope,
        ops,
        "op_remove_attribute",
        &[nid, n_v.into(), bf.into(), emp.into()],
    ) else {
        return;
    };
    handle_attr_op_result(scope, global, this, ar_v, true);
    if let Some(prev) = popover_prev {
        popover_type_maybe_changed(scope, global, this, prev);
    }
    if n_str == "class" || n_str == "style" {
        let _ = call_global(scope, global, "_scheduleAnimationCheck", &[this.into()]);
        let _ = call_global(scope, global, "_scheduleTransitionCheck", &[this.into()]);
    }
}

unsafe extern "C" fn cb_el_rm_attr(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    remove_element_attr_native(scope, global, args.this(), args.get(0));
}

unsafe extern "C" fn cb_el_rm_attr_ns(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let ns_arg = args.get(0);
    let ns_s = if ns_arg.is_null_or_undefined() {
        v8_str(scope, "")
    } else {
        let Some(s) = ns_arg.to_string(scope) else {
            return;
        };
        s
    };
    let Some(n_s) = args.get(1).to_string(scope) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    bump_mutation_epoch(scope, global);
    let Some(ops) = ops_obj(scope, global) else {
        return;
    };
    let nid = nid_val(scope, this);
    let bt = v8::Boolean::new(scope, true);
    let Some(ar_v) = call_method(
        scope,
        ops,
        "op_remove_attribute",
        &[nid, n_s.into(), bt.into(), ns_s.into()],
    ) else {
        return;
    };
    handle_attr_op_result(scope, global, this, ar_v, false);
    let ln = n_s.to_rust_string_lossy(scope).to_ascii_lowercase();
    if ln == "class" || ln == "style" {
        let _ = call_global(scope, global, "_scheduleAnimationCheck", &[this.into()]);
        let _ = call_global(scope, global, "_scheduleTransitionCheck", &[this.into()]);
    }
}

unsafe extern "C" fn cb_el_get_attr_names(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let cmd = v8_str(scope, "attribute_names");
    let nid = nid_val(scope, args.this());
    let Some(res) = call_global(scope, global, "_domParse", &[cmd.into(), nid]) else {
        return;
    };
    if res.boolean_value(scope) {
        rv.set(res);
    } else {
        rv.set(v8::Array::new(scope, 0).into());
    }
}

unsafe extern "C" fn cb_el_has_attr(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Some(v) = call_method(scope, args.this(), "getAttribute", &[args.get(0)]) else {
        return;
    };
    rv.set_bool(!v.is_null());
}

unsafe extern "C" fn cb_el_has_attrs(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let cmd = v8_str(scope, "attribute_names");
    let nid = nid_val(scope, args.this());
    let Some(res) = call_global(scope, global, "_domParse", &[cmd.into(), nid]) else {
        return;
    };
    let non_empty = Local::<v8::Array>::try_from(res).is_ok_and(|a| a.length() > 0);
    rv.set_bool(non_empty);
}

unsafe extern "C" fn cb_el_toggle_attr(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let Some(ns) = args.get(0).to_string(scope) else {
        return;
    };
    let Some(pres_v) = call_method(scope, this, "hasAttribute", &[ns.into()]) else {
        return;
    };
    let present = pres_v.boolean_value(scope);
    let want = if args.length() < 2 {
        !present
    } else {
        args.get(1).boolean_value(scope)
    };
    if want && !present {
        let emp = v8_str(scope, "");
        if call_method(scope, this, "setAttribute", &[ns.into(), emp.into()]).is_none() {
            return;
        }
        rv.set_bool(true);
        return;
    }
    if !want && present {
        if call_method(scope, this, "removeAttribute", &[ns.into()]).is_none() {
            return;
        }
        rv.set_bool(false);
        return;
    }
    rv.set_bool(want);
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

    svg_dmth(scope, ep, "getAttribute", 1, cb_el_get_attr, None);
    svg_dmth(scope, ep, "setAttribute", 2, cb_el_set_attr, None);
    svg_dmth(scope, ep, "setAttributeNS", 3, cb_el_set_attr_ns, None);
    svg_dmth(scope, ep, "removeAttribute", 1, cb_el_rm_attr, None);
    svg_dmth(scope, ep, "removeAttributeNS", 2, cb_el_rm_attr_ns, None);
    svg_dmth(
        scope,
        ep,
        "getAttributeNames",
        0,
        cb_el_get_attr_names,
        None,
    );
    svg_dmth(scope, ep, "hasAttribute", 1, cb_el_has_attr, None);
    svg_dmth(scope, ep, "hasAttributes", 0, cb_el_has_attrs, None);
    svg_dmth(scope, ep, "toggleAttribute", 1, cb_el_toggle_attr, None);
    install_element_queries_and_aria(scope, global, ep);
    cache_element_proto(scope, global, ep);
    set_prop(scope, global, "Element", el_ctor.into());
    install_element_ext(scope, global, ep);
    Some((el_ctor, ep))
}
