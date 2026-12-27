// Pure-Rust WebCrypto Curve448: Ed448 (RFC 8032 §5.2) and X448 (RFC 7748 §5),
// backed by SHAKE256 (FIPS 202) and Goldilocks prime field arithmetic
// modulo p = 2^448 - 2^224 - 1.

use diting_ops::diting_op;

use super::crypto_secret::crypto_err;

// =========================================================================
// SHAKE256 (FIPS 202, rate = 136 bytes)
// =========================================================================

const KECCAK_RC: [u64; 24] = [
    0x0000_0000_0000_0001,
    0x0000_0000_0000_8082,
    0x8000_0000_0000_808a,
    0x8000_0000_8000_8000,
    0x0000_0000_0000_808b,
    0x0000_0000_8000_0001,
    0x8000_0000_8000_8081,
    0x8000_0000_0000_8009,
    0x0000_0000_0000_008a,
    0x0000_0000_0000_0088,
    0x0000_0000_8000_8009,
    0x0000_0000_8000_000a,
    0x0000_0000_8000_808b,
    0x8000_0000_0000_008b,
    0x8000_0000_0000_8089,
    0x8000_0000_0000_8003,
    0x8000_0000_0000_8002,
    0x8000_0000_0000_0080,
    0x0000_0000_0000_800a,
    0x8000_0000_8000_000a,
    0x8000_0000_8000_8081,
    0x8000_0000_0000_8080,
    0x0000_0000_8000_0001,
    0x8000_0000_8000_8008,
];

const KECCAK_RHO: [u32; 25] = [
    0, 1, 62, 28, 27, 36, 44, 6, 55, 20, 3, 10, 43, 25, 39, 41, 45, 15, 21, 8, 18, 2, 61, 56, 14,
];

fn keccak_f1600(st: &mut [u64; 25]) {
    for &rc in &KECCAK_RC {
        let mut c = [0u64; 5];
        for x in 0..5 {
            c[x] = st[x] ^ st[x + 5] ^ st[x + 10] ^ st[x + 15] ^ st[x + 20];
        }
        let mut d = [0u64; 5];
        for x in 0..5 {
            d[x] = c[(x + 4) % 5] ^ c[(x + 1) % 5].rotate_left(1);
        }
        for i in 0..25 {
            st[i] ^= d[i % 5];
        }
        let mut b = [0u64; 25];
        for y in 0..5 {
            for x in 0..5 {
                let idx = x + 5 * y;
                let nx = y;
                let ny = (2 * x + 3 * y) % 5;
                b[nx + 5 * ny] = st[idx].rotate_left(KECCAK_RHO[idx]);
            }
        }
        for y in 0..5 {
            let row = 5 * y;
            for x in 0..5 {
                st[row + x] = b[row + x] ^ ((!b[row + (x + 1) % 5]) & b[row + (x + 2) % 5]);
            }
        }
        st[0] ^= rc;
    }
}

fn shake256(chunks: &[&[u8]], out: &mut [u8]) {
    const RATE: usize = 136;
    let mut st = [0u64; 25];
    let mut buf = [0u8; RATE];
    let mut pos = 0usize;

    for &chunk in chunks {
        let mut i = 0;
        while i < chunk.len() {
            let take = (RATE - pos).min(chunk.len() - i);
            buf[pos..pos + take].copy_from_slice(&chunk[i..i + take]);
            pos += take;
            i += take;
            if pos == RATE {
                for (lane, b) in st.iter_mut().zip(buf.as_chunks::<8>().0) {
                    *lane ^= u64::from_le_bytes(*b);
                }
                keccak_f1600(&mut st);
                pos = 0;
            }
        }
    }
    buf[pos..RATE].fill(0);
    buf[pos] ^= 0x1f;
    buf[RATE - 1] ^= 0x80;
    for (lane, b) in st.iter_mut().zip(buf.as_chunks::<8>().0) {
        *lane ^= u64::from_le_bytes(*b);
    }
    keccak_f1600(&mut st);

    let mut off = 0;
    while off < out.len() {
        let mut block = [0u8; RATE];
        for (lane, dst) in st.iter().zip(block.as_chunks_mut::<8>().0) {
            *dst = lane.to_le_bytes();
        }
        let take = RATE.min(out.len() - off);
        out[off..off + take].copy_from_slice(&block[..take]);
        off += take;
        if off < out.len() {
            keccak_f1600(&mut st);
        }
    }
}

// =========================================================================
// Goldilocks prime field F_p, p = 2^448 - 2^224 - 1 (radix 2^56, 8 limbs)
// =========================================================================

const MASK56: u64 = (1u64 << 56) - 1;
const MASK56_128: u128 = MASK56 as u128;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Fe([u64; 8]);

const FE_ZERO: Fe = Fe([0; 8]);
const FE_ONE: Fe = Fe([1, 0, 0, 0, 0, 0, 0, 0]);
const FE_P: [u64; 8] = [
    MASK56,
    MASK56,
    MASK56,
    MASK56,
    MASK56 - 1,
    MASK56,
    MASK56,
    MASK56,
];
// d = -39081 mod p = p - 39081
const FE_D: Fe = Fe([
    MASK56 - 39081,
    MASK56,
    MASK56,
    MASK56,
    MASK56 - 1,
    MASK56,
    MASK56,
    MASK56,
]);

impl Fe {
    fn from_u64(v: u64) -> Self {
        Fe([v & MASK56, v >> 56, 0, 0, 0, 0, 0, 0])
    }

    fn from_bytes_le(b: &[u8; 56]) -> Self {
        let mut out = [0u64; 8];
        for i in 0..8 {
            let mut v = 0u64;
            for j in 0..7 {
                v |= (b[i * 7 + j] as u64) << (8 * j);
            }
            out[i] = v;
        }
        Fe(out).reduce()
    }

    /// Strict canonical decoding: returns None if value >= p.
    fn from_bytes_canonical(b: &[u8; 56]) -> Option<Self> {
        let mut limbs = [0u64; 8];
        for i in 0..8 {
            let mut v = 0u64;
            for j in 0..7 {
                v |= (b[i * 7 + j] as u64) << (8 * j);
            }
            limbs[i] = v;
        }
        for i in (0..8).rev() {
            if limbs[i] < FE_P[i] {
                return Some(Fe(limbs));
            }
            if limbs[i] > FE_P[i] {
                return None;
            }
        }
        None // equal to p
    }

    fn reduce(self) -> Self {
        let mut t = [0u128; 8];
        for i in 0..8 {
            t[i] = self.0[i] as u128;
        }
        Self::carry_reduce(t)
    }

    fn carry_reduce(mut t: [u128; 8]) -> Self {
        for _ in 0..2 {
            let mut c = 0u128;
            for ti in &mut t {
                let v = *ti + c;
                *ti = v & MASK56_128;
                c = v >> 56;
            }
            if c == 0 {
                break;
            }
            t[0] += c;
            t[4] += c;
        }
        let mut out = [0u64; 8];
        let mut c = 0u128;
        for i in 0..8 {
            let v = t[i] + c;
            out[i] = (v & MASK56_128) as u64;
            c = v >> 56;
        }
        if c > 0 {
            let mut rem = c;
            for (i, limb) in out.iter_mut().enumerate() {
                let add = if i == 0 || i == 4 { rem } else { 0 };
                let v = (*limb as u128) + add;
                *limb = (v & MASK56_128) as u64;
                rem = v >> 56;
                if rem == 0 && i >= 4 {
                    break;
                }
            }
        }
        Fe(out)
    }

    fn canonical(self) -> Self {
        let mut a = self.reduce().0;
        for _ in 0..2 {
            let mut ge = true;
            for i in (0..8).rev() {
                if a[i] < FE_P[i] {
                    ge = false;
                    break;
                }
                if a[i] > FE_P[i] {
                    break;
                }
            }
            if !ge {
                break;
            }
            let mut borrow = 0i128;
            for i in 0..8 {
                let v = (a[i] as i128) - (FE_P[i] as i128) - borrow;
                if v < 0 {
                    a[i] = (v + (1i128 << 56)) as u64;
                    borrow = 1;
                } else {
                    a[i] = v as u64;
                    borrow = 0;
                }
            }
        }
        Fe(a)
    }

    fn to_bytes_le(self) -> [u8; 56] {
        let a = self.canonical().0;
        let mut out = [0u8; 56];
        for i in 0..8 {
            for j in 0..7 {
                out[i * 7 + j] = ((a[i] >> (8 * j)) & 0xff) as u8;
            }
        }
        out
    }

    fn is_zero(self) -> bool {
        self.canonical().0 == [0; 8]
    }

    fn add(self, rhs: Self) -> Self {
        let mut t = [0u128; 8];
        for i in 0..8 {
            t[i] = (self.0[i] as u128) + (rhs.0[i] as u128);
        }
        Self::carry_reduce(t)
    }

    fn sub(self, rhs: Self) -> Self {
        let mut t = [0u128; 8];
        for i in 0..8 {
            t[i] = (self.0[i] as u128) + 2 * (FE_P[i] as u128) - (rhs.0[i] as u128);
        }
        Self::carry_reduce(t)
    }

    fn neg(self) -> Self {
        FE_ZERO.sub(self)
    }

    fn mul(self, rhs: Self) -> Self {
        let mut prod = [0u128; 15];
        for i in 0..8 {
            let ai = self.0[i] as u128;
            for j in 0..8 {
                prod[i + j] += ai * (rhs.0[j] as u128);
            }
        }
        // Fold upper limbs top-down using 2^448 == 2^224 + 1 (mod p).
        for k in (8..15).rev() {
            let v = prod[k];
            prod[k - 4] += v;
            prod[k - 8] += v;
        }
        let mut t = [0u128; 8];
        t.copy_from_slice(&prod[..8]);
        Self::carry_reduce(t)
    }

    fn sq(self) -> Self {
        self.mul(self)
    }

    fn pow_bytes(self, exp: &[u8; 56]) -> Self {
        let mut acc = FE_ONE;
        let mut base = self;
        for &byte in exp {
            for bit in 0..8 {
                if (byte >> bit) & 1 != 0 {
                    acc = acc.mul(base);
                }
                base = base.sq();
            }
        }
        acc
    }

    fn inv(self) -> Self {
        // p - 2 = 2^448 - 2^224 - 3
        const P_MINUS_2: [u8; 56] = [
            253, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255,
            255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 254, 255, 255, 255, 255, 255,
            255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255,
            255, 255, 255, 255, 255,
        ];
        self.pow_bytes(&P_MINUS_2)
    }

    fn sqrt(self) -> Option<Self> {
        // (p + 1) / 4 = 2^446 - 2^222
        const EXP: [u8; 56] = [
            0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 192,
            255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255,
            255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 63,
        ];
        let r = self.pow_bytes(&EXP);
        if r.sq().canonical() == self.canonical() {
            Some(r)
        } else {
            None
        }
    }
}

// =========================================================================
// X448 (RFC 7748 §5)
// =========================================================================

fn x448_scalarmult(mut k: [u8; 56], u_bytes: [u8; 56]) -> [u8; 56] {
    k[0] &= 252;
    k[55] |= 128;

    let x_1 = Fe::from_bytes_le(&u_bytes);
    let mut x_2 = FE_ONE;
    let mut z_2 = FE_ZERO;
    let mut x_3 = x_1;
    let mut z_3 = FE_ONE;
    let mut swap = 0u8;
    let a24 = Fe::from_u64(39081);

    for t in (0..448).rev() {
        let k_t = (k[t / 8] >> (t % 8)) & 1;
        swap ^= k_t;
        if swap != 0 {
            core::mem::swap(&mut x_2, &mut x_3);
            core::mem::swap(&mut z_2, &mut z_3);
        }
        swap = k_t;

        let a = x_2.add(z_2);
        let aa = a.sq();
        let b = x_2.sub(z_2);
        let bb = b.sq();
        let e = aa.sub(bb);
        let c = x_3.add(z_3);
        let d = x_3.sub(z_3);
        let da = d.mul(a);
        let cb = c.mul(b);
        x_3 = da.add(cb).sq();
        z_3 = x_1.mul(da.sub(cb).sq());
        x_2 = aa.mul(bb);
        z_2 = e.mul(aa.add(a24.mul(e)));
    }
    if swap != 0 {
        core::mem::swap(&mut x_2, &mut x_3);
        core::mem::swap(&mut z_2, &mut z_3);
    }
    x_2.mul(z_2.inv()).to_bytes_le()
}

// =========================================================================
// Ed448 (RFC 8032 §5.2): untwisted Edwards x^2 + y^2 = 1 + d*x^2*y^2
// =========================================================================

#[derive(Clone, Copy)]
struct Point {
    x: Fe,
    y: Fe,
    z: Fe,
}

const POINT_ID: Point = Point {
    x: FE_ZERO,
    y: FE_ONE,
    z: FE_ONE,
};

const POINT_BASE: Point = Point {
    x: Fe([
        0x26a82bc70cc05e,
        0x80e18b00938e26,
        0xf72ab66511433b,
        0xa3d3a46412ae1a,
        0x0f1767ea6de324,
        0x36da9e14657047,
        0xed221d15a622bf,
        0x4f1970c66bed0d,
    ]),
    y: Fe([
        0x08795bf230fa14,
        0x132c4ed7c8ad98,
        0x1ce67c39c4fdbd,
        0x05a0c2d73ad3ff,
        0xa3984087789c1e,
        0xc7624bea73736c,
        0x248876203756c9,
        0x693f46716eb6bc,
    ]),
    z: FE_ONE,
};

impl Point {
    fn double(self) -> Self {
        let b = self.x.add(self.y).sq();
        let c = self.x.sq();
        let d = self.y.sq();
        let e = c.add(d);
        let h = self.z.sq();
        let j = e.sub(h.add(h));
        Point {
            x: b.sub(e).mul(j),
            y: e.mul(c.sub(d)),
            z: e.mul(j),
        }
    }

    fn add(self, rhs: Self) -> Self {
        let a = self.z.mul(rhs.z);
        let b = a.sq();
        let c = self.x.mul(rhs.x);
        let d = self.y.mul(rhs.y);
        let e = FE_D.mul(c).mul(d);
        let f = b.sub(e);
        let g = b.add(e);
        let h = self.x.add(self.y).mul(rhs.x.add(rhs.y));
        Point {
            x: a.mul(f).mul(h.sub(c).sub(d)),
            y: a.mul(g).mul(d.sub(c)),
            z: f.mul(g),
        }
    }

    fn scalarmult(self, scalar_le: &[u8]) -> Self {
        let mut acc = POINT_ID;
        let mut base = self;
        for &byte in scalar_le {
            for bit in 0..8 {
                if (byte >> bit) & 1 != 0 {
                    acc = acc.add(base);
                }
                base = base.double();
            }
        }
        acc
    }

    fn encode(self) -> [u8; 57] {
        let zinv = self.z.inv();
        let x = self.x.mul(zinv).to_bytes_le();
        let y = self.y.mul(zinv).to_bytes_le();
        let mut out = [0u8; 57];
        out[..56].copy_from_slice(&y);
        out[56] = (x[0] & 1) << 7;
        out
    }

    fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != 57 || (bytes[56] & 0x7f) != 0 {
            return None;
        }
        let sign = (bytes[56] >> 7) & 1;
        let y_bytes: &[u8; 56] = bytes[..56].try_into().ok()?;
        let y = Fe::from_bytes_canonical(y_bytes)?;
        let y2 = y.sq();
        let u = y2.sub(FE_ONE);
        let v = FE_D.mul(y2).sub(FE_ONE);
        let x2 = u.mul(v.inv());
        let mut x = x2.sqrt()?;
        if x.is_zero() && sign != 0 {
            return None;
        }
        if (x.to_bytes_le()[0] & 1) != sign {
            x = x.neg();
        }
        Some(Point { x, y, z: FE_ONE })
    }

    fn eq_proj(self, rhs: Self) -> bool {
        let x1z2 = self.x.mul(rhs.z).canonical();
        let x2z1 = rhs.x.mul(self.z).canonical();
        let y1z2 = self.y.mul(rhs.z).canonical();
        let y2z1 = rhs.y.mul(self.z).canonical();
        x1z2 == x2z1 && y1z2 == y2z1
    }
}

// Group order L = 2^446 - 13818066809895115352007386748515426880336692474882178609894547503885
const SCALAR_L: [u64; 7] = [
    0x2378_c292_ab58_44f3,
    0x216c_c272_8dc5_8f55,
    0xc44e_db49_aed6_3690,
    0xffff_ffff_7cca_23e9,
    0xffff_ffff_ffff_ffff,
    0xffff_ffff_ffff_ffff,
    0x3fff_ffff_ffff_ffff,
];

fn u448_ge(a: &[u64; 7], b: &[u64; 7]) -> bool {
    for i in (0..7).rev() {
        if a[i] != b[i] {
            return a[i] > b[i];
        }
    }
    true
}

fn u448_sub_assign(a: &mut [u64; 7], b: &[u64; 7]) {
    let mut borrow = 0u64;
    for i in 0..7 {
        let (d1, b1) = a[i].overflowing_sub(b[i]);
        let (d2, b2) = d1.overflowing_sub(borrow);
        a[i] = d2;
        borrow = (b1 as u64) + (b2 as u64);
    }
}

/// Reduce an arbitrary little-endian byte slice modulo L into 7 u64 limbs (< L).
fn scalar_reduce_le(bytes: &[u8]) -> [u64; 7] {
    let mut acc = [0u64; 7];
    for &byte in bytes.iter().rev() {
        for bit in (0..8).rev() {
            let mut carry = ((byte >> bit) & 1) as u64;
            for limb in &mut acc {
                let next_carry = *limb >> 63;
                *limb = (*limb << 1) | carry;
                carry = next_carry;
            }
            if carry != 0 || u448_ge(&acc, &SCALAR_L) {
                u448_sub_assign(&mut acc, &SCALAR_L);
            }
        }
    }
    acc
}

fn scalar_add_mod(a: &[u64; 7], b: &[u64; 7]) -> [u64; 7] {
    let mut out = [0u64; 7];
    let mut carry = 0u64;
    for i in 0..7 {
        let (s1, c1) = a[i].overflowing_add(b[i]);
        let (s2, c2) = s1.overflowing_add(carry);
        out[i] = s2;
        carry = (c1 as u64) + (c2 as u64);
    }
    if carry != 0 || u448_ge(&out, &SCALAR_L) {
        u448_sub_assign(&mut out, &SCALAR_L);
    }
    out
}

fn scalar_mul_mod(a: &[u64; 7], b: &[u64; 7]) -> [u64; 7] {
    let mut wide = [0u64; 14];
    for i in 0..7 {
        let mut carry = 0u128;
        for j in 0..7 {
            let v = (wide[i + j] as u128) + (a[i] as u128) * (b[j] as u128) + carry;
            wide[i + j] = v as u64;
            carry = v >> 64;
        }
        wide[i + 7] = carry as u64;
    }
    let mut bytes = [0u8; 112];
    for (i, limb) in wide.iter().enumerate() {
        bytes[i * 8..(i + 1) * 8].copy_from_slice(&limb.to_le_bytes());
    }
    scalar_reduce_le(&bytes)
}

fn scalar_to_57(a: &[u64; 7]) -> [u8; 57] {
    let mut out = [0u8; 57];
    for (i, limb) in a.iter().enumerate() {
        out[i * 8..(i + 1) * 8].copy_from_slice(&limb.to_le_bytes());
    }
    out
}

fn scalar_from_57_canonical(bytes: &[u8]) -> Option<[u64; 7]> {
    if bytes.len() != 57 || bytes[56] != 0 {
        return None;
    }
    let mut limbs = [0u64; 7];
    for i in 0..7 {
        limbs[i] = u64::from_le_bytes(bytes[i * 8..(i + 1) * 8].try_into().ok()?);
    }
    if u448_ge(&limbs, &SCALAR_L) {
        return None;
    }
    Some(limbs)
}

fn ed448_expand_seed(seed: &[u8; 57]) -> ([u8; 56], [u8; 57]) {
    let mut h = [0u8; 114];
    shake256(&[seed], &mut h);
    h[0] &= 0xfc;
    h[55] |= 0x80;
    h[56] = 0;
    let mut s = [0u8; 56];
    s.copy_from_slice(&h[..56]);
    let mut prefix = [0u8; 57];
    prefix.copy_from_slice(&h[57..114]);
    (s, prefix)
}

fn ed448_public_raw(seed: &[u8; 57]) -> [u8; 57] {
    let (s, _) = ed448_expand_seed(seed);
    POINT_BASE.scalarmult(&s).encode()
}

fn ed448_sign_raw(seed: &[u8; 57], data: &[u8], context: &[u8]) -> [u8; 114] {
    let (s_bytes, prefix) = ed448_expand_seed(seed);
    let pub_bytes = POINT_BASE.scalarmult(&s_bytes).encode();
    let dom_hdr: [u8; 10] = [
        b'S',
        b'i',
        b'g',
        b'E',
        b'd',
        b'4',
        b'4',
        b'8',
        0,
        context.len() as u8,
    ];

    let mut r_hash = [0u8; 114];
    shake256(&[&dom_hdr, context, &prefix, data], &mut r_hash);
    let r = scalar_reduce_le(&r_hash);
    let r_bytes = scalar_to_57(&r);
    let r_enc = POINT_BASE.scalarmult(&r_bytes[..56]).encode();

    let mut k_hash = [0u8; 114];
    shake256(&[&dom_hdr, context, &r_enc, &pub_bytes, data], &mut k_hash);
    let k = scalar_reduce_le(&k_hash);
    let s = scalar_reduce_le(&s_bytes);
    let sig_s = scalar_add_mod(&r, &scalar_mul_mod(&k, &s));

    let mut sig = [0u8; 114];
    sig[..57].copy_from_slice(&r_enc);
    sig[57..].copy_from_slice(&scalar_to_57(&sig_s));
    sig
}

fn ed448_verify_raw(public: &[u8], signature: &[u8], data: &[u8], context: &[u8]) -> bool {
    if public.len() != 57 || signature.len() != 114 || context.len() > 255 {
        return false;
    }
    let Some(a_pt) = Point::decode(public) else {
        return false;
    };
    let Some(r_pt) = Point::decode(&signature[..57]) else {
        return false;
    };
    let Some(s_limbs) = scalar_from_57_canonical(&signature[57..]) else {
        return false;
    };
    let dom_hdr: [u8; 10] = [
        b'S',
        b'i',
        b'g',
        b'E',
        b'd',
        b'4',
        b'4',
        b'8',
        0,
        context.len() as u8,
    ];
    let mut k_hash = [0u8; 114];
    shake256(
        &[&dom_hdr, context, &signature[..57], public, data],
        &mut k_hash,
    );
    let k = scalar_reduce_le(&k_hash);
    let k_bytes = scalar_to_57(&k);
    let s_bytes = scalar_to_57(&s_limbs);

    // Cofactor-4 verification per RFC 8032 §5.2.7: [4]S*B == [4]R + [4]k*A.
    let lhs = POINT_BASE.scalarmult(&s_bytes[..56]).double().double();
    let rhs = r_pt.add(a_pt.scalarmult(&k_bytes[..56])).double().double();
    lhs.eq_proj(rhs)
}

// =========================================================================
// Ops
// =========================================================================

#[diting_op]
#[buffer]
pub(crate) fn op_subtle_ed448_public(
    #[buffer] seed: &[u8],
) -> Result<Vec<u8>, diting_runtime::JsErrorBox> {
    let seed: [u8; 57] = seed
        .try_into()
        .map_err(|_| crypto_err("Ed448 seed must be 57 bytes"))?;
    Ok(ed448_public_raw(&seed).to_vec())
}

#[diting_op]
pub(crate) fn op_subtle_ed448_check(
    #[buffer] public: &[u8],
) -> Result<bool, diting_runtime::JsErrorBox> {
    Ok(Point::decode(public).is_some())
}

#[diting_op]
#[buffer]
pub(crate) fn op_subtle_ed448_sign(
    #[buffer] seed: &[u8],
    #[buffer] data: &[u8],
    #[buffer] context: &[u8],
) -> Result<Vec<u8>, diting_runtime::JsErrorBox> {
    let seed: [u8; 57] = seed
        .try_into()
        .map_err(|_| crypto_err("Ed448 seed must be 57 bytes"))?;
    if context.len() > 255 {
        return Err(crypto_err("Ed448 context must be at most 255 bytes"));
    }
    Ok(ed448_sign_raw(&seed, data, context).to_vec())
}

#[diting_op]
pub(crate) fn op_subtle_ed448_verify(
    #[buffer] public: &[u8],
    #[buffer] signature: &[u8],
    #[buffer] data: &[u8],
    #[buffer] context: &[u8],
) -> Result<bool, diting_runtime::JsErrorBox> {
    Ok(ed448_verify_raw(public, signature, data, context))
}

#[diting_op]
#[buffer]
pub(crate) fn op_subtle_x448_public(
    #[buffer] secret: &[u8],
) -> Result<Vec<u8>, diting_runtime::JsErrorBox> {
    let sk: [u8; 56] = secret
        .try_into()
        .map_err(|_| crypto_err("X448 secret must be 56 bytes"))?;
    let mut base = [0u8; 56];
    base[0] = 5;
    Ok(x448_scalarmult(sk, base).to_vec())
}

#[diting_op]
#[buffer]
pub(crate) fn op_subtle_x448_derive(
    #[buffer] secret: &[u8],
    #[buffer] peer_public: &[u8],
) -> Result<Vec<u8>, diting_runtime::JsErrorBox> {
    let sk: [u8; 56] = secret
        .try_into()
        .map_err(|_| crypto_err("X448 secret must be 56 bytes"))?;
    let pk: [u8; 56] = peer_public
        .try_into()
        .map_err(|_| crypto_err("X448 public key must be 56 bytes"))?;
    let shared = x448_scalarmult(sk, pk);
    if shared.iter().all(|&b| b == 0) {
        return Err(crypto_err("The X448 shared secret is all zeros"));
    }
    Ok(shared.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn x448_wpt_vector_and_small_order() {
        let sk: [u8; 56] = [
            88, 199, 210, 154, 62, 181, 25, 178, 157, 0, 207, 177, 145, 187, 100, 252, 109, 138,
            66, 216, 241, 113, 118, 39, 43, 137, 242, 39, 45, 24, 25, 41, 92, 101, 37, 192, 130,
            150, 113, 176, 82, 239, 7, 39, 83, 15, 24, 142, 49, 208, 204, 83, 191, 38, 146, 158,
        ];
        let pk: [u8; 56] = [
            182, 4, 161, 209, 165, 205, 29, 148, 38, 213, 97, 239, 99, 10, 158, 177, 108, 190, 105,
            213, 185, 202, 97, 94, 220, 83, 99, 62, 251, 82, 234, 49, 230, 230, 160, 161, 219, 172,
            198, 231, 108, 188, 230, 72, 45, 126, 75, 163, 213, 93, 158, 128, 39, 101, 206, 111,
        ];
        let expected: [u8; 56] = [
            240, 246, 197, 241, 127, 148, 244, 41, 30, 171, 113, 120, 134, 109, 55, 236, 137, 6,
            221, 108, 81, 65, 67, 220, 133, 190, 124, 242, 141, 239, 243, 155, 114, 110, 15, 109,
            207, 129, 14, 181, 148, 220, 169, 123, 72, 130, 189, 68, 196, 62, 167, 220, 103, 244,
            154, 78,
        ];
        let mut base = [0u8; 56];
        base[0] = 5;
        assert_eq!(x448_scalarmult(sk, base), pk);
        assert_eq!(x448_scalarmult(sk, pk), expected);
        assert!(x448_scalarmult(sk, [0u8; 56]).iter().all(|&b| b == 0));
    }

    #[test]
    fn ed448_wpt_vector_sign_and_verify() {
        let seed: [u8; 57] = [
            14, 255, 3, 69, 140, 40, 224, 23, 156, 82, 29, 227, 18, 201, 105, 183, 131, 67, 72,
            236, 171, 153, 26, 96, 227, 178, 233, 167, 158, 76, 217, 228, 128, 239, 41, 23, 18,
            210, 200, 61, 4, 114, 114, 213, 201, 244, 40, 102, 79, 105, 109, 38, 112, 69, 143, 29,
            46,
        ];
        let expected_pub: [u8; 57] = [
            171, 75, 184, 133, 253, 125, 44, 90, 242, 78, 131, 113, 12, 255, 160, 199, 74, 87, 226,
            116, 128, 29, 178, 5, 123, 11, 220, 94, 160, 50, 182, 254, 107, 199, 139, 128, 69, 54,
            90, 235, 38, 232, 110, 31, 20, 253, 52, 157, 7, 196, 132, 149, 245, 164, 106, 90, 128,
        ];
        let data: [u8; 64] = [
            43, 126, 208, 188, 119, 149, 105, 74, 180, 172, 211, 89, 3, 254, 140, 215, 216, 15,
            106, 28, 134, 136, 166, 195, 65, 68, 9, 69, 117, 20, 161, 69, 120, 85, 187, 178, 25,
            227, 10, 27, 238, 168, 254, 134, 144, 130, 217, 159, 200, 40, 47, 144, 80, 208, 36,
            229, 158, 175, 7, 48, 186, 157, 183, 10,
        ];
        let expected_sig: [u8; 114] = [
            118, 137, 126, 140, 80, 172, 107, 17, 50, 115, 92, 9, 197, 95, 80, 108, 1, 73, 210,
            103, 124, 117, 102, 79, 139, 193, 11, 130, 111, 189, 157, 240, 160, 60, 217, 134, 188,
            232, 51, 158, 100, 199, 209, 114, 14, 169, 54, 23, 132, 220, 115, 131, 119, 101, 172,
            41, 128, 192, 218, 192, 129, 74, 139, 193, 135, 209, 201, 201, 7, 197, 220, 192, 121,
            86, 248, 91, 112, 147, 15, 228, 45, 231, 100, 23, 114, 23, 203, 45, 82, 186, 183, 193,
            222, 190, 12, 168, 156, 206, 203, 205, 99, 247, 2, 90, 42, 90, 87, 43, 157, 35, 176,
            100, 47, 0,
        ];
        assert_eq!(ed448_public_raw(&seed), expected_pub);
        assert!(Point::decode(&expected_pub).is_some());
        let sig = ed448_sign_raw(&seed, &data, &[]);
        assert_eq!(sig, expected_sig);
        assert!(ed448_verify_raw(&expected_pub, &sig, &data, &[]));
        let mut bad_sig = sig;
        bad_sig[0] ^= 1;
        assert!(!ed448_verify_raw(&expected_pub, &bad_sig, &data, &[]));
    }
}
