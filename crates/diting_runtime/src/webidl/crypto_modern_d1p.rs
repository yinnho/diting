//! Phase 11A: WebCrypto Modern Algorithms runtime glue (`ML-DSA-44/65/87`,
//! `cSHAKE128/256`, `TurboSHAKE128/256`, `KT128/KT256`, `KMAC128/256`,
//! `ChaCha20-Poly1305`, `AES-OCB`, `Argon2d/i/id`, and `SubtleCrypto.supports()`
//! validation for modern algorithms).
//!
//! Kept in its own file via `#[path = "crypto_modern_d1p.rs"]` from
//! `crypto_subtle_d1p.rs` so existing `crypto_*_d1p.rs` files stay well below
//! the god-file cap without touching `webidl/mod.rs`.

use v8::Local;

use super::super::blob_form_d1e::{call_method, get_prop, set_prop, v8_str};
use super::super::crypto_keys_d1p::{
    bytes_to_ab, bytes_to_b64url_str, call_op_raw, check_key_usages, check_usage_strings,
    enforce_int_member, enforce_opt_ulong, is_shared_buf, jwk_member_bytes, jwk_require,
    jwk_validate_common, key_material, key_raw_bytes, make_key, require_base_key, require_buf_arg,
    require_buffer_member, sc_dom_err, sc_type_err, set_bool, set_str, set_u8a, to_bytes_vec,
    OCTET, ULONG,
};
use super::super::fetch_helpers_d1j::{read_bytes_from_val, vec_to_u8_array};

pub(crate) fn is_argon2(name: &str) -> bool {
    matches!(name, "Argon2d" | "Argon2i" | "Argon2id")
}

pub(crate) fn is_kmac(name: &str) -> bool {
    matches!(name, "KMAC128" | "KMAC256")
}

pub(crate) fn is_xof_digest(name: &str) -> bool {
    matches!(
        name,
        "cSHAKE128" | "cSHAKE256" | "TurboSHAKE128" | "TurboSHAKE256" | "KT128" | "KT256"
    )
}

pub(crate) fn mldsa_pub_len(name: &str) -> Option<usize> {
    match name {
        "ML-DSA-44" => Some(1312),
        "ML-DSA-65" => Some(1952),
        "ML-DSA-87" => Some(2592),
        _ => None,
    }
}

fn mldsa_oid(name: &str) -> [u8; 9] {
    [
        0x60,
        0x86,
        0x48,
        0x01,
        0x65,
        0x03,
        0x04,
        0x03,
        match name {
            "ML-DSA-44" => 0x11,
            "ML-DSA-65" => 0x12,
            _ => 0x13,
        },
    ]
}

pub(crate) fn mldsa_spki(name: &str, pub_b: &[u8]) -> Vec<u8> {
    let oid = mldsa_oid(name);
    let bit_len = pub_b.len() + 1;
    let seq_len = 13 + 4 + bit_len;
    let mut out = vec![0u8; 4 + seq_len];
    out[0] = 0x30;
    out[1] = 0x82;
    out[2] = (seq_len >> 8) as u8;
    out[3] = (seq_len & 0xFF) as u8;
    out[4..8].copy_from_slice(&[0x30, 0x0b, 0x06, 0x09]);
    out[8..17].copy_from_slice(&oid);
    out[17] = 0x03;
    out[18] = 0x82;
    out[19] = (bit_len >> 8) as u8;
    out[20] = (bit_len & 0xFF) as u8;
    out[21] = 0x00;
    out[22..22 + pub_b.len()].copy_from_slice(pub_b);
    out
}

pub(crate) fn mldsa_pkcs8(name: &str, seed: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; 54];
    out[0..9].copy_from_slice(&[0x30, 0x34, 0x02, 0x01, 0x00, 0x30, 0x0b, 0x06, 0x09]);
    out[9..18].copy_from_slice(&mldsa_oid(name));
    out[18..22].copy_from_slice(&[0x04, 0x22, 0x80, 0x20]);
    let n = seed.len().min(32);
    out[22..22 + n].copy_from_slice(&seed[..n]);
    out
}

fn opt_buf_member<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    alg: Local<'_, v8::Object>,
    member: &str,
    method: &str,
    dict_name: &str,
) -> Result<Vec<u8>, Local<'s, v8::Value>> {
    match get_prop(scope, alg, member).filter(|v| !v.is_undefined()) {
        Some(v) => {
            if is_shared_buf(scope, v) || (!v.is_array_buffer() && !v.is_array_buffer_view()) {
                return Err(sc_type_err(
                    scope,
                    &format!(
                        "Failed to execute '{method}' on 'SubtleCrypto': {dict_name}: {member}: Not a BufferSource"
                    ),
                ));
            }
            Ok(to_bytes_vec(scope, v))
        }
        None => Ok(Vec::new()),
    }
}

fn clone_usages_arr<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    key: Local<'_, v8::Object>,
) -> Local<'s, v8::Value> {
    get_prop(scope, key, "usages")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|o| call_method(scope, o, "slice", &[]))
        .unwrap_or_else(|| v8::Array::new(scope, 0).into())
}

// ============================================================================
// XOF digest (`cSHAKE128/256`, `TurboSHAKE128/256`, `KT128/KT256`)
// ============================================================================

pub(crate) fn xof_digest<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    name: &str,
    alg: Local<'_, v8::Object>,
    data_arg: Local<'_, v8::Value>,
) -> Result<Local<'s, v8::Value>, Local<'s, v8::Value>> {
    let dict_name = match name {
        "cSHAKE128" | "cSHAKE256" => "CShakeParams",
        "TurboSHAKE128" | "TurboSHAKE256" => "TurboShakeParams",
        _ => "KangarooTwelveParams",
    };
    let out_bits = enforce_int_member(
        scope,
        alg,
        "outputLength",
        "digest",
        dict_name,
        ULONG,
        false,
    )?
    .unwrap_or(0);
    let (fn_name, custom, domain_sep) = match name {
        "cSHAKE128" | "cSHAKE256" => (
            opt_buf_member(scope, alg, "functionName", "digest", dict_name)?,
            opt_buf_member(scope, alg, "customization", "digest", dict_name)?,
            0u32,
        ),
        "TurboSHAKE128" | "TurboSHAKE256" => {
            let ds = if get_prop(scope, alg, "domainSeparation").is_some_and(|v| !v.is_undefined())
            {
                enforce_int_member(
                    scope,
                    alg,
                    "domainSeparation",
                    "digest",
                    dict_name,
                    OCTET,
                    true,
                )?
                .unwrap_or(0x1F)
            } else {
                0x1F
            };
            (Vec::new(), Vec::new(), ds as u32)
        }
        _ => (
            Vec::new(),
            opt_buf_member(scope, alg, "customization", "digest", dict_name)?,
            0u32,
        ),
    };
    // Read input buffer AFTER algorithm normalization & member extraction so
    // getter-mutated / transferred buffers during call observe post-getter bytes.
    let data = require_buf_arg(scope, data_arg, "digest", 2)?;
    if out_bits % 8 != 0 {
        return Err(sc_dom_err(
            scope,
            global,
            "The outputLength must be a multiple of 8 bits",
            "OperationError",
        ));
    }
    if matches!(name, "TurboSHAKE128" | "TurboSHAKE256") && !(1..=0x7F).contains(&domain_sep) {
        return Err(sc_dom_err(
            scope,
            global,
            "TurboSHAKE domainSeparation must be in 0x01..=0x7F",
            "OperationError",
        ));
    }
    let nv = v8_str(scope, name);
    let db = vec_to_u8_array(scope, &data);
    let ov = v8::Integer::new_from_unsigned(scope, out_bits as u32);
    let fb = vec_to_u8_array(scope, &fn_name);
    let cb = vec_to_u8_array(scope, &custom);
    let dv = v8::Integer::new_from_unsigned(scope, domain_sep);
    let out = call_op_raw(
        scope,
        global,
        "op_subtle_xof_digest",
        &[
            nv.into(),
            db.into(),
            fb.into(),
            cb.into(),
            dv.into(),
            ov.into(),
        ],
    )?;
    let rb = read_bytes_from_val(scope, out);
    Ok(bytes_to_ab(scope, &rb).into())
}

// ============================================================================
// ML-DSA (`ML-DSA-44`, `ML-DSA-65`, `ML-DSA-87`)
// ============================================================================

pub(crate) fn mldsa_generate_key<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    alg_name: &str,
    extractable: bool,
    usages: &[String],
) -> Result<Local<'s, v8::Value>, Local<'s, v8::Value>> {
    check_usage_strings(scope, "generateKey", usages)?;
    for u in usages {
        if !matches!(u.as_str(), "sign" | "verify") {
            return Err(sc_dom_err(
                scope,
                global,
                "Cannot create a key using the specified key usages.",
                "SyntaxError",
            ));
        }
    }
    let priv_u: Vec<String> = usages.iter().filter(|u| *u == "sign").cloned().collect();
    if priv_u.is_empty() {
        return Err(sc_dom_err(
            scope,
            global,
            "Usages cannot be empty when creating a key.",
            "SyntaxError",
        ));
    }
    let pub_u: Vec<String> = usages.iter().filter(|u| *u == "verify").cloned().collect();
    let nv = v8_str(scope, alg_name);
    let flat_v = call_op_raw(scope, global, "op_subtle_mldsa_generate", &[nv.into()])?;
    let flat = read_bytes_from_val(scope, flat_v);
    let seed = flat.get(..32).unwrap_or(&[]);
    let pub_b = flat.get(32..).unwrap_or(&[]);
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
    Ok(pair.into())
}

pub(crate) fn mldsa_import_key<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    format: &str,
    key_data: Local<'_, v8::Value>,
    name: &str,
    extractable: bool,
    usages: &[String],
) -> Result<Local<'s, v8::Object>, Local<'s, v8::Value>> {
    check_usage_strings(scope, "importKey", usages)?;
    let pub_len = mldsa_pub_len(name).unwrap_or(1312);
    let (pub_b, seed_opt, ktype) = match format {
        "raw-public" => {
            let bytes = require_buf_arg(scope, key_data, "importKey", 2)?;
            if bytes.len() != pub_len {
                return Err(sc_dom_err(scope, global, "", "DataError"));
            }
            (bytes, None, "public")
        }
        "raw-seed" => {
            let seed = require_buf_arg(scope, key_data, "importKey", 2)?;
            if seed.len() != 32 {
                return Err(sc_dom_err(scope, global, "", "DataError"));
            }
            let nv = v8_str(scope, name);
            let su = vec_to_u8_array(scope, &seed);
            let pv = call_op_raw(
                scope,
                global,
                "op_subtle_mldsa_public",
                &[nv.into(), su.into()],
            )?;
            (read_bytes_from_val(scope, pv), Some(seed), "private")
        }
        "spki" => {
            let bytes = require_buf_arg(scope, key_data, "importKey", 2)?;
            let hdr = &mldsa_spki(name, &vec![0u8; pub_len])[..22];
            if bytes.len() != 22 + pub_len || &bytes[..22] != hdr {
                return Err(sc_dom_err(scope, global, "", "DataError"));
            }
            (bytes[22..].to_vec(), None, "public")
        }
        "pkcs8" => {
            let bytes = require_buf_arg(scope, key_data, "importKey", 2)?;
            let hdr = &mldsa_pkcs8(name, &[0u8; 32])[..22];
            if bytes.len() != 54 || &bytes[..22] != hdr {
                return Err(sc_dom_err(scope, global, "", "DataError"));
            }
            let seed = bytes[22..].to_vec();
            let nv = v8_str(scope, name);
            let su = vec_to_u8_array(scope, &seed);
            let pv = call_op_raw(
                scope,
                global,
                "op_subtle_mldsa_public",
                &[nv.into(), su.into()],
            )?;
            (read_bytes_from_val(scope, pv), Some(seed), "private")
        }
        "jwk" => {
            let Ok(jwk) = Local::<v8::Object>::try_from(key_data)
                .ok()
                .filter(|_| !key_data.is_null_or_undefined())
                .ok_or(())
            else {
                return Err(sc_dom_err(
                    scope,
                    global,
                    "The JWK \"kty\" member was not \"AKP\"",
                    "DataError",
                ));
            };
            let kty_ok = get_prop(scope, jwk, "kty")
                .is_some_and(|v| v.is_string() && v.to_rust_string_lossy(scope) == "AKP");
            if !kty_ok {
                return Err(sc_dom_err(
                    scope,
                    global,
                    "The JWK \"kty\" member was not \"AKP\"",
                    "DataError",
                ));
            }
            jwk_validate_common(scope, global, jwk, extractable, usages, Some(name))?;
            jwk_require(scope, global, jwk, "pub")?;
            let pb = if get_prop(scope, jwk, "pub")
                .is_some_and(|v| v.is_string() && v.to_rust_string_lossy(scope).is_empty())
            {
                Vec::new()
            } else {
                jwk_member_bytes(scope, global, jwk, "pub")?
            };
            if pb.len() != pub_len {
                return Err(sc_dom_err(scope, global, "", "DataError"));
            }
            if let Some(priv_v) = get_prop(scope, jwk, "priv").filter(|v| !v.is_undefined()) {
                let raw = if priv_v.is_string() && priv_v.to_rust_string_lossy(scope).is_empty() {
                    Vec::new()
                } else {
                    jwk_member_bytes(scope, global, jwk, "priv")?
                };
                if raw.len() != 32 {
                    return Err(sc_dom_err(scope, global, "", "DataError"));
                }
                let nv = v8_str(scope, name);
                let su = vec_to_u8_array(scope, &raw);
                let pv = call_op_raw(
                    scope,
                    global,
                    "op_subtle_mldsa_public",
                    &[nv.into(), su.into()],
                )?;
                if read_bytes_from_val(scope, pv) != pb {
                    return Err(sc_dom_err(scope, global, "", "DataError"));
                }
                (pb, Some(raw), "private")
            } else {
                (pb, None, "public")
            }
        }
        _ => {
            return Err(sc_dom_err(
                scope,
                global,
                "Unsupported import key format for algorithm",
                "NotSupportedError",
            ));
        }
    };
    let allowed: &[&str] = if ktype == "private" {
        &["sign"]
    } else {
        &["verify"]
    };
    check_key_usages(scope, global, usages, allowed, ktype == "public")?;
    let m = v8::Object::new(scope);
    set_u8a(scope, m, "pub", &pub_b);
    if let Some(s) = seed_opt {
        set_u8a(scope, m, "seed", &s);
    }
    let alg_o = v8::Object::new(scope);
    set_str(scope, alg_o, "name", name);
    make_key(
        scope,
        global,
        ktype,
        extractable,
        alg_o.into(),
        usages,
        m.into(),
    )
    .ok_or_else(|| sc_dom_err(scope, global, "", "OperationError"))
}

#[allow(clippy::too_many_arguments)] // WebIDL exportKey ML-DSA dispatcher passes V8 scope + key slot metadata + format
pub(crate) fn mldsa_export_key<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    key: Local<'_, v8::Object>,
    mat_val: Local<'_, v8::Value>,
    name: &str,
    ktype: &str,
    ext: bool,
    format: &str,
) -> Result<Local<'s, v8::Value>, Local<'s, v8::Value>> {
    let mo = Local::<v8::Object>::try_from(mat_val)
        .map_err(|_| sc_dom_err(scope, global, "", "InvalidAccessError"))?;
    let pub_b = get_prop(scope, mo, "pub")
        .map(|v| read_bytes_from_val(scope, v))
        .unwrap_or_default();
    let seed_b = get_prop(scope, mo, "seed")
        .map(|v| read_bytes_from_val(scope, v))
        .unwrap_or_default();
    match format {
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
            if ktype != "public" {
                return Err(sc_dom_err(
                    scope,
                    global,
                    "The key is not of the expected type",
                    "InvalidAccessError",
                ));
            }
            Ok(bytes_to_ab(scope, &mldsa_spki(name, &pub_b)).into())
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
            Ok(bytes_to_ab(scope, &mldsa_pkcs8(name, &seed_b)).into())
        }
        "jwk" => {
            let jwk = v8::Object::new(scope);
            set_str(scope, jwk, "alg", name);
            set_bool(scope, jwk, "ext", ext);
            let u_cp = clone_usages_arr(scope, key);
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
    }
}

pub(crate) fn mldsa_sign<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    alg_name: &str,
    alg: Local<'_, v8::Object>,
    key: Local<'_, v8::Object>,
    data: &[u8],
) -> Result<Local<'s, v8::Value>, Local<'s, v8::Value>> {
    let context = opt_buf_member(scope, alg, "context", "sign", "ContextParams")?;
    require_base_key(scope, global, key, alg_name, "sign")?;
    if !get_prop(scope, key, "type").is_some_and(|v| v.to_rust_string_lossy(scope) == "private") {
        return Err(sc_dom_err(
            scope,
            global,
            "The key is not of the expected type",
            "InvalidAccessError",
        ));
    }
    if context.len() > 255 {
        return Err(sc_dom_err(
            scope,
            global,
            "ML-DSA context length must not exceed 255 bytes",
            "OperationError",
        ));
    }
    let mat = key_material(scope, global, key.into())?;
    let mo = Local::<v8::Object>::try_from(mat)
        .map_err(|_| sc_dom_err(scope, global, "", "InvalidAccessError"))?;
    let seed_v = get_prop(scope, mo, "seed").unwrap_or_else(|| v8::undefined(scope).into());
    let nv = v8_str(scope, alg_name);
    let db = vec_to_u8_array(scope, data);
    let cb = vec_to_u8_array(scope, &context);
    let out = call_op_raw(
        scope,
        global,
        "op_subtle_mldsa_sign",
        &[nv.into(), seed_v, db.into(), cb.into()],
    )?;
    let rb = read_bytes_from_val(scope, out);
    Ok(bytes_to_ab(scope, &rb).into())
}

pub(crate) fn mldsa_verify<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    alg_name: &str,
    alg: Local<'_, v8::Object>,
    key: Local<'_, v8::Object>,
    sig: &[u8],
    data: &[u8],
) -> Result<Local<'s, v8::Value>, Local<'s, v8::Value>> {
    let context = opt_buf_member(scope, alg, "context", "verify", "ContextParams")?;
    require_base_key(scope, global, key, alg_name, "verify")?;
    if !get_prop(scope, key, "type").is_some_and(|v| v.to_rust_string_lossy(scope) == "public") {
        return Err(sc_dom_err(
            scope,
            global,
            "The key is not of the expected type",
            "InvalidAccessError",
        ));
    }
    if context.len() > 255 {
        return Err(sc_dom_err(
            scope,
            global,
            "ML-DSA context length must not exceed 255 bytes",
            "OperationError",
        ));
    }
    let mat = key_material(scope, global, key.into())?;
    let mo = Local::<v8::Object>::try_from(mat)
        .map_err(|_| sc_dom_err(scope, global, "", "InvalidAccessError"))?;
    let pub_v = get_prop(scope, mo, "pub").unwrap_or_else(|| v8::undefined(scope).into());
    let nv = v8_str(scope, alg_name);
    let sb = vec_to_u8_array(scope, sig);
    let db = vec_to_u8_array(scope, data);
    let cb = vec_to_u8_array(scope, &context);
    call_op_raw(
        scope,
        global,
        "op_subtle_mldsa_verify",
        &[nv.into(), pub_v, sb.into(), db.into(), cb.into()],
    )
}

// ============================================================================
// KMAC128 / KMAC256 & ChaCha20-Poly1305 keygen / sign / verify / AEAD
// ============================================================================

pub(crate) fn kmac_generate_key<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    alg_name: &str,
    alg: Local<'_, v8::Object>,
    extractable: bool,
    usages: &[String],
) -> Result<Local<'s, v8::Value>, Local<'s, v8::Value>> {
    check_usage_strings(scope, "generateKey", usages)?;
    let bits_len = enforce_int_member(
        scope,
        alg,
        "length",
        "generateKey",
        "KmacKeyGenParams",
        ULONG,
        true,
    )?;
    for u in usages {
        if !matches!(u.as_str(), "sign" | "verify") {
            return Err(sc_dom_err(
                scope,
                global,
                "Cannot create a key using the specified key usages.",
                "SyntaxError",
            ));
        }
    }
    if bits_len == Some(0) {
        return Err(sc_dom_err(
            scope,
            global,
            "KMAC key length must not be zero",
            "OperationError",
        ));
    }
    check_key_usages(scope, global, usages, &["sign", "verify"], false)?;
    let default_bits = if alg_name == "KMAC128" {
        128u64
    } else {
        256u64
    };
    let actual_bits = bits_len.unwrap_or(default_bits);
    let byte_len = actual_bits.div_ceil(8) as u32;
    let lv = v8::Integer::new_from_unsigned(scope, byte_len);
    let bv = call_op_raw(scope, global, "op_random_bytes", &[lv.into()])?;
    let ka = v8::Object::new(scope);
    set_str(scope, ka, "name", alg_name);
    let len_v = v8::Number::new(scope, actual_bits as f64);
    set_prop(scope, ka, "length", len_v.into());
    let k = make_key(scope, global, "secret", extractable, ka.into(), usages, bv)
        .ok_or_else(|| sc_dom_err(scope, global, "", "OperationError"))?;
    Ok(k.into())
}

pub(crate) fn chacha20_generate_key<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    extractable: bool,
    usages: &[String],
) -> Result<Local<'s, v8::Value>, Local<'s, v8::Value>> {
    check_usage_strings(scope, "generateKey", usages)?;
    check_key_usages(
        scope,
        global,
        usages,
        &["encrypt", "decrypt", "wrapKey", "unwrapKey"],
        false,
    )?;
    let lv = v8::Integer::new_from_unsigned(scope, 32);
    let bv = call_op_raw(scope, global, "op_random_bytes", &[lv.into()])?;
    let ka = v8::Object::new(scope);
    set_str(scope, ka, "name", "ChaCha20-Poly1305");
    let k = make_key(scope, global, "secret", extractable, ka.into(), usages, bv)
        .ok_or_else(|| sc_dom_err(scope, global, "", "OperationError"))?;
    Ok(k.into())
}

pub(crate) fn kmac_sign<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    alg_name: &str,
    alg: Local<'_, v8::Object>,
    key: Local<'_, v8::Object>,
    data: &[u8],
) -> Result<Local<'s, v8::Value>, Local<'s, v8::Value>> {
    let out_bits =
        enforce_int_member(scope, alg, "length", "sign", "KmacParams", ULONG, true)?
            .or(enforce_int_member(
                scope,
                alg,
                "outputLength",
                "sign",
                "KmacParams",
                ULONG,
                true,
            )?)
            .ok_or_else(|| {
                sc_type_err(
                    scope,
                    "Failed to execute 'sign' on 'SubtleCrypto': KmacParams: outputLength: Missing required property",
                )
            })?;
    let custom = opt_buf_member(scope, alg, "customization", "sign", "KmacParams")?;
    require_base_key(scope, global, key, alg_name, "sign")?;
    if out_bits % 8 != 0 {
        return Err(sc_dom_err(
            scope,
            global,
            "KMAC outputLength must be a multiple of 8 bits",
            "OperationError",
        ));
    }
    let key_b = key_raw_bytes(scope, global, key.into())?;
    let nv = v8_str(scope, alg_name);
    let kb = vec_to_u8_array(scope, &key_b);
    let db = vec_to_u8_array(scope, data);
    let cb = vec_to_u8_array(scope, &custom);
    let ov = v8::Integer::new_from_unsigned(scope, out_bits as u32);
    let out = call_op_raw(
        scope,
        global,
        "op_subtle_kmac",
        &[nv.into(), kb.into(), db.into(), cb.into(), ov.into()],
    )?;
    let rb = read_bytes_from_val(scope, out);
    Ok(bytes_to_ab(scope, &rb).into())
}

pub(crate) fn kmac_verify<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    alg_name: &str,
    alg: Local<'_, v8::Object>,
    key: Local<'_, v8::Object>,
    sig: &[u8],
    data: &[u8],
) -> Result<Local<'s, v8::Value>, Local<'s, v8::Value>> {
    let out_bits =
        enforce_int_member(scope, alg, "length", "verify", "KmacParams", ULONG, true)?
            .or(enforce_int_member(
                scope,
                alg,
                "outputLength",
                "verify",
                "KmacParams",
                ULONG,
                true,
            )?)
            .ok_or_else(|| {
                sc_type_err(
                    scope,
                    "Failed to execute 'verify' on 'SubtleCrypto': KmacParams: outputLength: Missing required property",
                )
            })?;
    let custom = opt_buf_member(scope, alg, "customization", "verify", "KmacParams")?;
    require_base_key(scope, global, key, alg_name, "verify")?;
    if out_bits % 8 != 0 {
        return Err(sc_dom_err(
            scope,
            global,
            "KMAC outputLength must be a multiple of 8 bits",
            "OperationError",
        ));
    }
    let key_b = key_raw_bytes(scope, global, key.into())?;
    let nv = v8_str(scope, alg_name);
    let kb = vec_to_u8_array(scope, &key_b);
    let db = vec_to_u8_array(scope, data);
    let cb = vec_to_u8_array(scope, &custom);
    let ov = v8::Integer::new_from_unsigned(scope, out_bits as u32);
    let mac_v = call_op_raw(
        scope,
        global,
        "op_subtle_kmac",
        &[nv.into(), kb.into(), db.into(), cb.into(), ov.into()],
    )?;
    let mac = read_bytes_from_val(scope, mac_v);
    if sig.len() != mac.len() {
        return Ok(v8::Boolean::new(scope, false).into());
    }
    let mut diff = 0u8;
    for (&a, &b) in mac.iter().zip(sig.iter()) {
        diff |= a ^ b;
    }
    Ok(v8::Boolean::new(scope, diff == 0).into())
}

#[allow(clippy::too_many_arguments)] // WebIDL encrypt/decrypt/wrap/unwrap AEAD helper passes V8 scope + op mode + inputs
pub(crate) fn modern_aead_cipher<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    alg_name: &str,
    encrypt: bool,
    alg: Local<'_, v8::Object>,
    key: Local<'_, v8::Object>,
    input_src: super::super::crypto_cipher_kdf_d1p::CipherInput<'_, 's>,
    cipher_op: &str,
) -> Result<Local<'s, v8::ArrayBuffer>, Local<'s, v8::Value>> {
    let iv = require_buffer_member(scope, alg, "iv", cipher_op, "AeadParams")?;
    let aad = opt_buf_member(scope, alg, "additionalData", cipher_op, "AeadParams")?;
    let tag_length = enforce_int_member(
        scope,
        alg,
        "tagLength",
        cipher_op,
        "AeadParams",
        OCTET,
        true,
    )?
    .unwrap_or(128);
    let input = input_src.resolve(scope, cipher_op)?;
    require_base_key(scope, global, key, alg_name, cipher_op)?;
    let bytes = key_raw_bytes(scope, global, key.into())?;
    let eb = v8::Boolean::new(scope, encrypt);
    let kb = vec_to_u8_array(scope, &bytes);
    let ivb = vec_to_u8_array(scope, &iv);
    let aadb = vec_to_u8_array(scope, &aad);
    let inb = vec_to_u8_array(scope, &input);
    if alg_name == "ChaCha20-Poly1305" {
        if iv.len() != 12 {
            return Err(sc_dom_err(
                scope,
                global,
                "ChaCha20-Poly1305 IV must be 12 bytes",
                "OperationError",
            ));
        }
        if tag_length != 128 {
            return Err(sc_dom_err(
                scope,
                global,
                "ChaCha20-Poly1305 tagLength must be 128 bits",
                "OperationError",
            ));
        }
        if !encrypt && input.len() < 16 {
            return Err(sc_dom_err(
                scope,
                global,
                "The provided data is too small",
                "OperationError",
            ));
        }
        let res = call_op_raw(
            scope,
            global,
            "op_subtle_chacha20_poly1305",
            &[eb.into(), kb.into(), ivb.into(), aadb.into(), inb.into()],
        )?;
        let rb = read_bytes_from_val(scope, res);
        return Ok(bytes_to_ab(scope, &rb));
    }
    // AES-OCB
    if iv.is_empty() || iv.len() > 15 {
        return Err(sc_dom_err(
            scope,
            global,
            "AES-OCB IV length must be between 1 and 15 bytes",
            "OperationError",
        ));
    }
    if !matches!(tag_length, 64 | 96 | 128) {
        return Err(sc_dom_err(
            scope,
            global,
            "AES-OCB tagLength must be 64, 96, or 128 bits",
            "OperationError",
        ));
    }
    if !encrypt && input.len() < (tag_length as usize / 8) {
        return Err(sc_dom_err(
            scope,
            global,
            "The provided data is too small",
            "OperationError",
        ));
    }
    let tlv = v8::Integer::new_from_unsigned(scope, tag_length as u32);
    let res = call_op_raw(
        scope,
        global,
        "op_subtle_aes_ocb",
        &[
            eb.into(),
            kb.into(),
            ivb.into(),
            aadb.into(),
            inb.into(),
            tlv.into(),
        ],
    )?;
    let rb = read_bytes_from_val(scope, res);
    Ok(bytes_to_ab(scope, &rb))
}

// ============================================================================
// Argon2 (`Argon2d`, `Argon2i`, `Argon2id`)
// ============================================================================

pub(crate) struct Argon2Parsed {
    pub(crate) nonce: Vec<u8>,
    pub(crate) parallelism: u32,
    pub(crate) memory: u32,
    pub(crate) passes: u32,
    pub(crate) version: u32,
    pub(crate) secret_value: Vec<u8>,
    pub(crate) associated_data: Vec<u8>,
}

pub(crate) fn argon2_params<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    alg_obj: Local<'_, v8::Object>,
    method: &str,
) -> Result<Argon2Parsed, Local<'s, v8::Value>> {
    let nonce = require_buffer_member(scope, alg_obj, "nonce", method, "Argon2Params")?;
    let parallelism = enforce_int_member(
        scope,
        alg_obj,
        "parallelism",
        method,
        "Argon2Params",
        ULONG,
        false,
    )?
    .unwrap_or(0) as u32;
    let memory = enforce_int_member(
        scope,
        alg_obj,
        "memory",
        method,
        "Argon2Params",
        ULONG,
        false,
    )?
    .unwrap_or(0) as u32;
    let passes = enforce_int_member(
        scope,
        alg_obj,
        "passes",
        method,
        "Argon2Params",
        ULONG,
        false,
    )?
    .unwrap_or(0) as u32;
    let version = enforce_int_member(
        scope,
        alg_obj,
        "version",
        method,
        "Argon2Params",
        OCTET,
        true,
    )?
    .unwrap_or(0x13) as u32;
    let secret_value = opt_buf_member(scope, alg_obj, "secretValue", method, "Argon2Params")?;
    let associated_data = opt_buf_member(scope, alg_obj, "associatedData", method, "Argon2Params")?;
    Ok(Argon2Parsed {
        nonce,
        parallelism,
        memory,
        passes,
        version,
        secret_value,
        associated_data,
    })
}

pub(crate) fn argon2_derive_bits<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    alg_name: &str,
    p: &Argon2Parsed,
    base_key: Local<'_, v8::Object>,
    length_opt: Option<Local<'_, v8::Value>>,
    usage: &str,
) -> Result<Local<'s, v8::ArrayBuffer>, Local<'s, v8::Value>> {
    let len_u = enforce_opt_ulong(scope, length_opt, usage)?;
    require_base_key(scope, global, base_key, alg_name, usage)?;
    let Some(length) = len_u else {
        return Err(sc_dom_err(
            scope,
            global,
            &format!("No length was specified for the {alg_name} Derive Bits operation."),
            "OperationError",
        ));
    };
    if length < 32 || length % 8 != 0 {
        return Err(sc_dom_err(
            scope,
            global,
            "Argon2 derived length must be a multiple of 8 bits and at least 32 bits",
            "OperationError",
        ));
    }
    if p.version != 0x13
        || p.parallelism == 0
        || p.passes == 0
        || p.memory < p.parallelism.saturating_mul(8)
    {
        return Err(sc_dom_err(
            scope,
            global,
            "Invalid Argon2 parameters",
            "OperationError",
        ));
    }
    let password = key_raw_bytes(scope, global, base_key.into())?;
    let nv = v8_str(scope, alg_name);
    let pb = vec_to_u8_array(scope, &password);
    let nb = vec_to_u8_array(scope, &p.nonce);
    let sb = vec_to_u8_array(scope, &p.secret_value);
    let ab = vec_to_u8_array(scope, &p.associated_data);
    let pv = v8::Integer::new_from_unsigned(scope, p.parallelism);
    let mv = v8::Integer::new_from_unsigned(scope, p.memory);
    let tv = v8::Integer::new_from_unsigned(scope, p.passes);
    let vv = v8::Integer::new_from_unsigned(scope, p.version);
    let lv = v8::Integer::new_from_unsigned(scope, length / 8);
    let out_v = call_op_raw(
        scope,
        global,
        "op_subtle_argon2",
        &[
            nv.into(),
            pb.into(),
            nb.into(),
            sb.into(),
            ab.into(),
            tv.into(),
            mv.into(),
            pv.into(),
            vv.into(),
            lv.into(),
        ],
    )?;
    let out_b = read_bytes_from_val(scope, out_v);
    Ok(bytes_to_ab(scope, &out_b))
}

// ============================================================================
// SubtleCrypto.supports() helper for modern algorithms
// ============================================================================

fn sup_buf_len(scope: &mut v8::PinScope<'_, '_>, v: Local<'_, v8::Value>) -> Option<usize> {
    if let Ok(ab) = Local::<v8::ArrayBuffer>::try_from(v) {
        (!ab.was_detached()).then(|| ab.byte_length())
    } else if let Ok(vw) = Local::<v8::ArrayBufferView>::try_from(v) {
        (!vw.buffer(scope).is_some_and(|b| b.was_detached())).then(|| vw.byte_length())
    } else {
        None
    }
}

pub(crate) fn sup_kem_additional_alg_ok(
    scope: &mut v8::PinScope<'_, '_>,
    val: Local<'_, v8::Value>,
    shared_bits: u64,
) -> bool {
    let Some((dname, dopt)) = super::sup_parse_alg_pub(scope, val) else {
        return false;
    };
    match dname.as_str() {
        "AES-CBC" | "AES-CTR" | "AES-GCM" | "AES-KW" | "AES-OCB" => match dopt {
            None => matches!(shared_bits, 128 | 192 | 256),
            Some(dd) => match get_prop(scope, dd, "length").filter(|v| !v.is_undefined()) {
                None => matches!(shared_bits, 128 | 192 | 256),
                Some(v) => {
                    !v.is_symbol()
                        && v.number_value(scope)
                            .is_some_and(|n| n.is_finite() && n.trunc() == shared_bits as f64)
                }
            },
        },
        "ChaCha20-Poly1305" => shared_bits == 256,
        "HKDF" | "PBKDF2" | "Argon2d" | "Argon2i" | "Argon2id" => true,
        "HMAC" => {
            let Some(dd) = dopt else {
                return false;
            };
            if !super::sup_valid_hash_pub(scope, dd) {
                return false;
            }
            match get_prop(scope, dd, "length").filter(|v| !v.is_undefined()) {
                None => true,
                Some(v) => {
                    !v.is_symbol()
                        && v.number_value(scope).is_some_and(|n| {
                            n.is_finite()
                                && n.trunc() > (shared_bits - 8) as f64
                                && n.trunc() <= shared_bits as f64
                        })
                }
            }
        }
        "KMAC128" | "KMAC256" => match dopt {
            None => true,
            Some(dd) => match get_prop(scope, dd, "length").filter(|v| !v.is_undefined()) {
                None => true,
                Some(v) => {
                    !v.is_symbol()
                        && v.number_value(scope).is_some_and(|n| {
                            n.is_finite()
                                && n.trunc() > (shared_bits - 8) as f64
                                && n.trunc() <= shared_bits as f64
                        })
                }
            },
        },
        _ => false,
    }
}

pub(crate) fn sup_mldsa_context_ok(
    scope: &mut v8::PinScope<'_, '_>,
    dict_opt: Option<Local<'_, v8::Object>>,
) -> bool {
    let Some(d) = dict_opt else {
        return true;
    };
    get_prop(scope, d, "context")
        .filter(|v| !v.is_undefined())
        .is_none_or(|v| sup_buf_len(scope, v).is_some_and(|l| l <= 255))
}

pub(crate) fn sup_chacha20_params_ok(
    scope: &mut v8::PinScope<'_, '_>,
    d: Local<'_, v8::Object>,
) -> bool {
    get_prop(scope, d, "iv")
        .and_then(|v| sup_buf_len(scope, v))
        .is_some_and(|l| l == 12)
        && get_prop(scope, d, "additionalData")
            .filter(|v| !v.is_undefined())
            .is_none_or(|v| sup_buf_len(scope, v).is_some())
        && get_prop(scope, d, "tagLength")
            .filter(|v| !v.is_undefined())
            .is_none_or(|v| {
                !v.is_symbol()
                    && v.number_value(scope)
                        .is_some_and(|n| n.is_finite() && n.trunc() == 128.0)
            })
}

pub(crate) fn sup_aes_ocb_params_ok(
    scope: &mut v8::PinScope<'_, '_>,
    d: Local<'_, v8::Object>,
) -> bool {
    get_prop(scope, d, "iv")
        .and_then(|v| sup_buf_len(scope, v))
        .is_some_and(|l| (1..=15).contains(&l))
        && get_prop(scope, d, "additionalData")
            .filter(|v| !v.is_undefined())
            .is_none_or(|v| sup_buf_len(scope, v).is_some())
        && get_prop(scope, d, "tagLength")
            .filter(|v| !v.is_undefined())
            .is_none_or(|v| {
                !v.is_symbol()
                    && v.number_value(scope)
                        .is_some_and(|n| n.is_finite() && [64.0, 96.0, 128.0].contains(&n.trunc()))
            })
}
