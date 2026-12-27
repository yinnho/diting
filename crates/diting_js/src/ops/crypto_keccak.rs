//! Pure-Rust Keccak-p[1600] sponge and WebCrypto Modern Algorithms built on it:
//! - SHA3-256, SHA3-384, SHA3-512 (FIPS 202)
//! - SHAKE128, SHAKE256 (FIPS 202 — also shared with ML-KEM-512 & ML-DSA)
//! - cSHAKE128, cSHAKE256 (NIST SP 800-185)
//! - KMAC128, KMAC256 (NIST SP 800-185)
//! - TurboSHAKE128, TurboSHAKE256 (RFC 9861)
//! - KT128, KT256 / KangarooTwelve (RFC 9861)

use diting_ops::diting_op;

use super::crypto_secret::crypto_err;

const RC: [u64; 24] = [
    0x0000000000000001,
    0x0000000000008082,
    0x800000000000808a,
    0x8000000080008000,
    0x000000000000808b,
    0x0000000080000001,
    0x8000000080008081,
    0x8000000000008009,
    0x000000000000008a,
    0x0000000000000088,
    0x0000000080008009,
    0x000000008000000a,
    0x000000008000808b,
    0x800000000000008b,
    0x8000000000008089,
    0x8000000000008003,
    0x8000000000008002,
    0x8000000000000080,
    0x000000000000800a,
    0x800000008000000a,
    0x8000000080008081,
    0x8000000000008080,
    0x0000000080000001,
    0x8000000080008008,
];

const RHO: [u32; 24] = [
    1, 3, 6, 10, 15, 21, 28, 36, 45, 55, 2, 14, 27, 41, 56, 8, 25, 43, 62, 18, 39, 61, 20, 44,
];

const PI: [usize; 24] = [
    10, 7, 11, 17, 18, 3, 5, 16, 8, 21, 24, 4, 15, 23, 19, 13, 12, 2, 20, 14, 22, 9, 6, 1,
];

/// Keccak-p[1600, rounds] where `rounds` is 24 (Keccak-f[1600]) or 12 (TurboSHAKE).
#[inline]
pub(crate) fn keccak_p(state: &mut [u64; 25], rounds: usize) {
    let start = 24 - rounds;
    for &rc in &RC[start..24] {
        // Theta
        let mut c = [0u64; 5];
        for x in 0..5 {
            c[x] = state[x] ^ state[x + 5] ^ state[x + 10] ^ state[x + 15] ^ state[x + 20];
        }
        for x in 0..5 {
            let d = c[(x + 4) % 5] ^ c[(x + 1) % 5].rotate_left(1);
            for y in 0..5 {
                state[x + 5 * y] ^= d;
            }
        }
        // Rho and Pi
        let mut cur = state[1];
        for i in 0..24 {
            let j = PI[i];
            let tmp = state[j];
            state[j] = cur.rotate_left(RHO[i]);
            cur = tmp;
        }
        // Chi
        for y in (0..25).step_by(5) {
            let t = [
                state[y],
                state[y + 1],
                state[y + 2],
                state[y + 3],
                state[y + 4],
            ];
            for x in 0..5 {
                state[y + x] = t[x] ^ ((!t[(x + 1) % 5]) & t[(x + 2) % 5]);
            }
        }
        // Iota
        state[0] ^= rc;
    }
}

#[derive(Clone)]
pub(crate) struct KeccakSponge {
    state: [u64; 25],
    rate: usize,
    pos: usize,
    rounds: usize,
    finalized: bool,
}

impl KeccakSponge {
    pub(crate) fn new(rate: usize, rounds: usize) -> Self {
        Self {
            state: [0u64; 25],
            rate,
            pos: 0,
            rounds,
            finalized: false,
        }
    }

    pub(crate) fn absorb(&mut self, mut data: &[u8]) {
        debug_assert!(!self.finalized);
        while !data.is_empty() {
            let take = (self.rate - self.pos).min(data.len());
            for &b in &data[..take] {
                self.state[self.pos / 8] ^= (b as u64) << ((self.pos % 8) * 8);
                self.pos += 1;
            }
            data = &data[take..];
            if self.pos == self.rate {
                keccak_p(&mut self.state, self.rounds);
                self.pos = 0;
            }
        }
    }

    pub(crate) fn absorb_byte(&mut self, b: u8) {
        self.absorb(&[b]);
    }

    pub(crate) fn absorb_zeros(&mut self, mut n: usize) {
        while n > 0 {
            let take = (self.rate - self.pos).min(n);
            self.pos += take;
            n -= take;
            if self.pos == self.rate {
                keccak_p(&mut self.state, self.rounds);
                self.pos = 0;
            }
        }
    }

    pub(crate) fn pad_and_finalize(&mut self, domain_sep: u8) {
        debug_assert!(!self.finalized);
        self.state[self.pos / 8] ^= (domain_sep as u64) << ((self.pos % 8) * 8);
        let last = self.rate - 1;
        self.state[last / 8] ^= 0x80u64 << ((last % 8) * 8);
        keccak_p(&mut self.state, self.rounds);
        self.pos = 0;
        self.finalized = true;
    }

    pub(crate) fn squeeze_into(&mut self, mut out: &mut [u8]) {
        debug_assert!(self.finalized);
        while !out.is_empty() {
            if self.pos == self.rate {
                keccak_p(&mut self.state, self.rounds);
                self.pos = 0;
            }
            let take = (self.rate - self.pos).min(out.len());
            for dst in &mut out[..take] {
                *dst = ((self.state[self.pos / 8] >> ((self.pos % 8) * 8)) & 0xFF) as u8;
                self.pos += 1;
            }
            out = &mut out[take..];
        }
    }

    pub(crate) fn squeeze(mut self, out_len: usize) -> Vec<u8> {
        let mut out = vec![0u8; out_len];
        self.squeeze_into(&mut out);
        out
    }
}

pub(crate) fn sha3_256(data: &[u8]) -> [u8; 32] {
    let mut s = KeccakSponge::new(136, 24);
    s.absorb(data);
    s.pad_and_finalize(0x06);
    let mut out = [0u8; 32];
    s.squeeze_into(&mut out);
    out
}

pub(crate) fn sha3_384(data: &[u8]) -> [u8; 48] {
    let mut s = KeccakSponge::new(104, 24);
    s.absorb(data);
    s.pad_and_finalize(0x06);
    let mut out = [0u8; 48];
    s.squeeze_into(&mut out);
    out
}

pub(crate) fn sha3_512(data: &[u8]) -> [u8; 64] {
    let mut s = KeccakSponge::new(72, 24);
    s.absorb(data);
    s.pad_and_finalize(0x06);
    let mut out = [0u8; 64];
    s.squeeze_into(&mut out);
    out
}

pub(crate) fn shake128_sponge(data: &[u8]) -> KeccakSponge {
    let mut s = KeccakSponge::new(168, 24);
    s.absorb(data);
    s.pad_and_finalize(0x1F);
    s
}

pub(crate) fn shake256_sponge(data: &[u8]) -> KeccakSponge {
    let mut s = KeccakSponge::new(136, 24);
    s.absorb(data);
    s.pad_and_finalize(0x1F);
    s
}

pub(crate) fn shake256(data: &[u8], out_len: usize) -> Vec<u8> {
    shake256_sponge(data).squeeze(out_len)
}

/// SP 800-185 `left_encode(x)` (always at least 2 bytes: `[len, bytes...]`).
fn left_encode(x: u64) -> Vec<u8> {
    if x == 0 {
        return vec![1, 0];
    }
    let be = x.to_be_bytes();
    let first = be.iter().position(|&b| b != 0).unwrap_or(7);
    let n = 8 - first;
    let mut out = Vec::with_capacity(n + 1);
    out.push(n as u8);
    out.extend_from_slice(&be[first..]);
    out
}

/// SP 800-185 `right_encode(x)` (always at least 2 bytes: `[bytes..., len]`).
fn right_encode(x: u64) -> Vec<u8> {
    if x == 0 {
        return vec![0, 1];
    }
    let be = x.to_be_bytes();
    let first = be.iter().position(|&b| b != 0).unwrap_or(7);
    let n = 8 - first;
    let mut out = Vec::with_capacity(n + 1);
    out.extend_from_slice(&be[first..]);
    out.push(n as u8);
    out
}

/// RFC 9861 §2.2 `length_encode(x)` (`[0]` for 0, else `[big-endian bytes..., len]`).
fn kt_length_encode(x: u64) -> Vec<u8> {
    if x == 0 {
        return vec![0];
    }
    let be = x.to_be_bytes();
    let first = be.iter().position(|&b| b != 0).unwrap_or(7);
    let n = 8 - first;
    let mut out = Vec::with_capacity(n + 1);
    out.extend_from_slice(&be[first..]);
    out.push(n as u8);
    out
}

fn absorb_encode_string(sponge: &mut KeccakSponge, s: &[u8], count: &mut usize) {
    let le = left_encode((s.len() as u64) * 8);
    sponge.absorb(&le);
    sponge.absorb(s);
    *count += le.len() + s.len();
}

fn absorb_bytepad_pair(sponge: &mut KeccakSponge, rate: usize, a: &[u8], b: Option<&[u8]>) {
    let w_enc = left_encode(rate as u64);
    let mut written = w_enc.len();
    sponge.absorb(&w_enc);
    absorb_encode_string(sponge, a, &mut written);
    if let Some(second) = b {
        absorb_encode_string(sponge, second, &mut written);
    }
    let rem = written % rate;
    if rem != 0 {
        sponge.absorb_zeros(rate - rem);
    }
}

pub(crate) fn cshake(
    bits: usize,
    data: &[u8],
    function_name: &[u8],
    customization: &[u8],
    out_bytes: usize,
) -> Vec<u8> {
    let rate = if bits == 128 { 168 } else { 136 };
    let mut s = KeccakSponge::new(rate, 24);
    if function_name.is_empty() && customization.is_empty() {
        s.absorb(data);
        s.pad_and_finalize(0x1F);
    } else {
        absorb_bytepad_pair(&mut s, rate, function_name, Some(customization));
        s.absorb(data);
        s.pad_and_finalize(0x04);
    }
    s.squeeze(out_bytes)
}

pub(crate) fn kmac(
    bits: usize,
    key: &[u8],
    data: &[u8],
    customization: &[u8],
    out_bits: u64,
) -> Vec<u8> {
    let rate = if bits == 128 { 168 } else { 136 };
    let mut s = KeccakSponge::new(rate, 24);
    absorb_bytepad_pair(&mut s, rate, b"KMAC", Some(customization));
    absorb_bytepad_pair(&mut s, rate, key, None);
    s.absorb(data);
    let re = right_encode(out_bits);
    s.absorb(&re);
    s.pad_and_finalize(0x04);
    let out_bytes = (out_bits as usize).div_ceil(8);
    let mut out = s.squeeze(out_bytes);
    let rem = (out_bits % 8) as usize;
    if rem != 0 && !out.is_empty() {
        // SP 800-185 truncates bits in LSB-first order within the final byte.
        let last = out.len() - 1;
        out[last] &= (1u8 << rem) - 1;
    }
    out
}

pub(crate) fn turboshake(bits: usize, data: &[u8], domain_sep: u8, out_bytes: usize) -> Vec<u8> {
    let rate = if bits == 128 { 168 } else { 136 };
    let mut s = KeccakSponge::new(rate, 12);
    s.absorb(data);
    s.pad_and_finalize(domain_sep);
    s.squeeze(out_bytes)
}

pub(crate) fn kangarootwelve(
    bits: usize,
    data: &[u8],
    customization: &[u8],
    out_bytes: usize,
) -> Vec<u8> {
    const CHUNK: usize = 8192;
    let rate = if bits == 128 { 168 } else { 136 };
    let cv_len = if bits == 128 { 32 } else { 64 };
    let c_len_enc = kt_length_encode(customization.len() as u64);
    let total_len = data.len() + customization.len() + c_len_enc.len();

    if total_len <= CHUNK {
        let mut s = KeccakSponge::new(rate, 12);
        s.absorb(data);
        s.absorb(customization);
        s.absorb(&c_len_enc);
        s.pad_and_finalize(0x07);
        return s.squeeze(out_bytes);
    }

    // Stream S = data || customization || c_len_enc in 8192-byte chunks without
    // copying large inputs into a temporary buffer.
    let slices: [&[u8]; 3] = [data, customization, &c_len_enc];
    let mut si = 0usize;
    let mut soff = 0usize;
    let mut feed_chunk = |sponge: &mut KeccakSponge, mut want: usize| -> usize {
        let mut fed = 0usize;
        while want > 0 && si < slices.len() {
            let avail = slices[si].len() - soff;
            if avail == 0 {
                si += 1;
                soff = 0;
                continue;
            }
            let take = avail.min(want);
            sponge.absorb(&slices[si][soff..soff + take]);
            soff += take;
            want -= take;
            fed += take;
        }
        fed
    };

    let mut root = KeccakSponge::new(rate, 12);
    let _ = feed_chunk(&mut root, CHUNK);
    root.absorb(&[0x03, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00]);

    let mut leaf_count: u64 = 0;
    let mut remaining = total_len - CHUNK;
    let mut cv = [0u8; 64];
    while remaining > 0 {
        let take = remaining.min(CHUNK);
        let mut leaf = KeccakSponge::new(rate, 12);
        let _ = feed_chunk(&mut leaf, take);
        leaf.pad_and_finalize(0x0B);
        leaf.squeeze_into(&mut cv[..cv_len]);
        root.absorb(&cv[..cv_len]);
        remaining -= take;
        leaf_count += 1;
    }

    let n_enc = kt_length_encode(leaf_count);
    root.absorb(&n_enc);
    root.absorb(&[0xFF, 0xFF]);
    root.pad_and_finalize(0x06);
    root.squeeze(out_bytes)
}

/// Unified op for cSHAKE128, cSHAKE256, TurboSHAKE128, TurboSHAKE256, KT128, KT256.
/// `alg`: canonical name; `param1`: functionName (cSHAKE) or empty;
/// `param2`: customization (cSHAKE/KT) or empty; `domain_sep`: TurboSHAKE D (default 0x1F);
/// `out_bits`: output length in bits (must be multiple of 8).
#[diting_op]
#[buffer]
pub(crate) fn op_subtle_xof_digest(
    #[string] alg: &str,
    #[buffer] data: &[u8],
    #[buffer] param1: &[u8],
    #[buffer] param2: &[u8],
    domain_sep: u32,
    out_bits: u32,
) -> Result<Vec<u8>, diting_runtime::JsErrorBox> {
    if !out_bits.is_multiple_of(8) {
        return Err(crypto_err("outputLength must be a multiple of 8 bits"));
    }
    let out_bytes = (out_bits / 8) as usize;
    Ok(match alg {
        "CSHAKE128" | "cSHAKE128" => cshake(128, data, param1, param2, out_bytes),
        "CSHAKE256" | "cSHAKE256" => cshake(256, data, param1, param2, out_bytes),
        "TURBOSHAKE128" | "TurboSHAKE128" => {
            if !(1..=0x7F).contains(&domain_sep) {
                return Err(crypto_err("domainSeparation must be in [0x01, 0x7F]"));
            }
            turboshake(128, data, domain_sep as u8, out_bytes)
        }
        "TURBOSHAKE256" | "TurboSHAKE256" => {
            if !(1..=0x7F).contains(&domain_sep) {
                return Err(crypto_err("domainSeparation must be in [0x01, 0x7F]"));
            }
            turboshake(256, data, domain_sep as u8, out_bytes)
        }
        "KT128" => kangarootwelve(128, data, param2, out_bytes),
        "KT256" => kangarootwelve(256, data, param2, out_bytes),
        _ => return Err(crypto_err(format!("unsupported XOF algorithm: {alg}"))),
    })
}

#[diting_op]
#[buffer]
pub(crate) fn op_subtle_kmac(
    #[string] alg: &str,
    #[buffer] key: &[u8],
    #[buffer] data: &[u8],
    #[buffer] customization: &[u8],
    out_bits: u32,
) -> Result<Vec<u8>, diting_runtime::JsErrorBox> {
    let bits = match alg {
        "KMAC128" => 128,
        "KMAC256" => 256,
        _ => return Err(crypto_err(format!("unsupported KMAC algorithm: {alg}"))),
    };
    Ok(kmac(bits, key, data, customization, u64::from(out_bits)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    fn ptn(n: usize) -> Vec<u8> {
        (0..n).map(|i| (i % 251) as u8).collect()
    }

    #[test]
    fn sha3_and_cshake_empty_vectors() {
        assert_eq!(
            hex(&sha3_256(b"")),
            "a7ffc6f8bf1ed76651c14756a061d662f580ff4de43b49fa82d80a4b80f8434a"
        );
        assert_eq!(
            hex(&sha3_384(b"")),
            "0c63a75b845e4f7d01107d852e4c2485c51a50aaaa94fc61995e71bbee983a2ac3713831264adb47fb6bd1e058d5f004"
        );
        assert_eq!(
            hex(&sha3_512(b"")),
            "a69f73cca23a9ac5c8b567dc185a756e97c982164fe25859e0d1dcc1475c80a615b2123af1f5f94c11e3e9402c3ac558f500199d95b6d3e301758586281dcd26"
        );
        assert_eq!(
            hex(&cshake(128, b"", b"", b"", 32)),
            "7f9c2ba4e88f827d616045507605853ed73b8093f6efbc88eb1a6eacfa66ef26"
        );
        assert_eq!(
            hex(&cshake(256, b"", b"", b"", 32)),
            "46b9dd2b0ba88d13233b3feb743eeb243fcd52ea62b81b82b50c27646ed5762f"
        );
    }

    #[test]
    fn turboshake_and_kangarootwelve_rfc9861_vectors() {
        assert_eq!(
            hex(&turboshake(128, b"", 0x1F, 32)),
            "1e415f1c5983aff2169217277d17bb538cd945a397ddec541f1ce41af2c1b74c"
        );
        assert_eq!(
            hex(&turboshake(128, &[0xff, 0xff, 0xff], 0x01, 32)),
            "bf323f940494e88ee1c540fe660be8a0c93f43d15ec006998462fa994eed5dab"
        );
        let long_ts = turboshake(128, b"", 0x1F, 10032);
        assert_eq!(
            hex(&long_ts[long_ts.len() - 32..]),
            "a3b9b0385900ce761f22aed548e754da10a5242d62e8c658e3f3a923a7555607"
        );
        assert_eq!(
            hex(&kangarootwelve(128, b"", b"", 32)),
            "1ac2d450fc3b4205d19da7bfca1b37513c0803577ac7167f06fe2ce1f0ef39e5"
        );
        assert_eq!(
            hex(&kangarootwelve(128, &ptn(8192), b"", 32)),
            "48f256f6772f9edfb6a8b661ec92dc93b95ebd05a08a17b39ae3490870c926c3"
        );
        assert_eq!(
            hex(&kangarootwelve(128, &ptn(8192), &ptn(8189), 32)),
            "3ed12f70fb05ddb58689510ab3e4d23c6c6033849aa01e1d8c220a297fedcd0b"
        );
        assert_eq!(
            hex(&kangarootwelve(256, &ptn(8192), &ptn(8190), 64)),
            "f4b5908b929ffe01e0f79ec2f21243d41a396b2e7303a6af1d6399cd6c7a0a2dd7c4f607e8277f9c9b1cb4ab9ddc59d4b92d1fc7558441f1832c3279a4241b8b"
        );
    }

    #[test]
    fn kmac_nist_vector() {
        // NIST SP 800-185 / CAVP KMAC128 sample #1
        let key: Vec<u8> = (0x40..0x60).collect();
        let data = [0x00, 0x01, 0x02, 0x03];
        assert_eq!(
            hex(&kmac(128, &key, &data, b"", 256)),
            "e5780b0d3ea6f7d3a429c5706aa43a00fadbd7d49628839e3187243f456ee14e"
        );
    }
}
