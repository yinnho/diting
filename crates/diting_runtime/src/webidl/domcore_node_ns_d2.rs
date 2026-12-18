//! Phase D2b split: `Node.prototype.{isEqualNode, isSameNode, lookupNamespaceURI,
//! lookupPrefix, isDefaultNamespace}`, split out of `domcore_chardata_d2.rs`.

use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_method, get_prop, v8_str};
use super::domcore_node_d2::{collect_array_like, nid_val};
use super::finalize_ladders::check_min_args;

pub(super) unsafe extern "C" fn cb_node_is_equal_node(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if !check_min_args(scope, args.length(), 1, "Node", "isEqualNode") {
        return;
    }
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

pub(super) unsafe extern "C" fn cb_node_is_same_node(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if !check_min_args(scope, args.length(), 1, "Node", "isSameNode") {
        return;
    }
    let Ok(other) = Local::<v8::Object>::try_from(args.get(0)) else {
        rv.set_bool(false);
        return;
    };
    let this = args.this();
    let n1 = nid_val(scope, this);
    let n2 = nid_val(scope, other);
    rv.set_bool(this.strict_equals(other.into()) || (n1.is_number() && n1.strict_equals(n2)));
}

fn ns_start_element<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    node: Local<'s, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let nt = get_prop(scope, node, "nodeType")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let target = match nt {
        1 => Some(node),
        9 => get_prop(scope, node, "documentElement")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        10 | 11 => None,
        2 => get_prop(scope, node, "ownerElement")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        _ => get_prop(scope, node, "parentElement")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    };
    target.filter(|n| get_prop(scope, *n, "nodeType").and_then(|v| v.int32_value(scope)) == Some(1))
}

pub(super) unsafe extern "C" fn cb_node_lookup_ns_uri(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if !check_min_args(scope, args.length(), 1, "Node", "lookupNamespaceURI") {
        return;
    }
    let p_arg = args.get(0);
    let prefix = if p_arg.is_null_or_undefined() {
        None
    } else {
        p_arg
            .to_string(scope)
            .map(|s| s.to_rust_string_lossy(scope))
            .filter(|s| !s.is_empty())
    };
    let Some(start) = ns_start_element(scope, args.this()) else {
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
            let p_is_null = get_prop(scope, node, "prefix").is_some_and(|v| v.is_null());
            if p_is_null {
                if let Some(ns) =
                    get_prop(scope, node, "namespaceURI").filter(|v| v.boolean_value(scope))
                {
                    rv.set(ns);
                    return;
                }
            }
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
        }
        cur = get_prop(scope, node, "parentElement")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .filter(|next| !next.strict_equals(node.into()));
    }
    rv.set_null();
}

pub(super) unsafe extern "C" fn cb_node_lookup_prefix(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if !check_min_args(scope, args.length(), 1, "Node", "lookupPrefix") {
        return;
    }
    let ns_arg = args.get(0);
    if ns_arg.is_null_or_undefined() {
        rv.set_null();
        return;
    }
    let Some(ns_js) = ns_arg.to_string(scope) else {
        rv.set_null();
        return;
    };
    let ns_s = ns_js.to_rust_string_lossy(scope);
    if ns_s.is_empty() {
        rv.set_null();
        return;
    }
    let ns_v: Local<v8::Value> = ns_js.into();
    let Some(start) = ns_start_element(scope, args.this()) else {
        rv.set_null();
        return;
    };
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
            if let Some(p) =
                get_prop(scope, node, "prefix").filter(|v| v.is_string() && v.boolean_value(scope))
            {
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

pub(super) unsafe extern "C" fn cb_node_is_default_ns(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if !check_min_args(scope, args.length(), 1, "Node", "isDefaultNamespace") {
        return;
    }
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
