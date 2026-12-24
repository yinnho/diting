//! CSSOM §6.7.2 CSS declaration block serialization (shorthand merging,
//! logical property group barrier checks, and `!important` priority flags).
//!
//! Pure Rust — zero V8 FFI crossings (operates directly on `CssDeclState::entries`).

use std::collections::HashMap;

use super::helpers;
use crate::webidl::cssom::css_rules_keyframes::{
    is_css_wide_keyword, reconstruct_box_shorthand, shorthand_longhands,
};

pub(super) fn join_bg_pos_layers(xs: &str, ys: &str) -> String {
    if xs == ys && is_css_wide_keyword(xs) {
        return xs.to_string();
    }
    xs.split(',')
        .zip(ys.split(','))
        .map(|(x, y)| format!("{} {}", x.trim(), y.trim()))
        .collect::<Vec<_>>()
        .join(", ")
}

pub(super) fn serialize_css_props(entries: &[(String, String, bool)]) -> String {
    if entries.is_empty() {
        return String::new();
    }
    // Single-declaration fast path: no multi-longhand shorthand can merge.
    if entries.len() == 1 {
        let (k, v, imp) = &entries[0];
        let mut out = String::with_capacity(k.len() + v.len() + 16);
        if k.starts_with("--") {
            push_escaped_custom_ident(k, &mut out);
        } else {
            out.push_str(k);
        }
        out.push_str(": ");
        out.push_str(v);
        if *imp {
            out.push_str(" !important");
        }
        out.push(';');
        return out;
    }

    let all_entry = entries
        .iter()
        .enumerate()
        .find(|(_, (k, _, _))| k == "all")
        .map(|(idx, (_, v, imp))| (idx, v.as_str(), *imp));

    let effective_entries: Vec<&(String, String, bool)> = entries
        .iter()
        .enumerate()
        .filter(|&(entry_idx, (k, v, imp))| {
            if let Some((all_idx, all_v, all_imp)) = all_entry {
                if entry_idx > all_idx
                    && !super::is_all_excluded_prop(k)
                    && v == all_v
                    && *imp == all_imp
                {
                    return false;
                }
            }
            true
        })
        .map(|(_, e)| e)
        .collect();

    let map: HashMap<&str, (&str, bool)> = effective_entries
        .iter()
        .map(|(k, v, imp)| (k.as_str(), (v.as_str(), *imp)))
        .collect();

    let merge_overflow = match (map.get("overflow-x"), map.get("overflow-y")) {
        (Some(&(_, px)), Some(&(_, py))) => px == py,
        _ => false,
    };
    let merge_bg_pos = match (
        map.get("background-position-x"),
        map.get("background-position-y"),
    ) {
        (Some(&(x, px)), Some(&(y, py))) => {
            px == py
                && ((x == y && is_css_wide_keyword(x))
                    || (!is_css_wide_keyword(x) && !is_css_wide_keyword(y)))
        }
        _ => false,
    };
    let merge_flex = match (
        map.get("flex-grow"),
        map.get("flex-shrink"),
        map.get("flex-basis"),
    ) {
        (Some(&(g, pg)), Some(&(s, ps)), Some(&(b, pb))) => {
            pg == ps && pg == pb && {
                let any_wide =
                    is_css_wide_keyword(g) || is_css_wide_keyword(s) || is_css_wide_keyword(b);
                !any_wide || (g == s && s == b)
            }
        }
        _ => false,
    };

    let mut emitted_overflow = false;
    let mut emitted_flex = false;
    let mut emitted_bg_pos = false;
    #[rustfmt::skip]
    const BOX_SHORTHANDS: &[&str] = &[
        "padding", "padding-inline", "padding-block", "margin", "margin-inline", "margin-block",
        "inset", "inset-inline", "inset-block", "gap", "border-width", "border-style",
        "border-color",
    ];
    let mut box_merge: [bool; 13] = [false; 13];
    let mut box_emitted: [bool; 13] = [false; 13];
    for (bi, &sh) in BOX_SHORTHANDS.iter().enumerate() {
        if let Some(lhs) = shorthand_longhands(sh) {
            if lhs
                .iter()
                .all(|lh| map.get(lh).is_some_and(|(v, _)| !v.is_empty()))
            {
                let (v0, p0) = map[lhs[0]];
                let prios_ok = lhs[1..].iter().all(|lh| map[lh].1 == p0);
                let any_wide = lhs.iter().any(|lh| is_css_wide_keyword(map[lh].0));
                let wide_ok = !any_wide || lhs.iter().all(|lh| map[lh].0 == v0);
                // CSSOM §6.7.2: shorthands cannot merge if another property in
                // the same logical property group appears between its longhands.
                let group_ok = match helpers::logical_prop_group(lhs[0]) {
                    Some((gid, _)) => {
                        let mut lo = usize::MAX;
                        let mut hi = 0usize;
                        for (idx, (ek, _, _)) in effective_entries.iter().enumerate() {
                            if lhs.contains(&ek.as_str()) {
                                lo = lo.min(idx);
                                hi = hi.max(idx);
                            }
                        }
                        !(lo..=hi).any(|idx| {
                            let ek = effective_entries[idx].0.as_str();
                            !lhs.contains(&ek)
                                && helpers::logical_prop_group(ek).is_some_and(|(g, _)| g == gid)
                        })
                    }
                    None => true,
                };
                if prios_ok && wide_ok && group_ok {
                    box_merge[bi] = true;
                }
            }
        }
    }

    let mut out = String::new();
    let mut count = 0usize;
    for (k, v, imp) in effective_entries {
        let mut handled_box = false;
        for (bi, &sh) in BOX_SHORTHANDS.iter().enumerate() {
            if !box_merge[bi] {
                continue;
            }
            if let Some(lhs) = shorthand_longhands(sh) {
                if lhs.contains(&k.as_str()) {
                    handled_box = true;
                    if !box_emitted[bi] {
                        box_emitted[bi] = true;
                        let vals: Vec<&str> = lhs.iter().map(|lh| map[lh].0).collect();
                        let sh_val = reconstruct_box_shorthand(&vals);
                        if count > 0 {
                            out.push_str("; ");
                        }
                        count += 1;
                        out.push_str(sh);
                        out.push_str(": ");
                        out.push_str(&sh_val);
                        if map[lhs[0]].1 {
                            out.push_str(" !important");
                        }
                    }
                    break;
                }
            }
        }
        if handled_box {
            continue;
        }
        if merge_overflow && (k == "overflow-x" || k == "overflow-y") {
            if emitted_overflow {
                continue;
            }
            emitted_overflow = true;
            let (ox, ox_imp) = map["overflow-x"];
            let (oy, _) = map["overflow-y"];
            if count > 0 {
                out.push_str("; ");
            }
            count += 1;
            out.push_str("overflow: ");
            out.push_str(ox);
            if ox != oy {
                out.push(' ');
                out.push_str(oy);
            }
            if ox_imp {
                out.push_str(" !important");
            }
            continue;
        }
        if merge_bg_pos && (k == "background-position-x" || k == "background-position-y") {
            if emitted_bg_pos {
                continue;
            }
            emitted_bg_pos = true;
            let (bx, bx_imp) = map["background-position-x"];
            let (by, _) = map["background-position-y"];
            let sh = join_bg_pos_layers(bx, by);
            if count > 0 {
                out.push_str("; ");
            }
            count += 1;
            out.push_str("background-position: ");
            out.push_str(&sh);
            if bx_imp {
                out.push_str(" !important");
            }
            continue;
        }
        if merge_flex && matches!(k.as_str(), "flex-grow" | "flex-shrink" | "flex-basis") {
            if emitted_flex {
                continue;
            }
            emitted_flex = true;
            let (g, g_imp) = map["flex-grow"];
            let (s, _) = map["flex-shrink"];
            let (b, _) = map["flex-basis"];
            if count > 0 {
                out.push_str("; ");
            }
            count += 1;
            out.push_str("flex: ");
            if g == s && s == b && is_css_wide_keyword(g) {
                out.push_str(g);
            } else {
                out.push_str(g);
                out.push(' ');
                out.push_str(s);
                out.push(' ');
                out.push_str(b);
            }
            if g_imp {
                out.push_str(" !important");
            }
            continue;
        }
        if count > 0 {
            out.push_str("; ");
        }
        count += 1;
        if k.starts_with("--") {
            push_escaped_custom_ident(k, &mut out);
        } else {
            out.push_str(k);
        }
        out.push_str(": ");
        out.push_str(v);
        if *imp {
            out.push_str(" !important");
        }
    }
    if count > 0 {
        out.push(';');
    }
    out
}

fn push_escaped_custom_ident(s: &str, out: &mut String) {
    use std::fmt::Write as _;
    for c in s.chars() {
        let code = c as u32;
        if code == 0 {
            out.push('\u{FFFD}');
        } else if (0x0001..=0x001F).contains(&code) || code == 0x007F {
            let _ = write!(out, "\\{code:x} ");
        } else if code >= 0x0080 || c == '-' || c == '_' || c.is_ascii_alphanumeric() {
            out.push(c);
        } else {
            out.push('\\');
            out.push(c);
        }
    }
}

fn canonicalize_css_numeric_tok(tok: &str) -> Option<String> {
    let bytes = tok.as_bytes();
    if bytes.is_empty() {
        return None;
    }
    let mut i = 0;
    let sign = if bytes[0] == b'-' || bytes[0] == b'+' {
        i = 1;
        Some(bytes[0])
    } else {
        None
    };
    let int_start = i;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    let int_end = i;
    let mut has_dot = false;
    let mut frac_end = i;
    if i < bytes.len() && bytes[i] == b'.' {
        has_dot = true;
        i += 1;
        let frac_start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i == frac_start {
            return None;
        }
        frac_end = i;
    }
    if int_end == int_start && !has_dot {
        return None;
    }
    if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
        let mut j = i + 1;
        if j < bytes.len() && (bytes[j] == b'+' || bytes[j] == b'-') {
            j += 1;
        }
        let exp_start = j;
        while j < bytes.len() && bytes[j].is_ascii_digit() {
            j += 1;
        }
        if j > exp_start {
            i = j;
        }
    }
    let num_part = &tok[..i];
    let unit_part = &tok[i..];
    if !unit_part.is_empty()
        && unit_part != "%"
        && !unit_part.bytes().all(|b| b.is_ascii_alphabetic())
    {
        return None;
    }
    let n = num_part.parse::<f64>().ok()?;
    if !n.is_finite() {
        return None;
    }
    let needs_zero_norm = n == 0.0 && (sign == Some(b'-') || sign == Some(b'+'));
    let needs_leading_zero = has_dot && int_end == int_start;
    let needs_plus_strip = sign == Some(b'+');
    if !needs_zero_norm && !needs_leading_zero && !needs_plus_strip {
        return None;
    }
    let mut out = String::with_capacity(tok.len() + 2);
    if n == 0.0 {
        out.push('0');
    } else {
        if sign == Some(b'-') {
            out.push('-');
        }
        if int_end == int_start {
            out.push('0');
        } else {
            out.push_str(&tok[int_start..int_end]);
        }
        if has_dot {
            out.push_str(&tok[int_end..frac_end]);
        }
        if i > frac_end {
            out.push_str(&tok[frac_end..i]);
        }
    }
    out.push_str(unit_part);
    Some(out)
}

/// Canonicalize standalone CSS numeric/dimension/percentage tokens outside
/// strings and `url(...)` payloads (`.5%` -> `0.5%`, `-.1em` -> `-0.1em`,
/// `-0px` -> `0px`, `-0` -> `0`).
pub(crate) fn canonicalize_css_numeric_tokens(s: &str) -> String {
    if !s
        .as_bytes()
        .iter()
        .any(|&b| b == b'.' || b == b'-' || b == b'+')
    {
        return s.to_string();
    }
    let bytes = s.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len + 8);
    let mut i = 0usize;
    while i < len {
        let b = bytes[i];
        if b == b'"' || b == b'\'' {
            let q = b;
            let start = i;
            i += 1;
            while i < len {
                if bytes[i] == b'\\' && i + 1 < len {
                    i += 2;
                    continue;
                }
                if bytes[i] == q {
                    i += 1;
                    break;
                }
                i += 1;
            }
            out.push_str(&s[start..i]);
            continue;
        }
        if s[i..]
            .get(..4)
            .is_some_and(|p| p.eq_ignore_ascii_case("url("))
        {
            let start = i;
            i += 4;
            let mut q = 0u8;
            while i < len {
                if q != 0 {
                    if bytes[i] == b'\\' && i + 1 < len {
                        i += 2;
                        continue;
                    }
                    if bytes[i] == q {
                        q = 0;
                    }
                    i += 1;
                } else if bytes[i] == b'"' || bytes[i] == b'\'' {
                    q = bytes[i];
                    i += 1;
                } else if bytes[i] == b')' {
                    i += 1;
                    break;
                } else {
                    i += 1;
                }
            }
            out.push_str(&s[start..i]);
            continue;
        }
        let prev_is_delim = i == 0
            || matches!(
                bytes[i - 1],
                b' ' | b'\t' | b'\n' | b'\r' | b'(' | b',' | b'/'
            );
        if prev_is_delim && (b == b'.' || b == b'-' || b == b'+' || b.is_ascii_digit()) {
            let start = i;
            while i < len
                && !matches!(
                    bytes[i],
                    b' ' | b'\t' | b'\n' | b'\r' | b'(' | b')' | b',' | b'/'
                )
            {
                i += 1;
            }
            let tok = &s[start..i];
            if let Some(norm) = canonicalize_css_numeric_tok(tok) {
                out.push_str(&norm);
            } else {
                out.push_str(tok);
            }
            continue;
        }
        let ch = s[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

pub(crate) fn canonicalize_content_value(trimmed: &str) -> String {
    if is_css_wide_keyword(trimmed) {
        return trimmed.to_ascii_lowercase();
    }
    if crate::webidl::cssom::css_rules_keyframes::contains_var_ci(trimmed) {
        return trimmed.to_string();
    }
    let with_urls = helpers::canonicalize_url_tokens(trimmed);
    let bytes = with_urls.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len + 8);
    let mut i = 0usize;
    while i < len {
        if bytes[i] == b'\'' {
            i += 1;
            let mut inner = String::new();
            while i < len {
                if bytes[i] == b'\\' && i + 1 < len {
                    let ch = with_urls[i + 1..].chars().next().unwrap();
                    inner.push(ch);
                    i += 1 + ch.len_utf8();
                    continue;
                }
                if bytes[i] == b'\'' {
                    i += 1;
                    break;
                }
                let ch = with_urls[i..].chars().next().unwrap();
                inner.push(ch);
                i += ch.len_utf8();
            }
            out.push('"');
            out.push_str(&helpers::serialize_css_string_inner(&inner));
            out.push('"');
            continue;
        }
        if bytes[i] == b'"' {
            let start = i;
            i += 1;
            while i < len {
                if bytes[i] == b'\\' && i + 1 < len {
                    i += 2;
                    continue;
                }
                if bytes[i] == b'"' {
                    i += 1;
                    break;
                }
                i += 1;
            }
            out.push_str(&with_urls[start..i]);
            continue;
        }
        let fn_len = if with_urls[i..]
            .get(..9)
            .is_some_and(|p| p.eq_ignore_ascii_case("counters("))
        {
            Some(9)
        } else if with_urls[i..]
            .get(..8)
            .is_some_and(|p| p.eq_ignore_ascii_case("counter("))
        {
            Some(8)
        } else {
            None
        };
        if let Some(fl) = fn_len {
            if let Some(close_rel) = with_urls[i + fl..].find(')') {
                let inner = &with_urls[i + fl..i + fl + close_rel];
                let fname = with_urls[i..i + fl].to_ascii_lowercase();
                let mut parts: Vec<&str> = inner.split(',').map(str::trim).collect();
                let is_counters = fl == 9;
                if (!is_counters && parts.len() == 2 && parts[1].eq_ignore_ascii_case("decimal"))
                    || (is_counters && parts.len() == 3 && parts[2].eq_ignore_ascii_case("decimal"))
                {
                    parts.pop();
                }
                out.push_str(&fname);
                out.push_str(&parts.join(", "));
                out.push(')');
                i += fl + close_rel + 1;
                continue;
            }
        }
        let ch = with_urls[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}
