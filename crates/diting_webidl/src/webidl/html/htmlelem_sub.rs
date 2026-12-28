//! `HTMLTemplateElement`, `HTMLSlotElement`, text-reflecting
//! properties, and `install_htmlelem_core` subclass wiring, split out of
//! `htmlelem_core_d2.rs`.

use crate::webidl::core::v8_helpers::{priv_set_fn, rv_opt};
use crate::webidl::core::v8_util::{
    as_arr, as_obj, idx_i32, idx_obj, prop_bool, prop_fn, prop_i32, prop_obj, prop_str, prop_u32,
    webidl_cb,
};
use v8::Local;

use super::htmlelem_core::{
    ANCHOR_PARTS, build_elem_sub_ctor, cb_anchor_part_get, cb_anchor_part_set, cb_elem_sheet_get,
    cb_html_interface_fn, cb_html_sub_ctor, cb_htmlelement_ctor, cb_img_src_set, cb_media_src_set,
    cb_resolved_href_get, cb_resolved_src_get, cb_script_src_set, cb_simple_attr_set,
    def_own_hidden, html_interface_impl,
};
use crate::webidl::crypto::crypto_keys::{set_bool, set_str};
use crate::webidl::fetch::blob_form::{call_method, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::{RawCb, alloc_patch_slot};
use crate::webidl::svg::svg_values::{svg_dacc, svg_dmth, svg_proto, svg_throw_type};

/// HTML §4.12.3: appropriate template contents owner document.
/// Every document that is not itself an associated inert template document
/// owns a lazily created inert template document (even if it has no browsing
/// context, e.g. `createHTMLDocument()`). Preserve XML/XHTML contentType.
pub(crate) fn appropriate_template_owner_doc<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'s, v8::Object>,
) -> Local<'s, v8::Object> {
    if prop_bool(scope, doc, "_isInertTemplateDoc") {
        return doc;
    }
    if let Some(inert) = get_prop(scope, doc, "_inertTemplateDoc")
        .filter(|v| v.is_object() && !v.is_null())
        .and_then(as_obj)
    {
        return inert;
    }
    if let Some(doc_ctor) = prop_fn(scope, global, "Document") {
        let src_ct = prop_str(scope, doc, "contentType").unwrap_or_else(|| "text/html".to_string());
        let ct_s = if src_ct.is_empty() {
            "text/html"
        } else {
            src_ct.as_str()
        };
        let is_html = ct_s.eq_ignore_ascii_case("text/html");
        let inert_opt = if is_html {
            crate::webidl::dom::domcore_doc::with_inert_html_tpl_doc(|| {
                doc_ctor.new_instance(scope, &[])
            })
        } else {
            doc_ctor.new_instance(scope, &[])
        };
        if let Some(inert) = inert_opt {
            if !is_html {
                let ct = v8_str(scope, ct_s);
                def_own_hidden(scope, inert, "_contentType", ct.into());
            }
            let bt = v8::Boolean::new(scope, true);
            def_own_hidden(scope, inert, "_isInertTemplateDoc", bt.into());
            def_own_hidden(scope, inert, "_templateParentDoc", doc.into());
            def_own_hidden(scope, doc, "_inertTemplateDoc", inert.into());
            crate::webidl::dom::domcore_node_tree::mark_foreign_doc_active(scope, global);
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
        .and_then(as_obj);
    let Some(owner_doc) = owner else {
        return;
    };
    let tpl_doc = appropriate_template_owner_doc(scope, global, owner_doc);
    def_own_hidden(scope, content, "_templateHost", tpl.into());
    crate::webidl::core::v8_util::owner_doc_set(scope, global, content.into(), tpl_doc.into());
}

webidl_cb!(pub(crate) fn cb_template_content_get(scope, args, mut rv) -> Option<()> {
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    let nid_in = crate::dom_wrapper::dom_node_nid_val(scope, this);
    if !crate::webidl::core::bootstrap::check_dom_numeric_arg_val(scope, nid_in) {
        return None;
    }
    let nid_opt = nid_in
        .int32_value(scope)
        .and_then(|id| crate::dom_direct::with_dom_tree_ref(scope, |h| h.template_contents(id)))
        .filter(|&id| id >= 0);
    if let Some(nid_i) = nid_opt {
        let hit = crate::dom_wrapper::wrapper_get(scope, nid_i);
        let content = match hit {
            Some(c) => c,
            None => {
                let c = crate::webidl::dom::dom_wrap_sel::mint_doc_fragment(scope, global, nid_i)?;
                crate::dom_wrapper::wrapper_birth(scope, nid_i, c);
                assign_template_content_owner(scope, global, this, c);
                def_own_hidden(scope, this, "_templateContent", c.into());
                c
            }
        };
        set_str(scope, content, "_fragmentContext", "template");
        rv.set(content.into());
        return None;
    }
    if let Some(tc) = get_prop(scope, this, "_templateContent")
        .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
    {
        rv.set(tc);
        return None;
    }
    if let Some(doc) = prop_obj(scope, global, "document")
        && let Some(frag) = call_method(scope, doc, "createDocumentFragment", &[]) {
            if let Some(fo) = as_obj(frag) {
                assign_template_content_owner(scope, global, this, fo);
            }
            def_own_hidden(scope, this, "_templateContent", frag);
            rv.set(frag);
        }
});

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
    let raw = crate::dom_wrapper::dom_node_nid(scope, el).and_then(|nid| {
        crate::dom_direct::with_dom_tree_ref(scope, |d| d.assigned_nodes(nid)).flatten()
    });
    let mut kid_nids: Vec<i32> = Vec::new();
    if let Some(ids) = raw {
        if !ids.is_empty() {
            kid_nids.extend(ids.into_iter().take(100_000));
        } else if flatten && let Some(cn) = prop_obj(scope, el, "childNodes") {
            const MAX_SLOT_FALLBACK_KIDS: u32 = 100_000;
            let len = prop_u32(scope, cn, "length")
                .unwrap_or(0)
                .min(MAX_SLOT_FALLBACK_KIDS);
            for i in 0..len {
                if (i & 0x3ff) == 0 && scope.is_execution_terminating() {
                    break;
                }
                if let Some(co) = idx_obj(scope, cn, i)
                    && let Some(kn) = crate::dom_wrapper::dom_node_nid(scope, co)
                {
                    kid_nids.push(kn);
                }
            }
        }
    }
    for kn in kid_nids {
        let kn_v: Local<v8::Value> = v8::Integer::new(scope, kn).into();
        let Some(w) = as_obj(crate::webidl::dom::domcore_node::wrap_node(
            scope, global, kn_v,
        )) else {
            continue;
        };
        let is_slot = flatten
            && prop_i32(scope, w, "nodeType") == Some(1)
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

webidl_cb!(pub(crate) fn cb_slot_assigned_nodes(scope, args, mut rv) {
    let flatten = as_obj(args.get(0))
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
});

webidl_cb!(pub(crate) fn cb_slot_assigned_elements(scope, args, mut rv) -> Option<()> {
    if args.data().int32_value(scope) == Some(1) {
        // HTMLSlotElement.prototype.assign(...nodes)
        let global = scope.get_current_context().global(scope);
        let this = args.this();
        let is_slot = get_prop(scope, this, "localName")
            .and_then(|v| v.to_string(scope))
            .is_some_and(|s| s.to_rust_string_lossy(scope) == "slot");
        if !is_slot {
            svg_throw_type(scope, "Illegal invocation");
            return None;
        }
        let mut nids = Vec::with_capacity(args.length() as usize);
        for i in 0..args.length() {
            let arg = args.get(i);
            let valid_nid = as_obj(arg).and_then(|o| {
                let nt = prop_i32(scope, o, "nodeType")?;
                if nt == 1 || nt == 3 {
                    crate::dom_wrapper::dom_node_nid(scope, o).and_then(|n| u32::try_from(n).ok())
                } else {
                    None
                }
            });
            let Some(nid) = valid_nid else {
                svg_throw_type(
                    scope,
                    "Failed to execute 'assign' on 'HTMLSlotElement': parameter is not of type '(Element or Text)'.",
                );
                return None;
            };
            nids.push(nid);
        }
        let slot_nid = (crate::dom_wrapper::dom_node_nid(scope, this).filter(|&n| n >= 0))?;
        if let Some(changed) = crate::dom_direct::with_dom_tree_ref(scope, |d| {
            d.assign_manual_slot(slot_nid as u32, &nids)
        }) {
            let arr = v8::Array::new(scope, changed.len() as i32);
            for (i, id) in changed.into_iter().enumerate() {
                arr.set_index(scope, i as u32, v8::Integer::new(scope, id as i32).into());
            }
            crate::webidl::dom::domcore_sub::enqueue_slotchange_nids(scope, global, arr.into());
        }
        return None;
    }
    let nodes = call_method(scope, args.this(), "assignedNodes", &[args.get(0)]).and_then(as_arr)?;
    let mut els = Vec::new();
    for i in 0..nodes.length() {
        if let Some(no) = idx_obj(scope, nodes, i)
            && prop_i32(scope, no, "nodeType") == Some(1) {
                els.push(no);
            }
    }
    let arr = v8::Array::new(scope, els.len() as i32);
    for (i, e) in els.into_iter().enumerate() {
        arr.set_index(scope, i as u32, e.into());
    }
    rv.set(arr.into());
});

webidl_cb!(pub(crate) fn cb_text_content_get(scope, args, mut rv) {
    if args.data().int32_value(scope) == Some(1) {
        let mut out = String::new();
        if let Some(cn) = prop_obj(scope, args.this(), "childNodes") {
            let len = prop_u32(scope, cn, "length").unwrap_or(0);
            for i in 0..len {
                if let Some(ch) = idx_obj(scope, cn, i) {
                    let nt = prop_i32(scope, ch, "nodeType").unwrap_or(0);
                    if (nt == 3 || nt == 4)
                        && let Some(d) = get_prop(scope, ch, "data").filter(|v| v.is_string()) {
                            out.push_str(&d.to_rust_string_lossy(scope));
                        }
                }
            }
        }
        rv.set(v8_str(scope, &out).into());
        return;
    }
    rv_opt(&mut rv, get_prop(scope, args.this(), "textContent"));
});

webidl_cb!(pub(crate) fn cb_text_content_set(scope, args) {
    set_prop(scope, args.this(), "textContent", args.get(0));
});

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

    priv_set_fn(
        scope,
        global,
        b"diting#g:htmlInterface",
        "_htmlInterface",
        4,
        cb_html_interface_fn,
    );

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

    let name_arr = v8::Array::new(scope, 1);
    let name_s = v8_str(scope, "name");
    name_arr.set_index(scope, 0, name_s.into());
    let href_slot = {
        let hs = v8_str(scope, "href");
        alloc_patch_slot(scope, global, hs.into())
    };
    if let Some((_, a_proto)) = mint_and_bind(
        scope,
        global,
        "HTMLAnchorElement",
        &["a"],
        Some(name_arr),
        None,
    ) {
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
        let un: Local<v8::Value> = v8_str(scope, "HTMLUnknownElement").into();
        if let Some((uc, _)) = build_elem_sub_ctor(
            scope,
            global,
            "HTMLUnknownElement",
            html_ctor,
            cb_html_sub_ctor,
            Some(un),
        ) {
            set_prop(scope, global, "HTMLUnknownElement", uc.into());
        }
    }

    // HTMLFormElement + _formNamedProxy + _loadIframeSrc + HTMLIFrameElement
    super::htmlelem_form_iframe::install_form_and_iframe(scope, global);

    let _ = mint_and_bind(scope, global, "HTMLCanvasElement", &["canvas"], None, None);

    // HTMLMediaElement (abstract: no tag Symbol.hasInstance)
    let media_ctor = {
        let mn: Local<v8::Value> = v8_str(scope, "HTMLMediaElement").into();
        build_elem_sub_ctor(
            scope,
            global,
            "HTMLMediaElement",
            html_ctor,
            cb_html_sub_ctor,
            Some(mn),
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
    super::htmlelem_svg_canvas::install_html_dialog(scope, global);
}

webidl_cb!(fn cb_iframe_screen_dim(scope, args, mut rv) {
    let out = as_arr(args.data())
        .and_then(|arr| {
            let el = idx_obj(scope, arr, 0)?;
            if !prop_bool(scope, el, "isConnected") {
                return Some(0);
            }
            idx_i32(scope, arr, 1)
        })
        .unwrap_or(0);
    rv.set_int32(out);
});

pub(crate) fn install_iframe_screen(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    iwin: Local<'_, v8::Object>,
) {
    let scr = v8::Object::new(scope);
    let g_scr = prop_obj(scope, global, "screen");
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
    crate::webidl::svg::svg_values::set_num(scope, scr, "colorDepth", 24.0);
    crate::webidl::svg::svg_values::set_num(scope, scr, "pixelDepth", 24.0);
    let sk = v8_str(scope, "screen");
    let _ = iwin.set(scope, sk.into(), scr.into());
}

pub(crate) fn wrap_text_plain_as_html(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 64);
    out.push_str("<!DOCTYPE html><html><head></head><body><pre>");
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
    out.push_str("</pre></body></html>");
    out
}

pub(crate) fn is_plain_text_ct(ct_lc: &str) -> bool {
    ct_lc.split(';').next().unwrap_or("").trim() == "text/plain"
}

pub(crate) fn decode_iframe_bytes_with_charset(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    raw_bytes: &[u8],
    content_type: &str,
) -> (String, Option<String>) {
    let ct_lc = content_type.to_ascii_lowercase();
    if ct_lc.contains("charset=") {
        let b64 = crate::webidl::fetch::fetch_helpers::encode_base64(raw_bytes);
        let decoded_obj = prop_obj(scope, global, "_OPS")
            .and_then(|ops| {
                let bv = v8_str(scope, &b64);
                let ctv = v8_str(scope, content_type);
                let pev = v8_str(scope, "");
                call_method(
                    scope,
                    ops,
                    "op_decode_iframe_doc",
                    &[bv.into(), ctv.into(), pev.into()],
                )
            })
            .and_then(|v| crate::webidl::core::v8_util::as_obj_or_parse_json(scope, v));
        if let Some(dobj) = decoded_obj {
            let txt = crate::webidl::core::v8_util::prop_str_lossy(scope, dobj, "text")
                .unwrap_or_default();
            let cs = get_prop(scope, dobj, "charset")
                .filter(|v| v.is_string() && v.boolean_value(scope))
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_else(|| "UTF-8".to_string());
            let pl = prop_bool(scope, dobj, "plain");
            return (
                if pl {
                    wrap_text_plain_as_html(&txt)
                } else {
                    txt
                },
                Some(cs),
            );
        }
    }
    let raw = String::from_utf8_lossy(raw_bytes).into_owned();
    let html = if is_plain_text_ct(&ct_lc) {
        wrap_text_plain_as_html(&raw)
    } else {
        raw
    };
    (html, None)
}

/// HTML §7.4.2: navigating an existing browsing context to `about:blank`
/// commits asynchronously so the active document remains fully active through
/// synchronous script execution before navigation completes.
pub(super) fn schedule_async_empty_iframe_load(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    seq: f64,
    blank_url: &str,
) -> bool {
    use crate::webidl::core::v8_util::{
        as_arr, idx_f64, idx_obj, idx_str_lossy, priv_get, priv_set, prop_f64,
    };
    let pack = v8::Array::new(scope, 3);
    pack.set_index(scope, 0, el.into());
    let sv = v8::Number::new(scope, seq);
    pack.set_index(scope, 1, sv.into());
    let uv = v8_str(scope, blank_url);
    pack.set_index(scope, 2, uv.into());
    let Some(cb) = v8::Function::builder(
        |sc: &mut v8::PinScope<'_, '_>,
         args: v8::FunctionCallbackArguments<'_>,
         rv: v8::ReturnValue<'_>| {
            diting_runtime::op_reg::guard_v8_fn(sc, args, rv, |sc, args, _rv| {
                let global = sc.get_current_context().global(sc);
                let inflight = priv_get(sc, global, b"diting#g:inflightIframes")
                    .and_then(|v| v.number_value(sc))
                    .filter(|n| n.is_finite() && *n > 0.0)
                    .unwrap_or(0.0);
                let nv: Local<v8::Value> = v8::Number::new(sc, (inflight - 1.0).max(0.0)).into();
                priv_set(sc, global, b"diting#g:inflightIframes", nv);
                let Some(arr) = as_arr(args.data()) else {
                    return;
                };
                let Some(el) = idx_obj(sc, arr, 0) else {
                    return;
                };
                let seq = idx_f64(sc, arr, 1).unwrap_or(-1.0);
                if prop_f64(sc, el, "_iframeLoadSeq").unwrap_or(-2.0) != seq {
                    return;
                }
                let fin_url = idx_str_lossy(sc, arr, 2).unwrap_or_default();
                super::htmlelem_iframe::finish_empty_iframe_load(sc, global, el, &fin_url);
            });
        },
    )
    .data(pack.into())
    .build(scope) else {
        return false;
    };
    let inflight = priv_get(scope, global, b"diting#g:inflightIframes")
        .and_then(|v| v.number_value(scope))
        .filter(|n| n.is_finite() && *n >= 0.0)
        .unwrap_or(0.0);
    let nv: Local<v8::Value> = v8::Number::new(scope, inflight + 1.0).into();
    priv_set(scope, global, b"diting#g:inflightIframes", nv);
    let zero = v8::Integer::new(scope, 0);
    crate::webidl::fetch::blob_form::call_global(
        scope,
        global,
        "setTimeout",
        &[cb.into(), zero.into()],
    )
    .is_some()
}

pub(crate) fn populate_iframe_doc_xml(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    xml: &str,
    ct: &str,
) -> bool {
    let Some(Ok(res)) =
        crate::dom_core::with_dom_core_and_tree(scope, |c, dom| c.parse_detached_xml(dom, xml))
    else {
        return false;
    };
    let root_nid_v: Local<v8::Value> = v8::Integer::new(scope, res.root_id).into();
    let Some(root) = as_obj(crate::webidl::dom::domcore_node::wrap_elem(
        scope, global, root_nid_v,
    )) else {
        return false;
    };
    if let Some(old_root) = prop_obj(scope, this, "_root") {
        crate::dom_wrapper::set_iframe_doc_root_flag(scope, old_root, false);
    }
    let null_v: Local<v8::Value> = v8::null(scope).into();
    set_prop(scope, this, "_doctype", null_v);
    crate::dom_wrapper::set_iframe_doc_root_flag(scope, root, true);
    set_prop(scope, root, "_ownerDoc", this.into());
    crate::webidl::dom::domcore_node::raise_foreign_doc_state(
        scope,
        global,
        crate::webidl::dom::domcore_node::FOREIGN_DOC_DETACHED,
    );
    set_prop(scope, this, "_root", root.into());
    crate::webidl::core::v8_util::owner_doc_set(scope, global, root.into(), this.into());
    if ct == "application/xhtml+xml" {
        let hs = v8_str(scope, "head");
        let bs = v8_str(scope, "body, frameset");
        let head = call_method(scope, root, "querySelector", &[hs.into()]).unwrap_or(null_v);
        let body = call_method(scope, root, "querySelector", &[bs.into()]).unwrap_or(null_v);
        set_prop(scope, this, "_head", head);
        set_prop(scope, this, "_body", body);
    } else {
        set_prop(scope, this, "_head", null_v);
        set_prop(scope, this, "_body", null_v);
    }
    true
}

pub(super) fn page_origin_str(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> String {
    v8::tc_scope!(let tc, scope);
    let raw = crate::document::document_url(tc)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "about:blank".to_string());
    let Some(url_ctor) = prop_fn(tc, global, "URL") else {
        return String::new();
    };
    let uv = v8_str(tc, &raw);
    url_ctor
        .new_instance(tc, &[uv.into()])
        .and_then(|uo| get_prop(tc, uo, "origin"))
        .and_then(|v| v.to_string(tc))
        .map(|s| s.to_rust_string_lossy(tc))
        .unwrap_or_default()
}

pub(super) fn iframe_ancestor_origins<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> Local<'s, v8::Array> {
    let mut origins: Vec<String> = Vec::new();
    let mut cur_win = prop_obj(scope, el, "_parentWin");
    for _ in 0..32 {
        let Some(w) = cur_win else {
            break;
        };
        if w.strict_equals(global.into()) {
            origins.push(page_origin_str(scope, global));
            break;
        }
        let orig = crate::webidl::iframe::iframe_nav::window_origin(scope, global, Some(w), "");
        origins.push(orig);
        let next_win = crate::webidl::iframe::iframe_nav::frame_el_of_win(scope, w)
            .and_then(|fe| get_prop(scope, fe, "_parentWin"))
            .and_then(as_obj);
        cur_win = next_win;
    }
    if origins.is_empty() {
        origins.push(page_origin_str(scope, global));
    }
    let arr = v8::Array::new(scope, origins.len() as i32);
    for (idx, orig) in origins.iter().enumerate() {
        let ov = v8_str(scope, orig);
        arr.set_index(scope, idx as u32, ov.into());
    }
    arr
}
