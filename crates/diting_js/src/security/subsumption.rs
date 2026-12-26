//! W3C CSP Embedded Enforcement (`Sec-Required-CSP`, `Allow-CSP-From`,
//! subsumption algorithm, and nested-iframe cascade).

use std::collections::{BTreeSet, HashMap, HashSet};

use url::Url;

use super::sri_extra::{default_port_for_scheme, has_invalid_directive_bytes};
use super::{
    HashAlgo, HostPattern, PortPattern, SourceExpr, TrustedTypesDirective, parse_source_expr,
};

/// Validate an `<iframe csp="...">` attribute value per W3C CSP Embedded Enforcement §3.1.
/// Returns `Some(raw)` when valid to send in `Sec-Required-CSP`, or `None` when invalid.
pub fn validate_required_csp(raw: &str) -> Option<String> {
    if raw.len() > 4096 {
        return None;
    }
    let trimmed = raw.trim_matches(|c: char| c == ' ' || c == '\t');
    if trimmed.is_empty() {
        return None;
    }
    // Reject comma (multiple policies), CR/LF (header injection), non-ASCII, and control bytes.
    if raw.bytes().any(|b| {
        b == b','
            || b == b'\r'
            || b == b'\n'
            || !b.is_ascii()
            || (b < 0x20 && b != b'\t')
            || b == 0x7F
    }) {
        return None;
    }
    let mut saw_directive = false;
    for part in raw.split(';') {
        let dir = part.trim_matches([' ', '\t']);
        if dir.is_empty() {
            continue;
        }
        saw_directive = true;
        let (name, val) = match dir.find([' ', '\t']) {
            Some(i) => (&dir[..i], dir[i..].trim_matches([' ', '\t'])),
            None => (dir, ""),
        };
        if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
            return None;
        }
        if name.eq_ignore_ascii_case("report-uri") || name.eq_ignore_ascii_case("report-to") {
            return None;
        }
        if has_invalid_directive_bytes(val) {
            return None;
        }
    }
    if !saw_directive {
        return None;
    }
    Some(raw.to_string())
}

/// Validate `Allow-CSP-From` response header against the embedder's serialized origin.
pub fn is_valid_allow_csp_from(hdr: &str, embedder_origin: &str) -> bool {
    let t = hdr.trim_matches(|c: char| c == ' ' || c == '\t');
    if t.is_empty() || !t.is_ascii() || t.bytes().any(|b| b.is_ascii_whitespace()) {
        return false;
    }
    if t == "*" {
        return true;
    }
    if embedder_origin.is_empty() {
        return false;
    }
    let Ok(u) = Url::parse(t) else {
        return false;
    };
    if !matches!(u.scheme(), "http" | "https") {
        return false;
    }
    u.origin().ascii_serialization() == embedder_origin
}

fn is_known_fetch_or_nav_directive(name: &str) -> bool {
    matches!(
        name,
        "default-src"
            | "script-src"
            | "script-src-elem"
            | "script-src-attr"
            | "style-src"
            | "style-src-elem"
            | "style-src-attr"
            | "img-src"
            | "connect-src"
            | "font-src"
            | "frame-src"
            | "child-src"
            | "media-src"
            | "object-src"
            | "worker-src"
            | "manifest-src"
            | "prefetch-src"
            | "form-action"
            | "base-uri"
            | "navigate-to"
    )
}

fn is_script_directive(name: &str) -> bool {
    matches!(name, "script-src" | "script-src-elem" | "script-src-attr")
}

fn fallback_chain(dir: &str) -> &'static [&'static str] {
    match dir {
        "script-src-elem" => &["script-src-elem", "script-src", "default-src"],
        "script-src-attr" => &["script-src-attr", "script-src", "default-src"],
        "script-src" => &["script-src", "default-src"],
        "style-src-elem" => &["style-src-elem", "style-src", "default-src"],
        "style-src-attr" => &["style-src-attr", "style-src", "default-src"],
        "style-src" => &["style-src", "default-src"],
        "frame-src" => &["frame-src", "child-src", "default-src"],
        "worker-src" => &["worker-src", "child-src", "script-src", "default-src"],
        "child-src" => &["child-src", "default-src"],
        "img-src" => &["img-src", "default-src"],
        "connect-src" => &["connect-src", "default-src"],
        "font-src" => &["font-src", "default-src"],
        "media-src" => &["media-src", "default-src"],
        "object-src" => &["object-src", "default-src"],
        "manifest-src" => &["manifest-src", "default-src"],
        "prefetch-src" => &["prefetch-src", "default-src"],
        "default-src" => &["default-src"],
        "form-action" => &["form-action"],
        "base-uri" => &["base-uri"],
        "navigate-to" => &["navigate-to"],
        _ => &[],
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct NormHost {
    /// Explicit scheme, or empty string if unspecified (matches origin scheme / http+https).
    scheme: String,
    host: HostPattern,
    port: PortPattern,
    /// Normalized path: `""` means any path (`/` and empty are equivalent).
    path: String,
}

#[derive(Debug, Clone, Default)]
struct NormSourceList {
    schemes: BTreeSet<String>,
    hosts: Vec<NormHost>,
    allow_unsafe_inline: bool,
    allow_unsafe_eval: bool,
    allow_unsafe_hashes: bool,
    allow_unsafe_hashed_attrs: bool,
    allow_strict_dynamic: bool,
    nonces: BTreeSet<String>,
    hashes: BTreeSet<(u8, String)>,
}

fn parse_syntactic_hash(tok: &str) -> Option<(u8, String)> {
    let inner = tok.strip_prefix('\'')?.strip_suffix('\'')?;
    let (alg_str, b64_part) = inner.split_once('-')?;
    let algo = HashAlgo::from_prefix(alg_str)?;
    if b64_part.is_empty() || !super::sri_extra::is_valid_sri_b64_syntax(b64_part) {
        return None;
    }
    let canon: String = b64_part
        .trim_end_matches('=')
        .chars()
        .map(|c| match c {
            '-' => '+',
            '_' => '/',
            other => other,
        })
        .collect();
    Some((algo_tag(algo), canon))
}

fn algo_tag(a: HashAlgo) -> u8 {
    match a {
        HashAlgo::Sha256 => 1,
        HashAlgo::Sha384 => 2,
        HashAlgo::Sha512 => 3,
    }
}

fn norm_path(p: Option<&str>) -> String {
    match p {
        None | Some("") | Some("/") => String::new(),
        Some(s) => s.to_string(),
    }
}

fn origin_host_expr(origin: Option<&Url>) -> Option<NormHost> {
    let u = origin?;
    let host = u.host_str()?.to_ascii_lowercase();
    let scheme = u.scheme().to_ascii_lowercase();
    let port = match u.port() {
        Some(p) => PortPattern::Exact(p),
        None => PortPattern::Default,
    };
    Some(NormHost {
        scheme,
        host: HostPattern::Exact(host),
        port,
        path: String::new(),
    })
}

fn expand_wildcard_schemes(out: &mut BTreeSet<String>) {
    for sc in ["http", "https", "ws", "wss", "ftp"] {
        out.insert(sc.to_string());
    }
}

fn normalize_raw_sources(
    raw_tokens: &[String],
    dir_name: &str,
    origin: Option<&Url>,
) -> NormSourceList {
    let mut norm = NormSourceList::default();
    let is_script = is_script_directive(dir_name);
    let mut raw_unsafe_inline = false;
    let mut saw_non_none = false;

    for tok in raw_tokens {
        let low = tok.to_ascii_lowercase();
        if low == "'none'" {
            continue;
        }
        if low == "'unsafe-hashed-attributes'" {
            saw_non_none = true;
            norm.allow_unsafe_hashed_attrs = true;
            continue;
        }
        if let Some(h) = parse_syntactic_hash(tok) {
            saw_non_none = true;
            norm.hashes.insert(h);
            continue;
        }
        let Some(expr) = parse_source_expr(tok) else {
            continue;
        };
        saw_non_none = true;
        match expr {
            SourceExpr::None => {}
            SourceExpr::Star => {
                expand_wildcard_schemes(&mut norm.schemes);
            }
            SourceExpr::SelfOrigin => {
                if let Some(oh) = origin_host_expr(origin) {
                    norm.hosts.push(oh);
                }
            }
            SourceExpr::UnsafeInline => raw_unsafe_inline = true,
            SourceExpr::UnsafeEval => norm.allow_unsafe_eval = true,
            SourceExpr::UnsafeHashes => norm.allow_unsafe_hashes = true,
            SourceExpr::StrictDynamic => {
                if is_script {
                    norm.allow_strict_dynamic = true;
                }
            }
            SourceExpr::Nonce(n) => {
                norm.nonces.insert(n);
            }
            SourceExpr::Hash(_, _) => {}
            SourceExpr::Scheme(sc) => {
                norm.schemes.insert(sc);
            }
            SourceExpr::Host {
                scheme,
                host,
                port,
                path,
            } => {
                let sc = scheme
                    .or_else(|| origin.map(|u| u.scheme().to_ascii_lowercase()))
                    .unwrap_or_else(|| "http".to_string());
                let h = NormHost {
                    scheme: sc,
                    host,
                    port,
                    path: norm_path(path.as_deref()),
                };
                if matches!(h.host, HostPattern::Any)
                    && matches!(h.port, PortPattern::Any | PortPattern::Default)
                    && h.path.is_empty()
                {
                    norm.schemes.insert(h.scheme);
                } else {
                    norm.hosts.push(h);
                }
            }
            _ => {}
        }
    }

    if !saw_non_none {
        return NormSourceList::default();
    }

    // `'strict-dynamic'` on script directives makes host, scheme, `'self'`, and `'unsafe-inline'` ineffective.
    if norm.allow_strict_dynamic {
        norm.schemes.clear();
        norm.hosts.clear();
        norm.allow_unsafe_inline = false;
    } else {
        // `'unsafe-inline'` is ineffective if nonces or hashes are present.
        norm.allow_unsafe_inline =
            raw_unsafe_inline && norm.nonces.is_empty() && norm.hashes.is_empty();
    }

    norm
}

/// Does scheme `req_sc` subsume `ret_sc` (allowing secure upgrades http->https, ws->wss)?
fn scheme_subsumes(req_sc: &str, ret_sc: &str) -> bool {
    if req_sc == ret_sc {
        return true;
    }
    matches!((req_sc, ret_sc), ("http", "https") | ("ws", "wss"))
}

fn intersect_schemes(a: &str, b: &str) -> Option<String> {
    if scheme_subsumes(a, b) {
        Some(b.to_string())
    } else if scheme_subsumes(b, a) {
        Some(a.to_string())
    } else {
        None
    }
}

fn host_subsumes(req: &HostPattern, ret: &HostPattern) -> bool {
    match (req, ret) {
        (HostPattern::Any, _) => true,
        (_, HostPattern::Any) => false,
        (HostPattern::Exact(r), HostPattern::Exact(t)) => r == t,
        (HostPattern::Exact(_), HostPattern::WildcardSubdomain(_)) => false,
        (HostPattern::WildcardSubdomain(r), HostPattern::WildcardSubdomain(t)) => {
            t == r || t.ends_with(&format!(".{r}"))
        }
        (HostPattern::WildcardSubdomain(r), HostPattern::Exact(t)) => t.ends_with(&format!(".{r}")),
    }
}

fn intersect_host_pattern(a: &HostPattern, b: &HostPattern) -> Option<HostPattern> {
    if host_subsumes(a, b) {
        Some(b.clone())
    } else if host_subsumes(b, a) {
        Some(a.clone())
    } else {
        None
    }
}

fn is_default_port_for(scheme: &str, port: PortPattern) -> bool {
    match port {
        PortPattern::Default => true,
        PortPattern::Exact(p) => default_port_for_scheme(scheme) == Some(p),
        PortPattern::Any => false,
    }
}

fn port_subsumes(req_sc: &str, req_p: PortPattern, ret_sc: &str, ret_p: PortPattern) -> bool {
    match req_p {
        PortPattern::Any => true,
        PortPattern::Default => is_default_port_for(ret_sc, ret_p),
        PortPattern::Exact(rp) => match ret_p {
            PortPattern::Any => false,
            PortPattern::Exact(tp) => {
                rp == tp
                    || (default_port_for_scheme(req_sc) == Some(rp)
                        && default_port_for_scheme(ret_sc) == Some(tp))
            }
            PortPattern::Default => default_port_for_scheme(req_sc) == Some(rp),
        },
    }
}

fn intersect_port(
    a_sc: &str,
    a_p: PortPattern,
    b_sc: &str,
    b_p: PortPattern,
    res_sc: &str,
) -> Option<PortPattern> {
    match (a_p, b_p) {
        (PortPattern::Any, other) | (other, PortPattern::Any) => Some(other),
        (PortPattern::Default, PortPattern::Default) => Some(PortPattern::Default),
        (PortPattern::Default, PortPattern::Exact(p)) => {
            if is_default_port_for(b_sc, PortPattern::Exact(p)) {
                Some(PortPattern::Default)
            } else {
                None
            }
        }
        (PortPattern::Exact(p), PortPattern::Default) => {
            if is_default_port_for(a_sc, PortPattern::Exact(p)) {
                Some(PortPattern::Default)
            } else {
                None
            }
        }
        (PortPattern::Exact(pa), PortPattern::Exact(pb)) => {
            if pa == pb {
                Some(PortPattern::Exact(pa))
            } else if default_port_for_scheme(a_sc) == Some(pa)
                && default_port_for_scheme(b_sc) == Some(pb)
            {
                default_port_for_scheme(res_sc)
                    .map(PortPattern::Exact)
                    .or(Some(PortPattern::Default))
            } else {
                None
            }
        }
    }
}

fn path_subsumes(req_path: &str, ret_path: &str) -> bool {
    if req_path.is_empty() {
        return true;
    }
    if ret_path.is_empty() {
        return false;
    }
    if req_path.ends_with('/') {
        ret_path.starts_with(req_path)
    } else {
        ret_path == req_path
    }
}

fn intersect_path(a: &str, b: &str) -> Option<String> {
    if path_subsumes(a, b) {
        Some(b.to_string())
    } else if path_subsumes(b, a) {
        Some(a.to_string())
    } else {
        None
    }
}

fn host_expr_subsumes(req: &NormHost, ret: &NormHost) -> bool {
    scheme_subsumes(&req.scheme, &ret.scheme)
        && host_subsumes(&req.host, &ret.host)
        && port_subsumes(&req.scheme, req.port, &ret.scheme, ret.port)
        && path_subsumes(&req.path, &ret.path)
}

fn intersect_host_exprs(a: &NormHost, b: &NormHost) -> Option<NormHost> {
    let scheme = intersect_schemes(&a.scheme, &b.scheme)?;
    let host = intersect_host_pattern(&a.host, &b.host)?;
    let port = intersect_port(&a.scheme, a.port, &b.scheme, b.port, &scheme)?;
    let path = intersect_path(&a.path, &b.path)?;
    Some(NormHost {
        scheme,
        host,
        port,
        path,
    })
}

fn intersect_norm_lists(a: &NormSourceList, b: &NormSourceList) -> NormSourceList {
    let mut out = NormSourceList {
        allow_unsafe_inline: a.allow_unsafe_inline && b.allow_unsafe_inline,
        allow_unsafe_eval: a.allow_unsafe_eval && b.allow_unsafe_eval,
        allow_unsafe_hashes: a.allow_unsafe_hashes && b.allow_unsafe_hashes,
        allow_unsafe_hashed_attrs: a.allow_unsafe_hashed_attrs && b.allow_unsafe_hashed_attrs,
        allow_strict_dynamic: a.allow_strict_dynamic && b.allow_strict_dynamic,
        nonces: a.nonces.intersection(&b.nonces).cloned().collect(),
        hashes: a.hashes.intersection(&b.hashes).cloned().collect(),
        ..Default::default()
    };

    // Schemes ∩ Schemes
    for sa in &a.schemes {
        for sb in &b.schemes {
            if let Some(sc) = intersect_schemes(sa, sb) {
                out.schemes.insert(sc);
            }
        }
    }
    // Schemes ∩ Hosts
    for sa in &a.schemes {
        for hb in &b.hosts {
            if let Some(sc) = intersect_schemes(sa, &hb.scheme) {
                let mut h = hb.clone();
                h.scheme = sc;
                out.hosts.push(h);
            }
        }
    }
    for sb in &b.schemes {
        for ha in &a.hosts {
            if let Some(sc) = intersect_schemes(sb, &ha.scheme) {
                let mut h = ha.clone();
                h.scheme = sc;
                out.hosts.push(h);
            }
        }
    }
    // Hosts ∩ Hosts
    for ha in &a.hosts {
        for hb in &b.hosts {
            if let Some(h) = intersect_host_exprs(ha, hb) {
                out.hosts.push(h);
            }
        }
    }

    // Re-apply `'unsafe-inline'` invalidation if effective nonces/hashes survived.
    if !out.nonces.is_empty() || !out.hashes.is_empty() || out.allow_strict_dynamic {
        out.allow_unsafe_inline = false;
    }
    if out.allow_strict_dynamic {
        out.schemes.clear();
        out.hosts.clear();
    }

    out
}

impl NormSourceList {
    fn is_effectively_none(&self) -> bool {
        self.schemes.is_empty()
            && self.hosts.is_empty()
            && !self.allow_unsafe_inline
            && !self.allow_unsafe_eval
            && !self.allow_unsafe_hashes
            && !self.allow_unsafe_hashed_attrs
            && !self.allow_strict_dynamic
            && self.nonces.is_empty()
            && self.hashes.is_empty()
    }
}

fn norm_list_subsumed_by(eff_ret: &NormSourceList, req: &NormSourceList) -> bool {
    // An effective `'none'` returned directive is subsumed by any required directive.
    if eff_ret.is_effectively_none() {
        return true;
    }
    if eff_ret.allow_unsafe_eval && !req.allow_unsafe_eval {
        return false;
    }
    if eff_ret.allow_unsafe_hashes && !req.allow_unsafe_hashes {
        return false;
    }
    if eff_ret.allow_unsafe_hashed_attrs && !req.allow_unsafe_hashed_attrs {
        return false;
    }
    if eff_ret.allow_strict_dynamic && !req.allow_strict_dynamic {
        return false;
    }
    if eff_ret.allow_unsafe_inline && !req.allow_unsafe_inline {
        return false;
    }
    // Nonces: if effective returned allows any nonce, required must allow a nonce (any nonce subsumes).
    if !eff_ret.nonces.is_empty() && req.nonces.is_empty() {
        return false;
    }
    // Hashes: every hash allowed by effective returned must be allowed by required.
    for h in &eff_ret.hashes {
        if !req.hashes.contains(h) {
            return false;
        }
    }
    // Schemes: every scheme in effective returned must be subsumed by a scheme in required.
    for ret_sc in &eff_ret.schemes {
        let covered = req
            .schemes
            .iter()
            .any(|req_sc| scheme_subsumes(req_sc, ret_sc));
        if !covered {
            return false;
        }
    }
    // Hosts: every host in effective returned must be subsumed by a scheme or host in required.
    for ret_h in &eff_ret.hosts {
        let covered_by_scheme = req
            .schemes
            .iter()
            .any(|req_sc| scheme_subsumes(req_sc, &ret_h.scheme));
        if covered_by_scheme {
            continue;
        }
        let covered_by_host = req
            .hosts
            .iter()
            .any(|req_h| host_expr_subsumes(req_h, ret_h));
        if !covered_by_host {
            return false;
        }
    }
    true
}

#[derive(Debug, Clone, Default)]
struct SubPolicy {
    directives: HashMap<String, Vec<String>>,
    requires_tt_script: bool,
    trusted_types: Option<TrustedTypesDirective>,
}

fn parse_sub_policy(raw: &str) -> SubPolicy {
    let mut pol = SubPolicy::default();
    for seg in raw.split(';') {
        let seg = seg.trim();
        if seg.is_empty() {
            continue;
        }
        let mut parts = seg.split_ascii_whitespace();
        let Some(raw_name) = parts.next() else {
            continue;
        };
        let name = raw_name.to_ascii_lowercase();
        // Ignore removed `plugin-types` and duplicate directives.
        if name == "plugin-types" {
            continue;
        }
        if name == "require-trusted-types-for" {
            if !pol.directives.contains_key(&name) {
                for tok in parts {
                    if tok.eq_ignore_ascii_case("'script'") {
                        pol.requires_tt_script = true;
                    }
                }
                pol.directives.insert(name, Vec::new());
            }
            continue;
        }
        if name == "trusted-types" {
            if pol.trusted_types.is_none() {
                let mut tt = TrustedTypesDirective::default();
                for tok in parts {
                    if tok == "*" {
                        tt.allow_any = true;
                    } else if tok.eq_ignore_ascii_case("'allow-duplicates'") {
                        tt.allow_duplicates = true;
                    } else if tok.eq_ignore_ascii_case("'none'") {
                        // empty domain
                    } else if super::is_valid_tt_policy_name(tok) {
                        tt.allowed_names.push(tok.to_string());
                    }
                }
                pol.trusted_types = Some(tt);
            }
            continue;
        }
        if !is_known_fetch_or_nav_directive(&name) {
            continue;
        }
        if pol.directives.contains_key(&name) {
            continue;
        }
        let toks: Vec<String> = parts.map(str::to_string).collect();
        pol.directives.insert(name, toks);
    }
    pol
}

impl SubPolicy {
    fn effective_tokens(&self, dir_name: &str) -> Option<&[String]> {
        for &cand in fallback_chain(dir_name) {
            if let Some(toks) = self.directives.get(cand) {
                return Some(toks.as_slice());
            }
        }
        None
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct NormTrustedTypes {
    allow_any: bool,
    names: BTreeSet<String>,
    allow_duplicates: bool,
}

fn normalize_tt(tt: &TrustedTypesDirective) -> NormTrustedTypes {
    let names: BTreeSet<String> = if tt.allow_any {
        BTreeSet::new()
    } else {
        tt.allowed_names.iter().cloned().collect()
    };
    let is_empty_domain = !tt.allow_any && names.is_empty();
    NormTrustedTypes {
        allow_any: tt.allow_any,
        names,
        allow_duplicates: if is_empty_domain {
            false
        } else {
            tt.allow_duplicates
        },
    }
}

fn intersect_tt(a: &NormTrustedTypes, b: &NormTrustedTypes) -> NormTrustedTypes {
    let (allow_any, names) = match (a.allow_any, b.allow_any) {
        (true, true) => (true, BTreeSet::new()),
        (true, false) => (false, b.names.clone()),
        (false, true) => (false, a.names.clone()),
        (false, false) => (false, a.names.intersection(&b.names).cloned().collect()),
    };
    let is_empty_domain = !allow_any && names.is_empty();
    NormTrustedTypes {
        allow_any,
        names,
        allow_duplicates: if is_empty_domain {
            false
        } else {
            a.allow_duplicates && b.allow_duplicates
        },
    }
}

/// W3C CSP Embedded Enforcement §4: Does the response's enforced `Content-Security-Policy`
/// header list subsume the embedder's `required_csp_raw`?
pub fn policy_list_subsumes_required_csp(
    returned_csp_header: &str,
    required_csp_raw: &str,
    target_url: Option<&Url>,
) -> bool {
    let req = parse_sub_policy(required_csp_raw);
    let has_any_req_directive = req
        .directives
        .keys()
        .any(|k| is_known_fetch_or_nav_directive(k))
        || req.requires_tt_script
        || req.trusted_types.is_some();
    if !has_any_req_directive {
        return true;
    }

    let returned_policies: Vec<SubPolicy> = returned_csp_header
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(parse_sub_policy)
        .collect();
    if returned_policies.is_empty() {
        return false;
    }

    // 1. Trusted Types: `require-trusted-types-for 'script'`
    if req.requires_tt_script && !returned_policies.iter().any(|p| p.requires_tt_script) {
        return false;
    }

    // 2. Trusted Types: `trusted-types` (normalized exact equality after intersecting returned policies)
    if let Some(req_tt_raw) = &req.trusted_types {
        let req_tt = normalize_tt(req_tt_raw);
        let mut eff_tt: Option<NormTrustedTypes> = None;
        for rp in &returned_policies {
            if let Some(tt_raw) = &rp.trusted_types {
                let n = normalize_tt(tt_raw);
                eff_tt = Some(match eff_tt {
                    None => n,
                    Some(prev) => intersect_tt(&prev, &n),
                });
            }
        }
        let Some(eff) = eff_tt else {
            return false;
        };
        if eff != req_tt {
            return false;
        }
    }

    // 3. Source-list directives
    // Collect directives to verify: every fetch/nav directive present in `req`,
    // plus if `req` has `default-src`, verify `default-src` AND every fetch directive
    // explicitly specified in any returned policy (Wait: checking `default-src` directly
    // verifies that returned policies restrict `default-src`, and for any fetch directive
    // explicitly in `req` we check its effective directive in returned policies).
    let mut dirs_to_check: Vec<String> = req
        .directives
        .keys()
        .filter(|k| is_known_fetch_or_nav_directive(k))
        .cloned()
        .collect();
    let mut seen: HashSet<String> = dirs_to_check.iter().cloned().collect();
    if req.directives.contains_key("default-src") {
        // Also check any fetch directive mentioned in returned policies if `req` has `default-src`,
        // against `req`'s `default-src`, ensuring e.g. `returned: default-src 'none'; img-src *`
        // cannot loosen `img-src` beyond `required: default-src 'none'`.
        for rp in &returned_policies {
            for k in rp.directives.keys() {
                if k != "default-src"
                    && fallback_chain(k).contains(&"default-src")
                    && seen.insert(k.clone())
                {
                    dirs_to_check.push(k.clone());
                }
            }
        }
    }

    for dir_name in &dirs_to_check {
        let Some(req_toks) = req.effective_tokens(dir_name) else {
            continue;
        };
        let req_norm = normalize_raw_sources(req_toks, dir_name, target_url);
        let mut eff_ret: Option<NormSourceList> = None;
        for rp in &returned_policies {
            if let Some(ret_toks) = rp.effective_tokens(dir_name) {
                let n = normalize_raw_sources(ret_toks, dir_name, target_url);
                eff_ret = Some(match eff_ret {
                    None => n,
                    Some(prev) => intersect_norm_lists(&prev, &n),
                });
            }
        }
        let Some(eff) = eff_ret else {
            return false;
        };
        if !norm_list_subsumed_by(&eff, &req_norm) {
            return false;
        }
    }

    true
}

/// Cascade an ancestor iframe's `Sec-Required-CSP` with a child `<iframe csp="...">` attribute.
pub fn cascade_required_csp(
    parent_req: &str,
    child_attr: &str,
    target_url: Option<&Url>,
) -> Option<String> {
    let p = validate_required_csp(parent_req);
    let c = validate_required_csp(child_attr);
    match (p, c) {
        (None, None) => None,
        (Some(p), None) => Some(p),
        (None, Some(c)) => Some(c),
        (Some(p), Some(c)) => {
            if policy_list_subsumes_required_csp(&c, &p, target_url) {
                Some(c)
            } else {
                Some(p)
            }
        }
    }
}

/// Evaluate a per-iframe CSP policy set (`csp` HTTP header, `cspRo` RO header,
/// `metaPolicies` from `<meta http-equiv="Content-Security-Policy">`) against an
/// inline/external/eval/base-uri action and return JSON `{ blocked, violations }`.
pub fn check_iframe_csp_json(payload_json: &str) -> String {
    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD;

    let Ok(v) = serde_json::from_str::<serde_json::Value>(payload_json) else {
        return String::new();
    };
    let csp_hdr = v.get("csp").and_then(|x| x.as_str()).unwrap_or("");
    let csp_ro_hdr = v.get("cspRo").and_then(|x| x.as_str()).unwrap_or("");
    let meta_policies: Vec<&str> = v
        .get("metaPolicies")
        .and_then(|x| x.as_array())
        .map(|a| a.iter().filter_map(|s| s.as_str()).collect())
        .unwrap_or_default();
    let inherited_meta_policies: Vec<&str> = v
        .get("inheritedMetaPolicies")
        .and_then(|x| x.as_array())
        .map(|a| a.iter().filter_map(|s| s.as_str()).collect())
        .unwrap_or_default();
    if csp_hdr.trim().is_empty()
        && csp_ro_hdr.trim().is_empty()
        && meta_policies.is_empty()
        && inherited_meta_policies.is_empty()
    {
        return String::new();
    }

    let doc_url_s = v.get("docUrl").and_then(|x| x.as_str()).unwrap_or("");
    let own_doc_url_s = v.get("ownDocUrl").and_then(|x| x.as_str()).unwrap_or("");
    let own_is_opaque_data =
        own_doc_url_s.len() >= 5 && own_doc_url_s.as_bytes()[..5].eq_ignore_ascii_case(b"data:");

    let mut list = super::CspPolicyList::default();
    if !csp_hdr.trim().is_empty() {
        list.add_header_value(csp_hdr);
    }
    if !csp_ro_hdr.trim().is_empty() {
        list.add_report_only_header_value(csp_ro_hdr);
    }
    for mp in &inherited_meta_policies {
        if !mp.trim().is_empty() {
            list.add_meta_content(mp);
        }
    }
    let mut own_list = super::CspPolicyList::default();
    for mp in &meta_policies {
        if !mp.trim().is_empty() {
            if own_is_opaque_data {
                own_list.add_meta_content(mp);
            } else {
                list.add_meta_content(mp);
            }
        }
    }
    if list.is_empty() && own_list.is_empty() {
        return String::new();
    }

    let doc_url = Url::parse(doc_url_s).ok();
    let own_doc_url = if own_is_opaque_data {
        Url::parse(own_doc_url_s).ok()
    } else {
        None
    };
    let kind = v.get("kind").and_then(|x| x.as_str()).unwrap_or("script");
    if kind == "sandbox-check" {
        let blocks = csp_hdr.split(',').any(|pol| {
            pol.split(';').any(|dir| {
                let mut toks = dir.split_ascii_whitespace();
                toks.next()
                    .is_some_and(|n| n.eq_ignore_ascii_case("sandbox"))
                    && !toks.any(|t| t.eq_ignore_ascii_case("allow-scripts"))
            })
        });
        return if blocks {
            "1".to_string()
        } else {
            String::new()
        };
    }
    let nonce_s = v.get("nonce").and_then(|x| x.as_str()).unwrap_or("");
    let nonce = (!nonce_s.is_empty()).then_some(nonce_s);
    let integrity_s = v.get("integrity").and_then(|x| x.as_str()).unwrap_or("");
    let raw_src = v.get("rawSrc").and_then(|x| x.as_str()).unwrap_or("");
    let is_inline = v.get("isInline").and_then(|x| x.as_bool()).unwrap_or(false);
    let inline_code = v.get("inlineCode").and_then(|x| x.as_str()).unwrap_or("");
    let target_url_s = v.get("targetUrl").and_then(|x| x.as_str()).unwrap_or("");
    let source_file = v.get("sourceFile").and_then(|x| x.as_str()).unwrap_or("");
    let line_num = v.get("lineNumber").and_then(|x| x.as_u64()).unwrap_or(0) as u32;
    let col_num = v.get("columnNumber").and_then(|x| x.as_u64()).unwrap_or(0) as u32;

    let mut url_hash_str = String::new();
    let mut extra_tt_flags: Option<(bool, bool)> = None;

    let eval_one = |pl: &mut super::CspPolicyList,
                    du: Option<&Url>,
                    du_s: &str,
                    url_hash_out: &mut String,
                    tt_flags_out: &mut Option<(bool, bool)>|
     -> bool {
        if pl.is_empty() {
            return true;
        }
        let ctx = super::ViolationCtx {
            doc_url: du,
            doc_uri: du_s,
            referrer: "",
            source_file,
            line: line_num,
            col: col_num,
        };
        if kind == "tt-policy" {
            let pname = v.get("policyName").and_then(|x| x.as_str()).unwrap_or("");
            let is_dup = v
                .get("isDuplicate")
                .and_then(|x| x.as_bool())
                .unwrap_or(false);
            pl.check_tt_policy_create(ctx, pname, is_dup)
        } else if kind == "tt-sink" {
            let (enf, ro) = pl.tt_sink_flags();
            let (prev_enf, prev_ro) = tt_flags_out.unwrap_or((false, false));
            *tt_flags_out = Some((prev_enf || enf, prev_ro || ro));
            let record = v
                .get("recordViolation")
                .and_then(|x| x.as_bool())
                .unwrap_or(false);
            if record && (enf || ro) {
                let sink_name = v.get("sinkName").and_then(|x| x.as_str()).unwrap_or("");
                let sample = v.get("sample").and_then(|x| x.as_str()).unwrap_or("");
                pl.record_tt_sink_violation(ctx, sink_name, sample)
            } else {
                !enf
            }
        } else if kind == "wasm-eval" {
            pl.check_eval_and_record(ctx, true, false, "")
        } else if kind == "webrtc" {
            pl.check_webrtc_and_record(ctx)
        } else if kind == "eval" {
            let is_ts = v
                .get("isTrustedScript")
                .and_then(|x| x.as_bool())
                .unwrap_or(false);
            pl.check_eval_and_record(ctx, false, is_ts, inline_code)
        } else if is_inline {
            pl.check_inline_and_record(ctx, kind, inline_code, nonce)
        } else if let Ok(target) = Url::parse(target_url_s) {
            let (base_kind, is_redirect) = match kind.strip_suffix(":redirect") {
                Some(k) => (k, true),
                None => (kind, false),
            };
            if matches!(
                base_kind,
                "script" | "script-dynamic" | "script-elem" | "worker" | "worklet"
            ) {
                if !raw_src.is_empty() || !integrity_s.is_empty() {
                    pl.record_script_meta(
                        target.as_str().to_string(),
                        integrity_s.to_string(),
                        raw_src.to_string(),
                    );
                }
                let hash_input = if !raw_src.is_empty() {
                    raw_src
                } else {
                    target_url_s
                };
                let hash_no_frag = hash_input.split('#').next().unwrap_or(hash_input);
                if url_hash_out.is_empty()
                    && matches!(target.scheme(), "http" | "https")
                    && !hash_no_frag.is_empty()
                {
                    *url_hash_out = format!(
                        "url-sha256-{}",
                        STANDARD.encode(HashAlgo::Sha256.digest(hash_no_frag.as_bytes()))
                    );
                }
            }
            pl.check_url_and_record(ctx, base_kind, &target, nonce, is_redirect)
        } else {
            true
        }
    };

    let allowed_main = eval_one(
        &mut list,
        doc_url.as_ref(),
        doc_url_s,
        &mut url_hash_str,
        &mut extra_tt_flags,
    );
    let allowed_own = eval_one(
        &mut own_list,
        own_doc_url.as_ref(),
        own_doc_url_s,
        &mut url_hash_str,
        &mut extra_tt_flags,
    );
    let allowed = allowed_main && allowed_own;

    let mut raw_viols = list.take_violations();
    raw_viols.extend(own_list.take_violations());
    let violations: Vec<serde_json::Value> = raw_viols
        .into_iter()
        .map(|qv| {
            serde_json::json!({
                "documentURI": qv.document_uri,
                "referrer": qv.referrer,
                "blockedURI": qv.blocked_uri,
                "effectiveDirective": qv.effective_directive,
                "violatedDirective": qv.violated_directive,
                "originalPolicy": qv.original_policy,
                "disposition": qv.disposition,
                "statusCode": qv.status_code,
                "sourceFile": qv.source_file,
                "lineNumber": qv.line_number,
                "columnNumber": qv.column_number,
                "sample": qv.sample,
                "urlHash": url_hash_str,
                "reportTo": qv.report_to,
                "reportUris": qv.report_uris,
            })
        })
        .collect();

    if let Some((tt_enf, tt_ro)) = extra_tt_flags {
        return serde_json::json!({
            "blocked": !allowed,
            "ttEnforced": tt_enf,
            "ttReportOnly": tt_ro,
            "violations": violations,
        })
        .to_string();
    }
    if allowed && violations.is_empty() {
        return String::new();
    }
    serde_json::json!({
        "blocked": !allowed,
        "violations": violations,
    })
    .to_string()
}

/// Evaluate `Sec-Required-CSP` + `Allow-CSP-From` + subsumption for an iframe navigation.
/// Returns `"ALLOW"`, `"ENFORCE_REQUIRED"`, or `"BLOCK"`.
pub fn eval_embedded_enforcement_json(payload_json: &str) -> String {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(payload_json) else {
        return "ALLOW".to_string();
    };
    let req_raw = v.get("requiredCsp").and_then(|x| x.as_str()).unwrap_or("");
    let Some(req_valid) = validate_required_csp(req_raw) else {
        return "ALLOW".to_string();
    };
    let ret_csp = v.get("returnedCsp").and_then(|x| x.as_str()).unwrap_or("");
    let allow_from = v.get("allowCspFrom").and_then(|x| x.as_str()).unwrap_or("");
    let embedder = v
        .get("embedderOrigin")
        .and_then(|x| x.as_str())
        .unwrap_or("");
    let target_url = v
        .get("targetUrl")
        .and_then(|x| x.as_str())
        .and_then(|s| Url::parse(s).ok());

    if policy_list_subsumes_required_csp(ret_csp, &req_valid, target_url.as_ref()) {
        return "ALLOW".to_string();
    }
    if is_valid_allow_csp_from(allow_from, embedder) {
        return "ENFORCE_REQUIRED".to_string();
    }
    "BLOCK".to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn required_csp_validation_and_cascade() {
        assert!(validate_required_csp("script-src 'unsafe-inline'").is_some());
        assert!(validate_required_csp("completely wrong csp").is_some());
        assert!(validate_required_csp("script-src 'unsafe-inline', object-src 'none'").is_none());
        assert!(validate_required_csp("script-src 'unsafe-inline'; report-uri /r").is_none());
        assert!(validate_required_csp("script-src 'unsafe-inline'; report-to ep").is_none());
        assert!(validate_required_csp("style-src\r\nTest: 1").is_none());
        assert!(validate_required_csp("media-src%20127.0.0.1").is_none());
        assert!(
            validate_required_csp("script-src 'unsafe-inline' &#x31;&#x32;&#x37;&#x2E;").is_none()
        );
        let big = format!("style-src {}", vec!["a"; 2044].join(" "));
        assert!(validate_required_csp(&big).is_none());

        assert_eq!(
            cascade_required_csp(
                "script-src 'unsafe-inline';",
                "script-src 'unsafe-inline'; style-src 'self';",
                None
            )
            .as_deref(),
            Some("script-src 'unsafe-inline'; style-src 'self';")
        );
        assert_eq!(
            cascade_required_csp(
                "script-src 'unsafe-inline'; style-src 'self';",
                "script-src 'unsafe-inline';",
                None
            )
            .as_deref(),
            Some("script-src 'unsafe-inline'; style-src 'self';")
        );
    }

    #[test]
    fn subsumption_core_cases() {
        let orig = Url::parse("http://example.test:8000/").ok();
        assert!(!policy_list_subsumes_required_csp(
            "",
            "style-src 'none';",
            orig.as_ref()
        ));
        assert!(policy_list_subsumes_required_csp(
            "child-src https://b.com:443",
            "frame-src http://b.com:80",
            orig.as_ref()
        ));
        assert!(!policy_list_subsumes_required_csp(
            "frame-src http://a.com",
            "frame-src http://*.a.com",
            orig.as_ref()
        ));
        assert!(policy_list_subsumes_required_csp(
            "style-src http://*.example.com:*, style-src http://*.com",
            "style-src http://*.example.com",
            orig.as_ref()
        ));
        assert!(!policy_list_subsumes_required_csp(
            "style-src http://*.com:*, style-src http://*.com http://*.example.com:*",
            "style-src http://*.example.com:*",
            orig.as_ref()
        ));
        assert!(policy_list_subsumes_required_csp(
            "",
            "plugin-types application/pdf",
            orig.as_ref()
        ));
        assert!(policy_list_subsumes_required_csp(
            "style-src 'nonce-xyz'",
            "style-src 'nonce-abc'",
            orig.as_ref()
        ));
        assert!(!policy_list_subsumes_required_csp(
            "style-src 'nonce-def', style-src 'nonce-def' 'nonce-xyz'",
            "style-src 'none'",
            orig.as_ref()
        ));
        assert!(policy_list_subsumes_required_csp(
            "style-src 'nonce-def', style-src 'nonce-xyz'",
            "style-src 'none'",
            orig.as_ref()
        ));
        assert!(policy_list_subsumes_required_csp(
            "trusted-types foo bar, trusted-types foo",
            "trusted-types foo",
            orig.as_ref()
        ));
        assert!(!policy_list_subsumes_required_csp(
            "trusted-types foo",
            "trusted-types foo bar",
            orig.as_ref()
        ));
    }
}
