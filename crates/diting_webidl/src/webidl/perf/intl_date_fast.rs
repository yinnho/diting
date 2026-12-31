//! Pure-Rust ECMA-262 date math, per-day/name TZ offset caches, and
//! zero-`CallbackScope` / zero-TLS `Date.prototype` local getter entries.
//!
//! Split partner of `intl_date.rs` and `intl_date_helpers.rs`.

use std::cell::RefCell;
use v8::{self, Local};

use super::{fast_cached_tz_state, resolve_tz_and_id_from_cache};
use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{as_obj, idx_fn, intl_persona_gen, prop_fn, webidl_cb};
use crate::webidl::fetch::blob_form::{get_prop, set_prop, v8_str};

pub(crate) const PRIV_INTL_STATE: &[u8] = b"diting#g:intlState";
pub(crate) const ST_HOST_OFF: u32 = 2;

// ---------------------------------------------------------------------------
// Pure-Rust ECMA-262 Date math & interval-verified per-day TZ offset cache
// ---------------------------------------------------------------------------

#[inline]
pub(crate) fn now_epoch_ms() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_millis() as f64)
}

#[inline]
pub(crate) fn ecmascript_time_clip(t: f64) -> f64 {
    if !t.is_finite() || t.abs() > 8.64e15 {
        return f64::NAN;
    }
    let tr = t.trunc();
    if tr == 0.0 { 0.0 } else { tr }
}

#[inline]
fn days_from_civil(y: i64, m_1_12: i64, d: i64) -> i64 {
    let y = y - i64::from(m_1_12 <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (m_1_12 + if m_1_12 > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Unclipped ECMA-262 `MakeDate(MakeDay(yr, mo_0, dy), MakeTime(hr, mi, se, ms))`.
#[inline]
pub(crate) fn make_wall_utc(
    yr: f64,
    mo_0: f64,
    dy: f64,
    hr: f64,
    mi: f64,
    se: f64,
    ms: f64,
) -> f64 {
    if !(yr.is_finite()
        && mo_0.is_finite()
        && dy.is_finite()
        && hr.is_finite()
        && mi.is_finite()
        && se.is_finite()
        && ms.is_finite())
    {
        return f64::NAN;
    }
    if yr.abs() > 1e8 || mo_0.abs() > 1e9 || dy.abs() > 1e10 {
        return f64::NAN;
    }
    let y = yr.trunc() as i64;
    let m = mo_0.trunc() as i64;
    let y_adj = y + m.div_euclid(12);
    let m_1_12 = m.rem_euclid(12) + 1;
    let day = days_from_civil(y_adj, m_1_12, 1) + (dy.trunc() as i64) - 1;
    (day as f64) * 86_400_000.0
        + hr.trunc() * 3_600_000.0
        + mi.trunc() * 60_000.0
        + se.trunc() * 1_000.0
        + ms.trunc()
}

/// Decompose finite epoch ms into `(year, month_0_11, day_1_31, weekday_0_6, hour, min, sec, ms)`.
#[inline]
pub(crate) fn civil_from_ms(ms: f64) -> (i64, i64, i64, i64, i64, i64, i64, i64) {
    let t = ms.trunc() as i64;
    let days = t.div_euclid(86_400_000);
    let rem = t.rem_euclid(86_400_000);
    let hour = rem / 3_600_000;
    let min = (rem / 60_000) % 60;
    let sec = (rem / 1_000) % 60;
    let milli = rem % 1_000;
    let weekday = (days + 4).rem_euclid(7);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m_1_12 = mp + if mp < 10 { 3 } else { -9 };
    let year = y + i64::from(m_1_12 <= 2);
    (year, m_1_12 - 1, d, weekday, hour, min, sec, milli)
}

#[inline]
pub(crate) fn eval_local_getter_i32(op: i32, local_ms: f64) -> i32 {
    let (yr, mo, dy, wd, hr, mi, se, ms) = civil_from_ms(local_ms);
    match op {
        8 => yr as i32,
        9 => mo as i32,
        10 => dy as i32,
        11 => wd as i32,
        12 => hr as i32,
        13 => mi as i32,
        14 => se as i32,
        15 => ms as i32,
        16 => (yr - 1900) as i32,
        _ => 0,
    }
}

#[inline]
pub(crate) fn eval_local_getter_from_ms(op: i32, local_ms: f64) -> f64 {
    if !local_ms.is_finite() {
        return f64::NAN;
    }
    if (8..=16).contains(&op) {
        eval_local_getter_i32(op, local_ms) as f64
    } else {
        f64::NAN
    }
}

const TZ_DAY_SLOTS: usize = 512;

#[derive(Clone, Copy)]
struct TzDayEntry {
    tz_id: u32,
    day: i64,
    offset_min: f64,
}

const EMPTY_TZ_DAY: TzDayEntry = TzDayEntry {
    tz_id: 0,
    day: i64::MIN,
    offset_min: 0.0,
};

#[derive(Default)]
struct TzNameEntry {
    tz_id: u32,
    ui_lang_id: u32,
    offset_min_i32: i32,
    name: String,
    valid: bool,
}

#[derive(Default)]
struct TzNameCache {
    slots: [TzNameEntry; 8],
    next: usize,
}

thread_local! {
    static TZ_ID_INTERN: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    static TZ_DAY_CACHE: RefCell<Box<[TzDayEntry; TZ_DAY_SLOTS]>> =
        RefCell::new(Box::new([EMPTY_TZ_DAY; TZ_DAY_SLOTS]));
    static TZ_NAME_CACHE: RefCell<TzNameCache> = RefCell::new(TzNameCache::default());
}

/// Intern a timezone or UI-language string into a non-zero `u32` ID for O(1)
/// zero-allocation direct-mapped cache keys.
pub(crate) fn intern_str_id(s: &str) -> u32 {
    TZ_ID_INTERN.with(|cell| {
        let mut list = cell.borrow_mut();
        if let Some(pos) = list.iter().position(|x| x == s) {
            return (pos + 1) as u32;
        }
        if list.len() >= 1024 {
            list.clear();
        }
        list.push(s.to_string());
        list.len() as u32
    })
}

#[inline]
pub(crate) fn tz_day_bucket(ms: f64) -> Option<i64> {
    if !ms.is_finite() || ms.abs() > 8.64e15 {
        return None;
    }
    Some((ms.trunc() as i64).div_euclid(86_400_000))
}

#[inline]
pub(crate) fn tz_day_offset_lookup_id(tz_id: u32, ms: f64) -> Option<f64> {
    if tz_id == 0 {
        return None;
    }
    let day = tz_day_bucket(ms)?;
    let idx = (day as usize) & (TZ_DAY_SLOTS - 1);
    TZ_DAY_CACHE.with(|c| {
        let e = c.borrow()[idx];
        (e.tz_id == tz_id && e.day == day).then_some(e.offset_min)
    })
}

#[inline]
pub(crate) fn tz_day_offset_store_scope(
    scope: &v8::PinScope<'_, '_>,
    tz_id: u32,
    day: i64,
    offset_min: f64,
) {
    let _ = crate::dom_wrapper::with_intl_fast_iso_mut(scope, |st| {
        st.store_day_offset(tz_id, day, offset_min);
    });
    tz_day_offset_store_id(tz_id, day, offset_min);
}

#[inline]
pub(crate) fn tz_day_offset_store_id(tz_id: u32, day: i64, offset_min: f64) {
    if tz_id == 0 {
        return;
    }
    let idx = (day as usize) & (TZ_DAY_SLOTS - 1);
    TZ_DAY_CACHE.with(|c| {
        c.borrow_mut()[idx] = TzDayEntry {
            tz_id,
            day,
            offset_min,
        };
    });
}

#[inline]
pub(crate) fn tz_name_cache_lookup(tz_id: u32, ui_lang_id: u32, offset_min: f64) -> Option<String> {
    let off_i = offset_min.round() as i32;
    TZ_NAME_CACHE.with(|cell| {
        let c = cell.borrow();
        for e in &c.slots {
            if e.valid
                && e.tz_id == tz_id
                && e.ui_lang_id == ui_lang_id
                && e.offset_min_i32 == off_i
            {
                return Some(e.name.clone());
            }
        }
        None
    })
}

pub(crate) fn tz_name_cache_store(tz_id: u32, ui_lang_id: u32, offset_min: f64, name: &str) {
    let off_i = offset_min.round() as i32;
    TZ_NAME_CACHE.with(|cell| {
        let mut c = cell.borrow_mut();
        for e in &mut c.slots {
            if e.valid
                && e.tz_id == tz_id
                && e.ui_lang_id == ui_lang_id
                && e.offset_min_i32 == off_i
            {
                e.name.clear();
                e.name.push_str(name);
                return;
            }
        }
        let idx = c.next & 7;
        c.next = c.next.wrapping_add(1);
        c.slots[idx] = TzNameEntry {
            tz_id,
            ui_lang_id,
            offset_min_i32: off_i,
            name: name.to_string(),
            valid: true,
        };
    });
}

/// Fast ASCII parser for `en-US` `hourCycle: "h23"` formatted datetime
/// `"MM/DD/YYYY, HH:MM:SS"` (exact 20 bytes), returning `(yr, mo, dy, hr, mi, se)`.
#[inline]
pub(crate) fn parse_dtf_us_datetime(s: &str) -> Option<(f64, f64, f64, f64, f64, f64)> {
    let b = s.as_bytes();
    if b.len() != 20
        || b[2] != b'/'
        || b[5] != b'/'
        || b[10] != b','
        || b[11] != b' '
        || b[14] != b':'
        || b[17] != b':'
    {
        return None;
    }
    let d2 = |i: usize| -> Option<u32> {
        let (a, c) = (b[i], b[i + 1]);
        (a.is_ascii_digit() && c.is_ascii_digit())
            .then(|| ((a - b'0') as u32) * 10 + (c - b'0') as u32)
    };
    let mo = d2(0)? as f64;
    let dy = d2(3)? as f64;
    let yr = (d2(6)? * 100 + d2(8)?) as f64;
    let mut hr = d2(12)? as f64;
    if hr == 24.0 {
        hr = 0.0;
    }
    let mi = d2(15)? as f64;
    let se = d2(18)? as f64;
    Some((yr, mo, dy, hr, mi, se))
}

/// Pure-Rust `Date.prototype.{toString,toDateString,toTimeString}` formatter
/// for 4-digit years (`1000..=9999`), avoiding 2× `Intl.DateTimeFormat` +
/// `formatToParts` allocations on every call.
pub(crate) fn format_zoned_fast_parts(
    local_ms: f64,
    off_min: f64,
    kind: &str,
    tz_name: Option<&str>,
) -> Option<String> {
    const WDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let (yr, mo, dy, wd, hr, mi, se, _) = civil_from_ms(local_ms);
    if !(1000..=9999).contains(&yr) {
        return None;
    }
    let wday = WDAYS[wd as usize];
    let mon = MONTHS[mo as usize];
    if kind == "date" {
        return Some(format!("{wday} {mon} {dy:02} {yr}"));
    }
    let tz_nm = tz_name?;
    let gmt_min = -(off_min.round() as i64);
    let mut off_buf = *b"GMT+0000";
    let off_s: &str = if gmt_min == 0 {
        "GMT+0000"
    } else {
        let (abs, sign) = (
            gmt_min.unsigned_abs(),
            if gmt_min > 0 { b'+' } else { b'-' },
        );
        let (hh, mm) = ((abs / 60) as u8, (abs % 60) as u8);
        off_buf[3] = sign;
        off_buf[4] = b'0' + hh / 10;
        off_buf[5] = b'0' + hh % 10;
        off_buf[6] = b'0' + mm / 10;
        off_buf[7] = b'0' + mm % 10;
        // SAFETY: All 8 bytes are ASCII.
        unsafe { std::str::from_utf8_unchecked(&off_buf) }
    };
    if kind == "time" {
        Some(format!("{hr:02}:{mi:02}:{se:02} {off_s} ({tz_nm})"))
    } else {
        Some(format!(
            "{wday} {mon} {dy:02} {yr} {hr:02}:{mi:02}:{se:02} {off_s} ({tz_nm})"
        ))
    }
}

// ---------------------------------------------------------------------------
// Zero-CallbackScope / zero-TLS / zero-Array `Date.prototype` local getters
// ---------------------------------------------------------------------------

fn host_day_offset_cache_probe(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    st: Local<v8::Array>,
    t: f64,
) -> Option<f64> {
    let day = tz_day_bucket(t)?;
    let tz_id = resolve_tz_and_id_from_cache(scope, global);
    let host_off = idx_fn(scope, st, ST_HOST_OFF)?;
    let day_start = (day as f64) * 86_400_000.0;
    let day_end = day_start + 86_399_999.0;
    let p1 = v8::Date::new(scope, day_start)?;
    let p2 = v8::Date::new(scope, day_end)?;
    let o1 = host_off
        .call(scope, p1.into(), &[])
        .and_then(|v| v.number_value(scope))?;
    let o2 = host_off
        .call(scope, p2.into(), &[])
        .and_then(|v| v.number_value(scope))?;
    if o1.is_finite() && o1 == o2 {
        let norm = if o1 == 0.0 { 0.0 } else { o1 };
        tz_day_offset_store_scope(scope, tz_id, day, norm);
        return Some(norm);
    }
    None
}

/// Zero-`CallbackScope`, zero-`OWNER`-TLS, zero-`Object::Get(u32)` fast entry
/// for all 10 `Date.prototype` local numeric getters (`getTimezoneOffset`,
/// `getFullYear`..`getMilliseconds`, `getYear`). `args.data()` is `orig_fn`
/// directly (no `meta` JS Array).
#[cfg_attr(not(debug_assertions), inline(always))]
fn date_fast_get_entry<const OP: i32>(info: &v8::FunctionCallbackInfo) {
    let parts = info.get_parts();
    let args = v8::FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let this_v: Local<v8::Value> = args.this().into();
    if let Ok(d) = Local::<v8::Date>::try_from(this_v) {
        let t = d.value_of();
        if let Some(day) = tz_day_bucket(t) {
            let epoch = intl_persona_gen();
            // SAFETY: `parts.isolate` is the active V8 isolate for this callback.
            let iso = unsafe { v8::Isolate::ref_from_raw_isolate_ptr_unchecked(&parts.isolate) };
            if let Some(Some(off)) = crate::dom_wrapper::with_intl_fast_iso(iso, |st| {
                if st.epoch == epoch && !st.child_override && st.host_matches_tz.is_some() {
                    st.lookup_day_offset(st.tz_id, day)
                } else {
                    None
                }
            }) {
                let mut rv = v8::ReturnValue::<v8::Value>::from_function_callback_info(info);
                if OP == 3 {
                    if off.fract() == 0.0 && (-1_000_000.0..=1_000_000.0).contains(&off) {
                        rv.set_int32(off as i32);
                        return;
                    }
                } else {
                    let local_ms = t - off * 60000.0;
                    if local_ms.is_finite() {
                        rv.set_int32(eval_local_getter_i32(OP, local_ms));
                        return;
                    }
                }
            }
        }
    }
    date_get_slow(info, OP);
}

#[inline(never)]
fn date_get_slow(info: &v8::FunctionCallbackInfo, op: i32) {
    let mut rv = v8::ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe cb_scope, info);
    let scope = cb_scope;
    let parts = info.get_parts();
    let args = v8::FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let Ok(orig_fn) = Local::<v8::Function>::try_from(args.data()) else {
        return;
    };
    let this_v: Local<v8::Value> = args.this().into();
    if !this_v.is_date() {
        rv_opt(&mut rv, orig_fn.call(scope, this_v, &[]));
        return;
    }
    let Some(date) = as_obj(this_v) else {
        return;
    };
    let t = super::super::intl_date::date_get_time(scope, date);
    if t.is_nan() {
        rv.set_double(f64::NAN);
        return;
    }
    if let Some(res) = fast_cached_tz_state(scope, |hm, tz_id| {
        if let Some(off) = tz_day_offset_lookup_id(tz_id, t) {
            Some(Some((tz_id, off)))
        } else if hm {
            Some(None)
        } else {
            None
        }
    })
    .flatten()
    {
        match res {
            Some((tz_id, off)) => {
                if let Some(day) = tz_day_bucket(t) {
                    let _ = crate::dom_wrapper::with_intl_fast_iso_mut(scope, |st| {
                        st.store_day_offset(tz_id, day, off);
                    });
                }
                rv.set_double(if op == 3 {
                    off
                } else {
                    eval_local_getter_from_ms(op, t - off * 60000.0)
                });
            }
            None => {
                let global = scope.get_current_context().global(scope);
                if let Some(st) =
                    crate::webidl::core::v8_util::priv_get_arr(scope, global, PRIV_INTL_STATE)
                    && let Some(off) = host_day_offset_cache_probe(scope, global, st, t)
                {
                    rv.set_double(if op == 3 {
                        off
                    } else {
                        eval_local_getter_from_ms(op, t - off * 60000.0)
                    });
                    return;
                }
                rv_opt(&mut rv, orig_fn.call(scope, this_v, &[]));
            }
        }
        return;
    }
    let global = scope.get_current_context().global(scope);
    let Some(st) = crate::webidl::core::v8_util::priv_get_arr(scope, global, PRIV_INTL_STATE)
    else {
        rv_opt(&mut rv, orig_fn.call(scope, this_v, &[]));
        return;
    };
    if super::super::intl_date::host_matches_tz(scope, global, st) {
        if let Some(off) = host_day_offset_cache_probe(scope, global, st, t) {
            rv.set_double(if op == 3 {
                off
            } else {
                eval_local_getter_from_ms(op, t - off * 60000.0)
            });
        } else {
            rv_opt(&mut rv, orig_fn.call(scope, this_v, &[]));
        }
    } else if let Some(off) = super::super::intl_date::offset_minutes_ms(scope, global, st, t) {
        rv.set_double(if op == 3 {
            off
        } else {
            eval_local_getter_from_ms(op, t - off * 60000.0)
        });
    }
}

webidl_cb!(@entry pub(crate) fn cb_date_get_tz_offset(info) { date_fast_get_entry::<3>(info); });
webidl_cb!(@entry pub(crate) fn cb_date_get_full_year(info) { date_fast_get_entry::<8>(info); });
webidl_cb!(@entry pub(crate) fn cb_date_get_month(info) { date_fast_get_entry::<9>(info); });
webidl_cb!(@entry pub(crate) fn cb_date_get_date(info) { date_fast_get_entry::<10>(info); });
webidl_cb!(@entry pub(crate) fn cb_date_get_day(info) { date_fast_get_entry::<11>(info); });
webidl_cb!(@entry pub(crate) fn cb_date_get_hours(info) { date_fast_get_entry::<12>(info); });
webidl_cb!(@entry pub(crate) fn cb_date_get_minutes(info) { date_fast_get_entry::<13>(info); });
webidl_cb!(@entry pub(crate) fn cb_date_get_seconds(info) { date_fast_get_entry::<14>(info); });
webidl_cb!(@entry pub(crate) fn cb_date_get_milliseconds(info) { date_fast_get_entry::<15>(info); });
webidl_cb!(@entry pub(crate) fn cb_date_get_year(info) { date_fast_get_entry::<16>(info); });

pub(crate) fn wrap_fast_date_getter<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    proto: Local<'_, v8::Object>,
    name: &str,
    cb: v8::FunctionCallback,
) -> Option<Local<'s, v8::Object>> {
    let orig = prop_fn(scope, proto, name)?;
    let orig_len = get_prop(scope, orig.into(), "length")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let wrapped = v8::Function::builder_raw(cb)
        .data(orig.into())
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
