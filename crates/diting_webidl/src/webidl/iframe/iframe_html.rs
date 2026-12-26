//! Pure HTML string splitting helpers for `_IframeDocument` population.

pub(super) fn find_tag_ci(haystack: &str, needle_lower: &str, from: usize) -> Option<usize> {
    let h = haystack.as_bytes();
    let n = needle_lower.as_bytes();
    if n.is_empty() || from + n.len() > h.len() {
        return None;
    }
    for i in from..=(h.len() - n.len()) {
        let mut ok = true;
        for j in 0..n.len() {
            if h[i + j].to_ascii_lowercase() != n[j] {
                ok = false;
                break;
            }
        }
        if ok {
            return Some(i);
        }
    }
    None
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
    let stripped_html = strip_tag_ci(s, "html");
    let src = stripped_html.as_str();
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
        let tag_lower = rem[..name_len].to_ascii_lowercase();
        let after_name = i + 1 + name_len;
        if !is_tag_delim(bytes.get(after_name).copied(), true) {
            break;
        }
        let Some(gt_rel) = src[after_name..].find('>') else {
            break;
        };
        let open_end = after_name + gt_rel + 1;
        match tag_lower.as_str() {
            "meta" | "link" | "base" => {
                saw_head_el = true;
                pos = open_end;
                head_end = pos;
            }
            "style" | "script" | "title" | "noscript" | "template" => {
                let close_pat = format!("</{tag_lower}");
                let Some(close_idx) = find_tag_ci(src, &close_pat, open_end) else {
                    break;
                };
                let after_close = close_idx + close_pat.len();
                let Some(cgt_rel) = src[after_close..].find('>') else {
                    break;
                };
                saw_head_el = true;
                pos = after_close + cgt_rel + 1;
                head_end = pos;
            }
            _ => break,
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
fn find_structural_tag_ci(haystack: &str, needle_lower: &str, from: usize) -> Option<usize> {
    let h = haystack.as_bytes();
    let n = needle_lower.as_bytes();
    if n.is_empty() || from + n.len() > h.len() {
        return None;
    }
    let mut i = 0usize;
    while i + n.len() <= h.len() {
        if h[i] != b'<' {
            i += 1;
            continue;
        }
        if haystack[i..].starts_with("<!--") {
            let end = haystack[i + 4..].find("-->")?;
            i = i + 4 + end + 3;
            continue;
        }
        if i >= from
            && h[i..i + n.len()]
                .iter()
                .zip(n.iter())
                .all(|(a, b)| a.to_ascii_lowercase() == *b)
        {
            return Some(i);
        }
        // Skip bodies of raw-text / escapable-raw-text elements when opening them.
        let rem = &haystack[i + 1..];
        let name_len = rem.bytes().take_while(|b| b.is_ascii_alphabetic()).count();
        if name_len > 0 {
            let tag = &rem[..name_len];
            let after_name = i + 1 + name_len;
            if is_tag_delim(h.get(after_name).copied(), true)
                && (tag.eq_ignore_ascii_case("script")
                    || tag.eq_ignore_ascii_case("style")
                    || tag.eq_ignore_ascii_case("textarea")
                    || tag.eq_ignore_ascii_case("title")
                    || tag.eq_ignore_ascii_case("xmp"))
                && let Some(gt_rel) = haystack[after_name..].find('>')
            {
                let body_start = after_name + gt_rel + 1;
                let close_pat = format!("</{}", tag.to_ascii_lowercase());
                let mut cp = body_start;
                let mut found_close = None;
                while let Some(cidx) = find_tag_ci(haystack, &close_pat, cp) {
                    if is_tag_delim(h.get(cidx + close_pat.len()).copied(), false)
                        && let Some(cgt) = haystack[cidx + close_pat.len()..].find('>')
                    {
                        found_close = Some(cidx + close_pat.len() + cgt + 1);
                        break;
                    }
                    cp = cidx + close_pat.len();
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
    let find_opt_open = |tag: &str| {
        let mut p = from;
        while let Some(idx) = find_structural_tag_ci(html, tag, p) {
            if is_tag_delim(html.as_bytes().get(idx + tag.len()).copied(), true) {
                return Some(idx);
            }
            p = idx + tag.len();
        }
        None
    };
    match (find_opt_open("<body"), find_opt_open("<frameset")) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (Some(a), None) | (None, Some(a)) => Some(a),
        (None, None) => None,
    }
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
        let mut pre = html[..bstart].trim_start().to_string();
        if pre
            .get(..9)
            .is_some_and(|p| p.eq_ignore_ascii_case("<!doctype"))
            && let Some(gt) = pre.find('>')
        {
            pre = pre[gt + 1..].to_string();
        }
        pre = strip_tag_ci(&pre, "html");
        pre = strip_tag_ci(&pre, "head");
        if !pre.trim().is_empty() {
            return Some(pre);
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
    let needle = format!("<{tag_lower}");
    let mut pos = 0;
    while let Some(s) = find_structural_tag_ci(html, &needle, pos) {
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

fn strip_tag_ci(input: &str, tag_lower: &str) -> String {
    let open_pat = format!("<{tag_lower}");
    let close_pat = format!("</{tag_lower}");
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    let bytes = input.as_bytes();
    while i < bytes.len() {
        if bytes[i] == b'<' {
            let rem = &input[i..];
            let is_open = rem
                .get(..open_pat.len())
                .is_some_and(|p| p.eq_ignore_ascii_case(&open_pat))
                && is_tag_delim(rem.as_bytes().get(open_pat.len()).copied(), true);
            let is_close = rem
                .get(..close_pat.len())
                .is_some_and(|p| p.eq_ignore_ascii_case(&close_pat))
                && is_tag_delim(rem.as_bytes().get(close_pat.len()).copied(), false);
            if (is_open || is_close)
                && let Some(gt) = rem.find('>')
            {
                i += gt + 1;
                continue;
            }
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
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
            let s = strip_tag_ci(inner, "body");
            let mut body = strip_tag_ci(&s, "html");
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
    let mut s = html.trim_start().to_string();
    // ^<!DOCTYPE[^>]*>
    if s.get(..9)
        .is_some_and(|p| p.eq_ignore_ascii_case("<!doctype"))
        && let Some(gt) = s.find('>')
    {
        s = s[gt + 1..].to_string();
    }
    // strip </?html[^>]*>
    s = strip_tag_ci(&s, "html");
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
        return strip_tag_ci(&body_part, "body").trim_start().to_string();
    }
    s = strip_tag_ci(&s, "body");
    s.trim_start().to_string()
}
