//! Phase D1h: CSSStyleDeclaration native binding.
//!
//! Replaces `css_style_decl.js`.

pub(super) mod helpers;
mod serialize;

use serialize::{get_prio_flag, join_bg_pos_layers, serialize_css_props};

use v8::{self, FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::convert::throw_type_error;
use super::css_rules_keyframes_d1m::{
    canonicalize_css_decl_value, canonicalize_flex_shorthand, canonicalize_overflow_shorthand,
    contains_var_ci, expand_box_shorthand, format_css_color_read_value, is_css_wide_keyword,
    reconstruct_box_shorthand, shorthand_longhands, split_bg_position_xy, split_css_important,
};
use super::dom_shims_d1c::install_hidden_val;
use super::dom_wrap_sel_d1h::{def_acc_data, mk_ctor, mk_fn};
use super::finalize_window::{wm_get, wm_set, RawCb};
use super::tail_dom_canvas::{alloc_patch_slot, define_method_on, new_wm};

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

use super::v8_util::read_slot_obj;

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

fn normalize_css_prop_name(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    raw_k: &str,
    from_css_block: bool,
) -> String {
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
    let ks = v8_str(scope, t);
    call_global(scope, global, "_cssCamelToKebab", &[ks.into()])
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_else(|| t.to_ascii_lowercase())
}

fn ensure_priorities<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    raw: Local<'_, v8::Object>,
) -> Local<'s, v8::Object> {
    if let Some(p) =
        get_prop(scope, raw, "_priorities").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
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
    get_prop(scope, raw, "_ruleKind")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .filter(|s| !s.is_empty())
}

/// Clear pending-substitution (`var(...)`) shorthands that own `key`, returning
/// `false` if an `!important` owning shorthand blocks a non-important write.
fn clear_owning_var_shorthands(
    scope: &mut v8::PinScope<'_, '_>,
    props: Local<'_, v8::Object>,
    priorities: Local<'_, v8::Object>,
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
            let sh_imp = get_prio_flag(scope, Some(priorities), sh);
            if respect_existing_important && sh_imp && !is_important {
                return false;
            }
            if contains_var_ci(&sv) {
                let _ = props.delete(scope, shv.into());
                let _ = priorities.delete(scope, shv.into());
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
fn set_one_decl_slot(
    scope: &mut v8::PinScope<'_, '_>,
    props: Local<'_, v8::Object>,
    priorities: Local<'_, v8::Object>,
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
        priorities,
        key,
        is_important,
        respect_existing_important,
    ) {
        return false;
    }
    let kv = v8_str(scope, key);
    let was_imp = get_prio_flag(scope, Some(priorities), key);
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
        let imp = v8_str(scope, "important");
        let _ = priorities.set(scope, kv.into(), imp.into());
    } else {
        let _ = priorities.delete(scope, kv.into());
    }
    true
}

fn parse_css_into(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    props: Local<'_, v8::Object>,
    priorities: Local<'_, v8::Object>,
    text_val: Local<'_, v8::Value>,
    rule_kind: Option<&str>,
) {
    clear_own_props(scope, props);
    clear_own_props(scope, priorities);
    if text_val.is_null_or_undefined() || !text_val.boolean_value(scope) {
        return;
    }
    let text = text_val.to_rust_string_lossy(scope);
    for decl in super::css_rules_parse_d1m::split_css_decls(&text) {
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
                let k_str = normalize_css_prop_name(scope, global, raw_k, true);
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
                if k_str == "overflow" && !contains_var_ci(raw_v) {
                    if let Some((ox, oy)) = canonicalize_overflow_shorthand(raw_v) {
                        let oxv = v8_str(scope, &ox);
                        let oyv = v8_str(scope, &oy);
                        let _ = set_one_decl_slot(
                            scope,
                            props,
                            priorities,
                            "overflow-x",
                            oxv.into(),
                            &ox,
                            is_important,
                            true,
                            true,
                        );
                        let _ = set_one_decl_slot(
                            scope,
                            props,
                            priorities,
                            "overflow-y",
                            oyv.into(),
                            &oy,
                            is_important,
                            true,
                            true,
                        );
                    }
                    continue;
                }
                if k_str == "background-position" && !contains_var_ci(raw_v) {
                    if let Some((bx, by)) = split_bg_position_xy(raw_v) {
                        let bxv = v8_str(scope, &bx);
                        let byv = v8_str(scope, &by);
                        let _ = set_one_decl_slot(
                            scope,
                            props,
                            priorities,
                            "background-position-x",
                            bxv.into(),
                            &bx,
                            is_important,
                            true,
                            true,
                        );
                        let _ = set_one_decl_slot(
                            scope,
                            props,
                            priorities,
                            "background-position-y",
                            byv.into(),
                            &by,
                            is_important,
                            true,
                            true,
                        );
                    }
                    continue;
                }
                if k_str == "flex" && !contains_var_ci(raw_v) {
                    if let Some((g, s, b)) = canonicalize_flex_shorthand(raw_v) {
                        let gv = v8_str(scope, &g);
                        let sv = v8_str(scope, &s);
                        let bv = v8_str(scope, &b);
                        let _ = set_one_decl_slot(
                            scope,
                            props,
                            priorities,
                            "flex-grow",
                            gv.into(),
                            &g,
                            is_important,
                            true,
                            true,
                        );
                        let _ = set_one_decl_slot(
                            scope,
                            props,
                            priorities,
                            "flex-shrink",
                            sv.into(),
                            &s,
                            is_important,
                            true,
                            true,
                        );
                        let _ = set_one_decl_slot(
                            scope,
                            props,
                            priorities,
                            "flex-basis",
                            bv.into(),
                            &b,
                            is_important,
                            true,
                            true,
                        );
                    }
                    continue;
                }
                if !contains_var_ci(raw_v) {
                    if let Some(expanded) = expand_box_shorthand(&k_str, raw_v) {
                        if let Some(pairs) = expanded {
                            let _ = clear_owning_var_shorthands(
                                scope,
                                props,
                                priorities,
                                &k_str,
                                is_important,
                                true,
                            );
                            for (lh, lv) in pairs {
                                let lvv = v8_str(scope, &lv);
                                let _ = set_one_decl_slot(
                                    scope,
                                    props,
                                    priorities,
                                    lh,
                                    lvv.into(),
                                    &lv,
                                    is_important,
                                    true,
                                    true,
                                );
                            }
                        }
                        continue;
                    }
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
                let kv = v8_str(scope, &k_str);
                let vv = v8_str(scope, &canon_v);
                let accepted =
                    call_global(scope, global, "_cssDeclAccepted", &[kv.into(), vv.into()])
                        .map(|v| v.boolean_value(scope))
                        .unwrap_or(false);
                if accepted {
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
                        if !get_prio_flag(scope, Some(priorities), lh) || is_important {
                            let _ = props.delete(scope, lhk.into());
                            let _ = priorities.delete(scope, lhk.into());
                        }
                    }
                    let _ = set_one_decl_slot(
                        scope,
                        props,
                        priorities,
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

fn decl_slot_state<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'s, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let raw = super::dispatch::unwrap_platform_proxy(scope, this)?;
    let wm = get_prop(scope, global, "__diting_cssDeclWm")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    wm_get(scope, wm, raw.into()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

pub(super) fn css_decl_pull(scope: &mut v8::PinScope<'_, '_>, this: Local<'_, v8::Object>) {
    let Some(raw) = super::dispatch::unwrap_platform_proxy(scope, this) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let Some(st) = decl_slot_state(scope, global, raw) else {
        return;
    };
    let Some(owner) = get_prop(scope, st, "owner")
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let sk = v8_str(scope, "style");
    let Some(attr) = call_method(scope, owner, "getAttribute", &[sk.into()]) else {
        return;
    };
    if let Some(last) = get_prop(scope, st, "last") {
        if attr.strict_equals(last) {
            return;
        }
    }
    if let Some(props) =
        get_prop(scope, raw, "_props").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let priorities = ensure_priorities(scope, raw);
        let rk = decl_rule_kind(scope, raw);
        parse_css_into(scope, global, props, priorities, attr, rk.as_deref());
    }
    set_prop(scope, st, "last", attr);
}

fn css_decl_push(scope: &mut v8::PinScope<'_, '_>, this: Local<'_, v8::Object>) {
    let Some(raw) = super::dispatch::unwrap_platform_proxy(scope, this) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let Some(st) = decl_slot_state(scope, global, raw) else {
        return;
    };
    let Some(owner) = get_prop(scope, st, "owner")
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        if let Some(rule) = get_prop(scope, raw, "_parentRule")
            .filter(|v| !v.is_null_or_undefined())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if let Some(sheet) = get_prop(scope, rule, "parentStyleSheet")
                .filter(|v| !v.is_null_or_undefined())
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let tr = v8::Boolean::new(scope, true);
                install_hidden_val(scope, sheet, "_cssomEdited", tr.into());
                let _ = call_method(scope, sheet, "_cssomChanged", &[]);
            }
        }
        return;
    };
    let Some(props) =
        get_prop(scope, raw, "_props").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let priorities =
        get_prop(scope, raw, "_priorities").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let text = serialize_css_props(scope, props, priorities);
    let tv = v8_str(scope, &text);
    set_prop(scope, st, "last", tv.into());
    let sk = v8_str(scope, "style");
    // CSSOM §6.7.2: updating the style attribute ALWAYS writes `setAttribute("style", text)`
    // (including `""`), never removing the attribute.
    let _ = call_method(scope, owner, "setAttribute", &[sk.into(), tv.into()]);
    // HTML §6.6.3: setting `display: none` on the focused element or an ancestor clears focus.
    let disp_k = v8_str(scope, "display");
    if props.get(scope, disp_k.into()).is_some_and(|v| {
        v.is_string() && v.to_rust_string_lossy(scope).eq_ignore_ascii_case("none")
    }) {
        if let Some(doc) =
            get_prop(scope, global, "document").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if let Some(ae) =
                get_prop(scope, doc, "activeElement").filter(|v| v.is_object() && !v.is_null())
            {
                let hidden_focus = ae.strict_equals(owner.into())
                    || call_method(scope, owner, "contains", &[ae])
                        .is_some_and(|v| v.boolean_value(scope));
                if hidden_focus {
                    if let Some(ops) = get_prop(scope, global, "_OPS")
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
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

unsafe extern "C" fn cb_new_css_decl(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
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
        ReturnValue::from_function_callback_info(info).set(o.into());
    }
}

unsafe extern "C" fn cb_css_decl_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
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
    let mut pd = v8::PropertyDescriptor::new_from_value_writable(props.into(), true);
    pd.set_enumerable(false);
    pd.set_configurable(true);
    let _ = this.define_property(scope, pk.into(), &pd);
    let prios = v8::Object::new(scope);
    let prk = v8_str(scope, "_priorities");
    let mut prd = v8::PropertyDescriptor::new_from_value_writable(prios.into(), true);
    prd.set_enumerable(false);
    prd.set_configurable(true);
    let _ = this.define_property(scope, prk.into(), &prd);

    if let Some(wm) = get_prop(scope, global, "__diting_cssDeclWm")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let st = v8::Object::new(scope);
        let owner = args.get(0);
        let owner_v: Local<v8::Value> = if owner.is_null_or_undefined() {
            v8::null(scope).into()
        } else {
            owner
        };
        let null_v = v8::null(scope);
        set_prop(scope, st, "owner", owner_v);
        set_prop(scope, st, "last", null_v.into());
        wm_set(scope, wm, this.into(), st.into());
    }
    let _ = call_global(scope, global, "__hideOwn", &[this.into()]);
}

fn require_css_decl<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let Some(raw) = super::dispatch::unwrap_platform_proxy(scope, this) else {
        super::convert::illegal_invocation(scope);
        return None;
    };
    if decl_slot_state(scope, global, raw).is_none()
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

unsafe extern "C" fn cb_css_decl_set_property(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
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
    css_decl_pull(scope, raw);
    let Some(props) =
        get_prop(scope, raw, "_props").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let priorities = ensure_priorities(scope, raw);
    let name_raw = args.get(0).to_rust_string_lossy(scope);
    let k_str = normalize_css_prop_name(scope, global, &name_raw, false);
    let rk = decl_rule_kind(scope, raw);
    if k_str.is_empty()
        || !helpers::is_known_css_property(&k_str, rk.as_deref())
        || !helpers::prop_allowed_in_rule_kind(rk.as_deref(), &k_str)
    {
        return;
    }
    let kv = v8_str(scope, &k_str);
    let val = args.get(1);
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
                            let _ = priorities.delete(scope, pk);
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
                    let _ = priorities.delete(scope, dkv.into());
                    changed = true;
                }
            }
        }
    } else {
        // CSSOM §6.7.2: priority must be "" or ASCII case-insensitive "important",
        // otherwise setProperty returns without modifying the declaration.
        let prio_arg = args.get(2);
        let is_important = if prio_arg.is_undefined() || prio_arg.is_null() {
            false
        } else {
            let p_str = prio_arg.to_rust_string_lossy(scope);
            if p_str.is_empty() {
                false
            } else if p_str.eq_ignore_ascii_case("important") {
                true
            } else {
                return;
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
        if k_str == "overflow" && !contains_var_ci(&v_str) {
            let Some((ox, oy)) = canonicalize_overflow_shorthand(v_str.trim()) else {
                return;
            };
            let _ = props.delete(scope, kv.into());
            let _ = priorities.delete(scope, kv.into());
            let oxv = v8_str(scope, &ox);
            let oyv = v8_str(scope, &oy);
            changed |= set_one_decl_slot(
                scope,
                props,
                priorities,
                "overflow-x",
                oxv.into(),
                &ox,
                is_important,
                false,
                false,
            );
            changed |= set_one_decl_slot(
                scope,
                props,
                priorities,
                "overflow-y",
                oyv.into(),
                &oy,
                is_important,
                false,
                false,
            );
        } else if k_str == "background-position" && !contains_var_ci(&v_str) {
            let Some((bx, by)) = split_bg_position_xy(v_str.trim()) else {
                return;
            };
            let _ = props.delete(scope, kv.into());
            let _ = priorities.delete(scope, kv.into());
            let bxv = v8_str(scope, &bx);
            let byv = v8_str(scope, &by);
            changed |= set_one_decl_slot(
                scope,
                props,
                priorities,
                "background-position-x",
                bxv.into(),
                &bx,
                is_important,
                false,
                false,
            );
            changed |= set_one_decl_slot(
                scope,
                props,
                priorities,
                "background-position-y",
                byv.into(),
                &by,
                is_important,
                false,
                false,
            );
        } else if k_str == "flex" && !contains_var_ci(&v_str) {
            let Some((g, s, b)) = canonicalize_flex_shorthand(v_str.trim()) else {
                return;
            };
            let _ = props.delete(scope, kv.into());
            let _ = priorities.delete(scope, kv.into());
            let gv = v8_str(scope, &g);
            let sv = v8_str(scope, &s);
            let bv = v8_str(scope, &b);
            changed |= set_one_decl_slot(
                scope,
                props,
                priorities,
                "flex-grow",
                gv.into(),
                &g,
                is_important,
                false,
                false,
            );
            changed |= set_one_decl_slot(
                scope,
                props,
                priorities,
                "flex-shrink",
                sv.into(),
                &s,
                is_important,
                false,
                false,
            );
            changed |= set_one_decl_slot(
                scope,
                props,
                priorities,
                "flex-basis",
                bv.into(),
                &b,
                is_important,
                false,
                false,
            );
        } else if !contains_var_ci(&v_str) && expand_box_shorthand(&k_str, v_str.trim()).is_some() {
            let Some(Some(pairs)) = expand_box_shorthand(&k_str, v_str.trim()) else {
                return;
            };
            let _ =
                clear_owning_var_shorthands(scope, props, priorities, &k_str, is_important, false);
            let _ = props.delete(scope, kv.into());
            let _ = priorities.delete(scope, kv.into());
            for (lh, lv) in pairs {
                let lvv = v8_str(scope, &lv);
                changed |= set_one_decl_slot(
                    scope,
                    props,
                    priorities,
                    lh,
                    lvv.into(),
                    &lv,
                    is_important,
                    false,
                    false,
                );
            }
        } else {
            let Some(canon_str) = canonicalize_css_decl_value(&k_str, &v_str) else {
                return;
            };
            let vv = v8_str(scope, &canon_str);
            let c_val: Option<Local<v8::Value>> = if k_str == "font-family" {
                call_global(scope, global, "_cssFontFamilyCanon", &[vv.into()])
            } else {
                Some(vv.into())
            };
            if let Some(cv) = c_val {
                if !cv.is_null() {
                    let accepted =
                        call_global(scope, global, "_cssDeclAccepted", &[kv.into(), vv.into()])
                            .map(|v| v.boolean_value(scope))
                            .unwrap_or(false);
                    if accepted {
                        if contains_var_ci(&canon_str) {
                            if let Some(lhs) = shorthand_longhands(&k_str) {
                                for &lh in lhs {
                                    let lhk = v8_str(scope, lh);
                                    let _ = props.delete(scope, lhk.into());
                                    let _ = priorities.delete(scope, lhk.into());
                                }
                            }
                        }
                        let cv_str = cv.to_rust_string_lossy(scope);
                        changed |= set_one_decl_slot(
                            scope,
                            props,
                            priorities,
                            &k_str,
                            cv,
                            &cv_str,
                            is_important,
                            false,
                            false,
                        );
                    }
                }
            }
        }
    }
    if changed {
        css_decl_push(scope, raw);
    }
}

unsafe extern "C" fn cb_css_decl_remove_property(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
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
    let Some(props) =
        get_prop(scope, raw, "_props").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        ReturnValue::from_function_callback_info(info).set(v8_str(scope, "").into());
        return;
    };
    let name_raw = args.get(0).to_rust_string_lossy(scope);
    let k_str = normalize_css_prop_name(scope, global, &name_raw, false);
    if k_str.is_empty() {
        ReturnValue::from_function_callback_info(info).set(v8_str(scope, "").into());
        return;
    }
    let prios =
        get_prop(scope, raw, "_priorities").and_then(|v| Local::<v8::Object>::try_from(v).ok());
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
        ReturnValue::from_function_callback_info(info).set(v8_str(scope, "").into());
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
    ReturnValue::from_function_callback_info(info).set(v8_str(scope, &old_str).into());
}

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

unsafe extern "C" fn cb_css_decl_get_property_value(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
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
    let Some(props) =
        get_prop(scope, raw_decl, "_props").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        if this.is_proxy() {
            if let Some(f) = get_prop(scope, this, "getPropertyValue")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                if let Some(res) = f.call(scope, this.into(), &[args.get(0)]) {
                    ReturnValue::from_function_callback_info(info).set(res);
                    return;
                }
            }
        }
        ReturnValue::from_function_callback_info(info).set(v8_str(scope, "").into());
        return;
    };
    let name_raw = args.get(0).to_rust_string_lossy(scope);
    let k_str = normalize_css_prop_name(scope, global, &name_raw, false);
    if k_str.is_empty() {
        ReturnValue::from_function_callback_info(info).set(v8_str(scope, "").into());
        return;
    }
    let prios = get_prop(scope, raw_decl, "_priorities")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let raw = read_decl_prop_value(scope, props, prios, &k_str);
    let formatted = format_css_color_read_value(&k_str, &raw);
    let out = v8_str(scope, &formatted);
    ReturnValue::from_function_callback_info(info).set(out.into());
}

unsafe extern "C" fn cb_css_decl_get_property_priority(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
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
    let out_str = get_prop(scope, raw, "_priorities")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|prios| {
            let name_raw = args.get(0).to_rust_string_lossy(scope);
            let k_str = normalize_css_prop_name(scope, global, &name_raw, false);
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
    ReturnValue::from_function_callback_info(info).set(out.into());
}

unsafe extern "C" fn cb_css_decl_csstext_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let Some(raw) = require_css_decl(scope, global, this) else {
        return;
    };
    css_decl_pull(scope, raw);
    let prios =
        get_prop(scope, raw, "_priorities").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let text = get_prop(scope, raw, "_props")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .map(|p| serialize_css_props(scope, p, prios))
        .unwrap_or_default();
    let out = v8_str(scope, &text);
    ReturnValue::from_function_callback_info(info).set(out.into());
}

unsafe extern "C" fn cb_css_decl_csstext_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let Some(raw) = require_css_decl(scope, global, this) else {
        return;
    };
    if let Some(props) =
        get_prop(scope, raw, "_props").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let priorities = ensure_priorities(scope, raw);
        let rk = decl_rule_kind(scope, raw);
        parse_css_into(scope, global, props, priorities, args.get(0), rk.as_deref());
    }
    css_decl_push(scope, raw);
}

unsafe extern "C" fn cb_css_decl_length_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let Some(raw) = require_css_decl(scope, global, this) else {
        return;
    };
    css_decl_pull(scope, raw);
    let len = get_prop(scope, raw, "_props")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|p| p.get_own_property_names(scope, v8::GetPropertyNamesArgs::default()))
        .map(|k| k.length())
        .unwrap_or(0);
    let out = v8::Integer::new_from_unsigned(scope, len);
    ReturnValue::from_function_callback_info(info).set(out.into());
}

unsafe extern "C" fn cb_css_decl_item(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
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
            let props = get_prop(scope, raw, "_props")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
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
    ReturnValue::from_function_callback_info(info).set(out);
}

pub fn install_css_style_decl(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(wm) = new_wm(scope, global) else {
        return;
    };
    install_hidden_val(scope, global, "__diting_cssDeclWm", wm.into());

    let ctrl = v8::Object::new(scope);
    let fl = v8::Boolean::new(scope, false);
    set_prop(scope, ctrl, "mint", fl.into());
    let ctrl_slot = alloc_patch_slot(scope, global, ctrl.into());
    let ctrl_v: Local<v8::Value> = v8::Integer::new(scope, ctrl_slot).into();

    let ctor = mk_ctor(scope, cb_css_decl_ctor, "CSSStyleDeclaration", 0, ctrl_v);
    if let Some(proto) = get_prop(scope, ctor.into(), "prototype")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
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
