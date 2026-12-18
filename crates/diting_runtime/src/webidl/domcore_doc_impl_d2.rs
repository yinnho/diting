//! Phase D2b-2: `Document` leaf/event/range factories, `DOMImplementation` methods,
//! and [`install_document`].
//! Split partner of `domcore_doc_d2.rs`.

use v8::{
    FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, PropertyDescriptor, ReturnValue,
};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::dom_shims_d1c::install_hidden_val;
use super::domcore_chardata_d2::is_valid_pi_target_v8;
use super::domcore_doc_d2::{
    cb_doc_clone_node, cb_doc_create_elem, cb_doc_create_elem_ns, cb_doc_get, cb_doc_loc_get,
    cb_doc_loc_set, cb_doc_query_mth, cb_doc_set, cb_document_ctor,
};
use super::domcore_doc_ops_d2::install_document_ops;
use super::domcore_elem_query_d2::{cb_el_by_class_name, cb_el_by_tag_name, cb_el_by_tag_name_ns};
use super::domcore_node_d2::{dom_checked, ops_obj, wrap_node};
use super::finalize_window::{alloc_patch_slot, make_native_fn, read_patch_slot};
use super::htmlelem_core_d2::{build_elem_sub_ctor, def_own_hidden, push_hide_list};
use super::svg_values_d1q::{svg_dacc, svg_dmth, svg_throw_dom};

// data slot: `[mode: 0=Text, 1=Comment, 2=CDATA, 3=PI, 4=DocumentFragment; ctors_arr]`
pub(super) unsafe extern "C" fn cb_doc_create_leaf(info: *const FunctionCallbackInfo) {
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
    let req_spec = match mode {
        0 => Some(("createTextNode", 1)),
        1 => Some(("createComment", 1)),
        2 => Some(("createCDATASection", 1)),
        3 => Some(("createProcessingInstruction", 2)),
        _ => None,
    };
    if let Some((mth, min_args)) = req_spec {
        if !super::finalize_ladders::check_min_args(scope, args.length(), min_args, "Document", mth)
        {
            return;
        }
    }
    let global = scope.get_current_context().global(scope);
    let cache = get_prop(scope, global, "_cache").and_then(|v| Local::<v8::Map>::try_from(v).ok());
    let this_doc = args.this();
    let set_owner = |scope: &mut v8::PinScope<'_, '_>, node: Local<'_, v8::Value>| {
        if get_prop(scope, global, "document").is_none_or(|md| !md.strict_equals(this_doc.into())) {
            super::domcore_node_tree_d2::mark_foreign_doc_active(scope, global);
            if let Some(od) = get_prop(scope, global, "__diting_ownerDocs")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let _ = call_method(scope, od, "set", &[node, this_doc.into()]);
            }
        }
    };
    match mode {
        0 => {
            let Some(ts) = args.get(0).to_string(scope) else {
                return;
            };
            if let Some(ops) = ops_obj(scope, global) {
                if let Some(nid) = call_method(scope, ops, "op_create_text_node", &[ts.into()]) {
                    let w = wrap_node(scope, global, nid);
                    set_owner(scope, w);
                    rv.set(w);
                }
            }
        }
        1 => {
            let Some(ts) = args.get(0).to_string(scope) else {
                return;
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
                        set_owner(scope, inst.into());
                        rv.set(inst.into());
                    }
                }
            }
        }
        2 => {
            let ct = get_prop(scope, this_doc, "contentType")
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
                        let cset = get_prop(scope, global, "__diting_cdataNids")
                            .and_then(|v| Local::<v8::Set>::try_from(v).ok())
                            .unwrap_or_else(|| {
                                let s = v8::Set::new(scope);
                                install_hidden_val(scope, global, "__diting_cdataNids", s.into());
                                s
                            });
                        let _ = cset.add(scope, nid);
                        set_owner(scope, inst.into());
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
            if !is_valid_pi_target_v8(scope, tgt_js) {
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
                if let Some(nid) = call_method(
                    scope,
                    ops,
                    "op_create_processing_instruction",
                    &[tgt_js.into(), dat_js.into()],
                ) {
                    let mint = get_prop(scope, global, "__diting_ctorMint")
                        .unwrap_or_else(|| v8::undefined(scope).into());
                    if let Some(inst) = pi_ctor.new_instance(scope, &[mint, nid, tgt_js.into()]) {
                        if let Some(c) = cache {
                            let _ = c.set(scope, nid, inst.into());
                        }
                        set_owner(scope, inst.into());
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
                    set_owner(scope, frag.into());
                    rv.set(frag.into());
                }
            }
        }
    }
}

pub(super) unsafe extern "C" fn cb_doc_create_event(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if !super::finalize_ladders::check_min_args(scope, args.length(), 1, "Document", "createEvent")
    {
        return;
    }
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
        "beforeunloadevent" => Some("BeforeUnloadEvent"),
        "compositionevent" | "textevent" => Some("CompositionEvent"),
        "customevent" => Some("CustomEvent"),
        "devicemotionevent" => Some("DeviceMotionEvent"),
        "deviceorientationevent" => Some("DeviceOrientationEvent"),
        "dragevent" => Some("DragEvent"),
        "event" | "events" | "htmlevents" | "svgevents" => Some("Event"),
        "focusevent" => Some("FocusEvent"),
        "hashchangeevent" => Some("HashChangeEvent"),
        "keyboardevent" => Some("KeyboardEvent"),
        "messageevent" => Some("MessageEvent"),
        "mouseevent" | "mouseevents" => Some("MouseEvent"),
        "storageevent" => Some("StorageEvent"),
        "touchevent" => Some("TouchEvent"),
        "uievent" | "uievents" => Some("UIEvent"),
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
    let ev_opt = if cls_name == Some("BeforeUnloadEvent") {
        let ev_ctor =
            get_prop(scope, global, "Event").and_then(|v| Local::<v8::Function>::try_from(v).ok());
        let proto = get_prop(scope, ctor.into(), "prototype");
        ev_ctor
            .and_then(|c| c.new_instance(scope, &[emp.into()]))
            .inspect(|ev| {
                if let Some(p) = proto.filter(|v| v.is_object()) {
                    let _ = ev.set_prototype(scope, p);
                }
            })
    } else {
        ctor.new_instance(scope, &[emp.into()])
    };
    if let Some(ev) = ev_opt {
        if let Some(st) = crate::native::event::state_of(scope, ev) {
            let tr = v8::Boolean::new(scope, true);
            st.set_index(scope, crate::native::event::S_UNINITIALIZED, tr.into());
        }
        rv.set(ev.into());
    }
}

pub(super) unsafe extern "C" fn cb_doc_create_range(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    if let Some(rc) =
        get_prop(scope, global, "Range").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        if let Some(r) = rc.new_instance(scope, &[]) {
            set_prop(scope, r, "_sc", this.into());
            set_prop(scope, r, "_ec", this.into());
            super::range_d1n::register_live_range_node(scope, global, r, this.into());
            rv.set(r.into());
        }
    }
}

pub(super) unsafe extern "C" fn cb_doc_get_selection(info: *const FunctionCallbackInfo) {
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
pub(super) unsafe extern "C" fn cb_doc_impl_mth(info: *const FunctionCallbackInfo) {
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
            let Some(doc_ctor) = get_prop(scope, global, "Document")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            else {
                return;
            };
            let Some(doc) = doc_ctor.new_instance(scope, &[]) else {
                return;
            };
            if let Some(proto) = get_prop(scope, global, "HTMLDocument")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|c| get_prop(scope, c, "prototype"))
            {
                doc.set_prototype(scope, proto);
            }
            let html_ct = v8_str(scope, "text/html");
            def_own_hidden(scope, doc, "_contentType", html_ct.into());
            if let Some(od) = owner_doc {
                def_own_hidden(scope, doc, "_creatorDoc", od);
            }
            if let Some(imp) = get_prop(scope, doc, "implementation")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let h = v8_str(scope, "html");
                let e = v8_str(scope, "");
                if let Some(dt) = call_method(
                    scope,
                    imp,
                    "createDocumentType",
                    &[h.into(), e.into(), e.into()],
                ) {
                    let _ = call_method(scope, doc, "appendChild", &[dt]);
                }
            }
            let html_k = v8_str(scope, "html");
            let head_k = v8_str(scope, "head");
            let body_k = v8_str(scope, "body");
            if let (Some(html), Some(head), Some(body)) = (
                call_method(scope, doc, "createElement", &[html_k.into()])
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                call_method(scope, doc, "createElement", &[head_k.into()])
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                call_method(scope, doc, "createElement", &[body_k.into()]),
            ) {
                if args.length() >= 1 && !args.get(0).is_undefined() {
                    let Some(ts) = args.get(0).to_string(scope) else {
                        return;
                    };
                    let tk = v8_str(scope, "title");
                    if let Some(tel) = call_method(scope, doc, "createElement", &[tk.into()])
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        if let Some(tn) = call_method(scope, doc, "createTextNode", &[ts.into()]) {
                            let _ = call_method(scope, tel, "appendChild", &[tn]);
                        }
                        let _ = call_method(scope, head, "appendChild", &[tel.into()]);
                    }
                }
                let _ = call_method(scope, html, "appendChild", &[head.into()]);
                let _ = call_method(scope, html, "appendChild", &[body]);
                let _ = call_method(scope, doc, "appendChild", &[html.into()]);
            }
            rv.set(doc.into());
        }
        1 => {
            if !super::value_families::require_args(
                scope,
                args.length(),
                2,
                "Failed to execute 'createDocument' on 'DOMImplementation'",
            ) {
                return;
            }
            let ns_arg = args.get(0);
            let ns_opt = if ns_arg.is_null_or_undefined() {
                None
            } else {
                let Some(s) = ns_arg.to_string(scope) else {
                    return;
                };
                let rs = s.to_rust_string_lossy(scope);
                if rs.is_empty() {
                    None
                } else {
                    Some(rs)
                }
            };
            let qn_arg = args.get(1);
            let qn_s = if qn_arg.is_null() {
                String::new()
            } else {
                let Some(s) = qn_arg.to_string(scope) else {
                    return;
                };
                s.to_rust_string_lossy(scope)
            };
            let dt_arg = args.get(2);
            let dt_obj = if dt_arg.is_null_or_undefined() {
                None
            } else {
                let valid_dt = Local::<v8::Object>::try_from(dt_arg).ok().filter(|o| {
                    let is_inst = get_prop(scope, global, "DocumentType")
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        .and_then(|c| o.instance_of(scope, c))
                        .unwrap_or(false);
                    is_inst && get_prop(scope, *o, "_nid").is_some_and(|v| v.is_number())
                });
                if valid_dt.is_none() {
                    super::convert::throw_type_error(
                        scope,
                        "Failed to execute 'createDocument' on 'DOMImplementation': parameter 3 is not of type 'DocumentType'.",
                    );
                    return;
                }
                valid_dt
            };
            if !qn_s.is_empty()
                && super::dom_names::validate_and_extract_element(scope, ns_opt.clone(), &qn_s)
                    .is_none()
            {
                return;
            }
            let ct = match ns_opt.as_deref() {
                Some("http://www.w3.org/1999/xhtml") => "application/xhtml+xml",
                Some("http://www.w3.org/2000/svg") => "image/svg+xml",
                _ => "application/xml",
            };
            let Some(doc_ctor) = get_prop(scope, global, "Document")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            else {
                return;
            };
            let Some(doc) = doc_ctor.new_instance(scope, &[]) else {
                return;
            };
            if let Some(xp) = get_prop(scope, global, "XMLDocument")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|c| get_prop(scope, c, "prototype"))
                .filter(|v| v.is_object())
            {
                let _ = doc.set_prototype(scope, xp);
            }
            let ctv = v8_str(scope, ct);
            def_own_hidden(scope, doc, "_contentType", ctv.into());
            if let Some(od) = owner_doc {
                def_own_hidden(scope, doc, "_creatorDoc", od);
            }
            if let Some(dt) = dt_obj {
                let _ = super::face_d1q::adopt_node_impl(scope, global, doc, dt.into());
                let _ = call_method(scope, doc, "appendChild", &[dt.into()]);
            }
            if !qn_s.is_empty() {
                let nsv: Local<v8::Value> = match ns_opt.as_deref() {
                    Some(s) => v8_str(scope, s).into(),
                    None => v8::null(scope).into(),
                };
                let qnv = v8_str(scope, &qn_s);
                if let Some(root_el) =
                    call_method(scope, doc, "createElementNS", &[nsv, qnv.into()])
                {
                    let _ = call_method(scope, doc, "appendChild", &[root_el]);
                }
            }
            rv.set(doc.into());
        }
        2 => {
            let Some(ns_js) = args.get(0).to_string(scope) else {
                return;
            };
            let name = ns_js.to_rust_string_lossy(scope);
            if name
                .chars()
                .any(|c| matches!(c, '\0' | '\t' | '\n' | '\x0c' | '\r' | ' ' | '>'))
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
                if let Some(dnid) = call_method(
                    scope,
                    ops,
                    "op_create_doctype",
                    &[ns_js.into(), pub_s.into(), sys_s.into()],
                ) {
                    if let Some(dt) = dt_ctor
                        .new_instance(scope, &[dnid, ns_js.into(), pub_s.into(), sys_s.into()])
                    {
                        if let Some(c) = get_prop(scope, global, "_cache")
                            .and_then(|v| Local::<v8::Map>::try_from(v).ok())
                        {
                            let _ = c.set(scope, dnid, dt.into());
                        }
                        if let Some(od) = owner_doc {
                            def_own_hidden(scope, dt, "_ownerDocument", od);
                            if let Some(wm) = get_prop(scope, global, "__diting_ownerDocs")
                                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                            {
                                let _ = call_method(scope, wm, "set", &[dt.into(), od]);
                            }
                        }
                        rv.set(dt.into());
                    }
                }
            }
        }
        _ => rv.set_bool(true),
    }
}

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
    let doc_tag = v8::Integer::new(scope, 1);
    svg_dmth(
        scope,
        dp,
        "getElementsByTagName",
        1,
        cb_el_by_tag_name,
        Some(doc_tag.into()),
    );
    svg_dmth(
        scope,
        dp,
        "getElementsByTagNameNS",
        2,
        cb_el_by_tag_name_ns,
        Some(doc_tag.into()),
    );
    svg_dmth(
        scope,
        dp,
        "getElementsByClassName",
        1,
        cb_el_by_class_name,
        Some(doc_tag.into()),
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
    super::finalize_ladders::mark_proto_self_arity_batch(
        scope,
        dp,
        "Document",
        &[
            ("getElementById", 1, false),
            ("querySelector", 1, false),
            ("querySelectorAll", 1, false),
            ("getElementsByName", 1, false),
            ("getElementsByTagName", 1, false),
            ("getElementsByTagNameNS", 2, false),
            ("getElementsByClassName", 1, false),
            ("createTextNode", 1, false),
            ("createComment", 1, false),
            ("createCDATASection", 1, false),
            ("createProcessingInstruction", 2, false),
            ("createEvent", 1, false),
        ],
    );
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
