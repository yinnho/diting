//! Prototype sink wrappers for W3C Trusted Types, `Function` family code-like
//! wrappers, `SharedWorker`, `javascript:` URLs, and HTML §2.6.9 nonce hiding.

#[path = "trusted_types_sinks_ext_d2.rs"]
pub(super) mod ext;

use super::blob_form_d1e::{get_prop, set_prop, v8_str};
use super::convert::throw_type_error;
use super::domcore_node_d2::{nid_val, ops_obj};
use super::finalize_window::{alloc_patch_slot, make_native_fn, read_patch_slot, RawCb};
use super::html_insert_d1l::{read_tt_kind, read_tt_val_v8_str};
use super::trusted_types_d2::{
    check_element_attribute_tt, check_iframe_tt_sink, find_owner_iframe_csp, get_crypto_nonce_slot,
    get_trusted_type_compliant_string, get_trusted_type_compliant_string_ex, is_script_element,
    is_skip_attr_tt_check, priv_key, set_crypto_nonce_slot, tt_sink_flags, with_skip_attr_tt_check,
    PRIV_SCRIPT_TAINTED, PRIV_SCRIPT_TEXT, PRIV_SVG_SCRIPT_HREF,
};
use super::worker_d1m::call_method;
use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, PropertyAttribute, ReturnValue};

pub(crate) fn trusted_types_sinks_d2_external_refs() -> [RawCb; 23] {
    [
        cb_tt_setter_wrap,
        cb_tt_method_wrap,
        cb_tt_attr_setter_wrap,
        cb_tt_attr_node_wrap,
        cb_tt_svg_href_get_wrap,
        cb_tt_svg_baseval_wrap,
        cb_tt_js_url_wrap,
        cb_tt_fn_ctor_wrap,
        cb_tt_shared_worker_wrap,
        cb_nonce_get_wrap,
        cb_nonce_set_wrap,
        cb_clone_node_nonce_wrap,
        ext::EXT_REFS[0],
        ext::EXT_REFS[1],
        ext::EXT_REFS[2],
        ext::EXT_REFS[3],
        ext::EXT_REFS[4],
        ext::EXT_REFS[5],
        ext::EXT_REFS[6],
        ext::EXT_REFS[7],
        ext::EXT_REFS[8],
        ext::EXT_REFS[9],
        ext::EXT_REFS[10],
    ]
}

unsafe extern "C" fn cb_tt_setter_wrap(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(cfg) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(orig) = cfg
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let this = args.this();
    if is_skip_attr_tt_check() {
        let _ = orig.call(scope, this.into(), &[args.get(0)]);
        return;
    }
    let script_only = cfg
        .get_index(scope, 4)
        .is_some_and(|v| v.boolean_value(scope));
    if script_only && !is_script_element(scope, this) {
        let _ = orig.call(scope, this.into(), &[args.get(0)]);
        return;
    }
    let kind = cfg
        .get_index(scope, 1)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let sink = cfg
        .get_index(scope, 2)
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let legacy_null = cfg
        .get_index(scope, 3)
        .is_some_and(|v| v.boolean_value(scope));
    let save_script_text = cfg
        .get_index(scope, 5)
        .is_some_and(|v| v.boolean_value(scope));

    let val_arg = args.get(0);
    let iframe_ctx = find_owner_iframe_csp(scope, global, this);
    let is_expected_tt = Local::<v8::Object>::try_from(val_arg)
        .ok()
        .is_some_and(|o| read_tt_kind(scope, o) == Some(kind));
    if iframe_ctx.is_none() && !is_expected_tt && tt_sink_flags(scope, global) == 0 {
        if save_script_text || (kind == 0 && is_script_element(scope, this)) {
            let pk = priv_key(scope, PRIV_SCRIPT_TEXT);
            let _ = this.delete_private(scope, pk);
            let tpk = priv_key(scope, PRIV_SCRIPT_TAINTED);
            let tv = v8::Boolean::new(scope, true);
            let _ = this.set_private(scope, tpk, tv.into());
        }
        if orig.call(scope, this.into(), &[val_arg]).is_none() {
            return;
        }
        if kind == 0 && ext::is_doc_head(scope, global, this) {
            ext::scan_head_meta_csp(scope, global, this);
        }
        return;
    }
    let Some((compliant, _)) = (if let Some((iframe_csp, doc, win)) = iframe_ctx {
        check_iframe_tt_sink(
            scope,
            global,
            iframe_csp,
            doc,
            win,
            kind,
            val_arg,
            &sink,
            legacy_null,
        )
    } else {
        get_trusted_type_compliant_string_ex(scope, global, kind, val_arg, &sink, legacy_null)
    }) else {
        return;
    };
    if save_script_text {
        let pk = priv_key(scope, PRIV_SCRIPT_TEXT);
        let _ = this.set_private(scope, pk, compliant.into());
        let tpk = priv_key(scope, PRIV_SCRIPT_TAINTED);
        let _ = this.delete_private(scope, tpk);
    } else if kind == 0 && is_script_element(scope, this) {
        let pk = priv_key(scope, PRIV_SCRIPT_TEXT);
        let _ = this.delete_private(scope, pk);
        let tpk = priv_key(scope, PRIV_SCRIPT_TAINTED);
        let tv = v8::Boolean::new(scope, true);
        let _ = this.set_private(scope, tpk, tv.into());
    }
    let ok =
        with_skip_attr_tt_check(|| orig.call(scope, this.into(), &[compliant.into()])).is_some();
    if !ok {
        return;
    }
    if kind == 0 && ext::is_doc_head(scope, global, this) {
        ext::scan_head_meta_csp(scope, global, this);
    }
}

unsafe extern "C" fn cb_tt_method_wrap(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(cfg) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(orig) = cfg
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let arg_idx = cfg
        .get_index(scope, 1)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let kind = cfg
        .get_index(scope, 2)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let sink = cfg
        .get_index(scope, 3)
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();

    let mut fwd: Vec<Local<v8::Value>> = (0..args.length()).map(|i| args.get(i)).collect();
    if is_skip_attr_tt_check() {
        if let Some(res) = orig.call(scope, args.this().into(), &fwd) {
            rv.set(res);
        }
        return;
    }
    if args.length() > arg_idx {
        let Some((compliant, _)) = (if let Some((iframe_csp, doc, win)) =
            find_owner_iframe_csp(scope, global, args.this())
        {
            check_iframe_tt_sink(
                scope,
                global,
                iframe_csp,
                doc,
                win,
                kind,
                args.get(arg_idx),
                &sink,
                false,
            )
        } else {
            get_trusted_type_compliant_string(scope, global, kind, args.get(arg_idx), &sink)
        }) else {
            return;
        };
        fwd[arg_idx as usize] = compliant.into();
    }
    if let Some(res) = with_skip_attr_tt_check(|| orig.call(scope, args.this().into(), &fwd)) {
        if sink == "Element insertAdjacentHTML" && ext::is_doc_head(scope, global, args.this()) {
            ext::scan_head_meta_csp(scope, global, args.this());
        }
        rv.set(res);
    }
}

unsafe extern "C" fn cb_tt_attr_setter_wrap(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(orig) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let this = args.this();
    // `Attr.prototype.value` is typed as WebIDL `DOMString` (not a Trusted Type
    // union), so Trusted Type objects stringify first and still consult the
    // default policy per W3C Trusted Types §4.1.1.
    let Some(val_s) = args.get(0).to_string(scope) else {
        return;
    };
    let mut val: Local<v8::Value> = val_s.into();
    if let Some(owner) =
        get_prop(scope, this, "ownerElement").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let attr_local = get_prop(scope, this, "localName")
            .or_else(|| get_prop(scope, this, "name"))
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let attr_ns = get_prop(scope, this, "namespaceURI")
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope));
        let Some(checked) =
            check_element_attribute_tt(scope, global, owner, &attr_local, attr_ns.as_deref(), val)
        else {
            return;
        };
        val = checked.into();
    }
    with_skip_attr_tt_check(|| {
        let _ = orig.call(scope, this.into(), &[val]);
    });
}

unsafe extern "C" fn cb_tt_attr_node_wrap(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(cfg) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(orig) = cfg
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let is_nnm = cfg
        .get_index(scope, 1)
        .is_some_and(|v| v.boolean_value(scope));
    let this = args.this();
    let owner_opt = if is_nnm {
        ext::lookup_nnm_owner(scope, global, this).or_else(|| {
            get_prop(scope, this, "_owner")
                .or_else(|| get_prop(scope, this, "_el"))
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        })
    } else {
        Some(this)
    };
    if let (Some(owner), Ok(attr)) = (owner_opt, Local::<v8::Object>::try_from(args.get(0))) {
        let attr_local = get_prop(scope, attr, "localName")
            .or_else(|| get_prop(scope, attr, "name"))
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let attr_ns = get_prop(scope, attr, "namespaceURI")
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope));
        let cur_val = get_prop(scope, attr, "value").unwrap_or_else(|| v8_str(scope, "").into());
        let Some(checked) = check_element_attribute_tt(
            scope,
            global,
            owner,
            &attr_local,
            attr_ns.as_deref(),
            cur_val,
        ) else {
            return;
        };
        if checked.to_rust_string_lossy(scope) != cur_val.to_rust_string_lossy(scope) {
            with_skip_attr_tt_check(|| {
                set_prop(scope, attr, "value", checked.into());
            });
        }
    }
    let fwd: Vec<Local<v8::Value>> = (0..args.length()).map(|i| args.get(i)).collect();
    if let Some(res) = with_skip_attr_tt_check(|| orig.call(scope, this.into(), &fwd)) {
        rv.set(res);
    }
}

unsafe extern "C" fn cb_tt_svg_href_get_wrap(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Some(orig) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let Some(res) = orig.call(scope, args.this().into(), &[]) else {
        return;
    };
    if let Ok(anim_str) = Local::<v8::Object>::try_from(res) {
        let pk = priv_key(scope, PRIV_SVG_SCRIPT_HREF);
        let tv = v8::Boolean::new(scope, true);
        let _ = anim_str.set_private(scope, pk, tv.into());
    }
    rv.set(res);
}

unsafe extern "C" fn cb_tt_svg_baseval_wrap(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(orig) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let this = args.this();
    let pk = priv_key(scope, PRIV_SVG_SCRIPT_HREF);
    let mut val = args.get(0);
    if this.has_private(scope, pk) == Some(true) {
        let Some((compliant, _)) =
            get_trusted_type_compliant_string(scope, global, 2, val, "SVGScriptElement href")
        else {
            return;
        };
        val = compliant.into();
    }
    with_skip_attr_tt_check(|| {
        let _ = orig.call(scope, this.into(), &[val]);
    });
}

unsafe extern "C" fn cb_tt_js_url_wrap(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(cfg) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(orig) = cfg
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let _sink = cfg
        .get_index(scope, 1)
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let is_iframe_src = cfg
        .get_index(scope, 2)
        .is_some_and(|v| v.boolean_value(scope));
    let is_immediate_nav = cfg
        .get_index(scope, 3)
        .is_some_and(|v| v.boolean_value(scope));

    let this = args.this();
    let arg0 = args.get(0);
    if let Some(s) = arg0.to_string(scope) {
        let raw = s.to_rust_string_lossy(scope);
        let trimmed = raw.trim_start_matches(|c: char| c <= '\u{0020}');
        let low = trimmed.to_ascii_lowercase();
        if low.starts_with("javascript:") && is_immediate_nav && !is_iframe_src {
            super::js_nav_d2::schedule_js_url_nav_current(scope, global, trimmed);
            return;
        } else if is_iframe_src
            && !trimmed.is_empty()
            && low != "about:blank"
            && low != "about:srcdoc"
            && !low.starts_with("javascript:")
            && get_prop(scope, this, "isConnected").is_some_and(|v| v.boolean_value(scope))
            && !super::csp_report_d2::check_element_csp(scope, global, "frame", trimmed, "")
        {
            let sk = v8_str(scope, "src");
            super::domcore_elem_attr_d2::set_element_attr_native(
                scope,
                global,
                this,
                sk.into(),
                arg0,
            );
            let k = v8_str(scope, "_iframeBlocked");
            let tv = v8::Boolean::new(scope, true);
            let _ =
                this.define_own_property(scope, k.into(), tv.into(), PropertyAttribute::DONT_ENUM);
            return;
        }
    }
    if let Some(res) = with_skip_attr_tt_check(|| orig.call(scope, this.into(), &[arg0])) {
        rv.set(res);
    }
}

unsafe extern "C" fn cb_tt_fn_ctor_wrap(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Some(orig) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let argc = args.length();
    let mut all_trusted = true;
    let mut call_args: Vec<Local<v8::Value>> = Vec::with_capacity(argc as usize);
    for i in 0..argc {
        let a = args.get(i);
        let is_ts = Local::<v8::Object>::try_from(a)
            .ok()
            .is_some_and(|o| read_tt_kind(scope, o) == Some(1));
        if is_ts {
            if let Ok(o) = Local::<v8::Object>::try_from(a) {
                call_args.push(read_tt_val_v8_str(scope, o).into());
                continue;
            }
        }
        all_trusted = false;
        call_args.push(a);
    }
    if call_args.len() == 13
        && call_args[10].is_string()
        && call_args[11].is_string()
        && call_args[12].is_string()
        && call_args[10].to_rust_string_lossy(scope) == "__scope"
        && call_args[11].to_rust_string_lossy(scope) == "__win"
    {
        let body_s = call_args[12].to_rust_string_lossy(scope);
        if let Some(patched) = crate::webidl::csp_report_d2::hoist_iframe_lexical_decls(&body_s) {
            call_args[12] = v8_str(scope, &patched).into();
        }
    }
    let mut invoke = |s: &mut v8::PinScope<'_, '_>| {
        if args.is_construct_call() {
            let nt = args.new_target();
            let global = s.get_current_context().global(s);
            let rk = v8_str(s, "Reflect");
            let ck = v8_str(s, "construct");
            if let Some(reflect) = global
                .get(s, rk.into())
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if let Some(cf) = reflect
                    .get(s, ck.into())
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                {
                    let arr = v8::Array::new(s, call_args.len() as i32);
                    for (idx, v) in call_args.iter().enumerate() {
                        arr.set_index(s, idx as u32, *v);
                    }
                    if let Some(v) = cf.call(s, reflect.into(), &[orig.into(), arr.into(), nt]) {
                        rv.set(v);
                    }
                    return;
                }
            }
            if let Some(v) = orig.new_instance(s, &call_args) {
                rv.set(v.into());
            }
        } else if let Some(v) = orig.call(s, args.this().into(), &call_args) {
            rv.set(v);
        }
    };
    crate::vm::with_in_function_ctor(scope, |s| {
        if all_trusted {
            crate::vm::with_trusted_function_args(s, invoke);
        } else {
            invoke(s);
        }
    });
}

unsafe extern "C" fn cb_tt_shared_worker_wrap(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(orig) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    if !args.is_construct_call() {
        throw_type_error(
            scope,
            "Failed to construct 'SharedWorker': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return;
    }
    if args.length() < 1 {
        throw_type_error(
            scope,
            "Failed to construct 'SharedWorker': 1 argument required, but only 0 present.",
        );
        return;
    }
    let Some((url_s, _)) = get_trusted_type_compliant_string(
        scope,
        global,
        2,
        args.get(0),
        "SharedWorker constructor",
    ) else {
        return;
    };
    let mut fwd: Vec<Local<v8::Value>> = Vec::with_capacity(args.length() as usize);
    fwd.push(url_s.into());
    for i in 1..args.length() {
        fwd.push(args.get(i));
    }
    if let Some(inst) = orig.new_instance(scope, &fwd) {
        rv.set(inst.into());
    }
}

// ---- Nonce hiding wrappers (HTML §2.6.9) ----

unsafe extern "C" fn cb_nonce_get_wrap(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let Some(orig) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let Some(orig_v) = orig.call(scope, this.into(), &[]) else {
        return;
    };
    if let Some(slot_s) = get_crypto_nonce_slot(scope, this) {
        rv.set(slot_s.into());
        return;
    }
    if orig_v.is_string() && !orig_v.to_rust_string_lossy(scope).is_empty() {
        set_crypto_nonce_slot(scope, this, orig_v);
        rv.set(orig_v);
        return;
    }
    let global = scope.get_current_context().global(scope);
    if let Some(ops) = ops_obj(scope, global) {
        let nid = nid_val(scope, this);
        let nk = v8_str(scope, "nonce");
        if let Some(raw) = call_method(scope, ops, "op_get_attribute", &[nid, nk.into()])
            .filter(|v| v.is_string() && !v.to_rust_string_lossy(scope).is_empty())
        {
            set_crypto_nonce_slot(scope, this, raw);
            rv.set(raw);
            return;
        }
    }
    rv.set(orig_v);
}

unsafe extern "C" fn cb_nonce_set_wrap(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let Some(orig) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let val = args.get(0);
    if orig.call(scope, this.into(), &[val]).is_none() {
        return;
    }
    if let Some(s) = val.to_string(scope) {
        set_crypto_nonce_slot(scope, this, s.into());
    }
}

unsafe extern "C" fn cb_clone_node_nonce_wrap(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let Some(orig) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let fwd: Vec<Local<v8::Value>> = (0..args.length()).map(|i| args.get(i)).collect();
    let Some(cloned) = orig.call(scope, this.into(), &fwd) else {
        return;
    };
    if let Ok(cloned_obj) = Local::<v8::Object>::try_from(cloned) {
        if let Some(n) = get_crypto_nonce_slot(scope, this) {
            set_crypto_nonce_slot(scope, cloned_obj, n.into());
        } else if get_prop(scope, this, "nodeType").and_then(|v| v.int32_value(scope)) == Some(1) {
            let global = scope.get_current_context().global(scope);
            if let Some(ops) = ops_obj(scope, global) {
                let nid = nid_val(scope, this);
                let nk = v8_str(scope, "nonce");
                if let Some(raw) = call_method(scope, ops, "op_get_attribute", &[nid, nk.into()])
                    .filter(|v| v.is_string() && !v.to_rust_string_lossy(scope).is_empty())
                {
                    set_crypto_nonce_slot(scope, cloned_obj, raw);
                }
            }
        }
    }
    rv.set(cloned);
}

// ---- Snapshot installation helpers ----

pub(super) fn get_proto_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    ctor_name: &str,
) -> Option<Local<'s, v8::Object>> {
    get_prop(scope, global, ctor_name)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(|p| Local::<v8::Object>::try_from(p).ok())
}

pub(super) fn wrap_accessor_setter<'s, 'i>(
    scope: &mut v8::PinScope<'s, 'i>,
    global: Local<'_, v8::Object>,
    obj: Local<'_, v8::Object>,
    prop_name: &str,
    cb: RawCb,
    build_data: impl FnOnce(&mut v8::PinScope<'s, 'i>, Local<'s, v8::Function>) -> Local<'s, v8::Value>,
) {
    let Some(oc) =
        get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let pk = v8_str(scope, prop_name);
    let Some(desc) = call_method(
        scope,
        oc,
        "getOwnPropertyDescriptor",
        &[obj.into(), pk.into()],
    )
    .and_then(|v| Local::<v8::Object>::try_from(v).ok()) else {
        return;
    };
    let Some(orig_set) =
        get_prop(scope, desc, "set").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let data = build_data(scope, orig_set);
    let slot = alloc_patch_slot(scope, global, data);
    let Some(wrapped) = make_native_fn(scope, cb, &format!("set {prop_name}"), 1, Some(slot))
    else {
        return;
    };
    let new_desc = v8::Object::new(scope);
    for k in ["get", "enumerable", "configurable"] {
        if let Some(v) = get_prop(scope, desc, k) {
            set_prop(scope, new_desc, k, v);
        }
    }
    set_prop(scope, new_desc, "set", wrapped.into());
    let _ = call_method(
        scope,
        oc,
        "defineProperty",
        &[obj.into(), pk.into(), new_desc.into()],
    );
}

pub(super) fn wrap_accessor_getter(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    obj: Local<'_, v8::Object>,
    prop_name: &str,
    cb: RawCb,
) {
    let Some(oc) =
        get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let pk = v8_str(scope, prop_name);
    let Some(desc) = call_method(
        scope,
        oc,
        "getOwnPropertyDescriptor",
        &[obj.into(), pk.into()],
    )
    .and_then(|v| Local::<v8::Object>::try_from(v).ok()) else {
        return;
    };
    let Some(orig_get) =
        get_prop(scope, desc, "get").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let slot = alloc_patch_slot(scope, global, orig_get.into());
    let Some(wrapped) = make_native_fn(scope, cb, &format!("get {prop_name}"), 0, Some(slot))
    else {
        return;
    };
    let new_desc = v8::Object::new(scope);
    for k in ["set", "enumerable", "configurable"] {
        if let Some(v) = get_prop(scope, desc, k) {
            set_prop(scope, new_desc, k, v);
        }
    }
    set_prop(scope, new_desc, "get", wrapped.into());
    let _ = call_method(
        scope,
        oc,
        "defineProperty",
        &[obj.into(), pk.into(), new_desc.into()],
    );
}

pub(super) fn wrap_method<'s, 'i>(
    scope: &mut v8::PinScope<'s, 'i>,
    global: Local<'_, v8::Object>,
    obj: Local<'_, v8::Object>,
    method_name: &str,
    cb: RawCb,
    build_data: impl FnOnce(&mut v8::PinScope<'s, 'i>, Local<'s, v8::Function>) -> Local<'s, v8::Value>,
) {
    let Some(oc) =
        get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let mk = v8_str(scope, method_name);
    let Some(desc) = call_method(
        scope,
        oc,
        "getOwnPropertyDescriptor",
        &[obj.into(), mk.into()],
    )
    .and_then(|v| Local::<v8::Object>::try_from(v).ok()) else {
        return;
    };
    let Some(orig_fn) =
        get_prop(scope, desc, "value").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let arity = get_prop(scope, orig_fn.into(), "length")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(1);
    let data = build_data(scope, orig_fn);
    let slot = alloc_patch_slot(scope, global, data);
    let Some(wrapped) = make_native_fn(scope, cb, method_name, arity, Some(slot)) else {
        return;
    };
    let new_desc = v8::Object::new(scope);
    for k in ["writable", "enumerable", "configurable"] {
        if let Some(v) = get_prop(scope, desc, k) {
            set_prop(scope, new_desc, k, v);
        }
    }
    set_prop(scope, new_desc, "value", wrapped.into());
    let _ = call_method(
        scope,
        oc,
        "defineProperty",
        &[obj.into(), mk.into(), new_desc.into()],
    );
}

fn wrap_js_url_cfg<'s>(
    s: &mut v8::PinScope<'s, '_>,
    orig: Local<'s, v8::Function>,
    sink: &str,
    is_iframe: bool,
    is_nav: bool,
) -> Local<'s, v8::Value> {
    let sink_v = v8_str(s, sink);
    let if_v = v8::Boolean::new(s, is_iframe);
    let nv = v8::Boolean::new(s, is_nav);
    let a = v8::Array::new(s, 4);
    a.set_index(s, 0, orig.into());
    a.set_index(s, 1, sink_v.into());
    a.set_index(s, 2, if_v.into());
    a.set_index(s, 3, nv.into());
    a.into()
}

fn wrap_function_ctor_family(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let mut targets: Vec<(Option<&str>, Local<v8::Function>, Local<v8::Object>)> = Vec::new();
    if let Some(fctor) =
        get_prop(scope, global, "Function").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        if let Some(fproto) = get_prop(scope, fctor.into(), "prototype")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            targets.push((Some("Function"), fctor, fproto));
        }
    }
    for expr in [
        "(async function(){})",
        "(function*(){})",
        "(async function*(){})",
    ] {
        let Some(src) = v8::String::new(scope, expr) else {
            continue;
        };
        let Some(script) = v8::Script::compile(scope, src, None) else {
            continue;
        };
        let Some(fn_obj) = script
            .run(scope)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        let Some(proto) = fn_obj
            .get_prototype(scope)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        let Some(ctor) = get_prop(scope, proto, "constructor")
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        else {
            continue;
        };
        targets.push((None, ctor, proto));
    }

    let mut wrapped_function_ctor: Option<Local<v8::Object>> = None;
    for (global_key, orig_ctor, proto) in targets {
        let cname = get_prop(scope, orig_ctor.into(), "name")
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_else(|| "Function".to_string());
        let slot = alloc_patch_slot(scope, global, orig_ctor.into());
        let name_v = v8_str(scope, &cname);
        let tmpl = v8::FunctionTemplate::builder_raw(cb_tt_fn_ctor_wrap)
            .data(slot)
            .length(1)
            .build(scope);
        tmpl.set_class_name(name_v);
        let Some(wrapped) = tmpl.get_function(scope) else {
            continue;
        };
        wrapped.set_name(name_v);
        let wobj: Local<v8::Object> = wrapped.into();
        if global_key.is_none() {
            if let Some(wf) = wrapped_function_ctor {
                let _ = wobj.set_prototype(scope, wf.into());
            }
        }
        let pk = v8_str(scope, "prototype");
        let _ = wobj.define_own_property(
            scope,
            pk.into(),
            proto.into(),
            PropertyAttribute::READ_ONLY
                | PropertyAttribute::DONT_ENUM
                | PropertyAttribute::DONT_DELETE,
        );
        let ck = v8_str(scope, "constructor");
        let c_attr = if global_key.is_some() {
            PropertyAttribute::DONT_ENUM
        } else {
            PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM
        };
        let _ = proto.define_own_property(scope, ck.into(), wobj.into(), c_attr);
        if let Some(gk) = global_key {
            let k = v8_str(scope, gk);
            let _ = global.define_own_property(
                scope,
                k.into(),
                wobj.into(),
                PropertyAttribute::DONT_ENUM,
            );
            if gk == "Function" {
                wrapped_function_ctor = Some(wobj);
            }
        }
    }
}

pub fn install_trusted_types_sinks(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    ext::ensure_html_script_text_accessors(scope, global);
    let setter_specs: &[(&str, &str, i32, &str, bool, bool, bool)] = &[
        (
            "Element",
            "innerHTML",
            0,
            "Element innerHTML",
            true,
            false,
            false,
        ),
        (
            "Element",
            "outerHTML",
            0,
            "Element outerHTML",
            true,
            false,
            false,
        ),
        (
            "ShadowRoot",
            "innerHTML",
            0,
            "ShadowRoot innerHTML",
            true,
            false,
            false,
        ),
        (
            "HTMLIFrameElement",
            "srcdoc",
            0,
            "HTMLIFrameElement srcdoc",
            false,
            false,
            false,
        ),
        (
            "HTMLScriptElement",
            "src",
            2,
            "HTMLScriptElement src",
            false,
            false,
            false,
        ),
        (
            "HTMLScriptElement",
            "text",
            1,
            "HTMLScriptElement text",
            false,
            false,
            true,
        ),
        (
            "HTMLScriptElement",
            "textContent",
            1,
            "HTMLScriptElement textContent",
            true,
            false,
            true,
        ),
        (
            "HTMLScriptElement",
            "innerText",
            1,
            "HTMLScriptElement innerText",
            true,
            false,
            true,
        ),
    ];
    for &(iface, prop, kind, sink, legacy_null, script_only, save_text) in setter_specs {
        if let Some(proto) = get_proto_obj(scope, global, iface) {
            wrap_accessor_setter(scope, global, proto, prop, cb_tt_setter_wrap, |s, orig| {
                let kv = v8::Integer::new(s, kind);
                let sv = v8_str(s, sink);
                let lnv = v8::Boolean::new(s, legacy_null);
                let sov = v8::Boolean::new(s, script_only);
                let stv = v8::Boolean::new(s, save_text);
                let a = v8::Array::new(s, 6);
                a.set_index(s, 0, orig.into());
                a.set_index(s, 1, kv.into());
                a.set_index(s, 2, sv.into());
                a.set_index(s, 3, lnv.into());
                a.set_index(s, 4, sov.into());
                a.set_index(s, 5, stv.into());
                a.into()
            });
        }
    }

    let method_specs: &[(&str, bool, &str, i32, i32, &str)] = &[
        (
            "Element",
            true,
            "insertAdjacentHTML",
            1,
            0,
            "Element insertAdjacentHTML",
        ),
        (
            "Element",
            true,
            "setHTMLUnsafe",
            0,
            0,
            "Element setHTMLUnsafe",
        ),
        (
            "ShadowRoot",
            true,
            "setHTMLUnsafe",
            0,
            0,
            "ShadowRoot setHTMLUnsafe",
        ),
        (
            "Document",
            false,
            "parseHTMLUnsafe",
            0,
            0,
            "Document parseHTMLUnsafe",
        ),
        (
            "DOMParser",
            true,
            "parseFromString",
            0,
            0,
            "DOMParser parseFromString",
        ),
        (
            "Range",
            true,
            "createContextualFragment",
            0,
            0,
            "Range createContextualFragment",
        ),
    ];
    for &(iface, on_proto, method, arg_idx, kind, sink) in method_specs {
        let target = if on_proto {
            get_proto_obj(scope, global, iface)
        } else {
            get_prop(scope, global, iface).and_then(|v| Local::<v8::Object>::try_from(v).ok())
        };
        if let Some(obj) = target {
            wrap_method(scope, global, obj, method, cb_tt_method_wrap, |s, orig| {
                let av = v8::Integer::new(s, arg_idx);
                let kv = v8::Integer::new(s, kind);
                let sv = v8_str(s, sink);
                let a = v8::Array::new(s, 4);
                a.set_index(s, 0, orig.into());
                a.set_index(s, 1, av.into());
                a.set_index(s, 2, kv.into());
                a.set_index(s, 3, sv.into());
                a.into()
            });
        }
    }

    if let Some(attr_p) = get_proto_obj(scope, global, "Attr") {
        for prop in ["value", "textContent", "nodeValue"] {
            wrap_accessor_setter(
                scope,
                global,
                attr_p,
                prop,
                cb_tt_attr_setter_wrap,
                |_, o| o.into(),
            );
        }
    }
    for (iface, methods, is_nnm) in [
        (
            "Element",
            &["setAttributeNode", "setAttributeNodeNS"][..],
            false,
        ),
        (
            "NamedNodeMap",
            &["setNamedItem", "setNamedItemNS"][..],
            true,
        ),
    ] {
        if let Some(p) = get_proto_obj(scope, global, iface) {
            for &m in methods {
                wrap_method(scope, global, p, m, cb_tt_attr_node_wrap, |s, orig| {
                    let bv = v8::Boolean::new(s, is_nnm);
                    let a = v8::Array::new(s, 2);
                    a.set_index(s, 0, orig.into());
                    a.set_index(s, 1, bv.into());
                    a.into()
                });
            }
        }
    }

    if let Some(svg_sp) = get_proto_obj(scope, global, "SVGScriptElement") {
        wrap_accessor_getter(scope, global, svg_sp, "href", cb_tt_svg_href_get_wrap);
    }
    if let Some(svg_as) = get_proto_obj(scope, global, "SVGAnimatedString") {
        wrap_accessor_setter(
            scope,
            global,
            svg_as,
            "baseVal",
            cb_tt_svg_baseval_wrap,
            |_, o| o.into(),
        );
    }

    if let Some(loc_p) = get_proto_obj(scope, global, "Location") {
        wrap_accessor_setter(
            scope,
            global,
            loc_p,
            "href",
            cb_tt_js_url_wrap,
            |s, orig| wrap_js_url_cfg(s, orig, "Location href", false, true),
        );
        for m in ["assign", "replace"] {
            wrap_method(scope, global, loc_p, m, cb_tt_js_url_wrap, |s, orig| {
                wrap_js_url_cfg(s, orig, &format!("Location {m}"), false, true)
            });
        }
    }
    if let Some(loc_obj) =
        get_prop(scope, global, "location").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        wrap_accessor_setter(
            scope,
            global,
            loc_obj,
            "href",
            cb_tt_js_url_wrap,
            |s, orig| wrap_js_url_cfg(s, orig, "Location href", false, true),
        );
    }
    if let Some(if_p) = get_proto_obj(scope, global, "HTMLIFrameElement") {
        wrap_accessor_setter(scope, global, if_p, "src", cb_tt_js_url_wrap, |s, orig| {
            wrap_js_url_cfg(s, orig, "HTMLIFrameElement src", true, false)
        });
    }

    if let Some(sw_ctor) = get_prop(scope, global, "SharedWorker")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        if let Some(sw_proto) = get_prop(scope, sw_ctor.into(), "prototype")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let slot = alloc_patch_slot(scope, global, sw_ctor.into());
            let name_v = v8_str(scope, "SharedWorker");
            let tmpl = v8::FunctionTemplate::builder_raw(cb_tt_shared_worker_wrap)
                .data(slot)
                .length(1)
                .build(scope);
            tmpl.set_class_name(name_v);
            if let Some(wrapped) = tmpl.get_function(scope) {
                wrapped.set_name(name_v);
                let wobj: Local<v8::Object> = wrapped.into();
                let pk = v8_str(scope, "prototype");
                let _ = wobj.define_own_property(
                    scope,
                    pk.into(),
                    sw_proto.into(),
                    PropertyAttribute::READ_ONLY
                        | PropertyAttribute::DONT_ENUM
                        | PropertyAttribute::DONT_DELETE,
                );
                let ck = v8_str(scope, "constructor");
                let _ = sw_proto.define_own_property(
                    scope,
                    ck.into(),
                    wobj.into(),
                    PropertyAttribute::DONT_ENUM,
                );
                let _ = global.define_own_property(
                    scope,
                    name_v.into(),
                    wobj.into(),
                    PropertyAttribute::DONT_ENUM,
                );
            }
        }
    }

    wrap_function_ctor_family(scope, global);

    for iface in ["HTMLElement", "SVGElement", "MathMLElement"] {
        if let Some(proto) = get_proto_obj(scope, global, iface) {
            wrap_accessor_getter(scope, global, proto, "nonce", cb_nonce_get_wrap);
            wrap_accessor_setter(scope, global, proto, "nonce", cb_nonce_set_wrap, |_, o| {
                o.into()
            });
        }
    }
    if let Some(node_p) = get_proto_obj(scope, global, "Node") {
        wrap_method(
            scope,
            global,
            node_p,
            "cloneNode",
            cb_clone_node_nonce_wrap,
            |_, o| o.into(),
        );
    }
    ext::install_trusted_types_sinks_ext(scope, global);
    super::worklet_d2::install_worklets(scope, global);
    super::js_nav_d2::install_js_nav(scope, global);
}
