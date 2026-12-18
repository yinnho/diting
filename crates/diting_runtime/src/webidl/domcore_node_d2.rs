//! Phase D2b: Native `Node` core accessors, tree mutators (`appendChild`,
//! `removeChild`, `replaceChild`, `insertBefore`, `contains`, `hasChildNodes`,
//! `cloneNode`, `compareDocumentPosition`), and `_nativeShadowRoots` WeakSet.

mod hotpath;

use hotpath::{
    call_op_is_connected, foreign_doc_state, has_own_prop_bytes, resolve_foreign_owner_doc,
    tag_node_getter, wrap_node_fast, FOREIGN_DOC_NONE,
};
pub(crate) use hotpath::{
    exec_node_getter_fast, init_foreign_doc_state, main_doc_connected_fast, nl_tag_priv_key,
    raise_foreign_doc_state, FOREIGN_DOC_DETACHED, FOREIGN_DOC_NATIVE,
};

use v8::{
    FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, PropertyDescriptor, ReturnValue,
};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::bootstrap_d2::{bump_mutation_epoch, hide_own_underscore_props};
use super::dom_shims_d1c::install_hidden_val;
use super::domcore_chardata_d2::install_node_tail_and_chardata;
pub(crate) use super::domcore_node_tree_d2::collect_array_like;
use super::domcore_node_tree_d2::{
    cb_node_append_child, cb_node_clone_node, cb_node_compare_doc_pos, cb_node_contains,
    cb_node_has_child_nodes, cb_node_insert_before, cb_node_remove_child, cb_node_replace_child,
};
pub(crate) use super::domcore_scan_d2::post_insert_scan_reactions;
use super::domcore_scan_d2::{post_remove_scan_reactions_ex, scan_bits_of};
use super::finalize_window::{alloc_patch_slot, read_patch_slot, RawCb};
use super::htmlelem_core_d2::{def_own_hidden, push_hide_list};
use super::svg_values_d1q::{svg_dacc, svg_dmth, svg_throw_dom, svg_throw_type};

fn resolve_node_realm_window<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    receiver: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let as_obj = |v: Option<Local<'s, v8::Value>>| {
        v.filter(|x| x.is_object() && !x.is_null())
            .and_then(|x| Local::<v8::Object>::try_from(x).ok())
    };
    if let Some(w) = as_obj(get_prop(scope, receiver, "_win")) {
        return Some(w);
    }
    if let Some(w) = as_obj(get_prop(scope, receiver, "defaultView")) {
        return Some(w);
    }
    if let Some(d) = as_obj(get_prop(scope, receiver, "ownerDocument")) {
        if let Some(w) =
            as_obj(get_prop(scope, d, "_win")).or_else(|| as_obj(get_prop(scope, d, "defaultView")))
        {
            return Some(w);
        }
    }
    None
}

fn construct_realm_ctor<'s>(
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
    if let Some(win) = resolve_node_realm_window(scope, receiver) {
        if let Some(te) = get_prop(scope, win, "TypeError").filter(|v| v.is_object()) {
            let mv = v8_str(scope, msg);
            if let Some(ex) = construct_realm_ctor(scope, te, &[mv.into()]) {
                scope.throw_exception(ex);
                return;
            }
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
    if let Some(w) = resolve_node_realm_window(scope, receiver) {
        if let Some(ctor) = get_prop(scope, w, "DOMException").filter(|v| v.is_object()) {
            let mv = v8_str(scope, msg);
            let nv = v8_str(scope, name);
            if let Some(ex) = construct_realm_ctor(scope, ctor, &[mv.into(), nv.into()]) {
                scope.throw_exception(ex);
                return;
            }
        }
    }
    svg_throw_dom(scope, msg, name);
}

pub(crate) fn domcore_node_external_refs() -> [RawCb; 21] {
    [
        cb_dom_nid_ctor,
        cb_node_type_get,
        cb_node_name_get,
        cb_node_owner_doc_get,
        cb_node_is_connected_get,
        cb_node_base_uri_get,
        cb_node_text_content_get,
        cb_node_text_content_set,
        cb_node_value_get,
        cb_node_value_set,
        cb_node_parent_node_get,
        cb_node_parent_elem_get,
        cb_node_child_nodes_get,
        cb_node_rel_get,
        cb_node_append_child,
        cb_node_remove_child,
        cb_node_replace_child,
        cb_node_insert_before,
        cb_node_contains,
        cb_node_has_child_nodes,
        cb_node_clone_node,
    ]
}

pub(crate) fn domcore_node_pos_external_refs() -> [RawCb; 1] {
    [cb_node_compare_doc_pos]
}

const SR_WS_SLOT_KEY: &str = "__diting_native_sr_slot";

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
    let slot = alloc_patch_slot(scope, global, arr.into());
    install_hidden_val(scope, global, SR_WS_SLOT_KEY, slot);
    push_hide_list(scope, global, SR_WS_SLOT_KEY);
}

#[inline]
pub(crate) fn sr_slot_arr<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Array>> {
    let k = istr(scope, SR_WS_SLOT_KEY.as_bytes());
    global
        .get(scope, k.into())
        .and_then(|sv| read_patch_slot(scope, sv))
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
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
pub(super) fn has_proto_fast(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    ep: Local<'_, v8::Value>,
) -> bool {
    let Some(to) = super::dispatch::unwrap_platform_proxy(scope, obj) else {
        return false;
    };
    let mut cur = to.get_prototype(scope);
    for _ in 0..5 {
        let Some(p) = cur else {
            break;
        };
        if p.strict_equals(ep) {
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
    let Some(arr) = sr_arr.or_else(|| sr_slot_arr(scope, global)) else {
        return ELEM_KIND_OTHER;
    };
    ensure_children_changed_protos(scope, global, arr);
    let Some(to) = super::dispatch::unwrap_platform_proxy(scope, obj) else {
        return ELEM_KIND_OTHER;
    };
    let Some(proto) = to.get_prototype(scope) else {
        return ELEM_KIND_OTHER;
    };
    if arr
        .get_index(scope, 9)
        .filter(|v| v.is_object())
        .is_some_and(|p| proto.strict_equals(p))
        || arr
            .get_index(scope, 10)
            .filter(|v| v.is_object())
            .is_some_and(|p| proto.strict_equals(p))
    {
        return ELEM_KIND_SCRIPT;
    }
    if arr
        .get_index(scope, 11)
        .filter(|v| v.is_object())
        .is_some_and(|p| proto.strict_equals(p))
    {
        return ELEM_KIND_STYLE;
    }
    if arr
        .get_index(scope, 12)
        .filter(|v| v.is_object())
        .is_some_and(|p| proto.strict_equals(p))
    {
        return ELEM_KIND_INPUT;
    }
    ELEM_KIND_OTHER
}

pub(crate) fn is_style_elem_fast(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    obj: Local<'_, v8::Object>,
) -> bool {
    let Some(arr) = sr_slot_arr(scope, global) else {
        return false;
    };
    ensure_children_changed_protos(scope, global, arr);
    let Some(to) = super::dispatch::unwrap_platform_proxy(scope, obj) else {
        return false;
    };
    let Some(proto) = to.get_prototype(scope) else {
        return false;
    };
    arr.get_index(scope, 11)
        .filter(|v| v.is_object())
        .is_some_and(|sp| proto.strict_equals(sp))
}

pub(crate) fn is_input_elem_fast(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    obj: Local<'_, v8::Object>,
) -> bool {
    let Some(arr) = sr_slot_arr(scope, global) else {
        return false;
    };
    ensure_children_changed_protos(scope, global, arr);
    let Some(to) = super::dispatch::unwrap_platform_proxy(scope, obj) else {
        return false;
    };
    let Some(proto) = to.get_prototype(scope) else {
        return false;
    };
    arr.get_index(scope, 12)
        .filter(|v| v.is_object())
        .is_some_and(|ip| proto.strict_equals(ip))
}

pub(crate) fn is_script_elem_fast(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    obj: Local<'_, v8::Object>,
) -> bool {
    let Some(arr) = sr_slot_arr(scope, global) else {
        return false;
    };
    ensure_children_changed_protos(scope, global, arr);
    let Some(to) = super::dispatch::unwrap_platform_proxy(scope, obj) else {
        return false;
    };
    let Some(proto) = to.get_prototype(scope) else {
        return false;
    };
    arr.get_index(scope, 9)
        .filter(|v| v.is_object())
        .is_some_and(|p| proto.strict_equals(p))
        || arr
            .get_index(scope, 10)
            .filter(|v| v.is_object())
            .is_some_and(|p| proto.strict_equals(p))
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
    if get_prop(scope, el, "_ditingScriptStarted").is_some_and(|v| v.boolean_value(scope)) {
        return;
    }
    if !get_prop(scope, el, "isConnected").is_some_and(|v| v.boolean_value(scope)) {
        return;
    }
    let Some(nid) = nid_i32(scope, el) else {
        return;
    };
    if !super::iframe_scripts_d1l::is_script_type_executable(scope, el) {
        return;
    }
    let had_src = {
        let sk = v8_str(scope, "src");
        call_method(scope, el, "hasAttribute", &[sk.into()]).is_some_and(|v| v.boolean_value(scope))
    };
    let had_text = !super::iframe_scripts_d1l::script_child_text_content(scope, el).is_empty();
    if had_src || had_text {
        let tr = v8::Boolean::new(scope, true);
        set_prop(scope, el, "_ditingScriptStarted", tr.into());
        if let Some(ops) = ops_obj(scope, global) {
            let nv = v8::Integer::new(scope, nid);
            let _ = call_method(scope, ops, "op_script_mark_started", &[nv.into()]);
        }
    }
}

pub(crate) fn notify_element_children_changed(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    parent: Local<'_, v8::Object>,
) {
    let Some(arr) = sr_slot_arr(scope, global) else {
        return;
    };
    ensure_children_changed_protos(scope, global, arr);
    let Some(to) = super::dispatch::unwrap_platform_proxy(scope, parent) else {
        return;
    };
    let Some(proto) = to.get_prototype(scope) else {
        return;
    };
    let is_script = arr
        .get_index(scope, 9)
        .filter(|v| v.is_object())
        .is_some_and(|p| proto.strict_equals(p))
        || arr
            .get_index(scope, 10)
            .filter(|v| v.is_object())
            .is_some_and(|p| proto.strict_equals(p));
    if is_script {
        if get_prop(scope, parent, "isConnected").is_some_and(|v| v.boolean_value(scope)) {
            v8::tc_scope!(let tc, scope);
            let _ = call_global(tc, global, "__prepareInsertedScript", &[parent.into()]);
        }
        return;
    }
    if arr
        .get_index(scope, 11)
        .filter(|v| v.is_object())
        .is_some_and(|p| proto.strict_equals(p))
    {
        super::cssom_sheets_d1h::detach_style_sheet_obj(scope, global, parent);
    }
}

pub(crate) fn is_native_shadow_root(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    val: Local<'_, v8::Value>,
) -> bool {
    let Some(arr) = get_prop(scope, global, SR_WS_SLOT_KEY)
        .and_then(|sv| read_patch_slot(scope, sv))
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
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

pub(crate) fn mark_native_shadow_root(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    val: Local<'_, v8::Value>,
) {
    let Some(arr) = get_prop(scope, global, SR_WS_SLOT_KEY)
        .and_then(|sv| read_patch_slot(scope, sv))
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    if let (Some(ws), Some(add_fn)) = (
        arr.get_index(scope, 0),
        arr.get_index(scope, 2)
            .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
    ) {
        let _ = add_fn.call(scope, ws, &[val]);
    }
}

// ---------- Shared DOM op helpers -------------------------------------------

#[inline]
fn istr<'s>(scope: &mut v8::PinScope<'s, '_>, bytes: &[u8]) -> Local<'s, v8::String> {
    v8::String::new_from_one_byte(scope, bytes, v8::NewStringType::Internalized).unwrap()
}

pub(crate) fn ops_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let k = istr(scope, b"_OPS");
    global
        .get(scope, k.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

pub(crate) fn nid_val<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
) -> Local<'s, v8::Value> {
    let k = istr(scope, b"_nid");
    obj.get(scope, k.into())
        .unwrap_or_else(|| v8::undefined(scope).into())
}

pub(crate) fn nid_i32(scope: &mut v8::PinScope<'_, '_>, obj: Local<'_, v8::Object>) -> Option<i32> {
    let k = istr(scope, b"_nid");
    obj.get(scope, k.into())
        .filter(|v| v.is_number())
        .and_then(|v| v.int32_value(scope))
}

pub(crate) fn wrap_node<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    nid: Local<'s, v8::Value>,
) -> Local<'s, v8::Value> {
    call_global(scope, global, "_wrap", &[nid]).unwrap_or_else(|| v8::null(scope).into())
}

pub(crate) fn wrap_elem<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    nid: Local<'s, v8::Value>,
) -> Local<'s, v8::Value> {
    call_global(scope, global, "_wrapEl", &[nid]).unwrap_or_else(|| v8::null(scope).into())
}

pub(crate) fn dom_checked<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    cmd: &str,
    a1: Local<'s, v8::Value>,
    a2: Option<Local<'s, v8::Value>>,
) -> Option<Local<'s, v8::Value>> {
    let cv = v8_str(scope, cmd);
    match a2 {
        Some(v2) => call_global(scope, global, "_dom", &[cv.into(), a1, v2]),
        None => call_global(scope, global, "_dom", &[cv.into(), a1]),
    }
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
    Some((ctor, proto))
}

// ---------- Node / CharacterData / Text / Comment / Document / Element ctor --

pub(crate) unsafe extern "C" fn cb_dom_nid_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let nm = read_patch_slot(scope, args.data())
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_else(|| "Node".to_string());
    if !args.is_construct_call() {
        svg_throw_type(
            scope,
            &format!("Class constructor {nm} cannot be invoked without 'new'"),
        );
        return;
    }
    let this = args.this();
    if nm == "Text" || nm == "Comment" {
        let global = scope.get_current_context().global(scope);
        let mint = get_prop(scope, global, "__diting_ctorMint");
        let is_minted = args.length() >= 2
            && mint.is_some_and(|m| args.get(0).strict_equals(m))
            && args.get(1).is_number();
        let nid = if is_minted {
            args.get(1)
        } else {
            let data_s = if args.length() == 0 || args.get(0).is_undefined() {
                v8_str(scope, "")
            } else {
                let Some(s) = args.get(0).to_string(scope) else {
                    return;
                };
                s
            };
            let op_name = if nm == "Text" {
                "op_create_text_node"
            } else {
                "op_create_comment_node"
            };
            let Some(ops) = ops_obj(scope, global) else {
                return;
            };
            let Some(new_nid) = call_method(scope, ops, op_name, &[data_s.into()]) else {
                return;
            };
            if let Some(cache) =
                get_prop(scope, global, "_cache").and_then(|v| Local::<v8::Map>::try_from(v).ok())
            {
                let _ = cache.set(scope, new_nid, this.into());
            }
            new_nid
        };
        def_own_hidden(scope, this, "_nid", nid);
        hide_own_underscore_props(scope, this);
        return;
    }
    let global = scope.get_current_context().global(scope);
    let mint = get_prop(scope, global, "__diting_ctorMint");
    let is_minted = args.length() >= 2
        && mint.is_some_and(|m| args.get(0).strict_equals(m))
        && args.get(1).is_number();
    if !is_minted {
        svg_throw_type(
            scope,
            &format!("Failed to construct '{nm}': Illegal constructor"),
        );
        return;
    }
    def_own_hidden(scope, this, "_nid", args.get(1));
    hide_own_underscore_props(scope, this);
}

// ---------- Node accessors --------------------------------------------------

#[inline]
pub(super) fn node_type_get_impl(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    rv: &mut ReturnValue<v8::Value>,
) {
    let global = scope.get_current_context().global(scope);
    let nid = nid_val(scope, this);
    if let Some(ops) = ops_obj(scope, global) {
        if let Some(v) = call_method(scope, ops, "op_node_type", &[nid]) {
            rv.set(v);
        }
    }
}

unsafe extern "C" fn cb_node_type_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    node_type_get_impl(scope, args.this(), &mut rv);
}

#[inline]
pub(super) fn node_name_get_impl(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    rv: &mut ReturnValue<v8::Value>,
) {
    let global = scope.get_current_context().global(scope);
    let nid = nid_val(scope, this);
    let Some(ops) = ops_obj(scope, global) else {
        return;
    };
    if call_method(scope, ops, "op_node_type", &[nid]).and_then(|v| v.int32_value(scope)) == Some(1)
    {
        if let Some(tn) = get_prop(scope, this, "tagName").filter(|v| v.is_string()) {
            rv.set(tn);
            return;
        }
    }
    let Some(raw) = call_method(scope, ops, "op_node_name", &[nid]) else {
        return;
    };
    let v = if raw.boolean_value(scope) {
        raw
    } else {
        v8_str(scope, "").into()
    };
    rv.set(v);
}

unsafe extern "C" fn cb_node_name_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    node_name_get_impl(scope, args.this(), &mut rv);
}

#[inline]
pub(super) fn node_owner_doc_get_impl(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    rv: &mut ReturnValue<v8::Value>,
) {
    let global = scope.get_current_context().global(scope);
    let hit = resolve_foreign_owner_doc(scope, global, this).map(Local::<v8::Value>::from);
    if let Some(d) = hit.or_else(|| {
        let dk = istr(scope, b"document");
        global.get(scope, dk.into())
    }) {
        rv.set(d);
    }
}

unsafe extern "C" fn cb_node_owner_doc_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    node_owner_doc_get_impl(scope, args.this(), &mut rv);
}

fn is_foreign_doc_connected_v2(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    start: Local<'_, v8::Object>,
) -> bool {
    let mut top = start;
    for _ in 0..256 {
        let next = get_prop(scope, top, "parentNode")
            .filter(|v| v.is_object() && !v.is_null())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .or_else(|| {
                get_prop(scope, top, "host")
                    .filter(|v| v.is_object() && !v.is_null())
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            });
        match next {
            Some(p) => top = p,
            None => break,
        }
    }
    if get_prop(scope, top, "nodeType").and_then(|v| v.int32_value(scope)) == Some(9) {
        return true;
    }
    if get_prop(scope, top, "_isIframeDocRoot").is_some_and(|v| v.boolean_value(scope)) {
        return true;
    }
    super::face_d1q::is_foreign_doc_connected(scope, global, start)
}

#[inline]
pub(super) fn node_is_connected_get_impl(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    rv: &mut ReturnValue<v8::Value>,
) {
    let nid = nid_val(scope, this);
    if !nid.is_number() {
        rv.set_bool(false);
        return;
    }
    let global = scope.get_current_context().global(scope);
    let ok = ops_obj(scope, global)
        .and_then(|ops| call_op_is_connected(scope, ops, nid))
        .unwrap_or(false)
        || (foreign_doc_state(scope, global) != Some(FOREIGN_DOC_NONE)
            && is_foreign_doc_connected_v2(scope, global, this));
    rv.set_bool(ok);
}

unsafe extern "C" fn cb_node_is_connected_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    node_is_connected_get_impl(scope, args.this(), &mut rv);
}

/// Compute the HTML §2.5.4 document base URL for a Document (including
/// detached/XML/DOMParser documents): only an HTML-namespace `<base href>`
/// element contributes, `data:`/`javascript:` resolved bases are ignored, and
/// cloned documents preserve `_clonedBaseUrl` when no `<base>` is present.
pub(crate) fn compute_doc_base_uri<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
) -> Local<'s, v8::String> {
    let fallback = get_prop(scope, doc, "_clonedBaseUrl")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .filter(|s| !s.is_empty())
        .or_else(|| {
            get_prop(scope, doc, "_fallbackBaseUrl")
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .filter(|s| !s.is_empty())
        })
        .or_else(|| {
            get_prop(scope, doc, "URL")
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .filter(|s| !s.is_empty())
        })
        .or_else(|| {
            get_prop(scope, doc, "_url")
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| "about:blank".to_string());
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
        .unwrap_or_else(|| fallback.clone());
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
                .is_some_and(|v| v.to_rust_string_lossy(scope) == "http://www.w3.org/1999/xhtml");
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
                &fallback
            } else {
                &doc_url
            };
            if let Some(resolved) = super::htmlelem_form_iframe_d2::resolve_url_against(
                scope, global, trimmed, base_ref,
            ) {
                let low = resolved.to_ascii_lowercase();
                if !low.starts_with("data:") && !low.starts_with("javascript:") {
                    return v8_str(scope, &resolved);
                }
            }
            break;
        }
    }
    v8_str(scope, &fallback)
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
    if let Some(fb) = get_prop(scope, src, "_fallbackBaseUrl").filter(|v| v.is_string()) {
        def_own_hidden(scope, dst, "_fallbackBaseUrl", fb);
    }
}

unsafe extern "C" fn cb_node_base_uri_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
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
    if let Some(od) = resolve_foreign_owner_doc(tc, global, args.this()) {
        if get_prop(tc, od, "_iframeEl").is_some_and(|v| !v.is_undefined()) {
            if let Some(bu) = get_prop(tc, od, "baseURI").filter(|v| v.is_string()) {
                rv.set(bu);
                return;
            }
        }
    }
    let cmd = v8_str(tc, "document_base_url");
    let v = call_global(tc, global, "_domParse", &[cmd.into()])
        .filter(|x| x.boolean_value(tc))
        .or_else(|| {
            get_prop(tc, global, "document")
                .and_then(|d| Local::<v8::Object>::try_from(d).ok())
                .and_then(|doc| get_prop(tc, doc, "URL"))
                .filter(|x| x.boolean_value(tc))
        })
        .unwrap_or_else(|| v8_str(tc, "").into());
    if tc.has_caught() {
        tc.reset();
        rv.set(v8_str(tc, "").into());
    } else {
        rv.set(v);
    }
}

#[inline]
pub(super) fn node_text_content_get_impl(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    rv: &mut ReturnValue<v8::Value>,
) {
    let nt = get_prop(scope, this, "nodeType")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if nt == 9 || nt == 10 {
        rv.set_null();
        return;
    }
    let global = scope.get_current_context().global(scope);
    let nid = nid_val(scope, this);
    let Some(ops) = ops_obj(scope, global) else {
        return;
    };
    let Some(raw) = call_method(scope, ops, "op_text_content", &[nid]) else {
        return;
    };
    let v = if raw.is_null_or_undefined() {
        v8_str(scope, "").into()
    } else {
        raw
    };
    rv.set(v);
}

pub(crate) unsafe extern "C" fn cb_node_text_content_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    node_text_content_get_impl(scope, args.this(), &mut rv);
}

unsafe extern "C" fn cb_node_text_content_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let val = args.get(0);
    let t = get_prop(scope, this, "nodeType")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let global = scope.get_current_context().global(scope);
    let Some(ops) = ops_obj(scope, global) else {
        return;
    };
    let nid = nid_val(scope, this);
    if matches!(t, 3 | 4 | 7 | 8) {
        let sv = if val.is_null_or_undefined() {
            v8_str(scope, "")
        } else {
            let Some(s) = val.to_string(scope) else {
                return;
            };
            s
        };
        super::domcore_chardata_d2::replace_character_data_all(scope, global, this, sv);
        return;
    }
    if t != 1 && t != 11 {
        return;
    }
    if t == 1 {
        maybe_mark_parser_script_started_before_mutation(scope, global, this);
    }
    if t == 1 && !get_prop(scope, global, "__moCount").is_some_and(|v| v.boolean_value(scope)) {
        let sv = if val.is_null_or_undefined() {
            v8_str(scope, "")
        } else {
            let Some(s) = val.to_string(scope) else {
                return;
            };
            s
        };
        if call_method(scope, ops, "op_set_element_text_fast", &[nid, sv.into()])
            .is_some_and(|r| r.boolean_value(scope))
        {
            bump_mutation_epoch(scope, global);
            notify_element_children_changed(scope, global, this);
            return;
        }
    }
    let old_children = call_method(scope, ops, "op_child_nodes", &[nid])
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        .unwrap_or_else(|| v8::Array::new(scope, 0));
    let bt = v8::Boolean::new(scope, true);
    let mut removed: Vec<(Local<v8::Value>, Option<Local<v8::Object>>)> = Vec::new();
    for i in 0..old_children.length() {
        let Some(c) = old_children.get_index(scope, i) else {
            continue;
        };
        let scan_ok = call_global(scope, global, "_scanRemove", &[c, bt.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .filter(|o| get_prop(scope, *o, "e").is_some_and(|e| e.is_array()));
        removed.push((c, scan_ok));
    }
    let added = v8::Array::new(scope, 0);
    if !val.is_null_or_undefined() {
        let Some(sv) = val.to_string(scope) else {
            return;
        };
        if !sv.to_rust_string_lossy(scope).is_empty() {
            if let Some(tn) = call_method(scope, ops, "op_create_text_node", &[sv.into()]) {
                let _ = call_global(scope, global, "_scanAppend", &[nid, tn, bt.into()]);
                added.set_index(scope, 0, tn);
            }
        }
    }
    if get_prop(scope, global, "__moCount").is_some_and(|v| v.boolean_value(scope))
        && (added.length() > 0 || old_children.length() > 0)
    {
        let cl = v8_str(scope, "childList");
        let _ = call_global(
            scope,
            global,
            "__notifyMutation",
            &[cl.into(), nid, added.into(), old_children.into()],
        );
    }
    let sr_arr = sr_slot_arr(scope, global);
    for (c, scan_ok) in removed {
        let Some(sc) = scan_ok else {
            continue;
        };
        let bits = scan_bits_of(scope, sc).unwrap_or(0x7ff);
        let w = wrap_node(scope, global, c);
        post_remove_scan_reactions_ex(scope, global, sr_arr, w, Some(sc), bits, false);
    }
    if t == 1 {
        notify_element_children_changed(scope, global, this);
    }
}

#[inline]
pub(super) fn node_value_get_impl(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    rv: &mut ReturnValue<v8::Value>,
) {
    let t = get_prop(scope, this, "nodeType")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if matches!(t, 3 | 4 | 7 | 8) {
        let global = scope.get_current_context().global(scope);
        let nid = nid_val(scope, this);
        let v = ops_obj(scope, global)
            .and_then(|ops| call_method(scope, ops, "op_text_content", &[nid]))
            .filter(|x| !x.is_null_or_undefined())
            .unwrap_or_else(|| v8_str(scope, "").into());
        rv.set(v);
    } else {
        rv.set_null();
    }
}

unsafe extern "C" fn cb_node_value_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    node_value_get_impl(scope, args.this(), &mut rv);
}

unsafe extern "C" fn cb_node_value_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let t = get_prop(scope, this, "nodeType")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if matches!(t, 3 | 4 | 7 | 8) {
        let global = scope.get_current_context().global(scope);
        let val = args.get(0);
        let sv = if val.is_null_or_undefined() {
            v8_str(scope, "")
        } else {
            let Some(s) = val.to_string(scope) else {
                return;
            };
            s
        };
        super::domcore_chardata_d2::replace_character_data_all(scope, global, this, sv);
    }
}

#[inline]
pub(super) fn node_parent_node_get_impl(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    rv: &mut ReturnValue<v8::Value>,
) {
    let global = scope.get_current_context().global(scope);
    if foreign_doc_state(scope, global) != Some(FOREIGN_DOC_NONE)
        && has_own_prop_bytes(scope, this, b"_isIframeDocRoot")
        && get_prop(scope, this, "_isIframeDocRoot").is_some_and(|v| v.boolean_value(scope))
    {
        if let Some(od) =
            get_prop(scope, this, "_ownerDoc").filter(|v| v.is_object() && !v.is_null())
        {
            rv.set(od);
            return;
        }
    }
    let nid = nid_val(scope, this);
    if !nid.is_number() {
        rv.set_null();
        return;
    }
    let p = ops_obj(scope, global)
        .and_then(|ops| call_method(scope, ops, "op_parent_node", &[nid]))
        .filter(|v| v.int32_value(scope).unwrap_or(-1) >= 0);
    if let Some(pn) = p {
        rv.set(wrap_node_fast(scope, global, pn));
    } else {
        rv.set_null();
    }
}

unsafe extern "C" fn cb_node_parent_node_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    node_parent_node_get_impl(scope, args.this(), &mut rv);
}

#[inline]
pub(super) fn node_parent_elem_get_impl(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    rv: &mut ReturnValue<v8::Value>,
) {
    if let Some(po) =
        get_prop(scope, this, "parentNode").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if get_prop(scope, po, "nodeType").and_then(|v| v.int32_value(scope)) == Some(1) {
            rv.set(po.into());
            return;
        }
    }
    rv.set_null();
}

unsafe extern "C" fn cb_node_parent_elem_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    node_parent_elem_get_impl(scope, args.this(), &mut rv);
}

#[inline]
pub(super) fn node_child_nodes_get_impl(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    rv: &mut ReturnValue<v8::Value>,
) {
    let global = scope.get_current_context().global(scope);
    if let Some(nl) = super::live_collections::get_or_create_child_nodes(scope, global, this) {
        rv.set(nl);
    }
}

unsafe extern "C" fn cb_node_child_nodes_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    node_child_nodes_get_impl(scope, args.this(), &mut rv);
}

// mode: 0 = firstChild, 1 = lastChild, 2 = nextSibling, 3 = previousSibling
#[inline]
pub(super) fn node_rel_get_impl(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    mode: i32,
    rv: &mut ReturnValue<v8::Value>,
) {
    let nid = nid_val(scope, this);
    if !nid.is_number() {
        rv.set_null();
        return;
    }
    let op_name = match mode {
        0 => "op_first_child",
        1 => "op_last_child",
        2 => "op_next_sibling",
        _ => "op_prev_sibling",
    };
    let global = scope.get_current_context().global(scope);
    if let Some(ops) = ops_obj(scope, global) {
        if let Some(rn) = call_method(scope, ops, op_name, &[nid]) {
            rv.set(wrap_node_fast(scope, global, rn));
            return;
        }
    }
    rv.set_null();
}

unsafe extern "C" fn cb_node_rel_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let mode = args.data().int32_value(scope).unwrap_or(0);
    node_rel_get_impl(scope, args.this(), mode, &mut rv);
}

const NODE_CONSTS: [(&str, i32); 18] = [
    ("ELEMENT_NODE", 1),
    ("ATTRIBUTE_NODE", 2),
    ("TEXT_NODE", 3),
    ("CDATA_SECTION_NODE", 4),
    ("ENTITY_REFERENCE_NODE", 5),
    ("ENTITY_NODE", 6),
    ("PROCESSING_INSTRUCTION_NODE", 7),
    ("COMMENT_NODE", 8),
    ("DOCUMENT_NODE", 9),
    ("DOCUMENT_TYPE_NODE", 10),
    ("DOCUMENT_FRAGMENT_NODE", 11),
    ("NOTATION_NODE", 12),
    ("DOCUMENT_POSITION_DISCONNECTED", 1),
    ("DOCUMENT_POSITION_PRECEDING", 2),
    ("DOCUMENT_POSITION_FOLLOWING", 4),
    ("DOCUMENT_POSITION_CONTAINS", 8),
    ("DOCUMENT_POSITION_CONTAINED_BY", 16),
    ("DOCUMENT_POSITION_IMPLEMENTATION_SPECIFIC", 32),
];

pub(crate) fn install_node_and_chardata<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Function>> {
    init_native_shadow_roots(scope, global);

    let node_ns = v8_str(scope, "Node");
    let nslot = alloc_patch_slot(scope, global, node_ns.into());
    let (node_ctor, np) = build_dom_root_ctor(scope, "Node", cb_dom_nid_ctor, Some(nslot))?;
    if let Some(et_ctor) = get_prop(scope, global, "EventTarget") {
        let _ = node_ctor.set_prototype(scope, et_ctor);
    }
    let node_co: Local<v8::Object> = node_ctor.into();
    for (k, v) in NODE_CONSTS {
        let iv = v8::Integer::new(scope, v);
        set_prop(scope, node_co, k, iv.into());
        set_prop(scope, np, k, iv.into());
    }
    svg_dacc(scope, np, "nodeType", cb_node_type_get, None, None);
    svg_dacc(scope, np, "nodeName", cb_node_name_get, None, None);
    svg_dacc(
        scope,
        np,
        "ownerDocument",
        cb_node_owner_doc_get,
        None,
        None,
    );
    svg_dacc(
        scope,
        np,
        "isConnected",
        cb_node_is_connected_get,
        None,
        None,
    );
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
    svg_dmth(scope, np, "appendChild", 1, cb_node_append_child, None);
    svg_dmth(scope, np, "removeChild", 1, cb_node_remove_child, None);
    svg_dmth(scope, np, "replaceChild", 2, cb_node_replace_child, None);
    svg_dmth(scope, np, "insertBefore", 2, cb_node_insert_before, None);
    svg_dmth(scope, np, "contains", 1, cb_node_contains, None);
    svg_dmth(scope, np, "hasChildNodes", 0, cb_node_has_child_nodes, None);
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
