//! Pure-Rust WebCrypto Modern AEAD ciphers:
//! - ChaCha20-Poly1305 (RFC 8439)
//! - AES-OCB / OCB3 (RFC 7253) over `aes` crate's AES-128/192/256

use diting_ops::diting_op;

use super::crypto_secret::crypto_err;

// ============================================================================
// ChaCha20-Poly1305 (RFC 8439)
// ============================================================================

#[inline]
fn quarter_round(s: &mut [u32; 16], a: usize, b: usize, c: usize, d: usize) {
    s[a] = s[a].wrapping_add(s[b]);
    s[d] = (s[d] ^ s[a]).rotate_left(16);
    s[c] = s[c].wrapping_add(s[d]);
    s[b] = (s[b] ^ s[c]).rotate_left(12);
    s[a] = s[a].wrapping_add(s[b]);
    s[d] = (s[d] ^ s[a]).rotate_left(8);
    s[c] = s[c].wrapping_add(s[d]);
    s[b] = (s[b] ^ s[c]).rotate_left(7);
}

fn chacha20_block(key: &[u8; 32], counter: u32, nonce: &[u8; 12]) -> [u8; 64] {
    let mut state = [0u32; 16];
    state[0] = 0x6170_7865;
    state[1] = 0x3320_646e;
    state[2] = 0x7962_2d32;
    state[3] = 0x6b20_6574;
    for i in 0..8 {
        state[4 + i] = u32::from_le_bytes(key[4 * i..4 * i + 4].try_into().unwrap());
    }
    state[12] = counter;
    for i in 0..3 {
        state[13 + i] = u32::from_le_bytes(nonce[4 * i..4 * i + 4].try_into().unwrap());
    }
    let mut w = state;
    for _ in 0..10 {
        quarter_round(&mut w, 0, 4, 8, 12);
        quarter_round(&mut w, 1, 5, 9, 13);
        quarter_round(&mut w, 2, 6, 10, 14);
        quarter_round(&mut w, 3, 7, 11, 15);
        quarter_round(&mut w, 0, 5, 10, 15);
        quarter_round(&mut w, 1, 6, 11, 12);
        quarter_round(&mut w, 2, 7, 8, 13);
        quarter_round(&mut w, 3, 4, 9, 14);
    }
    let mut out = [0u8; 64];
    for i in 0..16 {
        out[4 * i..4 * i + 4].copy_from_slice(&w[i].wrapping_add(state[i]).to_le_bytes());
    }
    out
}

fn chacha20_xor(key: &[u8; 32], initial_counter: u32, nonce: &[u8; 12], data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    for (idx, chunk) in data.chunks(64).enumerate() {
        let ks = chacha20_block(key, initial_counter.wrapping_add(idx as u32), nonce);
        out.extend(chunk.iter().zip(ks.iter()).map(|(a, b)| a ^ b));
    }
    out
}

/// Poly1305 (RFC 8439 §2.5) using 26-bit limbs (130-bit arithmetic in u64/u128).
struct Poly1305 {
    r: [u64; 5],
    s: [u64; 4],
    h: [u64; 5],
    buf: [u8; 16],
    buf_len: usize,
}

impl Poly1305 {
    fn new(key: &[u8; 32]) -> Self {
        let mut r_bytes = [0u8; 16];
        r_bytes.copy_from_slice(&key[..16]);
        r_bytes[3] &= 15;
        r_bytes[7] &= 15;
        r_bytes[11] &= 15;
        r_bytes[15] &= 15;
        r_bytes[4] &= 252;
        r_bytes[8] &= 252;
        r_bytes[12] &= 252;

        let t0 = u32::from_le_bytes(r_bytes[0..4].try_into().unwrap()) as u64;
        let t1 = u32::from_le_bytes(r_bytes[4..8].try_into().unwrap()) as u64;
        let t2 = u32::from_le_bytes(r_bytes[8..12].try_into().unwrap()) as u64;
        let t3 = u32::from_le_bytes(r_bytes[12..16].try_into().unwrap()) as u64;

        let r = [
            t0 & 0x3ff_ffff,
            ((t0 >> 26) | (t1 << 6)) & 0x3ff_ffff,
            ((t1 >> 20) | (t2 << 12)) & 0x3ff_ffff,
            ((t2 >> 14) | (t3 << 18)) & 0x3ff_ffff,
            (t3 >> 8) & 0x3ff_ffff,
        ];
        let s = [
            u32::from_le_bytes(key[16..20].try_into().unwrap()) as u64,
            u32::from_le_bytes(key[20..24].try_into().unwrap()) as u64,
            u32::from_le_bytes(key[24..28].try_into().unwrap()) as u64,
            u32::from_le_bytes(key[28..32].try_into().unwrap()) as u64,
        ];
        Self {
            r,
            s,
            h: [0; 5],
            buf: [0; 16],
            buf_len: 0,
        }
    }

    fn process_block(&mut self, block: &[u8; 16], hibit: u64) {
        let t0 = u32::from_le_bytes(block[0..4].try_into().unwrap()) as u64;
        let t1 = u32::from_le_bytes(block[4..8].try_into().unwrap()) as u64;
        let t2 = u32::from_le_bytes(block[8..12].try_into().unwrap()) as u64;
        let t3 = u32::from_le_bytes(block[12..16].try_into().unwrap()) as u64;

        let h0 = self.h[0] + (t0 & 0x3ff_ffff);
        let h1 = self.h[1] + (((t0 >> 26) | (t1 << 6)) & 0x3ff_ffff);
        let h2 = self.h[2] + (((t1 >> 20) | (t2 << 12)) & 0x3ff_ffff);
        let h3 = self.h[3] + (((t2 >> 14) | (t3 << 18)) & 0x3ff_ffff);
        let h4 = self.h[4] + (t3 >> 8) + hibit;

        let [r0, r1, r2, r3, r4] = self.r;
        let s1 = r1 * 5;
        let s2 = r2 * 5;
        let s3 = r3 * 5;
        let s4 = r4 * 5;

        let d0 = (h0 as u128) * (r0 as u128)
            + (h1 as u128) * (s4 as u128)
            + (h2 as u128) * (s3 as u128)
            + (h3 as u128) * (s2 as u128)
            + (h4 as u128) * (s1 as u128);
        let mut d1 = (h0 as u128) * (r1 as u128)
            + (h1 as u128) * (r0 as u128)
            + (h2 as u128) * (s4 as u128)
            + (h3 as u128) * (s3 as u128)
            + (h4 as u128) * (s2 as u128);
        let mut d2 = (h0 as u128) * (r2 as u128)
            + (h1 as u128) * (r1 as u128)
            + (h2 as u128) * (r0 as u128)
            + (h3 as u128) * (s4 as u128)
            + (h4 as u128) * (s3 as u128);
        let mut d3 = (h0 as u128) * (r3 as u128)
            + (h1 as u128) * (r2 as u128)
            + (h2 as u128) * (r1 as u128)
            + (h3 as u128) * (r0 as u128)
            + (h4 as u128) * (s4 as u128);
        let mut d4 = (h0 as u128) * (r4 as u128)
            + (h1 as u128) * (r3 as u128)
            + (h2 as u128) * (r2 as u128)
            + (h3 as u128) * (r1 as u128)
            + (h4 as u128) * (r0 as u128);

        let mut c = d0 >> 26;
        let mut n0 = (d0 as u64) & 0x3ff_ffff;
        d1 += c;
        c = d1 >> 26;
        let mut n1 = (d1 as u64) & 0x3ff_ffff;
        d2 += c;
        c = d2 >> 26;
        let n2 = (d2 as u64) & 0x3ff_ffff;
        d3 += c;
        c = d3 >> 26;
        let n3 = (d3 as u64) & 0x3ff_ffff;
        d4 += c;
        c = d4 >> 26;
        let n4 = (d4 as u64) & 0x3ff_ffff;

        n0 += (c as u64) * 5;
        let c0 = n0 >> 26;
        n0 &= 0x3ff_ffff;
        n1 += c0;

        self.h = [n0, n1, n2, n3, n4];
    }

    fn update(&mut self, mut data: &[u8]) {
        if self.buf_len > 0 {
            let take = (16 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 16 {
                let blk = self.buf;
                self.buf_len = 0;
                self.process_block(&blk, 1 << 24);
            }
        }
        while data.len() >= 16 {
            let blk: [u8; 16] = data[..16].try_into().unwrap();
            self.process_block(&blk, 1 << 24);
            data = &data[16..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    fn update_padded16(&mut self, data: &[u8]) {
        self.update(data);
        let rem = data.len() % 16;
        if rem != 0 {
            let zeros = [0u8; 16];
            self.update(&zeros[..16 - rem]);
        }
    }

    fn finalize(mut self) -> [u8; 16] {
        if self.buf_len > 0 {
            let mut blk = [0u8; 16];
            blk[..self.buf_len].copy_from_slice(&self.buf[..self.buf_len]);
            blk[self.buf_len] = 1;
            self.process_block(&blk, 0);
        }
        let mut h = self.h;
        let mut c = h[1] >> 26;
        h[1] &= 0x3ff_ffff;
        h[2] += c;
        c = h[2] >> 26;
        h[2] &= 0x3ff_ffff;
        h[3] += c;
        c = h[3] >> 26;
        h[3] &= 0x3ff_ffff;
        h[4] += c;
        c = h[4] >> 26;
        h[4] &= 0x3ff_ffff;
        h[0] += c * 5;
        c = h[0] >> 26;
        h[0] &= 0x3ff_ffff;
        h[1] += c;

        // Compute h - (2^130 - 5) = h + 5 - 2^130
        let mut g0 = h[0] + 5;
        c = g0 >> 26;
        g0 &= 0x3ff_ffff;
        let mut g1 = h[1] + c;
        c = g1 >> 26;
        g1 &= 0x3ff_ffff;
        let mut g2 = h[2] + c;
        c = g2 >> 26;
        g2 &= 0x3ff_ffff;
        let mut g3 = h[3] + c;
        c = g3 >> 26;
        g3 &= 0x3ff_ffff;
        let g4 = h[4].wrapping_add(c).wrapping_sub(1 << 26);

        let mask = (g4 >> 63).wrapping_sub(1); // all 1s if h >= p, else 0
        h[0] = (h[0] & !mask) | (g0 & mask);
        h[1] = (h[1] & !mask) | (g1 & mask);
        h[2] = (h[2] & !mask) | (g2 & mask);
        h[3] = (h[3] & !mask) | (g3 & mask);
        h[4] = (h[4] & !mask) | (g4 & mask);

        let f0 = ((h[0] | (h[1] << 26)) & 0xffff_ffff) + self.s[0];
        let f1 = (((h[1] >> 6) | (h[2] << 20)) & 0xffff_ffff) + self.s[1] + (f0 >> 32);
        let f2 = (((h[2] >> 12) | (h[3] << 14)) & 0xffff_ffff) + self.s[2] + (f1 >> 32);
        let f3 = (((h[3] >> 18) | (h[4] << 8)) & 0xffff_ffff) + self.s[3] + (f2 >> 32);

        let mut tag = [0u8; 16];
        tag[0..4].copy_from_slice(&(f0 as u32).to_le_bytes());
        tag[4..8].copy_from_slice(&(f1 as u32).to_le_bytes());
        tag[8..12].copy_from_slice(&(f2 as u32).to_le_bytes());
        tag[12..16].copy_from_slice(&(f3 as u32).to_le_bytes());
        tag
    }
}

fn chacha20_poly1305_tag(key: &[u8; 32], nonce: &[u8; 12], aad: &[u8], ct: &[u8]) -> [u8; 16] {
    let otk_block = chacha20_block(key, 0, nonce);
    let otk: [u8; 32] = otk_block[..32].try_into().unwrap();
    let mut mac = Poly1305::new(&otk);
    mac.update_padded16(aad);
    mac.update_padded16(ct);
    mac.update(&(aad.len() as u64).to_le_bytes());
    mac.update(&(ct.len() as u64).to_le_bytes());
    mac.finalize()
}

pub(crate) fn chacha20_poly1305(
    encrypt: bool,
    key: &[u8],
    iv: &[u8],
    aad: &[u8],
    data: &[u8],
) -> Result<Vec<u8>, diting_runtime::JsErrorBox> {
    let key: &[u8; 32] = key.try_into().map_err(|_| crypto_err(""))?;
    let nonce: &[u8; 12] = iv.try_into().map_err(|_| crypto_err(""))?;
    if encrypt {
        let mut ct = chacha20_xor(key, 1, nonce, data);
        let tag = chacha20_poly1305_tag(key, nonce, aad, &ct);
        ct.extend_from_slice(&tag);
        Ok(ct)
    } else {
        if data.len() < 16 {
            return Err(crypto_err(""));
        }
        let (ct, tag) = data.split_at(data.len() - 16);
        let want = chacha20_poly1305_tag(key, nonce, aad, ct);
        let diff = want
            .iter()
            .zip(tag.iter())
            .fold(0u8, |acc, (a, b)| acc | (a ^ b));
        if diff != 0 {
            return Err(crypto_err(""));
        }
        Ok(chacha20_xor(key, 1, nonce, ct))
    }
}

#[diting_op]
#[buffer]
pub(crate) fn op_subtle_chacha20_poly1305(
    encrypt: bool,
    #[buffer] key: &[u8],
    #[buffer] iv: &[u8],
    #[buffer] aad: &[u8],
    #[buffer] data: &[u8],
) -> Result<Vec<u8>, diting_runtime::JsErrorBox> {
    chacha20_poly1305(encrypt, key, iv, aad, data)
}

// ============================================================================
// AES-OCB / OCB3 (RFC 7253)
// ============================================================================

#[inline]
fn xor16(a: [u8; 16], b: [u8; 16]) -> [u8; 16] {
    std::array::from_fn(|i| a[i] ^ b[i])
}

#[inline]
fn ocb_double(s: [u8; 16]) -> [u8; 16] {
    let mut out = [0u8; 16];
    let carry = s[0] >> 7;
    for i in 0..15 {
        out[i] = (s[i] << 1) | (s[i + 1] >> 7);
    }
    out[15] = (s[15] << 1) ^ (carry.wrapping_mul(0x87));
    out
}

enum AesCodec {
    A128(Box<aes::Aes128>),
    A192(Box<aes::Aes192>),
    A256(Box<aes::Aes256>),
}

impl AesCodec {
    fn new(key: &[u8]) -> Result<Self, diting_runtime::JsErrorBox> {
        use aes::cipher::KeyInit;
        Ok(match key.len() {
            16 => Self::A128(Box::new(
                aes::Aes128::new_from_slice(key).map_err(crypto_err)?,
            )),
            24 => Self::A192(Box::new(
                aes::Aes192::new_from_slice(key).map_err(crypto_err)?,
            )),
            32 => Self::A256(Box::new(
                aes::Aes256::new_from_slice(key).map_err(crypto_err)?,
            )),
            _ => return Err(crypto_err("")),
        })
    }

    #[inline]
    fn enc(&self, block: [u8; 16]) -> [u8; 16] {
        use aes::cipher::BlockCipherEncrypt;
        let mut b = aes::Block::from(block);
        match self {
            Self::A128(c) => c.encrypt_block(&mut b),
            Self::A192(c) => c.encrypt_block(&mut b),
            Self::A256(c) => c.encrypt_block(&mut b),
        }
        b.into()
    }

    #[inline]
    fn dec(&self, block: [u8; 16]) -> [u8; 16] {
        use aes::cipher::BlockCipherDecrypt;
        let mut b = aes::Block::from(block);
        match self {
            Self::A128(c) => c.decrypt_block(&mut b),
            Self::A192(c) => c.decrypt_block(&mut b),
            Self::A256(c) => c.decrypt_block(&mut b),
        }
        b.into()
    }
}

fn ocb_l(l_table: &mut Vec<[u8; 16]>, idx: usize) -> [u8; 16] {
    while l_table.len() <= idx {
        let next = ocb_double(*l_table.last().unwrap());
        l_table.push(next);
    }
    l_table[idx]
}

fn ocb_hash(
    codec: &AesCodec,
    l_star: [u8; 16],
    l_table: &mut Vec<[u8; 16]>,
    aad: &[u8],
) -> [u8; 16] {
    let mut sum = [0u8; 16];
    let mut offset = [0u8; 16];
    let full = aad.len() / 16;
    for i in 1..=full {
        let li = ocb_l(l_table, i.trailing_zeros() as usize);
        offset = xor16(offset, li);
        let blk: [u8; 16] = aad[(i - 1) * 16..i * 16].try_into().unwrap();
        sum = xor16(sum, codec.enc(xor16(blk, offset)));
    }
    let rem = aad.len() % 16;
    if rem > 0 {
        offset = xor16(offset, l_star);
        let mut pad = [0u8; 16];
        pad[..rem].copy_from_slice(&aad[full * 16..]);
        pad[rem] = 0x80;
        sum = xor16(sum, codec.enc(xor16(pad, offset)));
    }
    sum
}

pub(crate) fn aes_ocb(
    encrypt: bool,
    key: &[u8],
    iv: &[u8],
    aad: &[u8],
    data: &[u8],
    tag_bits: u32,
) -> Result<Vec<u8>, diting_runtime::JsErrorBox> {
    if iv.is_empty() || iv.len() > 15 || !matches!(tag_bits, 64 | 96 | 128) {
        return Err(crypto_err(""));
    }
    let tag_bytes = (tag_bits / 8) as usize;
    let codec = AesCodec::new(key)?;
    let l_star = codec.enc([0u8; 16]);
    let l_dollar = ocb_double(l_star);
    let mut l_table = vec![ocb_double(l_dollar)];

    // RFC 7253 §4.2 Nonce formation
    let mut nonce_blk = [0u8; 16];
    nonce_blk[0] = ((tag_bits % 128) as u8) << 1;
    nonce_blk[15 - iv.len()] |= 0x01;
    nonce_blk[16 - iv.len()..].copy_from_slice(iv);

    let bottom = (nonce_blk[15] & 0x3F) as usize;
    let mut ktop_in = nonce_blk;
    ktop_in[15] &= 0xC0;
    let ktop = codec.enc(ktop_in);
    let mut stretch = [0u8; 24];
    stretch[..16].copy_from_slice(&ktop);
    for i in 0..8 {
        stretch[16 + i] = ktop[i] ^ ktop[i + 1];
    }
    let byte_off = bottom / 8;
    let bit_off = bottom % 8;
    let mut offset = [0u8; 16];
    if bit_off == 0 {
        offset.copy_from_slice(&stretch[byte_off..byte_off + 16]);
    } else {
        for i in 0..16 {
            offset[i] =
                (stretch[byte_off + i] << bit_off) | (stretch[byte_off + i + 1] >> (8 - bit_off));
        }
    }

    let mut checksum = [0u8; 16];
    if encrypt {
        let mut out = Vec::with_capacity(data.len() + tag_bytes);
        let full = data.len() / 16;
        for i in 1..=full {
            let li = ocb_l(&mut l_table, i.trailing_zeros() as usize);
            offset = xor16(offset, li);
            let p: [u8; 16] = data[(i - 1) * 16..i * 16].try_into().unwrap();
            let c = xor16(offset, codec.enc(xor16(p, offset)));
            out.extend_from_slice(&c);
            checksum = xor16(checksum, p);
        }
        let rem = data.len() % 16;
        if rem > 0 {
            offset = xor16(offset, l_star);
            let pad = codec.enc(offset);
            let p_tail = &data[full * 16..];
            for j in 0..rem {
                out.push(p_tail[j] ^ pad[j]);
            }
            let mut p_star = [0u8; 16];
            p_star[..rem].copy_from_slice(p_tail);
            p_star[rem] = 0x80;
            checksum = xor16(checksum, p_star);
        }
        let tag_full = xor16(
            codec.enc(xor16(xor16(checksum, offset), l_dollar)),
            ocb_hash(&codec, l_star, &mut l_table, aad),
        );
        out.extend_from_slice(&tag_full[..tag_bytes]);
        Ok(out)
    } else {
        if data.len() < tag_bytes {
            return Err(crypto_err(""));
        }
        let (ct, tag) = data.split_at(data.len() - tag_bytes);
        let mut out = Vec::with_capacity(ct.len());
        let full = ct.len() / 16;
        for i in 1..=full {
            let li = ocb_l(&mut l_table, i.trailing_zeros() as usize);
            offset = xor16(offset, li);
            let c: [u8; 16] = ct[(i - 1) * 16..i * 16].try_into().unwrap();
            let p = xor16(offset, codec.dec(xor16(c, offset)));
            out.extend_from_slice(&p);
            checksum = xor16(checksum, p);
        }
        let rem = ct.len() % 16;
        if rem > 0 {
            offset = xor16(offset, l_star);
            let pad = codec.enc(offset);
            let c_tail = &ct[full * 16..];
            let mut p_star = [0u8; 16];
            for j in 0..rem {
                let pb = c_tail[j] ^ pad[j];
                out.push(pb);
                p_star[j] = pb;
            }
            p_star[rem] = 0x80;
            checksum = xor16(checksum, p_star);
        }
        let tag_full = xor16(
            codec.enc(xor16(xor16(checksum, offset), l_dollar)),
            ocb_hash(&codec, l_star, &mut l_table, aad),
        );
        let diff = tag_full[..tag_bytes]
            .iter()
            .zip(tag.iter())
            .fold(0u8, |acc, (a, b)| acc | (a ^ b));
        if diff != 0 {
            return Err(crypto_err(""));
        }
        Ok(out)
    }
}

#[diting_op]
#[buffer]
pub(crate) fn op_subtle_aes_ocb(
    encrypt: bool,
    #[buffer] key: &[u8],
    #[buffer] iv: &[u8],
    #[buffer] aad: &[u8],
    #[buffer] data: &[u8],
    tag_bits: u32,
) -> Result<Vec<u8>, diting_runtime::JsErrorBox> {
    aes_ocb(encrypt, key, iv, aad, data, tag_bits)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chacha20_poly1305_wpt_vectors() {
        let key = [
            52, 138, 105, 103, 105, 3, 94, 254, 59, 241, 159, 138, 189, 254, 153, 191, 228, 172,
            165, 239, 117, 172, 19, 206, 219, 9, 205, 138, 45, 87, 166, 89,
        ];
        let iv = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];
        let pt = [
            21, 110, 234, 124, 193, 76, 86, 203, 148, 219, 3, 10, 74, 157, 149, 255,
        ];
        let ad = [1, 2, 3, 4, 5, 6, 7, 8];
        let ct = chacha20_poly1305(true, &key, &iv, &ad, &pt).unwrap();
        let expected = [
            226, 238, 222, 234, 202, 96, 116, 202, 205, 199, 126, 40, 167, 93, 65, 172, 40, 45,
            199, 67, 109, 80, 99, 203, 246, 137, 82, 206, 183, 23, 175, 176,
        ];
        assert_eq!(ct, expected);
        let back = chacha20_poly1305(false, &key, &iv, &ad, &ct).unwrap();
        assert_eq!(back, pt);
    }

    #[test]
    fn aes_ocb_rfc7253_vectors() {
        // RFC 7253 Appendix A: K = 0001..0F, N = BBAA..00 (12 bytes), A = empty, P = empty
        let key: Vec<u8> = (0..16).collect();
        let nonce = [
            0xBB, 0xAA, 0x99, 0x88, 0x77, 0x66, 0x55, 0x44, 0x33, 0x22, 0x11, 0x00,
        ];
        let ct = aes_ocb(true, &key, &nonce, b"", b"", 128).unwrap();
        assert_eq!(
            ct,
            [
                0x78, 0x54, 0x07, 0xBF, 0xFF, 0xC8, 0xAD, 0x9E, 0xDC, 0xC5, 0x52, 0x0A, 0xC9, 0x11,
                0x1E, 0xE6
            ]
        );
        // WPT aes_ocb_fixtures.js 128-bit key / 64, 96, 128-bit tag vectors
        let wpt_key = [
            222, 192, 212, 252, 191, 60, 71, 65, 200, 146, 218, 189, 28, 212, 192, 78,
        ];
        let wpt_iv = [
            58, 146, 115, 42, 166, 234, 57, 191, 57, 134, 224, 199, 108, 116, 46,
        ];
        let wpt_pt = b"This specification describes a JavaScript API for performing basic cryptographic operations in web applications, such as hashing, signature generation and verification, and encryption and decryption. Additionally, it describes an API for applications to generate and/or manage the keying material necessary to perform these operations. Uses for this API range from user or service authentication, document or code signing, and the confidentiality and integrity of communications.";
        let wpt_ad = b"There are 7 further editorial notes in the document.";
        let c128 = aes_ocb(true, &wpt_key, &wpt_iv, wpt_ad, wpt_pt, 128).unwrap();
        assert_eq!(
            &c128[c128.len() - 16..],
            &[
                190, 170, 111, 11, 63, 177, 149, 125, 124, 144, 202, 221, 51, 245, 203, 188
            ]
        );
        assert_eq!(
            &c128[..16],
            &[
                49, 92, 208, 197, 89, 61, 226, 4, 124, 46, 215, 121, 228, 211, 234, 42
            ]
        );
        assert_eq!(
            aes_ocb(false, &wpt_key, &wpt_iv, wpt_ad, &c128, 128).unwrap(),
            wpt_pt
        );
        let c64 = aes_ocb(true, &wpt_key, &wpt_iv, b"", wpt_pt, 64).unwrap();
        assert_eq!(&c64[c64.len() - 8..], &[29, 208, 61, 213, 245, 103, 78, 0]);
        assert_eq!(
            aes_ocb(false, &wpt_key, &wpt_iv, b"", &c64, 64).unwrap(),
            wpt_pt
        );
        let c96 = aes_ocb(true, &wpt_key, &wpt_iv, wpt_ad, wpt_pt, 96).unwrap();
        assert_eq!(
            &c96[c96.len() - 12..],
            &[39, 4, 154, 219, 88, 182, 182, 27, 184, 126, 226, 69]
        );
        assert_eq!(
            aes_ocb(false, &wpt_key, &wpt_iv, wpt_ad, &c96, 96).unwrap(),
            wpt_pt
        );
    }
}
