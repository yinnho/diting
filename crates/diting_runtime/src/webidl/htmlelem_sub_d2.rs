//! Phase D2a: `HTMLTemplateElement`, `HTMLSlotElement`, text-reflecting
//! properties, and `install_htmlelem_core` subclass wiring, split out of
//! `htmlelem_core_d2.rs`.

use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::crypto_keys_d1p::{set_bool, set_str};
use super::dom_shims_d1c::install_hidden_val;
use super::finalize_window::{alloc_patch_slot, make_native_fn, RawCb};
use super::htmlelem_core_d2::{
    build_elem_sub_ctor, cb_anchor_part_get, cb_anchor_part_set, cb_elem_sheet_get,
    cb_html_interface_fn, cb_html_sub_ctor, cb_htmlelement_ctor, cb_img_src_set, cb_media_src_set,
    cb_resolved_href_get, cb_resolved_src_get, cb_script_src_set, cb_simple_attr_set,
    def_own_hidden, html_interface_impl, push_hide_list, ANCHOR_PARTS,
};
use super::svg_values_d1q::{svg_dacc, svg_dmth, svg_proto, svg_throw_type};

/// HTML §4.12.3: appropriate template contents owner document.
/// Every document that is not itself an associated inert template document
/// owns a lazily created inert template document (even if it has no browsing
/// context, e.g. `createHTMLDocument()`). Preserve XML/XHTML contentType.
pub(crate) fn appropriate_template_owner_doc<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'s, v8::Object>,
) -> Local<'s, v8::Object> {
    if get_prop(scope, doc, "_isInertTemplateDoc").is_some_and(|v| v.boolean_value(scope)) {
        return doc;
    }
    if let Some(inert) = get_prop(scope, doc, "_inertTemplateDoc")
        .filter(|v| v.is_object() && !v.is_null())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        return inert;
    }
    if let Some(doc_ctor) =
        get_prop(scope, global, "Document").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        if let Some(inert) = doc_ctor.new_instance(scope, &[]) {
            let src_ct = get_prop(scope, doc, "contentType")
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_else(|| "text/html".to_string());
            let ct_s = if src_ct.is_empty() {
                "text/html"
            } else {
                src_ct.as_str()
            };
            let ct = v8_str(scope, ct_s);
            let bt = v8::Boolean::new(scope, true);
            def_own_hidden(scope, inert, "_contentType", ct.into());
            def_own_hidden(scope, inert, "_isInertTemplateDoc", bt.into());
            def_own_hidden(scope, doc, "_inertTemplateDoc", inert.into());
            super::domcore_node_tree_d2::mark_foreign_doc_active(scope, global);
            return inert;
        }
    }
    doc
}

fn assign_template_content_owner(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    tpl: Local<'_, v8::Object>,
    content: Local<'_, v8::Object>,
) {
    let owner = get_prop(scope, tpl, "ownerDocument")
        .filter(|v| v.is_object() && !v.is_null())
        .or_else(|| get_prop(scope, global, "document"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let Some(owner_doc) = owner else {
        return;
    };
    let tpl_doc = appropriate_template_owner_doc(scope, global, owner_doc);
    def_own_hidden(scope, content, "_templateHost", tpl.into());
    if let Some(od) = get_prop(scope, global, "__diting_ownerDocs")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let _ = call_method(scope, od, "set", &[content.into(), tpl_doc.into()]);
    }
}

pub(super) unsafe extern "C" fn cb_template_content_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    let cmd = v8_str(scope, "template_contents");
    let nid_in = get_prop(scope, this, "_nid").unwrap_or_else(|| v8::undefined(scope).into());
    let nid_opt = call_global(scope, global, "_dom", &[cmd.into(), nid_in])
        .and_then(|v| v.number_value(scope))
        .filter(|n| !n.is_nan() && *n >= 0.0);
    if let Some(nid_f) = nid_opt {
        let nid_v = v8::Number::new(scope, nid_f);
        if let Some(cache) =
            get_prop(scope, global, "_cache").and_then(|v| Local::<v8::Map>::try_from(v).ok())
        {
            let hit = cache
                .get(scope, nid_v.into())
                .filter(|v| !v.is_undefined())
                .and_then(|v| Local::<v8::Object>::try_from(v).ok());
            let content = match hit {
                Some(c) => c,
                None => {
                    let Some(df_ctor) = get_prop(scope, global, "DocumentFragment")
                        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                    else {
                        return;
                    };
                    let mint = get_prop(scope, global, "__diting_ctorMint")
                        .unwrap_or_else(|| v8::undefined(scope).into());
                    let Some(c) = df_ctor.new_instance(scope, &[mint, nid_v.into()]) else {
                        return;
                    };
                    let _ = cache.set(scope, nid_v.into(), c.into());
                    assign_template_content_owner(scope, global, this, c);
                    c
                }
            };
            set_str(scope, content, "_fragmentContext", "template");
            rv.set(content.into());
            return;
        }
    }
    if let Some(tc) = get_prop(scope, this, "_templateContent")
        .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
    {
        rv.set(tc);
        return;
    }
    if let Some(doc) =
        get_prop(scope, global, "document").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(frag) = call_method(scope, doc, "createDocumentFragment", &[]) {
            if let Ok(fo) = Local::<v8::Object>::try_from(frag) {
                assign_template_content_owner(scope, global, this, fo);
            }
            def_own_hidden(scope, this, "_templateContent", frag);
            rv.set(frag);
        }
    }
}

fn slot_walk<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'s, v8::Object>,
    flatten: bool,
    seen: Local<'_, v8::Set>,
    out: &mut Vec<Local<'s, v8::Object>>,
) {
    slot_walk_depth(scope, global, el, flatten, seen, out, 0);
}

fn slot_walk_depth<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'s, v8::Object>,
    flatten: bool,
    seen: Local<'_, v8::Set>,
    out: &mut Vec<Local<'s, v8::Object>>,
    depth: usize,
) {
    if depth >= 256 || scope.is_execution_terminating() {
        return;
    }
    if seen.has(scope, el.into()).unwrap_or(false) {
        return;
    }
    let _ = seen.add(scope, el.into());
    let cmd = v8_str(scope, "assigned_nodes");
    let nid = get_prop(scope, el, "_nid").unwrap_or_else(|| v8::undefined(scope).into());
    let raw = call_global(scope, global, "_domParse", &[cmd.into(), nid]);
    let mut kid_nids: Vec<Local<v8::Value>> = Vec::new();
    match raw {
        None => {}
        Some(v) if v.is_null_or_undefined() => {}
        Some(v) => {
            if let Ok(arr) = Local::<v8::Array>::try_from(v) {
                if arr.length() > 0 {
                    for i in 0..arr.length().min(100_000) {
                        if let Some(kv) = arr.get_index(scope, i) {
                            kid_nids.push(kv);
                        }
                    }
                } else if flatten {
                    if let Some(cn) = get_prop(scope, el, "childNodes")
                        .and_then(|x| Local::<v8::Object>::try_from(x).ok())
                    {
                        const MAX_SLOT_FALLBACK_KIDS: u32 = 100_000;
                        let len = get_prop(scope, cn, "length")
                            .and_then(|x| x.uint32_value(scope))
                            .unwrap_or(0)
                            .min(MAX_SLOT_FALLBACK_KIDS);
                        for i in 0..len {
                            if (i & 0x3ff) == 0 && scope.is_execution_terminating() {
                                break;
                            }
                            if let Some(co) = cn
                                .get_index(scope, i)
                                .and_then(|x| Local::<v8::Object>::try_from(x).ok())
                            {
                                if let Some(kn) = get_prop(scope, co, "_nid") {
                                    kid_nids.push(kn);
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    for kn in kid_nids {
        let Some(w) = call_global(scope, global, "_wrap", &[kn])
            .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        let is_slot = flatten
            && get_prop(scope, w, "nodeType").and_then(|v| v.int32_value(scope)) == Some(1)
            && get_prop(scope, w, "localName")
                .and_then(|v| v.to_string(scope))
                .is_some_and(|s| s.to_rust_string_lossy(scope) == "slot");
        if is_slot {
            slot_walk_depth(scope, global, w, flatten, seen, out, depth + 1);
        } else {
            out.push(w);
        }
    }
}

pub(super) unsafe extern "C" fn cb_slot_assigned_nodes(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let flatten = Local::<v8::Object>::try_from(args.get(0))
        .ok()
        .and_then(|o| get_prop(scope, o, "flatten"))
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false);
    let global = scope.get_current_context().global(scope);
    let seen = v8::Set::new(scope);
    let mut out = Vec::new();
    slot_walk(scope, global, args.this(), flatten, seen, &mut out);
    let arr = v8::Array::new(scope, out.len() as i32);
    for (i, n) in out.into_iter().enumerate() {
        arr.set_index(scope, i as u32, n.into());
    }
    rv.set(arr.into());
}

pub(super) unsafe extern "C" fn cb_slot_assigned_elements(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if args.data().int32_value(scope) == Some(1) {
        // HTMLSlotElement.prototype.assign(...nodes)
        let global = scope.get_current_context().global(scope);
        let this = args.this();
        let is_slot = get_prop(scope, this, "localName")
            .and_then(|v| v.to_string(scope))
            .is_some_and(|s| s.to_rust_string_lossy(scope) == "slot");
        if !is_slot {
            svg_throw_type(scope, "Illegal invocation");
            return;
        }
        let mut nids = Vec::with_capacity(args.length() as usize);
        for i in 0..args.length() {
            let arg = args.get(i);
            let valid_nid = Local::<v8::Object>::try_from(arg).ok().and_then(|o| {
                let nt = get_prop(scope, o, "nodeType").and_then(|v| v.int32_value(scope))?;
                if nt == 1 || nt == 3 {
                    get_prop(scope, o, "_nid").and_then(|v| v.uint32_value(scope))
                } else {
                    None
                }
            });
            let Some(nid) = valid_nid else {
                svg_throw_type(
                    scope,
                    "Failed to execute 'assign' on 'HTMLSlotElement': parameter is not of type '(Element or Text)'.",
                );
                return;
            };
            nids.push(nid.to_string());
        }
        let Some(slot_nid) = get_prop(scope, this, "_nid") else {
            return;
        };
        let cmd = v8_str(scope, "assign_manual_slot");
        let csv = v8_str(scope, &nids.join(","));
        if let Some(changed) = call_global(
            scope,
            global,
            "_domParse",
            &[cmd.into(), slot_nid, csv.into()],
        ) {
            super::domcore_sub_d2::enqueue_slotchange_nids(scope, global, changed);
        }
        return;
    }
    let Some(nodes) = call_method(scope, args.this(), "assignedNodes", &[args.get(0)])
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let mut els = Vec::new();
    for i in 0..nodes.length() {
        if let Some(no) = nodes
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if get_prop(scope, no, "nodeType").and_then(|v| v.int32_value(scope)) == Some(1) {
                els.push(no);
            }
        }
    }
    let arr = v8::Array::new(scope, els.len() as i32);
    for (i, e) in els.into_iter().enumerate() {
        arr.set_index(scope, i as u32, e.into());
    }
    rv.set(arr.into());
}

pub(super) unsafe extern "C" fn cb_text_content_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if args.data().int32_value(scope) == Some(1) {
        let mut out = String::new();
        if let Some(cn) = get_prop(scope, args.this(), "childNodes")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let len = get_prop(scope, cn, "length")
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            for i in 0..len {
                if let Some(ch) = cn
                    .get_index(scope, i)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let nt = get_prop(scope, ch, "nodeType")
                        .and_then(|v| v.int32_value(scope))
                        .unwrap_or(0);
                    if nt == 3 || nt == 4 {
                        if let Some(d) = get_prop(scope, ch, "data").filter(|v| v.is_string()) {
                            out.push_str(&d.to_rust_string_lossy(scope));
                        }
                    }
                }
            }
        }
        rv.set(v8_str(scope, &out).into());
        return;
    }
    if let Some(v) = get_prop(scope, args.this(), "textContent") {
        rv.set(v);
    }
}

pub(super) unsafe extern "C" fn cb_text_content_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    set_prop(scope, args.this(), "textContent", args.get(0));
}

pub(crate) fn mint_and_bind<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    name: &str,
    tags: &[&str],
    attrs: Option<Local<'_, v8::Array>>,
    base: Option<Local<'_, v8::Function>>,
) -> Option<(Local<'s, v8::Function>, Local<'s, v8::Object>)> {
    let (ctor, proto) = html_interface_impl(scope, global, name, tags, attrs, base)?;
    set_prop(scope, global, name, ctor.into());
    Some((ctor, proto))
}

pub(crate) fn install_htmlelem_core(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    let Some((elem_ctor, _)) = svg_proto(scope, global, "Element") else {
        return;
    };
    let Some((html_ctor, _)) = build_elem_sub_ctor(
        scope,
        global,
        "HTMLElement",
        elem_ctor,
        cb_htmlelement_ctor,
        None,
    ) else {
        return;
    };
    set_prop(scope, global, "HTMLElement", html_ctor.into());

    if let Some(hi_fn) = make_native_fn(scope, cb_html_interface_fn, "_htmlInterface", 4, None) {
        install_hidden_val(scope, global, "__diting_htmlInterface", hi_fn.into());
        push_hide_list(scope, global, "__diting_htmlInterface");
    }

    let align_arr = v8::Array::new(scope, 1);
    let align_s = v8_str(scope, "align");
    align_arr.set_index(scope, 0, align_s.into());
    let _ = mint_and_bind(
        scope,
        global,
        "HTMLDivElement",
        &["div"],
        Some(align_arr),
        None,
    );
    let _ = mint_and_bind(scope, global, "HTMLSpanElement", &["span"], None, None);
    let _ = mint_and_bind(
        scope,
        global,
        "HTMLParagraphElement",
        &["p"],
        Some(align_arr),
        None,
    );

    let href_slot = {
        let hs = v8_str(scope, "href");
        alloc_patch_slot(scope, global, hs.into())
    };
    if let Some((_, a_proto)) =
        mint_and_bind(scope, global, "HTMLAnchorElement", &["a"], None, None)
    {
        svg_dacc(
            scope,
            a_proto,
            "href",
            cb_resolved_href_get,
            Some(cb_simple_attr_set),
            Some(href_slot),
        );
        for (i, part) in ANCHOR_PARTS.iter().enumerate() {
            let iv = v8::Integer::new(scope, i as i32);
            let setter = if *part == "origin" {
                None
            } else {
                Some(cb_anchor_part_set as RawCb)
            };
            svg_dacc(
                scope,
                a_proto,
                part,
                cb_anchor_part_get,
                setter,
                Some(iv.into()),
            );
        }
    }

    let name_arr = v8::Array::new(scope, 1);
    let name_s = v8_str(scope, "name");
    name_arr.set_index(scope, 0, name_s.into());
    if let Some((_, img_proto)) = mint_and_bind(
        scope,
        global,
        "HTMLImageElement",
        &["img"],
        Some(name_arr),
        None,
    ) {
        svg_dacc(
            scope,
            img_proto,
            "src",
            cb_resolved_src_get,
            Some(cb_img_src_set),
            None,
        );
    }

    // HTMLUnknownElement (extends HTMLElement, no tag hasInstance)
    {
        let unk_cfg = v8::Array::new(scope, 2);
        let un = v8_str(scope, "HTMLUnknownElement");
        unk_cfg.set_index(scope, 0, un.into());
        unk_cfg.set_index(scope, 1, html_ctor.into());
        let uslot = alloc_patch_slot(scope, global, unk_cfg.into());
        if let Some((uc, _)) = build_elem_sub_ctor(
            scope,
            global,
            "HTMLUnknownElement",
            html_ctor,
            cb_html_sub_ctor,
            Some(uslot),
        ) {
            set_prop(scope, global, "HTMLUnknownElement", uc.into());
        }
    }

    // HTMLFormElement + _formNamedProxy + _loadIframeSrc + HTMLIFrameElement
    super::htmlelem_form_iframe_d2::install_form_and_iframe(scope, global);

    let _ = mint_and_bind(scope, global, "HTMLCanvasElement", &["canvas"], None, None);

    // HTMLMediaElement (abstract: no tag Symbol.hasInstance)
    let media_ctor = {
        let m_cfg = v8::Array::new(scope, 2);
        let mn = v8_str(scope, "HTMLMediaElement");
        m_cfg.set_index(scope, 0, mn.into());
        m_cfg.set_index(scope, 1, html_ctor.into());
        let mslot = alloc_patch_slot(scope, global, m_cfg.into());
        build_elem_sub_ctor(
            scope,
            global,
            "HTMLMediaElement",
            html_ctor,
            cb_html_sub_ctor,
            Some(mslot),
        )
        .map(|(mc, mp)| {
            set_prop(scope, global, "HTMLMediaElement", mc.into());
            svg_dacc(
                scope,
                mp,
                "src",
                cb_resolved_src_get,
                Some(cb_media_src_set),
                None,
            );
            mc
        })
    };
    let _ = mint_and_bind(
        scope,
        global,
        "HTMLVideoElement",
        &["video"],
        None,
        media_ctor,
    );
    let _ = mint_and_bind(
        scope,
        global,
        "HTMLAudioElement",
        &["audio"],
        None,
        media_ctor,
    );

    if let Some((_, sc_proto)) =
        mint_and_bind(scope, global, "HTMLScriptElement", &["script"], None, None)
    {
        svg_dacc(
            scope,
            sc_proto,
            "src",
            cb_resolved_src_get,
            Some(cb_script_src_set),
            None,
        );
    }
    if let Some((_, st_proto)) =
        mint_and_bind(scope, global, "HTMLStyleElement", &["style"], None, None)
    {
        svg_dacc(scope, st_proto, "sheet", cb_elem_sheet_get, None, None);
    }
    if let Some((_, lk_proto)) =
        mint_and_bind(scope, global, "HTMLLinkElement", &["link"], None, None)
    {
        svg_dacc(
            scope,
            lk_proto,
            "href",
            cb_resolved_href_get,
            Some(cb_simple_attr_set),
            Some(href_slot),
        );
        svg_dacc(scope, lk_proto, "sheet", cb_elem_sheet_get, None, None);
    }

    let _ = mint_and_bind(scope, global, "HTMLMetaElement", &["meta"], None, None);
    let _ = mint_and_bind(scope, global, "HTMLHeadElement", &["head"], None, None);

    {
        let body_attrs = v8::Array::new(scope, 6);
        let bg = v8_str(scope, "background");
        body_attrs.set_index(scope, 0, bg.into());
        for (i, n) in ["text", "link", "vLink", "aLink", "bgColor"]
            .iter()
            .enumerate()
        {
            let o = v8::Object::new(scope);
            set_str(scope, o, "name", n);
            set_bool(scope, o, "nullEmpty", true);
            body_attrs.set_index(scope, (i + 1) as u32, o.into());
        }
        let _ = mint_and_bind(
            scope,
            global,
            "HTMLBodyElement",
            &["body"],
            Some(body_attrs),
            None,
        );
        let fs_attrs = v8::Array::new(scope, 2);
        let c0 = v8_str(scope, "cols");
        let c1 = v8_str(scope, "rows");
        fs_attrs.set_index(scope, 0, c0.into());
        fs_attrs.set_index(scope, 1, c1.into());
        let _ = mint_and_bind(
            scope,
            global,
            "HTMLFrameSetElement",
            &["frameset"],
            Some(fs_attrs),
            None,
        );
    }

    for (iname, t) in [
        ("HTMLHtmlElement", "html"),
        ("HTMLBRElement", "br"),
        ("HTMLHRElement", "hr"),
        ("HTMLUListElement", "ul"),
        ("HTMLOListElement", "ol"),
        ("HTMLLIElement", "li"),
        ("HTMLPreElement", "pre"),
    ] {
        let _ = mint_and_bind(scope, global, iname, &[t], None, None);
    }
    let _ = mint_and_bind(
        scope,
        global,
        "HTMLHeadingElement",
        &["h1", "h2", "h3", "h4", "h5", "h6"],
        Some(align_arr),
        None,
    );

    if let Some((_, tp_proto)) = mint_and_bind(
        scope,
        global,
        "HTMLTemplateElement",
        &["template"],
        None,
        None,
    ) {
        svg_dacc(
            scope,
            tp_proto,
            "content",
            cb_template_content_get,
            None,
            None,
        );
    }

    if let Some((_, sl_proto)) =
        mint_and_bind(scope, global, "HTMLSlotElement", &["slot"], None, None)
    {
        svg_dmth(
            scope,
            sl_proto,
            "assignedNodes",
            1,
            cb_slot_assigned_nodes,
            None,
        );
        svg_dmth(
            scope,
            sl_proto,
            "assignedElements",
            0,
            cb_slot_assigned_elements,
            None,
        );
        let assign_tag = v8::Integer::new(scope, 1);
        svg_dmth(
            scope,
            sl_proto,
            "assign",
            0,
            cb_slot_assigned_elements,
            Some(assign_tag.into()),
        );
    }

    for (iname, is_script) in [("HTMLScriptElement", true), ("HTMLAnchorElement", false)] {
        if let Some((_, p)) = svg_proto(scope, global, iname) {
            let tag: Option<Local<v8::Value>> = if is_script {
                Some(v8::Integer::new(scope, 1).into())
            } else {
                None
            };
            svg_dacc(
                scope,
                p,
                "text",
                cb_text_content_get,
                Some(cb_text_content_set),
                tag,
            );
        }
    }

    let _ = mint_and_bind(
        scope,
        global,
        "HTMLDetailsElement",
        &["details"],
        None,
        None,
    );
    super::htmlelem_svg_canvas_d2::install_html_dialog(scope, global);
}

unsafe extern "C" fn cb_iframe_screen_dim(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let out = Local::<v8::Array>::try_from(args.data())
        .ok()
        .and_then(|arr| {
            let el = arr
                .get_index(scope, 0)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
            if !get_prop(scope, el, "isConnected").is_some_and(|v| v.boolean_value(scope)) {
                return Some(0);
            }
            arr.get_index(scope, 1).and_then(|v| v.int32_value(scope))
        })
        .unwrap_or(0);
    rv.set_int32(out);
}

pub(super) fn install_iframe_screen(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    iwin: Local<'_, v8::Object>,
) {
    let scr = v8::Object::new(scope);
    let g_scr =
        get_prop(scope, global, "screen").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    for (prop, def_v) in [
        ("width", 1440i32),
        ("height", 900),
        ("availWidth", 1440),
        ("availHeight", 900),
        ("top", 0),
        ("left", 0),
        ("availTop", 0),
        ("availLeft", 0),
    ] {
        let v = g_scr
            .and_then(|gs| get_prop(scope, gs, prop))
            .and_then(|x| x.int32_value(scope))
            .unwrap_or(def_v);
        let pair = v8::Array::new(scope, 2);
        pair.set_index(scope, 0, el.into());
        pair.set_index(scope, 1, v8::Integer::new(scope, v).into());
        svg_dacc(
            scope,
            scr,
            prop,
            cb_iframe_screen_dim,
            None,
            Some(pair.into()),
        );
    }
    super::svg_values_d1q::set_num(scope, scr, "colorDepth", 24.0);
    super::svg_values_d1q::set_num(scope, scr, "pixelDepth", 24.0);
    let sk = v8_str(scope, "screen");
    let _ = iwin.set(scope, sk.into(), scr.into());
}
