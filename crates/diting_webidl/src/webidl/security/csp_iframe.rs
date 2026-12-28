//! Per-iframe CSP enforcement helpers (`_runSrcdocScripts` wrapper & realm
//! CSP/Reporting hooks).

use crate::webidl::core::v8_helpers::{priv_set_fn, rv_opt};
use crate::webidl::core::v8_util::{
    as_arr, as_obj, idx_arr, idx_fn, idx_map, idx_obj, object_create, priv_get_bool, priv_set,
    prop_arr, prop_bool, prop_fn, prop_obj, set_prop_bool, set_prop_i32, set_prop_str, webidl_cb,
};
use std::collections::{HashSet, VecDeque};
use std::sync::{LazyLock, Mutex};

use crate::webidl::core::convert::{throw_dom_exception, throw_type_error};
use crate::webidl::fetch::blob_form::{call_global, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_core::{get_own_desc, obj_helpers};
use crate::webidl::finalize::finalize_window::{RawCb, define_accessor, make_native_fn};
use crate::webidl::window::tail_chrome157::make_ctor;
use crate::webidl::worker::worker_core::call_method;
use v8::{Local, Name, PropertyAttribute};

use super::dom_hook::{copy_str_fields, num_or_default, send_iframe_net_report};
use super::fetch_hook::{
    SimpleFetchReq, call_orig_fetch_simple, cb_eval_iframe_csp_action, def_hidden_rw,
    dispatch_simple_event, elem_attr_str, eval_iframe_csp_action, extract_raw_meta_csp,
    is_http_url, mk_rt_fn, nonce_of, qsa_objs, resolve_url_str, truthy_str,
};

/// Snapshot of a `blob:` URL creator's Policy Container (CSP3 / HTML §7.5.1).
#[derive(Clone, Debug, Default)]
pub struct BlobCspSnapshot {
    pub csp: String,
    pub csp_ro: String,
    pub meta_policies: Vec<String>,
    pub inherited_meta_policies: Vec<String>,
    pub required_csp: String,
    pub ep: String,
    pub rt: String,
    pub doc_url: String,
}

const MAX_BLOB_CSP_SNAPSHOTS: usize = 512;

static BLOB_CSP_REGISTRY: LazyLock<Mutex<VecDeque<(String, BlobCspSnapshot)>>> =
    LazyLock::new(|| Mutex::new(VecDeque::new()));

fn normalize_blob_key(url: &str) -> &str {
    url.split('#').next().unwrap_or(url).trim()
}

pub(crate) fn record_blob_csp_snapshot(url: &str, snap: BlobCspSnapshot) {
    let key = normalize_blob_key(url);
    if key.is_empty() {
        return;
    }
    let Ok(mut guard) = BLOB_CSP_REGISTRY.lock() else {
        return;
    };
    guard.retain(|(k, _)| k != key);
    if guard.len() >= MAX_BLOB_CSP_SNAPSHOTS {
        guard.pop_front();
    }
    guard.push_back((key.to_string(), snap));
}

pub fn lookup_blob_csp_snapshot(url: &str) -> Option<BlobCspSnapshot> {
    let key = normalize_blob_key(url);
    if key.is_empty() {
        return None;
    }
    let guard = BLOB_CSP_REGISTRY.lock().ok()?;
    guard
        .iter()
        .rev()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.clone())
}

fn read_str_arr(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    key: &str,
) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(arr) = prop_arr(scope, obj, key) {
        for i in 0..arr.length() {
            if let Some(s) = arr
                .get_index(scope, i)
                .filter(|v| v.boolean_value(scope))
                .and_then(|v| v.to_string(scope))
            {
                let t = s.to_rust_string_lossy(scope);
                if !t.trim().is_empty() {
                    out.push(t);
                }
            }
        }
    }
    out
}

pub(crate) fn has_iframe_csp_policies(
    scope: &mut v8::PinScope<'_, '_>,
    iframe_csp: Local<'_, v8::Object>,
) -> bool {
    !truthy_str(scope, iframe_csp, "csp").is_empty()
        || !truthy_str(scope, iframe_csp, "cspRo").is_empty()
        || prop_arr(scope, iframe_csp, "metaPolicies").is_some_and(|a| a.length() > 0)
        || prop_arr(scope, iframe_csp, "inheritedMetaPolicies").is_some_and(|a| a.length() > 0)
}

/// Capture the active creator's Policy Container when `URL.createObjectURL`
/// mints a `blob:` URL so subsequent navigations to that `blob:` URL inherit
/// the creator's CSP (not the target or embedder's CSP).
pub(crate) fn capture_blob_csp_for_url(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    blob_url: &str,
) {
    let entered_global = scope.get_entered_or_microtask_context().global(scope);
    let entered_win =
        crate::webidl::iframe::iframe_context::win_for_child_global(scope, entered_global);
    let creator_win = crate::webidl::iframe::iframe_win_native::current_realm_win(scope, global)
        .or(entered_win)
        .or_else(|| crate::webidl::iframe::iframe_nav::active_incumbent_window(scope, global));
    if let Some(cw) = creator_win.filter(|w| !w.strict_equals(global.into())) {
        let ic = prop_obj(scope, cw, "__diting_iframeCsp").or_else(|| {
            prop_obj(scope, cw, "document").and_then(|d| prop_obj(scope, d, "__diting_iframeCsp"))
        });
        let snap = if let Some(ic) = ic {
            BlobCspSnapshot {
                csp: truthy_str(scope, ic, "csp"),
                csp_ro: truthy_str(scope, ic, "cspRo"),
                meta_policies: read_str_arr(scope, ic, "metaPolicies"),
                inherited_meta_policies: read_str_arr(scope, ic, "inheritedMetaPolicies"),
                required_csp: truthy_str(scope, ic, "requiredCsp"),
                ep: truthy_str(scope, ic, "ep"),
                rt: truthy_str(scope, ic, "rt"),
                doc_url: truthy_str(scope, ic, "docUrl"),
            }
        } else {
            BlobCspSnapshot {
                doc_url: truthy_str(scope, cw, "_url"),
                ..BlobCspSnapshot::default()
            }
        };
        record_blob_csp_snapshot(blob_url, snap);
        return;
    }
    let mut snap = BlobCspSnapshot::default();
    if let Some(ops) = prop_obj(scope, global, "_OPS")
        && let Some(to) = prop_fn(scope, ops, "op_csp_get_serialized")
            .and_then(|f| f.call(scope, ops.into(), &[]))
            .and_then(as_obj)
    {
        snap.csp = truthy_str(scope, to, "csp");
        snap.csp_ro = truthy_str(scope, to, "cspRo");
        snap.ep = truthy_str(scope, to, "ep");
        snap.rt = truthy_str(scope, to, "rt");
    }
    snap.doc_url = prop_obj(scope, global, "location")
        .map(|l| truthy_str(scope, l, "href"))
        .unwrap_or_default();
    record_blob_csp_snapshot(blob_url, snap);
}

// ============================================================================
// Pure-Rust V8 per-iframe `_runSrcdocScripts` wrapper & realm helpers
// ============================================================================

pub(super) const IFRAME_HOOK_REFS: [RawCb; 9] = [
    cb_run_srcdoc_scripts_wrap,
    cb_iframe_doc_parse_html_unsafe,
    cb_iframe_loc_get,
    cb_iframe_loc_set,
    cb_named_frame_get,
    cb_iframe_websocket,
    cb_flush_iframe_spvs,
    cb_dispatch_iframe_spv_microtask,
    cb_queue_iframe_spvs,
];

fn dispatch_iframe_spv(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    doc_opt: Option<Local<'_, v8::Object>>,
    win_opt: Option<Local<'_, v8::Object>>,
    target_el_opt: Option<Local<'_, v8::Object>>,
    v: Local<'_, v8::Object>,
) {
    v8::tc_scope!(let tc, scope);
    let Some(ctor) = prop_fn(tc, global, "SecurityPolicyViolationEvent") else {
        return;
    };
    let disp = truthy_str(tc, v, "disposition");
    let init = v8::Object::new(tc);
    set_prop_bool(tc, init, "bubbles", true);
    set_prop_bool(tc, init, "composed", true);
    copy_str_fields(
        tc,
        v,
        init,
        &[
            ("documentURI", "documentURI"),
            ("referrer", "referrer"),
            ("blockedURI", "blockedURI"),
            ("violatedDirective", "violatedDirective"),
            ("effectiveDirective", "effectiveDirective"),
            ("originalPolicy", "originalPolicy"),
            ("sourceFile", "sourceFile"),
            ("sample", "sample"),
        ],
    );
    set_prop_str(
        tc,
        init,
        "disposition",
        if disp.is_empty() { "enforce" } else { &disp },
    );
    for (k, def) in [("statusCode", 200), ("lineNumber", 0), ("columnNumber", 0)] {
        let nv = num_or_default(tc, v, k, def);
        set_prop(tc, init, k, nv);
    }
    let ev_name = v8_str(tc, "securitypolicyviolation");
    if let Some(ev) = ctor.new_instance(tc, &[ev_name.into(), init.into()]) {
        {
            v8::tc_scope!(let itc, tc);
            for k in ["urlHash", "evalHash"] {
                let kk = v8_str(itc, k);
                let val_s = truthy_str(itc, v, k);
                let kv = v8_str(itc, &val_s);
                let _ =
                    ev.define_own_property(itc, kk.into(), kv.into(), PropertyAttribute::READ_ONLY);
            }
            if itc.has_caught() {
                diting_runtime::tc_reset_safe!(itc);
            }
        }
        let tgt = target_el_opt
            .filter(|o| prop_fn(tc, *o, "dispatchEvent").is_some())
            .or_else(|| doc_opt.filter(|o| prop_fn(tc, *o, "dispatchEvent").is_some()))
            .or(win_opt);
        if let Some(t) = tgt.filter(|o| prop_fn(tc, *o, "dispatchEvent").is_some()) {
            let _ = call_method(tc, t, "dispatchEvent", &[ev.into()]);
        }
        send_iframe_net_report(tc, global, doc_opt, win_opt, v);
    }
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
    }
}

webidl_cb!(fn cb_dispatch_iframe_spv_microtask(scope, global, args) {
    if let Some(arr) = as_arr(args.data())
        && let Some(v) = idx_obj(scope, arr, 3) {
            let d0 = idx_obj(scope, arr, 0);
            let w0 = idx_obj(scope, arr, 1);
            let t0 = idx_obj(scope, arr, 2);
            dispatch_iframe_spv(scope, global, d0, w0, t0, v);
        }
});

pub(super) fn queue_iframe_spvs(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    doc_val: Local<'_, v8::Value>,
    win_val: Local<'_, v8::Value>,
    target_val: Local<'_, v8::Value>,
    violations: Local<'_, v8::Array>,
) {
    let eff_tgt = if target_val.boolean_value(scope) {
        target_val
    } else {
        doc_val
    };
    for i in 0..violations.length() {
        if let Some(v) = violations.get_index(scope, i) {
            let pack = v8::Array::new(scope, 4);
            pack.set_index(scope, 0, doc_val);
            pack.set_index(scope, 1, win_val);
            pack.set_index(scope, 2, eff_tgt);
            pack.set_index(scope, 3, v);
            if let Some(cb) = mk_rt_fn(scope, cb_dispatch_iframe_spv_microtask, pack.into(), 0) {
                let _ = call_global(scope, global, "queueMicrotask", &[cb.into()]);
            }
        }
    }
}

webidl_cb!(fn cb_queue_iframe_spvs(scope, global, args) {
    if let Some(violations) = as_arr(args.get(3)) {
        queue_iframe_spvs(scope, global, args.get(0), args.get(1), args.get(2), violations);
    }
});

fn join_comma(a: &mut String, b: &str) {
    if !b.is_empty() {
        if !a.is_empty() {
            a.push_str(", ");
        }
        a.push_str(b);
    }
}

webidl_cb!(fn cb_iframe_doc_parse_html_unsafe(scope, global, args, mut rv) {
    if let (Some(doc_ctor), Some(p_fn)) = (
        as_obj(args.data()),
        prop_obj(scope, global, "Document").and_then(|d| prop_fn(scope, d, "parseHTMLUnsafe")),
    ) {
        rv_opt(&mut rv, p_fn.call(scope, doc_ctor.into(), &[args.get(0)]));
    }
});

webidl_cb!(fn cb_iframe_loc_get(scope, args, mut rv) {
    rv_opt(&mut rv, as_arr(args.data()).and_then(|h| h.get_index(scope, 0)));
});

webidl_cb!(fn cb_iframe_loc_set(scope, args) -> Option<()> {
    let holder = as_arr(args.data())?;
    let v = args.get(0);
    if as_obj(v).is_some_and(|vo| prop_bool(scope, vo, "_iframeEl")) {
        holder.set_index(scope, 0, v);
        return None;
    }
    if let Some(loc) = idx_obj(scope, holder, 0) {
        set_prop(scope, loc, "href", v);
    }
});

webidl_cb!(fn cb_named_frame_get(scope, args, mut rv) {
    if let Some(el) = as_obj(args.data()).filter(|e| prop_bool(scope, *e, "isConnected")) {
        rv_opt(&mut rv, get_prop(scope, el, "contentWindow"));
    }
});

webidl_cb!(fn cb_iframe_websocket(scope, global, args, mut rv) -> Option<()> {
    if !args.is_construct_call() {
        throw_type_error(scope, "Failed to construct 'WebSocket': Please use the 'new' operator.");
        return None;
    }
    let ctx = as_arr(args.data())?;
    let (Some(orig_ws), Some(ops), Some(iframe_csp), Some(doc), Some(win)) = (
        idx_fn(scope, ctx, 0),
        idx_obj(scope, ctx, 1),
        idx_obj(scope, ctx, 2),
        idx_obj(scope, ctx, 3),
        idx_obj(scope, ctx, 4),
    ) else {
        return None;
    };
    let url_arg = args.get(0);
    let raw_url = if url_arg.boolean_value(scope) {
        url_arg.to_string(scope).map(|s| s.to_rust_string_lossy(scope)).unwrap_or_default()
    } else {
        String::new()
    };
    let base = {
        let u = truthy_str(scope, iframe_csp, "docUrl");
        if !u.is_empty() {
            u
        } else {
            prop_obj(scope, global, "location").map(|l| truthy_str(scope, l, "href")).unwrap_or_default()
        }
    };
    let ws_base = if base.len() >= 4 && base.as_bytes()[..4].eq_ignore_ascii_case(b"http") {
        format!("ws{}", &base[4..])
    } else {
        base
    };
    let resolved = resolve_url_str(&raw_url, &ws_base);

    let payload = v8::Object::new(scope);
    set_prop_str(scope, payload, "kind", "connect");
    set_prop_str(scope, payload, "targetUrl", &resolved);
    set_prop_bool(scope, payload, "isInline", false);
    let chk = eval_iframe_csp_action(scope, global, ops, Some(iframe_csp), Some(doc), payload.into());
    queue_iframe_spvs(scope, global, doc.into(), win.into(), doc.into(), chk.violations);
    if chk.blocked {
        throw_dom_exception(
            scope,
            &format!("Refused to connect to '{resolved}' because it violates the document's Content Security Policy."),
            "SecurityError",
        );
        return None;
    }
    let inst = if args.length() > 1 {
        orig_ws.new_instance(scope, &[url_arg, args.get(1)])
    } else {
        orig_ws.new_instance(scope, &[url_arg])
    };
    rv_opt(&mut rv, inst);
});

webidl_cb!(fn cb_flush_iframe_spvs(scope, global, args) -> Option<()> {
    let pack = as_arr(args.data())?;
    let (doc, win) = (idx_obj(scope, pack, 0), idx_obj(scope, pack, 1));
    if let Some(errs) = idx_arr(scope, pack, 2) {
        for i in 0..errs.length() {
            if let Some(s) = idx_obj(scope, errs, i) {
                dispatch_simple_event(scope, global, s, "error");
            }
        }
    }
    if let Some(spvs) = idx_arr(scope, pack, 3) {
        for i in 0..spvs.length() {
            if let Some(pair) = idx_arr(scope, spvs, i)
                && let Some(v) = idx_obj(scope, pair, 1)
            {
                let tgt = idx_obj(scope, pair, 0);
                if let (Some(d), Some(t)) = (doc, tgt)
                    && truthy_str(scope, t, "localName").eq_ignore_ascii_case("script")
                    && is_http_url(&truthy_str(scope, v, "blockedURI"))
                    && let (_, Some(raw)) =
                        crate::webidl::iframe::iframe_scripts::script_src_or_svg_href(scope, t)
                    && !raw.trim().is_empty()
                {
                    let cur_base =
                        crate::webidl::iframe::iframe_scripts::iframe_doc_base_url(scope, global, d);
                    let resolved = resolve_url_str(raw.trim(), &cur_base);
                    let clean = resolved.split('#').next().unwrap_or(&resolved);
                    if is_http_url(clean) {
                        set_prop_str(scope, v, "blockedURI", clean);
                    }
                }
                dispatch_iframe_spv(scope, global, doc, win, tgt, v);
            }
        }
    }
});

fn push_deferred_spvs(
    scope: &mut v8::PinScope<'_, '_>,
    deferred: Local<'_, v8::Array>,
    target: Local<'_, v8::Object>,
    violations: Local<'_, v8::Array>,
) {
    for vi in 0..violations.length() {
        if let Some(v) = violations.get_index(scope, vi) {
            let pair = v8::Array::new(scope, 2);
            pair.set_index(scope, 0, target.into());
            pair.set_index(scope, 1, v);
            let dl = deferred.length();
            deferred.set_index(scope, dl, pair.into());
        }
    }
}

#[optimize(size)]
fn setup_iframe_csp_on_srcdoc<'s>(
    tc: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    ops: Local<'_, v8::Object>,
    iframe_resp_headers: Local<'_, v8::Map>,
    el: Local<'s, v8::Object>,
) {
    let (Some(doc), Some(win)) = (
        prop_obj(tc, el, "_iframeDoc"),
        prop_obj(tc, el, "_iframeWin"),
    ) else {
        return;
    };
    if let Some(restored) = prop_obj(tc, el, "_ditingRestoredIframeCsp") {
        let undef: Local<v8::Value> = v8::undefined(tc).into();
        set_prop(tc, el, "_ditingRestoredIframeCsp", undef);
        if prop_bool(tc, restored, "isLocal") {
            v8::tc_scope!(let itc, tc);
            def_hidden_rw(itc, doc, "__diting_iframeCsp", restored.into());
            def_hidden_rw(itc, win, "__diting_iframeCsp", restored.into());
            if itc.has_caught() {
                diting_runtime::tc_reset_safe!(itc);
                set_prop(itc, doc, "__diting_iframeCsp", restored.into());
                set_prop(itc, win, "__diting_iframeCsp", restored.into());
            }
            return;
        }
        let r_url = [truthy_str(tc, doc, "_url"), truthy_str(tc, doc, "URL")]
            .into_iter()
            .find(|s| !s.is_empty())
            .unwrap_or_default();
        crate::webidl::security::csp_eval_hash::refresh_network_iframe_cspee_on_history(
            tc,
            global,
            ops,
            iframe_resp_headers,
            el,
            &r_url,
            restored,
        );
    }
    let doc_url = [truthy_str(tc, doc, "_url"), truthy_str(tc, doc, "URL")]
        .into_iter()
        .find(|s| !s.is_empty())
        .unwrap_or_default();
    let is_local = doc_url.is_empty()
        || doc_url == "about:blank"
        || doc_url == "about:srcdoc"
        || doc_url.starts_with("blob:")
        || doc_url.starts_with("data:")
        || doc_url.starts_with("javascript:");
    let rec = (!doc_url.is_empty())
        .then(|| {
            let dk = v8_str(tc, &doc_url);
            iframe_resp_headers.get(tc, dk.into()).and_then(as_obj)
        })
        .flatten();

    let mut csp = rec.map(|r| truthy_str(tc, r, "csp")).unwrap_or_default();
    let mut csp_ro = rec.map(|r| truthy_str(tc, r, "cspRo")).unwrap_or_default();
    let mut required_csp = get_prop(tc, el, "__diting_activeRequiredCsp")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(tc))
        .unwrap_or_else(|| {
            rec.map(|r| truthy_str(tc, r, "requiredCsp"))
                .unwrap_or_default()
        });
    let mut ep = rec.map(|r| truthy_str(tc, r, "ep")).unwrap_or_default();
    let mut rt = rec.map(|r| truthy_str(tc, r, "rt")).unwrap_or_default();
    let ip_enf = rec.map(|r| truthy_str(tc, r, "ipEnf")).unwrap_or_default();
    let ip_ro = rec.map(|r| truthy_str(tc, r, "ipRo")).unwrap_or_default();

    let is_blob_url = doc_url.len() >= 5 && doc_url.as_bytes()[..5].eq_ignore_ascii_case(b"blob:");
    let is_srcdoc_url = doc_url == "about:srcdoc";
    let mut effective_doc_url = doc_url.clone();
    let mut inherited_meta_policies: Vec<String> = Vec::new();
    let mut seen_inh_meta: HashSet<String> = HashSet::new();
    let mut push_inh_meta = |raw: &str| {
        let t = raw.trim();
        if !t.is_empty() && seen_inh_meta.insert(t.to_string()) {
            inherited_meta_policies.push(t.to_string());
        }
    };
    let nav_initiator = if is_local && !is_blob_url && !is_srcdoc_url {
        let ini = prop_obj(tc, el, "_ditingNavInitiatorWin");
        if ini.is_some() {
            let undef: Local<v8::Value> = v8::undefined(tc).into();
            set_prop(tc, el, "_ditingNavInitiatorWin", undef);
        }
        ini
    } else {
        None
    };
    if is_local {
        if is_blob_url {
            if let Some(snap) = lookup_blob_csp_snapshot(&doc_url) {
                if is_http_url(&snap.doc_url) {
                    effective_doc_url = snap.doc_url;
                } else if let Some(h) = prop_obj(tc, global, "location")
                    .map(|l| truthy_str(tc, l, "href"))
                    .filter(|h| is_http_url(h))
                {
                    effective_doc_url = h;
                }
                join_comma(&mut csp, &snap.csp);
                join_comma(&mut csp_ro, &snap.csp_ro);
                if required_csp.is_empty() {
                    required_csp = snap.required_csp;
                }
                if ep.is_empty() {
                    ep = snap.ep;
                }
                if rt.is_empty() {
                    rt = snap.rt;
                }
                for mp in snap
                    .inherited_meta_policies
                    .iter()
                    .chain(snap.meta_policies.iter())
                {
                    push_inh_meta(mp);
                }
            }
        } else {
            let src_win = nav_initiator.or_else(|| prop_obj(tc, el, "_parentWin"));
            let src_is_top = src_win.is_none_or(|w| w.strict_equals(global.into()));
            let pcsp = if src_is_top {
                None
            } else {
                src_win.and_then(|p| {
                    prop_obj(tc, p, "__diting_iframeCsp").or_else(|| {
                        prop_obj(tc, p, "document")
                            .and_then(|d| prop_obj(tc, d, "__diting_iframeCsp"))
                    })
                })
            };
            if let Some(pdu) = pcsp
                .map(|pc| truthy_str(tc, pc, "docUrl"))
                .filter(|u| is_http_url(u))
            {
                effective_doc_url = pdu;
            } else if let Some(h) = prop_obj(tc, global, "location")
                .map(|l| truthy_str(tc, l, "href"))
                .filter(|h| is_http_url(h))
            {
                effective_doc_url = h;
            }
            if let Some(pc) = pcsp {
                join_comma(&mut csp, &truthy_str(tc, pc, "csp"));
                join_comma(&mut csp_ro, &truthy_str(tc, pc, "cspRo"));
                if required_csp.is_empty() {
                    required_csp = truthy_str(tc, pc, "requiredCsp");
                }
                if ep.is_empty() {
                    ep = truthy_str(tc, pc, "ep");
                }
                if rt.is_empty() {
                    rt = truthy_str(tc, pc, "rt");
                }
                for mp in read_str_arr(tc, pc, "inheritedMetaPolicies")
                    .into_iter()
                    .chain(read_str_arr(tc, pc, "metaPolicies"))
                {
                    push_inh_meta(&mp);
                }
            } else if src_is_top
                && let Some(to) = prop_fn(tc, ops, "op_csp_get_serialized")
                    .and_then(|f| f.call(tc, ops.into(), &[]))
                    .and_then(as_obj)
            {
                join_comma(&mut csp, &truthy_str(tc, to, "csp"));
                join_comma(&mut csp_ro, &truthy_str(tc, to, "cspRo"));
                if ep.is_empty() {
                    ep = truthy_str(tc, to, "ep");
                }
                if rt.is_empty() {
                    rt = truthy_str(tc, to, "rt");
                }
            }
        }
        let active_req = truthy_str(tc, el, "__diting_activeRequiredCsp");
        if !active_req.is_empty() {
            join_comma(&mut csp, &active_req);
            if required_csp.is_empty() {
                required_csp = active_req;
            }
        }
    }

    let mut meta_policies: Vec<String> = Vec::new();
    let mut seen_meta: HashSet<String> = HashSet::new();
    let mut push_meta = |raw: &str| {
        let t = raw.trim();
        if !t.is_empty() && seen_meta.insert(t.to_string()) {
            meta_policies.push(t.to_string());
        }
    };
    if let Some(rm) = rec.and_then(|r| prop_arr(tc, r, "rawMetaPolicies")) {
        for i in 0..rm.length() {
            if let Some(s) = rm
                .get_index(tc, i)
                .filter(|v| v.boolean_value(tc))
                .and_then(|v| v.to_string(tc))
            {
                push_meta(&s.to_rust_string_lossy(tc));
            }
        }
    }
    if doc_url == "about:srcdoc" && priv_get_bool(tc, global, b"diting#g:cspMetaHookInstalled") {
        for mp in extract_raw_meta_csp(&elem_attr_str(tc, el, "srcdoc")) {
            push_meta(&mp);
        }
    }
    let root = prop_obj(tc, doc, "_root");
    if let Some(r) = root.filter(|r| prop_fn(tc, *r, "querySelectorAll").is_some()) {
        for m in qsa_objs(tc, r, "meta") {
            if elem_attr_str(tc, m, "http-equiv")
                .trim()
                .eq_ignore_ascii_case("content-security-policy")
            {
                push_meta(&elem_attr_str(tc, m, "content"));
            }
        }
    }

    let mp_arr = v8::Array::new(tc, meta_policies.len() as i32);
    for (idx, mp) in meta_policies.iter().enumerate() {
        let sv = v8_str(tc, mp);
        mp_arr.set_index(tc, idx as u32, sv.into());
    }
    let inh_mp_arr = v8::Array::new(tc, inherited_meta_policies.len() as i32);
    for (idx, mp) in inherited_meta_policies.iter().enumerate() {
        let sv = v8_str(tc, mp);
        inh_mp_arr.set_index(tc, idx as u32, sv.into());
    }
    let final_doc_url = [
        effective_doc_url,
        doc_url.clone(),
        prop_obj(tc, global, "location")
            .map(|l| truthy_str(tc, l, "href"))
            .unwrap_or_default(),
    ]
    .into_iter()
    .find(|s| !s.is_empty())
    .unwrap_or_default();

    let iframe_csp = v8::Object::new(tc);
    set_prop_str(tc, iframe_csp, "docUrl", &final_doc_url);
    set_prop_str(tc, iframe_csp, "ownDocUrl", &doc_url);
    set_prop_bool(tc, iframe_csp, "isLocal", is_local);
    let raw_resp_csp = rec
        .map(|r| truthy_str(tc, r, "rawRespCsp"))
        .unwrap_or_default();
    set_prop_str(tc, iframe_csp, "csp", &csp);
    set_prop_str(tc, iframe_csp, "rawRespCsp", &raw_resp_csp);
    set_prop_str(tc, iframe_csp, "cspRo", &csp_ro);
    set_prop(tc, iframe_csp, "metaPolicies", mp_arr.into());
    set_prop(tc, iframe_csp, "inheritedMetaPolicies", inh_mp_arr.into());
    set_prop_str(tc, iframe_csp, "requiredCsp", &required_csp);
    set_prop_str(tc, iframe_csp, "ep", &ep);
    set_prop_str(tc, iframe_csp, "rt", &rt);
    set_prop_str(tc, iframe_csp, "ipEnf", &ip_enf);
    set_prop_str(tc, iframe_csp, "ipRo", &ip_ro);
    {
        v8::tc_scope!(let itc, tc);
        def_hidden_rw(itc, doc, "__diting_iframeCsp", iframe_csp.into());
        def_hidden_rw(itc, win, "__diting_iframeCsp", iframe_csp.into());
        if itc.has_caught() {
            diting_runtime::tc_reset_safe!(itc);
            set_prop(itc, doc, "__diting_iframeCsp", iframe_csp.into());
            set_prop(itc, win, "__diting_iframeCsp", iframe_csp.into());
        }
    }

    // Per-iframe `Document` metadata + `parseHTMLUnsafe`.
    {
        v8::tc_scope!(let itc, tc);
        if let Some(g_doc) = prop_fn(itc, global, "Document") {
            let g_obj: Local<v8::Object> = g_doc.into();
            let cur_wdoc = prop_obj(itc, win, "Document");
            let doc_ctor = match cur_wdoc {
                Some(wd) if !wd.strict_equals(g_obj.into()) => Some(wd),
                _ => object_create(itc, g_obj),
            };
            if let Some(dc) = doc_ctor {
                def_hidden_rw(itc, dc, "__diting_iframeCsp", iframe_csp.into());
                def_hidden_rw(itc, dc, "__diting_iframeDoc", doc.into());
                def_hidden_rw(itc, dc, "__diting_iframeWin", win.into());
                if let Some(phu) = make_native_fn(
                    itc,
                    cb_iframe_doc_parse_html_unsafe,
                    "parseHTMLUnsafe",
                    1,
                    Some(dc.into()),
                ) {
                    def_hidden_rw(itc, dc, "parseHTMLUnsafe", phu.into());
                }
                if cur_wdoc.is_none_or(|wd| !wd.strict_equals(dc.into())) {
                    v8::tc_scope!(let d2, itc);
                    def_hidden_rw(d2, win, "Document", dc.into());
                    if d2.has_caught() {
                        diting_runtime::tc_reset_safe!(d2);
                        set_prop(d2, win, "Document", dc.into());
                    }
                }
            }
        }
        if itc.has_caught() {
            diting_runtime::tc_reset_safe!(itc);
        }
    }

    // Non-configurable `win.name`, `win.location` setter, named-frame getter on `pwin`.
    {
        v8::tc_scope!(let itc, tc);
        if let Some(h) = obj_helpers(itc, global) {
            let fname = elem_attr_str(itc, el, "name");
            let name_k: Local<Name> = v8_str(itc, "name").into();
            if truthy_str(itc, win, "name").is_empty() && !fname.is_empty() {
                let nv = v8_str(itc, &fname);
                let _ = win.set(itc, name_k.into(), nv.into());
            }
            let loc_k: Local<Name> = v8_str(itc, "location").into();
            if let Some(ld) = get_own_desc(itc, &h, win, loc_k) {
                let vk = v8_str(itc, "value");
                if prop_bool(itc, ld, "configurable")
                    && ld.has(itc, vk.into()) == Some(true)
                    && let Some(loc_obj) = prop_obj(itc, ld, "value")
                {
                    let holder = v8::Array::new(itc, 1);
                    holder.set_index(itc, 0, loc_obj.into());
                    let gf = make_native_fn(
                        itc,
                        cb_iframe_loc_get,
                        "get location",
                        0,
                        Some(holder.into()),
                    );
                    let sf = make_native_fn(
                        itc,
                        cb_iframe_loc_set,
                        "set location",
                        1,
                        Some(holder.into()),
                    );
                    define_accessor(itc, &h, win, loc_k, gf, sf, true, true);
                }
            }
            if !fname.is_empty() {
                let pwin = prop_obj(itc, el, "_parentWin").unwrap_or(global);
                if !pwin.strict_equals(global.into()) {
                    let fk: Local<Name> = v8_str(itc, &fname).into();
                    let pd = get_own_desc(itc, &h, pwin, fk);
                    let can_def = pd.is_none_or(|d| {
                        prop_bool(itc, d, "configurable")
                            && prop_obj(itc, d, "get")
                                .is_some_and(|g| prop_bool(itc, g, "_ditingNamedFrame"))
                    });
                    if can_def
                        && let Some(g) =
                            make_native_fn(itc, cb_named_frame_get, "", 0, Some(el.into()))
                    {
                        set_prop_bool(itc, g.into(), "_ditingNamedFrame", true);
                        define_accessor(itc, &h, pwin, fk, Some(g), None, false, true);
                    }
                }
            }
        }
        if itc.has_caught() {
            diting_runtime::tc_reset_safe!(itc);
        }
    }

    // Stamp iframe CSP metadata onto isolated TrustedTypePolicyFactory.
    {
        v8::tc_scope!(let itc, tc);
        if let Some(ftt) = prop_obj(itc, win, "trustedTypes")
            && !get_prop(itc, global, "trustedTypes").is_some_and(|gtt| ftt.strict_equals(gtt))
        {
            def_hidden_rw(itc, ftt, "__diting_iframeCsp", iframe_csp.into());
            def_hidden_rw(itc, ftt, "__diting_iframeDoc", doc.into());
            def_hidden_rw(itc, ftt, "__diting_iframeWin", win.into());
        }
        if itc.has_caught() {
            diting_runtime::tc_reset_safe!(itc);
        }
    }

    if !doc_url.is_empty() && !is_local {
        let dk = v8_str(tc, &doc_url);
        if !iframe_resp_headers.has(tc, dk.into()).unwrap_or(false) {
            let _ = iframe_resp_headers.set(tc, dk.into(), iframe_csp.into());
        }
    }
    if csp.is_empty() && csp_ro.is_empty() && meta_policies.is_empty() {
        return;
    }

    // Wrap iframe `win.WebSocket`.
    if let Some(g_ws) = prop_fn(tc, global, "WebSocket") {
        let win_ws = prop_fn(tc, win, "WebSocket");
        if !win_ws.is_some_and(|w| prop_bool(tc, w.into(), "__ditingCspWrapped")) {
            let orig_ws = win_ws.unwrap_or(g_ws);
            let ctx = v8::Array::new(tc, 5);
            ctx.set_index(tc, 0, orig_ws.into());
            ctx.set_index(tc, 1, ops.into());
            ctx.set_index(tc, 2, iframe_csp.into());
            ctx.set_index(tc, 3, doc.into());
            ctx.set_index(tc, 4, win.into());
            if let Some(wws) = make_ctor(tc, cb_iframe_websocket, "WebSocket", 2, Some(ctx.into()))
            {
                let wws_obj: Local<v8::Object> = wws.into();
                if let Some(proto) = get_prop(tc, orig_ws.into(), "prototype") {
                    set_prop(tc, wws_obj, "prototype", proto);
                }
                for (k, v) in [
                    ("CONNECTING", 0),
                    ("OPEN", 1),
                    ("CLOSING", 2),
                    ("CLOSED", 3),
                ] {
                    set_prop_i32(tc, wws_obj, k, v);
                }
                set_prop_bool(tc, wws_obj, "__ditingCspWrapped", true);
                v8::tc_scope!(let itc, tc);
                set_prop(itc, win, "WebSocket", wws_obj.into());
                if itc.has_caught() {
                    diting_runtime::tc_reset_safe!(itc);
                }
            }
        }
    }

    // Enforce HTTP CSP `sandbox` without `allow-scripts`.
    let sandbox_blocks = !csp.is_empty() && {
        let p = v8::Object::new(tc);
        set_prop_str(tc, p, "kind", "sandbox-check");
        eval_iframe_csp_action(tc, global, ops, Some(iframe_csp), Some(doc), p.into()).blocked
    };
    if sandbox_blocks
        && let Some(r) = root.filter(|r| prop_fn(tc, *r, "querySelectorAll").is_some())
    {
        for s in qsa_objs(tc, r, "script") {
            set_prop_bool(tc, s, "_ditingIframeScriptStarted", true);
        }
    }

    // Enforce CSP on parser-inserted `<base[href]>`, `<script>`, and `<style>` elements in the iframe.
    let deferred_spvs = v8::Array::new(tc, 0);
    let deferred_errs = v8::Array::new(tc, 0);
    let doc_fallback_url = if !final_doc_url.is_empty() && is_http_url(&final_doc_url) {
        final_doc_url.clone()
    } else {
        prop_obj(tc, global, "location")
            .map(|l| truthy_str(tc, l, "href"))
            .unwrap_or_default()
    };
    if crate::dom_wrapper::with_fast_dom_tree(tc, |h| h.0.may_have_base()).unwrap_or(true)
        && let Some(r) = root.filter(|r| prop_fn(tc, *r, "querySelectorAll").is_some())
    {
        for b in qsa_objs(tc, r, "base[href]") {
            let raw_href = elem_attr_str(tc, b, "href");
            let trimmed = raw_href.trim();
            if trimmed.is_empty() {
                continue;
            }
            let target_url = resolve_url_str(trimmed, &doc_fallback_url);
            let p = v8::Object::new(tc);
            set_prop_str(tc, p, "kind", "base-uri");
            set_prop_str(tc, p, "targetUrl", &target_url);
            set_prop_bool(tc, p, "isInline", false);
            let chk =
                eval_iframe_csp_action(tc, global, ops, Some(iframe_csp), Some(doc), p.into());
            push_deferred_spvs(tc, deferred_spvs, b, chk.violations);
            if chk.blocked {
                set_prop_bool(tc, b, "_ditingCspBaseBlocked", true);
            }
        }
    }
    let db = truthy_str(tc, doc, "baseURI");
    let base_uri = if is_http_url(&db) {
        db
    } else if !final_doc_url.is_empty() {
        final_doc_url
    } else {
        prop_obj(tc, global, "location")
            .map(|l| truthy_str(tc, l, "href"))
            .unwrap_or_default()
    };

    if !sandbox_blocks
        && let Some(r) = root.filter(|r| prop_fn(tc, *r, "querySelectorAll").is_some())
    {
        for s in qsa_objs(tc, r, "script") {
            if prop_bool(tc, s, "_ditingIframeScriptStarted") {
                continue;
            }
            let ty = elem_attr_str(tc, s, "type").trim().to_ascii_lowercase();
            if !ty.is_empty()
                && !matches!(
                    ty.as_str(),
                    "text/javascript"
                        | "module"
                        | "application/javascript"
                        | "application/ecmascript"
                        | "importmap"
                )
            {
                continue;
            }
            let raw_src_attr = crate::webidl::iframe::iframe_scripts::script_src_or_svg_href(tc, s)
                .1
                .unwrap_or_default();
            let (raw_trimmed, nonce) = (raw_src_attr.trim(), nonce_of(tc, s));
            if !raw_trimmed.is_empty() {
                let target_url = resolve_url_str(raw_trimmed, &base_uri);
                let p = v8::Object::new(tc);
                set_prop_str(tc, p, "kind", "script");
                set_prop_str(tc, p, "targetUrl", &target_url);
                set_prop_str(tc, p, "rawSrc", &raw_src_attr);
                set_prop_str(tc, p, "nonce", &nonce);
                let integ = elem_attr_str(tc, s, "integrity");
                set_prop_str(tc, p, "integrity", &integ);
                set_prop_bool(tc, p, "isInline", false);
                let chk =
                    eval_iframe_csp_action(tc, global, ops, Some(iframe_csp), Some(doc), p.into());
                push_deferred_spvs(tc, deferred_spvs, s, chk.violations);
                if chk.blocked {
                    set_prop_bool(tc, s, "_ditingIframeScriptStarted", true);
                    let el_len = deferred_errs.length();
                    deferred_errs.set_index(tc, el_len, s.into());
                } else {
                    super::fetch_hook::record_iframe_parser_script_meta(
                        tc,
                        global,
                        &target_url,
                        doc,
                        win,
                        iframe_csp,
                        s,
                        &raw_src_attr,
                        &nonce,
                        &integ,
                    );
                }
            } else {
                let txt = truthy_str(tc, s, "textContent");
                if txt.is_empty() {
                    continue;
                }
                let p = v8::Object::new(tc);
                set_prop_str(tc, p, "kind", "script");
                set_prop_bool(tc, p, "isInline", true);
                set_prop_str(tc, p, "inlineCode", &txt);
                set_prop_str(tc, p, "nonce", &nonce);
                let chk =
                    eval_iframe_csp_action(tc, global, ops, Some(iframe_csp), Some(doc), p.into());
                push_deferred_spvs(tc, deferred_spvs, s, chk.violations);
                if chk.blocked {
                    set_prop_bool(tc, s, "_ditingIframeScriptStarted", true);
                }
            }
        }
        for st in qsa_objs(tc, r, "style") {
            let txt = truthy_str(tc, st, "textContent");
            if txt.is_empty() {
                continue;
            }
            let p = v8::Object::new(tc);
            set_prop_str(tc, p, "kind", "style");
            set_prop_bool(tc, p, "isInline", true);
            set_prop_str(tc, p, "inlineCode", &txt);
            let st_nonce = nonce_of(tc, st);
            set_prop_str(tc, p, "nonce", &st_nonce);
            let chk =
                eval_iframe_csp_action(tc, global, ops, Some(iframe_csp), Some(doc), p.into());
            push_deferred_spvs(tc, deferred_spvs, st, chk.violations);
            if chk.blocked {
                v8::tc_scope!(let itc, tc);
                set_prop_str(itc, st, "textContent", "");
                if itc.has_caught() {
                    diting_runtime::tc_reset_safe!(itc);
                }
            }
        }
    }

    if let Some(xslt_arr) = rec.and_then(|r| prop_arr(tc, r, "xmlXsltHrefs")) {
        for xi in 0..xslt_arr.length() {
            let Some(raw_href) = xslt_arr
                .get_index(tc, xi)
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(tc))
                .filter(|s| !s.trim().is_empty())
            else {
                continue;
            };
            let target_url = resolve_url_str(raw_href.trim(), &base_uri);
            let p = v8::Object::new(tc);
            set_prop_str(tc, p, "kind", "script");
            set_prop_str(tc, p, "targetUrl", &target_url);
            set_prop_bool(tc, p, "isInline", false);
            let chk =
                eval_iframe_csp_action(tc, global, ops, Some(iframe_csp), Some(doc), p.into());
            push_deferred_spvs(tc, deferred_spvs, doc, chk.violations);
            if !chk.blocked
                && is_http_url(&target_url)
                && let Some(orig_op) =
                    crate::webidl::core::v8_util::priv_get_fn(tc, global, b"diting#g:origOpFetch")
            {
                let emp = v8_str(tc, "");
                let req = SimpleFetchReq {
                    url: &target_url,
                    method: "GET",
                    hdrs: "{}",
                    mode: "same-origin",
                };
                if let Some(fp) = call_orig_fetch_simple(tc, global, orig_op, &req, emp.into())
                    .and_then(|r| crate::webidl::core::v8_util::promise_resolve(tc, global, r))
                    .and_then(as_obj)
                {
                    let cfg = v8::Array::new(tc, 5);
                    let uv = v8_str(tc, &target_url);
                    cfg.set_index(tc, 0, ops.into());
                    cfg.set_index(tc, 1, iframe_csp.into());
                    cfg.set_index(tc, 2, doc.into());
                    cfg.set_index(tc, 3, win.into());
                    cfg.set_index(tc, 4, uv.into());
                    if let Some(then_cb) =
                        mk_rt_fn(tc, super::cb_iframe_xslt_fetched, cfg.into(), 1)
                        && let Some(p2) =
                            call_method(tc, fp, "then", &[then_cb.into()]).and_then(as_obj)
                    {
                        let undef: Local<v8::Value> = v8::undefined(tc).into();
                        if let Some(noop) =
                            mk_rt_fn(tc, crate::webidl::core::v8_util::cb_noop, undef, 0)
                        {
                            let _ = call_method(tc, p2, "catch", &[noop.into()]);
                        }
                    }
                }
            }
        }
    }

    for i in 0..deferred_spvs.length() {
        if let Some(v) = idx_arr(tc, deferred_spvs, i).and_then(|p| idx_obj(tc, p, 1)) {
            send_iframe_net_report(tc, global, Some(doc), Some(win), v);
        }
    }
    if (deferred_spvs.length() > 0 || deferred_errs.length() > 0)
        && prop_fn(tc, doc, "addEventListener").is_some()
    {
        let pack = v8::Array::new(tc, 4);
        pack.set_index(tc, 0, doc.into());
        pack.set_index(tc, 1, win.into());
        pack.set_index(tc, 2, deferred_errs.into());
        pack.set_index(tc, 3, deferred_spvs.into());
        if let Some(cb) = make_native_fn(
            tc,
            cb_flush_iframe_spvs,
            "_ditingFlushIframeSpvs",
            0,
            Some(pack.into()),
        ) {
            let opts = v8::Object::new(tc);
            set_prop_bool(tc, opts, "once", true);
            let ev_n = v8_str(tc, "DOMContentLoaded");
            let _ = call_method(
                tc,
                doc,
                "addEventListener",
                &[ev_n.into(), cb.into(), opts.into()],
            );
        }
    }
}

webidl_cb!(fn cb_run_srcdoc_scripts_wrap(scope, global, args, mut rv) -> Option<()> {
    let cfg = as_arr(args.data())?;
    let (Some(orig_run), Some(ops), Some(iframe_resp_headers)) = (
        idx_fn(scope, cfg, 0),
        idx_obj(scope, cfg, 1),
        idx_map(scope, cfg, 2),
    ) else {
        return None;
    };
    if let Some(el) = as_obj(args.get(0)) {
        v8::tc_scope!(let tc, scope);
        setup_iframe_csp_on_srcdoc(tc, global, ops, iframe_resp_headers, el);
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
        }
    }
    let fwd: Vec<Local<v8::Value>> = (0..args.length()).map(|i| args.get(i)).collect();
    rv_opt(&mut rv, orig_run.call(scope, args.this().into(), &fwd));
});

pub(super) fn install_iframe_csp_hooks<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    ops: Local<'s, v8::Object>,
    iframe_resp_headers: Local<'s, v8::Map>,
) {
    priv_set_fn(
        scope,
        global,
        b"diting#g:queueIframeSpvs",
        "queueIframeSpvs",
        4,
        cb_queue_iframe_spvs,
    );
    if let Some(f) = make_native_fn(
        scope,
        cb_eval_iframe_csp_action,
        "evalIframeCspAction",
        5,
        Some(ops.into()),
    ) {
        priv_set(scope, global, b"diting#g:evalIframeCspAction", f.into());
    }
    if let Some(orig_run) = prop_fn(scope, global, "_runSrcdocScripts")
        .filter(|f| !prop_bool(scope, (*f).into(), "__ditingCspWrapped"))
    {
        let cfg = v8::Array::new(scope, 3);
        cfg.set_index(scope, 0, orig_run.into());
        cfg.set_index(scope, 1, ops.into());
        cfg.set_index(scope, 2, iframe_resp_headers.into());
        if let Some(w) = make_native_fn(
            scope,
            cb_run_srcdoc_scripts_wrap,
            "_runSrcdocScripts",
            2,
            Some(cfg.into()),
        ) {
            set_prop_bool(scope, w.into(), "__ditingCspWrapped", true);
            set_prop(scope, global, "_runSrcdocScripts", w.into());
        }
    }
}

/// Eagerly initialize the CSP Policy Container on an iframe or auxiliary popup
/// element (`about:blank`, `about:srcdoc`, `blob:`, `data:`, `javascript:`) so
/// initial/transient documents inherit parent CSP immediately before scripts run.
pub(crate) fn init_iframe_csp_for_el(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) {
    super::fetch_hook::ensure_ops_fetch_hooked(scope, global);
    let Some(ops) = prop_obj(scope, global, "_OPS") else {
        return;
    };
    let iframe_resp_headers =
        crate::webidl::core::v8_util::priv_get(scope, global, b"diting#g:iframeRespHeaders")
            .and_then(crate::webidl::core::v8_util::as_map)
            .unwrap_or_else(|| v8::Map::new(scope));
    v8::tc_scope!(let tc, scope);
    let el_l = Local::new(tc, el);
    setup_iframe_csp_on_srcdoc(tc, global, ops, iframe_resp_headers, el_l);
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
    }
}

/// Append a dynamically inserted `<meta http-equiv="Content-Security-Policy">`
/// content string to an iframe document's local Policy Container (`metaPolicies`).
pub(crate) fn append_iframe_meta_csp(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
    content: &str,
) {
    let trimmed = content.trim();
    if trimmed.is_empty() {
        return;
    }
    let ic = prop_obj(scope, doc, "__diting_iframeCsp").or_else(|| {
        let el = prop_obj(scope, doc, "_iframeEl")?;
        init_iframe_csp_for_el(scope, global, el);
        prop_obj(scope, doc, "__diting_iframeCsp")
    });
    let Some(iframe_csp) = ic else {
        return;
    };
    let mp_arr = match prop_arr(scope, iframe_csp, "metaPolicies") {
        Some(a) => a,
        None => {
            let a = v8::Array::new(scope, 0);
            set_prop(scope, iframe_csp, "metaPolicies", a.into());
            a
        }
    };
    for i in 0..mp_arr.length() {
        if let Some(s) = mp_arr
            .get_index(scope, i)
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            && s == trimmed
        {
            return;
        }
    }
    let idx = mp_arr.length();
    let sv = v8_str(scope, trimmed);
    mp_arr.set_index(scope, idx, sv.into());
}

/// Evaluate an iframe subresource/navigation CSP check (`img`, `frame`, `style`,
/// `connect`, etc.) against `owner_doc`'s local Policy Container and queue any
/// resulting `securitypolicyviolation` events inside the iframe realm.
pub(crate) fn check_iframe_subresource_csp(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    owner_doc: Local<'_, v8::Object>,
    target_el: Option<Local<'_, v8::Object>>,
    kind: &str,
    url: &str,
) -> bool {
    let ic = prop_obj(scope, owner_doc, "__diting_iframeCsp").or_else(|| {
        let el = prop_obj(scope, owner_doc, "_iframeEl")?;
        init_iframe_csp_for_el(scope, global, el);
        prop_obj(scope, owner_doc, "__diting_iframeCsp")
    });
    let Some(iframe_csp) = ic else {
        return true;
    };
    if !has_iframe_csp_policies(scope, iframe_csp) {
        return true;
    }
    let Some(ops) = prop_obj(scope, global, "_OPS") else {
        return true;
    };
    let base = {
        let db = truthy_str(scope, owner_doc, "baseURI");
        if is_http_url(&db) {
            db
        } else {
            let du = truthy_str(scope, iframe_csp, "docUrl");
            if is_http_url(&du) {
                du
            } else {
                prop_obj(scope, global, "location")
                    .map(|l| truthy_str(scope, l, "href"))
                    .unwrap_or_default()
            }
        }
    };
    let resolved = resolve_url_str(url.trim(), &base);
    let payload = v8::Object::new(scope);
    set_prop_str(scope, payload, "kind", kind);
    set_prop_str(scope, payload, "targetUrl", &resolved);
    set_prop_bool(scope, payload, "isInline", false);
    let chk = eval_iframe_csp_action(
        scope,
        global,
        ops,
        Some(iframe_csp),
        Some(owner_doc),
        payload.into(),
    );
    let win_v: Local<v8::Value> = prop_obj(scope, owner_doc, "_iframeEl")
        .and_then(|el| prop_obj(scope, el, "_iframeWin"))
        .map(Into::into)
        .unwrap_or_else(|| v8::null(scope).into());
    let tgt_v: Local<v8::Value> = target_el
        .map(Into::into)
        .unwrap_or_else(|| owner_doc.into());
    queue_iframe_spvs(
        scope,
        global,
        owner_doc.into(),
        win_v,
        tgt_v,
        chk.violations,
    );
    !chk.blocked
}

/// Enforce W3C Trusted Types (`Window setTimeout` / `Window setInterval`) and
/// CSP3 `'unsafe-eval'` against an iframe window's local Policy Container for
/// string-valued timer callbacks.
/// Returns `Some(final_code_string)` if execution is allowed, or `None` if
/// blocked (throwing `TypeError` on TT enforcement failure, or silently
/// suppressing with SPV queued on CSP `'unsafe-eval'` denial).
pub(crate) fn check_iframe_timer_csp<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    code_val: Local<'s, v8::Value>,
    sink_name: &str,
) -> Option<Local<'s, v8::Value>> {
    let is_ts = as_obj(code_val)
        .and_then(|o| crate::webidl::html::html_insert::read_tt_kind(scope, o))
        == Some(1);
    let mut is_trusted_script = is_ts;
    let mut code_str = if is_ts {
        as_obj(code_val)
            .map(|o| {
                crate::webidl::html::html_insert::read_tt_val_v8_str(scope, o)
                    .to_rust_string_lossy(scope)
            })
            .unwrap_or_default()
    } else {
        code_val.to_string(scope)?.to_rust_string_lossy(scope)
    };
    let doc = prop_obj(scope, win, "document").or_else(|| prop_obj(scope, win, "_iframeDoc"));
    let ic = prop_obj(scope, win, "__diting_iframeCsp")
        .or_else(|| doc.and_then(|d| prop_obj(scope, d, "__diting_iframeCsp")))
        .or_else(|| {
            let el = crate::webidl::iframe::iframe_nav::frame_el_of_win(scope, win)?;
            init_iframe_csp_for_el(scope, global, el);
            prop_obj(scope, win, "__diting_iframeCsp")
        });
    let Some(iframe_csp) = ic else {
        return Some(v8_str(scope, &code_str).into());
    };
    if !has_iframe_csp_policies(scope, iframe_csp) {
        return Some(v8_str(scope, &code_str).into());
    }
    let Some(ops) = prop_obj(scope, global, "_OPS") else {
        return Some(v8_str(scope, &code_str).into());
    };
    let doc_v: Local<v8::Value> = doc.map(Into::into).unwrap_or_else(|| win.into());
    let (src_file, line_no, col_no) =
        crate::webidl::security::trusted_types::capture_js_callsite(scope);

    // 1. Trusted Types check (`require-trusted-types-for 'script'`).
    if !is_trusted_script {
        let q = v8::Object::new(scope);
        set_prop_str(scope, q, "kind", "tt-sink");
        set_prop_bool(scope, q, "recordViolation", false);
        let q_chk = eval_iframe_csp_action(scope, global, ops, Some(iframe_csp), doc, q.into());
        if q_chk.tt_enforced || q_chk.tt_report_only {
            let outcome = {
                let win_tt = prop_obj(scope, win, "trustedTypes");
                match win_tt {
                    Some(tt) => {
                        crate::webidl::security::trusted_types::invoke_default_policy_on_factory(
                            scope, tt, 1, &code_str, sink_name,
                        )
                    }
                    None => {
                        crate::webidl::security::trusted_types::EvalDefaultPolicyResult::Rejected
                    }
                }
            };
            match outcome {
                crate::webidl::security::trusted_types::EvalDefaultPolicyResult::Allowed(
                    sanitized,
                ) => {
                    code_str = sanitized;
                    is_trusted_script = true;
                }
                crate::webidl::security::trusted_types::EvalDefaultPolicyResult::Threw => {
                    return None;
                }
                crate::webidl::security::trusted_types::EvalDefaultPolicyResult::Rejected => {
                    let r = v8::Object::new(scope);
                    set_prop_str(scope, r, "kind", "tt-sink");
                    set_prop_bool(scope, r, "recordViolation", true);
                    set_prop_str(scope, r, "sinkName", sink_name);
                    set_prop_str(scope, r, "sample", &code_str);
                    set_prop_str(scope, r, "sourceFile", &src_file);
                    set_prop_i32(scope, r, "lineNumber", line_no as i32);
                    set_prop_i32(scope, r, "columnNumber", col_no as i32);
                    let r_chk =
                        eval_iframe_csp_action(scope, global, ops, Some(iframe_csp), doc, r.into());
                    queue_iframe_spvs(scope, global, doc_v, win.into(), doc_v, r_chk.violations);
                    if q_chk.tt_enforced {
                        throw_type_error(
                            scope,
                            &format!(
                                "Failed to execute '{}' on 'Window': This document requires 'TrustedScript' assignment.",
                                sink_name.strip_prefix("Window ").unwrap_or(sink_name)
                            ),
                        );
                        return None;
                    }
                }
            }
        }
    }

    // 2. CSP `'unsafe-eval'` check.
    let ev = v8::Object::new(scope);
    set_prop_str(scope, ev, "kind", "eval");
    set_prop_bool(scope, ev, "isTrustedScript", is_trusted_script);
    set_prop_str(scope, ev, "inlineCode", &code_str);
    set_prop_str(scope, ev, "sourceFile", &src_file);
    set_prop_i32(scope, ev, "lineNumber", line_no as i32);
    set_prop_i32(scope, ev, "columnNumber", col_no as i32);
    let chk = eval_iframe_csp_action(scope, global, ops, Some(iframe_csp), doc, ev.into());
    queue_iframe_spvs(scope, global, doc_v, win.into(), doc_v, chk.violations);
    if chk.blocked {
        return None;
    }
    Some(v8_str(scope, &code_str).into())
}

/// Enforce CSP3 `wasm-unsafe-eval` / `unsafe-eval` when a `WebAssembly.Module`
/// is deserialized into an iframe window via `postMessage` (CSP3 §4.2.2).
pub(crate) fn check_iframe_wasm_eval_csp(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
) -> bool {
    let doc = prop_obj(scope, win, "document").or_else(|| prop_obj(scope, win, "_iframeDoc"));
    let ic = prop_obj(scope, win, "__diting_iframeCsp")
        .or_else(|| doc.and_then(|d| prop_obj(scope, d, "__diting_iframeCsp")))
        .or_else(|| {
            let el = crate::webidl::iframe::iframe_nav::frame_el_of_win(scope, win)?;
            init_iframe_csp_for_el(scope, global, el);
            prop_obj(scope, win, "__diting_iframeCsp")
        });
    let Some(iframe_csp) = ic else {
        return true;
    };
    if !has_iframe_csp_policies(scope, iframe_csp) {
        return true;
    }
    let Some(ops) = prop_obj(scope, global, "_OPS") else {
        return true;
    };
    let payload = v8::Object::new(scope);
    set_prop_str(scope, payload, "kind", "wasm-eval");
    let chk = eval_iframe_csp_action(scope, global, ops, Some(iframe_csp), doc, payload.into());
    let doc_v: Local<v8::Value> = doc.map(Into::into).unwrap_or_else(|| win.into());
    queue_iframe_spvs(scope, global, doc_v, win.into(), doc_v, chk.violations);
    !chk.blocked
}
