//! Native `Element` constructor, core attributes, HTML/text
//! serialization (`innerHTML`/`outerHTML`/`innerText`), children/sibling walkers,
//! `classList`/`style`, and attribute operations (`*Attribute*`, `toggleAttribute`).

use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{priv_call, priv_get, priv_set, set_prop_str, webidl_cb};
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
    RawCb, alloc_patch_slot, make_native_fn, make_native_fn_fast,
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

/// Zero-heap-alloc attribute reader for `Element.prototype.{id,className}`.
#[inline]
fn el_attr_get_cb(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    attr: &str,
    attr_b: &[u8],
    rv: &mut v8::ReturnValue<'_, v8::Value>,
) {
    if let Some(nid) = crate::dom_wrapper::dom_node_nid_and_brand_fast(this)
        .map(|(n, _)| n)
        .or_else(|| nid_i32(scope, this))
        .filter(|&n| n >= 0)
        && let Some(v) = crate::dom_wrapper::with_fast_realm_mut(scope, |scope, st| {
            let dom_g = st.dom_tree.borrow();
            let id = diting_dom::NodeId::new(nid as u32);
            let out = dom_g
                .as_ref()?
                .with_node(id, |n| match n.get_attribute(attr) {
                    Some("") | None => v8::String::empty(scope).into(),
                    Some(s) if s.is_ascii() => v8::String::new_from_one_byte(
                        scope,
                        s.as_bytes(),
                        v8::NewStringType::Normal,
                    )
                    .map_or_else(|| v8_text_str(scope, s).into(), Into::into),
                    Some(s) => v8_text_str(scope, s).into(),
                });
            Some(out.unwrap_or_else(|| v8::String::empty(scope).into()))
        })
        .flatten()
    {
        rv.set(v);
        return;
    }
    let ak = istr(scope, attr_b);
    rv.set(
        call_method(scope, this, "getAttribute", &[ak.into()])
            .filter(|x| x.boolean_value(scope))
            .unwrap_or_else(|| v8::String::empty(scope).into()),
    );
}

webidl_cb!(fn cb_el_id_get(scope, args, mut rv) {
    el_attr_get_cb(scope, args.this(), "id", b"id", &mut rv);
});

webidl_cb!(pub(crate) fn cb_el_id_set(scope, args) {
    let ak = istr(scope, b"id");
    let g = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
    super::domcore_elem_attr::set_element_attr_native(scope, g, args.this(), ak.into(), args.get(0));
});

webidl_cb!(fn cb_el_class_name_get(scope, args, mut rv) {
    el_attr_get_cb(scope, args.this(), "class", b"class", &mut rv);
});

pub(crate) use super::domcore_elem_fast_api::FAST_EL_CLASS_NAME_SET;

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
        if let Some((existed, w)) = crate::dom_core::with_dom_core_tree_host(scope, |c, dom, h| {
            let ex = check_realm && crate::dom_direct::DirectDom(dom).has_attribute(nid, "class");
            (ex, c.set_attribute(dom, h, nid, "class", &val_cow, ""))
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
        let global = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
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
    let global = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
    super::domcore_elem_attr::set_element_attr_native(scope, global, this, ak.into(), val_arg);
}

webidl_cb!(pub(crate) fn cb_el_class_name_set(scope, args) {
    el_class_name_set_impl(scope, args.this(), args.get(0));
});

webidl_cb!(fn cb_el_ns_uri_get(scope, args, mut rv) {
    let this = args.this();
    if let Some(b) = crate::dom_wrapper::dom_node_brand_fast(this)
        && let Some(ns_v) = super::domcore_elem_attr::cached_ns_uri_str(scope, b)
    {
        rv.set(ns_v);
        return;
    }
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
                let item_obj = Local::<v8::Object>::try_from(item).ok();
                let is_sr = item_obj.is_some_and(|o| {
                    super::domcore_sub::sr_meta_fast(scope, o).is_some()
                        || sr_ctor.is_some_and(|c| {
                            super::event_hooks::is_instance_of_ctor(scope, item, c)
                        })
                        || get_prop(scope, o, "_host").is_some_and(|v| !v.is_null_or_undefined())
                });
                if !is_sr {
                    crate::webidl::core::convert::throw_type_error(
                        scope,
                        "Failed to execute 'getHTML': 'shadowRoots' member is not a ShadowRoot.",
                    );
                    return None;
                }
                if let Some(rn) = item_obj.and_then(|o| nid_i32(scope, o)).filter(|&n| n >= 0) {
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
    if ids.is_empty() {
        return v8::Array::new(scope, 0);
    }
    if ids.len() <= 16 {
        let undef: Local<v8::Value> = v8::undefined(scope).into();
        let mut stack = [undef; 16];
        for (slot, &id) in stack.iter_mut().zip(ids.iter()) {
            *slot = v8::Integer::new(scope, id).into();
        }
        return v8::Array::new_with_elements(scope, &stack[..ids.len()]);
    }
    let mut vals: Vec<Local<v8::Value>> = Vec::with_capacity(ids.len());
    for &id in ids {
        vals.push(v8::Integer::new(scope, id).into());
    }
    v8::Array::new_with_elements(scope, &vals)
}

use crate::dom_wrapper::{
    HTML_HAS_ANY_TAG, HTML_HAS_CUSTOM_ELEM, HTML_HAS_DETAILS, HTML_HAS_IFRAME, HTML_HAS_IMG,
    HTML_HAS_LINK, HTML_HAS_RADIO_INPUT, HTML_HAS_SCRIPT, HTML_HAS_SELECT_OPT, HTML_HAS_STYLE,
    HTML_HAS_STYLE_ATTR, HTML_HAS_TEMPLATE, bytes_may_have_is_attr, scan_inner_html_flags,
};

/// Find registered descendant `<iframe>` / `<frame>` elements under `root_nid`
/// (excluding `root_nid`). When `<= 32` frames are registered in `ir_state[1]`,
/// checks each frame by O(depth) upward `parent` walk instead of scanning every
/// descendant of `root_nid` (eliminating 480k-node walks inside single-iframe pages).
fn collect_descendant_iframe_nids(
    scope: &mut v8::PinScope<'_, '_>,
    top_g: Local<'_, v8::Object>,
    root_nid: i32,
) -> Vec<i32> {
    if let Some(ir_st) = super::domcore_node::sr_slot_arr(scope, top_g)
        .and_then(|a| a.get_index(scope, 5))
        .and_then(crate::webidl::core::v8_util::as_arr)
        && let Some(fregs) = crate::webidl::core::v8_util::idx_set(scope, ir_st, 1)
    {
        if fregs.size() == 0 {
            return Vec::new();
        }
        let regs_arr = fregs.as_array(scope);
        let mut reg_nids: Vec<i32> = Vec::new();
        let mut overflow = false;
        'outer: for ri in 0..regs_arr.length() {
            let Some(reg) = crate::webidl::core::v8_util::idx_arr(scope, regs_arr, ri) else {
                continue;
            };
            for i in 0..reg.length() {
                if reg_nids.len() >= 32 {
                    overflow = true;
                    break 'outer;
                }
                if let Some(f) = crate::webidl::core::v8_util::idx_obj(scope, reg, i)
                    && let Some(fnid) = crate::dom_wrapper::dom_node_nid(scope, f)
                    && fnid >= 0
                {
                    reg_nids.push(fnid);
                }
            }
        }
        if !overflow {
            if reg_nids.is_empty() {
                return Vec::new();
            }
            let target = diting_dom::NodeId::new(root_nid as u32);
            return crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
                let rv = h.0.read_view();
                let mut out = Vec::new();
                for fnid in reg_nids {
                    let mut cur = rv
                        .get(diting_dom::NodeId::new(fnid as u32))
                        .and_then(|n| n.parent);
                    for _ in 0..256 {
                        let Some(p) = cur else { break };
                        if p == target {
                            out.push(fnid);
                            break;
                        }
                        cur = rv.get(p).and_then(|n| n.parent);
                    }
                }
                out
            })
            .unwrap_or_default();
        }
    }
    crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
        let rv = h.0.read_view();
        let Some(first) = rv
            .get(diting_dom::NodeId::new(root_nid as u32))
            .and_then(|n| n.first_child)
        else {
            return Vec::new();
        };
        let cap = rv.node_slot_count();
        let mut stack = Vec::with_capacity(16);
        let mut cur = Some(first);
        while let Some(cid) = cur {
            if stack.len() >= cap {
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
            if let Some(node) = rv.get(id)
                && let diting_dom::NodeData::Element { name, .. } = &node.data
            {
                let loc = name.local.as_str();
                if loc.eq_ignore_ascii_case("iframe") || loc.eq_ignore_ascii_case("frame") {
                    out.push(id.raw() as i32);
                }
                let mut c = node.first_child;
                while let Some(cid) = c {
                    stack.push(cid);
                    c = rv.get(cid).and_then(|n| n.next_sibling);
                }
            }
        }
        out
    })
    .unwrap_or_default()
}

#[inline]
fn resolve_top_global<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    had_frames: bool,
    cached: Option<Local<'_, v8::Object>>,
) -> Local<'s, v8::Object> {
    if let Some(g) = cached {
        return Local::new(scope, g);
    }
    if had_frames
        && let Some(tg) =
            crate::webidl::iframe::iframe_context::top_global_for_child_global(scope, global)
    {
        return tg;
    }
    Local::new(scope, global)
}

/// Pre-unpacked fast entry point for `Element.prototype.innerHTML` from
/// `cb_tt_el_inner_html_set`, avoiding double `(nid, brand)` unpack and
/// `<script>` pre-mutation checks when `this` is already verified non-script.
pub(crate) fn el_inner_html_set_packed(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    nid_i: i32,
    brand: i32,
    html_s: Local<'_, v8::String>,
) {
    set_element_html_native_impl(scope, global, this, nid_i, brand, html_s, false);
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
    let allow_dsd = cmd_name == "set_html_unsafe";
    set_element_html_native_impl(scope, global, this, nid_i, 0, html_s, allow_dsd);
}

fn set_element_html_native_impl(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    nid_i: i32,
    brand: i32,
    html_s: Local<'_, v8::String>,
    allow_dsd: bool,
) {
    let html_pooled;
    let html_rust: &str = if html_s.length() == 0 {
        ""
    } else {
        html_pooled = crate::dom_wrapper::PooledV8Str::read(scope, html_s);
        &html_pooled
    };
    let known_tid = if brand != 0 {
        crate::dom_wrapper::dom_brand_tag_id(brand)
    } else {
        0
    };
    let (
        is_tpl,
        this_is_style,
        this_has_style_attr,
        this_in_select,
        in_light_doc,
        in_main_doc,
        top_root_nid,
        walk_capped,
        was_empty_non_html,
    ) = crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
        let rv = h.0.read_view();
        let main_doc_id = h.0.document();
        let cur_id = diting_dom::NodeId::new(nid_i as u32);
        let Some(cur_node) = rv.get(cur_id) else {
            return (false, false, false, false, false, false, -1, false, false);
        };
        let was_empty = cur_node.first_child.is_none();
        let (is_tpl, is_style, has_style_attr, self_select, is_html_tag) = match &cur_node.data {
            diting_dom::NodeData::Element { name, attrs, .. } => {
                let hsa = attrs
                    .iter()
                    .any(|a| a.name.ns.is_empty() && a.name.local.as_str() == "style");
                if known_tid != 0 {
                    (
                        known_tid == crate::dom_wrapper::HTML_TAG_TEMPLATE,
                        known_tid == crate::dom_wrapper::HTML_TAG_STYLE,
                        hsa,
                        known_tid == crate::dom_wrapper::HTML_TAG_SELECT || known_tid == 14,
                        known_tid == 23,
                    )
                } else {
                    let loc = name.local.as_str();
                    let is_html_ns = name.ns == diting_dom::diting_html5ever::ns!(html);
                    (
                        is_html_ns && loc.eq_ignore_ascii_case("template"),
                        loc.eq_ignore_ascii_case("style"),
                        hsa,
                        loc.eq_ignore_ascii_case("select") || loc.eq_ignore_ascii_case("optgroup"),
                        loc.eq_ignore_ascii_case("html"),
                    )
                }
            }
            _ => (false, false, false, false, false),
        };
        let mut in_select = self_select;
        // Light-DOM walk up `parent` edges only (matching `_nodeInDocument`).
        let mut cur = cur_id;
        let mut light_conn = false;
        let mut main_conn = false;
        let mut capped = true;
        for _ in 0..200 {
            let Some(n) = rv.get(cur) else {
                capped = false;
                break;
            };
            if matches!(n.data, diting_dom::NodeData::Document) {
                light_conn = true;
                main_conn = cur == main_doc_id;
                capped = false;
                break;
            }
            if !in_select
                && cur != cur_id
                && let diting_dom::NodeData::Element { name, .. } = &n.data
                && name.local.as_str().eq_ignore_ascii_case("select")
            {
                in_select = true;
            }
            let Some(p) = n.parent else {
                capped = false;
                break;
            };
            cur = p;
        }
        (
            is_tpl,
            is_style,
            has_style_attr,
            in_select,
            light_conn,
            main_conn,
            cur.raw() as i32,
            capped,
            was_empty && !is_html_tag,
        )
    })
    .unwrap_or((false, false, false, false, false, false, -1, false, false));
    if is_tpl {
        if let Some(cnt) =
            get_prop(scope, this, "content").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            && let Some(cnid_i) = nid_i32(scope, cnt)
            && let Some(hw) = crate::dom_core::with_dom_core_tree_host(scope, |c, dom, h| {
                c.set_inner_html(dom, h, cnid_i, html_rust, allow_dsd)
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
    let had_frames = crate::dom_wrapper::has_child_iframes(scope)
        || priv_get(scope, global, b"diting#g:iframeDocCount")
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(0)
            > 0;
    let mut top_g_opt: Option<Local<v8::Object>> = None;
    let pre_frame_nids = if had_frames && !was_empty_non_html {
        let tg = crate::webidl::iframe::iframe_context::top_global_for_child_global(scope, global)
            .unwrap_or(global);
        top_g_opt = Some(tg);
        collect_descendant_iframe_nids(scope, tg, nid_i)
    } else {
        Vec::new()
    };

    let need_det = !pre_frame_nids.is_empty();
    let Some((had_mo_before, hw)) = crate::dom_core::with_dom_core_tree_host(scope, |c, dom, h| {
        (
            c.has_mo.get(),
            c.set_inner_html_opts(dom, h, nid_i, html_rust, allow_dsd, need_det),
        )
    }) else {
        return;
    };
    if !in_main_doc && crate::dom_wrapper::has_creation_realms(scope) {
        let rid = if !walk_capped && top_root_nid >= 0 {
            crate::dom_wrapper::cached_iframe_root_realm(scope, top_root_nid).unwrap_or_else(|| {
                let r = crate::webidl::iframe::iframe_proto::node_doc_realm_id(scope, this);
                if r != 0 {
                    crate::dom_wrapper::store_iframe_root_realm(scope, top_root_nid, r);
                }
                r
            })
        } else {
            crate::webidl::iframe::iframe_proto::node_doc_realm_id(scope, this)
        };
        if rid != 0 {
            crate::dom_wrapper::stamp_subtree_creation_realm(scope, nid_i, rid, false);
        }
    }
    if !hw.detached.is_empty() && !pre_frame_nids.is_empty() {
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

    let (flags, has_is_attr_opt) = match hw.fast_html_flags {
        Some((f, has_is)) => (f, Some(has_is)),
        None => (scan_inner_html_flags(html_rust.as_bytes()), None),
    };
    let has_tags = (flags & HTML_HAS_ANY_TAG) != 0;
    let need_ce = has_tags
        && ((flags & HTML_HAS_CUSTOM_ELEM) != 0
            || has_is_attr_opt.unwrap_or_else(|| bytes_may_have_is_attr(html_rust.as_bytes())))
        && super::domcore_scan::ce_ever_fast(scope, global);
    let has_dsd_tpl = allow_dsd && (flags & HTML_HAS_TEMPLATE) != 0;
    let need_scan = this_is_style
        || has_dsd_tpl
        || (flags & (HTML_HAS_IFRAME | HTML_HAS_LINK | HTML_HAS_STYLE | HTML_HAS_SCRIPT)) != 0
        || need_ce;
    let scan_ok = if need_scan {
        let nid: Local<v8::Value> = v8::Integer::new(scope, nid_i).into();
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
        let in_doc = if in_light_doc {
            true
        } else if !had_frames {
            false
        } else if !walk_capped && top_root_nid >= 0 {
            crate::dom_wrapper::is_doc_root_nid(scope, top_root_nid)
        } else {
            call_global(scope, global, "_nodeInDocument", &[this.into()])
                .is_some_and(|v| v.boolean_value(scope))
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
                let top_g = resolve_top_global(scope, global, had_frames, top_g_opt);
                let anim_st = super::domcore_node::sr_slot_arr(scope, top_g)
                    .and_then(|a| a.get_index(scope, 4))
                    .and_then(crate::webidl::core::v8_util::as_arr);
                let skip_anim = !this_has_style_attr
                    && (flags & (HTML_HAS_STYLE | HTML_HAS_LINK | HTML_HAS_STYLE_ATTR)) == 0
                    && !this_is_style
                    && !has_dsd_tpl
                    && anim_st.is_some_and(|st| {
                        crate::webidl::anim::anim_lifecycle::st_map(
                            scope,
                            st,
                            crate::webidl::anim::anim_lifecycle::ST_ANIM_TRACKED,
                        )
                        .is_none_or(|m| m.size() == 0)
                            && crate::webidl::anim::anim_transition::anim_candidate_selector(
                                scope, top_g, st, false,
                            )
                            .as_deref()
                                == Some("")
                    });
                if !skip_anim {
                    crate::webidl::anim::anim_lifecycle::schedule_anim_insert_direct(
                        scope,
                        top_g,
                        anim_st,
                        this.into(),
                        true,
                    );
                }
            }
        }
    }
    if had_mo_before && nid_i >= 0 {
        let mo_matched = crate::dom_core::with_dom_core_and_tree(scope, |c, dom| {
            let tid = diting_dom::NodeId::new(nid_i as u32);
            if !c.mo_has_observer_on_chain(dom, tid) {
                return false;
            }
            let new_ids: Vec<i32> = dom
                .children(tid)
                .into_iter()
                .map(|n| n.raw() as i32)
                .collect();
            c.mo_notify(
                dom,
                "childList",
                nid_i as u32,
                &new_ids,
                &hw.detached_roots,
                None,
                None,
                0,
                0,
            )
        })
        .unwrap_or(false);
        if mo_matched {
            let arm_g = resolve_top_global(scope, global, had_frames, top_g_opt);
            let _ = call_global(scope, arm_g, "__moArm", &[]);
        }
    }
    if !hw.detached_roots.is_empty() {
        crate::dom_wrapper::wrapper_demote_and_reclaim_subtrees(scope, &hw.detached_roots);
    }
    if (flags & HTML_HAS_DETAILS) != 0 {
        super::dom_shims_events::on_details_inserted_subtree(scope, global, this, true);
    }
    if (flags & HTML_HAS_RADIO_INPUT) != 0 {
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
            diting_runtime::tc_reset_safe!(tc);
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
    crate::dom_wrapper::with_fast_dom_tree(scope, |h| h.element_nav(nid_i, mode))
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
    if let Some(cl) = priv_get(scope, this, b"diting#classList").filter(|v| v.is_object()) {
        rv.set(cl);
        return;
    }
    let global = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
    if let Some(inst) = super::dom_tokens_life::make_class_list_native(scope, global, this) {
        priv_set(scope, this, b"diting#classList", inst.into());
        rv.set(inst.into());
        return;
    }
    if let Some(dtl) = get_prop(scope, global, "DOMTokenList")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let ck = v8_str(scope, "class");
        if let Some(inst) = dtl.new_instance(scope, &[this.into(), ck.into()]) {
            priv_set(scope, this, b"diting#classList", inst.into());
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
    super::domcore_elem_fast_api::install_el_fast_id(scope, ep, cb_el_id_get, cb_el_id_set);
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
    for (name, g, s) in [
        ("namespaceURI", cb_el_ns_uri_get as RawCb, None),
        (
            "innerHTML",
            cb_el_inner_html_get,
            Some(cb_el_inner_html_set as RawCb),
        ),
        ("outerHTML", cb_el_outer_html_get, None),
        (
            "innerText",
            cb_el_inner_text_get,
            Some(cb_el_inner_text_set as RawCb),
        ),
        ("children", cb_el_children_get, None),
    ] {
        svg_dacc(scope, ep, name, g, s, None);
    }
    super::domcore_elem_fast_api::install_el_child_elem_count_fast(scope, ep);
    let i0: Local<v8::Value> = v8::Integer::new(scope, 0).into();
    let i1: Local<v8::Value> = v8::Integer::new(scope, 1).into();
    for (name, g, d) in [
        ("firstElementChild", cb_el_first_last_elem_get as RawCb, i0),
        ("lastElementChild", cb_el_first_last_elem_get, i1),
        ("nextElementSibling", cb_el_sib_elem_get, i0),
        ("previousElementSibling", cb_el_sib_elem_get, i1),
    ] {
        svg_dacc(scope, ep, name, g, None, Some(d));
    }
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
    super::domcore_elem_fast_api::install_el_fast_rm_attr(scope, ep);
    install_element_queries_and_aria(scope, global, ep);
    cache_element_proto(scope, global, ep);
    set_prop(scope, global, "Element", el_ctor.into());
    install_element_ext(scope, global, ep);
    Some((el_ctor, ep))
}
