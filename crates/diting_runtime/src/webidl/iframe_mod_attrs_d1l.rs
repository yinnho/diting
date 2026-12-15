//! Iframe ES module import attributes (`with { type: "css" | "json" | "text" }`),
//! MIME/CORS validation, and `__worker_import` dependency fetch handlers
//! (split from `iframe_runner_d1l.rs` & `iframe_scripts_d1l.rs`).

use v8::{self, Local, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::dom_wrap_sel_d1h::mk_fn;
use super::iframe_registry_d1l::ir_state;
use super::iframe_runner_d1l::{
    cb_run_srcdoc_cb, eval_module_in_frame, iframe_promise_reject, resolve_iframe_module_url,
};
use super::iframe_scripts_d1l::resolve_iframe_import_map_spec;

const IFRAME_ATTR_TYPE_PREFIX: &str = "__diting_imp_type__:";
const IFRAME_ATTR_ERR_PREFIX: &str = "__diting_imp_err__:";
const IFRAME_ATTR_SEP: &str = "::diting_spec::";

fn skip_js_ws_and_comments(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
        } else if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' && bytes[i] != b'\r' {
                i += 1;
            }
        } else if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
        } else {
            break;
        }
    }
    i
}

fn parse_js_str_lit(src: &str, start: usize) -> Option<(String, usize)> {
    let bytes = src.as_bytes();
    if start >= bytes.len() || (bytes[start] != b'\'' && bytes[start] != b'"') {
        return None;
    }
    let q = bytes[start];
    let mut i = start + 1;
    let mut out = String::new();
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' && i + 1 < bytes.len() {
            let nxt = bytes[i + 1];
            match nxt {
                b'n' => out.push('\n'),
                b'r' => out.push('\r'),
                b't' => out.push('\t'),
                b'\\' | b'\'' | b'"' => out.push(nxt as char),
                _ => out.push(nxt as char),
            }
            i += 2;
            continue;
        }
        if b == q {
            return Some((out, i + 1));
        }
        let ch = src[i..].chars().next()?;
        out.push(ch);
        i += ch.len_utf8();
    }
    None
}

fn parse_import_attr_clause(src: &str, start: usize) -> Option<(Result<String, String>, usize)> {
    let bytes = src.as_bytes();
    let kw_pos = skip_js_ws_and_comments(bytes, start);
    let after_kw = if bytes[kw_pos..].starts_with(b"with")
        && (kw_pos + 4 >= bytes.len() || !bytes[kw_pos + 4].is_ascii_alphanumeric())
    {
        kw_pos + 4
    } else if bytes[kw_pos..].starts_with(b"assert")
        && (kw_pos + 6 >= bytes.len() || !bytes[kw_pos + 6].is_ascii_alphanumeric())
    {
        kw_pos + 6
    } else {
        return None;
    };
    let mut i = skip_js_ws_and_comments(bytes, after_kw);
    if i >= bytes.len() || bytes[i] != b'{' {
        return None;
    }
    i += 1;
    let mut mod_type = String::new();
    let mut err: Option<String> = None;
    loop {
        i = skip_js_ws_and_comments(bytes, i);
        if i >= bytes.len() {
            return None;
        }
        if bytes[i] == b'}' {
            i += 1;
            break;
        }
        let (key, next_i) = if bytes[i] == b'\'' || bytes[i] == b'"' {
            parse_js_str_lit(src, i)?
        } else {
            let ks = i;
            while i < bytes.len()
                && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'$')
            {
                i += 1;
            }
            if i == ks {
                return None;
            }
            (src[ks..i].to_string(), i)
        };
        i = skip_js_ws_and_comments(bytes, next_i);
        if i >= bytes.len() || bytes[i] != b':' {
            return None;
        }
        i = skip_js_ws_and_comments(bytes, i + 1);
        let (val, val_end) = parse_js_str_lit(src, i)?;
        if key == "type" {
            mod_type = val;
        } else if err.is_none() {
            err = Some(format!("Unsupported import attribute '{key}'"));
        }
        i = skip_js_ws_and_comments(bytes, val_end);
        if i < bytes.len() && bytes[i] == b',' {
            i += 1;
        }
    }
    let res = match err {
        Some(e) => Err(e),
        None => Ok(mod_type),
    };
    Some((res, i))
}

/// Rewrite static `import ... "spec" with { type: "css"|"json"|"text" }` (and
/// `export ... from "spec" with { ... }`) so `transform_worker_module_source`
/// preserves import attributes into `__worker_import(...)`.
pub(super) fn transform_iframe_module_source(src: &str) -> String {
    if !src.contains("with") && !src.contains("assert") {
        return super::worker_module_d1m::transform_worker_module_source(src).0;
    }
    let bytes = src.as_bytes();
    let mut pre = String::with_capacity(src.len() + 32);
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            let s = i;
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' && bytes[i] != b'\r' {
                i += 1;
            }
            pre.push_str(&src[s..i]);
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            let s = i;
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            pre.push_str(&src[s..i]);
            continue;
        }
        if b == b'\'' || b == b'"' {
            if let Some((spec, end_lit)) = parse_js_str_lit(src, i) {
                if let Some((attr_res, end_attr)) = parse_import_attr_clause(src, end_lit) {
                    let encoded = match attr_res {
                        Ok(ty) if !ty.is_empty() => {
                            format!("{IFRAME_ATTR_TYPE_PREFIX}{ty}{IFRAME_ATTR_SEP}{spec}")
                        }
                        Ok(_) => spec,
                        Err(e) => format!("{IFRAME_ATTR_ERR_PREFIX}{e}{IFRAME_ATTR_SEP}{spec}"),
                    };
                    let mut quoted = String::with_capacity(encoded.len() + 2);
                    quoted.push('"');
                    for ch in encoded.chars() {
                        match ch {
                            '\\' => quoted.push_str("\\\\"),
                            '"' => quoted.push_str("\\\""),
                            '\n' => quoted.push_str("\\n"),
                            '\r' => quoted.push_str("\\r"),
                            '\x01' => quoted.push_str("\\u0001"),
                            c if (c as u32) < 0x20 => {
                                quoted.push_str(&format!("\\u{:04x}", c as u32));
                            }
                            c => quoted.push(c),
                        }
                    }
                    quoted.push('"');
                    pre.push_str(&quoted);
                    i = end_attr;
                    continue;
                }
                pre.push_str(&src[i..end_lit]);
                i = end_lit;
                continue;
            }
        }
        if b == b'`' {
            let s = i;
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                    continue;
                }
                if bytes[i] == b'`' {
                    i += 1;
                    break;
                }
                i += 1;
            }
            pre.push_str(&src[s..i]);
            continue;
        }
        let ch = src[i..].chars().next().unwrap();
        pre.push(ch);
        i += ch.len_utf8();
    }
    super::worker_module_d1m::transform_worker_module_source(&pre).0
}

fn extract_iframe_import_type(
    scope: &mut v8::PinScope<'_, '_>,
    raw_spec: &str,
    opts_arg: Local<'_, v8::Value>,
) -> Result<(String, &'static str), String> {
    if let Some(rest) = raw_spec.strip_prefix(IFRAME_ATTR_ERR_PREFIX) {
        let msg = rest
            .split(IFRAME_ATTR_SEP)
            .next()
            .unwrap_or("Unsupported import attribute");
        return Err(msg.to_string());
    }
    let (clean_spec, mut ty_str) =
        if let Some(rest) = raw_spec.strip_prefix(IFRAME_ATTR_TYPE_PREFIX) {
            if let Some((t, s)) = rest.split_once(IFRAME_ATTR_SEP) {
                (s.to_string(), Some(t.to_string()))
            } else {
                (raw_spec.to_string(), None)
            }
        } else {
            (raw_spec.to_string(), None)
        };
    if ty_str.is_none() && opts_arg.is_object() {
        if let Ok(opts) = Local::<v8::Object>::try_from(opts_arg) {
            let bag = get_prop(scope, opts, "with")
                .filter(|v| !v.is_undefined())
                .or_else(|| get_prop(scope, opts, "assert").filter(|v| !v.is_undefined()));
            if let Some(bv) = bag {
                let Ok(bo) = Local::<v8::Object>::try_from(bv) else {
                    return Err("Import options 'with' must be an object".to_string());
                };
                if let Some(keys) = bo.get_own_property_names(scope, Default::default()) {
                    for i in 0..keys.length() {
                        if let Some(kv) = keys.get_index(scope, i) {
                            let k = kv.to_rust_string_lossy(scope);
                            if k != "type" {
                                return Err(format!("Unsupported import attribute '{k}'"));
                            }
                            if let Some(vv) = get_prop(scope, bo, &k) {
                                if !vv.is_string() {
                                    return Err(
                                        "Import attribute 'type' must be a string".to_string()
                                    );
                                }
                                ty_str = Some(vv.to_rust_string_lossy(scope));
                            }
                        }
                    }
                }
            }
        }
    }
    let mod_type = match ty_str.as_deref() {
        None => "js",
        Some("css") => "css",
        Some("json") => "json",
        Some("text") => "text",
        Some(other) => return Err(format!("Unsupported import attribute type '{other}'")),
    };
    Ok((clean_spec, mod_type))
}

pub(super) fn extract_response_content_type(
    scope: &mut v8::PinScope<'_, '_>,
    parsed_resp: Local<'_, v8::Object>,
) -> String {
    let Some(hdrs) =
        get_prop(scope, parsed_resp, "headers").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return String::new();
    };
    if let Some(v) = get_prop(scope, hdrs, "content-type").filter(|v| v.is_string()) {
        return v.to_rust_string_lossy(scope);
    }
    if let Some(keys) = hdrs.get_own_property_names(scope, Default::default()) {
        for i in 0..keys.length() {
            if let Some(kv) = keys.get_index(scope, i) {
                let k = kv.to_rust_string_lossy(scope);
                if k.eq_ignore_ascii_case("content-type") {
                    if let Some(v) = get_prop(scope, hdrs, &k).filter(|v| v.is_string()) {
                        return v.to_rust_string_lossy(scope);
                    }
                }
            }
        }
    }
    String::new()
}

fn mime_essence(raw: &str) -> String {
    raw.split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
}

pub(super) fn is_iframe_js_mime(raw: &str) -> bool {
    let e = mime_essence(raw);
    if e.is_empty() {
        return true;
    }
    matches!(
        e.as_str(),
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
    )
}

fn mark_module_fetch_error(scope: &mut v8::PinScope<'_, '_>, err: Local<'_, v8::Value>) {
    if let Ok(o) = Local::<v8::Object>::try_from(err) {
        let tr = v8::Boolean::new(scope, true);
        set_prop(scope, o, "_ditingModuleFetchError", tr.into());
    }
}

fn make_iframe_default_module_ns<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    default_val: Local<'_, v8::Value>,
) -> Local<'s, v8::Object> {
    let ns = get_prop(scope, global, "Object")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|oc| {
            let nv: Local<v8::Value> = v8::null(scope).into();
            call_method(scope, oc, "create", &[nv])
        })
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .unwrap_or_else(|| v8::Object::new(scope));
    set_prop(scope, ns, "default", default_val);
    let sym_tag = v8::Symbol::get_to_string_tag(scope);
    let mod_tag = v8_str(scope, "Module");
    let mut tag_desc = v8::PropertyDescriptor::new_from_value_writable(mod_tag.into(), false);
    tag_desc.set_enumerable(false);
    tag_desc.set_configurable(false);
    let _ = ns.define_property(scope, sym_tag.into(), &tag_desc);
    ns
}

fn resolve_iframe_typed_module<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    mod_type: &str,
    content_type: &str,
    body: &str,
    url: &str,
) -> Option<Local<'s, v8::Value>> {
    let pctor =
        get_prop(scope, global, "Promise").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let ess = mime_essence(content_type);
    let reject_fetch = |sc: &mut v8::PinScope<'s, '_>, msg: String| {
        let mv = v8_str(sc, &msg);
        let err = v8::Exception::type_error(sc, mv);
        mark_module_fetch_error(sc, err);
        call_method(sc, pctor, "reject", &[err])
    };
    let stripped = body.strip_prefix('\u{FEFF}').unwrap_or(body);
    match mod_type {
        "json" => {
            let ok_mime = ess == "application/json" || ess == "text/json" || ess.ends_with("+json");
            if !ok_mime {
                return reject_fetch(
                    scope,
                    format!("Failed to load JSON module {url}: MIME type ({ess}) is not JSON"),
                );
            }
            let parsed_res = {
                v8::tc_scope!(let tc, scope);
                let bs = v8_str(tc, stripped);
                let v = v8::json::parse(tc, bs);
                if tc.has_caught() {
                    let ex = tc.exception().unwrap_or_else(|| {
                        let m = v8_str(tc, "Failed to parse JSON module");
                        v8::Exception::syntax_error(tc, m)
                    });
                    tc.reset();
                    Err(ex)
                } else {
                    match v {
                        Some(val) => Ok(val),
                        None => {
                            let m = v8_str(tc, "Failed to parse JSON module");
                            Err(v8::Exception::syntax_error(tc, m))
                        }
                    }
                }
            };
            match parsed_res {
                Ok(val) => {
                    let ns = make_iframe_default_module_ns(scope, global, val);
                    call_method(scope, pctor, "resolve", &[ns.into()])
                }
                Err(ex) => call_method(scope, pctor, "reject", &[ex]),
            }
        }
        "css" => {
            if ess != "text/css" {
                return reject_fetch(
                    scope,
                    format!("Failed to load CSS module {url}: MIME type ({ess}) is not text/css"),
                );
            }
            let sheet_ctor = get_prop(scope, global, "CSSStyleSheet")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
            let sheet = sheet_ctor.new_instance(scope, &[])?;
            let bs = v8_str(scope, body);
            let _ = call_method(scope, sheet, "replaceSync", &[bs.into()]);
            let ns = make_iframe_default_module_ns(scope, global, sheet.into());
            call_method(scope, pctor, "resolve", &[ns.into()])
        }
        "text" => {
            let bs = v8_str(scope, stripped);
            let ns = make_iframe_default_module_ns(scope, global, bs.into());
            call_method(scope, pctor, "resolve", &[ns.into()])
        }
        _ => None,
    }
}

/// Kind 5 handler: `__worker_import(specifier, opts)` inside an iframe module.
pub(super) fn handle_iframe_mod_import(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ctx: Local<'_, v8::Array>,
    spec_arg: Local<'_, v8::Value>,
    opts_arg: Local<'_, v8::Value>,
    rv: &mut ReturnValue<v8::Value>,
) {
    let slot = ctx
        .get_index(scope, 1)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    let (Some(el), Some(seq), Some(doc), Some(win), Some(base_v)) = (
        ctx.get_index(scope, 2)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        ctx.get_index(scope, 3),
        ctx.get_index(scope, 4)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        ctx.get_index(scope, 5)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        ctx.get_index(scope, 6),
    ) else {
        return;
    };
    let cred_inc = ctx
        .get_index(scope, 7)
        .is_some_and(|v| v.boolean_value(scope));
    let raw_spec = spec_arg
        .to_string(scope)
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let (clean_spec, mod_type) = match extract_iframe_import_type(scope, &raw_spec, opts_arg) {
        Ok(pair) => pair,
        Err(msg) => {
            let mv = v8_str(scope, &msg);
            let err = v8::Exception::type_error(scope, mv);
            mark_module_fetch_error(scope, err);
            if let Some(p) = iframe_promise_reject(scope, global, err) {
                rv.set(p);
            }
            return;
        }
    };
    let base_u = base_v.to_rust_string_lossy(scope);
    let resolved = resolve_iframe_import_map_spec(scope, doc, &clean_spec, &base_u)
        .unwrap_or_else(|| resolve_iframe_module_url(&clean_spec, &base_u));
    let cache_k_s = format!("{mod_type}\0{resolved}");
    if let Some(mc) =
        get_prop(scope, win, "_iframeModCache").and_then(|v| Local::<v8::Map>::try_from(v).ok())
    {
        let rk = v8_str(scope, &cache_k_s);
        if mc.has(scope, rk.into()).unwrap_or(false) {
            if let Some(cached) = mc.get(scope, rk.into()) {
                rv.set(cached);
                return;
            }
        }
    }
    if resolved.to_ascii_lowercase().starts_with("data:") {
        let mime = resolved[5..]
            .split(',')
            .next()
            .and_then(|m| m.split(';').next())
            .unwrap_or("");
        let rv_s = v8_str(scope, &resolved);
        let decoded = {
            v8::tc_scope!(let tc, scope);
            call_global(tc, global, "_decodeDataScriptUrl", &[rv_s.into()])
        };
        if let Some(tv) = decoded.filter(|v| v.is_string()) {
            let code_s = tv.to_rust_string_lossy(scope);
            let p_opt = if mod_type != "js" {
                resolve_iframe_typed_module(scope, global, mod_type, mime, &code_s, &resolved)
            } else if is_iframe_js_mime(mime) {
                eval_module_in_frame(
                    scope,
                    global,
                    slot,
                    el,
                    doc,
                    win,
                    seq,
                    &resolved,
                    &code_s,
                    Some(&cache_k_s),
                    cred_inc,
                )
            } else {
                None
            };
            if let Some(p) = p_opt {
                rv.set(p);
                return;
            }
        }
        let msg = v8_str(scope, &format!("Failed to load iframe module: {resolved}"));
        let err = v8::Exception::type_error(scope, msg);
        mark_module_fetch_error(scope, err);
        if let Some(p) = iframe_promise_reject(scope, global, err) {
            rv.set(p);
        }
        return;
    }
    if resolved.to_ascii_lowercase().starts_with("blob:") {
        let (caller_origin, caller_part) = super::worker_d1m::context_partition_key(scope, global);
        let blob_opt = crate::worker_bridge::blob_registry_get_for_context(
            scope,
            &resolved,
            &caller_origin,
            &caller_part,
        )
        .map(|e| (String::from_utf8_lossy(&e.bytes).into_owned(), e.mime))
        .or_else(|| {
            let bo = get_prop(scope, global, "__blobObjs")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|m| get_prop(scope, m, &resolved))
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
            let bv = get_prop(scope, bo, "_bytes")?;
            let view = Local::<v8::ArrayBufferView>::try_from(bv).ok()?;
            let mut raw = vec![0u8; view.byte_length()];
            view.copy_contents(&mut raw);
            let mime = get_prop(scope, bo, "type")
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            Some((String::from_utf8_lossy(&raw).into_owned(), mime))
        });
        if let Some((code_s, mime)) = blob_opt {
            let p_opt = if mod_type != "js" {
                resolve_iframe_typed_module(scope, global, mod_type, &mime, &code_s, &resolved)
            } else if is_iframe_js_mime(&mime) {
                eval_module_in_frame(
                    scope,
                    global,
                    slot,
                    el,
                    doc,
                    win,
                    seq,
                    &resolved,
                    &code_s,
                    Some(&cache_k_s),
                    cred_inc,
                )
            } else {
                None
            };
            if let Some(p) = p_opt {
                rv.set(p);
                return;
            }
        }
    }
    let Some(ops) = ir_state(scope, global, slot)
        .and_then(|s| s.get_index(scope, 3))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .or_else(|| {
            get_prop(scope, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        })
    else {
        let msg = v8_str(scope, &format!("Failed to load iframe module: {resolved}"));
        let err = v8::Exception::type_error(scope, msg);
        mark_module_fetch_error(scope, err);
        if let Some(p) = iframe_promise_reject(scope, global, err) {
            rv.set(p);
        }
        return;
    };
    let orig_s = url::Url::parse(&base_u)
        .ok()
        .map(|u| u.origin().ascii_serialization())
        .unwrap_or_default();
    let abs_v = v8_str(scope, &resolved);
    let m = v8_str(scope, "GET");
    let h = v8_str(scope, "{}");
    let b = v8_str(scope, "");
    let orig_v = v8_str(scope, &orig_s);
    let mode = v8_str(scope, "cors");
    let cred = v8_str(scope, if cred_inc { "include" } else { "same-origin" });
    let refp = v8_str(scope, "\0about:client");
    let Some(fetch_p) = call_method(
        scope,
        ops,
        "op_fetch_url",
        &[
            abs_v.into(),
            m.into(),
            h.into(),
            b.into(),
            orig_v.into(),
            mode.into(),
            cred.into(),
            refp.into(),
        ],
    )
    .and_then(|v| Local::<v8::Object>::try_from(v).ok()) else {
        let msg = v8_str(scope, &format!("Failed to fetch iframe module: {resolved}"));
        let err = v8::Exception::type_error(scope, msg);
        mark_module_fetch_error(scope, err);
        if let Some(p) = iframe_promise_reject(scope, global, err) {
            rv.set(p);
        }
        return;
    };
    let dctx = v8::Array::new(scope, 9);
    let k7 = v8::Integer::new(scope, 7);
    let sv = v8::Integer::new(scope, slot);
    let mtv = v8_str(scope, mod_type);
    let cv = v8::Boolean::new(scope, cred_inc);
    dctx.set_index(scope, 0, k7.into());
    dctx.set_index(scope, 1, sv.into());
    dctx.set_index(scope, 2, el.into());
    dctx.set_index(scope, 3, seq);
    dctx.set_index(scope, 4, doc.into());
    dctx.set_index(scope, 5, win.into());
    dctx.set_index(scope, 6, abs_v.into());
    dctx.set_index(scope, 7, mtv.into());
    dctx.set_index(scope, 8, cv.into());
    let then_fn = mk_fn(scope, cb_run_srcdoc_cb, "", 1, dctx.into());
    if let Some(mod_p) = call_method(scope, fetch_p, "then", &[then_fn.into()]) {
        if let Some(mc) =
            get_prop(scope, win, "_iframeModCache").and_then(|v| Local::<v8::Map>::try_from(v).ok())
        {
            let ckv = v8_str(scope, &cache_k_s);
            let _ = mc.set(scope, ckv.into(), mod_p);
        }
        rv.set(mod_p);
    }
}

/// Kind 7 handler: fetched iframe module dependency response.
pub(super) fn handle_iframe_mod_dep_fetched(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ctx: Local<'_, v8::Array>,
    arg0: Local<'_, v8::Value>,
    rv: &mut ReturnValue<v8::Value>,
) {
    let slot = ctx
        .get_index(scope, 1)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    let (Some(el), Some(seq), Some(doc), Some(win), Some(url_v)) = (
        ctx.get_index(scope, 2)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        ctx.get_index(scope, 3),
        ctx.get_index(scope, 4)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        ctx.get_index(scope, 5)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        ctx.get_index(scope, 6),
    ) else {
        return;
    };
    let req_url = url_v.to_rust_string_lossy(scope);
    let mod_type = ctx
        .get_index(scope, 7)
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_else(|| "js".to_string());
    let cred_inc = ctx
        .get_index(scope, 8)
        .is_some_and(|v| v.boolean_value(scope));
    let fetched = {
        v8::tc_scope!(let tc, scope);
        arg0.to_string(tc)
            .and_then(|s| v8::json::parse(tc, s))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|p| {
                let st = get_prop(tc, p, "status")
                    .and_then(|v| v.int32_value(tc))
                    .unwrap_or(0);
                if (200..=299).contains(&st) {
                    let body = get_prop(tc, p, "body")
                        .filter(|v| v.is_string())
                        .map(|v| v.to_rust_string_lossy(tc))?;
                    let final_u = get_prop(tc, p, "url")
                        .filter(|v| v.is_string())
                        .map(|v| v.to_rust_string_lossy(tc))
                        .filter(|u| !u.is_empty())
                        .unwrap_or_else(|| req_url.clone());
                    let ct = extract_response_content_type(tc, p);
                    Some((body, final_u, ct))
                } else {
                    None
                }
            })
    };
    if let Some((body, final_u, ct)) = fetched {
        if mod_type != "js" {
            if let Some(p) =
                resolve_iframe_typed_module(scope, global, &mod_type, &ct, &body, &final_u)
            {
                rv.set(p);
                return;
            }
        } else if is_iframe_js_mime(&ct) {
            if let Some(p) = eval_module_in_frame(
                scope, global, slot, el, doc, win, seq, &final_u, &body, None, cred_inc,
            ) {
                rv.set(p);
                return;
            }
        }
    }
    let msg = v8_str(scope, &format!("Failed to load iframe module: {req_url}"));
    let err = v8::Exception::type_error(scope, msg);
    mark_module_fetch_error(scope, err);
    if let Some(p) = iframe_promise_reject(scope, global, err) {
        rv.set(p);
    }
}
