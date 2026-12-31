//! Pure HTML string splitting helpers for `_IframeDocument` population.

use std::borrow::Cow;

#[cfg(target_arch = "aarch64")]
#[cfg_attr(not(debug_assertions), inline(always))]
fn find_byte(haystack: &[u8], needle: u8, from: usize) -> Option<usize> {
    use std::arch::aarch64::{
        vceqq_u8, vdupq_n_u8, vget_high_u8, vget_lane_u64, vget_low_u8, vld1q_u8, vmaxvq_u8,
        vreinterpret_u64_u8,
    };
    let len = haystack.len();
    let mut i = from;
    unsafe {
        let ptr = haystack.as_ptr();
        let target = vdupq_n_u8(needle);
        while i + 16 <= len {
            let eq = vceqq_u8(vld1q_u8(ptr.add(i)), target);
            if vmaxvq_u8(eq) != 0 {
                let lo = vget_lane_u64(vreinterpret_u64_u8(vget_low_u8(eq)), 0);
                if lo != 0 {
                    return Some(i + (lo.trailing_zeros() as usize >> 3));
                }
                let hi = vget_lane_u64(vreinterpret_u64_u8(vget_high_u8(eq)), 0);
                return Some(i + 8 + (hi.trailing_zeros() as usize >> 3));
            }
            i += 16;
        }
    }
    while i < len {
        if haystack[i] == needle {
            return Some(i);
        }
        i += 1;
    }
    None
}

#[cfg(not(target_arch = "aarch64"))]
#[cfg_attr(not(debug_assertions), inline(always))]
fn find_byte(haystack: &[u8], needle: u8, from: usize) -> Option<usize> {
    let len = haystack.len();
    let mut i = from;
    let rep = u64::from(needle) * 0x0101_0101_0101_0101;
    while i + 8 <= len {
        let w = u64::from_le_bytes(haystack[i..i + 8].try_into().unwrap()) ^ rep;
        let zero = w.wrapping_sub(0x0101_0101_0101_0101) & !w & 0x8080_8080_8080_8080;
        if zero != 0 {
            return Some(i + (zero.trailing_zeros() as usize >> 3));
        }
        i += 8;
    }
    while i < len {
        if haystack[i] == needle {
            return Some(i);
        }
        i += 1;
    }
    None
}

pub(super) fn find_tag_ci(haystack: &str, needle_lower: &str, from: usize) -> Option<usize> {
    let h = haystack.as_bytes();
    let n = needle_lower.as_bytes();
    if n.is_empty() || from + n.len() > h.len() {
        return None;
    }
    let first = n[0];
    if !first.is_ascii_alphabetic() {
        let mut pos = from;
        let limit = h.len() - n.len();
        let second = n.get(1).copied();
        while pos <= limit {
            let i = find_byte(h, first, pos)?;
            if i > limit {
                return None;
            }
            if second.is_none_or(|b1| (h[i + 1] | 0x20) == (b1 | 0x20))
                && h[i + 1..i + n.len()].eq_ignore_ascii_case(&n[1..])
            {
                return Some(i);
            }
            pos = i + 1;
        }
        return None;
    }
    for i in from..=(h.len() - n.len()) {
        if h[i..i + n.len()].eq_ignore_ascii_case(n) {
            return Some(i);
        }
    }
    None
}

#[inline]
fn raw_text_close_pat(tag: &str) -> Option<&'static str> {
    if tag.eq_ignore_ascii_case("script") {
        Some("</script")
    } else if tag.eq_ignore_ascii_case("style") {
        Some("</style")
    } else if tag.eq_ignore_ascii_case("textarea") {
        Some("</textarea")
    } else if tag.eq_ignore_ascii_case("title") {
        Some("</title")
    } else if tag.eq_ignore_ascii_case("xmp") {
        Some("</xmp")
    } else {
        None
    }
}

#[inline]
fn implicit_head_close_pat(tag: &str) -> Option<&'static str> {
    if tag.eq_ignore_ascii_case("style") {
        Some("</style")
    } else if tag.eq_ignore_ascii_case("script") {
        Some("</script")
    } else if tag.eq_ignore_ascii_case("title") {
        Some("</title")
    } else if tag.eq_ignore_ascii_case("noscript") {
        Some("</noscript")
    } else if tag.eq_ignore_ascii_case("template") {
        Some("</template")
    } else {
        None
    }
}

fn skip_ascii_ws(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    i
}

/// HTML5 §13.2.6.4.4 implicit `<head>` splitting when neither an explicit
/// `<head>` nor an explicit `<body>` tag is present: leading metadata/head
/// elements (`<style>`, `<script>`, `<title>`, `<noscript>`, `<template>`,
/// `<meta>`, `<link>`, `<base>`) plus surrounding comments/whitespace belong
/// in `<head>`, and everything starting at the first body element or text node
/// belongs in `<body>`.
fn split_implicit_head_body(html: &str) -> Option<(String, String)> {
    let mut s = html.trim_start();
    if s.get(..9)
        .is_some_and(|p| p.eq_ignore_ascii_case("<!doctype"))
        && let Some(gt) = s.find('>')
    {
        s = &s[gt + 1..];
    }
    let stripped_html = strip_tags_ci(s, &["html"]);
    let src: &str = stripped_html.as_ref();
    let bytes = src.as_bytes();
    let mut pos = 0usize;
    let mut head_end = 0usize;
    let mut saw_head_el = false;

    loop {
        let i = skip_ascii_ws(bytes, pos);
        if i >= bytes.len() || bytes[i] != b'<' {
            break;
        }
        // HTML comment `<!-- ... -->`
        if src[i..].starts_with("<!--") {
            let Some(end_rel) = src[i + 4..].find("-->") else {
                break;
            };
            pos = i + 4 + end_rel + 3;
            continue;
        }
        let rem = &src[i + 1..];
        let name_len = rem.bytes().take_while(|b| b.is_ascii_alphabetic()).count();
        if name_len == 0 {
            break;
        }
        let tag = &rem[..name_len];
        let after_name = i + 1 + name_len;
        if !is_tag_delim(bytes.get(after_name).copied(), true) {
            break;
        }
        let Some(gt_rel) = src[after_name..].find('>') else {
            break;
        };
        let open_end = after_name + gt_rel + 1;
        if tag.eq_ignore_ascii_case("meta")
            || tag.eq_ignore_ascii_case("link")
            || tag.eq_ignore_ascii_case("base")
        {
            saw_head_el = true;
            pos = open_end;
            head_end = pos;
        } else if let Some(close_pat) = implicit_head_close_pat(tag) {
            let Some(close_idx) = find_tag_ci(src, close_pat, open_end) else {
                break;
            };
            let after_close = close_idx + close_pat.len();
            let Some(cgt_rel) = src[after_close..].find('>') else {
                break;
            };
            saw_head_el = true;
            pos = after_close + cgt_rel + 1;
            head_end = pos;
        } else {
            break;
        }
    }

    if !saw_head_el {
        return None;
    }
    let head_part = src[..head_end].to_string();
    let body_part = src[head_end..].trim_start().to_string();
    Some((head_part, body_part))
}

/// Find a structural HTML tag token (case-insensitive) at or after `from`,
/// skipping HTML comments (`<!-- ... -->`) and raw-text / escapable-raw-text
/// element bodies (`<script>`, `<style>`, `<textarea>`, `<title>`, `<xmp>`)
/// so string literals like `'data:text/html,<body ...>'` inside `<script>` are
/// never mistaken for structural `<body>`/`<head>` tags.
#[cfg_attr(not(debug_assertions), inline(always))]
fn find_structural_tag_ci(haystack: &str, needle_lower: &str, from: usize) -> Option<usize> {
    let h = haystack.as_bytes();
    let n = needle_lower.as_bytes();
    if n.is_empty() || from + n.len() > h.len() {
        return None;
    }
    let limit = h.len() - n.len();
    let n1_opt = n.get(1).copied().map(|b| b | 0x20);
    let mut i = 0usize;
    while i <= limit {
        i = find_byte(h, b'<', i)?;
        if i > limit {
            return None;
        }
        let b1 = h[i + 1];
        if b1 == b'!' && h.get(i + 2..i + 4) == Some(b"--") {
            let end = haystack[i + 4..].find("-->")?;
            i = i + 4 + end + 3;
            continue;
        }
        if i >= from
            && n1_opt.is_none_or(|n1| (b1 | 0x20) == n1)
            && h[i + 1..i + n.len()].eq_ignore_ascii_case(&n[1..])
        {
            return Some(i);
        }
        // Skip bodies of raw-text / escapable-raw-text elements (`<script>`,
        // `<style>`, `<textarea>`, `<title>`, `<xmp>`). Fast-reject the ~90% of
        // tags whose first character isn't `s`/`t`/`x` (including all `</...>`).
        let b1_lc = b1 | 0x20;
        if matches!(b1_lc, b's' | b't' | b'x') {
            let mut name_end = i + 2;
            while name_end < h.len() && h[name_end].is_ascii_alphabetic() {
                name_end += 1;
            }
            if is_tag_delim(h.get(name_end).copied(), true)
                && let Some(close_pat) = raw_text_close_pat(&haystack[i + 1..name_end])
                && let Some(gt) = find_byte(h, b'>', name_end)
            {
                let mut cp = gt + 1;
                let mut found_close = None;
                while let Some(cidx) = find_tag_ci(haystack, close_pat, cp) {
                    let after_c = cidx + close_pat.len();
                    if is_tag_delim(h.get(after_c).copied(), false)
                        && let Some(cgt) = find_byte(h, b'>', after_c)
                    {
                        found_close = Some(cgt + 1);
                        break;
                    }
                    cp = after_c;
                }
                i = found_close?;
                continue;
            }
        }
        i += 1;
    }
    None
}

fn find_next_body_or_frameset(html: &str, from: usize) -> Option<usize> {
    let find_opt_open = |slice: &str, tag: &str| {
        let mut p = from;
        while let Some(idx) = find_structural_tag_ci(slice, tag, p) {
            if is_tag_delim(slice.as_bytes().get(idx + tag.len()).copied(), true) {
                return Some(idx);
            }
            p = idx + tag.len();
        }
        None
    };
    if let Some(body_pos) = find_opt_open(html, "<body") {
        // Only scan the prefix before `<body>` for `<frameset>`, avoiding a full
        // scan to EOF across large document bodies when no `<frameset>` exists.
        if let Some(fs_pos) = find_opt_open(&html[..body_pos], "<frameset") {
            return Some(fs_pos);
        }
        return Some(body_pos);
    }
    find_opt_open(html, "<frameset")
}

pub(super) fn extract_head_inner(html: &str) -> Option<String> {
    let mut pos = 0;
    while let Some(s) = find_structural_tag_ci(html, "<head", pos) {
        let after = s + 5;
        let next = html.as_bytes().get(after).copied();
        if next.is_none()
            || next == Some(b'>')
            || next.map(|c| c.is_ascii_whitespace()).unwrap_or(false)
        {
            let gt = html[after..].find('>')? + after;
            let (close, had_close_tag) =
                if let Some(c) = find_structural_tag_ci(html, "</head>", gt + 1) {
                    (c, true)
                } else {
                    let c = find_next_body_or_frameset(html, gt + 1)?;
                    (c, false)
                };
            let mut out = html[gt + 1..close].to_string();
            // HTML5 §13.2.6.4.6 ("after head"): `<script>`, `<style>`, `<link>`,
            // `<meta>`, `<base>`, `<title>`, `<noscript>`, `<template>` between
            // `</head>` and `<body>` are appended to `<head>` rather than dropped.
            if had_close_tag {
                let after_close = close + 7;
                if let Some(next_body) = find_next_body_or_frameset(html, after_close) {
                    let between = &html[after_close..next_body];
                    if !between.trim().is_empty()
                        && let Some((extra_head, _)) = split_implicit_head_body(between)
                        && !extra_head.trim().is_empty()
                    {
                        out.push_str(&extra_head);
                    }
                }
            }
            if !out.trim().is_empty() {
                return Some(out);
            }
            return None;
        }
        pos = after;
    }
    // HTML5 implicit `<head>`: markup before an explicit `<body>` open tag
    // (such as `<style>...</style><body>...</body>` written via `doc.write`)
    // belongs in `<head>` rather than being discarded by `extract_body_content`.
    let mut bpos = 0;
    while let Some(bstart) = find_structural_tag_ci(html, "<body", bpos) {
        if !is_tag_delim(html.as_bytes().get(bstart + 5).copied(), true) {
            bpos = bstart + 5;
            continue;
        }
        let mut pre = html[..bstart].trim_start();
        if pre
            .get(..9)
            .is_some_and(|p| p.eq_ignore_ascii_case("<!doctype"))
            && let Some(gt) = pre.find('>')
        {
            pre = &pre[gt + 1..];
        }
        let cleaned = strip_tags_ci(pre, &["html", "head"]);
        if !cleaned.trim().is_empty() {
            return Some(cleaned.into_owned());
        }
        return None;
    }
    split_implicit_head_body(html)
        .map(|(h, _)| h)
        .filter(|h| !h.trim().is_empty())
}

fn decode_basic_attr_entities(raw: &str) -> String {
    if !raw.contains('&') {
        return raw.to_string();
    }
    raw.replace("&quot;", "\"")
        .replace("&#34;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

pub(super) fn parse_open_tag_attrs(html: &str, tag_lower: &str) -> Vec<(String, String)> {
    let owned_needle;
    let needle: &str = match tag_lower {
        "html" => "<html",
        "body" => "<body",
        "frameset" => "<frameset",
        "head" => "<head",
        _ => {
            owned_needle = format!("<{tag_lower}");
            &owned_needle
        }
    };
    let mut pos = 0;
    while let Some(s) = find_structural_tag_ci(html, needle, pos) {
        let after = s + needle.len();
        let next = html.as_bytes().get(after).copied();
        if next.is_some_and(|b| b != b'>' && b != b'/' && !b.is_ascii_whitespace()) {
            pos = after;
            continue;
        }
        let bytes = html.as_bytes();
        let mut i = after;
        let mut in_quote: Option<u8> = None;
        while i < bytes.len() {
            let b = bytes[i];
            if let Some(q) = in_quote {
                if b == q {
                    in_quote = None;
                }
            } else if b == b'"' || b == b'\'' {
                in_quote = Some(b);
            } else if b == b'>' {
                break;
            }
            i += 1;
        }
        if i >= bytes.len() {
            return Vec::new();
        }
        let mut raw = &html[after..i];
        if let Some(stripped) = raw.strip_suffix('/') {
            raw = stripped;
        }
        let mut out = Vec::new();
        let ab = raw.as_bytes();
        let mut k = 0;
        while k < ab.len() {
            while k < ab.len() && ab[k].is_ascii_whitespace() {
                k += 1;
            }
            if k >= ab.len() {
                break;
            }
            let ns = k;
            while k < ab.len() && !ab[k].is_ascii_whitespace() && ab[k] != b'=' {
                k += 1;
            }
            let name = &raw[ns..k];
            while k < ab.len() && ab[k].is_ascii_whitespace() {
                k += 1;
            }
            let mut val = String::new();
            if k < ab.len() && ab[k] == b'=' {
                k += 1;
                while k < ab.len() && ab[k].is_ascii_whitespace() {
                    k += 1;
                }
                if k < ab.len() && (ab[k] == b'"' || ab[k] == b'\'') {
                    let q = ab[k];
                    k += 1;
                    let vs = k;
                    while k < ab.len() && ab[k] != q {
                        k += 1;
                    }
                    val = decode_basic_attr_entities(&raw[vs..k]);
                    if k < ab.len() {
                        k += 1;
                    }
                } else {
                    let vs = k;
                    while k < ab.len() && !ab[k].is_ascii_whitespace() {
                        k += 1;
                    }
                    val = decode_basic_attr_entities(&raw[vs..k]);
                }
            }
            if !name.is_empty()
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b':'))
            {
                out.push((name.to_ascii_lowercase(), val));
            }
        }
        return out;
    }
    Vec::new()
}

fn is_tag_delim(b: Option<u8>, allow_slash: bool) -> bool {
    match b {
        Some(b'>') => true,
        Some(b'/') if allow_slash => true,
        Some(c) if c.is_ascii_whitespace() => true,
        _ => false,
    }
}

/// Single-pass SIMD-assisted (`str::find('<')`) case-insensitive tag stripper.
/// Borrows `input` directly when no matching tags are present, and bulk-copies
/// spans between stripped tags via `push_str` instead of per-UTF8-char iteration.
fn strip_tags_ci<'a>(input: &'a str, tags_lower: &[&str]) -> Cow<'a, str> {
    let bytes = input.as_bytes();
    let mut scan = 0usize;
    let mut copy_start = 0usize;
    let mut out: Option<String> = None;
    while scan < bytes.len() {
        let Some(tag_start) = find_byte(bytes, b'<', scan) else {
            break;
        };
        let after_lt = tag_start + 1;
        if after_lt >= bytes.len() {
            break;
        }
        let is_close = bytes[after_lt] == b'/';
        let name_start = if is_close { after_lt + 1 } else { after_lt };
        let mut matched_end = None;
        for &tag in tags_lower {
            let tlen = tag.len();
            let name_end = name_start + tlen;
            if name_end <= bytes.len()
                && bytes[name_start..name_end].eq_ignore_ascii_case(tag.as_bytes())
                && is_tag_delim(bytes.get(name_end).copied(), !is_close)
            {
                matched_end = Some(name_end);
                break;
            }
        }
        if let Some(name_end) = matched_end
            && let Some(gt_rel) = input[name_end..].find('>')
        {
            let buf = out.get_or_insert_with(|| String::with_capacity(input.len()));
            buf.push_str(&input[copy_start..tag_start]);
            let after_gt = name_end + gt_rel + 1;
            copy_start = after_gt;
            scan = after_gt;
            continue;
        }
        scan = after_lt;
    }
    match out {
        Some(mut buf) => {
            buf.push_str(&input[copy_start..]);
            Cow::Owned(buf)
        }
        None => Cow::Borrowed(input),
    }
}

pub(super) fn extract_outer_frameset_inner(body_content: &str) -> Option<String> {
    let trimmed = body_content.trim_start();
    if !trimmed
        .get(..9)
        .is_some_and(|p| p.eq_ignore_ascii_case("<frameset"))
        || !is_tag_delim(trimmed.as_bytes().get(9).copied(), true)
    {
        return None;
    }
    let gt = trimmed[9..].find('>')? + 9;
    let rest = &trimmed[gt + 1..];
    let mut last_close = None;
    let mut pos = 0;
    while let Some(idx) = find_tag_ci(rest, "</frameset", pos) {
        if is_tag_delim(rest.as_bytes().get(idx + 10).copied(), false) {
            last_close = Some(idx);
        }
        pos = idx + 10;
    }
    Some(match last_close {
        Some(end) => rest[..end].to_string(),
        None => rest.to_string(),
    })
}

pub(super) fn extract_inter_head_body_ws(html: &str) -> Option<&str> {
    let hend = find_structural_tag_ci(html, "</head>", 0)?;
    let rest = &html[hend + 7..];
    let ws_len = rest.bytes().take_while(|b| b.is_ascii_whitespace()).count();
    if ws_len == 0 {
        return None;
    }
    let after = &rest[ws_len..];
    let is_body = after
        .get(..5)
        .is_some_and(|p| p.eq_ignore_ascii_case("<body"))
        && is_tag_delim(after.as_bytes().get(5).copied(), true);
    let is_frameset = after
        .get(..9)
        .is_some_and(|p| p.eq_ignore_ascii_case("<frameset"))
        && is_tag_delim(after.as_bytes().get(9).copied(), true);
    (is_body || is_frameset).then_some(&rest[..ws_len])
}

pub(super) fn extract_body_content(html: &str) -> String {
    // When an explicit `<body>` open tag is present, preserve leading
    // whitespace inside `<body>` (HTML5 "in body" mode) instead of trimming it.
    let mut bpos = 0;
    while let Some(bstart) = find_structural_tag_ci(html, "<body", bpos) {
        if !is_tag_delim(html.as_bytes().get(bstart + 5).copied(), true) {
            bpos = bstart + 5;
            continue;
        }
        if let Some(gt_rel) = html[bstart + 5..].find('>') {
            let inner = &html[bstart + 5 + gt_rel + 1..];
            let mut body = strip_tags_ci(inner, &["body", "html"]).into_owned();
            if let Some(hend) =
                find_structural_tag_ci(html, "</head>", 0).filter(|&i| i + 7 < bstart)
            {
                let between = &html[hend + 7..bstart];
                if !between.trim().is_empty() {
                    let flow = match split_implicit_head_body(between) {
                        Some((_, rest)) => rest,
                        None => between.trim_start().to_string(),
                    };
                    if !flow.is_empty() {
                        body = format!("{flow}{body}");
                    }
                }
            }
            return body;
        }
        break;
    }
    let mut s_slice = html.trim_start();
    // ^<!DOCTYPE[^>]*>
    if s_slice
        .get(..9)
        .is_some_and(|p| p.eq_ignore_ascii_case("<!doctype"))
        && let Some(gt) = s_slice.find('>')
    {
        s_slice = &s_slice[gt + 1..];
    }
    // strip </?html[^>]*>
    let mut s = strip_tags_ci(s_slice, &["html"]).into_owned();
    // strip <head(?=[>\s/])[^>]*>[\s\S]*?</head>
    let mut hpos = 0;
    while let Some(hstart) = find_structural_tag_ci(&s, "<head", hpos) {
        if !is_tag_delim(s.as_bytes().get(hstart + 5).copied(), true) {
            hpos = hstart + 5;
            continue;
        }
        let Some(gt_rel) = s[hstart + 5..].find('>') else {
            break;
        };
        let gt = hstart + 5 + gt_rel;
        let Some(hend) = find_tag_ci(&s, "</head>", gt + 1) else {
            break;
        };
        let mut next = String::with_capacity(s.len());
        next.push_str(&s[..hstart]);
        next.push_str(&s[hend + 7..]);
        s = next;
        hpos = hstart;
    }
    // strip </?body[^>]*>
    let had_explicit_head = find_tag_ci(html, "<head", 0).is_some();
    if !had_explicit_head && let Some((_, body_part)) = split_implicit_head_body(html) {
        return strip_tags_ci(&body_part, &["body"])
            .trim_start()
            .to_string();
    }
    strip_tags_ci(&s, &["body"]).trim_start().to_string()
}

#[cfg(target_arch = "aarch64")]
#[cfg_attr(not(debug_assertions), inline(always))]
fn find_first_non_ascii(bytes: &[u8]) -> Option<usize> {
    use std::arch::aarch64::{
        vcgeq_u8, vdupq_n_u8, vget_high_u8, vget_lane_u64, vget_low_u8, vld1q_u8, vmaxvq_u8,
        vreinterpret_u64_u8,
    };
    let len = bytes.len();
    let mut i = 0usize;
    unsafe {
        let ptr = bytes.as_ptr();
        while i + 16 <= len {
            let v = vld1q_u8(ptr.add(i));
            if vmaxvq_u8(v) >= 0x80 {
                let hi = vcgeq_u8(v, vdupq_n_u8(0x80));
                let lo = vget_lane_u64(vreinterpret_u64_u8(vget_low_u8(hi)), 0);
                if lo != 0 {
                    return Some(i + (lo.trailing_zeros() as usize >> 3));
                }
                let hi64 = vget_lane_u64(vreinterpret_u64_u8(vget_high_u8(hi)), 0);
                return Some(i + 8 + (hi64.trailing_zeros() as usize >> 3));
            }
            i += 16;
        }
    }
    while i < len {
        if bytes[i] >= 0x80 {
            return Some(i);
        }
        i += 1;
    }
    None
}

#[cfg(not(target_arch = "aarch64"))]
#[cfg_attr(not(debug_assertions), inline(always))]
fn find_first_non_ascii(bytes: &[u8]) -> Option<usize> {
    const HI_MASK: u64 = 0x8080_8080_8080_8080;
    let len = bytes.len();
    let mut i = 0usize;
    while i + 8 <= len {
        let w = u64::from_le_bytes(bytes[i..i + 8].try_into().unwrap());
        let hi = w & HI_MASK;
        if hi != 0 {
            return Some(i + (hi.trailing_zeros() as usize >> 3));
        }
        i += 8;
    }
    while i < len {
        if bytes[i] >= 0x80 {
            return Some(i);
        }
        i += 1;
    }
    None
}

#[cfg(target_arch = "aarch64")]
#[cfg_attr(not(debug_assertions), inline(always))]
fn widen_ascii_into(src: &[u8], out: &mut Vec<u16>) {
    use std::arch::aarch64::{vget_high_u8, vget_low_u8, vld1q_u8, vmovl_u8, vst1q_u16};
    let n = src.len();
    let base = out.len();
    out.reserve(n);
    let mut i = 0usize;
    unsafe {
        let sp = src.as_ptr();
        let dp = out.as_mut_ptr().add(base);
        while i + 16 <= n {
            let v = vld1q_u8(sp.add(i));
            vst1q_u16(dp.add(i), vmovl_u8(vget_low_u8(v)));
            vst1q_u16(dp.add(i + 8), vmovl_u8(vget_high_u8(v)));
            i += 16;
        }
        while i < n {
            *dp.add(i) = u16::from(*sp.add(i));
            i += 1;
        }
        out.set_len(base + n);
    }
}

#[cfg(not(target_arch = "aarch64"))]
#[cfg_attr(not(debug_assertions), inline(always))]
fn widen_ascii_into(src: &[u8], out: &mut Vec<u16>) {
    out.extend(src.iter().map(|&b| u16::from(b)));
}

#[cfg_attr(not(debug_assertions), inline(always))]
fn transcode_utf8_to_utf16(val: &str, ascii_prefix: usize, out: &mut Vec<u16>) {
    out.clear();
    let bytes = val.as_bytes();
    out.reserve(bytes.len());
    if ascii_prefix > 0 {
        widen_ascii_into(&bytes[..ascii_prefix], out);
    }
    let mut i = ascii_prefix;
    let len = bytes.len();
    while i < len {
        let b0 = bytes[i];
        if b0 < 0x80 {
            let rem = &bytes[i..];
            let run = find_first_non_ascii(rem).unwrap_or(rem.len());
            widen_ascii_into(&rem[..run], out);
            i += run;
            continue;
        }
        if b0 < 0xE0 {
            let cp = ((u32::from(b0 & 0x1F)) << 6) | u32::from(bytes[i + 1] & 0x3F);
            out.push(cp as u16);
            i += 2;
        } else if b0 < 0xF0 {
            let cp = ((u32::from(b0 & 0x0F)) << 12)
                | ((u32::from(bytes[i + 1] & 0x3F)) << 6)
                | u32::from(bytes[i + 2] & 0x3F);
            out.push(cp as u16);
            i += 3;
        } else {
            let cp = ((u32::from(b0 & 0x07)) << 18)
                | ((u32::from(bytes[i + 1] & 0x3F)) << 12)
                | ((u32::from(bytes[i + 2] & 0x3F)) << 6)
                | u32::from(bytes[i + 3] & 0x3F);
            let adj = cp - 0x1_0000;
            out.push((0xD800 + (adj >> 10)) as u16);
            out.push((0xDC00 + (adj & 0x3FF)) as u16);
            i += 4;
        }
    }
}

thread_local! {
    static SCRIPT_UTF16_SCRATCH: std::cell::RefCell<Vec<u16>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Fast UTF-8 `&str` -> `v8::String` conversion bypassing V8's 2-pass `simdutf`
/// UTF-8 validator: uses `new_from_one_byte` for ASCII and Latin-1, and a
/// single-pass NEON/SWAR UTF-16 expander + `new_from_two_byte` for non-Latin-1.
#[cfg_attr(not(debug_assertions), inline(always))]
pub(super) fn v8_str_fast_utf8<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    val: &str,
) -> Option<v8::Local<'s, v8::String>> {
    if val.is_empty() {
        return Some(v8::String::empty(scope));
    }
    let bytes = val.as_bytes();
    let Some(first_non_ascii) = find_first_non_ascii(bytes) else {
        return v8::String::new_from_one_byte(scope, bytes, v8::NewStringType::Normal);
    };
    if bytes[first_non_ascii..].iter().all(|&b| b < 0xC4) {
        if bytes.len() <= 4096 {
            let mut stack = [0u8; 4096];
            stack[..first_non_ascii].copy_from_slice(&bytes[..first_non_ascii]);
            let mut out = first_non_ascii;
            let mut i = first_non_ascii;
            while i < bytes.len() {
                let b = bytes[i];
                if b < 0x80 {
                    stack[out] = b;
                    out += 1;
                    i += 1;
                } else {
                    stack[out] = ((b & 0x03) << 6) | (bytes[i + 1] & 0x3F);
                    out += 1;
                    i += 2;
                }
            }
            return v8::String::new_from_one_byte(scope, &stack[..out], v8::NewStringType::Normal);
        }
        let mut latin1 = Vec::with_capacity(bytes.len());
        latin1.extend_from_slice(&bytes[..first_non_ascii]);
        let mut i = first_non_ascii;
        while i < bytes.len() {
            let b = bytes[i];
            if b < 0x80 {
                latin1.push(b);
                i += 1;
            } else {
                latin1.push(((b & 0x03) << 6) | (bytes[i + 1] & 0x3F));
                i += 2;
            }
        }
        return v8::String::new_from_one_byte(scope, &latin1, v8::NewStringType::Normal);
    }
    SCRIPT_UTF16_SCRATCH.with(|cell| {
        if let Ok(mut buf) = cell.try_borrow_mut() {
            transcode_utf8_to_utf16(val, first_non_ascii, &mut buf);
            let res = v8::String::new_from_two_byte(scope, &buf, v8::NewStringType::Normal);
            if buf.capacity() > 262_144 {
                buf.clear();
                buf.shrink_to(65_536);
            }
            res
        } else {
            let mut tmp = Vec::with_capacity(bytes.len());
            transcode_utf8_to_utf16(val, first_non_ascii, &mut tmp);
            v8::String::new_from_two_byte(scope, &tmp, v8::NewStringType::Normal)
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_tags_ci_borrows_when_unchanged_and_strips_mixed_case_and_utf8() {
        let plain = "<div>Hello 世界 🚀 <span>body</span></div>";
        let res = strip_tags_ci(plain, &["body", "html"]);
        assert!(matches!(res, Cow::Borrowed(_)));
        assert_eq!(res.as_ref(), plain);

        let mixed = "<BODY class=\"a\">hi 中文<BoDy/>mid</BODY>end</HtMl>!";
        let stripped = strip_tags_ci(mixed, &["body", "html"]);
        assert!(matches!(stripped, Cow::Owned(_)));
        assert_eq!(stripped.as_ref(), "hi 中文midend!");

        // Tag-name prefix must not be stripped (e.g. `<bodyguard>`).
        let prefix = "<bodyguard>keep</bodyguard><html5>ok</html5>";
        let kept = strip_tags_ci(prefix, &["body", "html"]);
        assert!(matches!(kept, Cow::Borrowed(_)));
        assert_eq!(kept.as_ref(), prefix);
    }

    #[test]
    fn extract_body_and_head_skip_script_and_comment_decoys() {
        let html = concat!(
            "<!DOCTYPE html><HTML lang=\"en\"><HEAD>",
            "<!-- <body>fake</body> -->",
            "<script>var s = '<body data-fake>x</body>';</script>",
            "<TITLE>Demo</TITLE></HEAD>",
            "<BODY class=\"main\"><p>real 日本語</p></BODY></HTML>"
        );
        let head = extract_head_inner(html).expect("head must exist");
        assert!(head.contains("<TITLE>Demo</TITLE>"));
        assert!(find_tag_ci(&head, "<title", 0).is_some());
        let body = extract_body_content(html);
        assert_eq!(body, "<p>real 日本語</p>");
        assert_eq!(
            parse_open_tag_attrs(html, "html"),
            vec![("lang".to_string(), "en".to_string())]
        );
        assert_eq!(
            parse_open_tag_attrs(html, "body"),
            vec![("class".to_string(), "main".to_string())]
        );
    }

    #[test]
    fn wave21a_find_byte_structural_and_v8_str_fast_utf8_parity() {
        for off in 0..=40 {
            let mut s = "x".repeat(off);
            s.push('<');
            s.push_str("body>ok</body>");
            assert_eq!(find_byte(s.as_bytes(), b'<', 0), Some(off));
            assert_eq!(find_structural_tag_ci(&s, "<body", 0), Some(off));
        }
        // Frameset before body vs body before huge content.
        let fs_first = "<head></head><frameset><frame></frameset><body></body>";
        assert_eq!(find_next_body_or_frameset(fs_first, 13), Some(13));
        let huge_body = format!(
            "<head><title>x</title></head><body>{}</body>",
            "<div><span>item</span></div>".repeat(2000)
        );
        assert_eq!(find_next_body_or_frameset(&huge_body, 29), Some(29));

        let mut vm = diting_runtime::vm::Vm::new();
        vm.with_scope(|scope| {
            let ascii = "const x = 1 + 2; // pure ascii script";
            let sa = v8_str_fast_utf8(scope, ascii).unwrap();
            assert!(sa.is_onebyte());
            assert_eq!(sa.to_rust_string_lossy(scope), ascii);

            let l1 = "const s = 'Caf\u{00E9} \u{00A9} na\u{00EF}ve';".repeat(200);
            let sl = v8_str_fast_utf8(scope, &l1).unwrap();
            assert!(sl.is_onebyte());
            assert_eq!(sl.to_rust_string_lossy(scope), l1);

            let mixed = format!(
                "const a = '{}'; const b = '\u{2019}\u{2014}\u{4E2D}\u{1F680}';",
                "z".repeat(8192)
            );
            let sm = v8_str_fast_utf8(scope, &mixed).unwrap();
            assert!(!sm.is_onebyte());
            assert_eq!(sm.to_rust_string_lossy(scope), mixed);
        });
    }
}
