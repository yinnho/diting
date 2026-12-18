//! Phase D2b: Native `Document` dynamic markup insertion (`write`, `writeln`,
//! `open`, `close`), `hasFocus`, `execCommand`, Storage Access API,
//! `importNode`/`adoptNode`, `elementFromPoint`/`elementsFromPoint`, and
//! `createAttribute`/`createAttributeNS`.

use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::crypto_keys_d1p::set_bool;
use super::domcore_node_d2::{dom_checked, nid_val, ops_obj, wrap_node};
use super::finalize_window::RawCb;
use super::htmlelem_core_d2::def_own_hidden;
use super::svg_values_d1q::{svg_dmth, svg_throw_dom};

pub(crate) fn domcore_doc_ops_external_refs() -> [RawCb; 13] {
    [
        cb_doc_write,
        cb_doc_writeln,
        cb_doc_open,
        cb_doc_close,
        cb_doc_has_focus,
        cb_doc_exec_command,
        cb_doc_storage_access,
        cb_doc_import_node,
        cb_doc_adopt_node,
        cb_doc_elem_from_point,
        cb_doc_elems_from_point,
        cb_doc_create_attr,
        cb_doc_create_attr_ns,
    ]
}

// ---------- write / writeln / open / close / execCommand / misc -------------

fn join_write_args(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    args: &FunctionCallbackArguments<'_>,
    sink_name: &str,
) -> Option<String> {
    let mut out = String::new();
    for i in 0..args.length() {
        let (s, _) = super::trusted_types_d2::get_trusted_type_compliant_string(
            scope,
            global,
            0,
            args.get(i),
            sink_name,
        )?;
        out.push_str(&s.to_rust_string_lossy(scope));
    }
    Some(out)
}

fn is_head_element(scope: &mut v8::PinScope<'_, '_>, el: Local<v8::Object>) -> bool {
    get_prop(scope, el, "tagName")
        .and_then(|v| v.to_string(scope))
        .is_some_and(|s| s.to_rust_string_lossy(scope).eq_ignore_ascii_case("HEAD"))
}

/// HTML5 §13.2.6.4.4 ("in head"): metadata elements, comments, and ASCII
/// whitespace stay inside `<head>`; any other element or non-whitespace text
/// closes `<head>` and enters `<body>`.
fn node_allowed_in_head(scope: &mut v8::PinScope<'_, '_>, node: Local<v8::Object>) -> bool {
    let ntype = get_prop(scope, node, "nodeType")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    match ntype {
        8 => true,
        3 => get_prop(scope, node, "textContent")
            .and_then(|v| v.to_string(scope))
            .is_some_and(|s| {
                s.to_rust_string_lossy(scope)
                    .bytes()
                    .all(|b| matches!(b, b' ' | b'\t' | b'\n' | b'\r' | b'\x0c'))
            }),
        1 => get_prop(scope, node, "tagName")
            .and_then(|v| v.to_string(scope))
            .is_some_and(|s| {
                matches!(
                    s.to_rust_string_lossy(scope).to_ascii_uppercase().as_str(),
                    "BASE"
                        | "BASEFONT"
                        | "BGSOUND"
                        | "LINK"
                        | "META"
                        | "NOFRAMES"
                        | "NOSCRIPT"
                        | "SCRIPT"
                        | "STYLE"
                        | "TEMPLATE"
                        | "TITLE"
                )
            }),
        _ => false,
    }
}

unsafe extern "C" fn cb_doc_write(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(html) = join_write_args(scope, global, &args, "Document write") else {
        return;
    };
    if html.is_empty() {
        return;
    }
    let this = args.this();
    let Some(body) =
        get_prop(scope, this, "body").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(ops) = ops_obj(scope, global) else {
        return;
    };
    let cur_script = call_method(scope, ops, "op_current_script_get", &[])
        .filter(|v| v.boolean_value(scope))
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    if cur_script == 0.0
        && !get_prop(scope, this, "_writeStreamOpen").is_some_and(|v| v.boolean_value(scope))
        && call_method(scope, this, "open", &[]).is_none()
    {
        return;
    }
    let cmd = v8_str(scope, "document_write");
    let emp = v8_str(scope, "");
    let hv = v8_str(scope, &html);
    let placements = call_global(
        scope,
        global,
        "_domParse",
        &[cmd.into(), emp.into(), hv.into()],
    )
    .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    .unwrap_or_else(|| v8::Array::new(scope, 0));

    let script_nid = call_method(scope, ops, "op_current_script_get", &[])
        .filter(|v| v.boolean_value(scope))
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    let mut after_opt: Option<Local<v8::Object>> = None;
    if script_nid != 0.0 {
        let same_scr = get_prop(scope, this, "_writeAnchorScript")
            .and_then(|v| v.number_value(scope))
            .is_some_and(|n| n == script_nid);
        let anchor_nid = if same_scr {
            get_prop(scope, this, "_writeAnchorNid")
                .filter(|v| v.boolean_value(scope))
                .and_then(|v| v.number_value(scope))
                .unwrap_or(script_nid)
        } else {
            script_nid
        };
        let anv = v8::Number::new(scope, anchor_nid);
        if let Ok(ao) = Local::<v8::Object>::try_from(wrap_node(scope, global, anv.into())) {
            if get_prop(scope, ao, "parentNode").is_some_and(|v| v.boolean_value(scope))
                && get_prop(scope, ao, "isConnected").is_some_and(|v| v.boolean_value(scope))
            {
                after_opt = Some(ao);
            }
        }
        if after_opt.is_none() && anchor_nid != script_nid {
            let snv = v8::Number::new(scope, script_nid);
            if let Ok(so) = Local::<v8::Object>::try_from(wrap_node(scope, global, snv.into())) {
                if get_prop(scope, so, "parentNode").is_some_and(|v| v.boolean_value(scope))
                    && get_prop(scope, so, "isConnected").is_some_and(|v| v.boolean_value(scope))
                {
                    after_opt = Some(so);
                }
            }
        }
    }

    for i in 0..placements.length() {
        let Some(pair) = placements
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        else {
            continue;
        };
        let p_nid = pair
            .get_index(scope, 0)
            .and_then(|v| v.number_value(scope))
            .unwrap_or(0.0);
        let n_nid = pair
            .get_index(scope, 1)
            .and_then(|v| v.number_value(scope))
            .unwrap_or(f64::NAN);
        let nnv = v8::Number::new(scope, n_nid);
        let node_v = wrap_node(scope, global, nnv.into());
        let Ok(node_o) = Local::<v8::Object>::try_from(node_v) else {
            continue;
        };
        if !node_v.boolean_value(scope) {
            continue;
        }
        if p_nid != 0.0 && !p_nid.is_nan() {
            let pnv = v8::Number::new(scope, p_nid);
            if let Ok(po) = Local::<v8::Object>::try_from(wrap_node(scope, global, pnv.into())) {
                if po.boolean_value(scope) {
                    let _ = call_method(scope, po, "appendChild", &[node_o.into()]);
                }
            }
            continue;
        }
        let mut inserted_after = false;
        if let Some(after) = after_opt {
            if let Some(ap) = get_prop(scope, after, "parentNode")
                .filter(|_| {
                    get_prop(scope, after, "isConnected").is_some_and(|v| v.boolean_value(scope))
                })
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                inserted_after = true;
                let body_nid = nid_val(scope, body).number_value(scope).unwrap_or(0.0);
                if is_head_element(scope, ap) && !node_allowed_in_head(scope, node_o) {
                    // HTML5 §13.2.6.4.4 / §13.2.6.4.6: non-metadata markup written by
                    // a `<script>` in `<head>` implicitly closes `<head>` and enters
                    // the start of `<body>` (in call order, ahead of body markup).
                    let head_body_ref = get_prop(scope, this, "_writeHeadBodyAnchorNid")
                        .filter(|v| v.boolean_value(scope))
                        .and_then(|v| v.number_value(scope))
                        .and_then(|nid| {
                            let nv = v8::Number::new(scope, nid);
                            Local::<v8::Object>::try_from(wrap_node(scope, global, nv.into())).ok()
                        })
                        .filter(|ha| {
                            get_prop(scope, *ha, "parentNode")
                                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                                .and_then(|p| nid_val(scope, p).number_value(scope))
                                .is_some_and(|pn| pn == body_nid && body_nid != 0.0)
                        });
                    let ref_node = match head_body_ref {
                        Some(ha) => get_prop(scope, ha, "nextSibling")
                            .unwrap_or_else(|| v8::null(scope).into()),
                        None => get_prop(scope, body, "firstChild")
                            .unwrap_or_else(|| v8::null(scope).into()),
                    };
                    let _ = call_method(scope, body, "insertBefore", &[node_o.into(), ref_node]);
                    let nn = nid_val(scope, node_o);
                    def_own_hidden(scope, this, "_writeHeadBodyAnchorNid", nn);
                    after_opt = Some(node_o);
                } else {
                    let ns = get_prop(scope, after, "nextSibling")
                        .unwrap_or_else(|| v8::null(scope).into());
                    let _ = call_method(scope, ap, "insertBefore", &[node_o.into(), ns]);
                    let after_nid = nid_val(scope, after).number_value(scope).unwrap_or(0.0);
                    let ap_nid = nid_val(scope, ap).number_value(scope).unwrap_or(0.0);
                    let head_anchor = get_prop(scope, this, "_writeHeadBodyAnchorNid")
                        .and_then(|v| v.number_value(scope))
                        .unwrap_or(0.0);
                    if head_anchor != 0.0
                        && after_nid == head_anchor
                        && ap_nid == body_nid
                        && body_nid != 0.0
                    {
                        let nn = nid_val(scope, node_o);
                        def_own_hidden(scope, this, "_writeHeadBodyAnchorNid", nn);
                    }
                    after_opt = Some(node_o);
                }
            }
        }
        if !inserted_after {
            let _ = call_method(scope, body, "appendChild", &[node_o.into()]);
            after_opt = Some(node_o);
        }
    }
    if script_nid != 0.0 {
        if let Some(after) = after_opt {
            let sv = v8::Number::new(scope, script_nid);
            def_own_hidden(scope, this, "_writeAnchorScript", sv.into());
            let an = nid_val(scope, after);
            def_own_hidden(scope, this, "_writeAnchorNid", an);
        }
    }
}

unsafe extern "C" fn cb_doc_writeln(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(mut html) = join_write_args(scope, global, &args, "Document writeln") else {
        return;
    };
    html.push('\n');
    let hv = v8_str(scope, &html);
    let _ = call_method(scope, args.this(), "write", &[hv.into()]);
}

unsafe extern "C" fn cb_doc_open(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let emp = v8_str(scope, "");
    let ik: Local<Name> = v8_str(scope, "innerHTML").into();
    for slot_name in ["documentElement", "head", "body"] {
        if let Some(el) =
            get_prop(scope, this, slot_name).and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            v8::tc_scope!(let tc, scope);
            if let Some(names) = call_method(tc, el, "getAttributeNames", &[])
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            {
                let len = names.length();
                for i in 0..len {
                    if let Some(name) = names.get_index(tc, i) {
                        let _ = call_method(tc, el, "removeAttribute", &[name]);
                    }
                }
            }
            if slot_name != "documentElement" {
                let _ = el.set(tc, ik.into(), emp.into());
            }
            if tc.has_caught() {
                tc.reset();
            }
        }
    }
    let global = scope.get_current_context().global(scope);
    if dom_checked(scope, global, "document_write_reset", emp.into(), None).is_none() {
        return;
    }
    let null_v: Local<v8::Value> = v8::null(scope).into();
    let fresh_fi = v8::Object::with_prototype_and_properties(scope, null_v, &[], &[]);
    let fik: Local<Name> = v8_str(scope, "_fileInputs").into();
    let _ = global.set(scope, fik.into(), fresh_fi.into());
    let z = v8::Integer::new(scope, 0);
    let bt = v8::Boolean::new(scope, true);
    def_own_hidden(scope, this, "_writeAnchorScript", z.into());
    def_own_hidden(scope, this, "_writeAnchorNid", z.into());
    def_own_hidden(scope, this, "_writeHeadBodyAnchorNid", z.into());
    def_own_hidden(scope, this, "_writeStreamOpen", bt.into());
    rv.set(this.into());
}

unsafe extern "C" fn cb_doc_close(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let bf = v8::Boolean::new(scope, false);
    def_own_hidden(scope, args.this(), "_writeStreamOpen", bf.into());
}

unsafe extern "C" fn cb_doc_has_focus(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    ReturnValue::<v8::Value>::from_function_callback_info(info).set_bool(true);
}

unsafe extern "C" fn cb_doc_exec_command(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if !super::finalize_ladders::check_min_args(scope, args.length(), 1, "Document", "execCommand")
    {
        return;
    }
    let cmd_arg = args.get(0);
    let cmd = if cmd_arg.boolean_value(scope) {
        let Some(s) = cmd_arg.to_string(scope) else {
            return;
        };
        s.to_rust_string_lossy(scope).to_ascii_lowercase()
    } else {
        String::new()
    };
    let val = args.get(2);
    let global = scope.get_current_context().global(scope);
    if cmd == "inserthtml" {
        if super::trusted_types_d2::get_trusted_type_compliant_string(
            scope,
            global,
            0,
            val,
            "Document execCommand",
        )
        .is_none()
        {
            return;
        }
        rv.set_bool(false);
        return;
    }
    if cmd != "inserttext" || val.is_null_or_undefined() {
        rv.set_bool(false);
        return;
    }
    let this = args.this();
    let Some(el) =
        get_prop(scope, this, "activeElement").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        rv.set_bool(false);
        return;
    };
    if !call_global(scope, global, "_ns_isTextEntry", &[el.into()])
        .is_some_and(|v| v.boolean_value(scope))
        || get_prop(scope, el, "disabled").is_some_and(|v| v.boolean_value(scope))
        || get_prop(scope, el, "readOnly").is_some_and(|v| v.boolean_value(scope))
    {
        rv.set_bool(false);
        return;
    }
    let Some(txt_js) = val.to_string(scope) else {
        return;
    };
    let txt_rust = txt_js.to_rust_string_lossy(scope);
    let Some(ie_ctor) =
        get_prop(scope, global, "InputEvent").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        rv.set_bool(false);
        return;
    };
    let it_s = v8_str(scope, "insertText");
    let bi_init = v8::Object::new(scope);
    set_prop(scope, bi_init, "inputType", it_s.into());
    set_prop(scope, bi_init, "data", txt_js.into());
    set_bool(scope, bi_init, "bubbles", true);
    set_bool(scope, bi_init, "cancelable", true);
    let bi_t = v8_str(scope, "beforeinput");
    if let Some(bi_raw) = ie_ctor.new_instance(scope, &[bi_t.into(), bi_init.into()]) {
        let bi = call_global(scope, global, "__diting_markTrusted", &[bi_raw.into()])
            .unwrap_or_else(|| bi_raw.into());
        if !call_method(scope, el, "dispatchEvent", &[bi]).is_some_and(|v| v.boolean_value(scope)) {
            rv.set_bool(true);
            return;
        }
    }
    let cur_js = get_prop(scope, el, "value")
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| v.to_string(scope))
        .unwrap_or_else(|| v8_str(scope, ""));
    let mut u16s = vec![0u16; cur_js.length()];
    cur_js.write_v2(scope, 0, &mut u16s, v8::WriteFlags::empty());
    let s_off = get_prop(scope, global, "_ns_selectionStart")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|m| call_method(scope, m, "get", &[el.into()]))
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| v.uint32_value(scope))
        .map(|u| (u as usize).min(u16s.len()))
        .unwrap_or(u16s.len());
    let e_off = get_prop(scope, global, "_ns_selectionEnd")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|m| call_method(scope, m, "get", &[el.into()]))
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| v.uint32_value(scope))
        .map(|u| (u as usize).clamp(s_off, u16s.len()))
        .unwrap_or(u16s.len());
    let new_val = format!(
        "{}{}{}",
        String::from_utf16_lossy(&u16s[..s_off]),
        txt_rust,
        String::from_utf16_lossy(&u16s[e_off..])
    );
    let nvv = v8_str(scope, &new_val);
    let vk: Local<Name> = v8_str(scope, "value").into();
    let _ = el.set(scope, vk.into(), nvv.into());
    let caret = v8::Integer::new_from_unsigned(scope, (s_off + txt_js.length()) as u32);
    let _ = call_method(
        scope,
        el,
        "setSelectionRange",
        &[caret.into(), caret.into()],
    );
    let in_init = v8::Object::new(scope);
    set_prop(scope, in_init, "inputType", it_s.into());
    set_prop(scope, in_init, "data", txt_js.into());
    set_bool(scope, in_init, "bubbles", true);
    let in_t = v8_str(scope, "input");
    if let Some(in_raw) = ie_ctor.new_instance(scope, &[in_t.into(), in_init.into()]) {
        let in_ev = call_global(scope, global, "__diting_markTrusted", &[in_raw.into()])
            .unwrap_or_else(|| in_raw.into());
        let _ = call_method(scope, el, "dispatchEvent", &[in_ev]);
    }
    rv.set_bool(true);
}

// mode: 0 = hasStorageAccess (-> true), 1 = requestStorageAccess (-> undefined)
unsafe extern "C" fn cb_doc_storage_access(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if let Some(res) = v8::PromiseResolver::new(scope) {
        let v: Local<v8::Value> = if args.data().int32_value(scope).unwrap_or(0) == 0 {
            v8::Boolean::new(scope, true).into()
        } else {
            v8::undefined(scope).into()
        };
        let _ = res.resolve(scope, v);
        rv.set(res.get_promise(scope).into());
    }
}

unsafe extern "C" fn cb_doc_import_node(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if !super::finalize_ladders::check_min_args(scope, args.length(), 1, "Document", "importNode") {
        return;
    }
    let Ok(no) = Local::<v8::Object>::try_from(args.get(0)) else {
        rv.set_null();
        return;
    };
    let global = scope.get_current_context().global(scope);
    let nt = get_prop(scope, no, "nodeType")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if nt == 9 {
        svg_throw_dom(
            scope,
            "Failed to execute 'importNode' on 'Document': The node provided is a document, which may not be imported.",
            "NotSupportedError",
        );
        return;
    }
    if nt == 2 {
        let name_v = get_prop(scope, no, "name").unwrap_or_else(|| v8_str(scope, "").into());
        let val_v = get_prop(scope, no, "value").unwrap_or_else(|| v8_str(scope, "").into());
        let ns_v = get_prop(scope, no, "namespaceURI").unwrap_or_else(|| v8::null(scope).into());
        let pfx_v = get_prop(scope, no, "prefix").unwrap_or_else(|| v8::null(scope).into());
        let ln_v = get_prop(scope, no, "localName").unwrap_or(name_v);
        if let Some(attr) = call_global(
            scope,
            global,
            "__diting_mkAttr",
            &[name_v, val_v, ns_v, pfx_v],
        ) {
            if let Some(slot_o) = call_global(scope, global, "__diting_liftSlot", &[attr])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                set_prop(scope, slot_o, "localName", ln_v);
            }
            if let Some(od) = get_prop(scope, global, "__diting_ownerDocs")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let _ = call_method(scope, od, "set", &[attr, args.this().into()]);
            }
            rv.set(attr);
            return;
        }
    }
    let dv = v8::Boolean::new(scope, args.get(1).boolean_value(scope));
    let Some(c) = call_method(scope, no, "cloneNode", &[dv.into()]) else {
        return;
    };
    if c.boolean_value(scope) {
        let _ = super::face_d1q::adopt_node_impl(scope, global, args.this(), c);
        rv.set(c);
    } else {
        rv.set_null();
    }
}

unsafe extern "C" fn cb_doc_adopt_node(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let target_doc = args.this();
    let node_arg = args.get(0);
    if let Ok(no) = Local::<v8::Object>::try_from(node_arg) {
        if let Some(old_doc) = super::iframe_scripts_d1l::node_owning_doc(scope, global, no) {
            if !old_doc.strict_equals(target_doc.into()) {
                super::iframe_scripts_d1l::mark_subtree_moved_between_docs(
                    scope, global, no, old_doc, target_doc,
                );
            }
        }
    }
    let out = super::face_d1q::adopt_node_impl(scope, global, target_doc, node_arg);
    rv.set(out);
}

unsafe extern "C" fn cb_doc_elem_from_point(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    let fn_s = v8_str(scope, "elementFromPoint");
    let argc_v = v8::Integer::new(scope, args.length());
    let x = args.get(0);
    let y = args.get(1);
    if call_global(
        scope,
        global,
        "__ditingPointArgs",
        &[fn_s.into(), argc_v.into(), x, y],
    )
    .is_none()
    {
        return;
    }
    let Some(hc_fn) = get_prop(scope, global, "__ditingHitCandidates")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        rv.set_null();
        return;
    };
    let Some(cands_v) = hc_fn.call(scope, this.into(), &[x, y]) else {
        return;
    };
    if cands_v.is_null() {
        rv.set_null();
        return;
    }
    if let Ok(arr) = Local::<v8::Array>::try_from(cands_v) {
        if arr.length() > 0 {
            if let Some(c0) = arr.get_index(scope, 0) {
                rv.set(c0);
                return;
            }
        }
    }
    let fb = get_prop(scope, this, "body")
        .filter(|v| v.boolean_value(scope))
        .or_else(|| get_prop(scope, this, "documentElement").filter(|v| v.boolean_value(scope)))
        .unwrap_or_else(|| v8::null(scope).into());
    rv.set(fb);
}

unsafe extern "C" fn cb_doc_elems_from_point(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    let fn_s = v8_str(scope, "elementsFromPoint");
    let argc_v = v8::Integer::new(scope, args.length());
    let x = args.get(0);
    let y = args.get(1);
    if call_global(
        scope,
        global,
        "__ditingPointArgs",
        &[fn_s.into(), argc_v.into(), x, y],
    )
    .is_none()
    {
        return;
    }
    let Some(hc_fn) = get_prop(scope, global, "__ditingHitCandidates")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        rv.set(v8::Array::new(scope, 0).into());
        return;
    };
    let Some(cands_v) = hc_fn.call(scope, this.into(), &[x, y]) else {
        return;
    };
    if cands_v.is_null() {
        rv.set(v8::Array::new(scope, 0).into());
        return;
    }
    let Ok(arr) = Local::<v8::Array>::try_from(cands_v) else {
        rv.set(v8::Array::new(scope, 0).into());
        return;
    };
    let px = x.number_value(scope).unwrap_or(0.0);
    let py = y.number_value(scope).unwrap_or(0.0);
    let body_contains_pt = |sc: &mut v8::PinScope<'_, '_>, b: Local<'_, v8::Object>| -> bool {
        let Some(r) = call_method(sc, b, "getBoundingClientRect", &[])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            return true;
        };
        let rl = get_prop(sc, r, "left")
            .and_then(|v| v.number_value(sc))
            .unwrap_or(0.0);
        let rt = get_prop(sc, r, "top")
            .and_then(|v| v.number_value(sc))
            .unwrap_or(0.0);
        let rr = get_prop(sc, r, "right")
            .and_then(|v| v.number_value(sc))
            .unwrap_or(0.0);
        let rb = get_prop(sc, r, "bottom")
            .and_then(|v| v.number_value(sc))
            .unwrap_or(0.0);
        if rr <= rl || rb <= rt {
            return false;
        }
        px >= rl && px < rr && py >= rt && py < rb
    };
    if let Some(b_v) = get_prop(scope, this, "body").filter(|v| v.boolean_value(scope)) {
        if let Ok(b_o) = Local::<v8::Object>::try_from(b_v) {
            if body_contains_pt(scope, b_o) {
                let mut present = false;
                for i in 0..arr.length() {
                    if arr
                        .get_index(scope, i)
                        .is_some_and(|v| v.strict_equals(b_v))
                    {
                        present = true;
                        break;
                    }
                }
                if !present {
                    let len = arr.length();
                    arr.set_index(scope, len, b_v);
                }
            }
        }
    }
    if let Some(de) = get_prop(scope, this, "documentElement").filter(|v| v.boolean_value(scope)) {
        let mut present = false;
        for i in 0..arr.length() {
            if arr.get_index(scope, i).is_some_and(|v| v.strict_equals(de)) {
                present = true;
                break;
            }
        }
        if !present {
            let len = arr.length();
            arr.set_index(scope, len, de);
        }
    }
    rv.set(arr.into());
}

unsafe extern "C" fn cb_doc_create_attr(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if !super::finalize_ladders::check_min_args(
        scope,
        args.length(),
        1,
        "Document",
        "createAttribute",
    ) {
        return;
    }
    let Some(s) = args.get(0).to_string(scope) else {
        return;
    };
    let raw = s.to_rust_string_lossy(scope);
    if !super::dom_names::is_valid_attribute_name(&raw) {
        svg_throw_dom(
            scope,
            &format!("The local name provided ('{raw}') contains an invalid character."),
            "InvalidCharacterError",
        );
        return;
    }
    let name = if super::live_collections::is_html_document(scope, args.this()) {
        raw.to_ascii_lowercase()
    } else {
        raw
    };
    let global = scope.get_current_context().global(scope);
    let nv = v8_str(scope, &name);
    let emp = v8_str(scope, "");
    let nl = v8::null(scope);
    if let Some(attr) = call_global(
        scope,
        global,
        "__diting_mkAttr",
        &[nv.into(), emp.into(), nl.into(), nl.into()],
    ) {
        if let Some(od) = get_prop(scope, global, "__diting_ownerDocs")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let _ = call_method(scope, od, "set", &[attr, args.this().into()]);
        }
        rv.set(attr);
    }
}

unsafe extern "C" fn cb_doc_create_attr_ns(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if !super::finalize_ladders::check_min_args(
        scope,
        args.length(),
        2,
        "Document",
        "createAttributeNS",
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
    let Some(qs) = args.get(1).to_string(scope) else {
        return;
    };
    let qn = qs.to_rust_string_lossy(scope);
    let Some((norm_ns, prefix_opt, local_name)) =
        super::dom_names::validate_and_extract_attr(scope, ns_opt, &qn)
    else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let ns_v: Local<v8::Value> = match norm_ns.as_deref() {
        Some(n) => v8_str(scope, n).into(),
        None => v8::null(scope).into(),
    };
    let qnv = v8_str(scope, &qn);
    let emp = v8_str(scope, "");
    let pv: Local<v8::Value> = match prefix_opt.as_deref() {
        Some(p) => v8_str(scope, p).into(),
        None => v8::null(scope).into(),
    };
    if let Some(attr) = call_global(
        scope,
        global,
        "__diting_mkAttr",
        &[qnv.into(), emp.into(), ns_v, pv],
    ) {
        if let Some(slot_o) = call_global(scope, global, "__diting_liftSlot", &[attr])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let lnv = v8_str(scope, &local_name);
            set_prop(scope, slot_o, "localName", lnv.into());
        }
        if let Some(od) = get_prop(scope, global, "__diting_ownerDocs")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let _ = call_method(scope, od, "set", &[attr, args.this().into()]);
        }
        rv.set(attr);
    }
}

pub(crate) fn install_document_ops(scope: &mut v8::PinScope<'_, '_>, dp: Local<'_, v8::Object>) {
    svg_dmth(scope, dp, "write", 0, cb_doc_write, None);
    svg_dmth(scope, dp, "writeln", 0, cb_doc_writeln, None);
    svg_dmth(scope, dp, "open", 0, cb_doc_open, None);
    svg_dmth(scope, dp, "close", 0, cb_doc_close, None);
    svg_dmth(scope, dp, "hasFocus", 0, cb_doc_has_focus, None);
    svg_dmth(scope, dp, "execCommand", 3, cb_doc_exec_command, None);

    let i0 = v8::Integer::new(scope, 0);
    let i1 = v8::Integer::new(scope, 1);
    svg_dmth(
        scope,
        dp,
        "hasStorageAccess",
        0,
        cb_doc_storage_access,
        Some(i0.into()),
    );
    svg_dmth(
        scope,
        dp,
        "requestStorageAccess",
        0,
        cb_doc_storage_access,
        Some(i1.into()),
    );
    svg_dmth(scope, dp, "importNode", 1, cb_doc_import_node, None);
    svg_dmth(scope, dp, "adoptNode", 1, cb_doc_adopt_node, None);
    svg_dmth(
        scope,
        dp,
        "elementFromPoint",
        2,
        cb_doc_elem_from_point,
        None,
    );
    svg_dmth(
        scope,
        dp,
        "elementsFromPoint",
        2,
        cb_doc_elems_from_point,
        None,
    );
    svg_dmth(scope, dp, "createAttribute", 1, cb_doc_create_attr, None);
    svg_dmth(
        scope,
        dp,
        "createAttributeNS",
        2,
        cb_doc_create_attr_ns,
        None,
    );
    super::finalize_ladders::mark_proto_self_arity_batch(
        scope,
        dp,
        "Document",
        &[
            ("execCommand", 1, false),
            ("importNode", 1, false),
            ("createAttribute", 1, false),
            ("createAttributeNS", 2, false),
        ],
    );
}
