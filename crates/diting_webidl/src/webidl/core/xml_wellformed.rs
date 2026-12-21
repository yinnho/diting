//! Pure-Rust XML well-formedness, DOCTYPE/internal-subset parsing, and entity
//! decoding helpers split out of `serializer_d1m.rs`.

use std::collections::{HashMap, HashSet};

const MAX_XML_DOCTYPE_ENTITIES: usize = 256;
const MAX_XML_ENTITY_VALUE_BYTES: usize = 4096;
const MAX_XML_NESTING_DEPTH: usize = 512;
const MAX_XML_EXPANDED_BYTES: usize = 4 * 1024 * 1024;

fn is_xml_ncname_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_' || (!c.is_ascii() && c != '\u{FFFD}')
}

fn is_xml_ncname_char(c: char) -> bool {
    is_xml_ncname_start(c) || c.is_ascii_digit() || matches!(c, '-' | '.')
}

fn is_valid_ncname(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    is_xml_ncname_start(first) && chars.all(is_xml_ncname_char)
}

fn is_valid_qname(s: &str) -> bool {
    match s.split_once(':') {
        Some((p, l)) => is_valid_ncname(p) && is_valid_ncname(l),
        None => is_valid_ncname(s),
    }
}

fn parse_xml_quoted(s: &str, i: usize) -> Option<(String, usize)> {
    let b = s.as_bytes();
    if i >= b.len() || (b[i] != b'"' && b[i] != b'\'') {
        return None;
    }
    let q = b[i] as char;
    let rel = s[i + 1..].find(q)?;
    Some((s[i + 1..i + 1 + rel].to_string(), i + 1 + rel + 1))
}

pub(crate) type ParsedXmlDoctype = (usize, String, String, String, HashMap<String, String>);

pub(crate) fn parse_xml_doctype(s: &str, start: usize) -> Option<ParsedXmlDoctype> {
    let b = s.as_bytes();
    let n = b.len();
    if !s[start..].starts_with("<!DOCTYPE")
        || !b.get(start + 9).is_some_and(u8::is_ascii_whitespace)
    {
        return None;
    }
    let mut i = start + 9;
    while i < n && b[i].is_ascii_whitespace() {
        i += 1;
    }
    let ns = i;
    while i < n && !b[i].is_ascii_whitespace() && b[i] != b'[' && b[i] != b'>' {
        i += 1;
    }
    let name = &s[ns..i];
    if !is_valid_qname(name) {
        return None;
    }
    let mut pub_id = String::new();
    let mut sys_id = String::new();
    let mut entities = HashMap::new();
    let ws1 = i;
    while i < n && b[i].is_ascii_whitespace() {
        i += 1;
    }
    if i > ws1 && s[i..].starts_with("SYSTEM") && b.get(i + 6).is_some_and(u8::is_ascii_whitespace)
    {
        i += 6;
        while i < n && b[i].is_ascii_whitespace() {
            i += 1;
        }
        let (sid, next) = parse_xml_quoted(s, i)?;
        sys_id = sid;
        i = next;
        while i < n && b[i].is_ascii_whitespace() {
            i += 1;
        }
    } else if i > ws1
        && s[i..].starts_with("PUBLIC")
        && b.get(i + 6).is_some_and(u8::is_ascii_whitespace)
    {
        i += 6;
        while i < n && b[i].is_ascii_whitespace() {
            i += 1;
        }
        let (pid, after_pub) = parse_xml_quoted(s, i)?;
        pub_id = pid;
        i = after_pub;
        let ws2 = i;
        while i < n && b[i].is_ascii_whitespace() {
            i += 1;
        }
        if i == ws2 {
            return None;
        }
        let (sid, after_sys) = parse_xml_quoted(s, i)?;
        sys_id = sid;
        i = after_sys;
        while i < n && b[i].is_ascii_whitespace() {
            i += 1;
        }
    }
    if i < n && b[i] == b'[' {
        i += 1;
        while i < n && b[i] != b']' {
            if s[i..].starts_with("<!--") {
                let e = s[i + 4..].find("-->")?;
                i += 4 + e + 3;
            } else if s[i..].starts_with("<?") {
                let e = s[i + 2..].find("?>")?;
                i += 2 + e + 2;
            } else if s[i..].starts_with("<!ENTITY")
                && b.get(i + 8).is_some_and(u8::is_ascii_whitespace)
            {
                let mut j = i + 8;
                while j < n && b[j].is_ascii_whitespace() {
                    j += 1;
                }
                let is_param = j < n && b[j] == b'%';
                if is_param {
                    j += 1;
                    while j < n && b[j].is_ascii_whitespace() {
                        j += 1;
                    }
                }
                let en_start = j;
                while j < n && !b[j].is_ascii_whitespace() && b[j] != b'>' {
                    j += 1;
                }
                let en = &s[en_start..j];
                while j < n && b[j].is_ascii_whitespace() {
                    j += 1;
                }
                if !is_param && !en.is_empty() {
                    if let Some((ev, next)) = parse_xml_quoted(s, j) {
                        if ev.len() > MAX_XML_ENTITY_VALUE_BYTES {
                            return None;
                        }
                        if !entities.contains_key(en) {
                            if entities.len() >= MAX_XML_DOCTYPE_ENTITIES {
                                return None;
                            }
                            entities.insert(en.to_string(), ev);
                        }
                        j = next;
                    }
                }
                while j < n && b[j] != b'>' {
                    if b[j] == b'"' || b[j] == b'\'' {
                        let (_, next) = parse_xml_quoted(s, j)?;
                        j = next;
                    } else {
                        j += 1;
                    }
                }
                if j >= n {
                    return None;
                }
                i = j + 1;
            } else if b[i] == b'"' || b[i] == b'\'' {
                let (_, next) = parse_xml_quoted(s, i)?;
                i = next;
            } else {
                i += 1;
            }
        }
        if i >= n || b[i] != b']' {
            return None;
        }
        i += 1;
        while i < n && b[i].is_ascii_whitespace() {
            i += 1;
        }
    }
    if i < n && b[i] == b'>' {
        Some((i + 1, name.to_string(), pub_id, sys_id, entities))
    } else {
        None
    }
}

pub(crate) fn extract_xml_doctype(s: &str) -> Option<(String, String, String)> {
    let b = s.as_bytes();
    let n = b.len();
    let mut i = 0;
    while i < n {
        while i < n && b[i].is_ascii_whitespace() {
            i += 1;
        }
        if s[i..].starts_with("<?") {
            let e = s[i + 2..].find("?>")?;
            i += 2 + e + 2;
        } else if s[i..].starts_with("<!--") {
            let e = s[i + 4..].find("-->")?;
            i += 4 + e + 3;
        } else if s[i..].starts_with("<!DOCTYPE") {
            let (_, name, pid, sid, _) = parse_xml_doctype(s, i)?;
            return Some((name, pid, sid));
        } else {
            return None;
        }
    }
    None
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
            if let Some((end, _, _, _, _)) = parse_xml_doctype(html, i) {
                i = end;
                continue;
            }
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

pub(crate) fn check_xml_well_formed_rust(html: &str) -> Result<(), String> {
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
        let end_gt = if j < n && b[j] == b'>' {
            Some((j, false))
        } else if j + 1 < n && b[j] == b'/' && b[j + 1] == b'>' {
            Some((j + 1, true))
        } else if j < n && b[j].is_ascii_whitespace() {
            let mut k = j;
            let mut quote: Option<u8> = None;
            let mut found = None;
            while k < n {
                let ch = b[k];
                if let Some(q) = quote {
                    if ch == q {
                        quote = None;
                    }
                } else if ch == b'"' || ch == b'\'' {
                    quote = Some(ch);
                } else if ch == b'>' {
                    let self_close = k > j && b[k - 1] == b'/';
                    found = Some((k, self_close));
                    break;
                }
                k += 1;
            }
            found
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
                if stack.len() >= MAX_XML_NESTING_DEPTH {
                    return Err("error on line 1: maximum XML nesting depth exceeded".to_string());
                }
                stack.push(tag_name.to_string());
            }
        }
    }
    if let Some(top) = stack.last() {
        return Err(format!("error on line 1: unclosed tag <{top}>"));
    }
    Ok(())
}

fn xml_text_entities_well_formed(
    text: &str,
    entities: &HashMap<String, String>,
    expanded_bytes: &mut usize,
) -> bool {
    let b = text.as_bytes();
    let n = b.len();
    let mut i = 0;
    while i < n {
        if b[i] != b'&' {
            *expanded_bytes = expanded_bytes.saturating_add(1);
            if *expanded_bytes > MAX_XML_EXPANDED_BYTES {
                return false;
            }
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
            let cp = if let Some(hex) = num.strip_prefix('x') {
                if hex.is_empty() || !hex.bytes().all(|c| c.is_ascii_hexdigit()) {
                    return false;
                }
                u32::from_str_radix(hex, 16).ok()
            } else {
                if num.is_empty() || !num.bytes().all(|c| c.is_ascii_digit()) {
                    return false;
                }
                num.parse::<u32>().ok()
            };
            let Some(cp) = cp else {
                return false;
            };
            let Some(ch) = char::from_u32(cp) else {
                return false;
            };
            if cp == 0 {
                return false;
            }
            *expanded_bytes = expanded_bytes.saturating_add(ch.len_utf8());
        } else if matches!(body, "amp" | "lt" | "gt" | "quot" | "apos") {
            *expanded_bytes = expanded_bytes.saturating_add(1);
        } else if let Some(val) = entities.get(body) {
            *expanded_bytes = expanded_bytes.saturating_add(val.len());
        } else {
            return false;
        }
        if *expanded_bytes > MAX_XML_EXPANDED_BYTES {
            return false;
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

pub(crate) fn xml_well_formed_rust(s: &str) -> bool {
    let b = s.as_bytes();
    let n = b.len();
    let mut stack: Vec<&str> = Vec::new();
    let mut ns_stack: Vec<HashSet<String>> = Vec::new();
    let mut entities: HashMap<String, String> = HashMap::new();
    let mut expanded_bytes = 0usize;
    let mut roots_closed = 0usize;
    let mut i = 0;
    while i < n {
        let Some(rel) = s[i..].find('<') else {
            let tail = &s[i..];
            if (stack.is_empty() && !tail.trim().is_empty())
                || !xml_text_entities_well_formed(tail, &entities, &mut expanded_bytes)
            {
                return false;
            }
            break;
        };
        let chunk = &s[i..i + rel];
        if (stack.is_empty() && !chunk.trim().is_empty())
            || !xml_text_entities_well_formed(chunk, &entities, &mut expanded_bytes)
        {
            return false;
        }
        i += rel;
        if s[i..].starts_with("<!--") {
            let Some(e) = s[i + 4..].find("-->") else {
                return false;
            };
            if s[i + 4..i + 4 + e].contains("--") {
                return false;
            }
            i += 4 + e + 3;
            continue;
        }
        if s[i..].starts_with("<![CDATA[") {
            if stack.is_empty() {
                return false;
            }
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
        if s[i..].starts_with("<!DOCTYPE") {
            if !stack.is_empty() || roots_closed > 0 {
                return false;
            }
            let Some((end, _, _, _, ents)) = parse_xml_doctype(s, i) else {
                return false;
            };
            entities.extend(ents);
            i = end;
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
        if i + 1 >= n {
            return false;
        }
        if b[i + 1] == b'/' {
            let mut j = i + 2;
            if j >= n || b[j].is_ascii_whitespace() {
                return false;
            }
            let ns = j;
            while j < n && !b[j].is_ascii_whitespace() && b[j] != b'>' {
                j += 1;
            }
            let name = &s[ns..j];
            if !is_valid_qname(name) {
                return false;
            }
            while j < n && b[j].is_ascii_whitespace() {
                j += 1;
            }
            if j >= n || b[j] != b'>' {
                return false;
            }
            if stack.pop() != Some(name) {
                return false;
            }
            ns_stack.pop();
            if stack.is_empty() {
                roots_closed += 1;
            }
            i = j + 1;
            continue;
        }
        if b[i + 1].is_ascii_whitespace() {
            return false;
        }
        if stack.is_empty() && roots_closed > 0 {
            return false;
        }
        let mut j = i + 1;
        let qn_start = j;
        while j < n && !b[j].is_ascii_whitespace() && b[j] != b'/' && b[j] != b'>' {
            j += 1;
        }
        let qname = &s[qn_start..j];
        if !is_valid_qname(qname) || qname == "xmlns" || qname.starts_with("xmlns:") {
            return false;
        }
        let mut cur_ns = ns_stack.last().cloned().unwrap_or_default();
        let mut seen_attrs: HashSet<&str> = HashSet::new();
        let mut attr_names: Vec<&str> = Vec::new();
        let mut self_closing = false;
        loop {
            let ws_start = j;
            while j < n && b[j].is_ascii_whitespace() {
                j += 1;
            }
            if j >= n {
                return false;
            }
            if b[j] == b'>' {
                j += 1;
                break;
            }
            if b[j] == b'/' {
                if j + 1 >= n || b[j + 1] != b'>' {
                    return false;
                }
                self_closing = true;
                j += 2;
                break;
            }
            if j == ws_start {
                return false;
            }
            let an_start = j;
            while j < n
                && !b[j].is_ascii_whitespace()
                && b[j] != b'='
                && b[j] != b'/'
                && b[j] != b'>'
            {
                j += 1;
            }
            let an = &s[an_start..j];
            if !is_valid_qname(an) || !seen_attrs.insert(an) {
                return false;
            }
            while j < n && b[j].is_ascii_whitespace() {
                j += 1;
            }
            if j >= n || b[j] != b'=' {
                return false;
            }
            j += 1;
            while j < n && b[j].is_ascii_whitespace() {
                j += 1;
            }
            let Some((av, after_q)) = parse_xml_quoted(s, j) else {
                return false;
            };
            if av.contains('<')
                || !xml_text_entities_well_formed(&av, &entities, &mut expanded_bytes)
            {
                return false;
            }
            if an == "xmlns:xmlns"
                || (an == "xmlns:xml" && av != "http://www.w3.org/XML/1998/namespace")
            {
                return false;
            }
            if let Some(p) = an.strip_prefix("xmlns:") {
                if av.is_empty() {
                    return false;
                }
                cur_ns.insert(p.to_string());
            }
            attr_names.push(an);
            j = after_q;
        }
        if let Some((p, _)) = qname.split_once(':') {
            if p != "xml" && !cur_ns.contains(p) {
                return false;
            }
        }
        for an in attr_names {
            if let Some((p, _)) = an.split_once(':') {
                if p != "xml" && p != "xmlns" && !cur_ns.contains(p) {
                    return false;
                }
            }
        }
        if self_closing {
            if stack.is_empty() {
                roots_closed += 1;
            }
        } else {
            if stack.len() >= MAX_XML_NESTING_DEPTH {
                return false;
            }
            stack.push(qname);
            ns_stack.push(cur_ns);
        }
        i = j;
    }
    stack.is_empty() && roots_closed == 1
}

pub(crate) fn xml_decode_entities(s: &str, entities: &HashMap<String, String>) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len().min(MAX_XML_EXPANDED_BYTES));
    let b = s.as_bytes();
    let n = b.len();
    let mut i = 0;
    while i < n {
        if out.len() >= MAX_XML_EXPANDED_BYTES {
            break;
        }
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
                        if out.len().saturating_add(ch.len_utf8()) > MAX_XML_EXPANDED_BYTES {
                            break;
                        }
                        out.push(ch);
                        i += rel + 2;
                        continue;
                    }
                } else if !body.is_empty() {
                    let rep = match body {
                        "amp" => Some("&"),
                        "lt" => Some("<"),
                        "gt" => Some(">"),
                        "quot" => Some("\""),
                        "apos" => Some("'"),
                        _ => entities.get(body).map(String::as_str),
                    };
                    if let Some(r) = rep {
                        if out.len().saturating_add(r.len()) > MAX_XML_EXPANDED_BYTES {
                            break;
                        }
                        out.push_str(r);
                        i += rel + 2;
                        continue;
                    }
                }
            }
        }
        let ch = s[i..].chars().next().unwrap();
        if out.len().saturating_add(ch.len_utf8()) > MAX_XML_EXPANDED_BYTES {
            break;
        }
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}
