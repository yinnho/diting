//! Security policy extraction & enforcement (CSP, SRI, CORP) and classic/module
//! script runner helpers for [`Page`], split out of `scripts.rs` to keep both
//! modules well below the 1,500-line production cap.

use std::collections::HashMap;

use diting_dom::DomTree;
use diting_js::security::{
    check_corp_headers, has_valid_sri_metadata, sri_extra, verify_subresource_integrity,
    CspPolicyList,
};
use url::Url;

use super::Page;

/// Module evaluation budget (ms): the timeout driving a module's load + eval
/// to completion during the script phase. Default 10s;
/// `DITING_MODULE_EVAL_TIMEOUT_MS` raises it for slow module graphs
/// (dev-server HMR clients — obscura#531).
pub(super) fn module_eval_budget_ms() -> u64 {
    module_eval_budget_from(
        std::env::var("DITING_MODULE_EVAL_TIMEOUT_MS")
            .ok()
            .as_deref(),
    )
}

pub(super) fn module_eval_budget_from(raw: Option<&str>) -> u64 {
    raw.and_then(|s| s.parse::<u64>().ok())
        .map(|ms| ms.min(3_600_000))
        .unwrap_or(10_000)
}

pub(super) fn resolve_module_specifier(src: &str, base_url: &str) -> String {
    if src.starts_with("http://") || src.starts_with("https://") || src.starts_with("data:") {
        src.to_string()
    } else {
        Url::parse(base_url)
            .ok()
            .and_then(|base| base.join(src).ok())
            .map(|u| u.to_string())
            .unwrap_or_else(|| src.to_string())
    }
}

/// Engine-side init hook: `DITING_INIT_SCRIPT=<path>` runs its file
/// contents before any page script on every navigation (same slot as CDP
/// preloads).
pub(super) fn env_init_script_source() -> Option<String> {
    env_init_script_from(std::env::var("DITING_INIT_SCRIPT").ok().as_deref())
}

pub(super) fn env_init_script_from(path: Option<&str>) -> Option<String> {
    let source = path.and_then(|p| std::fs::read_to_string(p).ok())?;
    if source.trim().is_empty() {
        None
    } else {
        Some(source)
    }
}

/// Engine-side signer-wait gate: `DITING_SIGNER_GATE=<url-regex>;<js-expr>;<wait-ms>`.
pub(super) fn env_signer_gate_source() -> Option<String> {
    signer_gate_source_from(std::env::var("DITING_SIGNER_GATE").ok().as_deref())
}

pub(super) fn signer_gate_source_from(raw: Option<&str>) -> Option<String> {
    let raw = raw?.trim();
    if raw.is_empty() {
        return None;
    }
    let mut parts = raw.split(';');
    let pattern = parts.next().unwrap_or("").trim();
    let signer = parts.next().unwrap_or("").trim();
    let wait_ms: u64 = parts
        .next()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(12_000);
    if pattern.is_empty() || signer.is_empty() {
        return None;
    }
    let pattern = serde_json::to_string(pattern).ok()?;
    let signer = serde_json::to_string(signer).ok()?;
    Some(format!(
        "try{{Object.defineProperty(globalThis,'__ditingSignerGate',{{value:{{\
re:new RegExp({p}),signer:new Function(\"return (\" + {s} + \");\"),\
waitMs:{w},settleMs:2000,pollMs:50,seenAt:0,signed:0,\
resigned:0,passthrough:0,softfail:0,dropped:0,unsigned:0\
}},writable:true,configurable:true,enumerable:false}});}}catch(e){{}}",
        p = pattern,
        s = signer,
        w = wait_ms
    ))
}

/// Build the initial [`CspPolicyList`] for a committed document from HTTP
/// `Content-Security-Policy` headers and `<head>` `<meta http-equiv="Content-Security-Policy">`
/// elements.
pub(super) fn extract_document_csp(
    response_headers: &HashMap<String, String>,
    dom: &DomTree,
) -> CspPolicyList {
    let mut csp = CspPolicyList::default();
    let mut reporting_endpoints = String::new();
    let mut report_to = String::new();
    let mut integrity_policy = String::new();
    let mut integrity_policy_ro = String::new();
    let mut server_timing = String::new();
    for (k, v) in response_headers {
        if k.eq_ignore_ascii_case("content-security-policy") && !v.trim().is_empty() {
            csp.add_header_value(v);
        } else if k.eq_ignore_ascii_case("content-security-policy-report-only")
            && !v.trim().is_empty()
        {
            csp.add_report_only_header_value(v);
        } else if k.eq_ignore_ascii_case("reporting-endpoints") && !v.trim().is_empty() {
            if !reporting_endpoints.is_empty() {
                reporting_endpoints.push_str(", ");
            }
            reporting_endpoints.push_str(v.trim());
        } else if k.eq_ignore_ascii_case("report-to") && !v.trim().is_empty() {
            if !report_to.is_empty() {
                report_to.push_str(", ");
            }
            report_to.push_str(v.trim());
        } else if k.eq_ignore_ascii_case("integrity-policy") && !v.trim().is_empty() {
            if !integrity_policy.is_empty() {
                integrity_policy.push_str(", ");
            }
            integrity_policy.push_str(v.trim());
        } else if k.eq_ignore_ascii_case("integrity-policy-report-only") && !v.trim().is_empty() {
            if !integrity_policy_ro.is_empty() {
                integrity_policy_ro.push_str(", ");
            }
            integrity_policy_ro.push_str(v.trim());
        } else if k.eq_ignore_ascii_case("server-timing") && !v.trim().is_empty() {
            if !server_timing.is_empty() {
                server_timing.push_str(", ");
            }
            server_timing.push_str(v.trim());
        }
    }
    if !reporting_endpoints.is_empty() || !report_to.is_empty() {
        csp.set_reporting_headers(reporting_endpoints, report_to);
    }
    if !integrity_policy.is_empty() || !integrity_policy_ro.is_empty() {
        csp.set_integrity_policy_headers(integrity_policy, integrity_policy_ro);
    }
    if !server_timing.is_empty() {
        csp.set_server_timing(server_timing);
    }
    for nid in dom.descendants(dom.document()) {
        let Some(node) = dom.get_node(nid) else {
            continue;
        };
        let Some(el) = node.as_element() else {
            continue;
        };
        if !el.local.as_str().eq_ignore_ascii_case("script") {
            continue;
        }
        if let Some(raw_src) = node
            .get_attribute("src")
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let integ = node.get_attribute("integrity").unwrap_or("").trim();
            csp.record_parser_script_hint(raw_src.to_string(), integ.to_string());
        }
    }
    if let Ok(Some(head_id)) = dom.query_selector("head") {
        for nid in dom.descendants(head_id) {
            let Some(node) = dom.get_node(nid) else {
                continue;
            };
            let Some(el) = node.as_element() else {
                continue;
            };
            // Stop at the first <script> in <head>: any <meta http-equiv="Content-Security-Policy">
            // that follows a <script> must apply at its parser encounter position so earlier
            // scripts (e.g. /resources/testharness.js) execute before the <meta> policy takes effect.
            if el.local.as_str().eq_ignore_ascii_case("script") {
                break;
            }
            if !el.local.as_str().eq_ignore_ascii_case("meta") {
                continue;
            }
            let Some(he) = node.get_attribute("http-equiv") else {
                continue;
            };
            if !he.trim().eq_ignore_ascii_case("content-security-policy") {
                continue;
            }
            if let Some(content) = node
                .get_attribute("content")
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                csp.add_meta_content(content);
            }
        }
    }
    csp
}

/// Collect `<head>` `<meta http-equiv="Content-Security-Policy">` directives
/// appearing after the first `<script>` in `<head>`, along with a document-order
/// position map for every `<script>` element so `execute_scripts` can apply them
/// at exact parser encounter order.
pub(super) fn collect_deferred_meta_csp(
    dom: &DomTree,
) -> (std::collections::HashMap<u32, usize>, Vec<(usize, String)>) {
    let mut script_pos = std::collections::HashMap::new();
    let mut deferred = Vec::new();
    let head_id = dom.query_selector("head").ok().flatten();
    let mut in_head_after_script = false;
    let mut head_desc: std::collections::HashSet<u32> = std::collections::HashSet::new();
    if let Some(hid) = head_id {
        for nid in dom.descendants(hid) {
            head_desc.insert(nid.raw());
        }
    }
    for (pos, nid) in dom.descendants(dom.document()).into_iter().enumerate() {
        let Some(node) = dom.get_node(nid) else {
            continue;
        };
        let Some(el) = node.as_element() else {
            continue;
        };
        let tag = el.local.as_str();
        if tag.eq_ignore_ascii_case("script") {
            script_pos.insert(nid.raw(), pos);
            if head_desc.contains(&nid.raw()) {
                in_head_after_script = true;
            }
        } else if in_head_after_script
            && head_desc.contains(&nid.raw())
            && tag.eq_ignore_ascii_case("meta")
            && node
                .get_attribute("http-equiv")
                .is_some_and(|he| he.trim().eq_ignore_ascii_case("content-security-policy"))
        {
            if let Some(content) = node
                .get_attribute("content")
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                deferred.push((pos, content.to_string()));
            }
        }
    }
    (script_pos, deferred)
}

pub(super) fn flush_deferred_meta_csp(
    js: Option<&diting_js::runtime::JsRuntime>,
    deferred: &[(usize, String)],
    cursor: &mut usize,
    up_to_pos: usize,
) {
    while *cursor < deferred.len() && deferred[*cursor].0 < up_to_pos {
        if let Some(js) = js {
            js.add_meta_csp(&deferred[*cursor].1);
        }
        *cursor += 1;
    }
}

pub(super) fn external_script_blocked_after_meta(
    js: Option<&diting_js::runtime::JsRuntime>,
    url: Option<&str>,
    nonce: Option<&str>,
) -> bool {
    let (Some(js), Some(u)) = (js, url) else {
        return false;
    };
    url::Url::parse(u)
        .ok()
        .is_some_and(|pu| !js.csp_allows_external_script(&pu, nonce))
}

/// CSP `sandbox` directive delivered by an HTTP `Content-Security-Policy`
/// header: the document gets an opaque origin unless the token list carries
/// `allow-same-origin` (HTML §7.5.2 "sandboxed origin browsing context flag").
pub(super) fn header_sandboxes_origin(response_headers: &HashMap<String, String>) -> bool {
    response_headers
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case("content-security-policy"))
        .flat_map(|(_, v)| v.split(','))
        .any(|policy| {
            policy.split(';').any(|dir| {
                let mut toks = dir.split_ascii_whitespace();
                toks.next()
                    .is_some_and(|n| n.eq_ignore_ascii_case("sandbox"))
                    && !toks.any(|t| t.eq_ignore_ascii_case("allow-same-origin"))
            })
        })
}

/// HTML §7.1.3 cross-origin isolation capability: true when the document is
/// served in a potentially trustworthy origin with both
/// `Cross-Origin-Opener-Policy: same-origin` and
/// `Cross-Origin-Embedder-Policy: require-corp` or `credentialless`.
pub(super) fn header_cross_origin_isolated(
    response_headers: &HashMap<String, String>,
    url: &Url,
) -> bool {
    let secure = url.scheme() == "https"
        || (url.scheme() == "http"
            && matches!(
                url.host_str(),
                Some("localhost" | "127.0.0.1" | "::1" | "[::1]")
            ));
    if !secure {
        return false;
    }
    let has_coop = response_headers.iter().any(|(k, v)| {
        k.eq_ignore_ascii_case("cross-origin-opener-policy")
            && v.split(';')
                .next()
                .map(str::trim)
                .is_some_and(|tok| tok.eq_ignore_ascii_case("same-origin"))
    });
    if !has_coop {
        return false;
    }
    response_headers.iter().any(|(k, v)| {
        k.eq_ignore_ascii_case("cross-origin-embedder-policy")
            && v.split(';').next().map(str::trim).is_some_and(|tok| {
                tok.eq_ignore_ascii_case("require-corp")
                    || tok.eq_ignore_ascii_case("credentialless")
            })
    })
}

/// Parse ASCII-whitespace-separated `ed25519-<base64>` tokens from an HTML
/// `signature` or `integrity` attribute (stripping any optional `?options`
/// suffix per W3C SRI §3.3.1), keeping only tokens that decode cleanly to
/// `expected_len` bytes (64 for Ed25519 signatures, 32 for Ed25519 public keys).
fn parse_ed25519_tokens(attr: &str, expected_len: usize) -> Vec<Vec<u8>> {
    use base64::Engine as _;
    let mut out = Vec::new();
    for token in attr.split_ascii_whitespace() {
        let base = token.split('?').next().unwrap_or("");
        let Some(b64) = base.strip_prefix("ed25519-") else {
            continue;
        };
        if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(b64) {
            if bytes.len() == expected_len {
                out.push(bytes);
            }
        }
    }
    out
}

/// Verify inline `<script>` / `<svg><script>` Signature-based Integrity
/// (`signature="ed25519-..."` + `integrity="ed25519-..."`):
/// - When `signature` is absent or contains no syntactically valid 64-byte
///   `ed25519-...` token, verification is not required (allows execution).
/// - When at least one valid 64-byte `ed25519-...` signature is present,
///   execution is allowed iff `integrity` contains at least one valid 32-byte
///   `ed25519-...` public key that verifies at least one signature over the
///   exact UTF-8 bytes of `inline_code`.
fn verify_inline_ed25519_signatures(
    js: &mut diting_js::runtime::JsRuntime,
    inline_code: &str,
    sig_attr: Option<&str>,
    integrity_attr: Option<&str>,
) -> bool {
    let Some(sig_raw) = sig_attr else {
        return true;
    };
    let sigs = parse_ed25519_tokens(sig_raw, 64);
    if sigs.is_empty() {
        return true;
    }
    let Some(integ_raw) = integrity_attr else {
        return false;
    };
    let pubkeys = parse_ed25519_tokens(integ_raw, 32);
    if pubkeys.is_empty() {
        return false;
    }

    use base64::Engine as _;
    let eng = &base64::engine::general_purpose::STANDARD;
    let msg_b64 = serde_json::to_string(&eng.encode(inline_code.as_bytes()))
        .unwrap_or_else(|_| "\"\"".to_string());
    let pks_json =
        serde_json::to_string(&pubkeys.iter().map(|k| eng.encode(k)).collect::<Vec<_>>())
            .unwrap_or_else(|_| "[]".to_string());
    let sigs_json = serde_json::to_string(&sigs.iter().map(|s| eng.encode(s)).collect::<Vec<_>>())
        .unwrap_or_else(|_| "[]".to_string());

    let script = format!(
        "(function(){{\
           if(!globalThis._OPS||typeof _OPS.op_subtle_ed25519_verify!=='function')return false;\
           var dec=function(b){{var s=atob(b),u=new Uint8Array(s.length);for(var i=0;i<s.length;i++)u[i]=s.charCodeAt(i);return u;}};\
           var msg=dec({msg_b64});\
           var pks={pks_json}.map(dec);\
           var sigs={sigs_json}.map(dec);\
           for(var i=0;i<pks.length;i++)for(var j=0;j<sigs.length;j++){{\
             if(_OPS.op_subtle_ed25519_verify(pks[i],sigs[j],msg))return true;\
           }}\
           return false;\
         }})()"
    );
    js.evaluate(&script)
        .is_ok_and(|v| v == serde_json::Value::Bool(true))
}

/// Validate Fetch CORP (`Cross-Origin-Resource-Policy`) and W3C Subresource Integrity
/// (`integrity="sha256-... sha384-... sha512-..."`) on a fetched subresource response.
pub(super) fn subresource_passes_corp_and_sri(
    resp: &diting_net::Response,
    doc_url: Option<&Url>,
    crossorigin: Option<&str>,
    integrity: Option<&str>,
) -> Result<(), String> {
    let is_cross_origin = match doc_url {
        Some(du)
            if matches!(du.scheme(), "http" | "https")
                && matches!(resp.url.scheme(), "http" | "https") =>
        {
            du.origin() != resp.url.origin()
                || resp
                    .redirected_from
                    .iter()
                    .any(|u| matches!(u.scheme(), "http" | "https") && u.origin() != du.origin())
        }
        // Opaque-origin documents (`data:`, `about:blank`, `file:`, etc.)
        // fetching an HTTP(S) subresource are always cross-origin with origin "null".
        Some(_) | None if matches!(resp.url.scheme(), "http" | "https") => true,
        _ => false,
    };
    let doc_origin = doc_url
        .filter(|u| matches!(u.scheme(), "http" | "https"))
        .map(|u| u.origin().ascii_serialization())
        .unwrap_or_else(|| "null".to_string());

    if is_cross_origin {
        if let Some(co) = crossorigin {
            // CORS-enabled subresource fetch (`crossorigin` attribute present).
            let acao = resp
                .header("access-control-allow-origin")
                .map(str::trim)
                .unwrap_or("");
            let acac = resp
                .header("access-control-allow-credentials")
                .map(str::trim)
                .unwrap_or("");
            let use_creds = co.trim().eq_ignore_ascii_case("use-credentials");
            let cors_ok = if use_creds {
                !doc_origin.is_empty() && acao == doc_origin && acac == "true"
            } else {
                acao == "*" || (!doc_origin.is_empty() && acao == doc_origin)
            };
            if !cors_ok {
                return Err(format!(
                    "CORS block on subresource {} (ACAO='{}')",
                    resp.url, acao
                ));
            }
        } else {
            // `no-cors` subresource fetch: enforce Cross-Origin-Resource-Policy.
            check_corp_headers(&resp.headers, &doc_origin, &resp.url)?;
            // W3C SRI §3.5: cross-origin `no-cors` (opaque) responses fail only when
            // `integrity` contains at least one valid recognized hash token.
            if integrity.map(str::trim).is_some_and(has_valid_sri_metadata) {
                return Err(format!(
                    "Subresource Integrity requires 'crossorigin' attribute for cross-origin resource {}",
                    resp.url
                ));
            }
        }
    }

    sri_extra::verify_http_message_signatures(
        &resp.headers,
        &resp.body,
        resp.status,
        resp.url.as_str(),
        integrity.unwrap_or(""),
        !is_cross_origin || crossorigin.is_some(),
    )?;

    if let Some(integ) = integrity.map(str::trim).filter(|s| !s.is_empty()) {
        if !verify_subresource_integrity(&resp.body, integ) {
            return Err(format!(
                "Subresource Integrity check failed for {}",
                resp.url
            ));
        }
    }
    Ok(())
}

pub(super) struct PrefetchedModule {
    pub(super) code: String,
    pub(super) raw_bytes: Vec<u8>,
    pub(super) final_url: String,
    pub(super) content_type: String,
}

pub(super) struct ModuleFetchTask {
    pub(super) url: String,
    pub(super) resource_type: diting_net::ResourceType,
    pub(super) preloaded: Option<super::preload::PreloadedScript>,
    pub(super) blocking: bool,
}

/// Download external ES module scripts and preload hints together with the
/// same live-response and non-blocking grace invariants as classic scripts
/// (`fetch_classic_script_wave`):
/// - A `blocking` module (deferred `<script type="module" src>`, direct static
///   import of an inline module, or same-site async module) whose HTTP response
///   headers already landed (`started == true`) keeps streaming past
///   `script_deadline` up to `fetch_backstop` (bounded inside `nav_deadline`),
///   so multi-megabyte SPA bundles over slow links are not killed mid-stream.
/// - Once all `blocking` entries settle, speculative `<link rel="modulepreload">`
///   hints and cross-site async modules wait at most `async_grace`; any still-
///   in-flight preloaded streams are handed off via `PreloadedModuleHandle`
///   without aborting active HTTP/2 transfers.
#[allow(clippy::too_many_arguments)]
pub(super) async fn fetch_module_sources_wave(
    tasks: Vec<ModuleFetchTask>,
    transport: super::load::SubresourceTransport,
    doc_url: Option<Url>,
    referrer: Option<String>,
    script_deadline: tokio::time::Instant,
    fetch_backstop: tokio::time::Instant,
    async_grace: tokio::time::Duration,
    arrivals_counter: std::sync::Arc<super::NavProgress>,
) -> (
    HashMap<String, Result<PrefetchedModule, String>>,
    HashMap<String, diting_js::module_loader::PreloadedModuleHandle>,
) {
    use futures::StreamExt as _;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    let total = tasks.len();
    if total == 0 {
        return (HashMap::new(), HashMap::new());
    }
    let mut blocking = Vec::with_capacity(total);
    let mut started = Vec::with_capacity(total);
    let mut handoff_preloads: Vec<Option<(String, super::preload::PreloadedScript)>> =
        Vec::with_capacity(total);
    let mut fetch_futures = Vec::with_capacity(total);
    for (k, task) in tasks.into_iter().enumerate() {
        let flag = task
            .preloaded
            .as_ref()
            .map(super::preload::PreloadedScript::started_flag)
            .unwrap_or_else(|| Arc::new(AtomicBool::new(false)));
        blocking.push(task.blocking);
        started.push(flag.clone());
        handoff_preloads.push(
            task.preloaded
                .as_ref()
                .map(|h| (task.url.clone(), h.clone_handle())),
        );
        let transport = transport.clone();
        let doc_url_task = doc_url.clone();
        let referrer = referrer.clone();
        let url = task.url;
        let resource_type = task.resource_type;
        let preloaded = task.preloaded;
        let fut = async move {
            if let Some(handle) = preloaded {
                match handle.finish().await {
                    super::preload::PreloadOutcome::Ok(resp, _) => {
                        let resp = *resp;
                        let result = if !(200..=299).contains(&resp.status) {
                            Err(format!("Module {url} returned HTTP {}", resp.status))
                        } else if let Err(reason) = subresource_passes_corp_and_sri(
                            &resp,
                            doc_url_task.as_ref(),
                            None,
                            None,
                        ) {
                            Err(format!("Blocked module {url} ({reason})"))
                        } else {
                            let code = diting_net::decode_non_html(&resp.body, resp.content_type());
                            let content_type = resp.content_type().unwrap_or("").to_string();
                            Ok(PrefetchedModule {
                                code,
                                raw_bytes: resp.body,
                                final_url: resp.url.to_string(),
                                content_type,
                            })
                        };
                        return (url, result);
                    }
                    super::preload::PreloadOutcome::Failed(reason) => {
                        return (
                            url.clone(),
                            Err(format!("Failed to preload module {url}: {reason}")),
                        );
                    }
                    super::preload::PreloadOutcome::Aborted => {}
                }
            }
            let result = match Url::parse(&url) {
                Ok(spec) => match transport
                    .fetch(&spec, resource_type, referrer.as_deref(), false)
                    .await
                {
                    Ok(resp) if (200..=299).contains(&resp.status) => {
                        if let Err(reason) = subresource_passes_corp_and_sri(
                            &resp,
                            doc_url_task.as_ref(),
                            None,
                            None,
                        ) {
                            Err(format!("Blocked module {url} ({reason})"))
                        } else {
                            let code = diting_net::decode_non_html(&resp.body, resp.content_type());
                            let content_type = resp.content_type().unwrap_or("").to_string();
                            Ok(PrefetchedModule {
                                code,
                                raw_bytes: resp.body,
                                final_url: resp.url.to_string(),
                                content_type,
                            })
                        }
                    }
                    Ok(resp) => Err(format!("Module {url} returned HTTP {}", resp.status)),
                    Err(e) => Err(format!("Module fetch failed ({url}): {e}")),
                },
                Err(e) => Err(format!("Invalid module URL {url}: {e}")),
            };
            (url, result)
        };
        fetch_futures.push(async move {
            let (url, result) = diting_net::progress::track_response_start(flag, fut).await;
            (k, url, result)
        });
    }

    let mut settled = vec![false; total];
    let mut out = HashMap::with_capacity(total);
    let mut cut = false;
    let mut async_only_since: Option<tokio::time::Instant> = None;
    {
        let mut stream = std::pin::pin!(futures::stream::iter(fetch_futures).buffer_unordered(48));
        loop {
            let now = tokio::time::Instant::now();
            let any_blocking_pending = (0..total).any(|k| blocking[k] && !settled[k]);
            if !any_blocking_pending {
                let since = *async_only_since.get_or_insert(now);
                if now.duration_since(since) >= async_grace {
                    break;
                }
            }
            if now >= script_deadline {
                let live = (0..total)
                    .any(|k| blocking[k] && !settled[k] && started[k].load(Ordering::Relaxed));
                if !live || now >= fetch_backstop {
                    cut = true;
                    break;
                }
            }
            match tokio::time::timeout(tokio::time::Duration::from_millis(50), stream.next()).await
            {
                Ok(Some((k, url, result))) => {
                    settled[k] = true;
                    handoff_preloads[k] = None;
                    if result.is_ok() {
                        arrivals_counter.note_script_arrival();
                    }
                    out.insert(url, result);
                }
                Ok(None) => break,
                Err(_) => {}
            }
        }
    }
    if cut {
        tracing::warn!(
            "execute_scripts: module fetch deadline reached after {}/{} bodies arrived; \
             arrived modules still execute on a fresh budget",
            out.len(),
            total
        );
    }
    let mut inflight_handoff = HashMap::new();
    for (k, entry) in handoff_preloads.into_iter().enumerate() {
        if let Some((url, handle)) = entry {
            // Hand off only live streams whose response headers already arrived
            // so hung/blackholed speculative preloads abort cleanly instead of
            // keeping active HTTP slots occupied.
            if !settled[k] && !out.contains_key(&url) && started[k].load(Ordering::Relaxed) {
                inflight_handoff.insert(
                    url.clone(),
                    handle.into_module_preload_handle(url, doc_url.clone()),
                );
            }
        }
    }
    (out, inflight_handoff)
}

fn contains_unsafe_nonce_marker(s: &str) -> bool {
    let low = s.to_ascii_lowercase();
    low.contains("<script") || low.contains("<style") || low.contains("<link")
}

fn open_tag_has_duplicate_or_unsafe_attr(open_attrs: &str) -> bool {
    if contains_unsafe_nonce_marker(open_attrs) {
        return true;
    }
    let bytes = open_attrs.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    let mut seen = std::collections::HashSet::new();
    while i < len {
        while i < len && (bytes[i].is_ascii_whitespace() || bytes[i] == b'/') {
            i += 1;
        }
        if i >= len {
            break;
        }
        let name_start = i;
        while i < len
            && !bytes[i].is_ascii_whitespace()
            && bytes[i] != b'='
            && bytes[i] != b'/'
            && bytes[i] != b'>'
        {
            i += 1;
        }
        if i > name_start {
            let name = open_attrs[name_start..i].to_ascii_lowercase();
            if !seen.insert(name) {
                return true;
            }
        }
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i < len && bytes[i] == b'=' {
            i += 1;
            while i < len && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < len && (bytes[i] == b'"' || bytes[i] == b'\'') {
                let q = bytes[i];
                i += 1;
                while i < len && bytes[i] != q {
                    i += 1;
                }
                if i < len {
                    i += 1;
                }
            } else {
                while i < len && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' {
                    i += 1;
                }
            }
        }
    }
    false
}

fn line_col_at(html: &str, byte_idx: usize) -> (u32, u32) {
    let mut line: u32 = 1;
    let mut col: u32 = 1;
    for &b in html.as_bytes().iter().take(byte_idx.min(html.len())) {
        if b == b'\n' {
            line += 1;
            col = 1;
        } else if b != b'\r' {
            col += 1;
        }
    }
    (line, col)
}

fn scan_raw_html_tags<'a>(html: &'a str, tag: &str) -> Vec<(&'a str, &'a str, u32, u32)> {
    let bytes = html.as_bytes();
    let len = bytes.len();
    let tlen = tag.len();
    let mut out = Vec::new();
    let mut i = 0;
    while i + tlen + 1 < len {
        if bytes[i] == b'<' {
            if bytes.get(i..i + 4) == Some(b"<!--") {
                if let Some(end_rel) = html[i + 4..].find("-->") {
                    i = i + 4 + end_rel + 3;
                    continue;
                }
                break;
            }
            if html[i + 1..]
                .get(..tlen)
                .is_some_and(|s| s.eq_ignore_ascii_case(tag))
            {
                let after = i + 1 + tlen;
                let sep = bytes.get(after).copied().unwrap_or(0);
                if sep == b'>' || sep == b'/' || sep.is_ascii_whitespace() {
                    let mut j = after;
                    let mut quote: u8 = 0;
                    while j < len {
                        let b = bytes[j];
                        if quote != 0 {
                            if b == quote {
                                quote = 0;
                            }
                        } else if b == b'"' || b == b'\'' {
                            quote = b;
                        } else if b == b'>' {
                            break;
                        }
                        j += 1;
                    }
                    if j < len {
                        let open_attrs = &html[after..j];
                        let body_start = j + 1;
                        let (line, col) = line_col_at(html, body_start);
                        // Find matching closing `</tag` (ASCII CI).
                        let mut k = body_start;
                        let mut close_pos = None;
                        while k + tlen + 2 <= len {
                            if bytes[k] == b'<'
                                && bytes[k + 1] == b'/'
                                && html[k + 2..]
                                    .get(..tlen)
                                    .is_some_and(|s| s.eq_ignore_ascii_case(tag))
                            {
                                let c_after = bytes.get(k + 2 + tlen).copied().unwrap_or(0);
                                if c_after == b'>' || c_after.is_ascii_whitespace() {
                                    close_pos = Some(k);
                                    break;
                                }
                            }
                            k += 1;
                        }
                        let body_end = close_pos.unwrap_or(len);
                        out.push((open_attrs, &html[body_start..body_end], line, col));
                        i = body_end;
                        continue;
                    }
                }
            }
        }
        i += 1;
    }
    out
}

fn normalize_newlines(s: &str) -> std::borrow::Cow<'_, str> {
    if s.contains('\r') {
        std::borrow::Cow::Owned(s.replace("\r\n", "\n").replace('\r', "\n"))
    } else {
        std::borrow::Cow::Borrowed(s)
    }
}

fn dom_node_has_unsafe_nonce_attr(dom: &DomTree, nid: u32) -> bool {
    let Some(node) = dom.get_node(diting_dom::NodeId(nid)) else {
        return false;
    };
    let Some(attrs) = node.attrs() else {
        return false;
    };
    attrs.iter().any(|a| {
        contains_unsafe_nonce_marker(a.name.local.as_ref())
            || contains_unsafe_nonce_marker(&a.value)
    })
}

pub(super) struct ClassicScriptSecurity<'a> {
    pub(super) nonce: Option<&'a str>,
    pub(super) integrity: Option<&'a str>,
    pub(super) crossorigin: Option<&'a str>,
}

impl Page {
    fn document_raw_html(&self) -> Option<String> {
        use base64::Engine as _;
        let req_id = self
            .network_events
            .iter()
            .rev()
            .find(|e| e.resource_type == "Document" && e.nav == self.navigation_epoch)
            .or_else(|| {
                self.network_events
                    .iter()
                    .rev()
                    .find(|e| e.resource_type == "Document")
            })
            .map(|e| e.request_id.as_str())?;
        let stored = self.response_bodies.get(req_id)?;
        if stored.base64_encoded {
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(&stored.body)
                .ok()?;
            Some(String::from_utf8_lossy(&bytes).into_owned())
        } else {
            Some(stored.body.clone())
        }
    }

    fn init_parser_style_positions(&mut self, raw_html: Option<&str>) {
        let Some(js) = &mut self.js else {
            return;
        };
        let mut map_entries = String::new();
        let mut styled_nids = String::new();
        if let Some((styles_str, styled_str)) = js.with_dom(|dom| {
            let mut m_entries = String::new();
            let mut s_nids = String::new();
            for nid in dom.descendants(dom.document()) {
                let Some(node) = dom.get_node(nid) else {
                    continue;
                };
                if node.get_attribute("style").is_some() {
                    if !s_nids.is_empty() {
                        s_nids.push(',');
                    }
                    s_nids.push_str(&nid.raw().to_string());
                }
            }
            if let Some(html) = raw_html {
                let raw_styles = scan_raw_html_tags(html, "style");
                if !raw_styles.is_empty() {
                    let dom_styles: Vec<(u32, String)> = dom
                        .descendants(dom.document())
                        .into_iter()
                        .filter_map(|nid| {
                            let node = dom.get_node(nid)?;
                            let el = node.as_element()?;
                            if !el.local.as_str().eq_ignore_ascii_case("style") {
                                return None;
                            }
                            Some((nid.raw(), dom.text_content(nid)))
                        })
                        .collect();
                    let mut used = vec![false; raw_styles.len()];
                    for (snid, stxt) in dom_styles {
                        let norm_txt = normalize_newlines(&stxt);
                        let pos = raw_styles
                            .iter()
                            .enumerate()
                            .find(|(ri, (_, body, _, _))| {
                                !used[*ri] && normalize_newlines(body) == norm_txt
                            })
                            .map(|(ri, (_, _, l, c))| {
                                used[ri] = true;
                                (*l, *c)
                            });
                        if let Some((l, c)) = pos {
                            if !m_entries.is_empty() {
                                m_entries.push(',');
                            }
                            m_entries.push_str(&format!("\"{snid}\":[{l},{c}]"));
                        }
                    }
                }
            }
            (m_entries, s_nids)
        }) {
            map_entries = styles_str;
            styled_nids = styled_str;
        }
        let init_js = format!(
            "if(!globalThis.__diting_parserStylePosInit){{\
               globalThis.__diting_parserStylePosInit=true;\
               globalThis.__diting_parserStylePos={{{map_entries}}};\
               globalThis.__diting_parserStyledNids=new Set([{styled_nids}]);\
               globalThis.__diting_flushCspViolations&&__diting_flushCspViolations();\
             }}"
        );
        let _ = js.execute_script("<csp-parser-init>", &init_js);
    }

    pub(super) fn fire_parser_script_event(&mut self, nid: u32, event_name: &str) {
        if let Some(js) = &mut self.js {
            let _ = js.execute_script(
                "<script-event>",
                &format!(
                    "globalThis.__diting_flushCspViolations&&__diting_flushCspViolations();\
                     globalThis.__fireParserScriptEvent&&__fireParserScriptEvent({nid},'{event_name}');"
                ),
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn run_classic_script_item(
        &mut self,
        idx: usize,
        is_external: bool,
        inline_code: &str,
        nid: u32,
        ceiling: i64,
        script_deadline_ms: u64,
        sec: ClassicScriptSecurity<'_>,
        fetched: &mut HashMap<usize, (String, String, diting_net::Response)>,
        intercept_ids: &HashMap<usize, String>,
    ) {
        let raw_html = self.document_raw_html();
        self.init_parser_style_positions(raw_html.as_deref());
        if ceiling > 0 || nid > 0 {
            if let Some(js) = &mut self.js {
                let sweep = if nid > 0 {
                    format!(
                        "globalThis.__diting_flushCspViolations&&__diting_flushCspViolations();\
                         globalThis.__diting_sweepParserCsp&&__diting_sweepParserCsp({nid});"
                    )
                } else {
                    String::new()
                };
                let set_ceil = if ceiling > 0 {
                    format!("globalThis.__parserScriptCeiling={ceiling};")
                } else {
                    String::new()
                };
                let _ = js.execute_script("<csp-parser-sweep>", &format!("{set_ceil}{sweep}"));
            }
        }
        if is_external {
            let empty_src_attr = self
                .js
                .as_ref()
                .and_then(|js| {
                    js.with_dom(|dom| {
                        dom.get_node(diting_dom::NodeId(nid)).is_some_and(|n| {
                            n.get_attribute("src").is_some_and(|s| s.trim().is_empty())
                        })
                    })
                })
                .unwrap_or(false);
            if empty_src_attr {
                self.fire_parser_script_event(nid, "error");
                return;
            }
            if let Some((url, mut code, mut resp)) = fetched.remove(&idx) {
                let accept_sig = sec
                    .integrity
                    .map(sri_extra::build_accept_signature_header)
                    .unwrap_or_default();
                if !accept_sig.is_empty()
                    && !resp
                        .request_headers
                        .keys()
                        .any(|k| k.eq_ignore_ascii_case("accept-signature"))
                {
                    if let Ok(parsed_url) = Url::parse(&url) {
                        let asig = accept_sig.clone();
                        let refetched = std::thread::spawn(move || {
                            let rt = tokio::runtime::Builder::new_current_thread()
                                .enable_all()
                                .build()
                                .ok()?;
                            rt.block_on(async move {
                                let client = diting_net::wire::Client::builder()
                                    .no_proxy()
                                    .tls_cert_verification(false)
                                    .build()
                                    .ok()?;
                                let r = client
                                    .get(parsed_url.as_str())
                                    .header("Accept-Signature", asig.as_str())
                                    .send()
                                    .await
                                    .ok()?;
                                let status = r.status().as_u16();
                                let final_url =
                                    Url::parse(&r.uri().to_string()).unwrap_or(parsed_url);
                                let headers = diting_net::collect_response_headers(r.headers());
                                let body: Vec<u8> = r.bytes().await.ok()?.to_vec();
                                Some((status, final_url, headers, body))
                            })
                        })
                        .join()
                        .ok()
                        .flatten();
                        if let Some((status, final_url, headers, body)) = refetched {
                            code = diting_net::decode_non_html(
                                &body,
                                headers.get("content-type").map(String::as_str),
                            );
                            resp.status = status;
                            resp.url = final_url;
                            resp.headers = headers;
                            resp.body = body;
                            resp.request_headers
                                .insert("accept-signature".to_string(), accept_sig);
                        }
                    }
                }
                tracing::info!("Executing script ({} bytes): {}", code.len(), url);
                let row_id = self.record_network_event_with_body(
                    &url,
                    "GET",
                    "Script",
                    resp.status,
                    &resp.headers,
                    &resp.request_headers,
                    &resp.body,
                );
                if resp.from_cache {
                    self.mark_last_network_event_from_cache();
                }
                if let Some(pre) = intercept_ids.get(&idx) {
                    self.rekey_network_row(&row_id, pre);
                }
                if !(200..=299).contains(&resp.status) {
                    tracing::warn!(
                        "Skipping external script {} with HTTP status {}",
                        url,
                        resp.status
                    );
                    self.fire_parser_script_event(nid, "error");
                    return;
                }
                if sec.nonce.is_some() {
                    let non_nonceable = self
                        .js
                        .as_ref()
                        .and_then(|js| {
                            js.with_dom(|dom| {
                                if dom_node_has_unsafe_nonce_attr(dom, nid) {
                                    return true;
                                }
                                let raw_src = dom
                                    .get_node(diting_dom::NodeId(nid))
                                    .and_then(|n| n.get_attribute("src").map(str::to_string))
                                    .unwrap_or_default();
                                if let Some(html) = raw_html.as_deref() {
                                    for (open_attrs, _, _, _) in scan_raw_html_tags(html, "script")
                                    {
                                        if !raw_src.is_empty()
                                            && open_attrs.contains(raw_src.as_str())
                                            && open_tag_has_duplicate_or_unsafe_attr(open_attrs)
                                        {
                                            return true;
                                        }
                                    }
                                }
                                false
                            })
                        })
                        .unwrap_or(false);
                    if non_nonceable {
                        let allowed_without_nonce = Url::parse(&url).ok().is_none_or(|pu| {
                            self.js
                                .as_ref()
                                .is_none_or(|js| js.csp_allows_external_script(&pu, None))
                        });
                        if !allowed_without_nonce {
                            tracing::warn!(
                                "Blocked non-nonceable external script {} [nid {}] by CSP",
                                url,
                                nid
                            );
                            self.fire_parser_script_event(nid, "error");
                            return;
                        }
                    }
                }
                if !resp.redirected_from.is_empty() {
                    let allowed = self.js.as_ref().is_none_or(|js| {
                        resp.redirected_from
                            .iter()
                            .skip(1)
                            .all(|hop| js.csp_allows_external_script_redirect(hop, sec.nonce))
                            && js.csp_allows_external_script_redirect(&resp.url, sec.nonce)
                    });
                    if !allowed {
                        tracing::warn!(
                            "Blocked redirected external script {} -> {} by CSP",
                            url,
                            resp.url
                        );
                        self.fire_parser_script_event(nid, "error");
                        return;
                    }
                }
                if let Err(reason) = subresource_passes_corp_and_sri(
                    &resp,
                    self.url.as_ref(),
                    sec.crossorigin,
                    sec.integrity,
                ) {
                    tracing::warn!("Blocked external script {} ({})", url, reason);
                    self.fire_parser_script_event(nid, "error");
                    return;
                }
                if let Some(js) = &mut self.js {
                    js.set_current_script(nid);
                    let _ = js.execute_script(
                        "<current-script>",
                        &format!("globalThis.__parserScriptCeiling={ceiling};"),
                    );
                    let script_t0 = std::time::Instant::now();
                    if let Err(e) = js.execute_script_guarded(&url, &code) {
                        tracing::warn!("Script error ({}): {}", url, e);
                        let msg = e.strip_prefix("JS error: ").unwrap_or(&e);
                        if let (Ok(m), Ok(s)) = (
                            serde_json::to_string(msg),
                            serde_json::to_string(url.as_str()),
                        ) {
                            let _ = js.execute_script(
                                "<window-error>",
                                &format!("globalThis.__diting_reportUncaught({m}, {s}, 0, null);"),
                            );
                        }
                    }
                    let exec_ms = script_t0.elapsed().as_millis();
                    if exec_ms >= 100 {
                        tracing::warn!(
                            "slow script: {url} took {exec_ms}ms (classic budget {script_deadline_ms}ms)"
                        );
                    }
                    js.set_current_script(0);
                }
                self.fire_parser_script_event(nid, "load");
            } else {
                self.fire_parser_script_event(nid, "error");
            }
        } else if !inline_code.is_empty() {
            let doc_url = self.url_string();
            if let Some(js) = &mut self.js {
                let norm_code = normalize_newlines(inline_code);
                let occ_idx = js
                    .with_dom(|dom| {
                        let mut count = 0usize;
                        for cand in dom.descendants(dom.document()) {
                            if cand.raw() == nid {
                                break;
                            }
                            let Some(node) = dom.get_node(cand) else {
                                continue;
                            };
                            let Some(el) = node.as_element() else {
                                continue;
                            };
                            if el.local.as_str().eq_ignore_ascii_case("script")
                                && node.get_attribute("src").is_none()
                                && normalize_newlines(&dom.text_content(cand)) == norm_code
                            {
                                count += 1;
                            }
                        }
                        count
                    })
                    .unwrap_or(0);
                let html_match = raw_html.as_deref().and_then(|html| {
                    let mut seen = 0usize;
                    for (open_attrs, body, line, col) in scan_raw_html_tags(html, "script") {
                        if normalize_newlines(body) == norm_code {
                            if seen == occ_idx {
                                return Some((
                                    open_tag_has_duplicate_or_unsafe_attr(open_attrs),
                                    line,
                                    col,
                                ));
                            }
                            seen += 1;
                        }
                    }
                    None
                });
                let (tag_non_nonceable, html_line, html_col) = html_match.unwrap_or((false, 0, 0));
                let dom_non_nonceable = js
                    .with_dom(|dom| dom_node_has_unsafe_nonce_attr(dom, nid))
                    .unwrap_or(false);
                let eff_nonce = if tag_non_nonceable || dom_non_nonceable {
                    None
                } else {
                    sec.nonce
                };
                if !js.csp_allows_inline_script(inline_code, eff_nonce) {
                    tracing::info!("Blocked inline script [nid {}] by CSP", nid);
                    let _ = js.execute_script(
                        "<csp-flush>",
                        &format!(
                            "globalThis.__diting_flushCspViolations&&__diting_flushCspViolations({nid},{html_line},{html_col});"
                        ),
                    );
                    return;
                }
                let _ = js.execute_script(
                    "<csp-flush>",
                    &format!(
                        "globalThis.__diting_flushCspViolations&&__diting_flushCspViolations({nid},{html_line},{html_col});"
                    ),
                );
                let (sig_attr, dom_integrity) = js
                    .with_dom(|dom| {
                        let node = dom.get_node(diting_dom::NodeId(nid))?;
                        Some((
                            node.get_attribute("signature").map(str::to_string),
                            node.get_attribute("integrity").map(str::to_string),
                        ))
                    })
                    .flatten()
                    .unwrap_or((None, None));
                let eff_integrity = sec.integrity.or(dom_integrity.as_deref());
                if !verify_inline_ed25519_signatures(
                    js,
                    inline_code,
                    sig_attr.as_deref(),
                    eff_integrity,
                ) {
                    tracing::warn!(
                        "Blocked inline script [nid {}] by Ed25519 signature integrity check",
                        nid
                    );
                    return;
                }
                tracing::info!(
                    "Executing inline script ({} bytes) [nid {}]",
                    inline_code.len(),
                    nid
                );
                js.set_current_script(nid);
                let _ = js.execute_script(
                    "<current-script>",
                    &format!("globalThis.__parserScriptCeiling={ceiling};"),
                );
                let inline_t0 = std::time::Instant::now();
                let exec_source: std::borrow::Cow<'_, str> = if html_line > 1
                    || (html_line == 1
                        && html_col > 1
                        && !inline_code.starts_with('\n')
                        && !inline_code.starts_with('\r'))
                {
                    let mut buf = String::with_capacity(
                        inline_code.len() + html_line as usize + html_col as usize,
                    );
                    for _ in 1..html_line {
                        buf.push('\n');
                    }
                    if !inline_code.starts_with('\n') && !inline_code.starts_with('\r') {
                        for _ in 1..html_col {
                            buf.push(' ');
                        }
                    }
                    buf.push_str(inline_code);
                    std::borrow::Cow::Owned(buf)
                } else {
                    std::borrow::Cow::Borrowed(inline_code)
                };
                let pushed_nonce = eff_nonce.filter(|n| !n.is_empty());
                let script_name_buf;
                let exec_name = if let Some(n) = pushed_nonce {
                    script_name_buf = format!("{doc_url}#inline-{nid}");
                    if let (Ok(bj), Ok(nj), Ok(rj), Ok(pj)) = (
                        serde_json::to_string(doc_url.as_str()),
                        serde_json::to_string(n),
                        serde_json::to_string(script_name_buf.as_str()),
                        serde_json::to_string(&format!("{doc_url}\0{n}")),
                    ) {
                        let _ = js.execute_script(
                            "<script-ctx>",
                            &format!(
                                "globalThis._OPS&&(_OPS.op_dom('script_ctx_push',{bj},{nj}),\
                                 _OPS.op_dom('script_ctx_reg',{rj},{pj}));"
                            ),
                        );
                    }
                    script_name_buf.as_str()
                } else {
                    "<inline>"
                };
                if let Err(e) = js.execute_script_guarded(exec_name, &exec_source) {
                    tracing::warn!("Inline script error: {}", e);
                    let msg = e.strip_prefix("JS error: ").unwrap_or(&e);
                    if let (Ok(m), Ok(s)) = (
                        serde_json::to_string(msg),
                        serde_json::to_string(doc_url.as_str()),
                    ) {
                        let _ = js.execute_script(
                            "<window-error>",
                            &format!("globalThis.__diting_reportUncaught({m}, {s}, 0, null);"),
                        );
                    }
                }
                if pushed_nonce.is_some() {
                    let _ = js.execute_script(
                        "<script-ctx>",
                        "globalThis._OPS&&_OPS.op_dom('script_ctx_pop','','');",
                    );
                }
                let inline_ms = inline_t0.elapsed().as_millis();
                if inline_ms >= 100 {
                    tracing::warn!(
                        "slow inline script [nid {}] took {inline_ms}ms (classic budget {script_deadline_ms}ms)",
                        nid
                    );
                }
                js.set_current_script(0);
            }
        }
    }
}

#[cfg(test)]
mod round43_tests {
    use super::*;

    fn mk_resp(
        url: &str,
        headers: &[(&str, &str)],
        redirected_from: &[&str],
    ) -> diting_net::Response {
        diting_net::Response {
            url: Url::parse(url).unwrap(),
            status: 200,
            headers: headers
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            body: b"console.log(1);".to_vec(),
            redirected_from: redirected_from
                .iter()
                .map(|u| Url::parse(u).unwrap())
                .collect(),
            redirect_hops: Vec::new(),
            request_headers: HashMap::new(),
            from_cache: false,
            via_proxy: false,
        }
    }

    #[test]
    fn round43_opaque_origin_and_cross_origin_redirect_enforce_corp_and_cors() {
        let data_doc = Url::parse("data:text/html,hi").unwrap();
        let same_origin_doc = Url::parse("https://a.example/page").unwrap();

        // 1. Opaque `data:` document must NOT bypass CORP: same-origin or same-site.
        let corp_resp = mk_resp(
            "https://victim.example/s.js",
            &[("cross-origin-resource-policy", "same-origin")],
            &[],
        );
        assert!(subresource_passes_corp_and_sri(&corp_resp, Some(&data_doc), None, None).is_err());

        // 2. Opaque `data:` document with `crossorigin` requires ACAO (`*` or `null`).
        let no_acao = mk_resp("https://victim.example/s.js", &[], &[]);
        assert!(subresource_passes_corp_and_sri(
            &no_acao,
            Some(&data_doc),
            Some("anonymous"),
            None
        )
        .is_err());
        let star_acao = mk_resp(
            "https://victim.example/s.js",
            &[("access-control-allow-origin", "*")],
            &[],
        );
        assert!(subresource_passes_corp_and_sri(
            &star_acao,
            Some(&data_doc),
            Some("anonymous"),
            None
        )
        .is_ok());

        // 3. Same-origin final URL that redirected through a cross-origin hop must still
        //    enforce CORS (`crossorigin` attribute present).
        let bounced = mk_resp(
            "https://a.example/final.js",
            &[],
            &["https://a.example/start", "https://b.example/hop"],
        );
        assert!(subresource_passes_corp_and_sri(
            &bounced,
            Some(&same_origin_doc),
            Some("anonymous"),
            None
        )
        .is_err());

        // 4. Case-insensitive `DATA:` URI decoding.
        assert_eq!(
            super::super::load::decode_data_uri("DATA:text/css;base64,Ym9keXt9").as_deref(),
            Some(b"body{}".as_slice())
        );
    }

    #[test]
    fn unencoded_digest_and_ed25519_token_parsing() {
        use base64::Engine as _;
        use sha2::Digest as _;

        let body = b"window.hello = `world`;";
        let good_sha256 =
            base64::engine::general_purpose::STANDARD.encode(sha2::Sha256::digest(body));
        let bad_sha256 = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";

        let mut ok_hdrs = HashMap::new();
        ok_hdrs.insert(
            "unencoded-digest".to_string(),
            format!("sha-256=:{good_sha256}:"),
        );
        assert!(sri_extra::verify_unencoded_digest_headers(&ok_hdrs, body).is_ok());

        let mut bad_hdrs = HashMap::new();
        bad_hdrs.insert(
            "Unencoded-Digest".to_string(),
            format!("sha-256=:{bad_sha256}:"),
        );
        assert!(sri_extra::verify_unencoded_digest_headers(&bad_hdrs, body).is_err());

        // Mixed good + bad overwrites / rejects.
        let mut mixed_hdrs = HashMap::new();
        mixed_hdrs.insert(
            "unencoded-digest".to_string(),
            format!("sha-256=:{good_sha256}:, sha-256=:{bad_sha256}:"),
        );
        assert!(sri_extra::verify_unencoded_digest_headers(&mixed_hdrs, body).is_err());

        // Unknown algorithm is ignored.
        let mut unknown_hdrs = HashMap::new();
        unknown_hdrs.insert("unencoded-digest".to_string(), "md5=:AAAA:".to_string());
        assert!(sri_extra::verify_unencoded_digest_headers(&unknown_hdrs, body).is_ok());

        // Ed25519 token parser extracts valid 32-byte keys and 64-byte signatures only.
        assert!(parse_ed25519_tokens("invalid-signature", 64).is_empty());
        let pks = parse_ed25519_tokens(
            "ed25519-JrQLj5P/89iXES9+vFgrIy29clF9CC/oPPsw3c5D0bs= invalid",
            32,
        );
        assert_eq!(pks.len(), 1);
        assert_eq!(pks[0].len(), 32);
        let sigs = parse_ed25519_tokens(
            "ed25519-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA== \
             ed25519-4OPrZjK+XVtbLqLcus3k15FOxZIbgASmUGSuNjZcD7YPxI44o/MlZlE34sh1aSSGfpe8/TxYrePEUj0cQ0vaBg==",
            64,
        );
        assert_eq!(sigs.len(), 2);
        assert_eq!(sigs[0].len(), 64);
        assert_eq!(sigs[1].len(), 64);
    }
}
