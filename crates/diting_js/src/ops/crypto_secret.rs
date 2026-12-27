// ---------------------------------------------------------------------------
// WebCrypto (crypto.subtle) symmetric primitives, split from ops/mod.rs to
// keep the god file under its ratchet cap (batch 218). Stateless ops: the JS
// shim owns the CryptoKey objects and hands raw bytes plus normalized
// algorithm parameters to each op. Backed by BoringSSL (`crypto_boring`).
// ---------------------------------------------------------------------------

use diting_ops::diting_op;

use super::crypto_boring;

/// Real WebCrypto `crypto.subtle.digest`. `algorithm` is the SubtleCrypto
/// algorithm name (`SHA-1` / `SHA-256` / `SHA-384` / `SHA-512` / `SHA-512/224`
/// / `SHA-512/256` / `SHA3-*`). Returns the raw digest bytes so the JS shim
/// can hand them back as an ArrayBuffer.
#[diting_op]
#[buffer]
pub(crate) fn op_subtle_digest(#[string] algorithm: &str, #[buffer] data: &[u8]) -> Vec<u8> {
    let alg = algorithm.to_ascii_uppercase();
    match alg.as_str() {
        "SHA-1" => crypto_boring::sha1(data).to_vec(),
        "SHA-256" => crypto_boring::sha256(data).to_vec(),
        "SHA-384" => crypto_boring::sha384(data).to_vec(),
        "SHA-512" => crypto_boring::sha512(data).to_vec(),
        "SHA-512/224" => crypto_boring::sha512_224(data).to_vec(),
        "SHA-512/256" => crypto_boring::sha512_256(data).to_vec(),
        "SHA3-256" => super::crypto_keccak::sha3_256(data).to_vec(),
        "SHA3-384" => super::crypto_keccak::sha3_384(data).to_vec(),
        "SHA3-512" => super::crypto_keccak::sha3_512(data).to_vec(),
        _ => vec![],
    }
}

// ---------------------------------------------------------------------------
// WebCrypto (crypto.subtle) secret-key primitives.
//
// These ops are stateless. The JS shim owns the CryptoKey objects and their
// raw key bytes; it hands the bytes plus normalized algorithm parameters to
// these ops for each operation. A fallible op returns a JsErrorBox that the
// shim turns into the appropriate DOMException (OperationError for a bad tag
// or padding, etc.).
// ---------------------------------------------------------------------------

pub(crate) fn crypto_err(msg: impl std::fmt::Display) -> diting_runtime::JsErrorBox {
    diting_runtime::JsErrorBox::generic(msg.to_string())
}

/// HMAC sign. `hash` is a normalized SubtleCrypto hash name; any key length is
/// accepted (HMAC pads or hashes the key per RFC 2104). Returns the MAC bytes;
/// the shim does the constant-time-insensitive compare for `verify`.
#[diting_op]
#[buffer]
pub(crate) fn op_subtle_hmac(
    #[string] hash: &str,
    #[buffer] key: &[u8],
    #[buffer] data: &[u8],
) -> Result<Vec<u8>, diting_runtime::JsErrorBox> {
    crypto_boring::hmac(hash, key, data).ok_or_else(|| crypto_err("unsupported HMAC hash"))
}

/// Chrome 157's faces for cipher failures the JS side cannot see coming:
/// AES-CTR's input outgrowing its counter (a DataError there).
pub(crate) const AES_CTR_OVERFLOW: &str = "AES-CTR counter overflow";

/// AES-GCM per NIST SP 800-38D via BoringSSL `EVP_CIPHER_CTX`: supports any
/// non-empty IV (96-bit or arbitrary length) and tags of 4..=16 bytes.
/// Decrypt input is ciphertext || tag. Any authentication failure surfaces as
/// Chrome's empty-message OperationError.
#[diting_op]
#[buffer]
pub(crate) fn op_subtle_aes_gcm(
    encrypt: bool,
    #[buffer] key: &[u8],
    #[buffer] iv: &[u8],
    #[buffer] aad: &[u8],
    #[buffer] data: &[u8],
    tag_len: u32,
) -> Result<Vec<u8>, diting_runtime::JsErrorBox> {
    crypto_boring::bssl_aes_gcm(encrypt, key, iv, aad, data, tag_len as usize).map_err(crypto_err)
}

/// AES-CBC encrypt/decrypt with PKCS#7 padding (the only padding WebCrypto
/// AES-CBC uses) and a 16-byte IV.
#[diting_op]
#[buffer]
pub(crate) fn op_subtle_aes_cbc(
    encrypt: bool,
    #[buffer] key: &[u8],
    #[buffer] iv: &[u8],
    #[buffer] data: &[u8],
) -> Result<Vec<u8>, diting_runtime::JsErrorBox> {
    crypto_boring::aes_cbc(encrypt, key, iv, data).map_err(crypto_err)
}

/// AES-CTR. Encrypt and decrypt are the same keystream XOR. Only the low
/// `counter_length` bits (1..=128, validated on the JS side) of the 16-byte
/// block count, wrapping inside that width; an input needing more blocks
/// than the counter has values is AES_CTR_OVERFLOW (Chrome 157's DataError).
#[diting_op]
#[buffer]
pub(crate) fn op_subtle_aes_ctr(
    #[buffer] key: &[u8],
    #[buffer] counter: &[u8],
    counter_length: u32,
    #[buffer] data: &[u8],
) -> Result<Vec<u8>, diting_runtime::JsErrorBox> {
    let block: [u8; 16] = counter.try_into().map_err(|_| crypto_err(""))?;
    if !(1..=128).contains(&counter_length) {
        return Err(crypto_err(""));
    }
    let blocks = data.len().div_ceil(16) as u128;
    if counter_length < 128 && blocks > (1u128 << counter_length) {
        return Err(crypto_err(AES_CTR_OVERFLOW));
    }
    let enc = crypto_boring::AesEncryptKey::new(key)
        .ok_or_else(|| crypto_err("AES key must be 128, 192, or 256 bits"))?;
    let base = u128::from_be_bytes(block);
    let mask = if counter_length == 128 {
        u128::MAX
    } else {
        (1u128 << counter_length) - 1
    };
    let mut out = Vec::with_capacity(data.len());
    for (i, chunk) in data.chunks(16).enumerate() {
        let low = (base & mask).wrapping_add(i as u128) & mask;
        let ks = enc.encrypt_block(((base & !mask) | low).to_be_bytes());
        out.extend(chunk.iter().zip(ks.iter()).map(|(a, b)| a ^ b));
    }
    Ok(out)
}

/// AES-KW key wrap / unwrap (RFC 3394) — Chrome exposes this face only via
/// wrapKey/unwrapKey, not encrypt/decrypt (the JS shim enforces that split).
/// Wrap input (and the plaintext behind an unwrap input) must be a nonempty
/// multiple of 8 bytes of at least 16 (two 64-bit blocks); the wrapped form
/// is 8 bytes longer. Supports 128, 192, and 256-bit KEKs per W3C WebCrypto.
/// Failures surface as OperationError with an empty message, matching
/// Chrome's corrupt-unwrap face.
#[diting_op]
#[buffer]
pub(crate) fn op_subtle_aes_kw(
    encrypt: bool,
    #[buffer] key: &[u8],
    #[buffer] data: &[u8],
) -> Result<Vec<u8>, diting_runtime::JsErrorBox> {
    crypto_boring::bssl_aes_kw(encrypt, key, data).map_err(crypto_err)
}

/// Generous upper bounds on PBKDF2 parameters. WebCrypto imposes no limit, but
/// page JS drives this op on the single-threaded runtime: an unbounded
/// iteration count pins the V8 isolate (blocking every other CDP command on the
/// connection) and a huge output length forces an unbounded `vec![0u8; length]`
/// allocation. Both caps sit far above any legitimate use — OWASP recommends
/// ~600k iterations and derived keys are tens of bytes.
pub(crate) const PBKDF2_MAX_ITERATIONS: u32 = 10_000_000;
pub(crate) const PBKDF2_MAX_OUTPUT_BYTES: u32 = 1024 * 1024;
/// Combined HMAC-operation ceiling (`iterations * ceil(length / hLen)`) so
/// max iterations × max output cannot run 5e11 HMAC iterations and starve
/// Tokio's blocking pool for hours.
pub(crate) const PBKDF2_MAX_TOTAL_HMAC_OPS: u64 = 10_000_000;

/// PBKDF2 key derivation with DoS guards. Split out from the op so the bounds
/// are unit-testable without the `#[op2]` wrapper.
pub(crate) fn pbkdf2_derive(
    hash: &str,
    password: &[u8],
    salt: &[u8],
    iterations: u32,
    length: u32,
) -> Result<Vec<u8>, diting_runtime::JsErrorBox> {
    // Chrome 157 (probed): checked before the length, so length 0 with zero
    // iterations still fails this way.
    if iterations == 0 {
        return Err(crypto_err("PBKDF2 requires iterations > 0"));
    }
    if iterations > PBKDF2_MAX_ITERATIONS {
        return Err(crypto_err(format!(
            "PBKDF2 iteration count {iterations} exceeds the supported maximum of {PBKDF2_MAX_ITERATIONS}"
        )));
    }
    if length > PBKDF2_MAX_OUTPUT_BYTES {
        return Err(crypto_err(format!(
            "PBKDF2 output length {length} bytes exceeds the supported maximum of {PBKDF2_MAX_OUTPUT_BYTES}"
        )));
    }
    let h_len: u64 = match hash {
        "SHA-1" => 20,
        "SHA-256" => 32,
        "SHA-384" => 48,
        "SHA-512" => 64,
        _ => return Err(crypto_err("unsupported PBKDF2 hash")),
    };
    let blocks = u64::from(length).div_ceil(h_len).max(1);
    let total_hmacs = u64::from(iterations).saturating_mul(blocks);
    if total_hmacs > PBKDF2_MAX_TOTAL_HMAC_OPS {
        return Err(crypto_err(format!(
            "PBKDF2 total work ({iterations} iterations × {blocks} blocks = {total_hmacs} HMAC ops) exceeds the supported maximum of {PBKDF2_MAX_TOTAL_HMAC_OPS}"
        )));
    }
    crypto_boring::pbkdf2_hmac(hash, password, salt, iterations, length as usize)
        .ok_or_else(|| crypto_err("PBKDF2 derivation failed"))
}

/// HKDF key derivation. `length` is the output length in bytes. An empty salt
/// behaves as RFC 5869 specifies (HMAC zero-pads it to the block size, which is
/// what browsers do).
#[diting_op]
#[buffer]
pub(crate) fn op_subtle_hkdf(
    #[string] hash: &str,
    #[buffer] ikm: &[u8],
    #[buffer] salt: &[u8],
    #[buffer] info: &[u8],
    length: u32,
) -> Result<Vec<u8>, diting_runtime::JsErrorBox> {
    // Cap before allocating (obscura #910 family): RFC 5869 bounds output at
    // 255*HashLen anyway, so reject oversized requests before allocating.
    if length > 65536 {
        return Err(crypto_err(format!(
            "HKDF output length {length} bytes exceeds the supported maximum of 65536"
        )));
    }
    crypto_boring::hkdf(hash, ikm, salt, info, length as usize).map_err(crypto_err)
}

/// Fill `len` bytes from the OS CSPRNG. Backs `crypto.getRandomValues`,
/// `crypto.randomUUID`, and `generateKey`, replacing the old Math.random shim
/// (which was neither uniform across typed-array widths nor cryptographically
/// random, and was a fingerprinting tell).
#[diting_op]
#[buffer]
pub(crate) fn op_random_bytes(len: u32) -> Result<Vec<u8>, diting_runtime::JsErrorBox> {
    // Output-length cap (obscura #910 family): the HMAC generateKey path
    // forwards a page-chosen key length here unclamped, and `vec![0u8; len]`
    // with a multi-hundred-MB len is an instant OOM abort rather than a
    // catchable error. 65536 matches the bound getRandomValues already
    // enforces per spec; no real key or UUID comes near it.
    if len > 65536 {
        return Err(crypto_err("requested random length exceeds 65536 bytes"));
    }
    let mut buf = vec![0u8; len as usize];
    getrandom::fill(&mut buf).map_err(|e| crypto_err(format!("getrandom failed: {e}")))?;
    Ok(buf)
}
