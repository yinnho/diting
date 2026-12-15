//! Plain-text `Selection.prototype.toString()` serialization and cross-shadow
//! range projection helpers split out of `selection_d1n.rs` (Phase D1n-1).

use super::blob_form_d1e::{get_prop, set_prop};
use super::finalize_window::wm_get;
use super::range_d1n::{
    node_nid, rng_ancestor_nids, rng_cmp, rng_node_index, rng_node_length, rng_order, rng_root_nid,
    rng_same,
};
use super::value_families::call_method;
use v8::Local;

pub(super) fn node_type(scope: &mut v8::PinScope<'_, '_>, n: Local<'_, v8::Object>) -> i32 {
    get_prop(scope, n, "nodeType")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0)
}

fn node_name(scope: &mut v8::PinScope<'_, '_>, n: Local<'_, v8::Object>) -> String {
    get_prop(scope, n, "nodeName")
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default()
}

pub(super) fn is_text_node(scope: &mut v8::PinScope<'_, '_>, n: Local<'_, v8::Object>) -> bool {
    let t = node_type(scope, n);
    t == 3 || t == 4
}

fn sel_is_block(scope: &mut v8::PinScope<'_, '_>, n: Local<'_, v8::Object>) -> bool {
    if node_type(scope, n) != 1 {
        return false;
    }
    let t = node_name(scope, n);
    matches!(
        t.as_str(),
        "DIV"
            | "P"
            | "UL"
            | "OL"
            | "LI"
            | "DL"
            | "DT"
            | "DD"
            | "TABLE"
            | "SECTION"
            | "ARTICLE"
            | "ASIDE"
            | "HEADER"
            | "FOOTER"
            | "MAIN"
            | "NAV"
            | "BLOCKQUOTE"
            | "PRE"
            | "FIGURE"
            | "FIGCAPTION"
            | "FORM"
            | "FIELDSET"
            | "ADDRESS"
            | "DETAILS"
            | "SUMMARY"
            | "BODY"
            | "HTML"
    ) || (t.as_str() >= "H1" && t.as_str() <= "H6")
}

fn sel_block_newlines(scope: &mut v8::PinScope<'_, '_>, n: Local<'_, v8::Object>) -> usize {
    let t = node_name(scope, n);
    let margined = matches!(
        t.as_str(),
        "P" | "BLOCKQUOTE"
            | "PRE"
            | "FIGURE"
            | "FIGCAPTION"
            | "UL"
            | "OL"
            | "DL"
            | "DD"
            | "DT"
            | "FORM"
            | "FIELDSET"
    ) || (t.as_str() >= "H1" && t.as_str() <= "H6");
    if margined {
        2
    } else {
        1
    }
}

struct Seg<'s> {
    node: Local<'s, v8::Object>,
    from: i32,
    to: i32,
}

fn walk_sel_segments<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    node: Local<'s, v8::Object>,
    start: (Local<'_, v8::Object>, u32),
    end: (Local<'_, v8::Object>, u32),
    segs: &mut Vec<Seg<'s>>,
) {
    walk_sel_segments_depth(scope, global, node, start, end, segs, 0);
}

fn walk_sel_segments_depth<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    node: Local<'s, v8::Object>,
    start: (Local<'_, v8::Object>, u32),
    end: (Local<'_, v8::Object>, u32),
    segs: &mut Vec<Seg<'s>>,
    depth: usize,
) {
    if depth >= 256 || scope.is_execution_terminating() {
        return;
    }
    let (sc, so) = start;
    let (ec, eo) = end;
    let t = node_type(scope, node);
    if t == 3 || t == 4 {
        if !rng_same(scope, node.into(), sc.into())
            && !rng_same(scope, node.into(), ec.into())
            && rng_cmp(scope, global, node, 0, sc, so) >= 0
        {
            let nlen = rng_node_length(scope, node);
            if rng_cmp(scope, global, node, nlen, ec, eo) <= 0 {
                segs.push(Seg {
                    node,
                    from: 0,
                    to: -1,
                });
            }
        }
    } else if node_name(scope, node) == "BR"
        && rng_cmp(scope, global, node, 0, sc, so) >= 0
        && rng_cmp(scope, global, node, 1, ec, eo) <= 0
    {
        segs.push(Seg {
            node,
            from: -1,
            to: -1,
        });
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
                walk_sel_segments_depth(scope, global, ch, start, end, segs, depth + 1);
            }
        }
    }
}

fn sel_segments<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    r: Local<'_, v8::Object>,
) -> Vec<Seg<'s>> {
    let mut segs = Vec::new();
    let Some(sc) = get_prop(scope, r, "_sc").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return segs;
    };
    let Some(ec) = get_prop(scope, r, "_ec").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return segs;
    };
    let so = get_prop(scope, r, "_so")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let eo = get_prop(scope, r, "_eo")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    if rng_same(scope, sc.into(), ec.into()) && is_text_node(scope, sc) {
        if so < eo {
            segs.push(Seg {
                node: sc,
                from: so as i32,
                to: eo as i32,
            });
        }
        return segs;
    }
    if is_text_node(scope, sc) {
        segs.push(Seg {
            node: sc,
            from: so as i32,
            to: -1,
        });
    }
    if let Some(cac) = get_prop(scope, r, "commonAncestorContainer")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        walk_sel_segments(scope, global, cac, (sc, so), (ec, eo), &mut segs);
    }
    if !rng_same(scope, sc.into(), ec.into()) && is_text_node(scope, ec) {
        segs.push(Seg {
            node: ec,
            from: 0,
            to: eo as i32,
        });
    }
    segs
}

fn sel_exit_block<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    a: Local<'s, v8::Object>,
    stop_nid: Option<i64>,
) -> Option<Local<'s, v8::Object>> {
    let mut cur: Option<Local<'s, v8::Object>> = Some(a);
    for _ in 0..4096 {
        let n = cur?;
        if let Some(stop) = stop_nid {
            if node_nid(scope, n) == stop {
                return None;
            }
        }
        if sel_is_block(scope, n) {
            return Some(n);
        }
        cur = get_prop(scope, n, "parentNode").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    }
    None
}

fn lca_nid(
    scope: &mut v8::PinScope<'_, '_>,
    a: Local<'_, v8::Object>,
    b: Local<'_, v8::Object>,
) -> Option<i64> {
    let set = rng_ancestor_nids(scope, a);
    let mut cur: Option<Local<v8::Object>> = Some(b);
    for _ in 0..4096 {
        let n = cur?;
        let nid = node_nid(scope, n);
        if set.contains(&nid) {
            return Some(nid);
        }
        cur = get_prop(scope, n, "parentNode").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    }
    None
}

pub(super) fn slice_utf16(s: &str, from: i32, to: i32) -> String {
    if from < 0 {
        return s.to_string();
    }
    let units: Vec<u16> = s.encode_utf16().collect();
    let s_idx = (from as usize).min(units.len());
    let e_idx = if to < 0 {
        units.len()
    } else {
        (to as usize).min(units.len())
    };
    if s_idx >= e_idx {
        return String::new();
    }
    String::from_utf16_lossy(&units[s_idx..e_idx])
}

pub(super) fn sel_plain_text(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    r: Local<'_, v8::Object>,
) -> String {
    let segs = sel_segments(scope, global, r);
    if segs.is_empty() {
        return String::new();
    }
    let mut s = String::new();
    for i in 0..segs.len() {
        let seg = &segs[i];
        if is_text_node(scope, seg.node) {
            if i > 0 && is_text_node(scope, segs[i - 1].node) {
                let stop = lca_nid(scope, segs[i - 1].node, seg.node);
                if let Some(blk) = sel_exit_block(scope, segs[i - 1].node, stop) {
                    for _ in 0..sel_block_newlines(scope, blk) {
                        s.push('\n');
                    }
                }
            }
            let data = get_prop(scope, seg.node, "data")
                .filter(|v| v.boolean_value(scope))
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            s.push_str(&slice_utf16(&data, seg.from, seg.to));
        } else if node_name(scope, seg.node) == "BR" && !s.is_empty() && i + 1 < segs.len() {
            s.push('\n');
        }
    }
    let last = segs[segs.len() - 1].node;
    let sc_opt = get_prop(scope, r, "_sc").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let ec_opt = get_prop(scope, r, "_ec").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let so = get_prop(scope, r, "_so")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let eo = get_prop(scope, r, "_eo")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    if let (Some(sc), Some(ec)) = (sc_opt, ec_opt) {
        let collapsed = rng_same(scope, sc.into(), ec.into()) && so == eo;
        if is_text_node(scope, last) && !collapsed {
            let root_nid = rng_root_nid(scope, global, sc);
            if let Some(blk) = sel_exit_block(scope, last, root_nid) {
                if let Some(par) = get_prop(scope, blk, "parentNode")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let exit_off = rng_node_index(scope, global, blk) + 1;
                    let cmp = rng_cmp(scope, global, par, exit_off, ec, eo);
                    let sibling_after =
                        node_type(scope, ec) == 1 && eo < rng_node_length(scope, ec);
                    if cmp < 0 || (cmp == 0 && sibling_after) {
                        for _ in 0..sel_block_newlines(scope, blk) {
                            s.push('\n');
                        }
                    }
                }
            }
        }
    }
    s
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

fn rng_max_off_map<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    map: Local<'_, v8::Map>,
) -> Local<'s, v8::Map> {
    let ks = v8::String::new(scope, "diting::rngMaxOff").unwrap();
    let pk = v8::Private::for_api(scope, Some(ks));
    if let Some(m) = map
        .get_private(scope, pk)
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
    {
        return m;
    }
    let m = v8::Map::new(scope);
    let _ = map.set_private(scope, pk, m.into());
    m
}

fn bump_nid_max_off(
    scope: &mut v8::PinScope<'_, '_>,
    map: Local<'_, v8::Map>,
    nid_i: i32,
    off: u32,
) {
    let mo = rng_max_off_map(scope, map);
    let key: Local<v8::Value> = v8::Integer::new(scope, nid_i).into();
    let cur = mo
        .get(scope, key)
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    if off > cur {
        let nv = v8::Integer::new_from_unsigned(scope, off);
        let _ = mo.set(scope, key, nv.into());
    }
}

fn nid_max_off(scope: &mut v8::PinScope<'_, '_>, map: Local<'_, v8::Map>, nid_i: i32) -> u32 {
    let mo = rng_max_off_map(scope, map);
    let key: Local<v8::Value> = v8::Integer::new(scope, nid_i).into();
    mo.get(scope, key)
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0)
}

pub(crate) fn register_live_range_node(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    range: Local<'_, v8::Object>,
    node_val: Local<'_, v8::Value>,
) {
    let Ok(node_obj) = Local::<v8::Object>::try_from(node_val) else {
        return;
    };
    let Some(nid_i) = super::domcore_node_d2::nid_i32(scope, node_obj) else {
        return;
    };
    if nid_i < 0 {
        return;
    }
    let Some(arr) = super::domcore_node_d2::sr_slot_arr(scope, global) else {
        return;
    };
    let (Some(map), Some(wr_ctor), Some(deref_fn)) = (
        arr.get_index(scope, 6)
            .and_then(|v| Local::<v8::Map>::try_from(v).ok()),
        arr.get_index(scope, 7)
            .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
        arr.get_index(scope, 8)
            .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
    ) else {
        return;
    };
    let so = get_prop(scope, range, "_so")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let eo = get_prop(scope, range, "_eo")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    bump_nid_max_off(scope, map, nid_i, so.max(eo));
    let key: Local<v8::Value> = v8::Integer::new(scope, nid_i).into();
    let range_v: Local<v8::Value> = range.into();
    if let Some(bucket) = map
        .get(scope, key)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        let len = bucket.length();
        if len > 0 {
            if let Some(last_wr) = bucket.get_index(scope, len - 1) {
                if deref_fn
                    .call(scope, last_wr, &[])
                    .is_some_and(|t| t.strict_equals(range_v))
                {
                    return;
                }
            }
        }
        if let Some(wr) = wr_ctor.new_instance(scope, &[range_v]) {
            bucket.set_index(scope, len, wr.into());
        }
        return;
    }
    if let Some(wr) = wr_ctor.new_instance(scope, &[range_v]) {
        let bucket = v8::Array::new(scope, 1);
        bucket.set_index(scope, 0, wr.into());
        let _ = map.set(scope, key, bucket.into());
    }
}

pub(crate) fn adjust_ranges_for_replace_data(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    nid_i: i32,
    offset: u32,
    count: u32,
    ins_len: u32,
) {
    if nid_i < 0 {
        return;
    }
    let Some(arr) = super::domcore_node_d2::sr_slot_arr(scope, global) else {
        return;
    };
    let (Some(map), Some(deref_fn)) = (
        arr.get_index(scope, 6)
            .and_then(|v| Local::<v8::Map>::try_from(v).ok()),
        arr.get_index(scope, 8)
            .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
    ) else {
        return;
    };
    let key: Local<v8::Value> = v8::Integer::new(scope, nid_i).into();
    let Some(bucket) = map
        .get(scope, key)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let len = bucket.length();
    let end_replaced = offset.saturating_add(count);
    let mut live_wrs: Vec<Local<v8::Value>> = Vec::with_capacity(len as usize);
    let seen_set = if len > 8 {
        Some(v8::Set::new(scope))
    } else {
        None
    };
    let mut seen_vec: Vec<Local<v8::Value>> = if len <= 8 {
        Vec::with_capacity(len as usize)
    } else {
        Vec::new()
    };
    for i in 0..len {
        let Some(wr) = bucket.get_index(scope, i) else {
            continue;
        };
        let Some(target) = deref_fn.call(scope, wr, &[]).filter(|v| v.is_object()) else {
            continue;
        };
        if let Some(s) = seen_set {
            if s.has(scope, target).unwrap_or(false) {
                continue;
            }
            let _ = s.add(scope, target);
        } else {
            if seen_vec.iter().any(|prev| prev.strict_equals(target)) {
                continue;
            }
            seen_vec.push(target);
        }
        let Ok(r_obj) = Local::<v8::Object>::try_from(target) else {
            continue;
        };
        let sc_match = get_prop(scope, r_obj, "_sc")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|o| super::domcore_node_d2::nid_i32(scope, o))
            == Some(nid_i);
        let ec_match = get_prop(scope, r_obj, "_ec")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|o| super::domcore_node_d2::nid_i32(scope, o))
            == Some(nid_i);
        if !sc_match && !ec_match {
            continue;
        }
        live_wrs.push(wr);
        if sc_match {
            let so = get_prop(scope, r_obj, "_so")
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            let next_so = if so > offset && so <= end_replaced {
                Some(offset)
            } else if so > end_replaced {
                Some((so - count).saturating_add(ins_len))
            } else {
                None
            };
            if let Some(nso) = next_so {
                let v = v8::Integer::new_from_unsigned(scope, nso);
                set_prop(scope, r_obj, "_so", v.into());
            }
        }
        if ec_match {
            let eo = get_prop(scope, r_obj, "_eo")
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            let next_eo = if eo > offset && eo <= end_replaced {
                Some(offset)
            } else if eo > end_replaced {
                Some((eo - count).saturating_add(ins_len))
            } else {
                None
            };
            if let Some(neo) = next_eo {
                let v = v8::Integer::new_from_unsigned(scope, neo);
                set_prop(scope, r_obj, "_eo", v.into());
            }
        }
    }
    if live_wrs.is_empty() {
        let _ = map.delete(scope, key);
    } else if live_wrs.len() as u32 != len {
        let compact = v8::Array::new(scope, live_wrs.len() as i32);
        for (idx, wr) in live_wrs.into_iter().enumerate() {
            compact.set_index(scope, idx as u32, wr);
        }
        let _ = map.set(scope, key, compact.into());
    }
}

// ============================================================================
// Live Range tree-root check + DOM mutation updates (WHATWG DOM §4.2.3/§4.4/§4.11)
// ============================================================================

fn root_obj_of<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    mut n: Local<'s, v8::Object>,
) -> Local<'s, v8::Object> {
    for _ in 0..4096 {
        let Some(p) =
            get_prop(scope, n, "parentNode").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            break;
        };
        n = p;
    }
    n
}

pub(super) fn same_tree_root<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    a: Local<'s, v8::Object>,
    b: Local<'s, v8::Object>,
) -> bool {
    if rng_same(scope, a.into(), b.into()) {
        return true;
    }
    if let (Some(ra), Some(rb)) = (
        rng_root_nid(scope, global, a),
        rng_root_nid(scope, global, b),
    ) {
        return ra == rb;
    }
    let ra = root_obj_of(scope, a);
    let rb = root_obj_of(scope, b);
    rng_same(scope, ra.into(), rb.into())
}

pub(crate) fn has_live_ranges(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> bool {
    super::domcore_node_d2::sr_slot_arr(scope, global)
        .and_then(|arr| arr.get_index(scope, 6))
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
        .is_some_and(|m| m.size() > 0)
}

fn live_ranges_for_nid<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    nid_i: i32,
) -> Vec<Local<'s, v8::Object>> {
    let mut out = Vec::new();
    if nid_i < 0 {
        return out;
    }
    let Some(arr) = super::domcore_node_d2::sr_slot_arr(scope, global) else {
        return out;
    };
    let (Some(map), Some(deref_fn)) = (
        arr.get_index(scope, 6)
            .and_then(|v| Local::<v8::Map>::try_from(v).ok()),
        arr.get_index(scope, 8)
            .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
    ) else {
        return out;
    };
    let key: Local<v8::Value> = v8::Integer::new(scope, nid_i).into();
    let Some(bucket) = map
        .get(scope, key)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return out;
    };
    let len = bucket.length();
    let mut live_wrs: Vec<Local<v8::Value>> = Vec::with_capacity(len as usize);
    let seen = if len > 8 {
        Some(v8::Set::new(scope))
    } else {
        None
    };
    for i in 0..len {
        let Some(wr) = bucket.get_index(scope, i) else {
            continue;
        };
        let Some(target) = deref_fn.call(scope, wr, &[]).filter(|v| v.is_object()) else {
            continue;
        };
        let Ok(r_obj) = Local::<v8::Object>::try_from(target) else {
            continue;
        };
        if let Some(s) = seen {
            if s.has(scope, target).unwrap_or(false) {
                continue;
            }
            let _ = s.add(scope, target);
        } else if out.iter().any(|prev| prev.strict_equals(target)) {
            continue;
        }
        let sc_m = get_prop(scope, r_obj, "_sc")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|o| super::domcore_node_d2::nid_i32(scope, o))
            == Some(nid_i);
        let ec_m = get_prop(scope, r_obj, "_ec")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|o| super::domcore_node_d2::nid_i32(scope, o))
            == Some(nid_i);
        if !sc_m && !ec_m {
            continue;
        }
        live_wrs.push(wr);
        out.push(r_obj);
    }
    if live_wrs.is_empty() {
        let _ = map.delete(scope, key);
    } else if live_wrs.len() as u32 != len {
        let compact = v8::Array::new(scope, live_wrs.len() as i32);
        for (idx, wr) in live_wrs.into_iter().enumerate() {
            compact.set_index(scope, idx as u32, wr);
        }
        let _ = map.set(scope, key, compact.into());
    }
    out
}

fn collect_subtree_nids(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    node: Local<'_, v8::Object>,
    out: &mut Vec<i32>,
) {
    let Some(root_nid) = super::domcore_node_d2::nid_i32(scope, node).filter(|&id| id >= 0) else {
        return;
    };
    let Some(ops) = super::domcore_node_d2::ops_obj(scope, global) else {
        out.push(root_nid);
        return;
    };
    let Some(cn_fn) = get_prop(scope, ops, "op_child_nodes")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        out.push(root_nid);
        return;
    };
    let mut stack = vec![root_nid];
    while let Some(nid) = stack.pop() {
        if out.len() >= 16_384 || scope.is_execution_terminating() {
            break;
        }
        out.push(nid);
        let nv: Local<v8::Value> = v8::Integer::new(scope, nid).into();
        if let Some(arr) = cn_fn
            .call(scope, ops.into(), &[nv])
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        {
            let len = arr.length().min(16_384);
            for i in (0..len).rev() {
                if let Some(cid) = arr.get_index(scope, i).and_then(|v| v.int32_value(scope)) {
                    if cid >= 0 {
                        stack.push(cid);
                    }
                }
            }
        }
    }
}

pub(crate) fn has_live_ranges_for_nid(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    nid_i: i32,
) -> bool {
    if nid_i < 0 {
        return false;
    }
    let Some(map) = super::domcore_node_d2::sr_slot_arr(scope, global)
        .and_then(|arr| arr.get_index(scope, 6))
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
    else {
        return false;
    };
    if map.size() == 0 {
        return false;
    }
    let key: Local<v8::Value> = v8::Integer::new(scope, nid_i).into();
    map.has(scope, key).unwrap_or(false)
}

/// WHATWG DOM §4.2.3 remove steps 3-6: adjust live ranges before `child` at
/// `old_idx` is removed from `parent`.
pub(crate) fn adjust_ranges_for_pre_remove(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    parent: Local<'_, v8::Object>,
    child: Local<'_, v8::Object>,
    old_idx_opt: Option<u32>,
) {
    let Some(map) = super::domcore_node_d2::sr_slot_arr(scope, global)
        .and_then(|arr| arr.get_index(scope, 6))
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
    else {
        return;
    };
    if map.size() == 0 {
        return;
    }
    let mut sub_nids = Vec::new();
    collect_subtree_nids(scope, global, child, &mut sub_nids);
    let mut hit_sub = Vec::new();
    for &nid in &sub_nids {
        let k: Local<v8::Value> = v8::Integer::new(scope, nid).into();
        if map.has(scope, k).unwrap_or(false) {
            hit_sub.push(nid);
        }
    }
    let p_nid = super::domcore_node_d2::nid_i32(scope, parent);
    let hit_parent = p_nid.is_some_and(|id| {
        id >= 0 && {
            let k: Local<v8::Value> = v8::Integer::new(scope, id).into();
            map.has(scope, k).unwrap_or(false)
        }
    });
    if hit_sub.is_empty() && !hit_parent {
        return;
    }
    let old_idx =
        old_idx_opt.unwrap_or_else(|| super::range_d1n::rng_node_index(scope, global, child));
    let idx_v = v8::Integer::new_from_unsigned(scope, old_idx);
    let sub_set: std::collections::HashSet<i32> = if hit_sub.is_empty() {
        std::collections::HashSet::new()
    } else {
        sub_nids.iter().copied().collect()
    };
    let mut moved_ranges: Vec<Local<v8::Object>> = Vec::new();
    for nid in hit_sub {
        for r in live_ranges_for_nid(scope, global, nid) {
            let sc_in = get_prop(scope, r, "_sc")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|o| super::domcore_node_d2::nid_i32(scope, o))
                .is_some_and(|id| sub_set.contains(&id));
            let ec_in = get_prop(scope, r, "_ec")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|o| super::domcore_node_d2::nid_i32(scope, o))
                .is_some_and(|id| sub_set.contains(&id));
            if sc_in {
                set_prop(scope, r, "_sc", parent.into());
                set_prop(scope, r, "_so", idx_v.into());
            }
            if ec_in {
                set_prop(scope, r, "_ec", parent.into());
                set_prop(scope, r, "_eo", idx_v.into());
            }
            if sc_in || ec_in {
                moved_ranges.push(r);
            }
        }
        let dk: Local<v8::Value> = v8::Integer::new(scope, nid).into();
        let _ = map.delete(scope, dk);
        let mo = rng_max_off_map(scope, map);
        let _ = mo.delete(scope, dk);
    }
    if hit_parent {
        if let Some(p_nid) = p_nid {
            if nid_max_off(scope, map, p_nid) > old_idx {
                for r in live_ranges_for_nid(scope, global, p_nid) {
                    let sc_p = get_prop(scope, r, "_sc")
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        .and_then(|o| super::domcore_node_d2::nid_i32(scope, o))
                        == Some(p_nid);
                    if sc_p {
                        let so = get_prop(scope, r, "_so")
                            .and_then(|v| v.uint32_value(scope))
                            .unwrap_or(0);
                        if so > old_idx {
                            let nv = v8::Integer::new_from_unsigned(scope, so - 1);
                            set_prop(scope, r, "_so", nv.into());
                        }
                    }
                    let ec_p = get_prop(scope, r, "_ec")
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        .and_then(|o| super::domcore_node_d2::nid_i32(scope, o))
                        == Some(p_nid);
                    if ec_p {
                        let eo = get_prop(scope, r, "_eo")
                            .and_then(|v| v.uint32_value(scope))
                            .unwrap_or(0);
                        if eo > old_idx {
                            let nv = v8::Integer::new_from_unsigned(scope, eo - 1);
                            set_prop(scope, r, "_eo", nv.into());
                        }
                    }
                }
            }
        }
    }
    for r in moved_ranges {
        register_live_range_node(scope, global, r, parent.into());
    }
}

/// WHATWG DOM §4.2.3 insert steps 7.2-7.3: adjust live ranges on `parent` when
/// `count` children are inserted at `ins_idx`.
pub(crate) fn adjust_ranges_for_insert(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    parent: Local<'_, v8::Object>,
    ins_idx: u32,
    count: u32,
) {
    if count == 0 || !has_live_ranges(scope, global) {
        return;
    }
    let Some(p_nid) = super::domcore_node_d2::nid_i32(scope, parent) else {
        return;
    };
    let Some(map) = super::domcore_node_d2::sr_slot_arr(scope, global)
        .and_then(|arr| arr.get_index(scope, 6))
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
    else {
        return;
    };
    let prev_max = nid_max_off(scope, map, p_nid);
    if prev_max <= ins_idx {
        return;
    }
    let mut new_max = prev_max;
    for r in live_ranges_for_nid(scope, global, p_nid) {
        let sc_p = get_prop(scope, r, "_sc")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|o| super::domcore_node_d2::nid_i32(scope, o))
            == Some(p_nid);
        if sc_p {
            let so = get_prop(scope, r, "_so")
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            if so > ins_idx {
                let next_so = so.saturating_add(count);
                new_max = new_max.max(next_so);
                let nv = v8::Integer::new_from_unsigned(scope, next_so);
                set_prop(scope, r, "_so", nv.into());
            }
        }
        let ec_p = get_prop(scope, r, "_ec")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|o| super::domcore_node_d2::nid_i32(scope, o))
            == Some(p_nid);
        if ec_p {
            let eo = get_prop(scope, r, "_eo")
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            if eo > ins_idx {
                let next_eo = eo.saturating_add(count);
                new_max = new_max.max(next_eo);
                let nv = v8::Integer::new_from_unsigned(scope, next_eo);
                set_prop(scope, r, "_eo", nv.into());
            }
        }
    }
    bump_nid_max_off(scope, map, p_nid, new_max);
}

/// WHATWG DOM §4.11 split steps 7-9: adjust live ranges when `node` is split at
/// `offset` into `new_node` (and inserted into `parent_opt` after `node_idx`).
pub(crate) fn adjust_ranges_for_split_text(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    node: Local<'_, v8::Object>,
    offset: u32,
    new_node: Local<'_, v8::Object>,
    parent_opt: Option<(Local<'_, v8::Object>, u32)>,
) {
    if !has_live_ranges(scope, global) {
        return;
    }
    if let Some(n_nid) = super::domcore_node_d2::nid_i32(scope, node) {
        for r in live_ranges_for_nid(scope, global, n_nid) {
            let sc_m = get_prop(scope, r, "_sc")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|o| super::domcore_node_d2::nid_i32(scope, o))
                == Some(n_nid);
            let ec_m = get_prop(scope, r, "_ec")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|o| super::domcore_node_d2::nid_i32(scope, o))
                == Some(n_nid);
            let mut moved = false;
            if sc_m {
                let so = get_prop(scope, r, "_so")
                    .and_then(|v| v.uint32_value(scope))
                    .unwrap_or(0);
                if so > offset {
                    if parent_opt.is_some() {
                        set_prop(scope, r, "_sc", new_node.into());
                        let nv = v8::Integer::new_from_unsigned(scope, so - offset);
                        set_prop(scope, r, "_so", nv.into());
                        moved = true;
                    } else {
                        let nv = v8::Integer::new_from_unsigned(scope, offset);
                        set_prop(scope, r, "_so", nv.into());
                    }
                }
            }
            if ec_m {
                let eo = get_prop(scope, r, "_eo")
                    .and_then(|v| v.uint32_value(scope))
                    .unwrap_or(0);
                if eo > offset {
                    if parent_opt.is_some() {
                        set_prop(scope, r, "_ec", new_node.into());
                        let nv = v8::Integer::new_from_unsigned(scope, eo - offset);
                        set_prop(scope, r, "_eo", nv.into());
                        moved = true;
                    } else {
                        let nv = v8::Integer::new_from_unsigned(scope, offset);
                        set_prop(scope, r, "_eo", nv.into());
                    }
                }
            }
            if moved {
                register_live_range_node(scope, global, r, new_node.into());
            }
        }
    }
    if let Some((parent, node_idx)) = parent_opt {
        let target_off = node_idx.saturating_add(1);
        if let Some(p_nid) = super::domcore_node_d2::nid_i32(scope, parent) {
            if let Some(map) = super::domcore_node_d2::sr_slot_arr(scope, global)
                .and_then(|arr| arr.get_index(scope, 6))
                .and_then(|v| Local::<v8::Map>::try_from(v).ok())
            {
                if nid_max_off(scope, map, p_nid) >= target_off {
                    let mut bumped = false;
                    for r in live_ranges_for_nid(scope, global, p_nid) {
                        let sc_p = get_prop(scope, r, "_sc")
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                            .and_then(|o| super::domcore_node_d2::nid_i32(scope, o))
                            == Some(p_nid);
                        if sc_p {
                            let so = get_prop(scope, r, "_so")
                                .and_then(|v| v.uint32_value(scope))
                                .unwrap_or(0);
                            if so == target_off {
                                let nv =
                                    v8::Integer::new_from_unsigned(scope, so.saturating_add(1));
                                set_prop(scope, r, "_so", nv.into());
                                bumped = true;
                            }
                        }
                        let ec_p = get_prop(scope, r, "_ec")
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                            .and_then(|o| super::domcore_node_d2::nid_i32(scope, o))
                            == Some(p_nid);
                        if ec_p {
                            let eo = get_prop(scope, r, "_eo")
                                .and_then(|v| v.uint32_value(scope))
                                .unwrap_or(0);
                            if eo == target_off {
                                let nv =
                                    v8::Integer::new_from_unsigned(scope, eo.saturating_add(1));
                                set_prop(scope, r, "_eo", nv.into());
                                bumped = true;
                            }
                        }
                    }
                    if bumped {
                        bump_nid_max_off(scope, map, p_nid, target_off.saturating_add(1));
                    }
                }
            }
        }
    }
}

/// WHATWG DOM §4.4 normalize step 2.4: retarget live ranges referencing `sib`
/// (or `(parent, sib_idx)`) into `(first_text, prev_len + off)` before `sib` is removed.
pub(crate) fn adjust_ranges_for_normalize_merge(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    parent: Local<'_, v8::Object>,
    first_text: Local<'_, v8::Object>,
    sib: Local<'_, v8::Object>,
    sib_idx: u32,
    prev_len: u32,
) {
    if !has_live_ranges(scope, global) {
        return;
    }
    if let Some(s_nid) = super::domcore_node_d2::nid_i32(scope, sib) {
        for r in live_ranges_for_nid(scope, global, s_nid) {
            let sc_m = get_prop(scope, r, "_sc")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|o| super::domcore_node_d2::nid_i32(scope, o))
                == Some(s_nid);
            let ec_m = get_prop(scope, r, "_ec")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|o| super::domcore_node_d2::nid_i32(scope, o))
                == Some(s_nid);
            if sc_m {
                let so = get_prop(scope, r, "_so")
                    .and_then(|v| v.uint32_value(scope))
                    .unwrap_or(0);
                set_prop(scope, r, "_sc", first_text.into());
                let nv = v8::Integer::new_from_unsigned(scope, so.saturating_add(prev_len));
                set_prop(scope, r, "_so", nv.into());
            }
            if ec_m {
                let eo = get_prop(scope, r, "_eo")
                    .and_then(|v| v.uint32_value(scope))
                    .unwrap_or(0);
                set_prop(scope, r, "_ec", first_text.into());
                let nv = v8::Integer::new_from_unsigned(scope, eo.saturating_add(prev_len));
                set_prop(scope, r, "_eo", nv.into());
            }
            if sc_m || ec_m {
                register_live_range_node(scope, global, r, first_text.into());
            }
        }
    }
    if let Some(p_nid) = super::domcore_node_d2::nid_i32(scope, parent) {
        let pl_v = v8::Integer::new_from_unsigned(scope, prev_len);
        for r in live_ranges_for_nid(scope, global, p_nid) {
            let sc_p = get_prop(scope, r, "_sc")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|o| super::domcore_node_d2::nid_i32(scope, o))
                == Some(p_nid);
            let ec_p = get_prop(scope, r, "_ec")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|o| super::domcore_node_d2::nid_i32(scope, o))
                == Some(p_nid);
            let mut moved = false;
            if sc_p
                && get_prop(scope, r, "_so").and_then(|v| v.uint32_value(scope)) == Some(sib_idx)
            {
                set_prop(scope, r, "_sc", first_text.into());
                set_prop(scope, r, "_so", pl_v.into());
                moved = true;
            }
            if ec_p
                && get_prop(scope, r, "_eo").and_then(|v| v.uint32_value(scope)) == Some(sib_idx)
            {
                set_prop(scope, r, "_ec", first_text.into());
                set_prop(scope, r, "_eo", pl_v.into());
                moved = true;
            }
            if moved {
                register_live_range_node(scope, global, r, first_text.into());
            }
        }
    }
}

fn collect_visible_text_nodes<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    node: Local<'s, v8::Object>,
    out: &mut Vec<Local<'s, v8::Object>>,
    depth: usize,
) {
    if depth >= 128 || out.len() >= 4096 || scope.is_execution_terminating() {
        return;
    }
    let nt = node_type(scope, node);
    if nt == 1 {
        let tn = node_name(scope, node);
        if matches!(
            tn.as_str(),
            "SCRIPT" | "STYLE" | "TEMPLATE" | "NOSCRIPT" | "HEAD" | "TITLE" | "META" | "LINK"
        ) {
            return;
        }
    } else if nt == 3 || nt == 4 {
        let data = get_prop(scope, node, "data")
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        if !data.trim().is_empty() {
            out.push(node);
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
                collect_visible_text_nodes(scope, ch, out, depth + 1);
            }
        }
    }
}

fn enclosing_line_block_nid(scope: &mut v8::PinScope<'_, '_>, n: Local<'_, v8::Object>) -> i64 {
    let mut cur =
        get_prop(scope, n, "parentNode").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    for _ in 0..64 {
        let Some(c) = cur else {
            break;
        };
        if node_type(scope, c) == 1 {
            let tn = node_name(scope, c);
            if sel_is_block(scope, c) || matches!(tn.as_str(), "TD" | "TH" | "TR" | "CAPTION") {
                return node_nid(scope, c);
            }
        }
        cur = get_prop(scope, c, "parentNode").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    }
    node_nid(scope, n)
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

    let doc = get_prop(scope, sel, "_doc")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .or_else(|| {
            get_prop(scope, global, "document").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        });
    let root = doc
        .and_then(|d| get_prop(scope, d, "body"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .or(doc)
        .unwrap_or(fn_obj);
    let mut texts = Vec::new();
    collect_visible_text_nodes(scope, root, &mut texts, 0);

    // Resolve current text node & offset (handle element focus nodes gracefully).
    let (cur_node, cur_u32, cur_idx_opt) = if is_text_node(scope, fn_obj) {
        let idx = texts
            .iter()
            .position(|t| rng_same(scope, (*t).into(), fn_obj.into()));
        (fn_obj, cur_off, idx)
    } else if !texts.is_empty() {
        let idx = if forward { 0 } else { texts.len() - 1 };
        let t = texts[idx];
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
                if let Some(next_off) =
                    super::selection_d1n::bidi_visual_char_step(&units, cur_u32, forward, base_rtl)
                {
                    apply_target(scope, cur_node, next_off);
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
                if forward && idx + 1 < texts.len() {
                    apply_target(scope, texts[idx + 1], 0);
                } else if !forward && idx > 0 {
                    let prev = texts[idx - 1];
                    let plen = rng_node_length(scope, prev);
                    apply_target(scope, prev, plen);
                }
            }
        }
        "word" => {
            let is_word =
                |u: u16| char::from_u32(u as u32).is_some_and(|c| c.is_alphanumeric() || c == '_');
            if forward {
                let mut i = (cur_u32 as usize).min(units.len());
                while i < units.len() && !is_word(units[i]) {
                    i += 1;
                }
                while i < units.len() && is_word(units[i]) {
                    i += 1;
                }
                if i as u32 > cur_u32 {
                    apply_target(scope, cur_node, i as u32);
                } else if let Some(idx) = cur_idx_opt {
                    if idx + 1 < texts.len() {
                        let nxt = texts[idx + 1];
                        let nlen = rng_node_length(scope, nxt);
                        apply_target(scope, nxt, nlen);
                    }
                }
            } else {
                let mut i = (cur_u32 as usize).min(units.len());
                while i > 0 && !is_word(units[i - 1]) {
                    i -= 1;
                }
                while i > 0 && is_word(units[i - 1]) {
                    i -= 1;
                }
                if (i as u32) < cur_u32 {
                    apply_target(scope, cur_node, i as u32);
                } else if let Some(idx) = cur_idx_opt {
                    if idx > 0 {
                        apply_target(scope, texts[idx - 1], 0);
                    }
                }
            }
        }
        "line" | "paragraph" | "sentence" => {
            if let Some(idx) = cur_idx_opt {
                let cur_blk = enclosing_line_block_nid(scope, cur_node);
                if forward {
                    if let Some(&nxt) = texts[(idx + 1)..]
                        .iter()
                        .find(|&&t| enclosing_line_block_nid(scope, t) != cur_blk)
                    {
                        apply_target(scope, nxt, 0);
                    } else {
                        apply_target(scope, cur_node, len);
                    }
                } else if let Some(&prev) = texts[..idx]
                    .iter()
                    .rev()
                    .find(|&&t| enclosing_line_block_nid(scope, t) != cur_blk)
                {
                    let plen = rng_node_length(scope, prev);
                    apply_target(scope, prev, plen);
                } else {
                    apply_target(scope, cur_node, 0);
                }
            }
        }
        "lineboundary" | "paragraphboundary" | "sentenceboundary" => {
            apply_target(scope, cur_node, if forward { len } else { 0 });
        }
        "documentboundary" if !texts.is_empty() => {
            if forward {
                let last = *texts.last().unwrap();
                let llen = rng_node_length(scope, last);
                apply_target(scope, last, llen);
            } else {
                apply_target(scope, texts[0], 0);
            }
        }
        _ => {}
    }
}
