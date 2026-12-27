//! CSP3 `'eval-sha*'` (eval hashes overriding `'unsafe-eval'`), `'strict-dynamic-url'`
//! parser-inserted script semantics, and CSPEE network-scheme history recalculation.

use crate::webidl::core::v8_util::{
    as_obj, idx_obj, prop_bool, prop_fn, prop_obj, set_prop_i32, set_prop_str,
};
use crate::webidl::fetch::blob_form::{get_prop, set_prop, v8_str};
use crate::webidl::worker::worker_core::call_method;
use base64::Engine as _;
use v8::Local;

// ============================================================================
// Pure-Rust SHA-256 (FIPS 180-4) for zero-dep evalHash / urlHash computation
// ============================================================================

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

pub(crate) fn sha256_digest(data: &[u8]) -> [u8; 32] {
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = Vec::with_capacity(data.len() + 72);
    msg.extend_from_slice(data);
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in msg.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA256_K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }
    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

// ============================================================================
// CSP3 `'eval-sha256-*'` / `'eval-sha384-*'` / `'eval-sha512-*'` evaluation
// ============================================================================

fn has_invalid_dir_bytes(s: &str) -> bool {
    s.bytes()
        .any(|b| !b.is_ascii() || b < 0x09 || b == 0x0B || (b > 0x0D && b < 0x20) || b == 0x7F)
}

fn decode_csp_b64(raw: &str) -> Option<(Vec<u8>, String)> {
    if raw.is_empty() {
        return None;
    }
    let mut norm = String::with_capacity(raw.len() + 2);
    for ch in raw.chars() {
        match ch {
            '-' => norm.push('+'),
            '_' => norm.push('/'),
            'A'..='Z' | 'a'..='z' | '0'..='9' | '+' | '/' | '=' => norm.push(ch),
            _ => return None,
        }
    }
    while norm.len() % 4 != 0 {
        norm.push('=');
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(&norm)
        .ok()?;
    let std_b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
    Some((bytes, std_b64))
}

#[derive(Clone)]
struct EvalHashExpr {
    algo: &'static str,
    bytes: Vec<u8>,
    std_b64: String,
}

fn parse_eval_hash_token(tok: &str) -> Option<EvalHashExpr> {
    let inner = tok.strip_prefix('\'')?.strip_suffix('\'')?;
    let (algo, want_len, rest) =
        if inner.len() > 12 && inner[..12].eq_ignore_ascii_case("eval-sha256-") {
            ("sha256", 32usize, &inner[12..])
        } else if inner.len() > 12 && inner[..12].eq_ignore_ascii_case("eval-sha384-") {
            ("sha384", 48usize, &inner[12..])
        } else if inner.len() > 12 && inner[..12].eq_ignore_ascii_case("eval-sha512-") {
            ("sha512", 64usize, &inner[12..])
        } else {
            return None;
        };
    let (bytes, std_b64) = decode_csp_b64(rest)?;
    if bytes.len() != want_len {
        return None;
    }
    Some(EvalHashExpr {
        algo,
        bytes,
        std_b64,
    })
}

struct PolicyEvalInfo {
    raw_policy: String,
    restricts_eval: bool,
    eval_hashes: Vec<EvalHashExpr>,
    has_unsafe_eval: bool,
    has_trusted_types_eval: bool,
    has_report_sample: bool,
    report_uris: Vec<String>,
    report_to: String,
}

fn parse_policy_eval_info(raw_policy: &str, via_meta: bool) -> Option<PolicyEvalInfo> {
    let trimmed_pol = raw_policy.trim();
    if trimmed_pol.is_empty() {
        return None;
    }
    let mut script_src: Option<String> = None;
    let mut default_src: Option<String> = None;
    let mut report_uris: Vec<String> = Vec::new();
    let mut report_to = String::new();
    let mut seen_dirs: Vec<String> = Vec::new();

    for raw_dir in trimmed_pol.split(';') {
        let t = raw_dir.trim();
        if t.is_empty() {
            continue;
        }
        let name_end = t.find(|c: char| c.is_ascii_whitespace()).unwrap_or(t.len());
        let raw_name = &t[..name_end];
        let raw_val = t[name_end..].trim();
        if raw_name.is_empty()
            || !raw_name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            || has_invalid_dir_bytes(raw_val)
        {
            continue;
        }
        let name = raw_name.to_ascii_lowercase();
        if via_meta && matches!(name.as_str(), "frame-ancestors" | "report-uri" | "sandbox") {
            continue;
        }
        if seen_dirs.contains(&name) {
            continue;
        }
        seen_dirs.push(name.clone());
        match name.as_str() {
            "script-src" => script_src = Some(raw_val.to_string()),
            "default-src" => default_src = Some(raw_val.to_string()),
            "report-uri" => {
                report_uris = raw_val
                    .split_ascii_whitespace()
                    .map(str::to_string)
                    .collect();
            }
            "report-to" => {
                report_to = raw_val
                    .split_ascii_whitespace()
                    .next()
                    .unwrap_or("")
                    .to_string();
            }
            _ => {}
        }
    }
    if seen_dirs.is_empty() {
        return None;
    }
    let Some(eff_val) = script_src.or(default_src) else {
        return Some(PolicyEvalInfo {
            raw_policy: trimmed_pol.to_string(),
            restricts_eval: false,
            eval_hashes: Vec::new(),
            has_unsafe_eval: false,
            has_trusted_types_eval: false,
            has_report_sample: false,
            report_uris,
            report_to,
        });
    };
    let mut eval_hashes = Vec::new();
    let mut has_unsafe_eval = false;
    let mut has_trusted_types_eval = false;
    let mut has_report_sample = false;
    for tok in eff_val.split_ascii_whitespace() {
        if tok.eq_ignore_ascii_case("'unsafe-eval'") {
            has_unsafe_eval = true;
        } else if tok.eq_ignore_ascii_case("'trusted-types-eval'") {
            has_trusted_types_eval = true;
        } else if tok.eq_ignore_ascii_case("'report-sample'") {
            has_report_sample = true;
        } else if let Some(eh) = parse_eval_hash_token(tok) {
            eval_hashes.push(eh);
        }
    }
    Some(PolicyEvalInfo {
        raw_policy: trimmed_pol.to_string(),
        restricts_eval: true,
        eval_hashes,
        has_unsafe_eval,
        has_trusted_types_eval,
        has_report_sample,
        report_uris,
        report_to,
    })
}

fn eval_matches_hashes(
    scope: &mut v8::PinScope<'_, '_>,
    ops: Local<'_, v8::Object>,
    sample: &str,
    sha256_sample: &[u8; 32],
    hashes: &[EvalHashExpr],
) -> bool {
    for eh in hashes {
        if eh.algo == "sha256" {
            if eh.bytes.as_slice() == sha256_sample.as_slice() {
                return true;
            }
        } else {
            let integ = format!("{}-{}", eh.algo, eh.std_b64);
            let sv = v8_str(scope, sample);
            let bv = v8::Boolean::new(scope, false);
            let iv = v8_str(scope, &integ);
            if call_method(
                scope,
                ops,
                "op_sri_verify",
                &[sv.into(), bv.into(), iv.into()],
            )
            .is_some_and(|v| v.boolean_value(scope))
            {
                return true;
            }
        }
    }
    false
}

fn clip_40_chars(s: &str) -> String {
    s.chars().take(40).collect()
}

fn str_prop_lossy(scope: &mut v8::PinScope<'_, '_>, obj: Local<'_, v8::Object>, k: &str) -> String {
    get_prop(scope, obj, k)
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default()
}

#[allow(clippy::too_many_arguments)]
fn build_eval_violation_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    doc_uri: &str,
    referrer: &str,
    original_policy: &str,
    disposition: &str,
    status_code: i32,
    source_file: &str,
    line_num: u32,
    col_num: u32,
    sample_snippet: &str,
    eval_hash: &str,
    report_uris: &[String],
    report_to: &str,
    reporting_endpoints: &str,
    report_to_header: &str,
) -> Local<'s, v8::Object> {
    let v = v8::Object::new(scope);
    set_prop_str(scope, v, "documentURI", doc_uri);
    set_prop_str(scope, v, "referrer", referrer);
    set_prop_str(scope, v, "blockedURI", "eval");
    set_prop_str(scope, v, "violatedDirective", "script-src");
    set_prop_str(scope, v, "effectiveDirective", "script-src");
    set_prop_str(scope, v, "originalPolicy", original_policy);
    set_prop_str(scope, v, "disposition", disposition);
    set_prop_i32(scope, v, "statusCode", status_code);
    set_prop_str(scope, v, "sourceFile", source_file);
    set_prop_i32(scope, v, "lineNumber", line_num as i32);
    set_prop_i32(scope, v, "columnNumber", col_num as i32);
    set_prop_str(scope, v, "sample", sample_snippet);
    set_prop_str(scope, v, "urlHash", "");
    set_prop_str(scope, v, "evalHash", eval_hash);
    let uris = v8::Array::new(scope, report_uris.len() as i32);
    for (i, u) in report_uris.iter().enumerate() {
        let uv = v8_str(scope, u);
        uris.set_index(scope, i as u32, uv.into());
    }
    set_prop(scope, v, "reportUris", uris.into());
    set_prop_str(scope, v, "reportTo", report_to);
    set_prop_str(scope, v, "reportingEndpoints", reporting_endpoints);
    set_prop_str(scope, v, "reportToHeader", report_to_header);
    v
}

/// Fast check whether any active document CSP (enforced or report-only) carries
/// an `'eval-sha*'` expression so `evaluate_codegen_from_strings` still invokes
/// `check_eval_csp` even when `'unsafe-eval'` is also present.
pub(crate) fn doc_has_eval_hash_csp(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> bool {
    let Some(ops) = prop_obj(scope, global, "_OPS") else {
        return false;
    };
    let Some(ser) = prop_fn(scope, ops, "op_csp_get_serialized")
        .and_then(|f| f.call(scope, ops.into(), &[]))
        .and_then(as_obj)
    else {
        return false;
    };
    let csp_hdr = str_prop_lossy(scope, ser, "csp");
    let csp_ro_hdr = str_prop_lossy(scope, ser, "cspRo");
    csp_hdr.to_ascii_lowercase().contains("eval-sha")
        || csp_ro_hdr.to_ascii_lowercase().contains("eval-sha")
}

/// Evaluate `eval()` / `Function()` against CSP3 `'eval-sha*'` expressions when
/// any active document policy contains an eval-hash token. Returns `None` when
/// no policy contains eval-hashes (letting `op_csp_eval_check` handle it).
pub(crate) fn maybe_check_eval_with_hashes(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ops: Local<'_, v8::Object>,
    is_wasm: bool,
    is_trusted_script: bool,
    sample: &str,
) -> Option<bool> {
    if is_wasm {
        return None;
    }
    let ser = prop_fn(scope, ops, "op_csp_get_serialized")
        .and_then(|f| f.call(scope, ops.into(), &[]))
        .and_then(as_obj)?;
    let csp_hdr = str_prop_lossy(scope, ser, "csp");
    let csp_ro_hdr = str_prop_lossy(scope, ser, "cspRo");
    if !csp_hdr.to_ascii_lowercase().contains("eval-sha")
        && !csp_ro_hdr.to_ascii_lowercase().contains("eval-sha")
    {
        return None;
    }
    let enforced: Vec<PolicyEvalInfo> = csp_hdr
        .split(',')
        .filter_map(|p| parse_policy_eval_info(p, false))
        .collect();
    let report_only: Vec<PolicyEvalInfo> = csp_ro_hdr
        .split(',')
        .filter_map(|p| parse_policy_eval_info(p, false))
        .collect();
    let any_eval_hash = enforced
        .iter()
        .chain(report_only.iter())
        .any(|p| !p.eval_hashes.is_empty());
    if !any_eval_hash {
        return None;
    }

    let ep_hdr = str_prop_lossy(scope, ser, "ep");
    let rt_hdr = str_prop_lossy(scope, ser, "rt");
    let raw_href = prop_obj(scope, global, "location")
        .map(|l| str_prop_lossy(scope, l, "href"))
        .unwrap_or_default();
    let doc_uri = raw_href.split('#').next().unwrap_or(&raw_href).to_string();
    let referrer = prop_obj(scope, global, "document")
        .map(|d| str_prop_lossy(scope, d, "referrer"))
        .unwrap_or_default();
    let status_code = if doc_uri.starts_with("http://") || doc_uri.starts_with("https://") {
        200
    } else {
        0
    };
    let (src_file, line_no, col_no) =
        super::csp_report::capture_lazy_callsite_pub(scope).unwrap_or_default();
    let digest = sha256_digest(sample.as_bytes());
    let eval_hash = if sample.is_empty() {
        String::new()
    } else {
        format!(
            "eval-sha256-{}",
            base64::engine::general_purpose::STANDARD.encode(digest)
        )
    };

    let mut blocked = false;
    for (policies, disp, is_enforced) in [
        (&enforced, "enforce", true),
        (&report_only, "report", false),
    ] {
        for pol in policies {
            if !pol.restricts_eval {
                continue;
            }
            let allowed = if !pol.eval_hashes.is_empty() {
                (is_trusted_script && pol.has_trusted_types_eval)
                    || eval_matches_hashes(scope, ops, sample, &digest, &pol.eval_hashes)
            } else {
                pol.has_unsafe_eval || (is_trusted_script && pol.has_trusted_types_eval)
            };
            if !allowed {
                let snippet = if pol.has_report_sample {
                    clip_40_chars(sample)
                } else {
                    String::new()
                };
                let v = build_eval_violation_obj(
                    scope,
                    &doc_uri,
                    &referrer,
                    &pol.raw_policy,
                    disp,
                    status_code,
                    &src_file,
                    line_no,
                    col_no,
                    &snippet,
                    &eval_hash,
                    &pol.report_uris,
                    &pol.report_to,
                    &ep_hdr,
                    &rt_hdr,
                );
                super::csp_report::emit_single_csp_violation(scope, global, v, None);
                if is_enforced {
                    blocked = true;
                }
            }
        }
    }
    Some(!blocked)
}

/// Evaluate iframe `kind == "eval"` when the iframe policy container carries `'eval-sha*'`.
// Passes the iframe policy container slices and V8 payload directly from `eval_iframe_csp_action` without allocating a wrapper struct.
#[allow(clippy::too_many_arguments)]
pub(crate) fn maybe_eval_iframe_eval_hashes<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ops: Local<'_, v8::Object>,
    csp: &str,
    csp_ro: &str,
    meta_policies: &[String],
    inh_meta_policies: &[String],
    doc_url: &str,
    payload: Local<'_, v8::Object>,
) -> Option<(bool, Local<'s, v8::Array>)> {
    if prop_bool(scope, payload, "isWasm") {
        return None;
    }
    let has_hint = csp.to_ascii_lowercase().contains("eval-sha")
        || csp_ro.to_ascii_lowercase().contains("eval-sha")
        || meta_policies
            .iter()
            .chain(inh_meta_policies.iter())
            .any(|m| m.to_ascii_lowercase().contains("eval-sha"));
    if !has_hint {
        return None;
    }
    let mut enforced: Vec<PolicyEvalInfo> = csp
        .split(',')
        .filter_map(|p| parse_policy_eval_info(p, false))
        .collect();
    for m in inh_meta_policies.iter().chain(meta_policies.iter()) {
        for part in m.split(',') {
            if let Some(p) = parse_policy_eval_info(part, true) {
                enforced.push(p);
            }
        }
    }
    let report_only: Vec<PolicyEvalInfo> = csp_ro
        .split(',')
        .filter_map(|p| parse_policy_eval_info(p, false))
        .collect();
    if !enforced
        .iter()
        .chain(report_only.iter())
        .any(|p| !p.eval_hashes.is_empty())
    {
        return None;
    }
    let sample = str_prop_lossy(scope, payload, "inlineCode");
    let is_ts = prop_bool(scope, payload, "isTrustedScript");
    let src_file = str_prop_lossy(scope, payload, "sourceFile");
    let line_no = get_prop(scope, payload, "lineNumber")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let col_no = get_prop(scope, payload, "columnNumber")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let doc_uri = doc_url.split('#').next().unwrap_or(doc_url);
    let status_code = if doc_uri.starts_with("http://") || doc_uri.starts_with("https://") {
        200
    } else {
        0
    };
    let digest = sha256_digest(sample.as_bytes());
    let eval_hash = if sample.is_empty() {
        String::new()
    } else {
        format!(
            "eval-sha256-{}",
            base64::engine::general_purpose::STANDARD.encode(digest)
        )
    };
    let viols = v8::Array::new(scope, 0);
    let mut blocked = false;
    for (policies, disp, is_enforced) in [
        (&enforced, "enforce", true),
        (&report_only, "report", false),
    ] {
        for pol in policies {
            if !pol.restricts_eval {
                continue;
            }
            let allowed = if !pol.eval_hashes.is_empty() {
                (is_ts && pol.has_trusted_types_eval)
                    || eval_matches_hashes(scope, ops, &sample, &digest, &pol.eval_hashes)
            } else {
                pol.has_unsafe_eval || (is_ts && pol.has_trusted_types_eval)
            };
            if !allowed {
                let snippet = if pol.has_report_sample {
                    clip_40_chars(&sample)
                } else {
                    String::new()
                };
                let v = build_eval_violation_obj(
                    scope,
                    doc_uri,
                    "",
                    &pol.raw_policy,
                    disp,
                    status_code,
                    &src_file,
                    line_no,
                    col_no,
                    &snippet,
                    &eval_hash,
                    &pol.report_uris,
                    &pol.report_to,
                    "",
                    "",
                );
                let idx = viols.length();
                viols.set_index(scope, idx, v.into());
                if is_enforced {
                    blocked = true;
                }
            }
        }
    }
    Some((blocked, viols))
}

// ============================================================================
// CSP3 `'strict-dynamic-url'` parser-inserted external script filter
// ============================================================================

/// Strip `'strict-dynamic-url'` tokens from script directives for parser-inserted
/// external script checks: per W3C `'strict-dynamic-url'`, unlike `'strict-dynamic'`,
/// `'strict-dynamic-url'` does NOT cause `'self'`, host-source, or scheme-source
/// expressions to be ignored for parser-inserted scripts (while still ignoring
/// `'unsafe-inline'` on inline scripts and allowing dynamic `createElement` scripts).
pub(crate) fn strip_strict_dynamic_url_from_policy_list(
    raw: &str,
    rewritten_originals: &mut Vec<(String, String)>,
) -> (String, bool) {
    if !raw.to_ascii_lowercase().contains("'strict-dynamic-url'") {
        return (raw.to_string(), false);
    }
    let mut changed = false;
    let mut out_policies = Vec::new();
    for pol in raw.split(',') {
        let pol_trim = pol.trim();
        let mut pol_changed = false;
        let mut out_dirs = Vec::new();
        for dir in pol_trim.split(';') {
            let dt = dir.trim();
            if dt.is_empty() {
                continue;
            }
            let name_end = dt
                .find(|c: char| c.is_ascii_whitespace())
                .unwrap_or(dt.len());
            let dname = &dt[..name_end];
            let dval = dt[name_end..].trim();
            if dname.eq_ignore_ascii_case("script-src")
                || dname.eq_ignore_ascii_case("script-src-elem")
                || dname.eq_ignore_ascii_case("default-src")
            {
                let mut kept: Vec<&str> = Vec::new();
                let mut removed = false;
                for tok in dval.split_ascii_whitespace() {
                    if tok.eq_ignore_ascii_case("'strict-dynamic-url'") {
                        removed = true;
                    } else {
                        kept.push(tok);
                    }
                }
                if removed {
                    pol_changed = true;
                    changed = true;
                    if kept.is_empty() {
                        out_dirs.push(format!("{dname} 'none'"));
                    } else {
                        out_dirs.push(format!("{dname} {}", kept.join(" ")));
                    }
                    continue;
                }
            }
            out_dirs.push(dt.to_string());
        }
        let rebuilt = out_dirs.join("; ");
        if pol_changed {
            rewritten_originals.push((rebuilt.clone(), pol_trim.to_string()));
        }
        out_policies.push(rebuilt);
    }
    (out_policies.join(", "), changed)
}

pub(crate) fn restore_stripped_original_policies(
    scope: &mut v8::PinScope<'_, '_>,
    violations: Local<'_, v8::Array>,
    rewritten_originals: &[(String, String)],
) {
    if rewritten_originals.is_empty() {
        return;
    }
    for i in 0..violations.length() {
        if let Some(v) = idx_obj(scope, violations, i) {
            let cur = str_prop_lossy(scope, v, "originalPolicy");
            if let Some((_, orig)) = rewritten_originals.iter().find(|(r, _)| r == &cur) {
                set_prop_str(scope, v, "originalPolicy", orig);
            }
        }
    }
}

/// Strip `'strict-dynamic-url'` across a JS array of meta policy strings.
pub(crate) fn strip_strict_dynamic_url_arr<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    arr_opt: Option<Local<'s, v8::Array>>,
    rewritten_originals: &mut Vec<(String, String)>,
) -> Option<Local<'s, v8::Array>> {
    let arr = arr_opt?;
    let n = arr.length();
    let out = v8::Array::new(scope, n as i32);
    for i in 0..n {
        if let Some(s) = arr
            .get_index(scope, i)
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
        {
            let (stripped, _) = strip_strict_dynamic_url_from_policy_list(&s, rewritten_originals);
            let sv = v8_str(scope, &stripped);
            out.set_index(scope, i, sv.into());
        }
    }
    Some(out)
}

// ============================================================================
// CSPEE network-scheme history navigation recalculation
// ============================================================================

/// Per W3C CSP Embedded Enforcement §3.2, history navigation of a network-scheme
/// iframe recalculates the embedded enforcement against the iframe element's
/// *current* `csp` attribute rather than keeping the prior navigation's attribute.
pub(crate) fn refresh_network_iframe_cspee_on_history(
    tc: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ops: Local<'_, v8::Object>,
    iframe_resp_headers: Local<'_, v8::Map>,
    el: Local<'_, v8::Object>,
    doc_url: &str,
    restored: Local<'_, v8::Object>,
) {
    let cur_req = super::csp_report::elem_attr_csp_trimmed(tc, el);
    let cur_v = v8_str(tc, &cur_req);
    set_prop(tc, el, "__diting_activeRequiredCsp", cur_v.into());
    if doc_url.is_empty() {
        return;
    }
    let dk = v8_str(tc, doc_url);
    let rec = iframe_resp_headers
        .get(tc, dk.into())
        .and_then(as_obj)
        .unwrap_or(restored);
    let raw_resp_csp = if get_prop(tc, rec, "rawRespCsp").is_some_and(|v| v.is_string()) {
        str_prop_lossy(tc, rec, "rawRespCsp")
    } else if get_prop(tc, restored, "rawRespCsp").is_some_and(|v| v.is_string()) {
        str_prop_lossy(tc, restored, "rawRespCsp")
    } else {
        String::new()
    };
    set_prop_str(tc, rec, "rawRespCsp", &raw_resp_csp);
    set_prop_str(tc, rec, "requiredCsp", &cur_req);
    if cur_req.is_empty() {
        set_prop_str(tc, rec, "csp", &raw_resp_csp);
        let _ = iframe_resp_headers.set(tc, dk.into(), rec.into());
        return;
    }
    let allow_csp_from = str_prop_lossy(tc, rec, "allowCspFrom");
    let embedder_origin = prop_obj(tc, global, "location")
        .map(|l| str_prop_lossy(tc, l, "origin"))
        .unwrap_or_default();
    let pobj = v8::Object::new(tc);
    set_prop_str(tc, pobj, "requiredCsp", &cur_req);
    set_prop_str(tc, pobj, "returnedCsp", &raw_resp_csp);
    set_prop_str(tc, pobj, "allowCspFrom", &allow_csp_from);
    set_prop_str(tc, pobj, "embedderOrigin", &embedder_origin);
    set_prop_str(tc, pobj, "targetUrl", doc_url);
    let mut eff_csp = raw_resp_csp.clone();
    if let Some(pj) = v8::json::stringify(tc, pobj.into())
        && let Some(op_fn) = prop_fn(tc, ops, "op_csp_check_policy")
    {
        let tag = v8_str(tc, "__csp_embedded_check__");
        if let Some(res) = op_fn
            .call(tc, ops.into(), &[pj.into(), tag.into()])
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(tc))
            && res == "ENFORCE_REQUIRED"
        {
            eff_csp = if raw_resp_csp.is_empty() {
                cur_req
            } else {
                format!("{raw_resp_csp}, {cur_req}")
            };
        }
    }
    set_prop_str(tc, rec, "csp", &eff_csp);
    let _ = iframe_resp_headers.set(tc, dk.into(), rec.into());
}

/// Read a string array property from a V8 object.
pub(crate) fn read_str_vec(
    scope: &mut v8::PinScope<'_, '_>,
    arr_opt: Option<Local<'_, v8::Array>>,
) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(arr) = arr_opt {
        for i in 0..arr.length() {
            if let Some(s) = arr
                .get_index(scope, i)
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .filter(|s| !s.trim().is_empty())
            {
                out.push(s);
            }
        }
    }
    out
}
