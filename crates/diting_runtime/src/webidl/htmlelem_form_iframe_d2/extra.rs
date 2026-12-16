//! Wave 4 native extensions on `HTMLInputElement`, `HTMLButtonElement`,
//! `HTMLSelectElement`, `HTMLTextAreaElement`, and labelable controls:
//! - `HTMLInputElement.prototype.type` (value-mode <-> filename-mode reset)
//! - HTML §4.10.18.7.1 `autocomplete` autofill detail token serialization
//! - `formAction` live post-`pushState` document address
//! - Root-scoped `labels` lookup (disconnected subtrees + ShadowRoot)

use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::super::domcore_node_d2::ops_obj;
use super::super::finalize_window::{alloc_patch_slot, read_patch_slot, RawCb};
use super::super::svg_values_d1q::{el_get_attr, svg_proto};

pub(super) fn extra_external_refs() -> [RawCb; 6] {
    [
        cb_input_type_set_wrap,
        cb_ctrl_autocomplete_get_wrap,
        cb_ctrl_formaction_get_wrap,
        cb_ctrl_labels_get_wrap,
        cb_ctrl_autocomplete_set_pass,
        cb_ctrl_formaction_set_pass,
    ]
}

fn input_type_lower(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> String {
    let raw = el_get_attr(scope, el, "type")
        .unwrap_or_default()
        .to_ascii_lowercase();
    match raw.as_str() {
        "hidden" | "text" | "search" | "tel" | "url" | "email" | "password" | "date" | "month"
        | "week" | "time" | "datetime-local" | "number" | "range" | "color" | "checkbox"
        | "radio" | "file" | "submit" | "image" | "reset" | "button" => raw,
        _ => "text".to_string(),
    }
}

// ---------- HTMLInputElement.type wrapper -----------------------------------

unsafe extern "C" fn cb_input_type_set_wrap(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    let old_ty = input_type_lower(scope, this);
    if let Some(orig) =
        read_patch_slot(scope, args.data()).and_then(|f| Local::<v8::Function>::try_from(f).ok())
    {
        let _ = orig.call(scope, this.into(), &[args.get(0)]);
    }
    let new_ty = input_type_lower(scope, this);
    if (old_ty != "file" && new_ty == "file") || (old_ty == "file" && new_ty != "file") {
        super::super::html_input_sanitize_d1n::clear_user_edit(scope, global, this);
        if let (Some(ops), Some(nid)) = (
            ops_obj(scope, global),
            get_prop(scope, this, "_nid").filter(|v| v.is_number()),
        ) {
            let _ = call_method(scope, ops, "op_clear_live_state", &[nid]);
        }
    }
    if new_ty == "color" && old_ty != "color" {
        let z = v8::Integer::new(scope, 0);
        for wm_name in ["_ns_selectionStart", "_ns_selectionEnd"] {
            if let Some(wm) =
                get_prop(scope, global, wm_name).and_then(|o| Local::<v8::Object>::try_from(o).ok())
            {
                let _ = call_method(scope, wm, "set", &[this.into(), z.into()]);
            }
        }
    }
}

// ---------- HTML §4.10.18.7.1 autocomplete parser ---------------------------

fn is_normal_autofill_field(t: &str) -> bool {
    matches!(
        t,
        "name"
            | "honorific-prefix"
            | "given-name"
            | "additional-name"
            | "family-name"
            | "honorific-suffix"
            | "nickname"
            | "username"
            | "new-password"
            | "current-password"
            | "one-time-code"
            | "organization-title"
            | "organization"
            | "street-address"
            | "address-line1"
            | "address-line2"
            | "address-line3"
            | "address-level4"
            | "address-level3"
            | "address-level2"
            | "address-level1"
            | "country"
            | "country-name"
            | "postal-code"
            | "cc-name"
            | "cc-given-name"
            | "cc-additional-name"
            | "cc-family-name"
            | "cc-number"
            | "cc-exp"
            | "cc-exp-month"
            | "cc-exp-year"
            | "cc-csc"
            | "cc-type"
            | "transaction-currency"
            | "transaction-amount"
            | "language"
            | "bday"
            | "bday-day"
            | "bday-month"
            | "bday-year"
            | "sex"
            | "url"
            | "photo"
    )
}

fn is_contact_autofill_field(t: &str) -> bool {
    matches!(
        t,
        "tel"
            | "tel-country-code"
            | "tel-national"
            | "tel-area-code"
            | "tel-local"
            | "tel-local-prefix"
            | "tel-local-suffix"
            | "tel-extension"
            | "email"
            | "impp"
    )
}

fn parse_autofill_tokens(raw: &str, is_hidden_input: bool) -> String {
    let mut toks: Vec<String> = raw
        .split(['\t', '\n', '\x0c', '\r', ' '])
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_lowercase())
        .collect();
    if toks.is_empty() {
        return String::new();
    }
    if toks.len() == 1 && (toks[0] == "on" || toks[0] == "off") {
        return if is_hidden_input {
            String::new()
        } else {
            toks.remove(0)
        };
    }
    let mut out_rev: Vec<String> = Vec::with_capacity(5);
    let mut has_webauthn = false;
    if let Some(t) = toks.pop_if(|t| t == "webauthn") {
        out_rev.push(t);
        has_webauthn = true;
    }
    let Some(field) = toks.pop() else {
        // Standalone "webauthn" is valid per HTML spec.
        return if has_webauthn {
            "webauthn".to_string()
        } else {
            String::new()
        };
    };
    let is_contact = is_contact_autofill_field(&field);
    if !is_contact && !is_normal_autofill_field(&field) {
        return String::new();
    }
    out_rev.push(field);
    if let Some(t) = toks.pop_if(|t| {
        is_contact && matches!(t.as_str(), "home" | "work" | "mobile" | "fax" | "pager")
    }) {
        out_rev.push(t);
    }
    if let Some(t) = toks.pop_if(|t| matches!(t.as_str(), "shipping" | "billing")) {
        out_rev.push(t);
    }
    if let Some(t) = toks.pop_if(|t| t.starts_with("section-")) {
        out_rev.push(t);
    }
    if !toks.is_empty() {
        return String::new();
    }
    out_rev.reverse();
    out_rev.join(" ")
}

unsafe extern "C" fn cb_ctrl_autocomplete_get_wrap(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    // Run original getter first so Chrome brand check ("Illegal invocation") is preserved.
    if let Some(orig) =
        read_patch_slot(scope, args.data()).and_then(|f| Local::<v8::Function>::try_from(f).ok())
    {
        if orig.call(scope, this.into(), &[]).is_none() {
            return;
        }
    }
    let raw = el_get_attr(scope, this, "autocomplete").unwrap_or_default();
    let is_hidden = get_prop(scope, this, "localName")
        .is_some_and(|v| v.to_rust_string_lossy(scope) == "input")
        && input_type_lower(scope, this) == "hidden";
    let parsed = parse_autofill_tokens(&raw, is_hidden);
    rv.set(v8_str(scope, &parsed).into());
}

unsafe extern "C" fn cb_ctrl_autocomplete_set_pass(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if let Some(orig) =
        read_patch_slot(scope, args.data()).and_then(|f| Local::<v8::Function>::try_from(f).ok())
    {
        let _ = orig.call(scope, args.this().into(), &[args.get(0)]);
    }
}

// ---------- formAction live document address --------------------------------

unsafe extern "C" fn cb_ctrl_formaction_get_wrap(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    let orig_res = read_patch_slot(scope, args.data())
        .and_then(|f| Local::<v8::Function>::try_from(f).ok())
        .and_then(|orig| orig.call(scope, this.into(), &[]));
    let Some(orig_val) = orig_res else {
        return;
    };
    let raw = el_get_attr(scope, this, "formaction").unwrap_or_default();
    if raw.is_empty() {
        let owner_doc = get_prop(scope, this, "ownerDocument")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
        let main_doc =
            get_prop(scope, global, "document").and_then(|v| Local::<v8::Object>::try_from(v).ok());
        let live_href = if owner_doc.is_none()
            || (owner_doc.is_some()
                && main_doc.is_some()
                && owner_doc.unwrap().strict_equals(main_doc.unwrap().into()))
        {
            get_prop(scope, global, "location")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|l| get_prop(scope, l, "href"))
                .filter(|v| v.is_string() && v.boolean_value(scope))
        } else {
            owner_doc
                .and_then(|d| get_prop(scope, d, "location"))
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|l| get_prop(scope, l, "href"))
                .filter(|v| v.is_string() && v.boolean_value(scope))
        };
        if let Some(href) = live_href {
            rv.set(href);
            return;
        }
    }
    rv.set(orig_val);
}

unsafe extern "C" fn cb_ctrl_formaction_set_pass(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if let Some(orig) =
        read_patch_slot(scope, args.data()).and_then(|f| Local::<v8::Function>::try_from(f).ok())
    {
        let _ = orig.call(scope, args.this().into(), &[args.get(0)]);
    }
}

// ---------- Root-scoped .labels getter --------------------------------------

unsafe extern "C" fn cb_ctrl_labels_get_wrap(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    let mut orig_val_opt = None;
    if let Some(orig) =
        read_patch_slot(scope, args.data()).and_then(|f| Local::<v8::Function>::try_from(f).ok())
    {
        let Some(orig_val) = orig.call(scope, this.into(), &[]) else {
            return;
        };
        if orig_val.is_null() {
            rv.set_null();
            return;
        }
        orig_val_opt = Some(orig_val);
    }
    let owner_doc = get_prop(scope, this, "ownerDocument")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .or_else(|| {
            get_prop(scope, global, "document").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        });
    let root_opt = call_method(scope, this, "getRootNode", &[])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    if let (Some(od), Some(rt), Some(ov)) = (owner_doc, root_opt, orig_val_opt) {
        if rt.strict_equals(od.into()) {
            rv.set(ov);
            return;
        }
    }
    let out = v8::Array::new(scope, 0);
    let mut count = 0u32;
    let check_label = |sc: &mut v8::PinScope<'_, '_>, lbl: Local<'_, v8::Object>| -> bool {
        call_global(sc, global, "_labeledControl", &[lbl.into()])
            .is_some_and(|c| c.strict_equals(this.into()))
    };
    if let Some(root) = root_opt {
        if get_prop(scope, root, "tagName")
            .is_some_and(|v| v.to_rust_string_lossy(scope).eq_ignore_ascii_case("LABEL"))
            && check_label(scope, root)
        {
            out.set_index(scope, count, root.into());
            count += 1;
        }
        if get_prop(scope, root, "querySelectorAll").is_some_and(|v| v.is_function()) {
            let q = v8_str(scope, "label");
            if let Some(all) = call_method(scope, root, "querySelectorAll", &[q.into()])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let len = get_prop(scope, all, "length")
                    .and_then(|v| v.uint32_value(scope))
                    .unwrap_or(0);
                for i in 0..len {
                    if let Some(lbl) = all
                        .get_index(scope, i)
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        if check_label(scope, lbl) {
                            out.set_index(scope, count, lbl.into());
                            count += 1;
                        }
                    }
                }
            }
        }
    }
    if let Some(nl) = call_global(scope, global, "_nodeList", &[out.into()]) {
        rv.set(nl);
    } else {
        rv.set(out.into());
    }
}

// ---------- Late installer (called after html_controls + htmlreflect) -------

fn wrap_accessor(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    proto: Local<'_, v8::Object>,
    name: &str,
    get_cb: Option<RawCb>,
    set_cb: Option<RawCb>,
) {
    let Some(obj_ctor) =
        get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let nk = v8_str(scope, name);
    let desc = call_method(
        scope,
        obj_ctor,
        "getOwnPropertyDescriptor",
        &[proto.into(), nk.into()],
    )
    .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let orig_get = desc
        .and_then(|d| get_prop(scope, d, "get"))
        .filter(|v| v.is_function());
    let orig_set = desc
        .and_then(|d| get_prop(scope, d, "set"))
        .filter(|v| v.is_function());

    let new_desc = v8::Object::new(scope);
    let tr = v8::Boolean::new(scope, true);
    set_prop(scope, new_desc, "enumerable", tr.into());
    set_prop(scope, new_desc, "configurable", tr.into());

    if let Some(gcb) = get_cb {
        let gdata = orig_get.map(|f| alloc_patch_slot(scope, global, f));
        let mut b = v8::Function::builder_raw(gcb)
            .length(0)
            .constructor_behavior(v8::ConstructorBehavior::Throw);
        if let Some(d) = gdata {
            b = b.data(d);
        }
        if let Some(gf) = b.build(scope) {
            let gn = v8_str(scope, &format!("get {name}"));
            gf.set_name(gn);
            set_prop(scope, new_desc, "get", gf.into());
            let _ = call_global(scope, global, "_markNative", &[gf.into()]);
        }
    } else if let Some(og) = orig_get {
        set_prop(scope, new_desc, "get", og);
    }

    if let Some(scb) = set_cb {
        let sdata = orig_set.map(|f| alloc_patch_slot(scope, global, f));
        let mut b = v8::Function::builder_raw(scb)
            .length(1)
            .constructor_behavior(v8::ConstructorBehavior::Throw);
        if let Some(d) = sdata {
            b = b.data(d);
        }
        if let Some(sf) = b.build(scope) {
            let sn = v8_str(scope, &format!("set {name}"));
            sf.set_name(sn);
            set_prop(scope, new_desc, "set", sf.into());
            let _ = call_global(scope, global, "_markNative", &[sf.into()]);
        }
    } else if let Some(os) = orig_set {
        set_prop(scope, new_desc, "set", os);
    }

    let _ = call_method(
        scope,
        obj_ctor,
        "defineProperty",
        &[proto.into(), nk.into(), new_desc.into()],
    );
}

pub(crate) fn install_wave4_form_and_scroll_patches(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    if let Some((_, in_proto)) = svg_proto(scope, global, "HTMLInputElement") {
        wrap_accessor(
            scope,
            global,
            in_proto,
            "type",
            None,
            Some(cb_input_type_set_wrap),
        );
    }

    for cname in [
        "HTMLInputElement",
        "HTMLSelectElement",
        "HTMLTextAreaElement",
    ] {
        if let Some((_, proto)) = svg_proto(scope, global, cname) {
            wrap_accessor(
                scope,
                global,
                proto,
                "autocomplete",
                Some(cb_ctrl_autocomplete_get_wrap),
                Some(cb_ctrl_autocomplete_set_pass),
            );
        }
    }

    for cname in ["HTMLButtonElement", "HTMLInputElement"] {
        if let Some((_, proto)) = svg_proto(scope, global, cname) {
            wrap_accessor(
                scope,
                global,
                proto,
                "formAction",
                Some(cb_ctrl_formaction_get_wrap),
                Some(cb_ctrl_formaction_set_pass),
            );
        }
    }

    for cname in [
        "HTMLInputElement",
        "HTMLButtonElement",
        "HTMLMeterElement",
        "HTMLOutputElement",
        "HTMLProgressElement",
        "HTMLSelectElement",
        "HTMLTextAreaElement",
    ] {
        if let Some((_, proto)) = svg_proto(scope, global, cname) {
            wrap_accessor(
                scope,
                global,
                proto,
                "labels",
                Some(cb_ctrl_labels_get_wrap),
                None,
            );
        }
    }
}
