//! Native WebIDL `Range` and `StaticRange` implementation (Phase D1n-1).
//! Replaces the Range/StaticRange half of `crates/diting_js/js/range_selection.js`.

use super::blob_form_d1e::{call_global, get_prop, set_prop, v8_str};
use super::convert::throw_dom_exception;
use super::dom_shims_d1c::install_hidden_val;
use super::finalize_window::{make_native_fn, new_weak_map, RawCb};
use super::range_ops_d1n::cb_range_method;
use super::value_families::{build_iface, call_method, seal_iface};
use std::collections::HashSet;
use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, PropertyAttribute, ReturnValue};

pub(crate) fn range_d1n_external_refs() -> [RawCb; 6] {
    [
        cb_range_ctor,
        cb_range_getter,
        cb_range_method,
        super::selection_d1n::cb_static_range_ctor,
        cb_rng_cmp,
        cb_rng_node_index,
    ]
}

pub(super) fn node_type(scope: &mut v8::PinScope<'_, '_>, n: Local<'_, v8::Object>) -> i32 {
    get_prop(scope, n, "nodeType")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0)
}

pub(super) fn node_nid(scope: &mut v8::PinScope<'_, '_>, n: Local<'_, v8::Object>) -> i64 {
    get_prop(scope, n, "_nid")
        .filter(|v| v.is_number())
        .and_then(|v| v.integer_value(scope))
        .unwrap_or(-1)
}

pub(super) fn rng_node_length(scope: &mut v8::PinScope<'_, '_>, n: Local<'_, v8::Object>) -> u32 {
    let t = node_type(scope, n);
    if t == 3 || t == 4 || t == 8 || t == 7 {
        let data = get_prop(scope, n, "data")
            .filter(|v| v.boolean_value(scope))
            .or_else(|| get_prop(scope, n, "nodeValue").filter(|v| v.boolean_value(scope)));
        return data
            .map(|v| v.to_rust_string_lossy(scope).encode_utf16().count() as u32)
            .unwrap_or(0);
    }
    get_prop(scope, n, "childNodes")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|cn| get_prop(scope, cn, "length"))
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0)
}

fn call_op_dom_i32(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    cmd: &str,
    a: i64,
    b: &str,
) -> Option<i64> {
    let ops = super::domcore_node_d2::ops_obj(scope, global)?;
    let op_fn =
        get_prop(scope, ops, "op_dom").and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
    let c = v8_str(scope, cmd);
    let av = v8_str(scope, &a.to_string());
    let bv = v8_str(scope, b);
    op_fn
        .call(scope, ops.into(), &[c.into(), av.into(), bv.into()])
        .map(|v| v.to_rust_string_lossy(scope))
        .and_then(|s| s.trim().parse::<i64>().ok())
}

pub(super) fn rng_node_index(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    n: Local<'_, v8::Object>,
) -> u32 {
    let nid = node_nid(scope, n);
    if nid >= 0 {
        if let Some(idx) = call_op_dom_i32(scope, global, "node_index", nid, "") {
            if idx >= 0 {
                return idx as u32;
            }
        }
    }
    let Some(par) =
        get_prop(scope, n, "parentNode").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return 0;
    };
    if let Some(kids) =
        get_prop(scope, par, "childNodes").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let len = get_prop(scope, kids, "length")
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0);
        for i in 0..len {
            if let Some(ch) = kids.get_index(scope, i) {
                if rng_same(scope, ch, n.into()) {
                    return i;
                }
            }
        }
    }
    0
}

pub(super) fn rng_same(
    scope: &mut v8::PinScope<'_, '_>,
    a: Local<'_, v8::Value>,
    b: Local<'_, v8::Value>,
) -> bool {
    if a.strict_equals(b) {
        return true;
    }
    if let (Ok(ao), Ok(bo)) = (
        Local::<v8::Object>::try_from(a),
        Local::<v8::Object>::try_from(b),
    ) {
        if let (Some(na), Some(nb)) = (
            get_prop(scope, ao, "_nid").filter(|v| v.is_number()),
            get_prop(scope, bo, "_nid").filter(|v| v.is_number()),
        ) {
            return na.strict_equals(nb);
        }
    }
    false
}

pub(super) fn rng_root_nid(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    n: Local<'_, v8::Object>,
) -> Option<i64> {
    let nid = node_nid(scope, n);
    if nid < 0 {
        return None;
    }
    if let Some(r) = call_op_dom_i32(scope, global, "node_root", nid, "") {
        return Some(r);
    }
    let nid_v = get_prop(scope, n, "_nid").filter(|v| v.is_number())?;
    let op = v8_str(scope, "node_root");
    let r = call_global(scope, global, "_dom", &[op.into(), nid_v])?;
    r.number_value(scope).map(|x| x as i64)
}

pub(super) fn rng_ancestor_nids(
    scope: &mut v8::PinScope<'_, '_>,
    n: Local<'_, v8::Object>,
) -> HashSet<i64> {
    let mut set = HashSet::new();
    let mut cur: Option<Local<v8::Object>> = Some(n);
    for _ in 0..4096 {
        let Some(c) = cur else {
            break;
        };
        set.insert(node_nid(scope, c));
        cur = get_prop(scope, c, "parentNode").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    }
    set
}

fn nid_chain(
    scope: &mut v8::PinScope<'_, '_>,
    ops: Local<'_, v8::Object>,
    pn_fn: Local<'_, v8::Function>,
    start: i32,
) -> Vec<i32> {
    let mut chain = Vec::with_capacity(16);
    let mut cur = start;
    for _ in 0..4096 {
        chain.push(cur);
        let nv: Local<v8::Value> = v8::Integer::new(scope, cur).into();
        let Some(pid) = pn_fn
            .call(scope, ops.into(), &[nv])
            .filter(|v| v.is_number())
            .and_then(|v| v.int32_value(scope))
            .filter(|&id| id >= 0 && id != cur)
        else {
            break;
        };
        cur = pid;
    }
    chain
}

fn child_index_in_ops(
    scope: &mut v8::PinScope<'_, '_>,
    ops: Local<'_, v8::Object>,
    cn_fn: Local<'_, v8::Function>,
    parent_nid: i32,
    child_nid: i32,
) -> Option<u32> {
    let pv: Local<v8::Value> = v8::Integer::new(scope, parent_nid).into();
    let arr = cn_fn
        .call(scope, ops.into(), &[pv])
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())?;
    let len = arr.length();
    (0..len).find(|&i| {
        arr.get_index(scope, i)
            .filter(|v| v.is_number())
            .and_then(|v| v.int32_value(scope))
            == Some(child_nid)
    })
}

/// Compares two boundary points `(na, oa)` and `(nb, ob)` within the same tree.
/// Returns `None` if `na` and `nb` do not share a tree root, otherwise `Some(-1 | 0 | 1)`.
pub(super) fn rng_cmp_same_tree(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    na: Local<'_, v8::Object>,
    oa: u32,
    nb: Local<'_, v8::Object>,
    ob: u32,
) -> Option<i32> {
    if rng_same(scope, na.into(), nb.into()) {
        return Some(if oa < ob {
            -1
        } else if oa > ob {
            1
        } else {
            0
        });
    }
    let nid_a = node_nid(scope, na) as i32;
    let nid_b = node_nid(scope, nb) as i32;
    if nid_a >= 0 && nid_b >= 0 && nid_a != nid_b {
        if let Some(ops) = super::domcore_node_d2::ops_obj(scope, global) {
            if let (Some(pn_fn), Some(cn_fn)) = (
                get_prop(scope, ops, "op_parent_node")
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
                get_prop(scope, ops, "op_child_nodes")
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
            ) {
                let ca = nid_chain(scope, ops, pn_fn, nid_a);
                let cb = nid_chain(scope, ops, pn_fn, nid_b);
                if ca.last() != cb.last() {
                    return None;
                }
                let mut ia = ca.len();
                let mut ib = cb.len();
                while ia > 0 && ib > 0 && ca[ia - 1] == cb[ib - 1] {
                    ia -= 1;
                    ib -= 1;
                }
                if ia == 0 && ib == 0 {
                    return Some(if oa < ob {
                        -1
                    } else if oa > ob {
                        1
                    } else {
                        0
                    });
                }
                if ia == 0 {
                    let child_b = cb[ib - 1];
                    let idx = child_index_in_ops(scope, ops, cn_fn, nid_a, child_b).unwrap_or(0);
                    return Some(if idx < oa { 1 } else { -1 });
                }
                if ib == 0 {
                    let child_a = ca[ia - 1];
                    let idx = child_index_in_ops(scope, ops, cn_fn, nid_b, child_a).unwrap_or(0);
                    return Some(if idx < ob { -1 } else { 1 });
                }
                let lca = ca[ia];
                let child_a = ca[ia - 1];
                let child_b = cb[ib - 1];
                let pv: Local<v8::Value> = v8::Integer::new(scope, lca).into();
                if let Some(arr) = cn_fn
                    .call(scope, ops.into(), &[pv])
                    .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                {
                    let len = arr.length();
                    for i in 0..len {
                        if let Some(cid) = arr
                            .get_index(scope, i)
                            .filter(|v| v.is_number())
                            .and_then(|v| v.int32_value(scope))
                        {
                            if cid == child_a {
                                return Some(-1);
                            }
                            if cid == child_b {
                                return Some(1);
                            }
                        }
                    }
                }
                return Some(0);
            }
        }
    }
    if !super::selection_text_d1n::same_tree_root(scope, global, na, nb) {
        return None;
    }
    Some(rng_cmp_slow(scope, global, na, oa, nb, ob))
}

pub(super) fn rng_order(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    a: Local<'_, v8::Object>,
    b: Local<'_, v8::Object>,
) -> i32 {
    if rng_same(scope, a.into(), b.into()) {
        return 0;
    }
    if let Some(c) = rng_cmp_same_tree(scope, global, a, 0, b, 0) {
        return c;
    }
    let Some(na) = get_prop(scope, a, "_nid") else {
        return 0;
    };
    let Some(nb) = get_prop(scope, b, "_nid") else {
        return 0;
    };
    let op = v8_str(scope, "compare_order");
    call_global(scope, global, "_dom", &[op.into(), na, nb])
        .and_then(|v| v.number_value(scope))
        .map(|x| x as i32)
        .unwrap_or(0)
}

fn rng_cmp_slow(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    na: Local<'_, v8::Object>,
    oa: u32,
    nb: Local<'_, v8::Object>,
    ob: u32,
) -> i32 {
    let mut ca: Vec<Local<v8::Object>> = Vec::new();
    let mut cur = Some(na);
    for _ in 0..4096 {
        let Some(c) = cur else { break };
        ca.push(c);
        cur = get_prop(scope, c, "parentNode").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    }
    let mut cb: Vec<Local<v8::Object>> = Vec::new();
    let mut cur = Some(nb);
    for _ in 0..4096 {
        let Some(c) = cur else { break };
        cb.push(c);
        cur = get_prop(scope, c, "parentNode").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    }
    let mut ia = ca.len();
    let mut ib = cb.len();
    while ia > 0 && ib > 0 && rng_same(scope, ca[ia - 1].into(), cb[ib - 1].into()) {
        ia -= 1;
        ib -= 1;
    }
    if ia == 0 && ib == 0 {
        return oa.cmp(&ob) as i32;
    }
    if ia == 0 {
        let idx = rng_node_index(scope, global, cb[ib - 1]);
        return if idx < oa { 1 } else { -1 };
    }
    if ib == 0 {
        let idx = rng_node_index(scope, global, ca[ia - 1]);
        return if idx < ob { -1 } else { 1 };
    }
    if ia < ca.len() {
        let lca = ca[ia];
        for ch in rng_kid_list(scope, lca) {
            if rng_same(scope, ch.into(), ca[ia - 1].into()) {
                return -1;
            }
            if rng_same(scope, ch.into(), cb[ib - 1].into()) {
                return 1;
            }
        }
    }
    0
}

pub(super) fn rng_cmp(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    na: Local<'_, v8::Object>,
    oa: u32,
    nb: Local<'_, v8::Object>,
    ob: u32,
) -> i32 {
    rng_cmp_same_tree(scope, global, na, oa, nb, ob).unwrap_or(-1)
}

/// Compares two boundary points in WHATWG DOM shadow-including tree order
/// (where a host's shadow root subtree precedes its light children).
fn shadow_chain<'s>(
    sc: &mut v8::PinScope<'s, '_>,
    start: Local<'_, v8::Object>,
) -> Vec<(Local<'s, v8::Object>, bool)> {
    let mut out = Vec::new();
    let mut cur = v8::Local::new(sc, start);
    for _ in 0..4096 {
        if let Some(p) =
            get_prop(sc, cur, "parentNode").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            out.push((cur, false));
            cur = p;
        } else if node_type(sc, cur) == 11 {
            if let Some(h) =
                get_prop(sc, cur, "host").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                out.push((cur, true));
                cur = h;
            } else {
                out.push((cur, false));
                break;
            }
        } else {
            out.push((cur, false));
            break;
        }
    }
    out
}

pub(super) fn shadow_including_cmp(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    na: Local<'_, v8::Object>,
    oa: u32,
    nb: Local<'_, v8::Object>,
    ob: u32,
) -> i32 {
    if let Some(c) = rng_cmp_same_tree(scope, global, na, oa, nb, ob) {
        return c;
    }
    let ca = shadow_chain(scope, na);
    let cb = shadow_chain(scope, nb);
    let mut ia = ca.len();
    let mut ib = cb.len();
    while ia > 0 && ib > 0 && rng_same(scope, ca[ia - 1].0.into(), cb[ib - 1].0.into()) {
        ia -= 1;
        ib -= 1;
    }
    if ia == 0 && ib == 0 {
        return oa.cmp(&ob) as i32;
    }
    if ia == 0 {
        let (child_b, is_sr_b) = cb[ib - 1];
        if is_sr_b {
            // Host's shadow tree precedes host's light children; (host, oa) is after shadow tree if oa > 0?
            // Actually host comes BEFORE its shadowRoot in tree order, so (host, 0) < shadowRoot?
            // Wait: if oa == 0, (host, 0) is BEFORE shadow tree or AFTER? In Selection-getComposedRanges:
            // light children come AFTER shadowRoot; (host, 0) is before light children.
            // If is_sr_b, shadow tree is inside host: check oa == 0 -> -1 else 1.
            return if oa == 0 { -1 } else { 1 };
        }
        let idx = rng_node_index(scope, global, child_b);
        return if idx < oa { 1 } else { -1 };
    }
    if ib == 0 {
        let (child_a, is_sr_a) = ca[ia - 1];
        if is_sr_a {
            return if ob == 0 { 1 } else { -1 };
        }
        let idx = rng_node_index(scope, global, child_a);
        return if idx < ob { -1 } else { 1 };
    }
    let (child_a, is_sr_a) = ca[ia - 1];
    let (child_b, is_sr_b) = cb[ib - 1];
    if is_sr_a && !is_sr_b {
        return -1;
    }
    if !is_sr_a && is_sr_b {
        return 1;
    }
    let idx_a = rng_node_index(scope, global, child_a);
    let idx_b = rng_node_index(scope, global, child_b);
    idx_a.cmp(&idx_b) as i32
}

pub(super) fn range_realm_priv<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k = v8::String::new_from_one_byte(
        scope,
        b"diting:range_realm_win",
        v8::NewStringType::Internalized,
    )
    .unwrap();
    v8::Private::for_api(scope, Some(k))
}

pub(super) fn latch_range_realm_from_doc(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    range: Local<'_, v8::Object>,
    doc_val: Local<'_, v8::Value>,
) {
    let pk = range_realm_priv(scope);
    if range
        .get_private(scope, pk)
        .is_some_and(|v| v.is_object() && !v.is_null())
    {
        return;
    }
    if let Ok(d) = Local::<v8::Object>::try_from(doc_val) {
        let win = get_prop(scope, d, "_win")
            .or_else(|| {
                get_prop(scope, d, "_iframeEl")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .and_then(|el| get_prop(scope, el, "_iframeWin"))
            })
            .or_else(|| get_prop(scope, d, "defaultView"))
            .filter(|v| v.is_object() && !v.is_null() && !v.strict_equals(global.into()));
        if let Some(w) = win {
            let _ = range.set_private(scope, pk, w);
        }
    }
}

pub(super) fn rng_check_offset(
    scope: &mut v8::PinScope<'_, '_>,
    n: Local<'_, v8::Object>,
    o: f64,
) -> bool {
    if node_type(scope, n) == 10 {
        throw_dom_exception(
            scope,
            "Range boundary cannot be a DocumentType",
            "InvalidNodeTypeError",
        );
        return false;
    }
    let len = rng_node_length(scope, n) as f64;
    if o < 0.0 || o > len || o.is_nan() {
        throw_dom_exception(scope, "Range offset out of bounds", "IndexSizeError");
        return false;
    }
    true
}

pub(super) fn rng_kid_list<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    n: Local<'_, v8::Object>,
) -> Vec<Local<'s, v8::Object>> {
    let mut out = Vec::new();
    let Some(kids) =
        get_prop(scope, n, "childNodes").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return out;
    };
    let len = get_prop(scope, kids, "length")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    for i in 0..len {
        if let Some(k) = kids
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            out.push(k);
        }
    }
    out
}

use super::selection_text_d1n::slice_utf16 as slice_utf16_raw;

pub(super) fn slice_utf16(s: &str, start: usize, end: Option<usize>) -> String {
    slice_utf16_raw(s, start as i32, end.map(|e| e as i32).unwrap_or(-1))
}

pub(super) fn common_ancestor<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    sc: Local<'_, v8::Object>,
    ec: Local<'s, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let set_a = rng_ancestor_nids(scope, sc);
    let mut cur: Option<Local<'s, v8::Object>> = Some(ec);
    for _ in 0..4096 {
        let c = cur?;
        if set_a.contains(&node_nid(scope, c)) {
            return Some(c);
        }
        cur = get_prop(scope, c, "parentNode").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    }
    None
}

pub(super) fn walk_range_text(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    node: Local<'_, v8::Object>,
    start: (Local<'_, v8::Object>, u32),
    end: (Local<'_, v8::Object>, u32),
    out: &mut String,
) {
    walk_range_text_depth(scope, global, node, start, end, out, 0);
}

fn walk_range_text_depth(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    node: Local<'_, v8::Object>,
    start: (Local<'_, v8::Object>, u32),
    end: (Local<'_, v8::Object>, u32),
    out: &mut String,
    depth: usize,
) {
    if depth >= 256 || scope.is_execution_terminating() {
        return;
    }
    let (sc, so) = start;
    let (ec, eo) = end;
    let t = node_type(scope, node);
    if (t == 3 || t == 4)
        && !rng_same(scope, node.into(), sc.into())
        && !rng_same(scope, node.into(), ec.into())
        && rng_cmp(scope, global, node, 0, sc, so) >= 0
    {
        let nlen = rng_node_length(scope, node);
        if rng_cmp(scope, global, node, nlen, ec, eo) <= 0 {
            if let Some(d) = get_prop(scope, node, "data").filter(|v| v.boolean_value(scope)) {
                out.push_str(&d.to_rust_string_lossy(scope));
            }
        }
    }
    if let Some(kids) =
        get_prop(scope, node, "childNodes").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let len = get_prop(scope, kids, "length")
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0)
            .min(100_000);
        for i in 0..len {
            if (i & 0x3ff) == 0 && scope.is_execution_terminating() {
                break;
            }
            if let Some(ch) = kids
                .get_index(scope, i)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                walk_range_text_depth(scope, global, ch, start, end, out, depth + 1);
            }
        }
    }
}

pub(crate) use super::selection_text_d1n::{
    adjust_ranges_for_replace_data, register_live_range_node,
};

unsafe extern "C" fn cb_range_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let d = get_prop(scope, global, "document")
        .filter(|v| !v.is_undefined())
        .unwrap_or_else(|| v8::null(scope).into());
    let zero: Local<v8::Value> = v8::Integer::new(scope, 0).into();
    let k_sc = v8_str(scope, "_sc");
    let k_so = v8_str(scope, "_so");
    let k_ec = v8_str(scope, "_ec");
    let k_eo = v8_str(scope, "_eo");
    let _ = this.define_own_property(scope, k_sc.into(), d, PropertyAttribute::DONT_ENUM);
    let _ = this.define_own_property(scope, k_so.into(), zero, PropertyAttribute::DONT_ENUM);
    let _ = this.define_own_property(scope, k_ec.into(), d, PropertyAttribute::DONT_ENUM);
    let _ = this.define_own_property(scope, k_eo.into(), zero, PropertyAttribute::DONT_ENUM);
    if let Some(inc) = super::iframe_nav_d1n::active_incumbent_window(scope, global) {
        if !inc.strict_equals(global.into()) {
            let pk = range_realm_priv(scope);
            let _ = this.set_private(scope, pk, inc.into());
        }
    }
    rv.set(this.into());
}

// 0: startContainer, 1: startOffset, 2: endContainer, 3: endOffset, 4: collapsed, 5: commonAncestorContainer
unsafe extern "C" fn cb_range_getter(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let op = args.data().int32_value(scope).unwrap_or(-1);
    match op {
        0 => {
            if let Some(v) = get_prop(scope, this, "_sc") {
                rv.set(v);
            }
        }
        1 => {
            if let Some(v) = get_prop(scope, this, "_so") {
                rv.set(v);
            }
        }
        2 => {
            if let Some(v) = get_prop(scope, this, "_ec") {
                rv.set(v);
            }
        }
        3 => {
            if let Some(v) = get_prop(scope, this, "_eo") {
                rv.set(v);
            }
        }
        4 => {
            let sc = get_prop(scope, this, "_sc").unwrap_or_else(|| v8::undefined(scope).into());
            let ec = get_prop(scope, this, "_ec").unwrap_or_else(|| v8::undefined(scope).into());
            let so = get_prop(scope, this, "_so").unwrap_or_else(|| v8::undefined(scope).into());
            let eo = get_prop(scope, this, "_eo").unwrap_or_else(|| v8::undefined(scope).into());
            let c = rng_same(scope, sc, ec) && so.strict_equals(eo);
            rv.set(v8::Boolean::new(scope, c).into());
        }
        5 => {
            let sc =
                get_prop(scope, this, "_sc").and_then(|v| Local::<v8::Object>::try_from(v).ok());
            let ec =
                get_prop(scope, this, "_ec").and_then(|v| Local::<v8::Object>::try_from(v).ok());
            if let (Some(sc), Some(ec)) = (sc, ec) {
                if let Some(cac) = common_ancestor(scope, sc, ec) {
                    rv.set(cac.into());
                    return;
                }
            }
            rv.set(v8::null(scope).into());
        }
        _ => {}
    }
}

unsafe extern "C" fn cb_rng_cmp(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let (Ok(na), Ok(nb)) = (
        Local::<v8::Object>::try_from(args.get(0)),
        Local::<v8::Object>::try_from(args.get(2)),
    ) else {
        rv.set(v8::Integer::new(scope, 0).into());
        return;
    };
    let oa = args.get(1).uint32_value(scope).unwrap_or(0);
    let ob = args.get(3).uint32_value(scope).unwrap_or(0);
    let c = rng_cmp(scope, global, na, oa, nb, ob);
    rv.set(v8::Integer::new(scope, c).into());
}

unsafe extern "C" fn cb_rng_node_index(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Ok(n) = Local::<v8::Object>::try_from(args.get(0)) else {
        rv.set(v8::Integer::new(scope, 0).into());
        return;
    };
    let idx = rng_node_index(scope, global, n);
    rv.set(v8::Integer::new_from_unsigned(scope, idx).into());
}

fn def_getter(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    proto: Local<v8::Object>,
    name: &str,
    cb: RawCb,
    op: i32,
) {
    let Some(obj_ctor) =
        get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let dv = v8::Integer::new(scope, op);
    let gn = format!("get {name}");
    if let Some(gf) = make_native_fn(scope, cb, &gn, 0, Some(dv.into())) {
        let desc = v8::Object::new(scope);
        let tr = v8::Boolean::new(scope, true);
        set_prop(scope, desc, "get", gf.into());
        set_prop(scope, desc, "enumerable", tr.into());
        set_prop(scope, desc, "configurable", tr.into());
        let k = v8_str(scope, name);
        let _ = call_method(
            scope,
            obj_ctor,
            "defineProperty",
            &[proto.into(), k.into(), desc.into()],
        );
    }
}

pub(super) fn install_range_and_static_range(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
) {
    let has_od = get_prop(scope, global, "__diting_ownerDocs")
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false);
    if !has_od {
        if let Some(wm) = new_weak_map(scope, global) {
            let k = v8_str(scope, "__diting_ownerDocs");
            let _ = global.define_own_property(
                scope,
                k.into(),
                wm.into(),
                PropertyAttribute::DONT_ENUM,
            );
        }
    }

    if let Some((ctor, proto)) = build_iface(scope, global, "Range", 0, cb_range_ctor, None) {
        for (name, op) in [
            ("startContainer", 0),
            ("startOffset", 1),
            ("endContainer", 2),
            ("endOffset", 3),
            ("collapsed", 4),
            ("commonAncestorContainer", 5),
        ] {
            def_getter(scope, global, proto, name, cb_range_getter, op);
        }
        let methods: [(&str, i32, i32); 24] = [
            ("setStart", 2, 0),
            ("setEnd", 2, 1),
            ("setStartBefore", 1, 2),
            ("setStartAfter", 1, 3),
            ("setEndBefore", 1, 4),
            ("setEndAfter", 1, 5),
            ("collapse", 0, 6),
            ("selectNode", 1, 7),
            ("selectNodeContents", 1, 8),
            ("comparePoint", 2, 9),
            ("isPointInRange", 2, 10),
            ("compareBoundaryPoints", 2, 11),
            ("intersectsNode", 1, 12),
            ("cloneRange", 0, 13),
            ("createContextualFragment", 1, 14),
            ("toString", 0, 15),
            ("cloneContents", 0, 16),
            ("extractContents", 0, 17),
            ("deleteContents", 0, 18),
            ("insertNode", 1, 19),
            ("surroundContents", 1, 20),
            ("detach", 0, 21),
            ("getBoundingClientRect", 0, 22),
            ("getClientRects", 0, 23),
        ];
        for (name, len, op) in methods {
            let dv = v8::Integer::new(scope, op);
            if let Some(f) = make_native_fn(scope, cb_range_method, name, len, Some(dv.into())) {
                let k = v8_str(scope, name);
                let _ =
                    proto.define_own_property(scope, k.into(), f.into(), PropertyAttribute::NONE);
                if matches!(op, 0..=5 | 7..=12) {
                    super::finalize_ladders::mark_self_arity(
                        scope, f, "Range", name, len as u8, false,
                    );
                }
            }
        }
        for (k, v) in [
            ("START_TO_START", 0),
            ("START_TO_END", 1),
            ("END_TO_END", 2),
            ("END_TO_START", 3),
        ] {
            let ks = v8_str(scope, k);
            let iv = v8::Integer::new(scope, v);
            let _ = ctor.define_own_property(
                scope,
                ks.into(),
                iv.into(),
                PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_DELETE,
            );
            let _ = proto.define_own_property(scope, ks.into(), iv.into(), PropertyAttribute::NONE);
        }
        seal_iface(scope, ctor, proto);
    }

    if let Some((ctor, proto)) = build_iface(
        scope,
        global,
        "StaticRange",
        1,
        super::selection_d1n::cb_static_range_ctor,
        None,
    ) {
        for (name, op) in [
            ("startContainer", 0),
            ("startOffset", 1),
            ("endContainer", 2),
            ("endOffset", 3),
            ("collapsed", 4),
        ] {
            def_getter(scope, global, proto, name, cb_range_getter, op);
        }
        seal_iface(scope, ctor, proto);
    }

    if let Some(f) = make_native_fn(scope, cb_rng_cmp, "_rngCmp", 4, None) {
        install_hidden_val(scope, global, "_rngCmp", f.into());
    }
    if let Some(f) = make_native_fn(scope, cb_rng_node_index, "_rngNodeIndex", 1, None) {
        install_hidden_val(scope, global, "_rngNodeIndex", f.into());
    }
}

// ============================================================================
// Selection.prototype.modify() (moved from selection_text_d1n.rs)
// ============================================================================

fn node_name_str(scope: &mut v8::PinScope<'_, '_>, n: Local<'_, v8::Object>) -> String {
    get_prop(scope, n, "nodeName")
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default()
}

fn editing_host_of<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    node: Local<'s, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let mut cur: Option<Local<v8::Object>> = Some(node);
    let mut top: Option<Local<v8::Object>> = None;
    let mut started = false;
    for _ in 0..128 {
        let c = cur?;
        if node_type(scope, c) == 1 {
            let is_ce =
                get_prop(scope, c, "isContentEditable").is_some_and(|v| v.boolean_value(scope));
            if is_ce {
                started = true;
                top = Some(c);
            } else if started {
                break;
            } else {
                return None;
            }
        }
        cur = get_prop(scope, c, "parentNode").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    }
    top
}

enum FlowEntry<'s> {
    Text(Local<'s, v8::Object>, i64, u32), // node, line_block_nid, line_seq
}

fn collect_flow_texts<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    node: Local<'s, v8::Object>,
    editable_only: bool,
    cur_blk: i64,
    line_seq: &mut u32,
    out: &mut Vec<FlowEntry<'s>>,
    depth: usize,
) {
    if depth >= 128 || out.len() >= 4096 || scope.is_execution_terminating() {
        return;
    }
    let nt = node_type(scope, node);
    let mut next_blk = cur_blk;
    if nt == 1 {
        let tn = node_name_str(scope, node);
        if matches!(
            tn.as_str(),
            "SCRIPT" | "STYLE" | "TEMPLATE" | "NOSCRIPT" | "HEAD" | "TITLE" | "META" | "LINK"
        ) {
            return;
        }
        if tn == "BR" {
            *line_seq += 1;
            return;
        }
        if editable_only
            && !get_prop(scope, node, "isContentEditable").is_some_and(|v| v.boolean_value(scope))
        {
            return;
        }
        if super::selection_text_d1n::sel_is_block(scope, node)
            || matches!(tn.as_str(), "TD" | "TH" | "TR" | "CAPTION")
        {
            next_blk = node_nid(scope, node);
            *line_seq += 1;
        }
    } else if nt == 3 || nt == 4 {
        let data = get_prop(scope, node, "data")
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        if editable_only || !data.trim().is_empty() {
            out.push(FlowEntry::Text(node, cur_blk, *line_seq));
        }
        return;
    }
    if let Some(kids) =
        get_prop(scope, node, "childNodes").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let len = get_prop(scope, kids, "length")
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0)
            .min(4096);
        for i in 0..len {
            if let Some(ch) = kids
                .get_index(scope, i)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                collect_flow_texts(scope, ch, editable_only, next_blk, line_seq, out, depth + 1);
            }
        }
    }
}

fn word_class(u: u16) -> u8 {
    // 0: whitespace/punct, 1: Hangul, 2: other alphanumeric/_
    let Some(c) = char::from_u32(u as u32) else {
        return 0;
    };
    if matches!(u, 0xAC00..=0xD7A3 | 0x1100..=0x11FF | 0x3130..=0x318F) {
        1
    } else if c.is_alphanumeric() || c == '_' {
        2
    } else {
        0
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn sel_modify_impl<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    sel: Local<'_, v8::Object>,
    fn_obj: Local<'s, v8::Object>,
    cur_off: u32,
    alter_lc: &str,
    dir_lc: &str,
    gran_lc: &str,
) {
    if !matches!(alter_lc, "move" | "extend") {
        return;
    }
    let is_visual = matches!(dir_lc, "left" | "right");
    let forward = match dir_lc {
        "forward" | "right" => true,
        "backward" | "left" => false,
        _ => return,
    };
    let apply_target = |sc: &mut v8::PinScope<'_, '_>, node: Local<'_, v8::Object>, off: u32| {
        let ov = v8::Integer::new_from_unsigned(sc, off);
        if alter_lc == "move" {
            let _ = call_method(sc, sel, "collapse", &[node.into(), ov.into()]);
        } else {
            let _ = call_method(sc, sel, "extend", &[node.into(), ov.into()]);
        }
    };

    let edit_host = editing_host_of(scope, fn_obj);
    let editable_only = edit_host.is_some();
    let doc = get_prop(scope, sel, "_doc")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .or_else(|| {
            get_prop(scope, global, "document").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        });
    let root = edit_host.unwrap_or_else(|| {
        doc.and_then(|d| get_prop(scope, d, "body"))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .or(doc)
            .unwrap_or(fn_obj)
    });
    let mut entries = Vec::new();
    let mut seq = 0u32;
    let init_blk = node_nid(scope, root);
    collect_flow_texts(
        scope,
        root,
        editable_only,
        init_blk,
        &mut seq,
        &mut entries,
        0,
    );

    let is_tn = matches!(node_type(scope, fn_obj), 3 | 4);
    let (cur_node, cur_u32, cur_idx_opt) = if is_tn {
        let idx = entries.iter().position(|e| {
            let FlowEntry::Text(t, _, _) = e;
            rng_same(scope, (*t).into(), fn_obj.into())
        });
        (fn_obj, cur_off, idx)
    } else if !entries.is_empty() {
        let idx = if forward { 0 } else { entries.len() - 1 };
        let FlowEntry::Text(t, _, _) = entries[idx];
        let o = if forward {
            0
        } else {
            rng_node_length(scope, t)
        };
        (t, o, Some(idx))
    } else {
        return;
    };

    let data = get_prop(scope, cur_node, "data")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let units: Vec<u16> = data.encode_utf16().collect();
    let len = units.len() as u32;

    match gran_lc {
        "character" => {
            if is_visual {
                let base_rtl = super::selection_d1n::paragraph_is_rtl(scope, cur_node, &units);
                let cur_nid = node_nid(scope, cur_node) as i32;
                let vpk = super::selection_d1n::sel_vis_k_priv(scope);
                let prev_k = sel
                    .get_private(scope, vpk)
                    .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                    .and_then(|a| {
                        let n = a.get_index(scope, 0)?.int32_value(scope)?;
                        let o = a.get_index(scope, 1)?.uint32_value(scope)?;
                        let k = a.get_index(scope, 2)?.uint32_value(scope)? as usize;
                        (n == cur_nid && o == cur_u32).then_some(k)
                    });
                if let Some((next_off, next_k)) = super::selection_d1n::bidi_visual_char_step(
                    &units, cur_u32, forward, base_rtl, prev_k,
                ) {
                    apply_target(scope, cur_node, next_off);
                    let arr = v8::Array::new(scope, 3);
                    arr.set_index(scope, 0, v8::Integer::new(scope, cur_nid).into());
                    arr.set_index(
                        scope,
                        1,
                        v8::Integer::new_from_unsigned(scope, next_off).into(),
                    );
                    arr.set_index(
                        scope,
                        2,
                        v8::Integer::new_from_unsigned(scope, next_k as u32).into(),
                    );
                    let _ = sel.set_private(scope, vpk, arr.into());
                    return;
                }
            } else if forward && cur_u32 < len {
                apply_target(scope, cur_node, cur_u32 + 1);
                return;
            } else if !forward && cur_u32 > 0 {
                apply_target(scope, cur_node, cur_u32 - 1);
                return;
            }
            if let Some(idx) = cur_idx_opt {
                if forward && idx + 1 < entries.len() {
                    let FlowEntry::Text(nxt, _, _) = entries[idx + 1];
                    apply_target(scope, nxt, 0);
                } else if !forward && idx > 0 {
                    let FlowEntry::Text(prev, _, _) = entries[idx - 1];
                    let plen = rng_node_length(scope, prev);
                    apply_target(scope, prev, plen);
                }
            }
        }
        "word" => {
            if forward {
                let mut i = (cur_u32 as usize).min(units.len());
                while i < units.len() && word_class(units[i]) == 0 {
                    i += 1;
                }
                if i < units.len() {
                    let cls = word_class(units[i]);
                    while i < units.len() && word_class(units[i]) == cls {
                        i += 1;
                    }
                }
                if i as u32 > cur_u32 {
                    apply_target(scope, cur_node, i as u32);
                } else if let Some(idx) = cur_idx_opt {
                    if idx + 1 < entries.len() {
                        let FlowEntry::Text(nxt, _, _) = entries[idx + 1];
                        let nlen = rng_node_length(scope, nxt);
                        apply_target(scope, nxt, nlen);
                    }
                }
            } else {
                let mut i = (cur_u32 as usize).min(units.len());
                while i > 0 && word_class(units[i - 1]) == 0 {
                    i -= 1;
                }
                if i > 0 {
                    let cls = word_class(units[i - 1]);
                    while i > 0 && word_class(units[i - 1]) == cls {
                        i -= 1;
                    }
                }
                if (i as u32) < cur_u32 {
                    apply_target(scope, cur_node, i as u32);
                } else if let Some(idx) = cur_idx_opt {
                    if idx > 0 {
                        let FlowEntry::Text(prev, _, _) = entries[idx - 1];
                        apply_target(scope, prev, 0);
                    }
                }
            }
        }
        "line" | "paragraph" | "sentence" => {
            if let Some(idx) = cur_idx_opt {
                let FlowEntry::Text(_, cur_blk, cur_line) = entries[idx];
                if forward {
                    if let Some(FlowEntry::Text(nxt, _, _)) = entries[(idx + 1)..]
                        .iter()
                        .find(|FlowEntry::Text(_, b, l)| *b != cur_blk || *l != cur_line)
                    {
                        let nlen = rng_node_length(scope, *nxt);
                        let target_off = cur_u32.min(nlen);
                        apply_target(scope, *nxt, target_off);
                    } else {
                        apply_target(scope, cur_node, len);
                    }
                } else if let Some(FlowEntry::Text(prev, _, _)) = entries[..idx]
                    .iter()
                    .rev()
                    .find(|FlowEntry::Text(_, b, l)| *b != cur_blk || *l != cur_line)
                {
                    let plen = rng_node_length(scope, *prev);
                    let target_off = cur_u32.min(plen);
                    apply_target(scope, *prev, target_off);
                } else {
                    apply_target(scope, cur_node, 0);
                }
            }
        }
        "lineboundary" | "paragraphboundary" | "sentenceboundary" => {
            apply_target(scope, cur_node, if forward { len } else { 0 });
        }
        "documentboundary" if !entries.is_empty() => {
            if forward {
                let FlowEntry::Text(last, _, _) = *entries.last().unwrap();
                let llen = rng_node_length(scope, last);
                apply_target(scope, last, llen);
            } else {
                let FlowEntry::Text(first, _, _) = entries[0];
                apply_target(scope, first, 0);
            }
        }
        _ => {}
    }
}
