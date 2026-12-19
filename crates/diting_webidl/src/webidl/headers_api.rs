//! Native WebIDL `Headers` and `Headers Iterator` backed by `NativeArena<T>`
//! (Wave 9B: zero `WeakMap`s, zero nested V8 array marshaling, declarative
//! method binding via `webidl_methods!`).

use crate::arena::{get_arena_handle, set_arena_handle, ArenaHandle};
use crate::realm_state::{ensure_realm_from_scope, realm_from_scope};

use super::convert::{dom_string, fail, illegal_invocation};
use super::finalize::obj_helpers;
use super::finalize_window::{alloc_patch_slot, read_patch_slot};
use super::v8_util::{as_arr, as_fn, as_obj, ctx_obj, idx_arr, idx_i32, istr, webidl_cb};
use super::value_families::{
    build_iface, call_method, define_method_on, object_create, reflect_construct, require_args,
    require_new, seal_iface,
};
use v8::{Local, Name, PropertyAttribute};

crate::webidl::v8_util::ext_refs!(=>
    cb_headers_ctor, cb_headers_append, cb_headers_delete, cb_headers_get,
    cb_headers_get_set_cookie, cb_headers_has, cb_headers_set, cb_headers_iter_make,
    cb_headers_iter_next_or_foreach,
);

// hctx layout (2 slots, zero WeakMaps):
// 0: HP (Headers.prototype)
// 1: IterProto (Headers Iterator prototype)
const HCTX_HP: u32 = 0;
const HCTX_ITER_PROTO: u32 = 1;

const ENUM_PRE: &str = "Failed to construct 'Headers'";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(crate) enum HeaderGuard {
    #[default]
    None,
    Immutable,
    Request,
    RequestNoCors,
    Response,
}

impl HeaderGuard {
    fn from_str(s: &str) -> Self {
        match s {
            "immutable" => Self::Immutable,
            "request" => Self::Request,
            "request-no-cors" => Self::RequestNoCors,
            "response" => Self::Response,
            _ => Self::None,
        }
    }
}

/// Native Rust backing state for a `Headers` instance.
#[derive(Clone, Debug, Default)]
pub(crate) struct HeadersState {
    /// `(lowercase_name, normalized_value, original_casing_name)`
    pub(crate) entries: Vec<(String, String, String)>,
    pub(crate) guard: HeaderGuard,
}

/// Native Rust backing state for a `Headers Iterator` instance.
#[derive(Clone, Copy, Debug)]
pub(crate) struct HeadersIterState {
    pub(crate) headers: ArenaHandle,
    pub(crate) index: usize,
    pub(crate) kind: u8,
    pub(crate) done: bool,
}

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
    for ch in s.chars() {
        if (ch as u32) > 0xFF {
            fail(
                scope,
                "String contains non ISO-8859-1 code point.",
                Some(pre),
            );
            return None;
        }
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
    let norm = normalize_header_value(v);
    if norm.bytes().any(|b| b == 0 || b == b'\r' || b == b'\n') {
        fail(scope, "Invalid value", Some(pre));
        return None;
    }
    Some(norm.to_string())
}

fn is_forbidden_req(n: &str, v: &str) -> bool {
    if FORBIDDEN_REQ.contains(&n) || n.starts_with("proxy-") || n.starts_with("sec-") {
        return true;
    }
    if matches!(
        n,
        "x-http-method" | "x-http-method-override" | "x-method-override"
    ) {
        for part in v.split(',') {
            let m = part.trim().to_ascii_uppercase();
            if matches!(m.as_str(), "CONNECT" | "TRACE" | "TRACK") {
                return true;
            }
        }
    }
    false
}

fn has_cors_unsafe_byte(v: &str) -> bool {
    v.bytes().any(|b| {
        (b < 0x20 && b != 0x09)
            || b == 0x7F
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
    let trimmed = v.trim();
    let essence = trimmed
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    matches!(
        essence.as_str(),
        "application/x-www-form-urlencoded" | "multipart/form-data" | "text/plain"
    )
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
        "range" => v.starts_with("bytes=") && !has_cors_unsafe_byte(v),
        _ => false,
    }
}

fn is_blocked(guard: HeaderGuard, n: &str, v: &str) -> bool {
    match guard {
        HeaderGuard::Request => is_forbidden_req(n, v),
        HeaderGuard::RequestNoCors => !is_no_cors_safelisted(n, v),
        HeaderGuard::Response => n == "set-cookie" || n == "set-cookie2",
        _ => false,
    }
}

fn is_delete_blocked(guard: HeaderGuard, n: &str) -> bool {
    match guard {
        HeaderGuard::Request => is_forbidden_req(n, ""),
        HeaderGuard::RequestNoCors => !matches!(
            n,
            "accept" | "accept-language" | "content-language" | "content-type" | "range"
        ),
        HeaderGuard::Response => n == "set-cookie" || n == "set-cookie2",
        _ => false,
    }
}

fn append_guarded_vec(
    entries: &mut Vec<(String, String, String)>,
    guard: HeaderGuard,
    n: &str,
    v: &str,
    orig: &str,
) {
    if guard == HeaderGuard::RequestNoCors {
        let mut combined = String::new();
        let mut found = false;
        for (en, ev, _) in entries.iter() {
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
        entries.push((n.to_string(), v.to_string(), orig.to_string()));
        return;
    }
    if !is_blocked(guard, n, v) {
        entries.push((n.to_string(), v.to_string(), orig.to_string()));
    }
}

fn headers_ctx_priv_key<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k = istr(scope, b"diting:headers_ctx");
    v8::Private::for_api(scope, Some(k))
}

fn headers_handle_priv<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k = istr(scope, b"diting:hdr_h");
    v8::Private::for_api(scope, Some(k))
}

fn headers_iter_handle_priv<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k = istr(scope, b"diting:hdr_iter_h");
    v8::Private::for_api(scope, Some(k))
}

fn headers_iter_owner_priv<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k = istr(scope, b"diting:hdr_iter_owner");
    v8::Private::for_api(scope, Some(k))
}

fn alloc_headers_state(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    state: HeadersState,
) -> Option<ArenaHandle> {
    let realm = ensure_realm_from_scope(scope)?;
    let handle = realm.headers.borrow_mut().alloc(scope, obj, state);
    let pk = headers_handle_priv(scope);
    set_arena_handle(scope, obj, pk, handle);
    Some(handle)
}

fn read_headers_handle(
    scope: &mut v8::PinScope<'_, '_>,
    val: Local<'_, v8::Value>,
) -> Option<ArenaHandle> {
    let obj = as_obj(val)?;
    let pk = headers_handle_priv(scope);
    get_arena_handle(scope, obj, pk)
}

fn require_headers_handle(
    scope: &mut v8::PinScope<'_, '_>,
    val: Local<'_, v8::Value>,
) -> Option<ArenaHandle> {
    if let Some(h) = read_headers_handle(scope, val) {
        return Some(h);
    }
    illegal_invocation(scope);
    None
}

fn with_headers<R>(
    scope: &v8::PinScope<'_, '_>,
    h: ArenaHandle,
    f: impl FnOnce(&HeadersState) -> R,
) -> Option<R> {
    let realm = realm_from_scope(scope)?;
    let arena = realm.headers.borrow();
    arena.get(h).map(f)
}

fn with_headers_mut<R>(
    scope: &v8::PinScope<'_, '_>,
    h: ArenaHandle,
    f: impl FnOnce(&mut HeadersState) -> R,
) -> Option<R> {
    let realm = realm_from_scope(scope)?;
    let mut arena = realm.headers.borrow_mut();
    arena.get_mut(h).map(f)
}

/// Extract combined `(first_seen_original_name, value)` pairs from a native
/// `Headers` instance for wire transmission (preserving HTTP/1.1 casing).
pub(super) fn headers_wire_entries(
    scope: &mut v8::PinScope<'_, '_>,
    _global: Local<'_, v8::Object>,
    h: Local<'_, v8::Object>,
) -> Option<Vec<(String, String)>> {
    let handle = read_headers_handle(scope, h.into())?;
    with_headers(scope, handle, |st| {
        let mut order: Vec<&str> = Vec::new();
        let mut orig_by_lower: std::collections::HashMap<&str, &str> =
            std::collections::HashMap::new();
        let mut vals_by_lower: std::collections::HashMap<&str, Vec<&str>> =
            std::collections::HashMap::new();
        for (lower, val, orig) in &st.entries {
            if !orig_by_lower.contains_key(lower.as_str()) {
                order.push(lower.as_str());
                orig_by_lower.insert(lower.as_str(), orig.as_str());
            }
            vals_by_lower
                .entry(lower.as_str())
                .or_default()
                .push(val.as_str());
        }
        let mut out = Vec::with_capacity(order.len());
        for lower in order {
            let orig = orig_by_lower.get(lower).copied().unwrap_or(lower);
            let vals = vals_by_lower.remove(lower).unwrap_or_default();
            out.push((orig.to_string(), vals.join(", ")));
        }
        out
    })
}

fn sorted_view_full(entries: &[(String, String, String)]) -> Vec<(String, String)> {
    let mut names: Vec<&str> = Vec::new();
    for (n, _, _) in entries {
        if !names.contains(&n.as_str()) {
            names.push(n.as_str());
        }
    }
    names.sort_unstable();
    let mut out = Vec::with_capacity(entries.len());
    for n in names {
        if n == "set-cookie" {
            for (en, ev, _) in entries {
                if en == n {
                    out.push((en.clone(), ev.clone()));
                }
            }
        } else {
            let mut joined = String::new();
            let mut first = true;
            for (en, ev, _) in entries {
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

fn fill_headers(
    scope: &mut v8::PinScope<'_, '_>,
    entries: &mut Vec<(String, String, String)>,
    init: Local<v8::Value>,
    pre: &str,
    guard: HeaderGuard,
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
    let Some(init_obj) = as_obj(init) else {
        fail(scope, not_msg, Some(pre));
        return false;
    };
    let global = scope.get_current_context().global(scope);
    let sym_iter: Local<v8::Value> = v8::Symbol::get_iterator(scope).into();
    // If `init` is a native `Headers` instance with unpatched `[Symbol.iterator]`,
    // copy directly from its Rust arena entries so original header casing survives.
    if let Some(src_h) = read_headers_handle(scope, init) {
        let hctx_pk = headers_ctx_priv_key(scope);
        let default_iter = global
            .get_private(scope, hctx_pk)
            .and_then(as_arr)
            .and_then(|ctx| ctx_obj(scope, ctx, HCTX_HP))
            .and_then(|hp| hp.get(scope, sym_iter));
        let cur_iter = init_obj.get(scope, sym_iter);
        if let (Some(di), Some(ci)) = (default_iter, cur_iter) {
            if di.strict_equals(ci) {
                if let Some(src_entries) = with_headers(scope, src_h, |st| st.entries.clone()) {
                    for (n, v, orig) in src_entries {
                        append_guarded_vec(entries, guard, &n, &v, &orig);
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
        let Some(iter_fn) = as_fn(iter_prop) else {
            return false;
        };
        let Some(iter_v) = iter_fn.call(scope, init_obj.into(), &[]) else {
            return false;
        };
        let Some(iter_o) = as_obj(iter_v) else {
            return false;
        };
        let dk = istr(scope, b"done");
        let vk = istr(scope, b"value");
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
            let Some(next_fn) = as_fn(next_fn_v) else {
                fail(scope, "Iterator next is not callable.", Some(pre));
                return false;
            };
            let Some(step_v) = next_fn.call(scope, iter_o.into(), &[]) else {
                return false;
            };
            let Some(step) = as_obj(step_v) else {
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
                && as_obj(pair)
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
            append_guarded_vec(entries, guard, &n, &v, &ns);
        }
        return true;
    }

    // Record path: Reflect.ownKeys(init) + enumerable check
    let rk = istr(scope, b"Reflect");
    let Some(refl) = global.get(scope, rk.into()).and_then(as_obj) else {
        return false;
    };
    let Some(h) = obj_helpers(scope, global) else {
        return false;
    };
    let Some(keys) = call_method(scope, refl, "ownKeys", &[init]).and_then(as_arr) else {
        return false;
    };
    let ek = istr(scope, b"enumerable");
    for i in 0..keys.length() {
        let Some(k) = keys.get_index(scope, i) else {
            continue;
        };
        let Some(desc_v) = h.gopd.call(scope, h.object.into(), &[init, k]) else {
            return false;
        };
        let is_enum = as_obj(desc_v)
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
        append_guarded_vec(entries, guard, &n, &v, &ns);
    }
    true
}

// ---------------------------------------------------------------------------
// Internal Rust API for fetchapi_api.rs & request_api.rs
// ---------------------------------------------------------------------------

pub(super) fn headers_make<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    hctx: Local<'_, v8::Array>,
    init: Local<'_, v8::Value>,
    guard: &str,
    pre: &str,
) -> Option<Local<'s, v8::Object>> {
    let g = HeaderGuard::from_str(guard);
    let mut entries = Vec::new();
    if !fill_headers(scope, &mut entries, init, pre, g) {
        return None;
    }
    let hp = ctx_obj(scope, hctx, HCTX_HP)?;
    let h = object_create(scope, hp)?;
    alloc_headers_state(scope, h, HeadersState { entries, guard: g })?;
    Some(h)
}

pub(super) fn headers_has_raw(
    scope: &mut v8::PinScope<'_, '_>,
    _hctx: Local<v8::Array>,
    h: Local<v8::Object>,
    name: &str,
) -> bool {
    let Some(handle) = read_headers_handle(scope, h.into()) else {
        return false;
    };
    with_headers(scope, handle, |st| {
        st.entries.iter().any(|(n, _, _)| n == name)
    })
    .unwrap_or(false)
}

pub(super) fn headers_get_raw(
    scope: &mut v8::PinScope<'_, '_>,
    _hctx: Local<v8::Array>,
    h: Local<v8::Object>,
    name: &str,
) -> Option<String> {
    let handle = read_headers_handle(scope, h.into())?;
    with_headers(scope, handle, |st| {
        let mut out = String::new();
        let mut found = false;
        for (n, v, _) in &st.entries {
            if n == name {
                if found {
                    out.push_str(", ");
                }
                out.push_str(v);
                found = true;
            }
        }
        found.then_some(out)
    })
    .flatten()
}

pub(super) fn headers_add_raw(
    scope: &mut v8::PinScope<'_, '_>,
    _hctx: Local<v8::Array>,
    h: Local<v8::Object>,
    name: &str,
    value: &str,
) {
    if let Some(handle) = read_headers_handle(scope, h.into()) {
        let _ = with_headers_mut(scope, handle, |st| {
            st.entries.push((
                name.to_ascii_lowercase(),
                value.to_string(),
                name.to_string(),
            ));
        });
    }
}

pub(super) fn headers_copy<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    hctx: Local<'_, v8::Array>,
    h: Local<'_, v8::Object>,
    guard: Option<&str>,
) -> Option<Local<'s, v8::Object>> {
    let src_h = read_headers_handle(scope, h.into())?;
    let (src_entries, src_guard) = with_headers(scope, src_h, |st| (st.entries.clone(), st.guard))?;
    let dst_guard = guard.map(HeaderGuard::from_str).unwrap_or(src_guard);
    let dst_entries = if guard.is_some() {
        let mut out = Vec::with_capacity(src_entries.len());
        for (n, v, orig) in &src_entries {
            append_guarded_vec(&mut out, dst_guard, n, v, orig);
        }
        out
    } else {
        src_entries
    };
    let hp = ctx_obj(scope, hctx, HCTX_HP)?;
    let c = object_create(scope, hp)?;
    alloc_headers_state(
        scope,
        c,
        HeadersState {
            entries: dst_entries,
            guard: dst_guard,
        },
    )?;
    Some(c)
}

pub(super) fn headers_add_lenient(
    scope: &mut v8::PinScope<'_, '_>,
    _hctx: Local<v8::Array>,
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
    let Some(handle) = read_headers_handle(scope, h.into()) else {
        return;
    };
    let _ = with_headers_mut(scope, handle, |st| {
        if !is_blocked(st.guard, &n, v) {
            st.entries.push((n.clone(), v.to_string(), n));
        }
    });
}

pub(super) fn headers_set_guard(
    scope: &mut v8::PinScope<'_, '_>,
    _hctx: Local<v8::Array>,
    h: Local<v8::Object>,
    guard: &str,
) {
    if let Some(handle) = read_headers_handle(scope, h.into()) {
        let g = HeaderGuard::from_str(guard);
        let _ = with_headers_mut(scope, handle, |st| {
            st.guard = g;
        });
    }
}

// ---------------------------------------------------------------------------
// Callbacks
// ---------------------------------------------------------------------------

webidl_cb!(fn cb_headers_ctor(scope, args, mut rv) {
    if !require_new(scope, &args, ENUM_PRE) {
        return;
    }
    let mut entries = Vec::new();
    if !fill_headers(scope, &mut entries, args.get(0), ENUM_PRE, HeaderGuard::None) {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let Some(h) = reflect_construct(scope, global, "Object", &[], args.new_target()) else {
        return;
    };
    if let Some(ho) = as_obj(h) {
        let _ = alloc_headers_state(
            scope,
            ho,
            HeadersState {
                entries,
                guard: HeaderGuard::None,
            },
        );
    }
    rv.set(h);
});

webidl_cb!(fn cb_headers_append(scope, args) {
    let Some(handle) = require_headers_handle(scope, args.this().into()) else {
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
    let immutable = with_headers_mut(scope, handle, |st| {
        if st.guard == HeaderGuard::Immutable {
            return true;
        }
        append_guarded_vec(&mut st.entries, st.guard, &n, &v, &ns);
        false
    })
    .unwrap_or(false);
    if immutable {
        fail(scope, "Headers are immutable", Some(pre));
    }
});

webidl_cb!(fn cb_headers_delete(scope, args) {
    let Some(handle) = require_headers_handle(scope, args.this().into()) else {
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
    let immutable = with_headers_mut(scope, handle, |st| {
        if st.guard == HeaderGuard::Immutable {
            return true;
        }
        if !is_delete_blocked(st.guard, &n) {
            st.entries.retain(|(en, _, _)| en != &n);
        }
        false
    })
    .unwrap_or(false);
    if immutable {
        fail(scope, "Headers are immutable", Some(pre));
    }
});

webidl_cb!(fn cb_headers_get(scope, args, mut rv) {
    let Some(handle) = require_headers_handle(scope, args.this().into()) else {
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
    let joined = with_headers(scope, handle, |st| {
        let mut out = String::new();
        let mut found = false;
        for (en, v, _) in &st.entries {
            if en == &n {
                if found {
                    out.push_str(", ");
                }
                out.push_str(v);
                found = true;
            }
        }
        found.then_some(out)
    })
    .flatten();
    match joined {
        None => rv.set(v8::null(scope).into()),
        Some(s) => rv.set(v8::String::new(scope, &s).unwrap().into()),
    }
});

webidl_cb!(fn cb_headers_get_set_cookie(scope, args, mut rv) {
    let Some(handle) = require_headers_handle(scope, args.this().into()) else {
        return;
    };
    let cookies: Vec<String> = with_headers(scope, handle, |st| {
        st.entries
            .iter()
            .filter(|(n, _, _)| n == "set-cookie")
            .map(|(_, v, _)| v.clone())
            .collect()
    })
    .unwrap_or_default();
    let out = v8::Array::new(scope, cookies.len() as i32);
    for (idx, v) in cookies.iter().enumerate() {
        out.set_index(scope, idx as u32, v8::String::new(scope, v).unwrap().into());
    }
    rv.set(out.into());
});

webidl_cb!(fn cb_headers_has(scope, args, mut rv) {
    let Some(handle) = require_headers_handle(scope, args.this().into()) else {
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
    let found = with_headers(scope, handle, |st| {
        st.entries.iter().any(|(en, _, _)| en == &n)
    })
    .unwrap_or(false);
    rv.set(v8::Boolean::new(scope, found).into());
});

webidl_cb!(fn cb_headers_set(scope, args) {
    let Some(handle) = require_headers_handle(scope, args.this().into()) else {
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
    let immutable = with_headers_mut(scope, handle, |st| {
        if st.guard == HeaderGuard::Immutable {
            return true;
        }
        if is_blocked(st.guard, &n, &v) {
            return false;
        }
        if let Some(first) = st.entries.iter().position(|(en, _, _)| en == &n) {
            st.entries[first].1 = v;
            let mut i = st.entries.len();
            while i > first + 1 {
                i -= 1;
                if st.entries[i].0 == n {
                    st.entries.remove(i);
                }
            }
        } else {
            st.entries.push((n, v, ns));
        }
        false
    })
    .unwrap_or(false);
    if immutable {
        fail(scope, "Headers are immutable", Some(pre));
    }
});

webidl_cb!(
    /// Tag 0: entries, 1: keys, 2: values.
    fn cb_headers_iter_make(scope, args, mut rv) {
        let Some(pair) = read_patch_slot(scope, args.data()).and_then(as_arr) else {
            return;
        };
        let tag = idx_i32(scope, pair, 0).unwrap_or(0) as u8;
        let Some(ctx) = idx_arr(scope, pair, 1) else {
            return;
        };
        let this_v: Local<v8::Value> = args.this().into();
        let Some(headers_h) = require_headers_handle(scope, this_v) else {
            return;
        };
        let Some(iter_proto) = ctx_obj(scope, ctx, HCTX_ITER_PROTO) else {
            return;
        };
        let Some(it) = object_create(scope, iter_proto) else {
            return;
        };
        let Some(realm) = ensure_realm_from_scope(scope) else {
            return;
        };
        let iter_h = realm.headers_iters.borrow_mut().alloc(
            scope,
            it,
            HeadersIterState {
                headers: headers_h,
                index: 0,
                kind: tag,
                done: false,
            },
        );
        let pk = headers_iter_handle_priv(scope);
        set_arena_handle(scope, it, pk, iter_h);
        // Keep the owning Headers JS object GC-reachable for the iterator's lifetime.
        let owner_pk = headers_iter_owner_priv(scope);
        let _ = it.set_private(scope, owner_pk, this_v);
        rv.set(it.into());
    }
);

webidl_cb!(
    /// data = 0: Headers Iterator.prototype.next, data = 1: Headers.prototype.forEach.
    fn cb_headers_iter_next_or_foreach(scope, args, mut rv) {
        let tag = args.data().int32_value(scope).unwrap_or(0);

        if tag == 1 {
            let Some(handle) = require_headers_handle(scope, args.this().into()) else {
                return;
            };
            let pre = "Failed to execute 'forEach' on 'Headers'";
            if !require_args(scope, args.length(), 1, pre) {
                return;
            }
            let cb_v = args.get(0);
            let Some(cb) = as_fn(cb_v) else {
                fail(scope, "parameter 1 is not of type 'Function'.", Some(pre));
                return;
            };
            let this_arg = args.get(1);
            let mut i = 0usize;
            loop {
                let next_pair = with_headers(scope, handle, |st| {
                    let view = sorted_view_full(&st.entries);
                    view.get(i).cloned()
                })
                .flatten();
                let Some((n, v)) = next_pair else {
                    break;
                };
                let v_js: Local<v8::Value> = v8::String::new(scope, &v).unwrap().into();
                let n_js: Local<v8::Value> = v8::String::new(scope, &n).unwrap().into();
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
        let iter_pk = headers_iter_handle_priv(scope);
        let Some(iter_h) = as_obj(this_v).and_then(|o| get_arena_handle(scope, o, iter_pk)) else {
            illegal_invocation(scope);
            return;
        };
        let dk = istr(scope, b"done");
        let vk = istr(scope, b"value");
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
        let Some(realm) = realm_from_scope(scope) else {
            return;
        };
        let step = {
            let mut iters = realm.headers_iters.borrow_mut();
            let Some(it) = iters.get_mut(iter_h) else {
                return;
            };
            if it.done {
                None
            } else {
                let hdrs = realm.headers.borrow();
                let view = hdrs
                    .get(it.headers)
                    .map(|st| sorted_view_full(&st.entries))
                    .unwrap_or_default();
                if it.index >= view.len() {
                    it.done = true;
                    None
                } else {
                    let pair = view[it.index].clone();
                    let kind = it.kind;
                    it.index += 1;
                    Some((kind, pair))
                }
            }
        };
        match step {
            None => {
                let u: Local<v8::Value> = v8::undefined(scope).into();
                let o = make_res(scope, vk, dk, u, true);
                rv.set(o.into());
            }
            Some((kind, (n, v))) => {
                let out_val: Local<v8::Value> = match kind {
                    1 => v8::String::new(scope, &n).unwrap().into(),
                    2 => v8::String::new(scope, &v).unwrap().into(),
                    _ => {
                        let pair = v8::Array::new(scope, 2);
                        pair.set_index(scope, 0, v8::String::new(scope, &n).unwrap().into());
                        pair.set_index(scope, 1, v8::String::new(scope, &v).unwrap().into());
                        pair.into()
                    }
                };
                let o = make_res(scope, vk, dk, out_val, false);
                rv.set(o.into());
            }
        }
    }
);

// ---------------------------------------------------------------------------
// Installer
// ---------------------------------------------------------------------------

pub(super) fn install_headers_api<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Array>> {
    let _ = obj_helpers(scope, global)?;

    let ctx = v8::Array::new(scope, 2);
    let hkey = headers_ctx_priv_key(scope);
    let _ = global.set_private(scope, hkey, ctx.into());

    let (hdr_ctor, hp) = build_iface(scope, global, "Headers", 0, cb_headers_ctor, None)?;
    ctx.set_index(scope, HCTX_HP, hp.into());

    // Build IterProto inheriting from %IteratorPrototype%
    let empty_arr = v8::Array::new(scope, 0);
    let sym_iter: Local<v8::Value> = v8::Symbol::get_iterator(scope).into();
    let iter_proto_base = empty_arr
        .get(scope, sym_iter)
        .and_then(as_fn)
        .and_then(|f| f.call(scope, empty_arr.into(), &[]))
        .and_then(as_obj)
        .and_then(|it| it.get_prototype(scope))
        .and_then(as_obj)
        .and_then(|p| p.get_prototype(scope))
        .and_then(as_obj);
    let iter_proto = match iter_proto_base {
        Some(base) => object_create(scope, base)?,
        None => v8::Object::new(scope),
    };
    crate::webidl_methods!(
        scope,
        iter_proto,
        [("next", cb_headers_iter_next_or_foreach, 0, 0),]
    );
    super::bind::install_to_string_tag(scope, iter_proto, "Headers Iterator");
    ctx.set_index(scope, HCTX_ITER_PROTO, iter_proto.into());

    crate::webidl_methods!(
        scope,
        hp,
        [
            ("append", cb_headers_append, 2),
            ("delete", cb_headers_delete, 1),
            ("get", cb_headers_get, 1),
            ("getSetCookie", cb_headers_get_set_cookie, 0),
            ("has", cb_headers_has, 1),
            ("set", cb_headers_set, 2),
        ]
    );

    let def_iter = |sc: &mut v8::PinScope<'_, '_>, name: &str, tag: i32| {
        let p = v8::Array::new(sc, 2);
        p.set_index(sc, 0, v8::Integer::new(sc, tag).into());
        p.set_index(sc, 1, ctx.into());
        let sl = alloc_patch_slot(sc, global, p.into());
        define_method_on(sc, hp, name, 0, cb_headers_iter_make, Some(sl));
    };
    def_iter(scope, "entries", 0);
    crate::webidl_methods!(
        scope,
        hp,
        [("forEach", cb_headers_iter_next_or_foreach, 1, 1),]
    );
    def_iter(scope, "keys", 1);
    def_iter(scope, "values", 2);
    seal_iface(scope, hdr_ctor, hp);

    // HP[Symbol.iterator] = HP.entries
    let ek = istr(scope, b"entries");
    if let Some(entries_fn) = hp.get(scope, ek.into()) {
        let sym_i: Local<Name> = v8::Symbol::get_iterator(scope).into();
        let _ = hp.define_own_property(scope, sym_i, entries_fn, PropertyAttribute::DONT_ENUM);
    }

    Some(ctx)
}
