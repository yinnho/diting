//! WebCrypto Modern AEAD ciphers:
//! - ChaCha20-Poly1305 (RFC 8439) via BoringSSL `EVP_aead_chacha20_poly1305`
//! - AES-OCB / OCB3 (RFC 7253) over BoringSSL `AES_KEY` block cipher

use diting_ops::diting_op;

use super::crypto_boring::{AesDecryptKey, AesEncryptKey, EvpAeadCtx, check_ok, ensure_init};
use super::crypto_secret::crypto_err;

// ============================================================================
// ChaCha20-Poly1305 (RFC 8439)
// ============================================================================

pub(crate) fn chacha20_poly1305(
    encrypt: bool,
    key: &[u8],
    iv: &[u8],
    aad: &[u8],
    data: &[u8],
) -> Result<Vec<u8>, diting_runtime::JsErrorBox> {
    if key.len() != 32 || iv.len() != 12 || (!encrypt && data.len() < 16) {
        return Err(crypto_err(""));
    }
    ensure_init();
    // SAFETY: `EVP_aead_chacha20_poly1305` returns a static descriptor; `ctx` is RAII-guarded.
    let ctx = EvpAeadCtx::from_ptr(unsafe {
        btls_sys::EVP_AEAD_CTX_new(
            btls_sys::EVP_aead_chacha20_poly1305(),
            key.as_ptr(),
            key.len(),
            16,
        )
    })
    .ok_or_else(|| crypto_err(""))?;
    let mut out = vec![
        0u8;
        if encrypt {
            data.len() + 16
        } else {
            data.len() - 16
        }
    ];
    let mut out_len: usize = 0;
    // SAFETY: `out` is sized for seal (+16) or open (-16); slices match their lengths.
    let ok = unsafe {
        if encrypt {
            btls_sys::EVP_AEAD_CTX_seal(
                ctx.as_const(),
                out.as_mut_ptr(),
                &mut out_len,
                out.len(),
                iv.as_ptr(),
                iv.len(),
                data.as_ptr(),
                data.len(),
                aad.as_ptr(),
                aad.len(),
            )
        } else {
            btls_sys::EVP_AEAD_CTX_open(
                ctx.as_const(),
                out.as_mut_ptr(),
                &mut out_len,
                out.len(),
                iv.as_ptr(),
                iv.len(),
                data.as_ptr(),
                data.len(),
                aad.as_ptr(),
                aad.len(),
            )
        }
    };
    check_ok(ok).ok_or_else(|| crypto_err(""))?;
    out.truncate(out_len);
    Ok(out)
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

struct AesCodec {
    enc: AesEncryptKey,
    dec: Option<AesDecryptKey>,
}

impl AesCodec {
    fn new(key: &[u8], need_dec: bool) -> Result<Self, diting_runtime::JsErrorBox> {
        let enc = AesEncryptKey::new(key).ok_or_else(|| crypto_err(""))?;
        let dec = if need_dec {
            Some(AesDecryptKey::new(key).ok_or_else(|| crypto_err(""))?)
        } else {
            None
        };
        Ok(Self { enc, dec })
    }

    #[inline]
    fn enc(&self, block: [u8; 16]) -> [u8; 16] {
        self.enc.encrypt_block(block)
    }

    #[inline]
    fn dec(&self, block: [u8; 16]) -> [u8; 16] {
        self.dec
            .as_ref()
            .expect("dec key initialized when decrypting")
            .decrypt_block(block)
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
    let codec = AesCodec::new(key, !encrypt)?;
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
