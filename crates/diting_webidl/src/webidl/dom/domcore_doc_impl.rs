//! `Document` leaf/event/range factories, `DOMImplementation` methods,
//! and [`install_document`].
//! Split partner of `domcore_doc_d2.rs`.

use crate::webidl::core::v8_util::{priv_get, priv_set, webidl_cb};
use v8::{Local, Name, PropertyDescriptor};

use super::domcore_chardata::is_valid_pi_target_v8;
use super::domcore_doc::{
    cb_doc_clone_node, cb_doc_create_elem, cb_doc_create_elem_ns, cb_doc_get, cb_doc_loc_get,
    cb_doc_loc_set, cb_doc_query_mth, cb_doc_set, cb_document_ctor,
};
use super::domcore_doc_ops::install_document_ops;
use super::domcore_elem_query::{cb_el_by_class_name, cb_el_by_tag_name, cb_el_by_tag_name_ns};
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::{alloc_patch_slot, make_native_fn, read_patch_slot};
use crate::webidl::html::htmlelem_core::{build_elem_sub_ctor, def_own_hidden};
use crate::webidl::svg::svg_values::{svg_dacc, svg_dmth, svg_throw_dom};

// data slot: `[mode: 0=Text, 1=Comment, 2=CDATA, 3=PI, 4=DocumentFragment; ctors_arr]`
webidl_cb!(pub(crate) fn cb_doc_create_leaf(scope, args, mut rv) -> Option<()> {
    let cfg = read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())?;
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
    if let Some((mth, min_args)) = req_spec
        && !crate::webidl::finalize::finalize_ladders::check_min_args(scope, args.length(), min_args, "Document", mth)
        {
            return None;
        }
    let global = scope.get_current_context().global(scope);
    let this_doc = args.this();
    let set_owner =
        |scope: &mut v8::PinScope<'_, '_>, nid_i: i32, node: Local<'_, v8::Object>| {
            if get_prop(scope, global, "document")
                .is_none_or(|md| !md.strict_equals(this_doc.into()))
            {
                super::domcore_node_tree::mark_foreign_doc_active(scope, global);
                crate::webidl::core::v8_util::owner_doc_set(
                    scope,
                    global,
                    node.into(),
                    this_doc.into(),
                );
                let rid = crate::webidl::iframe::iframe_proto::doc_realm_id(scope, this_doc);
                if rid != 0 {
                    crate::dom_wrapper::record_node_creation_realm(scope, nid_i, rid);
                    let top_g = crate::webidl::iframe::iframe_context::top_global_for_child_global(
                        scope, global,
                    )
                    .unwrap_or(global);
                    crate::webidl::iframe::iframe_proto::reproto_host_obj_to_realm(
                        scope, top_g, rid, node,
                    );
                }
            }
        };
    match mode {
        0 => {
            let ts = args.get(0).to_string(scope)?;
            let s = ts.to_rust_string_lossy(scope);
            if let Some(nid_i) = crate::dom_direct::with_dom_tree(scope, |h| h.create_text_node(&s))
                && let Some(inst) = super::dom_wrap_sel::mint_text(scope, global, nid_i) {
                    crate::dom_wrapper::wrapper_insert_weak(scope, nid_i, inst);
                    set_owner(scope, nid_i, inst);
                    rv.set(inst.into());
                }
        }
        1 => {
            let ts = args.get(0).to_string(scope)?;
            let s = ts.to_rust_string_lossy(scope);
            if let Some(nid_i) =
                crate::dom_direct::with_dom_tree(scope, |h| h.create_comment_node(&s))
                && let Some(inst) = super::dom_wrap_sel::mint_comment(scope, global, nid_i) {
                    crate::dom_wrapper::wrapper_insert_weak(scope, nid_i, inst);
                    set_owner(scope, nid_i, inst);
                    rv.set(inst.into());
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
                return None;
            }
            let ds = args.get(0).to_string(scope)?;
            let s = ds.to_rust_string_lossy(scope);
            if s.contains("]]>") {
                svg_throw_dom(
                    scope,
                    "CDATA section data must not contain ']]>'",
                    "InvalidCharacterError",
                );
                return None;
            }
            if let Some(nid_i) =
                crate::dom_direct::with_dom_tree(scope, |h| h.create_cdata_section(&s))
                && let Some(inst) = super::dom_wrap_sel::mint_cdata(scope, global, nid_i) {
                    crate::dom_wrapper::wrapper_insert_weak(scope, nid_i, inst);
                    let cset = priv_get(scope, global, b"diting#g:cdataNids")
                        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
                        .unwrap_or_else(|| {
                            let s = v8::Set::new(scope);
                            priv_set(scope, global, b"diting#g:cdataNids", s.into());
                            s
                        });
                    let nid_v: Local<v8::Value> = v8::Integer::new(scope, nid_i).into();
                    let _ = cset.add(scope, nid_v);
                    set_owner(scope, nid_i, inst);
                    rv.set(inst.into());
                }
        }
        3 => {
            let tgt_js = args.get(0).to_string(scope)?;
            let dat_js = args.get(1).to_string(scope)?;
            if !is_valid_pi_target_v8(scope, tgt_js) {
                svg_throw_dom(
                    scope,
                    "Invalid processing instruction target",
                    "InvalidCharacterError",
                );
                return None;
            }
            if dat_js.to_rust_string_lossy(scope).contains("?>") {
                svg_throw_dom(
                    scope,
                    "Processing instruction data must not contain '?>'",
                    "InvalidCharacterError",
                );
                return None;
            }
            let tgt_s = tgt_js.to_rust_string_lossy(scope);
            let dat_s = dat_js.to_rust_string_lossy(scope);
            if let Some(nid_i) = crate::dom_direct::with_dom_tree_ref(scope, |d| {
                d.create_processing_instruction(&tgt_s, &dat_s)
            })
                && let Some(inst) =
                    super::dom_wrap_sel::mint_pi(scope, global, nid_i, tgt_js.into())
                {
                    crate::dom_wrapper::wrapper_insert_weak(scope, nid_i, inst);
                    set_owner(scope, nid_i, inst);
                    rv.set(inst.into());
                }
        }
        _ => {
            if let Some(nid_i) =
                crate::dom_direct::with_dom_tree(scope, |h| h.create_document_fragment())
                && let Some(frag) = super::dom_wrap_sel::mint_doc_fragment(scope, global, nid_i)
                {
                    crate::dom_wrapper::wrapper_insert_weak(scope, nid_i, frag);
                    set_owner(scope, nid_i, frag);
                    rv.set(frag.into());
                }
        }
    }
});

webidl_cb!(pub(crate) fn cb_doc_create_event(scope, args, mut rv) -> Option<()> {
    if !crate::webidl::finalize::finalize_ladders::check_min_args(scope, args.length(), 1, "Document", "createEvent")
    {
        return None;
    }
    let a0 = args.get(0);
    let ev_type = if a0.boolean_value(scope) {
        let s = a0.to_string(scope)?;
        s.to_rust_string_lossy(scope)
    } else {
        String::new()
    };
    let cls_name = match ev_type.to_ascii_lowercase().as_str() {
        "beforeunloadevent" => Some("BeforeUnloadEvent"),
        "compositionevent" => Some("CompositionEvent"),
        "textevent" => Some("TextEvent"),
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
        "touchevent" => {
            let k = v8_str(scope, "ontouchstart");
            if args.this().has(scope, k.into()).unwrap_or(false) {
                Some("TouchEvent")
            } else {
                None
            }
        }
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
        return None;
    };
    let emp = v8_str(scope, "");
    let ev_opt = if matches!(cls_name, Some("BeforeUnloadEvent" | "TextEvent")) {
        let base_name = if cls_name == Some("TextEvent") {
            "UIEvent"
        } else {
            "Event"
        };
        let ev_ctor = get_prop(scope, global, base_name)
            .and_then(|v| Local::<v8::Function>::try_from(v).ok());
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
});

webidl_cb!(pub(crate) fn cb_doc_create_range(scope, global, args, mut rv) {
    let this = args.this();
    if let Some(rc) =
        get_prop(scope, global, "Range").and_then(|v| Local::<v8::Function>::try_from(v).ok())
        && let Some(r) = rc.new_instance(scope, &[]) {
            set_prop(scope, r, "_sc", this.into());
            set_prop(scope, r, "_ec", this.into());
            super::range::latch_range_realm_from_doc(scope, global, r, this.into());
            super::range::register_live_range_node(scope, global, r, this.into());
            let rid = crate::webidl::iframe::iframe_proto::doc_realm_id(scope, this);
            if rid != 0 {
                let top_g = crate::webidl::iframe::iframe_context::top_global_for_child_global(
                    scope, global,
                )
                .unwrap_or(global);
                crate::webidl::iframe::iframe_proto::reproto_host_obj_to_realm(
                    scope, top_g, rid, r,
                );
            }
            rv.set(r.into());
        }
});

webidl_cb!(pub(crate) fn cb_doc_get_selection(scope, args, mut rv) {
    let this = args.this();
    if get_prop(scope, this, "defaultView").is_some_and(|v| v.boolean_value(scope)) {
        let global = scope.get_current_context().global(scope);
        if let Some(s) = call_global(scope, global, "_selectionFor", &[this.into()]) {
            rv.set(s);
            return;
        }
    }
    rv.set_null();
});

// DOMImplementation methods: 0=createHTMLDocument, 1=createDocument,
// 2=createDocumentType, 3=hasFeature
webidl_cb!(pub(crate) fn cb_doc_impl_mth(scope, args, mut rv) -> Option<()> {
    let cfg = read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())?;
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
            let doc_ctor = get_prop(scope, global, "Document")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
            let doc = doc_ctor.new_instance(scope, &[])?;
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
                if let Ok(od_obj) = Local::<v8::Object>::try_from(od) {
                    let rid = crate::webidl::iframe::iframe_proto::doc_realm_id(scope, od_obj);
                    if rid != 0 {
                        crate::webidl::iframe::iframe_proto::set_doc_realm_id(scope, doc, rid);
                        if let Some(dnid) =
                            crate::dom_wrapper::dom_node_nid(scope, doc).filter(|&n| n >= 0)
                        {
                            crate::dom_wrapper::record_node_creation_realm(scope, dnid, rid);
                        }
                        let top_g =
                            crate::webidl::iframe::iframe_context::top_global_for_child_global(
                                scope, global,
                            )
                            .unwrap_or(global);
                        crate::webidl::iframe::iframe_proto::reproto_host_obj_to_realm(
                            scope, top_g, rid, doc,
                        );
                    }
                }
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
                    let ts = args.get(0).to_string(scope)?;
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
            if !crate::webidl::core::value_families::require_args(
                scope,
                args.length(),
                2,
                "Failed to execute 'createDocument' on 'DOMImplementation'",
            ) {
                return None;
            }
            let ns_arg = args.get(0);
            let ns_opt = if ns_arg.is_null_or_undefined() {
                None
            } else {
                let s = ns_arg.to_string(scope)?;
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
                let s = qn_arg.to_string(scope)?;
                s.to_rust_string_lossy(scope)
            };
            let dt_arg = args.get(2);
            let dt_obj = if dt_arg.is_null_or_undefined() {
                None
            } else {
                let valid_dt = Local::<v8::Object>::try_from(dt_arg).ok().filter(|o| {
                    let is_inst = crate::webidl::core::value_families::is_instance_of_global(
                        scope,
                        global,
                        (*o).into(),
                        "DocumentType",
                    );
                    is_inst && crate::dom_wrapper::dom_node_nid(scope, *o).is_some()
                });
                if valid_dt.is_none() {
                    crate::webidl::core::convert::throw_type_error(
                        scope,
                        "Failed to execute 'createDocument' on 'DOMImplementation': parameter 3 is not of type 'DocumentType'.",
                    );
                    return None;
                }
                valid_dt
            };
            if !qn_s.is_empty()
                && super::dom_names::validate_and_extract_element(scope, ns_opt.clone(), &qn_s)
                    .is_none()
            {
                return None;
            }
            let ct = match ns_opt.as_deref() {
                Some("http://www.w3.org/1999/xhtml") => "application/xhtml+xml",
                Some("http://www.w3.org/2000/svg") => "image/svg+xml",
                _ => "application/xml",
            };
            let doc_ctor = get_prop(scope, global, "Document")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
            let doc = doc_ctor.new_instance(scope, &[])?;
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
                if let Ok(od_obj) = Local::<v8::Object>::try_from(od) {
                    let rid = crate::webidl::iframe::iframe_proto::doc_realm_id(scope, od_obj);
                    if rid != 0 {
                        crate::webidl::iframe::iframe_proto::set_doc_realm_id(scope, doc, rid);
                        if let Some(dnid) =
                            crate::dom_wrapper::dom_node_nid(scope, doc).filter(|&n| n >= 0)
                        {
                            crate::dom_wrapper::record_node_creation_realm(scope, dnid, rid);
                        }
                        let top_g =
                            crate::webidl::iframe::iframe_context::top_global_for_child_global(
                                scope, global,
                            )
                            .unwrap_or(global);
                        crate::webidl::iframe::iframe_proto::reproto_host_obj_to_realm(
                            scope, top_g, rid, doc,
                        );
                    }
                }
            }
            if let Some(dt) = dt_obj {
                let _ = crate::webidl::window::face::adopt_node_impl(scope, global, doc, dt.into());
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
            let ns_js = args.get(0).to_string(scope)?;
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
                return None;
            }
            let pub_s = if args.get(1).is_undefined() {
                v8_str(scope, "")
            } else {

                args.get(1).to_string(scope)?
            };
            let sys_s = if args.get(2).is_undefined() {
                v8_str(scope, "")
            } else {

                args.get(2).to_string(scope)?
            };
            let name_s = ns_js.to_rust_string_lossy(scope);
            let pub_rs = pub_s.to_rust_string_lossy(scope);
            let sys_rs = sys_s.to_rust_string_lossy(scope);
            if let Some(nid_i) = crate::dom_direct::with_dom_tree_ref(scope, |d| {
                d.create_doctype(&name_s, &pub_rs, &sys_rs)
            })
                && let Some(dt) = super::dom_wrap_sel::mint_doctype(
                    scope,
                    global,
                    nid_i,
                    ns_js.into(),
                    pub_s.into(),
                    sys_s.into(),
                ) {
                    crate::dom_wrapper::wrapper_insert_weak(scope, nid_i, dt);
                    if let Some(od) = owner_doc {
                        def_own_hidden(scope, dt, "_ownerDocument", od);
                        crate::webidl::core::v8_util::owner_doc_set(scope, global, dt.into(), od);
                        if let Ok(od_obj) = Local::<v8::Object>::try_from(od) {
                            let rid =
                                crate::webidl::iframe::iframe_proto::doc_realm_id(scope, od_obj);
                            if rid != 0 {
                                crate::dom_wrapper::record_node_creation_realm(scope, nid_i, rid);
                                let top_g =
                                    crate::webidl::iframe::iframe_context::top_global_for_child_global(
                                        scope, global,
                                    )
                                    .unwrap_or(global);
                                crate::webidl::iframe::iframe_proto::reproto_host_obj_to_realm(
                                    scope, top_g, rid, dt,
                                );
                            }
                        }
                    }
                    rv.set(dt.into());
                }
        }
        _ => rv.set_bool(true),
    }
});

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
        priv_set(scope, global, b"diting#g:docLocDesc", ldesc);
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
