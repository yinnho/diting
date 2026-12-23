//! Native WebIDL `css_rules` implementation.
//! Replaces `crates/diting_js/js/css_rules.js`.
//!
//! Covers:
//! - WeakMap-backed `CSSRule` hierarchy (`CSSGroupingRule`, `CSSConditionRule`,
//!   `CSSStyleRule`, `CSSMediaRule`, `CSSSupportsRule`, `CSSContainerRule`,
//!   `CSSLayerBlockRule`, `CSSScopeRule`, `CSSStartingStyleRule`, `CSSPageRule`,
//!   `CSSKeyframesRule`, `CSSKeyframeRule`, `CSSFontFaceRule`, `CSSImportRule`,
//!   `CSSNamespaceRule`, `CSSPropertyRule`, `CSSCounterStyleRule`, `CSSLayerStatementRule`)
//! - `CSSRule` constants, `cssText` Chrome serialization, nested `insertRule`/`deleteRule`
//! - `CSSCounterStyleRule` 11 rw descriptors + Chrome 145 validation
//! - `CSSStyleSheet.prototype.{_cssomChanged, insertRule, deleteRule, addRule, removeRule,
//!   replaceSync, replace, cssRules, rules}`
//! - `globalThis.__cssParseRules` and `globalThis.__cssSetRules`

use super::css_rules_keyframes::{
    build_keyframe, parse_import_layer_name_strict, sync_keyframes_indices,
    validate_and_norm_key_text, validate_and_norm_selector_via_op,
};
use super::css_rules_parse::{
    collapse_ws, cs_valid_decl_head, escape_css_string, has_named_ns_prefix,
    is_valid_selector_text, norm_condition, norm_selector, parse_and_normalize_media_query,
    parse_at_head, parse_container_conditions, parse_import_parts, parse_media_query_list,
    parse_namespace_strict, quote_urls, scan_css, serialize_keyframes_name, split_top, CssItem,
    CS_ORDER,
};
use super::css_rules_sheet::{
    cb_cs_get, cb_cs_set, cb_global_helper, cb_list_op, cb_media_list_op, cb_sheet_method,
    sync_media_list_indices,
};
use crate::webidl::core::convert::throw_dom_exception;
use crate::webidl::core::v8_helpers::rv_opt;
pub(crate) use crate::webidl::core::v8_util::{pack_data, unpack_op, unpack_slot};
use crate::webidl::fetch::blob_form::{get_prop, set_prop, v8_str};
use v8::Local;

pub(crate) use crate::webidl::core::v8_util::mk_i32_fn as mk_fn;
use crate::webidl::core::v8_util::{
    as_fn, as_obj, idx_obj, prop_arr, prop_obj, prop_str_lossy, prop_u32, set_prop_i32,
    set_prop_str, webidl_cb,
};

crate::webidl::core::v8_util::ext_refs!(=>
    cb_rule_get, cb_rule_set, cb_cs_get, cb_cs_set, cb_sheet_method, cb_list_op,
    cb_media_list_op, cb_global_helper,
);

const PRIV_RULE_REC: &str = "diting:css_rule_rec";
const PRIV_RULELIST_REV: &str = "diting:css_rulelist_rev";
pub(crate) const PRIV_RULELIST_BACKING: &str = "diting:css_rulelist_backing";
pub(crate) const PRIV_MEDIALIST_ITEMS: &str = "diting:css_medialist_items";
const PRIV_LIST_ITEM_FN: &str = "diting:css_list_item_fn";

pub(crate) fn css_priv<'s>(scope: &mut v8::PinScope<'s, '_>, name: &str) -> Local<'s, v8::Private> {
    let k = v8_str(scope, name);
    v8::Private::for_api(scope, Some(k))
}

pub(crate) fn get_rec<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    _global: Local<'_, v8::Object>,
    _slot: i32,
    rule: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    let ro = as_obj(rule)?;
    let pk = css_priv(scope, PRIV_RULE_REC);
    ro.get_private(scope, pk).and_then(as_obj)
}

pub(crate) use crate::webidl::fetch::blob_form::call_method;

pub(crate) fn make_decl<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    text: &str,
    parent_rule: Local<'s, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    super::css_decl::helpers::make_rule_decl(scope, global, text, parent_rule)
}

fn make_decl_kind<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    text: &str,
    parent_rule: Local<'_, v8::Object>,
    rule_kind: &str,
) -> Option<Local<'s, v8::Object>> {
    super::css_decl::create_rule_decl_fast(scope, global, text, parent_rule, rule_kind)
}

fn ensure_rule_style<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    rule: Local<'_, v8::Object>,
    d: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    if let Some(st) = prop_obj(scope, d, "style") {
        return Some(st);
    }
    let raw_v = get_prop(scope, d, "rawStyle").filter(|v| v.is_string())?;
    let raw_s = raw_v.to_rust_string_lossy(scope);
    let rk = prop_str_lossy(scope, d, "ruleKind").unwrap_or_else(|| "style-ext".to_string());
    let st = make_decl_kind(scope, global, &raw_s, rule, &rk)?;
    set_prop(scope, d, "style", st.into());
    let rsk = v8_str(scope, "rawStyle");
    let _ = d.delete(scope, rsk.into());
    Some(st)
}

fn decl_text(scope: &mut v8::PinScope<'_, '_>, style: Local<v8::Object>) -> String {
    let raw = prop_str_lossy(scope, style, "cssText").unwrap_or_default();
    quote_urls(&raw)
}

fn attach_list_item<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    arr: Local<'s, v8::Array>,
    slot: i32,
) -> Local<'s, v8::Array> {
    let pk = css_priv(scope, PRIV_LIST_ITEM_FN);
    let f_val: Local<v8::Value> =
        if let Some(cached) = global.get_private(scope, pk).filter(|v| v.is_function()) {
            cached
        } else {
            let f = mk_fn(scope, cb_list_op, "item", 1, pack_data(slot, 0));
            let _ = global.set_private(scope, pk, f.into());
            f.into()
        };
    let k = v8_str(scope, "item");
    let _ = arr.define_own_property(scope, k.into(), f_val, v8::PropertyAttribute::DONT_ENUM);
    arr
}

fn sync_rule_list_obj_from(
    scope: &mut v8::PinScope<'_, '_>,
    o: Local<'_, v8::Object>,
    rules: Local<'_, v8::Array>,
    start_idx: u32,
) {
    let new_len = rules.length();
    let old_len = prop_u32(scope, rules.into(), "_rlSyncedLen").unwrap_or(0);
    let from = start_idx.min(old_len);
    for i in from..new_len {
        if let Some(el) = rules.get_index(scope, i) {
            let _ = o.set_index(scope, i, el);
        }
    }
    for j in new_len..old_len {
        let _ = o.delete_index(scope, j);
    }
    if old_len != new_len {
        let lv = v8::Integer::new_from_unsigned(scope, new_len);
        let lk = v8_str(scope, "_rlSyncedLen");
        let _ = rules.define_own_property(
            scope,
            lk.into(),
            lv.into(),
            v8::PropertyAttribute::DONT_ENUM,
        );
    }
}

pub(crate) fn sync_rule_list_wrapper_from(
    scope: &mut v8::PinScope<'_, '_>,
    _global: Local<'_, v8::Object>,
    _slot: i32,
    rules: Local<'_, v8::Array>,
    start_idx: u32,
) {
    let pk = css_priv(scope, PRIV_RULELIST_REV);
    if let Some(o) = rules.get_private(scope, pk).and_then(as_obj) {
        sync_rule_list_obj_from(scope, o, rules, start_idx);
    }
}

pub(crate) fn sync_rule_list_wrapper(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
    rules: Local<'_, v8::Array>,
) {
    sync_rule_list_wrapper_from(scope, global, slot, rules, 0);
}

pub(crate) fn as_rule_list<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    _slot: i32,
    rules: Local<'s, v8::Array>,
) -> Local<'s, v8::Value> {
    let pk = css_priv(scope, PRIV_RULELIST_REV);
    if let Some(existing) = rules.get_private(scope, pk).and_then(as_obj) {
        let old_len = prop_u32(scope, rules.into(), "_rlSyncedLen").unwrap_or(u32::MAX);
        if old_len != rules.length() {
            sync_rule_list_obj_from(scope, existing, rules, 0);
        }
        return existing.into();
    }
    let Some(proto) = prop_obj(scope, global, "CSSRuleList")
        .and_then(|c| get_prop(scope, c, "prototype"))
        .filter(|v| v.is_object())
    else {
        return rules.into();
    };
    let o = v8::Object::with_prototype_and_properties(scope, proto, &[], &[]);
    let pk_back = css_priv(scope, PRIV_RULELIST_BACKING);
    let _ = o.set_private(scope, pk_back, rules.into());
    let _ = rules.set_private(scope, pk, o.into());
    sync_rule_list_obj_from(scope, o, rules, 0);
    o.into()
}

pub(crate) use super::css_rules_sheet::{collect_sheet_ns_table, sheet_owner_window};

pub(super) fn mk_rule<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    _slot: i32,
    cls_name: &str,
    data: Local<'s, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let realm_win =
        get_prop(scope, data, "sheet").and_then(|sh| sheet_owner_window(scope, global, sh));
    let ctor = realm_win
        .and_then(|w| prop_obj(scope, w, cls_name))
        .or_else(|| prop_obj(scope, global, cls_name))
        .or_else(|| prop_obj(scope, global, "CSSRule"))?;
    let proto = get_prop(scope, ctor, "prototype")?;
    let r = v8::Object::with_prototype_and_properties(scope, proto, &[], &[]);
    let pk = css_priv(scope, PRIV_RULE_REC);
    let _ = r.set_private(scope, pk, data.into());
    Some(r)
}

const MAX_CSS_RULE_DEPTH: usize = 64;

fn is_in_style_ctx(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
    parent: Local<'_, v8::Value>,
) -> bool {
    let mut cur_p = parent;
    for _ in 0..16 {
        if !cur_p.is_object() || cur_p.is_null() {
            break;
        }
        let Some(pd) = get_rec(scope, global, slot, cur_p) else {
            break;
        };
        let pk = prop_str_lossy(scope, pd, "kind").unwrap_or_default();
        if pk == "style" {
            return true;
        }
        cur_p = get_prop(scope, pd, "parent").unwrap_or_else(|| v8::null(scope).into());
    }
    false
}

pub(crate) fn build_rule<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    slot: i32,
    item: &CssItem,
    parent: Local<'s, v8::Value>,
    sheet: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    let ns_tbl = collect_sheet_ns_table(scope, global, slot, sheet);
    build_rule_rec_ns(scope, global, slot, item, parent, sheet, 0, Some(&ns_tbl))
}

fn build_rule_rec<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    slot: i32,
    item: &CssItem,
    parent: Local<'s, v8::Value>,
    sheet: Local<'s, v8::Value>,
    depth: usize,
) -> Option<Local<'s, v8::Object>> {
    build_rule_rec_ns(scope, global, slot, item, parent, sheet, depth, None)
}

#[allow(clippy::too_many_arguments)] // CSSOM rule record builder taking V8 scope, sheet, rule metadata, and namespaces
fn build_rule_rec_ns<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    slot: i32,
    item: &CssItem,
    parent: Local<'s, v8::Value>,
    sheet: Local<'s, v8::Value>,
    depth: usize,
    ns_tbl: Option<&diting_dom::selector::NsTable>,
) -> Option<Local<'s, v8::Object>> {
    if depth >= MAX_CSS_RULE_DEPTH || item.head.is_empty() {
        return None;
    }
    if !item.head.starts_with('@') {
        if !item.block {
            return None;
        }
        if !is_valid_selector_text(&item.head) {
            return None;
        }
        let has_ns = ns_tbl.is_some_and(|t| !t.is_empty());
        let sel = if has_ns {
            diting_dom::selector::parse_and_serialize_cssom_selector_with_ns(&item.head, ns_tbl)
                .filter(|s| !s.is_empty())
        } else {
            super::css_dom::fast_simple_canonical_selector(&item.head)
                .or_else(|| validate_and_norm_selector_via_op(scope, global, &item.head))
        };
        let sel = match sel {
            Some(s) => s,
            None => {
                let in_style_ctx = is_in_style_ctx(scope, global, slot, parent);
                if !(in_style_ctx
                    || item.head.contains('&')
                    || (!has_ns && has_named_ns_prefix(&item.head)))
                {
                    return None;
                }
                norm_selector(&item.head)
            }
        };
        let data = v8::Object::new(scope);
        let kind_v = v8_str(scope, "style");
        let sel_v = v8_str(scope, &sel);
        let kids = attach_list_item(scope, global, v8::Array::new(scope, 0), slot);
        set_prop(scope, data, "kind", kind_v.into());
        set_prop(scope, data, "selector", sel_v.into());
        set_prop(scope, data, "parent", parent);
        set_prop(scope, data, "sheet", sheet);
        set_prop(scope, data, "children", kids.into());
        let r = mk_rule(scope, global, slot, "CSSStyleRule", data)?;

        let inner = scan_css(&item.body);
        let first_block = inner.iter().position(|x| x.block).unwrap_or(inner.len());
        let own_str = inner[..first_block]
            .iter()
            .filter(|x| !x.block)
            .map(|x| x.head.as_str())
            .collect::<Vec<_>>()
            .join("; ");
        let is_constructed = as_obj(sheet)
            .and_then(|s| get_prop(scope, s, "_constructed"))
            .is_some_and(|v| v.boolean_value(scope));
        set_prop_str(scope, data, "rawStyle", &own_str);
        set_prop_str(
            scope,
            data,
            "ruleKind",
            if is_constructed { "style" } else { "style-ext" },
        );
        let mut idx = 0u32;
        let mut pending: Vec<String> = Vec::new();
        for x in &inner[first_block..] {
            if !x.block && !x.head.starts_with('@') {
                pending.push(x.head.clone());
                continue;
            }
            if !pending.is_empty() {
                let joined = pending.join("; ");
                pending.clear();
                let nd_data = v8::Object::new(scope);
                set_prop_str(scope, nd_data, "kind", "nested-declarations");
                set_prop(scope, nd_data, "parent", r.into());
                set_prop(scope, nd_data, "sheet", sheet);
                if let Some(nr) = mk_rule(scope, global, slot, "CSSNestedDeclarations", nd_data) {
                    if let Some(st) = make_decl_kind(scope, global, &joined, nr, "") {
                        set_prop(scope, nd_data, "style", st.into());
                    }
                    kids.set_index(scope, idx, nr.into());
                    idx += 1;
                }
            }
            if x.block {
                if let Some(c) = build_rule_rec(scope, global, slot, x, r.into(), sheet, depth + 1)
                {
                    kids.set_index(scope, idx, c.into());
                    idx += 1;
                }
            }
        }
        if !pending.is_empty() {
            let joined = pending.join("; ");
            let nd_data = v8::Object::new(scope);
            set_prop_str(scope, nd_data, "kind", "nested-declarations");
            set_prop(scope, nd_data, "parent", r.into());
            set_prop(scope, nd_data, "sheet", sheet);
            if let Some(nr) = mk_rule(scope, global, slot, "CSSNestedDeclarations", nd_data) {
                if let Some(st) = make_decl(scope, global, &joined, nr) {
                    set_prop(scope, nd_data, "style", st.into());
                }
                kids.set_index(scope, idx, nr.into());
            }
        }
        return Some(r);
    }

    let (name, rest) = parse_at_head(&item.head)?;
    if !item.block {
        match name.as_str() {
            "import" => {
                if depth > 0 {
                    return None;
                }
                let parts = parse_import_parts(&rest)?;
                let data = v8::Object::new(scope);
                let kv = v8_str(scope, "import");
                let hv = v8_str(scope, &parts.href);
                let rv = v8_str(scope, &rest);
                let mtv = v8_str(scope, &parts.media_text);
                set_prop(scope, data, "kind", kv.into());
                set_prop(scope, data, "href", hv.into());
                set_prop(scope, data, "rest", rv.into());
                set_prop(scope, data, "mediaInit", mtv.into());
                let lnv: Local<v8::Value> = match parts.layer_name {
                    Some(ref ln) => v8_str(scope, ln).into(),
                    None => v8::null(scope).into(),
                };
                set_prop(scope, data, "layerName", lnv);
                let stv: Local<v8::Value> = match parts.supports_text {
                    Some(ref st) => v8_str(scope, st).into(),
                    None => v8::null(scope).into(),
                };
                set_prop(scope, data, "supportsText", stv);
                set_prop(scope, data, "parent", parent);
                set_prop(scope, data, "sheet", sheet);
                return mk_rule(scope, global, slot, "CSSImportRule", data);
            }
            "charset" => return None,
            "namespace" => {
                if depth > 0 {
                    return None;
                }
                let (prefix, uri) = parse_namespace_strict(&rest)?;
                let data = v8::Object::new(scope);
                let kv = v8_str(scope, "namespace");
                let pv = v8_str(scope, &prefix);
                let uv = v8_str(scope, &uri);
                set_prop(scope, data, "kind", kv.into());
                set_prop(scope, data, "prefix", pv.into());
                set_prop(scope, data, "uri", uv.into());
                set_prop(scope, data, "parent", parent);
                set_prop(scope, data, "sheet", sheet);
                return mk_rule(scope, global, slot, "CSSNamespaceRule", data);
            }
            "layer" => {
                let names: Vec<String> = split_top(&rest, ',')
                    .into_iter()
                    .map(|x| x.trim().to_string())
                    .filter(|x| !x.is_empty())
                    .collect();
                let arr = v8::Array::new(scope, names.len() as i32);
                for (i, n) in names.iter().enumerate() {
                    let nv = v8_str(scope, n);
                    arr.set_index(scope, i as u32, nv.into());
                }
                let data = v8::Object::new(scope);
                set_prop_str(scope, data, "kind", "layerstmt");
                set_prop(scope, data, "names", arr.into());
                set_prop(scope, data, "parent", parent);
                set_prop(scope, data, "sheet", sheet);
                return mk_rule(scope, global, slot, "CSSLayerStatementRule", data);
            }
            _ => return None,
        }
    }

    if matches!(
        name.as_str(),
        "media" | "supports" | "container" | "layer" | "scope" | "starting-style" | "document"
    ) {
        let cls = match name.as_str() {
            "media" => "CSSMediaRule",
            "supports" => "CSSSupportsRule",
            "container" => "CSSContainerRule",
            "layer" => "CSSLayerBlockRule",
            "scope" => "CSSScopeRule",
            "starting-style" => "CSSStartingStyleRule",
            _ => "CSSRule",
        };
        let cond = if name == "layer" || name == "starting-style" {
            String::new()
        } else if name == "media" {
            parse_media_query_list(&rest).join(", ")
        } else if name == "supports" {
            collapse_ws(&rest)
        } else {
            norm_condition(&rest)
        };
        let layer_name = if name == "layer" { rest.as_str() } else { "" };
        let data = v8::Object::new(scope);
        let kv = v8_str(scope, &name);
        let cv = v8_str(scope, &cond);
        let nv = v8_str(scope, layer_name);
        let kids = attach_list_item(scope, global, v8::Array::new(scope, 0), slot);
        set_prop(scope, data, "kind", kv.into());
        set_prop(scope, data, "cond", cv.into());
        set_prop(scope, data, "name", nv.into());
        set_prop(scope, data, "parent", parent);
        set_prop(scope, data, "sheet", sheet);
        set_prop(scope, data, "children", kids.into());
        let r = mk_rule(scope, global, slot, cls, data)?;
        let in_style_ctx = is_in_style_ctx(scope, global, slot, parent);
        let mut idx = 0u32;
        let mut pending_decls: Vec<String> = Vec::new();
        let flush_nested =
            |sc: &mut v8::PinScope<'s, '_>, decls: &mut Vec<String>, idx_ref: &mut u32| {
                if decls.is_empty() {
                    return;
                }
                let joined = decls.join("; ");
                decls.clear();
                let nd_data = v8::Object::new(sc);
                set_prop_str(sc, nd_data, "kind", "nested-declarations");
                set_prop(sc, nd_data, "parent", r.into());
                set_prop(sc, nd_data, "sheet", sheet);
                if let Some(nr) = mk_rule(sc, global, slot, "CSSNestedDeclarations", nd_data) {
                    if let Some(st) = make_decl_kind(sc, global, &joined, nr, "") {
                        set_prop(sc, nd_data, "style", st.into());
                    }
                    kids.set_index(sc, *idx_ref, nr.into());
                    *idx_ref += 1;
                }
            };
        for x in &scan_css(&item.body) {
            if in_style_ctx && !x.block && !x.head.starts_with('@') {
                pending_decls.push(x.head.clone());
                continue;
            }
            flush_nested(scope, &mut pending_decls, &mut idx);
            if let Some(c) = build_rule_rec(scope, global, slot, x, r.into(), sheet, depth + 1) {
                kids.set_index(scope, idx, c.into());
                idx += 1;
            }
        }
        flush_nested(scope, &mut pending_decls, &mut idx);
        return Some(r);
    }

    if name == "page" {
        let inner = scan_css(&item.body);
        let decl_str = inner
            .iter()
            .filter(|x| !x.block)
            .map(|x| x.head.as_str())
            .collect::<Vec<_>>()
            .join("; ");
        let kids = attach_list_item(scope, global, v8::Array::new(scope, 0), slot);
        let data = v8::Object::new(scope);
        let kv = v8_str(scope, "page");
        let pv = v8_str(scope, &rest);
        set_prop(scope, data, "kind", kv.into());
        set_prop(scope, data, "prelude", pv.into());
        set_prop(scope, data, "parent", parent);
        set_prop(scope, data, "sheet", sheet);
        set_prop(scope, data, "children", kids.into());
        let r = mk_rule(scope, global, slot, "CSSPageRule", data)?;
        if let Some(st) = make_decl_kind(scope, global, &decl_str, r, "page") {
            set_prop(scope, data, "style", st.into());
        }
        let mut idx = 0u32;
        for x in &inner {
            if !x.block || !x.head.starts_with('@') {
                continue;
            }
            if let Some((m_name, _)) = parse_at_head(&x.head) {
                let m_data = v8::Object::new(scope);
                let mkv = v8_str(scope, "margin");
                let mnv = v8_str(scope, &m_name);
                set_prop(scope, m_data, "kind", mkv.into());
                set_prop(scope, m_data, "name", mnv.into());
                set_prop(scope, m_data, "parent", r.into());
                set_prop(scope, m_data, "sheet", sheet);
                if let Some(mr) = mk_rule(scope, global, slot, "CSSMarginRule", m_data) {
                    let m_decl_str = scan_css(&x.body)
                        .into_iter()
                        .filter(|y| !y.block)
                        .map(|y| y.head)
                        .collect::<Vec<_>>()
                        .join("; ");
                    if let Some(mst) = make_decl_kind(scope, global, &m_decl_str, mr, "") {
                        set_prop(scope, m_data, "style", mst.into());
                    }
                    kids.set_index(scope, idx, mr.into());
                    idx += 1;
                }
            }
        }
        return Some(r);
    }

    if name == "font-feature-values" {
        let data = v8::Object::new(scope);
        let kv = v8_str(scope, "font-feature-values");
        let pv = v8_str(scope, rest.trim());
        set_prop(scope, data, "kind", kv.into());
        set_prop(scope, data, "prelude", pv.into());
        set_prop(scope, data, "parent", parent);
        set_prop(scope, data, "sheet", sheet);
        super::css_state::populate_ffv_maps(scope, global, data, &item.body);
        return mk_rule(scope, global, slot, "CSSFontFeatureValuesRule", data);
    }

    if name == "property" {
        let parsed = diting_css::props_syntax::parse_at_property_rule(&rest, &item.body)?;
        let data = v8::Object::new(scope);
        let kv = v8_str(scope, "property");
        let pv = v8_str(scope, &parsed.name);
        let sv = v8_str(scope, &parsed.syntax);
        let iv = v8::Boolean::new(scope, parsed.inherits);
        let init_v: Local<v8::Value> = match &parsed.initial_value {
            Some(v) => v8_str(scope, v).into(),
            None => v8::null(scope).into(),
        };
        set_prop(scope, data, "kind", kv.into());
        set_prop(scope, data, "prelude", pv.into());
        set_prop(scope, data, "propSyntax", sv.into());
        set_prop(scope, data, "propInherits", iv.into());
        set_prop(scope, data, "propInitial", init_v);
        set_prop(scope, data, "parent", parent);
        set_prop(scope, data, "sheet", sheet);
        let r = mk_rule(scope, global, slot, "CSSPropertyRule", data)?;
        let ser_syn = diting_css::props_syntax::serialize_css_string(&parsed.syntax);
        let decl_str = match &parsed.initial_value {
            Some(init) => format!(
                "syntax: {ser_syn}; inherits: {}; initial-value: {init}",
                parsed.inherits
            ),
            None => format!("syntax: {ser_syn}; inherits: {}", parsed.inherits),
        };
        if let Some(st) = make_decl_kind(scope, global, &decl_str, r, "property") {
            set_prop(scope, data, "style", st.into());
        }
        return Some(r);
    }

    if matches!(
        name.as_str(),
        "font-face" | "counter-style" | "position-try" | "font-palette-values" | "view-transition"
    ) {
        let cls = match name.as_str() {
            "font-face" => "CSSFontFaceRule",
            "property" => "CSSPropertyRule",
            "counter-style" => "CSSCounterStyleRule",
            "position-try" => "CSSPositionTryRule",
            "font-palette-values" => "CSSFontPaletteValuesRule",
            _ => "CSSRule",
        };
        let heads: Vec<String> = scan_css(&item.body)
            .into_iter()
            .filter(|x| !x.block)
            .map(|x| x.head)
            .filter(|h| name != "counter-style" || cs_valid_decl_head(h))
            .collect();
        let decl_str = heads.join("; ");
        let data = v8::Object::new(scope);
        let kv = v8_str(scope, &name);
        let pv = v8_str(scope, &rest);
        set_prop(scope, data, "kind", kv.into());
        set_prop(scope, data, "prelude", pv.into());
        set_prop(scope, data, "parent", parent);
        set_prop(scope, data, "sheet", sheet);
        let r = mk_rule(scope, global, slot, cls, data)?;
        let decl_rk = match name.as_str() {
            "font-face" => "font-face",
            "property" => "property",
            "counter-style" => "counter-style",
            "font-palette-values" => "font-palette-values",
            _ => "",
        };
        if let Some(st) = make_decl_kind(scope, global, &decl_str, r, decl_rk) {
            set_prop(scope, data, "style", st.into());
        }
        return Some(r);
    }

    if name == "keyframes" {
        let kf_name = rest.trim_matches(|c| c == '"' || c == '\'');
        let data = v8::Object::new(scope);
        let kv = v8_str(scope, "keyframes");
        let nv = v8_str(scope, kf_name);
        let kids = attach_list_item(scope, global, v8::Array::new(scope, 0), slot);
        set_prop(scope, data, "kind", kv.into());
        set_prop(scope, data, "name", nv.into());
        set_prop(scope, data, "parent", parent);
        set_prop(scope, data, "sheet", sheet);
        set_prop(scope, data, "children", kids.into());
        let r = mk_rule(scope, global, slot, "CSSKeyframesRule", data)?;
        let mut idx = 0u32;
        for x in &scan_css(&item.body) {
            if !x.block {
                continue;
            }
            if let Some(k) = build_keyframe(scope, global, slot, x, r.into(), sheet) {
                kids.set_index(scope, idx, k.into());
                idx += 1;
            }
        }
        sync_keyframes_indices(scope, r, kids);
        return Some(r);
    }
    None
}

fn indent_lines(s: &str) -> String {
    s.split('\n')
        .map(|l| format!("  {l}"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn ser_kids(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    slot: i32,
    d_obj: Local<v8::Object>,
    depth: usize,
) -> (usize, String) {
    if depth >= MAX_CSS_RULE_DEPTH || scope.is_execution_terminating() {
        return (0, String::new());
    }
    let Some(arr) = prop_arr(scope, d_obj, "children") else {
        return (0, String::new());
    };
    let len = (arr.length() as usize).min(65_536);
    let mut parts = Vec::with_capacity(len.min(1_024));
    for i in 0..len as u32 {
        if (i & 0x3ff) == 0 && scope.is_execution_terminating() {
            break;
        }
        if let Some(k) = arr.get_index(scope, i) {
            parts.push(indent_lines(&serialize_rule_depth(
                scope,
                global,
                slot,
                k,
                depth + 1,
            )));
        }
    }
    (len, parts.join("\n"))
}

fn serialize_rule(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    slot: i32,
    rule: Local<v8::Value>,
) -> String {
    serialize_rule_depth(scope, global, slot, rule, 0)
}

fn serialize_rule_depth(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    slot: i32,
    rule: Local<v8::Value>,
    depth: usize,
) -> String {
    if depth >= MAX_CSS_RULE_DEPTH || scope.is_execution_terminating() {
        return String::new();
    }
    let Some(d) = get_rec(scope, global, slot, rule) else {
        return String::new();
    };
    let kind = prop_str_lossy(scope, d, "kind").unwrap_or_default();

    let format_group = |head: &str, len: usize, kids: &str| -> String {
        if len > 0 {
            format!("{head} {{\n{kids}\n}}")
        } else {
            format!("{head} {{\n}}")
        }
    };

    match kind.as_str() {
        "nested-declarations" => prop_obj(scope, d, "style")
            .map(|s| decl_text(scope, s))
            .unwrap_or_default(),
        "style" => {
            let sel = prop_str_lossy(scope, d, "selector").unwrap_or_default();
            let own = as_obj(rule)
                .and_then(|ro| ensure_rule_style(scope, global, ro, d))
                .map(|s| decl_text(scope, s))
                .unwrap_or_default();
            let (klen, kids) = ser_kids(scope, global, slot, d, depth);
            if klen == 0 {
                if own.is_empty() {
                    format!("{sel} {{ }}")
                } else {
                    format!("{sel} {{ {own} }}")
                }
            } else if own.is_empty() {
                format!("{sel} {{\n{kids}\n}}")
            } else {
                format!("{sel} {{\n{}\n{kids}\n}}", indent_lines(&own))
            }
        }
        "media" | "supports" | "container" | "scope" => {
            let cond = prop_str_lossy(scope, d, "cond").unwrap_or_default();
            let (klen, kids) = ser_kids(scope, global, slot, d, depth);
            format_group(&format!("@{kind} {cond}"), klen, &kids)
        }
        "starting-style" => {
            let (klen, kids) = ser_kids(scope, global, slot, d, depth);
            format_group("@starting-style", klen, &kids)
        }
        "layer" => {
            let name = prop_str_lossy(scope, d, "name").unwrap_or_default();
            let head = if name.is_empty() {
                "@layer".to_string()
            } else {
                format!("@layer {name}")
            };
            let (klen, kids) = ser_kids(scope, global, slot, d, depth);
            format_group(&head, klen, &kids)
        }
        "layerstmt" => {
            let mut names = Vec::new();
            if let Some(arr) = prop_arr(scope, d, "names") {
                for i in 0..arr.length().min(65_536) {
                    if (i & 0x3ff) == 0 && scope.is_execution_terminating() {
                        break;
                    }
                    if let Some(v) = arr.get_index(scope, i) {
                        names.push(v.to_rust_string_lossy(scope));
                    }
                }
            }
            format!("@layer {};", names.join(", "))
        }
        "import" => {
            let href = prop_str_lossy(scope, d, "href").unwrap_or_default();
            let mut out = format!("@import url(\"{}\")", escape_css_string(&href));
            if let Some(ln) = get_prop(scope, d, "layerName").filter(|v| v.is_string()) {
                let s = ln.to_rust_string_lossy(scope);
                if s.is_empty() {
                    out.push_str(" layer");
                } else {
                    out.push_str(&format!(" layer({s})"));
                }
            }
            if let Some(st) = get_prop(scope, d, "supportsText").filter(|v| v.is_string()) {
                let s = st.to_rust_string_lossy(scope);
                if !s.is_empty() {
                    out.push_str(&format!(" supports({s})"));
                }
            }
            let media_text = prop_obj(scope, d, "mediaObj")
                .and_then(|mo| get_prop(scope, mo, "mediaText"))
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_else(|| {
                    let init = prop_str_lossy(scope, d, "mediaInit").unwrap_or_default();
                    parse_media_query_list(&init).join(", ")
                });
            if !media_text.is_empty() {
                out.push(' ');
                out.push_str(&media_text);
            }
            out.push(';');
            out
        }
        "charset" => {
            let rest = prop_str_lossy(scope, d, "rest").unwrap_or_default();
            format!("@charset {rest};")
        }
        "namespace" => {
            let prefix = prop_str_lossy(scope, d, "prefix").unwrap_or_default();
            let uri = prop_str_lossy(scope, d, "uri").unwrap_or_default();
            if prefix.is_empty() {
                format!("@namespace url(\"{}\");", escape_css_string(&uri))
            } else {
                let mut esc_pfx = String::new();
                for c in prefix.chars() {
                    if c.is_ascii_alphanumeric() || c == '-' || c == '_' || !c.is_ascii() {
                        esc_pfx.push(c);
                    } else {
                        esc_pfx.push('\\');
                        esc_pfx.push(c);
                    }
                }
                format!("@namespace {esc_pfx} url(\"{}\");", escape_css_string(&uri))
            }
        }
        "keyframes" => {
            let name = prop_str_lossy(scope, d, "name").unwrap_or_default();
            let ser_name = serialize_keyframes_name(&name);
            let (klen, kids) = ser_kids(scope, global, slot, d, depth);
            if klen == 0 {
                format!("@keyframes {ser_name} {{ }}")
            } else {
                format!("@keyframes {ser_name} {{\n{kids}\n}}")
            }
        }
        "keyframe" => {
            let kt = prop_str_lossy(scope, d, "keyText").unwrap_or_default();
            let st = prop_obj(scope, d, "style")
                .map(|s| decl_text(scope, s))
                .unwrap_or_default();
            format!("{kt} {{ {st} }}")
        }
        "counter-style" => {
            let prelude = prop_str_lossy(scope, d, "prelude").unwrap_or_default();
            let mut parts = Vec::new();
            if let Some(st) = prop_obj(scope, d, "style") {
                for &k in CS_ORDER {
                    let kv = v8_str(scope, k);
                    if let Some(val) = call_method(scope, st, "getPropertyValue", &[kv.into()]) {
                        let vs = val.to_rust_string_lossy(scope);
                        if !vs.is_empty() {
                            parts.push(format!("{k}: {vs};"));
                        }
                    }
                }
            }
            if parts.is_empty() {
                format!("@counter-style {prelude} {{ }}")
            } else {
                format!("@counter-style {prelude} {{ {} }}", parts.join(" "))
            }
        }
        "margin" => {
            let name = prop_str_lossy(scope, d, "name").unwrap_or_default();
            let st = prop_obj(scope, d, "style")
                .map(|s| decl_text(scope, s))
                .unwrap_or_default();
            if st.is_empty() {
                format!("@{name} {{ }}")
            } else {
                format!("@{name} {{ {st} }}")
            }
        }
        "page" => {
            let prelude = prop_str_lossy(scope, d, "prelude").unwrap_or_default();
            let st = prop_obj(scope, d, "style")
                .map(|s| decl_text(scope, s))
                .unwrap_or_default();
            let (klen, kids) = ser_kids(scope, global, slot, d, depth);
            let head = if prelude.is_empty() {
                "@page".to_string()
            } else {
                format!("@page {prelude}")
            };
            if klen == 0 {
                if st.is_empty() {
                    format!("{head} {{ }}")
                } else {
                    format!("{head} {{ {st} }}")
                }
            } else if st.is_empty() {
                format!("{head} {{\n{kids}\n}}")
            } else {
                format!("{head} {{\n{}\n{kids}\n}}", indent_lines(&st))
            }
        }
        "property" => super::css_decl::helpers::serialize_at_property_rule_v8(scope, d),
        _ => {
            let prelude = prop_str_lossy(scope, d, "prelude").unwrap_or_default();
            let st = prop_obj(scope, d, "style")
                .map(|s| decl_text(scope, s))
                .unwrap_or_default();
            if prelude.is_empty() {
                format!("@{kind} {{ {st} }}")
            } else {
                format!("@{kind} {prelude} {{ {st} }}")
            }
        }
    }
}

pub(crate) fn notify_sheet_changed(scope: &mut v8::PinScope<'_, '_>, d: Local<v8::Object>) {
    if let Some(sh) = prop_obj(scope, d, "sheet") {
        let tr = v8::Boolean::new(scope, true);
        crate::webidl::dom::dom_shims_core::install_hidden_val(
            scope,
            sh,
            "_cssomEdited",
            tr.into(),
        );
        let _ = call_method(scope, sh, "_cssomChanged", &[]);
    }
}

pub(crate) fn normalize_media_query(raw: &str) -> String {
    parse_and_normalize_media_query(raw)
}

pub(crate) fn make_media_list<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    _slot: i32,
    text: &str,
) -> Local<'s, v8::Object> {
    let items_vec = parse_media_query_list(text);
    let arr = v8::Array::new(scope, items_vec.len() as i32);
    for (i, s) in items_vec.iter().enumerate() {
        let sv = v8_str(scope, s);
        arr.set_index(scope, i as u32, sv.into());
    }
    let ml_proto = prop_obj(scope, global, "MediaList")
        .and_then(|c| get_prop(scope, c, "prototype"))
        .filter(|v| v.is_object());
    let obj = if let Some(proto) = ml_proto {
        v8::Object::with_prototype_and_properties(scope, proto, &[], &[])
    } else {
        v8::Object::new(scope)
    };
    let pk_ml = css_priv(scope, PRIV_MEDIALIST_ITEMS);
    let _ = obj.set_private(scope, pk_ml, arr.into());
    sync_media_list_indices(scope, obj, arr);
    obj
}

fn get_container_conditions<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    d: Local<'s, v8::Object>,
) -> Local<'s, v8::Array> {
    if let Some(cached) = prop_arr(scope, d, "condList") {
        return cached;
    }
    let cond = prop_str_lossy(scope, d, "cond").unwrap_or_default();
    let parsed = parse_container_conditions(&cond);
    let arr = v8::Array::new(scope, parsed.len() as i32);
    let obj_ctor = prop_obj(scope, global, "Object");
    let freeze_fn = obj_ctor
        .and_then(|o| get_prop(scope, o, "freeze"))
        .and_then(as_fn);
    for (i, (name, query)) in parsed.iter().enumerate() {
        let entry = v8::Object::new(scope);
        let nv = v8_str(scope, name);
        let qv = v8_str(scope, query);
        set_prop(scope, entry, "name", nv.into());
        set_prop(scope, entry, "query", qv.into());
        if let (Some(oc), Some(ff)) = (obj_ctor, freeze_fn) {
            let _ = ff.call(scope, oc.into(), &[entry.into()]);
        }
        arr.set_index(scope, i as u32, entry.into());
    }
    if let (Some(oc), Some(ff)) = (obj_ctor, freeze_fn) {
        let _ = ff.call(scope, oc.into(), &[arr.into()]);
    }
    set_prop(scope, d, "condList", arr.into());
    arr
}

pub(crate) fn parse_rule_list<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    slot: i32,
    text: &str,
    sheet: Local<'s, v8::Value>,
) -> Local<'s, v8::Array> {
    let out = attach_list_item(scope, global, v8::Array::new(scope, 0), slot);
    let null_v = v8::null(scope);
    let mut idx = 0u32;
    let mut default_ns: Option<String> = None;
    let mut ns_prefixes: Vec<(String, String)> = Vec::new();
    let mut ns_allowed = true;
    for it in &scan_css(text) {
        let ns_tbl =
            diting_dom::selector::NsTable::from_strings(default_ns.as_deref(), &ns_prefixes);
        let ns_ref = (!ns_tbl.is_empty()).then_some(&ns_tbl);
        if let Some(r) = build_rule_rec_ns(scope, global, slot, it, null_v.into(), sheet, 0, ns_ref)
        {
            if let Some(d) = get_rec(scope, global, slot, r.into()) {
                match prop_str_lossy(scope, d, "kind").as_deref() {
                    Some("namespace") if ns_allowed => {
                        let pfx = prop_str_lossy(scope, d, "prefix").unwrap_or_default();
                        let uri = prop_str_lossy(scope, d, "uri").unwrap_or_default();
                        if pfx.is_empty() {
                            default_ns = Some(uri);
                        } else {
                            ns_prefixes.push((pfx, uri));
                        }
                    }
                    Some("import") | Some("charset") | Some("layerstmt") => {}
                    _ => {
                        ns_allowed = false;
                    }
                }
            }
            out.set_index(scope, idx, r.into());
            idx += 1;
        }
    }
    out
}

pub(crate) fn set_sheet_rules(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    slot: i32,
    sheet: Local<v8::Object>,
    rules: Local<v8::Array>,
) {
    let Some(dst) = prop_arr(scope, sheet, "_rules") else {
        return;
    };
    set_prop_i32(scope, dst.into(), "length", 0);
    let null_v = v8::null(scope);
    for i in 0..rules.length() {
        let Some(r) = rules.get_index(scope, i) else {
            continue;
        };
        if let Some(d) = get_rec(scope, global, slot, r) {
            set_prop(scope, d, "parent", null_v.into());
            set_prop(scope, d, "sheet", sheet.into());
        }
        dst.set_index(scope, i, r);
    }
    attach_list_item(scope, global, dst, slot);
    sync_rule_list_wrapper(scope, global, slot, dst);
}

// Rule getters (op in 0..24):
//  0: type
//  1: cssText
//  2: parentRule
//  3: parentStyleSheet
//  4: cssRules
//  5: selectorText (CSSStyleRule)
//  6: style
//  7: selectorText (CSSPageRule -> prelude)
//  8: keyText
//  9: name (CSSKeyframesRule / CSSLayerBlockRule)
// 10: media (CSSMediaRule)
// 11: conditionText
// 12: containerName
// 13: containerQuery
// 14: conditions
// 15: nameList (CSSLayerStatementRule)
// 16: href (CSSImportRule)
// 17: media (CSSImportRule)
// 18: styleSheet (CSSImportRule -> null)
// 19: layerName (CSSImportRule)
// 20: namespaceURI
// 21: prefix
// 22: name (CSSPropertyRule -> prelude)
// 23: syntax (CSSPropertyRule)
// 24: inherits (CSSPropertyRule)
// 25: initialValue (CSSPropertyRule)
webidl_cb!(pub(crate) fn cb_rule_get(scope, args, mut rv) {
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let slot = unpack_slot(packed);
    let op = unpack_op(packed);
    let global = scope.get_current_context().global(scope);
    let this = args.this();

    let Some(d) = get_rec(scope, global, slot, this.into()) else {
        crate::webidl::core::convert::throw_type_error(scope, "Illegal invocation");
        return;
    };
    if (22..=25).contains(&op) {
        let kind = prop_str_lossy(scope, d, "kind").unwrap_or_default();
        if kind != "property" {
            crate::webidl::core::convert::throw_type_error(scope, "Illegal invocation");
            return;
        }
    }

    if op == 18 {
        let out = super::css_state::get_or_build_import_sheet(scope, global, slot, this, d);
        rv.set(out);
        return;
    }

    match op {
        0 => {
            let kind = prop_str_lossy(scope, d, "kind").unwrap_or_default();
            let code = match kind.as_str() {
                "style" => 1,
                "charset" => 2,
                "import" => 3,
                "media" => 4,
                "font-face" => 5,
                "page" => 6,
                "keyframes" => 7,
                "keyframe" => 8,
                "margin" => 9,
                "namespace" => 10,
                "counter-style" => 11,
                "supports" => 12,
                "font-feature-values" => 14,
                _ => 0,
            };
            rv.set_int32(code);
        }
        1 => {
            let s = serialize_rule(scope, global, slot, this.into());
            rv.set(v8_str(scope, &s).into());
        }
        2 => {
            let p = get_prop(scope, d, "parent").unwrap_or_else(|| v8::null(scope).into());
            let has_p = !p.is_null_or_undefined() && get_rec(scope, global, slot, p).is_some();
            if has_p {
                rv.set(p);
            } else {
                rv.set_null();
            }
        }
        3 => {
            let sh = get_prop(scope, d, "sheet").unwrap_or_else(|| v8::null(scope).into());
            if sh.is_null_or_undefined() {
                rv.set_null();
            } else {
                rv.set(sh);
            }
        }
        4 => {
            if let Some(kids) = prop_arr(scope, d, "children") {
                let rl = as_rule_list(scope, global, slot, kids);
                rv.set(rl);
            }
        }
        5 => {
            rv_opt(&mut rv, get_prop(scope, d, "selector"));
        }
        6 => {
            if let Some(v) = ensure_rule_style(scope, global, this, d) {
                rv.set(v.into());
            } else if let Some(v) = get_prop(scope, d, "style") {
                rv.set(v);
            }
        }
        7 => {
            rv_opt(&mut rv, get_prop(scope, d, "prelude"));
        }
        22 => {
            let raw = prop_str_lossy(scope, d, "prelude").unwrap_or_default();
            let unesc = super::css_decl::helpers::unescape_css_token(raw.trim());
            rv.set(v8_str(scope, &unesc).into());
        }
        8 => {
            rv_opt(&mut rv, get_prop(scope, d, "keyText"));
        }
        9 => {
            rv_opt(&mut rv, get_prop(scope, d, "name"));
        }
        10 => {
            if let Some(mo) = get_prop(scope, d, "mediaObj") {
                if mo.is_object() {
                    rv.set(mo);
                    return;
                }
            }
            let cond = prop_str_lossy(scope, d, "cond").unwrap_or_default();
            let mo = make_media_list(scope, global, slot, &cond);
            set_prop(scope, d, "mediaObj", mo.into());
            rv.set(mo.into());
        }
        11 => {
            rv_opt(&mut rv, get_prop(scope, d, "cond"));
        }
        12 | 13 => {
            let list = get_container_conditions(scope, global, d);
            if list.length() == 1 {
                if let Some(first) = idx_obj(scope, list, 0) {
                    if let Some(val) =
                        get_prop(scope, first, if op == 12 { "name" } else { "query" })
                    {
                        rv.set(val);
                        return;
                    }
                }
            }
            rv.set(v8_str(scope, "").into());
        }
        14 => {
            let list = get_container_conditions(scope, global, d);
            rv.set(list.into());
        }
        15 => {
            let Some(names) = prop_arr(scope, d, "names") else {
                rv.set(v8::Array::new(scope, 0).into());
                return;
            };
            let copy = v8::Array::new(scope, names.length() as i32);
            for i in 0..names.length() {
                if let Some(v) = names.get_index(scope, i) {
                    copy.set_index(scope, i, v);
                }
            }
            rv.set(copy.into());
        }
        16 => {
            rv_opt(&mut rv, get_prop(scope, d, "href"));
        }
        17 => {
            if let Some(mo) = get_prop(scope, d, "mediaObj") {
                if mo.is_object() {
                    rv.set(mo);
                    return;
                }
            }
            let mt = prop_str_lossy(scope, d, "mediaInit").unwrap_or_default();
            let mo = make_media_list(scope, global, slot, &mt);
            set_prop(scope, d, "mediaObj", mo.into());
            rv.set(mo.into());
        }
        19 => {
            if let Some(v) = get_prop(scope, d, "layerName") {
                if v.is_string() || v.is_null() {
                    rv.set(v);
                    return;
                }
            }
            let rest = prop_str_lossy(scope, d, "rest").unwrap_or_default();
            match parse_import_layer_name_strict(&rest) {
                Some(s) => rv.set(v8_str(scope, &s).into()),
                None => rv.set_null(),
            }
        }
        26 => {
            let v = get_prop(scope, d, "supportsText").unwrap_or_else(|| v8::null(scope).into());
            rv.set(v);
        }
        27 => {
            rv_opt(&mut rv, get_prop(scope, d, "prelude"));
        }
        28..=33 => {
            let key = match op {
                28 => "annotation",
                29 => "ornaments",
                30 => "stylistic",
                31 => "swash",
                32 => "characterVariant",
                _ => "styleset",
            };
            rv_opt(&mut rv, get_prop(scope, d, key));
        }
        20 => {
            rv_opt(&mut rv, get_prop(scope, d, "uri"));
        }
        21 => {
            rv_opt(&mut rv, get_prop(scope, d, "prefix"));
        }
        23 => {
            if let Some(sv) = get_prop(scope, d, "propSyntax").filter(|v| v.is_string()) {
                rv.set(sv);
            } else {
                rv.set(v8_str(scope, "*").into());
            }
        }
        24 => {
            let inh = get_prop(scope, d, "propInherits")
                .map(|v| v.boolean_value(scope))
                .unwrap_or(true);
            rv.set(v8::Boolean::new(scope, inh).into());
        }
        25 => {
            if let Some(iv) = get_prop(scope, d, "propInitial") {
                rv.set(iv);
            } else {
                rv.set_null();
            }
        }
        _ => {}
    }
});

// Rule setters:
// 0: cssText (no-op)
// 1: selectorText (CSSStyleRule)
// 2: keyText (CSSKeyframeRule)
// 3: name (CSSKeyframesRule)
webidl_cb!(pub(crate) fn cb_rule_set(scope, args) -> Option<()> {
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let slot = unpack_slot(packed);
    let op = unpack_op(packed);
    if op == 0 {
        return None;
    }
    let global = scope.get_current_context().global(scope);
    let d = get_rec(scope, global, slot, args.this().into())?;
    let raw = args.get(0).to_rust_string_lossy(scope);
    match op {
        1 => {
            let sheet_v = get_prop(scope, d, "sheet").unwrap_or_else(|| v8::null(scope).into());
            let ns_tbl = collect_sheet_ns_table(scope, global, slot, sheet_v);
            let norm_opt = if !ns_tbl.is_empty() {
                diting_dom::selector::parse_and_serialize_cssom_selector_with_ns(&raw, Some(&ns_tbl))
                    .filter(|s| !s.is_empty())
            } else {
                validate_and_norm_selector_via_op(scope, global, &raw)
            };
            if let Some(norm) = norm_opt {
                set_prop_str(scope, d, "selector", &norm);
                notify_sheet_changed(scope, d);
            }
        }
        2 => {
            let Some(norm) = validate_and_norm_key_text(&raw) else {
                throw_dom_exception(
                    scope,
                    &format!(
                        "Failed to set the 'keyText' property on 'CSSKeyframeRule': The key '{raw}' is invalid and cannot be parsed"
                    ),
                    "SyntaxError",
                );
                return None;
            };
            set_prop_str(scope, d, "keyText", &norm);
            notify_sheet_changed(scope, d);
        }
        3 => {
            set_prop_str(scope, d, "name", &raw);
            notify_sheet_changed(scope, d);
        }
        4 => {
            set_prop_str(scope, d, "prelude", &raw);
            notify_sheet_changed(scope, d);
        }
        5 => {
            if let Some(norm) = super::css_decl::helpers::validate_page_selector_list(&raw) {
                set_prop_str(scope, d, "prelude", &norm);
                notify_sheet_changed(scope, d);
            }
        }
        _ => {}
    }
});

pub(crate) fn detach_rule_tree(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
    rule_v: Local<'_, v8::Value>,
    depth: u32,
) {
    if depth > 64 {
        return;
    }
    let Some(rec) = get_rec(scope, global, slot, rule_v) else {
        return;
    };
    let nl = v8::null(scope);
    set_prop(scope, rec, "parent", nl.into());
    set_prop(scope, rec, "sheet", nl.into());
    if let Some(imp) = prop_obj(scope, rec, "importSheet") {
        super::cssom_sheets::clear_sheet_import_links(scope, global, imp);
    }
    if let Some(kids) = prop_arr(scope, rec, "children") {
        for i in 0..kids.length() {
            if let Some(child) = kids.get_index(scope, i) {
                detach_rule_tree(scope, global, slot, child, depth + 1);
            }
        }
    }
}
