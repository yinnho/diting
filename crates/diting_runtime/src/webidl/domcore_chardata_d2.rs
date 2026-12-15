//! Phase D2b: Native `Node` tail methods (`getRootNode`, `normalize`, `isEqualNode`,
//! `isSameNode`, `lookupNamespaceURI`, `lookupPrefix`, `isDefaultNamespace`),
//! `CharacterData`, `Text`, `Comment`, `CDATASection`, `ProcessingInstruction`,
//! and `_isValidPITarget`.

use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::bootstrap_d2::{bump_mutation_epoch, hide_own_underscore_props};
use super::dom_shims_d1c::install_hidden_val;
use super::domcore_node_d2::{
    cb_dom_nid_ctor, cb_node_text_content_get, collect_array_like, dom_checked, nid_val, ops_obj,
    wrap_node,
};
use super::finalize_window::{alloc_patch_slot, make_native_fn, read_patch_slot, RawCb};
use super::htmlelem_core_d2::{build_elem_sub_ctor, def_own_hidden, push_hide_list};
use super::svg_values_d1q::{svg_dacc, svg_dmth, svg_throw_dom, svg_throw_type};

pub(crate) fn domcore_chardata_external_refs() -> [RawCb; 24] {
    [
        cb_pi_ctor,
        cb_node_get_root_node,
        cb_node_normalize,
        cb_node_is_equal_node,
        cb_node_is_same_node,
        cb_node_lookup_ns_uri,
        cb_node_lookup_prefix,
        cb_node_is_default_ns,
        cb_cd_data_get,
        cb_cd_data_set,
        cb_cd_length_get,
        cb_cd_substring_data,
        cb_cd_append_data,
        cb_cd_insert_data,
        cb_cd_delete_data,
        cb_cd_replace_data,
        cb_const_str_get,
        cb_const_int_get,
        cb_text_split_text,
        cb_leaf_clone_node,
        cb_cdata_pi_val_get,
        cb_cdata_pi_val_set,
        cb_pi_target_get,
        cb_is_valid_pi_target,
    ]
}

unsafe extern "C" fn cb_pi_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if !args.is_construct_call() {
        svg_throw_type(
            scope,
            "Class constructor ProcessingInstruction cannot be invoked without 'new'",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let mint = get_prop(scope, global, "__diting_ctorMint");
    let is_minted = args.length() >= 3 && mint.is_some_and(|m| args.get(0).strict_equals(m));
    if !is_minted {
        svg_throw_type(scope, "Illegal constructor");
        return;
    }
    let this = args.this();
    def_own_hidden(scope, this, "_nid", args.get(1));
    def_own_hidden(scope, this, "_target", args.get(2));
    hide_own_underscore_props(scope, this);
}

unsafe extern "C" fn cb_node_get_root_node(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let composed = Local::<v8::Object>::try_from(args.get(0))
        .ok()
        .and_then(|o| get_prop(scope, o, "composed"))
        .is_some_and(|v| v.boolean_value(scope));
    let cmd = if composed {
        "shadow_including_root"
    } else {
        "tree_scope_root"
    };
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    let a1 = nid_val(scope, this);
    let Some(rn_s) = dom_checked(scope, global, cmd, a1, None) else {
        return;
    };
    let rn = rn_s.number_value(scope).unwrap_or(-1.0);
    if rn >= 0.0 {
        let nv = v8::Number::new(scope, rn);
        let w = wrap_node(scope, global, nv.into());
        if w.boolean_value(scope) {
            rv.set(w);
            return;
        }
    }
    rv.set(this.into());
}

unsafe extern "C" fn cb_node_normalize(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    const MAX_NORMALIZE_STEPS: usize = 262_144;
    let mut child_opt =
        get_prop(scope, this, "firstChild").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let mut steps = 0usize;
    while let Some(child) = child_opt {
        if steps >= MAX_NORMALIZE_STEPS
            || ((steps & 0x3ff) == 0 && scope.is_execution_terminating())
        {
            break;
        }
        steps += 1;
        let next = get_prop(scope, child, "nextSibling")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .filter(|n| !n.strict_equals(child.into()));
        let ct = get_prop(scope, child, "nodeType")
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(0);
        if ct == 3 {
            let cur_data = get_prop(scope, child, "data")
                .and_then(|v| v.to_string(scope))
                .map(|s| s.to_rust_string_lossy(scope))
                .unwrap_or_default();
            if cur_data.is_empty() {
                let _ = call_method(scope, this, "removeChild", &[child.into()]);
                child_opt = next;
                continue;
            }
            let mut sibs: Vec<(Local<v8::Object>, String)> = Vec::new();
            let mut sib_opt = next;
            while let Some(sib) = sib_opt {
                if steps >= MAX_NORMALIZE_STEPS
                    || sib.strict_equals(child.into())
                    || ((steps & 0x3ff) == 0 && scope.is_execution_terminating())
                {
                    sib_opt = None;
                    break;
                }
                steps += 1;
                if get_prop(scope, sib, "nodeType").and_then(|v| v.int32_value(scope)) != Some(3) {
                    break;
                }
                let after = get_prop(scope, sib, "nextSibling")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .filter(|n| !n.strict_equals(sib.into()) && !n.strict_equals(child.into()));
                let sdata = get_prop(scope, sib, "data")
                    .and_then(|v| v.to_string(scope))
                    .map(|s| s.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                sibs.push((sib, sdata));
                sib_opt = after;
            }
            if !sibs.is_empty() {
                let global = scope.get_current_context().global(scope);
                let mut cur_len = get_prop(scope, child, "data")
                    .and_then(|v| v.to_string(scope))
                    .map(|s| s.length() as u32)
                    .unwrap_or(0);
                for (sib, sdata) in sibs {
                    if !sdata.is_empty() {
                        let sv = v8_str(scope, &sdata);
                        replace_character_data_impl(scope, global, child, cur_len as usize, 0, sv);
                        let sib_idx = super::range_d1n::rng_node_index(scope, global, sib);
                        super::selection_text_d1n::adjust_ranges_for_normalize_merge(
                            scope, global, this, child, sib, sib_idx, cur_len,
                        );
                        cur_len = cur_len.saturating_add(sdata.encode_utf16().count() as u32);
                    }
                    let _ = call_method(scope, this, "removeChild", &[sib.into()]);
                }
            }
            child_opt = sib_opt;
            continue;
        } else if ct == 1 || ct == 11 {
            let _ = call_method(scope, child, "normalize", &[]);
        }
        child_opt = next;
    }
}

unsafe extern "C" fn cb_node_is_equal_node(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Ok(other) = Local::<v8::Object>::try_from(args.get(0)) else {
        rv.set_bool(false);
        return;
    };
    let this = args.this();
    let n1 = nid_val(scope, this);
    let n2 = nid_val(scope, other);
    if this.strict_equals(other.into()) || (n1.is_number() && n1.strict_equals(n2)) {
        rv.set_bool(true);
        return;
    }
    let nt1 = get_prop(scope, this, "nodeType")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let nt2 = get_prop(scope, other, "nodeType")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    if nt1 != nt2 {
        rv.set_bool(false);
        return;
    }
    let props_eq = |sc: &mut v8::PinScope<'_, '_>, props: &[&str]| -> bool {
        for prop in props {
            let v1 = get_prop(sc, this, prop).unwrap_or_else(|| v8::undefined(sc).into());
            let v2 = get_prop(sc, other, prop).unwrap_or_else(|| v8::undefined(sc).into());
            if !v1.strict_equals(v2) {
                return false;
            }
        }
        true
    };
    match nt1 {
        1 => {
            if !props_eq(scope, &["namespaceURI", "prefix", "localName"]) {
                rv.set_bool(false);
                return;
            }
            let a = get_prop(scope, this, "attributes")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok());
            let b = get_prop(scope, other, "attributes")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok());
            let alen = a
                .and_then(|o| get_prop(scope, o, "length"))
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            let blen = b
                .and_then(|o| get_prop(scope, o, "length"))
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            if alen != blen {
                rv.set_bool(false);
                return;
            }
            if let (Some(ao), Some(_)) = (a, b) {
                for i in 0..alen {
                    let Some(ai) = ao
                        .get_index(scope, i)
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    else {
                        rv.set_bool(false);
                        return;
                    };
                    let ns = get_prop(scope, ai, "namespaceURI")
                        .unwrap_or_else(|| v8::null(scope).into());
                    let ln = get_prop(scope, ai, "localName")
                        .unwrap_or_else(|| v8::undefined(scope).into());
                    let av =
                        get_prop(scope, ai, "value").unwrap_or_else(|| v8::undefined(scope).into());
                    let ov = call_method(scope, other, "getAttributeNS", &[ns, ln])
                        .unwrap_or_else(|| v8::null(scope).into());
                    if !ov.strict_equals(av) {
                        rv.set_bool(false);
                        return;
                    }
                }
            }
        }
        2 => {
            if !props_eq(scope, &["namespaceURI", "localName", "value"]) {
                rv.set_bool(false);
                return;
            }
        }
        3 | 4 | 8 => {
            if !props_eq(scope, &["data"]) {
                rv.set_bool(false);
                return;
            }
        }
        7 => {
            if !props_eq(scope, &["target", "data"]) {
                rv.set_bool(false);
                return;
            }
        }
        10 if !props_eq(scope, &["name", "publicId", "systemId"]) => {
            rv.set_bool(false);
            return;
        }
        _ => {}
    }
    let ca =
        get_prop(scope, this, "childNodes").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let cb =
        get_prop(scope, other, "childNodes").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let calen = ca
        .and_then(|o| get_prop(scope, o, "length"))
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let cblen = cb
        .and_then(|o| get_prop(scope, o, "length"))
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    if calen != cblen {
        rv.set_bool(false);
        return;
    }
    if let (Some(cao), Some(cbo)) = (ca, cb) {
        for i in 0..calen {
            let Some(ka) = cao
                .get_index(scope, i)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                rv.set_bool(false);
                return;
            };
            let kb = cbo
                .get_index(scope, i)
                .unwrap_or_else(|| v8::null(scope).into());
            if !call_method(scope, ka, "isEqualNode", &[kb]).is_some_and(|v| v.boolean_value(scope))
            {
                rv.set_bool(false);
                return;
            }
        }
    }
    rv.set_bool(true);
}

unsafe extern "C" fn cb_node_is_same_node(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Ok(other) = Local::<v8::Object>::try_from(args.get(0)) else {
        rv.set_bool(false);
        return;
    };
    let this = args.this();
    let n1 = nid_val(scope, this);
    let n2 = nid_val(scope, other);
    rv.set_bool(this.strict_equals(other.into()) || (n1.is_number() && n1.strict_equals(n2)));
}

unsafe extern "C" fn cb_node_lookup_ns_uri(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let p_arg = args.get(0);
    let prefix = if p_arg.boolean_value(scope) {
        p_arg
            .to_string(scope)
            .map(|s| s.to_rust_string_lossy(scope))
    } else {
        None
    };
    let mut node_opt = Some(args.this());
    if let Some(n) = node_opt {
        if get_prop(scope, n, "nodeType").and_then(|v| v.int32_value(scope)) == Some(9) {
            node_opt = get_prop(scope, n, "documentElement")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok());
        }
    }
    let Some(start) = node_opt
        .filter(|n| get_prop(scope, *n, "nodeType").and_then(|v| v.int32_value(scope)) == Some(1))
    else {
        rv.set_null();
        return;
    };
    if let Some(ref p) = prefix {
        if p == "xml" {
            rv.set(v8_str(scope, "http://www.w3.org/XML/1998/namespace").into());
            return;
        }
        if p == "xmlns" {
            rv.set(v8_str(scope, "http://www.w3.org/2000/xmlns/").into());
            return;
        }
    }
    let mut cur = Some(start);
    let mut steps = 0usize;
    while let Some(node) = cur {
        if steps >= 16_384 || ((steps & 0x3ff) == 0 && scope.is_execution_terminating()) {
            break;
        }
        steps += 1;
        if get_prop(scope, node, "nodeType").and_then(|v| v.int32_value(scope)) != Some(1) {
            break;
        }
        if let Some(ref p) = prefix {
            let np_match = get_prop(scope, node, "prefix")
                .filter(|v| v.is_string())
                .and_then(|v| v.to_string(scope))
                .is_some_and(|s| &s.to_rust_string_lossy(scope) == p);
            if np_match {
                if let Some(ns) =
                    get_prop(scope, node, "namespaceURI").filter(|v| v.boolean_value(scope))
                {
                    rv.set(ns);
                    return;
                }
            }
            let ak = v8_str(scope, &format!("xmlns:{p}"));
            if let Some(attr_v) =
                call_method(scope, node, "getAttribute", &[ak.into()]).filter(|v| !v.is_null())
            {
                if attr_v.boolean_value(scope) {
                    rv.set(attr_v);
                } else {
                    rv.set_null();
                }
                return;
            }
        } else {
            let ak = v8_str(scope, "xmlns");
            if let Some(def_ns) =
                call_method(scope, node, "getAttribute", &[ak.into()]).filter(|v| !v.is_null())
            {
                if def_ns.boolean_value(scope) {
                    rv.set(def_ns);
                } else {
                    rv.set_null();
                }
                return;
            }
            let p_is_null = get_prop(scope, node, "prefix").is_some_and(|v| v.is_null());
            if p_is_null {
                if let Some(ns) =
                    get_prop(scope, node, "namespaceURI").filter(|v| v.boolean_value(scope))
                {
                    rv.set(ns);
                    return;
                }
            }
        }
        cur = get_prop(scope, node, "parentElement")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .filter(|next| !next.strict_equals(node.into()));
    }
    rv.set_null();
}

unsafe extern "C" fn cb_node_lookup_prefix(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let ns_arg = args.get(0);
    let ns_v: Local<v8::Value> = if ns_arg.boolean_value(scope) {
        ns_arg
    } else {
        v8::null(scope).into()
    };
    let mut node_opt = Some(args.this());
    if let Some(n) = node_opt {
        if get_prop(scope, n, "nodeType").and_then(|v| v.int32_value(scope)) == Some(9) {
            node_opt = get_prop(scope, n, "documentElement")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok());
        }
    }
    let Some(start) = node_opt
        .filter(|n| get_prop(scope, *n, "nodeType").and_then(|v| v.int32_value(scope)) == Some(1))
    else {
        rv.set_null();
        return;
    };
    if ns_v.is_string() {
        let ns_s = ns_v
            .to_string(scope)
            .map(|s| s.to_rust_string_lossy(scope))
            .unwrap_or_default();
        if ns_s == "http://www.w3.org/XML/1998/namespace" {
            rv.set(v8_str(scope, "xml").into());
            return;
        }
        if ns_s == "http://www.w3.org/2000/xmlns/" {
            rv.set(v8_str(scope, "xmlns").into());
            return;
        }
    }
    let mut cur = Some(start);
    let mut steps = 0usize;
    while let Some(node) = cur {
        if steps >= 16_384 || ((steps & 0x3ff) == 0 && scope.is_execution_terminating()) {
            break;
        }
        steps += 1;
        if get_prop(scope, node, "nodeType").and_then(|v| v.int32_value(scope)) != Some(1) {
            break;
        }
        if get_prop(scope, node, "namespaceURI").is_some_and(|v| v.strict_equals(ns_v)) {
            if let Some(p) = get_prop(scope, node, "prefix").filter(|v| v.boolean_value(scope)) {
                rv.set(p);
                return;
            }
        }
        if let Some(attrs) =
            get_prop(scope, node, "attributes").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            for attr in collect_array_like(scope, attrs) {
                let an = get_prop(scope, attr, "name")
                    .filter(|v| v.boolean_value(scope))
                    .or_else(|| {
                        get_prop(scope, attr, "nodeName").filter(|v| v.boolean_value(scope))
                    })
                    .and_then(|v| v.to_string(scope))
                    .map(|s| s.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                let av = get_prop(scope, attr, "value")
                    .filter(|v| v.boolean_value(scope))
                    .or_else(|| {
                        get_prop(scope, attr, "nodeValue").filter(|v| v.boolean_value(scope))
                    })
                    .unwrap_or_else(|| v8_str(scope, "").into());
                if an == "xmlns" && av.strict_equals(ns_v) {
                    rv.set(v8_str(scope, "").into());
                    return;
                }
                if let Some(pfx) = an.strip_prefix("xmlns:") {
                    if av.strict_equals(ns_v) {
                        rv.set(v8_str(scope, pfx).into());
                        return;
                    }
                }
            }
        }
        cur = get_prop(scope, node, "parentElement")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .filter(|next| !next.strict_equals(node.into()));
    }
    rv.set_null();
}

unsafe extern "C" fn cb_node_is_default_ns(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let nl = v8::null(scope);
    let looked = call_method(scope, args.this(), "lookupNamespaceURI", &[nl.into()])
        .unwrap_or_else(|| nl.into());
    let want: Local<v8::Value> = if args.get(0).boolean_value(scope) {
        args.get(0)
    } else {
        nl.into()
    };
    rv.set_bool(looked.strict_equals(want));
}

// ---------- CharacterData / Text / Comment / CDATASection / PI --------------

unsafe extern "C" fn cb_cd_data_get(info: *const FunctionCallbackInfo) {
    cb_node_text_content_get(info);
}

pub(crate) fn set_character_data_raw(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    sv: Local<'_, v8::String>,
) {
    bump_mutation_epoch(scope, global);
    let nid = nid_val(scope, this);
    if let Some(ops) = ops_obj(scope, global) {
        if call_method(scope, ops, "op_set_text_content", &[nid, sv.into()])
            .is_some_and(|r| r.boolean_value(scope))
        {
            let _ = call_global(scope, global, "__moArm", &[]);
        }
    }
}

pub(crate) fn replace_character_data_impl(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    offset: usize,
    count: usize,
    ins: Local<'_, v8::String>,
) {
    bump_mutation_epoch(scope, global);
    let nid = nid_val(scope, this);
    let Some(ops) = ops_obj(scope, global) else {
        return;
    };
    let ds = call_method(scope, ops, "op_text_content", &[nid])
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| v.to_string(scope))
        .unwrap_or_else(|| v8_str(scope, ""));
    let old_len = ds.length();
    let off = offset.min(old_len);
    let actual_count = count.min(old_len - off);
    let ins_len = ins.length();
    let next_js = if off == 0 && actual_count == old_len {
        ins
    } else {
        let mut buf = vec![0u16; old_len];
        ds.write_v2(scope, 0, &mut buf, v8::WriteFlags::empty());
        let mut out = Vec::with_capacity(old_len - actual_count + ins_len);
        out.extend_from_slice(&buf[..off]);
        if ins_len > 0 {
            let start = out.len();
            out.resize(start + ins_len, 0u16);
            ins.write_v2(scope, 0, &mut out[start..], v8::WriteFlags::empty());
        }
        out.extend_from_slice(&buf[off + actual_count..]);
        v8::String::new_from_two_byte(scope, &out, v8::NewStringType::Normal)
            .unwrap_or_else(|| v8_str(scope, ""))
    };
    if call_method(scope, ops, "op_set_text_content", &[nid, next_js.into()])
        .is_some_and(|r| r.boolean_value(scope))
    {
        let _ = call_global(scope, global, "__moArm", &[]);
    }
    if nid.is_number() {
        if let Some(nid_i) = nid.int32_value(scope) {
            super::range_d1n::adjust_ranges_for_replace_data(
                scope,
                global,
                nid_i,
                off as u32,
                actual_count as u32,
                ins_len as u32,
            );
        }
    }
}

pub(crate) fn replace_character_data_all(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    sv: Local<'_, v8::String>,
) {
    replace_character_data_impl(scope, global, this, 0, usize::MAX, sv);
}

unsafe extern "C" fn cb_cd_data_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let val = args.get(0);
    let sv = if val.is_null() {
        v8_str(scope, "")
    } else {
        let Some(s) = val.to_string(scope) else {
            return;
        };
        s
    };
    replace_character_data_all(scope, global, args.this(), sv);
}

unsafe extern "C" fn cb_cd_length_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let len = get_prop(scope, args.this(), "data")
        .and_then(|v| v.to_string(scope))
        .map(|s| s.length() as u32)
        .unwrap_or(0);
    rv.set(v8::Integer::new_from_unsigned(scope, len).into());
}

fn utf16_slice(u16s: &[u16], start: usize, end: usize) -> String {
    let s = start.min(u16s.len());
    let e = end.clamp(s, u16s.len());
    String::from_utf16_lossy(&u16s[s..e])
}

fn to_uint32_clamped(scope: &mut v8::PinScope<'_, '_>, v: Local<'_, v8::Value>) -> Option<usize> {
    v.uint32_value(scope).map(|u| u as usize)
}

fn check_cd_offset(scope: &mut v8::PinScope<'_, '_>, off: usize, len: usize, mth: &str) -> bool {
    if off > len {
        svg_throw_dom(
            scope,
            &format!(
                "Failed to execute '{mth}' on 'CharacterData': The offset {off} is greater than the node's length ({len})."
            ),
            "IndexSizeError",
        );
        return false;
    }
    true
}

fn check_cd_args(
    scope: &mut v8::PinScope<'_, '_>,
    args: &FunctionCallbackArguments<'_>,
    min_args: i32,
    iface: &str,
    mth: &str,
) -> bool {
    if args.length() < min_args {
        svg_throw_type(
            scope,
            &format!(
                "Failed to execute '{mth}' on '{iface}': {min_args} argument{} required, but only {} present.",
                if min_args == 1 { "" } else { "s" },
                args.length()
            ),
        );
        return false;
    }
    true
}

unsafe extern "C" fn cb_cd_substring_data(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Some(ds) = get_prop(scope, args.this(), "data").and_then(|v| v.to_string(scope)) else {
        return;
    };
    if !check_cd_args(scope, &args, 2, "CharacterData", "substringData") {
        return;
    }
    let Some(off) = to_uint32_clamped(scope, args.get(0)) else {
        return;
    };
    let Some(cnt) = to_uint32_clamped(scope, args.get(1)) else {
        return;
    };
    if !check_cd_offset(scope, off, ds.length(), "substringData") {
        return;
    }
    let mut buf = vec![0u16; ds.length()];
    ds.write_v2(scope, 0, &mut buf, v8::WriteFlags::empty());
    let out = utf16_slice(&buf, off, off.saturating_add(cnt));
    rv.set(v8_str(scope, &out).into());
}

unsafe extern "C" fn cb_cd_append_data(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let Some(d0) = get_prop(scope, this, "data").and_then(|v| v.to_string(scope)) else {
        return;
    };
    if !check_cd_args(scope, &args, 1, "CharacterData", "appendData") {
        return;
    }
    let Some(s) = args.get(0).to_string(scope) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    replace_character_data_impl(scope, global, this, d0.length(), 0, s);
}

unsafe extern "C" fn cb_cd_insert_data(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let Some(ds) = get_prop(scope, this, "data").and_then(|v| v.to_string(scope)) else {
        return;
    };
    if !check_cd_args(scope, &args, 2, "CharacterData", "insertData") {
        return;
    }
    let Some(off) = to_uint32_clamped(scope, args.get(0)) else {
        return;
    };
    let Some(ins) = args.get(1).to_string(scope) else {
        return;
    };
    if !check_cd_offset(scope, off, ds.length(), "insertData") {
        return;
    }
    let global = scope.get_current_context().global(scope);
    replace_character_data_impl(scope, global, this, off, 0, ins);
}

unsafe extern "C" fn cb_cd_delete_data(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let Some(ds) = get_prop(scope, this, "data").and_then(|v| v.to_string(scope)) else {
        return;
    };
    if !check_cd_args(scope, &args, 2, "CharacterData", "deleteData") {
        return;
    }
    let Some(off) = to_uint32_clamped(scope, args.get(0)) else {
        return;
    };
    let Some(cnt) = to_uint32_clamped(scope, args.get(1)) else {
        return;
    };
    if !check_cd_offset(scope, off, ds.length(), "deleteData") {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let emp = v8_str(scope, "");
    replace_character_data_impl(scope, global, this, off, cnt, emp);
}

unsafe extern "C" fn cb_cd_replace_data(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let Some(ds) = get_prop(scope, this, "data").and_then(|v| v.to_string(scope)) else {
        return;
    };
    if !check_cd_args(scope, &args, 3, "CharacterData", "replaceData") {
        return;
    }
    let Some(off) = to_uint32_clamped(scope, args.get(0)) else {
        return;
    };
    let Some(cnt) = to_uint32_clamped(scope, args.get(1)) else {
        return;
    };
    let Some(ins) = args.get(2).to_string(scope) else {
        return;
    };
    if !check_cd_offset(scope, off, ds.length(), "replaceData") {
        return;
    }
    let global = scope.get_current_context().global(scope);
    replace_character_data_impl(scope, global, this, off, cnt, ins);
}

pub(crate) unsafe extern "C" fn cb_const_str_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if let Some(s) = read_patch_slot(scope, args.data()) {
        rv.set(s);
    }
}

pub(crate) unsafe extern "C" fn cb_const_int_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    rv.set(args.data());
}

unsafe extern "C" fn cb_text_split_text(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let Some(ds) = get_prop(scope, this, "data").and_then(|v| v.to_string(scope)) else {
        return;
    };
    if !check_cd_args(scope, &args, 1, "Text", "splitText") {
        return;
    }
    let Some(off) = to_uint32_clamped(scope, args.get(0)) else {
        return;
    };
    if off > ds.length() {
        svg_throw_dom(
            scope,
            &format!(
                "Failed to execute 'splitText' on 'Text': The offset {off} is larger than the Text node's length."
            ),
            "IndexSizeError",
        );
        return;
    }
    let mut buf = vec![0u16; ds.length()];
    ds.write_v2(scope, 0, &mut buf, v8::WriteFlags::empty());
    let head = utf16_slice(&buf, 0, off);
    let tail = utf16_slice(&buf, off, buf.len());
    let hv = v8_str(scope, &head);
    let global = scope.get_current_context().global(scope);
    set_character_data_raw(scope, global, this, hv);
    let Some(ops) = ops_obj(scope, global) else {
        return;
    };
    let tv = v8_str(scope, &tail);
    let Some(new_nid) = call_method(scope, ops, "op_create_text_node", &[tv.into()]) else {
        return;
    };
    let new_w = wrap_node(scope, global, new_nid);
    let parent_opt =
        get_prop(scope, this, "parentNode").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let parent_with_idx = parent_opt.map(|p| {
        let idx = super::range_d1n::rng_node_index(scope, global, this);
        (p, idx)
    });
    if let Ok(new_obj) = Local::<v8::Object>::try_from(new_w) {
        super::selection_text_d1n::adjust_ranges_for_split_text(
            scope,
            global,
            this,
            off as u32,
            new_obj,
            parent_with_idx,
        );
    }
    if let Some(parent) = parent_opt {
        let ref_n = get_prop(scope, this, "nextSibling").unwrap_or_else(|| v8::null(scope).into());
        let _ = call_method(scope, parent, "insertBefore", &[new_w, ref_n]);
    }
    rv.set(new_w);
}

// data slot: [mode: 0=Text, 1=Comment, 2=CDATASection, 3=PI; ctor_opt]
unsafe extern "C" fn cb_leaf_clone_node(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let data_v = get_prop(scope, this, "data").unwrap_or_else(|| v8_str(scope, "").into());
    let global = scope.get_current_context().global(scope);
    let Some(cfg) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let mode = cfg
        .get_index(scope, 0)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    match mode {
        0 | 1 => {
            if let Some(doc) = get_prop(scope, global, "document")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let m = if mode == 0 {
                    "createTextNode"
                } else {
                    "createComment"
                };
                if let Some(res) = call_method(scope, doc, m, &[data_v]) {
                    rv.set(res);
                }
            }
        }
        2 => {
            if let (Some(ops), Some(ctor)) = (
                ops_obj(scope, global),
                cfg.get_index(scope, 1)
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
            ) {
                if let Some(nid) = call_method(scope, ops, "op_create_text_node", &[data_v]) {
                    let mint = get_prop(scope, global, "__diting_ctorMint")
                        .unwrap_or_else(|| v8::undefined(scope).into());
                    if let Some(inst) = ctor.new_instance(scope, &[mint, nid]) {
                        rv.set(inst.into());
                    }
                }
            }
        }
        _ => {
            if let (Some(ops), Some(ctor)) = (
                ops_obj(scope, global),
                cfg.get_index(scope, 1)
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
            ) {
                let tgt =
                    get_prop(scope, this, "_target").unwrap_or_else(|| v8_str(scope, "").into());
                if let Some(nid) = call_method(scope, ops, "op_create_text_node", &[data_v]) {
                    if let Some(inst) = ctor.new_instance(scope, &[nid, tgt]) {
                        rv.set(inst.into());
                    }
                }
            }
        }
    }
}

unsafe extern "C" fn cb_cdata_pi_val_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if args.data().int32_value(scope) == Some(1) {
        // Text.prototype.wholeText: concatenate all contiguous Text/CDATASection siblings.
        let mut first = args.this();
        for _ in 0..4096 {
            let Some(prev) = get_prop(scope, first, "previousSibling")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                break;
            };
            let nt = get_prop(scope, prev, "nodeType")
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(0);
            if nt == 3 || nt == 4 {
                first = prev;
            } else {
                break;
            }
        }
        let mut out = String::new();
        let mut cur = Some(first);
        for _ in 0..4096 {
            let Some(node) = cur else {
                break;
            };
            let nt = get_prop(scope, node, "nodeType")
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(0);
            if nt != 3 && nt != 4 {
                break;
            }
            if let Some(d) = get_prop(scope, node, "data").filter(|v| v.is_string()) {
                out.push_str(&d.to_rust_string_lossy(scope));
            }
            cur = get_prop(scope, node, "nextSibling")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok());
        }
        rv.set(v8_str(scope, &out).into());
        return;
    }
    if let Some(v) = get_prop(scope, args.this(), "data") {
        rv.set(v);
    }
}

unsafe extern "C" fn cb_cdata_pi_val_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    set_prop(scope, args.this(), "data", args.get(0));
}

unsafe extern "C" fn cb_pi_target_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if let Some(v) = get_prop(scope, args.this(), "_target") {
        rv.set(v);
    }
}

pub(crate) fn is_valid_pi_target_str(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    let start_ok = |c: char| -> bool {
        let u = c as u32;
        c.is_ascii_alphabetic()
            || c == '_'
            || c == ':'
            || (0x00C0..=0x00D6).contains(&u)
            || (0x00D8..=0x00F6).contains(&u)
            || (0x00F8..=0x02FF).contains(&u)
            || (0x0370..=0x037D).contains(&u)
            || (0x037F..=0x1FFF).contains(&u)
            || (0x200C..=0x200D).contains(&u)
            || (0x2070..=0x218F).contains(&u)
            || (0x2C00..=0x2FEF).contains(&u)
            || (0x3001..=0xD7FF).contains(&u)
            || (0xF900..=0xFDCF).contains(&u)
            || (0xFDF0..=0xFFFD).contains(&u)
    };
    if !start_ok(first) {
        return false;
    }
    chars.all(|c| {
        let u = c as u32;
        start_ok(c)
            || c.is_ascii_digit()
            || c == '.'
            || c == '-'
            || u == 0x00B7
            || (0x0300..=0x036F).contains(&u)
            || (0x203F..=0x2040).contains(&u)
    })
}

unsafe extern "C" fn cb_is_valid_pi_target(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let arg = args.get(0);
    if !arg.is_string() {
        rv.set_bool(false);
        return;
    }
    let ok = arg
        .to_string(scope)
        .is_some_and(|s| is_valid_pi_target_str(&s.to_rust_string_lossy(scope)));
    rv.set_bool(ok);
}

pub(crate) fn install_node_tail_and_chardata(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    node_ctor: Local<'_, v8::Function>,
    np: Local<'_, v8::Object>,
) {
    svg_dmth(scope, np, "getRootNode", 0, cb_node_get_root_node, None);
    svg_dmth(scope, np, "normalize", 0, cb_node_normalize, None);
    svg_dmth(scope, np, "isEqualNode", 1, cb_node_is_equal_node, None);
    svg_dmth(scope, np, "isSameNode", 1, cb_node_is_same_node, None);
    svg_dmth(
        scope,
        np,
        "lookupNamespaceURI",
        1,
        cb_node_lookup_ns_uri,
        None,
    );
    svg_dmth(scope, np, "lookupPrefix", 1, cb_node_lookup_prefix, None);
    svg_dmth(
        scope,
        np,
        "isDefaultNamespace",
        1,
        cb_node_is_default_ns,
        None,
    );

    // CharacterData extends Node
    let cd_ns = v8_str(scope, "CharacterData");
    let cdslot = alloc_patch_slot(scope, global, cd_ns.into());
    let (cd_ctor, cdp) = build_elem_sub_ctor(
        scope,
        global,
        "CharacterData",
        node_ctor,
        cb_dom_nid_ctor,
        Some(cdslot),
    )
    .unwrap();
    svg_dacc(
        scope,
        cdp,
        "data",
        cb_cd_data_get,
        Some(cb_cd_data_set),
        None,
    );
    svg_dacc(scope, cdp, "length", cb_cd_length_get, None, None);
    svg_dmth(scope, cdp, "substringData", 2, cb_cd_substring_data, None);
    svg_dmth(scope, cdp, "appendData", 1, cb_cd_append_data, None);
    svg_dmth(scope, cdp, "insertData", 2, cb_cd_insert_data, None);
    svg_dmth(scope, cdp, "deleteData", 2, cb_cd_delete_data, None);
    svg_dmth(scope, cdp, "replaceData", 3, cb_cd_replace_data, None);

    // Text extends CharacterData
    let tx_ns = v8_str(scope, "Text");
    let txslot = alloc_patch_slot(scope, global, tx_ns.into());
    let (tx_ctor, txp) = build_elem_sub_ctor(
        scope,
        global,
        "Text",
        cd_ctor,
        cb_dom_nid_ctor,
        Some(txslot),
    )
    .unwrap();
    let tn_s = v8_str(scope, "#text");
    let tn_slot = alloc_patch_slot(scope, global, tn_s.into());
    svg_dacc(
        scope,
        txp,
        "nodeName",
        cb_const_str_get,
        None,
        Some(tn_slot),
    );
    let i3 = v8::Integer::new(scope, 3);
    svg_dacc(
        scope,
        txp,
        "nodeType",
        cb_const_int_get,
        None,
        Some(i3.into()),
    );
    let wt_flag = v8::Integer::new(scope, 1);
    svg_dacc(
        scope,
        txp,
        "wholeText",
        cb_cdata_pi_val_get,
        None,
        Some(wt_flag.into()),
    );
    svg_dmth(scope, txp, "splitText", 1, cb_text_split_text, None);
    {
        let a = v8::Array::new(scope, 1);
        let z = v8::Integer::new(scope, 0);
        a.set_index(scope, 0, z.into());
        let s = alloc_patch_slot(scope, global, a.into());
        svg_dmth(scope, txp, "cloneNode", 0, cb_leaf_clone_node, Some(s));
    }

    // Comment extends CharacterData
    let cm_ns = v8_str(scope, "Comment");
    let cmslot = alloc_patch_slot(scope, global, cm_ns.into());
    let (cm_ctor, cmp) = build_elem_sub_ctor(
        scope,
        global,
        "Comment",
        cd_ctor,
        cb_dom_nid_ctor,
        Some(cmslot),
    )
    .unwrap();
    let cn_s = v8_str(scope, "#comment");
    let cn_slot = alloc_patch_slot(scope, global, cn_s.into());
    svg_dacc(
        scope,
        cmp,
        "nodeName",
        cb_const_str_get,
        None,
        Some(cn_slot),
    );
    let i8 = v8::Integer::new(scope, 8);
    svg_dacc(
        scope,
        cmp,
        "nodeType",
        cb_const_int_get,
        None,
        Some(i8.into()),
    );
    {
        let a = v8::Array::new(scope, 1);
        let o = v8::Integer::new(scope, 1);
        a.set_index(scope, 0, o.into());
        let s = alloc_patch_slot(scope, global, a.into());
        svg_dmth(scope, cmp, "cloneNode", 0, cb_leaf_clone_node, Some(s));
    }

    // CDATASection extends Text
    let cd_s = v8_str(scope, "CDATASection");
    let cds_slot = alloc_patch_slot(scope, global, cd_s.into());
    let (cdata_ctor, cdatap) = build_elem_sub_ctor(
        scope,
        global,
        "CDATASection",
        tx_ctor,
        cb_dom_nid_ctor,
        Some(cds_slot),
    )
    .unwrap();
    let cdn_s = v8_str(scope, "#cdata-section");
    let cdn_slot = alloc_patch_slot(scope, global, cdn_s.into());
    svg_dacc(
        scope,
        cdatap,
        "nodeName",
        cb_const_str_get,
        None,
        Some(cdn_slot),
    );
    let i4 = v8::Integer::new(scope, 4);
    svg_dacc(
        scope,
        cdatap,
        "nodeType",
        cb_const_int_get,
        None,
        Some(i4.into()),
    );
    svg_dacc(
        scope,
        cdatap,
        "nodeValue",
        cb_cdata_pi_val_get,
        Some(cb_cdata_pi_val_set),
        None,
    );
    {
        let a = v8::Array::new(scope, 2);
        let m2 = v8::Integer::new(scope, 2);
        a.set_index(scope, 0, m2.into());
        a.set_index(scope, 1, cdata_ctor.into());
        let s = alloc_patch_slot(scope, global, a.into());
        svg_dmth(scope, cdatap, "cloneNode", 0, cb_leaf_clone_node, Some(s));
    }

    // ProcessingInstruction extends CharacterData
    let (pi_ctor, pip) = build_elem_sub_ctor(
        scope,
        global,
        "ProcessingInstruction",
        cd_ctor,
        cb_pi_ctor,
        None,
    )
    .unwrap();
    svg_dacc(scope, pip, "target", cb_pi_target_get, None, None);
    svg_dacc(scope, pip, "nodeName", cb_pi_target_get, None, None);
    let i7 = v8::Integer::new(scope, 7);
    svg_dacc(
        scope,
        pip,
        "nodeType",
        cb_const_int_get,
        None,
        Some(i7.into()),
    );
    svg_dacc(
        scope,
        pip,
        "nodeValue",
        cb_cdata_pi_val_get,
        Some(cb_cdata_pi_val_set),
        None,
    );
    {
        let a = v8::Array::new(scope, 2);
        let m3 = v8::Integer::new(scope, 3);
        a.set_index(scope, 0, m3.into());
        a.set_index(scope, 1, pi_ctor.into());
        let s = alloc_patch_slot(scope, global, a.into());
        svg_dmth(scope, pip, "cloneNode", 0, cb_leaf_clone_node, Some(s));
    }

    set_prop(scope, global, "CharacterData", cd_ctor.into());
    set_prop(scope, global, "Text", tx_ctor.into());
    set_prop(scope, global, "Comment", cm_ctor.into());
    set_prop(scope, global, "CDATASection", cdata_ctor.into());
    set_prop(scope, global, "ProcessingInstruction", pi_ctor.into());

    if let Some(vpi) = make_native_fn(scope, cb_is_valid_pi_target, "_isValidPITarget", 1, None) {
        install_hidden_val(scope, global, "_isValidPITarget", vpi.into());
        push_hide_list(scope, global, "_isValidPITarget");
    }
}
