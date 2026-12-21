//! Single-source-of-truth WHATWG Fetch §6 `data:` URL parser/decoder and
//! lenient WHATWG percent-decoding helpers.
//!
//! Pure Rust with zero BoringSSL/tokio/UI dependencies so every engine layer
//! (`diting_dom`, `diting_layout`, `diting_webidl`, `diting_js`, `diting_page`,
//! `diting`, and `diting-browser`) shares identical `data:` URL semantics.

/// Lenient WHATWG percent-decoding to raw bytes: invalid `%xx` sequences pass
/// through verbatim rather than failing the whole string.
pub fn percent_decode_bytes(input: &str) -> Vec<u8> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    percent_decode_into(bytes, usize::MAX, &mut out);
    out
}

/// Lenient WHATWG percent-decoding to UTF-8 (lossy on invalid byte sequences).
pub fn percent_decode_utf8(input: &str) -> String {
    String::from_utf8_lossy(&percent_decode_bytes(input)).into_owned()
}

#[inline]
fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Percent-decode `bytes` into `out`, stopping early and returning `false` if
/// the decoded length would exceed `max_bytes`.
fn percent_decode_into(bytes: &[u8], max_bytes: usize, out: &mut Vec<u8>) -> bool {
    let mut i = 0;
    while i < bytes.len() {
        let b = if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2])) {
                i += 3;
                (hi << 4) | lo
            } else {
                let v = bytes[i];
                i += 1;
                v
            }
        } else {
            let v = bytes[i];
            i += 1;
            v
        };
        if out.len() >= max_bytes {
            return false;
        }
        out.push(b);
    }
    true
}

#[inline]
fn b64_val(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

#[inline]
fn is_ascii_ws(b: u8) -> bool {
    matches!(b, b'\t' | b'\n' | 0x0C | b'\r' | b' ')
}

/// WHATWG Infra §4.5 forgiving-base64 decode (used by `data:` URLs and `atob`).
///
/// Strips ASCII whitespace (`\t`, `\n`, `\x0C`, `\r`, ` `), tolerates omitted
/// trailing `=` padding, strips at most two trailing `=` characters when the
/// stripped length is a multiple of 4, rejects length ≡ 1 (mod 4), stray `=`,
/// or non-alphabet bytes, and ignores trailing non-zero padding bits.
pub fn forgiving_base64_decode(bytes: &[u8]) -> Option<Vec<u8>> {
    let mut clean: Vec<u8> = Vec::with_capacity(bytes.len());
    for &b in bytes {
        if !is_ascii_ws(b) {
            clean.push(b);
        }
    }
    if clean.len().is_multiple_of(4) {
        if clean.ends_with(b"=") {
            clean.pop();
        }
        if clean.ends_with(b"=") {
            clean.pop();
        }
    }
    if clean.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity((clean.len() / 4) * 3 + 2);
    let (chunks, remainder) = clean.as_chunks::<4>();
    for &[c0, c1, c2, c3] in chunks {
        let a = b64_val(c0)?;
        let b = b64_val(c1)?;
        let c = b64_val(c2)?;
        let d = b64_val(c3)?;
        out.push((a << 2) | (b >> 4));
        out.push((b << 4) | (c >> 2));
        out.push((c << 6) | d);
    }
    match remainder {
        [] => {}
        [c0, c1] => {
            let a = b64_val(*c0)?;
            let b = b64_val(*c1)?;
            out.push((a << 2) | (b >> 4));
        }
        [c0, c1, c2] => {
            let a = b64_val(*c0)?;
            let b = b64_val(*c1)?;
            let c = b64_val(*c2)?;
            out.push((a << 2) | (b >> 4));
            out.push((b << 4) | (c >> 2));
        }
        _ => return None,
    }
    Some(out)
}

/// RFC 9110 §5.6.2 HTTP token predicate (non-empty sequence of `tchar`).
#[inline]
pub fn is_http_token(s: &str) -> bool {
    !s.is_empty()
        && s.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b'!' | b'#'
                        | b'$'
                        | b'%'
                        | b'&'
                        | b'\''
                        | b'*'
                        | b'+'
                        | b'-'
                        | b'.'
                        | b'^'
                        | b'_'
                        | b'`'
                        | b'|'
                        | b'~'
                )
        })
}

/// Parsed metadata from the `<mediatype>[;base64]` portion of a `data:` URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataUrlMeta {
    /// Normalized WHATWG Fetch §6 MIME serialization (defaults to
    /// `"text/plain;charset=US-ASCII"` when empty or syntactically invalid).
    pub mime: String,
    /// Raw MIME essence before the first `;` (trimmed, unmodified case) so
    /// strict module/worker MIME gates can distinguish an empty `data:,code`
    /// header from an explicit JavaScript MIME type.
    pub raw_essence: String,
    /// Whether the metadata ended with a trailing `;base64` token.
    pub is_base64: bool,
}

/// Parse the `<mediatype>[;base64]` section of a `data:` URL per WHATWG Fetch §6.
pub fn parse_data_url_mime(raw_meta: &str) -> DataUrlMeta {
    let mut trimmed = raw_meta.trim_matches(|c| matches!(c, ' ' | '\t' | '\r' | '\n'));
    let mut is_b64 = false;
    if let Some(semi) = trimmed.rfind(';') {
        let tail = trimmed[semi + 1..].trim_matches(|c| matches!(c, ' ' | '\t' | '\r' | '\n'));
        if tail.eq_ignore_ascii_case("base64") {
            is_b64 = true;
            trimmed = &trimmed[..semi];
        }
    }
    let raw_essence = trimmed
        .split(';')
        .next()
        .unwrap_or("")
        .trim_matches([' ', '\t', '\r', '\n'])
        .to_string();

    let normalized = if trimmed.starts_with(';') {
        format!("text/plain{trimmed}")
    } else {
        trimmed.to_string()
    };
    if normalized.is_empty() {
        return DataUrlMeta {
            mime: "text/plain;charset=US-ASCII".to_string(),
            raw_essence,
            is_base64: is_b64,
        };
    }
    let mut parts = normalized.split(';');
    let essence = parts.next().unwrap_or("").trim_matches([' ', '\t']);
    let valid_essence = essence.split_once('/').is_some_and(|(ty, sub)| {
        !ty.is_empty() && !sub.is_empty() && is_http_token(ty) && is_http_token(sub)
    });
    if !valid_essence {
        return DataUrlMeta {
            mime: "text/plain;charset=US-ASCII".to_string(),
            raw_essence,
            is_base64: is_b64,
        };
    }
    let mut out = essence.to_ascii_lowercase();
    let mut seen_params: Vec<String> = Vec::new();
    for raw_param in parts {
        let p = raw_param.trim_matches([' ', '\t']);
        let Some((k, v)) = p.split_once('=') else {
            continue;
        };
        let k_lc = k.to_ascii_lowercase();
        if k_lc.is_empty() || !is_http_token(&k_lc) {
            continue;
        }
        let v_trimmed = v.trim_end_matches([' ', '\t']);
        if v_trimmed.is_empty() || seen_params.iter().any(|s| s == &k_lc) {
            continue;
        }
        seen_params.push(k_lc.clone());
        let val_out = if let Some(rest) = v_trimmed.strip_prefix('"') {
            let mut unquoted = String::new();
            let mut chars = rest.chars();
            let mut esc = false;
            for ch in chars.by_ref() {
                if esc {
                    unquoted.push(ch);
                    esc = false;
                } else if ch == '\\' {
                    esc = true;
                } else if ch == '"' {
                    break;
                } else {
                    unquoted.push(ch);
                }
            }
            if esc {
                unquoted.push('\\');
            }
            if !unquoted.is_empty() && is_http_token(&unquoted) {
                unquoted
            } else {
                quote_mime_param(&unquoted)
            }
        } else if is_http_token(v_trimmed) {
            v_trimmed.to_string()
        } else {
            quote_mime_param(v_trimmed)
        };
        out.push(';');
        out.push_str(&k_lc);
        out.push('=');
        out.push_str(&val_out);
    }
    DataUrlMeta {
        mime: out,
        raw_essence,
        is_base64: is_b64,
    }
}

fn quote_mime_param(val: &str) -> String {
    let mut q = String::with_capacity(val.len() + 2);
    q.push('"');
    for ch in val.chars() {
        if ch == '"' || ch == '\\' {
            q.push('\\');
        }
        q.push(ch);
    }
    q.push('"');
    q
}

/// Failure modes for [`decode_data_url_bounded`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DataUrlError {
    /// Missing `data:` prefix or `,` delimiter.
    InvalidSyntax,
    /// Invalid forgiving-base64 payload on a `;base64` URL.
    InvalidBase64,
    /// Decoded payload exceeds the caller-specified byte budget.
    TooLarge,
}

/// Decoded `data:` URL result (normalized metadata + raw decoded bytes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedDataUrl {
    pub meta: DataUrlMeta,
    pub bytes: Vec<u8>,
}

/// Split a `data:` URL into `(raw_meta, raw_payload)`, optionally stripping
/// `#fragment` per WHATWG Fetch §6.
fn split_data_url(url: &str, strip_fragment: bool) -> Option<(&str, &str)> {
    let source = if strip_fragment {
        url.split('#').next().unwrap_or(url)
    } else {
        url
    };
    if !source
        .as_bytes()
        .get(..5)
        .is_some_and(|p| p.eq_ignore_ascii_case(b"data:"))
    {
        return None;
    }
    let rest = &source[5..];
    rest.split_once(',')
}

/// Decode a WHATWG Fetch §6 `data:` URL with an optional `max_bytes` cap
/// enforced before full allocation to prevent memory spikes on oversized URLs.
pub fn decode_data_url_bounded(
    url: &str,
    max_bytes: Option<usize>,
) -> Result<DecodedDataUrl, DataUrlError> {
    decode_data_url_with_options(url, max_bytes, true)
}

/// Same decoder as [`decode_data_url_bounded`], with configurable `#fragment`
/// stripping (`false` preserves literal `#id` / `#rrggbb` in raw `data:text/html,…`
/// navigation inputs).
pub fn decode_data_url_with_options(
    url: &str,
    max_bytes: Option<usize>,
    strip_fragment: bool,
) -> Result<DecodedDataUrl, DataUrlError> {
    let (raw_meta, payload) =
        split_data_url(url, strip_fragment).ok_or(DataUrlError::InvalidSyntax)?;
    let meta = parse_data_url_mime(raw_meta);

    if let Some(limit) = max_bytes {
        if meta.is_base64 {
            // Maximum non-whitespace base64 chars that can decode to `limit` bytes:
            // ceil(limit / 3) * 4 + 2 padding chars.
            let max_b64_chars = (limit / 3).saturating_mul(4).saturating_add(6);
            // Reject obviously gigantic raw payloads before scanning.
            if payload.len() > limit.saturating_mul(4).saturating_add(4096) {
                return Err(DataUrlError::TooLarge);
            }
            let mut clean = Vec::with_capacity(payload.len().min(max_b64_chars));
            let raw = payload.as_bytes();
            let mut i = 0;
            while i < raw.len() {
                let b = if raw[i] == b'%' && i + 2 < raw.len() {
                    if let (Some(hi), Some(lo)) = (hex_nibble(raw[i + 1]), hex_nibble(raw[i + 2])) {
                        i += 3;
                        (hi << 4) | lo
                    } else {
                        let v = raw[i];
                        i += 1;
                        v
                    }
                } else {
                    let v = raw[i];
                    i += 1;
                    v
                };
                if is_ascii_ws(b) {
                    continue;
                }
                if clean.len() >= max_b64_chars {
                    return Err(DataUrlError::TooLarge);
                }
                clean.push(b);
            }
            let bytes = forgiving_base64_decode(&clean).ok_or(DataUrlError::InvalidBase64)?;
            if bytes.len() > limit {
                return Err(DataUrlError::TooLarge);
            }
            return Ok(DecodedDataUrl { meta, bytes });
        } else {
            if payload.len() > limit.saturating_mul(3).saturating_add(16) {
                return Err(DataUrlError::TooLarge);
            }
            let mut bytes = Vec::with_capacity(payload.len().min(limit));
            if !percent_decode_into(payload.as_bytes(), limit, &mut bytes) {
                return Err(DataUrlError::TooLarge);
            }
            return Ok(DecodedDataUrl { meta, bytes });
        }
    }

    let decoded_payload = percent_decode_bytes(payload);
    let bytes = if meta.is_base64 {
        forgiving_base64_decode(&decoded_payload).ok_or(DataUrlError::InvalidBase64)?
    } else {
        decoded_payload
    };
    Ok(DecodedDataUrl { meta, bytes })
}

/// Decode a WHATWG Fetch §6 `data:` URL into `(normalized_mime, bytes)`.
pub fn decode_data_url(url: &str) -> Option<(String, Vec<u8>)> {
    decode_data_url_bounded(url, None)
        .ok()
        .map(|d| (d.meta.mime, d.bytes))
}

/// Decode only the first `max_decoded_bytes` of a `data:` URL payload (e.g.
/// 24 bytes for a PNG IHDR header) without decoding megabytes of base64.
pub fn decode_data_url_prefix(
    url: &str,
    max_decoded_bytes: usize,
) -> Option<(DataUrlMeta, Vec<u8>)> {
    let (raw_meta, payload) = split_data_url(url, true)?;
    let meta = parse_data_url_mime(raw_meta);
    if max_decoded_bytes == 0 {
        return Some((meta, Vec::new()));
    }
    if meta.is_base64 {
        // Every 4 non-whitespace base64 chars produce 3 decoded bytes.
        let need_chars = max_decoded_bytes.div_ceil(3).saturating_mul(4);
        let mut prefix = Vec::with_capacity(need_chars);
        let raw = payload.as_bytes();
        let mut i = 0;
        while i < raw.len() && prefix.len() < need_chars {
            let b = if raw[i] == b'%' && i + 2 < raw.len() {
                if let (Some(hi), Some(lo)) = (hex_nibble(raw[i + 1]), hex_nibble(raw[i + 2])) {
                    i += 3;
                    (hi << 4) | lo
                } else {
                    let v = raw[i];
                    i += 1;
                    v
                }
            } else {
                let v = raw[i];
                i += 1;
                v
            };
            if !is_ascii_ws(b) {
                prefix.push(b);
            }
        }
        let mut bytes = forgiving_base64_decode(&prefix)?;
        bytes.truncate(max_decoded_bytes);
        Some((meta, bytes))
    } else {
        let mut out = Vec::with_capacity(max_decoded_bytes.min(payload.len()));
        let raw = payload.as_bytes();
        let mut i = 0;
        while i < raw.len() && out.len() < max_decoded_bytes {
            let b = if raw[i] == b'%' && i + 2 < raw.len() {
                if let (Some(hi), Some(lo)) = (hex_nibble(raw[i + 1]), hex_nibble(raw[i + 2])) {
                    i += 3;
                    (hi << 4) | lo
                } else {
                    let v = raw[i];
                    i += 1;
                    v
                }
            } else {
                let v = raw[i];
                i += 1;
                v
            };
            out.push(b);
        }
        Some((meta, out))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whatwg_data_url_mime_and_fragment_semantics() {
        let (mime, bytes) = decode_data_url("data:,hello%20world#frag").unwrap();
        assert_eq!(mime, "text/plain;charset=US-ASCII");
        assert_eq!(bytes, b"hello world");

        let (mime, bytes) =
            decode_data_url("DATA:text/javascript;charset=utf-8;BASE64,Y29uc3QgeCA9IDE7#x")
                .unwrap();
        assert_eq!(mime, "text/javascript;charset=utf-8");
        assert_eq!(bytes, b"const x = 1;");

        // Percent-encoded whitespace inside base64 payload (WHATWG Fetch §6 decodes %XX before base64).
        let (mime, bytes) = decode_data_url("data:text/plain;base64,SGVs%20bG8=").unwrap();
        assert_eq!(mime, "text/plain");
        assert_eq!(bytes, b"Hello");

        // Unpadded base64 is accepted by forgiving-base64; length % 4 == 1 is rejected.
        assert_eq!(decode_data_url("data:;base64,SGVsbG8").unwrap().1, b"Hello");
        assert!(decode_data_url("data:;base64,A").is_none());
        assert!(decode_data_url("data:;base64,SGV=bG8=").is_none());
    }

    #[test]
    fn bounded_decode_enforces_size_limit_before_allocating() {
        let huge = format!("data:application/octet-stream;base64,{}", "A".repeat(2048));
        assert_eq!(
            decode_data_url_bounded(&huge, Some(64)),
            Err(DataUrlError::TooLarge)
        );
        let ok = decode_data_url_bounded("data:application/json;base64,e30=", Some(2)).unwrap();
        assert_eq!(ok.meta.mime, "application/json");
        assert_eq!(ok.bytes, b"{}");
    }

    #[test]
    fn prefix_decode_reads_header_without_decoding_tail() {
        // 32 valid base64 chars (= 24 bytes) followed by invalid tail should still
        // decode the first 24 bytes cleanly.
        let header_b64 = "iVBORw0KGgoAAAANSUhEUgAAAAIAAAAB"; // 32 chars = 24 bytes
        let url = format!("data:image/png;base64,{header_b64}!!!IGNORED_TAIL!!!");
        let (meta, bytes) = decode_data_url_prefix(&url, 24).unwrap();
        assert_eq!(meta.mime, "image/png");
        assert!(meta.is_base64);
        assert_eq!(bytes.len(), 24);
        assert!(bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]));
    }
}
