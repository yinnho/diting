//! Core Web Platform security policies:
//! - Subresource Integrity (W3C SRI: `sha256`/`sha384`/`sha512`, strongest-algorithm selection)
//! - Cross-Origin-Resource-Policy (Fetch CORP: `same-origin`, `same-site`, `cross-origin`)
//! - Content-Security-Policy Level 3 (`default-src`, `script-src`, `script-src-elem`,
//!   `style-src`, `style-src-elem`, `connect-src`, `frame-ancestors`, `<meta>` delivery rules)
//! - `X-Frame-Options` (`DENY`, `SAMEORIGIN`) for `<iframe>` framing checks

use std::collections::HashMap;

use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
use base64::Engine as _;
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
}

fn decode_hash_base64(s: &str) -> Option<Vec<u8>> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return None;
    }
    STANDARD
        .decode(trimmed)
        .or_else(|_| STANDARD_NO_PAD.decode(trimmed.trim_end_matches('=')))
        .or_else(|_| URL_SAFE.decode(trimmed))
        .or_else(|_| URL_SAFE_NO_PAD.decode(trimmed.trim_end_matches('=')))
        .ok()
}

/// Verify W3C Subresource Integrity metadata (`integrity="sha256-... sha384-..."`)
/// against `body`.
///
/// Per W3C SRI §3.3–3.4:
/// - Empty metadata or metadata containing ONLY unrecognized hash functions passes (`true`).
/// - Among recognized algorithms (`sha512 > sha384 > sha256`), only tokens using the
///   strongest present algorithm are considered.
/// - Returns `true` iff at least one strongest-algorithm token matches `body`.
pub fn verify_subresource_integrity(body: &[u8], integrity_metadata: &str) -> bool {
    let mut parsed: Vec<(HashAlgo, Option<Vec<u8>>)> = Vec::new();
    for raw_tok in integrity_metadata.split_ascii_whitespace() {
        let without_opts = raw_tok.split('?').next().unwrap_or(raw_tok);
        let Some((alg_str, b64_part)) = without_opts.split_once('-') else {
            continue;
        };
        let Some(algo) = HashAlgo::from_prefix(alg_str) else {
            continue;
        };
        if b64_part.is_empty() {
            continue;
        }
        parsed.push((algo, decode_hash_base64(b64_part)));
    }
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
///
/// Header name matching is case-insensitive; header token values (`same-origin`,
/// `same-site`, `cross-origin`) are case-sensitive after ASCII-whitespace trimming.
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
            // Fetch §4.9 step 5.3.2: HTTP initiator cannot load HTTPS same-site CORP resource.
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
        // "cross-origin" or unrecognized / multi-valued conflict tokens default to allow per Fetch CORP.
        _ => Ok(()),
    }
}

/// Check `X-Frame-Options` (`DENY` / `SAMEORIGIN`) against all embedding ancestor origins.
/// Ignored when the response also carries a CSP `frame-ancestors` directive (CSP3 §6.1.4.2).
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
    StrictDynamic,
    Nonce(String),
    Hash(HashAlgo, Vec<u8>),
    Scheme(String),
    Host {
        scheme: Option<String>,
        host: HostPattern,
        port: PortPattern,
        path: Option<String>,
    },
}

fn default_port_for_scheme(scheme: &str) -> Option<u16> {
    match scheme {
        "http" | "ws" => Some(80),
        "https" | "wss" => Some(443),
        "ftp" => Some(21),
        _ => None,
    }
}

fn scheme_matches_with_upgrade(source_scheme: &str, target_scheme: &str) -> bool {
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

fn parse_source_expr(raw: &str) -> Option<SourceExpr> {
    let tok = raw.trim();
    if tok.is_empty() {
        return None;
    }
    if tok.starts_with('\'') && tok.ends_with('\'') && tok.len() >= 2 {
        let inner = &tok[1..tok.len() - 1];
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
        if inner.eq_ignore_ascii_case("strict-dynamic") {
            return Some(SourceExpr::StrictDynamic);
        }
        if let Some(rest) = inner.get(6..) {
            if inner[..6].eq_ignore_ascii_case("nonce-") && !rest.is_empty() {
                return Some(SourceExpr::Nonce(rest.to_string()));
            }
        }
        if let Some((alg_str, b64_part)) = inner.split_once('-') {
            if let Some(algo) = HashAlgo::from_prefix(alg_str) {
                if let Some(bytes) = decode_hash_base64(b64_part) {
                    return Some(SourceExpr::Hash(algo, bytes));
                }
            }
        }
        return None;
    }
    if tok == "*" {
        return Some(SourceExpr::Star);
    }
    if let Some(sc) = tok.strip_suffix(':') {
        if !sc.is_empty()
            && sc.bytes().next().is_some_and(|b| b.is_ascii_alphabetic())
            && sc
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
        {
            return Some(SourceExpr::Scheme(sc.to_ascii_lowercase()));
        }
    }
    parse_host_source(tok)
}

fn parse_host_source(tok: &str) -> Option<SourceExpr> {
    let (scheme, rest) = if let Some((sc, after)) = tok.split_once("://") {
        if sc.is_empty() {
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
    if authority.is_empty() {
        return None;
    }
    let (host_str, port) = if authority.starts_with('[') {
        let close = authority.find(']')?;
        let h = &authority[..=close];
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
        if sub.is_empty() {
            return None;
        }
        HostPattern::WildcardSubdomain(sub.to_ascii_lowercase())
    } else {
        HostPattern::Exact(host_str.to_ascii_lowercase())
    };
    Some(SourceExpr::Host {
        scheme,
        host,
        port,
        path,
    })
}

fn source_matches_url(expr: &SourceExpr, doc_url: Option<&Url>, target: &Url) -> bool {
    let target_scheme = target.scheme().to_ascii_lowercase();
    match expr {
        SourceExpr::None
        | SourceExpr::UnsafeInline
        | SourceExpr::UnsafeEval
        | SourceExpr::StrictDynamic
        | SourceExpr::Nonce(_)
        | SourceExpr::Hash(_, _) => false,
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
            if let Some(p) = path {
                if !p.is_empty() {
                    let tp = target.path();
                    if p.ends_with('/') {
                        if !tp.starts_with(p.as_str()) {
                            return false;
                        }
                    } else if tp != p.as_str() {
                        return false;
                    }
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

fn directive_allows_inline(sources: &[SourceExpr], source_text: &str, nonce: Option<&str>) -> bool {
    if sources.is_empty() {
        return false;
    }
    if directive_allows_nonce(sources, nonce) {
        return true;
    }
    let mut has_nonce_or_hash = false;
    let mut has_unsafe_inline = false;
    for expr in sources {
        match expr {
            SourceExpr::Nonce(_) => has_nonce_or_hash = true,
            SourceExpr::Hash(algo, expected) => {
                has_nonce_or_hash = true;
                if algo.digest(source_text.as_bytes()).as_slice() == expected.as_slice() {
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
    Other,
}

fn directive_allows_external(
    sources: &[SourceExpr],
    doc_url: Option<&Url>,
    target_url: &Url,
    nonce: Option<&str>,
    kind: ExternalKind,
) -> bool {
    if sources.is_empty() {
        return false;
    }
    if directive_allows_nonce(sources, nonce) {
        return true;
    }
    // CSP3 §6.7.2.1 (`'strict-dynamic'`): applies only to script directives.
    // - Non-parser-inserted (dynamically created) scripts inherit trust from
    //   the already-trusted script that inserted them and are allowed.
    // - Parser-inserted scripts ignore host/scheme/`'self'`/`*` allowlists and
    //   must carry a matching nonce.
    if kind != ExternalKind::Other
        && sources
            .iter()
            .any(|s| matches!(s, SourceExpr::StrictDynamic))
    {
        return kind == ExternalKind::DynamicScript;
    }
    sources
        .iter()
        .any(|expr| source_matches_url(expr, doc_url, target_url))
}

#[derive(Debug, Clone, Default)]
pub struct CspPolicy {
    directives: HashMap<String, Vec<SourceExpr>>,
    raw_policy: String,
    report_to: Option<String>,
}

#[derive(Debug, Clone)]
pub struct CspViolation {
    pub effective_directive: String,
    pub violated_directive: String,
    pub original_policy: String,
    pub report_to: Option<String>,
}

impl CspPolicy {
    pub fn parse(serialized: &str, via_meta: bool) -> Option<Self> {
        let mut directives = HashMap::new();
        let mut report_to = None;
        for raw_dir in serialized.split(';') {
            let trimmed = raw_dir.trim();
            if trimmed.is_empty() {
                continue;
            }
            let mut tokens = trimmed.split_ascii_whitespace();
            let Some(raw_name) = tokens.next() else {
                continue;
            };
            let name = raw_name.to_ascii_lowercase();
            // CSP3 §3.2.1: `<meta http-equiv="Content-Security-Policy">` MUST ignore
            // `frame-ancestors`, `report-uri`, `report-to`, and `sandbox`.
            if via_meta
                && matches!(
                    name.as_str(),
                    "frame-ancestors" | "report-uri" | "report-to" | "sandbox"
                )
            {
                continue;
            }
            // CSP3 §2.2.2 step 2.4: duplicate directive names in the same policy are ignored.
            if directives.contains_key(&name) {
                continue;
            }
            if name == "report-to" {
                report_to = tokens.next().map(|s| s.to_string());
                directives.insert(name, Vec::new());
                continue;
            }
            let exprs: Vec<SourceExpr> = tokens.filter_map(parse_source_expr).collect();
            directives.insert(name, exprs);
        }
        (!directives.is_empty()).then_some(Self {
            directives,
            raw_policy: serialized.trim().to_string(),
            report_to,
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
                // Return the static name from `chain`? Use matching static slice below.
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
        "script-src" => "script-src",
        "worker-src" => "worker-src",
        "child-src" => "child-src",
        "style-src-elem" => "style-src-elem",
        "style-src" => "style-src",
        "default-src" => "default-src",
        _ => "default-src",
    }
}

/// Active Content-Security-Policy list on a Document or Worker realm.
/// Every policy in the list must allow a resource/action (conjunction).
#[derive(Debug, Clone, Default)]
pub struct CspPolicyList {
    policies: Vec<CspPolicy>,
}

const MAX_CSP_POLICIES: usize = 64;

impl CspPolicyList {
    pub fn is_empty(&self) -> bool {
        self.policies.is_empty()
    }

    pub fn has_frame_ancestors(&self) -> bool {
        self.policies
            .iter()
            .any(|p| p.directives.contains_key("frame-ancestors"))
    }

    /// Add one or more comma-separated serialized CSP policies from an HTTP
    /// `Content-Security-Policy` header.
    pub fn add_header_value(&mut self, header_value: &str) {
        for part in header_value.split(',') {
            if self.policies.len() >= MAX_CSP_POLICIES {
                break;
            }
            if let Some(policy) = CspPolicy::parse(part, false) {
                self.policies.push(policy);
            }
        }
    }

    /// Add one or more comma-separated serialized CSP policies from a
    /// `<meta http-equiv="Content-Security-Policy" content="...">` element.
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

    pub fn allows_external_script(
        &self,
        doc_url: Option<&Url>,
        script_url: &Url,
        nonce: Option<&str>,
    ) -> bool {
        const CHAIN: &[&str] = &["script-src-elem", "script-src", "default-src"];
        self.policies.iter().all(|p| match p.effective(CHAIN) {
            Some(srcs) => directive_allows_external(
                srcs,
                doc_url,
                script_url,
                nonce,
                ExternalKind::ParserScript,
            ),
            None => true,
        })
    }

    pub fn allows_dynamic_script(
        &self,
        doc_url: Option<&Url>,
        script_url: &Url,
        nonce: Option<&str>,
    ) -> bool {
        const CHAIN: &[&str] = &["script-src-elem", "script-src", "default-src"];
        self.policies.iter().all(|p| match p.effective(CHAIN) {
            Some(srcs) => directive_allows_external(
                srcs,
                doc_url,
                script_url,
                nonce,
                ExternalKind::DynamicScript,
            ),
            None => true,
        })
    }

    pub fn allows_inline_script(&self, inline_source: &str, nonce: Option<&str>) -> bool {
        const CHAIN: &[&str] = &["script-src-elem", "script-src", "default-src"];
        self.policies.iter().all(|p| match p.effective(CHAIN) {
            Some(srcs) => directive_allows_inline(srcs, inline_source, nonce),
            None => true,
        })
    }

    pub fn allows_external_style(
        &self,
        doc_url: Option<&Url>,
        style_url: &Url,
        nonce: Option<&str>,
    ) -> bool {
        const CHAIN: &[&str] = &["style-src-elem", "style-src", "default-src"];
        self.policies.iter().all(|p| match p.effective(CHAIN) {
            Some(srcs) => {
                directive_allows_external(srcs, doc_url, style_url, nonce, ExternalKind::Other)
            }
            None => true,
        })
    }

    pub fn allows_inline_style(&self, inline_source: &str, nonce: Option<&str>) -> bool {
        const CHAIN: &[&str] = &["style-src-elem", "style-src", "default-src"];
        self.policies.iter().all(|p| match p.effective(CHAIN) {
            Some(srcs) => directive_allows_inline(srcs, inline_source, nonce),
            None => true,
        })
    }

    pub fn allows_connect(&self, doc_url: Option<&Url>, target_url: &Url) -> bool {
        const CHAIN: &[&str] = &["connect-src", "default-src"];
        self.policies.iter().all(|p| match p.effective(CHAIN) {
            Some(srcs) => sources_allow_url(srcs, doc_url, target_url),
            None => true,
        })
    }

    pub fn allows_worker(&self, doc_url: Option<&Url>, worker_url: &Url) -> bool {
        const CHAIN: &[&str] = &["worker-src", "child-src", "script-src", "default-src"];
        self.policies.iter().all(|p| match p.effective(CHAIN) {
            Some(srcs) => sources_allow_url(srcs, doc_url, worker_url),
            None => true,
        })
    }

    pub fn check_policy_violations(
        &self,
        doc_url: Option<&Url>,
        kind: &str,
        target_url: &Url,
    ) -> Vec<CspViolation> {
        let (eff_name, chain): (&str, &[&str]) = match kind {
            "connect" => ("connect-src", &["connect-src", "default-src"]),
            "script-elem" => (
                "script-src-elem",
                &["script-src-elem", "script-src", "default-src"],
            ),
            "worker" => (
                "worker-src",
                &["worker-src", "child-src", "script-src", "default-src"],
            ),
            _ => return Vec::new(),
        };
        let mut out = Vec::new();
        for p in &self.policies {
            if let Some((violated_dir, srcs)) = p.effective_named(chain) {
                if !sources_allow_url(srcs, doc_url, target_url) {
                    out.push(CspViolation {
                        effective_directive: eff_name.to_string(),
                        violated_directive: violated_dir.to_string(),
                        original_policy: p.raw_policy.clone(),
                        report_to: p.report_to.clone(),
                    });
                }
            }
        }
        out
    }

    /// Check `frame-ancestors` (NO fallback to `default-src`).
    /// Every ancestor origin in `ancestor_origins` must satisfy every policy
    /// that declares `frame-ancestors`.
    pub fn allows_frame_ancestors(
        &self,
        frame_url: Option<&Url>,
        ancestor_origins: &[String],
    ) -> bool {
        for policy in &self.policies {
            let Some(srcs) = policy.directives.get("frame-ancestors") else {
                continue;
            };
            if srcs.is_empty() || srcs.iter().all(|s| matches!(s, SourceExpr::None)) {
                return false;
            }
            for anc in ancestor_origins {
                if anc.is_empty() || anc == "null" {
                    return false;
                }
                let Ok(anc_url) = Url::parse(anc) else {
                    return false;
                };
                if !sources_allow_url(srcs, frame_url, &anc_url) {
                    return false;
                }
            }
        }
        true
    }
}

fn sources_allow_url(sources: &[SourceExpr], doc_url: Option<&Url>, target_url: &Url) -> bool {
    if sources.is_empty() {
        return false;
    }
    sources
        .iter()
        .any(|expr| source_matches_url(expr, doc_url, target_url))
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
