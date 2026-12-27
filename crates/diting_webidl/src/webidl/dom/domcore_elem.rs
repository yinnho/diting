//! Native `Element` constructor, core attributes, HTML/text
//! serialization (`innerHTML`/`outerHTML`/`innerText`), children/sibling walkers,
//! `classList`/`style`, and attribute operations (`*Attribute*`, `toggleAttribute`).

use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{priv_call, priv_get, set_prop_str, webidl_cb};
use v8::Local;

use super::domcore_elem_attr::{
    cb_el_get_attr, cb_el_get_attr_names, cb_el_has_attr, cb_el_has_attrs, cb_el_rm_attr,
    cb_el_rm_attr_ns, cb_el_set_attr, cb_el_set_attr_ns, cb_el_toggle_attr, install_element_attrs,
};
pub(crate) use super::domcore_elem_attr::{
    get_element_attr_native, has_element_attr_native, remove_element_attr_native,
    set_element_attr_native,
};
use super::domcore_elem_ext::install_element_ext;
use super::domcore_elem_query::install_element_queries_and_aria;
use super::domcore_node::{
    cache_element_proto, cb_dom_nid_ctor, elem_tag_name_v8_fast, istr, nid_i32, nid_val,
    v8_text_str, wrap_elem_fast_i32,
};
use crate::webidl::crypto::crypto_keys::set_bool;
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::{
    SyncCFunction, SyncCFunctionInfo, alloc_patch_slot, make_native_fn, make_native_fn_fast,
};
use crate::webidl::html::htmlelem_core::{build_elem_sub_ctor, def_own_hidden};
use crate::webidl::svg::svg_values::svg_dacc;

crate::webidl::core::v8_util::ext_refs!(=>
    cb_el_tag_name_get, cb_el_local_name_get, cb_el_id_get, cb_el_id_set, cb_el_class_name_get,
    cb_el_class_name_set, cb_el_ns_uri_get, cb_el_inner_html_get, cb_el_inner_html_set,
    cb_el_outer_html_get, cb_el_inner_text_get, cb_el_inner_text_set, cb_el_children_get,
    cb_el_child_elem_count_get, cb_el_first_last_elem_get, cb_el_sib_elem_get,
    cb_el_class_list_get, cb_el_style_get, cb_el_style_set, cb_el_get_attr, cb_el_set_attr,
    cb_el_set_attr_ns, cb_el_rm_attr, cb_el_rm_attr_ns, cb_el_get_attr_names, cb_el_has_attr,
    cb_el_has_attrs, cb_el_toggle_attr,
);

webidl_cb!(fn cb_el_tag_name_get(scope, args, mut rv) {
    let this = args.this();
    if let Some(b) = crate::dom_wrapper::dom_node_brand_fast(this) {
        let tid = crate::dom_wrapper::dom_brand_tag_id(b);
        if tid != 0
            && let Some(s) = crate::dom_wrapper::cached_html_tag_str_if_main(scope, tid) {
                rv.set(s.into());
                return;
            }
        if let Some(tag) = elem_tag_name_v8_fast(scope, this, Some(b)) {
            rv.set(tag.into());
            return;
        }
    } else if let Some(tag) = elem_tag_name_v8_fast(scope, this, None) {
        rv.set(tag.into());
        return;
    }
    rv.set(v8::String::empty(scope).into());
});

webidl_cb!(fn cb_el_local_name_get(scope, args, mut rv) {
    let this = args.this();
    if let Some(brand) = crate::dom_wrapper::dom_node_brand(scope, this) {
        let tag_id = crate::dom_wrapper::dom_brand_tag_id(brand);
        if tag_id != 0
            && let Some(ln) = crate::dom_wrapper::cached_html_tag_str(scope, tag_id, false) {
                rv.set(ln.into());
                return;
            }
    }
    let lk_s = istr(scope, b"diting::elLname");
    let ln_pk = v8::Private::for_api(scope, Some(lk_s));
    if let Some(cached) = this
        .get_private(scope, ln_pk)
        .filter(|v| v.is_string())
        .or_else(|| {
            let k = istr(scope, b"_lname");
            this.get(scope, k.into()).filter(|v| v.is_string())
        })
    {
        rv.set(cached);
        return;
    }
    let raw = nid_i32(scope, this)
        .and_then(|nid| crate::dom_direct::with_dom_tree_ref(scope, |h| h.raw_tag_name(nid)))
        .unwrap_or_default();
    let ln = match raw.split_once(':') {
        Some((_, right)) => right,
        None => raw.as_str(),
    };
    let lnv = if ln.is_empty() {
        v8::String::empty(scope)
    } else {
        v8_str(scope, ln)
    };
    if !ln.is_empty() {
        let _ = this.set_private(scope, ln_pk, lnv.into());
    }
    rv.set(lnv.into());
});

webidl_cb!(fn cb_el_id_get(scope, args, mut rv) {
    let this = args.this();
    if let Some(nid) = nid_i32(scope, this)
        && let Some(attr) =
            crate::dom_direct::with_dom_tree_ref(scope, |h| h.get_attribute(nid, "id"))
        {
            rv.set(match attr {
                Some(s) => v8_text_str(scope, &s).into(),
                None => v8::String::empty(scope).into(),
            });
            return;
        }
    let ak = istr(scope, b"id");
    let v = call_method(scope, this, "getAttribute", &[ak.into()])
        .filter(|x| x.boolean_value(scope))
        .unwrap_or_else(|| v8::String::empty(scope).into());
    rv.set(v);
});

webidl_cb!(fn cb_el_id_set(scope, args) {
    let ak = istr(scope, b"id");
    let global = scope.get_current_context().global(scope);
    super::domcore_elem_attr::set_element_attr_native(
        scope,
        global,
        args.this(),
        ak.into(),
        args.get(0),
    );
});

webidl_cb!(fn cb_el_class_name_get(scope, args, mut rv) {
    let this = args.this();
    if let Some(nid) = nid_i32(scope, this)
        && let Some(attr) =
            crate::dom_direct::with_dom_tree_ref(scope, |h| h.get_attribute(nid, "class"))
        {
            rv.set(match attr {
                Some(s) => v8_text_str(scope, &s).into(),
                None => v8::String::empty(scope).into(),
            });
            return;
        }
    let ak = istr(scope, b"class");
    let v = call_method(scope, this, "getAttribute", &[ak.into()])
        .filter(|x| x.boolean_value(scope))
        .unwrap_or_else(|| v8::String::empty(scope).into());
    rv.set(v);
});

#[inline(never)]
fn fast_el_class_name_set_slow(
    recv: Local<v8::Object>,
    val_arg: Local<v8::Value>,
    opts: &v8::fast_api::FastApiCallbackOptions,
) {
    // SAFETY: `opts` originates from an active V8 Fast API callback on this thread.
    v8::callback_scope!(unsafe scope, opts);
    el_class_name_set_impl(scope, recv, val_arg);
}

// SAFETY: V8 TurboFan invokes Fast API callbacks with valid `Local` handles and
// a non-null `FastApiCallbackOptions` pointer for the duration of the call.
unsafe extern "C" fn fast_el_class_name_set(
    recv: Local<v8::Object>,
    val: Local<v8::Value>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    diting_runtime::op_reg::guard_v8_boundary((), || {
        // SAFETY: `options` is guaranteed non-null and valid for this Fast API call.
        let opts = unsafe { &*options };
        if let Some((nid, brand)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(recv)
            && (brand & crate::dom_wrapper::DOM_BRAND_ELEMENT) != 0
            && nid >= 0
            && let Ok(s) = Local::<v8::String>::try_from(val)
        {
            // SAFETY: `opts` belongs to the currently entered isolate on this thread.
            let isolate = unsafe { opts.isolate_unchecked() };
            let mut buf = [0u8; 256];
            if let Some(val_str) = crate::dom_wrapper::v8_str_ascii_fast(isolate, s, &mut buf) {
                let addr = diting_runtime::isolate_identity(isolate);
                if !crate::dom_wrapper::needs_attr_realm_slow_path_by_addr(addr, nid)
                    && let Some(w) =
                        crate::dom_core::with_dom_core_tree_host_by_addr(addr, |c, dom, h| {
                            c.set_attribute(dom, h, nid, "class", val_str, "")
                        })
                {
                    if !w.has_reactions() && !w.conn && !w.sh {
                        return;
                    }
                    // SAFETY: `opts` originates from this active Fast API callback.
                    v8::callback_scope!(unsafe scope, opts);
                    super::domcore_elem_attr::finish_class_name_write(scope, recv, &w);
                    return;
                }
            }
        }
        fast_el_class_name_set_slow(recv, val, opts);
    });
}

static FAST_EL_CLASS_NAME_SET_INFO: SyncCFunctionInfo =
    SyncCFunctionInfo(v8::fast_api::CFunctionInfo::new(
        v8::fast_api::Type::Void.as_info(),
        &[
            v8::fast_api::Type::V8Value.as_info(),
            v8::fast_api::Type::V8Value.as_info(),
            v8::fast_api::Type::CallbackOptions.as_info(),
        ],
        v8::fast_api::Int64Representation::Number,
    ));

pub(crate) static FAST_EL_CLASS_NAME_SET: SyncCFunction = SyncCFunction::new(
    fast_el_class_name_set as *const std::ffi::c_void,
    &FAST_EL_CLASS_NAME_SET_INFO,
);

/// 1-slot per-thread cache for `doc_has_csp_fast` keyed by `(tree_id, struct_epoch)`,
/// eliminating V8 `_OPS.op_csp_doc_report_only_check` round-trips on connected
/// `className` / `classList` mutations when no `<meta>` CSP has been added.
pub(crate) fn doc_has_csp_cached(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
) -> bool {
    if crate::webidl::core::v8_util::prop_obj(scope, doc, "_iframeEl").is_some() {
        return true;
    }
    let key_opt =
        crate::dom_direct::with_dom_tree_ref(scope, |h| (h.0.tree_id(), h.0.structure_epoch()));
    thread_local! {
        static CSP_FLAG_CACHE: std::cell::Cell<(u64, u64, u8)> =
            const { std::cell::Cell::new((0, 0, 0)) };
    }
    if let Some((tid, se)) = key_opt {
        let (ctid, cse, val) = CSP_FLAG_CACHE.with(std::cell::Cell::get);
        if ctid == tid && cse == se && val != 0 {
            return val == 2;
        }
    }
    let has = get_prop(scope, global, "_OPS")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .is_some_and(|ops| crate::webidl::security::csp_report::doc_has_csp_fast(scope, ops));
    if let Some((tid, se)) = key_opt {
        CSP_FLAG_CACHE.with(|c| c.set((tid, se, if has { 2 } else { 1 })));
    }
    has
}

#[inline]
pub(crate) fn el_class_name_set_impl(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    val_arg: Local<'_, v8::Value>,
) {
    if let Some(nid) = crate::dom_wrapper::dom_node_nid_and_brand_fast(this)
        .map(|(n, _)| n)
        .or_else(|| nid_i32(scope, this))
        .filter(|&n| n >= 0)
    {
        let val_s = match Local::<v8::String>::try_from(val_arg) {
            Ok(s) => s,
            Err(_) => {
                let Some(s) = val_arg.to_string(scope) else {
                    return;
                };
                s
            }
        };
        let mut ascii_buf = [0u8; 256];
        let mut buf = [std::mem::MaybeUninit::<u8>::uninit(); 256];
        let val_cow =
            if let Some(a) = crate::dom_wrapper::v8_str_ascii_fast(scope, val_s, &mut ascii_buf) {
                std::borrow::Cow::Borrowed(a)
            } else {
                val_s.to_rust_cow_lossy(scope, &mut buf)
            };
        let check_realm = crate::dom_wrapper::has_creation_realms(scope);
        let existed = check_realm
            && crate::dom_direct::with_dom_tree_ref(scope, |h| h.has_attribute(nid, "class"))
                .unwrap_or(false);
        if let Some(w) = crate::dom_core::with_dom_core_tree_host(scope, |c, dom, h| {
            c.set_attribute(dom, h, nid, "class", &val_cow, "")
        }) {
            if check_realm && !existed {
                let rid = crate::webidl::iframe::iframe_proto::node_doc_realm_id(scope, this);
                crate::dom_wrapper::record_attr_creation_realm(scope, nid, "", "class", rid);
            }
            if w.has_reactions() || w.conn || w.sh {
                super::domcore_elem_attr::finish_class_name_write(scope, this, &w);
            }
            return;
        }
        let ak = istr(scope, b"class");
        let global = scope.get_current_context().global(scope);
        super::domcore_elem_attr::set_element_attr_native(
            scope,
            global,
            this,
            ak.into(),
            val_s.into(),
        );
        return;
    }
    let ak = istr(scope, b"class");
    let global = scope.get_current_context().global(scope);
    super::domcore_elem_attr::set_element_attr_native(scope, global, this, ak.into(), val_arg);
}

webidl_cb!(fn cb_el_class_name_set(scope, args) {
    el_class_name_set_impl(scope, args.this(), args.get(0));
});

webidl_cb!(fn cb_el_ns_uri_get(scope, args, mut rv) {
    let this = args.this();
    let ns_k = istr(scope, b"_ns");
    if let Some(ns_own) = this.get(scope, ns_k.into()).filter(|v| !v.is_undefined()) {
        if ns_own.is_string()
            && Local::<v8::String>::try_from(ns_own).is_ok_and(|s| s.length() == 0)
        {
            rv.set_null();
        } else {
            rv.set(ns_own);
        }
        return;
    }
    if let Some(nid) = nid_i32(scope, this)
        && let Some(ns_opt) = crate::dom_direct::with_dom_tree_ref(scope, |h| h.namespace_uri(nid)) {
            match ns_opt {
                Some(s) if s.is_empty() => rv.set_null(),
                Some(s) => rv.set(v8_str(scope, &s).into()),
                None => rv.set(istr(scope, b"http://www.w3.org/1999/xhtml").into()),
            }
            return;
        }
    rv.set(istr(scope, b"http://www.w3.org/1999/xhtml").into());
});

pub(crate) fn get_element_inner_html_native<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    _global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Value>> {
    let Some(nid_i) = nid_i32(scope, this) else {
        crate::webidl::core::convert::illegal_invocation(scope);
        return None;
    };
    let xml_err = crate::dom_core::with_dom_core_and_tree(scope, |_, dom| {
        if dom.is_xml_document() && nid_i >= 0 {
            dom.validate_xml_well_formed(diting_dom::NodeId::new(nid_i as u32), true)
                .err()
        } else {
            None
        }
    })
    .flatten();
    if let Some(msg) = xml_err {
        super::domcore_node::throw_dom_in_node_realm(scope, this, msg, "InvalidStateError");
        return None;
    }
    let s = crate::dom_direct::with_dom_tree_ref(scope, |h| h.inner_html(nid_i))?;
    Some(v8_str(scope, &s).into())
}

pub(crate) fn get_node_html_with_options_native<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    opts_val: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let Some(nid_i) = nid_i32(scope, this) else {
        crate::webidl::core::convert::illegal_invocation(scope);
        return None;
    };
    let mut serializable = false;
    let mut explicit_nids: Vec<i32> = Vec::new();
    if !opts_val.is_null_or_undefined() {
        let Ok(opts_obj) = Local::<v8::Object>::try_from(opts_val) else {
            crate::webidl::core::convert::throw_type_error(
                scope,
                "Failed to execute 'getHTML': parameter 1 is not of type 'GetHTMLOptions'.",
            );
            return None;
        };
        serializable = get_prop(scope, opts_obj, "serializableShadowRoots")
            .is_some_and(|v| v.boolean_value(scope));
        if let Some(sr_list_v) =
            get_prop(scope, opts_obj, "shadowRoots").filter(|v| !v.is_null_or_undefined())
        {
            let Ok(sr_arr) = Local::<v8::Array>::try_from(sr_list_v) else {
                crate::webidl::core::convert::throw_type_error(
                    scope,
                    "Failed to execute 'getHTML': 'shadowRoots' must be a sequence of ShadowRoot objects.",
                );
                return None;
            };
            let sr_ctor = get_prop(scope, global, "ShadowRoot")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok());
            for i in 0..sr_arr.length() {
                let Some(item) = sr_arr.get_index(scope, i) else {
                    continue;
                };
                let is_sr = sr_ctor
                    .is_some_and(|c| super::event_hooks::is_instance_of_ctor(scope, item, c))
                    || Local::<v8::Object>::try_from(item)
                        .ok()
                        .and_then(|o| get_prop(scope, o, "_host"))
                        .is_some_and(|v| !v.is_null_or_undefined());
                if !is_sr {
                    crate::webidl::core::convert::throw_type_error(
                        scope,
                        "Failed to execute 'getHTML': 'shadowRoots' member is not a ShadowRoot.",
                    );
                    return None;
                }
                if let Some(rn) = Local::<v8::Object>::try_from(item)
                    .ok()
                    .and_then(|o| crate::dom_wrapper::dom_node_nid(scope, o))
                    .filter(|&n| n >= 0)
                {
                    explicit_nids.push(rn);
                }
            }
        }
    }
    let s = crate::dom_direct::with_dom_tree_ref(scope, |h| {
        h.get_html(nid_i, serializable, &explicit_nids)
    })?;
    Some(v8_str(scope, &s).into())
}

webidl_cb!(fn cb_el_inner_html_get(scope, global, args, mut rv) {
    rv_opt(&mut rv, get_element_inner_html_native(scope, global, args.this()));
});

pub(crate) fn set_element_inner_html_native(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    html_s: Local<'_, v8::String>,
) {
    set_element_html_native_with_cmd(scope, global, this, html_s, "set_inner_html");
}

pub(crate) fn set_element_inner_html_allow_dsd(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    html_s: Local<'_, v8::String>,
) {
    set_element_html_native_with_cmd(scope, global, this, html_s, "set_html_unsafe");
}

fn nids_to_v8_array<'s>(scope: &mut v8::PinScope<'s, '_>, ids: &[i32]) -> Local<'s, v8::Array> {
    let arr = v8::Array::new(scope, ids.len() as i32);
    for (i, &id) in ids.iter().enumerate() {
        let nv: Local<v8::Value> = v8::Integer::new(scope, id).into();
        arr.set_index(scope, i as u32, nv);
    }
    arr
}

const HTML_HAS_IMG: u16 = 1 << 0;
const HTML_HAS_IFRAME: u16 = 1 << 1;
const HTML_HAS_LINK: u16 = 1 << 2;
const HTML_HAS_STYLE: u16 = 1 << 3;
const HTML_HAS_SCRIPT: u16 = 1 << 4;
const HTML_HAS_DETAILS: u16 = 1 << 5;
const HTML_HAS_INPUT: u16 = 1 << 6;
const HTML_HAS_SELECT_OPT: u16 = 1 << 7;
const HTML_HAS_TEMPLATE: u16 = 1 << 8;
const HTML_HAS_ANY_TAG: u16 = 1 << 9;
const HTML_HAS_CUSTOM_ELEM: u16 = 1 << 10;

/// True iff `haystack` contains ASCII-case-insensitive `needle` (all lowercase ASCII).
#[inline]
fn bytes_contains_ascii_ci(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || haystack.len() < needle.len() {
        return false;
    }
    haystack
        .windows(needle.len())
        .any(|w| w.eq_ignore_ascii_case(needle))
}

/// Conservative check for a customized built-in `is="..."` attribute in HTML bytes.
#[inline]
fn bytes_may_have_is_attr(bytes: &[u8]) -> bool {
    let len = bytes.len();
    let mut i = 1usize;
    while i + 2 < len {
        if (bytes[i] | 0x20) == b'i'
            && (bytes[i + 1] | 0x20) == b's'
            && matches!(bytes[i - 1], b' ' | b'\t' | b'\n' | b'\r' | b'\x0C' | b'/')
        {
            let mut j = i + 2;
            while j < len && matches!(bytes[j], b' ' | b'\t' | b'\n' | b'\r' | b'\x0C') {
                j += 1;
            }
            if j < len && bytes[j] == b'=' {
                return true;
            }
        }
        i += 1;
    }
    false
}

/// Single-borrow pure-Rust scan for descendant `<iframe>` / `<frame>` elements
/// under `root_nid` (excluding `root_nid` itself), replacing a full JS
/// `_scanSubtree` call before `innerHTML` whenever iframes exist in the page.
fn collect_descendant_iframe_nids(scope: &v8::PinScope<'_, '_>, root_nid: i32) -> Vec<i32> {
    crate::dom_direct::with_dom_tree_ref(scope, |h| {
        let rv = h.0.read_view();
        let root = diting_dom::NodeId::new(root_nid as u32);
        let Some(root_node) = rv.get(root) else {
            return Vec::new();
        };
        let Some(first) = root_node.first_child else {
            return Vec::new();
        };
        let cap = rv.node_slot_count();
        let mut stack = Vec::with_capacity(16);
        let mut cur = Some(first);
        let mut k = 0usize;
        while let Some(cid) = cur {
            k += 1;
            if k > cap {
                break;
            }
            stack.push(cid);
            cur = rv.get(cid).and_then(|n| n.next_sibling);
        }
        let mut out = Vec::new();
        let mut steps = 0usize;
        while let Some(id) = stack.pop() {
            steps += 1;
            if steps > cap {
                break;
            }
            let Some(node) = rv.get(id) else {
                continue;
            };
            if let Some(el) = node.as_element() {
                let loc = el.local.as_str();
                if loc.eq_ignore_ascii_case("iframe") || loc.eq_ignore_ascii_case("frame") {
                    out.push(id.raw() as i32);
                }
            }
            let mut c = node.first_child;
            let mut cs = 0usize;
            while let Some(cid) = c {
                cs += 1;
                if cs > cap {
                    break;
                }
                stack.push(cid);
                c = rv.get(cid).and_then(|n| n.next_sibling);
            }
        }
        out
    })
    .unwrap_or_default()
}

/// Single-pass zero-allocation ASCII-CI tag scanner over raw `innerHTML` bytes
/// so plain markup (`<div>`, `<span>`, `<a>`, `<li>`, `<p>`, ...) skips all
/// specialized post-parse JS global hooks and `querySelectorAll` sweeps.
fn scan_inner_html_flags(bytes: &[u8]) -> u16 {
    let mut flags = 0u16;
    let len = bytes.len();
    let mut i = 0usize;
    while i < len {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        i += 1;
        if i >= len {
            break;
        }
        let b = bytes[i];
        if !b.is_ascii_alphabetic() {
            continue;
        }
        flags |= HTML_HAS_ANY_TAG;
        let start = i;
        let mut has_hyphen = false;
        while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'-') {
            if bytes[i] == b'-' {
                has_hyphen = true;
            }
            i += 1;
        }
        if has_hyphen {
            flags |= HTML_HAS_CUSTOM_ELEM;
        }
        let tag = &bytes[start..i];
        match tag.len() {
            3 if tag.eq_ignore_ascii_case(b"img") => flags |= HTML_HAS_IMG,
            4 if tag.eq_ignore_ascii_case(b"link") => flags |= HTML_HAS_LINK,
            5 => {
                if tag.eq_ignore_ascii_case(b"style") {
                    flags |= HTML_HAS_STYLE;
                } else if tag.eq_ignore_ascii_case(b"input") {
                    flags |= HTML_HAS_INPUT;
                } else if tag.eq_ignore_ascii_case(b"frame") {
                    flags |= HTML_HAS_IFRAME;
                }
            }
            6 => {
                if tag.eq_ignore_ascii_case(b"iframe") {
                    flags |= HTML_HAS_IFRAME;
                } else if tag.eq_ignore_ascii_case(b"script") {
                    flags |= HTML_HAS_SCRIPT;
                } else if tag.eq_ignore_ascii_case(b"select") || tag.eq_ignore_ascii_case(b"option")
                {
                    flags |= HTML_HAS_SELECT_OPT;
                }
            }
            7 if tag.eq_ignore_ascii_case(b"details") => flags |= HTML_HAS_DETAILS,
            8 if tag.eq_ignore_ascii_case(b"template") => flags |= HTML_HAS_TEMPLATE,
            15 if tag.eq_ignore_ascii_case(b"selectedcontent") => flags |= HTML_HAS_SELECT_OPT,
            _ => {}
        }
    }
    flags
}

pub(crate) fn set_element_html_native_with_cmd(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    html_s: Local<'_, v8::String>,
    cmd_name: &str,
) {
    let Some(nid_i) = nid_i32(scope, this) else {
        crate::webidl::core::convert::illegal_invocation(scope);
        return;
    };
    let nid: Local<v8::Value> = v8::Integer::new(scope, nid_i).into();
    let allow_dsd = cmd_name == "set_html_unsafe";
    let mut html_buf = [std::mem::MaybeUninit::<u8>::uninit(); 512];
    let html_rust = html_s.to_rust_cow_lossy(scope, &mut html_buf);
    let (is_tpl, this_is_style, this_in_select, in_light_doc, was_empty_non_html) =
        crate::dom_direct::with_dom_tree_ref(scope, |h| {
            let tag = h.raw_tag_name(nid_i);
            let is_tpl = tag.eq_ignore_ascii_case("template") && h.wrap_meta(nid_i).is_html_ns;
            let is_style = tag.eq_ignore_ascii_case("style");
            let in_select = tag.eq_ignore_ascii_case("select")
                || tag.eq_ignore_ascii_case("optgroup")
                || h.ancestor_local_name(nid_i, "select") >= 0;
            // Light-DOM walk up `parent` edges only (matching `_nodeInDocument`).
            let rv = h.0.read_view();
            let cur_id = diting_dom::NodeId::new(nid_i as u32);
            let was_empty = rv.get(cur_id).is_some_and(|n| n.first_child.is_none());
            let mut cur = cur_id;
            let mut light_conn = false;
            for _ in 0..200 {
                let Some(n) = rv.get(cur) else {
                    break;
                };
                if matches!(n.data, diting_dom::NodeData::Document) {
                    light_conn = true;
                    break;
                }
                let Some(p) = n.parent else {
                    break;
                };
                cur = p;
            }
            (
                is_tpl,
                is_style,
                in_select,
                light_conn,
                was_empty && !tag.eq_ignore_ascii_case("html"),
            )
        })
        .unwrap_or((false, false, false, false, false));
    if is_tpl {
        if let Some(cnt) =
            get_prop(scope, this, "content").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            && let Some(cnid_i) = nid_i32(scope, cnt)
            && let Some(hw) = crate::dom_core::with_dom_core_tree_host(scope, |c, dom, h| {
                c.set_inner_html(dom, h, cnid_i, &html_rust, allow_dsd)
            })
        {
            if crate::dom_wrapper::has_creation_realms(scope) {
                let mut rid = crate::webidl::iframe::iframe_proto::node_doc_realm_id(scope, cnt);
                if rid == 0 {
                    rid = crate::webidl::iframe::iframe_proto::node_doc_realm_id(scope, this);
                }
                if rid != 0 {
                    crate::dom_wrapper::stamp_subtree_creation_realm(scope, cnid_i, rid, false);
                }
            }
            if !hw.detached.is_empty() {
                crate::dom_wrapper::wrapper_demote_nids(scope, &hw.detached);
                crate::dom_wrapper::queue_detached_roots_for_gc(scope, &hw.detached_roots);
            }
        }
        return;
    }
    if html_rust.is_empty() && was_empty_non_html && !this_is_style && !this_in_select {
        return;
    }
    let has_mo = get_prop(scope, global, "__moCount").is_some_and(|v| v.boolean_value(scope));
    let old_children = if has_mo {
        let ids = crate::dom_direct::with_dom_tree_ref(scope, |h| h.child_nids(nid_i))
            .unwrap_or_default();
        Some(nids_to_v8_array(scope, &ids))
    } else {
        None
    };
    let had_frames = get_prop(scope, global, "length")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0)
        > 0
        || priv_get(scope, global, b"diting#g:iframeDocCount")
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(0)
            > 0;
    let pre_frame_nids = if had_frames {
        collect_descendant_iframe_nids(scope, nid_i)
    } else {
        Vec::new()
    };

    let flags = scan_inner_html_flags(html_rust.as_bytes());
    let Some(hw) = crate::dom_core::with_dom_core_tree_host(scope, |c, dom, h| {
        c.set_inner_html(dom, h, nid_i, &html_rust, allow_dsd)
    }) else {
        return;
    };
    if crate::dom_wrapper::has_creation_realms(scope) {
        let rid = crate::webidl::iframe::iframe_proto::node_doc_realm_id(scope, this);
        if rid != 0 {
            crate::dom_wrapper::stamp_subtree_creation_realm(scope, nid_i, rid, false);
        }
    }
    if !hw.detached.is_empty() {
        crate::dom_wrapper::wrapper_demote_nids(scope, &hw.detached);
    }
    if !hw.nd.is_empty() {
        let arr = v8::Array::new(scope, hw.nd.len() as i32);
        for (i, n) in hw.nd.iter().enumerate() {
            let s = v8_str(scope, n);
            arr.set_index(scope, i as u32, s.into());
        }
        let _ = call_global(scope, global, "_namedDelta", &[arr.into()]);
    }
    if !hw.sc.is_empty() {
        super::domcore_sub::enqueue_slotchange_i32s(scope, global, &hw.sc);
    }
    if !pre_frame_nids.is_empty() {
        let pruned = nids_to_v8_array(scope, &pre_frame_nids);
        let payload = v8::Object::new(scope);
        set_prop(scope, payload, "e", pruned.into());
        let _ = priv_call(
            scope,
            global,
            b"diting#g:pruneRemovedFrames",
            &[payload.into()],
        );
    }

    let ce_ever = super::domcore_scan::ce_ever_fast(scope, global);
    let has_tags = (flags & HTML_HAS_ANY_TAG) != 0;
    let need_ce = ce_ever
        && has_tags
        && ((flags & HTML_HAS_CUSTOM_ELEM) != 0 || bytes_may_have_is_attr(html_rust.as_bytes()));
    let has_dsd_tpl = allow_dsd && (flags & HTML_HAS_TEMPLATE) != 0;
    let need_scan = this_is_style
        || has_dsd_tpl
        || (flags & (HTML_HAS_IFRAME | HTML_HAS_LINK | HTML_HAS_STYLE | HTML_HAS_SCRIPT)) != 0
        || need_ce;
    let scan_ok = if need_scan {
        call_global(scope, global, "_scanSubtree", &[nid])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .filter(|o| get_prop(scope, *o, "s").is_some_and(|v| v.is_array()))
    } else {
        None
    };
    let need_anim_check = has_tags
        && crate::webidl::anim::anim_transition::has_any_anim_or_transition_source(scope, global);
    let need_doc_hooks = need_scan || need_ce || need_anim_check;
    if (flags & HTML_HAS_IMG) != 0 {
        let has_browsing_ctx = crate::webidl::core::v8_util::owner_doc_get(scope, this.into())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .or_else(|| {
                get_prop(scope, this, "ownerDocument")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            })
            .is_some_and(|od| {
                crate::webidl::core::v8_util::priv_has(scope, od, b"diting#iframeEl")
                    || get_prop(scope, global, "document").is_some_and(|d| od.strict_equals(d))
            });
        if has_browsing_ctx {
            crate::webidl::iframe::iframe_runner::boot_iframe_parser_images_in(scope, global, this);
        }
    }
    if need_doc_hooks {
        let in_doc = if had_frames && !in_light_doc {
            call_global(scope, global, "_nodeInDocument", &[this.into()])
                .is_some_and(|v| v.boolean_value(scope))
        } else {
            in_light_doc
        };
        let sc_arg: Local<v8::Value> = scan_ok
            .map(|s| s.into())
            .unwrap_or_else(|| v8::null(scope).into());
        if !in_doc {
            if let Some(sc) = scan_ok {
                if (flags & HTML_HAS_IFRAME) != 0
                    && get_prop(scope, sc, "f")
                        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                        .is_some_and(|a| a.length() > 0)
                {
                    super::domcore_scan::register_iframes_in_host(
                        scope,
                        global,
                        this.into(),
                        sc.into(),
                    );
                }
                if ((flags & (HTML_HAS_LINK | HTML_HAS_STYLE)) != 0 || this_is_style || has_dsd_tpl)
                    && super::domcore_scan::in_iframe_doc_root(scope, this.into())
                {
                    let bt = v8::Boolean::new(scope, true);
                    if (flags & HTML_HAS_LINK) != 0 || has_dsd_tpl {
                        let l_arg =
                            get_prop(scope, sc, "l").unwrap_or_else(|| v8::undefined(scope).into());
                        let _ = call_global(
                            scope,
                            global,
                            "__prepareInsertedStylesheetLinksIn",
                            &[this.into(), bt.into(), l_arg],
                        );
                    }
                    if (flags & HTML_HAS_STYLE) != 0 || this_is_style || has_dsd_tpl {
                        let y_arg =
                            get_prop(scope, sc, "y").unwrap_or_else(|| v8::undefined(scope).into());
                        let _ = call_global(
                            scope,
                            global,
                            "__prepareInsertedStylesIn",
                            &[this.into(), bt.into(), y_arg],
                        );
                    }
                }
            }
            if need_ce {
                let bf = v8::Boolean::new(scope, false);
                let _ = call_global(
                    scope,
                    global,
                    "__upgradeCustomElementsIn",
                    &[this.into(), bf.into(), sc_arg],
                );
            }
        } else {
            if (flags & HTML_HAS_IFRAME) != 0 || has_dsd_tpl {
                super::domcore_scan::register_iframes_in_host(scope, global, this.into(), sc_arg);
            }
            if need_ce {
                let bf = v8::Boolean::new(scope, false);
                let _ = call_global(
                    scope,
                    global,
                    "__upgradeCustomElementsIn",
                    &[this.into(), bf.into(), sc_arg],
                );
            }
            let bt = v8::Boolean::new(scope, true);
            if (flags & HTML_HAS_LINK) != 0 || has_dsd_tpl {
                let l_arg = scan_ok
                    .and_then(|s| get_prop(scope, s, "l"))
                    .unwrap_or_else(|| v8::undefined(scope).into());
                let _ = call_global(
                    scope,
                    global,
                    "__prepareInsertedStylesheetLinksIn",
                    &[this.into(), bt.into(), l_arg],
                );
            }
            if (flags & HTML_HAS_STYLE) != 0 || this_is_style || has_dsd_tpl {
                let y_arg = scan_ok
                    .and_then(|s| get_prop(scope, s, "y"))
                    .unwrap_or_else(|| v8::undefined(scope).into());
                let _ = call_global(
                    scope,
                    global,
                    "__prepareInsertedStylesIn",
                    &[this.into(), bt.into(), y_arg],
                );
            }
            if need_anim_check {
                let _ = call_global(
                    scope,
                    global,
                    "_scheduleAnimationCheck",
                    &[this.into(), bt.into()],
                );
            }
        }
    }
    if let Some(old_ch) = old_children {
        let new_ids = crate::dom_direct::with_dom_tree_ref(scope, |h| h.child_nids(nid_i))
            .unwrap_or_default();
        let new_children = nids_to_v8_array(scope, &new_ids);
        let cl = v8_str(scope, "childList");
        let _ = call_global(
            scope,
            global,
            "__notifyMutation",
            &[cl.into(), nid, new_children.into(), old_ch.into()],
        );
    }
    if !hw.detached_roots.is_empty() {
        crate::dom_wrapper::queue_detached_roots_for_gc(scope, &hw.detached_roots);
    }
    if (flags & HTML_HAS_DETAILS) != 0 {
        super::dom_shims_events::on_details_inserted_subtree(scope, global, this, true);
    }
    if (flags & HTML_HAS_INPUT) != 0 && bytes_contains_ascii_ci(html_rust.as_bytes(), b"radio") {
        crate::webidl::html::forms_act::enforce_radio_group_on_inner_html(scope, this);
    }
    if this_in_select || (flags & HTML_HAS_SELECT_OPT) != 0 {
        crate::webidl::html::html_selectedcontent::on_inner_html_select_sync(scope, global, this);
    }
}

webidl_cb!(fn cb_el_inner_html_set(scope, args) -> Option<()> {
    let val = args.get(0);
    let html_s = if val.is_null() {
        v8_str(scope, "")
    } else {

        val.to_string(scope)?
    };
    let global = scope.get_current_context().global(scope);
    super::domcore_node::maybe_mark_parser_script_started_before_mutation(
        scope,
        global,
        args.this(),
    );
    set_element_inner_html_native(scope, global, args.this(), html_s);
});

fn owner_doc_is_xml(scope: &mut v8::PinScope<'_, '_>, node: Local<'_, v8::Object>) -> bool {
    let Some(doc) =
        get_prop(scope, node, "ownerDocument").and_then(crate::webidl::core::v8_util::as_obj)
    else {
        return false;
    };
    let ct = get_prop(scope, doc, "_contentType")
        .filter(|v| v.is_string())
        .or_else(|| get_prop(scope, doc, "contentType").filter(|v| v.is_string()))
        .map(|v| v.to_rust_string_lossy(scope));
    match ct.as_deref() {
        Some(s) if !s.is_empty() => !s.eq_ignore_ascii_case("text/html"),
        _ => false,
    }
}

webidl_cb!(fn cb_el_outer_html_get(scope, args, mut rv) {
    let Some(nid_i) = nid_i32(scope, args.this()) else {
        crate::webidl::core::convert::illegal_invocation(scope);
        return;
    };
    let use_xml = owner_doc_is_xml(scope, args.this());
    let s = crate::dom_direct::with_dom_tree_ref(scope, |h| {
        if use_xml {
            h.serialize_xml(nid_i).unwrap_or_default()
        } else {
            h.outer_html(nid_i)
        }
    })
    .unwrap_or_default();
    rv.set(v8_str(scope, &s).into());
});

webidl_cb!(fn cb_el_inner_text_get(scope, args, mut rv) {
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    let ok = {
        v8::tc_scope!(let tc, scope);
        let res = (|| -> Option<Local<v8::Value>> {
            let nid = nid_val(tc, this);
            if !nid.is_null_or_undefined() {
                let ni = nid.int32_value(tc).unwrap_or(0);
                let has_svg = crate::dom_direct::with_dom_tree_ref(tc, |h| {
                    h.query_selector(ni, "svg").ok().is_some_and(|id| id >= 0)
                })
                .unwrap_or(false)
                    || get_prop(tc, this, "namespaceURI")
                        .filter(|v| v.is_string())
                        .is_some_and(|v| v.to_rust_string_lossy(tc) == "http://www.w3.org/2000/svg");
                if !has_svg
                    && let Some(txt) =
                        crate::layout_host::with_layout_host_ref(tc, |h| h.inner_text(ni)).flatten()
                {
                    return Some(v8_text_str(tc, &txt).into());
                }
            }
            if call_global(tc, global, "_innerTextDisplay", &[this.into()])
                .and_then(|v| v.to_string(tc))
                .is_some_and(|s| s.to_rust_string_lossy(tc) == "none")
            {
                return get_prop(tc, this, "textContent");
            }
            if !call_global(tc, global, "_nodeInDocument", &[this.into()])
                .is_some_and(|v| v.boolean_value(tc))
            {
                return get_prop(tc, this, "textContent");
            }
            let cs = call_global(tc, global, "_itCascade", &[this.into()])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok());
            let style_o =
                get_prop(tc, this, "style").and_then(|v| Local::<v8::Object>::try_from(v).ok());
            let tt0 = cs
                .and_then(|c| get_prop(tc, c, "text-transform"))
                .filter(|v| v.is_string())
                .or_else(|| {
                    style_o
                        .and_then(|s| get_prop(tc, s, "textTransform"))
                        .filter(|v| v.boolean_value(tc))
                });
            let ws_s = cs
                .and_then(|c| get_prop(tc, c, "white-space"))
                .filter(|v| v.is_string() && v.boolean_value(tc))
                .or_else(|| {
                    style_o
                        .and_then(|s| get_prop(tc, s, "whiteSpace"))
                        .filter(|v| v.boolean_value(tc))
                })
                .and_then(|v| v.to_string(tc))
                .map(|s| s.to_rust_string_lossy(tc))
                .unwrap_or_default();
            let st = v8::Object::new(tc);
            set_bool(tc, st, "hidden", false);
            let ln_v = get_prop(tc, this, "localName").unwrap_or_else(|| v8_str(tc, "").into());
            let in_pre_tags = get_prop(tc, global, "_IT_PRE_TAGS")
                .and_then(|v| Local::<v8::Set>::try_from(v).ok())
                .and_then(|set| set.has(tc, ln_v))
                .unwrap_or(false);
            let is_pre_nl = if !ws_s.is_empty() {
                matches!(
                    ws_s.as_str(),
                    "pre" | "pre-wrap" | "pre-line" | "break-spaces"
                )
            } else {
                in_pre_tags
            };
            let is_pre_sp = if !ws_s.is_empty() {
                matches!(ws_s.as_str(), "pre" | "pre-wrap" | "break-spaces")
            } else {
                in_pre_tags
            };
            set_bool(tc, st, "pre", is_pre_sp);
            set_bool(tc, st, "preNl", is_pre_nl);
            if let Some(tt) = tt0 {
                set_prop(tc, st, "tt", tt);
            }
            let out = v8::Array::new(tc, 0);
            if let Some(kids) =
                get_prop(tc, this, "childNodes").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let klen = get_prop(tc, kids, "length")
                    .and_then(|v| v.uint32_value(tc))
                    .unwrap_or(0);
                for i in 0..klen {
                    if let Some(kv) = kids.get_index(tc, i) {
                        let _ = call_global(
                            tc,
                            global,
                            "_innerTextCollect",
                            &[kv, out.into(), st.into()],
                        );
                    }
                }
            }
            let olen = out.length();
            if olen == 0 {
                return Some(v8_str(tc, "").into());
            }
            let mut pieces: std::collections::VecDeque<(String, bool, bool, bool)> =
                std::collections::VecDeque::with_capacity(olen as usize);
            for i in 0..olen {
                if let Some(po) = out
                    .get_index(tc, i)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let p_pre = get_prop(tc, po, "pre").is_some_and(|v| v.boolean_value(tc));
                    let p_nl = get_prop(tc, po, "preNl").is_some_and(|v| v.boolean_value(tc));
                    let p_sep = get_prop(tc, po, "sep").is_some_and(|v| v.boolean_value(tc));
                    if let Some(ps) = get_prop(tc, po, "s").and_then(|v| v.to_string(tc)) {
                        pieces.push_back((ps.to_rust_string_lossy(tc), p_pre, p_nl, p_sep));
                    }
                }
            }
            while let Some(first) = pieces.front_mut() {
                if first.3 {
                    pieces.pop_front();
                    continue;
                }
                if !first.1 && !first.2 {
                    let t = first.0.trim_start_matches([' ', '\t']).to_string();
                    if t.is_empty() {
                        pieces.pop_front();
                        continue;
                    }
                    first.0 = t;
                }
                break;
            }
            while let Some(last) = pieces.back_mut() {
                if last.3 {
                    pieces.pop_back();
                    continue;
                }
                if !last.1 && !last.2 {
                    let t = last.0.trim_end_matches([' ', '\t']).to_string();
                    if t.is_empty() {
                        pieces.pop_back();
                        continue;
                    }
                    last.0 = t;
                }
                break;
            }
            let mut acc = String::new();
            for (s, _, _, _) in pieces {
                acc.push_str(&s);
            }
            Some(v8_str(tc, &acc).into())
        })();
        if tc.has_caught() {
            tc.reset();
            None
        } else {
            res
        }
    };
    rv_opt(&mut rv, ok.or_else(|| get_prop(scope, this, "textContent")));
});

webidl_cb!(fn cb_el_inner_text_set(scope, args) -> Option<()> {
    let this = args.this();
    let val = args.get(0);
    let raw_s = if val.is_undefined() {
        "undefined".to_string()
    } else if val.is_null() {
        String::new()
    } else {
        let s = val.to_string(scope)?;
        s.to_rust_string_lossy(scope)
    };
    if !raw_s.contains('\n') && !raw_s.contains('\r') {
        set_prop_str(scope, this, "textContent", &raw_s);
        return None;
    }
    let global = scope.get_current_context().global(scope);
    let doc = get_prop(scope, this, "ownerDocument")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .or_else(|| {
            get_prop(scope, global, "document").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        });
    let Some(doc) = doc else {
        set_prop_str(scope, this, "textContent", &raw_s);
        return None;
    };
    let frag = super::inner_text::build_rendered_text_fragment(scope, doc, &raw_s)?;
    set_prop_str(scope, this, "textContent", "");
    let _ = call_method(scope, this, "appendChild", &[frag.into()]);
});

webidl_cb!(fn cb_el_children_get(scope, global, args, mut rv) {
    rv_opt(&mut rv, super::live_collections::get_or_create_live_children(scope, global, args.this()));
});

pub(crate) fn elem_nav_op(
    scope: &mut v8::PinScope<'_, '_>,
    _global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    mode: i32,
) -> Option<i32> {
    let nid_i = nid_i32(scope, el)?;
    crate::dom_direct::with_dom_tree_ref(scope, |h| h.element_nav(nid_i, mode))
}

webidl_cb!(fn cb_el_child_elem_count_get(scope, global, args, mut rv) {
    if let Some(count) = elem_nav_op(scope, global, args.this(), 0) {
        rv.set(v8::Integer::new(scope, count.max(0)).into());
        return;
    }
    if let Some(ch) =
        get_prop(scope, args.this(), "children").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        && let Some(l) = get_prop(scope, ch, "length") {
            rv.set(l);
            return;
        }
    rv.set_int32(0);
});

// data: 0 = firstElementChild, 1 = lastElementChild
webidl_cb!(pub(crate) fn cb_el_first_last_elem_get(scope, args, mut rv) {
    let last = args.data().int32_value(scope).unwrap_or(0) != 0;
    let global = scope.get_current_context().global(scope);
    let mode = if last { 2 } else { 1 };
    if let Some(child_id) = elem_nav_op(scope, global, args.this(), mode) {
        if child_id >= 0 {
            let w = wrap_elem_fast_i32(scope, global, child_id);
            if w.boolean_value(scope) {
                rv.set(w);
                return;
            }
        }
        rv.set_null();
        return;
    }
    let Some(ch) = get_prop(scope, args.this(), "children")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        rv.set_null();
        return;
    };
    let hit = if !last {
        ch.get_index(scope, 0).filter(|v| v.boolean_value(scope))
    } else {
        let len = get_prop(scope, ch, "length")
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0);
        if len > 0 {
            ch.get_index(scope, len - 1)
                .filter(|v| v.boolean_value(scope))
        } else {
            None
        }
    };
    if let Some(h) = hit {
        rv.set(h);
    } else {
        rv.set_null();
    }
});

// data: 0 = nextElementSibling, 1 = previousElementSibling
webidl_cb!(fn cb_el_sib_elem_get(scope, args, mut rv) {
    let prev = args.data().int32_value(scope).unwrap_or(0) != 0;
    let global = scope.get_current_context().global(scope);
    let mode = if prev { 5 } else { 4 };
    if let Some(sib_id) = elem_nav_op(scope, global, args.this(), mode) {
        if sib_id >= 0 {
            let w = wrap_elem_fast_i32(scope, global, sib_id);
            if w.boolean_value(scope) {
                rv.set(w);
                return;
            }
        }
        rv.set_null();
        return;
    }
    let step = if !prev {
        "nextSibling"
    } else {
        "previousSibling"
    };
    let mut cur =
        get_prop(scope, args.this(), step).and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let mut steps = 0usize;
    while let Some(s) = cur {
        if steps >= 262_144 || ((steps & 0x3ff) == 0 && scope.is_execution_terminating()) {
            break;
        }
        steps += 1;
        if get_prop(scope, s, "nodeType").and_then(|v| v.int32_value(scope)) == Some(1) {
            rv.set(s.into());
            return;
        }
        cur = get_prop(scope, s, step)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .filter(|next| !next.strict_equals(s.into()));
    }
    rv.set_null();
});

webidl_cb!(fn cb_el_class_list_get(scope, args, mut rv) {
    let this = args.this();
    if let Some(cl) = get_prop(scope, this, "_classList").filter(|v| v.boolean_value(scope)) {
        rv.set(cl);
        return;
    }
    let global = scope.get_current_context().global(scope);
    if let Some(inst) = super::dom_tokens_life::make_class_list_native(scope, global, this) {
        def_own_hidden(scope, this, "_classList", inst.into());
        rv.set(inst.into());
        return;
    }
    if let Some(dtl) = get_prop(scope, global, "DOMTokenList")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let ck = v8_str(scope, "class");
        if let Some(inst) = dtl.new_instance(scope, &[this.into(), ck.into()]) {
            def_own_hidden(scope, this, "_classList", inst.into());
            rv.set(inst.into());
        }
    }
});

webidl_cb!(fn cb_el_style_get(scope, args, mut rv) {
    let this = args.this();
    if let Some(s) = get_prop(scope, this, "_style").filter(|v| !v.is_undefined()) {
        rv.set(s);
        return;
    }
    let global = scope.get_current_context().global(scope);
    if let Some(decl) = crate::webidl::cssom::css_decl::create_decl_raw(scope, global, Some(this.into()))
        && let Some(prox) = crate::webidl::cssom::css_dom::wrap_style_proxy_direct(scope, global, decl) {
            def_own_hidden(scope, this, "_style", prox.into());
            rv.set(prox.into());
        }
});

webidl_cb!(fn cb_el_style_set(scope, args) -> Option<()> {
    let this = args.this();
    let val = args.get(0);
    let css_s = if val.is_null_or_undefined() {
        v8_str(scope, "")
    } else {

        val.to_string(scope)?
    };
    if let Some(st) =
        get_prop(scope, this, "style").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        set_prop(scope, st, "cssText", css_s.into());
    }
    let sk = v8_str(scope, "style");
    if call_method(scope, this, "getAttribute", &[sk.into()]).is_some_and(|v| v.is_null()) {
        let emp = v8_str(scope, "");
        let _ = call_method(scope, this, "setAttribute", &[sk.into(), emp.into()]);
    }
});

// ---------- Installer -------------------------------------------------------

pub(crate) fn install_element<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    node_ctor: Local<'_, v8::Function>,
) -> Option<(Local<'s, v8::Function>, Local<'s, v8::Object>)> {
    let el_ns = v8_str(scope, "Element");
    let elslot = alloc_patch_slot(scope, global, el_ns.into());
    let (el_ctor, ep) = build_elem_sub_ctor(
        scope,
        global,
        "Element",
        node_ctor,
        cb_dom_nid_ctor,
        Some(elslot),
    )?;

    svg_dacc(scope, ep, "tagName", cb_el_tag_name_get, None, None);
    svg_dacc(scope, ep, "localName", cb_el_local_name_get, None, None);
    svg_dacc(scope, ep, "id", cb_el_id_get, Some(cb_el_id_set), None);
    if let (Some(gfn), Some(sfn)) = (
        make_native_fn(scope, cb_el_class_name_get, "get className", 0, None),
        make_native_fn_fast(
            scope,
            cb_el_class_name_set,
            FAST_EL_CLASS_NAME_SET.as_slice(),
            "set className",
            1,
            None,
        ),
    ) {
        let mut desc = v8::PropertyDescriptor::new_from_get_set(gfn.into(), sfn.into());
        desc.set_enumerable(true);
        desc.set_configurable(true);
        let k: Local<v8::Name> = v8_str(scope, "className").into();
        let _ = ep.define_property(scope, k, &desc);
    }
    svg_dacc(scope, ep, "namespaceURI", cb_el_ns_uri_get, None, None);
    svg_dacc(
        scope,
        ep,
        "innerHTML",
        cb_el_inner_html_get,
        Some(cb_el_inner_html_set),
        None,
    );
    svg_dacc(scope, ep, "outerHTML", cb_el_outer_html_get, None, None);
    svg_dacc(
        scope,
        ep,
        "innerText",
        cb_el_inner_text_get,
        Some(cb_el_inner_text_set),
        None,
    );
    svg_dacc(scope, ep, "children", cb_el_children_get, None, None);
    svg_dacc(
        scope,
        ep,
        "childElementCount",
        cb_el_child_elem_count_get,
        None,
        None,
    );
    let i0 = v8::Integer::new(scope, 0);
    let i1 = v8::Integer::new(scope, 1);
    svg_dacc(
        scope,
        ep,
        "firstElementChild",
        cb_el_first_last_elem_get,
        None,
        Some(i0.into()),
    );
    svg_dacc(
        scope,
        ep,
        "lastElementChild",
        cb_el_first_last_elem_get,
        None,
        Some(i1.into()),
    );
    svg_dacc(
        scope,
        ep,
        "nextElementSibling",
        cb_el_sib_elem_get,
        None,
        Some(i0.into()),
    );
    svg_dacc(
        scope,
        ep,
        "previousElementSibling",
        cb_el_sib_elem_get,
        None,
        Some(i1.into()),
    );
    svg_dacc(scope, ep, "classList", cb_el_class_list_get, None, None);
    svg_dacc(
        scope,
        ep,
        "style",
        cb_el_style_get,
        Some(cb_el_style_set),
        None,
    );

    install_element_attrs(scope, ep);
    install_element_queries_and_aria(scope, global, ep);
    cache_element_proto(scope, global, ep);
    set_prop(scope, global, "Element", el_ctor.into());
    install_element_ext(scope, global, ep);
    Some((el_ctor, ep))
}
