//! `CSSCounterStyleRule`, `CSSStyleSheet`, `CSSRuleList`, `MediaList`, and
//! installer for `css_rules.rs`.

use super::css_rules::{
    as_rule_list, build_rule, call_method, css_priv, detach_rule_tree, get_rec, make_media_list,
    normalize_media_query, notify_sheet_changed, parse_rule_list, set_sheet_rules,
    sync_rule_list_wrapper_from, unpack_op, unpack_slot, PRIV_MEDIALIST_ITEMS,
    PRIV_RULELIST_BACKING,
};
use super::css_rules_parse::{
    cs_validate_descriptor, is_cs_ident, parse_media_query_list, scan_css, split_top,
};
pub(crate) use super::css_rules_sheet_install::check_css_sheet_arity;
pub use super::css_rules_sheet_install::install_css_rules;
use super::cssom_sheets::{
    cache_append_sheet_rule, cache_invalidate_sheet, cache_store_sheet, sheet_owner_ext_key,
    sheet_priv, sync_sheet_cascade_notify, sync_sheet_cascade_notify_flags,
};
use crate::webidl::core::convert::{throw_dom_exception, throw_type_error};
use crate::webidl::core::v8_util::{
    as_arr, as_obj, idx_obj, idx_str_lossy, prop_arr, prop_bool, prop_obj, prop_str_lossy,
    prop_u32, set_prop_i32, set_prop_str, webidl_cb,
};
use crate::webidl::fetch::blob_form::{get_prop, v8_str};
use v8::Local;

pub(crate) fn sheet_owner_window<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    sheet_v: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    let sh = as_obj(sheet_v)?;
    let doc = get_prop(scope, sh, "_ownerDoc")
        .filter(|v| v.is_object() && !v.is_null())
        .and_then(as_obj)
        .or_else(|| {
            get_prop(scope, sh, "_ctorDoc")
                .filter(|v| v.is_object() && !v.is_null())
                .and_then(as_obj)
        })
        .or_else(|| {
            get_prop(scope, sh, "ownerNode")
                .filter(|v| v.is_object() && !v.is_null())
                .and_then(as_obj)
                .and_then(|on| {
                    get_prop(scope, on, "ownerDocument")
                        .or_else(|| get_prop(scope, on, "_ownerDoc"))
                        .filter(|v| v.is_object() && !v.is_null())
                        .and_then(as_obj)
                })
        })?;
    let win = get_prop(scope, doc, "defaultView")
        .filter(|v| v.is_object() && !v.is_null())
        .and_then(as_obj)
        .or_else(|| {
            get_prop(scope, doc, "_iframeEl")
                .and_then(as_obj)
                .and_then(|fe| get_prop(scope, fe, "contentWindow"))
                .filter(|v| v.is_object() && !v.is_null())
                .and_then(as_obj)
        })?;
    if win.strict_equals(global.into()) {
        None
    } else {
        Some(win)
    }
}

pub(crate) fn collect_sheet_ns_table(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
    sheet_v: Local<'_, v8::Value>,
) -> diting_dom::selector::NsTable {
    let mut default_ns: Option<String> = None;
    let mut prefixes: Vec<(String, String)> = Vec::new();
    if let Some(sh) = as_obj(sheet_v) {
        if let Some(rules) = prop_arr(scope, sh, "_rules") {
            let len = rules.length().min(4096);
            for i in 0..len {
                let Some(r) = rules.get_index(scope, i) else {
                    continue;
                };
                let Some(d) = get_rec(scope, global, slot, r) else {
                    continue;
                };
                if prop_str_lossy(scope, d, "kind").as_deref() == Some("namespace") {
                    let pfx = prop_str_lossy(scope, d, "prefix").unwrap_or_default();
                    let uri = prop_str_lossy(scope, d, "uri").unwrap_or_default();
                    if pfx.is_empty() {
                        default_ns = Some(uri);
                    } else {
                        prefixes.push((pfx, uri));
                    }
                }
            }
        }
    }
    diting_dom::selector::NsTable::from_strings(default_ns.as_deref(), &prefixes)
}

pub(crate) fn sync_media_list_indices(
    scope: &mut v8::PinScope<'_, '_>,
    ml: Local<'_, v8::Object>,
    items: Local<'_, v8::Array>,
) {
    let new_len = items.length();
    let old_len = prop_u32(scope, ml, "_mlSyncedLen").unwrap_or(0);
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

webidl_cb!(pub(crate) fn cb_cs_get(scope, args, mut rv) {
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
    if let Some(st) = prop_obj(scope, d, "style") {
        let kv = v8_str(scope, kebab);
        if let Some(v) = call_method(scope, st, "getPropertyValue", &[kv.into()]) {
            rv.set(v);
        }
    }
});

webidl_cb!(pub(crate) fn cb_cs_set(scope, args) {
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
            set_prop_str(scope, d, "prelude", &raw);
            notify_sheet_changed(scope, d);
        }
        return;
    }
    let Some(&kebab) = CS_KEBABS.get((op - 2) as usize) else {
        return;
    };
    if cs_validate_descriptor(kebab, &raw) {
        if let Some(st) = prop_obj(scope, d, "style") {
            let kv = v8_str(scope, kebab);
            let vv = v8_str(scope, &raw);
            let _ = call_method(scope, st, "setProperty", &[kv.into(), vv.into()]);
            notify_sheet_changed(scope, d);
        }
    }
});

const PRIV_HAS_IMP_NS: &str = "diting:sheet_has_imp_ns";

fn serialize_sheet_for_cascade(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    slot: i32,
    sheet: Local<v8::Object>,
    depth: u32,
) -> String {
    if depth > 16 || prop_bool(scope, sheet, "disabled") {
        return String::new();
    }
    let mut parts = Vec::new();
    if let Some(rules) = prop_arr(scope, sheet, "_rules") {
        for i in 0..rules.length() {
            let Some(r) = idx_obj(scope, rules, i) else {
                continue;
            };
            let imp_sheet = get_rec(scope, global, slot, r.into()).and_then(|rd| {
                let is_imp = get_prop(scope, rd, "kind")
                    .is_some_and(|v| v.to_rust_string_lossy(scope) == "import");
                if is_imp {
                    prop_obj(scope, rd, "importSheet")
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
                    let mt = prop_obj(scope, ish, "media")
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

webidl_cb!(pub(crate) fn cb_sheet_method(scope, args, mut rv) -> Option<()> {
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let slot = unpack_slot(packed);
    let op = unpack_op(packed);
    let global = scope.get_current_context().global(scope);
    let this = args.this();

    match op {
        0 => {
            cache_invalidate_sheet(scope, this);
            if let Some(parent_sh) = get_prop(scope, this, "parentStyleSheet")
                .filter(|v| v.is_object() && !v.is_null())
                .and_then(as_obj)
            {
                if !parent_sh.strict_equals(this.into()) {
                    let tr = v8::Boolean::new(scope, true);
                    crate::webidl::dom::dom_shims_core::install_hidden_val(
                        scope,
                        parent_sh,
                        "_cssomEdited",
                        tr.into(),
                    );
                    let _ = call_method(scope, parent_sh, "_cssomChanged", &[]);
                }
            }
            sync_sheet_cascade_notify(scope, global, this);
            if let Some(key) = sheet_owner_ext_key(scope, this) {
                let is_disabled = prop_bool(scope, this, "disabled");
                let is_edited = prop_bool(scope, this, "_cssomEdited");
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
                crate::document::ext_sheet_put(scope, &key, &payload);
                if is_edited && !is_disabled {
                    cache_store_sheet(scope, this, payload);
                }
            }
        }
        1 => {
            if prop_bool(scope, this, "_originDirty") {
                throw_dom_exception(
                    scope,
                    "Failed to execute 'insertRule' on 'CSSStyleSheet': Cannot access StyleSheet to insertRule",
                    "SecurityError",
                );
                return None;
            }
            if args.length() < 1 {
                throw_type_error(
                    scope,
                    "Failed to execute 'insertRule' on 'CSSStyleSheet': 1 argument required, but only 0 present.",
                );
                return None;
            }
            let rules = prop_arr(scope, this, "_rules")?;
            let text_js = args.get(0).to_string(scope)?;
            let idx = if args.get(1).is_undefined() {
                0u32
            } else {
                let v = args.get(1).uint32_value(scope)?;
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
                return None;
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
                return None;
            };
            let new_kind = get_rec(scope, global, slot, rule.into())
                .and_then(|d| get_prop(scope, d, "kind"))
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            if new_kind == "import" && prop_bool(scope, this, "_constructed") {
                throw_dom_exception(
                    scope,
                    "Failed to execute 'insertRule' on 'CSSStyleSheet': @import rules are not allowed in constructed stylesheets.",
                    "SyntaxError",
                );
                return None;
            }
            let imp_ns_pk = sheet_priv(scope, PRIV_HAS_IMP_NS);
            let known_imp_ns = this
                .get_private(scope, imp_ns_pk)
                .filter(|v| v.is_boolean())
                .map(|v| v.boolean_value(scope));
            let need_kind_scan = new_kind == "import"
                || new_kind == "namespace"
                || (idx < len && known_imp_ns.unwrap_or(true));
            if need_kind_scan {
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
                let has_any = last_import.is_some() || last_namespace.is_some();
                let _ = this.set_private(scope, imp_ns_pk, v8::Boolean::new(scope, has_any).into());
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
                    return None;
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
                    return None;
                }
            } else if len == 0 && known_imp_ns.is_none() {
                let _ = this.set_private(scope, imp_ns_pk, v8::Boolean::new(scope, false).into());
            }
            if new_kind == "style" {
                let sel = get_rec(scope, global, slot, rule.into())
                    .and_then(|d| get_prop(scope, d, "selector"))
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                if sel.contains('|') {
                    let mut declared_ns = Vec::new();
                    for i in 0..len {
                        if let Some(d) = rules
                            .get_index(scope, i)
                            .and_then(|x| get_rec(scope, global, slot, x))
                        {
                            if get_prop(scope, d, "kind")
                                .is_some_and(|v| v.to_rust_string_lossy(scope) == "namespace")
                            {
                                let p = prop_str_lossy(scope, d, "prefix").unwrap_or_default();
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
                        return None;
                    }
                }
            }
            if new_kind == "import" || new_kind == "namespace" {
                let _ = this.set_private(scope, imp_ns_pk, v8::Boolean::new(scope, true).into());
            }
            let iv = v8::Integer::new_from_unsigned(scope, idx);
            if idx == len {
                let _ = rules.set_index(scope, len, rule.into());
            } else {
                let zv = v8::Integer::new(scope, 0);
                let _ = call_method(
                    scope,
                    rules.into(),
                    "splice",
                    &[iv.into(), zv.into(), rule.into()],
                );
            }
            sync_rule_list_wrapper_from(scope, global, slot, rules, idx);
            let tr = v8::Boolean::new(scope, true);
            crate::webidl::dom::dom_shims_core::install_hidden_val(scope, this, "_cssomEdited", tr.into());
            let can_append_fast = idx == len
                && new_kind != "import"
                && !prop_bool(scope, this, "disabled")
                && get_prop(scope, this, "parentStyleSheet")
                    .is_none_or(|v| v.is_null_or_undefined());
            if can_append_fast {
                if let Some(key) = sheet_owner_ext_key(scope, this) {
                    let rule_css = get_prop(scope, rule, "cssText")
                        .map(|v| v.to_rust_string_lossy(scope))
                        .unwrap_or_default();
                    let has_anim_or_trans = rule_css
                        .as_bytes()
                        .windows(9)
                        .any(|w| w.eq_ignore_ascii_case(b"animation"))
                        || rule_css
                            .as_bytes()
                            .windows(10)
                            .any(|w| w.eq_ignore_ascii_case(b"transition"));
                    if has_anim_or_trans {
                        sync_sheet_cascade_notify_flags(scope, global, this, false, true);
                    }
                    let appended = cache_append_sheet_rule(scope, this, &rule_css);
                    let payload = match appended {
                        Some(p) => p,
                        None if len == 0 => {
                            let p = format!("\u{0002}{rule_css}");
                            cache_store_sheet(scope, this, p.clone());
                            p
                        }
                        None => {
                            let p = format!(
                                "\u{0002}{}",
                                serialize_sheet_for_cascade(scope, global, slot, this, 0)
                            );
                            cache_store_sheet(scope, this, p.clone());
                            p
                        }
                    };
                    crate::document::ext_sheet_put(scope, &key, &payload);
                } else {
                    sync_sheet_cascade_notify(scope, global, this);
                }
            } else {
                let _ = call_method(scope, this, "_cssomChanged", &[]);
            }
            rv.set(iv.into());
        }
        2 => {
            if prop_bool(scope, this, "_originDirty") {
                throw_dom_exception(
                    scope,
                    "Failed to execute 'deleteRule' on 'CSSStyleSheet': Cannot access StyleSheet to deleteRule",
                    "SecurityError",
                );
                return None;
            }
            if args.length() < 1 {
                throw_type_error(
                    scope,
                    "Failed to execute 'deleteRule' on 'CSSStyleSheet': 1 argument required, but only 0 present.",
                );
                return None;
            }
            let rules = prop_arr(scope, this, "_rules")?;
            let idx = args.get(0).uint32_value(scope)?;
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
                return None;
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
                    return None;
                }
            }
            let iv = v8::Integer::new_from_unsigned(scope, idx);
            let one = v8::Integer::new(scope, 1);
            let _ = call_method(scope, rules.into(), "splice", &[iv.into(), one.into()]);
            if let Some(r) = removed {
                detach_rule_tree(scope, global, slot, r, 0);
            }
            sync_rule_list_wrapper_from(scope, global, slot, rules, idx);
            let tr = v8::Boolean::new(scope, true);
            crate::webidl::dom::dom_shims_core::install_hidden_val(scope, this, "_cssomEdited", tr.into());
            let _ = call_method(scope, this, "_cssomChanged", &[]);
        }
        3 => {
            let sel = args.get(0).to_rust_string_lossy(scope);
            let sty = args.get(1).to_rust_string_lossy(scope);
            let rule_s = v8_str(scope, &format!("{sel} {{ {sty} }}"));
            let idx_v = if args.get(2).is_undefined() {
                let len = prop_arr(scope, this, "_rules")
                    .map(|a| a.length())
                    .unwrap_or(0);
                v8::Integer::new_from_unsigned(scope, len).into()
            } else {
                args.get(2)
            };
            if call_method(scope, this, "insertRule", &[rule_s.into(), idx_v]).is_some() {
                rv.set_int32(-1);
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
                return None;
            }
            // CSSOM §6.2: `replaceSync`/`replace` only allowed on constructed stylesheets.
            let is_constructed = prop_bool(scope, this, "_constructed");
            if !is_constructed {
                throw_dom_exception(
                    scope,
                    "Failed to execute 'replaceSync' on 'CSSStyleSheet': Can't call replaceSync on non-constructed CSSStyleSheets.",
                    "NotAllowedError",
                );
                return None;
            }
            let text_js = args.get(0).to_string(scope)?;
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
            if let Some(old_rules) = prop_arr(scope, this, "_rules") {
                for i in 0..old_rules.length() {
                    if let Some(old_r) = old_rules.get_index(scope, i) {
                        detach_rule_tree(scope, global, slot, old_r, 0);
                    }
                }
            }
            set_sheet_rules(scope, global, slot, this, filtered);
            let imp_ns_pk = sheet_priv(scope, PRIV_HAS_IMP_NS);
            let _ = this.delete_private(scope, imp_ns_pk);
            let tr = v8::Boolean::new(scope, true);
            crate::webidl::dom::dom_shims_core::install_hidden_val(scope, this, "_cssomEdited", tr.into());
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
            if let Some(pc) = prop_obj(scope, global, "Promise") {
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
            if prop_bool(scope, this, "_originDirty") {
                throw_dom_exception(
                    scope,
                    "Failed to read the 'cssRules' property from 'CSSStyleSheet': Cannot access rules",
                    "SecurityError",
                );
                return None;
            }
            let rules = prop_arr(scope, this, "_rules").unwrap_or_else(|| v8::Array::new(scope, 0));
            let rl = as_rule_list(scope, global, slot, rules);
            rv.set(rl);
        }
        8 => {
            if prop_bool(scope, this, "_originDirty") {
                throw_dom_exception(
                    scope,
                    "Failed to read the 'rules' property from 'CSSStyleSheet': Cannot access rules",
                    "SecurityError",
                );
                return None;
            }
            if let Some(v) = get_prop(scope, this, "cssRules") {
                rv.set(v);
            }
        }
        _ => {}
    }
});

webidl_cb!(pub(crate) fn cb_list_op(scope, args, mut rv) -> Option<()> {
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let op = unpack_op(packed);
    let this = args.this();

    if op == 0 {
        if args.length() < 1 {
            throw_type_error(
                scope,
                "Failed to execute 'item' on 'CSSRuleList': 1 argument required, but only 0 present.",
            );
            return None;
        }
        let idx = args.get(0).uint32_value(scope)?;
        if let Some(arr) = as_arr(Local::<v8::Value>::from(this)) {
            if idx < arr.length() {
                if let Some(v) = arr.get_index(scope, idx) {
                    rv.set(v);
                    return None;
                }
            }
        }
        rv.set_null();
        return None;
    }

    let pk_back = css_priv(scope, PRIV_RULELIST_BACKING);
    let Some(arr) = this.get_private(scope, pk_back).and_then(as_arr) else {
        throw_type_error(scope, "Illegal invocation");
        return None;
    };
    if op == 1 {
        rv.set(v8::Integer::new_from_unsigned(scope, arr.length()).into());
    } else {
        if args.length() < 1 {
            throw_type_error(
                scope,
                "Failed to execute 'item' on 'CSSRuleList': 1 argument required, but only 0 present.",
            );
            return None;
        }
        let k = args.get(0).uint32_value(scope)?;
        if k < arr.length() {
            if let Some(v) = arr.get_index(scope, k) {
                rv.set(v);
                return None;
            }
        }
        rv.set_null();
    }
});

webidl_cb!(pub(crate) fn cb_media_list_op(scope, args, mut rv) -> Option<()> {
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let op = unpack_op(packed);
    let pk_ml = css_priv(scope, PRIV_MEDIALIST_ITEMS);
    let Some(items) = args.this().get_private(scope, pk_ml).and_then(as_arr) else {
        crate::webidl::core::convert::illegal_invocation(scope);
        return None;
    };
    match op {
        0 => rv.set(v8::Integer::new_from_unsigned(scope, items.length()).into()),
        1 => {
            if args.length() < 1 {
                throw_type_error(
                    scope,
                    "Failed to execute 'item' on 'MediaList': 1 argument required, but only 0 present.",
                );
                return None;
            }
            let idx = args.get(0).uint32_value(scope).unwrap_or(u32::MAX);
            if idx < items.length() {
                if let Some(v) = items.get_index(scope, idx) {
                    if !v.is_null_or_undefined() {
                        rv.set(v);
                        return None;
                    }
                }
            }
            rv.set_null();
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
            set_prop_i32(scope, items.into(), "length", 0);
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
                return None;
            }
            let raw = args.get(0).to_rust_string_lossy(scope);
            if raw.trim().is_empty() {
                return None;
            }
            // CSSOM §3.2: "parse a media query" returns null if >1 query (comma list) -> no-op.
            let segs = split_top(&raw, ',');
            if segs.len() > 1 {
                return None;
            }
            let norm = normalize_media_query(&segs[0]);
            // CSSOM §3.2: dedup existing identical media queries on `appendMedium`.
            for i in 0..items.length() {
                if idx_str_lossy(scope, items, i).as_deref() == Some(norm.as_str()) {
                    return None;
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
                return None;
            }
            let raw = args.get(0).to_rust_string_lossy(scope);
            let segs = split_top(&raw, ',');
            if raw.trim().is_empty() || segs.len() > 1 {
                return None;
            }
            let target = normalize_media_query(&segs[0]);
            let mut deleted = false;
            for i in (0..items.length()).rev() {
                if idx_str_lossy(scope, items, i).as_deref() == Some(target.as_str()) {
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
});

webidl_cb!(pub(crate) fn cb_global_helper(scope, args, mut rv) {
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
});
