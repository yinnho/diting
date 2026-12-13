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

fn slice_utf16(s: &str, from: i32, to: i32) -> String {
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
    let mut seen: Vec<Local<v8::Value>> = Vec::with_capacity(len as usize);
    for i in 0..len {
        let Some(wr) = bucket.get_index(scope, i) else {
            continue;
        };
        let Some(target) = deref_fn.call(scope, wr, &[]).filter(|v| v.is_object()) else {
            continue;
        };
        if seen.iter().any(|prev| prev.strict_equals(target)) {
            continue;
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
        seen.push(target);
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
