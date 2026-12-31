//! Helpers for `intl_date_d1m`: ICU-to-BCP47 default-locale normalization,
//! ECMA-262 `ToPrimitive`, explicit-vs-local date string classification, and
//! timezone-adjusted `Date.parse` / single-arg `new Date(value)`.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread::ThreadId;
use v8::{self, Local};

use crate::webidl::fetch::blob_form::{get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::make_native_fn;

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

use crate::webidl::core::v8_util::{
    as_arr, as_fn, as_obj, bump_intl_persona_gen, idx_arr, idx_bool, idx_obj, intl_persona_gen,
    is_ascii_digits, istr, priv_get, priv_key_bytes, prop_fn, prop_obj, prop_str, prop_str_lossy,
    set_prop_str, webidl_cb,
};

#[rustfmt::skip]
const LANG_TZ_MAP: &[(&str, &str)] = &[
    ("zh", "Asia/Shanghai"), ("ja", "Asia/Tokyo"), ("ko", "Asia/Seoul"),
    ("en", "America/New_York"), ("de", "Europe/Berlin"), ("fr", "Europe/Paris"),
    ("es", "Europe/Madrid"), ("it", "Europe/Rome"), ("ru", "Europe/Moscow"),
    ("pt", "Europe/Lisbon"), ("nl", "Europe/Amsterdam"), ("tr", "Europe/Istanbul"),
];

pub(crate) fn persona_priv_get<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    key: &[u8],
) -> Option<Local<'s, v8::Value>> {
    if let Some(v) = priv_get(scope, global, key) {
        return Some(v);
    }
    if let Some(top) =
        crate::webidl::iframe::iframe_context::top_global_for_child_global(scope, global)
    {
        return priv_get(scope, top, key);
    }
    None
}

// ---------------------------------------------------------------------------
// Per-thread generation-gated Intl/Date persona cache
// ---------------------------------------------------------------------------

const INTL_CACHE_SLOTS: usize = 4;

static NEXT_INTL_CTX_TAG: AtomicU64 = AtomicU64::new(1);

fn drop_evict_iso(owner_thread: ThreadId, iso_addr: usize) {
    if std::thread::current().id() == owner_thread {
        evict_iso_from_tls(iso_addr);
    } else {
        bump_intl_persona_gen();
    }
}

/// Pure-Rust Isolate drop guard (zero `v8::Global` handles, snapshot-safe).
struct IntlIsoGuard {
    multi_realm: Cell<bool>,
    owner_thread: ThreadId,
    iso_addr: usize,
}

impl Drop for IntlIsoGuard {
    fn drop(&mut self) {
        drop_evict_iso(self.owner_thread, self.iso_addr);
    }
}

/// Pure-Rust per-Context tag (runtime realms only, never snapshot bake).
struct IntlCtxTag {
    tag: u64,
    owner_thread: ThreadId,
    iso_addr: usize,
}

impl Drop for IntlCtxTag {
    fn drop(&mut self) {
        drop_evict_iso(self.owner_thread, self.iso_addr);
    }
}

#[derive(Default)]
pub(crate) struct IntlPersonaEntry {
    iso_addr: usize,
    realm_ptr: usize,
    ctx_tag: u64,
    epoch: u64,
    pub(crate) host_matches_tz: Option<bool>,
    pub(crate) tz_id: u32,
    pub(crate) ui_lang_id: u32,
    pub(crate) tz: String,
    pub(crate) default_locale: String,
    pub(crate) ui_lang: String,
}

#[derive(Default)]
struct IntlPersonaCache {
    slots: [IntlPersonaEntry; INTL_CACHE_SLOTS],
    next_evict: usize,
}

thread_local! {
    static INTL_PERSONA_CACHE: RefCell<IntlPersonaCache> = RefCell::new(IntlPersonaCache::default());
}

fn evict_iso_from_tls(iso_addr: usize) {
    let _ = INTL_PERSONA_CACHE.try_with(|cell| {
        if let Ok(mut c) = cell.try_borrow_mut() {
            for e in &mut c.slots {
                if e.iso_addr == iso_addr {
                    e.epoch = 0;
                    e.host_matches_tz = None;
                }
            }
        }
    });
}

pub(crate) fn note_intl_persona_installed(scope: &mut v8::PinScope<'_, '_>, is_child_realm: bool) {
    let iso_addr = diting_runtime::isolate_identity(scope);
    if let Some(guard) = scope.get_slot::<IntlIsoGuard>() {
        guard.multi_realm.set(true);
    } else {
        scope.set_slot(IntlIsoGuard {
            multi_realm: Cell::new(is_child_realm),
            owner_thread: std::thread::current().id(),
            iso_addr,
        });
    }
    evict_iso_from_tls(iso_addr);
}

#[inline(always)]
fn fast_single_realm_key(scope: &v8::PinScope<'_, '_>) -> Option<(usize, usize)> {
    let fp = crate::dom_wrapper::fast_ptrs_from_iso(scope)?;
    if crate::dom_wrapper::has_child_iframes(scope) {
        return None;
    }
    let st_ptr = fp.realm_state.get() as usize;
    if st_ptr == 0 {
        return None;
    }
    Some((diting_runtime::isolate_identity(scope), st_ptr))
}

#[inline]
fn ensure_iso_guard_is_multi(scope: &mut v8::PinScope<'_, '_>) -> bool {
    if let Some(g) = scope.get_slot::<IntlIsoGuard>() {
        return g.multi_realm.get();
    }
    let iso_addr = diting_runtime::isolate_identity(scope);
    scope.set_slot(IntlIsoGuard {
        multi_realm: Cell::new(false),
        owner_thread: std::thread::current().id(),
        iso_addr,
    });
    false
}

/// Resolve the cache key `(iso_addr, realm_ptr, ctx_tag)` for `scope`/`global`.
/// `ctx_tag == 0` is used exclusively when the Isolate has a single active
/// runtime realm with no child iframes so the hot path skips `get_current_context`.
fn resolve_cache_key(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> (usize, usize, u64) {
    let iso_addr = diting_runtime::isolate_identity(scope);
    let multi = ensure_iso_guard_is_multi(scope);
    let ctx = scope.get_current_context();
    let has_runtime_realm = crate::realm_state::realm_from_scope(scope).is_some();
    if has_runtime_realm && ctx.get_slot::<IntlCtxTag>().is_none() {
        let tag = NEXT_INTL_CTX_TAG.fetch_add(1, Ordering::Relaxed) & !(1u64 << 63);
        let tag = if tag == 0 { 1 } else { tag };
        ctx.set_slot(Rc::new(IntlCtxTag {
            tag,
            owner_thread: std::thread::current().id(),
            iso_addr,
        }));
    }
    if !multi
        && let Some((fa, rp)) = fast_single_realm_key(scope)
        && fa == iso_addr
    {
        return (iso_addr, rp, 0);
    }
    let ctx_tag = if let Some(t) = ctx.get_slot::<IntlCtxTag>() {
        t.tag
    } else {
        (global.get_identity_hash().get() as u32 as u64) | (1u64 << 63)
    };
    (iso_addr, 0, ctx_tag)
}

/// Zero-alloc fast lookup of cached `(host_matches_tz, tz_id, ui_lang_id)` BEFORE
/// `get_current_context` / `global` / `get_state_arr` in `cb_method_direct` / `cb_proxy_trap`.
#[inline]
pub(crate) fn fast_cached_host_matches_tz(scope: &mut v8::PinScope<'_, '_>) -> Option<bool> {
    fast_cached_tz_state(scope, |hm, _| hm)
}

#[inline]
pub(crate) fn with_fast_cached_entry<R>(
    scope: &mut v8::PinScope<'_, '_>,
    f: impl FnOnce(&IntlPersonaEntry) -> R,
) -> Option<R> {
    let epoch = intl_persona_gen();
    let mut f_opt = Some(f);
    if let Some((iso_addr, realm_ptr)) = fast_single_realm_key(scope) {
        let hit = INTL_PERSONA_CACHE.with(|cell| {
            let c = cell.borrow();
            for e in &c.slots {
                if e.epoch == epoch
                    && e.ctx_tag == 0
                    && e.iso_addr == iso_addr
                    && e.realm_ptr == realm_ptr
                {
                    return f_opt.take().map(|cb| cb(e));
                }
            }
            None
        });
        if hit.is_some() {
            return hit;
        }
    }
    let iso_addr = diting_runtime::isolate_identity(scope);
    let ctx = scope.get_current_context();
    let ctx_tag = if let Some(t) = ctx.get_slot::<IntlCtxTag>() {
        t.tag
    } else {
        let global = ctx.global(scope);
        (global.get_identity_hash().get() as u32 as u64) | (1u64 << 63)
    };
    INTL_PERSONA_CACHE.with(|cell| {
        let c = cell.borrow();
        for e in &c.slots {
            if e.epoch == epoch && e.ctx_tag == ctx_tag && e.iso_addr == iso_addr {
                return f_opt.take().map(|cb| cb(e));
            }
        }
        None
    })
}

#[inline]
pub(crate) fn fast_cached_tz_state<R>(
    scope: &mut v8::PinScope<'_, '_>,
    f: impl FnOnce(bool, u32) -> R,
) -> Option<R> {
    let mut f_opt = Some(f);
    with_fast_cached_entry(scope, |e| {
        e.host_matches_tz
            .and_then(|hm| f_opt.take().map(|cb| cb(hm, e.tz_id)))
    })
    .flatten()
}

#[inline]
pub(crate) fn fast_cached_default_locale_v8<'s>(
    scope: &mut v8::PinScope<'s, '_>,
) -> Option<Local<'s, v8::String>> {
    let mut buf = [0u8; 64];
    let mut heap: Option<String> = None;
    let len = with_fast_cached_entry(scope, |e| {
        let b = e.default_locale.as_bytes();
        if b.len() <= buf.len() {
            buf[..b.len()].copy_from_slice(b);
            b.len()
        } else {
            heap = Some(e.default_locale.clone());
            usize::MAX
        }
    })?;
    if len == usize::MAX {
        heap.as_deref().map(|s| v8_str(scope, s))
    } else {
        // SAFETY: `default_locale` is valid UTF-8.
        let s = unsafe { std::str::from_utf8_unchecked(&buf[..len]) };
        Some(v8_str(scope, s))
    }
}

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

fn first_lang_tag(raw: &str) -> &str {
    raw.split(',')
        .map(|s| s.split(';').next().unwrap_or("").trim())
        .find(|s| !s.is_empty())
        .unwrap_or("zh-CN")
}

fn tz_for_lang_tag(first_lang: &str) -> &'static str {
    for &(k, v) in LANG_TZ_MAP {
        if first_lang.len() >= k.len()
            && first_lang.as_bytes()[..k.len()].eq_ignore_ascii_case(k.as_bytes())
        {
            return v;
        }
    }
    "Asia/Shanghai"
}

fn compute_persona_strings(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> (String, String, String) {
    let ui_lang = match persona_priv_get(scope, global, b"diting#g:lang") {
        Some(v) if v.boolean_value(scope) => {
            first_lang_tag(&v.to_rust_string_lossy(scope)).to_string()
        }
        _ => "zh-CN".to_string(),
    };
    let priv_nonempty = |sc: &mut v8::PinScope<'_, '_>, key: &[u8]| {
        persona_priv_get(sc, global, key)
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(sc))
            .filter(|s| !s.is_empty())
    };
    let tz = priv_nonempty(scope, b"diting#g:tz")
        .unwrap_or_else(|| tz_for_lang_tag(&ui_lang).to_string());
    let default_locale = priv_nonempty(scope, b"diting#g:locale")
        .map(|s| icu_locale_to_bcp47(&s))
        .unwrap_or_else(|| ui_lang.clone());
    (tz, default_locale, ui_lang)
}

#[inline]
fn slot_matches_key(e: &IntlPersonaEntry, epoch: u64, key: (usize, usize, u64)) -> bool {
    e.epoch == epoch
        && e.iso_addr == key.0
        && e.ctx_tag == key.2
        && (key.2 != 0 || e.realm_ptr == key.1)
}

fn store_persona_entry(entry: IntlPersonaEntry) {
    let (iso_addr, realm_ptr, ctx_tag) = (entry.iso_addr, entry.realm_ptr, entry.ctx_tag);
    INTL_PERSONA_CACHE.with(|cell| {
        let mut c = cell.borrow_mut();
        let slot_idx = c
            .slots
            .iter()
            .position(|e| {
                e.iso_addr == iso_addr
                    && e.ctx_tag == ctx_tag
                    && (ctx_tag != 0 || e.realm_ptr == realm_ptr)
            })
            .unwrap_or_else(|| {
                let i = c.next_evict;
                c.next_evict = (i + 1) % INTL_CACHE_SLOTS;
                i
            });
        c.slots[slot_idx] = entry;
    });
}

fn make_persona_entry(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    key: (usize, usize, u64),
    epoch: u64,
    host_matches_tz: Option<bool>,
) -> IntlPersonaEntry {
    let (tz, default_locale, ui_lang) = compute_persona_strings(scope, global);
    let (tz_id, ui_lang_id) = (intern_str_id(&tz), intern_str_id(&ui_lang));
    IntlPersonaEntry {
        iso_addr: key.0,
        realm_ptr: key.1,
        ctx_tag: key.2,
        epoch,
        host_matches_tz,
        tz_id,
        ui_lang_id,
        tz,
        default_locale,
        ui_lang,
    }
}

pub(crate) fn with_cached_persona<R>(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    f: impl FnOnce(&IntlPersonaEntry) -> R,
) -> R {
    let epoch = intl_persona_gen();
    let key = resolve_cache_key(scope, global);
    let mut f_opt = Some(f);
    let hit = INTL_PERSONA_CACHE.with(|cell| {
        cell.borrow()
            .slots
            .iter()
            .find(|e| slot_matches_key(e, epoch, key))
            .and_then(|e| f_opt.take().map(|cb| cb(e)))
    });
    if let Some(res) = hit {
        return res;
    }
    let entry = make_persona_entry(scope, global, key, epoch, None);
    let res = f_opt.take().unwrap()(&entry);
    if intl_persona_gen() == epoch {
        store_persona_entry(entry);
    }
    res
}

pub(crate) fn cache_store_host_matches_tz(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    epoch: u64,
    ok: bool,
) {
    if intl_persona_gen() != epoch {
        return;
    }
    let key = resolve_cache_key(scope, global);
    let updated = INTL_PERSONA_CACHE.with(|cell| {
        let mut c = cell.borrow_mut();
        if let Some(e) = c.slots.iter_mut().find(|e| slot_matches_key(e, epoch, key)) {
            e.host_matches_tz = Some(ok);
            true
        } else {
            false
        }
    });
    if !updated {
        let entry = make_persona_entry(scope, global, key, epoch, Some(ok));
        if intl_persona_gen() == epoch {
            store_persona_entry(entry);
        }
    }
}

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
        if let Some(sign_pos) = time_part.rfind(['+', '-'])
            && is_numeric_tz_offset(&time_part[sign_pos..])
        {
            return true;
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
        if tok.contains(':')
            && let Some(sign_pos) = tok.rfind(['+', '-'])
        {
            let prefix = &tok[..sign_pos];
            let suffix = &tok[sign_pos..];
            if prefix.contains(':') && is_numeric_tz_offset(suffix) {
                return true;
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
        if let Some(rest) = up.strip_prefix("GMT").or_else(|| up.strip_prefix("UTC"))
            && !rest.is_empty()
            && (is_numeric_tz_offset(rest) || rest.starts_with(['+', '-']))
        {
            return true;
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
    let obj = as_obj(val)?;
    let sym = v8::Symbol::get_to_primitive(scope);
    let exotic = obj.get(scope, sym.into())?;
    if !exotic.is_null_or_undefined() {
        let Some(f) = as_fn(exotic) else {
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
        if let Some(f) = as_fn(m) {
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

pub(crate) use crate::webidl::fetch::blob_form::call_method;

fn is_canonical_arr_idx(s: &str) -> bool {
    !s.is_empty() && (s == "0" || (!s.starts_with('0') && s.bytes().all(|b| b.is_ascii_digit())))
}

webidl_cb!(
    /// Transparent Proxy around an options object: forwards every `get` directly
    /// via `orig_opts.get_with_receiver(scope, key, orig_opts)` (zero `Reflect.get`
    /// lookups) while substituting `tz` when `timeZone` resolves to `undefined`.
    /// `data` = `[orig_opts, tz_str, explicit_box, recorded_opts_or_null]`.
    pub(crate) fn cb_tz_opts_get(scope, args, mut rv) {
        let Some(ctx) = as_arr(args.data()) else {
            return;
        };
        let Some(orig_opts) = idx_obj(scope, ctx, 0) else {
            return;
        };
        let key = args.get(1);
        let Some(val) = orig_opts.get_with_receiver(scope, key, orig_opts) else {
            return;
        };
        let tz_k = istr(scope, b"timeZone");
        let out_val = if key.strict_equals(tz_k.into()) {
            if val.is_undefined() {
                ctx.get_index(scope, 1).unwrap_or(val)
            } else {
                if let Some(eb) = idx_arr(scope, ctx, 2) {
                    let tv = v8::Boolean::new(scope, true);
                    eb.set_index(scope, 0, tv.into());
                }
                val
            }
        } else {
            val
        };
        if !key.is_symbol()
            && let Some(rec) = idx_obj(scope, ctx, 3)
        {
            let _ = rec.set(scope, key, out_val);
        }
        rv.set(out_val);
    }
);

webidl_cb!(
    /// Transparent Proxy `get` trap around an arbitrary `locales` object so V8
    /// observes exact property-access traces while we record whether any
    /// requested tags were present (for empty `{}` / unsupported `['zz-ZZ']` fallback).
    /// `data` = `[orig_locales, tags_arr, had_non_string_box]`.
    pub(crate) fn cb_loc_snoop_get(scope, args, mut rv) {
        let Some(ctx) = as_arr(args.data()) else {
            return;
        };
        let Some(orig) = idx_obj(scope, ctx, 0) else {
            return;
        };
        let key = args.get(1);
        let Some(val) = orig.get_with_receiver(scope, key, orig) else {
            return;
        };
        let is_idx = if let Ok(ks) = Local::<v8::String>::try_from(key) {
            let mut buf = [0u8; 16];
            crate::dom_wrapper::v8_str_ascii_fast(scope, ks, &mut buf)
                .is_some_and(is_canonical_arr_idx)
        } else {
            false
        };
        if is_idx {
            if val.is_string() {
                if let Some(tags) = idx_arr(scope, ctx, 1) {
                    let n = tags.length();
                    tags.set_index(scope, n, val);
                }
            } else if !val.is_undefined()
                && let Some(hb) = idx_arr(scope, ctx, 2)
            {
                let tv = v8::Boolean::new(scope, true);
                hb.set_index(scope, 0, tv.into());
            }
        }
        rv.set(val);
    }
);

webidl_cb!(pub(crate) fn cb_loc_snoop_has(scope, args, mut rv) -> Option<()> {
    let ctx = as_arr(args.data())?;
    let orig = idx_obj(scope, ctx, 0)?;
    let key = args.get(1);
    if let Some(has) = orig.has(scope, key) {
        rv.set_bool(has);
    }
});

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
    if idx_bool(scope, non_str, 0) {
        return false;
    }
    if tags.length() == 0 {
        return true;
    }
    v8::tc_scope!(let tc, scope);
    let supported =
        call_method(tc, ctor_obj, "supportedLocalesOf", &[tags.into()]).and_then(as_arr);
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
        return false;
    }
    supported.is_some_and(|arr| arr.length() == 0)
}

pub(crate) type TzOptionsProxy<'s> = (
    Local<'s, v8::Object>,
    Local<'s, v8::Array>,
    Option<Local<'s, v8::Object>>,
);

/// Wrap an options object in a transparent Proxy that injects `tz` for
/// undefined `timeZone`, preserving exact native read order, receiver identity,
/// and frozen objects. Returns `(wrapped_opts, explicit_box, recorded_opts)`.
pub(crate) fn wrap_tz_options_proxy<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    orig_opts: Local<'s, v8::Object>,
    tz: &str,
    need_recorded: bool,
) -> Option<TzOptionsProxy<'s>> {
    let tz_v = v8_str(scope, tz);
    let explicit_box = v8::Array::new(scope, 1);
    let fv = v8::Boolean::new(scope, false);
    explicit_box.set_index(scope, 0, fv.into());
    let recorded = need_recorded.then(|| v8::Object::new(scope));
    let ctx = v8::Array::new(scope, 4);
    ctx.set_index(scope, 0, orig_opts.into());
    ctx.set_index(scope, 1, tz_v.into());
    ctx.set_index(scope, 2, explicit_box.into());
    let rec_v: Local<v8::Value> = recorded
        .map(Into::into)
        .unwrap_or_else(|| v8::null(scope).into());
    ctx.set_index(scope, 3, rec_v);
    let handler = v8::Object::new(scope);
    let gf = make_native_fn(scope, cb_tz_opts_get, "get", 3, Some(ctx.into()))?;
    set_prop(scope, handler, "get", gf.into());
    let dummy = v8::Object::new(scope);
    let px = v8::Proxy::new(scope, dummy, handler)?;
    Some((px.into(), explicit_box, recorded))
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn resolve_tz_long_name(
    scope: &mut v8::PinScope<'_, '_>,
    orig_dtf: Local<v8::Function>,
    date: Local<v8::Object>,
    tz: &str,
    tz_id: u32,
    ui_lang: &str,
    ui_lang_id: u32,
    off_min: f64,
) -> String {
    if let Some(hit) = tz_name_cache_lookup(tz_id, ui_lang_id, off_min) {
        return hit;
    }
    let opts2 = v8::Object::new(scope);
    set_prop_str(scope, opts2, "timeZone", tz);
    set_prop_str(scope, opts2, "timeZoneName", "long");
    let ui_v = v8_str(scope, ui_lang);
    let mut tz_name = tz.to_string();
    if let Some(dtf2) = orig_dtf.new_instance(scope, &[ui_v.into(), opts2.into()])
        && let Some(p2v) = call_method(scope, dtf2, "formatToParts", &[date.into()])
        && let Some(p2) = as_arr(p2v)
    {
        for i in 0..p2.length() {
            if let Some(p) = idx_obj(scope, p2, i)
                && prop_str_lossy(scope, p, "type").as_deref() == Some("timeZoneName")
                && let Some(val) = get_prop(scope, p, "value")
            {
                tz_name = val.to_rust_string_lossy(scope);
                break;
            }
        }
    }
    tz_name_cache_store(tz_id, ui_lang_id, off_min, &tz_name);
    tz_name
}

pub(crate) fn format_gmt_offset(raw: &str) -> String {
    if let Some(rest) = raw.strip_prefix("GMT")
        && let Some(sign) = rest.chars().next()
        && (sign == '+' || sign == '-')
    {
        let tail = &rest[1..];
        if let Some((h, m)) = tail.split_once(':') {
            if (h.len() == 1 || h.len() == 2)
                && h.bytes().all(|b| b.is_ascii_digit())
                && m.len() == 2
                && m.bytes().all(|b| b.is_ascii_digit())
            {
                return format!("GMT{sign}{h:0>2}{m}");
            }
        } else if (tail.len() == 1 || tail.len() == 2) && tail.bytes().all(|b| b.is_ascii_digit()) {
            return format!("GMT{sign}{tail:0>2}00");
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
    for (k, v) in [
        ("timeZone", tz),
        ("hourCycle", "h23"),
        ("weekday", "short"),
        ("year", "numeric"),
        ("month", "short"),
        ("day", "numeric"),
        ("hour", "2-digit"),
        ("minute", "2-digit"),
        ("second", "2-digit"),
        ("timeZoneName", "longOffset"),
    ] {
        set_prop_str(scope, opts, k, v);
    }
    let en_us = v8_str(scope, "en-US");
    let dtf = orig_dtf.new_instance(scope, &[en_us.into(), opts.into()])?;
    let parts = as_arr(call_method(scope, dtf, "formatToParts", &[date.into()])?)?;
    let mut f = [const { String::new() }; 8];
    for i in 0..parts.length() {
        let Some(p) = idx_obj(scope, parts, i) else {
            continue;
        };
        let slot = match prop_str_lossy(scope, p, "type").as_deref() {
            Some("weekday") => 0,
            Some("year") => 1,
            Some("month") => 2,
            Some("day") => 3,
            Some("hour") => 4,
            Some("minute") => 5,
            Some("second") => 6,
            Some("timeZoneName") => 7,
            _ => continue,
        };
        f[slot] = prop_str_lossy(scope, p, "value").unwrap_or_default();
    }
    let day_pad = if f[3].len() < 2 {
        format!("{:0>2}", f[3])
    } else {
        std::mem::take(&mut f[3])
    };
    let date_part = format!("{} {} {day_pad} {}", f[0], f[2], f[1]);
    if kind == "date" {
        return Some(date_part);
    }
    let tz_name = resolve_tz_long_name(
        scope,
        orig_dtf,
        date,
        tz,
        intern_str_id(tz),
        ui_lang,
        intern_str_id(ui_lang),
        0.0,
    );
    let off = format_gmt_offset(if f[7].is_empty() { "GMT" } else { &f[7] });
    let clock = format!("{}:{}:{}", f[4], f[5], f[6]);
    Some(if kind == "time" {
        format!("{clock} {off} ({tz_name})")
    } else {
        format!("{date_part} {clock} {off} ({tz_name})")
    })
}

fn intl_def_locale_priv<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    priv_key_bytes(scope, b"diting:intl_def_locale")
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
    let Some(obj) = as_obj(inst) else {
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
    let Some(cur_s) = prop_str(scope, ro, "locale") else {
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
        set_prop_str(scope, ro, "locale", &merged);
    }
}

pub(crate) fn reflect_construct<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    target: Local<'s, v8::Value>,
    args_arr: Local<'s, v8::Value>,
    new_target: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let same_nt = new_target.strict_equals(target)
        || Local::<v8::Proxy>::try_from(new_target)
            .ok()
            .is_some_and(|p| p.get_target(scope).strict_equals(target));
    if same_nt
        && let (Ok(target_fn), Ok(arr)) = (
            Local::<v8::Function>::try_from(target),
            Local::<v8::Array>::try_from(args_arr),
        )
    {
        let len = arr.length();
        if len <= 8 {
            let undef: Local<v8::Value> = v8::undefined(scope).into();
            let mut stack = [undef; 8];
            for (i, slot) in stack.iter_mut().take(len as usize).enumerate() {
                *slot = arr.get_index(scope, i as u32)?;
            }
            return target_fn
                .new_instance(scope, &stack[..len as usize])
                .map(Into::into);
        }
    }
    let refl = prop_obj(scope, global, "Reflect")?;
    let f = prop_fn(scope, refl, "construct")?;
    f.call(scope, refl.into(), &[target, args_arr, new_target])
}

pub(crate) fn reflect_apply<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    target: Local<'s, v8::Value>,
    this_arg: Local<'s, v8::Value>,
    args_arr: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    if let (Ok(target_fn), Ok(arr)) = (
        Local::<v8::Function>::try_from(target),
        Local::<v8::Array>::try_from(args_arr),
    ) {
        let len = arr.length();
        if len <= 8 {
            let undef: Local<v8::Value> = v8::undefined(scope).into();
            let mut stack = [undef; 8];
            for (i, slot) in stack.iter_mut().take(len as usize).enumerate() {
                *slot = arr.get_index(scope, i as u32)?;
            }
            return target_fn.call(scope, this_arg, &stack[..len as usize]);
        }
    }
    let refl = prop_obj(scope, global, "Reflect")?;
    let f = prop_fn(scope, refl, "apply")?;
    f.call(scope, refl.into(), &[target, this_arg, args_arr])
}

pub(crate) fn set_proto_ctor(
    scope: &mut v8::PinScope<'_, '_>,
    orig: Local<v8::Object>,
    wrapped: Local<v8::Value>,
) {
    if let Some(proto) = prop_obj(scope, orig, "prototype") {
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
