//! Native WebIDL `intl_date_persona` implementation (Phase D1m-2).
//! Replaces `crates/diting_js/js/intl_date_persona.js`.
//!
//! Covers:
//! - `__ditingLangList`, `__ditingLocaleArg`
//! - `Intl.DateTimeFormat` Proxy (`construct` & `apply`) + `resolvedOptions` Proxy
//! - `Date` Proxy (`construct` & `apply`) + `Date.prototype` zoned getters/setters/formatters
//! - `Intl.{NumberFormat,Collator,PluralRules,RelativeTimeFormat,ListFormat,DisplayNames,Segmenter}` Proxies
//! - `Number.prototype.toLocaleString`, `BigInt.prototype.toLocaleString`, `String.prototype.localeCompare`
//! - Native-alias registration via `globalThis.__diting_markNative(wrapped, orig)`

use super::blob_form_d1e::{call_global, get_prop, set_prop, v8_str};
use super::dom_shims_d1c::install_hidden_val as def_hidden_prop;
use super::finalize_window::{alloc_patch_slot, make_native_fn, read_patch_slot, RawCb};
use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

fn alloc_slot(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    val: Local<v8::Value>,
) -> i32 {
    alloc_patch_slot(scope, global, val)
        .int32_value(scope)
        .unwrap_or(0)
}

fn get_slot<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    _global: Local<'_, v8::Object>,
    idx: i32,
) -> Option<Local<'s, v8::Value>> {
    let iv = v8::Integer::new(scope, idx);
    read_patch_slot(scope, iv.into())
}

fn mk_fn<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    cb: RawCb,
    name: &str,
    len: i32,
    data: i32,
) -> Local<'s, v8::Function> {
    let dv = v8::Integer::new(scope, data);
    make_native_fn(scope, cb, name, len, Some(dv.into())).unwrap()
}

const LANG_TZ_MAP: &[(&str, &str)] = &[
    ("zh", "Asia/Shanghai"),
    ("ja", "Asia/Tokyo"),
    ("ko", "Asia/Seoul"),
    ("en", "America/New_York"),
    ("de", "Europe/Berlin"),
    ("fr", "Europe/Paris"),
    ("es", "Europe/Madrid"),
    ("it", "Europe/Rome"),
    ("ru", "Europe/Moscow"),
    ("pt", "Europe/Lisbon"),
    ("nl", "Europe/Amsterdam"),
    ("tr", "Europe/Istanbul"),
];

const LOCAL_GETTERS: &[(&str, &str)] = &[
    ("getFullYear", "getUTCFullYear"),
    ("getMonth", "getUTCMonth"),
    ("getDate", "getUTCDate"),
    ("getDay", "getUTCDay"),
    ("getHours", "getUTCHours"),
    ("getMinutes", "getUTCMinutes"),
    ("getSeconds", "getUTCSeconds"),
    ("getMilliseconds", "getUTCMilliseconds"),
];

const SET_SPECS: &[(&str, &[usize])] = &[
    ("setFullYear", &[0, 1, 2]),
    ("setMonth", &[1, 2]),
    ("setDate", &[2]),
    ("setHours", &[3, 4, 5, 6]),
    ("setMinutes", &[4, 5, 6]),
    ("setSeconds", &[5, 6]),
    ("setMilliseconds", &[6]),
];

const INTL_CTORS: &[&str] = &[
    "NumberFormat",
    "Collator",
    "PluralRules",
    "RelativeTimeFormat",
    "ListFormat",
    "DisplayNames",
    "Segmenter",
];

// State array indices inside slot:
// 0: _OrigDateTimeFormat
// 1: _OrigDate
// 2: _ditingHostNativeOffset (Function)
// 3: _ditingWall (Date(NaN))
// 4: _ditingOffDTF (cached DTF or null)
// 5: _ditingOffDTFTZ (string)
// 6: _ditingHostOK (boolean)
// 7: _ditingHostOKTZ (string)
const ST_ORIG_DTF: u32 = 0;
const ST_ORIG_DATE: u32 = 1;
const ST_HOST_OFF: u32 = 2;
const ST_WALL: u32 = 3;
const ST_OFF_DTF: u32 = 4;
const ST_OFF_TZ: u32 = 5;
const ST_HOST_OK: u32 = 6;
const ST_HOST_OK_TZ: u32 = 7;

// Pack (slot, op) into a 30-bit Smi: (slot << 6) | (op & 0x3F)
#[inline]
fn pack_data(slot: i32, op: i32) -> i32 {
    (slot << 6) | (op & 0x3F)
}

#[inline]
fn unpack_slot(packed: i32) -> i32 {
    packed >> 6
}

#[inline]
fn unpack_op(packed: i32) -> i32 {
    packed & 0x3F
}

pub(crate) fn intl_date_d1m_external_refs() -> [RawCb; 4] {
    [cb_lang_list, cb_locale_arg, cb_carrier_noop, cb_proxy_trap]
}

fn lang_list_vec(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) -> Vec<String> {
    let raw = match get_prop(scope, global, "__diting_lang") {
        Some(v) if v.boolean_value(scope) => v.to_rust_string_lossy(scope),
        _ => "zh-CN".to_string(),
    };
    let mut out: Vec<String> = raw
        .split(',')
        .map(|s| s.split(';').next().unwrap_or("").trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if out.is_empty() {
        out.push("zh-CN".to_string());
    }
    if out.len() == 1 {
        if let Some(idx) = out[0].find('-') {
            let base = out[0][..idx].to_string();
            out.push(base);
        }
    }
    out
}

fn tz_from_lang(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) -> String {
    let list = lang_list_vec(scope, global);
    let lang = list[0].to_ascii_lowercase();
    for &(k, v) in LANG_TZ_MAP {
        if lang.starts_with(k) {
            return v.to_string();
        }
    }
    "Asia/Shanghai".to_string()
}

fn resolve_tz(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) -> String {
    if let Some(pin) = get_prop(scope, global, "__diting_tz") {
        if pin.is_string() {
            let s = pin.to_rust_string_lossy(scope);
            if !s.is_empty() {
                return s;
            }
        }
    }
    tz_from_lang(scope, global)
}

fn resolve_locale_arg<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    locales: Local<'s, v8::Value>,
) -> Local<'s, v8::Value> {
    let empty_arr = Local::<v8::Array>::try_from(locales)
        .map(|a| a.length() == 0)
        .unwrap_or(false);
    if locales.is_undefined() || empty_arr {
        if let Some(pin) = get_prop(scope, global, "__diting_locale") {
            if pin.is_string() {
                let s = pin.to_rust_string_lossy(scope);
                if !s.is_empty() {
                    return v8_str(scope, &s).into();
                }
            }
        }
        let first = lang_list_vec(scope, global)
            .into_iter()
            .next()
            .unwrap_or_else(|| "zh-CN".to_string());
        return v8_str(scope, &first).into();
    }
    locales
}

fn get_state_arr<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    slot: i32,
) -> Option<Local<'s, v8::Array>> {
    get_slot(scope, global, slot).and_then(|v| Local::<v8::Array>::try_from(v).ok())
}

fn reflect_construct<'s>(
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

fn reflect_apply<'s>(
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

fn call_method<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
    name: &str,
    args: &[Local<'_, v8::Value>],
) -> Option<Local<'s, v8::Value>> {
    let f = get_prop(scope, obj, name).and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
    f.call(scope, obj.into(), args)
}

fn date_get_time(scope: &mut v8::PinScope<'_, '_>, date: Local<v8::Object>) -> f64 {
    call_method(scope, date, "getTime", &[])
        .and_then(|v| v.number_value(scope))
        .unwrap_or(f64::NAN)
}

fn date_utc(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    args: &[Local<v8::Value>],
) -> f64 {
    let Some(date_ctor) =
        get_prop(scope, global, "Date").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return f64::NAN;
    };
    call_method(scope, date_ctor, "UTC", args)
        .and_then(|v| v.number_value(scope))
        .unwrap_or(f64::NAN)
}

fn offset_minutes(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    st: Local<v8::Array>,
    date: Local<v8::Object>,
) -> Option<f64> {
    let tz = resolve_tz(scope, global);
    let cached_tz = st
        .get_index(scope, ST_OFF_TZ)
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let dtf_obj = if cached_tz != tz {
        let orig_dtf = st
            .get_index(scope, ST_ORIG_DTF)
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
        let opts = v8::Object::new(scope);
        let tz_v = v8_str(scope, &tz);
        set_prop(scope, opts, "timeZone", tz_v.into());
        let h23 = v8_str(scope, "h23");
        set_prop(scope, opts, "hourCycle", h23.into());
        let num = v8_str(scope, "numeric");
        set_prop(scope, opts, "year", num.into());
        let d2 = v8_str(scope, "2-digit");
        set_prop(scope, opts, "month", d2.into());
        set_prop(scope, opts, "day", d2.into());
        set_prop(scope, opts, "hour", d2.into());
        set_prop(scope, opts, "minute", d2.into());
        set_prop(scope, opts, "second", d2.into());
        let loc = v8_str(scope, "en-US");
        let inst = orig_dtf.new_instance(scope, &[loc.into(), opts.into()])?;
        st.set_index(scope, ST_OFF_DTF, inst.into());
        st.set_index(scope, ST_OFF_TZ, tz_v.into());
        inst
    } else {
        st.get_index(scope, ST_OFF_DTF)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())?
    };

    let parts_v = call_method(scope, dtf_obj, "formatToParts", &[date.into()])?;
    let parts = Local::<v8::Array>::try_from(parts_v).ok()?;
    let (mut yr, mut mo, mut dy, mut hr, mut mi, mut se) = (0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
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
        let val = get_prop(scope, p, "value")
            .and_then(|v| v.number_value(scope))
            .unwrap_or(f64::NAN);
        match ty.as_str() {
            "year" => yr = val,
            "month" => mo = val,
            "day" => dy = val,
            "hour" => hr = val,
            "minute" => mi = val,
            "second" => se = val,
            _ => {}
        }
    }
    if hr == 24.0 {
        hr = 0.0;
    }
    let yv = v8::Number::new(scope, yr).into();
    let mv = v8::Number::new(scope, mo - 1.0).into();
    let dv = v8::Number::new(scope, dy).into();
    let hv = v8::Number::new(scope, hr).into();
    let iv = v8::Number::new(scope, mi).into();
    let sv = v8::Number::new(scope, se).into();
    let as_utc = date_utc(scope, global, &[yv, mv, dv, hv, iv, sv]);
    let t = date_get_time(scope, date);
    Some(((t - as_utc) / 60000.0).round())
}

fn format_gmt_offset(raw: &str) -> String {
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

fn format_zoned(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    st: Local<v8::Array>,
    date: Local<v8::Object>,
    kind: &str,
) -> Option<String> {
    let t = date_get_time(scope, date);
    if t.is_nan() {
        return Some("Invalid Date".to_string());
    }
    let tz = resolve_tz(scope, global);
    let orig_dtf = st
        .get_index(scope, ST_ORIG_DTF)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
    let opts = v8::Object::new(scope);
    let tz_v = v8_str(scope, &tz);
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

    let ui_lang = lang_list_vec(scope, global)
        .into_iter()
        .next()
        .unwrap_or_else(|| "en-US".to_string());
    let opts2 = v8::Object::new(scope);
    set_prop(scope, opts2, "timeZone", tz_v.into());
    let long_s = v8_str(scope, "long");
    set_prop(scope, opts2, "timeZoneName", long_s.into());
    let ui_v = v8_str(scope, &ui_lang);
    let mut tz_name = tz.clone();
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

fn wall_ms<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    st: Local<'s, v8::Array>,
    date: Local<'s, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let wall = st
        .get_index(scope, ST_WALL)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let t = date_get_time(scope, date);
    let shifted = if t.is_nan() {
        f64::NAN
    } else {
        let off = offset_minutes(scope, global, st, date)?;
        t - off * 60000.0
    };
    let nv = v8::Number::new(scope, shifted);
    let _ = call_method(scope, wall, "setTime", &[nv.into()]);
    Some(wall)
}

fn host_matches_tz(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    st: Local<v8::Array>,
) -> bool {
    let tz = resolve_tz(scope, global);
    let cached_tz = st
        .get_index(scope, ST_HOST_OK_TZ)
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if cached_tz != tz {
        let mut ok = true;
        if let (Some(orig_date), Some(host_off)) = (
            st.get_index(scope, ST_ORIG_DATE)
                .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
            st.get_index(scope, ST_HOST_OFF)
                .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
        ) {
            let y = v8::Number::new(scope, 2026.0).into();
            let m = v8::Number::new(scope, 0.0).into();
            let d = v8::Number::new(scope, 15.0).into();
            let base = date_utc(scope, global, &[y, m, d]);
            for i in 0..8 {
                let ts = v8::Number::new(scope, base + (i as f64) * 45.0 * 86400000.0);
                let Some(probe) = orig_date.new_instance(scope, &[ts.into()]) else {
                    ok = false;
                    break;
                };
                let off_p = offset_minutes(scope, global, st, probe).unwrap_or(f64::NAN);
                let off_h = host_off
                    .call(scope, probe.into(), &[])
                    .and_then(|v| v.number_value(scope))
                    .unwrap_or(f64::NAN);
                if off_p != off_h {
                    ok = false;
                    break;
                }
            }
        }
        let ok_v = v8::Boolean::new(scope, ok);
        let tz_v = v8_str(scope, &tz);
        st.set_index(scope, ST_HOST_OK, ok_v.into());
        st.set_index(scope, ST_HOST_OK_TZ, tz_v.into());
        return ok;
    }
    st.get_index(scope, ST_HOST_OK)
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false)
}

fn zoned_set<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    st: Local<'s, v8::Array>,
    date: Local<'s, v8::Object>,
    args_arr: Local<'s, v8::Array>,
    writes: &[usize],
) -> Option<f64> {
    let wall = wall_ms(scope, global, st, date)?;
    let getters = [
        "getUTCFullYear",
        "getUTCMonth",
        "getUTCDate",
        "getUTCHours",
        "getUTCMinutes",
        "getUTCSeconds",
        "getUTCMilliseconds",
    ];
    let mut vals: Vec<Local<v8::Value>> = Vec::with_capacity(7);
    for g in getters {
        let v = call_method(scope, wall, g, &[])
            .unwrap_or_else(|| v8::Number::new(scope, f64::NAN).into());
        vals.push(v);
    }
    let alen = args_arr.length() as usize;
    let mut coerced_args: Vec<Local<v8::Value>> = Vec::with_capacity(writes.len());
    for (i, _) in writes.iter().enumerate() {
        if i >= alen {
            break;
        }
        let av = args_arr.get_index(scope, i as u32)?;
        let num = av.number_value(scope)?;
        coerced_args.push(v8::Number::new(scope, num).into());
    }
    for (i, &widx) in writes.iter().enumerate() {
        if i >= coerced_args.len() {
            break;
        }
        vals[widx] = coerced_args[i];
    }
    let w = date_utc(scope, global, &vals);
    let mut t = f64::NAN;
    if !w.is_nan() {
        let wv = v8::Number::new(scope, w);
        let _ = call_method(scope, wall, "setTime", &[wv.into()]);
        if let Some(off) = offset_minutes(scope, global, st, wall) {
            t = w + off * 60000.0;
        }
    }
    let tv = v8::Number::new(scope, t);
    let _ = call_method(scope, date, "setTime", &[tv.into()]);
    Some(t)
}

fn dtf_explicit_tz_priv<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k = v8_str(scope, "diting:dtf_explicit_tz");
    v8::Private::for_api(scope, Some(k))
}

fn bind_dtf_args<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    args_arr: Local<'s, v8::Array>,
) -> Option<bool> {
    let a0 = args_arr
        .get_index(scope, 0)
        .unwrap_or_else(|| v8::undefined(scope).into());
    let loc = resolve_locale_arg(scope, global, a0);
    args_arr.set_index(scope, 0, loc);

    let a1 = args_arr
        .get_index(scope, 1)
        .unwrap_or_else(|| v8::undefined(scope).into());
    if a1.is_undefined() {
        let o = v8::Object::new(scope);
        let tz = resolve_tz(scope, global);
        let tz_v = v8_str(scope, &tz);
        set_prop(scope, o, "timeZone", tz_v.into());
        args_arr.set_index(scope, 1, o.into());
        return Some(false);
    }
    if a1.is_null() || !a1.is_object() {
        return Some(false);
    }
    let Ok(orig_opts) = Local::<v8::Object>::try_from(a1) else {
        return Some(false);
    };
    let tz_k = v8_str(scope, "timeZone");
    let tz_prop = orig_opts.get(scope, tz_k.into())?;
    if !tz_prop.is_undefined() {
        return Some(true);
    }
    if let Some(obj_ctor) =
        get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(derived) = call_method(scope, obj_ctor, "create", &[orig_opts.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let tz = resolve_tz(scope, global);
            let tz_v = v8_str(scope, &tz);
            let mut d = v8::PropertyDescriptor::new_from_value_writable(tz_v.into(), true);
            d.set_enumerable(true);
            d.set_configurable(true);
            let k = v8_str(scope, "timeZone");
            let _ = derived.define_property(scope, k.into(), &d);
            args_arr.set_index(scope, 1, derived.into());
        }
    }
    Some(false)
}

fn build_locale_date_args<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    args_arr: Local<'s, v8::Array>,
) -> Option<Local<'s, v8::Array>> {
    let a0 = args_arr
        .get_index(scope, 0)
        .unwrap_or_else(|| v8::undefined(scope).into());
    let loc = resolve_locale_arg(scope, global, a0);
    let a1 = args_arr
        .get_index(scope, 1)
        .unwrap_or_else(|| v8::undefined(scope).into());
    if !a1.is_undefined() && (a1.is_null() || !a1.is_object()) {
        let out = v8::Array::new(scope, 2);
        out.set_index(scope, 0, loc);
        out.set_index(scope, 1, a1);
        return Some(out);
    }
    let options: Local<v8::Object> = if a1.is_undefined() {
        let o = v8::Object::new(scope);
        let tz = resolve_tz(scope, global);
        let tz_v = v8_str(scope, &tz);
        set_prop(scope, o, "timeZone", tz_v.into());
        o
    } else if let Ok(orig_opts) = Local::<v8::Object>::try_from(a1) {
        let tz_prop = get_prop(scope, orig_opts, "timeZone")?;
        if !tz_prop.is_undefined() {
            orig_opts
        } else {
            let obj_ctor = get_prop(scope, global, "Object")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
            let derived = call_method(scope, obj_ctor, "create", &[orig_opts.into()])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
            let tz = resolve_tz(scope, global);
            let tz_v = v8_str(scope, &tz);
            let mut d = v8::PropertyDescriptor::new_from_value_writable(tz_v.into(), true);
            d.set_enumerable(true);
            d.set_configurable(true);
            let k = v8_str(scope, "timeZone");
            let _ = derived.define_property(scope, k.into(), &d);
            derived
        }
    } else {
        v8::Object::new(scope)
    };
    let out = v8::Array::new(scope, 2);
    out.set_index(scope, 0, loc);
    out.set_index(scope, 1, options.into());
    Some(out)
}

unsafe extern "C" fn cb_lang_list(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let list = lang_list_vec(scope, global);
    let arr = v8::Array::new(scope, list.len() as i32);
    for (i, s) in list.iter().enumerate() {
        let sv = v8_str(scope, s);
        arr.set_index(scope, i as u32, sv.into());
    }
    rv.set(arr.into());
}

unsafe extern "C" fn cb_locale_arg(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let out = resolve_locale_arg(scope, global, args.get(0));
    rv.set(out);
}

unsafe extern "C" fn cb_carrier_noop(_info: *const FunctionCallbackInfo) {}

// Proxy trap dispatcher ops:
//  0: DTF construct(target, args, newTarget)
//  1: DTF apply(target, thisArg, args)
//  2: resolvedOptions apply(target, thisArg, args)
//  3: Date.prototype.getTimezoneOffset
//  4: Date.prototype.toString
//  5: Date.prototype.toDateString
//  6: Date.prototype.toTimeString
//  7: Date.prototype.toLocale* (String / DateString / TimeString)
//  8..=15: Date.prototype.getFullYear..getMilliseconds (LOCAL_GETTERS[op - 8])
// 16: Date.prototype.getYear
// 17..=23: Date.prototype.setFullYear..setMilliseconds (SET_SPECS[op - 17])
// 24: Date.prototype.setYear
// 25: Date construct(target, args, newTarget)
// 26: Date apply(target, thisArg, args)
// 27: Intl.* construct(target, args, newTarget)
// 28: Intl.* apply(target, thisArg, args)
// 29: Number/BigInt.prototype.toLocaleString
// 30: String.prototype.localeCompare
unsafe extern "C" fn cb_proxy_trap(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let slot = unpack_slot(packed);
    let op = unpack_op(packed);
    let global = scope.get_current_context().global(scope);
    let Some(st) = get_state_arr(scope, global, slot) else {
        return;
    };

    match op {
        0 => {
            let target = args.get(0);
            let a = args.get(1);
            let nt = args.get(2);
            let mut explicit_tz = false;
            if let Ok(arr) = Local::<v8::Array>::try_from(a) {
                let Some(exp) = bind_dtf_args(scope, global, arr) else {
                    return;
                };
                explicit_tz = exp;
            }
            if let Some(res) = reflect_construct(scope, global, target, a, nt) {
                if explicit_tz {
                    if let Ok(ro) = Local::<v8::Object>::try_from(res) {
                        let pk = dtf_explicit_tz_priv(scope);
                        let tv = v8::Boolean::new(scope, true);
                        let _ = ro.set_private(scope, pk, tv.into());
                    }
                }
                rv.set(res);
            }
        }
        1 => {
            let target = args.get(0);
            let a = args.get(2);
            let mut explicit_tz = false;
            if let Ok(arr) = Local::<v8::Array>::try_from(a) {
                let Some(exp) = bind_dtf_args(scope, global, arr) else {
                    return;
                };
                explicit_tz = exp;
            }
            if let Some(res) = reflect_construct(scope, global, target, a, target) {
                if explicit_tz {
                    if let Ok(ro) = Local::<v8::Object>::try_from(res) {
                        let pk = dtf_explicit_tz_priv(scope);
                        let tv = v8::Boolean::new(scope, true);
                        let _ = ro.set_private(scope, pk, tv.into());
                    }
                }
                rv.set(res);
            }
        }
        2 => {
            let target = args.get(0);
            let this_arg = args.get(1);
            let a = args.get(2);
            if let Some(res) = reflect_apply(scope, global, target, this_arg, a) {
                let is_explicit = Local::<v8::Object>::try_from(this_arg)
                    .ok()
                    .and_then(|to| {
                        let pk = dtf_explicit_tz_priv(scope);
                        to.get_private(scope, pk)
                    })
                    .is_some_and(|v| v.is_true());
                if !is_explicit {
                    if let Ok(obj) = Local::<v8::Object>::try_from(res) {
                        if get_prop(scope, obj, "timeZone").map(|v| v.to_rust_string_lossy(scope))
                            == Some("UTC".to_string())
                        {
                            let tz = resolve_tz(scope, global);
                            let tz_v = v8_str(scope, &tz);
                            set_prop(scope, obj, "timeZone", tz_v.into());
                        }
                    }
                }
                rv.set(res);
            }
        }
        3..=24 => {
            let target = args.get(0);
            let this_arg = args.get(1);
            let a = args.get(2);
            if !this_arg.is_date() {
                if let Some(res) = reflect_apply(scope, global, target, this_arg, a) {
                    rv.set(res);
                }
                return;
            }
            let Ok(date) = Local::<v8::Object>::try_from(this_arg) else {
                return;
            };
            match op {
                3 => {
                    if let Some(m) = offset_minutes(scope, global, st, date) {
                        rv.set(v8::Number::new(scope, m).into());
                    }
                }
                4..=6 => {
                    let kind = match op {
                        5 => "date",
                        6 => "time",
                        _ => "all",
                    };
                    if let Some(s) = format_zoned(scope, global, st, date, kind) {
                        rv.set(v8_str(scope, &s).into());
                    }
                }
                7 => {
                    let arr = Local::<v8::Array>::try_from(a)
                        .unwrap_or_else(|_| v8::Array::new(scope, 0));
                    let Some(new_args) = build_locale_date_args(scope, global, arr) else {
                        return;
                    };
                    if let Some(res) =
                        reflect_apply(scope, global, target, this_arg, new_args.into())
                    {
                        rv.set(res);
                    }
                }
                8..=15 => {
                    if host_matches_tz(scope, global, st) {
                        let empty = v8::Array::new(scope, 0);
                        if let Some(res) =
                            reflect_apply(scope, global, target, this_arg, empty.into())
                        {
                            rv.set(res);
                        }
                    } else if let Some(wall) = wall_ms(scope, global, st, date) {
                        let utc_name = LOCAL_GETTERS[(op - 8) as usize].1;
                        if let Some(res) = call_method(scope, wall, utc_name, &[]) {
                            rv.set(res);
                        }
                    }
                }
                16 => {
                    if host_matches_tz(scope, global, st) {
                        let empty = v8::Array::new(scope, 0);
                        if let Some(res) =
                            reflect_apply(scope, global, target, this_arg, empty.into())
                        {
                            rv.set(res);
                        }
                    } else if let Some(wall) = wall_ms(scope, global, st, date) {
                        let yr = call_method(scope, wall, "getUTCFullYear", &[])
                            .and_then(|v| v.number_value(scope))
                            .unwrap_or(f64::NAN);
                        rv.set(v8::Number::new(scope, yr - 1900.0).into());
                    }
                }
                17..=23 => {
                    if host_matches_tz(scope, global, st) {
                        if let Some(res) = reflect_apply(scope, global, target, this_arg, a) {
                            rv.set(res);
                        }
                    } else {
                        let arr = Local::<v8::Array>::try_from(a)
                            .unwrap_or_else(|_| v8::Array::new(scope, 0));
                        let writes = SET_SPECS[(op - 17) as usize].1;
                        if let Some(t) = zoned_set(scope, global, st, date, arr, writes) {
                            rv.set(v8::Number::new(scope, t).into());
                        }
                    }
                }
                24 => {
                    if host_matches_tz(scope, global, st) {
                        if let Some(res) = reflect_apply(scope, global, target, this_arg, a) {
                            rv.set(res);
                        }
                    } else {
                        let arr = Local::<v8::Array>::try_from(a)
                            .unwrap_or_else(|_| v8::Array::new(scope, 0));
                        let y_raw = arr
                            .get_index(scope, 0)
                            .unwrap_or_else(|| v8::undefined(scope).into());
                        let Some(mut y) = y_raw.number_value(scope) else {
                            return;
                        };
                        if (0.0..=99.0).contains(&y) {
                            y += 1900.0;
                        }
                        let y_arr = v8::Array::new(scope, 1);
                        let yv = v8::Number::new(scope, y);
                        y_arr.set_index(scope, 0, yv.into());
                        if let Some(t) = zoned_set(scope, global, st, date, y_arr, &[0]) {
                            rv.set(v8::Number::new(scope, t).into());
                        }
                    }
                }
                _ => {}
            }
        }
        25 => {
            let target = args.get(0);
            let a = args.get(1);
            let nt = args.get(2);
            if let Ok(arr) = Local::<v8::Array>::try_from(a) {
                if arr.length() >= 2 && !host_matches_tz(scope, global, st) {
                    let y_raw = arr
                        .get_index(scope, 0)
                        .unwrap_or_else(|| v8::undefined(scope).into());
                    let Some(mut y) = y_raw.number_value(scope) else {
                        return;
                    };
                    if (0.0..=99.0).contains(&y) {
                        y += 1900.0;
                    }
                    let mut parts: Vec<Local<v8::Value>> =
                        Vec::with_capacity(arr.length() as usize);
                    parts.push(v8::Number::new(scope, y).into());
                    for i in 1..arr.length() {
                        let iv = arr
                            .get_index(scope, i)
                            .unwrap_or_else(|| v8::undefined(scope).into());
                        let Some(n) = iv.number_value(scope) else {
                            return;
                        };
                        parts.push(v8::Number::new(scope, n).into());
                    }
                    let w = date_utc(scope, global, &parts);
                    let mut t = w;
                    if !w.is_nan() {
                        if let Some(wall) = st
                            .get_index(scope, ST_WALL)
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        {
                            let wv = v8::Number::new(scope, w);
                            let _ = call_method(scope, wall, "setTime", &[wv.into()]);
                            if let Some(off) = offset_minutes(scope, global, st, wall) {
                                t = w + off * 60000.0;
                            }
                        }
                    }
                    let t_arr = v8::Array::new(scope, 1);
                    let tv = v8::Number::new(scope, t);
                    t_arr.set_index(scope, 0, tv.into());
                    if let Some(res) = reflect_construct(scope, global, target, t_arr.into(), nt) {
                        rv.set(res);
                    }
                    return;
                }
            }
            if let Some(res) = reflect_construct(scope, global, target, a, nt) {
                rv.set(res);
            }
        }
        26 => {
            if let Some(orig_date) = st
                .get_index(scope, ST_ORIG_DATE)
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                if let Some(now) = orig_date.new_instance(scope, &[]) {
                    if let Some(s) = format_zoned(scope, global, st, now, "all") {
                        rv.set(v8_str(scope, &s).into());
                    }
                }
            }
        }
        27 => {
            let target = args.get(0);
            let a = args.get(1);
            let nt = args.get(2);
            if let Ok(arr) = Local::<v8::Array>::try_from(a) {
                let a0 = arr
                    .get_index(scope, 0)
                    .unwrap_or_else(|| v8::undefined(scope).into());
                let loc = resolve_locale_arg(scope, global, a0);
                arr.set_index(scope, 0, loc);
            }
            if let Some(res) = reflect_construct(scope, global, target, a, nt) {
                rv.set(res);
            }
        }
        28 => {
            let target = args.get(0);
            let this_arg = args.get(1);
            let a = args.get(2);
            if let Ok(arr) = Local::<v8::Array>::try_from(a) {
                let a0 = arr
                    .get_index(scope, 0)
                    .unwrap_or_else(|| v8::undefined(scope).into());
                let loc = resolve_locale_arg(scope, global, a0);
                arr.set_index(scope, 0, loc);
            }
            if let Some(res) = reflect_apply(scope, global, target, this_arg, a) {
                rv.set(res);
            }
        }
        29 => {
            let target = args.get(0);
            let this_arg = args.get(1);
            let arr = Local::<v8::Array>::try_from(args.get(2))
                .unwrap_or_else(|_| v8::Array::new(scope, 0));
            let a0 = arr
                .get_index(scope, 0)
                .unwrap_or_else(|| v8::undefined(scope).into());
            let a1 = arr
                .get_index(scope, 1)
                .unwrap_or_else(|| v8::undefined(scope).into());
            let loc = resolve_locale_arg(scope, global, a0);
            let out_a = v8::Array::new(scope, 2);
            out_a.set_index(scope, 0, loc);
            out_a.set_index(scope, 1, a1);
            if let Some(res) = reflect_apply(scope, global, target, this_arg, out_a.into()) {
                rv.set(res);
            }
        }
        30 => {
            let target = args.get(0);
            let this_arg = args.get(1);
            let arr = Local::<v8::Array>::try_from(args.get(2))
                .unwrap_or_else(|_| v8::Array::new(scope, 0));
            let a0 = arr
                .get_index(scope, 0)
                .unwrap_or_else(|| v8::undefined(scope).into());
            let a1 = arr
                .get_index(scope, 1)
                .unwrap_or_else(|| v8::undefined(scope).into());
            let a2 = arr
                .get_index(scope, 2)
                .unwrap_or_else(|| v8::undefined(scope).into());
            let loc = resolve_locale_arg(scope, global, a1);
            let out_a = v8::Array::new(scope, 3);
            out_a.set_index(scope, 0, a0);
            out_a.set_index(scope, 1, loc);
            out_a.set_index(scope, 2, a2);
            if let Some(res) = reflect_apply(scope, global, target, this_arg, out_a.into()) {
                rv.set(res);
            }
        }
        _ => {}
    }
}

fn make_carrier_handler<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ctor_name: &str,
    slot: i32,
    construct_op: i32,
    apply_op: i32,
) -> Option<Local<'s, v8::Object>> {
    let carrier = v8::Function::builder_raw(cb_carrier_noop)
        .length(0)
        .build(scope)?;
    let cname = v8_str(scope, ctor_name);
    carrier.set_name(cname);
    let handler = carrier.new_instance(scope, &[])?;
    let c_fn = mk_fn(
        scope,
        cb_proxy_trap,
        "construct",
        3,
        pack_data(slot, construct_op),
    );
    let a_fn = mk_fn(scope, cb_proxy_trap, "apply", 3, pack_data(slot, apply_op));
    set_prop(scope, handler, "construct", c_fn.into());
    set_prop(scope, handler, "apply", a_fn.into());
    Some(handler)
}

fn set_proto_ctor(
    scope: &mut v8::PinScope<'_, '_>,
    orig: Local<v8::Object>,
    wrapped: Local<v8::Value>,
) {
    if let Some(proto) =
        get_prop(scope, orig, "prototype").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let k = v8_str(scope, "constructor");
        let desc = v8::PropertyDescriptor::new_from_value_writable(wrapped, true);
        let mut desc = desc;
        desc.set_enumerable(false);
        desc.set_configurable(true);
        let _ = proto.define_property(scope, k.into(), &desc);
    }
}

fn wrap_method<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    proto: Local<'_, v8::Object>,
    name: &str,
    slot: i32,
    op: i32,
) -> Option<Local<'s, v8::Object>> {
    let orig =
        get_prop(scope, proto, name).and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
    let handler = v8::Object::new(scope);
    let apply_fn = mk_fn(scope, cb_proxy_trap, "apply", 3, pack_data(slot, op));
    set_prop(scope, handler, "apply", apply_fn.into());
    let wrapped = v8::Proxy::new(scope, orig.into(), handler)?;
    set_prop(scope, proto, name, wrapped.into());
    let _ = call_global(
        scope,
        global,
        "__diting_markNative",
        &[wrapped.into(), orig.into()],
    );
    Some(orig.into())
}

pub fn install_intl_date_persona(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let ll_fn = mk_fn(scope, cb_lang_list, "__ditingLangList", 0, 0);
    let la_fn = mk_fn(scope, cb_locale_arg, "__ditingLocaleArg", 1, 0);
    def_hidden_prop(scope, global, "__ditingLangList", ll_fn.into());
    def_hidden_prop(scope, global, "__ditingLocaleArg", la_fn.into());

    let Some(intl) =
        get_prop(scope, global, "Intl").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(orig_dtf) = get_prop(scope, intl, "DateTimeFormat")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let Some(orig_date) =
        get_prop(scope, global, "Date").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let Some(date_proto) = get_prop(scope, orig_date.into(), "prototype")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };

    let st = v8::Array::new(scope, 8);
    st.set_index(scope, ST_ORIG_DTF, orig_dtf.into());
    st.set_index(scope, ST_ORIG_DATE, orig_date.into());
    if let Some(host_off) = get_prop(scope, date_proto, "getTimezoneOffset") {
        st.set_index(scope, ST_HOST_OFF, host_off);
    }
    let nan_v = v8::Number::new(scope, f64::NAN);
    if let Some(wall) = orig_date.new_instance(scope, &[nan_v.into()]) {
        st.set_index(scope, ST_WALL, wall.into());
    }
    let null_v = v8::null(scope);
    let empty_s = v8_str(scope, "");
    let nul_s = v8_str(scope, "\0");
    let false_v = v8::Boolean::new(scope, false);
    st.set_index(scope, ST_OFF_DTF, null_v.into());
    st.set_index(scope, ST_OFF_TZ, empty_s.into());
    st.set_index(scope, ST_HOST_OK, false_v.into());
    st.set_index(scope, ST_HOST_OK_TZ, nul_s.into());
    let slot = alloc_slot(scope, global, st.into());

    // 1. Intl.DateTimeFormat Proxy + resolvedOptions Proxy
    if let Some(h) = make_carrier_handler(scope, "DateTimeFormat", slot, 0, 1) {
        if let Some(wrapped) = v8::Proxy::new(scope, orig_dtf.into(), h) {
            set_prop(scope, intl, "DateTimeFormat", wrapped.into());
            set_proto_ctor(scope, orig_dtf.into(), wrapped.into());
            let _ = call_global(
                scope,
                global,
                "__diting_markNative",
                &[wrapped.into(), orig_dtf.into()],
            );
        }
    }
    if let Some(dtf_proto) = get_prop(scope, orig_dtf.into(), "prototype")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let _ = wrap_method(scope, global, dtf_proto, "resolvedOptions", slot, 2);
    }

    // 2. Date.prototype wraps
    let _ = wrap_method(scope, global, date_proto, "getTimezoneOffset", slot, 3);
    let _ = wrap_method(scope, global, date_proto, "toString", slot, 4);
    let _ = wrap_method(scope, global, date_proto, "toDateString", slot, 5);
    let _ = wrap_method(scope, global, date_proto, "toTimeString", slot, 6);
    let _ = wrap_method(scope, global, date_proto, "toLocaleString", slot, 7);
    let _ = wrap_method(scope, global, date_proto, "toLocaleDateString", slot, 7);
    let _ = wrap_method(scope, global, date_proto, "toLocaleTimeString", slot, 7);
    for (idx, &(local_name, _)) in LOCAL_GETTERS.iter().enumerate() {
        let _ = wrap_method(scope, global, date_proto, local_name, slot, 8 + idx as i32);
    }
    let _ = wrap_method(scope, global, date_proto, "getYear", slot, 16);
    for (idx, &(set_name, _)) in SET_SPECS.iter().enumerate() {
        let _ = wrap_method(scope, global, date_proto, set_name, slot, 17 + idx as i32);
    }
    let _ = wrap_method(scope, global, date_proto, "setYear", slot, 24);

    // 3. Date Proxy
    if let Some(h) = make_carrier_handler(scope, "Date", slot, 25, 26) {
        if let Some(wrapped) = v8::Proxy::new(scope, orig_date.into(), h) {
            set_prop(scope, global, "Date", wrapped.into());
            set_proto_ctor(scope, orig_date.into(), wrapped.into());
            let _ = call_global(
                scope,
                global,
                "__diting_markNative",
                &[wrapped.into(), orig_date.into()],
            );
        }
    }

    // 4. Other 7 Intl.* constructors
    for &cname in INTL_CTORS {
        let Some(orig) =
            get_prop(scope, intl, cname).and_then(|v| Local::<v8::Function>::try_from(v).ok())
        else {
            continue;
        };
        if get_prop(scope, orig.into(), "prototype")
            .map(|v| v.is_undefined() || v.is_null())
            .unwrap_or(true)
        {
            continue;
        }
        if let Some(h) = make_carrier_handler(scope, cname, slot, 27, 28) {
            if let Some(wrapped) = v8::Proxy::new(scope, orig.into(), h) {
                set_prop(scope, intl, cname, wrapped.into());
                set_proto_ctor(scope, orig.into(), wrapped.into());
                let _ = call_global(
                    scope,
                    global,
                    "__diting_markNative",
                    &[wrapped.into(), orig.into()],
                );
            }
        }
    }

    // 5. Number / BigInt / String locale methods
    for ctor_name in ["Number", "BigInt"] {
        if let Some(ctor) =
            get_prop(scope, global, ctor_name).and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if let Some(proto) = get_prop(scope, ctor, "prototype")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let _ = wrap_method(scope, global, proto, "toLocaleString", slot, 29);
            }
        }
    }
    if let Some(ctor) =
        get_prop(scope, global, "String").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(proto) =
            get_prop(scope, ctor, "prototype").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let _ = wrap_method(scope, global, proto, "localeCompare", slot, 30);
        }
    }
}
