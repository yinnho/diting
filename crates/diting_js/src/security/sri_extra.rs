//! Extended Subresource Integrity helpers:
//! - RFC 9530 `Unencoded-Digest` Structured Field Dictionary verification
//! - RFC 9421 / WICG Signature-based SRI (`Signature`, `Signature-Input`, `Accept-Signature`, `ed25519-...`)
//! - W3C `Integrity-Policy` / `Integrity-Policy-Report-Only` header parsing & enforcement

use std::collections::HashMap;

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
use ed25519_dalek::{Signature, VerifyingKey};
use sha2::{Digest, Sha256, Sha384, Sha512};
use url::Url;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum HashAlgo {
    Sha256 = 1,
    Sha384 = 2,
    Sha512 = 3,
}

impl HashAlgo {
    pub fn from_prefix(s: &str) -> Option<Self> {
        if s.eq_ignore_ascii_case("sha256") {
            Some(Self::Sha256)
        } else if s.eq_ignore_ascii_case("sha384") {
            Some(Self::Sha384)
        } else if s.eq_ignore_ascii_case("sha512") {
            Some(Self::Sha512)
        } else {
            None
        }
    }

    pub fn digest(self, data: &[u8]) -> Vec<u8> {
        match self {
            Self::Sha256 => Sha256::digest(data).to_vec(),
            Self::Sha384 => Sha384::digest(data).to_vec(),
            Self::Sha512 => Sha512::digest(data).to_vec(),
        }
    }

    pub fn csp_prefix(self) -> &'static str {
        match self {
            Self::Sha256 => "sha256",
            Self::Sha384 => "sha384",
            Self::Sha512 => "sha512",
        }
    }
}

pub(crate) fn is_valid_sri_b64_syntax(s: &str) -> bool {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return false;
    }
    let no_pad = trimmed.trim_end_matches('=');
    let pad_len = trimmed.len() - no_pad.len();
    !no_pad.is_empty()
        && pad_len <= 2
        && no_pad
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'-' | b'_'))
}

pub(crate) fn decode_hash_base64(s: &str) -> Option<Vec<u8>> {
    let trimmed = s.trim();
    if !is_valid_sri_b64_syntax(trimmed) {
        return None;
    }
    let no_pad = trimmed.trim_end_matches('=');
    STANDARD
        .decode(trimmed)
        .or_else(|_| STANDARD_NO_PAD.decode(no_pad))
        .or_else(|_| URL_SAFE.decode(trimmed))
        .or_else(|_| URL_SAFE_NO_PAD.decode(no_pad))
        .ok()
}

/// Parse W3C SRI §3.3.1 hash expressions. Syntactically valid tokens with a
/// recognized algorithm (`sha256`/`sha384`/`sha512`) are retained even if
/// base64 byte-length decoding fails (`None`), so strongest-algorithm selection
/// never silently falls back to a weaker matching hash.
pub(crate) fn parse_sri_tokens(integrity_metadata: &str) -> Vec<(HashAlgo, Option<Vec<u8>>)> {
    integrity_metadata
        .split_ascii_whitespace()
        .filter_map(|raw_tok| {
            let (alg_str, b64_part) = raw_tok.split('?').next()?.split_once('-')?;
            let algo = HashAlgo::from_prefix(alg_str)?;
            if !is_valid_sri_b64_syntax(b64_part) {
                return None;
            }
            Some((algo, decode_hash_base64(b64_part)))
        })
        .collect()
}

/// True iff `integrity_metadata` contains at least one recognized SRI hash or
/// valid 32-byte `ed25519-...` key expression.
pub fn has_valid_sri_metadata(integrity_metadata: &str) -> bool {
    !parse_sri_tokens(integrity_metadata).is_empty()
        || !parse_ed25519_pubkeys(integrity_metadata).is_empty()
}

/// Verify W3C Subresource Integrity metadata (`sha256`/`sha384`/`sha512`) against `body`.
pub fn verify_subresource_integrity(body: &[u8], integrity_metadata: &str) -> bool {
    let parsed = parse_sri_tokens(integrity_metadata);
    let Some(strongest) = parsed.iter().map(|(a, _)| *a).max() else {
        return true;
    };
    let actual = strongest.digest(body);
    parsed
        .into_iter()
        .filter(|(a, _)| *a == strongest)
        .any(|(_, expected)| expected.as_deref() == Some(actual.as_slice()))
}

/// Enforce Fetch §4.9 `Cross-Origin-Resource-Policy` on cross-origin `no-cors` responses.
pub fn check_corp_headers(
    headers: &HashMap<String, String>,
    initiator_origin: &str,
    response_url: &Url,
) -> Result<(), String> {
    if !matches!(response_url.scheme(), "http" | "https") || initiator_origin.is_empty() {
        return Ok(());
    }
    let resp_origin = response_url.origin().ascii_serialization();
    if initiator_origin != "null" && initiator_origin == resp_origin {
        return Ok(());
    }
    let Some(raw_corp) = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("cross-origin-resource-policy"))
        .map(|(_, v)| v.trim())
    else {
        return Ok(());
    };
    match raw_corp {
        "same-origin" => Err(format!(
            "Blocked by Cross-Origin-Resource-Policy: same-origin (initiator '{initiator_origin}', resource '{resp_origin}')"
        )),
        "same-site" => {
            let Ok(init_url) = Url::parse(initiator_origin) else {
                return Err(format!(
                    "Blocked by Cross-Origin-Resource-Policy: same-site (opaque initiator '{initiator_origin}')"
                ));
            };
            if !matches!(init_url.scheme(), "http" | "https") {
                return Err(format!(
                    "Blocked by Cross-Origin-Resource-Policy: same-site (non-HTTP initiator '{initiator_origin}')"
                ));
            }
            if init_url.scheme() != "https" && response_url.scheme() == "https" {
                return Err(format!(
                    "Blocked by Cross-Origin-Resource-Policy: same-site (scheme downgrade from '{initiator_origin}' to '{resp_origin}')"
                ));
            }
            let same_reg_domain = match (init_url.host_str(), response_url.host_str()) {
                (Some(ha), Some(hb)) => {
                    diting_net::registrable_domain(ha) == diting_net::registrable_domain(hb)
                }
                _ => false,
            };
            if same_reg_domain {
                Ok(())
            } else {
                Err(format!(
                    "Blocked by Cross-Origin-Resource-Policy: same-site (initiator '{initiator_origin}', resource '{resp_origin}')"
                ))
            }
        }
        _ => Ok(()),
    }
}

/// Check `X-Frame-Options` (`DENY` / `SAMEORIGIN`) against all embedding ancestor origins.
pub fn check_x_frame_options(
    xfo_header: &str,
    frame_url: Option<&Url>,
    ancestor_origins: &[String],
) -> bool {
    let mut saw_deny = false;
    let mut saw_sameorigin = false;
    for part in xfo_header.split(',') {
        let tok = part.trim();
        if tok.eq_ignore_ascii_case("DENY") {
            saw_deny = true;
        } else if tok.eq_ignore_ascii_case("SAMEORIGIN") {
            saw_sameorigin = true;
        }
    }
    if saw_deny {
        return false;
    }
    if saw_sameorigin {
        let Some(fu) = frame_url else {
            return false;
        };
        let target_origin = fu.origin().ascii_serialization();
        if target_origin == "null" {
            return false;
        }
        return ancestor_origins
            .iter()
            .all(|anc| !anc.is_empty() && anc != "null" && *anc == target_origin);
    }
    true
}

/// Parse ASCII-whitespace-separated `ed25519-<base64>` 32-byte public keys from an
/// SRI `integrity` attribute/option (stripping optional `?options` suffix per W3C SRI §3.3.1).
/// Deduplicates keys by canonical base64 while preserving first-seen order.
pub fn parse_ed25519_pubkeys(integrity: &str) -> Vec<(String, [u8; 32])> {
    let mut out: Vec<(String, [u8; 32])> = Vec::new();
    for raw_tok in integrity.split_ascii_whitespace() {
        let base = raw_tok.split('?').next().unwrap_or("");
        let Some((alg, b64)) = base.split_once('-') else {
            continue;
        };
        if !alg.eq_ignore_ascii_case("ed25519") {
            continue;
        }
        let Ok(bytes) = STANDARD.decode(b64) else {
            continue;
        };
        if bytes.len() != 32 {
            continue;
        }
        let mut arr = [0u8; 32];
        arr.copy_from_slice(&bytes);
        let canon = STANDARD.encode(arr);
        if !out.iter().any(|(k, _)| k == &canon) {
            out.push((canon, arr));
        }
    }
    out
}

/// Construct the RFC 9421 `Accept-Signature` request header value from an SRI `integrity` string.
/// Returns empty string if no valid 32-byte `ed25519-...` key is present.
pub fn build_accept_signature_header(integrity: &str) -> String {
    let keys = parse_ed25519_pubkeys(integrity);
    if keys.is_empty() {
        return String::new();
    }
    keys.iter()
        .enumerate()
        .map(|(i, (b64, _))| {
            format!(r#"sig{i}=("unencoded-digest";sf);keyid="{b64}";tag="ed25519-integrity""#)
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn is_sf_key(s: &str) -> bool {
    let mut bytes = s.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    if !(first.is_ascii_lowercase() || first == b'*') {
        return false;
    }
    bytes.all(|b| {
        b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-' | b'.' | b'*')
    })
}

/// Parse an RFC 9530 `Unencoded-Digest` Structured Field Dictionary into ordered `(alg, bytes)` entries,
/// overwriting duplicate keys in place (RFC 8941 §3.2) and returning `None` if malformed.
fn parse_unencoded_digest_dict(raw: &str) -> Option<Vec<(String, Vec<u8>)>> {
    let mut entries: Vec<(String, Vec<u8>)> = Vec::new();
    for member in raw.split(',') {
        let member = member.trim();
        if member.is_empty() {
            return None;
        }
        let (raw_key, raw_val) = member.split_once('=')?;
        let key = raw_key.trim();
        if !is_sf_key(key) {
            return None;
        }
        // Optional `;params` may follow the closing `:`.
        let val_part = raw_val.split(';').next().unwrap_or("").trim();
        let b64 = val_part.strip_prefix(':')?.strip_suffix(':')?;
        let bytes = STANDARD.decode(b64.trim()).ok()?;
        if let Some(existing) = entries.iter_mut().find(|(k, _)| k == key) {
            existing.1 = bytes;
        } else {
            entries.push((key.to_string(), bytes));
        }
    }
    Some(entries)
}

fn serialize_unencoded_digest_sf(entries: &[(String, Vec<u8>)]) -> String {
    entries
        .iter()
        .map(|(k, bytes)| format!("{k}=:{}:", STANDARD.encode(bytes)))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Collect all header values matching `name` (case-insensitive), joined with `, `.
fn header_ci<'a>(headers: &'a HashMap<String, String>, name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

/// Verify RFC 9530 `Unencoded-Digest` header against `body`.
/// Per spec, syntactically malformed headers or unknown algorithms are ignored;
/// if any recognized `sha-256`, `sha-384`, or `sha-512` digest mismatches `body`, returns `Err`.
pub fn verify_unencoded_digest_headers(
    headers: &HashMap<String, String>,
    body: &[u8],
) -> Result<(), String> {
    let Some(raw) = header_ci(headers, "unencoded-digest") else {
        return Ok(());
    };
    let Some(entries) = parse_unencoded_digest_dict(raw) else {
        return Ok(());
    };
    for (alg, expected) in &entries {
        let actual: Vec<u8> = match alg.as_str() {
            "sha-256" => Sha256::digest(body).to_vec(),
            "sha-384" => Sha384::digest(body).to_vec(),
            "sha-512" => Sha512::digest(body).to_vec(),
            _ => continue,
        };
        if actual != *expected {
            return Err(format!("Unencoded-Digest {alg} verification failed"));
        }
    }
    Ok(())
}

/// Split a Structured Field Dictionary string at top-level commas (outside `"..."`, `(...)`, `:...:`).
fn split_sf_dict_members(input: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let bytes = input.as_bytes();
    let mut start = 0usize;
    let mut in_quotes = false;
    let mut escaped = false;
    let mut in_bytes = false;
    let mut paren_depth = 0u32;
    for (i, &b) in bytes.iter().enumerate() {
        if in_quotes {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_quotes = false;
            }
            continue;
        }
        if in_bytes {
            if b == b':' {
                in_bytes = false;
            }
            continue;
        }
        match b {
            b'"' => in_quotes = true,
            b':' => in_bytes = true,
            b'(' => paren_depth = paren_depth.saturating_add(1),
            b')' => paren_depth = paren_depth.saturating_sub(1),
            b',' if paren_depth == 0 => {
                out.push(input[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
    }
    let tail = input[start..].trim();
    if !tail.is_empty() || !out.is_empty() {
        out.push(tail);
    }
    out
}

#[derive(Debug, Clone)]
struct SfParam {
    key: String,
    /// `None` for bare boolean true (e.g. `;sf`, `;req`), `Some(raw_serialized)` otherwise.
    val: Option<String>,
    /// Unquoted string value if the parameter value was a quoted string.
    str_val: Option<String>,
}

impl SfParam {
    fn serialize(&self) -> String {
        match &self.val {
            None => format!(";{}", self.key),
            Some(v) => format!(";{}={v}", self.key),
        }
    }
}

#[derive(Debug, Clone)]
struct SigComponent {
    name: String,
    params: Vec<SfParam>,
}

impl SigComponent {
    fn serialize(&self) -> String {
        let mut s = format!("\"{}\"", self.name);
        for p in &self.params {
            s.push_str(&p.serialize());
        }
        s
    }

    fn has_bare_param(&self, key: &str) -> bool {
        self.params.iter().any(|p| p.key == key && p.val.is_none())
    }
}

#[derive(Debug, Clone)]
struct SigInputEntry {
    label: String,
    components: Vec<SigComponent>,
    params: Vec<SfParam>,
}

impl SigInputEntry {
    fn serialize_signature_params(&self) -> String {
        let mut out = String::from("(");
        for (i, c) in self.components.iter().enumerate() {
            if i > 0 {
                out.push(' ');
            }
            out.push_str(&c.serialize());
        }
        out.push(')');
        for p in &self.params {
            out.push_str(&p.serialize());
        }
        out
    }

    fn str_param(&self, key: &str) -> Option<&str> {
        self.params
            .iter()
            .rev()
            .find(|p| p.key == key)
            .and_then(|p| p.str_val.as_deref())
    }
}

fn parse_sf_quoted_string(s: &str) -> Option<(String, &str)> {
    let rest = s.strip_prefix('"')?;
    let mut out = String::new();
    let mut chars = rest.char_indices();
    while let Some((idx, ch)) = chars.next() {
        if ch == '\\' {
            let (_, next_ch) = chars.next()?;
            out.push(next_ch);
        } else if ch == '"' {
            return Some((out, &rest[idx + 1..]));
        } else {
            out.push(ch);
        }
    }
    None
}

fn parse_sf_params(mut s: &str) -> Option<(Vec<SfParam>, &str)> {
    let mut params = Vec::new();
    loop {
        let trimmed = s.trim_start_matches([' ', '\t']);
        let Some(after_semi) = trimmed.strip_prefix(';') else {
            break;
        };
        s = after_semi.trim_start_matches([' ', '\t']);
        let key_end = s
            .find(|c: char| {
                !(c.is_ascii_lowercase()
                    || c.is_ascii_digit()
                    || matches!(c, '_' | '-' | '.' | '*'))
            })
            .unwrap_or(s.len());
        let key = &s[..key_end];
        if !is_sf_key(key) {
            return None;
        }
        s = &s[key_end..];
        if let Some(after_eq) = s.strip_prefix('=') {
            if after_eq.starts_with('"') {
                let (unquoted, rem) = parse_sf_quoted_string(after_eq)?;
                let escaped = unquoted.replace('\\', "\\\\").replace('"', "\\\"");
                params.push(SfParam {
                    key: key.to_string(),
                    val: Some(format!("\"{escaped}\"")),
                    str_val: Some(unquoted),
                });
                s = rem;
            } else {
                let val_end = after_eq
                    .find([';', ' ', '\t', ')'])
                    .unwrap_or(after_eq.len());
                let raw_val = &after_eq[..val_end];
                if raw_val.is_empty() {
                    return None;
                }
                params.push(SfParam {
                    key: key.to_string(),
                    val: Some(raw_val.to_string()),
                    str_val: None,
                });
                s = &after_eq[val_end..];
            }
        } else {
            params.push(SfParam {
                key: key.to_string(),
                val: None,
                str_val: None,
            });
        }
    }
    Some((params, s))
}

fn parse_signature_input_header(raw: &str) -> Vec<SigInputEntry> {
    let mut entries: Vec<SigInputEntry> = Vec::new();
    for member in split_sf_dict_members(raw) {
        if member.is_empty() {
            continue;
        }
        let Some((label_raw, val_raw)) = member.split_once('=') else {
            continue;
        };
        let label = label_raw.trim();
        if !is_sf_key(label) {
            continue;
        }
        let Some(mut cur) = val_raw.trim().strip_prefix('(') else {
            continue;
        };
        let mut components = Vec::new();
        let mut ok = true;
        loop {
            cur = cur.trim_start_matches([' ', '\t']);
            if let Some(after_close) = cur.strip_prefix(')') {
                cur = after_close;
                break;
            }
            let Some((name, rem)) = parse_sf_quoted_string(cur) else {
                ok = false;
                break;
            };
            let Some((cparams, rem2)) = parse_sf_params(rem) else {
                ok = false;
                break;
            };
            components.push(SigComponent {
                name,
                params: cparams,
            });
            cur = rem2;
            if !(cur.is_empty()
                || cur.starts_with(' ')
                || cur.starts_with('\t')
                || cur.starts_with(')'))
            {
                ok = false;
                break;
            }
        }
        if !ok {
            continue;
        }
        let Some((params, rem)) = parse_sf_params(cur) else {
            continue;
        };
        if !rem.trim().is_empty() {
            continue;
        }
        let entry = SigInputEntry {
            label: label.to_string(),
            components,
            params,
        };
        if let Some(existing) = entries.iter_mut().find(|e| e.label == label) {
            *existing = entry;
        } else {
            entries.push(entry);
        }
    }
    entries
}

fn parse_signature_header(raw: &str) -> HashMap<String, Vec<u8>> {
    let mut map = HashMap::new();
    for member in split_sf_dict_members(raw) {
        if member.is_empty() {
            continue;
        }
        let Some((label_raw, val_raw)) = member.split_once('=') else {
            continue;
        };
        let label = label_raw.trim();
        if !is_sf_key(label) {
            continue;
        }
        let val_part = val_raw.split(';').next().unwrap_or("").trim();
        let Some(b64) = val_part.strip_prefix(':').and_then(|s| s.strip_suffix(':')) else {
            continue;
        };
        if let Ok(bytes) = STANDARD.decode(b64.trim()) {
            map.insert(label.to_string(), bytes);
        }
    }
    map
}

fn resolve_sig_component_value(
    comp: &SigComponent,
    headers: &HashMap<String, String>,
    status: u16,
    req_url: Option<&Url>,
) -> Option<String> {
    if comp.name.starts_with('@') {
        match comp.name.as_str() {
            "@status" => {
                if comp.has_bare_param("req") {
                    return None;
                }
                return Some(status.to_string());
            }
            "@authority" => {
                let u = req_url?;
                let host = u.host_str()?;
                return Some(match u.port() {
                    Some(p) => format!("{host}:{p}"),
                    None => host.to_string(),
                });
            }
            "@scheme" => {
                let u = req_url?;
                return Some(u.scheme().to_ascii_lowercase());
            }
            "@path" => {
                let u = req_url?;
                return Some(u.path().to_string());
            }
            "@query" => {
                let u = req_url?;
                return Some(format!("?{}", u.query().unwrap_or("")));
            }
            _ => return None,
        }
    }
    if comp.has_bare_param("req") {
        return None;
    }
    let raw_val = header_ci(headers, &comp.name)?;
    if comp.has_bare_param("sf") {
        if comp.name.eq_ignore_ascii_case("unencoded-digest") {
            let parsed = parse_unencoded_digest_dict(raw_val)?;
            return Some(serialize_unencoded_digest_sf(&parsed));
        }
        return Some(raw_val.trim().to_string());
    }
    Some(raw_val.trim().to_string())
}

fn build_signature_base(
    entry: &SigInputEntry,
    headers: &HashMap<String, String>,
    status: u16,
    req_url: Option<&Url>,
) -> Option<String> {
    let mut lines = Vec::with_capacity(entry.components.len() + 1);
    for comp in &entry.components {
        let val = resolve_sig_component_value(comp, headers, status, req_url)?;
        lines.push(format!("{}: {val}", comp.serialize()));
    }
    lines.push(format!(
        "\"@signature-params\": {}",
        entry.serialize_signature_params()
    ));
    Some(lines.join("\n"))
}

/// Verify both RFC 9530 `Unencoded-Digest` and WICG Signature-based SRI (`Signature` /
/// `Signature-Input` / `ed25519-...` integrity metadata) on an HTTP response.
pub fn verify_http_message_signatures(
    headers: &HashMap<String, String>,
    body: &[u8],
    status: u16,
    request_url: &str,
    integrity: &str,
    is_cors_or_same_origin: bool,
) -> Result<(), String> {
    // 1. Always enforce `Unencoded-Digest` when present.
    verify_unencoded_digest_headers(headers, body)?;

    let req_url = Url::parse(request_url).ok();
    let sig_input_raw = header_ci(headers, "signature-input");
    let sig_raw = header_ci(headers, "signature");

    let mut verified_keyids: Vec<String> = Vec::new();

    if let (Some(si_raw), Some(s_raw)) = (sig_input_raw, sig_raw) {
        let inputs = parse_signature_input_header(si_raw);
        let sigs = parse_signature_header(s_raw);
        for entry in &inputs {
            // WICG Signature-based SRI only validates `ed25519-integrity` signatures.
            if entry.str_param("tag") != Some("ed25519-integrity") {
                continue;
            }
            let Some(sig_bytes) = sigs.get(&entry.label) else {
                return Err(format!("Missing Signature member '{}'", entry.label));
            };
            let Ok(sig_arr) = <[u8; 64]>::try_from(sig_bytes.as_slice()) else {
                return Err(format!(
                    "Invalid Ed25519 signature length for '{}'",
                    entry.label
                ));
            };
            let Some(keyid_b64) = entry.str_param("keyid") else {
                return Err(format!("Missing keyid for signature '{}'", entry.label));
            };
            let Ok(pk_bytes) = STANDARD.decode(keyid_b64) else {
                return Err(format!(
                    "Invalid base64 keyid for signature '{}'",
                    entry.label
                ));
            };
            let Ok(pk_arr) = <[u8; 32]>::try_from(pk_bytes.as_slice()) else {
                return Err(format!(
                    "Invalid Ed25519 keyid length for '{}'",
                    entry.label
                ));
            };
            let Ok(vk) = VerifyingKey::from_bytes(&pk_arr) else {
                return Err(format!(
                    "Invalid Ed25519 verifying key for '{}'",
                    entry.label
                ));
            };
            let Some(sig_base) = build_signature_base(entry, headers, status, req_url.as_ref())
            else {
                return Err(format!(
                    "Failed to construct signature base for '{}'",
                    entry.label
                ));
            };
            let sig = Signature::from_bytes(&sig_arr);
            if vk.verify_strict(sig_base.as_bytes(), &sig).is_err() {
                return Err(format!(
                    "Ed25519 HTTP message signature verification failed for '{}'",
                    entry.label
                ));
            }
            verified_keyids.push(STANDARD.encode(pk_arr));
        }
    }

    // 2. Client-initiated Ed25519 integrity metadata enforcement.
    let required_keys = parse_ed25519_pubkeys(integrity);
    if !required_keys.is_empty() {
        if !is_cors_or_same_origin {
            return Err("Signature-based SRI requires CORS for cross-origin responses".to_string());
        }
        let matched = required_keys
            .iter()
            .any(|(req_b64, _)| verified_keyids.iter().any(|vk| vk == req_b64));
        if !matched {
            return Err(
                "No valid Ed25519 HTTP message signature matched requested integrity key"
                    .to_string(),
            );
        }
    }
    Ok(())
}

/// Parsed W3C `Integrity-Policy` / `Integrity-Policy-Report-Only` header.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IntegrityPolicy {
    pub block_script: bool,
    pub block_style: bool,
    pub endpoints: Vec<String>,
}

fn is_sf_token(s: &str) -> bool {
    let mut bytes = s.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == b'*') {
        return false;
    }
    bytes.all(|b| {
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
                    | b':'
                    | b'/'
            )
    })
}

fn parse_sf_inner_list_tokens(raw: &str) -> Option<Vec<String>> {
    let s = raw.trim();
    let inner = s.strip_prefix('(')?.strip_suffix(')')?;
    let mut out = Vec::new();
    for tok in inner.split_ascii_whitespace() {
        if !is_sf_token(tok) {
            return None;
        }
        out.push(tok.to_string());
    }
    Some(out)
}

/// Strictly parse an RFC 8941 `Integrity-Policy` header value.
/// Returns `None` if empty, syntactically invalid, or containing an unknown source.
pub fn parse_integrity_policy_header(raw: &str) -> Option<IntegrityPolicy> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut block_script = false;
    let mut block_style = false;
    let mut endpoints = Vec::new();
    let mut has_sources = false;
    let mut saw_inline_source = false;

    for member in split_sf_dict_members(trimmed) {
        if member.is_empty() {
            return None;
        }
        let (k_raw, v_raw) = member.split_once('=')?;
        let key = k_raw.trim();
        if !is_sf_key(key) {
            return None;
        }
        let tokens = parse_sf_inner_list_tokens(v_raw)?;
        match key {
            "blocked-destinations" => {
                block_script = false;
                block_style = false;
                for t in tokens {
                    if t == "script" {
                        block_script = true;
                    } else if t == "style" {
                        block_style = true;
                    }
                }
            }
            "sources" => {
                has_sources = true;
                saw_inline_source = false;
                for t in tokens {
                    if t == "inline" {
                        saw_inline_source = true;
                    } else {
                        // Unknown source invalidates the policy per W3C Integrity-Policy spec.
                        return None;
                    }
                }
            }
            "endpoints" => {
                endpoints = tokens;
            }
            _ => {}
        }
    }
    if has_sources && !saw_inline_source {
        return None;
    }
    if !block_script && !block_style {
        return None;
    }
    Some(IntegrityPolicy {
        block_script,
        block_style,
        endpoints,
    })
}

/// Evaluate `Integrity-Policy` and `Integrity-Policy-Report-Only` for a resource load.
/// Returns `(blocked, violated_enforced_endpoints, violated_ro_endpoints, has_enforced_violation, has_ro_violation)`.
pub fn evaluate_integrity_policies(
    enforce_hdr: &str,
    ro_hdr: &str,
    destination: &str,
    url_str: &str,
    has_cors: bool,
    has_valid_integrity: bool,
) -> (bool, Vec<String>, Vec<String>, bool, bool) {
    // Only applies to network HTTP(S) schemes (not data:, blob:, about:blank).
    let is_http = Url::parse(url_str)
        .ok()
        .is_some_and(|u| matches!(u.scheme(), "http" | "https"));
    if !is_http {
        return (false, Vec::new(), Vec::new(), false, false);
    }
    let passes_integrity = has_cors && has_valid_integrity;
    if passes_integrity {
        return (false, Vec::new(), Vec::new(), false, false);
    }

    let matches_dest = |p: &IntegrityPolicy| match destination {
        "script" => p.block_script,
        "style" => p.block_style,
        _ => false,
    };

    let mut blocked = false;
    let mut enf_eps = Vec::new();
    let mut enf_violated = false;
    if let Some(p) = parse_integrity_policy_header(enforce_hdr)
        && matches_dest(&p)
    {
        blocked = true;
        enf_violated = true;
        enf_eps = p.endpoints;
    }
    let mut ro_eps = Vec::new();
    let mut ro_violated = false;
    if let Some(p) = parse_integrity_policy_header(ro_hdr)
        && matches_dest(&p)
    {
        ro_violated = true;
        ro_eps = p.endpoints;
    }
    (blocked, enf_eps, ro_eps, enf_violated, ro_violated)
}

/// W3C Trusted Types §3.3.1 valid policy name characters: `[0-9A-Za-z#=_/@.,%-]+`.
pub fn is_valid_tt_policy_name(name: &str) -> bool {
    !name.is_empty()
        && name.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b'#' | b'=' | b'_' | b'/' | b'@' | b'.' | b',' | b'%' | b'-'
                )
        })
}

pub(super) fn default_port_for_scheme(scheme: &str) -> Option<u16> {
    match scheme {
        "http" | "ws" => Some(80),
        "https" | "wss" => Some(443),
        "ftp" => Some(21),
        _ => None,
    }
}

pub(super) fn scheme_matches_with_upgrade(source_scheme: &str, target_scheme: &str) -> bool {
    if source_scheme.eq_ignore_ascii_case(target_scheme) {
        return true;
    }
    match source_scheme {
        "http" => matches!(target_scheme, "https" | "ws" | "wss"),
        "https" => target_scheme == "wss",
        "ws" => target_scheme == "wss",
        _ => false,
    }
}

pub(super) fn is_valid_scheme(sc: &str) -> bool {
    !sc.is_empty()
        && sc.bytes().next().is_some_and(|b| b.is_ascii_alphabetic())
        && sc
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
}

pub(super) fn has_invalid_directive_bytes(s: &str) -> bool {
    s.bytes()
        .any(|b| !b.is_ascii() || b < 0x09 || b == 0x0B || (b > 0x0D && b < 0x20) || b == 0x7F)
}

/// Strip URL per CSP3 §5.5.1 ("Strip URL for use in reports").
pub fn strip_url_for_report(url: &Url) -> String {
    let scheme = url.scheme().to_ascii_lowercase();
    if !matches!(scheme.as_str(), "http" | "https" | "ws" | "wss") {
        return scheme;
    }
    let mut cleaned = url.clone();
    cleaned.set_fragment(None);
    let _ = cleaned.set_username("");
    let _ = cleaned.set_password(None);
    cleaned.to_string()
}

impl super::CspPolicyList {
    pub fn allows_url_kind(
        &self,
        kind: &str,
        doc_url: Option<&Url>,
        target_url: &Url,
        nonce: Option<&str>,
    ) -> bool {
        self.allows_url_kind_ex(kind, doc_url, target_url, nonce, false)
    }

    pub fn allows_url_kind_redirect(
        &self,
        kind: &str,
        doc_url: Option<&Url>,
        target_url: &Url,
        nonce: Option<&str>,
    ) -> bool {
        self.allows_url_kind_ex(kind, doc_url, target_url, nonce, true)
    }

    fn allows_url_kind_ex(
        &self,
        kind: &str,
        doc_url: Option<&Url>,
        target_url: &Url,
        nonce: Option<&str>,
        is_redirect: bool,
    ) -> bool {
        let Some((_, chain, ext_kind)) = super::url_directive_chain(kind) else {
            return true;
        };
        let is_mixed_http = doc_url.is_some_and(|du| du.scheme().eq_ignore_ascii_case("https"))
            && matches!(target_url.scheme(), "http" | "ws");
        let script_hint = (ext_kind != super::ExternalKind::Other)
            .then(|| self.lookup_script_hint(doc_url, target_url))
            .flatten();
        let integ_opt = script_hint
            .as_ref()
            .map(|(i, _)| i.as_str())
            .filter(|s| !s.is_empty());
        let raw_src_opt = script_hint
            .as_ref()
            .map(|(_, r)| r.as_str())
            .filter(|s| !s.is_empty())
            .or_else(|| Some(target_url.as_str()));
        self.policies.iter().all(|p| {
            if is_mixed_http && p.block_all_mixed_content {
                return false;
            }
            match p.effective(chain) {
                Some(srcs) => super::directive_allows_external(
                    srcs,
                    doc_url,
                    target_url,
                    nonce,
                    integ_opt,
                    raw_src_opt,
                    ext_kind,
                    is_redirect,
                ),
                None => true,
            }
        })
    }

    /// Redirect-time CSP check that evaluates `target_url` with `is_redirect = true`
    /// while reporting the pre-redirect `orig_url` as `blockedURI` (CSP3 §4.2.1.1)
    /// for non-frame subresources.
    pub fn check_url_redirect_with_orig(
        &mut self,
        ctx: super::ViolationCtx<'_>,
        kind: &str,
        target_url: &Url,
        orig_url: Option<&Url>,
        nonce: Option<&str>,
    ) -> bool {
        let before = self.pending_violations.len();
        let allowed = self.check_url_and_record(ctx, kind, target_url, nonce, true);
        if let Some(orig) = orig_url {
            let stripped = strip_url_for_report(orig);
            for v in self.pending_violations.iter_mut().skip(before) {
                if kind != "frame" || v.effective_directive == "block-all-mixed-content" {
                    v.blocked_uri = stripped.clone();
                }
            }
        }
        allowed
    }

    /// CSP3 §6.1: `<object>` / `<embed>` elements without a URL (`data`/`src`)
    /// are blocked whenever effective `object-src` is `'none'` or empty.
    pub fn check_object_no_url_and_record(&mut self, ctx: super::ViolationCtx<'_>) -> bool {
        if self.is_empty() {
            return true;
        }
        const CHAIN: &[&str] = &["object-src", "default-src"];
        self.eval_all_policies(ctx, "object-src", |p| {
            let srcs = p.effective(CHAIN)?;
            let blocked =
                srcs.is_empty() || srcs.iter().all(|s| matches!(s, super::SourceExpr::None));
            blocked.then(|| (String::new(), String::new()))
        })
    }

    /// CSP3 `<link rel="prefetch">`: per-policy allowed if `default-src` is absent
    /// OR any fetch directive (excluding `prefetch-src` and `base-uri`) allows `target_url`.
    pub fn check_prefetch_and_record(
        &mut self,
        ctx: super::ViolationCtx<'_>,
        target_url: &Url,
    ) -> bool {
        if self.is_empty() {
            return true;
        }
        const FETCH_DIRS: &[&str] = &[
            "default-src",
            "script-src",
            "script-src-elem",
            "style-src",
            "style-src-elem",
            "img-src",
            "media-src",
            "font-src",
            "object-src",
            "connect-src",
            "frame-src",
            "child-src",
            "worker-src",
            "manifest-src",
        ];
        let blocked_uri = strip_url_for_report(target_url);
        self.eval_all_policies(ctx, "default-src", |p| {
            if !p.directives.contains_key("default-src") {
                return None;
            }
            let any_allows = FETCH_DIRS.iter().any(|&dir| {
                p.directives.get(dir).is_some_and(|srcs| {
                    srcs.iter()
                        .any(|expr| super::source_matches_url(expr, ctx.doc_url, target_url, false))
                })
            });
            (!any_allows).then(|| (blocked_uri.clone(), String::new()))
        })
    }

    pub fn check_policy_violations(
        &self,
        doc_url: Option<&Url>,
        kind: &str,
        target_url: &Url,
    ) -> Vec<super::CspViolation> {
        let Some((eff_name, chain, ext_kind)) = super::url_directive_chain(kind) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for p in &self.policies {
            if let Some((_, srcs)) = p.effective_named(chain)
                && !super::directive_allows_external(
                    srcs, doc_url, target_url, None, None, None, ext_kind, false,
                )
            {
                out.push(super::CspViolation {
                    effective_directive: eff_name.to_string(),
                    violated_directive: eff_name.to_string(),
                    original_policy: p.raw_policy.clone(),
                    report_to: p.report_to.clone(),
                    report_uris: p.report_uris.clone(),
                    sample: String::new(),
                });
            }
        }
        out
    }

    /// Check `frame-ancestors` (NO fallback to `default-src`) and return
    /// every violating policy so callers can deliver `frame-ancestors` reports.
    pub fn check_frame_ancestors_violations(
        &self,
        frame_url: Option<&Url>,
        ancestor_origins: &[String],
    ) -> Vec<super::CspViolation> {
        let mut out = Vec::new();
        for policy in &self.policies {
            let Some(srcs) = policy.directives.get("frame-ancestors") else {
                continue;
            };
            let violated =
                if srcs.is_empty() || srcs.iter().all(|s| matches!(s, super::SourceExpr::None)) {
                    true
                } else {
                    ancestor_origins.iter().any(|anc| {
                        anc.is_empty()
                            || anc == "null"
                            || Url::parse(anc)
                                .ok()
                                .is_none_or(|u| !super::sources_allow_url(srcs, frame_url, &u))
                    })
                };
            if violated {
                out.push(super::CspViolation {
                    effective_directive: "frame-ancestors".to_string(),
                    violated_directive: "frame-ancestors".to_string(),
                    original_policy: policy.raw_policy.clone(),
                    report_to: policy.report_to.clone(),
                    report_uris: policy.report_uris.clone(),
                    sample: String::new(),
                });
            }
        }
        out
    }

    /// Check `frame-ancestors` (NO fallback to `default-src`).
    pub fn allows_frame_ancestors(
        &self,
        frame_url: Option<&Url>,
        ancestor_origins: &[String],
    ) -> bool {
        self.check_frame_ancestors_violations(frame_url, ancestor_origins)
            .is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc9421_ed25519_wpt_vectors_verify() {
        let rfc_key = "JrQLj5P/89iXES9+vFgrIy29clF9CC/oPPsw3c5D0bs=";
        let bad_key = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";

        // Vector 1: client-initiated.same-origin.window.js
        let mut h = HashMap::new();
        h.insert(
            "unencoded-digest".into(),
            "sha-256=:X48E9qOokqqrvdts8nOJRJN3OWDUoyWxBf7kbu9DBPE=:".into(),
        );
        h.insert(
            "signature-input".into(),
            format!(
                r#"signature=("unencoded-digest";sf);keyid="{rfc_key}";tag="ed25519-integrity""#
            ),
        );
        h.insert(
            "signature".into(),
            "signature=:SbCdPUyjc0IBJjFbVRWs81ucEUcFz87b37nQ63d6kDW+/JvDmET6O5cSdwlddePvlwemLdaWFuY6pQGO+hrkAg==:".into(),
        );
        let body = br#"{"hello": "world"}"#;
        assert!(
            verify_http_message_signatures(
                &h,
                body,
                200,
                "http://localhost/r",
                &format!("ed25519-{rfc_key}"),
                true
            )
            .is_ok()
        );
        assert!(
            verify_http_message_signatures(
                &h,
                body,
                200,
                "http://localhost/r",
                &format!("ed25519-{bad_key}"),
                true
            )
            .is_err()
        );

        // Vector 2: header-component.window.js + unknown-parameter.window.js
        let mut h2 = HashMap::new();
        h2.insert("content-type".into(), "application/javascript".into());
        h2.insert(
            "unencoded-digest".into(),
            "sha-256=:PZJ+9CdAAIacg7wfUe4t/RkDQJVKM0mCZ2K7qiRhHFc=:".into(),
        );
        h2.insert(
            "signature-input".into(),
            format!(
                r#"signature=("content-type" "unencoded-digest";sf);keyid="{rfc_key}";tag="ed25519-integrity""#
            ),
        );
        h2.insert(
            "signature".into(),
            "signature=:H9iPjzKu5eFU/rTMV5hA9Q8Jbj2OHGLV2dRG0CCANsEE5t3olwnwpzKF32pNvkDwvAzRNJnzj6xu4oFNpjgDCg==:".into(),
        );
        let body2 = b"window.hello = `world`;";
        assert!(
            verify_http_message_signatures(&h2, body2, 200, "http://localhost/s.js", "", true)
                .is_ok()
        );

        // Vector 3: query-resource.py (`@query`;req with spaces after `;`)
        let mut h3 = HashMap::new();
        h3.insert(
            "unencoded-digest".into(),
            "sha-256=:X48E9qOokqqrvdts8nOJRJN3OWDUoyWxBf7kbu9DBPE=:".into(),
        );
        h3.insert(
            "signature-input".into(),
            format!(
                r#"signature=("unencoded-digest";sf "@query";req); keyid="{rfc_key}"; tag="ed25519-integrity""#
            ),
        );
        h3.insert(
            "signature".into(),
            "signature=:ZAU2N74PTDhp70CYIq1HL3gLUbqP7yk6uu4hVzXBnrgaNlErl02s3+P/rsqsMyJIUy2h6PaYM/6AqOszWTF+Cw==:".into(),
        );
        assert!(
            verify_http_message_signatures(
                &h3,
                body,
                200,
                "http://localhost/subresource-integrity/signatures/query-resource.py?test=a",
                &format!("ed25519-{rfc_key}"),
                true
            )
            .is_ok()
        );

        // Vector 4: unknown parameter order preserved
        let mut h4 = HashMap::new();
        h4.insert(
            "unencoded-digest".into(),
            "sha-256=:PZJ+9CdAAIacg7wfUe4t/RkDQJVKM0mCZ2K7qiRhHFc=:".into(),
        );
        h4.insert(
            "signature-input".into(),
            format!(
                r#"signature=("unencoded-digest";sf);unknown=1;keyid="{rfc_key}";tag="ed25519-integrity""#
            ),
        );
        h4.insert(
            "signature".into(),
            "signature=:6Nzo6GLSoUIx6UUSs0TgbtvvJbATbm+d4ErnXaIo8xjNVYvpFwO0MQO02/h70EMoHo1gpuTEA3YWbaUIZ7D6Aw==:".into(),
        );
        assert!(
            verify_http_message_signatures(&h4, body2, 200, "http://localhost/s.js", "", true)
                .is_ok()
        );
    }

    #[test]
    fn integrity_policy_parsing_rules() {
        assert!(parse_integrity_policy_header("blocked-destinations=(script)").is_some());
        assert!(
            parse_integrity_policy_header("blocked-destinations=(script), sources=(inline)")
                .is_some()
        );
        assert!(parse_integrity_policy_header("").is_none());
        assert!(parse_integrity_policy_header("blocked-destinations=script").is_none());
        assert!(parse_integrity_policy_header(r#"blocked-destinations=("script")"#).is_none());
        assert!(parse_integrity_policy_header("blocked-destinations=('script')").is_none());
        assert!(parse_integrity_policy_header("blocked-destinations=(script").is_none());
        assert!(parse_integrity_policy_header("blocked-destinations=(script,style)").is_none());
        assert!(
            parse_integrity_policy_header("blocked-destinations=(script), sources=(telepathy)")
                .is_none()
        );
    }
}
