// ---------------------------------------------------------------------------
// WebCrypto RSA (RSA-OAEP / RSASSA-PKCS1-v1_5 / RSA-PSS), backed by BoringSSL
// (`crypto_boring`). Key material travels between the JS shim and these ops
// as a flat payload of ten u16-BE length-prefixed sections in this order:
// [pkcs8 DER (private), SPKI DER (public), n, e, d, p, q, dp, dq, qi].
// Private-only sections carry length 0 on public keys and vice versa
// (spki/n/e always present). Integers cross the op boundary as minimal
// big-endian bytes both ways.
// ---------------------------------------------------------------------------

use std::ffi::{c_int, c_uint};
use std::ptr;

use diting_ops::diting_op;

use super::crypto_boring::{
    self, BigNum, BnCtx, EvpPkey, EvpPkeyCtx, OpenSslBuf, RsaKey, check_ok, clear_err,
};
use super::crypto_secret::crypto_err;

/// Flat ten-section payload shared with the JS shim (`ecdsa_flat` sibling).
pub(crate) fn rsa_flat(parts: [&[u8]; 10]) -> Vec<u8> {
    let mut out = Vec::with_capacity(20 + parts.iter().map(|p| p.len()).sum::<usize>());
    for p in parts {
        out.extend_from_slice(&(p.len() as u16).to_be_bytes());
        out.extend_from_slice(p);
    }
    out
}

fn rsa_key_flat(key: &RsaKey) -> Result<Vec<u8>, diting_runtime::JsErrorBox> {
    let pkey = EvpPkey::from_rsa_key(key).ok_or_else(|| crypto_err("RSA EVP_PKEY wrap failed"))?;
    let pkcs8 = pkey
        .marshal_pkcs8()
        .ok_or_else(|| crypto_err("RSA PKCS#8 encode failed"))?;
    let spki = pkey
        .marshal_spki()
        .ok_or_else(|| crypto_err("RSA SPKI encode failed"))?;
    // SAFETY: `key` is a valid two-prime private RSA key; `RSA_get0_*` return
    // borrowed `BIGNUM` pointers valid for the lifetime of `key`.
    let (n, e, d, p, q, dp, dq, qi) = unsafe {
        let r = key.as_const();
        (
            crypto_boring::bn_to_be_bytes(btls_sys::RSA_get0_n(r)),
            crypto_boring::bn_to_be_bytes(btls_sys::RSA_get0_e(r)),
            crypto_boring::bn_to_be_bytes(btls_sys::RSA_get0_d(r)),
            crypto_boring::bn_to_be_bytes(btls_sys::RSA_get0_p(r)),
            crypto_boring::bn_to_be_bytes(btls_sys::RSA_get0_q(r)),
            crypto_boring::bn_to_be_bytes(btls_sys::RSA_get0_dmp1(r)),
            crypto_boring::bn_to_be_bytes(btls_sys::RSA_get0_dmq1(r)),
            crypto_boring::bn_to_be_bytes(btls_sys::RSA_get0_iqmp(r)),
        )
    };
    if d.is_empty()
        || p.is_empty()
        || q.is_empty()
        || dp.is_empty()
        || dq.is_empty()
        || qi.is_empty()
    {
        return Err(crypto_err("only two-prime RSA keys are supported"));
    }
    Ok(rsa_flat([
        &pkcs8[..],
        &spki[..],
        &n[..],
        &e[..],
        &d[..],
        &p[..],
        &q[..],
        &dp[..],
        &dq[..],
        &qi[..],
    ]))
}

fn public_flat(key: &RsaKey) -> Result<Vec<u8>, diting_runtime::JsErrorBox> {
    let pkey = EvpPkey::from_rsa_key(key).ok_or_else(|| crypto_err("RSA EVP_PKEY wrap failed"))?;
    let spki = pkey
        .marshal_spki()
        .ok_or_else(|| crypto_err("RSA SPKI encode failed"))?;
    // SAFETY: `key` is a valid public RSA key; `RSA_get0_{n,e}` borrow from `key`.
    let (n, e) = unsafe {
        let r = key.as_const();
        (
            crypto_boring::bn_to_be_bytes(btls_sys::RSA_get0_n(r)),
            crypto_boring::bn_to_be_bytes(btls_sys::RSA_get0_e(r)),
        )
    };
    let empty: &[u8] = &[];
    Ok(rsa_flat([
        empty,
        &spki[..],
        &n[..],
        &e[..],
        empty,
        empty,
        empty,
        empty,
        empty,
        empty,
    ]))
}

/// Chrome 157 (BoringSSL) imports and generates RSA keys from 512 bits up.
/// Size failures carry [`RSA_TOO_SMALL`] so the JS side can give each format
/// Chrome's own face (an empty DataError, or OperationError for a jwk public
/// key).
pub(crate) const RSA_MIN_BITS: usize = 512;
pub(crate) const RSA_MAX_BITS: usize = 16_384;
/// Bound RSA prime generation to 4096 bits so untrusted JS cannot pin
/// blocking-pool threads searching 8192/16384-bit primes.
pub(crate) const RSA_MAX_GEN_BITS: usize = 4096;
pub(crate) const RSA_TOO_SMALL: &str = "RSA modulus too small";
/// Any PKCS#8 private / SPKI public RSA key Chrome 157 would refuse (malformed
/// DER, trailing bytes, multi-prime, inconsistent n/e/d, CRT members that are
/// not exactly the ones d/p/q imply, SPKI parameters other than NULL): one
/// empty DataError on the JS side, probed.
pub(crate) const RSA_KEY_INVALID: &str = "RSA key data invalid";

const MAX_RSA_DER_BYTES: usize = 64 * 1024;
const MAX_RSA_INT_RAW_BYTES: usize = 64 * 1024;
const MAX_RSA_INT_SIG_BYTES: usize = RSA_MAX_BITS / 8;

/// Construct a `BigNum` from big-endian bytes only after verifying both the
/// raw slice and the zero-trimmed integer fit within `RSA_MAX_BITS`,
/// preventing multi-MB allocations from page-controlled JWK/DER inputs.
fn bounded_uint(raw: &[u8]) -> Result<BigNum, diting_runtime::JsErrorBox> {
    if raw.len() > MAX_RSA_INT_RAW_BYTES {
        return Err(crypto_err(RSA_KEY_INVALID));
    }
    let first_nz = raw.iter().position(|&b| b != 0).unwrap_or(raw.len());
    let trimmed = &raw[first_nz..];
    if trimmed.len() > MAX_RSA_INT_SIG_BYTES {
        return Err(crypto_err(RSA_KEY_INVALID));
    }
    BigNum::from_be_bytes(trimmed).ok_or_else(|| crypto_err(RSA_KEY_INVALID))
}

fn compute_crt(d: &BigNum, p: &BigNum, q: &BigNum) -> Option<(BigNum, BigNum, BigNum)> {
    if p.is_zero() || p.is_one() || q.is_zero() || q.is_one() {
        return None;
    }
    let (ctx, one, pm1, qm1, dp, dq, qi) = (
        BnCtx::new()?,
        BigNum::from_u64(1)?,
        BigNum::new()?,
        BigNum::new()?,
        BigNum::new()?,
        BigNum::new()?,
        BigNum::new()?,
    );
    // SAFETY: all `BigNum`s and `ctx` are valid and owned above.
    unsafe {
        check_ok(btls_sys::BN_sub(pm1.as_ptr(), p.as_const(), one.as_const()))?;
        check_ok(btls_sys::BN_sub(qm1.as_ptr(), q.as_const(), one.as_const()))?;
        if pm1.is_zero() || qm1.is_zero() {
            return None;
        }
        check_ok(btls_sys::BN_nnmod(
            dp.as_ptr(),
            d.as_const(),
            pm1.as_const(),
            ctx.as_ptr(),
        ))?;
        check_ok(btls_sys::BN_nnmod(
            dq.as_ptr(),
            d.as_const(),
            qm1.as_const(),
            ctx.as_ptr(),
        ))?;
        if btls_sys::BN_mod_inverse(qi.as_ptr(), q.as_const(), p.as_const(), ctx.as_ptr()).is_null()
        {
            clear_err();
            return None;
        }
    }
    Some((dp, dq, qi))
}

fn rsa_public(n: &BigNum, e: &BigNum) -> Result<RsaKey, diting_runtime::JsErrorBox> {
    let n_bits = n.num_bits();
    if n_bits < RSA_MIN_BITS {
        return Err(crypto_err(RSA_TOO_SMALL));
    }
    if n_bits > RSA_MAX_BITS || e.num_bits() > RSA_MAX_BITS {
        return Err(crypto_err(RSA_KEY_INVALID));
    }
    RsaKey::from_public(n, e).ok_or_else(|| crypto_err(RSA_KEY_INVALID))
}

fn private_from_components(
    n: &BigNum,
    e: &BigNum,
    d: &BigNum,
    p: &BigNum,
    q: &BigNum,
) -> Result<RsaKey, diting_runtime::JsErrorBox> {
    let n_bits = n.num_bits();
    if n_bits < RSA_MIN_BITS {
        return Err(crypto_err(RSA_TOO_SMALL));
    }
    if n_bits > RSA_MAX_BITS
        || e.num_bits() > RSA_MAX_BITS
        || d.num_bits() > RSA_MAX_BITS
        || p.num_bits() > RSA_MAX_BITS
        || q.num_bits() > RSA_MAX_BITS
    {
        return Err(crypto_err(RSA_KEY_INVALID));
    }
    let (dp, dq, qi) =
        compute_crt(d, p, q).ok_or_else(|| crypto_err("invalid RSA private key components"))?;
    RsaKey::from_private(n, e, d, p, q, &dp, &dq, &qi)
        .ok_or_else(|| crypto_err("invalid RSA private key components"))
}

/// Generate an RSA keypair. `bits` is the modulus length; `e` the public
/// exponent. Returns the full ten-section payload. Plain fn, not an op: the
/// async glue (`op_subtle_async`) runs it on the blocking pool (#69).
/// `bits` arrives already rounded down to a multiple of 128 (Chrome's
/// BoringSSL keygen does that: 520 -> 512, 1016 -> 896).
pub(crate) fn rsa_generate_flat(bits: u32, e: u32) -> Result<Vec<u8>, String> {
    if (bits as usize) < RSA_MIN_BITS {
        return Err(RSA_TOO_SMALL.to_string());
    }
    if (bits as usize) > RSA_MAX_GEN_BITS {
        return Err(format!(
            "RSA key generation modulus {bits} exceeds the supported maximum of {RSA_MAX_GEN_BITS} bits"
        ));
    }
    if e < 3 || (e & 1) == 0 {
        return Err("RSA public exponent must be an odd integer >= 3".to_string());
    }
    let sk = RsaKey::generate(bits as i32, u64::from(e))
        .ok_or_else(|| "RSA key generation failed".to_string())?;
    rsa_key_flat(&sk).map_err(|err| err.to_string())
}

/// Import a public key from (n, e) big-endian integers (JWK path). Returns
/// the payload with only the public sections set. An n/e that is not a
/// valid RSA public key (even or 1 or oversize e, e >= n, even or zero n) is
/// Chrome 157's empty-message OperationError.
#[diting_op]
#[buffer]
pub(crate) fn op_subtle_rsa_import_public(
    #[buffer] n: &[u8],
    #[buffer] e: &[u8],
) -> Result<Vec<u8>, diting_runtime::JsErrorBox> {
    let n_bn = bounded_uint(n).map_err(|_| crypto_err(""))?;
    let e_bn = bounded_uint(e).map_err(|_| crypto_err(""))?;
    let pk = rsa_public(&n_bn, &e_bn).map_err(|err| {
        if err.to_string() == RSA_TOO_SMALL {
            err
        } else {
            crypto_err("")
        }
    })?;
    public_flat(&pk)
}

/// Import a public key from SPKI DER. Returns the public-only payload.
#[diting_op]
#[buffer]
pub(crate) fn op_subtle_rsa_import_spki(
    #[buffer] spki: &[u8],
) -> Result<Vec<u8>, diting_runtime::JsErrorBox> {
    rsa_import_spki(spki)
}

fn rsa_import_spki(spki: &[u8]) -> Result<Vec<u8>, diting_runtime::JsErrorBox> {
    if spki.len() > MAX_RSA_DER_BYTES {
        return Err(crypto_err(RSA_KEY_INVALID));
    }
    // BoringSSL `EVP_parse_public_key` enforces rsaEncryption OID, exact NULL
    // parameters, zero unused bits, canonical non-negative PKCS#1 integers,
    // no trailing bytes, and `RSA_check_key` (512..=16384 bits, odd n, odd
    // 2..=33-bit e).
    let pkey = EvpPkey::parse_spki(spki).ok_or_else(|| crypto_err(RSA_KEY_INVALID))?;
    if pkey.id() != btls_sys::EVP_PKEY_RSA {
        return Err(crypto_err(RSA_KEY_INVALID));
    }
    let pk = pkey.get1_rsa().ok_or_else(|| crypto_err(RSA_KEY_INVALID))?;
    public_flat(&pk)
}

/// Import a private key from (n, e, d, p, q) big-endian integers (JWK path —
/// dp/dq/qi are recomputed per RFC 8017 so exported JWKs round-trip). Returns
/// the full payload.
#[diting_op]
#[buffer]
pub(crate) fn op_subtle_rsa_import_private(
    #[buffer] n: &[u8],
    #[buffer] e: &[u8],
    #[buffer] d: &[u8],
    #[buffer] p: &[u8],
    #[buffer] q: &[u8],
) -> Result<Vec<u8>, diting_runtime::JsErrorBox> {
    let sk = private_from_components(
        &bounded_uint(n)?,
        &bounded_uint(e)?,
        &bounded_uint(d)?,
        &bounded_uint(p)?,
        &bounded_uint(q)?,
    )?;
    rsa_key_flat(&sk)
}

/// Import a private key from PKCS#8 DER. Returns the full payload.
#[diting_op]
#[buffer]
pub(crate) fn op_subtle_rsa_import_pkcs8(
    #[buffer] pkcs8: &[u8],
) -> Result<Vec<u8>, diting_runtime::JsErrorBox> {
    rsa_import_pkcs8(pkcs8)
}

fn rsa_import_pkcs8(pkcs8: &[u8]) -> Result<Vec<u8>, diting_runtime::JsErrorBox> {
    if pkcs8.len() > MAX_RSA_DER_BYTES {
        return Err(crypto_err(RSA_KEY_INVALID));
    }
    // BoringSSL `EVP_parse_private_key` enforces PrivateKeyInfo v0,
    // rsaEncryption OID with NULL params, two-prime RSAPrivateKey v0,
    // canonical integers, no trailing bytes, and full `RSA_check_key`
    // (including reduced CRT parameter checks dp < p-1, dq < q-1, qi < p).
    let pkey = EvpPkey::parse_pkcs8(pkcs8).ok_or_else(|| crypto_err(RSA_KEY_INVALID))?;
    if pkey.id() != btls_sys::EVP_PKEY_RSA {
        return Err(crypto_err(RSA_KEY_INVALID));
    }
    let sk = pkey.get1_rsa().ok_or_else(|| crypto_err(RSA_KEY_INVALID))?;
    rsa_key_flat(&sk)
}

/// RSA-OAEP encrypt/decrypt. `hash` selects the MGF1 hash (and the label
/// hash — WebCrypto uses the same hash for both); `label` is the optional
/// OAEP label. The encrypt arm takes only (n, e); the decrypt arm takes the
/// full private components. Any crypto failure (corrupt ciphertext, label
/// mismatch, wrong length) surfaces as the WebCrypto OperationError with an
/// empty message, matching Chrome. Plain fn: runs on the blocking pool via
/// `op_subtle_async` (#69).
#[allow(clippy::too_many_arguments)]
pub(crate) fn rsa_oaep(
    encrypt: bool,
    hash: &str,
    label: &[u8],
    n: &[u8],
    e: &[u8],
    d: &[u8],
    p: &[u8],
    q: &[u8],
    data: &[u8],
) -> Result<Vec<u8>, diting_runtime::JsErrorBox> {
    let md = crypto_boring::evp_md(hash).ok_or_else(|| crypto_err("unsupported RSA-OAEP hash"))?;
    let key = if encrypt {
        rsa_public(&bounded_uint(n)?, &bounded_uint(e)?)?
    } else {
        private_from_components(
            &bounded_uint(n)?,
            &bounded_uint(e)?,
            &bounded_uint(d)?,
            &bounded_uint(p)?,
            &bounded_uint(q)?,
        )?
    };
    let pkey = EvpPkey::from_rsa_key(&key).ok_or_else(|| crypto_err(""))?;
    let ctx =
        EvpPkeyCtx::from_ptr(unsafe { btls_sys::EVP_PKEY_CTX_new(pkey.as_ptr(), ptr::null_mut()) })
            .ok_or_else(|| crypto_err(""))?;
    let mut out = vec![0u8; key.size()];
    let mut out_len = out.len();
    // SAFETY: `ctx` is initialized; `OpenSslBuf` transfers label ownership only on success.
    unsafe {
        let init_ok = if encrypt {
            btls_sys::EVP_PKEY_encrypt_init(ctx.as_ptr())
        } else {
            btls_sys::EVP_PKEY_decrypt_init(ctx.as_ptr())
        };
        check_ok(init_ok).ok_or_else(|| crypto_err(""))?;
        check_ok(btls_sys::EVP_PKEY_CTX_set_rsa_padding(
            ctx.as_ptr(),
            btls_sys::RSA_PKCS1_OAEP_PADDING,
        ))
        .ok_or_else(|| crypto_err(""))?;
        check_ok(btls_sys::EVP_PKEY_CTX_set_rsa_oaep_md(ctx.as_ptr(), md))
            .ok_or_else(|| crypto_err(""))?;
        check_ok(btls_sys::EVP_PKEY_CTX_set_rsa_mgf1_md(ctx.as_ptr(), md))
            .ok_or_else(|| crypto_err(""))?;
        if !label.is_empty() {
            let buf = OpenSslBuf::alloc(label.len()).ok_or_else(|| crypto_err(""))?;
            ptr::copy_nonoverlapping(label.as_ptr(), buf.as_ptr(), label.len());
            check_ok(btls_sys::EVP_PKEY_CTX_set0_rsa_oaep_label(
                ctx.as_ptr(),
                buf.as_ptr(),
                label.len(),
            ))
            .ok_or_else(|| crypto_err(""))?;
            let _ = buf.into_raw();
        }
        let run_ok = if encrypt {
            btls_sys::EVP_PKEY_encrypt(
                ctx.as_ptr(),
                out.as_mut_ptr(),
                &mut out_len,
                data.as_ptr(),
                data.len(),
            )
        } else {
            btls_sys::EVP_PKEY_decrypt(
                ctx.as_ptr(),
                out.as_mut_ptr(),
                &mut out_len,
                data.as_ptr(),
                data.len(),
            )
        };
        check_ok(run_ok).ok_or_else(|| crypto_err(""))?;
    }
    out.truncate(out_len);
    Ok(out)
}

fn rsassa_prehash(hash: &str, data: &[u8]) -> Result<Vec<u8>, diting_runtime::JsErrorBox> {
    crypto_boring::digest_std(hash, data).ok_or_else(|| crypto_err("unsupported RSASSA hash"))
}

/// RSASSA-PKCS1-v1_5 sign. Takes the private components; returns the
/// modulus-length signature. Crypto failures surface as an empty-message
/// OperationError, matching Chrome. Plain fn: runs on the blocking pool via
/// `op_subtle_async` (#69).
pub(crate) fn rsa_pkcs1v15_sign(
    hash: &str,
    n: &[u8],
    e: &[u8],
    d: &[u8],
    p: &[u8],
    q: &[u8],
    data: &[u8],
) -> Result<Vec<u8>, diting_runtime::JsErrorBox> {
    let prehash = rsassa_prehash(hash, data)?;
    let nid = crypto_boring::hash_nid(hash).ok_or_else(|| crypto_err("unsupported RSASSA hash"))?;
    let sk = private_from_components(
        &bounded_uint(n)?,
        &bounded_uint(e)?,
        &bounded_uint(d)?,
        &bounded_uint(p)?,
        &bounded_uint(q)?,
    )?;
    let mut out = vec![0u8; sk.size()];
    let mut out_len: c_uint = 0;
    // SAFETY: `out` has capacity `RSA_size(sk)`; `prehash` matches its length.
    check_ok(unsafe {
        btls_sys::RSA_sign(
            nid,
            prehash.as_ptr(),
            prehash.len(),
            out.as_mut_ptr(),
            &mut out_len,
            sk.as_ptr(),
        )
    })
    .ok_or_else(|| crypto_err(""))?;
    out.truncate(out_len as usize);
    Ok(out)
}

/// RSASSA-PKCS1-v1_5 verify. Takes only (n, e). Any failure — corrupt
/// signature, wrong key, wrong length — is `false`, never an error: a bad
/// verify is a normal outcome, not an exception (Chrome pinned).
#[diting_op]
pub(crate) fn op_subtle_rsa_pkcs1v15_verify(
    #[string] hash: &str,
    #[buffer] n: &[u8],
    #[buffer] e: &[u8],
    #[buffer] signature: &[u8],
    #[buffer] data: &[u8],
) -> Result<bool, diting_runtime::JsErrorBox> {
    let prehash = rsassa_prehash(hash, data)?;
    let nid = crypto_boring::hash_nid(hash).ok_or_else(|| crypto_err("unsupported RSASSA hash"))?;
    let pk = rsa_public(&bounded_uint(n)?, &bounded_uint(e)?)?;
    // SAFETY: `pk` is a valid public key; slices match their lengths.
    Ok(check_ok(unsafe {
        btls_sys::RSA_verify(
            nid,
            prehash.as_ptr(),
            prehash.len(),
            signature.as_ptr(),
            signature.len(),
            pk.as_ptr(),
        )
    })
    .is_some())
}

/// RSA-PSS sign (#69 family: runs on the blocking pool via `op_subtle_async`).
/// `salt_len` is RsaPssParams.saltLength, already EnforceRange-converted; a
/// salt the modulus cannot hold (`emLen - hLen - 2`) fails cleanly, surfaced
/// as Chrome's empty-message OperationError.
#[allow(clippy::too_many_arguments)]
pub(crate) fn rsa_pss_sign(
    hash: &str,
    n: &[u8],
    e: &[u8],
    d: &[u8],
    p: &[u8],
    q: &[u8],
    data: &[u8],
    salt_len: u32,
) -> Result<Vec<u8>, diting_runtime::JsErrorBox> {
    let prehash = crypto_boring::digest_std(hash, data)
        .ok_or_else(|| crypto_err("unsupported RSA-PSS hash"))?;
    let md = crypto_boring::evp_md(hash).ok_or_else(|| crypto_err("unsupported RSA-PSS hash"))?;
    let salt = salt_len as usize;
    if salt > MAX_RSA_INT_SIG_BYTES {
        return Err(crypto_err(""));
    }
    let salt_i = c_int::try_from(salt).map_err(|_| crypto_err(""))?;
    let sk = private_from_components(
        &bounded_uint(n)?,
        &bounded_uint(e)?,
        &bounded_uint(d)?,
        &bounded_uint(p)?,
        &bounded_uint(q)?,
    )?;
    let mut out = vec![0u8; sk.size()];
    let mut out_len: usize = 0;
    // SAFETY: `out` has exact length `RSA_size(sk)`; `salt_i >= 0` selects exact salt length.
    check_ok(unsafe {
        btls_sys::RSA_sign_pss_mgf1(
            sk.as_ptr(),
            &mut out_len,
            out.as_mut_ptr(),
            out.len(),
            prehash.as_ptr(),
            prehash.len(),
            md,
            md,
            salt_i,
        )
    })
    .ok_or_else(|| crypto_err(""))?;
    out.truncate(out_len);
    Ok(out)
}

/// RSA-PSS verify with an exact salt length. Every mismatch — wrong salt
/// length, a salt the modulus cannot hold, short or tampered signature — is
/// `false`, never an error (Chrome 157).
#[diting_op]
pub(crate) fn op_subtle_rsa_pss_verify(
    #[string] hash: &str,
    #[buffer] n: &[u8],
    #[buffer] e: &[u8],
    #[buffer] signature: &[u8],
    #[buffer] data: &[u8],
    salt_len: u32,
) -> Result<bool, diting_runtime::JsErrorBox> {
    rsa_pss_verify(hash, n, e, signature, data, salt_len)
}

fn rsa_pss_verify(
    hash: &str,
    n: &[u8],
    e: &[u8],
    signature: &[u8],
    data: &[u8],
    salt_len: u32,
) -> Result<bool, diting_runtime::JsErrorBox> {
    let prehash = crypto_boring::digest_std(hash, data)
        .ok_or_else(|| crypto_err("unsupported RSA-PSS hash"))?;
    let md = crypto_boring::evp_md(hash).ok_or_else(|| crypto_err("unsupported RSA-PSS hash"))?;
    let salt = salt_len as usize;
    if salt > MAX_RSA_INT_SIG_BYTES {
        return Ok(false);
    }
    let Ok(salt_i) = c_int::try_from(salt) else {
        return Ok(false);
    };
    let pk = rsa_public(&bounded_uint(n)?, &bounded_uint(e)?)?;
    // SAFETY: `pk` is a valid public key; `salt_i >= 0` verifies exact salt length.
    Ok(check_ok(unsafe {
        btls_sys::RSA_verify_pss_mgf1(
            pk.as_ptr(),
            prehash.as_ptr(),
            prehash.len(),
            md,
            md,
            salt_i,
            signature.as_ptr(),
            signature.len(),
        )
    })
    .is_some())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rsa_generate_rejects_even_or_tiny_public_exponent_immediately() {
        assert!(rsa_generate_flat(512, 0).is_err());
        assert!(rsa_generate_flat(512, 1).is_err());
        assert!(rsa_generate_flat(512, 2).is_err());
        assert!(rsa_generate_flat(512, 4).is_err());
    }

    #[test]
    fn rsa_bounded_uint_and_der_reject_oversized_inputs() {
        // Leading-zero bomb (>64 KiB raw buffer) must be rejected before allocation.
        let huge_zeros = vec![0u8; MAX_RSA_INT_RAW_BYTES + 1];
        assert!(bounded_uint(&huge_zeros).is_err());

        // Significant bytes exceeding RSA_MAX_BITS/8 must be rejected.
        let mut too_wide = vec![0x01u8; MAX_RSA_INT_SIG_BYTES + 1];
        assert!(bounded_uint(&too_wide).is_err());
        too_wide.pop();
        assert!(bounded_uint(&too_wide).is_ok());

        // Oversized SPKI / PKCS#8 DER buffers must fail fast.
        let huge_der = vec![0x30u8; MAX_RSA_DER_BYTES + 1];
        assert!(rsa_import_spki(&huge_der).is_err());
        assert!(rsa_import_pkcs8(&huge_der).is_err());

        // Excessive RSA-PSS salt_len must fail cleanly on sign and return false on verify.
        let dummy = vec![0x01u8; 64];
        assert!(
            rsa_pss_sign(
                "SHA-256",
                &dummy,
                &[0x01, 0x00, 0x01],
                &dummy,
                &dummy,
                &dummy,
                b"hi",
                (MAX_RSA_INT_SIG_BYTES as u32) + 1
            )
            .is_err()
        );
        assert!(
            !rsa_pss_verify(
                "SHA-256",
                &dummy,
                &[0x01, 0x00, 0x01],
                &dummy,
                b"hi",
                (MAX_RSA_INT_SIG_BYTES as u32) + 1
            )
            .unwrap()
        );
    }

    #[test]
    fn round64_pbkdf2_combined_hmac_cap_and_rsa_gen_cap() {
        assert!(
            rsa_generate_flat(8192, 65537).is_err(),
            "RSA keygen > 4096 bits must be rejected"
        );
        // 10_000_000 iterations * ceil(1024 / 20) = 5.2e8 HMAC ops > 10_000_000 cap.
        assert!(
            super::super::crypto_secret::pbkdf2_derive("SHA-1", b"pw", b"salt", 10_000_000, 1024)
                .is_err(),
            "PBKDF2 combined iterations*blocks bomb must be rejected"
        );
        assert!(
            super::super::crypto_secret::pbkdf2_derive("SHA-256", b"pw", b"salt", 1000, 32).is_ok()
        );
    }
}
