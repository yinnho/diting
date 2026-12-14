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

pub(crate) fn serializer_d1m_external_refs() -> [RawCb; 5] {
    [
        cb_check_xml_well_formed,
        cb_xml_well_formed,
        cb_xml_build_tree,
        cb_xml_serializer_ctor,
        cb_xml_serialize_to_string,
    ]
}

fn strip_xml_non_tags(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let b = html.as_bytes();
    let n = b.len();
    let mut i = 0;
    while i < n {
        if html[i..].starts_with("<!--") {
            if let Some(e) = html[i + 4..].find("-->") {
                i += 4 + e + 3;
                continue;
            }
        } else if html[i..].starts_with("<![CDATA[") {
            if let Some(e) = html[i + 9..].find("]]>") {
                i += 9 + e + 3;
                continue;
            }
        } else if html[i..].starts_with("<?") {
            if let Some(e) = html[i + 2..].find("?>") {
                i += 2 + e + 2;
                continue;
            }
        } else if i + 10 <= n
            && b[i..i + 9].eq_ignore_ascii_case(b"<!doctype")
            && b[i + 9].is_ascii_whitespace()
        {
            if let Some(e) = html[i + 10..].find('>') {
                i += 10 + e + 1;
                continue;
            }
        }
        let ch = html[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn is_tag_start_char(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

fn is_tag_name_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-' | b':')
}

fn check_xml_well_formed_rust(html: &str) -> Result<(), String> {
    let s = strip_xml_non_tags(html);
    let b = s.as_bytes();
    let n = b.len();
    let mut stack: Vec<String> = Vec::new();
    let mut root_found = false;
    let mut i = 0;
    while i < n {
        if b[i] != b'<' {
            i += 1;
            continue;
        }
        let mut j = i + 1;
        let is_closing = j < n && b[j] == b'/';
        if is_closing {
            j += 1;
        }
        if j >= n || !is_tag_start_char(b[j]) {
            i += 1;
            continue;
        }
        let name_start = j;
        while j < n && is_tag_name_char(b[j]) {
            j += 1;
        }
        let tag_name = &s[name_start..j];
        // Match `(?:\s[^>]*?)?(\/)?>`
        let end_gt = if j < n && b[j] == b'>' {
            Some((j, false))
        } else if j + 1 < n && b[j] == b'/' && b[j + 1] == b'>' {
            Some((j + 1, true))
        } else if j < n && b[j].is_ascii_whitespace() {
            if let Some(rel) = s[j..].find('>') {
                let gt = j + rel;
                let self_close = gt > j && b[gt - 1] == b'/';
                Some((gt, self_close))
            } else {
                None
            }
        } else {
            None
        };
        let Some((gt, is_self_closing)) = end_gt else {
            i += 1;
            continue;
        };
        i = gt + 1;
        if is_closing {
            let Some(open) = stack.pop() else {
                return Err(format!("error on line 1: extra closing tag </{tag_name}>"));
            };
            if open != tag_name {
                return Err(format!(
                    "error on line 1: opening and ending tag mismatch: {open} and {tag_name}"
                ));
            }
            if stack.is_empty() {
                root_found = true;
            }
        } else {
            if stack.is_empty() && root_found {
                return Err("error on line 1: extra content after root element".to_string());
            }
            if is_self_closing {
                if stack.is_empty() {
                    root_found = true;
                }
            } else {
                stack.push(tag_name.to_string());
            }
        }
    }
    if let Some(top) = stack.last() {
        return Err(format!("error on line 1: unclosed tag <{top}>"));
    }
    Ok(())
}

fn xml_text_entities_well_formed(text: &str) -> bool {
    let b = text.as_bytes();
    let n = b.len();
    let mut i = 0;
    while i < n {
        if b[i] != b'&' {
            i += 1;
            continue;
        }
        let Some(rel) = text[i + 1..].find(';') else {
            return false;
        };
        let body = &text[i + 1..i + 1 + rel];
        if body.is_empty() {
            return false;
        }
        if let Some(num) = body.strip_prefix('#') {
            if let Some(hex) = num.strip_prefix('x') {
                if hex.is_empty() || !hex.bytes().all(|c| c.is_ascii_hexdigit()) {
                    return false;
                }
            } else if num.is_empty() || !num.bytes().all(|c| c.is_ascii_digit()) {
                return false;
            }
        } else {
            let mut chars = body.chars();
            let Some(first) = chars.next() else {
                return false;
            };
            if !(first.is_alphabetic() || first == '_' || first == ':') {
                return false;
            }
            if !chars.all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | ':')) {
                return false;
            }
        }
        i += 1 + rel + 1;
    }
    true
}

fn is_valid_xml_bang_decl(s: &str) -> bool {
    for kw in [
        "<!DOCTYPE",
        "<!ELEMENT",
        "<!ATTLIST",
        "<!ENTITY",
        "<!NOTATION",
    ] {
        if let Some(rest) = s.strip_prefix(kw) {
            if rest.as_bytes().first().is_some_and(u8::is_ascii_whitespace) {
                return true;
            }
        }
    }
    false
}

fn xml_well_formed_rust(s: &str) -> bool {
    let b = s.as_bytes();
    let n = b.len();
    let mut stack: Vec<&str> = Vec::new();
    let mut roots_closed = 0usize;
    let mut i = 0;
    while i < n {
        let Some(rel) = s[i..].find('<') else {
            if !xml_text_entities_well_formed(&s[i..]) {
                return false;
            }
            break;
        };
        if !xml_text_entities_well_formed(&s[i..i + rel]) {
            return false;
        }
        i += rel;
        if s[i..].starts_with("<!--") {
            let Some(e) = s[i + 4..].find("-->") else {
                return false;
            };
            i += 4 + e + 3;
            continue;
        }
        if s[i..].starts_with("<![CDATA[") {
            let Some(e) = s[i + 9..].find("]]>") else {
                return false;
            };
            i += 9 + e + 3;
            continue;
        }
        if s[i..].starts_with("<?") {
            let Some(e) = s[i + 2..].find("?>") else {
                return false;
            };
            i += 2 + e + 2;
            continue;
        }
        if s[i..].starts_with("<!") {
            if !is_valid_xml_bang_decl(&s[i..]) {
                return false;
            }
            let Some(e) = s[i + 2..].find('>') else {
                return false;
            };
            i += 2 + e + 1;
            continue;
        }
        let mut j = i + 1;
        let mut quote: u8 = 0;
        while j < n {
            let c = b[j];
            if quote != 0 {
                if c == quote {
                    quote = 0;
                }
            } else if c == b'"' || c == b'\'' {
                quote = c;
            } else if c == b'>' {
                break;
            }
            j += 1;
        }
        if j >= n {
            return false;
        }
        let inner = s[i + 1..j].trim();
        i = j + 1;
        if inner.is_empty() {
            return false;
        }
        if let Some(rest) = inner.strip_prefix('/') {
            let name = rest.split_whitespace().next().unwrap_or("");
            if stack.last().copied() != Some(name) {
                return false;
            }
            stack.pop();
            if stack.is_empty() {
                roots_closed += 1;
            }
        } else if inner.ends_with('/') {
            if stack.is_empty() {
                roots_closed += 1;
            }
        } else {
            let name = inner.split_whitespace().next().unwrap_or("");
            if name.is_empty() {
                return false;
            }
            stack.push(name);
        }
    }
    stack.is_empty() && roots_closed == 1
}

fn xml_decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let b = s.as_bytes();
    let n = b.len();
    let mut i = 0;
    while i < n {
        if b[i] == b'&' {
            if let Some(rel) = s[i + 1..].find(';') {
                let body = &s[i + 1..i + 1 + rel];
                if let Some(num_s) = body.strip_prefix('#') {
                    let parsed = if let Some(hex) =
                        num_s.strip_prefix('x').or_else(|| num_s.strip_prefix('X'))
                    {
                        if !hex.is_empty() && hex.bytes().all(|c| c.is_ascii_hexdigit()) {
                            Some(u32::from_str_radix(hex, 16))
                        } else {
                            None
                        }
                    } else if !num_s.is_empty() && num_s.bytes().all(|c| c.is_ascii_digit()) {
                        Some(num_s.parse::<u32>())
                    } else {
                        None
                    };
                    if let Some(res) = parsed {
                        let ch = res.ok().and_then(char::from_u32).unwrap_or('\u{FFFD}');
                        out.push(ch);
                        i += rel + 2;
                        continue;
                    }
                } else if !body.is_empty()
                    && body.as_bytes()[0].is_ascii_alphabetic()
                    && body.bytes().all(|c| c.is_ascii_alphanumeric())
                {
                    let rep = match body {
                        "amp" => Some("&"),
                        "lt" => Some("<"),
                        "gt" => Some(">"),
                        "quot" => Some("\""),
                        "apos" => Some("'"),
                        _ => None,
                    };
                    if let Some(r) = rep {
                        out.push_str(r);
                        i += rel + 2;
                        continue;
                    }
                }
            }
        }
        let ch = s[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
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
                attrs.push((a_name.to_string(), xml_decode_entities(a_val)));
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
            let txt = xml_decode_entities(&s[i..e]);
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
            _ => out.push(c),
        }
    }
    out
}

const MAX_XML_SERIALIZE_DEPTH: usize = 128;

fn elem_is_xml_tree(
    scope: &mut v8::PinScope<'_, '_>,
    node: Local<'_, v8::Object>,
    depth: usize,
) -> bool {
    if depth >= 16 {
        return false;
    }
    let nt = get_prop(scope, node, "nodeType")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if nt == 9 {
        if let Some(ct) = get_prop(scope, node, "contentType").filter(|v| v.is_string()) {
            let s = ct.to_rust_string_lossy(scope);
            if s.contains("xml") {
                return true;
            }
        }
        if let Some(de) = get_prop(scope, node, "documentElement")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            return elem_is_xml_tree(scope, de, depth + 1);
        }
        return false;
    }
    if nt == 1 {
        let ns = get_prop(scope, node, "namespaceURI")
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope));
        if ns.as_deref() != Some("http://www.w3.org/1999/xhtml") && ns.is_some() {
            return true;
        }
    }
    false
}

fn serialize_xml_node(
    scope: &mut v8::PinScope<'_, '_>,
    node: Local<'_, v8::Object>,
    ns_stack: &mut Vec<(Option<String>, std::collections::HashMap<String, String>)>,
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
            let mut cur_scope = ns_stack.last().cloned().unwrap_or_default();
            let el_ns = get_prop(scope, node, "namespaceURI")
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let raw_tag = get_prop(scope, node, "tagName")
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let lname = get_prop(scope, node, "localName")
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_else(|| raw_tag.clone());
            let prefix = get_prop(scope, node, "prefix")
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .or_else(|| raw_tag.split_once(':').map(|(p, _)| p.to_string()));
            let qname = if raw_tag.contains(':') {
                raw_tag.clone()
            } else if let Some(ref p) = prefix {
                format!("{p}:{lname}")
            } else {
                lname.clone()
            };

            let mut attr_pairs: Vec<(String, String, Option<String>, Option<String>)> = Vec::new();
            let mut explicit_xmlns: std::collections::HashSet<String> =
                std::collections::HashSet::new();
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
                            .map(|v| v.to_rust_string_lossy(scope));
                        let apfx = get_prop(scope, a, "prefix")
                            .filter(|v| v.is_string())
                            .map(|v| v.to_rust_string_lossy(scope))
                            .or_else(|| an.split_once(':').map(|(p, _)| p.to_string()));
                        if an == "xmlns" {
                            cur_scope.0 = Some(av.clone());
                            explicit_xmlns.insert(String::new());
                        } else if let Some(p) = an.strip_prefix("xmlns:") {
                            cur_scope.1.insert(p.to_string(), av.clone());
                            explicit_xmlns.insert(p.to_string());
                        }
                        attr_pairs.push((an, av, ans, apfx));
                    }
                }
            }

            out.push('<');
            out.push_str(&qname);
            if !el_ns.is_empty() {
                if let Some(ref p) = prefix {
                    if cur_scope.1.get(p).map(String::as_str) != Some(el_ns.as_str()) {
                        out.push_str(&format!(" xmlns:{p}=\"{}\"", xml_esc_attr(&el_ns)));
                        cur_scope.1.insert(p.clone(), el_ns.clone());
                        explicit_xmlns.insert(p.clone());
                    }
                } else if cur_scope.0.as_deref() != Some(el_ns.as_str()) {
                    out.push_str(&format!(" xmlns=\"{}\"", xml_esc_attr(&el_ns)));
                    cur_scope.0 = Some(el_ns.clone());
                    explicit_xmlns.insert(String::new());
                }
            }
            for (an, av, ans, apfx) in &attr_pairs {
                if let (Some(ns), Some(p)) = (ans, apfx) {
                    if p != "xmlns"
                        && p != "xml"
                        && ns != "http://www.w3.org/2000/xmlns/"
                        && cur_scope.1.get(p).map(String::as_str) != Some(ns.as_str())
                    {
                        out.push_str(&format!(" xmlns:{p}=\"{}\"", xml_esc_attr(ns)));
                        cur_scope.1.insert(p.clone(), ns.clone());
                    }
                }
                out.push(' ');
                out.push_str(an);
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
            if klen == 0 {
                out.push_str("/>");
            } else {
                out.push('>');
                ns_stack.push(cur_scope);
                if let Some(k) = kids {
                    for i in 0..klen {
                        if let Some(ch) = k
                            .get_index(scope, i)
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        {
                            serialize_xml_node(scope, ch, ns_stack, out, depth + 1);
                        }
                    }
                }
                ns_stack.pop();
                out.push_str("</");
                out.push_str(&qname);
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
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let dat = get_prop(scope, node, "data")
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            out.push_str(&format!("<?{tgt} {dat}?>"));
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
            if let Some(dt) =
                get_prop(scope, node, "doctype").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                out.push_str(&serialize_node_to_string(scope, dt, depth + 1));
            }
            if let Some(de) = get_prop(scope, node, "documentElement")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                serialize_xml_node(scope, de, ns_stack, out, depth + 1);
            }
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
                        serialize_xml_node(scope, ch, ns_stack, out, depth + 1);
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
    if depth >= MAX_XML_SERIALIZE_DEPTH {
        return String::new();
    }
    let nt = get_prop(scope, node, "nodeType")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if nt == 10 {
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
        let mut s = format!("<!DOCTYPE {name}");
        if let Some(ref pid) = pub_id {
            s.push_str(&format!(" PUBLIC \"{pid}\""));
        }
        if let Some(ref sid) = sys_id {
            if pub_id.is_none() {
                s.push_str(" SYSTEM");
            }
            s.push_str(&format!(" \"{sid}\""));
        }
        s.push('>');
        return s;
    }
    if elem_is_xml_tree(scope, node, 0) {
        let mut ns_stack = Vec::new();
        let mut out = String::new();
        serialize_xml_node(scope, node, &mut ns_stack, &mut out, depth);
        return out;
    }
    if let Some(oh) = get_prop(scope, node, "outerHTML").filter(|v| !v.is_undefined()) {
        return oh.to_rust_string_lossy(scope);
    }
    if nt == 9 {
        let mut s = String::new();
        if let Some(dt) =
            get_prop(scope, node, "doctype").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            s.push_str(&serialize_node_to_string(scope, dt, depth + 1));
        }
        if let Some(de) = get_prop(scope, node, "documentElement")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if let Some(oh) = get_prop(scope, de, "outerHTML") {
                s.push_str(&oh.to_rust_string_lossy(scope));
            }
        }
        return s;
    }
    if nt == 3 {
        return get_prop(scope, node, "textContent")
            .filter(|v| v.boolean_value(scope))
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
    }
    if nt == 8 {
        let tc = get_prop(scope, node, "textContent")
            .filter(|v| v.boolean_value(scope))
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        return format!("<!--{tc}-->");
    }
    String::new()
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
    let Ok(node) = Local::<v8::Object>::try_from(args.get(0)) else {
        rv.set(v8_str(scope, "").into());
        return;
    };
    let s = serialize_node_to_string(scope, node, 0);
    rv.set(v8_str(scope, &s).into());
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
    set_prop(scope, global, "XMLSerializer", ctor.into());
}
