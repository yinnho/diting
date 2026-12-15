//! Native WebIDL HTML Form Controls DOM API family (Phase D1n-2).
//! Replaces `crates/diting_js/js/html_controls.js` (together with `html_controls_sel_d1n.rs`).

use super::blob_form_d1e::{call_global, get_prop, set_prop, v8_str};
use super::convert::{throw_dom_exception, throw_type_error};
use super::dom_shims_d1c::install_hidden_val;
use super::finalize_window::{make_native_fn, RawCb};
use super::html_controls_sel_d1n::{cb_option_factory, cb_select_opt_acc, cb_text_sel_acc};
use super::value_families::{call_method, is_instance_of_global};
use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, PropertyAttribute, ReturnValue};

pub(crate) fn html_controls_d1n_external_refs() -> [RawCb; 8] {
    [
        cb_ctrl_form,
        cb_ctrl_labels,
        cb_ctrl_len_acc,
        cb_input_acc,
        cb_input_step,
        cb_select_px_get,
        cb_select_px_set,
        cb_mark_user_edit,
    ]
}

use super::v8_util::parse_array_index as parse_select_idx;

unsafe extern "C" fn cb_select_px_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Ok(target) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let prop = args.get(1);
    let receiver = args.get(2);
    if prop.is_string() {
        let ks = prop.to_rust_string_lossy(scope);
        if let Some(idx) = parse_select_idx(&ks) {
            if let Some(opts) = get_prop(scope, target, "options")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if let Some(v) = opts.get_index(scope, idx) {
                    rv.set(v);
                    return;
                }
            }
            rv.set_undefined();
            return;
        }
    }
    let global = scope.get_current_context().global(scope);
    if let Some(refl) =
        get_prop(scope, global, "Reflect").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(v) = call_method(scope, refl, "get", &[target.into(), prop, receiver]) {
            rv.set(v);
        }
    }
}

unsafe extern "C" fn cb_select_px_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Ok(target) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let prop = args.get(1);
    let val = args.get(2);
    let receiver = args.get(3);
    if prop.is_string() {
        let ks = prop.to_rust_string_lossy(scope);
        if parse_select_idx(&ks).is_some() {
            if let Some(opts) = get_prop(scope, target, "options")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let ok = opts.set(scope, prop, val).unwrap_or(false);
                rv.set_bool(ok);
                return;
            }
        }
    }
    let global = scope.get_current_context().global(scope);
    if let Some(refl) =
        get_prop(scope, global, "Reflect").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(v) = call_method(scope, refl, "set", &[target.into(), prop, val, receiver]) {
            rv.set(v);
        }
    }
}

fn input_type(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> String {
    let ln = get_prop(scope, el, "localName")
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if ln != "input" {
        return String::new();
    }
    let tk = v8_str(scope, "type");
    call_method(scope, el, "getAttribute", &[tk.into()])
        .filter(|v| v.boolean_value(scope))
        .map(|v| v.to_rust_string_lossy(scope).to_ascii_lowercase())
        .unwrap_or_else(|| "text".to_string())
}

fn bump_mutation_epoch(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let cur = get_prop(scope, global, "_ditingMutationEpoch")
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    let next = v8::Number::new(scope, cur + 1.0);
    set_prop(scope, global, "_ditingMutationEpoch", next.into());
}

pub(super) fn ops_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    get_prop(scope, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

fn is_valid_input_type(raw: &str) -> bool {
    matches!(
        raw,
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
    )
}

fn is_date_value_type(t: &str) -> bool {
    matches!(t, "date" | "month" | "week" | "time" | "datetime-local")
}

fn parse_leading_signed_int(s: &str) -> Option<i64> {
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

fn parse_leading_pos_int(s: &str) -> Option<i64> {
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

fn step_by(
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
            .map(|s| s.trim().eq_ignore_ascii_case("any"))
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
    if let Some(sa) = step_attr {
        if let Ok(s) = sa.trim().parse::<f64>() {
            if s.is_finite() && s > 0.0 {
                step_n = s;
            }
        }
    }
    let allowed = step_n * scale;
    let ts = v8_str(scope, &t);
    let mink = v8_str(scope, "min");
    let maxk = v8_str(scope, "max");
    let min_attr = call_method(scope, el, "getAttribute", &[mink.into()])
        .unwrap_or_else(|| v8::null(scope).into());
    let max_attr = call_method(scope, el, "getAttribute", &[maxk.into()])
        .unwrap_or_else(|| v8::null(scope).into());
    let min_n = call_global(scope, global, "_inputParseNumber", &[ts.into(), min_attr])
        .and_then(|v| v.number_value(scope))
        .unwrap_or(f64::NAN);
    let max_n = call_global(scope, global, "_inputParseNumber", &[ts.into(), max_attr])
        .and_then(|v| v.number_value(scope))
        .unwrap_or(f64::NAN);
    let step_base = if min_n.is_nan() { 0.0 } else { min_n };
    let val_before = get_prop(scope, el, "valueAsNumber")
        .and_then(|v| v.number_value(scope))
        .filter(|x| x.is_finite());
    let eff_min = if t == "range" && min_n.is_nan() {
        0.0
    } else {
        min_n
    };
    let eff_max = if t == "range" && max_n.is_nan() {
        100.0
    } else {
        max_n
    };
    let Some(val) = step_input_calc(val_before, step_base, allowed, eff_min, eff_max, n, is_down)
    else {
        return;
    };
    let vv = v8::Number::new(scope, val);
    if let Some(fmt) = call_global(scope, global, "_inputFormatNumber", &[ts.into(), vv.into()]) {
        set_prop(scope, el, "value", fmt);
    }
}

use super::html_input_sanitize_d1n::{
    clear_cached_file_list, clear_user_edit, get_or_build_file_list, mark_user_edit,
    resolve_control_form_owner, sanitize_input_value_mode, set_input_files_value, step_input_calc,
};

unsafe extern "C" fn cb_ctrl_form(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    rv.set(resolve_control_form_owner(scope, global, args.this()));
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

unsafe extern "C" fn cb_ctrl_labels(info: *const FunctionCallbackInfo) {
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
unsafe extern "C" fn cb_ctrl_len_acc(info: *const FunctionCallbackInfo) {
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

// HTMLInputElement accessors:
// 0=get type, 1=set type, 2=get value, 3=set value, 4=get files, 5=set files,
// 6=get valueAsNumber, 7=set valueAsNumber, 8=get valueAsDate, 9=set valueAsDate,
// 10=get checked, 11=set checked, 12=get indeterminate, 13=set indeterminate,
// 14=get size, 15=set size, 16=get textarea.value, 17=set textarea.value
unsafe extern "C" fn cb_input_acc(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let op = args.data().int32_value(scope).unwrap_or(-1);

    match op {
        0 => {
            let tk = v8_str(scope, "type");
            let raw = call_method(scope, this, "getAttribute", &[tk.into()])
                .filter(|v| v.boolean_value(scope))
                .map(|v| v.to_rust_string_lossy(scope).to_ascii_lowercase())
                .unwrap_or_else(|| "text".to_string());
            let out = if is_valid_input_type(&raw) {
                raw
            } else {
                "text".to_string()
            };
            rv.set(v8_str(scope, &out).into());
        }
        1 => {
            let tk = v8_str(scope, "type");
            let _ = call_method(scope, this, "setAttribute", &[tk.into(), args.get(0)]);
        }
        2 => {
            // HTMLInputElement get value
            let itype = input_type(scope, this);
            let nid = get_prop(scope, this, "_nid").unwrap_or_else(|| v8::undefined(scope).into());
            if itype == "file" {
                if let Some(fi) = get_prop(scope, global, "_fileInputs")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    if let Some(fs) = fi
                        .get(scope, nid)
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        let len = get_prop(scope, fs, "length")
                            .and_then(|v| v.uint32_value(scope))
                            .unwrap_or(0);
                        if len > 0 {
                            if let Some(f0) = fs
                                .get_index(scope, 0)
                                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                            {
                                let nm = get_prop(scope, f0, "name")
                                    .map(|v| v.to_rust_string_lossy(scope))
                                    .unwrap_or_default();
                                rv.set(v8_str(scope, &format!("C:\\fakepath\\{nm}")).into());
                                return;
                            }
                        }
                    }
                }
                rv.set(v8_str(scope, "").into());
                return;
            }
            let vk = v8_str(scope, "value");
            let attr = call_method(scope, this, "getAttribute", &[vk.into()])
                .unwrap_or_else(|| v8::null(scope).into());
            if matches!(
                itype.as_str(),
                "hidden" | "submit" | "image" | "reset" | "button"
            ) {
                if !attr.is_null() {
                    rv.set(attr);
                } else {
                    rv.set(v8_str(scope, "").into());
                }
                return;
            }
            if itype == "checkbox" || itype == "radio" {
                if !attr.is_null() {
                    rv.set(attr);
                } else {
                    rv.set(v8_str(scope, "on").into());
                }
                return;
            }
            if let Some(ops) = ops_obj(scope, global) {
                if let Some(live) = call_method(scope, ops, "op_get_live_value", &[nid]) {
                    if !live.is_null() {
                        let live_s = live.to_rust_string_lossy(scope);
                        let clean = sanitize_input_value_mode(scope, global, this, &itype, &live_s);
                        rv.set(v8_str(scope, &clean).into());
                        return;
                    }
                }
            }
            let raw_attr = if !attr.is_null() && !attr.is_undefined() {
                attr.to_rust_string_lossy(scope)
            } else {
                String::new()
            };
            let clean = sanitize_input_value_mode(scope, global, this, &itype, &raw_attr);
            rv.set(v8_str(scope, &clean).into());
        }
        3 => {
            // HTMLInputElement set value ([LegacyNullToEmptyString])
            let v = args.get(0);
            let raw_s = if v.is_null() {
                String::new()
            } else {
                match v.to_string(scope) {
                    Some(s) => s.to_rust_string_lossy(scope),
                    None => return,
                }
            };
            let itype = input_type(scope, this);
            let nid = get_prop(scope, this, "_nid").unwrap_or_else(|| v8::undefined(scope).into());
            if itype == "file" {
                if raw_s.is_empty() {
                    if let Some(fi) = get_prop(scope, global, "_fileInputs")
                        .and_then(|x| Local::<v8::Object>::try_from(x).ok())
                    {
                        let _ = fi.delete(scope, nid);
                    }
                    clear_cached_file_list(scope, global, this);
                } else {
                    throw_dom_exception(
                        scope,
                        "Failed to set the 'value' property on 'HTMLInputElement': This input element accepts a filename, which may only be programmatically set to the empty string.",
                        "InvalidStateError",
                    );
                }
                return;
            }
            clear_user_edit(scope, global, this);
            if matches!(
                itype.as_str(),
                "hidden" | "submit" | "image" | "reset" | "button" | "checkbox" | "radio"
            ) {
                let vk = v8_str(scope, "value");
                let sv = v8_str(scope, &raw_s);
                let _ = call_method(scope, this, "setAttribute", &[vk.into(), sv.into()]);
                return;
            }
            if is_date_value_type(&itype) {
                let raw_js = v8_str(scope, &raw_s);
                let clean_s = sanitize_input_value_mode(scope, global, this, &itype, &raw_s);
                let clean = v8_str(scope, &clean_s);
                if let Some(dd) = get_prop(scope, global, "_ns_dateDraft")
                    .and_then(|x| Local::<v8::Object>::try_from(x).ok())
                {
                    if clean_s.is_empty() {
                        let _ = call_method(scope, dd, "set", &[this.into(), raw_js.into()]);
                    } else {
                        let _ = call_method(scope, dd, "delete", &[this.into()]);
                    }
                }
                bump_mutation_epoch(scope, global);
                if let Some(ops) = ops_obj(scope, global) {
                    let _ = call_method(scope, ops, "op_set_live_value", &[nid, clean.into()]);
                }
                let raw_len = raw_s.encode_utf16().count() as u32;
                let lv = v8::Integer::new_from_unsigned(scope, raw_len);
                if let Some(ss) = get_prop(scope, global, "_ns_selectionStart")
                    .and_then(|x| Local::<v8::Object>::try_from(x).ok())
                {
                    let _ = call_method(scope, ss, "set", &[this.into(), lv.into()]);
                }
                if let Some(se) = get_prop(scope, global, "_ns_selectionEnd")
                    .and_then(|x| Local::<v8::Object>::try_from(x).ok())
                {
                    let _ = call_method(scope, se, "set", &[this.into(), lv.into()]);
                }
                let _ = call_global(scope, global, "_ns_mirrorSelection", &[this.into()]);
                return;
            }
            let prev_val = ops_obj(scope, global)
                .and_then(|ops| call_method(scope, ops, "op_get_live_value", &[nid]))
                .filter(|x| !x.is_null())
                .map(|x| {
                    let s = x.to_rust_string_lossy(scope);
                    sanitize_input_value_mode(scope, global, this, &itype, &s)
                })
                .unwrap_or_else(|| {
                    let vk = v8_str(scope, "value");
                    let raw_attr = call_method(scope, this, "getAttribute", &[vk.into()])
                        .filter(|x| !x.is_null() && !x.is_undefined())
                        .map(|x| x.to_rust_string_lossy(scope))
                        .unwrap_or_default();
                    sanitize_input_value_mode(scope, global, this, &itype, &raw_attr)
                });
            let shown = sanitize_input_value_mode(scope, global, this, &itype, &raw_s);
            bump_mutation_epoch(scope, global);
            let shown_js = v8_str(scope, &shown);
            if let Some(ops) = ops_obj(scope, global) {
                let _ = call_method(scope, ops, "op_set_live_value", &[nid, shown_js.into()]);
            }
            let is_te = call_global(scope, global, "_ns_isTextEntry", &[this.into()])
                .map(|x| x.boolean_value(scope))
                .unwrap_or(false);
            if is_te && shown != prev_val {
                let len = shown.encode_utf16().count() as u32;
                let lv = v8::Integer::new_from_unsigned(scope, len);
                if let Some(ss) = get_prop(scope, global, "_ns_selectionStart")
                    .and_then(|x| Local::<v8::Object>::try_from(x).ok())
                {
                    let _ = call_method(scope, ss, "set", &[this.into(), lv.into()]);
                }
                if let Some(se) = get_prop(scope, global, "_ns_selectionEnd")
                    .and_then(|x| Local::<v8::Object>::try_from(x).ok())
                {
                    let _ = call_method(scope, se, "set", &[this.into(), lv.into()]);
                }
                if let Some(sd) = get_prop(scope, global, "_ns_selectionDir")
                    .and_then(|x| Local::<v8::Object>::try_from(x).ok())
                {
                    let none = v8_str(scope, "none");
                    let _ = call_method(scope, sd, "set", &[this.into(), none.into()]);
                }
                let _ = call_global(scope, global, "_ns_mirrorSelection", &[this.into()]);
            }
        }
        4 => {
            if input_type(scope, this) != "file" {
                rv.set(v8::null(scope).into());
                return;
            }
            let nid = get_prop(scope, this, "_nid").unwrap_or_else(|| v8::undefined(scope).into());
            if let Some(fl) = get_or_build_file_list(scope, global, this, nid) {
                rv.set(fl);
            }
        }
        5 => {
            let v = args.get(0);
            if input_type(scope, this) != "file" {
                if !v.is_null() && !v.is_undefined() {
                    throw_type_error(
                        scope,
                        "Failed to set the 'files' property on 'HTMLInputElement': Failed to convert value to 'FileList'.",
                    );
                }
                return;
            }
            let nid = get_prop(scope, this, "_nid").unwrap_or_else(|| v8::undefined(scope).into());
            let is_fl = is_instance_of_global(scope, global, v, "FileList");
            let file_is_fn = get_prop(scope, global, "File").is_some_and(|x| x.is_function());
            let is_file = file_is_fn && is_instance_of_global(scope, global, v, "File");
            set_input_files_value(scope, global, this, nid, v, is_fl, is_file);
        }
        6 => {
            // get valueAsNumber
            let t = input_type(scope, this);
            let ok = get_prop(scope, global, "_INPUT_NUM_TYPES")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|m| get_prop(scope, m, &t))
                .map(|v| v.boolean_value(scope))
                .unwrap_or(false);
            if !ok {
                rv.set(v8::Number::new(scope, f64::NAN).into());
                return;
            }
            let ts = v8_str(scope, &t);
            let val_v = get_prop(scope, this, "value").unwrap_or_else(|| v8_str(scope, "").into());
            if t == "range" {
                let mink = v8_str(scope, "min");
                let maxk = v8_str(scope, "max");
                let min_a = call_method(scope, this, "getAttribute", &[mink.into()])
                    .unwrap_or_else(|| v8::null(scope).into());
                let max_a = call_method(scope, this, "getAttribute", &[maxk.into()])
                    .unwrap_or_else(|| v8::null(scope).into());
                let mut min_n =
                    call_global(scope, global, "_inputParseNumber", &[ts.into(), min_a])
                        .and_then(|v| v.number_value(scope))
                        .unwrap_or(f64::NAN);
                if min_n.is_nan() {
                    min_n = 0.0;
                }
                let mut max_n =
                    call_global(scope, global, "_inputParseNumber", &[ts.into(), max_a])
                        .and_then(|v| v.number_value(scope))
                        .unwrap_or(f64::NAN);
                if max_n.is_nan() {
                    max_n = 100.0;
                }
                if max_n < min_n {
                    max_n = min_n;
                }
                let v = call_global(scope, global, "_inputParseNumber", &[ts.into(), val_v])
                    .and_then(|v| v.number_value(scope))
                    .unwrap_or(f64::NAN);
                let mut n = if v.is_nan() {
                    min_n + (max_n - min_n) / 2.0
                } else {
                    v
                };
                if n < min_n {
                    n = min_n;
                }
                if n > max_n {
                    n = max_n;
                }
                rv.set(v8::Number::new(scope, n).into());
                return;
            }
            if let Some(res) = call_global(scope, global, "_inputParseNumber", &[ts.into(), val_v])
            {
                rv.set(res);
            }
        }
        7 => {
            // set valueAsNumber
            let Some(n) = super::convert::unrestricted_double(
                scope,
                args.get(0),
                "Failed to set the 'valueAsNumber' property on 'HTMLInputElement'",
            ) else {
                return;
            };
            let t = input_type(scope, this);
            let ok = get_prop(scope, global, "_INPUT_NUM_TYPES")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|m| get_prop(scope, m, &t))
                .map(|v| v.boolean_value(scope))
                .unwrap_or(false);
            if !ok {
                throw_dom_exception(
                    scope,
                    "Failed to set the 'valueAsNumber' property on 'HTMLInputElement': This input element does not support Number values.",
                    "InvalidStateError",
                );
                return;
            }
            if n.is_nan() {
                let empty = v8_str(scope, "");
                set_prop(scope, this, "value", empty.into());
                return;
            }
            if !n.is_finite() {
                throw_type_error(
                    scope,
                    "Failed to set the 'valueAsNumber' property on 'HTMLInputElement': The value provided is infinite.",
                );
                return;
            }
            let ts = v8_str(scope, &t);
            let nv = v8::Number::new(scope, n);
            if let Some(fmt) =
                call_global(scope, global, "_inputFormatNumber", &[ts.into(), nv.into()])
            {
                set_prop(scope, this, "value", fmt);
            }
        }
        8 => {
            // get valueAsDate
            let t = input_type(scope, this);
            let ok = get_prop(scope, global, "_INPUT_DATE_TYPES")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|m| get_prop(scope, m, &t))
                .map(|v| v.boolean_value(scope))
                .unwrap_or(false);
            if !ok {
                rv.set(v8::null(scope).into());
                return;
            }
            let ts = v8_str(scope, &t);
            let val_v = get_prop(scope, this, "value").unwrap_or_else(|| v8_str(scope, "").into());
            let n = call_global(scope, global, "_inputParseNumber", &[ts.into(), val_v])
                .and_then(|v| v.number_value(scope))
                .unwrap_or(f64::NAN);
            if n.is_nan() {
                rv.set(v8::null(scope).into());
                return;
            }
            let Some(date_ctor) = get_prop(scope, global, "Date")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            else {
                return;
            };
            if t == "month" {
                let y = 1970.0 + (n / 12.0).floor();
                let mo = ((n % 12.0) + 12.0) % 12.0;
                let yv = v8::Number::new(scope, y);
                let mv = v8::Number::new(scope, mo);
                let dv = v8::Integer::new(scope, 1);
                if let Some(utc) = call_method(
                    scope,
                    date_ctor.into(),
                    "UTC",
                    &[yv.into(), mv.into(), dv.into()],
                ) {
                    if let Some(d) = date_ctor.new_instance(scope, &[utc]) {
                        rv.set(d.into());
                    }
                }
                return;
            }
            let nv = v8::Number::new(scope, n);
            if let Some(d) = date_ctor.new_instance(scope, &[nv.into()]) {
                rv.set(d.into());
            }
        }
        9 => {
            // set valueAsDate
            let d = args.get(0);
            if !d.is_null() && !d.is_undefined() && !is_instance_of_global(scope, global, d, "Date")
            {
                throw_type_error(
                    scope,
                    "Failed to set the 'valueAsDate' property on 'HTMLInputElement': Failed to convert value to 'object'.",
                );
                return;
            }
            let t = input_type(scope, this);
            let ok = get_prop(scope, global, "_INPUT_DATE_TYPES")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|m| get_prop(scope, m, &t))
                .map(|v| v.boolean_value(scope))
                .unwrap_or(false);
            if !ok {
                throw_dom_exception(
                    scope,
                    "Failed to set the 'valueAsDate' property on 'HTMLInputElement': This input element does not support Date values.",
                    "InvalidStateError",
                );
                return;
            }
            if d.is_null() || d.is_undefined() {
                let empty = v8_str(scope, "");
                set_prop(scope, this, "value", empty.into());
                return;
            }
            let Ok(dobj) = Local::<v8::Object>::try_from(d) else {
                return;
            };
            let ms = call_method(scope, dobj, "getTime", &[])
                .and_then(|v| v.number_value(scope))
                .unwrap_or(f64::NAN);
            if ms.is_nan() {
                let empty = v8_str(scope, "");
                set_prop(scope, this, "value", empty.into());
                return;
            }
            let ts = v8_str(scope, &t);
            let num_val = if t == "month" {
                let y = call_method(scope, dobj, "getUTCFullYear", &[])
                    .and_then(|v| v.number_value(scope))
                    .unwrap_or(1970.0);
                let mo = call_method(scope, dobj, "getUTCMonth", &[])
                    .and_then(|v| v.number_value(scope))
                    .unwrap_or(0.0);
                (y - 1970.0) * 12.0 + mo
            } else {
                ms
            };
            let nv = v8::Number::new(scope, num_val);
            if let Some(fmt) =
                call_global(scope, global, "_inputFormatNumber", &[ts.into(), nv.into()])
            {
                set_prop(scope, this, "value", fmt);
            }
        }
        10 => {
            let nid = get_prop(scope, this, "_nid").unwrap_or_else(|| v8::undefined(scope).into());
            if let Some(ops) = ops_obj(scope, global) {
                let c = call_method(scope, ops, "op_get_live_checked", &[nid])
                    .and_then(|v| v.int32_value(scope))
                    .unwrap_or(-1);
                if c >= 0 {
                    rv.set(v8::Boolean::new(scope, c == 1).into());
                    return;
                }
            }
            let ck = v8_str(scope, "checked");
            let has = call_method(scope, this, "hasAttribute", &[ck.into()])
                .map(|v| v.boolean_value(scope))
                .unwrap_or(false);
            rv.set(v8::Boolean::new(scope, has).into());
        }
        11 => {
            let nid = get_prop(scope, this, "_nid").unwrap_or_else(|| v8::undefined(scope).into());
            bump_mutation_epoch(scope, global);
            let checked = args.get(0).boolean_value(scope);
            let bv = v8::Boolean::new(scope, checked);
            if let Some(ops) = ops_obj(scope, global) {
                let _ = call_method(scope, ops, "op_set_live_checked", &[nid, bv.into()]);
                if checked {
                    let tk = v8_str(scope, "type");
                    let is_radio = call_method(scope, this, "getAttribute", &[tk.into()])
                        .is_some_and(|v| {
                            !v.is_null_or_undefined()
                                && v.to_rust_string_lossy(scope).eq_ignore_ascii_case("radio")
                        });
                    if is_radio {
                        let fl = v8::Boolean::new(scope, false);
                        for m in super::form_validation_d1k::radio_group_members(scope, this) {
                            if !m.strict_equals(this.into()) {
                                if let Some(mnid) = get_prop(scope, m, "_nid") {
                                    let _ = call_method(
                                        scope,
                                        ops,
                                        "op_set_live_checked",
                                        &[mnid, fl.into()],
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
        12 => {
            let nid = get_prop(scope, this, "_nid").unwrap_or_else(|| v8::undefined(scope).into());
            if let Some(ops) = ops_obj(scope, global) {
                if let Some(v) = call_method(scope, ops, "op_get_live_indeterminate", &[nid]) {
                    rv.set(v);
                }
            }
        }
        13 => {
            let nid = get_prop(scope, this, "_nid").unwrap_or_else(|| v8::undefined(scope).into());
            bump_mutation_epoch(scope, global);
            let bv = v8::Boolean::new(scope, args.get(0).boolean_value(scope));
            if let Some(ops) = ops_obj(scope, global) {
                let _ = call_method(scope, ops, "op_set_live_indeterminate", &[nid, bv.into()]);
            }
        }
        14 => {
            let sk = v8_str(scope, "size");
            if let Some(v) = call_method(scope, this, "getAttribute", &[sk.into()]) {
                if !v.is_null() && !v.is_undefined() {
                    let s = v.to_rust_string_lossy(scope);
                    if let Some(p) = parse_leading_pos_int(&s) {
                        if (1..=2_147_483_647).contains(&p) {
                            rv.set(v8::Integer::new(scope, p as i32).into());
                            return;
                        }
                    }
                }
            }
            rv.set(v8::Integer::new(scope, 20).into());
        }
        15 => {
            let n = args.get(0).uint32_value(scope).unwrap_or(0);
            if n == 0 {
                throw_dom_exception(
                    scope,
                    "Failed to set the 'size' property on 'HTMLInputElement': The value provided is 0, which is an invalid size.",
                    "IndexSizeError",
                );
                return;
            }
            let shown = if n > 2_147_483_647 { 20 } else { n };
            let sk = v8_str(scope, "size");
            let sv = v8_str(scope, &shown.to_string());
            let _ = call_method(scope, this, "setAttribute", &[sk.into(), sv.into()]);
        }
        16 => {
            // textarea get value (API value: normalizes CRLF and CR to LF)
            let nid = get_prop(scope, this, "_nid").unwrap_or_else(|| v8::undefined(scope).into());
            let raw = if let Some(live) = ops_obj(scope, global)
                .and_then(|ops| call_method(scope, ops, "op_get_live_value", &[nid]))
                .filter(|v| !v.is_null() && !v.is_undefined())
            {
                live.to_rust_string_lossy(scope)
            } else {
                get_prop(scope, this, "defaultValue")
                    .filter(|v| !v.is_null_or_undefined())
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default()
            };
            let norm = raw.replace("\r\n", "\n").replace('\r', "\n");
            rv.set(v8_str(scope, &norm).into());
        }
        17 => {
            // textarea set value
            let v = args.get(0);
            let shown = if v.is_null() {
                String::new()
            } else {
                let Some(s) = v.to_string(scope) else {
                    return;
                };
                s.to_rust_string_lossy(scope)
                    .replace("\r\n", "\n")
                    .replace('\r', "\n")
            };
            clear_user_edit(scope, global, this);
            let nid = get_prop(scope, this, "_nid").unwrap_or_else(|| v8::undefined(scope).into());
            let prev_val = ops_obj(scope, global)
                .and_then(|ops| call_method(scope, ops, "op_get_live_value", &[nid]))
                .filter(|x| !x.is_null() && !x.is_undefined())
                .map(|x| x.to_rust_string_lossy(scope))
                .unwrap_or_else(|| {
                    get_prop(scope, this, "defaultValue")
                        .filter(|x| !x.is_null_or_undefined())
                        .map(|x| x.to_rust_string_lossy(scope))
                        .unwrap_or_default()
                })
                .replace("\r\n", "\n")
                .replace('\r', "\n");
            bump_mutation_epoch(scope, global);
            let shown_js = v8_str(scope, &shown);
            if let Some(ops) = ops_obj(scope, global) {
                let _ = call_method(scope, ops, "op_set_live_value", &[nid, shown_js.into()]);
            }
            if shown != prev_val {
                let len = shown.encode_utf16().count() as u32;
                let lv = v8::Integer::new_from_unsigned(scope, len);
                if let Some(ss) = get_prop(scope, global, "_ns_selectionStart")
                    .and_then(|x| Local::<v8::Object>::try_from(x).ok())
                {
                    let _ = call_method(scope, ss, "set", &[this.into(), lv.into()]);
                }
                if let Some(se) = get_prop(scope, global, "_ns_selectionEnd")
                    .and_then(|x| Local::<v8::Object>::try_from(x).ok())
                {
                    let _ = call_method(scope, se, "set", &[this.into(), lv.into()]);
                }
                if let Some(sd) = get_prop(scope, global, "_ns_selectionDir")
                    .and_then(|x| Local::<v8::Object>::try_from(x).ok())
                {
                    let none = v8_str(scope, "none");
                    let _ = call_method(scope, sd, "set", &[this.into(), none.into()]);
                }
                let _ = call_global(scope, global, "_ns_mirrorSelection", &[this.into()]);
            }
        }
        _ => {}
    }
}

unsafe extern "C" fn cb_mark_user_edit(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(el) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let raw = args
        .get(1)
        .to_string(scope)
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let global = scope.get_current_context().global(scope);
    mark_user_edit(scope, global, el, &raw);
}

// 0=stepUp, 1=stepDown
unsafe extern "C" fn cb_input_step(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let is_down = args.data().int32_value(scope).unwrap_or(0) != 0;
    let n: i64 = if args.get(0).is_undefined() {
        1
    } else {
        let prefix = if is_down {
            "Failed to execute 'stepDown' on 'HTMLInputElement'"
        } else {
            "Failed to execute 'stepUp' on 'HTMLInputElement'"
        };
        let Some(v) = super::convert::long(scope, args.get(0), prefix) else {
            return;
        };
        i64::from(v)
    };
    step_by(scope, global, args.this(), n, is_down);
}

// Select / Option / Label / DataList accessors & methods:
// 0=select.options, 1=select.add, 2=get select.selectedIndex, 3=set select.selectedIndex,
// 4=select.selectedOptions, 5=get select.value, 6=set select.value,
// 7=get option.text, 8=set option.text, 9=get option.value, 10=set option.value,
// 11=get option.selected, 12=set option.selected,
// 13=get label.htmlFor, 14=set label.htmlFor, 15=get label.control,
// 16=get datalist.options

fn def_acc(
    scope: &mut v8::PinScope<'_, '_>,
    oc: Local<v8::Object>,
    proto: Local<v8::Object>,
    name: &str,
    get: Local<v8::Function>,
    set: Option<Local<v8::Function>>,
) {
    let desc = v8::Object::new(scope);
    let tr = v8::Boolean::new(scope, true);
    set_prop(scope, desc, "get", get.into());
    if let Some(s) = set {
        set_prop(scope, desc, "set", s.into());
    }
    set_prop(scope, desc, "enumerable", tr.into());
    set_prop(scope, desc, "configurable", tr.into());
    let k = v8_str(scope, name);
    let _ = call_method(
        scope,
        oc,
        "defineProperty",
        &[proto.into(), k.into(), desc.into()],
    );
}

fn mint_html_iface<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    name: &str,
    tag: &str,
) -> Option<(Local<'s, v8::Object>, Local<'s, v8::Object>)> {
    let ns = v8_str(scope, name);
    let tags = v8::Array::new(scope, 1);
    let ts = v8_str(scope, tag);
    tags.set_index(scope, 0, ts.into());
    let ctor = call_global(
        scope,
        global,
        "__diting_htmlInterface",
        &[ns.into(), tags.into()],
    )
    .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    set_prop(scope, global, name, ctor.into());
    let proto =
        get_prop(scope, ctor, "prototype").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    Some((ctor, proto))
}

pub fn install_html_controls(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(oc) =
        get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some((_c_in, p_in)) = mint_html_iface(scope, global, "HTMLInputElement", "input") else {
        return;
    };
    let Some((_c_sel, p_sel)) = mint_html_iface(scope, global, "HTMLSelectElement", "select")
    else {
        return;
    };
    let Some((_c_opt, p_opt)) = mint_html_iface(scope, global, "HTMLOptionElement", "option")
    else {
        return;
    };
    let Some((_c_ta, p_ta)) = mint_html_iface(scope, global, "HTMLTextAreaElement", "textarea")
    else {
        return;
    };
    let Some((_c_btn, p_btn)) = mint_html_iface(scope, global, "HTMLButtonElement", "button")
    else {
        return;
    };
    let Some((_c_lbl, p_lbl)) = mint_html_iface(scope, global, "HTMLLabelElement", "label") else {
        return;
    };
    let _ = mint_html_iface(scope, global, "HTMLOptGroupElement", "optgroup");
    let Some((_c_fs, p_fs)) = mint_html_iface(scope, global, "HTMLFieldSetElement", "fieldset")
    else {
        return;
    };
    let _ = mint_html_iface(scope, global, "HTMLLegendElement", "legend");
    let Some((_c_dl, p_dl)) = mint_html_iface(scope, global, "HTMLDataListElement", "datalist")
    else {
        return;
    };
    let Some((_c_pr, p_pr)) = mint_html_iface(scope, global, "HTMLProgressElement", "progress")
    else {
        return;
    };

    let form_g = make_native_fn(scope, cb_ctrl_form, "get form", 0, None).unwrap();
    let labels_g = make_native_fn(scope, cb_ctrl_labels, "get labels", 0, None).unwrap();
    let d0 = v8::Integer::new(scope, 0);
    let d1 = v8::Integer::new(scope, 1);
    let d2 = v8::Integer::new(scope, 2);
    let d3 = v8::Integer::new(scope, 3);
    let maxl_g =
        make_native_fn(scope, cb_ctrl_len_acc, "get maxLength", 0, Some(d0.into())).unwrap();
    let maxl_s =
        make_native_fn(scope, cb_ctrl_len_acc, "set maxLength", 1, Some(d1.into())).unwrap();
    let minl_g =
        make_native_fn(scope, cb_ctrl_len_acc, "get minLength", 0, Some(d2.into())).unwrap();
    let minl_s =
        make_native_fn(scope, cb_ctrl_len_acc, "set minLength", 1, Some(d3.into())).unwrap();

    // HTMLInputElement
    def_acc(scope, oc, p_in, "form", form_g, None);
    def_acc(scope, oc, p_in, "labels", labels_g, None);
    def_acc(scope, oc, p_in, "maxLength", maxl_g, Some(maxl_s));
    def_acc(scope, oc, p_in, "minLength", minl_g, Some(minl_s));
    for (name, gop, sop) in [
        ("type", 0, 1),
        ("value", 2, 3),
        ("files", 4, 5),
        ("valueAsNumber", 6, 7),
        ("valueAsDate", 8, 9),
        ("checked", 10, 11),
        ("indeterminate", 12, 13),
        ("size", 14, 15),
    ] {
        let gv = v8::Integer::new(scope, gop);
        let sv = v8::Integer::new(scope, sop);
        let gn = format!("get {name}");
        let sn = format!("set {name}");
        if let (Some(gf), Some(sf)) = (
            make_native_fn(scope, cb_input_acc, &gn, 0, Some(gv.into())),
            make_native_fn(scope, cb_input_acc, &sn, 1, Some(sv.into())),
        ) {
            def_acc(scope, oc, p_in, name, gf, Some(sf));
        }
    }
    for (name, op) in [("stepUp", 0), ("stepDown", 1)] {
        let dv = v8::Integer::new(scope, op);
        if let Some(f) = make_native_fn(scope, cb_input_step, name, 0, Some(dv.into())) {
            let k = v8_str(scope, name);
            let _ = p_in.define_own_property(scope, k.into(), f.into(), PropertyAttribute::NONE);
            let _ = call_global(scope, global, "__diting_markNative", &[f.into()]);
        }
    }

    // HTMLSelectElement
    def_acc(scope, oc, p_sel, "form", form_g, None);
    def_acc(scope, oc, p_sel, "labels", labels_g, None);
    let s0 = v8::Integer::new(scope, 0);
    if let Some(gf) = make_native_fn(scope, cb_select_opt_acc, "get options", 0, Some(s0.into())) {
        def_acc(scope, oc, p_sel, "options", gf, None);
    }
    let s1 = v8::Integer::new(scope, 1);
    if let Some(f) = make_native_fn(scope, cb_select_opt_acc, "add", 1, Some(s1.into())) {
        let k = v8_str(scope, "add");
        let _ = p_sel.define_own_property(scope, k.into(), f.into(), PropertyAttribute::NONE);
        let _ = call_global(scope, global, "__diting_markNative", &[f.into()]);
    }
    let s19 = v8::Integer::new(scope, 19);
    if let Some(f) = make_native_fn(scope, cb_select_opt_acc, "remove", 0, Some(s19.into())) {
        let k = v8_str(scope, "remove");
        let _ = p_sel.define_own_property(scope, k.into(), f.into(), PropertyAttribute::NONE);
        let _ = call_global(scope, global, "__diting_markNative", &[f.into()]);
    }
    for (name, gop, sop) in [
        ("selectedIndex", 2, Some(3)),
        ("selectedOptions", 4, None),
        ("value", 5, Some(6)),
    ] {
        let gv = v8::Integer::new(scope, gop);
        let gn = format!("get {name}");
        if let Some(gf) = make_native_fn(scope, cb_select_opt_acc, &gn, 0, Some(gv.into())) {
            let sf = sop.and_then(|so| {
                let sv = v8::Integer::new(scope, so);
                let sn = format!("set {name}");
                make_native_fn(scope, cb_select_opt_acc, &sn, 1, Some(sv.into()))
            });
            def_acc(scope, oc, p_sel, name, gf, sf);
        }
    }

    // HTMLOptionElement
    def_acc(scope, oc, p_opt, "form", form_g, None);
    for (name, gop, sop) in [
        ("text", 7, 8),
        ("value", 9, 10),
        ("selected", 11, 12),
        ("label", 17, 18),
    ] {
        let gv = v8::Integer::new(scope, gop);
        let sv = v8::Integer::new(scope, sop);
        let gn = format!("get {name}");
        let sn = format!("set {name}");
        if let (Some(gf), Some(sf)) = (
            make_native_fn(scope, cb_select_opt_acc, &gn, 0, Some(gv.into())),
            make_native_fn(scope, cb_select_opt_acc, &sn, 1, Some(sv.into())),
        ) {
            def_acc(scope, oc, p_opt, name, gf, Some(sf));
        }
    }

    // HTMLTextAreaElement
    def_acc(scope, oc, p_ta, "form", form_g, None);
    def_acc(scope, oc, p_ta, "labels", labels_g, None);
    def_acc(scope, oc, p_ta, "maxLength", maxl_g, Some(maxl_s));
    def_acc(scope, oc, p_ta, "minLength", minl_g, Some(minl_s));
    let t16 = v8::Integer::new(scope, 16);
    let t17 = v8::Integer::new(scope, 17);
    if let (Some(gf), Some(sf)) = (
        make_native_fn(scope, cb_input_acc, "get value", 0, Some(t16.into())),
        make_native_fn(scope, cb_input_acc, "set value", 1, Some(t17.into())),
    ) {
        def_acc(scope, oc, p_ta, "value", gf, Some(sf));
    }

    // HTMLButtonElement / HTMLLabelElement / HTMLFieldSetElement / HTMLDataListElement / HTMLProgressElement
    def_acc(scope, oc, p_btn, "form", form_g, None);
    def_acc(scope, oc, p_btn, "labels", labels_g, None);
    def_acc(scope, oc, p_lbl, "form", form_g, None);
    let l13 = v8::Integer::new(scope, 13);
    let l14 = v8::Integer::new(scope, 14);
    let l15 = v8::Integer::new(scope, 15);
    if let (Some(gf), Some(sf)) = (
        make_native_fn(scope, cb_select_opt_acc, "get htmlFor", 0, Some(l13.into())),
        make_native_fn(scope, cb_select_opt_acc, "set htmlFor", 1, Some(l14.into())),
    ) {
        def_acc(scope, oc, p_lbl, "htmlFor", gf, Some(sf));
    }
    if let Some(gf) = make_native_fn(scope, cb_select_opt_acc, "get control", 0, Some(l15.into())) {
        def_acc(scope, oc, p_lbl, "control", gf, None);
    }
    def_acc(scope, oc, p_fs, "form", form_g, None);
    let l16 = v8::Integer::new(scope, 16);
    if let Some(gf) = make_native_fn(scope, cb_select_opt_acc, "get options", 0, Some(l16.into())) {
        def_acc(scope, oc, p_dl, "options", gf, None);
    }
    def_acc(scope, oc, p_pr, "labels", labels_g, None);

    // Text-entry selection APIs on HTMLInputElement & HTMLTextAreaElement
    for proto in [p_in, p_ta] {
        for (name, gop, sop) in [
            ("selectionStart", 0, 1),
            ("selectionEnd", 2, 3),
            ("selectionDirection", 4, 5),
        ] {
            let gv = v8::Integer::new(scope, gop);
            let sv = v8::Integer::new(scope, sop);
            let gn = format!("get {name}");
            let sn = format!("set {name}");
            if let (Some(gf), Some(sf)) = (
                make_native_fn(scope, cb_text_sel_acc, &gn, 0, Some(gv.into())),
                make_native_fn(scope, cb_text_sel_acc, &sn, 1, Some(sv.into())),
            ) {
                def_acc(scope, oc, proto, name, gf, Some(sf));
            }
        }
        for (name, len, op) in [
            ("setSelectionRange", 2, 6),
            ("setRangeText", 1, 7),
            ("select", 0, 8),
        ] {
            let dv = v8::Integer::new(scope, op);
            if let Some(f) = make_native_fn(scope, cb_text_sel_acc, name, len, Some(dv.into())) {
                let k = v8_str(scope, name);
                let _ =
                    proto.define_own_property(scope, k.into(), f.into(), PropertyAttribute::NONE);
                let _ = call_global(scope, global, "__diting_markNative", &[f.into()]);
            }
        }
    }

    // Legacy `new Option(...)` factory
    let has_opt = get_prop(scope, global, "Option")
        .map(|v| !v.is_undefined())
        .unwrap_or(false);
    if !has_opt {
        let tmpl = v8::FunctionTemplate::builder_raw(cb_option_factory)
            .length(0)
            .build(scope);
        let oname = v8_str(scope, "Option");
        tmpl.set_class_name(oname);
        if let Some(ofn) = tmpl.get_function(scope) {
            ofn.set_name(oname);
            set_prop(scope, ofn.into(), "prototype", p_opt.into());
            set_prop(scope, global, "Option", ofn.into());
        }
    }

    // Hidden export `_selectIndexedProxy`
    let sel_px = v8::Object::new(scope);
    if let Some(gf) = make_native_fn(scope, cb_select_px_get, "get", 3, None) {
        set_prop(scope, sel_px, "get", gf.into());
    }
    if let Some(sf) = make_native_fn(scope, cb_select_px_set, "set", 4, None) {
        set_prop(scope, sel_px, "set", sf.into());
    }
    super::dispatch::mark_platform_proxy_handler(scope, sel_px);
    install_hidden_val(scope, global, "_selectIndexedProxy", sel_px.into());
    super::htmlelem_core_d2::push_hide_list(scope, global, "_selectIndexedProxy");

    // Hidden export `_htmlInterface` (already global `__diting_htmlInterface`)
    if let Some(hi) = get_prop(scope, global, "__diting_htmlInterface") {
        install_hidden_val(scope, global, "_htmlInterface", hi);
    }
    if let Some(mf) = make_native_fn(scope, cb_mark_user_edit, "_markUserEdit", 2, None) {
        install_hidden_val(scope, global, "__diting_markUserEdit", mf.into());
        super::htmlelem_core_d2::push_hide_list(scope, global, "__diting_markUserEdit");
    }
}
