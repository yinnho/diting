//! Helpers for `intl_date_d1m`: ICU-to-BCP47 default-locale normalization,
//! ECMA-262 `ToPrimitive`, explicit-vs-local date string classification, and
//! timezone-adjusted `Date.parse` / single-arg `new Date(value)`.

use v8::{self, FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{get_prop, set_prop, v8_str};
use super::finalize_window::make_native_fn;

/// Convert an ICU locale identifier (e.g. `en_US_POSIX`,
/// `de_DE@collation=phonebook`, `th_TH@calendar=buddhist`,
/// `ar_EG@numbers=latn`) into a canonical BCP-47 language tag for `Intl`.
pub(crate) fn icu_locale_to_bcp47(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let (base_raw, kw_raw) = match trimmed.split_once('@') {
        Some((b, k)) => (b, Some(k)),
        None => (trimmed, None),
    };
    let base_norm = base_raw.replace('_', "-");
    let mut parts: Vec<&str> = base_norm.split('-').filter(|p| !p.is_empty()).collect();
    if parts
        .last()
        .is_some_and(|p| p.eq_ignore_ascii_case("POSIX"))
    {
        parts.pop();
    }
    if parts.is_empty() {
        return "en-US".to_string();
    }
    if parts.len() == 1 && parts[0].eq_ignore_ascii_case("C") {
        return "en-US".to_string();
    }
    let mut out = parts.join("-");
    if let Some(kws) = kw_raw {
        let mut ext: Vec<(&str, String)> = Vec::new();
        for pair in kws.split(';') {
            let Some((k, v)) = pair.split_once('=') else {
                continue;
            };
            let k_low = k.trim().to_ascii_lowercase();
            let v_low = v.trim().to_ascii_lowercase();
            if v_low.is_empty() {
                continue;
            }
            let (bcp_k, bcp_v) = match k_low.as_str() {
                "collation" => {
                    let mv = match v_low.as_str() {
                        "phonebook" => "phonebk",
                        "traditional" => "trad",
                        "dictionary" => "dict",
                        "gb2312han" => "gb2312",
                        "big5han" => "big5han",
                        "direct" => "direct",
                        other => other,
                    };
                    ("co", mv.to_string())
                }
                "calendar" => {
                    let mv = match v_low.as_str() {
                        "gregorian" => "gregory",
                        "ethiopian-amete-alem" => "ethioaa",
                        "islamic-civil" => "islamicc",
                        other => other,
                    };
                    ("ca", mv.to_string())
                }
                "numbers" => ("nu", v_low),
                "currency" => ("cu", v_low),
                "hours" => ("hc", v_low),
                _ => continue,
            };
            ext.push((bcp_k, bcp_v));
        }
        ext.sort_by_key(|(k, _)| *k);
        if !ext.is_empty() {
            out.push_str("-u");
            for (k, v) in ext {
                out.push('-');
                out.push_str(k);
                out.push('-');
                out.push_str(&v);
            }
        }
    }
    out
}

/// Strip parenthesized comments `(...)` with nesting depth (matching V8's date parser).
fn strip_date_comments(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut depth = 0u32;
    for ch in s.chars() {
        if ch == '(' {
            depth += 1;
            out.push(' ');
        } else if ch == ')' && depth > 0 {
            depth -= 1;
            out.push(' ');
        } else if depth == 0 {
            out.push(ch);
        }
    }
    out
}

use super::v8_util::is_ascii_digits;

/// True iff `s` is an exact ISO-8601 date-only form (`YYYY`, `YYYY-MM`,
/// `YYYY-MM-DD`, or `±YYYYYY`, `±YYYYYY-MM`, `±YYYYYY-MM-DD`) with NO
/// leading or trailing whitespace. In ECMA-262 / V8 these parse as UTC;
/// adding surrounding whitespace pushes V8 onto its legacy local parser.
fn is_iso_date_only_utc(s: &str) -> bool {
    if s.is_empty() || s.starts_with(char::is_whitespace) || s.ends_with(char::is_whitespace) {
        return false;
    }
    let rest = if let Some(r) = s.strip_prefix('+').or_else(|| s.strip_prefix('-')) {
        let Some(yr) = r.get(..6) else {
            return false;
        };
        if !is_ascii_digits(yr) {
            return false;
        }
        &r[6..]
    } else {
        let Some(yr) = s.get(..4) else {
            return false;
        };
        if !is_ascii_digits(yr) {
            return false;
        }
        &s[4..]
    };
    if rest.is_empty() {
        return true;
    }
    let Some(r1) = rest.strip_prefix('-') else {
        return false;
    };
    let Some(mo) = r1.get(..2) else {
        return false;
    };
    if !is_ascii_digits(mo) {
        return false;
    }
    let r2 = &r1[2..];
    if r2.is_empty() {
        return true;
    }
    let Some(r3) = r2.strip_prefix('-') else {
        return false;
    };
    r3.len() == 2 && is_ascii_digits(r3)
}

fn is_numeric_tz_offset(tok: &str) -> bool {
    let Some(rest) = tok.strip_prefix('+').or_else(|| tok.strip_prefix('-')) else {
        return false;
    };
    (rest.len() == 4 && is_ascii_digits(rest))
        || (rest.len() == 5
            && rest.as_bytes()[2] == b':'
            && rest.get(..2).is_some_and(is_ascii_digits)
            && rest.get(3..).is_some_and(is_ascii_digits))
}

/// Returns `true` if V8 parses `raw` independently of the local timezone
/// (explicit timezone name/offset or strict ISO date-only UTC form).
pub(crate) fn is_explicit_tz_date_str(raw: &str) -> bool {
    let s = raw.split('\0').next().unwrap_or("");
    if is_iso_date_only_utc(s) {
        return true;
    }
    let stripped = strip_date_comments(s);
    // Check ISO date-time with explicit Z or ±HH:MM / ±HHMM suffix.
    if let Some(t_pos) = stripped.find(['T', 't']) {
        let time_part = stripped[t_pos + 1..].trim();
        if time_part.ends_with(['Z', 'z']) {
            return true;
        }
        if let Some(sign_pos) = time_part.rfind(['+', '-']) {
            if is_numeric_tz_offset(&time_part[sign_pos..]) {
                return true;
            }
        }
    }
    for tok in stripped.split(|c: char| c.is_whitespace()) {
        if tok.is_empty() {
            continue;
        }
        if is_numeric_tz_offset(tok) {
            return true;
        }
        // Handle time-attached numeric offset like `00:00:00-0100` or `00:00-01:00`
        // or `00:00:00.000-0100`, without matching date hyphens like `Jan-02-2024`.
        if tok.contains(':') {
            if let Some(sign_pos) = tok.rfind(['+', '-']) {
                let prefix = &tok[..sign_pos];
                let suffix = &tok[sign_pos..];
                if prefix.contains(':') && is_numeric_tz_offset(suffix) {
                    return true;
                }
            }
        }
        let up = tok.to_ascii_uppercase();
        if matches!(
            up.as_str(),
            "GMT"
                | "UTC"
                | "UT"
                | "Z"
                | "PST"
                | "PDT"
                | "EST"
                | "EDT"
                | "CST"
                | "CDT"
                | "MST"
                | "MDT"
        ) {
            return true;
        }
        // Handle GMT+0530 / UTC-04:00 attached forms.
        if let Some(rest) = up.strip_prefix("GMT").or_else(|| up.strip_prefix("UTC")) {
            if !rest.is_empty() && (is_numeric_tz_offset(rest) || rest.starts_with(['+', '-'])) {
                return true;
            }
        }
    }
    false
}

/// ECMA-262 §7.1.1 `ToPrimitive(input, "default")` for single-arg `new Date(v)`.
/// Returns `None` if an exception was thrown.
pub(crate) fn to_primitive_default<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    val: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    if !val.is_object() {
        return Some(val);
    }
    let obj = Local::<v8::Object>::try_from(val).ok()?;
    let sym = v8::Symbol::get_to_primitive(scope);
    let exotic = obj.get(scope, sym.into())?;
    if !exotic.is_null_or_undefined() {
        let Ok(f) = Local::<v8::Function>::try_from(exotic) else {
            let msg = v8_str(scope, "Cannot convert object to primitive value");
            let err = v8::Exception::type_error(scope, msg);
            scope.throw_exception(err);
            return None;
        };
        let hint = v8_str(scope, "default");
        let res = f.call(scope, val, &[hint.into()])?;
        if !res.is_object() {
            return Some(res);
        }
        let msg = v8_str(scope, "Cannot convert object to primitive value");
        let err = v8::Exception::type_error(scope, msg);
        scope.throw_exception(err);
        return None;
    }
    for name in ["valueOf", "toString"] {
        let m = get_prop(scope, obj, name)?;
        if let Ok(f) = Local::<v8::Function>::try_from(m) {
            let res = f.call(scope, val, &[])?;
            if !res.is_object() {
                return Some(res);
            }
        }
    }
    let msg = v8_str(scope, "Cannot convert object to primitive value");
    let err = v8::Exception::type_error(scope, msg);
    scope.throw_exception(err);
    None
}

pub(crate) use super::blob_form_d1e::call_method;

fn is_canonical_arr_idx(s: &str) -> bool {
    !s.is_empty() && (s == "0" || (!s.starts_with('0') && s.bytes().all(|b| b.is_ascii_digit())))
}

/// Transparent Proxy around an options object: forwards every `get` to
/// `Reflect.get(orig_opts, key, orig_opts)` so property read order and
/// `this === options` match native V8 verbatim, while substituting `tz`
/// when `timeZone` resolves to `undefined` and recording read options.
/// `data` = `[orig_opts, tz_str, explicit_box, recorded_opts]`.
pub(crate) unsafe extern "C" fn cb_tz_opts_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let Some(orig_opts) = ctx.get_index(scope, 0) else {
        return;
    };
    let key = args.get(1);
    let global = scope.get_current_context().global(scope);
    let Some(refl) =
        get_prop(scope, global, "Reflect").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(rget) =
        get_prop(scope, refl, "get").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let Some(val) = rget.call(scope, refl.into(), &[orig_opts, key, orig_opts]) else {
        return;
    };
    let is_tz = key.is_string() && key.to_rust_string_lossy(scope) == "timeZone";
    let out_val = if is_tz {
        if val.is_undefined() {
            ctx.get_index(scope, 1).unwrap_or(val)
        } else {
            if let Some(eb) = ctx
                .get_index(scope, 2)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            {
                let tv = v8::Boolean::new(scope, true);
                eb.set_index(scope, 0, tv.into());
            }
            val
        }
    } else {
        val
    };
    if !key.is_symbol() {
        if let Some(rec) = ctx
            .get_index(scope, 3)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let _ = rec.set(scope, key, out_val);
        }
    }
    rv.set(out_val);
}

/// Transparent Proxy `get` trap around an arbitrary `locales` object so V8
/// observes exact property-access traces while we record whether any
/// requested tags were present (for empty `{}` / unsupported `['zz-ZZ']` fallback).
/// `data` = `[orig_locales, tags_arr, had_non_string_box]`.
pub(crate) unsafe extern "C" fn cb_loc_snoop_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let Some(orig) = ctx.get_index(scope, 0) else {
        return;
    };
    let key = args.get(1);
    let global = scope.get_current_context().global(scope);
    let Some(refl) =
        get_prop(scope, global, "Reflect").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(rget) =
        get_prop(scope, refl, "get").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let Some(val) = rget.call(scope, refl.into(), &[orig, key, orig]) else {
        return;
    };
    if key.is_string() && is_canonical_arr_idx(&key.to_rust_string_lossy(scope)) {
        if val.is_string() {
            if let Some(tags) = ctx
                .get_index(scope, 1)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            {
                let n = tags.length();
                tags.set_index(scope, n, val);
            }
        } else if !val.is_undefined() {
            if let Some(hb) = ctx
                .get_index(scope, 2)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            {
                let tv = v8::Boolean::new(scope, true);
                hb.set_index(scope, 0, tv.into());
            }
        }
    }
    rv.set(val);
}

pub(crate) unsafe extern "C" fn cb_loc_snoop_has(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let Some(orig) = ctx.get_index(scope, 0) else {
        return;
    };
    let key = args.get(1);
    let global = scope.get_current_context().global(scope);
    let Some(refl) =
        get_prop(scope, global, "Reflect").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(rhas) =
        get_prop(scope, refl, "has").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    if let Some(val) = rhas.call(scope, refl.into(), &[orig, key]) {
        rv.set(val);
    }
}

pub(crate) fn wrap_locale_snooper<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    locales: Local<'s, v8::Value>,
) -> Option<(
    Local<'s, v8::Value>,
    Local<'s, v8::Array>,
    Local<'s, v8::Array>,
)> {
    if !locales.is_object() {
        return None;
    }
    let tags = v8::Array::new(scope, 0);
    let non_str = v8::Array::new(scope, 1);
    let fv = v8::Boolean::new(scope, false);
    non_str.set_index(scope, 0, fv.into());
    let ctx = v8::Array::new(scope, 3);
    ctx.set_index(scope, 0, locales);
    ctx.set_index(scope, 1, tags.into());
    ctx.set_index(scope, 2, non_str.into());
    let handler = v8::Object::new(scope);
    let gf = make_native_fn(scope, cb_loc_snoop_get, "get", 3, Some(ctx.into()))?;
    let hf = make_native_fn(scope, cb_loc_snoop_has, "has", 2, Some(ctx.into()))?;
    set_prop(scope, handler, "get", gf.into());
    set_prop(scope, handler, "has", hf.into());
    let dummy = v8::Object::new(scope);
    let px = v8::Proxy::new(scope, dummy, handler)?;
    Some((px.into(), tags, non_str))
}

/// Returns true when the snooped locale list contained zero supported locales
/// (empty object `{}` or only unsupported string tags like `['zz-ZZ']`),
/// meaning V8 fell back to its host default instead of our persona locale.
pub(crate) fn locales_fell_back_to_default(
    scope: &mut v8::PinScope<'_, '_>,
    ctor_obj: Local<'_, v8::Object>,
    tags: Local<'_, v8::Array>,
    non_str: Local<'_, v8::Array>,
) -> bool {
    if non_str
        .get_index(scope, 0)
        .is_some_and(|v| v.boolean_value(scope))
    {
        return false;
    }
    if tags.length() == 0 {
        return true;
    }
    v8::tc_scope!(let tc, scope);
    let supported = call_method(tc, ctor_obj, "supportedLocalesOf", &[tags.into()])
        .and_then(|v| Local::<v8::Array>::try_from(v).ok());
    if tc.has_caught() {
        tc.reset();
        return false;
    }
    supported.is_some_and(|arr| arr.length() == 0)
}

/// Wrap an options object in a transparent Proxy that injects `tz` for
/// undefined `timeZone`, preserving exact native read order, receiver identity,
/// and frozen objects. Returns `(wrapped_opts, explicit_box, recorded_opts)`.
pub(crate) fn wrap_tz_options_proxy<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    orig_opts: Local<'s, v8::Object>,
    tz: &str,
) -> Option<(
    Local<'s, v8::Object>,
    Local<'s, v8::Array>,
    Local<'s, v8::Object>,
)> {
    let tz_v = v8_str(scope, tz);
    let explicit_box = v8::Array::new(scope, 1);
    let fv = v8::Boolean::new(scope, false);
    explicit_box.set_index(scope, 0, fv.into());
    let recorded = v8::Object::new(scope);
    let ctx = v8::Array::new(scope, 4);
    ctx.set_index(scope, 0, orig_opts.into());
    ctx.set_index(scope, 1, tz_v.into());
    ctx.set_index(scope, 2, explicit_box.into());
    ctx.set_index(scope, 3, recorded.into());
    let handler = v8::Object::new(scope);
    let gf = make_native_fn(scope, cb_tz_opts_get, "get", 3, Some(ctx.into()))?;
    set_prop(scope, handler, "get", gf.into());
    let dummy = v8::Object::new(scope);
    let px = v8::Proxy::new(scope, dummy, handler)?;
    Some((px.into(), explicit_box, recorded))
}

pub(crate) fn format_gmt_offset(raw: &str) -> String {
    if let Some(rest) = raw.strip_prefix("GMT") {
        if let Some(sign) = rest.chars().next() {
            if sign == '+' || sign == '-' {
                let tail = &rest[1..];
                if let Some((h, m)) = tail.split_once(':') {
                    if (h.len() == 1 || h.len() == 2)
                        && h.bytes().all(|b| b.is_ascii_digit())
                        && m.len() == 2
                        && m.bytes().all(|b| b.is_ascii_digit())
                    {
                        return format!("GMT{sign}{h:0>2}{m}");
                    }
                } else if (tail.len() == 1 || tail.len() == 2)
                    && tail.bytes().all(|b| b.is_ascii_digit())
                {
                    return format!("GMT{sign}{tail:0>2}00");
                }
            }
        }
    }
    raw.to_string()
}

pub(crate) fn format_zoned_with(
    scope: &mut v8::PinScope<'_, '_>,
    orig_dtf: Local<v8::Function>,
    date: Local<v8::Object>,
    tz: &str,
    ui_lang: &str,
    kind: &str,
) -> Option<String> {
    let t = call_method(scope, date, "getTime", &[])
        .and_then(|v| v.number_value(scope))
        .unwrap_or(f64::NAN);
    if t.is_nan() {
        return Some("Invalid Date".to_string());
    }
    let opts = v8::Object::new(scope);
    let tz_v = v8_str(scope, tz);
    set_prop(scope, opts, "timeZone", tz_v.into());
    let h23 = v8_str(scope, "h23");
    set_prop(scope, opts, "hourCycle", h23.into());
    let short_s = v8_str(scope, "short");
    set_prop(scope, opts, "weekday", short_s.into());
    let num_s = v8_str(scope, "numeric");
    set_prop(scope, opts, "year", num_s.into());
    set_prop(scope, opts, "month", short_s.into());
    set_prop(scope, opts, "day", num_s.into());
    let d2 = v8_str(scope, "2-digit");
    set_prop(scope, opts, "hour", d2.into());
    set_prop(scope, opts, "minute", d2.into());
    set_prop(scope, opts, "second", d2.into());
    let lo_s = v8_str(scope, "longOffset");
    set_prop(scope, opts, "timeZoneName", lo_s.into());
    let en_us = v8_str(scope, "en-US");
    let dtf = orig_dtf.new_instance(scope, &[en_us.into(), opts.into()])?;
    let parts_v = call_method(scope, dtf, "formatToParts", &[date.into()])?;
    let parts = Local::<v8::Array>::try_from(parts_v).ok()?;

    let mut weekday = String::new();
    let mut year = String::new();
    let mut month = String::new();
    let mut day = String::new();
    let mut hour = String::new();
    let mut minute = String::new();
    let mut second = String::new();
    let mut tz_off = String::new();
    for i in 0..parts.length() {
        let Some(p) = parts
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        let ty = get_prop(scope, p, "type")
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        if ty == "literal" {
            continue;
        }
        let val = get_prop(scope, p, "value")
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        match ty.as_str() {
            "weekday" => weekday = val,
            "year" => year = val,
            "month" => month = val,
            "day" => day = val,
            "hour" => hour = val,
            "minute" => minute = val,
            "second" => second = val,
            "timeZoneName" => tz_off = val,
            _ => {}
        }
    }

    let opts2 = v8::Object::new(scope);
    set_prop(scope, opts2, "timeZone", tz_v.into());
    let long_s = v8_str(scope, "long");
    set_prop(scope, opts2, "timeZoneName", long_s.into());
    let ui_v = v8_str(scope, ui_lang);
    let mut tz_name = tz.to_string();
    if let Some(dtf2) = orig_dtf.new_instance(scope, &[ui_v.into(), opts2.into()]) {
        if let Some(p2v) = call_method(scope, dtf2, "formatToParts", &[date.into()]) {
            if let Ok(p2) = Local::<v8::Array>::try_from(p2v) {
                for i in 0..p2.length() {
                    if let Some(p) = p2
                        .get_index(scope, i)
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        if get_prop(scope, p, "type").map(|v| v.to_rust_string_lossy(scope))
                            == Some("timeZoneName".to_string())
                        {
                            if let Some(val) = get_prop(scope, p, "value") {
                                tz_name = val.to_rust_string_lossy(scope);
                                break;
                            }
                        }
                    }
                }
            }
        }
    }

    let off = format_gmt_offset(if tz_off.is_empty() { "GMT" } else { &tz_off });
    let day_pad = if day.len() < 2 {
        format!("{day:0>2}")
    } else {
        day
    };
    let clock = format!("{hour}:{minute}:{second}");
    let date_part = format!("{weekday} {month} {day_pad} {year}");
    Some(match kind {
        "date" => date_part,
        "time" => format!("{clock} {off} ({tz_name})"),
        _ => format!("{date_part} {clock} {off} ({tz_name})"),
    })
}

fn intl_def_locale_priv<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k = v8_str(scope, "diting:intl_def_locale");
    v8::Private::for_api(scope, Some(k))
}

/// Record the default BCP-47 base tag (without `-u-...` extensions) on an
/// `Intl.*` instance constructed via default/fallback locale so `resolvedOptions().locale`
/// preserves ECMA-402 `DefaultLocale()` (e.g. `fr-FR` for `Collator`/`PluralRules`
/// instead of ICU's truncated `fr`).
pub(crate) fn stamp_intl_default_locale(
    scope: &mut v8::PinScope<'_, '_>,
    inst: Local<'_, v8::Value>,
    tag: &str,
) {
    let Ok(obj) = Local::<v8::Object>::try_from(inst) else {
        return;
    };
    let base = tag.split("-u-").next().unwrap_or(tag);
    if !base.contains('-') {
        return;
    }
    let pk = intl_def_locale_priv(scope);
    let tv = v8_str(scope, base);
    let _ = obj.set_private(scope, pk, tv.into());
}

/// Restore `resolvedOptions().locale` to the stamped default tag when V8's
/// `BestAvailableLocale` stripped the region subtag (e.g. `fr` -> `fr-FR`).
pub(crate) fn fix_intl_resolved_locale(
    scope: &mut v8::PinScope<'_, '_>,
    this_arg: Local<'_, v8::Value>,
    res: Local<'_, v8::Value>,
) {
    let (Ok(to), Ok(ro)) = (
        Local::<v8::Object>::try_from(this_arg),
        Local::<v8::Object>::try_from(res),
    ) else {
        return;
    };
    let pk = intl_def_locale_priv(scope);
    let Some(def_s) = to
        .get_private(scope, pk)
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
    else {
        return;
    };
    let Some(cur_s) = get_prop(scope, ro, "locale")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
    else {
        return;
    };
    let (cur_base, cur_ext) = match cur_s.split_once("-u-") {
        Some((b, e)) => (b, Some(e)),
        None => (cur_s.as_str(), None),
    };
    if def_s.len() > cur_base.len()
        && def_s.as_bytes()[..cur_base.len()].eq_ignore_ascii_case(cur_base.as_bytes())
        && def_s.as_bytes()[cur_base.len()] == b'-'
    {
        let merged = match cur_ext {
            Some(e) => format!("{def_s}-u-{e}"),
            None => def_s,
        };
        let mv = v8_str(scope, &merged);
        set_prop(scope, ro, "locale", mv.into());
    }
}

pub(crate) fn reflect_construct<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    target: Local<'s, v8::Value>,
    args_arr: Local<'s, v8::Value>,
    new_target: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let refl =
        get_prop(scope, global, "Reflect").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let f =
        get_prop(scope, refl, "construct").and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
    f.call(scope, refl.into(), &[target, args_arr, new_target])
}

pub(crate) fn reflect_apply<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    target: Local<'s, v8::Value>,
    this_arg: Local<'s, v8::Value>,
    args_arr: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let refl =
        get_prop(scope, global, "Reflect").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let f = get_prop(scope, refl, "apply").and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
    f.call(scope, refl.into(), &[target, this_arg, args_arr])
}

pub(crate) fn set_proto_ctor(
    scope: &mut v8::PinScope<'_, '_>,
    orig: Local<v8::Object>,
    wrapped: Local<v8::Value>,
) {
    if let Some(proto) =
        get_prop(scope, orig, "prototype").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let k = v8_str(scope, "constructor");
        let mut desc = v8::PropertyDescriptor::new_from_value_writable(wrapped, true);
        desc.set_enumerable(false);
        desc.set_configurable(true);
        let _ = proto.define_property(scope, k.into(), &desc);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round34_iso_date_and_tz_offset_never_panic_on_multibyte_utf8() {
        for bad in [
            "中文测试",
            "+a中文测试",
            "-中文测试",
            "2025-中文",
            "2025-01-中文",
            "+é:é",
            "+中:00",
            "2025-01-01T12:00:00+é:é",
        ] {
            assert!(!is_explicit_tz_date_str(bad), "unexpected true for {bad:?}");
        }
        assert!(is_explicit_tz_date_str("2025-01-01"));
        assert!(is_explicit_tz_date_str("+002025-01-01"));
        assert!(is_explicit_tz_date_str("2025-01-01T12:00:00+08:00"));
    }
}
