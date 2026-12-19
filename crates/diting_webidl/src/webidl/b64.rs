//! Shared Base64 / Base64URL encoder & decoder for `diting_webidl`, backed by
//! the workspace `base64` crate with WHATWG forgiving-base64 semantics.

use base64::alphabet::{STANDARD as STD_ALPHABET, URL_SAFE as URL_ALPHABET};
use base64::engine::general_purpose::{
    GeneralPurpose, GeneralPurposeConfig, STANDARD, URL_SAFE_NO_PAD,
};
use base64::engine::DecodePaddingMode;
use base64::Engine as _;

const FORGIVING_CFG: GeneralPurposeConfig = GeneralPurposeConfig::new()
    .with_decode_allow_trailing_bits(true)
    .with_decode_padding_mode(DecodePaddingMode::Indifferent);

const STD_FORGIVING: GeneralPurpose = GeneralPurpose::new(&STD_ALPHABET, FORGIVING_CFG);
const URL_FORGIVING: GeneralPurpose = GeneralPurpose::new(&URL_ALPHABET, FORGIVING_CFG);

/// Standard RFC 4648 Base64 encoding with `=` padding.
#[inline]
pub(crate) fn encode_std(bytes: &[u8]) -> String {
    STANDARD.encode(bytes)
}

/// Base64URL encoding without `=` padding (JWK / WebCrypto).
#[inline]
pub(crate) fn encode_url_nopad(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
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
    if clean.len() % 4 == 1 || clean.contains(&b'=') {
        return None;
    }
    STD_FORGIVING.decode(&clean).ok()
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
    if clean.len() % 4 == 1 || clean.contains(&b'=') {
        return None;
    }
    STD_FORGIVING.decode(&clean).ok()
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
    URL_FORGIVING.decode(s.as_bytes()).ok()
}

/// Lossy Base64 decode skipping non-alphabet bytes and stopping at `=`.
pub(crate) fn decode_lossy(raw: &str) -> Vec<u8> {
    let mut clean = Vec::with_capacity(raw.len());
    for b in raw.bytes() {
        if b == b'=' {
            break;
        }
        if b.is_ascii_alphanumeric() || b == b'+' || b == b'/' {
            clean.push(b);
        }
    }
    if clean.len() % 4 == 1 {
        clean.pop();
    }
    STD_FORGIVING.decode(&clean).unwrap_or_default()
}
