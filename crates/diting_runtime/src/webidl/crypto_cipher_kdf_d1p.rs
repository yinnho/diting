//! Phase D1p: Native KDF (`HKDF`, `PBKDF2`), `ECDH` bit derivation, and `subtleCipher`
//! (`RSA-OAEP`, `AES-KW`, `AES-GCM`, `AES-CBC`, `AES-CTR`).

use v8::Local;

use super::blob_form_d1e::{call_method, get_prop, v8_str};
use super::canvas2d_elem_d1o::get_ops_obj;
use super::crypto_asym_d1p::{ec_material, rsa_material};
pub(super) use super::crypto_import_export_d1p::{
    cb_sc_digest, cb_sc_export_key, cb_sc_import_key,
};
use super::crypto_keys_d1p::{
    bytes_to_ab, call_op_raw, enforce_int_member, enforce_opt_ulong, err_msg_string, is_crypto_key,
    is_dom_exception, is_shared_buf, key_material, key_raw_bytes, normalize_for,
    off_thread_promise, require_base_key, require_buf_arg, require_buffer_member,
    require_hash_param, sc_dom_err, sc_resolve, sc_type_err, to_bytes_vec, CIPHER_ALGS, OCTET,
    ULONG, WRAP_ALGS,
};
use super::crypto_subtle_d1p::crypto_modern_d1p::{
    argon2_derive_bits, argon2_params, is_argon2, modern_aead_cipher, Argon2Parsed,
};
use super::fetch_helpers_d1j::{read_bytes_from_val, vec_to_u8_array};
use super::finalize_window::RawCb;

pub(crate) fn crypto_cipher_kdf_external_refs() -> [RawCb; 3] {
    [cb_sc_digest, cb_sc_import_key, cb_sc_export_key]
}

pub(super) enum SyncOrAsync<'s> {
    Sync(Local<'s, v8::ArrayBuffer>),
    Async(Local<'s, v8::Value>),
}

impl<'s> SyncOrAsync<'s> {
    pub(super) fn into_promise(self, scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Value> {
        match self {
            Self::Sync(ab) => sc_resolve(scope, ab.into()),
            Self::Async(p) => p,
        }
    }
}

pub(super) fn is_kdf(name: &str) -> bool {
    name == "HKDF" || name == "PBKDF2" || is_argon2(name)
}

pub(super) fn hash_block_size(hash: &str) -> usize {
    if hash == "SHA-384" || hash == "SHA-512" {
        128
    } else {
        64
    }
}

fn hash_out_len(hash: &str) -> usize {
    match hash {
        "SHA-1" => 20,
        "SHA-256" => 32,
        "SHA-384" => 48,
        "SHA-512" => 64,
        _ => 32,
    }
}

pub(super) struct KdfParsed {
    pub(super) hash: &'static str,
    pub(super) salt: Vec<u8>,
    pub(super) info: Vec<u8>,
    pub(super) iterations: u64,
    pub(super) argon2: Option<Argon2Parsed>,
}

pub(super) fn kdf_params<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    alg_name: &str,
    alg_obj: Local<'_, v8::Object>,
    method: &str,
) -> Result<KdfParsed, Local<'s, v8::Value>> {
    if is_argon2(alg_name) {
        let a2 = argon2_params(scope, alg_obj, method)?;
        return Ok(KdfParsed {
            hash: "",
            salt: Vec::new(),
            info: Vec::new(),
            iterations: 0,
            argon2: Some(a2),
        });
    }
    if alg_name == "HKDF" {
        let hash = require_hash_param(scope, global, alg_obj, method, "HkdfParams")?;
        let salt = require_buffer_member(scope, alg_obj, "salt", method, "HkdfParams")?;
        let info = require_buffer_member(scope, alg_obj, "info", method, "HkdfParams")?;
        return Ok(KdfParsed {
            hash,
            salt,
            info,
            iterations: 0,
            argon2: None,
        });
    }
    let salt = require_buffer_member(scope, alg_obj, "salt", method, "Pbkdf2Params")?;
    let iterations = enforce_int_member(
        scope,
        alg_obj,
        "iterations",
        method,
        "Pbkdf2Params",
        ULONG,
        false,
    )?
    .unwrap_or(0);
    let hash = require_hash_param(scope, global, alg_obj, method, "Pbkdf2Params")?;
    Ok(KdfParsed {
        hash,
        salt,
        info: Vec::new(),
        iterations,
        argon2: None,
    })
}

pub(super) fn kdf_derive_bits<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    alg_name: &str,
    p: &KdfParsed,
    base_key: Local<'_, v8::Object>,
    length_opt: Option<Local<'_, v8::Value>>,
    usage: &str,
) -> Result<SyncOrAsync<'s>, Local<'s, v8::Value>> {
    if let Some(ref a2) = p.argon2 {
        let ab = argon2_derive_bits(scope, global, alg_name, a2, base_key, length_opt, usage)?;
        return Ok(SyncOrAsync::Sync(ab));
    }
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
    let bytes = key_raw_bytes(scope, global, base_key.into())?;
    if alg_name == "HKDF" {
        if length % 8 != 0 {
            return Err(sc_dom_err(
                scope,
                global,
                "The length provided for HKDF is not a multiple of 8 bits.",
                "OperationError",
            ));
        }
        if (length / 8) as usize > 255 * hash_out_len(p.hash) {
            return Err(sc_dom_err(
                scope,
                global,
                "The length provided for HKDF is too large.",
                "OperationError",
            ));
        }
        let hv = v8_str(scope, p.hash);
        let bu = vec_to_u8_array(scope, &bytes);
        let su = vec_to_u8_array(scope, &p.salt);
        let iu = vec_to_u8_array(scope, &p.info);
        let nv = v8::Integer::new_from_unsigned(scope, length / 8);
        let out_v = call_op_raw(
            scope,
            global,
            "op_subtle_hkdf",
            &[hv.into(), bu.into(), su.into(), iu.into(), nv.into()],
        )?;
        let out_b = read_bytes_from_val(scope, out_v);
        return Ok(SyncOrAsync::Sync(bytes_to_ab(scope, &out_b)));
    }
    if length % 8 != 0 {
        return Err(sc_dom_err(
            scope,
            global,
            "Length for PBKDF2 key derivation must be a multiple of 8 bits.",
            "OperationError",
        ));
    }
    if p.iterations == 0 {
        return Err(sc_dom_err(
            scope,
            global,
            "PBKDF2 requires iterations > 0",
            "OperationError",
        ));
    }
    Ok(SyncOrAsync::Async(off_thread_promise(
        scope,
        global,
        "pbkdf2",
        p.hash,
        p.iterations as f64,
        (length / 8) as f64,
        &[&bytes, &p.salt],
        None,
        false,
    )))
}

fn read_derive_public<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    alg_obj: Local<'_, v8::Object>,
    op_name: &str,
) -> Result<Local<'s, v8::Object>, Local<'s, v8::Value>> {
    let k_pub = v8_str(scope, "public");
    let pub_val = {
        v8::tc_scope!(let tc, scope);
        match alg_obj.get(tc, k_pub.into()) {
            Some(v) if !tc.has_caught() => Ok(v),
            _ => {
                let ex = tc.exception().unwrap_or_else(|| v8::undefined(tc).into());
                tc.reset();
                Err(ex)
            }
        }
    }?;
    if !is_crypto_key(scope, global, pub_val) {
        return Err(sc_type_err(
            scope,
            &format!(
                "Failed to execute '{op_name}' on 'SubtleCrypto': EcdhKeyDeriveParams: public: Must be a CryptoKey"
            ),
        ));
    }
    Local::<v8::Object>::try_from(pub_val).map_err(|_| sc_type_err(scope, "Invalid CryptoKey"))
}

fn truncate_derived_bits<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    secret: &[u8],
    length_opt: Option<Local<'_, v8::Value>>,
    method: &str,
) -> Result<Local<'s, v8::ArrayBuffer>, Local<'s, v8::Value>> {
    let Some(bit_u) = enforce_opt_ulong(scope, length_opt, method)? else {
        return Ok(bytes_to_ab(scope, secret));
    };
    let bit_len = bit_u as usize;
    if bit_len == 0 {
        return Ok(bytes_to_ab(scope, &[]));
    }
    if bit_len > secret.len() * 8 {
        return Err(sc_dom_err(
            scope,
            global,
            "The length provided is too large.",
            "OperationError",
        ));
    }
    let byte_len = bit_len.div_ceil(8);
    let mut out = secret[..byte_len].to_vec();
    let rem = bit_len % 8;
    if rem != 0 {
        out[byte_len - 1] &= 0xFFu8 << (8 - rem);
    }
    Ok(bytes_to_ab(scope, &out))
}

pub(super) fn ecdh_derive_bits<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    alg_obj: Local<'_, v8::Object>,
    base_key: Local<'_, v8::Object>,
    length_opt: Option<Local<'_, v8::Value>>,
    usage: &str,
) -> Result<Local<'s, v8::ArrayBuffer>, Local<'s, v8::Value>> {
    let pub_o = read_derive_public(scope, global, alg_obj, usage)?;
    require_base_key(scope, global, base_key, "ECDH", usage)?;
    let m = ec_material(scope, global, base_key.into())?;
    if !get_prop(scope, base_key, "type")
        .is_some_and(|v| v.to_rust_string_lossy(scope) == "private")
    {
        return Err(sc_dom_err(
            scope,
            global,
            "The key is not of the expected type",
            "InvalidAccessError",
        ));
    }
    let pm = ec_material(scope, global, pub_o.into())?;
    let pub_alg = get_prop(scope, pub_o, "algorithm")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|a| get_prop(scope, a, "name"))
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let pub_type = get_prop(scope, pub_o, "type")
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let m_crv = get_prop(scope, m, "curve")
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let pm_crv = get_prop(scope, pm, "curve")
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if pub_alg != "ECDH" || pub_type != "public" || pm_crv != m_crv {
        return Err(sc_dom_err(
            scope,
            global,
            "The ECDH 'public' key is of the wrong type or curve",
            "InvalidAccessError",
        ));
    }
    let crv_v = v8_str(scope, &m_crv);
    let scalar_v = get_prop(scope, m, "scalar").unwrap_or_else(|| v8::undefined(scope).into());
    let sec1_v = get_prop(scope, pm, "sec1").unwrap_or_else(|| v8::undefined(scope).into());
    let sec_res = call_op_raw(
        scope,
        global,
        "op_subtle_ecdh_derive_bits",
        &[crv_v.into(), scalar_v, sec1_v],
    )?;
    let secret = read_bytes_from_val(scope, sec_res);
    truncate_derived_bits(scope, global, &secret, length_opt, usage)
}

pub(super) fn x25519_derive_bits<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    alg_name: &str,
    alg_obj: Local<'_, v8::Object>,
    base_key: Local<'_, v8::Object>,
    length_opt: Option<Local<'_, v8::Value>>,
    usage: &str,
) -> Result<Local<'s, v8::ArrayBuffer>, Local<'s, v8::Value>> {
    let pub_o = read_derive_public(scope, global, alg_obj, usage)?;
    require_base_key(scope, global, base_key, alg_name, usage)?;
    if !get_prop(scope, base_key, "type")
        .is_some_and(|v| v.to_rust_string_lossy(scope) == "private")
    {
        return Err(sc_dom_err(
            scope,
            global,
            "The key is not of the expected type",
            "InvalidAccessError",
        ));
    }
    let pub_alg = get_prop(scope, pub_o, "algorithm")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|a| get_prop(scope, a, "name"))
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let pub_type = get_prop(scope, pub_o, "type")
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if pub_alg != alg_name || pub_type != "public" {
        return Err(sc_dom_err(
            scope,
            global,
            &format!("The {alg_name} 'public' key is of the wrong type"),
            "InvalidAccessError",
        ));
    }
    let bm = key_material(scope, global, base_key.into()).and_then(|v| {
        Local::<v8::Object>::try_from(v)
            .map_err(|_| sc_dom_err(scope, global, "", "InvalidAccessError"))
    })?;
    let pm = key_material(scope, global, pub_o.into()).and_then(|v| {
        Local::<v8::Object>::try_from(v)
            .map_err(|_| sc_dom_err(scope, global, "", "InvalidAccessError"))
    })?;
    let seed_v = get_prop(scope, bm, "seed").unwrap_or_else(|| v8::undefined(scope).into());
    let peer_v = get_prop(scope, pm, "pub").unwrap_or_else(|| v8::undefined(scope).into());
    let derive_op = if alg_name == "X448" {
        "op_subtle_x448_derive"
    } else {
        "op_subtle_x25519_derive"
    };
    let sec_res = call_op_raw(scope, global, derive_op, &[seed_v, peer_v])?;
    let secret = read_bytes_from_val(scope, sec_res);
    truncate_derived_bits(scope, global, &secret, length_opt, usage)
}

fn require_cipher_buf<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    alg: Local<'_, v8::Object>,
    member: &str,
    cipher_op: &str,
    dict_name: &str,
) -> Result<Vec<u8>, Local<'s, v8::Value>> {
    let mk = v8_str(scope, member);
    let has = alg.has(scope, mk.into()).unwrap_or(false);
    let val = if has {
        alg.get(scope, mk.into())
            .unwrap_or_else(|| v8::undefined(scope).into())
    } else {
        v8::undefined(scope).into()
    };
    if !has || val.is_undefined() {
        return Err(sc_type_err(
            scope,
            &format!(
                "Failed to execute '{cipher_op}' on 'SubtleCrypto': {dict_name}: {member}: Missing required property"
            ),
        ));
    }
    if is_shared_buf(scope, val) || (!val.is_array_buffer() && !val.is_array_buffer_view()) {
        return Err(sc_type_err(
            scope,
            &format!(
                "Failed to execute '{cipher_op}' on 'SubtleCrypto': {dict_name}: {member}: Not a BufferSource"
            ),
        ));
    }
    Ok(to_bytes_vec(scope, val))
}

pub(super) enum CipherInput<'a, 's> {
    Val(Local<'s, v8::Value>),
    Bytes(&'a [u8]),
}

impl<'a, 's> CipherInput<'a, 's> {
    pub(super) fn resolve(
        self,
        scope: &mut v8::PinScope<'s, '_>,
        cipher_op: &str,
    ) -> Result<Vec<u8>, Local<'s, v8::Value>> {
        match self {
            Self::Bytes(b) => Ok(b.to_vec()),
            Self::Val(v) => require_buf_arg(scope, v, cipher_op, 3),
        }
    }
}

pub(super) fn subtle_cipher<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    encrypt: bool,
    algorithm: Local<'_, v8::Value>,
    key: Local<'_, v8::Object>,
    input_src: CipherInput<'_, 's>,
    via_wrap: bool,
) -> Result<SyncOrAsync<'s>, Local<'s, v8::Value>> {
    let cipher_op = if via_wrap {
        if encrypt {
            "wrapKey"
        } else {
            "unwrapKey"
        }
    } else if encrypt {
        "encrypt"
    } else {
        "decrypt"
    };
    let supported: &[&str] = if via_wrap { &WRAP_ALGS } else { &CIPHER_ALGS };
    let (alg_name, alg) = normalize_for(scope, global, algorithm, cipher_op, supported)?;

    if alg_name == "RSA-OAEP" {
        let label = match get_prop(scope, alg, "label").filter(|v| !v.is_undefined()) {
            Some(v) => {
                if is_shared_buf(scope, v) || (!v.is_array_buffer() && !v.is_array_buffer_view()) {
                    return Err(sc_type_err(
                        scope,
                        &format!(
                            "Failed to execute '{cipher_op}' on 'SubtleCrypto': RsaOaepParams: label: Not a BufferSource"
                        ),
                    ));
                }
                to_bytes_vec(scope, v)
            }
            None => Vec::new(),
        };
        let input = input_src.resolve(scope, cipher_op)?;
        require_base_key(scope, global, key, &alg_name, cipher_op)?;
        let m = rsa_material(scope, global, key.into())?;
        let ktype = get_prop(scope, key, "type")
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        if (encrypt && ktype != "public") || (!encrypt && ktype != "private") {
            return Err(sc_dom_err(
                scope,
                global,
                "The key is not of the expected type",
                "InvalidAccessError",
            ));
        }
        let hash = get_prop(scope, key, "algorithm")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|a| get_prop(scope, a, "hash"))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|h| get_prop(scope, h, "name"))
            .map(|v| v.to_rust_string_lossy(scope))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "SHA-256".to_string());
        let rd_f = |s: &mut v8::PinScope<'_, '_>, nm: &str| {
            get_prop(s, m, nm)
                .filter(|v| !v.is_null_or_undefined())
                .map(|v| read_bytes_from_val(s, v))
                .unwrap_or_default()
        };
        let n = rd_f(scope, "n");
        let e = rd_f(scope, "e");
        let d = if encrypt {
            Vec::new()
        } else {
            rd_f(scope, "d")
        };
        let p = if encrypt {
            Vec::new()
        } else {
            rd_f(scope, "p")
        };
        let q = if encrypt {
            Vec::new()
        } else {
            rd_f(scope, "q")
        };
        return Ok(SyncOrAsync::Async(off_thread_promise(
            scope,
            global,
            "rsa_oaep",
            &hash,
            if encrypt { 1.0 } else { 0.0 },
            0.0,
            &[&label, &n, &e, &d, &p, &q, &input],
            None,
            false,
        )));
    }

    if alg_name == "AES-KW" {
        let input = input_src.resolve(scope, cipher_op)?;
        require_base_key(scope, global, key, &alg_name, cipher_op)?;
        let bytes = key_raw_bytes(scope, global, key.into())?;
        if input.len() < if encrypt { 16 } else { 24 } {
            return Err(sc_dom_err(
                scope,
                global,
                "The provided data is too small",
                "OperationError",
            ));
        }
        if !input.len().is_multiple_of(8) {
            return Err(sc_dom_err(
                scope,
                global,
                "The AES-KW input data length is invalid: not a multiple of 8 bytes",
                "DataError",
            ));
        }
        let eb = v8::Boolean::new(scope, encrypt);
        let kb = vec_to_u8_array(scope, &bytes);
        let ib = vec_to_u8_array(scope, &input);
        let res = call_op_raw(
            scope,
            global,
            "op_subtle_aes_kw",
            &[eb.into(), kb.into(), ib.into()],
        )?;
        let rb = read_bytes_from_val(scope, res);
        return Ok(SyncOrAsync::Sync(bytes_to_ab(scope, &rb)));
    }

    if alg_name == "ChaCha20-Poly1305" || alg_name == "AES-OCB" {
        let ab = modern_aead_cipher(
            scope, global, &alg_name, encrypt, alg, key, input_src, cipher_op,
        )?;
        return Ok(SyncOrAsync::Sync(ab));
    }

    if alg_name == "AES-GCM" {
        let iv = require_cipher_buf(scope, alg, "iv", cipher_op, "AeadParams")?;
        let aad = match get_prop(scope, alg, "additionalData").filter(|v| !v.is_undefined()) {
            Some(v) => {
                if is_shared_buf(scope, v) || (!v.is_array_buffer() && !v.is_array_buffer_view()) {
                    return Err(sc_type_err(
                        scope,
                        &format!(
                            "Failed to execute '{cipher_op}' on 'SubtleCrypto': AeadParams: additionalData: Not a BufferSource"
                        ),
                    ));
                }
                to_bytes_vec(scope, v)
            }
            None => Vec::new(),
        };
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
        require_base_key(scope, global, key, &alg_name, cipher_op)?;
        let bytes = key_raw_bytes(scope, global, key.into())?;
        if ![32, 64, 96, 104, 112, 120, 128].contains(&tag_length) {
            return Err(sc_dom_err(
                scope,
                global,
                "The tag length is invalid: Must be 32, 64, 96, 104, 112, 120, or 128 bits",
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
        let eb = v8::Boolean::new(scope, encrypt);
        let kb = vec_to_u8_array(scope, &bytes);
        let ivb = vec_to_u8_array(scope, &iv);
        let aadb = vec_to_u8_array(scope, &aad);
        let inb = vec_to_u8_array(scope, &input);
        let tlb = v8::Integer::new_from_unsigned(scope, (tag_length / 8) as u32);
        let res = call_op_raw(
            scope,
            global,
            "op_subtle_aes_gcm",
            &[
                eb.into(),
                kb.into(),
                ivb.into(),
                aadb.into(),
                inb.into(),
                tlb.into(),
            ],
        )?;
        let rb = read_bytes_from_val(scope, res);
        return Ok(SyncOrAsync::Sync(bytes_to_ab(scope, &rb)));
    }

    if alg_name == "AES-CBC" {
        let iv = require_cipher_buf(scope, alg, "iv", cipher_op, "AesCbcParams")?;
        let input = input_src.resolve(scope, cipher_op)?;
        require_base_key(scope, global, key, &alg_name, cipher_op)?;
        let bytes = key_raw_bytes(scope, global, key.into())?;
        if iv.len() != 16 {
            return Err(sc_dom_err(
                scope,
                global,
                "The \"iv\" has an unexpected length -- must be 16 bytes",
                "OperationError",
            ));
        }
        let eb = v8::Boolean::new(scope, encrypt);
        let kb = vec_to_u8_array(scope, &bytes);
        let ivb = vec_to_u8_array(scope, &iv);
        let inb = vec_to_u8_array(scope, &input);
        let res = call_op_raw(
            scope,
            global,
            "op_subtle_aes_cbc",
            &[eb.into(), kb.into(), ivb.into(), inb.into()],
        )?;
        let rb = read_bytes_from_val(scope, res);
        return Ok(SyncOrAsync::Sync(bytes_to_ab(scope, &rb)));
    }

    // AES-CTR
    let counter = require_cipher_buf(scope, alg, "counter", cipher_op, "AesCtrParams")?;
    let length = enforce_int_member(
        scope,
        alg,
        "length",
        cipher_op,
        "AesCtrParams",
        OCTET,
        false,
    )?
    .unwrap_or(0);
    let input = input_src.resolve(scope, cipher_op)?;
    require_base_key(scope, global, key, &alg_name, cipher_op)?;
    let bytes = key_raw_bytes(scope, global, key.into())?;
    if counter.len() != 16 {
        return Err(sc_dom_err(
            scope,
            global,
            "The \"counter\" has an unexpected length -- must be 16 bytes",
            "OperationError",
        ));
    }
    if !(1..=128).contains(&length) {
        return Err(sc_dom_err(
            scope,
            global,
            "The \"length\" member must be >= 1 and <= 128",
            "OperationError",
        ));
    }
    let Some(ops) = get_ops_obj(scope, global) else {
        return Err(sc_dom_err(scope, global, "", "OperationError"));
    };
    let kb = vec_to_u8_array(scope, &bytes);
    let cb = vec_to_u8_array(scope, &counter);
    let lb = v8::Integer::new_from_unsigned(scope, length as u32);
    let inb = vec_to_u8_array(scope, &input);
    let op_res = {
        v8::tc_scope!(let tc, scope);
        match call_method(
            tc,
            ops,
            "op_subtle_aes_ctr",
            &[kb.into(), cb.into(), lb.into(), inb.into()],
        ) {
            Some(v) if !tc.has_caught() => Ok(v),
            _ => {
                let ex = tc.exception().unwrap_or_else(|| v8::undefined(tc).into());
                tc.reset();
                Err(ex)
            }
        }
    };
    match op_res {
        Ok(v) => {
            let rb = read_bytes_from_val(scope, v);
            Ok(SyncOrAsync::Sync(bytes_to_ab(scope, &rb)))
        }
        Err(ex) => {
            if is_dom_exception(scope, global, ex) {
                return Err(ex);
            }
            let msg = err_msg_string(scope, ex);
            if msg == "AES-CTR counter overflow" {
                return Err(sc_dom_err(
                    scope,
                    global,
                    "The input is too large for the counter length.",
                    "DataError",
                ));
            }
            Err(sc_dom_err(scope, global, &msg, "OperationError"))
        }
    }
}
