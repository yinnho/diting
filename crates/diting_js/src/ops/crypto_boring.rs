//! Safe RAII wrapper around BoringSSL (`btls_sys`) for WebCrypto (`crypto.subtle`).
//!
//! Every BoringSSL heap allocation is owned by a tiny drop guard so no early
//! return or error path can leak C objects, and thread-local BoringSSL errors
//! are cleared on every failure path.

use std::ffi::{c_int, c_uint};
use std::ptr::{self, NonNull};
use std::sync::Once;

/// One-time BoringSSL library initialization.
pub(crate) fn ensure_init() {
    static ONCE: Once = Once::new();
    ONCE.call_once(btls_sys::init);
}

#[inline]
pub(crate) fn clear_err() {
    // SAFETY: `ERR_clear_error` operates on BoringSSL's thread-local error queue.
    unsafe { btls_sys::ERR_clear_error() };
}

/// Zero secret bytes with BoringSSL's `OPENSSL_cleanse` so the compiler cannot
/// dead-store-eliminate the wipe.
#[inline]
pub(crate) fn cleanse_bytes(buf: &mut [u8]) {
    if !buf.is_empty() {
        // SAFETY: `buf` is valid for `buf.len()` writable bytes.
        unsafe { btls_sys::OPENSSL_cleanse(buf.as_mut_ptr().cast(), buf.len()) };
    }
}

/// Zero an opaque C POD struct in place with BoringSSL's `OPENSSL_cleanse`.
///
/// # Safety
/// The all-zero bit pattern must be valid for `T`.
#[inline]
pub(crate) unsafe fn cleanse_struct<T>(val: &mut T) {
    let len = std::mem::size_of::<T>();
    if len > 0 {
        // SAFETY: `val` is exclusively borrowed for `len` bytes and caller
        // guarantees all-zero bytes are valid for `T`.
        unsafe { btls_sys::OPENSSL_cleanse((val as *mut T).cast(), len) };
    }
}

#[inline]
pub(crate) fn check_ok(ret: c_int) -> Option<()> {
    if ret == 1 {
        Some(())
    } else {
        clear_err();
        None
    }
}

// ============================================================================
// RAII Drop Guards for BoringSSL C Objects
// ============================================================================

macro_rules! boring_guard {
    ($vis:vis struct $name:ident($raw:path, $free:path);) => {
        $vis struct $name(NonNull<$raw>);

        impl $name {
            #[inline]
            $vis fn from_ptr(ptr: *mut $raw) -> Option<Self> {
                match NonNull::new(ptr) {
                    Some(nn) => Some(Self(nn)),
                    None => {
                        clear_err();
                        None
                    }
                }
            }

            #[inline]
            #[allow(dead_code)]
            $vis fn as_ptr(&self) -> *mut $raw {
                self.0.as_ptr()
            }

            #[inline]
            #[allow(dead_code)]
            $vis fn as_const(&self) -> *const $raw {
                self.0.as_ptr()
            }
        }

        impl Drop for $name {
            fn drop(&mut self) {
                // SAFETY: `self.0` was allocated by BoringSSL and is owned here.
                unsafe { $free(self.0.as_ptr()) };
            }
        }
    };
}

boring_guard!(
    pub(crate) struct BigNum(btls_sys::BIGNUM, btls_sys::BN_clear_free);
);
boring_guard!(
    pub(crate) struct BnCtx(btls_sys::BN_CTX, btls_sys::BN_CTX_free);
);
boring_guard!(
    struct EvpCipherCtx(btls_sys::EVP_CIPHER_CTX, btls_sys::EVP_CIPHER_CTX_free);
);
boring_guard!(
    pub(crate) struct EvpAeadCtx(btls_sys::EVP_AEAD_CTX, btls_sys::EVP_AEAD_CTX_free);
);
boring_guard!(
    pub(crate) struct EvpPkey(btls_sys::EVP_PKEY, btls_sys::EVP_PKEY_free);
);
boring_guard!(
    pub(crate) struct EvpPkeyCtx(btls_sys::EVP_PKEY_CTX, btls_sys::EVP_PKEY_CTX_free);
);
boring_guard!(
    pub(crate) struct RsaKey(btls_sys::RSA, btls_sys::RSA_free);
);
boring_guard!(
    pub(crate) struct EcGroup(btls_sys::EC_GROUP, btls_sys::EC_GROUP_free);
);
boring_guard!(
    pub(crate) struct EcPoint(btls_sys::EC_POINT, btls_sys::EC_POINT_free);
);
boring_guard!(
    pub(crate) struct EcKey(btls_sys::EC_KEY, btls_sys::EC_KEY_free);
);

impl BigNum {
    pub(crate) fn new() -> Option<Self> {
        ensure_init();
        // SAFETY: `BN_new` allocates a fresh `BIGNUM` or returns null on OOM.
        Self::from_ptr(unsafe { btls_sys::BN_new() })
    }

    pub(crate) fn from_be_bytes(bytes: &[u8]) -> Option<Self> {
        ensure_init();
        // SAFETY: `bytes` is valid for `bytes.len()` reads; null `ret` allocates.
        Self::from_ptr(unsafe { btls_sys::BN_bin2bn(bytes.as_ptr(), bytes.len(), ptr::null_mut()) })
    }

    pub(crate) fn from_le_bytes(bytes: &[u8]) -> Option<Self> {
        ensure_init();
        // SAFETY: `bytes` is valid for `bytes.len()` reads.
        Self::from_ptr(unsafe {
            btls_sys::BN_lebin2bn(bytes.as_ptr(), bytes.len(), ptr::null_mut())
        })
    }

    pub(crate) fn from_u64(v: u64) -> Option<Self> {
        let bn = Self::new()?;
        // SAFETY: `bn` is exclusively owned.
        check_ok(unsafe { btls_sys::BN_set_u64(bn.as_ptr(), v) })?;
        Some(bn)
    }

    pub(crate) fn num_bits(&self) -> usize {
        // SAFETY: `self.as_const()` is a valid initialized `BIGNUM`.
        unsafe { btls_sys::BN_num_bits(self.as_const()) as usize }
    }

    pub(crate) fn is_zero(&self) -> bool {
        // SAFETY: `self.as_const()` is valid.
        unsafe { btls_sys::BN_is_zero(self.as_const()) == 1 }
    }

    pub(crate) fn is_one(&self) -> bool {
        // SAFETY: `self.as_const()` is valid.
        unsafe { btls_sys::BN_is_one(self.as_const()) == 1 }
    }
}

/// Extract minimal big-endian bytes (no leading zeros) from a borrowed `BIGNUM`.
pub(crate) unsafe fn bn_to_be_bytes(bn: *const btls_sys::BIGNUM) -> Vec<u8> {
    if bn.is_null() {
        return Vec::new();
    }
    // SAFETY: caller guarantees `bn` is a valid non-null `BIGNUM`.
    let n = unsafe { btls_sys::BN_num_bytes(bn) as usize };
    let mut out = vec![0u8; n];
    if n > 0 {
        // SAFETY: `out` has exact length `BN_num_bytes(bn)`.
        let written = unsafe { btls_sys::BN_bn2bin(bn, out.as_mut_ptr()) };
        out.truncate(written);
    }
    out
}

/// Extract fixed-width big-endian bytes (left-padded with zeros) from a borrowed `BIGNUM`.
pub(crate) unsafe fn bn_to_be_padded(bn: *const btls_sys::BIGNUM, len: usize) -> Option<Vec<u8>> {
    if bn.is_null() {
        return None;
    }
    let mut out = vec![0u8; len];
    // SAFETY: caller guarantees `bn` is valid and `out` has length `len`.
    check_ok(unsafe { btls_sys::BN_bn2bin_padded(out.as_mut_ptr(), len, bn) })?;
    Some(out)
}

impl BnCtx {
    pub(crate) fn new() -> Option<Self> {
        ensure_init();
        // SAFETY: allocates a `BN_CTX` or returns null.
        Self::from_ptr(unsafe { btls_sys::BN_CTX_new() })
    }
}

pub(crate) struct OpenSslBuf(Option<NonNull<u8>>);

impl OpenSslBuf {
    pub(crate) fn alloc(len: usize) -> Option<Self> {
        ensure_init();
        // SAFETY: allocates `len` bytes with BoringSSL's allocator.
        match NonNull::new(unsafe { btls_sys::OPENSSL_malloc(len) } as *mut u8) {
            Some(p) => Some(Self(Some(p))),
            None => {
                clear_err();
                None
            }
        }
    }

    pub(crate) fn as_ptr(&self) -> *mut u8 {
        self.0.map_or(ptr::null_mut(), NonNull::as_ptr)
    }

    pub(crate) fn into_raw(mut self) -> *mut u8 {
        // Ownership transfers to BoringSSL (e.g. `EVP_PKEY_CTX_set0_rsa_oaep_label`);
        // `Drop` sees `None` and skips `OPENSSL_free`.
        self.0.take().map_or(ptr::null_mut(), NonNull::as_ptr)
    }
}

impl Drop for OpenSslBuf {
    fn drop(&mut self) {
        if let Some(p) = self.0.take() {
            // SAFETY: `p` was allocated by BoringSSL (`OPENSSL_malloc` / `CBB_finish`).
            unsafe { btls_sys::OPENSSL_free(p.as_ptr().cast()) };
        }
    }
}

struct CbbGuard(btls_sys::CBB);

impl CbbGuard {
    fn new(initial_cap: usize) -> Option<Self> {
        ensure_init();
        // SAFETY: `CBB` is a C POD struct initialized by `CBB_init`.
        let mut cbb = unsafe { std::mem::zeroed::<btls_sys::CBB>() };
        check_ok(unsafe { btls_sys::CBB_init(&mut cbb, initial_cap) })?;
        Some(Self(cbb))
    }

    fn as_mut_ptr(&mut self) -> *mut btls_sys::CBB {
        &mut self.0
    }

    fn finish(mut self) -> Option<Vec<u8>> {
        let mut ptr: *mut u8 = ptr::null_mut();
        let mut len: usize = 0;
        // SAFETY: `self.0` was initialized by `CBB_init`.
        check_ok(unsafe { btls_sys::CBB_finish(&mut self.0, &mut ptr, &mut len) })?;
        let Some(guard) = NonNull::new(ptr).map(|p| OpenSslBuf(Some(p))) else {
            clear_err();
            return None;
        };
        // SAFETY: `CBB_finish` populated `ptr[..len]` on success.
        Some(unsafe { std::slice::from_raw_parts(guard.as_ptr(), len) }.to_vec())
    }
}

impl Drop for CbbGuard {
    fn drop(&mut self) {
        // SAFETY: `CBB_cleanup` is safe on initialized or finished `CBB`.
        unsafe { btls_sys::CBB_cleanup(&mut self.0) };
    }
}

impl EvpPkey {
    fn new() -> Option<Self> {
        ensure_init();
        // SAFETY: allocates an empty `EVP_PKEY` or returns null.
        Self::from_ptr(unsafe { btls_sys::EVP_PKEY_new() })
    }

    pub(crate) fn from_rsa_key(key: &RsaKey) -> Option<Self> {
        let pkey = Self::new()?;
        // SAFETY: `EVP_PKEY_set1_RSA` increments `key`'s refcount.
        check_ok(unsafe { btls_sys::EVP_PKEY_set1_RSA(pkey.as_ptr(), key.as_ptr()) })?;
        Some(pkey)
    }

    pub(crate) fn from_ec_key(ec: &EcKey) -> Option<Self> {
        let pkey = Self::new()?;
        // SAFETY: `EVP_PKEY_set1_EC_KEY` increments `ec`'s refcount.
        check_ok(unsafe { btls_sys::EVP_PKEY_set1_EC_KEY(pkey.as_ptr(), ec.as_ptr()) })?;
        Some(pkey)
    }

    pub(crate) fn parse_spki(der: &[u8]) -> Option<Self> {
        ensure_init();
        let mut cbs = btls_sys::CBS {
            data: der.as_ptr(),
            len: der.len(),
        };
        // SAFETY: `cbs` borrows `der` for this call.
        let pkey = Self::from_ptr(unsafe { btls_sys::EVP_parse_public_key(&mut cbs) })?;
        (cbs.len == 0).then_some(pkey)
    }

    pub(crate) fn parse_pkcs8(der: &[u8]) -> Option<Self> {
        ensure_init();
        let mut cbs = btls_sys::CBS {
            data: der.as_ptr(),
            len: der.len(),
        };
        // SAFETY: `cbs` borrows `der` for this call.
        let pkey = Self::from_ptr(unsafe { btls_sys::EVP_parse_private_key(&mut cbs) })?;
        (cbs.len == 0).then_some(pkey)
    }

    pub(crate) fn marshal_spki(&self) -> Option<Vec<u8>> {
        let mut cbb = CbbGuard::new(256)?;
        // SAFETY: `cbb` is initialized and `self` is valid.
        check_ok(unsafe { btls_sys::EVP_marshal_public_key(cbb.as_mut_ptr(), self.as_const()) })?;
        cbb.finish()
    }

    pub(crate) fn marshal_pkcs8(&self) -> Option<Vec<u8>> {
        let mut cbb = CbbGuard::new(512)?;
        // SAFETY: `cbb` is initialized and `self` is valid.
        check_ok(unsafe { btls_sys::EVP_marshal_private_key(cbb.as_mut_ptr(), self.as_const()) })?;
        cbb.finish()
    }

    pub(crate) fn id(&self) -> c_int {
        // SAFETY: `self.as_const()` is a valid `EVP_PKEY`.
        unsafe { btls_sys::EVP_PKEY_id(self.as_const()) }
    }

    pub(crate) fn get1_rsa(&self) -> Option<RsaKey> {
        // SAFETY: `EVP_PKEY_get1_RSA` returns a refcounted `RSA*` or null.
        RsaKey::from_ptr(unsafe { btls_sys::EVP_PKEY_get1_RSA(self.as_ptr()) })
    }

    pub(crate) fn get1_ec_key(&self) -> Option<EcKey> {
        // SAFETY: `EVP_PKEY_get1_EC_KEY` returns a refcounted `EC_KEY*` or null.
        EcKey::from_ptr(unsafe { btls_sys::EVP_PKEY_get1_EC_KEY(self.as_ptr()) })
    }
}

impl RsaKey {
    pub(crate) fn from_public(n: &BigNum, e: &BigNum) -> Option<Self> {
        ensure_init();
        // SAFETY: `RSA_new_public_key` duplicates `n, e` and runs `RSA_check_key`.
        Self::from_ptr(unsafe { btls_sys::RSA_new_public_key(n.as_const(), e.as_const()) })
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn from_private(
        n: &BigNum,
        e: &BigNum,
        d: &BigNum,
        p: &BigNum,
        q: &BigNum,
        dmp1: &BigNum,
        dmq1: &BigNum,
        iqmp: &BigNum,
    ) -> Option<Self> {
        ensure_init();
        // SAFETY: `RSA_new_private_key` duplicates all 8 BIGNUMs and runs `RSA_check_key`.
        Self::from_ptr(unsafe {
            btls_sys::RSA_new_private_key(
                n.as_const(),
                e.as_const(),
                d.as_const(),
                p.as_const(),
                q.as_const(),
                dmp1.as_const(),
                dmq1.as_const(),
                iqmp.as_const(),
            )
        })
    }

    pub(crate) fn generate(bits: c_int, e: u64) -> Option<Self> {
        ensure_init();
        let key = Self::from_ptr(unsafe { btls_sys::RSA_new() })?;
        let e_bn = BigNum::from_u64(e)?;
        // SAFETY: `key` and `e_bn` are valid; `cb` is null.
        check_ok(unsafe {
            btls_sys::RSA_generate_key_ex(key.as_ptr(), bits, e_bn.as_const(), ptr::null_mut())
        })?;
        Some(key)
    }

    pub(crate) fn size(&self) -> usize {
        // SAFETY: `self.as_const()` is a valid `RSA` with modulus set.
        unsafe { btls_sys::RSA_size(self.as_const()) as usize }
    }
}

impl EcGroup {
    pub(crate) fn by_nid(nid: c_int) -> Option<Self> {
        ensure_init();
        // SAFETY: returns built-in curve group or null on unknown NID.
        Self::from_ptr(unsafe { btls_sys::EC_GROUP_new_by_curve_name(nid) })
    }
}

impl EcPoint {
    pub(crate) fn new(group: *const btls_sys::EC_GROUP) -> Option<Self> {
        // SAFETY: caller provides a valid `EC_GROUP`.
        Self::from_ptr(unsafe { btls_sys::EC_POINT_new(group) })
    }
}

impl EcKey {
    pub(crate) fn by_nid(nid: c_int) -> Option<Self> {
        ensure_init();
        // SAFETY: allocates an `EC_KEY` on built-in curve `nid` or null.
        Self::from_ptr(unsafe { btls_sys::EC_KEY_new_by_curve_name(nid) })
    }

    pub(crate) fn curve_nid(&self) -> c_int {
        // SAFETY: `self.as_const()` is a valid `EC_KEY`.
        unsafe {
            let g = btls_sys::EC_KEY_get0_group(self.as_const());
            if g.is_null() {
                btls_sys::NID_undef
            } else {
                btls_sys::EC_GROUP_get_curve_name(g)
            }
        }
    }
}

// ============================================================================
// Digests, HMAC, HKDF, PBKDF2
// ============================================================================

pub(crate) fn evp_md(hash: &str) -> Option<*const btls_sys::EVP_MD> {
    ensure_init();
    // SAFETY: BoringSSL `EVP_sha*` return static singleton descriptors.
    unsafe {
        match hash {
            "SHA-1" => Some(btls_sys::EVP_sha1()),
            "SHA-256" => Some(btls_sys::EVP_sha256()),
            "SHA-384" => Some(btls_sys::EVP_sha384()),
            "SHA-512" => Some(btls_sys::EVP_sha512()),
            _ => None,
        }
    }
}

pub(crate) fn hash_nid(hash: &str) -> Option<c_int> {
    match hash {
        "SHA-1" => Some(btls_sys::NID_sha1),
        "SHA-256" => Some(btls_sys::NID_sha256),
        "SHA-384" => Some(btls_sys::NID_sha384),
        "SHA-512" => Some(btls_sys::NID_sha512),
        _ => None,
    }
}

pub(crate) fn sha1(data: &[u8]) -> [u8; 20] {
    ensure_init();
    let mut out = [0u8; 20];
    // SAFETY: `out` is 20 bytes, `data` is valid for `data.len()` reads.
    unsafe { btls_sys::SHA1(data.as_ptr(), data.len(), out.as_mut_ptr()) };
    out
}

pub fn sha256(data: &[u8]) -> [u8; 32] {
    ensure_init();
    let mut out = [0u8; 32];
    // SAFETY: `out` is 32 bytes.
    unsafe { btls_sys::SHA256(data.as_ptr(), data.len(), out.as_mut_ptr()) };
    out
}

pub fn sha384(data: &[u8]) -> [u8; 48] {
    ensure_init();
    let mut out = [0u8; 48];
    // SAFETY: `out` is 48 bytes.
    unsafe { btls_sys::SHA384(data.as_ptr(), data.len(), out.as_mut_ptr()) };
    out
}

pub fn sha512(data: &[u8]) -> [u8; 64] {
    ensure_init();
    let mut out = [0u8; 64];
    // SAFETY: `out` is 64 bytes.
    unsafe { btls_sys::SHA512(data.as_ptr(), data.len(), out.as_mut_ptr()) };
    out
}

pub(crate) fn sha512_256(data: &[u8]) -> [u8; 32] {
    ensure_init();
    let mut out = [0u8; 32];
    // SAFETY: `out` is 32 bytes.
    unsafe { btls_sys::SHA512_256(data.as_ptr(), data.len(), out.as_mut_ptr()) };
    out
}

/// FIPS 180-4 §5.3.6.1 SHA-512/224 using BoringSSL's SHA-512 compression with
/// the standard 512/224 initial hash values, truncated to 28 bytes.
pub(crate) fn sha512_224(data: &[u8]) -> [u8; 28] {
    const IV: [u64; 8] = [
        0x8c3d_37c8_1954_4da2,
        0x73e1_9966_89dc_d4d6,
        0x1dfa_b7ae_32ff_9c82,
        0x679d_d514_582f_9fcf,
        0x0f6d_2b69_7bd4_4da8,
        0x77e3_6f73_04c4_8942,
        0x3f9d_85a8_6a1d_36c8,
        0x1112_e6ad_91d6_92a1,
    ];
    ensure_init();
    let mut full = [0u8; 64];
    // SAFETY: `SHA512_Init` sets `md_len = 64`; overriding `h` runs SHA-512
    // compression from the FIPS 180-4 §5.3.6.1 IVs and writes 64 bytes to `full`.
    unsafe {
        let mut ctx = std::mem::zeroed::<btls_sys::SHA512_CTX>();
        btls_sys::SHA512_Init(&mut ctx);
        ctx.h = IV;
        btls_sys::SHA512_Update(&mut ctx, data.as_ptr().cast(), data.len());
        btls_sys::SHA512_Final(full.as_mut_ptr(), &mut ctx);
    }
    full[..28].try_into().unwrap()
}

pub(crate) fn digest_std(hash: &str, data: &[u8]) -> Option<Vec<u8>> {
    Some(match hash {
        "SHA-1" => sha1(data).to_vec(),
        "SHA-256" => sha256(data).to_vec(),
        "SHA-384" => sha384(data).to_vec(),
        "SHA-512" => sha512(data).to_vec(),
        _ => return None,
    })
}

pub(crate) fn hmac(hash: &str, key: &[u8], data: &[u8]) -> Option<Vec<u8>> {
    let md = evp_md(hash)?;
    let mut out = [0u8; btls_sys::EVP_MAX_MD_SIZE as usize];
    let mut out_len: c_uint = 0;
    // SAFETY: `key.as_ptr()` is always non-null even when `key` is empty.
    let ret = unsafe {
        btls_sys::HMAC(
            md,
            key.as_ptr().cast(),
            key.len(),
            data.as_ptr(),
            data.len(),
            out.as_mut_ptr(),
            &mut out_len,
        )
    };
    if ret.is_null() {
        clear_err();
        return None;
    }
    Some(out[..out_len as usize].to_vec())
}

pub(crate) fn hkdf(
    hash: &str,
    ikm: &[u8],
    salt: &[u8],
    info: &[u8],
    length: usize,
) -> Result<Vec<u8>, &'static str> {
    let md = evp_md(hash).ok_or("unsupported HKDF hash")?;
    let mut okm = vec![0u8; length];
    // SAFETY: all slice pointers are non-null and match their lengths.
    let ok = unsafe {
        btls_sys::HKDF(
            okm.as_mut_ptr(),
            okm.len(),
            md,
            ikm.as_ptr(),
            ikm.len(),
            salt.as_ptr(),
            salt.len(),
            info.as_ptr(),
            info.len(),
        )
    };
    check_ok(ok).ok_or("HKDF: requested key length is too long")?;
    Ok(okm)
}

pub fn pbkdf2_hmac(
    hash: &str,
    password: &[u8],
    salt: &[u8],
    iterations: u32,
    length: usize,
) -> Option<Vec<u8>> {
    let md = evp_md(hash)?;
    if length == 0 {
        return Some(Vec::new());
    }
    let mut dk = vec![0u8; length];
    // SAFETY: `dk`, `password`, and `salt` match their lengths.
    let ok = unsafe {
        btls_sys::PKCS5_PBKDF2_HMAC(
            password.as_ptr().cast(),
            password.len(),
            salt.as_ptr(),
            salt.len(),
            iterations,
            md,
            dk.len(),
            dk.as_mut_ptr(),
        )
    };
    check_ok(ok)?;
    Some(dk)
}

// ============================================================================
// AES Block / GCM / CBC / KW
// ============================================================================

/// Owned BoringSSL AES encrypt key schedule, wiped on drop.
pub(crate) struct AesEncryptKey(btls_sys::AES_KEY);

impl AesEncryptKey {
    pub(crate) fn new(key: &[u8]) -> Option<Self> {
        if !matches!(key.len(), 16 | 24 | 32) {
            return None;
        }
        ensure_init();
        // SAFETY: `AES_KEY` is a POD struct initialized by `AES_set_encrypt_key` (0 = ok).
        let mut inner = unsafe { std::mem::zeroed::<btls_sys::AES_KEY>() };
        let rc = unsafe {
            btls_sys::AES_set_encrypt_key(key.as_ptr(), (key.len() * 8) as c_uint, &mut inner)
        };
        (rc == 0).then_some(Self(inner))
    }

    #[inline]
    pub(crate) fn encrypt_block(&self, block: [u8; 16]) -> [u8; 16] {
        let mut out = [0u8; 16];
        // SAFETY: `block` and `out` are 16 bytes, `self.0` is initialized.
        unsafe { btls_sys::AES_encrypt(block.as_ptr(), out.as_mut_ptr(), &self.0) };
        out
    }
}

impl Drop for AesEncryptKey {
    fn drop(&mut self) {
        // SAFETY: `AES_KEY` is C POD; `OPENSSL_cleanse` wipes round keys without DSE.
        unsafe { cleanse_struct(&mut self.0) };
    }
}

/// Owned BoringSSL AES decrypt key schedule, wiped on drop.
pub(crate) struct AesDecryptKey(btls_sys::AES_KEY);

impl AesDecryptKey {
    pub(crate) fn new(key: &[u8]) -> Option<Self> {
        if !matches!(key.len(), 16 | 24 | 32) {
            return None;
        }
        ensure_init();
        // SAFETY: `AES_KEY` is a POD struct initialized by `AES_set_decrypt_key` (0 = ok).
        let mut inner = unsafe { std::mem::zeroed::<btls_sys::AES_KEY>() };
        let rc = unsafe {
            btls_sys::AES_set_decrypt_key(key.as_ptr(), (key.len() * 8) as c_uint, &mut inner)
        };
        (rc == 0).then_some(Self(inner))
    }

    #[inline]
    pub(crate) fn decrypt_block(&self, block: [u8; 16]) -> [u8; 16] {
        let mut out = [0u8; 16];
        // SAFETY: `block` and `out` are 16 bytes, `self.0` is initialized.
        unsafe { btls_sys::AES_decrypt(block.as_ptr(), out.as_mut_ptr(), &self.0) };
        out
    }
}

impl Drop for AesDecryptKey {
    fn drop(&mut self) {
        // SAFETY: `AES_KEY` is C POD; `OPENSSL_cleanse` wipes round keys without DSE.
        unsafe { cleanse_struct(&mut self.0) };
    }
}

/// Chunk size safely under `c_int::MAX` for streaming `EVP_CipherUpdate`.
const EVP_CHUNK: usize = 1 << 30;

unsafe fn evp_cipher_chunks(
    ctx: *mut btls_sys::EVP_CIPHER_CTX,
    out: Option<&mut [u8]>,
    input: &[u8],
) -> Option<usize> {
    let mut written = 0usize;
    let mut out_len: c_int = 0;
    let out_base = out.map_or(ptr::null_mut(), |b| b.as_mut_ptr());
    for chunk in input.chunks(EVP_CHUNK) {
        let dst = if out_base.is_null() {
            ptr::null_mut()
        } else {
            // SAFETY: caller sized `out` to hold all processed input bytes.
            unsafe { out_base.add(written) }
        };
        // SAFETY: `ctx` is initialized; `chunk.len() <= EVP_CHUNK < c_int::MAX`.
        check_ok(unsafe {
            btls_sys::EVP_CipherUpdate(ctx, dst, &mut out_len, chunk.as_ptr(), chunk.len() as c_int)
        })?;
        written += out_len as usize;
    }
    Some(written)
}

/// AES-GCM with arbitrary non-empty IV length and 4..=16 byte tag length.
pub(crate) fn bssl_aes_gcm(
    encrypt: bool,
    key: &[u8],
    iv: &[u8],
    aad: &[u8],
    data: &[u8],
    tag_len: usize,
) -> Result<Vec<u8>, &'static str> {
    if iv.is_empty() || iv.len() > c_int::MAX as usize || !(4..=16).contains(&tag_len) {
        return Err("");
    }
    ensure_init();
    // SAFETY: BoringSSL `EVP_aes_*_gcm` return static cipher descriptors.
    let cipher = unsafe {
        match key.len() {
            16 => btls_sys::EVP_aes_128_gcm(),
            24 => btls_sys::EVP_aes_192_gcm(),
            32 => btls_sys::EVP_aes_256_gcm(),
            _ => return Err("AES key must be 128, 192, or 256 bits"),
        }
    };
    let (input, tag_opt) = if encrypt {
        (data, None)
    } else {
        if data.len() < tag_len {
            return Err("");
        }
        let (ct, tag) = data.split_at(data.len() - tag_len);
        (ct, Some(tag))
    };
    let ctx = EvpCipherCtx::from_ptr(unsafe { btls_sys::EVP_CIPHER_CTX_new() }).ok_or("")?;
    let enc_flag = c_int::from(encrypt);
    let mut out = vec![0u8; input.len() + if encrypt { tag_len } else { 0 }];
    // SAFETY: `ctx` is owned; `out` has capacity for ciphertext (+ tag when encrypting).
    unsafe {
        check_ok(btls_sys::EVP_CipherInit_ex(
            ctx.as_ptr(),
            cipher,
            ptr::null_mut(),
            ptr::null(),
            ptr::null(),
            enc_flag,
        ))
        .ok_or("")?;
        check_ok(btls_sys::EVP_CIPHER_CTX_ctrl(
            ctx.as_ptr(),
            btls_sys::EVP_CTRL_GCM_SET_IVLEN,
            iv.len() as c_int,
            ptr::null_mut(),
        ))
        .ok_or("")?;
        check_ok(btls_sys::EVP_CipherInit_ex(
            ctx.as_ptr(),
            ptr::null(),
            ptr::null_mut(),
            key.as_ptr(),
            iv.as_ptr(),
            enc_flag,
        ))
        .ok_or("")?;
        evp_cipher_chunks(ctx.as_ptr(), None, aad).ok_or("")?;
        let mut written =
            evp_cipher_chunks(ctx.as_ptr(), Some(&mut out[..input.len()]), input).ok_or("")?;
        if let Some(tag) = tag_opt {
            let mut tag_buf = [0u8; 16];
            tag_buf[..tag_len].copy_from_slice(tag);
            check_ok(btls_sys::EVP_CIPHER_CTX_ctrl(
                ctx.as_ptr(),
                btls_sys::EVP_CTRL_GCM_SET_TAG,
                tag_len as c_int,
                tag_buf.as_mut_ptr().cast(),
            ))
            .ok_or("")?;
        }
        let mut final_len: c_int = 0;
        check_ok(btls_sys::EVP_CipherFinal_ex(
            ctx.as_ptr(),
            out.as_mut_ptr().add(written),
            &mut final_len,
        ))
        .ok_or("")?;
        written += final_len as usize;
        if encrypt {
            if written != input.len() {
                return Err("");
            }
            check_ok(btls_sys::EVP_CIPHER_CTX_ctrl(
                ctx.as_ptr(),
                btls_sys::EVP_CTRL_GCM_GET_TAG,
                tag_len as c_int,
                out.as_mut_ptr().add(written).cast(),
            ))
            .ok_or("")?;
        } else {
            out.truncate(written);
        }
    }
    Ok(out)
}

/// AES-CBC with PKCS#7 padding and 16-byte IV.
pub fn aes_cbc(encrypt: bool, key: &[u8], iv: &[u8], data: &[u8]) -> Result<Vec<u8>, &'static str> {
    if iv.len() != 16 {
        return Err("AES-CBC requires a 16-byte IV");
    }
    ensure_init();
    // SAFETY: BoringSSL `EVP_aes_*_cbc` return static cipher descriptors.
    let cipher = unsafe {
        match key.len() {
            16 => btls_sys::EVP_aes_128_cbc(),
            24 => btls_sys::EVP_aes_192_cbc(),
            32 => btls_sys::EVP_aes_256_cbc(),
            _ => return Err("AES-CBC key must be 128, 192, or 256 bits"),
        }
    };
    if !encrypt && (data.is_empty() || !data.len().is_multiple_of(16)) {
        return Err("");
    }
    let ctx = EvpCipherCtx::from_ptr(unsafe { btls_sys::EVP_CIPHER_CTX_new() }).ok_or("")?;
    let mut out = vec![0u8; data.len() + 16];
    // SAFETY: `out` has capacity `data.len() + 16` (worst case for PKCS#7 padding).
    unsafe {
        check_ok(btls_sys::EVP_CipherInit_ex(
            ctx.as_ptr(),
            cipher,
            ptr::null_mut(),
            key.as_ptr(),
            iv.as_ptr(),
            c_int::from(encrypt),
        ))
        .ok_or("")?;
        let mut written = evp_cipher_chunks(ctx.as_ptr(), Some(&mut out), data).ok_or("")?;
        let mut final_len: c_int = 0;
        check_ok(btls_sys::EVP_CipherFinal_ex(
            ctx.as_ptr(),
            out.as_mut_ptr().add(written),
            &mut final_len,
        ))
        .ok_or("")?;
        written += final_len as usize;
        out.truncate(written);
    }
    Ok(out)
}

/// RFC 3394 AES-KW wrap / unwrap.
pub(crate) fn bssl_aes_kw(encrypt: bool, key: &[u8], data: &[u8]) -> Result<Vec<u8>, &'static str> {
    if data.is_empty()
        || !data.len().is_multiple_of(8)
        || data.len() < 16
        || data.len() > (c_int::MAX as usize) - 8
    {
        return Err("");
    }
    if !matches!(key.len(), 16 | 24 | 32) {
        return Err("AES-KW key must be 128, 192, or 256 bits");
    }
    if encrypt {
        let ek = AesEncryptKey::new(key).ok_or("")?;
        let mut out = vec![0u8; data.len() + 8];
        // SAFETY: `out` has length `data.len() + 8`; null `iv` selects RFC 3394 default IV.
        let n = unsafe {
            btls_sys::AES_wrap_key(
                &ek.0,
                ptr::null(),
                out.as_mut_ptr(),
                data.as_ptr(),
                data.len(),
            )
        };
        if n < 0 || n as usize != out.len() {
            clear_err();
            return Err("");
        }
        Ok(out)
    } else {
        if data.len() < 24 {
            return Err("");
        }
        let dk = AesDecryptKey::new(key).ok_or("")?;
        let mut out = vec![0u8; data.len() - 8];
        // SAFETY: `out` has length `data.len() - 8`; null `iv` verifies RFC 3394 default IV.
        let n = unsafe {
            btls_sys::AES_unwrap_key(
                &dk.0,
                ptr::null(),
                out.as_mut_ptr(),
                data.as_ptr(),
                data.len(),
            )
        };
        if n < 0 || n as usize != out.len() {
            clear_err();
            return Err("");
        }
        Ok(out)
    }
}

// ============================================================================
// X25519 (shared by ed25519.rs and crypto_pq_kem.rs)
// ============================================================================

pub(crate) fn x25519_public(secret: &[u8; 32]) -> [u8; 32] {
    ensure_init();
    let mut out = [0u8; 32];
    // SAFETY: both buffers are exact 32-byte arrays; BoringSSL clamps per RFC 7748.
    unsafe { btls_sys::X25519_public_from_private(out.as_mut_ptr(), secret.as_ptr()) };
    out
}

/// Returns `None` if the shared secret is all zeros (small-order peer point).
pub(crate) fn x25519_derive(secret: &[u8; 32], peer_public: &[u8; 32]) -> Option<[u8; 32]> {
    ensure_init();
    let mut shared = [0u8; 32];
    // SAFETY: all three buffers are exact 32-byte arrays.
    let ok =
        unsafe { btls_sys::X25519(shared.as_mut_ptr(), secret.as_ptr(), peer_public.as_ptr()) };
    if ok != 1 || shared.iter().all(|&b| b == 0) {
        return None;
    }
    Some(shared)
}

// ============================================================================
// NIST Elliptic Curves: P-256 / P-384 / P-521 (shared by ecdsa.rs & crypto_pq_kem.rs)
// ============================================================================

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum EcCurve {
    P256,
    P384,
    P521,
}

impl EcCurve {
    pub(crate) fn from_name(name: &str) -> Option<Self> {
        match name {
            "P-256" => Some(Self::P256),
            "P-384" => Some(Self::P384),
            "P-521" => Some(Self::P521),
            _ => None,
        }
    }

    pub(crate) fn from_nid(nid: c_int) -> Option<Self> {
        match nid {
            btls_sys::NID_X9_62_prime256v1 => Some(Self::P256),
            btls_sys::NID_secp384r1 => Some(Self::P384),
            btls_sys::NID_secp521r1 => Some(Self::P521),
            _ => None,
        }
    }

    pub(crate) fn nid(self) -> c_int {
        match self {
            Self::P256 => btls_sys::NID_X9_62_prime256v1,
            Self::P384 => btls_sys::NID_secp384r1,
            Self::P521 => btls_sys::NID_secp521r1,
        }
    }

    pub(crate) fn coord_len(self) -> usize {
        match self {
            Self::P256 => 32,
            Self::P384 => 48,
            Self::P521 => 66,
        }
    }
}

unsafe fn ec_parse_non_infinity_point(
    group: *const btls_sys::EC_GROUP,
    bytes: &[u8],
) -> Option<EcPoint> {
    if !bytes.first().is_some_and(|&b| matches!(b, 2..=4)) {
        return None;
    }
    let pt = EcPoint::new(group)?;
    // SAFETY: caller provides a valid `EC_GROUP`; `bytes` matches its length.
    unsafe {
        check_ok(btls_sys::EC_POINT_oct2point(
            group,
            pt.as_ptr(),
            bytes.as_ptr(),
            bytes.len(),
            ptr::null_mut(),
        ))?;
        if btls_sys::EC_POINT_is_at_infinity(group, pt.as_const()) != 0
            || btls_sys::EC_POINT_is_on_curve(group, pt.as_const(), ptr::null_mut()) != 1
        {
            clear_err();
            return None;
        }
    }
    Some(pt)
}

unsafe fn ec_point_to_oct_uncompressed(
    group: *const btls_sys::EC_GROUP,
    pt: *const btls_sys::EC_POINT,
    curve: EcCurve,
) -> Option<Vec<u8>> {
    let out_len = 1 + 2 * curve.coord_len();
    let mut out = vec![0u8; out_len];
    // SAFETY: caller provides valid `group` and `pt`; `out` has exact uncompressed length.
    let n = unsafe {
        btls_sys::EC_POINT_point2oct(
            group,
            pt,
            btls_sys::point_conversion_form_t::POINT_CONVERSION_UNCOMPRESSED,
            out.as_mut_ptr(),
            out.len(),
            ptr::null_mut(),
        )
    };
    if n != out_len {
        clear_err();
        return None;
    }
    Some(out)
}

/// Parse a SEC1 point (compressed or uncompressed) on `curve` and return its
/// uncompressed SEC1 encoding (`1 + 2 * coord_len` bytes).
pub(crate) fn ec_point_to_uncompressed(curve: EcCurve, point_bytes: &[u8]) -> Option<Vec<u8>> {
    let group = EcGroup::by_nid(curve.nid())?;
    // SAFETY: `group` is owned and valid.
    unsafe {
        let pt = ec_parse_non_infinity_point(group.as_const(), point_bytes)?;
        ec_point_to_oct_uncompressed(group.as_const(), pt.as_const(), curve)
    }
}

/// Build an `EcKey` with private scalar `scalar` (`1 <= scalar < order`) and
/// its derived public point `scalar * G`.
pub(crate) fn ec_key_from_scalar(curve: EcCurve, scalar: &[u8]) -> Option<EcKey> {
    if scalar.len() != curve.coord_len() {
        return None;
    }
    let key = EcKey::by_nid(curve.nid())?;
    let d = BigNum::from_be_bytes(scalar)?;
    // SAFETY: `key` has its built-in group set; `d` is valid.
    unsafe {
        let group = btls_sys::EC_KEY_get0_group(key.as_const());
        let order = btls_sys::EC_GROUP_get0_order(group);
        if d.is_zero() || btls_sys::BN_cmp(d.as_const(), order) >= 0 {
            return None;
        }
        let pt = EcPoint::new(group)?;
        check_ok(btls_sys::EC_POINT_mul(
            group,
            pt.as_ptr(),
            d.as_const(),
            ptr::null(),
            ptr::null(),
            ptr::null_mut(),
        ))?;
        check_ok(btls_sys::EC_KEY_set_private_key(key.as_ptr(), d.as_const()))?;
        check_ok(btls_sys::EC_KEY_set_public_key(key.as_ptr(), pt.as_const()))?;
        check_ok(btls_sys::EC_KEY_check_key(key.as_const()))?;
    }
    Some(key)
}

/// Build a public-only `EcKey` from a SEC1 point (compressed or uncompressed).
pub(crate) fn ec_key_from_sec1_public(curve: EcCurve, point_bytes: &[u8]) -> Option<EcKey> {
    let key = EcKey::by_nid(curve.nid())?;
    // SAFETY: `key` has its built-in group set.
    unsafe {
        let group = btls_sys::EC_KEY_get0_group(key.as_const());
        let pt = ec_parse_non_infinity_point(group, point_bytes)?;
        check_ok(btls_sys::EC_KEY_set_public_key(key.as_ptr(), pt.as_const()))?;
        check_ok(btls_sys::EC_KEY_check_key(key.as_const()))?;
    }
    Some(key)
}

pub(crate) fn ec_key_generate(curve: EcCurve) -> Option<EcKey> {
    let key = EcKey::by_nid(curve.nid())?;
    // SAFETY: `key` has a valid curve group set.
    check_ok(unsafe { btls_sys::EC_KEY_generate_key(key.as_ptr()) })?;
    Some(key)
}

pub(crate) fn ec_key_uncompressed_sec1(key: &EcKey, curve: EcCurve) -> Option<Vec<u8>> {
    // SAFETY: `key` is a valid `EC_KEY`.
    unsafe {
        let group = btls_sys::EC_KEY_get0_group(key.as_const());
        let pt = btls_sys::EC_KEY_get0_public_key(key.as_const());
        if group.is_null() || pt.is_null() {
            return None;
        }
        ec_point_to_oct_uncompressed(group, pt, curve)
    }
}

pub(crate) fn ec_key_scalar_padded(key: &EcKey, curve: EcCurve) -> Option<Vec<u8>> {
    // SAFETY: `EC_KEY_get0_private_key` returns a borrowed `BIGNUM` owned by `key`.
    unsafe {
        bn_to_be_padded(
            btls_sys::EC_KEY_get0_private_key(key.as_const()),
            curve.coord_len(),
        )
    }
}

pub(crate) fn ec_key_marshal_spki(key: &EcKey) -> Option<Vec<u8>> {
    EvpPkey::from_ec_key(key)?.marshal_spki()
}

pub(crate) fn ec_key_marshal_pkcs8(key: &EcKey) -> Option<Vec<u8>> {
    // Clear `EC_PKEY_NO_PUBKEY` so exported PKCS#8 always carries the public key.
    // SAFETY: `key` is valid.
    unsafe { btls_sys::EC_KEY_set_enc_flags(key.as_ptr(), 0) };
    EvpPkey::from_ec_key(key)?.marshal_pkcs8()
}

pub(crate) fn ecdsa_sign_p1363(key: &EcKey, prehash: &[u8]) -> Option<Vec<u8>> {
    // SAFETY: `key` is a valid private `EC_KEY`.
    let sig_len = unsafe { btls_sys::ECDSA_size_p1363(key.as_const()) };
    if sig_len == 0 {
        return None;
    }
    let mut sig = vec![0u8; sig_len];
    let mut out_len: usize = 0;
    // SAFETY: `sig` has exact length `sig_len`; `prehash` matches its length.
    check_ok(unsafe {
        btls_sys::ECDSA_sign_p1363(
            prehash.as_ptr(),
            prehash.len(),
            sig.as_mut_ptr(),
            &mut out_len,
            sig.len(),
            key.as_const(),
        )
    })?;
    (out_len == sig_len).then_some(sig)
}

pub(crate) fn ecdsa_verify_p1363(key: &EcKey, prehash: &[u8], signature: &[u8]) -> bool {
    // SAFETY: `key` is a valid public `EC_KEY`; buffers match their lengths.
    check_ok(unsafe {
        btls_sys::ECDSA_verify_p1363(
            prehash.as_ptr(),
            prehash.len(),
            signature.as_ptr(),
            signature.len(),
            key.as_const(),
        )
    })
    .is_some()
}

/// Raw ECDH x-coordinate derivation (`32` for P-256, `48` for P-384, `66` for P-521).
pub(crate) fn ecdh_derive_raw(curve: EcCurve, scalar: &[u8], peer_sec1: &[u8]) -> Option<Vec<u8>> {
    let priv_key = ec_key_from_scalar(curve, scalar)?;
    let coord_len = curve.coord_len();
    let mut out = vec![0u8; coord_len];
    // SAFETY: `group` comes from `priv_key`; `peer_pt` is parsed on the same group.
    unsafe {
        let group = btls_sys::EC_KEY_get0_group(priv_key.as_const());
        let peer_pt = ec_parse_non_infinity_point(group, peer_sec1)?;
        let n = btls_sys::ECDH_compute_key(
            out.as_mut_ptr().cast(),
            out.len(),
            peer_pt.as_const(),
            priv_key.as_const(),
            None,
        );
        if n < 0 || n as usize != coord_len {
            cleanse_bytes(&mut out);
            clear_err();
            return None;
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }

    #[test]
    fn sha512_224_and_256_nist_fips180_4_vectors() {
        assert_eq!(
            hex(&sha512_224(b"")),
            "6ed0dd02806fa89e25de060c19d3ac86cabb87d6a0ddd05c333b84f4"
        );
        assert_eq!(
            hex(&sha512_224(b"abc")),
            "4634270f707b6a54daae7530460842e20e37ed265ceee9a43e8924aa"
        );
        assert_eq!(
            hex(&sha512_224(
                b"abcdefghbcdefghicdefghijdefghijkefghijklfghijklmghijklmnhijklmnoijklmnopjklmnopqklmnopqrlmnopqrsmnopqrstnopqrstu"
            )),
            "23fec5bb94d60b23308192640b0c453335d664734fe40e7268674af9"
        );
        assert_eq!(
            hex(&sha512_256(b"abc")),
            "53048e2681941ef99b2e29b76b4c7dabe4c2d0c634fc6d46e0e2f13107e7af23"
        );
    }

    #[test]
    fn aes_gcm_non_96bit_iv_and_truncated_tags() {
        let key = [0x42u8; 16];
        for iv_len in [1usize, 8, 12, 16, 64] {
            let iv = vec![0x11u8; iv_len];
            for tag_len in [4usize, 8, 12, 13, 14, 15, 16] {
                let ct = bssl_aes_gcm(true, &key, &iv, b"aad", b"hello world", tag_len).unwrap();
                assert_eq!(ct.len(), 11 + tag_len);
                let pt = bssl_aes_gcm(false, &key, &iv, b"aad", &ct, tag_len).unwrap();
                assert_eq!(pt, b"hello world");
                let mut bad = ct.clone();
                bad[0] ^= 1;
                assert!(bssl_aes_gcm(false, &key, &iv, b"aad", &bad, tag_len).is_err());
            }
        }
        let ct = bssl_aes_gcm(true, &key, &[0u8; 12], b"", b"", 16).unwrap();
        assert_eq!(ct.len(), 16);
        assert_eq!(
            bssl_aes_gcm(false, &key, &[0u8; 12], b"", &ct, 16).unwrap(),
            b""
        );
    }

    #[test]
    fn hkdf_and_pbkdf2_empty_edge_cases() {
        assert_eq!(hkdf("SHA-256", b"", b"", b"", 0).unwrap(), b"");
        assert_eq!(hkdf("SHA-256", b"ikm", b"", b"", 32).unwrap().len(), 32);
        assert!(hkdf("SHA-256", b"ikm", b"salt", b"info", 8160).is_ok());
        assert!(hkdf("SHA-256", b"ikm", b"salt", b"info", 8161).is_err());
        assert_eq!(pbkdf2_hmac("SHA-256", b"", b"", 1, 0).unwrap(), b"");
        assert_eq!(pbkdf2_hmac("SHA-256", b"", b"", 1, 16).unwrap().len(), 16);
    }

    #[test]
    fn cleanse_helpers_and_openssl_malloc_oom_clear_err() {
        let mut empty: [u8; 0] = [];
        cleanse_bytes(&mut empty);

        let mut secret = [0xA5u8; 64];
        cleanse_bytes(&mut secret);
        assert!(secret.iter().all(|&b| b == 0));

        let mut pod = [0x5Au64; 4];
        // SAFETY: `[u64; 4]` accepts all-zero bit pattern.
        unsafe { cleanse_struct(&mut pod) };
        assert_eq!(pod, [0u64; 4]);

        // OOM allocation failure returns None and clears BoringSSL's error queue.
        assert!(OpenSslBuf::alloc(usize::MAX).is_none());
        // SAFETY: `ERR_peek_error` reads the current thread's BoringSSL error queue.
        assert_eq!(unsafe { btls_sys::ERR_peek_error() }, 0);
    }
}
