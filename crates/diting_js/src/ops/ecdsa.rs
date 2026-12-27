// ---------------------------------------------------------------------------
// WebCrypto ECDSA (P-256 / P-384 / P-521) and ECDH, backed by BoringSSL
// (`crypto_boring`). The key material travels between the JS shim and these
// ops as a flat payload of four u16-BE length-prefixed sections in this order:
// [pkcs8 DER (private), SEC1 uncompressed point (public), scalar bytes
// (private), SPKI DER (public)]. Absent sections carry length 0. Signatures
// use the WebCrypto P1363 raw form (r||s, no DER wrapper) — that is what
// browsers emit and accept.
// ---------------------------------------------------------------------------

use diting_ops::diting_op;

use super::crypto_boring::{self, EcCurve, EcKey, EvpPkey};
use super::crypto_secret::crypto_err;

pub(crate) fn ecdsa_flat(parts: [&[u8]; 4]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + parts.iter().map(|p| p.len()).sum::<usize>());
    for p in parts {
        out.extend_from_slice(&(p.len() as u16).to_be_bytes());
        out.extend_from_slice(p);
    }
    out
}

pub(crate) fn ecdsa_digest(hash: &str, data: &[u8]) -> Result<Vec<u8>, diting_runtime::JsErrorBox> {
    crypto_boring::digest_std(hash, data).ok_or_else(|| crypto_err("unsupported ECDSA hash"))
}

fn parse_curve(curve: &str) -> Result<EcCurve, diting_runtime::JsErrorBox> {
    EcCurve::from_name(curve).ok_or_else(|| crypto_err(format!("unsupported named curve {curve}")))
}

fn ec_private_flat(key: &EcKey, curve: EcCurve) -> Result<Vec<u8>, diting_runtime::JsErrorBox> {
    let pkcs8 = crypto_boring::ec_key_marshal_pkcs8(key)
        .ok_or_else(|| crypto_err("EC PKCS#8 encode failed"))?;
    let sec1 = crypto_boring::ec_key_uncompressed_sec1(key, curve)
        .ok_or_else(|| crypto_err("EC SEC1 encode failed"))?;
    let scalar = crypto_boring::ec_key_scalar_padded(key, curve)
        .ok_or_else(|| crypto_err("EC scalar encode failed"))?;
    let spki = crypto_boring::ec_key_marshal_spki(key)
        .ok_or_else(|| crypto_err("EC SPKI encode failed"))?;
    Ok(ecdsa_flat([&pkcs8[..], &sec1[..], &scalar[..], &spki[..]]))
}

fn ec_public_flat(key: &EcKey, curve: EcCurve) -> Result<Vec<u8>, diting_runtime::JsErrorBox> {
    let sec1 = crypto_boring::ec_key_uncompressed_sec1(key, curve)
        .ok_or_else(|| crypto_err("EC SEC1 encode failed"))?;
    let spki = crypto_boring::ec_key_marshal_spki(key)
        .ok_or_else(|| crypto_err("EC SPKI encode failed"))?;
    Ok(ecdsa_flat([
        &[] as &[u8],
        &sec1[..],
        &[] as &[u8],
        &spki[..],
    ]))
}

/// Generate an ECDSA keypair. Returns the flat key payload (all four sections
/// populated — the public and private CryptoKey views in the JS shim share it).
#[diting_op]
#[buffer]
pub(crate) fn op_subtle_ecdsa_generate(
    #[string] curve: &str,
) -> Result<Vec<u8>, diting_runtime::JsErrorBox> {
    let want = parse_curve(curve)?;
    let key = crypto_boring::ec_key_generate(want)
        .ok_or_else(|| crypto_err("EC key generation failed"))?;
    ec_private_flat(&key, want)
}

// Import refusals, one sentinel per Chrome 157 face (probed; the JS side maps
// them): EC_INVALID = empty DataError (malformed DER, wrong/absent curve
// params, a point off the curve, a bad pkcs8 scalar, an embedded public key
// that is not the private key's); EC_CURVE_MISMATCH = a valid key of another
// known curve; EC_SCALAR_INVALID = empty OperationError (a jwk "d" of zero or
// >= n); EC_PAIR_MISMATCH = a jwk whose d does not produce its x/y.
pub(crate) const EC_INVALID: &str = "EC key data invalid";
pub(crate) const EC_CURVE_MISMATCH: &str = "EC curve mismatch";
pub(crate) const EC_SCALAR_INVALID: &str = "EC scalar invalid";
pub(crate) const EC_PAIR_MISMATCH: &str = "EC pair mismatch";

/// Import a private key from either PKCS#8 DER (`is_scalar` false) or a jwk
/// "d" (`is_scalar` true, already length-checked). For a jwk, `expect_sec1` is
/// the uncompressed point its x/y spell (already validated on the curve); the
/// key's own public point must equal it. Returns the full flat payload.
const MAX_EC_KEY_BYTES: usize = 16 * 1024;

#[diting_op]
#[buffer]
pub(crate) fn op_subtle_ecdsa_import_private(
    #[string] curve: &str,
    is_scalar: bool,
    #[buffer] material: &[u8],
    #[buffer] expect_sec1: &[u8],
) -> Result<Vec<u8>, diting_runtime::JsErrorBox> {
    if material.len() > MAX_EC_KEY_BYTES || expect_sec1.len() > MAX_EC_KEY_BYTES {
        return Err(crypto_err(EC_INVALID));
    }
    let want = parse_curve(curve)?;
    if is_scalar {
        let key = crypto_boring::ec_key_from_scalar(want, material)
            .ok_or_else(|| crypto_err(EC_SCALAR_INVALID))?;
        if !expect_sec1.is_empty() {
            let derived = crypto_boring::ec_key_uncompressed_sec1(&key, want)
                .ok_or_else(|| crypto_err(EC_INVALID))?;
            if derived != expect_sec1 {
                return Err(crypto_err(EC_PAIR_MISMATCH));
            }
        }
        return ec_private_flat(&key, want);
    }
    // PKCS#8 via BoringSSL `EVP_parse_private_key`: validates id-ecPublicKey,
    // curve parameters, optional matching inner curve, arbitrary-length scalar
    // in [1, n-1], optional embedded public key matching scalar*G, and no
    // trailing bytes.
    let pkey = EvpPkey::parse_pkcs8(material).ok_or_else(|| crypto_err(EC_INVALID))?;
    if pkey.id() != btls_sys::EVP_PKEY_EC {
        return Err(crypto_err(EC_INVALID));
    }
    let key = pkey.get1_ec_key().ok_or_else(|| crypto_err(EC_INVALID))?;
    let found = EcCurve::from_nid(key.curve_nid()).ok_or_else(|| crypto_err(EC_INVALID))?;
    if found != want {
        return Err(crypto_err(EC_CURVE_MISMATCH));
    }
    ec_private_flat(&key, want)
}

/// Import a public ECDSA key from either SPKI DER or a raw SEC1 point
/// (compressed or uncompressed). Returns the flat payload with only the public
/// sections set.
#[diting_op]
#[buffer]
pub(crate) fn op_subtle_ecdsa_import_public(
    #[string] curve: &str,
    #[buffer] material: &[u8],
) -> Result<Vec<u8>, diting_runtime::JsErrorBox> {
    if material.len() > MAX_EC_KEY_BYTES {
        return Err(crypto_err(EC_INVALID));
    }
    let want = parse_curve(curve)?;
    if material.first() == Some(&0x30) {
        let pkey = EvpPkey::parse_spki(material).ok_or_else(|| crypto_err(EC_INVALID))?;
        if pkey.id() != btls_sys::EVP_PKEY_EC {
            return Err(crypto_err(EC_INVALID));
        }
        let key = pkey.get1_ec_key().ok_or_else(|| crypto_err(EC_INVALID))?;
        let found = EcCurve::from_nid(key.curve_nid()).ok_or_else(|| crypto_err(EC_INVALID))?;
        if found != want {
            return Err(crypto_err(EC_CURVE_MISMATCH));
        }
        return ec_public_flat(&key, want);
    }
    let key = crypto_boring::ec_key_from_sec1_public(want, material)
        .ok_or_else(|| crypto_err(EC_INVALID))?;
    ec_public_flat(&key, want)
}

/// ECDSA sign. `pkcs8` is the private key's PKCS#8 DER; output is the P1363
/// raw signature (64 bytes for P-256, 96 for P-384, 132 for P-521).
#[diting_op]
#[buffer]
pub(crate) fn op_subtle_ecdsa_sign(
    #[string] curve: &str,
    #[string] hash: &str,
    #[buffer] pkcs8: &[u8],
    #[buffer] data: &[u8],
) -> Result<Vec<u8>, diting_runtime::JsErrorBox> {
    let prehash = ecdsa_digest(hash, data)?;
    let want = parse_curve(curve)?;
    let pkey = EvpPkey::parse_pkcs8(pkcs8).ok_or_else(|| crypto_err("invalid EC private key"))?;
    if pkey.id() != btls_sys::EVP_PKEY_EC {
        return Err(crypto_err("invalid EC private key"));
    }
    let key = pkey
        .get1_ec_key()
        .ok_or_else(|| crypto_err("invalid EC private key"))?;
    if EcCurve::from_nid(key.curve_nid()) != Some(want) {
        return Err(crypto_err(EC_CURVE_MISMATCH));
    }
    crypto_boring::ecdsa_sign_p1363(&key, &prehash).ok_or_else(|| crypto_err("ECDSA sign failed"))
}

/// ECDSA verify. `sec1` is the public key's uncompressed SEC1 point,
/// `signature` a P1363 raw signature. Malformed keys or signatures return
/// `false` (the WebCrypto behavior), not an error.
#[diting_op]
pub(crate) fn op_subtle_ecdsa_verify(
    #[string] curve: &str,
    #[string] hash: &str,
    #[buffer] sec1: &[u8],
    #[buffer] signature: &[u8],
    #[buffer] data: &[u8],
) -> Result<bool, diting_runtime::JsErrorBox> {
    let prehash = ecdsa_digest(hash, data)?;
    let want = parse_curve(curve)?;
    let Some(key) = crypto_boring::ec_key_from_sec1_public(want, sec1) else {
        return Ok(false);
    };
    Ok(crypto_boring::ecdsa_verify_p1363(&key, &prehash, signature))
}

/// ECDH shared secret (raw x-coordinate, 32/48/66 bytes). `scalar` is the
/// private key's raw big-endian scalar, `peer_sec1` the peer public key's
/// uncompressed SEC1 point — the two halves the JS shim already carries in
/// every EC key's material.
#[diting_op]
#[buffer]
pub(crate) fn op_subtle_ecdh_derive_bits(
    #[string] curve: &str,
    #[buffer] scalar: &[u8],
    #[buffer] peer_sec1: &[u8],
) -> Result<Vec<u8>, diting_runtime::JsErrorBox> {
    let want = parse_curve(curve)?;
    crypto_boring::ecdh_derive_raw(want, scalar, peer_sec1)
        .ok_or_else(|| crypto_err("ECDH derivation failed"))
}
