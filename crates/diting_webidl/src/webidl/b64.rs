//! Shared Base64 / Base64URL encoder & decoder for `webidl/`
//! (zero external crate dependencies; replaces 6 duplicate hand-rolled copies).

const STD_ALPHA: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const URL_ALPHA: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

#[inline]
fn decode_std_char(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

fn encode_with_alphabet(bytes: &[u8], table: &[u8; 64], pad: bool) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = if chunk.len() > 1 {
            u32::from(chunk[1])
        } else {
            0
        };
        let b2 = if chunk.len() > 2 {
            u32::from(chunk[2])
        } else {
            0
        };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(table[((n >> 18) & 63) as usize] as char);
        out.push(table[((n >> 12) & 63) as usize] as char);
        if chunk.len() > 1 {
            out.push(table[((n >> 6) & 63) as usize] as char);
        } else if pad {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(table[(n & 63) as usize] as char);
        } else if pad {
            out.push('=');
        }
    }
    out
}

/// Standard RFC 4648 Base64 encoding with `=` padding.
pub(crate) fn encode_std(bytes: &[u8]) -> String {
    encode_with_alphabet(bytes, STD_ALPHA, true)
}

/// Base64URL encoding without `=` padding (JWK / WebCrypto).
pub(crate) fn encode_url_nopad(bytes: &[u8]) -> String {
    encode_with_alphabet(bytes, URL_ALPHA, false)
}

fn decode_clean_sextets(clean: &[u8]) -> Option<Vec<u8>> {
    if clean.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity((clean.len() * 3) / 4);
    for chunk in clean.chunks(4) {
        let a = decode_std_char(chunk[0])?;
        let b = decode_std_char(chunk[1])?;
        out.push((a << 2) | (b >> 4));
        if chunk.len() > 2 {
            let c = decode_std_char(chunk[2])?;
            out.push(((b & 15) << 4) | (c >> 2));
            if chunk.len() > 3 {
                let d = decode_std_char(chunk[3])?;
                out.push(((c & 3) << 6) | d);
            }
        }
    }
    Some(out)
}

/// WHATWG Infra forgiving-base64 decode (used by `atob` and `data:` URLs).
pub(crate) fn decode_forgiving(bytes: &[u8]) -> Option<Vec<u8>> {
    let mut clean: Vec<u8> = Vec::with_capacity(bytes.len());
    for &b in bytes {
        if matches!(b, b'\t' | b'\n' | 0x0C | b'\r' | b' ') {
            continue;
        }
        clean.push(b);
    }
    if clean.len().is_multiple_of(4) {
        if clean.ends_with(b"=") {
            clean.pop();
        }
        if clean.ends_with(b"=") {
            clean.pop();
        }
    }
    decode_clean_sextets(&clean)
}

/// Standard Base64 decode allowing omitted trailing `=` padding (WebCrypto PEM/SPKI/PKCS8).
pub(crate) fn decode_std_lenient_pad(s: &str) -> Option<Vec<u8>> {
    let mut clean: Vec<u8> = s
        .bytes()
        .filter(|b| !matches!(b, b'\t' | b'\n' | b'\x0c' | b'\r' | b' '))
        .collect();
    while !clean.len().is_multiple_of(4) {
        clean.push(b'=');
    }
    if clean.ends_with(b"=") {
        clean.pop();
    }
    if clean.ends_with(b"=") {
        clean.pop();
    }
    decode_clean_sextets(&clean)
}

/// Strict unpadded Base64URL decode (JWK components).
pub(crate) fn decode_url_strict(s: &str) -> Option<Vec<u8>> {
    if s.is_empty()
        || s.len() % 4 == 1
        || !s
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return None;
    }
    let clean: Vec<u8> = s
        .bytes()
        .map(|b| match b {
            b'-' => b'+',
            b'_' => b'/',
            _ => b,
        })
        .collect();
    decode_clean_sextets(&clean)
}

/// Lossy Base64 decode skipping non-alphabet bytes and stopping at `=`.
pub(crate) fn decode_lossy(raw: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len() * 3 / 4);
    let mut buf: u32 = 0;
    let mut bits: u8 = 0;
    for b in raw.bytes() {
        if b == b'=' {
            break;
        }
        let Some(val) = decode_std_char(b) else {
            continue;
        };
        buf = (buf << 6) | u32::from(val);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xFF) as u8);
        }
    }
    out
}
