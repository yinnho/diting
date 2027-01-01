//! `Node` query and cloning callbacks (`contains`, `hasChildNodes`, `cloneNode`,
//! `compareDocumentPosition`) split out of [`super::domcore_node_tree`].

use crate::webidl::core::v8_util::{priv_get, webidl_cb};
use v8::Local;

use super::dom_wrap_sel::wrap_nid_fast;
use super::domcore_move_before::{opt_dom_node_arg, req_dom_node_arg};
use super::domcore_node::{
    is_script_elem_fast, maybe_mark_parser_script_started_before_mutation, nid_i32, nid_val,
};
use super::domcore_node_tree::{collect_array_like, host_walk_up, is_iframe_doc_obj};
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, v8_str};

webidl_cb!(pub(crate) fn cb_node_contains(scope, args, mut rv) {
    let raw_this = args.this();
    // fast-path: non-proxy packed DOM Nodes resolve directly in `DomTree`;
    // proxy/membrane/missing-arg/non-Node/iframe-document fallback runs below.
    if args.length() >= 1
        && let Some((n1, _)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(raw_this)
        && n1 >= 0
    {
        let a0 = args.get(0);
        if a0.is_null_or_undefined() {
            rv.set_bool(false);
            return;
        }
        if let Ok(o) = Local::<v8::Object>::try_from(a0)
            && let Some((n2, _)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(o)
            && n2 >= 0
        {
            let found = n1 == n2
                || crate::dom_wrapper::with_fast_dom_tree(scope, |h| host_walk_up(h, n2, n1) == n1)
                    .unwrap_or(false);
            rv.set_bool(found);
            return;
        }
    }
    let this = crate::webidl::core::dispatch::unwrap_membrane_only(scope, raw_this)
        .unwrap_or(raw_this);
    let global = scope.get_current_context().global(scope);
    let Ok(o_opt) = opt_dom_node_arg(scope, global, &args, 0, "Node", "contains", true) else {
        return;
    };
    let Some(o_raw) = o_opt else {
        rv.set_bool(false);
        return;
    };
    let o =
        crate::webidl::core::dispatch::unwrap_membrane_only(scope, o_raw).unwrap_or(o_raw);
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
    let raw_this = args.this();
    // fast-path: non-proxy packed DOM Node reads `first_child` directly in `DomTree`;
    // proxy/membrane/iframe-document fallback runs below.
    if let Some((nid, _)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(raw_this)
        && nid >= 0
    {
        let has = crate::dom_wrapper::with_fast_dom_tree(scope, |h| h.first_child(nid) >= 0)
            .unwrap_or(false);
        rv.set_bool(has);
        return;
    }
    let this = crate::webidl::core::dispatch::unwrap_membrane_only(scope, raw_this)
        .unwrap_or(raw_this);
    if is_iframe_doc_obj(scope, this) {
        let has = get_prop(scope, this, "_root")
            .is_some_and(|v| v.is_object() && !v.is_null())
            || get_prop(scope, this, "_doctype")
                .is_some_and(|v| v.is_object() && !v.is_null());
        rv.set_bool(has);
        return;
    }
    let a1 = nid_val(scope, this);
    if let Some(nid) = a1.int32_value(scope).filter(|&n| n >= 0) {
        let has = crate::dom_direct::with_dom_tree_ref(scope, |h| h.first_child(nid) >= 0)
            .unwrap_or(false);
        rv.set_bool(has);
        return;
    }
    if !crate::webidl::core::bootstrap::check_dom_numeric_arg_val(scope, a1) {
        return;
    }
    rv.set_bool(false);
});

fn resolve_clone_source_doc<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    nid_i: i32,
) -> (Option<Local<'s, v8::Object>>, u32, bool) {
    let fstate = crate::dom_wrapper::cached_realm_doc_flags(scope).map(|(f, _)| i32::from(f));
    if fstate == Some(0) {
        return (None, 0, false);
    }
    let direct_od = crate::webidl::core::v8_util::owner_doc_get(scope, this.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let src_doc_opt = if let Some(od) = direct_od {
        let is_main = crate::dom_wrapper::cached_main_doc_fast(scope)
            .map(Local::<v8::Value>::from)
            .or_else(|| get_prop(scope, global, "document"))
            .is_some_and(|md| od.strict_equals(md));
        (!is_main).then_some(od)
    } else {
        let fast_res = if nid_i >= 0 {
            crate::dom_wrapper::iframe_fast_resolve_owner_doc(scope, nid_i, fstate)
        } else {
            crate::dom_wrapper::FastOwnerDocResult::Unavailable
        };
        match fast_res {
            crate::dom_wrapper::FastOwnerDocResult::MainDoc => None,
            crate::dom_wrapper::FastOwnerDocResult::ForeignDoc(doc) => Some(doc),
            crate::dom_wrapper::FastOwnerDocResult::Slow { .. }
            | crate::dom_wrapper::FastOwnerDocResult::Unavailable => {
                let main_doc = crate::dom_wrapper::cached_main_doc_fast(scope)
                    .map(Local::<v8::Value>::from)
                    .or_else(|| get_prop(scope, global, "document"));
                get_prop(scope, this, "ownerDocument")
                    .filter(|v| v.is_object() && !v.is_null())
                    .filter(|v| !main_doc.is_some_and(|md| v.strict_equals(md)))
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            }
        }
    };
    let Some(d) = src_doc_opt else {
        return (None, 0, false);
    };
    let direct_rid = crate::dom_wrapper::iframe_fast_doc_realm_id(scope, d)
        .filter(|&r| r != 0)
        .unwrap_or_else(|| crate::webidl::iframe::iframe_proto::doc_realm_id(scope, d));
    if direct_rid != 0 {
        let is_fast_od = matches!(fstate, Some(1 | 2))
            && crate::dom_wrapper::iframe_fast_doc_for_rid(scope, direct_rid)
                .is_some_and(|fd| fd.strict_equals(d.into()));
        return (Some(d), direct_rid, is_fast_od);
    }
    let tpl_rid = get_prop(scope, d, "_templateParentDoc")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .map(|pd| {
            crate::dom_wrapper::iframe_fast_doc_realm_id(scope, pd)
                .filter(|&r| r != 0)
                .unwrap_or_else(|| crate::webidl::iframe::iframe_proto::doc_realm_id(scope, pd))
        })
        .unwrap_or(0);
    let rid = if tpl_rid != 0 {
        tpl_rid
    } else if nid_i >= 0 {
        crate::dom_wrapper::node_creation_realm(scope, nid_i)
    } else {
        0
    };
    (Some(d), rid, false)
}

webidl_cb!(pub(crate) fn cb_node_clone_node(scope, args, mut rv) -> Option<()> {
    let this = args.this();
    let deep = args.get(0).boolean_value(scope);
    let global = scope.get_current_context().global(scope);
    // fast-path: decode native Node nid + brand from packed internal fields;
    // proxy/non-native fallback below reads JS `nodeType` and `nid_val`.
    let (fast_nid_opt, fast_brand, t) =
        if let Some((nid_i, brand)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(this) {
            let nt = if (brand & crate::dom_wrapper::DOM_BRAND_ELEMENT) != 0 {
                1
            } else if (brand & crate::dom_wrapper::DOM_BRAND_CDATA) != 0 {
                4
            } else if (brand & crate::dom_wrapper::DOM_BRAND_TEXT) != 0 {
                3
            } else if (brand & crate::dom_wrapper::DOM_BRAND_COMMENT) != 0 {
                8
            } else if (brand & crate::dom_wrapper::DOM_BRAND_FRAGMENT) != 0 {
                11
            } else if (brand & crate::dom_wrapper::DOM_BRAND_DOCUMENT) != 0 {
                9
            } else {
                get_prop(scope, this, "nodeType")
                    .and_then(|v| v.int32_value(scope))
                    .unwrap_or(0)
            };
            (Some(nid_i), brand, nt)
        } else {
            let nt = get_prop(scope, this, "nodeType")
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(0);
            (None, 0, nt)
        };
    if t == 2 {
        let name_v = get_prop(scope, this, "name").unwrap_or_else(|| v8_str(scope, "").into());
        let val_v = get_prop(scope, this, "value").unwrap_or_else(|| v8_str(scope, "").into());
        let ns_v = get_prop(scope, this, "namespaceURI").unwrap_or_else(|| v8::null(scope).into());
        let pfx_v = get_prop(scope, this, "prefix").unwrap_or_else(|| v8::null(scope).into());
        if let Some(attr) = crate::webidl::core::v8_util::priv_call(
            scope,
            global,
            b"diting#g:mkAttr",
            &[name_v, val_v, ns_v, pfx_v],
        ) {
            if let Some(od) = get_prop(scope, this, "ownerDocument")
                .filter(|v| v.is_object() && !v.is_null())
            {
                crate::webidl::core::v8_util::owner_doc_set(scope, global, attr, od);
            }
            rv.set(attr);
            return None;
        }
    }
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
    let is_fast_dom_type = match t {
        1 | 3 | 8 => true,
        11 => {
            (fast_brand & crate::dom_wrapper::DOM_BRAND_SHADOW_ROOT) == 0
                && !super::domcore_node::is_native_shadow_root(scope, global, this.into())
        }
        _ => false,
    };
    let fast_nid = if !is_fast_dom_type {
        None
    } else if let Some(n) = fast_nid_opt {
        Some(n)
    } else {
        let a1 = nid_val(scope, this);
        if t == 1 {
            if !crate::webidl::core::bootstrap::check_dom_numeric_arg_val(scope, a1) {
                return None;
            }
            Some(a1.int32_value(scope).unwrap_or(-1))
        } else if !a1.is_null_or_undefined() {
            if !crate::webidl::core::bootstrap::check_dom_numeric_arg_val(scope, a1) {
                return None;
            }
            a1.int32_value(scope).filter(|&n| n >= 0)
        } else {
            None
        }
    };
    if let Some(nid_i) = fast_nid {
        let scan_ce = (t == 1 || (t == 11 && deep)) && super::domcore_scan::ce_ever_fast(scope, global);
        let check_is = scan_ce && super::custom_elements_core::ce_extends_ever(scope, global);
        let (cn_nid, ce_nids) = crate::dom_wrapper::with_fast_dom_core_tree(scope, |c, dom, _| {
            let cn = c.clone_node(dom, nid_i, deep);
            if cn < 0 {
                return (-1, Vec::new());
            }
            let ce_nids = if scan_ce {
                super::custom_elements_core::ce_collect_candidate_nids_in_dom(
                    dom,
                    c,
                    diting_dom::NodeId::new(cn as u32),
                    t == 1,
                    check_is,
                    true,
                )
            } else {
                Vec::new()
            };
            (cn, ce_nids)
        })
        .or_else(|| {
            let cn = crate::dom_core::with_dom_core_and_tree(scope, |c, dom| {
                c.clone_node(dom, nid_i, deep)
            })?;
            Some((cn, Vec::new()))
        })?;
        if cn_nid >= 0 || t == 1 {
            let (src_doc_opt, target_rid, fast_od) = if cn_nid >= 0 {
                resolve_clone_source_doc(scope, global, this, nid_i)
            } else {
                (None, 0, false)
            };
            if target_rid != 0 && cn_nid >= 0 {
                // O(1) root creation-realm stamp: lazily wrapped descendants inherit
                // `target_rid` prototype & `ownerDocument` with ZERO eager wrapper
                // materialization or `childNodes` walks!
                crate::dom_wrapper::stamp_subtree_creation_realm(scope, cn_nid, target_rid, true);
            }
            let c = if matches!(t, 3 | 8 | 11) && cn_nid >= 0 {
                super::domcore_sub::wrap_cloned_frag_or_leaf(
                    scope,
                    global,
                    src_doc_opt,
                    target_rid,
                    cn_nid,
                    t,
                )
            } else {
                wrap_nid_fast(scope, global, cn_nid)
            };
            if c.boolean_value(scope) {
                if let Ok(dst_o) = Local::<v8::Object>::try_from(c) {
                    if t == 1 && is_script_elem_fast(scope, global, this) {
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
                    if deep && crate::dom_wrapper::has_cdata_present(scope) {
                        preserve_cdata_wrappers_in_clone(scope, global, this, dst_o);
                    }
                    if let Some(src_doc) = src_doc_opt {
                        if fast_od {
                            crate::webidl::core::v8_util::priv_set(
                                scope,
                                dst_o,
                                crate::webidl::core::v8_util::PRIV_OWNER_DOC,
                                src_doc.into(),
                            );
                        } else {
                            crate::webidl::core::v8_util::owner_doc_set(
                                scope,
                                global,
                                dst_o.into(),
                                src_doc.into(),
                            );
                        }
                        if target_rid == 0
                            && let Some(win) = get_prop(scope, src_doc, "_win")
                                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        {
                            crate::webidl::iframe::iframe_proto::reproto_host_obj_to_iframe(
                                scope, global, win, dst_o,
                            );
                        }
                    }
                }
                if !ce_nids.is_empty() {
                    if let Some(src_doc) = src_doc_opt {
                        let reg_opt = super::custom_elements_core::fast_prop(
                            scope,
                            src_doc,
                            b"_customElementRegistry",
                        )
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
                        if reg_opt.is_some()
                            || super::custom_elements_core::ce_binds_active_fast(scope)
                        {
                            super::custom_elements_core::upgrade_ce_nids_direct(
                                scope,
                                global,
                                &ce_nids,
                                reg_opt,
                                (!fast_od).then_some(src_doc.into()),
                                true,
                            );
                        }
                    } else {
                        let reg_opt = super::custom_elements_core::fast_prop(
                            scope,
                            global,
                            b"customElements",
                        )
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
                        super::custom_elements_core::upgrade_ce_nids_direct(
                            scope, global, &ce_nids, reg_opt, None, true,
                        );
                    }
                }
            }
            rv.set(c);
            return None;
        }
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
        if src_tpl && dst_tpl
            && let (Some(sc), Some(dc)) = (
                get_prop(scope, src, "content").and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                get_prop(scope, dst, "content").and_then(|v| Local::<v8::Object>::try_from(v).ok()),
            )
                && let Some(tk) = get_prop(scope, sc, "childNodes")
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
    if let Some(id) = nv.int32_value(scope).filter(|&x| x >= 0)
        && let Some(r) = crate::dom_direct::with_dom_tree_ref(scope, |h| h.node_root(id) as f64)
    {
        return Some(r);
    }
    if !crate::webidl::core::bootstrap::check_dom_numeric_arg_val(scope, nv) {
        return None;
    }
    Some(nv.number_value(scope).unwrap_or(f64::NAN))
}

webidl_cb!(pub(crate) fn cb_node_compare_doc_pos(scope, global, args, mut rv) -> Option<()> {
    let this = args.this();
    // fast-path: both receiver and argument are non-proxy packed DOM Nodes;
    // computes root, containment, and tree order in ONE `DomTree` borrow without
    // JS `contains()` dispatch. Proxy/non-Node/iframe-doc fallback runs below.
    if args.length() >= 1
        && let Ok(other_o) = Local::<v8::Object>::try_from(args.get(0))
        && let (Some((n1, _)), Some((n2, _))) = (
            crate::dom_wrapper::dom_node_nid_and_brand_fast(this),
            crate::dom_wrapper::dom_node_nid_and_brand_fast(other_o),
        )
        && n1 >= 0
        && n2 >= 0
    {
        if n1 == n2 {
            rv.set_int32(0);
            return None;
        }
        let has_if = crate::dom_wrapper::has_child_iframes(scope);
        if let Some(Some(mask)) = crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
            let (r1, r2) = (h.node_root(n1), h.node_root(n2));
            if r1 == r2 {
                if host_walk_up(h, n2, n1) == n1 {
                    return Some(16 | 4);
                }
                if host_walk_up(h, n1, n2) == n2 {
                    return Some(8 | 2);
                }
                return Some(if h.compare_order(n1, n2) < 0 { 4 } else { 2 });
            }
            (!has_if).then_some(1 | 32 | if n1 < n2 { 4 } else { 2 })
        }) {
            rv.set_int32(mask);
            return None;
        }
    }
    let other = req_dom_node_arg(scope, global, &args, 0, "Node", "compareDocumentPosition")?;
    let other_v: Local<v8::Value> = other.into();
    if this.strict_equals(other_v) {
        rv.set_int32(0);
        return None;
    }
    let this_is_idoc = is_iframe_doc_obj(scope, this);
    let other_is_idoc = is_iframe_doc_obj(scope, other);
    if this_is_idoc || other_is_idoc {
        if this_is_idoc
            && call_method(scope, this, "contains", &[other_v])
                .is_some_and(|v| v.boolean_value(scope))
        {
            rv.set_int32(16 | 4);
            return None;
        }
        if other_is_idoc
            && call_method(scope, other, "contains", &[this.into()])
                .is_some_and(|v| v.boolean_value(scope))
        {
            rv.set_int32(8 | 2);
            return None;
        }
        rv.set_int32(1 | 32 | if this_is_idoc { 4 } else { 2 });
        return None;
    }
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
        // Two nodes whose Rust DomTree roots differ may still be siblings under
        // the same `_IframeDocument` (e.g. its `_doctype` and `_root` subtree).
        fn idoc_of<'s>(
            sc: &mut v8::PinScope<'s, '_>,
            node: Local<'_, v8::Object>,
        ) -> Option<Local<'s, v8::Object>> {
            let d = get_prop(sc, node, "ownerDocument")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
            if !is_iframe_doc_obj(sc, d) {
                return None;
            }
            call_method(sc, d, "contains", &[node.into()])
                .is_some_and(|v| v.boolean_value(sc))
                .then_some(d)
        }
        if let (Some(d1), Some(d2)) = (idoc_of(scope, this), idoc_of(scope, other))
            && d1.strict_equals(d2.into()) {
                let dt_opt = get_prop(scope, d1, "_doctype");
                if dt_opt.is_some_and(|dt| dt.strict_equals(this.into())) {
                    rv.set_int32(4);
                    return None;
                }
                if dt_opt.is_some_and(|dt| dt.strict_equals(other_v)) {
                    rv.set_int32(2);
                    return None;
                }
            }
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
                if let Some(d_nid_i) = d_nid.int32_value(scope)
                    && let Some(cd) = super::dom_wrap_sel::mint_cdata(scope, global, d_nid_i)
                {
                    crate::dom_wrapper::wrapper_birth(scope, d_nid_i, cd);
                    let _ = cdata_set.add(scope, d_nid);
                }
            } else if get_prop(scope, sc, "nodeType").and_then(|v| v.int32_value(scope)) == Some(1)
            {
                stack.push((sc, dc));
            }
        }
    }
}

// ---------- Pure-Rust Shadow DOM tree-scope & retarget queries --------------

#[inline]
pub(super) fn dom_tree_scope_root(
    rv: &diting_dom::DomReadView<'_>,
    mut cur: diting_dom::NodeId,
) -> diting_dom::NodeId {
    for _ in 0..4096 {
        if rv.shadow_host(cur).is_some() {
            return cur;
        }
        let Some(p) = rv.get(cur).and_then(|n| n.parent) else {
            return cur;
        };
        cur = p;
    }
    cur
}

#[inline]
pub(super) fn dom_can_access_sr(
    rv: &diting_dom::DomReadView<'_>,
    cur_nid: diting_dom::NodeId,
    sr_nid: diting_dom::NodeId,
) -> bool {
    let mut r = dom_tree_scope_root(rv, cur_nid);
    for _ in 0..256 {
        if r == sr_nid {
            return true;
        }
        let Some(host) = rv.shadow_host(r) else {
            return false;
        };
        r = dom_tree_scope_root(rv, host);
    }
    false
}

/// Pure-Rust `retarget_for_current` fast path for packed DOM targets.
/// Returns `Some(None)` when no retargeting is needed (`res == orig`),
/// `Some(Some(res_nid))` when retargeted to a host `NodeId`, or `None` when
/// the caller must fall back to proxy/JS `tree_scope_root_obj`.
pub(super) fn dom_retarget_nid_fast(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    orig_target: Local<'_, v8::Object>,
    current_target: Local<'_, v8::Object>,
) -> Option<Option<i32>> {
    // fast-path: returns `None` on proxy/non-packed objects so caller falls back to JS walk.
    let (orig_nid, _) = crate::dom_wrapper::dom_node_nid_and_brand_fast(orig_target)?;
    if orig_nid < 0 {
        return None;
    }
    let cur_nid_opt = if let Some((cn, _)) =
        crate::dom_wrapper::dom_node_nid_and_brand_fast(current_target)
        && cn >= 0
    {
        Some(diting_dom::NodeId::new(cn as u32))
    } else if current_target.strict_equals(global.into()) {
        None
    } else {
        return None;
    };
    let res_nid = crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
        let rv = h.0.read_view();
        let mut acc = [diting_dom::NodeId::new(0); 16];
        let mut acc_len = 0usize;
        let mut acc_overflow = false;
        if let Some(cn) = cur_nid_opt {
            let mut r = dom_tree_scope_root(&rv, cn);
            for _ in 0..256 {
                let Some(host) = rv.shadow_host(r) else { break };
                if acc_len < acc.len() {
                    acc[acc_len] = r;
                    acc_len += 1;
                } else {
                    acc_overflow = true;
                    break;
                }
                r = dom_tree_scope_root(&rv, host);
            }
        }
        let mut cand = diting_dom::NodeId::new(orig_nid as u32);
        for _ in 0..256 {
            let root = dom_tree_scope_root(&rv, cand);
            let Some(host) = rv.shadow_host(root) else {
                return cand.raw() as i32;
            };
            let can = if !acc_overflow {
                acc[..acc_len].contains(&root)
            } else {
                cur_nid_opt.is_some_and(|cn| dom_can_access_sr(&rv, cn, root))
            };
            if can {
                return cand.raw() as i32;
            }
            cand = host;
        }
        cand.raw() as i32
    })?;
    Some((res_nid != orig_nid).then_some(res_nid))
}

/// Pure-Rust `is_in_shadow_tree` fast path; returns `None` to fall back for proxies/non-packed.
pub(super) fn dom_is_in_shadow_tree_fast(
    scope: &v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
) -> Option<bool> {
    // fast-path: returns `None` on proxy/non-packed objects so caller falls back to JS walk.
    let (nid, _) = crate::dom_wrapper::dom_node_nid_and_brand_fast(obj)?;
    if nid < 0 {
        return None;
    }
    crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
        let rv = h.0.read_view();
        let root = dom_tree_scope_root(&rv, diting_dom::NodeId::new(nid as u32));
        rv.shadow_host(root).is_some()
    })
}

/// Pure-Rust `light_tree_contains` fast path; returns `None` to fall back for proxies/non-packed.
pub(super) fn dom_light_tree_contains_fast(
    scope: &v8::PinScope<'_, '_>,
    ancestor: Local<'_, v8::Object>,
    node: Local<'_, v8::Object>,
) -> Option<bool> {
    // fast-path: returns `None` on proxy/non-packed objects so caller falls back to JS walk.
    let (anc_nid, _) = crate::dom_wrapper::dom_node_nid_and_brand_fast(ancestor)?;
    let (node_nid, _) = crate::dom_wrapper::dom_node_nid_and_brand_fast(node)?;
    if anc_nid < 0 || node_nid < 0 {
        return None;
    }
    crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
        let rv = h.0.read_view();
        let anc = diting_dom::NodeId::new(anc_nid as u32);
        let mut cur = Some(diting_dom::NodeId::new(node_nid as u32));
        for _ in 0..4096 {
            let Some(c) = cur else { return false };
            if c == anc {
                return true;
            }
            cur = rv.get(c).and_then(|n| n.parent);
        }
        false
    })
}

/// Pure-Rust check whether a packed composed-path `entry` is a closed shadow
/// root hidden from `current_target`. Returns `None` for non-packed objects.
pub(super) fn dom_entry_is_hidden_closed_sr_fast(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    entry: Local<'_, v8::Object>,
    current_target: Local<'_, v8::Object>,
) -> Option<bool> {
    // fast-path: returns `None` on proxy/non-packed objects so caller falls back to JS walk.
    let (nid, brand) = crate::dom_wrapper::dom_node_nid_and_brand_fast(entry)?;
    if (brand & crate::dom_wrapper::DOM_BRAND_SHADOW_ROOT) == 0 || nid < 0 {
        return Some(false);
    }
    let is_closed = crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
        h.0.shadow_root_info(diting_dom::NodeId::new(nid as u32))
            .is_some_and(|info| matches!(info.mode, diting_dom::ShadowRootMode::Closed))
    })?;
    if !is_closed {
        return Some(false);
    }
    // fast-path: packed current_target checks shadow access in Rust; proxies return None to fall back.
    if let Some((cn, _)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(current_target)
        && cn >= 0
    {
        let can = crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
            let rv = h.0.read_view();
            dom_can_access_sr(
                &rv,
                diting_dom::NodeId::new(cn as u32),
                diting_dom::NodeId::new(nid as u32),
            )
        })?;
        return Some(!can);
    }
    current_target.strict_equals(global.into()).then_some(true)
}
