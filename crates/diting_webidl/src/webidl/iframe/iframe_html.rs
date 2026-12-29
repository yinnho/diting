//! Pure HTML string splitting helpers for `_IframeDocument` population.

use std::borrow::Cow;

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
        while pos <= limit {
            let rel = haystack[pos..].find(first as char)?;
            let i = pos + rel;
            if i > limit {
                return None;
            }
            if h[i + 1..i + n.len()].eq_ignore_ascii_case(&n[1..]) {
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
fn find_structural_tag_ci(haystack: &str, needle_lower: &str, from: usize) -> Option<usize> {
    let h = haystack.as_bytes();
    let n = needle_lower.as_bytes();
    if n.is_empty() || from + n.len() > h.len() {
        return None;
    }
    let limit = h.len() - n.len();
    let mut i = 0usize;
    while i <= limit {
        let rel = haystack[i..].find('<')?;
        i += rel;
        if i > limit {
            return None;
        }
        if haystack[i..].starts_with("<!--") {
            let end = haystack[i + 4..].find("-->")?;
            i = i + 4 + end + 3;
            continue;
        }
        if i >= from && h[i..i + n.len()].eq_ignore_ascii_case(n) {
            return Some(i);
        }
        // Skip bodies of raw-text / escapable-raw-text elements when opening them.
        let rem = &haystack[i + 1..];
        let name_len = rem.bytes().take_while(|b| b.is_ascii_alphabetic()).count();
        if name_len > 0 {
            let tag = &rem[..name_len];
            let after_name = i + 1 + name_len;
            if is_tag_delim(h.get(after_name).copied(), true)
                && let Some(close_pat) = raw_text_close_pat(tag)
                && let Some(gt_rel) = haystack[after_name..].find('>')
            {
                let body_start = after_name + gt_rel + 1;
                let mut cp = body_start;
                let mut found_close = None;
                while let Some(cidx) = find_tag_ci(haystack, close_pat, cp) {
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
        let Some(rel) = input[scan..].find('<') else {
            break;
        };
        let tag_start = scan + rel;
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
}
