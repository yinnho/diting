//! Resource Timing Level 2 engine: TAO gating, exact byte sizes, transferSize,
//! redirect timing, minimized contentType, contentEncoding, nextHopProtocol,
//! deliveryType, and RFC-compliant `Server-Timing` header parsing.

use v8::Local;

use crate::webidl::core::v8_util::{
    as_arr, as_obj, idx_obj, istr, owner_doc_get, priv_get, priv_get_bool, priv_get_obj, prop_arr,
    prop_fn, prop_obj, prop_str, prop_str_lossy, set_prop_bool, set_prop_f64, set_prop_i32,
    set_prop_str, webidl_cb,
};
use crate::webidl::dom::dom_shims_core::install_hidden_val;
use crate::webidl::fetch::blob_form::{call_method, get_prop, set_prop, v8_str};
use crate::webidl::fetch::fetch_helpers::decode_base64_clean;
use crate::webidl::finalize::finalize_window::make_native_fn;

crate::webidl::core::v8_util::ext_refs!(cb_record_fetch_timing_ex);

#[inline]
fn iget<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
    bytes: &[u8],
) -> Option<Local<'s, v8::Value>> {
    let k = istr(scope, bytes);
    obj.get(scope, k.into())
}

#[inline]
fn resolve_doc_win<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
) -> Local<'s, v8::Object> {
    if let Some(md) = crate::dom_wrapper::cached_main_doc_fast(scope)
        && md.strict_equals(doc.into())
    {
        return top_win_for(scope, global);
    }
    if crate::dom_wrapper::has_child_iframes(scope)
        && let Some(fe) = priv_get_obj(scope, doc, b"diting#iframeEl")
    {
        if !priv_get_bool(scope, fe, b"diting#isAuxPopup")
            && let Some(iw) = priv_get_obj(scope, fe, b"diting#iframeWin")
        {
            return iw;
        }
        return iget(scope, doc, b"defaultView")
            .and_then(as_obj)
            .or_else(|| priv_get_obj(scope, fe, b"diting#iframeWin"))
            .unwrap_or_else(|| Local::new(scope, global));
    }
    if let Some((nid, brand)) = crate::dom_wrapper::dom_node_nid_and_brand(scope, doc)
        && (brand & crate::dom_wrapper::DOM_BRAND_DOCUMENT) != 0
    {
        if crate::dom_wrapper::with_fast_dom_tree(scope, |h| h.is_main_document(nid)) == Some(true)
        {
            return top_win_for(scope, global);
        }
        return Local::new(scope, global);
    }
    iget(scope, doc, b"defaultView")
        .and_then(as_obj)
        .unwrap_or_else(|| Local::new(scope, global))
}

#[inline]
fn top_win_for<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Local<'s, v8::Object> {
    if !crate::dom_wrapper::has_child_iframes(scope) {
        return Local::new(scope, global);
    }
    crate::webidl::iframe::iframe_context::top_global_for_child_global(scope, global)
        .unwrap_or_else(|| Local::new(scope, global))
}

fn resolve_packed_node_win<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    node: Local<'_, v8::Object>,
    nid: i32,
    brand: i32,
) -> Local<'s, v8::Object> {
    if (brand & crate::dom_wrapper::DOM_BRAND_DOCUMENT) != 0 {
        if crate::dom_wrapper::with_fast_dom_tree(scope, |h| h.is_main_document(nid)) == Some(true)
        {
            return top_win_for(scope, global);
        }
        return resolve_doc_win(scope, global, node);
    }
    if let Some(d) = owner_doc_get(scope, node.into()).and_then(as_obj) {
        return resolve_doc_win(scope, global, d);
    }
    if let Some(walk) = crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
        if h.is_connected(nid) {
            return (true, -1i32, 0i32);
        }
        let view = h.0.read_view();
        let has_shadow = view.has_shadow_roots();
        let mut cur = diting_dom::NodeId::new(nid as u32);
        for _ in 0..256 {
            if let Some(p) = view.get(cur).and_then(|n| n.parent) {
                cur = p;
                continue;
            }
            if has_shadow && let Some(host) = view.shadow_host(cur) {
                cur = host;
                continue;
            }
            break;
        }
        let top_nid = cur.raw() as i32;
        let top_nt = view.get(cur).map_or(0, |n| match &n.data {
            diting_dom::NodeData::Document => 9,
            diting_dom::NodeData::DocumentFragment => 11,
            _ => 1,
        });
        (false, top_nid, top_nt)
    }) {
        if walk.0 {
            return top_win_for(scope, global);
        }
        if walk.2 == 9 {
            return Local::new(scope, global);
        }
        if walk.1 >= 0 && crate::dom_wrapper::is_doc_root_nid(scope, walk.1) {
            if let Some(rid) = crate::dom_wrapper::iframe_root_realm_fast(scope, walk.1)
                && let Some((_, Some(w))) = crate::dom_wrapper::lookup_creation_realm(scope, rid)
            {
                return w;
            }
            if let Some(root_el) = crate::dom_wrapper::wrapper_get_fast(scope, walk.1)
                && let Some(od) = iget(scope, root_el, b"_ownerDoc").and_then(as_obj)
            {
                return resolve_doc_win(scope, global, od);
            }
        } else if walk.2 != 11 {
            let rid = crate::dom_wrapper::node_creation_realm(scope, walk.1);
            if rid != 0
                && let Some((_, Some(w))) = crate::dom_wrapper::lookup_creation_realm(scope, rid)
            {
                return w;
            }
            if rid == 0
                && matches!(
                    crate::dom_wrapper::cached_realm_doc_flags(scope),
                    Some((0, _))
                )
            {
                return top_win_for(scope, global);
            }
        }
    }
    iget(scope, node, b"ownerDocument")
        .and_then(as_obj)
        .map(|d| resolve_doc_win(scope, global, d))
        .unwrap_or_else(|| Local::new(scope, global))
}

fn fast_iframe_href_origin(
    scope: &mut v8::PinScope<'_, '_>,
    win: Local<'_, v8::Object>,
) -> Option<(String, String)> {
    priv_get_obj(scope, win, b"diting#iframeLoc")?;
    let u = priv_get(scope, win, b"diting#iframeUrl")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))?;
    let is_http = u
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("http://"))
        || u.get(..8)
            .is_some_and(|p| p.eq_ignore_ascii_case("https://"));
    if !is_http {
        return None;
    }
    let parsed = url::Url::parse(&u).ok()?;
    let href = parsed.as_str().to_string();
    let origin = if crate::webidl::iframe::iframe_nav::frame_el_of_win(scope, win)
        .is_some_and(|fe| crate::webidl::iframe::iframe_nav::is_sandboxed_opaque(scope, fe))
    {
        "null".to_string()
    } else {
        parsed.origin().ascii_serialization()
    };
    Some((href, origin))
}

/// Resolve `(targetPerf, pageOrigin, pageHref)` for a DOM node, Document, or
/// Window so subresource Resource Timing entries attribute to the initiating
/// browsing context rather than always leaking into the top-level window.
pub(crate) fn owner_rt_context<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    node_or_doc_or_win: Local<'_, v8::Object>,
) -> (Option<Local<'s, v8::Object>>, String, String) {
    let has_iframes = crate::dom_wrapper::has_child_iframes(scope);
    let mut known_perf: Option<Local<'s, v8::Object>> = None;
    let win = if node_or_doc_or_win.strict_equals(global.into()) {
        Local::new(scope, global)
    } else if has_iframes
        && let Some(bp) = priv_get_obj(
            scope,
            node_or_doc_or_win,
            crate::webidl::iframe::iframe_runner::PRIV_IFRAME_BACKING_PERF,
        )
    {
        known_perf = Some(bp);
        Local::new(scope, node_or_doc_or_win)
    // fast-path: non-packed/proxy objects fall back to `dom_node_nid_and_brand` and Window/Document checks below
    } else if let Some((nid, brand)) =
        crate::dom_wrapper::dom_node_nid_and_brand_fast(node_or_doc_or_win)
            .or_else(|| crate::dom_wrapper::dom_node_nid_and_brand(scope, node_or_doc_or_win))
    {
        resolve_packed_node_win(scope, global, node_or_doc_or_win, nid, brand)
    } else if has_iframes && priv_get_obj(scope, node_or_doc_or_win, b"diting#iframeEl").is_some() {
        resolve_doc_win(scope, global, node_or_doc_or_win)
    } else if iget(scope, node_or_doc_or_win, b"document")
        .is_some_and(|v| v.is_object() && !v.is_null())
        && (iget(scope, node_or_doc_or_win, b"performance")
            .is_some_and(|v| v.is_object() && !v.is_null())
            || {
                known_perf = crate::webidl::iframe::iframe_runner::iframe_backing_perf(
                    scope,
                    node_or_doc_or_win,
                );
                known_perf.is_some()
            })
    {
        Local::new(scope, node_or_doc_or_win)
    } else {
        let doc = if iget(scope, node_or_doc_or_win, b"nodeType")
            .and_then(|v| v.uint32_value(scope))
            == Some(9)
        {
            Some(Local::new(scope, node_or_doc_or_win))
        } else {
            owner_doc_get(scope, node_or_doc_or_win.into())
                .and_then(as_obj)
                .or_else(|| iget(scope, node_or_doc_or_win, b"ownerDocument").and_then(as_obj))
        };
        doc.map(|d| resolve_doc_win(scope, global, d))
            .unwrap_or_else(|| Local::new(scope, global))
    };
    let target_perf = known_perf
        .or_else(|| {
            if has_iframes {
                priv_get_obj(
                    scope,
                    win,
                    crate::webidl::iframe::iframe_runner::PRIV_IFRAME_BACKING_PERF,
                )
            } else {
                None
            }
        })
        .or_else(|| {
            iget(scope, win, b"performance")
                .and_then(as_obj)
                .map(|p| priv_get_obj(scope, p, b"diting#rawPerf").unwrap_or(p))
        });
    if has_iframes && let Some((page_href, page_origin)) = fast_iframe_href_origin(scope, win) {
        return (target_perf, page_origin, page_href);
    }
    let loc = if has_iframes {
        priv_get_obj(scope, win, b"diting#iframeLoc")
    } else {
        None
    }
    .or_else(|| iget(scope, win, b"location").and_then(as_obj));
    let mut page_href = loc
        .and_then(|l| iget(scope, l, b"href"))
        .filter(|v| v.boolean_value(scope))
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if (page_href.is_empty() || page_href == "about:srcdoc" || page_href == "about:blank")
        && let Some(base) = iget(scope, win, b"document")
            .and_then(as_obj)
            .and_then(|d| iget(scope, d, b"baseURI"))
            .filter(|v| v.is_string() && v.boolean_value(scope))
            .map(|v| v.to_rust_string_lossy(scope))
            .filter(|s| s.contains("://"))
    {
        page_href = base;
    }
    let page_origin = loc
        .and_then(|l| iget(scope, l, b"origin"))
        .filter(|v| v.boolean_value(scope))
        .map(|v| v.to_rust_string_lossy(scope))
        .filter(|s| !s.is_empty() && s != "undefined")
        .unwrap_or_default();
    (target_perf, page_origin, page_href)
}

pub(crate) fn apply_owner_rt_opts(
    scope: &mut v8::PinScope<'_, '_>,
    opts: Local<'_, v8::Object>,
    target_perf: Option<Local<'_, v8::Object>>,
    page_origin: &str,
    page_href: &str,
) {
    if let Some(tp) = target_perf {
        set_prop(scope, opts, "targetPerf", tp.into());
    }
    if !page_origin.is_empty() {
        set_prop_str(scope, opts, "pageOrigin", page_origin);
    }
    if !page_href.is_empty() {
        set_prop_str(scope, opts, "pageHref", page_href);
    }
}

/// Minimize a supported MIME type per WHATWG MIME Sniffing §4.6.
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
    let ty_l = ty.to_ascii_lowercase();
    let sub_l = sub.to_ascii_lowercase();
    let lowered = format!("{ty_l}/{sub_l}");
    if matches!(
        lowered.as_str(),
        "application/ecmascript"
            | "application/javascript"
            | "application/x-ecmascript"
            | "application/x-javascript"
            | "text/ecmascript"
            | "text/javascript"
            | "text/javascript1.0"
            | "text/javascript1.1"
            | "text/javascript1.2"
            | "text/javascript1.3"
            | "text/javascript1.4"
            | "text/javascript1.5"
            | "text/jscript"
            | "text/livescript"
            | "text/x-ecmascript"
            | "text/x-javascript"
    ) {
        return "text/javascript".to_string();
    }
    if lowered == "application/json" || lowered == "text/json" || sub_l.ends_with("+json") {
        return "application/json".to_string();
    }
    if lowered == "image/svg+xml" {
        return lowered;
    }
    if lowered == "text/xml" || lowered == "application/xml" || sub_l.ends_with("+xml") {
        return "text/xml".to_string();
    }
    lowered
}

/// Check W3C Resource Timing / Fetch §4.5 `Timing-Allow-Origin` header against
/// `page_origin`. Case-sensitive exact match (including opaque `"null"` when
/// explicitly listed) or `"*"`.
pub fn tao_header_allows(tao_header: &str, page_origin: &str) -> bool {
    let valid_origin = !page_origin.is_empty();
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
pub fn parse_server_timing_header(header: &str) -> Vec<(String, f64, String)> {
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
                            i += 1 + header[i + 1..].chars().next().map_or(1, char::len_utf8);
                            continue;
                        }
                        if bytes[i] == b'"' {
                            i += 1;
                            break;
                        }
                        i += header[i..].chars().next().map_or(1, char::len_utf8);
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
                            if let Some(ch) = header[i + 1..].chars().next() {
                                pval.push(ch);
                                i += 1 + ch.len_utf8();
                            } else {
                                i += 1;
                            }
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
                if let Ok(n) = pval.parse::<f64>()
                    && n.is_finite()
                {
                    dur_val = n;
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
            && let Some(v) = hdrs.get(scope, k).filter(|v| !v.is_null_or_undefined())
        {
            return Some(v.to_rust_string_lossy(scope));
        }
    }
    None
}

fn page_origin_and_href(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> (String, String) {
    let loc = prop_obj(scope, global, "location");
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
        .or_else(|| prop_str(scope, global, "origin").filter(|s| !s.is_empty()))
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
    if let Some(url_ctor) = prop_fn(tc, global, "URL") {
        let uv = v8_str(tc, url_s);
        let parsed = if !base_href.is_empty() && base_href != "about:blank" {
            let bv = v8_str(tc, base_href);
            url_ctor.new_instance(tc, &[uv.into(), bv.into()])
        } else {
            url_ctor.new_instance(tc, &[uv.into()])
        };
        if let Some(uo) = parsed {
            let proto = prop_str_lossy(tc, uo, "protocol")
                .unwrap_or_default()
                .trim_end_matches(':')
                .to_ascii_lowercase();
            let orig = prop_str_lossy(tc, uo, "origin").unwrap_or_default();
            return (proto, orig);
        }
    }
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
    }
    let scheme = url_s
        .split_once(':')
        .map(|(s, _)| s.to_ascii_lowercase())
        .unwrap_or_default();
    (scheme, String::new())
}

/// Capture the initiating script/document URL for `PerformanceResourceTiming.initiatorUrl`.
///
/// Follows any active propagated task initiator (`setTimeout` / `setInterval` /
/// `scheduler.postTask`), then the bottom-most user JS frame on V8's stack (so
/// library helpers attribute to their caller), then `document.currentScript.src`,
/// and finally `document.URL` / `location.href`.
pub(crate) fn capture_initiator_url(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> String {
    if !super::perf_entries::is_window_global(scope, global) {
        let (_, page_href) = page_origin_and_href(scope, global);
        if !page_href.is_empty() && page_href != "about:blank" {
            return page_href;
        }
    }
    if let Some(live) = super::initiator_url::capture_live_js_initiator_url(scope, global) {
        return live;
    }
    if let Some(doc) = prop_obj(scope, global, "document")
        && let Some(doc_url) =
            prop_str(scope, doc, "URL").filter(|s| !s.is_empty() && s != "about:blank")
    {
        return doc_url;
    }
    let (_, page_href) = page_origin_and_href(scope, global);
    if !page_href.is_empty() && page_href != "about:blank" {
        return page_href;
    }
    String::new()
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

webidl_cb!(
    /// Core implementation for `globalThis.__diting_recordFetchTimingEx` and
    /// `globalThis.__recordFetchTiming`.
    fn cb_record_fetch_timing_ex(scope, global, args) {
        let opts = as_obj(args.get(4));
        let Some(perf) = opts
            .and_then(|op| prop_obj(scope, op, "targetPerf"))
            .or_else(|| prop_obj(scope, global, "performance"))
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
        let parsed = as_obj(args.get(3));
        let now = call_method(scope, perf, "now", &[])
            .and_then(|v| v.number_value(scope))
            .filter(|n| n.is_finite())
            .unwrap_or(t0);
        let end_t = now.max(t0);
        let dur = (end_t - t0).max(0.0);

        let (mut page_origin, mut page_href) = page_origin_and_href(scope, global);
        if let Some(op) = opts {
            if let Some(po) = prop_str(scope, op, "pageOrigin").filter(|s| !s.is_empty()) {
                page_origin = po;
            }
            if let Some(ph) = prop_str(scope, op, "pageHref").filter(|s| !s.is_empty()) {
                page_href = ph;
            }
        }
        let (scheme, url_origin) = extract_scheme_and_origin(scope, global, &url_s, &page_href);
        let is_data_or_blob = matches!(scheme.as_str(), "data" | "blob");

        let headers = parsed
            .and_then(|p| get_prop(scope, p, "headers"))
            .and_then(as_obj);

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
            .and_then(as_arr)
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
        if explicit_tao.is_none() && tao_passed && !is_data_or_blob
            && let Some(p) = parsed {
                if let Some(fin) =
                    prop_str(scope, p, "final_url").filter(|s| !s.is_empty() && s != &url_s)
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
                if tao_passed
                    && let Some(hops) = prop_arr(scope, p, "redirects") {
                        for i in 0..hops.length() {
                            if let Some(hop) = idx_obj(scope, hops, i) {
                                if let Some(ht) =
                                    get_prop(scope, hop, "taoPassed").filter(|v| v.is_boolean())
                                {
                                    if !ht.boolean_value(scope) {
                                        tao_passed = false;
                                        break;
                                    }
                                } else if let Some(hu) = prop_str(scope, hop, "url") {
                                    let (_, ho) =
                                        extract_scheme_and_origin(scope, global, &hu, &page_href);
                                    if ho != page_origin {
                                        let hop_ok = prop_obj(scope, hop, "headers")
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

        // Always drain any pending synchronous initiator queued for `url_s` so
        // `fetch()` / `XHR` (which pass explicit `opts.initiatorUrl`) never
        // leave stale entries in the per-URL FIFO queue.
        let pending_init = super::initiator_url::take_pending_initiator(scope, global, &url_s);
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
            .or(pending_init)
            .or_else(|| {
                if init_s == "css" {
                    super::initiator_url::find_css_initiator_href(scope, global, &url_s)
                } else {
                    None
                }
            })
            .unwrap_or_else(|| capture_initiator_url(scope, global));
        set_prop_str(scope, o, "initiatorUrl", &init_url_s);

        let z = v8::Number::new(scope, 0.0);
        let emp = v8_str(scope, "");

        if !tao_passed {
            set_prop(scope, o, "fetchStart", stv.into());
            for k in [
                "workerStart",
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
            let ws = parsed
                .and_then(|p| get_prop(scope, p, "workerStart"))
                .and_then(|v| v.number_value(scope))
                .filter(|n| n.is_finite() && *n > 0.0)
                .map(|n| n.clamp(t0.max(0.001), end_t.max(t0.max(0.001))))
                .unwrap_or(0.0);
            let fetch_start = if ws > 0.0 {
                fetch_start.max(ws)
            } else {
                fetch_start
            };
            let rs_v = v8::Number::new(scope, redir_start);
            let re_v = v8::Number::new(scope, redir_end);
            let fs_v = v8::Number::new(scope, fetch_start);
            set_prop_f64(scope, o, "workerStart", ws);
            set_prop(scope, o, "redirectStart", rs_v.into());
            set_prop(scope, o, "redirectEnd", re_v.into());
            set_prop(scope, o, "fetchStart", fs_v.into());
            set_prop(scope, o, "domainLookupStart", fs_v.into());
            set_prop(scope, o, "domainLookupEnd", fs_v.into());
            set_prop(scope, o, "connectStart", fs_v.into());
            set_prop(scope, o, "connectEnd", fs_v.into());
            let final_scheme = parsed
                .and_then(|p| {
                    get_prop(scope, p, "final_url")
                        .filter(|v| v.is_string() && v.boolean_value(scope))
                        .or_else(|| {
                            get_prop(scope, p, "url")
                                .filter(|v| v.is_string() && v.boolean_value(scope))
                        })
                })
                .map(|v| v.to_rust_string_lossy(scope))
                .and_then(|u| u.split_once(':').map(|(s, _)| s.to_ascii_lowercase()))
                .unwrap_or_else(|| scheme.clone());
            let sec_start = if final_scheme == "https" {
                fetch_start
            } else {
                0.0
            };
            set_prop_f64(scope, o, "secureConnectionStart", sec_start);
            set_prop(scope, o, "requestStart", fs_v.into());
            let first_interim = parsed
                .and_then(|p| get_prop(scope, p, "firstInterimResponseStartMs"))
                .and_then(|v| v.number_value(scope))
                .filter(|n| n.is_finite() && *n > 0.0)
                .map(|off| (t0 + off).clamp(fetch_start, end_t))
                .or_else(|| {
                    parsed
                        .and_then(|p| get_prop(scope, p, "firstInterimResponseStart"))
                        .and_then(|v| v.number_value(scope))
                        .filter(|n| n.is_finite() && *n > 0.0)
                        .map(|n| n.clamp(fetch_start, end_t))
                })
                .unwrap_or(0.0);
            let final_hdr_floor = if first_interim > 0.0 {
                first_interim
            } else {
                fetch_start
            };
            let final_hdr = parsed
                .and_then(|p| get_prop(scope, p, "finalResponseHeadersStartMs"))
                .and_then(|v| v.number_value(scope))
                .filter(|n| n.is_finite() && *n >= 0.0)
                .map(|off| (t0 + off).clamp(final_hdr_floor, end_t))
                .or_else(|| {
                    parsed
                        .and_then(|p| get_prop(scope, p, "responseStartMs"))
                        .and_then(|v| v.number_value(scope))
                        .filter(|n| n.is_finite() && *n > 0.0)
                        .map(|off| (t0 + off).clamp(final_hdr_floor, end_t))
                })
                .or_else(|| {
                    parsed
                        .and_then(|p| get_prop(scope, p, "responseStart"))
                        .and_then(|v| v.number_value(scope))
                        .filter(|n| n.is_finite() && *n >= final_hdr_floor)
                        .map(|n| n.min(end_t))
                })
                .unwrap_or(final_hdr_floor);
            let resp_start = if first_interim > 0.0 {
                first_interim
            } else {
                final_hdr
            };
            set_prop_f64(scope, o, "responseStart", resp_start);
            set_prop_f64(scope, o, "finalResponseHeadersStart", final_hdr);
            set_prop_f64(scope, o, "firstInterimResponseStart", first_interim);

            let xfer = compute_transfer_size(
                true,
                from_cache,
                revalidated_304,
                &scheme,
                raw_status,
                exposed_encoded,
            );
            set_prop_f64(scope, o, "transferSize", xfer as f64);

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
            set_prop_str(scope, o, "nextHopProtocol", &proto);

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
            set_prop_str(scope, o, "deliveryType", &delivery);

            let st_hdr = parsed
                .and_then(|p| get_prop(scope, p, "serverTiming"))
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .or_else(|| headers.and_then(|h| get_header_ci(scope, h, "server-timing")))
                .unwrap_or_default();
            let st_arr = server_timing_to_v8(scope, &st_hdr);
            set_prop(scope, o, "serverTiming", st_arr.into());
        }

        if let Some(op) = opts
            && let Some(names) = op.get_own_property_names(scope, v8::GetPropertyNamesArgs::default()) {
                for i in 0..names.length() {
                    if let Some(k) = names.get_index(scope, i)
                        && let Some(v) = op.get(scope, k) {
                            o.set(scope, k, v);
                        }
                }
            }
        let _ = call_method(scope, perf, "_recordResource", &[o.into()]);
    }
);

/// Convert a typed Rust [`crate::document::ResourceTimingRecord`] record into a
/// `PerformanceResourceTiming` internal `rec` object with full TAO, sizes,
/// content-type/encoding, protocol, deliveryType, redirect, and Server-Timing fields.
pub(crate) fn build_rust_resource_rec<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    r: &crate::document::ResourceTimingRecord,
    to: f64,
) -> Local<'s, v8::Object> {
    let rec = v8::Object::new(scope);
    let name = &r.name;
    set_prop_str(scope, rec, "name", name);

    let start_epoch = if r.start_epoch_ms.is_finite() {
        r.start_epoch_ms
    } else {
        0.0
    };
    let start_t = (start_epoch - to).max(0.0);
    let dur_n = if r.duration_ms.is_finite() {
        r.duration_ms.max(0.0)
    } else {
        0.0
    };
    let end_t = start_t + dur_n;
    let st_v = v8::Number::new(scope, start_t);
    let dv = v8::Number::new(scope, dur_n);
    let ev = v8::Number::new(scope, end_t);
    set_prop(scope, rec, "startTime", st_v.into());
    set_prop(scope, rec, "duration", dv.into());
    set_prop(scope, rec, "responseEnd", ev.into());

    let init = if r.initiator.is_empty() {
        "other"
    } else {
        r.initiator
    };
    set_prop_str(scope, rec, "initiatorType", init);

    let global = scope.get_current_context().global(scope);
    let init_url_s = if init == "css" {
        super::initiator_url::find_css_initiator_href(scope, global, name)
    } else {
        None
    }
    .unwrap_or_else(|| {
        let (_, page_href) = page_origin_and_href(scope, global);
        if !page_href.is_empty() && page_href != "about:blank" {
            page_href
        } else {
            String::new()
        }
    });
    set_prop_str(scope, rec, "initiatorUrl", &init_url_s);
    set_prop_bool(scope, rec, "renderBlocking", r.render_blocking);

    let is_opaque = r.is_opaque_no_cors;
    let from_cache = r.from_cache;
    let raw_status = i32::from(r.status);
    let exposed_status = if is_opaque { 0 } else { raw_status };
    set_prop_i32(scope, rec, "responseStatus", exposed_status);

    let scheme = name
        .split_once(':')
        .map(|(s, _)| s.to_ascii_lowercase())
        .unwrap_or_default();
    let tao_passed = if raw_status == 0 && !matches!(scheme.as_str(), "data" | "blob") {
        false
    } else {
        r.tao_passed
    };
    let z = v8::Number::new(scope, 0.0);
    let emp = v8_str(scope, "");

    let decoded = if is_opaque { 0 } else { r.body_size };
    let encoded = if is_opaque {
        0
    } else {
        r.encoded_body_size.unwrap_or(decoded)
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

        let rstart_epoch = if r.redirect_start_ms.is_finite() && r.redirect_start_ms > 0.0 {
            r.redirect_start_ms
        } else {
            0.0
        };
        let rend_epoch = if r.redirect_end_ms.is_finite() && r.redirect_end_ms > 0.0 {
            r.redirect_end_ms
        } else {
            0.0
        };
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
        set_prop_f64(scope, rec, "secureConnectionStart", sec);
        set_prop(scope, rec, "requestStart", fs_v.into());
        set_prop(scope, rec, "responseStart", fs_v.into());
        set_prop(scope, rec, "finalResponseHeadersStart", fs_v.into());
        set_prop(scope, rec, "firstInterimResponseStart", z.into());

        let proto = if !r.next_hop_protocol.is_empty() {
            r.next_hop_protocol.as_str()
        } else if matches!(scheme.as_str(), "http" | "https") && raw_status > 0 {
            "http/1.1"
        } else {
            ""
        };
        set_prop_str(scope, rec, "nextHopProtocol", proto);

        let ct = if is_opaque {
            String::new()
        } else {
            minimize_content_type(&r.content_type)
        };
        set_prop_str(scope, rec, "contentType", &ct);

        let ce = if is_opaque {
            String::new()
        } else {
            normalize_content_encoding(&r.content_encoding)
        };
        set_prop_str(scope, rec, "contentEncoding", &ce);

        let deliv = if from_cache { "cache" } else { "" };
        set_prop_str(scope, rec, "deliveryType", deliv);

        let st_arr = server_timing_to_v8(scope, &r.server_timing);
        set_prop(scope, rec, "serverTiming", st_arr.into());
    }
    rec
}

/// Drain asynchronous Rust-side `ResourceTimingRecord`s (ES module dependency
/// fetches, completed `<link rel="modulepreload">` hints) into the top-level
/// `performance` timeline and emit them to live `PerformanceObserver`s.
pub fn flush_pending_async_rt(scope: &mut v8::PinScope<'_, '_>) -> usize {
    let recs = crate::document::take_pending_async_rt(scope);
    if recs.is_empty() {
        return 0;
    }
    let global = scope.get_current_context().global(scope);
    let Some(perf) = prop_obj(scope, global, "performance") else {
        return 0;
    };
    let to = crate::webidl::core::v8_util::prop_f64(scope, perf, "timeOrigin")
        .filter(|n| !n.is_nan())
        .unwrap_or(0.0);
    let count = recs.len();
    for r in &recs {
        let rec = build_rust_resource_rec(scope, r, to);
        v8::tc_scope!(let tc, scope);
        let _ = call_method(tc, perf, "_recordResource", &[rec.into()]);
        crate::webidl::core::v8_util::tc_reset_safe!(tc);
    }
    count
}

/// Install private `diting#g:recordFetchTimingEx` and upgrade
/// `globalThis.__recordFetchTiming` to delegate directly to it.
pub(crate) fn install_perf_rt(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let Some(f_ex) = make_native_fn(
        scope,
        cb_record_fetch_timing_ex,
        "recordFetchTimingEx",
        5,
        None,
    ) else {
        return;
    };
    crate::webidl::core::v8_util::priv_set(
        scope,
        global,
        b"diting#g:recordFetchTimingEx",
        f_ex.into(),
    );
    // Install `__recordFetchTiming` directly onto the native timing recorder.
    install_hidden_val(scope, global, "__recordFetchTiming", f_ex.into());
    crate::webidl::dom::domcore_move_before::install_domcore_overrides(scope, global);
    crate::webidl::streams::ws_stream::install_ws_stream(scope, global);
}
