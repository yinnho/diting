//! HTML form owner (`form="id"`) resolution and `HTMLInputElement.value`
//! sanitization (`text`/`search`/`tel`/`password`, `url`, `email`, `number`,
//! `range`, `color`, and temporal states).
//!
//! Split out of `html_controls_d1n.rs` and shared with `htmlelem_form_iframe_d2.rs`.

use super::blob_form_d1e::{call_global, call_method, get_prop, v8_str};
use v8::Local;

fn ops_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    get_prop(scope, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

pub(super) fn resolve_control_form_owner<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    ctrl: Local<'_, v8::Object>,
) -> Local<'s, v8::Value> {
    let fk = v8_str(scope, "form");
    let has_form_attr = get_prop(scope, ctrl, "hasAttribute").is_some_and(|v| v.is_function())
        && call_method(scope, ctrl, "hasAttribute", &[fk.into()])
            .is_some_and(|v| v.boolean_value(scope));
    if has_form_attr {
        let form_id = call_method(scope, ctrl, "getAttribute", &[fk.into()])
            .filter(|v| !v.is_null_or_undefined())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        if form_id.is_empty() {
            return v8::null(scope).into();
        }
        let Some(root) = call_method(scope, ctrl, "getRootNode", &[])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            return v8::null(scope).into();
        };
        let is_html_form = |sc: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>| -> bool {
            if let (Some(ops), Some(enid)) = (ops_obj(sc, global), get_prop(sc, el, "_nid")) {
                if let Some(tag_v) = call_method(sc, ops, "op_tag_name", &[enid]) {
                    return tag_v.to_rust_string_lossy(sc).eq_ignore_ascii_case("form");
                }
            }
            false
        };
        if get_prop(scope, root, "getElementById").is_some_and(|v| v.is_function()) {
            let id_v = v8_str(scope, &form_id);
            if let Some(found) = call_method(scope, root, "getElementById", &[id_v.into()])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if is_html_form(scope, found) {
                    return found.into();
                }
            }
            return v8::null(scope).into();
        }
        let ik = v8_str(scope, "id");
        if get_prop(scope, root, "getAttribute").is_some_and(|v| v.is_function())
            && call_method(scope, root, "getAttribute", &[ik.into()])
                .filter(|v| !v.is_null_or_undefined())
                .is_some_and(|v| v.to_rust_string_lossy(scope) == form_id)
        {
            return if is_html_form(scope, root) {
                root.into()
            } else {
                v8::null(scope).into()
            };
        }
        if get_prop(scope, root, "querySelectorAll").is_some_and(|v| v.is_function()) {
            let q = v8_str(scope, "[id]");
            if let Some(list) = call_method(scope, root, "querySelectorAll", &[q.into()])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let len = get_prop(scope, list, "length")
                    .and_then(|v| v.uint32_value(scope))
                    .unwrap_or(0);
                for i in 0..len {
                    if let Some(cand) = list
                        .get_index(scope, i)
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        let cid = call_method(scope, cand, "getAttribute", &[ik.into()])
                            .filter(|v| !v.is_null_or_undefined())
                            .map(|v| v.to_rust_string_lossy(scope))
                            .unwrap_or_default();
                        if cid == form_id {
                            return if is_html_form(scope, cand) {
                                cand.into()
                            } else {
                                v8::null(scope).into()
                            };
                        }
                    }
                }
            }
        }
        return v8::null(scope).into();
    }
    let Some(nid) = get_prop(scope, ctrl, "_nid") else {
        return v8::null(scope).into();
    };
    let Some(ops) = ops_obj(scope, global) else {
        return v8::null(scope).into();
    };
    let a = call_method(scope, ops, "op_ancestor_local_name", &[nid, fk.into()])
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    if a >= 0 {
        let av = v8::Integer::new(scope, a);
        if let Some(w) = call_global(scope, global, "_wrap", &[av.into()]) {
            return w;
        }
    }
    v8::null(scope).into()
}

fn parse_html_float(s: &str) -> Option<f64> {
    if s.is_empty() || !s.is_ascii() {
        return None;
    }
    let b = s.as_bytes();
    let mut i = 0usize;
    if b[0] == b'-' {
        i += 1;
        if i >= b.len() {
            return None;
        }
    }
    let int_start = i;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
    }
    let has_int = i > int_start;
    let mut has_frac = false;
    if i < b.len() && b[i] == b'.' {
        i += 1;
        let frac_start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        has_frac = i > frac_start;
        if !has_frac {
            return None;
        }
    }
    if !has_int && !has_frac {
        return None;
    }
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        i += 1;
        if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
            i += 1;
        }
        let exp_start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == exp_start {
            return None;
        }
    }
    if i != b.len() {
        return None;
    }
    s.parse::<f64>().ok().filter(|n| n.is_finite())
}

fn strip_newlines(s: &str) -> String {
    s.chars().filter(|&c| c != '\r' && c != '\n').collect()
}

fn trim_html_ascii_ws(s: &str) -> &str {
    s.trim_matches(|c: char| matches!(c, '\t' | '\n' | '\x0C' | '\r' | ' '))
}

pub(super) fn sanitize_input_value_mode(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    eff_type: &str,
    raw: &str,
) -> String {
    match eff_type {
        "text" | "search" | "tel" | "password" => strip_newlines(raw),
        "url" => {
            let no_nl = strip_newlines(raw);
            trim_html_ascii_ws(&no_nl).to_string()
        }
        "email" => {
            let mk = v8_str(scope, "multiple");
            let is_mult = call_method(scope, el, "hasAttribute", &[mk.into()])
                .is_some_and(|v| v.boolean_value(scope));
            if is_mult {
                raw.split(',')
                    .map(|part| {
                        let no_nl = strip_newlines(part);
                        trim_html_ascii_ws(&no_nl).to_string()
                    })
                    .collect::<Vec<_>>()
                    .join(",")
            } else {
                let no_nl = strip_newlines(raw);
                trim_html_ascii_ws(&no_nl).to_string()
            }
        }
        "number" => {
            if parse_html_float(raw).is_some() {
                raw.to_string()
            } else {
                String::new()
            }
        }
        "range" => {
            let mink = v8_str(scope, "min");
            let maxk = v8_str(scope, "max");
            let stepk = v8_str(scope, "step");
            let min_raw = call_method(scope, el, "getAttribute", &[mink.into()])
                .filter(|v| !v.is_null_or_undefined())
                .map(|v| v.to_rust_string_lossy(scope));
            let max_raw = call_method(scope, el, "getAttribute", &[maxk.into()])
                .filter(|v| !v.is_null_or_undefined())
                .map(|v| v.to_rust_string_lossy(scope));
            let step_raw = call_method(scope, el, "getAttribute", &[stepk.into()])
                .filter(|v| !v.is_null_or_undefined())
                .map(|v| v.to_rust_string_lossy(scope));
            let min_n = min_raw.as_deref().and_then(parse_html_float).unwrap_or(0.0);
            let mut max_n = max_raw
                .as_deref()
                .and_then(parse_html_float)
                .unwrap_or(100.0);
            if max_n < min_n {
                max_n = min_n;
            }
            let mut n = parse_html_float(raw)
                .unwrap_or_else(|| min_n + (max_n - min_n) / 2.0)
                .clamp(min_n, max_n);
            let is_any = step_raw
                .as_deref()
                .is_some_and(|s| trim_html_ascii_ws(s).eq_ignore_ascii_case("any"));
            if !is_any {
                let step = step_raw
                    .as_deref()
                    .map(trim_html_ascii_ws)
                    .and_then(parse_html_float)
                    .filter(|&s| s > 0.0)
                    .unwrap_or(1.0);
                let base = min_raw.as_deref().and_then(parse_html_float).unwrap_or(0.0);
                let k = ((n - base) / step).floor();
                let lo = base + k * step;
                let hi = lo + step;
                let lo_in = lo >= min_n - 1e-12 && lo <= max_n + 1e-12;
                let hi_in = hi >= min_n - 1e-12 && hi <= max_n + 1e-12;
                n = match (lo_in, hi_in) {
                    (true, true) => {
                        if (hi - n) <= (n - lo) + 1e-12 {
                            hi.clamp(min_n, max_n)
                        } else {
                            lo.clamp(min_n, max_n)
                        }
                    }
                    (true, false) => lo.clamp(min_n, max_n),
                    (false, true) => hi.clamp(min_n, max_n),
                    (false, false) => n,
                };
            }
            if n == 0.0 {
                n = 0.0;
            }
            v8::Number::new(scope, n)
                .to_string(scope)
                .map(|s| s.to_rust_string_lossy(scope))
                .unwrap_or_else(|| "50".to_string())
        }
        "color" => {
            if raw.len() == 7
                && raw.as_bytes()[0] == b'#'
                && raw.as_bytes()[1..].iter().all(|b| b.is_ascii_hexdigit())
            {
                raw.to_ascii_lowercase()
            } else {
                "#000000".to_string()
            }
        }
        "date" | "month" | "week" | "time" | "datetime-local" => {
            let ts = v8_str(scope, eff_type);
            let rs = v8_str(scope, raw);
            call_global(
                scope,
                global,
                "_ns_sanitizeDateValue",
                &[ts.into(), rs.into()],
            )
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default()
        }
        _ => strip_newlines(raw),
    }
}
