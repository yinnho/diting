//! Phase D1p: Native `SubtleCrypto` `generateKey`, `sign`, `verify`, `encrypt`, and `decrypt`.

use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{get_prop, set_prop, v8_str};
use super::crypto_asym_d1p::{
    ec_material, ec_usages_for, ecdsa_coord_len, ecdsa_unflat, kem_pub_len, kem_seed_len,
    make_ec_mat, rsa_generate_key, rsa_material,
};
use super::crypto_cipher_kdf_d1p::{hash_block_size, is_kdf, subtle_cipher, CipherInput};
use super::crypto_keys_d1p::{
    bytes_to_ab, call_op_raw, check_buf_arg_type, check_key_usages, check_usage_strings,
    enforce_int_member, key_raw_bytes, key_usages_vec, make_key, normalize_algo, normalize_hash,
    off_thread_promise, read_usages_arg, require_base_key, require_buf_arg, require_crypto_key,
    require_hash_param, sc_dom_err, sc_reject, sc_resolve, sc_type_err, set_str, set_u8a,
    val_to_str, ULONG, USHORT,
};
use super::crypto_subtle_d1p::crypto_modern_d1p::{
    chacha20_generate_key, is_kmac, kmac_generate_key, kmac_sign, kmac_verify, mldsa_generate_key,
    mldsa_pub_len, mldsa_sign, mldsa_verify,
};
use super::fetch_helpers_d1j::{read_bytes_from_val, vec_to_u8_array};
use super::finalize_window::RawCb;

pub(crate) fn crypto_sign_gen_external_refs() -> [RawCb; 5] {
    [
        cb_sc_generate_key,
        cb_sc_sign,
        cb_sc_verify,
        cb_sc_encrypt,
        cb_sc_decrypt,
    ]
}

enum ValOrProm<'s> {
    Val(Local<'s, v8::Value>),
    Prom(Local<'s, v8::Value>),
}

pub(super) unsafe extern "C" fn cb_sc_generate_key(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let res = (|| -> Result<ValOrProm, Local<v8::Value>> {
        let (alg_name, alg) = normalize_algo(scope, global, args.get(0))?;
        let extractable = args.get(1).boolean_value(scope);
        let usages = read_usages_arg(scope, args.get(2))?;

        if kem_pub_len(&alg_name).is_some() {
            check_usage_strings(scope, "generateKey", &usages)?;
            for u in &usages {
                if !matches!(
                    u.as_str(),
                    "encapsulateBits" | "encapsulateKey" | "decapsulateBits" | "decapsulateKey"
                ) {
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
                .filter(|u| matches!(u.as_str(), "decapsulateBits" | "decapsulateKey"))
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
                .filter(|u| matches!(u.as_str(), "encapsulateBits" | "encapsulateKey"))
                .cloned()
                .collect();
            let nv = v8_str(scope, &alg_name);
            let flat_v = call_op_raw(scope, global, "op_subtle_kem_generate", &[nv.into()])?;
            let flat = read_bytes_from_val(scope, flat_v);
            let slen = kem_seed_len(&alg_name);
            let seed = flat.get(..slen).unwrap_or(&[]);
            let pub_b = flat.get(slen..).unwrap_or(&[]);
            let face_pub = v8::Object::new(scope);
            set_prop(scope, face_pub, "name", nv.into());
            let face_priv = v8::Object::new(scope);
            set_prop(scope, face_priv, "name", nv.into());
            let m_pub = v8::Object::new(scope);
            set_u8a(scope, m_pub, "pub", pub_b);
            let m_priv = v8::Object::new(scope);
            set_u8a(scope, m_priv, "pub", pub_b);
            set_u8a(scope, m_priv, "seed", seed);
            let (Some(pub_k), Some(priv_k)) = (
                make_key(
                    scope,
                    global,
                    "public",
                    true,
                    face_pub.into(),
                    &pub_u,
                    m_pub.into(),
                ),
                make_key(
                    scope,
                    global,
                    "private",
                    extractable,
                    face_priv.into(),
                    &priv_u,
                    m_priv.into(),
                ),
            ) else {
                return Err(sc_dom_err(scope, global, "", "OperationError"));
            };
            let pair = v8::Object::new(scope);
            set_prop(scope, pair, "publicKey", pub_k.into());
            set_prop(scope, pair, "privateKey", priv_k.into());
            return Ok(ValOrProm::Val(pair.into()));
        }

        if mldsa_pub_len(&alg_name).is_some() {
            let pair = mldsa_generate_key(scope, global, &alg_name, extractable, &usages)?;
            return Ok(ValOrProm::Val(pair));
        }

        if is_kmac(&alg_name) {
            let k = kmac_generate_key(scope, global, &alg_name, alg, extractable, &usages)?;
            return Ok(ValOrProm::Val(k));
        }

        if alg_name == "ChaCha20-Poly1305" {
            let k = chacha20_generate_key(scope, global, extractable, &usages)?;
            return Ok(ValOrProm::Val(k));
        }

        if matches!(
            alg_name.as_str(),
            "RSA-OAEP" | "RSASSA-PKCS1-v1_5" | "RSA-PSS"
        ) {
            let p = rsa_generate_key(scope, global, &alg_name, alg, extractable, &usages)?;
            return Ok(ValOrProm::Prom(p));
        }

        if alg_name == "HMAC" {
            check_usage_strings(scope, "generateKey", &usages)?;
            let hash = require_hash_param(scope, global, alg, "generateKey", "HmacKeyGenParams")?;
            let bits_len = enforce_int_member(
                scope,
                alg,
                "length",
                "generateKey",
                "HmacKeyGenParams",
                ULONG,
                true,
            )?;
            check_key_usages(scope, global, &usages, &["sign", "verify"], false)?;
            if bits_len == Some(0) {
                return Err(sc_dom_err(
                    scope,
                    global,
                    "HMAC key length must not be zero",
                    "OperationError",
                ));
            }
            let len = match bits_len {
                Some(b) => b.div_ceil(8) as usize,
                None => hash_block_size(hash),
            };
            let lv = v8::Integer::new_from_unsigned(scope, len as u32);
            let bv = call_op_raw(scope, global, "op_random_bytes", &[lv.into()])?;
            let ka = v8::Object::new(scope);
            let ho = v8::Object::new(scope);
            set_str(scope, ho, "name", hash);
            set_str(scope, ka, "name", "HMAC");
            set_prop(scope, ka, "hash", ho.into());
            let len_v = v8::Number::new(scope, (len * 8) as f64);
            set_prop(scope, ka, "length", len_v.into());
            let k = make_key(scope, global, "secret", extractable, ka.into(), &usages, bv)
                .ok_or_else(|| sc_dom_err(scope, global, "", "OperationError"))?;
            return Ok(ValOrProm::Val(k.into()));
        }

        if matches!(
            alg_name.as_str(),
            "AES-CTR" | "AES-CBC" | "AES-GCM" | "AES-KW" | "AES-OCB"
        ) {
            check_usage_strings(scope, "generateKey", &usages)?;
            let len_bits = enforce_int_member(
                scope,
                alg,
                "length",
                "generateKey",
                "AesKeyGenParams",
                USHORT,
                false,
            )?
            .unwrap_or(0);
            let allowed: &[&str] = if alg_name == "AES-KW" {
                &["wrapKey", "unwrapKey"]
            } else {
                &["encrypt", "decrypt", "wrapKey", "unwrapKey"]
            };
            for u in &usages {
                if !allowed.contains(&u.as_str()) {
                    return Err(sc_dom_err(
                        scope,
                        global,
                        "Cannot create a key using the specified key usages.",
                        "SyntaxError",
                    ));
                }
            }
            if !matches!(len_bits, 128 | 192 | 256) {
                return Err(sc_dom_err(
                    scope,
                    global,
                    "AES key length must be 128, 192, or 256 bits",
                    "OperationError",
                ));
            }
            check_key_usages(scope, global, &usages, allowed, false)?;
            let lv = v8::Integer::new_from_unsigned(scope, (len_bits / 8) as u32);
            let bv = call_op_raw(scope, global, "op_random_bytes", &[lv.into()])?;
            let ka = v8::Object::new(scope);
            set_str(scope, ka, "name", &alg_name);
            let len_v = v8::Integer::new_from_unsigned(scope, len_bits as u32);
            set_prop(scope, ka, "length", len_v.into());
            let k = make_key(scope, global, "secret", extractable, ka.into(), &usages, bv)
                .ok_or_else(|| sc_dom_err(scope, global, "", "OperationError"))?;
            return Ok(ValOrProm::Val(k.into()));
        }

        if alg_name == "ECDSA" || alg_name == "ECDH" {
            check_usage_strings(scope, "generateKey", &usages)?;
            let Some(crv_val) = get_prop(scope, alg, "namedCurve").filter(|v| !v.is_undefined())
            else {
                return Err(sc_type_err(
                    scope,
                    "Failed to execute 'generateKey' on 'SubtleCrypto': EcKeyGenParams: namedCurve: Missing required property",
                ));
            };
            let crv = val_to_str(scope, crv_val)?;
            let all_allowed: &[&str] = if alg_name == "ECDSA" {
                &["sign", "verify"]
            } else {
                &["deriveKey", "deriveBits"]
            };
            if usages.iter().any(|u| !all_allowed.contains(&u.as_str())) {
                return Err(sc_dom_err(
                    scope,
                    global,
                    "Cannot create a key using the specified key usages.",
                    "SyntaxError",
                ));
            }
            if ecdsa_coord_len(&crv).is_none() {
                return Err(sc_dom_err(
                    scope,
                    global,
                    &format!("Unrecognized namedCurve '{crv}'"),
                    "NotSupportedError",
                ));
            }
            let pub_allowed = ec_usages_for(&alg_name, "public");
            let priv_allowed = ec_usages_for(&alg_name, "private");
            let priv_u: Vec<String> = usages
                .iter()
                .filter(|u| priv_allowed.contains(&u.as_str()))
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
                .filter(|u| pub_allowed.contains(&u.as_str()))
                .cloned()
                .collect();
            let cv = v8_str(scope, &crv);
            let flat_v = call_op_raw(scope, global, "op_subtle_ecdsa_generate", &[cv.into()])?;
            let p = ecdsa_unflat(&read_bytes_from_val(scope, flat_v));
            let m = make_ec_mat(scope, &crv, Some(&p[0]), &p[1], Some(&p[2]), &p[3]);
            let alg_pub = v8::Object::new(scope);
            set_str(scope, alg_pub, "name", &alg_name);
            set_prop(scope, alg_pub, "namedCurve", cv.into());
            let alg_priv = v8::Object::new(scope);
            set_str(scope, alg_priv, "name", &alg_name);
            set_prop(scope, alg_priv, "namedCurve", cv.into());
            let (Some(pub_k), Some(priv_k)) = (
                make_key(
                    scope,
                    global,
                    "public",
                    true,
                    alg_pub.into(),
                    &pub_u,
                    m.into(),
                ),
                make_key(
                    scope,
                    global,
                    "private",
                    extractable,
                    alg_priv.into(),
                    &priv_u,
                    m.into(),
                ),
            ) else {
                return Err(sc_dom_err(scope, global, "", "OperationError"));
            };
            let pair = v8::Object::new(scope);
            set_prop(scope, pair, "publicKey", pub_k.into());
            set_prop(scope, pair, "privateKey", priv_k.into());
            return Ok(ValOrProm::Val(pair.into()));
        }

        if is_kdf(&alg_name) {
            return Err(sc_dom_err(
                scope,
                global,
                &format!(
                    "Failed to execute 'generateKey' on 'SubtleCrypto': {alg_name}: Unsupported operation: generateKey"
                ),
                "NotSupportedError",
            ));
        }
        Err(sc_dom_err(
            scope,
            global,
            &format!("generateKey does not support {alg_name}"),
            "NotSupportedError",
        ))
    })();
    match res {
        Ok(ValOrProm::Val(v)) => rv.set(sc_resolve(scope, v)),
        Ok(ValOrProm::Prom(p)) => rv.set(p),
        Err(e) => rv.set(sc_reject(scope, e)),
    }
}

pub(super) unsafe extern "C" fn cb_sc_sign(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let res = (|| -> Result<ValOrProm, Local<v8::Value>> {
        let key = require_crypto_key(scope, global, args.get(1), "sign", 2)?;
        check_buf_arg_type(scope, args.get(2), "sign", 3)?;
        let (alg_name, alg) = normalize_algo(scope, global, args.get(0))?;
        let data = require_buf_arg(scope, args.get(2), "sign", 3)?;
        let k_alg_o =
            get_prop(scope, key, "algorithm").and_then(|v| Local::<v8::Object>::try_from(v).ok());
        let k_alg_name = k_alg_o
            .and_then(|a| get_prop(scope, a, "name"))
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let k_hash_val = k_alg_o
            .and_then(|a| get_prop(scope, a, "hash"))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|h| get_prop(scope, h, "name"));

        if alg_name == "ECDSA" {
            require_base_key(scope, global, key, &alg_name, "sign")?;
            let m = ec_material(scope, global, key.into())?;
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
            let h_in = get_prop(scope, alg, "hash")
                .filter(|v| v.boolean_value(scope))
                .or(k_hash_val)
                .unwrap_or_else(|| v8::undefined(scope).into());
            let hash = normalize_hash(scope, global, h_in)?;
            let crv = get_prop(scope, m, "curve").unwrap_or_else(|| v8_str(scope, "").into());
            let pkcs8 = get_prop(scope, m, "pkcs8").unwrap_or_else(|| v8::undefined(scope).into());
            let hv = v8_str(scope, hash);
            let db = vec_to_u8_array(scope, &data);
            let out = call_op_raw(
                scope,
                global,
                "op_subtle_ecdsa_sign",
                &[crv, hv.into(), pkcs8, db.into()],
            )?;
            let rb = read_bytes_from_val(scope, out);
            return Ok(ValOrProm::Val(bytes_to_ab(scope, &rb).into()));
        }

        if alg_name == "RSASSA-PKCS1-v1_5" || alg_name == "RSA-PSS" {
            let salt = if alg_name == "RSA-PSS" {
                enforce_int_member(
                    scope,
                    alg,
                    "saltLength",
                    "sign",
                    "RsaPssParams",
                    ULONG,
                    false,
                )?
                .unwrap_or(0)
            } else {
                0
            };
            let m = rsa_material(scope, global, key.into())?;
            if k_alg_name != alg_name {
                return Err(sc_dom_err(
                    scope,
                    global,
                    "key.algorithm does not match that of operation",
                    "InvalidAccessError",
                ));
            }
            let is_priv = get_prop(scope, key, "type")
                .is_some_and(|v| v.to_rust_string_lossy(scope) == "private");
            if !is_priv || !key_usages_vec(scope, key).iter().any(|u| u == "sign") {
                return Err(sc_dom_err(
                    scope,
                    global,
                    "key.usages does not permit this operation",
                    "InvalidAccessError",
                ));
            }
            let hash = k_hash_val
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let rd = |s: &mut v8::PinScope<'_, '_>, nm: &str| {
                get_prop(s, m, nm)
                    .filter(|v| !v.is_null_or_undefined())
                    .map(|v| read_bytes_from_val(s, v))
                    .unwrap_or_default()
            };
            let (n, e, d, p, q) = (
                rd(scope, "n"),
                rd(scope, "e"),
                rd(scope, "d"),
                rd(scope, "p"),
                rd(scope, "q"),
            );
            let kind = if alg_name == "RSA-PSS" {
                "rsa_pss_sign"
            } else {
                "rsa_sign"
            };
            return Ok(ValOrProm::Prom(off_thread_promise(
                scope,
                global,
                kind,
                &hash,
                salt as f64,
                0.0,
                &[&n, &e, &d, &p, &q, &data],
                None,
                false,
            )));
        }

        if mldsa_pub_len(&alg_name).is_some() {
            let out = mldsa_sign(scope, global, &alg_name, alg, key, &data)?;
            return Ok(ValOrProm::Val(out));
        }

        if is_kmac(&alg_name) {
            let out = kmac_sign(scope, global, &alg_name, alg, key, &data)?;
            return Ok(ValOrProm::Val(out));
        }

        if alg_name == "HMAC" {
            require_base_key(scope, global, key, "HMAC", "sign")?;
            let bytes = key_raw_bytes(scope, global, key.into())?;
            let hash = match k_hash_val {
                Some(v) => v.to_rust_string_lossy(scope),
                None => {
                    let ah =
                        get_prop(scope, alg, "hash").unwrap_or_else(|| v8::undefined(scope).into());
                    normalize_hash(scope, global, ah)?.to_string()
                }
            };
            let hv = v8_str(scope, &hash);
            let kb = vec_to_u8_array(scope, &bytes);
            let db = vec_to_u8_array(scope, &data);
            let out = call_op_raw(
                scope,
                global,
                "op_subtle_hmac",
                &[hv.into(), kb.into(), db.into()],
            )?;
            let rb = read_bytes_from_val(scope, out);
            return Ok(ValOrProm::Val(bytes_to_ab(scope, &rb).into()));
        }

        Err(sc_dom_err(
            scope,
            global,
            &format!("sign does not support {alg_name}"),
            "NotSupportedError",
        ))
    })();
    match res {
        Ok(ValOrProm::Val(v)) => rv.set(sc_resolve(scope, v)),
        Ok(ValOrProm::Prom(p)) => rv.set(p),
        Err(e) => rv.set(sc_reject(scope, e)),
    }
}

pub(super) unsafe extern "C" fn cb_sc_verify(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let res = (|| -> Result<Local<v8::Value>, Local<v8::Value>> {
        let key = require_crypto_key(scope, global, args.get(1), "verify", 2)?;
        check_buf_arg_type(scope, args.get(2), "verify", 3)?;
        check_buf_arg_type(scope, args.get(3), "verify", 4)?;
        let (alg_name, alg) = normalize_algo(scope, global, args.get(0))?;
        let sig = require_buf_arg(scope, args.get(2), "verify", 3)?;
        let data = require_buf_arg(scope, args.get(3), "verify", 4)?;
        let k_alg_o =
            get_prop(scope, key, "algorithm").and_then(|v| Local::<v8::Object>::try_from(v).ok());
        let k_alg_name = k_alg_o
            .and_then(|a| get_prop(scope, a, "name"))
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let k_hash_val = k_alg_o
            .and_then(|a| get_prop(scope, a, "hash"))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|h| get_prop(scope, h, "name"));

        if alg_name == "ECDSA" {
            require_base_key(scope, global, key, &alg_name, "verify")?;
            let m = ec_material(scope, global, key.into())?;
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
            let h_in = get_prop(scope, alg, "hash")
                .filter(|v| v.boolean_value(scope))
                .or(k_hash_val)
                .unwrap_or_else(|| v8::undefined(scope).into());
            let hash = normalize_hash(scope, global, h_in)?;
            let crv = get_prop(scope, m, "curve").unwrap_or_else(|| v8_str(scope, "").into());
            let sec1 = get_prop(scope, m, "sec1").unwrap_or_else(|| v8::undefined(scope).into());
            let hv = v8_str(scope, hash);
            let sb = vec_to_u8_array(scope, &sig);
            let db = vec_to_u8_array(scope, &data);
            return call_op_raw(
                scope,
                global,
                "op_subtle_ecdsa_verify",
                &[crv, hv.into(), sec1, sb.into(), db.into()],
            );
        }

        if alg_name == "RSASSA-PKCS1-v1_5" || alg_name == "RSA-PSS" {
            let salt = if alg_name == "RSA-PSS" {
                enforce_int_member(
                    scope,
                    alg,
                    "saltLength",
                    "verify",
                    "RsaPssParams",
                    ULONG,
                    false,
                )?
                .unwrap_or(0)
            } else {
                0
            };
            let m = rsa_material(scope, global, key.into())?;
            if k_alg_name != alg_name {
                return Err(sc_dom_err(
                    scope,
                    global,
                    "key.algorithm does not match that of operation",
                    "InvalidAccessError",
                ));
            }
            let is_pub = get_prop(scope, key, "type")
                .is_some_and(|v| v.to_rust_string_lossy(scope) == "public");
            if !is_pub || !key_usages_vec(scope, key).iter().any(|u| u == "verify") {
                return Err(sc_dom_err(
                    scope,
                    global,
                    "key.usages does not permit this operation",
                    "InvalidAccessError",
                ));
            }
            let hash = k_hash_val
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let hv = v8_str(scope, &hash);
            let nv = get_prop(scope, m, "n").unwrap_or_else(|| v8::undefined(scope).into());
            let ev = get_prop(scope, m, "e").unwrap_or_else(|| v8::undefined(scope).into());
            let sb = vec_to_u8_array(scope, &sig);
            let db = vec_to_u8_array(scope, &data);
            if alg_name == "RSA-PSS" {
                let sv = v8::Number::new(scope, salt as f64);
                return call_op_raw(
                    scope,
                    global,
                    "op_subtle_rsa_pss_verify",
                    &[hv.into(), nv, ev, sb.into(), db.into(), sv.into()],
                );
            }
            return call_op_raw(
                scope,
                global,
                "op_subtle_rsa_pkcs1v15_verify",
                &[hv.into(), nv, ev, sb.into(), db.into()],
            );
        }

        if mldsa_pub_len(&alg_name).is_some() {
            return mldsa_verify(scope, global, &alg_name, alg, key, &sig, &data);
        }

        if is_kmac(&alg_name) {
            return kmac_verify(scope, global, &alg_name, alg, key, &sig, &data);
        }

        if alg_name == "HMAC" {
            require_base_key(scope, global, key, "HMAC", "verify")?;
            let bytes = key_raw_bytes(scope, global, key.into())?;
            let hash = match k_hash_val {
                Some(v) => v.to_rust_string_lossy(scope),
                None => {
                    let ah =
                        get_prop(scope, alg, "hash").unwrap_or_else(|| v8::undefined(scope).into());
                    normalize_hash(scope, global, ah)?.to_string()
                }
            };
            let hv = v8_str(scope, &hash);
            let kb = vec_to_u8_array(scope, &bytes);
            let db = vec_to_u8_array(scope, &data);
            let mac_v = call_op_raw(
                scope,
                global,
                "op_subtle_hmac",
                &[hv.into(), kb.into(), db.into()],
            )?;
            let mac = read_bytes_from_val(scope, mac_v);
            if sig.len() != mac.len() {
                return Ok(v8::Boolean::new(scope, false).into());
            }
            let mut diff = 0u8;
            for (&a, &b) in mac.iter().zip(sig.iter()) {
                diff |= a ^ b;
            }
            return Ok(v8::Boolean::new(scope, diff == 0).into());
        }

        Err(sc_dom_err(
            scope,
            global,
            &format!("verify does not support {alg_name}"),
            "NotSupportedError",
        ))
    })();
    match res {
        Ok(v) => rv.set(sc_resolve(scope, v)),
        Err(e) => rv.set(sc_reject(scope, e)),
    }
}

pub(super) unsafe extern "C" fn cb_sc_encrypt(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let res = (|| {
        let key = require_crypto_key(scope, global, args.get(1), "encrypt", 2)?;
        check_buf_arg_type(scope, args.get(2), "encrypt", 3)?;
        subtle_cipher(
            scope,
            global,
            true,
            args.get(0),
            key,
            CipherInput::Val(args.get(2)),
            false,
        )
    })();
    match res {
        Ok(sa) => rv.set(sa.into_promise(scope)),
        Err(e) => rv.set(sc_reject(scope, e)),
    }
}

pub(super) unsafe extern "C" fn cb_sc_decrypt(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let res = (|| {
        let key = require_crypto_key(scope, global, args.get(1), "decrypt", 2)?;
        check_buf_arg_type(scope, args.get(2), "decrypt", 3)?;
        subtle_cipher(
            scope,
            global,
            false,
            args.get(0),
            key,
            CipherInput::Val(args.get(2)),
            false,
        )
    })();
    match res {
        Ok(sa) => rv.set(sa.into_promise(scope)),
        Err(e) => rv.set(sc_reject(scope, e)),
    }
}
