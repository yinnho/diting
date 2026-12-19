//! Shared HTTP-date (RFC 6265 §5.1.1 / RFC 7231 / RFC 9110) parsing,
//! IMF-fixdate formatting, and Howard Hinnant O(1) civil-calendar conversions.

use std::time::{SystemTime, UNIX_EPOCH};

/// Current wall-clock Unix timestamp in seconds (`0` if system clock precedes epoch).
pub fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// Howard Hinnant O(1) civil date `(year, month 1..=12, day 1..=31)` to days
/// since `1970-01-01` (negative for pre-epoch dates).
pub fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = i64::from(month) + if month > 2 { -3 } else { 9 };
    let doy = (153 * mp + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Howard Hinnant O(1) days since `1970-01-01` to civil `(year, month, day)`.
pub fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mth = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if mth <= 2 { y + 1 } else { y };
    (year, mth as u32, d as u32)
}

/// Format Unix epoch seconds (`0..=253_402_300_799`, years `1970..=9999`) as an
/// IMF-fixdate `"Wdy, DD Mon YYYY HH:MM:SS GMT"`. Out-of-range values return `None`.
pub fn format_http_date(secs: i64) -> Option<String> {
    if !(0..=253_402_300_799).contains(&secs) {
        return None;
    }
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (h, m, s) = (rem / 3600, (rem % 3600) / 60, rem % 60);
    let (year, mth, d) = civil_from_days(days);
    // Day 0 of the epoch (1970-01-01) was a Thursday.
    let wd = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"][days.rem_euclid(7) as usize];
    let mon = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ][(mth - 1) as usize];
    Some(format!(
        "{wd}, {d:02} {mon} {year:04} {h:02}:{m:02}:{s:02} GMT"
    ))
}

/// RFC 6265 §5.1.1 delimiter predicate: `%x09 / %x20-2F / %x3B-40 / %x5B-60 / %x7B-7E`.
fn is_cookie_date_delim(b: u8) -> bool {
    b == 0x09
        || (0x20..=0x2F).contains(&b)
        || (0x3B..=0x40).contains(&b)
        || (0x5B..=0x60).contains(&b)
        || (0x7B..=0x7E).contains(&b)
}

fn parse_time_token(tok: &str) -> Option<(u64, u64, u64)> {
    let b = tok.as_bytes();
    let mut i = 0;
    let read_1_2 = |pos: &mut usize| -> Option<u64> {
        let start = *pos;
        while *pos < b.len() && b[*pos].is_ascii_digit() && (*pos - start) < 2 {
            *pos += 1;
        }
        if *pos == start {
            return None;
        }
        tok[start..*pos].parse().ok()
    };
    let h = read_1_2(&mut i)?;
    if b.get(i) != Some(&b':') {
        return None;
    }
    i += 1;
    let m = read_1_2(&mut i)?;
    if b.get(i) != Some(&b':') {
        return None;
    }
    i += 1;
    let s = read_1_2(&mut i)?;
    // RFC 6265 §5.1.1: trailing byte after seconds, if present, must be non-digit.
    if b.get(i).is_some_and(|c| c.is_ascii_digit()) {
        return None;
    }
    Some((h, m, s))
}

fn leading_ascii_digits(tok: &str) -> &str {
    let end = tok.bytes().take_while(|b| b.is_ascii_digit()).count();
    &tok[..end]
}

/// Parse an RFC 6265 §5.1.1 / RFC 7231 HTTP-date (IMF-fixdate, RFC 850,
/// asctime, or cookie-date) into Unix epoch seconds. Pre-1970 valid dates
/// (`1601..1970`) clamp to `Some(0)`.
pub fn parse_http_date(s: &str) -> Option<u64> {
    const MONTHS: [&str; 12] = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ];
    let mut found_time: Option<(u64, u64, u64)> = None;
    let mut found_day: Option<u64> = None;
    let mut found_month: Option<u64> = None;
    let mut found_year: Option<u64> = None;

    for tok in s.split(|c: char| c.is_ascii() && is_cookie_date_delim(c as u8)) {
        if tok.is_empty() {
            continue;
        }
        if found_time.is_none() {
            if let Some(t) = parse_time_token(tok) {
                found_time = Some(t);
                continue;
            }
        }
        let digits = leading_ascii_digits(tok);
        if found_day.is_none() && (1..=2).contains(&digits.len()) {
            if let Ok(d) = digits.parse::<u64>() {
                found_day = Some(d);
                continue;
            }
        }
        if found_month.is_none() && tok.len() >= 3 {
            let prefix = tok.get(..3).unwrap_or("").to_ascii_lowercase();
            if let Some(pos) = MONTHS.iter().position(|m| *m == prefix) {
                found_month = Some(pos as u64 + 1);
                continue;
            }
        }
        if found_year.is_none() && (2..=4).contains(&digits.len()) {
            if let Ok(y) = digits.parse::<u64>() {
                found_year = Some(y);
                continue;
            }
        }
    }

    let (hour, minute, second) = found_time?;
    let day = found_day?;
    let month = found_month?;
    let mut year = found_year?;
    if (70..=99).contains(&year) {
        year += 1900;
    } else if year <= 69 {
        year += 2000;
    }

    // Range-check before arithmetic (#69): reject out-of-range fields and
    // invalid calendar dates (e.g. Feb 30, Apr 31). Second allows 60 for leap second.
    if !(1601..=9999).contains(&year)
        || !(1..=12).contains(&month)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }
    let is_leap = year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
    let days_in_month = [
        0,
        31,
        if is_leap { 29 } else { 28 },
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    if day < 1 || day > days_in_month[month as usize] {
        return None;
    }
    if year < 1970 {
        return Some(0);
    }

    let days_since_epoch = days_from_civil(year as i64, month as u32, day as u32);
    if days_since_epoch < 0 {
        return Some(0);
    }

    Some((days_since_epoch as u64) * 86_400 + hour * 3600 + minute * 60 + second)
}
