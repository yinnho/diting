//! Phase D2b: Native `Document` accessors, queries, node/event/range factories,
//! and `DOMImplementation`.

use v8::{
    FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, PropertyDescriptor, ReturnValue,
};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::bootstrap_d2::hide_own_underscore_props;
use super::dom_shims_d1c::install_hidden_val;
use super::domcore_chardata_d2::is_valid_pi_target_str;
use super::domcore_doc_ops_d2::install_document_ops;
use super::domcore_elem_query_d2::{
    cb_el_by_class_name, cb_el_by_tag_name, cb_el_by_tag_name_ns, query_selector_all_on,
    query_selector_on,
};
use super::domcore_node_d2::{dom_checked, nid_val, ops_obj, wrap_elem, wrap_node};
use super::finalize_window::{alloc_patch_slot, make_native_fn, read_patch_slot, RawCb};
use super::htmlelem_core_d2::{build_elem_sub_ctor, def_own_hidden, push_hide_list};
use super::svg_values_d1q::{svg_dacc, svg_dmth, svg_throw_dom, svg_throw_type};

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

unsafe extern "C" fn cb_document_ctor(info: *const FunctionCallbackInfo) {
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
    hide_own_underscore_props(scope, this);
}

unsafe extern "C" fn cb_doc_loc_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    if let Some(loc) = get_prop(scope, global, "location") {
        rv.set(loc);
    }
}

unsafe extern "C" fn cb_doc_loc_set(info: *const FunctionCallbackInfo) {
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
unsafe extern "C" fn cb_doc_get(info: *const FunctionCallbackInfo) {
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
            let de = get_prop(scope, this, "documentElement").filter(|v| v.boolean_value(scope));
            let arr = v8::Array::new(scope, if de.is_some() { 1 } else { 0 });
            if let Some(d) = de {
                arr.set_index(scope, 0, d);
            }
            if let Some(col) = call_global(scope, global, "__diting_mkCollection", &[arr.into()]) {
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
            if let Some(dt) = get_prop(scope, this, "_doctype").filter(|v| !v.is_undefined()) {
                rv.set(dt);
                return;
            }
            if is_detached {
                rv.set_null();
                return;
            }
            let cmd = v8_str(scope, "document_doctype");
            let info_o = call_global(scope, global, "_domParse", &[cmd.into()])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok());
            let built: Local<v8::Value> = if let Some(io) = info_o {
                if let Some(nm) = get_prop(scope, io, "name").filter(|v| v.boolean_value(scope)) {
                    let nid_v = get_prop(scope, io, "nodeId")
                        .unwrap_or_else(|| v8::Integer::new(scope, 0).into());
                    let pub_v = get_prop(scope, io, "publicId")
                        .filter(|v| v.boolean_value(scope))
                        .unwrap_or_else(|| v8_str(scope, "").into());
                    let sys_v = get_prop(scope, io, "systemId")
                        .filter(|v| v.boolean_value(scope))
                        .unwrap_or_else(|| v8_str(scope, "").into());
                    get_prop(scope, global, "__diting_dtCtorSlot")
                        .and_then(|sv| read_patch_slot(scope, sv))
                        .or_else(|| get_prop(scope, global, "DocumentType"))
                        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                        .and_then(|dtc| dtc.new_instance(scope, &[nid_v, nm, pub_v, sys_v]))
                        .map(|o| o.into())
                        .unwrap_or_else(|| v8::null(scope).into())
                } else {
                    v8::null(scope).into()
                }
            } else {
                v8::null(scope).into()
            };
            def_own_hidden(scope, this, "_doctype", built);
            rv.set(built);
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
            let ae = get_prop(scope, global, "__diting_focused")
                .filter(|v| v.boolean_value(scope))
                .or_else(|| get_prop(scope, this, "body"))
                .unwrap_or_else(|| v8::null(scope).into());
            rv.set(ae);
        }
        26 => {
            if let Some(de) = get_prop(scope, this, "documentElement") {
                rv.set(de);
            }
        }
        27 => {
            if let Some(imp) =
                get_prop(scope, this, "__diting_impl").filter(|v| v.boolean_value(scope))
            {
                rv.set(imp);
                return;
            }
            let impl_o = v8::Object::new(scope);
            for (mname, arity, mode) in [
                ("createHTMLDocument", 1, 0),
                ("createDocument", 3, 1),
                ("createDocumentType", 3, 2),
                ("hasFeature", 0, 3),
            ] {
                let cfg = v8::Array::new(scope, 2);
                let mv = v8::Integer::new(scope, mode);
                cfg.set_index(scope, 0, mv.into());
                cfg.set_index(scope, 1, this.into());
                if let Some(f) =
                    make_native_fn(scope, cb_doc_impl_mth, mname, arity, Some(cfg.into()))
                {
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
            rv.set(impl_o.into());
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
unsafe extern "C" fn cb_doc_set(info: *const FunctionCallbackInfo) {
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

unsafe extern "C" fn cb_doc_clone_node(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let deep = args.get(0).boolean_value(scope);
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    v8::tc_scope!(let tc, scope);
    let src = if deep {
        get_prop(tc, this, "documentElement")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|de| get_prop(tc, de, "outerHTML"))
            .and_then(|v| v.to_string(tc))
            .map(|s| format!("<!DOCTYPE html>{}", s.to_rust_string_lossy(tc)))
            .unwrap_or_default()
    } else {
        String::new()
    };
    let res = get_prop(tc, global, "DOMParser")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        .and_then(|dp_ctor| dp_ctor.new_instance(tc, &[]))
        .and_then(|dp| {
            let sv = v8_str(tc, &src);
            let mt = v8_str(tc, "text/html");
            call_method(tc, dp, "parseFromString", &[sv.into(), mt.into()])
        });
    if tc.has_caught() {
        tc.reset();
        rv.set_null();
    } else if let Some(d) = res {
        rv.set(d);
    } else {
        rv.set_null();
    }
}

// mode: 0 = getElementById, 1 = querySelector, 2 = querySelectorAll, 3 = getElementsByName
unsafe extern "C" fn cb_doc_query_mth(info: *const FunctionCallbackInfo) {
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
                let escaped = ns
                    .to_rust_string_lossy(scope)
                    .replace('\\', "\\\\")
                    .replace('"', "\\\"");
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
            if let Some(r) = query_selector_on(scope, global, this, scope_nid, args.get(0)) {
                rv.set(r);
            }
        }
        2 => {
            if let Some(r) = query_selector_all_on(scope, global, scope_nid, args.get(0)) {
                rv.set(r);
            }
        }
        _ => {
            let Some(ns) = args.get(0).to_string(scope) else {
                return;
            };
            let escaped = ns
                .to_rust_string_lossy(scope)
                .replace('\\', "\\\\")
                .replace('"', "\\\"");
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

unsafe extern "C" fn cb_doc_create_elem(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Some(ts) = args.get(0).to_string(scope) else {
        return;
    };
    let lower = ts.to_rust_string_lossy(scope).to_lowercase();
    let global = scope.get_current_context().global(scope);
    let Some(ops) = ops_obj(scope, global) else {
        return;
    };
    let lv = v8_str(scope, &lower);
    let xns = v8_str(scope, "http://www.w3.org/1999/xhtml");
    let Some(nid_v) = call_method(scope, ops, "op_create_element", &[lv.into(), xns.into()]) else {
        return;
    };
    let el_v = wrap_elem(scope, global, nid_v);
    finish_created_elem(scope, global, args.this(), el_v, lower == "template");
    rv.set(el_v);
}

unsafe extern "C" fn cb_doc_create_elem_ns(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let ns_arg = args.get(0);
    let ns_s = if ns_arg.is_null_or_undefined() {
        v8_str(scope, "")
    } else {
        let Some(s) = ns_arg.to_string(scope) else {
            return;
        };
        s
    };
    let Some(ts) = args.get(1).to_string(scope) else {
        return;
    };
    let name_rust = ts.to_rust_string_lossy(scope);
    let global = scope.get_current_context().global(scope);
    let Some(ops) = ops_obj(scope, global) else {
        return;
    };
    let Some(nid_v) = call_method(scope, ops, "op_create_element", &[ts.into(), ns_s.into()])
    else {
        return;
    };
    let el_v = wrap_elem(scope, global, nid_v);
    finish_created_elem(
        scope,
        global,
        args.this(),
        el_v,
        name_rust.eq_ignore_ascii_case("template"),
    );
    rv.set(el_v);
}

// data slot: `[mode: 0=Text, 1=Comment, 2=CDATA, 3=PI, 4=DocumentFragment; ctors_arr]`
unsafe extern "C" fn cb_doc_create_leaf(info: *const FunctionCallbackInfo) {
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
    let mode = cfg
        .get_index(scope, 0)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let global = scope.get_current_context().global(scope);
    let cache = get_prop(scope, global, "_cache").and_then(|v| Local::<v8::Map>::try_from(v).ok());
    match mode {
        0 => {
            let Some(ts) = args.get(0).to_string(scope) else {
                return;
            };
            if let Some(ops) = ops_obj(scope, global) {
                if let Some(nid) = call_method(scope, ops, "op_create_text_node", &[ts.into()]) {
                    rv.set(wrap_node(scope, global, nid));
                }
            }
        }
        1 => {
            let a0 = args.get(0);
            let ts = if a0.is_null_or_undefined() {
                v8_str(scope, "")
            } else {
                let Some(s) = a0.to_string(scope) else {
                    return;
                };
                s
            };
            if let (Some(ops), Some(cm_ctor)) = (
                ops_obj(scope, global),
                get_prop(scope, global, "__diting_domLeafCtors")
                    .and_then(|sv| read_patch_slot(scope, sv))
                    .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                    .and_then(|a| a.get_index(scope, 0))
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
            ) {
                if let Some(nid) = call_method(scope, ops, "op_create_comment_node", &[ts.into()]) {
                    let mint = get_prop(scope, global, "__diting_ctorMint")
                        .unwrap_or_else(|| v8::undefined(scope).into());
                    if let Some(inst) = cm_ctor.new_instance(scope, &[mint, nid]) {
                        if let Some(c) = cache {
                            let _ = c.set(scope, nid, inst.into());
                        }
                        rv.set(inst.into());
                    }
                }
            }
        }
        2 => {
            let ct = get_prop(scope, args.this(), "contentType")
                .filter(|v| v.boolean_value(scope))
                .and_then(|v| v.to_string(scope))
                .map(|s| s.to_rust_string_lossy(scope))
                .unwrap_or_else(|| "text/html".to_string());
            if ct == "text/html" {
                svg_throw_dom(
                    scope,
                    "createCDATASection is not supported in HTML documents",
                    "NotSupportedError",
                );
                return;
            }
            let Some(ds) = args.get(0).to_string(scope) else {
                return;
            };
            if ds.to_rust_string_lossy(scope).contains("]]>") {
                svg_throw_dom(
                    scope,
                    "CDATA section data must not contain ']]>'",
                    "InvalidCharacterError",
                );
                return;
            }
            if let (Some(ops), Some(cd_ctor)) = (
                ops_obj(scope, global),
                get_prop(scope, global, "__diting_domLeafCtors")
                    .and_then(|sv| read_patch_slot(scope, sv))
                    .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                    .and_then(|a| a.get_index(scope, 1))
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
            ) {
                if let Some(nid) = call_method(scope, ops, "op_create_text_node", &[ds.into()]) {
                    let mint = get_prop(scope, global, "__diting_ctorMint")
                        .unwrap_or_else(|| v8::undefined(scope).into());
                    if let Some(inst) = cd_ctor.new_instance(scope, &[mint, nid]) {
                        if let Some(c) = cache {
                            let _ = c.set(scope, nid, inst.into());
                        }
                        rv.set(inst.into());
                    }
                }
            }
        }
        3 => {
            let Some(tgt_js) = args.get(0).to_string(scope) else {
                return;
            };
            let Some(dat_js) = args.get(1).to_string(scope) else {
                return;
            };
            let tgt = tgt_js.to_rust_string_lossy(scope);
            if !is_valid_pi_target_str(&tgt) {
                svg_throw_dom(
                    scope,
                    "Invalid processing instruction target",
                    "InvalidCharacterError",
                );
                return;
            }
            if dat_js.to_rust_string_lossy(scope).contains("?>") {
                svg_throw_dom(
                    scope,
                    "Processing instruction data must not contain '?>'",
                    "InvalidCharacterError",
                );
                return;
            }
            if let (Some(ops), Some(pi_ctor)) = (
                ops_obj(scope, global),
                get_prop(scope, global, "__diting_domLeafCtors")
                    .and_then(|sv| read_patch_slot(scope, sv))
                    .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                    .and_then(|a| a.get_index(scope, 2))
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
            ) {
                if let Some(nid) = call_method(scope, ops, "op_create_text_node", &[dat_js.into()])
                {
                    let mint = get_prop(scope, global, "__diting_ctorMint")
                        .unwrap_or_else(|| v8::undefined(scope).into());
                    if let Some(inst) = pi_ctor.new_instance(scope, &[mint, nid, tgt_js.into()]) {
                        if let Some(c) = cache {
                            let _ = c.set(scope, nid, inst.into());
                        }
                        rv.set(inst.into());
                    }
                }
            }
        }
        _ => {
            let emp = v8_str(scope, "");
            let Some(ns) = dom_checked(scope, global, "create_document_fragment", emp.into(), None)
            else {
                return;
            };
            let n = ns.number_value(scope).unwrap_or(f64::NAN);
            let nv = v8::Number::new(scope, n);
            if let Some(df_ctor) = get_prop(scope, global, "__diting_domLeafCtors")
                .and_then(|sv| read_patch_slot(scope, sv))
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                .and_then(|a| a.get_index(scope, 3))
                .or_else(|| get_prop(scope, global, "DocumentFragment"))
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                let mint = get_prop(scope, global, "__diting_ctorMint")
                    .unwrap_or_else(|| v8::undefined(scope).into());
                if let Some(frag) = df_ctor.new_instance(scope, &[mint, nv.into()]) {
                    if let Some(c) = cache {
                        let _ = c.set(scope, nv.into(), frag.into());
                    }
                    rv.set(frag.into());
                }
            }
        }
    }
}

unsafe extern "C" fn cb_doc_create_event(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let a0 = args.get(0);
    let ev_type = if a0.boolean_value(scope) {
        let Some(s) = a0.to_string(scope) else {
            return;
        };
        s.to_rust_string_lossy(scope)
    } else {
        String::new()
    };
    let cls_name = match ev_type.to_ascii_lowercase().as_str() {
        "event" | "events" | "htmlevents" | "svgevents" => Some("Event"),
        "customevent" | "customevents" => Some("CustomEvent"),
        "mouseevent" | "mouseevents" => Some("MouseEvent"),
        "keyboardevent" | "keyboardevents" => Some("KeyboardEvent"),
        "focusevent" => Some("FocusEvent"),
        "hashchangeevent" => Some("HashChangeEvent"),
        "inputevent" => Some("InputEvent"),
        "messageevent" => Some("MessageEvent"),
        "closeevent" => Some("CloseEvent"),
        "uievent" | "uievents" => Some("UIEvent"),
        "compositionevent" => Some("CompositionEvent"),
        "wheelevent" => Some("WheelEvent"),
        "pointerevent" => Some("PointerEvent"),
        "errorevent" => Some("ErrorEvent"),
        "popstateevent" => Some("PopStateEvent"),
        "animationevent" => Some("AnimationEvent"),
        "transitionevent" => Some("TransitionEvent"),
        "storageevent" => Some("StorageEvent"),
        _ => None,
    };
    let global = scope.get_current_context().global(scope);
    let Some(ctor) = cls_name
        .and_then(|cn| get_prop(scope, global, cn))
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        svg_throw_dom(
            scope,
            &format!("The provided event type ('{ev_type}') is invalid"),
            "NotSupportedError",
        );
        return;
    };
    let emp = v8_str(scope, "");
    if let Some(ev) = ctor.new_instance(scope, &[emp.into()]) {
        rv.set(ev.into());
    }
}

unsafe extern "C" fn cb_doc_create_range(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    if let Some(rc) =
        get_prop(scope, global, "Range").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        if let Some(r) = rc.new_instance(scope, &[]) {
            rv.set(r.into());
        }
    }
}

unsafe extern "C" fn cb_doc_get_selection(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    if get_prop(scope, this, "defaultView").is_some_and(|v| v.boolean_value(scope)) {
        let global = scope.get_current_context().global(scope);
        if let Some(s) = call_global(scope, global, "_selectionFor", &[this.into()]) {
            rv.set(s);
            return;
        }
    }
    rv.set_null();
}

// DOMImplementation methods: 0=createHTMLDocument, 1=createDocument,
// 2=createDocumentType, 3=hasFeature
unsafe extern "C" fn cb_doc_impl_mth(info: *const FunctionCallbackInfo) {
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
    let mode = cfg
        .get_index(scope, 0)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let owner_doc = cfg
        .get_index(scope, 1)
        .and_then(|sv| read_patch_slot(scope, sv));
    let global = scope.get_current_context().global(scope);
    match mode {
        0 => {
            let Some(dp) = get_prop(scope, global, "DOMParser")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                .and_then(|c| c.new_instance(scope, &[]))
            else {
                return;
            };
            let emp = v8_str(scope, "");
            let mt = v8_str(scope, "text/html");
            let Some(doc) = call_method(scope, dp, "parseFromString", &[emp.into(), mt.into()])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                return;
            };
            let Some(main_doc) = get_prop(scope, global, "document")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                return;
            };
            let Some(root) = get_prop(scope, doc, "documentElement")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                return;
            };
            let hk = v8_str(scope, "head");
            let tk = v8_str(scope, "title");
            let bk = v8_str(scope, "body");
            if let (Some(head), Some(tel), Some(body)) = (
                call_method(scope, main_doc, "createElement", &[hk.into()])
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                call_method(scope, main_doc, "createElement", &[tk.into()])
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                call_method(scope, main_doc, "createElement", &[bk.into()]),
            ) {
                if !args.get(0).is_null_or_undefined() {
                    let Some(ts) = args.get(0).to_string(scope) else {
                        return;
                    };
                    set_prop(scope, tel, "textContent", ts.into());
                }
                let _ = call_method(scope, head, "appendChild", &[tel.into()]);
                let _ = call_method(scope, root, "appendChild", &[head.into()]);
                let _ = call_method(scope, root, "appendChild", &[body]);
            }
            rv.set(doc.into());
        }
        1 => {
            let qn = args.get(1);
            let has_qn = qn.boolean_value(scope);
            let name_s = if has_qn {
                let Some(s) = qn.to_string(scope) else {
                    return;
                };
                s.to_rust_string_lossy(scope)
            } else {
                "root".to_string()
            };
            let safe: String = name_s
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
                .collect();
            let xml = if has_qn {
                format!("<{safe}></{safe}>")
            } else {
                String::new()
            };
            let Some(dp) = get_prop(scope, global, "DOMParser")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                .and_then(|c| c.new_instance(scope, &[]))
            else {
                return;
            };
            let xv = v8_str(scope, &xml);
            let mt = v8_str(scope, "application/xml");
            if let Some(doc) = call_method(scope, dp, "parseFromString", &[xv.into(), mt.into()])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let dt = args.get(2);
                if dt.boolean_value(scope) {
                    def_own_hidden(scope, doc, "_docType", dt);
                }
                rv.set(doc.into());
            }
        }
        2 => {
            let Some(ns_js) = args.get(0).to_string(scope) else {
                return;
            };
            let name = ns_js.to_rust_string_lossy(scope);
            if name.is_empty()
                || name
                    .chars()
                    .any(|c| matches!(c, '\t' | '\n' | '\x0c' | '\r' | ' ' | '>'))
            {
                svg_throw_dom(
                    scope,
                    &format!("The qualified name '{name}' contains an invalid character"),
                    "InvalidCharacterError",
                );
                return;
            }
            let pub_s = if args.get(1).is_undefined() {
                v8_str(scope, "")
            } else {
                let Some(s) = args.get(1).to_string(scope) else {
                    return;
                };
                s
            };
            let sys_s = if args.get(2).is_undefined() {
                v8_str(scope, "")
            } else {
                let Some(s) = args.get(2).to_string(scope) else {
                    return;
                };
                s
            };
            if let (Some(ops), Some(dt_ctor)) = (
                ops_obj(scope, global),
                get_prop(scope, global, "__diting_dtCtorSlot")
                    .and_then(|sv| read_patch_slot(scope, sv))
                    .or_else(|| get_prop(scope, global, "DocumentType"))
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
            ) {
                let emp = v8_str(scope, "");
                if let Some(cnid) = call_method(scope, ops, "op_create_comment_node", &[emp.into()])
                {
                    if let Some(dt) = dt_ctor
                        .new_instance(scope, &[cnid, ns_js.into(), pub_s.into(), sys_s.into()])
                    {
                        if let Some(od) = owner_doc {
                            def_own_hidden(scope, dt, "_ownerDocument", od);
                        }
                        rv.set(dt.into());
                    }
                }
            }
        }
        _ => rv.set_bool(true),
    }
}

// ---------- Installer -------------------------------------------------------

pub(crate) fn install_document<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    node_ctor: Local<'_, v8::Function>,
) -> Option<(Local<'s, v8::Function>, Local<'s, v8::Object>)> {
    let (doc_ctor, dp) =
        build_elem_sub_ctor(scope, global, "Document", node_ctor, cb_document_ctor, None)?;

    let ro = |scope: &mut v8::PinScope<'_, '_>, name: &str, code: i32| {
        let iv = v8::Integer::new(scope, code);
        svg_dacc(scope, dp, name, cb_doc_get, None, Some(iv.into()));
    };
    ro(scope, "documentElement", 0);
    ro(scope, "children", 1);
    ro(scope, "firstElementChild", 2);
    ro(scope, "lastElementChild", 3);
    ro(scope, "childElementCount", 4);
    ro(scope, "head", 5);
    ro(scope, "body", 6);
    svg_dmth(scope, dp, "cloneNode", 0, cb_doc_clone_node, None);
    ro(scope, "doctype", 7);

    // rw: title (get=8, set=0)
    {
        let g8 = v8::Integer::new(scope, 8);
        let s0 = v8::Integer::new(scope, 0);
        let gf = make_native_fn(scope, cb_doc_get, "get title", 0, Some(g8.into())).unwrap();
        let sf = make_native_fn(scope, cb_doc_set, "set title", 1, Some(s0.into())).unwrap();
        let mut d = PropertyDescriptor::new_from_get_set(gf.into(), sf.into());
        d.set_enumerable(true);
        d.set_configurable(true);
        let k: Local<Name> = v8_str(scope, "title").into();
        let _ = dp.define_property(scope, k, &d);
    }
    ro(scope, "URL", 9);
    ro(scope, "documentURI", 10);
    {
        let g11 = v8::Integer::new(scope, 11);
        let s1 = v8::Integer::new(scope, 1);
        let gf = make_native_fn(scope, cb_doc_get, "get dir", 0, Some(g11.into())).unwrap();
        let sf = make_native_fn(scope, cb_doc_set, "set dir", 1, Some(s1.into())).unwrap();
        let mut d = PropertyDescriptor::new_from_get_set(gf.into(), sf.into());
        d.set_enumerable(true);
        d.set_configurable(true);
        let k: Local<Name> = v8_str(scope, "dir").into();
        let _ = dp.define_property(scope, k, &d);
    }
    ro(scope, "referrer", 12);
    {
        let g13 = v8::Integer::new(scope, 13);
        let s2 = v8::Integer::new(scope, 2);
        let gf = make_native_fn(scope, cb_doc_get, "get domain", 0, Some(g13.into())).unwrap();
        let sf = make_native_fn(scope, cb_doc_set, "set domain", 1, Some(s2.into())).unwrap();
        let mut d = PropertyDescriptor::new_from_get_set(gf.into(), sf.into());
        d.set_enumerable(true);
        d.set_configurable(true);
        let k: Local<Name> = v8_str(scope, "domain").into();
        let _ = dp.define_property(scope, k, &d);
    }

    // location -> stash __diting_docLocDesc & delete from Document.prototype
    svg_dacc(
        scope,
        dp,
        "location",
        cb_doc_loc_get,
        Some(cb_doc_loc_set),
        None,
    );
    let lk: Local<Name> = v8_str(scope, "location").into();
    if let Some(ldesc) = dp.get_own_property_descriptor(scope, lk) {
        install_hidden_val(scope, global, "__diting_docLocDesc", ldesc);
        push_hide_list(scope, global, "__diting_docLocDesc");
    }
    let _ = dp.delete(scope, lk.into());

    ro(scope, "defaultView", 14);
    ro(scope, "nodeType", 15);
    ro(scope, "nodeName", 16);
    ro(scope, "ownerDocument", 17);
    ro(scope, "compatMode", 18);
    ro(scope, "characterSet", 19);
    ro(scope, "charset", 19);
    ro(scope, "inputEncoding", 19);
    ro(scope, "contentType", 20);
    ro(scope, "readyState", 21);
    ro(scope, "currentScript", 22);
    ro(scope, "hidden", 23);
    ro(scope, "visibilityState", 24);

    for (m, arity, code) in [
        ("getElementById", 1, 0),
        ("querySelector", 1, 1),
        ("querySelectorAll", 1, 2),
        ("getElementsByName", 1, 3),
    ] {
        let iv = v8::Integer::new(scope, code);
        svg_dmth(scope, dp, m, arity, cb_doc_query_mth, Some(iv.into()));
    }
    svg_dmth(
        scope,
        dp,
        "getElementsByTagName",
        1,
        cb_el_by_tag_name,
        None,
    );
    svg_dmth(
        scope,
        dp,
        "getElementsByTagNameNS",
        2,
        cb_el_by_tag_name_ns,
        None,
    );
    svg_dmth(
        scope,
        dp,
        "getElementsByClassName",
        1,
        cb_el_by_class_name,
        None,
    );
    svg_dmth(scope, dp, "createElement", 1, cb_doc_create_elem, None);
    svg_dmth(scope, dp, "createElementNS", 2, cb_doc_create_elem_ns, None);

    for (m, arity, code) in [
        ("createTextNode", 1, 0),
        ("createComment", 1, 1),
        ("createCDATASection", 1, 2),
        ("createProcessingInstruction", 2, 3),
        ("createDocumentFragment", 0, 4),
    ] {
        let a = v8::Array::new(scope, 1);
        let mv = v8::Integer::new(scope, code);
        a.set_index(scope, 0, mv.into());
        let s = alloc_patch_slot(scope, global, a.into());
        svg_dmth(scope, dp, m, arity, cb_doc_create_leaf, Some(s));
    }
    svg_dmth(scope, dp, "createEvent", 1, cb_doc_create_event, None);
    svg_dmth(scope, dp, "createRange", 0, cb_doc_create_range, None);
    svg_dmth(scope, dp, "getSelection", 0, cb_doc_get_selection, None);

    ro(scope, "activeElement", 25);
    ro(scope, "scrollingElement", 26);
    ro(scope, "implementation", 27);
    ro(scope, "styleSheets", 28);
    ro(scope, "forms", 29);
    ro(scope, "images", 30);
    ro(scope, "links", 31);
    ro(scope, "scripts", 32);
    {
        let g33 = v8::Integer::new(scope, 33);
        let s3 = v8::Integer::new(scope, 3);
        let gf = make_native_fn(scope, cb_doc_get, "get cookie", 0, Some(g33.into())).unwrap();
        let sf = make_native_fn(scope, cb_doc_set, "set cookie", 1, Some(s3.into())).unwrap();
        let mut d = PropertyDescriptor::new_from_get_set(gf.into(), sf.into());
        d.set_enumerable(true);
        d.set_configurable(true);
        let k: Local<Name> = v8_str(scope, "cookie").into();
        let _ = dp.define_property(scope, k, &d);
    }

    install_document_ops(scope, dp);
    set_prop(scope, global, "Document", doc_ctor.into());
    Some((doc_ctor, dp))
}
