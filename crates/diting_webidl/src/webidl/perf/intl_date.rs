//! Native WebIDL `intl_date_persona` implementation.
//! Replaces `crates/diting_js/js/intl_date_persona.js`.
//!
//! Covers:
//! - `__ditingLangList`, `__ditingLocaleArg`
//! - `Intl.DateTimeFormat` Proxy (`construct` & `apply`) + `resolvedOptions` Proxy
//! - `Date` Proxy (`construct` & `apply`) + `Date.prototype` zoned getters/setters/formatters
//! - `Intl.{NumberFormat,Collator,PluralRules,RelativeTimeFormat,ListFormat,DisplayNames,Segmenter}` Proxies
//! - `Number.prototype.toLocaleString`, `BigInt.prototype.toLocaleString`, `String.prototype.localeCompare`
//! - Native-alias registration via `globalThis.__diting_markNative(wrapped, orig)`

use super::intl_date_helpers::{
    cache_store_host_matches_tz, call_method, cb_loc_snoop_get, cb_loc_snoop_has, cb_tz_opts_get,
    civil_from_ms, ecmascript_time_clip, fast_cached_default_locale_v8,
    fast_cached_host_matches_tz, fast_cached_tz_state, fix_intl_resolved_locale,
    format_zoned_fast_parts, format_zoned_with, is_explicit_tz_date_str,
    locales_fell_back_to_default, make_wall_utc, note_intl_persona_installed, now_epoch_ms,
    parse_dtf_us_datetime, persona_priv_get, reflect_apply, reflect_construct,
    resolve_tz_long_name, set_proto_ctor, stamp_intl_default_locale, to_primitive_default,
    tz_day_bucket, tz_day_offset_lookup_id, tz_day_offset_store_id, tz_name_cache_lookup,
    with_cached_persona, with_fast_cached_entry, wrap_locale_snooper, wrap_tz_options_proxy,
};
use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{
    alloc_slot, as_arr, as_obj, get_slot, idx_bool, idx_fn, idx_i32, idx_obj, idx_str_lossy,
    intl_persona_gen, istr, pack_data, priv_key_bytes, prop_f64, prop_fn, prop_obj, prop_str_lossy,
    set_prop_str, unpack_op, unpack_slot, webidl_cb,
};
use crate::webidl::dom::dom_shims_core::install_hidden_val as def_hidden_prop;
use crate::webidl::fetch::blob_form::{get_prop, set_prop, v8_str};
use v8::Local;

use crate::webidl::core::v8_util::mk_i32_fn as mk_fn;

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
    "DurationFormat",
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
// 8: _OrigDateParse (Function)
const ST_ORIG_DTF: u32 = 0;
const ST_ORIG_DATE: u32 = 1;
const ST_HOST_OFF: u32 = 2;
const ST_WALL: u32 = 3;
const ST_OFF_DTF: u32 = 4;
const ST_OFF_TZ: u32 = 5;
const ST_HOST_OK: u32 = 6;
const ST_HOST_OK_TZ: u32 = 7;
const ST_ORIG_PARSE: u32 = 8;

crate::webidl::core::v8_util::ext_refs!(=>
    cb_lang_list, cb_locale_arg, cb_proxy_trap, cb_method_direct, cb_tz_opts_get, cb_loc_snoop_get,
    cb_loc_snoop_has,
);

fn lang_list_vec(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) -> Vec<String> {
    let raw = match persona_priv_get(scope, global, b"diting#g:lang") {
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
    if out.len() == 1
        && let Some(idx) = out[0].find('-')
    {
        let base = out[0][..idx].to_string();
        out.push(base);
    }
    out
}

fn resolve_tz_and_id(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) -> (String, u32) {
    with_cached_persona(scope, global, |e| (e.tz.clone(), e.tz_id))
}

fn resolve_tz(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) -> String {
    with_cached_persona(scope, global, |e| e.tz.clone())
}

fn default_locale_tag(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) -> String {
    with_cached_persona(scope, global, |e| e.default_locale.clone())
}

fn ui_lang_and_id(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) -> (String, u32) {
    with_cached_persona(scope, global, |e| (e.ui_lang.clone(), e.ui_lang_id))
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
        let tag = default_locale_tag(scope, global);
        return v8_str(scope, &tag).into();
    }
    locales
}

/// Convert a wall-clock UTC-encoded timestamp `w` into the real UTC epoch ms
/// under the emulated timezone, matching V8/ICU DST disambiguation for normal
/// times, fall-back overlaps, and spring-forward gaps.
fn local_wall_to_utc(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    st: Local<v8::Array>,
    w: f64,
) -> f64 {
    if !w.is_finite() {
        return f64::NAN;
    }
    let Some(off1) = offset_minutes_ms(scope, global, st, w) else {
        return w;
    };
    let t1 = w + off1 * 60000.0;
    let off2 = offset_minutes_ms(scope, global, st, t1).unwrap_or(off1);
    if off2 == off1 {
        return t1;
    }
    let t2 = w + off2 * 60000.0;
    let off3 = offset_minutes_ms(scope, global, st, t2).unwrap_or(off2);
    if off3 == off2 {
        return t2;
    }
    // Spring-forward DST gap: apply the pre-transition (numerically larger)
    // offset so nonexistent wall times advance forward across the gap.
    w + off1.max(off2) * 60000.0
}

fn parse_date_in_tz(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    st: Local<v8::Array>,
    raw_str: Local<v8::Value>,
) -> f64 {
    let Some(orig_parse) = idx_fn(scope, st, ST_ORIG_PARSE) else {
        return f64::NAN;
    };
    let Some(orig_date) = idx_fn(scope, st, ST_ORIG_DATE) else {
        return f64::NAN;
    };
    let host_ms = orig_parse
        .call(scope, orig_date.into(), &[raw_str])
        .and_then(|v| v.number_value(scope))
        .unwrap_or(f64::NAN);
    if host_ms.is_nan() || host_matches_tz(scope, global, st) {
        return host_ms;
    }
    let s = raw_str.to_rust_string_lossy(scope);
    if is_explicit_tz_date_str(&s) {
        return host_ms;
    }
    let Some(host_off_fn) = idx_fn(scope, st, ST_HOST_OFF) else {
        return host_ms;
    };
    let hv = v8::Number::new(scope, host_ms);
    let Some(probe) = orig_date.new_instance(scope, &[hv.into()]) else {
        return host_ms;
    };
    let host_off = host_off_fn
        .call(scope, probe.into(), &[])
        .and_then(|v| v.number_value(scope))
        .unwrap_or(f64::NAN);
    if host_off.is_nan() {
        return host_ms;
    }
    let wall_utc = host_ms - host_off * 60000.0;
    local_wall_to_utc(scope, global, st, wall_utc)
}

fn get_state_arr<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    slot: i32,
) -> Option<Local<'s, v8::Array>> {
    get_slot(scope, global, slot).and_then(as_arr)
}

fn date_get_time(scope: &mut v8::PinScope<'_, '_>, date: Local<v8::Object>) -> f64 {
    if let Ok(d) = Local::<v8::Date>::try_from(Local::<v8::Value>::from(date)) {
        return d.value_of();
    }
    call_method(scope, date, "getTime", &[])
        .and_then(|v| v.number_value(scope))
        .unwrap_or(f64::NAN)
}

fn ensure_off_dtf<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    st: Local<'_, v8::Array>,
    tz: &str,
) -> Option<Local<'s, v8::Object>> {
    let cached_tz = idx_str_lossy(scope, st, ST_OFF_TZ).unwrap_or_default();
    if cached_tz != tz {
        let orig_dtf = idx_fn(scope, st, ST_ORIG_DTF)?;
        let opts = v8::Object::new(scope);
        set_prop_str(scope, opts, "timeZone", tz);
        set_prop_str(scope, opts, "hourCycle", "h23");
        set_prop_str(scope, opts, "year", "numeric");
        let d2 = v8_str(scope, "2-digit");
        set_prop(scope, opts, "month", d2.into());
        set_prop(scope, opts, "day", d2.into());
        set_prop(scope, opts, "hour", d2.into());
        set_prop(scope, opts, "minute", d2.into());
        set_prop(scope, opts, "second", d2.into());
        let loc = v8_str(scope, "en-US");
        let inst = orig_dtf.new_instance(scope, &[loc.into(), opts.into()])?;
        st.set_index(scope, ST_OFF_DTF, inst.into());
        let tz_v = v8_str(scope, tz);
        st.set_index(scope, ST_OFF_TZ, tz_v.into());
        Some(inst)
    } else {
        idx_obj(scope, st, ST_OFF_DTF)
    }
}

fn offset_minutes_dtf_raw(
    scope: &mut v8::PinScope<'_, '_>,
    dtf_obj: Local<v8::Object>,
    t: f64,
) -> Option<f64> {
    if !t.is_finite() {
        return Some(f64::NAN);
    }
    let probe = v8::Date::new(scope, ecmascript_time_clip(t))?;
    // Fast ASCII path: `dtf_obj.format(probe)` returns `"MM/DD/YYYY, HH:MM:SS"`
    // (1 V8 call + 0 JS array/object allocations vs 26 allocations in `formatToParts`).
    if let Some(fmt_v) = call_method(scope, dtf_obj, "format", &[probe.into()])
        && let Ok(fs) = Local::<v8::String>::try_from(fmt_v)
    {
        let mut buf = [0u8; 32];
        if let Some(ascii) = crate::dom_wrapper::v8_str_ascii_fast(scope, fs, &mut buf)
            && let Some((yr, mo, dy, hr, mi, se)) = parse_dtf_us_datetime(ascii)
        {
            let as_utc = make_wall_utc(yr, mo - 1.0, dy, hr, mi, se, 0.0);
            let m = ((t - as_utc) / 60000.0).round();
            return Some(if m == 0.0 { 0.0 } else { m });
        }
    }
    let parts_v = call_method(scope, dtf_obj, "formatToParts", &[probe.into()])?;
    let parts = as_arr(parts_v)?;
    let (mut yr, mut mo, mut dy, mut hr, mut mi, mut se) = (0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
    for i in 0..parts.length() {
        let Some(p) = idx_obj(scope, parts, i) else {
            continue;
        };
        let ty = prop_str_lossy(scope, p, "type").unwrap_or_default();
        let val = prop_f64(scope, p, "value").unwrap_or(f64::NAN);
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
    let as_utc = make_wall_utc(yr, mo - 1.0, dy, hr, mi, se, 0.0);
    let m = ((t - as_utc) / 60000.0).round();
    Some(if m == 0.0 { 0.0 } else { m })
}

fn offset_minutes_ms(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    st: Local<v8::Array>,
    t: f64,
) -> Option<f64> {
    if !t.is_finite() {
        return Some(f64::NAN);
    }
    let (tz, tz_id) = resolve_tz_and_id(scope, global);
    if let Some(cached) = tz_day_offset_lookup_id(tz_id, t) {
        return Some(cached);
    }
    let dtf_obj = ensure_off_dtf(scope, st, &tz)?;
    if let Some(day) = tz_day_bucket(t) {
        let day_start = (day as f64) * 86_400_000.0;
        let day_end = day_start + 86_399_999.0;
        if let (Some(o_start), Some(o_end)) = (
            offset_minutes_dtf_raw(scope, dtf_obj, day_start),
            offset_minutes_dtf_raw(scope, dtf_obj, day_end),
        ) && o_start.is_finite()
            && o_start == o_end
        {
            tz_day_offset_store_id(tz_id, day, o_start);
            return Some(o_start);
        }
    }
    offset_minutes_dtf_raw(scope, dtf_obj, t)
}

fn offset_minutes(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    st: Local<v8::Array>,
    date: Local<v8::Object>,
) -> Option<f64> {
    let t = date_get_time(scope, date);
    offset_minutes_ms(scope, global, st, t)
}

#[inline]
fn eval_local_getter_from_ms(op: i32, local_ms: f64) -> f64 {
    if !local_ms.is_finite() {
        return f64::NAN;
    }
    let (yr, mo, dy, wd, hr, mi, se, ms) = civil_from_ms(local_ms);
    match op {
        8 => yr as f64,
        9 => mo as f64,
        10 => dy as f64,
        11 => wd as f64,
        12 => hr as f64,
        13 => mi as f64,
        14 => se as f64,
        15 => ms as f64,
        16 => (yr - 1900) as f64,
        _ => f64::NAN,
    }
}

fn format_zoned(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    st: Local<v8::Array>,
    date: Local<v8::Object>,
    kind: &str,
) -> Option<String> {
    let t = date_get_time(scope, date);
    if !t.is_finite() {
        return Some("Invalid Date".to_string());
    }
    let (tz, tz_id) = resolve_tz_and_id(scope, global);
    let (ui_lang, ui_lang_id) = ui_lang_and_id(scope, global);
    let orig_dtf = idx_fn(scope, st, ST_ORIG_DTF)?;
    if let Some(off) = offset_minutes_ms(scope, global, st, t)
        && off.is_finite()
    {
        let local_ms = t - off * 60_000.0;
        let tz_name = if kind == "date" {
            None
        } else {
            Some(resolve_tz_long_name(
                scope, orig_dtf, date, &tz, tz_id, &ui_lang, ui_lang_id, off,
            ))
        };
        if let Some(s) = format_zoned_fast_parts(local_ms, off, kind, tz_name.as_deref()) {
            return Some(s);
        }
    }
    format_zoned_with(scope, orig_dtf, date, &tz, &ui_lang, kind)
}

fn host_matches_tz(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    st: Local<v8::Array>,
) -> bool {
    let epoch = intl_persona_gen();
    let (tz, cached_hm) = with_cached_persona(scope, global, |e| (e.tz.clone(), e.host_matches_tz));
    if let Some(ok) = cached_hm {
        return ok;
    }
    let cached_tz = idx_str_lossy(scope, st, ST_HOST_OK_TZ).unwrap_or_default();
    let ok = if cached_tz != tz {
        let mut ok = true;
        if let Some(host_off) = idx_fn(scope, st, ST_HOST_OFF) {
            let base = make_wall_utc(2026.0, 0.0, 15.0, 0.0, 0.0, 0.0, 0.0);
            for i in 0..8 {
                let ts_ms = base + (i as f64) * 45.0 * 86400000.0;
                let Some(probe) = v8::Date::new(scope, ts_ms) else {
                    ok = false;
                    break;
                };
                let off_p = offset_minutes_ms(scope, global, st, ts_ms).unwrap_or(f64::NAN);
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
        ok
    } else {
        idx_bool(scope, st, ST_HOST_OK)
    };
    cache_store_host_matches_tz(scope, global, epoch, ok);
    ok
}

fn zoned_set_vals(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Array>,
    date: Local<'_, v8::Object>,
    raw_args: &[Local<'_, v8::Value>],
    writes: &[usize],
) -> Option<f64> {
    let cur_t = date_get_time(scope, date);
    let revive_nan = writes.first().copied() == Some(0) && cur_t.is_nan();
    let mut vals = if revive_nan {
        [1970.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0]
    } else if cur_t.is_nan() {
        [f64::NAN; 7]
    } else {
        let off = offset_minutes_ms(scope, global, st, cur_t)?;
        let (yr, mo, dy, _, hr, mi, se, ms) = civil_from_ms(cur_t - off * 60000.0);
        [
            yr as f64, mo as f64, dy as f64, hr as f64, mi as f64, se as f64, ms as f64,
        ]
    };
    let mut coerced = [0.0f64; 4];
    let n_write = writes.len().min(raw_args.len()).min(coerced.len());
    for (i, slot) in coerced.iter_mut().take(n_write).enumerate() {
        *slot = raw_args[i].number_value(scope)?;
    }
    for i in 0..n_write {
        vals[writes[i]] = coerced[i];
    }
    let w = make_wall_utc(
        vals[0], vals[1], vals[2], vals[3], vals[4], vals[5], vals[6],
    );
    let t = ecmascript_time_clip(local_wall_to_utc(scope, global, st, w));
    let tv = v8::Number::new(scope, t);
    let _ = call_method(scope, date, "setTime", &[tv.into()]);
    Some(t)
}

fn dtf_explicit_tz_priv<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    priv_key_bytes(scope, b"diting:dtf_explicit_tz")
}

type LocaleSnoop<'s> = (Local<'s, v8::Array>, Local<'s, v8::Array>);
type BoundDtfArgs<'s> = (
    Option<Local<'s, v8::Array>>,
    Option<Local<'s, v8::Object>>,
    Option<LocaleSnoop<'s>>,
);

/// Bind `Intl.DateTimeFormat` args with transparent options & locale proxies.
/// Returns `(explicit_box_opt, recorded_opts_opt, locale_snoop_opt)`.
fn bind_dtf_args<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    args_arr: Local<'s, v8::Array>,
) -> Option<BoundDtfArgs<'s>> {
    let a0 = args_arr
        .get_index(scope, 0)
        .unwrap_or_else(|| v8::undefined(scope).into());
    let mut loc_snoop = None;
    let loc = resolve_locale_arg(scope, global, a0);
    if loc.strict_equals(a0) {
        if let Some((px, tags, non_str)) = wrap_locale_snooper(scope, a0) {
            args_arr.set_index(scope, 0, px);
            loc_snoop = Some((tags, non_str));
        }
    } else {
        args_arr.set_index(scope, 0, loc);
    }

    let a1 = args_arr
        .get_index(scope, 1)
        .unwrap_or_else(|| v8::undefined(scope).into());
    if a1.is_null() {
        return Some((None, None, loc_snoop));
    }
    let tz = resolve_tz(scope, global);
    if a1.is_undefined() || !a1.is_object() {
        let o = v8::Object::new(scope);
        set_prop_str(scope, o, "timeZone", &tz);
        args_arr.set_index(scope, 1, o.into());
        return Some((None, Some(o), loc_snoop));
    }
    let Some(orig_opts) = as_obj(a1) else {
        return Some((None, None, loc_snoop));
    };
    let (px, exp_box, recorded) =
        wrap_tz_options_proxy(scope, orig_opts, &tz, loc_snoop.is_some())?;
    args_arr.set_index(scope, 1, px.into());
    Some((Some(exp_box), recorded, loc_snoop))
}

type LocaleDateDirect<'s> = (
    Local<'s, v8::Value>,
    Local<'s, v8::Value>,
    Option<Local<'s, v8::Object>>,
    Option<LocaleSnoop<'s>>,
);

fn build_locale_date_args_direct<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    a0: Local<'s, v8::Value>,
    a1: Local<'s, v8::Value>,
) -> Option<LocaleDateDirect<'s>> {
    let mut loc_snoop = None;
    let loc_res = resolve_locale_arg(scope, global, a0);
    let loc_arg = if loc_res.strict_equals(a0) {
        if let Some((px, tags, non_str)) = wrap_locale_snooper(scope, a0) {
            loc_snoop = Some((tags, non_str));
            px
        } else {
            a0
        }
    } else {
        loc_res
    };
    if a1.is_null() {
        return Some((loc_arg, a1, None, loc_snoop));
    }
    let tz = resolve_tz(scope, global);
    let (options, recorded): (Local<v8::Object>, Option<Local<v8::Object>>) =
        if a1.is_undefined() || !a1.is_object() {
            let o = v8::Object::new(scope);
            set_prop_str(scope, o, "timeZone", &tz);
            (o, Some(o))
        } else if let Some(orig_opts) = as_obj(a1) {
            let (px, _, rec) = wrap_tz_options_proxy(scope, orig_opts, &tz, loc_snoop.is_some())?;
            (px, rec)
        } else {
            let o = v8::Object::new(scope);
            (o, Some(o))
        };
    Some((loc_arg, options.into(), recorded, loc_snoop))
}

webidl_cb!(fn cb_lang_list(scope, global, _, mut rv) {
    let list = lang_list_vec(scope, global);
    let arr = v8::Array::new(scope, list.len() as i32);
    for (i, s) in list.iter().enumerate() {
        let sv = v8_str(scope, s);
        arr.set_index(scope, i as u32, sv.into());
    }
    rv.set(arr.into());
});

webidl_cb!(fn cb_locale_arg(scope, global, args, mut rv) {
    let out = resolve_locale_arg(scope, global, args.get(0));
    rv.set(out);
});

// Direct native `v8::Function` dispatcher for all wrapped prototype methods &
// `Date.parse`, bypassing V8's `CallProxy` trap and per-call `argumentsList`
// JS Array allocation. `args.data()` = `[Int32(pack_data(slot, op)), orig_fn]`.
webidl_cb!(fn cb_method_direct(scope, args, mut rv) -> Option<()> {
    let meta = as_arr(args.data())?;
    let packed = idx_i32(scope, meta, 0)?;
    let orig_fn = idx_fn(scope, meta, 1)?;
    let op = unpack_op(packed);
    let this_v: Local<v8::Value> = args.this().into();

    // Zero-`global`, zero-`st` hot paths (direct `args.this()` / `args.get(i)`):
    match op {
        3 => {
            if let Ok(d) = Local::<v8::Date>::try_from(this_v) {
                let t = d.value_of();
                if t.is_nan() {
                    rv.set_double(f64::NAN);
                    return None;
                }
                if let Some(res) = fast_cached_tz_state(scope, |hm, tz_id| {
                    if hm {
                        Some(None)
                    } else {
                        tz_day_offset_lookup_id(tz_id, t).map(Some)
                    }
                })
                .flatten()
                {
                    match res {
                        None => rv_opt(&mut rv, orig_fn.call(scope, this_v, &[])),
                        Some(off) => rv.set_double(off),
                    }
                    return None;
                }
            }
        }
        8..=16 => {
            if let Ok(d) = Local::<v8::Date>::try_from(this_v) {
                let t = d.value_of();
                if t.is_nan() {
                    rv.set_double(f64::NAN);
                    return None;
                }
                if let Some(res) = fast_cached_tz_state(scope, |hm, tz_id| {
                    if hm {
                        Some(None)
                    } else {
                        tz_day_offset_lookup_id(tz_id, t).map(Some)
                    }
                })
                .flatten()
                {
                    match res {
                        None => rv_opt(&mut rv, orig_fn.call(scope, this_v, &[])),
                        Some(off) => {
                            rv.set_double(eval_local_getter_from_ms(op, t - off * 60000.0))
                        }
                    }
                    return None;
                }
            }
        }
        4..=6 => {
            if let Ok(d) = Local::<v8::Date>::try_from(this_v) {
                let t = d.value_of();
                if !t.is_finite() {
                    rv.set(istr(scope, b"Invalid Date").into());
                    return None;
                }
                let kind = match op {
                    5 => "date",
                    6 => "time",
                    _ => "all",
                };
                if let Some(hit) = with_fast_cached_entry(scope, |e| {
                    let off = tz_day_offset_lookup_id(e.tz_id, t)?;
                    let local_ms = t - off * 60_000.0;
                    if op == 5 {
                        format_zoned_fast_parts(local_ms, off, kind, None)
                    } else {
                        let tz_nm = tz_name_cache_lookup(e.tz_id, e.ui_lang_id, off)?;
                        format_zoned_fast_parts(local_ms, off, kind, Some(&tz_nm))
                    }
                })
                .flatten()
                {
                    rv.set(v8_str(scope, &hit).into());
                    return None;
                }
            }
        }
        17..=24 => {
            if this_v.is_date()
                && fast_cached_host_matches_tz(scope) == Some(true)
                && args.length() <= 4
            {
                let n = args.length().max(0) as usize;
                let undef: Local<v8::Value> = v8::undefined(scope).into();
                let mut stack = [undef; 4];
                for (i, s) in stack.iter_mut().take(n).enumerate() {
                    *s = args.get(i as i32);
                }
                rv_opt(&mut rv, orig_fn.call(scope, this_v, &stack[..n]));
                return None;
            }
        }
        29 => {
            // Number/BigInt.prototype.toLocaleString(locales?, options?)
            let alen = args.length();
            let a0 = args.get(0);
            if a0.is_string() {
                let fwd = [a0, args.get(1)];
                let slice = if alen >= 2 { &fwd[..] } else { &fwd[..1] };
                rv_opt(&mut rv, orig_fn.call(scope, this_v, slice));
                return None;
            }
            if a0.is_undefined()
                && let Some(loc_v) = fast_cached_default_locale_v8(scope)
            {
                let fwd = [loc_v.into(), args.get(1)];
                let slice = if alen >= 2 { &fwd[..] } else { &fwd[..1] };
                rv_opt(&mut rv, orig_fn.call(scope, this_v, slice));
                return None;
            }
        }
        30 => {
            // String.prototype.localeCompare(compareString, locales?, options?)
            let alen = args.length();
            let a0 = args.get(0);
            let a1 = args.get(1);
            if a1.is_string() {
                let fwd = [a0, a1, args.get(2)];
                let slice = if alen >= 3 { &fwd[..] } else { &fwd[..2] };
                rv_opt(&mut rv, orig_fn.call(scope, this_v, slice));
                return None;
            }
            if a1.is_undefined()
                && let Some(loc_v) = fast_cached_default_locale_v8(scope)
            {
                let fwd = [a0, loc_v.into(), args.get(2)];
                let slice = if alen >= 3 { &fwd[..] } else { &fwd[..2] };
                rv_opt(&mut rv, orig_fn.call(scope, this_v, slice));
                return None;
            }
        }
        31 => {
            // Date.parse(str)
            if args.length() >= 1 {
                let a0 = args.get(0);
                if fast_cached_host_matches_tz(scope) == Some(true) {
                    rv_opt(&mut rv, orig_fn.call(scope, this_v, &[a0]));
                    return None;
                }
                if let Ok(s0) = Local::<v8::String>::try_from(a0) {
                    let mut buf = [0u8; 96];
                    if let Some(ascii) = crate::dom_wrapper::v8_str_ascii_fast(scope, s0, &mut buf)
                        && is_explicit_tz_date_str(ascii)
                    {
                        rv_opt(&mut rv, orig_fn.call(scope, this_v, &[a0]));
                        return None;
                    }
                }
            }
        }
        32 => {
            // Intl.*.prototype.resolvedOptions()
            if let Some(res) = orig_fn.call(scope, this_v, &[]) {
                fix_intl_resolved_locale(scope, this_v, res);
                rv.set(res);
            }
            return None;
        }
        _ => {}
    }

    let slot = unpack_slot(packed);
    let global = scope.get_current_context().global(scope);
    let st = get_state_arr(scope, global, slot)?;

    match op {
        2 => {
            if let Some(res) = orig_fn.call(scope, this_v, &[]) {
                let is_explicit = as_obj(this_v)
                    .and_then(|to| {
                        let pk = dtf_explicit_tz_priv(scope);
                        to.get_private(scope, pk)
                    })
                    .is_some_and(|v| v.is_true());
                if !is_explicit
                    && let Some(obj) = as_obj(res)
                    && prop_str_lossy(scope, obj, "timeZone").as_deref() == Some("UTC")
                {
                    let tz = resolve_tz(scope, global);
                    set_prop_str(scope, obj, "timeZone", &tz);
                }
                rv.set(res);
            }
        }
        3..=24 => {
            if !this_v.is_date() {
                let n = (args.length().max(0) as usize).min(4);
                let undef: Local<v8::Value> = v8::undefined(scope).into();
                let mut stack = [undef; 4];
                for (i, s) in stack.iter_mut().take(n).enumerate() {
                    *s = args.get(i as i32);
                }
                rv_opt(&mut rv, orig_fn.call(scope, this_v, &stack[..n]));
                return None;
            }
            let date = as_obj(this_v)?;
            match op {
                3 => {
                    if host_matches_tz(scope, global, st) {
                        rv_opt(&mut rv, orig_fn.call(scope, this_v, &[]));
                    } else if let Some(m) = offset_minutes(scope, global, st, date) {
                        rv.set_double(m);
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
                    let (loc_arg, opt_arg, rec_opts, loc_snoop) =
                        build_locale_date_args_direct(scope, global, args.get(0), args.get(1))?;
                    if let Some(mut res) = orig_fn.call(scope, this_v, &[loc_arg, opt_arg]) {
                        if let Some((tags, non_str)) = loc_snoop
                            && let Some(dtf_ctor) = idx_obj(scope, st, ST_ORIG_DTF)
                            && locales_fell_back_to_default(scope, dtf_ctor, tags, non_str)
                        {
                            let dtag = default_locale_tag(scope, global);
                            let dv = v8_str(scope, &dtag);
                            let ro_v: Local<v8::Value> = rec_opts
                                .map(Into::into)
                                .unwrap_or_else(|| v8::undefined(scope).into());
                            if let Some(res2) = orig_fn.call(scope, this_v, &[dv.into(), ro_v]) {
                                res = res2;
                            }
                        }
                        rv.set(res);
                    }
                }
                8..=16 => {
                    if host_matches_tz(scope, global, st) {
                        rv_opt(&mut rv, orig_fn.call(scope, this_v, &[]));
                    } else {
                        let t = date_get_time(scope, date);
                        if t.is_nan() {
                            rv.set_double(f64::NAN);
                        } else if let Some(off) = offset_minutes_ms(scope, global, st, t) {
                            rv.set_double(eval_local_getter_from_ms(op, t - off * 60000.0));
                        }
                    }
                }
                17..=23 => {
                    let n = (args.length().max(0) as usize).min(4);
                    let undef: Local<v8::Value> = v8::undefined(scope).into();
                    let mut stack = [undef; 4];
                    for (i, s) in stack.iter_mut().take(n).enumerate() {
                        *s = args.get(i as i32);
                    }
                    if host_matches_tz(scope, global, st) {
                        rv_opt(&mut rv, orig_fn.call(scope, this_v, &stack[..n]));
                    } else {
                        let writes = SET_SPECS[(op - 17) as usize].1;
                        if let Some(t) = zoned_set_vals(scope, global, st, date, &stack[..n], writes)
                        {
                            rv.set_double(t);
                        }
                    }
                }
                24 => {
                    let a0 = args.get(0);
                    if host_matches_tz(scope, global, st) {
                        rv_opt(&mut rv, orig_fn.call(scope, this_v, &[a0]));
                    } else {
                        let mut y = a0.number_value(scope)?;
                        if (0.0..=99.0).contains(&y) {
                            y += 1900.0;
                        }
                        let yv: Local<v8::Value> = v8::Number::new(scope, y).into();
                        if let Some(t) = zoned_set_vals(scope, global, st, date, &[yv], &[0]) {
                            rv.set_double(t);
                        }
                    }
                }
                _ => {}
            }
        }
        29 => {
            let loc = resolve_locale_arg(scope, global, args.get(0));
            rv_opt(&mut rv, orig_fn.call(scope, this_v, &[loc, args.get(1)]));
        }
        30 => {
            let loc = resolve_locale_arg(scope, global, args.get(1));
            rv_opt(
                &mut rv,
                orig_fn.call(scope, this_v, &[args.get(0), loc, args.get(2)]),
            );
        }
        31 => {
            let s0 = args.get(0).to_string(scope)?;
            let ms = parse_date_in_tz(scope, global, st, s0.into());
            rv.set_double(ms);
        }
        _ => {}
    }
});

// Proxy trap dispatcher for constructors ONLY (keeps native stack frames &
// `class SubDate extends Date` `new.target` semantics):
//  0: DTF construct(target, args, newTarget)
//  1: DTF apply(target, thisArg, args)
// 25: Date construct(target, args, newTarget)
// 26: Date apply(target, thisArg, args)
// 27: Intl.* construct(target, args, newTarget)
// 28: Intl.* apply(target, thisArg, args)
webidl_cb!(fn cb_proxy_trap(scope, args, mut rv) -> Option<()> {
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let op = unpack_op(packed);

    if op == 25 {
        let target = args.get(0);
        let nt = args.get(2);
        let same_nt = nt.strict_equals(target)
            || Local::<v8::Proxy>::try_from(nt)
                .ok()
                .is_some_and(|p| p.get_target(scope).strict_equals(target));
        if same_nt
            && let (Ok(target_fn), Ok(arr)) = (
                Local::<v8::Function>::try_from(target),
                Local::<v8::Array>::try_from(args.get(1)),
            )
        {
            let len = arr.length();
            if len == 0 {
                if let Some(d) = v8::Date::new(scope, now_epoch_ms()) {
                    rv.set(d.into());
                    return None;
                }
            } else if len == 1 {
                let v0 = arr.get_index(scope, 0)?;
                if let Ok(n) = Local::<v8::Number>::try_from(v0) {
                    if let Some(d) = v8::Date::new(scope, ecmascript_time_clip(n.value())) {
                        rv.set(d.into());
                        return None;
                    }
                } else if let Ok(dv) = Local::<v8::Date>::try_from(v0) {
                    if let Some(d) = v8::Date::new(scope, ecmascript_time_clip(dv.value_of())) {
                        rv.set(d.into());
                        return None;
                    }
                } else if fast_cached_host_matches_tz(scope) == Some(true) {
                    rv_opt(&mut rv, target_fn.new_instance(scope, &[v0]));
                    return None;
                } else if let Ok(s0) = Local::<v8::String>::try_from(v0) {
                    let mut buf = [0u8; 96];
                    if let Some(ascii) = crate::dom_wrapper::v8_str_ascii_fast(scope, s0, &mut buf)
                        && is_explicit_tz_date_str(ascii)
                    {
                        rv_opt(&mut rv, target_fn.new_instance(scope, &[v0]));
                        return None;
                    }
                }
            } else if len <= 7 {
                let undef: Local<v8::Value> = v8::undefined(scope).into();
                let mut stack = [undef; 7];
                for (i, s) in stack.iter_mut().take(len as usize).enumerate() {
                    *s = arr.get_index(scope, i as u32)?;
                }
                if let Some(hm) = fast_cached_host_matches_tz(scope) {
                    if hm {
                        rv_opt(
                            &mut rv,
                            target_fn.new_instance(scope, &stack[..len as usize]),
                        );
                        return None;
                    }
                    let mut nums = [0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0];
                    let mut all_num = true;
                    for i in 0..len as usize {
                        if let Ok(n) = Local::<v8::Number>::try_from(stack[i]) {
                            nums[i] = n.value();
                        } else {
                            all_num = false;
                            break;
                        }
                    }
                    if all_num {
                        let yt = nums[0].trunc();
                        if !nums[0].is_nan() && (0.0..=99.0).contains(&yt) {
                            nums[0] = 1900.0 + yt;
                        }
                        let w = make_wall_utc(
                            nums[0], nums[1], nums[2], nums[3], nums[4], nums[5], nums[6],
                        );
                        let fast_t = fast_cached_tz_state(scope, |_, tz_id| {
                            let off1 = tz_day_offset_lookup_id(tz_id, w)?;
                            let t1 = w + off1 * 60000.0;
                            let off2 = tz_day_offset_lookup_id(tz_id, t1)?;
                            (off2 == off1).then_some(t1)
                        })
                        .flatten();
                        if let Some(t) = fast_t
                            && let Some(d) = v8::Date::new(scope, ecmascript_time_clip(t))
                        {
                            rv.set(d.into());
                            return None;
                        }
                    }
                }
            }
        }
    } else if op == 26 {
        let now_ms = now_epoch_ms();
        if let Some(hit) = with_fast_cached_entry(scope, |e| {
            let off = tz_day_offset_lookup_id(e.tz_id, now_ms)?;
            let tz_nm = tz_name_cache_lookup(e.tz_id, e.ui_lang_id, off)?;
            format_zoned_fast_parts(now_ms - off * 60_000.0, off, "all", Some(&tz_nm))
        })
        .flatten()
        {
            rv.set(v8_str(scope, &hit).into());
            return None;
        }
    }

    let slot = unpack_slot(packed);
    let global = scope.get_current_context().global(scope);
    let st = get_state_arr(scope, global, slot)?;

    match op {
        0 | 1 => {
            let is_ctor = op == 0;
            let target = args.get(0);
            let a = args.get(if is_ctor { 1 } else { 2 });
            let nt = if is_ctor { args.get(2) } else { target };
            let mut exp_box = None;
            let mut rec_opts = None;
            let mut loc_snoop = None;
            if let Some(arr) = as_arr(a) {
                let (eb, rec, ls) = bind_dtf_args(scope, global, arr)?;
                exp_box = eb;
                rec_opts = rec;
                loc_snoop = ls;
            }
            if let Some(mut res) = reflect_construct(scope, global, target, a, nt) {
                if let (Some((tags, non_str)), Ok(to)) =
                    (loc_snoop, Local::<v8::Object>::try_from(target))
                    && locales_fell_back_to_default(scope, to, tags, non_str)
                {
                    let dtag = default_locale_tag(scope, global);
                    let retry_a = v8::Array::new(scope, 2);
                    let dv = v8_str(scope, &dtag);
                    retry_a.set_index(scope, 0, dv.into());
                    let ro_v: Local<v8::Value> = rec_opts
                        .map(Into::into)
                        .unwrap_or_else(|| v8::undefined(scope).into());
                    retry_a.set_index(scope, 1, ro_v);
                    if let Some(res2) =
                        reflect_construct(scope, global, target, retry_a.into(), target)
                    {
                        if is_ctor
                            && let (Ok(r1), Ok(r2)) = (
                                Local::<v8::Object>::try_from(res),
                                Local::<v8::Object>::try_from(res2),
                            )
                            && let Some(proto) = r1.get_prototype(scope)
                        {
                            let _ = r2.set_prototype(scope, proto);
                        }
                        res = res2;
                    }
                }
                let explicit_tz = exp_box
                    .and_then(|b| b.get_index(scope, 0))
                    .is_some_and(|v| v.boolean_value(scope));
                if explicit_tz && let Some(ro) = as_obj(res) {
                    let pk = dtf_explicit_tz_priv(scope);
                    let tv = v8::Boolean::new(scope, true);
                    let _ = ro.set_private(scope, pk, tv.into());
                }
                rv.set(res);
            }
        }
        25 => {
            let target = args.get(0);
            let a = args.get(1);
            let nt = args.get(2);
            if let Some(arr) = as_arr(a) {
                if arr.length() == 1 && !host_matches_tz(scope, global, st) {
                    let v0 = arr
                        .get_index(scope, 0)
                        .unwrap_or_else(|| v8::undefined(scope).into());
                    if v0.is_date() {
                        rv_opt(&mut rv, reflect_construct(scope, global, target, a, nt));
                        return None;
                    }
                    let prim = to_primitive_default(scope, v0)?;
                    let t_arr = v8::Array::new(scope, 1);
                    if prim.is_string() {
                        let ms = parse_date_in_tz(scope, global, st, prim);
                        let mv = v8::Number::new(scope, ms);
                        t_arr.set_index(scope, 0, mv.into());
                    } else {
                        t_arr.set_index(scope, 0, prim);
                    }
                    rv_opt(&mut rv, reflect_construct(scope, global, target, t_arr.into(), nt));
                    return None;
                }
                if arr.length() >= 2 && !host_matches_tz(scope, global, st) {
                    let y_raw = arr
                        .get_index(scope, 0)
                        .unwrap_or_else(|| v8::undefined(scope).into());
                    let mut y = y_raw.number_value(scope)?;
                    let yt = y.trunc();
                    if !y.is_nan() && (0.0..=99.0).contains(&yt) {
                        y = 1900.0 + yt;
                    }
                    let mut vals = [y, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0];
                    let alen = (arr.length() as usize).min(7);
                    for (i, slot) in vals.iter_mut().enumerate().take(alen).skip(1) {
                        let iv = arr
                            .get_index(scope, i as u32)
                            .unwrap_or_else(|| v8::undefined(scope).into());
                        *slot = iv.number_value(scope)?;
                    }
                    let w = make_wall_utc(
                        vals[0], vals[1], vals[2], vals[3], vals[4], vals[5], vals[6],
                    );
                    let t = ecmascript_time_clip(local_wall_to_utc(scope, global, st, w));
                    let same_nt = nt.strict_equals(target)
                        || Local::<v8::Proxy>::try_from(nt)
                            .ok()
                            .is_some_and(|p| p.get_target(scope).strict_equals(target));
                    if same_nt && let Some(d) = v8::Date::new(scope, t) {
                        rv.set(d.into());
                        return None;
                    }
                    let t_arr = v8::Array::new(scope, 1);
                    let tv = v8::Number::new(scope, t);
                    t_arr.set_index(scope, 0, tv.into());
                    rv_opt(&mut rv, reflect_construct(scope, global, target, t_arr.into(), nt));
                    return None;
                }
            }
            rv_opt(&mut rv, reflect_construct(scope, global, target, a, nt));
        }
        26 => {
            if let Some(now) = v8::Date::new(scope, now_epoch_ms())
                && let Some(s) = format_zoned(scope, global, st, now.into(), "all")
            {
                rv.set(v8_str(scope, &s).into());
            }
        }
        27 | 28 => {
            let is_ctor = op == 27;
            let target = args.get(0);
            let this_arg = args.get(1);
            let a = args.get(if is_ctor { 1 } else { 2 });
            let nt = args.get(2);
            let mut loc_snoop = None;
            let mut orig_opts_val: Option<Local<v8::Value>> = None;
            let mut used_default = false;
            if let Some(arr) = as_arr(a) {
                let a0 = arr
                    .get_index(scope, 0)
                    .unwrap_or_else(|| v8::undefined(scope).into());
                orig_opts_val = arr.get_index(scope, 1);
                let loc = resolve_locale_arg(scope, global, a0);
                if loc.strict_equals(a0) {
                    if let Some((px, tags, non_str)) = wrap_locale_snooper(scope, a0) {
                        arr.set_index(scope, 0, px);
                        loc_snoop = Some((tags, non_str));
                    }
                } else {
                    arr.set_index(scope, 0, loc);
                    used_default = true;
                }
            }
            let first = if is_ctor {
                reflect_construct(scope, global, target, a, nt)
            } else {
                reflect_apply(scope, global, target, this_arg, a)
            };
            if let Some(mut res) = first {
                if let (Some((tags, non_str)), Ok(to)) =
                    (loc_snoop, Local::<v8::Object>::try_from(target))
                    && locales_fell_back_to_default(scope, to, tags, non_str)
                {
                    used_default = true;
                    let dtag = default_locale_tag(scope, global);
                    let retry_a = v8::Array::new(scope, 2);
                    let dv = v8_str(scope, &dtag);
                    retry_a.set_index(scope, 0, dv.into());
                    let opt_v = orig_opts_val.unwrap_or_else(|| v8::undefined(scope).into());
                    retry_a.set_index(scope, 1, opt_v);
                    let retry = if is_ctor {
                        reflect_construct(scope, global, target, retry_a.into(), target)
                    } else {
                        reflect_apply(scope, global, target, this_arg, retry_a.into())
                    };
                    if let Some(res2) = retry {
                        if is_ctor
                            && let (Ok(r1), Ok(r2)) = (
                                Local::<v8::Object>::try_from(res),
                                Local::<v8::Object>::try_from(res2),
                            )
                            && let Some(proto) = r1.get_prototype(scope)
                        {
                            let _ = r2.set_prototype(scope, proto);
                        }
                        res = res2;
                    }
                }
                if used_default {
                    let dtag = default_locale_tag(scope, global);
                    stamp_intl_default_locale(scope, res, &dtag);
                }
                rv.set(res);
            }
        }
        _ => {}
    }
});

fn make_carrier_handler<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ctor_name: &str,
    slot: i32,
    construct_op: i32,
    apply_op: i32,
) -> Option<Local<'s, v8::Object>> {
    let carrier = v8::Function::builder_raw(crate::webidl::core::v8_util::cb_noop)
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

fn wrap_method<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    proto: Local<'_, v8::Object>,
    name: &str,
    slot: i32,
    op: i32,
) -> Option<Local<'s, v8::Object>> {
    let orig = prop_fn(scope, proto, name)?;
    let orig_len = get_prop(scope, orig.into(), "length")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let meta = v8::Array::new(scope, 2);
    let pv = v8::Integer::new(scope, pack_data(slot, op));
    meta.set_index(scope, 0, pv.into());
    meta.set_index(scope, 1, orig.into());
    let wrapped = v8::Function::builder_raw(cb_method_direct)
        .data(meta.into())
        .length(orig_len)
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope)?;
    let nm = v8_str(scope, name);
    wrapped.set_name(nm);
    set_prop(scope, proto, name, wrapped.into());
    let _ = crate::webidl::core::v8_util::priv_call(
        scope,
        global,
        b"diting#g:markNative",
        &[wrapped.into(), orig.into()],
    );
    Some(orig.into())
}

pub fn install_intl_date_persona(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let is_child_realm =
        crate::webidl::iframe::iframe_context::top_global_for_child_global(scope, global).is_some();
    note_intl_persona_installed(scope, is_child_realm);
    if !is_child_realm {
        let ll_fn = mk_fn(scope, cb_lang_list, "__ditingLangList", 0, 0);
        let la_fn = mk_fn(scope, cb_locale_arg, "__ditingLocaleArg", 1, 0);
        def_hidden_prop(scope, global, "__ditingLangList", ll_fn.into());
        def_hidden_prop(scope, global, "__ditingLocaleArg", la_fn.into());
    }

    let Some(intl) = prop_obj(scope, global, "Intl") else {
        return;
    };
    let Some(orig_dtf) = prop_fn(scope, intl, "DateTimeFormat") else {
        return;
    };
    let Some(orig_date) = prop_fn(scope, global, "Date") else {
        return;
    };
    let Some(date_proto) = prop_obj(scope, orig_date.into(), "prototype") else {
        return;
    };

    let st = v8::Array::new(scope, 9);
    st.set_index(scope, ST_ORIG_DTF, orig_dtf.into());
    st.set_index(scope, ST_ORIG_DATE, orig_date.into());
    if let Some(host_off) = get_prop(scope, date_proto, "getTimezoneOffset") {
        st.set_index(scope, ST_HOST_OFF, host_off);
    }
    if let Some(orig_parse) = get_prop(scope, orig_date.into(), "parse") {
        st.set_index(scope, ST_ORIG_PARSE, orig_parse);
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
    if let Some(h) = make_carrier_handler(scope, "DateTimeFormat", slot, 0, 1)
        && let Some(wrapped) = v8::Proxy::new(scope, orig_dtf.into(), h)
    {
        set_prop(scope, intl, "DateTimeFormat", wrapped.into());
        set_proto_ctor(scope, orig_dtf.into(), wrapped.into());
        let _ = crate::webidl::core::v8_util::priv_call(
            scope,
            global,
            b"diting#g:markNative",
            &[wrapped.into(), orig_dtf.into()],
        );
    }
    if let Some(dtf_proto) = prop_obj(scope, orig_dtf.into(), "prototype") {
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

    // 3. Date.parse + Date Proxy
    let _ = wrap_method(scope, global, orig_date.into(), "parse", slot, 31);
    if let Some(h) = make_carrier_handler(scope, "Date", slot, 25, 26)
        && let Some(wrapped) = v8::Proxy::new(scope, orig_date.into(), h)
    {
        set_prop(scope, global, "Date", wrapped.into());
        set_proto_ctor(scope, orig_date.into(), wrapped.into());
        let _ = crate::webidl::core::v8_util::priv_call(
            scope,
            global,
            b"diting#g:markNative",
            &[wrapped.into(), orig_date.into()],
        );
    }

    // 4. Other 7 Intl.* constructors
    for &cname in INTL_CTORS {
        let Some(orig) = prop_fn(scope, intl, cname) else {
            continue;
        };
        if get_prop(scope, orig.into(), "prototype")
            .map(|v| v.is_undefined() || v.is_null())
            .unwrap_or(true)
        {
            continue;
        }
        if let Some(h) = make_carrier_handler(scope, cname, slot, 27, 28)
            && let Some(wrapped) = v8::Proxy::new(scope, orig.into(), h)
        {
            set_prop(scope, intl, cname, wrapped.into());
            set_proto_ctor(scope, orig.into(), wrapped.into());
            if let Some(proto) = prop_obj(scope, orig.into(), "prototype") {
                let _ = wrap_method(scope, global, proto, "resolvedOptions", slot, 32);
            }
            let _ = crate::webidl::core::v8_util::priv_call(
                scope,
                global,
                b"diting#g:markNative",
                &[wrapped.into(), orig.into()],
            );
        }
    }

    // 5. Number / BigInt / String locale methods
    for ctor_name in ["Number", "BigInt"] {
        if let Some(ctor) = prop_obj(scope, global, ctor_name)
            && let Some(proto) = prop_obj(scope, ctor, "prototype")
        {
            let _ = wrap_method(scope, global, proto, "toLocaleString", slot, 29);
        }
    }
    if let Some(ctor) = prop_obj(scope, global, "String")
        && let Some(proto) = prop_obj(scope, ctor, "prototype")
    {
        let _ = wrap_method(scope, global, proto, "localeCompare", slot, 30);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::webidl::core::v8_util::{TEST_INTL_GEN_LOCK, priv_delete, priv_set};
    use diting_runtime::vm::{SharedIsolate, Vm};

    fn boot_intl_vm() -> Vm {
        let mut vm = Vm::new();
        let _realm = crate::attach_realm_state(&mut vm);
        crate::set_dom_tree(&mut vm, Some(diting_dom::DomTree::new()));
        vm.with_scope(|scope| {
            crate::dom_wrapper::sync_isolate_fast_ptrs(scope);
            let global = scope.get_current_context().global(scope);
            install_intl_date_persona(scope, global);
        });
        vm
    }

    #[test]
    fn intl_date_cache_hits_and_invalidates_on_tz_locale_lang_changes() {
        let _guard = TEST_INTL_GEN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut vm = boot_intl_vm();
        // Pin UTC first: 2026-01-15T12:00:00Z -> getHours() === 12
        vm.with_scope(|scope| {
            let g = scope.get_current_context().global(scope);
            let v = v8_str(scope, "UTC");
            priv_set(scope, g, b"diting#g:tz", v.into());
        });
        assert_eq!(
            vm.eval_string("new Date(Date.UTC(2026, 0, 15, 12, 30, 0)).getHours()")
                .unwrap(),
            "12"
        );
        // Second call hits the per-thread persona cache cleanly.
        vm.with_scope(|scope| {
            assert!(
                fast_cached_host_matches_tz(scope).is_some(),
                "host_matches_tz must be cached after first Date getter call"
            );
        });
        assert_eq!(
            vm.eval_string("new Date(Date.UTC(2026, 0, 15, 12, 30, 0)).getMinutes()")
                .unwrap(),
            "30"
        );

        // Immediately switch tz to Asia/Tokyo (+9): cache MUST invalidate on the very next call.
        vm.with_scope(|scope| {
            let g = scope.get_current_context().global(scope);
            let v = v8_str(scope, "Asia/Tokyo");
            priv_set(scope, g, b"diting#g:tz", v.into());
            assert_eq!(
                fast_cached_host_matches_tz(scope),
                None,
                "changing diting#g:tz must immediately invalidate cached host_matches_tz"
            );
        });
        assert_eq!(
            vm.eval_string("new Date(Date.UTC(2026, 0, 15, 12, 30, 0)).getHours()")
                .unwrap(),
            "21"
        );
        assert_eq!(
            vm.eval_string("Intl.DateTimeFormat().resolvedOptions().timeZone")
                .unwrap(),
            "Asia/Tokyo"
        );

        // Switch tz to America/New_York (-5 in January): 12:00Z -> 07:00
        vm.with_scope(|scope| {
            let g = scope.get_current_context().global(scope);
            let v = v8_str(scope, "America/New_York");
            priv_set(scope, g, b"diting#g:tz", v.into());
        });
        assert_eq!(
            vm.eval_string("new Date(Date.UTC(2026, 0, 15, 12, 30, 0)).getHours()")
                .unwrap(),
            "7"
        );

        // Delete tz override and switch lang to ja-JP -> derives Asia/Tokyo (+9) and ja-JP locale.
        vm.with_scope(|scope| {
            let g = scope.get_current_context().global(scope);
            priv_delete(scope, g, b"diting#g:tz");
            let lv = v8_str(scope, "ja-JP");
            priv_set(scope, g, b"diting#g:lang", lv.into());
        });
        assert_eq!(
            vm.eval_string("new Date(Date.UTC(2026, 0, 15, 12, 30, 0)).getHours()")
                .unwrap(),
            "21"
        );
        assert_eq!(
            vm.eval_string("new Intl.NumberFormat().resolvedOptions().locale")
                .unwrap(),
            "ja-JP"
        );

        // Pin locale override -> immediately visible in Intl.NumberFormat and toLocaleString.
        vm.with_scope(|scope| {
            let g = scope.get_current_context().global(scope);
            let loc = v8_str(scope, "de_DE");
            priv_set(scope, g, b"diting#g:locale", loc.into());
        });
        assert_eq!(
            vm.eval_string("new Intl.NumberFormat().resolvedOptions().locale")
                .unwrap(),
            "de-DE"
        );
        assert_eq!(
            vm.eval_string("(1234.5).toLocaleString()").unwrap(),
            "1.234,5"
        );

        // Delete locale override -> reverts immediately to ja-JP.
        vm.with_scope(|scope| {
            let g = scope.get_current_context().global(scope);
            priv_delete(scope, g, b"diting#g:locale");
        });
        assert_eq!(
            vm.eval_string("new Intl.NumberFormat().resolvedOptions().locale")
                .unwrap(),
            "ja-JP"
        );

        // Verify `Date` setters, `new Date(...)` (0, 1, multi-arg), and Date subclassing.
        assert_eq!(
            vm.eval_string(concat!(
                "(() => {\n",
                "  const d = new Date(2026, 0, 15, 9, 5, 0);\n",
                "  d.setHours(14, 22);\n",
                "  class SubDate extends Date {}\n",
                "  const sd = new SubDate(Date.UTC(2026, 0, 15, 0, 0, 0));\n",
                "  return [d.getFullYear(), d.getMonth(), d.getDate(), d.getHours(), d.getMinutes(), sd instanceof SubDate].join(',');\n",
                "})()"
            ))
            .unwrap(),
            "2026,0,15,14,22,true"
        );
    }

    #[test]
    fn intl_date_cache_isolates_shared_isolate_realms() {
        let _guard = TEST_INTL_GEN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let shared = SharedIsolate::new();
        let mut vm1 = Vm::new_in_shared_isolate(shared.clone());
        let mut vm2 = Vm::new_in_shared_isolate(shared);
        let _r1 = crate::attach_realm_state(&mut vm1);
        let _r2 = crate::attach_realm_state(&mut vm2);
        crate::set_dom_tree(&mut vm1, Some(diting_dom::DomTree::new()));
        crate::set_dom_tree(&mut vm2, Some(diting_dom::DomTree::new()));

        vm1.with_scope(|scope| {
            let g = scope.get_current_context().global(scope);
            install_intl_date_persona(scope, g);
            let tz = v8_str(scope, "UTC");
            priv_set(scope, g, b"diting#g:tz", tz.into());
        });
        vm2.with_scope(|scope| {
            let g = scope.get_current_context().global(scope);
            install_intl_date_persona(scope, g);
            let tz = v8_str(scope, "Asia/Tokyo");
            priv_set(scope, g, b"diting#g:tz", tz.into());
        });

        for _ in 0..3 {
            assert_eq!(
                vm1.eval_string("new Date(Date.UTC(2026, 0, 15, 10, 0, 0)).getHours()")
                    .unwrap(),
                "10"
            );
            assert_eq!(
                vm2.eval_string("new Date(Date.UTC(2026, 0, 15, 10, 0, 0)).getHours()")
                    .unwrap(),
                "19"
            );
        }
    }

    #[test]
    fn intl_date_wave15b_fast_paths_dst_edge_cases_and_bench() {
        let _guard = TEST_INTL_GEN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut vm = boot_intl_vm();
        // Verify pure-Rust civil_from_ms & make_wall_utc across leap years, pre-epoch, and extremes.
        for &(yr, mo, dy, wd, hr, mi, se, ms) in &[
            (1970i64, 0i64, 1i64, 4i64, 0i64, 0i64, 0i64, 0i64),
            (1969, 11, 31, 3, 23, 59, 59, 999),
            (2000, 1, 29, 2, 12, 34, 56, 789),
            (1900, 2, 1, 4, 0, 0, 0, 0),
            (2024, 1, 29, 4, 8, 9, 10, 11),
            (2026, 9, 4, 0, 13, 6, 7, 0),
        ] {
            let t = make_wall_utc(
                yr as f64, mo as f64, dy as f64, hr as f64, mi as f64, se as f64, ms as f64,
            );
            assert_eq!(civil_from_ms(t), (yr, mo, dy, wd, hr, mi, se, ms));
        }
        assert!(ecmascript_time_clip(f64::NAN).is_nan());
        assert!(ecmascript_time_clip(f64::INFINITY).is_nan());
        assert!(ecmascript_time_clip(8.64e15 + 1.0).is_nan());
        assert_eq!(ecmascript_time_clip(-0.0).to_bits(), 0.0f64.to_bits());

        // Test DST transition days in America/New_York (2026-03-08 spring forward, 2026-11-01 fall back).
        vm.with_scope(|scope| {
            let g = scope.get_current_context().global(scope);
            let tz = v8_str(scope, "America/New_York");
            priv_set(scope, g, b"diting#g:tz", tz.into());
        });
        let res = vm
            .eval_string(
                r#"
                (() => {
                    // Before & after US spring-forward (2026-03-08 07:00Z = 02:00 EST -> 03:00 EDT)
                    const preSpring = new Date(Date.UTC(2026, 2, 8, 6, 30, 0));
                    const postSpring = new Date(Date.UTC(2026, 2, 8, 7, 30, 0));
                    if (preSpring.getTimezoneOffset() !== 300 || preSpring.getHours() !== 1) throw new Error('preSpring');
                    if (postSpring.getTimezoneOffset() !== 240 || postSpring.getHours() !== 3) throw new Error('postSpring');
                    // Before & after US fall-back (2026-11-01 06:00Z = 02:00 EDT -> 01:00 EST)
                    const preFall = new Date(Date.UTC(2026, 10, 1, 5, 30, 0));
                    const postFall = new Date(Date.UTC(2026, 10, 1, 6, 30, 0));
                    if (preFall.getTimezoneOffset() !== 240 || preFall.getHours() !== 1) throw new Error('preFall');
                    if (postFall.getTimezoneOffset() !== 300 || postFall.getHours() !== 1) throw new Error('postFall');
                    // NaN & new Date(Date) & new Date() & 2-digit year
                    const inv = new Date(NaN);
                    if (!Number.isNaN(inv.getTime()) || !Number.isNaN(inv.getTimezoneOffset()) || !Number.isNaN(inv.getHours())) {
                        throw new Error('NaN date mismatch');
                    }
                    const d0 = new Date();
                    const d1 = new Date(d0);
                    if (d0.getTime() !== d1.getTime()) throw new Error('Date copy mismatch');
                    const d2 = new Date(98, 6, 4, 9, 0, 0);
                    if (d2.getFullYear() !== 1998 || d2.getHours() !== 9) throw new Error('2-digit year mismatch');
                    return 'ok';
                })()
                "#,
            )
            .unwrap();
        assert_eq!(res, "ok");

        // Micro-benchmark: 20,000 Date constructions + getters + getTimezoneOffset under TZ override.
        let t0 = std::time::Instant::now();
        let b = vm
            .eval_string(
                r#"
                (() => {
                    let acc = 0;
                    const base = Date.UTC(2026, 5, 15, 12, 0, 0);
                    for (let i = 0; i < 20000; i++) {
                        const d = new Date(base + (i & 1023) * 1000);
                        acc += d.getHours() + d.getMinutes() + d.getTimezoneOffset();
                    }
                    return acc > 0 ? 'ok' : 'bad';
                })()
                "#,
            )
            .unwrap();
        let dt = t0.elapsed();
        assert_eq!(b, "ok");
        eprintln!("wave15b_intl_date_20k_override: elapsed={dt:?}");
    }

    #[test]
    fn wave17b_intl_date_direct_methods_512_day_cache_and_bench() {
        let _guard = TEST_INTL_GEN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut vm = boot_intl_vm();
        vm.with_scope(|scope| {
            let g = scope.get_current_context().global(scope);
            let tz = v8_str(scope, "America/New_York");
            priv_set(scope, g, b"diting#g:tz", tz.into());
            let loc = v8_str(scope, "en-US");
            priv_set(scope, g, b"diting#g:lang", loc.into());
        });

        // Verify direct native method invariants (length, name, non-constructible, toString/toDateString/toTimeString,
        // Date.parse, Number.toLocaleString, String.localeCompare, 90-day multi-month range).
        let ok = vm
            .eval_string(
                r#"
                (() => {
                    if (Date.prototype.getHours.name !== 'getHours') throw new Error('name');
                    if (Date.prototype.getHours.length !== 0) throw new Error('len getHours');
                    if (Date.prototype.setHours.length !== 4) throw new Error('len setHours');
                    if (Date.parse.length !== 1) throw new Error('len parse');
                    let threw = false;
                    try { new Date.prototype.getHours(); } catch (e) { threw = e instanceof TypeError; }
                    if (!threw) throw new Error('method must not be constructible');

                    const d = new Date(Date.UTC(2026, 0, 5, 17, 4, 9));
                    if (d.toDateString() !== 'Mon Jan 05 2026') throw new Error('toDateString: ' + d.toDateString());
                    if (!d.toTimeString().startsWith('12:04:09 GMT-0500 (')) throw new Error('toTimeString: ' + d.toTimeString());
                    if (!d.toString().startsWith('Mon Jan 05 2026 12:04:09 GMT-0500 (')) throw new Error('toString: ' + d.toString());
                    if (Date.parse('2026-01-05T17:04:09Z') !== d.getTime()) throw new Error('Date.parse Z');
                    if ((12345.5).toLocaleString() !== '12,345.5') throw new Error('num toLocaleString');
                    if ((12345.5).toLocaleString('de-DE') !== '12.345,5') throw new Error('num de-DE');
                    if ('a'.localeCompare('b') >= 0) throw new Error('localeCompare');
                    return 'ok';
                })()
                "#,
            )
            .unwrap();
        assert_eq!(ok, "ok");

        // Microbenchmark: 90-day multi-month Perf-Dashboard workload (previously 0% hit rate on 8-slot cache!).
        let t0 = std::time::Instant::now();
        let b = vm
            .eval_string(
                r#"
                (() => {
                    const base = Date.UTC(2026, 4, 1, 12, 0, 0);
                    let acc = 0;
                    for (let r = 0; r < 100; r++) {
                        for (let day = 0; day < 90; day++) {
                            const d = new Date(base + day * 86400000);
                            acc += d.getFullYear() + d.getMonth() + d.getDate() + d.getHours() + d.getTimezoneOffset();
                            acc += d.toDateString().length + d.toTimeString().length;
                        }
                    }
                    return acc > 0 ? 'ok' : 'bad';
                })()
                "#,
            )
            .unwrap();
        let elapsed = t0.elapsed();
        assert_eq!(b, "ok");
        eprintln!("wave17b_intl_date_90day_x100_direct: elapsed={elapsed:?}");
    }
}
