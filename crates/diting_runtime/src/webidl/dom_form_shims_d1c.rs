//! Form-state (`FileList`, `_fileInputs`, `_makeFileList`) and HTML `<input>`
//! calendar/number conversion helpers extracted from `dom_shims_d1c.rs`.

use super::convert::{illegal_invocation as illegal, throw_type_error as fail};
use super::dom_shims_d1c::install_hidden_val;
use super::finalize_window::{make_native_fn, wm_get, wm_set};
use super::tail_chrome157::make_ctor;
use super::tail_dom_canvas::{
    alloc_patch_slot, define_accessor, new_wm, obj_create_proto, read_patch_slot,
};
use v8::{
    FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, PropertyAttribute, ReturnValue,
};

// ---------------------------------------------------------------------------
// 9. form_state.js (_fileInputs, FileList, _makeFileList)
// ---------------------------------------------------------------------------

pub(super) unsafe extern "C" fn cb_filelist_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let nt = args.new_target();
    let name = Local::<v8::Object>::try_from(nt)
        .ok()
        .and_then(|o| {
            let nk = v8::String::new(scope, "name").unwrap();
            o.get(scope, nk.into())
        })
        .filter(|v| v.boolean_value(scope))
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_else(|| "?".to_string());
    fail(
        scope,
        &format!("Failed to construct '{name}': Illegal constructor"),
    );
}

fn fl_state<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<v8::Object>,
    wm_slot: i32,
    this: Local<v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    if !this.is_object() {
        illegal(scope);
        return None;
    }
    let wm = read_patch_slot(scope, global, wm_slot)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    if let Some(v) = wm_get(scope, wm, this) {
        if let Ok(o) = Local::<v8::Object>::try_from(v) {
            return Some(o);
        }
    }
    illegal(scope);
    None
}

pub(super) unsafe extern "C" fn cb_make_filelist(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let idx = args.data().int32_value(scope).unwrap_or(-1);
    let Some(pair) =
        read_patch_slot(scope, global, idx).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(proto) = pair
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(wm) = pair
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(list) = obj_create_proto(scope, proto) else {
        return;
    };
    let fs = args.get(0);
    wm_set(scope, wm, list.into(), fs);
    if let Ok(fs_obj) = Local::<v8::Object>::try_from(fs) {
        let lk = v8::String::new(scope, "length").unwrap();
        let len = fs_obj
            .get(scope, lk.into())
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0);
        for i in 0..len {
            if let Some(item) = fs_obj.get_index(scope, i) {
                list.set_index(scope, i, item);
            }
        }
    }
    ReturnValue::from_function_callback_info(info).set(list.into());
}

pub(super) unsafe extern "C" fn cb_filelist_len(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(s) = fl_state(scope, global, wm_slot, args.this().into()) else {
        return;
    };
    let lk = v8::String::new(scope, "length").unwrap();
    if let Some(v) = s.get(scope, lk.into()) {
        ReturnValue::from_function_callback_info(info).set(v);
    }
}

pub(super) unsafe extern "C" fn cb_filelist_item(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(s) = fl_state(scope, global, wm_slot, args.this().into()) else {
        return;
    };
    if args.length() < 1 {
        fail(
            scope,
            "Failed to execute 'item' on 'FileList': 1 argument required, but only 0 present.",
        );
        return;
    }
    let Some(n) = args.get(0).number_value(scope) else {
        return;
    };
    let i = if n.is_finite() {
        (n.trunc() as i64) as u32
    } else {
        0
    };
    let lk = v8::String::new(scope, "length").unwrap();
    let len = s
        .get(scope, lk.into())
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let mut rv = ReturnValue::from_function_callback_info(info);
    if i < len {
        if let Some(v) = s.get_index(scope, i) {
            rv.set(v);
            return;
        }
    }
    rv.set(v8::null(scope).into());
}

pub(super) unsafe extern "C" fn cb_filelist_iter(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(s) = fl_state(scope, global, wm_slot, args.this().into()) else {
        return;
    };
    let ak = v8::String::new(scope, "Array").unwrap();
    let pk = v8::String::new(scope, "prototype").unwrap();
    let vk = v8::String::new(scope, "values").unwrap();
    if let Some(vf) = global
        .get(scope, ak.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|a| a.get(scope, pk.into()))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|p| p.get(scope, vk.into()))
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        if let Some(it) = vf.call(scope, s.into(), &[]) {
            ReturnValue::from_function_callback_info(info).set(it);
        }
    }
}

pub fn install_form_state(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let fik = v8::String::new(scope, "_fileInputs").unwrap();
    let file_inputs = global
        .get(scope, fik.into())
        .filter(|v| v.boolean_value(scope))
        .unwrap_or_else(|| {
            let o = v8::Object::new(scope);
            global.set(scope, fik.into(), o.into());
            o.into()
        });
    install_hidden_val(scope, global, "_fileInputs", file_inputs);
    let Some(fl_ctor) = make_ctor(scope, cb_filelist_ctor, "FileList", 0, None) else {
        return;
    };
    let flk = v8::String::new(scope, "FileList").unwrap();
    if global
        .get(scope, flk.into())
        .map(|v| v.is_undefined())
        .unwrap_or(true)
    {
        global.set(scope, flk.into(), fl_ctor.into());
    }
    let pk = v8::String::new(scope, "prototype").unwrap();
    let Some(proto) = fl_ctor
        .get(scope, pk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(wm) = new_wm(scope, global) else {
        return;
    };
    let wm_slot = alloc_patch_slot(scope, global, wm.into());
    let wsmi = v8::Integer::new(scope, wm_slot);
    if let Some(len_g) = make_native_fn(scope, cb_filelist_len, "get length", 0, Some(wsmi.into()))
    {
        let lk: Local<Name> = v8::String::new(scope, "length").unwrap().into();
        define_accessor(scope, proto, lk, Some(len_g), None);
    }
    if let Some(item_f) = make_native_fn(scope, cb_filelist_item, "item", 1, Some(wsmi.into())) {
        let ik = v8::String::new(scope, "item").unwrap();
        let _ = proto.define_own_property(scope, ik.into(), item_f.into(), PropertyAttribute::NONE);
    }
    if let Some(iter_f) = make_native_fn(scope, cb_filelist_iter, "values", 0, Some(wsmi.into())) {
        let sym = v8::Symbol::get_iterator(scope);
        let _ = proto.define_own_property(
            scope,
            sym.into(),
            iter_f.into(),
            PropertyAttribute::DONT_ENUM,
        );
    }
    let tag_sym = v8::Symbol::get_to_string_tag(scope);
    let tv = v8::String::new(scope, "FileList").unwrap();
    let _ = proto.define_own_property(
        scope,
        tag_sym.into(),
        tv.into(),
        PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
    );
    let pair = v8::Array::new(scope, 2);
    pair.set_index(scope, 0, proto.into());
    pair.set_index(scope, 1, wm.into());
    let pslot = alloc_patch_slot(scope, global, pair.into());
    let psmi = v8::Integer::new(scope, pslot);
    if let Some(mk_f) = make_native_fn(
        scope,
        cb_make_filelist,
        "_makeFileList",
        1,
        Some(psmi.into()),
    ) {
        install_hidden_val(scope, global, "_makeFileList", mk_f.into());
    }
}

// ---------------------------------------------------------------------------
// 10. htmlinputconv.js (pure Rust calendar & input number/date codecs)
// ---------------------------------------------------------------------------

fn is_leap(y: i64) -> bool {
    (y % 4 == 0 && y % 100 != 0) || y % 400 == 0
}

pub(crate) fn days_in_month(y: i64, m: u32) -> u32 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap(y) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

// Howard Hinnant civil_from_days / days_from_civil (exact UTC epoch days).
pub(crate) fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = y - i64::from(m <= 2);
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = i64::from(m) + if m > 2 { -3 } else { 9 };
    let doy = (153 * mp + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    (y + i64::from(m <= 2), m as u32, d as u32)
}

fn utc_ms(y: i64, m: u32, d: u32, h: u32, mi: u32, s: u32, ms: u32) -> f64 {
    let days = days_from_civil(y, m, d);
    (days * 86_400_000
        + i64::from(h) * 3_600_000
        + i64::from(mi) * 60_000
        + i64::from(s) * 1_000
        + i64::from(ms)) as f64
}

pub(crate) fn iso_week1_monday_ms(y: i64) -> i64 {
    let jan4_days = days_from_civil(y, 1, 4);
    // 1970-01-01 was Thursday (dow=3 when Mon=0..Sun=6).
    let dow = (jan4_days + 3).rem_euclid(7);
    (jan4_days - dow) * 86_400_000
}

pub(crate) fn iso_weeks_in_year(y: i64) -> u32 {
    let p =
        |yy: i64| (yy + yy.div_euclid(4) - yy.div_euclid(100) + yy.div_euclid(400)).rem_euclid(7);
    if p(y) == 4 || p(y - 1) == 3 {
        53
    } else {
        52
    }
}

fn parse_u32_exact(s: &str, min_len: usize, max_len: usize) -> Option<u32> {
    if s.len() < min_len || s.len() > max_len || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse::<u32>().ok()
}

fn parse_time_part(s: &str) -> Option<(u32, u32, u32, u32)> {
    let (hms, frac) = match s.split_once('.') {
        Some((a, b)) => {
            if b.is_empty() || b.len() > 3 || !b.bytes().all(|c| c.is_ascii_digit()) {
                return None;
            }
            let mut pad = String::from(b);
            while pad.len() < 3 {
                pad.push('0');
            }
            (a, pad.parse::<u32>().ok()?)
        }
        None => (s, 0),
    };
    let mut parts = hms.split(':');
    let h = parse_u32_exact(parts.next()?, 2, 2)?;
    let mi = parse_u32_exact(parts.next()?, 2, 2)?;
    let sec = match parts.next() {
        Some(sp) => parse_u32_exact(sp, 2, 2)?,
        None => {
            if s.contains('.') {
                return None;
            }
            0
        }
    };
    if parts.next().is_some() || h > 23 || mi > 59 || sec > 59 {
        return None;
    }
    Some((h, mi, sec, frac))
}

fn parse_date_part(s: &str) -> Option<(i64, u32, u32)> {
    let mut parts = s.split('-');
    let ys = parts.next()?;
    let ms = parts.next()?;
    let ds = parts.next()?;
    if parts.next().is_some()
        || ys.len() < 4
        || ys.len() > 6
        || !ys.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let y = ys.parse::<i64>().ok()?;
    let mo = parse_u32_exact(ms, 2, 2)?;
    let d = parse_u32_exact(ds, 2, 2)?;
    if (1..=275_760).contains(&y) && (1..=12).contains(&mo) && d >= 1 && d <= days_in_month(y, mo) {
        Some((y, mo, d))
    } else {
        None
    }
}

pub(super) unsafe extern "C" fn cb_input_parse_number(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let ty = args.get(0).to_rust_string_lossy(scope);
    let raw_v = args.get(1);
    let v = if raw_v.is_null_or_undefined() {
        String::new()
    } else {
        match raw_v.to_string(scope) {
            Some(s) => s.to_rust_string_lossy(scope),
            None => return,
        }
    };
    let out: f64 = match ty.as_str() {
        "number" | "range" => {
            if v.is_empty() {
                f64::NAN
            } else {
                let vs = v8::String::new(scope, &v).unwrap();
                match vs.number_value(scope) {
                    Some(n) if n.is_finite() => n,
                    _ => f64::NAN,
                }
            }
        }
        "date" => match parse_date_part(&v) {
            Some((y, mo, d)) => utc_ms(y, mo, d, 0, 0, 0, 0),
            None => f64::NAN,
        },
        "month" => {
            let mut it = v.split('-');
            match (it.next(), it.next(), it.next()) {
                (Some(ys), Some(ms), None)
                    if (4..=6).contains(&ys.len()) && ys.bytes().all(|b| b.is_ascii_digit()) =>
                {
                    if let (Ok(y), Some(mo)) = (ys.parse::<i64>(), parse_u32_exact(ms, 2, 2)) {
                        if (1..=275_760).contains(&y) && (1..=12).contains(&mo) {
                            ((y - 1970) * 12 + i64::from(mo - 1)) as f64
                        } else {
                            f64::NAN
                        }
                    } else {
                        f64::NAN
                    }
                }
                _ => f64::NAN,
            }
        }
        "week" => match v.split_once("-W") {
            Some((ys, ws))
                if (4..=6).contains(&ys.len()) && ys.bytes().all(|b| b.is_ascii_digit()) =>
            {
                if let (Ok(y), Some(w)) = (ys.parse::<i64>(), parse_u32_exact(ws, 2, 2)) {
                    if (1..=275_760).contains(&y) && w >= 1 && w <= iso_weeks_in_year(y) {
                        (iso_week1_monday_ms(y) + i64::from(w - 1) * 604_800_000) as f64
                    } else {
                        f64::NAN
                    }
                } else {
                    f64::NAN
                }
            }
            _ => f64::NAN,
        },
        "time" => match parse_time_part(&v) {
            Some((h, mi, s, ms)) => (((h * 60 + mi) * 60 + s) * 1000 + ms) as f64,
            None => f64::NAN,
        },
        "datetime-local" => match v.split_once('T').or_else(|| v.split_once(' ')) {
            Some((dp, tp)) => match (parse_date_part(dp), parse_time_part(tp)) {
                (Some((y, mo, d)), Some((h, mi, s, ms))) => utc_ms(y, mo, d, h, mi, s, ms),
                _ => f64::NAN,
            },
            None => f64::NAN,
        },
        _ => f64::NAN,
    };
    ReturnValue::from_function_callback_info(info).set(v8::Number::new(scope, out).into());
}

pub(super) unsafe extern "C" fn cb_input_format_number(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let ty = args.get(0).to_rust_string_lossy(scope);
    let n_val = args.get(1);
    let mut rv = ReturnValue::from_function_callback_info(info);
    if !matches!(
        ty.as_str(),
        "date" | "month" | "week" | "time" | "datetime-local"
    ) {
        if let Some(s) = n_val.to_string(scope) {
            rv.set(s.into());
        }
        return;
    }
    let n = n_val.number_value(scope).unwrap_or(f64::NAN);
    let ms_i = n.trunc() as i64;
    let formatted = match ty.as_str() {
        "date" => {
            let days = ms_i.div_euclid(86_400_000);
            let (y, m, d) = civil_from_days(days);
            format!("{:04}-{:02}-{:02}", y.unsigned_abs(), m, d)
        }
        "month" => {
            let total = n.floor() as i64;
            let y = 1970 + total.div_euclid(12);
            let mo = total.rem_euclid(12) + 1;
            format!("{:04}-{:02}", y.unsigned_abs(), mo)
        }
        "week" => {
            let days = ms_i.div_euclid(86_400_000);
            let dow = (days + 3).rem_euclid(7);
            let thu_days = days - dow + 3;
            let (ty_y, _, _) = civil_from_days(thu_days);
            let mon_ms = (days - dow) * 86_400_000;
            let w =
                ((mon_ms - iso_week1_monday_ms(ty_y)) as f64 / 604_800_000.0).round() as i64 + 1;
            format!("{:04}-W{:02}", ty_y.unsigned_abs(), w.unsigned_abs())
        }
        "time" => {
            let mut rem = n.trunc().rem_euclid(86_400_000.0) as i64;
            let ms = rem % 1000;
            rem /= 1000;
            let s = rem % 60;
            rem /= 60;
            let mi = rem % 60;
            let h = rem / 60;
            let mut out = format!("{h:02}:{mi:02}");
            if s != 0 || ms != 0 {
                out.push_str(&format!(":{s:02}"));
                if ms != 0 {
                    out.push_str(&format!(".{ms:03}"));
                }
            }
            out
        }
        "datetime-local" => {
            let days = ms_i.div_euclid(86_400_000);
            let (y, mo, d) = civil_from_days(days);
            let mut rem = n.trunc().rem_euclid(86_400_000.0) as i64;
            let ms = rem % 1000;
            rem /= 1000;
            let s = rem % 60;
            rem /= 60;
            let mi = rem % 60;
            let h = rem / 60;
            let mut out = format!("{:04}-{mo:02}-{d:02}T{h:02}:{mi:02}", y.unsigned_abs());
            if s != 0 || ms != 0 {
                out.push_str(&format!(":{s:02}"));
                if ms != 0 {
                    out.push_str(&format!(".{ms:03}"));
                }
            }
            out
        }
        _ => String::new(),
    };
    let s = v8::String::new(scope, &formatted).unwrap();
    rv.set(s.into());
}

fn make_num_table<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    entries: &[(&str, f64)],
) -> Local<'s, v8::Object> {
    let o = v8::Object::new(scope);
    for &(k, v) in entries {
        let ks = v8::String::new(scope, k).unwrap();
        let nv = v8::Number::new(scope, v);
        o.set(scope, ks.into(), nv.into());
    }
    o
}

pub fn install_html_input_conv(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let num_types = make_num_table(
        scope,
        &[
            ("date", 1.0),
            ("month", 1.0),
            ("week", 1.0),
            ("time", 1.0),
            ("datetime-local", 1.0),
            ("number", 1.0),
            ("range", 1.0),
        ],
    );
    let date_types = make_num_table(
        scope,
        &[("date", 1.0), ("month", 1.0), ("week", 1.0), ("time", 1.0)],
    );
    let step_scale = make_num_table(
        scope,
        &[
            ("date", 86_400_000.0),
            ("datetime-local", 1000.0),
            ("month", 1.0),
            ("number", 1.0),
            ("range", 1.0),
            ("time", 1000.0),
            ("week", 604_800_000.0),
        ],
    );
    let step_default = make_num_table(
        scope,
        &[
            ("date", 1.0),
            ("datetime-local", 60.0),
            ("month", 1.0),
            ("number", 1.0),
            ("range", 1.0),
            ("time", 60.0),
            ("week", 1.0),
        ],
    );
    install_hidden_val(scope, global, "_INPUT_NUM_TYPES", num_types.into());
    install_hidden_val(scope, global, "_INPUT_DATE_TYPES", date_types.into());
    install_hidden_val(scope, global, "_INPUT_STEP_SCALE", step_scale.into());
    install_hidden_val(scope, global, "_INPUT_STEP_DEFAULT", step_default.into());
    if let Some(pf) = make_native_fn(scope, cb_input_parse_number, "_inputParseNumber", 2, None) {
        install_hidden_val(scope, global, "_inputParseNumber", pf.into());
    }
    if let Some(ff) = make_native_fn(scope, cb_input_format_number, "_inputFormatNumber", 2, None) {
        install_hidden_val(scope, global, "_inputFormatNumber", ff.into());
    }
}
