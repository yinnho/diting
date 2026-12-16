//! Resource Timing Level 2 engine: TAO gating, exact byte sizes, transferSize,
//! redirect timing, minimized contentType, contentEncoding, nextHopProtocol,
//! deliveryType, and RFC-compliant `Server-Timing` header parsing.

use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local};

use super::blob_form_d1e::{call_method, get_prop, set_prop, v8_str};
use super::dom_shims_d1c::install_hidden_val;
use super::fetch_helpers_d1j::decode_base64_clean;
use super::finalize_window::{make_native_fn, RawCb};

pub(crate) fn perf_rt_d2_external_refs() -> [RawCb; 1] {
    [cb_record_fetch_timing_ex]
}

/// Minimize a MIME `Content-Type` header to its lowercased essence (`type/subtype`).
pub(crate) fn minimize_content_type(raw: &str) -> String {
    let essence = raw
        .split(';')
        .next()
        .unwrap_or("")
        .trim_matches(|c: char| matches!(c, ' ' | '\t' | '\r' | '\n'));
    if essence.is_empty() {
        return String::new();
    }
    let Some((ty, sub)) = essence.split_once('/') else {
        return String::new();
    };
    let ty = ty.trim();
    let sub = sub.trim();
    if ty.is_empty()
        || sub.is_empty()
        || sub.contains('/')
        || ty.bytes().any(|b| b <= 0x20 || b >= 0x7f)
        || sub.bytes().any(|b| b <= 0x20 || b >= 0x7f)
    {
        return String::new();
    }
    format!("{}/{}", ty.to_ascii_lowercase(), sub.to_ascii_lowercase())
}

/// Check W3C Resource Timing `Timing-Allow-Origin` header against `page_origin`.
pub(crate) fn tao_header_allows(tao_header: &str, page_origin: &str) -> bool {
    let valid_origin = !page_origin.is_empty() && page_origin != "null";
    for raw_tok in tao_header.split(',') {
        let tok = raw_tok.trim_matches(|c: char| matches!(c, ' ' | '\t'));
        if tok == "*" {
            return true;
        }
        if valid_origin && tok == page_origin {
            return true;
        }
    }
    false
}

/// Parse a `Server-Timing` HTTP header value per W3C Server Timing §3.
pub(crate) fn parse_server_timing_header(header: &str) -> Vec<(String, f64, String)> {
    let bytes = header.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut out = Vec::new();
    let skip_ows = |pos: &mut usize| {
        while *pos < len && matches!(bytes[*pos], b' ' | b'\t') {
            *pos += 1;
        }
    };
    let is_tchar = |b: u8| {
        b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'!' | b'#'
                    | b'$'
                    | b'%'
                    | b'&'
                    | b'\''
                    | b'*'
                    | b'+'
                    | b'-'
                    | b'.'
                    | b'^'
                    | b'_'
                    | b'`'
                    | b'|'
                    | b'~'
            )
    };
    while i < len {
        skip_ows(&mut i);
        if i >= len {
            break;
        }
        if bytes[i] == b',' {
            i += 1;
            continue;
        }
        let name_start = i;
        while i < len && is_tchar(bytes[i]) {
            i += 1;
        }
        let metric_name = &header[name_start..i];
        skip_ows(&mut i);
        let mut dur_set = false;
        let mut desc_set = false;
        let mut dur_val = 0.0_f64;
        let mut desc_val = String::new();
        // Skip any garbage before `;` or `,` if name was invalid/empty.
        if metric_name.is_empty() {
            while i < len && bytes[i] != b',' {
                if bytes[i] == b'"' {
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
                } else {
                    i += 1;
                }
            }
            if i < len && bytes[i] == b',' {
                i += 1;
            }
            continue;
        }
        while i < len && bytes[i] == b';' {
            i += 1;
            skip_ows(&mut i);
            let p_start = i;
            while i < len && is_tchar(bytes[i]) {
                i += 1;
            }
            let pname = &header[p_start..i];
            skip_ows(&mut i);
            let mut pval = String::new();
            if i < len && bytes[i] == b'=' {
                i += 1;
                skip_ows(&mut i);
                if i < len && bytes[i] == b'"' {
                    i += 1;
                    while i < len {
                        if bytes[i] == b'\\' && i + 1 < len {
                            pval.push(bytes[i + 1] as char);
                            i += 2;
                            continue;
                        }
                        if bytes[i] == b'"' {
                            i += 1;
                            break;
                        }
                        let ch = header[i..].chars().next().unwrap_or('\0');
                        pval.push(ch);
                        i += ch.len_utf8();
                    }
                    while i < len && bytes[i] != b';' && bytes[i] != b',' {
                        i += 1;
                    }
                } else {
                    let v_start = i;
                    while i < len && bytes[i] != b';' && bytes[i] != b',' {
                        i += 1;
                    }
                    pval.push_str(
                        header[v_start..i].trim_matches(|c: char| matches!(c, ' ' | '\t')),
                    );
                }
            } else {
                while i < len && bytes[i] != b';' && bytes[i] != b',' {
                    i += 1;
                }
            }
            if pname.eq_ignore_ascii_case("dur") && !dur_set {
                dur_set = true;
                if let Ok(n) = pval.parse::<f64>() {
                    if n.is_finite() {
                        dur_val = n;
                    }
                }
            } else if pname.eq_ignore_ascii_case("desc") && !desc_set {
                desc_set = true;
                desc_val = pval;
            }
        }
        // Advance past anything remaining until `,`
        while i < len && bytes[i] != b',' {
            i += 1;
        }
        if i < len && bytes[i] == b',' {
            i += 1;
        }
        out.push((metric_name.to_string(), dur_val, desc_val));
    }
    out
}

fn server_timing_to_v8<'s>(scope: &mut v8::PinScope<'s, '_>, header: &str) -> Local<'s, v8::Array> {
    let metrics = parse_server_timing_header(header);
    let arr = v8::Array::new(scope, metrics.len() as i32);
    for (idx, (name, dur, desc)) in metrics.into_iter().enumerate() {
        let o = v8::Object::new(scope);
        let nv = v8_str(scope, &name);
        let dv = v8::Number::new(scope, dur);
        let descv = v8_str(scope, &desc);
        set_prop(scope, o, "name", nv.into());
        set_prop(scope, o, "duration", dv.into());
        set_prop(scope, o, "description", descv.into());
        arr.set_index(scope, idx as u32, o.into());
    }
    arr
}

fn get_header_ci(
    scope: &mut v8::PinScope<'_, '_>,
    hdrs: Local<'_, v8::Object>,
    want_lower: &str,
) -> Option<String> {
    if let Some(v) = get_prop(scope, hdrs, want_lower).filter(|v| !v.is_null_or_undefined()) {
        return Some(v.to_rust_string_lossy(scope));
    }
    let names = hdrs.get_own_property_names(scope, v8::GetPropertyNamesArgs::default())?;
    for i in 0..names.length() {
        let Some(k) = names.get_index(scope, i) else {
            continue;
        };
        if k.to_rust_string_lossy(scope)
            .eq_ignore_ascii_case(want_lower)
        {
            if let Some(v) = hdrs.get(scope, k).filter(|v| !v.is_null_or_undefined()) {
                return Some(v.to_rust_string_lossy(scope));
            }
        }
    }
    None
}

fn page_origin_and_href(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> (String, String) {
    let loc =
        get_prop(scope, global, "location").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let href = loc
        .and_then(|l| get_prop(scope, l, "href"))
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let origin = loc
        .and_then(|l| get_prop(scope, l, "origin"))
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .filter(|s| !s.is_empty())
        .or_else(|| {
            get_prop(scope, global, "origin")
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_default();
    (origin, href)
}

fn extract_scheme_and_origin(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    url_s: &str,
    base_href: &str,
) -> (String, String) {
    let lower_prefix = url_s.trim_start();
    if lower_prefix
        .get(..5)
        .is_some_and(|p| p.eq_ignore_ascii_case("data:"))
    {
        return ("data".to_string(), "null".to_string());
    }
    if lower_prefix
        .get(..5)
        .is_some_and(|p| p.eq_ignore_ascii_case("blob:"))
    {
        return ("blob".to_string(), "null".to_string());
    }
    if lower_prefix
        .get(..6)
        .is_some_and(|p| p.eq_ignore_ascii_case("about:"))
    {
        return ("about".to_string(), "null".to_string());
    }
    v8::tc_scope!(let tc, scope);
    if let Some(url_ctor) =
        get_prop(tc, global, "URL").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let uv = v8_str(tc, url_s);
        let parsed = if !base_href.is_empty() && base_href != "about:blank" {
            let bv = v8_str(tc, base_href);
            url_ctor.new_instance(tc, &[uv.into(), bv.into()])
        } else {
            url_ctor.new_instance(tc, &[uv.into()])
        };
        if let Some(uo) = parsed {
            let proto = get_prop(tc, uo, "protocol")
                .map(|v| v.to_rust_string_lossy(tc))
                .unwrap_or_default()
                .trim_end_matches(':')
                .to_ascii_lowercase();
            let orig = get_prop(tc, uo, "origin")
                .map(|v| v.to_rust_string_lossy(tc))
                .unwrap_or_default();
            return (proto, orig);
        }
    }
    if tc.has_caught() {
        tc.reset();
    }
    let scheme = url_s
        .split_once(':')
        .map(|(s, _)| s.to_ascii_lowercase())
        .unwrap_or_default();
    (scheme, String::new())
}

fn is_http_url(s: &str) -> bool {
    s.len() > 7
        && (s
            .get(..7)
            .is_some_and(|p| p.eq_ignore_ascii_case("http://"))
            || s.get(..8)
                .is_some_and(|p| p.eq_ignore_ascii_case("https://")))
}

/// Capture the initiating script/document URL for `PerformanceResourceTiming.initiatorUrl`.
///
/// Follows the bottom-most user JS frame on V8's stack (so library helpers like
/// `loading-resource-lib.js` attribute to their caller), falling back to
/// `document.currentScript.src` for `<script src=...>` executed under generic
/// script names, and finally to `document.URL` / `location.href`.
pub(crate) fn capture_initiator_url(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> String {
    if !super::perf_entries_d1n::is_window_global(scope, global) {
        let (_, page_href) = page_origin_and_href(scope, global);
        if !page_href.is_empty() && page_href != "about:blank" {
            return page_href;
        }
    }
    if let Some(st) = v8::StackTrace::current_stack_trace(scope, 32) {
        let count = st.get_frame_count();
        if count > 0 {
            if let Some(bottom) = st.get_frame(scope, count - 1) {
                if let Some(sn) = bottom.get_script_name(scope) {
                    let s = sn.to_rust_string_lossy(scope);
                    if is_http_url(&s) {
                        return s;
                    }
                }
            }
        }
    }
    if let Some(doc) =
        get_prop(scope, global, "document").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(cs) = get_prop(scope, doc, "currentScript")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if let Some(src) = get_prop(scope, cs, "src")
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .filter(|s| is_http_url(s))
            {
                return src;
            }
        }
        if let Some(doc_url) = get_prop(scope, doc, "URL")
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .filter(|s| !s.is_empty() && s != "about:blank")
        {
            return doc_url;
        }
    }
    let (_, page_href) = page_origin_and_href(scope, global);
    if !page_href.is_empty() && page_href != "about:blank" {
        return page_href;
    }
    String::new()
}

/// For CSS-initiated static resources (`@import`, `@font-face`, `background-image`),
/// find the owning external stylesheet `href` if any loaded sheet references this URL.
fn find_css_initiator_href(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    res_url: &str,
) -> Option<String> {
    let needle = res_url
        .rsplit('/')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(res_url);
    let doc =
        get_prop(scope, global, "document").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let sheets =
        get_prop(scope, doc, "styleSheets").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let len = get_prop(scope, sheets, "length")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    for i in 0..len.min(64) {
        let Some(sheet) = sheets
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        let Some(href) = get_prop(scope, sheet, "href")
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .filter(|s| is_http_url(s))
        else {
            continue;
        };
        if href == res_url {
            continue;
        }
        v8::tc_scope!(let tc, scope);
        if let Some(rules) =
            get_prop(tc, sheet, "cssRules").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let rlen = get_prop(tc, rules, "length")
                .and_then(|v| v.uint32_value(tc))
                .unwrap_or(0);
            for j in 0..rlen.min(256) {
                if let Some(rule) = rules
                    .get_index(tc, j)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    if let Some(txt) = get_prop(tc, rule, "cssText")
                        .filter(|v| v.is_string())
                        .map(|v| v.to_rust_string_lossy(tc))
                    {
                        if txt.contains(needle) || txt.contains(res_url) {
                            return Some(href);
                        }
                    }
                    if let Some(rhref) = get_prop(tc, rule, "href")
                        .filter(|v| v.is_string())
                        .map(|v| v.to_rust_string_lossy(tc))
                    {
                        if res_url.ends_with(&rhref) || rhref.contains(needle) {
                            return Some(href);
                        }
                    }
                }
            }
        }
        if tc.has_caught() {
            tc.reset();
        }
    }
    None
}

fn compute_transfer_size(
    tao_passed: bool,
    from_cache: bool,
    revalidated_304: bool,
    scheme: &str,
    status: i32,
    encoded_body_size: usize,
) -> usize {
    if !tao_passed || from_cache || matches!(scheme, "data" | "blob" | "about") || status == 0 {
        return 0;
    }
    if status == 304 || revalidated_304 || encoded_body_size == 0 {
        300
    } else {
        encoded_body_size.saturating_add(300)
    }
}

fn data_url_content_type(url_s: &str) -> String {
    let Some(rest) = url_s.get(5..) else {
        return String::new();
    };
    let meta = rest.split(',').next().unwrap_or("");
    let cleaned = meta
        .strip_suffix(";base64")
        .or_else(|| meta.strip_suffix(";BASE64"))
        .unwrap_or(meta);
    let min = minimize_content_type(cleaned);
    if min.is_empty() {
        "text/plain".to_string()
    } else {
        min
    }
}

fn normalize_content_encoding(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if trimmed.contains(',') {
        return "multiple".to_string();
    }
    let t = trimmed.to_ascii_lowercase();
    match t.as_str() {
        "br" | "dcb" | "dcz" | "deflate" | "gzip" | "zstd" => t,
        "x-gzip" => "gzip".to_string(),
        _ => "@unknown".to_string(),
    }
}

/// Core implementation for `globalThis.__diting_recordFetchTimingEx` and
/// `globalThis.__recordFetchTiming`.
unsafe extern "C" fn cb_record_fetch_timing_ex(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(perf) =
        get_prop(scope, global, "performance").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    if !get_prop(scope, perf, "_recordResource").is_some_and(|v| v.is_function()) {
        return;
    }
    let t0 = args
        .get(0)
        .number_value(scope)
        .filter(|n| n.is_finite() && *n >= 0.0)
        .unwrap_or(0.0);
    let url_v = args.get(1);
    let url_s = if url_v.boolean_value(scope) {
        url_v.to_rust_string_lossy(scope)
    } else {
        String::new()
    };
    let init_v = args.get(2);
    let init_s = if init_v.boolean_value(scope) {
        init_v.to_rust_string_lossy(scope)
    } else {
        "fetch".to_string()
    };
    if init_s == "__skip__" {
        return;
    }
    let parsed = Local::<v8::Object>::try_from(args.get(3)).ok();
    let opts = Local::<v8::Object>::try_from(args.get(4)).ok();
    let now = call_method(scope, perf, "now", &[])
        .and_then(|v| v.number_value(scope))
        .filter(|n| n.is_finite())
        .unwrap_or(t0);
    let end_t = now.max(t0);
    let dur = (end_t - t0).max(0.0);

    let (page_origin, page_href) = page_origin_and_href(scope, global);
    let (scheme, url_origin) = extract_scheme_and_origin(scope, global, &url_s, &page_href);
    let is_data_or_blob = matches!(scheme.as_str(), "data" | "blob");

    let headers = parsed
        .and_then(|p| get_prop(scope, p, "headers"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());

    let raw_status = parsed
        .and_then(|p| get_prop(scope, p, "status"))
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);

    let is_opaque = parsed
        .and_then(|p| get_prop(scope, p, "isOpaqueNoCors"))
        .is_some_and(|v| v.boolean_value(scope))
        || opts
            .and_then(|op| get_prop(scope, op, "isOpaqueNoCors"))
            .is_some_and(|v| v.boolean_value(scope))
        || parsed
            .and_then(|p| get_prop(scope, p, "type"))
            .filter(|v| v.is_string())
            .is_some_and(|v| {
                let s = v.to_rust_string_lossy(scope);
                s == "opaque" || s == "opaqueredirect"
            });

    let from_cache = parsed
        .and_then(|p| get_prop(scope, p, "fromCache").or_else(|| get_prop(scope, p, "from_cache")))
        .is_some_and(|v| v.boolean_value(scope))
        || opts
            .and_then(|op| get_prop(scope, op, "fromCache"))
            .is_some_and(|v| v.boolean_value(scope));
    let revalidated_304 = parsed
        .and_then(|p| get_prop(scope, p, "revalidated304"))
        .is_some_and(|v| v.boolean_value(scope))
        || opts
            .and_then(|op| get_prop(scope, op, "revalidated304"))
            .is_some_and(|v| v.boolean_value(scope));

    // Determine TAO pass/fail.
    let explicit_tao = parsed
        .and_then(|p| get_prop(scope, p, "taoPassed"))
        .filter(|v| v.is_boolean())
        .map(|v| v.boolean_value(scope));
    let mut tao_passed = if let Some(b) = explicit_tao {
        b
    } else if is_data_or_blob {
        true
    } else {
        let same_origin =
            !url_origin.is_empty() && url_origin != "null" && url_origin == page_origin;
        if same_origin {
            true
        } else {
            headers
                .and_then(|h| get_header_ci(scope, h, "timing-allow-origin"))
                .is_some_and(|v| tao_header_allows(&v, &page_origin))
        }
    };
    // Check final_url / redirect hops if TAO was not explicitly resolved.
    let has_redirects = parsed
        .and_then(|p| get_prop(scope, p, "redirects"))
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        .is_some_and(|a| a.length() > 0)
        || parsed
            .and_then(|p| get_prop(scope, p, "redirected"))
            .is_some_and(|v| v.boolean_value(scope))
        || parsed
            .and_then(|p| get_prop(scope, p, "final_url"))
            .filter(|v| v.is_string())
            .is_some_and(|v| {
                let f = v.to_rust_string_lossy(scope);
                !f.is_empty() && f != url_s
            });
    if explicit_tao.is_none() && tao_passed && !is_data_or_blob {
        if let Some(p) = parsed {
            if let Some(fin) = get_prop(scope, p, "final_url")
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .filter(|s| !s.is_empty() && s != &url_s)
            {
                let (_, fin_origin) = extract_scheme_and_origin(scope, global, &fin, &page_href);
                if fin_origin != page_origin {
                    let allows = headers
                        .and_then(|h| get_header_ci(scope, h, "timing-allow-origin"))
                        .is_some_and(|v| tao_header_allows(&v, &page_origin));
                    if !allows {
                        tao_passed = false;
                    }
                }
            }
            if tao_passed {
                if let Some(hops) = get_prop(scope, p, "redirects")
                    .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                {
                    for i in 0..hops.length() {
                        if let Some(hop) = hops
                            .get_index(scope, i)
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        {
                            if let Some(ht) =
                                get_prop(scope, hop, "taoPassed").filter(|v| v.is_boolean())
                            {
                                if !ht.boolean_value(scope) {
                                    tao_passed = false;
                                    break;
                                }
                            } else if let Some(hu) = get_prop(scope, hop, "url")
                                .filter(|v| v.is_string())
                                .map(|v| v.to_rust_string_lossy(scope))
                            {
                                let (_, ho) =
                                    extract_scheme_and_origin(scope, global, &hu, &page_href);
                                if ho != page_origin {
                                    let hop_ok = get_prop(scope, hop, "headers")
                                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                                        .and_then(|hh| {
                                            get_header_ci(scope, hh, "timing-allow-origin")
                                        })
                                        .is_some_and(|v| tao_header_allows(&v, &page_origin));
                                    if !hop_ok {
                                        tao_passed = false;
                                        break;
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    if raw_status == 0 && !is_data_or_blob {
        tao_passed = false;
    }

    let cors_exposed = if is_opaque || (raw_status == 0 && !is_data_or_blob) {
        false
    } else if let Some(b) = parsed
        .and_then(|p| get_prop(scope, p, "corsExposed"))
        .filter(|v| v.is_boolean())
    {
        b.boolean_value(scope)
    } else if is_data_or_blob {
        true
    } else {
        let same_origin =
            !url_origin.is_empty() && url_origin != "null" && url_origin == page_origin;
        let cors_tainted = parsed
            .and_then(|p| get_prop(scope, p, "corsTainted"))
            .is_some_and(|v| v.boolean_value(scope));
        if same_origin && !cors_tainted {
            true
        } else {
            headers
                .and_then(|h| get_header_ci(scope, h, "access-control-allow-origin"))
                .is_some_and(|v| !v.trim().is_empty())
        }
    };

    // Exact decoded byte count (NEVER UTF-16 code units!).
    let mut decoded_size = 0usize;
    if let Some(p) = parsed {
        if let Some(ds) = get_prop(scope, p, "decodedBodySize")
            .filter(|v| v.is_number())
            .and_then(|v| v.number_value(scope))
            .filter(|n| n.is_finite() && *n >= 0.0)
        {
            decoded_size = ds as usize;
        } else if let Some(b64) = get_prop(scope, p, "bodyBase64").filter(|v| v.is_string()) {
            let s = b64.to_rust_string_lossy(scope);
            if !s.is_empty() {
                decoded_size = decode_base64_clean(&s).len();
            }
        } else if let Some(b) = get_prop(scope, p, "body").filter(|v| v.is_string()) {
            decoded_size = b.to_rust_string_lossy(scope).len();
        }
    }

    let raw_content_encoding = parsed
        .and_then(|p| get_prop(scope, p, "contentEncoding"))
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .or_else(|| headers.and_then(|h| get_header_ci(scope, h, "content-encoding")))
        .unwrap_or_default();
    let content_encoding = normalize_content_encoding(&raw_content_encoding);

    let encoded_size = parsed
        .and_then(|p| get_prop(scope, p, "encodedBodySize"))
        .filter(|v| v.is_number())
        .and_then(|v| v.number_value(scope))
        .filter(|n| n.is_finite() && *n >= 0.0)
        .map(|n| n as usize)
        .or_else(|| {
            if !content_encoding.is_empty() {
                headers
                    .and_then(|h| get_header_ci(scope, h, "content-length"))
                    .and_then(|v| v.trim().parse::<usize>().ok())
            } else {
                None
            }
        })
        .unwrap_or(decoded_size);

    let exposed_status = if !cors_exposed { 0 } else { raw_status };
    let exposed_encoded = if cors_exposed { encoded_size } else { 0 };
    let exposed_decoded = if cors_exposed { decoded_size } else { 0 };
    let exposed_ct = if !cors_exposed {
        String::new()
    } else if scheme == "data" {
        headers
            .and_then(|h| get_header_ci(scope, h, "content-type"))
            .map(|s| minimize_content_type(&s))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| data_url_content_type(&url_s))
    } else {
        parsed
            .and_then(|p| get_prop(scope, p, "contentType"))
            .filter(|v| v.is_string())
            .map(|v| minimize_content_type(&v.to_rust_string_lossy(scope)))
            .filter(|s| !s.is_empty())
            .or_else(|| {
                headers
                    .and_then(|h| get_header_ci(scope, h, "content-type"))
                    .map(|s| minimize_content_type(&s))
            })
            .unwrap_or_default()
    };
    let exposed_ce = if cors_exposed {
        content_encoding
    } else {
        String::new()
    };

    let o = v8::Object::new(scope);
    let nv = v8_str(scope, &url_s);
    let stv = v8::Number::new(scope, t0);
    let duv = v8::Number::new(scope, dur);
    let iv = v8_str(scope, &init_s);
    let rsv = v8::Integer::new(scope, exposed_status);
    let rev = v8::Number::new(scope, end_t);
    set_prop(scope, o, "name", nv.into());
    set_prop(scope, o, "startTime", stv.into());
    set_prop(scope, o, "duration", duv.into());
    set_prop(scope, o, "initiatorType", iv.into());
    set_prop(scope, o, "responseStatus", rsv.into());
    set_prop(scope, o, "responseEnd", rev.into());

    let ev_sz = v8::Number::new(scope, exposed_encoded as f64);
    let dv_sz = v8::Number::new(scope, exposed_decoded as f64);
    let ctv = v8_str(scope, &exposed_ct);
    let cev = v8_str(scope, &exposed_ce);
    set_prop(scope, o, "encodedBodySize", ev_sz.into());
    set_prop(scope, o, "decodedBodySize", dv_sz.into());
    set_prop(scope, o, "contentType", ctv.into());
    set_prop(scope, o, "contentEncoding", cev.into());

    let init_url_s = opts
        .and_then(|op| get_prop(scope, op, "initiatorUrl"))
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .filter(|s| !s.is_empty())
        .or_else(|| {
            parsed
                .and_then(|p| get_prop(scope, p, "initiatorUrl"))
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| capture_initiator_url(scope, global));
    let iuv = v8_str(scope, &init_url_s);
    set_prop(scope, o, "initiatorUrl", iuv.into());

    let z = v8::Number::new(scope, 0.0);
    let emp = v8_str(scope, "");

    if !tao_passed {
        set_prop(scope, o, "fetchStart", stv.into());
        for k in [
            "redirectStart",
            "redirectEnd",
            "domainLookupStart",
            "domainLookupEnd",
            "connectStart",
            "connectEnd",
            "secureConnectionStart",
            "requestStart",
            "responseStart",
            "finalResponseHeadersStart",
            "firstInterimResponseStart",
            "transferSize",
        ] {
            set_prop(scope, o, k, z.into());
        }
        for k in ["nextHopProtocol", "deliveryType"] {
            set_prop(scope, o, k, emp.into());
        }
        let empty_st = v8::Array::new(scope, 0);
        set_prop(scope, o, "serverTiming", empty_st.into());
    } else {
        let (redir_start, redir_end, fetch_start) = if has_redirects {
            let rs_off = parsed
                .and_then(|p| get_prop(scope, p, "redirectStartMs"))
                .and_then(|v| v.number_value(scope))
                .filter(|n| n.is_finite() && *n >= 0.0);
            let re_off = parsed
                .and_then(|p| get_prop(scope, p, "redirectEndMs"))
                .and_then(|v| v.number_value(scope))
                .filter(|n| n.is_finite() && *n > 0.0);
            let rs = rs_off
                .map(|off| (t0 + off).min(end_t))
                .or_else(|| {
                    parsed
                        .and_then(|p| get_prop(scope, p, "redirectStart"))
                        .and_then(|v| v.number_value(scope))
                        .filter(|n| n.is_finite() && *n >= t0)
                })
                .unwrap_or(t0);
            let re = re_off
                .map(|off| (t0 + off).clamp(rs, end_t))
                .or_else(|| {
                    parsed
                        .and_then(|p| get_prop(scope, p, "redirectEnd"))
                        .and_then(|v| v.number_value(scope))
                        .filter(|n| n.is_finite() && *n >= rs)
                })
                .unwrap_or(rs);
            (rs, re, re)
        } else {
            (0.0, 0.0, t0)
        };
        let rs_v = v8::Number::new(scope, redir_start);
        let re_v = v8::Number::new(scope, redir_end);
        let fs_v = v8::Number::new(scope, fetch_start);
        set_prop(scope, o, "redirectStart", rs_v.into());
        set_prop(scope, o, "redirectEnd", re_v.into());
        set_prop(scope, o, "fetchStart", fs_v.into());
        set_prop(scope, o, "domainLookupStart", fs_v.into());
        set_prop(scope, o, "domainLookupEnd", fs_v.into());
        set_prop(scope, o, "connectStart", fs_v.into());
        set_prop(scope, o, "connectEnd", fs_v.into());
        let sec_start = if scheme == "https" { fetch_start } else { 0.0 };
        let sec_v = v8::Number::new(scope, sec_start);
        set_prop(scope, o, "secureConnectionStart", sec_v.into());
        set_prop(scope, o, "requestStart", fs_v.into());
        let resp_start = parsed
            .and_then(|p| get_prop(scope, p, "responseStartMs"))
            .and_then(|v| v.number_value(scope))
            .filter(|n| n.is_finite() && *n > 0.0)
            .map(|off| (t0 + off).clamp(fetch_start, end_t))
            .or_else(|| {
                parsed
                    .and_then(|p| get_prop(scope, p, "responseStart"))
                    .and_then(|v| v.number_value(scope))
                    .filter(|n| n.is_finite() && *n >= fetch_start)
                    .map(|n| n.min(end_t))
            })
            .unwrap_or(fetch_start);
        let rsp_v = v8::Number::new(scope, resp_start);
        set_prop(scope, o, "responseStart", rsp_v.into());
        set_prop(scope, o, "finalResponseHeadersStart", rsp_v.into());
        let interim = parsed
            .and_then(|p| get_prop(scope, p, "firstInterimResponseStart"))
            .and_then(|v| v.number_value(scope))
            .filter(|n| n.is_finite() && *n >= 0.0)
            .unwrap_or(0.0);
        let int_v = v8::Number::new(scope, interim);
        set_prop(scope, o, "firstInterimResponseStart", int_v.into());

        let xfer = compute_transfer_size(
            true,
            from_cache,
            revalidated_304,
            &scheme,
            raw_status,
            exposed_encoded,
        );
        let xv = v8::Number::new(scope, xfer as f64);
        set_prop(scope, o, "transferSize", xv.into());

        let proto = if is_data_or_blob || raw_status == 0 {
            String::new()
        } else {
            parsed
                .and_then(|p| {
                    get_prop(scope, p, "nextHopProtocol")
                        .or_else(|| get_prop(scope, p, "next_hop_protocol"))
                })
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "http/1.1".to_string())
        };
        let pv = v8_str(scope, &proto);
        set_prop(scope, o, "nextHopProtocol", pv.into());

        let delivery = parsed
            .and_then(|p| get_prop(scope, p, "deliveryType"))
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                if from_cache {
                    "cache".to_string()
                } else {
                    String::new()
                }
            });
        let dlv = v8_str(scope, &delivery);
        set_prop(scope, o, "deliveryType", dlv.into());

        let st_hdr = parsed
            .and_then(|p| get_prop(scope, p, "serverTiming"))
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .or_else(|| headers.and_then(|h| get_header_ci(scope, h, "server-timing")))
            .unwrap_or_default();
        let st_arr = server_timing_to_v8(scope, &st_hdr);
        set_prop(scope, o, "serverTiming", st_arr.into());
    }

    if let Some(op) = opts {
        if let Some(names) = op.get_own_property_names(scope, v8::GetPropertyNamesArgs::default()) {
            for i in 0..names.length() {
                if let Some(k) = names.get_index(scope, i) {
                    if let Some(v) = op.get(scope, k) {
                        o.set(scope, k, v);
                    }
                }
            }
        }
    }
    let _ = call_method(scope, perf, "_recordResource", &[o.into()]);
}

/// Convert a Rust `ResourceTimingRecord` JSON object (from `op_resource_timings_json`)
/// into a `PerformanceResourceTiming` internal `rec` object with full TAO, sizes,
/// content-type/encoding, protocol, deliveryType, redirect, and Server-Timing fields.
pub(super) fn build_rust_resource_rec<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    r: Local<'_, v8::Object>,
    to: f64,
) -> Local<'s, v8::Object> {
    let rec = v8::Object::new(scope);
    let name = get_prop(scope, r, "name")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let nv = v8_str(scope, &name);
    set_prop(scope, rec, "name", nv.into());

    let start_epoch = get_prop(scope, r, "start")
        .and_then(|v| v.number_value(scope))
        .filter(|n| n.is_finite())
        .unwrap_or(0.0);
    let start_t = (start_epoch - to).max(0.0);
    let dur_n = get_prop(scope, r, "duration")
        .and_then(|v| v.number_value(scope))
        .filter(|n| n.is_finite())
        .unwrap_or(0.0)
        .max(0.0);
    let end_t = start_t + dur_n;
    let st_v = v8::Number::new(scope, start_t);
    let dv = v8::Number::new(scope, dur_n);
    let ev = v8::Number::new(scope, end_t);
    set_prop(scope, rec, "startTime", st_v.into());
    set_prop(scope, rec, "duration", dv.into());
    set_prop(scope, rec, "responseEnd", ev.into());

    let init = get_prop(scope, r, "initiatorType")
        .filter(|v| v.is_string() && v.boolean_value(scope))
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_else(|| "other".to_string());
    let iv = v8_str(scope, &init);
    set_prop(scope, rec, "initiatorType", iv.into());

    let global = scope.get_current_context().global(scope);
    let init_url_s = get_prop(scope, r, "initiatorUrl")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .filter(|s| !s.is_empty())
        .or_else(|| {
            if init == "css" {
                find_css_initiator_href(scope, global, &name)
            } else {
                None
            }
        })
        .unwrap_or_else(|| {
            let (_, page_href) = page_origin_and_href(scope, global);
            if !page_href.is_empty() && page_href != "about:blank" {
                page_href
            } else {
                String::new()
            }
        });
    let iuv = v8_str(scope, &init_url_s);
    set_prop(scope, rec, "initiatorUrl", iuv.into());

    let rb = get_prop(scope, r, "renderBlocking").is_some_and(|v| v.boolean_value(scope));
    let rbv = v8::Boolean::new(scope, rb);
    set_prop(scope, rec, "renderBlocking", rbv.into());

    let tao_passed = get_prop(scope, r, "taoPassed")
        .filter(|v| v.is_boolean())
        .map(|v| v.boolean_value(scope))
        .unwrap_or(true);
    let is_opaque = get_prop(scope, r, "isOpaqueNoCors").is_some_and(|v| v.boolean_value(scope));
    let from_cache = get_prop(scope, r, "fromCache").is_some_and(|v| v.boolean_value(scope));
    let raw_status = get_prop(scope, r, "status")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let exposed_status = if is_opaque { 0 } else { raw_status };
    let stsv = v8::Integer::new(scope, exposed_status);
    set_prop(scope, rec, "responseStatus", stsv.into());

    let scheme = name
        .split_once(':')
        .map(|(s, _)| s.to_ascii_lowercase())
        .unwrap_or_default();
    let tao_passed = if raw_status == 0 && !matches!(scheme.as_str(), "data" | "blob") {
        false
    } else {
        tao_passed
    };
    let z = v8::Number::new(scope, 0.0);
    let emp = v8_str(scope, "");

    let decoded = if is_opaque {
        0
    } else {
        get_prop(scope, r, "bodySize")
            .and_then(|v| v.number_value(scope))
            .filter(|n| n.is_finite() && *n >= 0.0)
            .unwrap_or(0.0) as usize
    };
    let encoded = if is_opaque {
        0
    } else {
        get_prop(scope, r, "encodedBodySize")
            .and_then(|v| v.number_value(scope))
            .filter(|n| n.is_finite() && *n >= 0.0)
            .map(|n| n as usize)
            .unwrap_or(decoded)
    };

    if !tao_passed {
        set_prop(scope, rec, "fetchStart", st_v.into());
        for k in [
            "redirectStart",
            "redirectEnd",
            "domainLookupStart",
            "domainLookupEnd",
            "connectStart",
            "connectEnd",
            "secureConnectionStart",
            "requestStart",
            "responseStart",
            "finalResponseHeadersStart",
            "firstInterimResponseStart",
            "transferSize",
            "encodedBodySize",
            "decodedBodySize",
        ] {
            set_prop(scope, rec, k, z.into());
        }
        for k in [
            "nextHopProtocol",
            "contentEncoding",
            "contentType",
            "deliveryType",
        ] {
            set_prop(scope, rec, k, emp.into());
        }
        let empty_st = v8::Array::new(scope, 0);
        set_prop(scope, rec, "serverTiming", empty_st.into());
    } else {
        let xfer = compute_transfer_size(true, from_cache, false, &scheme, raw_status, encoded);
        let xv = v8::Number::new(scope, xfer as f64);
        let ebs = v8::Number::new(scope, encoded as f64);
        let dbs = v8::Number::new(scope, decoded as f64);
        set_prop(scope, rec, "transferSize", xv.into());
        set_prop(scope, rec, "encodedBodySize", ebs.into());
        set_prop(scope, rec, "decodedBodySize", dbs.into());

        let rstart_epoch = get_prop(scope, r, "redirectStart")
            .and_then(|v| v.number_value(scope))
            .filter(|n| n.is_finite() && *n > 0.0)
            .unwrap_or(0.0);
        let rend_epoch = get_prop(scope, r, "redirectEnd")
            .and_then(|v| v.number_value(scope))
            .filter(|n| n.is_finite() && *n > 0.0)
            .unwrap_or(0.0);
        let (rs, re, fs) = if rstart_epoch > 0.0 && rend_epoch >= rstart_epoch {
            let s0 = (rstart_epoch - to).max(0.0);
            let e0 = (rend_epoch - to).max(s0);
            (s0, e0, e0)
        } else {
            (0.0, 0.0, start_t)
        };
        let rs_v = v8::Number::new(scope, rs);
        let re_v = v8::Number::new(scope, re);
        let fs_v = v8::Number::new(scope, fs);
        set_prop(scope, rec, "redirectStart", rs_v.into());
        set_prop(scope, rec, "redirectEnd", re_v.into());
        set_prop(scope, rec, "fetchStart", fs_v.into());
        set_prop(scope, rec, "domainLookupStart", fs_v.into());
        set_prop(scope, rec, "domainLookupEnd", fs_v.into());
        set_prop(scope, rec, "connectStart", fs_v.into());
        set_prop(scope, rec, "connectEnd", fs_v.into());
        let sec = if scheme == "https" { fs } else { 0.0 };
        let sec_v = v8::Number::new(scope, sec);
        set_prop(scope, rec, "secureConnectionStart", sec_v.into());
        set_prop(scope, rec, "requestStart", fs_v.into());
        set_prop(scope, rec, "responseStart", fs_v.into());
        set_prop(scope, rec, "finalResponseHeadersStart", fs_v.into());
        set_prop(scope, rec, "firstInterimResponseStart", z.into());

        let proto = get_prop(scope, r, "nextHopProtocol")
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_else(|| {
                if matches!(scheme.as_str(), "http" | "https") && raw_status > 0 {
                    "http/1.1".to_string()
                } else {
                    String::new()
                }
            });
        let pv = v8_str(scope, &proto);
        set_prop(scope, rec, "nextHopProtocol", pv.into());

        let ct = if is_opaque {
            String::new()
        } else {
            get_prop(scope, r, "contentType")
                .filter(|v| v.is_string())
                .map(|v| minimize_content_type(&v.to_rust_string_lossy(scope)))
                .unwrap_or_default()
        };
        let ctv = v8_str(scope, &ct);
        set_prop(scope, rec, "contentType", ctv.into());

        let ce = if is_opaque {
            String::new()
        } else {
            get_prop(scope, r, "contentEncoding")
                .filter(|v| v.is_string())
                .map(|v| normalize_content_encoding(&v.to_rust_string_lossy(scope)))
                .unwrap_or_default()
        };
        let cev = v8_str(scope, &ce);
        set_prop(scope, rec, "contentEncoding", cev.into());

        let deliv = if from_cache { "cache" } else { "" };
        let dlv = v8_str(scope, deliv);
        set_prop(scope, rec, "deliveryType", dlv.into());

        let st_hdr = get_prop(scope, r, "serverTiming")
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let st_arr = server_timing_to_v8(scope, &st_hdr);
        set_prop(scope, rec, "serverTiming", st_arr.into());
    }
    rec
}

/// Install `globalThis.__diting_recordFetchTimingEx` and upgrade
/// `globalThis.__recordFetchTiming` to delegate directly to it.
pub(super) fn install_perf_rt(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let Some(f_ex) = make_native_fn(
        scope,
        cb_record_fetch_timing_ex,
        "__diting_recordFetchTimingEx",
        5,
        None,
    ) else {
        return;
    };
    install_hidden_val(scope, global, "__diting_recordFetchTimingEx", f_ex.into());
    // Install `__recordFetchTiming` only if `fetch_helpers_d1j` did not already
    // install its delegating trampoline to `globalThis.__diting_recordFetchTimingEx`.
    install_hidden_val(scope, global, "__recordFetchTiming", f_ex.into());
    super::domcore_move_before_d2::install_domcore_overrides(scope, global);
    super::ws_stream_d2::install_ws_stream(scope, global);
}
