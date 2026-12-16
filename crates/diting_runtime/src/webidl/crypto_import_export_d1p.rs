//! Phase D1p (split): Native `SubtleCrypto` `digest`, `importKey`, and `exportKey`.

use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_method, get_prop, set_prop, v8_str};
use super::crypto_asym_d1p::{
    call_ec_import_op, ec_material, ec_usages_for, ecdsa_coord_len, ecdsa_jwk_alg, ecdsa_unflat,
    kem_import, kem_pkcs8, kem_pub_len, kem_spki, kem_supports_der, make_ec_mat, rsa_face,
    rsa_import_key, rsa_material,
};
use super::crypto_cipher_kdf_d1p::is_kdf;
use super::crypto_keys_d1p::{
    bytes_to_ab, bytes_to_b64url_str, call_op_raw, check_buf_arg_type, check_key_usages,
    check_usage_strings, enforce_int_member, jwk_member_bytes, jwk_require, jwk_validate_common,
    key_material, make_key, normalize_algo, normalize_for, normalize_hash, read_usages_arg,
    require_buf_arg, require_crypto_key, require_format, require_hash_param, sc_dom_err, sc_reject,
    sc_resolve, sc_type_err, set_bool, set_str, val_to_str, IMPORT_ALGS, ULONG,
};
use super::crypto_subtle_d1p::crypto_modern_d1p::{
    is_argon2, is_kmac, is_xof_digest, mldsa_export_key, mldsa_import_key, mldsa_pub_len,
    xof_digest,
};
use super::fetch_helpers_d1j::{read_bytes_from_val, vec_to_u8_array};

fn key_algorithm_for<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    alg_name: &str,
    alg_obj: Local<'_, v8::Object>,
    bytes: &[u8],
    explicit_len: Option<u64>,
) -> Result<Local<'s, v8::Object>, Local<'s, v8::Value>> {
    match alg_name {
        "HMAC" => {
            let h_val =
                get_prop(scope, alg_obj, "hash").unwrap_or_else(|| v8::undefined(scope).into());
            let hash = normalize_hash(scope, global, h_val)?;
            let out = v8::Object::new(scope);
            let ho = v8::Object::new(scope);
            set_str(scope, ho, "name", hash);
            let len = explicit_len.unwrap_or((bytes.len() * 8) as u64);
            set_str(scope, out, "name", "HMAC");
            set_prop(scope, out, "hash", ho.into());
            let lv = v8::Number::new(scope, len as f64);
            set_prop(scope, out, "length", lv.into());
            Ok(out)
        }
        "AES-CTR" | "AES-CBC" | "AES-GCM" | "AES-KW" | "AES-OCB" => {
            if !matches!(bytes.len(), 16 | 24 | 32) {
                return Err(sc_dom_err(
                    scope,
                    global,
                    "AES key data must be 128, 192, or 256 bits",
                    "DataError",
                ));
            }
            let out = v8::Object::new(scope);
            set_str(scope, out, "name", alg_name);
            let lv = v8::Integer::new_from_unsigned(scope, (bytes.len() * 8) as u32);
            set_prop(scope, out, "length", lv.into());
            Ok(out)
        }
        "ChaCha20-Poly1305" => {
            if bytes.len() != 32 {
                return Err(sc_dom_err(
                    scope,
                    global,
                    "ChaCha20-Poly1305 key data must be 256 bits",
                    "DataError",
                ));
            }
            let out = v8::Object::new(scope);
            set_str(scope, out, "name", "ChaCha20-Poly1305");
            Ok(out)
        }
        "KMAC128" | "KMAC256" => {
            let out = v8::Object::new(scope);
            set_str(scope, out, "name", alg_name);
            let len = explicit_len.unwrap_or((bytes.len() * 8) as u64);
            let lv = v8::Number::new(scope, len as f64);
            set_prop(scope, out, "length", lv.into());
            Ok(out)
        }
        _ => Err(sc_dom_err(
            scope,
            global,
            &format!("Unsupported key algorithm: {alg_name}"),
            "NotSupportedError",
        )),
    }
}

fn parse_aes_jwk_alg(s: &str) -> Option<(usize, &str)> {
    let rest = s.strip_prefix('A')?;
    let (bits, mode) = if let Some(m) = rest.strip_prefix("128") {
        (128, m)
    } else if let Some(m) = rest.strip_prefix("192") {
        (192, m)
    } else {
        let m = rest.strip_prefix("256")?;
        (256, m)
    };
    if matches!(mode, "GCM" | "CBC" | "CTR" | "KW" | "OCB") {
        Some((bits, mode))
    } else {
        None
    }
}

fn ec_import_pub_mat<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    crv: &str,
    bytes: &[u8],
) -> Result<Local<'s, v8::Object>, Local<'s, v8::Value>> {
    let cv = v8_str(scope, crv);
    let bv = vec_to_u8_array(scope, bytes);
    let flat = call_ec_import_op(
        scope,
        global,
        "op_subtle_ecdsa_import_public",
        &[cv.into(), bv.into()],
    )?;
    let p = ecdsa_unflat(&flat);
    Ok(make_ec_mat(scope, crv, None, &p[1], None, &p[3]))
}

fn ec_import_priv_mat<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    crv: &str,
    is_sc: bool,
    bytes: &[u8],
    exp_s1: &[u8],
) -> Result<Local<'s, v8::Object>, Local<'s, v8::Value>> {
    let cv = v8_str(scope, crv);
    let sv = v8::Boolean::new(scope, is_sc);
    let bv = vec_to_u8_array(scope, bytes);
    let ev = vec_to_u8_array(scope, exp_s1);
    let flat = call_ec_import_op(
        scope,
        global,
        "op_subtle_ecdsa_import_private",
        &[cv.into(), sv.into(), bv.into(), ev.into()],
    )?;
    let p = ecdsa_unflat(&flat);
    Ok(make_ec_mat(
        scope,
        crv,
        Some(&p[0]),
        &p[1],
        Some(&p[2]),
        &p[3],
    ))
}

fn ec_jwk_coord<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    jwk: Local<'_, v8::Object>,
    mem: &str,
    coord_len: usize,
) -> Result<Vec<u8>, Local<'s, v8::Value>> {
    jwk_require(scope, global, jwk, mem)?;
    let b = if get_prop(scope, jwk, mem)
        .is_some_and(|v| v.is_string() && v.to_rust_string_lossy(scope).is_empty())
    {
        Vec::new()
    } else {
        jwk_member_bytes(scope, global, jwk, mem)?
    };
    if b.len() != coord_len {
        return Err(sc_dom_err(
            scope,
            global,
            &format!(
                "The JWK's \"{mem}\" member defines an octet string of length {} bytes but should be {coord_len}",
                b.len()
            ),
            "DataError",
        ));
    }
    Ok(b)
}

fn clone_key_usages<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    key: Local<'_, v8::Object>,
) -> Local<'s, v8::Value> {
    get_prop(scope, key, "usages")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|o| call_method(scope, o, "slice", &[]))
        .unwrap_or_else(|| v8::Array::new(scope, 0).into())
}

pub(super) unsafe extern "C" fn cb_sc_digest(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let res = (|| -> Result<Local<v8::Value>, Local<v8::Value>> {
        check_buf_arg_type(scope, args.get(1), "digest", 2)?;
        let (name, alg) = normalize_algo(scope, global, args.get(0))?;
        let canonical = super::crypto_keys_d1p::known_algo_name(&name.to_ascii_uppercase())
            .map(|s| s.to_string())
            .unwrap_or(name);
        if is_xof_digest(&canonical) {
            return xof_digest(scope, global, &canonical, alg, args.get(1));
        }
        let in_b = require_buf_arg(scope, args.get(1), "digest", 2)?;
        if !matches!(
            canonical.as_str(),
            "SHA-1"
                | "SHA-256"
                | "SHA-384"
                | "SHA-512"
                | "SHA-512/224"
                | "SHA-512/256"
                | "SHA3-256"
                | "SHA3-384"
                | "SHA3-512"
        ) {
            return Err(sc_dom_err(
                scope,
                global,
                "Unrecognized algorithm name",
                "NotSupportedError",
            ));
        }
        let nv = v8_str(scope, &canonical);
        let db = vec_to_u8_array(scope, &in_b);
        let out = call_op_raw(scope, global, "op_subtle_digest", &[nv.into(), db.into()])?;
        let rb = read_bytes_from_val(scope, out);
        Ok(bytes_to_ab(scope, &rb).into())
    })();
    match res {
        Ok(v) => rv.set(sc_resolve(scope, v)),
        Err(e) => rv.set(sc_reject(scope, e)),
    }
}

pub(super) unsafe extern "C" fn cb_sc_import_key(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let res = (|| -> Result<Local<v8::Value>, Local<v8::Value>> {
        let format = require_format(scope, args.get(0), "importKey")?;
        let key_data = args.get(1);
        if format == "jwk" {
            if key_data.is_null_or_undefined()
                || (!key_data.is_object() && !key_data.is_function())
                || key_data.is_array_buffer()
                || key_data.is_array_buffer_view()
            {
                return Err(sc_type_err(
                    scope,
                    "Failed to execute 'importKey' on 'SubtleCrypto': Invalid JWK argument",
                ));
            }
        } else {
            check_buf_arg_type(scope, key_data, "importKey", 2)?;
        }
        let algorithm = args.get(2);
        let extractable = args.get(3).boolean_value(scope);
        let usages = read_usages_arg(scope, args.get(4))?;
        check_usage_strings(scope, "importKey", &usages)?;

        let (maybe_kem, _) = normalize_algo(scope, global, algorithm)?;
        if kem_pub_len(&maybe_kem).is_some() {
            let k = kem_import(
                scope,
                global,
                &format,
                key_data,
                &maybe_kem,
                extractable,
                &usages,
            )?;
            return Ok(k.into());
        }
        if mldsa_pub_len(&maybe_kem).is_some() {
            let k = mldsa_import_key(
                scope,
                global,
                &format,
                key_data,
                &maybe_kem,
                extractable,
                &usages,
            )?;
            return Ok(k.into());
        }

        let (alg_name, alg) = normalize_for(scope, global, algorithm, "importKey", &IMPORT_ALGS)?;
        if alg_name == "ECDSA" || alg_name == "ECDH" {
            let Some(crv_val) = get_prop(scope, alg, "namedCurve").filter(|v| !v.is_undefined())
            else {
                return Err(sc_type_err(
                    scope,
                    "Failed to execute 'importKey' on 'SubtleCrypto': EcKeyImportParams: namedCurve: Missing required property",
                ));
            };
            let crv = val_to_str(scope, crv_val)?;
            let Some(coord_len) = ecdsa_coord_len(&crv) else {
                return Err(sc_dom_err(
                    scope,
                    global,
                    &format!("Unrecognized namedCurve '{crv}'"),
                    "NotSupportedError",
                ));
            };
            let (ktype, m) = match format.as_str() {
                "raw" | "raw-public" | "spki" => {
                    let kb = require_buf_arg(scope, key_data, "importKey", 2)?;
                    check_key_usages(
                        scope,
                        global,
                        &usages,
                        ec_usages_for(&alg_name, "public"),
                        true,
                    )?;
                    let mat = ec_import_pub_mat(scope, global, &crv, &kb)?;
                    ("public", mat)
                }
                "pkcs8" => {
                    let kb = require_buf_arg(scope, key_data, "importKey", 2)?;
                    check_key_usages(
                        scope,
                        global,
                        &usages,
                        ec_usages_for(&alg_name, "private"),
                        false,
                    )?;
                    let mat = ec_import_priv_mat(scope, global, &crv, false, &kb, &[])?;
                    ("private", mat)
                }
                "jwk" => {
                    let Ok(jwk) = Local::<v8::Object>::try_from(key_data) else {
                        return Err(sc_dom_err(
                            scope,
                            global,
                            "The JWK \"kty\" member was not \"EC\"",
                            "DataError",
                        ));
                    };
                    if !get_prop(scope, jwk, "kty")
                        .is_some_and(|v| v.is_string() && v.to_rust_string_lossy(scope) == "EC")
                    {
                        return Err(sc_dom_err(
                            scope,
                            global,
                            "The JWK \"kty\" member was not \"EC\"",
                            "DataError",
                        ));
                    }
                    let is_priv = get_prop(scope, jwk, "d").is_some_and(|v| !v.is_undefined());
                    check_key_usages(
                        scope,
                        global,
                        &usages,
                        ec_usages_for(&alg_name, if is_priv { "private" } else { "public" }),
                        !is_priv,
                    )?;
                    let exp_alg = if alg_name == "ECDSA" {
                        ecdsa_jwk_alg(&crv)
                    } else {
                        None
                    };
                    jwk_validate_common(scope, global, jwk, extractable, &usages, exp_alg)?;
                    let Some(crv_v) = get_prop(scope, jwk, "crv").filter(|v| !v.is_undefined())
                    else {
                        return Err(sc_dom_err(
                            scope,
                            global,
                            "The required JWK member \"crv\" was missing",
                            "DataError",
                        ));
                    };
                    if !crv_v.is_string() || crv_v.to_rust_string_lossy(scope) != crv {
                        return Err(sc_dom_err(
                            scope,
                            global,
                            "The JWK's \"crv\" member specifies a different curve than requested",
                            "DataError",
                        ));
                    }
                    let x = ec_jwk_coord(scope, global, jwk, "x", coord_len)?;
                    let y = ec_jwk_coord(scope, global, jwk, "y", coord_len)?;
                    let mut point = vec![0u8; coord_len * 2 + 1];
                    point[0] = 4;
                    point[1..1 + coord_len].copy_from_slice(&x);
                    point[1 + coord_len..].copy_from_slice(&y);
                    if is_priv {
                        let d = ec_jwk_coord(scope, global, jwk, "d", coord_len)?;
                        let _ = ec_import_pub_mat(scope, global, &crv, &point)?;
                        let mat = ec_import_priv_mat(scope, global, &crv, true, &d, &point)?;
                        ("private", mat)
                    } else {
                        let mat = ec_import_pub_mat(scope, global, &crv, &point)?;
                        ("public", mat)
                    }
                }
                _ => {
                    return Err(sc_dom_err(
                        scope,
                        global,
                        &format!("Unsupported key format for EC keys: {format}"),
                        "NotSupportedError",
                    ));
                }
            };
            let alg_o = v8::Object::new(scope);
            set_str(scope, alg_o, "name", &alg_name);
            set_str(scope, alg_o, "namedCurve", &crv);
            let k = make_key(
                scope,
                global,
                ktype,
                extractable,
                alg_o.into(),
                &usages,
                m.into(),
            )
            .ok_or_else(|| sc_dom_err(scope, global, "", "OperationError"))?;
            return Ok(k.into());
        }

        if matches!(
            alg_name.as_str(),
            "RSA-OAEP" | "RSASSA-PKCS1-v1_5" | "RSA-PSS"
        ) {
            let k = rsa_import_key(
                scope,
                global,
                &format,
                key_data,
                &alg_name,
                alg,
                extractable,
                &usages,
            )?;
            return Ok(k.into());
        }

        if is_kdf(&alg_name) {
            let fmt_ok = if is_argon2(&alg_name) {
                format == "raw-secret"
            } else {
                format == "raw" || format == "raw-secret"
            };
            if !fmt_ok {
                return Err(sc_dom_err(
                    scope,
                    global,
                    "Unsupported import key format for algorithm",
                    "NotSupportedError",
                ));
            }
            let kb = require_buf_arg(scope, key_data, "importKey", 2)?;
            if usages.iter().any(|u| u != "deriveKey" && u != "deriveBits") {
                return Err(sc_dom_err(
                    scope,
                    global,
                    "Cannot create a key using the specified key usages.",
                    "SyntaxError",
                ));
            }
            if extractable {
                return Err(sc_dom_err(
                    scope,
                    global,
                    "KDF keys must set extractable=false",
                    "SyntaxError",
                ));
            }
            if usages.is_empty() {
                return Err(sc_dom_err(
                    scope,
                    global,
                    "Usages cannot be empty when creating a key.",
                    "SyntaxError",
                ));
            }
            let alg_o = v8::Object::new(scope);
            set_str(scope, alg_o, "name", &alg_name);
            let mat = vec_to_u8_array(scope, &kb);
            let k = make_key(
                scope,
                global,
                "secret",
                false,
                alg_o.into(),
                &usages,
                mat.into(),
            )
            .ok_or_else(|| sc_dom_err(scope, global, "", "OperationError"))?;
            return Ok(k.into());
        }

        let is_modern_sym = matches!(
            alg_name.as_str(),
            "AES-OCB" | "ChaCha20-Poly1305" | "KMAC128" | "KMAC256"
        );
        let (bytes, jwk_opt) = match format.as_str() {
            "raw" if is_modern_sym => {
                return Err(sc_dom_err(
                    scope,
                    global,
                    "Unsupported import key format for algorithm",
                    "NotSupportedError",
                ));
            }
            "raw" | "raw-secret" => (require_buf_arg(scope, key_data, "importKey", 2)?, None),
            "jwk" => {
                let Ok(jwk) = Local::<v8::Object>::try_from(key_data) else {
                    return Err(sc_dom_err(
                        scope,
                        global,
                        "The JWK \"kty\" member was not \"oct\"",
                        "DataError",
                    ));
                };
                if !get_prop(scope, jwk, "kty")
                    .is_some_and(|v| v.is_string() && v.to_rust_string_lossy(scope) == "oct")
                {
                    return Err(sc_dom_err(
                        scope,
                        global,
                        "The JWK \"kty\" member was not \"oct\"",
                        "DataError",
                    ));
                }
                jwk_require(scope, global, jwk, "k")?;
                let b = if get_prop(scope, jwk, "k")
                    .is_some_and(|v| v.is_string() && v.to_rust_string_lossy(scope).is_empty())
                {
                    Vec::new()
                } else {
                    jwk_member_bytes(scope, global, jwk, "k")?
                };
                (b, Some(jwk))
            }
            _ => {
                return Err(sc_dom_err(
                    scope,
                    global,
                    "Only 'raw' and symmetric 'jwk' key formats are supported",
                    "NotSupportedError",
                ));
            }
        };

        let mut expected_alg: Option<String> = None;
        let mut explicit_len: Option<u64> = None;
        if alg_name == "HMAC" {
            let hash = require_hash_param(scope, global, alg, "importKey", "HmacImportParams")?;
            if bytes.is_empty() {
                return Err(sc_dom_err(
                    scope,
                    global,
                    "HMAC key data must not be empty",
                    "DataError",
                ));
            }
            if let Some(l_val) = enforce_int_member(
                scope,
                alg,
                "length",
                "importKey",
                "HmacImportParams",
                ULONG,
                true,
            )? {
                let b8 = (bytes.len() as u64) * 8;
                if l_val > b8 || l_val <= b8 - 8 {
                    return Err(sc_dom_err(
                        scope,
                        global,
                        "The optional HMAC key length must be shorter than the key data, and by no more than 7 bits.",
                        "DataError",
                    ));
                }
                explicit_len = Some(l_val);
            }
            check_key_usages(scope, global, &usages, &["sign", "verify"], false)?;
            expected_alg = Some(format!("HS{}", &hash[4..]));
        } else if is_kmac(&alg_name) {
            if let Some(l_val) = enforce_int_member(
                scope,
                alg,
                "length",
                "importKey",
                "KmacImportParams",
                ULONG,
                true,
            )? {
                let b8 = (bytes.len() as u64) * 8;
                if l_val > b8 || l_val <= b8.saturating_sub(8) {
                    return Err(sc_dom_err(
                        scope,
                        global,
                        "The optional KMAC key length must be shorter than the key data, and by no more than 7 bits.",
                        "DataError",
                    ));
                }
                explicit_len = Some(l_val);
            }
            check_key_usages(scope, global, &usages, &["sign", "verify"], false)?;
            expected_alg = Some(
                if alg_name == "KMAC128" {
                    "K128"
                } else {
                    "K256"
                }
                .to_string(),
            );
        } else if alg_name == "ChaCha20-Poly1305" {
            check_key_usages(
                scope,
                global,
                &usages,
                &["encrypt", "decrypt", "wrapKey", "unwrapKey"],
                false,
            )?;
            if bytes.len() != 32 {
                return Err(sc_dom_err(
                    scope,
                    global,
                    "ChaCha20-Poly1305 key data must be 256 bits",
                    "DataError",
                ));
            }
            expected_alg = Some("C20P".to_string());
        } else if matches!(
            alg_name.as_str(),
            "AES-CTR" | "AES-CBC" | "AES-GCM" | "AES-KW" | "AES-OCB"
        ) {
            let allowed: &[&str] = if alg_name == "AES-KW" {
                &["wrapKey", "unwrapKey"]
            } else {
                &["encrypt", "decrypt", "wrapKey", "unwrapKey"]
            };
            check_key_usages(scope, global, &usages, allowed, false)?;
            if let Some(jwk) = jwk_opt {
                if let Some(av) = get_prop(scope, jwk, "alg").filter(|v| !v.is_undefined()) {
                    let astr = if av.is_string() {
                        av.to_rust_string_lossy(scope)
                    } else {
                        String::new()
                    };
                    let Some((abits, amode)) = parse_aes_jwk_alg(&astr) else {
                        return Err(sc_dom_err(
                            scope,
                            global,
                            "The JWK \"alg\" member was inconsistent with that specified by the Web Crypto call",
                            "DataError",
                        ));
                    };
                    if amode != &alg_name[4..] {
                        return Err(sc_dom_err(
                            scope,
                            global,
                            "The JWK \"alg\" member was inconsistent with that specified by the Web Crypto call",
                            "DataError",
                        ));
                    }
                    if abits != bytes.len() * 8 {
                        return Err(sc_dom_err(
                            scope,
                            global,
                            "The JWK \"k\" member did not include the right length of key data for the given algorithm.",
                            "DataError",
                        ));
                    }
                }
            }
        }
        if let Some(jwk) = jwk_opt {
            jwk_validate_common(
                scope,
                global,
                jwk,
                extractable,
                &usages,
                expected_alg.as_deref(),
            )?;
        }
        let ka = key_algorithm_for(scope, global, &alg_name, alg, &bytes, explicit_len)?;
        let mat = vec_to_u8_array(scope, &bytes);
        let k = make_key(
            scope,
            global,
            "secret",
            extractable,
            ka.into(),
            &usages,
            mat.into(),
        )
        .ok_or_else(|| sc_dom_err(scope, global, "", "OperationError"))?;
        Ok(k.into())
    })();
    match res {
        Ok(v) => rv.set(sc_resolve(scope, v)),
        Err(e) => rv.set(sc_reject(scope, e)),
    }
}

pub(super) unsafe extern "C" fn cb_sc_export_key(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let res = (|| -> Result<Local<v8::Value>, Local<v8::Value>> {
        let key = require_crypto_key(scope, global, args.get(1), "exportKey", 2)?;
        let format = require_format(scope, args.get(0), "exportKey")?;
        let mat_val = key_material(scope, global, key.into())?;
        let k_alg_o =
            get_prop(scope, key, "algorithm").and_then(|v| Local::<v8::Object>::try_from(v).ok());
        let k_alg_name = k_alg_o
            .and_then(|a| get_prop(scope, a, "name"))
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        if is_kdf(&k_alg_name) {
            return Err(sc_dom_err(
                scope,
                global,
                &format!(
                    "Failed to execute 'exportKey' on 'SubtleCrypto': {k_alg_name}: Unsupported operation: exportKey"
                ),
                "NotSupportedError",
            ));
        }
        let ext = get_prop(scope, key, "extractable").is_some_and(|v| v.boolean_value(scope));
        if !ext {
            return Err(sc_dom_err(
                scope,
                global,
                "Failed to execute 'exportKey' on 'SubtleCrypto': key is not extractable",
                "InvalidAccessError",
            ));
        }
        let ktype = get_prop(scope, key, "type")
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();

        if mldsa_pub_len(&k_alg_name).is_some() {
            return mldsa_export_key(
                scope,
                global,
                key,
                mat_val,
                &k_alg_name,
                &ktype,
                ext,
                &format,
            );
        }

        if kem_pub_len(&k_alg_name).is_some() {
            let mo = Local::<v8::Object>::try_from(mat_val)
                .map_err(|_| sc_dom_err(scope, global, "", "InvalidAccessError"))?;
            let pub_b = get_prop(scope, mo, "pub")
                .map(|v| read_bytes_from_val(scope, v))
                .unwrap_or_default();
            let seed_b = get_prop(scope, mo, "seed")
                .map(|v| read_bytes_from_val(scope, v))
                .unwrap_or_default();
            return match format.as_str() {
                "raw-public" => {
                    if ktype != "public" {
                        return Err(sc_dom_err(
                            scope,
                            global,
                            "The key is not of the expected type",
                            "InvalidAccessError",
                        ));
                    }
                    Ok(bytes_to_ab(scope, &pub_b).into())
                }
                "raw-seed" => {
                    if ktype != "private" {
                        return Err(sc_dom_err(
                            scope,
                            global,
                            "The key is not of the expected type",
                            "InvalidAccessError",
                        ));
                    }
                    Ok(bytes_to_ab(scope, &seed_b).into())
                }
                "spki" => {
                    if !kem_supports_der(&k_alg_name) {
                        return Err(sc_dom_err(
                            scope,
                            global,
                            "Unsupported export key format for algorithm",
                            "NotSupportedError",
                        ));
                    }
                    if ktype != "public" {
                        return Err(sc_dom_err(
                            scope,
                            global,
                            "The key is not of the expected type",
                            "InvalidAccessError",
                        ));
                    }
                    Ok(bytes_to_ab(scope, &kem_spki(&k_alg_name, &pub_b)).into())
                }
                "pkcs8" => {
                    if !kem_supports_der(&k_alg_name) {
                        return Err(sc_dom_err(
                            scope,
                            global,
                            "Unsupported export key format for algorithm",
                            "NotSupportedError",
                        ));
                    }
                    if ktype != "private" {
                        return Err(sc_dom_err(
                            scope,
                            global,
                            "The key is not of the expected type",
                            "InvalidAccessError",
                        ));
                    }
                    Ok(bytes_to_ab(scope, &kem_pkcs8(&k_alg_name, &seed_b)).into())
                }
                "jwk" => {
                    let jwk = v8::Object::new(scope);
                    set_str(scope, jwk, "alg", &k_alg_name);
                    set_bool(scope, jwk, "ext", ext);
                    let u_cp = clone_key_usages(scope, key);
                    set_prop(scope, jwk, "key_ops", u_cp);
                    set_str(scope, jwk, "kty", "AKP");
                    if ktype == "private" {
                        set_str(scope, jwk, "priv", &bytes_to_b64url_str(&seed_b));
                    }
                    set_str(scope, jwk, "pub", &bytes_to_b64url_str(&pub_b));
                    Ok(jwk.into())
                }
                _ => Err(sc_dom_err(
                    scope,
                    global,
                    "Unsupported export key format for algorithm",
                    "NotSupportedError",
                )),
            };
        }

        if k_alg_name == "ECDSA" || k_alg_name == "ECDH" {
            let m = ec_material(scope, global, key.into())?;
            return match format.as_str() {
                "raw" | "raw-public" | "spki" => {
                    if ktype != "public" {
                        return Err(sc_dom_err(
                            scope,
                            global,
                            "The key is not of the expected type",
                            "InvalidAccessError",
                        ));
                    }
                    let fld = if format == "spki" { "spki" } else { "sec1" };
                    let b = get_prop(scope, m, fld)
                        .map(|v| read_bytes_from_val(scope, v))
                        .unwrap_or_default();
                    Ok(bytes_to_ab(scope, &b).into())
                }
                "pkcs8" => {
                    if ktype != "private" {
                        return Err(sc_dom_err(
                            scope,
                            global,
                            "The key is not of the expected type",
                            "InvalidAccessError",
                        ));
                    }
                    let b = get_prop(scope, m, "pkcs8")
                        .map(|v| read_bytes_from_val(scope, v))
                        .unwrap_or_default();
                    Ok(bytes_to_ab(scope, &b).into())
                }
                "jwk" => {
                    let crv = get_prop(scope, m, "curve")
                        .map(|v| v.to_rust_string_lossy(scope))
                        .unwrap_or_default();
                    let cl = ecdsa_coord_len(&crv).unwrap_or(32);
                    let sec1 = get_prop(scope, m, "sec1")
                        .map(|v| read_bytes_from_val(scope, v))
                        .unwrap_or_default();
                    let jwk = v8::Object::new(scope);
                    set_str(scope, jwk, "crv", &crv);
                    if ktype == "private" {
                        let sc = get_prop(scope, m, "scalar")
                            .map(|v| read_bytes_from_val(scope, v))
                            .unwrap_or_default();
                        set_str(scope, jwk, "d", &bytes_to_b64url_str(&sc));
                    }
                    set_bool(scope, jwk, "ext", ext);
                    let u_cp = clone_key_usages(scope, key);
                    set_prop(scope, jwk, "key_ops", u_cp);
                    set_str(scope, jwk, "kty", "EC");
                    let xb = sec1.get(1..1 + cl).unwrap_or(&[]);
                    let yb = sec1.get(1 + cl..).unwrap_or(&[]);
                    set_str(scope, jwk, "x", &bytes_to_b64url_str(xb));
                    set_str(scope, jwk, "y", &bytes_to_b64url_str(yb));
                    Ok(jwk.into())
                }
                _ => Err(sc_dom_err(
                    scope,
                    global,
                    &format!("Unsupported key format for EC keys export: {format}"),
                    "NotSupportedError",
                )),
            };
        }

        if matches!(
            k_alg_name.as_str(),
            "RSA-OAEP" | "RSASSA-PKCS1-v1_5" | "RSA-PSS"
        ) {
            let m = rsa_material(scope, global, key.into())?;
            return match format.as_str() {
                "spki" => {
                    if ktype != "public" {
                        return Err(sc_dom_err(
                            scope,
                            global,
                            "The key is not of the expected type",
                            "InvalidAccessError",
                        ));
                    }
                    let b = get_prop(scope, m, "spki")
                        .map(|v| read_bytes_from_val(scope, v))
                        .unwrap_or_default();
                    Ok(bytes_to_ab(scope, &b).into())
                }
                "pkcs8" => {
                    if ktype != "private" {
                        return Err(sc_dom_err(
                            scope,
                            global,
                            "The key is not of the expected type",
                            "InvalidAccessError",
                        ));
                    }
                    let b = get_prop(scope, m, "pkcs8")
                        .map(|v| read_bytes_from_val(scope, v))
                        .unwrap_or_default();
                    Ok(bytes_to_ab(scope, &b).into())
                }
                "jwk" => {
                    let jwk = v8::Object::new(scope);
                    let hname = k_alg_o
                        .and_then(|a| get_prop(scope, a, "hash"))
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        .and_then(|h| get_prop(scope, h, "name"))
                        .map(|v| v.to_rust_string_lossy(scope))
                        .unwrap_or_default();
                    let (_, _, alg_fn) = rsa_face(&k_alg_name);
                    if let Some(anm) = alg_fn(&hname) {
                        set_str(scope, jwk, "alg", anm);
                    }
                    let put_b64 = |s: &mut v8::PinScope<'_, '_>, fld: &str| {
                        let b = get_prop(s, m, fld)
                            .map(|v| read_bytes_from_val(s, v))
                            .unwrap_or_default();
                        set_str(s, jwk, fld, &bytes_to_b64url_str(&b));
                    };
                    if ktype == "private" {
                        put_b64(scope, "d");
                        put_b64(scope, "dp");
                        put_b64(scope, "dq");
                    }
                    put_b64(scope, "e");
                    set_bool(scope, jwk, "ext", ext);
                    let u_cp = clone_key_usages(scope, key);
                    set_prop(scope, jwk, "key_ops", u_cp);
                    set_str(scope, jwk, "kty", "RSA");
                    put_b64(scope, "n");
                    if ktype == "private" {
                        put_b64(scope, "p");
                        put_b64(scope, "q");
                        put_b64(scope, "qi");
                    }
                    Ok(jwk.into())
                }
                "raw" | "raw-public" | "raw-secret" => Err(sc_dom_err(
                    scope,
                    global,
                    "Unsupported export key format for algorithm",
                    "NotSupportedError",
                )),
                _ => Err(sc_dom_err(
                    scope,
                    global,
                    &format!("Unsupported key format for RSA keys export: {format}"),
                    "NotSupportedError",
                )),
            };
        }

        let bytes = read_bytes_from_val(scope, mat_val);
        let is_modern_sym = matches!(
            k_alg_name.as_str(),
            "AES-OCB" | "ChaCha20-Poly1305" | "KMAC128" | "KMAC256"
        );
        if format == "raw-secret" || (format == "raw" && !is_modern_sym) {
            return Ok(bytes_to_ab(scope, &bytes).into());
        }
        if format == "jwk" {
            let jwk = v8::Object::new(scope);
            if let Some(mode) = k_alg_name.strip_prefix("AES-") {
                let anm = format!("A{}{mode}", bytes.len() * 8);
                set_str(scope, jwk, "alg", &anm);
            } else if k_alg_name == "ChaCha20-Poly1305" {
                set_str(scope, jwk, "alg", "C20P");
            } else if k_alg_name == "KMAC128" {
                set_str(scope, jwk, "alg", "K128");
            } else if k_alg_name == "KMAC256" {
                set_str(scope, jwk, "alg", "K256");
            } else if k_alg_name == "HMAC" {
                let hname = k_alg_o
                    .and_then(|a| get_prop(scope, a, "hash"))
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .and_then(|h| get_prop(scope, h, "name"))
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                if hname.len() > 4 {
                    let anm = format!("HS{}", &hname[4..]);
                    set_str(scope, jwk, "alg", &anm);
                }
            }
            set_bool(scope, jwk, "ext", ext);
            set_str(scope, jwk, "k", &bytes_to_b64url_str(&bytes));
            let u_cp = clone_key_usages(scope, key);
            set_prop(scope, jwk, "key_ops", u_cp);
            set_str(scope, jwk, "kty", "oct");
            return Ok(jwk.into());
        }
        Err(sc_dom_err(
            scope,
            global,
            "Unsupported export key format for algorithm",
            "NotSupportedError",
        ))
    })();
    match res {
        Ok(v) => rv.set(sc_resolve(scope, v)),
        Err(e) => rv.set(sc_reject(scope, e)),
    }
}
