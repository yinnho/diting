//! Fast-path Trusted Types / CSP DOM insertion helpers split out of
//! `trusted_types_sinks_ext.rs` to keep both files well under the 1,500-line cap.

use crate::dom_wrapper::{
    DOM_BRAND_COMMENT, DOM_BRAND_ELEMENT, DOM_BRAND_FRAGMENT, DOM_BRAND_SHADOW_ROOT,
    DOM_BRAND_TEXT, HTML_TAG_HEAD, HTML_TAG_IFRAME, HTML_TAG_LINK, HTML_TAG_SCRIPT,
    dom_brand_tag_id, dom_node_nid_and_brand,
};
use crate::webidl::core::v8_util::{as_obj, idx_obj, prop_u32};
use crate::webidl::dom::domcore_node::ops_obj;
use crate::webidl::fetch::blob_form::v8_str;
use crate::webidl::security::trusted_types::priv_key;
use crate::webidl::worker::worker_core::call_method;
use v8::Local;

const PRIV_META_CSP_APPLIED: &str = "diting#meta_csp_applied";

/// Single-borrow O(1) `DomTree` check for `DOM_BRAND_ELEMENT` nodes whose
/// packed `KNOWN_HTML_TAG_ID` is `0` (all SVG elements, MathML, XML, and
/// custom elements). Rejects `<script>`/`<svg:script>`/`<head>` as parents and
/// `<script>`/`<svg:script>`/`<iframe>`/`<link>` as inserted children so 100%
/// of Trusted Types / CSP subresource & `<head>` meta hooks stay exact.
#[inline]
pub(super) fn tt_zero_tid_pair_clean(
    scope: &v8::PinScope<'_, '_>,
    p_zero_nid: Option<i32>,
    c_zero_nid: Option<i32>,
) -> bool {
    crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
        let rv = h.0.read_view();
        if let Some(pnid) = p_zero_nid {
            if pnid < 0 {
                return false;
            }
            let Some(n) = rv.get(diting_dom::NodeId::new(pnid as u32)) else {
                return false;
            };
            let ok = matches!(
                &n.data,
                diting_dom::NodeData::Element { name, .. }
                    if !name.local.as_str().eq_ignore_ascii_case("script")
                        && !name.local.as_str().eq_ignore_ascii_case("head")
            );
            if !ok {
                return false;
            }
        }
        if let Some(cnid) = c_zero_nid {
            if cnid < 0 {
                return false;
            }
            let Some(n) = rv.get(diting_dom::NodeId::new(cnid as u32)) else {
                return false;
            };
            return matches!(
                &n.data,
                diting_dom::NodeData::Element { name, .. }
                    if !name.local.as_str().eq_ignore_ascii_case("script")
                        && !name.local.as_str().eq_ignore_ascii_case("iframe")
                        && !name.local.as_str().eq_ignore_ascii_case("link")
            );
        }
        true
    })
    .unwrap_or(false)
}

#[inline]
pub(super) fn is_non_script_zero_tid_elem(scope: &v8::PinScope<'_, '_>, nid: i32) -> bool {
    nid >= 0
        && crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
            let rv = h.0.read_view();
            rv.get(diting_dom::NodeId::new(nid as u32))
                .is_some_and(|n| {
                    matches!(
                        &n.data,
                        diting_dom::NodeData::Element { name, .. }
                            if !name.local.as_str().eq_ignore_ascii_case("script")
                    )
                })
        })
        .unwrap_or(false)
}

#[inline]
pub(super) fn is_clean_tt_insert_parent(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
) -> bool {
    let Some((nid, b)) = dom_node_nid_and_brand(scope, obj) else {
        return false;
    };
    if (b & DOM_BRAND_FRAGMENT) != 0 && (b & DOM_BRAND_SHADOW_ROOT) == 0 {
        return true;
    }
    if (b & DOM_BRAND_ELEMENT) != 0 {
        let tid = dom_brand_tag_id(b);
        return if tid != 0 {
            tid != HTML_TAG_SCRIPT && tid != HTML_TAG_HEAD
        } else {
            tt_zero_tid_pair_clean(scope, Some(nid), None)
        };
    }
    false
}

#[inline]
pub(super) fn is_clean_tt_insert_arg(
    scope: &mut v8::PinScope<'_, '_>,
    val: Local<'_, v8::Value>,
) -> bool {
    let Ok(obj) = Local::<v8::Object>::try_from(val) else {
        return false;
    };
    let Some((nid, b)) = dom_node_nid_and_brand(scope, obj) else {
        return false;
    };
    if (b & DOM_BRAND_ELEMENT) != 0 {
        let tid = dom_brand_tag_id(b);
        return if tid != 0 {
            tid != HTML_TAG_SCRIPT && tid != HTML_TAG_IFRAME && tid != HTML_TAG_LINK
        } else {
            tt_zero_tid_pair_clean(scope, None, Some(nid))
        };
    }
    (b & (DOM_BRAND_TEXT | DOM_BRAND_COMMENT | DOM_BRAND_FRAGMENT)) != 0
}

pub(in crate::webidl::security) fn scan_head_meta_csp(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    head: Local<'_, v8::Object>,
) {
    let Some(ops) = ops_obj(scope, global) else {
        return;
    };
    let sel = v8_str(scope, "meta[http-equiv]");
    let Some(metas) = call_method(scope, head, "querySelectorAll", &[sel.into()]).and_then(as_obj)
    else {
        return;
    };
    let len = prop_u32(scope, metas, "length").unwrap_or(0);
    if len == 0 {
        return;
    }
    let applied_pk = priv_key(scope, PRIV_META_CSP_APPLIED);
    let he_k = v8_str(scope, "http-equiv");
    let ct_k = v8_str(scope, "content");
    let tv = v8::Boolean::new(scope, true);
    for i in 0..len {
        let Some(m) = idx_obj(scope, metas, i) else {
            continue;
        };
        if m.has_private(scope, applied_pk) == Some(true) {
            continue;
        }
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
        let _ = m.set_private(scope, applied_pk, tv.into());
        if !content.trim().is_empty() {
            let cv = v8_str(scope, &content);
            let nid = crate::dom_wrapper::dom_node_nid(scope, m).unwrap_or(0) as u32;
            let nv = v8::Integer::new_from_unsigned(scope, nid);
            let _ = call_method(scope, ops, "op_csp_add_meta", &[cv.into(), nv.into()]);
        }
    }
}

pub(super) fn scan_iframe_head_meta_csp(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    iframe_doc: Local<'_, v8::Object>,
    head: Local<'_, v8::Object>,
) {
    let sel = v8_str(scope, "meta[http-equiv]");
    let Some(metas) = call_method(scope, head, "querySelectorAll", &[sel.into()]).and_then(as_obj)
    else {
        return;
    };
    let len = prop_u32(scope, metas, "length").unwrap_or(0);
    if len == 0 {
        return;
    }
    let applied_pk = priv_key(scope, PRIV_META_CSP_APPLIED);
    let he_k = v8_str(scope, "http-equiv");
    let ct_k = v8_str(scope, "content");
    let tv = v8::Boolean::new(scope, true);
    for i in 0..len {
        let Some(m) = idx_obj(scope, metas, i) else {
            continue;
        };
        if m.has_private(scope, applied_pk) == Some(true) {
            continue;
        }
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
        let _ = m.set_private(scope, applied_pk, tv.into());
        if !content.trim().is_empty() {
            crate::webidl::security::csp_report::append_iframe_meta_csp(
                scope, global, iframe_doc, &content,
            );
        }
    }
}
