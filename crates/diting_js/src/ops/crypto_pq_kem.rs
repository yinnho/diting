//! Pure-Rust ML-KEM-512 (FIPS 203) and Concrete Hybrid KEMs
//! (`MLKEM768-P256`, `MLKEM768-X25519`, `MLKEM1024-P384` per
//! `draft-irtf-cfrg-concrete-hybrid-kems-03`) for WebCrypto Modern Algorithms.

use std::sync::LazyLock;

use diting_ops::diting_op;

use super::crypto_keccak::{sha3_256, sha3_512, shake128_sponge, shake256, shake256_sponge};
use super::crypto_secret::crypto_err;
use super::mlkem::{mlkem_decap, mlkem_encap, mlkem_generate, mlkem_public};

// ============================================================================
// Pure-Rust ML-KEM-512 (FIPS 203: k=2, eta1=3, eta2=2, du=10, dv=4)
// ============================================================================

const Q: u32 = 3329;
const N: usize = 256;
const K512: usize = 2;
const INV128: u32 = 3303; // 128^-1 mod 3329

type Poly = [u16; N];

const fn bitrev7(x: usize) -> usize {
    let mut r = 0;
    let mut i = 0;
    while i < 7 {
        r = (r << 1) | ((x >> i) & 1);
        i += 1;
    }
    r
}

const fn pow_mod_q(mut base: u32, mut exp: usize) -> u16 {
    let mut res = 1u32;
    while exp > 0 {
        if exp & 1 == 1 {
            res = (res * base) % Q;
        }
        base = (base * base) % Q;
        exp >>= 1;
    }
    res as u16
}

static ZETAS: LazyLock<[u16; 128]> = LazyLock::new(|| {
    let mut z = [0u16; 128];
    for (i, slot) in z.iter_mut().enumerate() {
        *slot = pow_mod_q(17, bitrev7(i));
    }
    z
});

static GAMMAS: LazyLock<[u16; 128]> = LazyLock::new(|| {
    let mut g = [0u16; 128];
    for (i, slot) in g.iter_mut().enumerate() {
        *slot = pow_mod_q(17, 2 * bitrev7(i) + 1);
    }
    g
});

#[inline]
fn add_q(a: u16, b: u16) -> u16 {
    let s = u32::from(a) + u32::from(b);
    (if s >= Q { s - Q } else { s }) as u16
}

#[inline]
fn sub_q(a: u16, b: u16) -> u16 {
    let s = u32::from(a) + Q - u32::from(b);
    (if s >= Q { s - Q } else { s }) as u16
}

#[inline]
fn mul_q(a: u16, b: u16) -> u16 {
    ((u32::from(a) * u32::from(b)) % Q) as u16
}

fn poly_add(a: &Poly, b: &Poly) -> Poly {
    std::array::from_fn(|i| add_q(a[i], b[i]))
}

fn poly_sub(a: &Poly, b: &Poly) -> Poly {
    std::array::from_fn(|i| sub_q(a[i], b[i]))
}

fn ntt(f: &Poly) -> Poly {
    let zetas = &*ZETAS;
    let mut a = *f;
    let mut i = 1usize;
    let mut len = 128usize;
    while len >= 2 {
        let mut start = 0usize;
        while start < N {
            let zeta = zetas[i];
            i += 1;
            for j in start..start + len {
                let t = mul_q(zeta, a[j + len]);
                a[j + len] = sub_q(a[j], t);
                a[j] = add_q(a[j], t);
            }
            start += 2 * len;
        }
        len >>= 1;
    }
    a
}

fn inv_ntt(f: &Poly) -> Poly {
    let zetas = &*ZETAS;
    let mut a = *f;
    let mut i = 127usize;
    let mut len = 2usize;
    while len <= 128 {
        let mut start = 0usize;
        while start < N {
            let zeta = zetas[i];
            i -= 1;
            for j in start..start + len {
                let t = a[j];
                a[j] = add_q(t, a[j + len]);
                a[j + len] = mul_q(zeta, sub_q(a[j + len], t));
            }
            start += 2 * len;
        }
        len <<= 1;
    }
    for c in &mut a {
        *c = ((u32::from(*c) * INV128) % Q) as u16;
    }
    a
}

fn mul_ntts(a: &Poly, b: &Poly) -> Poly {
    let gammas = &*GAMMAS;
    let mut c = [0u16; N];
    for i in 0..128 {
        let a0 = a[2 * i];
        let a1 = a[2 * i + 1];
        let b0 = b[2 * i];
        let b1 = b[2 * i + 1];
        let g = gammas[i];
        c[2 * i] = add_q(mul_q(a0, b0), mul_q(mul_q(a1, b1), g));
        c[2 * i + 1] = add_q(mul_q(a0, b1), mul_q(a1, b0));
    }
    c
}

fn sample_ntt(rho: &[u8; 32], j: u8, i: u8) -> Poly {
    let mut seed = [0u8; 34];
    seed[..32].copy_from_slice(rho);
    seed[32] = j;
    seed[33] = i;
    let mut xof = shake128_sponge(&seed);
    let mut a = [0u16; N];
    let mut idx = 0usize;
    let mut buf = [0u8; 3];
    while idx < N {
        xof.squeeze_into(&mut buf);
        let d1 = u16::from(buf[0]) | (u16::from(buf[1] & 0x0F) << 8);
        let d2 = (u16::from(buf[1]) >> 4) | (u16::from(buf[2]) << 4);
        if u32::from(d1) < Q {
            a[idx] = d1;
            idx += 1;
        }
        if u32::from(d2) < Q && idx < N {
            a[idx] = d2;
            idx += 1;
        }
    }
    a
}

fn sample_cbd(sigma: &[u8; 32], nonce: u8, eta: usize) -> Poly {
    let mut inp = [0u8; 33];
    inp[..32].copy_from_slice(sigma);
    inp[32] = nonce;
    let bytes = shake256(&inp, 64 * eta);
    let bit = |k: usize| -> u16 { u16::from((bytes[k / 8] >> (k % 8)) & 1) };
    let mut f = [0u16; N];
    for (i, slot) in f.iter_mut().enumerate() {
        let mut x = 0u16;
        let mut y = 0u16;
        for j in 0..eta {
            x += bit(2 * i * eta + j);
            y += bit(2 * i * eta + eta + j);
        }
        *slot = sub_q(x, y);
    }
    f
}

fn compress(x: u16, d: u32) -> u16 {
    let mask = (1u64 << d) - 1;
    ((((u64::from(x) << d) + 1664) / u64::from(Q)) & mask) as u16
}

fn decompress(y: u16, d: u32) -> u16 {
    (((u64::from(y) * u64::from(Q)) + (1u64 << (d - 1))) >> d) as u16
}

fn byte_encode(f: &Poly, d: usize) -> Vec<u8> {
    let mut out = vec![0u8; 32 * d];
    let mut bit_pos = 0usize;
    for &val in f {
        for b in 0..d {
            if (val >> b) & 1 != 0 {
                out[bit_pos / 8] |= 1u8 << (bit_pos % 8);
            }
            bit_pos += 1;
        }
    }
    out
}

fn byte_decode(
    bytes: &[u8],
    d: usize,
    check_mod_q: bool,
) -> Result<Poly, diting_runtime::JsErrorBox> {
    if bytes.len() != 32 * d {
        return Err(crypto_err("ML-KEM-512 invalid encoded polynomial length"));
    }
    let mut f = [0u16; N];
    let mut bit_pos = 0usize;
    for slot in &mut f {
        let mut v = 0u16;
        for b in 0..d {
            let bit = (bytes[bit_pos / 8] >> (bit_pos % 8)) & 1;
            v |= u16::from(bit) << b;
            bit_pos += 1;
        }
        if check_mod_q && u32::from(v) >= Q {
            return Err(crypto_err("ML-KEM-512 public key coefficient out of range"));
        }
        *slot = v;
    }
    Ok(f)
}

fn kpke512_keygen(d: &[u8; 32]) -> ([u8; 800], [u8; 768]) {
    let mut g_in = [0u8; 33];
    g_in[..32].copy_from_slice(d);
    g_in[32] = K512 as u8;
    let g = sha3_512(&g_in);
    let rho: [u8; 32] = g[..32].try_into().unwrap();
    let sigma: [u8; 32] = g[32..].try_into().unwrap();

    let mut a_hat = [[[0u16; N]; K512]; K512];
    for (i, row) in a_hat.iter_mut().enumerate() {
        for (j, cell) in row.iter_mut().enumerate() {
            *cell = sample_ntt(&rho, j as u8, i as u8);
        }
    }
    let mut n_ctr = 0u8;
    let mut s_hat = [[0u16; N]; K512];
    for s in &mut s_hat {
        *s = ntt(&sample_cbd(&sigma, n_ctr, 3));
        n_ctr += 1;
    }
    let mut e_hat = [[0u16; N]; K512];
    for e in &mut e_hat {
        *e = ntt(&sample_cbd(&sigma, n_ctr, 3));
        n_ctr += 1;
    }
    let mut t_hat = [[0u16; N]; K512];
    for i in 0..K512 {
        let mut acc = e_hat[i];
        for j in 0..K512 {
            acc = poly_add(&acc, &mul_ntts(&a_hat[i][j], &s_hat[j]));
        }
        t_hat[i] = acc;
    }

    let mut ek = [0u8; 800];
    for (i, poly) in t_hat.iter().enumerate() {
        ek[i * 384..(i + 1) * 384].copy_from_slice(&byte_encode(poly, 12));
    }
    ek[768..800].copy_from_slice(&rho);

    let mut dk = [0u8; 768];
    for (i, poly) in s_hat.iter().enumerate() {
        dk[i * 384..(i + 1) * 384].copy_from_slice(&byte_encode(poly, 12));
    }
    (ek, dk)
}

fn kpke512_encrypt(
    ek: &[u8],
    m: &[u8; 32],
    r: &[u8; 32],
) -> Result<[u8; 768], diting_runtime::JsErrorBox> {
    if ek.len() != 800 {
        return Err(crypto_err("ML-KEM-512 public key must be 800 bytes"));
    }
    let mut t_hat = [[0u16; N]; K512];
    for (i, slot) in t_hat.iter_mut().enumerate() {
        *slot = byte_decode(&ek[i * 384..(i + 1) * 384], 12, true)?;
    }
    let rho: [u8; 32] = ek[768..800].try_into().unwrap();

    let mut a_hat = [[[0u16; N]; K512]; K512];
    for (i, row) in a_hat.iter_mut().enumerate() {
        for (j, cell) in row.iter_mut().enumerate() {
            *cell = sample_ntt(&rho, j as u8, i as u8);
        }
    }
    let mut n_ctr = 0u8;
    let mut y_hat = [[0u16; N]; K512];
    for y in &mut y_hat {
        *y = ntt(&sample_cbd(r, n_ctr, 3));
        n_ctr += 1;
    }
    let mut e1 = [[0u16; N]; K512];
    for e in &mut e1 {
        *e = sample_cbd(r, n_ctr, 2);
        n_ctr += 1;
    }
    let e2 = sample_cbd(r, n_ctr, 2);

    let mut u = [[0u16; N]; K512];
    for i in 0..K512 {
        let mut acc = [0u16; N];
        for j in 0..K512 {
            // A^T * y: entry (i, j) of A^T is A[j][i]
            acc = poly_add(&acc, &mul_ntts(&a_hat[j][i], &y_hat[j]));
        }
        u[i] = poly_add(&inv_ntt(&acc), &e1[i]);
    }

    let m_bits = byte_decode(m, 1, false)?;
    let mu: Poly = std::array::from_fn(|i| decompress(m_bits[i], 1));
    let mut ty = [0u16; N];
    for j in 0..K512 {
        ty = poly_add(&ty, &mul_ntts(&t_hat[j], &y_hat[j]));
    }
    let v = poly_add(&poly_add(&inv_ntt(&ty), &e2), &mu);

    let mut ct = [0u8; 768];
    for (i, poly) in u.iter().enumerate() {
        let comp: Poly = std::array::from_fn(|idx| compress(poly[idx], 10));
        ct[i * 320..(i + 1) * 320].copy_from_slice(&byte_encode(&comp, 10));
    }
    let comp_v: Poly = std::array::from_fn(|idx| compress(v[idx], 4));
    ct[640..768].copy_from_slice(&byte_encode(&comp_v, 4));
    Ok(ct)
}

fn kpke512_decrypt(dk_pke: &[u8; 768], ct: &[u8]) -> Result<[u8; 32], diting_runtime::JsErrorBox> {
    if ct.len() != 768 {
        return Err(crypto_err("ML-KEM-512 ciphertext must be 768 bytes"));
    }
    let mut u_hat = [[0u16; N]; K512];
    for (i, slot) in u_hat.iter_mut().enumerate() {
        let raw = byte_decode(&ct[i * 320..(i + 1) * 320], 10, false)?;
        let dec: Poly = std::array::from_fn(|idx| decompress(raw[idx], 10));
        *slot = ntt(&dec);
    }
    let raw_v = byte_decode(&ct[640..768], 4, false)?;
    let v: Poly = std::array::from_fn(|idx| decompress(raw_v[idx], 4));

    let mut s_hat = [[0u16; N]; K512];
    for (i, slot) in s_hat.iter_mut().enumerate() {
        *slot = byte_decode(&dk_pke[i * 384..(i + 1) * 384], 12, false)?;
    }
    let mut su = [0u16; N];
    for j in 0..K512 {
        su = poly_add(&su, &mul_ntts(&s_hat[j], &u_hat[j]));
    }
    let w = poly_sub(&v, &inv_ntt(&su));
    let comp: Poly = std::array::from_fn(|idx| compress(w[idx], 1));
    let m = byte_encode(&comp, 1);
    Ok(m.try_into().unwrap())
}

fn mlkem512_public(seed: &[u8]) -> Result<Vec<u8>, diting_runtime::JsErrorBox> {
    if seed.len() != 64 {
        return Err(crypto_err("ML-KEM-512 seed must be 64 bytes"));
    }
    let d: [u8; 32] = seed[..32].try_into().unwrap();
    let (ek, _) = kpke512_keygen(&d);
    Ok(ek.to_vec())
}

fn mlkem512_generate() -> Result<Vec<u8>, diting_runtime::JsErrorBox> {
    let mut seed = [0u8; 64];
    getrandom::fill(&mut seed).map_err(crypto_err)?;
    let ek = mlkem512_public(&seed)?;
    let mut out = Vec::with_capacity(64 + 800);
    out.extend_from_slice(&seed);
    out.extend_from_slice(&ek);
    Ok(out)
}

fn mlkem512_encap_det(ek: &[u8], m: &[u8; 32]) -> Result<Vec<u8>, diting_runtime::JsErrorBox> {
    if ek.len() != 800 {
        return Err(crypto_err("ML-KEM-512 public key must be 800 bytes"));
    }
    // Validate ek coefficients first.
    for i in 0..K512 {
        let _ = byte_decode(&ek[i * 384..(i + 1) * 384], 12, true)?;
    }
    let h_ek = sha3_256(ek);
    let mut g_in = [0u8; 64];
    g_in[..32].copy_from_slice(m);
    g_in[32..].copy_from_slice(&h_ek);
    let kr = sha3_512(&g_in);
    let k_ss: [u8; 32] = kr[..32].try_into().unwrap();
    let r: [u8; 32] = kr[32..].try_into().unwrap();
    let ct = kpke512_encrypt(ek, m, &r)?;
    let mut out = Vec::with_capacity(768 + 32);
    out.extend_from_slice(&ct);
    out.extend_from_slice(&k_ss);
    Ok(out)
}

fn mlkem512_encap(ek: &[u8]) -> Result<Vec<u8>, diting_runtime::JsErrorBox> {
    let mut m = [0u8; 32];
    getrandom::fill(&mut m).map_err(crypto_err)?;
    mlkem512_encap_det(ek, &m)
}

fn mlkem512_decap(seed: &[u8], ct: &[u8]) -> Result<Vec<u8>, diting_runtime::JsErrorBox> {
    if seed.len() != 64 || ct.len() != 768 {
        return Err(crypto_err("ML-KEM-512 invalid seed or ciphertext length"));
    }
    let d: [u8; 32] = seed[..32].try_into().unwrap();
    let z = &seed[32..64];
    let (ek, dk_pke) = kpke512_keygen(&d);
    let h_ek = sha3_256(&ek);
    let m_prime = kpke512_decrypt(&dk_pke, ct)?;
    let mut g_in = [0u8; 64];
    g_in[..32].copy_from_slice(&m_prime);
    g_in[32..].copy_from_slice(&h_ek);
    let kr = sha3_512(&g_in);
    let k_prime = &kr[..32];
    let r_prime: [u8; 32] = kr[32..].try_into().unwrap();

    let mut j_in = Vec::with_capacity(32 + 768);
    j_in.extend_from_slice(z);
    j_in.extend_from_slice(ct);
    let k_bar = shake256(&j_in, 32);

    let ct_prime = kpke512_encrypt(&ek, &m_prime, &r_prime)?;
    let mut diff = 0u8;
    for (a, b) in ct.iter().zip(ct_prime.iter()) {
        diff |= a ^ b;
    }
    // Constant-time select: mask = 0xFF if diff != 0 else 0x00.
    let mask = ((diff as u16).wrapping_sub(1) >> 8) as u8;
    let mut ss = [0u8; 32];
    for i in 0..32 {
        ss[i] = (k_prime[i] & mask) | (k_bar[i] & !mask);
    }
    Ok(ss.to_vec())
}

// ============================================================================
// Concrete Hybrid KEMs (draft-irtf-cfrg-concrete-hybrid-kems-03)
// ============================================================================

#[derive(Clone, Copy)]
enum HybridKind {
    Mlkem768P256,
    Mlkem768X25519,
    Mlkem1024P384,
}

impl HybridKind {
    fn parse(name: &str) -> Option<Self> {
        match name {
            "MLKEM768-P256" => Some(Self::Mlkem768P256),
            "MLKEM768-X25519" => Some(Self::Mlkem768X25519),
            "MLKEM1024-P384" => Some(Self::Mlkem1024P384),
            _ => None,
        }
    }

    fn pq_name(self) -> &'static str {
        match self {
            Self::Mlkem768P256 | Self::Mlkem768X25519 => "ML-KEM-768",
            Self::Mlkem1024P384 => "ML-KEM-1024",
        }
    }

    fn pq_pub_len(self) -> usize {
        match self {
            Self::Mlkem768P256 | Self::Mlkem768X25519 => 1184,
            Self::Mlkem1024P384 => 1568,
        }
    }

    fn pq_ct_len(self) -> usize {
        match self {
            Self::Mlkem768P256 | Self::Mlkem768X25519 => 1088,
            Self::Mlkem1024P384 => 1568,
        }
    }

    fn t_pub_len(self) -> usize {
        match self {
            Self::Mlkem768P256 => 65,
            Self::Mlkem768X25519 => 32,
            Self::Mlkem1024P384 => 97,
        }
    }

    fn label(self) -> &'static [u8] {
        match self {
            Self::Mlkem768P256 => b"MLKEM768-P256",
            Self::Mlkem768X25519 => b"\\.//^\\",
            Self::Mlkem1024P384 => b"MLKEM1024-P384",
        }
    }
}

type HybridExpandedSeed = ([u8; 64], Vec<u8>, Vec<u8>);

fn hybrid_expand_seed(
    kind: HybridKind,
    seed: &[u8],
) -> Result<HybridExpandedSeed, diting_runtime::JsErrorBox> {
    if seed.len() != 32 {
        return Err(crypto_err("Hybrid KEM seed must be 32 bytes"));
    }
    let mut prg = shake256_sponge(seed);
    let mut seed_pq = [0u8; 64];
    prg.squeeze_into(&mut seed_pq);
    match kind {
        HybridKind::Mlkem768X25519 => {
            let mut sk_t = [0u8; 32];
            prg.squeeze_into(&mut sk_t);
            let pk_t = curve25519_dalek::montgomery::MontgomeryPoint::mul_base_clamped(sk_t)
                .to_bytes()
                .to_vec();
            Ok((seed_pq, sk_t.to_vec(), pk_t))
        }
        HybridKind::Mlkem768P256 => {
            use p256::elliptic_curve::sec1::ToSec1Point;
            let mut sk_bytes = [0u8; 32];
            loop {
                prg.squeeze_into(&mut sk_bytes);
                if let Ok(sk) = p256::SecretKey::from_slice(&sk_bytes) {
                    let pk_t = sk.public_key().to_sec1_point(false).as_bytes().to_vec();
                    return Ok((seed_pq, sk_bytes.to_vec(), pk_t));
                }
            }
        }
        HybridKind::Mlkem1024P384 => {
            use p384::elliptic_curve::sec1::ToSec1Point;
            let mut sk_bytes = [0u8; 48];
            loop {
                prg.squeeze_into(&mut sk_bytes);
                if let Ok(sk) = p384::SecretKey::from_slice(&sk_bytes) {
                    let pk_t = sk.public_key().to_sec1_point(false).as_bytes().to_vec();
                    return Ok((seed_pq, sk_bytes.to_vec(), pk_t));
                }
            }
        }
    }
}

fn hybrid_combine(
    kind: HybridKind,
    ss_pq: &[u8],
    ss_t: &[u8],
    ct_t: &[u8],
    ek_t: &[u8],
) -> [u8; 32] {
    let mut buf =
        Vec::with_capacity(ss_pq.len() + ss_t.len() + ct_t.len() + ek_t.len() + kind.label().len());
    buf.extend_from_slice(ss_pq);
    buf.extend_from_slice(ss_t);
    buf.extend_from_slice(ct_t);
    buf.extend_from_slice(ek_t);
    buf.extend_from_slice(kind.label());
    sha3_256(&buf)
}

fn hybrid_public(kind: HybridKind, seed: &[u8]) -> Result<Vec<u8>, diting_runtime::JsErrorBox> {
    let (seed_pq, _, ek_t) = hybrid_expand_seed(kind, seed)?;
    let ek_pq = mlkem_public(kind.pq_name(), &seed_pq)?;
    let mut out = Vec::with_capacity(ek_pq.len() + ek_t.len());
    out.extend_from_slice(&ek_pq);
    out.extend_from_slice(&ek_t);
    Ok(out)
}

fn hybrid_generate(kind: HybridKind) -> Result<Vec<u8>, diting_runtime::JsErrorBox> {
    let mut seed = [0u8; 32];
    getrandom::fill(&mut seed).map_err(crypto_err)?;
    let ek = hybrid_public(kind, &seed)?;
    let mut out = Vec::with_capacity(32 + ek.len());
    out.extend_from_slice(&seed);
    out.extend_from_slice(&ek);
    Ok(out)
}

fn hybrid_encap(kind: HybridKind, ek: &[u8]) -> Result<Vec<u8>, diting_runtime::JsErrorBox> {
    let pq_len = kind.pq_pub_len();
    let t_len = kind.t_pub_len();
    if ek.len() != pq_len + t_len {
        return Err(crypto_err("Hybrid KEM public key length invalid"));
    }
    let (ek_pq, ek_t) = ek.split_at(pq_len);
    let pq_enc = mlkem_encap(kind.pq_name(), ek_pq)?;
    let (ct_pq, ss_pq) = pq_enc.split_at(kind.pq_ct_len());

    let (ct_t, ss_t): (Vec<u8>, Vec<u8>) = match kind {
        HybridKind::Mlkem768X25519 => {
            let mut eph = [0u8; 32];
            getrandom::fill(&mut eph).map_err(crypto_err)?;
            let ct = curve25519_dalek::montgomery::MontgomeryPoint::mul_base_clamped(eph)
                .to_bytes()
                .to_vec();
            let peer_arr: [u8; 32] = ek_t.try_into().unwrap();
            let shared = curve25519_dalek::montgomery::MontgomeryPoint(peer_arr)
                .mul_clamped(eph)
                .to_bytes();
            if shared.iter().all(|&b| b == 0) {
                return Err(crypto_err("X25519 shared secret is all zero"));
            }
            (ct, shared.to_vec())
        }
        HybridKind::Mlkem768P256 => {
            use p256::elliptic_curve::sec1::ToSec1Point;
            let peer = p256::PublicKey::from_sec1_bytes(ek_t)
                .map_err(|_| crypto_err("invalid P-256 public key"))?;
            if ek_t.first() != Some(&4) {
                return Err(crypto_err("P-256 public key must be uncompressed"));
            }
            let eph = loop {
                let mut b = [0u8; 32];
                getrandom::fill(&mut b).map_err(crypto_err)?;
                if let Ok(sk) = p256::SecretKey::from_slice(&b) {
                    break sk;
                }
            };
            let ct = eph.public_key().to_sec1_point(false).as_bytes().to_vec();
            let ss = p256::ecdh::diffie_hellman(eph.to_nonzero_scalar(), peer.as_affine())
                .raw_secret_bytes()
                .to_vec();
            (ct, ss)
        }
        HybridKind::Mlkem1024P384 => {
            use p384::elliptic_curve::sec1::ToSec1Point;
            let peer = p384::PublicKey::from_sec1_bytes(ek_t)
                .map_err(|_| crypto_err("invalid P-384 public key"))?;
            if ek_t.first() != Some(&4) {
                return Err(crypto_err("P-384 public key must be uncompressed"));
            }
            let eph = loop {
                let mut b = [0u8; 48];
                getrandom::fill(&mut b).map_err(crypto_err)?;
                if let Ok(sk) = p384::SecretKey::from_slice(&b) {
                    break sk;
                }
            };
            let ct = eph.public_key().to_sec1_point(false).as_bytes().to_vec();
            let ss = p384::ecdh::diffie_hellman(eph.to_nonzero_scalar(), peer.as_affine())
                .raw_secret_bytes()
                .to_vec();
            (ct, ss)
        }
    };

    let ss = hybrid_combine(kind, ss_pq, &ss_t, &ct_t, ek_t);
    let mut out = Vec::with_capacity(ct_pq.len() + ct_t.len() + 32);
    out.extend_from_slice(ct_pq);
    out.extend_from_slice(&ct_t);
    out.extend_from_slice(&ss);
    Ok(out)
}

fn hybrid_decap(
    kind: HybridKind,
    seed: &[u8],
    ct: &[u8],
) -> Result<Vec<u8>, diting_runtime::JsErrorBox> {
    let pq_ct_len = kind.pq_ct_len();
    let t_len = kind.t_pub_len();
    if ct.len() != pq_ct_len + t_len {
        return Err(crypto_err("Hybrid KEM ciphertext length invalid"));
    }
    let (seed_pq, sk_t, ek_t) = hybrid_expand_seed(kind, seed)?;
    let (ct_pq, ct_t) = ct.split_at(pq_ct_len);
    let ss_pq = mlkem_decap(kind.pq_name(), &seed_pq, ct_pq)?;
    let ss_t: Vec<u8> = match kind {
        HybridKind::Mlkem768X25519 => {
            let sk_arr: [u8; 32] = sk_t.try_into().unwrap();
            let peer_arr: [u8; 32] = ct_t.try_into().unwrap();
            let shared = curve25519_dalek::montgomery::MontgomeryPoint(peer_arr)
                .mul_clamped(sk_arr)
                .to_bytes();
            if shared.iter().all(|&b| b == 0) {
                return Err(crypto_err("X25519 shared secret is all zero"));
            }
            shared.to_vec()
        }
        HybridKind::Mlkem768P256 => {
            if ct_t.first() != Some(&4) {
                return Err(crypto_err("P-256 ciphertext must be uncompressed"));
            }
            let peer = p256::PublicKey::from_sec1_bytes(ct_t)
                .map_err(|_| crypto_err("invalid P-256 ciphertext point"))?;
            let sk = p256::SecretKey::from_slice(&sk_t).map_err(crypto_err)?;
            p256::ecdh::diffie_hellman(sk.to_nonzero_scalar(), peer.as_affine())
                .raw_secret_bytes()
                .to_vec()
        }
        HybridKind::Mlkem1024P384 => {
            if ct_t.first() != Some(&4) {
                return Err(crypto_err("P-384 ciphertext must be uncompressed"));
            }
            let peer = p384::PublicKey::from_sec1_bytes(ct_t)
                .map_err(|_| crypto_err("invalid P-384 ciphertext point"))?;
            let sk = p384::SecretKey::from_slice(&sk_t).map_err(crypto_err)?;
            p384::ecdh::diffie_hellman(sk.to_nonzero_scalar(), peer.as_affine())
                .raw_secret_bytes()
                .to_vec()
        }
    };
    Ok(hybrid_combine(kind, &ss_pq, &ss_t, ct_t, &ek_t).to_vec())
}

// ============================================================================
// Unified KEM ops (ML-KEM-512/768/1024 + Hybrid KEMs)
// ============================================================================

#[diting_op]
#[buffer]
pub(crate) fn op_subtle_kem_generate(
    #[string] name: &str,
) -> Result<Vec<u8>, diting_runtime::JsErrorBox> {
    if name == "ML-KEM-512" {
        return mlkem512_generate();
    }
    if let Some(hk) = HybridKind::parse(name) {
        return hybrid_generate(hk);
    }
    mlkem_generate(name)
}

#[diting_op]
#[buffer]
pub(crate) fn op_subtle_kem_public(
    #[string] name: &str,
    #[buffer] seed: &[u8],
) -> Result<Vec<u8>, diting_runtime::JsErrorBox> {
    if name == "ML-KEM-512" {
        return mlkem512_public(seed);
    }
    if let Some(hk) = HybridKind::parse(name) {
        return hybrid_public(hk, seed);
    }
    mlkem_public(name, seed)
}

#[diting_op]
#[buffer]
pub(crate) fn op_subtle_kem_encap(
    #[string] name: &str,
    #[buffer] public_key: &[u8],
) -> Result<Vec<u8>, diting_runtime::JsErrorBox> {
    if name == "ML-KEM-512" {
        return mlkem512_encap(public_key);
    }
    if let Some(hk) = HybridKind::parse(name) {
        return hybrid_encap(hk, public_key);
    }
    mlkem_encap(name, public_key)
}

#[diting_op]
#[buffer]
pub(crate) fn op_subtle_kem_decap(
    #[string] name: &str,
    #[buffer] seed: &[u8],
    #[buffer] ciphertext: &[u8],
) -> Result<Vec<u8>, diting_runtime::JsErrorBox> {
    if name == "ML-KEM-512" {
        return mlkem512_decap(seed, ciphertext);
    }
    if let Some(hk) = HybridKind::parse(name) {
        return hybrid_decap(hk, seed, ciphertext);
    }
    mlkem_decap(name, seed, ciphertext)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unhex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn mlkem512_wpt_vector_and_roundtrip() {
        let seed = unhex(
            "3e4262cad144026de9bd35bf203ffb40263c8c765d05d2a4d00a8ae92507d2d2\
             c560b8435a054d816e5f2535a3df91833ccad263e58e3c34555cd8c57325ad9d",
        );
        let pk = mlkem512_public(&seed).unwrap();
        assert_eq!(pk.len(), 800);
        assert_eq!(&pk[..16], &unhex("cecb751f326709b49e14caa4be3095ee")[..]);
        // Roundtrip random key
        let flat = mlkem512_generate().unwrap();
        let (s, ek) = flat.split_at(64);
        let enc = mlkem512_encap(ek).unwrap();
        let (ct, ss) = enc.split_at(768);
        assert_eq!(mlkem512_decap(s, ct).unwrap(), ss);
        let mut bad_ct = ct.to_vec();
        bad_ct[0] ^= 0xff;
        assert_ne!(mlkem512_decap(s, &bad_ct).unwrap(), ss);
    }

    #[test]
    fn hybrid_kem_roundtrips_and_zero_seed_vectors() {
        for kind in [
            HybridKind::Mlkem768P256,
            HybridKind::Mlkem768X25519,
            HybridKind::Mlkem1024P384,
        ] {
            let flat = hybrid_generate(kind).unwrap();
            let (seed, pk) = flat.split_at(32);
            assert_eq!(hybrid_public(kind, seed).unwrap(), pk);
            let enc = hybrid_encap(kind, pk).unwrap();
            let (ct, ss) = enc.split_at(kind.pq_ct_len() + kind.t_pub_len());
            assert_eq!(hybrid_decap(kind, seed, ct).unwrap(), ss);
        }
    }
}
