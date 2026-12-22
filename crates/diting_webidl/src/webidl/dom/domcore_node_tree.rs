//! tree mutators and queries for `Node` (`appendChild`,
//! `removeChild`, `replaceChild`, `insertBefore`, `contains`, `hasChildNodes`,
//! `cloneNode`, `compareDocumentPosition`).
//!
//! Split out of `domcore_node_d2.rs` so both files stay well below the
//! production-line ceiling while `domcore_node_external_refs()` keeps its
//! exact callback indices.

use crate::webidl::core::v8_util::{
    priv_call, priv_get, priv_get_arr, priv_get_bool, priv_get_i32, priv_set_bool, webidl_cb,
};
use v8::{FunctionCallbackArguments, Local, ReturnValue};

use super::dom_wrap_sel::wrap_nid_fast;
pub(crate) use super::domcore_move_before::perform_atomic_move_before;
use super::domcore_move_before::{
    finish_single_insert_native, is_host_including_inclusive_ancestor, notify_frag_insert,
    opt_dom_node_arg, pre_remove_for_move_or_insert, probe_pre_insert_nids, req_dom_node_arg,
    req_dom_node_arg_fast, req_insert_before_args, req_replace_child_args,
    try_append_fragment_bulk, validate_fragment_for_doc,
};
use super::domcore_node::{
    elem_special_kind, has_proto_fast, is_native_shadow_root, is_script_elem_fast,
    is_style_elem_fast, maybe_mark_parser_script_started_before_mutation, nid_i32, nid_val,
    notify_element_children_changed, sr_slot_arr, throw_dom_in_node_realm, wrap_node,
    ELEM_KIND_OTHER, ELEM_KIND_SCRIPT, ELEM_KIND_STYLE,
};
use super::domcore_scan::{
    ce_ever_fast, post_insert_scan_reactions_ex, post_remove_scan_reactions_ex, scan_bits_of,
};
pub(crate) use super::domcore_scan::{
    run_post_scan_csp_and_prefetch, run_pre_script_exec_hooks, scan_has_bit, sync_doc_base_uri,
};
use crate::dom_wrapper::{
    cached_realm_doc_flags, dom_brand_to_node_type, dom_node_brand, dom_node_nid_and_brand,
    DOM_BRAND_ELEMENT, DOM_BRAND_FRAGMENT, DOM_BRAND_SHADOW_ROOT,
};
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, v8_str};

#[inline]
fn host_walk_up(h: crate::dom_direct::DirectDom<'_>, mut cur: i32, stop: i32) -> i32 {
    for _ in 0..65_536 {
        if cur == stop {
            return cur;
        }
        let p = h.parent_node(cur);
        if p < 0 || p == cur {
            break;
        }
        cur = p;
    }
    cur
}

#[inline]
fn node_type_fast(scope: &mut v8::PinScope<'_, '_>, obj: Local<'_, v8::Object>) -> i32 {
    if let Some(brand) = dom_node_brand(scope, obj) {
        let t = dom_brand_to_node_type(brand);
        if t > 0 {
            return t;
        }
    }
    if let Some(id) = nid_i32(scope, obj).filter(|&n| n >= 0) {
        if let Some(t) =
            crate::dom_direct::with_dom_tree_ref(scope, |h| h.node_type(id)).filter(|&t| t > 0)
        {
            return t;
        }
    }
    get_prop(scope, obj, "nodeType")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0)
}

#[inline]
fn parent_nid_fast(scope: &mut v8::PinScope<'_, '_>, cnid: Local<'_, v8::Value>) -> Option<i32> {
    let id = cnid.int32_value(scope)?;
    crate::dom_direct::with_dom_tree_ref(scope, |h| h.parent_node(id))
}

#[inline]
fn parent_obj_for_range<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    nid: Local<'_, v8::Value>,
    node: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    if nid.is_int32() {
        let pid = parent_nid_fast(scope, nid).filter(|&p| p >= 0)?;
        Local::<v8::Object>::try_from(wrap_nid_fast(scope, global, pid)).ok()
    } else {
        get_prop(scope, node, "parentNode").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    }
}

fn is_unwrappable_fragment(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    node: Local<'_, v8::Object>,
    is_elem: bool,
) -> bool {
    if is_elem {
        return false;
    }
    if let Some(b) = dom_node_brand(scope, node) {
        return (b & DOM_BRAND_FRAGMENT) != 0 && (b & DOM_BRAND_SHADOW_ROOT) == 0;
    }
    if is_native_shadow_root(scope, global, node.into()) {
        return false;
    }
    get_prop(scope, node, "nodeType").and_then(|v| v.int32_value(scope)) == Some(11)
        && get_prop(scope, node, "nodeName")
            .and_then(|v| v.to_string(scope))
            .is_some_and(|s| s.to_rust_string_lossy(scope) == "#document-fragment")
}

pub(crate) fn collect_array_like<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    list: Local<'_, v8::Object>,
) -> Vec<Local<'s, v8::Object>> {
    let len = get_prop(scope, list, "length")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let mut out = Vec::with_capacity((len as usize).min(4_096));
    for i in 0..len {
        if (i & 1023) == 1023 && scope.is_execution_terminating() {
            break;
        }
        if let Some(o) = list
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            out.push(o);
        }
    }
    out
}

fn check_can_have_children(
    scope: &mut v8::PinScope<'_, '_>,
    parent: Local<'_, v8::Object>,
    parent_is_elem: bool,
    mth: &str,
) -> bool {
    if parent_is_elem {
        return true;
    }
    let nt = node_type_fast(scope, parent);
    if !matches!(nt, 1 | 9 | 11) {
        throw_dom_in_node_realm(
            scope,
            parent,
            &format!(
                "Failed to execute '{mth}' on 'Node': This node type does not support this method."
            ),
            "HierarchyRequestError",
        );
        return false;
    }
    true
}

fn check_is_child(
    scope: &mut v8::PinScope<'_, '_>,
    _global: Local<'_, v8::Object>,
    parent: Local<'_, v8::Object>,
    child: Local<'_, v8::Object>,
    mth: &str,
) -> bool {
    let pnid = nid_val(scope, parent);
    let cnid = nid_val(scope, child);
    let same = if pnid.is_int32() && cnid.is_int32() {
        let p_i = pnid.int32_value(scope).unwrap_or(-1);
        p_i >= 0 && parent_nid_fast(scope, cnid) == Some(p_i)
    } else if !pnid.is_number() && is_iframe_doc_obj(scope, parent) {
        let cv: Local<v8::Value> = child.into();
        get_prop(scope, parent, "_root").is_some_and(|r| r.strict_equals(cv))
            || get_prop(scope, parent, "_doctype").is_some_and(|d| d.strict_equals(cv))
    } else {
        match get_prop(scope, child, "parentNode") {
            Some(p) if p.is_object() => {
                p.strict_equals(parent.into())
                    || Local::<v8::Object>::try_from(p).ok().is_some_and(|po| {
                        let cn = nid_val(scope, po);
                        pnid.is_number() && cn.is_number() && pnid.strict_equals(cn)
                    })
            }
            _ => false,
        }
    };
    if !same {
        throw_dom_in_node_realm(
            scope,
            parent,
            &format!("Failed to execute '{mth}' on 'Node': The node is not a child of this node."),
            "NotFoundError",
        );
        return false;
    }
    true
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn check_pre_insert_valid(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    parent: Local<'_, v8::Object>,
    node: Local<'_, v8::Object>,
    child_opt: Option<Local<'_, v8::Object>>,
    parent_is_elem: bool,
    is_replace: bool,
    mth: &str,
) -> bool {
    let probe = probe_pre_insert_nids(scope, parent, node);
    // Step 2: Host-including inclusive ancestor check (BEFORE NotFoundError step 3!).
    let is_anc = probe.map_or_else(
        || is_host_including_inclusive_ancestor(scope, parent, node),
        |(anc, _)| anc,
    );
    if is_anc {
        throw_dom_in_node_realm(
            scope,
            parent,
            &format!(
                "Failed to execute '{mth}' on 'Node': The new child element contains the parent."
            ),
            "HierarchyRequestError",
        );
        return false;
    }
    // Step 3: If child is non-null and its parent is not parent -> NotFoundError.
    if let Some(ch) = child_opt {
        if !check_is_child(scope, global, parent, ch, mth) {
            return false;
        }
    }
    let nt = match probe {
        Some((_, t)) if t != 0 => t as i32,
        _ => node_type_fast(scope, node),
    };
    // Step 4: Reject Document (9), Attr (2), or unknown node types.
    if !matches!(nt, 1 | 3 | 4 | 7 | 8 | 10 | 11) {
        throw_dom_in_node_realm(
            scope,
            parent,
            &format!(
                "Failed to execute '{mth}' on 'Node': Nodes of type '{nt}' may not be inserted."
            ),
            "HierarchyRequestError",
        );
        return false;
    }
    if parent_is_elem {
        if nt == 10 {
            throw_dom_in_node_realm(
                scope,
                parent,
                &format!("Failed to execute '{mth}' on 'Node': Nodes of type '#document-type' may not be inserted inside nodes of type 'Element'."),
                "HierarchyRequestError",
            );
            return false;
        }
        return true;
    }
    let pt = node_type_fast(scope, parent);
    if pt != 9 {
        if nt == 10 {
            throw_dom_in_node_realm(
                scope,
                parent,
                &format!("Failed to execute '{mth}' on 'Node': Only a Document may contain a DocumentType."),
                "HierarchyRequestError",
            );
            return false;
        }
        return true;
    }
    // Parent is a Document (nodeType == 9): enforce WHATWG DOM §4.2.4 steps 5-6.
    if matches!(nt, 3 | 4) {
        throw_dom_in_node_realm(
            scope,
            parent,
            &format!("Failed to execute '{mth}' on 'Node': Nodes of type '#text' may not be inserted inside nodes of type '#document'."),
            "HierarchyRequestError",
        );
        return false;
    }
    if nt == 11 {
        let kids = get_prop(scope, node, "childNodes")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .map(|cn| collect_array_like(scope, cn))
            .unwrap_or_default();
        return validate_fragment_for_doc(scope, parent, &kids, child_opt, is_replace, mth);
    }
    if nt == 1 || nt == 10 {
        let kids = get_prop(scope, parent, "childNodes")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .map(|cn| collect_array_like(scope, cn))
            .unwrap_or_default();
        let ref_pos = child_opt.and_then(|ch| kids.iter().position(|k| k.strict_equals(ch.into())));
        let allow_same = mth == "moveBefore";
        if nt == 1 {
            for (idx, k) in kids.iter().enumerate() {
                if is_replace && ref_pos == Some(idx) {
                    continue;
                }
                let kt = get_prop(scope, *k, "nodeType")
                    .and_then(|v| v.int32_value(scope))
                    .unwrap_or(0);
                if kt == 1 && (!allow_same || !k.strict_equals(node.into())) {
                    throw_dom_in_node_realm(
                        scope,
                        parent,
                        &format!("Failed to execute '{mth}' on 'Node': Only one element on document allowed."),
                        "HierarchyRequestError",
                    );
                    return false;
                }
                if kt == 10 {
                    if let Some(rp) = ref_pos {
                        if (!is_replace && idx >= rp) || (is_replace && idx > rp) {
                            throw_dom_in_node_realm(
                                scope,
                                parent,
                                &format!("Failed to execute '{mth}' on 'Node': A DocumentType cannot follow an Element."),
                                "HierarchyRequestError",
                            );
                            return false;
                        }
                    }
                }
            }
        } else {
            // nt == 10 (DocumentType)
            for (idx, k) in kids.iter().enumerate() {
                if is_replace && ref_pos == Some(idx) {
                    continue;
                }
                let kt = get_prop(scope, *k, "nodeType")
                    .and_then(|v| v.int32_value(scope))
                    .unwrap_or(0);
                if kt == 10 && (!allow_same || !k.strict_equals(node.into())) {
                    throw_dom_in_node_realm(
                        scope,
                        parent,
                        &format!("Failed to execute '{mth}' on 'Node': Only one doctype on document allowed."),
                        "HierarchyRequestError",
                    );
                    return false;
                }
                if kt == 1 {
                    let elem_before = match ref_pos {
                        None => true,
                        Some(rp) => idx < rp,
                    };
                    if elem_before {
                        throw_dom_in_node_realm(
                            scope,
                            parent,
                            &format!("Failed to execute '{mth}' on 'Node': A DocumentType cannot follow an Element."),
                            "HierarchyRequestError",
                        );
                        return false;
                    }
                }
            }
        }
    }
    true
}

pub(crate) fn mark_foreign_doc_active(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    priv_set_bool(scope, global, b"diting#g:hasForeignDoc", true);
    crate::dom_wrapper::set_cached_foreign_doc_state(scope, 1);
}

fn note_cross_doc_move_before_reparent(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    parent: Local<'_, v8::Object>,
    child: Local<'_, v8::Object>,
) {
    if matches!(cached_realm_doc_flags(scope), Some((0, _))) {
        return;
    }
    let has_multi_doc = priv_get_bool(scope, global, b"diting#g:hasForeignDoc")
        || priv_get_i32(scope, global, b"diting#g:iframeDocCount").is_some_and(|n| n > 0);
    if !has_multi_doc {
        return;
    }
    let Some(old_doc) =
        crate::webidl::iframe::iframe_scripts::node_owning_doc(scope, global, child)
    else {
        return;
    };
    let Some(dest_doc) =
        crate::webidl::iframe::iframe_scripts::node_owning_doc(scope, global, parent)
    else {
        return;
    };
    if !old_doc.strict_equals(dest_doc.into()) {
        crate::webidl::iframe::iframe_scripts::mark_subtree_moved_between_docs(
            scope, global, child, old_doc, dest_doc,
        );
    }
}

fn is_iframe_doc_obj(scope: &mut v8::PinScope<'_, '_>, obj: Local<'_, v8::Object>) -> bool {
    !nid_val(scope, obj).is_number()
        && get_prop(scope, obj, "nodeType").and_then(|v| v.int32_value(scope)) == Some(9)
        && get_prop(scope, obj, "_iframeEl").is_some_and(|v| !v.is_undefined())
}

fn detach_iframe_doc_child(
    scope: &mut v8::PinScope<'_, '_>,
    doc: Local<'_, v8::Object>,
    child: Local<'_, v8::Object>,
) -> bool {
    let c_v: Local<v8::Value> = child.into();
    let nl: Local<v8::Value> = v8::null(scope).into();
    if get_prop(scope, doc, "_root").is_some_and(|r| r.strict_equals(c_v)) {
        let fl = v8::Boolean::new(scope, false);
        crate::webidl::fetch::blob_form::set_prop(scope, child, "_isIframeDocRoot", fl.into());
        crate::webidl::fetch::blob_form::set_prop(scope, child, "_ownerDoc", nl);
        crate::webidl::fetch::blob_form::set_prop(scope, doc, "_root", nl);
        crate::webidl::fetch::blob_form::set_prop(scope, doc, "_head", nl);
        crate::webidl::fetch::blob_form::set_prop(scope, doc, "_body", nl);
        return true;
    }
    if get_prop(scope, doc, "_doctype").is_some_and(|d| d.strict_equals(c_v)) {
        crate::webidl::fetch::blob_form::set_prop(scope, doc, "_doctype", nl);
        return true;
    }
    false
}

fn attach_iframe_doc_child(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
    child: Local<'_, v8::Object>,
) {
    let c_v: Local<v8::Value> = child.into();
    if let Some(old_p) = get_prop(scope, child, "parentNode")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .filter(|p| !p.strict_equals(doc.into()))
    {
        let _ = call_method(scope, old_p, "removeChild", &[c_v]);
    }
    note_cross_doc_move_before_reparent(scope, global, doc, child);
    let ct = node_type_fast(scope, child);
    if ct == 10 {
        crate::webidl::fetch::blob_form::set_prop(scope, doc, "_doctype", c_v);
        crate::webidl::core::v8_util::owner_doc_set(scope, global, c_v, doc.into());
    } else if ct == 1 {
        let tr = v8::Boolean::new(scope, true);
        crate::webidl::fetch::blob_form::set_prop(scope, child, "_isIframeDocRoot", tr.into());
        crate::webidl::fetch::blob_form::set_prop(scope, child, "_ownerDoc", doc.into());
        crate::webidl::fetch::blob_form::set_prop(scope, doc, "_root", c_v);
        let mut head_v: Local<v8::Value> = v8::null(scope).into();
        let mut body_v: Local<v8::Value> = v8::null(scope).into();
        if let Some(ch) =
            get_prop(scope, child, "children").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let clen = get_prop(scope, ch, "length")
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            for i in 0..clen {
                if let Some(el) = ch
                    .get_index(scope, i)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let tn = get_prop(scope, el, "tagName")
                        .map(|v| v.to_rust_string_lossy(scope))
                        .unwrap_or_default();
                    if tn.eq_ignore_ascii_case("HEAD") && head_v.is_null() {
                        head_v = el.into();
                    } else if (tn.eq_ignore_ascii_case("BODY")
                        || tn.eq_ignore_ascii_case("FRAMESET"))
                        && body_v.is_null()
                    {
                        body_v = el.into();
                    }
                }
            }
        }
        crate::webidl::fetch::blob_form::set_prop(scope, doc, "_head", head_v);
        crate::webidl::fetch::blob_form::set_prop(scope, doc, "_body", body_v);
        crate::webidl::core::v8_util::owner_doc_set(scope, global, c_v, doc.into());
    }
}

fn attach_iframe_doc_node_or_frag(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
    child: Local<'_, v8::Object>,
    is_elem: bool,
) {
    if is_unwrappable_fragment(scope, global, child, is_elem) {
        let kids = get_prop(scope, child, "childNodes")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .map(|cn| collect_array_like(scope, cn))
            .unwrap_or_default();
        for k in kids {
            attach_iframe_doc_child(scope, global, doc, k);
        }
    } else {
        attach_iframe_doc_child(scope, global, doc, child);
    }
}

#[allow(clippy::too_many_arguments)]
fn append_child_single(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    sr_arr: Option<Local<'_, v8::Array>>,
    this: Local<'_, v8::Object>,
    this_is_elem: bool,
    pnid: Local<'_, v8::Value>,
    c: Local<'_, v8::Object>,
    c_is_elem: bool,
    is_batch: bool,
) -> bool {
    if !check_pre_insert_valid(
        scope,
        global,
        this,
        c,
        None,
        this_is_elem,
        false,
        "appendChild",
    ) {
        return false;
    }
    let cnid = nid_val(scope, c);
    if super::selection_text::has_live_ranges(scope, global) {
        if let Some(old_p) = parent_obj_for_range(scope, global, cnid, c) {
            super::selection_text::adjust_ranges_for_pre_remove(scope, global, old_p, c, None);
        }
    }
    let this_kind = if this_is_elem {
        elem_special_kind(scope, global, sr_arr, this)
    } else {
        ELEM_KIND_OTHER
    };
    if this_kind == ELEM_KIND_SCRIPT {
        maybe_mark_parser_script_started_before_mutation(scope, global, this);
    }
    note_cross_doc_move_before_reparent(scope, global, this, c);
    let Some(pnid_i) = pnid.int32_value(scope) else {
        return false;
    };
    let Some(cnid_i) = cnid.int32_value(scope) else {
        return false;
    };
    let Some(Some(payload)) = super::dom_tokens_life::run_scan_op_native(
        scope,
        global,
        0,
        pnid_i,
        cnid_i,
        is_batch,
        Some((cnid_i, c)),
    ) else {
        return false;
    };
    if this_kind == ELEM_KIND_SCRIPT || this_kind == ELEM_KIND_STYLE {
        notify_element_children_changed(scope, global, this);
    }
    finish_single_insert_native(scope, global, sr_arr, this, c, c_is_elem, &payload, 0);
    true
}

webidl_cb!(pub(crate) fn cb_node_append_child(scope, args, mut rv) {
    node_append_child_direct(scope, &args, &mut rv);
});

#[inline]
pub(crate) fn node_append_child_direct<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: &FunctionCallbackArguments<'s>,
    rv: &mut ReturnValue<v8::Value>,
) {
    let this = args.this();
    if args.length() >= 1 && matches!(cached_realm_doc_flags(scope), Some((0, _))) {
        if let Ok(c_fast) = Local::<v8::Object>::try_from(args.get(0)) {
            if super::dom_tokens_life::try_append_child_detached_fast(scope, this, c_fast) {
                rv.set(c_fast.into());
                return;
            }
        }
    }
    let global = scope.get_current_context().global(scope);
    let sr_arr = sr_slot_arr(scope, global);
    let ep = sr_arr
        .and_then(|a| a.get_index(scope, 3))
        .filter(|v| v.is_object());
    let (c, c_is_elem) = match req_dom_node_arg_fast(scope, global, args, ep, "appendChild") {
        Some(v) => v,
        None => return,
    };
    let c_v: Local<v8::Value> = c.into();
    let batch = args.get(1);
    let p_nb = dom_node_nid_and_brand(scope, this);
    let this_is_elem = match p_nb {
        Some((_, b)) => (b & DOM_BRAND_ELEMENT) != 0,
        None => ep.is_some_and(|p| has_proto_fast(scope, this, p)),
    };
    if !check_can_have_children(scope, this, this_is_elem, "appendChild") {
        return;
    }
    let pnid: Local<v8::Value> = match p_nb {
        Some((id, _)) => v8::Integer::new(scope, id).into(),
        None => nid_val(scope, this),
    };
    if !pnid.is_number() && is_iframe_doc_obj(scope, this) {
        if !check_pre_insert_valid(
            scope,
            global,
            this,
            c,
            None,
            this_is_elem,
            false,
            "appendChild",
        ) {
            return;
        }
        attach_iframe_doc_node_or_frag(scope, global, this, c, c_is_elem);
        rv.set(c_v);
        return;
    }
    if is_unwrappable_fragment(scope, global, c, c_is_elem) {
        if let (Some((p_id, p_b)), Some((c_id, c_b))) = (p_nb, dom_node_nid_and_brand(scope, c)) {
            if try_append_fragment_bulk(scope, global, sr_arr, this, p_id, p_b, c_id, c_b) {
                rv.set(c_v);
                return;
            }
        }
        if !check_pre_insert_valid(
            scope,
            global,
            this,
            c,
            None,
            this_is_elem,
            false,
            "appendChild",
        ) {
            return;
        }
        let kids = get_prop(scope, c, "childNodes")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .map(|cn| collect_array_like(scope, cn))
            .unwrap_or_default();
        for &k in &kids {
            if !check_pre_insert_valid(
                scope,
                global,
                this,
                k,
                None,
                this_is_elem,
                false,
                "appendChild",
            ) {
                return;
            }
        }
        if this_is_elem {
            maybe_mark_parser_script_started_before_mutation(scope, global, this);
        }
        let mut inserted: Vec<(Local<'_, v8::Value>, Local<'_, v8::Value>, bool)> =
            Vec::with_capacity(kids.len());
        for &k in &kids {
            let k_is_elem = ep.is_some_and(|p| has_proto_fast(scope, k, p));
            let knid = nid_val(scope, k);
            note_cross_doc_move_before_reparent(scope, global, this, k);
            pre_remove_for_move_or_insert(scope, global, this, k, knid, None);
            let hint = knid.int32_value(scope).map(|id| (id, k));
            let Some(scan_v) =
                super::dom_tokens_life::run_scan_op(scope, global, 0, pnid, knid, true, hint)
            else {
                return;
            };
            inserted.push((k.into(), scan_v, k_is_elem));
        }
        notify_frag_insert(scope, global, this, Some(c), &kids);
        if this_is_elem {
            notify_element_children_changed(scope, global, this);
        }
        super::domcore_move_before::finish_fragment_insert_reactions(
            scope, global, sr_arr, this, inserted,
        );
        rv.set(c_v);
        return;
    }
    let is_batch = batch.boolean_value(scope);
    if !append_child_single(
        scope,
        global,
        sr_arr,
        this,
        this_is_elem,
        pnid,
        c,
        c_is_elem,
        is_batch,
    ) {
        return;
    }
    rv.set(c_v);
}

webidl_cb!(pub(crate) fn cb_node_remove_child(scope, global, args, mut rv) -> Option<()> {
    let sr_arr = sr_slot_arr(scope, global);
    let ep = sr_arr
        .and_then(|a| a.get_index(scope, 3))
        .filter(|v| v.is_object());
    let (c, c_is_elem) = req_dom_node_arg_fast(scope, global, &args, ep, "removeChild")?;
    let c_v: Local<v8::Value> = c.into();
    let this = args.this();
    let pnid = nid_val(scope, this);
    if !pnid.is_number() && is_iframe_doc_obj(scope, this) {
        if detach_iframe_doc_child(scope, this, c) {
            rv.set(c_v);
            return None;
        }
        throw_dom_in_node_realm(
            scope,
            this,
            "Failed to execute 'removeChild' on 'Node': The node is not a child of this node.",
            "NotFoundError",
        );
        return None;
    }
    let cnid = nid_val(scope, c);
    let has_iters = priv_get_arr(scope, global, b"diting#g:activeNodeIters")
        .is_some_and(|a| a.length() > 0);
    let has_ranges = super::selection_text::has_live_ranges(scope, global);
    let expected_parent: Local<v8::Value> =
        if pnid.is_int32() && cnid.is_int32() && !has_iters && !has_ranges {
            pnid
        } else {
            if !check_is_child(scope, global, this, c, "removeChild") {
                return None;
            }
            if has_iters {
                super::treewalker_api::pre_remove_node_iterators(scope, global, c);
            }
            if has_ranges {
                super::selection_text::adjust_ranges_for_pre_remove(
                    scope, global, this, c, None,
                );
            }
            v8::Integer::new(scope, -1).into()
        };
    let this_kind = elem_special_kind(scope, global, sr_arr, this);
    if this_kind == ELEM_KIND_SCRIPT {
        maybe_mark_parser_script_started_before_mutation(scope, global, this);
    }
    let is_batch = args.get(1).boolean_value(scope);
    let scan_v = super::dom_tokens_life::run_scan_op(
        scope,
        global,
        2,
        cnid,
        expected_parent,
        is_batch,
        None,
    )?;
    if scan_v.is_int32() && scan_v.int32_value(scope) == Some(-1) {
        throw_dom_in_node_realm(
            scope,
            this,
            "Failed to execute 'removeChild' on 'Node': The node is not a child of this node.",
            "NotFoundError",
        );
        return None;
    }
    if scan_v.is_int32() && scan_v.int32_value(scope) == Some(0) {
        if ce_ever_fast(scope, global) {
            let nv: Local<v8::Value> = v8::null(scope).into();
            let _ = call_global(scope, global, "__disconnectCustomElementsIn", &[c_v, nv]);
        }
        crate::webidl::window::face::sync_face_after_dom_mutation(scope, global, c_v);
        crate::webidl::html::html_dialog::on_dialog_removed_subtree(scope, global);
        if c_is_elem && elem_special_kind(scope, global, sr_arr, c) == ELEM_KIND_STYLE {
            crate::webidl::cssom::cssom_sheets::detach_style_sheet_obj(scope, global, c);
        }
        if this_kind == ELEM_KIND_STYLE {
            crate::webidl::cssom::cssom_sheets::detach_style_sheet_obj(scope, global, this);
        }
        rv.set(c_v);
        return None;
    }
    let mut bits = 0i32;
    let scan_ok = Local::<v8::Object>::try_from(scan_v).ok().filter(|o| {
        if let Some(b) = scan_bits_of(scope, *o) {
            bits = b;
            true
        } else {
            bits = 0x7ff;
            get_prop(scope, *o, "e").is_some_and(|e| e.is_array())
        }
    });
    if (bits & 0x004) != 0 {
        let _ = call_global(scope, global, "__moArm", &[]);
    }
    post_remove_scan_reactions_ex(scope, global, sr_arr, c_v, scan_ok, bits, c_is_elem);
    crate::webidl::html::html_dialog::on_dialog_removed_subtree(scope, global);
    if (bits & 0x800) != 0 {
        crate::webidl::html::html_controls_sel::maybe_ask_select_reset(scope, global, this, None);
    }
    if (bits & 0x1000) != 0 {
        sync_doc_base_uri(scope, global);
    }
    if (bits & 0x2000) != 0 {
        crate::webidl::cssom::css_state::clear_modal_if_dialog(scope, global, c);
    }
    if (bits & 0x4000) != 0 {
        crate::webidl::cssom::css_state::on_link_removed(scope, global, c);
    }
    if c_is_elem && elem_special_kind(scope, global, sr_arr, c) == ELEM_KIND_STYLE {
        crate::webidl::cssom::cssom_sheets::detach_style_sheet_obj(scope, global, c);
    } else if (bits & 0x020) != 0 {
        if let Some(y_arr) = scan_ok
            .and_then(|o| get_prop(scope, o, "y"))
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        {
            for i in 0..y_arr.length() {
                if let Some(nid_v) = y_arr.get_index(scope, i) {
                    let w = nid_v
                        .int32_value(scope)
                        .map(|id| wrap_nid_fast(scope, global, id))
                        .unwrap_or_else(|| wrap_node(scope, global, nid_v));
                    if let Ok(st_el) = Local::<v8::Object>::try_from(w) {
                        crate::webidl::cssom::cssom_sheets::detach_style_sheet_obj(scope, global, st_el);
                    }
                }
            }
        }
    }
    if this_kind == ELEM_KIND_STYLE {
        crate::webidl::cssom::cssom_sheets::detach_style_sheet_obj(scope, global, this);
    }
    rv.set(c_v);
});

webidl_cb!(pub(crate) fn cb_node_replace_child(scope, global, args, mut rv) -> Option<()> {
    let (new_c, old_c) = req_replace_child_args(scope, global, &args)?;
    let new_v: Local<v8::Value> = new_c.into();
    let old_v: Local<v8::Value> = old_c.into();
    let this = args.this();
    let sr_arr = sr_slot_arr(scope, global);
    let ep = sr_arr
        .and_then(|a| a.get_index(scope, 3))
        .filter(|v| v.is_object());
    let this_is_elem = ep.is_some_and(|p| has_proto_fast(scope, this, p));
    if !check_can_have_children(scope, this, this_is_elem, "replaceChild") {
        return None;
    }
    if !check_pre_insert_valid(
        scope,
        global,
        this,
        new_c,
        Some(old_c),
        this_is_elem,
        true,
        "replaceChild",
    ) {
        return None;
    }
    if new_c.strict_equals(old_c.into()) {
        super::treewalker_api::pre_remove_node_iterators(scope, global, old_c);
        if super::selection_text::has_live_ranges(scope, global) {
            let idx = super::range::rng_node_index(scope, global, old_c);
            super::selection_text::adjust_ranges_for_pre_remove(
                scope,
                global,
                this,
                old_c,
                Some(idx),
            );
            super::selection_text::adjust_ranges_for_insert(scope, global, this, idx, 1);
        }
        rv.set(old_v);
        return None;
    }
    let new_is_elem = ep.is_some_and(|p| has_proto_fast(scope, new_c, p));
    if is_unwrappable_fragment(scope, global, new_c, new_is_elem) {
        let kids = get_prop(scope, new_c, "childNodes")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .map(|cn| collect_array_like(scope, cn))
            .unwrap_or_default();
        let ref_after = get_prop(scope, old_c, "nextSibling")
            .filter(|v| v.is_object() && !v.is_null())
            .unwrap_or_else(|| v8::null(scope).into());
        // Remove old_c first so Document root replacement with a fragment succeeds.
        call_method(scope, this, "removeChild", &[old_v])?;
        for k in kids {
            call_method(scope, this, "insertBefore", &[k.into(), ref_after])?;
        }
        rv.set(old_v);
        return None;
    }
    if !nid_val(scope, this).is_number() && is_iframe_doc_obj(scope, this) {
        if !detach_iframe_doc_child(scope, this, old_c) {
            throw_dom_in_node_realm(
                scope,
                this,
                "Failed to execute 'replaceChild' on 'Node': The node is not a child of this node.",
                "NotFoundError",
            );
            return None;
        }
        attach_iframe_doc_child(scope, global, this, new_c);
        rv.set(old_v);
        return None;
    }
    let nnid = nid_val(scope, new_c);
    let onid = nid_val(scope, old_c);
    super::treewalker_api::pre_remove_node_iterators(scope, global, old_c);
    if super::selection_text::has_live_ranges(scope, global) {
        let old_p_opt = parent_obj_for_range(scope, global, nnid, new_c);
        let mut target_idx = super::range::rng_node_index(scope, global, old_c);
        if let Some(old_p) = old_p_opt {
            let old_idx = super::range::rng_node_index(scope, global, new_c);
            super::selection_text::adjust_ranges_for_pre_remove(
                scope,
                global,
                old_p,
                new_c,
                Some(old_idx),
            );
            if old_p.strict_equals(this.into()) && old_idx < target_idx {
                target_idx -= 1;
            }
        }
        super::selection_text::adjust_ranges_for_pre_remove(
            scope,
            global,
            this,
            old_c,
            Some(target_idx),
        );
        super::selection_text::adjust_ranges_for_insert(scope, global, this, target_idx, 1);
    }
    note_cross_doc_move_before_reparent(scope, global, this, new_c);
    let hint = nnid.int32_value(scope).map(|id| (id, new_c));
    let in_scan = super::dom_tokens_life::run_scan_op(scope, global, 1, nnid, onid, true, hint)?;
    let skip_p: Local<v8::Value> = v8::Integer::new(scope, -1).into();
    let out_scan = super::dom_tokens_life::run_scan_op(scope, global, 2, onid, skip_p, true, None)?;
    let out_ok = Local::<v8::Object>::try_from(out_scan).ok().filter(|o| {
        scan_bits_of(scope, *o).is_some() || get_prop(scope, *o, "e").is_some_and(|e| e.is_array())
    });
    if let Some(sc) = out_ok {
        let _ = priv_call(scope, global, b"diting#g:pruneRemovedFrames", &[sc.into()]);
    }
    let out_arg: Local<v8::Value> = out_ok
        .map(|s| s.into())
        .unwrap_or_else(|| v8::null(scope).into());
    let _ = call_global(
        scope,
        global,
        "__disconnectCustomElementsIn",
        &[old_v, out_arg],
    );
    if let Some(sc) = out_ok {
        if let Some(nd) = get_prop(scope, sc, "nd") {
            let _ = call_global(scope, global, "_namedDelta", &[nd]);
        }
    }
    if get_prop(scope, global, "__moCount").is_some_and(|v| v.boolean_value(scope)) {
        let added = v8::Array::new(scope, 1);
        added.set_index(scope, 0, nnid);
        let removed = v8::Array::new(scope, 1);
        removed.set_index(scope, 0, onid);
        let nl: Local<v8::Value> = v8::null(scope).into();
        let prev_nid = get_prop(scope, new_c, "previousSibling")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .map(|o| nid_val(scope, o))
            .unwrap_or(nl);
        let next_nid = get_prop(scope, new_c, "nextSibling")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .map(|o| nid_val(scope, o))
            .unwrap_or(nl);
        let cl = v8_str(scope, "childList");
        let pnid = nid_val(scope, this);
        let _ = call_global(
            scope,
            global,
            "__notifyMutation",
            &[
                cl.into(),
                pnid,
                added.into(),
                removed.into(),
                nl,
                nl,
                prev_nid,
                next_nid,
            ],
        );
    }
    if this_is_elem {
        notify_element_children_changed(scope, global, this);
    }
    post_insert_scan_reactions_ex(scope, global, sr_arr, new_v, in_scan, new_is_elem);
    if is_style_elem_fast(scope, global, old_c) {
        crate::webidl::cssom::cssom_sheets::detach_style_sheet_obj(scope, global, old_c);
    }
    crate::webidl::html::html_dialog::on_dialog_removed_subtree(scope, global);
    if scan_has_bit(scope, in_scan, 0x800) || scan_has_bit(scope, out_scan, 0x800) {
        crate::webidl::html::html_controls_sel::maybe_ask_select_reset(scope, global, this, Some(new_c));
    }
    if scan_has_bit(scope, in_scan, 0x1000) || scan_has_bit(scope, out_scan, 0x1000) {
        sync_doc_base_uri(scope, global);
    }
    if scan_has_bit(scope, out_scan, 0x2000) {
        crate::webidl::cssom::css_state::clear_modal_if_dialog(scope, global, old_c);
    }
    if scan_has_bit(scope, out_scan, 0x4000) {
        crate::webidl::cssom::css_state::on_link_removed(scope, global, old_c);
    }
    rv.set(old_v);
});

webidl_cb!(pub(crate) fn cb_node_insert_before(scope, args, mut rv) {
    node_insert_before_direct(scope, &args, &mut rv);
});

#[inline]
pub(crate) fn node_insert_before_direct<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: &FunctionCallbackArguments<'s>,
    rv: &mut ReturnValue<v8::Value>,
) {
    let global = scope.get_current_context().global(scope);
    let Some((n_o, ref_opt)) = req_insert_before_args(scope, global, args) else {
        return;
    };
    let n_v: Local<v8::Value> = n_o.into();
    let batch = args.get(2);
    let this = args.this();
    let sr_arr = sr_slot_arr(scope, global);
    let ep = sr_arr
        .and_then(|a| a.get_index(scope, 3))
        .filter(|v| v.is_object());
    let this_is_elem = ep.is_some_and(|p| has_proto_fast(scope, this, p));
    if !check_can_have_children(scope, this, this_is_elem, "insertBefore") {
        return;
    }
    if !check_pre_insert_valid(
        scope,
        global,
        this,
        n_o,
        ref_opt,
        this_is_elem,
        false,
        "insertBefore",
    ) {
        return;
    }
    let ref_eff = match ref_opt {
        Some(ref_o) if n_o.strict_equals(ref_o.into()) => {
            get_prop(scope, n_o, "nextSibling").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        }
        other => other,
    };
    let Some(ref_o) = ref_eff else {
        if call_method(scope, this, "appendChild", &[n_v, batch]).is_some() {
            rv.set(n_v);
        }
        return;
    };
    let n_is_elem = ep.is_some_and(|p| has_proto_fast(scope, n_o, p));
    if !nid_val(scope, this).is_number() && is_iframe_doc_obj(scope, this) {
        attach_iframe_doc_node_or_frag(scope, global, this, n_o, n_is_elem);
        rv.set(n_v);
        return;
    }
    if is_unwrappable_fragment(scope, global, n_o, n_is_elem) {
        let kids = get_prop(scope, n_o, "childNodes")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .map(|cn| collect_array_like(scope, cn))
            .unwrap_or_default();
        for &k in &kids {
            if !check_pre_insert_valid(
                scope,
                global,
                this,
                k,
                Some(ref_o),
                this_is_elem,
                false,
                "insertBefore",
            ) {
                return;
            }
        }
        if this_is_elem {
            maybe_mark_parser_script_started_before_mutation(scope, global, this);
        }
        let rnid = nid_val(scope, ref_o);
        let mut inserted: Vec<(Local<'_, v8::Value>, Local<'_, v8::Value>, bool)> =
            Vec::with_capacity(kids.len());
        for &k in &kids {
            let k_is_elem = ep.is_some_and(|p| has_proto_fast(scope, k, p));
            let knid = nid_val(scope, k);
            note_cross_doc_move_before_reparent(scope, global, this, k);
            pre_remove_for_move_or_insert(scope, global, this, k, knid, Some(ref_o));
            let hint = knid.int32_value(scope).map(|id| (id, k));
            let Some(scan_v) =
                super::dom_tokens_life::run_scan_op(scope, global, 1, knid, rnid, true, hint)
            else {
                return;
            };
            inserted.push((k.into(), scan_v, k_is_elem));
        }
        notify_frag_insert(scope, global, this, Some(n_o), &kids);
        if this_is_elem {
            notify_element_children_changed(scope, global, this);
        }
        super::domcore_move_before::finish_fragment_insert_reactions(
            scope, global, sr_arr, this, inserted,
        );
        rv.set(n_v);
        return;
    }
    let nnid = nid_val(scope, n_o);
    let rnid = nid_val(scope, ref_o);
    if super::selection_text::has_live_ranges(scope, global) {
        let old_p_opt = parent_obj_for_range(scope, global, nnid, n_o);
        let this_has_ranges = nid_i32(scope, this)
            .is_some_and(|pid| super::selection_text::has_live_ranges_for_nid(scope, global, pid));
        if old_p_opt.is_some() || this_has_ranges {
            let mut ins_idx = if this_has_ranges {
                super::range::rng_node_index(scope, global, ref_o)
            } else {
                0
            };
            if let Some(old_p) = old_p_opt {
                let old_idx = super::range::rng_node_index(scope, global, n_o);
                super::selection_text::adjust_ranges_for_pre_remove(
                    scope,
                    global,
                    old_p,
                    n_o,
                    Some(old_idx),
                );
                if this_has_ranges && old_p.strict_equals(this.into()) && old_idx < ins_idx {
                    ins_idx -= 1;
                }
            }
            if this_has_ranges {
                super::selection_text::adjust_ranges_for_insert(scope, global, this, ins_idx, 1);
            }
        }
    }
    if this_is_elem {
        maybe_mark_parser_script_started_before_mutation(scope, global, this);
    }
    note_cross_doc_move_before_reparent(scope, global, this, n_o);
    let (Some(nnid_i), Some(rnid_i)) = (nnid.int32_value(scope), rnid.int32_value(scope)) else {
        return;
    };
    let is_batch = batch.boolean_value(scope);
    let Some(Some(payload)) = super::dom_tokens_life::run_scan_op_native(
        scope,
        global,
        1,
        nnid_i,
        rnid_i,
        is_batch,
        Some((nnid_i, n_o)),
    ) else {
        return;
    };
    if this_is_elem {
        notify_element_children_changed(scope, global, this);
    }
    finish_single_insert_native(scope, global, sr_arr, this, n_o, n_is_elem, &payload, 1);
    rv.set(n_v);
}

webidl_cb!(pub(crate) fn cb_node_contains(scope, args, mut rv) {
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    let Ok(o_opt) = opt_dom_node_arg(scope, global, &args, 0, "Node", "contains", true) else {
        return;
    };
    let Some(o) = o_opt else {
        rv.set_bool(false);
        return;
    };
    let o_v: Local<v8::Value> = o.into();
    if o_v.strict_equals(this.into()) {
        rv.set_bool(true);
        return;
    }
    if is_iframe_doc_obj(scope, this) {
        if get_prop(scope, this, "_doctype").is_some_and(|d| d.strict_equals(o_v)) {
            rv.set_bool(true);
            return;
        }
        let hit = get_prop(scope, this, "_root")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .is_some_and(|root| {
                root.strict_equals(o_v)
                    || call_method(scope, root, "contains", &[o_v])
                        .is_some_and(|v| v.boolean_value(scope))
            });
        rv.set_bool(hit);
        return;
    }
    let a1 = nid_val(scope, this);
    let a2 = nid_val(scope, o);
    if let (Some(n1), Some(n2)) = (
        a1.int32_value(scope).filter(|&n| n >= 0),
        a2.int32_value(scope).filter(|&n| n >= 0),
    ) {
        let found = crate::dom_direct::with_dom_tree_ref(scope, |h| host_walk_up(h, n2, n1) == n1)
            .unwrap_or(false);
        rv.set_bool(found);
        return;
    }
    if !crate::webidl::core::bootstrap::check_dom_numeric_arg_val(scope, a1) {
        return;
    }
    rv.set_bool(false);
});

webidl_cb!(pub(crate) fn cb_node_has_child_nodes(scope, args, mut rv) {
    if is_iframe_doc_obj(scope, args.this()) {
        let has = get_prop(scope, args.this(), "_root")
            .is_some_and(|v| v.is_object() && !v.is_null())
            || get_prop(scope, args.this(), "_doctype")
                .is_some_and(|v| v.is_object() && !v.is_null());
        rv.set_bool(has);
        return;
    }
    let a1 = nid_val(scope, args.this());
    if let Some(nid) = a1.int32_value(scope).filter(|&n| n >= 0) {
        let has = crate::dom_direct::with_dom_tree_ref(scope, |h| h.first_child(nid) >= 0).unwrap_or(false);
        rv.set_bool(has);
        return;
    }
    if !crate::webidl::core::bootstrap::check_dom_numeric_arg_val(scope, a1) {
        return;
    }
    rv.set_bool(false);
});

webidl_cb!(pub(crate) fn cb_node_clone_node(scope, args, mut rv) -> Option<()> {
    let this = args.this();
    let deep = args.get(0).boolean_value(scope);
    let global = scope.get_current_context().global(scope);
    let t = get_prop(scope, this, "nodeType")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if t == 10 {
        let nm = get_prop(scope, this, "name").unwrap_or_else(|| v8_str(scope, "").into());
        let pb = get_prop(scope, this, "publicId").unwrap_or_else(|| v8_str(scope, "").into());
        let sy = get_prop(scope, this, "systemId").unwrap_or_else(|| v8_str(scope, "").into());
        let owner_doc = get_prop(scope, this, "ownerDocument")
            .filter(|v| v.is_object() && !v.is_null())
            .or_else(|| get_prop(scope, global, "document"))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
        if let Some(dt) = owner_doc
            .and_then(|d| get_prop(scope, d, "implementation"))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|imp| call_method(scope, imp, "createDocumentType", &[nm, pb, sy]))
        {
            rv.set(dt);
            return None;
        }
    }
    if t == 1 {
        let a1 = nid_val(scope, this);
        if !crate::webidl::core::bootstrap::check_dom_numeric_arg_val(scope, a1) {
            return None;
        }
        let nid_i = a1.int32_value(scope).unwrap_or(-1);
        let cn_nid = crate::dom_core::with_dom_core_and_tree(scope, |c, dom| c.clone_node(dom, nid_i, deep))?;
        let c = wrap_nid_fast(scope, global, cn_nid);
        if c.boolean_value(scope) {
            if let Ok(dst_o) = Local::<v8::Object>::try_from(c) {
                if is_script_elem_fast(scope, global, this) {
                    maybe_mark_parser_script_started_before_mutation(scope, global, this);
                    if get_prop(scope, this, "_ditingScriptStarted")
                        .is_some_and(|v| v.boolean_value(scope))
                    {
                        let tr = v8::Boolean::new(scope, true);
                        crate::webidl::fetch::blob_form::set_prop(
                            scope,
                            dst_o,
                            "_ditingScriptStarted",
                            tr.into(),
                        );
                        if let Some(dnid_i) = nid_i32(scope, dst_o) {
                            let _ = crate::dom_core::with_dom_core_and_tree(scope, |c, dom| {
                                c.mark_script_started(dom, dnid_i)
                            });
                        }
                    }
                }
                if deep {
                    preserve_cdata_wrappers_in_clone(scope, global, this, dst_o);
                }
                let main_doc = get_prop(scope, global, "document");
                if let Some(src_doc) = get_prop(scope, this, "ownerDocument")
                    .filter(|v| v.is_object() && !v.is_null())
                    .filter(|v| !main_doc.is_some_and(|md| v.strict_equals(md)))
                {
                    let mut stk = vec![dst_o];
                    while let Some(cur) = stk.pop() {
                        crate::webidl::core::v8_util::owner_doc_set(scope, global, cur.into(), src_doc);
                        if deep {
                            if let Some(cn) = get_prop(scope, cur, "childNodes")
                                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                            {
                                for ch in collect_array_like(scope, cn) {
                                    stk.push(ch);
                                }
                            }
                        }
                    }
                }
            }
            let bt = v8::Boolean::new(scope, true);
            let _ = call_global(scope, global, "__upgradeCustomElementsIn", &[c, bt.into()]);
        }
        rv.set(c);
        return None;
    }
    let root_v = call_global(scope, global, "_shallowCloneNode", &[this.into()])?;
    if !deep || !root_v.boolean_value(scope) {
        rv.set(root_v);
        return None;
    }
    let Ok(root_o) = Local::<v8::Object>::try_from(root_v) else {
        rv.set(root_v);
        return None;
    };
    let mut stack: Vec<(Local<v8::Object>, Local<v8::Object>)> = vec![(this, root_o)];
    while let Some((src, dst)) = stack.pop() {
        let src_tpl = get_prop(scope, src, "localName")
            .and_then(|v| v.to_string(scope))
            .is_some_and(|s| s.to_rust_string_lossy(scope) == "template");
        let dst_tpl = get_prop(scope, dst, "localName")
            .and_then(|v| v.to_string(scope))
            .is_some_and(|s| s.to_rust_string_lossy(scope) == "template");
        if src_tpl && dst_tpl {
            if let (Some(sc), Some(dc)) = (
                get_prop(scope, src, "content").and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                get_prop(scope, dst, "content").and_then(|v| Local::<v8::Object>::try_from(v).ok()),
            ) {
                if let Some(tk) = get_prop(scope, sc, "childNodes")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    for kid in collect_array_like(scope, tk) {
                        if let Some(co) =
                            call_global(scope, global, "_shallowCloneNode", &[kid.into()])
                                .filter(|v| v.boolean_value(scope))
                                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        {
                            let _ = call_method(scope, dc, "appendChild", &[co.into()]);
                            stack.push((kid, co));
                        }
                    }
                }
            }
        }
        if let Some(kids) =
            get_prop(scope, src, "childNodes").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            for kid in collect_array_like(scope, kids) {
                if let Some(co) = call_global(scope, global, "_shallowCloneNode", &[kid.into()])
                    .filter(|v| v.boolean_value(scope))
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let _ = call_method(scope, dst, "appendChild", &[co.into()]);
                    stack.push((kid, co));
                }
            }
        }
    }
    rv.set(root_o.into());
});

fn node_root_f64<'s>(scope: &mut v8::PinScope<'s, '_>, nv: Local<'s, v8::Value>) -> Option<f64> {
    if let Some(id) = nv.int32_value(scope).filter(|&x| x >= 0) {
        if let Some(r) = crate::dom_direct::with_dom_tree_ref(scope, |h| h.node_root(id) as f64) {
            return Some(r);
        }
    }
    if !crate::webidl::core::bootstrap::check_dom_numeric_arg_val(scope, nv) {
        return None;
    }
    Some(nv.number_value(scope).unwrap_or(f64::NAN))
}

webidl_cb!(pub(crate) fn cb_node_compare_doc_pos(scope, global, args, mut rv) -> Option<()> {
    let other = req_dom_node_arg(scope, global, &args, 0, "Node", "compareDocumentPosition")?;
    let other_v: Local<v8::Value> = other.into();
    let this = args.this();
    let n1 = nid_val(scope, this);
    let n2 = nid_val(scope, other);
    if n1.strict_equals(n2) {
        rv.set_int32(0);
        return None;
    }
    let (Some(r1), Some(r2)) = (node_root_f64(scope, n1), node_root_f64(scope, n2)) else {
        return None;
    };
    if r1 != r2 {
        let f1 = n1.number_value(scope).unwrap_or(0.0);
        let f2 = n2.number_value(scope).unwrap_or(0.0);
        let dir = if f1 < f2 { 4 } else { 2 };
        rv.set_int32(1 | 32 | dir);
        return None;
    }
    if call_method(scope, this, "contains", &[other_v]).is_some_and(|v| v.boolean_value(scope)) {
        rv.set_int32(16 | 4);
        return None;
    }
    if get_prop(scope, other, "contains").is_some_and(|v| v.is_function())
        && call_method(scope, other, "contains", &[this.into()])
            .is_some_and(|v| v.boolean_value(scope))
    {
        rv.set_int32(8 | 2);
        return None;
    }
    if !crate::webidl::core::bootstrap::check_dom_numeric_arg_val(scope, n1)
        || !crate::webidl::core::bootstrap::check_dom_numeric_arg_val(scope, n2)
    {
        return None;
    }
    let i1 = n1.int32_value(scope).unwrap_or(0);
    let i2 = n2.int32_value(scope).unwrap_or(0);
    let ord = crate::dom_direct::with_dom_tree_ref(scope, |h| h.compare_order(i1, i2))?;
    rv.set_int32(if ord < 0 { 4 } else { 2 });
});

fn preserve_cdata_wrappers_in_clone(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    src_root: Local<'_, v8::Object>,
    dst_root: Local<'_, v8::Object>,
) {
    let Some(cdata_set) = priv_get(scope, global, b"diting#g:cdataNids")
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
    else {
        return;
    };
    if cdata_set.size() == 0 {
        return;
    }
    let mut stack: Vec<(Local<v8::Object>, Local<v8::Object>)> = vec![(src_root, dst_root)];
    while let Some((src, dst)) = stack.pop() {
        let (Some(sk), Some(dk)) = (
            get_prop(scope, src, "childNodes").and_then(|v| Local::<v8::Object>::try_from(v).ok()),
            get_prop(scope, dst, "childNodes").and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        ) else {
            continue;
        };
        let s_list = collect_array_like(scope, sk);
        let d_list = collect_array_like(scope, dk);
        for (sc, dc) in s_list.into_iter().zip(d_list) {
            let s_nid = nid_val(scope, sc);
            if cdata_set.has(scope, s_nid).unwrap_or(false) {
                let d_nid = nid_val(scope, dc);
                if let Some(d_nid_i) = d_nid.int32_value(scope) {
                    if let Some(cd) = super::dom_wrap_sel::mint_cdata(scope, global, d_nid_i) {
                        crate::dom_wrapper::wrapper_birth(scope, d_nid_i, cd);
                        let _ = cdata_set.add(scope, d_nid);
                    }
                }
            } else if get_prop(scope, sc, "nodeType").and_then(|v| v.int32_value(scope)) == Some(1)
            {
                stack.push((sc, dc));
            }
        }
    }
}
