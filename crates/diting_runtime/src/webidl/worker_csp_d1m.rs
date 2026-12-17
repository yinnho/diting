//! Worker & SharedWorker Content-Security-Policy enforcement, report-only
//! violation dispatching (`SecurityPolicyViolationEvent`), and Reporting API
//! (`Reporting-Endpoints` / `Report-To`) delivery.

use super::blob_form_d1e::{get_prop, set_prop, v8_str};
use super::worker_d1m::call_method;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use v8::Local;

type InheritedCspTuple = (String, String, String, String);

/// Process-scoped handoff of creator-document CSP headers (`csp`, `cspRo`,
/// `reportingEndpoints`, `reportTo`) for `blob:` / `data:` DedicatedWorkers
/// spawned on separate worker threads (CSP3 §4.1.2.1).
static INHERITED_LOCAL_WORKER_CSP: OnceLock<Mutex<HashMap<String, InheritedCspTuple>>> =
    OnceLock::new();

fn inherited_csp_map() -> &'static Mutex<HashMap<String, InheritedCspTuple>> {
    INHERITED_LOCAL_WORKER_CSP.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Drop cached creator-document CSP snapshots for `blob:` / `data:` workers
/// once no active sessions remain. Never allocates if never initialized.
pub fn clear_inherited_local_worker_csp() {
    if let Some(lock) = INHERITED_LOCAL_WORKER_CSP.get() {
        if let Ok(mut guard) = lock.lock() {
            guard.clear();
            guard.shrink_to_fit();
        }
    }
}

fn snapshot_doc_csp_for_local_url(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    url: &str,
) {
    let low = url.trim_start().to_ascii_lowercase();
    if !low.starts_with("blob:") && !low.starts_with("data:") {
        return;
    }
    let Some(ops) =
        get_prop(scope, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(raw_s) = call_method(scope, ops, "op_csp_get_serialized", &[])
        .filter(|v| v.is_string())
        .and_then(|v| v.to_string(scope))
    else {
        return;
    };
    if raw_s.length() == 0 {
        return;
    }
    v8::tc_scope!(let tc, scope);
    let Some(parsed) =
        v8::json::parse(tc, raw_s).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        if tc.has_caught() {
            tc.reset();
        }
        return;
    };
    let read_s = |s: &mut v8::PinScope<'_, '_>, k: &str| {
        get_prop(s, parsed, k)
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(s))
            .unwrap_or_default()
    };
    let csp = read_s(tc, "csp");
    let csp_ro = read_s(tc, "cspRo");
    let ep = read_s(tc, "ep");
    let rt = read_s(tc, "rt");
    if csp.is_empty() && csp_ro.is_empty() {
        return;
    }
    if let Ok(mut guard) = inherited_csp_map().lock() {
        if guard.len() >= 128 {
            guard.clear();
        }
        guard.insert(url.to_string(), (csp, csp_ro, ep, rt));
    }
}

fn cb_capture_sw_callsite(
    scope: &mut v8::PinScope<'_, '_>,
    _args: v8::FunctionCallbackArguments<'_>,
    mut rv: v8::ReturnValue<'_>,
) {
    let (file, raw_line, col) = super::trusted_types_d2::capture_js_callsite(scope);
    let line = if !file.is_empty() && raw_line > 3 {
        raw_line - 3
    } else {
        raw_line
    };
    let arr = v8::Array::new(scope, 3);
    let fv = v8_str(scope, &file);
    let lv = v8::Integer::new_from_unsigned(scope, line);
    let cv = v8::Integer::new_from_unsigned(scope, col);
    arr.set_index(scope, 0, fv.into());
    arr.set_index(scope, 1, lv.into());
    arr.set_index(scope, 2, cv.into());
    rv.set(arr.into());
}

fn cb_mark_skip_doc_csp(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments<'_>,
    _rv: v8::ReturnValue<'_>,
) {
    if let Ok(obj) = Local::<v8::Object>::try_from(args.get(0)) {
        super::v8_util::set_priv_bool(scope, obj, super::v8_util::PRIV_FETCH_SKIP_DOC_CSP, true);
    }
}

fn cb_construct_skip_tt(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments<'_>,
    mut rv: v8::ReturnValue<'_>,
) {
    let Ok(ctor) = Local::<v8::Function>::try_from(args.get(0)) else {
        return;
    };
    let mut fwd = Vec::new();
    if let Ok(arr) = Local::<v8::Array>::try_from(args.get(1)) {
        for i in 0..arr.length() {
            if let Some(v) = arr.get_index(scope, i) {
                fwd.push(v);
            }
        }
    }
    let res = super::trusted_types_d2::with_skip_attr_tt_check(|| ctor.new_instance(scope, &fwd));
    if let Some(obj) = res {
        rv.set(obj.into());
    }
}

fn inherit_doc_csp_if_local_worker(
    scope: &mut v8::PinScope<'_, '_>,
    owner: Local<'_, v8::Object>,
    url_hint: &str,
) {
    let has_csp = get_prop(scope, owner, "_respCsp")
        .filter(|v| v.is_string())
        .is_some_and(|v| !v.to_rust_string_lossy(scope).trim().is_empty());
    let has_ro = get_prop(scope, owner, "_respCspReportOnly")
        .filter(|v| v.is_string())
        .is_some_and(|v| !v.to_rust_string_lossy(scope).trim().is_empty());
    if has_csp || has_ro {
        return;
    }
    let low = url_hint.trim_start().to_ascii_lowercase();
    if !low.starts_with("blob:") && !low.starts_with("data:") {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let Some(ops) =
        get_prop(scope, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(raw_s) = call_method(scope, ops, "op_csp_get_serialized", &[])
        .filter(|v| v.is_string())
        .and_then(|v| v.to_string(scope))
    else {
        return;
    };
    if raw_s.length() == 0 {
        return;
    }
    v8::tc_scope!(let tc, scope);
    let Some(parsed) =
        v8::json::parse(tc, raw_s).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        if tc.has_caught() {
            tc.reset();
        }
        return;
    };
    for (src_k, dst_k) in [
        ("csp", "_respCsp"),
        ("cspRo", "_respCspReportOnly"),
        ("ep", "_respReportingEndpoints"),
        ("rt", "_respReportTo"),
    ] {
        if let Some(v) = get_prop(tc, parsed, src_k)
            .filter(|v| v.is_string() && !v.to_rust_string_lossy(tc).is_empty())
        {
            set_prop(tc, owner, dst_k, v);
        }
    }
}

/// Check whether the creating document's CSP (`worker-src` -> `child-src` ->
/// `script-src` -> `default-src`) allows loading a worker script from `url`.
pub(super) fn check_doc_worker_csp(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    url: &str,
) -> bool {
    let Some(ops) =
        get_prop(scope, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return true;
    };
    let kind_v = v8_str(scope, "worker");
    let url_v = v8_str(scope, url);
    let emp_v = v8_str(scope, "");
    let allowed = call_method(
        scope,
        ops,
        "op_csp_allows_url",
        &[kind_v.into(), url_v.into(), emp_v.into()],
    )
    .is_none_or(|v| v.boolean_value(scope));
    super::csp_report_d2::flush_csp_violations(scope, global);
    if !allowed {
        return false;
    }
    snapshot_doc_csp_for_local_url(scope, global, url);
    // Also honor dynamically inserted `<meta http-equiv="Content-Security-Policy">`
    // inside `document.head` (HTML §4.2.5.3).
    let Some(doc) =
        get_prop(scope, global, "document").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return true;
    };
    let Some(head) =
        get_prop(scope, doc, "head").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return true;
    };
    let sel = v8_str(scope, "meta[http-equiv]");
    let Some(metas) = call_method(scope, head, "querySelectorAll", &[sel.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return true;
    };
    let len = get_prop(scope, metas, "length")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    if len == 0 {
        return true;
    }
    let doc_href = get_prop(scope, global, "location")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|l| get_prop(scope, l, "href"))
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let he_k = v8_str(scope, "http-equiv");
    let ct_k = v8_str(scope, "content");
    let base_v = v8_str(scope, &doc_href);
    for i in 0..len {
        let Some(m) = metas
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        let he = call_method(scope, m, "getAttribute", &[he_k.into()])
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        if !he.trim().eq_ignore_ascii_case("content-security-policy") {
            continue;
        }
        let content = call_method(scope, m, "getAttribute", &[ct_k.into()])
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        if content.trim().is_empty() {
            continue;
        }
        let cv = v8_str(scope, &content);
        if call_method(
            scope,
            ops,
            "op_csp_check_policy",
            &[cv.into(), base_v.into(), kind_v.into(), url_v.into()],
        )
        .filter(|v| v.is_string())
        .is_some_and(|v| !v.to_rust_string_lossy(scope).is_empty())
        {
            return false;
        }
    }
    true
}

/// Copy response security/policy headers from `_workerSourceFor` result onto
/// the worker or SharedWorker instance object.
pub(super) fn copy_response_policy_meta(
    scope: &mut v8::PinScope<'_, '_>,
    res_obj: Local<'_, v8::Object>,
    owner: Local<'_, v8::Object>,
) {
    for (src_k, dst_k) in [
        ("csp", "_respCsp"),
        ("cspReportOnly", "_respCspReportOnly"),
        ("reportingEndpoints", "_respReportingEndpoints"),
        ("reportTo", "_respReportTo"),
        ("referrerPolicy", "_respReferrerPolicy"),
    ] {
        if let Some(v) = get_prop(scope, res_obj, src_k).filter(|v| v.is_string()) {
            set_prop(scope, owner, dst_k, v);
        }
    }
    let url_hint = get_prop(scope, res_obj, "fetchUrl")
        .or_else(|| get_prop(scope, owner, "_url"))
        .or_else(|| {
            get_prop(scope, owner, "shim")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|s| get_prop(scope, s, "_url"))
        })
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if !url_hint.is_empty() {
        inherit_doc_csp_if_local_worker(scope, owner, &url_hint);
    }
}

/// Install a worker-scoped `__diting_checkWorkerCsp(kind, targetUrl)` function
/// on `surf` and `owner`. Returns `true` if the request is allowed to proceed,
/// `false` if blocked by enforced worker response CSP.
pub(super) fn install_worker_csp_checker(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    surf: Local<'_, v8::Object>,
    owner: Local<'_, v8::Object>,
    et_opt: Option<Local<'_, v8::Object>>,
) {
    let loc_href = get_prop(scope, surf, "location")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|l| get_prop(scope, l, "href"))
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if !loc_href.is_empty() {
        inherit_doc_csp_if_local_worker(scope, owner, &loc_href);
    }
    const PRIV_FACTORY: &str = "diting:make_worker_csp_checker";
    let factory = match super::v8_util::get_priv_val(scope, global, PRIV_FACTORY)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        Some(f) => f,
        None => {
            let Some(fc) = get_prop(scope, global, "Function")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            else {
                return;
            };
            let src = r#"
                function resolveBaseForReports(baseUrl) {
                    const s = String(baseUrl || '');
                    return s.toLowerCase().startsWith('blob:') ? s.slice(5) : s;
                }
                function parseEndpoints(reHdr, rtHdr, baseUrl) {
                    const effBase = resolveBaseForReports(baseUrl);
                    const map = Object.create(null);
                    if (typeof reHdr === 'string' && reHdr.trim()) {
                        const re = /([!#$%&'*+\-.^_`|~0-9A-Za-z]+)\s*=\s*"([^"]*)"/g;
                        let m;
                        while ((m = re.exec(reHdr)) !== null) {
                            try {
                                map[m[1]] = new URL(m[2], effBase).href;
                            } catch (_) {}
                        }
                    }
                    if (typeof rtHdr === 'string' && rtHdr.trim()) {
                        try {
                            const arr = JSON.parse('[' + rtHdr + ']');
                            for (const grp of arr) {
                                if (grp && grp.group && Array.isArray(grp.endpoints) && grp.endpoints[0] && grp.endpoints[0].url) {
                                    if (!map[grp.group]) {
                                        try {
                                            map[grp.group] = new URL(grp.endpoints[0].url, effBase).href;
                                        } catch (_) {}
                                    }
                                }
                            }
                        } catch (_) {}
                    }
                    return map;
                }
                function dispatchSpv(target, docUri, fallbackBlockedUri, v, disposition) {
                    const SpvCtor = globalThis.SecurityPolicyViolationEvent;
                    if (typeof SpvCtor !== 'function') return;
                    const blockedUri = (v && typeof v.blockedURI === 'string' && v.blockedURI) ? v.blockedURI : fallbackBlockedUri;
                    const fields = {
                        bubbles: false,
                        cancelable: false,
                        documentURI: docUri,
                        referrer: '',
                        blockedURI: blockedUri,
                        violatedDirective: v.violatedDirective || v.effectiveDirective || '',
                        effectiveDirective: v.effectiveDirective || '',
                        originalPolicy: v.originalPolicy || '',
                        disposition: disposition,
                        sourceFile: (v && typeof v.sourceFile === 'string') ? v.sourceFile : '',
                        statusCode: 200,
                        lineNumber: (v && typeof v.lineNumber === 'number') ? v.lineNumber : 0,
                        columnNumber: (v && typeof v.columnNumber === 'number') ? v.columnNumber : 0,
                        sample: (v && typeof v.sample === 'string') ? v.sample : '',
                    };
                    let ev;
                    try {
                        ev = new SpvCtor('securitypolicyviolation', fields);
                        Object.defineProperty(ev, 'urlHash', { value: (v && typeof v.urlHash === 'string') ? v.urlHash : '', enumerable: true, configurable: true });
                        Object.defineProperty(ev, 'evalHash', { value: (v && typeof v.evalHash === 'string') ? v.evalHash : '', enumerable: true, configurable: true });
                    } catch (_) { return; }
                    const deliver = function() {
                        try {
                            if (target && typeof target.dispatchEvent === 'function') {
                                target.dispatchEvent(ev);
                            }
                        } catch (_) {}
                    };
                    if (typeof globalThis.queueMicrotask === 'function') {
                        globalThis.queueMicrotask(deliver);
                    } else {
                        deliver();
                    }
                }
                function sendReportUri(reportUris, docUri, fallbackBlockedUri, v, disposition) {
                    const origFetch = globalThis.fetch;
                    if (typeof origFetch !== 'function' || !Array.isArray(reportUris) || reportUris.length === 0) return;
                    const blockedUri = (v && typeof v.blockedURI === 'string' && v.blockedURI) ? v.blockedURI : fallbackBlockedUri;
                    const bodyObj = {
                        'document-uri': docUri,
                        'referrer': '',
                        'violated-directive': v.violatedDirective || v.effectiveDirective || '',
                        'effective-directive': v.effectiveDirective || '',
                        'original-policy': v.originalPolicy || '',
                        'disposition': disposition,
                        'blocked-uri': blockedUri,
                        'status-code': 200,
                        'script-sample': (v && typeof v.sample === 'string') ? v.sample : '',
                    };
                    if (v && v.sourceFile) {
                        bodyObj['source-file'] = v.sourceFile;
                        bodyObj['line-number'] = v.lineNumber || 0;
                        bodyObj['column-number'] = v.columnNumber || 0;
                    }
                    if (v && v.urlHash) bodyObj['url-hash'] = v.urlHash;
                    if (v && v.evalHash) bodyObj['eval-hash'] = v.evalHash;
                    const payload = JSON.stringify({ 'csp-report': bodyObj });
                    const effBase = resolveBaseForReports(docUri);
                    for (const raw of reportUris) {
                        let ep;
                        try { ep = new URL(raw, effBase).href; } catch (_) { continue; }
                        const prevHint = globalThis._initiatorHint;
                        globalThis._initiatorHint = '__skip__';
                        try {
                            const reportInit = {
                                method: 'POST',
                                credentials: 'same-origin',
                                headers: { 'Content-Type': 'application/csp-report' },
                                body: payload,
                            };
                            markSkipDocCsp(reportInit);
                            const p = origFetch.call(globalThis, ep, reportInit);
                            if (p && typeof p.catch === 'function') p.catch(function () {});
                        } catch (_) {
                        } finally {
                            globalThis._initiatorHint = prevHint;
                        }
                    }
                }
                function sendReport(endpointUrl, docUri, fallbackBlockedUri, v, disposition) {
                    const origFetch = globalThis.fetch;
                    if (typeof origFetch !== 'function' || !endpointUrl) return;
                    const blockedUri = (v && typeof v.blockedURI === 'string' && v.blockedURI) ? v.blockedURI : fallbackBlockedUri;
                    const sf = (v && v.sourceFile) ? v.sourceFile : null;
                    const payload = [{
                        type: 'csp-violation',
                        age: 0,
                        url: docUri,
                        user_agent: (globalThis.navigator && globalThis.navigator.userAgent) || '',
                        body: {
                            documentURL: docUri,
                            referrer: '',
                            blockedURL: blockedUri,
                            effectiveDirective: v.effectiveDirective || '',
                            originalPolicy: v.originalPolicy || '',
                            sourceFile: sf,
                            sample: (v && typeof v.sample === 'string') ? v.sample : '',
                            disposition: disposition,
                            statusCode: 200,
                            lineNumber: sf ? (v.lineNumber || 0) : null,
                            columnNumber: sf ? (v.columnNumber || 0) : null,
                        },
                    }];
                    const prevHint = globalThis._initiatorHint;
                    globalThis._initiatorHint = '__skip__';
                    try {
                        const reportInit = {
                            method: 'POST',
                            headers: { 'Content-Type': 'application/reports+json' },
                            body: JSON.stringify(payload),
                        };
                        markSkipDocCsp(reportInit);
                        const p = origFetch.call(globalThis, endpointUrl, reportInit);
                        if (p && typeof p.catch === 'function') p.catch(function () {});
                    } catch (_) {
                    } finally {
                        globalThis._initiatorHint = prevHint;
                    }
                }
                function emitViolations(list, disposition, docUri, fallbackBlockedUri) {
                    const endpoints = parseEndpoints(
                        owner && owner._respReportingEndpoints,
                        owner && owner._respReportTo,
                        docUri,
                    );
                    const target = et || surf;
                    for (const v of list) {
                        dispatchSpv(target, docUri, fallbackBlockedUri, v, disposition);
                        if (v.reportTo && endpoints[v.reportTo]) {
                            sendReport(endpoints[v.reportTo], docUri, fallbackBlockedUri, v, disposition);
                        } else {
                            sendReportUri(v.reportUris, docUri, fallbackBlockedUri, v, disposition);
                        }
                    }
                }
                function getDocUri() {
                    return String((surf && surf.location && surf.location.href) || (owner && owner._url) || '');
                }
                function frameBase(docUri, srcFile, line, col) {
                    if (srcFile) {
                        return '\0' + srcFile + '\0' + (line || 0) + '\0' + (col || 0) + '\0' + docUri;
                    }
                    return docUri;
                }
                function checkWorkerCsp(kind, targetUrl, reportedBlockedUri) {
                    const ops = globalThis._OPS;
                    if (!ops || typeof ops.op_csp_check_policy !== 'function') return true;
                    const csp = (owner && owner._respCsp) || '';
                    const cspRo = (owner && owner._respCspReportOnly) || '';
                    if (!csp && !cspRo) return true;
                    const docUri = getDocUri();
                    const checkUrl = String(targetUrl || '');
                    let blockedUri = String(reportedBlockedUri || targetUrl || '');
                    if (!reportedBlockedUri && (kind === 'connect' || kind === 'connect:redirect')) {
                        if (/^wss:\/\//i.test(blockedUri)) blockedUri = 'https://' + blockedUri.slice(6);
                        else if (/^ws:\/\//i.test(blockedUri)) blockedUri = 'http://' + blockedUri.slice(5);
                    }
                    let blocked = false;
                    if (csp) {
                        const raw = ops.op_csp_check_policy(csp, docUri, kind, checkUrl);
                        if (raw) {
                            try {
                                const list = JSON.parse(raw);
                                if (Array.isArray(list) && list.length > 0) {
                                    blocked = true;
                                    emitViolations(list, 'enforce', docUri, blockedUri);
                                }
                            } catch (_) {}
                        }
                    }
                    if (cspRo) {
                        const raw = ops.op_csp_check_policy(cspRo, docUri, kind, checkUrl);
                        if (raw) {
                            try {
                                const list = JSON.parse(raw);
                                if (Array.isArray(list) && list.length > 0) {
                                    emitViolations(list, 'report', docUri, blockedUri);
                                }
                            } catch (_) {}
                        }
                    }
                    return !blocked;
                }
                if (et) {
                    function evalFlags() {
                        const ops = globalThis._OPS;
                        if (!ops || typeof ops.op_csp_check_policy !== 'function') return 0;
                        const csp = (owner && owner._respCsp) || '';
                        const cspRo = (owner && owner._respCspReportOnly) || '';
                        let flags = 0;
                        if (csp) {
                            const f = Number(ops.op_csp_check_policy(csp, '', '__policy_flags__', '')) | 0;
                            if (f & 1) flags |= 1;
                            if (f & 2) flags |= 2;
                        }
                        if (cspRo) {
                            const f = Number(ops.op_csp_check_policy(cspRo, '', '__policy_flags__', '')) | 0;
                            if (f & 1) flags |= 1;
                            if (f & 2) flags |= 4;
                        }
                        return flags;
                    }
                    function runSpecialCheck(kind, payload, fallbackBlocked, srcFile, line, col) {
                        const ops = globalThis._OPS;
                        if (!ops || typeof ops.op_csp_check_policy !== 'function') return true;
                        const csp = (owner && owner._respCsp) || '';
                        const cspRo = (owner && owner._respCspReportOnly) || '';
                        if (!csp && !cspRo) return true;
                        const docUri = getDocUri();
                        const framed = frameBase(docUri, srcFile, line, col);
                        let blocked = false;
                        if (csp) {
                            const raw = ops.op_csp_check_policy(csp, framed, kind, payload);
                            if (raw) {
                                try {
                                    const list = JSON.parse(raw);
                                    if (Array.isArray(list) && list.length > 0) {
                                        blocked = true;
                                        emitViolations(list, 'enforce', docUri, fallbackBlocked);
                                    }
                                } catch (_) {}
                            }
                        }
                        if (cspRo) {
                            const raw = ops.op_csp_check_policy(cspRo, framed, kind, payload);
                            if (raw) {
                                try {
                                    const list = JSON.parse(raw);
                                    if (Array.isArray(list) && list.length > 0) {
                                        emitViolations(list, 'report', docUri, fallbackBlocked);
                                    }
                                } catch (_) {}
                            }
                        }
                        return !blocked;
                    }
                    const swMeta = {
                        owner: owner,
                        et: et,
                        surf: surf,
                        evalFlags: evalFlags,
                        checkEval: function(isWasm, isTrusted, sample, srcFile, line, col) {
                            const kind = isWasm ? '__check_wasm__' : '__check_eval__';
                            const payload = isWasm ? String(sample || '') : ((isTrusted ? '1' : '0') + '\0' + String(sample || ''));
                            return runSpecialCheck(kind, payload, isWasm ? 'wasm-eval' : 'eval', srcFile, line, col);
                        },
                        checkTtSink: function(sink, sample, srcFile, line, col) {
                            runSpecialCheck('__check_tt_sink__', String(sink) + '\0' + String(sample || ''), 'trusted-types-sink', srcFile, line, col);
                        },
                        checkPolicyCreate: function(name, isDup, srcFile, line, col) {
                            return runSpecialCheck('__check_tt_policy__', (isDup ? '1' : '0') + '\0' + String(name), 'trusted-types-policy', srcFile, line, col);
                        },
                    };
                    Object.defineProperty(surf, '__diting_swCspMeta', { value: swMeta, configurable: true });
                    if (surf.trustedTypes && typeof surf.trustedTypes === 'object') {
                        Object.defineProperty(surf.trustedTypes, '__diting_swCspMeta', { value: swMeta, configurable: true });
                    }
                    function isDocLoadedScript(u) {
                        try {
                            const sc = globalThis.document && globalThis.document.scripts;
                            if (!sc) return false;
                            for (let i = 0; i < sc.length; i++) {
                                if (sc[i] && sc[i].src === u) return true;
                            }
                        } catch (_) {}
                        return false;
                    }
                    function registerSwUrl(u) {
                        if (!u || isDocLoadedScript(u)) return;
                        if (!(globalThis.__diting_swMetaByUrl instanceof Map)) {
                            Object.defineProperty(globalThis, '__diting_swMetaByUrl', { value: new Map(), configurable: true });
                        }
                        globalThis.__diting_swMetaByUrl.set(u, swMeta);
                    }
                    registerSwUrl(getDocUri());

                    const POLICY_SYM = Symbol.for('diting.tt.policy');
                    function swTtCompliant(expectedKind, val, sinkName) {
                        const tt = surf.trustedTypes;
                        const isMatch = tt && (
                            (expectedKind === 1 && typeof tt.isScript === 'function' && tt.isScript(val)) ||
                            (expectedKind === 2 && typeof tt.isScriptURL === 'function' && tt.isScriptURL(val))
                        );
                        if (isMatch) return { str: String(val), trusted: true };
                        const str = String(val);
                        const flags = evalFlags();
                        const enforced = (flags & 2) !== 0;
                        const ro = (flags & 4) !== 0;
                        if (!enforced && !ro) return { str: str, trusted: false };
                        const defPol = tt && tt.defaultPolicy;
                        const rec = defPol && defPol[POLICY_SYM];
                        const slot = expectedKind === 1 ? 'script' : 'url';
                        const cb = rec && rec[slot];
                        const typeName = expectedKind === 1 ? 'TrustedScript' : 'TrustedScriptURL';
                        if (typeof cb === 'function') {
                            const out = cb(str, typeName, sinkName);
                            if (out !== null && out !== undefined) {
                                return { str: String(out), trusted: enforced };
                            }
                        }
                        swMeta.checkTtSink(sinkName, str, '', 0, 0);
                        if (enforced) {
                            throw new TypeError("This document requires '" + typeName + "' assignment.");
                        }
                        return { str: str, trusted: false };
                    }

                    if (typeof surf.fetch === 'function') {
                        const origSwFetch = surf.fetch;
                        surf.fetch = function fetch(input, init) {
                            let reqUrl = '';
                            let reqOrigin = '';
                            let workerOrigin = '';
                            try {
                                const docU = getDocUri() || globalThis.location.href;
                                workerOrigin = new URL(docU).origin;
                                const raw = (input && typeof input === 'object' && 'url' in input) ? input.url : String(input);
                                const parsed = new URL(raw, docU);
                                reqUrl = parsed.href;
                                reqOrigin = parsed.origin;
                            } catch (_) {}
                            return origSwFetch.apply(this, arguments).then(function(resp) {
                                if (resp && resp.redirected && resp.url && reqUrl && resp.url !== reqUrl) {
                                    if (!checkWorkerCsp('connect:redirect', resp.url, reqUrl)) {
                                        throw new TypeError('Failed to fetch: Refused to connect because it violates Content Security Policy.');
                                    }
                                }
                                return resp;
                            }, function(err) {
                                const hasCsp = Boolean((owner && owner._respCsp) || (owner && owner._respCspReportOnly));
                                const ops = globalThis._OPS;
                                if (hasCsp && reqUrl && workerOrigin && reqOrigin === workerOrigin && ops && typeof ops.op_csp_fetch_url === 'function') {
                                    return Promise.resolve(ops.op_csp_fetch_url(reqUrl, '', 'same-origin', '{}', workerOrigin, '\0about:client')).then(function(raw) {
                                        try {
                                            const info = JSON.parse(raw);
                                            if (info && info.url && info.url !== reqUrl) {
                                                checkWorkerCsp('connect:redirect', info.url, reqUrl);
                                            }
                                        } catch (_) {}
                                        throw err;
                                    }, function() {
                                        throw err;
                                    });
                                }
                                throw err;
                            });
                        };
                    }

                    if (typeof surf.importScripts === 'function') {
                        const origImp = surf.importScripts;
                        surf.importScripts = function importScripts() {
                            const compliantArgs = [];
                            const resolvedUrls = [];
                            const base = getDocUri() || (globalThis.location && globalThis.location.href) || '';
                            for (let i = 0; i < arguments.length; i++) {
                                const c = swTtCompliant(2, arguments[i], 'WorkerGlobalScope importScripts');
                                compliantArgs.push(c.str);
                                let resolved = c.str;
                                try { resolved = new URL(c.str, base).href; } catch (_) {}
                                resolvedUrls.push(resolved);
                            }
                            for (let i = 0; i < resolvedUrls.length; i++) {
                                if (!checkWorkerCsp('script-elem', resolvedUrls[i])) {
                                    throw new DOMException(
                                        "Failed to execute 'importScripts' on 'WorkerGlobalScope': Refused to load the script '" + resolvedUrls[i] + "' because it violates Content Security Policy.",
                                        'NetworkError'
                                    );
                                }
                                registerSwUrl(resolvedUrls[i]);
                            }
                            return origImp.apply(this, compliantArgs);
                        };
                    }

                    if (typeof surf.Worker === 'function') {
                        const OrigWorker = surf.Worker;
                        surf.Worker = function Worker(scriptURL, options) {
                            if (arguments.length < 1) {
                                throw new TypeError("Failed to construct 'Worker': 1 argument required, but only 0 present.");
                            }
                            const c = swTtCompliant(2, scriptURL, 'Worker constructor');
                            const base = getDocUri() || (globalThis.location && globalThis.location.href) || '';
                            let resolved = c.str;
                            try { resolved = new URL(c.str, base).href; } catch (_) {}
                            if (!checkWorkerCsp('worker', resolved)) {
                                throw new DOMException(
                                    "Failed to construct 'Worker': Refused to load worker script '" + resolved + "' because it violates Content Security Policy.",
                                    'SecurityError'
                                );
                            }
                            const fwd = arguments.length > 1 ? [c.str, options] : [c.str];
                            return constructSkipTt(OrigWorker, fwd);
                        };
                        surf.Worker.prototype = OrigWorker.prototype;
                    }

                    for (const [timerProp, sinkName] of [
                        ['setTimeout', 'WorkerGlobalScope setTimeout'],
                        ['setInterval', 'WorkerGlobalScope setInterval'],
                    ]) {
                        let wrappedTimer = null;
                        Object.defineProperty(surf, timerProp, {
                            configurable: true,
                            enumerable: true,
                            get: function() { return wrappedTimer; },
                            set: function(rawFn) {
                                if (typeof rawFn !== 'function') {
                                    wrappedTimer = rawFn;
                                    return;
                                }
                                wrappedTimer = function(handler, timeout) {
                                    if (arguments.length < 1) {
                                        throw new TypeError("Failed to execute '" + timerProp + "' on 'WorkerGlobalScope': 1 argument required, but only 0 present.");
                                    }
                                    if (typeof handler === 'function') {
                                        return rawFn.apply(this, arguments);
                                    }
                                    const c = swTtCompliant(1, handler, sinkName);
                                    const cs = captureSwCallsite();
                                    if (!swMeta.checkEval(false, c.trusted, c.str, cs[0], cs[1], cs[2])) {
                                        return 0;
                                    }
                                    const fwd = Array.prototype.slice.call(arguments);
                                    fwd[0] = c.str;
                                    return rawFn.apply(this, fwd);
                                };
                            },
                        });
                    }
                }
                return checkWorkerCsp;
            "#;
            let params: [Local<v8::Value>; 7] = [
                v8_str(scope, "surf").into(),
                v8_str(scope, "owner").into(),
                v8_str(scope, "et").into(),
                v8_str(scope, "markSkipDocCsp").into(),
                v8_str(scope, "constructSkipTt").into(),
                v8_str(scope, "captureSwCallsite").into(),
                v8_str(scope, src).into(),
            ];
            let Some(f) = crate::vm::with_internal_codegen_allowed(scope, |s| {
                fc.new_instance(s, &params)
                    .and_then(|o| Local::<v8::Function>::try_from(Local::<v8::Value>::from(o)).ok())
            }) else {
                return;
            };
            super::v8_util::set_priv_val(scope, global, PRIV_FACTORY, f.into());
            f
        }
    };
    let Some(mark_fn) = v8::Function::new(scope, cb_mark_skip_doc_csp) else {
        return;
    };
    let Some(ctor_skip_fn) = v8::Function::new(scope, cb_construct_skip_tt) else {
        return;
    };
    let Some(callsite_fn) = v8::Function::new(scope, cb_capture_sw_callsite) else {
        return;
    };
    let et_v: Local<v8::Value> = et_opt
        .map(Into::into)
        .unwrap_or_else(|| v8::null(scope).into());
    if let Some(checker) = factory.call(
        scope,
        global.into(),
        &[
            surf.into(),
            owner.into(),
            et_v,
            mark_fn.into(),
            ctor_skip_fn.into(),
            callsite_fn.into(),
        ],
    ) {
        let k = v8_str(scope, "__diting_checkWorkerCsp");
        let _ =
            surf.define_own_property(scope, k.into(), checker, v8::PropertyAttribute::DONT_ENUM);
        let _ =
            owner.define_own_property(scope, k.into(), checker, v8::PropertyAttribute::DONT_ENUM);
    }
}

/// Invoke the installed `__diting_checkWorkerCsp(kind, targetUrl)` on `owner_or_surf`.
/// Returns `true` if allowed, `false` if blocked by enforced CSP.
pub(crate) fn check_worker_csp_rust(
    scope: &mut v8::PinScope<'_, '_>,
    owner_or_surf: Local<'_, v8::Object>,
    kind: &str,
    target_url: &str,
) -> bool {
    let Some(checker) = get_prop(scope, owner_or_surf, "__diting_checkWorkerCsp")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return true;
    };
    let kv = v8_str(scope, kind);
    let uv = v8_str(scope, target_url);
    checker
        .call(scope, owner_or_surf.into(), &[kv.into(), uv.into()])
        .is_none_or(|v| v.boolean_value(scope))
}

/// Schedule flushing of CSP violations queued by the immediately following
/// `op_csp_allows_url` call (used by `fetch_d1l` & `xhr_d1n` without duplicating
/// report-only events now that `op_csp_allows_url` evaluates both enforced and
/// report-only policies).
pub(super) fn report_doc_csp_report_only(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    _ops: Local<'_, v8::Object>,
    _kind: &str,
    _target_url: &str,
) {
    if let Some(flush_fn) =
        get_prop(scope, global, "__diting_flushCspViolations").filter(|v| v.is_function())
    {
        let _ = super::blob_form_d1e::call_global(scope, global, "queueMicrotask", &[flush_fn]);
    }
}

/// Seed the DedicatedWorker isolate's `CspPolicyList` from response headers
/// (enabling V8 `eval`/`Function`/`WASM` + Trusted Types + `setTimeout` gates)
/// and install the 0-arg `TypeError` guard on `setTimeout`/`setInterval`.
pub(super) fn install_worker_csp_and_timers(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    resp_csp: &str,
    resp_csp_ro: &str,
    resp_ep: &str,
    resp_rt: &str,
) {
    super::csp_report_d2::install_reporting_interfaces_if_missing(scope, global);
    super::csp_report_d2::install_wasm_compile_streaming(scope, global);
    super::csp_report_d2::ensure_ops_fetch_hooked(scope, global);
    let mut eff_csp = resp_csp.to_string();
    let mut eff_ro = resp_csp_ro.to_string();
    let mut eff_ep = resp_ep.to_string();
    let mut eff_rt = resp_rt.to_string();
    if eff_csp.is_empty() && eff_ro.is_empty() {
        let loc_href = get_prop(scope, global, "location")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|l| get_prop(scope, l, "href"))
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let low = loc_href.trim_start().to_ascii_lowercase();
        if low.starts_with("blob:") || low.starts_with("data:") {
            if let Ok(guard) = inherited_csp_map().lock() {
                if let Some((c, ro, ep, rt)) = guard.get(&loc_href) {
                    eff_csp = c.clone();
                    eff_ro = ro.clone();
                    eff_ep = ep.clone();
                    eff_rt = rt.clone();
                }
            }
        }
        for (val, key) in [
            (&eff_csp, "_respCsp"),
            (&eff_ro, "_respCspReportOnly"),
            (&eff_ep, "_respReportingEndpoints"),
            (&eff_rt, "_respReportTo"),
        ] {
            if !val.is_empty() {
                let sv = v8_str(scope, val);
                let kv = v8_str(scope, key);
                let _ = global.define_own_property(
                    scope,
                    kv.into(),
                    sv.into(),
                    v8::PropertyAttribute::DONT_ENUM,
                );
            }
        }
    }
    if !eff_csp.is_empty() || !eff_ro.is_empty() || !eff_ep.is_empty() || !eff_rt.is_empty() {
        if let Some(ops) =
            get_prop(scope, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let a0 = v8_str(scope, &eff_csp);
            let a1 = v8_str(scope, &eff_ro);
            let a2 = v8_str(scope, &eff_ep);
            let a3 = v8_str(scope, &eff_rt);
            let _ = call_method(
                scope,
                ops,
                "op_csp_add_header",
                &[a0.into(), a1.into(), a2.into(), a3.into()],
            );
        }
    }
    let Some(fc) =
        get_prop(scope, global, "Function").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let src = r#"
        const origST = globalThis.setTimeout;
        const origSI = globalThis.setInterval;
        if (typeof origST === 'function') {
            globalThis.setTimeout = function setTimeout(handler, timeout) {
                if (arguments.length < 1) {
                    throw new TypeError("Failed to execute 'setTimeout' on 'WorkerGlobalScope': 1 argument required, but only 0 present.");
                }
                return origST.apply(globalThis, arguments);
            };
        }
        if (typeof origSI === 'function') {
            globalThis.setInterval = function setInterval(handler, timeout) {
                if (arguments.length < 1) {
                    throw new TypeError("Failed to execute 'setInterval' on 'WorkerGlobalScope': 1 argument required, but only 0 present.");
                }
                return origSI.apply(globalThis, arguments);
            };
        }
        const origFetch = globalThis.fetch;
        if (typeof origFetch === 'function') {
            const hasWorkerCsp = typeof globalThis.__diting_checkWorkerCsp === 'function';
            globalThis.fetch = function fetch(input, init) {
                let reqUrl = '';
                let reqOrigin = '';
                let workerOrigin = '';
                try {
                    const locHref = (globalThis.location && globalThis.location.href) || '';
                    workerOrigin = new URL(locHref).origin;
                    const raw = (input && typeof input === 'object' && 'url' in input) ? input.url : String(input);
                    const parsed = new URL(raw, locHref);
                    reqUrl = parsed.href;
                    reqOrigin = parsed.origin;
                } catch (_) {}
                const integ = (init && typeof init === 'object' && typeof init.integrity === 'string' && init.integrity)
                    || (input && typeof input === 'object' && typeof input.integrity === 'string' && input.integrity)
                    || '';
                if (integ && reqUrl && /^https?:/i.test(reqUrl) && globalThis.__diting_pendingFetchInteg instanceof Map) {
                    const q = globalThis.__diting_pendingFetchInteg.get(reqUrl) || [];
                    q.push(integ);
                    globalThis.__diting_pendingFetchInteg.set(reqUrl, q);
                }
                const p = origFetch.apply(this, arguments);
                if (!hasWorkerCsp) return p;
                return p.then(function(resp) {
                    if (resp && resp.redirected && resp.url && reqUrl && resp.url !== reqUrl) {
                        if (!globalThis.__diting_checkWorkerCsp('connect:redirect', resp.url, reqUrl)) {
                            throw new TypeError('Failed to fetch: Refused to connect because it violates Content Security Policy.');
                        }
                    }
                    return resp;
                }, function(err) {
                    const hasCsp = Boolean(globalThis._respCsp || globalThis._respCspReportOnly);
                    const ops = globalThis._OPS;
                    if (hasCsp && reqUrl && workerOrigin && reqOrigin === workerOrigin && ops && typeof ops.op_csp_fetch_url === 'function') {
                        return Promise.resolve(ops.op_csp_fetch_url(reqUrl, '', 'same-origin', '{}', workerOrigin, '\0about:client')).then(function(raw) {
                            try {
                                const info = JSON.parse(raw);
                                if (info && info.url && info.url !== reqUrl) {
                                    globalThis.__diting_checkWorkerCsp('connect:redirect', info.url, reqUrl);
                                }
                            } catch (_) {}
                            throw err;
                        }, function() {
                            throw err;
                        });
                    }
                    throw err;
                });
            };
        }
    "#;
    let body = v8_str(scope, src);
    let f_opt = crate::vm::with_internal_codegen_allowed(scope, |s| {
        fc.new_instance(s, &[body.into()])
            .and_then(|o| Local::<v8::Function>::try_from(Local::<v8::Value>::from(o)).ok())
    });
    if let Some(f) = f_opt {
        let _ = f.call(scope, global.into(), &[]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clear_inherited_local_worker_csp_empties_cached_entries() {
        {
            let mut guard = inherited_csp_map().lock().unwrap();
            guard.insert(
                "blob:https://example.test/worker-clear-test".to_string(),
                (
                    "default-src 'self'".to_string(),
                    String::new(),
                    String::new(),
                    String::new(),
                ),
            );
            assert!(!guard.is_empty());
        }
        clear_inherited_local_worker_csp();
        let guard = inherited_csp_map().lock().unwrap();
        assert!(guard.is_empty());
    }
}
