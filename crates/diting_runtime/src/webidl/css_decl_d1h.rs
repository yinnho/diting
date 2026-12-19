//! Phase D1h: CSSStyleDeclaration native binding.
//!
//! Replaces `css_style_decl.js`.

pub(super) mod helpers;
mod serialize;

use serialize::{get_prio_flag, join_bg_pos_layers, serialize_css_props};

use v8::{self, Local};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::convert::throw_type_error;
use super::css_rules_keyframes_d1m::{
    canonicalize_css_decl_value, canonicalize_flex_shorthand, canonicalize_overflow_shorthand,
    contains_var_ci, expand_box_shorthand, format_css_color_read_value, is_css_wide_keyword,
    reconstruct_box_shorthand, shorthand_longhands, split_bg_position_xy, split_css_important,
};
use super::dom_shims_d1c::install_hidden_val;
use super::dom_wrap_sel_d1h::{def_acc_data, mk_ctor, mk_fn};
use super::finalize_window::RawCb;
use super::tail_dom_canvas::{alloc_patch_slot, define_method_on};

pub(crate) fn css_decl_d1h_external_refs() -> [RawCb; 10] {
    [
        cb_new_css_decl,
        cb_css_decl_ctor,
        cb_css_decl_set_property,
        cb_css_decl_remove_property,
        cb_css_decl_get_property_value,
        cb_css_decl_get_property_priority,
        cb_css_decl_csstext_get,
        cb_css_decl_csstext_set,
        cb_css_decl_length_get,
        cb_css_decl_item,
    ]
}

use super::v8_util::{
    as_obj, prop_fn, prop_obj, prop_str, read_slot_obj, set_prop_bool, webidl_cb,
};

// ============================================================================
// 1. css_style_decl.js
// ============================================================================

fn own_string_entries<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    props: Local<'_, v8::Object>,
) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let Some(keys) = props.get_own_property_names(scope, v8::GetPropertyNamesArgs::default())
    else {
        return out;
    };
    let n = keys.length();
    for i in 0..n {
        let Some(kv) = keys.get_index(scope, i) else {
            continue;
        };
        if !kv.is_string() && !kv.is_number() {
            continue;
        }
        let k = kv.to_rust_string_lossy(scope);
        let v = props
            .get(scope, kv)
            .map(|vv| vv.to_rust_string_lossy(scope))
            .unwrap_or_default();
        out.push((k, v));
    }
    out
}

fn normalize_css_prop_name(raw_k: &str, from_css_block: bool) -> String {
    let t = raw_k.trim();
    if t.is_empty() {
        return String::new();
    }
    if t.starts_with("--") {
        return if t.len() > 2 {
            t.to_string()
        } else {
            String::new()
        };
    }
    if from_css_block {
        return t.to_ascii_lowercase();
    }
    let starts_upper = t.as_bytes().first().is_some_and(u8::is_ascii_uppercase);
    let is_vendor_pascal = t.starts_with("Webkit") || t.starts_with("Moz");
    if t.contains('-')
        || t.bytes().all(|b| !b.is_ascii_lowercase())
        || (starts_upper && !is_vendor_pascal)
    {
        return t.to_ascii_lowercase();
    }
    super::css_dom_d1e::camel_to_kebab(t)
}

fn ensure_priorities<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    raw: Local<'_, v8::Object>,
) -> Local<'s, v8::Object> {
    if let Some(p) = prop_obj(scope, raw, "_priorities") {
        return p;
    }
    let prios = v8::Object::new(scope);
    let pk = v8_str(scope, "_priorities");
    let mut pd = v8::PropertyDescriptor::new_from_value_writable(prios.into(), true);
    pd.set_enumerable(false);
    pd.set_configurable(true);
    let _ = raw.define_property(scope, pk.into(), &pd);
    prios
}

fn clear_own_props(scope: &mut v8::PinScope<'_, '_>, obj: Local<'_, v8::Object>) {
    if let Some(keys) = obj.get_own_property_names(scope, v8::GetPropertyNamesArgs::default()) {
        for i in 0..keys.length() {
            if let Some(kv) = keys.get_index(scope, i) {
                let _ = obj.delete(scope, kv);
            }
        }
    }
}

fn decl_rule_kind(scope: &mut v8::PinScope<'_, '_>, raw: Local<'_, v8::Object>) -> Option<String> {
    prop_str(scope, raw, "_ruleKind").filter(|s| !s.is_empty())
}

/// Clear pending-substitution (`var(...)`) shorthands that own `key`, returning
/// `false` if an `!important` owning shorthand blocks a non-important write.
fn clear_owning_var_shorthands(
    scope: &mut v8::PinScope<'_, '_>,
    props: Local<'_, v8::Object>,
    priorities: Option<Local<'_, v8::Object>>,
    key: &str,
    is_important: bool,
    respect_existing_important: bool,
) -> bool {
    for &sh in helpers::owning_shorthands_for(key) {
        let shv = v8_str(scope, sh);
        if let Some(sv) = props
            .get(scope, shv.into())
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
        {
            let sh_imp = get_prio_flag(scope, priorities, sh);
            if respect_existing_important && sh_imp && !is_important {
                return false;
            }
            if contains_var_ci(&sv) {
                let _ = props.delete(scope, shv.into());
                if let Some(p) = priorities {
                    let _ = p.delete(scope, shv.into());
                }
            }
        }
    }
    true
}

fn needs_logical_group_move(
    scope: &mut v8::PinScope<'_, '_>,
    props: Local<'_, v8::Object>,
    key: &str,
) -> bool {
    let Some((gid, is_log)) = helpers::logical_prop_group(key) else {
        return false;
    };
    let Some(keys) = props.get_own_property_names(scope, v8::GetPropertyNamesArgs::default())
    else {
        return false;
    };
    let mut seen_key = false;
    for i in 0..keys.length() {
        let Some(kv) = keys.get_index(scope, i) else {
            continue;
        };
        let ks = kv.to_rust_string_lossy(scope);
        if ks == key {
            seen_key = true;
        } else if seen_key
            && helpers::logical_prop_group(&ks).is_some_and(|(g, l)| g == gid && l != is_log)
        {
            return true;
        }
    }
    false
}

/// Set one property/priority slot into `props`/`priorities`, returning whether
/// the stored value, priority, or logical declaration order changed.
#[allow(clippy::too_many_arguments)]
fn set_one_decl_slot<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    raw: Local<'_, v8::Object>,
    props: Local<'_, v8::Object>,
    priorities: &mut Option<Local<'s, v8::Object>>,
    key: &str,
    val: Local<'_, v8::Value>,
    val_str: &str,
    is_important: bool,
    respect_existing_important: bool,
    move_on_redeclare: bool,
) -> bool {
    if !clear_owning_var_shorthands(
        scope,
        props,
        *priorities,
        key,
        is_important,
        respect_existing_important,
    ) {
        return false;
    }
    let kv = v8_str(scope, key);
    let was_imp = get_prio_flag(scope, *priorities, key);
    if respect_existing_important && was_imp && !is_important {
        return false;
    }
    let old_opt = props
        .get(scope, kv.into())
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope));
    let same = old_opt.as_deref() == Some(val_str) && was_imp == is_important;
    let should_move =
        old_opt.is_some() && (move_on_redeclare || needs_logical_group_move(scope, props, key));
    if same && !should_move {
        return false;
    }
    if should_move {
        let _ = props.delete(scope, kv.into());
    }
    let _ = props.set(scope, kv.into(), val);
    if is_important {
        let p = *priorities.get_or_insert_with(|| ensure_priorities(scope, raw));
        let imp = v8_str(scope, "important");
        let _ = p.set(scope, kv.into(), imp.into());
    } else if let Some(p) = *priorities {
        let _ = p.delete(scope, kv.into());
    }
    true
}

#[allow(clippy::too_many_arguments)]
fn try_expand_shorthand<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    raw: Local<'_, v8::Object>,
    props: Local<'_, v8::Object>,
    priorities: &mut Option<Local<'s, v8::Object>>,
    k_str: &str,
    val_trim: &str,
    is_important: bool,
    from_block: bool,
) -> Option<bool> {
    if contains_var_ci(val_trim) {
        return None;
    }
    let clear_and_set_pairs = |sc: &mut v8::PinScope<'s, '_>,
                               prios: &mut Option<Local<'s, v8::Object>>,
                               pairs: &[(&str, &str)]|
     -> bool {
        if !from_block {
            let kv = v8_str(sc, k_str);
            let _ = props.delete(sc, kv.into());
            if let Some(p) = *prios {
                let _ = p.delete(sc, kv.into());
            }
        }
        let mut ch = false;
        for &(lh, lv) in pairs {
            let lvv = v8_str(sc, lv);
            ch |= set_one_decl_slot(
                sc,
                raw,
                props,
                prios,
                lh,
                lvv.into(),
                lv,
                is_important,
                from_block,
                from_block,
            );
        }
        ch
    };
    if k_str == "overflow" {
        return Some(
            canonicalize_overflow_shorthand(val_trim).is_some_and(|(ox, oy)| {
                clear_and_set_pairs(
                    scope,
                    priorities,
                    &[("overflow-x", &ox), ("overflow-y", &oy)],
                )
            }),
        );
    }
    if k_str == "background-position" {
        return Some(split_bg_position_xy(val_trim).is_some_and(|(bx, by)| {
            clear_and_set_pairs(
                scope,
                priorities,
                &[
                    ("background-position-x", &bx),
                    ("background-position-y", &by),
                ],
            )
        }));
    }
    if k_str == "flex" {
        return Some(
            canonicalize_flex_shorthand(val_trim).is_some_and(|(g, s, b)| {
                clear_and_set_pairs(
                    scope,
                    priorities,
                    &[("flex-grow", &g), ("flex-shrink", &s), ("flex-basis", &b)],
                )
            }),
        );
    }
    if let Some(expanded) = expand_box_shorthand(k_str, val_trim) {
        let Some(pairs) = expanded else {
            return Some(false);
        };
        let _ =
            clear_owning_var_shorthands(scope, props, *priorities, k_str, is_important, from_block);
        let refs: Vec<(&str, &str)> = pairs.iter().map(|(lh, lv)| (*lh, lv.as_str())).collect();
        return Some(clear_and_set_pairs(scope, priorities, &refs));
    }
    None
}

fn parse_css_str_into(
    scope: &mut v8::PinScope<'_, '_>,
    raw: Local<'_, v8::Object>,
    props: Local<'_, v8::Object>,
    text: &str,
    rule_kind: Option<&str>,
    is_fresh: bool,
) {
    let mut priorities = if is_fresh {
        None
    } else {
        clear_own_props(scope, props);
        let p = prop_obj(scope, raw, "_priorities");
        if let Some(po) = p {
            clear_own_props(scope, po);
        }
        p
    };
    if text.is_empty() {
        return;
    }
    for decl in super::css_rules_parse_d1m::split_css_decls(text) {
        if let Some(colon) = decl.find(':') {
            if colon > 0 {
                let raw_k = decl[..colon].trim();
                if raw_k.contains('{')
                    || raw_k.contains('}')
                    || raw_k.contains('&')
                    || raw_k.contains('@')
                    || raw_k.bytes().any(|b| b.is_ascii_whitespace())
                {
                    continue;
                }
                let raw_after_colon = &decl[colon + 1..];
                let k_str = normalize_css_prop_name(raw_k, true);
                if k_str.is_empty()
                    || !helpers::is_known_css_property(&k_str, rule_kind)
                    || !helpers::prop_allowed_in_rule_kind(rule_kind, &k_str)
                {
                    continue;
                }
                let (raw_v, is_important) = if k_str.starts_with("--") {
                    let (stripped, imp) = split_css_important(raw_after_colon);
                    if stripped.is_empty() {
                        (" ", imp)
                    } else {
                        (stripped, imp)
                    }
                } else {
                    let raw_v_full = raw_after_colon.trim();
                    if raw_v_full.is_empty() {
                        continue;
                    }
                    let (rv, imp) = split_css_important(raw_v_full);
                    if rv.is_empty() {
                        continue;
                    }
                    (rv, imp)
                };
                if try_expand_shorthand(
                    scope,
                    raw,
                    props,
                    &mut priorities,
                    &k_str,
                    raw_v,
                    is_important,
                    true,
                )
                .is_some()
                {
                    continue;
                }
                let Some(mut canon_v) = canonicalize_css_decl_value(&k_str, raw_v) else {
                    continue;
                };
                if rule_kind == Some("style-ext")
                    && (k_str == "color" || k_str.ends_with("-color"))
                    && raw_v.trim().starts_with('#')
                {
                    canon_v = raw_v.trim().to_string();
                }
                if super::css_dom_d1e::css_decl_accepted_rust(&k_str, &canon_v) {
                    let vv = v8_str(scope, &canon_v);
                    let clear_lhs: &[&str] = if k_str == "background" {
                        &[
                            "background-color",
                            "background-image",
                            "background-position",
                            "background-position-x",
                            "background-position-y",
                            "background-repeat",
                            "background-size",
                            "background-attachment",
                            "background-origin",
                            "background-clip",
                        ]
                    } else if contains_var_ci(&canon_v) {
                        shorthand_longhands(&k_str).unwrap_or(&[])
                    } else {
                        &[]
                    };
                    for &lh in clear_lhs {
                        let lhk = v8_str(scope, lh);
                        if !get_prio_flag(scope, priorities, lh) || is_important {
                            let _ = props.delete(scope, lhk.into());
                            if let Some(p) = priorities {
                                let _ = p.delete(scope, lhk.into());
                            }
                        }
                    }
                    let _ = set_one_decl_slot(
                        scope,
                        raw,
                        props,
                        &mut priorities,
                        &k_str,
                        vv.into(),
                        &canon_v,
                        is_important,
                        true,
                        true,
                    );
                }
            }
        }
    }
}

fn parse_css_into(
    scope: &mut v8::PinScope<'_, '_>,
    raw: Local<'_, v8::Object>,
    props: Local<'_, v8::Object>,
    text_val: Local<'_, v8::Value>,
    rule_kind: Option<&str>,
) {
    if text_val.is_null_or_undefined() || !text_val.boolean_value(scope) {
        parse_css_str_into(scope, raw, props, "", rule_kind, false);
        return;
    }
    let text = text_val.to_rust_string_lossy(scope);
    parse_css_str_into(scope, raw, props, &text, rule_kind, false);
}

const PRIV_DECL_OWNER: &str = "diting:css_decl_owner";
const PRIV_DECL_LAST: &str = "diting:css_decl_last";
const PRIV_DECL_PROTO: &str = "diting:css_decl_proto";
const PRIV_DECL_CSSTEXT: &str = "diting:decl_csstext_cache";

fn decl_priv<'s>(scope: &mut v8::PinScope<'s, '_>, name: &str) -> Local<'s, v8::Private> {
    let k = v8_str(scope, name);
    v8::Private::for_api(scope, Some(k))
}

pub(super) fn css_decl_proto<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let pk = decl_priv(scope, PRIV_DECL_PROTO);
    global.get_private(scope, pk).and_then(as_obj)
}

pub(super) fn has_decl_state(scope: &mut v8::PinScope<'_, '_>, raw: Local<'_, v8::Object>) -> bool {
    let pk = decl_priv(scope, PRIV_DECL_OWNER);
    raw.has_private(scope, pk) == Some(true)
}

pub(super) fn decl_has_owner(scope: &mut v8::PinScope<'_, '_>, raw: Local<'_, v8::Object>) -> bool {
    let pk = decl_priv(scope, PRIV_DECL_OWNER);
    raw.get_private(scope, pk)
        .is_some_and(|v| v.is_object() && !v.is_null())
}

fn decl_owner_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    raw: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let pk = decl_priv(scope, PRIV_DECL_OWNER);
    raw.get_private(scope, pk)
        .filter(|v| v.is_object() && !v.is_null())
        .and_then(as_obj)
}

pub(super) fn css_decl_pull(scope: &mut v8::PinScope<'_, '_>, this: Local<'_, v8::Object>) {
    let Some(raw) = super::dispatch::unwrap_platform_proxy(scope, this) else {
        return;
    };
    let Some(owner) = decl_owner_obj(scope, raw) else {
        return;
    };
    let pk_last = decl_priv(scope, PRIV_DECL_LAST);
    let last_v = raw.get_private(scope, pk_last);
    if let Some((nid, _)) = crate::dom_wrapper::dom_node_nid_and_brand(scope, owner) {
        if nid >= 0 {
            if let Some(attr_opt) =
                crate::dom_host::with_dom_host_ref(scope, |h| h.get_attribute(nid, "style"))
            {
                let unchanged = match (&attr_opt, last_v) {
                    (None, None) => true,
                    (None, Some(lv)) => lv.is_null_or_undefined(),
                    (Some(cur), Some(lv)) if lv.is_string() => {
                        let mut buf = [std::mem::MaybeUninit::<u8>::uninit(); 256];
                        Local::<v8::String>::try_from(lv)
                            .ok()
                            .is_some_and(|ls| ls.to_rust_cow_lossy(scope, &mut buf) == cur.as_str())
                    }
                    _ => false,
                };
                if unchanged {
                    return;
                }
                if let Some(props) = prop_obj(scope, raw, "_props") {
                    let rk = decl_rule_kind(scope, raw);
                    parse_css_str_into(
                        scope,
                        raw,
                        props,
                        attr_opt.as_deref().unwrap_or(""),
                        rk.as_deref(),
                        false,
                    );
                }
                let next_last: Local<v8::Value> = match attr_opt {
                    Some(s) => v8_str(scope, &s).into(),
                    None => v8::null(scope).into(),
                };
                let _ = raw.set_private(scope, pk_last, next_last);
                return;
            }
        }
    }
    let sk = v8_str(scope, "style");
    let Some(attr) = call_method(scope, owner, "getAttribute", &[sk.into()]) else {
        return;
    };
    if let Some(last) = last_v {
        if attr.strict_equals(last) {
            return;
        }
    }
    if let Some(props) = prop_obj(scope, raw, "_props") {
        let rk = decl_rule_kind(scope, raw);
        parse_css_into(scope, raw, props, attr, rk.as_deref());
    }
    let _ = raw.set_private(scope, pk_last, attr);
}

fn decl_csstext_priv<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    decl_priv(scope, PRIV_DECL_CSSTEXT)
}

fn css_decl_push(scope: &mut v8::PinScope<'_, '_>, this: Local<'_, v8::Object>) {
    let Some(raw) = super::dispatch::unwrap_platform_proxy(scope, this) else {
        return;
    };
    let pk = decl_csstext_priv(scope);
    let _ = raw.delete_private(scope, pk);
    let Some(owner) = decl_owner_obj(scope, raw) else {
        if let Some(rule) = get_prop(scope, raw, "_parentRule")
            .filter(|v| !v.is_null_or_undefined())
            .and_then(as_obj)
        {
            if let Some(sheet) = get_prop(scope, rule, "parentStyleSheet")
                .filter(|v| !v.is_null_or_undefined())
                .and_then(as_obj)
            {
                let tr = v8::Boolean::new(scope, true);
                install_hidden_val(scope, sheet, "_cssomEdited", tr.into());
                let _ = call_method(scope, sheet, "_cssomChanged", &[]);
            }
        }
        return;
    };
    let global = scope.get_current_context().global(scope);
    let Some(props) = prop_obj(scope, raw, "_props") else {
        return;
    };
    let priorities = prop_obj(scope, raw, "_priorities");
    let text = serialize_css_props(scope, props, priorities);
    let tv = v8_str(scope, &text);
    let pk_last = decl_priv(scope, PRIV_DECL_LAST);
    let _ = raw.set_private(scope, pk_last, tv.into());
    let sk = v8_str(scope, "style");
    // CSSOM §6.7.2: updating the style attribute ALWAYS writes `setAttribute("style", text)`
    // (including `""`), never removing the attribute.
    let _ = call_method(scope, owner, "setAttribute", &[sk.into(), tv.into()]);
    // HTML §6.6.3: setting `display: none` on the focused element or an ancestor clears focus.
    let disp_k = v8_str(scope, "display");
    if props.get(scope, disp_k.into()).is_some_and(|v| {
        v.is_string() && v.to_rust_string_lossy(scope).eq_ignore_ascii_case("none")
    }) {
        if let Some(doc) = prop_obj(scope, global, "document") {
            if let Some(ae) =
                get_prop(scope, doc, "activeElement").filter(|v| v.is_object() && !v.is_null())
            {
                let hidden_focus = ae.strict_equals(owner.into())
                    || call_method(scope, owner, "contains", &[ae])
                        .is_some_and(|v| v.boolean_value(scope));
                if hidden_focus {
                    if let Some(ops) = prop_obj(scope, global, "_OPS") {
                        let neg1 = v8::Integer::new(scope, -1);
                        let fl = v8::Boolean::new(scope, false);
                        let _ = call_method(
                            scope,
                            ops,
                            "op_set_focus_visible",
                            &[neg1.into(), fl.into(), fl.into(), neg1.into()],
                        );
                    }
                    let sf = v8_str(scope, "set_focus");
                    let emp = v8_str(scope, "");
                    let _ = call_global(
                        scope,
                        global,
                        "_domCmd",
                        &[sf.into(), emp.into(), emp.into()],
                    );
                }
            }
        }
    }
}

pub(super) fn create_rule_decl_fast<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    text: &str,
    parent_rule: Local<'_, v8::Object>,
    rule_kind: &str,
) -> Option<Local<'s, v8::Object>> {
    let proto = css_decl_proto(scope, global)?;
    let raw = v8::Object::with_prototype_and_properties(scope, proto.into(), &[], &[]);
    let props = v8::Object::new(scope);
    let pk = v8_str(scope, "_props");
    let _ = raw.define_own_property(
        scope,
        pk.into(),
        props.into(),
        v8::PropertyAttribute::DONT_ENUM,
    );
    let pk_owner = decl_priv(scope, PRIV_DECL_OWNER);
    let nl: Local<v8::Value> = v8::null(scope).into();
    let _ = raw.set_private(scope, pk_owner, nl);
    let rk_opt = (!rule_kind.is_empty()).then_some(rule_kind);
    if let Some(rk) = rk_opt {
        let rkv = v8_str(scope, rk);
        let rkk = v8_str(scope, "_ruleKind");
        let _ = raw.define_own_property(
            scope,
            rkk.into(),
            rkv.into(),
            v8::PropertyAttribute::DONT_ENUM,
        );
        if rk == "font-face" {
            let tag = v8::Symbol::get_to_string_tag(scope);
            let tv = v8_str(scope, "CSSFontFaceDescriptors");
            let mut td = v8::PropertyDescriptor::new_from_value_writable(tv.into(), false);
            td.set_enumerable(false);
            td.set_configurable(true);
            let _ = raw.define_property(scope, tag.into(), &td);
        }
    }
    if !text.is_empty() {
        parse_css_str_into(scope, raw, props, text, rk_opt, true);
    }
    let prk = v8_str(scope, "_parentRule");
    let _ = raw.define_own_property(
        scope,
        prk.into(),
        parent_rule.into(),
        v8::PropertyAttribute::DONT_ENUM,
    );
    super::css_dom_d1e::wrap_style_proxy_direct(scope, global, raw)
}

webidl_cb!(fn cb_new_css_decl(scope, global, args, mut rv) {
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(ctrl) = read_slot_obj(scope, global, slot) else {
        return;
    };
    let Ok(ctor) = get_prop(scope, global, "CSSStyleDeclaration")
        .ok_or(())
        .and_then(|v| Local::<v8::Function>::try_from(v).map_err(|_| ()))
    else {
        return;
    };
    let tr = v8::Boolean::new(scope, true);
    let fl = v8::Boolean::new(scope, false);
    set_prop(scope, ctrl, "mint", tr.into());
    let inst = ctor.new_instance(scope, &[args.get(0)]);
    set_prop(scope, ctrl, "mint", fl.into());
    if let Some(o) = inst {
        rv.set(o.into());
    }
});

webidl_cb!(fn cb_css_decl_ctor(scope, global, args) {
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let minted = read_slot_obj(scope, global, slot)
        .and_then(|c| get_prop(scope, c, "mint"))
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false);
    if !minted {
        throw_type_error(
            scope,
            "Failed to construct 'CSSStyleDeclaration': Illegal constructor",
        );
        return;
    }
    let this = args.this();
    let props = v8::Object::new(scope);
    let pk = v8_str(scope, "_props");
    let _ = this.define_own_property(
        scope,
        pk.into(),
        props.into(),
        v8::PropertyAttribute::DONT_ENUM,
    );
    let owner = args.get(0);
    let owner_v: Local<v8::Value> = if owner.is_null_or_undefined() {
        v8::null(scope).into()
    } else {
        owner
    };
    let pk_owner = decl_priv(scope, PRIV_DECL_OWNER);
    let _ = this.set_private(scope, pk_owner, owner_v);
    if !owner_v.is_null() {
        let pk_last = decl_priv(scope, PRIV_DECL_LAST);
        let nl: Local<v8::Value> = v8::null(scope).into();
        let _ = this.set_private(scope, pk_last, nl);
    }
});

fn require_css_decl<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let Some(raw) = super::dispatch::unwrap_platform_proxy(scope, this) else {
        super::convert::illegal_invocation(scope);
        return None;
    };
    if !has_decl_state(scope, raw)
        && !super::value_families::is_instance_of_global(
            scope,
            global,
            raw.into(),
            "CSSStyleDeclaration",
        )
    {
        super::convert::illegal_invocation(scope);
        return None;
    }
    Some(raw)
}

pub(super) fn set_property_direct(
    scope: &mut v8::PinScope<'_, '_>,
    _global: Local<'_, v8::Object>,
    raw: Local<'_, v8::Object>,
    name_raw: &str,
    val: Local<'_, v8::Value>,
) {
    set_property_core(scope, raw, name_raw, val, None);
}

fn set_property_core(
    scope: &mut v8::PinScope<'_, '_>,
    raw: Local<'_, v8::Object>,
    name_raw: &str,
    val: Local<'_, v8::Value>,
    prio_arg: Option<Local<'_, v8::Value>>,
) {
    css_decl_pull(scope, raw);
    let Some(props) = prop_obj(scope, raw, "_props") else {
        return;
    };
    let mut priorities = prop_obj(scope, raw, "_priorities");
    let k_str = normalize_css_prop_name(name_raw, false);
    let rk = decl_rule_kind(scope, raw);
    if k_str.is_empty()
        || !helpers::is_known_css_property(&k_str, rk.as_deref())
        || !helpers::prop_allowed_in_rule_kind(rk.as_deref(), &k_str)
    {
        return;
    }
    // WebIDL `[LegacyNullToEmptyString] DOMString value`:
    // `null` -> `""` (removes property), while `undefined` -> `"undefined"`
    // (invalid no-op for standard properties; literal `"undefined"` for `--*`).
    let is_empty_remove =
        val.is_null() || (val.is_string() && val.to_rust_string_lossy(scope).is_empty());
    let mut changed = false;
    if is_empty_remove {
        if k_str == "all" {
            if let Some(pkeys) =
                props.get_own_property_names(scope, v8::GetPropertyNamesArgs::default())
            {
                for i in 0..pkeys.length() {
                    if let Some(pk) = pkeys.get_index(scope, i) {
                        let ks = pk.to_rust_string_lossy(scope);
                        if !ks.starts_with("--") {
                            let _ = props.delete(scope, pk);
                            if let Some(p) = priorities {
                                let _ = p.delete(scope, pk);
                            }
                            changed = true;
                        }
                    }
                }
            }
        } else {
            let mut del_keys: Vec<&str> = vec![k_str.as_str()];
            if let Some(lhs) = shorthand_longhands(&k_str) {
                del_keys.extend_from_slice(lhs);
            }
            for dk in del_keys {
                let dkv = v8_str(scope, dk);
                if props.has_own_property(scope, dkv.into()).unwrap_or(false) {
                    let _ = props.delete(scope, dkv.into());
                    if let Some(p) = priorities {
                        let _ = p.delete(scope, dkv.into());
                    }
                    changed = true;
                }
            }
        }
    } else {
        // CSSOM §6.7.2: priority must be "" or ASCII case-insensitive "important",
        // otherwise setProperty returns without modifying the declaration.
        let is_important = match prio_arg {
            None => false,
            Some(pa) if pa.is_undefined() || pa.is_null() => false,
            Some(pa) => {
                let p_str = pa.to_rust_string_lossy(scope);
                if p_str.is_empty() {
                    false
                } else if p_str.eq_ignore_ascii_case("important") {
                    true
                } else {
                    return;
                }
            }
        };
        let Some(v_js) = val.to_string(scope) else {
            return;
        };
        let v_str = v_js.to_rust_string_lossy(scope);
        // CSSOM §6.7.2: `!important` in the value argument of setProperty is invalid
        // for standard properties and must be ignored.
        if !k_str.starts_with("--") && split_css_important(&v_str).1 {
            return;
        }
        if let Some(sh_changed) = try_expand_shorthand(
            scope,
            raw,
            props,
            &mut priorities,
            &k_str,
            v_str.trim(),
            is_important,
            false,
        ) {
            changed |= sh_changed;
        } else {
            let Some(canon_str) = canonicalize_css_decl_value(&k_str, &v_str) else {
                return;
            };
            let final_str = if k_str == "font-family" {
                let Some(ff) = super::css_dom_d1e::canon_font_family(&canon_str) else {
                    return;
                };
                ff
            } else {
                canon_str
            };
            if super::css_dom_d1e::css_decl_accepted_rust(&k_str, &final_str) {
                if contains_var_ci(&final_str) {
                    if let Some(lhs) = shorthand_longhands(&k_str) {
                        for &lh in lhs {
                            let lhk = v8_str(scope, lh);
                            let _ = props.delete(scope, lhk.into());
                            if let Some(p) = priorities {
                                let _ = p.delete(scope, lhk.into());
                            }
                        }
                    }
                }
                let cv = v8_str(scope, &final_str);
                changed |= set_one_decl_slot(
                    scope,
                    raw,
                    props,
                    &mut priorities,
                    &k_str,
                    cv.into(),
                    &final_str,
                    is_important,
                    false,
                    false,
                );
            }
        }
    }
    if changed {
        css_decl_push(scope, raw);
    }
}

webidl_cb!(fn cb_css_decl_set_property(scope, args) {
    if !super::finalize_ladders::check_min_args(
        scope,
        args.length(),
        2,
        "CSSStyleDeclaration",
        "setProperty",
    ) {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let Some(raw) = require_css_decl(scope, global, this) else {
        return;
    };
    let name_raw = args.get(0).to_rust_string_lossy(scope);
    set_property_core(scope, raw, &name_raw, args.get(1), Some(args.get(2)));
});

webidl_cb!(fn cb_css_decl_remove_property(scope, args, mut rv) {
    if !super::finalize_ladders::check_min_args(
        scope,
        args.length(),
        1,
        "CSSStyleDeclaration",
        "removeProperty",
    ) {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let Some(raw) = require_css_decl(scope, global, this) else {
        return;
    };
    css_decl_pull(scope, raw);
    let Some(props) = prop_obj(scope, raw, "_props") else {
        rv.set(v8_str(scope, "").into());
        return;
    };
    let name_raw = args.get(0).to_rust_string_lossy(scope);
    let k_str = normalize_css_prop_name(&name_raw, false);
    if k_str.is_empty() {
        rv.set(v8_str(scope, "").into());
        return;
    }
    let prios = prop_obj(scope, raw, "_priorities");
    if k_str == "all" {
        let mut changed = false;
        if let Some(pkeys) =
            props.get_own_property_names(scope, v8::GetPropertyNamesArgs::default())
        {
            for i in 0..pkeys.length() {
                if let Some(pk) = pkeys.get_index(scope, i) {
                    let ks = pk.to_rust_string_lossy(scope);
                    if !ks.starts_with("--") {
                        let _ = props.delete(scope, pk);
                        if let Some(p) = prios {
                            let _ = p.delete(scope, pk);
                        }
                        changed = true;
                    }
                }
            }
        }
        if changed {
            css_decl_push(scope, raw);
        }
        rv.set(v8_str(scope, "").into());
        return;
    }
    let old_str = read_decl_prop_value(scope, props, prios, &k_str);
    let mut del_keys: Vec<&str> = vec![k_str.as_str()];
    if let Some(lhs) = shorthand_longhands(&k_str) {
        del_keys.extend_from_slice(lhs);
    }
    let mut changed = false;
    for dk in del_keys {
        let dkv = v8_str(scope, dk);
        if props.has_own_property(scope, dkv.into()).unwrap_or(false) {
            let _ = props.delete(scope, dkv.into());
            if let Some(p) = prios {
                let _ = p.delete(scope, dkv.into());
            }
            changed = true;
        }
    }
    if changed {
        css_decl_push(scope, raw);
    }
    rv.set(v8_str(scope, &old_str).into());
});

fn read_decl_prop_value(
    scope: &mut v8::PinScope<'_, '_>,
    props: Local<'_, v8::Object>,
    priorities: Option<Local<'_, v8::Object>>,
    k_str: &str,
) -> String {
    let kv = v8_str(scope, k_str);
    if let Some(v) = props
        .get(scope, kv.into())
        .filter(|v| v.is_string() && !v.to_rust_string_lossy(scope).is_empty())
    {
        return v.to_rust_string_lossy(scope);
    }
    if k_str == "overflow" {
        let oxk = v8_str(scope, "overflow-x");
        let oyk = v8_str(scope, "overflow-y");
        if let (Some(ox), Some(oy)) = (
            props.get(scope, oxk.into()).filter(|v| v.is_string()),
            props.get(scope, oyk.into()).filter(|v| v.is_string()),
        ) {
            if get_prio_flag(scope, priorities, "overflow-x")
                == get_prio_flag(scope, priorities, "overflow-y")
            {
                let xs = ox.to_rust_string_lossy(scope);
                let ys = oy.to_rust_string_lossy(scope);
                if !xs.is_empty() && !ys.is_empty() {
                    return if xs == ys { xs } else { format!("{xs} {ys}") };
                }
            }
        }
    }
    if k_str == "background-position" {
        let xk = v8_str(scope, "background-position-x");
        let yk = v8_str(scope, "background-position-y");
        if let (Some(xv), Some(yv)) = (
            props.get(scope, xk.into()).filter(|v| v.is_string()),
            props.get(scope, yk.into()).filter(|v| v.is_string()),
        ) {
            if get_prio_flag(scope, priorities, "background-position-x")
                == get_prio_flag(scope, priorities, "background-position-y")
            {
                let xs = xv.to_rust_string_lossy(scope);
                let ys = yv.to_rust_string_lossy(scope);
                if !xs.is_empty() && !ys.is_empty() {
                    return join_bg_pos_layers(&xs, &ys);
                }
            }
        }
        let bgk = v8_str(scope, "background");
        if let Some(bgv) = props.get(scope, bgk.into()).filter(|v| v.is_string()) {
            let bgs = bgv.to_rust_string_lossy(scope);
            if let Some((bx, by)) = helpers::extract_bg_shorthand_position(&bgs) {
                return join_bg_pos_layers(&bx, &by);
            }
        }
        return String::new();
    }
    if k_str == "background-position-x" || k_str == "background-position-y" {
        let bgk = v8_str(scope, "background");
        if let Some(bgv) = props.get(scope, bgk.into()).filter(|v| v.is_string()) {
            let bgs = bgv.to_rust_string_lossy(scope);
            if let Some((bx, by)) = helpers::extract_bg_shorthand_position(&bgs) {
                return if k_str == "background-position-x" {
                    bx
                } else {
                    by
                };
            }
        }
        return String::new();
    }
    if k_str == "flex" {
        let gk = v8_str(scope, "flex-grow");
        let sk = v8_str(scope, "flex-shrink");
        let bk = v8_str(scope, "flex-basis");
        if let (Some(g), Some(s), Some(b)) = (
            props.get(scope, gk.into()).filter(|v| v.is_string()),
            props.get(scope, sk.into()).filter(|v| v.is_string()),
            props.get(scope, bk.into()).filter(|v| v.is_string()),
        ) {
            if get_prio_flag(scope, priorities, "flex-grow")
                == get_prio_flag(scope, priorities, "flex-shrink")
                && get_prio_flag(scope, priorities, "flex-grow")
                    == get_prio_flag(scope, priorities, "flex-basis")
            {
                let gs = g.to_rust_string_lossy(scope);
                let ss = s.to_rust_string_lossy(scope);
                let bs = b.to_rust_string_lossy(scope);
                if !gs.is_empty() && !ss.is_empty() && !bs.is_empty() {
                    let any_wide = is_css_wide_keyword(&gs)
                        || is_css_wide_keyword(&ss)
                        || is_css_wide_keyword(&bs);
                    if any_wide {
                        return if gs == ss && ss == bs {
                            gs
                        } else {
                            String::new()
                        };
                    }
                    return format!("{gs} {ss} {bs}");
                }
            }
        }
    }
    if let Some(lhs) = shorthand_longhands(k_str) {
        if !matches!(k_str, "overflow" | "flex" | "background-position") {
            let p0 = get_prio_flag(scope, priorities, lhs[0]);
            let mut vals = Vec::with_capacity(lhs.len());
            for &lh in lhs {
                if get_prio_flag(scope, priorities, lh) != p0 {
                    return String::new();
                }
                let lhk = v8_str(scope, lh);
                let Some(lv) = props.get(scope, lhk.into()).filter(|v| v.is_string()) else {
                    return String::new();
                };
                let s = lv.to_rust_string_lossy(scope);
                if s.is_empty() {
                    return String::new();
                }
                vals.push(s);
            }
            let any_wide = vals.iter().any(|v| is_css_wide_keyword(v));
            if any_wide && !vals.iter().all(|v| v == &vals[0]) {
                return String::new();
            }
            let refs: Vec<&str> = vals.iter().map(String::as_str).collect();
            return reconstruct_box_shorthand(&refs);
        }
    }
    String::new()
}

pub(super) fn get_property_value_direct<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    _global: Local<'_, v8::Object>,
    raw_decl: Local<'_, v8::Object>,
    name_raw: &str,
) -> Local<'s, v8::String> {
    css_decl_pull(scope, raw_decl);
    let Some(props) = prop_obj(scope, raw_decl, "_props") else {
        return v8::String::empty(scope);
    };
    let k_str = normalize_css_prop_name(name_raw, false);
    if k_str.is_empty() {
        return v8::String::empty(scope);
    }
    let prios = prop_obj(scope, raw_decl, "_priorities");
    let raw = read_decl_prop_value(scope, props, prios, &k_str);
    if raw.is_empty() {
        return v8::String::empty(scope);
    }
    let formatted = format_css_color_read_value(&k_str, &raw);
    v8_str(scope, &formatted)
}

webidl_cb!(fn cb_css_decl_get_property_value(scope, args, mut rv) {
    if !super::finalize_ladders::check_min_args(
        scope,
        args.length(),
        1,
        "CSSStyleDeclaration",
        "getPropertyValue",
    ) {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let Some(raw_decl) = require_css_decl(scope, global, this) else {
        return;
    };
    css_decl_pull(scope, raw_decl);
    let Some(props) = prop_obj(scope, raw_decl, "_props") else {
        if this.is_proxy() {
            if let Some(f) = prop_fn(scope, this, "getPropertyValue") {
                if let Some(res) = f.call(scope, this.into(), &[args.get(0)]) {
                    rv.set(res);
                    return;
                }
            }
        }
        rv.set(v8::String::empty(scope).into());
        return;
    };
    let name_raw = args.get(0).to_rust_string_lossy(scope);
    let k_str = normalize_css_prop_name(&name_raw, false);
    if k_str.is_empty() {
        rv.set(v8::String::empty(scope).into());
        return;
    }
    let prios = prop_obj(scope, raw_decl, "_priorities");
    let raw = read_decl_prop_value(scope, props, prios, &k_str);
    if raw.is_empty() {
        rv.set(v8::String::empty(scope).into());
        return;
    }
    let formatted = format_css_color_read_value(&k_str, &raw);
    let out = v8_str(scope, &formatted);
    rv.set(out.into());
});

webidl_cb!(fn cb_css_decl_get_property_priority(scope, args, mut rv) {
    if !super::finalize_ladders::check_min_args(
        scope,
        args.length(),
        1,
        "CSSStyleDeclaration",
        "getPropertyPriority",
    ) {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let Some(raw) = require_css_decl(scope, global, args.this()) else {
        return;
    };
    css_decl_pull(scope, raw);
    let out_str = prop_obj(scope, raw, "_priorities")
        .and_then(|prios| {
            let name_raw = args.get(0).to_rust_string_lossy(scope);
            let k_str = normalize_css_prop_name(&name_raw, false);
            if let Some(lhs) = shorthand_longhands(&k_str) {
                if lhs.iter().all(|lh| get_prio_flag(scope, Some(prios), lh)) {
                    return Some("important".to_string());
                }
            }
            let kv = v8_str(scope, &k_str);
            prios
                .get(scope, kv.into())
                .filter(|v| v.is_string() && v.boolean_value(scope))
                .map(|v| v.to_rust_string_lossy(scope))
        })
        .unwrap_or_default();
    let out = v8_str(scope, &out_str);
    rv.set(out.into());
});

webidl_cb!(fn cb_css_decl_csstext_get(scope, global, args, mut rv) {
    let this = args.this();
    let Some(raw) = require_css_decl(scope, global, this) else {
        return;
    };
    css_decl_pull(scope, raw);
    let is_rule_decl = !decl_has_owner(scope, raw);
    if is_rule_decl {
        let pk = decl_csstext_priv(scope);
        if let Some(cached) = raw.get_private(scope, pk).filter(|v| v.is_string()) {
            rv.set(cached);
            return;
        }
    }
    let prios = prop_obj(scope, raw, "_priorities");
    let text = prop_obj(scope, raw, "_props")
        .map(|p| serialize_css_props(scope, p, prios))
        .unwrap_or_default();
    let out = v8_str(scope, &text);
    if is_rule_decl {
        let pk = decl_csstext_priv(scope);
        let _ = raw.set_private(scope, pk, out.into());
    }
    rv.set(out.into());
});

webidl_cb!(fn cb_css_decl_csstext_set(scope, global, args) {
    let this = args.this();
    let Some(raw) = require_css_decl(scope, global, this) else {
        return;
    };
    if let Some(props) = prop_obj(scope, raw, "_props") {
        let rk = decl_rule_kind(scope, raw);
        parse_css_into(scope, raw, props, args.get(0), rk.as_deref());
    }
    css_decl_push(scope, raw);
});

webidl_cb!(fn cb_css_decl_length_get(scope, global, args, mut rv) {
    let this = args.this();
    let Some(raw) = require_css_decl(scope, global, this) else {
        return;
    };
    css_decl_pull(scope, raw);
    let len = prop_obj(scope, raw, "_props")
        .and_then(|p| p.get_own_property_names(scope, v8::GetPropertyNamesArgs::default()))
        .map(|k| k.length())
        .unwrap_or(0);
    let out = v8::Integer::new_from_unsigned(scope, len);
    rv.set(out.into());
});

webidl_cb!(fn cb_css_decl_item(scope, args, mut rv) {
    if !super::finalize_ladders::check_min_args(
        scope,
        args.length(),
        1,
        "CSSStyleDeclaration",
        "item",
    ) {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let Some(raw) = require_css_decl(scope, global, this) else {
        return;
    };
    css_decl_pull(scope, raw);
    let idx = args.get(0).uint32_value(scope);
    let out = idx
        .and_then(|i| {
            let props = prop_obj(scope, raw, "_props")?;
            let keys = props.get_own_property_names(scope, v8::GetPropertyNamesArgs::default())?;
            if i < keys.length() {
                keys.get_index(scope, i).map(|v| {
                    let s = v.to_rust_string_lossy(scope);
                    v8_str(scope, &s).into()
                })
            } else {
                None
            }
        })
        .unwrap_or_else(|| v8_str(scope, "").into());
    rv.set(out);
});

pub fn install_css_style_decl(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let ctrl = v8::Object::new(scope);
    set_prop_bool(scope, ctrl, "mint", false);
    let ctrl_slot = alloc_patch_slot(scope, global, ctrl.into());
    let ctrl_v: Local<v8::Value> = v8::Integer::new(scope, ctrl_slot).into();

    let ctor = mk_ctor(scope, cb_css_decl_ctor, "CSSStyleDeclaration", 0, ctrl_v);
    if let Some(proto) = prop_obj(scope, ctor.into(), "prototype") {
        let pk_proto = decl_priv(scope, PRIV_DECL_PROTO);
        let _ = global.set_private(scope, pk_proto, proto.into());
        define_method_on(
            scope,
            proto,
            "setProperty",
            cb_css_decl_set_property,
            2,
            None,
        );
        define_method_on(
            scope,
            proto,
            "removeProperty",
            cb_css_decl_remove_property,
            1,
            None,
        );
        define_method_on(
            scope,
            proto,
            "getPropertyValue",
            cb_css_decl_get_property_value,
            1,
            None,
        );
        define_method_on(
            scope,
            proto,
            "getPropertyPriority",
            cb_css_decl_get_property_priority,
            0,
            None,
        );
        def_acc_data(
            scope,
            proto,
            "cssText",
            cb_css_decl_csstext_get,
            Some(cb_css_decl_csstext_set),
            None,
        );
        def_acc_data(scope, proto, "length", cb_css_decl_length_get, None, None);
        define_method_on(scope, proto, "item", cb_css_decl_item, 1, None);
        super::finalize_ladders::mark_proto_self_arity_batch(
            scope,
            proto,
            "CSSStyleDeclaration",
            &[
                ("setProperty", 2, false),
                ("removeProperty", 1, false),
                ("getPropertyValue", 1, false),
                ("getPropertyPriority", 1, false),
                ("item", 1, false),
            ],
        );
        let _ = call_global(scope, global, "_markNativeProto", &[proto.into()]);
    }

    let f_new = mk_fn(scope, cb_new_css_decl, "_newCssDecl", 1, ctrl_v);
    let k = v8_str(scope, "__diting_newCssDecl");
    let mut d = v8::PropertyDescriptor::new_from_value_writable(f_new.into(), true);
    d.set_enumerable(false);
    d.set_configurable(true);
    let _ = global.define_property(scope, k.into(), &d);

    set_prop(scope, global, "CSSStyleDeclaration", ctor.into());
    install_hidden_val(scope, global, "_newCssDecl", f_new.into());
}
