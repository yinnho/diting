//! Range mutation, comparison, and extraction operations split out of
//! `range.rs`.

use super::range::{
    common_ancestor, latch_range_realm_from_doc, node_type, register_live_range_node,
    rng_check_offset, rng_cmp, rng_cmp_same_tree, rng_node_index, rng_node_length, rng_order,
    rng_root_nid, rng_same, slice_utf16, walk_range_text,
};
use super::selection::PRIV_SEL_RAW;
use crate::webidl::core::convert::{
    dom_string, req_iface, req_node_arg, req_node_off_arg, throw_dom_exception, unsigned_short,
};
use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{
    as_arr, as_obj, idx_obj, priv_get, prop_bool, prop_fn, prop_obj, prop_str_lossy, prop_u32,
    webidl_cb,
};
use crate::webidl::core::value_families::{call_method, require_args};
use crate::webidl::fetch::blob_form::{get_prop, set_prop, v8_str};
use v8::Local;

// Range methods:
// 0: setStart, 1: setEnd, 2: setStartBefore, 3: setStartAfter, 4: setEndBefore, 5: setEndAfter,
// 6: collapse, 7: selectNode, 8: selectNodeContents, 9: comparePoint, 10: isPointInRange,
// 11: compareBoundaryPoints, 12: intersectsNode, 13: cloneRange, 14: createContextualFragment,
// 15: toString, 21: detach, 22: getBoundingClientRect, 23: getClientRects
// (16..=20 are installed directly by `range_mut_d1n::install_range_mutations`.)
webidl_cb!(pub(crate) fn cb_range_method(scope, global, args, mut rv) -> Option<()> {
    let this = args.this();
    let op = args.data().int32_value(scope).unwrap_or(-1);
    let arity_spec = match op {
        0 => Some(("setStart", 2)),
        1 => Some(("setEnd", 2)),
        2 => Some(("setStartBefore", 1)),
        3 => Some(("setStartAfter", 1)),
        4 => Some(("setEndBefore", 1)),
        5 => Some(("setEndAfter", 1)),
        7 => Some(("selectNode", 1)),
        8 => Some(("selectNodeContents", 1)),
        9 => Some(("comparePoint", 2)),
        10 => Some(("isPointInRange", 2)),
        11 => Some(("compareBoundaryPoints", 2)),
        12 => Some(("intersectsNode", 1)),
        _ => None,
    };
    if let Some((mth, min_args)) = arity_spec
        && !crate::webidl::finalize::finalize_ladders::check_min_args(scope, args.length(), min_args, "Range", mth) {
            return None;
        }

    match op {
        0 => {
            let (n, o) = req_node_off_arg(
                scope,
                global,
                &args,
                "Failed to execute 'setStart' on 'Range'",
            )?;
            if !rng_check_offset(scope, n, o as f64) {
                return None;
            }
            if let Some(prev_sc) = get_prop(scope, this, "_sc") {
                latch_range_realm_from_doc(scope, global, this, prev_sc);
            }
            let prev_ec = prop_obj(scope, this, "_ec");
            let prev_eo = prop_u32(scope, this, "_eo").unwrap_or(0);
            let oi: Local<v8::Value> = v8::Integer::new_from_unsigned(scope, o).into();
            set_prop(scope, this, "_sc", n.into());
            set_prop(scope, this, "_so", oi);
            let collapse = match prev_ec {
                Some(ec) => match rng_cmp_same_tree(scope, global, n, o, ec, prev_eo) {
                    Some(c) => c > 0,
                    None => true,
                },
                None => true,
            };
            if collapse {
                set_prop(scope, this, "_ec", n.into());
                set_prop(scope, this, "_eo", oi);
            }
            register_live_range_node(scope, global, this, n.into());
            super::selection::sync_selection_range_boundary(
                scope, global, this, true, n, o, prev_ec, prev_eo,
            );
        }
        1 => {
            let (n, o) = req_node_off_arg(
                scope,
                global,
                &args,
                "Failed to execute 'setEnd' on 'Range'",
            )?;
            if !rng_check_offset(scope, n, o as f64) {
                return None;
            }
            if let Some(prev_sc_v) = get_prop(scope, this, "_sc") {
                latch_range_realm_from_doc(scope, global, this, prev_sc_v);
            }
            let prev_sc = prop_obj(scope, this, "_sc");
            let prev_so = prop_u32(scope, this, "_so").unwrap_or(0);
            let oi: Local<v8::Value> = v8::Integer::new_from_unsigned(scope, o).into();
            set_prop(scope, this, "_ec", n.into());
            set_prop(scope, this, "_eo", oi);
            let collapse = match prev_sc {
                Some(sc) => match rng_cmp_same_tree(scope, global, sc, prev_so, n, o) {
                    Some(c) => c > 0,
                    None => true,
                },
                None => true,
            };
            if collapse {
                set_prop(scope, this, "_sc", n.into());
                set_prop(scope, this, "_so", oi);
            }
            register_live_range_node(scope, global, this, n.into());
            super::selection::sync_selection_range_boundary(
                scope, global, this, false, n, o, prev_sc, prev_so,
            );
        }
        2..=5 => {
            let n = req_node_arg(
                scope,
                global,
                &args,
                "Failed to execute boundary setter on 'Range'",
            )?;
            let Some(p) = prop_obj(scope, n, "parentNode") else {
                throw_dom_exception(scope, "node has no parent", "InvalidNodeTypeError");
                return None;
            };
            let idx = rng_node_index(scope, global, n) + if op == 3 || op == 5 { 1 } else { 0 };
            let idx_v = v8::Integer::new_from_unsigned(scope, idx);
            let meth = if op <= 3 { "setStart" } else { "setEnd" };
            let _ = call_method(scope, this, meth, &[p.into(), idx_v.into()]);
        }
        6 => {
            // collapse(toStart)
            if args.get(0).boolean_value(scope) {
                if let Some(sc) = get_prop(scope, this, "_sc") {
                    set_prop(scope, this, "_ec", sc);
                }
                if let Some(so) = get_prop(scope, this, "_so") {
                    set_prop(scope, this, "_eo", so);
                }
            } else {
                if let Some(ec) = get_prop(scope, this, "_ec") {
                    set_prop(scope, this, "_sc", ec);
                }
                if let Some(eo) = get_prop(scope, this, "_eo") {
                    set_prop(scope, this, "_so", eo);
                }
            }
            super::selection::sync_selection_range_reset(scope, global, this);
        }
        7 => {
            let n = req_node_arg(
                scope,
                global,
                &args,
                "Failed to execute 'selectNode' on 'Range'",
            )?;
            let Some(p) = prop_obj(scope, n, "parentNode") else {
                throw_dom_exception(scope, "node has no parent", "InvalidNodeTypeError");
                return None;
            };
            if let Some(prev_sc) = get_prop(scope, this, "_sc") {
                latch_range_realm_from_doc(scope, global, this, prev_sc);
            }
            let i = rng_node_index(scope, global, n);
            let i0 = v8::Integer::new_from_unsigned(scope, i);
            let i1 = v8::Integer::new_from_unsigned(scope, i + 1);
            set_prop(scope, this, "_sc", p.into());
            set_prop(scope, this, "_so", i0.into());
            set_prop(scope, this, "_ec", p.into());
            set_prop(scope, this, "_eo", i1.into());
            register_live_range_node(scope, global, this, p.into());
            super::selection::sync_selection_range_reset(scope, global, this);
        }
        8 => {
            let n = req_node_arg(
                scope,
                global,
                &args,
                "Failed to execute 'selectNodeContents' on 'Range'",
            )?;
            if node_type(scope, n) == 10 {
                throw_dom_exception(
                    scope,
                    "cannot select a DocumentType",
                    "InvalidNodeTypeError",
                );
                return None;
            }
            if let Some(prev_sc) = get_prop(scope, this, "_sc") {
                latch_range_realm_from_doc(scope, global, this, prev_sc);
            }
            let len = rng_node_length(scope, n);
            let z = v8::Integer::new(scope, 0);
            let lv = v8::Integer::new_from_unsigned(scope, len);
            set_prop(scope, this, "_sc", n.into());
            set_prop(scope, this, "_so", z.into());
            set_prop(scope, this, "_ec", n.into());
            set_prop(scope, this, "_eo", lv.into());
            register_live_range_node(scope, global, this, n.into());
            super::selection::sync_selection_range_reset(scope, global, this);
        }
        9 => {
            let (n, o) = req_node_off_arg(
                scope,
                global,
                &args,
                "Failed to execute 'comparePoint' on 'Range'",
            )?;
            let sc_opt = prop_obj(scope, this, "_sc");
            let same_root = sc_opt
                .map(|sc| super::selection_text::same_tree_root(scope, global, n, sc))
                .unwrap_or(false);
            if !same_root {
                throw_dom_exception(scope, "nodes are in different trees", "WrongDocumentError");
                return None;
            }
            if node_type(scope, n) == 10 {
                throw_dom_exception(scope, "node is a DocumentType", "InvalidNodeTypeError");
                return None;
            }
            if o > rng_node_length(scope, n) {
                throw_dom_exception(scope, "offset out of bounds", "IndexSizeError");
                return None;
            }
            let sc = sc_opt.unwrap();
            let so = prop_u32(scope, this, "_so").unwrap_or(0);
            if rng_cmp(scope, global, n, o, sc, so) < 0 {
                rv.set_int32(-1);
                return None;
            }
            if let Some(ec) = prop_obj(scope, this, "_ec") {
                let eo = prop_u32(scope, this, "_eo").unwrap_or(0);
                if rng_cmp(scope, global, n, o, ec, eo) > 0 {
                    rv.set_int32(1);
                    return None;
                }
            }
            rv.set_int32(0);
        }
        10 => {
            let (n, o) = req_node_off_arg(
                scope,
                global,
                &args,
                "Failed to execute 'isPointInRange' on 'Range'",
            )?;
            let Some(sc) = prop_obj(scope, this, "_sc") else {
                rv.set_bool(false);
                return None;
            };
            if !super::selection_text::same_tree_root(scope, global, n, sc) {
                rv.set_bool(false);
                return None;
            }
            if node_type(scope, n) == 10 {
                throw_dom_exception(scope, "node is a DocumentType", "InvalidNodeTypeError");
                return None;
            }
            if o > rng_node_length(scope, n) {
                throw_dom_exception(scope, "offset out of bounds", "IndexSizeError");
                return None;
            }
            let so = prop_u32(scope, this, "_so").unwrap_or(0);
            let Some(ec) = prop_obj(scope, this, "_ec") else {
                rv.set_bool(false);
                return None;
            };
            let eo = prop_u32(scope, this, "_eo").unwrap_or(0);
            let inside = rng_cmp(scope, global, n, o, sc, so) >= 0
                && rng_cmp(scope, global, n, o, ec, eo) <= 0;
            rv.set_bool(inside);
        }
        11 => {
            let pre = "Failed to execute 'compareBoundaryPoints' on 'Range'";
            if !require_args(scope, args.length(), 2, pre) {
                return None;
            }
            let h_u16 = unsigned_short(scope, args.get(0), pre)?;
            let h = h_u16 as u32;
            let o = req_iface(scope, global, args.get(1), "Range", pre, 2)?;
            let other = Some(o);
            let (a_node, a_off, b_node, b_off) = match h {
                0 => (
                    get_prop(scope, this, "_sc"),
                    get_prop(scope, this, "_so"),
                    other.and_then(|o| get_prop(scope, o, "_sc")),
                    other.and_then(|o| get_prop(scope, o, "_so")),
                ),
                1 => (
                    get_prop(scope, this, "_ec"),
                    get_prop(scope, this, "_eo"),
                    other.and_then(|o| get_prop(scope, o, "_sc")),
                    other.and_then(|o| get_prop(scope, o, "_so")),
                ),
                2 => (
                    get_prop(scope, this, "_ec"),
                    get_prop(scope, this, "_eo"),
                    other.and_then(|o| get_prop(scope, o, "_ec")),
                    other.and_then(|o| get_prop(scope, o, "_eo")),
                ),
                3 => (
                    get_prop(scope, this, "_sc"),
                    get_prop(scope, this, "_so"),
                    other.and_then(|o| get_prop(scope, o, "_ec")),
                    other.and_then(|o| get_prop(scope, o, "_eo")),
                ),
                _ => {
                    throw_dom_exception(scope, "invalid comparison type", "NotSupportedError");
                    return None;
                }
            };
            let an = a_node.and_then(as_obj);
            let bn = b_node.and_then(as_obj);
            let (Some(an), Some(bn)) = (an, bn) else {
                throw_dom_exception(
                    scope,
                    "The two Ranges are not in the same tree.",
                    "WrongDocumentError",
                );
                return None;
            };
            let ao = a_off.and_then(|v| v.uint32_value(scope)).unwrap_or(0);
            let bo = b_off.and_then(|v| v.uint32_value(scope)).unwrap_or(0);
            let Some(c) = rng_cmp_same_tree(scope, global, an, ao, bn, bo) else {
                throw_dom_exception(
                    scope,
                    "The two Ranges are not in the same tree.",
                    "WrongDocumentError",
                );
                return None;
            };
            rv.set_int32(c);
        }
        12 => {
            let n = req_node_arg(
                scope,
                global,
                &args,
                "Failed to execute 'intersectsNode' on 'Range'",
            )?;
            let Some(sc) = prop_obj(scope, this, "_sc") else {
                rv.set_bool(false);
                return None;
            };
            if !super::selection_text::same_tree_root(scope, global, n, sc) {
                rv.set_bool(false);
                return None;
            }
            let Some(p) = prop_obj(scope, n, "parentNode") else {
                rv.set_bool(true);
                return None;
            };
            let o = rng_node_index(scope, global, n);
            let Some(ec) = prop_obj(scope, this, "_ec") else {
                rv.set_bool(false);
                return None;
            };
            let so = prop_u32(scope, this, "_so").unwrap_or(0);
            let eo = prop_u32(scope, this, "_eo").unwrap_or(0);
            let hit = rng_cmp(scope, global, p, o, ec, eo) < 0
                && rng_cmp(scope, global, p, o + 1, sc, so) > 0;
            rv.set_bool(hit);
        }
        13 => {
            // cloneRange()
            let rc = prop_fn(scope, global, "Range")?;
            let r = rc.new_instance(scope, &[])?;
            for k in ["_so", "_eo", "_sc", "_ec"] {
                if let Some(v) = get_prop(scope, this, k) {
                    set_prop(scope, r, k, v);
                    if k == "_sc" || k == "_ec" {
                        register_live_range_node(scope, global, r, v);
                    }
                }
            }
            if crate::dom_wrapper::has_child_iframes(scope)
                && let Some(cur_p) = this.get_prototype(scope)
                && crate::webidl::iframe::iframe_proto::host_proto_of(scope, cur_p).is_some()
            {
                let _ = r.set_prototype(scope, cur_p);
            }
            rv.set(r.into());
        }
        14 => {
            let pre = "Failed to execute 'createContextualFragment' on 'Range'";
            if !require_args(scope, args.length(), 1, pre) {
                return None;
            }
            let html = dom_string(scope, args.get(0), pre)?;
            let sc = prop_obj(scope, this, "_sc");
            let owner_doc = sc
                .and_then(|n| get_prop(scope, n, "ownerDocument"))
                .and_then(as_obj)
                .or_else(|| prop_obj(scope, global, "document"));
            let doc = owner_doc?;
            let frag = call_method(scope, doc, "createDocumentFragment", &[]).and_then(as_obj)?;
            if let Some(nid) = crate::dom_wrapper::dom_node_nid_opt(scope, frag) {
                let ctx_el = sc.and_then(|n| {
                    let nt = node_type(scope, n);
                    if nt == 1 {
                        Some(n)
                    } else if matches!(nt, 3 | 4 | 7 | 8) {
                        prop_obj(scope, n, "parentElement")
                    } else {
                        None
                    }
                });
                let ctx_nid = ctx_el
                    .and_then(|el| crate::dom_wrapper::dom_node_nid(scope, el));
                if let Some(target_i) = nid.int32_value(scope) {
                    let res = crate::dom_core::with_dom_core_tree_host(scope, |c, dom, h| {
                        c.set_contextual_fragment(dom, h, target_i, ctx_nid, &html)
                    });
                    match res {
                        Some(Ok(hw)) => {
                            if crate::dom_wrapper::has_creation_realms(scope) {
                                let rid =
                                    crate::webidl::iframe::iframe_proto::doc_realm_id(scope, doc);
                                if rid != 0 {
                                    crate::dom_wrapper::stamp_subtree_creation_realm(
                                        scope, target_i, rid, false,
                                    );
                                }
                            }
                            if !hw.detached.is_empty() {
                                crate::dom_wrapper::wrapper_demote_nids(scope, &hw.detached);
                                crate::dom_wrapper::queue_detached_roots_for_gc(
                                    scope,
                                    &hw.detached_roots,
                                );
                            }
                        }
                        Some(Err(msg)) => {
                            super::domcore_node::throw_dom_in_node_realm(
                                scope,
                                this,
                                &msg,
                                "SyntaxError",
                            );
                            return None;
                        }
                        _ => {}
                    }
                }
            }
            rv.set(frag.into());
        }
        15 => {
            // toString()
            let Some(sc) = prop_obj(scope, this, "_sc") else {
                rv.set(v8_str(scope, "").into());
                return None;
            };
            let Some(ec) = prop_obj(scope, this, "_ec") else {
                rv.set(v8_str(scope, "").into());
                return None;
            };
            let so = prop_u32(scope, this, "_so").unwrap_or(0);
            let eo = prop_u32(scope, this, "_eo").unwrap_or(0);
            let st = node_type(scope, sc);
            let et = node_type(scope, ec);
            if rng_same(scope, sc.into(), ec.into()) && (st == 3 || st == 4) {
                let data = get_prop(scope, sc, "data")
                    .filter(|v| v.boolean_value(scope))
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                let out = slice_utf16(&data, so as usize, Some(eo as usize));
                rv.set(v8_str(scope, &out).into());
                return None;
            }
            let mut s = String::new();
            if st == 3 || st == 4 {
                let data = get_prop(scope, sc, "data")
                    .filter(|v| v.boolean_value(scope))
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                s.push_str(&slice_utf16(&data, so as usize, None));
            }
            if let Some(cac) = common_ancestor(scope, sc, ec) {
                walk_range_text(scope, global, cac, (sc, so), (ec, eo), &mut s);
            }
            if !rng_same(scope, sc.into(), ec.into()) && (et == 3 || et == 4) {
                let data = get_prop(scope, ec, "data")
                    .filter(|v| v.boolean_value(scope))
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                s.push_str(&slice_utf16(&data, 0, Some(eo as usize)));
            }
            rv.set(v8_str(scope, &s).into());
        }
        16..=20 => {}
        21 => {}
        22 => {
            rv_opt(&mut rv, prop_fn(scope, global, "DOMRect").and_then(|dc| dc.new_instance(scope, &[])));
        }
        23 => rv.set(v8::Array::new(scope, 0).into()),
        _ => {}
    }
});

pub(crate) fn shadow_root_is_inclusive_ancestor_of_any(
    sc: &mut v8::PinScope<'_, '_>,
    candidate: Local<'_, v8::Object>,
    roots: &[Local<'_, v8::Object>],
) -> bool {
    for &r in roots {
        let mut cur = r;
        for _ in 0..64 {
            if cur.strict_equals(candidate.into()) {
                return true;
            }
            let Some(host) = prop_obj(sc, cur, "host") else {
                break;
            };
            let Some(next_root) = call_method(sc, host, "getRootNode", &[]).and_then(as_obj) else {
                break;
            };
            if node_type(sc, next_root) != 11 {
                break;
            }
            cur = next_root;
        }
    }
    false
}

pub(crate) fn lift_composed_endpoint<'s>(
    sc: &mut v8::PinScope<'s, '_>,
    roots: &[Local<'_, v8::Object>],
    mut node: Local<'s, v8::Object>,
    mut offset: u32,
    end: bool,
) -> (Local<'s, v8::Object>, u32) {
    for _ in 0..64 {
        let has_grn = get_prop(sc, node, "getRootNode")
            .map(|v| v.is_function())
            .unwrap_or(false);
        if !has_grn {
            break;
        }
        let Some(root) = call_method(sc, node, "getRootNode", &[]).and_then(as_obj) else {
            break;
        };
        if node_type(sc, root) != 11 {
            break;
        }
        if shadow_root_is_inclusive_ancestor_of_any(sc, root, roots) {
            break;
        }
        let Some(host) = prop_obj(sc, root, "host") else {
            break;
        };
        let Some(par) = prop_obj(sc, host, "parentNode") else {
            break;
        };
        let mut idx: i32 = -1;
        if let Some(kids) = prop_obj(sc, par, "childNodes") {
            let len = prop_u32(sc, kids, "length").unwrap_or(0);
            for k in 0..len {
                if let Some(ch) = kids.get_index(sc, k)
                    && ch.strict_equals(host.into())
                {
                    idx = k as i32;
                    break;
                }
            }
        }
        node = par;
        offset = (idx + if end { 1 } else { 0 }) as u32;
    }
    (node, offset)
}

pub(crate) fn focus_editing_host_for(
    scope: &mut v8::PinScope<'_, '_>,
    sel: Local<'_, v8::Object>,
    node: Local<'_, v8::Object>,
) {
    let mut cur: Option<Local<v8::Object>> = Some(node);
    let mut top_editable: Option<Local<v8::Object>> = None;
    let mut started = false;
    for _ in 0..128 {
        let Some(c) = cur else {
            break;
        };
        let nt = node_type(scope, c);
        if nt == 1 {
            let is_ce = prop_bool(scope, c, "isContentEditable");
            if is_ce {
                started = true;
                top_editable = Some(c);
            } else if started {
                break;
            } else {
                return;
            }
        }
        cur = prop_obj(scope, c, "parentNode");
    }
    if let Some(host) = top_editable {
        let doc = prop_obj(scope, sel, "_doc");
        let already = doc
            .and_then(|d| get_prop(scope, d, "activeElement"))
            .is_some_and(|ae| ae.strict_equals(host.into()));
        if !already {
            let _ = call_method(scope, host, "focus", &[]);
        }
    }
}

pub(crate) fn is_in_flattened_tree(
    scope: &mut v8::PinScope<'_, '_>,
    node: Local<'_, v8::Object>,
) -> bool {
    let mut cur = node;
    for _ in 0..256 {
        let Some(par) = prop_obj(scope, cur, "parentNode") else {
            break;
        };
        if node_type(scope, par) == 1 {
            let par_name = prop_str_lossy(scope, par, "nodeName").unwrap_or_default();
            if par_name == "SLOT" {
                let assigned_len = call_method(scope, par, "assignedNodes", &[])
                    .and_then(as_obj)
                    .and_then(|a| get_prop(scope, a, "length"))
                    .and_then(|v| v.uint32_value(scope))
                    .unwrap_or(0);
                if assigned_len > 0 {
                    return false;
                }
            }
            let has_sr = get_prop(scope, par, "_shadowRoot")
                .is_some_and(|v| v.is_object() && !v.is_null())
                || get_prop(scope, par, "shadowRoot")
                    .is_some_and(|v| v.is_object() && !v.is_null());
            if has_sr {
                let slotted = get_prop(scope, cur, "assignedSlot")
                    .is_some_and(|v| v.is_object() && !v.is_null());
                if !slotted {
                    return false;
                }
            }
        }
        cur = par;
    }
    true
}

pub(crate) fn sel_cross_tree_range<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    self_obj: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let raw = priv_get(scope, self_obj, PRIV_SEL_RAW).and_then(as_arr)?;
    let b = idx_obj(scope, raw, 0)?;
    let bo = raw.get_index(scope, 1)?;
    let x = idx_obj(scope, raw, 2)?;
    let tb = call_method(scope, b, "getRootNode", &[]).and_then(as_obj)?;
    let xr = call_method(scope, x, "getRootNode", &[]).and_then(as_obj)?;
    if rng_root_nid(scope, global, b) == rng_root_nid(scope, global, x) {
        return None;
    }
    let tb_host = prop_obj(scope, tb, "host");
    let xr_host = prop_obj(scope, xr, "host");
    let tb_is_shadow = node_type(scope, tb) == 11 && tb_host.is_some();
    let x_is_shadow = node_type(scope, xr) == 11 && xr_host.is_some();
    let after = if tb_is_shadow && x_is_shadow {
        rng_order(scope, global, xr_host.unwrap(), tb_host.unwrap()) > 0
    } else if tb_is_shadow {
        rng_order(scope, global, x, tb_host.unwrap()) > 0
    } else if x_is_shadow {
        rng_order(scope, global, xr_host.unwrap(), b) > 0
    } else {
        return None;
    };
    let rc = prop_fn(scope, global, "Range")?;
    let r = rc.new_instance(scope, &[])?;
    if after {
        set_prop(scope, r, "_sc", b.into());
        set_prop(scope, r, "_so", bo);
        if tb_is_shadow {
            let nlen = rng_node_length(scope, tb);
            let len = v8::Integer::new_from_unsigned(scope, nlen);
            set_prop(scope, r, "_ec", tb.into());
            set_prop(scope, r, "_eo", len.into());
        } else {
            let h = xr_host?;
            let hp = get_prop(scope, h, "parentNode")?;
            let hidx = rng_node_index(scope, global, h);
            let hi = v8::Integer::new_from_unsigned(scope, hidx);
            set_prop(scope, r, "_ec", hp);
            set_prop(scope, r, "_eo", hi.into());
        }
    } else {
        set_prop(scope, r, "_ec", b.into());
        set_prop(scope, r, "_eo", bo);
        if tb_is_shadow {
            let z = v8::Integer::new(scope, 0);
            set_prop(scope, r, "_sc", tb.into());
            set_prop(scope, r, "_so", z.into());
        } else {
            let h = xr_host?;
            let hp = get_prop(scope, h, "parentNode")?;
            let hidx = rng_node_index(scope, global, h) + 1;
            let hi = v8::Integer::new_from_unsigned(scope, hidx);
            set_prop(scope, r, "_sc", hp);
            set_prop(scope, r, "_so", hi.into());
        }
    }
    if let Some(sc) = get_prop(scope, r, "_sc") {
        register_live_range_node(scope, global, r, sc);
    }
    if let Some(ec) = get_prop(scope, r, "_ec") {
        register_live_range_node(scope, global, r, ec);
    }
    Some(r)
}

pub(crate) fn is_shadow_including_descendant(
    scope: &mut v8::PinScope<'_, '_>,
    node: Local<'_, v8::Object>,
    ancestor: Local<'_, v8::Object>,
) -> bool {
    let mut cur = node;
    for _ in 0..512 {
        if rng_same(scope, cur.into(), ancestor.into()) {
            return true;
        }
        if let Some(p) = prop_obj(scope, cur, "parentNode") {
            cur = p;
        } else if node_type(scope, cur) == 11 {
            if let Some(h) = prop_obj(scope, cur, "host") {
                cur = h;
            } else {
                break;
            }
        } else {
            break;
        }
    }
    false
}

pub(crate) fn adjust_composed_selection_for_pre_remove(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    parent: Local<'_, v8::Object>,
    child: Local<'_, v8::Object>,
    old_idx: u32,
) {
    let Some(sel) = prop_obj(scope, global, "document")
        .and_then(|d| get_prop(scope, d, "_selection"))
        .and_then(as_obj)
    else {
        return;
    };
    let comp_opt = super::selection::get_sel_composed(scope, sel);
    let range_opt = prop_obj(scope, sel, "_range");
    let (mut sn, mut so, mut en, mut eo, had_comp) = if let Some((a, b, c, d)) = comp_opt {
        (a, b, c, d, true)
    } else if let Some(r) = range_opt {
        let (Some(a), Some(c)) = (prop_obj(scope, r, "_sc"), prop_obj(scope, r, "_ec")) else {
            return;
        };
        let b = prop_u32(scope, r, "_so").unwrap_or(0);
        let d = prop_u32(scope, r, "_eo").unwrap_or(0);
        (a, b, c, d, false)
    } else {
        return;
    };
    let s_in = is_shadow_including_descendant(scope, sn, child);
    let e_in = is_shadow_including_descendant(scope, en, child);
    if !had_comp {
        let child_root = rng_root_nid(scope, global, child);
        let s_shadow = s_in && rng_root_nid(scope, global, sn) != child_root;
        let e_shadow = e_in && rng_root_nid(scope, global, en) != child_root;
        if !s_shadow && !e_shadow {
            return;
        }
    }
    let mut changed = false;
    if s_in {
        sn = parent;
        so = old_idx;
        changed = true;
    } else if rng_same(scope, sn.into(), parent.into()) && so > old_idx {
        so -= 1;
        changed = true;
    }
    if e_in {
        en = parent;
        eo = old_idx;
        changed = true;
    } else if rng_same(scope, en.into(), parent.into()) && eo > old_idx {
        eo -= 1;
        changed = true;
    }
    if changed {
        if had_comp {
            super::selection::set_sel_composed(scope, sel, sn, so, en, eo);
        }
        if let Some(r) = range_opt
            && (!had_comp || rng_root_nid(scope, global, sn) == rng_root_nid(scope, global, en))
        {
            set_prop(scope, r, "_sc", sn.into());
            set_prop(
                scope,
                r,
                "_so",
                v8::Integer::new_from_unsigned(scope, so).into(),
            );
            set_prop(scope, r, "_ec", en.into());
            set_prop(
                scope,
                r,
                "_eo",
                v8::Integer::new_from_unsigned(scope, eo).into(),
            );
            register_live_range_node(scope, global, r, sn.into());
        }
    }
}
