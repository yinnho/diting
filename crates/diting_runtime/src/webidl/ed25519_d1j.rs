//! Phase D1j: WebCrypto SubtleCrypto Ed25519 / X25519 (OKP) and task-boundary sleep yield wrapper.
//!
//! Replaces: `ed25519.js`

use v8::{self, FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_method, get_prop, set_prop, v8_str};
use super::crypto_keys_d1p::{
    b64url_decode_strict, bytes_to_ab, bytes_to_b64url_str, call_op_raw, check_buf_arg_type,
    check_key_usages, check_usage_strings, is_crypto_key, jwk_validate_common, key_material,
    key_usages_vec, make_key, normalize_algo, read_usages_arg, require_buf_arg, require_crypto_key,
    require_format, sc_dom_err, sc_reject, sc_resolve, sc_type_err, set_bool, set_str,
};
use super::dom_wrap_sel_d1h::mk_fn;
use super::fetch_helpers_d1j::{read_arr, read_bytes_from_val, vec_to_u8_array};
use super::finalize_window::{make_native_fn, RawCb};
use super::tail_dom_canvas::alloc_patch_slot;

pub(crate) fn ed25519_d1j_external_refs() -> [RawCb; 5] {
    [
        cb_ed25519_dispatch,
        cb_subtle_sleep_wrap,
        cb_subtle_sleep_then,
        cb_subtle_sleep_catch,
        cb_subtle_sleep_finish,
    ]
}

// =========================================================================
// SubtleCrypto OKP (`Ed25519` & `X25519`) + op_sleep(0) task-boundary yield
// =========================================================================

const ED_PKCS8: &[u8] = &[
    0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22, 0x04, 0x20,
];
const ED_SPKI: &[u8] = &[
    0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
];
const ED448_PKCS8: &[u8] = &[
    0x30, 0x47, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x71, 0x04, 0x3b, 0x04, 0x39,
];
const ED448_SPKI: &[u8] = &[
    0x30, 0x43, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x71, 0x03, 0x3a, 0x00,
];
const X_PKCS8: &[u8] = &[
    0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x6e, 0x04, 0x22, 0x04, 0x20,
];
const X_SPKI: &[u8] = &[
    0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x6e, 0x03, 0x21, 0x00,
];
const X448_PKCS8: &[u8] = &[
    0x30, 0x46, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x6f, 0x04, 0x3a, 0x04, 0x38,
];
const X448_SPKI: &[u8] = &[
    0x30, 0x42, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x6f, 0x03, 0x39, 0x00,
];

struct OkpSpec {
    name: &'static str,
    key_len: usize,
    is_ed: bool,
    pkcs8_hdr: &'static [u8],
    spki_hdr: &'static [u8],
    pub_op: &'static str,
    check_op: &'static str,
    pub_allowed: &'static [&'static str],
    priv_allowed: &'static [&'static str],
    all_allowed: &'static [&'static str],
}

fn okp_spec(name: &str) -> Option<OkpSpec> {
    match name {
        "Ed25519" => Some(OkpSpec {
            name: "Ed25519",
            key_len: 32,
            is_ed: true,
            pkcs8_hdr: ED_PKCS8,
            spki_hdr: ED_SPKI,
            pub_op: "op_subtle_ed25519_public",
            check_op: "op_subtle_ed25519_check",
            pub_allowed: &["verify"],
            priv_allowed: &["sign"],
            all_allowed: &["sign", "verify"],
        }),
        "Ed448" => Some(OkpSpec {
            name: "Ed448",
            key_len: 57,
            is_ed: true,
            pkcs8_hdr: ED448_PKCS8,
            spki_hdr: ED448_SPKI,
            pub_op: "op_subtle_ed448_public",
            check_op: "op_subtle_ed448_check",
            pub_allowed: &["verify"],
            priv_allowed: &["sign"],
            all_allowed: &["sign", "verify"],
        }),
        "X25519" => Some(OkpSpec {
            name: "X25519",
            key_len: 32,
            is_ed: false,
            pkcs8_hdr: X_PKCS8,
            spki_hdr: X_SPKI,
            pub_op: "op_subtle_x25519_public",
            check_op: "",
            pub_allowed: &[],
            priv_allowed: &["deriveKey", "deriveBits"],
            all_allowed: &["deriveKey", "deriveBits"],
        }),
        "X448" => Some(OkpSpec {
            name: "X448",
            key_len: 56,
            is_ed: false,
            pkcs8_hdr: X448_PKCS8,
            spki_hdr: X448_SPKI,
            pub_op: "op_subtle_x448_public",
            check_op: "",
            pub_allowed: &[],
            priv_allowed: &["deriveKey", "deriveBits"],
            all_allowed: &["deriveKey", "deriveBits"],
        }),
        _ => None,
    }
}

fn okp_key_alg(scope: &mut v8::PinScope<'_, '_>, key: Local<'_, v8::Object>) -> String {
    get_prop(scope, key, "algorithm")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|a| get_prop(scope, a, "name"))
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default()
}

#[allow(clippy::too_many_arguments)] // WebIDL OKP key builder marshals V8 scope + key metadata + raw buffers
fn okp_make_key<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    alg_name: &str,
    key_type: &str,
    extractable: bool,
    usages: &[String],
    seed: Option<&[u8]>,
    pub_b: &[u8],
) -> Result<Local<'s, v8::Object>, Local<'s, v8::Value>> {
    let alg = v8::Object::new(scope);
    set_str(scope, alg, "name", alg_name);
    let mat = v8::Object::new(scope);
    let sv: Local<v8::Value> = match seed {
        Some(s) => vec_to_u8_array(scope, s).into(),
        None => v8::null(scope).into(),
    };
    let pv = vec_to_u8_array(scope, pub_b);
    set_prop(scope, mat, "seed", sv);
    set_prop(scope, mat, "pub", pv.into());
    make_key(
        scope,
        global,
        key_type,
        extractable,
        alg.into(),
        usages,
        mat.into(),
    )
    .ok_or_else(|| sc_dom_err(scope, global, "", "OperationError"))
}

fn okp_valid_pub_point<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    spec: &OkpSpec,
    pub_b: &[u8],
) -> Result<(), Local<'s, v8::Value>> {
    if spec.is_ed {
        let pub_u8 = vec_to_u8_array(scope, pub_b);
        let ok = call_op_raw(scope, global, spec.check_op, &[pub_u8.into()])?;
        if !ok.boolean_value(scope) {
            return Err(sc_dom_err(
                scope,
                global,
                &format!("Invalid {} public key", spec.name),
                "DataError",
            ));
        }
    }
    Ok(())
}

// State slot layout (Array len 7):
// 0: unused/hooks, 1: subtle object, 2..7: orig [generateKey, importKey, exportKey, sign, verify]
unsafe extern "C" fn cb_ed25519_dispatch(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let (slot, kind) = (packed >> 3, packed & 7);
    let global = scope.get_current_context().global(scope);
    let Some(state) = read_arr(scope, global, slot) else {
        return;
    };
    let Some(subtle) = state.get_index(scope, 1) else {
        return;
    };
    fn orig_call<'s>(
        scope: &mut v8::PinScope<'s, '_>,
        state: Local<'s, v8::Array>,
        subtle: Local<'s, v8::Value>,
        args: &FunctionCallbackArguments<'s>,
        idx: u32,
        n: i32,
    ) -> Option<Local<'s, v8::Value>> {
        let f = state
            .get_index(scope, idx)
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
        let mut a = Vec::with_capacity(n as usize);
        for i in 0..n {
            a.push(args.get(i));
        }
        f.call(scope, subtle, &a)
    }

    match kind {
        // 0: generateKey(algorithm, extractable, keyUsages)
        0 => {
            let (alg_name, _) = match normalize_algo(scope, global, args.get(0)) {
                Ok(v) => v,
                Err(e) => {
                    rv.set(sc_reject(scope, e));
                    return;
                }
            };
            let Some(spec) = okp_spec(&alg_name) else {
                if let Some(r) = orig_call(scope, state, subtle, &args, 2, 3) {
                    rv.set(r);
                }
                return;
            };
            let res = (|| -> Result<Local<v8::Value>, Local<v8::Value>> {
                let ext = args.get(1).boolean_value(scope);
                let usages = read_usages_arg(scope, args.get(2))?;
                check_usage_strings(scope, "generateKey", &usages)?;
                for u in &usages {
                    if !spec.all_allowed.contains(&u.as_str()) {
                        return Err(sc_dom_err(
                            scope,
                            global,
                            "Cannot create a key using the specified key usages.",
                            "SyntaxError",
                        ));
                    }
                }
                let priv_u: Vec<String> = usages
                    .iter()
                    .filter(|u| spec.priv_allowed.contains(&u.as_str()))
                    .cloned()
                    .collect();
                if priv_u.is_empty() {
                    return Err(sc_dom_err(
                        scope,
                        global,
                        "Usages cannot be empty when creating a key.",
                        "SyntaxError",
                    ));
                }
                let pub_u: Vec<String> = usages
                    .iter()
                    .filter(|u| spec.pub_allowed.contains(&u.as_str()))
                    .cloned()
                    .collect();
                let n_seed = v8::Integer::new(scope, spec.key_len as i32);
                let seed_v = call_op_raw(scope, global, "op_random_bytes", &[n_seed.into()])?;
                let seed_b = read_bytes_from_val(scope, seed_v);
                let seed_u8 = vec_to_u8_array(scope, &seed_b);
                let pub_v = call_op_raw(scope, global, spec.pub_op, &[seed_u8.into()])?;
                let pub_b = read_bytes_from_val(scope, pub_v);
                let pk = okp_make_key(
                    scope, global, spec.name, "public", true, &pub_u, None, &pub_b,
                )?;
                let sk = okp_make_key(
                    scope,
                    global,
                    spec.name,
                    "private",
                    ext,
                    &priv_u,
                    Some(&seed_b),
                    &pub_b,
                )?;
                let pair = v8::Object::new(scope);
                set_prop(scope, pair, "publicKey", pk.into());
                set_prop(scope, pair, "privateKey", sk.into());
                Ok(pair.into())
            })();
            match res {
                Ok(v) => rv.set(sc_resolve(scope, v)),
                Err(e) => rv.set(sc_reject(scope, e)),
            }
        }
        // 1: importKey(format, keyData, algorithm, extractable, keyUsages)
        1 => {
            let fmt = match require_format(scope, args.get(0), "importKey") {
                Ok(f) => f,
                Err(e) => {
                    rv.set(sc_reject(scope, e));
                    return;
                }
            };
            let kd = args.get(1);
            if fmt == "jwk" {
                if kd.is_null_or_undefined()
                    || (!kd.is_object() && !kd.is_function())
                    || kd.is_array_buffer()
                    || kd.is_array_buffer_view()
                {
                    let e = sc_type_err(
                        scope,
                        "Failed to execute 'importKey' on 'SubtleCrypto': Invalid JWK argument",
                    );
                    rv.set(sc_reject(scope, e));
                    return;
                }
            } else if let Err(e) = check_buf_arg_type(scope, kd, "importKey", 2) {
                rv.set(sc_reject(scope, e));
                return;
            }
            let (alg_name, _) = match normalize_algo(scope, global, args.get(2)) {
                Ok(v) => v,
                Err(e) => {
                    rv.set(sc_reject(scope, e));
                    return;
                }
            };
            let Some(spec) = okp_spec(&alg_name) else {
                if let Some(r) = orig_call(scope, state, subtle, &args, 3, 5) {
                    rv.set(r);
                }
                return;
            };
            let res = (|| -> Result<Local<v8::Value>, Local<v8::Value>> {
                let ext = args.get(3).boolean_value(scope);
                let usages = read_usages_arg(scope, args.get(4))?;
                check_usage_strings(scope, "importKey", &usages)?;
                match fmt.as_str() {
                    "raw" | "raw-public" => {
                        let b = require_buf_arg(scope, kd, "importKey", 2)?;
                        check_key_usages(scope, global, &usages, spec.pub_allowed, true)?;
                        if b.len() != spec.key_len {
                            return Err(sc_dom_err(
                                scope,
                                global,
                                &format!("{} public key must be {} bytes", spec.name, spec.key_len),
                                "DataError",
                            ));
                        }
                        okp_valid_pub_point(scope, global, &spec, &b)?;
                        let k = okp_make_key(
                            scope, global, spec.name, "public", ext, &usages, None, &b,
                        )?;
                        Ok(k.into())
                    }
                    "spki" => {
                        let b = require_buf_arg(scope, kd, "importKey", 2)?;
                        check_key_usages(scope, global, &usages, spec.pub_allowed, true)?;
                        if b.len() != spec.spki_hdr.len() + spec.key_len
                            || !b.starts_with(spec.spki_hdr)
                        {
                            return Err(sc_dom_err(
                                scope,
                                global,
                                &format!("Invalid {} SPKI", spec.name),
                                "DataError",
                            ));
                        }
                        let pub_b = &b[spec.spki_hdr.len()..];
                        okp_valid_pub_point(scope, global, &spec, pub_b)?;
                        let k = okp_make_key(
                            scope, global, spec.name, "public", ext, &usages, None, pub_b,
                        )?;
                        Ok(k.into())
                    }
                    "pkcs8" => {
                        let b = require_buf_arg(scope, kd, "importKey", 2)?;
                        check_key_usages(scope, global, &usages, spec.priv_allowed, false)?;
                        if b.len() != spec.pkcs8_hdr.len() + spec.key_len
                            || !b.starts_with(spec.pkcs8_hdr)
                        {
                            return Err(sc_dom_err(
                                scope,
                                global,
                                &format!("Invalid {} PKCS#8", spec.name),
                                "DataError",
                            ));
                        }
                        let seed_b = &b[spec.pkcs8_hdr.len()..];
                        let seed_u8 = vec_to_u8_array(scope, seed_b);
                        let pub_v = call_op_raw(scope, global, spec.pub_op, &[seed_u8.into()])?;
                        let pub_b = read_bytes_from_val(scope, pub_v);
                        let k = okp_make_key(
                            scope,
                            global,
                            spec.name,
                            "private",
                            ext,
                            &usages,
                            Some(seed_b),
                            &pub_b,
                        )?;
                        Ok(k.into())
                    }
                    "jwk" => {
                        let Ok(jwk) = Local::<v8::Object>::try_from(kd) else {
                            return Err(sc_dom_err(scope, global, "Invalid OKP JWK", "DataError"));
                        };
                        let d_prop = get_prop(scope, jwk, "d").filter(|v| !v.is_undefined());
                        let is_priv = d_prop.is_some();
                        check_key_usages(
                            scope,
                            global,
                            &usages,
                            if is_priv {
                                spec.priv_allowed
                            } else {
                                spec.pub_allowed
                            },
                            !is_priv,
                        )?;
                        let kty = get_prop(scope, jwk, "kty");
                        let crv = get_prop(scope, jwk, "crv");
                        let x_v = get_prop(scope, jwk, "x");
                        if !kty.is_some_and(|v| {
                            v.is_string() && v.to_rust_string_lossy(scope) == "OKP"
                        }) || !crv.is_some_and(|v| {
                            v.is_string() && v.to_rust_string_lossy(scope) == spec.name
                        }) || !x_v.is_some_and(|v| v.is_string())
                        {
                            return Err(sc_dom_err(scope, global, "Invalid OKP JWK", "DataError"));
                        }
                        if spec.is_ed {
                            if let Some(av) =
                                get_prop(scope, jwk, "alg").filter(|v| !v.is_undefined())
                            {
                                let a = if av.is_string() {
                                    av.to_rust_string_lossy(scope)
                                } else {
                                    String::new()
                                };
                                if a != spec.name && a != "EdDSA" {
                                    return Err(sc_dom_err(
                                        scope,
                                        global,
                                        &format!("JWK 'alg' does not match {}", spec.name),
                                        "DataError",
                                    ));
                                }
                            }
                        }
                        if !usages.is_empty() {
                            if let Some(uv) =
                                get_prop(scope, jwk, "use").filter(|v| !v.is_undefined())
                            {
                                let want = if spec.is_ed { "sig" } else { "enc" };
                                if !uv.is_string() || uv.to_rust_string_lossy(scope) != want {
                                    return Err(sc_dom_err(
                                        scope,
                                        global,
                                        "JWK 'use' is inconsistent",
                                        "DataError",
                                    ));
                                }
                            }
                        }
                        jwk_validate_common(scope, global, jwk, ext, &usages, None)?;
                        let xs = x_v.unwrap().to_rust_string_lossy(scope);
                        let pub_b = b64url_decode_strict(&xs).ok_or_else(|| {
                            sc_dom_err(
                                scope,
                                global,
                                "The JWK member \"x\" could not be base64url decoded or contained padding",
                                "DataError",
                            )
                        })?;
                        if pub_b.len() != spec.key_len {
                            return Err(sc_dom_err(
                                scope,
                                global,
                                &format!("OKP JWK 'x' must be {} bytes", spec.key_len),
                                "DataError",
                            ));
                        }
                        if let Some(dv) = d_prop {
                            if !dv.is_string() {
                                return Err(sc_dom_err(
                                    scope,
                                    global,
                                    "The JWK member \"d\" must be a string",
                                    "DataError",
                                ));
                            }
                            let ds = dv.to_rust_string_lossy(scope);
                            let seed_b = b64url_decode_strict(&ds).ok_or_else(|| {
                                sc_dom_err(
                                    scope,
                                    global,
                                    "The JWK member \"d\" could not be base64url decoded or contained padding",
                                    "DataError",
                                )
                            })?;
                            if seed_b.len() != spec.key_len {
                                return Err(sc_dom_err(
                                    scope,
                                    global,
                                    &format!("OKP JWK 'd' must be {} bytes", spec.key_len),
                                    "DataError",
                                ));
                            }
                            let seed_u8 = vec_to_u8_array(scope, &seed_b);
                            let der_v = call_op_raw(scope, global, spec.pub_op, &[seed_u8.into()])?;
                            let der_b = read_bytes_from_val(scope, der_v);
                            if der_b != pub_b {
                                return Err(sc_dom_err(
                                    scope,
                                    global,
                                    "OKP JWK 'x' does not match 'd'",
                                    "DataError",
                                ));
                            }
                            let k = okp_make_key(
                                scope,
                                global,
                                spec.name,
                                "private",
                                ext,
                                &usages,
                                Some(&seed_b),
                                &der_b,
                            )?;
                            Ok(k.into())
                        } else {
                            okp_valid_pub_point(scope, global, &spec, &pub_b)?;
                            let k = okp_make_key(
                                scope, global, spec.name, "public", ext, &usages, None, &pub_b,
                            )?;
                            Ok(k.into())
                        }
                    }
                    _ => Err(sc_dom_err(
                        scope,
                        global,
                        &format!("Unsupported key format for {} keys: {fmt}", spec.name),
                        "NotSupportedError",
                    )),
                }
            })();
            match res {
                Ok(v) => rv.set(sc_resolve(scope, v)),
                Err(e) => rv.set(sc_reject(scope, e)),
            }
        }
        // 2: exportKey(format, key)
        2 => {
            let key = match require_crypto_key(scope, global, args.get(1), "exportKey", 2) {
                Ok(k) => k,
                Err(e) => {
                    rv.set(sc_reject(scope, e));
                    return;
                }
            };
            let fmt = match require_format(scope, args.get(0), "exportKey") {
                Ok(f) => f,
                Err(e) => {
                    rv.set(sc_reject(scope, e));
                    return;
                }
            };
            let k_alg = okp_key_alg(scope, key);
            let Some(spec) = okp_spec(&k_alg) else {
                if let Some(r) = orig_call(scope, state, subtle, &args, 4, 2) {
                    rv.set(r);
                }
                return;
            };
            let res = (|| -> Result<Local<v8::Value>, Local<v8::Value>> {
                let mat_v = key_material(scope, global, key.into())?;
                let m = Local::<v8::Object>::try_from(mat_v)
                    .map_err(|_| sc_dom_err(scope, global, "", "InvalidAccessError"))?;
                let ext =
                    get_prop(scope, key, "extractable").is_some_and(|v| v.boolean_value(scope));
                if !ext {
                    return Err(sc_dom_err(
                        scope,
                        global,
                        "Failed to execute 'exportKey' on 'SubtleCrypto': key is not extractable",
                        "InvalidAccessError",
                    ));
                }
                let kt = get_prop(scope, key, "type")
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                match fmt.as_str() {
                    "raw" | "raw-public" | "spki" => {
                        if kt != "public" {
                            return Err(sc_dom_err(
                                scope,
                                global,
                                "The key is not of the expected type",
                                "InvalidAccessError",
                            ));
                        }
                        let pub_b = get_prop(scope, m, "pub")
                            .map(|v| read_bytes_from_val(scope, v))
                            .unwrap_or_default();
                        if fmt != "spki" {
                            Ok(bytes_to_ab(scope, &pub_b).into())
                        } else {
                            let mut v = Vec::with_capacity(spec.spki_hdr.len() + pub_b.len());
                            v.extend_from_slice(spec.spki_hdr);
                            v.extend_from_slice(&pub_b);
                            Ok(bytes_to_ab(scope, &v).into())
                        }
                    }
                    "pkcs8" => {
                        if kt != "private" {
                            return Err(sc_dom_err(
                                scope,
                                global,
                                "The key is not of the expected type",
                                "InvalidAccessError",
                            ));
                        }
                        let seed_b = get_prop(scope, m, "seed")
                            .map(|v| read_bytes_from_val(scope, v))
                            .unwrap_or_default();
                        let mut v = Vec::with_capacity(spec.pkcs8_hdr.len() + seed_b.len());
                        v.extend_from_slice(spec.pkcs8_hdr);
                        v.extend_from_slice(&seed_b);
                        Ok(bytes_to_ab(scope, &v).into())
                    }
                    "jwk" => {
                        let jwk = v8::Object::new(scope);
                        if spec.name == "Ed25519" || spec.name == "Ed448" {
                            set_str(scope, jwk, "alg", spec.name);
                        }
                        set_str(scope, jwk, "crv", spec.name);
                        if kt == "private" {
                            let seed_b = get_prop(scope, m, "seed")
                                .map(|v| read_bytes_from_val(scope, v))
                                .unwrap_or_default();
                            set_str(scope, jwk, "d", &bytes_to_b64url_str(&seed_b));
                        }
                        set_bool(scope, jwk, "ext", ext);
                        let ucopy = get_prop(scope, key, "usages")
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                            .and_then(|u| call_method(scope, u, "slice", &[]))
                            .unwrap_or_else(|| v8::Array::new(scope, 0).into());
                        set_prop(scope, jwk, "key_ops", ucopy);
                        set_str(scope, jwk, "kty", "OKP");
                        let pub_b = get_prop(scope, m, "pub")
                            .map(|v| read_bytes_from_val(scope, v))
                            .unwrap_or_default();
                        set_str(scope, jwk, "x", &bytes_to_b64url_str(&pub_b));
                        Ok(jwk.into())
                    }
                    _ => Err(sc_dom_err(
                        scope,
                        global,
                        "Unsupported export key format for algorithm",
                        "NotSupportedError",
                    )),
                }
            })();
            match res {
                Ok(v) => rv.set(sc_resolve(scope, v)),
                Err(e) => rv.set(sc_reject(scope, e)),
            }
        }
        // 3: sign(algorithm, key, data)
        3 => {
            if !is_crypto_key(scope, global, args.get(1)) {
                if let Some(r) = orig_call(scope, state, subtle, &args, 5, 3) {
                    rv.set(r);
                }
                return;
            }
            let Ok(key) = Local::<v8::Object>::try_from(args.get(1)) else {
                return;
            };
            let (alg_name, alg_obj) = match normalize_algo(scope, global, args.get(0)) {
                Ok(v) => v,
                Err(e) => {
                    rv.set(sc_reject(scope, e));
                    return;
                }
            };
            let k_alg = okp_key_alg(scope, key);
            let is_ed_alg = alg_name == "Ed25519" || alg_name == "Ed448";
            let is_ed_key = k_alg == "Ed25519" || k_alg == "Ed448";
            if !is_ed_alg && !is_ed_key {
                if let Some(r) = orig_call(scope, state, subtle, &args, 5, 3) {
                    rv.set(r);
                }
                return;
            }
            let res = (|| -> Result<Local<v8::Value>, Local<v8::Value>> {
                let data = require_buf_arg(scope, args.get(2), "sign", 3)?;
                if !is_ed_alg {
                    if okp_spec(&alg_name).is_some() {
                        return Err(sc_dom_err(
                            scope,
                            global,
                            &format!("sign does not support {alg_name}"),
                            "NotSupportedError",
                        ));
                    }
                    return Err(sc_dom_err(
                        scope,
                        global,
                        "key.algorithm does not match that of operation",
                        "InvalidAccessError",
                    ));
                }
                if k_alg != alg_name {
                    return Err(sc_dom_err(
                        scope,
                        global,
                        "key.algorithm does not match that of operation",
                        "InvalidAccessError",
                    ));
                }
                let mat_v = key_material(scope, global, key.into())?;
                let m = Local::<v8::Object>::try_from(mat_v)
                    .map_err(|_| sc_dom_err(scope, global, "", "InvalidAccessError"))?;
                if !key_usages_vec(scope, key).iter().any(|u| u == "sign") {
                    return Err(sc_dom_err(
                        scope,
                        global,
                        "key.usages does not permit this operation",
                        "InvalidAccessError",
                    ));
                }
                if !get_prop(scope, key, "type")
                    .is_some_and(|v| v.to_rust_string_lossy(scope) == "private")
                {
                    return Err(sc_dom_err(
                        scope,
                        global,
                        "The key is not of the expected type",
                        "InvalidAccessError",
                    ));
                }
                let seed =
                    get_prop(scope, m, "seed").unwrap_or_else(|| v8::undefined(scope).into());
                let db = vec_to_u8_array(scope, &data);
                let sig_v = if alg_name == "Ed448" {
                    let ctx_b =
                        match get_prop(scope, alg_obj, "context").filter(|v| !v.is_undefined()) {
                            Some(cv) => {
                                let b = require_buf_arg(scope, cv, "sign", 1)?;
                                if b.len() > 255 {
                                    return Err(sc_dom_err(
                                        scope,
                                        global,
                                        "Ed448 context length must be at most 255 bytes",
                                        "OperationError",
                                    ));
                                }
                                b
                            }
                            None => Vec::new(),
                        };
                    let cb = vec_to_u8_array(scope, &ctx_b);
                    call_op_raw(
                        scope,
                        global,
                        "op_subtle_ed448_sign",
                        &[seed, db.into(), cb.into()],
                    )?
                } else {
                    call_op_raw(scope, global, "op_subtle_ed25519_sign", &[seed, db.into()])?
                };
                let sig_b = read_bytes_from_val(scope, sig_v);
                Ok(bytes_to_ab(scope, &sig_b).into())
            })();
            match res {
                Ok(v) => rv.set(sc_resolve(scope, v)),
                Err(e) => rv.set(sc_reject(scope, e)),
            }
        }
        // 4: verify(algorithm, key, signature, data)
        4 => {
            if !is_crypto_key(scope, global, args.get(1)) {
                if let Some(r) = orig_call(scope, state, subtle, &args, 6, 4) {
                    rv.set(r);
                }
                return;
            }
            let Ok(key) = Local::<v8::Object>::try_from(args.get(1)) else {
                return;
            };
            let (alg_name, alg_obj) = match normalize_algo(scope, global, args.get(0)) {
                Ok(v) => v,
                Err(e) => {
                    rv.set(sc_reject(scope, e));
                    return;
                }
            };
            let k_alg = okp_key_alg(scope, key);
            let is_ed_alg = alg_name == "Ed25519" || alg_name == "Ed448";
            let is_ed_key = k_alg == "Ed25519" || k_alg == "Ed448";
            if !is_ed_alg && !is_ed_key {
                if let Some(r) = orig_call(scope, state, subtle, &args, 6, 4) {
                    rv.set(r);
                }
                return;
            }
            let res = (|| -> Result<Local<v8::Value>, Local<v8::Value>> {
                let sig = require_buf_arg(scope, args.get(2), "verify", 3)?;
                let data = require_buf_arg(scope, args.get(3), "verify", 4)?;
                if !is_ed_alg {
                    if okp_spec(&alg_name).is_some() {
                        return Err(sc_dom_err(
                            scope,
                            global,
                            &format!("verify does not support {alg_name}"),
                            "NotSupportedError",
                        ));
                    }
                    return Err(sc_dom_err(
                        scope,
                        global,
                        "key.algorithm does not match that of operation",
                        "InvalidAccessError",
                    ));
                }
                if k_alg != alg_name {
                    return Err(sc_dom_err(
                        scope,
                        global,
                        "key.algorithm does not match that of operation",
                        "InvalidAccessError",
                    ));
                }
                let mat_v = key_material(scope, global, key.into())?;
                let m = Local::<v8::Object>::try_from(mat_v)
                    .map_err(|_| sc_dom_err(scope, global, "", "InvalidAccessError"))?;
                if !key_usages_vec(scope, key).iter().any(|u| u == "verify") {
                    return Err(sc_dom_err(
                        scope,
                        global,
                        "key.usages does not permit this operation",
                        "InvalidAccessError",
                    ));
                }
                if !get_prop(scope, key, "type")
                    .is_some_and(|v| v.to_rust_string_lossy(scope) == "public")
                {
                    return Err(sc_dom_err(
                        scope,
                        global,
                        "The key is not of the expected type",
                        "InvalidAccessError",
                    ));
                }
                let pub_k =
                    get_prop(scope, m, "pub").unwrap_or_else(|| v8::undefined(scope).into());
                let sb = vec_to_u8_array(scope, &sig);
                let db = vec_to_u8_array(scope, &data);
                if alg_name == "Ed448" {
                    let ctx_b =
                        match get_prop(scope, alg_obj, "context").filter(|v| !v.is_undefined()) {
                            Some(cv) => {
                                let b = require_buf_arg(scope, cv, "verify", 1)?;
                                if b.len() > 255 {
                                    return Err(sc_dom_err(
                                        scope,
                                        global,
                                        "Ed448 context length must be at most 255 bytes",
                                        "OperationError",
                                    ));
                                }
                                b
                            }
                            None => Vec::new(),
                        };
                    let cb = vec_to_u8_array(scope, &ctx_b);
                    call_op_raw(
                        scope,
                        global,
                        "op_subtle_ed448_verify",
                        &[pub_k, sb.into(), db.into(), cb.into()],
                    )
                } else {
                    call_op_raw(
                        scope,
                        global,
                        "op_subtle_ed25519_verify",
                        &[pub_k, sb.into(), db.into()],
                    )
                }
            })();
            match res {
                Ok(v) => rv.set(sc_resolve(scope, v)),
                Err(e) => rv.set(sc_reject(scope, e)),
            }
        }
        _ => {}
    }
}

// op_sleep(0) task-boundary wrapper for all 12 subtle methods
unsafe extern "C" fn cb_subtle_sleep_finish(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let is_err = ctx
        .get_index(scope, 0)
        .is_some_and(|v| v.boolean_value(scope));
    let val = ctx
        .get_index(scope, 1)
        .unwrap_or_else(|| v8::undefined(scope).into());
    if is_err {
        scope.throw_exception(val);
    } else {
        rv.set(val);
    }
}

fn sleep_then_settle<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    is_err: bool,
    val: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let ops =
        get_prop(scope, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let zero = v8::Integer::new(scope, 0);
    let sleep_p = call_method(scope, ops, "op_sleep", &[zero.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let ctx = v8::Array::new(scope, 2);
    let eb = v8::Boolean::new(scope, is_err);
    ctx.set_index(scope, 0, eb.into());
    ctx.set_index(scope, 1, val);
    let fin = mk_fn(scope, cb_subtle_sleep_finish, "", 0, ctx.into());
    call_method(scope, sleep_p, "then", &[fin.into()])
}

unsafe extern "C" fn cb_subtle_sleep_then(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    if let Some(p) = sleep_then_settle(scope, global, false, args.get(0)) {
        rv.set(p);
    } else {
        rv.set(args.get(0));
    }
}

unsafe extern "C" fn cb_subtle_sleep_catch(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    if let Some(p) = sleep_then_settle(scope, global, true, args.get(0)) {
        rv.set(p);
    } else {
        scope.throw_exception(args.get(0));
    }
}

unsafe extern "C" fn cb_subtle_sleep_wrap(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let (slot, idx) = (packed >> 4, (packed & 15) as u32);
    let global = scope.get_current_context().global(scope);
    let Some(impl_fn) = read_arr(scope, global, slot)
        .and_then(|a| a.get_index(scope, idx))
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let mut call_args = Vec::with_capacity(args.length() as usize);
    for i in 0..args.length() {
        call_args.push(args.get(i));
    }
    let res = {
        v8::tc_scope!(let tc, scope);
        match impl_fn.call(tc, args.this().into(), &call_args) {
            Some(v) => Ok(v),
            None => {
                let ex = tc.exception().unwrap_or_else(|| v8::undefined(tc).into());
                tc.reset();
                Err(ex)
            }
        }
    };
    match res {
        Err(ex) => {
            if let Some(p) = sleep_then_settle(scope, global, true, ex) {
                rv.set(p);
            } else {
                rv.set(sc_reject(scope, ex));
            }
        }
        Ok(val) => {
            if let Some(pctor) = get_prop(scope, global, "Promise")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if let Some(p) = call_method(scope, pctor, "resolve", &[val])
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let on_ok = make_native_fn(scope, cb_subtle_sleep_then, "", 1, None).unwrap();
                    let on_err = make_native_fn(scope, cb_subtle_sleep_catch, "", 1, None).unwrap();
                    if let Some(chained) =
                        call_method(scope, p, "then", &[on_ok.into(), on_err.into()])
                    {
                        rv.set(chained);
                        return;
                    }
                }
            }
            rv.set(val);
        }
    }
}

pub fn install_ed25519(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let Some(hooks) = get_prop(scope, global, "__diting_subtle_hooks")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(subtle) = get_prop(scope, global, "crypto")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "subtle"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let hk = v8_str(scope, "__diting_subtle_hooks");
    global.delete(scope, hk.into());

    let state = v8::Array::new(scope, 7);
    state.set_index(scope, 0, hooks.into());
    state.set_index(scope, 1, subtle.into());
    let ed_methods = [
        ("generateKey", 3, 0),
        ("importKey", 5, 1),
        ("exportKey", 2, 2),
        ("sign", 3, 3),
        ("verify", 4, 4),
    ];
    for (name, _, k) in ed_methods {
        let orig = get_prop(scope, subtle, name).unwrap_or_else(|| v8::undefined(scope).into());
        state.set_index(scope, 2 + k as u32, orig);
    }
    let slot = alloc_patch_slot(scope, global, state.into());
    for (name, len, k) in ed_methods {
        let d: Local<v8::Value> = v8::Integer::new(scope, (slot << 3) | k).into();
        let f = mk_fn(scope, cb_ed25519_dispatch, name, len, d);
        set_prop(scope, subtle, name, f.into());
    }

    let all_names = [
        "encrypt",
        "decrypt",
        "sign",
        "verify",
        "digest",
        "generateKey",
        "deriveKey",
        "deriveBits",
        "importKey",
        "exportKey",
        "wrapKey",
        "unwrapKey",
    ];
    let wrap_arr = v8::Array::new(scope, all_names.len() as i32);
    let wslot = alloc_patch_slot(scope, global, wrap_arr.into());
    for (i, name) in all_names.iter().enumerate() {
        let Some(impl_fn) =
            get_prop(scope, subtle, name).and_then(|v| Local::<v8::Function>::try_from(v).ok())
        else {
            continue;
        };
        let len = get_prop(scope, impl_fn.into(), "length")
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(0);
        wrap_arr.set_index(scope, i as u32, impl_fn.into());
        let d: Local<v8::Value> = v8::Integer::new(scope, (wslot << 4) | (i as i32)).into();
        let wf = mk_fn(scope, cb_subtle_sleep_wrap, name, len, d);
        set_prop(scope, subtle, name, wf.into());
    }
}
