//! Top-level Worker script resolution (`blob:`, `data:`, `http(s):`) and
//! synchronous `importScripts` helper (`v0.15.0`).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

const MAX_SYNC_IMPORT_THREADS: usize = 16;
static ACTIVE_SYNC_IMPORT_THREADS: AtomicUsize = AtomicUsize::new(0);

struct SyncImportThreadGuard;

impl SyncImportThreadGuard {
    fn try_acquire() -> Option<Self> {
        ACTIVE_SYNC_IMPORT_THREADS
            .try_update(Ordering::AcqRel, Ordering::Acquire, |cur| {
                (cur < MAX_SYNC_IMPORT_THREADS).then_some(cur + 1)
            })
            .ok()
            .map(|_| Self)
    }
}

impl Drop for SyncImportThreadGuard {
    fn drop(&mut self) {
        ACTIVE_SYNC_IMPORT_THREADS.fetch_sub(1, Ordering::AcqRel);
    }
}

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use diting_net::ResourceType;
use diting_webidl::webidl::worker_runtime::SyncImportFetcher;
use diting_webidl::worker_bridge::{WorkerSpawnSpec, WorkerTopScriptTiming};

use crate::module_loader::is_javascript_mime_essence;
use crate::ops::{
    INTERCEPT_RESOLUTION_TIMEOUT_MS, InterceptResolution, InterceptedRequest, JsNetworkEvent,
    StoredNetworkResponseBody, fetch_body_byte_limit, validate_fetch_url,
};
use crate::worker_thread::{JsWorkerSupervisor, JsWorkerSupervisorHandle, ParentEnvSnapshot};

pub(crate) struct ResolvedTopScript {
    pub code: String,
    pub effective_url: String,
    pub resp_csp: Option<String>,
    pub resp_csp_report_only: Option<String>,
    pub resp_reporting_endpoints: Option<String>,
    pub resp_report_to: Option<String>,
    pub resp_referrer_policy: Option<String>,
    pub resp_coep: Option<String>,
    pub timing: Option<WorkerTopScriptTiming>,
}

fn preserve_redirect_fragment(requested_url: &str, final_url: &str) -> String {
    if final_url.contains('#') {
        return final_url.to_string();
    }
    if let Some(hash_idx) = requested_url.find('#') {
        let mut combined = final_url.to_string();
        combined.push_str(&requested_url[hash_idx..]);
        return combined;
    }
    final_url.to_string()
}

fn is_url_blocked(url: &str, patterns: &[String]) -> bool {
    if patterns.is_empty() {
        return false;
    }
    patterns.iter().any(|pat| {
        !pat.is_empty()
            && (pat == "*" || url.contains(pat.as_str()) || crate::ops::glob_match(pat, url))
    })
}

fn header_ci(headers: &HashMap<String, String>, key: &str) -> Option<String> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(key))
        .map(|(_, v)| v.clone())
        .filter(|v| !v.trim().is_empty())
}

fn has_nosniff(headers: &HashMap<String, String>) -> bool {
    header_ci(headers, "x-content-type-options").is_some_and(|v| {
        v.split(',')
            .any(|p| p.trim().eq_ignore_ascii_case("nosniff"))
    })
}

/// WHATWG HTML §10.2.5: decode classic/module worker script bytes strictly as
/// UTF-8 (stripping only a leading UTF-8 BOM `EF BB BF`, never sniffing UTF-16
/// BOMs into valid JS text).
fn decode_worker_script_utf8(bytes: &[u8]) -> String {
    let body = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    String::from_utf8_lossy(body).into_owned()
}

fn ensure_same_origin(caller_origin: Option<&str>, candidate_url: &str) -> Result<(), String> {
    let Some(co) = caller_origin.filter(|s| !s.is_empty()) else {
        return Ok(());
    };
    if co == "null" {
        return Err("Opaque caller origin cannot load HTTP(S) DedicatedWorker".to_string());
    }
    let cand_origin = url::Url::parse(candidate_url)
        .map_err(|e| format!("Invalid worker redirect URL: {e}"))?
        .origin()
        .ascii_serialization();
    if cand_origin != co {
        return Err(format!(
            "Cross-origin DedicatedWorker script blocked ({cand_origin} != {co})"
        ));
    }
    Ok(())
}

pub(crate) fn format_worker_req_cdp_event(
    wid: &str,
    request_id: &str,
    req_url: &str,
    method: &str,
    resource_type: &str,
) -> String {
    format!(
        "\0__diting_cdp_ev__:{{\"method\":\"__diting_worker_req\",\"params\":{{\"wid\":{},\"requestId\":{},\"url\":{},\"method\":{},\"type\":{}}}}}",
        serde_json::to_string(wid).unwrap_or_else(|_| "\"\"".into()),
        serde_json::to_string(request_id).unwrap_or_else(|_| "\"\"".into()),
        serde_json::to_string(req_url).unwrap_or_else(|_| "\"\"".into()),
        serde_json::to_string(method).unwrap_or_else(|_| "\"GET\"".into()),
        serde_json::to_string(resource_type).unwrap_or_else(|_| "\"Fetch\"".into()),
    )
}

#[allow(clippy::too_many_arguments)]
fn record_worker_script_telemetry(
    sup: &JsWorkerSupervisor,
    wid: &str,
    req_seq: u64,
    req_url: &str,
    final_url: &str,
    status: u16,
    resp_headers: HashMap<String, String>,
    body_bytes: &[u8],
    started: f64,
    error: Option<String>,
) {
    let request_id = format!("fetch-{req_seq}");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64();
    let mut req_headers = HashMap::new();
    req_headers.insert("__diting_worker_wid".to_string(), wid.to_string());

    let cdp_req = format_worker_req_cdp_event(wid, &request_id, req_url, "GET", "Script");

    let ct = header_ci(&resp_headers, "content-type");
    let (decoded_body, base64_encoded) =
        match diting_net::decode_devtools_body(body_bytes, ct.as_deref()) {
            Some(text) => (text, false),
            None => (BASE64.encode(body_bytes), true),
        };
    let ev = JsNetworkEvent {
        request_id: request_id.clone(),
        url: req_url.to_string(),
        method: "GET".to_string(),
        status,
        response_headers: resp_headers,
        request_headers: req_headers,
        body_size: body_bytes.len(),
        timestamp: now,
        error,
        failure: None,
        final_url: final_url.to_string(),
        redirects: Vec::new(),
        started,
        post_data: None,
    };

    sup.record_script_network_event(
        cdp_req,
        ev,
        (status > 0).then_some((
            request_id,
            StoredNetworkResponseBody {
                body: decoded_body,
                base64_encoded,
            },
        )),
    );
}

pub(crate) struct WorkerRedirectCsp {
    csp: crate::security::CspPolicyList,
    doc_url: Option<url::Url>,
    doc_url_s: String,
    doc_ref_s: String,
    parent_wid: Option<String>,
    parent_waker: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl WorkerRedirectCsp {
    fn from_spec(spec: &WorkerSpawnSpec) -> Option<Self> {
        if spec.creator_csp.is_empty() && spec.creator_csp_ro.is_empty() {
            return None;
        }
        let mut csp = crate::security::CspPolicyList::default();
        if !spec.creator_csp.is_empty() {
            csp.add_header_value(&spec.creator_csp);
        }
        if !spec.creator_csp_ro.is_empty() {
            csp.add_report_only_header_value(&spec.creator_csp_ro);
        }
        csp.set_reporting_headers(
            spec.creator_reporting_endpoints.clone(),
            spec.creator_report_to.clone(),
        );
        if csp.is_empty() {
            return None;
        }
        Some(Self {
            csp,
            doc_url: url::Url::parse(&spec.parent_href).ok(),
            doc_url_s: spec.parent_href.clone(),
            doc_ref_s: spec.creator_referrer.clone(),
            parent_wid: spec.parent_wid.clone(),
            parent_waker: spec.parent_waker.clone(),
        })
    }

    fn check_redirect_target(
        &mut self,
        sup: &JsWorkerSupervisor,
        candidate_url: &str,
    ) -> Result<(), String> {
        let Ok(u) = url::Url::parse(candidate_url) else {
            return Err("Blocked by Content-Security-Policy (worker-src)".to_string());
        };
        let ctx = crate::security::ViolationCtx::simple(
            self.doc_url.as_ref(),
            &self.doc_url_s,
            &self.doc_ref_s,
        );
        let allowed = self.csp.check_url_and_record(ctx, "worker", &u, None, true);
        let vs = self.csp.take_violations();
        if !vs.is_empty() {
            if let Some(ref pwid) = self.parent_wid {
                sup.push_nested_csp_violations(pwid, vs);
            } else {
                sup.push_creator_csp_violations(vs);
            }
            if let Some(ref w) = self.parent_waker {
                w();
            }
        }
        if !allowed {
            return Err("Blocked by Content-Security-Policy (worker-src)".to_string());
        }
        Ok(())
    }
}

#[allow(clippy::too_many_arguments)] // worker script fetch carries spec/telemetry/CSP plumbing
pub(crate) async fn fetch_worker_http_script(
    sup: &JsWorkerSupervisor,
    env: &ParentEnvSnapshot,
    wid: &str,
    req_url: &str,
    referrer: &str,
    referrer_policy: &str,
    require_js_mime_strict: bool,
    credentials: &str,
    same_origin_caller: Option<&str>,
    corp_initiator: Option<&str>,
    worker_seq_base: u64,
    seq_counter: &AtomicU64,
    out_timing: Option<&mut Option<WorkerTopScriptTiming>>,
    mut redirect_csp: Option<&mut WorkerRedirectCsp>,
) -> Result<ResolvedTopScript, String> {
    let parsed = url::Url::parse(req_url).map_err(|e| format!("Invalid worker URL: {e}"))?;
    validate_fetch_url(&parsed)?;
    ensure_same_origin(same_origin_caller, parsed.as_str())?;
    if is_url_blocked(parsed.as_str(), &env.blocked_urls)
        || is_url_blocked(req_url, &env.blocked_urls)
    {
        return Err("Blocked by URL blocklist".to_string());
    }

    let started = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64();
    let req_seq = worker_seq_base + seq_counter.fetch_add(1, Ordering::Relaxed);

    let mut effective_req_url = req_url.to_string();
    if env.intercept_enabled
        && let Some(ref tx) = env.intercept_tx
    {
        let (res_tx, res_rx) = tokio::sync::oneshot::channel();
        let mut ireq_headers = HashMap::new();
        ireq_headers.insert("__diting_worker_wid".to_string(), wid.to_string());
        let timeout_ms = INTERCEPT_RESOLUTION_TIMEOUT_MS.load(Ordering::Relaxed);
        let ireq = InterceptedRequest {
            url: req_url.to_string(),
            method: "GET".to_string(),
            headers: ireq_headers,
            post_data: None,
            resource_type: "Script".to_string(),
            request_id: format!("fetch-{req_seq}"),
            initial_url: Some(req_url.to_string()),
            redirect_hops: Vec::new(),
            response_status: None,
            response_headers: None,
            response_body: None,
            resolver: res_tx,
        };
        if tx.try_send(ireq).is_ok()
            && let Ok(Ok(resolution)) =
                tokio::time::timeout(Duration::from_millis(timeout_ms), res_rx).await
        {
            match resolution {
                InterceptResolution::Fail { reason } => {
                    let err_msg = format!("Intercepted and failed: {reason:?}");
                    record_worker_script_telemetry(
                        sup,
                        wid,
                        req_seq,
                        req_url,
                        req_url,
                        0,
                        HashMap::new(),
                        &[],
                        started,
                        Some(err_msg.clone()),
                    );
                    return Err(err_msg);
                }
                InterceptResolution::Fulfill {
                    status,
                    headers,
                    body,
                } => {
                    let hdr_map: HashMap<String, String> = headers
                        .into_iter()
                        .map(|(k, v)| (k.to_ascii_lowercase(), v))
                        .collect();
                    record_worker_script_telemetry(
                        sup,
                        wid,
                        req_seq,
                        req_url,
                        req_url,
                        status,
                        hdr_map.clone(),
                        &body,
                        started,
                        None,
                    );
                    if !(200..300).contains(&status) {
                        return Err(format!("Worker script HTTP {status}"));
                    }
                    if let Some(init_orig) = corp_initiator.filter(|s| !s.is_empty())
                        && let Ok(fu) = url::Url::parse(req_url)
                    {
                        crate::security::check_corp_headers(&hdr_map, init_orig, &fu)?;
                    }
                    let ct = header_ci(&hdr_map, "content-type").unwrap_or_default();
                    let nosniff = has_nosniff(&hdr_map);
                    if require_js_mime_strict {
                        if !is_javascript_mime_essence(&ct) {
                            return Err(format!("Invalid module worker MIME: {ct}"));
                        }
                    } else if (!ct.trim().is_empty() && !is_javascript_mime_essence(&ct))
                        || (nosniff && !is_javascript_mime_essence(&ct))
                    {
                        return Err(format!("Invalid worker script MIME: {ct}"));
                    }
                    let code = decode_worker_script_utf8(&body);
                    return Ok(ResolvedTopScript {
                        code,
                        effective_url: req_url.to_string(),
                        resp_csp: header_ci(&hdr_map, "content-security-policy"),
                        resp_csp_report_only: header_ci(
                            &hdr_map,
                            "content-security-policy-report-only",
                        ),
                        resp_reporting_endpoints: header_ci(&hdr_map, "reporting-endpoints"),
                        resp_report_to: header_ci(&hdr_map, "report-to"),
                        resp_referrer_policy: header_ci(&hdr_map, "referrer-policy"),
                        resp_coep: header_ci(&hdr_map, "cross-origin-embedder-policy"),
                        timing: None,
                    });
                }
                InterceptResolution::Continue { url, .. } => {
                    if let Some(u) = url.filter(|s| !s.is_empty()) {
                        effective_req_url = u;
                    }
                }
                InterceptResolution::Auth { .. } => {}
            }
        }
    }

    let target_url = url::Url::parse(&effective_req_url)
        .map_err(|e| format!("Invalid redirected worker URL: {e}"))?;
    if let Some(hc) = env.http_client.as_ref().filter(|hc| hc.is_offline())
        && target_url.scheme() != "file"
        && target_url.scheme() != "data"
    {
        hc.record_sandbox_violation(format!(
            "sandbox: blocked offline worker script request to {target_url}"
        ));
        return Err("net::ERR_INTERNET_DISCONNECTED".to_string());
    }
    validate_fetch_url(&target_url)?;
    ensure_same_origin(same_origin_caller, target_url.as_str())?;
    if is_url_blocked(target_url.as_str(), &env.blocked_urls)
        || is_url_blocked(&effective_req_url, &env.blocked_urls)
    {
        return Err("Blocked by URL blocklist".to_string());
    }
    let limit = fetch_body_byte_limit();

    let start_epoch_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64() * 1000.0)
        .unwrap_or(0.0);
    let started_mono = std::time::Instant::now();
    let eff_referrer = if referrer.is_empty() {
        String::new()
    } else if let Ok(ref_u) = url::Url::parse(referrer) {
        crate::ops::fetch_referer(referrer_policy, "about:client", &ref_u, &target_url)
    } else if referrer_policy.eq_ignore_ascii_case("no-referrer") {
        String::new()
    } else {
        referrer.to_string()
    };
    let send_cookies = credentials != "omit";
    let (status, raw_final_url, hdr_map, body_bytes, from_cache, next_hop_proto) = if let Some(hc) =
        env.http_client.as_ref().filter(|_| send_cookies)
    {
        let fresh_client = hc.clone_fresh_pool();
        let res_type = if require_js_mime_strict {
            ResourceType::ModuleScript
        } else {
            ResourceType::Script
        };
        let resp = fresh_client
            .fetch_with_callbacks(
                &target_url,
                env.callbacks.as_deref(),
                res_type,
                (!eff_referrer.is_empty()).then_some(eff_referrer.as_str()),
            )
            .await
            .map_err(|e| {
                let msg = format!("Worker script fetch failed: {e}");
                record_worker_script_telemetry(
                    sup,
                    wid,
                    req_seq,
                    req_url,
                    &effective_req_url,
                    0,
                    HashMap::new(),
                    &[],
                    started,
                    Some(msg.clone()),
                );
                msg
            })?;
        for prev_u in &resp.redirected_from {
            ensure_same_origin(same_origin_caller, prev_u.as_str())?;
            if is_url_blocked(prev_u.as_str(), &env.blocked_urls) {
                return Err("Blocked by URL blocklist".to_string());
            }
        }
        for hop in &resp.redirect_hops {
            if let Some(rcsp) = redirect_csp.as_deref_mut() {
                rcsp.check_redirect_target(sup, &hop.url)?;
            }
            ensure_same_origin(same_origin_caller, &hop.url)?;
            if is_url_blocked(&hop.url, &env.blocked_urls) {
                return Err("Blocked by URL blocklist".to_string());
            }
        }
        let was_redirected = !resp.redirected_from.is_empty()
            || !resp.redirect_hops.is_empty()
            || resp.url.as_str() != target_url.as_str();
        if was_redirected
            && let Some(rcsp) = redirect_csp.as_deref_mut()
            && !resp
                .redirect_hops
                .last()
                .is_some_and(|h| h.url == resp.url.as_str())
        {
            rcsp.check_redirect_target(sup, resp.url.as_str())?;
        }
        ensure_same_origin(same_origin_caller, resp.url.as_str())?;
        if is_url_blocked(resp.url.as_str(), &env.blocked_urls) {
            return Err("Blocked by URL blocklist".to_string());
        }
        let mut hmap = HashMap::with_capacity(resp.headers.len());
        for (k, v) in &resp.headers {
            let lk = k.to_ascii_lowercase();
            hmap.entry(lk)
                .and_modify(|existing: &mut String| {
                    existing.push_str(", ");
                    existing.push_str(v);
                })
                .or_insert_with(|| v.clone());
        }
        (
            resp.status,
            resp.url.to_string(),
            hmap,
            resp.body.to_vec(),
            resp.from_cache,
            "http/1.1".to_string(),
        )
    } else {
        let mut cur_url = target_url;
        let mut hop_idx = 0usize;
        let mut ever_crossed_site = false;
        let parsed_ref = url::Url::parse(referrer).ok();
        loop {
            let client =
                crate::ops::select_vetted_fallback_client(&cur_url, env.proxy_url.as_deref())
                    .await?;
            let mut req_builder = client
                .get(cur_url.as_str())
                .header("Accept", "application/javascript, text/javascript, */*");
            let hop_ref = parsed_ref
                .as_ref()
                .map(|du| crate::ops::fetch_referer(referrer_policy, "about:client", du, &cur_url))
                .unwrap_or_default();
            if !hop_ref.is_empty() {
                req_builder = req_builder.header("Referer", hop_ref);
            }
            let hop_cross_site = parsed_ref
                .as_ref()
                .map(|init| !diting_net::site::is_same_site(init, &cur_url))
                .unwrap_or(true);
            if hop_cross_site {
                ever_crossed_site = true;
            }
            if send_cookies && let Some(ref jar) = env.cookie_jar {
                let send_ctx = diting_net::cookies::SendContext::subresource(ever_crossed_site);
                let cookie_hdr = jar.get_cookie_header_for(&cur_url, &send_ctx);
                if let Some(cookie_val) = diting_net::cookies::cookie_header_value(&cookie_hdr) {
                    req_builder = req_builder.header("Cookie", cookie_val);
                }
            }
            let mut resp = req_builder.send().await.map_err(|e| {
                let msg = format!("Worker script fetch failed: {e}");
                record_worker_script_telemetry(
                    sup,
                    wid,
                    req_seq,
                    req_url,
                    cur_url.as_str(),
                    0,
                    HashMap::new(),
                    &[],
                    started,
                    Some(msg.clone()),
                );
                msg
            })?;
            let status = resp.status().as_u16();
            if diting_net::is_redirect_status(status)
                && let Some(loc_str) = resp
                    .headers()
                    .get(diting_net::wire::header::LOCATION)
                    .and_then(|v| v.to_str().ok())
            {
                hop_idx += 1;
                if hop_idx > 20 {
                    return Err("Too many worker script redirects".to_string());
                }
                let next_u = cur_url
                    .join(loc_str)
                    .map_err(|e| format!("Invalid worker redirect Location: {e}"))?;
                validate_fetch_url(&next_u)?;
                if is_url_blocked(next_u.as_str(), &env.blocked_urls) {
                    return Err("Blocked by URL blocklist".to_string());
                }
                if let Some(rcsp) = redirect_csp.as_deref_mut() {
                    rcsp.check_redirect_target(sup, next_u.as_str())?;
                }
                ensure_same_origin(same_origin_caller, next_u.as_str())?;
                cur_url = next_u;
                continue;
            }
            if let Err(layers) = diting_net::validate_content_encoding_layers(resp.headers()) {
                return Err(format!(
                    "Worker script response rejected: excessive Content-Encoding layers ({layers})"
                ));
            }
            if let Some(len) = resp
                .headers()
                .get(diting_net::wire::header::CONTENT_LENGTH)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.trim().parse::<usize>().ok())
                && len > limit
            {
                return Err("Worker script exceeded fetch body limit".to_string());
            }
            let final_u = cur_url.to_string();
            let mut hmap = HashMap::new();
            for (k, v) in resp.headers().iter() {
                if let Ok(vs) = v.to_str() {
                    let lk = k.as_str().to_ascii_lowercase();
                    hmap.entry(lk)
                        .and_modify(|existing: &mut String| {
                            existing.push_str(", ");
                            existing.push_str(vs);
                        })
                        .or_insert_with(|| vs.to_string());
                }
            }
            let mut bytes = Vec::new();
            while let Some(chunk) = resp
                .chunk()
                .await
                .map_err(|e| format!("Failed reading worker body: {e}"))?
            {
                bytes.extend_from_slice(&chunk);
                if bytes.len() > limit {
                    return Err("Worker script exceeded fetch body limit".to_string());
                }
            }
            break (status, final_u, hmap, bytes, false, "http/1.1".to_string());
        }
    };

    if body_bytes.len() > limit {
        return Err("Worker script exceeded fetch body limit".to_string());
    }
    let effective_url = preserve_redirect_fragment(req_url, &raw_final_url);
    record_worker_script_telemetry(
        sup,
        wid,
        req_seq,
        req_url,
        &effective_url,
        status,
        hdr_map.clone(),
        &body_bytes,
        started,
        None,
    );

    let ct = header_ci(&hdr_map, "content-type").unwrap_or_default();
    let ce = header_ci(&hdr_map, "content-encoding").unwrap_or_default();
    let encoded_sz = if !ce.is_empty() {
        header_ci(&hdr_map, "content-length")
            .and_then(|v| v.trim().parse::<usize>().ok())
            .unwrap_or(body_bytes.len())
    } else {
        body_bytes.len()
    };
    let timing = WorkerTopScriptTiming {
        req_url: req_url.to_string(),
        final_url: effective_url.clone(),
        is_module: require_js_mime_strict,
        status,
        start_epoch_ms,
        duration_ms: started_mono.elapsed().as_secs_f64() * 1000.0,
        encoded_body_size: encoded_sz,
        decoded_body_size: body_bytes.len(),
        content_type: ct.clone(),
        content_encoding: ce,
        next_hop_protocol: if next_hop_proto.is_empty() {
            "http/1.1".to_string()
        } else {
            next_hop_proto
        },
        from_cache,
        headers: hdr_map
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
    };
    if let Some(slot) = out_timing {
        *slot = Some(timing.clone());
    }

    if !(200..300).contains(&status) {
        return Err(format!("Worker script HTTP {status}"));
    }
    if let Some(init_orig) = corp_initiator.filter(|s| !s.is_empty())
        && let Ok(fu) = url::Url::parse(&raw_final_url)
    {
        crate::security::check_corp_headers(&hdr_map, init_orig, &fu)?;
    }
    let nosniff = has_nosniff(&hdr_map);
    if require_js_mime_strict {
        if !is_javascript_mime_essence(&ct) {
            return Err(format!("Refused module worker MIME: {ct}"));
        }
    } else if (!ct.trim().is_empty() && !is_javascript_mime_essence(&ct))
        || (nosniff && !is_javascript_mime_essence(&ct))
    {
        return Err(format!("Refused classic worker MIME: {ct}"));
    }
    let code = decode_worker_script_utf8(&body_bytes);
    Ok(ResolvedTopScript {
        code,
        effective_url,
        resp_csp: header_ci(&hdr_map, "content-security-policy"),
        resp_csp_report_only: header_ci(&hdr_map, "content-security-policy-report-only"),
        resp_reporting_endpoints: header_ci(&hdr_map, "reporting-endpoints"),
        resp_report_to: header_ci(&hdr_map, "report-to"),
        resp_referrer_policy: header_ci(&hdr_map, "referrer-policy"),
        resp_coep: header_ci(&hdr_map, "cross-origin-embedder-policy"),
        timing: Some(timing),
    })
}

pub(crate) fn send_worker_top_script_timing(
    ctrl: &diting_webidl::worker_bridge::ThreadedWorkerControl,
    evt_tx: &std::sync::mpsc::SyncSender<diting_webidl::worker_bridge::WorkerOutboundEvent>,
    sup: &JsWorkerSupervisor,
    parent_waker: Option<&diting_webidl::worker_bridge::RealmWaker>,
    timing: WorkerTopScriptTiming,
) {
    let ev = diting_webidl::worker_bridge::WorkerOutboundEvent::TopScriptTiming(Box::new(timing));
    let ev_bytes = ev.approx_bytes();
    if diting_webidl::worker_bridge::try_reserve_bytes(
        &ctrl.outbound_bytes,
        ev_bytes,
        diting_webidl::worker_bridge::MAX_CHANNEL_BYTES,
    ) {
        ctrl.pending_out_events.fetch_add(1, Ordering::SeqCst);
        if evt_tx.try_send(ev).is_ok() {
            sup.parent_notify.notify_one();
            if let Some(w) = parent_waker {
                w();
            }
        } else {
            ctrl.dec_pending_out_event();
            diting_webidl::worker_bridge::release_bytes(&ctrl.outbound_bytes, ev_bytes);
        }
    }
}

#[cfg(test)]
pub(crate) async fn resolve_top_level_worker_script(
    sup: &JsWorkerSupervisor,
    env: &ParentEnvSnapshot,
    spec: &WorkerSpawnSpec,
    worker_seq_base: u64,
    seq_counter: &AtomicU64,
) -> Result<ResolvedTopScript, String> {
    resolve_top_level_worker_script_ex(sup, env, spec, worker_seq_base, seq_counter, None).await
}

pub(crate) async fn resolve_top_level_worker_script_ex(
    sup: &JsWorkerSupervisor,
    env: &ParentEnvSnapshot,
    spec: &WorkerSpawnSpec,
    worker_seq_base: u64,
    seq_counter: &AtomicU64,
    out_timing: Option<&mut Option<WorkerTopScriptTiming>>,
) -> Result<ResolvedTopScript, String> {
    let lower = spec.script_url.to_ascii_lowercase();
    if lower.starts_with("blob:") || lower.starts_with("filesystem:") {
        let entry = spec
            .snapshotted_blob
            .clone()
            .or_else(|| sup.origin_ctx().blobs.get(&spec.script_url))
            .ok_or_else(|| "Blob URL not found or revoked".to_string())?;
        if entry.bytes.len() > fetch_body_byte_limit() {
            return Err("Worker blob script exceeded fetch body limit".to_string());
        }
        if !entry.mime.trim().is_empty()
            && spec.is_module
            && !is_javascript_mime_essence(&entry.mime)
        {
            return Err(format!("Invalid blob module MIME: {}", entry.mime));
        }
        let code = decode_worker_script_utf8(&entry.bytes);
        return Ok(ResolvedTopScript {
            code,
            effective_url: spec.script_url.clone(),
            resp_csp: None,
            resp_csp_report_only: None,
            resp_reporting_endpoints: None,
            resp_report_to: None,
            resp_referrer_policy: None,
            resp_coep: None,
            timing: None,
        });
    }
    if lower.starts_with("data:") {
        let limit = fetch_body_byte_limit();
        let decoded = diting_dom::data_url::decode_data_url_bounded(&spec.script_url, Some(limit))
            .map_err(|e| match e {
                diting_dom::data_url::DataUrlError::InvalidSyntax => {
                    "Invalid data: worker URL".to_string()
                }
                diting_dom::data_url::DataUrlError::InvalidBase64 => {
                    "Invalid data: worker payload: invalid base64".to_string()
                }
                diting_dom::data_url::DataUrlError::TooLarge => {
                    "Worker data: script exceeded fetch body limit".to_string()
                }
            })?;
        if spec.is_module
            && (decoded.meta.raw_essence.is_empty()
                || !is_javascript_mime_essence(&decoded.meta.raw_essence))
        {
            return Err(format!(
                "Invalid data: module worker MIME: {}",
                decoded.meta.raw_essence
            ));
        }
        let code = String::from_utf8_lossy(&decoded.bytes).into_owned();
        return Ok(ResolvedTopScript {
            code,
            effective_url: spec.script_url.clone(),
            resp_csp: None,
            resp_csp_report_only: None,
            resp_reporting_endpoints: None,
            resp_report_to: None,
            resp_referrer_policy: None,
            resp_coep: None,
            timing: None,
        });
    }
    if lower.starts_with("http:") || lower.starts_with("https:") {
        let eff_creds = if spec.is_module {
            spec.credentials.as_str()
        } else {
            "same-origin"
        };
        let mut redirect_csp = WorkerRedirectCsp::from_spec(spec);
        let resolved = fetch_worker_http_script(
            sup,
            env,
            &spec.wid,
            &spec.script_url,
            &spec.parent_href,
            &spec.creator_referrer_policy,
            spec.is_module,
            eff_creds,
            Some(spec.caller_origin.as_str()),
            Some(spec.caller_origin.as_str()),
            worker_seq_base,
            seq_counter,
            out_timing,
            redirect_csp.as_mut(),
        )
        .await?;
        return Ok(resolved);
    }
    Err(format!(
        "Unsupported worker URL scheme: {}",
        spec.script_url
    ))
}

pub(crate) fn build_sync_import_fetcher(
    sup: Arc<JsWorkerSupervisorHandle>,
    wid: String,
    terminated: Arc<AtomicBool>,
    stale_term: Arc<AtomicBool>,
    worker_seq_base: u64,
    seq_counter: Arc<AtomicU64>,
) -> SyncImportFetcher {
    Arc::new(move |url: &str, worker_origin: &str| {
        if terminated.load(Ordering::SeqCst) || stale_term.load(Ordering::SeqCst) {
            return Err("Worker terminated".to_string());
        }
        let Some(thread_guard) = SyncImportThreadGuard::try_acquire() else {
            return Err("Too many concurrent importScripts requests".to_string());
        };
        let env = sup.snapshot_env();
        if let Some(hc) = env.http_client.as_ref().filter(|hc| hc.is_offline()) {
            let is_local = url::Url::parse(url)
                .ok()
                .is_some_and(|u| matches!(u.scheme(), "file" | "data" | "blob"));
            if !is_local {
                hc.record_sandbox_violation(format!(
                    "sandbox: blocked offline importScripts request to {url}"
                ));
                return Err("net::ERR_INTERNET_DISCONNECTED".to_string());
            }
        }
        let url_owned = url.to_string();
        let origin_owned = worker_origin.to_string();
        let wid_owned = wid.clone();
        let sup_cl = sup.clone();
        let seq_cl = seq_counter.clone();
        let (tx, rx) = mpsc::channel();
        let (cancel_tx, cancel_rx) = tokio::sync::oneshot::channel::<()>();
        std::thread::Builder::new()
            .name(format!("diting-wimp-{wid_owned}"))
            .spawn(move || {
                let _guard = thread_guard;
                let res = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|e| e.to_string())
                    .and_then(|rt| {
                        let rt_id = rt.handle().id();
                        let out = rt.block_on(async move {
                            tokio::select! {
                                r = fetch_worker_http_script(
                                    &sup_cl,
                                    &env,
                                    &wid_owned,
                                    &url_owned,
                                    &origin_owned,
                                    "",
                                    false,
                                    "same-origin",
                                    None,
                                    (!origin_owned.is_empty()).then_some(origin_owned.as_str()),
                                    worker_seq_base,
                                    &seq_cl,
                                    None,
                                    None,
                                ) => r.map(|r| (r.code, r.effective_url)),
                                _ = cancel_rx => Err("importScripts cancelled".to_string()),
                            }
                        });
                        diting_net::flush_runtime_pools(rt_id);
                        rt.shutdown_background();
                        out
                    });
                let _ = tx.send(res);
            })
            .map_err(|e| e.to_string())?;

        let mut cancel_tx = Some(cancel_tx);
        let deadline = Instant::now() + Duration::from_secs(4);
        loop {
            if terminated.load(Ordering::SeqCst) || stale_term.load(Ordering::SeqCst) {
                if let Some(c) = cancel_tx.take() {
                    let _ = c.send(());
                }
                return Err("Worker terminated".to_string());
            }
            match rx.recv_timeout(Duration::from_millis(5)) {
                Ok(res) => return res,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if Instant::now() >= deadline {
                        if let Some(c) = cancel_tx.take() {
                            let _ = c.send(());
                        }
                        return Err("importScripts network timeout".to_string());
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err("importScripts helper disconnected".to_string());
                }
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::{WorkerRedirectCsp, is_url_blocked, resolve_top_level_worker_script};
    use crate::worker_thread::{JsWorkerSupervisor, ParentEnvSnapshot};
    use diting_webidl::worker_bridge::{SharedOriginContext, WorkerNavigatorInit, WorkerSpawnSpec};
    use std::sync::Arc;
    use std::sync::atomic::AtomicU64;

    #[test]
    fn round54_is_url_blocked_handles_repeated_suffix_glob() {
        assert!(is_url_blocked(
            "https://cdn.example/foo_foo",
            &["*foo".to_string()]
        ));
        assert!(!is_url_blocked(
            "https://cdn.example/foo_bar",
            &["*foo".to_string()]
        ));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn round65_data_worker_script_rejects_oversized_payload_before_decode() {
        let sup = JsWorkerSupervisor::new_shared(
            SharedOriginContext::new(),
            Arc::new(tokio::sync::Notify::new()),
            None,
        );
        let env = ParentEnvSnapshot::default();
        // Exceeds default 64 MiB * 2 + 1024? Use a small custom limit check or test
        // blob size cap directly without allocating 130 MiB in unit tests.
        let big_blob = diting_webidl::worker_bridge::SharedBlobEntry {
            bytes: Arc::from(vec![b'a'; 64 * 1024 * 1024 + 16]),
            mime: "text/javascript".to_string(),
            origin: "https://a.test".to_string(),
            partition_key: String::new(),
            owner_id: String::new(),
        };
        let spec = WorkerSpawnSpec {
            wid: "w-r65-blob".to_string(),
            script_url: "blob:https://a.test/oversized".to_string(),
            name: String::new(),
            is_module: false,
            credentials: "same-origin".to_string(),
            caller_origin: "https://a.test".to_string(),
            parent_href: "https://a.test/".to_string(),
            partition_key: String::new(),
            parent_time_origin: 0.0,
            parent_is_secure_context: true,
            parent_coi: false,
            is_shared: false,
            extended_lifetime: false,
            initial_connect_port: None,
            shared_key: None,
            shared_lifecycle: None,
            csp_blocked: false,
            creator_csp: String::new(),
            creator_csp_ro: String::new(),
            creator_reporting_endpoints: String::new(),
            creator_report_to: String::new(),
            creator_referrer: String::new(),
            creator_referrer_policy: String::new(),
            navigator: WorkerNavigatorInit::default(),
            snapshotted_blob: Some(big_blob),
            nesting_depth: 0,
            parent_wid: None,
            parent_waker: None,
        };
        let seq = AtomicU64::new(1);
        let err = resolve_top_level_worker_script(&sup, &env, &spec, 0, &seq)
            .await
            .err()
            .expect("oversized blob worker script must be rejected");
        assert!(err.contains("exceeded fetch body limit"), "got: {err}");
    }

    #[test]
    fn worker_redirect_csp_blocks_disallowed_redirect_and_records_violation() {
        let sup = JsWorkerSupervisor::new(
            SharedOriginContext::new(),
            Arc::new(tokio::sync::Notify::new()),
            None,
        );
        let spec = WorkerSpawnSpec {
            wid: "w-t2c-redirect".to_string(),
            script_url: "https://a.test/start.js".to_string(),
            name: String::new(),
            is_module: false,
            credentials: "same-origin".to_string(),
            caller_origin: "https://a.test".to_string(),
            parent_href: "https://a.test/index.html".to_string(),
            partition_key: String::new(),
            parent_time_origin: 0.0,
            parent_is_secure_context: true,
            parent_coi: false,
            is_shared: false,
            extended_lifetime: false,
            initial_connect_port: None,
            shared_key: None,
            shared_lifecycle: None,
            csp_blocked: false,
            creator_csp: "worker-src 'self'".to_string(),
            creator_csp_ro: String::new(),
            creator_reporting_endpoints: String::new(),
            creator_report_to: String::new(),
            creator_referrer: String::new(),
            creator_referrer_policy: String::new(),
            navigator: WorkerNavigatorInit::default(),
            snapshotted_blob: None,
            nesting_depth: 0,
            parent_wid: None,
            parent_waker: None,
        };
        let mut rcsp = WorkerRedirectCsp::from_spec(&spec).expect("creator CSP active");
        assert!(
            rcsp.check_redirect_target(&sup, "https://a.test/next.js")
                .is_ok(),
            "same-origin redirect allowed by worker-src 'self' must pass"
        );
        let err = rcsp
            .check_redirect_target(&sup, "https://evil.test/next.js")
            .expect_err("redirect violating worker-src 'self' must be blocked");
        assert!(err.contains("Content-Security-Policy"), "got: {err}");
        let violations = sup.drain_creator_csp_violations();
        assert_eq!(
            violations.len(),
            1,
            "blocked worker redirect must record a creator CSP violation"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn offline_worker_fetch_blocks_omit_credentials_and_import_scripts() {
        let sup = JsWorkerSupervisor::new_shared(
            SharedOriginContext::new(),
            Arc::new(tokio::sync::Notify::new()),
            None,
        );
        let hc = Arc::new(diting_net::HttpClient::new());
        hc.set_offline(true);
        sup.update_env(|e| e.http_client = Some(hc.clone()));
        let env = sup.snapshot_env();

        // 1. credentials: "omit" previously skipped env.http_client and fell back to select_vetted_fallback_client.
        let spec = WorkerSpawnSpec {
            wid: "w-offline-omit".to_string(),
            script_url: "https://example.com/worker.js".to_string(),
            name: String::new(),
            is_module: true,
            credentials: "omit".to_string(),
            caller_origin: "https://example.com".to_string(),
            parent_href: "https://example.com/".to_string(),
            partition_key: String::new(),
            parent_time_origin: 0.0,
            parent_is_secure_context: true,
            parent_coi: false,
            is_shared: false,
            extended_lifetime: false,
            initial_connect_port: None,
            shared_key: None,
            shared_lifecycle: None,
            csp_blocked: false,
            creator_csp: String::new(),
            creator_csp_ro: String::new(),
            creator_reporting_endpoints: String::new(),
            creator_report_to: String::new(),
            creator_referrer: String::new(),
            creator_referrer_policy: String::new(),
            navigator: WorkerNavigatorInit::default(),
            snapshotted_blob: None,
            nesting_depth: 0,
            parent_wid: None,
            parent_waker: None,
        };
        let seq = AtomicU64::new(1);
        let err = resolve_top_level_worker_script(&sup, &env, &spec, 0, &seq)
            .await
            .err()
            .expect("offline client must block credentials:omit worker script");
        assert!(err.contains("ERR_INTERNET_DISCONNECTED"), "got: {err}");

        // 2. sync importScripts must also be blocked immediately without network access.
        let fetcher = super::build_sync_import_fetcher(
            sup.clone(),
            "w-offline-imp".to_string(),
            Arc::new(std::sync::atomic::AtomicBool::new(false)),
            Arc::new(std::sync::atomic::AtomicBool::new(false)),
            0,
            Arc::new(AtomicU64::new(1)),
        );
        let imp_err = fetcher("https://example.com/lib.js", "https://example.com")
            .expect_err("offline client must block importScripts");
        assert!(
            imp_err.contains("ERR_INTERNET_DISCONNECTED"),
            "got: {imp_err}"
        );
        assert_eq!(hc.take_sandbox_violations().len(), 2);
    }
}
