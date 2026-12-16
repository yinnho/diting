//! Extended CSP3 runtime wrappers: `report-uri` network deduplication,
//! `frame-ancestors`-blocked `HTMLIFrameElement.{contentDocument,contentWindow}`
//! handling, and synchronous `HTMLImageElement.prototype.src` CSP enforcement
//! (preserving JS callsite, covering `data:`/`blob:` images, and preventing
//! duplicate parser subresource-boot reports).

#[path = "csp_fetch_hook_d2.rs"]
mod fetch_hook;
#[path = "csp_iframe_d2.rs"]
mod iframe_csp;

pub(crate) use fetch_hook::{
    ensure_ops_fetch_hooked, record_inserted_subresource_meta, record_pending_iframe_csp,
    record_pending_img_meta,
};
pub(crate) use iframe_csp::hoist_iframe_lexical_decls;

use super::{
    cb_report_to_json, check_element_csp, get_priv, mk_runtime_fn, push_typed_report_to_observers,
    set_priv, PRIV_IV_BODY, PRIV_REPORT_BODY_BRAND,
};
use crate::webidl::blob_form_d1e::{call_global, get_prop, set_prop, v8_str};
use crate::webidl::convert::{illegal_invocation, throw_type_error};
use crate::webidl::finalize::{get_own_desc, obj_helpers, ObjHelpers};
use crate::webidl::finalize_window::{
    alloc_patch_slot, define_accessor, make_native_fn, read_patch_slot, RawCb,
};
use crate::webidl::worker_d1m::call_method;
use v8::{
    FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, PropertyAttribute, ReturnValue,
};

const PRIV_SENT_CSP_REPORTS: &str = "diting:sent_csp_reports";
const PRIV_IMG_CSP_PRECHECKED: &str = "diting:img_csp_prechecked";
const MAX_SENT_REPORT_KEYS: usize = 512;

const IV_BODY_FIELDS: [&str; 4] = ["documentURL", "blockedURL", "destination", "reportOnly"];

pub(super) const EXT_REFS: [RawCb; 14] = [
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
    fetch_hook::FETCH_HOOK_REFS[0],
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

unsafe extern "C" fn cb_iv_body_getter(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Some(vals) = get_priv(scope, args.this(), PRIV_IV_BODY)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    if let Some(v) = vals.get_index(scope, args.data().uint32_value(scope).unwrap_or(0)) {
        rv.set(v);
    }
}

unsafe extern "C" fn cb_iv_body_to_json(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Some(vals) = get_priv(scope, args.this(), PRIV_IV_BODY)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    rv.set(iv_array_to_plain_obj(scope, vals).into());
}

pub(super) unsafe extern "C" fn cb_push_integrity_report(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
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

    let body = if let Some(proto) = get_prop(scope, global, "IntegrityViolationReportBody")
        .and_then(|c| Local::<v8::Object>::try_from(c).ok())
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
    let ty_v = v8_str(scope, "integrity-violation");
    set_prop(scope, report, "type", ty_v.into());
    set_prop(scope, report, "url", dv.into());
    set_prop(scope, report, "body", body.into());
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    if let Some(tj) = mk_runtime_fn(scope, cb_report_to_json, undef, 0) {
        let k = v8_str(scope, "toJSON");
        let _ =
            report.define_own_property(scope, k.into(), tj.into(), PropertyAttribute::DONT_ENUM);
    }
    push_typed_report_to_observers(scope, global, "integrity-violation", report);
}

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
        let t = get_prop(scope, global, "__diting_nextSpvTarget")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
        if t.is_some() {
            let undef: Local<v8::Value> = v8::undefined(scope).into();
            set_prop(scope, global, "__diting_nextSpvTarget", undef);
        }
        t
    } else {
        None
    };
    let (mut eff_line, mut eff_col) = (line_override, col_override);
    if eff_line == 0 {
        if let Some(loc_arr) = get_prop(scope, global, "__diting_nextSpvLoc")
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        {
            eff_line = loc_arr
                .get_index(scope, 0)
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            eff_col = loc_arr
                .get_index(scope, 1)
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            let undef: Local<v8::Value> = v8::undefined(scope).into();
            set_prop(scope, global, "__diting_nextSpvLoc", undef);
        }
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
            return call_global(scope, global, "_wrapEl", &[nv.into()])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok());
        }
        return None;
    }
    Local::<v8::Object>::try_from(arg).ok()
}

pub(super) fn resolve_connected_spv_target<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    explicit_target: Option<Local<'s, v8::Object>>,
) -> Local<'s, v8::Object> {
    let doc_opt =
        get_prop(scope, global, "document").and_then(|d| Local::<v8::Object>::try_from(d).ok());
    let connected = explicit_target.and_then(|t| {
        let is_doc_or_win = doc_opt.is_some_and(|d| d.strict_equals(t.into()))
            || global.strict_equals(t.into())
            || get_prop(scope, t, "nodeType")
                .and_then(|nt| nt.int32_value(scope))
                .is_some_and(|nt| nt == 9);
        if is_doc_or_win {
            return Some(t);
        }
        let is_conn = get_prop(scope, t, "isConnected").is_some_and(|b| b.boolean_value(scope));
        let same_doc = doc_opt.is_none_or(|d| {
            get_prop(scope, t, "ownerDocument").is_none_or(|od| od.strict_equals(d.into()))
        });
        (is_conn && same_doc).then_some(t)
    });
    connected.or(doc_opt).unwrap_or(global)
}

pub(super) fn is_same_doc_fragment_nav(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el_val: Local<'_, v8::Value>,
    trimmed: &str,
) -> bool {
    if !trimmed.contains('#') {
        return false;
    }
    let Ok(el) = Local::<v8::Object>::try_from(el_val) else {
        return false;
    };
    let cur = get_prop(scope, el, "_iframeDoc")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|d| get_prop(scope, d, "_url"))
        .or_else(|| get_prop(scope, el, "_iframeLoadUrl"))
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if cur.is_empty() || cur == "about:blank" || cur == "about:srcdoc" {
        return false;
    }
    let base = get_prop(scope, global, "location")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|l| get_prop(scope, l, "href"))
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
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
    let set = if let Some(existing) = get_priv(scope, global, PRIV_SENT_CSP_REPORTS)
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
    {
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
    let map = if let Some(existing) = get_priv(scope, global, PRIV_IMG_CSP_PRECHECKED)
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
    {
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
pub(super) fn consume_prechecked_img_csp(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    url: &str,
) -> bool {
    let Some(map) = get_priv(scope, global, PRIV_IMG_CSP_PRECHECKED)
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
    else {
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
    if get_prop(scope, el, "isConnected").is_some_and(|v| v.boolean_value(scope)) {
        return true;
    }
    let mut cur = el;
    for _ in 0..64 {
        let Some(p) = get_prop(scope, cur, "parentNode")
            .filter(|v| !v.is_null_or_undefined())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            return false;
        };
        if get_prop(scope, p, "nodeType").and_then(|v| v.int32_value(scope)) == Some(9) {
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
    if get_prop(scope, el, "_iframeBlocked").is_some_and(|v| v.boolean_value(scope)) {
        return true;
    }
    let doc_url = get_prop(scope, el, "_iframeDoc")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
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
    let k = v8_str(scope, "_iframeBlocked");
    let _ = el.define_own_property(scope, k.into(), tv.into(), PropertyAttribute::DONT_ENUM);
    true
}

unsafe extern "C" fn cb_csp_iframe_cdoc_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Some(orig_get) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let this = args.this();
    if detect_and_stamp_iframe_blocked(scope, this) {
        rv.set_null();
        return;
    }
    if let Some(res) = orig_get.call(scope, this.into(), &[]) {
        rv.set(res);
    }
}

unsafe extern "C" fn cb_csp_iframe_cwin_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Some(orig_get) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    if detect_and_stamp_iframe_blocked(scope, this) {
        if !is_iframe_connected_or_nested(scope, this) {
            rv.set_null();
            return;
        }
        if get_prop(scope, global, "__diting_frameWindowFace").is_some_and(|v| v.is_function()) {
            if let Some(face) =
                call_global(scope, global, "__diting_frameWindowFace", &[this.into()])
            {
                rv.set(face);
                return;
            }
        }
        rv.set_null();
        return;
    }
    if let Some(res) = orig_get.call(scope, this.into(), &[]) {
        rv.set(res);
    }
}

fn is_iframe_receiver(scope: &mut v8::PinScope<'_, '_>, this: Local<'_, v8::Object>) -> bool {
    get_prop(scope, this, "localName")
        .or_else(|| get_prop(scope, this, "tagName"))
        .filter(|v| v.is_string())
        .is_some_and(|v| v.to_rust_string_lossy(scope).eq_ignore_ascii_case("iframe"))
}

unsafe extern "C" fn cb_iframe_csp_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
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
}

unsafe extern "C" fn cb_iframe_csp_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    if !is_iframe_receiver(scope, this) {
        illegal_invocation(scope);
        return;
    }
    let Some(vs) = args.get(0).to_string(scope) else {
        return;
    };
    let k = v8_str(scope, "csp");
    let _ = call_method(scope, this, "setAttribute", &[k.into(), vs.into()]);
}

unsafe extern "C" fn cb_csp_iframe_src_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(orig_set) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let this = args.this();
    let v = args.get(0);
    let global = scope.get_current_context().global(scope);
    if v.boolean_value(scope) {
        ensure_ops_fetch_hooked(scope, global);
        let is_conn = get_prop(scope, this, "isConnected").is_some_and(|c| c.boolean_value(scope))
            || is_iframe_connected_or_nested(scope, this);
        if is_conn {
            if let Some(vs_js) = v.to_string(scope) {
                let vs = vs_js.to_rust_string_lossy(scope);
                record_pending_iframe_csp(scope, global, this, vs.trim());
            }
        }
    }
    let _ = orig_set.call(scope, this.into(), &[v]);
}

unsafe extern "C" fn cb_csp_img_error_dispatch(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(img) = Local::<v8::Object>::try_from(args.data()) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    v8::tc_scope!(let tc, scope);
    if let Some(ev_ctor) =
        get_prop(tc, global, "Event").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let ev_ty = v8_str(tc, "error");
        if let Some(ev) = ev_ctor.new_instance(tc, &[ev_ty.into()]) {
            let _ = call_method(tc, img, "dispatchEvent", &[ev.into()]);
        }
    }
    if tc.has_caught() {
        tc.reset();
    }
}

unsafe extern "C" fn cb_csp_img_src_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(orig_set) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let this = args.this();
    let is_img = get_prop(scope, this, "localName")
        .or_else(|| get_prop(scope, this, "tagName"))
        .filter(|v| v.is_string())
        .is_some_and(|v| v.to_rust_string_lossy(scope).eq_ignore_ascii_case("img"));
    if !is_img {
        let _ = orig_set.call(scope, this.into(), &[args.get(0)]);
        return;
    }
    let val_arg = args.get(0);
    let Some(val_v8_s) = val_arg.to_string(scope) else {
        return;
    };
    let raw_str = val_v8_s.to_rust_string_lossy(scope);
    // Mark as JS-managed so `PARSER_SUBRESOURCE_BOOT_JS` will not re-check and
    // emit a duplicate CSP report for this image element.
    let bk = v8_str(scope, "_ditingRtBooted");
    let tv = v8::Boolean::new(scope, true);
    let _ = this.define_own_property(scope, bk.into(), tv.into(), PropertyAttribute::DONT_ENUM);

    let trimmed = raw_str.trim();
    if trimmed.is_empty() {
        let _ = orig_set.call(scope, this.into(), &[val_v8_s.into()]);
        return;
    }
    let global = scope.get_current_context().global(scope);
    let owner_doc =
        get_prop(scope, this, "ownerDocument").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let iframe_csp_obj = owner_doc
        .and_then(|d| get_prop(scope, d, "__diting_iframeCsp"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let full_url = if let Some(od) = owner_doc.filter(|_| iframe_csp_obj.is_some()) {
        let base = get_prop(scope, od, "baseURI")
            .or_else(|| get_prop(scope, od, "_url"))
            .or_else(|| get_prop(scope, od, "URL"))
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        url::Url::parse(trimmed)
            .ok()
            .or_else(|| {
                url::Url::parse(&base)
                    .ok()
                    .and_then(|b| b.join(trimmed).ok())
            })
            .map(|u| u.to_string())
            .unwrap_or_else(|| trimmed.to_string())
    } else {
        call_global(scope, global, "_resolveUrl", &[val_v8_s.into()])
            .and_then(|v| v.to_string(scope))
            .map(|s| s.to_rust_string_lossy(scope))
            .unwrap_or_else(|| trimmed.to_string())
    };

    let allowed = if let (Some(ic), Some(od)) = (iframe_csp_obj, owner_doc) {
        let csp_s = get_prop(scope, ic, "csp")
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let csp_ro_s = get_prop(scope, ic, "cspRo")
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let doc_u = get_prop(scope, ic, "docUrl")
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let mut meta_list = Vec::new();
        if let Some(ma) =
            get_prop(scope, ic, "metaPolicies").and_then(|v| Local::<v8::Array>::try_from(v).ok())
        {
            for i in 0..ma.length() {
                if let Some(mv) = ma.get_index(scope, i).filter(|v| v.is_string()) {
                    meta_list.push(mv.to_rust_string_lossy(scope));
                }
            }
        }
        if csp_s.is_empty() && csp_ro_s.is_empty() && meta_list.is_empty() {
            true
        } else {
            let pobj = v8::Object::new(scope);
            let cv = v8_str(scope, &csp_s);
            let crv = v8_str(scope, &csp_ro_s);
            let duv = v8_str(scope, &doc_u);
            let kv_img = v8_str(scope, "img");
            let tuv = v8_str(scope, &full_url);
            let flv = v8::Boolean::new(scope, false);
            let marr = v8::Array::new(scope, meta_list.len() as i32);
            for (mi, ms) in meta_list.iter().enumerate() {
                let msv = v8_str(scope, ms);
                marr.set_index(scope, mi as u32, msv.into());
            }
            set_prop(scope, pobj, "csp", cv.into());
            set_prop(scope, pobj, "cspRo", crv.into());
            set_prop(scope, pobj, "metaPolicies", marr.into());
            set_prop(scope, pobj, "docUrl", duv.into());
            set_prop(scope, pobj, "kind", kv_img.into());
            set_prop(scope, pobj, "targetUrl", tuv.into());
            set_prop(scope, pobj, "isInline", flv.into());
            let raw = v8::json::stringify(scope, pobj.into())
                .and_then(|pv| {
                    let ops = get_prop(scope, global, "_OPS")
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
                    let emp = v8_str(scope, "");
                    let kv = v8_str(scope, "__csp_check_iframe__");
                    call_method(
                        scope,
                        ops,
                        "op_csp_check_policy",
                        &[pv.into(), emp.into(), kv.into(), emp.into()],
                    )
                })
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            if raw.is_empty() {
                true
            } else {
                let parsed = {
                    v8::tc_scope!(let tc, scope);
                    let rv = v8_str(tc, &raw);
                    v8::json::parse(tc, rv).and_then(|x| Local::<v8::Object>::try_from(x).ok())
                };
                if let Some(res_obj) = parsed {
                    if let Some(vs) = get_prop(scope, res_obj, "violations")
                        .and_then(|x| Local::<v8::Array>::try_from(x).ok())
                    {
                        if let Some(ctor) = get_prop(scope, global, "SecurityPolicyViolationEvent")
                            .and_then(|x| Local::<v8::Function>::try_from(x).ok())
                        {
                            for vi in 0..vs.length() {
                                let Some(viol) = vs
                                    .get_index(scope, vi)
                                    .and_then(|x| Local::<v8::Object>::try_from(x).ok())
                                else {
                                    continue;
                                };
                                let init = v8::Object::new(scope);
                                let tv = v8::Boolean::new(scope, true);
                                set_prop(scope, init, "bubbles", tv.into());
                                set_prop(scope, init, "composed", tv.into());
                                for f in [
                                    "documentURI",
                                    "referrer",
                                    "blockedURI",
                                    "violatedDirective",
                                    "effectiveDirective",
                                    "originalPolicy",
                                    "disposition",
                                    "sourceFile",
                                    "sample",
                                ] {
                                    if let Some(fv) = get_prop(scope, viol, f) {
                                        set_prop(scope, init, f, fv);
                                    }
                                }
                                let ty = v8_str(scope, "securitypolicyviolation");
                                v8::tc_scope!(let tc, scope);
                                if let Some(ev) = ctor.new_instance(tc, &[ty.into(), init.into()]) {
                                    let _ = call_method(tc, od, "dispatchEvent", &[ev.into()]);
                                }
                            }
                        }
                    }
                    !get_prop(scope, res_obj, "blocked").is_some_and(|x| x.boolean_value(scope))
                } else {
                    true
                }
            }
        }
    } else {
        check_element_csp(scope, global, "img", &full_url, "")
    };
    if !allowed {
        let sk = v8_str(scope, "src");
        let _ = call_method(scope, this, "setAttribute", &[sk.into(), val_v8_s.into()]);
        if let Some(st) = get_prop(scope, global, "__diting_imgState")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|wm| call_method(scope, wm, "get", &[this.into()]))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let fv = v8::Boolean::new(scope, false);
            set_prop(scope, st, "complete", fv.into());
        }
        if let Some(cb) = mk_runtime_fn(scope, cb_csp_img_error_dispatch, this.into(), 0) {
            let _ = call_global(scope, global, "queueMicrotask", &[cb.into()]);
        }
        return;
    }
    let low = full_url.to_ascii_lowercase();
    if !low.starts_with("data:") && !low.starts_with("blob:") {
        record_prechecked_img_csp(scope, global, &full_url);
        if iframe_csp_obj.is_none() && (low.starts_with("http://") || low.starts_with("https://")) {
            record_pending_img_meta(scope, global, this, &full_url);
        }
    }
    let pass_val: Local<v8::Value> = if iframe_csp_obj.is_some() && full_url != trimmed {
        v8_str(scope, &full_url).into()
    } else {
        val_v8_s.into()
    };
    let _ = orig_set.call(scope, this.into(), &[pass_val]);
}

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

    if let Some(iframe_proto) = get_prop(scope, global, "HTMLIFrameElement")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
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
            if let Some(d) = get_own_desc(scope, &h, iframe_proto, pk) {
                if let Some(orig_g) = d
                    .get(scope, gk.into())
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                {
                    let orig_s = d
                        .get(scope, sk.into())
                        .and_then(|v| Local::<v8::Function>::try_from(v).ok());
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
        if let Some(d) = get_own_desc(scope, &h, iframe_proto, src_k) {
            if let Some(orig_s) = d
                .get(scope, sk.into())
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                let orig_g = d
                    .get(scope, gk.into())
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok());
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
    }

    if let Some(img_proto) = get_prop(scope, global, "HTMLImageElement")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let sk_name: Local<Name> = v8_str(scope, "src").into();
        if let Some(d) = get_own_desc(scope, &h, img_proto, sk_name) {
            if let Some(orig_s) = d
                .get(scope, sk.into())
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                let orig_g = d
                    .get(scope, gk.into())
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok());
                let enum_b = d
                    .get(scope, ek.into())
                    .is_none_or(|v| v.boolean_value(scope));
                let cfg_b = d
                    .get(scope, ck.into())
                    .is_none_or(|v| v.boolean_value(scope));
                let slot = alloc_patch_slot(scope, global, orig_s.into());
                if let Some(new_s) =
                    make_native_fn(scope, cb_csp_img_src_set, "set src", 1, Some(slot))
                {
                    let k: Local<Name> = v8_str(scope, "src").into();
                    define_accessor(scope, &h, img_proto, k, orig_g, Some(new_s), enum_b, cfg_b);
                }
            }
        }
    }
    fetch_hook::install_fetch_sec_wrapper(scope, global);
    install_nav_server_timing_wrapper(scope, global, &h);
}

unsafe extern "C" fn cb_nav_st_to_json(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let out = v8::Object::new(scope);
    for k in ["name", "duration", "description"] {
        if let Some(v) = get_prop(scope, this, k) {
            set_prop(scope, out, k, v);
        }
    }
    rv.set(out.into());
}

unsafe extern "C" fn cb_nav_server_timing_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Some(orig_get) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let this = args.this();
    let Some(orig_val) = orig_get.call(scope, this.into(), &[]) else {
        return;
    };
    let is_empty_arr = Local::<v8::Array>::try_from(orig_val).is_ok_and(|a| a.length() == 0);
    if !is_empty_arr {
        rv.set(orig_val);
        return;
    }
    let is_nav = get_prop(scope, this, "entryType")
        .filter(|v| v.is_string())
        .is_some_and(|v| v.to_rust_string_lossy(scope) == "navigation");
    if !is_nav {
        rv.set(orig_val);
        return;
    }
    if let Some(cached) = get_priv(scope, this, "diting:nav_server_timing")
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        rv.set(cached.into());
        return;
    }
    let global = scope.get_current_context().global(scope);
    let raw_json = get_prop(scope, global, "_OPS")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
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
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if raw_json.is_empty() {
        rv.set(orig_val);
        return;
    }
    let parsed_arr = {
        v8::tc_scope!(let tc, scope);
        let jv = v8_str(tc, &raw_json);
        v8::json::parse(tc, jv).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    };
    let Some(items) = parsed_arr else {
        rv.set(orig_val);
        return;
    };
    let pst_proto = get_prop(scope, global, "PerformanceServerTiming")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"));
    let oc = get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let out = v8::Array::new(scope, 0);
    let mut oi = 0u32;
    for i in 0..items.length() {
        let Some(item) = items
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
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
}

fn install_nav_server_timing_wrapper(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    h: &ObjHelpers<'_>,
) {
    let Some(prt_proto) = get_prop(scope, global, "PerformanceResourceTiming")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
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
    let Some(orig_g) = d
        .get(scope, gk.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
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
    let Some(fg) = get_prop(scope, global, "__diting_frame_globals")
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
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
            if let Some(pair) = fg
                .get_index(scope, i)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            {
                if pair
                    .get_index(scope, 0)
                    .filter(|v| v.is_string())
                    .is_some_and(|v| v.to_rust_string_lossy(scope) == name)
                {
                    pair.set_index(scope, 1, desc.into());
                    updated = true;
                    break;
                }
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

unsafe extern "C" fn cb_wasm_streaming_entry(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);

    if let Ok(step_arr) = Local::<v8::Array>::try_from(args.data()) {
        let step = step_arr
            .get_index(scope, 0)
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(0);
        let import_obj = step_arr
            .get_index(scope, 1)
            .unwrap_or_else(|| v8::undefined(scope).into());
        if step == 10 || step == 11 {
            let Ok(resp) = Local::<v8::Object>::try_from(args.get(0)) else {
                throw_type_error(scope, "Argument 0 must be a Response");
                return;
            };
            if !get_prop(scope, resp, "ok").is_some_and(|v| v.boolean_value(scope)) {
                throw_type_error(
                    scope,
                    "HTTP error status code in WebAssembly streaming compilation",
                );
                return;
            }
            let ct = get_prop(scope, resp, "headers")
                .and_then(|h| Local::<v8::Object>::try_from(h).ok())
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
                return;
            }
            let Some(ab_p) = call_method(scope, resp, "arrayBuffer", &[])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                throw_type_error(scope, "Response missing arrayBuffer()");
                return;
            };
            let next_data = v8::Array::new(scope, 2);
            let next_step = v8::Integer::new(scope, if step == 10 { 20 } else { 21 });
            next_data.set_index(scope, 0, next_step.into());
            next_data.set_index(scope, 1, import_obj);
            if let Some(cb) = mk_runtime_fn(scope, cb_wasm_streaming_entry, next_data.into(), 1) {
                if let Some(p2) = call_method(scope, ab_p, "then", &[cb.into()]) {
                    rv.set(p2);
                }
            }
            return;
        }
        let Some(wasm) = get_prop(scope, global, "WebAssembly")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            return;
        };
        let bytes = args.get(0);
        let res = if step == 20 {
            call_method(scope, wasm, "compile", &[bytes])
        } else if import_obj.is_undefined() {
            call_method(scope, wasm, "instantiate", &[bytes])
        } else {
            call_method(scope, wasm, "instantiate", &[bytes, import_obj])
        };
        if let Some(p) = res {
            rv.set(p);
        }
        return;
    }

    let is_inst = args.data().int32_value(scope).unwrap_or(0) == 1;
    let Some(resolved) = get_prop(scope, global, "Promise")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|pc| call_method(scope, pc, "resolve", &[args.get(0)]))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let step_data = v8::Array::new(scope, 2);
    let step_v = v8::Integer::new(scope, if is_inst { 11 } else { 10 });
    step_data.set_index(scope, 0, step_v.into());
    step_data.set_index(scope, 1, args.get(1));
    if let Some(cb) = mk_runtime_fn(scope, cb_wasm_streaming_entry, step_data.into(), 1) {
        if let Some(p) = call_method(scope, resolved, "then", &[cb.into()]) {
            rv.set(p);
        }
    }
}

pub fn install_wasm_compile_streaming(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    let Some(wasm) =
        get_prop(scope, global, "WebAssembly").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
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
