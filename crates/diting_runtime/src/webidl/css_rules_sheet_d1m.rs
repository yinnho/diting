//! `CSSCounterStyleRule`, `CSSStyleSheet`, `CSSRuleList`, `MediaList`, and
//! installer for `css_rules_d1m.rs` (Phase D1m-2).

use super::blob_form_d1e::{call_global, get_prop, set_prop, v8_str};
use super::convert::{throw_dom_exception, throw_type_error};
use super::css_rules_d1m::{
    alloc_slot, as_rule_list, build_rule, call_method, cb_rule_get, cb_rule_set, detach_rule_tree,
    get_rec, get_wm, make_media_list, mk_fn, normalize_media_query, notify_sheet_changed,
    pack_data, parse_rule_list, set_sheet_rules, sync_rule_list_wrapper, unpack_op, unpack_slot,
    wm_get, ST_MEDIALIST_WM, ST_RULELIST_REV_WM, ST_RULELIST_WM, ST_RULES_WM,
};
use super::css_rules_keyframes_d1m::{cb_kf_length_get, cb_rule_method};
use super::css_rules_parse_d1m::{
    cs_validate_descriptor, is_cs_ident, parse_media_query_list, scan_css, split_top,
};
use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

pub(super) fn sync_media_list_indices(
    scope: &mut v8::PinScope<'_, '_>,
    ml: Local<'_, v8::Object>,
    items: Local<'_, v8::Array>,
) {
    let new_len = items.length();
    let old_len = get_prop(scope, ml, "_mlSyncedLen")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    for i in 0..new_len {
        if let Some(el) = items.get_index(scope, i) {
            let _ = ml.set_index(scope, i, el);
        }
    }
    for j in new_len..old_len {
        let _ = ml.delete_index(scope, j);
    }
    let lv = v8::Integer::new_from_unsigned(scope, new_len);
    let lk = v8_str(scope, "_mlSyncedLen");
    let _ = ml.define_own_property(
        scope,
        lk.into(),
        lv.into(),
        v8::PropertyAttribute::DONT_ENUM,
    );
}

const CHAIN_PAIRS: &[(&str, &str)] = &[
    ("CSSGroupingRule", "CSSRule"),
    ("CSSConditionRule", "CSSGroupingRule"),
    ("CSSStyleRule", "CSSRule"),
    ("CSSMediaRule", "CSSConditionRule"),
    ("CSSSupportsRule", "CSSConditionRule"),
    ("CSSContainerRule", "CSSConditionRule"),
    ("CSSLayerBlockRule", "CSSGroupingRule"),
    ("CSSScopeRule", "CSSGroupingRule"),
    ("CSSStartingStyleRule", "CSSGroupingRule"),
    ("CSSPageRule", "CSSGroupingRule"),
    ("CSSMarginRule", "CSSRule"),
    ("CSSKeyframesRule", "CSSRule"),
    ("CSSKeyframeRule", "CSSRule"),
    ("CSSFontFaceRule", "CSSRule"),
    ("CSSFontFeatureValuesRule", "CSSRule"),
    ("CSSImportRule", "CSSRule"),
    ("CSSNamespaceRule", "CSSRule"),
    ("CSSPropertyRule", "CSSRule"),
    ("CSSCounterStyleRule", "CSSRule"),
    ("CSSLayerStatementRule", "CSSRule"),
    ("CSSNestedDeclarations", "CSSRule"),
];

const RULE_CONSTS: &[(&str, i32)] = &[
    ("STYLE_RULE", 1),
    ("CHARSET_RULE", 2),
    ("IMPORT_RULE", 3),
    ("MEDIA_RULE", 4),
    ("FONT_FACE_RULE", 5),
    ("PAGE_RULE", 6),
    ("KEYFRAMES_RULE", 7),
    ("KEYFRAME_RULE", 8),
    ("MARGIN_RULE", 9),
    ("NAMESPACE_RULE", 10),
    ("COUNTER_STYLE_RULE", 11),
    ("SUPPORTS_RULE", 12),
    ("FONT_FEATURE_VALUES_RULE", 14),
];

const CS_KEBABS: &[&str] = &[
    "symbols",
    "additive-symbols",
    "negative",
    "prefix",
    "suffix",
    "range",
    "pad",
    "fallback",
    "speak-as",
];

pub(super) unsafe extern "C" fn cb_cs_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let slot = unpack_slot(packed);
    let op = unpack_op(packed);
    let global = scope.get_current_context().global(scope);
    let Some(d) = get_rec(scope, global, slot, args.this().into()) else {
        throw_type_error(scope, "Illegal invocation");
        return;
    };
    if !get_prop(scope, d, "kind").is_some_and(|v| v.to_rust_string_lossy(scope) == "counter-style")
    {
        throw_type_error(scope, "Illegal invocation");
        return;
    }
    if op == 0 {
        if let Some(v) = get_prop(scope, d, "prelude") {
            rv.set(v);
        }
        return;
    }
    let kebab = if op == 1 {
        "system"
    } else if let Some(&k) = CS_KEBABS.get((op - 2) as usize) {
        k
    } else {
        return;
    };
    if let Some(st) =
        get_prop(scope, d, "style").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let kv = v8_str(scope, kebab);
        if let Some(v) = call_method(scope, st, "getPropertyValue", &[kv.into()]) {
            rv.set(v);
        }
    }
}

pub(super) unsafe extern "C" fn cb_cs_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let slot = unpack_slot(packed);
    let op = unpack_op(packed);
    let global = scope.get_current_context().global(scope);
    let Some(d) = get_rec(scope, global, slot, args.this().into()) else {
        throw_type_error(scope, "Illegal invocation");
        return;
    };
    if !get_prop(scope, d, "kind").is_some_and(|v| v.to_rust_string_lossy(scope) == "counter-style")
    {
        throw_type_error(scope, "Illegal invocation");
        return;
    }
    if op == 1 {
        return;
    }
    let raw = args.get(0).to_rust_string_lossy(scope);
    if op == 0 {
        if is_cs_ident(&raw) && raw != "none" {
            let sv = v8_str(scope, &raw);
            set_prop(scope, d, "prelude", sv.into());
            notify_sheet_changed(scope, d);
        }
        return;
    }
    let Some(&kebab) = CS_KEBABS.get((op - 2) as usize) else {
        return;
    };
    if cs_validate_descriptor(kebab, &raw) {
        if let Some(st) =
            get_prop(scope, d, "style").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let kv = v8_str(scope, kebab);
            let vv = v8_str(scope, &raw);
            let _ = call_method(scope, st, "setProperty", &[kv.into(), vv.into()]);
            notify_sheet_changed(scope, d);
        }
    }
}

fn serialize_sheet_for_cascade(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    slot: i32,
    sheet: Local<v8::Object>,
    depth: u32,
) -> String {
    if depth > 16 || get_prop(scope, sheet, "disabled").is_some_and(|v| v.boolean_value(scope)) {
        return String::new();
    }
    let mut parts = Vec::new();
    if let Some(rules) =
        get_prop(scope, sheet, "_rules").and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        for i in 0..rules.length() {
            let Some(r) = rules
                .get_index(scope, i)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                continue;
            };
            let imp_sheet = get_rec(scope, global, slot, r.into()).and_then(|rd| {
                let is_imp = get_prop(scope, rd, "kind")
                    .is_some_and(|v| v.to_rust_string_lossy(scope) == "import");
                if is_imp {
                    get_prop(scope, rd, "importSheet")
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                } else {
                    None
                }
            });
            if let Some(ish) = imp_sheet {
                let mut inner = serialize_sheet_for_cascade(scope, global, slot, ish, depth + 1);
                if !inner.is_empty() {
                    if let Some(ln) = get_prop(scope, r, "layerName").filter(|v| v.is_string()) {
                        let ls = ln.to_rust_string_lossy(scope);
                        inner = if ls.is_empty() {
                            format!("@layer {{\n{inner}\n}}")
                        } else {
                            format!("@layer {ls} {{\n{inner}\n}}")
                        };
                    }
                    let mt = get_prop(scope, ish, "media")
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        .and_then(|m| get_prop(scope, m, "mediaText"))
                        .filter(|v| v.is_string())
                        .map(|v| v.to_rust_string_lossy(scope))
                        .unwrap_or_default();
                    if !mt.is_empty() && !mt.eq_ignore_ascii_case("all") {
                        inner = format!("@media {mt} {{\n{inner}\n}}");
                    }
                    parts.push(inner);
                }
            } else if let Some(ct) = get_prop(scope, r, "cssText") {
                parts.push(ct.to_rust_string_lossy(scope));
            }
        }
    }
    parts.join("\n")
}

fn has_undeclared_ns_prefix(sel: &str, declared: &[String]) -> bool {
    let bytes = sel.as_bytes();
    let mut bracket = 0i32;
    let mut quote: Option<u8> = None;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match b {
            b'"' | b'\'' => quote = Some(b),
            b'[' => bracket += 1,
            b']' => bracket = (bracket - 1).max(0),
            b'|' if bracket == 0 => {
                if bytes.get(i + 1) == Some(&b'=') || bytes.get(i + 1) == Some(&b'|') {
                    i += 2;
                    continue;
                }
                let mut start = i;
                while start > 0 {
                    let pb = bytes[start - 1];
                    if pb.is_ascii_alphanumeric() || pb == b'-' || pb == b'_' || pb >= 0x80 {
                        start -= 1;
                    } else {
                        break;
                    }
                }
                if start < i {
                    let prefix = &sel[start..i];
                    if !declared.iter().any(|d| d == prefix) {
                        return true;
                    }
                }
            }
            _ => {}
        }
        i += 1;
    }
    false
}

pub(super) unsafe extern "C" fn cb_sheet_method(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let slot = unpack_slot(packed);
    let op = unpack_op(packed);
    let global = scope.get_current_context().global(scope);
    let this = args.this();

    match op {
        0 => {
            if let Some(parent_sh) = get_prop(scope, this, "parentStyleSheet")
                .filter(|v| v.is_object() && !v.is_null())
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if !parent_sh.strict_equals(this.into()) {
                    let tr = v8::Boolean::new(scope, true);
                    super::dom_shims_d1c::install_hidden_val(
                        scope,
                        parent_sh,
                        "_cssomEdited",
                        tr.into(),
                    );
                    let _ = call_method(scope, parent_sh, "_cssomChanged", &[]);
                }
            }
            if get_prop(scope, global, "__adoptedResync")
                .map(|v| v.is_function())
                .unwrap_or(false)
            {
                let _ = call_global(scope, global, "__adoptedResync", &[this.into()]);
            }
            if get_prop(scope, global, "__diting_cssomBump")
                .map(|v| v.is_function())
                .unwrap_or(false)
            {
                let _ = call_global(scope, global, "__diting_cssomBump", &[]);
            }
            if let Some(el) = get_prop(scope, this, "ownerNode")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let nt = get_prop(scope, el, "nodeType")
                    .and_then(|v| v.int32_value(scope))
                    .unwrap_or(0);
                let tag = get_prop(scope, el, "tagName")
                    .map(|v| v.to_rust_string_lossy(scope).to_ascii_lowercase())
                    .unwrap_or_default();
                let nid = get_prop(scope, el, "_nid").filter(|v| !v.is_null_or_undefined());
                if nt == 1 && (tag == "style" || tag == "link") {
                    if let Some(nid_v) = nid {
                        let nid_s = nid_v.to_rust_string_lossy(scope);
                        let is_disabled = get_prop(scope, this, "disabled")
                            .is_some_and(|v| v.boolean_value(scope));
                        let is_edited = get_prop(scope, this, "_cssomEdited")
                            .is_some_and(|v| v.boolean_value(scope));
                        let payload = if is_disabled {
                            "\u{0002}".to_string()
                        } else if is_edited {
                            format!(
                                "\u{0002}{}",
                                serialize_sheet_for_cascade(scope, global, slot, this, 0)
                            )
                        } else {
                            String::new()
                        };
                        v8::tc_scope!(let tc, scope);
                        let a0 = v8_str(tc, "ext_sheet_put");
                        let key = if tag == "style" {
                            format!("\u{0000}style:{nid_s}")
                        } else {
                            format!("\u{0000}link:{nid_s}")
                        };
                        let a1 = v8_str(tc, &key);
                        let a2 = v8_str(tc, &payload);
                        let _ =
                            call_global(tc, global, "_domRaw", &[a0.into(), a1.into(), a2.into()]);
                    }
                }
            }
        }
        1 => {
            if args.length() < 1 {
                throw_type_error(
                    scope,
                    "Failed to execute 'insertRule' on 'CSSStyleSheet': 1 argument required, but only 0 present.",
                );
                return;
            }
            let Some(rules) =
                get_prop(scope, this, "_rules").and_then(|v| Local::<v8::Array>::try_from(v).ok())
            else {
                return;
            };
            let Some(text_js) = args.get(0).to_string(scope) else {
                return;
            };
            let idx = if args.get(1).is_undefined() {
                0u32
            } else {
                let Some(v) = args.get(1).uint32_value(scope) else {
                    return;
                };
                v
            };
            let len = rules.length();
            if idx > len {
                throw_dom_exception(
                    scope,
                    &format!(
                        "Failed to execute 'insertRule' on 'CSSStyleSheet': The index provided ({idx}) is larger than the maximum index ({len})."
                    ),
                    "IndexSizeError",
                );
                return;
            }
            let text = text_js.to_rust_string_lossy(scope);
            let items = scan_css(&text);
            let null_v = v8::null(scope);
            let r = if items.len() == 1 {
                build_rule(scope, global, slot, &items[0], null_v.into(), this.into())
            } else {
                None
            };
            let Some(rule) = r else {
                throw_dom_exception(
                    scope,
                    &format!(
                        "Failed to execute 'insertRule' on 'CSSStyleSheet': Failed to parse the rule '{text}'."
                    ),
                    "SyntaxError",
                );
                return;
            };
            let new_kind = get_rec(scope, global, slot, rule.into())
                .and_then(|d| get_prop(scope, d, "kind"))
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            if new_kind == "import"
                && get_prop(scope, this, "_constructed").is_some_and(|v| v.boolean_value(scope))
            {
                throw_dom_exception(
                    scope,
                    "Failed to execute 'insertRule' on 'CSSStyleSheet': @import rules are not allowed in constructed stylesheets.",
                    "NotAllowedError",
                );
                return;
            }
            let mut kinds = Vec::with_capacity(len as usize);
            let mut last_import: Option<u32> = None;
            let mut last_namespace: Option<u32> = None;
            for i in 0..len {
                let k = rules
                    .get_index(scope, i)
                    .and_then(|x| get_rec(scope, global, slot, x))
                    .and_then(|d| get_prop(scope, d, "kind"))
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                if k == "import" {
                    last_import = Some(i);
                } else if k == "namespace" {
                    last_namespace = Some(i);
                }
                kinds.push(k);
            }
            if new_kind == "namespace"
                && kinds
                    .iter()
                    .any(|k| k != "import" && k != "namespace" && k != "charset")
            {
                throw_dom_exception(
                    scope,
                    "Failed to execute 'insertRule' on 'CSSStyleSheet': Failed to insert the rule.",
                    "InvalidStateError",
                );
                return;
            }
            if new_kind == "style" {
                let sel = get_rec(scope, global, slot, rule.into())
                    .and_then(|d| get_prop(scope, d, "selector"))
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                let mut declared_ns = Vec::new();
                for i in 0..len {
                    if let Some(d) = rules
                        .get_index(scope, i)
                        .and_then(|x| get_rec(scope, global, slot, x))
                    {
                        if get_prop(scope, d, "kind")
                            .is_some_and(|v| v.to_rust_string_lossy(scope) == "namespace")
                        {
                            let p = get_prop(scope, d, "prefix")
                                .map(|v| v.to_rust_string_lossy(scope))
                                .unwrap_or_default();
                            if !p.is_empty() {
                                declared_ns.push(p);
                            }
                        }
                    }
                }
                if has_undeclared_ns_prefix(&sel, &declared_ns) {
                    throw_dom_exception(
                        scope,
                        &format!(
                            "Failed to execute 'insertRule' on 'CSSStyleSheet': Failed to parse the rule '{text}'."
                        ),
                        "SyntaxError",
                    );
                    return;
                }
            }
            let bad_import = new_kind == "import"
                && kinds[..idx as usize]
                    .iter()
                    .any(|k| k != "import" && k != "layerstmt" && k != "charset");
            let bad_before_import = new_kind != "import"
                && new_kind != "layerstmt"
                && last_import.is_some_and(|li| li >= idx);
            let bad_before_namespace = new_kind != "import"
                && new_kind != "namespace"
                && new_kind != "layerstmt"
                && last_namespace.is_some_and(|ln| ln >= idx);
            if bad_import || bad_before_import || bad_before_namespace {
                throw_dom_exception(
                    scope,
                    "Failed to execute 'insertRule' on 'CSSStyleSheet': Failed to insert the rule.",
                    "HierarchyRequestError",
                );
                return;
            }
            let iv = v8::Integer::new_from_unsigned(scope, idx);
            let zv = v8::Integer::new(scope, 0);
            let _ = call_method(
                scope,
                rules.into(),
                "splice",
                &[iv.into(), zv.into(), rule.into()],
            );
            sync_rule_list_wrapper(scope, global, slot, rules);
            let tr = v8::Boolean::new(scope, true);
            super::dom_shims_d1c::install_hidden_val(scope, this, "_cssomEdited", tr.into());
            let _ = call_method(scope, this, "_cssomChanged", &[]);
            rv.set(iv.into());
        }
        2 => {
            if args.length() < 1 {
                throw_type_error(
                    scope,
                    "Failed to execute 'deleteRule' on 'CSSStyleSheet': 1 argument required, but only 0 present.",
                );
                return;
            }
            let Some(rules) =
                get_prop(scope, this, "_rules").and_then(|v| Local::<v8::Array>::try_from(v).ok())
            else {
                return;
            };
            let Some(idx) = args.get(0).uint32_value(scope) else {
                return;
            };
            let len = rules.length();
            if idx >= len {
                let raw = args.get(0).to_rust_string_lossy(scope);
                let max = len as i64 - 1;
                throw_dom_exception(
                    scope,
                    &format!(
                        "Failed to execute 'deleteRule' on 'CSSStyleSheet': The index provided ({raw}) is larger than the maximum index ({max})."
                    ),
                    "IndexSizeError",
                );
                return;
            }
            let removed = rules.get_index(scope, idx);
            // CSSOM §6.4.1: deleting a `@namespace` rule throws `InvalidStateError`
            // if the sheet contains any rule other than `@import` or `@namespace`.
            let is_ns = removed
                .and_then(|r| get_rec(scope, global, slot, r))
                .and_then(|d| get_prop(scope, d, "kind"))
                .is_some_and(|v| v.to_rust_string_lossy(scope) == "namespace");
            if is_ns {
                let mut has_other = false;
                for i in 0..len {
                    if let Some(r) = rules.get_index(scope, i) {
                        let k = get_rec(scope, global, slot, r)
                            .and_then(|d| get_prop(scope, d, "kind"))
                            .map(|v| v.to_rust_string_lossy(scope))
                            .unwrap_or_default();
                        if k != "import" && k != "namespace" && k != "charset" {
                            has_other = true;
                            break;
                        }
                    }
                }
                if has_other {
                    throw_dom_exception(
                        scope,
                        "Failed to execute 'deleteRule' on 'CSSStyleSheet': Failed to delete the rule.",
                        "InvalidStateError",
                    );
                    return;
                }
            }
            let iv = v8::Integer::new_from_unsigned(scope, idx);
            let one = v8::Integer::new(scope, 1);
            let _ = call_method(scope, rules.into(), "splice", &[iv.into(), one.into()]);
            if let Some(r) = removed {
                detach_rule_tree(scope, global, slot, r, 0);
            }
            sync_rule_list_wrapper(scope, global, slot, rules);
            let tr = v8::Boolean::new(scope, true);
            super::dom_shims_d1c::install_hidden_val(scope, this, "_cssomEdited", tr.into());
            let _ = call_method(scope, this, "_cssomChanged", &[]);
        }
        3 => {
            let sel = args.get(0).to_rust_string_lossy(scope);
            let sty = args.get(1).to_rust_string_lossy(scope);
            let rule_s = v8_str(scope, &format!("{sel} {{ {sty} }}"));
            let idx_v = if args.get(2).is_undefined() {
                let len = get_prop(scope, this, "_rules")
                    .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                    .map(|a| a.length())
                    .unwrap_or(0);
                v8::Integer::new_from_unsigned(scope, len).into()
            } else {
                args.get(2)
            };
            if call_method(scope, this, "insertRule", &[rule_s.into(), idx_v]).is_some() {
                rv.set(v8::Integer::new(scope, -1).into());
            }
        }
        4 => {
            let idx_v = if args.get(0).is_undefined() {
                v8::Integer::new(scope, 0).into()
            } else {
                args.get(0)
            };
            let _ = call_method(scope, this, "deleteRule", &[idx_v]);
        }
        5 => {
            if args.length() < 1 {
                throw_type_error(
                    scope,
                    "Failed to execute 'replaceSync' on 'CSSStyleSheet': 1 argument required, but only 0 present.",
                );
                return;
            }
            // CSSOM §6.2: `replaceSync`/`replace` only allowed on constructed stylesheets.
            let is_constructed =
                get_prop(scope, this, "_constructed").is_some_and(|v| v.boolean_value(scope));
            if !is_constructed {
                throw_dom_exception(
                    scope,
                    "Failed to execute 'replaceSync' on 'CSSStyleSheet': Can't call replaceSync on non-constructed CSSStyleSheets.",
                    "NotAllowedError",
                );
                return;
            }
            let Some(text_js) = args.get(0).to_string(scope) else {
                return;
            };
            let text = text_js.to_rust_string_lossy(scope);
            let parsed = parse_rule_list(scope, global, slot, &text, this.into());
            let filtered = v8::Array::new(scope, 0);
            let mut fidx = 0u32;
            for i in 0..parsed.length() {
                let Some(r) = parsed.get_index(scope, i) else {
                    continue;
                };
                let is_imp = get_rec(scope, global, slot, r)
                    .and_then(|d| get_prop(scope, d, "kind"))
                    .map(|v| v.to_rust_string_lossy(scope) == "import")
                    .unwrap_or(false);
                if !is_imp {
                    filtered.set_index(scope, fidx, r);
                    fidx += 1;
                }
            }
            // Detach all previously owned rules before replacing.
            if let Some(old_rules) =
                get_prop(scope, this, "_rules").and_then(|v| Local::<v8::Array>::try_from(v).ok())
            {
                for i in 0..old_rules.length() {
                    if let Some(old_r) = old_rules.get_index(scope, i) {
                        detach_rule_tree(scope, global, slot, old_r, 0);
                    }
                }
            }
            set_sheet_rules(scope, global, slot, this, filtered);
            let tr = v8::Boolean::new(scope, true);
            super::dom_shims_d1c::install_hidden_val(scope, this, "_cssomEdited", tr.into());
            let _ = call_method(scope, this, "_cssomChanged", &[]);
        }
        6 => {
            let caught = {
                v8::tc_scope!(let tc, scope);
                let _ = call_method(tc, this, "replaceSync", &[args.get(0)]);
                if tc.has_caught() {
                    let ex = tc.exception();
                    tc.reset();
                    ex
                } else {
                    None
                }
            };
            if let Some(pc) = get_prop(scope, global, "Promise")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let p = if let Some(ex) = caught {
                    call_method(scope, pc, "reject", &[ex])
                } else {
                    call_method(scope, pc, "resolve", &[this.into()])
                };
                if let Some(p) = p {
                    rv.set(p);
                }
            }
        }
        7 => {
            let rules = get_prop(scope, this, "_rules")
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                .unwrap_or_else(|| v8::Array::new(scope, 0));
            let rl = as_rule_list(scope, global, slot, rules);
            rv.set(rl);
        }
        8 => {
            if let Some(v) = get_prop(scope, this, "cssRules") {
                rv.set(v);
            }
        }
        _ => {}
    }
}

pub(super) unsafe extern "C" fn cb_list_op(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let slot = unpack_slot(packed);
    let op = unpack_op(packed);
    let this = args.this();

    if op == 0 {
        if args.length() < 1 {
            throw_type_error(
                scope,
                "Failed to execute 'item' on 'CSSRuleList': 1 argument required, but only 0 present.",
            );
            return;
        }
        let Some(idx) = args.get(0).uint32_value(scope) else {
            return;
        };
        if let Ok(arr) = Local::<v8::Array>::try_from(Local::<v8::Value>::from(this)) {
            if idx < arr.length() {
                if let Some(v) = arr.get_index(scope, idx) {
                    rv.set(v);
                    return;
                }
            }
        }
        rv.set(v8::null(scope).into());
        return;
    }

    let global = scope.get_current_context().global(scope);
    let Some(wm) = get_wm(scope, global, slot, ST_RULELIST_WM) else {
        return;
    };
    let Some(arr) = wm_get(scope, wm, this.into())
        .and_then(|o| Local::<v8::Array>::try_from(Local::<v8::Value>::from(o)).ok())
    else {
        throw_type_error(scope, "Illegal invocation");
        return;
    };
    if op == 1 {
        rv.set(v8::Integer::new_from_unsigned(scope, arr.length()).into());
    } else {
        if args.length() < 1 {
            throw_type_error(
                scope,
                "Failed to execute 'item' on 'CSSRuleList': 1 argument required, but only 0 present.",
            );
            return;
        }
        let Some(k) = args.get(0).uint32_value(scope) else {
            return;
        };
        if k < arr.length() {
            if let Some(v) = arr.get_index(scope, k) {
                rv.set(v);
                return;
            }
        }
        rv.set(v8::null(scope).into());
    }
}

pub(super) unsafe extern "C" fn cb_media_list_op(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let slot = unpack_slot(packed);
    let op = unpack_op(packed);
    let global = scope.get_current_context().global(scope);
    let Some(wm) = get_wm(scope, global, slot, ST_MEDIALIST_WM) else {
        return;
    };
    let Some(items) = wm_get(scope, wm, args.this().into())
        .and_then(|o| Local::<v8::Array>::try_from(Local::<v8::Value>::from(o)).ok())
    else {
        return;
    };
    match op {
        0 => rv.set(v8::Integer::new_from_unsigned(scope, items.length()).into()),
        1 => {
            let idx = args.get(0).uint32_value(scope).unwrap_or(u32::MAX);
            if idx < items.length() {
                if let Some(v) = items.get_index(scope, idx) {
                    if !v.is_null_or_undefined() {
                        rv.set(v);
                        return;
                    }
                }
            }
            rv.set(v8::null(scope).into());
        }
        2 => {
            let len = items.length().min(65_536);
            let mut parts = Vec::with_capacity((len as usize).min(1_024));
            for i in 0..len {
                if (i & 0x3ff) == 0 && scope.is_execution_terminating() {
                    break;
                }
                if let Some(v) = items.get_index(scope, i) {
                    parts.push(v.to_rust_string_lossy(scope));
                }
            }
            rv.set(v8_str(scope, &parts.join(", ")).into());
        }
        3 => {
            let raw = if args.get(0).is_null() {
                String::new()
            } else {
                args.get(0).to_rust_string_lossy(scope)
            };
            let new_items = parse_media_query_list(&raw);
            let z = v8::Integer::new(scope, 0);
            set_prop(scope, items.into(), "length", z.into());
            for (i, s) in new_items.iter().enumerate() {
                let sv = v8_str(scope, s);
                items.set_index(scope, i as u32, sv.into());
            }
            sync_media_list_indices(scope, args.this(), items);
        }
        4 => {
            if args.length() < 1 {
                throw_type_error(
                    scope,
                    "Failed to execute 'appendMedium' on 'MediaList': 1 argument required, but only 0 present.",
                );
                return;
            }
            let raw = args.get(0).to_rust_string_lossy(scope);
            if raw.trim().is_empty() {
                return;
            }
            // CSSOM §3.2: "parse a media query" returns null if >1 query (comma list) -> no-op.
            let segs = split_top(&raw, ',');
            if segs.len() > 1 {
                return;
            }
            let norm = normalize_media_query(&segs[0]);
            // CSSOM §3.2: dedup existing identical media queries on `appendMedium`.
            for i in 0..items.length() {
                if items
                    .get_index(scope, i)
                    .map(|v| v.to_rust_string_lossy(scope))
                    .as_deref()
                    == Some(norm.as_str())
                {
                    return;
                }
            }
            let sv = v8_str(scope, &norm);
            let len = items.length();
            items.set_index(scope, len, sv.into());
            sync_media_list_indices(scope, args.this(), items);
        }
        5 => {
            if args.length() < 1 {
                throw_type_error(
                    scope,
                    "Failed to execute 'deleteMedium' on 'MediaList': 1 argument required, but only 0 present.",
                );
                return;
            }
            let raw = args.get(0).to_rust_string_lossy(scope);
            let segs = split_top(&raw, ',');
            if raw.trim().is_empty() || segs.len() > 1 {
                return;
            }
            let target = normalize_media_query(&segs[0]);
            let mut deleted = false;
            for i in (0..items.length()).rev() {
                if items
                    .get_index(scope, i)
                    .map(|v| v.to_rust_string_lossy(scope))
                    .as_deref()
                    == Some(target.as_str())
                {
                    let iv = v8::Integer::new_from_unsigned(scope, i);
                    let one = v8::Integer::new(scope, 1);
                    let _ = call_method(scope, items.into(), "splice", &[iv.into(), one.into()]);
                    deleted = true;
                }
            }
            if deleted {
                sync_media_list_indices(scope, args.this(), items);
            } else {
                throw_dom_exception(
                    scope,
                    &format!("Failed to execute 'deleteMedium' on 'MediaList': Failed to delete '{target}'."),
                    "NotFoundError",
                );
            }
        }
        _ => {}
    }
}

pub(super) unsafe extern "C" fn cb_global_helper(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let slot = unpack_slot(packed);
    let op = unpack_op(packed);
    let global = scope.get_current_context().global(scope);
    if op == 0 {
        let text = args.get(0).to_rust_string_lossy(scope);
        let sheet = args.get(1);
        let list = parse_rule_list(scope, global, slot, &text, sheet);
        rv.set(list.into());
    } else if op == 2 {
        let text = if args.get(0).is_null_or_undefined() {
            String::new()
        } else {
            args.get(0).to_rust_string_lossy(scope)
        };
        let ml = make_media_list(scope, global, slot, &text);
        rv.set(ml.into());
    } else if let (Ok(sheet), Ok(rules)) = (
        Local::<v8::Object>::try_from(args.get(0)),
        Local::<v8::Array>::try_from(args.get(1)),
    ) {
        set_sheet_rules(scope, global, slot, sheet, rules);
    }
}

fn def_acc(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    cls_name: &str,
    prop_name: &str,
    slot: i32,
    get_op: i32,
    set_op: Option<i32>,
) {
    let Some(proto) = get_prop(scope, global, cls_name)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let g = mk_fn(
        scope,
        cb_rule_get,
        &format!("get {prop_name}"),
        0,
        pack_data(slot, get_op),
    );
    let s: Local<v8::Value> = match set_op {
        Some(so) => mk_fn(
            scope,
            cb_rule_set,
            &format!("set {prop_name}"),
            1,
            pack_data(slot, so),
        )
        .into(),
        None => v8::undefined(scope).into(),
    };
    let k = v8_str(scope, prop_name);
    let mut desc = v8::PropertyDescriptor::new_from_get_set(g.into(), s);
    desc.set_enumerable(true);
    desc.set_configurable(true);
    let _ = proto.define_property(scope, k.into(), &desc);
}

fn def_proto_fn(
    scope: &mut v8::PinScope<'_, '_>,
    proto: Local<v8::Object>,
    name: &str,
    f: Local<v8::Function>,
) {
    let k = v8_str(scope, name);
    let mut desc = v8::PropertyDescriptor::new_from_value_writable(f.into(), true);
    desc.set_configurable(true);
    desc.set_enumerable(false);
    let _ = proto.define_property(scope, k.into(), &desc);
}

pub fn install_css_rules(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(wm_ctor) =
        get_prop(scope, global, "WeakMap").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let (Some(d_wm), Some(rl_wm), Some(ml_wm), Some(rl_rev_wm)) = (
        wm_ctor.new_instance(scope, &[]),
        wm_ctor.new_instance(scope, &[]),
        wm_ctor.new_instance(scope, &[]),
        wm_ctor.new_instance(scope, &[]),
    ) else {
        return;
    };
    let st = v8::Array::new(scope, 4);
    st.set_index(scope, ST_RULES_WM, d_wm.into());
    st.set_index(scope, ST_RULELIST_WM, rl_wm.into());
    st.set_index(scope, ST_MEDIALIST_WM, ml_wm.into());
    st.set_index(scope, ST_RULELIST_REV_WM, rl_rev_wm.into());
    let slot = alloc_slot(scope, global, st.into());

    // 1. Prototype inheritance chain
    for &(child, parent) in CHAIN_PAIRS {
        if let (Some(c), Some(p)) = (
            get_prop(scope, global, child).and_then(|v| Local::<v8::Object>::try_from(v).ok()),
            get_prop(scope, global, parent).and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        ) {
            if let (Some(cp), Some(pp)) = (
                get_prop(scope, c, "prototype").and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                get_prop(scope, p, "prototype").and_then(|v| Local::<v8::Object>::try_from(v).ok()),
            ) {
                let cur = cp.get_prototype(scope);
                if !cur.is_some_and(|x| x.same_value(pp.into())) {
                    let _ = cp.set_prototype(scope, pp.into());
                }
                let cur_ctor = c.get_prototype(scope);
                if !cur_ctor.is_some_and(|x| x.same_value(p.into())) {
                    let _ = c.set_prototype(scope, p.into());
                }
            }
        }
    }

    // 2. CSSRule constants + core accessors
    if let Some(r_ctor) =
        get_prop(scope, global, "CSSRule").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(r_proto) =
            get_prop(scope, r_ctor, "prototype").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            for &(cname, val) in RULE_CONSTS {
                let k = v8_str(scope, cname);
                let vv = v8::Integer::new(scope, val);
                let mut d1 = v8::PropertyDescriptor::new_from_value_writable(vv.into(), false);
                d1.set_enumerable(true);
                d1.set_configurable(true);
                let _ = r_ctor.define_property(scope, k.into(), &d1);
                let mut d2 = v8::PropertyDescriptor::new_from_value_writable(vv.into(), false);
                d2.set_enumerable(true);
                d2.set_configurable(true);
                let _ = r_proto.define_property(scope, k.into(), &d2);
            }
            def_acc(scope, global, "CSSRule", "type", slot, 0, None);
            def_acc(scope, global, "CSSRule", "cssText", slot, 1, Some(0));
            def_acc(scope, global, "CSSRule", "parentRule", slot, 2, None);
            def_acc(scope, global, "CSSRule", "parentStyleSheet", slot, 3, None);
        }
    }

    // 3. Grouping / Style / Keyframes rules
    for cls in ["CSSGroupingRule", "CSSStyleRule", "CSSKeyframesRule"] {
        def_acc(scope, global, cls, "cssRules", slot, 4, None);
    }
    for cls in ["CSSGroupingRule", "CSSStyleRule"] {
        if let Some(proto) = get_prop(scope, global, cls)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|c| get_prop(scope, c, "prototype"))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let f_ins = mk_fn(scope, cb_rule_method, "insertRule", 2, pack_data(slot, 0));
            let f_del = mk_fn(scope, cb_rule_method, "deleteRule", 1, pack_data(slot, 1));
            def_proto_fn(scope, proto, "insertRule", f_ins);
            def_proto_fn(scope, proto, "deleteRule", f_del);
        }
    }

    def_acc(
        scope,
        global,
        "CSSStyleRule",
        "selectorText",
        slot,
        5,
        Some(1),
    );
    def_acc(scope, global, "CSSStyleRule", "style", slot, 6, None);
    for cls in [
        "CSSFontFaceRule",
        "CSSPageRule",
        "CSSKeyframeRule",
        "CSSMarginRule",
        "CSSNestedDeclarations",
    ] {
        def_acc(scope, global, cls, "style", slot, 6, None);
    }
    def_acc(scope, global, "CSSMarginRule", "name", slot, 9, None);
    def_acc(
        scope,
        global,
        "CSSPageRule",
        "selectorText",
        slot,
        7,
        Some(5),
    );
    def_acc(
        scope,
        global,
        "CSSKeyframeRule",
        "keyText",
        slot,
        8,
        Some(2),
    );
    def_acc(scope, global, "CSSKeyframesRule", "name", slot, 9, Some(3));
    if let Some(proto) = get_prop(scope, global, "CSSKeyframesRule")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let f_app = mk_fn(scope, cb_rule_method, "appendRule", 1, pack_data(slot, 2));
        let f_del = mk_fn(scope, cb_rule_method, "deleteRule", 1, pack_data(slot, 3));
        let f_fnd = mk_fn(scope, cb_rule_method, "findRule", 1, pack_data(slot, 4));
        def_proto_fn(scope, proto, "appendRule", f_app);
        def_proto_fn(scope, proto, "deleteRule", f_del);
        def_proto_fn(scope, proto, "findRule", f_fnd);
        let g_klen = mk_fn(scope, cb_kf_length_get, "get length", 0, pack_data(slot, 0));
        let lk = v8_str(scope, "length");
        let mut dl =
            v8::PropertyDescriptor::new_from_get_set(g_klen.into(), v8::undefined(scope).into());
        dl.set_enumerable(true);
        dl.set_configurable(true);
        let _ = proto.define_property(scope, lk.into(), &dl);
    }

    def_acc(scope, global, "CSSMediaRule", "media", slot, 10, None);
    def_acc(
        scope,
        global,
        "CSSConditionRule",
        "conditionText",
        slot,
        11,
        None,
    );
    def_acc(
        scope,
        global,
        "CSSContainerRule",
        "containerName",
        slot,
        12,
        None,
    );
    def_acc(
        scope,
        global,
        "CSSContainerRule",
        "containerQuery",
        slot,
        13,
        None,
    );
    def_acc(
        scope,
        global,
        "CSSContainerRule",
        "conditions",
        slot,
        14,
        None,
    );
    def_acc(scope, global, "CSSLayerBlockRule", "name", slot, 9, None);
    def_acc(
        scope,
        global,
        "CSSLayerStatementRule",
        "nameList",
        slot,
        15,
        None,
    );
    def_acc(scope, global, "CSSImportRule", "href", slot, 16, None);
    def_acc(scope, global, "CSSImportRule", "media", slot, 17, None);
    def_acc(scope, global, "CSSImportRule", "styleSheet", slot, 18, None);
    def_acc(scope, global, "CSSImportRule", "layerName", slot, 19, None);
    def_acc(
        scope,
        global,
        "CSSImportRule",
        "supportsText",
        slot,
        26,
        None,
    );
    def_acc(
        scope,
        global,
        "CSSFontFeatureValuesRule",
        "fontFamily",
        slot,
        27,
        Some(4),
    );
    for &(prop, op) in &[
        ("annotation", 28),
        ("ornaments", 29),
        ("stylistic", 30),
        ("swash", 31),
        ("characterVariant", 32),
        ("styleset", 33),
    ] {
        def_acc(
            scope,
            global,
            "CSSFontFeatureValuesRule",
            prop,
            slot,
            op,
            None,
        );
    }
    def_acc(
        scope,
        global,
        "CSSNamespaceRule",
        "namespaceURI",
        slot,
        20,
        None,
    );
    def_acc(scope, global, "CSSNamespaceRule", "prefix", slot, 21, None);
    def_acc(scope, global, "CSSPropertyRule", "name", slot, 22, None);
    def_acc(scope, global, "CSSPropertyRule", "syntax", slot, 23, None);
    def_acc(scope, global, "CSSPropertyRule", "inherits", slot, 24, None);
    def_acc(
        scope,
        global,
        "CSSPropertyRule",
        "initialValue",
        slot,
        25,
        None,
    );

    // 4. CSSCounterStyleRule 11 rw descriptors
    if let Some(csr_proto) = get_prop(scope, global, "CSSCounterStyleRule")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let cs_props: &[(&str, i32)] = &[
            ("name", 0),
            ("system", 1),
            ("symbols", 2),
            ("additiveSymbols", 3),
            ("negative", 4),
            ("prefix", 5),
            ("suffix", 6),
            ("range", 7),
            ("pad", 8),
            ("fallback", 9),
            ("speakAs", 10),
        ];
        for &(prop, op) in cs_props {
            let g = mk_fn(
                scope,
                cb_cs_get,
                &format!("get {prop}"),
                0,
                pack_data(slot, op),
            );
            let s = mk_fn(
                scope,
                cb_cs_set,
                &format!("set {prop}"),
                1,
                pack_data(slot, op),
            );
            let k = v8_str(scope, prop);
            let mut desc = v8::PropertyDescriptor::new_from_get_set(g.into(), s.into());
            desc.set_enumerable(true);
            desc.set_configurable(true);
            let _ = csr_proto.define_property(scope, k.into(), &desc);
        }
    }

    // 4b. CSSRuleList.prototype + MediaList.prototype
    if let Some(rl_proto) = get_prop(scope, global, "CSSRuleList")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let g_len = mk_fn(scope, cb_list_op, "get length", 0, pack_data(slot, 1));
        let lk = v8_str(scope, "length");
        let mut d_len =
            v8::PropertyDescriptor::new_from_get_set(g_len.into(), v8::undefined(scope).into());
        d_len.set_enumerable(true);
        d_len.set_configurable(true);
        let _ = rl_proto.define_property(scope, lk.into(), &d_len);
        let f_item = mk_fn(scope, cb_list_op, "item", 1, pack_data(slot, 2));
        def_proto_fn(scope, rl_proto, "item", f_item);
    }
    if let Some(ml_proto) = get_prop(scope, global, "MediaList")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let g_len = mk_fn(scope, cb_media_list_op, "get length", 0, pack_data(slot, 0));
        let lk = v8_str(scope, "length");
        let mut dl =
            v8::PropertyDescriptor::new_from_get_set(g_len.into(), v8::undefined(scope).into());
        dl.set_enumerable(true);
        dl.set_configurable(true);
        let _ = ml_proto.define_property(scope, lk.into(), &dl);

        let g_mt = mk_fn(
            scope,
            cb_media_list_op,
            "get mediaText",
            0,
            pack_data(slot, 2),
        );
        let s_mt = mk_fn(
            scope,
            cb_media_list_op,
            "set mediaText",
            1,
            pack_data(slot, 3),
        );
        let mtk = v8_str(scope, "mediaText");
        let mut dmt = v8::PropertyDescriptor::new_from_get_set(g_mt.into(), s_mt.into());
        dmt.set_enumerable(true);
        dmt.set_configurable(true);
        let _ = ml_proto.define_property(scope, mtk.into(), &dmt);

        for (name, arity, op) in [
            ("item", 1, 1),
            ("appendMedium", 1, 4),
            ("deleteMedium", 1, 5),
            ("toString", 0, 2),
        ] {
            let f = mk_fn(scope, cb_media_list_op, name, arity, pack_data(slot, op));
            def_proto_fn(scope, ml_proto, name, f);
        }
    }

    // 5. CSSStyleSheet.prototype methods + accessors
    if let Some(cs_proto) = get_prop(scope, global, "CSSStyleSheet")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let sheet_methods: &[(&str, i32, i32)] = &[
            ("_cssomChanged", 0, 0),
            ("insertRule", 2, 1),
            ("deleteRule", 1, 2),
            ("addRule", 3, 3),
            ("removeRule", 1, 4),
            ("replaceSync", 1, 5),
            ("replace", 1, 6),
        ];
        for &(name, arity, op) in sheet_methods {
            let f = mk_fn(scope, cb_sheet_method, name, arity, pack_data(slot, op));
            def_proto_fn(scope, cs_proto, name, f);
        }
        let g_cr = mk_fn(
            scope,
            cb_sheet_method,
            "get cssRules",
            0,
            pack_data(slot, 7),
        );
        let k_cr = v8_str(scope, "cssRules");
        let mut d_cr =
            v8::PropertyDescriptor::new_from_get_set(g_cr.into(), v8::undefined(scope).into());
        d_cr.set_enumerable(true);
        d_cr.set_configurable(true);
        let _ = cs_proto.define_property(scope, k_cr.into(), &d_cr);

        let g_r = mk_fn(scope, cb_sheet_method, "get rules", 0, pack_data(slot, 8));
        let k_r = v8_str(scope, "rules");
        let mut d_r =
            v8::PropertyDescriptor::new_from_get_set(g_r.into(), v8::undefined(scope).into());
        d_r.set_enumerable(true);
        d_r.set_configurable(true);
        let _ = cs_proto.define_property(scope, k_r.into(), &d_r);
    }

    // 6. Global helpers
    let f_parse = mk_fn(
        scope,
        cb_global_helper,
        "__cssParseRules",
        2,
        pack_data(slot, 0),
    );
    let f_set = mk_fn(
        scope,
        cb_global_helper,
        "__cssSetRules",
        2,
        pack_data(slot, 1),
    );
    let f_ml = mk_fn(
        scope,
        cb_global_helper,
        "__diting_makeMediaList",
        1,
        pack_data(slot, 2),
    );
    set_prop(scope, global, "__cssParseRules", f_parse.into());
    set_prop(scope, global, "__cssSetRules", f_set.into());
    super::dom_shims_d1c::install_hidden_val(scope, global, "__diting_makeMediaList", f_ml.into());

    // Install strict `CSS.supports` wrapper + Cluster 1 live state hooks + CSSTransition support.
    super::cssom_sheets_d1h::install_css_and_state_hooks(scope, global);
    super::anim_interp_d2::install_css_transition_support(scope, global);
}

pub(crate) fn check_css_sheet_arity(
    scope: &mut v8::PinScope<'_, '_>,
    rv: &mut ReturnValue<'_>,
    argc: i32,
    op: i32,
) -> bool {
    match op {
        0 => super::finalize_ladders::check_min_args(scope, argc, 1, "CSSStyleSheet", "insertRule"),
        1 => super::finalize_ladders::check_min_args(scope, argc, 1, "CSSStyleSheet", "deleteRule"),
        2 => super::finalize_ladders::check_min_args_promise(
            scope,
            rv,
            argc,
            1,
            "CSSStyleSheet",
            "replace",
        ),
        3 => {
            super::finalize_ladders::check_min_args(scope, argc, 1, "CSSStyleSheet", "replaceSync")
        }
        _ => true,
    }
}
