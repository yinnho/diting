//! Native `Node` core accessors, tree mutators (`appendChild`,
//! `removeChild`, `replaceChild`, `insertBefore`, `contains`, `hasChildNodes`,
//! `cloneNode`, `compareDocumentPosition`), and `_nativeShadowRoots` WeakSet.

pub(crate) use crate::webidl::core::v8_util::istr;
pub(super) mod hotpath;
pub(crate) mod nl_fast;

use crate::webidl::core::v8_util::{priv_get_arr, priv_set, set_prop_bool, webidl_cb};
pub(crate) use hotpath::{
    FOREIGN_DOC_DETACHED, FOREIGN_DOC_NATIVE, FOREIGN_DOC_NONE, elem_tag_name_v8_fast,
    exec_node_getter_fast, exec_node_getter_fast_lazy, exec_node_method_fast, foreign_doc_state,
    init_foreign_doc_state, main_doc_connected_fast, main_doc_is_html_fast, nl_tag_priv_key,
    raise_foreign_doc_state, v8_text_str, wrap_elem_fast_i32,
};
use hotpath::{
    host_or_prop_node_type, node_child_nodes_get_impl, node_is_connected_get_impl,
    node_name_get_impl_lazy, node_owner_doc_get_impl, node_parent_elem_get_impl_lazy,
    node_parent_node_get_impl_lazy, node_rel_get_impl_lazy, node_text_content_get_impl_lazy,
    node_type_get_impl, node_value_get_impl_lazy, resolve_foreign_owner_doc, tag_node_getter,
    tag_node_method, tag_node_setter,
};
pub(crate) use nl_fast::{
    cb_nl_child_nodes_get, cb_nl_first_child_get, cb_nl_is_connected_get, cb_nl_last_child_get,
    cb_nl_next_sibling_get, cb_nl_node_type_get, cb_nl_node_value_get, cb_nl_parent_node_get,
    cb_nl_prev_sibling_get, cb_nl_text_content_get, nodelevel_fast_external_refs,
};

use std::mem::MaybeUninit;

use v8::{Local, Name, PropertyDescriptor};

use super::domcore_chardata::install_node_tail_and_chardata;
pub(crate) use super::domcore_node_tree::collect_array_like;
use super::domcore_node_tree::{
    cb_node_append_child, cb_node_clone_node, cb_node_compare_doc_pos, cb_node_contains,
    cb_node_has_child_nodes, cb_node_insert_before, cb_node_remove_child, cb_node_replace_child,
};
pub(crate) use super::domcore_scan::post_insert_scan_reactions;
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::RawCb;
use crate::webidl::html::htmlelem_core::def_own_hidden;
use crate::webidl::svg::svg_values::{svg_dacc, svg_dmth, svg_throw_dom, svg_throw_type};

fn resolve_node_realm_window<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    receiver: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let as_obj = |v: Option<Local<'s, v8::Value>>| {
        v.filter(|x| x.is_object() && !x.is_null())
            .and_then(|x| Local::<v8::Object>::try_from(x).ok())
    };
    let doc_to_win = |sc: &mut v8::PinScope<'s, '_>, start_doc: Local<'_, v8::Object>| {
        let mut cur = Some(Local::new(sc, start_doc));
        for _ in 0..8 {
            let d = cur?;
            if let Some(w) = as_obj(get_prop(sc, d, "defaultView"))
                .or_else(|| as_obj(get_prop(sc, d, "_win")))
                .or_else(|| {
                    as_obj(get_prop(sc, d, "_iframeEl"))
                        .and_then(|el| as_obj(get_prop(sc, el, "_iframeWin")))
                })
            {
                return Some(w);
            }
            cur = as_obj(get_prop(sc, d, "_creatorDoc"));
        }
        None
    };
    if let Some(w) = doc_to_win(scope, receiver) {
        return Some(w);
    }
    if let Some(d) = as_obj(get_prop(scope, receiver, "ownerDocument"))
        && let Some(w) = doc_to_win(scope, d)
    {
        return Some(w);
    }
    None
}

pub(crate) fn construct_realm_ctor<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ctor: Local<'_, v8::Value>,
    args: &[Local<'_, v8::Value>],
) -> Option<Local<'s, v8::Value>> {
    if let Ok(f) = Local::<v8::Function>::try_from(ctor) {
        return f.new_instance(scope, args).map(Into::into);
    }
    let global = scope.get_current_context().global(scope);
    let refl =
        get_prop(scope, global, "Reflect").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let arr = v8::Array::new(scope, args.len() as i32);
    for (i, &a) in args.iter().enumerate() {
        arr.set_index(scope, i as u32, a);
    }
    call_method(scope, refl, "construct", &[ctor, arr.into()])
}

pub(crate) fn throw_type_in_node_realm(
    scope: &mut v8::PinScope<'_, '_>,
    receiver: Local<'_, v8::Object>,
    msg: &str,
) {
    if let Some(win) = resolve_node_realm_window(scope, receiver)
        && let Some(te) = get_prop(scope, win, "TypeError").filter(|v| v.is_object())
    {
        let mv = v8_str(scope, msg);
        if let Some(ex) = construct_realm_ctor(scope, te, &[mv.into()]) {
            scope.throw_exception(ex);
            return;
        }
    }
    svg_throw_type(scope, msg);
}

pub(crate) fn throw_dom_in_node_realm(
    scope: &mut v8::PinScope<'_, '_>,
    receiver: Local<'_, v8::Object>,
    msg: &str,
    name: &str,
) {
    if let Some(w) = resolve_node_realm_window(scope, receiver)
        && let Some(ctor) = get_prop(scope, w, "DOMException").filter(|v| v.is_object())
    {
        let mv = v8_str(scope, msg);
        let nv = v8_str(scope, name);
        if let Some(ex) = construct_realm_ctor(scope, ctor, &[mv.into(), nv.into()]) {
            scope.throw_exception(ex);
            return;
        }
    }
    svg_throw_dom(scope, msg, name);
}

crate::webidl::core::v8_util::ext_refs!(=>
    cb_dom_nid_ctor, cb_node_type_get, cb_node_name_get, cb_node_owner_doc_get,
    cb_node_is_connected_get, cb_node_base_uri_get, cb_node_text_content_get,
    cb_node_text_content_set, cb_node_value_get, cb_node_value_set, cb_node_parent_node_get,
    cb_node_parent_elem_get, cb_node_child_nodes_get, cb_node_rel_get, cb_node_append_child,
    cb_node_remove_child, cb_node_replace_child, cb_node_insert_before, cb_node_contains,
    cb_node_has_child_nodes, cb_node_clone_node,
);

crate::webidl::core::v8_util::ext_refs!(pub(crate) POS_EXTERNAL_REFS => cb_node_compare_doc_pos);

const PRIV_NATIVE_SR_SLOT: &[u8] = b"diting#s:native_sr_slot";

pub(crate) fn init_native_shadow_roots(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    let Some(ws_ctor) =
        get_prop(scope, global, "WeakSet").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let Some(ws) = ws_ctor.new_instance(scope, &[]) else {
        return;
    };
    let Some(ws_p) = get_prop(scope, ws_ctor.into(), "prototype")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let (Some(has_fn), Some(add_fn)) = (get_prop(scope, ws_p, "has"), get_prop(scope, ws_p, "add"))
    else {
        return;
    };
    let arr = v8::Array::new(scope, 12);
    arr.set_index(scope, 0, ws.into());
    arr.set_index(scope, 1, has_fn);
    arr.set_index(scope, 2, add_fn);
    let live_ranges = v8::Map::new(scope);
    arr.set_index(scope, 6, live_ranges.into());
    if let Some(wr_ctor) =
        get_prop(scope, global, "WeakRef").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        arr.set_index(scope, 7, wr_ctor.into());
        if let Some(deref_fn) = get_prop(scope, wr_ctor.into(), "prototype")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|p| get_prop(scope, p, "deref"))
        {
            arr.set_index(scope, 8, deref_fn);
        }
    }
    priv_set(scope, global, PRIV_NATIVE_SR_SLOT, arr.into());
}

#[inline]
pub(crate) fn sr_slot_arr<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Array>> {
    priv_get_arr(scope, global, PRIV_NATIVE_SR_SLOT)
}

pub(crate) fn cache_element_proto(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ep: Local<'_, v8::Object>,
) {
    if let Some(arr) = sr_slot_arr(scope, global) {
        arr.set_index(scope, 3, ep.into());
    }
}

pub(crate) fn cache_anim_state(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Array>,
) {
    if let Some(arr) = sr_slot_arr(scope, global) {
        arr.set_index(scope, 4, st.into());
    }
}

pub(crate) fn cache_ir_state(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Array>,
) {
    if let Some(arr) = sr_slot_arr(scope, global) {
        arr.set_index(scope, 5, st.into());
    }
}

#[inline]
pub(crate) fn has_proto_fast(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    ep: Local<'_, v8::Value>,
) -> bool {
    let Some(to) = crate::webidl::core::dispatch::unwrap_platform_proxy(scope, obj) else {
        return false;
    };
    let mut cur = to.get_prototype(scope);
    for _ in 0..5 {
        let Some(p) = cur else {
            break;
        };
        if crate::webidl::iframe::iframe_proto::proto_matches(scope, p, ep) {
            return true;
        }
        let Ok(po) = Local::<v8::Object>::try_from(p) else {
            break;
        };
        cur = po.get_prototype(scope);
    }
    false
}

pub(crate) fn is_element_proto_fast(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    obj: Local<'_, v8::Object>,
) -> bool {
    if crate::dom_wrapper::dom_node_brand(scope, obj)
        .is_some_and(|b| (b & crate::dom_wrapper::DOM_BRAND_ELEMENT) != 0)
    {
        return true;
    }
    let Some(ep) = sr_slot_arr(scope, global)
        .and_then(|arr| arr.get_index(scope, 3))
        .filter(|v| v.is_object())
    else {
        return false;
    };
    has_proto_fast(scope, obj, ep)
}

#[inline]
fn ensure_children_changed_protos(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    arr: Local<'_, v8::Array>,
) {
    if arr.get_index(scope, 9).is_some_and(|v| !v.is_undefined()) {
        return;
    }
    let null_v: Local<v8::Value> = v8::null(scope).into();
    for (idx, name) in [
        (9u32, "HTMLScriptElement"),
        (10u32, "SVGScriptElement"),
        (11u32, "HTMLStyleElement"),
        (12u32, "HTMLInputElement"),
    ] {
        let proto = get_prop(scope, global, name)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|c| get_prop(scope, c, "prototype"))
            .filter(|v| v.is_object())
            .unwrap_or(null_v);
        arr.set_index(scope, idx, proto);
    }
}

pub(crate) const ELEM_KIND_OTHER: u8 = 0;
pub(crate) const ELEM_KIND_SCRIPT: u8 = 1;
pub(crate) const ELEM_KIND_STYLE: u8 = 2;
pub(crate) const ELEM_KIND_INPUT: u8 = 3;

#[inline]
fn classify_dom_brand_fast(scope: &v8::PinScope<'_, '_>, nid: i32, brand: i32) -> Option<u8> {
    if (brand & crate::dom_wrapper::DOM_BRAND_ELEMENT) == 0 {
        return Some(ELEM_KIND_OTHER);
    }
    let tag_id = crate::dom_wrapper::dom_brand_tag_id(brand);
    if tag_id != 0 {
        return Some(match tag_id {
            crate::dom_wrapper::HTML_TAG_SCRIPT => ELEM_KIND_SCRIPT,
            crate::dom_wrapper::HTML_TAG_STYLE => ELEM_KIND_STYLE,
            crate::dom_wrapper::HTML_TAG_INPUT => ELEM_KIND_INPUT,
            _ => ELEM_KIND_OTHER,
        });
    }
    if (brand & crate::dom_wrapper::DOM_BRAND_MATHML) != 0 {
        return Some(ELEM_KIND_OTHER);
    }
    if nid >= 0 {
        return crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
            h.0.with_node(diting_dom::NodeId::new(nid as u32), |n| {
                let Some(q) = n.as_element() else {
                    return ELEM_KIND_OTHER;
                };
                if q.ns == diting_dom::diting_html5ever::ns!(svg) {
                    if q.local.as_str() == "script" {
                        ELEM_KIND_SCRIPT
                    } else {
                        ELEM_KIND_OTHER
                    }
                } else if q.ns == diting_dom::diting_html5ever::ns!(html) {
                    match q.local.as_str() {
                        "script" => ELEM_KIND_SCRIPT,
                        "style" => ELEM_KIND_STYLE,
                        "input" => ELEM_KIND_INPUT,
                        _ => ELEM_KIND_OTHER,
                    }
                } else {
                    ELEM_KIND_OTHER
                }
            })
        })
        .flatten();
    }
    None
}

/// Classify an element's direct prototype against the cached special-element
/// slots (`HTMLScriptElement` / `SVGScriptElement` / `HTMLStyleElement` /
/// `HTMLInputElement`) in a single `unwrap_platform_proxy` + `get_prototype`
/// pass, reusing a caller-fetched `sr_arr`.
pub(crate) fn elem_special_kind(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    sr_arr: Option<Local<'_, v8::Array>>,
    obj: Local<'_, v8::Object>,
) -> u8 {
    if let Some((nid, brand)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(obj)
        .or_else(|| crate::dom_wrapper::dom_node_nid_and_brand(scope, obj))
    {
        if let Some(kind) = classify_dom_brand_fast(scope, nid, brand) {
            return kind;
        }
    } else if let Some(brand) = crate::dom_wrapper::dom_node_brand(scope, obj)
        && let Some(kind) = classify_dom_brand_fast(scope, -1, brand)
    {
        return kind;
    }
    let Some(arr) = sr_arr.or_else(|| sr_slot_arr(scope, global)) else {
        return ELEM_KIND_OTHER;
    };
    ensure_children_changed_protos(scope, global, arr);
    let Some(to) = crate::webidl::core::dispatch::unwrap_platform_proxy(scope, obj) else {
        return ELEM_KIND_OTHER;
    };
    let Some(proto) = to.get_prototype(scope) else {
        return ELEM_KIND_OTHER;
    };
    if arr
        .get_index(scope, 9)
        .filter(|v| v.is_object())
        .is_some_and(|p| crate::webidl::iframe::iframe_proto::proto_matches(scope, proto, p))
        || arr
            .get_index(scope, 10)
            .filter(|v| v.is_object())
            .is_some_and(|p| crate::webidl::iframe::iframe_proto::proto_matches(scope, proto, p))
    {
        return ELEM_KIND_SCRIPT;
    }
    if arr
        .get_index(scope, 11)
        .filter(|v| v.is_object())
        .is_some_and(|p| crate::webidl::iframe::iframe_proto::proto_matches(scope, proto, p))
    {
        return ELEM_KIND_STYLE;
    }
    if arr
        .get_index(scope, 12)
        .filter(|v| v.is_object())
        .is_some_and(|p| crate::webidl::iframe::iframe_proto::proto_matches(scope, proto, p))
    {
        return ELEM_KIND_INPUT;
    }
    ELEM_KIND_OTHER
}

#[inline]
pub(crate) fn is_style_elem_fast(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    obj: Local<'_, v8::Object>,
) -> bool {
    elem_special_kind(scope, global, None, obj) == ELEM_KIND_STYLE
}

#[inline]
pub(crate) fn is_input_elem_fast(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    obj: Local<'_, v8::Object>,
) -> bool {
    elem_special_kind(scope, global, None, obj) == ELEM_KIND_INPUT
}

#[inline]
pub(crate) fn is_script_elem_fast(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    obj: Local<'_, v8::Object>,
) -> bool {
    elem_special_kind(scope, global, None, obj) == ELEM_KIND_SCRIPT
}

/// HTML §4.12.1.1: parser-inserted `<script>` elements that were initially
/// non-empty (even whitespace/comment only) already ran during parsing; mark
/// them started before any DOM child mutation so later `appendChild`/`textContent`
/// cannot re-execute them.
pub(crate) fn maybe_mark_parser_script_started_before_mutation(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) {
    if !is_script_elem_fast(scope, global, el) {
        return;
    }
    if get_prop(scope, el, "_ditingScriptStarted").is_some_and(|v| v.boolean_value(scope))
        || get_prop(scope, el, "_ditingNonParserScript").is_some_and(|v| v.boolean_value(scope))
    {
        return;
    }
    if !get_prop(scope, el, "isConnected").is_some_and(|v| v.boolean_value(scope)) {
        return;
    }
    let Some(nid) = nid_i32(scope, el) else {
        return;
    };
    if let Some(ne_set) = get_prop(scope, global, "__parserNonExecScripts")
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
    {
        let nv: Local<v8::Value> = v8::Integer::new(scope, nid).into();
        if ne_set.has(scope, nv) == Some(true) {
            return;
        }
    }
    if !crate::webidl::iframe::iframe_scripts::is_script_type_executable(scope, el) {
        return;
    }
    let had_src = {
        let sk = v8_str(scope, "src");
        call_method(scope, el, "hasAttribute", &[sk.into()]).is_some_and(|v| v.boolean_value(scope))
    };
    let had_text =
        !crate::webidl::iframe::iframe_scripts::script_child_text_content(scope, el).is_empty();
    if had_src || had_text {
        set_prop_bool(scope, el, "_ditingScriptStarted", true);
        let _ = crate::dom_core::with_dom_core_and_tree(scope, |c, dom| {
            c.mark_script_started(dom, nid)
        });
    }
}

pub(crate) fn notify_element_children_changed(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    parent: Local<'_, v8::Object>,
) {
    match elem_special_kind(scope, global, None, parent) {
        ELEM_KIND_SCRIPT => {
            if !crate::webidl::security::trusted_types_sinks::ext::is_in_script_tt_rewrite()
                && get_prop(scope, parent, "isConnected").is_some_and(|v| v.boolean_value(scope))
            {
                v8::tc_scope!(let tc, scope);
                let _ = call_global(tc, global, "__prepareInsertedScript", &[parent.into()]);
            }
        }
        ELEM_KIND_STYLE => {
            crate::webidl::cssom::cssom_sheets::detach_style_sheet_obj(scope, global, parent);
        }
        _ => {}
    }
}

pub(crate) fn is_native_shadow_root(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    val: Local<'_, v8::Value>,
) -> bool {
    // fast-path: native packed wrappers carry `DOM_BRAND_SHADOW_ROOT` directly
    // in internal field 1 (no JS WeakSet.has bounce); non-packed/proxy objects
    // fall through to the WeakSet below.
    if let Ok(obj) = Local::<v8::Object>::try_from(val) {
        let raw = crate::webidl::core::dispatch::unwrap_platform_proxy(scope, obj).unwrap_or(obj);
        if let Some((_, brand)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(raw) {
            return (brand & crate::dom_wrapper::DOM_BRAND_SHADOW_ROOT) != 0;
        }
    }
    let Some(arr) = sr_slot_arr(scope, global) else {
        return false;
    };
    let (Some(ws), Some(has_fn)) = (
        arr.get_index(scope, 0),
        arr.get_index(scope, 1)
            .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
    ) else {
        return false;
    };
    has_fn
        .call(scope, ws, &[val])
        .is_some_and(|r| r.boolean_value(scope))
}

// ---------- Shared DOM op helpers -------------------------------------------

#[inline]
pub(crate) fn ops_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    crate::webidl::core::v8_util::ops_obj(scope, global)
}

#[inline]
pub(crate) fn nid_val<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
) -> Local<'s, v8::Value> {
    crate::dom_wrapper::dom_node_nid_val(scope, obj)
}

#[inline]
pub(crate) fn nid_i32(scope: &mut v8::PinScope<'_, '_>, obj: Local<'_, v8::Object>) -> Option<i32> {
    crate::dom_wrapper::dom_node_nid(scope, obj)
}

pub(crate) fn wrap_node<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    nid: Local<'s, v8::Value>,
) -> Local<'s, v8::Value> {
    if let Some(id) = nid.int32_value(scope) {
        return super::dom_wrap_sel::wrap_nid_fast(scope, global, id);
    }
    crate::webidl::dom::dom_wrap_sel::wrap_val_fast(scope, global, nid)
}

pub(crate) fn wrap_elem<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    nid: Local<'s, v8::Value>,
) -> Local<'s, v8::Value> {
    if let Some(id) = nid.int32_value(scope) {
        return super::dom_wrap_sel::wrap_nid_fast(scope, global, id);
    }
    crate::webidl::dom::dom_wrap_sel::wrap_el_val_fast(scope, global, nid)
        .map(Into::into)
        .unwrap_or_else(|| v8::null(scope).into())
}

pub(crate) fn build_dom_root_ctor<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    name: &str,
    cb: RawCb,
    data: Option<Local<'_, v8::Value>>,
) -> Option<(Local<'s, v8::Function>, Local<'s, v8::Object>)> {
    let mut b = v8::FunctionTemplate::builder_raw(cb).length(0);
    if let Some(d) = data {
        b = b.data(d);
    }
    let tmpl = b.build(scope);
    tmpl.instance_template(scope).set_internal_field_count(2);
    let ns = v8_str(scope, name);
    tmpl.set_class_name(ns);
    let ctor = tmpl.get_function(scope)?;
    ctor.set_name(ns);
    let ctor_o: Local<v8::Object> = ctor.into();
    let proto = get_prop(scope, ctor_o, "prototype")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .unwrap_or_else(|| v8::Object::new(scope));
    let mut pdesc = PropertyDescriptor::new_from_value_writable(proto.into(), false);
    pdesc.set_enumerable(false);
    pdesc.set_configurable(false);
    let pk: Local<Name> = v8_str(scope, "prototype").into();
    let _ = ctor_o.define_property(scope, pk, &pdesc);

    let mut cdesc = PropertyDescriptor::new_from_value_writable(ctor.into(), true);
    cdesc.set_enumerable(false);
    cdesc.set_configurable(true);
    let ck: Local<Name> = v8_str(scope, "constructor").into();
    let _ = proto.define_property(scope, ck, &cdesc);
    crate::dom_wrapper::attach_dom_allocator(scope, proto);
    Some((ctor, proto))
}

// ---------- Node / CharacterData / Text / Comment / Document / Element ctor --

webidl_cb!(pub(crate) fn cb_dom_nid_ctor(scope, args) -> Option<()> {
    let nm = crate::webidl::finalize::finalize_window::read_patch_slot(scope, args.data())
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_else(|| "Node".to_string());
    if !args.is_construct_call() {
        svg_throw_type(
            scope,
            &format!("Failed to construct '{nm}': Please use the 'new' operator, this DOM object constructor cannot be called as a function."),
        );
        return None;
    }
    if nm == "Text" || nm == "Comment" {
        let this = args.this();
        let mut buf = [MaybeUninit::<u8>::uninit(); 256];
        let data_cow = if args.length() == 0 || args.get(0).is_undefined() {
            std::borrow::Cow::Borrowed("")
        } else {
            let s = args.get(0).to_string(scope)?;
            s.to_rust_cow_lossy(scope, &mut buf)
        };
        let nid_i = crate::dom_direct::with_dom_tree_ref(scope, |h| {
            if nm == "Text" {
                h.create_text_node(&data_cow)
            } else {
                h.create_comment_node(&data_cow)
            }
        })?;
        let brand = if nm == "Text" {
            crate::dom_wrapper::DOM_BRAND_TEXT
        } else {
            crate::dom_wrapper::DOM_BRAND_COMMENT
        };
        crate::dom_wrapper::write_dom_fields(scope, this, nid_i, brand);
        crate::dom_wrapper::wrapper_insert_weak(scope, nid_i, this);
        return None;
    }
    svg_throw_type(
        scope,
        &format!("Failed to construct '{nm}': Illegal constructor"),
    );
});

// ---------- Node accessors --------------------------------------------------

webidl_cb!(fn cb_node_type_get(scope, args, mut rv) {
    let this = args.this();
    if let Some(b) = crate::dom_wrapper::dom_node_brand_fast(this) {
        let nt = crate::dom_wrapper::dom_brand_to_node_type(b);
        if nt != 0 {
            rv.set_int32(nt);
            return;
        }
    }
    node_type_get_impl(scope, this, &mut rv);
});

webidl_cb!(fn cb_node_name_get(scope, args, mut rv) {
    let this = args.this();
    if let Some(b) = crate::dom_wrapper::dom_node_brand_fast(this) {
        if (b & crate::dom_wrapper::DOM_BRAND_ELEMENT) != 0 {
            let tid = crate::dom_wrapper::dom_brand_tag_id(b);
            if tid != 0
                && let Some(s) = crate::dom_wrapper::cached_html_tag_str_if_main(scope, tid)
            {
                rv.set(s.into());
                return;
            }
            if let Some(tag) = elem_tag_name_v8_fast(scope, this, Some(b)) {
                rv.set(tag.into());
                return;
            }
        } else if (b & crate::dom_wrapper::DOM_BRAND_CDATA) != 0 {
            rv.set(crate::dom_wrapper::cached_node_name_str(scope, 4).into());
            return;
        } else if (b & crate::dom_wrapper::DOM_BRAND_TEXT) != 0 {
            rv.set(crate::dom_wrapper::cached_node_name_str(scope, 0).into());
            return;
        } else if (b & crate::dom_wrapper::DOM_BRAND_COMMENT) != 0 {
            rv.set(crate::dom_wrapper::cached_node_name_str(scope, 1).into());
            return;
        } else if (b & crate::dom_wrapper::DOM_BRAND_DOCUMENT) != 0 {
            rv.set(crate::dom_wrapper::cached_node_name_str(scope, 2).into());
            return;
        } else if (b
            & (crate::dom_wrapper::DOM_BRAND_FRAGMENT | crate::dom_wrapper::DOM_BRAND_SHADOW_ROOT))
            != 0
        {
            rv.set(crate::dom_wrapper::cached_node_name_str(scope, 3).into());
            return;
        }
    }
    node_name_get_impl_lazy(scope, this, None, &mut rv);
});

webidl_cb!(fn cb_node_owner_doc_get(scope, global, args, mut rv) {
    node_owner_doc_get_impl(scope, global, args.this(), &mut rv);
});

fn is_foreign_doc_connected_v2(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    start: Local<'_, v8::Object>,
) -> bool {
    if nid_i32(scope, start).is_some() {
        return super::domcore_elem_fast_api::node_is_connected_pure_in_scope(scope, start);
    }
    crate::webidl::window::face::is_foreign_doc_connected(scope, global, start)
}

webidl_cb!(fn cb_node_is_connected_get(scope, global, args, mut rv) {
    node_is_connected_get_impl(scope, global, args.this(), &mut rv);
});

/// Compute the HTML §2.5.4 document base URL for a Document (including
/// detached/XML/DOMParser documents): only an HTML-namespace `<base href>`
/// element contributes, `data:`/`javascript:` resolved bases are ignored, and
/// cloned documents preserve `_clonedBaseUrl` when no `<base>` is present.
pub(crate) fn compute_doc_base_uri<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
) -> Local<'s, v8::String> {
    let cloned_base = get_prop(scope, doc, "_clonedBaseUrl")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .filter(|s| !s.is_empty());
    let doc_url = get_prop(scope, doc, "URL")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .filter(|s| !s.is_empty())
        .or_else(|| {
            get_prop(scope, doc, "_url")
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| "about:blank".to_string());
    let fallback_base = get_prop(scope, doc, "_fallbackBaseUrl")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            if doc_url != "about:blank" && doc_url != "about:srcdoc" {
                doc_url.clone()
            } else {
                cloned_base
                    .clone()
                    .unwrap_or_else(|| "about:blank".to_string())
            }
        });
    if crate::dom_wrapper::with_fast_dom_tree(scope, |h| h.0.may_have_base()).unwrap_or(true) {
        let sel = v8_str(scope, "base[href]");
        if let Some(list) = call_method(scope, doc, "querySelectorAll", &[sel.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let len = get_prop(scope, list, "length")
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            let hk = v8_str(scope, "href");
            for i in 0..len {
                let Some(b) = list
                    .get_index(scope, i)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                else {
                    continue;
                };
                let is_html_ns = get_prop(scope, b, "namespaceURI")
                    .filter(|v| v.is_string())
                    .is_some_and(|v| {
                        v.to_rust_string_lossy(scope) == "http://www.w3.org/1999/xhtml"
                    });
                if !is_html_ns {
                    continue;
                }
                let Some(href) = call_method(scope, b, "getAttribute", &[hk.into()])
                    .filter(|v| v.is_string())
                    .map(|v| v.to_rust_string_lossy(scope))
                else {
                    continue;
                };
                let trimmed = href.trim();
                let base_ref = if doc_url == "about:blank" || doc_url == "about:srcdoc" {
                    &fallback_base
                } else {
                    &doc_url
                };
                if let Some(resolved) =
                    crate::webidl::html::htmlelem_form_iframe::resolve_url_against(
                        scope, global, trimmed, base_ref,
                    )
                {
                    let low = resolved.to_ascii_lowercase();
                    if !low.starts_with("data:") && !low.starts_with("javascript:") {
                        return v8_str(scope, &resolved);
                    }
                }
                return v8_str(scope, &fallback_base);
            }
        }
    }
    if let Some(cb) = cloned_base {
        return v8_str(scope, &cb);
    }
    v8_str(scope, &fallback_base)
}

/// Preserve the cloned document's base URL & fallback URL on `dst` when
/// cloning a `Document` (`Document.prototype.cloneNode`).
pub(crate) fn copy_cloned_doc_base(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    src: Local<'_, v8::Object>,
    dst: Local<'_, v8::Object>,
) {
    let bu = get_prop(scope, src, "baseURI")
        .filter(|v| v.is_string())
        .unwrap_or_else(|| compute_doc_base_uri(scope, global, src).into());
    def_own_hidden(scope, dst, "_clonedBaseUrl", bu);
    let fb = get_prop(scope, src, "_fallbackBaseUrl")
        .filter(|v| v.is_string() && !v.to_rust_string_lossy(scope).is_empty())
        .or_else(|| {
            let u = get_prop(scope, src, "URL")
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            if u == "about:blank" || u == "about:srcdoc" {
                get_prop(scope, src, "_iframeEl")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .and_then(|el| get_prop(scope, el, "ownerDocument"))
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .and_then(|od| get_prop(scope, od, "baseURI"))
                    .filter(|v| v.is_string())
                    .or_else(|| {
                        get_prop(scope, global, "document")
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                            .and_then(|md| get_prop(scope, md, "baseURI"))
                            .filter(|v| v.is_string())
                    })
            } else {
                None
            }
        });
    if let Some(fb_v) = fb {
        def_own_hidden(scope, dst, "_fallbackBaseUrl", fb_v);
    }
}

webidl_cb!(fn cb_node_base_uri_get(scope, global, args, mut rv) {
    v8::tc_scope!(let tc, scope);
    let detached_doc =
        if get_prop(tc, args.this(), "_detachedDoc").is_some_and(|v| v.boolean_value(tc)) {
            Some(args.this())
        } else {
            resolve_foreign_owner_doc(tc, global, args.this())
                .filter(|od| get_prop(tc, *od, "_detachedDoc").is_some_and(|v| v.boolean_value(tc)))
        };
    if let Some(dd) = detached_doc {
        rv.set(compute_doc_base_uri(tc, global, dd).into());
        return;
    }
    if let Some(od) = resolve_foreign_owner_doc(tc, global, args.this())
        && get_prop(tc, od, "_iframeEl").is_some_and(|v| !v.is_undefined())
            && let Some(bu) = get_prop(tc, od, "baseURI").filter(|v| v.is_string()) {
                rv.set(bu);
                return;
            }
    let base =
        crate::layout_host::with_layout_host_ref(tc, |h| h.document_base_url()).filter(|s| !s.is_empty());
    let v = if let Some(s) = base {
        v8_str(tc, &s).into()
    } else {
        get_prop(tc, global, "document")
            .and_then(|d| Local::<v8::Object>::try_from(d).ok())
            .and_then(|doc| get_prop(tc, doc, "URL"))
            .filter(|x| x.boolean_value(tc))
            .unwrap_or_else(|| v8_str(tc, "").into())
    };
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
        rv.set(v8_str(tc, "").into());
    } else {
        rv.set(v);
    }
});

webidl_cb!(pub(crate) fn cb_node_text_content_get(scope, args, mut rv) {
    node_text_content_get_impl_lazy(scope, args.this(), None, &mut rv);
});

/// Pre-unpacked fast path for `Node.prototype.textContent = val` when the
/// caller already verified `this` is a non-`<script>` known HTML Element.
#[inline]
fn resolve_top_global<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Object> {
    let g = scope.get_current_context().global(scope);
    if crate::dom_wrapper::has_child_iframes(scope) {
        crate::webidl::iframe::iframe_context::top_global_for_child_global(scope, g).unwrap_or(g)
    } else {
        g
    }
}

/// Shared O(1) identical-unwrapped-text / empty-no-children no-op check +
/// single-borrow text fast-path for `Node.prototype.textContent = val`.
/// Returns `(handled, had_children)`.
#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) fn try_set_element_text_or_noop(
    c: &crate::dom_core::DomCore,
    dom: &diting_dom::DomTree,
    h: Option<&dyn crate::layout_host::LayoutStyleHost>,
    nid_i: i32,
    tag_id: u8,
    text: &str,
    is_live: &dyn Fn(i32) -> bool,
    can_detach_live: bool,
    detached_out: &mut Vec<i32>,
) -> (bool, bool) {
    if nid_i < 0 {
        return (false, false);
    }
    let id = diting_dom::NodeId::new(nid_i as u32);
    {
        let rv = dom.read_view();
        if (!c.has_mo.get()
            || !c.mo_may_watch_node(&rv, id, crate::dom_core::mo::MoKindMask::ChildList))
            && let Some(p) = rv.get(id)
        {
            match (p.first_child, p.last_child) {
                (None, _) if text.is_empty() => return (true, false),
                (Some(fc), Some(lc))
                    if fc == lc
                        && !text.is_empty()
                        && tag_id != crate::dom_wrapper::HTML_TAG_STYLE
                        && tag_id != crate::dom_wrapper::HTML_TAG_SCRIPT
                        && tag_id != crate::dom_wrapper::HTML_TAG_TEXTAREA
                        && (tag_id != 0
                            || matches!(
                                &p.data,
                                diting_dom::NodeData::Element { name, .. }
                                    if !matches!(name.local.as_str(), "style" | "script" | "textarea" | "slot")
                            ))
                        && !is_live(fc.raw() as i32)
                        && matches!(
                            rv.get(fc).map(|n| &n.data),
                            Some(diting_dom::NodeData::Text { contents }) if contents == text
                        ) =>
                {
                    return (true, true);
                }
                _ => {}
            }
        }
    }
    if tag_id == crate::dom_wrapper::HTML_TAG_STYLE || tag_id == crate::dom_wrapper::HTML_TAG_SCRIPT
    {
        return (false, false);
    }
    let had = dom.with_node(id, |n| n.first_child).flatten().is_some();
    let ok = c.set_element_text_fast_checked(
        dom,
        h,
        nid_i,
        text,
        is_live,
        can_detach_live,
        detached_out,
    );
    (ok, had)
}

fn finish_element_text_slow_parsed(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    nid_i: Option<i32>,
    t: i32,
    tag_id: u8,
    text_s: &str,
) {
    // Fast single-borrow clear for `el.textContent = ""` when `el` has Element
    // children (e.g. Perf-Dashboard `ComponentBase.renderReplace`), bypassing
    // per-child `run_scan_op_native` loops.
    if t == 1
        && text_s.is_empty()
        && tag_id != 0
        && tag_id != crate::dom_wrapper::HTML_TAG_STYLE
        && tag_id != crate::dom_wrapper::HTML_TAG_SCRIPT
        && tag_id != crate::dom_wrapper::HTML_TAG_TEXTAREA
        && super::domcore_elem_mut::try_replace_children_bulk_empty(scope, global, this)
    {
        return;
    }
    let nid_i = nid_i.or_else(|| nid_val(scope, this).int32_value(scope));
    let old_nids = nid_i
        .and_then(|i| crate::dom_direct::with_dom_tree_ref(scope, |h| h.child_nids(i)))
        .unwrap_or_default();
    let old_count = old_nids.len();
    let has_mo = match nid_i {
        Some(id) => {
            super::domcore_scan::frag_fast::mo_may_watch_child_list_v8(scope, global, &[id])
        }
        None => global
            .get(scope, istr(scope, b"__moCount").into())
            .is_some_and(|v| v.boolean_value(scope)),
    };
    let old_children = has_mo.then(|| {
        let arr = v8::Array::new(scope, old_count as i32);
        for (idx, &cid) in old_nids.iter().enumerate() {
            let c: Local<v8::Value> = v8::Integer::new(scope, cid).into();
            arr.set_index(scope, idx as u32, c);
        }
        arr
    });
    let mut removed: Vec<(i32, crate::layout_host::DomScanPayload)> = Vec::with_capacity(old_count);
    for cid in old_nids {
        if let Some(Some(payload)) =
            super::dom_tokens_life::run_scan_op_native(scope, global, 2, cid, -1, true, None)
        {
            removed.push((cid, payload));
        }
    }
    let mut added_id: Option<i32> = None;
    if !text_s.is_empty()
        && let Some(pnid_i) = nid_i
        && let Some(id) =
            crate::dom_direct::with_dom_tree_ref(scope, |h| h.create_text_node(text_s))
    {
        let _ =
            super::dom_tokens_life::run_scan_op_native(scope, global, 0, pnid_i, id, true, None);
        added_id = Some(id);
    }
    if has_mo && (added_id.is_some() || old_count > 0) {
        let nid: Local<v8::Value> = match nid_i {
            Some(i) => v8::Integer::new(scope, i).into(),
            None => nid_val(scope, this),
        };
        let added = v8::Array::new(scope, i32::from(added_id.is_some()));
        if let Some(id) = added_id {
            let tn: Local<v8::Value> = v8::Integer::new(scope, id).into();
            added.set_index(scope, 0, tn);
        }
        let old_arr = old_children.unwrap_or_else(|| v8::Array::new(scope, 0));
        let cl = istr(scope, b"childList");
        let _ = call_global(
            scope,
            global,
            "__notifyMutation",
            &[cl.into(), nid, added.into(), old_arr.into()],
        );
    }
    if !removed.is_empty() {
        let sr_arr = sr_slot_arr(scope, global);
        for (cid, payload) in &removed {
            super::domcore_scan::finish_text_content_remove_native(
                scope, global, sr_arr, *cid, payload,
            );
        }
    }
    if t == 1 {
        let style_noop = old_count == 0
            && added_id.is_none()
            && (tag_id == crate::dom_wrapper::HTML_TAG_STYLE
                || (tag_id == 0 && is_style_elem_fast(scope, global, this)));
        if !style_noop {
            notify_element_children_changed(scope, global, this);
        }
        if old_count > 0 {
            crate::webidl::html::html_input_sanitize::clamp_nondirty_textarea_selection(
                scope, this, true,
            );
        }
    }
}

/// Pre-unpacked fast path for `Node.prototype.textContent = val` when the
/// caller already verified `this` is a non-`<script>` known HTML Element.
#[inline]
pub(crate) fn node_text_content_set_elem_packed(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    nid_i: i32,
    tag_id: u8,
    val: Local<'_, v8::Value>,
) {
    let mut ascii_buf = [0u8; 256];
    let mut text_buf = [MaybeUninit::<u8>::uninit(); 256];
    let text_cow = if val.is_null_or_undefined() {
        std::borrow::Cow::Borrowed("")
    } else if let Ok(s) = Local::<v8::String>::try_from(val) {
        if let Some(a) = crate::dom_wrapper::v8_str_ascii_fast(scope, s, &mut ascii_buf) {
            std::borrow::Cow::Borrowed(a)
        } else {
            s.to_rust_cow_lossy(scope, &mut text_buf)
        }
    } else {
        let Some(s) = val.to_string(scope) else {
            return;
        };
        if let Some(a) = crate::dom_wrapper::v8_str_ascii_fast(scope, s, &mut ascii_buf) {
            std::borrow::Cow::Borrowed(a)
        } else {
            s.to_rust_cow_lossy(scope, &mut text_buf)
        }
    };
    let mut detached_text = Vec::new();
    let realm_try = crate::dom_wrapper::with_fast_realm(scope, |st| {
        let dom_g = st.dom_tree.borrow();
        let dom = dom_g.as_ref()?;
        let core_g = st.dom_core.borrow();
        let host_g = st.layout_host.borrow();
        let wrappers_g = st.dom_wrappers.borrow();
        Some(try_set_element_text_or_noop(
            core_g.as_ref(),
            dom,
            host_g.as_deref(),
            nid_i,
            tag_id,
            &text_cow,
            &|cid| wrappers_g.is_live_ref(cid),
            true,
            &mut detached_text,
        ))
    })
    .flatten();
    let (fast_ok, had_children) = match realm_try {
        Some(pair) => pair,
        None => crate::dom_core::with_dom_core_tree_host(scope, |c, dom, h| {
            try_set_element_text_or_noop(
                c,
                dom,
                h,
                nid_i,
                tag_id,
                &text_cow,
                &|cid| crate::dom_wrapper::wrapper_is_live(scope, cid),
                true,
                &mut detached_text,
            )
        })
        .unwrap_or((false, false)),
    };
    if fast_ok {
        if !detached_text.is_empty() {
            crate::dom_wrapper::wrapper_demote_and_queue_gc(scope, &detached_text);
        }
        if tag_id == 0
            || tag_id == crate::dom_wrapper::HTML_TAG_SCRIPT
            || tag_id == crate::dom_wrapper::HTML_TAG_STYLE
        {
            let global = resolve_top_global(scope);
            let is_style = tag_id == crate::dom_wrapper::HTML_TAG_STYLE
                || (tag_id == 0 && is_style_elem_fast(scope, global, this));
            if !(is_style && !had_children && text_cow.is_empty()) {
                notify_element_children_changed(scope, global, this);
            }
        }
        if had_children && (tag_id == 0 || tag_id == crate::dom_wrapper::HTML_TAG_TEXTAREA) {
            crate::webidl::html::html_input_sanitize::clamp_nondirty_textarea_selection(
                scope, this, true,
            );
        }
        return;
    }
    let global = resolve_top_global(scope);
    finish_element_text_slow_parsed(scope, global, this, Some(nid_i), 1, tag_id, &text_cow);
}

pub(crate) fn node_text_content_set_impl(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    val: Local<'_, v8::Value>,
) {
    let (nid_i_opt, t, tag_id) =
        if let Some((nid_i, brand)) = crate::dom_wrapper::dom_node_nid_and_brand(scope, this) {
            let nt = crate::dom_wrapper::dom_brand_to_node_type(brand);
            let nt = if nt != 0 {
                nt
            } else {
                host_or_prop_node_type(scope, this)
            };
            (Some(nid_i), nt, crate::dom_wrapper::dom_brand_tag_id(brand))
        } else {
            (
                nid_i32(scope, this),
                host_or_prop_node_type(scope, this),
                0u8,
            )
        };
    if matches!(t, 3 | 4 | 7 | 8) {
        let global = resolve_top_global(scope);
        let sv = if val.is_null_or_undefined() {
            v8::String::empty(scope)
        } else {
            let Some(s) = val.to_string(scope) else {
                return;
            };
            s
        };
        super::domcore_chardata::replace_character_data_all(scope, global, this, sv);
        return;
    }
    if t != 1 && t != 11 {
        return;
    }
    let mut text_buf = [MaybeUninit::<u8>::uninit(); 256];
    let text_cow = if val.is_null_or_undefined() {
        std::borrow::Cow::Borrowed("")
    } else {
        let Some(s) = val.to_string(scope) else {
            return;
        };
        s.to_rust_cow_lossy(scope, &mut text_buf)
    };
    let global = resolve_top_global(scope);
    if t == 1 {
        if tag_id == 0 || tag_id == crate::dom_wrapper::HTML_TAG_SCRIPT {
            maybe_mark_parser_script_started_before_mutation(scope, global, this);
        }
        if let Some(nid_i) = nid_i_opt {
            let mut detached_text = Vec::new();
            let (fast_ok, had_children) =
                crate::dom_core::with_dom_core_tree_host(scope, |c, dom, h| {
                    try_set_element_text_or_noop(
                        c,
                        dom,
                        h,
                        nid_i,
                        tag_id,
                        &text_cow,
                        &|cid| crate::dom_wrapper::wrapper_is_live(scope, cid),
                        true,
                        &mut detached_text,
                    )
                })
                .unwrap_or((false, false));
            if fast_ok {
                if !detached_text.is_empty() {
                    crate::dom_wrapper::wrapper_demote_and_queue_gc(scope, &detached_text);
                }
                let is_style = tag_id == crate::dom_wrapper::HTML_TAG_STYLE
                    || (tag_id == 0 && is_style_elem_fast(scope, global, this));
                if !(is_style && !had_children && text_cow.is_empty())
                    && (tag_id == 0
                        || tag_id == crate::dom_wrapper::HTML_TAG_SCRIPT
                        || tag_id == crate::dom_wrapper::HTML_TAG_STYLE)
                {
                    notify_element_children_changed(scope, global, this);
                }
                if had_children {
                    crate::webidl::html::html_input_sanitize::clamp_nondirty_textarea_selection(
                        scope, this, true,
                    );
                }
                return;
            }
        }
    }
    finish_element_text_slow_parsed(scope, global, this, nid_i_opt, t, tag_id, &text_cow);
}

webidl_cb!(fn cb_node_text_content_set(scope, args) {
    node_text_content_set_impl(scope, args.this(), args.get(0));
});

webidl_cb!(fn cb_node_value_get(scope, args, mut rv) {
    node_value_get_impl_lazy(scope, args.this(), None, &mut rv);
});

pub(crate) fn node_value_set_impl(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    val: Local<'_, v8::Value>,
) {
    let t = host_or_prop_node_type(scope, this);
    if matches!(t, 3 | 4 | 7 | 8) {
        let global = resolve_top_global(scope);
        let sv = if val.is_null_or_undefined() {
            v8::String::empty(scope)
        } else {
            let Some(s) = val.to_string(scope) else {
                return;
            };
            s
        };
        super::domcore_chardata::replace_character_data_all(scope, global, this, sv);
    }
}

webidl_cb!(fn cb_node_value_set(scope, args) {
    node_value_set_impl(scope, args.this(), args.get(0));
});

webidl_cb!(fn cb_node_parent_node_get(scope, args, mut rv) {
    let this = args.this();
    // Packed-wrapper fast-path; proxy-aware fallback below via `node_parent_node_get_impl_lazy`.
    if let Some((nid, b)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(this)
        && (b
            & (crate::dom_wrapper::DOM_BRAND_ELEMENT
                | crate::dom_wrapper::DOM_BRAND_TEXT
                | crate::dom_wrapper::DOM_BRAND_COMMENT))
            != 0
    {
        hotpath::node_parent_node_get_elem_fast(scope, this, nid, &mut rv);
        return;
    }
    node_parent_node_get_impl_lazy(scope, this, &mut rv);
});

webidl_cb!(fn cb_node_parent_elem_get(scope, args, mut rv) {
    node_parent_elem_get_impl_lazy(scope, args.this(), &mut rv);
});

webidl_cb!(fn cb_node_child_nodes_get(scope, global, args, mut rv) {
    node_child_nodes_get_impl(scope, global, args.this(), &mut rv);
});

webidl_cb!(fn cb_node_rel_get(scope, args, mut rv) {
    let this = args.this();
    let mode = args.data().int32_value(scope).unwrap_or(0);
    // Packed-wrapper fast-path; proxy-aware fallback below via `node_rel_get_impl_lazy`.
    if mode != 3
        && let Some((nid, b)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(this)
    {
        if (b & crate::dom_wrapper::DOM_BRAND_ELEMENT) != 0 {
            hotpath::node_rel_get_impl_nid(scope, nid, mode, &mut rv);
            return;
        }
        if (b & (crate::dom_wrapper::DOM_BRAND_TEXT | crate::dom_wrapper::DOM_BRAND_COMMENT)) != 0 {
            if mode == 0 || mode == 1 {
                rv.set_null();
            } else {
                hotpath::node_rel_get_impl_nid(scope, nid, mode, &mut rv);
            }
            return;
        }
    }
    node_rel_get_impl_lazy(scope, this, mode, &mut rv);
});

#[rustfmt::skip]
const NODE_CONSTS: [(&str, i32); 18] = [
    ("ELEMENT_NODE", 1), ("ATTRIBUTE_NODE", 2), ("TEXT_NODE", 3), ("CDATA_SECTION_NODE", 4),
    ("ENTITY_REFERENCE_NODE", 5), ("ENTITY_NODE", 6), ("PROCESSING_INSTRUCTION_NODE", 7),
    ("COMMENT_NODE", 8), ("DOCUMENT_NODE", 9), ("DOCUMENT_TYPE_NODE", 10),
    ("DOCUMENT_FRAGMENT_NODE", 11), ("NOTATION_NODE", 12),
    ("DOCUMENT_POSITION_DISCONNECTED", 1), ("DOCUMENT_POSITION_PRECEDING", 2),
    ("DOCUMENT_POSITION_FOLLOWING", 4), ("DOCUMENT_POSITION_CONTAINS", 8),
    ("DOCUMENT_POSITION_CONTAINED_BY", 16), ("DOCUMENT_POSITION_IMPLEMENTATION_SPECIFIC", 32),
];

pub(crate) fn install_node_and_chardata<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Function>> {
    init_native_shadow_roots(scope, global);

    let node_ns = v8_str(scope, "Node");
    let (node_ctor, np) =
        build_dom_root_ctor(scope, "Node", cb_dom_nid_ctor, Some(node_ns.into()))?;
    if let Some(et_ctor) = get_prop(scope, global, "EventTarget") {
        let _ = node_ctor.set_prototype(scope, et_ctor);
    }
    let node_co: Local<v8::Object> = node_ctor.into();
    for (k, v) in NODE_CONSTS {
        let iv = v8::Integer::new(scope, v);
        set_prop(scope, node_co, k, iv.into());
        set_prop(scope, np, k, iv.into());
    }
    if let Some(gf) = crate::webidl::finalize::finalize_window::make_native_fn_fast(
        scope,
        cb_node_type_get,
        super::domcore_elem_fast_api::FAST_NODE_TYPE_GET.as_slice(),
        "get nodeType",
        0,
        None,
    ) {
        let mut d = PropertyDescriptor::new_from_get_set(gf.into(), v8::undefined(scope).into());
        d.set_enumerable(true);
        d.set_configurable(true);
        let k: Local<Name> = v8_str(scope, "nodeType").into();
        let _ = np.define_property(scope, k, &d);
    }
    svg_dacc(scope, np, "nodeName", cb_node_name_get, None, None);
    svg_dacc(
        scope,
        np,
        "ownerDocument",
        cb_node_owner_doc_get,
        None,
        None,
    );
    if let Some(gf) = crate::webidl::finalize::finalize_window::make_native_fn_fast(
        scope,
        cb_node_is_connected_get,
        super::domcore_elem_fast_api::FAST_NODE_IS_CONNECTED_GET.as_slice(),
        "get isConnected",
        0,
        None,
    ) {
        let mut d = PropertyDescriptor::new_from_get_set(gf.into(), v8::undefined(scope).into());
        d.set_enumerable(true);
        d.set_configurable(true);
        let k: Local<Name> = v8_str(scope, "isConnected").into();
        let _ = np.define_property(scope, k, &d);
    }
    svg_dacc(scope, np, "baseURI", cb_node_base_uri_get, None, None);
    svg_dacc(
        scope,
        np,
        "textContent",
        cb_node_text_content_get,
        Some(cb_node_text_content_set),
        None,
    );
    svg_dacc(
        scope,
        np,
        "nodeValue",
        cb_node_value_get,
        Some(cb_node_value_set),
        None,
    );
    svg_dacc(scope, np, "parentNode", cb_node_parent_node_get, None, None);
    svg_dacc(
        scope,
        np,
        "parentElement",
        cb_node_parent_elem_get,
        None,
        None,
    );
    svg_dacc(scope, np, "childNodes", cb_node_child_nodes_get, None, None);
    for (i, rel) in ["firstChild", "lastChild", "nextSibling", "previousSibling"]
        .iter()
        .enumerate()
    {
        let iv = v8::Integer::new(scope, i as i32);
        svg_dacc(scope, np, rel, cb_node_rel_get, None, Some(iv.into()));
    }
    for (name, tag) in [
        ("nodeType", 1),
        ("nodeName", 2),
        ("ownerDocument", 3),
        ("isConnected", 4),
        ("parentNode", 5),
        ("parentElement", 6),
        ("childNodes", 7),
        ("firstChild", 8),
        ("lastChild", 9),
        ("nextSibling", 10),
        ("previousSibling", 11),
        ("textContent", 12),
        ("nodeValue", 13),
    ] {
        tag_node_getter(scope, np, name, tag);
    }
    tag_node_setter(scope, np, "textContent", 15);
    tag_node_setter(scope, np, "nodeValue", 16);
    svg_dmth(scope, np, "appendChild", 1, cb_node_append_child, None);
    svg_dmth(scope, np, "removeChild", 1, cb_node_remove_child, None);
    svg_dmth(scope, np, "replaceChild", 2, cb_node_replace_child, None);
    svg_dmth(scope, np, "insertBefore", 2, cb_node_insert_before, None);
    svg_dmth(scope, np, "contains", 1, cb_node_contains, None);
    super::domcore_elem_fast_api::install_node_has_child_nodes_fast(scope, np);
    tag_node_method(scope, np, "hasChildNodes", 14);
    svg_dmth(scope, np, "cloneNode", 0, cb_node_clone_node, None);
    svg_dmth(
        scope,
        np,
        "compareDocumentPosition",
        1,
        cb_node_compare_doc_pos,
        None,
    );
    set_prop(scope, global, "Node", node_ctor.into());
    install_node_tail_and_chardata(scope, global, node_ctor, np);
    Some(node_ctor)
}
