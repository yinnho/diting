//! Phase D1h: CSSStyleDeclaration native binding.
//!
//! Replaces `css_style_decl.js`.

use v8::{self, FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::convert::throw_type_error;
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

/// Pure-Rust implementation of Chrome's comma-space formatting for `rgb()`/`rgba()`
/// inside `color` / `*-color` property values.
fn format_css_color_read_value(name: &str, value: &str) -> String {
    if value.is_empty() || (name != "color" && !name.ends_with("-color")) {
        return value.to_string();
    }
    let bytes = value.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len + 8);
    let mut i = 0;
    while i < len {
        // Case-insensitive check for "rgb(" or "rgba("
        let rem = &value[i..];
        let prefix_len = if rem
            .get(..5)
            .is_some_and(|p| p.eq_ignore_ascii_case("rgba("))
        {
            Some(5)
        } else if rem.get(..4).is_some_and(|p| p.eq_ignore_ascii_case("rgb(")) {
            Some(4)
        } else {
            None
        };
        if let Some(plen) = prefix_len {
            if let Some(close_rel) = rem[plen..].find(')') {
                let inner = &rem[plen..plen + close_rel];
                if inner.contains(',') {
                    out.push_str(&rem[..plen]);
                    let mut first = true;
                    for part in inner.split(',') {
                        if !first {
                            out.push_str(", ");
                        }
                        first = false;
                        out.push_str(part.trim());
                    }
                    out.push(')');
                    i += plen + close_rel + 1;
                    continue;
                }
            }
        }
        let ch = rem.chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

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

/// Split a trailing CSS `!important` annotation (`! important`, ASCII
/// case-insensitive, per CSS Syntax §8.2) from a declaration value.
fn split_css_important(raw: &str) -> (&str, bool) {
    let trimmed = raw.trim();
    if trimmed.len() < 10 {
        return (trimmed, false);
    }
    let tail_start = trimmed.len() - 9;
    if !trimmed.is_char_boundary(tail_start)
        || !trimmed[tail_start..].eq_ignore_ascii_case("important")
    {
        return (trimmed, false);
    }
    let before_kw = trimmed[..tail_start].trim_end_matches(|c: char| c.is_ascii_whitespace());
    if let Some(val) = before_kw.strip_suffix('!') {
        (
            val.trim_end_matches(|c: char| c.is_ascii_whitespace()),
            true,
        )
    } else {
        (trimmed, false)
    }
}

fn is_css_wide_keyword(s: &str) -> bool {
    s.eq_ignore_ascii_case("inherit")
        || s.eq_ignore_ascii_case("initial")
        || s.eq_ignore_ascii_case("unset")
        || s.eq_ignore_ascii_case("revert")
        || s.eq_ignore_ascii_case("revert-layer")
}

fn is_css_value_function(s: &str) -> bool {
    let Some(open) = s.find('(') else {
        return false;
    };
    if open == 0 || !s.ends_with(')') {
        return false;
    }
    let name = &s[..open];
    if !name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return false;
    }
    let mut depth = 0i32;
    for b in s[open..].bytes() {
        match b {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth < 0 {
                    return false;
                }
            }
            _ => {}
        }
    }
    depth == 0
}

fn parse_css_number(s: &str) -> Option<f64> {
    let bytes = s.as_bytes();
    if bytes.is_empty() {
        return None;
    }
    let mut i = 0;
    if bytes[i] == b'+' || bytes[i] == b'-' {
        i += 1;
    }
    let mut saw_digit = false;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        saw_digit = true;
        i += 1;
    }
    if i < bytes.len() && bytes[i] == b'.' {
        i += 1;
        let frac_start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            saw_digit = true;
            i += 1;
        }
        // CSS Syntax §4.3.3: a decimal point MUST be followed by at least one digit.
        if i == frac_start {
            return None;
        }
    }
    if !saw_digit {
        return None;
    }
    if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
        i += 1;
        if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
            i += 1;
        }
        let exp_start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i == exp_start {
            return None;
        }
    }
    if i != bytes.len() {
        return None;
    }
    let n = s.parse::<f64>().ok()?;
    n.is_finite().then_some(n)
}

fn format_css_number(n: f64) -> String {
    let norm = if n == 0.0 { 0.0 } else { n };
    norm.to_string()
}

fn parse_css_integer(s: &str) -> Option<i64> {
    let bytes = s.as_bytes();
    if bytes.is_empty() {
        return None;
    }
    let start = usize::from(bytes[0] == b'+' || bytes[0] == b'-');
    if start >= bytes.len() || !bytes[start..].iter().all(u8::is_ascii_digit) {
        return None;
    }
    s.parse::<i64>().ok()
}

/// CSSOM §6.7.2 specified-value validation and canonical `<number>` / `<integer>`
/// serialization for numeric CSS properties.
///
/// Crucially, `opacity: .55` MUST serialize as `"0.55"` (canonical `<number>`):
/// legacy jQuery 1.x capability-tests `/^0.55$/.test(a.style.opacity)` and falls
/// back to IE8 `style.removeAttribute("filter")` when leading zero is omitted.
fn has_top_level_colon(s: &str) -> bool {
    let mut quote: u8 = 0;
    let mut paren: i32 = 0;
    let mut esc = false;
    for b in s.bytes() {
        if esc {
            esc = false;
            continue;
        }
        if b == b'\\' {
            esc = true;
            continue;
        }
        if quote != 0 {
            if b == quote {
                quote = 0;
            }
            continue;
        }
        match b {
            b'"' | b'\'' => quote = b,
            b'(' => paren += 1,
            b')' => paren = (paren - 1).max(0),
            b':' if paren == 0 => return true,
            _ => {}
        }
    }
    false
}

fn canonicalize_css_decl_value(prop: &str, raw: &str) -> Option<String> {
    if prop.starts_with("--") {
        return Some(raw.to_string());
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() || has_top_level_colon(trimmed) {
        return None;
    }
    match prop {
        "opacity"
        | "fill-opacity"
        | "stroke-opacity"
        | "flood-opacity"
        | "stop-opacity"
        | "shape-image-threshold" => {
            if is_css_wide_keyword(trimmed) {
                return Some(trimmed.to_ascii_lowercase());
            }
            if is_css_value_function(trimmed) {
                return Some(trimmed.to_string());
            }
            if let Some(pct) = trimmed.strip_suffix('%') {
                let n = parse_css_number(pct)?;
                return Some(format!("{}%", format_css_number(n)));
            }
            let n = parse_css_number(trimmed)?;
            Some(format_css_number(n))
        }
        "flex-grow" | "flex-shrink" => {
            if is_css_wide_keyword(trimmed) {
                return Some(trimmed.to_ascii_lowercase());
            }
            if is_css_value_function(trimmed) {
                return Some(trimmed.to_string());
            }
            let n = parse_css_number(trimmed)?;
            if n < 0.0 {
                return None;
            }
            Some(format_css_number(n))
        }
        "z-index" => {
            if trimmed.eq_ignore_ascii_case("auto") || is_css_wide_keyword(trimmed) {
                return Some(trimmed.to_ascii_lowercase());
            }
            if is_css_value_function(trimmed) {
                return Some(trimmed.to_string());
            }
            let n = parse_css_integer(trimmed)?;
            Some(n.to_string())
        }
        "order" => {
            if is_css_wide_keyword(trimmed) {
                return Some(trimmed.to_ascii_lowercase());
            }
            if is_css_value_function(trimmed) {
                return Some(trimmed.to_string());
            }
            let n = parse_css_integer(trimmed)?;
            Some(n.to_string())
        }
        _ => Some(trimmed.to_string()),
    }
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

fn serialize_css_props(
    scope: &mut v8::PinScope<'_, '_>,
    props: Local<'_, v8::Object>,
    priorities: Option<Local<'_, v8::Object>>,
) -> String {
    let entries = own_string_entries(scope, props);
    if entries.is_empty() {
        return String::new();
    }
    let mut out = String::new();
    for (idx, (k, v)) in entries.iter().enumerate() {
        if idx > 0 {
            out.push_str("; ");
        }
        out.push_str(k);
        out.push_str(": ");
        out.push_str(v);
        if let Some(prios) = priorities {
            let kv = v8_str(scope, k);
            if prios
                .get(scope, kv.into())
                .is_some_and(|pv| pv.is_string() && pv.to_rust_string_lossy(scope) == "important")
            {
                out.push_str(" !important");
            }
        }
    }
    out.push(';');
    out
}

fn parse_css_into(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    props: Local<'_, v8::Object>,
    priorities: Local<'_, v8::Object>,
    text_val: Local<'_, v8::Value>,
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
                let raw_v_full = decl[colon + 1..].trim();
                if raw_k.is_empty() || raw_v_full.is_empty() {
                    continue;
                }
                let (raw_v, is_important) = split_css_important(raw_v_full);
                if raw_v.is_empty() {
                    continue;
                }
                let rk = v8_str(scope, raw_k);
                let k_val = call_global(scope, global, "_cssCamelToKebab", &[rk.into()]);
                let k_str = k_val
                    .filter(|v| v.is_string())
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                if k_str.is_empty() {
                    continue;
                }
                let Some(canon_v) = canonicalize_css_decl_value(&k_str, raw_v) else {
                    continue;
                };
                let kv = v8_str(scope, &k_str);
                let vv = v8_str(scope, &canon_v);
                let accepted =
                    call_global(scope, global, "_cssDeclAccepted", &[kv.into(), vv.into()])
                        .map(|v| v.boolean_value(scope))
                        .unwrap_or(false);
                if accepted {
                    let _ = props.set(scope, kv.into(), vv.into());
                    if is_important {
                        let imp = v8_str(scope, "important");
                        let _ = priorities.set(scope, kv.into(), imp.into());
                    } else {
                        let _ = priorities.delete(scope, kv.into());
                    }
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
        parse_css_into(scope, global, props, priorities, attr);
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
    if !text.is_empty() {
        let _ = call_method(scope, owner, "setAttribute", &[sk.into(), tv.into()]);
    } else {
        let _ = call_method(scope, owner, "removeAttribute", &[sk.into()]);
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
    let name_s = v8_str(scope, &name_raw);
    let k_str = call_global(scope, global, "_cssCamelToKebab", &[name_s.into()])
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let kv = v8_str(scope, &k_str);
    let val = args.get(1);
    if val.is_null_or_undefined() || (val.is_string() && val.to_rust_string_lossy(scope).is_empty())
    {
        let _ = props.delete(scope, kv.into());
        let _ = priorities.delete(scope, kv.into());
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
        let v_str = val.to_rust_string_lossy(scope);
        // CSSOM §6.7.2: `!important` in the value argument of setProperty is invalid
        // for standard properties and must be ignored.
        if !k_str.starts_with("--") && split_css_important(&v_str).1 {
            return;
        }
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
                    let _ = props.set(scope, kv.into(), cv);
                    if is_important {
                        let imp = v8_str(scope, "important");
                        let _ = priorities.set(scope, kv.into(), imp.into());
                    } else {
                        let _ = priorities.delete(scope, kv.into());
                    }
                }
            }
        }
    }
    css_decl_push(scope, raw);
}

unsafe extern "C" fn cb_css_decl_remove_property(info: *const FunctionCallbackInfo) {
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
    let Some(props) =
        get_prop(scope, raw, "_props").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        ReturnValue::from_function_callback_info(info).set(v8_str(scope, "").into());
        return;
    };
    let name_raw = args.get(0).to_rust_string_lossy(scope);
    let name_s = v8_str(scope, &name_raw);
    let k_str = call_global(scope, global, "_cssCamelToKebab", &[name_s.into()])
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let kv = v8_str(scope, &k_str);
    let old = props
        .get(scope, kv.into())
        .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
        .unwrap_or_else(|| v8_str(scope, "").into());
    let _ = props.delete(scope, kv.into());
    if let Some(prios) =
        get_prop(scope, raw, "_priorities").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let _ = prios.delete(scope, kv.into());
    }
    css_decl_push(scope, raw);
    ReturnValue::from_function_callback_info(info).set(old);
}

unsafe extern "C" fn cb_css_decl_get_property_value(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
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
    let name_s = v8_str(scope, &name_raw);
    let k_str = call_global(scope, global, "_cssCamelToKebab", &[name_s.into()])
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let kv = v8_str(scope, &k_str);
    let raw = props
        .get(scope, kv.into())
        .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let formatted = format_css_color_read_value(&k_str, &raw);
    let out = v8_str(scope, &formatted);
    ReturnValue::from_function_callback_info(info).set(out.into());
}

unsafe extern "C" fn cb_css_decl_get_property_priority(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(raw) = require_css_decl(scope, global, args.this()) else {
        return;
    };
    css_decl_pull(scope, raw);
    let out_str = get_prop(scope, raw, "_priorities")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|prios| {
            let name_raw = args.get(0).to_rust_string_lossy(scope);
            let name_s = v8_str(scope, &name_raw);
            let k_str = call_global(scope, global, "_cssCamelToKebab", &[name_s.into()])
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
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
        parse_css_into(scope, global, props, priorities, args.get(0));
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
