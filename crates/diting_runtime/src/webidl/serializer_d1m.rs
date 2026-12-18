//! Phase D1m-1: Native XML well-formedness gates (`_checkXmlWellFormed`,
//! `_xmlWellFormed`), pure-Rust XML entity decoder & tree builder
//! (`_xmlBuildTree`), and `XMLSerializer`.
//!
//! Replaces: `serializer.js`

use std::collections::HashMap;
use v8::{self, FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::dom_shims_d1c::install_hidden_val;
use super::dom_wrap_sel_d1h::{mk_ctor, mk_fn};
use super::finalize_window::{make_native_fn, RawCb};
use super::tail_dom_canvas::{alloc_patch_slot, read_patch_slot};

pub(super) use super::xml_wellformed::extract_xml_doctype;
use super::xml_wellformed::{
    check_xml_well_formed_rust, parse_xml_doctype, xml_decode_entities, xml_well_formed_rust,
};
pub(crate) fn serializer_d1m_external_refs() -> [RawCb; 5] {
    [
        cb_check_xml_well_formed,
        cb_xml_well_formed,
        cb_xml_build_tree,
        cb_xml_serializer_ctor,
        cb_xml_serialize_to_string,
    ]
}

unsafe extern "C" fn cb_check_xml_well_formed(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let html = args.get(0).to_rust_string_lossy(scope);
    let out = v8::Object::new(scope);
    match check_xml_well_formed_rust(&html) {
        Ok(()) => {
            let tv = v8::Boolean::new(scope, true);
            set_prop(scope, out, "wellFormed", tv.into());
        }
        Err(err) => {
            let fv = v8::Boolean::new(scope, false);
            let ev = v8_str(scope, &err);
            set_prop(scope, out, "wellFormed", fv.into());
            set_prop(scope, out, "error", ev.into());
        }
    }
    rv.set(out.into());
}

unsafe extern "C" fn cb_xml_well_formed(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let src = args.get(0).to_rust_string_lossy(scope);
    rv.set(v8::Boolean::new(scope, xml_well_formed_rust(&src)).into());
}

#[derive(Clone)]
struct NsScope {
    def: Option<String>,
    pfx: HashMap<String, String>,
}

impl NsScope {
    fn ns_for(&self, qname: &str) -> String {
        if let Some((pre, _)) = qname.split_once(':') {
            self.pfx.get(pre).cloned().unwrap_or_default()
        } else {
            self.def.clone().unwrap_or_default()
        }
    }
}

unsafe extern "C" fn cb_xml_build_tree(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let Some(ops) = read_patch_slot(scope, global, slot)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        .and_then(|a| a.get_index(scope, 0))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        rv.set_null();
        return;
    };

    v8::tc_scope!(let tc, scope);
    let s = args.get(0).to_rust_string_lossy(tc);
    let b = s.as_bytes();
    let n = b.len();
    let mut root: Option<Local<v8::Object>> = None;
    let mut stack: Vec<Local<v8::Object>> = Vec::new();
    let mut scopes: Vec<NsScope> = Vec::new();
    let mut entities: HashMap<String, String> = HashMap::new();
    let cache = get_prop(tc, global, "_cache").and_then(|v| Local::<v8::Map>::try_from(v).ok());
    let doc = get_prop(tc, global, "document").and_then(|v| Local::<v8::Object>::try_from(v).ok());

    let mut i = 0usize;
    while i < n {
        if s[i..].starts_with("<!--") {
            let Some(e) = s[i + 4..].find("-->") else {
                rv.set_null();
                return;
            };
            if let Some(&parent) = stack.last() {
                if let Some(d) = doc {
                    let ctext = v8_str(tc, &s[i + 4..i + 4 + e]);
                    if let Some(cn) = call_method(tc, d, "createComment", &[ctext.into()]) {
                        let _ = call_method(tc, parent, "appendChild", &[cn]);
                    }
                }
            }
            i += 4 + e + 3;
            continue;
        }
        if s[i..].starts_with("<![CDATA[") {
            let Some(e) = s[i + 9..].find("]]>") else {
                rv.set_null();
                return;
            };
            let Some(&parent) = stack.last() else {
                rv.set_null();
                return;
            };
            let data = v8_str(tc, &s[i + 9..i + 9 + e]);
            let Some(nid) = call_method(tc, ops, "op_create_text_node", &[data.into()]) else {
                rv.set_null();
                return;
            };
            let Some(cd_ctor) = get_prop(tc, global, "CDATASection")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            else {
                rv.set_null();
                return;
            };
            let mint = get_prop(tc, global, "__diting_ctorMint")
                .unwrap_or_else(|| v8::undefined(tc).into());
            let Some(cdata) = cd_ctor.new_instance(tc, &[mint, nid]) else {
                rv.set_null();
                return;
            };
            if let Some(c) = cache {
                let _ = c.set(tc, nid, cdata.into());
            }
            let cset = get_prop(tc, global, "__diting_cdataNids")
                .and_then(|v| Local::<v8::Set>::try_from(v).ok())
                .unwrap_or_else(|| {
                    let s = v8::Set::new(tc);
                    install_hidden_val(tc, global, "__diting_cdataNids", s.into());
                    s
                });
            let _ = cset.add(tc, nid);
            let _ = call_method(tc, parent, "appendChild", &[cdata.into()]);
            i += 9 + e + 3;
            continue;
        }
        if s[i..].starts_with("<?") {
            let Some(e) = s[i + 2..].find("?>") else {
                rv.set_null();
                return;
            };
            let body = &s[i + 2..i + 2 + e];
            let (target, pi_data) = match body.find([' ', '\t', '\r', '\n']) {
                Some(sp) => (&body[..sp], &body[sp + 1..]),
                None => (body, ""),
            };
            if let (Some(&parent), false) = (stack.last(), target.is_empty()) {
                let dv = v8_str(tc, pi_data);
                if let Some(pid) = call_method(tc, ops, "op_create_text_node", &[dv.into()]) {
                    if let Some(pi_ctor) = super::dom_wrap_sel_d1h::intrinsic_dom_ctor(
                        tc,
                        global,
                        2,
                        "ProcessingInstruction",
                    ) {
                        let mint = get_prop(tc, global, "__diting_ctorMint")
                            .unwrap_or_else(|| v8::undefined(tc).into());
                        let tv = v8_str(tc, target);
                        if let Some(pin) = pi_ctor.new_instance(tc, &[mint, pid, tv.into()]) {
                            if let Some(c) = cache {
                                let _ = c.set(tc, pid, pin.into());
                            }
                            let _ = call_method(tc, parent, "appendChild", &[pin.into()]);
                        }
                    }
                }
            }
            i += 2 + e + 2;
            continue;
        }
        if s[i..].starts_with("<!DOCTYPE") {
            let Some((end, _, _, _, ents)) = parse_xml_doctype(&s, i) else {
                rv.set_null();
                return;
            };
            entities.extend(ents);
            i = end;
            continue;
        }
        if s[i..].starts_with("<!") {
            let Some(e) = s[i + 2..].find('>') else {
                rv.set_null();
                return;
            };
            i += 2 + e + 1;
            continue;
        }
        if s[i..].starts_with("</") {
            let Some(e) = s[i + 2..].find('>') else {
                rv.set_null();
                return;
            };
            if !stack.is_empty() {
                stack.pop();
                scopes.pop();
            }
            i += 2 + e + 1;
            continue;
        }
        if b[i] == b'<' {
            let mut j = i + 1;
            while j < n && !b[j].is_ascii_whitespace() && b[j] != b'/' && b[j] != b'>' {
                j += 1;
            }
            let qname = &s[i + 1..j];
            if qname.is_empty() {
                rv.set_null();
                return;
            }
            let mut attrs: Vec<(String, String)> = Vec::new();
            let mut self_closing = false;
            while j < n {
                while j < n && b[j].is_ascii_whitespace() {
                    j += 1;
                }
                if j >= n {
                    rv.set_null();
                    return;
                }
                if b[j] == b'>' {
                    j += 1;
                    break;
                }
                if b[j] == b'/' && j + 1 < n && b[j + 1] == b'>' {
                    self_closing = true;
                    j += 2;
                    break;
                }
                let an = j;
                while j < n
                    && !b[j].is_ascii_whitespace()
                    && b[j] != b'='
                    && b[j] != b'/'
                    && b[j] != b'>'
                {
                    j += 1;
                }
                let a_name = &s[an..j];
                if a_name.is_empty() {
                    rv.set_null();
                    return;
                }
                let mut a_val = "";
                while j < n && b[j].is_ascii_whitespace() {
                    j += 1;
                }
                if j < n && b[j] == b'=' {
                    j += 1;
                    while j < n && b[j].is_ascii_whitespace() {
                        j += 1;
                    }
                    if j < n && (b[j] == b'"' || b[j] == b'\'') {
                        let q = b[j] as char;
                        j += 1;
                        let Some(rel) = s[j..].find(q) else {
                            rv.set_null();
                            return;
                        };
                        a_val = &s[j..j + rel];
                        j += rel + 1;
                    } else {
                        let mut e = j;
                        while e < n && !b[e].is_ascii_whitespace() && b[e] != b'>' {
                            e += 1;
                        }
                        a_val = &s[j..e];
                        j = e;
                    }
                }
                attrs.push((a_name.to_string(), xml_decode_entities(a_val, &entities)));
            }
            let mut ns_scope = scopes.last().cloned().unwrap_or(NsScope {
                def: None,
                pfx: HashMap::new(),
            });
            for (k, v) in &attrs {
                if k == "xmlns" {
                    ns_scope.def = Some(v.clone());
                } else if let Some(p) = k.strip_prefix("xmlns:") {
                    ns_scope.pfx.insert(p.to_string(), v.clone());
                }
            }
            let ns = ns_scope.ns_for(qname);
            let qv = v8_str(tc, qname);
            let nsv = v8_str(tc, &ns);
            let Some(nid) = call_method(tc, ops, "op_create_element", &[qv.into(), nsv.into()])
            else {
                rv.set_null();
                return;
            };
            let Some(el) = call_global(tc, global, "_wrapEl", &[nid])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                rv.set_null();
                return;
            };
            set_prop(tc, el, "_ns", nsv.into());
            let (pfx, lname) = match qname.split_once(':') {
                Some((p, r)) => (Some(p), r),
                None => (None, qname),
            };
            let lnv = v8_str(tc, lname);
            set_prop(tc, el, "_lname", lnv.into());
            if lname == "script" {
                let _ = call_method(tc, ops, "op_script_mark_started", &[nid]);
            }
            if let Some(p) = pfx {
                let pv = v8_str(tc, p);
                set_prop(tc, el, "_pfx", pv.into());
            }
            for (ak, av) in &attrs {
                v8::tc_scope!(let atc, tc);
                let attr_ns: Option<&str> = if ak == "xmlns" || ak.starts_with("xmlns:") {
                    Some("http://www.w3.org/2000/xmlns/")
                } else if let Some((apfx, _)) = ak.split_once(':') {
                    if apfx == "xml" {
                        Some("http://www.w3.org/XML/1998/namespace")
                    } else {
                        ns_scope.pfx.get(apfx).map(|s| s.as_str())
                    }
                } else {
                    None
                };
                let kv = v8_str(atc, ak);
                let vv = v8_str(atc, av);
                if let Some(ans) = attr_ns {
                    let nsv_a = v8_str(atc, ans);
                    let _ = call_method(
                        atc,
                        el,
                        "setAttributeNS",
                        &[nsv_a.into(), kv.into(), vv.into()],
                    );
                } else {
                    let _ = call_method(atc, el, "setAttribute", &[kv.into(), vv.into()]);
                }
            }
            if let Some(&parent) = stack.last() {
                let _ = call_method(tc, parent, "appendChild", &[el.into()]);
            } else if root.is_none() {
                root = Some(el);
            } else {
                rv.set_null();
                return;
            }
            if !self_closing {
                stack.push(el);
                scopes.push(ns_scope);
            }
            i = j;
            continue;
        }
        let e = match s[i..].find('<') {
            Some(rel) => i + rel,
            None => n,
        };
        if let Some(&parent) = stack.last() {
            let txt = xml_decode_entities(&s[i..e], &entities);
            if !txt.is_empty() {
                if let Some(d) = doc {
                    let tv = v8_str(tc, &txt);
                    if let Some(tn) = call_method(tc, d, "createTextNode", &[tv.into()]) {
                        let _ = call_method(tc, parent, "appendChild", &[tn]);
                    }
                }
            }
        }
        i = e;
    }
    if stack.is_empty() {
        if let Some(r) = root {
            rv.set(r.into());
            return;
        }
    }
    rv.set_null();
}

const HTML_NS: &str = "http://www.w3.org/1999/xhtml";
const XML_NS: &str = "http://www.w3.org/XML/1998/namespace";
const XMLNS_NS: &str = "http://www.w3.org/2000/xmlns/";

fn is_xml_html_void(tag: &str) -> bool {
    matches!(
        tag,
        "area"
            | "base"
            | "basefont"
            | "bgsound"
            | "br"
            | "col"
            | "embed"
            | "frame"
            | "hr"
            | "img"
            | "input"
            | "keygen"
            | "link"
            | "meta"
            | "param"
            | "source"
            | "track"
            | "wbr"
    )
}

fn xml_esc_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(c),
        }
    }
    out
}

fn xml_esc_attr(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\t' => out.push_str("&#9;"),
            '\n' => out.push_str("&#10;"),
            '\r' => out.push_str("&#13;"),
            _ => out.push(c),
        }
    }
    out
}

const MAX_XML_SERIALIZE_DEPTH: usize = 128;

fn serialize_xml_node(
    scope: &mut v8::PinScope<'_, '_>,
    node: Local<'_, v8::Object>,
    inherited_ns: Option<&str>,
    prefix_map: &HashMap<Option<String>, Vec<String>>,
    prefix_index: &mut u32,
    out: &mut String,
    depth: usize,
) {
    if depth >= MAX_XML_SERIALIZE_DEPTH {
        return;
    }
    let nt = get_prop(scope, node, "nodeType")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    match nt {
        1 => {
            let mut map = prefix_map.clone();
            let mut local_prefixes: HashMap<String, Option<String>> = HashMap::new();
            let mut local_default_ns: Option<String> = None;

            let el_ns: Option<String> = get_prop(scope, node, "namespaceURI")
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .filter(|s| !s.is_empty());
            let raw_tag = get_prop(scope, node, "tagName")
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let el_local = get_prop(scope, node, "localName")
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_else(|| {
                    raw_tag
                        .split_once(':')
                        .map(|(_, l)| l.to_string())
                        .unwrap_or_else(|| raw_tag.clone())
                });
            let el_prefix = get_prop(scope, node, "prefix")
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    raw_tag
                        .split_once(':')
                        .filter(|(p, l)| !p.is_empty() && *l == el_local)
                        .map(|(p, _)| p.to_string())
                });

            struct XmlAttrEntry {
                local: String,
                value: String,
                ns: Option<String>,
                prefix: Option<String>,
            }
            let mut attr_list: Vec<XmlAttrEntry> = Vec::new();
            if let Some(attrs) = get_prop(scope, node, "attributes")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let alen = get_prop(scope, attrs, "length")
                    .and_then(|v| v.uint32_value(scope))
                    .unwrap_or(0);
                for i in 0..alen {
                    if let Some(a) = attrs
                        .get_index(scope, i)
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        let an = get_prop(scope, a, "name")
                            .map(|v| v.to_rust_string_lossy(scope))
                            .unwrap_or_default();
                        let av = get_prop(scope, a, "value")
                            .map(|v| v.to_rust_string_lossy(scope))
                            .unwrap_or_default();
                        let ans = get_prop(scope, a, "namespaceURI")
                            .filter(|v| v.is_string())
                            .map(|v| v.to_rust_string_lossy(scope))
                            .filter(|s| !s.is_empty());
                        let alocal = get_prop(scope, a, "localName")
                            .filter(|v| v.is_string())
                            .map(|v| v.to_rust_string_lossy(scope))
                            .unwrap_or_else(|| {
                                an.split_once(':')
                                    .map(|(_, l)| l.to_string())
                                    .unwrap_or_else(|| an.clone())
                            });
                        let apfx = get_prop(scope, a, "prefix")
                            .filter(|v| v.is_string())
                            .map(|v| v.to_rust_string_lossy(scope))
                            .filter(|s| !s.is_empty())
                            .or_else(|| {
                                an.split_once(':')
                                    .filter(|(p, l)| !p.is_empty() && *l == alocal)
                                    .map(|(p, _)| p.to_string())
                            });
                        if ans.as_deref() == Some(XMLNS_NS) {
                            if apfx.is_none() && alocal == "xmlns" {
                                local_default_ns = Some(av.clone());
                            } else if apfx.as_deref() == Some("xmlns") && av != XML_NS {
                                let key = (!av.is_empty()).then(|| av.clone());
                                let entry = map.entry(key.clone()).or_default();
                                if !entry.iter().any(|p| p == &alocal) {
                                    entry.push(alocal.clone());
                                }
                                local_prefixes.insert(alocal.clone(), key);
                            }
                        }
                        attr_list.push(XmlAttrEntry {
                            local: alocal,
                            value: av,
                            ns: ans,
                            prefix: apfx,
                        });
                    }
                }
            }

            let mut next_default_ns: Option<String> = inherited_ns.map(str::to_string);
            let mut ignore_ns_def_attr = false;
            let qualified_name: String;

            if next_default_ns.as_deref() == el_ns.as_deref() {
                if local_default_ns.is_some()
                    || attr_list
                        .iter()
                        .any(|a| a.prefix.is_none() && a.local == "xmlns")
                {
                    ignore_ns_def_attr = true;
                }
                qualified_name = if el_ns.as_deref() == Some(XML_NS) {
                    format!("xml:{el_local}")
                } else {
                    el_local.clone()
                };
                out.push('<');
                out.push_str(&qualified_name);
            } else {
                let candidate = map.get(&el_ns).and_then(|v| v.last()).cloned();
                if let Some(cp) = candidate {
                    qualified_name = format!("{cp}:{el_local}");
                    if let Some(ref ldn) = local_default_ns {
                        if ldn != XML_NS {
                            next_default_ns = (!ldn.is_empty()).then(|| ldn.clone());
                        }
                    }
                    out.push('<');
                    out.push_str(&qualified_name);
                } else if let Some(ref pfx) = el_prefix {
                    let actual_pfx = if local_prefixes.contains_key(pfx) {
                        let g = format!("ns{}", *prefix_index);
                        *prefix_index += 1;
                        map.entry(el_ns.clone()).or_default().push(g.clone());
                        g
                    } else {
                        map.entry(el_ns.clone()).or_default().push(pfx.clone());
                        pfx.clone()
                    };
                    qualified_name = format!("{actual_pfx}:{el_local}");
                    out.push('<');
                    out.push_str(&qualified_name);
                    out.push_str(" xmlns:");
                    out.push_str(&actual_pfx);
                    out.push_str("=\"");
                    out.push_str(&xml_esc_attr(el_ns.as_deref().unwrap_or("")));
                    out.push('"');
                    if let Some(ref ldn) = local_default_ns {
                        next_default_ns = (!ldn.is_empty()).then(|| ldn.clone());
                    }
                } else {
                    let el_ns_str = el_ns.as_deref().unwrap_or("");
                    qualified_name = el_local.clone();
                    next_default_ns = el_ns.clone();
                    out.push('<');
                    out.push_str(&qualified_name);
                    if local_default_ns.as_deref() != Some(el_ns_str) {
                        ignore_ns_def_attr = true;
                        out.push_str(" xmlns=\"");
                        out.push_str(&xml_esc_attr(el_ns_str));
                        out.push('"');
                    }
                }
            }

            for XmlAttrEntry {
                local: alocal,
                value: av,
                ns: ans,
                prefix: apfx,
            } in &attr_list
            {
                if ignore_ns_def_attr && apfx.is_none() && alocal == "xmlns" {
                    continue;
                }
                let attr_qname = if ans.as_deref() == Some(XMLNS_NS) {
                    if let Some(p) = apfx {
                        format!("{p}:{alocal}")
                    } else {
                        alocal.clone()
                    }
                } else if let Some(ref ns_uri) = ans {
                    let pfx = if let Some(existing) = map.get(ans).and_then(|v| v.last()).cloned() {
                        existing
                    } else {
                        let g = format!("ns{}", *prefix_index);
                        *prefix_index += 1;
                        map.entry(ans.clone()).or_default().push(g.clone());
                        out.push_str(" xmlns:");
                        out.push_str(&g);
                        out.push_str("=\"");
                        out.push_str(&xml_esc_attr(ns_uri));
                        out.push('"');
                        g
                    };
                    format!("{pfx}:{alocal}")
                } else if let Some(p) = apfx {
                    format!("{p}:{alocal}")
                } else {
                    alocal.clone()
                };
                out.push(' ');
                out.push_str(&attr_qname);
                out.push_str("=\"");
                out.push_str(&xml_esc_attr(av));
                out.push('"');
            }

            let kids = get_prop(scope, node, "childNodes")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok());
            let klen = kids
                .and_then(|k| get_prop(scope, k, "length"))
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            let is_html = el_ns.as_deref() == Some(HTML_NS);
            if klen == 0 {
                if is_html && is_xml_html_void(&el_local) {
                    out.push_str(" />");
                } else if is_html {
                    out.push_str("></");
                    out.push_str(&qualified_name);
                    out.push('>');
                } else {
                    out.push_str("/>");
                }
            } else {
                out.push('>');
                if let Some(k) = kids {
                    for i in 0..klen {
                        if let Some(ch) = k
                            .get_index(scope, i)
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        {
                            serialize_xml_node(
                                scope,
                                ch,
                                next_default_ns.as_deref(),
                                &map,
                                prefix_index,
                                out,
                                depth + 1,
                            );
                        }
                    }
                }
                out.push_str("</");
                out.push_str(&qualified_name);
                out.push('>');
            }
        }
        3 => {
            let tc = get_prop(scope, node, "data")
                .or_else(|| get_prop(scope, node, "textContent"))
                .filter(|v| !v.is_null_or_undefined())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            out.push_str(&xml_esc_text(&tc));
        }
        4 => {
            let tc = get_prop(scope, node, "data")
                .or_else(|| get_prop(scope, node, "textContent"))
                .filter(|v| !v.is_null_or_undefined())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            out.push_str("<![CDATA[");
            out.push_str(&tc);
            out.push_str("]]>");
        }
        7 => {
            let tgt = get_prop(scope, node, "target")
                .filter(|v| !v.is_null_or_undefined())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let dat = get_prop(scope, node, "data")
                .filter(|v| !v.is_null_or_undefined())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            out.push_str("<?");
            out.push_str(&tgt);
            out.push(' ');
            out.push_str(&dat);
            out.push_str("?>");
        }
        8 => {
            let tc = get_prop(scope, node, "data")
                .or_else(|| get_prop(scope, node, "textContent"))
                .filter(|v| !v.is_null_or_undefined())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            out.push_str("<!--");
            out.push_str(&tc);
            out.push_str("-->");
        }
        9 => {
            let kids = get_prop(scope, node, "childNodes")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok());
            let klen = kids
                .and_then(|k| get_prop(scope, k, "length"))
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            if klen > 0 {
                if let Some(k) = kids {
                    for i in 0..klen {
                        if let Some(ch) = k
                            .get_index(scope, i)
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        {
                            serialize_xml_node(
                                scope,
                                ch,
                                inherited_ns,
                                prefix_map,
                                prefix_index,
                                out,
                                depth + 1,
                            );
                        }
                    }
                }
            } else {
                if let Some(dt) = get_prop(scope, node, "doctype")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    serialize_xml_node(
                        scope,
                        dt,
                        inherited_ns,
                        prefix_map,
                        prefix_index,
                        out,
                        depth + 1,
                    );
                }
                if let Some(de) = get_prop(scope, node, "documentElement")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    serialize_xml_node(
                        scope,
                        de,
                        inherited_ns,
                        prefix_map,
                        prefix_index,
                        out,
                        depth + 1,
                    );
                }
            }
        }
        10 => {
            let name = get_prop(scope, node, "name")
                .filter(|v| v.boolean_value(scope))
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_else(|| "html".to_string());
            let pub_id = get_prop(scope, node, "publicId")
                .filter(|v| v.boolean_value(scope))
                .map(|v| v.to_rust_string_lossy(scope));
            let sys_id = get_prop(scope, node, "systemId")
                .filter(|v| v.boolean_value(scope))
                .map(|v| v.to_rust_string_lossy(scope));
            out.push_str("<!DOCTYPE ");
            out.push_str(&name);
            if let Some(ref pid) = pub_id {
                out.push_str(" PUBLIC \"");
                out.push_str(pid);
                out.push('"');
            }
            if let Some(ref sid) = sys_id {
                if pub_id.is_none() {
                    out.push_str(" SYSTEM");
                }
                out.push_str(" \"");
                out.push_str(sid);
                out.push('"');
            }
            out.push('>');
        }
        11 => {
            if let Some(kids) = get_prop(scope, node, "childNodes")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let klen = get_prop(scope, kids, "length")
                    .and_then(|v| v.uint32_value(scope))
                    .unwrap_or(0);
                for i in 0..klen {
                    if let Some(ch) = kids
                        .get_index(scope, i)
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        serialize_xml_node(
                            scope,
                            ch,
                            inherited_ns,
                            prefix_map,
                            prefix_index,
                            out,
                            depth + 1,
                        );
                    }
                }
            }
        }
        _ => {}
    }
}

fn serialize_node_to_string(
    scope: &mut v8::PinScope<'_, '_>,
    node: Local<'_, v8::Object>,
    depth: usize,
) -> String {
    let mut prefix_map: HashMap<Option<String>, Vec<String>> = HashMap::new();
    prefix_map.insert(Some(XML_NS.to_string()), vec!["xml".to_string()]);
    let mut prefix_index = 1u32;
    let mut out = String::new();
    serialize_xml_node(
        scope,
        node,
        None,
        &prefix_map,
        &mut prefix_index,
        &mut out,
        depth,
    );
    out
}

pub(super) fn restore_xml_serializer_method(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    let Some(proto) = get_prop(scope, global, "XMLSerializer")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(ser_fn) = make_native_fn(
        scope,
        cb_xml_serialize_to_string,
        "serializeToString",
        1,
        None,
    ) else {
        return;
    };
    if let Some(oc) =
        get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let desc = v8::Object::new(scope);
        let tv = v8::Boolean::new(scope, true);
        let fl = v8::Boolean::new(scope, false);
        set_prop(scope, desc, "value", ser_fn.into());
        set_prop(scope, desc, "writable", tv.into());
        set_prop(scope, desc, "enumerable", fl.into());
        set_prop(scope, desc, "configurable", tv.into());
        let ks = v8_str(scope, "serializeToString");
        let _ = call_method(
            scope,
            oc,
            "defineProperty",
            &[proto.into(), ks.into(), desc.into()],
        );
    }
    let _ = call_global(scope, global, "__diting_markNative", &[ser_fn.into()]);
    super::finalize_ladders::mark_self_arity(
        scope,
        ser_fn,
        "XMLSerializer",
        "serializeToString",
        1,
        false,
    );
}

unsafe extern "C" fn cb_xml_serializer_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    rv.set(args.this().into());
}

unsafe extern "C" fn cb_xml_serialize_to_string(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if !super::finalize_ladders::check_min_args(
        scope,
        args.length(),
        1,
        "XMLSerializer",
        "serializeToString",
    ) {
        return;
    }
    let Ok(node) = Local::<v8::Object>::try_from(args.get(0)) else {
        rv.set(v8_str(scope, "").into());
        return;
    };
    let s = serialize_node_to_string(scope, node, 0);
    rv.set(v8_str(scope, &s).into());
}

pub(super) fn build_dp_stylesheets<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    root: Option<Local<'_, v8::Object>>,
) -> Local<'s, v8::Object> {
    let sheets = v8::Array::new(scope, 0);
    let mut count = 0u32;
    let css_ctor = get_prop(scope, global, "CSSStyleSheet")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok());
    if let (Some(r), Some(ctor)) = (root, css_ctor) {
        let mut style_els: Vec<Local<v8::Object>> = Vec::new();
        if get_prop(scope, r, "localName")
            .is_some_and(|v| v.to_rust_string_lossy(scope).eq_ignore_ascii_case("style"))
        {
            style_els.push(r);
        }
        let sel = v8_str(scope, "style");
        if let Some(list) = call_method(scope, r, "querySelectorAll", &[sel.into()])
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
                    style_els.push(el);
                }
            }
        }
        for el in style_els {
            v8::tc_scope!(let tc, scope);
            let txt = get_prop(tc, el, "textContent")
                .filter(|v| !v.is_null_or_undefined())
                .unwrap_or_else(|| v8_str(tc, "").into());
            if let Some(sheet) = ctor.new_instance(tc, &[]) {
                let _ = call_method(tc, sheet, "replaceSync", &[txt]);
                if !tc.has_caught() {
                    sheets.set_index(tc, count, sheet.into());
                    count += 1;
                } else {
                    tc.reset();
                }
            }
        }
    }
    let ss = v8::Object::new(scope);
    for i in 0..count {
        if let Some(sh) = sheets.get_index(scope, i) {
            ss.set_index(scope, i, sh);
        }
    }
    let lv = v8::Integer::new_from_unsigned(scope, count);
    set_prop(scope, ss, "length", lv.into());
    let item = mk_fn(
        scope,
        super::domparser_d1k::cb_dp_ss_helper,
        "item",
        1,
        sheets.into(),
    );
    set_prop(scope, ss, "item", item.into());
    let sym = v8::Symbol::get_iterator(scope);
    if let Some(arr_iter) = get_prop(scope, global, "Array")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|a| get_prop(scope, a, "prototype"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|p| p.get(scope, sym.into()))
    {
        ss.set(scope, sym.into(), arr_iter);
    }
    ss
}

pub fn install_serializer(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let state = v8::Array::new(scope, 1);
    if let Some(ops) = get_prop(scope, global, "Deno")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|d| get_prop(scope, d, "core"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "ops"))
    {
        state.set_index(scope, 0, ops);
    }
    let slot = alloc_patch_slot(scope, global, state.into());
    let slot_v: Local<v8::Value> = v8::Integer::new(scope, slot).into();
    let undef: Local<v8::Value> = v8::undefined(scope).into();

    let f_chk = make_native_fn(
        scope,
        cb_check_xml_well_formed,
        "_checkXmlWellFormed",
        1,
        None,
    )
    .unwrap();
    let f_wf = make_native_fn(scope, cb_xml_well_formed, "_xmlWellFormed", 1, None).unwrap();
    let f_bt = mk_fn(scope, cb_xml_build_tree, "_xmlBuildTree", 1, slot_v);
    install_hidden_val(scope, global, "_checkXmlWellFormed", f_chk.into());
    install_hidden_val(scope, global, "_xmlWellFormed", f_wf.into());
    install_hidden_val(scope, global, "_xmlBuildTree", f_bt.into());

    let ctor = mk_ctor(scope, cb_xml_serializer_ctor, "XMLSerializer", 0, undef);
    let proto = get_prop(scope, ctor.into(), "prototype")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .unwrap();
    let ser_fn = make_native_fn(
        scope,
        cb_xml_serialize_to_string,
        "serializeToString",
        1,
        None,
    )
    .unwrap();
    if let Some(oc) =
        get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let desc = v8::Object::new(scope);
        let tv = v8::Boolean::new(scope, true);
        let fl = v8::Boolean::new(scope, false);
        set_prop(scope, desc, "value", ser_fn.into());
        set_prop(scope, desc, "writable", tv.into());
        set_prop(scope, desc, "enumerable", fl.into());
        set_prop(scope, desc, "configurable", tv.into());
        let ks = v8_str(scope, "serializeToString");
        let _ = call_method(
            scope,
            oc,
            "defineProperty",
            &[proto.into(), ks.into(), desc.into()],
        );
    }
    let _ = call_global(scope, global, "__diting_markNative", &[ctor.into()]);
    let _ = call_global(scope, global, "__diting_markNative", &[ser_fn.into()]);
    super::finalize_ladders::mark_self_arity(
        scope,
        ser_fn,
        "XMLSerializer",
        "serializeToString",
        1,
        false,
    );
    set_prop(scope, global, "XMLSerializer", ctor.into());
}
