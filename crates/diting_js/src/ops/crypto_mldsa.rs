//! Pure-Rust FIPS 204 ML-DSA-44 / ML-DSA-65 / ML-DSA-87 for WebCrypto Modern Algorithms.

use std::sync::LazyLock;

use diting_ops::diting_op;

use super::crypto_keccak::{shake128_sponge, shake256, shake256_sponge, KeccakSponge};
use super::crypto_secret::crypto_err;

const Q: i64 = 8_380_417;
const Q_I32: i32 = 8_380_417;
const N: usize = 256;
const D: usize = 13;
const INV256: i64 = 8_347_681; // 256^-1 mod Q

type Poly = [i32; N];

#[derive(Clone, Copy)]
pub(crate) struct MldsaParams {
    k: usize,
    l: usize,
    eta: i32,
    tau: usize,
    beta: i32,
    gamma1: i32,
    gamma2: i32,
    omega: usize,
    c_tilde_len: usize,
    w1_bits: usize,
    z_bits: usize,
    pub pk_len: usize,
    pub sig_len: usize,
}

impl MldsaParams {
    pub(crate) fn from_name(name: &str) -> Option<Self> {
        match name {
            "ML-DSA-44" => Some(Self {
                k: 4,
                l: 4,
                eta: 2,
                tau: 39,
                beta: 78,
                gamma1: 1 << 17,
                gamma2: (Q_I32 - 1) / 88,
                omega: 80,
                c_tilde_len: 32,
                w1_bits: 6,
                z_bits: 18,
                pk_len: 1312,
                sig_len: 2420,
            }),
            "ML-DSA-65" => Some(Self {
                k: 6,
                l: 5,
                eta: 4,
                tau: 49,
                beta: 196,
                gamma1: 1 << 19,
                gamma2: (Q_I32 - 1) / 32,
                omega: 55,
                c_tilde_len: 48,
                w1_bits: 4,
                z_bits: 20,
                pk_len: 1952,
                sig_len: 3309,
            }),
            "ML-DSA-87" => Some(Self {
                k: 8,
                l: 7,
                eta: 2,
                tau: 60,
                beta: 120,
                gamma1: 1 << 19,
                gamma2: (Q_I32 - 1) / 32,
                omega: 75,
                c_tilde_len: 64,
                w1_bits: 4,
                z_bits: 20,
                pk_len: 2592,
                sig_len: 4627,
            }),
            _ => None,
        }
    }
}

const fn bitrev8(x: usize) -> usize {
    let mut r = 0;
    let mut i = 0;
    while i < 8 {
        r = (r << 1) | ((x >> i) & 1);
        i += 1;
    }
    r
}

const fn pow_mod(mut base: i64, mut exp: usize) -> i32 {
    let mut res = 1i64;
    while exp > 0 {
        if exp & 1 == 1 {
            res = (res * base) % Q;
        }
        base = (base * base) % Q;
        exp >>= 1;
    }
    res as i32
}

static ZETAS: LazyLock<[i32; 256]> = LazyLock::new(|| {
    let mut z = [0i32; 256];
    for (i, slot) in z.iter_mut().enumerate() {
        *slot = pow_mod(1753, bitrev8(i));
    }
    z
});

#[inline]
fn mod_q(x: i64) -> i32 {
    let r = x % Q;
    (if r < 0 { r + Q } else { r }) as i32
}

#[inline]
fn add_q(a: i32, b: i32) -> i32 {
    let s = a + b;
    if s >= Q_I32 {
        s - Q_I32
    } else {
        s
    }
}

#[inline]
fn sub_q(a: i32, b: i32) -> i32 {
    let s = a - b;
    if s < 0 {
        s + Q_I32
    } else {
        s
    }
}

#[inline]
fn mul_q(a: i32, b: i32) -> i32 {
    ((i64::from(a) * i64::from(b)) % Q) as i32
}

#[inline]
fn center_q(a: i32) -> i32 {
    let r = mod_q(i64::from(a));
    if r > (Q_I32 - 1) / 2 {
        r - Q_I32
    } else {
        r
    }
}

fn ntt(f: &Poly) -> Poly {
    let zetas = &*ZETAS;
    let mut w: Poly = std::array::from_fn(|i| mod_q(i64::from(f[i])));
    let mut m = 0usize;
    let mut len = 128usize;
    while len >= 1 {
        let mut start = 0usize;
        while start < N {
            m += 1;
            let z = zetas[m];
            for j in start..start + len {
                let t = mul_q(z, w[j + len]);
                w[j + len] = sub_q(w[j], t);
                w[j] = add_q(w[j], t);
            }
            start += 2 * len;
        }
        len >>= 1;
    }
    w
}

fn inv_ntt(f: &Poly) -> Poly {
    let zetas = &*ZETAS;
    let mut w = *f;
    let mut m = 256usize;
    let mut len = 1usize;
    while len < N {
        let mut start = 0usize;
        while start < N {
            m -= 1;
            let z = Q_I32 - zetas[m];
            for j in start..start + len {
                let t = w[j];
                w[j] = add_q(t, w[j + len]);
                w[j + len] = mul_q(z, sub_q(t, w[j + len]));
            }
            start += 2 * len;
        }
        len <<= 1;
    }
    for c in &mut w {
        *c = ((i64::from(*c) * INV256) % Q) as i32;
    }
    w
}

fn mul_ntt(a: &Poly, b: &Poly) -> Poly {
    std::array::from_fn(|i| mul_q(a[i], b[i]))
}

fn poly_add(a: &Poly, b: &Poly) -> Poly {
    std::array::from_fn(|i| add_q(mod_q(i64::from(a[i])), mod_q(i64::from(b[i]))))
}

fn poly_sub(a: &Poly, b: &Poly) -> Poly {
    std::array::from_fn(|i| sub_q(mod_q(i64::from(a[i])), mod_q(i64::from(b[i]))))
}

fn power2round(r: i32) -> (i32, i32) {
    let r = mod_q(i64::from(r));
    let mut r0 = r & ((1 << D) - 1);
    if r0 > (1 << (D - 1)) {
        r0 -= 1 << D;
    }
    let r1 = (r - r0) >> D;
    (r1, r0)
}

fn decompose(r: i32, gamma2: i32) -> (i32, i32) {
    let r = mod_q(i64::from(r));
    let two_g2 = 2 * gamma2;
    let mut r0 = r % two_g2;
    if r0 > gamma2 {
        r0 -= two_g2;
    }
    if r - r0 == Q_I32 - 1 {
        (0, r0 - 1)
    } else {
        ((r - r0) / two_g2, r0)
    }
}

fn make_hint(z: i32, r: i32, gamma2: i32) -> u8 {
    let (r1, _) = decompose(r, gamma2);
    let (v1, _) = decompose(add_q(mod_q(i64::from(r)), mod_q(i64::from(z))), gamma2);
    u8::from(r1 != v1)
}

fn use_hint(h: u8, r: i32, gamma2: i32) -> i32 {
    let m = (Q_I32 - 1) / (2 * gamma2);
    let (r1, r0) = decompose(r, gamma2);
    if h == 1 {
        if r0 > 0 {
            (r1 + 1) % m
        } else {
            (r1 + m - 1) % m
        }
    } else {
        r1
    }
}

fn rej_ntt_poly(rho: &[u8; 32], s: u8, r: u8) -> Poly {
    let mut seed = [0u8; 34];
    seed[..32].copy_from_slice(rho);
    seed[32] = s;
    seed[33] = r;
    let mut xof = shake128_sponge(&seed);
    let mut a = [0i32; N];
    let mut j = 0usize;
    let mut buf = [0u8; 3];
    while j < N {
        xof.squeeze_into(&mut buf);
        let z = i32::from(buf[0]) | (i32::from(buf[1]) << 8) | (i32::from(buf[2] & 0x7F) << 16);
        if z < Q_I32 {
            a[j] = z;
            j += 1;
        }
    }
    a
}

fn expand_a(rho: &[u8; 32], k: usize, l: usize) -> Vec<Vec<Poly>> {
    (0..k)
        .map(|r| {
            (0..l)
                .map(|s| rej_ntt_poly(rho, s as u8, r as u8))
                .collect()
        })
        .collect()
}

fn rej_bounded_poly(rho_prime: &[u8; 64], ctr: u16, eta: i32) -> Poly {
    let mut seed = [0u8; 66];
    seed[..64].copy_from_slice(rho_prime);
    seed[64..66].copy_from_slice(&ctr.to_le_bytes());
    let mut xof = shake256_sponge(&seed);
    let mut a = [0i32; N];
    let mut j = 0usize;
    let mut b = [0u8; 1];
    while j < N {
        xof.squeeze_into(&mut b);
        let z0 = i32::from(b[0] & 0x0F);
        let z1 = i32::from(b[0] >> 4);
        if eta == 2 {
            if z0 < 15 {
                a[j] = 2 - (z0 % 5);
                j += 1;
            }
            if z1 < 15 && j < N {
                a[j] = 2 - (z1 % 5);
                j += 1;
            }
        } else {
            if z0 < 9 {
                a[j] = 4 - z0;
                j += 1;
            }
            if z1 < 9 && j < N {
                a[j] = 4 - z1;
                j += 1;
            }
        }
    }
    a
}

fn sample_in_ball(c_tilde: &[u8], tau: usize) -> Poly {
    let mut xof = shake256_sponge(c_tilde);
    let mut signs_b = [0u8; 8];
    xof.squeeze_into(&mut signs_b);
    let mut h = u64::from_le_bytes(signs_b);
    let mut c = [0i32; N];
    let mut byte = [0u8; 1];
    for i in (N - tau)..N {
        loop {
            xof.squeeze_into(&mut byte);
            let j = usize::from(byte[0]);
            if j <= i {
                c[i] = c[j];
                c[j] = if (h & 1) == 1 { -1 } else { 1 };
                h >>= 1;
                break;
            }
        }
    }
    c
}

fn pack_unsigned(f: &Poly, bits: usize) -> Vec<u8> {
    let mut out = vec![0u8; 32 * bits];
    let mut bit_pos = 0usize;
    for &val in f {
        let u = val as u32;
        for b in 0..bits {
            if (u >> b) & 1 != 0 {
                out[bit_pos / 8] |= 1u8 << (bit_pos % 8);
            }
            bit_pos += 1;
        }
    }
    out
}

fn unpack_unsigned(bytes: &[u8], bits: usize) -> Poly {
    let mut f = [0i32; N];
    let mut bit_pos = 0usize;
    for slot in &mut f {
        let mut u = 0u32;
        for b in 0..bits {
            let bit = (bytes[bit_pos / 8] >> (bit_pos % 8)) & 1;
            u |= u32::from(bit) << b;
            bit_pos += 1;
        }
        *slot = u as i32;
    }
    f
}

fn pack_signed(f: &Poly, upper: i32, bits: usize) -> Vec<u8> {
    let shifted: Poly = std::array::from_fn(|i| upper - f[i]);
    pack_unsigned(&shifted, bits)
}

fn unpack_signed(bytes: &[u8], upper: i32, bits: usize) -> Poly {
    let u = unpack_unsigned(bytes, bits);
    std::array::from_fn(|i| upper - u[i])
}

fn expand_mask(rho_pp: &[u8; 64], mu: u16, p: MldsaParams) -> Vec<Poly> {
    let poly_bytes = 32 * p.z_bits;
    let mut out = Vec::with_capacity(p.l);
    for r in 0..p.l {
        let mut seed = [0u8; 66];
        seed[..64].copy_from_slice(rho_pp);
        seed[64..66].copy_from_slice(&(mu + r as u16).to_le_bytes());
        let bytes = shake256(&seed, poly_bytes);
        out.push(unpack_signed(&bytes, p.gamma1, p.z_bits));
    }
    out
}

fn w1_encode(w1: &[Poly], p: MldsaParams) -> Vec<u8> {
    let mut out = Vec::with_capacity(p.k * 32 * p.w1_bits);
    for poly in w1 {
        out.extend_from_slice(&pack_unsigned(poly, p.w1_bits));
    }
    out
}

fn hint_bit_pack(h: &[[u8; N]], p: MldsaParams) -> Vec<u8> {
    let mut y = vec![0u8; p.omega + p.k];
    let mut idx = 0usize;
    for (i, row) in h.iter().enumerate().take(p.k) {
        for (j, &bit) in row.iter().enumerate().take(N) {
            if bit != 0 {
                y[idx] = j as u8;
                idx += 1;
            }
        }
        y[p.omega + i] = idx as u8;
    }
    y
}

fn hint_bit_unpack(y: &[u8], p: MldsaParams) -> Option<Vec<[u8; N]>> {
    if y.len() != p.omega + p.k {
        return None;
    }
    let mut h = vec![[0u8; N]; p.k];
    let mut idx = 0usize;
    for i in 0..p.k {
        let limit = usize::from(y[p.omega + i]);
        if limit < idx || limit > p.omega {
            return None;
        }
        let first = idx;
        while idx < limit {
            if idx > first && y[idx] <= y[idx - 1] {
                return None;
            }
            h[i][usize::from(y[idx])] = 1;
            idx += 1;
        }
    }
    for &b in &y[idx..p.omega] {
        if b != 0 {
            return None;
        }
    }
    Some(h)
}

fn inf_norm(v: &[Poly]) -> i32 {
    let mut max_v = 0i32;
    for poly in v {
        for &c in poly {
            let a = center_q(c).abs();
            if a > max_v {
                max_v = a;
            }
        }
    }
    max_v
}

struct ExpandedSk {
    rho: [u8; 32],
    k_key: [u8; 32],
    tr: [u8; 64],
    s1_hat: Vec<Poly>,
    s2_hat: Vec<Poly>,
    t0_hat: Vec<Poly>,
    a_hat: Vec<Vec<Poly>>,
    pk: Vec<u8>,
}

fn expand_sk_from_seed(p: MldsaParams, seed: &[u8]) -> Result<ExpandedSk, deno_error::JsErrorBox> {
    if seed.len() != 32 {
        return Err(crypto_err("ML-DSA seed must be 32 bytes"));
    }
    let mut in_buf = [0u8; 34];
    in_buf[..32].copy_from_slice(seed);
    in_buf[32] = p.k as u8;
    in_buf[33] = p.l as u8;
    let h = shake256(&in_buf, 128);
    let rho: [u8; 32] = h[0..32].try_into().unwrap();
    let rho_prime: [u8; 64] = h[32..96].try_into().unwrap();
    let k_key: [u8; 32] = h[96..128].try_into().unwrap();

    let a_hat = expand_a(&rho, p.k, p.l);
    let s1: Vec<Poly> = (0..p.l)
        .map(|j| rej_bounded_poly(&rho_prime, j as u16, p.eta))
        .collect();
    let s2: Vec<Poly> = (0..p.k)
        .map(|i| rej_bounded_poly(&rho_prime, (p.l + i) as u16, p.eta))
        .collect();
    let s1_hat: Vec<Poly> = s1.iter().map(ntt).collect();
    let s2_hat: Vec<Poly> = s2.iter().map(ntt).collect();

    let mut t1 = Vec::with_capacity(p.k);
    let mut t0_hat = Vec::with_capacity(p.k);
    for i in 0..p.k {
        let mut acc = [0i32; N];
        for j in 0..p.l {
            acc = poly_add(&acc, &mul_ntt(&a_hat[i][j], &s1_hat[j]));
        }
        let ti = poly_add(&inv_ntt(&acc), &s2[i]);
        let mut p1 = [0i32; N];
        let mut p0 = [0i32; N];
        for idx in 0..N {
            let (hi, lo) = power2round(ti[idx]);
            p1[idx] = hi;
            p0[idx] = lo;
        }
        t1.push(p1);
        t0_hat.push(ntt(&p0));
    }

    let mut pk = Vec::with_capacity(p.pk_len);
    pk.extend_from_slice(&rho);
    for poly in &t1 {
        pk.extend_from_slice(&pack_unsigned(poly, 10));
    }
    let tr_v = shake256(&pk, 64);
    let tr: [u8; 64] = tr_v.try_into().unwrap();

    Ok(ExpandedSk {
        rho,
        k_key,
        tr,
        s1_hat,
        s2_hat,
        t0_hat,
        a_hat,
        pk,
    })
}

fn compute_mu(tr: &[u8; 64], msg: &[u8], ctx: &[u8]) -> Result<[u8; 64], deno_error::JsErrorBox> {
    if ctx.len() > 255 {
        return Err(crypto_err("ML-DSA context must be at most 255 bytes"));
    }
    let mut s = KeccakSponge::new(136, 24);
    s.absorb(tr);
    s.absorb_byte(0x00);
    s.absorb_byte(ctx.len() as u8);
    s.absorb(ctx);
    s.absorb(msg);
    s.pad_and_finalize(0x1F);
    let mut mu = [0u8; 64];
    s.squeeze_into(&mut mu);
    Ok(mu)
}

pub(crate) fn mldsa_generate(name: &str) -> Result<Vec<u8>, deno_error::JsErrorBox> {
    let p = MldsaParams::from_name(name).ok_or_else(|| crypto_err("unsupported ML-DSA variant"))?;
    let mut seed = [0u8; 32];
    getrandom::fill(&mut seed).map_err(crypto_err)?;
    let sk = expand_sk_from_seed(p, &seed)?;
    let mut out = Vec::with_capacity(32 + sk.pk.len());
    out.extend_from_slice(&seed);
    out.extend_from_slice(&sk.pk);
    Ok(out)
}

pub(crate) fn mldsa_public(name: &str, seed: &[u8]) -> Result<Vec<u8>, deno_error::JsErrorBox> {
    let p = MldsaParams::from_name(name).ok_or_else(|| crypto_err("unsupported ML-DSA variant"))?;
    let sk = expand_sk_from_seed(p, seed)?;
    Ok(sk.pk)
}

pub(crate) fn mldsa_sign(
    name: &str,
    seed: &[u8],
    msg: &[u8],
    ctx: &[u8],
) -> Result<Vec<u8>, deno_error::JsErrorBox> {
    let p = MldsaParams::from_name(name).ok_or_else(|| crypto_err("unsupported ML-DSA variant"))?;
    let sk = expand_sk_from_seed(p, seed)?;
    let _ = sk.rho;
    let mu = compute_mu(&sk.tr, msg, ctx)?;

    let mut rnd = [0u8; 32];
    getrandom::fill(&mut rnd).map_err(crypto_err)?;
    let mut rpp_in = [0u8; 128];
    rpp_in[..32].copy_from_slice(&sk.k_key);
    rpp_in[32..64].copy_from_slice(&rnd);
    rpp_in[64..128].copy_from_slice(&mu);
    let rho_pp: [u8; 64] = shake256(&rpp_in, 64).try_into().unwrap();

    let mut kappa: u16 = 0;
    loop {
        let y = expand_mask(&rho_pp, kappa, p);
        kappa = kappa.wrapping_add(p.l as u16);
        let y_hat: Vec<Poly> = y.iter().map(ntt).collect();

        let mut w = Vec::with_capacity(p.k);
        let mut w1 = Vec::with_capacity(p.k);
        for row in sk.a_hat.iter().take(p.k) {
            let mut acc = [0i32; N];
            for (a_ij, y_j) in row.iter().zip(y_hat.iter()).take(p.l) {
                acc = poly_add(&acc, &mul_ntt(a_ij, y_j));
            }
            let wi = inv_ntt(&acc);
            let mut w1i = [0i32; N];
            for idx in 0..N {
                w1i[idx] = decompose(wi[idx], p.gamma2).0;
            }
            w.push(wi);
            w1.push(w1i);
        }

        let w1_enc = w1_encode(&w1, p);
        let mut c_in = Vec::with_capacity(64 + w1_enc.len());
        c_in.extend_from_slice(&mu);
        c_in.extend_from_slice(&w1_enc);
        let c_tilde = shake256(&c_in, p.c_tilde_len);

        let c = sample_in_ball(&c_tilde, p.tau);
        let c_hat = ntt(&c);

        let mut z = Vec::with_capacity(p.l);
        for j in 0..p.l {
            let cs1j = inv_ntt(&mul_ntt(&c_hat, &sk.s1_hat[j]));
            z.push(std::array::from_fn(|idx| center_q(y[j][idx] + cs1j[idx])));
        }
        if inf_norm(&z) >= p.gamma1 - p.beta {
            continue;
        }

        let mut w_minus_cs2 = Vec::with_capacity(p.k);
        let mut r0 = Vec::with_capacity(p.k);
        for i in 0..p.k {
            let cs2i = inv_ntt(&mul_ntt(&c_hat, &sk.s2_hat[i]));
            let diff = poly_sub(&w[i], &cs2i);
            let mut r0i = [0i32; N];
            for idx in 0..N {
                r0i[idx] = decompose(diff[idx], p.gamma2).1;
            }
            w_minus_cs2.push(diff);
            r0.push(r0i);
        }
        if inf_norm(&r0) >= p.gamma2 - p.beta {
            continue;
        }

        let mut ct0 = Vec::with_capacity(p.k);
        let mut h = vec![[0u8; N]; p.k];
        let mut h_weight = 0usize;
        for i in 0..p.k {
            let ct0i = inv_ntt(&mul_ntt(&c_hat, &sk.t0_hat[i]));
            let ct0i_c: Poly = std::array::from_fn(|idx| center_q(ct0i[idx]));
            ct0.push(ct0i_c);
            for idx in 0..N {
                let neg_ct0 = sub_q(0, ct0i[idx]);
                let arg = add_q(w_minus_cs2[i][idx], ct0i[idx]);
                let bit = make_hint(neg_ct0, arg, p.gamma2);
                h[i][idx] = bit;
                h_weight += usize::from(bit);
            }
        }
        if inf_norm(&ct0) >= p.gamma2 || h_weight > p.omega {
            continue;
        }

        let mut sig = Vec::with_capacity(p.sig_len);
        sig.extend_from_slice(&c_tilde);
        for zj in &z {
            sig.extend_from_slice(&pack_signed(zj, p.gamma1, p.z_bits));
        }
        sig.extend_from_slice(&hint_bit_pack(&h, p));
        return Ok(sig);
    }
}

pub(crate) fn mldsa_verify(
    name: &str,
    pk: &[u8],
    sig: &[u8],
    msg: &[u8],
    ctx: &[u8],
) -> Result<bool, deno_error::JsErrorBox> {
    let p = MldsaParams::from_name(name).ok_or_else(|| crypto_err("unsupported ML-DSA variant"))?;
    if ctx.len() > 255 {
        return Err(crypto_err("ML-DSA context must be at most 255 bytes"));
    }
    if pk.len() != p.pk_len || sig.len() != p.sig_len {
        return Ok(false);
    }
    let rho: [u8; 32] = pk[..32].try_into().unwrap();
    let mut t1 = Vec::with_capacity(p.k);
    for i in 0..p.k {
        t1.push(unpack_unsigned(&pk[32 + i * 320..32 + (i + 1) * 320], 10));
    }

    let c_tilde = &sig[..p.c_tilde_len];
    let z_poly_bytes = 32 * p.z_bits;
    let z_end = p.c_tilde_len + p.l * z_poly_bytes;
    let mut z = Vec::with_capacity(p.l);
    for j in 0..p.l {
        let off = p.c_tilde_len + j * z_poly_bytes;
        z.push(unpack_signed(
            &sig[off..off + z_poly_bytes],
            p.gamma1,
            p.z_bits,
        ));
    }
    if inf_norm(&z) >= p.gamma1 - p.beta {
        return Ok(false);
    }
    let Some(h) = hint_bit_unpack(&sig[z_end..], p) else {
        return Ok(false);
    };

    let tr: [u8; 64] = shake256(pk, 64).try_into().unwrap();
    let mu = compute_mu(&tr, msg, ctx)?;
    let a_hat = expand_a(&rho, p.k, p.l);
    let c = sample_in_ball(c_tilde, p.tau);
    let c_hat = ntt(&c);
    let z_hat: Vec<Poly> = z.iter().map(ntt).collect();

    let mut w1 = Vec::with_capacity(p.k);
    for i in 0..p.k {
        let mut acc = [0i32; N];
        for j in 0..p.l {
            acc = poly_add(&acc, &mul_ntt(&a_hat[i][j], &z_hat[j]));
        }
        let t1_shifted: Poly = std::array::from_fn(|idx| t1[i][idx] << D);
        let ct1 = mul_ntt(&c_hat, &ntt(&t1_shifted));
        let w_approx = inv_ntt(&poly_sub(&acc, &ct1));
        let mut w1i = [0i32; N];
        for idx in 0..N {
            w1i[idx] = use_hint(h[i][idx], w_approx[idx], p.gamma2);
        }
        w1.push(w1i);
    }

    let w1_enc = w1_encode(&w1, p);
    let mut c_in = Vec::with_capacity(64 + w1_enc.len());
    c_in.extend_from_slice(&mu);
    c_in.extend_from_slice(&w1_enc);
    let c_tilde_prime = shake256(&c_in, p.c_tilde_len);
    Ok(c_tilde == c_tilde_prime.as_slice())
}

#[diting_op]
#[buffer]
pub(crate) fn op_subtle_mldsa_generate(
    #[string] name: &str,
) -> Result<Vec<u8>, deno_error::JsErrorBox> {
    mldsa_generate(name)
}

#[diting_op]
#[buffer]
pub(crate) fn op_subtle_mldsa_public(
    #[string] name: &str,
    #[buffer] seed: &[u8],
) -> Result<Vec<u8>, deno_error::JsErrorBox> {
    mldsa_public(name, seed)
}

#[diting_op]
#[buffer]
pub(crate) fn op_subtle_mldsa_sign(
    #[string] name: &str,
    #[buffer] seed: &[u8],
    #[buffer] msg: &[u8],
    #[buffer] ctx: &[u8],
) -> Result<Vec<u8>, deno_error::JsErrorBox> {
    mldsa_sign(name, seed, msg, ctx)
}

#[diting_op]
pub(crate) fn op_subtle_mldsa_verify(
    #[string] name: &str,
    #[buffer] pk: &[u8],
    #[buffer] sig: &[u8],
    #[buffer] msg: &[u8],
    #[buffer] ctx: &[u8],
) -> Result<bool, deno_error::JsErrorBox> {
    mldsa_verify(name, pk, sig, msg, ctx)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mldsa_44_65_87_wpt_pubkey_and_sign_verify() {
        let seed44 = [
            153, 21, 95, 99, 48, 150, 218, 124, 190, 8, 122, 137, 72, 184, 79, 118, 123, 16, 249,
            1, 200, 35, 194, 64, 177, 221, 43, 200, 112, 5, 201, 62,
        ];
        let pk44 = mldsa_public("ML-DSA-44", &seed44).unwrap();
        assert_eq!(pk44.len(), 1312);
        assert_eq!(
            &pk44[..8],
            &[0x55, 0x98, 0xd5, 0x44, 0xc6, 0x14, 0xb1, 0x54]
        );

        let seed65 = [
            132, 164, 137, 75, 123, 70, 164, 178, 3, 156, 206, 16, 195, 26, 133, 186, 176, 195,
            102, 48, 254, 35, 29, 66, 103, 17, 67, 152, 38, 7, 130, 139,
        ];
        let pk65 = mldsa_public("ML-DSA-65", &seed65).unwrap();
        assert_eq!(pk65.len(), 1952);
        assert_eq!(
            &pk65[..8],
            &[0xd8, 0xb1, 0xe9, 0x3c, 0x97, 0x18, 0xf6, 0x42]
        );

        let seed87 = [
            161, 80, 109, 145, 76, 109, 101, 140, 117, 39, 228, 51, 151, 221, 109, 76, 37, 246,
            164, 121, 116, 51, 90, 76, 208, 59, 254, 105, 131, 68, 18, 81,
        ];
        let pk87 = mldsa_public("ML-DSA-87", &seed87).unwrap();
        assert_eq!(pk87.len(), 2592);
        assert_eq!(
            &pk87[..8],
            &[0x92, 0xb8, 0x43, 0x28, 0xac, 0x1b, 0xcc, 0x1b]
        );

        for (name, seed, pk) in [
            ("ML-DSA-44", &seed44[..], &pk44[..]),
            ("ML-DSA-65", &seed65[..], &pk65[..]),
            ("ML-DSA-87", &seed87[..], &pk87[..]),
        ] {
            let msg = b"ML-DSA test message";
            let ctx = b"custom-ctx";
            let sig = mldsa_sign(name, seed, msg, ctx).unwrap();
            assert!(mldsa_verify(name, pk, &sig, msg, ctx).unwrap());
            assert!(!mldsa_verify(name, pk, &sig, msg, b"wrong-ctx").unwrap());
            let mut bad = sig.clone();
            bad[0] ^= 1;
            assert!(!mldsa_verify(name, pk, &bad, msg, ctx).unwrap());
        }
    }
}
