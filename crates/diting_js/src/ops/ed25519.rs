// WebCrypto Ed25519 (RFC 8032). Keys are the raw 32-byte seed / public key;
// the JS shim does the PKCS#8 / SPKI / JWK wrapping and draws seeds from
// `op_random_bytes`.

use curve25519_dalek::montgomery::MontgomeryPoint;
use diting_ops::diting_op;
use ed25519_dalek::{Signer, SigningKey, VerifyingKey};

use super::crypto_secret::crypto_err;

fn seed_of(seed: &[u8]) -> Result<SigningKey, diting_runtime::JsErrorBox> {
    let seed: [u8; 32] = seed
        .try_into()
        .map_err(|_| crypto_err("Ed25519 seed must be 32 bytes"))?;
    Ok(SigningKey::from_bytes(&seed))
}

/// Public key (32 bytes) of a 32-byte seed.
#[diting_op]
#[buffer]
pub(crate) fn op_subtle_ed25519_public(
    #[buffer] seed: &[u8],
) -> Result<Vec<u8>, diting_runtime::JsErrorBox> {
    Ok(seed_of(seed)?.verifying_key().to_bytes().to_vec())
}

/// Whether `public` is a valid curve point encoding (raw/SPKI/JWK import).
#[diting_op]
pub(crate) fn op_subtle_ed25519_check(
    #[buffer] public: &[u8],
) -> Result<bool, diting_runtime::JsErrorBox> {
    Ok(<[u8; 32]>::try_from(public)
        .ok()
        .is_some_and(|b| VerifyingKey::from_bytes(&b).is_ok()))
}

/// 64-byte signature of `data` under the seed.
#[diting_op]
#[buffer]
pub(crate) fn op_subtle_ed25519_sign(
    #[buffer] seed: &[u8],
    #[buffer] data: &[u8],
) -> Result<Vec<u8>, diting_runtime::JsErrorBox> {
    Ok(seed_of(seed)?.sign(data).to_bytes().to_vec())
}

/// Verify strictly (rejecting small-order public keys and R points per WebCrypto
/// CFRG / BoringSSL); malformed keys or signatures return `false`.
pub fn verify_ed25519(public: &[u8], signature: &[u8], data: &[u8]) -> bool {
    let Ok(pk) = <[u8; 32]>::try_from(public) else {
        return false;
    };
    let Ok(vk) = VerifyingKey::from_bytes(&pk) else {
        return false;
    };
    let Ok(sig) = ed25519_dalek::Signature::from_slice(signature) else {
        return false;
    };
    vk.verify_strict(data, &sig).is_ok()
}

/// Verify strictly (rejecting small-order public keys and R points per WebCrypto
/// CFRG / BoringSSL); malformed keys or signatures return `false`, not errors.
#[diting_op]
pub(crate) fn op_subtle_ed25519_verify(
    #[buffer] public: &[u8],
    #[buffer] signature: &[u8],
    #[buffer] data: &[u8],
) -> Result<bool, diting_runtime::JsErrorBox> {
    Ok(verify_ed25519(public, signature, data))
}

/// X25519 public key (32 bytes) derived from a 32-byte private key (RFC 7748).
#[diting_op]
#[buffer]
pub(crate) fn op_subtle_x25519_public(
    #[buffer] secret: &[u8],
) -> Result<Vec<u8>, diting_runtime::JsErrorBox> {
    let sk: [u8; 32] = secret
        .try_into()
        .map_err(|_| crypto_err("X25519 secret must be 32 bytes"))?;
    Ok(MontgomeryPoint::mul_base_clamped(sk).to_bytes().to_vec())
}

/// X25519 shared secret (32 bytes) per RFC 7748 §6.1 / WebCrypto §27.5;
/// rejects all-zero output (small-order peer public points) with an error.
#[diting_op]
#[buffer]
pub(crate) fn op_subtle_x25519_derive(
    #[buffer] secret: &[u8],
    #[buffer] peer_public: &[u8],
) -> Result<Vec<u8>, diting_runtime::JsErrorBox> {
    let sk: [u8; 32] = secret
        .try_into()
        .map_err(|_| crypto_err("X25519 secret must be 32 bytes"))?;
    let pk: [u8; 32] = peer_public
        .try_into()
        .map_err(|_| crypto_err("X25519 public key must be 32 bytes"))?;
    let shared = MontgomeryPoint(pk).mul_clamped(sk).to_bytes();
    if shared.iter().all(|&b| b == 0) {
        return Err(crypto_err("The X25519 shared secret is all zeros"));
    }
    Ok(shared.to_vec())
}
