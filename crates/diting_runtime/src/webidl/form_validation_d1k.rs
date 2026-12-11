//! Phase D1k: Native HTML Constraint Validation API (`ValidityState`, `validity`,
//! `validationMessage`, `willValidate`, `checkValidity`, `reportValidity`, `setCustomValidity`,
//! `noValidate`, `formNoValidate`, `__interactiveValidate`).
//!
//! Replaces: `form_validation.js`

use v8::{self, FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::convert::throw_type_error;
use super::dom_wrap_sel_d1h::{def_acc_data, mk_ctor, mk_fn};
use super::finalize_window::{wm_get, wm_set, RawCb};
use super::tail_dom_canvas::{alloc_patch_slot, new_wm, read_patch_slot};

pub(crate) fn form_validation_d1k_external_refs() -> [RawCb; 8] {
    [
        cb_vs_ctor,
        cb_vs_prop,
        cb_ctrl_acc,
        cb_ctrl_method,
        cb_form_check,
        cb_novalidate_get,
        cb_novalidate_set,
        cb_interactive_validate,
    ]
}

// State slot layout (Array len 3):
// 0: custom WeakMap (el -> String)
// 1: views WeakMap (el -> ValidityState)
// 2: vs_el WeakMap (ValidityState -> el)

fn fv_wm<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
    idx: u32,
) -> Option<Local<'s, v8::Object>> {
    read_patch_slot(scope, global, slot)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        .and_then(|a| a.get_index(scope, idx))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

fn elem_attr(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    name: &str,
) -> Option<String> {
    let k = v8_str(scope, name);
    call_method(scope, el, "getAttribute", &[k.into()])
        .filter(|v| !v.is_null_or_undefined())
        .map(|v| v.to_rust_string_lossy(scope))
}

fn elem_has(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>, name: &str) -> bool {
    let k = v8_str(scope, name);
    call_method(scope, el, "hasAttribute", &[k.into()]).is_some_and(|v| v.boolean_value(scope))
}

fn elem_local_name(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> String {
    get_prop(scope, el, "localName")
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default()
}

fn type_of(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> String {
    let ln = elem_local_name(scope, el);
    if ln != "input" {
        return ln;
    }
    let t = elem_attr(scope, el, "type")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "text".to_string())
        .to_ascii_lowercase();
    if matches!(
        t.as_str(),
        "hidden"
            | "text"
            | "search"
            | "tel"
            | "url"
            | "email"
            | "password"
            | "date"
            | "month"
            | "week"
            | "time"
            | "datetime-local"
            | "number"
            | "range"
            | "color"
            | "checkbox"
            | "radio"
            | "file"
            | "submit"
            | "image"
            | "reset"
            | "button"
    ) {
        t
    } else {
        "text".to_string()
    }
}

pub(super) fn fieldset_disabled(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
) -> bool {
    let mut cur =
        get_prop(scope, el, "parentNode").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    while let Some(p) = cur {
        if elem_local_name(scope, p) == "fieldset" && elem_has(scope, p, "disabled") {
            let mut in_first_legend = false;
            if let Some(ch) =
                get_prop(scope, p, "children").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let len = get_prop(scope, ch, "length")
                    .and_then(|v| v.uint32_value(scope))
                    .unwrap_or(0);
                for i in 0..len {
                    if let Some(c) = ch
                        .get_index(scope, i)
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        if elem_local_name(scope, c) == "legend" {
                            in_first_legend = call_method(scope, c, "contains", &[el.into()])
                                .is_some_and(|v| v.boolean_value(scope));
                            break;
                        }
                    }
                }
            }
            if !in_first_legend {
                return true;
            }
        }
        cur = get_prop(scope, p, "parentNode").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    }
    false
}

fn will_validate(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> bool {
    let n = elem_local_name(scope, el);
    if !matches!(n.as_str(), "input" | "select" | "textarea" | "button") {
        return false;
    }
    if elem_has(scope, el, "disabled") || fieldset_disabled(scope, el) {
        return false;
    }
    let mut cur =
        get_prop(scope, el, "parentNode").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    while let Some(p) = cur {
        if elem_local_name(scope, p) == "datalist" {
            return false;
        }
        cur = get_prop(scope, p, "parentNode").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    }
    if n == "button" {
        let ty = elem_attr(scope, el, "type")
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "submit".to_string());
        return !ty.eq_ignore_ascii_case("reset") && !ty.eq_ignore_ascii_case("button");
    }
    if n == "input" {
        let t = type_of(scope, el);
        if matches!(t.as_str(), "hidden" | "reset" | "button") {
            return false;
        }
        if elem_has(scope, el, "readonly") {
            return false;
        }
    }
    !(n == "textarea" && elem_has(scope, el, "readonly"))
}

fn parse_decimal_scaled(s: &str) -> Option<(i128, i32)> {
    let t = s.trim();
    if t.is_empty() {
        return None;
    }
    let (mant, exp_part) = match t.find(['e', 'E']) {
        Some(i) => (&t[..i], Some(&t[i + 1..])),
        None => (t, None),
    };
    let exp: i32 = match exp_part {
        Some(e) => e.parse::<i32>().ok()?,
        None => 0,
    };
    let (neg, rest) = if let Some(r) = mant.strip_prefix('-') {
        (true, r)
    } else if let Some(r) = mant.strip_prefix('+') {
        (false, r)
    } else {
        (false, mant)
    };
    let (int_p, frac_p) = match rest.find('.') {
        Some(i) => (&rest[..i], &rest[i + 1..]),
        None => (rest, ""),
    };
    if (int_p.is_empty() && frac_p.is_empty())
        || !int_p.bytes().all(|b| b.is_ascii_digit())
        || !frac_p.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let mut digits = String::with_capacity(int_p.len() + frac_p.len());
    digits.push_str(int_p);
    digits.push_str(frac_p);
    let trimmed = digits.trim_start_matches('0');
    if trimmed.is_empty() {
        return Some((0, 0));
    }
    let val = trimmed.parse::<i128>().ok()?;
    let scale = exp.checked_sub(frac_p.len() as i32)?;
    Some((if neg { -val } else { val }, scale))
}

fn decimal_step_mismatch(val_s: &str, base_s: &str, step_s: &str) -> Option<bool> {
    let (mut vm, vs) = parse_decimal_scaled(val_s)?;
    let (mut bm, bs) = parse_decimal_scaled(base_s)?;
    let (mut sm, ss) = parse_decimal_scaled(step_s)?;
    if sm <= 0 {
        return None;
    }
    let min_s = vs.min(bs).min(ss);
    let scale_up = |m: i128, s: i32| -> Option<i128> {
        let diff = (s - min_s) as u32;
        if diff > 34 {
            return None;
        }
        m.checked_mul(10i128.checked_pow(diff)?)
    };
    vm = scale_up(vm, vs)?;
    bm = scale_up(bm, bs)?;
    sm = scale_up(sm, ss)?;
    let diff = vm.checked_sub(bm)?;
    Some(diff % sm != 0)
}

fn parse_num_str(s: &str) -> f64 {
    let t = s.trim();
    if t.is_empty() {
        return f64::NAN;
    }
    match t.parse::<f64>() {
        Ok(v) if v.is_finite() => v,
        _ => f64::NAN,
    }
}

fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = y - i64::from(m <= 2);
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = i64::from(m) + if m > 2 { -3 } else { 9 };
    let doy = (153 * mp + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn cal_days_in_month(y: i64, m: u32) -> u32 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

fn cal_iso_weeks_in_year(y: i64) -> u32 {
    let p =
        |yy: i64| (yy + yy.div_euclid(4) - yy.div_euclid(100) + yy.div_euclid(400)).rem_euclid(7);
    if p(y) == 4 || p(y - 1) == 3 {
        53
    } else {
        52
    }
}

fn cal_iso_week1_monday_ms(y: i64) -> i64 {
    let jan4 = days_from_civil(y, 1, 4);
    let dow = (jan4 + 3).rem_euclid(7);
    (jan4 - dow) * 86_400_000
}

fn parse_temporal(t: &str, s: &str) -> f64 {
    let b = s.as_bytes();
    match t {
        "date" => {
            let parts: Vec<&str> = s.split('-').collect();
            if parts.len() != 3
                || !(4..=6).contains(&parts[0].len())
                || parts[1].len() != 2
                || parts[2].len() != 2
            {
                return f64::NAN;
            }
            if !parts.iter().all(|p| p.bytes().all(|c| c.is_ascii_digit())) {
                return f64::NAN;
            }
            let (Ok(y), Ok(m), Ok(d)) = (
                parts[0].parse::<i64>(),
                parts[1].parse::<u32>(),
                parts[2].parse::<u32>(),
            ) else {
                return f64::NAN;
            };
            if !(1..=275_760).contains(&y)
                || !(1..=12).contains(&m)
                || d < 1
                || d > cal_days_in_month(y, m)
            {
                return f64::NAN;
            }
            (days_from_civil(y, m, d) * 86_400_000) as f64
        }
        "month" => {
            let parts: Vec<&str> = s.split('-').collect();
            if parts.len() != 2 || !(4..=6).contains(&parts[0].len()) || parts[1].len() != 2 {
                return f64::NAN;
            }
            if !parts.iter().all(|p| p.bytes().all(|c| c.is_ascii_digit())) {
                return f64::NAN;
            }
            let (Ok(y), Ok(m)) = (parts[0].parse::<i64>(), parts[1].parse::<u32>()) else {
                return f64::NAN;
            };
            if !(1..=275_760).contains(&y) || !(1..=12).contains(&m) {
                return f64::NAN;
            }
            ((y - 1970) * 12 + i64::from(m - 1)) as f64
        }
        "week" => {
            let Some((ys, ws)) = s.split_once("-W") else {
                return f64::NAN;
            };
            if !(4..=6).contains(&ys.len())
                || ws.len() != 2
                || !ys.bytes().all(|c| c.is_ascii_digit())
                || !ws.bytes().all(|c| c.is_ascii_digit())
            {
                return f64::NAN;
            }
            let (Ok(y), Ok(w)) = (ys.parse::<i64>(), ws.parse::<u32>()) else {
                return f64::NAN;
            };
            if !(1..=275_760).contains(&y) || w < 1 || w > cal_iso_weeks_in_year(y) {
                return f64::NAN;
            }
            (cal_iso_week1_monday_ms(y) + i64::from(w - 1) * 604_800_000) as f64
        }
        "time" => {
            if b.len() < 5 || b[2] != b':' {
                return f64::NAN;
            }
            let (main, ms) = match s.split_once('.') {
                Some((m, f)) => {
                    if f.is_empty() || f.len() > 3 || !f.bytes().all(|c| c.is_ascii_digit()) {
                        return f64::NAN;
                    }
                    let mut pad = String::from(f);
                    while pad.len() < 3 {
                        pad.push('0');
                    }
                    (m, pad.parse::<u32>().unwrap_or(0))
                }
                None => (s, 0),
            };
            let p: Vec<&str> = main.split(':').collect();
            if !(p.len() == 2 || p.len() == 3)
                || (p.len() == 2 && s.contains('.'))
                || !p
                    .iter()
                    .all(|x| x.len() == 2 && x.bytes().all(|c| c.is_ascii_digit()))
            {
                return f64::NAN;
            }
            let (Ok(hh), Ok(mm)) = (p[0].parse::<u32>(), p[1].parse::<u32>()) else {
                return f64::NAN;
            };
            let ss: u32 = match p.get(2) {
                Some(x) => match x.parse::<u32>() {
                    Ok(v) => v,
                    Err(_) => return f64::NAN,
                },
                None => 0,
            };
            if hh > 23 || mm > 59 || ss > 59 {
                return f64::NAN;
            }
            (((hh * 60 + mm) * 60 + ss) * 1000 + ms) as f64
        }
        "datetime-local" => {
            let Some((dp, tp)) = s.split_once('T').or_else(|| s.split_once(' ')) else {
                return f64::NAN;
            };
            let date_ms = parse_temporal("date", dp);
            let time_ms = parse_temporal("time", tp);
            if date_ms.is_nan() || time_ms.is_nan() {
                f64::NAN
            } else {
                date_ms + time_ms
            }
        }
        _ => f64::NAN,
    }
}

fn parse_range_val(t: &str, s: &str) -> f64 {
    if t == "number" || t == "range" {
        parse_num_str(s)
    } else {
        parse_temporal(t, s)
    }
}

fn is_valid_email(s: &str) -> bool {
    let Some((local, domain)) = s.split_once('@') else {
        return false;
    };
    if local.is_empty() || domain.is_empty() || domain.contains('@') {
        return false;
    }
    let local_ok = local.bytes().all(|b| {
        b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'.' | b'!'
                    | b'#'
                    | b'$'
                    | b'%'
                    | b'&'
                    | b'\''
                    | b'*'
                    | b'+'
                    | b'/'
                    | b'='
                    | b'?'
                    | b'^'
                    | b'_'
                    | b'`'
                    | b'{'
                    | b'|'
                    | b'}'
                    | b'~'
                    | b'-'
            )
    });
    if !local_ok {
        return false;
    }
    for label in domain.split('.') {
        if label.is_empty() || label.len() > 63 {
            return false;
        }
        let lb = label.as_bytes();
        if !lb[0].is_ascii_alphanumeric() || !lb[lb.len() - 1].is_ascii_alphanumeric() {
            return false;
        }
        if !lb.iter().all(|&b| b.is_ascii_alphanumeric() || b == b'-') {
            return false;
        }
    }
    true
}

pub(super) fn radio_group_members<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    el: Local<'s, v8::Object>,
) -> Vec<Local<'s, v8::Object>> {
    let Some(name) = elem_attr(scope, el, "name").filter(|s| !s.is_empty()) else {
        return vec![el];
    };
    let form = get_prop(scope, el, "form");
    let root = call_method(scope, el, "getRootNode", &[])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .or_else(|| {
            form.filter(|v| v.boolean_value(scope))
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        });
    let Some(root) = root else {
        return vec![el];
    };
    if root.strict_equals(el.into()) {
        return vec![el];
    }
    let sel = v8_str(scope, "input[type=radio]");
    let Some(list) = call_method(scope, root, "querySelectorAll", &[sel.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return vec![el];
    };
    let len = get_prop(scope, list, "length")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let mut out = Vec::new();
    for i in 0..len {
        if let Some(r) = list
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if elem_attr(scope, r, "name").as_deref() == Some(name.as_str()) {
                let rf = get_prop(scope, r, "form");
                let same_form = match (form, rf) {
                    (Some(a), Some(b)) => a.strict_equals(b),
                    (None, None) => true,
                    _ => false,
                };
                if same_form {
                    out.push(r);
                }
            }
        }
    }
    out
}

fn step_info(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    t: &str,
) -> Option<(f64, f64)> {
    let raw = elem_attr(scope, el, "step");
    if raw
        .as_deref()
        .is_some_and(|s| s.eq_ignore_ascii_case("any"))
    {
        return None;
    }
    let dflt = match t {
        "time" | "datetime-local" => 60.0,
        _ => 1.0,
    };
    let scale = match t {
        "date" => 86_400_000.0,
        "week" => 604_800_000.0,
        "time" | "datetime-local" => 1000.0,
        _ => 1.0,
    };
    let mut step = raw.as_deref().map(parse_num_str).unwrap_or(f64::NAN);
    if step.is_nan() || step <= 0.0 {
        step = dflt;
    }
    let scaled_step = step * scale;
    let min_v = parse_range_val(t, &elem_attr(scope, el, "min").unwrap_or_default());
    let base = if min_v.is_finite() {
        min_v
    } else {
        let val_v = parse_range_val(t, &elem_attr(scope, el, "value").unwrap_or_default());
        if val_v.is_finite() {
            val_v
        } else if t == "week" {
            -259_200_000.0
        } else {
            0.0
        }
    };
    Some((scaled_step, base))
}

#[derive(Default, Clone, Copy)]
struct ValidityFlags {
    value_missing: bool,
    type_mismatch: bool,
    pattern_mismatch: bool,
    too_long: bool,
    too_short: bool,
    range_underflow: bool,
    range_overflow: bool,
    step_mismatch: bool,
    bad_input: bool,
    custom_error: bool,
}

impl ValidityFlags {
    fn any_invalid(&self) -> bool {
        self.value_missing
            || self.type_mismatch
            || self.pattern_mismatch
            || self.too_long
            || self.too_short
            || self.range_underflow
            || self.range_overflow
            || self.step_mismatch
            || self.bad_input
            || self.custom_error
    }
}

fn compute_validity<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
    el: Local<'s, v8::Object>,
) -> ValidityFlags {
    let mut out = ValidityFlags::default();
    if let Some(cwm) = fv_wm(scope, global, slot, 0) {
        out.custom_error = wm_get(scope, cwm, el.into()).is_some_and(|v| v.boolean_value(scope));
    }
    let n = elem_local_name(scope, el);
    let is_mutable = !elem_has(scope, el, "disabled")
        && !fieldset_disabled(scope, el)
        && !elem_has(scope, el, "readonly");
    if n == "select" {
        if elem_has(scope, el, "required") {
            let opts = super::html_controls_sel_d1n::eval_select_options(scope, el);
            let sel = super::html_controls_sel_d1n::eval_select_selected_options(scope, el);
            let sz = elem_attr(scope, el, "size")
                .map(|s| parse_num_str(&s))
                .unwrap_or(f64::NAN);
            let placeholder = !elem_has(scope, el, "multiple") && (sz.is_nan() || sz <= 1.0);
            if sel.is_empty() {
                out.value_missing = true;
            } else if placeholder {
                if let Some(&first_opt) = opts.first() {
                    let direct_child = get_prop(scope, first_opt, "parentNode")
                        .is_some_and(|p| p.strict_equals(el.into()));
                    let first_empty = get_prop(scope, first_opt, "value")
                        .map(|v| v.to_rust_string_lossy(scope))
                        .unwrap_or_default()
                        .is_empty();
                    if direct_child
                        && first_empty
                        && sel.len() == 1
                        && sel[0].strict_equals(first_opt.into())
                    {
                        out.value_missing = true;
                    }
                }
            }
        }
        return out;
    }
    if n == "textarea" {
        let val = get_prop(scope, el, "value")
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        out.value_missing = is_mutable && elem_has(scope, el, "required") && val.is_empty();
        (out.too_short, out.too_long, _) =
            super::html_input_sanitize_d1n::apply_user_edit_length_and_bad_input(
                scope, global, el, "textarea", "textarea", &val, is_mutable,
            );
        return out;
    }
    if n != "input" {
        return out;
    }
    let t = type_of(scope, el);
    let v = get_prop(scope, el, "value")
        .filter(|x| !x.is_null_or_undefined())
        .map(|x| x.to_rust_string_lossy(scope))
        .unwrap_or_default();
    (out.too_short, out.too_long, out.bad_input) =
        super::html_input_sanitize_d1n::apply_user_edit_length_and_bad_input(
            scope, global, el, "input", &t, &v, is_mutable,
        );
    if t == "checkbox" {
        if elem_has(scope, el, "required") {
            out.value_missing =
                !get_prop(scope, el, "checked").is_some_and(|x| x.boolean_value(scope));
        }
    } else if t == "radio" {
        if elem_attr(scope, el, "name").is_some_and(|s| !s.is_empty()) {
            let members = radio_group_members(scope, el);
            let group_req = elem_has(scope, el, "required")
                || members.iter().any(|&r| elem_has(scope, r, "required"));
            if group_req {
                let any_chk = members.iter().any(|&r| {
                    get_prop(scope, r, "checked").is_some_and(|x| x.boolean_value(scope))
                });
                out.value_missing = !any_chk;
            }
        }
    } else if t == "file" {
        if elem_has(scope, el, "required") {
            let flen = get_prop(scope, el, "files")
                .and_then(|x| Local::<v8::Object>::try_from(x).ok())
                .and_then(|f| get_prop(scope, f, "length"))
                .and_then(|x| x.uint32_value(scope))
                .unwrap_or(0);
            out.value_missing = flen == 0;
        }
    } else if matches!(
        t.as_str(),
        "text"
            | "search"
            | "url"
            | "tel"
            | "email"
            | "password"
            | "date"
            | "month"
            | "week"
            | "time"
            | "datetime-local"
            | "number"
    ) && is_mutable
        && elem_has(scope, el, "required")
    {
        out.value_missing = v.is_empty();
    }
    if !v.is_empty() {
        if t == "email" {
            if elem_has(scope, el, "multiple") {
                out.type_mismatch = !v.split(',').all(|p| is_valid_email(p.trim()));
            } else {
                out.type_mismatch = !is_valid_email(v.trim());
            }
        } else if t == "url" {
            if let Some(uc) =
                get_prop(scope, global, "URL").and_then(|x| Local::<v8::Function>::try_from(x).ok())
            {
                let vv = v8_str(scope, &v);
                v8::tc_scope!(let tc, scope);
                if uc.new_instance(tc, &[vv.into()]).is_none() {
                    tc.reset();
                    out.type_mismatch = true;
                }
            }
        }
        if matches!(
            t.as_str(),
            "text" | "search" | "tel" | "url" | "email" | "password"
        ) && elem_has(scope, el, "pattern")
        {
            if let (Some(pat), Some(re_ctor)) = (
                elem_attr(scope, el, "pattern"),
                get_prop(scope, global, "RegExp")
                    .and_then(|x| Local::<v8::Function>::try_from(x).ok()),
            ) {
                let raw_pat = v8_str(scope, &pat);
                let full = v8_str(scope, &format!("^(?:{pat})$"));
                let flg = v8_str(scope, "v");
                v8::tc_scope!(let tc, scope);
                if re_ctor
                    .new_instance(tc, &[raw_pat.into(), flg.into()])
                    .is_some()
                {
                    if let Some(re) = re_ctor.new_instance(tc, &[full.into(), flg.into()]) {
                        if t == "email" && elem_has(tc, el, "multiple") {
                            let mut mismatch = false;
                            for part in v.split(',') {
                                let pv =
                                    v8_str(tc, part.trim_matches([' ', '\t', '\n', '\x0c', '\r']));
                                if let Some(m) = call_method(tc, re, "test", &[pv.into()]) {
                                    if !m.boolean_value(tc) {
                                        mismatch = true;
                                        break;
                                    }
                                }
                            }
                            out.pattern_mismatch = mismatch;
                        } else {
                            let vv = v8_str(tc, &v);
                            if let Some(m) = call_method(tc, re, "test", &[vv.into()]) {
                                out.pattern_mismatch = !m.boolean_value(tc);
                            }
                        }
                    }
                } else {
                    tc.reset();
                }
            }
        }
        if matches!(
            t.as_str(),
            "number" | "range" | "date" | "month" | "week" | "time" | "datetime-local"
        ) {
            let x = parse_range_val(&t, &v);
            if x.is_finite() {
                let min_v = parse_range_val(&t, &elem_attr(scope, el, "min").unwrap_or_default());
                let max_v = parse_range_val(&t, &elem_attr(scope, el, "max").unwrap_or_default());
                if t == "time" && min_v.is_finite() && max_v.is_finite() && min_v > max_v {
                    if x < min_v && x > max_v {
                        out.range_underflow = true;
                        out.range_overflow = true;
                    }
                } else {
                    if min_v.is_finite() && x < min_v {
                        out.range_underflow = true;
                    }
                    if max_v.is_finite() && x > max_v {
                        out.range_overflow = true;
                    }
                }
                if let Some((step, base)) = step_info(scope, el, &t) {
                    let dec_res = if t == "number" {
                        let min_s = elem_attr(scope, el, "min").unwrap_or_default();
                        let val_s = elem_attr(scope, el, "value").unwrap_or_default();
                        let base_s = if parse_num_str(&min_s).is_finite() {
                            min_s
                        } else if parse_num_str(&val_s).is_finite() {
                            val_s
                        } else {
                            "0".to_string()
                        };
                        let raw_step = elem_attr(scope, el, "step").unwrap_or_default();
                        let step_s = if parse_num_str(&raw_step) > 0.0 {
                            raw_step
                        } else {
                            "1".to_string()
                        };
                        decimal_step_mismatch(&v, &base_s, &step_s)
                    } else {
                        None
                    };
                    if let Some(m) = dec_res {
                        out.step_mismatch = m;
                    } else {
                        let q = (x - base) / step;
                        out.step_mismatch = (q - q.round()).abs() > 1e-7;
                    }
                }
            }
        }
    }
    out
}

fn fmt_num(x: f64) -> String {
    let r = (x * 1e6).round() / 1e6;
    if r == 0.0 {
        "0".to_string()
    } else {
        format!("{r}")
    }
}

fn is_zh(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) -> bool {
    get_prop(scope, global, "navigator")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|n| get_prop(scope, n, "language"))
        .map(|v| v.to_rust_string_lossy(scope))
        .is_some_and(|s| s.get(..2).is_some_and(|p| p.eq_ignore_ascii_case("zh")))
}

fn fmt_date(t: &str, s: &str, zh: bool) -> String {
    if t == "date" {
        let parts: Vec<&str> = s.split('-').collect();
        if parts.len() >= 3
            && parts[0].len() >= 4
            && parts[1].len() == 2
            && parts[2].len() >= 2
            && parts[0].bytes().all(|c| c.is_ascii_digit())
            && parts[1].bytes().all(|c| c.is_ascii_digit())
            && parts[2]
                .get(..2)
                .is_some_and(|d| d.bytes().all(|c| c.is_ascii_digit()))
        {
            let d2 = &parts[2][..2];
            if zh {
                return format!("{}/{}/{d2}", parts[0], parts[1]);
            }
            let m: u32 = parts[1].parse().unwrap_or(0);
            let d: u32 = d2.parse().unwrap_or(0);
            return format!("{m}/{d}/{}", parts[0]);
        }
    }
    s.to_string()
}

fn validation_message<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
    el: Local<'s, v8::Object>,
) -> String {
    if let Some(cwm) = fv_wm(scope, global, slot, 0) {
        if let Some(c) = wm_get(scope, cwm, el.into()).filter(|v| v.boolean_value(scope)) {
            return c.to_rust_string_lossy(scope);
        }
    }
    let f = compute_validity(scope, global, slot, el);
    let ln = elem_local_name(scope, el);
    let t = if ln == "input" {
        type_of(scope, el)
    } else {
        ln
    };
    let zh = is_zh(scope, global);
    if f.value_missing {
        return match (t.as_str(), zh) {
            ("checkbox", false) => "Please check this box if you want to proceed.".into(),
            ("checkbox", true) => "如果要继续，请选中此框。".into(),
            ("radio", false) => "Please select one of these options.".into(),
            ("radio", true) => "请从这些选项中选择一个。".into(),
            ("file", false) => "Please select a file.".into(),
            ("file", true) => "请选择一个文件。".into(),
            ("select", false) => "Please select an item in the list.".into(),
            ("select", true) => "请在列表中选择一项。".into(),
            (_, false) => "Please fill out this field.".into(),
            (_, true) => "请填写此字段。".into(),
        };
    }
    if f.type_mismatch {
        let v = get_prop(scope, el, "value")
            .map(|x| x.to_rust_string_lossy(scope))
            .unwrap_or_default();
        if t == "email" {
            if !v.contains('@') {
                return if zh {
                    format!("请在电子邮件地址中包括“@”。“{v}”中缺少“@”。")
                } else {
                    format!("Please include an '@' in the email address. '{v}' is missing an '@'.")
                };
            }
            let mut sp = v.split('@');
            let local = sp.next().unwrap_or("");
            let domain = sp.next().unwrap_or("");
            if local.is_empty() {
                return if zh {
                    format!("请在“@”前面输入内容。“{v}”不完整。")
                } else {
                    format!("Please enter a part followed by '@'. '{v}' is incomplete.")
                };
            }
            if domain.is_empty() {
                return if zh {
                    format!("请在“@”后面输入内容。“{v}”不完整。")
                } else {
                    format!("Please enter a part following '@'. '{v}' is incomplete.")
                };
            }
            return if zh {
                "请输入电子邮件地址。".into()
            } else {
                "Please enter an email address.".into()
            };
        }
        return if zh {
            "请输入网址。".into()
        } else {
            "Please enter a URL.".into()
        };
    }
    if f.pattern_mismatch {
        return if zh {
            "请与所请求的格式保持一致。".into()
        } else {
            "Please match the requested format.".into()
        };
    }
    if let Some(m) = super::html_input_sanitize_d1n::length_bad_input_message(
        f.bad_input,
        f.too_short,
        f.too_long,
        zh,
    ) {
        return m;
    }
    let numeric = t == "number" || t == "range";
    if f.range_underflow {
        let min = elem_attr(scope, el, "min").unwrap_or_default();
        if numeric {
            let n = fmt_num(parse_num_str(&min));
            return if zh {
                format!("值必须大于或等于 {n}。")
            } else {
                format!("Value must be greater than or equal to {n}.")
            };
        }
        let d = fmt_date(&t, &min, zh);
        return if zh {
            format!("指定的值不得早于{d}。")
        } else {
            format!("Value must be {d} or later.")
        };
    }
    if f.range_overflow {
        let max = elem_attr(scope, el, "max").unwrap_or_default();
        if numeric {
            let n = fmt_num(parse_num_str(&max));
            return if zh {
                format!("值必须小于或等于 {n}。")
            } else {
                format!("Value must be less than or equal to {n}.")
            };
        }
        let d = fmt_date(&t, &max, zh);
        return if zh {
            format!("指定的值不得晚于{d}。")
        } else {
            format!("Value must be {d} or earlier.")
        };
    }
    if f.step_mismatch {
        if let Some((step, base)) = step_info(scope, el, &t) {
            let val = get_prop(scope, el, "value")
                .map(|x| x.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let x = parse_range_val(&t, &val);
            let lo = base + ((x - base) / step).floor() * step;
            let hi = lo + step;
            let fmt_step_val = |sc: &mut v8::PinScope<'_, '_>, v_num: f64| -> String {
                if matches!(
                    t.as_str(),
                    "date" | "month" | "week" | "time" | "datetime-local"
                ) {
                    let ts = v8_str(sc, &t);
                    let nv = v8::Number::new(sc, v_num);
                    if let Some(s) =
                        call_global(sc, global, "_inputFormatNumber", &[ts.into(), nv.into()])
                    {
                        return s.to_rust_string_lossy(sc);
                    }
                }
                fmt_num(v_num)
            };
            let los = fmt_step_val(scope, lo);
            let his = fmt_step_val(scope, hi);
            return if zh {
                format!("请输入有效值。两个最接近的有效值分别为{los}和{his}。")
            } else {
                format!(
                    "Please enter a valid value. The two nearest valid values are {los} and {his}."
                )
            };
        }
    }
    String::new()
}

fn is_invalid<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
    el: Local<'s, v8::Object>,
) -> bool {
    will_validate(scope, el) && compute_validity(scope, global, slot, el).any_invalid()
}

fn fire_invalid(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> bool {
    let Some(ev_ctor) =
        get_prop(scope, global, "Event").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return true;
    };
    let init = v8::Object::new(scope);
    let tv = v8::Boolean::new(scope, true);
    set_prop(scope, init, "cancelable", tv.into());
    let ty = v8_str(scope, "invalid");
    let Some(ev) = ev_ctor.new_instance(scope, &[ty.into(), init.into()]) else {
        return true;
    };
    call_method(scope, el, "dispatchEvent", &[ev.into()]).is_some_and(|v| v.boolean_value(scope))
}

fn form_check(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
    form: Local<'_, v8::Object>,
    report: bool,
) -> bool {
    let list = get_prop(scope, form, "elements")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .or_else(|| {
            let sel = v8_str(scope, "input,select,textarea,button");
            call_method(scope, form, "querySelectorAll", &[sel.into()])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        });
    let Some(list) = list else {
        return true;
    };
    let len = get_prop(scope, list, "length")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let mut bad = Vec::new();
    for i in 0..len {
        if let Some(el) = list
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if super::face_d1q::is_face(scope, el) {
                if super::face_d1q::face_is_invalid(scope, el) {
                    bad.push(el);
                }
            } else if is_invalid(scope, global, slot, el) {
                bad.push(el);
            }
        }
    }
    let mut first: Option<Local<v8::Object>> = None;
    for &el in &bad {
        let not_canceled = fire_invalid(scope, global, el);
        if not_canceled && first.is_none() {
            first = Some(el);
        }
    }
    if report {
        if let Some(el) = first {
            if get_prop(scope, el, "focus").is_some_and(|v| v.is_function()) {
                v8::tc_scope!(let tc, scope);
                let _ = call_method(tc, el, "focus", &[]);
            }
        }
    }
    bad.is_empty()
}

// =========================================================================
// Callbacks
// =========================================================================

unsafe extern "C" fn cb_vs_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let name = Local::<v8::Object>::try_from(args.new_target())
        .ok()
        .and_then(|nt| get_prop(scope, nt, "name"))
        .filter(|v| v.boolean_value(scope))
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_else(|| "?".to_string());
    let msg = format!("Failed to construct '{name}': Illegal constructor");
    throw_type_error(scope, &msg);
}

unsafe extern "C" fn cb_vs_prop(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let (slot, kind) = (packed >> 4, packed & 15);
    let global = scope.get_current_context().global(scope);
    let Some(el) = fv_wm(scope, global, slot, 2)
        .and_then(|wm| wm_get(scope, wm, args.this().into()))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        throw_type_error(scope, "Illegal invocation");
        return;
    };
    let f = compute_validity(scope, global, slot, el);
    let b = match kind {
        0 => !f.any_invalid(),
        1 => f.value_missing,
        2 => f.type_mismatch,
        3 => f.pattern_mismatch,
        4 => f.too_long,
        5 => f.too_short,
        6 => f.range_underflow,
        7 => f.range_overflow,
        8 => f.step_mismatch,
        9 => f.bad_input,
        10 => f.custom_error,
        _ => false,
    };
    rv.set(v8::Boolean::new(scope, b).into());
}

unsafe extern "C" fn cb_ctrl_acc(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let (slot, kind) = (packed >> 2, packed & 3);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    match kind {
        0 => {
            let (Some(vwm), Some(ewm)) =
                (fv_wm(scope, global, slot, 1), fv_wm(scope, global, slot, 2))
            else {
                return;
            };
            if let Some(existing) = wm_get(scope, vwm, this.into()).filter(|v| !v.is_undefined()) {
                rv.set(existing);
                return;
            }
            let vs = v8::Object::new(scope);
            if let Some(p) = get_prop(scope, global, "ValidityState")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|c| get_prop(scope, c, "prototype"))
            {
                vs.set_prototype(scope, p);
            }
            wm_set(scope, vwm, this.into(), vs.into());
            wm_set(scope, ewm, vs.into(), this.into());
            rv.set(vs.into());
        }
        1 => {
            let msg = if will_validate(scope, this) {
                validation_message(scope, global, slot, this)
            } else {
                String::new()
            };
            rv.set(v8_str(scope, &msg).into());
        }
        2 => {
            let wv = will_validate(scope, this);
            rv.set(v8::Boolean::new(scope, wv).into());
        }
        _ => {}
    }
}

unsafe extern "C" fn cb_ctrl_method(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let (slot, kind) = (packed >> 2, packed & 3);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    match kind {
        0 => {
            if !is_invalid(scope, global, slot, this) {
                rv.set(v8::Boolean::new(scope, true).into());
                return;
            }
            let _ = fire_invalid(scope, global, this);
            rv.set(v8::Boolean::new(scope, false).into());
        }
        1 => {
            if !is_invalid(scope, global, slot, this) {
                rv.set(v8::Boolean::new(scope, true).into());
                return;
            }
            if fire_invalid(scope, global, this)
                && get_prop(scope, this, "focus").is_some_and(|v| v.is_function())
            {
                v8::tc_scope!(let tc, scope);
                let _ = call_method(tc, this, "focus", &[]);
            }
            rv.set(v8::Boolean::new(scope, false).into());
        }
        2 => {
            let s = args
                .get(0)
                .to_rust_string_lossy(scope)
                .replace("\r\n", "\n")
                .replace('\r', "\n");
            if let Some(cwm) = fv_wm(scope, global, slot, 0) {
                if !s.is_empty() {
                    let sv = v8_str(scope, &s);
                    wm_set(scope, cwm, this.into(), sv.into());
                } else {
                    let _ = call_method(scope, cwm, "delete", &[this.into()]);
                }
            }
        }
        _ => {}
    }
}

unsafe extern "C" fn cb_form_check(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let (slot, report) = (packed >> 1, (packed & 1) != 0);
    let global = scope.get_current_context().global(scope);
    let ok = form_check(scope, global, slot, args.this(), report);
    rv.set(v8::Boolean::new(scope, ok).into());
}

unsafe extern "C" fn cb_novalidate_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let is_form_nv = args.data().int32_value(scope).unwrap_or(0) != 0;
    let attr = if is_form_nv {
        "formnovalidate"
    } else {
        "novalidate"
    };
    let ok = elem_has(scope, args.this(), attr);
    rv.set(v8::Boolean::new(scope, ok).into());
}

unsafe extern "C" fn cb_novalidate_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let is_form_nv = args.data().int32_value(scope).unwrap_or(0) != 0;
    let attr = if is_form_nv {
        "formnovalidate"
    } else {
        "novalidate"
    };
    let k = v8_str(scope, attr);
    if args.get(0).boolean_value(scope) {
        let emp = v8_str(scope, "");
        let _ = call_method(scope, args.this(), "setAttribute", &[k.into(), emp.into()]);
    } else {
        let _ = call_method(scope, args.this(), "removeAttribute", &[k.into()]);
    }
}

unsafe extern "C" fn cb_interactive_validate(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let Ok(form) = Local::<v8::Object>::try_from(args.get(0)) else {
        rv.set(v8::Boolean::new(scope, true).into());
        return;
    };
    let form_nv = get_prop(scope, form, "noValidate").is_some_and(|v| v.boolean_value(scope));
    let sub_nv = Local::<v8::Object>::try_from(args.get(1))
        .ok()
        .and_then(|s| get_prop(scope, s, "formNoValidate"))
        .is_some_and(|v| v.boolean_value(scope));
    if form_nv || sub_nv {
        rv.set(v8::Boolean::new(scope, true).into());
        return;
    }
    let ok = form_check(scope, global, slot, form, true);
    rv.set(v8::Boolean::new(scope, ok).into());
}

pub fn install_form_validation(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let state = v8::Array::new(scope, 3);
    let wm0 = new_wm(scope, global).unwrap();
    let wm1 = new_wm(scope, global).unwrap();
    let wm2 = new_wm(scope, global).unwrap();
    state.set_index(scope, 0, wm0.into());
    state.set_index(scope, 1, wm1.into());
    state.set_index(scope, 2, wm2.into());
    let slot = alloc_patch_slot(scope, global, state.into());
    let slot_v: Local<v8::Value> = v8::Integer::new(scope, slot).into();
    let undef: Local<v8::Value> = v8::undefined(scope).into();

    let Some(oc) =
        get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };

    let vs_ctor = mk_ctor(scope, cb_vs_ctor, "ValidityState", 0, undef);
    let vs_proto = get_prop(scope, vs_ctor.into(), "prototype")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .unwrap();
    for (name, k) in [
        ("valid", 0),
        ("valueMissing", 1),
        ("typeMismatch", 2),
        ("patternMismatch", 3),
        ("tooLong", 4),
        ("tooShort", 5),
        ("rangeUnderflow", 6),
        ("rangeOverflow", 7),
        ("stepMismatch", 8),
        ("badInput", 9),
        ("customError", 10),
    ] {
        let d: Local<v8::Value> = v8::Integer::new(scope, (slot << 4) | k).into();
        def_acc_data(scope, vs_proto, name, cb_vs_prop, None, Some(d));
    }
    {
        let sym = v8::Symbol::get_to_string_tag(scope);
        let desc = v8::Object::new(scope);
        let tv = v8::Boolean::new(scope, true);
        let s = v8_str(scope, "ValidityState");
        set_prop(scope, desc, "value", s.into());
        set_prop(scope, desc, "configurable", tv.into());
        let _ = call_method(
            scope,
            oc,
            "defineProperty",
            &[vs_proto.into(), sym.into(), desc.into()],
        );
    }
    set_prop(scope, global, "ValidityState", vs_ctor.into());
    let _ = call_global(scope, global, "_markNative", &[vs_ctor.into()]);

    let tv = v8::Boolean::new(scope, true);
    let def_m = |sc: &mut v8::PinScope<'_, '_>,
                 proto: Local<'_, v8::Object>,
                 name: &str,
                 f: Local<'_, v8::Function>| {
        let desc = v8::Object::new(sc);
        set_prop(sc, desc, "value", f.into());
        set_prop(sc, desc, "writable", tv.into());
        set_prop(sc, desc, "configurable", tv.into());
        let ks = v8_str(sc, name);
        let _ = call_method(
            sc,
            oc,
            "defineProperty",
            &[proto.into(), ks.into(), desc.into()],
        );
        let _ = call_global(sc, global, "_markNative", &[f.into()]);
    };

    for cname in [
        "HTMLInputElement",
        "HTMLSelectElement",
        "HTMLTextAreaElement",
        "HTMLButtonElement",
    ] {
        let Some(proto) = get_prop(scope, global, cname)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|c| get_prop(scope, c, "prototype"))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        for (name, k) in [
            ("validity", 0),
            ("validationMessage", 1),
            ("willValidate", 2),
        ] {
            let d: Local<v8::Value> = v8::Integer::new(scope, (slot << 2) | k).into();
            def_acc_data(scope, proto, name, cb_ctrl_acc, None, Some(d));
        }
        for (name, len, k) in [
            ("checkValidity", 0, 0),
            ("reportValidity", 0, 1),
            ("setCustomValidity", 1, 2),
        ] {
            let d: Local<v8::Value> = v8::Integer::new(scope, (slot << 2) | k).into();
            let f = mk_fn(scope, cb_ctrl_method, name, len, d);
            def_m(scope, proto, name, f);
        }
    }

    if let Some(fproto) = get_prop(scope, global, "HTMLFormElement")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let dc: Local<v8::Value> = v8::Integer::new(scope, slot << 1).into();
        let dr: Local<v8::Value> = v8::Integer::new(scope, (slot << 1) | 1).into();
        let fc = mk_fn(scope, cb_form_check, "checkValidity", 0, dc);
        let fr = mk_fn(scope, cb_form_check, "reportValidity", 0, dr);
        def_m(scope, fproto, "checkValidity", fc);
        def_m(scope, fproto, "reportValidity", fr);
        let d0: Local<v8::Value> = v8::Integer::new(scope, 0).into();
        def_acc_data(
            scope,
            fproto,
            "noValidate",
            cb_novalidate_get,
            Some(cb_novalidate_set),
            Some(d0),
        );
    }

    let d1: Local<v8::Value> = v8::Integer::new(scope, 1).into();
    for cname in ["HTMLInputElement", "HTMLButtonElement"] {
        if let Some(proto) = get_prop(scope, global, cname)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|c| get_prop(scope, c, "prototype"))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            def_acc_data(
                scope,
                proto,
                "formNoValidate",
                cb_novalidate_get,
                Some(cb_novalidate_set),
                Some(d1),
            );
        }
    }

    let iv = mk_fn(scope, cb_interactive_validate, "", 2, slot_v);
    set_prop(scope, global, "__interactiveValidate", iv.into());
}
