//! Native Rust implementation of `tail_members.js` Part 4:
//! `XSLTProcessor`, Chrome 157 `Iterator.prototype.{join, includes}`,
//! `CSSPseudoElement` + `Element.prototype.pseudo`, and the unified
//! `install_tail_members` entry point.

use super::tail_canvas_range::install_tail_canvas_range;
use super::tail_chrome157::install_tail_chrome157;
use super::tail_dom_canvas::{
    as_obj, check_brand, def_m_i32, ensure_to_string_tag, get_fn, get_obj, install_tail_dom_canvas,
    obj_create_proto, proto_of, require_args, seat_ctor_last, seat_proto_str,
};
use super::tail_media_css::install_tail_media_css;
use super::tail_transports::{def_priv_ro, install_tail_transports};
use super::tail_xr_events::install_tail_xr_events;
use crate::webidl::core::convert::{illegal_invocation as illegal, throw_type_error as fail};
use crate::webidl::core::v8_util::{
    priv_get, priv_get_obj, priv_set, prop_bool, set_prop_bool, set_prop_i32, webidl_cb,
};
use crate::webidl::core::value_families::is_instance_of_global;
use crate::webidl::fetch::blob_form::{call_method, get_prop, set_prop, v8_str};
use v8::Local;

const PRIV_XSLT: &[u8] = b"diting#xslt";
const PRIV_PSEUDO_SLOTS_STR: &str = "diting#pseudo_slots";
const PRIV_PSEUDO_CACHE: &[u8] = b"diting#pseudo_cache";

crate::webidl::core::v8_util::ext_refs!(=>
    cb_xslt_op, cb_iter_op, cb_elem_pseudo,
);

// ---------------------------------------------------------------------------
// 1. XSLTProcessor
// ---------------------------------------------------------------------------

fn xslt_use<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<v8::Object>,
    this: Local<v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    if !check_brand(scope, global, this.into(), "XSLTProcessor") {
        return None;
    }
    if let Some(o) = priv_get_obj(scope, this, PRIV_XSLT) {
        return Some(o);
    }
    let rec = v8::Object::new(scope);
    let (nv, params) = (v8::null(scope), v8::Map::new(scope));
    set_prop(scope, rec, "sheet", nv.into());
    set_prop(scope, rec, "params", params.into());
    set_prop_bool(scope, rec, "cspBlocked", false);
    priv_set(scope, this, PRIV_XSLT, rec.into());
    Some(rec)
}

/// Extract `href` values from `<?xml-stylesheet type="text/xsl" href="..."?>`
/// processing instructions in XML documents for XSLT CSP enforcement.
pub(crate) fn extract_xml_xslt_hrefs(body: &str) -> Vec<String> {
    if !body.contains("<?xml-stylesheet") {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut rest = body;
    while let Some(idx) = rest.find("<?xml-stylesheet") {
        let after = &rest[idx + "<?xml-stylesheet".len()..];
        let Some(end) = after.find("?>") else {
            break;
        };
        if after
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_whitespace)
        {
            let pi = &after[..end];
            let pb = pi.as_bytes();
            let mut k = 0usize;
            let mut pi_type = String::new();
            let mut pi_href = String::new();
            while k < pb.len() {
                while k < pb.len() && pb[k].is_ascii_whitespace() {
                    k += 1;
                }
                let ns = k;
                while k < pb.len() && !pb[k].is_ascii_whitespace() && pb[k] != b'=' {
                    k += 1;
                }
                let name = &pi[ns..k];
                while k < pb.len() && pb[k].is_ascii_whitespace() {
                    k += 1;
                }
                if k >= pb.len() || pb[k] != b'=' {
                    continue;
                }
                k += 1;
                while k < pb.len() && pb[k].is_ascii_whitespace() {
                    k += 1;
                }
                if k >= pb.len() || (pb[k] != b'"' && pb[k] != b'\'') {
                    continue;
                }
                let q = pb[k];
                k += 1;
                let vs = k;
                while k < pb.len() && pb[k] != q {
                    k += 1;
                }
                let val = &pi[vs..k];
                if k < pb.len() {
                    k += 1;
                }
                if name == "type" {
                    pi_type = val.trim().to_ascii_lowercase();
                } else if name == "href" {
                    pi_href = val.trim().to_string();
                }
            }
            if !pi_href.is_empty()
                && matches!(
                    pi_type.as_str(),
                    "text/xsl" | "application/xslt+xml" | "text/xslt" | "application/xml"
                )
            {
                out.push(pi_href);
            }
        }
        rest = &after[end + 2..];
    }
    out
}

/// Extract quoted URL literals from XPath `document('...')` / `document("...")` calls.
pub(crate) fn extract_xpath_document_urls(expr: &str, out: &mut Vec<String>) {
    let bytes = expr.as_bytes();
    let needle = b"document";
    let mut i = 0usize;
    while i + needle.len() < bytes.len() {
        if bytes[i..].starts_with(needle) {
            let prev_ok = i == 0
                || !(bytes[i - 1].is_ascii_alphanumeric()
                    || bytes[i - 1] == b'_'
                    || bytes[i - 1] == b'-');
            if prev_ok {
                let mut j = i + needle.len();
                while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                if j < bytes.len() && bytes[j] == b'(' {
                    j += 1;
                    while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                        j += 1;
                    }
                    if j < bytes.len() && (bytes[j] == b'\'' || bytes[j] == b'"') {
                        let q = bytes[j];
                        j += 1;
                        let start = j;
                        while j < bytes.len() && bytes[j] != q {
                            j += 1;
                        }
                        if j < bytes.len() && bytes[j] == q {
                            let u = expr[start..j].trim();
                            if !u.is_empty() {
                                out.push(u.to_string());
                            }
                            i = j + 1;
                            continue;
                        }
                    }
                }
            }
        }
        i += 1;
    }
}

/// Scan raw XSL stylesheet markup for `<xsl:include href=...>` / `<xsl:import href=...>`
/// URLs and XPath `document('...')` URLs for CSP enforcement.
pub(crate) fn extract_xslt_external_refs(xml: &str) -> (Vec<String>, Vec<String>) {
    let mut includes = Vec::new();
    let mut doc_urls = Vec::new();
    let bytes = xml.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        if bytes[i..].starts_with(b"<!--") {
            if let Some(end) = xml[i + 4..].find("-->") {
                i = i + 4 + end + 3;
                continue;
            }
            break;
        }
        let mut j = i + 1;
        if j >= bytes.len() || matches!(bytes[j], b'/' | b'!' | b'?') {
            i += 1;
            continue;
        }
        let name_start = j;
        while j < bytes.len() && !bytes[j].is_ascii_whitespace() && !matches!(bytes[j], b'>' | b'/')
        {
            j += 1;
        }
        let tag_name = &xml[name_start..j];
        let local = tag_name.rsplit_once(':').map_or(tag_name, |(_, t)| t);
        let is_inc = local == "include" || local == "import";
        let mut quote: u8 = 0;
        let tag_attr_start = j;
        while j < bytes.len() {
            let b = bytes[j];
            if quote != 0 {
                if b == quote {
                    quote = 0;
                }
            } else if b == b'\'' || b == b'"' {
                quote = b;
            } else if b == b'>' {
                break;
            }
            j += 1;
        }
        let attrs = &xml[tag_attr_start..j.min(bytes.len())];
        let ab = attrs.as_bytes();
        let mut k = 0usize;
        while k < ab.len() {
            while k < ab.len() && (ab[k].is_ascii_whitespace() || ab[k] == b'/') {
                k += 1;
            }
            let a_start = k;
            while k < ab.len()
                && !ab[k].is_ascii_whitespace()
                && !matches!(ab[k], b'=' | b'/' | b'>')
            {
                k += 1;
            }
            let aname = &attrs[a_start..k];
            while k < ab.len() && ab[k].is_ascii_whitespace() {
                k += 1;
            }
            if k >= ab.len() || ab[k] != b'=' {
                continue;
            }
            k += 1;
            while k < ab.len() && ab[k].is_ascii_whitespace() {
                k += 1;
            }
            if k >= ab.len() || (ab[k] != b'"' && ab[k] != b'\'') {
                continue;
            }
            let q = ab[k];
            k += 1;
            let v_start = k;
            while k < ab.len() && ab[k] != q {
                k += 1;
            }
            let aval = &attrs[v_start..k];
            if k < ab.len() {
                k += 1;
            }
            if is_inc && aname == "href" && !aval.trim().is_empty() {
                includes.push(aval.trim().to_string());
            } else if matches!(aname, "select" | "test") && aval.contains("document") {
                extract_xpath_document_urls(aval, &mut doc_urls);
            }
        }
        i = j.saturating_add(1);
    }
    (includes, doc_urls)
}

fn collect_dom_xslt_refs<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    node: Local<'s, v8::Object>,
    ancestors: &mut Vec<Local<'s, v8::Object>>,
    visited: &mut usize,
    includes: &mut Vec<String>,
    doc_urls: &mut Vec<String>,
) {
    if *visited >= 1024
        || ancestors.len() >= 64
        || ancestors.iter().any(|a| a.strict_equals(node.into()))
    {
        return;
    }
    *visited += 1;
    ancestors.push(node);
    let nt = node_type_num(scope, node);
    if nt == 1 {
        let ln = node_local_name(scope, node);
        if ln == "include" || ln == "import" {
            v8::tc_scope!(let tc, scope);
            let hk = v8_str(tc, "href");
            if let Some(href) = call_method(tc, node, "getAttribute", &[hk.into()])
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(tc))
                .filter(|s| !s.trim().is_empty())
            {
                includes.push(href.trim().to_string());
            }
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
            }
        }
        for attr in ["select", "test"] {
            v8::tc_scope!(let tc, scope);
            let ak = v8_str(tc, attr);
            if let Some(val) = call_method(tc, node, "getAttribute", &[ak.into()])
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(tc))
                .filter(|s| s.contains("document"))
            {
                extract_xpath_document_urls(&val, doc_urls);
            }
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
            }
        }
    }
    if let Some(kids) = nodes_of(scope, node) {
        let len = get_prop(scope, kids, "length")
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0)
            .min(1024);
        for i in 0..len {
            if let Some(c) = kids.get_index(scope, i).and_then(as_obj) {
                collect_dom_xslt_refs(scope, c, ancestors, visited, includes, doc_urls);
            }
        }
    }
    ancestors.pop();
}

fn check_xslt_sheet_csp<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    sheet: Local<'s, v8::Object>,
) -> bool {
    let entered_global = scope.get_entered_or_microtask_context().global(scope);
    let entered_win =
        crate::webidl::iframe::iframe_context::win_for_child_global(scope, entered_global);
    let caller_win = crate::webidl::iframe::iframe_win_native::current_realm_win(scope, global)
        .or(entered_win)
        .or_else(|| crate::webidl::iframe::iframe_nav::active_incumbent_window(scope, global))
        .filter(|w| !w.strict_equals(global.into()));
    let iframe_doc = caller_win.and_then(|cw| {
        get_prop(scope, cw, "document")
            .or_else(|| get_prop(scope, cw, "_iframeDoc"))
            .and_then(as_obj)
    });
    if iframe_doc.is_none()
        && let Some(ops) = crate::webidl::core::v8_util::ops_obj(scope, global)
        && !crate::webidl::security::csp_report::doc_has_csp_fast(scope, ops)
    {
        return true;
    }

    let mut ancestors = Vec::new();
    let mut visited = 0usize;
    let mut includes = Vec::new();
    let mut doc_urls = Vec::new();
    let root = if node_type_num(scope, sheet) == 9 {
        get_obj(scope, sheet, "documentElement").unwrap_or(sheet)
    } else {
        sheet
    };
    collect_dom_xslt_refs(
        scope,
        root,
        &mut ancestors,
        &mut visited,
        &mut includes,
        &mut doc_urls,
    );
    if includes.is_empty() && doc_urls.is_empty() {
        return true;
    }
    let base = if let Some(id) = iframe_doc {
        crate::webidl::iframe::iframe_scripts::iframe_doc_base_url(scope, global, id)
    } else {
        get_obj(scope, global, "document")
            .and_then(|d| get_prop(scope, d, "baseURI"))
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .filter(|s| !s.is_empty() && s != "about:blank")
            .or_else(|| {
                get_obj(scope, global, "location")
                    .and_then(|l| get_prop(scope, l, "href"))
                    .filter(|v| v.is_string())
                    .map(|v| v.to_rust_string_lossy(scope))
            })
            .unwrap_or_default()
    };
    let resolve = |raw: &str| {
        url::Url::parse(raw)
            .ok()
            .or_else(|| url::Url::parse(&base).ok().and_then(|b| b.join(raw).ok()))
            .map(|u| u.to_string())
            .unwrap_or_else(|| raw.to_string())
    };
    let mut allowed = true;
    for (kind, urls) in [("script", includes), ("connect", doc_urls)] {
        for raw in urls {
            let target = resolve(&raw);
            let ok = if let Some(id) = iframe_doc {
                crate::webidl::security::csp_report::check_iframe_subresource_csp(
                    scope, global, id, None, kind, &target,
                )
            } else {
                crate::webidl::security::csp_report::check_element_csp(
                    scope, global, kind, &target, "",
                )
            };
            if !ok {
                allowed = false;
            }
        }
    }
    allowed
}

fn xslt_params<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    rec: Local<v8::Object>,
) -> Option<Local<'s, v8::Map>> {
    get_prop(scope, rec, "params").and_then(|v| Local::<v8::Map>::try_from(v).ok())
}

fn node_type_num(scope: &mut v8::PinScope<'_, '_>, o: Local<v8::Object>) -> i32 {
    get_prop(scope, o, "nodeType")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0)
}

fn check_dom_node(scope: &mut v8::PinScope<'_, '_>, v: Local<v8::Value>, method: &str) -> bool {
    if as_obj(v).is_some_and(|o| matches!(node_type_num(scope, o), 1..=11)) {
        return true;
    }
    fail(
        scope,
        &format!(
            "Failed to execute '{method}' on 'XSLTProcessor': parameter 1 is not of type 'Node'."
        ),
    );
    false
}

fn node_local_name(scope: &mut v8::PinScope<'_, '_>, o: Local<v8::Object>) -> String {
    if let Some(s) = get_prop(scope, o, "localName")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .filter(|s| !s.is_empty())
    {
        return s;
    }
    let raw = get_prop(scope, o, "nodeName")
        .filter(|v| !v.is_null_or_undefined())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    raw.rsplit_once(':')
        .map_or(raw.as_str(), |(_, tail)| tail)
        .to_string()
}

fn nodes_of<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    node: Local<v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    if let Some(cn) = get_obj(scope, node, "content").and_then(|c| get_obj(scope, c, "childNodes"))
        && get_prop(scope, cn, "length")
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0)
            > 0
    {
        return Some(cn);
    }
    get_obj(scope, node, "childNodes")
}

fn xslt_select(
    scope: &mut v8::PinScope<'_, '_>,
    src: Option<Local<v8::Object>>,
    sel: &str,
) -> String {
    let Some(s) = src.filter(|_| !sel.is_empty()) else {
        return String::new();
    };
    let target = if node_local_name(scope, s) == sel {
        Some(s)
    } else {
        v8::String::new(scope, sel)
            .and_then(|ss| call_method(scope, s, "getElementsByTagName", &[ss.into()]))
            .and_then(as_obj)
            .and_then(|list| list.get_index(scope, 0))
            .and_then(as_obj)
    };
    target
        .and_then(|o| get_prop(scope, o, "textContent"))
        .filter(|v| !v.is_null_or_undefined())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default()
}

#[allow(clippy::too_many_arguments)]
fn xslt_fill<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    doc: Local<'s, v8::Object>,
    ce_fn: Local<'s, v8::Function>,
    ct_fn: Local<'s, v8::Function>,
    src: Option<Local<'s, v8::Object>>,
    parent: Local<'s, v8::Object>,
    node: Local<'s, v8::Object>,
    ancestors: &mut Vec<Local<'s, v8::Object>>,
) {
    if ancestors.len() >= 64 || ancestors.iter().any(|a| a.strict_equals(node.into())) {
        return;
    }
    ancestors.push(node);
    let (Some(kids), Some(append_fn)) =
        (nodes_of(scope, node), get_fn(scope, parent, "appendChild"))
    else {
        ancestors.pop();
        return;
    };
    let len = get_prop(scope, kids, "length")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0)
        .min(65536);
    for i in 0..len {
        let Some(c) = kids.get_index(scope, i).and_then(as_obj) else {
            continue;
        };
        match node_type_num(scope, c) {
            3 => {
                if let Some(dv) = get_prop(scope, c, "data")
                    && !dv.to_rust_string_lossy(scope).trim().is_empty()
                    && let Some(tn) = ct_fn.call(scope, doc.into(), &[dv])
                {
                    let _ = append_fn.call(scope, parent.into(), &[tn]);
                }
            }
            1 => {
                let ln = node_local_name(scope, c);
                if ln == "value-of" {
                    let sk = v8_str(scope, "select");
                    let sel = call_method(scope, c, "getAttribute", &[sk.into()])
                        .filter(|v| !v.is_null_or_undefined())
                        .map(|v| v.to_rust_string_lossy(scope))
                        .unwrap_or_default();
                    let text = xslt_select(scope, src, &sel);
                    let Some(ts) = v8::String::new(scope, &text) else {
                        ancestors.pop();
                        return;
                    };
                    if let Some(tn) = ct_fn.call(scope, doc.into(), &[ts.into()]) {
                        let _ = append_fn.call(scope, parent.into(), &[tn]);
                    }
                } else {
                    let Some(lns) = v8::String::new(scope, &ln) else {
                        ancestors.pop();
                        return;
                    };
                    if let Some(elem) = ce_fn
                        .call(scope, doc.into(), &[lns.into()])
                        .and_then(as_obj)
                    {
                        xslt_fill(scope, doc, ce_fn, ct_fn, src, elem, c, ancestors);
                        let _ = append_fn.call(scope, parent.into(), &[elem.into()]);
                    }
                }
            }
            _ => {}
        }
    }
    ancestors.pop();
}

fn xslt_produce<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    sheet: Local<'s, v8::Object>,
    source: Local<'s, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let root = if node_type_num(scope, sheet) == 9 {
        get_obj(scope, sheet, "documentElement")?
    } else {
        sheet
    };
    if node_local_name(scope, root) != "stylesheet" {
        return None;
    }
    let root_kids = nodes_of(scope, root)?;
    let rlen = get_prop(scope, root_kids, "length")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let mut tmpl = None;
    for i in 0..rlen {
        if let Some(c) = root_kids.get_index(scope, i).and_then(as_obj)
            && node_type_num(scope, c) == 1
            && node_local_name(scope, c) == "template"
        {
            tmpl = Some(c);
            break;
        }
    }
    let tmpl = tmpl?;
    let src = if node_type_num(scope, source) == 9 {
        get_obj(scope, source, "documentElement")
    } else {
        Some(source)
    };
    let tmpl_kids = nodes_of(scope, tmpl)?;
    let tlen = get_prop(scope, tmpl_kids, "length")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let mut elems = Vec::new();
    for i in 0..tlen {
        if let Some(c) = tmpl_kids.get_index(scope, i).and_then(as_obj)
            && node_type_num(scope, c) == 1
        {
            elems.push(c);
        }
    }
    if elems.len() != 1 {
        return None;
    }
    let doc = get_obj(scope, global, "document")?;
    let (ce_fn, ct_fn) = (
        get_fn(scope, doc, "createElement")?,
        get_fn(scope, doc, "createTextNode")?,
    );
    let root_ln = node_local_name(scope, elems[0]);
    let lns = v8::String::new(scope, &root_ln)?;
    let out_el = ce_fn
        .call(scope, doc.into(), &[lns.into()])
        .and_then(as_obj)?;
    let mut ancestors = Vec::new();
    xslt_fill(
        scope,
        doc,
        ce_fn,
        ct_fn,
        src,
        out_el,
        elems[0],
        &mut ancestors,
    );
    let doc_out = v8::Object::new(scope);
    set_prop_i32(scope, doc_out, "nodeType", 9);
    set_prop(scope, doc_out, "documentElement", out_el.into());
    Some(doc_out)
}

fn param_key<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ns: Local<v8::Value>,
    name: Local<v8::Value>,
) -> Option<Local<'s, v8::String>> {
    let ns_s = if ns.is_null_or_undefined() {
        String::new()
    } else {
        ns.to_string(scope)?.to_rust_string_lossy(scope)
    };
    let nm_s = name.to_string(scope)?.to_rust_string_lossy(scope);
    v8::String::new(scope, &format!("{ns_s}\0{nm_s}"))
}

// Data = op:
// 0=importStylesheet, 1=transformToDocument, 2=transformToFragment,
// 3=setParameter, 4=getParameter, 5=removeParameter, 6=clearParameters, 7=reset
webidl_cb!(fn cb_xslt_op(scope, global, args, mut rv) -> Option<()> {
    let op = args.data().int32_value(scope).unwrap_or(-1);
    let rec = xslt_use(scope, global, args.this())?;
    match op {
        0 => {
            if require_args(scope, &args, 1, "importStylesheet", "XSLTProcessor")
                && check_dom_node(scope, args.get(0), "importStylesheet")
            {
                let sheet_val = args.get(0);
                set_prop(scope, rec, "sheet", sheet_val);
                let allowed = as_obj(sheet_val)
                    .is_none_or(|sh| check_xslt_sheet_csp(scope, global, sh));
                set_prop_bool(scope, rec, "cspBlocked", !allowed);
            }
        }
        1 => {
            if !require_args(scope, &args, 1, "transformToDocument", "XSLTProcessor")
                || !check_dom_node(scope, args.get(0), "transformToDocument")
            {
                return None;
            }
            if prop_bool(scope, rec, "cspBlocked") {
                rv.set_null();
                return None;
            }
            let out = get_obj(scope, rec, "sheet")
                .zip(as_obj(args.get(0)))
                .and_then(|(sheet, src)| xslt_produce(scope, global, sheet, src));
            rv.set(out.map_or_else(|| v8::null(scope).into(), Into::into));
        }
        2 => {
            if !require_args(scope, &args, 2, "transformToFragment", "XSLTProcessor")
                || !check_dom_node(scope, args.get(0), "transformToFragment")
            {
                return None;
            }
            let Some(owner) = as_obj(args.get(1)).filter(|&o| node_type_num(scope, o) == 9) else {
                fail(
                    scope,
                    "Failed to execute 'transformToFragment' on 'XSLTProcessor': parameter 2 is not of type 'Document'.",
                );
                return None;
            };
            if prop_bool(scope, rec, "cspBlocked") {
                rv.set_null();
                return None;
            }
            let de = get_obj(scope, rec, "sheet")
                .zip(as_obj(args.get(0)))
                .and_then(|(sheet, src)| xslt_produce(scope, global, sheet, src))
                .and_then(|made| get_obj(scope, made, "documentElement"));
            let (Some(de), Some(cf)) = (de, get_fn(scope, owner, "createDocumentFragment")) else {
                rv.set_null();
                return None;
            };
            let frag = cf.call(scope, owner.into(), &[]).and_then(as_obj)?;
            let tv = v8::Boolean::new(scope, true);
            if let Some(cloned) = call_method(scope, de, "cloneNode", &[tv.into()]) {
                let _ = call_method(scope, frag, "appendChild", &[cloned]);
            }
            rv.set(frag.into());
        }
        3 => {
            if require_args(scope, &args, 3, "setParameter", "XSLTProcessor")
                && let (Some(k), Some(m)) = (
                    param_key(scope, args.get(0), args.get(1)),
                    xslt_params(scope, rec),
                ) {
                    let _ = m.set(scope, k.into(), args.get(2));
                }
        }
        4 => {
            if !require_args(scope, &args, 2, "getParameter", "XSLTProcessor") {
                return None;
            }
            let k = param_key(scope, args.get(0), args.get(1))?;
            let val = xslt_params(scope, rec)
                .and_then(|m| m.get(scope, k.into()))
                .filter(|v| !v.is_undefined())
                .unwrap_or_else(|| v8::null(scope).into());
            rv.set(val);
        }
        5 => {
            if require_args(scope, &args, 2, "removeParameter", "XSLTProcessor")
                && let (Some(k), Some(m)) = (
                    param_key(scope, args.get(0), args.get(1)),
                    xslt_params(scope, rec),
                ) {
                    let _ = m.delete(scope, k.into());
                }
        }
        6 | 7 => {
            if op == 7 {
                let nv = v8::null(scope);
                set_prop(scope, rec, "sheet", nv.into());
                set_prop_bool(scope, rec, "cspBlocked", false);
            }
            if let Some(m) = xslt_params(scope, rec) {
                m.clear();
            }
        }
        _ => {}
    }
});

// ---------------------------------------------------------------------------
// 2. Chrome 157 Iterator.prototype.{join, includes}
// ---------------------------------------------------------------------------

fn iter_close_suppress(scope: &mut v8::PinScope<'_, '_>, iter: Local<'_, v8::Value>) {
    if let Some(obj) = as_obj(iter) {
        v8::tc_scope!(let tc, scope);
        let _ = call_method(tc, obj, "return", &[]);
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
        }
    }
}

fn iter_next_step<'s>(
    sub: &mut v8::PinScope<'s, '_>,
    this: Local<'_, v8::Object>,
    nk: Local<'_, v8::String>,
    dk: Local<'_, v8::String>,
    vk: Local<'_, v8::String>,
) -> Option<Option<Local<'s, v8::Value>>> {
    let next_val = this.get(sub, nk.into())?;
    let Ok(next_fn) = Local::<v8::Function>::try_from(next_val) else {
        fail(sub, "this.next is not a function");
        return None;
    };
    let step_val = next_fn.call(sub, this.into(), &[])?;
    let Some(step) = as_obj(step_val) else {
        fail(sub, "Iterator result is not an object");
        return None;
    };
    if step.get(sub, dk.into())?.boolean_value(sub) {
        return Some(None);
    }
    Some(Some(step.get(sub, vk.into())?))
}

// Data: 0=Iterator.prototype.join, 1=Iterator.prototype.includes
webidl_cb!(fn cb_iter_op(scope, args, mut rv) {
    let this = args.this();
    let (nk, dk, vk) = (
        v8_str(scope, "next"),
        v8_str(scope, "done"),
        v8_str(scope, "value"),
    );
    if args.data().int32_value(scope).unwrap_or(0) != 0 {
        let target = args.get(0);
        let mut steps = 0usize;
        loop {
            if (steps & 0x3ff) == 0 && scope.is_execution_terminating() {
                return;
            }
            steps += 1;
            v8::scope!(let sub, scope);
            match iter_next_step(sub, this, nk, dk, vk) {
                None => return,
                Some(None) => break,
                Some(Some(val)) if val.same_value_zero(target) => {
                    rv.set_bool(true);
                    return;
                }
                Some(Some(_)) => {}
            }
        }
        rv.set_bool(false);
        return;
    }
    if !this.is_object() && !this.is_function() {
        fail(scope, "Iterator.prototype.join called on non-object");
        return;
    }
    let sep = if args.length() > 0 && !args.get(0).is_undefined() {
        let Some(s) = args.get(0).to_string(scope) else {
            iter_close_suppress(scope, this.into());
            return;
        };
        s.to_rust_string_lossy(scope)
    } else {
        ",".to_string()
    };
    const MAX_JOIN_BYTES: usize = 64 * 1024 * 1024;
    let (mut out, mut utf16_len, sep_u16, mut first, mut steps) = (
        String::new(),
        0usize,
        sep.encode_utf16().count(),
        true,
        0usize,
    );
    loop {
        if (steps & 0x3ff) == 0 && scope.is_execution_terminating() {
            return;
        }
        steps += 1;
        v8::scope!(let sub, scope);
        let val = match iter_next_step(sub, this, nk, dk, vk) {
            None => return,
            Some(None) => break,
            Some(Some(v)) => v,
        };
        let piece = if !val.is_null_or_undefined() {
            let v_res = {
                v8::tc_scope!(let tc, sub);
                match val.to_string(tc) {
                    Some(vs) => Ok(vs),
                    None => {
                        if tc.has_terminated() {
                            return;
                        }
                        let ex = tc.exception();
                        tc.reset();
                        Err(ex)
                    }
                }
            };
            let vs = match v_res {
                Ok(vs) => vs,
                Err(ex) => {
                    iter_close_suppress(sub, this.into());
                    if let Some(e) = ex {
                        sub.throw_exception(e);
                    }
                    return;
                }
            };
            Some((vs.length(), vs.to_rust_string_lossy(sub)))
        } else {
            None
        };
        let add_u16 = (if first { 0 } else { sep_u16 }) + piece.as_ref().map_or(0, |(n, _)| *n);
        let add_bytes =
            (if first { 0 } else { sep.len() }) + piece.as_ref().map_or(0, |(_, s)| s.len());
        if utf16_len.saturating_add(add_u16) > v8::String::MAX_LENGTH
            || out.len().saturating_add(add_bytes) > MAX_JOIN_BYTES
        {
            iter_close_suppress(sub, this.into());
            let msg = v8_str(sub, "Invalid string length");
            let err = v8::Exception::range_error(sub, msg);
            sub.throw_exception(err);
            return;
        }
        if !first {
            out.push_str(&sep);
        }
        first = false;
        if let Some((_, ps)) = piece {
            out.push_str(&ps);
        }
        utf16_len += add_u16;
    }
    if let Some(res) = v8::String::new(scope, &out) {
        rv.set(res.into());
    } else {
        let msg = v8_str(scope, "Invalid string length");
        let err = v8::Exception::range_error(scope, msg);
        scope.throw_exception(err);
    }
});

// ---------------------------------------------------------------------------
// 3. CSSPseudoElement & Element.prototype.pseudo
// ---------------------------------------------------------------------------

webidl_cb!(fn cb_elem_pseudo(scope, global, args, mut rv) -> Option<()> {
    let parent = args.this();
    let on_el = is_instance_of_global(scope, global, parent.into(), "Element");
    let pseudo_rec = priv_get_obj(scope, parent, PRIV_PSEUDO_SLOTS_STR.as_bytes());
    if !on_el && pseudo_rec.is_none() {
        illegal(scope);
        return None;
    }
    if args.length() < 1 {
        let iface = if on_el { "Element" } else { "CSSPseudoElement" };
        fail(
            scope,
            &format!(
                "Failed to execute 'pseudo' on '{iface}': 1 argument required, but only 0 present."
            ),
        );
        return None;
    }
    let ts = args.get(0).to_string(scope)?;
    if !matches!(
        ts.to_rust_string_lossy(scope).as_str(),
        "::before" | "::after" | "::marker" | "::backdrop" | "::view-transition"
    ) {
        rv.set_null();
        return None;
    }
    let map = priv_get(scope, parent, PRIV_PSEUDO_CACHE)
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
        .unwrap_or_else(|| {
            let m = v8::Map::new(scope);
            priv_set(scope, parent, PRIV_PSEUDO_CACHE, m.into());
            m
        });
    if let Some(cached) = map.get(scope, ts.into()).filter(|v| !v.is_undefined()) {
        rv.set(cached);
        return None;
    }
    let obj = proto_of(scope, global, "CSSPseudoElement").and_then(|cp| obj_create_proto(scope, cp))?;
    let element: Local<v8::Value> = if on_el {
        parent.into()
    } else {
        pseudo_rec
            .and_then(|r| get_prop(scope, r, "element"))
            .unwrap_or_else(|| parent.into())
    };
    let rec = v8::Object::new(scope);
    set_prop(scope, rec, "type", ts.into());
    set_prop(scope, rec, "element", element);
    set_prop(scope, rec, "parent", parent.into());
    priv_set(scope, obj, PRIV_PSEUDO_SLOTS_STR.as_bytes(), rec.into());
    let _ = map.set(scope, ts.into(), obj.into());
    rv.set(obj.into());
});

// ---------------------------------------------------------------------------
// Unified entry point replacing `tail_members.js`
// ---------------------------------------------------------------------------

pub fn install_tail_members(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    install_tail_dom_canvas(scope, global);
    install_tail_canvas_range(scope, global);
    install_tail_media_css(scope, global);
    install_tail_transports(scope, global);
    install_tail_chrome157(scope, global);
    install_tail_xr_events(scope, global);

    if let Some(xp) = proto_of(scope, global, "XSLTProcessor") {
        for (op, name, len) in [
            (0, "importStylesheet", 1),
            (1, "transformToDocument", 1),
            (2, "transformToFragment", 2),
            (3, "setParameter", 3),
            (4, "getParameter", 2),
            (5, "removeParameter", 2),
            (6, "clearParameters", 0),
            (7, "reset", 0),
        ] {
            def_m_i32(scope, xp, name, len, cb_xslt_op, op);
        }
        seat_proto_str(
            scope,
            xp,
            "clearParameters getParameter importStylesheet removeParameter reset setParameter transformToDocument transformToFragment constructor",
        );
    }
    if let Some(ip) = proto_of(scope, global, "Iterator") {
        def_m_i32(scope, ip, "join", 1, cb_iter_op, 0);
        def_m_i32(scope, ip, "includes", 1, cb_iter_op, 1);
    }
    if let (Some(cp), Some(ep)) = (
        proto_of(scope, global, "CSSPseudoElement"),
        proto_of(scope, global, "Element"),
    ) {
        for name in ["type", "element", "parent"] {
            def_priv_ro(scope, cp, name, PRIV_PSEUDO_SLOTS_STR, name, None);
        }
        def_m_i32(scope, cp, "pseudo", 1, cb_elem_pseudo, 0);
        def_m_i32(scope, ep, "pseudo", 1, cb_elem_pseudo, 0);
        crate::webidl::cssom::geometry_utils::install_geometry_utils_on_proto(scope, cp);
        seat_ctor_last(scope, global, cp);
        ensure_to_string_tag(scope, cp, "CSSPseudoElement");
    }
}
