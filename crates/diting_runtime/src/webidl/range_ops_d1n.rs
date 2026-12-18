//! Range mutation, comparison, and extraction operations split out of
//! `range_d1n.rs` (Phase D1n-1).

use super::blob_form_d1e::{call_global, get_prop, set_prop, v8_str};
use super::convert::{
    dom_string, req_iface, req_node_arg, req_node_off_arg, throw_dom_exception, unsigned_short,
};
use super::finalize_window::wm_get;
use super::range_d1n::{
    common_ancestor, latch_range_realm_from_doc, node_type, register_live_range_node,
    rng_check_offset, rng_cmp, rng_cmp_same_tree, rng_kid_list, rng_node_index, rng_node_length,
    rng_order, rng_root_nid, rng_same, slice_utf16, walk_range_text,
};
use super::value_families::{call_method, require_args};
use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

fn rng_contents<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    range: Local<'_, v8::Object>,
    extract: bool,
) -> Option<Local<'s, v8::Object>> {
    let sc_v = get_prop(scope, range, "_sc");
    let ec_v = get_prop(scope, range, "_ec");
    let sc_obj = sc_v.and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let ec_obj = ec_v.and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let doc = sc_obj
        .and_then(|s| get_prop(scope, s, "ownerDocument"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .or_else(|| {
            get_prop(scope, global, "document").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        })?;
    let frag = call_method(scope, doc, "createDocumentFragment", &[])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let (Some(sc), Some(ec)) = (sc_obj, ec_obj) else {
        return Some(frag);
    };
    let mut so = get_prop(scope, range, "_so")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let mut eo = get_prop(scope, range, "_eo")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    if rng_cmp(scope, global, sc, so, ec, eo) > 0 {
        std::mem::swap(&mut so, &mut eo);
    }
    if rng_cmp(scope, global, sc, so, ec, eo) == 0 {
        return Some(frag);
    }
    if rng_same(scope, sc.into(), ec.into()) {
        let t = node_type(scope, sc);
        if t == 3 || t == 4 {
            let data = get_prop(scope, sc, "data")
                .filter(|v| v.boolean_value(scope))
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let sub = slice_utf16(&data, so as usize, Some(eo as usize));
            let sub_js = v8_str(scope, &sub);
            if let Some(tn) = call_method(scope, doc, "createTextNode", &[sub_js.into()]) {
                let _ = call_method(scope, frag, "appendChild", &[tn]);
            }
            if extract {
                let emp = v8_str(scope, "");
                super::domcore_chardata_d2::replace_character_data_impl(
                    scope,
                    global,
                    sc,
                    so as usize,
                    (eo - so) as usize,
                    emp,
                );
                let so_v = v8::Integer::new_from_unsigned(scope, so);
                let _ = call_method(scope, range, "setStart", &[sc.into(), so_v.into()]);
                let _ = call_method(scope, range, "setEnd", &[sc.into(), so_v.into()]);
            }
            return Some(frag);
        }
        let kids = rng_kid_list(scope, sc);
        let s_idx = (so as usize).min(kids.len());
        let e_idx = (eo as usize).min(kids.len());
        for &n in &kids[s_idx..e_idx] {
            if extract {
                let _ = call_method(scope, frag, "appendChild", &[n.into()]);
            } else {
                let tr = v8::Boolean::new(scope, true);
                if let Some(cl) = call_method(scope, n, "cloneNode", &[tr.into()]) {
                    let _ = call_method(scope, frag, "appendChild", &[cl]);
                }
            }
        }
        if extract {
            let so_v = v8::Integer::new_from_unsigned(scope, so);
            let _ = call_method(scope, range, "setStart", &[sc.into(), so_v.into()]);
            let _ = call_method(scope, range, "setEnd", &[sc.into(), so_v.into()]);
        }
        return Some(frag);
    }
    let Some(common) = common_ancestor(scope, sc, ec) else {
        return Some(frag);
    };
    let collect_chain = |sc_in: &mut v8::PinScope<'s, '_>,
                         mut cur: Local<'s, v8::Object>,
                         stop: Local<'_, v8::Object>|
     -> Vec<Local<'s, v8::Object>> {
        let mut chain = Vec::new();
        for _ in 0..4096 {
            if rng_same(sc_in, cur.into(), stop.into()) {
                break;
            }
            chain.push(cur);
            let Some(p) = get_prop(sc_in, cur, "parentNode")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                break;
            };
            cur = p;
        }
        chain
    };
    let sc_chain = collect_chain(scope, sc, common);
    let ec_chain = collect_chain(scope, ec, common);
    let first_partial = sc_chain.last().copied();
    let last_partial = ec_chain.last().copied();

    // Compute WHATWG DOM §5.5 collapse point before mutating the tree.
    let (collapse_node, collapse_off) = if let Some(fp) = first_partial {
        (common, rng_node_index(scope, global, fp) + 1)
    } else {
        (sc, so)
    };

    let common_kids = rng_kid_list(scope, common);
    let mid_start = match first_partial {
        Some(fp) => common_kids
            .iter()
            .position(|&c| rng_same(scope, c.into(), fp.into()))
            .map(|p| p + 1)
            .unwrap_or(common_kids.len()),
        None => (so as usize).min(common_kids.len()),
    };
    let mid_end = match last_partial {
        Some(lp) => common_kids
            .iter()
            .position(|&c| rng_same(scope, c.into(), lp.into()))
            .unwrap_or(0),
        None => (eo as usize).min(common_kids.len()),
    };
    let middle_kids: Vec<Local<v8::Object>> = if mid_start < mid_end && mid_end <= common_kids.len()
    {
        common_kids[mid_start..mid_end].to_vec()
    } else {
        Vec::new()
    };

    let move_or_clone = |sc_in: &mut v8::PinScope<'s, '_>,
                         dst: Local<'_, v8::Object>,
                         ch: Local<'_, v8::Object>| {
        if extract {
            let _ = call_method(sc_in, dst, "appendChild", &[ch.into()]);
        } else {
            let tr = v8::Boolean::new(sc_in, true);
            if let Some(cl) = call_method(sc_in, ch, "cloneNode", &[tr.into()]) {
                let _ = call_method(sc_in, dst, "appendChild", &[cl]);
            }
        }
    };

    // 1. Left partially-contained subtree (from sc up to first_partial).
    if !sc_chain.is_empty() {
        let st = node_type(scope, sc);
        let mut cur_opt: Option<Local<v8::Object>> = if st == 3 || st == 4 || st == 8 || st == 7 {
            let data = get_prop(scope, sc, "data")
                .filter(|v| v.boolean_value(scope))
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let tail = slice_utf16(&data, so as usize, None);
            if extract {
                let emp = v8_str(scope, "");
                super::domcore_chardata_d2::replace_character_data_impl(
                    scope,
                    global,
                    sc,
                    so as usize,
                    usize::MAX,
                    emp,
                );
            }
            let tv = v8_str(scope, &tail);
            let m = if st == 8 {
                "createComment"
            } else {
                "createTextNode"
            };
            call_method(scope, doc, m, &[tv.into()])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        } else {
            let fl = v8::Boolean::new(scope, false);
            let cloned = call_method(scope, sc, "cloneNode", &[fl.into()])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok());
            if let Some(cl) = cloned {
                let kids = rng_kid_list(scope, sc);
                let s_i = (so as usize).min(kids.len());
                for &k in &kids[s_i..] {
                    move_or_clone(scope, cl, k);
                }
            }
            cloned
        };
        for idx in 1..sc_chain.len() {
            let prev = sc_chain[idx - 1];
            let anc = sc_chain[idx];
            let fl = v8::Boolean::new(scope, false);
            if let Some(anc_cl) = call_method(scope, anc, "cloneNode", &[fl.into()])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if let Some(c) = cur_opt {
                    let _ = call_method(scope, anc_cl, "appendChild", &[c.into()]);
                }
                let kids = rng_kid_list(scope, anc);
                if let Some(pos) = kids
                    .iter()
                    .position(|&k| rng_same(scope, k.into(), prev.into()))
                {
                    for &k in &kids[(pos + 1)..] {
                        move_or_clone(scope, anc_cl, k);
                    }
                }
                cur_opt = Some(anc_cl);
            }
        }
        if let Some(c) = cur_opt {
            let _ = call_method(scope, frag, "appendChild", &[c.into()]);
        }
    }

    // 2. Fully-contained middle children of common ancestor.
    for ch in middle_kids {
        move_or_clone(scope, frag, ch);
    }

    // 3. Right partially-contained subtree (from ec up to last_partial).
    if !ec_chain.is_empty() {
        let et = node_type(scope, ec);
        let mut cur_opt: Option<Local<v8::Object>> = if et == 3 || et == 4 || et == 8 || et == 7 {
            let data = get_prop(scope, ec, "data")
                .filter(|v| v.boolean_value(scope))
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let head = slice_utf16(&data, 0, Some(eo as usize));
            if extract {
                let emp = v8_str(scope, "");
                super::domcore_chardata_d2::replace_character_data_impl(
                    scope,
                    global,
                    ec,
                    0,
                    eo as usize,
                    emp,
                );
            }
            let hv = v8_str(scope, &head);
            let m = if et == 8 {
                "createComment"
            } else {
                "createTextNode"
            };
            call_method(scope, doc, m, &[hv.into()])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        } else {
            let fl = v8::Boolean::new(scope, false);
            let cloned = call_method(scope, ec, "cloneNode", &[fl.into()])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok());
            if let Some(cl) = cloned {
                let kids = rng_kid_list(scope, ec);
                let e_i = (eo as usize).min(kids.len());
                for &k in &kids[..e_i] {
                    move_or_clone(scope, cl, k);
                }
            }
            cloned
        };
        for idx in 1..ec_chain.len() {
            let prev = ec_chain[idx - 1];
            let anc = ec_chain[idx];
            let fl = v8::Boolean::new(scope, false);
            if let Some(anc_cl) = call_method(scope, anc, "cloneNode", &[fl.into()])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let kids = rng_kid_list(scope, anc);
                if let Some(pos) = kids
                    .iter()
                    .position(|&k| rng_same(scope, k.into(), prev.into()))
                {
                    for &k in &kids[..pos] {
                        move_or_clone(scope, anc_cl, k);
                    }
                }
                if let Some(c) = cur_opt {
                    let _ = call_method(scope, anc_cl, "appendChild", &[c.into()]);
                }
                cur_opt = Some(anc_cl);
            }
        }
        if let Some(c) = cur_opt {
            let _ = call_method(scope, frag, "appendChild", &[c.into()]);
        }
    }

    if extract {
        let co_v = v8::Integer::new_from_unsigned(scope, collapse_off);
        let _ = call_method(
            scope,
            range,
            "setStart",
            &[collapse_node.into(), co_v.into()],
        );
        let _ = call_method(scope, range, "setEnd", &[collapse_node.into(), co_v.into()]);
    }
    Some(frag)
}

// Range methods:
// 0: setStart, 1: setEnd, 2: setStartBefore, 3: setStartAfter, 4: setEndBefore, 5: setEndAfter,
// 6: collapse, 7: selectNode, 8: selectNodeContents, 9: comparePoint, 10: isPointInRange,
// 11: compareBoundaryPoints, 12: intersectsNode, 13: cloneRange, 14: createContextualFragment,
// 15: toString, 16: cloneContents, 17: extractContents, 18: deleteContents, 19: insertNode,
// 20: surroundContents, 21: detach, 22: getBoundingClientRect, 23: getClientRects
pub(super) unsafe extern "C" fn cb_range_method(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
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
    if let Some((mth, min_args)) = arity_spec {
        if !super::finalize_ladders::check_min_args(scope, args.length(), min_args, "Range", mth) {
            return;
        }
    }

    match op {
        0 => {
            let Some((n, o)) = req_node_off_arg(
                scope,
                global,
                &args,
                "Failed to execute 'setStart' on 'Range'",
            ) else {
                return;
            };
            if !rng_check_offset(scope, n, o as f64) {
                return;
            }
            if let Some(prev_sc) = get_prop(scope, this, "_sc") {
                latch_range_realm_from_doc(scope, global, this, prev_sc);
            }
            let prev_ec =
                get_prop(scope, this, "_ec").and_then(|v| Local::<v8::Object>::try_from(v).ok());
            let prev_eo = get_prop(scope, this, "_eo")
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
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
            super::selection_d1n::sync_selection_range_boundary(
                scope, global, this, true, n, o, prev_ec, prev_eo,
            );
        }
        1 => {
            let Some((n, o)) = req_node_off_arg(
                scope,
                global,
                &args,
                "Failed to execute 'setEnd' on 'Range'",
            ) else {
                return;
            };
            if !rng_check_offset(scope, n, o as f64) {
                return;
            }
            if let Some(prev_sc_v) = get_prop(scope, this, "_sc") {
                latch_range_realm_from_doc(scope, global, this, prev_sc_v);
            }
            let prev_sc =
                get_prop(scope, this, "_sc").and_then(|v| Local::<v8::Object>::try_from(v).ok());
            let prev_so = get_prop(scope, this, "_so")
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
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
            super::selection_d1n::sync_selection_range_boundary(
                scope, global, this, false, n, o, prev_sc, prev_so,
            );
        }
        2..=5 => {
            let Some(n) = req_node_arg(
                scope,
                global,
                &args,
                "Failed to execute boundary setter on 'Range'",
            ) else {
                return;
            };
            let Some(p) = get_prop(scope, n, "parentNode")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                throw_dom_exception(scope, "node has no parent", "InvalidNodeTypeError");
                return;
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
            super::selection_d1n::sync_selection_range_reset(scope, global, this);
        }
        7 => {
            let Some(n) = req_node_arg(
                scope,
                global,
                &args,
                "Failed to execute 'selectNode' on 'Range'",
            ) else {
                return;
            };
            let Some(p) = get_prop(scope, n, "parentNode")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                throw_dom_exception(scope, "node has no parent", "InvalidNodeTypeError");
                return;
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
            super::selection_d1n::sync_selection_range_reset(scope, global, this);
        }
        8 => {
            let Some(n) = req_node_arg(
                scope,
                global,
                &args,
                "Failed to execute 'selectNodeContents' on 'Range'",
            ) else {
                return;
            };
            if node_type(scope, n) == 10 {
                throw_dom_exception(
                    scope,
                    "cannot select a DocumentType",
                    "InvalidNodeTypeError",
                );
                return;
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
            super::selection_d1n::sync_selection_range_reset(scope, global, this);
        }
        9 => {
            let Some((n, o)) = req_node_off_arg(
                scope,
                global,
                &args,
                "Failed to execute 'comparePoint' on 'Range'",
            ) else {
                return;
            };
            let sc_opt =
                get_prop(scope, this, "_sc").and_then(|v| Local::<v8::Object>::try_from(v).ok());
            let same_root = sc_opt
                .map(|sc| super::selection_text_d1n::same_tree_root(scope, global, n, sc))
                .unwrap_or(false);
            if !same_root {
                throw_dom_exception(scope, "nodes are in different trees", "WrongDocumentError");
                return;
            }
            if node_type(scope, n) == 10 {
                throw_dom_exception(scope, "node is a DocumentType", "InvalidNodeTypeError");
                return;
            }
            if o > rng_node_length(scope, n) {
                throw_dom_exception(scope, "offset out of bounds", "IndexSizeError");
                return;
            }
            let sc = sc_opt.unwrap();
            let so = get_prop(scope, this, "_so")
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            if rng_cmp(scope, global, n, o, sc, so) < 0 {
                rv.set(v8::Integer::new(scope, -1).into());
                return;
            }
            if let Some(ec) =
                get_prop(scope, this, "_ec").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let eo = get_prop(scope, this, "_eo")
                    .and_then(|v| v.uint32_value(scope))
                    .unwrap_or(0);
                if rng_cmp(scope, global, n, o, ec, eo) > 0 {
                    rv.set(v8::Integer::new(scope, 1).into());
                    return;
                }
            }
            rv.set(v8::Integer::new(scope, 0).into());
        }
        10 => {
            let Some((n, o)) = req_node_off_arg(
                scope,
                global,
                &args,
                "Failed to execute 'isPointInRange' on 'Range'",
            ) else {
                return;
            };
            let Some(sc) =
                get_prop(scope, this, "_sc").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                rv.set(v8::Boolean::new(scope, false).into());
                return;
            };
            if !super::selection_text_d1n::same_tree_root(scope, global, n, sc) {
                rv.set(v8::Boolean::new(scope, false).into());
                return;
            }
            if node_type(scope, n) == 10 {
                throw_dom_exception(scope, "node is a DocumentType", "InvalidNodeTypeError");
                return;
            }
            if o > rng_node_length(scope, n) {
                throw_dom_exception(scope, "offset out of bounds", "IndexSizeError");
                return;
            }
            let so = get_prop(scope, this, "_so")
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            let Some(ec) =
                get_prop(scope, this, "_ec").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                rv.set(v8::Boolean::new(scope, false).into());
                return;
            };
            let eo = get_prop(scope, this, "_eo")
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            let inside = rng_cmp(scope, global, n, o, sc, so) >= 0
                && rng_cmp(scope, global, n, o, ec, eo) <= 0;
            rv.set(v8::Boolean::new(scope, inside).into());
        }
        11 => {
            let pre = "Failed to execute 'compareBoundaryPoints' on 'Range'";
            if !require_args(scope, args.length(), 2, pre) {
                return;
            }
            let Some(h_u16) = unsigned_short(scope, args.get(0), pre) else {
                return;
            };
            let h = h_u16 as u32;
            let Some(o) = req_iface(scope, global, args.get(1), "Range", pre, 2) else {
                return;
            };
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
                    return;
                }
            };
            let an = a_node.and_then(|v| Local::<v8::Object>::try_from(v).ok());
            let bn = b_node.and_then(|v| Local::<v8::Object>::try_from(v).ok());
            let (Some(an), Some(bn)) = (an, bn) else {
                throw_dom_exception(
                    scope,
                    "The two Ranges are not in the same tree.",
                    "WrongDocumentError",
                );
                return;
            };
            let ao = a_off.and_then(|v| v.uint32_value(scope)).unwrap_or(0);
            let bo = b_off.and_then(|v| v.uint32_value(scope)).unwrap_or(0);
            let Some(c) = rng_cmp_same_tree(scope, global, an, ao, bn, bo) else {
                throw_dom_exception(
                    scope,
                    "The two Ranges are not in the same tree.",
                    "WrongDocumentError",
                );
                return;
            };
            rv.set(v8::Integer::new(scope, c).into());
        }
        12 => {
            let Some(n) = req_node_arg(
                scope,
                global,
                &args,
                "Failed to execute 'intersectsNode' on 'Range'",
            ) else {
                return;
            };
            let Some(sc) =
                get_prop(scope, this, "_sc").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                rv.set(v8::Boolean::new(scope, false).into());
                return;
            };
            if !super::selection_text_d1n::same_tree_root(scope, global, n, sc) {
                rv.set(v8::Boolean::new(scope, false).into());
                return;
            }
            let Some(p) = get_prop(scope, n, "parentNode")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                rv.set(v8::Boolean::new(scope, true).into());
                return;
            };
            let o = rng_node_index(scope, global, n);
            let Some(ec) =
                get_prop(scope, this, "_ec").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                rv.set(v8::Boolean::new(scope, false).into());
                return;
            };
            let so = get_prop(scope, this, "_so")
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            let eo = get_prop(scope, this, "_eo")
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            let hit = rng_cmp(scope, global, p, o, ec, eo) < 0
                && rng_cmp(scope, global, p, o + 1, sc, so) > 0;
            rv.set(v8::Boolean::new(scope, hit).into());
        }
        13 => {
            // cloneRange()
            let Some(rc) = get_prop(scope, global, "Range")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            else {
                return;
            };
            let Some(r) = rc.new_instance(scope, &[]) else {
                return;
            };
            for k in ["_so", "_eo", "_sc", "_ec"] {
                if let Some(v) = get_prop(scope, this, k) {
                    set_prop(scope, r, k, v);
                    if k == "_sc" || k == "_ec" {
                        register_live_range_node(scope, global, r, v);
                    }
                }
            }
            rv.set(r.into());
        }
        14 => {
            let pre = "Failed to execute 'createContextualFragment' on 'Range'";
            if !require_args(scope, args.length(), 1, pre) {
                return;
            }
            let Some(html) = dom_string(scope, args.get(0), pre) else {
                return;
            };
            let sc =
                get_prop(scope, this, "_sc").and_then(|v| Local::<v8::Object>::try_from(v).ok());
            let owner_doc = sc
                .and_then(|n| get_prop(scope, n, "ownerDocument"))
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .or_else(|| {
                    get_prop(scope, global, "document")
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                });
            let Some(doc) = owner_doc else {
                return;
            };
            let Some(frag) = call_method(scope, doc, "createDocumentFragment", &[])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                return;
            };
            if let Some(nid) = get_prop(scope, frag, "_nid") {
                let ctx_el = sc.and_then(|n| {
                    let nt = node_type(scope, n);
                    if nt == 1 {
                        Some(n)
                    } else if matches!(nt, 3 | 4 | 7 | 8) {
                        get_prop(scope, n, "parentElement")
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    } else {
                        None
                    }
                });
                let ctx_nid = ctx_el
                    .and_then(|el| get_prop(scope, el, "_nid"))
                    .and_then(|v| v.int32_value(scope));
                let target_arg: Local<v8::Value> = if let Some(cnid) = ctx_nid {
                    let fnid = nid.to_rust_string_lossy(scope);
                    v8_str(scope, &format!("{fnid}:{cnid}")).into()
                } else {
                    nid
                };
                let op_s = v8_str(scope, "set_contextual_fragment");
                let html_s = v8_str(scope, &html);
                let _ = call_global(
                    scope,
                    global,
                    "_dom",
                    &[op_s.into(), target_arg, html_s.into()],
                );
            }
            rv.set(frag.into());
        }
        15 => {
            // toString()
            let Some(sc) =
                get_prop(scope, this, "_sc").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                rv.set(v8_str(scope, "").into());
                return;
            };
            let Some(ec) =
                get_prop(scope, this, "_ec").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                rv.set(v8_str(scope, "").into());
                return;
            };
            let so = get_prop(scope, this, "_so")
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            let eo = get_prop(scope, this, "_eo")
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            let st = node_type(scope, sc);
            let et = node_type(scope, ec);
            if rng_same(scope, sc.into(), ec.into()) && (st == 3 || st == 4) {
                let data = get_prop(scope, sc, "data")
                    .filter(|v| v.boolean_value(scope))
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                let out = slice_utf16(&data, so as usize, Some(eo as usize));
                rv.set(v8_str(scope, &out).into());
                return;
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
        16 => {
            if let Some(f) = rng_contents(scope, global, this, false) {
                rv.set(f.into());
            }
        }
        17 => {
            if let Some(f) = rng_contents(scope, global, this, true) {
                rv.set(f.into());
            }
        }
        18 => {
            let _ = rng_contents(scope, global, this, true);
        }
        19 => {
            let Some(node_o) = req_node_arg(
                scope,
                global,
                &args,
                "Failed to execute 'insertNode' on 'Range'",
            ) else {
                return;
            };
            let node: Local<v8::Value> = node_o.into();
            if node_type(scope, node_o) == 2 {
                throw_dom_exception(
                    scope,
                    "Failed to execute 'insertNode' on 'Range': Attr nodes cannot be inserted.",
                    "HierarchyRequestError",
                );
                return;
            }
            if let Some(sc) =
                get_prop(scope, this, "_sc").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let so = get_prop(scope, this, "_so")
                    .and_then(|v| v.uint32_value(scope))
                    .unwrap_or(0);
                if node_type(scope, sc) == 3 {
                    let Some(parent) = get_prop(scope, sc, "parentNode")
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    else {
                        throw_dom_exception(
                            scope,
                            "Failed to execute 'insertNode' on 'Range': The start node is a Text node with no parent.",
                            "HierarchyRequestError",
                        );
                        return;
                    };
                    let ec =
                        get_prop(scope, this, "_ec").unwrap_or_else(|| v8::undefined(scope).into());
                    let eo = get_prop(scope, this, "_eo")
                        .and_then(|v| v.uint32_value(scope))
                        .unwrap_or(0);
                    let same_end = rng_same(scope, sc.into(), ec);
                    let so_v = v8::Integer::new_from_unsigned(scope, so);
                    let Some(split_sib) = call_method(scope, sc, "splitText", &[so_v.into()])
                    else {
                        return;
                    };
                    if call_method(scope, parent, "insertBefore", &[node, split_sib]).is_none() {
                        return;
                    }
                    if same_end && eo > so {
                        let new_eo = v8::Integer::new_from_unsigned(scope, eo - so);
                        set_prop(scope, this, "_ec", split_sib);
                        set_prop(scope, this, "_eo", new_eo.into());
                        register_live_range_node(scope, global, this, split_sib);
                    } else if same_end && eo == so {
                        if let Ok(so_obj) = Local::<v8::Object>::try_from(split_sib) {
                            let sib_idx = rng_node_index(scope, global, so_obj);
                            let new_eo = v8::Integer::new_from_unsigned(scope, sib_idx);
                            let new_so =
                                v8::Integer::new_from_unsigned(scope, sib_idx.saturating_sub(1));
                            set_prop(scope, this, "_sc", parent.into());
                            set_prop(scope, this, "_so", new_so.into());
                            set_prop(scope, this, "_ec", parent.into());
                            set_prop(scope, this, "_eo", new_eo.into());
                            register_live_range_node(scope, global, this, parent.into());
                        }
                    }
                } else if get_prop(scope, sc, "insertBefore")
                    .map(|v| v.is_function())
                    .unwrap_or(false)
                {
                    let ref_node = get_prop(scope, sc, "childNodes")
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        .and_then(|kids| kids.get_index(scope, so))
                        .filter(|v| !v.is_undefined())
                        .unwrap_or_else(|| v8::null(scope).into());
                    let _ = call_method(scope, sc, "insertBefore", &[node, ref_node]);
                }
            }
        }
        20 => {
            let Some(node) = req_node_arg(
                scope,
                global,
                &args,
                "Failed to execute 'surroundContents' on 'Range'",
            ) else {
                return;
            };
            if let Some(frag) = call_method(scope, this, "extractContents", &[]) {
                let _ = call_method(scope, node, "appendChild", &[frag]);
                let _ = call_method(scope, this, "insertNode", &[node.into()]);
            }
        }
        21 => {}
        22 => {
            if let Some(r) = get_prop(scope, global, "DOMRect")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                .and_then(|dc| dc.new_instance(scope, &[]))
            {
                rv.set(r.into());
            }
        }
        23 => rv.set(v8::Array::new(scope, 0).into()),
        _ => {}
    }
}

pub(super) fn shadow_root_is_inclusive_ancestor_of_any(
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
            let Some(host) =
                get_prop(sc, cur, "host").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                break;
            };
            let Some(next_root) = call_method(sc, host, "getRootNode", &[])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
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

pub(super) fn lift_composed_endpoint<'s>(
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
        let Some(root) = call_method(sc, node, "getRootNode", &[])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            break;
        };
        if node_type(sc, root) != 11 {
            break;
        }
        if shadow_root_is_inclusive_ancestor_of_any(sc, root, roots) {
            break;
        }
        let Some(host) =
            get_prop(sc, root, "host").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            break;
        };
        let Some(par) =
            get_prop(sc, host, "parentNode").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            break;
        };
        let mut idx: i32 = -1;
        if let Some(kids) =
            get_prop(sc, par, "childNodes").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let len = get_prop(sc, kids, "length")
                .and_then(|v| v.uint32_value(sc))
                .unwrap_or(0);
            for k in 0..len {
                if let Some(ch) = kids.get_index(sc, k) {
                    if ch.strict_equals(host.into()) {
                        idx = k as i32;
                        break;
                    }
                }
            }
        }
        node = par;
        offset = (idx + if end { 1 } else { 0 }) as u32;
    }
    (node, offset)
}

pub(super) fn focus_editing_host_for(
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
            let is_ce =
                get_prop(scope, c, "isContentEditable").is_some_and(|v| v.boolean_value(scope));
            if is_ce {
                started = true;
                top_editable = Some(c);
            } else if started {
                break;
            } else {
                return;
            }
        }
        cur = get_prop(scope, c, "parentNode").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    }
    if let Some(host) = top_editable {
        let doc = get_prop(scope, sel, "_doc").and_then(|v| Local::<v8::Object>::try_from(v).ok());
        let already = doc
            .and_then(|d| get_prop(scope, d, "activeElement"))
            .is_some_and(|ae| ae.strict_equals(host.into()));
        if !already {
            let _ = call_method(scope, host, "focus", &[]);
        }
    }
}

pub(super) fn is_in_flattened_tree(
    scope: &mut v8::PinScope<'_, '_>,
    node: Local<'_, v8::Object>,
) -> bool {
    let mut cur = node;
    for _ in 0..256 {
        let Some(par) =
            get_prop(scope, cur, "parentNode").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            break;
        };
        if node_type(scope, par) == 1 {
            let par_name = get_prop(scope, par, "nodeName")
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            if par_name == "SLOT" {
                let assigned_len = call_method(scope, par, "assignedNodes", &[])
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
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

pub(super) fn sel_cross_tree_range<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    sel_raw: Local<'_, v8::Object>,
    self_obj: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let raw = wm_get(scope, sel_raw, self_obj.into())
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())?;
    let b = raw
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let bo = raw.get_index(scope, 1)?;
    let x = raw
        .get_index(scope, 2)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let tb = call_method(scope, b, "getRootNode", &[])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let xr = call_method(scope, x, "getRootNode", &[])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    if rng_root_nid(scope, global, b) == rng_root_nid(scope, global, x) {
        return None;
    }
    let tb_host = get_prop(scope, tb, "host").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let xr_host = get_prop(scope, xr, "host").and_then(|v| Local::<v8::Object>::try_from(v).ok());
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
    let rc =
        get_prop(scope, global, "Range").and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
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

pub(super) fn is_shadow_including_descendant(
    scope: &mut v8::PinScope<'_, '_>,
    node: Local<'_, v8::Object>,
    ancestor: Local<'_, v8::Object>,
) -> bool {
    let mut cur = node;
    for _ in 0..512 {
        if rng_same(scope, cur.into(), ancestor.into()) {
            return true;
        }
        if let Some(p) =
            get_prop(scope, cur, "parentNode").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            cur = p;
        } else if node_type(scope, cur) == 11 {
            if let Some(h) =
                get_prop(scope, cur, "host").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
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

pub(super) fn adjust_composed_selection_for_pre_remove(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    parent: Local<'_, v8::Object>,
    child: Local<'_, v8::Object>,
    old_idx: u32,
) {
    let Some(sel) = get_prop(scope, global, "document")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|d| get_prop(scope, d, "_selection"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let comp_opt = super::selection_d1n::get_sel_composed(scope, sel);
    let range_opt =
        get_prop(scope, sel, "_range").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let (mut sn, mut so, mut en, mut eo, had_comp) = if let Some((a, b, c, d)) = comp_opt {
        (a, b, c, d, true)
    } else if let Some(r) = range_opt {
        let (Some(a), Some(c)) = (
            get_prop(scope, r, "_sc").and_then(|v| Local::<v8::Object>::try_from(v).ok()),
            get_prop(scope, r, "_ec").and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        ) else {
            return;
        };
        let b = get_prop(scope, r, "_so")
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0);
        let d = get_prop(scope, r, "_eo")
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0);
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
            super::selection_d1n::set_sel_composed(scope, sel, sn, so, en, eo);
        }
        if let Some(r) = range_opt {
            if !had_comp || rng_root_nid(scope, global, sn) == rng_root_nid(scope, global, en) {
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
}
