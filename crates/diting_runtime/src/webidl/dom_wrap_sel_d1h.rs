//! Phase D1h: DOM wrapper birth/identity machinery and input text-selection / date sanitization.
//!
//! Replaces:
//! - `domwrap.js`
//! - `input_selection.js`

use v8::{self, FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::dom_shims_d1c::install_hidden_val;
use super::finalize_window::{make_native_fn, wm_get, RawCb};
use super::tail_chrome157::make_ctor;
use super::tail_dom_canvas::{alloc_patch_slot, define_accessor, new_wm};

pub(super) fn mk_fn<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    cb: RawCb,
    name: &str,
    len: i32,
    data: Local<'s, v8::Value>,
) -> Local<'s, v8::Function> {
    make_native_fn(scope, cb, name, len, Some(data)).unwrap()
}

pub(super) fn mk_ctor<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    cb: RawCb,
    name: &str,
    len: i32,
    data: Local<'s, v8::Value>,
) -> Local<'s, v8::Function> {
    make_ctor(scope, cb, name, len, Some(data)).unwrap()
}

pub(super) fn def_acc_data<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    proto: Local<'_, v8::Object>,
    name: &str,
    getter: RawCb,
    setter: Option<RawCb>,
    data: Option<Local<'s, v8::Value>>,
) {
    let gn = format!("get {name}");
    let g = make_native_fn(scope, getter, &gn, 0, data);
    let s = setter.and_then(|cb| {
        let sn = format!("set {name}");
        make_native_fn(scope, cb, &sn, 1, data)
    });
    let k: Local<v8::Name> = v8_str(scope, name).into();
    define_accessor(scope, proto, k, g, s);
}

pub(crate) fn dom_wrap_sel_d1h_external_refs() -> [RawCb; 9] {
    [
        cb_element_class_for,
        cb_wrap,
        cb_wrap_el,
        cb_doc_get,
        cb_doc_set,
        cb_ns_mirror_selection,
        cb_ns_is_text_entry,
        cb_ns_sanitize_date_value,
        cb_date_draft_base,
    ]
}

// ============================================================================
// 1. domwrap.js
// ============================================================================

use super::v8_util::read_slot_obj;

fn element_class_for_impl<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    state: Local<'_, v8::Object>,
    nid: Local<'s, v8::Value>,
) -> Local<'s, v8::Value> {
    let ops = get_prop(scope, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let tag_val = ops.and_then(|o| call_method(scope, o, "op_raw_tag_name", &[nid]));
    let ns_s = ops
        .and_then(|o| call_method(scope, o, "op_namespace_uri", &[nid]))
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let dom_native = get_prop(scope, global, "__diting_domNative")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let elem_fallback =
        get_prop(scope, global, "Element").unwrap_or_else(|| v8::undefined(scope).into());
    let html_elem_fallback = dom_native
        .and_then(|dn| get_prop(scope, dn, "HTMLElement"))
        .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
        .unwrap_or(elem_fallback);

    if ns_s == "http://www.w3.org/2000/svg" {
        if let Some(tv) = tag_val.filter(|v| v.is_string()) {
            let raw = tv.to_rust_string_lossy(scope);
            let ln = raw.split_once(':').map(|(_, r)| r).unwrap_or(&raw);
            let lnv = v8_str(scope, ln);
            if let Some(svg_map) =
                get_prop(scope, state, "svgTags").and_then(|v| Local::<v8::Map>::try_from(v).ok())
            {
                if let Some(c) = svg_map
                    .get(scope, lnv.into())
                    .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
                {
                    return c;
                }
            }
        }
        return dom_native
            .and_then(|dn| get_prop(scope, dn, "SVGElement"))
            .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
            .unwrap_or(elem_fallback);
    }
    if ns_s == "http://www.w3.org/1998/Math/MathML" {
        if let Some(mfn) = get_prop(scope, global, "__diting_mathElementClass")
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            if let Some(res) = mfn.call(scope, global.into(), &[]) {
                return res;
            }
        }
        return elem_fallback;
    }
    if ns_s != "http://www.w3.org/1999/xhtml" {
        return elem_fallback;
    }

    if let Some(tv) = tag_val.filter(|v| v.is_string()) {
        let raw = tv.to_rust_string_lossy(scope);
        let ln = raw.split_once(':').map(|(_, r)| r).unwrap_or(&raw);
        if ln == "form" {
            if let Some(hf) = dom_native
                .and_then(|dn| get_prop(scope, dn, "HTMLFormElement"))
                .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
            {
                return hf;
            }
        }
        let lnv = v8_str(scope, ln);
        if let Some(html_map) =
            get_prop(scope, state, "htmlTags").and_then(|v| Local::<v8::Map>::try_from(v).ok())
        {
            if let Some(c) = html_map
                .get(scope, lnv.into())
                .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
            {
                return c;
            }
        }
    }
    html_elem_fallback
}

fn is_invalid_nid(scope: &mut v8::PinScope<'_, '_>, v: Local<'_, v8::Value>) -> bool {
    if v.is_null_or_undefined() {
        return true;
    }
    match v.number_value(scope) {
        Some(n) => n.is_nan() || n < 0.0,
        None => true,
    }
}

fn maybe_attach_mathml_a_rellist(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    nid: Local<'_, v8::Value>,
) {
    let Some(ops) =
        get_prop(scope, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let ns_s = call_method(scope, ops, "op_namespace_uri", &[nid])
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if ns_s != "http://www.w3.org/1998/Math/MathML" {
        return;
    }
    let tag_s = call_method(scope, ops, "op_raw_tag_name", &[nid])
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let ln = tag_s.split_once(':').map(|(_, r)| r).unwrap_or(&tag_s);
    if ln == "a" {
        super::svg_values_d1q::svg_dacc(
            scope,
            el,
            "relList",
            super::htmlelem_svg_canvas_d2::cb_svg_a_rellist_get,
            None,
            None,
        );
    }
}

fn maybe_proxy_form<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    ctor: Local<'s, v8::Value>,
    el: Local<'s, v8::Object>,
) -> Local<'s, v8::Value> {
    let is_form = get_prop(scope, global, "__diting_domNative")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|dn| get_prop(scope, dn, "HTMLFormElement"))
        .map(|hf| hf.strict_equals(ctor))
        .unwrap_or(false);
    if is_form {
        if let Some(handler) = get_prop(scope, global, "_formNamedProxy")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if let Some(p) = super::dispatch::new_platform_proxy(scope, el, handler) {
                return p.into();
            }
        }
    }
    let is_select = get_prop(scope, global, "HTMLSelectElement")
        .map(|hs| hs.strict_equals(ctor))
        .unwrap_or(false);
    if is_select {
        if let Some(handler) = get_prop(scope, global, "_selectIndexedProxy")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if let Some(p) = super::dispatch::new_platform_proxy(scope, el, handler) {
                return p.into();
            }
        }
    }
    el.into()
}

fn wrap_impl<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    state: Local<'_, v8::Object>,
    nid: Local<'s, v8::Value>,
) -> Local<'s, v8::Value> {
    if is_invalid_nid(scope, nid) {
        return v8::null(scope).into();
    }
    if let Some(hit) = call_global(scope, global, "_cacheLive", &[nid]) {
        if !hit.is_null_or_undefined() && hit.boolean_value(scope) {
            return hit;
        }
    }
    let ops = get_prop(scope, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let t = ops
        .and_then(|o| call_method(scope, o, "op_node_type", &[nid]))
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let node_val: Option<Local<'s, v8::Value>> = match t {
        1 => {
            let mint = get_prop(scope, global, "__diting_ctorMint")
                .unwrap_or_else(|| v8::undefined(scope).into());
            let ctor_v = element_class_for_impl(scope, global, state, nid);
            if let Ok(ctor) = Local::<v8::Function>::try_from(ctor_v) {
                ctor.new_instance(scope, &[mint, nid]).map(|el| {
                    maybe_attach_mathml_a_rellist(scope, global, el, nid);
                    maybe_proxy_form(scope, global, ctor_v, el)
                })
            } else {
                None
            }
        }
        3 => {
            let mint = get_prop(scope, global, "__diting_ctorMint")
                .unwrap_or_else(|| v8::undefined(scope).into());
            let is_cdata = get_prop(scope, global, "__diting_cdataNids")
                .and_then(|v| Local::<v8::Set>::try_from(v).ok())
                .and_then(|s| s.has(scope, nid))
                .unwrap_or(false);
            if is_cdata {
                intrinsic_dom_ctor(scope, global, 1, "CDATASection")
                    .and_then(|c| c.new_instance(scope, &[mint, nid]))
                    .map(Into::into)
            } else {
                intrinsic_dom_ctor(scope, global, 4, "Text")
                    .and_then(|c| c.new_instance(scope, &[mint, nid]))
                    .map(Into::into)
            }
        }
        8 => {
            let mint = get_prop(scope, global, "__diting_ctorMint")
                .unwrap_or_else(|| v8::undefined(scope).into());
            intrinsic_dom_ctor(scope, global, 0, "Comment")
                .and_then(|c| c.new_instance(scope, &[mint, nid]))
                .map(Into::into)
        }
        9 => {
            let mint = get_prop(scope, global, "__diting_ctorMint")
                .unwrap_or_else(|| v8::undefined(scope).into());
            intrinsic_dom_ctor(scope, global, 5, "HTMLDocument")
                .and_then(|c| c.new_instance(scope, &[mint, nid]))
                .map(Into::into)
        }
        7 => {
            let mint = get_prop(scope, global, "__diting_ctorMint")
                .unwrap_or_else(|| v8::undefined(scope).into());
            let nm = ops
                .and_then(|o| call_method(scope, o, "op_node_name", &[nid]))
                .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
                .unwrap_or_else(|| v8_str(scope, "").into());
            intrinsic_dom_ctor(scope, global, 2, "ProcessingInstruction")
                .and_then(|c| c.new_instance(scope, &[mint, nid, nm]))
                .map(Into::into)
        }
        11 => {
            let host_s = ops
                .and_then(|o| {
                    let cmd = v8_str(scope, "shadow_host_of");
                    let ns = nid.to_string(scope).unwrap_or_else(|| v8_str(scope, "-1"));
                    let emp = v8_str(scope, "");
                    call_method(scope, o, "op_dom", &[cmd.into(), ns.into(), emp.into()])
                })
                .and_then(|v| v.to_string(scope))
                .map(|s| s.to_rust_string_lossy(scope))
                .unwrap_or_else(|| "-1".to_string());
            if let Some(host_nid) = host_s.parse::<i32>().ok().filter(|&n| n >= 0) {
                let host_v = v8::Integer::new(scope, host_nid);
                let host_obj = wrap_impl(scope, global, state, host_v.into());
                let info_s = ops
                    .and_then(|o| {
                        let cmd = v8_str(scope, "shadow_root_of");
                        let hs = v8_str(scope, &host_nid.to_string());
                        let emp = v8_str(scope, "");
                        call_method(scope, o, "op_dom", &[cmd.into(), hs.into(), emp.into()])
                    })
                    .and_then(|v| v.to_string(scope))
                    .map(|s| s.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                let mut fields = info_s.split('|');
                let _ = fields.next();
                let mode_str = fields.next().unwrap_or("open");
                let del_f = fields.next() == Some("1");
                let clon = fields.next() == Some("1");
                let ser = fields.next() == Some("1");
                let slot_a = fields.next().unwrap_or("named");
                let sr_ctor = get_prop(
                    scope,
                    global,
                    super::domcore_elem_query_d2::SR_CTOR_SLOT_KEY,
                )
                .and_then(|sv| super::finalize_window::read_patch_slot(scope, sv))
                .or_else(|| get_prop(scope, global, "ShadowRoot"))
                .and_then(|v| Local::<v8::Function>::try_from(v).ok());
                sr_ctor.and_then(|ctor| {
                    let opts = v8::Object::new(scope);
                    let mv = v8_str(scope, mode_str);
                    let sv = v8_str(scope, slot_a);
                    let df = v8::Boolean::new(scope, del_f);
                    let cl = v8::Boolean::new(scope, clon);
                    let sr = v8::Boolean::new(scope, ser);
                    set_prop(scope, opts, "mode", mv.into());
                    set_prop(scope, opts, "slotAssignment", sv.into());
                    set_prop(scope, opts, "delegatesFocus", df.into());
                    set_prop(scope, opts, "clonable", cl.into());
                    set_prop(scope, opts, "serializable", sr.into());
                    let sr_obj = ctor.new_instance(scope, &[nid, host_obj, opts.into()])?;
                    if let Ok(ho) = Local::<v8::Object>::try_from(host_obj) {
                        super::htmlelem_core_d2::def_own_hidden(
                            scope,
                            ho,
                            "_shadowRoot",
                            sr_obj.into(),
                        );
                    }
                    Some(sr_obj.into())
                })
            } else {
                let mint = get_prop(scope, global, "__diting_ctorMint")
                    .unwrap_or_else(|| v8::undefined(scope).into());
                intrinsic_dom_ctor(scope, global, 3, "DocumentFragment")
                    .and_then(|c| c.new_instance(scope, &[mint, nid]))
                    .map(Into::into)
            }
        }
        10 => {
            let info_s = ops
                .and_then(|o| call_method(scope, o, "op_doctype_info", &[nid]))
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let mut parts = info_s.splitn(3, '\x1f');
            let nm = v8_str(scope, parts.next().unwrap_or(""));
            let pub_s = v8_str(scope, parts.next().unwrap_or(""));
            let sys_s = v8_str(scope, parts.next().unwrap_or(""));
            get_prop(scope, global, "__diting_dtCtorSlot")
                .and_then(|sv| super::finalize_window::read_patch_slot(scope, sv))
                .or_else(|| get_prop(scope, global, "DocumentType"))
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                .and_then(|c| c.new_instance(scope, &[nid, nm.into(), pub_s.into(), sys_s.into()]))
                .map(Into::into)
        }
        _ => {
            let mint = get_prop(scope, global, "__diting_ctorMint")
                .unwrap_or_else(|| v8::undefined(scope).into());
            intrinsic_dom_ctor(scope, global, 6, "Node")
                .and_then(|c| c.new_instance(scope, &[mint, nid]))
                .map(Into::into)
        }
    };
    let n = match node_val {
        Some(v) => v,
        None => return v8::undefined(scope).into(),
    };
    call_global(scope, global, "_wrapBirth", &[nid, n]).unwrap_or(n)
}

pub(super) fn intrinsic_dom_ctor<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    leaf_idx: u32,
    fallback_name: &str,
) -> Option<Local<'s, v8::Function>> {
    get_prop(scope, global, "__diting_domLeafCtors")
        .and_then(|sv| super::finalize_window::read_patch_slot(scope, sv))
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        .and_then(|a| a.get_index(scope, leaf_idx))
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        .or_else(|| {
            get_prop(scope, global, fallback_name)
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        })
}

unsafe extern "C" fn cb_element_class_for(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(state) = read_slot_obj(scope, global, slot) else {
        return;
    };
    let res = element_class_for_impl(scope, global, state, args.get(0));
    ReturnValue::from_function_callback_info(info).set(res);
}

unsafe extern "C" fn cb_wrap(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(state) = read_slot_obj(scope, global, slot) else {
        return;
    };
    let res = wrap_impl(scope, global, state, args.get(0));
    ReturnValue::from_function_callback_info(info).set(res);
}

unsafe extern "C" fn cb_wrap_el(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(state) = read_slot_obj(scope, global, slot) else {
        return;
    };
    let nid = args.get(0);
    if is_invalid_nid(scope, nid) {
        ReturnValue::from_function_callback_info(info).set(v8::null(scope).into());
        return;
    }
    // Fast path for brand-new HTML elements (`document.createElement`): the
    // caller passes the already-lowercased HTML tag name as arg 1, skipping
    // `_cacheLive` (guaranteed miss) and `op_tag_name` (redundant bridge hop).
    let (ctor_v, maybe_form) = if args.length() >= 2 && args.get(1).is_string() {
        let lower_v = args.get(1);
        let lower_s = lower_v.to_rust_string_lossy(scope);
        let c = if lower_s == "form" {
            get_prop(scope, global, "__diting_domNative")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|dn| get_prop(scope, dn, "HTMLFormElement"))
                .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
        } else {
            get_prop(scope, state, "htmlTags")
                .and_then(|v| Local::<v8::Map>::try_from(v).ok())
                .and_then(|m| m.get(scope, lower_v))
                .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
        }
        .unwrap_or_else(|| {
            if lower_s.bytes().any(|b| b.is_ascii_uppercase()) {
                if let Some(unk) = get_prop(scope, global, "HTMLUnknownElement")
                    .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
                {
                    return unk;
                }
            }
            get_prop(scope, global, "__diting_domNative")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|dn| get_prop(scope, dn, "HTMLElement"))
                .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
                .or_else(|| get_prop(scope, global, "Element"))
                .unwrap_or_else(|| v8::undefined(scope).into())
        });
        (c, lower_s == "form" || lower_s == "select")
    } else {
        if let Some(hit) = call_global(scope, global, "_cacheLive", &[nid]) {
            if !hit.is_null_or_undefined() && hit.boolean_value(scope) {
                ReturnValue::from_function_callback_info(info).set(hit);
                return;
            }
        }
        (element_class_for_impl(scope, global, state, nid), true)
    };
    let Ok(ctor) = Local::<v8::Function>::try_from(ctor_v) else {
        return;
    };
    let mint =
        get_prop(scope, global, "__diting_ctorMint").unwrap_or_else(|| v8::undefined(scope).into());
    let Some(el) = ctor.new_instance(scope, &[mint, nid]) else {
        return;
    };
    if maybe_form {
        maybe_attach_mathml_a_rellist(scope, global, el, nid);
    }
    let n = if maybe_form {
        maybe_proxy_form(scope, global, ctor_v, el)
    } else {
        el.into()
    };
    let res = call_global(scope, global, "_wrapBirth", &[nid, n]).unwrap_or(n);
    ReturnValue::from_function_callback_info(info).set(res);
}

unsafe extern "C" fn cb_doc_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(state) = read_slot_obj(scope, global, slot) else {
        ReturnValue::from_function_callback_info(info).set(v8::null(scope).into());
        return;
    };
    if let Some(doc) = get_prop(scope, state, "doc") {
        if !doc.is_null_or_undefined() && doc.boolean_value(scope) {
            ReturnValue::from_function_callback_info(info).set(doc);
            return;
        }
    }
    let doc_res: Option<Local<v8::Value>> = {
        v8::tc_scope!(let tc, scope);
        let cmd = v8_str(tc, "document_node_id");
        let raw = call_global(tc, global, "_dom", &[cmd.into()]);
        if tc.has_caught() {
            tc.reset();
            None
        } else {
            let nid = raw.and_then(|v| v.number_value(tc)).unwrap_or(f64::NAN);
            if nid.is_nan() || nid < 0.0 {
                None
            } else {
                let nid_v = v8::Number::new(tc, nid);
                let doc_v = wrap_impl(tc, global, state, nid_v.into());
                if tc.has_caught() {
                    tc.reset();
                    None
                } else {
                    set_prop(tc, state, "doc", doc_v);
                    if let Ok(doc_obj) = Local::<v8::Object>::try_from(doc_v) {
                        // [LegacyUnforgeable] own location accessor
                        let loc_k = v8_str(tc, "location");
                        let has_own = doc_obj.has_own_property(tc, loc_k.into()).unwrap_or(false);
                        if !has_own {
                            let ld = get_prop(tc, global, "__diting_docLocDesc")
                                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                                .or_else(|| {
                                    let obj_ctor = get_prop(tc, global, "Object")
                                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
                                    let doc_proto = get_prop(tc, global, "Document")
                                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                                        .and_then(|d| get_prop(tc, d, "prototype"))?;
                                    call_method(
                                        tc,
                                        obj_ctor,
                                        "getOwnPropertyDescriptor",
                                        &[doc_proto, loc_k.into()],
                                    )
                                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                                });
                            if let Some(desc_obj) = ld {
                                if let Some(obj_ctor) = get_prop(tc, global, "Object")
                                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                                {
                                    let def = v8::Object::new(tc);
                                    if let Some(g) = get_prop(tc, desc_obj, "get") {
                                        set_prop(tc, def, "get", g);
                                    }
                                    if let Some(s) = get_prop(tc, desc_obj, "set") {
                                        set_prop(tc, def, "set", s);
                                    }
                                    let tr = v8::Boolean::new(tc, true);
                                    let fl = v8::Boolean::new(tc, false);
                                    set_prop(tc, def, "enumerable", tr.into());
                                    set_prop(tc, def, "configurable", fl.into());
                                    let _ = call_method(
                                        tc,
                                        obj_ctor,
                                        "defineProperty",
                                        &[doc_obj.into(), loc_k.into(), def.into()],
                                    );
                                }
                            }
                            if tc.has_caught() {
                                tc.reset();
                            }
                        }
                    }
                    let _ = call_global(tc, global, "_namedBoot", &[]);
                    if tc.has_caught() {
                        tc.reset();
                    }
                    Some(doc_v)
                }
            }
        }
    };
    let out = doc_res.unwrap_or_else(|| v8::null(scope).into());
    ReturnValue::from_function_callback_info(info).set(out);
}

unsafe extern "C" fn cb_doc_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    if let Some(state) = read_slot_obj(scope, global, slot) {
        set_prop(scope, state, "doc", args.get(0));
    }
}

pub fn install_domwrap(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let cache = v8::Map::new(scope);
    let html_tags = v8::Map::new(scope);
    let svg_tags = v8::Map::new(scope);

    let state = v8::Object::new(scope);
    set_prop(scope, state, "htmlTags", html_tags.into());
    set_prop(scope, state, "svgTags", svg_tags.into());
    let null_v = v8::null(scope);
    set_prop(scope, state, "doc", null_v.into());
    let slot = alloc_patch_slot(scope, global, state.into());
    let slot_v: Local<v8::Value> = v8::Integer::new(scope, slot).into();

    // _cacheRef (writable: false, enumerable: false, configurable: true)
    let cr_k = v8_str(scope, "_cacheRef");
    let mut cr_desc = v8::PropertyDescriptor::new_from_value_writable(cache.into(), false);
    cr_desc.set_enumerable(false);
    cr_desc.set_configurable(true);
    let _ = global.define_property(scope, cr_k.into(), &cr_desc);

    // __diting_htmlTagMap & __diting_svgTagMap (writable: true, enumerable: false, configurable: true)
    for (name, val) in [
        ("__diting_htmlTagMap", Local::<v8::Value>::from(html_tags)),
        ("__diting_svgTagMap", Local::<v8::Value>::from(svg_tags)),
    ] {
        let k = v8_str(scope, name);
        let mut d = v8::PropertyDescriptor::new_from_value_writable(val, true);
        d.set_enumerable(false);
        d.set_configurable(true);
        let _ = global.define_property(scope, k.into(), &d);
    }

    let f_class = mk_fn(scope, cb_element_class_for, "_elementClassFor", 1, slot_v);
    let f_wrap = mk_fn(scope, cb_wrap, "_wrap", 1, slot_v);
    let f_wrap_el = mk_fn(scope, cb_wrap_el, "_wrapEl", 1, slot_v);

    set_prop(scope, global, "_wrap", f_wrap.into());
    install_hidden_val(scope, global, "_cache", cache.into());
    install_hidden_val(scope, global, "_elementClassFor", f_class.into());
    install_hidden_val(scope, global, "_tagInterfaces", html_tags.into());
    install_hidden_val(scope, global, "_wrap", f_wrap.into());
    install_hidden_val(scope, global, "_wrapEl", f_wrap_el.into());

    // Lazy `document` accessor on globalThis (enumerable: true, configurable: true)
    let doc_get = mk_fn(scope, cb_doc_get, "get document", 0, slot_v);
    let doc_set = mk_fn(scope, cb_doc_set, "set document", 1, slot_v);
    let doc_k = v8_str(scope, "document");
    let mut doc_desc = v8::PropertyDescriptor::new_from_get_set(doc_get.into(), doc_set.into());
    doc_desc.set_enumerable(true);
    doc_desc.set_configurable(true);
    let _ = global.define_property(scope, doc_k.into(), &doc_desc);
}

// ============================================================================
// 2. input_selection.js
// ============================================================================

fn days_in_month(y: i32, m: i32) -> i32 {
    let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if leap {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

fn iso_weeks_in_year(y: i32) -> i32 {
    let p =
        |yy: i32| (yy + yy.div_euclid(4) - yy.div_euclid(100) + yy.div_euclid(400)).rem_euclid(7);
    if p(y) == 4 || p(y - 1) == 3 {
        53
    } else {
        52
    }
}

fn norm_time(h: &str, m: &str, s: Option<&str>, frac: Option<&str>) -> String {
    if let Some(sec) = s {
        let sn: u32 = sec.parse().unwrap_or(0);
        if sn > 0 || frac.is_some() {
            return format!("{h}:{m}:{sec}{}", frac.unwrap_or(""));
        }
    }
    format!("{h}:{m}")
}

fn parse_digits(s: &str, len: usize) -> Option<i32> {
    if s.len() != len || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse::<i32>().ok()
}

fn parse_time_part(s: &str) -> Option<String> {
    if !s.is_ascii() {
        return None;
    }
    let b = s.as_bytes();
    if b.len() < 5 || b[2] != b':' {
        return None;
    }
    let hh = &s[0..2];
    let mm = &s[3..5];
    let h = parse_digits(hh, 2)?;
    let m = parse_digits(mm, 2)?;
    if h > 23 || m > 59 {
        return None;
    }
    if b.len() == 5 {
        return Some(norm_time(hh, mm, None, None));
    }
    if b.len() < 8 || b[5] != b':' {
        return None;
    }
    let ss = &s[6..8];
    let sec = parse_digits(ss, 2)?;
    if sec > 59 {
        return None;
    }
    if b.len() == 8 {
        return Some(norm_time(hh, mm, Some(ss), None));
    }
    if b[8] != b'.' || b.len() == 9 || b.len() > 12 || !b[9..].iter().all(|c| c.is_ascii_digit()) {
        return None;
    }
    Some(norm_time(hh, mm, Some(ss), Some(&s[8..])))
}

fn parse_year_digits(s: &str) -> Option<i32> {
    if !(4..=6).contains(&s.len()) || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let y = s.parse::<i32>().ok()?;
    (1..=275_760).contains(&y).then_some(y)
}

fn sanitize_date_str(ty: &str, raw: &str) -> String {
    if matches!(ty, "date" | "month" | "week" | "time" | "datetime-local") && !raw.is_ascii() {
        return String::new();
    }
    match ty {
        "date" => {
            let mut it = raw.split('-');
            let (Some(ys), Some(ms), Some(ds), None) = (it.next(), it.next(), it.next(), it.next())
            else {
                return String::new();
            };
            let (Some(y), Some(mo), Some(d)) = (
                parse_year_digits(ys),
                parse_digits(ms, 2),
                parse_digits(ds, 2),
            ) else {
                return String::new();
            };
            if (1..=12).contains(&mo) && d >= 1 && d <= days_in_month(y, mo) {
                raw.to_string()
            } else {
                String::new()
            }
        }
        "month" => {
            let mut it = raw.split('-');
            let (Some(ys), Some(ms), None) = (it.next(), it.next(), it.next()) else {
                return String::new();
            };
            let (Some(_), Some(mo)) = (parse_year_digits(ys), parse_digits(ms, 2)) else {
                return String::new();
            };
            if (1..=12).contains(&mo) {
                raw.to_string()
            } else {
                String::new()
            }
        }
        "week" => {
            let Some((ys, ws)) = raw.split_once("-W") else {
                return String::new();
            };
            let (Some(y), Some(w)) = (parse_year_digits(ys), parse_digits(ws, 2)) else {
                return String::new();
            };
            if w >= 1 && w <= iso_weeks_in_year(y) {
                raw.to_string()
            } else {
                String::new()
            }
        }
        "time" => parse_time_part(raw).unwrap_or_default(),
        "datetime-local" => {
            let Some((date_part, time_part)) = raw.split_once('T').or_else(|| raw.split_once(' '))
            else {
                return String::new();
            };
            if sanitize_date_str("date", date_part).is_empty() {
                return String::new();
            }
            match parse_time_part(time_part) {
                Some(t) => format!("{date_part}T{t}"),
                None => String::new(),
            }
        }
        _ => raw.to_string(),
    }
}

unsafe extern "C" fn cb_ns_mirror_selection(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(state) = read_slot_obj(scope, global, slot) else {
        return;
    };
    let Ok(el) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    v8::tc_scope!(let tc, scope);
    let Some(nid) = get_prop(tc, el, "_nid").filter(|v| !v.is_undefined()) else {
        return;
    };
    let s = get_prop(tc, state, "start")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|wm| wm_get(tc, wm, el.into()))
        .filter(|v| !v.is_null_or_undefined())
        .map(|v| v.to_rust_string_lossy(tc))
        .unwrap_or_else(|| "0".to_string());
    let e = get_prop(tc, state, "end")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|wm| wm_get(tc, wm, el.into()))
        .filter(|v| !v.is_null_or_undefined())
        .map(|v| v.to_rust_string_lossy(tc))
        .unwrap_or_else(|| "0".to_string());
    let cmd = v8_str(tc, "set_selection");
    let val = v8_str(tc, &format!("{s},{e}"));
    let _ = call_global(tc, global, "_domRaw", &[cmd.into(), nid, val.into()]);
    if tc.has_caught() {
        tc.reset();
    }
}

unsafe extern "C" fn cb_ns_is_text_entry(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(el) = Local::<v8::Object>::try_from(args.get(0)) else {
        ReturnValue::from_function_callback_info(info).set(v8::Boolean::new(scope, false).into());
        return;
    };
    let ln = get_prop(scope, el, "localName")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let res = if ln == "textarea" {
        true
    } else if ln != "input" {
        false
    } else {
        let tk = v8_str(scope, "type");
        let raw_ty = call_method(scope, el, "getAttribute", &[tk.into()])
            .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
            .map(|v| v.to_rust_string_lossy(scope).to_ascii_lowercase())
            .unwrap_or_else(|| "text".to_string());
        let known = matches!(
            raw_ty.as_str(),
            "hidden"
                | "text"
                | "search"
                | "tel"
                | "url"
                | "email"
                | "password"
                | "date"
                | "month"
                | "week"
                | "time"
                | "datetime-local"
                | "number"
                | "range"
                | "color"
                | "checkbox"
                | "radio"
                | "file"
                | "submit"
                | "image"
                | "reset"
                | "button"
        );
        let eff_ty = if known { raw_ty.as_str() } else { "text" };
        matches!(eff_ty, "text" | "search" | "url" | "tel" | "password")
    };
    ReturnValue::from_function_callback_info(info).set(v8::Boolean::new(scope, res).into());
}

unsafe extern "C" fn cb_ns_sanitize_date_value(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let ty = args.get(0).to_rust_string_lossy(scope);
    let raw = args.get(1).to_rust_string_lossy(scope);
    let out = sanitize_date_str(&ty, &raw);
    let v = v8_str(scope, &out);
    ReturnValue::from_function_callback_info(info).set(v.into());
}

unsafe extern "C" fn cb_date_draft_base(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let el = args.get(0);
    let fallback = args.get(1);
    let out = read_slot_obj(scope, global, slot)
        .and_then(|wm| {
            let has = call_method(scope, wm, "has", &[el])
                .map(|v| v.boolean_value(scope))
                .unwrap_or(false);
            if has {
                wm_get(scope, wm, el)
            } else {
                None
            }
        })
        .unwrap_or(fallback);
    ReturnValue::from_function_callback_info(info).set(out);
}

pub fn install_input_selection(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(wm_start) = new_wm(scope, global) else {
        return;
    };
    let Some(wm_end) = new_wm(scope, global) else {
        return;
    };
    let Some(wm_dir) = new_wm(scope, global) else {
        return;
    };
    let Some(wm_draft) = new_wm(scope, global) else {
        return;
    };

    let state = v8::Object::new(scope);
    set_prop(scope, state, "start", wm_start.into());
    set_prop(scope, state, "end", wm_end.into());
    let state_slot = alloc_patch_slot(scope, global, state.into());
    let state_v: Local<v8::Value> = v8::Integer::new(scope, state_slot).into();
    let draft_slot = alloc_patch_slot(scope, global, wm_draft.into());
    let draft_v: Local<v8::Value> = v8::Integer::new(scope, draft_slot).into();
    let undef: Local<v8::Value> = v8::undefined(scope).into();

    let types_arr = v8::Array::new(scope, 5);
    for (i, t) in ["date", "month", "week", "time", "datetime-local"]
        .iter()
        .enumerate()
    {
        let s = v8_str(scope, t);
        types_arr.set_index(scope, i as u32, s.into());
    }

    let f_mirror = mk_fn(
        scope,
        cb_ns_mirror_selection,
        "_ns_mirrorSelection",
        1,
        state_v,
    );
    let f_is_text = mk_fn(scope, cb_ns_is_text_entry, "_ns_isTextEntry", 1, undef);
    let f_sanitize = mk_fn(
        scope,
        cb_ns_sanitize_date_value,
        "_ns_sanitizeDateValue",
        2,
        undef,
    );
    let f_draft_base = mk_fn(
        scope,
        cb_date_draft_base,
        "__diting_dateDraftBase",
        2,
        draft_v,
    );

    set_prop(scope, global, "__diting_dateDraftBase", f_draft_base.into());
    install_hidden_val(scope, global, "_NS_DATE_VALUE_TYPES", types_arr.into());
    install_hidden_val(scope, global, "_ns_dateDraft", wm_draft.into());
    install_hidden_val(scope, global, "_ns_isTextEntry", f_is_text.into());
    install_hidden_val(scope, global, "_ns_mirrorSelection", f_mirror.into());
    install_hidden_val(scope, global, "_ns_sanitizeDateValue", f_sanitize.into());
    install_hidden_val(scope, global, "_ns_selectionDir", wm_dir.into());
    install_hidden_val(scope, global, "_ns_selectionEnd", wm_end.into());
    install_hidden_val(scope, global, "_ns_selectionStart", wm_start.into());
}
