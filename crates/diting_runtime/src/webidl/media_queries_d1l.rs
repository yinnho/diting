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
use super::tail_dom_canvas::{alloc_patch_slot, new_wm};
use super::v8_util::{parse_js_float_prefix, read_slot_arr as mq_state};

pub(crate) fn media_queries_d1l_external_refs() -> [RawCb; 13] {
    [
        cb_mq_recompute,
        cb_mql_ctor,
        cb_mql_matches_get,
        cb_mql_media_get,
        cb_mql_onchange_get,
        cb_mql_onchange_set,
        cb_mql_add_listener,
        cb_mql_remove_listener,
        cb_mq_flush,
        cb_match_media,
        cb_mq_mo_cb,
        cb_mq_raf_flush,
        cb_mq_sync_iframe,
    ]
}

// "feature:true_val,false_val,...": first value is true, remaining are false.
const MQ_PERSONA_BOOL: &[(&str, &str)] = &[
    ("prefers-color-scheme", "light,dark"),
    ("prefers-reduced-motion", "no-preference,reduce"),
    ("prefers-reduced-transparency", "no-preference,reduce"),
    ("color-gamut", "srgb,p3,rec2020"),
    ("dynamic-range", "standard,high"),
    (
        "display-mode",
        "browser,standalone,minimal-ui,fullscreen,window-controls-overlay",
    ),
    ("pointer", "fine,coarse,none"),
    ("any-pointer", "fine,coarse,none"),
    ("hover", "hover,none"),
    ("any-hover", "hover,none"),
];

const MQ_TOUCH_TABLE: &[(&str, &str)] = &[
    ("pointer", "coarse,fine,none"),
    ("any-pointer", "coarse,fine,none"),
    ("hover", "none,hover"),
    ("any-hover", "none,hover"),
];

// Shared state slot (Array len 5): [mql_state_wm, mql_registry, mo_armed, raf_sched, sync_pending]
const MAX_MQL_REGISTRY: u32 = 4096;

fn build_bool_table<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    entries: &[(&str, &str)],
) -> Local<'s, v8::Object> {
    let root = v8::Object::new(scope);
    for &(feat, vals) in entries {
        let sub = v8::Object::new(scope);
        for (idx, vk) in vals.split(',').enumerate() {
            let bv = v8::Boolean::new(scope, idx == 0);
            set_prop(scope, sub, vk, bv.into());
        }
        set_prop(scope, root, feat, sub.into());
    }
    root
}

// ---------------------------------------------------------------------------
// Shared Media Query Lexing, Serialization (CSSOM §6.7.2) & Range Parsing
// ---------------------------------------------------------------------------

fn strip_css_comments(raw: &str) -> String {
    let (mut rem, mut out) = (raw, String::with_capacity(raw.len()));
    while let Some(i) = rem.find("/*") {
        out.push_str(&rem[..i]);
        out.push(' ');
        rem = rem[i + 2..]
            .find("*/")
            .map_or("", |j| &rem[i + 2 + j + 2..]);
    }
    out.push_str(rem);
    out
}

fn is_valid_css_ident(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    let ok = |c: char| c.is_ascii_alphabetic() || c == '_' || !c.is_ascii();
    if (first == '-' && !chars.next().is_some_and(|c| ok(c) || c == '-'))
        || (first != '-' && !ok(first))
    {
        return false;
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || !c.is_ascii())
}

fn check_parens(s: &str, single_outer: bool) -> bool {
    let b = s.as_bytes();
    if single_outer && (b.len() < 2 || b[0] != b'(' || b[b.len() - 1] != b')') {
        return false;
    }
    let mut depth = 0i32;
    for (idx, &ch) in b.iter().enumerate() {
        depth += i32::from(ch == b'(') - i32::from(ch == b')');
        if depth < 0 || (single_outer && depth == 0 && idx != b.len() - 1) {
            return false;
        }
    }
    depth == 0
}

fn has_illegal_mq_value_chars(s: &str) -> bool {
    s.contains("::")
        || s.bytes()
            .any(|b| matches!(b, b';' | b'{' | b'}' | b'[' | b']' | b'@' | b'!'))
}

fn collapse_ws_lower(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

fn split_clauses(s: &str) -> Vec<&str> {
    let (mut out, mut depth, mut start) = (Vec::new(), 0i32, 0usize);
    for (idx, ch) in s.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => depth = (depth - 1).max(0),
            ',' if depth == 0 => {
                out.push(&s[start..idx]);
                start = idx + 1;
            }
            _ => {}
        }
    }
    out.push(&s[start..]);
    out
}

fn split_ci_and_top(s: &str) -> Vec<&str> {
    let (b, mut out, mut start, mut i, mut depth) = (s.as_bytes(), Vec::new(), 0, 0, 0i32);
    while i < b.len() {
        if matches!(b[i], b'(' | b')') {
            depth += if b[i] == b'(' { 1 } else { -1 };
            i += 1;
            continue;
        }
        if depth == 0 && (b[i].is_ascii_whitespace() || (i > 0 && b[i - 1] == b')')) {
            let cut = i;
            while i < b.len() && b[i].is_ascii_whitespace() {
                i += 1;
            }
            if i + 3 < b.len()
                && b[i..i + 3].eq_ignore_ascii_case(b"and")
                && b[i + 3].is_ascii_whitespace()
            {
                let mut j = i + 3;
                while j < b.len() && b[j].is_ascii_whitespace() {
                    j += 1;
                }
                out.push(&s[start..cut]);
                start = j;
                i = j;
                continue;
            }
            if cut == i {
                i += 1;
            }
        } else {
            i += 1;
        }
    }
    out.push(&s[start..]);
    out
}

fn parse_range_op(s: &str) -> Option<(&str, &str)> {
    ["<=", ">=", "<", ">", "="]
        .into_iter()
        .find_map(|op| s.strip_prefix(op).map(|r| (op, r)))
}

fn take_range_token(s: &str) -> (&str, &str) {
    let s = s.trim_start();
    let end = s
        .find(|c: char| c.is_ascii_whitespace() || matches!(c, '<' | '>' | '='))
        .unwrap_or(s.len());
    (&s[..end], &s[end..])
}

enum RangeParsed<'a> {
    Single(&'a str, &'a str, &'a str),
    Double(&'a str, &'a str, &'a str, &'a str, &'a str),
}

fn parse_range_parts(expr: &str) -> Option<RangeParsed<'_>> {
    let (t1, r1) = take_range_token(expr);
    let (op1, r2) = parse_range_op(r1.trim_start())?;
    let (t2, r3) = take_range_token(r2);
    if t1.is_empty()
        || t2.is_empty()
        || has_illegal_mq_value_chars(t1)
        || has_illegal_mq_value_chars(t2)
    {
        return None;
    }
    let r3t = r3.trim();
    if r3t.is_empty() {
        return Some(RangeParsed::Single(t1, op1, t2));
    }
    let (op2, r4) = parse_range_op(r3t).filter(|&(o, _)| op1 != "=" && o != "=")?;
    let (t3, r5) = take_range_token(r4);
    let same = (op1.starts_with('<') && op2.starts_with('<'))
        || (op1.starts_with('>') && op2.starts_with('>'));
    (!t3.is_empty() && r5.trim().is_empty() && !has_illegal_mq_value_chars(t3) && same)
        .then_some(RangeParsed::Double(t1, op1, t2, op2, t3))
}

fn strip_ci_prefix<'a>(s: &'a str, kw: &str) -> Option<&'a str> {
    s.get(..kw.len())
        .filter(|h| h.eq_ignore_ascii_case(kw))
        .map(|_| &s[kw.len()..])
}

/// Iteratively serializes the inside of a `(...)` media condition (no stack recursion).
fn serialize_paren_expr(inner: &str) -> Option<String> {
    if !check_parens(inner, false) {
        return None;
    }
    let mut cur = inner.trim();
    let mut wraps: Vec<bool> = Vec::new();
    while wraps.len() < 1024 {
        if cur.is_empty() {
            return None;
        }
        if let Some(rest) = strip_ci_prefix(cur, "not")
            .filter(|a| a.starts_with(char::is_whitespace))
            .map(str::trim_start)
            .filter(|r| check_parens(r, true))
        {
            wraps.push(true);
            cur = rest[1..rest.len() - 1].trim();
            continue;
        }
        if check_parens(cur, true) {
            wraps.push(false);
            cur = cur[1..cur.len() - 1].trim();
            continue;
        }
        break;
    }
    if cur.is_empty() {
        return None;
    }
    let mut body = if let Some(colon) = cur.find(':') {
        let (feat, val) = (cur[..colon].trim(), cur[colon + 1..].trim());
        if !is_valid_css_ident(feat) || val.is_empty() || has_illegal_mq_value_chars(val) {
            return None;
        }
        format!("{}: {}", feat.to_ascii_lowercase(), collapse_ws_lower(val))
    } else if cur.contains('<') || cur.contains('>') || cur.contains('=') {
        match parse_range_parts(cur)? {
            RangeParsed::Single(t1, o1, t2) => {
                format!(
                    "{} {o1} {}",
                    t1.to_ascii_lowercase(),
                    t2.to_ascii_lowercase()
                )
            }
            RangeParsed::Double(t1, o1, t2, o2, t3) => format!(
                "{} {o1} {} {o2} {}",
                t1.to_ascii_lowercase(),
                t2.to_ascii_lowercase(),
                t3.to_ascii_lowercase()
            ),
        }
    } else if is_valid_css_ident(cur) {
        cur.to_ascii_lowercase()
    } else if cur.contains('(') && !has_illegal_mq_value_chars(cur) {
        collapse_ws_lower(cur)
    } else {
        return None;
    };
    for &is_not in wraps.iter().rev() {
        body = if is_not {
            format!("not ({body})")
        } else {
            format!("({body})")
        };
    }
    Some(format!("({body})"))
}

fn serialize_media_query_clause(clause: &str) -> String {
    let mut s = clause.trim();
    if s.is_empty() || !check_parens(s, false) {
        return "not all".to_string();
    }
    let (mut is_not, mut is_only) = (false, false);
    if let Some(after) = strip_ci_prefix(s, "not").filter(|a| a.starts_with(char::is_whitespace)) {
        is_not = true;
        s = after.trim_start();
    } else if let Some(after) =
        strip_ci_prefix(s, "only").filter(|a| a.starts_with(char::is_whitespace))
    {
        is_only = true;
        s = after.trim_start();
    }
    if s.is_empty() || (is_only && s.starts_with('(')) {
        return "not all".to_string();
    }
    if is_not && s.starts_with('(') {
        return if check_parens(s, true) {
            serialize_paren_expr(&s[1..s.len() - 1])
                .map_or_else(|| "not all".to_string(), |e| format!("not {e}"))
        } else {
            "not all".to_string()
        };
    }
    let parts = split_ci_and_top(s);
    let (mut idx, mut media_type) = (0usize, None);
    if let Some(first) = parts
        .first()
        .map(|p| p.trim())
        .filter(|f| !f.starts_with('('))
    {
        let mt = first.to_ascii_lowercase();
        if !is_valid_css_ident(first)
            || matches!(mt.as_str(), "only" | "not" | "and" | "or" | "layer")
        {
            return "not all".to_string();
        }
        media_type = Some(mt);
        idx = 1;
    }
    let mut exprs = Vec::with_capacity(parts.len().saturating_sub(idx));
    for &part_raw in &parts[idx..] {
        let p = part_raw.trim();
        let Some(ser) = check_parens(p, true)
            .then(|| serialize_paren_expr(&p[1..p.len() - 1]))
            .flatten()
        else {
            return "not all".to_string();
        };
        exprs.push(ser);
    }
    if exprs.is_empty() {
        return match media_type {
            Some(mt) if is_not => format!("not {mt}"),
            Some(mt) => mt,
            None => "not all".to_string(),
        };
    }
    let joined = exprs.join(" and ");
    match media_type.as_deref() {
        None => joined,
        Some("all") if !is_not => joined,
        Some(mt) if is_not => format!("not {mt} and {joined}"),
        Some(mt) => format!("{mt} and {joined}"),
    }
}

fn serialize_media_query_list(raw: &str) -> String {
    let cleaned = strip_css_comments(raw);
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    split_clauses(trimmed)
        .into_iter()
        .map(serialize_media_query_clause)
        .collect::<Vec<_>>()
        .join(", ")
}

fn mq_parse_px(value: &str) -> f64 {
    let s = value.trim().to_ascii_lowercase();
    let num = parse_js_float_prefix(&s);
    if !num.is_finite() {
        return f64::NAN;
    }
    const UNITS: &[(&str, f64)] = &[
        ("rem", 16.0),
        ("em", 16.0),
        ("pc", 16.0),
        ("pt", 96.0 / 72.0),
        ("in", 96.0),
        ("cm", 96.0 / 2.54),
        ("mm", 96.0 / 25.4),
        ("q", 96.0 / 101.6),
    ];
    UNITS
        .iter()
        .find(|(u, _)| s.ends_with(u))
        .map_or(num, |(_, f)| num * f)
}

fn mq_range(expr: &str, vw: f64, vh: f64) -> bool {
    let cmp = |a: f64, op: &str, b: f64| match op {
        "<" => a < b,
        "<=" => a <= b,
        ">" => a > b,
        ">=" => a >= b,
        _ => (a - b).abs() < 1e-6,
    };
    let axis = |name: &str| match name {
        "width" => Some(vw),
        "height" => Some(vh),
        _ => None,
    };
    match parse_range_parts(expr) {
        Some(RangeParsed::Single(t1, op1, t2)) => {
            let (l, r) = (t1.to_ascii_lowercase(), t2.to_ascii_lowercase());
            if let Some(a) = axis(&l) {
                let b = mq_parse_px(&r);
                b.is_finite() && cmp(a, op1, b)
            } else if let Some(b) = axis(&r) {
                let a = mq_parse_px(&l);
                a.is_finite() && cmp(a, op1, b)
            } else {
                false
            }
        }
        Some(RangeParsed::Double(t1, op1, t2, op2, t3)) => {
            let Some(mid) = axis(&t2.to_ascii_lowercase()) else {
                return false;
            };
            let (a, b) = (mq_parse_px(t1), mq_parse_px(t3));
            a.is_finite() && b.is_finite() && cmp(a, op1, mid) && cmp(mid, op2, b)
        }
        None => false,
    }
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
    Some(get_prop(scope, entry, value)?.is_true())
}

fn mq_expr(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>, inner: &str) -> bool {
    let (mut negate, mut trimmed, mut wraps) = (false, inner.trim(), 0usize);
    while wraps < 1024 {
        if let Some(rest) = strip_ci_prefix(trimmed, "not")
            .map(str::trim_start)
            .filter(|r| check_parens(r, true))
        {
            negate = !negate;
            trimmed = rest[1..rest.len() - 1].trim();
            wraps += 1;
            continue;
        }
        if check_parens(trimmed, true) {
            trimmed = trimmed[1..trimmed.len() - 1].trim();
            wraps += 1;
            continue;
        }
        break;
    }
    mq_expr_atom(scope, global, trimmed) ^ negate
}

fn global_num(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>, k: &str) -> f64 {
    get_prop(scope, global, k)
        .and_then(|v| v.number_value(scope))
        .filter(|n| n.is_finite() && *n >= 0.0)
        .unwrap_or(0.0)
}

fn mq_expr_atom(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    trimmed: &str,
) -> bool {
    let (vw, vh) = (
        global_num(scope, global, "innerWidth"),
        global_num(scope, global, "innerHeight"),
    );
    let Some(colon) = trimmed.find(':') else {
        if trimmed.contains('<') || trimmed.contains('>') || trimmed.contains('=') {
            return mq_range(trimmed, vw, vh);
        }
        return match trimmed.to_ascii_lowercase().as_str() {
            "width" => vw > 0.0,
            "height" => vh > 0.0,
            "color" | "scripting" => true,
            "hover" => !mq_expr_atom(scope, global, "hover: none"),
            "any-hover" => !mq_expr_atom(scope, global, "any-hover: none"),
            "pointer" => !mq_expr_atom(scope, global, "pointer: none"),
            "any-pointer" => !mq_expr_atom(scope, global, "any-pointer: none"),
            _ => false,
        };
    };
    let feature = trimmed[..colon].trim().to_ascii_lowercase();
    let value = trimmed[colon + 1..].trim().to_ascii_lowercase();

    for key in ["__diting_mq_overrides", "_MQ_PERSONA_BOOL"] {
        if let Some(tbl) =
            get_prop(scope, global, key).and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if let Some(b) = lookup_bool_in_obj(scope, tbl, &feature, &value) {
                return b;
            }
        }
    }
    if get_prop(scope, global, "_MQ_PERSONA_BOOL").is_none_or(|v| !v.is_object()) {
        for &(f, vals) in MQ_PERSONA_BOOL {
            if f == feature {
                return vals.split(',').next().is_some_and(|v| v == value);
            }
        }
    }

    let num = mq_parse_px(&value);
    match feature.as_str() {
        "min-width" => num.is_finite() && num <= vw,
        "max-width" => num.is_finite() && num >= vw,
        "width" => num.is_finite() && (num - vw).abs() < 1e-6,
        "min-height" => num.is_finite() && num <= vh,
        "max-height" => num.is_finite() && num >= vh,
        "height" => num.is_finite() && (num - vh).abs() < 1e-6,
        "orientation" => value == if vw > vh { "landscape" } else { "portrait" },
        "aspect-ratio" | "min-aspect-ratio" | "max-aspect-ratio" => {
            eval_aspect_ratio(&feature, &value, vw, vh)
        }
        "resolution" | "min-resolution" | "max-resolution" => {
            eval_resolution(scope, global, &feature, &value)
        }
        _ => false,
    }
}

fn eval_aspect_ratio(feature: &str, value: &str, vw: f64, vh: f64) -> bool {
    let Some((a_s, b_s)) = (vw > 0.0 && vh > 0.0)
        .then(|| value.split_once('/'))
        .flatten()
    else {
        return false;
    };
    let num = |t: &str| {
        let t = t.trim();
        (t.bytes().any(|b| b.is_ascii_digit())
            && t.bytes().all(|b| b.is_ascii_digit() || b == b'.')
            && t.bytes().filter(|&b| b == b'.').count() <= 1)
            .then(|| t.parse::<f64>().ok())
            .flatten()
    };
    let (Some(a), Some(b)) = (num(a_s), num(b_s).filter(|&b| b > 0.0)) else {
        return false;
    };
    let (want, have) = (a / b, vw / vh);
    match feature {
        "aspect-ratio" => (have - want).abs() < 1e-6,
        "min-aspect-ratio" => have >= want,
        _ => have <= want,
    }
}

fn eval_resolution(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    feature: &str,
    value: &str,
) -> bool {
    let rnum = parse_js_float_prefix(value);
    if !rnum.is_finite() {
        return false;
    }
    let dppx = if value.contains("dppx") || value.ends_with('x') {
        rnum
    } else if value.ends_with("dpcm") {
        (rnum * 96.0) / 2.54
    } else {
        rnum / 96.0
    };
    let dpr = global_num(scope, global, "devicePixelRatio");
    let dpr = if dpr > 0.0 { dpr } else { 1.0 };
    match feature {
        "resolution" => (dppx - dpr).abs() < 1e-6,
        "min-resolution" => dppx <= dpr,
        _ => dppx >= dpr,
    }
}

fn mq_clause(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    clause: &str,
) -> bool {
    let (mut s, mut invert) = (clause.trim(), false);
    if let Some(after) = strip_ci_prefix(s, "not").filter(|a| a.starts_with(char::is_whitespace)) {
        invert = true;
        s = after.trim_start();
    }
    if let Some(after) = strip_ci_prefix(s, "only").filter(|a| a.starts_with(char::is_whitespace)) {
        s = after.trim_start();
    }
    let parts = split_ci_and_top(s);
    let mut i = 0;
    if let Some(p0t) = parts.first().map(|p| p.trim()) {
        if !p0t.is_empty() && !p0t.starts_with('(') {
            let mt = p0t.to_ascii_lowercase();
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
        if !p.is_empty() && (!check_parens(p, true) || !mq_expr(scope, global, &p[1..p.len() - 1]))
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
    split_clauses(s)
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

// ---------------------------------------------------------------------------
// Iframe Resize Observation, Initial Sync & Two-Pass Flush
// ---------------------------------------------------------------------------

fn st_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    arr: Local<'_, v8::Array>,
    i: u32,
) -> Option<Local<'s, v8::Object>> {
    arr.get_index(scope, i)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

fn st_arr<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    arr: Local<'_, v8::Array>,
    i: u32,
) -> Option<Local<'s, v8::Array>> {
    arr.get_index(scope, i)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
}

fn st_bool(scope: &mut v8::PinScope<'_, '_>, arr: Local<'_, v8::Array>, i: u32) -> bool {
    arr.get_index(scope, i)
        .is_some_and(|v| v.boolean_value(scope))
}

fn mql_has_own_matches(scope: &mut v8::PinScope<'_, '_>, mq: Local<'_, v8::Object>) -> bool {
    let mk = v8_str(scope, "matches");
    mq.has_own_property(scope, mk.into()).unwrap_or(false)
}

fn sync_mql_if_needed(
    scope: &mut v8::PinScope<'_, '_>,
    mq: Local<'_, v8::Object>,
    rec: Local<'_, v8::Array>,
) {
    if st_bool(scope, rec, 2) {
        return;
    }
    let tv = v8::Boolean::new(scope, true);
    rec.set_index(scope, 2, tv.into());
    if mql_has_own_matches(scope, mq) {
        let cur = {
            v8::tc_scope!(let tc, scope);
            get_prop(tc, mq, "matches").is_some_and(|v| v.boolean_value(tc))
        };
        let cv = v8::Boolean::new(scope, cur);
        rec.set_index(scope, 1, cv.into());
    }
}

fn arr_push(
    scope: &mut v8::PinScope<'_, '_>,
    arr: Local<'_, v8::Array>,
    val: Local<'_, v8::Value>,
) -> u32 {
    let len = arr.length();
    arr.set_index(scope, len, val);
    len
}

fn arm_mq_observer<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Array>,
    slot_v: Local<'s, v8::Value>,
) {
    if st_bool(scope, st, 2) {
        return;
    }
    let (Some(de), Some(mo_ctor)) = (
        get_prop(scope, global, "document")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|doc| get_prop(scope, doc, "documentElement"))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        get_prop(scope, global, "MutationObserver")
            .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
    ) else {
        return;
    };
    let cb = mk_fn(scope, cb_mq_mo_cb, "", 1, slot_v);
    v8::tc_scope!(let tc, scope);
    let Some(mo) = mo_ctor.new_instance(tc, &[cb.into()]) else {
        return;
    };
    super::history_mo_d1i::mo_mark_signal_only(tc, mo);
    let (opts, tv, filt) = (
        v8::Object::new(tc),
        v8::Boolean::new(tc, true),
        v8::Array::new(tc, 4),
    );
    for k in ["attributes", "subtree", "childList"] {
        set_prop(tc, opts, k, tv.into());
    }
    for (idx, attr) in ["width", "height", "style", "class"].iter().enumerate() {
        let s = v8_str(tc, attr);
        filt.set_index(tc, idx as u32, s.into());
    }
    set_prop(tc, opts, "attributeFilter", filt.into());
    if call_method(tc, mo, "observe", &[de.into(), opts.into()]).is_some() {
        st.set_index(tc, 2, tv.into());
    }
}

fn mql_has_subscribers(
    scope: &mut v8::PinScope<'_, '_>,
    mq: Local<'_, v8::Object>,
    rec: Local<'_, v8::Array>,
    has_lsn_fn: Option<Local<'_, v8::Function>>,
    change_s: Local<'_, v8::String>,
) -> bool {
    rec.get_index(scope, 3).is_some_and(|v| v.is_function())
        || has_lsn_fn.is_some_and(|f| {
            let undef: Local<v8::Value> = v8::undefined(scope).into();
            f.call(scope, undef, &[mq.into(), change_s.into()])
                .is_some_and(|v| v.boolean_value(scope))
        })
}

fn run_mq_flush(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>, slot: i32) {
    let Some(st) = mq_state(scope, global, slot) else {
        return;
    };
    let (Some(wm), Some(reg)) = (st_obj(scope, st, 0), st_arr(scope, st, 1)) else {
        return;
    };
    let has_lsn_fn = get_prop(scope, global, "__diting_etHasListeners")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok());
    let change_s = v8_str(scope, "change");
    let keep = (reg.length() > MAX_MQL_REGISTRY).then(|| v8::Array::new(scope, 0));
    let mut keep_i = 0u32;
    let mut snapshot = Vec::with_capacity(reg.length() as usize);
    for i in 0..reg.length() {
        let Some(mq) = st_obj(scope, reg, i) else {
            continue;
        };
        if let Some(k) = keep {
            let sub = wm_get(scope, wm, mq.into())
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                .is_some_and(|r| mql_has_subscribers(scope, mq, r, has_lsn_fn, change_s));
            if !sub {
                continue;
            }
            k.set_index(scope, keep_i, mq.into());
            keep_i += 1;
        }
        snapshot.push(mq);
    }
    if let Some(k) = keep {
        st.set_index(scope, 1, k.into());
    }

    // Two-pass flush: update cached `last` on ALL MQLs before dispatching any event.
    let mut to_dispatch: Vec<(Local<v8::Object>, bool, Local<v8::Value>)> = Vec::new();
    for mq in snapshot {
        let Some(rec) =
            wm_get(scope, wm, mq.into()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
        else {
            continue;
        };
        let now = {
            v8::tc_scope!(let tc, scope);
            get_prop(tc, mq, "matches").is_some_and(|v| v.boolean_value(tc))
        };
        if now == st_bool(scope, rec, 1) {
            continue;
        }
        let nb = v8::Boolean::new(scope, now);
        rec.set_index(scope, 1, nb.into());
        if mql_has_subscribers(scope, mq, rec, has_lsn_fn, change_s) {
            let qv = rec
                .get_index(scope, 0)
                .unwrap_or_else(|| v8_str(scope, "").into());
            to_dispatch.push((mq, now, qv));
        }
    }

    let Some(ctor) = get_prop(scope, global, "MediaQueryListEvent")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    for (mq, now, qv) in to_dispatch {
        let init = v8::Object::new(scope);
        let nb = v8::Boolean::new(scope, now);
        set_prop(scope, init, "media", qv);
        set_prop(scope, init, "matches", nb.into());
        if let Some(ev) = ctor.new_instance(scope, &[change_s.into(), init.into()]) {
            v8::tc_scope!(let tc, scope);
            let _ = call_method(tc, mq, "dispatchEvent", &[ev.into()]);
        }
    }
}

// ---------------------------------------------------------------------------
// V8 Callbacks
// ---------------------------------------------------------------------------

unsafe extern "C" fn cb_mq_recompute(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let t = v8::Object::new(scope);
    let mut any = false;
    for k in [
        "__diting_mq_mobile",
        "__diting_mq_touch",
        "__diting_mq_emulated",
    ] {
        if let Some(o) = get_prop(scope, global, k)
            .filter(|v| v.boolean_value(scope))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            copy_props_into(scope, o, t);
            any = true;
        }
    }
    let val: Local<v8::Value> = if any {
        t.into()
    } else {
        v8::null(scope).into()
    };
    set_prop(scope, global, "__diting_mq_overrides", val);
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
    let ser_str = serialize_media_query_list(&q_js.to_rust_string_lossy(scope));
    let last = {
        v8::tc_scope!(let tc, scope);
        mq_matches(tc, global, &ser_str)
    };
    let rec = v8::Array::new(scope, 4);
    let elems: [Local<v8::Value>; 4] = [
        v8_str(scope, &ser_str).into(),
        v8::Boolean::new(scope, last).into(),
        v8::Boolean::new(scope, false).into(),
        v8::null(scope).into(),
    ];
    for (i, v) in elems.into_iter().enumerate() {
        rec.set_index(scope, i as u32, v);
    }
    let this = args.this();
    if let Some(wm) = mq_state(scope, global, slot).and_then(|s| st_obj(scope, s, 0)) {
        wm_set(scope, wm, this.into(), rec.into());
    }
    rv.set(this.into());
}

fn lookup_mql_rec<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
    this: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Array>> {
    let wm = mq_state(scope, global, slot).and_then(|s| st_obj(scope, s, 0))?;
    wm_get(scope, wm, this.into()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
}

fn mql_get_field(info: *const FunctionCallbackInfo, kind: u8) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let Some(rec) = lookup_mql_rec(scope, global, slot, args.this()) else {
        throw_type_error(scope, "Illegal invocation");
        return;
    };
    match kind {
        0 => {
            let q = rec
                .get_index(scope, 0)
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let ok = {
                v8::tc_scope!(let tc, scope);
                mq_matches(tc, global, &q)
            };
            rv.set(v8::Boolean::new(scope, ok).into());
        }
        1 => rv.set(
            rec.get_index(scope, 0)
                .unwrap_or_else(|| v8_str(scope, "").into()),
        ),
        _ => rv.set(
            rec.get_index(scope, 3)
                .filter(|v| v.is_function())
                .unwrap_or_else(|| v8::null(scope).into()),
        ),
    }
}

unsafe extern "C" fn cb_mql_onchange_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let Some(rec) = lookup_mql_rec(scope, global, slot, this) else {
        throw_type_error(scope, "Illegal invocation");
        return;
    };
    sync_mql_if_needed(scope, this, rec);
    if let Some(st) = mq_state(scope, global, slot) {
        arm_mq_observer(scope, global, st, args.data());
    }
    let coerced: Local<v8::Value> = if args.get(0).is_function() {
        args.get(0)
    } else {
        v8::null(scope).into()
    };
    rec.set_index(scope, 3, coerced);
    crate::native::event_target::sync_on_handler_listener(scope, this, "change", coerced);
}

fn mql_mod_listener(info: *const FunctionCallbackInfo, is_add: bool) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let Some(rec) = lookup_mql_rec(scope, global, slot, this) else {
        throw_type_error(scope, "Illegal invocation");
        return;
    };
    if args.length() < 1 || args.get(0).is_null_or_undefined() {
        return;
    }
    let cb = args.get(0);
    if !cb.is_object() {
        let name = if is_add {
            "addListener"
        } else {
            "removeListener"
        };
        throw_type_error(
            scope,
            &format!("Failed to execute '{name}' on 'MediaQueryList': parameter 1 is not of type 'Object'."),
        );
        return;
    }
    if is_add {
        sync_mql_if_needed(scope, this, rec);
        if let Some(st) = mq_state(scope, global, slot) {
            arm_mq_observer(scope, global, st, args.data());
        }
    }
    let (ty, method) = (
        v8_str(scope, "change"),
        if is_add {
            "addEventListener"
        } else {
            "removeEventListener"
        },
    );
    if let Some(f) = get_prop(scope, global, "EventTarget")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|et| get_prop(scope, et, "prototype"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|p| get_prop(scope, p, method))
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let _ = f.call(scope, this.into(), &[ty.into(), cb]);
    } else {
        let _ = call_method(scope, this, method, &[ty.into(), cb]);
    }
}

macro_rules! mq_cb {
    ($name:ident => $f:ident($arg:expr)) => {
        unsafe extern "C" fn $name(info: *const FunctionCallbackInfo) {
            $f(info, $arg);
        }
    };
}
mq_cb!(cb_mql_matches_get => mql_get_field(0));
mq_cb!(cb_mql_media_get => mql_get_field(1));
mq_cb!(cb_mql_onchange_get => mql_get_field(2));
mq_cb!(cb_mql_add_listener => mql_mod_listener(true));
mq_cb!(cb_mql_remove_listener => mql_mod_listener(false));
mq_cb!(cb_mq_flush => mq_flush_cb(false));
mq_cb!(cb_mq_raf_flush => mq_flush_cb(true));
mq_cb!(cb_mq_mo_cb => mq_async_cb(false));
mq_cb!(cb_mq_sync_iframe => mq_async_cb(true));

fn mq_flush_cb(info: *const FunctionCallbackInfo, clear_raf: bool) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    if clear_raf {
        if let Some(st) = mq_state(scope, global, slot) {
            let fv = v8::Boolean::new(scope, false);
            st.set_index(scope, 3, fv.into());
        }
    }
    run_mq_flush(scope, global, slot);
}

fn mq_async_cb(info: *const FunctionCallbackInfo, is_sync: bool) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let Some(st) = mq_state(scope, global, slot) else {
        return;
    };
    if is_sync {
        let (Some(wm), Some(pending)) = (st_obj(scope, st, 0), st_arr(scope, st, 4)) else {
            return;
        };
        let empty = v8::Array::new(scope, 0);
        st.set_index(scope, 4, empty.into());
        let mut saw_iframe = false;
        for i in 0..pending.length() {
            if let Some(mq) = st_obj(scope, pending, i) {
                saw_iframe |= mql_has_own_matches(scope, mq);
                if let Some(rec) =
                    wm_get(scope, wm, mq.into()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
                {
                    sync_mql_if_needed(scope, mq, rec);
                }
            }
        }
        if saw_iframe {
            arm_mq_observer(scope, global, st, args.data());
        }
        return;
    }
    if st_bool(scope, st, 3) {
        return;
    }
    let has_iframe = st_arr(scope, st, 1).is_some_and(|reg| {
        (0..reg.length())
            .any(|i| st_obj(scope, reg, i).is_some_and(|mq| mql_has_own_matches(scope, mq)))
    });
    if !has_iframe {
        return;
    }
    let tv = v8::Boolean::new(scope, true);
    st.set_index(scope, 3, tv.into());
    let raf_cb = mk_fn(scope, cb_mq_raf_flush, "", 1, args.data());
    if call_global(scope, global, "requestAnimationFrame", &[raf_cb.into()]).is_none() {
        let fv = v8::Boolean::new(scope, false);
        st.set_index(scope, 3, fv.into());
    }
}

unsafe extern "C" fn cb_match_media(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if !super::finalize_ladders::check_min_args(scope, args.length(), 1, "Window", "matchMedia") {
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
    if let Some(st) = mq_state(scope, global, slot) {
        if let Some(reg) = st_arr(scope, st, 1) {
            arr_push(scope, reg, mq.into());
        }
        if let Some(pending) = st_arr(scope, st, 4) {
            if arr_push(scope, pending, mq.into()) == 0 {
                let sync_cb = mk_fn(scope, cb_mq_sync_iframe, "", 0, args.data());
                let _ = call_global(scope, global, "queueMicrotask", &[sync_cb.into()]);
            }
        }
    }
    rv.set(mq.into());
}

pub fn install_media_queries(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let persona_tbl = build_bool_table(scope, MQ_PERSONA_BOOL);
    let touch_tbl = build_bool_table(scope, MQ_TOUCH_TABLE);
    let mobile_tbl = build_bool_table(scope, MQ_PERSONA_BOOL);
    copy_props_into(scope, touch_tbl, mobile_tbl);
    for (k, v) in [
        ("_MQ_PERSONA_BOOL", persona_tbl),
        ("_MQ_MOBILE_TABLE", mobile_tbl),
        ("_MQ_TOUCH_TABLE", touch_tbl),
    ] {
        install_hidden_val(scope, global, k, v.into());
    }

    let state = v8::Array::new(scope, 5);
    let fv: Local<v8::Value> = v8::Boolean::new(scope, false).into();
    let vals: [Local<v8::Value>; 5] = [
        new_wm(scope, global).unwrap().into(),
        v8::Array::new(scope, 0).into(),
        fv,
        fv,
        v8::Array::new(scope, 0).into(),
    ];
    for (i, v) in vals.into_iter().enumerate() {
        state.set_index(scope, i as u32, v);
    }
    let slot = alloc_patch_slot(scope, global, state.into());
    let slot_v: Local<v8::Value> = v8::Integer::new(scope, slot).into();
    let f_recomp = make_native_fn(scope, cb_mq_recompute, "", 0, None).unwrap();
    set_prop(scope, global, "__diting_mqRecompute", f_recomp.into());

    let ctor = mk_ctor(scope, cb_mql_ctor, "MediaQueryList", 1, slot_v);
    let proto = get_prop(scope, ctor.into(), "prototype")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .unwrap();
    if let Some(et_proto) = get_prop(scope, global, "EventTarget")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|et| get_prop(scope, et, "prototype"))
    {
        let _ = proto.set_prototype(scope, et_proto);
    }
    def_acc_data(
        scope,
        proto,
        "matches",
        cb_mql_matches_get,
        None,
        Some(slot_v),
    );
    def_acc_data(scope, proto, "media", cb_mql_media_get, None, Some(slot_v));
    def_acc_data(
        scope,
        proto,
        "onchange",
        cb_mql_onchange_get,
        Some(cb_mql_onchange_set),
        Some(slot_v),
    );
    let f_add = mk_fn(scope, cb_mql_add_listener, "addListener", 1, slot_v);
    let f_rem = mk_fn(scope, cb_mql_remove_listener, "removeListener", 1, slot_v);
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
    super::finalize_ladders::mark_self_arity(scope, f_mm, "Window", "matchMedia", 1, false);
}
