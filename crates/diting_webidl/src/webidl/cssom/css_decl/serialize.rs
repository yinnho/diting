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
    let merge_outline = match (
        map.get("outline-width"),
        map.get("outline-style"),
        map.get("outline-color"),
    ) {
        (Some(&(w, pw)), Some(&(s, ps)), Some(&(c, pc)))
            if !w.is_empty() && !s.is_empty() && !c.is_empty() =>
        {
            pw == ps && pw == pc && {
                let any_wide =
                    is_css_wide_keyword(w) || is_css_wide_keyword(s) || is_css_wide_keyword(c);
                !any_wide || (w == s && s == c)
            }
        }
        _ => false,
    };
    let merge_list_style = match (
        map.get("list-style-position"),
        map.get("list-style-image"),
        map.get("list-style-type"),
    ) {
        (Some(&(p, pp)), Some(&(i, pi)), Some(&(t, pt)))
            if !p.is_empty() && !i.is_empty() && !t.is_empty() =>
        {
            pp == pi && pp == pt && {
                let any_wide =
                    is_css_wide_keyword(p) || is_css_wide_keyword(i) || is_css_wide_keyword(t);
                !any_wide || (p == i && i == t)
            }
        }
        _ => false,
    };
    let merge_border = can_merge_border_all(&map);

    let mut emitted_overflow = false;
    let mut emitted_flex = false;
    let mut emitted_bg_pos = false;
    let mut emitted_outline = false;
    let mut emitted_list_style = false;
    let mut emitted_border = false;
    #[rustfmt::skip]
    const BOX_SHORTHANDS: &[&str] = &[
        "padding", "padding-inline", "padding-block", "margin", "margin-inline", "margin-block",
        "inset", "inset-inline", "inset-block", "gap", "border-width", "border-style",
        "border-color",
    ];
    let mut box_merge: [bool; 13] = [false; 13];
    let mut box_emitted: [bool; 13] = [false; 13];
    for (bi, &sh) in BOX_SHORTHANDS.iter().enumerate() {
        if merge_border && matches!(sh, "border-width" | "border-style" | "border-color") {
            continue;
        }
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
    let any_border_box_merge = box_merge[10] || box_merge[11] || box_merge[12];
    let mut side_merge: [bool; 4] = [false; 4];
    let mut side_emitted: [bool; 4] = [false; 4];
    if !merge_border && !any_border_box_merge {
        for (si, &(_, w_k, s_k, c_k)) in BORDER_SIDE_GROUPS.iter().enumerate() {
            if let (Some(&(w, pw)), Some(&(s, ps)), Some(&(c, pc))) =
                (map.get(w_k), map.get(s_k), map.get(c_k))
            {
                if !w.is_empty() && !s.is_empty() && !c.is_empty() && pw == ps && pw == pc {
                    let any_wide =
                        is_css_wide_keyword(w) || is_css_wide_keyword(s) || is_css_wide_keyword(c);
                    if !any_wide || (w == s && s == c) {
                        side_merge[si] = true;
                    }
                }
            }
        }
    }

    let mut out = String::new();
    let mut count = 0usize;
    for (k, v, imp) in effective_entries {
        if merge_border && is_border_shorthand_member(k.as_str()) {
            if !emitted_border {
                emitted_border = true;
                let (w, b_imp) = map["border-top-width"];
                let (s, _) = map["border-top-style"];
                let (c, _) = map["border-top-color"];
                if count > 0 {
                    out.push_str("; ");
                }
                count += 1;
                out.push_str("border: ");
                out.push_str(&format_border_triplet(w, s, c));
                if b_imp {
                    out.push_str(" !important");
                }
            }
            continue;
        }
        let mut handled_side = false;
        for (si, &(sh_name, w_k, s_k, c_k)) in BORDER_SIDE_GROUPS.iter().enumerate() {
            if !side_merge[si] {
                continue;
            }
            if k == w_k || k == s_k || k == c_k {
                handled_side = true;
                if !side_emitted[si] {
                    side_emitted[si] = true;
                    let (w, s_imp) = map[w_k];
                    let (s, _) = map[s_k];
                    let (c, _) = map[c_k];
                    if count > 0 {
                        out.push_str("; ");
                    }
                    count += 1;
                    out.push_str(sh_name);
                    out.push_str(": ");
                    out.push_str(&format_border_triplet(w, s, c));
                    if s_imp {
                        out.push_str(" !important");
                    }
                }
                break;
            }
        }
        if handled_side {
            continue;
        }
        if merge_outline
            && matches!(
                k.as_str(),
                "outline-width" | "outline-style" | "outline-color"
            )
        {
            if !emitted_outline {
                emitted_outline = true;
                let (w, o_imp) = map["outline-width"];
                let (s, _) = map["outline-style"];
                let (c, _) = map["outline-color"];
                if count > 0 {
                    out.push_str("; ");
                }
                count += 1;
                out.push_str("outline: ");
                out.push_str(&format_border_triplet(w, s, c));
                if o_imp {
                    out.push_str(" !important");
                }
            }
            continue;
        }
        if merge_list_style
            && matches!(
                k.as_str(),
                "list-style-position" | "list-style-image" | "list-style-type"
            )
        {
            if !emitted_list_style {
                emitted_list_style = true;
                let (p, l_imp) = map["list-style-position"];
                let (i, _) = map["list-style-image"];
                let (t, _) = map["list-style-type"];
                if count > 0 {
                    out.push_str("; ");
                }
                count += 1;
                out.push_str("list-style: ");
                out.push_str(&format_list_style_triplet(p, i, t));
                if l_imp {
                    out.push_str(" !important");
                }
            }
            continue;
        }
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

const BORDER_SIDE_GROUPS: [(&str, &str, &str, &str); 4] = [
    (
        "border-top",
        "border-top-width",
        "border-top-style",
        "border-top-color",
    ),
    (
        "border-right",
        "border-right-width",
        "border-right-style",
        "border-right-color",
    ),
    (
        "border-bottom",
        "border-bottom-width",
        "border-bottom-style",
        "border-bottom-color",
    ),
    (
        "border-left",
        "border-left-width",
        "border-left-style",
        "border-left-color",
    ),
];

fn is_border_shorthand_member(prop: &str) -> bool {
    prop == "border-image"
        || BORDER_SIDE_GROUPS
            .iter()
            .any(|&(_, w, s, c)| prop == w || prop == s || prop == c)
}

fn can_merge_border_all(map: &HashMap<&str, (&str, bool)>) -> bool {
    let Some(&(bi_v, bi_p)) = map.get("border-image") else {
        return false;
    };
    let Some(&(tw, tp)) = map.get("border-top-width") else {
        return false;
    };
    let Some(&(ts, tsp)) = map.get("border-top-style") else {
        return false;
    };
    let Some(&(tc, tcp)) = map.get("border-top-color") else {
        return false;
    };
    if tw.is_empty() || ts.is_empty() || tc.is_empty() || bi_v.is_empty() {
        return false;
    }
    if bi_p != tp || tsp != tp || tcp != tp {
        return false;
    }
    for &(_, wk, sk, ck) in &BORDER_SIDE_GROUPS[1..] {
        let (Some(&(w, wp)), Some(&(s, sp)), Some(&(c, cp))) =
            (map.get(wk), map.get(sk), map.get(ck))
        else {
            return false;
        };
        if wp != tp || sp != tp || cp != tp || w != tw || s != ts || c != tc {
            return false;
        }
    }
    let any_wide = is_css_wide_keyword(tw)
        || is_css_wide_keyword(ts)
        || is_css_wide_keyword(tc)
        || is_css_wide_keyword(bi_v);
    if any_wide {
        tw == ts && ts == tc && tc == bi_v
    } else {
        bi_v.eq_ignore_ascii_case("none")
    }
}

pub(crate) fn format_border_triplet(w: &str, s: &str, c: &str) -> String {
    if is_css_wide_keyword(w) && w == s && s == c {
        return w.to_string();
    }
    let mut parts: Vec<&str> = Vec::with_capacity(3);
    if !w.eq_ignore_ascii_case("medium") {
        parts.push(w);
    }
    if !s.eq_ignore_ascii_case("none") {
        parts.push(s);
    }
    if !c.eq_ignore_ascii_case("currentcolor") {
        parts.push(c);
    }
    if parts.is_empty() {
        "none".to_string()
    } else {
        parts.join(" ")
    }
}

pub(crate) fn format_list_style_triplet(pos: &str, img: &str, typ: &str) -> String {
    if is_css_wide_keyword(pos) && pos == img && img == typ {
        return pos.to_string();
    }
    let mut parts: Vec<&str> = Vec::with_capacity(3);
    if !pos.eq_ignore_ascii_case("outside") {
        parts.push(pos);
    }
    if !img.eq_ignore_ascii_case("none") {
        parts.push(img);
    }
    if !typ.eq_ignore_ascii_case("disc") || parts.is_empty() {
        parts.push(typ);
    }
    parts.join(" ")
}

fn split_ws_parens(raw: &str) -> Option<Vec<String>> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut depth = 0i32;
    let mut quote: u8 = 0;
    for ch in raw.chars() {
        if quote != 0 {
            cur.push(ch);
            if ch as u32 == u32::from(quote) {
                quote = 0;
            }
            continue;
        }
        match ch {
            '"' | '\'' => {
                quote = ch as u8;
                cur.push(ch);
            }
            '(' | '[' => {
                depth += 1;
                cur.push(ch);
            }
            ')' | ']' => {
                depth -= 1;
                if depth < 0 {
                    return None;
                }
                cur.push(ch);
            }
            c if depth == 0 && c.is_whitespace() => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            _ => cur.push(ch),
        }
    }
    if depth != 0 || quote != 0 {
        return None;
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    Some(out)
}

fn is_border_style_kw(tok: &str) -> bool {
    matches!(
        tok.to_ascii_lowercase().as_str(),
        "none"
            | "hidden"
            | "dotted"
            | "dashed"
            | "solid"
            | "double"
            | "groove"
            | "ridge"
            | "inset"
            | "outset"
    )
}

fn is_outline_style_kw(tok: &str) -> bool {
    tok.eq_ignore_ascii_case("auto") || is_border_style_kw(tok)
}

fn is_line_width_tok(tok: &str) -> bool {
    let low = tok.to_ascii_lowercase();
    if matches!(low.as_str(), "thin" | "medium" | "thick") {
        return true;
    }
    if low.contains('(') && low.ends_with(')') {
        let head = low.split('(').next().unwrap_or("");
        return matches!(head, "calc" | "min" | "max" | "clamp");
    }
    if let Ok(n) = low.parse::<f64>() {
        return n == 0.0;
    }
    let bytes = low.as_bytes();
    let mut i = usize::from(bytes.first().is_some_and(|&b| b == b'+'));
    if bytes.first() == Some(&b'-') {
        return false;
    }
    let mut has_digit = false;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        has_digit = true;
        i += 1;
    }
    if i < bytes.len() && bytes[i] == b'.' {
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            has_digit = true;
            i += 1;
        }
    }
    if !has_digit || i >= bytes.len() {
        return false;
    }
    matches!(
        &low[i..],
        "px" | "em"
            | "rem"
            | "vh"
            | "vw"
            | "ch"
            | "ex"
            | "q"
            | "mm"
            | "cm"
            | "in"
            | "pt"
            | "pc"
            | "lh"
            | "rlh"
    )
}

fn parse_line_shorthand(raw: &str, is_outline: bool) -> Option<(String, String, String)> {
    let toks = split_ws_parens(raw)?;
    if toks.is_empty() || toks.len() > 3 {
        return None;
    }
    let mut width: Option<String> = None;
    let mut style: Option<String> = None;
    let mut color: Option<String> = None;
    for tok in toks {
        let low = tok.to_ascii_lowercase();
        let is_st = if is_outline {
            is_outline_style_kw(&tok)
        } else {
            is_border_style_kw(&tok)
        };
        if width.is_none() && is_line_width_tok(&tok) {
            let norm = if low == "0" {
                "0px".to_string()
            } else {
                canonicalize_css_numeric_tokens(&low)
            };
            width = Some(norm);
        } else if style.is_none() && is_st {
            style = Some(low);
        } else if color.is_none() {
            let c = if is_outline && (low == "auto" || low == "invert") {
                Some(low)
            } else {
                helpers::canonicalize_specified_color(&tok)
            };
            color = Some(c?);
        } else {
            return None;
        }
    }
    Some((
        width.unwrap_or_else(|| "medium".to_string()),
        style.unwrap_or_else(|| "none".to_string()),
        color.unwrap_or_else(|| "currentcolor".to_string()),
    ))
}

fn parse_list_style_shorthand(raw: &str) -> Option<(String, String, String)> {
    let toks = split_ws_parens(raw)?;
    if toks.is_empty() || toks.len() > 3 {
        return None;
    }
    let mut pos: Option<String> = None;
    let mut img: Option<String> = None;
    let mut typ: Option<String> = None;
    let mut none_count = 0usize;
    for tok in toks {
        let low = tok.to_ascii_lowercase();
        if low == "none" {
            none_count += 1;
            continue;
        }
        if pos.is_none() && (low == "inside" || low == "outside") {
            pos = Some(low);
        } else if img.is_none()
            && (low.starts_with("url(")
                || low.starts_with("linear-gradient(")
                || low.starts_with("radial-gradient(")
                || low.starts_with("image-set("))
        {
            img = Some(helpers::canonicalize_url_tokens(&tok));
        } else if typ.is_none() {
            typ = Some(tok);
        } else {
            return None;
        }
    }
    if none_count > 2 {
        return None;
    }
    if none_count == 2 {
        if img.is_some() || typ.is_some() {
            return None;
        }
        img = Some("none".to_string());
        typ = Some("none".to_string());
    } else if none_count == 1 {
        if img.is_none() && typ.is_none() {
            img = Some("none".to_string());
            typ = Some("none".to_string());
        } else if img.is_none() {
            img = Some("none".to_string());
        } else if typ.is_none() {
            typ = Some("none".to_string());
        } else {
            return None;
        }
    }
    Some((
        pos.unwrap_or_else(|| "outside".to_string()),
        img.unwrap_or_else(|| "none".to_string()),
        typ.unwrap_or_else(|| "disc".to_string()),
    ))
}

/// Expand `border`, `border-{top,right,bottom,left}`, `outline`, and
/// `list-style` into constituent longhands (`Some(None)` on invalid syntax,
/// `None` if `prop` is not handled here).
pub(crate) fn expand_compound_shorthand(
    prop: &str,
    raw_val: &str,
) -> Option<Option<Vec<(&'static str, String)>>> {
    let trimmed = raw_val.trim();
    if is_css_wide_keyword(trimmed) {
        let kw = trimmed.to_ascii_lowercase();
        let lhs = match prop {
            "border" => Some(
                &[
                    "border-top-width",
                    "border-top-style",
                    "border-top-color",
                    "border-right-width",
                    "border-right-style",
                    "border-right-color",
                    "border-bottom-width",
                    "border-bottom-style",
                    "border-bottom-color",
                    "border-left-width",
                    "border-left-style",
                    "border-left-color",
                    "border-image",
                ][..],
            ),
            "border-top" => Some(&["border-top-width", "border-top-style", "border-top-color"][..]),
            "border-right" => Some(
                &[
                    "border-right-width",
                    "border-right-style",
                    "border-right-color",
                ][..],
            ),
            "border-bottom" => Some(
                &[
                    "border-bottom-width",
                    "border-bottom-style",
                    "border-bottom-color",
                ][..],
            ),
            "border-left" => Some(
                &[
                    "border-left-width",
                    "border-left-style",
                    "border-left-color",
                ][..],
            ),
            "outline" => Some(&["outline-width", "outline-style", "outline-color"][..]),
            "list-style" => {
                Some(&["list-style-position", "list-style-image", "list-style-type"][..])
            }
            _ => None,
        }?;
        return Some(Some(lhs.iter().map(|&lh| (lh, kw.clone())).collect()));
    }
    match prop {
        "border" => {
            let Some((w, s, c)) = parse_line_shorthand(trimmed, false) else {
                return Some(None);
            };
            let mut out = Vec::with_capacity(13);
            for &(_, wk, sk, ck) in &BORDER_SIDE_GROUPS {
                out.push((wk, w.clone()));
                out.push((sk, s.clone()));
                out.push((ck, c.clone()));
            }
            out.push(("border-image", "none".to_string()));
            Some(Some(out))
        }
        "border-top" | "border-right" | "border-bottom" | "border-left" => {
            let Some((w, s, c)) = parse_line_shorthand(trimmed, false) else {
                return Some(None);
            };
            let (_, wk, sk, ck) = BORDER_SIDE_GROUPS
                .iter()
                .copied()
                .find(|&(name, _, _, _)| name == prop)
                .unwrap();
            Some(Some(vec![(wk, w), (sk, s), (ck, c)]))
        }
        "outline" => {
            let Some((w, s, c)) = parse_line_shorthand(trimmed, true) else {
                return Some(None);
            };
            Some(Some(vec![
                ("outline-width", w),
                ("outline-style", s),
                ("outline-color", c),
            ]))
        }
        "list-style" => {
            let Some((p, i, t)) = parse_list_style_shorthand(trimmed) else {
                return Some(None);
            };
            Some(Some(vec![
                ("list-style-position", p),
                ("list-style-image", i),
                ("list-style-type", t),
            ]))
        }
        _ => None,
    }
}

pub(crate) fn reconstruct_compound_shorthand<'a>(
    k_str: &str,
    get: impl Fn(&str) -> Option<(&'a str, bool)>,
) -> Option<String> {
    match k_str {
        "border" => {
            let (tw, tp) = get("border-top-width").filter(|(s, _)| !s.is_empty())?;
            let (ts, tsp) = get("border-top-style").filter(|(s, _)| !s.is_empty())?;
            let (tc, tcp) = get("border-top-color").filter(|(s, _)| !s.is_empty())?;
            let (bi, bip) = get("border-image").filter(|(s, _)| !s.is_empty())?;
            if tp != tsp || tp != tcp || tp != bip {
                return Some(String::new());
            }
            for &(_, wk, sk, ck) in &BORDER_SIDE_GROUPS[1..] {
                let (Some((w, wp)), Some((s, sp)), Some((c, cp))) = (get(wk), get(sk), get(ck))
                else {
                    return Some(String::new());
                };
                if wp != tp || sp != tp || cp != tp || w != tw || s != ts || c != tc {
                    return Some(String::new());
                }
            }
            let any_wide = is_css_wide_keyword(tw)
                || is_css_wide_keyword(ts)
                || is_css_wide_keyword(tc)
                || is_css_wide_keyword(bi);
            if any_wide {
                return Some(if tw == ts && ts == tc && tc == bi {
                    tw.to_string()
                } else {
                    String::new()
                });
            }
            if !bi.eq_ignore_ascii_case("none") {
                return Some(String::new());
            }
            Some(format_border_triplet(tw, ts, tc))
        }
        "border-top" | "border-right" | "border-bottom" | "border-left" => {
            let (_, wk, sk, ck) = BORDER_SIDE_GROUPS
                .iter()
                .copied()
                .find(|&(name, _, _, _)| name == k_str)
                .unwrap();
            let (w, pw) = get(wk).filter(|(s, _)| !s.is_empty())?;
            let (s, ps) = get(sk).filter(|(s, _)| !s.is_empty())?;
            let (c, pc) = get(ck).filter(|(s, _)| !s.is_empty())?;
            if pw != ps || pw != pc {
                return Some(String::new());
            }
            let any_wide =
                is_css_wide_keyword(w) || is_css_wide_keyword(s) || is_css_wide_keyword(c);
            if any_wide && !(w == s && s == c) {
                return Some(String::new());
            }
            Some(format_border_triplet(w, s, c))
        }
        "outline" => {
            let (w, pw) = get("outline-width").filter(|(s, _)| !s.is_empty())?;
            let (s, ps) = get("outline-style").filter(|(s, _)| !s.is_empty())?;
            let (c, pc) = get("outline-color").filter(|(s, _)| !s.is_empty())?;
            if pw != ps || pw != pc {
                return Some(String::new());
            }
            let any_wide =
                is_css_wide_keyword(w) || is_css_wide_keyword(s) || is_css_wide_keyword(c);
            if any_wide && !(w == s && s == c) {
                return Some(String::new());
            }
            Some(format_border_triplet(w, s, c))
        }
        "list-style" => {
            let (p, pp) = get("list-style-position").filter(|(s, _)| !s.is_empty())?;
            let (i, pi) = get("list-style-image").filter(|(s, _)| !s.is_empty())?;
            let (t, pt) = get("list-style-type").filter(|(s, _)| !s.is_empty())?;
            if pp != pi || pp != pt {
                return Some(String::new());
            }
            let any_wide =
                is_css_wide_keyword(p) || is_css_wide_keyword(i) || is_css_wide_keyword(t);
            if any_wide && !(p == i && i == t) {
                return Some(String::new());
            }
            Some(format_list_style_triplet(p, i, t))
        }
        _ => None,
    }
}

/// Validate `@page` descriptors `page-orientation` and `size` (CSS Paged Media 3).
pub(crate) fn validate_page_descriptor_value(prop: &str, trimmed: &str) -> Option<String> {
    if is_css_wide_keyword(trimmed) {
        return Some(trimmed.to_ascii_lowercase());
    }
    if crate::webidl::cssom::css_rules_keyframes::contains_var_ci(trimmed) {
        return Some(trimmed.to_string());
    }
    match prop {
        "page-orientation" => {
            let low = trimmed.to_ascii_lowercase();
            matches!(low.as_str(), "upright" | "rotate-left" | "rotate-right").then_some(low)
        }
        "size" => {
            let toks: Vec<String> = trimmed
                .split_whitespace()
                .map(|t| t.to_ascii_lowercase())
                .collect();
            if toks.is_empty() || toks.len() > 2 {
                return None;
            }
            let is_orient = |t: &str| matches!(t, "portrait" | "landscape");
            let is_page_sz = |t: &str| {
                matches!(
                    t,
                    "a5" | "a4"
                        | "a3"
                        | "b5"
                        | "b4"
                        | "jis-b5"
                        | "jis-b4"
                        | "letter"
                        | "legal"
                        | "ledger"
                )
            };
            let is_len =
                |t: &str| is_line_width_tok(t) && !matches!(t, "thin" | "medium" | "thick");
            match toks.as_slice() {
                [a] if a == "auto" || is_orient(a) || is_page_sz(a) || is_len(a) => {
                    Some(canonicalize_css_numeric_tokens(a))
                }
                [a, b] if is_len(a) && is_len(b) => Some(format!(
                    "{} {}",
                    canonicalize_css_numeric_tokens(a),
                    canonicalize_css_numeric_tokens(b)
                )),
                [a, b] if (is_page_sz(a) && is_orient(b)) || (is_orient(a) && is_page_sz(b)) => {
                    if is_page_sz(a) {
                        Some(format!("{a} {b}"))
                    } else {
                        Some(format!("{b} {a}"))
                    }
                }
                _ => None,
            }
        }
        _ => None,
    }
}

/// Resolve every `url(...)` inside a CSS image-list value against `base_url`.
pub(crate) fn resolve_css_urls_with_base(val: &str, base_url: &str) -> String {
    let Ok(base) = url::Url::parse(base_url) else {
        return val.to_string();
    };
    let bytes = val.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len + 32);
    let mut i = 0usize;
    while i < len {
        if val[i..]
            .get(..4)
            .is_some_and(|p| p.eq_ignore_ascii_case("url("))
        {
            let start = i;
            i += 4;
            let mut q = 0u8;
            let mut closed = false;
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
                    closed = true;
                    i += 1;
                    break;
                } else {
                    i += 1;
                }
            }
            if !closed {
                out.push_str(&val[start..i]);
                continue;
            }
            let inner = val[start + 4..i - 1].trim();
            let raw_u = if (inner.starts_with('"') && inner.ends_with('"') && inner.len() >= 2)
                || (inner.starts_with('\'') && inner.ends_with('\'') && inner.len() >= 2)
            {
                &inner[1..inner.len() - 1]
            } else {
                inner
            };
            if let Ok(abs) = base.join(raw_u) {
                out.push_str("url(\"");
                out.push_str(&helpers::serialize_css_string_inner(abs.as_str()));
                out.push_str("\")");
            } else {
                out.push_str(&val[start..i]);
            }
            continue;
        }
        let ch = val[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn unescape_css_ident(raw: &str) -> Option<String> {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' {
            let Some(&next) = chars.peek() else {
                out.push('\u{FFFD}');
                break;
            };
            if next == '\n' || next == '\r' || next == '\x0c' {
                return None;
            }
            if next.is_ascii_hexdigit() {
                let mut val = 0u32;
                let mut digits = 0;
                while digits < 6 {
                    if let Some(&h) = chars.peek() {
                        if let Some(d) = h.to_digit(16) {
                            val = (val << 4) | d;
                            digits += 1;
                            chars.next();
                            continue;
                        }
                    }
                    break;
                }
                if let Some(&ws) = chars.peek() {
                    if ws == '\r' {
                        chars.next();
                        if chars.peek() == Some(&'\n') {
                            chars.next();
                        }
                    } else if matches!(ws, ' ' | '\t' | '\n' | '\x0c') {
                        chars.next();
                    }
                }
                let decoded = if val == 0 || (0xD800..=0xDFFF).contains(&val) || val > 0x10_FFFF {
                    '\u{FFFD}'
                } else {
                    char::from_u32(val).unwrap_or('\u{FFFD}')
                };
                out.push(decoded);
            } else {
                out.push(chars.next().unwrap());
            }
        } else if c.is_ascii_whitespace() {
            return None;
        } else {
            out.push(c);
        }
    }
    Some(out)
}

pub(super) fn normalize_css_prop_name(raw_k: &str, from_css_block: bool) -> String {
    let t = raw_k.trim();
    if t.is_empty() {
        return String::new();
    }
    if t.starts_with("--") {
        let name = if from_css_block && t.contains('\\') {
            match unescape_css_ident(t) {
                Some(u) => u,
                None => return String::new(),
            }
        } else if from_css_block && t.bytes().any(|b| b.is_ascii_whitespace()) {
            return String::new();
        } else {
            t.to_string()
        };
        return if name.len() > 2 { name } else { String::new() };
    }
    if from_css_block {
        return t.to_ascii_lowercase();
    }
    let starts_upper = t.as_bytes().first().is_some_and(u8::is_ascii_uppercase);
    let is_vendor_pascal = t.starts_with("Webkit") || t.starts_with("Moz");
    if t.contains('-')
        || t.bytes().all(|b| !b.is_ascii_lowercase())
        || (starts_upper && !is_vendor_pascal)
    {
        return t.to_ascii_lowercase();
    }
    crate::webidl::cssom::css_dom::camel_to_kebab(t)
}
