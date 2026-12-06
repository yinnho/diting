//! Phase D1l: Native CSS Media Queries (`MediaQueryList`, `matchMedia`,
//! `__diting_mqRecompute`, `__diting_mqFlush`, `_MQ_PERSONA_BOOL`,
//! `_MQ_MOBILE_TABLE`, `_MQ_TOUCH_TABLE`).
//!
//! Replaces: `media_queries.js`

use v8::{self, FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::convert::throw_type_error;
use super::dom_shims_d1c::install_hidden_val;
use super::dom_wrap_sel_d1h::{def_acc_data, mk_ctor, mk_fn};
use super::finalize_window::{make_native_fn, wm_get, wm_set, RawCb};
use super::tail_dom_canvas::{alloc_patch_slot, new_wm, read_patch_slot};

pub(crate) fn media_queries_d1l_external_refs() -> [RawCb; 8] {
    [
        cb_mq_recompute,
        cb_mql_ctor,
        cb_mql_matches_get,
        cb_mql_media_get,
        cb_mql_add_listener,
        cb_mql_remove_listener,
        cb_mq_flush,
        cb_match_media,
    ]
}

const MQ_PERSONA_BOOL: &[(&str, &[(&str, bool)])] = &[
    ("prefers-color-scheme", &[("light", true), ("dark", false)]),
    (
        "prefers-reduced-motion",
        &[("no-preference", true), ("reduce", false)],
    ),
    (
        "prefers-reduced-transparency",
        &[("no-preference", true), ("reduce", false)],
    ),
    (
        "color-gamut",
        &[("srgb", true), ("p3", false), ("rec2020", false)],
    ),
    ("dynamic-range", &[("standard", true), ("high", false)]),
    (
        "display-mode",
        &[
            ("browser", true),
            ("standalone", false),
            ("minimal-ui", false),
            ("fullscreen", false),
            ("window-controls-overlay", false),
        ],
    ),
    (
        "pointer",
        &[("fine", true), ("coarse", false), ("none", false)],
    ),
    (
        "any-pointer",
        &[("fine", true), ("coarse", false), ("none", false)],
    ),
    ("hover", &[("hover", true), ("none", false)]),
    ("any-hover", &[("hover", true), ("none", false)]),
];

const MQ_MOBILE_TABLE: &[(&str, &[(&str, bool)])] = &[
    ("prefers-color-scheme", &[("light", true), ("dark", false)]),
    (
        "prefers-reduced-motion",
        &[("no-preference", true), ("reduce", false)],
    ),
    (
        "prefers-reduced-transparency",
        &[("no-preference", true), ("reduce", false)],
    ),
    (
        "color-gamut",
        &[("srgb", true), ("p3", false), ("rec2020", false)],
    ),
    ("dynamic-range", &[("standard", true), ("high", false)]),
    (
        "display-mode",
        &[
            ("browser", true),
            ("standalone", false),
            ("minimal-ui", false),
            ("fullscreen", false),
            ("window-controls-overlay", false),
        ],
    ),
    (
        "pointer",
        &[("coarse", true), ("fine", false), ("none", false)],
    ),
    (
        "any-pointer",
        &[("coarse", true), ("fine", false), ("none", false)],
    ),
    ("hover", &[("none", true), ("hover", false)]),
    ("any-hover", &[("none", true), ("hover", false)]),
];

const MQ_TOUCH_TABLE: &[(&str, &[(&str, bool)])] = &[
    (
        "pointer",
        &[("coarse", true), ("fine", false), ("none", false)],
    ),
    (
        "any-pointer",
        &[("coarse", true), ("fine", false), ("none", false)],
    ),
    ("hover", &[("none", true), ("hover", false)]),
    ("any-hover", &[("none", true), ("hover", false)]),
];

// Shared state slot layout (Array len 2):
// 0: mql_state WeakMap (MediaQueryList -> Array[query_str, last_bool])
// 1: mql_registry Array (tracked MediaQueryList instances)

fn mq_state<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
) -> Option<Local<'s, v8::Array>> {
    read_patch_slot(scope, global, slot).and_then(|v| Local::<v8::Array>::try_from(v).ok())
}

fn build_bool_table<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    entries: &[(&str, &[(&str, bool)])],
) -> Local<'s, v8::Object> {
    let root = v8::Object::new(scope);
    for &(feat, vals) in entries {
        let sub = v8::Object::new(scope);
        for &(vk, vb) in vals {
            let bv = v8::Boolean::new(scope, vb);
            set_prop(scope, sub, vk, bv.into());
        }
        set_prop(scope, root, feat, sub.into());
    }
    root
}

fn parse_js_float_prefix(s: &str) -> f64 {
    let bytes = s.trim_start().as_bytes();
    let mut i = 0;
    if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
        i += 1;
    }
    let mut has_digit = false;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        has_digit = true;
        i += 1;
    }
    if i < bytes.len() && bytes[i] == b'.' {
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            has_digit = true;
            i += 1;
        }
    }
    if !has_digit {
        return f64::NAN;
    }
    let save = i;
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
            i = save;
        }
    }
    s.trim_start()[..i].parse::<f64>().unwrap_or(f64::NAN)
}

fn mq_parse_px(value: &str) -> f64 {
    let s = value.trim().to_ascii_lowercase();
    let num = parse_js_float_prefix(&s);
    if !num.is_finite() {
        return f64::NAN;
    }
    if s.ends_with("rem") || s.ends_with("em") || s.ends_with("pc") {
        return num * 16.0;
    }
    if s.ends_with("pt") {
        return num * (96.0 / 72.0);
    }
    if s.ends_with("in") {
        return num * 96.0;
    }
    if s.ends_with("cm") {
        return num * (96.0 / 2.54);
    }
    if s.ends_with("mm") {
        return num * (96.0 / 25.4);
    }
    num
}

fn mq_cmp(a: f64, op: &str, b: f64) -> bool {
    match op {
        "<" => a < b,
        "<=" => a <= b,
        ">" => a > b,
        ">=" => a >= b,
        _ => (a - b).abs() < 1e-6,
    }
}

fn parse_range_op(s: &str) -> Option<(&str, &str)> {
    if let Some(rest) = s.strip_prefix("<=") {
        Some(("<=", rest))
    } else if let Some(rest) = s.strip_prefix(">=") {
        Some((">=", rest))
    } else if let Some(rest) = s.strip_prefix('<') {
        Some(("<", rest))
    } else if let Some(rest) = s.strip_prefix('>') {
        Some((">", rest))
    } else if let Some(rest) = s.strip_prefix('=') {
        Some(("=", rest))
    } else {
        None
    }
}

fn take_range_token(s: &str) -> (&str, &str) {
    let s = s.trim_start();
    let end = s
        .find(|c: char| c.is_ascii_whitespace() || matches!(c, '<' | '>' | '='))
        .unwrap_or(s.len());
    (&s[..end], &s[end..])
}

fn mq_range(expr: &str, vw: f64, vh: f64) -> bool {
    let (t1, r1) = take_range_token(expr);
    if t1.is_empty() {
        return false;
    }
    let Some((op1, r2)) = parse_range_op(r1.trim_start()) else {
        return false;
    };
    let (t2, r3) = take_range_token(r2);
    if t2.is_empty() {
        return false;
    }
    let r3t = r3.trim();
    if r3t.is_empty() {
        // Single comparison: t1 op1 t2
        let l = t1.to_ascii_lowercase();
        let r = t2.to_ascii_lowercase();
        if l == "width" || l == "height" {
            let rhs = mq_parse_px(&r);
            return rhs.is_finite() && mq_cmp(if l == "width" { vw } else { vh }, op1, rhs);
        }
        if r == "width" || r == "height" {
            let lhs = mq_parse_px(&l);
            return lhs.is_finite() && mq_cmp(lhs, op1, if r == "width" { vw } else { vh });
        }
        return false;
    }
    // Double comparison: t1 op1 (width|height) op2 t3
    if op1 == "=" {
        return false;
    }
    let Some((op2, r4)) = parse_range_op(r3t) else {
        return false;
    };
    if op2 == "=" {
        return false;
    }
    let (t3, r5) = take_range_token(r4);
    if t3.is_empty() || !r5.trim().is_empty() {
        return false;
    }
    let mid_name = t2.to_ascii_lowercase();
    if mid_name != "width" && mid_name != "height" {
        return false;
    }
    let same_dir = (op1.starts_with('<') && op2.starts_with('<'))
        || (op1.starts_with('>') && op2.starts_with('>'));
    if !same_dir {
        return false;
    }
    let lhs = mq_parse_px(t1);
    let rhs = mq_parse_px(t3);
    let mid = if mid_name == "width" { vw } else { vh };
    lhs.is_finite() && rhs.is_finite() && mq_cmp(lhs, op1, mid) && mq_cmp(mid, op2, rhs)
}

fn lookup_bool_in_obj(
    scope: &mut v8::PinScope<'_, '_>,
    table: Local<'_, v8::Object>,
    feature: &str,
    value: &str,
) -> Option<bool> {
    let fk = v8_str(scope, feature);
    if !table.has(scope, fk.into()).unwrap_or(false) {
        return None;
    }
    let entry = table
        .get(scope, fk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let val = get_prop(scope, entry, value)?;
    Some(val.is_true())
}

fn strip_ci_prefix<'a>(s: &'a str, kw: &str) -> Option<&'a str> {
    if s.len() < kw.len() {
        return None;
    }
    let head = s.get(..kw.len())?;
    if head.eq_ignore_ascii_case(kw) {
        Some(&s[kw.len()..])
    } else {
        None
    }
}

fn mq_expr(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>, inner: &str) -> bool {
    let trimmed = inner.trim();
    if let Some(after_not) = strip_ci_prefix(trimmed, "not") {
        let rest = after_not.trim_start();
        if rest.starts_with('(') && trimmed.ends_with(')') {
            let inside = &rest[1..rest.len() - 1];
            return !mq_expr(scope, global, inside);
        }
    }
    let vw = get_prop(scope, global, "innerWidth")
        .and_then(|v| v.number_value(scope))
        .filter(|n| n.is_finite() && *n != 0.0)
        .unwrap_or(0.0);
    let vh = get_prop(scope, global, "innerHeight")
        .and_then(|v| v.number_value(scope))
        .filter(|n| n.is_finite() && *n != 0.0)
        .unwrap_or(0.0);
    let Some(colon) = trimmed.find(':') else {
        if trimmed.contains('<') || trimmed.contains('>') || trimmed.contains('=') {
            return mq_range(trimmed, vw, vh);
        }
        return false;
    };
    let feature = trimmed[..colon].trim().to_ascii_lowercase();
    let value = trimmed[colon + 1..].trim().to_ascii_lowercase();

    if let Some(ov) = get_prop(scope, global, "__diting_mq_overrides")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(b) = lookup_bool_in_obj(scope, ov, &feature, &value) {
            return b;
        }
    }
    if let Some(pb) = get_prop(scope, global, "_MQ_PERSONA_BOOL")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(b) = lookup_bool_in_obj(scope, pb, &feature, &value) {
            return b;
        }
    } else {
        for &(f, vals) in MQ_PERSONA_BOOL {
            if f == feature {
                return vals.iter().any(|&(vk, vb)| vk == value && vb);
            }
        }
    }

    let num = mq_parse_px(&value);
    match feature.as_str() {
        "min-width" => num <= vw,
        "max-width" => num >= vw,
        "width" => num == vw,
        "min-height" => num <= vh,
        "max-height" => num >= vh,
        "height" => num == vh,
        "orientation" => value == if vw > vh { "landscape" } else { "portrait" },
        "aspect-ratio" | "min-aspect-ratio" | "max-aspect-ratio" => {
            let Some((a_s, b_s)) = value.split_once('/') else {
                return false;
            };
            let a_t = a_s.trim();
            let b_t = b_s.trim();
            let valid_num = |t: &str| {
                !t.is_empty()
                    && t.bytes().all(|b| b.is_ascii_digit() || b == b'.')
                    && t.bytes().filter(|&b| b == b'.').count() <= 1
                    && t.bytes().any(|b| b.is_ascii_digit())
            };
            if !valid_num(a_t) || !valid_num(b_t) {
                return false;
            }
            let (Ok(a), Ok(b)) = (a_t.parse::<f64>(), b_t.parse::<f64>()) else {
                return false;
            };
            let want = a / b;
            let have = vw / vh;
            match feature.as_str() {
                "aspect-ratio" => (have - want).abs() < 1e-6,
                "min-aspect-ratio" => have >= want,
                _ => have <= want,
            }
        }
        "resolution" | "min-resolution" | "max-resolution" => {
            let rnum = parse_js_float_prefix(&value);
            let dppx = if value.contains("dppx") || value.ends_with('x') {
                rnum
            } else if value.ends_with("dpcm") {
                (rnum * 96.0) / 2.54
            } else {
                rnum / 96.0
            };
            let dpr = get_prop(scope, global, "devicePixelRatio")
                .and_then(|v| v.number_value(scope))
                .filter(|n| n.is_finite() && *n != 0.0)
                .unwrap_or(1.0);
            match feature.as_str() {
                "resolution" => (dppx - dpr).abs() < 1e-6,
                "min-resolution" => dppx <= dpr,
                _ => dppx >= dpr,
            }
        }
        _ => false,
    }
}

fn split_ci_and(s: &str) -> Vec<&str> {
    let bytes = s.as_bytes();
    let mut out = Vec::new();
    let mut start = 0;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_whitespace() {
            let ws_start = i;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i + 3 < bytes.len()
                && bytes[i].eq_ignore_ascii_case(&b'a')
                && bytes[i + 1].eq_ignore_ascii_case(&b'n')
                && bytes[i + 2].eq_ignore_ascii_case(&b'd')
                && bytes[i + 3].is_ascii_whitespace()
            {
                let mut j = i + 3;
                while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                out.push(&s[start..ws_start]);
                start = j;
                i = j;
                continue;
            }
        } else {
            i += 1;
        }
    }
    out.push(&s[start..]);
    out
}

fn mq_clause(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    clause: &str,
) -> bool {
    let mut s = clause.trim();
    let mut invert = false;
    if let Some(after) = strip_ci_prefix(s, "not") {
        if after.starts_with(char::is_whitespace) {
            invert = true;
            s = after.trim_start();
        }
    }
    if let Some(after) = strip_ci_prefix(s, "only") {
        if after.starts_with(char::is_whitespace) {
            s = after.trim_start();
        }
    }
    let parts = split_ci_and(s);
    let mut i = 0;
    if let Some(p0) = parts.first() {
        if !p0.is_empty() && !p0.starts_with('(') {
            let mt = p0.to_ascii_lowercase();
            let cur = get_prop(scope, global, "__diting_mq_media_type")
                .filter(|v| v.boolean_value(scope))
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_else(|| "screen".to_string());
            if mt != "all" && mt != cur {
                return invert;
            }
            i = 1;
        }
    }
    for part in &parts[i..] {
        let p = part.trim();
        if p.is_empty() {
            continue;
        }
        if !(p.starts_with('(') && p.ends_with(')')) || !mq_expr(scope, global, &p[1..p.len() - 1])
        {
            return invert;
        }
    }
    !invert
}

fn mq_matches(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>, q: &str) -> bool {
    let s = q.trim();
    if s.is_empty() {
        return true;
    }
    let mut clauses = Vec::new();
    let mut depth = 0i32;
    let mut start = 0usize;
    for (idx, ch) in s.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => depth -= 1,
            ',' if depth == 0 => {
                clauses.push(&s[start..idx]);
                start = idx + 1;
            }
            _ => {}
        }
    }
    clauses.push(&s[start..]);
    clauses
        .into_iter()
        .any(|c| !c.trim().is_empty() && mq_clause(scope, global, c))
}

fn copy_props_into(
    scope: &mut v8::PinScope<'_, '_>,
    src: Local<'_, v8::Object>,
    dst: Local<'_, v8::Object>,
) {
    let Some(keys) = src.get_property_names(scope, v8::GetPropertyNamesArgs::default()) else {
        return;
    };
    for i in 0..keys.length() {
        if let Some(k) = keys.get_index(scope, i) {
            if let Some(v) = src.get(scope, k) {
                dst.set(scope, k, v);
            }
        }
    }
}

unsafe extern "C" fn cb_mq_recompute(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let mobile = get_prop(scope, global, "__diting_mq_mobile")
        .filter(|v| v.boolean_value(scope))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let touch = get_prop(scope, global, "__diting_mq_touch")
        .filter(|v| v.boolean_value(scope))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let emu = get_prop(scope, global, "__diting_mq_emulated")
        .filter(|v| v.boolean_value(scope))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    if mobile.is_none() && touch.is_none() && emu.is_none() {
        let nv = v8::null(scope);
        set_prop(scope, global, "__diting_mq_overrides", nv.into());
        return;
    }
    let t = v8::Object::new(scope);
    if let Some(m) = mobile {
        copy_props_into(scope, m, t);
    }
    if let Some(tc) = touch {
        copy_props_into(scope, tc, t);
    }
    if let Some(e) = emu {
        copy_props_into(scope, e, t);
    }
    set_prop(scope, global, "__diting_mq_overrides", t.into());
}

unsafe extern "C" fn cb_mql_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let Some(q_js) = args.get(0).to_string(scope) else {
        return;
    };
    let q_str = q_js.to_rust_string_lossy(scope);
    let last = {
        v8::tc_scope!(let tc, scope);
        mq_matches(tc, global, &q_str)
    };
    let rec = v8::Array::new(scope, 2);
    let qv = v8_str(scope, &q_str);
    let lv = v8::Boolean::new(scope, last);
    rec.set_index(scope, 0, qv.into());
    rec.set_index(scope, 1, lv.into());
    let this = args.this();
    if let Some(wm) = mq_state(scope, global, slot)
        .and_then(|s| s.get_index(scope, 0))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        wm_set(scope, wm, this.into(), rec.into());
    }
    let nv = v8::null(scope);
    set_prop(scope, this, "onchange", nv.into());
    rv.set(this.into());
}

unsafe extern "C" fn cb_mql_matches_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let q = mq_state(scope, global, slot)
        .and_then(|s| s.get_index(scope, 0))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|wm| wm_get(scope, wm, args.this().into()))
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        .and_then(|r| r.get_index(scope, 0))
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let ok = {
        v8::tc_scope!(let tc, scope);
        mq_matches(tc, global, &q)
    };
    rv.set(v8::Boolean::new(scope, ok).into());
}

unsafe extern "C" fn cb_mql_media_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    if let Some(qv) = mq_state(scope, global, slot)
        .and_then(|s| s.get_index(scope, 0))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|wm| wm_get(scope, wm, args.this().into()))
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        .and_then(|r| r.get_index(scope, 0))
    {
        rv.set(qv);
    } else {
        rv.set_undefined();
    }
}

unsafe extern "C" fn cb_mql_add_listener(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let ty = v8_str(scope, "change");
    let _ = call_method(
        scope,
        args.this(),
        "addEventListener",
        &[ty.into(), args.get(0)],
    );
}

unsafe extern "C" fn cb_mql_remove_listener(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let ty = v8_str(scope, "change");
    let _ = call_method(
        scope,
        args.this(),
        "removeEventListener",
        &[ty.into(), args.get(0)],
    );
}

unsafe extern "C" fn cb_mq_flush(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let Some(st) = mq_state(scope, global, slot) else {
        return;
    };
    let (Some(wm), Some(reg)) = (
        st.get_index(scope, 0)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        st.get_index(scope, 1)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok()),
    ) else {
        return;
    };
    let has_lsn_fn = get_prop(scope, global, "__diting_etHasListeners")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok());
    let change_s = v8_str(scope, "change");
    let len = reg.length();
    for i in (0..len).rev() {
        let Some(mq) = reg
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        let has_on = get_prop(scope, mq, "onchange").is_some_and(|v| !v.is_null_or_undefined());
        let has_et = has_lsn_fn.is_some_and(|f| {
            let undef: Local<v8::Value> = v8::undefined(scope).into();
            f.call(scope, undef, &[mq.into(), change_s.into()])
                .is_some_and(|v| v.boolean_value(scope))
        });
        if !has_on && !has_et {
            let iv = v8::Integer::new_from_unsigned(scope, i);
            let one = v8::Integer::new(scope, 1);
            let _ = call_method(scope, reg.into(), "splice", &[iv.into(), one.into()]);
        }
    }
    let mut snapshot = Vec::with_capacity(reg.length() as usize);
    for i in 0..reg.length() {
        if let Some(mq) = reg
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            snapshot.push(mq);
        }
    }
    let ev_ctor = get_prop(scope, global, "MediaQueryListEvent")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok());
    for mq in snapshot {
        let now = get_prop(scope, mq, "matches").is_some_and(|v| v.boolean_value(scope));
        let Some(rec) =
            wm_get(scope, wm, mq.into()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
        else {
            continue;
        };
        let last = rec
            .get_index(scope, 1)
            .is_some_and(|v| v.boolean_value(scope));
        if now == last {
            continue;
        }
        let nb = v8::Boolean::new(scope, now);
        rec.set_index(scope, 1, nb.into());
        if let Some(ctor) = ev_ctor {
            let init = v8::Object::new(scope);
            if let Some(qv) = rec.get_index(scope, 0) {
                set_prop(scope, init, "media", qv);
            }
            set_prop(scope, init, "matches", nb.into());
            if let Some(ev) = ctor.new_instance(scope, &[change_s.into(), init.into()]) {
                v8::tc_scope!(let tc, scope);
                let _ = call_method(tc, mq, "dispatchEvent", &[ev.into()]);
            }
        }
    }
}

unsafe extern "C" fn cb_match_media(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if args.length() < 1 {
        throw_type_error(
            scope,
            "Failed to execute 'matchMedia' on 'Window': 1 argument required, but only 0 present.",
        );
        return;
    }
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let Some(ctor) = get_prop(scope, global, "MediaQueryList")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let Some(mq) = ctor.new_instance(scope, &[args.get(0)]) else {
        return;
    };
    if let Some(reg) = mq_state(scope, global, slot)
        .and_then(|s| s.get_index(scope, 1))
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        let len = reg.length();
        reg.set_index(scope, len, mq.into());
    }
    rv.set(mq.into());
}

pub fn install_media_queries(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let persona_tbl = build_bool_table(scope, MQ_PERSONA_BOOL);
    let mobile_tbl = build_bool_table(scope, MQ_MOBILE_TABLE);
    let touch_tbl = build_bool_table(scope, MQ_TOUCH_TABLE);
    install_hidden_val(scope, global, "_MQ_PERSONA_BOOL", persona_tbl.into());
    install_hidden_val(scope, global, "_MQ_MOBILE_TABLE", mobile_tbl.into());
    install_hidden_val(scope, global, "_MQ_TOUCH_TABLE", touch_tbl.into());

    let state = v8::Array::new(scope, 2);
    let wm = new_wm(scope, global).unwrap();
    let reg = v8::Array::new(scope, 0);
    state.set_index(scope, 0, wm.into());
    state.set_index(scope, 1, reg.into());
    let slot = alloc_patch_slot(scope, global, state.into());
    let slot_v: Local<v8::Value> = v8::Integer::new(scope, slot).into();

    let f_recomp = make_native_fn(scope, cb_mq_recompute, "", 0, None).unwrap();
    set_prop(scope, global, "__diting_mqRecompute", f_recomp.into());

    let ctor = mk_ctor(scope, cb_mql_ctor, "MediaQueryList", 1, slot_v);
    let proto = get_prop(scope, ctor.into(), "prototype")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .unwrap();
    def_acc_data(
        scope,
        proto,
        "matches",
        cb_mql_matches_get,
        None,
        Some(slot_v),
    );
    def_acc_data(scope, proto, "media", cb_mql_media_get, None, Some(slot_v));
    let f_add = make_native_fn(scope, cb_mql_add_listener, "", 1, None).unwrap();
    let f_rem = make_native_fn(scope, cb_mql_remove_listener, "", 1, None).unwrap();
    set_prop(scope, proto, "addListener", f_add.into());
    set_prop(scope, proto, "removeListener", f_rem.into());
    if get_prop(scope, global, "MediaQueryList").is_none_or(|v| v.is_undefined()) {
        set_prop(scope, global, "MediaQueryList", ctor.into());
    }

    let f_flush = mk_fn(scope, cb_mq_flush, "", 0, slot_v);
    set_prop(scope, global, "__diting_mqFlush", f_flush.into());

    let f_mm = mk_fn(scope, cb_match_media, "matchMedia", 1, slot_v);
    let _ = call_global(scope, global, "__diting_markNative", &[f_mm.into()]);
    set_prop(scope, global, "matchMedia", f_mm.into());
}
