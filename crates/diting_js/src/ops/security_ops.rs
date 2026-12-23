//! Sync ops exposing `crate::security` (CSP, SRI, CORP, `X-Frame-Options`,
//! violation reporting, eval/WASM gates, and Trusted Types CSP checks) to
//! native WebIDL shims (`fetch`, `XMLHttpRequest`, `WebSocket`, `EventSource`,
//! `sendBeacon`, dynamic `<script>`, `<link>`, `<style>`, `<iframe>`, `<meta>`,
//! `eval`/`Function`/`WebAssembly`, and `trustedTypes`).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use diting_ops::diting_op;
use diting_runtime::op_glue::{to_string, v8_val_to_string_map};
use diting_runtime::op_reg::OpDecl;
use diting_runtime::state::OpState;
use url::Url;

use super::cors::{combined_cors_header_value, cors_response_allows};
use super::fetch_client::select_request_client;
use super::fetch_gate::validate_fetch_url;
use super::fetch_ops::{FetchCredentials, FETCH_REDIRECT_LIMIT};
use super::referrer::fetch_referer;
use super::security_types::{
    CspDocRoReply, CspFetchReply, CspPolicyReply, CspPolicyViolationItem, CspSerializedObj,
    CspViolationObj, DocRoTargetInput, PolicyCheckInput, ReportHashPost, ServerTimingEntry,
};
use super::SharedState;
use crate::security::frame_report::{
    build_frame_ancestors_report_posts, resolve_report_to_endpoint,
};
use crate::security::{
    check_x_frame_options, has_valid_sri_metadata, sri_extra, verify_subresource_integrity,
    CspPolicyList, CspViolation, ViolationCtx,
};

const MAX_CSP_META_BYTES: usize = 64 * 1024;

thread_local! {
    /// Fallback depth counter suppressing `connect-src` checks when no `JsState`
    /// is bound or inside a Rust-scoped [`SkipConnectCspGuard`].
    static SKIP_CONNECT_CSP_DEPTH: Cell<u32> = const { Cell::new(0) };
}

/// Panic-safe RAII guard for [`SKIP_CONNECT_CSP_DEPTH`] in unit tests so an
/// unwind can never leave `connect-src` CSP bypassed on a shared thread.
#[cfg(test)]
pub(crate) struct SkipConnectCspGuard;

#[cfg(test)]
impl SkipConnectCspGuard {
    pub(crate) fn enter() -> Self {
        SKIP_CONNECT_CSP_DEPTH.with(|c| c.set(c.get().saturating_add(1)));
        Self
    }
}

#[cfg(test)]
impl Drop for SkipConnectCspGuard {
    fn drop(&mut self) {
        SKIP_CONNECT_CSP_DEPTH.with(|c| c.set(c.get().saturating_sub(1)));
    }
}

fn doc_info(gs: &super::JsState) -> (String, String, Option<Url>) {
    let u = gs.document.url();
    let p = Url::parse(&u).ok();
    (u, gs.document.referrer(), p)
}

fn vctx<'a>(
    doc_url: Option<&'a Url>,
    doc_uri: &'a str,
    referrer: &'a str,
    loc: (&'a str, u32, u32),
) -> ViolationCtx<'a> {
    ViolationCtx {
        doc_url,
        doc_uri,
        referrer,
        source_file: loc.0,
        line: loc.1,
        col: loc.2,
    }
}

/// Optional leading `\0file\0line\0col\0rest` callsite framing used by V8
/// callbacks and Trusted Types wrappers to pass JS stack locations without
/// widening op signatures.
fn split_callsite_prefix(raw: &str) -> (&str, u32, u32, &str) {
    if let Some(after) = raw.strip_prefix('\0') {
        let mut parts = after.splitn(4, '\0');
        let file = parts.next().unwrap_or("");
        let line = parts
            .next()
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(0);
        let col = parts
            .next()
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(0);
        let rest = parts.next().unwrap_or("");
        return (file, line, col, rest);
    }
    ("", 0, 0, raw)
}

#[diting_op]
pub(super) fn op_csp_add_meta(state: &OpState, #[string] content: String) {
    if content.trim().is_empty() || content.len() > MAX_CSP_META_BYTES {
        return;
    }
    let shared = state.borrow::<SharedState>().clone();
    let gs = shared.borrow();
    gs.csp.borrow_mut().add_meta_content(&content);
}

#[diting_op]
pub(super) fn op_csp_add_header(
    state: &OpState,
    #[string] csp_header: String,
    #[string] csp_ro_header: String,
    #[string] reporting_endpoints: String,
    #[string] report_to: String,
) {
    let shared = state.borrow::<SharedState>().clone();
    let gs = shared.borrow();
    let mut csp = gs.csp.borrow_mut();
    if !csp_header.trim().is_empty() && csp_header.len() <= MAX_CSP_META_BYTES {
        csp.add_header_value(&csp_header);
    }
    if !csp_ro_header.trim().is_empty() && csp_ro_header.len() <= MAX_CSP_META_BYTES {
        csp.add_report_only_header_value(&csp_ro_header);
    }
    if !reporting_endpoints.is_empty() || !report_to.is_empty() {
        csp.set_reporting_headers(reporting_endpoints, report_to);
    }
}

#[diting_op]
#[object]
pub(super) fn op_csp_get_serialized(state: &OpState) -> Option<CspSerializedObj> {
    let shared = state.borrow::<SharedState>().clone();
    let gs = shared.borrow();
    let csp = gs.csp.borrow();
    if csp.is_empty() {
        return None;
    }
    let (ep, rt) = csp.reporting_headers();
    Some(CspSerializedObj {
        csp: csp.serialized_enforced(),
        csp_ro: csp.serialized_report_only(),
        ep: ep.to_string(),
        rt: rt.to_string(),
    })
}

#[diting_op]
pub(super) fn op_csp_allows_url(
    state: &OpState,
    #[string] kind: String,
    #[string] url: String,
    #[string] nonce: String,
) -> bool {
    let shared = state.borrow::<SharedState>().clone();
    let gs = shared.borrow();
    if kind == "connect"
        && (gs.skip_connect_csp_depth.get() > 0 || SKIP_CONNECT_CSP_DEPTH.with(|c| c.get() > 0))
    {
        return true;
    }
    if gs.csp.borrow().is_empty() {
        return true;
    }
    let (du, rf, doc_url) = doc_info(&gs);
    let target = match Url::parse(&url) {
        Ok(u) => u,
        Err(_) => match doc_url.as_ref().and_then(|d| d.join(&url).ok()) {
            Some(u) => u,
            None => return false,
        },
    };
    let (base_kind, is_redirect) = match kind.strip_suffix(":redirect") {
        Some(k) => (k, true),
        None => (kind.as_str(), false),
    };
    let nonce_opt = (!nonce.is_empty()).then_some(nonce.as_str());
    let ctx = vctx(doc_url.as_ref(), &du, &rf, ("", 0, 0));
    let mut csp = gs.csp.borrow_mut();
    csp.check_url_and_record(ctx, base_kind, &target, nonce_opt, is_redirect)
}

#[diting_op]
pub(super) fn op_csp_allows_inline(
    state: &OpState,
    #[string] kind: String,
    #[string] nonce: String,
    #[string] source: String,
) -> bool {
    let shared = state.borrow::<SharedState>().clone();
    let gs = shared.borrow();
    if gs.csp.borrow().is_empty() {
        return true;
    }
    let (du, rf, doc_url) = doc_info(&gs);
    let (sf, ln, co, actual_source) = split_callsite_prefix(&source);
    let nonce_opt = (!nonce.is_empty()).then_some(nonce.as_str());
    let ctx = vctx(doc_url.as_ref(), &du, &rf, (sf, ln, co));
    let mut csp = gs.csp.borrow_mut();
    csp.check_inline_and_record(ctx, &kind, actual_source, nonce_opt)
}

#[diting_op]
pub(super) fn op_csp_check_element(
    state: &OpState,
    #[string] kind: String,
    #[string] url: String,
    #[string] nonce_or_sample: String,
) -> bool {
    let shared = state.borrow::<SharedState>().clone();
    let gs = shared.borrow();
    if gs.csp.borrow().is_empty() {
        return true;
    }
    let (du, rf, doc_url) = doc_info(&gs);
    let (sf, ln, co, actual_val) = split_callsite_prefix(&nonce_or_sample);
    let ctx = vctx(doc_url.as_ref(), &du, &rf, (sf, ln, co));
    let mut csp = gs.csp.borrow_mut();
    if kind == "object-no-url" {
        return csp.check_object_no_url_and_record(ctx);
    }
    if matches!(
        kind.as_str(),
        "script-attr" | "style-attr" | "inline-script" | "inline-style" | "navigation"
    ) {
        let inline_kind = match kind.as_str() {
            "inline-script" => "script",
            "inline-style" => "style",
            other => other,
        };
        let nonce_opt = (!url.is_empty()).then_some(url.as_str());
        return csp.check_inline_and_record(ctx, inline_kind, actual_val, nonce_opt);
    }
    let target = match Url::parse(&url) {
        Ok(u) => u,
        Err(_) => match doc_url.as_ref().and_then(|du| du.join(&url).ok()) {
            Some(u) => u,
            None => return true,
        },
    };
    if kind == "prefetch" {
        return csp.check_prefetch_and_record(ctx, &target);
    }
    let (base_kind, is_redirect) = match kind.strip_suffix(":redirect") {
        Some(k) => (k, true),
        None => (kind.as_str(), false),
    };
    if is_redirect {
        if let Some(rest) = actual_val.strip_prefix("__orig_url__") {
            let (orig_s, nonce_s) = match rest.split_once('\0') {
                Some((o, n)) => (o, n),
                None => (rest, ""),
            };
            let orig_url = Url::parse(orig_s).ok();
            let nonce_opt = (!nonce_s.is_empty()).then_some(nonce_s);
            return csp.check_url_redirect_with_orig(
                ctx,
                base_kind,
                &target,
                orig_url.as_ref(),
                nonce_opt,
            );
        }
    }
    let nonce_opt = (!actual_val.is_empty()).then_some(actual_val);
    csp.check_url_and_record(ctx, base_kind, &target, nonce_opt, is_redirect)
}

#[diting_op]
#[object]
pub(super) fn op_csp_take_violations(state: &OpState) -> Vec<CspViolationObj> {
    let shared = state.borrow::<SharedState>().clone();
    let gs = shared.borrow();
    let out = gs
        .csp
        .borrow_mut()
        .take_violations()
        .into_iter()
        .map(CspViolationObj)
        .collect();
    out
}

/// Bitmask: bit 0 = needs eval gate, bit 1 = require-trusted-types-for 'script'
/// enforced, bit 2 = require-trusted-types-for 'script' report-only.
#[diting_op]
pub(super) fn op_csp_eval_gate_state(state: &OpState) -> i32 {
    let shared = state.borrow::<SharedState>().clone();
    let gs = shared.borrow();
    let csp = gs.csp.borrow();
    if csp.is_empty() {
        return 0;
    }
    let (tt_enf, tt_ro) = csp.tt_sink_flags();
    let mut bits = 0;
    if csp.needs_eval_gate() {
        bits |= 1;
    }
    if tt_enf {
        bits |= 2;
    }
    if tt_ro {
        bits |= 4;
    }
    bits
}

#[diting_op]
pub(super) fn op_csp_eval_check(
    state: &OpState,
    is_wasm: bool,
    is_trusted_script: bool,
    #[string] sample: String,
) -> bool {
    let shared = state.borrow::<SharedState>().clone();
    let gs = shared.borrow();
    if gs.csp.borrow().is_empty() {
        return true;
    }
    let (du, rf, doc_url) = doc_info(&gs);
    let (sf, ln, co, actual_sample) = split_callsite_prefix(&sample);
    let ctx = vctx(doc_url.as_ref(), &du, &rf, (sf, ln, co));
    let mut csp = gs.csp.borrow_mut();
    csp.check_eval_and_record(ctx, is_wasm, is_trusted_script, actual_sample)
}

#[diting_op]
pub(super) fn op_csp_tt_sink_required(state: &OpState) -> i32 {
    let shared = state.borrow::<SharedState>().clone();
    let gs = shared.borrow();
    let (enf, ro) = gs.csp.borrow().tt_sink_flags();
    (if enf { 1 } else { 0 }) | (if ro { 2 } else { 0 })
}

#[diting_op]
pub(super) fn op_csp_tt_sink_violation(
    state: &OpState,
    #[string] sink_name: String,
    #[string] value_sample: String,
    #[string] source_file: String,
    line: u32,
    col: u32,
) -> bool {
    let shared = state.borrow::<SharedState>().clone();
    let gs = shared.borrow();
    let (du, rf, doc_url) = doc_info(&gs);
    let ctx = vctx(doc_url.as_ref(), &du, &rf, (&source_file, line, col));
    let mut csp = gs.csp.borrow_mut();
    csp.record_tt_sink_violation(ctx, &sink_name, &value_sample)
}

#[diting_op]
pub(super) fn op_csp_tt_policy_check(
    state: &OpState,
    #[string] policy_name: String,
    is_dup: bool,
) -> bool {
    if policy_name.starts_with("\x01SW_SKIP\x01") {
        return true;
    }
    let shared = state.borrow::<SharedState>().clone();
    let gs = shared.borrow();
    if gs.csp.borrow().is_empty() {
        return true;
    }
    let (du, rf, doc_url) = doc_info(&gs);
    let (sf, ln, co, actual_name) = split_callsite_prefix(&policy_name);
    let ctx = vctx(doc_url.as_ref(), &du, &rf, (sf, ln, co));
    let mut csp = gs.csp.borrow_mut();
    csp.check_tt_policy_create(ctx, actual_name, is_dup)
}

fn decode_b64_fast(s: &str) -> Result<Vec<u8>, base64::DecodeError> {
    if s.bytes().any(|b| b.is_ascii_whitespace()) {
        let cleaned: String = s.chars().filter(|c| !c.is_ascii_whitespace()).collect();
        BASE64.decode(cleaned)
    } else {
        BASE64.decode(s)
    }
}

fn decode_opt_body_bytes(body_base64: &str, body: &str) -> Vec<u8> {
    if !body_base64.is_empty() {
        decode_b64_fast(body_base64).unwrap_or_default()
    } else {
        body.as_bytes().to_vec()
    }
}

#[diting_op]
#[object]
pub(super) fn op_csp_check_policy(
    state: &OpState,
    #[from_v8] policy_input: PolicyCheckInput,
    #[string] base_url: String,
    #[string] kind: String,
    #[string] target_url: String,
) -> CspPolicyReply {
    if kind == "__skip_connect_push__" || kind == "__skip_connect_pop__" {
        let push = kind == "__skip_connect_push__";
        if let Some(sh) = state.try_borrow::<SharedState>() {
            sh.borrow().adjust_skip_connect_csp(push);
        } else {
            SKIP_CONNECT_CSP_DEPTH.with(|c| {
                let v = c.get();
                c.set(if push {
                    v.saturating_add(1)
                } else {
                    v.saturating_sub(1)
                });
            });
        }
        return CspPolicyReply::Empty;
    }
    if kind == "__sri_accept_signature__" {
        let s = match &policy_input {
            PolicyCheckInput::Str(s) => s.as_str(),
            PolicyCheckInput::Obj(_) => "",
        };
        return CspPolicyReply::Str(sri_extra::build_accept_signature_header(s));
    }
    if kind == "__sri_has_valid_metadata__" {
        let s = match &policy_input {
            PolicyCheckInput::Str(s) => s.as_str(),
            PolicyCheckInput::Obj(_) => "",
        };
        return if has_valid_sri_metadata(s) {
            CspPolicyReply::Str("1".to_string())
        } else {
            CspPolicyReply::Empty
        };
    }
    if kind == "__sri_check_response__" {
        let PolicyCheckInput::Obj(v) = policy_input else {
            return CspPolicyReply::Empty;
        };
        let body_bytes = decode_opt_body_bytes(&v.body_base64, &v.body);
        return match sri_extra::verify_http_message_signatures(
            &v.headers,
            &body_bytes,
            v.status,
            &v.url,
            &v.integrity,
            v.is_cors_or_same_origin,
        ) {
            Ok(()) => CspPolicyReply::Empty,
            Err(e) => CspPolicyReply::Str(e),
        };
    }
    if kind == "__csp_validate_required__" {
        let out = match policy_input {
            PolicyCheckInput::Str(raw) => {
                crate::security::subsumption::validate_required_csp(&raw).unwrap_or_default()
            }
            PolicyCheckInput::Obj(v) => {
                let target_url = Url::parse(&v.target_url).ok();
                crate::security::subsumption::cascade_required_csp(
                    &v.parent_req,
                    &v.child_attr,
                    target_url.as_ref(),
                )
                .unwrap_or_default()
            }
        };
        return if out.is_empty() {
            CspPolicyReply::Empty
        } else {
            CspPolicyReply::Str(out)
        };
    }
    if kind == "__csp_embedded_check__" {
        let PolicyCheckInput::Str(raw) = policy_input else {
            return CspPolicyReply::Str("ALLOW".to_string());
        };
        return CspPolicyReply::Str(
            crate::security::subsumption::eval_embedded_enforcement_json(&raw),
        );
    }
    if kind == "__csp_check_iframe__" {
        let PolicyCheckInput::Str(raw) = policy_input else {
            return CspPolicyReply::Empty;
        };
        return CspPolicyReply::Str(crate::security::subsumption::check_iframe_csp_json(&raw));
    }
    if kind == "__integrity_policy_check__" {
        let PolicyCheckInput::Obj(v) = policy_input else {
            return CspPolicyReply::Empty;
        };
        let has_valid = has_valid_sri_metadata(&v.integrity);
        let (blocked, enf_eps, ro_eps, enf_v, ro_v) = sri_extra::evaluate_integrity_policies(
            &v.enforce,
            &v.report_only,
            &v.dest,
            &v.url,
            v.has_cors,
            has_valid,
        );
        if !blocked && !enf_v && !ro_v {
            return CspPolicyReply::Empty;
        }
        return CspPolicyReply::IntegrityPolicy {
            blocked,
            enf_violated: enf_v,
            ro_violated: ro_v,
            enf_endpoints: enf_eps,
            ro_endpoints: ro_eps,
        };
    }
    let PolicyCheckInput::Str(policy_header) = policy_input else {
        return CspPolicyReply::Empty;
    };
    if policy_header.trim().is_empty() {
        return CspPolicyReply::Empty;
    }
    let mut csp = CspPolicyList::default();
    csp.add_header_value(&policy_header);
    if kind == "__policy_flags__" {
        let mut flags = 0i32;
        if csp.needs_eval_gate() {
            flags |= 1;
        }
        if csp.tt_sink_flags().0 {
            flags |= 2;
        }
        return CspPolicyReply::Str(flags.to_string());
    }
    if matches!(
        kind.as_str(),
        "__check_eval__" | "__check_wasm__" | "__check_tt_sink__" | "__check_tt_policy__"
    ) {
        let (source_file, line, col, actual_base) = split_callsite_prefix(&base_url);
        let doc_url = Url::parse(actual_base).ok();
        let ctx = ViolationCtx {
            doc_url: doc_url.as_ref(),
            doc_uri: actual_base,
            referrer: "",
            source_file,
            line,
            col,
        };
        match kind.as_str() {
            "__check_eval__" => {
                let (flag_s, sample) = target_url.split_once('\0').unwrap_or(("0", &target_url));
                let _ = csp.check_eval_and_record(ctx, false, flag_s == "1", sample);
            }
            "__check_wasm__" => {
                let _ = csp.check_eval_and_record(ctx, true, false, &target_url);
            }
            "__check_tt_sink__" => {
                let (sink, sample) = target_url.split_once('\0').unwrap_or((&target_url, ""));
                let _ = csp.record_tt_sink_violation(ctx, sink, sample);
            }
            _ => {
                let (dup_s, pname) = target_url.split_once('\0').unwrap_or(("0", &target_url));
                let _ = csp.check_tt_policy_create(ctx, pname, dup_s == "1");
            }
        }
        let violations = csp.take_violations();
        if violations.is_empty() {
            return CspPolicyReply::Empty;
        }
        return CspPolicyReply::Violations(
            violations
                .into_iter()
                .map(|v| CspPolicyViolationItem {
                    effective_directive: v.effective_directive,
                    violated_directive: v.violated_directive,
                    original_policy: v.original_policy,
                    blocked_uri: Some(v.blocked_uri),
                    sample: Some(v.sample),
                    url_hash: Some(v.url_hash),
                    eval_hash: Some(v.eval_hash),
                    source_file: Some(v.source_file),
                    line_number: Some(v.line_number),
                    column_number: Some(v.column_number),
                    report_to: v.report_to.unwrap_or_default(),
                    report_uris: v.report_uris,
                })
                .collect(),
        );
    }
    let Ok(target) = Url::parse(&target_url) else {
        return CspPolicyReply::Empty;
    };
    let doc_url = Url::parse(&base_url).ok();
    let (base_kind, is_redirect) = match kind.strip_suffix(":redirect") {
        Some(k) => (k, true),
        None => (kind.as_str(), false),
    };
    if is_redirect {
        let ctx = ViolationCtx::simple(doc_url.as_ref(), &base_url, "");
        let _ = csp.check_url_and_record(ctx, base_kind, &target, None, true);
        let violations = csp.take_violations();
        if violations.is_empty() {
            return CspPolicyReply::Empty;
        }
        return CspPolicyReply::Violations(
            violations
                .into_iter()
                .map(|v| CspPolicyViolationItem {
                    effective_directive: v.effective_directive,
                    violated_directive: v.violated_directive,
                    original_policy: v.original_policy,
                    blocked_uri: None,
                    sample: None,
                    url_hash: None,
                    eval_hash: None,
                    source_file: None,
                    line_number: None,
                    column_number: None,
                    report_to: v.report_to.unwrap_or_default(),
                    report_uris: v.report_uris,
                })
                .collect(),
        );
    }
    let violations = csp.check_policy_violations(doc_url.as_ref(), base_kind, &target);
    if violations.is_empty() {
        return CspPolicyReply::Empty;
    }
    let url_hash = if matches!(
        base_kind,
        "script" | "script-dynamic" | "script-elem" | "worker"
    ) && matches!(target.scheme(), "http" | "https")
    {
        format!(
            "url-sha256-{}",
            BASE64.encode(crate::security::HashAlgo::Sha256.digest(target.as_str().as_bytes()))
        )
    } else {
        String::new()
    };
    CspPolicyReply::Violations(
        violations
            .into_iter()
            .map(|v| CspPolicyViolationItem {
                effective_directive: v.effective_directive,
                violated_directive: v.violated_directive,
                original_policy: v.original_policy,
                blocked_uri: None,
                sample: None,
                url_hash: Some(url_hash.clone()),
                eval_hash: None,
                source_file: None,
                line_number: None,
                column_number: None,
                report_to: v.report_to.unwrap_or_default(),
                report_uris: v.report_uris,
            })
            .collect(),
    )
}

#[diting_op]
#[object]
pub(super) fn op_csp_doc_report_only_check(
    state: &OpState,
    #[string] kind: String,
    #[from_v8] target_input: DocRoTargetInput,
) -> CspDocRoReply {
    let shared = state.borrow::<SharedState>().clone();
    let gs = shared.borrow();
    if kind == "__record_script_meta__" {
        if let DocRoTargetInput::Str(target_url) = target_input {
            let mut parts = target_url.splitn(3, '\0');
            let resolved = parts.next().unwrap_or("").to_string();
            let integrity = parts.next().unwrap_or("").to_string();
            let raw_src = parts.next().unwrap_or("").to_string();
            if !resolved.is_empty() {
                gs.csp
                    .borrow_mut()
                    .record_script_meta(resolved, integrity, raw_src);
            }
        }
        return CspDocRoReply::Empty;
    }
    if kind == "__doc_sec_flags__" {
        let csp = gs.csp.borrow();
        let (e, r) = csp.integrity_policy_headers();
        let f =
            u8::from(!csp.is_empty() || !gs.csp_report_only_headers.borrow().0.trim().is_empty())
                | (u8::from(!csp.report_hash_targets().is_empty()) << 1)
                | (u8::from(!e.is_empty() || !r.is_empty()) << 2);
        return if f == 0 {
            CspDocRoReply::Empty
        } else {
            CspDocRoReply::Str(f.to_string())
        };
    }
    if kind == "__doc_integrity_policy__" {
        let csp = gs.csp.borrow();
        let (enforce, report_only) = csp.integrity_policy_headers();
        if enforce.is_empty() && report_only.is_empty() {
            return CspDocRoReply::Empty;
        }
        let (ep, rt) = csp.reporting_headers();
        let doc_url = gs.document.url();
        return CspDocRoReply::IntegrityPolicy {
            enforce: enforce.to_string(),
            report_only: report_only.to_string(),
            ep: ep.to_string(),
            rt: rt.to_string(),
            doc_url,
        };
    }
    if kind == "__doc_report_hash__" {
        let csp = gs.csp.borrow();
        let targets = csp.report_hash_targets();
        if targets.is_empty() {
            return CspDocRoReply::Empty;
        }
        let DocRoTargetInput::Obj(v) = target_input else {
            return CspDocRoReply::Empty;
        };
        let body_bytes = if v.is_opaque {
            Vec::new()
        } else {
            decode_opt_body_bytes(&v.body_base64, &v.body)
        };
        let (ep_hdr, rt_hdr) = csp.reporting_headers();
        let doc_url_str = gs.document.url();
        let doc_url = Url::parse(&doc_url_str).ok();
        let mut posts = Vec::new();
        for (algo, ep_name) in targets {
            let Some(ep_url) =
                resolve_report_to_endpoint(&ep_name, ep_hdr, rt_hdr, doc_url.as_ref())
            else {
                continue;
            };
            let hash_str = if v.is_opaque {
                String::new()
            } else {
                format!(
                    "{}-{}",
                    algo.csp_prefix(),
                    BASE64.encode(algo.digest(&body_bytes))
                )
            };
            posts.push(ReportHashPost {
                endpoint: ep_url,
                doc_url: doc_url_str.clone(),
                subresource_url: v.url.clone(),
                hash: hash_str,
            });
        }
        return if posts.is_empty() {
            CspDocRoReply::Empty
        } else {
            CspDocRoReply::ReportHashPosts(posts)
        };
    }
    if kind == "__doc_server_timing__" {
        let raw = gs.csp.borrow().server_timing().to_string();
        if raw.trim().is_empty() {
            return CspDocRoReply::Empty;
        }
        let entries = parse_server_timing_entries(&raw);
        return if entries.is_empty() {
            CspDocRoReply::Empty
        } else {
            CspDocRoReply::ServerTiming(entries)
        };
    }
    let DocRoTargetInput::Str(target_url) = target_input else {
        return CspDocRoReply::Empty;
    };
    let (csp_ro, reporting_endpoints, report_to) = gs.csp_report_only_headers.borrow().clone();
    if csp_ro.trim().is_empty() {
        return CspDocRoReply::Empty;
    }
    let Ok(target) = Url::parse(&target_url) else {
        return CspDocRoReply::Empty;
    };
    let doc_url_str = gs.document.url();
    let doc_url = Url::parse(&doc_url_str).ok();
    let mut csp = CspPolicyList::default();
    csp.add_header_value(&csp_ro);
    let violations = csp.check_policy_violations(doc_url.as_ref(), &kind, &target);
    if violations.is_empty() {
        return CspDocRoReply::Empty;
    }
    let items = violations
        .into_iter()
        .map(|v| CspPolicyViolationItem {
            effective_directive: v.effective_directive,
            violated_directive: v.violated_directive,
            original_policy: v.original_policy,
            blocked_uri: None,
            sample: None,
            url_hash: None,
            eval_hash: None,
            source_file: None,
            line_number: None,
            column_number: None,
            report_to: v.report_to.unwrap_or_default(),
            report_uris: v.report_uris,
        })
        .collect();
    CspDocRoReply::DocRoViolations {
        doc_url: doc_url_str,
        reporting_endpoints,
        report_to,
        violations: items,
    }
}

fn parse_server_timing_entries(raw: &str) -> Vec<ServerTimingEntry> {
    let mut entries: Vec<ServerTimingEntry> = Vec::new();
    let bytes = raw.as_bytes();
    let mut i = 0usize;
    let len = bytes.len();
    let skip_ws = |idx: &mut usize| {
        while *idx < len && matches!(bytes[*idx], b' ' | b'\t') {
            *idx += 1;
        }
    };
    while i < len {
        skip_ws(&mut i);
        if i >= len {
            break;
        }
        if bytes[i] == b',' {
            i += 1;
            continue;
        }
        let name_start = i;
        while i < len && !matches!(bytes[i], b';' | b',' | b' ' | b'\t') {
            i += 1;
        }
        let name = raw[name_start..i].trim();
        let mut duration: f64 = 0.0;
        let mut description = String::new();
        let mut seen_dur = false;
        let mut seen_desc = false;
        while i < len {
            skip_ws(&mut i);
            if i >= len || bytes[i] == b',' {
                if i < len && bytes[i] == b',' {
                    i += 1;
                }
                break;
            }
            if bytes[i] != b';' {
                while i < len && bytes[i] != b',' && bytes[i] != b';' {
                    i += 1;
                }
                continue;
            }
            i += 1; // skip ';'
            skip_ws(&mut i);
            let pk_start = i;
            while i < len && !matches!(bytes[i], b'=' | b';' | b',' | b' ' | b'\t') {
                i += 1;
            }
            let pk = raw[pk_start..i].trim();
            skip_ws(&mut i);
            if i >= len || bytes[i] != b'=' {
                continue;
            }
            i += 1; // skip '='
            skip_ws(&mut i);
            let pval = if i < len && bytes[i] == b'"' {
                i += 1;
                let mut out = String::new();
                while i < len {
                    let b = bytes[i];
                    if b == b'\\' && i + 1 < len {
                        out.push(bytes[i + 1] as char);
                        i += 2;
                    } else if b == b'"' {
                        i += 1;
                        break;
                    } else {
                        let ch = raw[i..].chars().next().unwrap();
                        out.push(ch);
                        i += ch.len_utf8();
                    }
                }
                out
            } else {
                let vs = i;
                while i < len && !matches!(bytes[i], b';' | b',') {
                    i += 1;
                }
                raw[vs..i].trim().to_string()
            };
            if pk.eq_ignore_ascii_case("dur") && !seen_dur {
                seen_dur = true;
                if let Ok(d) = pval.parse::<f64>() {
                    if d.is_finite() {
                        duration = d;
                    }
                }
            } else if pk.eq_ignore_ascii_case("desc") && !seen_desc {
                seen_desc = true;
                description = pval;
            }
        }
        if !name.is_empty() {
            entries.push(ServerTimingEntry {
                name: name.to_string(),
                duration,
                description,
            });
        }
    }
    entries
}

/// Deliver `frame-ancestors` CSP reports asynchronously WITHOUT parent cookies
/// and with an empty `referrer` (CSP3 §5.3 + §6.1.4).
#[allow(clippy::too_many_arguments)]
fn deliver_frame_ancestors_reports(
    http_client: Option<std::sync::Arc<diting_net::HttpClient>>,
    proxy_url: Option<String>,
    frame_url: Option<&Url>,
    frame_url_str: &str,
    status_code: u16,
    disposition: &'static str,
    reporting_endpoints: &str,
    report_to_hdr: &str,
    violations: &[CspViolation],
) {
    if violations.is_empty() {
        return;
    }
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        return;
    };
    let posts = build_frame_ancestors_report_posts(
        frame_url,
        frame_url_str,
        status_code,
        disposition,
        reporting_endpoints,
        report_to_hdr,
        violations,
    );
    let origin_hdr = frame_url
        .filter(|u| matches!(u.scheme(), "http" | "https"))
        .map(|u| u.origin().ascii_serialization())
        .unwrap_or_else(|| "null".to_string());
    for (ep_url, content_type, body) in posts {
        let hc = http_client.clone();
        let proxy = proxy_url.clone();
        let origin_h = origin_hdr.clone();
        handle.spawn(async move {
            let Ok(parsed) = Url::parse(&ep_url) else {
                return;
            };
            if validate_fetch_url(&parsed).is_err() {
                return;
            }
            let client = match &hc {
                Some(c) => match c.request_client_vetted(&ep_url).await {
                    Ok(cl) => cl,
                    Err(_) => return,
                },
                None => match select_request_client(&ep_url, proxy.as_deref()).await {
                    Ok(c) => c,
                    Err(_) => return,
                },
            };
            let _ = client
                .post(ep_url.as_str())
                .header("Content-Type", content_type)
                .header("Origin", origin_h.as_str())
                .body(body)
                .send()
                .await;
        });
    }
}

fn state_http_client_and_proxy(
    state: &OpState,
) -> (
    Option<std::sync::Arc<diting_net::HttpClient>>,
    Option<String>,
) {
    let shared = state.borrow::<SharedState>().clone();
    let gs = shared.borrow();
    let hc = gs.http_client.clone();
    let proxy = hc.as_ref().and_then(|c| c.proxy_url().map(str::to_string));
    (hc, proxy)
}

#[diting_op]
pub(super) fn op_csp_report_frame_ancestors(
    state: &OpState,
    #[string] frame_url: String,
    #[string] csp_ro_header: String,
    #[string] reporting_endpoints: String,
    #[string] report_to_hdr: String,
    status_code: u32,
    #[from_v8] ancestors: Vec<String>,
) {
    let status = (status_code & 0xFFFF) as u16;
    if !frame_url.is_empty()
        && (!reporting_endpoints.is_empty() || !report_to_hdr.is_empty() || status != 200)
    {
        let shared = state.borrow::<SharedState>().clone();
        shared.borrow().record_frame_report_meta(
            frame_url.clone(),
            reporting_endpoints.clone(),
            report_to_hdr.clone(),
            status,
        );
    }
    if csp_ro_header.trim().is_empty() {
        return;
    }
    let frame_u = Url::parse(&frame_url).ok();
    let mut csp_ro = CspPolicyList::default();
    csp_ro.add_header_value(&csp_ro_header);
    let violations = csp_ro.check_frame_ancestors_violations(frame_u.as_ref(), &ancestors);
    if violations.is_empty() {
        return;
    }
    let (http_client, proxy_url) = state_http_client_and_proxy(state);
    deliver_frame_ancestors_reports(
        http_client,
        proxy_url,
        frame_u.as_ref(),
        &frame_url,
        if status == 0 { 200 } else { status },
        "report",
        &reporting_endpoints,
        &report_to_hdr,
        &violations,
    );
}

#[diting_op]
pub(super) fn op_csp_allows_framing(
    state: &OpState,
    #[string] csp_header: String,
    #[string] xfo_header: String,
    #[string] frame_url: String,
    #[from_v8] ancestors: Vec<String>,
) -> bool {
    let frame_u = Url::parse(&frame_url).ok();
    let meta = state
        .borrow::<SharedState>()
        .borrow()
        .take_frame_report_meta(&frame_url);
    if !csp_header.trim().is_empty() {
        let mut csp = CspPolicyList::default();
        csp.add_header_value(&csp_header);
        let violations = csp.check_frame_ancestors_violations(frame_u.as_ref(), &ancestors);
        if !violations.is_empty() {
            let (http_client, proxy_url) = state_http_client_and_proxy(state);
            let (rep_ep, rep_to, status) =
                meta.unwrap_or_else(|| (String::new(), String::new(), 200));
            deliver_frame_ancestors_reports(
                http_client,
                proxy_url,
                frame_u.as_ref(),
                &frame_url,
                if status == 0 { 200 } else { status },
                "enforce",
                &rep_ep,
                &rep_to,
                &violations,
            );
            return false;
        }
        // CSP3 §6.1.4.2: when a CSP `frame-ancestors` directive is present,
        // `X-Frame-Options` is ignored.
        if csp.has_frame_ancestors() {
            return true;
        }
    }
    if !xfo_header.trim().is_empty() {
        return check_x_frame_options(&xfo_header, frame_u.as_ref(), &ancestors);
    }
    true
}

/// Redirect-safe CORS fetch for Worklet modules and Module Worker static imports.
/// Evaluates creator document CSP BEFORE the initial network request AND BEFORE
/// following every 3xx redirect hop (so blocked `swap-origin` redirects never
/// reach the blocked target URL).
#[allow(clippy::too_many_arguments)]
async fn op_csp_fetch_url_body(
    state: Rc<RefCell<OpState>>,
    url: String,
    csp_kind: String,
    credentials: String,
    extra_headers: HashMap<String, String>,
    origin: String,
    referrer_pack: String,
) -> Result<CspFetchReply, String> {
    let fail_reply = |csp_blocked: bool, status: u16, err: &str, final_url: &str| {
        Ok(CspFetchReply {
            ok: false,
            csp_blocked,
            status,
            url: final_url.to_string(),
            content_type: String::new(),
            body_base64: String::new(),
            headers: HashMap::new(),
            error: err.to_string(),
        })
    };
    let Ok(mut current_url) = Url::parse(&url) else {
        return fail_reply(false, 0, "Invalid URL", &url);
    };
    let (
        doc_url_str,
        doc_referrer,
        doc_ref_policy,
        http_client,
        proxy_url,
        cookie_jar,
        blocked_urls,
    ) = {
        let st = state.borrow();
        let shared = st.borrow::<SharedState>().clone();
        let gs = shared.borrow();
        let doc_u = gs.document.url();
        let doc_r = gs.document.referrer();
        let doc_rp = super::referrer::resolve_document_referrer_policy(&st);
        let hc = gs.http_client.clone();
        let proxy = hc.as_ref().and_then(|c| c.proxy_url().map(str::to_string));
        let jar = gs.cookie_jar.clone();
        let blocked = gs.blocked_urls.clone();
        if !csp_kind.is_empty() && !gs.csp.borrow().is_empty() {
            let parsed_doc = Url::parse(&doc_u).ok();
            let ctx = ViolationCtx::simple(parsed_doc.as_ref(), &doc_u, &doc_r);
            let allowed =
                gs.csp
                    .borrow_mut()
                    .check_url_and_record(ctx, &csp_kind, &current_url, None, false);
            if !allowed {
                return fail_reply(
                    true,
                    0,
                    "Blocked by Content Security Policy",
                    current_url.as_str(),
                );
            }
        }
        (doc_u, doc_r, doc_rp, hc, proxy, jar, blocked)
    };
    let doc_url = Url::parse(&doc_url_str).ok();
    let page_origin = if !origin.is_empty() {
        origin
    } else {
        doc_url
            .as_ref()
            .filter(|u| matches!(u.scheme(), "http" | "https"))
            .map(|u| u.origin().ascii_serialization())
            .unwrap_or_else(|| "null".to_string())
    };
    let creds = match credentials.as_str() {
        "omit" => FetchCredentials::Omit,
        "include" => FetchCredentials::Include,
        _ => FetchCredentials::SameOrigin,
    };
    let mut ref_segs = referrer_pack.split('\0');
    let raw_ref_policy = ref_segs.next().unwrap_or("");
    let ref_policy = if raw_ref_policy.is_empty() {
        doc_ref_policy
    } else {
        raw_ref_policy.to_string()
    };
    let ref_init = ref_segs.next().unwrap_or("about:client").to_string();

    let mut effective_origin = page_origin.clone();
    let mut cors_tainted = effective_origin == "null"
        || current_url.origin().ascii_serialization() != effective_origin;

    for _hop in 0..=FETCH_REDIRECT_LIMIT {
        if !matches!(current_url.scheme(), "http" | "https")
            || validate_fetch_url(&current_url).is_err()
            || blocked_urls
                .iter()
                .any(|pat| diting_net::url_pattern_matches(pat, current_url.as_str()))
        {
            return fail_reply(false, 0, "Request URL blocked", current_url.as_str());
        }
        let client = match &http_client {
            Some(hc) => match hc.request_client_vetted(current_url.as_str()).await {
                Ok(c) => c,
                Err(e) => return fail_reply(false, 0, &e.to_string(), current_url.as_str()),
            },
            None => match select_request_client(current_url.as_str(), proxy_url.as_deref()).await {
                Ok(c) => c,
                Err(e) => return fail_reply(false, 0, &e, current_url.as_str()),
            },
        };
        let mut req = client.get(current_url.as_str());
        for (k, v) in &extra_headers {
            if !k.starts_with("__diting_") {
                req = req.header(k.as_str(), v.as_str());
            }
        }
        req = req.header("Sec-Fetch-Mode", "cors");
        let cur_origin = current_url.origin().ascii_serialization();
        let is_cross = effective_origin == "null" || cur_origin != effective_origin;
        if is_cross {
            cors_tainted = true;
        }
        req = req.header("Origin", effective_origin.as_str());
        if let Some(du) = doc_url.as_ref() {
            let r = fetch_referer(&ref_policy, &ref_init, du, &current_url);
            if !r.is_empty() {
                req = req.header("Referer", r);
            }
        }
        let send_creds = match creds {
            FetchCredentials::Omit => false,
            FetchCredentials::Include => true,
            FetchCredentials::SameOrigin => {
                effective_origin != "null" && cur_origin == effective_origin
            }
        };
        if send_creds {
            if let Some(jar) = cookie_jar.as_ref() {
                let is_cross_site = match doc_url.as_ref() {
                    Some(du) => !diting_net::site::is_same_site(du, &current_url),
                    None => effective_origin == "null" || cur_origin != effective_origin,
                };
                let send_ctx = diting_net::cookies::SendContext::subresource(is_cross_site);
                let cookie_hdr = jar.get_cookie_header_for(&current_url, &send_ctx);
                if !cookie_hdr.is_empty() {
                    req = req.header("Cookie", cookie_hdr);
                }
            }
        }

        let mut resp = match req.send().await {
            Ok(r) => r,
            Err(e) => {
                return fail_reply(
                    false,
                    0,
                    &format!("Network error: {e}"),
                    current_url.as_str(),
                )
            }
        };
        let status = resp.status().as_u16();
        let resp_headers = diting_net::collect_response_headers(resp.headers());
        let acao = combined_cors_header_value(resp.headers(), "access-control-allow-origin");
        let acac = combined_cors_header_value(resp.headers(), "access-control-allow-credentials");

        if diting_net::is_redirect_status(status) {
            if let Some(loc) = resp_headers.get("location").filter(|s| !s.is_empty()) {
                if cors_tainted && !cors_response_allows(creds, &effective_origin, &acao, &acac) {
                    return fail_reply(false, 0, "CORS error on redirect", current_url.as_str());
                }
                let Ok(next_url) = current_url.join(loc) else {
                    return fail_reply(false, 0, "Invalid redirect Location", current_url.as_str());
                };
                if !next_url.username().is_empty() || next_url.password().is_some() {
                    return fail_reply(
                        false,
                        0,
                        "CORS redirect contains credentials",
                        next_url.as_str(),
                    );
                }
                if !csp_kind.is_empty() {
                    let allowed = {
                        let st = state.borrow();
                        let shared = st.borrow::<SharedState>().clone();
                        let gs = shared.borrow();
                        if gs.csp.borrow().is_empty() {
                            true
                        } else {
                            let ctx =
                                ViolationCtx::simple(doc_url.as_ref(), &doc_url_str, &doc_referrer);
                            gs.csp
                                .borrow_mut()
                                .check_url_and_record(ctx, &csp_kind, &next_url, None, true)
                        }
                    };
                    if !allowed {
                        return fail_reply(
                            true,
                            0,
                            "Redirect blocked by Content Security Policy",
                            next_url.as_str(),
                        );
                    }
                }
                let next_origin = next_url.origin().ascii_serialization();
                if next_origin != cur_origin {
                    if cors_tainted && next_origin != effective_origin {
                        effective_origin = "null".to_string();
                    }
                    cors_tainted = true;
                }
                current_url = next_url;
                continue;
            }
        }

        if cors_tainted && !cors_response_allows(creds, &effective_origin, &acao, &acac) {
            return fail_reply(false, 0, "CORS error", current_url.as_str());
        }
        if let Err(layers) = diting_net::validate_content_encoding_layers(resp.headers()) {
            return fail_reply(
                false,
                status,
                &format!("Too many Content-Encoding layers ({layers})"),
                current_url.as_str(),
            );
        }
        let ct = resp_headers
            .get("content-type")
            .cloned()
            .unwrap_or_default();
        let body_limit = crate::ops::fetch_body_byte_limit();
        let mut bytes: Vec<u8> = Vec::new();
        loop {
            match resp.chunk().await {
                Ok(Some(chunk)) => {
                    if bytes.len().saturating_add(chunk.len()) > body_limit {
                        return fail_reply(
                            false,
                            status,
                            &format!("Response body exceeded {body_limit} byte cap"),
                            current_url.as_str(),
                        );
                    }
                    bytes.extend_from_slice(&chunk);
                }
                Ok(None) => break,
                Err(e) => {
                    return fail_reply(
                        false,
                        status,
                        &format!("Body read error: {e}"),
                        current_url.as_str(),
                    )
                }
            }
        }
        return Ok(CspFetchReply {
            ok: (200..=299).contains(&status),
            csp_blocked: false,
            status,
            url: current_url.to_string(),
            content_type: ct,
            body_base64: BASE64.encode(&bytes),
            headers: resp_headers,
            error: String::new(),
        });
    }
    fail_reply(false, 0, "Too many redirects", current_url.as_str())
}

fn op_csp_fetch_url_impl(info: *const v8::FunctionCallbackInfo) -> usize {
    crate::async_glue::dispatch_async_op_v8(info, |scope, args, opctx| {
        let url = to_string(scope, &args.get(1));
        let csp_kind = to_string(scope, &args.get(2));
        let credentials = to_string(scope, &args.get(3));
        let extra_headers = v8_val_to_string_map(scope, args.get(4));
        let origin = to_string(scope, &args.get(5));
        let referrer_pack = to_string(scope, &args.get(6));
        let state = opctx.state.clone();
        Ok(async move {
            op_csp_fetch_url_body(
                state,
                url,
                csp_kind,
                credentials,
                extra_headers,
                origin,
                referrer_pack,
            )
            .await
        })
    })
}

crate::async_glue::define_async_op!(
    pub(super) op_csp_fetch_url_decl,
    op_csp_fetch_url_entry,
    op_csp_fetch_url_impl,
    "op_csp_fetch_url",
    6
);

#[diting_op]
pub(super) fn op_sri_verify(
    #[string] payload: String,
    is_base64: bool,
    #[string] integrity: String,
) -> bool {
    if integrity.trim().is_empty() {
        return true;
    }
    if is_base64 {
        let Ok(bytes) = decode_b64_fast(&payload) else {
            return false;
        };
        verify_subresource_integrity(&bytes, &integrity)
    } else {
        verify_subresource_integrity(payload.as_bytes(), &integrity)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skip_connect_csp_guard_decrements_on_drop_and_panic() {
        let before = SKIP_CONNECT_CSP_DEPTH.with(Cell::get);
        {
            let _g1 = SkipConnectCspGuard::enter();
            assert_eq!(SKIP_CONNECT_CSP_DEPTH.with(Cell::get), before + 1);
            let panicked = std::panic::catch_unwind(|| {
                let _g2 = SkipConnectCspGuard::enter();
                assert_eq!(SKIP_CONNECT_CSP_DEPTH.with(Cell::get), before + 2);
                panic!("unwind inside connect-skip guard");
            });
            assert!(panicked.is_err());
            assert_eq!(SKIP_CONNECT_CSP_DEPTH.with(Cell::get), before + 1);
        }
        assert_eq!(SKIP_CONNECT_CSP_DEPTH.with(Cell::get), before);
    }
}
