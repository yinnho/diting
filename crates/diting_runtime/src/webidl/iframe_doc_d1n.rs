//! Native WebIDL `_IframeDocument` implementation (Phase D1n-2).
//! Split partner of `iframe_nav_d1n.rs` and `iframe_win_d1n.rs`.

use super::blob_form_d1e::{call_global, get_prop, set_prop, v8_str};
use super::finalize_window::{make_native_fn, RawCb};
use super::iframe_nav_d1n::cb_frame_window_face;
use super::value_families::{build_iface, call_method, seal_iface};
use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, PropertyAttribute, ReturnValue};

pub(crate) fn iframe_doc_d1n_external_refs() -> [RawCb; 3] {
    [cb_iframe_doc_ctor, cb_iframe_doc_acc, cb_iframe_doc_method]
}

fn find_tag_ci(haystack: &str, needle_lower: &str, from: usize) -> Option<usize> {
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

fn extract_head_inner(html: &str) -> Option<String> {
    let mut pos = 0;
    while let Some(s) = find_tag_ci(html, "<head", pos) {
        let after = s + 5;
        let next = html.as_bytes().get(after).copied();
        if next.is_none()
            || next == Some(b'>')
            || next.map(|c| c.is_ascii_whitespace()).unwrap_or(false)
        {
            let gt = html[after..].find('>')? + after;
            let close = find_tag_ci(html, "</head>", gt + 1)?;
            let inner = &html[gt + 1..close];
            if !inner.trim().is_empty() {
                return Some(inner.to_string());
            }
            return None;
        }
        pos = after;
    }
    None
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

fn parse_open_tag_attrs(html: &str, tag_lower: &str) -> Vec<(String, String)> {
    let needle = format!("<{tag_lower}");
    let mut pos = 0;
    while let Some(s) = find_tag_ci(html, &needle, pos) {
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
            if is_open || is_close {
                if let Some(gt) = rem.find('>') {
                    i += gt + 1;
                    continue;
                }
            }
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn extract_outer_frameset_inner(body_content: &str) -> Option<String> {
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

fn extract_body_content(html: &str) -> String {
    let mut s = html.trim_start().to_string();
    // ^<!DOCTYPE[^>]*>
    if s.get(..9)
        .is_some_and(|p| p.eq_ignore_ascii_case("<!doctype"))
    {
        if let Some(gt) = s.find('>') {
            s = s[gt + 1..].to_string();
        }
    }
    // strip </?html[^>]*>
    s = strip_tag_ci(&s, "html");
    // strip <head(?=[>\s/])[^>]*>[\s\S]*?</head>
    let mut hpos = 0;
    while let Some(hstart) = find_tag_ci(&s, "<head", hpos) {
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
    s = strip_tag_ci(&s, "body");
    s.trim_start().to_string()
}

pub(super) fn def_own_val(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    obj: Local<'_, v8::Object>,
    name: &str,
    val: Local<'_, v8::Value>,
) {
    let k = v8_str(scope, name);
    let _ = call_global(scope, global, "__def", &[obj.into(), k.into(), val]);
}

unsafe extern "C" fn cb_iframe_doc_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let html = args.get(0).to_rust_string_lossy(scope);
    let url = args.get(1);
    let iframe_el = args.get(2);

    set_prop(scope, this, "_url", url);
    set_prop(scope, this, "_iframeEl", iframe_el);

    let v9 = v8::Integer::new(scope, 9);
    let doc_name = v8_str(scope, "#document");
    let complete = v8_str(scope, "complete");
    let utf8 = v8_str(scope, "UTF-8");
    let ctype = v8_str(scope, "text/html");
    let vis = v8_str(scope, "visible");
    let fls = v8::Boolean::new(scope, false);
    let null_v = v8::null(scope);
    def_own_val(scope, global, this, "nodeType", v9.into());
    def_own_val(scope, global, this, "nodeName", doc_name.into());
    set_prop(scope, this, "_readyState", complete.into());
    def_own_val(scope, global, this, "characterSet", utf8.into());
    def_own_val(scope, global, this, "contentType", ctype.into());
    def_own_val(scope, global, this, "visibilityState", vis.into());
    def_own_val(scope, global, this, "hidden", fls.into());
    set_prop(scope, this, "_currentScript", null_v.into());

    if let Some(doc) =
        get_prop(scope, global, "document").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let body_content = extract_body_content(&html);
        let frameset_inner = extract_outer_frameset_inner(&body_content);
        let t_html = v8_str(scope, "html");
        let t_head = v8_str(scope, "head");
        let t_body = v8_str(
            scope,
            if frameset_inner.is_some() {
                "frameset"
            } else {
                "body"
            },
        );
        let root = call_method(scope, doc, "createElement", &[t_html.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
        let head = call_method(scope, doc, "createElement", &[t_head.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
        let body = call_method(scope, doc, "createElement", &[t_body.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
        if let (Some(root), Some(head), Some(body)) = (root, head, body) {
            set_prop(scope, this, "_root", root.into());
            set_prop(scope, this, "_head", head.into());
            set_prop(scope, this, "_body", body.into());
            let _ = call_method(scope, root, "appendChild", &[head.into()]);
            let _ = call_method(scope, root, "appendChild", &[body.into()]);
            let tr = v8::Boolean::new(scope, true);
            set_prop(scope, root, "_isIframeDocRoot", tr.into());
            set_prop(scope, root, "_ownerDoc", this.into());

            for (attr_k, attr_v) in parse_open_tag_attrs(&html, "html") {
                let k = v8_str(scope, &attr_k);
                let v = v8_str(scope, &attr_v);
                let _ = call_method(scope, root, "setAttribute", &[k.into(), v.into()]);
            }
            let body_tag_name = if frameset_inner.is_some() {
                "frameset"
            } else {
                "body"
            };
            for (attr_k, attr_v) in parse_open_tag_attrs(&html, body_tag_name) {
                let k = v8_str(scope, &attr_k);
                let v = v8_str(scope, &attr_v);
                let _ = call_method(scope, body, "setAttribute", &[k.into(), v.into()]);
            }

            let cnt = get_prop(scope, global, "__diting_iframeDocCount")
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(0)
                + 1;
            let cv = v8::Integer::new(scope, cnt);
            set_prop(scope, global, "__diting_iframeDocCount", cv.into());

            if let Some(head_inner) = extract_head_inner(&html) {
                let hs = v8_str(scope, &head_inner);
                super::domcore_elem_d2::set_element_inner_html_native(scope, global, head, hs);
            }
            let inner_to_parse = frameset_inner.as_deref().unwrap_or(&body_content);
            if !inner_to_parse.is_empty() {
                let bs = v8_str(scope, inner_to_parse);
                super::domcore_elem_d2::set_element_inner_html_native(scope, global, body, bs);
            }
            let empty_s = v8_str(scope, "");
            set_prop(scope, this, "_title", empty_s.into());
            let ts = v8_str(scope, "title");
            if let Some(tel) = call_method(scope, head, "querySelector", &[ts.into()])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if let Some(tc) = get_prop(scope, tel, "textContent") {
                    set_prop(scope, this, "_title", tc);
                }
            }
        }
    }

    let _ = call_global(scope, global, "__hideOwn", &[this.into()]);
    rv.set(this.into());
}

// _IframeDocument accessors:
// 0: documentElement, 1: parentNode, 2: head, 3: body, 4: get title, 5: set title,
// 6: URL, 7: documentURI, 8: location, 9: defaultView, 10: ownerDocument,
// 11: compatMode, 12: activeElement, 13: get cookie, 14: set cookie,
// 15: implementation, 16: styleSheets, 17: baseURI, 18: currentScript
unsafe extern "C" fn cb_iframe_doc_acc(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let op = args.data().int32_value(scope).unwrap_or(-1);
    match op {
        0 => {
            if let Some(v) = get_prop(scope, this, "_root") {
                rv.set(v);
            }
        }
        1 | 10 => rv.set(v8::null(scope).into()),
        2 => {
            if let Some(v) = get_prop(scope, this, "_head") {
                rv.set(v);
            }
        }
        3 | 12 => {
            if let Some(v) = get_prop(scope, this, "_body") {
                rv.set(v);
            }
        }
        4 => {
            if let Some(v) = get_prop(scope, this, "_title") {
                rv.set(v);
            }
        }
        5 => {
            set_prop(scope, this, "_title", args.get(0));
        }
        6 | 7 => {
            if let Some(v) = get_prop(scope, this, "_url") {
                rv.set(v);
            }
        }
        8 => {
            let loc = get_prop(scope, this, "_iframeEl")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|el| get_prop(scope, el, "contentWindow"))
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|w| get_prop(scope, w, "location"));
            if let Some(v) = loc {
                rv.set(v);
            }
        }
        9 => {
            let cw = get_prop(scope, this, "_iframeEl")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|el| get_prop(scope, el, "contentWindow"));
            if let Some(v) = cw {
                rv.set(v);
            }
        }
        11 => rv.set(v8_str(scope, "CSS1Compat").into()),
        13 => {
            let fl = v8::Boolean::new(scope, false);
            if call_global(scope, global, "__cookieGate", &[fl.into()]).is_none() {
                return;
            }
            if let Some(ops) =
                get_prop(scope, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if let Some(res) = call_method(scope, ops, "op_get_cookies", &[]) {
                    rv.set(res);
                }
            }
        }
        14 => {
            let tr = v8::Boolean::new(scope, true);
            if call_global(scope, global, "__cookieGate", &[tr.into()]).is_none() {
                return;
            }
            let v = args.get(0);
            if !v.boolean_value(scope) {
                return;
            }
            if let Some(ops) =
                get_prop(scope, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let _ = call_method(scope, ops, "op_set_cookie", &[v]);
            }
        }
        15 => {
            if let Some(doc) = get_prop(scope, global, "document")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if let Some(imp) = get_prop(scope, doc, "implementation") {
                    rv.set(imp);
                }
            }
        }
        16 => rv.set(v8::Array::new(scope, 0).into()),
        17 => {
            let doc_url = get_prop(scope, this, "_url")
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let fallback = if !doc_url.is_empty()
                && doc_url != "about:srcdoc"
                && doc_url != "about:blank"
                && doc_url.contains("://")
            {
                doc_url
            } else {
                get_prop(scope, global, "document")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .and_then(|d| get_prop(scope, d, "baseURI"))
                    .filter(|v| v.is_string())
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or(doc_url)
            };
            let mut out = fallback.clone();
            if let Some(head) =
                get_prop(scope, this, "_head").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let sel = v8_str(scope, "base[href]");
                let href_k = v8_str(scope, "href");
                if let Some(raw_href) = call_method(scope, head, "querySelector", &[sel.into()])
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .and_then(|b| call_method(scope, b, "getAttribute", &[href_k.into()]))
                    .filter(|v| !v.is_null_or_undefined())
                    .map(|v| v.to_rust_string_lossy(scope))
                {
                    if let Ok(resolved) = url::Url::parse(&fallback)
                        .and_then(|b| b.join(raw_href.trim()))
                        .or_else(|_| url::Url::parse(raw_href.trim()))
                    {
                        out = resolved.to_string();
                    }
                }
            }
            rv.set(v8_str(scope, &out).into());
        }
        18 => {
            let cs =
                get_prop(scope, this, "_currentScript").unwrap_or_else(|| v8::null(scope).into());
            rv.set(cs);
        }
        19 => {
            let rs = get_prop(scope, this, "_readyState")
                .filter(|v| v.is_string())
                .unwrap_or_else(|| v8_str(scope, "complete").into());
            rv.set(rs);
        }
        _ => {}
    }
}

// _IframeDocument methods:
// 0: getElementById, 1: querySelector, 2: querySelectorAll, 3: elementFromPoint,
// 4: elementsFromPoint, 5: getElementsByTagName, 6: getElementsByClassName,
// 7: createElement, 8: createElementNS, 9: createTextNode, 10: createComment,
// 11: createDocumentFragment, 12: createEvent, 13: createRange, 14: hasFocus,
// 15: write, 16: writeln, 17: open, 18: close
unsafe extern "C" fn cb_iframe_doc_method(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let op = args.data().int32_value(scope).unwrap_or(-1);

    match op {
        0 => {
            let id = args.get(0).to_rust_string_lossy(scope);
            rv.set_null();
            if id.is_empty() {
                return;
            }
            if let Some(root) =
                get_prop(scope, this, "_root").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let sel = v8_str(scope, "[id]");
                let id_k = v8_str(scope, "id");
                if let Some(list) = call_method(scope, root, "querySelectorAll", &[sel.into()])
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let len = get_prop(scope, list, "length")
                        .and_then(|v| v.uint32_value(scope))
                        .unwrap_or(0);
                    for i in 0..len {
                        if let Some(el) = list
                            .get_index(scope, i)
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        {
                            if call_method(scope, el, "getAttribute", &[id_k.into()])
                                .filter(|v| v.is_string())
                                .is_some_and(|v| v.to_rust_string_lossy(scope) == id)
                            {
                                rv.set(el.into());
                                return;
                            }
                        }
                    }
                }
            }
        }
        1 => {
            let sel = args.get(0);
            if sel.is_string() && sel.to_rust_string_lossy(scope).trim() == ":root" {
                if let Some(root) = get_prop(scope, this, "_root") {
                    rv.set(root);
                }
                return;
            }
            if let Some(root) =
                get_prop(scope, this, "_root").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if let Some(r) = call_method(scope, root, "querySelector", &[sel]) {
                    rv.set(r);
                }
            }
        }
        2 => {
            let sel = args.get(0);
            if sel.is_string() && sel.to_rust_string_lossy(scope).trim() == ":root" {
                if let Some(root) = get_prop(scope, this, "_root") {
                    let arr = v8::Array::new(scope, 1);
                    arr.set_index(scope, 0, root);
                    if let Some(nl) = call_global(scope, global, "_nodeList", &[arr.into()]) {
                        rv.set(nl);
                    }
                }
                return;
            }
            if let Some(root) =
                get_prop(scope, this, "_root").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if let Some(r) = call_method(scope, root, "querySelectorAll", &[sel]) {
                    rv.set(r);
                }
            }
        }
        3 | 4 => {
            let mname = if op == 3 {
                "elementFromPoint"
            } else {
                "elementsFromPoint"
            };
            if let Some(dp) = get_prop(scope, global, "Document")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|c| get_prop(scope, c, "prototype"))
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if let Some(f) =
                    get_prop(scope, dp, mname).and_then(|v| Local::<v8::Function>::try_from(v).ok())
                {
                    if let Some(r) = f.call(scope, this.into(), &[args.get(0), args.get(1)]) {
                        rv.set(r);
                    }
                }
            }
        }
        5 => {
            if let Some(root) =
                get_prop(scope, this, "_root").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if let Some(r) = call_method(scope, root, "querySelectorAll", &[args.get(0)]) {
                    rv.set(r);
                }
            }
        }
        6 => {
            if let Some(root) = get_prop(scope, this, "_root") {
                if let Some(r) = call_global(
                    scope,
                    global,
                    "_getElementsByClassName",
                    &[root, args.get(0)],
                ) {
                    rv.set(r);
                }
            }
        }
        7..=12 => {
            let mname = match op {
                7 => "createElement",
                8 => "createElementNS",
                9 => "createTextNode",
                10 => "createComment",
                11 => "createDocumentFragment",
                _ => "createEvent",
            };
            if let Some(doc) = get_prop(scope, global, "document")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let res = match op {
                    8 => call_method(scope, doc, mname, &[args.get(0), args.get(1)]),
                    11 => call_method(scope, doc, mname, &[]),
                    _ => call_method(scope, doc, mname, &[args.get(0)]),
                };
                if let Some(r) = res {
                    if (7..=11).contains(&op) {
                        if let Ok(ro) = Local::<v8::Object>::try_from(r) {
                            let od_map = get_prop(scope, global, "__diting_ownerDocs")
                                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                                .or_else(|| {
                                    let wm = get_prop(scope, global, "WeakMap")
                                        .and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
                                    let m = wm.new_instance(scope, &[])?;
                                    let k = v8_str(scope, "__diting_ownerDocs");
                                    let _ = global.define_own_property(
                                        scope,
                                        k.into(),
                                        m.into(),
                                        PropertyAttribute::DONT_ENUM,
                                    );
                                    Some(m)
                                });
                            if let Some(m) = od_map {
                                let _ = call_method(scope, m, "set", &[ro.into(), this.into()]);
                            }
                        }
                    }
                    rv.set(r);
                }
            }
        }
        13 => {
            if let Some(rc) = get_prop(scope, global, "Range")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                if let Some(r) = rc.new_instance(scope, &[]) {
                    rv.set(r.into());
                }
            }
        }
        14 => rv.set(v8::Boolean::new(scope, false).into()),
        15 => {
            let html = args.get(0).to_rust_string_lossy(scope);
            if let Some(body) =
                get_prop(scope, this, "_body").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let prev =
                    super::domcore_elem_d2::get_element_inner_html_native(scope, global, body)
                        .map(|v| v.to_rust_string_lossy(scope))
                        .unwrap_or_default();
                let next = v8_str(scope, &format!("{prev}{html}"));
                super::domcore_elem_d2::set_element_inner_html_native(scope, global, body, next);
            }
        }
        16 => {
            let html = args.get(0).to_rust_string_lossy(scope);
            let next = v8_str(scope, &format!("{html}\n"));
            let _ = call_method(scope, this, "write", &[next.into()]);
        }
        17 => {
            if let Some(body) =
                get_prop(scope, this, "_body").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let empty = v8_str(scope, "");
                super::domcore_elem_d2::set_element_inner_html_native(scope, global, body, empty);
            }
        }
        18 => {}
        _ => {}
    }
}

pub(super) fn install_iframe_doc_and_xo<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<(Local<'s, v8::Object>, Local<'s, v8::Object>)> {
    let (ctor, proto) = build_iface(
        scope,
        global,
        "_IframeDocument",
        3,
        cb_iframe_doc_ctor,
        None,
    )?;
    // Remove global binding so only hidden export exposes it (build_iface puts it on global)
    let cname = v8_str(scope, "_IframeDocument");
    let _ = global.delete(scope, cname.into());

    let obj_ctor =
        get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    if let Some(oc) = obj_ctor {
        let accs: [(&str, i32, Option<i32>); 18] = [
            ("documentElement", 0, None),
            ("parentNode", 1, None),
            ("head", 2, None),
            ("body", 3, None),
            ("title", 4, Some(5)),
            ("URL", 6, None),
            ("documentURI", 7, None),
            ("baseURI", 17, None),
            ("currentScript", 18, None),
            ("readyState", 19, None),
            ("location", 8, None),
            ("defaultView", 9, None),
            ("ownerDocument", 10, None),
            ("compatMode", 11, None),
            ("activeElement", 12, None),
            ("cookie", 13, Some(14)),
            ("implementation", 15, None),
            ("styleSheets", 16, None),
        ];
        for (name, gop, sop) in accs {
            let dv = v8::Integer::new(scope, gop);
            let gn = format!("get {name}");
            if let Some(gf) = make_native_fn(scope, cb_iframe_doc_acc, &gn, 0, Some(dv.into())) {
                let desc = v8::Object::new(scope);
                let tr = v8::Boolean::new(scope, true);
                set_prop(scope, desc, "get", gf.into());
                if let Some(so) = sop {
                    let sdv = v8::Integer::new(scope, so);
                    let sn = format!("set {name}");
                    if let Some(sf) =
                        make_native_fn(scope, cb_iframe_doc_acc, &sn, 1, Some(sdv.into()))
                    {
                        set_prop(scope, desc, "set", sf.into());
                    }
                }
                set_prop(scope, desc, "enumerable", tr.into());
                set_prop(scope, desc, "configurable", tr.into());
                let k = v8_str(scope, name);
                let _ = call_method(
                    scope,
                    oc,
                    "defineProperty",
                    &[proto.into(), k.into(), desc.into()],
                );
            }
        }
    }

    let methods: [(&str, i32, i32); 19] = [
        ("getElementById", 1, 0),
        ("querySelector", 1, 1),
        ("querySelectorAll", 1, 2),
        ("elementFromPoint", 2, 3),
        ("elementsFromPoint", 2, 4),
        ("getElementsByTagName", 1, 5),
        ("getElementsByClassName", 1, 6),
        ("createElement", 1, 7),
        ("createElementNS", 2, 8),
        ("createTextNode", 1, 9),
        ("createComment", 1, 10),
        ("createDocumentFragment", 0, 11),
        ("createEvent", 1, 12),
        ("createRange", 0, 13),
        ("hasFocus", 0, 14),
        ("write", 1, 15),
        ("writeln", 1, 16),
        ("open", 0, 17),
        ("close", 0, 18),
    ];
    for (name, len, op) in methods {
        let dv = v8::Integer::new(scope, op);
        if let Some(f) = make_native_fn(scope, cb_iframe_doc_method, name, len, Some(dv.into())) {
            let k = v8_str(scope, name);
            let _ = proto.define_own_property(scope, k.into(), f.into(), PropertyAttribute::NONE);
        }
    }
    seal_iface(scope, ctor, proto);

    if let Some(fwf) = make_native_fn(scope, cb_frame_window_face, "_frameWindowFace", 1, None) {
        let k = v8_str(scope, "__diting_frameWindowFace");
        let _ =
            global.define_own_property(scope, k.into(), fwf.into(), PropertyAttribute::DONT_ENUM);
        if let Some(hide) = get_prop(scope, global, "__diting_hide_list")
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        {
            let idx = hide.length();
            hide.set_index(scope, idx, k.into());
        }
    }

    Some((ctor, proto))
}
