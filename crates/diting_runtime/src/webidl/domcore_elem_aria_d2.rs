//! Phase D2b split: `Element` attribute reflectors (`slot`, `tabIndex`,
//! `ARIAMixin`) and Shadow DOM (`attachShadow`, `shadowRoot`), split out of
//! `domcore_elem_query_d2.rs` to stay below the production-line ceiling.

use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, ReturnValue};

use super::blob_form_d1e::{call_method, get_prop, v8_str};
use super::crypto_keys_d1p::set_str;
use super::dom_shims_d1c::install_hidden_val;
use super::domcore_elem_query_d2::cb_resolve_inline_handler;
use super::domcore_node_d2::{nid_val, ops_obj};
use super::finalize_window::{alloc_patch_slot, make_native_fn, read_patch_slot};
use super::htmlelem_core_d2::{def_own_hidden, push_hide_list};
use super::svg_values_d1q::{svg_dacc, svg_dmth, svg_throw_dom, svg_throw_type};

pub(super) unsafe extern "C" fn cb_refl_str_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Some(attr) = read_patch_slot(scope, args.data()) else {
        return;
    };
    let Some(v) = call_method(scope, args.this(), "getAttribute", &[attr]) else {
        return;
    };
    if v.is_null() {
        rv.set(v8_str(scope, "").into());
    } else {
        rv.set(v);
    }
}

pub(super) unsafe extern "C" fn cb_refl_str_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(attr) = read_patch_slot(scope, args.data()) else {
        return;
    };
    let Some(sv) = args.get(0).to_string(scope) else {
        return;
    };
    let _ = call_method(scope, args.this(), "setAttribute", &[attr, sv.into()]);
}

pub(crate) unsafe extern "C" fn cb_refl_null_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Some(attr) = read_patch_slot(scope, args.data()) else {
        return;
    };
    if let Some(v) = call_method(scope, args.this(), "getAttribute", &[attr]) {
        rv.set(v);
    }
}

pub(crate) unsafe extern "C" fn cb_refl_null_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(attr) = read_patch_slot(scope, args.data()) else {
        return;
    };
    let val = args.get(0);
    if val.is_null_or_undefined() {
        let _ = call_method(scope, args.this(), "removeAttribute", &[attr]);
    } else if let Some(sv) = val.to_string(scope) {
        let _ = call_method(scope, args.this(), "setAttribute", &[attr, sv.into()]);
    }
}

pub(super) unsafe extern "C" fn cb_tab_index_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let tk = v8_str(scope, "tabindex");
    if let Some(raw_s) = call_method(scope, this, "getAttribute", &[tk.into()])
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| v.to_string(scope))
    {
        let s = raw_s.to_rust_string_lossy(scope);
        let trimmed = s.trim_start_matches([' ', '\t', '\n', '\x0c', '\r']);
        let (sign, rest) = if let Some(r) = trimmed.strip_prefix('-') {
            (-1i64, r)
        } else if let Some(r) = trimmed.strip_prefix('+') {
            (1i64, r)
        } else {
            (1i64, trimmed)
        };
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if !digits.is_empty() {
            if let Ok(u) = digits.parse::<i64>() {
                let signed = u.saturating_mul(sign);
                if (i32::MIN as i64..=i32::MAX as i64).contains(&signed) {
                    rv.set(v8::Integer::new(scope, signed as i32).into());
                    return;
                }
            }
        }
    }
    let ln = get_prop(scope, this, "localName")
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let dflt = if matches!(ln.as_str(), "a" | "area") {
        0
    } else if ln == "link" {
        let hk = v8_str(scope, "href");
        if call_method(scope, this, "hasAttribute", &[hk.into()])
            .is_some_and(|v| v.boolean_value(scope))
        {
            0
        } else {
            -1
        }
    } else if matches!(
        ln.as_str(),
        "button" | "input" | "select" | "textarea" | "iframe"
    ) {
        0
    } else {
        -1
    };
    rv.set(v8::Integer::new(scope, dflt).into());
}

pub(super) unsafe extern "C" fn cb_tab_index_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(i) = args.get(0).int32_value(scope) else {
        return;
    };
    let tk = v8_str(scope, "tabindex");
    let sv = v8_str(scope, &i.to_string());
    let _ = call_method(scope, args.this(), "setAttribute", &[tk.into(), sv.into()]);
}

pub(crate) const SR_CTOR_SLOT_KEY: &str = "__diting_sr_ctor_slot";

pub(super) unsafe extern "C" fn cb_attach_shadow(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let opts_v = args.get(0);
    let mode_s = Local::<v8::Object>::try_from(opts_v)
        .ok()
        .and_then(|o| get_prop(scope, o, "mode"))
        .filter(|v| v.is_string())
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if mode_s != "open" && mode_s != "closed" {
        svg_throw_type(
            scope,
            "Failed to execute attachShadow on Element: the mode value is not a valid ShadowRootMode.",
        );
        return;
    }
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    let ns_ok = get_prop(scope, this, "namespaceURI")
        .and_then(|v| v.to_string(scope))
        .is_some_and(|s| s.to_rust_string_lossy(scope) == "http://www.w3.org/1999/xhtml");
    let ln = get_prop(scope, this, "localName")
        .filter(|v| v.boolean_value(scope))
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let ln_v = v8_str(scope, &ln);
    let allowed = ns_ok
        && (get_prop(scope, global, "__diting_shadowHostNames")
            .and_then(|v| Local::<v8::Set>::try_from(v).ok())
            .and_then(|s| s.has(scope, ln_v.into()))
            .unwrap_or(false)
            || super::custom_elements_core_d1n::is_valid_ce_name(&ln));
    if !allowed {
        svg_throw_dom(
            scope,
            "Failed to execute attachShadow on Element: this element does not support attachShadow",
            "NotSupportedError",
        );
        return;
    }
    if get_prop(scope, this, "_shadowRoot").is_some_and(|v| v.boolean_value(scope)) {
        svg_throw_dom(
            scope,
            "Failed to execute attachShadow on Element: the element already hosts a shadow tree.",
            "NotSupportedError",
        );
        return;
    }
    let Some(ops) = ops_obj(scope, global) else {
        return;
    };
    let nid = nid_val(scope, this);
    let mv = v8_str(scope, &mode_s);
    let Some(rn_v) = call_method(scope, ops, "op_shadow_attach", &[nid, mv.into()]) else {
        return;
    };
    let rn = rn_v.int32_value(scope).unwrap_or(-1);
    if rn == -2 {
        svg_throw_dom(
            scope,
            "Failed to execute attachShadow on Element: the element already hosts a shadow tree.",
            "NotSupportedError",
        );
        return;
    }
    if rn < 0 {
        svg_throw_dom(
            scope,
            "Failed to execute attachShadow on Element: this element does not support attachShadow",
            "NotSupportedError",
        );
        return;
    }
    let Some(sr_ctor) = get_prop(scope, global, SR_CTOR_SLOT_KEY)
        .and_then(|sv| read_patch_slot(scope, sv))
        .or_else(|| get_prop(scope, global, "ShadowRoot"))
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let Some(shadow) = sr_ctor.new_instance(scope, &[rn_v, this.into(), opts_v]) else {
        return;
    };
    {
        let opts_obj = Local::<v8::Object>::try_from(opts_v).ok();
        let del_f = opts_obj
            .and_then(|o| get_prop(scope, o, "delegatesFocus"))
            .is_some_and(|v| v.boolean_value(scope));
        let clon = opts_obj
            .and_then(|o| get_prop(scope, o, "clonable"))
            .is_some_and(|v| v.boolean_value(scope));
        let ser = opts_obj
            .and_then(|o| get_prop(scope, o, "serializable"))
            .is_some_and(|v| v.boolean_value(scope));
        let man = opts_obj
            .and_then(|o| get_prop(scope, o, "slotAssignment"))
            .and_then(|v| v.to_string(scope))
            .is_some_and(|s| s.to_rust_string_lossy(scope) == "manual");
        let cmd = v8_str(scope, "set_shadow_flags");
        let rn_s = v8_str(scope, &rn.to_string());
        let fl_s = v8_str(
            scope,
            &format!(
                "{}|{}|{}|{}",
                u8::from(del_f),
                u8::from(clon),
                u8::from(ser),
                u8::from(man)
            ),
        );
        let _ = call_method(
            scope,
            ops,
            "op_dom",
            &[cmd.into(), rn_s.into(), fl_s.into()],
        );
    }
    if let Some(cache) =
        get_prop(scope, global, "_cache").and_then(|v| Local::<v8::Map>::try_from(v).ok())
    {
        let _ = cache.set(scope, rn_v, shadow.into());
    }
    let main_doc = get_prop(scope, global, "document");
    if let Some(host_doc) = get_prop(scope, this, "ownerDocument")
        .filter(|v| v.is_object() && !v.is_null())
        .filter(|v| !main_doc.is_some_and(|md| v.strict_equals(md)))
    {
        if let Some(od) = get_prop(scope, global, "__diting_ownerDocs")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let _ = call_method(scope, od, "set", &[shadow.into(), host_doc]);
        }
    }
    def_own_hidden(scope, this, "_shadowRoot", shadow.into());
    rv.set(shadow.into());
}

pub(super) unsafe extern "C" fn cb_shadow_root_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    let mut sr_opt = get_prop(scope, this, "_shadowRoot")
        .filter(|v| v.boolean_value(scope))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    if sr_opt.is_none() {
        let Some(ops) = ops_obj(scope, global) else {
            rv.set_null();
            return;
        };
        let cmd = v8_str(scope, "shadow_root_of");
        let ns = nid_val(scope, this)
            .to_string(scope)
            .unwrap_or_else(|| v8_str(scope, "undefined"));
        let emp = v8_str(scope, "");
        let got = call_method(scope, ops, "op_dom", &[cmd.into(), ns.into(), emp.into()])
            .and_then(|v| v.to_string(scope))
            .map(|s| s.to_rust_string_lossy(scope))
            .unwrap_or_else(|| "-1".to_string());
        if got == "-1" {
            rv.set_null();
            return;
        }
        let mut fields = got.split('|');
        if let (Some(rn_str), Some(mode_str)) = (fields.next(), fields.next()) {
            let del_f = fields.next() == Some("1");
            let clon = fields.next() == Some("1");
            let ser = fields.next() == Some("1");
            let slot_a = fields.next().unwrap_or("named");
            if let Ok(rn_num) = rn_str.parse::<f64>() {
                if let Some(sr_ctor) = get_prop(scope, global, SR_CTOR_SLOT_KEY)
                    .and_then(|sv| read_patch_slot(scope, sv))
                    .or_else(|| get_prop(scope, global, "ShadowRoot"))
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                {
                    let rnv = v8::Number::new(scope, rn_num);
                    let opts = v8::Object::new(scope);
                    set_str(scope, opts, "mode", mode_str);
                    set_str(scope, opts, "slotAssignment", slot_a);
                    let df_v = v8::Boolean::new(scope, del_f);
                    let cl_v = v8::Boolean::new(scope, clon);
                    let sr_v = v8::Boolean::new(scope, ser);
                    let df_k: Local<Name> = v8_str(scope, "delegatesFocus").into();
                    let cl_k: Local<Name> = v8_str(scope, "clonable").into();
                    let sr_k: Local<Name> = v8_str(scope, "serializable").into();
                    let _ = opts.set(scope, df_k.into(), df_v.into());
                    let _ = opts.set(scope, cl_k.into(), cl_v.into());
                    let _ = opts.set(scope, sr_k.into(), sr_v.into());
                    if let Some(sr) =
                        sr_ctor.new_instance(scope, &[rnv.into(), this.into(), opts.into()])
                    {
                        if let Some(cache) = get_prop(scope, global, "_cache")
                            .and_then(|v| Local::<v8::Map>::try_from(v).ok())
                        {
                            let _ = cache.set(scope, rnv.into(), sr.into());
                        }
                        def_own_hidden(scope, this, "_shadowRoot", sr.into());
                        sr_opt = Some(sr);
                    }
                }
            }
        }
    }
    if let Some(sr) = sr_opt {
        let is_open = get_prop(scope, sr, "mode")
            .and_then(|v| v.to_string(scope))
            .is_some_and(|s| s.to_rust_string_lossy(scope) == "open");
        if is_open {
            rv.set(sr.into());
            return;
        }
    }
    rv.set_null();
}

const ARIA_PROPS: [(&str, &str); 46] = [
    ("ariaAtomic", "aria-atomic"),
    ("ariaAutoComplete", "aria-autocomplete"),
    ("ariaBrailleLabel", "aria-braillelabel"),
    ("ariaBrailleRoleDescription", "aria-brailleroledescription"),
    ("ariaBusy", "aria-busy"),
    ("ariaChecked", "aria-checked"),
    ("ariaColCount", "aria-colcount"),
    ("ariaColIndex", "aria-colindex"),
    ("ariaColIndexText", "aria-colindextext"),
    ("ariaColSpan", "aria-colspan"),
    ("ariaCurrent", "aria-current"),
    ("ariaDescription", "aria-description"),
    ("ariaDisabled", "aria-disabled"),
    ("ariaExpanded", "aria-expanded"),
    ("ariaHasPopup", "aria-haspopup"),
    ("ariaHidden", "aria-hidden"),
    ("ariaInvalid", "aria-invalid"),
    ("ariaKeyShortcuts", "aria-keyshortcuts"),
    ("ariaLabel", "aria-label"),
    ("ariaLevel", "aria-level"),
    ("ariaLive", "aria-live"),
    ("ariaModal", "aria-modal"),
    ("ariaMultiLine", "aria-multiline"),
    ("ariaMultiSelectable", "aria-multiselectable"),
    ("ariaOrientation", "aria-orientation"),
    ("ariaPlaceholder", "aria-placeholder"),
    ("ariaPosInSet", "aria-posinset"),
    ("ariaPressed", "aria-pressed"),
    ("ariaReadOnly", "aria-readonly"),
    ("ariaRelevant", "aria-relevant"),
    ("ariaRequired", "aria-required"),
    ("ariaRoleDescription", "aria-roledescription"),
    ("ariaRowCount", "aria-rowcount"),
    ("ariaRowIndex", "aria-rowindex"),
    ("ariaRowIndexText", "aria-rowindextext"),
    ("ariaRowSpan", "aria-rowspan"),
    ("ariaSelected", "aria-selected"),
    ("ariaSetSize", "aria-setsize"),
    ("ariaSort", "aria-sort"),
    ("ariaValueMax", "aria-valuemax"),
    ("ariaValueMin", "aria-valuemin"),
    ("ariaValueNow", "aria-valuenow"),
    ("ariaValueText", "aria-valuetext"),
    ("role", "role"),
    ("slot", "slot"),
    ("tabIndex", "tabindex"),
];

pub(crate) fn install_element_aria_and_shadow(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ep: Local<'_, v8::Object>,
) {
    if let Some(rih) = make_native_fn(
        scope,
        cb_resolve_inline_handler,
        "_resolveInlineHandler",
        2,
        None,
    ) {
        install_hidden_val(scope, global, "__diting_resolveInlineHandler", rih.into());
        push_hide_list(scope, global, "__diting_resolveInlineHandler");
    }

    // slot, tabIndex & 43 ARIAMixin properties
    {
        let ss = v8_str(scope, "slot");
        let sslot = alloc_patch_slot(scope, global, ss.into());
        svg_dacc(
            scope,
            ep,
            "slot",
            cb_refl_str_get,
            Some(cb_refl_str_set),
            Some(sslot),
        );
    }
    svg_dacc(
        scope,
        ep,
        "tabIndex",
        cb_tab_index_get,
        Some(cb_tab_index_set),
        None,
    );
    for &(prop, attr) in &ARIA_PROPS[..43] {
        let pk: Local<Name> = v8_str(scope, prop).into();
        if ep.has_own_property(scope, pk).unwrap_or(false) {
            continue;
        }
        let as_v = v8_str(scope, attr);
        let aslot = alloc_patch_slot(scope, global, as_v.into());
        svg_dacc(
            scope,
            ep,
            prop,
            cb_refl_null_get,
            Some(cb_refl_null_set),
            Some(aslot),
        );
    }

    svg_dmth(scope, ep, "attachShadow", 1, cb_attach_shadow, None);
    svg_dacc(scope, ep, "shadowRoot", cb_shadow_root_get, None, None);
}
