//! Native WebIDL `Headers` and `Headers Iterator` (Phase C3c-3).
//! Replaces `platform/headers.impl.js`.

use super::convert::{dom_string, fail, illegal_invocation};
use super::finalize::obj_helpers;
use super::finalize_window::{
    alloc_patch_slot, new_weak_map, read_patch_slot, wm_get, wm_set, RawCb,
};
use super::value_families::{
    build_iface, call_method, define_method_on, object_create, reflect_construct, require_args,
    require_new, seal_iface,
};
use v8::{
    FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, PropertyAttribute, ReturnValue,
};

pub(crate) fn headers_external_refs() -> [RawCb; 9] {
    [
        cb_headers_ctor,
        cb_headers_append,
        cb_headers_delete,
        cb_headers_get,
        cb_headers_get_set_cookie,
        cb_headers_has,
        cb_headers_set,
        cb_headers_iter_make,
        cb_headers_iter_next_or_foreach,
    ]
}

// headers_ctx layout (5 slots):
// 0: lists WeakMap (Headers -> Array of [lowercase_name, value] pairs)
// 1: guards WeakMap (Headers -> guard string)
// 2: iterState WeakMap (iter -> { list, index, kind, done })
// 3: HP (Headers.prototype)
// 4: IterProto

const ENUM_PRE: &str = "Failed to construct 'Headers'";

const FORBIDDEN_REQ: &[&str] = &[
    "accept-charset",
    "accept-encoding",
    "access-control-request-headers",
    "access-control-request-method",
    "connection",
    "content-length",
    "cookie",
    "cookie2",
    "date",
    "dnt",
    "expect",
    "host",
    "keep-alive",
    "origin",
    "referer",
    "set-cookie",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
    "via",
];

pub(crate) fn is_http_token(s: &str) -> bool {
    !s.is_empty()
        && s.bytes().all(|b| {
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
        })
}

pub(super) fn normalize_header_value(v: &str) -> &str {
    v.trim_matches(|c| matches!(c, '\t' | '\n' | '\r' | ' '))
}

fn byte_string_hdr(
    scope: &mut v8::PinScope<'_, '_>,
    v: Local<v8::Value>,
    pre: &str,
) -> Option<String> {
    let s = dom_string(scope, v, pre)?;
    if s.chars().any(|c| (c as u32) > 255) {
        fail(
            scope,
            "String contains non ISO-8859-1 code point.",
            Some(pre),
        );
        return None;
    }
    Some(s)
}

fn check_name(scope: &mut v8::PinScope<'_, '_>, n: &str, pre: &str) -> Option<String> {
    if !is_http_token(n) {
        fail(scope, "Invalid name", Some(pre));
        return None;
    }
    Some(n.to_ascii_lowercase())
}

fn check_value(scope: &mut v8::PinScope<'_, '_>, v: &str, pre: &str) -> Option<String> {
    let s = normalize_header_value(v);
    if s.bytes().any(|b| b == 0 || b == b'\r' || b == b'\n') {
        fail(scope, "Invalid value", Some(pre));
        return None;
    }
    Some(s.to_string())
}

fn is_forbidden_req(n: &str, v: &str) -> bool {
    if FORBIDDEN_REQ.contains(&n) || n.starts_with("proxy-") || n.starts_with("sec-") {
        return true;
    }
    if matches!(
        n,
        "x-http-method" | "x-http-method-override" | "x-method-override"
    ) {
        return v.split(',').any(|part| {
            let m = part.trim_matches(|c| matches!(c, '\t' | '\n' | '\r' | ' '));
            m.eq_ignore_ascii_case("CONNECT")
                || m.eq_ignore_ascii_case("TRACE")
                || m.eq_ignore_ascii_case("TRACK")
        });
    }
    false
}

fn has_cors_unsafe_byte(v: &str) -> bool {
    v.bytes().any(|b| {
        b <= 0x08
            || (0x0a..=0x1f).contains(&b)
            || b == 0x7f
            || matches!(
                b,
                b'"' | b'('
                    | b')'
                    | b':'
                    | b'<'
                    | b'>'
                    | b'?'
                    | b'@'
                    | b'['
                    | b'\\'
                    | b']'
                    | b'{'
                    | b'}'
            )
    })
}

pub(super) fn is_cors_safelisted_ct(v: &str) -> bool {
    if v.len() > 128 || has_cors_unsafe_byte(v) {
        return false;
    }
    let lo = v.to_ascii_lowercase();
    for prefix in [
        "application/x-www-form-urlencoded",
        "multipart/form-data",
        "text/plain",
    ] {
        if let Some(rest) = lo.strip_prefix(prefix) {
            let trimmed = rest.trim_start();
            if trimmed.is_empty() || trimmed.starts_with(';') {
                return true;
            }
        }
    }
    false
}

fn is_no_cors_safelisted(n: &str, v: &str) -> bool {
    if v.len() > 128 {
        return false;
    }
    match n {
        "accept" => !has_cors_unsafe_byte(v),
        "accept-language" | "content-language" => v.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b' ' | b'*' | b',' | b'-' | b'.' | b';' | b'=')
        }),
        "content-type" => is_cors_safelisted_ct(v),
        _ => false,
    }
}

fn is_blocked(guard: &str, n: &str, v: &str) -> bool {
    match guard {
        "request" => is_forbidden_req(n, v),
        "request-no-cors" => is_forbidden_req(n, v) || !is_no_cors_safelisted(n, v),
        "response" => n == "set-cookie" || n == "set-cookie2",
        _ => false,
    }
}

fn is_delete_blocked(guard: &str, n: &str) -> bool {
    match guard {
        "request" => is_forbidden_req(n, ""),
        "request-no-cors" => !matches!(
            n,
            "accept" | "accept-language" | "content-language" | "content-type" | "range"
        ),
        "response" => n == "set-cookie" || n == "set-cookie2",
        _ => false,
    }
}

fn append_guarded(
    scope: &mut v8::PinScope<'_, '_>,
    list: Local<v8::Array>,
    guard: &str,
    n: &str,
    v: &str,
    orig: &str,
) {
    if guard == "request-no-cors" {
        let entries = read_list(scope, list);
        let mut combined = String::new();
        let mut found = false;
        for (en, ev) in &entries {
            if en == n {
                if found {
                    combined.push_str(", ");
                }
                combined.push_str(ev);
                found = true;
            }
        }
        if found {
            combined.push_str(", ");
        }
        combined.push_str(v);
        if is_blocked(guard, n, &combined) {
            return;
        }
        list_push(scope, list, n, v, orig);
        return;
    }
    if !is_blocked(guard, n, v) {
        list_push(scope, list, n, v, orig);
    }
}

use super::v8_util::ctx_obj;

fn list_push(
    scope: &mut v8::PinScope<'_, '_>,
    list: Local<v8::Array>,
    n: &str,
    v: &str,
    orig: &str,
) {
    let pair = v8::Array::new(scope, 3);
    pair.set_index(scope, 0, v8::String::new(scope, n).unwrap().into());
    pair.set_index(scope, 1, v8::String::new(scope, v).unwrap().into());
    pair.set_index(scope, 2, v8::String::new(scope, orig).unwrap().into());
    let len = list.length();
    list.set_index(scope, len, pair.into());
}

fn read_list_full(
    scope: &mut v8::PinScope<'_, '_>,
    list: Local<v8::Array>,
) -> Vec<(String, String, String)> {
    let len = list.length();
    let mut out = Vec::with_capacity((len as usize).min(4_096));
    for i in 0..len {
        let Some(p) = list
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        else {
            continue;
        };
        let n = p
            .get_index(scope, 0)
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let v = p
            .get_index(scope, 1)
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let orig = p
            .get_index(scope, 2)
            .filter(|x| x.is_string())
            .map(|x| x.to_rust_string_lossy(scope))
            .unwrap_or_else(|| n.clone());
        out.push((n, v, orig));
    }
    out
}

fn read_list(scope: &mut v8::PinScope<'_, '_>, list: Local<v8::Array>) -> Vec<(String, String)> {
    read_list_full(scope, list)
        .into_iter()
        .map(|(n, v, _)| (n, v))
        .collect()
}

fn write_list_full(
    scope: &mut v8::PinScope<'_, '_>,
    list: Local<v8::Array>,
    entries: &[(String, String, String)],
) {
    let lk = v8::String::new(scope, "length").unwrap();
    let len_v: Local<v8::Value> =
        v8::Integer::new_from_unsigned(scope, entries.len() as u32).into();
    list.set(scope, lk.into(), len_v);
    for (i, (n, v, orig)) in entries.iter().enumerate() {
        let pair = v8::Array::new(scope, 3);
        pair.set_index(scope, 0, v8::String::new(scope, n).unwrap().into());
        pair.set_index(scope, 1, v8::String::new(scope, v).unwrap().into());
        pair.set_index(scope, 2, v8::String::new(scope, orig).unwrap().into());
        list.set_index(scope, i as u32, pair.into());
    }
}

fn headers_ctx_priv_key<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k = v8::String::new_from_one_byte(
        scope,
        b"diting:headers_ctx",
        v8::NewStringType::Internalized,
    )
    .unwrap();
    v8::Private::for_api(scope, Some(k))
}

/// Extract combined `(first_seen_original_name, value)` pairs from a native
/// `Headers` instance for wire transmission (preserving HTTP/1.1 casing).
pub(super) fn headers_wire_entries(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    h: Local<'_, v8::Object>,
) -> Option<Vec<(String, String)>> {
    let key = headers_ctx_priv_key(scope);
    let ctx = global
        .get_private(scope, key)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())?;
    let list = ctx_obj(scope, ctx, 0)
        .and_then(|wm| wm_get(scope, wm, h.into()))
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())?;
    let raw = read_list_full(scope, list);
    let mut order: Vec<String> = Vec::new();
    let mut orig_by_lower: std::collections::HashMap<String, String> =
        std::collections::HashMap::new();
    let mut vals_by_lower: std::collections::HashMap<String, Vec<String>> =
        std::collections::HashMap::new();
    for (lower, val, orig) in raw {
        if !orig_by_lower.contains_key(&lower) {
            order.push(lower.clone());
            orig_by_lower.insert(lower.clone(), orig);
        }
        vals_by_lower.entry(lower).or_default().push(val);
    }
    let mut out = Vec::with_capacity(order.len());
    for lower in order {
        let orig = orig_by_lower
            .remove(&lower)
            .unwrap_or_else(|| lower.clone());
        let vals = vals_by_lower.remove(&lower).unwrap_or_default();
        out.push((orig, vals.join(", ")));
    }
    Some(out)
}

fn sorted_view(entries: &[(String, String)]) -> Vec<(String, String)> {
    let mut names: Vec<&str> = Vec::new();
    for (n, _) in entries {
        if !names.contains(&n.as_str()) {
            names.push(n.as_str());
        }
    }
    names.sort_unstable();
    let mut out = Vec::new();
    for n in names {
        if n == "set-cookie" {
            for (en, ev) in entries {
                if en == n {
                    out.push((en.clone(), ev.clone()));
                }
            }
        } else {
            let mut joined = String::new();
            let mut first = true;
            for (en, ev) in entries {
                if en == n {
                    if !first {
                        joined.push_str(", ");
                    }
                    joined.push_str(ev);
                    first = false;
                }
            }
            out.push((n.to_string(), joined));
        }
    }
    out
}

fn guard_of(
    scope: &mut v8::PinScope<'_, '_>,
    ctx: Local<v8::Array>,
    h: Local<v8::Value>,
) -> String {
    ctx_obj(scope, ctx, 1)
        .and_then(|wm| wm_get(scope, wm, h))
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_else(|| "none".to_string())
}

fn check_not_immutable(
    scope: &mut v8::PinScope<'_, '_>,
    ctx: Local<v8::Array>,
    h: Local<v8::Value>,
    method: &str,
) -> bool {
    if guard_of(scope, ctx, h) == "immutable" {
        fail(
            scope,
            "Headers are immutable",
            Some(&format!("Failed to execute '{method}' on 'Headers'")),
        );
        return false;
    }
    true
}

fn get_list<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ctx: Local<'_, v8::Array>,
    this: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Array>> {
    if this.is_object() {
        if let Some(arr) = ctx_obj(scope, ctx, 0)
            .and_then(|wm| wm_get(scope, wm, this))
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        {
            return Some(arr);
        }
    }
    illegal_invocation(scope);
    None
}

fn fill_headers(
    scope: &mut v8::PinScope<'_, '_>,
    list: Local<v8::Array>,
    init: Local<v8::Value>,
    pre: &str,
    guard: &str,
) -> bool {
    if init.is_undefined() {
        return true;
    }
    let not_msg =
        "The provided value is not of type '(record<ByteString, ByteString> or sequence<sequence<ByteString>>)'.";
    if init.is_null() || (!init.is_object() && !init.is_function()) {
        fail(scope, not_msg, Some(pre));
        return false;
    }
    let Ok(init_obj) = Local::<v8::Object>::try_from(init) else {
        fail(scope, not_msg, Some(pre));
        return false;
    };
    let global = scope.get_current_context().global(scope);
    let sym_iter: Local<v8::Value> = v8::Symbol::get_iterator(scope).into();
    // If `init` is a native `Headers` instance with unpatched `[Symbol.iterator]`,
    // copy directly from its backing list so original header name casing survives.
    let hctx_pk = headers_ctx_priv_key(scope);
    if let Some(ctx) = global
        .get_private(scope, hctx_pk)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        if let Some(src_list) = ctx_obj(scope, ctx, 0)
            .and_then(|wm| wm_get(scope, wm, init))
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        {
            let default_iter = ctx_obj(scope, ctx, 3).and_then(|hp| hp.get(scope, sym_iter));
            let cur_iter = init_obj.get(scope, sym_iter);
            if let (Some(di), Some(ci)) = (default_iter, cur_iter) {
                if di.strict_equals(ci) {
                    for (n, v, orig) in read_list_full(scope, src_list) {
                        append_guarded(scope, list, guard, &n, &v, &orig);
                    }
                    return true;
                }
            }
        }
    }
    let Some(iter_prop) = init_obj.get(scope, sym_iter) else {
        return false;
    };
    if iter_prop.is_function() {
        let Ok(iter_fn) = Local::<v8::Function>::try_from(iter_prop) else {
            return false;
        };
        let Some(iter_v) = iter_fn.call(scope, init_obj.into(), &[]) else {
            return false;
        };
        let Ok(iter_o) = Local::<v8::Object>::try_from(iter_v) else {
            return false;
        };
        let dk = v8::String::new(scope, "done").unwrap();
        let vk = v8::String::new(scope, "value").unwrap();
        const MAX_HEADER_ENTRIES: usize = 65_536;
        let mut steps = 0usize;
        loop {
            if (steps & 1023) == 1023 && scope.is_execution_terminating() {
                return false;
            }
            if steps >= MAX_HEADER_ENTRIES {
                super::convert::throw_range_error(
                    scope,
                    "Headers sequence length exceeds maximum supported limit.",
                );
                return false;
            }
            steps += 1;
            let Some(next_fn_v) = super::blob_form_d1e::get_prop(scope, iter_o, "next") else {
                return false;
            };
            let Ok(next_fn) = Local::<v8::Function>::try_from(next_fn_v) else {
                fail(scope, "Iterator next is not callable.", Some(pre));
                return false;
            };
            let Some(step_v) = next_fn.call(scope, iter_o.into(), &[]) else {
                return false;
            };
            let Ok(step) = Local::<v8::Object>::try_from(step_v) else {
                fail(scope, "Iterator result is not an object.", Some(pre));
                return false;
            };
            if step
                .get(scope, dk.into())
                .map(|v| v.boolean_value(scope))
                .unwrap_or(false)
            {
                break;
            }
            let Some(pair) = step.get(scope, vk.into()) else {
                return false;
            };
            let pair_ok = pair.is_object()
                && Local::<v8::Object>::try_from(pair)
                    .ok()
                    .and_then(|po| po.get(scope, sym_iter))
                    .map(|f| f.is_function())
                    .unwrap_or(false);
            if !pair_ok {
                fail(
                    scope,
                    "The provided value cannot be converted to a sequence.",
                    Some(pre),
                );
                return false;
            }
            // A header entry tuple must have 2 elements; cap iteration so an
            // infinite inner iterator stops cleanly while any finite wrong-length
            // tuple still throws TypeError("Invalid value") per WebIDL.
            let Some(p) = super::blob_form_d1e::collect_iterable_capped(scope, pair, 1024) else {
                return false;
            };
            if p.len() != 2 {
                fail(scope, "Invalid value", Some(pre));
                return false;
            }
            let Some(ns) = byte_string_hdr(scope, p[0], pre) else {
                return false;
            };
            let Some(n) = check_name(scope, &ns, pre) else {
                return false;
            };
            let Some(vs) = byte_string_hdr(scope, p[1], pre) else {
                return false;
            };
            let Some(v) = check_value(scope, &vs, pre) else {
                return false;
            };
            append_guarded(scope, list, guard, &n, &v, &ns);
        }
        return true;
    }

    // Record path: Reflect.ownKeys(init) + enumerable check
    let global = scope.get_current_context().global(scope);
    let rk = v8::String::new(scope, "Reflect").unwrap();
    let Some(refl) = global
        .get(scope, rk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return false;
    };
    let Some(h) = obj_helpers(scope, global) else {
        return false;
    };
    let Some(keys) = call_method(scope, refl, "ownKeys", &[init])
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return false;
    };
    let ek = v8::String::new(scope, "enumerable").unwrap();
    for i in 0..keys.length() {
        let Some(k) = keys.get_index(scope, i) else {
            continue;
        };
        let Some(desc_v) = h.gopd.call(scope, h.object.into(), &[init, k]) else {
            return false;
        };
        let is_enum = Local::<v8::Object>::try_from(desc_v)
            .ok()
            .and_then(|d| d.get(scope, ek.into()))
            .map(|v| v.boolean_value(scope))
            .unwrap_or(false);
        if !is_enum {
            continue;
        }
        let Some(ns) = byte_string_hdr(scope, k, pre) else {
            return false;
        };
        let Some(n) = check_name(scope, &ns, pre) else {
            return false;
        };
        let Some(raw_v) = init_obj.get(scope, k) else {
            return false;
        };
        let Some(vs) = byte_string_hdr(scope, raw_v, pre) else {
            return false;
        };
        let Some(v) = check_value(scope, &vs, pre) else {
            return false;
        };
        append_guarded(scope, list, guard, &n, &v, &ns);
    }
    true
}

// ---------------------------------------------------------------------------
// Internal Rust API for fetchapi_api.rs
// ---------------------------------------------------------------------------

pub(super) fn headers_make<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    hctx: Local<'_, v8::Array>,
    init: Local<'_, v8::Value>,
    guard: &str,
    pre: &str,
) -> Option<Local<'s, v8::Object>> {
    let list = v8::Array::new(scope, 0);
    if !fill_headers(scope, list, init, pre, guard) {
        return None;
    }
    let hp = ctx_obj(scope, hctx, 3)?;
    let h = object_create(scope, hp)?;
    let lists_wm = ctx_obj(scope, hctx, 0)?;
    let guards_wm = ctx_obj(scope, hctx, 1)?;
    wm_set(scope, lists_wm, h.into(), list.into());
    let g_js: Local<v8::Value> = v8::String::new(scope, guard).unwrap().into();
    wm_set(scope, guards_wm, h.into(), g_js);
    Some(h)
}

pub(super) fn headers_has_raw(
    scope: &mut v8::PinScope<'_, '_>,
    hctx: Local<v8::Array>,
    h: Local<v8::Object>,
    name: &str,
) -> bool {
    let Some(list) = ctx_obj(scope, hctx, 0)
        .and_then(|wm| wm_get(scope, wm, h.into()))
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return false;
    };
    read_list(scope, list).iter().any(|(n, _)| n == name)
}

pub(super) fn headers_get_raw(
    scope: &mut v8::PinScope<'_, '_>,
    hctx: Local<v8::Array>,
    h: Local<v8::Object>,
    name: &str,
) -> Option<String> {
    let list = ctx_obj(scope, hctx, 0)
        .and_then(|wm| wm_get(scope, wm, h.into()))
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())?;
    let vals: Vec<String> = read_list(scope, list)
        .into_iter()
        .filter(|(n, _)| n == name)
        .map(|(_, v)| v)
        .collect();
    (!vals.is_empty()).then(|| vals.join(", "))
}

pub(super) fn headers_add_raw(
    scope: &mut v8::PinScope<'_, '_>,
    hctx: Local<v8::Array>,
    h: Local<v8::Object>,
    name: &str,
    value: &str,
) {
    if let Some(list) = ctx_obj(scope, hctx, 0)
        .and_then(|wm| wm_get(scope, wm, h.into()))
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        list_push(scope, list, &name.to_ascii_lowercase(), value, name);
    }
}

pub(super) fn headers_copy<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    hctx: Local<'_, v8::Array>,
    h: Local<'_, v8::Object>,
    guard: Option<&str>,
) -> Option<Local<'s, v8::Object>> {
    let src_list = ctx_obj(scope, hctx, 0)
        .and_then(|wm| wm_get(scope, wm, h.into()))
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())?;
    let entries = read_list_full(scope, src_list);
    let dst_list = v8::Array::new(scope, 0);
    let g_str = match guard {
        Some(g) => g.to_string(),
        None => guard_of(scope, hctx, h.into()),
    };
    if guard.is_some() {
        for (n, v, orig) in &entries {
            append_guarded(scope, dst_list, &g_str, n, v, orig);
        }
    } else {
        write_list_full(scope, dst_list, &entries);
    }
    let hp = ctx_obj(scope, hctx, 3)?;
    let c = object_create(scope, hp)?;
    let lists_wm = ctx_obj(scope, hctx, 0)?;
    let guards_wm = ctx_obj(scope, hctx, 1)?;
    wm_set(scope, lists_wm, c.into(), dst_list.into());
    let g_js: Local<v8::Value> = v8::String::new(scope, &g_str).unwrap().into();
    wm_set(scope, guards_wm, c.into(), g_js);
    Some(c)
}

pub(super) fn headers_add_lenient(
    scope: &mut v8::PinScope<'_, '_>,
    hctx: Local<v8::Array>,
    h: Local<v8::Object>,
    name: &str,
    value: &str,
) {
    let n = name.to_ascii_lowercase();
    if !is_http_token(&n) {
        return;
    }
    let v = normalize_header_value(value);
    if v.bytes().any(|b| b == 0 || b == b'\r' || b == b'\n') {
        return;
    }
    let g = guard_of(scope, hctx, h.into());
    if is_blocked(&g, &n, v) {
        return;
    }
    headers_add_raw(scope, hctx, h, &n, v);
}

pub(super) fn headers_set_guard(
    scope: &mut v8::PinScope<'_, '_>,
    hctx: Local<v8::Array>,
    h: Local<v8::Object>,
    guard: &str,
) {
    if let Some(guards_wm) = ctx_obj(scope, hctx, 1) {
        let g_js: Local<v8::Value> = v8::String::new(scope, guard).unwrap().into();
        wm_set(scope, guards_wm, h.into(), g_js);
    }
}

// ---------------------------------------------------------------------------
// Callbacks
// ---------------------------------------------------------------------------

unsafe extern "C" fn cb_headers_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if !require_new(scope, &args, ENUM_PRE) {
        return;
    }
    let Some(ctx) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let list = v8::Array::new(scope, 0);
    if !fill_headers(scope, list, args.get(0), ENUM_PRE, "none") {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let Some(h) = reflect_construct(scope, global, "Object", &[], args.new_target()) else {
        return;
    };
    if let Some(wm) = ctx_obj(scope, ctx, 0) {
        wm_set(scope, wm, h, list.into());
    }
    ReturnValue::from_function_callback_info(info).set(h);
}

unsafe extern "C" fn cb_headers_append(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(ctx) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let this_v: Local<v8::Value> = args.this().into();
    let Some(list) = get_list(scope, ctx, this_v) else {
        return;
    };
    let pre = "Failed to execute 'append' on 'Headers'";
    if !require_args(scope, args.length(), 2, pre) {
        return;
    }
    let Some(ns) = byte_string_hdr(scope, args.get(0), pre) else {
        return;
    };
    let Some(n) = check_name(scope, &ns, pre) else {
        return;
    };
    let Some(vs) = byte_string_hdr(scope, args.get(1), pre) else {
        return;
    };
    let Some(v) = check_value(scope, &vs, pre) else {
        return;
    };
    if !check_not_immutable(scope, ctx, this_v, "append") {
        return;
    }
    let g = guard_of(scope, ctx, this_v);
    append_guarded(scope, list, &g, &n, &v, &ns);
}

unsafe extern "C" fn cb_headers_delete(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(ctx) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let this_v: Local<v8::Value> = args.this().into();
    let Some(list) = get_list(scope, ctx, this_v) else {
        return;
    };
    let pre = "Failed to execute 'delete' on 'Headers'";
    if !require_args(scope, args.length(), 1, pre) {
        return;
    }
    let Some(ns) = byte_string_hdr(scope, args.get(0), pre) else {
        return;
    };
    let Some(n) = check_name(scope, &ns, pre) else {
        return;
    };
    if !check_not_immutable(scope, ctx, this_v, "delete") {
        return;
    }
    let g = guard_of(scope, ctx, this_v);
    if is_delete_blocked(&g, &n) {
        return;
    }
    let mut entries = read_list_full(scope, list);
    entries.retain(|(en, _, _)| en != &n);
    write_list_full(scope, list, &entries);
}

unsafe extern "C" fn cb_headers_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let Some(ctx) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(list) = get_list(scope, ctx, args.this().into()) else {
        return;
    };
    let pre = "Failed to execute 'get' on 'Headers'";
    if !require_args(scope, args.length(), 1, pre) {
        return;
    }
    let Some(ns) = byte_string_hdr(scope, args.get(0), pre) else {
        return;
    };
    let Some(n) = check_name(scope, &ns, pre) else {
        return;
    };
    let vs: Vec<String> = read_list(scope, list)
        .into_iter()
        .filter(|(en, _)| en == &n)
        .map(|(_, v)| v)
        .collect();
    if vs.is_empty() {
        rv.set(v8::null(scope).into());
    } else {
        let joined = vs.join(", ");
        rv.set(v8::String::new(scope, &joined).unwrap().into());
    }
}

unsafe extern "C" fn cb_headers_get_set_cookie(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(ctx) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(list) = get_list(scope, ctx, args.this().into()) else {
        return;
    };
    let out = v8::Array::new(scope, 0);
    let mut idx = 0u32;
    for (n, v) in read_list(scope, list) {
        if n == "set-cookie" {
            out.set_index(scope, idx, v8::String::new(scope, &v).unwrap().into());
            idx += 1;
        }
    }
    ReturnValue::from_function_callback_info(info).set(out.into());
}

unsafe extern "C" fn cb_headers_has(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(ctx) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(list) = get_list(scope, ctx, args.this().into()) else {
        return;
    };
    let pre = "Failed to execute 'has' on 'Headers'";
    if !require_args(scope, args.length(), 1, pre) {
        return;
    }
    let Some(ns) = byte_string_hdr(scope, args.get(0), pre) else {
        return;
    };
    let Some(n) = check_name(scope, &ns, pre) else {
        return;
    };
    let found = read_list(scope, list).iter().any(|(en, _)| en == &n);
    ReturnValue::from_function_callback_info(info).set(v8::Boolean::new(scope, found).into());
}

unsafe extern "C" fn cb_headers_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(ctx) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let this_v: Local<v8::Value> = args.this().into();
    let Some(list) = get_list(scope, ctx, this_v) else {
        return;
    };
    let pre = "Failed to execute 'set' on 'Headers'";
    if !require_args(scope, args.length(), 2, pre) {
        return;
    }
    let Some(ns) = byte_string_hdr(scope, args.get(0), pre) else {
        return;
    };
    let Some(n) = check_name(scope, &ns, pre) else {
        return;
    };
    let Some(vs) = byte_string_hdr(scope, args.get(1), pre) else {
        return;
    };
    let Some(v) = check_value(scope, &vs, pre) else {
        return;
    };
    if !check_not_immutable(scope, ctx, this_v, "set") {
        return;
    }
    let g = guard_of(scope, ctx, this_v);
    if is_blocked(&g, &n, &v) {
        return;
    }
    let mut entries = read_list_full(scope, list);
    if let Some(first) = entries.iter().position(|(en, _, _)| en == &n) {
        entries[first].1 = v;
        let mut i = entries.len();
        while i > first + 1 {
            i -= 1;
            if entries[i].0 == n {
                entries.remove(i);
            }
        }
        write_list_full(scope, list, &entries);
    } else {
        list_push(scope, list, &n, &v, &ns);
    }
}

/// Tag 0: entries, 1: keys, 2: values.
unsafe extern "C" fn cb_headers_iter_make(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(pair) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let tag = pair
        .get_index(scope, 0)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let Some(ctx) = pair
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(list) = get_list(scope, ctx, args.this().into()) else {
        return;
    };
    let Some(iter_proto) = ctx_obj(scope, ctx, 4) else {
        return;
    };
    let Some(it) = object_create(scope, iter_proto) else {
        return;
    };
    let st = v8::Object::new(scope);
    let lk = v8::String::new(scope, "list").unwrap();
    let ik = v8::String::new(scope, "index").unwrap();
    let kk = v8::String::new(scope, "kind").unwrap();
    let dk = v8::String::new(scope, "done").unwrap();
    st.set(scope, lk.into(), list.into());
    let zero: Local<v8::Value> = v8::Integer::new(scope, 0).into();
    let kind_v: Local<v8::Value> = v8::Integer::new(scope, tag).into();
    let fv: Local<v8::Value> = v8::Boolean::new(scope, false).into();
    st.set(scope, ik.into(), zero);
    st.set(scope, kk.into(), kind_v);
    st.set(scope, dk.into(), fv);
    if let Some(wm) = ctx_obj(scope, ctx, 2) {
        wm_set(scope, wm, it.into(), st.into());
    }
    ReturnValue::from_function_callback_info(info).set(it.into());
}

/// Tag 0: Headers Iterator.prototype.next, Tag 1: Headers.prototype.forEach.
unsafe extern "C" fn cb_headers_iter_next_or_foreach(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let Some(pair) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let tag = pair
        .get_index(scope, 0)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let Some(ctx) = pair
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };

    if tag == 1 {
        let Some(list) = get_list(scope, ctx, args.this().into()) else {
            return;
        };
        let pre = "Failed to execute 'forEach' on 'Headers'";
        if !require_args(scope, args.length(), 1, pre) {
            return;
        }
        let cb_v = args.get(0);
        let Ok(cb) = Local::<v8::Function>::try_from(cb_v) else {
            fail(scope, "parameter 1 is not of type 'Function'.", Some(pre));
            return;
        };
        let this_arg = args.get(1);
        let mut i = 0usize;
        loop {
            let entries = read_list(scope, list);
            let view = sorted_view(&entries);
            if i >= view.len() {
                break;
            }
            let (ref n, ref v) = view[i];
            let v_js: Local<v8::Value> = v8::String::new(scope, v).unwrap().into();
            let n_js: Local<v8::Value> = v8::String::new(scope, n).unwrap().into();
            if cb
                .call(scope, this_arg, &[v_js, n_js, args.this().into()])
                .is_none()
            {
                return;
            }
            i += 1;
        }
        return;
    }

    // Iterator next()
    let this_v: Local<v8::Value> = args.this().into();
    let Some(s) = this_v
        .is_object()
        .then(|| ctx_obj(scope, ctx, 2))
        .flatten()
        .and_then(|wm| wm_get(scope, wm, this_v))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let dk = v8::String::new(scope, "done").unwrap();
    let vk = v8::String::new(scope, "value").unwrap();
    fn make_res<'s>(
        sc: &mut v8::PinScope<'s, '_>,
        vk: Local<'_, v8::String>,
        dk: Local<'_, v8::String>,
        val: Local<'_, v8::Value>,
        done: bool,
    ) -> Local<'s, v8::Object> {
        let o = v8::Object::new(sc);
        let bv: Local<v8::Value> = v8::Boolean::new(sc, done).into();
        o.set(sc, vk.into(), val);
        o.set(sc, dk.into(), bv);
        o
    }
    if s.get(scope, dk.into())
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false)
    {
        let u: Local<v8::Value> = v8::undefined(scope).into();
        let o = make_res(scope, vk, dk, u, true);
        rv.set(o.into());
        return;
    }
    let lk = v8::String::new(scope, "list").unwrap();
    let ik = v8::String::new(scope, "index").unwrap();
    let kk = v8::String::new(scope, "kind").unwrap();
    let Some(list) = s
        .get(scope, lk.into())
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let idx = s
        .get(scope, ik.into())
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0) as usize;
    let entries = read_list(scope, list);
    let view = sorted_view(&entries);
    if idx >= view.len() {
        let tv: Local<v8::Value> = v8::Boolean::new(scope, true).into();
        s.set(scope, dk.into(), tv);
        let u: Local<v8::Value> = v8::undefined(scope).into();
        let o = make_res(scope, vk, dk, u, true);
        rv.set(o.into());
        return;
    }
    let next_i: Local<v8::Value> = v8::Integer::new_from_unsigned(scope, (idx + 1) as u32).into();
    s.set(scope, ik.into(), next_i);
    let kind = s
        .get(scope, kk.into())
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let (ref n, ref v) = view[idx];
    let out_val: Local<v8::Value> = match kind {
        1 => v8::String::new(scope, n).unwrap().into(),
        2 => v8::String::new(scope, v).unwrap().into(),
        _ => {
            let pair = v8::Array::new(scope, 2);
            pair.set_index(scope, 0, v8::String::new(scope, n).unwrap().into());
            pair.set_index(scope, 1, v8::String::new(scope, v).unwrap().into());
            pair.into()
        }
    };
    let o = make_res(scope, vk, dk, out_val, false);
    rv.set(o.into());
}

// ---------------------------------------------------------------------------
// Installer
// ---------------------------------------------------------------------------

pub(super) fn install_headers_api<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Array>> {
    let _ = obj_helpers(scope, global)?;
    let lists_wm = new_weak_map(scope, global)?;
    let guards_wm = new_weak_map(scope, global)?;
    let iter_wm = new_weak_map(scope, global)?;

    let ctx = v8::Array::new(scope, 5);
    ctx.set_index(scope, 0, lists_wm.into());
    ctx.set_index(scope, 1, guards_wm.into());
    ctx.set_index(scope, 2, iter_wm.into());
    let ctx_slot = alloc_patch_slot(scope, global, ctx.into());
    let hkey = headers_ctx_priv_key(scope);
    let _ = global.set_private(scope, hkey, ctx.into());

    let (hdr_ctor, hp) = build_iface(scope, global, "Headers", 0, cb_headers_ctor, Some(ctx_slot))?;
    ctx.set_index(scope, 3, hp.into());

    // Build IterProto inheriting from %IteratorPrototype%
    let empty_arr = v8::Array::new(scope, 0);
    let sym_iter: Local<v8::Value> = v8::Symbol::get_iterator(scope).into();
    let iter_proto_base = empty_arr
        .get(scope, sym_iter)
        .and_then(|f| Local::<v8::Function>::try_from(f).ok())
        .and_then(|f| f.call(scope, empty_arr.into(), &[]))
        .and_then(|it| Local::<v8::Object>::try_from(it).ok())
        .and_then(|it| it.get_prototype(scope))
        .and_then(|p| Local::<v8::Object>::try_from(p).ok())
        .and_then(|p| p.get_prototype(scope))
        .and_then(|p| Local::<v8::Object>::try_from(p).ok());
    let iter_proto = match iter_proto_base {
        Some(base) => object_create(scope, base)?,
        None => v8::Object::new(scope),
    };
    let next_pair = v8::Array::new(scope, 2);
    next_pair.set_index(scope, 0, v8::Integer::new(scope, 0).into());
    next_pair.set_index(scope, 1, ctx.into());
    let next_slot = alloc_patch_slot(scope, global, next_pair.into());
    define_method_on(
        scope,
        iter_proto,
        "next",
        0,
        cb_headers_iter_next_or_foreach,
        Some(next_slot),
    );
    let tag_sym: Local<Name> = v8::Symbol::get_to_string_tag(scope).into();
    let tag_s: Local<v8::Value> = v8::String::new(scope, "Headers Iterator").unwrap().into();
    let _ = iter_proto.define_own_property(
        scope,
        tag_sym,
        tag_s,
        PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
    );
    ctx.set_index(scope, 4, iter_proto.into());

    define_method_on(scope, hp, "append", 2, cb_headers_append, Some(ctx_slot));
    define_method_on(scope, hp, "delete", 1, cb_headers_delete, Some(ctx_slot));
    define_method_on(scope, hp, "get", 1, cb_headers_get, Some(ctx_slot));
    define_method_on(
        scope,
        hp,
        "getSetCookie",
        0,
        cb_headers_get_set_cookie,
        Some(ctx_slot),
    );
    define_method_on(scope, hp, "has", 1, cb_headers_has, Some(ctx_slot));
    define_method_on(scope, hp, "set", 2, cb_headers_set, Some(ctx_slot));

    let def_iter = |sc: &mut v8::PinScope<'_, '_>, name: &str, tag: i32| {
        let p = v8::Array::new(sc, 2);
        p.set_index(sc, 0, v8::Integer::new(sc, tag).into());
        p.set_index(sc, 1, ctx.into());
        let sl = alloc_patch_slot(sc, global, p.into());
        define_method_on(sc, hp, name, 0, cb_headers_iter_make, Some(sl));
    };
    def_iter(scope, "entries", 0);
    {
        let p = v8::Array::new(scope, 2);
        p.set_index(scope, 0, v8::Integer::new(scope, 1).into());
        p.set_index(scope, 1, ctx.into());
        let sl = alloc_patch_slot(scope, global, p.into());
        define_method_on(
            scope,
            hp,
            "forEach",
            1,
            cb_headers_iter_next_or_foreach,
            Some(sl),
        );
    }
    def_iter(scope, "keys", 1);
    def_iter(scope, "values", 2);
    seal_iface(scope, hdr_ctor, hp);

    // HP[Symbol.iterator] = HP.entries
    let ek = v8::String::new(scope, "entries").unwrap();
    if let Some(entries_fn) = hp.get(scope, ek.into()) {
        let sym_i: Local<Name> = v8::Symbol::get_iterator(scope).into();
        let _ = hp.define_own_property(scope, sym_i, entries_fn, PropertyAttribute::DONT_ENUM);
    }

    Some(ctx)
}
