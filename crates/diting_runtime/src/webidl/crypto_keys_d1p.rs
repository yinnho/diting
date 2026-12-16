//! Phase D1p: Native `CryptoKey` slots/WeakMap, base64url helpers, `offThread` async bridge,
//! and shared Chrome 157 parameter / usage / JWK validation.

use std::collections::HashSet;
use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local};

use super::blob_form_d1e::{call_method, get_prop, set_prop, v8_str};
use super::canvas2d_elem_d1o::get_ops_obj;
use super::event_hooks_d1j::is_instance_of_ctor;
use super::fetch_helpers_d1j::{read_bytes_from_val, vec_to_u8_array};
use super::finalize_window::{wm_get, wm_set, RawCb};
use super::webrtc_media_d1n::lift_slot;

pub(crate) fn crypto_keys_external_refs() -> [RawCb; 2] {
    [cb_offthread_ok, cb_offthread_err]
}

pub(super) const OCTET: i64 = 255;
pub(super) const USHORT: i64 = 65535;
pub(super) const ULONG: i64 = 4294967295;

pub(super) const KNOWN_USAGES: [&str; 12] = [
    "encrypt",
    "decrypt",
    "sign",
    "verify",
    "deriveKey",
    "deriveBits",
    "wrapKey",
    "unwrapKey",
    "encapsulateKey",
    "encapsulateBits",
    "decapsulateKey",
    "decapsulateBits",
];

pub(super) const CIPHER_ALGS: [&str; 6] = [
    "RSA-OAEP",
    "AES-CTR",
    "AES-CBC",
    "AES-GCM",
    "AES-OCB",
    "ChaCha20-Poly1305",
];
pub(super) const WRAP_ALGS: [&str; 7] = [
    "RSA-OAEP",
    "AES-CTR",
    "AES-CBC",
    "AES-GCM",
    "AES-KW",
    "AES-OCB",
    "ChaCha20-Poly1305",
];
pub(super) const IMPORT_ALGS: [&str; 32] = [
    "AES-CTR",
    "AES-CBC",
    "AES-GCM",
    "AES-KW",
    "AES-OCB",
    "ChaCha20-Poly1305",
    "HMAC",
    "KMAC128",
    "KMAC256",
    "PBKDF2",
    "HKDF",
    "Argon2d",
    "Argon2i",
    "Argon2id",
    "RSASSA-PKCS1-v1_5",
    "RSA-PSS",
    "RSA-OAEP",
    "ECDSA",
    "ECDH",
    "Ed25519",
    "Ed448",
    "X25519",
    "X448",
    "ML-KEM-512",
    "ML-KEM-768",
    "ML-KEM-1024",
    "MLKEM768-P256",
    "MLKEM768-X25519",
    "MLKEM1024-P384",
    "ML-DSA-44",
    "ML-DSA-65",
    "ML-DSA-87",
];

// ============================================================================
// Promise & Error helpers
// ============================================================================

pub(super) fn as_resolver<'s>(v: Local<'s, v8::Value>) -> Option<Local<'s, v8::PromiseResolver>> {
    v.is_object()
        .then(|| unsafe { Local::<v8::PromiseResolver>::cast_unchecked(v) })
}

pub(super) fn set_str(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    key: &str,
    val: &str,
) {
    let sv = v8_str(scope, val);
    set_prop(scope, obj, key, sv.into());
}

pub(super) fn set_bool(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    key: &str,
    val: bool,
) {
    let bv = v8::Boolean::new(scope, val);
    set_prop(scope, obj, key, bv.into());
}

pub(super) fn set_u8a(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    key: &str,
    bytes: &[u8],
) {
    let u = vec_to_u8_array(scope, bytes);
    set_prop(scope, obj, key, u.into());
}

pub(super) fn sc_dom_err<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    msg: &str,
    name: &str,
) -> Local<'s, v8::Value> {
    if let Some(ctor) = get_prop(scope, global, "DOMException")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let mv = v8_str(scope, msg);
        let nv = v8_str(scope, name);
        v8::tc_scope!(let tc, scope);
        if let Some(ex) = ctor.new_instance(tc, &[mv.into(), nv.into()]) {
            return ex.into();
        }
    }
    let mv = v8_str(scope, msg);
    v8::Exception::error(scope, mv)
}

pub(super) fn sc_type_err<'s>(scope: &mut v8::PinScope<'s, '_>, msg: &str) -> Local<'s, v8::Value> {
    let s = v8_str(scope, msg);
    v8::Exception::type_error(scope, s)
}

pub(super) fn sc_resolve<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    val: Local<'s, v8::Value>,
) -> Local<'s, v8::Value> {
    if let Some(res) = v8::PromiseResolver::new(scope) {
        let p = res.get_promise(scope);
        res.resolve(scope, val);
        return p.into();
    }
    val
}

pub(super) fn sc_reject<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    err: Local<'s, v8::Value>,
) -> Local<'s, v8::Value> {
    if let Some(res) = v8::PromiseResolver::new(scope) {
        let p = res.get_promise(scope);
        res.reject(scope, err);
        return p.into();
    }
    err
}

pub(super) fn is_dom_exception(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    val: Local<'_, v8::Value>,
) -> bool {
    get_prop(scope, global, "DOMException")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .is_some_and(|ctor| is_instance_of_ctor(scope, val, ctor))
}

pub(super) fn err_msg_string(scope: &mut v8::PinScope<'_, '_>, ex: Local<'_, v8::Value>) -> String {
    if let Ok(eo) = Local::<v8::Object>::try_from(ex) {
        if let Some(mv) = get_prop(scope, eo, "message").filter(|v| !v.is_undefined()) {
            return mv
                .to_string(scope)
                .map(|s| s.to_rust_string_lossy(scope))
                .unwrap_or_default();
        }
    }
    ex.to_string(scope)
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default()
}

pub(super) fn call_op_raw<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    op_name: &str,
    op_args: &[Local<'_, v8::Value>],
) -> Result<Local<'s, v8::Value>, Local<'s, v8::Value>> {
    let Some(ops) = get_ops_obj(scope, global) else {
        return Err(sc_dom_err(scope, global, "", "OperationError"));
    };
    let res = {
        v8::tc_scope!(let tc, scope);
        match call_method(tc, ops, op_name, op_args) {
            Some(v) if !tc.has_caught() => Ok(v),
            _ => {
                let ex = tc.exception().unwrap_or_else(|| v8::undefined(tc).into());
                tc.reset();
                Err(ex)
            }
        }
    };
    res.map_err(|ex| {
        if is_dom_exception(scope, global, ex) {
            ex
        } else {
            let msg = err_msg_string(scope, ex);
            sc_dom_err(scope, global, &msg, "OperationError")
        }
    })
}

pub(super) fn val_to_str<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    val: Local<'_, v8::Value>,
) -> Result<String, Local<'s, v8::Value>> {
    v8::tc_scope!(let tc, scope);
    match val.to_string(tc) {
        Some(s) => Ok(s.to_rust_string_lossy(tc)),
        None => {
            let ex = tc.exception().unwrap_or_else(|| v8::undefined(tc).into());
            tc.reset();
            Err(ex)
        }
    }
}

// ============================================================================
// Base64 / Base64url & Byte buffers
// ============================================================================

pub(super) fn b64_decode_std(s: &str) -> Option<Vec<u8>> {
    let clean: Vec<u8> = s
        .bytes()
        .filter(|b| !matches!(b, b'\t' | b'\n' | b'\x0c' | b'\r' | b' '))
        .collect();
    let mut padded = clean;
    while !padded.len().is_multiple_of(4) {
        padded.push(b'=');
    }
    if padded.is_empty() {
        return Some(Vec::new());
    }
    let mut out = Vec::with_capacity(padded.len() * 3 / 4);
    for chunk in padded.as_chunks::<4>().0 {
        let mut vals = [0u8; 4];
        let mut pad = 0usize;
        for (idx, &ch) in chunk.iter().enumerate() {
            if ch == b'=' {
                if idx < 2 {
                    return None;
                }
                pad += 1;
                vals[idx] = 0;
            } else {
                if pad > 0 {
                    return None;
                }
                vals[idx] = match ch {
                    b'A'..=b'Z' => ch - b'A',
                    b'a'..=b'z' => ch - b'a' + 26,
                    b'0'..=b'9' => ch - b'0' + 52,
                    b'+' => 62,
                    b'/' => 63,
                    _ => return None,
                };
            }
        }
        let n = (u32::from(vals[0]) << 18)
            | (u32::from(vals[1]) << 12)
            | (u32::from(vals[2]) << 6)
            | u32::from(vals[3]);
        out.push(((n >> 16) & 0xFF) as u8);
        if pad < 2 {
            out.push(((n >> 8) & 0xFF) as u8);
        }
        if pad == 0 {
            out.push((n & 0xFF) as u8);
        }
    }
    Some(out)
}

pub(super) fn b64url_decode_strict(s: &str) -> Option<Vec<u8>> {
    if s.is_empty()
        || s.len() % 4 == 1
        || !s
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return None;
    }
    let std_s: String = s
        .chars()
        .map(|c| match c {
            '-' => '+',
            '_' => '/',
            _ => c,
        })
        .collect();
    b64_decode_std(&std_s)
}

pub(super) fn bytes_to_b64url_str(bytes: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    let mut i = 0;
    while i + 3 <= bytes.len() {
        let n =
            (u32::from(bytes[i]) << 16) | (u32::from(bytes[i + 1]) << 8) | u32::from(bytes[i + 2]);
        out.push(T[((n >> 18) & 63) as usize] as char);
        out.push(T[((n >> 12) & 63) as usize] as char);
        out.push(T[((n >> 6) & 63) as usize] as char);
        out.push(T[(n & 63) as usize] as char);
        i += 3;
    }
    let rem = bytes.len() - i;
    if rem == 1 {
        let n = u32::from(bytes[i]) << 16;
        out.push(T[((n >> 18) & 63) as usize] as char);
        out.push(T[((n >> 12) & 63) as usize] as char);
    } else if rem == 2 {
        let n = (u32::from(bytes[i]) << 16) | (u32::from(bytes[i + 1]) << 8);
        out.push(T[((n >> 18) & 63) as usize] as char);
        out.push(T[((n >> 12) & 63) as usize] as char);
        out.push(T[((n >> 6) & 63) as usize] as char);
    }
    out
}

pub(super) fn bytes_to_ab<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    bytes: &[u8],
) -> Local<'s, v8::ArrayBuffer> {
    let ab = v8::ArrayBuffer::new(scope, bytes.len());
    let store = ab.get_backing_store();
    for (i, &b) in bytes.iter().enumerate() {
        store[i].set(b);
    }
    ab
}

pub(super) fn to_bytes_vec(scope: &mut v8::PinScope<'_, '_>, val: Local<'_, v8::Value>) -> Vec<u8> {
    if val.is_null_or_undefined() {
        return Vec::new();
    }
    if let Ok(ab) = Local::<v8::ArrayBuffer>::try_from(val) {
        if ab.was_detached() {
            return Vec::new();
        }
    } else if let Ok(vw) = Local::<v8::ArrayBufferView>::try_from(val) {
        if is_shared_buf(scope, val) || vw.buffer(scope).is_some_and(|b| b.was_detached()) {
            return Vec::new();
        }
    }
    read_bytes_from_val(scope, val)
}

pub(super) fn is_shared_buf(scope: &mut v8::PinScope<'_, '_>, v: Local<'_, v8::Value>) -> bool {
    if v.is_shared_array_buffer() {
        return true;
    }
    if v.is_array_buffer_view() {
        if let Ok(obj) = Local::<v8::Object>::try_from(v) {
            if get_prop(scope, obj, "buffer").is_some_and(|b| b.is_shared_array_buffer()) {
                return true;
            }
        }
    }
    false
}

pub(super) fn enforce_opt_ulong<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    val_opt: Option<Local<'_, v8::Value>>,
    method: &str,
) -> Result<Option<u32>, Local<'s, v8::Value>> {
    let Some(lv) = val_opt.filter(|v| !v.is_null_or_undefined()) else {
        return Ok(None);
    };
    let num = {
        v8::tc_scope!(let tc, scope);
        match lv.number_value(tc) {
            Some(n) => Ok(n),
            None => {
                let ex = tc.exception().unwrap_or_else(|| v8::undefined(tc).into());
                tc.reset();
                Err(ex)
            }
        }
    }?;
    if !num.is_finite() {
        return Err(sc_type_err(
            scope,
            &format!(
                "Failed to execute '{method}' on 'SubtleCrypto': Value is outside the 'unsigned long' value range."
            ),
        ));
    }
    let t = num.trunc();
    if t < 0.0 || t > ULONG as f64 {
        return Err(sc_type_err(
            scope,
            &format!(
                "Failed to execute '{method}' on 'SubtleCrypto': Value is outside the 'unsigned long' value range."
            ),
        ));
    }
    Ok(Some(t as u32))
}

// ============================================================================
// CryptoKey & keyMaterial WeakMap
// ============================================================================

pub(super) fn km_wm<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    get_prop(scope, global, "__diting_subtle_km")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

pub(super) fn is_crypto_key(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    val: Local<'_, v8::Value>,
) -> bool {
    get_prop(scope, global, "CryptoKey")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .is_some_and(|ctor| is_instance_of_ctor(scope, val, ctor))
}

pub(super) fn make_key<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    key_type: &str,
    extractable: bool,
    algorithm: Local<'_, v8::Value>,
    usages: &[String],
    material: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    let p = get_prop(scope, global, "CryptoKey")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))?;
    let oc =
        get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let k = call_method(scope, oc, "create", &[p])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let ks = lift_slot(scope, global, k)?;

    set_str(scope, ks, "type", key_type);
    set_bool(scope, ks, "extractable", extractable);
    set_prop(scope, ks, "algorithm", algorithm);

    let mut ordered = Vec::new();
    for &ku in &KNOWN_USAGES {
        if usages.iter().any(|u| u == ku) {
            ordered.push(ku);
        }
    }
    let u_arr = v8::Array::new(scope, ordered.len() as i32);
    for (i, u) in ordered.iter().enumerate() {
        let uv = v8_str(scope, u);
        u_arr.set_index(scope, i as u32, uv.into());
    }
    let _ = call_method(scope, oc, "freeze", &[u_arr.into()]);
    set_prop(scope, ks, "usages", u_arr.into());

    if let Some(wm) = km_wm(scope, global) {
        wm_set(scope, wm, k.into(), material);
    }
    Some(k)
}

pub(super) fn key_material<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    key: Local<'_, v8::Value>,
) -> Result<Local<'s, v8::Value>, Local<'s, v8::Value>> {
    if !is_crypto_key(scope, global, key) {
        return Err(sc_dom_err(
            scope,
            global,
            "Argument is not a valid CryptoKey",
            "InvalidAccessError",
        ));
    }
    let Some(wm) = km_wm(scope, global) else {
        return Err(sc_dom_err(
            scope,
            global,
            "Argument is not a valid CryptoKey",
            "InvalidAccessError",
        ));
    };
    wm_get(scope, wm, key)
        .filter(|v| !v.is_undefined())
        .ok_or_else(|| {
            sc_dom_err(
                scope,
                global,
                "Argument is not a valid CryptoKey",
                "InvalidAccessError",
            )
        })
}

pub(super) fn key_raw_bytes<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    key: Local<'_, v8::Value>,
) -> Result<Vec<u8>, Local<'s, v8::Value>> {
    let mat = key_material(scope, global, key)?;
    Ok(read_bytes_from_val(scope, mat))
}

pub(super) fn key_usages_vec(
    scope: &mut v8::PinScope<'_, '_>,
    key: Local<'_, v8::Object>,
) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(arr) =
        get_prop(scope, key, "usages").and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        for i in 0..arr.length().min(256) {
            if let Some(u) = arr.get_index(scope, i) {
                out.push(u.to_rust_string_lossy(scope));
            }
        }
    }
    out
}

pub(super) fn read_usages_arg<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    val: Local<'_, v8::Value>,
) -> Result<Vec<String>, Local<'s, v8::Value>> {
    if val.is_null_or_undefined() {
        return Ok(Vec::new());
    }
    let collected = {
        v8::tc_scope!(let tc, scope);
        match super::blob_form_d1e::collect_iterable(tc, val) {
            Some(items) if !tc.has_caught() => {
                let mut out = Vec::with_capacity(items.len());
                let mut err_g: Option<v8::Global<v8::Value>> = None;
                for el in items {
                    match val_to_str(tc, el) {
                        Ok(s) => out.push(s),
                        Err(e) => {
                            err_g = Some(v8::Global::new(tc, e));
                            break;
                        }
                    }
                }
                match err_g {
                    Some(g) => Err(g),
                    None => Ok(out),
                }
            }
            _ => {
                let ex = tc.exception().unwrap_or_else(|| v8::undefined(tc).into());
                let g = v8::Global::new(tc, ex);
                tc.reset();
                Err(g)
            }
        }
    };
    collected.map_err(|g| v8::Local::new(scope, g))
}

// ============================================================================
// Off-thread async op helper (`op_subtle_async`)
// ============================================================================

unsafe extern "C" fn cb_offthread_ok(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let Some(resolver) = ctx.get_index(scope, 0).and_then(as_resolver) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let b64 = args.get(0).to_rust_string_lossy(scope);
    let Some(bytes) = b64_decode_std(&b64) else {
        let err = sc_dom_err(scope, global, "", "OperationError");
        resolver.reject(scope, err);
        return;
    };
    if let Some(post_fn) = ctx
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let u8a = vec_to_u8_array(scope, &bytes);
        let undef = v8::undefined(scope);
        v8::tc_scope!(let tc, scope);
        match post_fn.call(tc, undef.into(), &[u8a.into()]) {
            Some(out) if !tc.has_caught() => {
                resolver.resolve(tc, out);
            }
            _ => {
                let ex = tc.exception().unwrap_or_else(|| v8::undefined(tc).into());
                tc.reset();
                resolver.reject(tc, ex);
            }
        }
    } else {
        let ab = bytes_to_ab(scope, &bytes);
        resolver.resolve(scope, ab.into());
    }
}

unsafe extern "C" fn cb_offthread_err(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let Some(resolver) = ctx.get_index(scope, 0).and_then(as_resolver) else {
        return;
    };
    let force_empty = ctx
        .get_index(scope, 2)
        .is_some_and(|v| v.boolean_value(scope));
    let global = scope.get_current_context().global(scope);
    let msg = if force_empty {
        String::new()
    } else {
        err_msg_string(scope, args.get(0))
    };
    let err = sc_dom_err(scope, global, &msg, "OperationError");
    resolver.reject(scope, err);
}

#[allow(clippy::too_many_arguments)]
pub(super) fn off_thread_promise<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    kind: &str,
    hash: &str,
    a: f64,
    b: f64,
    bufs: &[&[u8]],
    post_fn: Option<Local<'_, v8::Function>>,
    empty_err: bool,
) -> Local<'s, v8::Value> {
    let Some(resolver) = v8::PromiseResolver::new(scope) else {
        return v8::undefined(scope).into();
    };
    let out_p = resolver.get_promise(scope);
    let Some(ops) = get_ops_obj(scope, global) else {
        let err = sc_dom_err(scope, global, "", "OperationError");
        resolver.reject(scope, err);
        return out_p.into();
    };
    let mut call_args: Vec<Local<v8::Value>> = Vec::with_capacity(4 + bufs.len());
    let kv = v8_str(scope, kind);
    call_args.push(kv.into());
    let hv = v8_str(scope, hash);
    call_args.push(hv.into());
    let av = v8::Number::new(scope, a);
    call_args.push(av.into());
    let bv = v8::Number::new(scope, b);
    call_args.push(bv.into());
    for buf in bufs {
        let u = vec_to_u8_array(scope, buf);
        call_args.push(u.into());
    }
    let op_res = {
        v8::tc_scope!(let tc, scope);
        match call_method(tc, ops, "op_subtle_async", &call_args) {
            Some(v) if !tc.has_caught() => Ok(v),
            _ => {
                let ex = tc.exception().unwrap_or_else(|| v8::undefined(tc).into());
                tc.reset();
                Err(ex)
            }
        }
    };
    match op_res {
        Err(ex) => {
            let msg = if empty_err {
                String::new()
            } else {
                err_msg_string(scope, ex)
            };
            let err = sc_dom_err(scope, global, &msg, "OperationError");
            resolver.reject(scope, err);
        }
        Ok(prom_v) => {
            if let Ok(prom) = Local::<v8::Promise>::try_from(prom_v) {
                let ctx = v8::Array::new(scope, 3);
                ctx.set_index(scope, 0, resolver.into());
                let pf_v: Local<v8::Value> = post_fn
                    .map(|f| f.into())
                    .unwrap_or_else(|| v8::undefined(scope).into());
                ctx.set_index(scope, 1, pf_v);
                let eb = v8::Boolean::new(scope, empty_err);
                ctx.set_index(scope, 2, eb.into());
                if let (Some(on_ok), Some(on_err)) = (
                    v8::Function::builder_raw(cb_offthread_ok)
                        .data(ctx.into())
                        .constructor_behavior(v8::ConstructorBehavior::Throw)
                        .build(scope),
                    v8::Function::builder_raw(cb_offthread_err)
                        .data(ctx.into())
                        .constructor_behavior(v8::ConstructorBehavior::Throw)
                        .build(scope),
                ) {
                    let _ = prom.then2(scope, on_ok, on_err);
                }
            } else {
                let err = sc_dom_err(scope, global, "", "OperationError");
                resolver.reject(scope, err);
            }
        }
    }
    out_p.into()
}

// ============================================================================
// Shared Chrome 157 parameter & JWK validation
// ============================================================================

pub(super) fn canon_algo_name(upper: &str) -> Option<&'static str> {
    match upper {
        "AES-CTR" => Some("AES-CTR"),
        "AES-CBC" => Some("AES-CBC"),
        "AES-GCM" => Some("AES-GCM"),
        "AES-KW" => Some("AES-KW"),
        "AES-OCB" => Some("AES-OCB"),
        "CHACHA20-POLY1305" => Some("ChaCha20-Poly1305"),
        "HMAC" => Some("HMAC"),
        "KMAC128" => Some("KMAC128"),
        "KMAC256" => Some("KMAC256"),
        "PBKDF2" => Some("PBKDF2"),
        "HKDF" => Some("HKDF"),
        "ARGON2D" => Some("Argon2d"),
        "ARGON2I" => Some("Argon2i"),
        "ARGON2ID" => Some("Argon2id"),
        "RSASSA-PKCS1-V1_5" => Some("RSASSA-PKCS1-v1_5"),
        "RSA-PSS" => Some("RSA-PSS"),
        "RSA-OAEP" => Some("RSA-OAEP"),
        "ECDSA" => Some("ECDSA"),
        "ECDH" => Some("ECDH"),
        "ED25519" => Some("Ed25519"),
        "ED448" => Some("Ed448"),
        "X25519" => Some("X25519"),
        "X448" => Some("X448"),
        "ML-KEM-512" => Some("ML-KEM-512"),
        "ML-KEM-768" => Some("ML-KEM-768"),
        "ML-KEM-1024" => Some("ML-KEM-1024"),
        "MLKEM768-P256" => Some("MLKEM768-P256"),
        "MLKEM768-X25519" => Some("MLKEM768-X25519"),
        "MLKEM1024-P384" => Some("MLKEM1024-P384"),
        "ML-DSA-44" => Some("ML-DSA-44"),
        "ML-DSA-65" => Some("ML-DSA-65"),
        "ML-DSA-87" => Some("ML-DSA-87"),
        _ => None,
    }
}

pub(super) fn known_algo_name(upper: &str) -> Option<&'static str> {
    canon_algo_name(upper).or(match upper {
        "SHA-1" => Some("SHA-1"),
        "SHA-256" => Some("SHA-256"),
        "SHA-384" => Some("SHA-384"),
        "SHA-512" => Some("SHA-512"),
        "SHA3-256" => Some("SHA3-256"),
        "SHA3-384" => Some("SHA3-384"),
        "SHA3-512" => Some("SHA3-512"),
        "CSHAKE128" => Some("cSHAKE128"),
        "CSHAKE256" => Some("cSHAKE256"),
        "TURBOSHAKE128" => Some("TurboSHAKE128"),
        "TURBOSHAKE256" => Some("TurboSHAKE256"),
        "KT128" => Some("KT128"),
        "KT256" => Some("KT256"),
        _ => None,
    })
}

pub(super) fn normalize_algo<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    _global: Local<'_, v8::Object>,
    algorithm: Local<'_, v8::Value>,
) -> Result<(String, Local<'s, v8::Object>), Local<'s, v8::Value>> {
    if algorithm.is_string() {
        let out = v8::Object::new(scope);
        let raw = algorithm.to_rust_string_lossy(scope);
        let upper = raw.to_ascii_uppercase();
        let name = canon_algo_name(&upper)
            .map(|s| s.to_string())
            .unwrap_or(upper);
        set_str(scope, out, "name", &name);
        return Ok((name, out));
    }
    if algorithm.is_null_or_undefined() || (!algorithm.is_object() && !algorithm.is_function()) {
        return Err(sc_type_err(scope, "Algorithm: Not an object"));
    }
    let Ok(ao) = Local::<v8::Object>::try_from(algorithm) else {
        return Err(sc_type_err(scope, "Algorithm: Not an object"));
    };
    let k_name = v8_str(scope, "name");
    let nv = {
        v8::tc_scope!(let tc, scope);
        match ao.get(tc, k_name.into()) {
            Some(v) if !tc.has_caught() => Ok(v),
            _ => {
                let ex = tc.exception().unwrap_or_else(|| v8::undefined(tc).into());
                tc.reset();
                Err(ex)
            }
        }
    }?;
    if nv.is_undefined() {
        return Err(sc_type_err(
            scope,
            "Algorithm: name: Missing or not a string",
        ));
    }
    if nv.is_symbol() {
        return Err(sc_type_err(
            scope,
            "Cannot convert a Symbol value to a string",
        ));
    }
    let raw_n = val_to_str(scope, nv)?;
    let upper = raw_n.to_ascii_uppercase();
    let name = canon_algo_name(&upper)
        .map(|s| s.to_string())
        .unwrap_or(upper);
    let out = v8::Object::new(scope);
    let _ = out.set_prototype(scope, ao.into());
    let norm_v = v8_str(scope, &name);
    let _ = out.create_data_property(scope, k_name.into(), norm_v.into());
    Ok((name, out))
}

pub(super) fn normalize_for<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    algorithm: Local<'_, v8::Value>,
    method: &str,
    supported: &[&str],
) -> Result<(String, Local<'s, v8::Object>), Local<'s, v8::Value>> {
    let (aname, alg) = normalize_algo(scope, global, algorithm)?;
    let pre = format!("Failed to execute '{method}' on 'SubtleCrypto': ");
    let Some(known) = known_algo_name(&aname.to_ascii_uppercase()) else {
        return Err(sc_dom_err(
            scope,
            global,
            &format!("{pre}Algorithm: Unrecognized name"),
            "NotSupportedError",
        ));
    };
    if !supported.contains(&known) {
        return Err(sc_dom_err(
            scope,
            global,
            &format!("{pre}{known}: Unsupported operation: {method}"),
            "NotSupportedError",
        ));
    }
    let s = known.to_string();
    set_str(scope, alg, "name", &s);
    Ok((s, alg))
}

pub(super) fn normalize_hash<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    h: Local<'_, v8::Value>,
) -> Result<&'static str, Local<'s, v8::Value>> {
    let raw = if h.is_string() {
        h.to_rust_string_lossy(scope)
    } else if !h.is_null_or_undefined() {
        Local::<v8::Object>::try_from(h)
            .ok()
            .and_then(|o| get_prop(scope, o, "name"))
            .filter(|v| v.boolean_value(scope))
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default()
    } else {
        String::new()
    };
    let n = raw.to_ascii_uppercase().replacen('_', "-", 1);
    match n.as_str() {
        "SHA-1" => Ok("SHA-1"),
        "SHA-256" => Ok("SHA-256"),
        "SHA-384" => Ok("SHA-384"),
        "SHA-512" => Ok("SHA-512"),
        _ => {
            let disp = if h.is_null_or_undefined() || !h.boolean_value(scope) {
                val_to_str(scope, h).unwrap_or_default()
            } else if let Ok(o) = Local::<v8::Object>::try_from(h) {
                if let Some(nv) = get_prop(scope, o, "name").filter(|v| v.boolean_value(scope)) {
                    val_to_str(scope, nv).unwrap_or_default()
                } else {
                    val_to_str(scope, h).unwrap_or_default()
                }
            } else {
                val_to_str(scope, h).unwrap_or_default()
            };
            Err(sc_dom_err(
                scope,
                global,
                &format!("Unsupported hash algorithm: {disp}"),
                "NotSupportedError",
            ))
        }
    }
}

pub(super) fn enforce_int_member<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    dict: Local<'_, v8::Object>,
    member: &str,
    op: &str,
    dict_name: &str,
    max: i64,
    optional: bool,
) -> Result<Option<u64>, Local<'s, v8::Value>> {
    let pre = format!("Failed to execute '{op}' on 'SubtleCrypto': {dict_name}: {member}: ");
    let mk = v8_str(scope, member);
    let has = dict.has(scope, mk.into()).unwrap_or(false);
    if !has {
        if optional {
            return Ok(None);
        }
        return Err(sc_type_err(
            scope,
            &format!("{pre}Missing required property"),
        ));
    }
    let val = {
        v8::tc_scope!(let tc, scope);
        match dict.get(tc, mk.into()) {
            Some(v) if !tc.has_caught() => Ok(v),
            _ => {
                let ex = tc.exception().unwrap_or_else(|| v8::undefined(tc).into());
                tc.reset();
                Err(ex)
            }
        }
    }?;
    let num = {
        v8::tc_scope!(let tc, scope);
        match val.number_value(tc) {
            Some(n) => Ok(n),
            None => {
                let ex = tc.exception().unwrap_or_else(|| v8::undefined(tc).into());
                tc.reset();
                Err(ex)
            }
        }
    }?;
    if num.is_nan() {
        return Err(sc_type_err(scope, &format!("{pre}Is not a number")));
    }
    let t = num.trunc();
    if !t.is_finite() || t < 0.0 || t > max as f64 {
        return Err(sc_type_err(
            scope,
            &format!("{pre}Outside of numeric range"),
        ));
    }
    Ok(Some(t as u64))
}

pub(super) fn require_hash_param<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    alg: Local<'_, v8::Object>,
    method: &str,
    param_tag: &str,
) -> Result<&'static str, Local<'s, v8::Value>> {
    let pre = format!("Failed to execute '{method}' on 'SubtleCrypto': {param_tag}: hash: ");
    let Some(h) = get_prop(scope, alg, "hash").filter(|v| !v.is_undefined()) else {
        return Err(sc_type_err(
            scope,
            &format!("{pre}Missing or not an AlgorithmIdentifier"),
        ));
    };
    let raw = if !h.is_null() && h.is_object() && !h.is_function() {
        let Ok(ho) = Local::<v8::Object>::try_from(h) else {
            return Err(sc_type_err(
                scope,
                &format!("{pre}Algorithm: name: Missing or not a string"),
            ));
        };
        let Some(nv) = get_prop(scope, ho, "name").filter(|v| !v.is_undefined()) else {
            return Err(sc_type_err(
                scope,
                &format!("{pre}Algorithm: name: Missing or not a string"),
            ));
        };
        val_to_str(scope, nv)?
    } else {
        val_to_str(scope, h)?
    };
    match raw.to_ascii_uppercase().as_str() {
        "SHA-1" => Ok("SHA-1"),
        "SHA-256" => Ok("SHA-256"),
        "SHA-384" => Ok("SHA-384"),
        "SHA-512" => Ok("SHA-512"),
        _ => Err(sc_dom_err(
            scope,
            global,
            &format!("{pre}Algorithm: Unrecognized name"),
            "NotSupportedError",
        )),
    }
}

pub(super) fn require_buffer_member<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    alg: Local<'_, v8::Object>,
    member: &str,
    method: &str,
    param_tag: &str,
) -> Result<Vec<u8>, Local<'s, v8::Value>> {
    let pre = format!("Failed to execute '{method}' on 'SubtleCrypto': {param_tag}: {member}: ");
    let Some(v) = get_prop(scope, alg, member).filter(|v| !v.is_undefined()) else {
        return Err(sc_type_err(
            scope,
            &format!("{pre}Missing required property"),
        ));
    };
    if is_shared_buf(scope, v) || (!v.is_array_buffer() && !v.is_array_buffer_view()) {
        return Err(sc_type_err(scope, &format!("{pre}Not a BufferSource")));
    }
    Ok(to_bytes_vec(scope, v))
}

pub(super) fn check_buf_arg_type<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    v: Local<'_, v8::Value>,
    method: &str,
    idx: usize,
) -> Result<(), Local<'s, v8::Value>> {
    if is_shared_buf(scope, v) || (!v.is_array_buffer() && !v.is_array_buffer_view()) {
        return Err(sc_type_err(
            scope,
            &format!(
                "Failed to execute '{method}' on 'SubtleCrypto': parameter {idx} is not of type 'ArrayBuffer or ArrayBufferView'."
            ),
        ));
    }
    Ok(())
}

pub(super) fn require_buf_arg<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    v: Local<'_, v8::Value>,
    method: &str,
    idx: usize,
) -> Result<Vec<u8>, Local<'s, v8::Value>> {
    check_buf_arg_type(scope, v, method, idx)?;
    Ok(to_bytes_vec(scope, v))
}

pub(super) fn check_usage_strings<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    method: &str,
    usages: &[String],
) -> Result<(), Local<'s, v8::Value>> {
    for u in usages {
        if !KNOWN_USAGES.contains(&u.as_str()) {
            return Err(sc_type_err(
                scope,
                &format!(
                    "Failed to execute '{method}' on 'SubtleCrypto': Invalid keyUsages argument"
                ),
            ));
        }
    }
    Ok(())
}

pub(super) fn check_key_usages<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    usages: &[String],
    allowed: &[&str],
    is_public: bool,
) -> Result<(), Local<'s, v8::Value>> {
    if usages.is_empty() {
        if !is_public {
            return Err(sc_dom_err(
                scope,
                global,
                "Usages cannot be empty when creating a key.",
                "SyntaxError",
            ));
        }
        return Ok(());
    }
    for u in usages {
        if !allowed.contains(&u.as_str()) {
            return Err(sc_dom_err(
                scope,
                global,
                "Cannot create a key using the specified key usages.",
                "SyntaxError",
            ));
        }
    }
    Ok(())
}

pub(super) fn require_crypto_key<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    val: Local<'s, v8::Value>,
    method: &str,
    n: usize,
) -> Result<Local<'s, v8::Object>, Local<'s, v8::Value>> {
    if !is_crypto_key(scope, global, val) {
        return Err(sc_type_err(
            scope,
            &format!("Failed to execute '{method}' on 'SubtleCrypto': parameter {n} is not of type 'CryptoKey'."),
        ));
    }
    Local::<v8::Object>::try_from(val).map_err(|_| sc_type_err(scope, "Invalid CryptoKey"))
}

pub(super) fn require_format<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    fmt_val: Local<'_, v8::Value>,
    method: &str,
) -> Result<String, Local<'s, v8::Value>> {
    let fmt = val_to_str(scope, fmt_val)?;
    if !matches!(
        fmt.as_str(),
        "raw" | "raw-secret" | "raw-public" | "raw-seed" | "spki" | "pkcs8" | "jwk"
    ) {
        return Err(sc_type_err(
            scope,
            &format!(
                "Failed to execute '{method}' on 'SubtleCrypto': Invalid keyFormat argument: {fmt}"
            ),
        ));
    }
    Ok(fmt)
}

pub(super) fn require_base_key<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    base_key: Local<'_, v8::Object>,
    alg_name: &str,
    usage: &str,
) -> Result<(), Local<'s, v8::Value>> {
    let _ = key_material(scope, global, base_key.into())?;
    let k_alg_name = get_prop(scope, base_key, "algorithm")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|a| get_prop(scope, a, "name"))
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if k_alg_name != alg_name {
        return Err(sc_dom_err(
            scope,
            global,
            "key.algorithm does not match that of operation",
            "InvalidAccessError",
        ));
    }
    if !usage.is_empty() && !key_usages_vec(scope, base_key).iter().any(|u| u == usage) {
        return Err(sc_dom_err(
            scope,
            global,
            "key.usages does not permit this operation",
            "InvalidAccessError",
        ));
    }
    Ok(())
}

pub(super) fn jwk_require<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    jwk: Local<'_, v8::Object>,
    member: &str,
) -> Result<(), Local<'s, v8::Value>> {
    if get_prop(scope, jwk, member).is_none_or(|v| v.is_null_or_undefined()) {
        return Err(sc_dom_err(
            scope,
            global,
            &format!("The required JWK member \"{member}\" was missing"),
            "DataError",
        ));
    }
    Ok(())
}

pub(super) fn jwk_member_bytes<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    jwk: Local<'_, v8::Object>,
    member: &str,
) -> Result<Vec<u8>, Local<'s, v8::Value>> {
    let Some(sv) = get_prop(scope, jwk, member).filter(|v| v.is_string()) else {
        return Err(sc_dom_err(
            scope,
            global,
            &format!(
                "The JWK member \"{member}\" could not be base64url decoded or contained padding"
            ),
            "DataError",
        ));
    };
    let s = sv.to_rust_string_lossy(scope);
    b64url_decode_strict(&s).ok_or_else(|| {
        sc_dom_err(
            scope,
            global,
            &format!(
                "The JWK member \"{member}\" could not be base64url decoded or contained padding"
            ),
            "DataError",
        )
    })
}

pub(super) fn jwk_validate_common<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    jwk: Local<'_, v8::Object>,
    extractable: bool,
    usages: &[String],
    expected_alg: Option<&str>,
) -> Result<(), Local<'s, v8::Value>> {
    if let Some(exp) = expected_alg {
        if let Some(av) = get_prop(scope, jwk, "alg").filter(|v| !v.is_undefined()) {
            if !av.is_string() || av.to_rust_string_lossy(scope) != exp {
                return Err(sc_dom_err(
                    scope,
                    global,
                    "The JWK \"alg\" member was inconsistent with that specified by the Web Crypto call",
                    "DataError",
                ));
            }
        }
    }
    if let Some(uv) = get_prop(scope, jwk, "use").filter(|v| !v.is_undefined()) {
        let us = uv.to_rust_string_lossy(scope);
        let want = if uv.is_string() && (us == "sig" || us == "enc") {
            Some(us.as_str())
        } else {
            None
        };
        for u in usages {
            let cat = if u == "sign" || u == "verify" {
                "sig"
            } else {
                "enc"
            };
            if want != Some(cat) {
                return Err(sc_dom_err(
                    scope,
                    global,
                    "The JWK \"use\" member was inconsistent with that specified by the Web Crypto call. The JWK usage must be a superset of those requested",
                    "DataError",
                ));
            }
        }
    }
    if let Some(kops) =
        get_prop(scope, jwk, "key_ops").and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        let mut seen = HashSet::new();
        for i in 0..kops.length() {
            if let Some(op_v) = kops.get_index(scope, i) {
                let s = op_v.to_rust_string_lossy(scope);
                if !seen.insert(s) {
                    return Err(sc_dom_err(
                        scope,
                        global,
                        "The \"key_ops\" member of the JWK dictionary contains duplicate usages.",
                        "DataError",
                    ));
                }
            }
        }
        for u in usages {
            if !seen.contains(u) {
                return Err(sc_dom_err(
                    scope,
                    global,
                    "The JWK \"key_ops\" member was inconsistent with that specified by the Web Crypto call. The JWK usage must be a superset of those requested",
                    "DataError",
                ));
            }
        }
    }
    if get_prop(scope, jwk, "ext").is_some_and(|v| v.is_boolean() && !v.boolean_value(scope))
        && extractable
    {
        return Err(sc_dom_err(
            scope,
            global,
            "The \"ext\" member of the JWK dictionary is inconsistent what that specified by the Web Crypto call",
            "DataError",
        ));
    }
    Ok(())
}
