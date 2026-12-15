//! Phase D2b: Native `Document` accessors, queries, node/event/range factories,
//! and `DOMImplementation`.

use v8::{
    FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, PropertyDescriptor, ReturnValue,
};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::bootstrap_d2::hide_own_underscore_props;
pub(crate) use super::domcore_doc_impl_d2::install_document;
use super::domcore_doc_impl_d2::{
    cb_doc_create_event, cb_doc_create_leaf, cb_doc_create_range, cb_doc_get_selection,
    cb_doc_impl_mth,
};
use super::domcore_elem_query_d2::{query_selector_all_on, query_selector_on};
use super::domcore_node_d2::{dom_checked, nid_val, ops_obj, wrap_elem, wrap_node};
use super::finalize_window::{make_native_fn, RawCb};
use super::htmlelem_core_d2::def_own_hidden;
use super::svg_values_d1q::{
    svg_throw_dom, svg_throw_type, throw_dom_in_realm, throw_type_in_realm,
};

pub(crate) fn domcore_doc_external_refs() -> [RawCb; 14] {
    [
        cb_document_ctor,
        cb_doc_get,
        cb_doc_set,
        cb_doc_clone_node,
        cb_doc_query_mth,
        cb_doc_create_elem,
        cb_doc_create_elem_ns,
        cb_doc_create_leaf,
        cb_doc_create_event,
        cb_doc_create_range,
        cb_doc_get_selection,
        cb_doc_impl_mth,
        cb_doc_loc_get,
        cb_doc_loc_set,
    ]
}

pub(super) unsafe extern "C" fn cb_document_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if !args.is_construct_call() {
        svg_throw_type(
            scope,
            "Failed to construct 'Document': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let mint = get_prop(scope, global, "__diting_ctorMint");
    let is_minted = args.length() >= 2
        && mint.is_some_and(|m| args.get(0).strict_equals(m))
        && args.get(1).is_number();
    if is_minted {
        super::webmcp_api::stamp_document_brand(scope, this);
        def_own_hidden(scope, this, "_nid", args.get(1));
        hide_own_underscore_props(scope, this);
        return;
    }
    let emp = v8_str(scope, "");
    let Some(ns) = dom_checked(scope, global, "create_document", emp.into(), None) else {
        return;
    };
    let n = ns.number_value(scope).unwrap_or(f64::NAN);
    let nv = v8::Number::new(scope, n);
    if let Some(cache) =
        get_prop(scope, global, "_cache").and_then(|v| Local::<v8::Map>::try_from(v).ok())
    {
        let _ = cache.set(scope, nv.into(), this.into());
    }
    let xml_ct = v8_str(scope, "application/xml");
    let bt = v8::Boolean::new(scope, true);
    def_own_hidden(scope, this, "_nid", nv.into());
    def_own_hidden(scope, this, "_contentType", xml_ct.into());
    def_own_hidden(scope, this, "_detachedDoc", bt.into());
    if get_prop(scope, global, "__diting_ceBind").is_some_and(|v| v.is_function()) {
        let nv_null = v8::null(scope);
        let _ = call_global(
            scope,
            global,
            "__diting_ceBind",
            &[this.into(), nv_null.into()],
        );
    }
    if let (Some(ldesc), Some(oc)) = (
        get_prop(scope, global, "__diting_docLocDesc").filter(|v| v.is_object()),
        get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) {
        let lk = v8_str(scope, "location");
        let _ = call_method(
            scope,
            oc,
            "defineProperty",
            &[this.into(), lk.into(), ldesc],
        );
    }
    super::webmcp_api::stamp_document_brand(scope, this);
    hide_own_underscore_props(scope, this);
}

pub(super) unsafe extern "C" fn cb_doc_loc_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if get_prop(scope, args.this(), "_detachedDoc").is_some_and(|v| v.boolean_value(scope)) {
        rv.set_null();
        return;
    }
    let global = scope.get_current_context().global(scope);
    if let Some(loc) = get_prop(scope, global, "location") {
        rv.set(loc);
    }
}

pub(super) unsafe extern "C" fn cb_doc_loc_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(us) = args.get(0).to_string(scope) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let Some(res_u) = call_global(scope, global, "_resolveUrl", &[us.into()]) else {
        return;
    };
    if let Some(ops) = ops_obj(scope, global) {
        let gm = v8_str(scope, "GET");
        let emp = v8_str(scope, "");
        let _ = call_method(scope, ops, "op_navigate", &[res_u, gm.into(), emp.into()]);
    }
}

fn doc_content_type_str(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
) -> String {
    if let Some(ct) = get_prop(scope, this, "_contentType")
        .filter(|v| v.boolean_value(scope))
        .and_then(|v| v.to_string(scope))
    {
        return ct.to_rust_string_lossy(scope);
    }
    if get_prop(scope, this, "_iframeEl").is_some_and(|v| !v.is_undefined()) {
        if let Some(ct) = get_prop(scope, this, "contentType")
            .filter(|v| v.is_string() && v.boolean_value(scope))
            .and_then(|v| v.to_string(scope))
        {
            return ct.to_rust_string_lossy(scope);
        }
    }
    if nid_val(scope, this).is_null_or_undefined() {
        return "application/xml".to_string();
    }
    if let Some(rt) = call_global(scope, global, "_docContentType", &[])
        .filter(|v| v.boolean_value(scope))
        .and_then(|v| v.to_string(scope))
    {
        return rt.to_rust_string_lossy(scope);
    }
    let url = get_prop(scope, this, "URL")
        .filter(|v| v.boolean_value(scope))
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if let Some(rest) = url
        .strip_prefix("data:")
        .or_else(|| url.strip_prefix("DATA:"))
    {
        let mime_raw = rest.split([',', ';']).next().unwrap_or("");
        if !mime_raw.is_empty() {
            let mime = mime_raw.to_ascii_lowercase();
            if mime == "application/xhtml+xml" {
                return "application/xhtml+xml".to_string();
            }
            if mime == "text/xml" {
                return "text/xml".to_string();
            }
            if mime == "application/xml" || mime.ends_with("+xml") {
                return "application/xml".to_string();
            }
        }
    }
    let path_part = url
        .split(['?', '#'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    if path_part.ends_with(".xhtml") {
        return "application/xhtml+xml".to_string();
    }
    if path_part.ends_with(".xml") || path_part.ends_with(".svg") {
        return "application/xml".to_string();
    }
    "text/html".to_string()
}

// Getters on Document.prototype dispatched by Smi code:
// 0=documentElement, 1=children, 2=firstElementChild, 3=lastElementChild,
// 4=childElementCount, 5=head, 6=body, 7=doctype, 8=title, 9=URL, 10=documentURI,
// 11=dir, 12=referrer, 13=domain, 14=defaultView, 15=nodeType, 16=nodeName,
// 17=ownerDocument, 18=compatMode, 19=characterSet/charset/inputEncoding,
// 20=contentType, 21=readyState, 22=currentScript, 23=hidden, 24=visibilityState,
// 25=activeElement, 26=scrollingElement, 27=implementation, 28=styleSheets,
// 29=forms, 30=images, 31=links, 32=scripts, 33=cookie
pub(super) unsafe extern "C" fn cb_doc_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    let is_detached = get_prop(scope, this, "_detachedDoc").is_some_and(|v| v.boolean_value(scope));
    match args.data().int32_value(scope).unwrap_or(0) {
        0 => {
            if is_detached {
                if let Some(kids) = get_prop(scope, this, "childNodes")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let len = get_prop(scope, kids, "length")
                        .and_then(|v| v.uint32_value(scope))
                        .unwrap_or(0);
                    for i in 0..len {
                        if let Some(ch) = kids
                            .get_index(scope, i)
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        {
                            if get_prop(scope, ch, "nodeType").and_then(|v| v.int32_value(scope))
                                == Some(1)
                            {
                                rv.set(ch.into());
                                return;
                            }
                        }
                    }
                }
                rv.set_null();
                return;
            }
            let emp = v8_str(scope, "");
            let Some(s) = dom_checked(scope, global, "document_element", emp.into(), None) else {
                return;
            };
            let n = s.number_value(scope).unwrap_or(f64::NAN);
            let nv = v8::Number::new(scope, n);
            rv.set(wrap_elem(scope, global, nv.into()));
        }
        1 => {
            if let Some(col) =
                super::live_collections::get_or_create_live_children(scope, global, this)
            {
                rv.set(col);
            }
        }
        2 | 3 => {
            let de = get_prop(scope, this, "documentElement")
                .filter(|v| v.boolean_value(scope))
                .unwrap_or_else(|| v8::null(scope).into());
            rv.set(de);
        }
        4 => {
            let n = if get_prop(scope, this, "documentElement")
                .is_some_and(|v| v.boolean_value(scope))
            {
                1
            } else {
                0
            };
            rv.set(v8::Integer::new(scope, n).into());
        }
        5 => {
            let hk = v8_str(scope, "head");
            if let Some(v) = call_method(scope, this, "querySelector", &[hk.into()]) {
                rv.set(v);
            }
        }
        6 => {
            if is_detached {
                let ct = doc_content_type_str(scope, global, this);
                if ct == "text/html" || ct == "application/xhtml+xml" {
                    let bk = v8_str(scope, "body, frameset");
                    if let Some(v) = call_method(scope, this, "querySelector", &[bk.into()]) {
                        rv.set(v);
                        return;
                    }
                }
                rv.set_null();
                return;
            }
            if let Some(ops) = ops_obj(scope, global) {
                if let Some(bn) = call_method(scope, ops, "op_document_body", &[]) {
                    rv.set(wrap_node(scope, global, bn));
                    return;
                }
            }
            rv.set_null();
        }
        7 => {
            if let Some(kids) = get_prop(scope, this, "childNodes")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let len = get_prop(scope, kids, "length")
                    .and_then(|v| v.uint32_value(scope))
                    .unwrap_or(0);
                for i in 0..len {
                    if let Some(ch) = kids
                        .get_index(scope, i)
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        if get_prop(scope, ch, "nodeType").and_then(|v| v.int32_value(scope))
                            == Some(10)
                        {
                            rv.set(ch.into());
                            return;
                        }
                    }
                }
            }
            rv.set_null();
        }
        8 => {
            if is_detached {
                let tk = v8_str(scope, "title");
                let t = call_method(scope, this, "querySelector", &[tk.into()])
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .and_then(|el| get_prop(scope, el, "textContent"))
                    .filter(|v| v.is_string())
                    .unwrap_or_else(|| v8_str(scope, "").into());
                rv.set(t);
                return;
            }
            let cmd = v8_str(scope, "document_title");
            let v = call_global(scope, global, "_domParse", &[cmd.into()])
                .filter(|x| !x.is_null_or_undefined())
                .unwrap_or_else(|| v8_str(scope, "").into());
            rv.set(v);
        }
        9 => {
            if is_detached {
                rv.set(v8_str(scope, "about:blank").into());
                return;
            }
            let v = ops_obj(scope, global)
                .and_then(|ops| call_method(scope, ops, "op_document_url_typed", &[]))
                .filter(|x| !x.is_null_or_undefined())
                .unwrap_or_else(|| v8_str(scope, "").into());
            rv.set(v);
        }
        10 => {
            if let Some(u) = get_prop(scope, this, "URL") {
                rv.set(u);
            }
        }
        11 => {
            if let Some(de) = get_prop(scope, this, "documentElement")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if let Some(d) = get_prop(scope, de, "dir") {
                    rv.set(d);
                }
            }
        }
        12 => {
            if is_detached {
                rv.set(v8_str(scope, "").into());
                return;
            }
            let cmd = v8_str(scope, "document_referrer");
            let v = call_global(scope, global, "_domParse", &[cmd.into()])
                .filter(|x| !x.is_null_or_undefined())
                .unwrap_or_else(|| v8_str(scope, "").into());
            rv.set(v);
        }
        13 => {
            if let Some(ov) = get_prop(scope, this, "_domainOverride").filter(|v| !v.is_undefined())
            {
                rv.set(ov);
                return;
            }
            if is_detached {
                if let Some(cd) = get_prop(scope, this, "_creatorDoc")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    if let Some(d) = get_prop(scope, cd, "domain").filter(|v| v.is_string()) {
                        rv.set(d);
                        return;
                    }
                }
                rv.set(v8_str(scope, "").into());
                return;
            }
            let host = get_prop(scope, global, "location")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|loc| get_prop(scope, loc, "hostname"))
                .filter(|v| v.boolean_value(scope))
                .unwrap_or_else(|| v8_str(scope, "").into());
            rv.set(host);
        }
        14 => {
            if is_detached {
                rv.set_null();
            } else {
                rv.set(global.into());
            }
        }
        15 => rv.set(v8::Integer::new(scope, 9).into()),
        16 => rv.set(v8_str(scope, "#document").into()),
        17 => rv.set_null(),
        18 => rv.set(v8_str(scope, "CSS1Compat").into()),
        19 => {
            if nid_val(scope, this).is_null_or_undefined() {
                rv.set(v8_str(scope, "UTF-8").into());
            } else if let Some(enc) = call_global(scope, global, "_docEncoding", &[]) {
                rv.set(enc);
            }
        }
        20 => {
            let ct = doc_content_type_str(scope, global, this);
            rv.set(v8_str(scope, &ct).into());
        }
        21 => {
            if is_detached {
                rv.set(v8_str(scope, "complete").into());
                return;
            }
            let rs = get_prop(scope, global, "__documentReadyState__")
                .filter(|v| v.boolean_value(scope))
                .unwrap_or_else(|| v8_str(scope, "complete").into());
            rv.set(rs);
        }
        22 => {
            if is_detached {
                rv.set_null();
                return;
            }
            let nid_opt = ops_obj(scope, global)
                .and_then(|ops| call_method(scope, ops, "op_current_script_get", &[]))
                .filter(|v| v.boolean_value(scope))
                .and_then(|v| v.number_value(scope));
            if let Some(n) = nid_opt {
                let nv = v8::Number::new(scope, n);
                rv.set(wrap_elem(scope, global, nv.into()));
            } else {
                rv.set_null();
            }
        }
        23 => rv.set_bool(false),
        24 => rv.set(v8_str(scope, "visible").into()),
        25 => {
            if is_detached {
                rv.set_null();
                return;
            }
            let focused = get_prop(scope, global, "__diting_focused")
                .filter(|v| v.boolean_value(scope))
                .and_then(|v| Local::<v8::Object>::try_from(v).ok());
            if let Some(mut cur) = focused {
                for _ in 0..64 {
                    let Some(root) = call_method(scope, cur, "getRootNode", &[])
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    else {
                        break;
                    };
                    if let Some(host) = get_prop(scope, root, "host")
                        .filter(|v| v.is_object() && !v.is_null())
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        cur = host;
                    } else {
                        break;
                    }
                }
                rv.set(cur.into());
                return;
            }
            let ae = get_prop(scope, this, "body").unwrap_or_else(|| v8::null(scope).into());
            rv.set(ae);
        }
        26 => {
            if let Some(de) = get_prop(scope, this, "documentElement") {
                rv.set(de);
            }
        }
        27 => {
            rv.set(get_or_create_doc_implementation(scope, global, this));
        }
        28 => {
            let sel = v8_str(scope, "style, link");
            let out = v8::Array::new(scope, 0);
            if let Some(nl) = call_method(scope, this, "querySelectorAll", &[sel.into()])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let len = get_prop(scope, nl, "length")
                    .and_then(|v| v.uint32_value(scope))
                    .unwrap_or(0);
                let mut oi = 0u32;
                for i in 0..len {
                    if let Some(el) = nl.get_index(scope, i) {
                        if let Some(sh) = call_global(scope, global, "_elementSheet", &[el])
                            .filter(|v| v.boolean_value(scope))
                        {
                            out.set_index(scope, oi, sh);
                            oi += 1;
                        }
                    }
                }
            }
            if let Some(sl) = call_global(scope, global, "_sheetList", &[out.into()]) {
                rv.set(sl);
            }
        }
        29..=32 => {
            let sel_s = match args.data().int32_value(scope).unwrap_or(29) {
                29 => "form",
                30 => "img",
                31 => "a[href], area[href]",
                _ => "script",
            };
            let sel = v8_str(scope, sel_s);
            if let Some(nl) = call_method(scope, this, "querySelectorAll", &[sel.into()]) {
                if let Some(col) = call_global(scope, global, "__diting_mkCollection", &[nl]) {
                    rv.set(col);
                }
            }
        }
        _ => {
            let bf = v8::Boolean::new(scope, false);
            if call_global(scope, global, "__cookieGate", &[bf.into()]).is_none() {
                return;
            }
            if let Some(ops) = ops_obj(scope, global) {
                if let Some(c) = call_method(scope, ops, "op_get_cookies", &[]) {
                    rv.set(c);
                }
            }
        }
    }
}

// Setters on Document.prototype: 0=title, 1=dir, 2=domain, 3=cookie
pub(super) unsafe extern "C" fn cb_doc_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let val = args.get(0);
    let global = scope.get_current_context().global(scope);
    match args.data().int32_value(scope).unwrap_or(0) {
        0 => {
            let Some(vs) = val.to_string(scope) else {
                return;
            };
            if dom_checked(scope, global, "set_document_title", vs.into(), None).is_none() {
                return;
            }
            let Some(head) =
                get_prop(scope, this, "head").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                return;
            };
            let tk = v8_str(scope, "title");
            let tel_opt = call_method(scope, head, "querySelector", &[tk.into()])
                .filter(|v| v.boolean_value(scope))
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .or_else(|| {
                    let el = call_method(scope, this, "createElement", &[tk.into()])
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
                    let _ = call_method(scope, head, "appendChild", &[el.into()]);
                    Some(el)
                });
            if let Some(tel) = tel_opt {
                set_prop(scope, tel, "textContent", vs.into());
            }
        }
        1 => {
            if let Some(de) = get_prop(scope, this, "documentElement")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let dk: Local<Name> = v8_str(scope, "dir").into();
                let _ = de.set(scope, dk.into(), val);
            }
        }
        2 => {
            let Some(vs_js) = val.to_string(scope) else {
                return;
            };
            let vs = vs_js.to_rust_string_lossy(scope);
            let cur = get_prop(scope, this, "domain")
                .and_then(|v| v.to_string(scope))
                .map(|s| s.to_rust_string_lossy(scope))
                .unwrap_or_default();
            if vs == cur || (!vs.is_empty() && cur.ends_with(&format!(".{vs}"))) {
                def_own_hidden(scope, this, "_domainOverride", vs_js.into());
            } else {
                svg_throw_dom(
                    scope,
                    &format!("Illegal document.domain value \"{vs}\""),
                    "SecurityError",
                );
            }
        }
        _ => {
            let bt = v8::Boolean::new(scope, true);
            if call_global(scope, global, "__cookieGate", &[bt.into()]).is_none() {
                return;
            }
            if !val.boolean_value(scope) {
                return;
            }
            if let Some(ops) = ops_obj(scope, global) {
                let _ = call_method(scope, ops, "op_set_cookie", &[val]);
            }
        }
    }
}

pub(super) unsafe extern "C" fn cb_doc_clone_node(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let deep = args.get(0).boolean_value(scope);
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    let ct = doc_content_type_str(scope, global, this);
    let is_xml_doc = get_prop(scope, global, "XMLDocument")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| this.instance_of(scope, c))
        .unwrap_or(false);
    let Some(doc_ctor) =
        get_prop(scope, global, "Document").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        rv.set_null();
        return;
    };
    let Some(cloned) = doc_ctor.new_instance(scope, &[]) else {
        rv.set_null();
        return;
    };
    if is_xml_doc {
        if let Some(xp) = get_prop(scope, global, "XMLDocument")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|c| get_prop(scope, c, "prototype"))
            .filter(|v| v.is_object())
        {
            let _ = cloned.set_prototype(scope, xp);
        }
    }
    let ctv = v8_str(scope, &ct);
    def_own_hidden(scope, cloned, "_contentType", ctv.into());
    if deep {
        if let Some(kids) =
            get_prop(scope, this, "childNodes").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let len = get_prop(scope, kids, "length")
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            let bt = v8::Boolean::new(scope, true);
            for i in 0..len {
                let Some(ch) = kids
                    .get_index(scope, i)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                else {
                    continue;
                };
                let nt = get_prop(scope, ch, "nodeType")
                    .and_then(|v| v.int32_value(scope))
                    .unwrap_or(0);
                let cloned_child: Option<Local<v8::Value>> = if nt == 10 {
                    let nm =
                        get_prop(scope, ch, "name").unwrap_or_else(|| v8_str(scope, "").into());
                    let pb =
                        get_prop(scope, ch, "publicId").unwrap_or_else(|| v8_str(scope, "").into());
                    let sy =
                        get_prop(scope, ch, "systemId").unwrap_or_else(|| v8_str(scope, "").into());
                    get_prop(scope, cloned, "implementation")
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        .and_then(|imp| {
                            call_method(scope, imp, "createDocumentType", &[nm, pb, sy])
                        })
                } else {
                    call_method(scope, ch, "cloneNode", &[bt.into()])
                };
                if let Some(cc) = cloned_child.filter(|v| v.is_object()) {
                    let _ = super::face_d1q::adopt_node_impl(scope, global, cloned, cc);
                    let _ = call_method(scope, cloned, "appendChild", &[cc]);
                }
            }
        }
    }
    rv.set(cloned.into());
}

fn css_escape_attr_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\a "),
            '\r' => out.push_str("\\d "),
            '\x0c' => out.push_str("\\c "),
            '\0' => out.push('\u{FFFD}'),
            other => out.push(other),
        }
    }
    out
}

// mode: 0 = getElementById, 1 = querySelector, 2 = querySelectorAll, 3 = getElementsByName
pub(super) unsafe extern "C" fn cb_doc_query_mth(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    let is_detached = get_prop(scope, this, "_detachedDoc").is_some_and(|v| v.boolean_value(scope));
    let scope_nid = if is_detached {
        nid_val(scope, this)
    } else {
        v8::Integer::new(scope, -1).into()
    };
    match args.data().int32_value(scope).unwrap_or(0) {
        0 => {
            let Some(ns) = args.get(0).to_string(scope) else {
                return;
            };
            if ns.length() == 0 {
                rv.set_null();
                return;
            }
            if is_detached {
                let escaped = css_escape_attr_str(&ns.to_rust_string_lossy(scope));
                let sel = v8_str(scope, &format!("[id=\"{escaped}\"]"));
                if let Some(r) = query_selector_on(scope, global, this, scope_nid, sel.into()) {
                    rv.set(r);
                }
                return;
            }
            if let Some(ops) = ops_obj(scope, global) {
                if let Some(id_v) = call_method(scope, ops, "op_get_element_by_id", &[ns.into()]) {
                    rv.set(wrap_elem(scope, global, id_v));
                    return;
                }
            }
            rv.set_null();
        }
        1 => {
            if args.length() < 1 {
                throw_type_in_realm(scope, this, "Failed to execute 'querySelector' on 'Document': 1 argument required, but only 0 present.");
                return;
            }
            if let Some(r) = query_selector_on(scope, global, this, scope_nid, args.get(0)) {
                rv.set(r);
            }
        }
        2 => {
            if args.length() < 1 {
                throw_type_in_realm(scope, this, "Failed to execute 'querySelectorAll' on 'Document': 1 argument required, but only 0 present.");
                return;
            }
            if let Some(r) = query_selector_all_on(scope, global, this, scope_nid, args.get(0)) {
                rv.set(r);
            }
        }
        _ => {
            let Some(ns) = args.get(0).to_string(scope) else {
                return;
            };
            let escaped = css_escape_attr_str(&ns.to_rust_string_lossy(scope));
            let sel = v8_str(scope, &format!("[name=\"{escaped}\"]"));
            if let Some(r) = call_method(scope, this, "querySelectorAll", &[sel.into()]) {
                rv.set(r);
            }
        }
    }
}

fn finish_created_elem(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
    el_v: Local<'_, v8::Value>,
    is_template: bool,
) {
    let Ok(el) = Local::<v8::Object>::try_from(el_v) else {
        return;
    };
    if !el_v.boolean_value(scope) {
        return;
    }
    let is_main = get_prop(scope, global, "document").is_some_and(|d| d.strict_equals(doc.into()));
    if !is_main {
        if let Some(od) = get_prop(scope, global, "__diting_ownerDocs")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let _ = call_method(scope, od, "set", &[el.into(), doc.into()]);
        }
    }
    if is_template {
        if let Some(frag) = call_method(scope, doc, "createDocumentFragment", &[]) {
            def_own_hidden(scope, el, "_templateContent", frag);
        }
    }
}

pub(super) unsafe extern "C" fn cb_doc_create_elem(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let Some(ts) = args.get(0).to_string(scope) else {
        return;
    };
    let raw = ts.to_rust_string_lossy(scope);
    if !super::dom_names::is_valid_element_name(&raw) {
        throw_dom_in_realm(
            scope,
            this,
            &format!("Failed to execute 'createElement' on 'Document': The tag name provided ('{raw}') is not a valid name."),
            "InvalidCharacterError",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let ct = doc_content_type_str(scope, global, this);
    let is_html_doc = ct == "text/html";
    let use_html_ns = is_html_doc || ct == "application/xhtml+xml";
    let (lv, is_template) = if is_html_doc && raw.bytes().any(|b| b.is_ascii_uppercase()) {
        let lower = raw.to_ascii_lowercase();
        let is_tpl = lower == "template";
        (v8_str(scope, &lower), is_tpl)
    } else {
        (ts, use_html_ns && raw == "template")
    };
    let Some(ops) = ops_obj(scope, global) else {
        return;
    };
    let ns_v = v8_str(
        scope,
        if use_html_ns {
            "http://www.w3.org/1999/xhtml"
        } else {
            ""
        },
    );
    let Some(nid_v) = call_method(scope, ops, "op_create_element", &[lv.into(), ns_v.into()])
    else {
        return;
    };
    let el_v = if use_html_ns {
        call_global(scope, global, "_wrapEl", &[nid_v, lv.into()])
            .unwrap_or_else(|| v8::null(scope).into())
    } else {
        wrap_elem(scope, global, nid_v)
    };
    if let Ok(el_o) = Local::<v8::Object>::try_from(el_v) {
        let pk_s = v8_str(scope, "diting::elPfx");
        let pfx_pk = v8::Private::for_api(scope, Some(pk_s));
        let nl = v8::null(scope);
        let _ = el_o.set_private(scope, pfx_pk, nl.into());
        let lk_s = v8_str(scope, "diting::elLname");
        let ln_pk = v8::Private::for_api(scope, Some(lk_s));
        let _ = el_o.set_private(scope, ln_pk, lv.into());
    }
    if get_prop(scope, global, "document").is_none_or(|md| !md.strict_equals(this.into())) {
        if let Some(od) = get_prop(scope, global, "__diting_ownerDocs")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let _ = call_method(scope, od, "set", &[el_v, this.into()]);
        }
    }
    finish_created_elem(scope, global, this, el_v, is_template);
    rv.set(el_v);
}

pub(super) unsafe extern "C" fn cb_doc_create_elem_ns(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let ns_arg = args.get(0);
    let ns_opt = if ns_arg.is_null_or_undefined() {
        None
    } else {
        let Some(s) = ns_arg.to_string(scope) else {
            return;
        };
        Some(s.to_rust_string_lossy(scope))
    };
    let Some(ts) = args.get(1).to_string(scope) else {
        return;
    };
    let this = args.this();
    let name_rust = ts.to_rust_string_lossy(scope);
    let Some((norm_ns, pfx_opt, lname)) =
        super::dom_names::validate_and_extract_element_for(scope, Some(this), ns_opt, &name_rust)
    else {
        return;
    };
    let ns_s = v8_str(scope, norm_ns.as_deref().unwrap_or(""));
    let global = scope.get_current_context().global(scope);
    let Some(ops) = ops_obj(scope, global) else {
        return;
    };
    let Some(nid_v) = call_method(scope, ops, "op_create_element", &[ts.into(), ns_s.into()])
    else {
        return;
    };
    let lnv = v8_str(scope, &lname);
    let el_v = if norm_ns.as_deref() == Some("http://www.w3.org/1999/xhtml") {
        call_global(scope, global, "_wrapEl", &[nid_v, lnv.into()])
            .unwrap_or_else(|| wrap_elem(scope, global, nid_v))
    } else {
        wrap_elem(scope, global, nid_v)
    };
    if let Ok(el_o) = Local::<v8::Object>::try_from(el_v) {
        let pk_s = v8_str(scope, "diting::elPfx");
        let pfx_pk = v8::Private::for_api(scope, Some(pk_s));
        if let Some(pfx) = pfx_opt {
            let pv = v8_str(scope, &pfx);
            let _ = el_o.set_private(scope, pfx_pk, pv.into());
        } else {
            let nl = v8::null(scope);
            let _ = el_o.set_private(scope, pfx_pk, nl.into());
        }
        let lk_s = v8_str(scope, "diting::elLname");
        let ln_pk = v8::Private::for_api(scope, Some(lk_s));
        let _ = el_o.set_private(scope, ln_pk, lnv.into());
    }
    if get_prop(scope, global, "document").is_none_or(|md| !md.strict_equals(this.into())) {
        if let Some(od) = get_prop(scope, global, "__diting_ownerDocs")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let _ = call_method(scope, od, "set", &[el_v, this.into()]);
        }
    }
    finish_created_elem(
        scope,
        global,
        this,
        el_v,
        norm_ns.as_deref() == Some("http://www.w3.org/1999/xhtml") && lname == "template",
    );
    rv.set(el_v);
}

pub(super) fn get_or_create_doc_implementation<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    this: Local<'s, v8::Object>,
) -> Local<'s, v8::Value> {
    if let Some(imp) = get_prop(scope, this, "__diting_impl").filter(|v| v.boolean_value(scope)) {
        return imp;
    }
    let impl_o = v8::Object::new(scope);
    if let Some(di_proto) = get_prop(scope, global, "DOMImplementation")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
        .filter(|v| v.is_object())
    {
        let _ = impl_o.set_prototype(scope, di_proto);
    }
    for (mname, arity, mode) in [
        ("createHTMLDocument", 0, 0),
        ("createDocument", 2, 1),
        ("createDocumentType", 3, 2),
        ("hasFeature", 0, 3),
    ] {
        let cfg = v8::Array::new(scope, 2);
        let mv = v8::Integer::new(scope, mode);
        cfg.set_index(scope, 0, mv.into());
        cfg.set_index(scope, 1, this.into());
        if let Some(f) = make_native_fn(scope, cb_doc_impl_mth, mname, arity, Some(cfg.into())) {
            set_prop(scope, impl_o, mname, f.into());
        }
    }
    let mut d = PropertyDescriptor::new_from_value_writable(impl_o.into(), false);
    d.set_enumerable(false);
    d.set_configurable(true);
    let ik: Local<Name> = v8_str(scope, "__diting_impl").into();
    let _ = this.define_property(scope, ik, &d);
    if get_prop(scope, global, "__diting_demote_own").is_some_and(|v| v.is_function()) {
        let _ = call_global(scope, global, "__diting_demote_own", &[]);
    }
    impl_o.into()
}
