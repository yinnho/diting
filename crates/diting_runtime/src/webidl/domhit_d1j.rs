//! Phase D1j: DOM hit-testing candidate machinery (`__ditingPointArgs` and
//! `__ditingHitCandidates`), split out of `domhit_prep_d1j.rs`.

use std::collections::HashMap;
use v8::{self, Local};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::convert::throw_type_error;
use super::dom_shims_d1c::install_hidden_val;
use super::dom_wrap_sel_d1h::mk_fn;
use super::finalize_window::make_native_fn;
use super::tail_dom_canvas::alloc_patch_slot;
use super::v8_util::{
    as_arr, as_obj, idx_arr, idx_f64, idx_i32, idx_obj, idx_str_lossy, prop_arr, prop_bool,
    prop_f64, prop_fn, prop_i32, prop_obj, prop_u32, read_slot_arr, webidl_cb,
};

fn dom_raw_str(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    cmd: &str,
    a: &str,
    b: &str,
) -> Option<String> {
    let vc = v8_str(scope, cmd);
    let va = v8_str(scope, a);
    let vb = v8_str(scope, b);
    v8::tc_scope!(let tc, scope);
    call_global(tc, global, "_domRaw", &[vc.into(), va.into(), vb.into()])
        .filter(|v| !v.is_null_or_undefined())
        .map(|v| v.to_rust_string_lossy(tc))
}

fn paint_ranks(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> Option<HashMap<i32, i32>> {
    let raw = dom_raw_str(scope, global, "paint_order", "", "")?;
    if raw.is_empty() {
        return None;
    }
    let rs = v8_str(scope, &raw);
    let arr = {
        v8::tc_scope!(let tc, scope);
        v8::json::parse(tc, rs).and_then(as_arr)
    }?;
    let len = arr.length();
    if len == 0 {
        return None;
    }
    let mut map = HashMap::with_capacity(len as usize);
    for i in 0..len {
        if let Some(id) = idx_i32(scope, arr, i) {
            map.insert(id, i as i32);
        }
    }
    Some(map)
}

fn paint_rank_of(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    rank: &HashMap<i32, i32>,
) -> i32 {
    let nid = prop_i32(scope, el, "_nid").unwrap_or(0);
    if let Some(&v) = rank.get(&nid) {
        return v;
    }
    let mut cur = prop_obj(scope, el, "parentElement");
    let mut steps = 0usize;
    while let Some(p) = cur {
        if steps >= 16_384 || ((steps & 0x3ff) == 0 && scope.is_execution_terminating()) {
            break;
        }
        steps += 1;
        let pnid = prop_i32(scope, p, "_nid").unwrap_or(0);
        if let Some(&pv) = rank.get(&pnid) {
            return pv;
        }
        cur = prop_obj(scope, p, "parentElement");
    }
    -1
}

fn hit_universe<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    all: Local<'s, v8::Object>,
) -> Vec<Local<'s, v8::Object>> {
    let mut out: Vec<Local<'s, v8::Object>> = Vec::new();
    let len = prop_u32(scope, all, "length").unwrap_or(0);
    out.reserve(len as usize);
    for i in 0..len {
        if let Some(el) = idx_obj(scope, all, i) {
            out.push(el);
        }
    }
    let Some(raw) = dom_raw_str(scope, global, "shadow_hosts", "", "") else {
        return out;
    };
    if raw.is_empty() || raw == "null" {
        return out;
    }
    let rs = v8_str(scope, &raw);
    let table = {
        v8::tc_scope!(let tc, scope);
        v8::json::parse(tc, rs).and_then(as_arr)
    };
    let Some(table) = table else {
        return out;
    };
    let tlen = table.length();
    if tlen == 0 {
        return out;
    }
    let mut by_host: HashMap<i32, (i32, String)> = HashMap::with_capacity(tlen as usize);
    for i in 0..tlen {
        if let Some(row) = idx_arr(scope, table, i) {
            let host = idx_i32(scope, row, 0);
            let root = idx_i32(scope, row, 1);
            let mode = idx_str_lossy(scope, row, 2).unwrap_or_else(|| "open".to_string());
            if let (Some(h), Some(r)) = (host, root) {
                by_host.insert(h, (r, mode));
            }
        }
    }
    let star = v8_str(scope, "*");
    let mut oi = 0usize;
    while oi < out.len() {
        let cur = out[oi];
        oi += 1;
        let nid = crate::dom_wrapper::dom_node_nid(scope, cur).unwrap_or(0);
        let Some((root_nid, mode)) = by_host.get(&nid).cloned() else {
            continue;
        };
        let mut root = crate::dom_wrapper::wrapper_get(scope, root_nid);
        if root.is_none() {
            if let Some(r) = super::dom_wrap_sel_d1h::mint_shadow_root(
                scope,
                global,
                root_nid,
                cur.into(),
                mode == "closed",
                false,
                false,
                false,
                false,
            ) {
                crate::dom_wrapper::wrapper_insert_strong(scope, root_nid, r);
                let srk = v8_str(scope, "_shadowRoot");
                let _ = call_global(scope, global, "__def", &[cur.into(), srk.into(), r.into()]);
                root = Some(r);
            }
        }
        if let Some(r) = root {
            let sub = {
                v8::tc_scope!(let tc, scope);
                call_method(tc, r, "querySelectorAll", &[star.into()]).and_then(as_obj)
            };
            if let Some(sub) = sub {
                let slen = prop_u32(scope, sub, "length").unwrap_or(0);
                for k in 0..slen {
                    if let Some(el) = idx_obj(scope, sub, k) {
                        out.push(el);
                    }
                }
            }
        }
    }
    out
}

webidl_cb!(pub(super) fn cb_point_args(scope, args) {
    let name = args.get(0).to_rust_string_lossy(scope);
    let n = args.get(1).number_value(scope).unwrap_or(0.0);
    if n < 2.0 {
        let msg = format!(
            "Failed to execute '{name}' on 'Document': 2 arguments required, but only {} present.",
            n as i64
        );
        throw_type_error(scope, &msg);
        return;
    }
    let x = match args.get(2).to_number(scope) {
        Some(v) => v.value(),
        None => return,
    };
    let y = match args.get(3).to_number(scope) {
        Some(v) => v.value(),
        None => return,
    };
    if !x.is_finite() || !y.is_finite() {
        let msg = format!(
            "Failed to execute '{name}' on 'Document': The provided double value is non-finite."
        );
        throw_type_error(scope, &msg);
    }
});

fn has_inert_attr_ancestor(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> bool {
    let ik = v8_str(scope, "inert");
    let mut cur = Some(el);
    for _ in 0..256 {
        let Some(o) = cur else {
            break;
        };
        if call_method(scope, o, "hasAttribute", &[ik.into()])
            .is_some_and(|v| v.boolean_value(scope))
        {
            return true;
        }
        cur = prop_obj(scope, o, "parentElement");
    }
    false
}

fn modal_top_layer_rank(
    scope: &mut v8::PinScope<'_, '_>,
    modals: &[Local<'_, v8::Object>],
    el: Local<'_, v8::Object>,
) -> i32 {
    for (idx, dlg) in modals.iter().enumerate().rev() {
        if el.strict_equals((*dlg).into())
            || call_method(scope, *dlg, "contains", &[el.into()])
                .is_some_and(|v| v.boolean_value(scope))
        {
            return idx as i32;
        }
    }
    -1
}

fn active_modal_dialogs<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Vec<Local<'s, v8::Object>> {
    let mut out = Vec::new();
    let Some(arr) = prop_arr(scope, global, "__diting_modalDialogs") else {
        return out;
    };
    let ok = v8_str(scope, "open");
    for i in 0..arr.length() {
        if let Some(dlg) = idx_obj(scope, arr, i) {
            if prop_bool(scope, dlg, "isConnected")
                && call_method(scope, dlg, "hasAttribute", &[ok.into()])
                    .is_some_and(|v| v.boolean_value(scope))
            {
                out.push(dlg);
            }
        }
    }
    out
}

fn filter_inert_and_order_modals<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    items: Vec<Local<'s, v8::Object>>,
) -> Local<'s, v8::Array> {
    let modals = active_modal_dialogs(scope, global);
    let mut kept: Vec<(i32, usize, Local<'s, v8::Object>)> = Vec::with_capacity(items.len());
    for (pos, el) in items.into_iter().enumerate() {
        if has_inert_attr_ancestor(scope, el) {
            continue;
        }
        let mrank = if modals.is_empty() {
            -1
        } else {
            modal_top_layer_rank(scope, &modals, el)
        };
        kept.push((mrank, pos, el));
    }
    if !modals.is_empty() {
        kept.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    }
    let out = v8::Array::new(scope, kept.len() as i32);
    for (i, (_, _, el)) in kept.into_iter().enumerate() {
        out.set_index(scope, i as u32, el.into());
    }
    out
}

webidl_cb!(pub(super) fn cb_hit_candidates(scope, args, mut rv) {
    let xv = args.get(0);
    let yv = args.get(1);
    if !xv.is_number() || !yv.is_number() {
        rv.set(v8::null(scope).into());
        return;
    }
    let x = xv.number_value(scope).unwrap_or(f64::NAN);
    let y = yv.number_value(scope).unwrap_or(f64::NAN);
    if !x.is_finite() || !y.is_finite() {
        rv.set(v8::null(scope).into());
        return;
    }
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let main_doc =
        get_prop(scope, global, "document").is_some_and(|d| d.strict_equals(this.into()));
    let (w, h) = if main_doc {
        let mw = prop_f64(scope, global, "innerWidth")
            .filter(|v| *v != 0.0 && !v.is_nan())
            .unwrap_or(1280.0);
        let mh = prop_f64(scope, global, "innerHeight")
            .filter(|v| *v != 0.0 && !v.is_nan())
            .unwrap_or(720.0);
        (mw, mh)
    } else {
        let ivp = get_prop(scope, this, "documentElement")
            .filter(|v| v.is_object())
            .and_then(|de| call_global(scope, global, "_ditingIframeViewport", &[de]))
            .and_then(as_obj);
        let iw = ivp
            .and_then(|o| get_prop(scope, o, "w"))
            .and_then(|v| v.number_value(scope))
            .filter(|v| v.is_finite() && *v > 0.0)
            .or_else(|| {
                prop_obj(scope, this, "_iframeEl")
                    .and_then(|ie| get_prop(scope, ie, "clientWidth"))
                    .and_then(|v| v.number_value(scope))
                    .filter(|v| v.is_finite() && *v > 0.0)
            })
            .unwrap_or(300.0);
        let ih = ivp
            .and_then(|o| get_prop(scope, o, "h"))
            .and_then(|v| v.number_value(scope))
            .filter(|v| v.is_finite() && *v > 0.0)
            .or_else(|| {
                prop_obj(scope, this, "_iframeEl")
                    .and_then(|ie| get_prop(scope, ie, "clientHeight"))
                    .and_then(|v| v.number_value(scope))
                    .filter(|v| v.is_finite() && *v > 0.0)
            })
            .unwrap_or(150.0);
        (iw, ih)
    };
    if x < 0.0 || y < 0.0 || x > w || y > h {
        rv.set(v8::null(scope).into());
        return;
    }

    // Fast path: native Rust hit-test op
    if main_doc {
        if let Some(ops) = prop_obj(scope, global, "_OPS") {
            let nx = v8::Number::new(scope, x);
            let ny = v8::Number::new(scope, y);
            if let Some(res) = call_method(scope, ops, "op_hit_test_point", &[nx.into(), ny.into()])
            {
                if !res.is_null() {
                    if let Some(ids) = as_arr(res) {
                        let len = ids.length();
                        let mut wrapped = Vec::with_capacity(len as usize);
                        for i in 0..len {
                            if let Some(idv) = ids.get_index(scope, i) {
                                if let Some(el) =
                                    call_global(scope, global, "_wrapEl", &[idv]).and_then(as_obj)
                                {
                                    wrapped.push(el);
                                }
                            }
                        }
                        let out = filter_inert_and_order_modals(scope, global, wrapped);
                        rv.set(out.into());
                        return;
                    }
                }
            }
        }
    }

    let (sx, sy) = if main_doc {
        let sx = prop_f64(scope, global, "scrollX")
            .filter(|v| !v.is_nan())
            .unwrap_or(0.0);
        let sy = prop_f64(scope, global, "scrollY")
            .filter(|v| !v.is_nan())
            .unwrap_or(0.0);
        (sx, sy)
    } else {
        let win = get_prop(scope, this, "defaultView")
            .or_else(|| get_prop(scope, this, "_win"))
            .and_then(as_obj);
        let sx = win
            .and_then(|w| get_prop(scope, w, "scrollX"))
            .and_then(|v| v.number_value(scope))
            .filter(|v| v.is_finite())
            .unwrap_or(0.0);
        let sy = win
            .and_then(|w| get_prop(scope, w, "scrollY"))
            .and_then(|v| v.number_value(scope))
            .filter(|v| v.is_finite())
            .unwrap_or(0.0);
        (sx, sy)
    };
    let gx = x + sx;
    let gy = y + sy;
    let epoch = call_global(scope, global, "_ditingEpochNow", &[])
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);

    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let cache_arr = read_slot_arr(scope, global, slot);

    let mut reuse_entries: Option<Local<v8::Array>> = None;
    if let Some(ca) = cache_arr {
        if let Some(cobj) = idx_obj(scope, ca, 0) {
            let same = get_prop(scope, cobj, "doc").is_some_and(|v| v.strict_equals(this.into()))
                && prop_f64(scope, cobj, "epoch") == Some(epoch)
                && prop_f64(scope, cobj, "sx") == Some(sx)
                && prop_f64(scope, cobj, "sy") == Some(sy)
                && prop_f64(scope, cobj, "w") == Some(w)
                && prop_f64(scope, cobj, "h") == Some(h);
            if same {
                reuse_entries = prop_arr(scope, cobj, "entries");
            }
        }
    }

    let entries = if let Some(e) = reuse_entries {
        e
    } else {
        let star = v8_str(scope, "*");
        let all_raw = call_method(scope, this, "querySelectorAll", &[star.into()]).and_then(as_obj);
        let all = match all_raw {
            Some(a) => hit_universe(scope, global, a),
            None => Vec::new(),
        };
        let doc_el = get_prop(scope, this, "documentElement");
        let doc_body = get_prop(scope, this, "body");
        let arr = v8::Array::new(scope, 0);
        let mut idx = 0u32;
        for el in all {
            if !get_prop(scope, el, "getBoundingClientRect").is_some_and(|v| v.is_function()) {
                continue;
            }
            if doc_el.is_some_and(|d| d.strict_equals(el.into()))
                || doc_body.is_some_and(|b| b.strict_equals(el.into()))
            {
                continue;
            }
            let Some(r) = call_method(scope, el, "getBoundingClientRect", &[]).and_then(as_obj)
            else {
                continue;
            };
            let rw = prop_f64(scope, r, "width").unwrap_or(0.0);
            let rh = prop_f64(scope, r, "height").unwrap_or(0.0);
            if rw == 0.0 || rh == 0.0 {
                continue;
            }
            let rl = prop_f64(scope, r, "left").unwrap_or(0.0);
            let rt = prop_f64(scope, r, "top").unwrap_or(0.0);
            let rr = prop_f64(scope, r, "right").unwrap_or(0.0);
            let rb = prop_f64(scope, r, "bottom").unwrap_or(0.0);
            let vl = v8::Number::new(scope, rl);
            let vt = v8::Number::new(scope, rt);
            let vr = v8::Number::new(scope, rr);
            let vb = v8::Number::new(scope, rb);
            arr.set_index(scope, idx, vl.into());
            arr.set_index(scope, idx + 1, vt.into());
            arr.set_index(scope, idx + 2, vr.into());
            arr.set_index(scope, idx + 3, vb.into());
            arr.set_index(scope, idx + 4, el.into());
            idx += 5;
        }
        if let Some(ca) = cache_arr {
            let cobj = v8::Object::new(scope);
            set_prop(scope, cobj, "doc", this.into());
            let ve = v8::Number::new(scope, epoch);
            let vsx = v8::Number::new(scope, sx);
            let vsy = v8::Number::new(scope, sy);
            let vw = v8::Number::new(scope, w);
            let vh = v8::Number::new(scope, h);
            set_prop(scope, cobj, "epoch", ve.into());
            set_prop(scope, cobj, "sx", vsx.into());
            set_prop(scope, cobj, "sy", vsy.into());
            set_prop(scope, cobj, "w", vw.into());
            set_prop(scope, cobj, "h", vh.into());
            set_prop(scope, cobj, "entries", arr.into());
            ca.set_index(scope, 0, cobj.into());
        }
        arr
    };

    let mut cands: Vec<(Local<v8::Object>, i32, i32)> = Vec::new();
    let elen = entries.length();
    let mut ei = 0u32;
    while ei + 4 < elen {
        let rl = idx_f64(scope, entries, ei).unwrap_or(0.0);
        let rt = idx_f64(scope, entries, ei + 1).unwrap_or(0.0);
        let rr = idx_f64(scope, entries, ei + 2).unwrap_or(0.0);
        let rb = idx_f64(scope, entries, ei + 3).unwrap_or(0.0);
        if x >= rl && x < rr && y >= rt && y < rb {
            if let Some(el) = idx_obj(scope, entries, ei + 4) {
                let mut outside = false;
                let nid_val = get_prop(scope, el, "_nid");
                if nid_val.is_some_and(|v| !v.is_undefined()) {
                    let nid = nid_val.and_then(|v| v.int32_value(scope)).unwrap_or(0);
                    if let Some(lgraw) =
                        dom_raw_str(scope, global, "local_geom", &nid.to_string(), "")
                    {
                        if !lgraw.is_empty() && lgraw != "null" {
                            let ls = v8_str(scope, &lgraw);
                            let garr = {
                                v8::tc_scope!(let tc, scope);
                                v8::json::parse(tc, ls).and_then(as_arr)
                            };
                            if let Some(ga) = garr {
                                if ga.length() == 10 {
                                    let mut g = [0.0f64; 10];
                                    for (gi, slot) in g.iter_mut().enumerate() {
                                        *slot = idx_f64(scope, ga, gi as u32).unwrap_or(0.0);
                                    }
                                    if g[5] != 0.0 || g[6] != 0.0 {
                                        let det = g[4] * g[7] - g[5] * g[6];
                                        if det != 0.0 {
                                            let lx =
                                                (g[7] * (gx - g[8]) - g[6] * (gy - g[9])) / det;
                                            let ly =
                                                (g[4] * (gy - g[9]) - g[5] * (gx - g[8])) / det;
                                            if lx < g[0]
                                                || lx >= g[0] + g[2]
                                                || ly < g[1]
                                                || ly >= g[1] + g[3]
                                            {
                                                outside = true;
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                if !outside {
                    let nid = nid_val.and_then(|v| v.int32_value(scope)).unwrap_or(0);
                    cands.push((el, 0, nid));
                }
            }
        }
        ei += 5;
    }

    if !cands.is_empty() {
        let rank = paint_ranks(scope, global);
        if let Some(ref rmap) = rank {
            for item in &mut cands {
                item.1 = paint_rank_of(scope, item.0, rmap);
            }
            cands.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.2.cmp(&a.2)));
        } else {
            cands.sort_by_key(|a| std::cmp::Reverse(a.2));
        }
    }

    let ordered: Vec<Local<v8::Object>> = cands.into_iter().map(|(el, _, _)| el).collect();
    let out = filter_inert_and_order_modals(scope, global, ordered);
    rv.set(out.into());
});

webidl_cb!(pub(super) fn cb_hit_target(scope, args, mut rv) {
    let Some(x) = args.get(0).number_value(scope).filter(|n| n.is_finite()) else {
        rv.set_null();
        return;
    };
    let Some(y) = args.get(1).number_value(scope).filter(|n| n.is_finite()) else {
        rv.set_null();
        return;
    };
    let global = scope.get_current_context().global(scope);
    let Some(mut doc) = prop_obj(scope, global, "document") else {
        rv.set_null();
        return;
    };
    let mut ox = 0.0f64;
    let mut oy = 0.0f64;
    let mut hit_el: Option<Local<v8::Object>> = None;
    for _ in 0..8 {
        let px = v8::Number::new(scope, x - ox);
        let py = v8::Number::new(scope, y - oy);
        v8::tc_scope!(let tc, scope);
        let cand_el = prop_fn(tc, global, "__ditingHitCandidates")
            .and_then(|f| f.call(tc, doc.into(), &[px.into(), py.into()]))
            .and_then(as_arr)
            .filter(|a| a.length() > 0)
            .and_then(|a| a.get_index(tc, 0))
            .and_then(as_obj);
        if tc.has_caught() {
            tc.reset();
        }
        let el_opt = cand_el.or_else(|| {
            let e =
                call_method(tc, doc, "elementFromPoint", &[px.into(), py.into()]).and_then(as_obj);
            if tc.has_caught() {
                tc.reset();
            }
            e
        });
        let Some(el) = el_opt else {
            hit_el = None;
            break;
        };
        hit_el = Some(el);
        let is_iframe = get_prop(tc, el, "localName")
            .and_then(|v| v.to_string(tc))
            .is_some_and(|s| s.to_rust_string_lossy(tc) == "iframe");
        if !is_iframe {
            break;
        }
        let Some(idoc) = prop_obj(tc, el, "_iframeDoc") else {
            break;
        };
        if let Some(r) = call_method(tc, el, "getBoundingClientRect", &[]).and_then(as_obj) {
            ox += prop_f64(tc, r, "left").unwrap_or(0.0);
            oy += prop_f64(tc, r, "top").unwrap_or(0.0);
        }
        doc = idoc;
    }
    let Some(el) = hit_el else {
        rv.set_null();
        return;
    };
    let out = v8::Object::new(scope);
    set_prop(scope, out, "el", el.into());
    let rx = v8::Number::new(scope, x - ox);
    let ry = v8::Number::new(scope, y - oy);
    set_prop(scope, out, "x", rx.into());
    set_prop(scope, out, "y", ry.into());
    rv.set(out.into());
});

pub fn install_domhit(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let cache_box = v8::Array::new(scope, 1);
    let nv = v8::null(scope);
    cache_box.set_index(scope, 0, nv.into());
    let slot = alloc_patch_slot(scope, global, cache_box.into());
    let data: Local<v8::Value> = v8::Integer::new(scope, slot).into();

    let fn_cands = mk_fn(scope, cb_hit_candidates, "__ditingHitCandidates", 2, data);
    let fn_args = make_native_fn(scope, cb_point_args, "__ditingPointArgs", 4, None).unwrap();
    let fn_hit = make_native_fn(scope, cb_hit_target, "__diting_hitTarget", 2, None).unwrap();
    install_hidden_val(scope, global, "__ditingHitCandidates", fn_cands.into());
    install_hidden_val(scope, global, "__ditingPointArgs", fn_args.into());
    install_hidden_val(scope, global, "__diting_hitTarget", fn_hit.into());
    super::value_families::push_hide_list(scope, global, "__diting_hitTarget");
}
