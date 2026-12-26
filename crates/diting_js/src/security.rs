//! Core Web Platform security policies:
//! - Subresource Integrity (W3C SRI: `sha256`/`sha384`/`sha512`, strongest-algorithm selection)
//! - Cross-Origin-Resource-Policy (Fetch CORP: `same-origin`, `same-site`, `cross-origin`)
//! - Content-Security-Policy Level 3 (`default-src`, `script-src`, `script-src-elem`,
//!   `style-src`, `style-src-elem`, `connect-src`, `frame-ancestors`, `<meta>` delivery rules)
//! - `X-Frame-Options` (`DENY`, `SAMEORIGIN`) for `<iframe>` framing checks

pub mod frame_report;
pub mod sri_extra;
pub mod subsumption;

use std::collections::HashMap;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use url::Url;

pub use sri_extra::{
    HashAlgo, check_corp_headers, check_x_frame_options, has_valid_sri_metadata,
    is_valid_tt_policy_name, strip_url_for_report, verify_subresource_integrity,
};
use sri_extra::{
    decode_hash_base64, default_port_for_scheme, has_invalid_directive_bytes, is_valid_scheme,
    parse_ed25519_pubkeys, parse_sri_tokens, scheme_matches_with_upgrade,
};

#[derive(Debug, Clone, PartialEq, Eq)]
enum HostPattern {
    Any,
    WildcardSubdomain(String),
    Exact(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PortPattern {
    Default,
    Any,
    Exact(u16),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum SourceExpr {
    None,
    Star,
    SelfOrigin,
    UnsafeInline,
    UnsafeEval,
    UnsafeHashes,
    UnsafeWebTransportHashes,
    WasmUnsafeEval,
    TrustedTypesEval,
    ReportSample,
    StrictDynamic,
    Nonce(String),
    Hash(HashAlgo, Vec<u8>),
    Ed25519Key([u8; 32]),
    UrlHash(HashAlgo, Vec<u8>),
    ReportHash(HashAlgo),
    Scheme(String),
    Host {
        scheme: Option<String>,
        host: HostPattern,
        port: PortPattern,
        path: Option<String>,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrustedTypesDirective {
    pub allow_any: bool,
    pub allow_duplicates: bool,
    pub allowed_names: Vec<String>,
}

fn parse_source_expr(raw: &str) -> Option<SourceExpr> {
    let tok = raw.trim();
    if tok.is_empty() || has_invalid_directive_bytes(tok) {
        return None;
    }
    if tok.contains('\'') {
        if !(tok.starts_with('\'') && tok.ends_with('\'') && tok.len() >= 2) {
            return None;
        }
        let inner = &tok[1..tok.len() - 1];
        if inner.contains('\'') {
            return None;
        }
        if inner.eq_ignore_ascii_case("none") {
            return Some(SourceExpr::None);
        }
        if inner.eq_ignore_ascii_case("self") {
            return Some(SourceExpr::SelfOrigin);
        }
        if inner.eq_ignore_ascii_case("unsafe-inline") {
            return Some(SourceExpr::UnsafeInline);
        }
        if inner.eq_ignore_ascii_case("unsafe-eval") {
            return Some(SourceExpr::UnsafeEval);
        }
        if inner.eq_ignore_ascii_case("unsafe-hashes") {
            return Some(SourceExpr::UnsafeHashes);
        }
        if inner.eq_ignore_ascii_case("unsafe-webtransport-hashes") {
            return Some(SourceExpr::UnsafeWebTransportHashes);
        }
        if inner.eq_ignore_ascii_case("wasm-unsafe-eval") {
            return Some(SourceExpr::WasmUnsafeEval);
        }
        if inner.eq_ignore_ascii_case("trusted-types-eval") {
            return Some(SourceExpr::TrustedTypesEval);
        }
        if inner.eq_ignore_ascii_case("report-sample") {
            return Some(SourceExpr::ReportSample);
        }
        if inner.eq_ignore_ascii_case("strict-dynamic")
            || inner.eq_ignore_ascii_case("strict-dynamic-url")
        {
            return Some(SourceExpr::StrictDynamic);
        }
        // `default-src` / `script-src` / `style-src` check (omitting verbose comments for line budget).
        if let Some(rest) = inner.get(6..)
            && inner[..6].eq_ignore_ascii_case("nonce-")
            && !rest.is_empty()
        {
            return Some(SourceExpr::Nonce(rest.to_string()));
        }
        if let Some(rest) = inner.get(7..)
            && inner[..7].eq_ignore_ascii_case("report-")
            && let Some(algo) = HashAlgo::from_prefix(rest)
        {
            return Some(SourceExpr::ReportHash(algo));
        }
        if let Some(rest) = inner.get(4..)
            && inner[..4].eq_ignore_ascii_case("url-")
        {
            if let Some((alg_str, b64_part)) = rest.split_once('-')
                && let Some(algo) = HashAlgo::from_prefix(alg_str)
                && let Some(bytes) = decode_hash_base64(b64_part)
            {
                return Some(SourceExpr::UrlHash(algo, bytes));
            }
            return None;
        }
        if let Some((alg_str, b64_part)) = inner.split_once('-') {
            if alg_str.eq_ignore_ascii_case("ed25519") {
                if let Some(bytes) = decode_hash_base64(b64_part)
                    && let Ok(arr) = <[u8; 32]>::try_from(bytes.as_slice())
                {
                    return Some(SourceExpr::Ed25519Key(arr));
                }
                return None;
            }
            if let Some(algo) = HashAlgo::from_prefix(alg_str)
                && let Some(bytes) = decode_hash_base64(b64_part)
            {
                return Some(SourceExpr::Hash(algo, bytes));
            }
        }
        return None;
    }
    if tok == "*" {
        return Some(SourceExpr::Star);
    }
    if let Some(sc) = tok.strip_suffix(':') {
        if is_valid_scheme(sc) {
            return Some(SourceExpr::Scheme(sc.to_ascii_lowercase()));
        }
        return None;
    }
    parse_host_source(tok)
}

fn is_valid_host_label_chars(h: &str) -> bool {
    let h = h.strip_suffix('.').unwrap_or(h);
    !h.is_empty()
        && !h.starts_with('.')
        && !h.ends_with('.')
        && !h.contains("..")
        && h.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
}

fn parse_host_source(tok: &str) -> Option<SourceExpr> {
    let (scheme, rest) = if let Some((sc, after)) = tok.split_once("://") {
        if !is_valid_scheme(sc) {
            return None;
        }
        (Some(sc.to_ascii_lowercase()), after)
    } else {
        (None, tok)
    };
    let (authority, path) = match rest.find('/') {
        Some(idx) => {
            let raw_path = &rest[idx..];
            let clean_path = raw_path
                .split(['?', '#'])
                .next()
                .unwrap_or(raw_path)
                .to_string();
            (&rest[..idx], Some(clean_path))
        }
        None => (rest, None),
    };
    if authority.is_empty() || authority.contains(['?', '#', '@', '\'', '"']) {
        return None;
    }
    let (host_str, port) = if authority.starts_with('[') {
        let close = authority.find(']')?;
        let h = &authority[..=close];
        if !h[1..close]
            .bytes()
            .all(|b| b.is_ascii_hexdigit() || b == b':' || b == b'.')
        {
            return None;
        }
        let after = &authority[close + 1..];
        let p = if after.is_empty() {
            PortPattern::Default
        } else if after == ":*" {
            PortPattern::Any
        } else {
            let ps = after.strip_prefix(':')?;
            PortPattern::Exact(ps.parse::<u16>().ok()?)
        };
        (h, p)
    } else if let Some((h, ps)) = authority.rsplit_once(':') {
        let p = if ps == "*" {
            PortPattern::Any
        } else {
            PortPattern::Exact(ps.parse::<u16>().ok()?)
        };
        (h, p)
    } else {
        (authority, PortPattern::Default)
    };
    if host_str.is_empty() {
        return None;
    }
    let host = if host_str == "*" {
        HostPattern::Any
    } else if let Some(sub) = host_str.strip_prefix("*.") {
        if !is_valid_host_label_chars(sub) {
            return None;
        }
        HostPattern::WildcardSubdomain(sub.to_ascii_lowercase())
    } else if host_str.starts_with('[') {
        HostPattern::Exact(host_str.to_ascii_lowercase())
    } else {
        if !is_valid_host_label_chars(host_str) {
            return None;
        }
        HostPattern::Exact(host_str.to_ascii_lowercase())
    };
    Some(SourceExpr::Host {
        scheme,
        host,
        port,
        path,
    })
}

fn source_matches_url(
    expr: &SourceExpr,
    doc_url: Option<&Url>,
    target: &Url,
    is_redirect: bool,
) -> bool {
    let blob_inner = doc_url.and_then(|du| {
        du.as_str()
            .strip_prefix("blob:")
            .or_else(|| du.as_str().strip_prefix("filesystem:"))
            .and_then(|inner| Url::parse(inner).ok())
    });
    let doc_url = blob_inner.as_ref().or(doc_url);
    let target_scheme = target.scheme().to_ascii_lowercase();
    match expr {
        SourceExpr::None
        | SourceExpr::UnsafeInline
        | SourceExpr::UnsafeEval
        | SourceExpr::UnsafeHashes
        | SourceExpr::UnsafeWebTransportHashes
        | SourceExpr::WasmUnsafeEval
        | SourceExpr::TrustedTypesEval
        | SourceExpr::ReportSample
        | SourceExpr::StrictDynamic
        | SourceExpr::Nonce(_)
        | SourceExpr::Hash(_, _)
        | SourceExpr::Ed25519Key(_)
        | SourceExpr::UrlHash(_, _)
        | SourceExpr::ReportHash(_) => false,
        SourceExpr::Star => matches!(
            target_scheme.as_str(),
            "http" | "https" | "ws" | "wss" | "ftp"
        ),
        SourceExpr::Scheme(sc) => scheme_matches_with_upgrade(sc, &target_scheme),
        SourceExpr::SelfOrigin => {
            let Some(self_url) = doc_url else {
                return false;
            };
            let (Some(sh), Some(th)) = (self_url.host_str(), target.host_str()) else {
                return false;
            };
            if !sh.eq_ignore_ascii_case(th) {
                return false;
            }
            let self_scheme = self_url.scheme().to_ascii_lowercase();
            if !scheme_matches_with_upgrade(&self_scheme, &target_scheme) {
                return false;
            }
            let self_port = self_url
                .port()
                .or_else(|| default_port_for_scheme(&self_scheme));
            let target_port = target
                .port()
                .or_else(|| default_port_for_scheme(&target_scheme));
            if self_port == target_port {
                return true;
            }
            // CSP3 §6.7.2.5: default-port upgrade (http:80 -> https:443 / wss:443).
            self_url.port().is_none()
                && target.port().is_none()
                && default_port_for_scheme(&self_scheme).is_some()
                && default_port_for_scheme(&target_scheme).is_some()
        }
        SourceExpr::Host {
            scheme,
            host,
            port,
            path,
        } => {
            let Some(th_raw) = target.host_str() else {
                return false;
            };
            let th = th_raw.to_ascii_lowercase();
            if let Some(sc) = scheme {
                if !scheme_matches_with_upgrade(sc, &target_scheme) {
                    return false;
                }
            } else if let Some(du) = doc_url {
                let ds = du.scheme().to_ascii_lowercase();
                if matches!(ds.as_str(), "http" | "https") {
                    if !scheme_matches_with_upgrade(&ds, &target_scheme) {
                        return false;
                    }
                } else if !matches!(target_scheme.as_str(), "http" | "https" | "ws" | "wss") {
                    return false;
                }
            } else if !matches!(target_scheme.as_str(), "http" | "https" | "ws" | "wss") {
                return false;
            }
            let host_ok = match host {
                HostPattern::Any => true,
                HostPattern::Exact(h) => th == *h,
                HostPattern::WildcardSubdomain(suffix) => {
                    th.len() > suffix.len() + 1
                        && th.ends_with(suffix.as_str())
                        && th.as_bytes()[th.len() - suffix.len() - 1] == b'.'
                }
            };
            if !host_ok {
                return false;
            }
            let target_eff_port = target
                .port()
                .or_else(|| default_port_for_scheme(&target_scheme));
            let port_ok = match port {
                PortPattern::Any => true,
                PortPattern::Exact(p) => target_eff_port == Some(*p),
                PortPattern::Default => {
                    let expected_default = default_port_for_scheme(&target_scheme);
                    target.port().is_none()
                        || (expected_default.is_some() && target_eff_port == expected_default)
                }
            };
            if !port_ok {
                return false;
            }
            if !is_redirect
                && let Some(p) = path
                && !p.is_empty()
            {
                let tp = target.path();
                if p.ends_with('/') {
                    if !tp.starts_with(p.as_str()) {
                        return false;
                    }
                } else if tp != p.as_str() {
                    return false;
                }
            }
            true
        }
    }
}

fn directive_allows_nonce(sources: &[SourceExpr], nonce: Option<&str>) -> bool {
    let Some(n) = nonce.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    sources
        .iter()
        .any(|s| matches!(s, SourceExpr::Nonce(expected) if expected == n))
}

fn directive_has_report_sample(sources: &[SourceExpr]) -> bool {
    sources
        .iter()
        .any(|s| matches!(s, SourceExpr::ReportSample))
}

fn clip_sample(s: &str) -> String {
    let mut out = String::new();
    let mut utf16 = 0usize;
    for ch in s.chars() {
        if utf16 >= 40 {
            break;
        }
        out.push(ch);
        utf16 += ch.len_utf16();
    }
    out
}

fn clip_eval_sample(s: &str) -> String {
    if let Some(rest) = s.strip_prefix("eval|") {
        format!("eval|{}", clip_sample(rest))
    } else if let Some(rest) = s.strip_prefix("Function|") {
        format!("Function|{}", clip_sample(rest))
    } else {
        clip_sample(s)
    }
}

fn directive_allows_inline(
    sources: &[SourceExpr],
    source_text: &str,
    nonce: Option<&str>,
    is_attr: bool,
) -> bool {
    if sources.is_empty() {
        return false;
    }
    if !is_attr && directive_allows_nonce(sources, nonce) {
        return true;
    }
    let has_unsafe_hashes = sources
        .iter()
        .any(|s| matches!(s, SourceExpr::UnsafeHashes));
    let mut has_nonce_or_hash = false;
    let mut has_unsafe_inline = false;
    for expr in sources {
        match expr {
            SourceExpr::Nonce(_) => has_nonce_or_hash = true,
            SourceExpr::Hash(algo, expected) => {
                has_nonce_or_hash = true;
                if (!is_attr || has_unsafe_hashes)
                    && algo.digest(source_text.as_bytes()).as_slice() == expected.as_slice()
                {
                    return true;
                }
            }
            SourceExpr::UnsafeInline => has_unsafe_inline = true,
            SourceExpr::StrictDynamic => has_nonce_or_hash = true,
            _ => {}
        }
    }
    // CSP3 §6.7.3: `'unsafe-inline'` is ignored when any nonce or hash source
    // (or `'strict-dynamic'`) is present in the effective directive.
    has_unsafe_inline && !has_nonce_or_hash
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExternalKind {
    ParserScript,
    DynamicScript,
    Worker,
    Worklet,
    WebTransportHashes,
    Other,
}

impl ExternalKind {
    pub(super) fn is_script_like(self) -> bool {
        matches!(
            self,
            Self::ParserScript | Self::DynamicScript | Self::Worker | Self::Worklet
        )
    }
}

fn directive_allows_external_integrity(sources: &[SourceExpr], integrity: Option<&str>) -> bool {
    let Some(raw) = integrity.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    let sri_hashes = parse_sri_tokens(raw);
    let ed_keys = parse_ed25519_pubkeys(raw);
    if sri_hashes.is_empty() && ed_keys.is_empty() {
        return false;
    }
    let hashes_ok = sri_hashes.iter().all(|(algo, bytes_opt)| {
        bytes_opt.as_ref().is_some_and(|bytes| {
            sources
                .iter()
                .any(|s| matches!(s, SourceExpr::Hash(sa, sb) if sa == algo && sb == bytes))
        })
    });
    let keys_ok = ed_keys.iter().all(|(_, pk)| {
        sources
            .iter()
            .any(|s| matches!(s, SourceExpr::Ed25519Key(sk) if sk == pk))
    });
    hashes_ok && keys_ok
}

#[allow(clippy::too_many_arguments)] // CSP3 external-source match takes URL, nonce, integrity, raw URL, kind, and redirect flag.
fn directive_allows_external(
    sources: &[SourceExpr],
    doc_url: Option<&Url>,
    target_url: &Url,
    nonce: Option<&str>,
    integrity: Option<&str>,
    raw_url_string: Option<&str>,
    kind: ExternalKind,
    is_redirect: bool,
) -> bool {
    if sources.is_empty() {
        return false;
    }
    if kind == ExternalKind::WebTransportHashes {
        return sources
            .iter()
            .any(|s| matches!(s, SourceExpr::UnsafeWebTransportHashes));
    }
    if directive_allows_nonce(sources, nonce) {
        return true;
    }
    if kind.is_script_like() && directive_allows_external_integrity(sources, integrity) {
        return true;
    }
    if kind == ExternalKind::DynamicScript
        && target_url.scheme() == "data"
        && let Some(b64) = target_url
            .as_str()
            .strip_prefix("data:text/javascript;base64,")
        && let Ok(decoded) = STANDARD.decode(b64)
        && sources.iter().any(|s| match s {
            SourceExpr::Hash(algo, expected) => {
                algo.digest(&decoded).as_slice() == expected.as_slice()
            }
            _ => false,
        })
    {
        return true;
    }
    // CSP3 url-hash: when a parseable `'url-sha*'` source is present in a script directive,
    // host/scheme allowlists are ignored and only matching url-hashes (or nonce/integrity) allow.
    let has_url_hash = kind.is_script_like()
        && sources
            .iter()
            .any(|s| matches!(s, SourceExpr::UrlHash(_, _)));
    if has_url_hash {
        if matches!(target_url.scheme(), "http" | "https")
            && let Some(raw_s) = raw_url_string
        {
            let hash_s = raw_s.split('#').next().unwrap_or(raw_s);
            let matched = sources.iter().any(|s| match s {
                SourceExpr::UrlHash(algo, expected) => {
                    algo.digest(hash_s.as_bytes()).as_slice() == expected.as_slice()
                }
                _ => false,
            });
            if matched {
                return true;
            }
        }
        if sources
            .iter()
            .any(|s| matches!(s, SourceExpr::StrictDynamic))
            && matches!(kind, ExternalKind::DynamicScript | ExternalKind::Worker)
        {
            return true;
        }
        return false;
    }
    // CSP3 §6.7.2.1 (`'strict-dynamic'`): applies only to script directives.
    if kind.is_script_like()
        && sources
            .iter()
            .any(|s| matches!(s, SourceExpr::StrictDynamic))
    {
        return matches!(kind, ExternalKind::DynamicScript | ExternalKind::Worker);
    }
    sources
        .iter()
        .any(|expr| source_matches_url(expr, doc_url, target_url, is_redirect))
}

#[derive(Debug, Clone, Default)]
pub struct CspPolicy {
    directives: HashMap<String, Vec<SourceExpr>>,
    raw_policy: String,
    report_uris: Vec<String>,
    report_to: Option<String>,
    trusted_types: Option<TrustedTypesDirective>,
    requires_tt_script: bool,
    upgrade_insecure_requests: bool,
    block_all_mixed_content: bool,
    webrtc_blocked: bool,
}

#[derive(Debug, Clone)]
pub struct CspViolation {
    pub effective_directive: String,
    pub violated_directive: String,
    pub original_policy: String,
    pub report_to: Option<String>,
    pub report_uris: Vec<String>,
    pub sample: String,
}

/// Structured CSP violation queued on [`CspPolicyList`] for JS dispatch.
#[derive(Debug, Clone)]
pub struct QueuedCspViolation {
    pub document_uri: String,
    pub referrer: String,
    pub blocked_uri: String,
    pub violated_directive: String,
    pub effective_directive: String,
    pub original_policy: String,
    pub disposition: &'static str,
    pub status_code: u16,
    pub source_file: String,
    pub line_number: u32,
    pub column_number: u32,
    pub sample: String,
    pub url_hash: String,
    pub eval_hash: String,
    pub report_uris: Vec<String>,
    pub report_to: Option<String>,
    pub reporting_endpoints: String,
    pub report_to_header: String,
}

impl CspPolicy {
    pub fn parse(serialized: &str, via_meta: bool) -> Option<Self> {
        let mut directives = HashMap::new();
        let mut report_uris = Vec::new();
        let mut report_to = None;
        let mut trusted_types = None;
        let mut requires_tt_script = false;
        let mut upgrade_insecure_requests = false;
        let mut block_all_mixed_content = false;
        let mut webrtc_blocked = false;
        for raw_dir in serialized.split(';') {
            let trimmed = raw_dir.trim();
            if trimmed.is_empty() {
                continue;
            }
            let name_end = trimmed
                .find(|c: char| c.is_ascii_whitespace())
                .unwrap_or(trimmed.len());
            let raw_name = &trimmed[..name_end];
            let raw_val = trimmed[name_end..].trim();
            if raw_name.is_empty()
                || !raw_name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            {
                continue;
            }
            let name = raw_name.to_ascii_lowercase();
            // CSP3 §3.2.1: `<meta http-equiv="Content-Security-Policy">` MUST ignore
            // `frame-ancestors`, `report-uri`, and `sandbox`, while ALLOWING `report-to`.
            if via_meta && matches!(name.as_str(), "frame-ancestors" | "report-uri" | "sandbox") {
                continue;
            }
            // CSP3 §2.2.1: reject directives whose value contains invalid bytes.
            if has_invalid_directive_bytes(raw_val) {
                continue;
            }
            // CSP3 §2.2.2 step 2.4: duplicate directive names in the same policy are ignored.
            if directives.contains_key(&name) {
                continue;
            }
            if name == "report-to" {
                report_to = raw_val.split_ascii_whitespace().next().map(str::to_string);
                directives.insert(name, Vec::new());
                continue;
            }
            if name == "report-uri" {
                report_uris = raw_val
                    .split_ascii_whitespace()
                    .map(str::to_string)
                    .collect();
                directives.insert(name, Vec::new());
                continue;
            }
            if name == "upgrade-insecure-requests" {
                upgrade_insecure_requests = true;
                directives.insert(name, Vec::new());
                continue;
            }
            if name == "block-all-mixed-content" {
                block_all_mixed_content = true;
                directives.insert(name, Vec::new());
                continue;
            }
            if name == "webrtc" {
                let mut toks = raw_val.split_ascii_whitespace();
                let is_allow = toks
                    .next()
                    .is_some_and(|t| t.eq_ignore_ascii_case("'allow'"))
                    && toks.next().is_none();
                webrtc_blocked = !is_allow;
                directives.insert(name, Vec::new());
                continue;
            }
            if name == "trusted-types" {
                let mut tt = TrustedTypesDirective::default();
                for tok in raw_val.split_ascii_whitespace() {
                    if tok == "*" {
                        tt.allow_any = true;
                    } else if tok.eq_ignore_ascii_case("'allow-duplicates'") {
                        tt.allow_duplicates = true;
                    } else if tok.eq_ignore_ascii_case("'none'") {
                        // `'none'` matches no policy names.
                    } else if is_valid_tt_policy_name(tok) {
                        tt.allowed_names.push(tok.to_string());
                    }
                }
                trusted_types = Some(tt);
                directives.insert(name, Vec::new());
                continue;
            }
            if name == "require-trusted-types-for" {
                for tok in raw_val.split_ascii_whitespace() {
                    if tok.eq_ignore_ascii_case("'script'") {
                        requires_tt_script = true;
                    }
                }
                directives.insert(name, Vec::new());
                continue;
            }
            let exprs: Vec<SourceExpr> = raw_val
                .split_ascii_whitespace()
                .filter_map(parse_source_expr)
                .filter(|expr| {
                    // CSP3 §7.7.1: `frame-ancestors` uses `ancestor-source`, which
                    // does NOT allow a `path-part` on host sources.
                    !(name == "frame-ancestors"
                        && matches!(expr, SourceExpr::Host { path: Some(_), .. }))
                })
                .collect();
            directives.insert(name, exprs);
        }
        (!directives.is_empty()).then_some(Self {
            directives,
            raw_policy: serialized.trim().to_string(),
            report_uris,
            report_to,
            trusted_types,
            requires_tt_script,
            upgrade_insecure_requests,
            block_all_mixed_content,
            webrtc_blocked,
        })
    }

    fn effective(&self, chain: &[&str]) -> Option<&[SourceExpr]> {
        for &name in chain {
            if let Some(v) = self.directives.get(name) {
                return Some(v.as_slice());
            }
        }
        None
    }

    fn effective_named(&self, chain: &[&str]) -> Option<(&'static str, &[SourceExpr])> {
        for &name in chain {
            if let Some(v) = self.directives.get(name) {
                return Some((static_dir_name(name), v.as_slice()));
            }
        }
        None
    }
}

fn static_dir_name(name: &str) -> &'static str {
    match name {
        "connect-src" => "connect-src",
        "script-src-elem" => "script-src-elem",
        "script-src-attr" => "script-src-attr",
        "script-src" => "script-src",
        "worker-src" => "worker-src",
        "child-src" => "child-src",
        "frame-src" => "frame-src",
        "style-src-elem" => "style-src-elem",
        "style-src-attr" => "style-src-attr",
        "style-src" => "style-src",
        "img-src" => "img-src",
        "media-src" => "media-src",
        "object-src" => "object-src",
        "font-src" => "font-src",
        "form-action" => "form-action",
        "base-uri" => "base-uri",
        "frame-ancestors" => "frame-ancestors",
        "webrtc" => "webrtc",
        "default-src" => "default-src",
        _ => "default-src",
    }
}

/// Context passed to CSP violation recording helpers.
#[derive(Debug, Clone, Copy)]
pub struct ViolationCtx<'a> {
    pub doc_url: Option<&'a Url>,
    pub doc_uri: &'a str,
    pub referrer: &'a str,
    pub source_file: &'a str,
    pub line: u32,
    pub col: u32,
}

impl<'a> ViolationCtx<'a> {
    pub fn simple(doc_url: Option<&'a Url>, doc_uri: &'a str, referrer: &'a str) -> Self {
        Self {
            doc_url,
            doc_uri,
            referrer,
            source_file: "",
            line: 0,
            col: 0,
        }
    }
}

fn url_directive_chain(
    kind: &str,
) -> Option<(&'static str, &'static [&'static str], ExternalKind)> {
    Some(match kind {
        "script" => (
            "script-src-elem",
            &["script-src-elem", "script-src", "default-src"],
            ExternalKind::ParserScript,
        ),
        "script-dynamic" | "script-elem" => (
            "script-src-elem",
            &["script-src-elem", "script-src", "default-src"],
            ExternalKind::DynamicScript,
        ),
        "worklet" => (
            "script-src-elem",
            &["script-src-elem", "script-src", "default-src"],
            ExternalKind::Worklet,
        ),
        "style" => (
            "style-src-elem",
            &["style-src-elem", "style-src", "default-src"],
            ExternalKind::Other,
        ),
        "connect" => (
            "connect-src",
            &["connect-src", "default-src"],
            ExternalKind::Other,
        ),
        "connect-webtransport-hashes" => (
            "connect-src",
            &["connect-src", "default-src"],
            ExternalKind::WebTransportHashes,
        ),
        "worker" => (
            "worker-src",
            &["worker-src", "child-src", "script-src", "default-src"],
            ExternalKind::Worker,
        ),
        "img" | "image" => ("img-src", &["img-src", "default-src"], ExternalKind::Other),
        "media" => (
            "media-src",
            &["media-src", "default-src"],
            ExternalKind::Other,
        ),
        "object" => (
            "object-src",
            &["object-src", "default-src"],
            ExternalKind::Other,
        ),
        "font" => (
            "font-src",
            &["font-src", "default-src"],
            ExternalKind::Other,
        ),
        "frame" => (
            "frame-src",
            &["frame-src", "child-src", "default-src"],
            ExternalKind::Other,
        ),
        "form-action" => ("form-action", &["form-action"], ExternalKind::Other),
        "base-uri" => ("base-uri", &["base-uri"], ExternalKind::Other),
        _ => return None,
    })
}

fn inline_directive_chain(kind: &str) -> Option<(&'static str, &'static [&'static str], bool)> {
    Some(match kind {
        "script" | "script-inline" | "script-dynamic-inline" => (
            "script-src-elem",
            &["script-src-elem", "script-src", "default-src"],
            false,
        ),
        "navigation" => (
            "script-src-elem",
            &["script-src-elem", "script-src", "default-src"],
            true,
        ),
        "script-attr" => (
            "script-src-attr",
            &["script-src-attr", "script-src", "default-src"],
            true,
        ),
        "style" | "style-inline" => (
            "style-src-elem",
            &["style-src-elem", "style-src", "default-src"],
            false,
        ),
        "style-attr" => (
            "style-src-attr",
            &["style-src-attr", "style-src", "default-src"],
            true,
        ),
        _ => return None,
    })
}

/// Active CSP list on a Document or Worker realm.
#[derive(Debug, Clone, Default)]
pub struct CspPolicyList {
    policies: Vec<CspPolicy>,
    report_only_policies: Vec<CspPolicy>,
    reporting_endpoints: String,
    report_to_header: String,
    integrity_policy: String,
    integrity_policy_ro: String,
    server_timing: String,
    pending_violations: Vec<QueuedCspViolation>,
    created_tt_policies: Vec<String>,
    /// Optional per-script `(integrity, raw_src)` hints for CSP hash matching.
    script_meta_hints: HashMap<String, (String, String)>,
    /// Parser-inserted `<script src=... integrity=...>` hints collected before `doc_url`.
    parser_script_hints: Vec<(String, String)>,
    /// `<meta http-equiv="Content-Security-Policy">` DOM NodeIds already applied.
    applied_meta_nids: std::collections::HashSet<u32>,
    has_header_policy: bool,
}

const MAX_CSP_POLICIES: usize = 64;
const MAX_QUEUED_VIOLATIONS: usize = 256;

impl CspPolicyList {
    pub fn is_empty(&self) -> bool {
        self.policies.is_empty() && self.report_only_policies.is_empty()
    }
    pub fn has_header_policy(&self) -> bool {
        self.has_header_policy
    }
    pub fn has_frame_ancestors(&self) -> bool {
        self.policies
            .iter()
            .any(|p| p.directives.contains_key("frame-ancestors"))
    }
    pub fn upgrades_insecure_requests(&self) -> bool {
        self.policies.iter().any(|p| p.upgrade_insecure_requests)
    }
    pub fn set_server_timing(&mut self, header: String) {
        self.server_timing = header;
    }
    pub fn server_timing(&self) -> &str {
        &self.server_timing
    }
    pub fn doc_status_code(&self, doc_url: Option<&Url>) -> u16 {
        if matches!(doc_url.map(|u| u.scheme()), Some("http" | "https")) {
            200
        } else {
            0
        }
    }
    pub fn set_reporting_headers(&mut self, reporting_endpoints: String, report_to: String) {
        if !reporting_endpoints.is_empty() {
            self.reporting_endpoints = reporting_endpoints;
        }
        if !report_to.is_empty() {
            self.report_to_header = report_to;
        }
    }
    pub fn reporting_headers(&self) -> (&str, &str) {
        (&self.reporting_endpoints, &self.report_to_header)
    }
    pub fn set_integrity_policy_headers(&mut self, enforce: String, report_only: String) {
        if !enforce.is_empty() {
            self.integrity_policy = enforce;
        }
        if !report_only.is_empty() {
            self.integrity_policy_ro = report_only;
        }
    }
    pub fn integrity_policy_headers(&self) -> (&str, &str) {
        (&self.integrity_policy, &self.integrity_policy_ro)
    }
    pub fn record_script_meta(&mut self, resolved_url: String, integrity: String, raw_src: String) {
        if self.script_meta_hints.len() >= 256 {
            self.script_meta_hints.clear();
        }
        self.script_meta_hints
            .insert(resolved_url, (integrity, raw_src));
    }
    pub fn record_parser_script_hint(&mut self, raw_src: String, integrity: String) {
        if self.parser_script_hints.len() < 256 {
            self.parser_script_hints.push((raw_src, integrity));
        }
    }
    fn lookup_script_hint(
        &self,
        doc_url: Option<&Url>,
        target_url: &Url,
    ) -> Option<(String, String)> {
        if let Some(hit) = self.script_meta_hints.get(target_url.as_str()) {
            return Some(hit.clone());
        }
        for (raw_src, integ) in &self.parser_script_hints {
            let resolved = Url::parse(raw_src)
                .ok()
                .or_else(|| doc_url.and_then(|du| du.join(raw_src).ok()));
            if resolved.as_ref().is_some_and(|u| u == target_url) {
                return Some((integ.clone(), raw_src.clone()));
            }
        }
        None
    }
    pub fn report_hash_targets(&self) -> Vec<(HashAlgo, String)> {
        const CHAIN: &[&str] = &["script-src-elem", "script-src", "default-src"];
        let mut out = Vec::new();
        for p in self.policies.iter().chain(self.report_only_policies.iter()) {
            let Some(ep) = p.report_to.as_deref().filter(|s| !s.is_empty()) else {
                continue;
            };
            let Some(srcs) = p.effective(CHAIN) else {
                continue;
            };
            if let Some(strongest) = srcs
                .iter()
                .filter_map(|expr| match expr {
                    SourceExpr::ReportHash(algo) => Some(*algo),
                    _ => None,
                })
                .max()
            {
                out.push((strongest, ep.to_string()));
            }
        }
        out
    }
    pub fn add_header_value(&mut self, header_value: &str) {
        for part in header_value.split(',') {
            if self.policies.len() >= MAX_CSP_POLICIES {
                break;
            }
            if let Some(policy) = CspPolicy::parse(part, false) {
                self.policies.push(policy);
                self.has_header_policy = true;
            }
        }
    }
    pub fn add_report_only_header_value(&mut self, header_value: &str) {
        for part in header_value.split(',') {
            if self.report_only_policies.len() >= MAX_CSP_POLICIES {
                break;
            }
            if let Some(policy) = CspPolicy::parse(part, false) {
                self.report_only_policies.push(policy);
                self.has_header_policy = true;
            }
        }
    }
    pub fn set_report_only_and_endpoints(&mut self, csp_ro: &str, ep: &str, rt: &str) {
        self.report_only_policies.clear();
        if !csp_ro.trim().is_empty() {
            self.add_report_only_header_value(csp_ro);
        }
        if !ep.is_empty() {
            self.reporting_endpoints = ep.to_string();
        }
        if !rt.is_empty() {
            self.report_to_header = rt.to_string();
        }
    }
    pub fn add_meta_content(&mut self, content: &str) {
        for part in content.split(',') {
            if self.policies.len() >= MAX_CSP_POLICIES {
                break;
            }
            if let Some(policy) = CspPolicy::parse(part, true) {
                self.policies.push(policy);
            }
        }
    }
    pub fn add_meta_content_for_nid(&mut self, nid: u32, content: &str) {
        if nid != 0 && !self.applied_meta_nids.insert(nid) {
            return;
        }
        self.add_meta_content(content);
    }
    pub fn push_violation(&mut self, v: QueuedCspViolation) {
        if self.pending_violations.len() < MAX_QUEUED_VIOLATIONS {
            self.pending_violations.push(v);
        }
    }
    pub fn take_violations(&mut self) -> Vec<QueuedCspViolation> {
        std::mem::take(&mut self.pending_violations)
    }
    pub fn has_pending_violations(&self) -> bool {
        !self.pending_violations.is_empty()
    }

    fn make_violation(
        &self,
        policy: &CspPolicy,
        disposition: &'static str,
        ctx: ViolationCtx<'_>,
        blocked_uri: String,
        eff_dir: &str,
        sample: String,
    ) -> QueuedCspViolation {
        let document_uri = ctx
            .doc_url
            .map(strip_url_for_report)
            .unwrap_or_else(|| ctx.doc_uri.to_string());
        let source_file = if ctx.source_file.is_empty() {
            String::new()
        } else if let Ok(mut u) = Url::parse(ctx.source_file) {
            if matches!(u.scheme(), "http" | "https" | "ws" | "wss") {
                u.set_query(None);
            }
            strip_url_for_report(&u)
        } else {
            String::new()
        };
        QueuedCspViolation {
            document_uri,
            referrer: ctx.referrer.to_string(),
            blocked_uri,
            violated_directive: eff_dir.to_string(),
            effective_directive: eff_dir.to_string(),
            original_policy: policy.raw_policy.clone(),
            disposition,
            status_code: self.doc_status_code(ctx.doc_url),
            source_file,
            line_number: ctx.line,
            column_number: ctx.col,
            sample,
            url_hash: String::new(),
            eval_hash: String::new(),
            report_uris: policy.report_uris.clone(),
            report_to: policy.report_to.clone(),
            reporting_endpoints: self.reporting_endpoints.clone(),
            report_to_header: self.report_to_header.clone(),
        }
    }

    fn eval_all_policies<F>(&mut self, ctx: ViolationCtx<'_>, eff_dir: &str, mut check: F) -> bool
    where
        F: FnMut(&CspPolicy) -> Option<(String, String)>,
    {
        let mut allowed = true;
        let mut queued = Vec::new();
        for (list, disp) in [
            (&self.policies, "enforce"),
            (&self.report_only_policies, "report"),
        ] {
            for p in list {
                if let Some((blocked_uri, sample)) = check(p) {
                    if disp == "enforce" {
                        allowed = false;
                    }
                    queued.push(self.make_violation(p, disp, ctx, blocked_uri, eff_dir, sample));
                }
            }
        }
        for v in queued {
            self.push_violation(v);
        }
        allowed
    }

    pub fn check_url_and_record(
        &mut self,
        ctx: ViolationCtx<'_>,
        kind: &str,
        target_url: &Url,
        nonce: Option<&str>,
        is_redirect: bool,
    ) -> bool {
        if self.is_empty()
            || (kind == "frame" && matches!(target_url.as_str(), "about:blank" | "about:srcdoc"))
        {
            return true;
        }
        let Some((eff_name, chain, ext_kind)) = url_directive_chain(kind) else {
            return true;
        };
        let blocked_uri = if (is_redirect || eff_name == "frame-src")
            && ctx.doc_url.is_some_and(|du| {
                matches!(target_url.scheme(), "http" | "https")
                    && du.origin() != target_url.origin()
            }) {
            target_url.origin().ascii_serialization()
        } else {
            let mut u_rep = target_url.clone();
            if u_rep.scheme().eq_ignore_ascii_case("ws") {
                let _ = u_rep.set_scheme("http");
            } else if u_rep.scheme().eq_ignore_ascii_case("wss") {
                let _ = u_rep.set_scheme("https");
            }
            strip_url_for_report(&u_rep)
        };
        let script_hint = ext_kind
            .is_script_like()
            .then(|| self.lookup_script_hint(ctx.doc_url, target_url))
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
        let before = self.pending_violations.len();
        let mut allowed = self.eval_all_policies(ctx, eff_name, |p| {
            let srcs = p.effective(chain)?;
            (!directive_allows_external(
                srcs,
                ctx.doc_url,
                target_url,
                nonce,
                integ_opt,
                raw_src_opt,
                ext_kind,
                is_redirect,
            ))
            .then(|| (blocked_uri.clone(), String::new()))
        });
        let is_mixed_http = ctx
            .doc_url
            .is_some_and(|du| du.scheme().eq_ignore_ascii_case("https"))
            && matches!(target_url.scheme(), "http" | "ws");
        if is_mixed_http {
            let mixed_ok = self.eval_all_policies(ctx, "block-all-mixed-content", |p| {
                p.block_all_mixed_content
                    .then(|| (blocked_uri.clone(), String::new()))
            });
            if !mixed_ok {
                allowed = false;
            }
        }
        if ext_kind.is_script_like() && matches!(target_url.scheme(), "http" | "https") {
            let hash_no_frag = target_url
                .as_str()
                .split('#')
                .next()
                .unwrap_or(target_url.as_str());
            if !hash_no_frag.is_empty() && self.pending_violations.len() > before {
                let uh = format!(
                    "url-sha256-{}",
                    STANDARD.encode(HashAlgo::Sha256.digest(hash_no_frag.as_bytes()))
                );
                for v in self.pending_violations.iter_mut().skip(before) {
                    v.url_hash = uh.clone();
                }
            }
        }
        allowed
    }

    pub fn check_inline_and_record(
        &mut self,
        ctx: ViolationCtx<'_>,
        kind: &str,
        source_text: &str,
        nonce: Option<&str>,
    ) -> bool {
        if self.is_empty() {
            return true;
        }
        let Some((eff_name, chain, is_attr)) = inline_directive_chain(kind) else {
            return true;
        };
        let is_dynamic_script_inline = kind == "script-dynamic-inline";
        self.eval_all_policies(ctx, eff_name, |p| {
            let srcs = p.effective(chain)?;
            if is_dynamic_script_inline
                && srcs.iter().any(|s| matches!(s, SourceExpr::StrictDynamic))
            {
                return None;
            }
            if directive_allows_inline(srcs, source_text, nonce, is_attr) {
                return None;
            }
            let sample = if directive_has_report_sample(srcs) {
                clip_sample(source_text)
            } else {
                String::new()
            };
            Some(("inline".to_string(), sample))
        })
    }

    pub fn check_eval_and_record(
        &mut self,
        ctx: ViolationCtx<'_>,
        is_wasm: bool,
        is_trusted_script: bool,
        sample_source: &str,
    ) -> bool {
        if self.is_empty() {
            return true;
        }
        const CHAIN: &[&str] = &["script-src", "default-src"];
        let blocked = if is_wasm { "wasm-eval" } else { "eval" };
        let tt_enforced = self.policies.iter().any(|p| p.requires_tt_script);
        let before = self.pending_violations.len();
        let allowed = self.eval_all_policies(ctx, "script-src", |p| {
            let srcs = p.effective(CHAIN)?;
            let ok = if is_wasm {
                srcs.iter()
                    .any(|s| matches!(s, SourceExpr::UnsafeEval | SourceExpr::WasmUnsafeEval))
            } else {
                srcs.iter().any(|s| {
                    matches!(s, SourceExpr::UnsafeEval)
                        || (tt_enforced
                            && is_trusted_script
                            && matches!(s, SourceExpr::TrustedTypesEval))
                })
            };
            if ok {
                return None;
            }
            let sample = if directive_has_report_sample(srcs) {
                clip_eval_sample(sample_source)
            } else {
                String::new()
            };
            Some((blocked.to_string(), sample))
        });
        if !is_wasm && !sample_source.is_empty() && self.pending_violations.len() > before {
            let eh = format!(
                "eval-sha256-{}",
                STANDARD.encode(HashAlgo::Sha256.digest(sample_source.as_bytes()))
            );
            for v in self.pending_violations.iter_mut().skip(before) {
                v.eval_hash = eh.clone();
            }
        }
        allowed
    }

    pub fn tt_sink_flags(&self) -> (bool, bool) {
        (
            self.policies.iter().any(|p| p.requires_tt_script),
            self.report_only_policies
                .iter()
                .any(|p| p.requires_tt_script),
        )
    }

    pub fn needs_eval_gate(&self) -> bool {
        if self.is_empty() {
            return false;
        }
        const CHAIN: &[&str] = &["script-src", "default-src"];
        self.policies
            .iter()
            .chain(self.report_only_policies.iter())
            .any(|p| {
                p.requires_tt_script
                    || p.effective(CHAIN).is_some_and(|srcs| {
                        !srcs.iter().any(|s| matches!(s, SourceExpr::UnsafeEval))
                    })
            })
    }

    pub fn record_tt_sink_violation(
        &mut self,
        ctx: ViolationCtx<'_>,
        sink_name: &str,
        value_sample: &str,
    ) -> bool {
        let sample = format!("{sink_name}|{}", clip_sample(value_sample));
        self.eval_all_policies(ctx, "require-trusted-types-for", |p| {
            p.requires_tt_script
                .then(|| ("trusted-types-sink".to_string(), sample.clone()))
        })
    }

    pub fn serialized_enforced(&self) -> String {
        self.policies
            .iter()
            .map(|p| p.raw_policy.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    }
    pub fn serialized_report_only(&self) -> String {
        self.report_only_policies
            .iter()
            .map(|p| p.raw_policy.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    }
    pub fn check_tt_policy_create(
        &mut self,
        ctx: ViolationCtx<'_>,
        policy_name: &str,
        extra_is_dup: bool,
    ) -> bool {
        let is_dup = extra_is_dup || self.created_tt_policies.iter().any(|n| n == policy_name);
        let valid_chars = is_valid_tt_policy_name(policy_name);
        let sample = clip_sample(policy_name);
        let allowed = self.eval_all_policies(ctx, "trusted-types", |p| {
            let tt = p.trusted_types.as_ref()?;
            let dup_blocked = is_dup && !tt.allow_duplicates;
            let name_ok =
                valid_chars && (tt.allow_any || tt.allowed_names.iter().any(|n| n == policy_name));
            (dup_blocked || !name_ok).then(|| ("trusted-types-policy".to_string(), sample.clone()))
        });
        if allowed && !self.created_tt_policies.iter().any(|n| n == policy_name) {
            self.created_tt_policies.push(policy_name.to_string());
        }
        allowed
    }

    pub fn check_webrtc_and_record(&mut self, ctx: ViolationCtx<'_>) -> bool {
        if self.is_empty() {
            return true;
        }
        self.eval_all_policies(ctx, "webrtc", |p| {
            p.webrtc_blocked.then(|| (String::new(), String::new()))
        })
    }

    pub fn allows_external_script(&self, doc: Option<&Url>, u: &Url, nonce: Option<&str>) -> bool {
        self.allows_url_kind("script", doc, u, nonce)
    }
    pub fn allows_dynamic_script(&self, doc: Option<&Url>, u: &Url, nonce: Option<&str>) -> bool {
        self.allows_url_kind("script-dynamic", doc, u, nonce)
    }
    pub fn allows_external_style(&self, doc: Option<&Url>, u: &Url, nonce: Option<&str>) -> bool {
        self.allows_url_kind("style", doc, u, nonce)
    }
    pub fn allows_connect(&self, doc: Option<&Url>, u: &Url) -> bool {
        self.allows_url_kind("connect", doc, u, None)
    }
    pub fn allows_base_uri(&self, doc: Option<&Url>, u: &Url) -> bool {
        self.allows_url_kind("base-uri", doc, u, None)
    }
    pub fn allows_inline_script(&self, src: &str, nonce: Option<&str>) -> bool {
        const CHAIN: &[&str] = &["script-src-elem", "script-src", "default-src"];
        self.policies.iter().all(|p| {
            p.effective(CHAIN)
                .is_none_or(|srcs| directive_allows_inline(srcs, src, nonce, false))
        })
    }
    pub fn allows_inline_style(&self, src: &str, nonce: Option<&str>) -> bool {
        const CHAIN: &[&str] = &["style-src-elem", "style-src", "default-src"];
        self.policies.iter().all(|p| {
            p.effective(CHAIN)
                .is_none_or(|srcs| directive_allows_inline(srcs, src, nonce, false))
        })
    }
}

fn sources_allow_url(sources: &[SourceExpr], doc_url: Option<&Url>, target_url: &Url) -> bool {
    !sources.is_empty()
        && sources
            .iter()
            .any(|expr| source_matches_url(expr, doc_url, target_url, false))
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::engine::general_purpose::STANDARD;
    use sha2::{Digest, Sha256, Sha384};

    #[test]
    fn sri_strongest_hash_and_unknown_algo_fallback() {
        let body = b"console.log('hello');";
        let sha256_b64 = STANDARD.encode(Sha256::digest(body));
        let sha384_b64 = STANDARD.encode(Sha384::digest(body));
        let bad_sha384 = STANDARD.encode(Sha384::digest(b"tampered"));

        assert!(verify_subresource_integrity(body, ""));
        assert!(verify_subresource_integrity(body, "md5-abcdef123456"));
        assert!(verify_subresource_integrity(
            body,
            &format!("sha256-{sha256_b64}")
        ));
        // Strongest algorithm (sha384) wins: matching sha256 + wrong sha384 MUST fail.
        assert!(!verify_subresource_integrity(
            body,
            &format!("sha256-{sha256_b64} sha384-{bad_sha384}")
        ));
        // Matching sha384 + wrong sha256 MUST pass, and `?opt` suffix is ignored.
        assert!(verify_subresource_integrity(
            body,
            &format!("sha256-AAAA sha384-{sha384_b64}?ct=text/javascript")
        ));
    }

    #[test]
    fn corp_enforces_same_origin_and_same_site_with_scheme_downgrade() {
        let mut same_origin_hdr = HashMap::new();
        same_origin_hdr.insert(
            "cross-origin-resource-policy".to_string(),
            "same-origin".to_string(),
        );
        let res_url = Url::parse("https://cdn.example.com/app.js").unwrap();
        assert!(check_corp_headers(&same_origin_hdr, "https://cdn.example.com", &res_url).is_ok());
        assert!(check_corp_headers(&same_origin_hdr, "https://www.example.com", &res_url).is_err());

        let mut same_site_hdr = HashMap::new();
        same_site_hdr.insert(
            "cross-origin-resource-policy".to_string(),
            "same-site".to_string(),
        );
        assert!(check_corp_headers(&same_site_hdr, "https://www.example.com", &res_url).is_ok());
        // HTTP initiator loading HTTPS same-site CORP resource is blocked.
        assert!(check_corp_headers(&same_site_hdr, "http://www.example.com", &res_url).is_err());
        assert!(check_corp_headers(&same_site_hdr, "https://evil.org", &res_url).is_err());
    }

    #[test]
    fn csp_script_nonce_hash_connect_and_meta_frame_ancestors() {
        let doc = Url::parse("https://app.example.com/page").unwrap();
        let code = "window.__ok = 1;";
        let code_hash = STANDARD.encode(Sha256::digest(code.as_bytes()));

        let mut csp = CspPolicyList::default();
        csp.add_header_value(&format!(
            "default-src 'self'; script-src 'self' 'unsafe-inline' 'nonce-r4nd0m' 'sha256-{code_hash}'; connect-src https://api.example.com"
        ));
        // 'unsafe-inline' is ignored when nonce/hash is present!
        assert!(!csp.allows_inline_script("alert(1)", None));
        assert!(csp.allows_inline_script("alert(1)", Some("r4nd0m")));
        assert!(csp.allows_inline_script(code, None));
        assert!(csp.allows_external_script(
            Some(&doc),
            &Url::parse("https://app.example.com/main.js").unwrap(),
            None
        ));
        assert!(!csp.allows_external_script(
            Some(&doc),
            &Url::parse("https://evil.org/x.js").unwrap(),
            None
        ));
        assert!(csp.allows_connect(
            Some(&doc),
            &Url::parse("https://api.example.com/v1").unwrap()
        ));
        assert!(!csp.allows_connect(
            Some(&doc),
            &Url::parse("https://app.example.com/v1").unwrap()
        ));

        // Meta CSP ignores frame-ancestors, HTTP CSP enforces it.
        let mut meta_csp = CspPolicyList::default();
        meta_csp.add_meta_content("frame-ancestors 'none'; script-src 'none'");
        assert!(meta_csp.allows_frame_ancestors(Some(&doc), &["https://other.org".to_string()]));
        assert!(!meta_csp.allows_inline_script("1", None));

        let mut hdr_csp = CspPolicyList::default();
        hdr_csp.add_header_value("frame-ancestors 'self' https://*.trusted.example");
        assert!(hdr_csp.allows_frame_ancestors(
            Some(&doc),
            &[
                "https://app.example.com".to_string(),
                "https://portal.trusted.example".to_string()
            ]
        ));
        assert!(
            !hdr_csp.allows_frame_ancestors(Some(&doc), &["https://trusted.example".to_string()])
        );

        // CSP3 'strict-dynamic': parser-inserted scripts ignore host allowlists and
        // require a matching nonce, whereas dynamically inserted scripts inherit trust
        // without needing a nonce or allowlist entry.
        let mut sd_csp = CspPolicyList::default();
        sd_csp.add_header_value(
            "script-src 'nonce-boot1' 'strict-dynamic' https://ignored.example; style-src 'self'",
        );
        let ignored_u = Url::parse("https://ignored.example/a.js").unwrap();
        let chunk_u = Url::parse("https://chunks.cdn.example/b.js").unwrap();
        assert!(!sd_csp.allows_external_script(Some(&doc), &ignored_u, None));
        assert!(sd_csp.allows_external_script(Some(&doc), &ignored_u, Some("boot1")));
        assert!(sd_csp.allows_dynamic_script(Some(&doc), &chunk_u, None));
        assert!(sd_csp.allows_external_style(
            Some(&doc),
            &Url::parse("https://app.example.com/a.css").unwrap(),
            None
        ));

        // Schemeless host source on an opaque-origin document (`data:`) must
        // NOT allow non-network schemes like `file://` or `ftp://`.
        let data_doc = Url::parse("data:text/html,hi").unwrap();
        let mut opaque_csp = CspPolicyList::default();
        opaque_csp.add_meta_content("script-src example.com");
        assert!(opaque_csp.allows_external_script(
            Some(&data_doc),
            &Url::parse("https://example.com/a.js").unwrap(),
            None
        ));
        assert!(!opaque_csp.allows_external_script(
            Some(&data_doc),
            &Url::parse("file://example.com/etc/passwd").unwrap(),
            None
        ));
        assert!(!opaque_csp.allows_external_script(
            None,
            &Url::parse("ftp://example.com/a.js").unwrap(),
            None
        ));
    }

    #[test]
    fn csp_webtransport_hashes_worklet_url_hash_and_webrtc() {
        let doc = Url::parse("https://web-platform.test:8443/csp/test.html").unwrap();
        let ctx = ViolationCtx::simple(Some(&doc), doc.as_str(), "");
        let u1 = Url::parse("https://www1.web-platform.test:9000/echo.py").unwrap();
        let u2 = Url::parse("https://www2.web-platform.test:9000/echo.py").unwrap();

        // 1. WebTransport without 'unsafe-webtransport-hashes' blocks serverCertificateHashes even for allowlisted URLs.
        let mut wt_no_hash = CspPolicyList::default();
        wt_no_hash
            .add_meta_content("connect-src 'self' https://www1.web-platform.test:9000/echo.py");
        assert!(wt_no_hash.check_url_and_record(ctx, "connect", &u1, None, false));
        assert!(!wt_no_hash.check_url_and_record(ctx, "connect", &u2, None, false));
        assert!(!wt_no_hash.check_url_and_record(
            ctx,
            "connect-webtransport-hashes",
            &u1,
            None,
            false
        ));
        let viols = wt_no_hash.take_violations();
        assert_eq!(viols.len(), 2);
        assert_eq!(viols[1].violated_directive, "connect-src");

        // 2. WebTransport WITH 'unsafe-webtransport-hashes' allows serverCertificateHashes to any URL.
        let mut wt_hash = CspPolicyList::default();
        wt_hash.add_meta_content(
            "connect-src 'self' 'unsafe-webtransport-hashes' https://www1.web-platform.test:9000/echo.py",
        );
        assert!(wt_hash.check_url_and_record(ctx, "connect", &u1, None, false));
        assert!(!wt_hash.check_url_and_record(ctx, "connect", &u2, None, false));
        assert!(wt_hash.check_url_and_record(ctx, "connect-webtransport-hashes", &u2, None, false));

        // 3. Worklet url-hashes match the raw specifier string (e.g. "./worklet_module.js").
        let raw_rel = "./worklet_module.js";
        let resolved_w =
            Url::parse("https://web-platform.test:8443/csp/worklet_module.js").unwrap();
        let rel_hash = STANDARD.encode(Sha256::digest(raw_rel.as_bytes()));
        let bare_hash = STANDARD.encode(Sha256::digest(b"worklet_module.js"));

        let mut wk_allow = CspPolicyList::default();
        wk_allow.add_header_value(&format!("script-src 'url-sha256-{rel_hash}'"));
        wk_allow.record_script_meta(resolved_w.to_string(), String::new(), raw_rel.to_string());
        assert!(wk_allow.check_url_and_record(ctx, "worklet", &resolved_w, None, false));

        let mut wk_block = CspPolicyList::default();
        wk_block.add_header_value(&format!("script-src 'url-sha256-{bare_hash}'"));
        wk_block.record_script_meta(resolved_w.to_string(), String::new(), raw_rel.to_string());
        assert!(!wk_block.check_url_and_record(ctx, "worklet", &resolved_w, None, false));

        // 4. CSP `webrtc` directive: absent / default-src 'none' / 'allow' allow; 'block' and unknown tokens block.
        let mut rtc_def_none = CspPolicyList::default();
        rtc_def_none.add_meta_content("default-src 'none'");
        assert!(rtc_def_none.check_webrtc_and_record(ctx));

        let mut rtc_allow = CspPolicyList::default();
        rtc_allow.add_meta_content("webrtc 'allow'");
        assert!(rtc_allow.check_webrtc_and_record(ctx));

        let mut rtc_block = CspPolicyList::default();
        rtc_block.add_meta_content("webrtc 'block'");
        assert!(!rtc_block.check_webrtc_and_record(ctx));

        let mut rtc_unk = CspPolicyList::default();
        rtc_unk.add_meta_content("webrtc 'unrecognized'");
        assert!(!rtc_unk.check_webrtc_and_record(ctx));
    }
}
