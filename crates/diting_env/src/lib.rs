//! Diting engine leaf crate (#58): the `DITING_*` runtime knobs and the
//! claimed Chrome target. Every upper engine crate reads both; nothing here
//! depends on the rest of the engine.

pub mod chrome_target;
// Engine runtime knobs (DITING_* env), owned by the engine since the
// workspace split; the product re-exports them from `config`.
pub mod env_knobs;
// Shared HTTP-date parsing/formatting and O(1) civil calendar conversions.
pub mod http_date;
// Single-source-of-truth browser locale / Accept-Language resolution.
pub mod locale;
// Priority-ordered proxy routing rules (user-configured domain/wildcard rules).
pub mod proxy_rules;
// Per-host route memory (direct-fail sentences + proxy-win marks), shared by
// every transport and persisted under app_data_dir.
pub mod route_table;
// Proxy routing policy (DITING_PROXY_MODE), NO_PROXY bypass, CN direct
// classification, and CN geo-redirect detection.
pub mod routing;

/// Lenient WHATWG percent-decoding to raw bytes: invalid `%xx` sequences pass
/// through verbatim rather than failing the whole string. Shared leaf helper
/// so upper crates never hand-roll duplicate hex decoders.
pub fn percent_decode_bytes(input: &str) -> Vec<u8> {
    fn hex(b: u8) -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        }
    }
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    out
}

/// Lenient WHATWG percent-decoding to UTF-8 (lossy on invalid byte sequences).
pub fn percent_decode_utf8(input: &str) -> String {
    String::from_utf8_lossy(&percent_decode_bytes(input)).into_owned()
}
