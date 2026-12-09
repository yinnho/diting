//! Native WebIDL `Range` and `StaticRange` implementation (Phase D1n-1).
//! Replaces the Range/StaticRange half of `crates/diting_js/js/range_selection.js`.

use super::blob_form_d1e::{call_global, get_prop, set_prop, v8_str};
use super::convert::{throw_dom_exception, throw_type_error};
use super::dom_shims_d1c::install_hidden_val;
use super::finalize_window::{make_native_fn, new_weak_map, RawCb};
use super::value_families::{build_iface, call_method, is_instance_of_global, seal_iface};
use std::collections::HashSet;
use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, PropertyAttribute, ReturnValue};

pub(crate) fn range_d1n_external_refs() -> [RawCb; 6] {
    [
        cb_range_ctor,
        cb_range_getter,
        cb_range_method,
        cb_static_range_ctor,
        cb_rng_cmp,
        cb_rng_node_index,
    ]
}

fn node_type(scope: &mut v8::PinScope<'_, '_>, n: Local<'_, v8::Object>) -> i32 {
    get_prop(scope, n, "nodeType")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0)
}

pub(super) fn node_nid(scope: &mut v8::PinScope<'_, '_>, n: Local<'_, v8::Object>) -> i64 {
    get_prop(scope, n, "_nid")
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

pub(super) fn rng_node_index(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    n: Local<'_, v8::Object>,
) -> u32 {
    let has_parent = get_prop(scope, n, "parentNode")
        .map(|v| !v.is_null() && !v.is_undefined())
        .unwrap_or(false);
    if !has_parent {
        return 0;
    }
    let Some(nid_v) = get_prop(scope, n, "_nid") else {
        return 0;
    };
    let op = v8_str(scope, "node_index");
    call_global(scope, global, "_dom", &[op.into(), nid_v])
        .and_then(|v| v.number_value(scope))
        .map(|x| x as u32)
        .unwrap_or(0)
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
        if let (Some(na), Some(nb)) = (get_prop(scope, ao, "_nid"), get_prop(scope, bo, "_nid")) {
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
    let nid_v = get_prop(scope, n, "_nid")?;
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

pub(super) fn rng_order(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    a: Local<'_, v8::Object>,
    b: Local<'_, v8::Object>,
) -> i32 {
    if rng_same(scope, a.into(), b.into()) {
        return 0;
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

pub(super) fn rng_cmp(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    na: Local<'_, v8::Object>,
    oa: u32,
    nb: Local<'_, v8::Object>,
    ob: u32,
) -> i32 {
    if rng_same(scope, na.into(), nb.into()) {
        return if oa < ob {
            -1
        } else if oa > ob {
            1
        } else {
            0
        };
    }
    if rng_order(scope, global, na, nb) > 0 {
        return -rng_cmp(scope, global, nb, ob, na, oa);
    }
    let contains = get_prop(scope, na, "contains")
        .map(|v| v.is_function())
        .unwrap_or(false)
        && call_method(scope, na, "contains", &[nb.into()])
            .map(|v| v.boolean_value(scope))
            .unwrap_or(false);
    if contains {
        let na_nid = node_nid(scope, na);
        let mut child: Option<Local<v8::Object>> = Some(nb);
        for _ in 0..4096 {
            let Some(c) = child else {
                break;
            };
            let Some(p) = get_prop(scope, c, "parentNode")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                break;
            };
            if node_nid(scope, p) == na_nid {
                if rng_node_index(scope, global, c) < oa {
                    return 1;
                }
                return -1;
            }
            child = Some(p);
        }
        return -1;
    }
    -1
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

fn rng_kid_list<'s>(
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

fn slice_utf16(s: &str, start: usize, end: Option<usize>) -> String {
    let units: Vec<u16> = s.encode_utf16().collect();
    let s_idx = start.min(units.len());
    let e_idx = end.map(|e| e.min(units.len())).unwrap_or(units.len());
    if s_idx >= e_idx {
        return String::new();
    }
    String::from_utf16_lossy(&units[s_idx..e_idx])
}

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
                let rem = format!(
                    "{}{}",
                    slice_utf16(&data, 0, Some(so as usize)),
                    slice_utf16(&data, eo as usize, None)
                );
                let rem_js = v8_str(scope, &rem);
                set_prop(scope, sc, "data", rem_js.into());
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
                let head = slice_utf16(&data, 0, Some(so as usize));
                let hv = v8_str(scope, &head);
                set_prop(scope, sc, "data", hv.into());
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
                let tail = slice_utf16(&data, eo as usize, None);
                let tv = v8_str(scope, &tail);
                set_prop(scope, ec, "data", tv.into());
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

fn common_ancestor<'s>(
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

fn walk_range_text(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    node: Local<'_, v8::Object>,
    start: (Local<'_, v8::Object>, u32),
    end: (Local<'_, v8::Object>, u32),
    out: &mut String,
) {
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
            .unwrap_or(0);
        for i in 0..len {
            if let Some(ch) = kids
                .get_index(scope, i)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                walk_range_text(scope, global, ch, start, end, out);
            }
        }
    }
}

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
    let zero = v8::Integer::new(scope, 0);
    set_prop(scope, this, "_sc", d);
    set_prop(scope, this, "_so", zero.into());
    set_prop(scope, this, "_ec", d);
    set_prop(scope, this, "_eo", zero.into());
    let _ = call_global(scope, global, "__hideOwn", &[this.into()]);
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

// Range methods:
// 0: setStart, 1: setEnd, 2: setStartBefore, 3: setStartAfter, 4: setEndBefore, 5: setEndAfter,
// 6: collapse, 7: selectNode, 8: selectNodeContents, 9: comparePoint, 10: isPointInRange,
// 11: compareBoundaryPoints, 12: intersectsNode, 13: cloneRange, 14: createContextualFragment,
// 15: toString, 16: cloneContents, 17: extractContents, 18: deleteContents, 19: insertNode,
// 20: surroundContents, 21: detach, 22: getBoundingClientRect, 23: getClientRects
unsafe extern "C" fn cb_range_method(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let op = args.data().int32_value(scope).unwrap_or(-1);

    match op {
        0 => {
            // setStart(n, o)
            let Ok(n) = Local::<v8::Object>::try_from(args.get(0)) else {
                return;
            };
            let o_val = args.get(1);
            let Some(o) = o_val.uint32_value(scope) else {
                return;
            };
            if !rng_check_offset(scope, n, o as f64) {
                return;
            }
            let oi: Local<v8::Value> = v8::Integer::new_from_unsigned(scope, o).into();
            set_prop(scope, this, "_sc", n.into());
            set_prop(scope, this, "_so", oi);
            let ec_opt =
                get_prop(scope, this, "_ec").and_then(|v| Local::<v8::Object>::try_from(v).ok());
            let eo = get_prop(scope, this, "_eo")
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            let collapse = match ec_opt {
                Some(ec) => {
                    rng_root_nid(scope, global, n) != rng_root_nid(scope, global, ec)
                        || rng_cmp(scope, global, n, o, ec, eo) > 0
                }
                None => true,
            };
            if collapse {
                set_prop(scope, this, "_ec", n.into());
                set_prop(scope, this, "_eo", oi);
            }
        }
        1 => {
            // setEnd(n, o)
            let Ok(n) = Local::<v8::Object>::try_from(args.get(0)) else {
                return;
            };
            let o_val = args.get(1);
            let Some(o) = o_val.uint32_value(scope) else {
                return;
            };
            if !rng_check_offset(scope, n, o as f64) {
                return;
            }
            let oi: Local<v8::Value> = v8::Integer::new_from_unsigned(scope, o).into();
            set_prop(scope, this, "_ec", n.into());
            set_prop(scope, this, "_eo", oi);
            let sc_opt =
                get_prop(scope, this, "_sc").and_then(|v| Local::<v8::Object>::try_from(v).ok());
            let so = get_prop(scope, this, "_so")
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            let collapse = match sc_opt {
                Some(sc) => {
                    rng_root_nid(scope, global, n) != rng_root_nid(scope, global, sc)
                        || rng_cmp(scope, global, sc, so, n, o) > 0
                }
                None => true,
            };
            if collapse {
                set_prop(scope, this, "_sc", n.into());
                set_prop(scope, this, "_so", oi);
            }
        }
        2..=5 => {
            let Ok(n) = Local::<v8::Object>::try_from(args.get(0)) else {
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
        }
        7 => {
            // selectNode(n)
            let Ok(n) = Local::<v8::Object>::try_from(args.get(0)) else {
                return;
            };
            let Some(p) = get_prop(scope, n, "parentNode")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                throw_dom_exception(scope, "node has no parent", "InvalidNodeTypeError");
                return;
            };
            let i = rng_node_index(scope, global, n);
            let i0 = v8::Integer::new_from_unsigned(scope, i);
            let i1 = v8::Integer::new_from_unsigned(scope, i + 1);
            set_prop(scope, this, "_sc", p.into());
            set_prop(scope, this, "_so", i0.into());
            set_prop(scope, this, "_ec", p.into());
            set_prop(scope, this, "_eo", i1.into());
        }
        8 => {
            // selectNodeContents(n)
            let Ok(n) = Local::<v8::Object>::try_from(args.get(0)) else {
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
            let len = rng_node_length(scope, n);
            let z = v8::Integer::new(scope, 0);
            let lv = v8::Integer::new_from_unsigned(scope, len);
            set_prop(scope, this, "_sc", n.into());
            set_prop(scope, this, "_so", z.into());
            set_prop(scope, this, "_ec", n.into());
            set_prop(scope, this, "_eo", lv.into());
        }
        9 => {
            // comparePoint(n, o)
            let Ok(n) = Local::<v8::Object>::try_from(args.get(0)) else {
                return;
            };
            let o = args.get(1).uint32_value(scope).unwrap_or(0);
            let sc_opt =
                get_prop(scope, this, "_sc").and_then(|v| Local::<v8::Object>::try_from(v).ok());
            let same_root = sc_opt
                .map(|sc| rng_root_nid(scope, global, n) == rng_root_nid(scope, global, sc))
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
            // isPointInRange(n, o)
            let Ok(n) = Local::<v8::Object>::try_from(args.get(0)) else {
                rv.set(v8::Boolean::new(scope, false).into());
                return;
            };
            let o = args.get(1).uint32_value(scope).unwrap_or(0);
            let Some(sc) =
                get_prop(scope, this, "_sc").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                rv.set(v8::Boolean::new(scope, false).into());
                return;
            };
            if rng_root_nid(scope, global, n) != rng_root_nid(scope, global, sc) {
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
            // compareBoundaryPoints(how, other)
            let raw = args.get(0).number_value(scope).unwrap_or(f64::NAN);
            let h_f = if raw.is_finite() { raw.trunc() } else { 0.0 };
            let h = (((h_f % 65536.0) + 65536.0) % 65536.0) as u32;
            let other = Local::<v8::Object>::try_from(args.get(1)).ok();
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
            let ra = rng_root_nid(scope, global, an);
            let rb = rng_root_nid(scope, global, bn);
            if ra.is_none() || rb.is_none() || ra != rb {
                throw_dom_exception(
                    scope,
                    "The two Ranges are not in the same tree.",
                    "WrongDocumentError",
                );
                return;
            }
            let ao = a_off.and_then(|v| v.uint32_value(scope)).unwrap_or(0);
            let bo = b_off.and_then(|v| v.uint32_value(scope)).unwrap_or(0);
            let c = rng_cmp(scope, global, an, ao, bn, bo);
            rv.set(v8::Integer::new(scope, c).into());
        }
        12 => {
            // intersectsNode(n)
            let Ok(n) = Local::<v8::Object>::try_from(args.get(0)) else {
                rv.set(v8::Boolean::new(scope, false).into());
                return;
            };
            let Some(sc) =
                get_prop(scope, this, "_sc").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                rv.set(v8::Boolean::new(scope, false).into());
                return;
            };
            if rng_root_nid(scope, global, n) != rng_root_nid(scope, global, sc) {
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
            for k in ["_sc", "_so", "_ec", "_eo"] {
                if let Some(v) = get_prop(scope, this, k) {
                    set_prop(scope, r, k, v);
                }
            }
            rv.set(r.into());
        }
        14 => {
            // createContextualFragment(html)
            if args.length() < 1 {
                throw_type_error(
                    scope,
                    "Failed to execute 'createContextualFragment' on 'Range': 1 argument required, but only 0 present.",
                );
                return;
            }
            let html = args.get(0).to_rust_string_lossy(scope);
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
            // insertNode(node)
            let node = args.get(0);
            if node.is_null() || node.is_undefined() {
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
                    let so_v = v8::Integer::new_from_unsigned(scope, so);
                    let Some(split_sib) = call_method(scope, sc, "splitText", &[so_v.into()])
                    else {
                        return;
                    };
                    let ec =
                        get_prop(scope, this, "_ec").unwrap_or_else(|| v8::undefined(scope).into());
                    let eo = get_prop(scope, this, "_eo")
                        .and_then(|v| v.uint32_value(scope))
                        .unwrap_or(0);
                    let same_end = rng_same(scope, sc.into(), ec);
                    if call_method(scope, parent, "insertBefore", &[node, split_sib]).is_none() {
                        return;
                    }
                    if same_end && eo > so {
                        let new_eo = v8::Integer::new_from_unsigned(scope, eo - so);
                        set_prop(scope, this, "_ec", split_sib);
                        set_prop(scope, this, "_eo", new_eo.into());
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
            // surroundContents(node)
            let Ok(node) = Local::<v8::Object>::try_from(args.get(0)) else {
                return;
            };
            if let Some(frag) = call_method(scope, this, "extractContents", &[]) {
                let _ = call_method(scope, node, "appendChild", &[frag]);
                let _ = call_method(scope, this, "insertNode", &[node.into()]);
            }
        }
        21 => {}
        22 => {
            if let Some(dc) = get_prop(scope, global, "DOMRect")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                if let Some(r) = dc.new_instance(scope, &[]) {
                    rv.set(r.into());
                }
            }
        }
        23 => {
            rv.set(v8::Array::new(scope, 0).into());
        }
        _ => {}
    }
}

fn read_static_range_node<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    init: Option<Local<'_, v8::Object>>,
    name: &str,
) -> Option<Local<'s, v8::Object>> {
    let v = init
        .and_then(|io| get_prop(scope, io, name))
        .unwrap_or_else(|| v8::undefined(scope).into());
    if v.is_undefined() {
        let msg = format!(
            "Failed to construct 'StaticRange': Failed to read the '{name}' property from 'StaticRangeInit': Required member is undefined."
        );
        throw_type_error(scope, &msg);
        return None;
    }
    if !is_instance_of_global(scope, global, v, "Node") {
        let msg = format!(
            "Failed to construct 'StaticRange': Failed to read the '{name}' property from 'StaticRangeInit': Failed to convert value to 'Node'."
        );
        throw_type_error(scope, &msg);
        return None;
    }
    Local::<v8::Object>::try_from(v).ok()
}

unsafe extern "C" fn cb_static_range_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    if args.length() < 1 {
        throw_type_error(
            scope,
            "Failed to construct 'StaticRange': 1 argument required, but only 0 present.",
        );
        return;
    }
    let init = Local::<v8::Object>::try_from(args.get(0)).ok();
    // Chrome 145 dict ladder: endContainer BEFORE startContainer.
    let Some(ec) = read_static_range_node(scope, global, init, "endContainer") else {
        return;
    };
    let Some(sc) = read_static_range_node(scope, global, init, "startContainer") else {
        return;
    };
    let et = node_type(scope, ec);
    let st = node_type(scope, sc);
    if et == 10 || et == 2 || st == 10 || st == 2 {
        throw_dom_exception(
            scope,
            "Failed to construct 'StaticRange': Neither startContainer nor endContainer can be a DocumentType or Attribute node.",
            "InvalidNodeTypeError",
        );
        return;
    }
    let so = init
        .and_then(|io| get_prop(scope, io, "startOffset"))
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let eo = init
        .and_then(|io| get_prop(scope, io, "endOffset"))
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let this = args.this();
    let so_v = v8::Integer::new_from_unsigned(scope, so);
    let eo_v = v8::Integer::new_from_unsigned(scope, eo);
    set_prop(scope, this, "_sc", sc.into());
    set_prop(scope, this, "_so", so_v.into());
    set_prop(scope, this, "_ec", ec.into());
    set_prop(scope, this, "_eo", eo_v.into());
    let _ = call_global(scope, global, "__hideOwn", &[this.into()]);
    rv.set(this.into());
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

    if let Some((ctor, proto)) =
        build_iface(scope, global, "StaticRange", 1, cb_static_range_ctor, None)
    {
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
