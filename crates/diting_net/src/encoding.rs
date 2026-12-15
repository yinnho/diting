//! Charset detection and decoding for HTTP response bodies.
//!
//! Issue #113: upstream used to call `String::from_utf8_lossy` on every
//! response body, which silently corrupts every non-UTF-8 page (GBK, Big5,
//! Shift-JIS, Windows-125x, EUC-KR, ISO-8859-x). Picking the right decoder
//! is required for scraping non-Latin sites at all.
//!
//! Detection order, mirroring real browsers (HTML5 spec § 8.2.2.4):
//!   1. `Content-Type: text/html; charset=...` from the HTTP response header.
//!   2. `<meta charset="...">` or `<meta http-equiv="Content-Type" content="text/html; charset=...">`
//!      sniffed from the first 1024 bytes of the body.
//!   3. Default UTF-8.
//!
//! For non-HTML resources (JS, CSS, JSON), only steps 1 and 3 apply.

use encoding_rs::{DecoderResult, EncoderResult, Encoding, UTF_8};

/// Stateful streaming `TextDecoder` backed by `encoding_rs::Decoder` so
/// multibyte state, split BOMs, and fatal-error resets follow WHATWG Encoding.
pub struct StreamTextDecoder {
    inner: encoding_rs::Decoder,
}

impl StreamTextDecoder {
    pub fn new(label: &str, ignore_bom: bool) -> Option<Self> {
        let enc = Encoding::for_label(label.as_bytes())?;
        let inner = if ignore_bom {
            enc.new_decoder_without_bom_handling()
        } else {
            enc.new_decoder_with_bom_removal()
        };
        Some(Self { inner })
    }

    pub fn decode(&mut self, bytes: &[u8], fatal: bool, last: bool) -> Option<String> {
        let mut out = String::new();
        let mut input = bytes;
        loop {
            let cap = if fatal {
                self.inner
                    .max_utf8_buffer_length_without_replacement(input.len())?
            } else {
                self.inner.max_utf8_buffer_length(input.len())?
            };
            out.reserve(cap.max(16));
            if fatal {
                let (res, read) = self
                    .inner
                    .decode_to_string_without_replacement(input, &mut out, last);
                input = &input[read..];
                match res {
                    DecoderResult::InputEmpty => return Some(out),
                    DecoderResult::OutputFull => continue,
                    DecoderResult::Malformed(_, _) => return None,
                }
            } else {
                let (res, read, _) = self.inner.decode_to_string(input, &mut out, last);
                input = &input[read..];
                match res {
                    encoding_rs::CoderResult::InputEmpty => return Some(out),
                    encoding_rs::CoderResult::OutputFull => continue,
                }
            }
        }
    }
}

/// WHATWG canonical (lowercased) name for an encoding label, or None if the
/// label is not a known encoding. Backs `TextDecoder`'s label validation and
/// its `.encoding` property.
pub fn label_name(label: &str) -> Option<String> {
    Encoding::for_label(label.as_bytes()).map(|e| e.name().to_ascii_lowercase())
}

/// Decode `bytes` with an explicit encoding label, with TextDecoder semantics.
/// Returns None when the label is unknown, or (when `fatal`) when the input is
/// not valid in that encoding. Non-fatal decoding replaces errors with U+FFFD.
pub fn decode_with_label(
    label: &str,
    bytes: &[u8],
    fatal: bool,
    ignore_bom: bool,
) -> Option<String> {
    let enc = Encoding::for_label(label.as_bytes())?;
    let mut dec = if ignore_bom {
        enc.new_decoder_without_bom_handling()
    } else {
        enc.new_decoder_with_bom_removal()
    };
    if fatal {
        let capacity = dec.max_utf8_buffer_length_without_replacement(bytes.len())?;
        let mut out = String::with_capacity(capacity);
        let (res, _) = dec.decode_to_string_without_replacement(bytes, &mut out, true);
        match res {
            DecoderResult::InputEmpty => Some(out),
            _ => None,
        }
    } else {
        // Non-fatal still needs the guaranteed-sufficient bound: legacy
        // single-byte encodings expand one byte to three UTF-8 bytes
        // (windows-1252 0x80 = U+20AC) and each malformed sequence becomes a
        // 3-byte U+FFFD. 2×input+1 runs out and decode_to_string reports
        // OutputFull — which this path discarded, silently truncating the
        // result. None (capacity overflow on an absurd size) reports
        // undecodable instead of truncating.
        let capacity = dec.max_utf8_buffer_length(bytes.len())?;
        let mut out = String::with_capacity(capacity);
        let _ = dec.decode_to_string(bytes, &mut out, true);
        Some(out)
    }
}

/// Decode an HTTP response body. `content_type_header` is the raw header
/// value if present (e.g. `text/html; charset=gbk`). For HTML resources,
/// the parser also sniffs `<meta charset>` in the first 1KB.
pub fn decode_response(bytes: &[u8], content_type_header: Option<&str>) -> String {
    let (encoding, _) = detect_encoding(bytes, content_type_header);
    let (cow, _, _) = encoding.decode(bytes);
    cow.into_owned()
}

/// Like `decode_response`, but also returns the WHATWG canonical name of the
/// encoding that was used (e.g. "EUC-JP", "Shift_JIS", "UTF-8"). Callers use
/// the name to expose `document.characterSet` and to do document-encoding-aware
/// URL query serialization (the WHATWG "encoding override").
pub fn decode_response_with_name(
    bytes: &[u8],
    content_type_header: Option<&str>,
) -> (String, &'static str) {
    let (encoding, _) = detect_encoding(bytes, content_type_header);
    let (cow, _, _) = encoding.decode(bytes);
    (cow.into_owned(), encoding.name())
}

/// Chromium DevTools response-body policy for `Network.getResponseBody` /
/// `Fetch.takeResponseBodyAsStream`: a body travels as text when its MIME
/// family has a text decoder and decoding it (explicit `charset`, else the
/// family's default) is replacement-free; opaque or undecodable bodies travel
/// base64. Returns the decoded text, or None when the caller must store
/// base64.
///
/// Verified against raw CDP on headless Chrome 152 (2026-09-02):
///   text/html; charset=GBK   + GBK bytes  -> decoded text, base64Encoded=false
///   text/plain; charset=gbk  + GBK bytes  -> decoded text, base64Encoded=false
///   application/json         + [0xFF]     -> base64
///   application/octet-stream + bytes      -> base64
///   text/plain (no charset)  + [0x81 0x8D]-> text (windows-1252 is a total decoder)
///   no Content-Type at all   + [0x81 0x8D]-> text
pub fn decode_devtools_body(bytes: &[u8], content_type: Option<&str>) -> Option<String> {
    if bytes.is_empty() {
        return Some(String::new());
    }
    let header = content_type.unwrap_or("");
    let mime = header
        .split(';')
        .next()
        .unwrap_or(header)
        .trim()
        .to_ascii_lowercase();

    // MIME family first: a charset parameter on a binary type does not make
    // it text. No Content-Type at all behaves like plain text in Chrome.
    let family: DevtoolsFamily = if mime.is_empty() {
        Some(DevtoolsFamily::Plain)
    } else if mime == "text/html" {
        Some(DevtoolsFamily::Html)
    } else if mime == "application/json"
        || mime.ends_with("+json")
        || mime.contains("javascript")
        || mime.contains("ecmascript")
        || mime == "application/xml"
        || mime.ends_with("+xml")
        || mime == "image/svg+xml"
    {
        Some(DevtoolsFamily::Utf8)
    } else if mime == "text/vtt" {
        None
    } else if mime.starts_with("text/") {
        Some(DevtoolsFamily::Plain)
    } else {
        None
    }?;

    let label = match family {
        DevtoolsFamily::Html => {
            let (encoding, _) = detect_encoding(bytes, Some(header));
            return decode_fatal(encoding, bytes);
        }
        DevtoolsFamily::Utf8 => {
            charset_from_content_type(header).unwrap_or_else(|| "utf-8".to_string())
        }
        DevtoolsFamily::Plain => {
            charset_from_content_type(header).unwrap_or_else(|| "windows-1252".to_string())
        }
    };
    decode_with_label(&label, bytes, true, false)
}

#[derive(Clone, Copy)]
enum DevtoolsFamily {
    Html,
    Utf8,
    Plain,
}

fn decode_fatal(encoding: &'static Encoding, bytes: &[u8]) -> Option<String> {
    let mut dec = encoding.new_decoder();
    let capacity = dec.max_utf8_buffer_length_without_replacement(bytes.len())?;
    let mut out = String::with_capacity(capacity);
    let (res, _) = dec.decode_to_string_without_replacement(bytes, &mut out, true);
    (res == DecoderResult::InputEmpty).then_some(out)
}

const PCT_HEX: &[u8; 16] = b"0123456789ABCDEF";

fn push_pct(out: &mut String, b: u8) {
    out.push('%');
    out.push(PCT_HEX[(b >> 4) as usize] as char);
    out.push(PCT_HEX[(b & 0x0F) as usize] as char);
}

/// Append a byte to a URL query string, percent-encoding it when it is in the
/// WHATWG query percent-encode set (C0 controls, space, `"`, `#`, `<`, `>`,
/// >= 0x7F), plus `'` for special schemes (the special-query set).
fn push_query_byte(out: &mut String, b: u8, special: bool) {
    let must_encode =
        b <= 0x20 || b >= 0x7F || matches!(b, 0x22 | 0x23 | 0x3C | 0x3E) || (special && b == 0x27);
    if must_encode {
        push_pct(out, b);
    } else {
        out.push(b as char);
    }
}

/// Append a byte using WHATWG `application/x-www-form-urlencoded` byte
/// serialization rules (`0x20` -> `+`, unreserved -> literal, else `%XX`).
fn push_form_byte(out: &mut String, b: u8) {
    if b == 0x20 {
        out.push('+');
    } else if b.is_ascii_alphanumeric() || matches!(b, b'*' | b'-' | b'.' | b'_') {
        out.push(b as char);
    } else {
        push_pct(out, b);
    }
}

/// WHATWG Encoding §4.2 "get an output encoding" (retaining `x-user-defined`
/// which `encoding_rs::Encoding::output_encoding()` folds into UTF-8).
fn whatwg_output_encoding(enc: &'static Encoding) -> &'static Encoding {
    if enc == encoding_rs::X_USER_DEFINED {
        encoding_rs::X_USER_DEFINED
    } else {
        enc.output_encoding()
    }
}

fn encode_with_output_encoding<F: FnMut(&mut String, u8)>(
    out: &mut String,
    text: &str,
    enc: &'static Encoding,
    mut emit: F,
) {
    let out_enc = whatwg_output_encoding(enc);
    if out_enc == encoding_rs::X_USER_DEFINED {
        for ch in text.chars() {
            let cp = ch as u32;
            if cp <= 0x7F {
                emit(out, cp as u8);
            } else if (0xF780..=0xF7FF).contains(&cp) {
                emit(out, (cp - 0xF700) as u8);
            } else {
                out.push_str(&format!("%26%23{cp}%3B"));
            }
        }
        return;
    }
    let mut encoder = out_enc.new_encoder();
    let mut input = text;
    let mut buf = [0u8; 256];
    loop {
        let (result, read, written) =
            encoder.encode_from_utf8_without_replacement(input, &mut buf, true);
        for &b in &buf[..written] {
            emit(out, b);
        }
        input = &input[read..];
        match result {
            EncoderResult::InputEmpty => break,
            EncoderResult::OutputFull => continue,
            EncoderResult::Unmappable(c) => {
                out.push_str(&format!("%26%23{}%3B", c as u32));
            }
        }
    }
}

/// WHATWG URL "percent-encode after encoding" for the query component, using a
/// document encoding override (`label`). Encodes the entire query through the
/// target output encoding (so stateful encodings like ISO-2022-JP and trail
/// bytes in Big5/Shift_JIS match WHATWG URL §4.3) and applies the (special-)
/// query percent-encode set to the encoded bytes.
pub fn url_encode_query(query: &str, label: &str, special: bool) -> Option<String> {
    let enc = Encoding::for_label(label.as_bytes())?;
    let mut out = String::with_capacity(query.len() * 3);
    encode_with_output_encoding(&mut out, query, enc, |dst, b| {
        push_query_byte(dst, b, special)
    });
    Some(out)
}

fn normalize_form_crlf(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\r' {
            out.push_str("\r\n");
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
        } else if c == '\n' {
            out.push_str("\r\n");
        } else {
            out.push(c);
        }
    }
    out
}

/// Serialize HTML form `(name, value)` pairs as `application/x-www-form-urlencoded`
/// per HTML §4.10.21.4 + URL §5.2, honoring `<form accept-charset>` with fallback
/// to `document.characterSet` and WHATWG output-encoding NCR fallback (`&#N;`).
pub fn form_urlencode_pairs(
    pairs: &[(String, String)],
    accept_charset: &str,
    doc_encoding: &str,
) -> String {
    let chosen = accept_charset
        .split(|c: char| c.is_ascii_whitespace() || c == ',')
        .find_map(|tok| {
            let t = tok.trim();
            (!t.is_empty()).then(|| Encoding::for_label(t.as_bytes()))?
        })
        .or_else(|| Encoding::for_label(doc_encoding.trim().as_bytes()))
        .unwrap_or(UTF_8);
    let out_enc = whatwg_output_encoding(chosen);
    let mut out = String::new();
    for (idx, (raw_name, raw_val)) in pairs.iter().enumerate() {
        if idx > 0 {
            out.push('&');
        }
        let name = normalize_form_crlf(raw_name);
        let val = if raw_name == "_charset_" && raw_val.is_empty() {
            out_enc.name().to_string()
        } else {
            normalize_form_crlf(raw_val)
        };
        encode_with_output_encoding(&mut out, &name, out_enc, push_form_byte);
        out.push('=');
        encode_with_output_encoding(&mut out, &val, out_enc, push_form_byte);
    }
    out
}

/// Decode an iframe HTTP response body with exact WHATWG charset detection and
/// single-BOM stripping:
/// - JSON (`application/json`, `text/json`, `*+json`) is always UTF-8 (RFC 8259).
/// - `text/plain` follows BOM -> `Content-Type` charset -> parent encoding -> UTF-8.
/// - HTML follows BOM -> `Content-Type` charset -> `<meta charset>` -> parent encoding -> UTF-8.
///
/// Returns `(decoded_text, canonical_charset_name, wrap_as_pre)`.
pub fn decode_iframe_document(
    bytes: &[u8],
    content_type: Option<&str>,
    parent_encoding: Option<&str>,
) -> (String, &'static str, bool) {
    let essence = content_type
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let is_json =
        essence == "application/json" || essence == "text/json" || essence.ends_with("+json");
    if is_json {
        let (cow, _) = UTF_8.decode_with_bom_removal(bytes);
        return (cow.into_owned(), UTF_8.name(), true);
    }
    let is_xml = essence == "application/xml" || essence == "text/xml" || essence.ends_with("+xml");
    if is_xml {
        let enc = if let Some((bom_enc, _)) = Encoding::for_bom(bytes) {
            bom_enc
        } else if let Some(cs) = content_type.and_then(charset_from_content_type) {
            Encoding::for_label(cs.as_bytes()).unwrap_or(UTF_8)
        } else {
            UTF_8
        };
        let (cow, _) = enc.decode_with_bom_removal(bytes);
        return (cow.into_owned(), enc.name(), false);
    }
    let is_plain = essence == "text/plain";
    let enc = if let Some((bom_enc, _)) = Encoding::for_bom(bytes) {
        bom_enc
    } else if let Some(cs) = content_type.and_then(charset_from_content_type) {
        Encoding::for_label(cs.as_bytes()).unwrap_or_else(|| {
            parent_encoding
                .and_then(|p| Encoding::for_label(p.trim().as_bytes()))
                .unwrap_or(UTF_8)
        })
    } else if !is_plain {
        sniff_meta_charset(bytes)
            .or_else(|| parent_encoding.and_then(|p| Encoding::for_label(p.trim().as_bytes())))
            .unwrap_or(UTF_8)
    } else {
        parent_encoding
            .and_then(|p| Encoding::for_label(p.trim().as_bytes()))
            .unwrap_or(UTF_8)
    };
    let (cow, _) = enc.decode_with_bom_removal(bytes);
    (cow.into_owned(), enc.name(), is_plain)
}

/// Same as `decode_response` but skips the `<meta charset>` sniff. Use for
/// non-HTML resources where embedded HTML meta tags are not authoritative
/// (script and style bodies, JSON, plain text).
pub fn decode_non_html(bytes: &[u8], content_type_header: Option<&str>) -> String {
    if let Some((enc, _)) = Encoding::for_bom(bytes) {
        let (cow, _, _) = enc.decode(bytes);
        return cow.into_owned();
    }
    let encoding = content_type_header
        .and_then(charset_from_content_type)
        .and_then(|name| Encoding::for_label(name.as_bytes()))
        .unwrap_or(UTF_8);
    let (cow, _, _) = encoding.decode(bytes);
    cow.into_owned()
}

/// Decode CSS stylesheet bytes per CSS Syntax Level 3 §8.2 & WHATWG Encoding:
/// 1. BOM (`UTF-8`, `UTF-16BE`, `UTF-16LE`)
/// 2. HTTP `Content-Type` `charset=` parameter
/// 3. Exact `@charset "<label>";` prefix in the first 1024 bytes (`UTF-16*` -> `UTF-8`)
/// 4. Environment (owning document / parent stylesheet) encoding
/// 5. `UTF-8`
pub fn decode_css_stylesheet(
    bytes: &[u8],
    content_type_header: Option<&str>,
    environment_encoding: Option<&str>,
) -> (String, &'static str) {
    if let Some((enc, _)) = Encoding::for_bom(bytes) {
        let (text, actual, _) = enc.decode(bytes);
        return (text.into_owned(), actual.name());
    }
    let fallback = content_type_header
        .and_then(charset_from_content_type)
        .and_then(|name| Encoding::for_label(name.as_bytes()))
        .or_else(|| sniff_css_at_charset(bytes))
        .or_else(|| environment_encoding.and_then(|name| Encoding::for_label(name.as_bytes())))
        .unwrap_or(UTF_8);
    let (text, actual, _) = fallback.decode(bytes);
    (text.into_owned(), actual.name())
}

fn sniff_css_at_charset(bytes: &[u8]) -> Option<&'static Encoding> {
    let prefix = bytes[..bytes.len().min(1024)].strip_prefix(b"@charset \"")?;
    let end = prefix.iter().position(|&b| b == b'"')?;
    if !prefix[end..].starts_with(b"\";") || !prefix[..end].is_ascii() {
        return None;
    }
    let enc = Encoding::for_label(&prefix[..end])?;
    Some(
        if enc == encoding_rs::UTF_16BE || enc == encoding_rs::UTF_16LE {
            UTF_8
        } else {
            enc
        },
    )
}

/// Resolve the encoding to use for an HTML response, mirroring the WHATWG HTML
/// §13.2.3.2 detection order (BOM -> HTTP Content-Type -> `<meta>` tokenizer
/// prescan -> UTF-8 default). Returns the encoding and a tag describing where
/// it was picked from.
pub fn detect_encoding(
    bytes: &[u8],
    content_type_header: Option<&str>,
) -> (&'static Encoding, &'static str) {
    if let Some((enc, _)) = Encoding::for_bom(bytes) {
        return (enc, "bom");
    }
    if let Some(charset) = content_type_header.and_then(charset_from_content_type) {
        if let Some(enc) = Encoding::for_label(charset.as_bytes()) {
            return (enc, "content-type");
        }
    }
    if let Some(enc) = sniff_meta_charset(bytes) {
        return (enc, "meta-charset");
    }
    (UTF_8, "default-utf8")
}

/// Pull the `charset=` parameter out of a Content-Type header value.
fn charset_from_content_type(header: &str) -> Option<String> {
    for part in header.split(';') {
        let trimmed = part.trim();
        if let Some(rest) = trimmed
            .strip_prefix("charset=")
            .or_else(|| trimmed.strip_prefix("Charset="))
        {
            // Strip surrounding quotes if present.
            let value = rest.trim_matches(|c: char| c == '"' || c == '\'').trim();
            if !value.is_empty() {
                return Some(value.to_ascii_lowercase());
            }
        }
        // Some servers send `Content-Type: text/html; CHARSET = gbk`.
        let lower = trimmed.to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix("charset") {
            let rest = rest.trim_start();
            if let Some(rest) = rest.strip_prefix('=') {
                let value = rest.trim().trim_matches(|c: char| c == '"' || c == '\'');
                if !value.is_empty() {
                    return Some(value.to_ascii_lowercase());
                }
            }
        }
    }
    None
}

/// WHATWG HTML §13.2.3.2 prescan charset overrides: UTF-16 labels in ASCII
/// `<meta>` tags rewrite to UTF-8, and `x-user-defined` rewrites to windows-1252.
fn prescan_charset_override(enc: &'static Encoding) -> &'static Encoding {
    if enc == encoding_rs::UTF_16BE || enc == encoding_rs::UTF_16LE {
        UTF_8
    } else if enc == encoding_rs::X_USER_DEFINED {
        encoding_rs::WINDOWS_1252
    } else {
        enc
    }
}

fn find_raw_end_tag(bytes: &[u8], mut i: usize, tag_lower: &[u8]) -> usize {
    let n = tag_lower.len();
    while i + 2 + n < bytes.len() {
        if bytes[i] == b'<'
            && bytes[i + 1] == b'/'
            && bytes[i + 2..i + 2 + n].eq_ignore_ascii_case(tag_lower)
            && matches!(
                bytes.get(i + 2 + n),
                Some(b'\t' | b'\n' | b'\x0C' | b'\r' | b' ' | b'/' | b'>')
            )
        {
            return i;
        }
        i += 1;
    }
    bytes.len()
}

/// Tokenizer-aware HTML `<meta>` charset prescan (WHATWG HTML §13.2.3.2 +
/// Blink head-continuation rule):
/// - Skips HTML comments `<!-- ... -->`, `<!...>` / `<?...>` declarations, and
///   rawtext / script / rcdata element bodies (`<script>`, `<style>`, `<title>`,
///   `<noscript>`, `<textarea>`, `<xmp>`, `<iframe>`, `<noembed>`, `<noframes>`).
/// - Respects single/double-quoted attribute values containing `>` or `;`, and
///   ignores duplicate attribute names per tag.
/// - Scans unconditionally through the first 1024 bytes, and continues past
///   1024 bytes while inside an explicitly opened `<head>` section (capped at
///   64 KiB).
fn sniff_meta_charset(bytes: &[u8]) -> Option<&'static Encoding> {
    const UNCONDITIONAL_LIMIT: usize = 1024;
    const HEAD_MAX_LIMIT: usize = 65_536;

    let max_len = bytes.len().min(HEAD_MAX_LIMIT);
    let mut i = 0usize;
    let mut in_explicit_head = false;

    while i < max_len {
        if i >= UNCONDITIONAL_LIMIT && !in_explicit_head {
            break;
        }
        let Some(rel_lt) = bytes[i..max_len].iter().position(|&b| b == b'<') else {
            break;
        };
        let tag_start = i + rel_lt;
        if tag_start >= UNCONDITIONAL_LIMIT && !in_explicit_head {
            break;
        }
        i = tag_start + 1;
        if i >= max_len {
            break;
        }

        if bytes[i] == b'!' {
            if bytes[i..max_len].starts_with(b"!--") {
                i += 3;
                if bytes[i..max_len].starts_with(b">") {
                    i += 1;
                } else if bytes[i..max_len].starts_with(b"->") {
                    i += 2;
                } else {
                    let mut closed = false;
                    while i + 2 < max_len {
                        if bytes[i] == b'-' && bytes[i + 1] == b'-' {
                            if bytes[i + 2] == b'>' {
                                i += 3;
                                closed = true;
                                break;
                            }
                            if i + 3 < max_len && bytes[i + 2] == b'!' && bytes[i + 3] == b'>' {
                                i += 4;
                                closed = true;
                                break;
                            }
                        }
                        i += 1;
                    }
                    if !closed {
                        break;
                    }
                }
            } else if let Some(gt) = bytes[i..max_len].iter().position(|&b| b == b'>') {
                i += gt + 1;
            } else {
                break;
            }
            continue;
        }

        if bytes[i] == b'?' {
            if let Some(gt) = bytes[i..max_len].iter().position(|&b| b == b'>') {
                i += gt + 1;
                continue;
            }
            break;
        }

        let is_end_tag = if bytes[i] == b'/' {
            i += 1;
            true
        } else {
            false
        };
        if i >= max_len || !bytes[i].is_ascii_alphabetic() {
            continue;
        }

        let name_start = i;
        while i < max_len
            && !matches!(
                bytes[i],
                b'\t' | b'\n' | b'\x0C' | b'\r' | b' ' | b'/' | b'>'
            )
        {
            i += 1;
        }
        let tag_name = std::str::from_utf8(&bytes[name_start..i])
            .unwrap_or("")
            .to_ascii_lowercase();

        let want_meta = !is_end_tag && tag_name == "meta";
        let mut seen_http_equiv = false;
        let mut seen_content = false;
        let mut seen_charset = false;
        let mut got_pragma = false;
        let mut need_pragma: Option<bool> = None;
        let mut charset: Option<&'static Encoding> = None;
        let mut closed_gt = false;
        while i < max_len {
            while i < max_len
                && (matches!(bytes[i], b'\t' | b'\n' | b'\x0C' | b'\r' | b' ') || bytes[i] == b'/')
            {
                i += 1;
            }
            if i >= max_len {
                break;
            }
            if bytes[i] == b'>' {
                i += 1;
                closed_gt = true;
                break;
            }
            let an_start = i;
            while i < max_len
                && !matches!(
                    bytes[i],
                    b'\t' | b'\n' | b'\x0C' | b'\r' | b' ' | b'=' | b'>' | b'/'
                )
            {
                i += 1;
            }
            let an_end = i;
            while i < max_len && matches!(bytes[i], b'\t' | b'\n' | b'\x0C' | b'\r' | b' ') {
                i += 1;
            }
            let mut val_slice: &[u8] = &[];
            if i < max_len && bytes[i] == b'=' {
                i += 1;
                while i < max_len && matches!(bytes[i], b'\t' | b'\n' | b'\x0C' | b'\r' | b' ') {
                    i += 1;
                }
                if i < max_len && (bytes[i] == b'"' || bytes[i] == b'\'') {
                    let q = bytes[i];
                    i += 1;
                    let vs = i;
                    while i < max_len && bytes[i] != q {
                        i += 1;
                    }
                    val_slice = &bytes[vs..i];
                    if i < max_len && bytes[i] == q {
                        i += 1;
                    }
                } else {
                    let vs = i;
                    while i < max_len
                        && !matches!(bytes[i], b'\t' | b'\n' | b'\x0C' | b'\r' | b' ' | b'>')
                    {
                        i += 1;
                    }
                    val_slice = &bytes[vs..i];
                }
            }
            if want_meta {
                let raw_name = &bytes[an_start..an_end];
                if !seen_http_equiv && raw_name.eq_ignore_ascii_case(b"http-equiv") {
                    seen_http_equiv = true;
                    if val_slice.eq_ignore_ascii_case(b"content-type") {
                        got_pragma = true;
                    }
                } else if !seen_content && raw_name.eq_ignore_ascii_case(b"content") {
                    seen_content = true;
                    if charset.is_none() {
                        let v = String::from_utf8_lossy(val_slice);
                        if let Some(enc) = charset_from_content_type(&v)
                            .and_then(|lbl| Encoding::for_label(lbl.as_bytes()))
                        {
                            charset = Some(enc);
                            need_pragma = Some(true);
                        }
                    }
                } else if !seen_charset && raw_name.eq_ignore_ascii_case(b"charset") {
                    seen_charset = true;
                    let v = String::from_utf8_lossy(val_slice);
                    let trimmed = v.trim();
                    if !trimmed.is_empty() {
                        charset = Encoding::for_label(trimmed.as_bytes());
                        need_pragma = Some(false);
                    }
                }
            }
        }
        if !closed_gt {
            break;
        }

        if want_meta {
            if let Some(need) = need_pragma {
                if !need || got_pragma {
                    if let Some(enc) = charset {
                        return Some(prescan_charset_override(enc));
                    }
                }
            }
        }

        if !is_end_tag && tag_name == "head" {
            in_explicit_head = true;
        } else if is_end_tag && tag_name == "head" {
            in_explicit_head = false;
        } else {
            let head_compatible = matches!(
                tag_name.as_str(),
                "script" | "noscript" | "style" | "link" | "meta" | "object" | "title" | "base"
            ) || (!is_end_tag && tag_name == "html");
            if !head_compatible {
                in_explicit_head = false;
            }
        }

        if !is_end_tag {
            match tag_name.as_str() {
                "plaintext" => break,
                "script" | "noscript" | "style" | "xmp" | "iframe" | "noembed" | "noframes"
                | "title" | "textarea" => {
                    i = find_raw_end_tag(&bytes[..max_len], i, tag_name.as_bytes());
                }
                _ => {}
            }
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_type_charset_wins() {
        let bytes = b"<html><head><meta charset=\"utf-8\"></head><body></body></html>";
        let (enc, source) = detect_encoding(bytes, Some("text/html; charset=gbk"));
        assert_eq!(enc.name(), "GBK");
        assert_eq!(source, "content-type");
    }

    #[test]
    fn content_type_quoted_charset_is_parsed() {
        let (enc, _) = detect_encoding(b"", Some("text/html; charset=\"Shift_JIS\""));
        assert_eq!(enc.name(), "Shift_JIS");
    }

    #[test]
    fn meta_charset_used_when_header_missing() {
        let bytes = b"<!doctype html><html><head><meta charset=\"big5\"></head></html>";
        let (enc, source) = detect_encoding(bytes, None);
        assert_eq!(enc.name(), "Big5");
        assert_eq!(source, "meta-charset");
    }

    #[test]
    fn meta_http_equiv_charset_is_recognized() {
        let bytes = b"<html><head><meta http-equiv=\"Content-Type\" content=\"text/html; charset=EUC-KR\"></head></html>";
        let (enc, _) = detect_encoding(bytes, None);
        assert_eq!(enc.name(), "EUC-KR");
    }

    #[test]
    fn unrelated_meta_attributes_do_not_declare_a_charset() {
        for bytes in [
            &b"<meta name=\"description\" content=\"charset=gbk\">"[..],
            &b"<meta data-charset=\"gbk\">"[..],
            &b"<metadata charset=\"gbk\">"[..],
        ] {
            let (enc, source) = detect_encoding(bytes, None);
            assert_eq!(enc.name(), "UTF-8");
            assert_eq!(source, "default-utf8");
        }
    }

    #[test]
    fn legacy_http_equiv_meta_still_declares_charset() {
        let bytes = br#"<meta http-equiv="Content-Type" content="text/html; charset=gbk">"#;
        let (enc, _) = detect_encoding(bytes, None);
        assert_eq!(enc.name(), "GBK");
    }

    #[test]
    fn no_charset_anywhere_falls_back_to_utf8() {
        let bytes = b"<html><body>hello</body></html>";
        let (enc, source) = detect_encoding(bytes, None);
        assert_eq!(enc.name(), "UTF-8");
        assert_eq!(source, "default-utf8");
    }

    #[test]
    fn decode_response_gbk_bytes_roundtrip() {
        // "你好" (ni hao) encoded as GBK = C4 E3 BA C3
        let bytes: &[u8] = &[0xC4, 0xE3, 0xBA, 0xC3];
        let s = decode_response(bytes, Some("text/html; charset=gbk"));
        assert_eq!(s, "你好");
    }

    #[test]
    fn decode_non_html_skips_meta_sniff() {
        // A JS body that happens to contain a string `<meta charset="gbk">`
        // must NOT be decoded as GBK — non-HTML resources only honor the
        // HTTP header.
        let bytes = br#"var x = '<meta charset="gbk">'; // not the real charset"#;
        let s = decode_non_html(bytes, Some("application/javascript"));
        assert!(s.contains("<meta charset="));
    }

    #[test]
    fn fatal_decode_capacity_handles_multibyte_output() {
        // Regression: the fatal path used to allocate bytes.len()+1, which
        // makes encoding_rs report OutputFull for multi-byte output ("€" is
        // 3 UTF-8 bytes from a single windows-1252 byte) and silently fail.
        assert_eq!(
            decode_with_label("windows-1252", &[0x80], true, false),
            Some("\u{20AC}".to_string())
        );
        assert_eq!(
            decode_with_label("gbk", &[0xD6, 0xD0, 0xCE, 0xC4], true, false),
            Some("中文".to_string())
        );
    }

    #[test]
    fn nonfatal_decode_capacity_handles_multibyte_output() {
        // Regression (#77): the non-fatal path sized its buffer at 2×input+1,
        // which fits only 8 of twelve U+20AC — page JS reading
        // `new TextDecoder("windows-1252").decode(Uint8Array(12).fill(0x80))`
        // got back a silently truncated string.
        let euros = "\u{20AC}".repeat(12);
        let input = [0x80u8; 12];
        assert_eq!(
            decode_with_label("windows-1252", &input, false, false),
            Some(euros)
        );
        // Out-of-range GBK lead bytes each map to U+FFFD — the same 1→3
        // growth through the replacement path, not just valid mappings.
        // (A lone 0x80 in GBK is NOT malformed — the WHATWG decoder maps it
        // straight to U+20AC, cp936 style.)
        let replaced = "\u{FFFD}".repeat(12);
        let bad = [0xFFu8; 12];
        assert_eq!(decode_with_label("gbk", &bad, false, false), Some(replaced));
    }

    #[test]
    fn devtools_body_declared_gbk_is_text() {
        let bytes: &[u8] = &[0xD6, 0xD0, 0xCE, 0xC4];
        assert_eq!(
            decode_devtools_body(bytes, Some("text/html; charset=GBK")),
            Some("中文".to_string())
        );
        assert_eq!(
            decode_devtools_body(bytes, Some("text/plain; charset=gbk")),
            Some("中文".to_string())
        );
    }

    #[test]
    fn devtools_body_json_and_binary_stay_base64() {
        // Chrome 152 verified: JSON with a stray 0xFF travels base64; so does
        // octet-stream. A charset parameter does not rescue a binary MIME.
        assert_eq!(
            decode_devtools_body(&[0xFF], Some("application/json")),
            None
        );
        assert_eq!(
            decode_devtools_body(
                &[0x00, 0x01],
                Some("application/octet-stream; charset=utf-8")
            ),
            None
        );
    }

    #[test]
    fn devtools_body_charsetless_text_uses_1252_default() {
        // Chrome 152: no charset and no Content-Type at all still return text
        // (windows-1252 is a total decoder, so this only fails per-label).
        assert_eq!(
            decode_devtools_body(&[0x81, 0x8D], Some("text/plain")),
            Some("\u{0081}\u{008D}".to_string())
        );
        assert_eq!(
            decode_devtools_body(&[0x81, 0x8D], None),
            Some("\u{0081}\u{008D}".to_string())
        );
    }

    #[test]
    fn devtools_body_undecodable_declared_text_stays_base64() {
        // Declared UTF-8 with invalid bytes: replacement-free decode fails.
        assert_eq!(
            decode_devtools_body(&[0xC4, 0xE3, 0xFF], Some("text/plain; charset=utf-8")),
            None
        );
    }

    #[test]
    fn devtools_body_empty_is_always_text() {
        assert_eq!(
            decode_devtools_body(b"", Some("application/octet-stream")),
            Some(String::new())
        );
    }

    #[test]
    fn url_encode_query_eucjp_high_bytes() {
        // U+8108 (脈) is EUC-JP CC AE; both bytes are above 0x7E so both encode.
        assert_eq!(
            url_encode_query("\u{8108}", "euc-jp", true).unwrap(),
            "%CC%AE"
        );
    }

    #[test]
    fn url_encode_query_unmappable_becomes_ncr() {
        // A code point not in shift_jis becomes the percent-encoded &#NNN;.
        // U+3402 is a CJK ext-A han char not in shift_jis.
        let got = url_encode_query("\u{3402}", "shift_jis", true).unwrap();
        assert_eq!(got, "%26%2313314%3B");
    }

    #[test]
    fn url_encode_query_big5_low_trail_byte_is_literal() {
        // U+4E00 (一) is Big5 A4 40; per WHATWG URL §4.3 "percent-encode after
        // encoding", 0x40 ('@') is not in the query percent-encode set so stays literal.
        assert_eq!(url_encode_query("\u{4e00}", "big5", true).unwrap(), "%A4@");
    }

    #[test]
    fn url_encode_query_keeps_ascii_structure() {
        // ASCII delimiters in a real query stay literal (standard query set):
        // only the non-ASCII value is re-encoded to the target charset.
        assert_eq!(
            url_encode_query("a=\u{8108}&b=c", "euc-jp", true).unwrap(),
            "a=%CC%AE&b=c"
        );
    }

    #[test]
    fn meta_sniff_only_scans_first_1kb() {
        let mut bytes = vec![b' '; 2048];
        bytes.extend_from_slice(b"<meta charset=\"gbk\">");
        let (enc, _) = detect_encoding(&bytes, None);
        // Beyond 1KB: ignored, fall back to UTF-8.
        assert_eq!(enc.name(), "UTF-8");
    }

    #[test]
    fn round20_bom_precedence_comment_script_skip_head_continuation_and_css_charset() {
        // 1. UTF-8 / UTF-16LE BOM overrides Content-Type & <meta>
        let mut utf8_bom = vec![0xEF, 0xBB, 0xBF];
        utf8_bom.extend_from_slice(b"<meta charset=\"gbk\">hello");
        let (enc, src) = detect_encoding(&utf8_bom, Some("text/html; charset=gbk"));
        assert_eq!((enc.name(), src), ("UTF-8", "bom"));

        let utf16le_bom: &[u8] = &[0xFF, 0xFE, b'h', 0x00, b'i', 0x00];
        let (txt, name) = decode_response_with_name(utf16le_bom, Some("text/html; charset=utf-8"));
        assert_eq!((txt.as_str(), name), ("hi", "UTF-16LE"));

        // 2. Comments, <script>/<title> strings, quoted `>`, utf-16->utf-8 override, and >1KB <head>
        let mut head_doc = Vec::new();
        head_doc.extend_from_slice(
            br#"<!DOCTYPE html><html><head><!-- <meta charset="windows-1252"> -->"#,
        );
        head_doc.extend_from_slice(br#"<title><meta charset="euc-jp"></title>"#);
        head_doc.extend_from_slice(br#"<script>var s = '<meta charset="shift_jis">';"#);
        head_doc.extend_from_slice(&vec![b' '; 1600]);
        head_doc.extend_from_slice(
            br#"</script><meta data-note="a>b" charset="gbk"></head><body>ok</body></html>"#,
        );
        let (enc, src) = detect_encoding(&head_doc, None);
        assert_eq!((enc.name(), src), ("GBK", "meta-charset"));

        let (enc_u16, _) = detect_encoding(b"<meta charset=\"utf-16le\">", None);
        assert_eq!(enc_u16.name(), "UTF-8");

        // 3. CSS @charset + environment fallback
        let mut gbk_css = b"@charset \"gbk\"; .t::after { content: \"".to_vec();
        gbk_css.extend_from_slice(&[0xD6, 0xD0, 0xCE, 0xC4]); // "中文" in GBK
        gbk_css.extend_from_slice(b"\"; }");
        let (decoded_css, css_enc) = decode_css_stylesheet(&gbk_css, None, Some("windows-1252"));
        assert_eq!(css_enc, "GBK");
        assert!(decoded_css.contains("中文"));
    }

    #[test]
    fn round60_sniff_meta_charset_is_linear_on_many_attributes() {
        let mut html = String::from("<!DOCTYPE html><html><head><link ");
        for i in 0..4_000 {
            html.push_str(&format!("a{i} "));
        }
        html.push_str("><meta ");
        for i in 0..3_000 {
            html.push_str(&format!("b{i}=1 "));
        }
        html.push_str("charset=\"gbk\"></head></html>");
        assert!(html.len() < 65_536);
        let start = std::time::Instant::now();
        let (enc, src) = detect_encoding(html.as_bytes(), None);
        assert_eq!((enc.name(), src), ("GBK", "meta-charset"));
        assert!(
            start.elapsed() < std::time::Duration::from_secs(2),
            "meta charset sniff took {:?}",
            start.elapsed()
        );
    }

    #[test]
    fn phase4_stream_decoder_no_cross_encoding_bom_sniff() {
        let mut gb = StreamTextDecoder::new("gb18030", false).unwrap();
        let out_gb = gb.decode(&[0xFE, 0xFF], false, true).unwrap();
        assert!(
            !out_gb.is_empty(),
            "gb18030 must not consume 0xFE 0xFF as UTF-16BE BOM"
        );

        let mut u8d = StreamTextDecoder::new("utf-8", false).unwrap();
        let chunk = u8d.decode(&[0xFF], false, false).unwrap();
        assert_eq!(
            chunk, "\u{FFFD}",
            "utf-8 must not buffer 0xFF as potential UTF-16LE BOM"
        );

        let mut bom2 = StreamTextDecoder::new("utf-8", false).unwrap();
        let out_bom = bom2
            .decode(&[0xEF, 0xBB, 0xBF, 0xEF, 0xBB, 0xBF, b'a'], false, true)
            .unwrap();
        assert_eq!(out_bom, "\u{FEFF}a");
    }

    #[test]
    fn phase4_iframe_document_xml_and_form_ncr() {
        let (_txt, enc, wrap) =
            decode_iframe_document(b"<r/>", Some("application/xml"), Some("windows-1252"));
        assert_eq!(enc, "UTF-8");
        assert!(!wrap);

        let (html, _, _) = decode_iframe_document(
            &[0xEF, 0xBB, 0xBF, 0xEF, 0xBB, 0xBF, b'x'],
            Some("text/html"),
            None,
        );
        assert_eq!(html, "\u{FEFF}x");

        let form = form_urlencode_pairs(
            &[
                ("_charset_".to_string(), String::new()),
                ("q".to_string(), "\u{3402}".to_string()),
            ],
            "shift_jis",
            "utf-8",
        );
        assert_eq!(form, "_charset_=Shift_JIS&q=%26%2313314%3B");
    }
}
