// ---------------------------------------------------------------------------
// WebCrypto RSA-OAEP (crypto.subtle). Key material travels between the JS
// shim and these ops as a flat payload of ten u16-BE length-prefixed
// sections in this order: [pkcs8 DER (private), SPKI DER (public), n, e, d,
// p, q, dp, dq, qi]. Private-only sections carry length 0 on public keys
// and vice versa (spki/n/e always present). The JS shim owns CryptoKey
// objects; these ops are stateless byte-in/byte-out like the ECDSA ones.
//
// Chrome 155 supports exactly RSA-OAEP over SHA-1/256/384/512 on this face
// (RSA-PSS/RSASSA sign is not absorbed yet) and restricts generateKey to
// publicExponent 3 or 65537 — that policy lives in the JS shim; the ops
// accept what they are given.
//
// rsa 0.10-rc swapped num-bigint for crypto-bigint's BoxedUint; integers
// cross the op boundary as minimal big-endian bytes both ways
// (from_be_slice_vartime / to_be_bytes_trimmed_vartime).
// ---------------------------------------------------------------------------

use diting_ops::diting_op;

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

fn rsa_key_flat(sk: &rsa::RsaPrivateKey) -> Result<Vec<u8>, diting_runtime::JsErrorBox> {
    use rsa::pkcs8::{EncodePrivateKey, EncodePublicKey};
    use rsa::traits::{PrivateKeyParts, PublicKeyParts};
    let pkcs8 = sk.to_pkcs8_der().map_err(crypto_err)?.as_bytes().to_vec();
    let spki = sk
        .to_public_key()
        .to_public_key_der()
        .map_err(crypto_err)?
        .as_bytes()
        .to_vec();
    let primes = sk.primes();
    if primes.len() != 2 {
        return Err(crypto_err("only two-prime RSA keys are supported"));
    }
    // CRT params come from rc's own precompute (dp/dq as uints, qi as a
    // Montgomery form over p — retrieve() lifts it back to plain uint).
    let (dp, dq, qi) = match (sk.dp(), sk.dq(), sk.qinv()) {
        (Some(dp), Some(dq), Some(qi)) => (
            dp.to_be_bytes_trimmed_vartime(),
            dq.to_be_bytes_trimmed_vartime(),
            qi.retrieve().to_be_bytes_trimmed_vartime(),
        ),
        _ => return Err(crypto_err("only two-prime RSA keys are supported")),
    };
    let n = sk.n_bytes();
    let e = sk.e_bytes();
    let d = sk.d().to_be_bytes_trimmed_vartime();
    let pb = primes[0].to_be_bytes_trimmed_vartime();
    let qb = primes[1].to_be_bytes_trimmed_vartime();
    Ok(rsa_flat([
        &pkcs8[..],
        &spki[..],
        &n[..],
        &e[..],
        &d[..],
        &pb[..],
        &qb[..],
        &dp[..],
        &dq[..],
        &qi[..],
    ]))
}

fn public_flat(pk: &rsa::RsaPublicKey) -> Result<Vec<u8>, diting_runtime::JsErrorBox> {
    use rsa::pkcs8::EncodePublicKey;
    use rsa::traits::PublicKeyParts;
    let spki = pk
        .to_public_key_der()
        .map_err(crypto_err)?
        .as_bytes()
        .to_vec();
    let n = pk.n_bytes();
    let e = pk.e_bytes();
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

/// Chrome 157 (BoringSSL) imports and generates RSA keys from 512 bits up;
/// rsa's own default floor is 1024, which refused every 512-1023 key Chrome
/// takes. Size failures carry [`RSA_TOO_SMALL`] so the JS side can give each
/// format Chrome's own face (an empty DataError, or OperationError for a jwk
/// public key).
pub(crate) const RSA_MIN_BITS: usize = 512;
pub(crate) const RSA_MAX_BITS: usize = 16_384;
/// Bound pure-Rust RSA prime generation to 4096 bits so untrusted JS cannot
/// pin blocking-pool threads for minutes searching 8192/16384-bit primes.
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

/// Construct a `BoxedUint` from big-endian bytes only after verifying both
/// the raw slice and the zero-trimmed integer fit within `RSA_MAX_BITS`,
/// preventing multi-MB BigUint allocations from page-controlled JWK/DER inputs.
fn bounded_uint(raw: &[u8]) -> Result<rsa::BoxedUint, diting_runtime::JsErrorBox> {
    if raw.len() > MAX_RSA_INT_RAW_BYTES {
        return Err(crypto_err(RSA_KEY_INVALID));
    }
    let first_nz = raw.iter().position(|&b| b != 0).unwrap_or(raw.len());
    let trimmed = &raw[first_nz..];
    if trimmed.len() > MAX_RSA_INT_SIG_BYTES {
        return Err(crypto_err(RSA_KEY_INVALID));
    }
    Ok(rsa::BoxedUint::from_be_slice_vartime(trimmed))
}

fn rsa_public(
    n: rsa::BoxedUint,
    e: rsa::BoxedUint,
) -> Result<rsa::RsaPublicKey, diting_runtime::JsErrorBox> {
    let n_bits = n.bits_vartime() as usize;
    if n_bits < RSA_MIN_BITS {
        return Err(crypto_err(RSA_TOO_SMALL));
    }
    if n_bits > RSA_MAX_BITS || (e.bits_vartime() as usize) > RSA_MAX_BITS {
        return Err(crypto_err(RSA_KEY_INVALID));
    }
    rsa::RsaPublicKey::new_with_size_limits(n, e, RSA_MIN_BITS..=rsa::RsaPublicKey::MAX_SIZE)
        .map_err(crypto_err)
}

fn private_from_components(
    n: rsa::BoxedUint,
    e: rsa::BoxedUint,
    d: rsa::BoxedUint,
    p: rsa::BoxedUint,
    q: rsa::BoxedUint,
) -> Result<rsa::RsaPrivateKey, diting_runtime::JsErrorBox> {
    let n_bits = n.bits_vartime() as usize;
    if n_bits < RSA_MIN_BITS {
        return Err(crypto_err(RSA_TOO_SMALL));
    }
    if n_bits > RSA_MAX_BITS
        || (e.bits_vartime() as usize) > RSA_MAX_BITS
        || (d.bits_vartime() as usize) > RSA_MAX_BITS
        || (p.bits_vartime() as usize) > RSA_MAX_BITS
        || (q.bits_vartime() as usize) > RSA_MAX_BITS
    {
        return Err(crypto_err(RSA_KEY_INVALID));
    }
    rsa::RsaPrivateKey::from_components(n, e, d, vec![p, q])
        .map_err(|_| crypto_err("invalid RSA private key components"))
}

/// rand_core 0.10's `CryptoRng` bound (what rsa's keygen/encrypt take) is
/// infallible-only; the OS entropy source is a fallible `TryRng`
/// (getrandom 0.4 `SysRng`). `UnwrapErr` bridges: it panics on OS-entropy
/// failure, exactly like the old rand_core 0.6 `OsRng`.
fn os_rng() -> rsa::rand_core::UnwrapErr<getrandom::SysRng> {
    rsa::rand_core::UnwrapErr(getrandom::SysRng)
}

/// Generate an RSA keypair. `bits` is the modulus length; `e` the public
/// exponent. Returns the full ten-section payload. Plain fn, not an op: the
/// async glue (`op_subtle_async`) runs it on the blocking pool —
/// a keygen is 30-200ms of CPU in a debug build, and as a sync op it pinned
/// the JS thread long enough for the eval patience watchdog to behead the
/// caller's own promise chain (#69).
/// `bits` arrives already rounded down to a multiple of 128 (Chrome's
/// BoringSSL keygen does that: 520 -> 512, 1016 -> 896); the floor is
/// [`RSA_MIN_BITS`], not rsa's 1024 — hence the unchecked constructor.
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
    let exponent = rsa::BoxedUint::from_be_slice_vartime(&e.to_be_bytes());
    let sk = rsa::RsaPrivateKey::new_with_exp_unchecked(&mut os_rng(), bits as usize, exponent)
        .map_err(|e| e.to_string())?;
    rsa_key_flat(&sk).map_err(|e| e.to_string())
}

/// Import a public key from (n, e) big-endian integers (JWK path). Returns
/// the payload with only the public sections set. An n/e that is not a
/// valid RSA public key (even or 1 or oversize e, e >= n, even or zero n) is
/// Chrome 157's empty-message OperationError — not rsa's wording.
#[diting_op]
#[buffer]
pub(crate) fn op_subtle_rsa_import_public(
    #[buffer] n: &[u8],
    #[buffer] e: &[u8],
) -> Result<Vec<u8>, diting_runtime::JsErrorBox> {
    let pk = rsa_public(
        bounded_uint(n).map_err(|_| crypto_err(""))?,
        bounded_uint(e).map_err(|_| crypto_err(""))?,
    )
    .map_err(|err| {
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
    // Decoded by hand (rsa's own SPKI decode ends in RsaPublicKey::new, i.e.
    // the 1024-bit floor); same steps: rsaEncryption OID, then the PKCS#1
    // RSAPublicKey inside the bit string.
    // Every refusal is RSA_KEY_INVALID (or RSA_TOO_SMALL): Chrome 157 answers
    // all of them — garbage, truncation, trailing bytes, a non-rsaEncryption
    // OID, parameters other than exactly NULL (absent too), unused bits,
    // non-canonical integers, an invalid n/e — with one empty DataError.
    use rsa::pkcs8::der::Decode as _;
    fn invalid<E>(_: E) -> diting_runtime::JsErrorBox {
        crypto_err(RSA_KEY_INVALID)
    }
    if spki.len() > MAX_RSA_DER_BYTES {
        return Err(crypto_err(RSA_KEY_INVALID));
    }
    let info = rsa::pkcs8::SubjectPublicKeyInfoRef::from_der(spki).map_err(invalid)?;
    if info.algorithm.oid != rsa::pkcs1::ALGORITHM_OID
        || !info.algorithm.parameters.is_some_and(|p| p.is_null())
    {
        return Err(crypto_err(RSA_KEY_INVALID));
    }
    let bits = info
        .subject_public_key
        .as_bytes()
        .ok_or_else(|| crypto_err(RSA_KEY_INVALID))?;
    let k = rsa::pkcs1::RsaPublicKeyRef::from_der(bits).map_err(invalid)?;
    let pk = rsa_public(
        bounded_uint(k.modulus.as_bytes())?,
        bounded_uint(k.public_exponent.as_bytes())?,
    )
    .map_err(|e| {
        if e.to_string() == RSA_TOO_SMALL {
            e
        } else {
            crypto_err(RSA_KEY_INVALID)
        }
    })?;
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
        bounded_uint(n)?,
        bounded_uint(e)?,
        bounded_uint(d)?,
        bounded_uint(p)?,
        bounded_uint(q)?,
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
    // Decoded by hand: rsa's own PKCS#8 decode keeps only (n, e, d, p, q) and
    // recomputes the CRT members, so a key whose stored dp/dq/qi are wrong
    // (or merely unreduced, dp + (p-1)) imported fine here and Chrome refuses
    // it. Rebuild from (n, e, d, p, q) — that validates n/e/d — then require
    // the stored CRT members to be byte-identical to the rebuilt ones.
    use rsa::pkcs8::der::Decode as _;
    use rsa::traits::PrivateKeyParts;
    fn invalid<E>(_: E) -> diting_runtime::JsErrorBox {
        crypto_err(RSA_KEY_INVALID)
    }
    if pkcs8.len() > MAX_RSA_DER_BYTES {
        return Err(crypto_err(RSA_KEY_INVALID));
    }
    let info = rsa::pkcs8::PrivateKeyInfoRef::from_der(pkcs8).map_err(invalid)?;
    if info.algorithm.oid != rsa::pkcs1::ALGORITHM_OID {
        return Err(crypto_err(RSA_KEY_INVALID));
    }
    let k = rsa::pkcs1::RsaPrivateKeyRef::from_der(info.private_key.as_bytes()).map_err(invalid)?;
    if k.other_prime_infos.is_some() {
        return Err(crypto_err(RSA_KEY_INVALID));
    }
    let n = bounded_uint(k.modulus.as_bytes())?;
    let e = bounded_uint(k.public_exponent.as_bytes())?;
    let d = bounded_uint(k.private_exponent.as_bytes())?;
    let p1 = bounded_uint(k.prime1.as_bytes())?;
    let p2 = bounded_uint(k.prime2.as_bytes())?;
    let n_bits = n.bits_vartime() as usize;
    if n_bits < RSA_MIN_BITS {
        return Err(crypto_err(RSA_TOO_SMALL));
    }
    if n_bits > RSA_MAX_BITS
        || (e.bits_vartime() as usize) > RSA_MAX_BITS
        || (d.bits_vartime() as usize) > RSA_MAX_BITS
        || (p1.bits_vartime() as usize) > RSA_MAX_BITS
        || (p2.bits_vartime() as usize) > RSA_MAX_BITS
    {
        return Err(crypto_err(RSA_KEY_INVALID));
    }
    let sk = rsa::RsaPrivateKey::from_components(n, e, d, vec![p1, p2]).map_err(invalid)?;
    let trim = |b: &[u8]| -> Vec<u8> { b.iter().skip_while(|x| **x == 0).copied().collect() };
    let (Some(dp), Some(dq), Some(qi)) = (sk.dp(), sk.dq(), sk.qinv()) else {
        return Err(crypto_err(RSA_KEY_INVALID));
    };
    if trim(k.exponent1.as_bytes()) != dp.to_be_bytes_trimmed_vartime().as_ref()
        || trim(k.exponent2.as_bytes()) != dq.to_be_bytes_trimmed_vartime().as_ref()
        || trim(k.coefficient.as_bytes()) != qi.retrieve().to_be_bytes_trimmed_vartime().as_ref()
    {
        return Err(crypto_err(RSA_KEY_INVALID));
    }
    rsa_key_flat(&sk)
}

/// RSA-OAEP encrypt/decrypt. `hash` selects the MGF1 hash (and the label
/// hash — WebCrypto uses the same hash for both); `label` is the optional
/// OAEP label. The encrypt arm takes only (n, e); the decrypt arm takes the
/// full private components. Any crypto failure (corrupt ciphertext, label
/// mismatch, wrong length) surfaces as the WebCrypto OperationError with an
/// empty message, matching Chrome. Plain fn: decrypt is a private-key op
/// (same cost class as signing), so both arms run on the blocking pool via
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
    let pk = rsa_public(bounded_uint(n)?, bounded_uint(e)?)?;
    // rc takes the label as raw bytes — arbitrary WebCrypto labels now pass
    // through exactly (the 0.9 lossy-utf8 bend is gone).
    macro_rules! run {
        ($digest:ty) => {{
            let scheme = if label.is_empty() {
                rsa::Oaep::<$digest>::new()
            } else {
                rsa::Oaep::<$digest>::new_with_label(label)
            };
            if encrypt {
                pk.encrypt(&mut os_rng(), scheme, data)
                    .map_err(|_| crypto_err(""))?
            } else {
                let sk = private_from_components(
                    bounded_uint(n)?,
                    bounded_uint(e)?,
                    bounded_uint(d)?,
                    bounded_uint(p)?,
                    bounded_uint(q)?,
                )?;
                sk.decrypt(scheme, data).map_err(|_| crypto_err(""))?
            }
        }};
    }
    Ok(match hash {
        "SHA-1" => run!(sha1::Sha1),
        "SHA-256" => run!(rsa::sha2::Sha256),
        "SHA-384" => run!(rsa::sha2::Sha384),
        "SHA-512" => run!(rsa::sha2::Sha512),
        _ => return Err(crypto_err("unsupported RSA-OAEP hash")),
    })
}

// RSASSA-PKCS1-v1_5 (#273) — the JWT RS256 family. PKCS#1 v1.5 signatures
// are deterministic, so the parity pin in runtime/tests.rs bakes a
// Chrome-produced signature over a fixed jwk and asserts byte equality.
// The padding scheme types ride rsa's own digest line (`rsa::sha2`,
// `sha1` — AssociatedOid lives there), while the prehash is computed
// with the same crates: identical output bytes, and the scheme only
// reads D's constants.
fn rsassa_prehash(hash: &str, data: &[u8]) -> Result<Vec<u8>, diting_runtime::JsErrorBox> {
    use sha2::Digest as _;
    Ok(match hash {
        "SHA-1" => sha1::Sha1::digest(data).to_vec(),
        "SHA-256" => sha2::Sha256::digest(data).to_vec(),
        "SHA-384" => sha2::Sha384::digest(data).to_vec(),
        "SHA-512" => sha2::Sha512::digest(data).to_vec(),
        _ => return Err(crypto_err("unsupported RSASSA hash")),
    })
}

/// RSASSA-PKCS1-v1_5 sign. Takes the private components; returns the
/// modulus-length signature. Crypto failures surface as an empty-message
/// OperationError, matching Chrome. Plain fn: a private-key op (2048-bit is
/// tens of ms in a debug build, 4096 several times that), so it runs on the
/// blocking pool via `op_subtle_async` (#69).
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
    let sk = private_from_components(
        bounded_uint(n)?,
        bounded_uint(e)?,
        bounded_uint(d)?,
        bounded_uint(p)?,
        bounded_uint(q)?,
    )?;
    macro_rules! run {
        ($digest:ty) => {{
            sk.sign(rsa::Pkcs1v15Sign::new::<$digest>(), &prehash)
                .map_err(|_| crypto_err(""))?
        }};
    }
    Ok(match hash {
        "SHA-1" => run!(sha1::Sha1),
        "SHA-256" => run!(rsa::sha2::Sha256),
        "SHA-384" => run!(rsa::sha2::Sha384),
        "SHA-512" => run!(rsa::sha2::Sha512),
        _ => return Err(crypto_err("unsupported RSASSA hash")),
    })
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
    let pk = rsa_public(bounded_uint(n)?, bounded_uint(e)?)?;
    macro_rules! run {
        ($digest:ty) => {{
            pk.verify(rsa::Pkcs1v15Sign::new::<$digest>(), &prehash, signature)
                .is_ok()
        }};
    }
    Ok(match hash {
        "SHA-1" => run!(sha1::Sha1),
        "SHA-256" => run!(rsa::sha2::Sha256),
        "SHA-384" => run!(rsa::sha2::Sha384),
        "SHA-512" => run!(rsa::sha2::Sha512),
        _ => return Err(crypto_err("unsupported RSASSA hash")),
    })
}

/// RSA-PSS sign (#69 family: a private-key op, so it runs on the blocking
/// pool via `op_subtle_async`). `salt_len` is RsaPssParams.saltLength,
/// already EnforceRange-converted; a salt the modulus cannot hold
/// (emLen - hLen - 2) fails inside rsa, surfaced as Chrome's empty-message
/// OperationError.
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
    let prehash = rsassa_prehash(hash, data)?;
    let salt = salt_len as usize;
    if salt > MAX_RSA_INT_SIG_BYTES {
        return Err(crypto_err(""));
    }
    let sk = private_from_components(
        bounded_uint(n)?,
        bounded_uint(e)?,
        bounded_uint(d)?,
        bounded_uint(p)?,
        bounded_uint(q)?,
    )?;
    macro_rules! run {
        ($digest:ty) => {{
            sk.sign_with_rng(
                &mut os_rng(),
                rsa::pss::Pss::<$digest>::new_with_salt(salt),
                &prehash,
            )
            .map_err(|_| crypto_err(""))?
        }};
    }
    Ok(match hash {
        "SHA-1" => run!(sha1::Sha1),
        "SHA-256" => run!(rsa::sha2::Sha256),
        "SHA-384" => run!(rsa::sha2::Sha384),
        "SHA-512" => run!(rsa::sha2::Sha512),
        _ => return Err(crypto_err("unsupported RSA-PSS hash")),
    })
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
    let prehash = rsassa_prehash(hash, data)?;
    let salt = salt_len as usize;
    if salt > MAX_RSA_INT_SIG_BYTES {
        return Ok(false);
    }
    let pk = rsa_public(bounded_uint(n)?, bounded_uint(e)?)?;
    macro_rules! run {
        ($digest:ty) => {{
            pk.verify(
                rsa::pss::Pss::<$digest>::new_with_salt(salt),
                &prehash,
                signature,
            )
            .is_ok()
        }};
    }
    Ok(match hash {
        "SHA-1" => run!(sha1::Sha1),
        "SHA-256" => run!(rsa::sha2::Sha256),
        "SHA-384" => run!(rsa::sha2::Sha384),
        "SHA-512" => run!(rsa::sha2::Sha512),
        _ => return Err(crypto_err("unsupported RSA-PSS hash")),
    })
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
