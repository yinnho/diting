//! Split from `html_controls_d1n.rs`: dedicated `HTMLLabelElement.prototype.form`
//! (`cb_label_form`), `labels` / `maxLength` / `minLength` accessors, and
//! HTML §4.10.5.4 `stepUp` / `stepDown` (`step_by`).

use super::blob_form_d1e::{call_global, get_prop, set_prop, v8_str};
use super::convert::throw_dom_exception;
use super::finalize_window::RawCb;
use super::html_controls_d1n::input_type;
use super::html_input_sanitize_d1n::{
    normalize_datetime_local_frac, parse_html_float, step_input_calc,
};
use super::value_families::call_method;
use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

pub(crate) fn html_controls_label_d1n_external_refs() -> [RawCb; 1] {
    [cb_label_form]
}

/// HTML §4.10.4 `HTMLLabelElement.prototype.form`:
/// Returns `this.control.form` if `this.control` is a form-associated element
/// (excluding `<meter>` and `<progress>`), otherwise `null`.
pub(super) unsafe extern "C" fn cb_label_form(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let Some(ctrl) = call_global(scope, global, "_labeledControl", &[this.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        rv.set_null();
        return;
    };
    let ln = get_prop(scope, ctrl, "localName")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let is_form_assoc = matches!(
        ln.as_str(),
        "button" | "fieldset" | "input" | "object" | "output" | "select" | "textarea" | "img"
    ) || super::face_d1q::is_face(scope, ctrl);
    if !is_form_assoc {
        rv.set_null();
        return;
    }
    let form = get_prop(scope, ctrl, "form")
        .filter(|v| v.is_object() && !v.is_null())
        .unwrap_or_else(|| v8::null(scope).into());
    rv.set(form);
}

pub(super) fn parse_leading_signed_int(s: &str) -> Option<i64> {
    let trimmed = s.trim_start_matches(['\t', '\n', '\x0c', '\r', ' ']);
    let mut chars = trimmed.chars().peekable();
    let mut neg = false;
    if let Some(&c) = chars.peek() {
        if c == '+' {
            chars.next();
        } else if c == '-' {
            neg = true;
            chars.next();
        }
    }
    let mut digits = String::new();
    while let Some(&c) = chars.peek() {
        if c.is_ascii_digit() {
            digits.push(c);
            chars.next();
        } else {
            break;
        }
    }
    if digits.is_empty() {
        return None;
    }
    let val = digits.parse::<i64>().ok()?;
    Some(if neg { -val } else { val })
}

pub(super) fn parse_leading_pos_int(s: &str) -> Option<i64> {
    let trimmed = s.trim_start_matches(['\t', '\n', '\x0c', '\r', ' ']);
    let mut chars = trimmed.chars().peekable();
    if let Some(&'+') = chars.peek() {
        chars.next();
    }
    let mut digits = String::new();
    while let Some(&c) = chars.peek() {
        if c.is_ascii_digit() {
            digits.push(c);
            chars.next();
        } else {
            break;
        }
    }
    if digits.is_empty() {
        return None;
    }
    digits.parse::<i64>().ok()
}

fn decimal_places(s: &str) -> usize {
    let trimmed = s.trim_matches(['\t', '\n', '\x0c', '\r', ' ']);
    let base = trimmed.split(['e', 'E']).next().unwrap_or(trimmed);
    let exp: i32 = trimmed
        .split(['e', 'E'])
        .nth(1)
        .and_then(|e| e.parse::<i32>().ok())
        .unwrap_or(0);
    let frac = base
        .split_once('.')
        .map(|(_, f)| f.trim_end_matches('0').len() as i32)
        .unwrap_or(0);
    (frac - exp).clamp(0, 12) as usize
}

fn strip_time_trailing_zeros(s: &str) -> String {
    let Some((prefix, frac)) = s.split_once('.') else {
        return s.to_string();
    };
    let clean = frac.trim_end_matches('0');
    if clean.is_empty() {
        if prefix.len() == 8 && prefix.ends_with(":00") {
            prefix[..5].to_string()
        } else {
            prefix.to_string()
        }
    } else {
        format!("{prefix}.{clean}")
    }
}

pub(super) fn step_by(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    n: i64,
    is_down: bool,
) {
    let t = input_type(scope, el);
    let sk = v8_str(scope, "step");
    let step_attr = call_method(scope, el, "getAttribute", &[sk.into()])
        .filter(|v| !v.is_null() && !v.is_undefined())
        .map(|v| v.to_rust_string_lossy(scope));
    let scale = get_prop(scope, global, "_INPUT_STEP_SCALE")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|m| get_prop(scope, m, &t))
        .and_then(|v| v.number_value(scope))
        .filter(|x| !x.is_nan() && *x != 0.0);
    if scale.is_none()
        || step_attr
            .as_deref()
            .map(|s| {
                s.trim_matches(['\t', '\n', '\x0c', '\r', ' '])
                    .eq_ignore_ascii_case("any")
            })
            .unwrap_or(false)
    {
        let mname = if is_down { "stepDown" } else { "stepUp" };
        throw_dom_exception(
            scope,
            &format!("Failed to execute '{mname}' on 'HTMLInputElement': This form element does not have allowed value steps."),
            "InvalidStateError",
        );
        return;
    }
    let scale = scale.unwrap();
    let mut step_n = get_prop(scope, global, "_INPUT_STEP_DEFAULT")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|m| get_prop(scope, m, &t))
        .and_then(|v| v.number_value(scope))
        .unwrap_or(1.0);
    let mut step_prec = 0usize;
    if let Some(ref sa) = step_attr {
        let trimmed = sa.trim_matches(['\t', '\n', '\x0c', '\r', ' ']);
        if let Some(s) = parse_html_float(trimmed) {
            if s.is_finite() && s > 0.0 {
                step_n = s;
                step_prec = decimal_places(trimmed);
            }
        }
    }
    let allowed = step_n * scale;
    let ts = v8_str(scope, &t);
    let mink = v8_str(scope, "min");
    let maxk = v8_str(scope, "max");
    let valk = v8_str(scope, "value");
    let min_attr = call_method(scope, el, "getAttribute", &[mink.into()])
        .unwrap_or_else(|| v8::null(scope).into());
    let max_attr = call_method(scope, el, "getAttribute", &[maxk.into()])
        .unwrap_or_else(|| v8::null(scope).into());
    let def_val_attr = call_method(scope, el, "getAttribute", &[valk.into()])
        .unwrap_or_else(|| v8::null(scope).into());
    let min_n = call_global(scope, global, "_inputParseNumber", &[ts.into(), min_attr])
        .and_then(|v| v.number_value(scope))
        .unwrap_or(f64::NAN);
    let max_n = call_global(scope, global, "_inputParseNumber", &[ts.into(), max_attr])
        .and_then(|v| v.number_value(scope))
        .unwrap_or(f64::NAN);
    let def_val_n = call_global(
        scope,
        global,
        "_inputParseNumber",
        &[ts.into(), def_val_attr],
    )
    .and_then(|v| v.number_value(scope))
    .unwrap_or(f64::NAN);

    // HTML §4.10.5.3.8 step base: min -> default value attr -> type default (-259200000 for week, 0 otherwise).
    let default_base = if t == "week" { -259_200_000.0 } else { 0.0 };
    let step_base = if min_n.is_finite() {
        min_n
    } else if def_val_n.is_finite() {
        def_val_n
    } else {
        default_base
    };

    let val_before = get_prop(scope, el, "valueAsNumber")
        .and_then(|v| v.number_value(scope))
        .filter(|x| x.is_finite());

    let (type_min, type_max) = match t.as_str() {
        "range" => (0.0, 100.0),
        "time" => (0.0, 86_399_999.0),
        "date" | "week" | "datetime-local" => (-62_135_596_800_000.0, 8_640_000_000_000_000.0),
        "month" => (-23_628.0, 3_285_480.0),
        _ => (f64::NAN, f64::NAN),
    };
    let eff_min = match (min_n.is_finite(), type_min.is_finite()) {
        (true, true) => min_n.max(type_min),
        (true, false) => min_n,
        (false, true) => type_min,
        (false, false) => f64::NAN,
    };
    let eff_max = match (max_n.is_finite(), type_max.is_finite()) {
        (true, true) => max_n.min(type_max),
        (true, false) => max_n,
        (false, true) => type_max,
        (false, false) => f64::NAN,
    };

    let Some(mut val) =
        step_input_calc(val_before, step_base, allowed, eff_min, eff_max, n, is_down)
    else {
        return;
    };
    // Avoid IEEE-754 decimal drift like `0.1 + 0.2 = 0.30000000000000004` on number/range.
    if (t == "number" || t == "range") && val.is_finite() {
        let base_prec = if min_n.is_finite() && min_attr.is_string() {
            decimal_places(&min_attr.to_rust_string_lossy(scope))
        } else if def_val_n.is_finite() && def_val_attr.is_string() {
            decimal_places(&def_val_attr.to_rust_string_lossy(scope))
        } else {
            0
        };
        let prec = step_prec.max(base_prec);
        if prec > 0 {
            let pow = 10f64.powi(prec as i32);
            let rounded = (val * pow).round() / pow;
            if (rounded - val).abs() <= 1e-12 * val.abs().max(1.0) {
                val = rounded;
            }
        }
        if val == 0.0 {
            val = 0.0;
        }
    }
    let vv = v8::Number::new(scope, val);
    if let Some(fmt) = call_global(scope, global, "_inputFormatNumber", &[ts.into(), vv.into()]) {
        let out_v = if t == "datetime-local" && fmt.is_string() {
            let clean = normalize_datetime_local_frac(&fmt.to_rust_string_lossy(scope));
            v8_str(scope, &clean).into()
        } else if t == "time" && fmt.is_string() {
            let clean = strip_time_trailing_zeros(&fmt.to_rust_string_lossy(scope));
            v8_str(scope, &clean).into()
        } else {
            fmt
        };
        set_prop(scope, el, "value", out_v);
    }
}

pub(crate) fn compute_ctrl_labels<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
) -> Vec<Local<'s, v8::Value>> {
    let labelable = get_prop(scope, global, "_LABELABLE");
    let is_lab = get_prop(scope, this, "matches")
        .map(|v| v.is_function())
        .unwrap_or(false)
        && labelable
            .and_then(|l| call_method(scope, this, "matches", &[l]))
            .map(|v| v.boolean_value(scope))
            .unwrap_or(false);
    if !is_lab {
        return Vec::new();
    }
    let mut out: Vec<Local<v8::Value>> = Vec::new();
    let doc = get_prop(scope, this, "ownerDocument")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .or_else(|| {
            get_prop(scope, global, "document").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        });
    if let Some(d) = doc {
        if get_prop(scope, d, "querySelectorAll")
            .map(|v| v.is_function())
            .unwrap_or(false)
        {
            let lk = v8_str(scope, "label");
            if let Some(all) = call_method(scope, d, "querySelectorAll", &[lk.into()])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let len = get_prop(scope, all, "length")
                    .and_then(|v| v.uint32_value(scope))
                    .unwrap_or(0);
                for i in 0..len {
                    if let Some(lbl) = all
                        .get_index(scope, i)
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        if let Some(ctrl) =
                            call_global(scope, global, "_labeledControl", &[lbl.into()])
                        {
                            if ctrl.strict_equals(this.into()) {
                                out.push(lbl.into());
                            }
                        }
                    }
                }
            }
        }
    }
    let mut cur =
        get_prop(scope, this, "parentElement").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    for _ in 0..4096 {
        let Some(p) = cur else {
            break;
        };
        let tag = get_prop(scope, p, "tagName")
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        if tag == "LABEL" {
            if let Some(ctrl) = call_global(scope, global, "_labeledControl", &[p.into()]) {
                if ctrl.strict_equals(this.into()) && !out.iter().any(|x| x.strict_equals(p.into()))
                {
                    out.push(p.into());
                }
            }
        }
        cur =
            get_prop(scope, p, "parentElement").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    }
    out
}

pub(super) unsafe extern "C" fn cb_ctrl_labels(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let labelable = get_prop(scope, global, "_LABELABLE");
    let is_lab = get_prop(scope, this, "matches")
        .map(|v| v.is_function())
        .unwrap_or(false)
        && labelable
            .and_then(|l| call_method(scope, this, "matches", &[l]))
            .map(|v| v.boolean_value(scope))
            .unwrap_or(false);
    if !is_lab {
        rv.set_null();
        return;
    }
    if let Some(nl) = super::live_collections::get_or_create_ctrl_labels(scope, global, this) {
        rv.set(nl);
    }
}

// 0=get maxLength, 1=set maxLength, 2=get minLength, 3=set minLength
pub(super) unsafe extern "C" fn cb_ctrl_len_acc(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let op = args.data().int32_value(scope).unwrap_or(-1);
    let (attr, prop) = if op <= 1 {
        ("maxlength", "maxLength")
    } else {
        ("minlength", "minLength")
    };
    if op == 0 || op == 2 {
        let ak = v8_str(scope, attr);
        if let Some(v) = call_method(scope, this, "getAttribute", &[ak.into()]) {
            if !v.is_null() && !v.is_undefined() {
                let s = v.to_rust_string_lossy(scope);
                if let Some(p) = parse_leading_signed_int(&s) {
                    if (0..=2_147_483_647).contains(&p) {
                        rv.set(v8::Integer::new(scope, p as i32).into());
                        return;
                    }
                }
            }
        }
        rv.set(v8::Integer::new(scope, -1).into());
    } else {
        let cname = get_prop(scope, this, "constructor")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|c| get_prop(scope, c, "name"))
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let prefix = format!("Failed to set the '{prop}' property on '{cname}'");
        let Some(n) = super::convert::long(scope, args.get(0), &prefix) else {
            return;
        };
        if n < 0 {
            let msg = format!("{prefix}: The value provided ({n}) is not positive or 0.");
            throw_dom_exception(scope, &msg, "IndexSizeError");
            return;
        }
        let ak = v8_str(scope, attr);
        let ns = v8_str(scope, &n.to_string());
        let _ = call_method(scope, this, "setAttribute", &[ak.into(), ns.into()]);
    }
}
