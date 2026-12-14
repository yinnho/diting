//! Worker & SharedWorker Content-Security-Policy enforcement, report-only
//! violation dispatching (`SecurityPolicyViolationEvent`), and Reporting API
//! (`Reporting-Endpoints` / `Report-To`) delivery.

use super::blob_form_d1e::{get_prop, set_prop, v8_str};
use super::worker_d1m::call_method;
use v8::Local;

fn cb_mark_skip_doc_csp(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments<'_>,
    _rv: v8::ReturnValue<'_>,
) {
    if let Ok(obj) = Local::<v8::Object>::try_from(args.get(0)) {
        super::v8_util::set_priv_bool(scope, obj, super::v8_util::PRIV_FETCH_SKIP_DOC_CSP, true);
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
    if !allowed {
        return false;
    }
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
                function parseEndpoints(reHdr, rtHdr, baseUrl) {
                    const map = Object.create(null);
                    if (typeof reHdr === 'string' && reHdr.trim()) {
                        const re = /([!#$%&'*+\-.^_`|~0-9A-Za-z]+)\s*=\s*"([^"]*)"/g;
                        let m;
                        while ((m = re.exec(reHdr)) !== null) {
                            try {
                                map[m[1]] = new URL(m[2], baseUrl).href;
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
                                            map[grp.group] = new URL(grp.endpoints[0].url, baseUrl).href;
                                        } catch (_) {}
                                    }
                                }
                            }
                        } catch (_) {}
                    }
                    return map;
                }
                function dispatchSpv(target, docUri, blockedUri, v, disposition) {
                    const EventCtor = globalThis.Event;
                    const SpvCtor = globalThis.SecurityPolicyViolationEvent;
                    if (typeof EventCtor !== 'function') return;
                    const ev = new EventCtor('securitypolicyviolation', { bubbles: false, cancelable: false });
                    if (SpvCtor && SpvCtor.prototype) {
                        try { Object.setPrototypeOf(ev, SpvCtor.prototype); } catch (_) {}
                    }
                    const fields = {
                        documentURI: docUri,
                        referrer: '',
                        blockedURI: blockedUri,
                        violatedDirective: v.violatedDirective || v.effectiveDirective || '',
                        effectiveDirective: v.effectiveDirective || '',
                        originalPolicy: v.originalPolicy || '',
                        disposition: disposition,
                        sourceFile: '',
                        statusCode: 200,
                        lineNumber: 0,
                        columnNumber: 0,
                        sample: '',
                    };
                    for (const k of Object.keys(fields)) {
                        try {
                            Object.defineProperty(ev, k, { value: fields[k], enumerable: true, configurable: true });
                        } catch (_) {}
                    }
                    try {
                        if (target && typeof target.dispatchEvent === 'function') {
                            target.dispatchEvent(ev);
                        }
                    } catch (_) {}
                }
                function sendReport(endpointUrl, docUri, blockedUri, v, disposition) {
                    const origFetch = globalThis.fetch;
                    if (typeof origFetch !== 'function' || !endpointUrl) return;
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
                            sourceFile: '',
                            sample: '',
                            disposition: disposition,
                            statusCode: 200,
                            lineNumber: 0,
                            columnNumber: 0,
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
                return function checkWorkerCsp(kind, targetUrl) {
                    const ops = globalThis._OPS;
                    if (!ops || typeof ops.op_csp_check_policy !== 'function') return true;
                    const csp = (owner && owner._respCsp) || '';
                    const cspRo = (owner && owner._respCspReportOnly) || '';
                    if (!csp && !cspRo) return true;
                    const docUri = String((surf && surf.location && surf.location.href) || (owner && owner._url) || '');
                    const blockedUri = String(targetUrl || '');
                    const endpoints = parseEndpoints(
                        owner && owner._respReportingEndpoints,
                        owner && owner._respReportTo,
                        docUri,
                    );
                    const target = et || surf;
                    let blocked = false;
                    if (csp) {
                        const raw = ops.op_csp_check_policy(csp, docUri, kind, blockedUri);
                        if (raw) {
                            try {
                                const list = JSON.parse(raw);
                                if (Array.isArray(list) && list.length > 0) {
                                    blocked = true;
                                    for (const v of list) {
                                        dispatchSpv(target, docUri, blockedUri, v, 'enforce');
                                        if (v.reportTo && endpoints[v.reportTo]) {
                                            sendReport(endpoints[v.reportTo], docUri, blockedUri, v, 'enforce');
                                        }
                                    }
                                }
                            } catch (_) {}
                        }
                    }
                    if (cspRo) {
                        const raw = ops.op_csp_check_policy(cspRo, docUri, kind, blockedUri);
                        if (raw) {
                            try {
                                const list = JSON.parse(raw);
                                if (Array.isArray(list) && list.length > 0) {
                                    for (const v of list) {
                                        dispatchSpv(target, docUri, blockedUri, v, 'report');
                                        if (v.reportTo && endpoints[v.reportTo]) {
                                            sendReport(endpoints[v.reportTo], docUri, blockedUri, v, 'report');
                                        }
                                    }
                                }
                            } catch (_) {}
                        }
                    }
                    return !blocked;
                };
            "#;
            let params: [Local<v8::Value>; 5] = [
                v8_str(scope, "surf").into(),
                v8_str(scope, "owner").into(),
                v8_str(scope, "et").into(),
                v8_str(scope, "markSkipDocCsp").into(),
                v8_str(scope, src).into(),
            ];
            let Some(f) = fc
                .new_instance(scope, &params)
                .and_then(|o| Local::<v8::Function>::try_from(Local::<v8::Value>::from(o)).ok())
            else {
                return;
            };
            super::v8_util::set_priv_val(scope, global, PRIV_FACTORY, f.into());
            f
        }
    };
    let Some(mark_fn) = v8::Function::new(scope, cb_mark_skip_doc_csp) else {
        return;
    };
    let et_v: Local<v8::Value> = et_opt
        .map(Into::into)
        .unwrap_or_else(|| v8::null(scope).into());
    if let Some(checker) = factory.call(
        scope,
        global.into(),
        &[surf.into(), owner.into(), et_v, mark_fn.into()],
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

/// Evaluate document-level `Content-Security-Policy-Report-Only` for `kind` /
/// `target_url` without blocking the request, dispatching
/// `SecurityPolicyViolationEvent` on `document` and sending Reporting API POSTs.
pub(super) fn report_doc_csp_report_only(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ops: Local<'_, v8::Object>,
    kind: &str,
    target_url: &str,
) {
    let kv = v8_str(scope, kind);
    let uv = v8_str(scope, target_url);
    let Some(raw_v) = call_method(
        scope,
        ops,
        "op_csp_doc_report_only_check",
        &[kv.into(), uv.into()],
    )
    .filter(|v| v.is_string() && v.boolean_value(scope)) else {
        return;
    };
    const PRIV_DELIVER: &str = "diting:deliver_doc_csp_report_only";
    let deliver = match super::v8_util::get_priv_val(scope, global, PRIV_DELIVER)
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
                let info;
                try { info = JSON.parse(rawJson); } catch (_) { return; }
                if (!info || !Array.isArray(info.violations) || info.violations.length === 0) return;
                const doc = globalThis.document;
                const docUri = String(info.docUrl || (globalThis.location && globalThis.location.href) || '');
                const bUri = String(blockedUri || '');
                const map = Object.create(null);
                if (typeof info.reportingEndpoints === 'string' && info.reportingEndpoints.trim()) {
                    const re = /([!#$%&'*+\-.^_`|~0-9A-Za-z]+)\s*=\s*"([^"]*)"/g;
                    let m;
                    while ((m = re.exec(info.reportingEndpoints)) !== null) {
                        try { map[m[1]] = new URL(m[2], docUri).href; } catch (_) {}
                    }
                }
                if (typeof info.reportTo === 'string' && info.reportTo.trim()) {
                    try {
                        const arr = JSON.parse('[' + info.reportTo + ']');
                        for (const grp of arr) {
                            if (grp && grp.group && Array.isArray(grp.endpoints) && grp.endpoints[0] && grp.endpoints[0].url && !map[grp.group]) {
                                try { map[grp.group] = new URL(grp.endpoints[0].url, docUri).href; } catch (_) {}
                            }
                        }
                    } catch (_) {}
                }
                const EventCtor = globalThis.Event;
                const SpvCtor = globalThis.SecurityPolicyViolationEvent;
                const origFetch = globalThis.fetch;
                for (const v of info.violations) {
                    if (doc && typeof doc.dispatchEvent === 'function' && typeof EventCtor === 'function') {
                        const ev = new EventCtor('securitypolicyviolation', { bubbles: true, cancelable: false, composed: true });
                        if (SpvCtor && SpvCtor.prototype) {
                            try { Object.setPrototypeOf(ev, SpvCtor.prototype); } catch (_) {}
                        }
                        const fields = {
                            documentURI: docUri,
                            referrer: (doc && doc.referrer) || '',
                            blockedURI: bUri,
                            violatedDirective: v.violatedDirective || v.effectiveDirective || '',
                            effectiveDirective: v.effectiveDirective || '',
                            originalPolicy: v.originalPolicy || '',
                            disposition: 'report',
                            sourceFile: '',
                            statusCode: 200,
                            lineNumber: 0,
                            columnNumber: 0,
                            sample: '',
                        };
                        for (const k of Object.keys(fields)) {
                            try { Object.defineProperty(ev, k, { value: fields[k], enumerable: true, configurable: true }); } catch (_) {}
                        }
                        try { doc.dispatchEvent(ev); } catch (_) {}
                    }
                    const ep = v.reportTo && map[v.reportTo];
                    if (ep && typeof origFetch === 'function') {
                        const payload = [{
                            type: 'csp-violation',
                            age: 0,
                            url: docUri,
                            user_agent: (globalThis.navigator && globalThis.navigator.userAgent) || '',
                            body: {
                                documentURL: docUri,
                                referrer: (doc && doc.referrer) || '',
                                blockedURL: bUri,
                                effectiveDirective: v.effectiveDirective || '',
                                originalPolicy: v.originalPolicy || '',
                                sourceFile: '',
                                sample: '',
                                disposition: 'report',
                                statusCode: 200,
                                lineNumber: 0,
                                columnNumber: 0,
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
                            const p = origFetch.call(globalThis, ep, reportInit);
                            if (p && typeof p.catch === 'function') p.catch(function () {});
                        } catch (_) {
                        } finally {
                            globalThis._initiatorHint = prevHint;
                        }
                    }
                }
            "#;
            let params: [Local<v8::Value>; 4] = [
                v8_str(scope, "rawJson").into(),
                v8_str(scope, "blockedUri").into(),
                v8_str(scope, "markSkipDocCsp").into(),
                v8_str(scope, src).into(),
            ];
            let Some(f) = fc
                .new_instance(scope, &params)
                .and_then(|o| Local::<v8::Function>::try_from(Local::<v8::Value>::from(o)).ok())
            else {
                return;
            };
            super::v8_util::set_priv_val(scope, global, PRIV_DELIVER, f.into());
            f
        }
    };
    let Some(mark_fn) = v8::Function::new(scope, cb_mark_skip_doc_csp) else {
        return;
    };
    let _ = deliver.call(scope, global.into(), &[raw_v, uv.into(), mark_fn.into()]);
}
