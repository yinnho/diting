//! Pure-Rust Argon2d / Argon2i / Argon2id (RFC 9106, v=0x13) with embedded
//! BLAKE2b (RFC 7693) for WebCrypto Modern Algorithms.

use diting_ops::diting_op;

use super::crypto_secret::crypto_err;

// ============================================================================
// BLAKE2b (RFC 7693)
// ============================================================================

const BLAKE2B_IV: [u64; 8] = [
    0x6a09e667f3bcc908,
    0xbb67ae8584caa73b,
    0x3c6ef372fe94f82b,
    0xa54ff53a5f1d36f1,
    0x510e527fade682d1,
    0x9b05688c2b3e6c1f,
    0x1f83d9abfb41bd6b,
    0x5be0cd19137e2179,
];

const BLAKE2B_SIGMA: [[usize; 16]; 12] = [
    [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15],
    [14, 10, 4, 8, 9, 15, 13, 6, 1, 12, 0, 2, 11, 7, 5, 3],
    [11, 8, 12, 0, 5, 2, 15, 13, 10, 14, 3, 6, 7, 1, 9, 4],
    [7, 9, 3, 1, 13, 12, 11, 14, 2, 6, 5, 10, 4, 0, 15, 8],
    [9, 0, 5, 7, 2, 4, 10, 15, 14, 1, 11, 12, 6, 8, 3, 13],
    [2, 12, 6, 10, 0, 11, 8, 3, 4, 13, 7, 5, 15, 14, 1, 9],
    [12, 5, 1, 15, 14, 13, 4, 10, 0, 7, 6, 3, 9, 2, 8, 11],
    [13, 11, 7, 14, 12, 1, 3, 9, 5, 0, 15, 4, 8, 6, 2, 10],
    [6, 15, 14, 9, 11, 3, 0, 8, 12, 2, 13, 7, 1, 4, 10, 5],
    [10, 2, 8, 4, 7, 6, 1, 5, 15, 11, 9, 14, 3, 12, 13, 0],
    [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15],
    [14, 10, 4, 8, 9, 15, 13, 6, 1, 12, 0, 2, 11, 7, 5, 3],
];

#[inline]
fn blake2b_g(v: &mut [u64; 16], a: usize, b: usize, c: usize, d: usize, x: u64, y: u64) {
    v[a] = v[a].wrapping_add(v[b]).wrapping_add(x);
    v[d] = (v[d] ^ v[a]).rotate_right(32);
    v[c] = v[c].wrapping_add(v[d]);
    v[b] = (v[b] ^ v[c]).rotate_right(24);
    v[a] = v[a].wrapping_add(v[b]).wrapping_add(y);
    v[d] = (v[d] ^ v[a]).rotate_right(16);
    v[c] = v[c].wrapping_add(v[d]);
    v[b] = (v[b] ^ v[c]).rotate_right(63);
}

fn blake2b(out_len: usize, chunks: &[&[u8]]) -> Vec<u8> {
    debug_assert!((1..=64).contains(&out_len));
    let mut h = BLAKE2B_IV;
    h[0] ^= 0x0101_0000 ^ (out_len as u64);

    let compress = |h: &mut [u64; 8], block: &[u8; 128], t: u128, last: bool| {
        let mut m = [0u64; 16];
        for i in 0..16 {
            m[i] = u64::from_le_bytes(block[8 * i..8 * i + 8].try_into().unwrap());
        }
        let mut v = [0u64; 16];
        v[..8].copy_from_slice(h);
        v[8..].copy_from_slice(&BLAKE2B_IV);
        v[12] ^= t as u64;
        v[13] ^= (t >> 64) as u64;
        if last {
            v[14] = !v[14];
        }
        for s in &BLAKE2B_SIGMA {
            blake2b_g(&mut v, 0, 4, 8, 12, m[s[0]], m[s[1]]);
            blake2b_g(&mut v, 1, 5, 9, 13, m[s[2]], m[s[3]]);
            blake2b_g(&mut v, 2, 6, 10, 14, m[s[4]], m[s[5]]);
            blake2b_g(&mut v, 3, 7, 11, 15, m[s[6]], m[s[7]]);
            blake2b_g(&mut v, 0, 5, 10, 15, m[s[8]], m[s[9]]);
            blake2b_g(&mut v, 1, 6, 11, 12, m[s[10]], m[s[11]]);
            blake2b_g(&mut v, 2, 7, 8, 13, m[s[12]], m[s[13]]);
            blake2b_g(&mut v, 3, 4, 9, 14, m[s[14]], m[s[15]]);
        }
        for i in 0..8 {
            h[i] ^= v[i] ^ v[i + 8];
        }
    };

    let mut buf = [0u8; 128];
    let mut buf_len = 0usize;
    let mut t: u128 = 0;

    for &chunk in chunks {
        let mut s = chunk;
        while !s.is_empty() {
            if buf_len == 128 {
                t += 128;
                compress(&mut h, &buf, t, false);
                buf_len = 0;
            }
            let take = (128 - buf_len).min(s.len());
            buf[buf_len..buf_len + take].copy_from_slice(&s[..take]);
            buf_len += take;
            s = &s[take..];
        }
    }
    t += buf_len as u128;
    buf[buf_len..].fill(0);
    compress(&mut h, &buf, t, true);

    let mut out = Vec::with_capacity(out_len);
    for word in &h {
        out.extend_from_slice(&word.to_le_bytes());
    }
    out.truncate(out_len);
    out
}

/// RFC 9106 §3.3 variable-length hash H'(T, X).
fn h_prime(out_len: usize, input: &[u8]) -> Vec<u8> {
    let len_le = (out_len as u32).to_le_bytes();
    if out_len <= 64 {
        return blake2b(out_len, &[&len_le, input]);
    }
    let r = (out_len.div_ceil(32)) - 2;
    let mut out = Vec::with_capacity(out_len);
    let mut prev = blake2b(64, &[&len_le, input]);
    out.extend_from_slice(&prev[..32]);
    for _ in 1..r {
        prev = blake2b(64, &[&prev]);
        out.extend_from_slice(&prev[..32]);
    }
    let rem = out_len - 32 * r;
    let last = blake2b(rem, &[&prev]);
    out.extend_from_slice(&last);
    out
}

// ============================================================================
// Argon2 (RFC 9106)
// ============================================================================

type Block = [u64; 128];

#[inline]
fn f_blamka(x: u64, y: u64) -> u64 {
    let xl = x & 0xffff_ffff;
    let yl = y & 0xffff_ffff;
    x.wrapping_add(y)
        .wrapping_add(2u64.wrapping_mul(xl.wrapping_mul(yl)))
}

#[inline]
fn gb(v: &mut [u64; 16], a: usize, b: usize, c: usize, d: usize) {
    v[a] = f_blamka(v[a], v[b]);
    v[d] = (v[d] ^ v[a]).rotate_right(32);
    v[c] = f_blamka(v[c], v[d]);
    v[b] = (v[b] ^ v[c]).rotate_right(24);
    v[a] = f_blamka(v[a], v[b]);
    v[d] = (v[d] ^ v[a]).rotate_right(16);
    v[c] = f_blamka(v[c], v[d]);
    v[b] = (v[b] ^ v[c]).rotate_right(63);
}

#[inline]
fn permute_p(v: &mut [u64; 16]) {
    gb(v, 0, 4, 8, 12);
    gb(v, 1, 5, 9, 13);
    gb(v, 2, 6, 10, 14);
    gb(v, 3, 7, 11, 15);
    gb(v, 0, 5, 10, 15);
    gb(v, 1, 6, 11, 12);
    gb(v, 2, 7, 8, 13);
    gb(v, 3, 4, 9, 14);
}

fn compress_g(x: &Block, y: &Block) -> Block {
    let mut r = [0u64; 128];
    for i in 0..128 {
        r[i] = x[i] ^ y[i];
    }
    let mut z = r;
    // Row-wise P on 8 rows of 16 u64s
    for row in 0..8 {
        let off = row * 16;
        let mut s = [0u64; 16];
        s.copy_from_slice(&z[off..off + 16]);
        permute_p(&mut s);
        z[off..off + 16].copy_from_slice(&s);
    }
    // Column-wise P on 8 columns of (2 u64s x 8 rows)
    for col in 0..8 {
        let mut s = [0u64; 16];
        for row in 0..8 {
            s[2 * row] = z[row * 16 + 2 * col];
            s[2 * row + 1] = z[row * 16 + 2 * col + 1];
        }
        permute_p(&mut s);
        for row in 0..8 {
            z[row * 16 + 2 * col] = s[2 * row];
            z[row * 16 + 2 * col + 1] = s[2 * row + 1];
        }
    }
    for i in 0..128 {
        z[i] ^= r[i];
    }
    z
}

fn bytes_to_block(b: &[u8]) -> Block {
    let mut out = [0u64; 128];
    for i in 0..128 {
        out[i] = u64::from_le_bytes(b[8 * i..8 * i + 8].try_into().unwrap());
    }
    out
}

fn block_to_bytes(blk: &Block) -> [u8; 1024] {
    let mut out = [0u8; 1024];
    for i in 0..128 {
        out[8 * i..8 * i + 8].copy_from_slice(&blk[i].to_le_bytes());
    }
    out
}

fn next_addresses(zero_block: &Block, input_block: &mut Block, address_block: &mut Block) {
    input_block[6] += 1;
    let first = compress_g(zero_block, input_block);
    *address_block = compress_g(zero_block, &first);
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn argon2_derive(
    variant: u32, // 0 = Argon2d, 1 = Argon2i, 2 = Argon2id
    password: &[u8],
    nonce: &[u8],
    secret: &[u8],
    ad: &[u8],
    passes: u32,
    memory_kib: u32,
    parallelism: u32,
    version: u32,
    out_len: usize,
) -> Result<Vec<u8>, diting_runtime::JsErrorBox> {
    if variant > 2
        || passes == 0
        || parallelism == 0
        || parallelism > 0x00FF_FFFF
        || version != 0x13
        || out_len < 4
    {
        return Err(crypto_err("invalid Argon2 parameters"));
    }
    let min_mem = parallelism.saturating_mul(8);
    if memory_kib < min_mem {
        return Err(crypto_err(
            "Argon2 memory must be at least 8 * parallelism KiB",
        ));
    }
    // Cap allocation at 256 MiB to avoid OOM DoS from untrusted JS inputs.
    if memory_kib > 262_144 {
        return Err(crypto_err("Argon2 memory limit exceeded"));
    }

    let p = parallelism as usize;
    let q = (memory_kib as usize / (4 * p)) * 4;
    let seg_len = q / 4;
    let m_prime = q * p;

    // Initial hash H0 = BLAKE2b-512(...)
    let mut h0_in = Vec::with_capacity(40 + password.len() + nonce.len() + secret.len() + ad.len());
    h0_in.extend_from_slice(&parallelism.to_le_bytes());
    h0_in.extend_from_slice(&(out_len as u32).to_le_bytes());
    h0_in.extend_from_slice(&memory_kib.to_le_bytes());
    h0_in.extend_from_slice(&passes.to_le_bytes());
    h0_in.extend_from_slice(&version.to_le_bytes());
    h0_in.extend_from_slice(&variant.to_le_bytes());
    h0_in.extend_from_slice(&(password.len() as u32).to_le_bytes());
    h0_in.extend_from_slice(password);
    h0_in.extend_from_slice(&(nonce.len() as u32).to_le_bytes());
    h0_in.extend_from_slice(nonce);
    h0_in.extend_from_slice(&(secret.len() as u32).to_le_bytes());
    h0_in.extend_from_slice(secret);
    h0_in.extend_from_slice(&(ad.len() as u32).to_le_bytes());
    h0_in.extend_from_slice(ad);
    let h0 = blake2b(64, &[&h0_in]);

    let mut mem: Vec<Block> = vec![[0u64; 128]; m_prime];
    for lane in 0..p {
        for j in 0..2usize {
            let mut seed = [0u8; 72];
            seed[..64].copy_from_slice(&h0);
            seed[64..68].copy_from_slice(&(j as u32).to_le_bytes());
            seed[68..72].copy_from_slice(&(lane as u32).to_le_bytes());
            let blk_bytes = h_prime(1024, &seed);
            mem[lane * q + j] = bytes_to_block(&blk_bytes);
        }
    }

    let zero_block = [0u64; 128];
    for pass in 0..passes as usize {
        for slice in 0..4usize {
            for lane in 0..p {
                let data_independent = variant == 1 || (variant == 2 && pass == 0 && slice < 2);
                let mut input_block = [0u64; 128];
                let mut address_block = [0u64; 128];
                if data_independent {
                    input_block[0] = pass as u64;
                    input_block[1] = lane as u64;
                    input_block[2] = slice as u64;
                    input_block[3] = m_prime as u64;
                    input_block[4] = passes as u64;
                    input_block[5] = variant as u64;
                }
                let start_idx = if pass == 0 && slice == 0 {
                    if data_independent {
                        next_addresses(&zero_block, &mut input_block, &mut address_block);
                    }
                    2
                } else {
                    0
                };
                for idx in start_idx..seg_len {
                    let cur_col = slice * seg_len + idx;
                    let prev_col = if cur_col == 0 { q - 1 } else { cur_col - 1 };
                    let j_val = if data_independent {
                        if idx % 128 == 0 {
                            next_addresses(&zero_block, &mut input_block, &mut address_block);
                        }
                        address_block[idx % 128]
                    } else {
                        mem[lane * q + prev_col][0]
                    };
                    let j1 = (j_val & 0xffff_ffff) as u32;
                    let j2 = (j_val >> 32) as u32;
                    let ref_lane = if pass == 0 && slice == 0 {
                        lane
                    } else {
                        (j2 as usize) % p
                    };

                    let ref_area_size = if pass == 0 {
                        if slice == 0 {
                            idx - 1
                        } else if ref_lane == lane {
                            slice * seg_len + idx - 1
                        } else {
                            slice * seg_len - usize::from(idx == 0)
                        }
                    } else if ref_lane == lane {
                        q - seg_len + idx - 1
                    } else {
                        q - seg_len - usize::from(idx == 0)
                    };

                    let x = (u64::from(j1) * u64::from(j1)) >> 32;
                    let y = ((ref_area_size as u64) * x) >> 32;
                    let rel_pos = (ref_area_size as u64 - 1 - y) as usize;
                    let start_pos = if pass != 0 && slice != 3 {
                        (slice + 1) * seg_len
                    } else {
                        0
                    };
                    let ref_col = (start_pos + rel_pos) % q;

                    let prev_blk = mem[lane * q + prev_col];
                    let ref_blk = mem[ref_lane * q + ref_col];
                    let next_blk = compress_g(&prev_blk, &ref_blk);
                    if pass == 0 {
                        mem[lane * q + cur_col] = next_blk;
                    } else {
                        let dst = &mut mem[lane * q + cur_col];
                        for k in 0..128 {
                            dst[k] ^= next_blk[k];
                        }
                    }
                }
            }
        }
    }

    let mut final_blk = mem[q - 1];
    for lane in 1..p {
        let last = &mem[lane * q + q - 1];
        for k in 0..128 {
            final_blk[k] ^= last[k];
        }
    }
    let c_bytes = block_to_bytes(&final_blk);
    Ok(h_prime(out_len, &c_bytes))
}

#[diting_op]
#[buffer]
#[allow(clippy::too_many_arguments)]
pub(crate) fn op_subtle_argon2(
    #[string] alg: &str,
    #[buffer] password: &[u8],
    #[buffer] nonce: &[u8],
    #[buffer] secret: &[u8],
    #[buffer] ad: &[u8],
    passes: u32,
    memory: u32,
    parallelism: u32,
    version: u32,
    out_bytes: u32,
) -> Result<Vec<u8>, diting_runtime::JsErrorBox> {
    let variant = match alg {
        "Argon2d" => 0,
        "Argon2i" => 1,
        "Argon2id" => 2,
        _ => return Err(crypto_err(format!("unsupported Argon2 variant: {alg}"))),
    };
    argon2_derive(
        variant,
        password,
        nonce,
        secret,
        ad,
        passes,
        memory,
        parallelism,
        version,
        out_bytes as usize,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn argon2_rfc9106_vectors() {
        let pwd = [0x01u8; 32];
        let nonce = [0x02u8; 16];
        let secret = [0x03u8; 8];
        let ad = [0x04u8; 12];

        assert_eq!(
            argon2_derive(0, &pwd, &nonce, &secret, &ad, 3, 32, 4, 0x13, 32).unwrap(),
            [
                0x51, 0x2b, 0x39, 0x1b, 0x6f, 0x11, 0x62, 0x97, 0x53, 0x71, 0xd3, 0x09, 0x19, 0x73,
                0x42, 0x94, 0xf8, 0x68, 0xe3, 0xbe, 0x39, 0x84, 0xf3, 0xc1, 0xa1, 0x3a, 0x4d, 0xb9,
                0xfa, 0xbe, 0x4a, 0xcb,
            ]
        );
        assert_eq!(
            argon2_derive(1, &pwd, &nonce, &secret, &ad, 3, 32, 4, 0x13, 32).unwrap(),
            [
                0xc8, 0x14, 0xd9, 0xd1, 0xdc, 0x7f, 0x37, 0xaa, 0x13, 0xf0, 0xd7, 0x7f, 0x24, 0x94,
                0xbd, 0xa1, 0xc8, 0xde, 0x6b, 0x01, 0x6d, 0xd3, 0x88, 0xd2, 0x99, 0x52, 0xa4, 0xc4,
                0x67, 0x2b, 0x6c, 0xe8,
            ]
        );
        assert_eq!(
            argon2_derive(2, &pwd, &nonce, &secret, &ad, 3, 32, 4, 0x13, 32).unwrap(),
            [
                0x0d, 0x64, 0x0d, 0xf5, 0x8d, 0x78, 0x76, 0x6c, 0x08, 0xc0, 0x37, 0xa3, 0x4a, 0x8b,
                0x53, 0xc9, 0xd0, 0x1e, 0xf0, 0x45, 0x2d, 0x75, 0xb6, 0x5e, 0xb5, 0x25, 0x20, 0xe9,
                0x6b, 0x01, 0xe6, 0x59,
            ]
        );
    }
}
