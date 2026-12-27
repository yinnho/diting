//! Extended CSP3 runtime wrappers: `report-uri` network deduplication,
//! `frame-ancestors`-blocked `HTMLIFrameElement.{contentDocument,contentWindow}`
//! handling, and synchronous `HTMLImageElement.prototype.src` CSP enforcement
//! (preserving JS callsite, covering `data:`/`blob:` images, and preventing
//! duplicate parser subresource-boot reports).

#[path = "csp_dom_hook.rs"]
mod dom_hook;
#[path = "csp_fetch_hook.rs"]
mod fetch_hook;
#[path = "csp_iframe.rs"]
mod iframe_csp;

pub(crate) use dom_hook::check_object_or_embed_fetch_response;
pub use fetch_hook::parse_reporting_endpoints;
pub(crate) use fetch_hook::{
    check_iframe_script_attr_csp, ensure_ops_fetch_hooked, record_inserted_subresource_meta,
    record_pending_iframe_csp, record_pending_img_meta,
};
pub use iframe_csp::{BlobCspSnapshot, lookup_blob_csp_snapshot};
pub(crate) use iframe_csp::{
    append_iframe_meta_csp, capture_blob_csp_for_url, check_iframe_subresource_csp,
    check_iframe_timer_csp, check_iframe_wasm_eval_csp, init_iframe_csp_for_el,
};

use super::{
    PRIV_IV_BODY, PRIV_REPORT_BODY_BRAND, cb_report_to_json, check_element_csp, get_priv,
    mk_runtime_fn, push_typed_report_to_observers, set_priv,
};
use crate::webidl::core::convert::{illegal_invocation, throw_type_error};
use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{
    as_arr, as_fn, as_map, as_obj, as_set, idx_arr, idx_i32, idx_obj, idx_u32, priv_call,
    priv_get_arr, priv_get_obj, priv_set, prop_bool, prop_fn, prop_i32, prop_obj, set_prop_bool,
    set_prop_str, webidl_cb,
};
use crate::webidl::fetch::blob_form::{call_global, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_core::{ObjHelpers, get_own_desc, obj_helpers};
use crate::webidl::finalize::finalize_window::{
    RawCb, alloc_patch_slot, define_accessor, make_native_fn, read_patch_slot,
};
use crate::webidl::html::htmlelem_img_win::{
    MAX_IMG_ERROR_CHAIN, PRIV_IMG_ERR_CHAIN, PRIV_IMG_IN_ERR, PRIV_IMG_LAST_FAILED_URL,
    PRIV_IMG_STATE, PRIV_IMG_SUPPRESS_ATTR_LOAD,
};
use crate::webidl::worker::worker_core::call_method;
use v8::{Local, Name, PropertyAttribute};

const PRIV_SENT_CSP_REPORTS: &str = "diting:sent_csp_reports";
const PRIV_IMG_CSP_PRECHECKED: &str = "diting:img_csp_prechecked";
const MAX_SENT_REPORT_KEYS: usize = 512;

const IV_BODY_FIELDS: [&str; 4] = ["documentURL", "blockedURL", "destination", "reportOnly"];

pub(super) const EXT_REFS: [RawCb; 44] = [
    cb_csp_iframe_cdoc_get,
    cb_csp_iframe_cwin_get,
    cb_csp_iframe_src_set,
    cb_iframe_csp_get,
    cb_iframe_csp_set,
    cb_csp_img_src_set,
    cb_csp_img_error_dispatch,
    cb_wasm_streaming_entry,
    cb_iv_body_getter,
    cb_iv_body_to_json,
    cb_push_integrity_report,
    cb_nav_server_timing_get,
    cb_nav_st_to_json,
    cb_iframe_xslt_fetched,
    fetch_hook::FETCH_HOOK_REFS[0],
    fetch_hook::FETCH_HOOK_REFS[1],
    fetch_hook::FETCH_HOOK_REFS[2],
    fetch_hook::FETCH_HOOK_REFS[3],
    fetch_hook::FETCH_HOOK_REFS[4],
    fetch_hook::FETCH_HOOK_REFS[5],
    fetch_hook::FETCH_HOOK_REFS[6],
    fetch_hook::FETCH_HOOK_REFS[7],
    fetch_hook::FETCH_HOOK_REFS[8],
    iframe_csp::IFRAME_HOOK_REFS[0],
    iframe_csp::IFRAME_HOOK_REFS[1],
    iframe_csp::IFRAME_HOOK_REFS[2],
    iframe_csp::IFRAME_HOOK_REFS[3],
    iframe_csp::IFRAME_HOOK_REFS[4],
    iframe_csp::IFRAME_HOOK_REFS[5],
    iframe_csp::IFRAME_HOOK_REFS[6],
    iframe_csp::IFRAME_HOOK_REFS[7],
    iframe_csp::IFRAME_HOOK_REFS[8],
    dom_hook::DOM_HOOK_REFS[0],
    dom_hook::DOM_HOOK_REFS[1],
    dom_hook::DOM_HOOK_REFS[2],
    dom_hook::DOM_HOOK_REFS[3],
    dom_hook::DOM_HOOK_REFS[4],
    dom_hook::DOM_HOOK_REFS[5],
    dom_hook::DOM_HOOK_REFS[6],
    dom_hook::DOM_HOOK_REFS[7],
    dom_hook::DOM_HOOK_REFS[8],
    dom_hook::DOM_HOOK_REFS[9],
    dom_hook::DOM_HOOK_REFS[10],
    dom_hook::DOM_HOOK_REFS[11],
];

pub(super) fn iv_array_to_plain_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    vals: Local<'_, v8::Array>,
) -> Local<'s, v8::Object> {
    let out = v8::Object::new(scope);
    for (i, field) in IV_BODY_FIELDS.iter().enumerate() {
        let val = vals
            .get_index(scope, i as u32)
            .unwrap_or_else(|| v8::null(scope).into());
        set_prop(scope, out, field, val);
    }
    out
}

webidl_cb!(fn cb_iv_body_getter(scope, args, mut rv) {
    let Some(vals) = get_priv(scope, args.this(), PRIV_IV_BODY).and_then(as_arr) else {
        illegal_invocation(scope);
        return;
    };
    rv_opt(&mut rv, vals.get_index(scope, args.data().uint32_value(scope).unwrap_or(0)));
});

webidl_cb!(fn cb_iv_body_to_json(scope, args, mut rv) {
    let Some(vals) = get_priv(scope, args.this(), PRIV_IV_BODY).and_then(as_arr) else {
        illegal_invocation(scope);
        return;
    };
    rv.set(iv_array_to_plain_obj(scope, vals).into());
});

webidl_cb!(pub(super) fn cb_push_integrity_report(scope, global, args) {
    let doc_url = args.get(0).to_rust_string_lossy(scope);
    let blocked_url = args.get(1).to_rust_string_lossy(scope);
    let dest = args.get(2).to_rust_string_lossy(scope);
    let report_only = args.get(3).boolean_value(scope);

    let vals = v8::Array::new(scope, 4);
    let dv = v8_str(scope, &doc_url);
    let bv = v8_str(scope, &blocked_url);
    let dsv = v8_str(scope, &dest);
    let rov = v8::Boolean::new(scope, report_only);
    vals.set_index(scope, 0, dv.into());
    vals.set_index(scope, 1, bv.into());
    vals.set_index(scope, 2, dsv.into());
    vals.set_index(scope, 3, rov.into());

    let body = if let Some(proto) = prop_obj(scope, global, "IntegrityViolationReportBody")
        .and_then(|c| get_prop(scope, c, "prototype"))
    {
        v8::Object::with_prototype_and_properties(scope, proto, &[], &[])
    } else {
        v8::Object::new(scope)
    };
    set_priv(scope, body, PRIV_IV_BODY, vals.into());
    let tv = v8::Boolean::new(scope, true);
    set_priv(scope, body, PRIV_REPORT_BODY_BRAND, tv.into());

    let report = v8::Object::new(scope);
    set_prop_str(scope, report, "type", "integrity-violation");
    set_prop(scope, report, "url", dv.into());
    set_prop(scope, report, "body", body.into());
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    if let Some(tj) = mk_runtime_fn(scope, cb_report_to_json, undef, 0) {
        let k = v8_str(scope, "toJSON");
        let _ =
            report.define_own_property(scope, k.into(), tj.into(), PropertyAttribute::DONT_ENUM);
    }
    push_typed_report_to_observers(scope, global, "integrity-violation", report);
});

pub(super) fn install_iv_body_proto<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    h: &ObjHelpers<'s>,
    iv_proto: Local<'_, v8::Object>,
) {
    for (idx, field) in IV_BODY_FIELDS.iter().enumerate() {
        let idx_v: Local<v8::Value> = v8::Integer::new(scope, idx as i32).into();
        if let Some(gf) = make_native_fn(
            scope,
            cb_iv_body_getter,
            &format!("get {field}"),
            0,
            Some(idx_v),
        ) {
            let fk: Local<Name> = v8_str(scope, field).into();
            define_accessor(scope, h, iv_proto, fk, Some(gf), None, true, true);
        }
    }
    if let Some(tj) = make_native_fn(scope, cb_iv_body_to_json, "toJSON", 0, None) {
        let tk = v8_str(scope, "toJSON");
        let _ = iv_proto.define_own_property(scope, tk.into(), tj.into(), PropertyAttribute::NONE);
    }
}

pub(super) fn consume_next_spv_overrides<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    want_target: bool,
    line_override: u32,
    col_override: u32,
) -> (Option<Local<'s, v8::Object>>, u32, u32) {
    let next_tgt = if want_target {
        let t = priv_get_obj(scope, global, b"diting#g:nextSpvTarget");
        if t.is_some() {
            let undef: Local<v8::Value> = v8::undefined(scope).into();
            priv_set(scope, global, b"diting#g:nextSpvTarget", undef);
        }
        t
    } else {
        None
    };
    let (mut eff_line, mut eff_col) = (line_override, col_override);
    if eff_line == 0
        && let Some(loc_arr) = priv_get_arr(scope, global, b"diting#g:nextSpvLoc")
    {
        eff_line = idx_u32(scope, loc_arr, 0).unwrap_or(0);
        eff_col = idx_u32(scope, loc_arr, 1).unwrap_or(0);
        let undef: Local<v8::Value> = v8::undefined(scope).into();
        priv_set(scope, global, b"diting#g:nextSpvLoc", undef);
    }
    (next_tgt, eff_line, eff_col)
}

pub(super) fn resolve_spv_target_arg<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    arg: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    if arg.is_null_or_undefined() {
        return None;
    }
    if arg.is_number() {
        let nid = arg.number_value(scope).unwrap_or(0.0);
        if nid > 0.0 {
            let nv = v8::Number::new(scope, nid);
            return crate::webidl::dom::dom_wrap_sel::wrap_el_val_fast(scope, global, nv.into());
        }
        return None;
    }
    as_obj(arg)
}

pub(super) fn resolve_connected_spv_target<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    explicit_target: Option<Local<'s, v8::Object>>,
) -> Local<'s, v8::Object> {
    let doc_opt = prop_obj(scope, global, "document");
    let connected = explicit_target.and_then(|t| {
        let is_doc_or_win = doc_opt.is_some_and(|d| d.strict_equals(t.into()))
            || global.strict_equals(t.into())
            || prop_i32(scope, t, "nodeType").is_some_and(|nt| nt == 9);
        if is_doc_or_win {
            return Some(t);
        }
        let is_conn = prop_bool(scope, t, "isConnected");
        let same_doc = doc_opt.is_none_or(|d| {
            get_prop(scope, t, "ownerDocument").is_none_or(|od| od.strict_equals(d.into()))
        });
        (is_conn && same_doc).then_some(t)
    });
    connected.or(doc_opt).unwrap_or(global)
}

pub(crate) fn check_shadow_style_el_csp(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ops: Local<'_, v8::Object>,
    st: Local<'_, v8::Object>,
) {
    if prop_bool(scope, st, "_ditingStyleCspChecked") || !prop_bool(scope, st, "isConnected") {
        return;
    }
    let in_shadow = crate::dom_wrapper::dom_node_nid(scope, st)
        .and_then(|nid| {
            crate::dom_core::with_dom_core_and_tree(scope, |_, dom| {
                dom.containing_shadow_root(diting_dom::NodeId::new(nid as u32))
                    .is_some()
            })
        })
        .unwrap_or(false);
    if !in_shadow {
        return;
    }
    set_prop_bool(scope, st, "_ditingStyleCspChecked", true);
    let txt = get_prop(scope, st, "textContent")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let nonce = get_prop(scope, st, "nonce")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let (file, line, col) = crate::webidl::security::trusted_types::capture_js_callsite(scope);
    let sample = if file.is_empty() && line == 0 && col == 0 {
        txt
    } else {
        format!("\0{file}\0{line}\0{col}\0{txt}")
    };
    let (ks, nv, sv) = (
        v8_str(scope, "style"),
        v8_str(scope, &nonce),
        v8_str(scope, &sample),
    );
    let ok = call_method(
        scope,
        ops,
        "op_csp_allows_inline",
        &[ks.into(), nv.into(), sv.into()],
    )
    .is_none_or(|v| v.boolean_value(scope));
    if !ok {
        set_prop_bool(scope, st, "_ditingCspBlockedStyle", true);
    }
    super::flush_csp_violations_with_target(scope, global, Some(st));
}

pub(crate) fn scan_shadow_root_csp(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ops: Local<'_, v8::Object>,
    sr: Local<'_, v8::Object>,
    checked_handlers: Option<Local<'_, v8::Map>>,
) {
    let Some(host) = prop_obj(scope, sr, "host") else {
        return;
    };
    if !prop_bool(scope, host, "isConnected") {
        return;
    }
    let st_sel = v8_str(scope, "style");
    if let Some(list) =
        call_method(scope, sr, "querySelectorAll", &[st_sel.into()]).and_then(as_obj)
    {
        let len = get_prop(scope, list, "length")
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0);
        for i in 0..len {
            if let Some(el) = list.get_index(scope, i).and_then(as_obj) {
                check_shadow_style_el_csp(scope, global, ops, el);
            }
        }
    }
    let all_sel = v8_str(scope, "*");
    if let Some(list) =
        call_method(scope, sr, "querySelectorAll", &[all_sel.into()]).and_then(as_obj)
    {
        let len = get_prop(scope, list, "length")
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0);
        for i in 0..len {
            let Some(el) = list.get_index(scope, i).and_then(as_obj) else {
                continue;
            };
            if prop_bool(scope, el, "_ditingMarkupHandlerChecked") {
                continue;
            }
            let Some(attrs) = prop_obj(scope, el, "attributes") else {
                continue;
            };
            let alen = get_prop(scope, attrs, "length")
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            for j in 0..alen {
                let Some(attr) = attrs.get_index(scope, j).and_then(as_obj) else {
                    continue;
                };
                let an = get_prop(scope, attr, "name")
                    .filter(|v| v.is_string())
                    .map(|v| v.to_rust_string_lossy(scope).to_ascii_lowercase())
                    .unwrap_or_default();
                let an_v = v8_str(scope, &an);
                if an.len() > 2 && an.starts_with("on") && el.has(scope, an_v.into()) == Some(true)
                {
                    set_prop_bool(scope, el, "_ditingMarkupHandlerChecked", true);
                    let av = get_prop(scope, attr, "value")
                        .filter(|v| v.is_string())
                        .map(|v| v.to_rust_string_lossy(scope))
                        .unwrap_or_default();
                    let framed =
                        crate::webidl::security::trusted_types::format_callsite_sample(scope, &av);
                    let ok = super::check_element_csp_target(
                        scope,
                        global,
                        "script-attr",
                        "",
                        &framed,
                        Some(el),
                    );
                    if !ok && let Some(m) = checked_handlers {
                        let av_k = v8_str(scope, &av);
                        let fv = v8::Boolean::new(scope, false);
                        let _ = m.set(scope, av_k.into(), fv.into());
                    }
                }
            }
        }
    }
}

pub(crate) fn copy_cloned_cssom_descendants(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    orig: Local<'_, v8::Object>,
    cloned: Local<'_, v8::Object>,
) {
    let sel = v8_str(scope, "[style]");
    let (Some(o_list), Some(c_list)) = (
        call_method(scope, orig, "querySelectorAll", &[sel.into()]).and_then(as_obj),
        call_method(scope, cloned, "querySelectorAll", &[sel.into()]).and_then(as_obj),
    ) else {
        return;
    };
    let olen = get_prop(scope, o_list, "length")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let clen = get_prop(scope, c_list, "length")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let n = olen.min(clen);
    let ps = priv_get_obj(scope, global, b"diting#g:parserStyledNids");
    let doc = prop_obj(scope, global, "document");
    for i in 0..n {
        let (Some(oe), Some(ce)) = (
            o_list.get_index(scope, i).and_then(as_obj),
            c_list.get_index(scope, i).and_then(as_obj),
        ) else {
            continue;
        };
        let mark = prop_bool(scope, oe, "_ditingStyleAttrChecked")
            || prop_bool(scope, oe, "_ditingClonedCssom")
            || (doc.is_some_and(|d| {
                get_prop(scope, oe, "ownerDocument").is_some_and(|od| od.strict_equals(d.into()))
            }) && ps.is_some_and(|s| {
                crate::dom_wrapper::dom_node_nid(scope, oe).is_some_and(|nid| {
                    let nv: Local<v8::Value> = v8::Integer::new(scope, nid).into();
                    !call_method(scope, s, "has", &[nv]).is_some_and(|v| v.boolean_value(scope))
                })
            }));
        if mark {
            set_prop_bool(scope, ce, "_ditingClonedCssom", true);
            set_prop_bool(scope, ce, "_ditingStyleAttrChecked", true);
        }
    }
}

pub(crate) fn is_same_doc_fragment_nav(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el_val: Local<'_, v8::Value>,
    trimmed: &str,
) -> bool {
    if !trimmed.contains('#') {
        return false;
    }
    if trimmed.starts_with('#') {
        return true;
    }
    let Some(el) = as_obj(el_val) else {
        return false;
    };
    let cur = prop_obj(scope, el, "_iframeDoc")
        .and_then(|d| get_prop(scope, d, "_url"))
        .or_else(|| get_prop(scope, el, "_iframeLoadUrl"))
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if cur.is_empty() {
        return false;
    }
    let cur_no_frag = cur.split('#').next().unwrap_or(&cur);
    let tgt_no_frag = trimmed.split('#').next().unwrap_or(trimmed);
    if cur_no_frag.eq_ignore_ascii_case("about:blank")
        || cur_no_frag.eq_ignore_ascii_case("about:srcdoc")
    {
        return tgt_no_frag.eq_ignore_ascii_case(cur_no_frag);
    }
    let base = prop_obj(scope, el, "ownerDocument")
        .and_then(|d| get_prop(scope, d, "baseURI"))
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .filter(|s| s.contains("://"))
        .unwrap_or_else(|| {
            prop_obj(scope, global, "location")
                .and_then(|l| get_prop(scope, l, "href"))
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default()
        });
    let Some(mut target_abs) = url::Url::parse(trimmed).ok().or_else(|| {
        url::Url::parse(&base)
            .ok()
            .and_then(|b| b.join(trimmed).ok())
    }) else {
        return false;
    };
    let Some(mut cur_u) = url::Url::parse(&cur).ok() else {
        return false;
    };
    cur_u.set_fragment(None);
    target_abs.set_fragment(None);
    cur_u == target_abs
}

/// CSP3 §5.3.2: suppress duplicate `report-uri` POSTs with identical endpoint
/// and serialized JSON report body within the same document realm.
pub(super) fn should_suppress_duplicate_csp_report(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    endpoint_url: &str,
    body_json: &str,
) -> bool {
    let set =
        if let Some(existing) = get_priv(scope, global, PRIV_SENT_CSP_REPORTS).and_then(as_set) {
            existing
        } else {
            let s = v8::Set::new(scope);
            set_priv(scope, global, PRIV_SENT_CSP_REPORTS, s.into());
            s
        };
    let key_s = format!("{endpoint_url}\0{body_json}");
    let key = v8_str(scope, &key_s);
    if set.has(scope, key.into()).unwrap_or(false) {
        return true;
    }
    if set.size() >= MAX_SENT_REPORT_KEYS {
        set.clear();
    }
    let _ = set.add(scope, key.into());
    false
}

fn record_prechecked_img_csp(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    full_url: &str,
) {
    let map =
        if let Some(existing) = get_priv(scope, global, PRIV_IMG_CSP_PRECHECKED).and_then(as_map) {
            existing
        } else {
            let m = v8::Map::new(scope);
            set_priv(scope, global, PRIV_IMG_CSP_PRECHECKED, m.into());
            m
        };
    if map.size() >= 256 {
        map.clear();
    }
    let k = v8_str(scope, full_url);
    let prev = map
        .get(scope, k.into())
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let next = v8::Integer::new(scope, prev.saturating_add(1));
    let _ = map.set(scope, k.into(), next.into());
}

/// Consume a one-shot skip token recorded by `HTMLImageElement.prototype.src`
/// so `cb_img_fetch_start` does not double-check/double-report an image whose
/// CSP check already ran synchronously at the JS callsite.
pub(crate) fn consume_prechecked_img_csp(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    url: &str,
) -> bool {
    let Some(map) = get_priv(scope, global, PRIV_IMG_CSP_PRECHECKED).and_then(as_map) else {
        return false;
    };
    let k = v8_str(scope, url);
    let count = map
        .get(scope, k.into())
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if count <= 0 {
        return false;
    }
    if count == 1 {
        let _ = map.delete(scope, k.into());
    } else {
        let next = v8::Integer::new(scope, count - 1);
        let _ = map.set(scope, k.into(), next.into());
    }
    true
}

fn is_iframe_connected_or_nested(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
) -> bool {
    if prop_bool(scope, el, "isConnected") {
        return true;
    }
    let mut cur = el;
    for _ in 0..64 {
        let Some(p) = get_prop(scope, cur, "parentNode")
            .filter(|v| !v.is_null_or_undefined())
            .and_then(as_obj)
        else {
            return false;
        };
        if prop_i32(scope, p, "nodeType") == Some(9) {
            return true;
        }
        cur = p;
    }
    false
}

/// Detect iframes blocked by `frame-ancestors` or `X-Frame-Options` even during
/// the synchronous `load` event fired inside `finish_empty_iframe_load` (which
/// runs right before `_iframeBlocked = true` is stamped).
fn detect_and_stamp_iframe_blocked(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
) -> bool {
    if prop_bool(scope, el, "_iframeBlocked") {
        return true;
    }
    let doc_url = prop_obj(scope, el, "_iframeDoc")
        .and_then(|d| get_prop(scope, d, "_url"))
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if doc_url != "data:text/html," {
        return false;
    }
    let src_attr = {
        let sk = v8_str(scope, "src");
        call_method(scope, el, "getAttribute", &[sk.into()])
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default()
    };
    let src_low = src_attr.trim_start().to_ascii_lowercase();
    if src_low.starts_with("data:") {
        return false;
    }
    let tv = v8::Boolean::new(scope, true);
    crate::webidl::html::htmlelem_core::def_own_hidden(scope, el, "_iframeBlocked", tv.into());
    true
}

webidl_cb!(fn cb_csp_iframe_cdoc_get(scope, args, mut rv) -> Option<()> {
    let orig_get = read_patch_slot(scope, args.data()).and_then(as_fn)?;
    let this = args.this();
    if detect_and_stamp_iframe_blocked(scope, this) {
        rv.set_null();
        return None;
    }
    rv_opt(&mut rv, orig_get.call(scope, this.into(), &[]));
});

webidl_cb!(fn cb_csp_iframe_cwin_get(scope, args, mut rv) -> Option<()> {
    let orig_get = read_patch_slot(scope, args.data()).and_then(as_fn)?;
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    if detect_and_stamp_iframe_blocked(scope, this) {
        if !is_iframe_connected_or_nested(scope, this) {
            rv.set_null();
            return None;
        }
        if let Some(face) =
            priv_call(scope, global, b"diting#g:frameWindowFace", &[this.into()])
        {
            rv.set(face);
            return None;
        }
        rv.set_null();
        return None;
    }
    rv_opt(&mut rv, orig_get.call(scope, this.into(), &[]));
});

fn is_iframe_receiver(scope: &mut v8::PinScope<'_, '_>, this: Local<'_, v8::Object>) -> bool {
    get_prop(scope, this, "localName")
        .or_else(|| get_prop(scope, this, "tagName"))
        .filter(|v| v.is_string())
        .is_some_and(|v| v.to_rust_string_lossy(scope).eq_ignore_ascii_case("iframe"))
}

webidl_cb!(fn cb_iframe_csp_get(scope, args, mut rv) {
    let this = args.this();
    if !is_iframe_receiver(scope, this) {
        illegal_invocation(scope);
        return;
    }
    let k = v8_str(scope, "csp");
    let val = call_method(scope, this, "getAttribute", &[k.into()])
        .filter(|v| v.is_string())
        .unwrap_or_else(|| v8_str(scope, "").into());
    rv.set(val);
});

webidl_cb!(fn cb_iframe_csp_set(scope, args) -> Option<()> {
    let this = args.this();
    if !is_iframe_receiver(scope, this) {
        illegal_invocation(scope);
        return None;
    }
    let vs = args.get(0).to_string(scope)?;
    let k = v8_str(scope, "csp");
    let _ = call_method(scope, this, "setAttribute", &[k.into(), vs.into()]);
});

webidl_cb!(fn cb_csp_iframe_src_set(scope, args) -> Option<()> {
    let orig_set = read_patch_slot(scope, args.data()).and_then(as_fn)?;
    let this = args.this();
    let v = args.get(0);
    let global = scope.get_current_context().global(scope);
    let mut fwd_v = v;
    if v.boolean_value(scope) {
        ensure_ops_fetch_hooked(scope, global);
        let vs = v.to_string(scope)?;
        fwd_v = vs.into();
        let raw = vs.to_rust_string_lossy(scope);
        let owner_doc = crate::webidl::core::v8_util::owner_doc_get(scope, this.into())
            .and_then(as_obj)
            .or_else(|| prop_obj(scope, this, "ownerDocument"));
        if !owner_doc.is_some_and(|d| prop_obj(scope, d, "_iframeEl").is_some()) {
            crate::webidl::perf::initiator_url::record_pending_relative_initiator(
                scope, global, &raw,
            );
        }
    }
    let _ = orig_set.call(scope, this.into(), &[fwd_v]);
});

fn set_blocked_img_src_attr(
    scope: &mut v8::PinScope<'_, '_>,
    img: Local<'_, v8::Object>,
    val_v8_s: Local<'_, v8::String>,
) {
    // Update the `src` content attribute without re-entering `trigger_img_load`
    // (which would otherwise run a second CSP check and dispatch a duplicate
    // `error` event, turning `<img onerror="this.src='...'">` into a 2^N storm).
    let tv: Local<v8::Value> = v8::Boolean::new(scope, true).into();
    let fv: Local<v8::Value> = v8::Boolean::new(scope, false).into();
    priv_set(scope, img, PRIV_IMG_SUPPRESS_ATTR_LOAD, tv);
    let sk = v8_str(scope, "src");
    let _ = call_method(scope, img, "setAttribute", &[sk.into(), val_v8_s.into()]);
    priv_set(scope, img, PRIV_IMG_SUPPRESS_ATTR_LOAD, fv);
    if let Some(st) = priv_get_obj(scope, img, PRIV_IMG_STATE) {
        set_prop_bool(scope, st, "complete", false);
    }
}

webidl_cb!(fn cb_csp_img_error_dispatch(scope, args) -> Option<()> {
    let img = as_obj(args.data())?;
    let global = scope.get_current_context().global(scope);
    let prev_in_err = crate::webidl::core::v8_util::priv_get(scope, img, PRIV_IMG_IN_ERR)
        .is_some_and(|v| v.boolean_value(scope));
    let tv: Local<v8::Value> = v8::Boolean::new(scope, true).into();
    let restore_v: Local<v8::Value> = v8::Boolean::new(scope, prev_in_err).into();
    priv_set(scope, img, PRIV_IMG_IN_ERR, tv);
    v8::tc_scope!(let tc, scope);
    if let Some(ev_ctor) = prop_fn(tc, global, "Event") {
        let ev_ty = v8_str(tc, "error");
        if let Some(ev) = ev_ctor.new_instance(tc, &[ev_ty.into()]) {
            let _ = call_method(tc, img, "dispatchEvent", &[ev.into()]);
        }
    }
    priv_set(tc, img, PRIV_IMG_IN_ERR, restore_v);
    crate::webidl::core::v8_util::tc_reset_safe!(tc);
});

webidl_cb!(fn cb_csp_img_src_set(scope, args) -> Option<()> {
    let orig_set = read_patch_slot(scope, args.data()).and_then(as_fn)?;
    let this = args.this();
    let is_img = get_prop(scope, this, "localName")
        .or_else(|| get_prop(scope, this, "tagName"))
        .filter(|v| v.is_string())
        .is_some_and(|v| v.to_rust_string_lossy(scope).eq_ignore_ascii_case("img"));
    if !is_img {
        let _ = orig_set.call(scope, this.into(), &[args.get(0)]);
        return None;
    }
    let val_arg = args.get(0);
    let val_v8_s = val_arg.to_string(scope)?;
    // Mark as JS-managed so `PARSER_SUBRESOURCE_BOOT_JS` and
    // `boot_iframe_parser_images_in` will not re-check and emit a duplicate
    // CSP report or duplicate `error` event for this image element.
    let tv: Local<v8::Value> = v8::Boolean::new(scope, true).into();
    priv_set(scope, this, b"diting#rtBooted", tv);
    let bk = v8_str(scope, "_ditingRtBooted");
    let _ = this.define_own_property(scope, bk.into(), tv, PropertyAttribute::DONT_ENUM);
    set_prop_bool(scope, this, "_ditingIframeImgBooted", true);

    // Fast-path `data:` URLs without copying/parsing/lowercasing large base64 payloads.
    let is_data_url = val_v8_s.is_onebyte() && val_v8_s.length() >= 5 && {
        let mut head = [0u8; 32];
        let n = val_v8_s.length().min(head.len());
        val_v8_s.write_one_byte_v2(scope, 0, &mut head[..n], v8::WriteFlags::empty());
        let b = head[..n].trim_ascii_start();
        b.len() >= 5 && b[..5].eq_ignore_ascii_case(b"data:")
    };
    let global = scope.get_current_context().global(scope);
    let owner_doc = crate::webidl::core::v8_util::owner_doc_get(scope, this.into())
        .and_then(as_obj)
        .or_else(|| prop_obj(scope, this, "ownerDocument"));
    let is_iframe_doc = owner_doc.is_some_and(|d| prop_obj(scope, d, "_iframeEl").is_some());
    let full_url = if is_data_url {
        "data:".to_string()
    } else {
        let raw_str = val_v8_s.to_rust_string_lossy(scope);
        let trimmed = raw_str.trim();
        if trimmed.is_empty() {
            let _ = orig_set.call(scope, this.into(), &[val_v8_s.into()]);
            return None;
        }
        if let Some(od) = owner_doc.filter(|_| is_iframe_doc) {
            let base =
                crate::webidl::iframe::iframe_scripts::iframe_doc_base_url(scope, global, od);
            url::Url::parse(trimmed)
                .ok()
                .or_else(|| url::Url::parse(&base).ok().and_then(|b| b.join(trimmed).ok()))
                .map_or_else(|| trimmed.to_string(), |u| u.to_string())
        } else {
            call_global(scope, global, "_resolveUrl", &[val_v8_s.into()])
                .and_then(|v| v.to_string(scope))
                .map_or_else(|| trimmed.to_string(), |s| s.to_rust_string_lossy(scope))
        }
    };

    // Guard against infinite `<img onerror="this.src='/fallback.jpg'">` loops
    // when the fallback URL is also blocked by CSP: break once the same blocked
    // URL repeats inside `onerror` or the consecutive CSP-blocked chain exceeds
    // the safety bound.
    let in_err = crate::webidl::core::v8_util::priv_get(scope, this, PRIV_IMG_IN_ERR)
        .is_some_and(|v| v.boolean_value(scope));
    let prev_blocked =
        crate::webidl::core::v8_util::priv_get(scope, this, PRIV_IMG_LAST_FAILED_URL)
            .and_then(|v| v.to_string(scope))
            .map(|s| s.to_rust_string_lossy(scope));
    let err_chain = if in_err {
        crate::webidl::core::v8_util::priv_get(scope, this, PRIV_IMG_ERR_CHAIN)
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(0)
    } else {
        let zero_v: Local<v8::Value> = v8::Integer::new(scope, 0).into();
        priv_set(scope, this, PRIV_IMG_ERR_CHAIN, zero_v);
        0
    };
    if in_err
        && (prev_blocked.as_deref() == Some(full_url.as_str())
            || err_chain >= MAX_IMG_ERROR_CHAIN)
    {
        set_blocked_img_src_attr(scope, this, val_v8_s);
        return None;
    }

    let allowed = if let Some(od) = owner_doc.filter(|_| is_iframe_doc) {
        let spv_tgt = prop_bool(scope, this, "isConnected").then_some(this);
        iframe_csp::check_iframe_subresource_csp(scope, global, od, spv_tgt, "img", &full_url)
    } else {
        check_element_csp(scope, global, "img", &full_url, "")
    };
    if !allowed {
        set_blocked_img_src_attr(scope, this, val_v8_s);
        let uv: Local<v8::Value> = v8_str(scope, &full_url).into();
        priv_set(scope, this, PRIV_IMG_LAST_FAILED_URL, uv);
        let next_chain: Local<v8::Value> =
            v8::Integer::new(scope, err_chain.saturating_add(1)).into();
        priv_set(scope, this, PRIV_IMG_ERR_CHAIN, next_chain);
        // HTML §4.8.4.3.5: queue a DOM manipulation task (macrotask), not a
        // microtask, so `onerror` fallbacks never starve the event loop.
        if let Some(cb) = mk_runtime_fn(scope, cb_csp_img_error_dispatch, this.into(), 0) {
            let z: Local<v8::Value> = v8::Integer::new(scope, 0).into();
            if call_global(scope, global, "setTimeout", &[cb.into(), z]).is_none() {
                let _ = call_global(scope, global, "queueMicrotask", &[cb.into()]);
            }
        }
        return None;
    }
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    priv_set(scope, this, PRIV_IMG_LAST_FAILED_URL, undef);
    let zero_v: Local<v8::Value> = v8::Integer::new(scope, 0).into();
    priv_set(scope, this, PRIV_IMG_ERR_CHAIN, zero_v);
    if !is_data_url {
        record_prechecked_img_csp(scope, global, &full_url);
        let is_http = full_url
            .get(..7)
            .is_some_and(|p| p.eq_ignore_ascii_case("http://"))
            || full_url
                .get(..8)
                .is_some_and(|p| p.eq_ignore_ascii_case("https://"));
        if !is_iframe_doc && is_http {
            crate::webidl::perf::initiator_url::record_pending_initiator(scope, global, &full_url);
            record_pending_img_meta(scope, global, this, &full_url);
        }
    }
    let _ = orig_set.call(scope, this.into(), &[val_v8_s.into()]);
});

pub(super) fn install_csp_extra_wrappers(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };
    let gk = v8_str(scope, "get");
    let sk = v8_str(scope, "set");
    let ek = v8_str(scope, "enumerable");
    let ck = v8_str(scope, "configurable");

    if let Some(iframe_proto) = prop_obj(scope, global, "HTMLIFrameElement")
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(as_obj)
    {
        for (prop, cb, gname) in [
            (
                "contentDocument",
                cb_csp_iframe_cdoc_get as RawCb,
                "get contentDocument",
            ),
            (
                "contentWindow",
                cb_csp_iframe_cwin_get as RawCb,
                "get contentWindow",
            ),
        ] {
            let pk: Local<Name> = v8_str(scope, prop).into();
            if let Some(d) = get_own_desc(scope, &h, iframe_proto, pk)
                && let Some(orig_g) = d.get(scope, gk.into()).and_then(as_fn)
            {
                let orig_s = d.get(scope, sk.into()).and_then(as_fn);
                let enum_b = d
                    .get(scope, ek.into())
                    .is_none_or(|v| v.boolean_value(scope));
                let cfg_b = d
                    .get(scope, ck.into())
                    .is_none_or(|v| v.boolean_value(scope));
                let slot = alloc_patch_slot(scope, global, orig_g.into());
                if let Some(new_g) = make_native_fn(scope, cb, gname, 0, Some(slot)) {
                    let k: Local<Name> = v8_str(scope, prop).into();
                    define_accessor(
                        scope,
                        &h,
                        iframe_proto,
                        k,
                        Some(new_g),
                        orig_s,
                        enum_b,
                        cfg_b,
                    );
                }
            }
        }
        // Install `HTMLIFrameElement.prototype.csp` (W3C CSP Embedded Enforcement).
        if let (Some(cg), Some(cs)) = (
            make_native_fn(scope, cb_iframe_csp_get, "get csp", 0, None),
            make_native_fn(scope, cb_iframe_csp_set, "set csp", 1, None),
        ) {
            let k: Local<Name> = v8_str(scope, "csp").into();
            define_accessor(scope, &h, iframe_proto, k, Some(cg), Some(cs), true, true);
        }
        // Wrap `HTMLIFrameElement.prototype.src` setter so changing `src` on an already-connected
        // iframe records `Sec-Required-CSP` before navigation.
        let src_k: Local<Name> = v8_str(scope, "src").into();
        if let Some(d) = get_own_desc(scope, &h, iframe_proto, src_k)
            && let Some(orig_s) = d.get(scope, sk.into()).and_then(as_fn)
        {
            let orig_g = d.get(scope, gk.into()).and_then(as_fn);
            let enum_b = d
                .get(scope, ek.into())
                .is_none_or(|v| v.boolean_value(scope));
            let cfg_b = d
                .get(scope, ck.into())
                .is_none_or(|v| v.boolean_value(scope));
            let slot = alloc_patch_slot(scope, global, orig_s.into());
            if let Some(new_s) =
                make_native_fn(scope, cb_csp_iframe_src_set, "set src", 1, Some(slot))
            {
                let k: Local<Name> = v8_str(scope, "src").into();
                define_accessor(
                    scope,
                    &h,
                    iframe_proto,
                    k,
                    orig_g,
                    Some(new_s),
                    enum_b,
                    cfg_b,
                );
            }
        }
    }

    if let Some(img_proto) = prop_obj(scope, global, "HTMLImageElement")
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(as_obj)
    {
        let sk_name: Local<Name> = v8_str(scope, "src").into();
        if let Some(d) = get_own_desc(scope, &h, img_proto, sk_name)
            && let Some(orig_s) = d.get(scope, sk.into()).and_then(as_fn)
        {
            let orig_g = d.get(scope, gk.into()).and_then(as_fn);
            let enum_b = d
                .get(scope, ek.into())
                .is_none_or(|v| v.boolean_value(scope));
            let cfg_b = d
                .get(scope, ck.into())
                .is_none_or(|v| v.boolean_value(scope));
            let slot = alloc_patch_slot(scope, global, orig_s.into());
            if let Some(new_s) = make_native_fn(scope, cb_csp_img_src_set, "set src", 1, Some(slot))
            {
                let k: Local<Name> = v8_str(scope, "src").into();
                define_accessor(scope, &h, img_proto, k, orig_g, Some(new_s), enum_b, cfg_b);
            }
        }
    }
    fetch_hook::install_fetch_sec_wrapper(scope, global);
    install_nav_server_timing_wrapper(scope, global, &h);
}

webidl_cb!(fn cb_nav_st_to_json(scope, args, mut rv) {
    let this = args.this();
    let out = v8::Object::new(scope);
    for k in ["name", "duration", "description"] {
        if let Some(v) = get_prop(scope, this, k) {
            set_prop(scope, out, k, v);
        }
    }
    rv.set(out.into());
});

webidl_cb!(fn cb_nav_server_timing_get(scope, args, mut rv) -> Option<()> {
    let orig_get = read_patch_slot(scope, args.data()).and_then(as_fn)?;
    let this = args.this();
    let orig_val = orig_get.call(scope, this.into(), &[])?;
    let is_empty_arr = Local::<v8::Array>::try_from(orig_val).is_ok_and(|a| a.length() == 0);
    if !is_empty_arr {
        rv.set(orig_val);
        return None;
    }
    let is_nav = get_prop(scope, this, "entryType")
        .filter(|v| v.is_string())
        .is_some_and(|v| v.to_rust_string_lossy(scope) == "navigation");
    if !is_nav {
        rv.set(orig_val);
        return None;
    }
    if let Some(cached) = get_priv(scope, this, "diting:nav_server_timing").and_then(as_arr) {
        rv.set(cached.into());
        return None;
    }
    let global = scope.get_current_context().global(scope);
    let Some(items) = prop_obj(scope, global, "_OPS")
        .and_then(|ops| {
            let k = v8_str(scope, "__doc_server_timing__");
            let emp = v8_str(scope, "");
            call_method(
                scope,
                ops,
                "op_csp_doc_report_only_check",
                &[k.into(), emp.into()],
            )
        })
        .and_then(as_arr)
    else {
        rv.set(orig_val);
        return None;
    };
    let pst_proto = prop_obj(scope, global, "PerformanceServerTiming")
        .and_then(|c| get_prop(scope, c, "prototype"));
    let oc = prop_obj(scope, global, "Object");
    let out = v8::Array::new(scope, 0);
    let mut oi = 0u32;
    for i in 0..items.length() {
        let Some(item) = idx_obj(scope, items, i) else {
            continue;
        };
        let entry = match pst_proto {
            Some(p) => v8::Object::with_prototype_and_properties(scope, p, &[], &[]),
            None => v8::Object::new(scope),
        };
        for k in ["name", "duration", "description"] {
            if let Some(v) = get_prop(scope, item, k) {
                let kk = v8_str(scope, k);
                let _ =
                    entry.define_own_property(scope, kk.into(), v, PropertyAttribute::READ_ONLY);
            }
        }
        if let Some(tj) = make_native_fn(scope, cb_nav_st_to_json, "toJSON", 0, None) {
            let tk = v8_str(scope, "toJSON");
            let _ = entry.define_own_property(
                scope,
                tk.into(),
                tj.into(),
                PropertyAttribute::DONT_ENUM,
            );
        }
        if let Some(o) = oc {
            let _ = call_method(scope, o, "freeze", &[entry.into()]);
        }
        out.set_index(scope, oi, entry.into());
        oi += 1;
    }
    if let Some(o) = oc {
        let _ = call_method(scope, o, "freeze", &[out.into()]);
    }
    set_priv(scope, this, "diting:nav_server_timing", out.into());
    rv.set(out.into());
});

fn install_nav_server_timing_wrapper(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    h: &ObjHelpers<'_>,
) {
    let Some(prt_proto) = prop_obj(scope, global, "PerformanceResourceTiming")
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(as_obj)
    else {
        return;
    };
    let st_name: Local<Name> = v8_str(scope, "serverTiming").into();
    let Some(d) = get_own_desc(scope, h, prt_proto, st_name) else {
        return;
    };
    let gk = v8_str(scope, "get");
    let ek = v8_str(scope, "enumerable");
    let ck = v8_str(scope, "configurable");
    let Some(orig_g) = d.get(scope, gk.into()).and_then(as_fn) else {
        return;
    };
    let enum_b = d
        .get(scope, ek.into())
        .is_none_or(|v| v.boolean_value(scope));
    let cfg_b = d
        .get(scope, ck.into())
        .is_none_or(|v| v.boolean_value(scope));
    let slot = alloc_patch_slot(scope, global, orig_g.into());
    if let Some(new_g) = make_native_fn(
        scope,
        cb_nav_server_timing_get,
        "get serverTiming",
        0,
        Some(slot),
    ) {
        let k: Local<Name> = v8_str(scope, "serverTiming").into();
        define_accessor(scope, h, prt_proto, k, Some(new_g), None, enum_b, cfg_b);
    }
}

pub(super) fn sync_reporting_frame_globals(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    let Some(fg) = priv_get_arr(scope, global, b"diting#g:frame_globals") else {
        return;
    };
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };
    for name in [
        "ReportingObserver",
        "ReportBody",
        "CSPViolationReportBody",
        "IntegrityViolationReportBody",
        "fetch",
    ] {
        let kn_s = v8_str(scope, name);
        let kn: Local<Name> = kn_s.into();
        let Some(desc) = get_own_desc(scope, &h, global, kn) else {
            continue;
        };
        let mut updated = false;
        for i in 0..fg.length() {
            if let Some(pair) = idx_arr(scope, fg, i)
                && pair
                    .get_index(scope, 0)
                    .filter(|v| v.is_string())
                    .is_some_and(|v| v.to_rust_string_lossy(scope) == name)
            {
                pair.set_index(scope, 1, desc.into());
                updated = true;
                break;
            }
        }
        if !updated {
            let pair = v8::Array::new(scope, 2);
            pair.set_index(scope, 0, kn_s.into());
            pair.set_index(scope, 1, desc.into());
            let next_i = fg.length();
            fg.set_index(scope, next_i, pair.into());
        }
    }
}

webidl_cb!(fn cb_wasm_streaming_entry(scope, global, args, mut rv) -> Option<()> {
    if let Some(step_arr) = as_arr(args.data()) {
        let step = idx_i32(scope, step_arr, 0).unwrap_or(0);
        let import_obj = step_arr
            .get_index(scope, 1)
            .unwrap_or_else(|| v8::undefined(scope).into());
        if step == 10 || step == 11 {
            let Some(resp) = as_obj(args.get(0)) else {
                throw_type_error(scope, "Argument 0 must be a Response");
                return None;
            };
            if !prop_bool(scope, resp, "ok") {
                throw_type_error(
                    scope,
                    "HTTP error status code in WebAssembly streaming compilation",
                );
                return None;
            }
            let ct = prop_obj(scope, resp, "headers")
                .and_then(|h| {
                    let ck = v8_str(scope, "content-type");
                    call_method(scope, h, "get", &[ck.into()])
                })
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            if !ct
                .split(';')
                .next()
                .unwrap_or("")
                .trim()
                .eq_ignore_ascii_case("application/wasm")
            {
                throw_type_error(
                    scope,
                    "Incorrect response MIME type. Expected 'application/wasm'.",
                );
                return None;
            }
            let Some(ab_p) = call_method(scope, resp, "arrayBuffer", &[]).and_then(as_obj) else {
                throw_type_error(scope, "Response missing arrayBuffer()");
                return None;
            };
            let next_data = v8::Array::new(scope, 2);
            let next_step = v8::Integer::new(scope, if step == 10 { 20 } else { 21 });
            next_data.set_index(scope, 0, next_step.into());
            next_data.set_index(scope, 1, import_obj);
            if let Some(cb) = mk_runtime_fn(scope, cb_wasm_streaming_entry, next_data.into(), 1) {
                rv_opt(&mut rv, call_method(scope, ab_p, "then", &[cb.into()]));
            }
            return None;
        }
        let wasm = prop_obj(scope, global, "WebAssembly")?;
        let bytes = args.get(0);
        let res = if step == 20 {
            call_method(scope, wasm, "compile", &[bytes])
        } else if import_obj.is_undefined() {
            call_method(scope, wasm, "instantiate", &[bytes])
        } else {
            call_method(scope, wasm, "instantiate", &[bytes, import_obj])
        };
        rv_opt(&mut rv, res);
        return None;
    }

    let is_inst = args.data().int32_value(scope).unwrap_or(0) == 1;
    let resolved = prop_obj(scope, global, "Promise")
        .and_then(|pc| call_method(scope, pc, "resolve", &[args.get(0)]))
        .and_then(as_obj)?;
    let step_data = v8::Array::new(scope, 2);
    let step_v = v8::Integer::new(scope, if is_inst { 11 } else { 10 });
    step_data.set_index(scope, 0, step_v.into());
    step_data.set_index(scope, 1, args.get(1));
    if let Some(cb) = mk_runtime_fn(scope, cb_wasm_streaming_entry, step_data.into(), 1) {
        rv_opt(&mut rv, call_method(scope, resolved, "then", &[cb.into()]));
    }
});

pub fn install_wasm_compile_streaming(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    let Some(wasm) = prop_obj(scope, global, "WebAssembly") else {
        return;
    };
    for (name, flag) in [("compileStreaming", 0i32), ("instantiateStreaming", 1i32)] {
        if !get_prop(scope, wasm, name).is_some_and(|v| v.is_function()) {
            let dv: Local<v8::Value> = v8::Integer::new(scope, flag).into();
            if let Some(f) = make_native_fn(scope, cb_wasm_streaming_entry, name, 1, Some(dv)) {
                let k = v8_str(scope, name);
                let _ =
                    wasm.define_own_property(scope, k.into(), f.into(), PropertyAttribute::NONE);
            }
        }
    }
}

webidl_cb!(pub(super) fn cb_iframe_xslt_fetched(scope, global, args) -> Option<()> {
    let parsed = crate::webidl::core::v8_util::as_obj_or_parse_json(scope, args.get(0))?;
    let body = get_prop(scope, parsed, "body")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .filter(|s| !s.is_empty())
        .or_else(|| {
            get_prop(scope, parsed, "bodyBase64")
                .filter(|v| v.is_string())
                .map(|v| {
                    let b64 = v.to_rust_string_lossy(scope);
                    let bytes = crate::webidl::fetch::fetch_helpers::decode_base64_clean(&b64);
                    String::from_utf8_lossy(&bytes).into_owned()
                })
        })?;
    let cfg = as_arr(args.data())?;
    let (Some(ops), Some(iframe_csp), Some(doc), Some(win)) = (
        idx_obj(scope, cfg, 0),
        idx_obj(scope, cfg, 1),
        idx_obj(scope, cfg, 2),
        idx_obj(scope, cfg, 3),
    ) else {
        return None;
    };
    let xsl_url = cfg
        .get_index(scope, 4)
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let (includes, doc_urls) =
        crate::webidl::window::tail_xslt_pseudo::extract_xslt_external_refs(&body);
    for (kind, urls) in [("script", includes), ("connect", doc_urls)] {
        for raw in urls {
            let resolved = fetch_hook::resolve_url_str(&raw, &xsl_url);
            let payload = v8::Object::new(scope);
            set_prop_str(scope, payload, "kind", kind);
            set_prop_str(scope, payload, "targetUrl", &resolved);
            set_prop_bool(scope, payload, "isInline", false);
            let chk = fetch_hook::eval_iframe_csp_action(
                scope,
                global,
                ops,
                Some(iframe_csp),
                Some(doc),
                payload.into(),
            );
            iframe_csp::queue_iframe_spvs(
                scope,
                global,
                doc.into(),
                win.into(),
                doc.into(),
                chk.violations,
            );
        }
    }
});

/// Enforce CSP (including `'url-sha*'` raw specifier matching) for Worklet module
/// loads initiated from inside an iframe document.
pub(crate) fn check_iframe_worklet_csp(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    owner_doc: Local<'_, v8::Object>,
    owner_win: Local<'_, v8::Object>,
    csp_kind: &str,
    target_url: &str,
    raw_src: &str,
) -> bool {
    let ic = prop_obj(scope, owner_doc, "__diting_iframeCsp")
        .or_else(|| prop_obj(scope, owner_win, "__diting_iframeCsp"))
        .or_else(|| {
            let el = prop_obj(scope, owner_doc, "_iframeEl")?;
            init_iframe_csp_for_el(scope, global, el);
            prop_obj(scope, owner_doc, "__diting_iframeCsp")
        });
    let Some(iframe_csp) = ic.filter(|c| iframe_csp::has_iframe_csp_policies(scope, *c)) else {
        return true;
    };
    let Some(ops) = prop_obj(scope, global, "_OPS") else {
        return true;
    };
    let payload = v8::Object::new(scope);
    set_prop_str(scope, payload, "kind", csp_kind);
    set_prop_str(scope, payload, "targetUrl", target_url);
    set_prop_str(scope, payload, "rawSrc", raw_src);
    set_prop_bool(scope, payload, "isInline", false);
    let chk = fetch_hook::eval_iframe_csp_action(
        scope,
        global,
        ops,
        Some(iframe_csp),
        Some(owner_doc),
        payload.into(),
    );
    iframe_csp::queue_iframe_spvs(
        scope,
        global,
        owner_doc.into(),
        owner_win.into(),
        owner_doc.into(),
        chk.violations,
    );
    !chk.blocked
}

/// Enforce CSP `webrtc` directive against an iframe document's Policy Container.
pub(crate) fn check_iframe_webrtc_csp(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    owner_doc: Local<'_, v8::Object>,
    owner_win: Local<'_, v8::Object>,
) -> bool {
    let ic = prop_obj(scope, owner_doc, "__diting_iframeCsp")
        .or_else(|| prop_obj(scope, owner_win, "__diting_iframeCsp"));
    let Some(iframe_csp) = ic.filter(|c| iframe_csp::has_iframe_csp_policies(scope, *c)) else {
        return true;
    };
    let Some(ops) = prop_obj(scope, global, "_OPS") else {
        return true;
    };
    let payload = v8::Object::new(scope);
    set_prop_str(scope, payload, "kind", "webrtc");
    let chk = fetch_hook::eval_iframe_csp_action(
        scope,
        global,
        ops,
        Some(iframe_csp),
        Some(owner_doc),
        payload.into(),
    );
    iframe_csp::queue_iframe_spvs(
        scope,
        global,
        owner_doc.into(),
        owner_win.into(),
        owner_doc.into(),
        chk.violations,
    );
    !chk.blocked
}

const PRIV_DCL_SWEEP_HOOKED: &[u8] = b"diting#g:cspDclSweepHooked";

/// Register the internal `DOMContentLoaded` parser CSP sweep once per Window
/// realm. When invoked eagerly from `run_diting_init` before `set_dom(dom)`
/// (`global.document === null`), attaches in capture phase on `window` so
/// `DOMContentLoaded` dispatched on `document` still sweeps parser-inserted
/// `[style]` and `<object>`/`<embed>` elements before any page listener runs.
pub(super) fn ensure_dcl_csp_sweep_hooked(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    if crate::webidl::core::v8_util::priv_get_bool(scope, global, PRIV_DCL_SWEEP_HOOKED) {
        return;
    }
    let Some(state) = get_priv(scope, global, dom_hook::PRIV_DOM_HOOK_STATE).and_then(as_arr)
    else {
        return;
    };
    let Some(tgt) = prop_obj(scope, global, "document")
        .filter(|d| prop_fn(scope, *d, "addEventListener").is_some())
        .or_else(|| {
            (prop_obj(scope, global, "Document").is_some()
                && prop_fn(scope, global, "addEventListener").is_some())
            .then_some(global)
        })
    else {
        return;
    };
    let cfg = v8::Array::new(scope, 5);
    let null_v: Local<v8::Value> = v8::null(scope).into();
    let rem_v = prop_fn(scope, tgt, "removeEventListener")
        .map(Into::into)
        .unwrap_or(null_v);
    cfg.set_index(scope, 0, state.into());
    cfg.set_index(scope, 1, tgt.into());
    cfg.set_index(scope, 2, rem_v);
    cfg.set_index(scope, 3, null_v);
    cfg.set_index(scope, 4, v8::Boolean::new(scope, false).into());
    if let Some(dcl_cb) = fetch_hook::mk_rt_fn(scope, dom_hook::cb_dcl_sweep, cfg.into(), 1) {
        cfg.set_index(scope, 3, dcl_cb.into());
        fetch_hook::def_hidden_ro(
            scope,
            dcl_cb.into(),
            "__diting_internal_listener",
            v8::Boolean::new(scope, true).into(),
        );
        let opts = v8::Object::new(scope);
        set_prop_bool(scope, opts, "capture", true);
        let ev_n = v8_str(scope, "DOMContentLoaded");
        let _ = call_method(
            scope,
            tgt,
            "addEventListener",
            &[ev_n.into(), dcl_cb.into(), opts.into()],
        );
        crate::webidl::core::v8_util::priv_set_bool(scope, global, PRIV_DCL_SWEEP_HOOKED, true);
    }
}
