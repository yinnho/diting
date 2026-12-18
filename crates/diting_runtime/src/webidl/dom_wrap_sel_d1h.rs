//! Phase D1h: DOM wrapper birth/identity machinery and input text-selection / date sanitization.
//!
//! Replaces:
//! - `domwrap.js`
//! - `input_selection.js`

use v8::{self, FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::dom_shims_d1c::install_hidden_val;
use super::finalize_window::{make_native_fn, wm_get, RawCb};
use super::tail_chrome157::make_ctor;
use super::tail_dom_canvas::{alloc_patch_slot, define_accessor, new_wm};

pub(super) fn mk_fn<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    cb: RawCb,
    name: &str,
    len: i32,
    data: Local<'s, v8::Value>,
) -> Local<'s, v8::Function> {
    make_native_fn(scope, cb, name, len, Some(data)).unwrap()
}

pub(super) fn mk_ctor<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    cb: RawCb,
    name: &str,
    len: i32,
    data: Local<'s, v8::Value>,
) -> Local<'s, v8::Function> {
    make_ctor(scope, cb, name, len, Some(data)).unwrap()
}

pub(super) fn def_acc_data<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    proto: Local<'_, v8::Object>,
    name: &str,
    getter: RawCb,
    setter: Option<RawCb>,
    data: Option<Local<'s, v8::Value>>,
) {
    let gn = format!("get {name}");
    let g = make_native_fn(scope, getter, &gn, 0, data);
    let s = setter.and_then(|cb| {
        let sn = format!("set {name}");
        make_native_fn(scope, cb, &sn, 1, data)
    });
    let k: Local<v8::Name> = v8_str(scope, name).into();
    define_accessor(scope, proto, k, g, s);
}

pub(crate) fn dom_wrap_sel_d1h_external_refs() -> [RawCb; 9] {
    [
        cb_element_class_for,
        cb_wrap,
        cb_wrap_el,
        cb_doc_get,
        cb_doc_set,
        cb_ns_mirror_selection,
        cb_ns_is_text_entry,
        cb_ns_sanitize_date_value,
        cb_date_draft_base,
    ]
}

// ============================================================================
// 1. domwrap.js
// ============================================================================

use super::v8_util::read_slot_obj;
use crate::dom_host::{with_dom_host, DomWrapMeta};

#[inline]
fn istr<'s>(scope: &mut v8::PinScope<'s, '_>, bytes: &[u8]) -> Local<'s, v8::String> {
    v8::String::new_from_one_byte(scope, bytes, v8::NewStringType::Internalized).unwrap()
}

#[inline]
fn istr_or_v8<'s>(scope: &mut v8::PinScope<'s, '_>, s: &str) -> Local<'s, v8::String> {
    if s.is_ascii() {
        istr(scope, s.as_bytes())
    } else {
        v8_str(scope, s)
    }
}

#[inline]
fn get_key<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
    bytes: &[u8],
) -> Option<Local<'s, v8::Value>> {
    let k = istr(scope, bytes);
    obj.get(scope, k.into())
}

#[inline]
fn wrap_state_priv_key<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k = istr(scope, b"diting::wrapState");
    v8::Private::for_api(scope, Some(k))
}

#[inline]
fn cached_doc_priv_key<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k = istr(scope, b"diting::cachedDoc");
    v8::Private::for_api(scope, Some(k))
}

#[inline]
pub(crate) fn cached_main_document<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Value>> {
    let pk = cached_doc_priv_key(scope);
    global
        .get_private(scope, pk)
        .filter(|v| v.is_object() && !v.is_null())
}

#[inline]
pub(crate) fn is_main_document_fast(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
) -> bool {
    if let Some(cached) = cached_main_document(scope, global) {
        if cached.strict_equals(doc.into()) {
            return true;
        }
    }
    get_key(scope, global, b"document").is_some_and(|d| d.strict_equals(doc.into()))
}

#[inline]
fn cache_map_from_state<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    state: Option<Local<'_, v8::Object>>,
) -> Option<Local<'s, v8::Map>> {
    if let Some(st) = state {
        if let Some(m) =
            get_key(scope, st, b"cache").and_then(|v| Local::<v8::Map>::try_from(v).ok())
        {
            return Some(m);
        }
    }
    get_key(scope, global, b"_cacheRef").and_then(|v| Local::<v8::Map>::try_from(v).ok())
}

/// Direct C++ `_cacheRef` lookup matching `_cacheLive` (`dom_tokens_life_d1g.rs`),
/// avoiding the `v8::Function::Call` trampoline and skipping `WeakRef` checks on
/// direct live wrappers (own `_nid`, non-proxy).
#[inline]
pub(crate) fn cache_live_in_map<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    cache: Local<'_, v8::Map>,
    nid: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let e = cache.get(scope, nid)?;
    if e.is_undefined() {
        return None;
    }
    let Ok(eo) = Local::<v8::Object>::try_from(e) else {
        return Some(e);
    };
    if !eo.is_proxy() {
        let k_nid = istr(scope, b"_nid");
        if eo.has_own_property(scope, k_nid.into()) == Some(true) {
            return Some(e);
        }
        let is_wr_k = istr(scope, b"diting:iswr");
        let is_wr_priv = v8::Private::for_api(scope, Some(is_wr_k));
        let is_wr = eo.has_private(scope, is_wr_priv).unwrap_or(false)
            || super::value_families::is_instance_of_global(scope, global, e, "WeakRef");
        if is_wr {
            let dk = istr(scope, b"deref");
            if let Some(dfn) = eo
                .get(scope, dk.into())
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                if let Some(w) = dfn.call(scope, eo.into(), &[]) {
                    if !w.is_undefined() {
                        return Some(w);
                    }
                }
            }
            let _ = cache.delete(scope, nid);
            return None;
        }
        return Some(e);
    }
    if super::value_families::is_instance_of_global(scope, global, e, "WeakRef") {
        let dk = istr(scope, b"deref");
        if let Some(dfn) = eo
            .get(scope, dk.into())
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            if let Some(w) = dfn.call(scope, eo.into(), &[]) {
                if !w.is_undefined() {
                    return Some(w);
                }
            }
        }
        let _ = cache.delete(scope, nid);
        return None;
    }
    Some(e)
}

#[inline]
fn cache_live_fast<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    state: Option<Local<'_, v8::Object>>,
    nid: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let cache = cache_map_from_state(scope, global, state)?;
    cache_live_in_map(scope, global, cache, nid)
}

#[inline]
fn call_wrap_birth<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    nid: Local<'_, v8::Value>,
    n: Local<'s, v8::Value>,
) -> Local<'s, v8::Value> {
    if let Some(f) =
        get_key(scope, global, b"_wrapBirth").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        if let Some(res) = f.call(scope, global.into(), &[nid, n]) {
            return res;
        }
    }
    n
}

#[inline]
fn html_elem_fallback_ctor<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Local<'s, v8::Value> {
    get_key(scope, global, b"__diting_domNative")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|dn| get_key(scope, dn, b"HTMLElement"))
        .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
        .or_else(|| get_key(scope, global, b"Element"))
        .unwrap_or_else(|| v8::undefined(scope).into())
}

#[inline]
fn resolve_html_ctor_for_tag<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    state: Local<'_, v8::Object>,
    ln: &str,
    lnv: Local<'_, v8::Value>,
    allow_unknown_upper: bool,
) -> Local<'s, v8::Value> {
    if ln != "form" {
        if let Some(html_map) =
            get_key(scope, state, b"htmlTags").and_then(|v| Local::<v8::Map>::try_from(v).ok())
        {
            if let Some(c) = html_map
                .get(scope, lnv)
                .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
            {
                return c;
            }
        }
    } else if let Some(hf) = get_key(scope, global, b"__diting_domNative")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|dn| get_key(scope, dn, b"HTMLFormElement"))
        .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
    {
        return hf;
    }
    if allow_unknown_upper && ln.bytes().any(|b| b.is_ascii_uppercase()) {
        if let Some(unk) = get_key(scope, global, b"HTMLUnknownElement")
            .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
        {
            return unk;
        }
    }
    html_elem_fallback_ctor(scope, global)
}

fn element_class_for_meta<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    state: Local<'_, v8::Object>,
    meta: &DomWrapMeta,
) -> Local<'s, v8::Value> {
    if meta.is_html_ns {
        if !meta.raw_tag.is_empty() {
            let ln = meta
                .raw_tag
                .split_once(':')
                .map(|(_, r)| r)
                .unwrap_or(&meta.raw_tag);
            let lnv = istr_or_v8(scope, ln);
            return resolve_html_ctor_for_tag(scope, global, state, ln, lnv.into(), false);
        }
        return html_elem_fallback_ctor(scope, global);
    }
    if meta.is_svg_ns {
        if !meta.raw_tag.is_empty() {
            let ln = meta
                .raw_tag
                .split_once(':')
                .map(|(_, r)| r)
                .unwrap_or(&meta.raw_tag);
            let lnv = istr_or_v8(scope, ln);
            if let Some(svg_map) =
                get_key(scope, state, b"svgTags").and_then(|v| Local::<v8::Map>::try_from(v).ok())
            {
                if let Some(c) = svg_map
                    .get(scope, lnv.into())
                    .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
                {
                    return c;
                }
            }
        }
        return get_key(scope, global, b"__diting_domNative")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|dn| get_key(scope, dn, b"SVGElement"))
            .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
            .or_else(|| get_key(scope, global, b"Element"))
            .unwrap_or_else(|| v8::undefined(scope).into());
    }
    if meta.is_mathml_ns {
        if let Some(mfn) = get_key(scope, global, b"__diting_mathElementClass")
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            if let Some(res) = mfn.call(scope, global.into(), &[]) {
                return res;
            }
        }
    }
    get_key(scope, global, b"Element").unwrap_or_else(|| v8::undefined(scope).into())
}

fn element_class_for_impl<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    state: Local<'_, v8::Object>,
    nid: Local<'s, v8::Value>,
) -> Local<'s, v8::Value> {
    if let Some(nid_i32) = nid.int32_value(scope).filter(|&n| n >= 0) {
        if let Some(meta) = with_dom_host(scope, |h| h.wrap_meta(nid_i32)) {
            return element_class_for_meta(scope, global, state, &meta);
        }
    }
    let ops = get_key(scope, global, b"_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let tag_val = ops.and_then(|o| call_method(scope, o, "op_raw_tag_name", &[nid]));
    let ns_s = ops
        .and_then(|o| call_method(scope, o, "op_namespace_uri", &[nid]))
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let raw_tag = tag_val
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let meta = DomWrapMeta {
        node_type: 1,
        is_html_ns: ns_s == "http://www.w3.org/1999/xhtml",
        is_svg_ns: ns_s == "http://www.w3.org/2000/svg",
        is_mathml_ns: ns_s == "http://www.w3.org/1998/Math/MathML",
        raw_tag,
    };
    element_class_for_meta(scope, global, state, &meta)
}

fn is_invalid_nid(scope: &mut v8::PinScope<'_, '_>, v: Local<'_, v8::Value>) -> bool {
    if v.is_null_or_undefined() {
        return true;
    }
    match v.number_value(scope) {
        Some(n) => n.is_nan() || n < 0.0,
        None => true,
    }
}

fn attach_mathml_a_rellist(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) {
    super::svg_values_d1q::svg_dacc(
        scope,
        el,
        "relList",
        super::htmlelem_svg_canvas_d2::cb_svg_a_rellist_get,
        None,
        None,
    );
}

fn maybe_attach_mathml_a_rellist(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    nid: Local<'_, v8::Value>,
) {
    let Some(ops) =
        get_key(scope, global, b"_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let ns_s = call_method(scope, ops, "op_namespace_uri", &[nid])
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if ns_s != "http://www.w3.org/1998/Math/MathML" {
        return;
    }
    let tag_s = call_method(scope, ops, "op_raw_tag_name", &[nid])
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let ln = tag_s.split_once(':').map(|(_, r)| r).unwrap_or(&tag_s);
    if ln == "a" {
        attach_mathml_a_rellist(scope, el);
    }
}

fn maybe_proxy_form<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    ctor: Local<'s, v8::Value>,
    el: Local<'s, v8::Object>,
) -> Local<'s, v8::Value> {
    let is_form = get_key(scope, global, b"__diting_domNative")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|dn| get_key(scope, dn, b"HTMLFormElement"))
        .map(|hf| hf.strict_equals(ctor))
        .unwrap_or(false);
    if is_form {
        if let Some(handler) = get_key(scope, global, b"_formNamedProxy")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if let Some(p) = super::dispatch::new_platform_proxy(scope, el, handler) {
                return p.into();
            }
        }
    }
    let is_select = get_key(scope, global, b"HTMLSelectElement")
        .map(|hs| hs.strict_equals(ctor))
        .unwrap_or(false);
    if is_select {
        if let Some(handler) = get_key(scope, global, b"_selectIndexedProxy")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if let Some(p) = super::dispatch::new_platform_proxy(scope, el, handler) {
                return p.into();
            }
        }
    }
    el.into()
}

fn wrap_elem_from_meta<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    state: Local<'_, v8::Object>,
    nid: Local<'s, v8::Value>,
    meta: &DomWrapMeta,
) -> Option<Local<'s, v8::Value>> {
    let mint =
        get_key(scope, global, b"__diting_ctorMint").unwrap_or_else(|| v8::undefined(scope).into());
    let ctor_v = element_class_for_meta(scope, global, state, meta);
    let ctor = Local::<v8::Function>::try_from(ctor_v).ok()?;
    let el = ctor.new_instance(scope, &[mint, nid])?;
    let ln = meta
        .raw_tag
        .split_once(':')
        .map(|(_, r)| r)
        .unwrap_or(&meta.raw_tag);
    if meta.is_mathml_ns && ln == "a" {
        attach_mathml_a_rellist(scope, el);
    }
    if meta.is_html_ns && (ln == "form" || ln == "select") {
        Some(maybe_proxy_form(scope, global, ctor_v, el))
    } else {
        Some(el.into())
    }
}

fn wrap_impl<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    state: Local<'_, v8::Object>,
    nid: Local<'s, v8::Value>,
) -> Local<'s, v8::Value> {
    if is_invalid_nid(scope, nid) {
        return v8::null(scope).into();
    }
    if let Some(hit) = cache_live_fast(scope, global, Some(state), nid) {
        return hit;
    }
    let nid_i32_opt = nid.int32_value(scope).filter(|&n| n >= 0);
    let meta_opt = nid_i32_opt.and_then(|id| with_dom_host(scope, |h| h.wrap_meta(id)));
    let ops = if meta_opt.is_none() {
        get_key(scope, global, b"_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    } else {
        None
    };
    let t = match &meta_opt {
        Some(m) => m.node_type,
        None => ops
            .and_then(|o| call_method(scope, o, "op_node_type", &[nid]))
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(0),
    };
    let node_val: Option<Local<'s, v8::Value>> = match t {
        1 => {
            if let Some(meta) = &meta_opt {
                wrap_elem_from_meta(scope, global, state, nid, meta)
            } else {
                let mint = get_key(scope, global, b"__diting_ctorMint")
                    .unwrap_or_else(|| v8::undefined(scope).into());
                let ctor_v = element_class_for_impl(scope, global, state, nid);
                if let Ok(ctor) = Local::<v8::Function>::try_from(ctor_v) {
                    ctor.new_instance(scope, &[mint, nid]).map(|el| {
                        maybe_attach_mathml_a_rellist(scope, global, el, nid);
                        maybe_proxy_form(scope, global, ctor_v, el)
                    })
                } else {
                    None
                }
            }
        }
        3 => {
            let mint = get_key(scope, global, b"__diting_ctorMint")
                .unwrap_or_else(|| v8::undefined(scope).into());
            let is_cdata = get_key(scope, global, b"__diting_cdataNids")
                .and_then(|v| Local::<v8::Set>::try_from(v).ok())
                .and_then(|s| s.has(scope, nid))
                .unwrap_or(false);
            if is_cdata {
                intrinsic_dom_ctor(scope, global, 1, "CDATASection")
                    .and_then(|c| c.new_instance(scope, &[mint, nid]))
                    .map(Into::into)
            } else {
                intrinsic_dom_ctor(scope, global, 4, "Text")
                    .and_then(|c| c.new_instance(scope, &[mint, nid]))
                    .map(Into::into)
            }
        }
        8 => {
            let mint = get_key(scope, global, b"__diting_ctorMint")
                .unwrap_or_else(|| v8::undefined(scope).into());
            intrinsic_dom_ctor(scope, global, 0, "Comment")
                .and_then(|c| c.new_instance(scope, &[mint, nid]))
                .map(Into::into)
        }
        9 => {
            let mint = get_key(scope, global, b"__diting_ctorMint")
                .unwrap_or_else(|| v8::undefined(scope).into());
            intrinsic_dom_ctor(scope, global, 5, "HTMLDocument")
                .and_then(|c| c.new_instance(scope, &[mint, nid]))
                .map(Into::into)
        }
        7 => {
            let mint = get_key(scope, global, b"__diting_ctorMint")
                .unwrap_or_else(|| v8::undefined(scope).into());
            let nm: Local<v8::Value> = if let Some(id) = nid_i32_opt {
                if let Some(s) = with_dom_host(scope, |h| h.node_name(id)) {
                    v8_str(scope, &s).into()
                } else {
                    let ops_f = ops.or_else(|| {
                        get_key(scope, global, b"_OPS")
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    });
                    ops_f
                        .and_then(|o| call_method(scope, o, "op_node_name", &[nid]))
                        .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
                        .unwrap_or_else(|| v8_str(scope, "").into())
                }
            } else {
                ops.and_then(|o| call_method(scope, o, "op_node_name", &[nid]))
                    .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
                    .unwrap_or_else(|| v8_str(scope, "").into())
            };
            intrinsic_dom_ctor(scope, global, 2, "ProcessingInstruction")
                .and_then(|c| c.new_instance(scope, &[mint, nid, nm]))
                .map(Into::into)
        }
        11 => {
            let host_s = nid_i32_opt
                .and_then(|id| {
                    let id_s = id.to_string();
                    with_dom_host(scope, |h| h.dom_raw("shadow_host_of", &id_s, ""))
                })
                .unwrap_or_else(|| {
                    let ops_f = ops.or_else(|| {
                        get_key(scope, global, b"_OPS")
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    });
                    ops_f
                        .and_then(|o| {
                            let cmd = v8_str(scope, "shadow_host_of");
                            let ns = nid.to_string(scope).unwrap_or_else(|| v8_str(scope, "-1"));
                            let emp = v8_str(scope, "");
                            call_method(scope, o, "op_dom", &[cmd.into(), ns.into(), emp.into()])
                        })
                        .and_then(|v| v.to_string(scope))
                        .map(|s| s.to_rust_string_lossy(scope))
                        .unwrap_or_else(|| "-1".to_string())
                });
            if let Some(host_nid) = host_s.parse::<i32>().ok().filter(|&n| n >= 0) {
                let host_v = v8::Integer::new(scope, host_nid);
                let host_obj = wrap_impl(scope, global, state, host_v.into());
                let host_nid_s = host_nid.to_string();
                let info_s = with_dom_host(scope, |h| h.dom_raw("shadow_root_of", &host_nid_s, ""))
                    .unwrap_or_else(|| {
                        let ops_f = ops.or_else(|| {
                            get_key(scope, global, b"_OPS")
                                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        });
                        ops_f
                            .and_then(|o| {
                                let cmd = v8_str(scope, "shadow_root_of");
                                let hs = v8_str(scope, &host_nid_s);
                                let emp = v8_str(scope, "");
                                call_method(
                                    scope,
                                    o,
                                    "op_dom",
                                    &[cmd.into(), hs.into(), emp.into()],
                                )
                            })
                            .and_then(|v| v.to_string(scope))
                            .map(|s| s.to_rust_string_lossy(scope))
                            .unwrap_or_default()
                    });
                let mut fields = info_s.split('|');
                let _ = fields.next();
                let mode_str = fields.next().unwrap_or("open");
                let del_f = fields.next() == Some("1");
                let clon = fields.next() == Some("1");
                let ser = fields.next() == Some("1");
                let slot_a = fields.next().unwrap_or("named");
                let sr_ctor = get_prop(
                    scope,
                    global,
                    super::domcore_elem_query_d2::SR_CTOR_SLOT_KEY,
                )
                .and_then(|sv| super::finalize_window::read_patch_slot(scope, sv))
                .or_else(|| get_key(scope, global, b"ShadowRoot"))
                .and_then(|v| Local::<v8::Function>::try_from(v).ok());
                sr_ctor.and_then(|ctor| {
                    let opts = v8::Object::new(scope);
                    let mv = v8_str(scope, mode_str);
                    let sv = v8_str(scope, slot_a);
                    let df = v8::Boolean::new(scope, del_f);
                    let cl = v8::Boolean::new(scope, clon);
                    let sr = v8::Boolean::new(scope, ser);
                    set_prop(scope, opts, "mode", mv.into());
                    set_prop(scope, opts, "slotAssignment", sv.into());
                    set_prop(scope, opts, "delegatesFocus", df.into());
                    set_prop(scope, opts, "clonable", cl.into());
                    set_prop(scope, opts, "serializable", sr.into());
                    let sr_obj = ctor.new_instance(scope, &[nid, host_obj, opts.into()])?;
                    if let Ok(ho) = Local::<v8::Object>::try_from(host_obj) {
                        super::htmlelem_core_d2::def_own_hidden(
                            scope,
                            ho,
                            "_shadowRoot",
                            sr_obj.into(),
                        );
                    }
                    Some(sr_obj.into())
                })
            } else {
                let mint = get_key(scope, global, b"__diting_ctorMint")
                    .unwrap_or_else(|| v8::undefined(scope).into());
                intrinsic_dom_ctor(scope, global, 3, "DocumentFragment")
                    .and_then(|c| c.new_instance(scope, &[mint, nid]))
                    .map(Into::into)
            }
        }
        10 => {
            let ops_f = ops.or_else(|| {
                get_key(scope, global, b"_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            });
            let info_s = ops_f
                .and_then(|o| call_method(scope, o, "op_doctype_info", &[nid]))
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let mut parts = info_s.splitn(3, '\x1f');
            let nm = v8_str(scope, parts.next().unwrap_or(""));
            let pub_s = v8_str(scope, parts.next().unwrap_or(""));
            let sys_s = v8_str(scope, parts.next().unwrap_or(""));
            get_key(scope, global, b"__diting_dtCtorSlot")
                .and_then(|sv| super::finalize_window::read_patch_slot(scope, sv))
                .or_else(|| get_key(scope, global, b"DocumentType"))
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                .and_then(|c| c.new_instance(scope, &[nid, nm.into(), pub_s.into(), sys_s.into()]))
                .map(Into::into)
        }
        _ => {
            let mint = get_key(scope, global, b"__diting_ctorMint")
                .unwrap_or_else(|| v8::undefined(scope).into());
            intrinsic_dom_ctor(scope, global, 6, "Node")
                .and_then(|c| c.new_instance(scope, &[mint, nid]))
                .map(Into::into)
        }
    };
    let n = match node_val {
        Some(v) => v,
        None => return v8::undefined(scope).into(),
    };
    call_wrap_birth(scope, global, nid, n)
}

fn wrap_new_html_elem_with_state<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    state: Local<'_, v8::Object>,
    nid: Local<'s, v8::Value>,
    lower_tag: &str,
    lower_v: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let ctor_v = resolve_html_ctor_for_tag(scope, global, state, lower_tag, lower_v, true);
    let ctor = Local::<v8::Function>::try_from(ctor_v).ok()?;
    let mint =
        get_key(scope, global, b"__diting_ctorMint").unwrap_or_else(|| v8::undefined(scope).into());
    let el = ctor.new_instance(scope, &[mint, nid])?;
    let n = if lower_tag == "form" || lower_tag == "select" {
        maybe_proxy_form(scope, global, ctor_v, el)
    } else {
        el.into()
    };
    Some(call_wrap_birth(scope, global, nid, n))
}

/// Direct Rust entry point to wrap an existing node ID without crossing V8's
/// `_wrap` / `_wrapEl` function callback trampoline.
#[inline]
pub(crate) fn wrap_nid_fast<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    nid_i32: i32,
) -> Local<'s, v8::Value> {
    if nid_i32 < 0 {
        return v8::null(scope).into();
    }
    let nid_v: Local<v8::Value> = v8::Integer::new(scope, nid_i32).into();
    let ws_pk = wrap_state_priv_key(scope);
    if let Some(state) = global
        .get_private(scope, ws_pk)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        return wrap_impl(scope, global, state, nid_v);
    }
    call_global(scope, global, "_wrap", &[nid_v]).unwrap_or_else(|| v8::null(scope).into())
}

/// Direct Rust entry point for brand-new HTML elements (`document.createElement`
/// / `createElementNS(HTML_NS, ...)`), skipping `_cacheLive`, `_OPS`, and V8's
/// `_wrapEl` callback hop.
#[inline]
pub(crate) fn wrap_new_html_elem_direct<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    nid_i32: i32,
    lower_tag: &str,
    lower_v: Local<'s, v8::String>,
) -> Local<'s, v8::Value> {
    if nid_i32 < 0 {
        return v8::null(scope).into();
    }
    let nid_v: Local<v8::Value> = v8::Integer::new(scope, nid_i32).into();
    let ws_pk = wrap_state_priv_key(scope);
    if let Some(state) = global
        .get_private(scope, ws_pk)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        return wrap_new_html_elem_with_state(
            scope,
            global,
            state,
            nid_v,
            lower_tag,
            lower_v.into(),
        )
        .unwrap_or_else(|| v8::null(scope).into());
    }
    call_global(scope, global, "_wrapEl", &[nid_v, lower_v.into()])
        .unwrap_or_else(|| v8::null(scope).into())
}

pub(super) fn intrinsic_dom_ctor<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    leaf_idx: u32,
    fallback_name: &str,
) -> Option<Local<'s, v8::Function>> {
    get_key(scope, global, b"__diting_domLeafCtors")
        .and_then(|sv| super::finalize_window::read_patch_slot(scope, sv))
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        .and_then(|a| a.get_index(scope, leaf_idx))
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        .or_else(|| {
            get_prop(scope, global, fallback_name)
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        })
}

unsafe extern "C" fn cb_element_class_for(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(state) = read_slot_obj(scope, global, slot) else {
        return;
    };
    let res = element_class_for_impl(scope, global, state, args.get(0));
    ReturnValue::from_function_callback_info(info).set(res);
}

unsafe extern "C" fn cb_wrap(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(state) = read_slot_obj(scope, global, slot) else {
        return;
    };
    let res = wrap_impl(scope, global, state, args.get(0));
    ReturnValue::from_function_callback_info(info).set(res);
}

unsafe extern "C" fn cb_wrap_el(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(state) = read_slot_obj(scope, global, slot) else {
        return;
    };
    let nid = args.get(0);
    if is_invalid_nid(scope, nid) {
        ReturnValue::from_function_callback_info(info).set(v8::null(scope).into());
        return;
    }
    // Fast path for brand-new HTML elements (`document.createElement`): the
    // caller passes the already-lowercased HTML tag name as arg 1, skipping
    // `_cacheLive` (guaranteed miss) and `op_tag_name` (redundant bridge hop).
    if args.length() >= 2 && args.get(1).is_string() {
        let lower_v = args.get(1);
        let lower_s = lower_v.to_rust_string_lossy(scope);
        if let Some(res) =
            wrap_new_html_elem_with_state(scope, global, state, nid, &lower_s, lower_v)
        {
            ReturnValue::from_function_callback_info(info).set(res);
        }
        return;
    }
    if let Some(hit) = cache_live_fast(scope, global, Some(state), nid) {
        ReturnValue::from_function_callback_info(info).set(hit);
        return;
    }
    if let Some(nid_i32) = nid.int32_value(scope).filter(|&n| n >= 0) {
        if let Some(meta) = with_dom_host(scope, |h| h.wrap_meta(nid_i32)) {
            if let Some(n) = wrap_elem_from_meta(scope, global, state, nid, &meta) {
                let res = call_wrap_birth(scope, global, nid, n);
                ReturnValue::from_function_callback_info(info).set(res);
            }
            return;
        }
    }
    let ctor_v = element_class_for_impl(scope, global, state, nid);
    let Ok(ctor) = Local::<v8::Function>::try_from(ctor_v) else {
        return;
    };
    let mint =
        get_key(scope, global, b"__diting_ctorMint").unwrap_or_else(|| v8::undefined(scope).into());
    let Some(el) = ctor.new_instance(scope, &[mint, nid]) else {
        return;
    };
    maybe_attach_mathml_a_rellist(scope, global, el, nid);
    let n = maybe_proxy_form(scope, global, ctor_v, el);
    let res = call_wrap_birth(scope, global, nid, n);
    ReturnValue::from_function_callback_info(info).set(res);
}

unsafe extern "C" fn cb_doc_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(state) = read_slot_obj(scope, global, slot) else {
        ReturnValue::from_function_callback_info(info).set(v8::null(scope).into());
        return;
    };
    if let Some(doc) = get_key(scope, state, b"doc") {
        if !doc.is_null_or_undefined() && doc.boolean_value(scope) {
            ReturnValue::from_function_callback_info(info).set(doc);
            return;
        }
    }
    let doc_res: Option<Local<v8::Value>> = {
        v8::tc_scope!(let tc, scope);
        let cmd = v8_str(tc, "document_node_id");
        let raw = call_global(tc, global, "_dom", &[cmd.into()]);
        if tc.has_caught() {
            tc.reset();
            None
        } else {
            let nid = raw.and_then(|v| v.number_value(tc)).unwrap_or(f64::NAN);
            if nid.is_nan() || nid < 0.0 {
                None
            } else {
                let nid_v = v8::Number::new(tc, nid);
                let doc_v = wrap_impl(tc, global, state, nid_v.into());
                if tc.has_caught() {
                    tc.reset();
                    None
                } else {
                    set_prop(tc, state, "doc", doc_v);
                    let cd_pk = cached_doc_priv_key(tc);
                    let _ = global.set_private(tc, cd_pk, doc_v);
                    if let Ok(doc_obj) = Local::<v8::Object>::try_from(doc_v) {
                        // [LegacyUnforgeable] own location accessor
                        let loc_k = v8_str(tc, "location");
                        let has_own = doc_obj.has_own_property(tc, loc_k.into()).unwrap_or(false);
                        if !has_own {
                            let ld = get_prop(tc, global, "__diting_docLocDesc")
                                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                                .or_else(|| {
                                    let obj_ctor = get_prop(tc, global, "Object")
                                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
                                    let doc_proto = get_prop(tc, global, "Document")
                                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                                        .and_then(|d| get_prop(tc, d, "prototype"))?;
                                    call_method(
                                        tc,
                                        obj_ctor,
                                        "getOwnPropertyDescriptor",
                                        &[doc_proto, loc_k.into()],
                                    )
                                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                                });
                            if let Some(desc_obj) = ld {
                                if let Some(obj_ctor) = get_prop(tc, global, "Object")
                                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                                {
                                    let def = v8::Object::new(tc);
                                    if let Some(g) = get_prop(tc, desc_obj, "get") {
                                        set_prop(tc, def, "get", g);
                                    }
                                    if let Some(s) = get_prop(tc, desc_obj, "set") {
                                        set_prop(tc, def, "set", s);
                                    }
                                    let tr = v8::Boolean::new(tc, true);
                                    let fl = v8::Boolean::new(tc, false);
                                    set_prop(tc, def, "enumerable", tr.into());
                                    set_prop(tc, def, "configurable", fl.into());
                                    let _ = call_method(
                                        tc,
                                        obj_ctor,
                                        "defineProperty",
                                        &[doc_obj.into(), loc_k.into(), def.into()],
                                    );
                                }
                            }
                            if tc.has_caught() {
                                tc.reset();
                            }
                        }
                    }
                    let _ = call_global(tc, global, "_namedBoot", &[]);
                    if tc.has_caught() {
                        tc.reset();
                    }
                    Some(doc_v)
                }
            }
        }
    };
    let out = doc_res.unwrap_or_else(|| v8::null(scope).into());
    ReturnValue::from_function_callback_info(info).set(out);
}

unsafe extern "C" fn cb_doc_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    if let Some(state) = read_slot_obj(scope, global, slot) {
        let v = args.get(0);
        set_prop(scope, state, "doc", v);
        let cd_pk = cached_doc_priv_key(scope);
        let _ = global.set_private(scope, cd_pk, v);
    }
}

pub fn install_domwrap(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let cache = v8::Map::new(scope);
    let html_tags = v8::Map::new(scope);
    let svg_tags = v8::Map::new(scope);

    let state = v8::Object::new(scope);
    set_prop(scope, state, "htmlTags", html_tags.into());
    set_prop(scope, state, "svgTags", svg_tags.into());
    set_prop(scope, state, "cache", cache.into());
    let null_v = v8::null(scope);
    set_prop(scope, state, "doc", null_v.into());
    let ws_pk = wrap_state_priv_key(scope);
    let _ = global.set_private(scope, ws_pk, state.into());
    let slot = alloc_patch_slot(scope, global, state.into());
    let slot_v: Local<v8::Value> = v8::Integer::new(scope, slot).into();

    // _cacheRef (writable: false, enumerable: false, configurable: true)
    let cr_k = v8_str(scope, "_cacheRef");
    let mut cr_desc = v8::PropertyDescriptor::new_from_value_writable(cache.into(), false);
    cr_desc.set_enumerable(false);
    cr_desc.set_configurable(true);
    let _ = global.define_property(scope, cr_k.into(), &cr_desc);

    // __diting_htmlTagMap & __diting_svgTagMap (writable: true, enumerable: false, configurable: true)
    for (name, val) in [
        ("__diting_htmlTagMap", Local::<v8::Value>::from(html_tags)),
        ("__diting_svgTagMap", Local::<v8::Value>::from(svg_tags)),
    ] {
        let k = v8_str(scope, name);
        let mut d = v8::PropertyDescriptor::new_from_value_writable(val, true);
        d.set_enumerable(false);
        d.set_configurable(true);
        let _ = global.define_property(scope, k.into(), &d);
    }

    let f_class = mk_fn(scope, cb_element_class_for, "_elementClassFor", 1, slot_v);
    let f_wrap = mk_fn(scope, cb_wrap, "_wrap", 1, slot_v);
    let f_wrap_el = mk_fn(scope, cb_wrap_el, "_wrapEl", 1, slot_v);

    set_prop(scope, global, "_wrap", f_wrap.into());
    install_hidden_val(scope, global, "_cache", cache.into());
    install_hidden_val(scope, global, "_elementClassFor", f_class.into());
    install_hidden_val(scope, global, "_tagInterfaces", html_tags.into());
    install_hidden_val(scope, global, "_wrap", f_wrap.into());
    install_hidden_val(scope, global, "_wrapEl", f_wrap_el.into());

    // Lazy `document` accessor on globalThis (enumerable: true, configurable: true)
    let doc_get = mk_fn(scope, cb_doc_get, "get document", 0, slot_v);
    let doc_set = mk_fn(scope, cb_doc_set, "set document", 1, slot_v);
    let doc_k = v8_str(scope, "document");
    let mut doc_desc = v8::PropertyDescriptor::new_from_get_set(doc_get.into(), doc_set.into());
    doc_desc.set_enumerable(true);
    doc_desc.set_configurable(true);
    let _ = global.define_property(scope, doc_k.into(), &doc_desc);
}

// ============================================================================
// 2. input_selection.js
// ============================================================================

fn days_in_month(y: i32, m: i32) -> i32 {
    let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if leap {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

fn iso_weeks_in_year(y: i32) -> i32 {
    let p =
        |yy: i32| (yy + yy.div_euclid(4) - yy.div_euclid(100) + yy.div_euclid(400)).rem_euclid(7);
    if p(y) == 4 || p(y - 1) == 3 {
        53
    } else {
        52
    }
}

fn norm_time(h: &str, m: &str, s: Option<&str>, frac: Option<&str>) -> String {
    if let Some(sec) = s {
        let sn: u32 = sec.parse().unwrap_or(0);
        if sn > 0 || frac.is_some() {
            return format!("{h}:{m}:{sec}{}", frac.unwrap_or(""));
        }
    }
    format!("{h}:{m}")
}

fn parse_digits(s: &str, len: usize) -> Option<i32> {
    if s.len() != len || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse::<i32>().ok()
}

fn parse_time_part(s: &str) -> Option<String> {
    if !s.is_ascii() {
        return None;
    }
    let b = s.as_bytes();
    if b.len() < 5 || b[2] != b':' {
        return None;
    }
    let hh = &s[0..2];
    let mm = &s[3..5];
    let h = parse_digits(hh, 2)?;
    let m = parse_digits(mm, 2)?;
    if h > 23 || m > 59 {
        return None;
    }
    if b.len() == 5 {
        return Some(norm_time(hh, mm, None, None));
    }
    if b.len() < 8 || b[5] != b':' {
        return None;
    }
    let ss = &s[6..8];
    let sec = parse_digits(ss, 2)?;
    if sec > 59 {
        return None;
    }
    if b.len() == 8 {
        return Some(norm_time(hh, mm, Some(ss), None));
    }
    if b[8] != b'.' || b.len() == 9 || b.len() > 12 || !b[9..].iter().all(|c| c.is_ascii_digit()) {
        return None;
    }
    Some(norm_time(hh, mm, Some(ss), Some(&s[8..])))
}

fn parse_year_digits(s: &str) -> Option<i32> {
    if !(4..=6).contains(&s.len()) || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let y = s.parse::<i32>().ok()?;
    (1..=275_760).contains(&y).then_some(y)
}

fn sanitize_date_str(ty: &str, raw: &str) -> String {
    if matches!(ty, "date" | "month" | "week" | "time" | "datetime-local") && !raw.is_ascii() {
        return String::new();
    }
    match ty {
        "date" => {
            let mut it = raw.split('-');
            let (Some(ys), Some(ms), Some(ds), None) = (it.next(), it.next(), it.next(), it.next())
            else {
                return String::new();
            };
            let (Some(y), Some(mo), Some(d)) = (
                parse_year_digits(ys),
                parse_digits(ms, 2),
                parse_digits(ds, 2),
            ) else {
                return String::new();
            };
            if (1..=12).contains(&mo) && d >= 1 && d <= days_in_month(y, mo) {
                raw.to_string()
            } else {
                String::new()
            }
        }
        "month" => {
            let mut it = raw.split('-');
            let (Some(ys), Some(ms), None) = (it.next(), it.next(), it.next()) else {
                return String::new();
            };
            let (Some(_), Some(mo)) = (parse_year_digits(ys), parse_digits(ms, 2)) else {
                return String::new();
            };
            if (1..=12).contains(&mo) {
                raw.to_string()
            } else {
                String::new()
            }
        }
        "week" => {
            let Some((ys, ws)) = raw.split_once("-W") else {
                return String::new();
            };
            let (Some(y), Some(w)) = (parse_year_digits(ys), parse_digits(ws, 2)) else {
                return String::new();
            };
            if w >= 1 && w <= iso_weeks_in_year(y) {
                raw.to_string()
            } else {
                String::new()
            }
        }
        "time" => parse_time_part(raw).unwrap_or_default(),
        "datetime-local" => {
            let Some((date_part, time_part)) = raw.split_once('T').or_else(|| raw.split_once(' '))
            else {
                return String::new();
            };
            if sanitize_date_str("date", date_part).is_empty() {
                return String::new();
            }
            match parse_time_part(time_part) {
                Some(t) => format!("{date_part}T{t}"),
                None => String::new(),
            }
        }
        _ => raw.to_string(),
    }
}

unsafe extern "C" fn cb_ns_mirror_selection(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(state) = read_slot_obj(scope, global, slot) else {
        return;
    };
    let Ok(el) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    v8::tc_scope!(let tc, scope);
    let Some(nid) = get_prop(tc, el, "_nid").filter(|v| !v.is_undefined()) else {
        return;
    };
    let s = get_prop(tc, state, "start")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|wm| wm_get(tc, wm, el.into()))
        .filter(|v| !v.is_null_or_undefined())
        .map(|v| v.to_rust_string_lossy(tc))
        .unwrap_or_else(|| "0".to_string());
    let e = get_prop(tc, state, "end")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|wm| wm_get(tc, wm, el.into()))
        .filter(|v| !v.is_null_or_undefined())
        .map(|v| v.to_rust_string_lossy(tc))
        .unwrap_or_else(|| "0".to_string());
    let cmd = v8_str(tc, "set_selection");
    let val = v8_str(tc, &format!("{s},{e}"));
    let _ = call_global(tc, global, "_domRaw", &[cmd.into(), nid, val.into()]);
    if tc.has_caught() {
        tc.reset();
    }
}

unsafe extern "C" fn cb_ns_is_text_entry(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(el) = Local::<v8::Object>::try_from(args.get(0)) else {
        ReturnValue::from_function_callback_info(info).set(v8::Boolean::new(scope, false).into());
        return;
    };
    let ln = get_prop(scope, el, "localName")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let res = if ln == "textarea" {
        true
    } else if ln != "input" {
        false
    } else {
        let tk = v8_str(scope, "type");
        let raw_ty = call_method(scope, el, "getAttribute", &[tk.into()])
            .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
            .map(|v| v.to_rust_string_lossy(scope).to_ascii_lowercase())
            .unwrap_or_else(|| "text".to_string());
        let known = matches!(
            raw_ty.as_str(),
            "hidden"
                | "text"
                | "search"
                | "tel"
                | "url"
                | "email"
                | "password"
                | "date"
                | "month"
                | "week"
                | "time"
                | "datetime-local"
                | "number"
                | "range"
                | "color"
                | "checkbox"
                | "radio"
                | "file"
                | "submit"
                | "image"
                | "reset"
                | "button"
        );
        let eff_ty = if known { raw_ty.as_str() } else { "text" };
        matches!(eff_ty, "text" | "search" | "url" | "tel" | "password")
    };
    ReturnValue::from_function_callback_info(info).set(v8::Boolean::new(scope, res).into());
}

unsafe extern "C" fn cb_ns_sanitize_date_value(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let ty = args.get(0).to_rust_string_lossy(scope);
    let raw = args.get(1).to_rust_string_lossy(scope);
    let out = sanitize_date_str(&ty, &raw);
    let v = v8_str(scope, &out);
    ReturnValue::from_function_callback_info(info).set(v.into());
}

unsafe extern "C" fn cb_date_draft_base(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let el = args.get(0);
    let fallback = args.get(1);
    let out = read_slot_obj(scope, global, slot)
        .and_then(|wm| {
            let has = call_method(scope, wm, "has", &[el])
                .map(|v| v.boolean_value(scope))
                .unwrap_or(false);
            if has {
                wm_get(scope, wm, el)
            } else {
                None
            }
        })
        .unwrap_or(fallback);
    ReturnValue::from_function_callback_info(info).set(out);
}

pub fn install_input_selection(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(wm_start) = new_wm(scope, global) else {
        return;
    };
    let Some(wm_end) = new_wm(scope, global) else {
        return;
    };
    let Some(wm_dir) = new_wm(scope, global) else {
        return;
    };
    let Some(wm_draft) = new_wm(scope, global) else {
        return;
    };

    let state = v8::Object::new(scope);
    set_prop(scope, state, "start", wm_start.into());
    set_prop(scope, state, "end", wm_end.into());
    let state_slot = alloc_patch_slot(scope, global, state.into());
    let state_v: Local<v8::Value> = v8::Integer::new(scope, state_slot).into();
    let draft_slot = alloc_patch_slot(scope, global, wm_draft.into());
    let draft_v: Local<v8::Value> = v8::Integer::new(scope, draft_slot).into();
    let undef: Local<v8::Value> = v8::undefined(scope).into();

    let types_arr = v8::Array::new(scope, 5);
    for (i, t) in ["date", "month", "week", "time", "datetime-local"]
        .iter()
        .enumerate()
    {
        let s = v8_str(scope, t);
        types_arr.set_index(scope, i as u32, s.into());
    }

    let f_mirror = mk_fn(
        scope,
        cb_ns_mirror_selection,
        "_ns_mirrorSelection",
        1,
        state_v,
    );
    let f_is_text = mk_fn(scope, cb_ns_is_text_entry, "_ns_isTextEntry", 1, undef);
    let f_sanitize = mk_fn(
        scope,
        cb_ns_sanitize_date_value,
        "_ns_sanitizeDateValue",
        2,
        undef,
    );
    let f_draft_base = mk_fn(
        scope,
        cb_date_draft_base,
        "__diting_dateDraftBase",
        2,
        draft_v,
    );

    set_prop(scope, global, "__diting_dateDraftBase", f_draft_base.into());
    install_hidden_val(scope, global, "_NS_DATE_VALUE_TYPES", types_arr.into());
    install_hidden_val(scope, global, "_ns_dateDraft", wm_draft.into());
    install_hidden_val(scope, global, "_ns_isTextEntry", f_is_text.into());
    install_hidden_val(scope, global, "_ns_mirrorSelection", f_mirror.into());
    install_hidden_val(scope, global, "_ns_sanitizeDateValue", f_sanitize.into());
    install_hidden_val(scope, global, "_ns_selectionDir", wm_dir.into());
    install_hidden_val(scope, global, "_ns_selectionEnd", wm_end.into());
    install_hidden_val(scope, global, "_ns_selectionStart", wm_start.into());
}
