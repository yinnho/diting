// WebCrypto Ed25519 (RFC 8032) & X25519 (RFC 7748), backed by BoringSSL
// (`crypto_boring`). Keys are the raw 32-byte seed / public key; the JS shim
// does the PKCS#8 / SPKI / JWK wrapping and draws seeds from `op_random_bytes`.

use diting_ops::diting_op;

use super::crypto_boring::{self, BigNum, BnCtx, check_ok, cleanse_bytes, clear_err, ensure_init};
use super::crypto_secret::crypto_err;

/// All 7 possible 255-bit little-endian y-coordinates (5 canonical + 2 non-canonical)
/// for the 8 torsion points of Curve25519 (orders 1, 2, 4, 8).
const ED25519_SMALL_ORDER_YS: [[u64; 4]; 7] = [
    [0, 0, 0, 0], // 0 (order 4)
    [1, 0, 0, 0], // 1 (order 1)
    [
        0xb027b2c28f95e826,
        0xf098eff289f4c345,
        0x3933c6d305acdfd5,
        0x05fc536d880238b1,
    ], // y8
    [
        0x4fd84d3d706a17c7,
        0x0f67100d760b3cba,
        0xc6cc392cfa53202a,
        0x7a03ac9277fdc74e,
    ], // p-y8
    [
        0xffff_ffff_ffff_ffec,
        u64::MAX,
        u64::MAX,
        0x7fff_ffff_ffff_ffff,
    ], // p-1 (order 2)
    [
        0xffff_ffff_ffff_ffed,
        u64::MAX,
        u64::MAX,
        0x7fff_ffff_ffff_ffff,
    ], // p (order 4)
    [
        0xffff_ffff_ffff_ffee,
        u64::MAX,
        u64::MAX,
        0x7fff_ffff_ffff_ffff,
    ], // p+1 (order 1)
];

fn is_small_order_ed25519(point: &[u8; 32]) -> bool {
    let mut y = *point;
    y[31] &= 0x7f;
    let limbs = [
        u64::from_le_bytes(y[0..8].try_into().unwrap()),
        u64::from_le_bytes(y[8..16].try_into().unwrap()),
        u64::from_le_bytes(y[16..24].try_into().unwrap()),
        u64::from_le_bytes(y[24..32].try_into().unwrap()),
    ];
    ED25519_SMALL_ORDER_YS.contains(&limbs)
}

fn le_u64x4_to_bn(w: [u64; 4]) -> Option<BigNum> {
    let mut b = [0u8; 32];
    for (i, limb) in w.into_iter().enumerate() {
        b[i * 8..(i + 1) * 8].copy_from_slice(&limb.to_le_bytes());
    }
    BigNum::from_le_bytes(&b)
}

/// Check whether `public` decompresses to a point on Ed25519 (matching BoringSSL's
/// `x25519_ge_frombytes_vartime`).
fn ed25519_check_public(public: &[u8]) -> bool {
    let Ok(mut y_bytes) = <[u8; 32]>::try_from(public) else {
        return false;
    };
    y_bytes[31] &= 0x7f;
    // p = 2^255 - 19, d = -121665/121666 mod p, exp = (p - 5) / 8 = 2^252 - 3
    let (Some(ctx), Some(p), Some(d), Some(exp), Some(one), Some(y)) = (
        BnCtx::new(),
        le_u64x4_to_bn([
            0xffff_ffff_ffff_ffed,
            u64::MAX,
            u64::MAX,
            0x7fff_ffff_ffff_ffff,
        ]),
        le_u64x4_to_bn([
            0x75eb4dca135978a3,
            0x00700a4d4141d8ab,
            0x8cc740797779e898,
            0x52036cee2b6ffe73,
        ]),
        le_u64x4_to_bn([
            0xffff_ffff_ffff_fffd,
            u64::MAX,
            u64::MAX,
            0x0fff_ffff_ffff_ffff,
        ]),
        BigNum::from_u64(1),
        BigNum::from_le_bytes(&y_bytes),
    ) else {
        return false;
    };
    let (Some(y2), Some(u), Some(v), Some(uv), Some(x), Some(vxx), Some(chk)) = (
        BigNum::new(),
        BigNum::new(),
        BigNum::new(),
        BigNum::new(),
        BigNum::new(),
        BigNum::new(),
        BigNum::new(),
    ) else {
        return false;
    };
    // SAFETY: all `BigNum` and `BnCtx` pointers are valid and owned above.
    unsafe {
        let (p_c, c) = (p.as_const(), ctx.as_ptr());
        let ok = btls_sys::BN_mod_sqr(y2.as_ptr(), y.as_const(), p_c, c) == 1
            && btls_sys::BN_mod_sub(u.as_ptr(), y2.as_const(), one.as_const(), p_c, c) == 1
            && btls_sys::BN_mod_mul(v.as_ptr(), d.as_const(), y2.as_const(), p_c, c) == 1
            && btls_sys::BN_mod_add(v.as_ptr(), v.as_const(), one.as_const(), p_c, c) == 1
            && btls_sys::BN_mod_mul(uv.as_ptr(), u.as_const(), v.as_const(), p_c, c) == 1
            && btls_sys::BN_mod_exp(x.as_ptr(), uv.as_const(), exp.as_const(), p_c, c) == 1
            && btls_sys::BN_mod_mul(x.as_ptr(), x.as_const(), u.as_const(), p_c, c) == 1
            && btls_sys::BN_mod_sqr(vxx.as_ptr(), x.as_const(), p_c, c) == 1
            && btls_sys::BN_mod_mul(vxx.as_ptr(), vxx.as_const(), v.as_const(), p_c, c) == 1
            && btls_sys::BN_mod_sub(chk.as_ptr(), vxx.as_const(), u.as_const(), p_c, c) == 1;
        if !ok {
            clear_err();
            return false;
        }
        if chk.is_zero() {
            return true;
        }
        if btls_sys::BN_mod_add(chk.as_ptr(), vxx.as_const(), u.as_const(), p_c, c) != 1 {
            clear_err();
            return false;
        }
        chk.is_zero()
    }
}

fn seed_bytes(seed: &[u8]) -> Result<[u8; 32], diting_runtime::JsErrorBox> {
    seed.try_into()
        .map_err(|_| crypto_err("Ed25519 seed must be 32 bytes"))
}

/// Public key (32 bytes) of a 32-byte seed.
#[diting_op]
#[buffer]
pub(crate) fn op_subtle_ed25519_public(
    #[buffer] seed: &[u8],
) -> Result<Vec<u8>, diting_runtime::JsErrorBox> {
    let mut seed = seed_bytes(seed)?;
    ensure_init();
    let (mut pub_key, mut priv_key) = ([0u8; 32], [0u8; 64]);
    // SAFETY: exact fixed-size buffers required by BoringSSL.
    unsafe {
        btls_sys::ED25519_keypair_from_seed(
            pub_key.as_mut_ptr(),
            priv_key.as_mut_ptr(),
            seed.as_ptr(),
        );
    }
    cleanse_bytes(&mut priv_key);
    cleanse_bytes(&mut seed);
    Ok(pub_key.to_vec())
}

/// Whether `public` is a valid curve point encoding (raw/SPKI/JWK import).
#[diting_op]
pub(crate) fn op_subtle_ed25519_check(
    #[buffer] public: &[u8],
) -> Result<bool, diting_runtime::JsErrorBox> {
    Ok(ed25519_check_public(public))
}

/// 64-byte signature of `data` under the seed.
#[diting_op]
#[buffer]
pub(crate) fn op_subtle_ed25519_sign(
    #[buffer] seed: &[u8],
    #[buffer] data: &[u8],
) -> Result<Vec<u8>, diting_runtime::JsErrorBox> {
    let mut seed = seed_bytes(seed)?;
    ensure_init();
    let (mut pub_key, mut priv_key, mut sig) = ([0u8; 32], [0u8; 64], [0u8; 64]);
    // SAFETY: fixed-size buffers match BoringSSL's `ED25519_*` contract.
    let ok = unsafe {
        btls_sys::ED25519_keypair_from_seed(
            pub_key.as_mut_ptr(),
            priv_key.as_mut_ptr(),
            seed.as_ptr(),
        );
        btls_sys::ED25519_sign(
            sig.as_mut_ptr(),
            data.as_ptr(),
            data.len(),
            priv_key.as_ptr(),
        )
    };
    cleanse_bytes(&mut priv_key);
    cleanse_bytes(&mut seed);
    check_ok(ok).ok_or_else(|| crypto_err("Ed25519 sign failed"))?;
    Ok(sig.to_vec())
}

/// Verify strictly (rejecting small-order public keys and R points per WebCrypto
/// CFRG / BoringSSL); malformed keys or signatures return `false`.
pub fn verify_ed25519(public: &[u8], signature: &[u8], data: &[u8]) -> bool {
    let Ok(pk) = <[u8; 32]>::try_from(public) else {
        return false;
    };
    if signature.len() != 64 {
        return false;
    }
    let sig_r: [u8; 32] = signature[..32].try_into().unwrap();
    if is_small_order_ed25519(&pk) || is_small_order_ed25519(&sig_r) {
        return false;
    }
    ensure_init();
    // SAFETY: `pk` is 32 bytes, `signature` is 64 bytes, `data` matches its length.
    unsafe {
        btls_sys::ED25519_verify(data.as_ptr(), data.len(), signature.as_ptr(), pk.as_ptr()) == 1
    }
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
    let mut sk: [u8; 32] = secret
        .try_into()
        .map_err(|_| crypto_err("X25519 secret must be 32 bytes"))?;
    let pk = crypto_boring::x25519_public(&sk).to_vec();
    cleanse_bytes(&mut sk);
    Ok(pk)
}

/// X25519 shared secret (32 bytes) per RFC 7748 §6.1 / WebCrypto §27.5;
/// rejects all-zero output (small-order peer public points) with an error.
#[diting_op]
#[buffer]
pub(crate) fn op_subtle_x25519_derive(
    #[buffer] secret: &[u8],
    #[buffer] peer_public: &[u8],
) -> Result<Vec<u8>, diting_runtime::JsErrorBox> {
    let mut sk: [u8; 32] = secret
        .try_into()
        .map_err(|_| crypto_err("X25519 secret must be 32 bytes"))?;
    let pk: [u8; 32] = peer_public
        .try_into()
        .map_err(|_| crypto_err("X25519 public key must be 32 bytes"))?;
    let derived = crypto_boring::x25519_derive(&sk, &pk);
    cleanse_bytes(&mut sk);
    derived
        .map(|s| s.to_vec())
        .ok_or_else(|| crypto_err("The X25519 shared secret is all zeros"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ed25519_small_order_rejection_and_point_check() {
        let mut sig = [0u8; 64];
        for limbs in ED25519_SMALL_ORDER_YS {
            let mut y = [0u8; 32];
            for (i, limb) in limbs.into_iter().enumerate() {
                y[i * 8..(i + 1) * 8].copy_from_slice(&limb.to_le_bytes());
            }
            sig[..32].copy_from_slice(&y);
            assert!(!verify_ed25519(&y, &sig, b""));
            assert!(!verify_ed25519(&y, &sig, b"msg"));
        }
        let valid_pk = [
            0xd7, 0x5a, 0x98, 0x01, 0x82, 0xb1, 0x0a, 0xb7, 0xd5, 0x4b, 0xfe, 0xd3, 0xc9, 0x64,
            0x07, 0x3a, 0x0e, 0xe1, 0x72, 0xf3, 0xda, 0xa6, 0x23, 0x25, 0xaf, 0x02, 0x1a, 0x68,
            0xf7, 0x07, 0x51, 0x1a,
        ];
        assert!(ed25519_check_public(&valid_pk));
        let mut non_curve = [0u8; 32];
        non_curve[0] = 2;
        assert!(!ed25519_check_public(&non_curve));
        assert!(!ed25519_check_public(&[0u8; 31]));
    }
}
