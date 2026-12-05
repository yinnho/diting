//! Phase D2b: Native `Node` core accessors, tree mutators (`appendChild`,
//! `removeChild`, `replaceChild`, `insertBefore`, `contains`, `hasChildNodes`,
//! `cloneNode`, `compareDocumentPosition`), and `_nativeShadowRoots` WeakSet.

use v8::{
    FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, PropertyDescriptor, ReturnValue,
};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::bootstrap_d2::{bump_mutation_epoch, hide_own_underscore_props};
use super::dom_shims_d1c::install_hidden_val;
use super::domcore_chardata_d2::install_node_tail_and_chardata;
use super::finalize_window::{alloc_patch_slot, read_patch_slot, RawCb};
use super::htmlelem_core_d2::{def_own_hidden, push_hide_list};
use super::svg_values_d1q::{svg_dacc, svg_dmth, svg_throw_dom, svg_throw_type};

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
    let arr = v8::Array::new(scope, 4);
    arr.set_index(scope, 0, ws.into());
    arr.set_index(scope, 1, has_fn);
    arr.set_index(scope, 2, add_fn);
    let slot = alloc_patch_slot(scope, global, arr.into());
    install_hidden_val(scope, global, SR_WS_SLOT_KEY, slot);
    push_hide_list(scope, global, SR_WS_SLOT_KEY);
}

pub(crate) fn cache_element_proto(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ep: Local<'_, v8::Object>,
) {
    let k = istr(scope, SR_WS_SLOT_KEY.as_bytes());
    if let Some(arr) = global
        .get(scope, k.into())
        .and_then(|sv| read_patch_slot(scope, sv))
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        arr.set_index(scope, 3, ep.into());
    }
}

fn is_element_proto_fast(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    obj: Local<'_, v8::Object>,
) -> bool {
    let k = istr(scope, SR_WS_SLOT_KEY.as_bytes());
    let Some(ep) = global
        .get(scope, k.into())
        .and_then(|sv| read_patch_slot(scope, sv))
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        .and_then(|arr| arr.get_index(scope, 3))
        .filter(|v| v.is_object())
    else {
        return false;
    };
    let mut cur = if let Ok(px) = Local::<v8::Proxy>::try_from(obj) {
        let mut t = px.get_target(scope);
        while let Ok(px2) = Local::<v8::Proxy>::try_from(t) {
            t = px2.get_target(scope);
        }
        let Ok(to) = Local::<v8::Object>::try_from(t) else {
            return false;
        };
        to.get_prototype(scope)
    } else {
        obj.get_prototype(scope)
    };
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

unsafe extern "C" fn cb_node_type_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let nid = nid_val(scope, args.this());
    if let Some(ops) = ops_obj(scope, global) {
        if let Some(v) = call_method(scope, ops, "op_node_type", &[nid]) {
            rv.set(v);
        }
    }
}

unsafe extern "C" fn cb_node_name_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let nid = nid_val(scope, args.this());
    let Some(ops) = ops_obj(scope, global) else {
        return;
    };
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

unsafe extern "C" fn cb_node_owner_doc_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let hit = get_prop(scope, global, "__diting_ownerDocs")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|m| call_method(scope, m, "get", &[args.this().into()]))
        .filter(|v| v.boolean_value(scope));
    if let Some(d) = hit.or_else(|| get_prop(scope, global, "document")) {
        rv.set(d);
    }
}

unsafe extern "C" fn cb_node_is_connected_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let nid = nid_val(scope, args.this());
    if !nid.is_number() {
        rv.set_bool(false);
        return;
    }
    let global = scope.get_current_context().global(scope);
    let ok = ops_obj(scope, global)
        .and_then(|ops| call_method(scope, ops, "op_is_connected", &[nid]))
        .is_some_and(|v| v.boolean_value(scope));
    rv.set_bool(ok);
}

unsafe extern "C" fn cb_node_base_uri_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    v8::tc_scope!(let tc, scope);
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

fn post_remove_scan_reactions(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    node_w: Local<'_, v8::Value>,
    scan: Option<Local<'_, v8::Object>>,
) {
    if let Some(sc) = scan {
        let has_frames = get_prop(scope, global, "length")
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(0)
            > 0
            || get_prop(scope, global, "__diting_iframeDocCount")
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(0)
                > 0;
        if has_frames {
            let _ = call_global(scope, global, "__diting_pruneRemovedFrames", &[sc.into()]);
        }
    }
    let sc_arg: Local<v8::Value> = scan
        .map(|s| s.into())
        .unwrap_or_else(|| v8::null(scope).into());
    let _ = call_global(
        scope,
        global,
        "__disconnectCustomElementsIn",
        &[node_w, sc_arg],
    );
    if let Some(sc) = scan {
        let k_nd = istr(scope, b"nd");
        if let Some(nd) = sc
            .get(scope, k_nd.into())
            .filter(|v| Local::<v8::Array>::try_from(*v).is_ok_and(|a| a.length() > 0))
        {
            let _ = call_global(scope, global, "_namedDelta", &[nd]);
        }
    }
    let scan_set: Local<v8::Value> = if let Some(sc) = scan {
        let k_e = istr(scope, b"e");
        if let Some(e_arr) = sc
            .get(scope, k_e.into())
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            .filter(|a| a.length() > 1)
        {
            let set = v8::Set::new(scope);
            for i in 0..e_arr.length() {
                if let Some(ev) = e_arr.get_index(scope, i) {
                    let _ = set.add(scope, ev);
                }
            }
            set.into()
        } else {
            v8::null(scope).into()
        }
    } else {
        v8::null(scope).into()
    };
    let _ = call_global(
        scope,
        global,
        "_cancelAnimationsInSubtree",
        &[node_w, scan_set],
    );
    let _ = call_global(
        scope,
        global,
        "_cancelTransitionsInSubtree",
        &[node_w, scan_set],
    );
}

fn in_iframe_doc_root(scope: &mut v8::PinScope<'_, '_>, node_w: Local<'_, v8::Value>) -> bool {
    let mut cur = Local::<v8::Object>::try_from(node_w).ok();
    for _ in 0..512 {
        let Some(n) = cur else { return false };
        if get_prop(scope, n, "_isIframeDocRoot").is_some_and(|v| v.boolean_value(scope)) {
            return true;
        }
        cur = get_prop(scope, n, "parentNode")
            .filter(|v| !v.is_null_or_undefined())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    }
    false
}

pub(crate) fn post_insert_scan_reactions(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    node_w: Local<'_, v8::Value>,
    scan_v: Local<'_, v8::Value>,
) {
    let k_s = istr(scope, b"s");
    let scan_ok = Local::<v8::Object>::try_from(scan_v)
        .ok()
        .filter(|o| o.get(scope, k_s.into()).is_some_and(|v| v.is_array()));
    if let Some(sc) = scan_ok {
        let k_mo = istr(scope, b"mo");
        if sc
            .get(scope, k_mo.into())
            .is_some_and(|v| v.boolean_value(scope))
        {
            let _ = call_global(scope, global, "__moArm", &[]);
        }
        let k_mc = istr(scope, b"mc");
        if sc
            .get(scope, k_mc.into())
            .is_some_and(|v| v.boolean_value(scope))
        {
            let _ = call_global(scope, global, "__disconnectMovedElements", &[sc.into()]);
        }
        let k_f = istr(scope, b"f");
        if sc
            .get(scope, k_f.into())
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            .is_some_and(|a| a.length() > 0)
        {
            let _ = call_global(scope, global, "_registerIframesIn", &[node_w, sc.into()]);
        } else if !get_prop(scope, sc, "c").is_some_and(|v| v.boolean_value(scope))
            && get_prop(scope, global, "__diting_iframeDocCount")
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(0)
                > 0
            && in_iframe_doc_root(scope, node_w)
        {
            if let Ok(no) = Local::<v8::Object>::try_from(node_w) {
                let nid = nid_val(scope, no);
                if let Some(sub) = call_global(scope, global, "_scanSubtree", &[nid])
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .filter(|o| {
                        o.get(scope, k_f.into())
                            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                            .is_some_and(|a| a.length() > 0)
                    })
                {
                    let _ = call_global(scope, global, "_registerIframesIn", &[node_w, sub.into()]);
                }
            }
        }
        let k_nd = istr(scope, b"nd");
        if let Some(nd) = sc
            .get(scope, k_nd.into())
            .filter(|v| Local::<v8::Array>::try_from(*v).is_ok_and(|a| a.length() > 0))
        {
            let _ = call_global(scope, global, "_namedDelta", &[nd]);
        }
    }
    let sc_arg: Local<v8::Value> = scan_ok
        .map(|s| s.into())
        .unwrap_or_else(|| v8::null(scope).into());
    let _ = call_global(scope, global, "__prepareInsertedSubtree", &[node_w, sc_arg]);
}

pub(crate) unsafe extern "C" fn cb_node_text_content_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let nid = nid_val(scope, args.this());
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
        bump_mutation_epoch(scope, global);
        let sv = if val.is_null_or_undefined() {
            v8_str(scope, "")
        } else {
            let Some(s) = val.to_string(scope) else {
                return;
            };
            s
        };
        if call_method(scope, ops, "op_set_text_content", &[nid, sv.into()])
            .is_some_and(|r| r.boolean_value(scope))
        {
            let _ = call_global(scope, global, "__moArm", &[]);
        }
        return;
    }
    if t != 1 && t != 11 {
        return;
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
    for (c, scan_ok) in removed {
        if scan_ok.is_none() {
            continue;
        }
        let w = wrap_node(scope, global, c);
        post_remove_scan_reactions(scope, global, w, scan_ok);
    }
}

unsafe extern "C" fn cb_node_value_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let t = get_prop(scope, this, "nodeType")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if t == 3 || t == 8 {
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

unsafe extern "C" fn cb_node_value_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let t = get_prop(scope, this, "nodeType")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if t == 3 || t == 8 {
        let global = scope.get_current_context().global(scope);
        bump_mutation_epoch(scope, global);
        let val = args.get(0);
        let sv = if val.is_null_or_undefined() {
            v8_str(scope, "")
        } else {
            let Some(s) = val.to_string(scope) else {
                return;
            };
            s
        };
        let nid = nid_val(scope, this);
        if let Some(ops) = ops_obj(scope, global) {
            if call_method(scope, ops, "op_set_text_content", &[nid, sv.into()])
                .is_some_and(|r| r.boolean_value(scope))
            {
                let _ = call_global(scope, global, "__moArm", &[]);
            }
        }
    }
}

unsafe extern "C" fn cb_node_parent_node_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let nid = nid_val(scope, args.this());
    if !nid.is_number() {
        rv.set_null();
        return;
    }
    let global = scope.get_current_context().global(scope);
    let p = ops_obj(scope, global)
        .and_then(|ops| call_method(scope, ops, "op_parent_node", &[nid]))
        .filter(|v| v.int32_value(scope).unwrap_or(-1) >= 0);
    if let Some(pn) = p {
        rv.set(wrap_node(scope, global, pn));
    } else {
        rv.set_null();
    }
}

unsafe extern "C" fn cb_node_parent_elem_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if let Some(po) = get_prop(scope, args.this(), "parentNode")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if get_prop(scope, po, "nodeType").and_then(|v| v.int32_value(scope)) == Some(1) {
            rv.set(po.into());
            return;
        }
    }
    rv.set_null();
}

unsafe extern "C" fn cb_node_child_nodes_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let nid = nid_val(scope, args.this());
    let wrapped = v8::Array::new(scope, 0);
    if nid.is_number() {
        if let Some(ids) = ops_obj(scope, global)
            .and_then(|ops| call_method(scope, ops, "op_child_nodes", &[nid]))
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        {
            let mut out_i = 0u32;
            for i in 0..ids.length() {
                if let Some(id_v) = ids.get_index(scope, i) {
                    let w = wrap_node(scope, global, id_v);
                    if w.boolean_value(scope) {
                        wrapped.set_index(scope, out_i, w);
                        out_i += 1;
                    }
                }
            }
        }
    }
    if let Some(nl) = call_global(scope, global, "_nodeList", &[wrapped.into()]) {
        rv.set(nl);
    }
}

// mode: 0 = firstChild, 1 = lastChild, 2 = nextSibling, 3 = previousSibling
unsafe extern "C" fn cb_node_rel_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let nid = nid_val(scope, args.this());
    if !nid.is_number() {
        rv.set_null();
        return;
    }
    let op_name = match args.data().int32_value(scope).unwrap_or(0) {
        0 => "op_first_child",
        1 => "op_last_child",
        2 => "op_next_sibling",
        _ => "op_prev_sibling",
    };
    let global = scope.get_current_context().global(scope);
    if let Some(ops) = ops_obj(scope, global) {
        if let Some(rn) = call_method(scope, ops, op_name, &[nid]) {
            rv.set(wrap_node(scope, global, rn));
            return;
        }
    }
    rv.set_null();
}

// ---------- Node tree mutators & queries ------------------------------------

fn is_unwrappable_fragment(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    node: Local<'_, v8::Object>,
) -> bool {
    if is_element_proto_fast(scope, global, node) {
        return false;
    }
    get_prop(scope, node, "nodeType").and_then(|v| v.int32_value(scope)) == Some(11)
        && get_prop(scope, node, "nodeName")
            .and_then(|v| v.to_string(scope))
            .is_some_and(|s| s.to_rust_string_lossy(scope) == "#document-fragment")
        && !is_native_shadow_root(scope, global, node.into())
}

pub(crate) fn collect_array_like<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    list: Local<'_, v8::Object>,
) -> Vec<Local<'s, v8::Object>> {
    let len = get_prop(scope, list, "length")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let mut out = Vec::with_capacity(len as usize);
    for i in 0..len {
        if let Some(o) = list
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            out.push(o);
        }
    }
    out
}

fn check_doc_single_element(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    parent: Local<'_, v8::Object>,
    child: Local<'_, v8::Object>,
    mth: &str,
) -> bool {
    if is_element_proto_fast(scope, global, parent) {
        return true;
    }
    if get_prop(scope, parent, "nodeType").and_then(|v| v.int32_value(scope)) == Some(9)
        && get_prop(scope, child, "nodeType").and_then(|v| v.int32_value(scope)) == Some(1)
    {
        if let Some(cn) = get_prop(scope, parent, "childNodes")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            for k in collect_array_like(scope, cn) {
                if !k.strict_equals(child.into())
                    && get_prop(scope, k, "nodeType").and_then(|v| v.int32_value(scope)) == Some(1)
                {
                    svg_throw_dom(
                        scope,
                        &format!("Failed to execute '{mth}' on 'Node': Only one element on document allowed."),
                        "HierarchyRequestError",
                    );
                    return false;
                }
            }
        }
    }
    true
}

fn notify_frag_insert(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    parent: Local<'_, v8::Object>,
    kids: &[Local<'_, v8::Object>],
) {
    if kids.is_empty()
        || !get_prop(scope, global, "__moCount").is_some_and(|v| v.boolean_value(scope))
    {
        return;
    }
    let added = v8::Array::new(scope, kids.len() as i32);
    for (i, k) in kids.iter().enumerate() {
        let kn = nid_val(scope, *k);
        added.set_index(scope, i as u32, kn);
    }
    let empty = v8::Array::new(scope, 0);
    let nl: Local<v8::Value> = v8::null(scope).into();
    let prev_nid = get_prop(scope, kids[0], "previousSibling")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .map(|o| nid_val(scope, o))
        .unwrap_or(nl);
    let next_nid = get_prop(scope, kids[kids.len() - 1], "nextSibling")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .map(|o| nid_val(scope, o))
        .unwrap_or(nl);
    let cl = v8_str(scope, "childList");
    let pnid = nid_val(scope, parent);
    let _ = call_global(
        scope,
        global,
        "__notifyMutation",
        &[
            cl.into(),
            pnid,
            added.into(),
            empty.into(),
            nl,
            nl,
            prev_nid,
            next_nid,
        ],
    );
}

unsafe extern "C" fn cb_node_append_child(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let c_v = args.get(0);
    if !c_v.boolean_value(scope) {
        rv.set(c_v);
        return;
    }
    let Ok(c) = Local::<v8::Object>::try_from(c_v) else {
        rv.set(c_v);
        return;
    };
    let this = args.this();
    let batch = args.get(1);
    let global = scope.get_current_context().global(scope);
    if is_unwrappable_fragment(scope, global, c) {
        let kids = get_prop(scope, c, "childNodes")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .map(|cn| collect_array_like(scope, cn))
            .unwrap_or_default();
        let bt = v8::Boolean::new(scope, true);
        for k in &kids {
            if call_method(scope, this, "appendChild", &[(*k).into(), bt.into()]).is_none() {
                return;
            }
        }
        notify_frag_insert(scope, global, this, &kids);
        rv.set(c_v);
        return;
    }
    if !check_doc_single_element(scope, global, this, c, "appendChild") {
        return;
    }
    let pnid = nid_val(scope, this);
    let cnid = nid_val(scope, c);
    let Some(scan_v) = call_global(scope, global, "_scanAppend", &[pnid, cnid, batch]) else {
        return;
    };
    post_insert_scan_reactions(scope, global, c_v, scan_v);
    rv.set(c_v);
}

unsafe extern "C" fn cb_node_remove_child(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let c_v = args.get(0);
    if !c_v.boolean_value(scope) {
        rv.set(c_v);
        return;
    }
    let Ok(c) = Local::<v8::Object>::try_from(c_v) else {
        rv.set(c_v);
        return;
    };
    let global = scope.get_current_context().global(scope);
    let cnid = nid_val(scope, c);
    let Some(scan_v) = call_global(scope, global, "_scanRemove", &[cnid, args.get(1)]) else {
        return;
    };
    let scan_ok = Local::<v8::Object>::try_from(scan_v)
        .ok()
        .filter(|o| get_prop(scope, *o, "e").is_some_and(|e| e.is_array()));
    if let Some(sc) = scan_ok {
        if get_prop(scope, sc, "mo").is_some_and(|v| v.boolean_value(scope)) {
            let _ = call_global(scope, global, "__moArm", &[]);
        }
    }
    post_remove_scan_reactions(scope, global, c_v, scan_ok);
    rv.set(c_v);
}

unsafe extern "C" fn cb_node_replace_child(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let new_v = args.get(0);
    let old_v = args.get(1);
    if !old_v.boolean_value(scope) || !new_v.boolean_value(scope) {
        rv.set(old_v);
        return;
    }
    let (Ok(new_c), Ok(old_c)) = (
        Local::<v8::Object>::try_from(new_v),
        Local::<v8::Object>::try_from(old_v),
    ) else {
        rv.set(old_v);
        return;
    };
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    if is_unwrappable_fragment(scope, global, new_c) {
        let kids = get_prop(scope, new_c, "childNodes")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .map(|cn| collect_array_like(scope, cn))
            .unwrap_or_default();
        for k in kids {
            if call_method(scope, this, "insertBefore", &[k.into(), old_v]).is_none() {
                return;
            }
        }
        if call_method(scope, this, "removeChild", &[old_v]).is_none() {
            return;
        }
        rv.set(old_v);
        return;
    }
    let bt = v8::Boolean::new(scope, true);
    let nnid = nid_val(scope, new_c);
    let onid = nid_val(scope, old_c);
    let Some(in_scan) = call_global(scope, global, "_scanInsertBefore", &[nnid, onid, bt.into()])
    else {
        return;
    };
    let Some(out_scan) = call_global(scope, global, "_scanRemove", &[onid, bt.into()]) else {
        return;
    };
    let out_ok = Local::<v8::Object>::try_from(out_scan)
        .ok()
        .filter(|o| get_prop(scope, *o, "e").is_some_and(|e| e.is_array()));
    if let Some(sc) = out_ok {
        let _ = call_global(scope, global, "__diting_pruneRemovedFrames", &[sc.into()]);
    }
    let out_arg: Local<v8::Value> = out_ok
        .map(|s| s.into())
        .unwrap_or_else(|| v8::null(scope).into());
    let _ = call_global(
        scope,
        global,
        "__disconnectCustomElementsIn",
        &[old_v, out_arg],
    );
    if let Some(sc) = out_ok {
        if let Some(nd) = get_prop(scope, sc, "nd") {
            let _ = call_global(scope, global, "_namedDelta", &[nd]);
        }
    }
    if get_prop(scope, global, "__moCount").is_some_and(|v| v.boolean_value(scope)) {
        let added = v8::Array::new(scope, 1);
        added.set_index(scope, 0, nnid);
        let removed = v8::Array::new(scope, 1);
        removed.set_index(scope, 0, onid);
        let nl: Local<v8::Value> = v8::null(scope).into();
        let prev_nid = get_prop(scope, new_c, "previousSibling")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .map(|o| nid_val(scope, o))
            .unwrap_or(nl);
        let next_nid = get_prop(scope, new_c, "nextSibling")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .map(|o| nid_val(scope, o))
            .unwrap_or(nl);
        let cl = v8_str(scope, "childList");
        let pnid = nid_val(scope, this);
        let _ = call_global(
            scope,
            global,
            "__notifyMutation",
            &[
                cl.into(),
                pnid,
                added.into(),
                removed.into(),
                nl,
                nl,
                prev_nid,
                next_nid,
            ],
        );
    }
    post_insert_scan_reactions(scope, global, new_v, in_scan);
    rv.set(old_v);
}

unsafe extern "C" fn cb_node_insert_before(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let n_v = args.get(0);
    if !n_v.boolean_value(scope) {
        rv.set(n_v);
        return;
    }
    let ref_v = args.get(1);
    let batch = args.get(2);
    let this = args.this();
    if !ref_v.boolean_value(scope) {
        if call_method(scope, this, "appendChild", &[n_v, batch]).is_some() {
            rv.set(n_v);
        }
        return;
    }
    let (Ok(n_o), Ok(ref_o)) = (
        Local::<v8::Object>::try_from(n_v),
        Local::<v8::Object>::try_from(ref_v),
    ) else {
        rv.set(n_v);
        return;
    };
    let global = scope.get_current_context().global(scope);
    if is_unwrappable_fragment(scope, global, n_o) {
        let kids = get_prop(scope, n_o, "childNodes")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .map(|cn| collect_array_like(scope, cn))
            .unwrap_or_default();
        let bt = v8::Boolean::new(scope, true);
        for k in &kids {
            if call_method(
                scope,
                this,
                "insertBefore",
                &[(*k).into(), ref_v, bt.into()],
            )
            .is_none()
            {
                return;
            }
        }
        notify_frag_insert(scope, global, this, &kids);
        rv.set(n_v);
        return;
    }
    if !check_doc_single_element(scope, global, this, n_o, "insertBefore") {
        return;
    }
    let nnid = nid_val(scope, n_o);
    let rnid = nid_val(scope, ref_o);
    let Some(scan_v) = call_global(scope, global, "_scanInsertBefore", &[nnid, rnid, batch]) else {
        return;
    };
    post_insert_scan_reactions(scope, global, n_v, scan_v);
    rv.set(n_v);
}

unsafe extern "C" fn cb_node_contains(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let o_v = args.get(0);
    if o_v.strict_equals(this.into()) {
        rv.set_bool(true);
        return;
    }
    let Ok(o) = Local::<v8::Object>::try_from(o_v) else {
        rv.set_bool(false);
        return;
    };
    let global = scope.get_current_context().global(scope);
    let a1 = nid_val(scope, this);
    let a2 = nid_val(scope, o);
    let Some(res) = dom_checked(scope, global, "contains", a1, Some(a2)) else {
        return;
    };
    let ok = res
        .to_string(scope)
        .is_some_and(|s| s.to_rust_string_lossy(scope) == "true");
    rv.set_bool(ok);
}

unsafe extern "C" fn cb_node_has_child_nodes(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let a1 = nid_val(scope, args.this());
    let Some(res) = dom_checked(scope, global, "has_child_nodes", a1, None) else {
        return;
    };
    let ok = res
        .to_string(scope)
        .is_some_and(|s| s.to_rust_string_lossy(scope) == "true");
    rv.set_bool(ok);
}

unsafe extern "C" fn cb_node_clone_node(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let deep = args.get(0).boolean_value(scope);
    let global = scope.get_current_context().global(scope);
    let t = get_prop(scope, this, "nodeType")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if t == 1 {
        let a1 = nid_val(scope, this);
        let dv = v8_str(scope, if deep { "true" } else { "false" });
        let Some(cn_s) = dom_checked(scope, global, "clone_node", a1, Some(dv.into())) else {
            return;
        };
        let cn_num = cn_s.number_value(scope).unwrap_or(f64::NAN);
        let nv = v8::Number::new(scope, cn_num);
        let c = wrap_node(scope, global, nv.into());
        if c.boolean_value(scope) {
            let bt = v8::Boolean::new(scope, true);
            let _ = call_global(scope, global, "__upgradeCustomElementsIn", &[c, bt.into()]);
        }
        rv.set(c);
        return;
    }
    let Some(root_v) = call_global(scope, global, "_shallowCloneNode", &[this.into()]) else {
        return;
    };
    if !deep || !root_v.boolean_value(scope) {
        rv.set(root_v);
        return;
    }
    let Ok(root_o) = Local::<v8::Object>::try_from(root_v) else {
        rv.set(root_v);
        return;
    };
    let mut stack: Vec<(Local<v8::Object>, Local<v8::Object>)> = vec![(this, root_o)];
    while let Some((src, dst)) = stack.pop() {
        let src_tpl = get_prop(scope, src, "localName")
            .and_then(|v| v.to_string(scope))
            .is_some_and(|s| s.to_rust_string_lossy(scope) == "template");
        let dst_tpl = get_prop(scope, dst, "localName")
            .and_then(|v| v.to_string(scope))
            .is_some_and(|s| s.to_rust_string_lossy(scope) == "template");
        if src_tpl && dst_tpl {
            if let (Some(sc), Some(dc)) = (
                get_prop(scope, src, "content").and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                get_prop(scope, dst, "content").and_then(|v| Local::<v8::Object>::try_from(v).ok()),
            ) {
                if let Some(tk) = get_prop(scope, sc, "childNodes")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    for kid in collect_array_like(scope, tk) {
                        if let Some(co) =
                            call_global(scope, global, "_shallowCloneNode", &[kid.into()])
                                .filter(|v| v.boolean_value(scope))
                                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        {
                            let _ = call_method(scope, dc, "appendChild", &[co.into()]);
                            stack.push((kid, co));
                        }
                    }
                }
            }
        }
        if let Some(kids) =
            get_prop(scope, src, "childNodes").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            for kid in collect_array_like(scope, kids) {
                if let Some(co) = call_global(scope, global, "_shallowCloneNode", &[kid.into()])
                    .filter(|v| v.boolean_value(scope))
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let _ = call_method(scope, dst, "appendChild", &[co.into()]);
                    stack.push((kid, co));
                }
            }
        }
    }
    rv.set(root_o.into());
}

unsafe extern "C" fn cb_node_compare_doc_pos(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let other_v = args.get(0);
    let Ok(other) = Local::<v8::Object>::try_from(other_v) else {
        rv.set(v8::Integer::new(scope, 0).into());
        return;
    };
    let this = args.this();
    let n1 = nid_val(scope, this);
    let n2 = nid_val(scope, other);
    if n1.strict_equals(n2) {
        rv.set(v8::Integer::new(scope, 0).into());
        return;
    }
    let global = scope.get_current_context().global(scope);
    let Some(r1_v) = dom_checked(scope, global, "node_root", n1, None) else {
        return;
    };
    let Some(r2_v) = dom_checked(scope, global, "node_root", n2, None) else {
        return;
    };
    let r1 = r1_v.number_value(scope).unwrap_or(f64::NAN);
    let r2 = r2_v.number_value(scope).unwrap_or(f64::NAN);
    if r1 != r2 {
        let f1 = n1.number_value(scope).unwrap_or(0.0);
        let f2 = n2.number_value(scope).unwrap_or(0.0);
        let dir = if f1 < f2 { 4 } else { 2 };
        rv.set(v8::Integer::new(scope, 1 | 32 | dir).into());
        return;
    }
    if call_method(scope, this, "contains", &[other_v]).is_some_and(|v| v.boolean_value(scope)) {
        rv.set(v8::Integer::new(scope, 16 | 4).into());
        return;
    }
    if get_prop(scope, other, "contains").is_some_and(|v| v.is_function())
        && call_method(scope, other, "contains", &[this.into()])
            .is_some_and(|v| v.boolean_value(scope))
    {
        rv.set(v8::Integer::new(scope, 8 | 2).into());
        return;
    }
    let Some(ord_v) = dom_checked(scope, global, "compare_order", n1, Some(n2)) else {
        return;
    };
    let ord = ord_v.number_value(scope).unwrap_or(0.0);
    rv.set(v8::Integer::new(scope, if ord < 0.0 { 4 } else { 2 }).into());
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
