//! Phase D2b: Native `DocumentFragment`, `DocumentType`, `HTMLDocument`,
//! `ShadowRoot` (incl. `adoptedStyleSheets` & 刀66 members), `XMLDocument`,
//! `MathMLElement`, `EventTarget` prototype linkage, `__diting_dom_deferred`
//! drain, and [`install_domcore`].
//!
//! Replaces lines 2061–2164, 2210–2284, 2304–2351, 2485–2493, 2670–2698 of `domcore.js`.

use v8::{
    FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, PropertyDescriptor, ReturnValue,
};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::bootstrap_d2::hide_own_underscore_props;
use super::dom_shims_d1c::install_hidden_val;
use super::domcore_chardata_d2::{cb_const_int_get, cb_const_str_get};
use super::domcore_doc_d2::install_document;
use super::domcore_elem_d2::install_element;
use super::domcore_elem_query_d2::SR_CTOR_SLOT_KEY;
use super::domcore_node_d2::{
    cb_dom_nid_ctor, dom_checked, install_node_and_chardata, is_native_shadow_root,
    mark_native_shadow_root, nid_val, wrap_node,
};
use super::finalize_window::{
    alloc_patch_slot, make_native_fn, new_weak_map, read_patch_slot, wm_get, wm_set, RawCb,
};
use super::htmlelem_core_d2::{
    build_elem_sub_ctor, def_own_hidden, new_target_name, push_hide_list,
};
use super::svg_values_d1q::{svg_dacc, svg_dmth, svg_proto, svg_throw_dom, svg_throw_type};

pub(crate) fn domcore_sub_external_refs() -> [RawCb; 21] {
    [
        cb_doc_frag_ctor,
        cb_frag_by_id,
        cb_frag_clone_node,
        cb_doctype_ctor,
        cb_doctype_get,
        cb_doctype_val_set,
        cb_htmldoc_ctor,
        cb_mathml_ctor,
        cb_shadow_root_ctor,
        cb_sr_get,
        cb_sr_inner_html_set,
        cb_sr_clone_node,
        cb_sr_set_html_unsafe,
        cb_sr_get_html,
        cb_sr_adopted_get,
        cb_sr_adopted_set,
        cb_sr_k66_null_get,
        cb_sr_k66_noop_set,
        cb_sr_onslotchange_get,
        cb_sr_onslotchange_set,
        cb_sr_get_selection,
    ]
}

pub(crate) fn domcore_sub_extra_external_refs() -> [RawCb; 1] {
    [cb_sr_from_point]
}

// ---------- DocumentFragment ------------------------------------------------

unsafe extern "C" fn cb_doc_frag_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if !args.is_construct_call() {
        svg_throw_type(
            scope,
            "Failed to construct 'DocumentFragment': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let mint = get_prop(scope, global, "__diting_ctorMint");
    let is_minted = args.length() >= 2
        && mint.is_some_and(|m| args.get(0).strict_equals(m))
        && args.get(1).is_number();
    let nid_v: Local<v8::Value> = if is_minted {
        args.get(1)
    } else {
        let emp = v8_str(scope, "");
        let Some(ns) = dom_checked(scope, global, "create_document_fragment", emp.into(), None)
        else {
            return;
        };
        let n = ns.number_value(scope).unwrap_or(0.0);
        let nv = v8::Number::new(scope, n);
        if let Some(cache) =
            get_prop(scope, global, "_cache").and_then(|v| Local::<v8::Map>::try_from(v).ok())
        {
            let _ = cache.set(scope, nv.into(), args.this().into());
        }
        nv.into()
    };
    let this = args.this();
    def_own_hidden(scope, this, "_nid", nid_v);
    hide_own_underscore_props(scope, this);
}

unsafe extern "C" fn cb_frag_by_id(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if !super::finalize_ladders::check_min_args(
        scope,
        args.length(),
        1,
        "DocumentFragment",
        "getElementById",
    ) {
        return;
    }
    let Some(ns) = args.get(0).to_string(scope) else {
        return;
    };
    let needle = ns.to_rust_string_lossy(scope);
    if needle.is_empty() {
        rv.set_null();
        return;
    }
    let mut stack: Vec<Local<v8::Object>> = Vec::new();
    if let Some(cn) = get_prop(scope, args.this(), "childNodes")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let len = get_prop(scope, cn, "length")
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0);
        for i in (0..len).rev() {
            if let Some(o) = cn
                .get_index(scope, i)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                stack.push(o);
            }
        }
    }
    while let Some(node) = stack.pop() {
        let raw = super::dispatch::unwrap_platform_proxy(scope, node).unwrap_or(node);
        if get_prop(scope, raw, "nodeType").and_then(|v| v.int32_value(scope)) == Some(1)
            && super::svg_values_d1q::el_get_attr(scope, raw, "id").as_deref()
                == Some(needle.as_str())
        {
            rv.set(node.into());
            return;
        }
        if let Some(cn) =
            get_prop(scope, raw, "childNodes").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let len = get_prop(scope, cn, "length")
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            for i in (0..len).rev() {
                if let Some(o) = cn
                    .get_index(scope, i)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    stack.push(o);
                }
            }
        }
    }
    rv.set_null();
}

unsafe extern "C" fn cb_frag_clone_node(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let deep = args.get(0).boolean_value(scope);
    let global = scope.get_current_context().global(scope);
    let a1 = nid_val(scope, this);
    if !a1.is_null_or_undefined() {
        let dv = v8_str(scope, if deep { "true" } else { "false" });
        if let Some(cn_s) = dom_checked(scope, global, "clone_node", a1, Some(dv.into())) {
            let cn_num = cn_s.number_value(scope).unwrap_or(f64::NAN);
            if cn_num.is_finite() && cn_num >= 0.0 {
                let nv = v8::Number::new(scope, cn_num);
                let c = wrap_node(scope, global, nv.into());
                if deep && c.boolean_value(scope) {
                    let bf = v8::Boolean::new(scope, false);
                    let _ =
                        call_global(scope, global, "__upgradeCustomElementsIn", &[c, bf.into()]);
                }
                rv.set(c);
                return;
            }
        }
    }
    let Some(doc) =
        get_prop(scope, global, "document").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(frag) = call_method(scope, doc, "createDocumentFragment", &[])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    if deep {
        if let Some(kids) =
            get_prop(scope, this, "childNodes").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let len = get_prop(scope, kids, "length")
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            let bt = v8::Boolean::new(scope, true);
            for i in 0..len {
                if let Some(ko) = kids
                    .get_index(scope, i)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    if let Some(cl) = call_method(scope, ko, "cloneNode", &[bt.into()])
                        .filter(|v| v.boolean_value(scope))
                    {
                        let _ = call_method(scope, frag, "appendChild", &[cl]);
                    }
                }
            }
        }
    }
    rv.set(frag.into());
}

// ---------- DocumentType / HTMLDocument / MathMLElement ---------------------

unsafe extern "C" fn cb_doctype_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if !args.is_construct_call() {
        svg_throw_type(
            scope,
            "Class constructor DocumentType cannot be invoked without 'new'",
        );
        return;
    }
    let this = args.this();
    def_own_hidden(scope, this, "_nid", args.get(0));
    def_own_hidden(scope, this, "_name", args.get(1));
    def_own_hidden(scope, this, "_publicId", args.get(2));
    def_own_hidden(scope, this, "_systemId", args.get(3));
    hide_own_underscore_props(scope, this);
}

// mode: 0=_name, 1=_publicId, 2=_systemId, 3=nodeValue(null), 4=ownerDocument
unsafe extern "C" fn cb_doctype_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    match args.data().int32_value(scope).unwrap_or(0) {
        0 => {
            if let Some(v) = get_prop(scope, this, "_name") {
                rv.set(v);
            }
        }
        1 => {
            if let Some(v) = get_prop(scope, this, "_publicId") {
                rv.set(v);
            }
        }
        2 => {
            if let Some(v) = get_prop(scope, this, "_systemId") {
                rv.set(v);
            }
        }
        3 => rv.set_null(),
        _ => {
            let global = scope.get_current_context().global(scope);
            let wm_hit = get_prop(scope, global, "__diting_ownerDocs")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|wm| call_method(scope, wm, "get", &[this.into()]))
                .filter(|v| v.is_object());
            if let Some(od) = wm_hit
                .or_else(|| {
                    get_prop(scope, this, "_ownerDocument").filter(|v| v.boolean_value(scope))
                })
                .or_else(|| get_prop(scope, global, "document"))
            {
                rv.set(od);
            }
        }
    }
}

unsafe extern "C" fn cb_doctype_val_set(_: *const FunctionCallbackInfo) {}

unsafe extern "C" fn cb_htmldoc_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if !args.is_construct_call() {
        svg_throw_type(
            scope,
            "Failed to construct 'HTMLDocument': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let mint = get_prop(scope, global, "__diting_ctorMint");
    let ok = args.length() >= 2
        && mint.is_some_and(|m| args.get(0).strict_equals(m))
        && args.get(1).is_number();
    if !ok {
        let nm = new_target_name(scope, args.new_target(), "?");
        svg_throw_type(
            scope,
            &format!("Failed to construct '{nm}': Illegal constructor"),
        );
        return;
    }
    let this = args.this();
    super::webmcp_api::stamp_document_brand(scope, this);
    def_own_hidden(scope, this, "_nid", args.get(1));
    hide_own_underscore_props(scope, this);
}

unsafe extern "C" fn cb_mathml_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if !args.is_construct_call() {
        svg_throw_type(
            scope,
            "Failed to construct 'MathMLElement': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return;
    }
    let nm = new_target_name(scope, args.new_target(), "?");
    svg_throw_type(
        scope,
        &format!("Failed to construct '{nm}': Illegal constructor"),
    );
}

// ---------- ShadowRoot ------------------------------------------------------

unsafe extern "C" fn cb_shadow_root_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if !args.is_construct_call() {
        svg_throw_type(
            scope,
            "Failed to construct 'ShadowRoot': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return;
    }
    let host = args.get(1);
    if host.is_null_or_undefined() {
        let nm = new_target_name(scope, args.new_target(), "?");
        svg_throw_type(
            scope,
            &format!("Failed to construct '{nm}': Illegal constructor"),
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    def_own_hidden(scope, this, "_nid", args.get(0));
    mark_native_shadow_root(scope, global, this.into());

    let opts = Local::<v8::Object>::try_from(args.get(2)).ok();
    let is_closed = opts
        .and_then(|o| get_prop(scope, o, "mode"))
        .and_then(|v| v.to_string(scope))
        .is_some_and(|s| s.to_rust_string_lossy(scope) == "closed");
    let is_manual = opts
        .and_then(|o| get_prop(scope, o, "slotAssignment"))
        .and_then(|v| v.to_string(scope))
        .is_some_and(|s| s.to_rust_string_lossy(scope) == "manual");
    let del_f = opts
        .and_then(|o| get_prop(scope, o, "delegatesFocus"))
        .is_some_and(|v| v.boolean_value(scope));
    let clon = opts
        .and_then(|o| get_prop(scope, o, "clonable"))
        .is_some_and(|v| v.boolean_value(scope));
    let ser = opts
        .and_then(|o| get_prop(scope, o, "serializable"))
        .is_some_and(|v| v.boolean_value(scope));

    def_own_hidden(scope, this, "_host", host);
    let mv = v8_str(scope, if is_closed { "closed" } else { "open" });
    def_own_hidden(scope, this, "_mode", mv.into());
    let dfv = v8::Boolean::new(scope, del_f);
    def_own_hidden(scope, this, "_delegatesFocus", dfv.into());
    let sav = v8_str(scope, if is_manual { "manual" } else { "named" });
    def_own_hidden(scope, this, "_slotAssignment", sav.into());
    let clv = v8::Boolean::new(scope, clon);
    def_own_hidden(scope, this, "_clonable", clv.into());
    let srv = v8::Boolean::new(scope, ser);
    def_own_hidden(scope, this, "_serializable", srv.into());
    hide_own_underscore_props(scope, this);
}

// 0=_host, 1=_mode, 2=innerHTML, 3=_delegatesFocus, 4=_slotAssignment,
// 5=_clonable, 6=_serializable, 7=activeElement(null), 8=styleSheets([])
unsafe extern "C" fn cb_sr_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    match args.data().int32_value(scope).unwrap_or(0) {
        0 => {
            if let Some(v) = get_prop(scope, this, "_host") {
                rv.set(v);
            }
        }
        1 => {
            if let Some(v) = get_prop(scope, this, "_mode") {
                rv.set(v);
            }
        }
        2 => {
            let global = scope.get_current_context().global(scope);
            let cmd = v8_str(scope, "inner_html");
            let nid = nid_val(scope, this);
            let Some(res) = call_global(scope, global, "_domParse", &[cmd.into(), nid]) else {
                return;
            };
            if res.is_null_or_undefined() {
                rv.set(v8_str(scope, "").into());
            } else {
                rv.set(res);
            }
        }
        3 => {
            if let Some(v) = get_prop(scope, this, "_delegatesFocus") {
                rv.set(v);
            }
        }
        4 => {
            if let Some(v) = get_prop(scope, this, "_slotAssignment") {
                rv.set(v);
            }
        }
        5 => {
            if let Some(v) = get_prop(scope, this, "_clonable") {
                rv.set(v);
            }
        }
        6 => {
            if let Some(v) = get_prop(scope, this, "_serializable") {
                rv.set(v);
            }
        }
        7 => {
            let global = scope.get_current_context().global(scope);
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
                    if root.strict_equals(this.into()) {
                        rv.set(cur.into());
                        return;
                    }
                    if let Some(host) = get_prop(scope, root, "host")
                        .filter(|v| v.is_object() && !v.is_null())
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        cur = host;
                    } else {
                        break;
                    }
                }
            }
            rv.set_null();
        }
        _ => rv.set(v8::Array::new(scope, 0).into()),
    }
}

fn flush_slotchange_cb(
    scope: &mut v8::PinScope<'_, '_>,
    _args: v8::FunctionCallbackArguments<'_>,
    _rv: v8::ReturnValue<'_>,
) {
    let global = scope.get_current_context().global(scope);
    let bf = v8::Boolean::new(scope, false);
    let arm_k: Local<Name> = v8_str(scope, "__diting_slotChangeArmed").into();
    let _ = global.set(scope, arm_k.into(), bf.into());
    let Some(set_obj) = get_prop(scope, global, "__diting_pendingSlotChange")
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
    else {
        return;
    };
    let arr = set_obj.as_array(scope);
    set_obj.clear();
    let Some(ev_ctor) =
        get_prop(scope, global, "Event").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let ty = v8_str(scope, "slotchange");
    for i in 0..arr.length() {
        let Some(nid_v) = arr.get_index(scope, i) else {
            continue;
        };
        let Some(slot_obj) = call_global(scope, global, "_wrap", &[nid_v])
            .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        let init = v8::Object::new(scope);
        let bt = v8::Boolean::new(scope, true);
        let bk: Local<Name> = v8_str(scope, "bubbles").into();
        let _ = init.set(scope, bk.into(), bt.into());
        if let Some(ev) = ev_ctor.new_instance(scope, &[ty.into(), init.into()]) {
            let _ = call_method(scope, slot_obj, "dispatchEvent", &[ev.into()]);
        }
    }
}

pub(crate) fn enqueue_slotchange_nids(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    sc_val: Local<'_, v8::Value>,
) {
    let Ok(sc_arr) = Local::<v8::Array>::try_from(sc_val) else {
        return;
    };
    if sc_arr.length() == 0 {
        return;
    }
    let set_obj = match get_prop(scope, global, "__diting_pendingSlotChange")
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
    {
        Some(s) => s,
        None => {
            let s = v8::Set::new(scope);
            def_own_hidden(scope, global, "__diting_pendingSlotChange", s.into());
            s
        }
    };
    for i in 0..sc_arr.length() {
        if let Some(v) = sc_arr.get_index(scope, i) {
            let _ = set_obj.add(scope, v);
        }
    }
    let armed =
        get_prop(scope, global, "__diting_slotChangeArmed").is_some_and(|v| v.boolean_value(scope));
    if !armed {
        let bt = v8::Boolean::new(scope, true);
        def_own_hidden(scope, global, "__diting_slotChangeArmed", bt.into());
        if let Some(cb) = v8::Function::new(scope, flush_slotchange_cb) {
            scope.enqueue_microtask(cb);
        }
    }
}

fn set_sr_html_and_notify(
    scope: &mut v8::PinScope<'_, '_>,
    cmd_name: &str,
    this: Local<'_, v8::Object>,
    val: Local<'_, v8::Value>,
) {
    let sv = if val.is_null_or_undefined() {
        v8_str(scope, "")
    } else {
        let Some(s) = val.to_string(scope) else {
            return;
        };
        s
    };
    let global = scope.get_current_context().global(scope);
    let nid = nid_val(scope, this);
    let cmd = v8_str(scope, cmd_name);
    if let Some(ndr_v) = call_global(scope, global, "_domParse", &[cmd.into(), nid, sv.into()]) {
        if let Ok(ndr) = Local::<v8::Object>::try_from(ndr_v) {
            if let Some(sc) = get_prop(scope, ndr, "sc").filter(|v| v.is_array()) {
                enqueue_slotchange_nids(scope, global, sc);
            }
        }
    }
    super::bootstrap_d2::bump_mutation_epoch(scope, global);
    super::dom_shims_d1d::on_details_inserted_subtree(scope, global, this, true);
}

unsafe extern "C" fn cb_sr_inner_html_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    set_sr_html_and_notify(scope, "set_inner_html", args.this(), args.get(0));
}

unsafe extern "C" fn cb_sr_clone_node(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    v8::callback_scope!(unsafe scope, info);
    svg_throw_dom(
        scope,
        "Failed to execute cloneNode on Node: ShadowRoot nodes are not clonable.",
        "NotSupportedError",
    );
}

unsafe extern "C" fn cb_sr_set_html_unsafe(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if !super::finalize_ladders::check_min_args(
        scope,
        args.length(),
        1,
        "ShadowRoot",
        "setHTMLUnsafe",
    ) {
        return;
    }
    set_sr_html_and_notify(scope, "set_html_unsafe", args.this(), args.get(0));
}

unsafe extern "C" fn cb_sr_get_html(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    if let Some(v) = super::domcore_elem_d2::get_node_html_with_options_native(
        scope,
        global,
        args.this(),
        args.get(0),
    ) {
        rv.set(v);
    }
}

unsafe extern "C" fn cb_sr_adopted_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let v = super::adopted_sheets_d1h::get_or_create_adopted_proxy(scope, global, args.this());
    rv.set(v);
}

unsafe extern "C" fn cb_sr_adopted_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    let _ = call_global(scope, global, "__adoptedSet", &[this.into(), args.get(0)]);
}

fn guard_sr(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
) -> bool {
    if !is_native_shadow_root(scope, global, this.into()) {
        svg_throw_type(scope, "Illegal invocation");
        return false;
    }
    true
}

unsafe extern "C" fn cb_sr_k66_null_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    if guard_sr(scope, global, args.this()) {
        rv.set_null();
    }
}

unsafe extern "C" fn cb_sr_k66_noop_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let _ = guard_sr(scope, global, args.this());
}

unsafe extern "C" fn cb_sr_onslotchange_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    if !guard_sr(scope, global, this) {
        return;
    }
    let key: Local<Name> = v8_str(scope, "onslotchange").into();
    if let Some(st) =
        get_prop(scope, this, "__onHandlers").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if st.has_own_property(scope, key).unwrap_or(false) {
            if let Some(v) = st.get(scope, key.into()) {
                rv.set(v);
                return;
            }
        }
    }
    rv.set_null();
}

unsafe extern "C" fn cb_sr_onslotchange_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    if !guard_sr(scope, global, this) {
        return;
    }
    let fn_v: Local<v8::Value> = if args.get(0).is_function() {
        crate::native::event_target::stamp_incumbent_on_handler(scope, args.get(0));
        args.get(0)
    } else {
        v8::null(scope).into()
    };
    let st = get_prop(scope, this, "__onHandlers")
        .filter(|v| v.boolean_value(scope))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .unwrap_or_else(|| {
            let o = v8::Object::new(scope);
            def_own_hidden(scope, this, "__onHandlers", o.into());
            o
        });
    set_prop(scope, st, "onslotchange", fn_v);
    crate::native::event_target::sync_on_handler_listener(scope, this, "slotchange", fn_v);
}

unsafe extern "C" fn cb_sr_get_selection(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    if !guard_sr(scope, global, this) {
        return;
    }
    let Some(wm) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    if let Some(hit) = wm_get(scope, wm, this.into()).filter(|v| !v.is_undefined()) {
        rv.set(hit);
        return;
    }
    if let Some(sel_ctor) =
        get_prop(scope, global, "Selection").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let mint = get_prop(scope, global, "__diting_ctorMint")
            .unwrap_or_else(|| v8::undefined(scope).into());
        if let Some(inst) = sel_ctor.new_instance(scope, &[this.into(), mint]) {
            wm_set(scope, wm, this.into(), inst.into());
            rv.set(inst.into());
        }
    }
}

// mode: 0 = elementFromPoint, 1 = elementsFromPoint
unsafe extern "C" fn cb_sr_from_point(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let mname = if args.data().int32_value(scope).unwrap_or(0) == 0 {
        "elementFromPoint"
    } else {
        "elementsFromPoint"
    };
    let global = scope.get_current_context().global(scope);
    let recv = get_prop(scope, global, "document")
        .filter(|v| v.boolean_value(scope))
        .unwrap_or_else(|| args.this().into());
    if let Some((_, dp)) = svg_proto(scope, global, "Document") {
        if let Some(f) =
            get_prop(scope, dp, mname).and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            let mut argv = Vec::with_capacity(args.length() as usize);
            for i in 0..args.length() {
                argv.push(args.get(i));
            }
            if let Some(res) = f.call(scope, recv, &argv) {
                rv.set(res);
            }
        }
    }
}

// ---------- Top-level `install_domcore` -------------------------------------

pub fn install_domcore(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let Some(node_ctor) = install_node_and_chardata(scope, global) else {
        return;
    };
    let Some((el_ctor, ep)) = install_element(scope, global, node_ctor) else {
        return;
    };
    let Some((doc_ctor, dp)) = install_document(scope, global, node_ctor) else {
        return;
    };

    // DocumentFragment extends Node
    let (frag_ctor, fp) = build_elem_sub_ctor(
        scope,
        global,
        "DocumentFragment",
        node_ctor,
        cb_doc_frag_ctor,
        None,
    )
    .unwrap();
    let i11 = v8::Integer::new(scope, 11);
    svg_dacc(
        scope,
        fp,
        "nodeType",
        cb_const_int_get,
        None,
        Some(i11.into()),
    );
    let dfn = v8_str(scope, "#document-fragment");
    let dfn_slot = alloc_patch_slot(scope, global, dfn.into());
    svg_dacc(
        scope,
        fp,
        "nodeName",
        cb_const_str_get,
        None,
        Some(dfn_slot),
    );
    for prop in ["children", "firstElementChild", "lastElementChild"] {
        let pk: Local<Name> = v8_str(scope, prop).into();
        if let Some(d_v) = ep.get_own_property_descriptor(scope, pk) {
            if let Some(obj_c) = get_prop(scope, global, "Object")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let _ = call_method(scope, obj_c, "defineProperty", &[fp.into(), pk.into(), d_v]);
            }
        }
    }
    let frag_tag = v8::Integer::new(scope, 2);
    svg_dmth(
        scope,
        fp,
        "querySelector",
        1,
        super::domcore_elem_query_d2::cb_el_query_selector,
        Some(frag_tag.into()),
    );
    svg_dmth(
        scope,
        fp,
        "querySelectorAll",
        1,
        super::domcore_elem_query_d2::cb_el_query_selector_all,
        Some(frag_tag.into()),
    );
    svg_dmth(scope, fp, "getElementById", 1, cb_frag_by_id, None);
    super::finalize_ladders::mark_proto_self_arity_batch(
        scope,
        fp,
        "DocumentFragment",
        &[
            ("querySelector", 1, false),
            ("querySelectorAll", 1, false),
            ("getElementById", 1, false),
        ],
    );
    svg_dmth(scope, fp, "cloneNode", 0, cb_frag_clone_node, None);
    set_prop(scope, global, "DocumentFragment", frag_ctor.into());

    // DocumentType extends Node
    let (dt_ctor, dtp) = build_elem_sub_ctor(
        scope,
        global,
        "DocumentType",
        node_ctor,
        cb_doctype_ctor,
        None,
    )
    .unwrap();
    let dt_slot = alloc_patch_slot(scope, global, dt_ctor.into());
    install_hidden_val(scope, global, "__diting_dtCtorSlot", dt_slot);
    push_hide_list(scope, global, "__diting_dtCtorSlot");
    let i10 = v8::Integer::new(scope, 10);
    svg_dacc(
        scope,
        dtp,
        "nodeType",
        cb_const_int_get,
        None,
        Some(i10.into()),
    );
    let i0 = v8::Integer::new(scope, 0);
    let i1 = v8::Integer::new(scope, 1);
    let i2 = v8::Integer::new(scope, 2);
    let i3 = v8::Integer::new(scope, 3);
    let i4 = v8::Integer::new(scope, 4);
    svg_dacc(
        scope,
        dtp,
        "nodeName",
        cb_doctype_get,
        None,
        Some(i0.into()),
    );
    svg_dacc(scope, dtp, "name", cb_doctype_get, None, Some(i0.into()));
    svg_dacc(
        scope,
        dtp,
        "publicId",
        cb_doctype_get,
        None,
        Some(i1.into()),
    );
    svg_dacc(
        scope,
        dtp,
        "systemId",
        cb_doctype_get,
        None,
        Some(i2.into()),
    );
    svg_dacc(
        scope,
        dtp,
        "nodeValue",
        cb_doctype_get,
        Some(cb_doctype_val_set),
        Some(i3.into()),
    );
    svg_dacc(
        scope,
        dtp,
        "ownerDocument",
        cb_doctype_get,
        None,
        Some(i4.into()),
    );
    set_prop(scope, global, "DocumentType", dt_ctor.into());

    // HTMLDocument extends Document + globalThis.self = globalThis
    if let Some((hd_ctor, _)) = build_elem_sub_ctor(
        scope,
        global,
        "HTMLDocument",
        doc_ctor,
        cb_htmldoc_ctor,
        None,
    ) {
        set_prop(scope, global, "HTMLDocument", hd_ctor.into());
    }
    set_prop(scope, global, "self", global.into());

    // Snapshot-bound intrinsic DOM constructors:
    // `[Comment, CDATASection, ProcessingInstruction, DocumentFragment, Text, HTMLDocument, Node]`
    {
        let leaf_arr = v8::Array::new(scope, 7);
        for (idx, cn) in [
            "Comment",
            "CDATASection",
            "ProcessingInstruction",
            "DocumentFragment",
            "Text",
            "HTMLDocument",
            "Node",
        ]
        .iter()
        .enumerate()
        {
            if let Some(c) = get_prop(scope, global, cn) {
                leaf_arr.set_index(scope, idx as u32, c);
            }
        }
        let lslot = alloc_patch_slot(scope, global, leaf_arr.into());
        install_hidden_val(scope, global, "__diting_domLeafCtors", lslot);
        push_hide_list(scope, global, "__diting_domLeafCtors");
    }

    // ShadowRoot extends DocumentFragment
    if let Some((sr_ctor, srp)) = build_elem_sub_ctor(
        scope,
        global,
        "ShadowRoot",
        frag_ctor,
        cb_shadow_root_ctor,
        None,
    ) {
        let sr_slot = alloc_patch_slot(scope, global, sr_ctor.into());
        install_hidden_val(scope, global, SR_CTOR_SLOT_KEY, sr_slot);
        push_hide_list(scope, global, SR_CTOR_SLOT_KEY);
        for (prop, code) in [
            ("host", 0),
            ("mode", 1),
            ("delegatesFocus", 3),
            ("slotAssignment", 4),
            ("clonable", 5),
            ("serializable", 6),
            ("activeElement", 7),
            ("styleSheets", 8),
        ] {
            let cv = v8::Integer::new(scope, code);
            svg_dacc(scope, srp, prop, cb_sr_get, None, Some(cv.into()));
        }
        svg_dacc(
            scope,
            srp,
            "innerHTML",
            cb_sr_get,
            Some(cb_sr_inner_html_set),
            Some(i2.into()),
        );
        svg_dmth(scope, srp, "cloneNode", 0, cb_sr_clone_node, None);
        svg_dmth(scope, srp, "setHTMLUnsafe", 1, cb_sr_set_html_unsafe, None);
        super::finalize_ladders::mark_proto_self_arity(
            scope,
            srp,
            "ShadowRoot",
            "setHTMLUnsafe",
            1,
            false,
        );
        svg_dmth(scope, srp, "getHTML", 0, cb_sr_get_html, None);

        // adoptedStyleSheets (configurable: true, non-enumerable as in domcore.js:2247)
        if let (Some(ag), Some(as_fn)) = (
            make_native_fn(scope, cb_sr_adopted_get, "get adoptedStyleSheets", 0, None),
            make_native_fn(scope, cb_sr_adopted_set, "set adoptedStyleSheets", 1, None),
        ) {
            let mut ad = PropertyDescriptor::new_from_get_set(ag.into(), as_fn.into());
            ad.set_enumerable(false);
            ad.set_configurable(true);
            let ak: Local<Name> = v8_str(scope, "adoptedStyleSheets").into();
            let _ = srp.define_property(scope, ak, &ad);
        }

        // 刀66 ShadowRoot members
        svg_dacc(
            scope,
            srp,
            "fullscreenElement",
            cb_sr_k66_null_get,
            Some(cb_sr_k66_noop_set),
            None,
        );
        svg_dacc(
            scope,
            srp,
            "pictureInPictureElement",
            cb_sr_k66_null_get,
            None,
            None,
        );
        svg_dacc(
            scope,
            srp,
            "pointerLockElement",
            cb_sr_k66_null_get,
            None,
            None,
        );
        svg_dacc(
            scope,
            srp,
            "onslotchange",
            cb_sr_onslotchange_get,
            Some(cb_sr_onslotchange_set),
            None,
        );
        if let Some(sels_wm) = new_weak_map(scope, global) {
            let wm_slot = alloc_patch_slot(scope, global, sels_wm.into());
            svg_dmth(
                scope,
                srp,
                "getSelection",
                0,
                cb_sr_get_selection,
                Some(wm_slot),
            );
        }
        svg_dmth(
            scope,
            srp,
            "elementFromPoint",
            2,
            cb_sr_from_point,
            Some(i0.into()),
        );
        svg_dmth(
            scope,
            srp,
            "elementsFromPoint",
            2,
            cb_sr_from_point,
            Some(i1.into()),
        );
        set_prop(scope, global, "ShadowRoot", sr_ctor.into());
    }

    // XMLDocument extends Document & MathMLElement extends Element
    if get_prop(scope, global, "XMLDocument")
        .filter(|v| !v.is_undefined())
        .is_none()
    {
        let xd_ns = v8_str(scope, "XMLDocument");
        let xdslot = alloc_patch_slot(scope, global, xd_ns.into());
        if let Some((xd_ctor, _)) = build_elem_sub_ctor(
            scope,
            global,
            "XMLDocument",
            doc_ctor,
            cb_dom_nid_ctor,
            Some(xdslot),
        ) {
            set_prop(scope, global, "XMLDocument", xd_ctor.into());
        }
    }
    if let Some((mm_ctor, _)) = build_elem_sub_ctor(
        scope,
        global,
        "MathMLElement",
        el_ctor,
        cb_mathml_ctor,
        None,
    ) {
        set_prop(scope, global, "MathMLElement", mm_ctor.into());
    }

    // ParentNode mixin: share Element.prototype.{append, prepend, replaceChildren}
    for target_p in [dp, fp] {
        for m in ["append", "prepend", "replaceChildren"] {
            if let Some(fv) = get_prop(scope, ep, m) {
                let mut d = PropertyDescriptor::new_from_value_writable(fv, true);
                d.set_enumerable(true);
                d.set_configurable(true);
                let mk: Local<Name> = v8_str(scope, m).into();
                let _ = target_p.define_property(scope, mk, &d);
            }
        }
    }

    // Node.prototype.__proto__ = EventTarget.prototype
    if let (Some((_, np)), Some((_, etp))) = (
        svg_proto(scope, global, "Node"),
        svg_proto(scope, global, "EventTarget"),
    ) {
        let _ = np.set_prototype(scope, etp.into());
    }

    // Drain `__diting_dom_deferred`
    if let Some(q) = get_prop(scope, global, "__diting_dom_deferred")
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        let u = v8::undefined(scope);
        for i in 0..q.length() {
            if let Some(f) = q
                .get_index(scope, i)
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                let _ = f.call(scope, u.into(), &[]);
            }
        }
    }
}
